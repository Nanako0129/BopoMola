//! UILess mode (`ITfCandidateListUIElement` / `ITfUIElement`) and `ITfUIElementMgr` lifecycle management
//! (WIN-W8 §1.4, W8-03, W8-04, W8-06, W8-07).
//!
//! Security & COM invariants:
//! - Every COM method is wrapped in `guard::com_with(..., || self.clear_cache())` and returns bare `HRESULT`s only.
//! - `Cache` deliberately omits `Debug`; `clear_and_zero()` overwrites every `u16` candidate unit with `0` via
//!   `write_volatile` + `compiler_fence(SeqCst)` and clears `doc_mgr`/`selected` synchronously on every hide,
//!   `hide_later`, destroy, focus loss, composition termination, `give_up`, failure, drop, and panic path.
//! - `GetString` uses safe `SysAllocStringLen` (returns `E_OUTOFMEMORY` on OOM; never calls panicking `BSTR::from_wide`).
//! - `GetPageIndex` validates `pupagecnt`, supports `pindex == NULL` length query (`S_OK`), checks `usize >= page_cnt`,
//!   and writes element-by-element via `.add(i).write(...)` without ever constructing a slice of length `usize`.
//! - `SetPageIndex` returns `E_NOTIMPL` without dereferencing `pindex`.
//! - Every `BeginUIElement` / `UpdateUIElement` / `EndUIElement` runs strictly OUTSIDE any TSF edit session and
//!   with ZERO `RefCell` borrows held so synchronous `ITfUIElementSink` re-entrancy (`GetCount`/`GetString`/`GetPageIndex`)
//!   cannot double-borrow panic.
//! - `BeginUIElement` pre-fills `bshow = TRUE` and `elem_id = TF_INVALID_UIELEMENTID`; any error or invalid ID
//!   clears the cache immediately, falls back to the DLL D2D window, and never calls `Update`/`End` on an invalid ID.
//! - When `BeginUIElement` returns `bshow == FALSE`, `update_or_begin` marks TIP UI hidden (`ui_shown = false`) and
//!   immediately calls `UpdateUIElement(elem_id)` per Microsoft TSF UILess Mode Overview so UILess sinks / CUAS read
//!   the initial candidate list. `ITfUIElement::Show` / `IsShown` tracks only TIP UI visibility (`ui_shown`) without
//!   invalidating `ITfCandidateListUIElement` getters (`active`).
//! - `schedule_hide_later` uses an HWND-independent UI thread timer (`SetTimer(None, ...)`) bound to a monotonic
//!   generation counter so UILess mode (`bshow == FALSE`, no D2D `HWND`) always calls `EndUIElement` once outside
//!   the edit session, while a newer `show`/`BeginUIElement`/`hide_now`/`destroy` invalidates any stale timer.

use crate::guard;
use crate::guids::UI_ELEMENT_CAND;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{BOOL, BSTR, GUID};
use windows::Win32::Foundation::{
    SysAllocStringLen, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, HWND, TRUE,
};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElement, ITfCandidateListUIElement_Impl, ITfDocumentMgr, ITfUIElement,
    ITfUIElementMgr, ITfUIElement_Impl, TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR,
    TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION, TF_CLUIE_STRING,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, USER_TIMER_MINIMUM};
use windows_core::{implement, ComObject, Error, Interface, Result};

/// `TF_INVALID_UIELEMENTID` (`msctf.h`, `(DWORD)-1`).
pub const TF_INVALID_UIELEMENTID: u32 = u32::MAX;

const ALL_CLUIE_FLAGS: u32 = TF_CLUIE_DOCUMENTMGR
    | TF_CLUIE_COUNT
    | TF_CLUIE_SELECTION
    | TF_CLUIE_STRING
    | TF_CLUIE_PAGEINDEX
    | TF_CLUIE_CURRENTPAGE;

/// Constant UIElement description (R2 / W8-04: NEVER contains candidate text).
const DESCRIPTION: &str = "Shanjie Candidates";

/// Non-panicking `BSTR` allocation returning `E_OUTOFMEMORY` on OOM (W8-03).
fn alloc_bstr_units(units: &[u16]) -> Result<BSTR> {
    if units.is_empty() {
        return Ok(BSTR::new());
    }
    if u32::try_from(units.len()).is_err() {
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }
    // SAFETY: `units` is a valid non-empty UTF-16 slice whose length fits in `u32`.
    let bstr = unsafe { SysAllocStringLen(Some(units)) };
    if bstr.is_empty() {
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }
    Ok(bstr)
}

/// Overwrites every `u16` in `buf` with `0` using volatile writes so R2 zeroing cannot be elided.
pub(crate) fn zero_u16_slice(buf: &mut [u16]) {
    for slot in buf.iter_mut() {
        // SAFETY: `slot` is a valid, aligned mutable reference inside `buf`.
        unsafe { std::ptr::write_volatile(slot, 0u16) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Computes the visible-page group starts (max 5 groups of stride 9) and count for `GetPageIndex`.
fn page_starts_for(item_count: usize, columns: u8) -> ([u32; 5], usize) {
    let mut starts = [0u32; 5];
    if item_count == 0 {
        return (starts, 0);
    }
    if columns == 0 {
        starts[0] = 0;
        return (starts, 1);
    }
    let page_cnt = item_count.div_ceil(9).clamp(1, 5);
    for (i, slot) in starts.iter_mut().take(page_cnt).enumerate() {
        *slot = (i * 9) as u32;
    }
    (starts, page_cnt)
}

/// Visible-page candidate cache for `ITfCandidateListUIElement`. Intentionally does NOT derive `Debug` (R2 / W8-04).
struct Cache {
    items: Vec<Vec<u16>>,
    selected: Option<usize>,
    columns: u8,
    doc_mgr: Option<ITfDocumentMgr>,
    /// True while this UIElement holds live candidate data (cleared only by `clear_and_zero`).
    /// Independent of `ui_shown` so `ITfUIElement::Show(FALSE)` never breaks candidate getters.
    active: bool,
    /// True when the TIP's own D2D candidate window is shown (`ITfUIElement::Show` / `IsShown`).
    ui_shown: bool,
    updated_flags: u32,
}

impl Cache {
    fn empty() -> Self {
        Self {
            items: Vec::new(),
            selected: None,
            columns: 0,
            doc_mgr: None,
            active: false,
            ui_shown: false,
            updated_flags: 0,
        }
    }

    fn clear_and_zero(&mut self) {
        for item in &mut self.items {
            zero_u16_slice(item.as_mut_slice());
            item.clear();
            item.shrink_to_fit();
        }
        self.items.clear();
        self.items.shrink_to_fit();
        self.selected = None;
        self.columns = 0;
        self.doc_mgr = None;
        self.active = false;
        self.ui_shown = false;
        self.updated_flags = 0;
    }

    /// Updates the cache from the new visible page and computes the exact `TF_CLUIE_*` change bitmask.
    fn update(
        &mut self,
        items: &[Vec<u16>],
        selected: usize,
        columns: u8,
        doc_mgr: Option<ITfDocumentMgr>,
        default_ui_shown: bool,
    ) -> u32 {
        let was_active = self.active;
        let updated_flags = if !was_active {
            ALL_CLUIE_FLAGS
        } else {
            let mut flags = 0u32;
            let old_dm_raw = self.doc_mgr.as_ref().map(|d| d.as_raw());
            let new_dm_raw = doc_mgr.as_ref().map(|d| d.as_raw());
            if old_dm_raw != new_dm_raw {
                flags |= TF_CLUIE_DOCUMENTMGR;
            }
            if self.items.len() != items.len() {
                flags |= TF_CLUIE_COUNT;
            }
            if self.selected != Some(selected) {
                flags |= TF_CLUIE_SELECTION;
            }
            if self.items != items {
                flags |= TF_CLUIE_STRING;
            }
            let old_pages = page_starts_for(self.items.len(), self.columns);
            let new_pages = page_starts_for(items.len(), columns);
            if old_pages != new_pages {
                flags |= TF_CLUIE_PAGEINDEX;
            }
            let old_cur = self.selected.map(|s| if self.columns == 0 { 0 } else { s / 9 });
            let new_cur = Some(if columns == 0 { 0 } else { selected / 9 });
            if old_cur != new_cur {
                flags |= TF_CLUIE_CURRENTPAGE;
            }
            if flags == 0 {
                TF_CLUIE_SELECTION
            } else {
                flags
            }
        };

        // Zero previous strings before replacing them (R2).
        for old in &mut self.items {
            zero_u16_slice(old.as_mut_slice());
        }
        self.items = items.to_vec();
        self.selected = Some(selected);
        self.columns = columns;
        self.doc_mgr = doc_mgr;
        self.active = true;
        if !was_active {
            self.ui_shown = default_ui_shown;
        }
        self.updated_flags = updated_flags;
        self.updated_flags
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.clear_and_zero();
    }
}

/// COM implementation of `ITfCandidateListUIElement` (and its parent `ITfUIElement`).
#[implement(ITfCandidateListUIElement)]
pub struct CandUIElement {
    cache: RefCell<Cache>,
}

impl CandUIElement {
    fn new_with(
        items: &[Vec<u16>],
        selected: usize,
        columns: u8,
        doc_mgr: Option<ITfDocumentMgr>,
    ) -> ComObject<Self> {
        let mut cache = Cache::empty();
        cache.items = items.to_vec();
        cache.selected = Some(selected);
        cache.columns = columns;
        cache.doc_mgr = doc_mgr;
        cache.active = true;
        cache.ui_shown = true;
        cache.updated_flags = ALL_CLUIE_FLAGS;
        Self { cache: RefCell::new(cache) }.into()
    }

    fn set_ui_shown(&self, ui_shown: bool) {
        if let Ok(mut c) = self.cache.try_borrow_mut() {
            c.ui_shown = ui_shown;
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut c) = self.cache.try_borrow_mut() {
            c.clear_and_zero();
        }
    }
}

impl ITfUIElement_Impl for CandUIElement_Impl {
    fn GetDescription(&self) -> Result<BSTR> {
        guard::com_with(
            || {
                let units: Vec<u16> = DESCRIPTION.encode_utf16().collect();
                alloc_bstr_units(&units)
            },
            || self.clear_cache(),
        )
    }

    fn GetGUID(&self) -> Result<GUID> {
        guard::com_with(|| Ok(UI_ELEMENT_CAND), || self.clear_cache())
    }

    fn Show(&self, bshow: BOOL) -> Result<()> {
        guard::com_with(
            || {
                let Ok(mut c) = self.cache.try_borrow_mut() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                // Per Microsoft TSF UILess Mode Overview, `Show`/`IsShown` indicates whether the TIP's own
                // UI is shown and is unrelated to UIElement availability (`c.active`).
                c.ui_shown = bshow.as_bool();
                Ok(())
            },
            || self.clear_cache(),
        )
    }

    fn IsShown(&self) -> Result<BOOL> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                Ok(BOOL::from(c.active && c.ui_shown))
            },
            || self.clear_cache(),
        )
    }
}

impl ITfCandidateListUIElement_Impl for CandUIElement_Impl {
    fn GetUpdatedFlags(&self) -> Result<u32> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                Ok(c.updated_flags)
            },
            || self.clear_cache(),
        )
    }

    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                if !c.active {
                    return Err(Error::from_hresult(E_FAIL));
                }
                c.doc_mgr.clone().ok_or_else(|| Error::from_hresult(E_FAIL))
            },
            || self.clear_cache(),
        )
    }

    fn GetCount(&self) -> Result<u32> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                if !c.active {
                    return Ok(0);
                }
                Ok(c.items.len() as u32)
            },
            || self.clear_cache(),
        )
    }

    fn GetSelection(&self) -> Result<u32> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                if !c.active {
                    return Err(Error::from_hresult(E_FAIL));
                }
                match c.selected {
                    Some(sel) if sel < c.items.len() => Ok(sel as u32),
                    _ => Err(Error::from_hresult(E_FAIL)),
                }
            },
            || self.clear_cache(),
        )
    }

    fn GetString(&self, uindex: u32) -> Result<BSTR> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                let idx = uindex as usize;
                if !c.active || idx >= c.items.len() {
                    return Err(Error::from_hresult(E_INVALIDARG));
                }
                alloc_bstr_units(&c.items[idx])
            },
            || self.clear_cache(),
        )
    }

    fn GetPageIndex(&self, pindex: *mut u32, usize_cap: u32, pupagecnt: *mut u32) -> Result<()> {
        guard::com_with(
            || {
                if pupagecnt.is_null() {
                    return Err(Error::from_hresult(E_POINTER));
                }
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                let (starts, page_cnt) = if c.active {
                    page_starts_for(c.items.len(), c.columns)
                } else {
                    ([0u32; 5], 0)
                };
                // SAFETY: checked non-null above.
                unsafe { *pupagecnt = page_cnt as u32 };
                if pindex.is_null() {
                    // TSF standard two-phase length query: `pIndex == NULL` returns `S_OK` with `*puPageCnt`.
                    return Ok(());
                }
                if usize_cap < page_cnt as u32 {
                    return Err(Error::from_hresult(E_INVALIDARG));
                }
                for (i, &start) in starts.iter().take(page_cnt).enumerate() {
                    // SAFETY: `pindex` is non-null and caller declared capacity `usize_cap >= page_cnt`.
                    // Write element-by-element without ever forming a slice of length `usize_cap`.
                    unsafe { pindex.add(i).write(start) };
                }
                Ok(())
            },
            || self.clear_cache(),
        )
    }

    fn SetPageIndex(&self, _pindex: *const u32, _upagecnt: u32) -> Result<()> {
        guard::com_with(|| Err(Error::from_hresult(E_NOTIMPL)), || self.clear_cache())
    }

    fn GetCurrentPage(&self) -> Result<u32> {
        guard::com_with(
            || {
                let Ok(c) = self.cache.try_borrow() else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                if !c.active || c.items.is_empty() {
                    return Err(Error::from_hresult(E_FAIL));
                }
                let Some(sel) = c.selected.filter(|&s| s < c.items.len()) else {
                    return Err(Error::from_hresult(E_FAIL));
                };
                Ok(if c.columns == 0 { 0 } else { (sel / 9) as u32 })
            },
            || self.clear_cache(),
        )
    }
}

// ---- Per-thread UIElement lifecycle controller + HWND-independent hide_later timer ----

/// Outcome of presenting a candidate window to `ITfUIElementMgr`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    /// Draw the DLL's own D2D layered popup window (`bshow == TRUE`, no `ITfUIElementMgr`, or fallback on failure).
    DrawD2D,
    /// Host owns candidate rendering (`bshow == FALSE`); hide D2D popup while keeping UIElement active.
    HostDraws,
    /// A synchronous re-entrant host callback during `BeginUIElement` or `UpdateUIElement` hid, cleared, or
    /// replaced the active UIElement; the outer call must drop its snapshot without overwriting newer UI state.
    Stale,
}

struct Active {
    mgr: ITfUIElementMgr,
    elem: ComObject<CandUIElement>,
    elem_id: u32,
    host_hides_d2d: bool,
}

struct ActiveSlot {
    /// Monotonic generation bumped on every install, clear, or end of `ACTIVE`, allowing `update_or_begin`
    /// to detect synchronous state-mutating re-entrancy across `BeginUIElement` and `UpdateUIElement`.
    gen: u64,
    active: Option<Active>,
}

struct HideLater {
    /// Monotonic generation bumped on every `show` / `BeginUIElement` / `hide_now` / `destroy`.
    gen: u64,
    /// Active HWND-independent `SetTimer(None, ...)` ID, the generation it was scheduled for, and D2D hide hook.
    pending: Option<(usize, u64, fn())>,
}

/// Process-wide latch set strictly BEFORE touching `ACTIVE`, `HIDE_LATER`, or `SetTimer` so
/// `DllCanUnloadNow()` stays fail-closed once any `needs_drop` TLS slot or thread timer may exist (S5-SECURE F1).
static ATTEMPTED: AtomicBool = AtomicBool::new(false);

pub fn attempted() -> bool {
    ATTEMPTED.load(Ordering::Acquire)
}

fn try_with_active<R>(f: impl FnOnce(&RefCell<ActiveSlot>) -> R) -> std::result::Result<R, std::thread::AccessError> {
    ATTEMPTED.store(true, Ordering::Release);
    ACTIVE.try_with(f)
}

fn try_with_hide_later<R>(f: impl FnOnce(&RefCell<HideLater>) -> R) -> std::result::Result<R, std::thread::AccessError> {
    ATTEMPTED.store(true, Ordering::Release);
    HIDE_LATER.try_with(f)
}

thread_local! {
    static ACTIVE: RefCell<ActiveSlot> = const { RefCell::new(ActiveSlot { gen: 0, active: None }) };
    static HIDE_LATER: RefCell<HideLater> = const { RefCell::new(HideLater { gen: 0, pending: None }) };
}

/// Bumps the monotonic `hide_later` generation and cancels any pending `SetTimer(None, ...)`.
/// Called on every `show`, `BeginUIElement`, `hide_now`, and `destroy` so stale `hide_later` timers
/// can never close a newer UIElement or D2D window.
pub fn bump_hide_gen_and_cancel() {
    let old_timer = try_with_hide_later(|cell| {
        cell.try_borrow_mut().ok().and_then(|mut h| {
            h.gen = h.gen.wrapping_add(1);
            h.pending.take().map(|(id, _, _)| id)
        })
    })
    .ok()
    .flatten();
    if let Some(id) = old_timer {
        // SAFETY: a thread timer set by this thread.
        unsafe {
            let _ = KillTimer(None, id);
        }
    }
}

/// Schedules an HWND-independent UI thread timer (`SetTimer(None, ...)`) bound to the current generation
/// so `OnCompositionTerminated` and `PollSession::give_up` always call `EndUIElement` (and `d2d_hide`)
/// once outside the edit session, even when `bshow == FALSE` and no D2D `HWND` exists.
pub fn schedule_hide_later(d2d_hide: fn()) {
    let _ = try_with_hide_later(|cell| {
        let Ok(mut h) = cell.try_borrow_mut() else { return };
        let existing = h.pending.map_or(0, |(id, _, _)| id);
        let gen = h.gen;
        // SAFETY: HWND-independent thread timer (`SetTimer(None, ...)`); procedure is wrapped in `guard::run`.
        let id = unsafe { SetTimer(None, existing, USER_TIMER_MINIMUM, Some(hide_later_timer_proc)) };
        if id != 0 {
            h.pending = Some((id, gen, d2d_hide));
        }
    });
}

unsafe extern "system" fn hide_later_timer_proc(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    // `EndUIElement` is a call into the App. Outside the guard, as every `poll::Frame`.
    let _frame = crate::poll::Frame::enter();
    guard::run(
        (),
        || {
            // SAFETY: timer of this thread.
            unsafe {
                let _ = KillTimer(None, id);
            }
            let due_cb = try_with_hide_later(|cell| {
                cell.try_borrow_mut().ok().and_then(|mut h| match h.pending {
                    Some((tid, scheduled_gen, cb)) if tid == id => {
                        h.pending = None;
                        (scheduled_gen == h.gen).then_some(cb)
                    }
                    _ => None,
                })
            })
            .ok()
            .flatten();
            if let Some(d2d_hide) = due_cb {
                // Generation still matches: end UIElement once and hide D2D window, strictly outside edit session.
                end_active();
                d2d_hide();
            }
        },
        || {
            clear_cache_now();
        },
    );
}

/// Whether an active UIElement currently exists on this thread and awaits `EndUIElement`.
pub fn has_active() -> bool {
    try_with_active(|cell| cell.try_borrow().ok().is_some_and(|g| g.active.is_some())).unwrap_or(false)
}

fn active_gen() -> u64 {
    try_with_active(|cell| cell.try_borrow().map_or(0, |g| g.gen)).unwrap_or(0)
}

fn still_matching(expected_gen: u64, expected_id: u32) -> bool {
    try_with_active(|cell| {
        cell.try_borrow()
            .ok()
            .is_some_and(|g| g.gen == expected_gen && g.active.as_ref().is_some_and(|a| a.elem_id == expected_id))
    })
    .unwrap_or(false)
}

/// Ends `ACTIVE` only if it still matches `(expected_gen, expected_id)` (never tearing down a newer
/// replacement installed re-entrantly during a COM call). Returns `true` iff this call ended it AND
/// no synchronous re-entrancy occurred inside `EndUIElement`.
fn end_if_matching(expected_gen: u64, expected_id: u32) -> bool {
    let taken = try_with_active(|cell| {
        cell.try_borrow_mut().ok().and_then(|mut g| {
            if g.gen == expected_gen && g.active.as_ref().is_some_and(|a| a.elem_id == expected_id) {
                g.gen = g.gen.wrapping_add(1);
                let gen_after_take = g.gen;
                g.active.take().map(|active| (active, gen_after_take))
            } else {
                None
            }
        })
    })
    .ok()
    .flatten();
    if let Some((active, gen_after_take)) = taken {
        bump_hide_gen_and_cancel();
        active.elem.clear_cache();
        // SAFETY: `ACTIVE` borrow is already dropped; `elem_id` was validated != `TF_INVALID_UIELEMENTID`.
        unsafe {
            let _ = active.mgr.EndUIElement(active.elem_id);
        }
        active_gen() == gen_after_take && !has_active()
    } else {
        false
    }
}

/// Synchronously zeroes and clears the active UIElement's candidate cache without calling `EndUIElement`
/// (safe to invoke inside an edit session such as `OnCompositionTerminated` or `PollSession::give_up`, W8-04).
pub fn clear_cache_now() {
    let elem = try_with_active(|cell| {
        cell.try_borrow_mut().ok().and_then(|mut g| {
            g.gen = g.gen.wrapping_add(1);
            g.active.as_ref().map(|a| a.elem.clone())
        })
    })
    .ok()
    .flatten();
    if let Some(elem) = elem {
        elem.clear_cache();
    }
}

/// Ends the active UIElement (if any) strictly outside any `RefCell` borrow: zeroes its cache first,
/// removes it from `ACTIVE`, and invokes `ITfUIElementMgr::EndUIElement` exactly once.
/// Ends any active UIElement on this thread and returns `true` iff no synchronous re-entrancy
/// occurred inside `EndUIElement` (i.e. `ACTIVE.gen` did not advance and no new element was installed).
pub fn end_active_clean() -> bool {
    bump_hide_gen_and_cancel();
    let taken = try_with_active(|cell| {
        cell.try_borrow_mut().ok().map(|mut g| {
            // Bump `gen` unconditionally so a re-entrant `end_active()` inside `BeginUIElement`
            // (while `g.active` is still `None`) is detected when `BeginUIElement` returns.
            g.gen = g.gen.wrapping_add(1);
            let gen_after_take = g.gen;
            (g.active.take(), gen_after_take)
        })
    })
    .ok()
    .flatten();
    let Some((active, gen_after_take)) = taken else {
        return false;
    };
    if let Some(active) = active {
        active.elem.clear_cache();
        // SAFETY: `ACTIVE` borrow is already dropped; `elem_id` was validated != `TF_INVALID_UIELEMENTID`.
        unsafe {
            let _ = active.mgr.EndUIElement(active.elem_id);
        }
        return active_gen() == gen_after_take && !has_active();
    }
    true
}

pub fn end_active() {
    let _ = end_active_clean();
}

/// Begins or updates the thread's `ITfCandidateListUIElement` strictly outside an edit session and
/// with ZERO `RefCell` borrows held across COM calls (W8-04, W8-07).
///
/// Caller MUST enforce `o.show.is_some()` (password/PIN gate) and `selected.is_some()` (never called
/// for passive prediction rows `candidate_selected == -1`).
pub fn update_or_begin(
    mgr: Option<&ITfUIElementMgr>,
    items: &[Vec<u16>],
    selected: usize,
    columns: u8,
    doc_mgr: Option<ITfDocumentMgr>,
) -> Decision {
    bump_hide_gen_and_cancel();
    let Some(mgr) = mgr else {
        end_active();
        return Decision::DrawD2D;
    };
    if items.is_empty() || selected >= items.len() {
        end_active();
        return Decision::DrawD2D;
    }

    // Check whether we already have an active UIElement on this same `ITfUIElementMgr`.
    // For `Existing::Same`, bump `g.gen` immediately so a synchronous re-entrant `update_or_begin()`
    // on the exact same `ITfUIElementMgr` advances the generation and marks any outer call `Decision::Stale`.
    enum Existing {
        Same { elem: ComObject<CandUIElement>, elem_id: u32, host_hides_d2d: bool, gen: u64 },
        Different { active: Active, gen_after_take: u64 },
        None,
    }
    let existing = try_with_active(|cell| match cell.try_borrow_mut() {
            Ok(mut g) => match g.active.as_ref() {
                Some(a) if a.mgr.as_raw() == mgr.as_raw() => {
                    g.gen = g.gen.wrapping_add(1);
                    let my_gen = g.gen;
                    let a = g.active.as_ref().expect("checked Some above");
                    Existing::Same {
                        elem: a.elem.clone(),
                        elem_id: a.elem_id,
                        host_hides_d2d: a.host_hides_d2d,
                        gen: my_gen,
                    }
                }
                Some(_) => {
                    g.gen = g.gen.wrapping_add(1);
                    let gen_after_take = g.gen;
                    let active = g.active.take().expect("checked Some above");
                    Existing::Different { active, gen_after_take }
                }
                None => {
                    // Bump `g.gen` on entry even before `BeginUIElement` so a synchronous nested
                    // `update_or_begin()` inside an outer `EndUIElement`/`BeginUIElement` still
                    // advances `ACTIVE.gen` even if its own `BeginUIElement` subsequently fails.
                    g.gen = g.gen.wrapping_add(1);
                    Existing::None
                }
            },
            Err(_) => Existing::None,
        })
        .unwrap_or(Existing::None);

    match existing {
        Existing::Same { elem, elem_id, host_hides_d2d, gen } => {
            // Update cache in a tight scope, drop ALL RefCell borrows, then invoke `UpdateUIElement`.
            let updated = elem
                .cache
                .try_borrow_mut()
                .map(|mut c| c.update(items, selected, columns, doc_mgr, !host_hides_d2d))
                .is_ok();
            if !updated {
                let ended_ours = end_if_matching(gen, elem_id);
                return if ended_ours { Decision::DrawD2D } else { Decision::Stale };
            }
            // SAFETY: zero `RefCell` borrows held; `elem_id` is a valid active UIElement ID.
            let ok = unsafe { mgr.UpdateUIElement(elem_id) }.is_ok();
            if !ok {
                let ended_ours = end_if_matching(gen, elem_id);
                return if ended_ours { Decision::DrawD2D } else { Decision::Stale };
            }
            if !still_matching(gen, elem_id) {
                return Decision::Stale;
            }
            return if host_hides_d2d { Decision::HostDraws } else { Decision::DrawD2D };
        }
        Existing::Different { active, gen_after_take } => {
            bump_hide_gen_and_cancel();
            active.elem.clear_cache();
            // SAFETY: `ACTIVE` borrow is dropped; `elem_id` was validated != `TF_INVALID_UIELEMENTID`.
            unsafe {
                let _ = active.mgr.EndUIElement(active.elem_id);
            }
            if active_gen() != gen_after_take || has_active() {
                return Decision::Stale;
            }
        }
        Existing::None => {}
    }

    // Snapshot generation right before `BeginUIElement` so any synchronous re-entrant `end_active()`,
    // `clear_cache_now()`, or nested `update_or_begin()` inside `BeginUIElement` is detected cleanly.
    let gen_before = active_gen();

    // Begin a new UIElement with pre-filled `bshow = TRUE` and `elem_id = TF_INVALID_UIELEMENTID` (W8-07).
    let elem = CandUIElement::new_with(items, selected, columns, doc_mgr);
    let cand_iface: ITfCandidateListUIElement = elem.to_interface();
    let iface: ITfUIElement = cand_iface.into();
    let mut bshow = TRUE;
    let mut elem_id = TF_INVALID_UIELEMENTID;
    // SAFETY: ZERO `RefCell` borrows held (`ACTIVE` and `elem.cache` are both unborrowed), so synchronous
    // `ITfUIElementSink` callbacks (`GetCount`/`GetString`/`GetPageIndex`) cannot double-borrow panic.
    let res = unsafe { mgr.BeginUIElement(&iface, &mut bshow, &mut elem_id) };
    if res.is_err() || elem_id == TF_INVALID_UIELEMENTID {
        // Clear & zero immediately in case a misbehaving sink kept a COM reference; never call Update/End on invalid ID.
        elem.clear_cache();
        return if active_gen() != gen_before { Decision::Stale } else { Decision::DrawD2D };
    }

    let host_hides_d2d = !bshow.as_bool();
    if host_hides_d2d {
        elem.set_ui_shown(false);
    }
    let installed_gen: Option<u64> = try_with_active(|cell| {
            let Ok(mut g) = cell.try_borrow_mut() else { return None };
            if g.gen != gen_before || g.active.is_some() {
                // Re-entrant hide/clear/replace ran during `BeginUIElement`; do NOT overwrite `ACTIVE`.
                return None;
            }
            g.gen = g.gen.wrapping_add(1);
            let my_gen = g.gen;
            g.active = Some(Active { mgr: mgr.clone(), elem: elem.clone(), elem_id, host_hides_d2d });
            Some(my_gen)
        })
        .ok()
        .flatten();
    let Some(my_gen) = installed_gen else {
        // Cleanly close & zero the orphaned `elem_id` without disturbing the newer thread state.
        elem.clear_cache();
        // SAFETY: zero `RefCell` borrows held; `elem_id` was just returned by `BeginUIElement`.
        unsafe {
            let _ = mgr.EndUIElement(elem_id);
        }
        return Decision::Stale;
    };
    if host_hides_d2d {
        // Microsoft TSF UILess Mode Overview: UILess hosts decide `pbShow` in `BeginUIElement` and start
        // reading candidate contents on `UpdateUIElement`. Call `UpdateUIElement` immediately with zero
        // `RefCell` borrows held; on failure, end only if still matching and fall back to DrawD2D.
        // SAFETY: zero `RefCell` borrows held; `elem_id` is a valid active UIElement ID.
        if unsafe { mgr.UpdateUIElement(elem_id) }.is_err() {
            let ended_ours = end_if_matching(my_gen, elem_id);
            return if ended_ours { Decision::DrawD2D } else { Decision::Stale };
        }
        if !still_matching(my_gen, elem_id) {
            return Decision::Stale;
        }
        Decision::HostDraws
    } else {
        Decision::DrawD2D
    }
}

/// For tests: clones the currently active `ITfCandidateListUIElement` COM reference (if any).
#[cfg(test)]
pub(crate) fn active_element_for_test() -> Option<ITfCandidateListUIElement> {
    try_with_active(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.active.as_ref().map(|a| a.elem.to_interface()))
    })
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Foundation::{FALSE, S_OK};
    use windows::Win32::UI::TextServices::{IEnumTfUIElements, ITfUIElementMgr_Impl};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE, WM_TIMER};
    use windows_core::Ref;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// W8-03 / §3.1: COM FFI negative and bounds tests on `ITfCandidateListUIElement` via raw vtable.
    #[test]
    fn com_negative_and_bounds_checks() {
        let items: Vec<Vec<u16>> = (0..27).map(|i| w(&format!("候選{i}"))).collect();
        let obj = CandUIElement::new_with(&items, 10, 3, None);
        let iface: ITfCandidateListUIElement = obj.to_interface();
        let ui: ITfUIElement = iface.clone().into();
        // SAFETY: exercising raw COM vtable methods on our own live COM object.
        unsafe {
            assert_eq!(ui.GetGUID().unwrap(), UI_ELEMENT_CAND);
            assert_eq!(ui.GetDescription().unwrap().to_string(), DESCRIPTION);
            assert!(ui.IsShown().unwrap().as_bool());
            assert_eq!(iface.GetCount().unwrap(), 27);
            assert_eq!(iface.GetSelection().unwrap(), 10);
            assert_eq!(iface.GetCurrentPage().unwrap(), 1); // 10 / 9 == 1
            assert_eq!(iface.GetDocumentMgr().unwrap_err().code(), E_FAIL);
            assert_eq!(iface.GetString(0).unwrap().to_string(), "候選0");
            assert_eq!(iface.GetString(u32::MAX).unwrap_err().code(), E_INVALIDARG);
            assert_eq!(iface.GetString(27).unwrap_err().code(), E_INVALIDARG);

            let vtbl = Interface::vtable(&iface);
            let raw = Interface::as_raw(&iface);

            // GetPageIndex(null, 0, null) -> E_POINTER
            assert_eq!((vtbl.GetPageIndex)(raw, std::ptr::null_mut(), 0, std::ptr::null_mut()), E_POINTER);

            // GetPageIndex(null, 0, &cnt) -> S_OK, cnt == 3 (27 items / 9)
            let mut cnt = 99u32;
            assert_eq!((vtbl.GetPageIndex)(raw, std::ptr::null_mut(), 0, &mut cnt), S_OK);
            assert_eq!(cnt, 3);

            // GetPageIndex(buf, 0, &cnt) -> E_INVALIDARG (capacity too small), cnt still written
            let mut buf = [0xDEAD_BEEFu32; 4];
            cnt = 0;
            assert_eq!((vtbl.GetPageIndex)(raw, buf.as_mut_ptr(), 0, &mut cnt), E_INVALIDARG);
            assert_eq!(cnt, 3);
            assert_eq!(buf[0], 0xDEAD_BEEF);

            // GetPageIndex(buf, u32::MAX, &cnt) -> S_OK, writes ONLY `cnt` (3) slots; canary slot 3 untouched!
            assert_eq!((vtbl.GetPageIndex)(raw, buf.as_mut_ptr(), u32::MAX, &mut cnt), S_OK);
            assert_eq!(cnt, 3);
            assert_eq!(&buf[..3], &[0, 9, 18]);
            assert_eq!(buf[3], 0xDEAD_BEEF, "canary slot past page_cnt must never be written");

            // SetPageIndex(null, u32::MAX) -> E_NOTIMPL without dereferencing null
            assert_eq!((vtbl.SetPageIndex)(raw, std::ptr::null(), u32::MAX), E_NOTIMPL);

            // Microsoft TSF UILess contract: Show(FALSE) hides only the TIP's own UI (`IsShown() == FALSE`)
            // and MUST NOT invalidate candidate getters (`GetCount`/`GetSelection`/`GetString`/`GetPageIndex`/`GetCurrentPage`).
            ui.Show(false).unwrap();
            assert!(!ui.IsShown().unwrap().as_bool());
            assert_eq!(iface.GetCount().unwrap(), 27);
            assert_eq!(iface.GetSelection().unwrap(), 10);
            assert_eq!(iface.GetCurrentPage().unwrap(), 1);
            assert_eq!(iface.GetString(0).unwrap().to_string(), "候選0");
            cnt = 0;
            assert_eq!((vtbl.GetPageIndex)(raw, buf.as_mut_ptr(), 4, &mut cnt), S_OK);
            assert_eq!(cnt, 3);
            assert_eq!(&buf[..3], &[0, 9, 18]);
            ui.Show(true).unwrap();
            assert!(ui.IsShown().unwrap().as_bool());

            // After clear_cache() (simulating hide/hide_later while caller retains COM ref):
            obj.clear_cache();
            assert_eq!(iface.GetCount().unwrap(), 0);
            assert_eq!(iface.GetString(0).unwrap_err().code(), E_INVALIDARG);
            assert_eq!(iface.GetSelection().unwrap_err().code(), E_FAIL);
            assert_eq!(iface.GetCurrentPage().unwrap_err().code(), E_FAIL);
            assert!(!ui.IsShown().unwrap().as_bool());
            // Even if a retained COM caller invokes Show(TRUE) after clear_cache(), IsShown stays FALSE.
            ui.Show(true).unwrap();
            assert!(!ui.IsShown().unwrap().as_bool());
        }
    }

    #[derive(Clone, Copy)]
    enum MockBehavior {
        FailBegin,
        LeaveBShowUnchanged,
        InvalidId,
        HostDrawsAndReenter,
        HostDrawsFailInitialUpdate,
    }

    #[implement(ITfUIElementMgr)]
    struct MockMgr {
        behavior: Cell<MockBehavior>,
        next_id: Cell<u32>,
        begin_calls: Cell<u32>,
        update_calls: Cell<u32>,
        end_calls: RefCell<Vec<u32>>,
        reentered_count: Cell<u32>,
        update_reentered_count: Cell<u32>,
        retained: RefCell<Option<ITfCandidateListUIElement>>,
    }

    impl MockMgr {
        fn new(behavior: MockBehavior) -> ComObject<Self> {
            Self {
                behavior: Cell::new(behavior),
                next_id: Cell::new(100),
                begin_calls: Cell::new(0),
                update_calls: Cell::new(0),
                end_calls: RefCell::new(Vec::new()),
                reentered_count: Cell::new(0),
                update_reentered_count: Cell::new(0),
                retained: RefCell::new(None),
            }
            .into()
        }
    }

    impl ITfUIElementMgr_Impl for MockMgr_Impl {
        fn BeginUIElement(
            &self,
            pelement: Ref<'_, ITfUIElement>,
            pbshow: *mut BOOL,
            pdwuielementid: *mut u32,
        ) -> Result<()> {
            self.begin_calls.set(self.begin_calls.get() + 1);
            match self.behavior.get() {
                MockBehavior::FailBegin => Err(Error::from_hresult(E_FAIL)),
                MockBehavior::LeaveBShowUnchanged => {
                    let id = self.next_id.get();
                    self.next_id.set(id + 1);
                    if let Ok(elem) = pelement.ok() {
                        if let Ok(cand) = elem.cast::<ITfCandidateListUIElement>() {
                            *self.retained.borrow_mut() = Some(cand);
                        }
                    }
                    // Intentionally do NOT write `*pbshow`: caller pre-filled TRUE -> DrawD2D.
                    // SAFETY: valid test out pointer.
                    unsafe { *pdwuielementid = id };
                    Ok(())
                }
                MockBehavior::InvalidId => {
                    // Leave `*pdwuielementid` as `TF_INVALID_UIELEMENTID`.
                    // SAFETY: valid test out pointer.
                    unsafe {
                        *pbshow = FALSE;
                        *pdwuielementid = TF_INVALID_UIELEMENTID;
                    }
                    Ok(())
                }
                MockBehavior::HostDrawsAndReenter => {
                    let id = self.next_id.get();
                    self.next_id.set(id + 1);
                    // Synchronously re-enter ITfCandidateListUIElement methods during BeginUIElement!
                    let elem = pelement.ok()?;
                    let cand: ITfCandidateListUIElement = elem.cast()?;
                    // SAFETY: live COM object, exercising synchronous ITfUIElementSink re-entrancy.
                    unsafe {
                        elem.Show(false)?;
                        let cnt = cand.GetCount()?;
                        assert!(cnt > 0);
                        let s0 = cand.GetString(0)?;
                        assert!(!s0.is_empty());
                        let mut pcnt = 0u32;
                        let mut pbuf = [0u32; 5];
                        let vtbl = Interface::vtable(&cand);
                        let raw = Interface::as_raw(&cand);
                        assert_eq!((vtbl.GetPageIndex)(raw, pbuf.as_mut_ptr(), 5, &mut pcnt), S_OK);
                        assert!(pcnt >= 1);
                        assert_eq!(cand.GetSelection()?, 0);
                        assert_eq!(cand.GetCurrentPage()?, 0);
                        assert_ne!(cand.GetUpdatedFlags()?, 0);
                        self.reentered_count.set(self.reentered_count.get() + 1);
                        *self.retained.borrow_mut() = Some(cand);
                        *pbshow = FALSE;
                        *pdwuielementid = id;
                    }
                    Ok(())
                }
                MockBehavior::HostDrawsFailInitialUpdate => {
                    let id = self.next_id.get();
                    self.next_id.set(id + 1);
                    if let Ok(elem) = pelement.ok() {
                        if let Ok(cand) = elem.cast::<ITfCandidateListUIElement>() {
                            *self.retained.borrow_mut() = Some(cand);
                        }
                    }
                    // SAFETY: valid test out pointers.
                    unsafe {
                        *pbshow = FALSE;
                        *pdwuielementid = id;
                    }
                    Ok(())
                }
            }
        }

        fn UpdateUIElement(&self, _dwuielementid: u32) -> Result<()> {
            self.update_calls.set(self.update_calls.get() + 1);
            if matches!(self.behavior.get(), MockBehavior::HostDrawsFailInitialUpdate) {
                return Err(Error::from_hresult(E_FAIL));
            }
            if matches!(self.behavior.get(), MockBehavior::HostDrawsAndReenter) {
                if let Some(cand) = self.retained.borrow().as_ref() {
                    // SAFETY: querying retained live UIElement synchronously inside UpdateUIElement (like CUAS).
                    unsafe {
                        assert_eq!(cand.IsShown()?, FALSE, "TIP UI is hidden under HostDraws");
                        assert!(cand.GetCount()? > 0);
                        assert!(!cand.GetString(0)?.is_empty());
                        assert_ne!(cand.GetUpdatedFlags()?, 0);
                        let _ = cand.GetSelection()?;
                        let _ = cand.GetCurrentPage()?;
                    }
                    self.update_reentered_count.set(self.update_reentered_count.get() + 1);
                }
            }
            Ok(())
        }

        fn EndUIElement(&self, dwuielementid: u32) -> Result<()> {
            self.end_calls.borrow_mut().push(dwuielementid);
            Ok(())
        }

        fn GetUIElement(&self, _dwuielementid: u32) -> Result<ITfUIElement> {
            Err(Error::from_hresult(E_NOTIMPL))
        }

        fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
            Err(Error::from_hresult(E_NOTIMPL))
        }
    }

    fn pump_timers_until(pred: impl Fn() -> bool, max_ms: u64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(max_ms);
        while !pred() && std::time::Instant::now() < deadline {
            let mut msg = MSG::default();
            // SAFETY: pumping this thread's own WM_TIMER messages.
            unsafe {
                if PeekMessageW(&mut msg, None, WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }

    /// W8-07 & Blocker #1 / §3.1: Mock `ITfUIElementMgr` tests for E_FAIL fallback, untouched `pbShow` fallback,
    /// `TF_INVALID_UIELEMENTID` guard, synchronous re-entrancy with `pbShow == FALSE` (including immediate initial
    /// `UpdateUIElement` and `Show(FALSE)` preserving getters), HWND-independent `hide_later` calling `EndUIElement`
    /// once, stale `hide_later` generation protection, and initial `UpdateUIElement` failure fallback.
    #[test]
    fn mock_ui_element_mgr_fallback_reentrancy_and_hide_later_generation() {
        let items = vec![w("你好"), w("泥好")];

        // 1. E_FAIL -> DrawD2D fallback, no EndUIElement.
        end_active();
        let m_fail = MockMgr::new(MockBehavior::FailBegin);
        let iface: ITfUIElementMgr = m_fail.to_interface();
        assert_eq!(update_or_begin(Some(&iface), &items, 0, 0, None), Decision::DrawD2D);
        assert!(!has_active());
        end_active();
        assert!(m_fail.end_calls.borrow().is_empty());

        // 2. Untouched pbShow (pre-filled TRUE) -> DrawD2D, no initial UpdateUIElement, EndUIElement called once on close.
        let m_untouched = MockMgr::new(MockBehavior::LeaveBShowUnchanged);
        let iface: ITfUIElementMgr = m_untouched.to_interface();
        assert_eq!(update_or_begin(Some(&iface), &items, 0, 0, None), Decision::DrawD2D);
        assert_eq!(m_untouched.update_calls.get(), 0, "bshow == TRUE does not trigger spurious initial UpdateUIElement");
        assert!(has_active());
        end_active();
        assert_eq!(*m_untouched.end_calls.borrow(), vec![100]);

        // 3. Invalid ID (TF_INVALID_UIELEMENTID) -> DrawD2D fallback, NEVER calls Update/End on invalid ID.
        let m_inv = MockMgr::new(MockBehavior::InvalidId);
        let iface: ITfUIElementMgr = m_inv.to_interface();
        assert_eq!(update_or_begin(Some(&iface), &items, 0, 0, None), Decision::DrawD2D);
        assert!(!has_active());
        end_active();
        assert!(m_inv.end_calls.borrow().is_empty());

        // 4. pbShow == FALSE + synchronous re-entrancy + immediate initial UpdateUIElement + HWND-independent hide_later.
        let m_uiless = MockMgr::new(MockBehavior::HostDrawsAndReenter);
        let iface: ITfUIElementMgr = m_uiless.to_interface();
        assert_eq!(update_or_begin(Some(&iface), &items, 0, 0, None), Decision::HostDraws);
        assert_eq!(m_uiless.reentered_count.get(), 1, "synchronous sink re-entrancy succeeded without panic");
        assert_eq!(m_uiless.update_calls.get(), 1, "BeginUIElement with pbShow == FALSE must immediately call UpdateUIElement");
        assert_eq!(m_uiless.update_reentered_count.get(), 1, "initial UpdateUIElement served live candidates with IsShown() == FALSE");
        assert!(has_active());

        // Subsequent update calls UpdateUIElement again and preserves IsShown() == FALSE.
        assert_eq!(update_or_begin(Some(&iface), &items, 1, 0, None), Decision::HostDraws);
        assert_eq!(m_uiless.update_calls.get(), 2);
        assert_eq!(m_uiless.update_reentered_count.get(), 2);

        // Simulate OnCompositionTerminated / PollSession::give_up in UILess mode (NO D2D HWND!):
        // clear_cache_now() zeroes cache synchronously BEFORE timer fires!
        clear_cache_now();
        {
            let retained = m_uiless.retained.borrow();
            let cand = retained.as_ref().expect("sink retained COM ref");
            // SAFETY: querying retained COM ref right after clear_cache_now.
            unsafe {
                assert_eq!(cand.GetCount().unwrap(), 0, "cache cleared synchronously before timer");
                assert_eq!(cand.GetString(0).unwrap_err().code(), E_INVALIDARG);
            }
        }
        static D2D_HIDES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        fn count_d2d_hide() {
            D2D_HIDES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        D2D_HIDES.store(0, std::sync::atomic::Ordering::SeqCst);
        schedule_hide_later(count_d2d_hide);
        pump_timers_until(|| !m_uiless.end_calls.borrow().is_empty(), 2000);
        assert_eq!(*m_uiless.end_calls.borrow(), vec![100], "hide_later called EndUIElement exactly once");
        assert_eq!(D2D_HIDES.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!has_active());

        // 5. Stale hide_later generation guard: superseded by newer BeginUIElement MUST NOT close new UIElement!
        assert_eq!(update_or_begin(Some(&iface), &items, 0, 0, None), Decision::HostDraws); // id 101
        clear_cache_now();
        schedule_hide_later(count_d2d_hide);
        // Newer show arrives before timer fires -> bumps generation & cancels old timer.
        assert_eq!(update_or_begin(Some(&iface), &items, 0, 0, None), Decision::HostDraws); // still id 101 updated
        // Pump message loop briefly: stale timer MUST NOT close active UIElement!
        std::thread::sleep(std::time::Duration::from_millis(40));
        pump_timers_until(|| false, 50);
        assert!(has_active(), "stale hide_later MUST NOT close active UIElement");
        assert_eq!(*m_uiless.end_calls.borrow(), vec![100], "no spurious EndUIElement for active id 101");

        // Clean up.
        end_active();
        assert_eq!(*m_uiless.end_calls.borrow(), vec![100, 101]);

        // 6. W8-04/W8-07: `present_ui` with `Decision::DrawD2D` (`pbShow == TRUE`) + failed `show_inner`
        // (`rect: None`) MUST end the orphaned UIElement and clear/zero `uielem::Cache` immediately.
        let m_d2d_fail = MockMgr::new(MockBehavior::LeaveBShowUnchanged);
        let iface_fail: ITfUIElementMgr = m_d2d_fail.to_interface();
        let marker: Vec<u16> = "機密候選字".encode_utf16().collect();
        let (retry_ret, visible) = crate::cand::present_ui(
            Some(&iface_fail),
            crate::cand::Show {
                rect: None,
                owner: HWND::default(),
                doc_mgr: None,
                items: vec![marker],
                selected: Some(0),
                mode: crate::candlayout::Mode::VerticalCand,
                columns: 0,
                keys: 0,
                candidate_first: 0,
                candidate_total: 1,
                key_scheme: 1,
                candidate_size: 0,
                show_settings: false,
                t_out: 0,
                needs_layout_retry: false,
                anchor_span: None,
            },
            None,
        );
        assert!(retry_ret.is_none());
        assert!(!visible, "failed show_inner under DrawD2D must report visible == false (SEC-SM-01)");
        assert_eq!(*m_d2d_fail.end_calls.borrow(), vec![100], "failed show_inner under DrawD2D must call EndUIElement once");
        assert!(!has_active(), "failed show_inner must leave no active UIElement");
        {
            let retained = m_d2d_fail.retained.borrow();
            let cand = retained.as_ref().expect("retained DrawD2D COM ref");
            // SAFETY: querying retained COM ref after failed present_ui.
            unsafe {
                assert_eq!(cand.IsShown().unwrap(), FALSE, "IsShown must be FALSE after failed show_inner");
                assert_eq!(cand.GetCount().unwrap(), 0, "GetCount must be 0 after failed show_inner");
                assert_eq!(cand.GetString(0).unwrap_err().code(), E_INVALIDARG, "GetString(0) must return E_INVALIDARG after failed show_inner");
            }
        }

        // 7. Initial UpdateUIElement failure after BeginUIElement(pbShow == FALSE) must end UIElement,
        // zero cache, and fall back cleanly to Decision::DrawD2D.
        let m_upd_fail = MockMgr::new(MockBehavior::HostDrawsFailInitialUpdate);
        let iface_upd_fail: ITfUIElementMgr = m_upd_fail.to_interface();
        assert_eq!(update_or_begin(Some(&iface_upd_fail), &items, 0, 0, None), Decision::DrawD2D);
        assert_eq!(m_upd_fail.update_calls.get(), 1);
        assert_eq!(*m_upd_fail.end_calls.borrow(), vec![100], "failed initial UpdateUIElement must call EndUIElement once");
        assert!(!has_active(), "failed initial UpdateUIElement must leave no active UIElement");
        {
            let retained = m_upd_fail.retained.borrow();
            let cand = retained.as_ref().expect("retained COM ref");
            // SAFETY: querying retained COM ref after failed initial UpdateUIElement.
            unsafe {
                assert_eq!(cand.IsShown().unwrap(), FALSE);
                assert_eq!(cand.GetCount().unwrap(), 0);
                assert_eq!(cand.GetString(0).unwrap_err().code(), E_INVALIDARG);
            }
        }
    }

    #[test]
    fn synchronous_state_mutating_reentrancy_guards_lifecycle() {
        #[derive(Clone, Copy)]
        enum ReenterMode {
            EndDuringBegin,
            NestedBeginDuringBegin,
            EndDuringUpdate,
            ClearCacheDuringUpdate,
            ReplaceDuringFailingUpdate,
            NormalHostDraws,
        }

        #[implement(ITfUIElementMgr)]
        struct ReentrantMgr {
            mode: Cell<ReenterMode>,
            next_id: Cell<u32>,
            update_calls: Cell<u32>,
            end_calls: RefCell<Vec<u32>>,
            outer_elem: RefCell<Option<ITfCandidateListUIElement>>,
            alt_mgr: RefCell<Option<ITfUIElementMgr>>,
        }

        impl ReentrantMgr {
            fn new(mode: ReenterMode, alt_mgr: Option<ITfUIElementMgr>) -> ComObject<Self> {
                Self {
                    mode: Cell::new(mode),
                    next_id: Cell::new(200),
                    update_calls: Cell::new(0),
                    end_calls: RefCell::new(Vec::new()),
                    outer_elem: RefCell::new(None),
                    alt_mgr: RefCell::new(alt_mgr),
                }
                .into()
            }
        }

        impl ITfUIElementMgr_Impl for ReentrantMgr_Impl {
            fn BeginUIElement(
                &self,
                pelement: Ref<'_, ITfUIElement>,
                pbshow: *mut BOOL,
                pdwuielementid: *mut u32,
            ) -> Result<()> {
                let id = self.next_id.get();
                self.next_id.set(id + 1);
                if let Ok(elem) = pelement.ok() {
                    if let Ok(cand) = elem.cast::<ITfCandidateListUIElement>() {
                        if self.outer_elem.borrow().is_none() {
                            *self.outer_elem.borrow_mut() = Some(cand);
                        }
                    }
                }
                match self.mode.get() {
                    ReenterMode::EndDuringBegin => {
                        end_active();
                    }
                    ReenterMode::NestedBeginDuringBegin => {
                        self.mode.set(ReenterMode::NormalHostDraws);
                        if let Some(alt) = self.alt_mgr.borrow().clone() {
                            let inner_items = vec![w("內層")];
                            assert_eq!(update_or_begin(Some(&alt), &inner_items, 0, 0, None), Decision::HostDraws);
                        }
                    }
                    _ => {}
                }
                // SAFETY: valid test out pointers.
                unsafe {
                    *pbshow = FALSE;
                    *pdwuielementid = id;
                }
                Ok(())
            }

            fn UpdateUIElement(&self, _dwuielementid: u32) -> Result<()> {
                self.update_calls.set(self.update_calls.get() + 1);
                match self.mode.get() {
                    ReenterMode::EndDuringUpdate => {
                        self.mode.set(ReenterMode::NormalHostDraws);
                        end_active();
                        Ok(())
                    }
                    ReenterMode::ClearCacheDuringUpdate => {
                        self.mode.set(ReenterMode::NormalHostDraws);
                        clear_cache_now();
                        Ok(())
                    }
                    ReenterMode::ReplaceDuringFailingUpdate => {
                        self.mode.set(ReenterMode::NormalHostDraws);
                        if let Some(alt) = self.alt_mgr.borrow().clone() {
                            let inner_items = vec![w("替換")];
                            assert_eq!(update_or_begin(Some(&alt), &inner_items, 0, 0, None), Decision::HostDraws);
                        }
                        Err(Error::from_hresult(E_FAIL))
                    }
                    _ => Ok(()),
                }
            }

            fn EndUIElement(&self, dwuielementid: u32) -> Result<()> {
                self.end_calls.borrow_mut().push(dwuielementid);
                Ok(())
            }

            fn GetUIElement(&self, _dwuielementid: u32) -> Result<ITfUIElement> {
                Err(Error::from_hresult(E_NOTIMPL))
            }

            fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
                Err(Error::from_hresult(E_NOTIMPL))
            }
        }

        let items = vec![w("外層A"), w("外層B")];

        // 1. Re-entrant end_active() during BeginUIElement -> closes orphan, zeroes cache, returns Stale, no UpdateUIElement.
        end_active();
        let m1 = ReentrantMgr::new(ReenterMode::EndDuringBegin, None);
        let iface1: ITfUIElementMgr = m1.to_interface();
        assert_eq!(update_or_begin(Some(&iface1), &items, 0, 0, None), Decision::Stale);
        assert_eq!(m1.update_calls.get(), 0, "orphaned BeginUIElement must not fire UpdateUIElement");
        assert_eq!(*m1.end_calls.borrow(), vec![200], "orphaned BeginUIElement must be ended immediately");
        assert!(!has_active());
        unsafe {
            assert_eq!(m1.outer_elem.borrow().as_ref().unwrap().GetCount().unwrap(), 0);
        }

        // 2. Nested update_or_begin() during BeginUIElement -> preserves newer active element, closes & zeroes outer orphan.
        let m_inner = ReentrantMgr::new(ReenterMode::NormalHostDraws, None);
        let iface_inner: ITfUIElementMgr = m_inner.to_interface();
        let m2 = ReentrantMgr::new(ReenterMode::NestedBeginDuringBegin, Some(iface_inner));
        let iface2: ITfUIElementMgr = m2.to_interface();
        assert_eq!(update_or_begin(Some(&iface2), &items, 0, 0, None), Decision::Stale);
        assert_eq!(*m2.end_calls.borrow(), vec![200], "outer orphan ended without overwriting inner active");
        assert!(m_inner.end_calls.borrow().is_empty(), "inner active element must remain live");
        assert!(has_active());
        unsafe {
            assert_eq!(m2.outer_elem.borrow().as_ref().unwrap().GetCount().unwrap(), 0);
            assert_eq!(active_element_for_test().unwrap().GetString(0).unwrap().to_string(), "內層");
        }
        end_active();
        assert_eq!(*m_inner.end_calls.borrow(), vec![200]);

        // 3. Re-entrant end_active() during initial UpdateUIElement -> returns Stale (never HostDraws).
        let m3 = ReentrantMgr::new(ReenterMode::EndDuringUpdate, None);
        let iface3: ITfUIElementMgr = m3.to_interface();
        assert_eq!(update_or_begin(Some(&iface3), &items, 0, 0, None), Decision::Stale);
        assert_eq!(*m3.end_calls.borrow(), vec![200]);
        assert!(!has_active());

        // 4. Re-entrant clear_cache_now() (hide_later) during initial UpdateUIElement -> returns Stale.
        let m4 = ReentrantMgr::new(ReenterMode::ClearCacheDuringUpdate, None);
        let iface4: ITfUIElementMgr = m4.to_interface();
        assert_eq!(update_or_begin(Some(&iface4), &items, 0, 0, None), Decision::Stale);
        end_active();
        assert_eq!(*m4.end_calls.borrow(), vec![200]);

        // 5. Re-entrant replacement during failing initial UpdateUIElement -> does NOT tear down newer replacement.
        let m_rep = ReentrantMgr::new(ReenterMode::NormalHostDraws, None);
        let iface_rep: ITfUIElementMgr = m_rep.to_interface();
        let m5 = ReentrantMgr::new(ReenterMode::ReplaceDuringFailingUpdate, Some(iface_rep));
        let iface5: ITfUIElementMgr = m5.to_interface();
        assert_eq!(update_or_begin(Some(&iface5), &items, 0, 0, None), Decision::Stale);
        assert_eq!(*m5.end_calls.borrow(), vec![200], "old element ended when replaced");
        assert!(m_rep.end_calls.borrow().is_empty(), "replacement element must not be destroyed by stale Err");
        assert!(has_active());
        unsafe {
            assert_eq!(active_element_for_test().unwrap().GetString(0).unwrap().to_string(), "替換");
        }
        end_active();
        assert_eq!(*m_rep.end_calls.borrow(), vec![200]);

        // 6. Same-ITfUIElementMgr nested `update_or_begin()` during UpdateUIElement (both Ok and Err):
        //    Existing::Same MUST bump `ACTIVE.gen` so outer call returns `Decision::Stale` and never
        //    tears down the live inner update on outer Err or overwrites D2D on outer Ok.
        #[derive(Clone, Copy)]
        enum SameMgrMode {
            Normal,
            NestedUpdateReturnOk,
            NestedUpdateReturnErr,
            ReenterEndDuringEnd,
        }
        #[implement(ITfUIElementMgr)]
        struct SameMgr {
            mode: Cell<SameMgrMode>,
            host_draws: Cell<bool>,
            self_iface: RefCell<Option<ITfUIElementMgr>>,
            end_calls: RefCell<Vec<u32>>,
        }
        impl ITfUIElementMgr_Impl for SameMgr_Impl {
            fn BeginUIElement(
                &self,
                _pelement: Ref<'_, ITfUIElement>,
                pbshow: *mut BOOL,
                pdwuielementid: *mut u32,
            ) -> Result<()> {
                // SAFETY: valid test out pointers.
                unsafe {
                    *pbshow = BOOL::from(!self.host_draws.get());
                    *pdwuielementid = 300;
                }
                Ok(())
            }
            fn UpdateUIElement(&self, _dwuielementid: u32) -> Result<()> {
                match self.mode.get() {
                    SameMgrMode::NestedUpdateReturnOk => {
                        self.mode.set(SameMgrMode::Normal);
                        let me = self.self_iface.borrow().clone().unwrap();
                        let inner = vec![w("同Mgr新版")];
                        let want = if self.host_draws.get() { Decision::HostDraws } else { Decision::DrawD2D };
                        assert_eq!(update_or_begin(Some(&me), &inner, 0, 0, None), want);
                        Ok(())
                    }
                    SameMgrMode::NestedUpdateReturnErr => {
                        self.mode.set(SameMgrMode::Normal);
                        let me = self.self_iface.borrow().clone().unwrap();
                        let inner = vec![w("同Mgr保活")];
                        assert_eq!(update_or_begin(Some(&me), &inner, 0, 0, None), Decision::HostDraws);
                        Err(Error::from_hresult(E_FAIL))
                    }
                    SameMgrMode::ReenterEndDuringEnd => Err(Error::from_hresult(E_FAIL)),
                    SameMgrMode::Normal => Ok(()),
                }
            }
            fn EndUIElement(&self, dwuielementid: u32) -> Result<()> {
                self.end_calls.borrow_mut().push(dwuielementid);
                if matches!(self.mode.get(), SameMgrMode::ReenterEndDuringEnd) {
                    self.mode.set(SameMgrMode::Normal);
                    // Simulate synchronous re-entrant Deactivate / end_active() inside EndUIElement.
                    end_active();
                }
                Ok(())
            }
            fn GetUIElement(&self, _dwuielementid: u32) -> Result<ITfUIElement> {
                Err(Error::from_hresult(E_NOTIMPL))
            }
            fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
                Err(Error::from_hresult(E_NOTIMPL))
            }
        }

        // 6a. Same-mgr nested update during HostDraws initial UpdateUIElement returning Ok -> outer returns Stale.
        let sm_obj = ComObject::new(SameMgr {
            mode: Cell::new(SameMgrMode::NestedUpdateReturnOk),
            host_draws: Cell::new(true),
            self_iface: RefCell::new(None),
            end_calls: RefCell::new(Vec::new()),
        });
        let sm_iface: ITfUIElementMgr = sm_obj.to_interface();
        *sm_obj.self_iface.borrow_mut() = Some(sm_iface.clone());
        assert_eq!(update_or_begin(Some(&sm_iface), &items, 0, 0, None), Decision::Stale);
        assert!(has_active());
        assert!(sm_obj.end_calls.borrow().is_empty());
        unsafe {
            assert_eq!(active_element_for_test().unwrap().GetString(0).unwrap().to_string(), "同Mgr新版");
        }

        // 6b. Same-mgr nested update during Existing::Same UpdateUIElement returning Err -> outer returns Stale, keeps live element.
        sm_obj.mode.set(SameMgrMode::NestedUpdateReturnErr);
        assert_eq!(update_or_begin(Some(&sm_iface), &items, 0, 0, None), Decision::Stale);
        assert!(has_active(), "stale outer Err must NOT end the live same-mgr nested update");
        assert!(sm_obj.end_calls.borrow().is_empty());
        unsafe {
            assert_eq!(active_element_for_test().unwrap().GetString(0).unwrap().to_string(), "同Mgr保活");
        }

        // 6c. Re-entrant end_active() inside EndUIElement triggered by failing UpdateUIElement -> returns Stale (not DrawD2D).
        sm_obj.mode.set(SameMgrMode::ReenterEndDuringEnd);
        assert_eq!(update_or_begin(Some(&sm_iface), &items, 0, 0, None), Decision::Stale);
        assert!(!has_active());
        assert_eq!(*sm_obj.end_calls.borrow(), vec![300]);

        // 6d. Existing::Different re-entrant end_active() inside EndUIElement -> returns Stale without calling BeginUIElement on new mgr.
        sm_obj.mode.set(SameMgrMode::Normal);
        assert_eq!(update_or_begin(Some(&sm_iface), &items, 0, 0, None), Decision::HostDraws);
        sm_obj.mode.set(SameMgrMode::ReenterEndDuringEnd);
        let m_never = ReentrantMgr::new(ReenterMode::NormalHostDraws, None);
        let iface_never: ITfUIElementMgr = m_never.to_interface();
        assert_eq!(update_or_begin(Some(&iface_never), &items, 0, 0, None), Decision::Stale);
        assert!(!has_active(), "re-entrancy in Existing::Different EndUIElement must abort before BeginUIElement");
        assert_eq!(m_never.update_calls.get(), 0);
        *sm_obj.self_iface.borrow_mut() = None;
    }
}
