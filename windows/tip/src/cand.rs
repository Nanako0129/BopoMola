//! The candidate window and prediction bar (docs/spec/windows-tip.md §3.15, §4.3; WIN-W8 §1.2–1.4):
//! a layered Win32 popup in the host app's own process, drawn with Direct2D and DirectWrite, coordinated
//! with `ITfCandidateListUIElement` UILess mode (`uielem.rs`).
//!
//! Security & R2 invariants (W8-01, W8-02, W8-04, W8-07):
//! - Zero `GWLP_USERDATA`, zero `cbWndExtra`, zero `SetPropW`, NEVER `ChangeWindowMessageFilter(Ex)`,
//!   NEVER pointer-bearing `WM_USER`/`WM_APP`.
//! - `WS_EX_NOACTIVATE` + `WM_MOUSEACTIVATE => MA_NOACTIVATE` so clicking never steals focus.
//! - Hover redraw cache (`HoverSnap`) and `Show` omit `Debug` and overwrite every `u16` candidate unit
//!   with `0` (`clear_and_zero()`) synchronously on every hide, `hide_later`, destroy, `WM_NCDESTROY`,
//!   failure, drop, and panic path.
//! - `Frame::new(w, h)` strictly enforces `1..=MAX_FRAME_DIM (8192)`.
//! - Before dispatching any `ActionCb` (including `launch_settings()`), `STATE` `RefCell` borrow is dropped
//!   and a `Cell<bool>` `DISPATCHING` re-entrancy guard prevents nested callback panic.
//! - `hide_later()` zeroes both UILess and D2D caches synchronously and schedules an HWND-independent
//!   generation-guarded `SetTimer(None, ...)` via `uielem::schedule_hide_later` so UILess mode (`bshow == FALSE`,
//!   no D2D `HWND`) always ends its UIElement once outside the edit session without closing newer UIElements.

use crate::candlayout::{FooterSpec, Metrics, Mode};
#[cfg(windows)]
use crate::candlayout::{self, CandLayout, ControlsLayout, HitRegion, HitTarget, Rect, ScrollDotsLayout, MAX_FRAME_DIM};
#[cfg(windows)]
use crate::dll;
#[cfg(windows)]
use crate::guard;
#[cfg(windows)]
use crate::layout_retry::CompAnchorCache;
#[cfg(windows)]
use crate::poll;
#[cfg(windows)]
use crate::timing;
#[cfg(windows)]
use crate::uielem;
use shanjie_win_proto::user_words;
#[cfg(windows)]
use shanjie_win_proto::ClientConfig;
use shanjie_win_proto::Out;
#[cfg(windows)]
use std::cell::{Cell, RefCell};
#[cfg(windows)]
use std::ffi::{c_void, OsString};
#[cfg(windows)]
use std::mem::ManuallyDrop;
#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;
#[cfg(windows)]
use std::rc::Rc;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
#[cfg(windows)]
use std::sync::{Mutex, Once, OnceLock, PoisonError};
#[cfg(windows)]
use windows::core::{w, BOOL, PCWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F};
#[cfg(windows)]
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_DEBUG_LEVEL_NONE, D2D1_DRAW_TEXT_OPTIONS, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
#[cfg(windows)]
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
#[cfg(windows)]
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
#[cfg(windows)]
use windows::Win32::System::Threading::GetCurrentThreadId;
#[cfg(windows)]
use windows::Win32::UI::Accessibility::NotifyWinEvent;
#[cfg(windows)]
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
#[cfg(windows)]
use windows::Win32::UI::TextServices::{ITfComposition, ITfContext, ITfDocumentMgr, ITfUIElementMgr, TF_DEFAULT_SELECTION, TF_SELECTION};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetAncestor, GetGUIThreadInfo, GetWindowThreadProcessId, IsWindow, IsWindowVisible, RegisterClassExW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    CS_IME, EVENT_OBJECT_IME_CHANGE, EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, GA_ROOT, GUITHREADINFO, HWND_TOPMOST, MA_NOACTIVATE, OBJID_CLIENT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_SETTINGCHANGE,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// Maximum rows shown in the single-column candidate window (the nine numbered cells).
pub(crate) const MAX_VISIBLE_ROWS: usize = 9;

/// Single UTF-16 shortcut label for candidate index `0..9` under `Out.candidate_keys`: the digits, or the letters in upper case as on the keycaps.
/// `None` for `idx >= 9`.
pub(crate) fn candidate_label(keys: u8, idx: usize) -> Option<[u16; 1]> {
    let labels: &[u8; MAX_VISIBLE_ROWS] = if keys == 1 { b"ASDFGHJKL" } else { b"123456789" };
    labels.get(idx).map(|c| [u16::from(*c)])
}

/// Bounds a single-column candidate list to at most `MAX_VISIBLE_ROWS` rows and clamps `selected` into `0..count`.
pub(crate) fn visible_bounds(len: usize, selected: usize) -> Option<(usize, usize)> {
    let count = len.min(MAX_VISIBLE_ROWS);
    if count == 0 {
        return None;
    }
    Some((count, selected.min(count - 1)))
}

/// `WM_MOUSELEAVE` (`WinUser.h`, `0x02A3`).
#[cfg(windows)]
const WM_MOUSELEAVE: u32 = 0x02A3;

// ---- sizes and colours (docs/spec/windows-tip.md §4.3) ----

/// The window class: the acceptance run finds the window by this name.
#[cfg(windows)]
const CLASS_NAME: PCWSTR = w!("ShanjieDevCandidate");
/// The font: the system UI font of Traditional Chinese Windows, taken from the system collection only (no font file loader, no path, no variable).
#[cfg(windows)]
const FONT: PCWSTR = w!("Microsoft JhengHei UI");
#[cfg(windows)]
const LOCALE: PCWSTR = w!("zh-TW");
/// A text wider than the window is cut at a character with an ellipsis.
#[cfg(windows)]
const TRIM: DWRITE_TRIMMING = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };

/// 24-bit neutral-grey palette of Microsoft Zhuyin measured in §4.3, plus §4.3 footer divider colours (`#EFEBEF` light / `#393C39` dark).
#[cfg(windows)]
struct Theme {
    window: u32,
    border: u32,
    selected: u32,
    hover: u32,
    bar: u32,
    text: u32,
    number: u32,
    number_selected: u32,
    divider: u32,
    icon: u32,
    icon_disabled: u32,
    dot_inactive: u32,
}

#[cfg(windows)]
const LIGHT: Theme = Theme {
    window: 0xF9F9F9,
    border: 0xEAEAEA,
    selected: 0xF0F0F0,
    hover: 0xF3F3F3,
    bar: 0x0067C0,
    text: 0x1A1A1A,
    number: 0x5F5F5F,
    number_selected: 0x5B5B5B,
    divider: 0xEFEBEF,
    icon: 0x5F5F5F,
    icon_disabled: 0xBFBFBF,
    dot_inactive: 0xC8C8C8,
};

#[cfg(windows)]
const DARK: Theme = Theme {
    window: 0x2C2C2C,
    border: 0x1F1F1F,
    selected: 0x383838,
    hover: 0x333333,
    bar: 0x4CC2FF,
    text: 0xFFFFFF,
    number: 0xCFCFCF,
    number_selected: 0xD2D2D2,
    divider: 0x393C39,
    icon: 0xCFCFCF,
    icon_disabled: 0x626262,
    dot_inactive: 0x606060,
};

#[cfg(windows)]
fn color(rgb: u32) -> D2D1_COLOR_F {
    let c = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a: 1.0 }
}

#[cfg(windows)]
fn rect_f(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left as f32, top: r.top as f32, right: r.right as f32, bottom: r.bottom as f32 }
}

/// Constructs `windows_numerics::Vector2` (`[f32; 2]`) without adding a new crate dependency to `Cargo.lock`.
#[cfg(windows)]
fn origin<T>(x: f32, y: f32) -> T {
    const { assert!(std::mem::size_of::<T>() == 8) };
    // SAFETY: `T` is `windows_numerics::Vector2` (two `f32`, `repr(C)`, X then Y) at every call site.
    unsafe { std::mem::transmute_copy(&[x, y]) }
}

#[cfg(windows)]
fn rounded(r: Rect, radius: i32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: rect_f(r), radiusX: radius.max(0) as f32, radiusY: radius.max(0) as f32 }
}

/// `AppsUseLightTheme` of `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`: -1 unread, 0 dark, 1 light.
#[cfg(windows)]
static LIGHT_THEME: AtomicI8 = AtomicI8::new(-1);

#[cfg(windows)]
fn light_theme() -> bool {
    match LIGHT_THEME.load(Ordering::Relaxed) {
        -1 => {
            let mut data = 1u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            // SAFETY: `data` and `size` are live locals sized for one DWORD; strings are NUL-terminated literals.
            let rc = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                    w!("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&mut data as *mut u32).cast::<c_void>()),
                    Some(&mut size),
                )
            };
            let light = rc.is_err() || data != 0;
            LIGHT_THEME.store(light as i8, Ordering::Relaxed);
            light
        }
        v => v == 1,
    }
}

// ---- what the key / poll handler hands over ----

/// Cached once per host process via `GetModuleFileNameW(None, ...)` (AppContainer-safe, zero per-key OS calls).
#[cfg(windows)]
pub fn host_is_browser() -> bool {
    static IS_BROWSER: OnceLock<bool> = OnceLock::new();
    *IS_BROWSER.get_or_init(|| {
        let mut cap = 512usize;
        loop {
            let mut buf = vec![0u16; cap];
            // SAFETY: `buf` holds `cap` UTF-16 units; `None` queries this host executable.
            let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
            if n == 0 {
                return false;
            }
            if n < cap {
                let path = OsString::from_wide(&buf[..n]);
                let base = std::path::Path::new(&path).file_name().and_then(|s| s.to_str()).unwrap_or("");
                return poll::is_browser_exe(base);
            }
            if cap >= 65536 {
                return false;
            }
            cap *= 2;
        }
    })
}

/// What `Show` takes from an `Out`, apart from its Windows types so that every platform can test it. No `Debug` (W8-04).
struct Cells {
    items: Vec<Vec<u16>>,
    selected: Option<usize>,
    mode: Mode,
    columns: u8,
    keys: u8,
    candidate_first: u32,
    candidate_total: u32,
}

impl Cells {
    /// `mode` and `selected` are `candlayout::mode_of(out)`.
    fn of(out: &Out, mode: Mode, selected: Option<usize>) -> Self {
        Self {
            items: out.candidates.clone(),
            selected,
            mode,
            columns: out.candidate_columns,
            keys: out.candidate_keys,
            candidate_first: out.candidate_first,
            candidate_total: out.candidate_total,
        }
    }
}

/// One update of the popup window / UILess element, built inside an edit session (`capture`) and presented outside it.
/// Intentionally omits `Debug` and zeroes candidate buffers on `Drop` (R2 / W8-04).
#[cfg(windows)]
pub struct Show {
    /// Anchor text rectangle from `GetTextExt` (active span's first scalar, falling back to full composition; `None` if unavailable; UILess can still present when `selected.is_some()`).
    pub rect: Option<RECT>,
    /// Window from `ITfContextView::GetWnd` (only used when belonging to this thread).
    pub owner: HWND,
    /// Document manager for `ITfCandidateListUIElement::GetDocumentMgr`.
    pub doc_mgr: Option<ITfDocumentMgr>,
    pub items: Vec<Vec<u16>>,
    /// `None` for passive prediction row (never opens UIElement); `Some(i)` for candidate window or entered prediction row.
    pub selected: Option<usize>,
    pub mode: Mode,
    pub columns: u8,
    /// `Out.candidate_keys`: which labels the numbered cells get.
    pub keys: u8,
    pub candidate_first: u32,
    pub candidate_total: u32,
    pub key_scheme: u8,
    /// User candidate window size preset (`0` standard 100%, `1` large 115%, `2` extra-large 130%).
    pub candidate_size: u8,
    /// Whether the settings gear button is permitted by the caller token (W8-01).
    pub show_settings: bool,
    /// When the `Out` arrived (`timing::now_us`): event 66 starts there.
    pub t_out: u64,
    /// True when `capture` fell back (`CompAnchorCache`, `GetGUIThreadInfo`, or `rect == None`) and needs `OnLayoutChange` retry.
    pub needs_layout_retry: bool,
    /// Precomputed pure UTF-16 anchor `(start, len)` for `OnLayoutChange` -> `ASYNC_READ` re-query (zero text, R2).
    pub anchor_span: Option<(u32, u32)>,
}

#[cfg(windows)]
impl Show {
    /// Immediately zeroes and empties all UTF-16 candidate buffers (safe inside edit sessions).
    pub(crate) fn clear_and_zero_items(&mut self) {
        for item in &mut self.items {
            uielem::zero_u16_slice(item.as_mut_slice());
        }
        self.items.clear();
        self.needs_layout_retry = false;
        self.anchor_span = None;
    }
}

#[cfg(windows)]
impl Drop for Show {
    fn drop(&mut self) {
        self.clear_and_zero_items();
    }
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum GuiCaret {
    Hit(RECT, HWND),
    PasswordBlocked,
    None,
}

#[cfg(windows)]
pub(crate) fn gui_thread_caret_from_info(tid: u32, gui: &GUITHREADINFO) -> GuiCaret {
    // SAFETY: plain read-only queries on window handle validated for existence and current-thread ownership.
    unsafe {
        if gui.hwndCaret.0.is_null()
            || !IsWindow(Some(gui.hwndCaret)).as_bool()
            || GetWindowThreadProcessId(gui.hwndCaret, None) != tid
        {
            return GuiCaret::None;
        }
        if crate::privacy_gate::hwnd_is_edit_password(gui.hwndCaret) {
            return GuiCaret::PasswordBlocked;
        }
        if !candlayout::rect_usable(gui.rcCaret.left, gui.rcCaret.top, gui.rcCaret.right, gui.rcCaret.bottom) {
            return GuiCaret::None;
        }
        let mut tl = POINT { x: gui.rcCaret.left, y: gui.rcCaret.top };
        let mut br = POINT { x: gui.rcCaret.right, y: gui.rcCaret.bottom };
        if !ClientToScreen(gui.hwndCaret, &mut tl).as_bool() || !ClientToScreen(gui.hwndCaret, &mut br).as_bool() {
            return GuiCaret::None;
        }
        if !candlayout::rect_usable(tl.x, tl.y, br.x, br.y) {
            return GuiCaret::None;
        }
        GuiCaret::Hit(RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y }, gui.hwndCaret)
    }
}

#[cfg(windows)]
fn gui_thread_caret() -> GuiCaret {
    // SAFETY: plain thread-local GUI thread info query.
    unsafe {
        let tid = GetCurrentThreadId();
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut gui).is_err() {
            return GuiCaret::None;
        }
        gui_thread_caret_from_info(tid, &gui)
    }
}

/// Read inside an edit session: applies the shared `BrowserFirstSyllable`, 5-scope password/PIN, and Win32
/// Edit/RichEdit `ES_PASSWORD` gates (WIN-W4 F8 / W8-04; `PRIVATE_ONLY` codes `4/5/6/60/61` still show the window),
/// captures `doc_mgr` and `GetTextExt` with fallback to `CompAnchorCache` and same-thread `GetGUIThreadInfo`.
/// Returns `None` when neither D2D nor UILess may show.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn capture(
    ec: u32,
    ctx: &ITfContext,
    composition: Option<&ITfComposition>,
    out: &Out,
    cfg: &ClientConfig,
    t_out: u64,
    suppress_cand: bool,
    anchor_cache: &mut CompAnchorCache,
) -> Option<Show> {
    if suppress_cand {
        return None;
    }
    let (mode, selected) = candlayout::mode_of(out)?;
    if poll::hides_first_syllable_row(cfg, out, host_is_browser()) {
        return None;
    }
    // SAFETY: live interfaces; out parameters are locals.
    unsafe {
        // Shared password/PIN & Edit/RichEdit ES_PASSWORD gate for BOTH D2D popup and ITfUIElementMgr (WIN-W4 F8 / W8-04).
        if crate::privacy_gate::classify_context_edit(ctx) == crate::privacy_gate::HwndEditKind::Password {
            return None;
        }
        let doc_mgr = ctx.GetDocumentMgr().ok();
        let ctx_key = crate::tip::com_identity_key(ctx);

        let (rect, owner, needs_layout_retry, anchor_span) = if let Some(composition) = composition {
            let range = composition.GetRange().ok()?;
            if crate::privacy_gate::sample_range(ec, ctx, &range, false).suppress_cand {
                return None;
            }
            let anchor_span = candlayout::anchor_span(out);
            let comp_key = crate::tip::com_identity_key(composition);

            let mut primary: Option<(RECT, HWND)> = None;
            if let Ok(view) = ctx.GetActiveView() {
                let mut r = RECT::default();
                let mut clipped = BOOL(0);
                if let Some((start, len)) = anchor_span {
                    if let Some(sub) = crate::doc::sub_range(ec, &range, start, len) {
                        if view.GetTextExt(ec, &sub, &mut r, &mut clipped).is_ok()
                            && candlayout::rect_usable(r.left, r.top, r.right, r.bottom)
                        {
                            primary = Some((r, view.GetWnd().unwrap_or_default()));
                        }
                    }
                }
                if primary.is_none() {
                    r = RECT::default();
                    clipped = BOOL(0);
                    if view.GetTextExt(ec, &range, &mut r, &mut clipped).is_ok()
                        && candlayout::rect_usable(r.left, r.top, r.right, r.bottom)
                    {
                        primary = Some((r, view.GetWnd().unwrap_or_default()));
                    }
                }
            }

            let (rect, owner, needs_layout_retry) = if let Some((r, owner)) = primary {
                anchor_cache.record(
                    comp_key,
                    ctx_key,
                    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                    owner.0 as usize,
                );
                (Some(r), owner, false)
            } else if let Some((cached_rect, owner_raw)) = anchor_cache.get(comp_key, ctx_key) {
                (
                    Some(RECT {
                        left: cached_rect.left,
                        top: cached_rect.top,
                        right: cached_rect.right,
                        bottom: cached_rect.bottom,
                    }),
                    HWND(owner_raw as *mut c_void),
                    true,
                )
            } else {
                match gui_thread_caret() {
                    GuiCaret::Hit(r, hwnd) => (Some(r), hwnd, true),
                    GuiCaret::PasswordBlocked => return None,
                    GuiCaret::None => (None, HWND::default(), true),
                }
            };
            (rect, owner, needs_layout_retry, anchor_span)
        } else {
            // S0 candidate popup (symbol menu with empty composition): requires active selection (`selected.is_some()`),
            // fail-closed `GetSelection` + `privacy_gate::sample_context` before any `GetTextExt` or `gui_thread_caret()`,
            // and skips `CompAnchorCache` / `LayoutRetry` (SYMBOL-MENU-1 §2.3).
            selected?;
            struct SelGuard([TF_SELECTION; 1]);
            impl Drop for SelGuard {
                fn drop(&mut self) {
                    // SAFETY: `self.0[0].range` was initialized by `Default` or filled by `GetSelection` and is dropped once.
                    unsafe { ManuallyDrop::drop(&mut self.0[0].range) };
                }
            }
            let mut sel = SelGuard([TF_SELECTION::default()]);
            let mut fetched = 0u32;
            if ctx.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel.0, &mut fetched).is_err() || fetched == 0 {
                return None;
            }
            let range = sel.0[0].range.as_ref()?.clone();
            drop(sel);
            if crate::privacy_gate::sample_context(ec, ctx, Some(&range)).suppress_cand {
                return None;
            }
            let mut primary: Option<(RECT, HWND)> = None;
            if let Ok(view) = ctx.GetActiveView() {
                let mut r = RECT::default();
                let mut clipped = BOOL(0);
                if view.GetTextExt(ec, &range, &mut r, &mut clipped).is_ok()
                    && candlayout::rect_usable(r.left, r.top, r.right, r.bottom)
                {
                    primary = Some((r, view.GetWnd().unwrap_or_default()));
                }
            }
            let (rect, owner) = if let Some((r, owner)) = primary {
                (Some(r), owner)
            } else {
                match gui_thread_caret() {
                    GuiCaret::Hit(r, hwnd) => (Some(r), hwnd),
                    GuiCaret::PasswordBlocked => return None,
                    GuiCaret::None => (None, HWND::default()),
                }
            };
            (rect, owner, false, None)
        };

        // Passive prediction rows never use UILess; if no text rect is available, nothing can be drawn.
        if selected.is_none() && rect.is_none() {
            return None;
        }
        let Cells { items, selected, mode, columns, keys, candidate_first, candidate_total } = Cells::of(out, mode, selected);
        Some(Show {
            rect,
            owner,
            doc_mgr,
            items,
            selected,
            mode,
            columns,
            keys,
            candidate_first,
            candidate_total,
            key_scheme: cfg.key_scheme,
            candidate_size: cfg.candidate_size,
            show_settings: crate::tip::can_launch_settings(),
            t_out,
            needs_layout_retry,
            anchor_span,
        })
    }
}

/// What the compact bar below the composition says (docs/spec/windows-tip.md §3.15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    /// An English run is open: Space breaks it off.
    EnglishBreak,
    /// Part of the composition is marked: Enter adds it to the user's words and does not send the text.
    Marking,
    /// What became of the marked word: `Out::user_word_result`, not 0.
    WordResult(u8),
}

impl Hint {
    pub fn text(self) -> &'static str {
        match self {
            Hint::EnglishBreak => "空白：英文斷開",
            Hint::Marking => user_words::MARKING_HINT,
            Hint::WordResult(code) => user_words::result_hint(code).unwrap_or_default(),
        }
    }
}

/// The compact hint bar. Built inside an edit session and
/// drawn after it while keeping `page_keys_open == false` / `sel_open == false` in `TextService`.
#[cfg(windows)]
pub struct HintShow {
    pub hint: Hint,
    pub rect: RECT,
    pub owner: HWND,
    pub t_out: u64,
    /// User candidate window size preset (`0..=2`), applied to hint bar layout/font too.
    pub candidate_size: u8,
}

/// Captures the composition's screen rectangle for the hint bar, suppressing `GetTextExt` in password/PIN
/// fields, Win32 Edit/RichEdit `ES_PASSWORD` controls, and fail-closed `InputScope` errors via `privacy_gate`
/// (preserving initial `E_FAIL` allowance via `HwndEditKind::allows_initial_e_fail()` for `RichEditNonPassword`
/// and `WordDocCanvas` so Notepad and Word still show the hint).
#[cfg(windows)]
pub fn capture_hint(hint: Hint, ec: u32, ctx: &ITfContext, composition: &ITfComposition, t_out: u64, suppress_cand: bool, candidate_size: u8) -> Option<HintShow> {
    if suppress_cand {
        return None;
    }
    // SAFETY: live interfaces inside an edit session; `rect` and `clipped` are stack locals.
    unsafe {
        let edit_kind = crate::privacy_gate::classify_context_edit(ctx);
        if edit_kind == crate::privacy_gate::HwndEditKind::Password {
            return None;
        }
        let allow_e_fail = edit_kind.allows_initial_e_fail();
        let range = composition.GetRange().ok()?;
        if crate::privacy_gate::sample_range(ec, ctx, &range, allow_e_fail).blocks_hint() {
            return None;
        }
        let view = ctx.GetActiveView().ok()?;
        let mut rect = RECT::default();
        let mut clipped = BOOL(0);
        view.GetTextExt(ec, &range, &mut rect, &mut clipped).ok()?;
        let owner = view.GetWnd().unwrap_or_default();
        Some(HintShow { hint, rect, owner, t_out, candidate_size })
    }
}

/// Pure predicate for password and PIN `InputScope` numeric values (derived from `privacy_gate::classify_scopes`).
pub(crate) fn is_password_scope_id(scope: i32) -> bool {
    crate::privacy_gate::classify_scopes(&[scope]).suppress_cand
}

// ---- mouse & wheel actions dispatched from wnd_proc to TextService ----

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CandAction {
    Pick(u32),
    Page(i8),
    Expand { vertical: bool },
    Settings,
}

#[cfg(windows)]
pub type ActionCb = Rc<dyn Fn(CandAction)>;

/// What `draw_mode` draws, but for the pointer. Kept while visible for the hover highlight: a redraw draws the same thing as the first time, labels
/// included. No `Debug`; zeroes every `u16` on clear/drop (W8-04).
#[derive(Clone)]
struct HoverSnap {
    items: Vec<Vec<u16>>,
    mode: Mode,
    selected: Option<usize>,
    keys: u8,
    footer: FooterSpec,
    metrics: Metrics,
    light: bool,
    work_w: i32,
    work_h: i32,
    x: i32,
    y: i32,
}

impl HoverSnap {
    /// The label of cell `idx` among the nine: the key that picks it, or the Tab glyph on the first cell of a prediction row that is only shown.
    fn label(&self, idx: usize) -> Option<[u16; 1]> {
        if self.selected.is_none() && !self.mode.is_candidate_window() {
            return (idx == 0).then_some(TAB_GLYPH);
        }
        candidate_label(self.keys, idx)
    }

    #[cfg(windows)]
    fn clear_and_zero(&mut self) {
        for item in &mut self.items {
            uielem::zero_u16_slice(item.as_mut_slice());
            item.clear();
            item.shrink_to_fit();
        }
        self.items.clear();
        self.items.shrink_to_fit();
    }
}

#[cfg(windows)]
impl Drop for HoverSnap {
    fn drop(&mut self) {
        self.clear_and_zero();
    }
}

#[cfg(windows)]
struct State {
    hwnd: HWND,
    owner: HWND,
    shown: bool,
    passive: bool,
    waiting: bool,
    mode: Option<Mode>,
    multi_page: bool,
    regions: Vec<HitRegion>,
    pressed: Option<HitTarget>,
    hover: Option<HitTarget>,
    tracking_leave: bool,
    wheel_accum: i32,
    on_action: Option<ActionCb>,
    hover_snap: Option<HoverSnap>,
}

#[cfg(windows)]
impl State {
    fn clear_interactive_and_zero(&mut self) {
        self.passive = false;
        self.waiting = false;
        self.mode = None;
        self.multi_page = false;
        self.regions.clear();
        self.pressed = None;
        self.hover = None;
        self.tracking_leave = false;
        self.wheel_accum = 0;
        self.on_action = None;
        if let Some(mut snap) = self.hover_snap.take() {
            snap.clear_and_zero();
        }
    }
}

#[cfg(windows)]
impl Drop for State {
    fn drop(&mut self) {
        self.clear_interactive_and_zero();
    }
}

#[cfg(windows)]
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// Re-entrancy guard preventing nested callback dispatch inside `wnd_proc` (W8-02).
    static DISPATCHING: Cell<bool> = const { Cell::new(false) };
}

#[cfg(windows)]
struct DispatchGuard;
#[cfg(windows)]
impl DispatchGuard {
    fn enter() -> Option<Self> {
        DISPATCHING.with(|d| {
            if d.get() {
                None
            } else {
                d.set(true);
                Some(Self)
            }
        })
    }
}
#[cfg(windows)]
impl Drop for DispatchGuard {
    fn drop(&mut self) {
        DISPATCHING.with(|d| d.set(false));
    }
}

#[cfg(windows)]
fn dispatch_action(cb: ActionCb, action: CandAction) {
    let Some(_guard) = DispatchGuard::enter() else { return };
    cb(action);
}

#[cfg(windows)]
static ATTEMPTED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static CLASS: Once = Once::new();
#[cfg(windows)]
static CLASS_OK: AtomicBool = AtomicBool::new(false);
/// The first window of the process has been made (event 67 is written once).
#[cfg(windows)]
static FIRST_DONE: AtomicBool = AtomicBool::new(false);

/// Any `needs_drop` TLS slot (`STATE` / `FORMATS`) has been touched or the window class registration has been attempted:
/// the DLL may have a TLS destructor or window procedure still in use, so it must not unload (S5-SECURE F1).
#[cfg(windows)]
pub fn attempted() -> bool {
    ATTEMPTED.load(Ordering::Acquire) || CLASS.is_completed()
}

#[cfg(windows)]
fn with_state<R>(f: impl FnOnce(&RefCell<Option<State>>) -> R) -> R {
    ATTEMPTED.store(true, Ordering::Release);
    STATE.with(f)
}

#[cfg(windows)]
fn with_formats<R>(f: impl FnOnce(&RefCell<Option<Formats>>) -> R) -> R {
    ATTEMPTED.store(true, Ordering::Release);
    FORMATS.with(f)
}

/// A window of this thread that still exists.
#[cfg(windows)]
fn mine(h: HWND) -> bool {
    // SAFETY: plain queries on a handle that may be stale; both calls fail cleanly on one.
    unsafe { !h.0.is_null() && IsWindow(Some(h)).as_bool() && GetWindowThreadProcessId(h, None) == GetCurrentThreadId() }
}

#[cfg(windows)]
fn state() -> Option<(HWND, HWND, bool)> {
    with_state(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| (st.hwnd, st.owner, st.shown))))
}

#[cfg(windows)]
pub fn is_shown() -> bool {
    is_d2d_shown()
}

#[cfg(windows)]
fn is_d2d_shown() -> bool {
    state().is_some_and(|(_, _, shown)| shown)
}

/// Whether a passive prediction row is currently displayed on this thread.
#[cfg(windows)]
pub fn is_passive_shown() -> bool {
    with_state(|s| s.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|st| st.shown && st.passive)))
}

/// Whether the displayed passive prediction row is currently retained inert (`waiting = true`).
#[cfg(windows)]
pub fn is_waiting() -> bool {
    with_state(|s| s.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|st| st.shown && st.waiting)))
}

/// Marks the currently displayed passive prediction row as inert (`waiting`) or interactive (`!waiting`).
#[cfg(windows)]
pub fn set_waiting(waiting: bool) {
    with_state(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            if let Some(st) = g.as_mut() {
                st.waiting = waiting;
                if waiting {
                    st.pressed = None;
                    st.hover = None;
                    st.wheel_accum = 0;
                }
            }
        }
    });
}

#[cfg(windows)]
fn set_shown(shown: bool) {
    with_state(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            if let Some(st) = g.as_mut() {
                st.shown = shown;
                if !shown {
                    st.passive = false;
                    st.mode = None;
                    st.clear_interactive_and_zero();
                }
            }
        }
    });
}

#[cfg(windows)]
fn client_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as isize;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

/// Takes the window out of `STATE` and destroys it (state first: `DestroyWindow` sends `WM_NCDESTROY` to the procedure).
#[cfg(windows)]
fn destroy_window() {
    let taken = with_state(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take()));
    if let Some(mut st) = taken {
        st.clear_interactive_and_zero();
        if mine(st.hwnd) {
            // SAFETY: a window of this thread; the procedure runs here.
            unsafe {
                let _ = DestroyWindow(st.hwnd);
            }
        }
    }
}

/// The owner of the window: the view's window, else the root of the focus window, each only when it belongs to this thread (an owner of
/// another thread would tie input queues together, and one of another process is out of reach for a Medium window); else none.
#[cfg(windows)]
fn pick_owner(hint: HWND) -> HWND {
    let root = |h: HWND| -> HWND {
        if h.0.is_null() {
            return HWND::default();
        }
        // SAFETY: plain query.
        let r = unsafe { GetAncestor(h, GA_ROOT) };
        if mine(r) {
            r
        } else {
            HWND::default()
        }
    };
    let a = root(hint);
    if !a.0.is_null() {
        return a;
    }
    // SAFETY: plain query.
    root(unsafe { GetFocus() })
}

/// Per-Monitor V2 awareness for this thread while it lives, the previous context put back on every path (a panic included). The DLL declares
/// no awareness of its own (the host app's choice stands); the window and the monitor queries need the real pixels.
#[cfg(windows)]
struct DpiScope(DPI_AWARENESS_CONTEXT);

#[cfg(windows)]
impl DpiScope {
    fn enter() -> Self {
        // SAFETY: no preconditions; returns previous context (null on failure).
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

#[cfg(windows)]
impl Drop for DpiScope {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: restores the context captured in `enter`.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

#[cfg(windows)]
fn register_class() -> bool {
    ATTEMPTED.store(true, Ordering::Release);
    CLASS.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_IME,
            lpfnWndProc: Some(wnd_proc),
            hInstance: dll::module().into(),
            lpszClassName: CLASS_NAME,
            // Explicitly zero `cbWndExtra` (W8-02).
            cbWndExtra: 0,
            ..Default::default()
        };
        // SAFETY: fully initialised class of this DLL, not global; never unregistered (`attempted()`).
        CLASS_OK.store(unsafe { RegisterClassExW(&wc) } != 0, Ordering::Release);
    });
    CLASS_OK.load(Ordering::Acquire)
}

#[cfg(windows)]
fn target_to_action(target: HitTarget, mode: Option<Mode>) -> CandAction {
    match target {
        HitTarget::Item(idx) => CandAction::Pick(idx as u32),
        HitTarget::PrevPage => CandAction::Page(-1),
        HitTarget::NextPage => CandAction::Page(1),
        HitTarget::Expand => CandAction::Expand { vertical: matches!(mode, Some(Mode::VerticalCand)) },
        HitTarget::Settings => CandAction::Settings,
    }
}

/// Redraws the currently visible window to reflect an updated `hover` target (only while `shown && !waiting`).
#[cfg(windows)]
fn redraw_hover() {
    let snap_data = with_state(|s| {
        let Ok(g) = s.try_borrow() else { return None };
        let st = g.as_ref()?;
        if !st.shown || st.waiting || !mine(st.hwnd) {
            return None;
        }
        Some((st.hwnd, st.hover_snap.clone()?, st.hover))
    });
    let Some((hwnd, snap, hover)) = snap_data else {
        return;
    };
    let _dpi = DpiScope::enter();
    if let Some((d2d, dw)) = factories() {
        if let Some((frame, _)) = draw_mode(&d2d, &dw, &snap, hover) {
            let _ = present(hwnd, &frame, snap.x, snap.y);
        }
    }
}

/// Strictly bounded window procedure (W8-02):
/// - `WM_MOUSEACTIVATE` => `MA_NOACTIVATE`
/// - `WM_MOUSEMOVE` + `TrackMouseEvent(TME_LEAVE)` + `WM_MOUSELEAVE` for hover highlight
/// - `WM_LBUTTONDOWN` -> `WM_LBUTTONUP` paired on identical `HitTarget` only when `shown && !waiting`
/// - `WM_MOUSEWHEEL` saturating `i16 -> i32` emitting AT MOST 1 `CandAction::Page` per message
/// - `WM_CANCELMODE` / `WM_CAPTURECHANGED` / `WM_NCDESTROY` clear all interactive state (and zero cache on destroy)
/// - Drops `STATE` borrow and acquires `DISPATCHING` guard BEFORE invoking any callback
/// - Zero `GWLP_USERDATA`, zero `SetPropW`, zero `ChangeWindowMessageFilter(Ex)`, zero `WM_USER`/`WM_APP`.
#[cfg(windows)]
unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    guard::run(
        LRESULT(0),
        || match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                let (x, y) = client_xy(lparam);
                let (need_track, need_redraw) = with_state(|s| {
                    let Ok(mut g) = s.try_borrow_mut() else { return (false, false) };
                    let Some(st) = g.as_mut() else { return (false, false) };
                    if st.hwnd != hwnd || !st.shown || st.waiting {
                        return (false, false);
                    }
                    let track = !st.tracking_leave;
                    if track {
                        st.tracking_leave = true;
                    }
                    let next = candlayout::hit_test_regions(&st.regions, x, y);
                    let changed = next != st.hover;
                    if changed {
                        st.hover = next;
                    }
                    (track, changed)
                });
                if need_track {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: valid local `TRACKMOUSEEVENT` for this thread's window.
                    if unsafe { TrackMouseEvent(&mut tme) }.is_err() {
                        with_state(|s| {
                            if let Ok(mut g) = s.try_borrow_mut() {
                                if let Some(st) = g.as_mut() {
                                    if st.hwnd == hwnd {
                                        st.tracking_leave = false;
                                    }
                                }
                            }
                        });
                    }
                }
                if need_redraw {
                    redraw_hover();
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let need_redraw = with_state(|s| {
                    let Ok(mut g) = s.try_borrow_mut() else { return false };
                    let Some(st) = g.as_mut() else { return false };
                    if st.hwnd != hwnd {
                        return false;
                    }
                    st.tracking_leave = false;
                    st.hover.take().is_some() && st.shown && !st.waiting
                });
                if need_redraw {
                    redraw_hover();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = client_xy(lparam);
                with_state(|s| {
                    if let Ok(mut g) = s.try_borrow_mut() {
                        if let Some(st) = g.as_mut() {
                            if st.hwnd == hwnd && st.shown && !st.waiting {
                                st.pressed = candlayout::hit_test_regions(&st.regions, x, y);
                            } else {
                                st.pressed = None;
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = client_xy(lparam);
                let hit = with_state(|s| {
                    s.try_borrow_mut().ok().and_then(|mut g| {
                        let st = g.as_mut()?;
                        let down = st.pressed.take()?;
                        if st.hwnd == hwnd && st.shown && !st.waiting && candlayout::hit_test_regions(&st.regions, x, y) == Some(down) {
                            let action = target_to_action(down, st.mode);
                            st.on_action.clone().map(|cb| (cb, action))
                        } else {
                            None
                        }
                    })
                });
                if let Some((cb, action)) = hit {
                    dispatch_action(cb, action);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta_raw = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                let step = with_state(|s| {
                    s.try_borrow_mut().ok().and_then(|mut g| {
                        let st = g.as_mut()?;
                        if st.hwnd != hwnd || !st.shown || st.waiting || !st.multi_page {
                            return None;
                        }
                        let (next_accum, page_delta) = candlayout::wheel_step(st.wheel_accum, delta_raw);
                        st.wheel_accum = next_accum;
                        let d = page_delta?;
                        st.on_action.clone().map(|cb| (cb, CandAction::Page(d)))
                    })
                });
                if let Some((cb, action)) = step {
                    dispatch_action(cb, action);
                }
                LRESULT(0)
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                with_state(|s| {
                    if let Ok(mut g) = s.try_borrow_mut() {
                        if let Some(st) = g.as_mut() {
                            if st.hwnd == hwnd {
                                st.pressed = None;
                                st.hover = None;
                                st.tracking_leave = false;
                                st.wheel_accum = 0;
                            }
                        }
                    }
                });
                // SAFETY: default procedure for the message received.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCDESTROY => {
                with_state(|s| {
                    if let Ok(mut g) = s.try_borrow_mut() {
                        if g.as_ref().is_some_and(|st| st.hwnd == hwnd) {
                            if let Some(mut st) = g.take() {
                                st.clear_interactive_and_zero();
                            }
                        }
                    }
                });
                // SAFETY: default procedure for the message received.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_SETTINGCHANGE => {
                if is_immersive_color_set(lparam) {
                    LIGHT_THEME.store(-1, Ordering::Relaxed);
                    crate::langbar::notify_theme_changed_on_thread();
                }
                // SAFETY: as above.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            // SAFETY: as above; `WM_GETOBJECT` and everything else take the system's answer.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        },
        || {
            clear_d2d_state_and_zero_now();
            uielem::clear_cache_now();
        },
    )
}

/// `lparam` of `WM_SETTINGCHANGE` is a string pointer or null: it is read for at most 32 units, up to the first NUL, and compared with the name.
#[cfg(windows)]
fn is_immersive_color_set(lparam: LPARAM) -> bool {
    const NAME: [u16; 17] = utf16(*b"ImmersiveColorSet");
    let p = lparam.0 as *const u16;
    if p.is_null() {
        return false;
    }
    for (i, want) in NAME.iter().enumerate() {
        // SAFETY: system passes a NUL-terminated string; mismatch or NUL stops before end.
        if unsafe { *p.add(i) } != *want {
            return false;
        }
    }
    // SAFETY: 17 units matched, so next unit is at least the NUL.
    unsafe { *p.add(NAME.len()) == 0 }
}

#[cfg(windows)]
const fn utf16<const N: usize>(s: [u8; N]) -> [u16; N] {
    let mut o = [0u16; N];
    let mut i = 0;
    while i < N {
        o[i] = s[i] as u16;
        i += 1;
    }
    o
}

// ---- the process's factories ----

#[cfg(windows)]
struct Factories {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
}

#[cfg(windows)]
static FACTORIES: Mutex<Option<Factories>> = Mutex::new(None);

/// One pair per process, made by `prewarm` (or by the first window if that has not run yet); a failed attempt is made again by the next caller.
#[cfg(windows)]
fn factories() -> Option<(ID2D1Factory, IDWriteFactory)> {
    let mut g = FACTORIES.lock().unwrap_or_else(PoisonError::into_inner);
    if g.is_none() {
        let opts = D2D1_FACTORY_OPTIONS { debugLevel: D2D1_DEBUG_LEVEL_NONE };
        // SAFETY: plain factory creation; no debug layer in any build.
        let made = unsafe {
            let d2d = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_MULTI_THREADED, Some(&opts)).ok();
            let dw = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok();
            d2d.zip(dw)
        };
        *g = made.map(|(d2d, dw)| Factories { d2d, dw });
    }
    g.as_ref().map(|f| (f.d2d.clone(), f.dw.clone()))
}

// ---- warming up ----

#[cfg(windows)]
static PREWARM: Once = Once::new();

/// Started by the first key the TIP eats (once per process, on a background thread). That key went through a connection to the host, so
/// `client::attempted()` is already true and the DLL never unloads (`dll.rs`): the thread cannot outlive the module. Do not call this from a
/// path that runs before a connection was attempted (for example `ActivateEx`). It makes the factories and has DirectWrite load the system
/// font collection and the UI font once, so the first window does not pay for it on the key that opens it. Only fixed text is laid out here;
/// nothing of the user's.
#[cfg(windows)]
pub fn prewarm() {
    PREWARM.call_once(|| {
        let _ = std::thread::Builder::new().name("shanjie-cand-warm".into()).spawn(|| {
            guard::run((), warm, || ());
        });
    });
}

#[cfg(windows)]
fn warm() {
    const SAMPLE: [u16; 5] = [0x7684, 0x4E00, 0x662F, 0x6E2C, 0x8A66]; // 的一是測試, fixed text
    let Some((_, dw)) = factories() else { return };
    let Some(f) = format(&dw, 16) else { return };
    if let Some(l) = layout(&dw, &SAMPLE, &f, 1000, 100) {
        let mut tm = DWRITE_TEXT_METRICS::default();
        // SAFETY: live layout and valid out pointer.
        let _ = unsafe { l.GetMetrics(&mut tm) };
    }
}

// ---- drawing ----

/// The two text formats of one size pair, made once per UI thread and reused by every update (a format holds no text).
#[cfg(windows)]
struct Formats {
    text_px: i32,
    number_px: i32,
    text: IDWriteTextFormat,
    number: IDWriteTextFormat,
}

#[cfg(windows)]
thread_local! {
    static FORMATS: RefCell<Option<Formats>> = const { RefCell::new(None) };
}

#[cfg(windows)]
fn formats(dw: &IDWriteFactory, m: &Metrics) -> Option<(IDWriteTextFormat, IDWriteTextFormat)> {
    with_formats(|c| {
        let mut c = c.borrow_mut();
        let fresh = c.as_ref().is_none_or(|f| f.text_px != m.font_px || f.number_px != m.number_font_px);
        if fresh {
            *c = Some(Formats { text_px: m.font_px, number_px: m.number_font_px, text: format(dw, m.font_px)?, number: format(dw, m.number_font_px)? });
        }
        c.as_ref().map(|f| (f.text.clone(), f.number.clone()))
    })
}

/// A 32 bpp top-down DIB selected into a memory DC; released on drop. Strictly capped at `<= MAX_FRAME_DIM (8192)` px (W8-07).
#[cfg(windows)]
struct Frame {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

#[cfg(windows)]
impl Frame {
    fn new(w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 || w > MAX_FRAME_DIM || h > MAX_FRAME_DIM {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: memory DC and zeroed DIB section within `1..=8192`; every failure frees resources.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bitmap.into());
            Some(Self { dc, bitmap, old, w, h })
        }
    }
}

#[cfg(windows)]
impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: DC and bitmap created in `new`, released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

#[cfg(windows)]
fn format(dw: &IDWriteFactory, px: i32) -> Option<IDWriteTextFormat> {
    // SAFETY: plain DirectWrite calls with live arguments.
    unsafe {
        let f = dw.CreateTextFormat(FONT, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px.max(1) as f32, LOCALE).ok()?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
        f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING).ok()?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
        let sign = dw.CreateEllipsisTrimmingSign(&f).ok()?;
        f.SetTrimming(&TRIM, &sign).ok()?;
        Some(f)
    }
}

#[cfg(windows)]
fn layout(dw: &IDWriteFactory, text: &[u16], f: &IDWriteTextFormat, max_w: i32, max_h: i32) -> Option<IDWriteTextLayout> {
    // SAFETY: plain call with live arguments.
    unsafe { dw.CreateTextLayout(text, f, max_w.max(0) as f32, max_h.max(0) as f32).ok() }
}

/// U+21E5 RIGHTWARDS ARROW TO BAR (`⇥`), drawn in slot 0 of a passive prediction row (docs/spec/prediction.md §8).
const TAB_GLYPH: [u16; 1] = [0x21E5];

#[cfg(windows)]
fn measure_width(l: &IDWriteTextLayout) -> Option<i32> {
    let mut tm = DWRITE_TEXT_METRICS::default();
    // SAFETY: live layout and valid out pointer.
    unsafe { l.GetMetrics(&mut tm) }.ok()?;
    Some(tm.widthIncludingTrailingWhitespace.ceil() as i32)
}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum ChevronDir {
    Up,
    Down,
    Left,
    Right,
}

/// Draws a DPI-scaled crisp vector chevron (`▲▼◀▶`) centred inside `r`.
///
/// # Safety
/// `rt` is inside an active `BeginDraw`..`EndDraw` block and `brush` belongs to `rt`.
#[cfg(windows)]
unsafe fn draw_chevron(rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, r: Rect, dir: ChevronDir, stroke: f32) {
    let cx = (r.left + r.right) as f32 * 0.5;
    let cy = (r.top + r.bottom) as f32 * 0.5;
    let half = ((r.right - r.left).min(r.bottom - r.top) as f32 * 0.20).max(2.5);
    let (p0, tip, p1) = match dir {
        ChevronDir::Up => ((cx - half, cy + half * 0.55), (cx, cy - half * 0.55), (cx + half, cy + half * 0.55)),
        ChevronDir::Down => ((cx - half, cy - half * 0.55), (cx, cy + half * 0.55), (cx + half, cy - half * 0.55)),
        ChevronDir::Left => ((cx + half * 0.55, cy - half), (cx - half * 0.55, cy), (cx + half * 0.55, cy + half)),
        ChevronDir::Right => ((cx - half * 0.55, cy - half), (cx + half * 0.55, cy), (cx - half * 0.55, cy + half)),
    };
    // SAFETY: caller contract.
    unsafe {
        rt.DrawLine(origin(p0.0, p0.1), origin(tip.0, tip.1), brush, stroke, None::<&ID2D1StrokeStyle>);
        rt.DrawLine(origin(tip.0, tip.1), origin(p1.0, p1.1), brush, stroke, None::<&ID2D1StrokeStyle>);
    }
}

/// Draws a crisp DPI-scaled expand icon (3 vertical column bars for vertical expand; downward double-chevron for horizontal).
///
/// # Safety
/// `rt` is inside an active `BeginDraw`..`EndDraw` block and `brush` belongs to `rt`.
#[cfg(windows)]
unsafe fn draw_expand_icon(rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, r: Rect, vertical: bool, stroke: f32) {
    let cx = (r.left + r.right) as f32 * 0.5;
    let cy = (r.top + r.bottom) as f32 * 0.5;
    let s = ((r.right - r.left).min(r.bottom - r.top) as f32 * 0.24).max(3.0);
    // SAFETY: caller contract.
    unsafe {
        if vertical {
            // Three column strokes representing 3×9 expansion.
            for dx in [-s * 0.85, 0.0, s * 0.85] {
                rt.DrawLine(origin(cx + dx, cy - s * 0.8), origin(cx + dx, cy + s * 0.8), brush, stroke, None::<&ID2D1StrokeStyle>);
            }
        } else {
            // Downward chevron representing 5×9 grid expansion.
            draw_chevron(rt, brush, r, ChevronDir::Down, stroke);
        }
    }
}

/// Draws a crisp DPI-scaled monochrome settings gear icon (circle + 6 radial teeth) without emoji font fallback.
///
/// # Safety
/// `rt` is inside an active `BeginDraw`..`EndDraw` block and `brush` belongs to `rt`.
#[cfg(windows)]
unsafe fn draw_gear_icon(rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, r: Rect, stroke: f32) {
    let cx = (r.left + r.right) as f32 * 0.5;
    let cy = (r.top + r.bottom) as f32 * 0.5;
    let outer = ((r.right - r.left).min(r.bottom - r.top) as f32 * 0.27).max(3.5);
    let inner = outer * 0.52;
    let ring = D2D1_ELLIPSE { point: origin(cx, cy), radiusX: inner, radiusY: inner };
    // SAFETY: caller contract.
    unsafe {
        rt.DrawEllipse(&ring, brush, stroke, None::<&ID2D1StrokeStyle>);
        // 6 spokes at 60° increments (0, 60, 120, 180, 240, 300 deg).
        const DIRS: [(f32, f32); 6] = [(1.0, 0.0), (0.5, 0.866), (-0.5, 0.866), (-1.0, 0.0), (-0.5, -0.866), (0.5, -0.866)];
        for (dx, dy) in DIRS {
            rt.DrawLine(
                origin(cx + dx * inner, cy + dy * inner),
                origin(cx + dx * outer, cy + dy * outer),
                brush,
                stroke,
                None::<&ID2D1StrokeStyle>,
            );
        }
    }
}

/// Draws footer/inline divider, hover highlight on hovered control button, prev/next/expand/settings icons, and scroll dots.
///
/// # Safety
/// `rt` is inside an active `BeginDraw`..`EndDraw` block and `brush` belongs to `rt`.
#[cfg(windows)]
unsafe fn draw_controls_and_scroll(
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    theme: &Theme,
    m: &Metrics,
    mode: Mode,
    controls: &ControlsLayout,
    scroll: &ScrollDotsLayout,
    hover: Option<HitTarget>,
) {
    let stroke = (m.border as f32 * 1.25).max(1.25);
    // SAFETY: caller contract.
    unsafe {
        if let Some(div) = controls.divider {
            brush.SetColor(&color(theme.divider));
            rt.FillRectangle(&rect_f(div), brush);
        }
        let paint_btn_hover = |target: HitTarget, r: Rect| {
            if hover == Some(target) {
                brush.SetColor(&color(theme.hover));
                rt.FillRoundedRectangle(&rounded(r, m.block_radius), brush);
            }
        };
        if let Some((r, enabled)) = controls.prev {
            if enabled {
                paint_btn_hover(HitTarget::PrevPage, r);
            }
            brush.SetColor(&color(if enabled { theme.icon } else { theme.icon_disabled }));
            draw_chevron(rt, brush, r, if controls.arrows_vertical { ChevronDir::Up } else { ChevronDir::Left }, stroke);
        }
        if let Some((r, enabled)) = controls.next {
            if enabled {
                paint_btn_hover(HitTarget::NextPage, r);
            }
            brush.SetColor(&color(if enabled { theme.icon } else { theme.icon_disabled }));
            draw_chevron(rt, brush, r, if controls.arrows_vertical { ChevronDir::Down } else { ChevronDir::Right }, stroke);
        }
        if let Some(r) = controls.expand {
            paint_btn_hover(HitTarget::Expand, r);
            brush.SetColor(&color(theme.icon));
            draw_expand_icon(rt, brush, r, matches!(mode, Mode::VerticalCand), stroke);
        }
        if let Some(r) = controls.settings {
            paint_btn_hover(HitTarget::Settings, r);
            brush.SetColor(&color(theme.icon));
            draw_gear_icon(rt, brush, r, stroke);
        }
        for &(cx, cy, rad, active) in &scroll.dots {
            brush.SetColor(&color(if active { theme.bar } else { theme.dot_inactive }));
            let e = D2D1_ELLIPSE { point: origin(cx as f32, cy as f32), radiusX: rad as f32, radiusY: rad as f32 };
            rt.FillEllipse(&e, brush);
        }
    }
}

/// Renders one `CandLayout` (any of the 4 candidate window geometries) into a fresh `Frame`.
#[cfg(windows)]
fn draw_cand_layout(
    d2d: &ID2D1Factory,
    dw: &IDWriteFactory,
    snap: &HoverSnap,
    layout_data: &CandLayout,
    layouts: &[IDWriteTextLayout],
    number_format: &IDWriteTextFormat,
    selected: Option<usize>,
    hover: Option<HitTarget>,
    theme: &Theme,
    props: &D2D1_RENDER_TARGET_PROPERTIES,
    opts: D2D1_DRAW_TEXT_OPTIONS,
) -> Option<Frame> {
    let m = &snap.metrics;
    let frame = Frame::new(layout_data.width, layout_data.height)?;
    // SAFETY: software DC render target bound to `frame.dc` for this function; resources dropped before `frame`.
    unsafe {
        let rt = d2d.CreateDCRenderTarget(props).ok()?;
        rt.BindDC(frame.dc, &RECT { left: 0, top: 0, right: frame.w, bottom: frame.h }).ok()?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(&color(theme.border), None).ok()?;
        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F::default()));
        let outer = Rect { left: 0, top: 0, right: layout_data.width, bottom: layout_data.height };
        rt.FillRoundedRectangle(&rounded(outer, m.window_radius), &brush);
        brush.SetColor(&color(theme.window));
        let inner = Rect { left: m.border, top: m.border, right: layout_data.width - m.border, bottom: layout_data.height - m.border };
        rt.FillRoundedRectangle(&rounded(inner, (m.window_radius - m.border).max(0)), &brush);

        for (i, cell) in layout_data.cells.iter().enumerate() {
            let on = selected == Some(i);
            let hovered = !on && hover == Some(HitTarget::Item(i));
            if on {
                brush.SetColor(&color(theme.selected));
                rt.FillRoundedRectangle(&rounded(cell.block, m.block_radius), &brush);
                let mid = (cell.block.top + cell.block.bottom) / 2;
                let bar = Rect { left: cell.block.left, top: mid - m.bar_h / 2, right: cell.block.left + m.bar_w, bottom: mid - m.bar_h / 2 + m.bar_h };
                brush.SetColor(&color(theme.bar));
                rt.FillRoundedRectangle(&rounded(bar, m.bar_w / 2), &brush);
            } else if hovered {
                brush.SetColor(&color(theme.hover));
                rt.FillRoundedRectangle(&rounded(cell.block, m.block_radius), &brush);
            }
            if let Some(lx) = cell.label_x {
                if let Some(ch) = usize::from(cell.label_digit).checked_sub(1).and_then(|n| snap.label(n)) {
                    if let Some(n) = layout(dw, &ch, number_format, cell.label_w, cell.text_h) {
                        brush.SetColor(&color(if on { theme.number_selected } else { theme.number }));
                        rt.DrawTextLayout(origin(lx as f32, cell.text_top as f32), &n, &brush, opts);
                    }
                }
            }
            if let Some(l) = layouts.get(i) {
                brush.SetColor(&color(theme.text));
                rt.DrawTextLayout(origin(cell.text_x as f32, cell.text_top as f32), l, &brush, opts);
            }
        }
        draw_controls_and_scroll(&rt, &brush, theme, m, snap.mode, &layout_data.controls, &layout_data.scroll, hover);
        rt.EndDraw(None, None).ok()?;
    }
    Some(frame)
}

/// Draws any of the 6 modes (4 candidate geometries + 2 prediction bar modes) and returns `(frame, hit_regions)`.
#[cfg(windows)]
fn draw_mode(d2d: &ID2D1Factory, dw: &IDWriteFactory, snap: &HoverSnap, hover: Option<HitTarget>) -> Option<(Frame, Vec<HitRegion>)> {
    let (m, items, selected, footer, work_w, work_h) = (&snap.metrics, &snap.items, snap.selected, snap.footer, snap.work_w, snap.work_h);
    let theme = if snap.light { &LIGHT } else { &DARK };
    let (text_format, number_format) = formats(dw, m)?;
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let opts = D2D1_DRAW_TEXT_OPTIONS(D2D1_DRAW_TEXT_OPTIONS_CLIP.0 | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT.0);

    match snap.mode {
        Mode::VerticalCand => {
            let cap = m.text_width((work_w / 2).min(MAX_FRAME_DIM));
            let (count, selected) = match selected {
                Some(sel) => {
                    let (c, s) = visible_bounds(items.len(), sel)?;
                    (c, Some(s))
                }
                None => {
                    let c = items.len().min(MAX_VISIBLE_ROWS);
                    if c == 0 {
                        return None;
                    }
                    (c, None)
                }
            };
            let slice = &items[..count];
            let mut layouts: Vec<IDWriteTextLayout> = slice.iter().map(|t| layout(dw, t, &text_format, cap, m.row)).collect::<Option<_>>()?;
            let mut widest = 0i32;
            for l in &layouts {
                widest = widest.max(measure_width(l)?);
            }
            let cl = candlayout::layout_vertical_cand(m, slice.len(), widest, footer, work_w, work_h);
            for (i, cell) in cl.cells.iter().enumerate() {
                layouts[i] = layout(dw, &slice[i], &text_format, cell.text_w, cell.text_h)?;
            }
            let frame = draw_cand_layout(d2d, dw, snap, &cl, &layouts, &number_format, selected, hover, theme, &props, opts)?;
            Some((frame, cl.regions))
        }
        Mode::VerticalCandExpand => {
            let max_measure = (work_w / 2).max(m.min_width).min(MAX_FRAME_DIM);
            let slice = &items[..items.len().min(27)];
            let mut widest = 0i32;
            for t in slice {
                let l = layout(dw, t, &text_format, max_measure, m.row)?;
                widest = widest.max(measure_width(&l)?);
            }
            let cl = candlayout::layout_vertical_expand(m, slice.len(), selected, widest, footer, work_w, work_h);
            let layouts: Vec<IDWriteTextLayout> = cl
                .cells
                .iter()
                .enumerate()
                .map(|(i, cell)| layout(dw, &slice[i], &text_format, cell.text_w, cell.text_h))
                .collect::<Option<_>>()?;
            let frame = draw_cand_layout(d2d, dw, snap, &cl, &layouts, &number_format, selected, hover, theme, &props, opts)?;
            Some((frame, cl.regions))
        }
        Mode::HorizontalCand => {
            let max_measure = (work_w / 2).max(m.min_width).min(MAX_FRAME_DIM);
            let (count, selected) = match selected {
                Some(sel) => {
                    let (c, s) = visible_bounds(items.len(), sel)?;
                    (c, Some(s))
                }
                None => {
                    let c = items.len().min(MAX_VISIBLE_ROWS);
                    if c == 0 {
                        return None;
                    }
                    (c, None)
                }
            };
            let slice = &items[..count];
            let mut raw_widths = Vec::with_capacity(slice.len());
            let mut layouts = Vec::with_capacity(slice.len());
            for t in slice {
                let l = layout(dw, t, &text_format, max_measure, m.block_h)?;
                raw_widths.push(measure_width(&l)?);
                layouts.push(l);
            }
            let cl = candlayout::layout_horizontal_cand(m, &raw_widths, footer, work_w, work_h);
            for (i, cell) in cl.cells.iter().enumerate() {
                if raw_widths[i] > cell.text_w {
                    layouts[i] = layout(dw, &slice[i], &text_format, cell.text_w, cell.text_h)?;
                }
            }
            let frame = draw_cand_layout(d2d, dw, snap, &cl, &layouts, &number_format, selected, hover, theme, &props, opts)?;
            Some((frame, cl.regions))
        }
        Mode::HorizontalCandExpand => {
            let max_measure = (work_w / 2).max(m.min_width).min(MAX_FRAME_DIM);
            let slice = &items[..items.len().min(45)];
            let mut raw_widths = Vec::with_capacity(slice.len());
            for t in slice {
                let l = layout(dw, t, &text_format, max_measure, m.row)?;
                raw_widths.push(measure_width(&l)?);
            }
            let cl = candlayout::layout_horizontal_expand(m, &raw_widths, selected, footer, work_w, work_h);
            let layouts: Vec<IDWriteTextLayout> = cl
                .cells
                .iter()
                .enumerate()
                .map(|(i, cell)| layout(dw, &slice[i], &text_format, cell.text_w, cell.text_h))
                .collect::<Option<_>>()?;
            let frame = draw_cand_layout(d2d, dw, snap, &cl, &layouts, &number_format, selected, hover, theme, &props, opts)?;
            Some((frame, cl.regions))
        }
        Mode::VerticalPred => {
            let cap = m.text_width((work_w / 2).min(MAX_FRAME_DIM));
            let (count, selected) = match selected {
                Some(sel) => {
                    let (c, s) = visible_bounds(items.len(), sel)?;
                    (c, Some(s))
                }
                None => {
                    let c = items.len().min(MAX_VISIBLE_ROWS);
                    if c == 0 {
                        return None;
                    }
                    (c, None)
                }
            };
            let visible = &items[..count];
            let layouts: Vec<IDWriteTextLayout> = visible.iter().map(|t| layout(dw, t, &text_format, cap, m.row)).collect::<Option<_>>()?;
            let mut widest = 0i32;
            for l in &layouts {
                widest = widest.max(measure_width(l)?);
            }
            let (width, height, cells) = candlayout::layout_vertical(m, visible.len(), widest, work_w);
            let frame = Frame::new(width, height)?;
            // SAFETY: software DC render target bound to `frame.dc` for this function.
            unsafe {
                let rt = d2d.CreateDCRenderTarget(&props).ok()?;
                rt.BindDC(frame.dc, &RECT { left: 0, top: 0, right: frame.w, bottom: frame.h }).ok()?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(&color(theme.border), None).ok()?;
                rt.BeginDraw();
                rt.Clear(Some(&D2D1_COLOR_F::default()));
                let outer = Rect { left: 0, top: 0, right: width, bottom: height };
                rt.FillRoundedRectangle(&rounded(outer, m.window_radius), &brush);
                brush.SetColor(&color(theme.window));
                let inner = Rect { left: m.border, top: m.border, right: width - m.border, bottom: height - m.border };
                rt.FillRoundedRectangle(&rounded(inner, (m.window_radius - m.border).max(0)), &brush);
                for (i, l) in layouts.iter().enumerate() {
                    let block = cells[i];
                    let on = selected == Some(i);
                    let hovered = !on && hover == Some(HitTarget::Item(i));
                    if on {
                        brush.SetColor(&color(theme.selected));
                        rt.FillRoundedRectangle(&rounded(block, m.block_radius), &brush);
                        let mid = (block.top + block.bottom) / 2;
                        let bar = Rect { left: block.left, top: mid - m.bar_h / 2, right: block.left + m.bar_w, bottom: mid - m.bar_h / 2 + m.bar_h };
                        brush.SetColor(&color(theme.bar));
                        rt.FillRoundedRectangle(&rounded(bar, m.bar_w / 2), &brush);
                    } else if hovered {
                        brush.SetColor(&color(theme.hover));
                        rt.FillRoundedRectangle(&rounded(block, m.block_radius), &brush);
                    }
                    let top = m.row_top(i) as f32;
                    if let Some(ch) = snap.label(i) {
                        if let Some(n) = layout(dw, &ch, &number_format, m.text_x - m.number_x, m.row) {
                            brush.SetColor(&color(if on { theme.number_selected } else { theme.number }));
                            rt.DrawTextLayout(origin((block.left + m.number_x) as f32, top), &n, &brush, opts);
                        }
                    }
                    brush.SetColor(&color(theme.text));
                    rt.DrawTextLayout(origin((block.left + m.text_x) as f32, top), l, &brush, opts);
                }
                rt.EndDraw(None, None).ok()?;
            }
            let regions = cells.into_iter().enumerate().map(|(i, rect)| HitRegion { rect, target: HitTarget::Item(i) }).collect();
            Some((frame, regions))
        }
        Mode::HorizontalPred => {
            let max_measure = (work_w / 2).max(m.min_width).min(MAX_FRAME_DIM);
            let (count, selected) = match selected {
                Some(sel) => {
                    let (c, s) = visible_bounds(items.len(), sel)?;
                    (c, Some(s))
                }
                None => {
                    let c = items.len().min(MAX_VISIBLE_ROWS);
                    if c == 0 {
                        return None;
                    }
                    (c, None)
                }
            };
            let visible = &items[..count];
            let mut raw_widths = Vec::with_capacity(visible.len());
            let mut layouts = Vec::with_capacity(visible.len());
            for t in visible {
                let l = layout(dw, t, &text_format, max_measure, m.block_h)?;
                raw_widths.push(measure_width(&l)?);
                layouts.push(l);
            }
            let entered = selected.is_some();
            let (width, height, hcells) = candlayout::layout_horizontal(m, &raw_widths, entered, work_w);
            for (i, hc) in hcells.iter().enumerate() {
                if raw_widths[i] > hc.text_w {
                    layouts[i] = layout(dw, &visible[i], &text_format, hc.text_w, m.block_h)?;
                }
            }
            let frame = Frame::new(width, height)?;
            // SAFETY: software DC render target bound to `frame.dc` for this function.
            unsafe {
                let rt = d2d.CreateDCRenderTarget(&props).ok()?;
                rt.BindDC(frame.dc, &RECT { left: 0, top: 0, right: frame.w, bottom: frame.h }).ok()?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(&color(theme.border), None).ok()?;
                rt.BeginDraw();
                rt.Clear(Some(&D2D1_COLOR_F::default()));
                let outer = Rect { left: 0, top: 0, right: width, bottom: height };
                rt.FillRoundedRectangle(&rounded(outer, m.window_radius), &brush);
                brush.SetColor(&color(theme.window));
                let inner = Rect { left: m.border, top: m.border, right: width - m.border, bottom: height - m.border };
                rt.FillRoundedRectangle(&rounded(inner, (m.window_radius - m.border).max(0)), &brush);
                for (i, hc) in hcells.iter().enumerate() {
                    let on = selected == Some(i);
                    let hovered = !on && hover == Some(HitTarget::Item(i));
                    if on {
                        brush.SetColor(&color(theme.selected));
                        rt.FillRoundedRectangle(&rounded(hc.block, m.block_radius), &brush);
                        let mid = (hc.block.top + hc.block.bottom) / 2;
                        let bar = Rect { left: hc.block.left, top: mid - m.bar_h / 2, right: hc.block.left + m.bar_w, bottom: mid - m.bar_h / 2 + m.bar_h };
                        brush.SetColor(&color(theme.bar));
                        rt.FillRoundedRectangle(&rounded(bar, m.bar_w / 2), &brush);
                    } else if hovered {
                        brush.SetColor(&color(theme.hover));
                        rt.FillRoundedRectangle(&rounded(hc.block, m.block_radius), &brush);
                    }
                    let top = hc.block.top as f32;
                    if let Some(lx) = hc.label_x {
                        if let Some(ch) = snap.label(i) {
                            if let Some(n) = layout(dw, &ch, &number_format, m.horiz_num_w, m.block_h) {
                                brush.SetColor(&color(if on { theme.number_selected } else { theme.number }));
                                rt.DrawTextLayout(origin(lx as f32, top), &n, &brush, opts);
                            }
                        }
                    }
                    brush.SetColor(&color(theme.text));
                    rt.DrawTextLayout(origin(hc.text_x as f32, top), &layouts[i], &brush, opts);
                }
                rt.EndDraw(None, None).ok()?;
            }
            let regions = hcells.into_iter().enumerate().map(|(i, c)| HitRegion { rect: c.block, target: HitTarget::Item(i) }).collect();
            Some((frame, regions))
        }
    }
}

/// Draws the compact hint bar.
#[cfg(windows)]
fn draw_hint(hint: Hint, d2d: &ID2D1Factory, dw: &IDWriteFactory, m: &Metrics, light: bool, work_w: i32) -> Option<Frame> {
    let text: Vec<u16> = hint.text().encode_utf16().collect();
    let theme = if light { &LIGHT } else { &DARK };
    let (_, number_format) = formats(dw, m)?;
    let cap = (work_w / 2).max(1);
    let hint_layout = layout(dw, &text, &number_format, cap, m.block_h)?;
    let mut tm = DWRITE_TEXT_METRICS::default();
    // SAFETY: live layout and valid out pointer.
    unsafe { hint_layout.GetMetrics(&mut tm) }.ok()?;
    let (width, height) = m.hint_size(tm.widthIncludingTrailingWhitespace.ceil() as i32, work_w);
    let frame = Frame::new(width, height)?;
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    // SAFETY: software DC render target bound to `frame.dc` within this function.
    unsafe {
        let rt = d2d.CreateDCRenderTarget(&props).ok()?;
        rt.BindDC(frame.dc, &RECT { left: 0, top: 0, right: frame.w, bottom: frame.h }).ok()?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(&color(theme.border), None).ok()?;
        let opts = D2D1_DRAW_TEXT_OPTIONS(D2D1_DRAW_TEXT_OPTIONS_CLIP.0 | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT.0);
        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F::default()));
        let outer = Rect { left: 0, top: 0, right: width, bottom: height };
        rt.FillRoundedRectangle(&rounded(outer, m.window_radius), &brush);
        brush.SetColor(&color(theme.window));
        let inner = Rect { left: m.border, top: m.border, right: width - m.border, bottom: height - m.border };
        rt.FillRoundedRectangle(&rounded(inner, (m.window_radius - m.border).max(0)), &brush);
        brush.SetColor(&color(theme.number));
        let text_x = (m.border + m.padding + m.text_pad_right) as f32;
        rt.DrawTextLayout(origin(text_x, m.border as f32), &hint_layout, &brush, opts);
        rt.EndDraw(None, None).ok()?;
    }
    Some(frame)
}

/// Hands `frame` to the layered window at (`x`, `y`).
#[cfg(windows)]
fn present(hwnd: HWND, frame: &Frame, x: i32, y: i32) -> bool {
    #[cfg(test)]
    tests::PRESENTED.with(|p| p.replace(tests::pixels(frame)));
    let dst = POINT { x, y };
    let size = SIZE { cx: frame.w, cy: frame.h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    // SAFETY: window of this thread and live memory DC.
    unsafe { UpdateLayeredWindow(hwnd, None, Some(&dst), Some(&size), Some(frame.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA) }.is_ok()
}

// ---- show and hide (coordinated with uielem.rs) ----

/// Moves the window to (`x`, `y`) on `mon` before drawing, so `GetDpiForWindow` gives that monitor's DPI. A window that is visible and
/// already on `mon` is left where it is: `present` moves it anyway, and moving it here would park the visible popup at the text's
/// bottom edge while the frame is drawn, a flicker on every update when `candlayout::place` puts the window above the text.
#[cfg(windows)]
fn park_for_dpi(hwnd: HWND, x: i32, y: i32, mon: HMONITOR) {
    // SAFETY: plain queries and move of this thread's window.
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == mon {
            return;
        }
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW);
    }
}

#[cfg(windows)]
fn announce(hwnd: HWND, event: u32) {
    // SAFETY: plain notification for this thread's window; no text goes with it.
    unsafe { NotifyWinEvent(event, hwnd, OBJID_CLIENT.0, 0) };
}

/// Makes or finds this thread's window for `owner`; one with another owner is destroyed first (an owner cannot be changed later). New windows
/// start at (`x`, `y`), 1 x 1, hidden, so their DPI is the DPI of the monitor they will open on.
#[cfg(windows)]
fn ensure_window(owner: HWND, x: i32, y: i32) -> Option<HWND> {
    if let Some((h, o, _)) = state() {
        if mine(h) && o == owner {
            return Some(h);
        }
        destroy_window();
    }
    if !register_class() {
        return None;
    }
    let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED;
    // SAFETY: window of this DLL's class, no title (R2), zero `GWLP_USERDATA` / `cbWndExtra` (W8-02).
    let hwnd = unsafe { CreateWindowExW(ex, CLASS_NAME, PCWSTR::null(), WS_POPUP, x, y, 1, 1, (!owner.0.is_null()).then_some(owner), None, Some(dll::module().into()), None) }.ok()?;
    with_state(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            *g = Some(State {
                hwnd,
                owner,
                shown: false,
                passive: false,
                waiting: false,
                mode: None,
                multi_page: false,
                regions: Vec::new(),
                pressed: None,
                hover: None,
                tracking_leave: false,
                wheel_accum: 0,
                on_action: None,
                hover_snap: None,
            });
        }
    });
    Some(hwnd)
}

/// Outcome of presenting a candidate / prediction snapshot via `present_ui_with_options`.
#[cfg(windows)]
pub struct PresentResult {
    /// True if candidates are visible (drawn by a UILess host or by the DLL's D2D popup).
    pub visible: bool,
    /// True if `LayoutRetry` should be armed (`Decision::DrawD2D && needs_layout_retry && (drawn || rect.is_none())`).
    pub needs_retry: bool,
    /// Retained `Show` for `LayoutRetry` or `CandSuspendState::Active` (already dropped and zeroed when `None`).
    pub retained: Option<Show>,
    /// UIElement decision when `v.selected.is_some()` and `mgr.is_some()`, used by `TextService` to track
    /// whether the host draws candidate UI (`Decision::HostDraws`) or expects TIP D2D (`Decision::DrawD2D`).
    pub ui_decision: Option<uielem::Decision>,
    /// True iff `uielem::update_or_begin` returned `Decision::Stale` because a synchronous re-entrant host
    /// callback already hid, cleared, or replaced the UIElement; callers must treat this call as a no-op
    /// and skip failure teardown (`SEC-SM-01` / `end_own_composition`).
    pub stale: bool,
}

/// Presents `v` through `ITfUIElementMgr` (when `selected.is_some()`) and/or the DLL's D2D popup,
/// strictly outside any edit session (W8-04, W8-07, `WIN-PUNCT-KEYPAD-1` §2.2).
///
/// - When `selected.is_some()` and `ITfUIElementMgr` returns `Decision::HostDraws`, hides D2D without ending
///   the UIElement and returns `visible = true, needs_retry = false, retained = retain.then_some(v)`.
/// - When `selected.is_none()` (passive prediction row) and `suppress_passive_d2d` is true, or when
///   `selected.is_some()` fell through to `Decision::DrawD2D` and `suppress_cand_fallback_d2d` is true,
///   suppresses the D2D popup (ending any active `DrawD2D` UIElement cleanly and zeroing `v` on drop) so
///   UILess / Direct3D exclusive fullscreen hosts never get bumped to the desktop by a `WS_EX_TOPMOST` popup.
/// - Otherwise draws the D2D popup; `needs_retry = v.needs_layout_retry && (drawn || v.rect.is_none())`;
///   returns `retained = (needs_retry || (retain && drawn)).then_some(v)`.
#[cfg(windows)]
pub fn present_ui_with_options(
    mgr: Option<&ITfUIElementMgr>,
    v: Show,
    on_action: Option<ActionCb>,
    retain: bool,
    suppress_passive_d2d: bool,
    suppress_cand_fallback_d2d: bool,
) -> PresentResult {
    uielem::bump_hide_gen_and_cancel();
    let mut ui_decision = None;
    let suppress_d2d = if let Some(sel) = v.selected {
        let decision = uielem::update_or_begin(mgr, &v.items, sel, v.columns, v.doc_mgr.clone());
        if decision == uielem::Decision::Stale {
            // Re-entrant host callback already hid, cleared, or replaced the UIElement; zero & drop `v`
            // without overwriting the newer thread UI state or updating `host_draws_ui`.
            drop(v);
            return PresentResult { visible: false, needs_retry: false, retained: None, ui_decision: None, stale: true };
        }
        if mgr.is_some() {
            ui_decision = Some(decision);
        }
        if decision == uielem::Decision::HostDraws {
            hide_d2d_only();
            let retained = if retain {
                Some(v)
            } else {
                drop(v);
                None
            };
            return PresentResult { visible: true, needs_retry: false, retained, ui_decision, stale: false };
        }
        suppress_cand_fallback_d2d
    } else {
        if !uielem::end_active_clean() {
            // Re-entrant `EndUIElement` callback already updated or replaced UI state; zero & drop `v`
            // as stale so neither `hide_d2d_only()` nor `show_with_action()` clobbers the newer UI.
            drop(v);
            return PresentResult { visible: false, needs_retry: false, retained: None, ui_decision: None, stale: true };
        }
        suppress_passive_d2d
    };
    if suppress_d2d {
        hide_d2d_only();
        if v.selected.is_some() && !uielem::end_active_clean() {
            drop(v);
            return PresentResult { visible: false, needs_retry: false, retained: None, ui_decision: None, stale: true };
        }
        drop(v);
        return PresentResult { visible: false, needs_retry: false, retained: None, ui_decision, stale: false };
    }
    let drawn = show_with_action(&v, on_action);
    let needs_retry = v.needs_layout_retry && (drawn || v.rect.is_none());
    let retained = if needs_retry || (retain && drawn) {
        Some(v)
    } else {
        drop(v);
        None
    };
    PresentResult { visible: drawn, needs_retry, retained, ui_decision, stale: false }
}

/// Presents `v` through `ITfUIElementMgr` / D2D without D2D suppression (used by tests).
#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn present_ui_with_retain(
    mgr: Option<&ITfUIElementMgr>,
    v: Show,
    on_action: Option<ActionCb>,
    retain: bool,
) -> (bool, bool, Option<Show>) {
    let res = present_ui_with_options(mgr, v, on_action, retain, false, false);
    (res.visible, res.needs_retry, res.retained)
}

/// Presents `v` through `ITfUIElementMgr` / D2D with `retain = false`, returning `(layout_retry_show, visible)`.
#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn present_ui(mgr: Option<&ITfUIElementMgr>, v: Show, on_action: Option<ActionCb>) -> (Option<Show>, bool) {
    let (visible, needs_retry, retained) = present_ui_with_retain(mgr, v, on_action, false);
    let retry = if needs_retry { retained } else { None };
    (retry, visible)
}

/// Draws `v` directly in the D2D popup window without an action callback (used by tests).
#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn show(v: Show) {
    let _ = show_with_action(&v, None);
}

/// Draws `v` and shows/moves the D2D window, registering `on_action` in thread-local `STATE`.
/// Returns `true` iff the frame was drawn and presented.
/// On any failure (including `rect.is_none()` under `Decision::DrawD2D` or a caught panic),
/// hides D2D, zeroes both caches, and ends any orphaned `DrawD2D` UIElement (W8-04, W8-07).
#[cfg(windows)]
pub fn show_with_action(v: &Show, on_action: Option<ActionCb>) -> bool {
    uielem::bump_hide_gen_and_cancel();
    let drawn = guard::run(false, || show_inner(v, on_action), || {
        hide_d2d_only();
        uielem::clear_cache_now();
    });
    if !drawn {
        hide_d2d_only();
        uielem::end_active();
    }
    drawn
}

#[cfg(windows)]
fn show_inner(v: &Show, on_action: Option<ActionCb>) -> bool {
    let Some(v_rect) = v.rect else { return false };
    let t_first = timing::now_us();
    let _dpi = DpiScope::enter();
    let Some((d2d, dw)) = factories() else { return false };
    let owner = pick_owner(v.owner);
    let fresh = state().is_none();
    let Some(hwnd) = ensure_window(owner, v_rect.left, v_rect.bottom) else { return false };
    if fresh && !FIRST_DONE.swap(true, Ordering::Relaxed) {
        timing::record(timing::EV_CAND_FIRST, t_first, timing::now_us());
    }
    // SAFETY: plain queries and move of this thread's window.
    let (work, dpi) = unsafe {
        let mon = MonitorFromRect(&v_rect, MONITOR_DEFAULTTONEAREST);
        park_for_dpi(hwnd, v_rect.left, v_rect.bottom, mon);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        (mi.rcWork, GetDpiForWindow(hwnd))
    };
    let work = Rect { left: work.left, top: work.top, right: work.right, bottom: work.bottom };
    let work_w = work.right.saturating_sub(work.left);
    let work_h = work.bottom.saturating_sub(work.top);
    let footer = FooterSpec::from_parts(v.mode, v.candidate_first, v.candidate_total, v.key_scheme, v.show_settings);
    let mut hover_snap = HoverSnap {
        items: v.items.clone(),
        mode: v.mode,
        selected: v.selected,
        keys: v.keys,
        footer,
        metrics: Metrics::for_size(dpi, v.candidate_size),
        light: light_theme(),
        work_w,
        work_h,
        x: 0,
        y: 0,
    };
    let Some((frame, regions)) = draw_mode(&d2d, &dw, &hover_snap, None) else {
        return false;
    };
    let comp = Rect { left: v_rect.left, top: v_rect.top, right: v_rect.right, bottom: v_rect.bottom };
    let (x, y) = candlayout::place(comp, frame.w, frame.h, work);
    if !present(hwnd, &frame, x, y) {
        return false;
    }
    (hover_snap.x, hover_snap.y) = (x, y);
    let passive = matches!(v.mode, Mode::VerticalPred | Mode::HorizontalPred) && v.selected.is_none();
    let multi_page = v.mode.is_candidate_window() && footer.multi_page;
    with_state(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            if let Some(st) = g.as_mut() {
                if let Some(mut old) = st.hover_snap.replace(hover_snap) {
                    old.clear_and_zero();
                }
                st.passive = passive;
                st.waiting = false;
                st.mode = Some(v.mode);
                st.multi_page = multi_page;
                st.regions = regions;
                // Clear interactive click/hover/wheel state on every update/page change (W8-02).
                st.pressed = None;
                st.hover = None;
                st.tracking_leave = false;
                st.wheel_accum = 0;
                st.on_action = on_action;
            }
        }
    });
    let was_shown = state().is_some_and(|(_, _, s)| s);
    if !was_shown {
        // SAFETY: this thread's window; shown without activation (`SWP_NOACTIVATE`).
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        set_shown(true);
    }
    announce(hwnd, if was_shown { EVENT_OBJECT_IME_CHANGE } else { EVENT_OBJECT_IME_SHOW });
    timing::record(timing::EV_CAND_UPDATE, v.t_out, timing::now_us());
    // Event 68: the composition rectangle and the window's corner, six lines of one number each (i32 as u32, so a monitor left of or above the primary one fits).
    for n in [v_rect.left, v_rect.top, v_rect.right, v_rect.bottom, x, y] {
        timing::diag_value(timing::EV_CAND_POS, u64::from(n as u32));
    }
    true
}

/// Draws the hint bar and shows the D2D popup without opening a candidate list or UIElement.
/// Cancels pending `hide_later`, ends any active `uielem`, and clears `HoverSnap`/interactive `STATE` so
/// `wnd_proc` mouse/hover/wheel handlers ignore events on the hint bar (WIN-W3 §1.3, W8-02, W8-04).
#[cfg(windows)]
pub fn show_hint(v: HintShow) {
    uielem::bump_hide_gen_and_cancel();
    uielem::end_active();
    if !guard::run(false, || show_hint_inner(v), || {
        hide_d2d_only();
        uielem::clear_cache_now();
    }) {
        hide_d2d_only();
        uielem::end_active();
    }
}

#[cfg(windows)]
fn show_hint_inner(v: HintShow) -> bool {
    let t_first = timing::now_us();
    let _dpi = DpiScope::enter();
    let Some((d2d, dw)) = factories() else { return false };
    let owner = pick_owner(v.owner);
    let fresh = state().is_none();
    let Some(hwnd) = ensure_window(owner, v.rect.left, v.rect.bottom) else { return false };
    if fresh && !FIRST_DONE.swap(true, Ordering::Relaxed) {
        timing::record(timing::EV_CAND_FIRST, t_first, timing::now_us());
    }
    // SAFETY: plain queries and move of this thread's window.
    let (work, dpi) = unsafe {
        let mon = MonitorFromRect(&v.rect, MONITOR_DEFAULTTONEAREST);
        park_for_dpi(hwnd, v.rect.left, v.rect.bottom, mon);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        (mi.rcWork, GetDpiForWindow(hwnd))
    };
    let work = Rect { left: work.left, top: work.top, right: work.right, bottom: work.bottom };
    let work_w = work.right.saturating_sub(work.left);
    let m = Metrics::for_size(dpi, v.candidate_size);
    let Some(frame) = draw_hint(v.hint, &d2d, &dw, &m, light_theme(), work_w) else { return false };
    let comp = Rect { left: v.rect.left, top: v.rect.top, right: v.rect.right, bottom: v.rect.bottom };
    let (x, y) = candlayout::place(comp, frame.w, frame.h, work);
    if !present(hwnd, &frame, x, y) {
        return false;
    }
    // Clear HoverSnap & all interactive state so wnd_proc ignores mouse/hover/wheel on the hint bar.
    with_state(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            if let Some(st) = g.as_mut() {
                st.passive = false;
                st.mode = None;
                st.clear_interactive_and_zero();
            }
        }
    });
    let was_shown = state().is_some_and(|(_, _, s)| s);
    if !was_shown {
        // SAFETY: this thread's window; shown without activation (`SWP_NOACTIVATE`).
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        set_shown(true);
    }
    announce(hwnd, if was_shown { EVENT_OBJECT_IME_CHANGE } else { EVENT_OBJECT_IME_SHOW });
    timing::record(timing::EV_CAND_UPDATE, v.t_out, timing::now_us());
    for n in [v.rect.left, v.rect.top, v.rect.right, v.rect.bottom, x, y] {
        timing::diag_value(timing::EV_CAND_POS, u64::from(n as u32));
    }
    true
}

/// Synchronously clears and zeroes BOTH the UILess candidate cache and D2D hover/interactive state
/// (safe inside edit sessions; prevents stale candidate clicks before a scheduled `RowAction::Hide` timer fires).
#[cfg(windows)]
pub fn clear_interactive_and_zero_now() {
    uielem::clear_cache_now();
    clear_d2d_state_and_zero_now();
}

/// Synchronously clears and zeroes D2D hover/interactive state (safe inside edit sessions and panic paths).
#[cfg(windows)]
fn clear_d2d_state_and_zero_now() {
    with_state(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            if let Some(st) = g.as_mut() {
                st.clear_interactive_and_zero();
            }
        }
    });
}

/// Hides only the D2D layered popup window (and zeroes its hover cache), without touching `uielem`
/// (used when UILess returns `bshow == FALSE` or by the `hide_later` timer after `uielem::end_active()`).
#[cfg(windows)]
fn hide_d2d_only() {
    let Some((h, _, shown)) = state() else { return };
    set_shown(false);
    if !shown || !mine(h) {
        return;
    }
    if let Some(blank) = Frame::new(1, 1) {
        let _ = present_blank(h, &blank);
    }
    // SAFETY: this thread's window.
    unsafe {
        let _ = ShowWindow(h, SW_HIDE);
    }
    announce(h, EVENT_OBJECT_IME_HIDE);
}

/// Hides both UILess (`EndUIElement`) and the D2D popup window, zeroing all caches (strictly outside edit sessions).
#[cfg(windows)]
pub fn hide() {
    guard::run(
        (),
        || {
            uielem::end_active();
            hide_d2d_only();
        },
        || {
            clear_d2d_state_and_zero_now();
            uielem::clear_cache_now();
        },
    )
}

#[cfg(windows)]
fn present_blank(h: HWND, blank: &Frame) -> bool {
    let size = SIZE { cx: blank.w, cy: blank.h };
    let src = POINT { x: 0, y: 0 };
    let b = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    // SAFETY: as `present`, keeping the window where it is.
    unsafe { UpdateLayeredWindow(h, None, None, Some(&size), Some(blank.dc), Some(&src), COLORREF(0), Some(&b), ULW_ALPHA) }.is_ok()
}

/// Deferred hide for code running INSIDE a TSF edit session (`OnCompositionTerminated`, `PollSession::give_up`):
/// 1. Synchronously zeroes & clears BOTH the UILess candidate cache AND the D2D hover/click cache immediately (W8-04).
/// 2. Schedules an HWND-independent generation-guarded UI thread timer (`SetTimer(None, ...)`) via `uielem`
///    so UILess (`bshow == FALSE`, no D2D `HWND`) ALWAYS calls `EndUIElement` once outside the edit session,
///    and a newer `show`/`BeginUIElement`/`hide_now`/`destroy` cancels any stale timer (Blocker #1, W8-07).
#[cfg(windows)]
pub fn hide_later() {
    uielem::clear_cache_now();
    clear_d2d_state_and_zero_now();
    if uielem::has_active() || is_d2d_shown() {
        uielem::schedule_hide_later(hide_d2d_only);
    }
}

/// The text service is deactivated: end UIElement, hide and destroy this thread's window, zeroing all caches.
#[cfg(windows)]
pub fn destroy() {
    guard::run(
        (),
        || {
            uielem::end_active();
            hide_d2d_only();
            destroy_window();
        },
        || {
            clear_d2d_state_and_zero_now();
            uielem::clear_cache_now();
        },
    )
}

/// For tests: this thread's window, if it exists.
#[cfg(all(windows, test))]
pub fn window_for_test() -> Option<(HWND, bool)> {
    state().map(|(h, _, s)| (h, s))
}

/// For tests: verifies `HoverSnap` and interactive click/hover regions are empty (used by `r2_tests::child_modehint_and_cjk_spacing_and_break_hint`).
#[cfg(all(windows, test))]
pub fn interactive_cache_empty_for_test() -> bool {
    with_state(|s| {
        s.try_borrow().ok().is_none_or(|g| {
            g.as_ref()
                .is_none_or(|st| st.hover_snap.is_none() && st.regions.is_empty() && st.on_action.is_none() && !st.multi_page && st.mode.is_none())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::cell::RefCell;
    #[cfg(all(windows, target_pointer_width = "64"))]
    use windows::Win32::UI::WindowsAndMessaging::{GetClassLongPtrW, GetWindowLongPtrW, SendMessageW, SetWindowLongPtrW, GCL_CBWNDEXTRA, GWLP_USERDATA, WINDOW_LONG_PTR_INDEX};
    #[cfg(all(windows, target_pointer_width = "32"))]
    use windows::Win32::UI::WindowsAndMessaging::{GetClassLongW, GetWindowLongW, SendMessageW, SetWindowLongW, GCL_CBWNDEXTRA, GWLP_USERDATA, WINDOW_LONG_PTR_INDEX};

    #[cfg(all(windows, target_pointer_width = "64"))]
    unsafe fn window_userdata_and_extra(hwnd: HWND) -> (isize, usize) {
        (GetWindowLongPtrW(hwnd, GWLP_USERDATA), GetClassLongPtrW(hwnd, GCL_CBWNDEXTRA))
    }

    #[cfg(all(windows, target_pointer_width = "32"))]
    unsafe fn window_userdata_and_extra(hwnd: HWND) -> (isize, usize) {
        (GetWindowLongW(hwnd, GWLP_USERDATA) as isize, GetClassLongW(hwnd, GCL_CBWNDEXTRA) as usize)
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    unsafe fn set_window_long_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, new_val: isize) -> isize {
        SetWindowLongPtrW(hwnd, index, new_val)
    }

    #[cfg(all(windows, target_pointer_width = "32"))]
    unsafe fn set_window_long_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, new_val: isize) -> isize {
        SetWindowLongW(hwnd, index, new_val as i32) as isize
    }

    #[cfg(windows)]
    fn make_lparam(x: i16, y: i16) -> LPARAM {
        let low = (x as u16) as usize;
        let high = ((y as u16) as usize) << 16;
        LPARAM((low | high) as isize)
    }

    #[cfg(windows)]
    fn make_wheel_wparam(delta: i16) -> WPARAM {
        WPARAM(((delta as u16) as usize) << 16)
    }

    #[cfg(windows)]
    fn sample_show(mode: Mode, count: usize, total: u32) -> Show {
        let items: Vec<Vec<u16>> = (0..count).map(|i| format!("字{i}").encode_utf16().collect()).collect();
        Show {
            rect: Some(RECT { left: 100, top: 100, right: 160, bottom: 124 }),
            owner: HWND::default(),
            doc_mgr: None,
            items,
            selected: Some(0),
            mode,
            columns: match mode {
                Mode::VerticalCandExpand => 3,
                Mode::HorizontalCandExpand => 9,
                _ => 0,
            },
            keys: 0,
            candidate_first: 0,
            candidate_total: total,
            key_scheme: 1,
            candidate_size: 0,
            show_settings: false,
            t_out: 0,
            needs_layout_retry: false,
            anchor_span: None,
        }
    }

    /// Each of them fits its bar, at every size, and looks like no other.
    #[cfg(windows)]
    #[test]
    fn every_hint_is_drawn() {
        let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let (d2d, dw) = factories().unwrap();
        let hints: Vec<Hint> = [Hint::EnglishBreak, Hint::Marking].into_iter().chain((1..=user_words::RESULT_MAX).map(Hint::WordResult)).collect();
        for (dpi, size) in [(96, 0), (96, 2), (240, 0), (240, 2)] {
            let m = Metrics::for_size(dpi, size);
            let cap = m.hint_size(1920 / 2, 1920).0;
            let drawn: Vec<(i32, Vec<u8>)> = hints
                .iter()
                .map(|&h| draw_hint(h, &d2d, &dw, &m, true, 1920).map(|f| (f.w, pixels(&f))).unwrap_or_else(|| panic!("{h:?} at {dpi} dpi, size {size}")))
                .collect();
            for (i, (w, p)) in drawn.iter().enumerate() {
                assert!(*w < cap, "{:?} is cut off at {dpi} dpi, size {size}", hints[i]);
                assert!(!drawn[..i].iter().any(|(_, q)| q == p), "{:?} at {dpi} dpi, size {size}", hints[i]);
            }
        }
    }

    #[test]
    fn labels_are_the_nine_digits_or_letters() {
        for (keys, labels) in [(0, "123456789"), (1, "ASDFGHJKL")] {
            for (idx, c) in labels.chars().enumerate() {
                assert_eq!(candidate_label(keys, idx), Some([c as u16]), "keys {keys} idx {idx}");
            }
            for idx in (9..=30).chain([usize::MAX]) {
                assert_eq!(candidate_label(keys, idx), None, "keys {keys} idx {idx} must not overflow ASCII");
            }
        }
    }

    const MODES: [Mode; 6] = [Mode::VerticalCand, Mode::VerticalCandExpand, Mode::HorizontalCand, Mode::HorizontalCandExpand, Mode::VerticalPred, Mode::HorizontalPred];

    /// docs/spec/keys-and-composition.md §4.1.6: the numbered cells of every mode have the keys the core named, a row that is only shown has the Tab glyph
    /// whatever it named, and a redraw under the pointer, which draws a copy, has the labels of the first draw.
    #[test]
    fn the_labels_of_every_mode_follow_candidate_keys_and_survive_a_redraw() {
        for mode in MODES {
            for (keys, labels) in [(0, "123456789"), (1, "ASDFGHJKL")] {
                for selected in [Some(0), None] {
                    let shown = HoverSnap {
                        items: vec![vec![0x4E00]; 9],
                        mode,
                        selected,
                        keys,
                        footer: FooterSpec::from_parts(mode, 0, 9, 1, false),
                        metrics: Metrics::new(96),
                        light: true,
                        work_w: 1920,
                        work_h: 1040,
                        x: 0,
                        y: 0,
                    };
                    let want = if selected.is_none() && !mode.is_candidate_window() { "\u{21E5}" } else { labels };
                    for (what, snap) in [("first", &shown), ("redraw", &shown.clone())] {
                        let got: String = (0..45).filter_map(|i| snap.label(i)).map(|[c]| char::from_u32(u32::from(c)).unwrap()).collect();
                        assert_eq!(got, want, "{what} {mode:?} keys={keys} selected={selected:?}");
                    }
                }
            }
        }
    }

    /// The same from the core's answer: what `capture` takes from an `Out` has the labels its `candidate_keys` names, and the rest of what the window shows.
    #[test]
    fn an_answer_reaches_the_window_with_the_labels_it_names() {
        for (selected, vertical, columns, mode) in [
            (3, 0, 0, Mode::HorizontalCand),
            (3, 0, 9, Mode::HorizontalCandExpand),
            (3, 1, 0, Mode::VerticalCand),
            (3, 1, 3, Mode::VerticalCandExpand),
            (3, 2, 0, Mode::VerticalPred),
            (-1, 0, 0, Mode::HorizontalPred),
            (-1, 2, 0, Mode::VerticalPred),
        ] {
            for (candidate_keys, labels) in [(0, "123456789"), (1, "ASDFGHJKL")] {
                let candidates: Vec<Vec<u16>> = (0..9).map(|i| vec![0x4E00 + i]).collect();
                let out = Out {
                    candidate_selected: selected,
                    candidate_vertical: vertical,
                    candidate_columns: columns,
                    candidate_first: 9,
                    candidate_total: 27,
                    candidate_keys,
                    candidates: candidates.clone(),
                    ..crate::tip::empty_out()
                };
                let (m, s) = crate::candlayout::mode_of(&out).unwrap();
                let c = Cells::of(&out, m, s);
                assert!(c.items == candidates && c.mode == mode && c.selected == usize::try_from(selected).ok());
                assert_eq!((c.columns, c.candidate_first, c.candidate_total), (columns, 9, 27));
                let snap = HoverSnap {
                    footer: FooterSpec::from_parts(c.mode, c.candidate_first, c.candidate_total, 1, false),
                    items: c.items,
                    mode: c.mode,
                    selected: c.selected,
                    keys: c.keys,
                    metrics: Metrics::new(96),
                    light: true,
                    work_w: 1920,
                    work_h: 1040,
                    x: 0,
                    y: 0,
                };
                let got: String = (0..9).filter_map(|i| snap.label(i)).map(|[c]| char::from_u32(u32::from(c)).unwrap()).collect();
                assert_eq!(got, if selected < 0 { "\u{21E5}" } else { labels }, "{mode:?} candidate_keys={candidate_keys}");
            }
        }
    }

    #[cfg(windows)]
    thread_local! {
        /// The pixels of the last frame `present` handed to the window.
        pub(super) static PRESENTED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    #[cfg(windows)]
    pub(super) fn pixels(frame: &Frame) -> Vec<u8> {
        use windows::Win32::Graphics::Gdi::{GdiFlush, GetObjectW, BITMAP};
        let mut bm = BITMAP::default();
        // SAFETY: the live 32-bit DIB section of `frame`, `bmHeight` rows of `bmWidthBytes` at `bmBits`, read before `frame` is dropped.
        unsafe {
            let _ = GdiFlush();
            assert!(GetObjectW(frame.bitmap.into(), std::mem::size_of::<BITMAP>() as i32, Some(std::ptr::from_mut(&mut bm).cast())) != 0 && !bm.bmBits.is_null());
            std::slice::from_raw_parts(bm.bmBits.cast::<u8>(), bm.bmWidthBytes as usize * bm.bmHeight as usize).to_vec()
        }
    }

    /// The same on the window itself: with the pointer over a cell the frame changes, and once it has left the frame is, pixel for pixel, the one that was
    /// shown, with either set of labels. The two sets differ wherever a cell is numbered, and nowhere else.
    #[cfg(windows)]
    #[test]
    fn the_window_keeps_its_labels_under_the_pointer() {
        let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let frame = || PRESENTED.with(|p| p.borrow().clone());
        for mode in MODES {
            for selected in [Some(0), None] {
                let numbered = selected.is_some() || mode.is_candidate_window();
                let [digits, letters] = [0u8, 1].map(|keys| {
                    let mut v = sample_show(mode, 9, 9);
                    v.selected = selected;
                    v.keys = keys;
                    assert!(show_with_action(&v, None));
                    let shown = frame();
                    let (hwnd, _) = window_for_test().expect("candidate window created");
                    let (x, y) = with_state(|s| {
                        let g = s.borrow();
                        let r = g.as_ref().unwrap().regions.iter().find(|r| r.target == HitTarget::Item(1)).unwrap().rect;
                        ((r.left + 2) as i16, (r.top + 2) as i16)
                    });
                    // SAFETY: synchronously dispatching mouse messages to our own thread's window.
                    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(make_lparam(x, y))) };
                    assert!(frame() != shown, "{mode:?} keys={keys}: the cell under the pointer is highlighted");
                    // SAFETY: as above.
                    unsafe { SendMessageW(hwnd, WM_MOUSELEAVE, Some(WPARAM(0)), Some(LPARAM(0))) };
                    assert!(frame() == shown, "{mode:?} keys={keys}: the frame before the pointer came");
                    shown
                });
                assert_eq!(digits != letters, numbered, "{mode:?} selected={selected:?}");
            }
        }
        destroy();
    }

    /// Every label fits the room the layouts leave for it (they are the same for both sets), at every size and scale.
    #[cfg(windows)]
    #[test]
    fn every_label_fits_its_column() {
        let (_, dw) = factories().expect("Direct2D and DirectWrite");
        for size in 0u8..=2 {
            for dpi in [96, 120, 144, 192] {
                let m = Metrics::for_size(dpi, size);
                let (_, number_format) = formats(&dw, &m).expect("the fonts");
                let room = (m.text_x - m.number_x).min(m.expand_text_x - m.expand_number_x).min(m.horiz_num_w);
                for keys in 0..=1 {
                    for idx in 0..MAX_VISIBLE_ROWS {
                        let label = candidate_label(keys, idx).unwrap();
                        let w = measure_width(&layout(&dw, &label, &number_format, 1000, m.row).unwrap()).unwrap();
                        assert!(w <= room, "size {size} dpi {dpi} keys {keys} idx {idx}: {w} px in {room}");
                    }
                }
            }
        }
    }

    #[test]
    fn visible_bounds_caps_rows_and_clamps_selection() {
        assert_eq!(visible_bounds(0, 0), None);
        assert_eq!(visible_bounds(5, 2), Some((5, 2)));
        assert_eq!(visible_bounds(5, 10), Some((5, 4)));
        assert_eq!(visible_bounds(27, 15), Some((9, 8)));
    }

    #[test]
    fn password_and_pin_input_scopes_suppress_prediction_row() {
        for blocked in [31, 63, 64, 65, 66] {
            assert!(is_password_scope_id(blocked), "scope {blocked} must suppress popup");
        }
        for allowed in [0, 1, 47, 52, 61] {
            assert!(!is_password_scope_id(allowed), "scope {allowed} must not be treated as password/PIN");
        }
    }

    /// W8-07 / §3.1: `Frame::new` strictly enforces `1..=8192` px.
    #[cfg(windows)]
    #[test]
    fn frame_cap_enforces_8192_px_limit() {
        let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(Frame::new(0, 10).is_none());
        assert!(Frame::new(10, 0).is_none());
        assert!(Frame::new(-1, 10).is_none());
        assert!(Frame::new(MAX_FRAME_DIM + 1, 10).is_none());
        assert!(Frame::new(10, MAX_FRAME_DIM + 1).is_none());
        assert!(Frame::new(16, 16).is_some());
    }

    /// A shown window placed above the text (the text sits at the bottom of the work area) is updated in place: no move back to
    /// the text's bottom edge between two frames, which showed as a flicker on every key that redraws the window (e.g. ↓).
    #[cfg(windows)]
    #[test]
    fn update_of_shown_window_above_text_does_not_park_it_below() {
        use windows::Win32::UI::WindowsAndMessaging::{CallWindowProcW, GetWindowRect, GWLP_WNDPROC, SWP_NOMOVE, WINDOWPOS, WM_WINDOWPOSCHANGING, WNDPROC};
        thread_local! {
            static MOVES: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
            static ORIGINAL: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
        }
        unsafe extern "system" fn spy(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if msg == WM_WINDOWPOSCHANGING {
                // SAFETY: `WM_WINDOWPOSCHANGING` carries a valid `WINDOWPOS`.
                let wp = unsafe { &*(l.0 as *const WINDOWPOS) };
                if (wp.flags & SWP_NOMOVE).0 == 0 {
                    MOVES.with(|m| m.borrow_mut().push(wp.y));
                }
            }
            // SAFETY: the procedure this test replaced, called with the same arguments.
            unsafe {
                let original: WNDPROC = std::mem::transmute(ORIGINAL.with(|o| o.get()));
                CallWindowProcW(original, hwnd, msg, w, l)
            }
        }
        struct DestroyGuard;
        impl Drop for DestroyGuard {
            fn drop(&mut self) {
                destroy();
            }
        }
        struct SubclassGuard {
            hwnd: HWND,
            orig: isize,
        }
        impl Drop for SubclassGuard {
            fn drop(&mut self) {
                // SAFETY: restoring the thread's candidate window procedure saved when this guard was created.
                unsafe {
                    let _ = set_window_long_ptr(self.hwnd, GWLP_WNDPROC, self.orig);
                }
                ORIGINAL.with(|o| o.set(0));
            }
        }

        let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        destroy();
        let _destroy = DestroyGuard;
        let _dpi = DpiScope::enter();
        // SAFETY: plain monitor queries in the same Per-Monitor v2 DPI scope as `show_inner`.
        let work = unsafe {
            let mon = MonitorFromRect(&RECT { left: 100, top: 100, right: 101, bottom: 101 }, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            assert!(GetMonitorInfoW(mon, &mut mi).as_bool());
            mi.rcWork
        };
        let text = RECT { left: work.left + 100, top: work.bottom - 30, right: work.left + 160, bottom: work.bottom - 6 };
        let show = || {
            let mut v = sample_show(Mode::VerticalCand, 9, 9);
            v.rect = Some(text);
            v
        };
        assert!(show_with_action(&show(), None));
        let (hwnd, shown) = window_for_test().expect("candidate window created");
        assert!(shown);
        let mut initial_rect = RECT::default();
        // SAFETY: querying the candidate window's rect in PMv2 coordinates.
        assert!(unsafe { GetWindowRect(hwnd, &mut initial_rect) }.is_ok());
        assert!(initial_rect.bottom <= text.top, "initial window should open above text: win={initial_rect:?} text={text:?}");

        MOVES.with(|m| m.borrow_mut().clear());
        // SAFETY: subclassing this thread's window for the update only; `SubclassGuard` restores it on exit or unwind.
        let orig = unsafe {
            let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = spy;
            set_window_long_ptr(hwnd, GWLP_WNDPROC, f as usize as isize)
        };
        assert_ne!(orig, 0, "subclassing candidate window failed");
        ORIGINAL.with(|o| o.set(orig));
        let updated = {
            let _sub = SubclassGuard { hwnd, orig };
            show_with_action(&show(), None)
        };
        let mut after_rect = RECT::default();
        // SAFETY: querying the candidate window's rect after the update.
        assert!(unsafe { GetWindowRect(hwnd, &mut after_rect) }.is_ok());
        let still_shown = window_for_test().is_some_and(|(h, s)| h == hwnd && s);
        assert!(updated && still_shown, "the update redrew the same, still shown window");
        assert!(after_rect.bottom <= text.top, "updated window should remain above text: win={after_rect:?} text={text:?}");
        let moves = MOVES.with(|m| m.take());
        assert!(moves.iter().all(|&y| y < text.top), "window parked below the text during the update: {moves:?}");
    }

    /// W8-02 / §3.1: verifies `GWLP_USERDATA == 0`, `GCL_CBWNDEXTRA == 0`, unpaired/hidden/cross-page
    /// `WM_LBUTTONUP` is ignored, paired click fires once, and spoofed `WM_MOUSEWHEEL` (`32760`, `i16::MIN`)
    /// fires at most 1 `CandAction::Page` per message.
    #[cfg(windows)]
    #[test]
    fn wnd_proc_security_invariants_click_pairing_and_wheel_cap() {
        let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let log: Rc<RefCell<Vec<CandAction>>> = Rc::new(RefCell::new(Vec::new()));
        let log_cb = log.clone();
        let cb: ActionCb = Rc::new(move |act| log_cb.borrow_mut().push(act));

        show_with_action(&sample_show(Mode::VerticalCand, 9, 30), Some(cb.clone()));
        let (hwnd, shown) = window_for_test().expect("candidate window created");
        assert!(shown);

        // SAFETY: querying our own thread's window attributes (W8-02).
        unsafe {
            let (userdata, cbwndextra) = window_userdata_and_extra(hwnd);
            assert_eq!(userdata, 0, "GWLP_USERDATA must always be 0");
            assert_eq!(cbwndextra, 0, "GCL_CBWNDEXTRA must always be 0");
        }

        // Read item 0 and item 1 client coordinates from STATE.
        let (p0, p1) = with_state(|s| {
            let g = s.borrow();
            let st = g.as_ref().unwrap();
            let r0 = st.regions.iter().find(|r| r.target == HitTarget::Item(0)).unwrap().rect;
            let r1 = st.regions.iter().find(|r| r.target == HitTarget::Item(1)).unwrap().rect;
            (((r0.left + 2) as i16, (r0.top + 2) as i16), ((r1.left + 2) as i16, (r1.top + 2) as i16))
        });

        // SAFETY: synchronously dispatching mouse/wheel messages to our own thread's window.
        unsafe {
            // 1. Unpaired WM_LBUTTONUP does nothing.
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            assert!(log.borrow().is_empty(), "unpaired WM_LBUTTONUP must not fire");

            // 2. Mismatched DOWN(0) -> UP(1) does nothing.
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam(p1.0, p1.1)));
            assert!(log.borrow().is_empty(), "mismatched DOWN/UP must not fire");

            // 3. DOWN(0) -> WM_CANCELMODE -> UP(0) does nothing.
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            let _ = SendMessageW(hwnd, WM_CANCELMODE, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            assert!(log.borrow().is_empty(), "WM_CANCELMODE must clear pressed target");

            // 4. DOWN(0) -> page update -> UP(0) does nothing (cross-page misclick blocked).
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            show_with_action(&sample_show(Mode::VerticalCand, 9, 30), Some(cb.clone()));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            assert!(log.borrow().is_empty(), "page update must clear pressed target");

            // 5. Paired DOWN(0) -> UP(0) fires Pick(0) exactly once.
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            assert_eq!(&*log.borrow(), &[CandAction::Pick(0)]);
            log.borrow_mut().clear();

            // 6. Spoofed WM_MOUSEWHEEL delta = 32760 emits AT MOST 1 Page(-1); delta = i16::MIN emits AT MOST 1 Page(+1).
            let _ = SendMessageW(hwnd, WM_MOUSEWHEEL, Some(make_wheel_wparam(32760)), Some(LPARAM(0)));
            assert_eq!(&*log.borrow(), &[CandAction::Page(-1)], "delta=32760 emits at most 1 page");
            log.borrow_mut().clear();
            let _ = SendMessageW(hwnd, WM_MOUSEWHEEL, Some(make_wheel_wparam(i16::MIN)), Some(LPARAM(0)));
            assert_eq!(&*log.borrow(), &[CandAction::Page(1)], "delta=i16::MIN emits at most 1 page without overflow");
            log.borrow_mut().clear();

            // 7. Hidden window ignores DOWN/UP and wheel.
            hide();
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam(p0.0, p0.1)));
            let _ = SendMessageW(hwnd, WM_MOUSEWHEEL, Some(make_wheel_wparam(-120)), Some(LPARAM(0)));
            assert!(log.borrow().is_empty(), "hidden window must ignore clicks and wheel");
        }
        destroy();
    }
}
