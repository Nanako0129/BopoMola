//! The text service object (docs/spec/windows-tip.md §3.5): activation, the key sink, the focus sinks and the composition sink.
//! One instance per UI thread. The core, in the resident host, decides what a key does (`client` carries it there and back,
//! docs/spec/windows-tip.md §5); this file maps keys in, applies the answer to the document (`doc`), and ends compositions in time.
//!
//! The semantic rerank (docs/spec/windows-tip.md §5.4): the host computes it off the key path and never pushes it. While an answer says something is pending, a thread timer
//! (`poll_timer`, every 30 ms, on this UI thread's message loop) asks for an asynchronous edit session on the composition's context; inside it the host is
//! asked and the snapshot written (`poll::Poller` holds the rules, `PollSession` is its view of TSF and the pipe).
#[cfg(windows)]
use crate::appinfo;
#[cfg(windows)]
use crate::cand;
use crate::cand::Hint;
use crate::cjk_spacing;
use crate::cjk_spacing::LastCharKind;
use crate::client::{self, may_pipeline, PeekPending, PendingKeyMeta, PipeKey, PipeState, Pipelined, ReapResult, Reply};
#[cfg(windows)]
use crate::display::{DisplayEnum, DisplayInfo};
#[cfg(windows)]
use crate::doc::{self, Comp, CompSlot};
#[cfg(windows)]
use crate::guard;
#[cfg(windows)]
use crate::guids::{CLSID_SHANJIE, DISPLAY_ATTR_ACTIVE, DISPLAY_ATTR_COMPOSING, LANGID_ZH_TW, PROFILE_SHANJIE};
#[cfg(windows)]
use crate::keypad;
use crate::keys::{self, map_key, may_eat, may_eat_either, EditChord, Key, KeypadNavKey, Mods};
#[cfg(windows)]
use crate::langbar::{self, LangBarButton, LearningPause};
#[cfg(windows)]
use crate::layout_retry::{BeginRetry, CompAnchorCache, LayoutRetryGate};
#[cfg(windows)]
use crate::leftctx;
#[cfg(windows)]
use crate::modehint;
#[cfg(windows)]
use crate::poll::{self, ApplyEffect, Asked, Poller, Presentation, WriteOutcome};
use crate::poll::RowAction;
#[cfg(windows)]
use crate::shift_tap::{self, IdleModeHintTracker, ShiftTap};
use crate::timing;
#[cfg(windows)]
use crate::timing::session_site;
#[cfg(windows)]
use crate::token;
#[cfg(windows)]
use crate::uielem;
use shanjie_win_proto::wipe::Wipe;
use shanjie_win_proto::ClientConfig;
use shanjie_win_proto::Out;
#[cfg(any(windows, test))]
use std::cell::Cell;
#[cfg(windows)]
use std::cell::RefCell;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};
#[cfg(windows)]
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::core::{BOOL, BSTR, PCWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, E_ACCESSDENIED, E_INVALIDARG, E_NOINTERFACE, HANDLE, HWND, LPARAM, WPARAM};
#[cfg(windows)]
use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
#[cfg(windows)]
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
#[cfg(windows)]
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
#[cfg(windows)]
use windows::Win32::System::StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_NAME};
#[cfg(windows)]
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, InitializeProcThreadAttributeList, OpenProcessToken, UpdateProcThreadAttribute,
    CREATE_BREAKAWAY_FROM_JOB, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY, STARTUPINFOEXW, STARTUPINFOW,
};
#[cfg(windows)]
use windows::Win32::System::Variant::VARIANT;
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
#[cfg(windows)]
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
#[cfg(windows)]
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, IEnumTfDisplayAttributeInfo, ITfCategoryMgr, ITfCompartmentEventSink, ITfCompartmentEventSink_Impl, ITfCompartmentMgr, ITfComposition, ITfCompositionSink,
    ITfCompositionSink_Impl, ITfContext, ITfContextView, ITfDisplayAttributeInfo, ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfFnConfigure, ITfFnConfigure_Impl,
    ITfFunction, ITfFunctionProvider, ITfFunctionProvider_Impl, ITfFunction_Impl, ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemMgr,
    ITfSource, ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl, ITfTextLayoutSink, ITfTextLayoutSink_Impl, ITfThreadFocusSink, ITfThreadFocusSink_Impl, ITfThreadMgr,
    ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl, ITfUIElementMgr, TfLayoutCode, GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    GUID_PROP_ATTRIBUTE, TF_LC_CHANGE, TF_LC_DESTROY, TF_MOD_ALT, TF_MOD_CONTROL, TF_MOD_ON_KEYUP, TF_PRESERVEDKEY, TF_TMAE_SECUREMODE, TF_TMAE_UIELEMENTENABLEDONLY,
};
#[cfg(all(windows, feature = "timing"))]
use windows::Win32::UI::TextServices::TF_SD_READONLY;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsWindow, KillTimer, SetTimer, USER_TIMER_MINIMUM};
#[cfg(windows)]
use windows_core::{implement, ComObject, Error, IUnknown, IUnknownImpl, Interface, Ref, Result, GUID};

/// Win32 `CreateProcessW` flag values, `TF_TMAE_SECUREMODE`, `SYSTEM_RID`, and `ERROR_ACCESS_DENIED`, kept portable
/// so cross-platform unit tests exercise the launch and F3 secure-context matrices on Linux and Windows in CI (and macOS locally).
const FLAG_CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
const FLAG_CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
const FLAG_EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
const FLAG_TF_TMAE_SECUREMODE: u32 = 0x0000_0002;
const PORTABLE_SYSTEM_RID: u32 = 0x4000;

#[cfg(windows)]
const _: () = {
    assert!(FLAG_CREATE_UNICODE_ENVIRONMENT == CREATE_UNICODE_ENVIRONMENT.0);
    assert!(FLAG_CREATE_BREAKAWAY_FROM_JOB == CREATE_BREAKAWAY_FROM_JOB.0);
    assert!(FLAG_EXTENDED_STARTUPINFO_PRESENT == EXTENDED_STARTUPINFO_PRESENT.0);
    assert!(WIN32_ERROR_ACCESS_DENIED == ERROR_ACCESS_DENIED.0);
    assert!(FLAG_TF_TMAE_SECUREMODE == TF_TMAE_SECUREMODE);
    assert!(PORTABLE_SYSTEM_RID == token::SYSTEM_RID);
};

/// Portable security-context token summary for `activate_blocked_for_context` (S5-SECURE F3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivateTokenFacts {
    pub(crate) is_service_account: bool,
    pub(crate) integrity: u32,
    pub(crate) session: u32,
}

#[cfg(windows)]
impl ActivateTokenFacts {
    fn from_token(f: &token::Facts) -> Self {
        Self {
            is_service_account: token::is_service_account(&f.user),
            integrity: f.integrity,
            session: f.session,
        }
    }
}

/// Pure F3 defense-in-depth activation gate (S5-SECURE).
/// Returns `true` (block activation and remain an inert zero-TLS stub) when ANY of:
/// - `flags & TF_TMAE_SECUREMODE != 0`
/// - `facts` is `None` (fail-closed when process token cannot be queried)
/// - process runs as a service account (`SYSTEM`, `LocalService`, `NetworkService`)
/// - process integrity is `>= SYSTEM_RID` (`0x4000`)
/// - process runs in session `0`
/// - current thread desktop name equals `"Winlogon"` (ASCII case-insensitive; `None` is treated as
///   non-match on `activate()` so AppContainer callers on `Default` desktop remain working).
///
/// Elevated admin processes (`HIGH_RID = 0x3000`) and AppContainer processes on `Default` desktop return `false`.
pub(crate) fn activate_blocked_for_context(
    flags: u32,
    facts: Option<ActivateTokenFacts>,
    desktop_name: Option<&str>,
) -> bool {
    if flags & FLAG_TF_TMAE_SECUREMODE != 0 {
        return true;
    }
    let Some(f) = facts else {
        return true;
    };
    if f.is_service_account || f.integrity >= PORTABLE_SYSTEM_RID || f.session == 0 {
        return true;
    }
    desktop_name.is_some_and(|name| name.eq_ignore_ascii_case("Winlogon"))
}

/// Pure F2 desktop gate for `launch_settings()` (S5-SECURE).
/// Rejects `"Winlogon"` (ASCII case-insensitive), empty names, and unreadable thread desktop (`None`)
/// on non-AppContainer callers (all callers reaching this gate already passed `token_allows_settings`).
pub(crate) fn desktop_allows_settings(desktop_name: Option<&str>) -> bool {
    match desktop_name {
        Some(name) if !name.is_empty() => !name.eq_ignore_ascii_case("Winlogon"),
        _ => false,
    }
}

/// Queries the current thread's desktop name via `GetThreadDesktop(GetCurrentThreadId())` +
/// `GetUserObjectInformationW(UOI_NAME)` with zero TLS or side effects (S5-SECURE F2/F3).
/// Note: `GetThreadDesktop` returns a non-owned handle that must NOT be closed with `CloseDesktop`.
#[cfg(windows)]
fn current_thread_desktop_name() -> Option<String> {
    // SAFETY: plain thread query; returned `HDESK` is not owned and must not be closed.
    let hdesk = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok()?;
    if hdesk.is_invalid() {
        return None;
    }
    let mut needed = 0u32;
    // SAFETY: size query with null buffer on live non-owned thread desktop handle.
    let _ = unsafe { GetUserObjectInformationW(HANDLE(hdesk.0), UOI_NAME, None, 0, Some(&mut needed)) };
    if needed == 0 || needed > 4096 || (needed as usize) % 2 != 0 {
        return None;
    }
    let mut buf = vec![0u16; (needed as usize) / 2];
    let mut written = 0u32;
    // SAFETY: `buf` is `needed` bytes long and 2-byte aligned; `hdesk` is valid for this thread.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            needed,
            Some(&mut written),
        )
    }
    .ok()?;
    let units = ((written as usize) / 2).min(buf.len());
    let slice = &buf[..units];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16(&slice[..end]).ok()
}

/// Pure decision for suppressing TIP-owned `WS_EX_TOPMOST` D2D auxiliary popups (`modehint`,
/// `cand::show_hint`, floating `keypad`, and passive prediction rows that bypass `ITfUIElementMgr`)
/// when the host is in UILess mode (`TF_TMAE_UIELEMENTENABLEDONLY` or active `HostDraws` UIElement
/// session) or running Direct3D exclusive fullscreen (`QUNS_RUNNING_D3D_FULL_SCREEN`).
pub(crate) const fn should_suppress_d2d_popups(uiless_thread: bool, host_draws_ui: bool, d3d_fullscreen: bool) -> bool {
    uiless_thread || host_draws_ui || d3d_fullscreen
}

/// Pure decision for suppressing the D2D fallback popup when an interactive candidate list
/// (`selected.is_some()`) gets `Decision::DrawD2D` from `ITfUIElementMgr` (or has no manager).
/// Excludes `host_draws_ui` because the current `update_or_begin` call just chose `DrawD2D`.
pub(crate) const fn should_suppress_d2d_cand_fallback(uiless_thread: bool, d3d_fullscreen: bool) -> bool {
    uiless_thread || d3d_fullscreen
}

/// True iff Windows reports Direct3D exclusive fullscreen (`QUNS_RUNNING_D3D_FULL_SCREEN`) and the
/// foreground window belongs to this host process. Prevents `WS_EX_TOPMOST` D2D popups from kicking
/// exclusive-fullscreen games back to the desktop while never affecting unrelated desktop applications.
#[cfg(windows)]
fn is_d3d_fullscreen_process() -> bool {
    // SAFETY: plain read-only Win32 queries with zero `SendMessage` and zero `RefCell` borrows.
    unsafe {
        if SHQueryUserNotificationState() != Ok(QUNS_RUNNING_D3D_FULL_SCREEN) {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut fg_pid = 0u32;
        let _ = GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        fg_pid != 0 && fg_pid == GetCurrentProcessId()
    }
}

/// Computes the primary `CreateProcessW` flags for launching `shanjie-settings.exe`:
/// always `CREATE_UNICODE_ENVIRONMENT | CREATE_BREAKAWAY_FROM_JOB`, plus
/// `EXTENDED_STARTUPINFO_PRESENT` when the caller has package identity (to attach
/// `PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY = PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_OVERRIDE`).
pub(crate) const fn settings_launch_flags(packaged: bool) -> u32 {
    let base = FLAG_CREATE_UNICODE_ENVIRONMENT | FLAG_CREATE_BREAKAWAY_FROM_JOB;
    if packaged {
        base | FLAG_EXTENDED_STARTUPINFO_PRESENT
    } else {
        base
    }
}

/// Computes fallback `CreateProcessW` flags when the primary launch fails with `last_err`.
///
/// Only `ERROR_ACCESS_DENIED` (5) — returned when the caller lives in a Job Object without
/// `JOB_OBJECT_LIMIT_BREAKAWAY_OK` — triggers a single retry with `CREATE_BREAKAWAY_FROM_JOB`
/// stripped while preserving `CREATE_UNICODE_ENVIRONMENT` (and `EXTENDED_STARTUPINFO_PRESENT`
/// when `packaged`). Every other error code returns `None` (no retry).
pub(crate) const fn settings_launch_fallback_flags(packaged: bool, last_err: u32) -> Option<u32> {
    if last_err != WIN32_ERROR_ACCESS_DENIED {
        return None;
    }
    Some(settings_launch_flags(packaged) & !FLAG_CREATE_BREAKAWAY_FROM_JOB)
}

/// Returns the printable ASCII character to insert directly when `OnTestKeyDown` already claimed
/// the key (`composing_before == true`) and the core returned without handling the key itself
/// (`!out.handled && out.preedit.is_empty() && out.candidate_selected < 0`, e.g. Rule 21), so
/// IMM32/CUAS hosts do not swallow `VK_PROCESSKEY`.
pub(crate) fn passthrough_commit_char(composing_before: bool, out: &Out, vk: u32, mods: Mods) -> Option<char> {
    if composing_before && !out.core_error && !out.handled && out.preedit.is_empty() && out.candidate_selected < 0 {
        keys::passthrough_ascii(vk, mods)
    } else {
        None
    }
}

pub(crate) fn mods_to_bits(m: Mods) -> u32 {
    u32::from(m.shift)
        | (u32::from(m.ctrl) << 1)
        | (u32::from(m.alt) << 2)
        | (u32::from(m.win) << 3)
        | (u32::from(m.caps) << 4)
}

pub(crate) fn bits_to_mods(bits: u32) -> Mods {
    Mods {
        shift: bits & (1 << 0) != 0,
        ctrl: bits & (1 << 1) != 0,
        alt: bits & (1 << 2) != 0,
        win: bits & (1 << 3) != 0,
        caps: bits & (1 << 4) != 0,
    }
}

#[cfg(any(windows, test))]
pub(crate) fn empty_out() -> Out {
    Out {
        config_gen: 0,
        ran: true,
        core_error: false,
        took_over: false,
        handled: true,
        pending: false,
        pred_pending: false,
        full_width: false,
        commit: Vec::new(),
        preedit: Vec::new(),
        cursor_utf16: 0,
        candidate_selected: -1,
        candidate_first: 0,
        candidate_total: 0,
        candidate_vertical: 0,
        candidate_columns: 0,
        english_run_utf16_start: 0,
        english_run_utf16_len: 0,
        active_span_utf16_start: 0,
        active_span_utf16_len: 0,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        candidate_keys: 0,
        user_word_marking: false,
        user_word_result: 0,
        candidates: Vec::new(),
    }
}

pub(crate) struct KeyApplied<S> {
    pub ran: bool,
    pub eaten: bool,
    pub page_keys_open: bool,
    pub sel_open: bool,
    pub action: RowAction<S>,
    pub pending: bool,
    pub pred_pending: bool,
    /// The host was told to let go of this context while the answer was applied: nothing more may be sent for it from here.
    pub released_host: bool,
    pub t_out: u64,
}

/// The most keys that are kept until the answers in front of them have come (`TypedAhead`), as many as may be in flight.
const TYPED_AHEAD_MAX: usize = client::INFLIGHT_MAX;

/// A key that was typed while earlier ones were in flight and cannot be sent behind them, because what it means hangs on them: after a switch to or from
/// English the host has to be told of the switch first. `vk` 0: no key, the switch itself. Neither `Debug` nor `Clone`, and zeroed when it leaves (R2).
#[derive(Default)]
struct AheadKey {
    vk: u32,
    mods: u32,
    /// It was typed in English mode.
    ascii: bool,
    t_start_us: u64,
}

impl AheadKey {
    fn wipe(&mut self) {
        // SAFETY: aligned mutable references to own fields; the volatile writes and the fence keep the compiler from dropping them (R2).
        unsafe {
            std::ptr::write_volatile(&mut self.vk, 0);
            std::ptr::write_volatile(&mut self.mods, 0);
            std::ptr::write_volatile(&mut self.ascii, false);
            std::ptr::write_volatile(&mut self.t_start_us, 0);
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}

impl Drop for AheadKey {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// The keys typed ahead, in the order they were typed (docs/spec/windows-tip.md §5.4). They are ours: each was eaten when it was pressed, and is typed by
/// `type_ahead` once the answers in front are in. There are some only while a key is in flight; whatever gives those up drops these too.
pub(crate) struct TypedAhead {
    /// Never grows past the capacity it is made with, so no copy of a key stays behind in freed memory.
    keys: std::collections::VecDeque<AheadKey>,
}

impl Default for TypedAhead {
    fn default() -> Self {
        Self::new()
    }
}

impl TypedAhead {
    pub(crate) const fn new() -> Self {
        Self { keys: std::collections::VecDeque::new() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// `false`, and nothing kept, when it is full.
    fn push(&mut self, vk: u32, mods: Mods, ascii: bool, t_start_us: u64) -> bool {
        if self.keys.len() == TYPED_AHEAD_MAX {
            return false;
        }
        if self.keys.capacity() < TYPED_AHEAD_MAX {
            self.keys.reserve_exact(TYPED_AHEAD_MAX - self.keys.len());
        }
        self.keys.push_back(AheadKey { vk, mods: mods_to_bits(mods), ascii, t_start_us });
        true
    }

    /// The mode was switched here. When it is full the switch is only seen once the next key is typed, or all are.
    pub(crate) fn push_switch(&mut self, ascii: bool) {
        let _ = self.push(0, Mods::default(), ascii, 0);
    }

    /// The mode the first key was typed in.
    fn front_ascii(&self) -> Option<bool> {
        self.keys.front().map(|k| k.ascii)
    }

    fn pop(&mut self) -> Option<AheadKey> {
        // Copied out, and the place it lay in zeroed.
        let taken = self.keys.front_mut().map(std::mem::take)?;
        drop(self.keys.pop_front());
        Some(taken)
    }

    /// A Backspace right behind a letter typed in English takes that letter back. `false`: the last key is none, and the Backspace is for the answers.
    fn take_back_letter(&mut self) -> bool {
        let letter = self.keys.back().is_some_and(|k| k.ascii && k.vk != 0);
        if let Some(k) = self.keys.back_mut().filter(|_| letter) {
            k.wipe();
            drop(self.keys.pop_back());
        }
        letter
    }

    pub(crate) fn clear(&mut self) {
        self.keys.iter_mut().for_each(AheadKey::wipe);
        self.keys.clear();
    }
}

pub(crate) trait PendingKeySessionPort<S> {
    /// Whether the host takes the keys of the open composition as English. `false` without one: every composition starts in Chinese.
    fn comp_ascii(&self) -> bool;
    fn set_comp_ascii(&mut self, ascii: bool);
    /// The mode the field is in by now, whatever the host was last told.
    fn ascii_wanted(&self) -> bool;
    /// `T_SET_ASCII`. Only with nothing in flight.
    fn send_set_ascii(&mut self, ascii: bool) -> Reply;
    /// How much of what is composed is an unfinished Zhuyin syllable, in UTF-16 units.
    fn unfinished_len(&self) -> u32;
    /// Ends the composition with its text left in place, but for the unfinished syllable.
    fn end_comp_without_unfinished(&mut self);
    fn with_ahead<R>(&mut self, f: impl FnOnce(&mut TypedAhead) -> R) -> R;
    /// Keys are in flight for this session's context from now on.
    fn set_pending_ctx(&mut self);
    fn clear_pending_ctx(&mut self);
    /// Whether the field takes no text of ours any more: disabled, or a password field. Asked again before every late answer is written, because
    /// the field may have changed since its key was pressed. A field whose type cannot be read is not one (it is only not learned from).
    fn field_refuses_text(&mut self) -> bool;
    fn has_comp(&self) -> bool;
    fn live_page_keys_open(&self) -> bool;
    fn live_sel_open(&self) -> bool;
    /// Whether the last answer taken had a window that is picked from with letters.
    fn live_letters_pick(&self) -> bool;
    /// Whether the last answer taken had part of the composition marked.
    fn live_marked(&self) -> bool;
    fn reset_last_char_kind(&mut self);
    fn end_stale_comp(&mut self);
    fn end_comp_on_apply_err(&mut self);
    fn release_host(&mut self);
    fn doc_apply(&mut self, out: &Out) -> std::result::Result<(), ApplyError>;
    fn doc_apply_empty_escape(&mut self) -> bool;
    fn insert_passthrough_ascii(&mut self, ch: char, vk: u32, mods: Mods) -> bool;
    /// The full-width state of this session's context.
    fn full_width(&self) -> bool;
    /// English in the full-width state with nothing composed: `full`, or `half` in a field that must not get full-width text, which also ends the state.
    fn insert_idle_full_width(&mut self, full: char, half: char) -> bool;
    fn note_unhandled_passthrough(&mut self, vk: u32, mods: Mods);
    fn update_last_preedit(&mut self, out: &Out);
    fn capture_ui_action(&mut self, out: &Out, t_out: u64) -> RowAction<S>;
    fn action_has_cand(&self, action: &RowAction<S>) -> bool {
        matches!(action, RowAction::Replace(Some(_)))
    }
    fn now_us(&self) -> u64;
    /// The clock of `reap_pending_key`.
    fn now_ms(&self) -> u64;
    fn record_timing(&mut self, event: u32, a: u64, b: u64);
    /// The answer to `vk` said what became of a mark: if that key is still down, its auto-repeat is eaten from now on.
    fn eat_repeats_of(&mut self, vk: u32);
    /// Whether the key at hand is such a repeat.
    fn eats_repeat(&mut self, vk: u32) -> bool;
    /// `None`: only what has arrived; `Some`: wait until then at the latest.
    fn reap_pending_key(&mut self, wait_until_ms: Option<u64>) -> ReapResult;
    fn escape_pending_key(&mut self);
    fn keys_in_flight(&self) -> usize;
    /// The virtual key of the front key in flight.
    fn front_key(&self) -> Option<u32>;
    fn ascii_on_cfg(&self) -> bool;
    /// `key_scheme` of the live or last-seen config (`None` before any `Welcome`), for `keys::route_caps`.
    fn key_scheme(&self) -> Option<u8>;
    /// Double or Hanyu Pinyin: the candidate window is open all the while something is composed.
    fn window_while_composing(&self) -> bool;
    fn allows_left_context_for(&self, k: Key) -> bool;
    fn sample_allow_learning(&mut self) -> bool;
    fn read_left_context(&mut self) -> Vec<u16>;
    fn send_key(&mut self, k: Key, composing: bool, allow_learning: bool, left_context: Vec<u16>, meta: &PendingKeyMeta) -> Reply;
    /// Samples the field afresh: (a password field or an app that is not learned from, learning allowed).
    fn sample_pipeline(&mut self) -> (bool, bool);
    /// Sends a key behind the ones in flight without waiting for its answer.
    fn pipeline_key(&mut self, k: Key, allow_learning: bool, meta: &PendingKeyMeta) -> Pipelined;
}

/// `doc::apply` failed (docs/spec/windows-tip.md §3.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ApplyError {
    /// The `HRESULT` as its bits.
    pub(crate) hr: u32,
    /// The document's text had changed before the failure.
    pub(crate) wrote: bool,
}

impl ApplyError {
    /// Whether the key that `out` answers is still kept from the app: its text is in the document, so the app would type it a second time. Not when
    /// the core left the key to the app (`handled` 0, e.g. Shift+Enter that first sends the composition): what went in is the text before the key.
    pub(crate) fn eats_key(self, out: &Out) -> bool {
        self.wrote && out.handled
    }
}

pub(crate) fn apply_key_out_port<S, P: PendingKeySessionPort<S>>(
    port: &mut P,
    meta: PendingKeyMeta,
    out: &Out,
    t_out: u64,
    apply_site: u64,
) -> std::result::Result<KeyApplied<S>, ApplyError> {
    if out.took_over {
        port.reset_last_char_kind();
        port.end_stale_comp();
    }
    if out.core_error {
        return Ok(KeyApplied {
            ran: true,
            eaten: false,
            page_keys_open: false,
            sel_open: false,
            action: RowAction::Hide,
            pending: false,
            pred_pending: false,
            released_host: false,
            t_out,
        });
    }
    if out.user_word_result != 0 {
        port.eat_repeats_of(meta.vk);
    }
    if let Err(e) = port.doc_apply(out) {
        port.record_timing(timing::EV_DOC_APPLY_FAILED, apply_site, u64::from(e.hr));
        port.reset_last_char_kind();
        port.end_comp_on_apply_err();
        port.release_host();
        return Err(e);
    }
    let mods = bits_to_mods(meta.mods);
    let eaten = if let Some(ch) = passthrough_commit_char(meta.composing_before, out, meta.vk, mods) {
        port.insert_passthrough_ascii(ch, meta.vk, mods)
    } else {
        if !out.handled {
            port.note_unhandled_passthrough(meta.vk, mods);
        }
        out.handled
    };
    port.update_last_preedit(out);
    let mut page_keys_open = keys::page_keys_open(out);
    let mut sel_open = out.candidate_selected >= 0;
    let mut action = port.capture_ui_action(out, t_out);
    // SEC-SM-01 / §2.3: never leave an invisible S0 symbol menu modal open when candidate capture was suppressed or failed.
    let released_host = !port.has_comp() && sel_open && !port.action_has_cand(&action);
    if released_host {
        port.release_host();
        sel_open = false;
        page_keys_open = false;
        action = RowAction::Hide;
    }
    Ok(KeyApplied {
        ran: true,
        eaten,
        page_keys_open,
        sel_open,
        action,
        pending: out.pending,
        pred_pending: out.pred_pending,
        released_host,
        t_out,
    })
}

/// Why `reap_inflight` stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReapState {
    /// Every key in flight was answered.
    Drained,
    /// The front key's answer has not come.
    StillPending,
    /// The connection failed: every key in flight is given up, the composition ended (`end_after_failure`).
    Failed,
    /// The document refused an answer: as `Failed`, and the host was told to let go.
    ApplyFailed,
    /// The host was told to let go while an answer was applied; the keys behind it are given up.
    Released,
    /// The field takes no text any more: nothing was written, the composition is cleared. Or the app took the focus away or ended the composition
    /// while an answer was written: the rest was given up there and then.
    Voided,
}

/// Gives up the keys in flight because their field takes no text any more: their answers are dropped, the host lets go, and what is composed is
/// cleared, not left behind as text.
pub(crate) fn void_inflight<S, P: PendingKeySessionPort<S>>(port: &mut P) {
    port.with_ahead(TypedAhead::clear);
    port.release_host();
    if port.has_comp() {
        let _ = port.doc_apply_empty_escape();
    }
    port.reset_last_char_kind();
    port.clear_pending_ctx();
}

/// Ends the composition of keys in flight that are lost: with its text left in place, or cleared where the field takes no text any more.
pub(crate) fn end_after_failure<S, P: PendingKeySessionPort<S>>(port: &mut P) {
    if port.field_refuses_text() {
        return void_inflight(port);
    }
    port.release_host();
    port.end_stale_comp();
    port.reset_last_char_kind();
    port.clear_pending_ctx();
}

/// The timer found that the host is gone or out of time, and the keys in flight are given up already (`client::fail_pending_key`): the composition ends, and
/// what was typed ahead goes in behind it, as where `reap_inflight` finds the same (`process_pending_timer_reap`).
pub(crate) fn process_failed_wait<S, P: PendingKeySessionPort<S>>(port: &mut P) -> TimerReapOutcome<S> {
    end_after_failure(port);
    finish_timer_reap(port, ReapState::Failed, None)
}

/// The keys in flight are given up because from now on every key is the app's: the text on the screen stays, and nothing that was typed ahead is kept.
pub(crate) fn give_up_for_passthrough<S, P: PendingKeySessionPort<S>>(port: &mut P) {
    end_after_failure(port);
    port.with_ahead(TypedAhead::clear);
}

/// Takes the answers of the keys in flight in the order they were sent and applies each before the next (docs/spec/windows-tip.md §5.4), until the
/// queue is empty, an answer has not come by `wait_until_ms` (`None`: does not wait), or something fails. Returns the last one applied: the screen
/// shows that one, whatever came after it.
pub(crate) fn reap_inflight<S, P: PendingKeySessionPort<S>>(port: &mut P, wait_until_ms: Option<u64>) -> (ReapState, Option<KeyApplied<S>>) {
    let mut last = None;
    // One more than can be in flight: the last round finds the queue empty.
    for _ in 0..=client::INFLIGHT_MAX {
        let (mut out, meta) = match port.reap_pending_key(wait_until_ms) {
            ReapResult::NoPending => {
                port.clear_pending_ctx();
                break;
            }
            ReapResult::StillPending => return (ReapState::StillPending, last),
            ReapResult::Failed { .. } => {
                end_after_failure(port);
                return (ReapState::Failed, last);
            }
            ReapResult::Out(out, meta) => (out, meta),
        };
        if port.field_refuses_text() {
            out.wipe();
            void_inflight(port);
            return (ReapState::Voided, None);
        }
        let behind = port.keys_in_flight();
        let t_out = port.now_us();
        let t_start_us = meta.t_start_us;
        match apply_key_out_port(port, meta, &out, t_out, timing::doc_apply_site::PENDING_REAP) {
            Ok(applied) => {
                port.record_timing(timing::EV_KEY, t_start_us, port.now_us());
                // An empty queue is not the same as every key answered: giving up always takes all of them. (Fewer, but some, is an answer that the
                // timer took meanwhile, in an app that runs its message loop while it is written to.)
                if !applied.released_host && behind > 0 && port.keys_in_flight() == 0 {
                    port.clear_pending_ctx();
                    return (ReapState::Voided, None);
                }
                let released = applied.released_host;
                last = Some(applied);
                if released {
                    port.clear_pending_ctx();
                    return (ReapState::Released, last);
                }
            }
            Err(_) => {
                port.clear_pending_ctx();
                return (ReapState::ApplyFailed, last);
            }
        }
    }
    (ReapState::Drained, last)
}

pub(crate) enum TimerReapOutcome<S> {
    /// At least one answer was applied; keys may still be in flight.
    Applied(KeyApplied<S>),
    StillPending,
    Failed,
    ApplyFailed,
    NoPending,
}

/// An answer that leaves no window on the screen.
fn nothing_shown<S>(t_out: u64) -> KeyApplied<S> {
    KeyApplied {
        ran: true,
        eaten: true,
        page_keys_open: false,
        sel_open: false,
        action: RowAction::Hide,
        pending: false,
        pred_pending: false,
        released_host: false,
        t_out,
    }
}

pub(crate) enum ModeSwitch<S> {
    /// There is no composition, or it is in that mode already.
    Same,
    /// The host switched, and its answer is in the document. The composition may have ended with it.
    Done(KeyApplied<S>),
    /// The unfinished syllable is being taken back and the answer to that has not come: to be asked again when it has.
    Pending(Option<KeyApplied<S>>),
    /// The host is out of reach: the composition ended with its text left in place.
    Ended(KeyApplied<S>),
}

/// Brings the open composition into the mode the user switched to, as `Ctrl+Space` does it in Microsoft Bopomofo (docs/spec/windows-tip.md §3.14): the
/// composition stays, a window or a row closes, and to English an unfinished Zhuyin syllable is dropped. (`T_SET_ASCII` alone would make its keys
/// English letters, which is what a lone Shift does here.) Where the core has no English inside a composition (ETen, Hanyu Pinyin, omitted finals) the host
/// sends the composition and that ends it.
pub(crate) fn switch_comp_mode<S, P: PendingKeySessionPort<S>>(port: &mut P, ascii: bool) -> ModeSwitch<S> {
    if !port.has_comp() || port.comp_ascii() == ascii {
        return ModeSwitch::Same;
    }
    let meta = |vk: u32, t_start_us: u64| PendingKeyMeta { vk, mods: 0, composing_before: true, is_shift_space: false, t_start_us };
    let mut last = None;
    if ascii && port.ascii_on_cfg() {
        // Esc takes back just the syllable, but leaves a prediction row that was entered first.
        for _ in 0..3 {
            if port.unfinished_len() == 0 {
                break;
            }
            let t0 = port.now_us();
            let allow_learning = port.sample_allow_learning();
            match port.send_key(Key { kind: keys::KIND_ESC, ch: 0, modifiers: 0 }, true, allow_learning, Vec::new(), &meta(0x1B, t0)) {
                Reply::Out(out) => {
                    let t_out = port.now_us();
                    match apply_key_out_port(port, meta(0x1B, t0), &out, t_out, timing::doc_apply_site::SET_ASCII) {
                        Ok(a) => last = Some(a),
                        Err(_) => return ModeSwitch::Ended(nothing_shown(t_out)),
                    }
                }
                Reply::Pending => {
                    port.set_pending_ctx();
                    return ModeSwitch::Pending(last);
                }
                Reply::Pass => return end_unswitched(port),
            }
        }
        if let (false, Some(a)) = (port.has_comp(), last) {
            return ModeSwitch::Done(a);
        }
    }
    let reply = port.send_set_ascii(ascii);
    let t_out = port.now_us();
    match reply {
        Reply::Out(mut out) if !out.core_error => {
            // It answers no key, so nothing is left to the app.
            out.handled = true;
            match apply_key_out_port(port, meta(0, t_out), &out, t_out, timing::doc_apply_site::SET_ASCII) {
                Ok(a) => {
                    port.set_comp_ascii(ascii);
                    ModeSwitch::Done(a)
                }
                Err(_) => ModeSwitch::Ended(nothing_shown(t_out)),
            }
        }
        _ => end_unswitched(port),
    }
}

/// The host cannot be told of the switch. In the wrong mode the composition is of no use: what is typed next would come out as the other kind.
fn end_unswitched<S, P: PendingKeySessionPort<S>>(port: &mut P) -> ModeSwitch<S> {
    port.end_comp_without_unfinished();
    port.release_host();
    port.reset_last_char_kind();
    ModeSwitch::Ended(nothing_shown(port.now_us()))
}

enum Ahead<S> {
    /// All of them are typed, or given up. With the last answer applied.
    Typed(Option<KeyApplied<S>>),
    /// One of them went into flight: the rest waits on.
    Pending(Option<KeyApplied<S>>),
}

/// Types the keys typed ahead, with nothing in flight any more: each in the mode it was typed in, in order. `last`: the last answer applied.
fn type_ahead<S, P: PendingKeySessionPort<S>>(port: &mut P, mut last: Option<KeyApplied<S>>) -> Ahead<S> {
    if port.with_ahead(|q| q.is_empty()) {
        return Ahead::Typed(last);
    }
    if port.field_refuses_text() {
        void_inflight(port);
        return Ahead::Typed(Some(nothing_shown(port.now_us())));
    }
    // A key typed in Chinese starts a composition of its own where the one before it has ended, and connects again for that. Once one of them did not get
    // through, the rest is lost, as any key then is: each would wait for the host anew. English needs no host.
    let mut lost = false;
    while let Some(ascii) = port.with_ahead(|q| q.front_ascii()) {
        match switch_comp_mode(port, ascii) {
            ModeSwitch::Same => {}
            ModeSwitch::Done(a) | ModeSwitch::Ended(a) => last = Some(a),
            ModeSwitch::Pending(a) => return Ahead::Pending(a.or(last)),
        }
        // None when the app took the focus away while it was written to: everything was given up there and then.
        let Some(k) = port.with_ahead(TypedAhead::pop) else { break };
        if k.vk == 0 || (lost && !k.ascii) {
            continue;
        }
        let plain = k.ascii && !port.has_comp();
        match send_after_answers(port, k.vk, bits_to_mods(k.mods), k.ascii, k.t_start_us, last.take()) {
            NextKeyOutcome::Applied { applied, .. } => last = Some(applied),
            NextKeyOutcome::EnteredPendingWithUi(a) => return Ahead::Pending(Some(a)),
            NextKeyOutcome::EnteredPendingKeepUi => return Ahead::Pending(None),
            NextKeyOutcome::Aborted { .. } if !plain => {
                last = Some(nothing_shown(port.now_us()));
                lost |= !k.ascii;
            }
            NextKeyOutcome::Aborted { .. } | NextKeyOutcome::Passthrough | NextKeyOutcome::Pipelined(_) | NextKeyOutcome::KeepStillPending(_) => {}
        }
    }
    Ahead::Typed(last)
}

/// Keeps a key until the answers in front of it are in. `false`: it is none that can be typed later. Only what ends up as text is: an Enter or an arrow may
/// turn out to be the app's, and the app can only be given it now.
fn type_later<S, P: PendingKeySessionPort<S>>(port: &mut P, vk: u32, raw_mods: Mods, ascii_mode: bool, t0_us: u64) -> bool {
    if raw_mods.ctrl || raw_mods.alt || raw_mods.win {
        return false;
    }
    if vk == 0x08 {
        return !raw_mods.shift && port.with_ahead(TypedAhead::take_back_letter);
    }
    let text = if ascii_mode {
        // Shift+Space may switch the width.
        keys::passthrough_ascii(vk, raw_mods).is_some() && !(vk == 0x20 && raw_mods.shift)
    } else {
        // What Caps Lock or Shift+Space make of a key hangs on the answers.
        !raw_mods.caps && keys::map_key(vk, raw_mods, false).is_some_and(|k| k.kind == keys::KIND_CHAR || (k.kind == keys::KIND_SPACE && k.modifiers == 0))
    };
    text && port.with_ahead(|q| q.push(vk, raw_mods, ascii_mode, t0_us))
}

pub(crate) enum SettleFirst<S> {
    /// Nothing is composed any more: the app can have the key.
    Settled,
    /// The answers in front have not come: the key is not let go.
    StillPending(Option<KeyApplied<S>>),
}

/// Before the app gets `Ctrl+C`, `Ctrl+X` or `Ctrl+V` (docs/spec/windows-tip.md §3.8): what is in flight is waited for (`wait`: `REPLY_MS` at the most), what
/// was typed ahead is typed, and the composition ends with its text in place but for an unfinished syllable, as in Microsoft Bopomofo.
pub(crate) fn settle_before_app_key<S, P: PendingKeySessionPort<S>>(port: &mut P, wait: bool) -> SettleFirst<S> {
    if port.keys_in_flight() > 0 {
        let until_ms = wait.then(|| port.now_ms().saturating_add(client::REPLY_MS));
        let (state, last) = reap_inflight(port, until_ms);
        let last = match state {
            ReapState::StillPending => return SettleFirst::StillPending(last),
            ReapState::Voided => return SettleFirst::Settled,
            // The composition is gone, and with it a window that an earlier answer opened.
            ReapState::Failed | ReapState::ApplyFailed => Some(nothing_shown(port.now_us())),
            ReapState::Drained | ReapState::Released => last,
        };
        if let Ahead::Pending(a) = type_ahead(port, last) {
            return SettleFirst::StillPending(a);
        }
    }
    port.end_comp_without_unfinished();
    port.release_host();
    port.reset_last_char_kind();
    port.clear_pending_ctx();
    SettleFirst::Settled
}

pub(crate) fn process_pending_timer_reap<S, P: PendingKeySessionPort<S>>(port: &mut P) -> TimerReapOutcome<S> {
    let (state, last) = reap_inflight(port, None);
    finish_timer_reap(port, state, last)
}

/// What the end of a wait leaves to do outside a key: what was typed ahead is typed, and the composition gets into the mode of its document.
fn finish_timer_reap<S, P: PendingKeySessionPort<S>>(port: &mut P, state: ReapState, last: Option<KeyApplied<S>>) -> TimerReapOutcome<S> {
    let wanted = port.ascii_wanted();
    let waiting = !port.with_ahead(|q| q.is_empty()) || (port.has_comp() && port.comp_ascii() != wanted);
    if waiting && !matches!(state, ReapState::StillPending | ReapState::Voided) {
        let last = if matches!(state, ReapState::Failed | ReapState::ApplyFailed) { Some(nothing_shown(port.now_us())) } else { last };
        let (last, pending) = match type_ahead(port, last) {
            Ahead::Pending(a) => (a, true),
            // The mode may have been switched with no key typed since.
            Ahead::Typed(last) => match switch_comp_mode(port, wanted) {
                ModeSwitch::Same => (last, false),
                ModeSwitch::Done(a) | ModeSwitch::Ended(a) => (Some(a), false),
                ModeSwitch::Pending(a) => (a.or(last), true),
            },
        };
        return match last {
            Some(applied) => TimerReapOutcome::Applied(applied),
            None if pending => TimerReapOutcome::StillPending,
            None => TimerReapOutcome::NoPending,
        };
    }
    match (state, last) {
        (ReapState::Failed | ReapState::Voided, _) => TimerReapOutcome::Failed,
        (ReapState::ApplyFailed, _) => TimerReapOutcome::ApplyFailed,
        (_, Some(applied)) => TimerReapOutcome::Applied(applied),
        (ReapState::StillPending, None) => TimerReapOutcome::StillPending,
        (ReapState::Drained | ReapState::Released, None) => TimerReapOutcome::NoPending,
    }
}

pub(crate) fn process_pending_escape<S, P: PendingKeySessionPort<S>>(port: &mut P) -> bool {
    port.with_ahead(TypedAhead::clear);
    port.escape_pending_key();
    port.clear_pending_ctx();
    let ok = port.doc_apply_empty_escape();
    port.reset_last_char_kind();
    ok
}

pub(crate) enum NextKeyOutcome<S> {
    Applied { applied: KeyApplied<S>, emit_ev_key: bool },
    EnteredPendingWithUi(KeyApplied<S>),
    EnteredPendingKeepUi,
    /// K+1 was sent behind the keys in flight and eaten. With the last answer applied on the way, if any.
    Pipelined(Option<KeyApplied<S>>),
    /// K+1 cannot be sent before the answers in front of it are seen, and they did not come in time: it was eaten.
    KeepStillPending(Option<KeyApplied<S>>),
    Aborted { eaten: bool },
    Passthrough,
}

/// What `may_pipeline` calls a mapped key.
fn pipe_key(k: Key) -> PipeKey {
    match k.kind {
        keys::KIND_CHAR if char::from_u32(k.ch).is_some_and(|c| "asdfghjkl".contains(c)) => PipeKey::PickLetter,
        keys::KIND_CHAR if char::from_u32(k.ch).is_some_and(|c| c.is_ascii_lowercase()) => PipeKey::Letter,
        keys::KIND_CHAR => PipeKey::Symbol,
        keys::KIND_SPACE => PipeKey::Space,
        keys::KIND_BACKSPACE => PipeKey::Backspace,
        _ => PipeKey::Other,
    }
}

/// K+1 arrives while keys are in flight (docs/spec/windows-tip.md §5.4):
/// 1. what has arrived is taken and applied, without waiting;
/// 2. with nothing left in flight K+1 goes the ordinary way (`send_after_answers`);
/// 3. a key that may be sent unseen (`may_pipeline`) is sent behind the others and eaten, without waiting;
/// 4. any other waits for the answers in front of it, `REPLY_MS` for all of them together, and is eaten when they do not come.
///
/// In English mode, or once the mode was switched since the keys in flight were sent, 3 does not apply: what gives text is kept and typed after the
/// answers (`TypedAhead`), without waiting, and everything else waits as in 4.
pub(crate) fn process_next_key_during_pending<S, P: PendingKeySessionPort<S>>(
    port: &mut P,
    vk: u32,
    raw_mods: Mods,
    ascii_mode: bool,
    t0_us: u64,
) -> NextKeyOutcome<S> {
    let (mut state, mut last) = reap_inflight(port, None);
    if state == ReapState::StillPending && (ascii_mode || port.comp_ascii() || port.with_ahead(|q| !q.is_empty())) {
        if type_later(port, vk, raw_mods, ascii_mode, t0_us) {
            return NextKeyOutcome::Pipelined(last);
        }
        let until_ms = port.now_ms().saturating_add(client::REPLY_MS);
        let (waited_state, waited) = reap_inflight(port, Some(until_ms));
        state = waited_state;
        last = waited.or(last);
    } else if state == ReapState::StillPending {
        // The window on the screen, not one that a key in flight (Space, the backtick, Down) may have opened meanwhile: a digit behind such a key does what
        // it does when typed as fast without a pause, and on the Zhuyin layouts the digits are symbols and tones that must not be lost.
        // `asdfghjkl` are held the same way by a window that is picked from with letters.
        // In double and Hanyu Pinyin the first letter opens the window, and its answer may still be on the way: only letters go behind others there.
        let on_screen = last.as_ref().map_or_else(|| port.live_sel_open(), |a| a.sel_open);
        let window = port.window_while_composing() || on_screen;
        // Enter and Esc leave nothing composed, and then a Backspace right behind them is the app's: it has to see the answer to delete there.
        let app_backspace = vk == 0x08 && port.keys_in_flight() == 1 && matches!(port.front_key(), Some(0x0D | 0x1B));
        // Caps as it is held, not as it is routed: with Caps Lock on, what a key means may hang on the answers in front.
        let chord = raw_mods.ctrl || raw_mods.alt || raw_mods.win || raw_mods.caps;
        let letters_pick = on_screen && port.live_letters_pick();
        let marked = port.has_comp() && port.live_marked();
        let may = |k: Key, private: bool| may_pipeline(pipe_key(k), PipeState { chord, shift: raw_mods.shift, ascii_mode, window, letters_pick, marked, private });
        if let Some(k) = keys::map_key(vk, raw_mods, false).filter(|k| !app_backspace && may(*k, false)) {
            let (private, allow_learning) = port.sample_pipeline();
            if may(k, private) {
                // Eaten here, so its answer is applied as a claimed key's (Rule 21).
                let meta = PendingKeyMeta { vk, mods: mods_to_bits(raw_mods), composing_before: true, is_shift_space: false, t_start_us: t0_us };
                match port.pipeline_key(k, allow_learning, &meta) {
                    Pipelined::Queued => return NextKeyOutcome::Pipelined(last),
                    Pipelined::Failed => {
                        end_after_failure(port);
                        return NextKeyOutcome::Aborted { eaten: true };
                    }
                    Pipelined::Refused => {}
                }
            }
        }
        let until_ms = port.now_ms().saturating_add(client::REPLY_MS);
        let (waited_state, waited) = reap_inflight(port, Some(until_ms));
        state = waited_state;
        last = waited.or(last);
    }
    let typed_ahead = port.with_ahead(|q| !q.is_empty());
    if matches!(state, ReapState::Failed | ReapState::ApplyFailed) && (typed_ahead || (ascii_mode && keys::passthrough_ascii(vk, raw_mods).is_some() && !port.field_refuses_text())) {
        // The composition is gone, with its text in place. English goes on behind it.
        last = Some(nothing_shown(port.now_us()));
        state = ReapState::Drained;
    }
    if typed_ahead && matches!(state, ReapState::Drained | ReapState::Released) {
        match type_ahead(port, last) {
            Ahead::Typed(a) => (last, state) = (a, ReapState::Drained),
            Ahead::Pending(a) => return behind_typed_ahead(port, vk, raw_mods, ascii_mode, t0_us, a),
        }
    }
    if state == ReapState::Drained {
        match switch_comp_mode(port, ascii_mode) {
            ModeSwitch::Same => {}
            ModeSwitch::Done(a) | ModeSwitch::Ended(a) => last = Some(a),
            ModeSwitch::Pending(a) => return behind_typed_ahead(port, vk, raw_mods, ascii_mode, t0_us, a.or(last)),
        }
    }
    match state {
        ReapState::Drained => match last {
            // The Enter in front of it added a word and is still held down: this one must not send the text.
            Some(mut a) if port.eats_repeat(vk) => {
                a.eaten = true;
                NextKeyOutcome::Applied { applied: a, emit_ev_key: false }
            }
            last => send_after_answers(port, vk, raw_mods, ascii_mode, t0_us, last),
        },
        ReapState::StillPending => NextKeyOutcome::KeepStillPending(last),
        // K+1 is not sent: the host let go of this context while the user was typing at what is gone now.
        ReapState::Released => match last {
            Some(mut a) => {
                a.eaten = true;
                NextKeyOutcome::Applied { applied: a, emit_ev_key: false }
            }
            None => NextKeyOutcome::Aborted { eaten: true },
        },
        ReapState::Failed | ReapState::ApplyFailed | ReapState::Voided => NextKeyOutcome::Aborted { eaten: true },
    }
}

/// K+1 when one of the keys typed before it has just gone into flight.
fn behind_typed_ahead<S, P: PendingKeySessionPort<S>>(port: &mut P, vk: u32, raw_mods: Mods, ascii_mode: bool, t0_us: u64, last: Option<KeyApplied<S>>) -> NextKeyOutcome<S> {
    if type_later(port, vk, raw_mods, ascii_mode, t0_us) {
        NextKeyOutcome::Pipelined(last)
    } else {
        NextKeyOutcome::KeepStillPending(last)
    }
}

/// K+1 with nothing in flight any more: everything about it is worked out again from what the answers left. `outcome_n`: the last answer applied.
fn send_after_answers<S, P: PendingKeySessionPort<S>>(
    port: &mut P,
    vk: u32,
    raw_mods: Mods,
    ascii_mode: bool,
    t0_us: u64,
    outcome_n: Option<KeyApplied<S>>,
) -> NextKeyOutcome<S> {
    // WIN-CAPS-SHIFT-1 §2.2: route Caps after reaping so a `config_gen` refresh on `Out(N)` takes effect for K+1.
    let mods = keys::route_caps(vk, raw_mods, port.key_scheme(), ascii_mode, false);

    let composing_after = port.has_comp();
    let (page_keys_after, sel_after) = match &outcome_n {
        Some(a) => (a.page_keys_open, a.sel_open),
        None => (port.live_page_keys_open(), port.live_sel_open()),
    };
    let composing_or_sel_after = composing_after || sel_after;

    if ascii_mode && !composing_or_sel_after {
        let full_width = if port.full_width() { keys::idle_english_full_width_char(vk, raw_mods) } else { None };
        let eaten = if let Some((full, half)) = full_width {
            port.insert_idle_full_width(full, half)
        } else if let Some(ch) = keys::passthrough_ascii(vk, mods) {
            port.insert_passthrough_ascii(ch, vk, mods)
        } else {
            port.note_unhandled_passthrough(vk, mods);
            false
        };
        return match outcome_n {
            Some(mut a) => {
                a.eaten = eaten;
                NextKeyOutcome::Applied { applied: a, emit_ev_key: false }
            }
            None => NextKeyOutcome::Aborted { eaten },
        };
    }

    let Some(raw_k2) = keys::map_key(vk, mods, page_keys_after) else {
        return match outcome_n {
            Some(mut a) => {
                // A `Ctrl` chord that only waited for the answers (`Ctrl+F5`, `Ctrl+Insert`) is the app's now.
                a.eaten = !keys::waits_as_ctrl_chord(vk, raw_mods);
                NextKeyOutcome::Applied { applied: a, emit_ev_key: false }
            }
            None => NextKeyOutcome::Passthrough,
        };
    };

    let k2 = if ascii_mode && composing_or_sel_after && port.ascii_on_cfg() {
        keys::translate_ascii_composing(raw_k2)
    } else {
        raw_k2
    };
    let allow_learning = port.sample_allow_learning();
    let left_context = if !composing_after && !sel_after && port.allows_left_context_for(k2) {
        port.read_left_context()
    } else {
        Vec::new()
    };

    // OnTestKeyDown already claimed K+1 while the pre-Out(N) composition was open (`outcome_n.is_some()`),
    // so if Out(N) ended composition and K+1 is an S0-unhandled printable ASCII key, Rule 21 must insert it
    // instead of letting IMM32/CUAS swallow VK_PROCESSKEY.
    let k1_claimed_composing = composing_or_sel_after || outcome_n.is_some();

    // If the answer comes late, OnKeyDown has returned Ok(true) (pfEaten = TRUE): the deferred answer must treat the key as claimed
    // when checking Rule 21 printable-ASCII passthrough.
    let meta_late = PendingKeyMeta { vk, mods: mods_to_bits(raw_mods), composing_before: true, is_shift_space: false, t_start_us: t0_us };
    match port.send_key(k2, composing_or_sel_after, allow_learning, left_context, &meta_late) {
        Reply::Out(out_k1) => {
            let t_out_k1 = port.now_us();
            let meta_k1 = PendingKeyMeta {
                vk,
                mods: mods_to_bits(raw_mods),
                composing_before: k1_claimed_composing,
                is_shift_space: false,
                t_start_us: t0_us,
            };
            match apply_key_out_port(port, meta_k1, &out_k1, t_out_k1, timing::doc_apply_site::KEY_DOWN) {
                Ok(applied_k1) => NextKeyOutcome::Applied { applied: applied_k1, emit_ev_key: true },
                Err(e) => NextKeyOutcome::Aborted { eaten: e.eats_key(&out_k1) },
            }
        }
        Reply::Pending => {
            port.set_pending_ctx();
            match outcome_n {
                Some(a) => NextKeyOutcome::EnteredPendingWithUi(a),
                None => NextKeyOutcome::EnteredPendingKeepUi,
            }
        }
        Reply::Pass => {
            port.reset_last_char_kind();
            port.end_stale_comp();
            NextKeyOutcome::Aborted { eaten: composing_or_sel_after }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CandPendingAction {
    WaitingDiscard,
    NeedReapSession,
    Proceed,
}

pub(crate) fn classify_cand_action_pending(peek: PeekPending) -> CandPendingAction {
    match peek {
        PeekPending::None => CandPendingAction::Proceed,
        PeekPending::Waiting => CandPendingAction::WaitingDiscard,
        PeekPending::Ready | PeekPending::Expired | PeekPending::Broken => CandPendingAction::NeedReapSession,
    }
}

pub(crate) fn should_ignore_langbar_ascii_toggle(active: bool, blocked: bool, has_pending_key: bool) -> bool {
    !active || blocked || has_pending_key
}

/// Grace window (ms) for deferring composition teardown on `OnSetFocus(NULL)` so Excel's
/// 0.67–1.25 ms Ready->Edit focus bounce (`OnSetFocus(NULL) -> OnSetFocus(same_dim)`) keeps
/// the first keystroke's composition alive instead of dropping it.
pub(crate) const NULL_FOCUS_GRACE_MS: u32 = 35;

/// Process-wide latch set immediately before any `thread_local!` timer static in this module
/// (`POLLING`, `PRESENT_TIMER`, `INERTIA_TIMER`, `LAYOUT_UNADVISE_TIMER`, `NULL_FOCUS_TIMER`)
/// is accessed via `try_with`, preventing `DllCanUnloadNow` from unloading `shanjie_tip.dll`
/// while a thread-local destructor is registered.
static TIMER_TLS_TOUCHED: AtomicBool = AtomicBool::new(false);

pub(crate) fn attempted() -> bool {
    TIMER_TLS_TOUCHED.load(Ordering::Acquire)
}

#[inline]
fn mark_timer_tls_touched() {
    TIMER_TLS_TOUCHED.store(true, Ordering::Release);
}

/// Returns `true` iff `OnSetFocus(NULL)` should defer composition teardown behind `NULL_FOCUS_TIMER`.
pub(crate) fn should_defer_null_focus(has_comp: bool, has_pending_ctx: bool) -> bool {
    has_comp || has_pending_ctx
}

/// Returns `true` iff an arriving `OnSetFocus(Some(d))` is still within the deferred `OnSetFocus(NULL)`
/// grace window (`NULL_FOCUS_GRACE_MS`). Always checks `since_ms` against `now_ms` rather than trusting
/// whether `NULL_FOCUS_TIMER` is still armed, because low-priority `WM_TIMER` delivery may lag past the deadline.
pub(crate) fn was_null_focus_deferred(since_ms: Option<u64>, now_ms: u64) -> bool {
    since_ms.is_some_and(|t| now_ms.saturating_sub(t) <= u64::from(NULL_FOCUS_GRACE_MS))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NullFocusReturnAction {
    PreserveComp,
    EndComp,
}

/// Pure decision on `OnSetFocus(Some(d))`: preserves the live composition ONLY when returning from
/// a deferred `OnSetFocus(NULL)` within the grace window to the exact same document and top context.
pub(crate) fn decide_null_focus_return(
    was_deferred_null: bool,
    switched_doc: bool,
    same_top_ctx: bool,
) -> NullFocusReturnAction {
    if was_deferred_null && !switched_doc && same_top_ctx {
        NullFocusReturnAction::PreserveComp
    } else {
        NullFocusReturnAction::EndComp
    }
}

/// Pure guard for recording an external `OPENCLOSE = 0` transition into `ascii_dims`:
/// ignores unseen documents (pre-focus window construction) and unfocused threads. `dim_seen` is asked about the
/// document that holds the TSF focus at that moment: with none focused there is no document to take the transition.
pub(crate) fn should_record_external_english(dim_seen: bool, thread_unfocused: bool) -> bool {
    dim_seen && !thread_unfocused
}

/// Pure decision for whether the keyboard is known to be on another thread. `receiver_thread` owns the window that gets
/// the keys of the foreground queue (its focus window, else its active window); `None` (nothing to read) is not a proof.
pub(crate) fn keyboard_is_elsewhere(receiver_thread: Option<u32>, this_thread: u32) -> bool {
    receiver_thread.is_some_and(|t| t != this_thread)
}

/// Pure decision for whether `OnSetFocus(Some(d))` must restore `d`'s saved `ascii_dims` state
/// into `OPENCLOSE` instead of reading a potentially stale external `OPENCLOSE`: on a document switch, on the return
/// after `OnKillThreadFocus`, and while `OPENCLOSE` holds a close that no document took (`unattributed_close`).
pub(crate) fn should_restore_doc_openclose(switched_doc: bool, returning_from_thread_loss: bool, unattributed_close: bool) -> bool {
    switched_doc || returning_from_thread_loss || unattributed_close
}

/// Pure decision on a key arriving (`on_key_focus_reconcile`): a key proves this thread has the keyboard, and it can be
/// here before `OnSetThreadFocus` or `OnSetFocus`. The document's saved mode goes back into `OPENCLOSE` when the thread
/// was marked unfocused or a close is unattributed, but never under a live composition or an in-flight `PendingKey`.
pub(crate) fn key_restores_doc_openclose(returning_from_thread_loss: bool, unattributed_close: bool, composing: bool, has_pending_key: bool) -> bool {
    (returning_from_thread_loss || unattributed_close) && !composing && !has_pending_key
}

/// Pure decision for whether `OPENCLOSE` holds an open that this text service has not taken in yet: it reads open while
/// `last_openclose` (the last value seen by `OnChange`, by a read-back or in a write of our own) is still closed.
pub(crate) fn open_awaits_read_back(open: bool, last_openclose: bool) -> bool {
    open && !last_openclose
}

/// Pure decision for `ITfCompartmentEventSink::OnChange(GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)` (WIN-SHIFT-TOGGLE §2.1).
/// Never calls `ITfCompartment::SetValue` re-entrantly inside `OnChange`; S0 idle English mode keeps
/// `OPENCLOSE = 0` in lockstep with `ascii_dims`, so `Ctrl+Space` flips `0 <-> 1` natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenCloseAction {
    /// `0 -> 1` while idle (no active composition / pending key, thread focused): clear `ascii_dims` on `focused_dim()`,
    /// show `「中」` hint, and sync taskbar icon to Chinese.
    SyncChineseIdle,
    /// `1 -> 0` while idle (no active composition / pending key, thread focused): add `focused_dim()` to `ascii_dims`
    /// if already seen, show `「英」` hint, and sync taskbar icon to English.
    SyncEnglishIdle,
    /// While composing or with a `PendingKey` in flight (thread focused): the composition stays and goes on in the other mode, as in Microsoft Bopomofo and
    /// as a lone Shift does it. `ascii`: the mode from now on. The host is told at once, or after the answers in flight (`switch_comp_mode`).
    SwitchComposing { ascii: bool },
    /// This thread is unfocused, or nothing changed: only sync the taskbar icon.
    SyncIconOnly,
}

/// What the document was in before the change, for `decide_openclose_change`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OpenCloseBefore {
    /// `OPENCLOSE` had the same value.
    pub same: bool,
    /// The document is in `ascii_dims`. With the keyboard open that is a lone Shift inside a composition, which leaves `OPENCLOSE` as it is.
    pub doc_ascii: bool,
    /// The document is in Chinese although `OPENCLOSE` reads closed (`TextService::reopen_due`).
    pub reopen_due: bool,
}

pub(crate) fn decide_openclose_change(
    open: bool,
    composing: bool,
    has_pending_key: bool,
    thread_unfocused: bool,
    before: OpenCloseBefore,
) -> OpenCloseAction {
    if thread_unfocused {
        OpenCloseAction::SyncIconOnly
    } else if composing || has_pending_key {
        if before.same {
            return OpenCloseAction::SyncIconOnly;
        }
        // One press switches, also where `OPENCLOSE` did not say what mode the document was in.
        OpenCloseAction::SwitchComposing { ascii: if open { before.reopen_due } else { !before.doc_ascii } }
    } else if open {
        OpenCloseAction::SyncChineseIdle
    } else {
        OpenCloseAction::SyncEnglishIdle
    }
}

/// Portable abstraction of `toggle_doc_english_mode` so `REOPEN` composing (`T_SET_ASCII(false)`) and
/// `SYNC_WRITE` refusal rollback (`OPENCLOSE = 0`, restore `had_ad`) run identically in tests on macOS and Windows.
pub(crate) trait ToggleDocModePort {
    fn keyboard_open(&self) -> bool;
    fn set_keyboard_open(&mut self, open: bool);
    fn remove_ascii_dim(&mut self) -> bool;
    fn add_ascii_dim(&mut self);
    fn toggle_ascii_dim(&mut self) -> bool;
    fn has_comp(&self) -> bool;
    /// Zero-`SYNC_WRITE` teardown of an S0 symbol menu (`comp.is_none()`) before updating `OPENCLOSE` / showing mode hint (SEC-SM-03).
    fn release_s0_sel_if_open(&mut self) {}
    fn sync_read_show_hint(&mut self, ascii: bool);
    fn sync_write_set_ascii(&mut self, new_on: bool) -> std::result::Result<(), ()>;
    fn on_toggle_shown(&mut self);
    fn sync_langbar_icon(&mut self);
}

pub(crate) fn run_toggle_doc_english_mode<P: ToggleDocModePort>(port: &mut P) {
    if !port.keyboard_open() {
        let had_ad = port.remove_ascii_dim();
        port.set_keyboard_open(true);
        if port.has_comp() {
            if port.sync_write_set_ascii(false).is_err() {
                port.set_keyboard_open(false);
                if had_ad {
                    port.add_ascii_dim();
                }
                return;
            }
        } else {
            port.release_s0_sel_if_open();
            port.sync_read_show_hint(false);
        }
        port.on_toggle_shown();
        port.sync_langbar_icon();
        return;
    }
    let new_on = port.toggle_ascii_dim();
    if port.has_comp() {
        if port.sync_write_set_ascii(new_on).is_err() {
            let _ = port.toggle_ascii_dim();
            return;
        }
        // If SYNC_WRITE ended composition (e.g. Eten/abbreviation committed before entering English),
        // close OPENCLOSE now so Ctrl+Space sees OC=0 and returns to Chinese in a single press.
        if new_on && !port.has_comp() {
            port.set_keyboard_open(false);
        }
    } else {
        // S0 idle: release any open S0 symbol menu with zero SYNC_WRITE, then keep OPENCLOSE in lockstep with ascii_dims.
        port.release_s0_sel_if_open();
        if new_on {
            port.set_keyboard_open(false);
        }
        port.sync_read_show_hint(new_on);
    }
    port.on_toggle_shown();
    port.sync_langbar_icon();
}

pub(crate) fn should_show_post_key_idle_hint(idle_due: bool, post_key_cfg: Option<ClientConfig>, blocks_hint: bool) -> bool {
    idle_due && post_key_cfg.is_some_and(|c| c.shift_toggle) && !blocks_hint
}

/// Pure gate for the inline English break hint ("空白：英文斷開"): suppressed in ASCII mode (`set_ascii(1)` / `OPENCLOSE == 0`).
pub(crate) fn should_show_break_hint(out: &Out, ascii_mode: bool) -> bool {
    !ascii_mode && out.candidates.is_empty() && out.english_run_utf16_len > 0
}

/// The hint bar for an answer. The mark and what became of it come before a prediction row that is only shown: nothing else says what Enter does.
pub(crate) fn hint_for(out: &Out, ascii_mode: bool) -> Option<Hint> {
    if out.user_word_marking {
        Some(Hint::Marking)
    } else if out.user_word_result != 0 {
        Some(Hint::WordResult(out.user_word_result))
    } else {
        should_show_break_hint(out, ascii_mode).then_some(Hint::EnglishBreak)
    }
}

#[cfg(windows)]
/// `key_scheme` of the live or last-seen config; `None` before any `Welcome` (treated as not scheme 1).
fn last_key_scheme() -> Option<u8> {
    client::last_config().map(|c| c.key_scheme)
}

#[cfg(windows)]
fn ascii_on_last_config() -> bool {
    client::last_config().is_none_or(|c| c.ascii_on())
}

/// Pure gate for `CjkSpacing` while `OPENCLOSE == 0`: only idle state (no active composition,
/// no open candidate/prediction selection, no in-flight `PendingKey`) may eat a strict ASCII
/// alnum after Han; while composing or pending the keys go the way of composed ones (`closed_keyboard_is_idle`).
pub(crate) fn closed_openclose_allows_cjk_spacing(
    has_comp: bool,
    sel_open: bool,
    has_pending_key: bool,
    cjk_spacing_active: bool,
    last_is_han: bool,
    strict_alnum: bool,
) -> bool {
    !has_comp && !sel_open && !has_pending_key && cjk_spacing_active && last_is_han && strict_alnum
}

/// Pure decision for whether focus landed on a different document (or after `OnUninitDocumentMgr`
/// cleared `last_focus_dim`), requiring `open_if_new` to restore the incoming document's `OPENCLOSE`.
pub(crate) fn focus_doc_switched(tracked_same_as_incoming: Option<bool>, prev_arg_differs: bool) -> bool {
    !tracked_same_as_incoming.unwrap_or(false) || prev_arg_differs
}

/// Maximum per-context full-width entries tracked on one UI thread (`WIN-S1-FW-CAPSHIFT-1`, `SEC-02`).
pub(crate) const FULL_WIDTH_CTXS_MAX: usize = 256;

/// Pure connection/config-generation-synchronized per-context full-width tracker (`SEC-02`, `SEC-05`).
/// On Windows `T` holds `(ITfContext, Option<ITfDocumentMgr>, u64)` matched via `same_com_identity` so
/// heap addresses can never ABA-collide while tracked; removed entries are returned so callers drop
/// COM references strictly outside any `RefCell` borrow.
pub(crate) struct FullWidthTracker<T> {
    entries: Vec<T>,
    conn_gen: u64,
    config_gen: u64,
}

impl<T> FullWidthTracker<T> {
    pub(crate) const fn new() -> Self {
        Self { entries: Vec::new(), conn_gen: 0, config_gen: 0 }
    }

    /// Synchronizes against `(conn_gen, live_cfg)`. Clears all entries if `conn_gen` advanced
    /// (connect OR `Link::drop` / 60 s idle close), if `live_cfg` is `None`, if `config_gen` changed,
    /// or if `key_scheme != 1 || layout > 1`. Returns cleared entries so COM refs drop outside borrow.
    pub(crate) fn sync_generations(&mut self, conn_gen: u64, live_cfg: Option<ClientConfig>) -> Vec<T> {
        let allowed = live_cfg.is_some_and(|c| c.key_scheme == 1 && c.layout <= 1);
        let cfg_gen = live_cfg.map_or(0, |c| c.config_gen);
        let invalidated = conn_gen != self.conn_gen || !allowed || cfg_gen != self.config_gen;
        self.conn_gen = conn_gen;
        self.config_gen = cfg_gen;
        if invalidated && !self.entries.is_empty() {
            std::mem::take(&mut self.entries)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn contains(&self, same: impl Fn(&T) -> bool) -> bool {
        self.entries.iter().any(same)
    }

    /// Sets `on` for the context matching `same`, enforcing `FULL_WIDTH_CTXS_MAX` via FIFO-1 eviction
    /// so at most one oldest entry is evicted at a time and can be cleared on the host in lockstep.
    /// Returns `(membership_changed, removed_entries_to_drop_outside_borrow)`.
    pub(crate) fn set(&mut self, on: bool, same: impl Fn(&T) -> bool, make: impl FnOnce() -> T) -> (bool, Vec<T>) {
        if on {
            if self.entries.iter().any(&same) {
                return (false, Vec::new());
            }
            let evicted = if self.entries.len() >= FULL_WIDTH_CTXS_MAX {
                vec![self.entries.remove(0)]
            } else {
                Vec::new()
            };
            self.entries.push(make());
            (true, evicted)
        } else if let Some(pos) = self.entries.iter().position(same) {
            (true, vec![self.entries.remove(pos)])
        } else {
            (false, Vec::new())
        }
    }

    /// Removes and returns all entries matching `pred` (for `OnUninitDocumentMgr` / `OnPopContext` / `deactivate`).
    pub(crate) fn drain_matching(&mut self, mut pred: impl FnMut(&T) -> bool) -> Vec<T> {
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if pred(&self.entries[i]) {
                removed.push(self.entries.remove(i));
            } else {
                i += 1;
            }
        }
        removed
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// True iff `(vk, raw_mods)` is `Shift+Space` (without Ctrl, Alt, Win).
pub(crate) const fn is_shift_space(vk: u32, raw_mods: Mods) -> bool {
    vk == 0x20 && raw_mods.shift && !raw_mods.ctrl && !raw_mods.alt && !raw_mods.win
}

/// Zero-IPC pre-gate for idle English full-width (`!open` or `ascii_mode && !composing`) and taskbar
/// `toggle_full_width_from_langbar` (`SEC-01`): blocks password managers and Win32 `ES_PASSWORD`.
pub(crate) fn idle_english_fw_pre_gate_ok(
    process_allowed: bool,
    edit_kind: crate::privacy_gate::HwndEditKind,
) -> bool {
    process_allowed && edit_kind != crate::privacy_gate::HwndEditKind::Password
}

/// Fail-closed `SYNC_READ` privacy gate for idle English `Shift+Space` and taskbar full-width toggle (`SEC-01`).
pub(crate) fn idle_english_shift_space_privacy_ok(
    granted_ok: bool,
    verdict: Option<crate::privacy_gate::ScopeVerdict>,
) -> bool {
    granted_ok && verdict.is_some_and(|v| !v.blocks_hint())
}

/// Pure `OnTestKeyDown` decision after context/keyboard-open gates. `NeedReadyCheck`: connect, then decide again with
/// `eat_after_ready` under the live `ClientConfig` (R2: still no `Debug`, kept from when the variant carried a `Key`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestKeyDecision {
    Eat,
    /// Active composition / pending key with no candidate window on `Ctrl+A`: settle composition
    /// synchronously in `OnTestKeyDown` and return `pfEaten = FALSE` so native TSF hosts (Win11
    /// Notepad, Edge, Chrome, VS Code / Electron) receive the untouched `Ctrl+A` and select all.
    /// Falls back to `Eat` -> `OnKeyDown` if `SYNC_WRITE` is refused. Known limitation: IMM32/CUAS
    /// hosts (`Win+R` `Edit`, `Notepad++` `Scintilla`) commit the composition cleanly but still
    /// absorb that `Ctrl+A` via `VK_PROCESSKEY` when CUAS ends composition during key processing.
    SettleCtrlAPass,
    /// `Ctrl+C`, `Ctrl+X` or `Ctrl+V` with something composed or in flight, a window open or not: settle the composition in `OnTestKeyDown` and return
    /// `pfEaten = FALSE`, so that the app acts on a document where nothing is composed any more.
    SettleClipboardPass,
    NeedReadyCheck,
    PassKeepKind,
    PassUpdateKind,
}

/// Pure gate for the passthrough rules of a closed keyboard (`OPENCLOSE == 0`) in both `OnTestKeyDown` and `OnKeyDown`: only with nothing composed, no
/// window open and nothing in flight. Otherwise a key that went to the app would be typed in front of the text that is still composed (issue #693), so it
/// takes the ordinary way in English mode: into the composition, or behind the answers that are still to come.
pub(crate) fn closed_keyboard_is_idle(has_comp: bool, sel_open: bool, has_pending_key: bool) -> bool {
    !has_comp && !sel_open && !has_pending_key
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_test_key_down(
    vk: u32,
    mods: Mods,
    has_comp: bool,
    window: bool,
    page_keys_open: bool,
    has_pending_key: bool,
    ascii_mode: bool,
    cjk_spacing_han: bool,
    full_width: bool,
    live_cfg: Option<ClientConfig>,
    scheme: Option<u8>,
    window_scheme: Option<keys::WindowScheme>,
) -> TestKeyDecision {
    if has_pending_key && vk == 0x1B && !mods.alt && !mods.win && !mods.ctrl {
        return TestKeyDecision::Eat;
    }
    if has_comp || window || has_pending_key {
        match keys::edit_chord(vk, mods) {
            Some(EditChord::SelectAll) if !window => return TestKeyDecision::SettleCtrlAPass,
            Some(EditChord::SelectAll | EditChord::Undo) => return TestKeyDecision::Eat,
            Some(EditChord::Clipboard) => return TestKeyDecision::SettleClipboardPass,
            None => {}
        }
    }
    if preserves_last_char_kind(vk, mods) {
        return TestKeyDecision::PassKeepKind;
    }
    // A `Ctrl` chord that the core lets go waits behind the keys in flight all the same, Caps Lock or not: `OnKeyDown` passes it on after them.
    if has_pending_key && keys::waits_as_ctrl_chord(vk, mods) {
        return TestKeyDecision::Eat;
    }
    // WIN-CAPS-SHIFT-1 §2.2 & issue #677: Caps Lock on in scheme 1 Chinese mode clears `caps` for
    // non-Ctrl keys (except `Caps+Shift+letter`, which preserves `caps` for `may_eat`/core routing)
    // and for the 11 MS Ctrl/Ctrl+Shift punctuation VKs (without Alt/Win).
    // Caps on with no live connection, or a cached connection that may be stale (`key_scheme == 0` when the host restarted as 1):
    // decide as scheme 1 while idle and connect first; `eat_after_ready` then settles the key under the live scheme,
    // so neither a cold thread nor a stale scheme-0 slot passes Caps keys through when the live host is scheme 1.
    let idle = !has_comp && !window && !has_pending_key;
    let route_as_s1 = mods.caps && idle && live_cfg.is_none_or(|cfg| cfg.key_scheme != 1);
    let route_scheme = if route_as_s1 { Some(1) } else { scheme };
    let mods = keys::route_caps(vk, mods, route_scheme, ascii_mode, idle);
    let composing = has_comp || window || has_pending_key;
    if ascii_mode && !composing {
        if cjk_spacing_han && cjk_spacing::strict_ascii_alnum(vk, mods).is_some() {
            return TestKeyDecision::Eat;
        }
        return TestKeyDecision::PassUpdateKind;
    }
    let Some(k) = map_key(vk, mods, page_keys_open || has_pending_key) else {
        return if composing { TestKeyDecision::PassKeepKind } else { TestKeyDecision::PassUpdateKind };
    };
    let eat = if composing {
        let comp_cfg = live_cfg.unwrap_or_else(|| ClientConfig {
            key_scheme: scheme.unwrap_or(1),
            ..ClientConfig::default()
        });
        // Caps Lock went by the scheme of now (`route_caps`); what the core takes with a window open goes by the window's.
        keys::may_eat_under_window(&comp_cfg, window_scheme, page_keys_open, has_comp || has_pending_key, window, full_width, ascii_mode, k)
    } else {
        match live_cfg {
            Some(cfg) if route_as_s1 => may_eat(&ClientConfig { key_scheme: 1, ..cfg }, false, false, full_width, k),
            Some(cfg) => may_eat(&cfg, false, false, full_width, k),
            None => may_eat_either(k),
        }
    };
    if eat && !composing {
        TestKeyDecision::NeedReadyCheck
    } else if eat {
        TestKeyDecision::Eat
    } else if composing {
        TestKeyDecision::PassKeepKind
    } else {
        TestKeyDecision::PassUpdateKind
    }
}

/// `OnTestKeyDown`'s answer once `client::ready()` connected (empty composition, no window, no pending key): the key is routed
/// again from its raw `Mods` under the live `cfg.key_scheme` (WIN-CAPS-SHIFT-1 §2.2), so a scheme changed while the pipe was idle
/// cannot leave Caps cleared for a key `OnKeyDown` then routes with Caps kept (an IMM32 host would lose it).
pub(crate) fn eat_after_ready(vk: u32, raw_mods: Mods, cfg: &ClientConfig, ascii_mode: bool, page_keys_open: bool, full_width: bool) -> bool {
    let mods = keys::route_caps(vk, raw_mods, Some(cfg.key_scheme), ascii_mode, true);
    map_key(vk, mods, page_keys_open).is_some_and(|k| may_eat(cfg, false, false, full_width, k))
}

/// `OnKeyDown` without an `OnTestKeyDown` before it (Win11 Notepad, the first key of a new process): connect first when the
/// key's Caps routing depends on a scheme not confirmed by a live connection (none, or the live one is not scheme 1), the same
/// condition `decide_test_key_down` connects on, and only for a key scheme 1 Chinese mode would hand to the core, so Caps+F1 or
/// an English-mode key never wakes the host.
pub(crate) fn key_down_needs_ready(
    vk: u32,
    raw_mods: Mods,
    idle: bool,
    ascii_mode: bool,
    live_cfg: Option<ClientConfig>,
    page_keys_open: bool,
) -> bool {
    if !raw_mods.caps || !idle || ascii_mode || live_cfg.is_some_and(|c| c.key_scheme == 1) {
        return false;
    }
    let mods = keys::route_caps(vk, raw_mods, Some(1), false, true);
    map_key(vk, mods, page_keys_open).is_some_and(|k| match live_cfg {
        Some(cfg) => may_eat(&ClientConfig { key_scheme: 1, ..cfg }, false, false, false, k),
        None => may_eat_either(k),
    })
}

/// True for bare `Ctrl` / `Alt` modifier key-downs (`!mods.win && !mods.shift`) that must preserve
/// `CjkSpacing`'s `last_char_kind` across `Ctrl+Alt+G` sequences instead of resetting `Han` to `Unknown`.
pub(crate) const fn preserves_last_char_kind(vk: u32, mods: Mods) -> bool {
    keys::is_ctrl_or_alt_vk(vk) && !mods.win && !mods.shift
}

/// Maximum gap (ms) between consecutive `Ctrl+Alt+G` key-downs while held down before the latch self-heals.
/// Exceeds the slowest Windows `SPI_GETKEYBOARDDELAY` (~1000 ms) while still self-healing if a host skips
/// `OnKeyUp` / `TF_MOD_ON_KEYUP` on an exotic modifier release order.
pub(crate) const SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS: u64 = 1200;

/// True iff `advise()` may register `ITfKeystrokeMgr::PreserveKey` for `Ctrl+Alt+,` in this process
/// (`WIN-PUNCT-KEYPAD-1` §2.2, `[F3]`): intentionally does NOT call `may_menu_action()` so AppContainer
/// processes (Win11 MSIX Notepad, Edge) register `Ctrl+Alt+,`, while Service/SYSTEM (`may_connect == false`)
/// do not. `advise()` already excludes `TF_TMAE_SECUREMODE`, and per-field password/privacy gates run on every press.
pub(crate) const fn should_preserve_keypad_hotkey(may_connect: bool) -> bool {
    may_connect
}

/// True iff an earlier `Ctrl+Alt+,` press is still latched within `SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS`.
pub(crate) const fn is_keypad_hotkey_held(held_since_ms: Option<u64>, now_ms: u64) -> bool {
    match held_since_ms {
        Some(last_ms) => now_ms.saturating_sub(last_ms) <= SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS,
        None => false,
    }
}

/// True iff a key-down `(vk, mods, is_repeat)` proves `Ctrl+Alt+,` is no longer held.
pub(crate) const fn clears_keypad_hotkey_held_on_down(vk: u32, mods: Mods, is_repeat: bool) -> bool {
    if keys::is_keypad_hotkey(vk, mods) {
        false
    } else if keys::is_ctrl_or_alt_vk(vk) {
        !is_repeat
    } else {
        true
    }
}

/// What a key-down means for the key whose auto-repeat is eaten (`TextService::eat_repeats_of`): whether to eat it (its auto-repeat), and
/// the key to go on watching. `test`: from `OnTestKeyDown`, which Windows 11 Notepad also calls out of order and without the repeat
/// flag for one press (see `shift_tap.rs`), so there the same key without the flag is not taken for a new press.
pub(crate) fn eat_repeat(down: Option<u32>, vk: u32, is_repeat: bool, test: bool) -> (bool, Option<u32>) {
    let same = down == Some(vk);
    (same && is_repeat, down.filter(|_| same && (is_repeat || test)))
}

/// True iff a key-up `vk` releases part of the `Ctrl+Alt+,` chord.
pub(crate) const fn clears_keypad_hotkey_held_on_up(vk: u32) -> bool {
    vk == keys::VK_OEM_COMMA || keys::is_ctrl_or_alt_vk(vk)
}

/// IMM32 / `OnTestKeyDown` eligibility gate for opening the floating punctuation keypad (`WIN-PUNCT-KEYPAD-1` §2.4).
#[allow(clippy::too_many_arguments)]
pub(crate) const fn keypad_hotkey_eligible(
    open: bool,
    has_pending: bool,
    ascii_mode: bool,
    may_connect: bool,
    blocked: bool,
    version_mismatch: bool,
    symbols_loaded: bool,
    edit_kind: crate::privacy_gate::HwndEditKind,
) -> bool {
    open && !has_pending
        && !ascii_mode
        && may_connect
        && !blocked
        && !version_mismatch
        && symbols_loaded
        && !matches!(edit_kind, crate::privacy_gate::HwndEditKind::Password)
}

/// Fail-closed evaluation of `Ctrl+Alt+,`'s `SYNC_READ` privacy sampling (`[F1]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeypadPrivacyOutcome {
    pub allow_open: bool,
    pub field_sensitive: Option<bool>,
    pub field_blocks_cand: bool,
    pub reset_last_char_kind: bool,
}

pub(crate) fn eval_keypad_open_privacy(
    granted_ok: bool,
    verdict: Option<crate::privacy_gate::ScopeVerdict>,
) -> KeypadPrivacyOutcome {
    let field_sensitive = if granted_ok { verdict.map(|v| !v.allow_learning) } else { None };
    let field_blocks_cand = !granted_ok || verdict.is_none_or(|v| v.blocks_hint());
    let allow_open = !field_blocks_cand;
    let reset_last_char_kind = !granted_ok || verdict.is_none_or(|v| v.blocks_cjk_spacing());
    KeypadPrivacyOutcome {
        allow_open,
        field_sensitive,
        field_blocks_cand,
        reset_last_char_kind,
    }
}

/// Computes `LastCharKind` after an S0 direct symbol insertion (`[F1]`):
/// `Other` in normal fields, `Unknown` whenever `verdict.blocks_cjk_spacing()` (`PRIVATE_ONLY`, etc.).
pub(crate) fn s0_keypad_insert_next_kind(verdict: crate::privacy_gate::ScopeVerdict) -> LastCharKind {
    if verdict.blocks_cjk_spacing() {
        LastCharKind::Unknown
    } else {
        LastCharKind::Other
    }
}

/// PR #531 deferred cross-context `pending_ctx` identity guard executed in `key_down` before `process_next_key_during_pending`.
pub(crate) trait PendingCtxGuardPort {
    fn has_pending_key(&self) -> bool;
    /// `None` if `pending_ctx` is empty; `Some(true)` if identical COM identity; `Some(false)` if mismatched.
    fn pending_ctx_matches_current(&self) -> Option<bool>;
    fn escape_pending_key(&mut self);
    fn clear_pending_ctx(&mut self);
    fn end_own_composition(&mut self);
    fn sync_openclose_if_idle_ascii(&mut self);
}

/// If `pending_ctx` holds a context not matching the arriving `&ctx`, aborts the stale pending key
/// and ends the old composition cleanly before continuing on `&ctx`. Returns `true` iff aborted.
pub(crate) fn guard_mismatched_pending_ctx(port: &mut impl PendingCtxGuardPort) -> bool {
    if port.has_pending_key() && port.pending_ctx_matches_current() == Some(false) {
        port.escape_pending_key();
        port.clear_pending_ctx();
        port.end_own_composition();
        port.sync_openclose_if_idle_ascii();
        true
    } else {
        false
    }
}

/// Single-owner state machine managing Flypy/Pinyin candidate snapshots across keypad open/close
/// (`WIN-PUNCT-KEYPAD-1` §2.2; zero `Debug`, zero plaintext clone).
pub(crate) enum CandSuspendState<S> {
    None,
    Active(S),
    Suspended(S),
}

impl<S> Default for CandSuspendState<S> {
    fn default() -> Self {
        Self::None
    }
}

impl<S> CandSuspendState<S> {
    pub(crate) const fn is_suspended(&self) -> bool {
        matches!(self, Self::Suspended(_))
    }

    pub(crate) fn take_suspended(&mut self) -> Option<S> {
        if matches!(self, Self::Suspended(_)) {
            match std::mem::replace(self, Self::None) {
                Self::Suspended(s) => Some(s),
                _ => None,
            }
        } else {
            None
        }
    }

    pub(crate) fn take_active(&mut self) -> Option<S> {
        if matches!(self, Self::Active(_)) {
            match std::mem::replace(self, Self::None) {
                Self::Active(s) => Some(s),
                _ => None,
            }
        } else {
            None
        }
    }
}

/// Single choke point port enforcing Invariant 3 (`WIN-PUNCT-KEYPAD-1` §2.2):
/// never leaves `comp.is_some() && sel_open` with a hidden suspended candidate window.
pub(crate) trait CloseKeypadPort<S> {
    fn hide_keypad(&mut self);
    fn take_suspended(&mut self) -> Option<S>;
    fn drop_show(&mut self, show: S);
    fn can_resume_cand(&self, allow_resume: bool) -> bool;
    /// Returns `(visible, needs_retry, retained)`.
    fn present_cand_retained(&mut self, show: S) -> (bool, bool, Option<S>);
    fn store_resumed_cand(&mut self, needs_retry: bool, retained: Option<S>);
    fn has_comp_and_sel_open(&self) -> bool;
    fn end_own_composition(&mut self);
}

/// Single choke point `close_keypad_and_maybe_resume_cand` (`WIN-PUNCT-KEYPAD-1` §2.2).
/// Returns `true` iff a suspended candidate snapshot was successfully resumed (visible or armed for retry).
pub(crate) fn run_close_keypad_and_maybe_resume_cand<S>(
    port: &mut impl CloseKeypadPort<S>,
    allow_resume: bool,
) -> bool {
    port.hide_keypad();
    let Some(show) = port.take_suspended() else {
        return false;
    };
    let mut resumed = false;
    if port.can_resume_cand(allow_resume) {
        let (visible, needs_retry, retained) = port.present_cand_retained(show);
        if visible || needs_retry {
            port.store_resumed_cand(needs_retry, retained);
            resumed = true;
        } else if let Some(s) = retained {
            port.drop_show(s);
        }
    } else {
        port.drop_show(show);
    }
    if !resumed && port.has_comp_and_sel_open() {
        port.end_own_composition();
    }
    resumed
}

/// Priority 0/1/2/3 decision in `test_key_down` when keypad may be open or hotkey pressed (`WIN-PUNCT-KEYPAD-1` §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeypadTestKeyDecision {
    /// Keypad open & degraded, key is `Ctrl+Alt+,` or unmodified `Esc`: close without resume, latch `keypad_eat_close_vk`, eat (`Ok(true)`).
    DegradedCloseAndEat,
    /// Keypad open & degraded, any other key: close without resume and continue degraded fallthrough.
    DegradedCloseAndFallthrough,
    /// Keypad open & healthy, key is `Ctrl+Alt+,` or one of the keypad's own (`keys::keypad_nav_key`): eat (`Ok(true)`) without touching `cand::present_ui`.
    OpenEat,
    /// Keypad closed & `Ctrl+Alt+,` eligible: eat (`Ok(true)`).
    ClosedHotkeyEligibleEat,
    /// Keypad closed & `Ctrl+Alt+,` ineligible: clear held, reset `LastCharKind::Unknown`, pass (`Ok(false)`).
    ClosedHotkeyIneligiblePass,
    /// Not handled by keypad pre-routing; proceed to normal `test_key_down` (NEVER closing keypad or calling `present_ui`).
    ContinueNormal,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_keypad_test_key_down(
    keypad_open: bool,
    degraded: bool,
    vk: u32,
    mods: Mods,
    closed_hotkey_eligible: bool,
) -> KeypadTestKeyDecision {
    let is_hotkey = keys::is_keypad_hotkey(vk, mods);
    let nav = keys::keypad_nav_key(vk, mods);
    if keypad_open {
        if degraded {
            if is_hotkey || matches!(nav, Some(KeypadNavKey::Escape)) {
                return KeypadTestKeyDecision::DegradedCloseAndEat;
            }
            return KeypadTestKeyDecision::DegradedCloseAndFallthrough;
        }
        if is_hotkey || nav.is_some() {
            return KeypadTestKeyDecision::OpenEat;
        }
        return KeypadTestKeyDecision::ContinueNormal;
    }
    if is_hotkey {
        if closed_hotkey_eligible {
            KeypadTestKeyDecision::ClosedHotkeyEligibleEat
        } else {
            KeypadTestKeyDecision::ClosedHotkeyIneligiblePass
        }
    } else {
        KeypadTestKeyDecision::ContinueNormal
    }
}

/// What a key is to the open keypad; `None`: it goes on to the core (docs/spec/windows-tip.md §3.16). `marked`: on the screen there is marked text, whose
/// hint says that Enter adds it. `in_flight`: answers are still to come, and one of them may end that mark; the Enter would then send the text. So the
/// keypad keeps it, and types nothing before the answers are in.
pub(crate) fn keypad_key(vk: u32, mods: Mods, marked: bool, in_flight: bool) -> Option<KeypadNavKey> {
    keys::keypad_nav_key(vk, mods).filter(|nav| !matches!(nav, KeypadNavKey::Enter) || !marked || in_flight)
}

/// Pure reply classifier for Scenario 2 (`comp.is_some() && sel_open && layout <= 1`) `Esc` dismissal before opening keypad (`WIN-PUNCT-KEYPAD-1` §2.2).
pub(crate) trait Scenario2EscPort {
    fn record_pending(&mut self, t_out: u64);
    fn end_stale_comp(&mut self);
    fn apply_doc(&mut self, out: &Out) -> std::result::Result<(), u32>;
    fn end_comp_and_release_on_apply_err(&mut self);
    fn on_applied(&mut self, out: &Out, t_out: u64) -> bool; // returns `sel_open` after applying
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scenario2EscOutcome {
    /// Core dismissed candidate window (`sel_open == false` after applying): safe to open keypad.
    ReadyToOpenKeypad,
    /// Entered `PendingKey` state: abort opening keypad, arm poller `enter_pending_key`.
    EnteredPending,
    /// `Reply::Pass` or `out.took_over`: abort opening keypad, stale comp ended.
    StaleCleaned,
    /// `out.core_error && !out.took_over`: abort opening keypad, preserve comp & candidate window.
    CoreErrorKeep,
    /// `apply_doc Err`: abort opening keypad, ended comp + released host.
    ApplyFailed,
    /// `apply_doc Ok` but `sel_open` remained `true`: fail closed (do not open keypad).
    StillSelOpen,
}

pub(crate) fn process_scenario2_esc_reply(
    port: &mut impl Scenario2EscPort,
    reply: Reply,
    t_out: u64,
) -> Scenario2EscOutcome {
    let out = match reply {
        Reply::Out(o) => o,
        Reply::Pending => {
            port.record_pending(t_out);
            return Scenario2EscOutcome::EnteredPending;
        }
        Reply::Pass => {
            port.end_stale_comp();
            return Scenario2EscOutcome::StaleCleaned;
        }
    };
    if out.took_over {
        port.end_stale_comp();
        return Scenario2EscOutcome::StaleCleaned;
    }
    if out.core_error {
        return Scenario2EscOutcome::CoreErrorKeep;
    }
    match port.apply_doc(&out) {
        Ok(()) => {
            let sel_open = port.on_applied(&out, t_out);
            if sel_open {
                Scenario2EscOutcome::StillSelOpen
            } else {
                Scenario2EscOutcome::ReadyToOpenKeypad
            }
        }
        Err(_) => {
            port.end_comp_and_release_on_apply_err();
            Scenario2EscOutcome::ApplyFailed
        }
    }
}

/// Pure reply classifier for composing `client::insert_symbol` (`WIN-PUNCT-KEYPAD-1` §2.3).
pub(crate) trait InsertSymbolSessionPort {
    fn end_stale_comp(&mut self);
    fn apply_doc(&mut self, out: &Out) -> std::result::Result<(), u32>;
    fn end_comp_and_release_on_apply_err(&mut self);
    fn on_applied(&mut self, out: &Out, t_out: u64);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InsertSymbolReplyOutcome {
    /// Applied cleanly; `comp_ended` is `true` when `out.preedit.is_empty()` (must clear `cand_suspend`).
    Applied { comp_ended: bool, pending: bool, pred_pending: bool },
    /// `Reply::Pass`: stale composition cleaned up, must clear `cand_suspend`, `cand_closed`, `poll_ended`.
    PassCleaned,
    /// `out.took_over`: stale composition cleaned up, must clear `cand_suspend`.
    TookOverCleaned,
    /// `out.core_error && !out.took_over`: preserve composition & UI unchanged.
    CoreErrorKeep { pending: bool, pred_pending: bool },
    /// `apply_doc Err`: ended composition + released host, must clear `cand_suspend`.
    ApplyFailed,
}

pub(crate) fn process_insert_symbol_reply(
    port: &mut impl InsertSymbolSessionPort,
    reply: Reply,
    t_out: u64,
) -> InsertSymbolReplyOutcome {
    let out = match reply {
        Reply::Out(o) => o,
        Reply::Pass | Reply::Pending => {
            port.end_stale_comp();
            return InsertSymbolReplyOutcome::PassCleaned;
        }
    };
    if out.took_over {
        port.end_stale_comp();
        return InsertSymbolReplyOutcome::TookOverCleaned;
    }
    if out.core_error {
        return InsertSymbolReplyOutcome::CoreErrorKeep {
            pending: out.pending,
            pred_pending: out.pred_pending,
        };
    }
    match port.apply_doc(&out) {
        Ok(()) => {
            let comp_ended = out.preedit.is_empty();
            port.on_applied(&out, t_out);
            InsertSymbolReplyOutcome::Applied {
                comp_ended,
                pending: out.pending,
                pred_pending: out.pred_pending,
            }
        }
        Err(_) => {
            port.end_comp_and_release_on_apply_err();
            InsertSymbolReplyOutcome::ApplyFailed
        }
    }
}

/// True iff `advise()` may register `ITfKeystrokeMgr::PreserveKey` for `Ctrl+Alt+G` in this process
/// (process-level gates only; per-context `ES_PASSWORD` / `InputScope` and dynamic `version_mismatch`
/// remain enforced on every keystroke inside `handle_simplified_hotkey_down`).
pub(crate) const fn should_preserve_simplified_hotkey(
    may_connect: bool,
    may_menu_action: bool,
    allow_learning_process: bool,
) -> bool {
    may_connect && may_menu_action && allow_learning_process
}

/// True iff an earlier `Ctrl+Alt+G` press that already passed eligibility and the `SYNC_READ` privacy gate
/// is still latched within `SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS` (suppresses `OnPreservedKey` autorepeat
/// and any duplicate `OnKeyDown` delivery without re-running `SYNC_READ` or IPC).
pub(crate) const fn is_simplified_hotkey_held(held_since_ms: Option<u64>, now_ms: u64) -> bool {
    match held_since_ms {
        Some(last_ms) => now_ms.saturating_sub(last_ms) <= SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS,
        None => false,
    }
}

/// Post-`SYNC_READ` action for an unlatched `Ctrl+Alt+G` press in `handle_simplified_hotkey_down`:
/// ensures `PASSWORD_OR_PIN` / `FAIL_CLOSED` never eat or latch even when `lparam_repeat == true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimplifiedHotkeyPostPrivacyAction {
    /// Privacy gate denied (`PASSWORD_OR_PIN`, `FAIL_CLOSED`, or `SYNC_READ` refused): pass through, keep unlatched.
    DenyPass,
    /// Privacy gate allowed, but `lParam` indicates autorepeat: latch & consume without sending IPC.
    RepeatEatNoIpc,
    /// Privacy gate allowed and initial press: latch, send `ToggleSimplifiedOutput`, and consume.
    ToggleAndEat,
}

pub(crate) const fn decide_simplified_hotkey_post_privacy(
    allow_toggle: bool,
    lparam_repeat: bool,
) -> SimplifiedHotkeyPostPrivacyAction {
    if !allow_toggle {
        SimplifiedHotkeyPostPrivacyAction::DenyPass
    } else if lparam_repeat {
        SimplifiedHotkeyPostPrivacyAction::RepeatEatNoIpc
    } else {
        SimplifiedHotkeyPostPrivacyAction::ToggleAndEat
    }
}

/// True iff a key-down `(vk, mods, is_repeat)` proves `Ctrl+Alt+G` is no longer held.
pub(crate) const fn clears_simplified_hotkey_held_on_down(vk: u32, mods: Mods, is_repeat: bool) -> bool {
    if keys::is_simplified_hotkey(vk, mods) {
        false
    } else if keys::is_ctrl_or_alt_vk(vk) {
        !is_repeat
    } else {
        true
    }
}

/// True iff a key-up `vk` releases part of the `Ctrl+Alt+G` chord.
pub(crate) const fn clears_simplified_hotkey_held_on_up(vk: u32) -> bool {
    vk == keys::VK_G || keys::is_ctrl_or_alt_vk(vk)
}

/// Shared authorization & eligibility gate for `Ctrl+Alt+G` in `test_key_down`, `key_down`, and `preserved_key`
/// (evaluated strictly before repeat suppression and without calling `client::ready()`).
pub(crate) const fn simplified_hotkey_eligible(
    may_connect: bool,
    may_menu_action: bool,
    allow_learning_process: bool,
    version_mismatch: bool,
    edit_kind: crate::privacy_gate::HwndEditKind,
) -> bool {
    may_connect
        && may_menu_action
        && allow_learning_process
        && !version_mismatch
        && !matches!(edit_kind, crate::privacy_gate::HwndEditKind::Password)
}

/// Pre-`SYNC_READ` action for `Ctrl+Alt+G` in `key_down`: enforces eligibility strictly before repeat suppression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimplifiedHotkeyKeyDownAction {
    /// Ineligible context: pass through (`Ok(false)`), zero `SYNC_READ`, zero IPC.
    IneligiblePass,
    /// Eligible autorepeat press: consume (`Ok(true)`) without re-toggling, zero `SYNC_READ`, zero IPC.
    RepeatEat,
    /// Eligible initial press: proceed to fail-closed `SYNC_READ` privacy gate.
    ProceedToPrivacyGate,
}

pub(crate) const fn decide_simplified_hotkey_key_down(eligible: bool, is_repeat: bool) -> SimplifiedHotkeyKeyDownAction {
    if !eligible {
        SimplifiedHotkeyKeyDownAction::IneligiblePass
    } else if is_repeat {
        SimplifiedHotkeyKeyDownAction::RepeatEat
    } else {
        SimplifiedHotkeyKeyDownAction::ProceedToPrivacyGate
    }
}

/// Fail-closed evaluation of `Ctrl+Alt+G`'s `SYNC_READ` privacy sampling in `key_down`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SimplifiedPrivacyOutcome {
    pub allow_toggle: bool,
    pub field_sensitive: Option<bool>,
    pub reset_last_char_kind: bool,
}

pub(crate) fn eval_simplified_hotkey_privacy(
    granted_ok: bool,
    verdict: Option<crate::privacy_gate::ScopeVerdict>,
) -> SimplifiedPrivacyOutcome {
    let field_sensitive = if granted_ok {
        verdict.map(|v| !v.allow_learning)
    } else {
        None
    };
    let allow_toggle = granted_ok && verdict.is_some_and(|v| !v.blocks_hint());
    let reset_last_char_kind = !granted_ok || verdict.is_none_or(|v| v.blocks_cjk_spacing());
    SimplifiedPrivacyOutcome {
        allow_toggle,
        field_sensitive,
        reset_last_char_kind,
    }
}

/// True iff the caret `'簡'`/`'繁'` Vermilion Seal popup should appear after `ToggleSimplifiedOutput`:
/// shows on cold start (`prev == None`) or actual toggle (`prev != Some(next)`), suppressing redundant
/// popups when the host's `<150 ms` `MENU_WRITE_LAST` rate limit returned an unchanged config.
pub(crate) const fn should_show_simplified_popup(prev_simplified: Option<bool>, next_simplified: bool) -> bool {
    match prev_simplified {
        Some(prev) => prev != next_simplified,
        None => true,
    }
}

/// Zero-syscall check: true iff a live taskbar button's cached `simplified` state mismatches `latest_simplified`.
pub(crate) const fn simplified_state_mismatched(cached: Option<bool>, latest_simplified: bool) -> bool {
    match cached {
        Some(cur) => cur != latest_simplified,
        None => false,
    }
}

/// Zero-syscall check: true iff a live taskbar button's cached `simplified` or `full_width` state
/// mismatches the latest observed state.
pub(crate) const fn langbar_state_mismatched(
    cached_simplified: Option<bool>,
    latest_simplified: bool,
    cached_full_width: Option<bool>,
    latest_full_width: bool,
) -> bool {
    simplified_state_mismatched(cached_simplified, latest_simplified)
        || simplified_state_mismatched(cached_full_width, latest_full_width)
}

/// Returns `Some(out_full_width)` iff the live connection is still alive under scheme 1 Zhuyin
/// AND its `config_gen` matches `out_config_gen`, meaning the `Out`'s full-width state was actually
/// adopted (and not invalidated by a failed `GetConfig` disconnect or config-generation bump).
pub(crate) const fn full_width_out_adopted(live_cfg: Option<ClientConfig>, out_config_gen: u64, out_full_width: bool) -> Option<bool> {
    match live_cfg {
        Some(cfg) if cfg.key_scheme == 1 && cfg.layout <= 1 && cfg.config_gen == out_config_gen => Some(out_full_width),
        _ => None,
    }
}

/// Records deferred taskbar sync inside `DoEditSession` (zero COM / zero registry calls).
#[cfg(test)]
pub(crate) fn note_deferred_langbar_sync(pending: &Cell<bool>, cached: Option<bool>, latest_simplified: bool) -> bool {
    if simplified_state_mismatched(cached, latest_simplified) {
        pending.set(true);
        true
    } else {
        false
    }
}

/// Consumes `pending` outside `DoEditSession` and returns `true` iff taskbar sync is still needed.
#[cfg(test)]
pub(crate) fn take_deferred_langbar_sync(pending: &Cell<bool>, cached: Option<bool>, latest_simplified: bool) -> bool {
    pending.replace(false) && simplified_state_mismatched(cached, latest_simplified)
}

/// Pure decision for `OnKeyDown` when `idle_english_fw_pre_gate` fails on a printable full-width char:
/// if `OnTestKeyDown` previously claimed `(vk, mods_bits)` (`IMM32`/`CUAS` would drop the key on `Ok(false)`),
/// route to safe half-width fallback; otherwise (direct `OnKeyDown` without prior claim) return `false`.
pub(crate) const fn idle_fw_pre_gate_fail_needs_half_fallback(
    claimed: Option<(u32, u32)>,
    vk: u32,
    mods_bits: u32,
) -> bool {
    match claimed {
        Some((cvk, cmods)) => cvk == vk && cmods == mods_bits,
        None => false,
    }
}

pub(crate) trait FocusTransferPort {
    fn clear_pending_ctx(&mut self);
    fn transfer_pending_to_late(&mut self);
    fn release_host(&mut self, ctx: u64);
}

pub(crate) fn process_focus_transfer<P: FocusTransferPort>(port: &mut P, release_ctx: Option<u64>) {
    port.clear_pending_ctx();
    port.transfer_pending_to_late();
    if let Some(ctx) = release_ctx {
        port.release_host(ctx);
    }
}

/// Result of the synchronous `Ctrl+A` teardown inside `SYNC_WRITE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CtrlASessionOutcome {
    pub released_ctx: u64,
    pub ended_open: bool,
    pub transferred_pending: bool,
}

pub(crate) trait CtrlASessionPort {
    /// Atomically takes `comp` and `pending_ctx`, computes `release_ctx`, and clears TIP caches/metadata.
    /// Returns `(has_open_comp, release_ctx)` with zero `RefCell` borrows held.
    fn take_and_clear_state(&mut self) -> (bool, u64);
    /// Ends the taken composition via `end_stale` (identity-checked against the session's `ITfContext`).
    fn end_stale_open(&mut self);
    fn transfer_pending_to_late(&mut self);
    fn release_host(&mut self, ctx: u64);
}

pub(crate) fn process_ctrl_a_session<P: CtrlASessionPort>(port: &mut P, has_pending: bool) -> CtrlASessionOutcome {
    let (has_open, release_ctx) = port.take_and_clear_state();
    if has_open {
        port.end_stale_open();
    }
    if has_pending {
        port.transfer_pending_to_late();
    }
    port.release_host(release_ctx);
    CtrlASessionOutcome {
        released_ctx: release_ctx,
        ended_open: has_open,
        transferred_pending: has_pending,
    }
}

pub(crate) trait CtrlAOuterPort {
    fn escape_pending_key(&mut self);
    fn clear_pending_ctx(&mut self);
    fn end_own_composition(&mut self);
    fn reset_last_char_kind(&mut self);
    fn sync_openclose_if_idle_ascii(&mut self);
    fn record_session_refused(&mut self, hresult: u64);
    fn cand_closed(&mut self);
    fn poll_ended(&mut self);
    fn sync_layout_sink_for_comp(&mut self);
}

/// Completes `Ctrl+A` after `SYNC_WRITE` returns (zero `RefCell` borrows held).
/// Returns `pfEaten`: `false` when `SYNC_WRITE` was refused; otherwise `sel_open`
/// (`true` eats `Ctrl+A` when a candidate/prediction row is open, `false` lets the host select all).
pub(crate) fn finish_ctrl_a<P: CtrlAOuterPort>(
    port: &mut P,
    has_pending: bool,
    sel_open: bool,
    refused_hresult: Option<u64>,
) -> bool {
    if let Some(hr) = refused_hresult {
        if has_pending {
            port.escape_pending_key();
            port.clear_pending_ctx();
        }
        port.end_own_composition();
        port.reset_last_char_kind();
        port.sync_openclose_if_idle_ascii();
        port.record_session_refused(hr);
        return false;
    }
    port.cand_closed();
    port.poll_ended();
    port.sync_layout_sink_for_comp();
    port.sync_openclose_if_idle_ascii();
    sel_open
}

/// `PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_OVERRIDE` (`WinBase.h`): breaks a packaged Medium caller's child out of the MSIX container.
#[cfg(windows)]
const PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_OVERRIDE: u32 = 4;
#[cfg(windows)]
const SHOW_RATE_LIMIT: Duration = Duration::from_secs(2);
#[cfg(windows)]
static LAST_SHOW: Mutex<Option<Instant>> = Mutex::new(None);

/// Compile-time `ITfKeystrokeMgr::PreserveKey` GUIDs for `Ctrl+Alt+G` (distinct per `release-ids` build so
/// release and dev TIPs never collide in TSF's preserved-key table).
#[cfg(all(windows, feature = "release-ids"))]
const GUID_PRESERVEDKEY_SIMPLIFIED: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c01);
#[cfg(all(windows, not(feature = "release-ids")))]
const GUID_PRESERVEDKEY_SIMPLIFIED: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c02);
#[cfg(all(windows, feature = "release-ids"))]
const GUID_PRESERVEDKEY_SIMPLIFIED_UP: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c03);
#[cfg(all(windows, not(feature = "release-ids")))]
const GUID_PRESERVEDKEY_SIMPLIFIED_UP: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c04);
#[cfg(windows)]
const SIMPLIFIED_PRESERVED_KEY: TF_PRESERVEDKEY = TF_PRESERVEDKEY {
    uVKey: keys::VK_G,
    uModifiers: TF_MOD_CONTROL | TF_MOD_ALT,
};
#[cfg(windows)]
const SIMPLIFIED_PRESERVED_KEY_UP: TF_PRESERVEDKEY = TF_PRESERVEDKEY {
    uVKey: keys::VK_G,
    uModifiers: TF_MOD_CONTROL | TF_MOD_ALT | TF_MOD_ON_KEYUP,
};

/// Compile-time `ITfKeystrokeMgr::PreserveKey` GUIDs for `Ctrl+Alt+,` (distinct per `release-ids` build so
/// release and dev TIPs never collide in TSF's preserved-key table, `WIN-PUNCT-KEYPAD-1` §2.2, `[F3]`).
#[cfg(all(windows, feature = "release-ids"))]
const GUID_PRESERVEDKEY_KEYPAD: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c11);
#[cfg(all(windows, not(feature = "release-ids")))]
const GUID_PRESERVEDKEY_KEYPAD: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c12);
#[cfg(all(windows, feature = "release-ids"))]
const GUID_PRESERVEDKEY_KEYPAD_UP: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c13);
#[cfg(all(windows, not(feature = "release-ids")))]
const GUID_PRESERVEDKEY_KEYPAD_UP: GUID = GUID::from_u128(0x9b6e_3e2a_8f4c_4d1a_9a3c_1f7e_2b8d_4c14);
#[cfg(windows)]
const KEYPAD_PRESERVED_KEY: TF_PRESERVEDKEY = TF_PRESERVEDKEY {
    uVKey: keys::VK_OEM_COMMA,
    uModifiers: TF_MOD_CONTROL | TF_MOD_ALT,
};
#[cfg(windows)]
const KEYPAD_PRESERVED_KEY_UP: TF_PRESERVEDKEY = TF_PRESERVEDKEY {
    uVKey: keys::VK_OEM_COMMA,
    uModifiers: TF_MOD_CONTROL | TF_MOD_ALT | TF_MOD_ON_KEYUP,
};

#[cfg(windows)]
/// Pending `ITfTextLayoutSink::OnLayoutChange` anchor retry state (R2: omits `Debug`; owns `cand::Show` which zeroes on `Drop`).
struct LayoutRetry {
    gate: LayoutRetryGate,
    show: cand::Show,
}

#[cfg(windows)]
#[implement(
    ITfTextInputProcessorEx,
    ITfThreadMgrEventSink,
    ITfThreadFocusSink,
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfCompartmentEventSink,
    ITfTextLayoutSink,
    ITfDisplayAttributeProvider,
    ITfFunctionProvider,
    ITfFnConfigure
)]
pub struct TextService {
    tid: Cell<u32>,
    thread_mgr: RefCell<Option<ITfThreadMgr>>,
    /// False before `ActivateEx`, after `Deactivate`, and in secure mode: the TIP does nothing.
    active: Cell<bool>,
    /// True once `activate()` passed the secure-mode/context gate and began normal activation;
    /// cleared at the end of normal `deactivate()` so a thread transitioning normal -> deactivated -> secure
    /// preserves the F1 zero-TLS invariant (S5-SECURE F1, seam fix (a)).
    was_activated: Cell<bool>,
    /// True when `activate()` blocked this instance via `activate_blocked_for_context` (Secure Desktop /
    /// `TF_TMAE_SECUREMODE` / `SYSTEM` / `Winlogon`); cleared on `deactivate()` or normal `activate()` (S5-SECURE F2/F3).
    secure_mode: Cell<bool>,
    /// True when `ActivateEx` received `TF_TMAE_UIELEMENTENABLEDONLY` (UILess-only thread).
    uiless_thread: Cell<bool>,
    /// True after `ITfUIElementMgr::BeginUIElement` returned `bshow == FALSE` (`Decision::HostDraws`)
    /// on this activation; cleared on `Decision::DrawD2D` from a live `ITfUIElementMgr` or on `Deactivate`.
    host_draws_ui: Cell<bool>,
    key_sink_on: Cell<bool>,
    /// True when `ITfKeystrokeMgr::PreserveKey` registered `Ctrl+Alt+G` down/up on this thread.
    simplified_key_preserved: Cell<bool>,
    simplified_key_up_preserved: Cell<bool>,
    /// Monotonic ms timestamp of the last handled `Ctrl+Alt+G` key-down while the chord remains held
    /// (suppresses `OnPreservedKey` autorepeat and any duplicate `OnKeyDown` delivery).
    simplified_hotkey_held: Cell<Option<u64>>,
    /// True when `ITfKeystrokeMgr::PreserveKey` registered `Ctrl+Alt+,` down/up on this thread (`[F3]`).
    keypad_key_preserved: Cell<bool>,
    keypad_key_up_preserved: Cell<bool>,
    /// Monotonic ms timestamp of the last handled `Ctrl+Alt+,` key-down while the chord remains held.
    keypad_hotkey_held: Cell<Option<u64>>,
    /// Single-shot VK latched by Priority 0 degraded close in `test_key_down` so paired `key_down` eats without leaking.
    keypad_eat_close_vk: Cell<Option<u32>>,
    /// The key that chose from the keypad (a character key or Enter), or the Enter that dealt with a mark, while it is still down: its
    /// auto-repeat must not type Zhuyin or a new line once the keypad has closed, nor send the text that the word was added from. A focus
    /// change inside the thread keeps it: Excel moves the focus to the cell editor on the very symbol, with the key still down.
    eat_repeats_of: Cell<Option<u32>>,
    mgr_cookie: Cell<Option<u32>>,
    focus_cookie: Cell<Option<u32>>,
    /// `ITfSource` of `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` and its advise cookie (broken in `unadvise()`).
    openclose_source: RefCell<Option<ITfSource>>,
    openclose_cookie: Cell<Option<u32>>,
    /// Re-entrancy guard set while programmatic `OPENCLOSE` writes run (`set_open_val`).
    reconciling_openclose: Cell<bool>,
    /// Last `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` state observed or written by this instance
    /// (belt-and-suspenders reconciliation if an external `Ctrl+Space` transition arrives before `OnChange`).
    last_openclose: Cell<bool>,
    /// The document is in Chinese but `OPENCLOSE` reads closed: `Ctrl+Space` closed it over a composition that a lone Shift had switched to English (which
    /// leaves `OPENCLOSE` open), and it cannot be written inside `OnChange`. Opened again at the next chance (`reopen_if_due`).
    reopen_due: Cell<bool>,
    /// `OnChange` of `OPENCLOSE` is running: no write to it may be tried.
    in_openclose_change: Cell<bool>,
    /// `TfGuidAtom` of the composition's dashed underline attribute (`DISPLAY_ATTR_COMPOSING`).
    atom: Cell<u32>,
    /// `TfGuidAtom` of the active word/span or English-run highlight attribute (`DISPLAY_ATTR_ACTIVE`).
    atom_active: Cell<u32>,
    /// The composition this instance opened (each instance ends its own, docs/spec/windows-tip.md §3.8).
    comp: CompSlot,
    /// Last applied `(preedit, cursor_utf16, highlight_span)` for distinguishing rerank/resegmentation changes from passive prediction updates.
    last_preedit: RefCell<(Vec<u16>, u32, Option<(u32, u32)>)>,
    /// Where the unfinished Zhuyin syllable lies in `last_preedit`, in UTF-16 units: (start, length). Read through `unfinished_span`.
    last_unfinished: Cell<(u32, u32)>,
    /// The key scheme that the candidate window on the screen was opened under, as far as it is known (`keys::window_scheme`). None without one.
    window_scheme: Cell<Option<keys::WindowScheme>>,
    /// What was typed while keys are in flight and has to wait for their answers.
    typed_ahead: RefCell<TypedAhead>,
    /// `candidate_vertical == 1 && candidate_selected >= 0`: ONLY flag passed to `keys::map_key` for `VK_PRIOR`/`VK_NEXT`.
    page_keys_open: Cell<bool>,
    /// `candidate_selected >= 0`: passed to `poller.tick` and `may_eat` (covers candidate window and entered prediction row).
    sel_open: Cell<bool>,
    /// Context owning an S0 candidate window (`sel_open && comp.is_none()`, e.g. two-level symbol menu);
    /// mutated only through `set_sel_state` / `take_sel_ctx` so COM `Release` never runs inside a `RefCell` borrow (SEC-SM-03).
    sel_ctx: RefCell<Option<ITfContext>>,
    /// Document managers this thread has already focused: the keyboard is opened only the first time each one gets focus, so a state
    /// the user changed later (for example Ctrl+Space in that window) is kept. Holding the references keeps their addresses unique;
    /// a manager is removed when TSF uninitialises it (`OnUninitDocumentMgr`), and the list is cleared on Deactivate.
    seen_dims: RefCell<Vec<ITfDocumentMgr>>,
    /// Document managers currently in per-document ASCII mode (toggled via taskbar `OnClick`).
    /// Cleaned on `OnUninitDocumentMgr` / `Deactivate`.
    ascii_dims: RefCell<Vec<ITfDocumentMgr>>,
    /// Per-`ITfContext` COM-identity full-width state (`WIN-S1-FW-CAPSHIFT-1`, `SEC-02`, `SEC-05`).
    /// Synchronized against `(client::conn_gen(), client::config())`, cleaned on `OnUninitDocumentMgr`,
    /// `OnPopContext`, and `Deactivate`.
    full_width_ctxs: RefCell<FullWidthTracker<FwCtxEntry>>,
    /// Most recently focused document manager on this thread: fallback when taskbar `OnClick` / `InitMenu` steals focus (§1.1).
    last_focus_dim: RefCell<Option<ITfDocumentMgr>>,
    /// Cached per-field privacy verdict from the latest key in the current focus; cleared on focus change / Deactivate.
    last_field_sensitive: Cell<bool>,
    /// Independent per-field flag (`privacy.blocks_hint()`) blocking candidate restoration without conflating `PRIVATE_ONLY` (`WIN-PUNCT-KEYPAD-1` §2.2).
    last_field_blocks_cand: Cell<bool>,
    /// Single-owner Flypy/Pinyin candidate snapshot across floating keypad open/close (`WIN-PUNCT-KEYPAD-1` §2.2).
    cand_suspend: RefCell<CandSuspendState<cand::Show>>,
    /// Native TSF taskbar input-indicator button (`GUID_LBI_INPUTMODE`, WIN-W12).
    langbar: RefCell<Option<ComObject<LangBarButton>>>,
    /// Deferred taskbar sync flag set inside `DoEditSession` (`poll_session`/`pending_key_session`)
    /// when `cached_simplified()` or `cached_full_width()` mismatches live state, flushed strictly outside
    /// `DoEditSession` in `poll_tick` and `flush_presentation` (zero COM re-entrancy).
    langbar_sync_pending: Cell<bool>,
    /// Deferred `"全"` / `"半"` mode-hint popup `(target, on, ctx_id, conn_gen, config_gen)` captured inside
    /// `RealPendingKeyPort::doc_apply` when a pending `Shift+Space` completes; re-validated against
    /// the focused context, live `conn_gen`, and `client::config()` strictly outside `DoEditSession`.
    pending_fw_hint: RefCell<Option<(modehint::HintTarget, bool, u64, u64, u64)>>,
    /// `(vk, mods_bits)` claimed by `test_key_down_idle_english_fw` for a printable full-width char,
    /// so if a field turns into `ES_PASSWORD` before `OnKeyDown`, IMM32/CUAS still gets a safe half-width fallback.
    idle_fw_claimed: Cell<Option<(u32, u32)>>,
    /// Lone Shift tap state machine (`shift_tap.rs`).
    shift_tap: RefCell<ShiftTap>,
    /// Focus-switch and >= 30 s idle reminder tracker (`shift_tap.rs`, docs/spec/keys-and-composition.md §9.4).
    idle_hint: RefCell<IdleModeHintTracker>,
    /// Memory-only previous-character category for `CjkSpacing` (strictly zero TSF `GetText` calls).
    last_char_kind: Cell<LastCharKind>,
    /// When to ask the host for the rerank / prediction of the open composition (docs/spec/windows-tip.md §5.4).
    poller: RefCell<Poller>,
    /// Generation-guarded UI presentation queue + 100 ms inertia state (WIN-W2 §1.3, WIN-W3 §1.3).
    presentation: RefCell<Presentation<PopupShow>>,
    /// When the row in `presentation` was queued (µs of the timing file; 0 in a build without it).
    row_queued_us: Cell<u64>,
    /// The context of the keys in flight (the keys themselves are the connection's, `client::Inflight`), enabling async reap, new-comp creation, and
    /// focus `Release` when `comp` is `None`. Set with the first key, cleared once none is in flight (`settle_inflight`).
    pending_ctx: RefCell<Option<ITfContext>>,
    /// Last usable anchor rectangle for the open composition (zero text, zero COM references).
    last_anchor: RefCell<CompAnchorCache>,
    /// `ITfSource` of the composition context subscribed for `ITfTextLayoutSink` and its advise cookie.
    layout_source: RefCell<Option<ITfSource>>,
    layout_cookie: Cell<Option<u32>>,
    /// Canonical `IUnknown` integer keys for the advised context and its document manager (no COM refs held).
    layout_ctx_key: Cell<Option<usize>>,
    layout_doc_mgr_key: Cell<Option<usize>>,
    /// Set on `TF_LC_DESTROY` so `LAYOUT_UNADVISE_TIMER` unadvises even if the host didn't terminate `comp`.
    layout_destroy_pending: Cell<bool>,
    /// Monotonic request ID generator for `OnLayoutChange` -> `ASYNC_READ` retries (prevents stale queued reads from mutating newer gates).
    layout_retry_seq: Cell<u64>,
    /// Armed `OnLayoutChange` -> `ASYNC_READ` anchor retry state (zero `Debug`; drops/zeroes `cand::Show`).
    layout_retry: RefCell<Option<LayoutRetry>>,
    /// True after `OnKillThreadFocus` until focus returns to a concrete document or keystroke on this thread.
    thread_unfocused: Cell<bool>,
    /// `OPENCLOSE` holds a `0` that this text service did not write and that no document took (it came with no document
    /// focused, or with the keyboard on another thread): the next focus arrival or key restores the document's own mode.
    unattributed_close: Cell<bool>,
    /// Monotonic ms timestamp recorded when `OnSetFocus(NULL)` deferred composition teardown (decoupled from timer arming).
    null_focus_since_ms: Cell<Option<u64>>,
    /// Per-slot armed guards so disarm/kill paths never initialize `thread_local!` timer slots on untouched threads.
    poll_timer_armed: Cell<bool>,
    present_timer_armed: Cell<bool>,
    inertia_timer_armed: Cell<bool>,
    layout_unadvise_timer_armed: Cell<bool>,
    null_focus_armed: Cell<bool>,
    /// Event 114: the numbers of the documents this instance saw focused.
    #[cfg(feature = "timing")]
    focus_docs: RefCell<timing::DocNumbers>,
    /// Event 116: the measuring sink, on the same context as the layout sink and no longer than that one.
    #[cfg(feature = "timing")]
    edit_probe: RefCell<Option<crate::edit_probe::Attached>>,
    #[cfg(test)]
    drop_flag: RefCell<Option<Rc<Cell<bool>>>>,
}

#[cfg(windows)]
struct FwCtxEntry {
    ctx: ITfContext,
    dim: Option<ITfDocumentMgr>,
    ctx_id: u64,
}

#[cfg(windows)]
thread_local! {
    /// The poll timer of this UI thread and the instance it asks for (one text service per thread): set exactly while the instance's poller is armed.
    static POLLING: RefCell<Option<(usize, ComObject<TextService>)>> = const { RefCell::new(None) };
    /// UI thread one-shot timer for deferred presentation from `PollSession` (`SetTimer(None, ...)`, works before any `HWND` exists).
    static PRESENT_TIMER: RefCell<Option<(usize, ComObject<TextService>)>> = const { RefCell::new(None) };
    /// The instance whose present timer fired inside an edit session and left the taskbar alone, until that session is over (`edit_session_over`).
    static AFTER_SESSION: RefCell<Option<ComObject<TextService>>> = const { RefCell::new(None) };
    /// UI thread one-shot 100 ms timer for hiding a retained inert passive prediction row.
    static INERTIA_TIMER: RefCell<Option<(usize, ComObject<TextService>)>> = const { RefCell::new(None) };
    /// UI thread one-shot timer for unadvising `ITfTextLayoutSink` outside edit sessions and `OnLayoutChange(TF_LC_DESTROY)`.
    static LAYOUT_UNADVISE_TIMER: RefCell<Option<(usize, ComObject<TextService>)>> = const { RefCell::new(None) };
    /// UI thread one-shot timer (`NULL_FOCUS_GRACE_MS`) for deferred composition teardown on `OnSetFocus(NULL)`.
    static NULL_FOCUS_TIMER: RefCell<Option<(usize, ComObject<TextService>)>> = const { RefCell::new(None) };
}

/// The poll timer (a thread timer: it runs on this UI thread, from the host app's message loop, never inside a key's exchange). A timer whose instance is
/// gone is killed.
#[cfg(windows)]
unsafe extern "system" fn poll_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    guard::run(
        (),
        || {
            mark_timer_tls_touched();
            let svc = POLLING.try_with(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().filter(|(timer, _)| *timer == id).map(|(_, svc)| svc.clone()))).ok().flatten();
            match svc {
                Some(svc) => svc.poll_tick(),
                // SAFETY: a timer of this thread.
                None => unsafe {
                    let _ = KillTimer(None, id);
                },
            }
        },
        || {},
    );
}

#[cfg(windows)]
unsafe extern "system" fn present_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    guard::run(
        (),
        || {
            // SAFETY: a timer of this thread.
            unsafe {
                let _ = KillTimer(None, id);
            }
            mark_timer_tls_touched();
            let svc = PRESENT_TIMER
                .try_with(|cell| {
                    cell.try_borrow_mut().ok().and_then(|mut slot| {
                        if slot.as_ref().is_some_and(|(timer, _)| *timer == id) {
                            slot.take().map(|(_, svc)| svc)
                        } else {
                            None
                        }
                    })
                })
                .ok()
                .flatten();
            if let Some(svc) = svc {
                svc.present_timer_armed.set(false);
                svc.flush_timed(timing::EV_PRESENT_TIMER);
            }
        },
        || {},
    );
}

#[cfg(windows)]
unsafe extern "system" fn inertia_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    guard::run(
        (),
        || {
            // SAFETY: a timer of this thread.
            unsafe {
                let _ = KillTimer(None, id);
            }
            mark_timer_tls_touched();
            let svc = INERTIA_TIMER
                .try_with(|cell| {
                    cell.try_borrow_mut().ok().and_then(|mut slot| {
                        if slot.as_ref().is_some_and(|(timer, _)| *timer == id) {
                            slot.take().map(|(_, svc)| svc)
                        } else {
                            None
                        }
                    })
                })
                .ok()
                .flatten();
            if let Some(svc) = svc {
                svc.inertia_timer_armed.set(false);
                svc.check_inertia();
            }
        },
        || {},
    );
}

#[cfg(windows)]
unsafe extern "system" fn layout_unadvise_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    guard::run(
        (),
        || {
            // SAFETY: a timer of this thread.
            unsafe {
                let _ = KillTimer(None, id);
            }
            mark_timer_tls_touched();
            let svc = LAYOUT_UNADVISE_TIMER
                .try_with(|cell| {
                    cell.try_borrow_mut().ok().and_then(|mut slot| {
                        if slot.as_ref().is_some_and(|(timer, _)| *timer == id) {
                            slot.take().map(|(_, svc)| svc)
                        } else {
                            None
                        }
                    })
                })
                .ok()
                .flatten();
            if let Some(svc) = svc {
                svc.layout_unadvise_timer_armed.set(false);
                svc.flush_layout_unadvise();
            }
        },
        || {},
    );
}

#[cfg(windows)]
unsafe extern "system" fn null_focus_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    guard::run(
        (),
        || {
            // SAFETY: a timer of this thread.
            unsafe {
                let _ = KillTimer(None, id);
            }
            mark_timer_tls_touched();
            let svc = NULL_FOCUS_TIMER
                .try_with(|cell| {
                    cell.try_borrow_mut().ok().and_then(|mut slot| {
                        if slot.as_ref().is_some_and(|(timer, _)| *timer == id) {
                            slot.take().map(|(_, svc)| svc)
                        } else {
                            None
                        }
                    })
                })
                .ok()
                .flatten();
            if let Some(svc) = svc {
                svc.null_focus_armed.set(false);
                svc.null_focus_since_ms.set(None);
                svc.flush_null_focus_timeout();
            }
        },
        || {},
    );
}

/// The outermost edit session of this thread is over, on whichever way (`doc::EditSession`): the present timer that fired inside it is set again if something
/// still waits for the taskbar, and a row that it left to the timer gets a message of its own.
#[cfg(windows)]
pub(crate) fn edit_session_over() {
    // Nothing can be there, and the slot has a destructor: not touched before the DLL is marked as staying.
    if !attempted() {
        return;
    }
    guard::run(
        (),
        || {
            let svc = AFTER_SESSION.try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take())).ok().flatten();
            if let Some(svc) = svc.filter(|svc| svc.active.get()) {
                svc.set_timer_for_taskbar();
            }
            post_for_late_row();
        },
        || {},
    );
}

/// The doorbell's window of this thread got its message. No instance in `POLLING`: nobody waits for anything.
#[cfg(windows)]
pub(crate) fn bell_rang() {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    mark_timer_tls_touched();
    let svc = POLLING.try_with(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().map(|(_, svc)| svc.clone()))).ok().flatten();
    if let Some(svc) = svc {
        svc.bell_rang();
    }
}

/// The outermost edit session is over with a row to draw and nothing of ours around it: the App ran it late, when the tick that asked was over, so only the
/// present timer is left to draw the row. Windows brings a timer at its next tick of about 16 ms, often one later still, and a message at once. It is not drawn
/// here, on the stack of the App's own call; the timer stays set, for a thread without the window and for a message that comes at a bad moment.
#[cfg(windows)]
fn post_for_late_row() {
    if poll::frames() == 0 && late_row().is_some() {
        crate::bell::post_draw();
    }
}

/// The instance the present timer is set for, if a row of it is due. Copied out: nothing is borrowed when the caller goes on.
#[cfg(windows)]
fn late_row() -> Option<ComObject<TextService>> {
    mark_timer_tls_touched();
    let svc = PRESENT_TIMER.try_with(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().map(|(_, svc)| svc.clone()))).ok().flatten()?;
    let due = svc.active.get() && svc.presentation.try_borrow().is_ok_and(|p| p.has_due());
    due.then_some(svc)
}

/// The doorbell's window got the message that this thread posted to itself (`post_for_late_row`), or somebody forged it: a row that is due is drawn now and not
/// at the next tick of the present timer. Otherwise nothing happens, the timer stays, and nothing is written down: whoever may post could post without end.
#[cfg(windows)]
pub(crate) fn draw_rang() {
    #[cfg(feature = "timing")]
    let _from = doc::trace::from(timing::session_origin::TIMER);
    if !attempted() || poll::frames() != 0 {
        return;
    }
    let Some(svc) = late_row() else { return };
    if poll::choice_waits(svc.sel_open.get(), queue_status) {
        return;
    }
    // Before the drawing, which may set it again.
    svc.kill_present_timer();
    svc.flush_timed(timing::EV_PRESENT_DIRECT);
}

/// The input of these kinds (`QS_*`) in this thread's queue, for `poll::choice_waits`.
#[cfg(windows)]
fn queue_status(kinds: u32) -> u32 {
    #[cfg(test)]
    if let Some(status) = TEST_QUEUE_STATUS.get() {
        return status;
    }
    use windows::Win32::UI::WindowsAndMessaging::{GetQueueStatus, QUEUE_STATUS_FLAGS};
    // SAFETY: plain query.
    unsafe { GetQueueStatus(QUEUE_STATUS_FLAGS(kinds)) }
}

#[cfg(all(windows, test))]
thread_local! {
    /// The answer of `queue_status` in a test.
    static TEST_QUEUE_STATUS: Cell<Option<u32>> = const { Cell::new(None) };
}

/// What one asynchronous edit session of the poll timer sees of TSF and the pipe (`poll::Port`).
#[cfg(windows)]
struct PollSession<'a> {
    ec: u32,
    svc: &'a TextService_Impl,
    expected_ui_gen: u64,
    t_out: Cell<u64>,
}

#[cfg(windows)]
impl poll::Port for PollSession<'_> {
    fn comp(&self) -> Option<usize> {
        self.svc.comp.borrow().as_ref().map(|c| c.composition.as_raw() as usize)
    }
    fn now_us(&self) -> u64 {
        timing::now_us()
    }
    fn ask(&mut self, acked: u64) -> Asked {
        let ctx = self.svc.comp.borrow().as_ref().map(|c| ctx_id(&c.ctx));
        let asked = match ctx {
            Some(ctx) => client::poll(ctx, acked),
            None => Asked::Idle { pending: false, pred_pending: false },
        };
        self.t_out.set(timing::now_us());
        asked
    }
    fn write(&mut self, out: &Out) -> WriteOutcome {
        let Some(c) = self.svc.comp.borrow().clone() else {
            return WriteOutcome::Failed;
        };
        if !out.core_error && self.svc.set_full_width_ctx(&c.ctx, out.full_width, Some(out.config_gen)) {
            self.svc.langbar_sync_pending.set(true);
        }
        let hl = doc::highlight_span(out);
        let changed = {
            let prev = self.svc.last_preedit.borrow();
            prev.0 != out.preedit || prev.1 != out.cursor_utf16 || prev.2 != hl
        };
        if !changed {
            return WriteOutcome::Unchanged;
        }
        match doc::apply_snapshot(self.ec, &c, self.svc.atoms(), out) {
            Ok(hl_applied) => {
                *self.svc.last_preedit.borrow_mut() = (out.preedit.clone(), out.cursor_utf16, if hl_applied { hl } else { None });
                self.svc.last_unfinished.set((out.unfinished_span_utf16_start, out.unfinished_span_utf16_len));
                self.svc.clear_layout_retry();
                WriteOutcome::Changed
            }
            Err(e) => {
                timing::record(timing::EV_DOC_APPLY_FAILED, timing::doc_apply_site::POLL_REPLACE, e.code().0 as u32 as u64);
                WriteOutcome::Failed
            }
        }
    }
    fn on_snapshot(&mut self, out: &Out) {
        self.svc.page_keys_open.set(keys::page_keys_open(out));
        self.svc.note_window(out);
        let comp_ctx = self.svc.comp.borrow().as_ref().map(|c| c.ctx.clone());
        self.svc.set_sel_state(out.candidate_selected >= 0, comp_ctx.as_ref());
        let action = match comp_ctx {
            Some(ctx) => {
                let ascii_mode = !self.svc.keyboard_open() || self.svc.is_ascii_mode(&ctx);
                capture_action(self.ec, &ctx, &self.svc.comp, &self.svc.last_anchor, out, self.t_out.get(), false, ascii_mode)
            }
            None => poll::row_action_for(out, None),
        };
        self.svc.schedule_poll_action(self.expected_ui_gen, action);
    }
    fn on_idle(&mut self, pred_pending: bool) {
        if !pred_pending && cand::is_waiting() {
            self.svc.schedule_poll_action(self.expected_ui_gen, RowAction::Hide);
        }
    }
    /// docs/spec/windows-tip.md §5.6, first row: the composition ends here (underline off, the text stays) and the connection closes, so the host drops its side too.
    fn give_up(&mut self) {
        let open = self.svc.comp.borrow_mut().take();
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_anchor_cache();
        self.svc.clear_layout_retry();
        self.svc.clear_cand_suspend_in_session();
        if let Some(c) = open {
            let _ = doc::end_composition(self.ec, &c);
        }
        client::close();
        self.svc.page_keys_open.set(false);
        self.svc.set_sel_state(false, None);
        self.svc.last_char_kind.set(LastCharKind::Unknown);
        self.svc.invalidate_presentation();
        self.svc.kill_inertia_timer();
        if let Ok(mut pr) = self.svc.presentation.try_borrow_mut() {
            pr.clear_inertia();
        }
        cand::hide_later();
        self.svc.schedule_layout_unadvise();
    }
    fn record(&mut self, event: u32, a: u64, b: u64) {
        timing::record(event, a, b);
    }
}

#[cfg(windows)]
impl TextService {
    pub fn new() -> Self {
        crate::dll::OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self {
            tid: Cell::new(0),
            thread_mgr: RefCell::new(None),
            active: Cell::new(false),
            was_activated: Cell::new(false),
            secure_mode: Cell::new(false),
            uiless_thread: Cell::new(false),
            host_draws_ui: Cell::new(false),
            key_sink_on: Cell::new(false),
            simplified_key_preserved: Cell::new(false),
            simplified_key_up_preserved: Cell::new(false),
            simplified_hotkey_held: Cell::new(None),
            keypad_key_preserved: Cell::new(false),
            keypad_key_up_preserved: Cell::new(false),
            keypad_hotkey_held: Cell::new(None),
            keypad_eat_close_vk: Cell::new(None),
            eat_repeats_of: Cell::new(None),
            mgr_cookie: Cell::new(None),
            focus_cookie: Cell::new(None),
            openclose_source: RefCell::new(None),
            openclose_cookie: Cell::new(None),
            reconciling_openclose: Cell::new(false),
            last_openclose: Cell::new(true),
            reopen_due: Cell::new(false),
            in_openclose_change: Cell::new(false),
            atom: Cell::new(0),
            atom_active: Cell::new(0),
            comp: RefCell::new(None),
            last_preedit: RefCell::new((Vec::new(), 0, None)),
            last_unfinished: Cell::new((0, 0)),
            window_scheme: Cell::new(None),
            typed_ahead: RefCell::new(TypedAhead::new()),
            page_keys_open: Cell::new(false),
            sel_open: Cell::new(false),
            sel_ctx: RefCell::new(None),
            seen_dims: RefCell::new(Vec::new()),
            ascii_dims: RefCell::new(Vec::new()),
            full_width_ctxs: RefCell::new(FullWidthTracker::new()),
            last_focus_dim: RefCell::new(None),
            last_field_sensitive: Cell::new(false),
            last_field_blocks_cand: Cell::new(false),
            cand_suspend: RefCell::new(CandSuspendState::None),
            langbar: RefCell::new(None),
            langbar_sync_pending: Cell::new(false),
            pending_fw_hint: RefCell::new(None),
            idle_fw_claimed: Cell::new(None),
            shift_tap: RefCell::new(ShiftTap::default()),
            idle_hint: RefCell::new(IdleModeHintTracker::default()),
            last_char_kind: Cell::new(LastCharKind::Unknown),
            poller: RefCell::new(Poller::default()),
            presentation: RefCell::new(Presentation::default()),
            row_queued_us: Cell::new(0),
            pending_ctx: RefCell::new(None),
            last_anchor: RefCell::new(CompAnchorCache::default()),
            layout_source: RefCell::new(None),
            layout_cookie: Cell::new(None),
            layout_ctx_key: Cell::new(None),
            layout_doc_mgr_key: Cell::new(None),
            layout_destroy_pending: Cell::new(false),
            layout_retry_seq: Cell::new(0),
            layout_retry: RefCell::new(None),
            thread_unfocused: Cell::new(false),
            unattributed_close: Cell::new(false),
            null_focus_since_ms: Cell::new(None),
            poll_timer_armed: Cell::new(false),
            present_timer_armed: Cell::new(false),
            inertia_timer_armed: Cell::new(false),
            layout_unadvise_timer_armed: Cell::new(false),
            null_focus_armed: Cell::new(false),
            #[cfg(feature = "timing")]
            focus_docs: RefCell::new(timing::DocNumbers::default()),
            #[cfg(feature = "timing")]
            edit_probe: RefCell::new(None),
            #[cfg(test)]
            drop_flag: RefCell::new(None),
        }
    }

    fn set_pending_ctx(&self, ctx: &ITfContext) {
        let _old_ctx = self.pending_ctx.try_borrow_mut().ok().and_then(|mut c| c.replace(ctx.clone()));
    }

    fn clear_pending_ctx(&self) {
        let _old_ctx = self.pending_ctx.try_borrow_mut().ok().and_then(|mut c| c.take());
    }

    /// Atomically updates `sel_open` and `sel_ctx`: tracks `ctx` iff `sel_open && comp.is_none()`.
    /// Uses `try_borrow_mut()` and drops any replaced `ITfContext` strictly outside the `RefCell` borrow
    /// so panic unwind or COM `Release` re-entrancy cannot double-borrow `sel_ctx` (SEC-SM-03).
    fn set_sel_state(&self, sel_open: bool, ctx: Option<&ITfContext>) {
        self.sel_open.set(sel_open);
        if !sel_open {
            self.window_scheme.set(None);
        }
        let next = if sel_open && self.comp.try_borrow().ok().is_some_and(|c| c.is_none()) {
            ctx.cloned()
        } else {
            None
        };
        let prev = self
            .sel_ctx
            .try_borrow_mut()
            .ok()
            .and_then(|mut slot| std::mem::replace(&mut *slot, next));
        drop(prev);
    }

    /// Takes `sel_ctx` out of its `RefCell` without holding the borrow when the caller drops the COM pointer.
    fn take_sel_ctx(&self) -> Option<ITfContext> {
        self.sel_ctx.try_borrow_mut().ok().and_then(|mut slot| slot.take())
    }

    /// Disarms `NULL_FOCUS_TIMER` without touching TLS when not armed; returns whether it was armed.
    fn cancel_null_focus_timer(&self) -> bool {
        if !self.null_focus_armed.replace(false) {
            return false;
        }
        mark_timer_tls_touched();
        let _ = NULL_FOCUS_TIMER.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some((id, _)) = slot.take() {
                    // SAFETY: a thread timer set by this thread.
                    unsafe {
                        let _ = KillTimer(None, id);
                    }
                }
            }
        });
        true
    }

    /// Cancels `NULL_FOCUS_TIMER` AND clears `null_focus_since_ms`.
    fn clear_null_focus_defer(&self) {
        let _ = self.cancel_null_focus_timer();
        self.null_focus_since_ms.set(None);
    }

    fn clear_anchor_cache(&self) {
        if let Ok(mut c) = self.last_anchor.try_borrow_mut() {
            c.clear();
        }
    }

    fn next_layout_retry_req_id(&self) -> u64 {
        let next = self.layout_retry_seq.get().wrapping_add(1);
        let id = if next == 0 { 1 } else { next };
        self.layout_retry_seq.set(id);
        id
    }

    /// Every answer and every snapshot that is applied, one by one: the settings may have changed between two of them.
    fn note_window(&self, out: &Out) {
        if !out.core_error {
            self.window_scheme.set(keys::window_scheme(self.window_scheme.get(), out, client::last_config()));
        }
    }

    fn record_last_preedit(&self, out: &Out, hl_applied: bool) {
        self.note_window(out);
        if out.preedit.is_empty() && out.candidate_selected < 0 {
            *self.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        } else {
            let hl = if hl_applied { doc::highlight_span(out) } else { None };
            *self.last_preedit.borrow_mut() = (out.preedit.clone(), out.cursor_utf16, hl);
            self.last_unfinished.set((out.unfinished_span_utf16_start, out.unfinished_span_utf16_len));
        }
    }

    /// The unfinished Zhuyin syllable of the text on the screen, if there is one.
    fn unfinished_span(&self) -> Option<std::ops::Range<usize>> {
        let (start, len) = self.last_unfinished.get();
        let (start, end) = (start as usize, start as usize + len as usize);
        (len > 0 && end <= self.last_preedit.borrow().0.len()).then_some(start..end)
    }

    fn clear_typed_ahead(&self) {
        if let Ok(mut q) = self.typed_ahead.try_borrow_mut() {
            q.clear();
        }
    }

    fn clear_layout_retry(&self) {
        if let Ok(mut slot) = self.layout_retry.try_borrow_mut() {
            let _old = slot.take();
        }
    }

    /// Unconditionally zeroes and drops `cand_suspend` strictly outside the `RefCell` borrow (zero `present_ui`).
    fn clear_cand_suspend(&self) {
        let old = self
            .cand_suspend
            .try_borrow_mut()
            .ok()
            .map(|mut slot| std::mem::replace(&mut *slot, CandSuspendState::None));
        drop(old);
    }

    /// Edit-session-safe variant: immediately zeroes UTF-16 candidate buffers before dropping outside the borrow.
    fn clear_cand_suspend_in_session(&self) {
        let mut old = self
            .cand_suspend
            .try_borrow_mut()
            .ok()
            .map(|mut slot| std::mem::replace(&mut *slot, CandSuspendState::None));
        if let Some(CandSuspendState::Active(ref mut show) | CandSuspendState::Suspended(ref mut show)) = old {
            show.clear_and_zero_items();
        }
        drop(old);
    }

    fn set_cand_suspend(&self, next: CandSuspendState<cand::Show>) {
        let old = self
            .cand_suspend
            .try_borrow_mut()
            .ok()
            .map(|mut slot| std::mem::replace(&mut *slot, next));
        drop(old);
    }

    fn take_suspended_cand(&self) -> Option<cand::Show> {
        self.cand_suspend.try_borrow_mut().ok().and_then(|mut slot| slot.take_suspended())
    }

    fn take_active_cand(&self) -> Option<cand::Show> {
        self.cand_suspend.try_borrow_mut().ok().and_then(|mut slot| slot.take_active())
    }

    fn is_suspended_cand(&self) -> bool {
        self.cand_suspend.try_borrow().ok().is_some_and(|slot| slot.is_suspended())
    }

    /// True iff `cand::Show` should be retained in `CandSuspendState::Active` for Flypy/Pinyin keypad suspension.
    fn retain_for_keypad(&self) -> bool {
        self.comp.try_borrow().ok().is_some_and(|c| c.is_some())
            && self.sel_open.get()
            && client::config().is_some_and(|c| matches!(c.layout, 2 | 3))
    }

    /// Moves a finished/exhausted `LayoutRetry`'s `cand::Show` into `CandSuspendState::Active` when
    /// `retain_for_keypad && cand::is_shown() && !keypad::is_open()`, instead of discarding it (§2.2).
    fn handoff_retry_show_to_active(&self, mut show: cand::Show) {
        if self.retain_for_keypad() && cand::is_shown() && !keypad::is_open() {
            show.needs_layout_retry = false;
            self.set_cand_suspend(CandSuspendState::Active(show));
        } else {
            drop(show);
        }
    }

    fn compute_doc_edit_plan(&self, ctx: &ITfContext, out: &Out) -> crate::layout_retry::DocEditPlan {
        let comp = self.comp.borrow();
        let had_existing_comp = comp.is_some();
        let same_ctx = comp.as_ref().is_some_and(|c| same_com_identity(&c.ctx, ctx));
        drop(comp);
        let has_commit = !out.commit.is_empty();
        let next_hl = doc::highlight_span(out);
        let prev = self.last_preedit.borrow();
        crate::layout_retry::plan_preedit_edit(
            had_existing_comp,
            same_ctx,
            has_commit,
            (&prev.0, prev.1, prev.2),
            (&out.preedit, out.cursor_utf16, next_hl),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_doc(
        &self,
        ec: u32,
        ctx: &ITfContext,
        sink: &ITfCompositionSink,
        atoms: doc::Atoms,
        out: &Out,
        spacing_on: bool,
        last_kind: &mut LastCharKind,
    ) -> std::result::Result<bool, ApplyError> {
        if !out.commit.is_empty() || out.preedit.is_empty() {
            self.clear_anchor_cache();
        }
        let plan = self.compute_doc_edit_plan(ctx, out);
        doc::apply(ec, ctx, &self.comp, sink, atoms, out, plan, spacing_on, last_kind)
    }

    fn doc_mgr_for(&self, ctx: &ITfContext) -> Option<ITfDocumentMgr> {
        // SAFETY: live interface.
        unsafe { ctx.GetDocumentMgr() }.ok().or_else(|| {
            let mgr = self.thread_mgr.borrow().clone()?;
            // SAFETY: live interface; `thread_mgr` borrow dropped before COM call.
            unsafe { mgr.GetFocus() }.ok()
        })
    }

    fn is_ascii_dim(&self, dim: &ITfDocumentMgr) -> bool {
        self.ascii_dims.borrow().iter().any(|x| same_com_identity(x, dim))
    }

    /// Something is marked on the screen, and the hint below it says that Enter adds it.
    fn text_is_marked(&self) -> bool {
        self.comp.borrow().is_some() && client::marked()
    }

    /// With keys in flight, Esc gives them up and the composition with them, unless it may be there to take a mark back (docs/spec/windows-tip.md §5.4).
    fn esc_gives_up(&self) -> bool {
        client::has_pending_key() && !client::may_be_marked(self.comp.borrow().is_some())
    }

    /// The auto-repeat of the key that is watched (`eat_repeats_of`); any other key but Shift, which returns before this, ends the watch.
    fn eats_repeat(&self, vk: u32, is_repeat: bool, test: bool) -> bool {
        let (eat, down) = eat_repeat(self.eat_repeats_of.get(), vk, is_repeat, test);
        self.eat_repeats_of.set(down);
        eat
    }

    /// Per-document English mode toggled via the taskbar button.
    fn is_ascii_mode(&self, ctx: &ITfContext) -> bool {
        let Some(dim) = self.doc_mgr_for(ctx) else {
            return false;
        };
        self.is_ascii_dim(&dim)
    }

    /// The mode a key typed in `ctx` is in.
    fn effective_ascii(&self, ctx: &ITfContext) -> bool {
        !self.keyboard_open() || self.is_ascii_mode(ctx)
    }

    /// Synchronizes `full_width_ctxs` against `(client::conn_gen(), client::config())`, dropping any
    /// cleared COM entries strictly outside the `RefCell` borrow (`SEC-02`, `SEC-05`).
    fn sync_full_width_generations(&self) -> bool {
        let conn_gen = client::conn_gen();
        let live_cfg = client::config();
        let removed = self.full_width_ctxs.borrow_mut().sync_generations(conn_gen, live_cfg);
        let cleared = !removed.is_empty();
        drop(removed);
        cleared
    }

    /// Zero-IPC pre-gate for idle English full-width (`!open` / `ascii_mode && !composing`) and taskbar
    /// `toggle_full_width_from_langbar` (`SEC-01`).
    fn idle_english_fw_pre_gate(&self, ctx: &ITfContext) -> bool {
        if !appinfo::process_info().is_some_and(|i| !i.privacy_blocked) {
            return false;
        }
        // SAFETY: live `ITfContext`; read-only TSF view/window query (zero `SendMessage`, zero `RefCell` borrows).
        let edit_kind = unsafe { crate::privacy_gate::classify_context_edit(ctx) };
        idle_english_fw_pre_gate_ok(true, edit_kind)
    }

    /// Returns whether `ctx` (matched by COM identity) is currently full-width under a live
    /// `key_scheme == 1 && layout <= 1` connection (`SEC-02`, `SEC-05`).
    fn is_full_width_ctx(&self, ctx: &ITfContext) -> bool {
        let _ = self.sync_full_width_generations();
        self.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, ctx))
    }

    /// Records `on` for `ctx` (matched by COM identity), enforcing `key_scheme == 1 && layout <= 1`
    /// and matching `out_config_gen` against `live_cfg.config_gen` so an `Out` computed under a superseded
    /// generation is never stored as active under the new generation. Queues any FIFO-evicted oldest context
    /// for host cleanup without performing pipe I/O inside `DoEditSession`, and drops evicted/removed COM refs
    /// strictly outside the `RefCell` borrow (`SEC-02`, `SEC-05`).
    fn set_full_width_ctx(&self, ctx: &ITfContext, on: bool, out_config_gen: Option<u64>) -> bool {
        let dim = if on { self.doc_mgr_for(ctx) } else { None };
        let id = ctx_id(ctx);
        let conn_gen = client::conn_gen();
        let live_cfg = client::config();
        let allowed = live_cfg.is_some_and(|c| {
            c.key_scheme == 1 && c.layout <= 1 && out_config_gen.is_none_or(|g| g == c.config_gen)
        });
        let eff = on && allowed;
        let (cleared_entries, changed, removed) = {
            let mut tracker = self.full_width_ctxs.borrow_mut();
            let cleared_entries = tracker.sync_generations(conn_gen, live_cfg);
            let (changed, removed) = tracker.set(
                eff,
                |e| same_com_identity(&e.ctx, ctx),
                || FwCtxEntry { ctx: ctx.clone(), dim, ctx_id: id },
            );
            (cleared_entries, changed, removed)
        };
        if eff {
            client::unqueue_full_width_clear(id);
            for e in &removed {
                client::queue_full_width_clear(e.ctx_id);
            }
        }
        let cleared = !cleared_entries.is_empty();
        drop(cleared_entries);
        drop(removed);
        cleared || changed
    }

    /// Removes tracked full-width entries belonging to `doc` on `OnUninitDocumentMgr` and clears
    /// each removed `ctx_id` on the host if connected (zero `RefCell` borrows held across IPC or COM drop; `SEC-02`).
    fn clear_full_width_for_doc(&self, d: &ITfDocumentMgr) -> bool {
        let removed = self
            .full_width_ctxs
            .borrow_mut()
            .drain_matching(|e| e.dim.as_ref().is_some_and(|ed| same_com_identity(ed, d)));
        let had = !removed.is_empty();
        for e in &removed {
            client::set_full_width_if_connected(e.ctx_id, false);
        }
        drop(removed);
        had
    }

    /// Removes tracked full-width entries matching `ctx` on `OnPopContext` and clears host state if connected (`SEC-02`).
    fn clear_full_width_for_ctx(&self, ctx: &ITfContext) -> bool {
        let removed = self
            .full_width_ctxs
            .borrow_mut()
            .drain_matching(|e| same_com_identity(&e.ctx, ctx));
        let had = !removed.is_empty();
        for e in &removed {
            client::set_full_width_if_connected(e.ctx_id, false);
        }
        drop(removed);
        had
    }

    /// Whether this thread's keyboard is open, for everything that asks what mode the document is in.
    fn keyboard_open(&self) -> bool {
        self.reopen_due.get() || self.openclose_reads_open()
    }

    /// What `OPENCLOSE` reads (default: open when the compartment is empty).
    fn openclose_reads_open(&self) -> bool {
        self.thread_mgr.borrow().as_ref().and_then(|m| m.cast::<ITfCompartmentMgr>().ok()).and_then(|cm| flag(&cm, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)).unwrap_or(true)
    }
}

/// `Drop` runs inside `Release`: it only frees (the COM fields drop by themselves).
#[cfg(windows)]
impl Drop for TextService {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.langbar.try_borrow_mut() {
            if let Some(btn) = slot.take() {
                btn.detach();
            }
        }
        #[cfg(test)]
        if let Ok(mut f) = self.drop_flag.try_borrow_mut() {
            if let Some(flag) = f.take() {
                flag.set(true);
            }
        }
        crate::dll::OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The context as this connection names it to the host: its pointer value. The host pairs it with the connection (docs/spec/windows-tip.md
/// §5.3), so it needs no thread id and means nothing on any other connection.
#[cfg(windows)]
fn ctx_id(ctx: &ITfContext) -> u64 {
    ctx.as_raw() as usize as u64
}

/// Canonical COM identity integer key via `QueryInterface(IID_IUnknown)` (falls back to raw pointer if QI fails).
#[cfg(windows)]
pub(crate) fn com_identity_key<T: Interface>(obj: &T) -> usize {
    obj.cast::<IUnknown>()
        .map(|u| u.as_raw() as usize)
        .unwrap_or_else(|_| obj.as_raw() as usize)
}

/// Canonical COM object identity comparison via `QueryInterface(IID_IUnknown)` (falls back to raw pointer if QI fails).
#[cfg(windows)]
pub(crate) fn same_com_identity<T: Interface>(a: &T, b: &T) -> bool {
    com_identity_key(a) == com_identity_key(b)
}

/// Ends a composition the host no longer backs: in this edit session when it lives in `ctx`, else in its own context later.
#[cfg(windows)]
fn end_stale(ec: u32, ctx: &ITfContext, tid: u32, c: Comp) {
    if same_com_identity(&c.ctx, ctx) {
        let _ = doc::end_composition(ec, &c);
    } else {
        doc::end_composition_later(tid, c);
    }
}

/// `GetKeyState` high bit: down.
#[cfg(windows)]
fn down(vk: i32) -> bool {
    // SAFETY: plain query.
    unsafe { GetKeyState(vk) < 0 }
}

#[cfg(windows)]
fn read_mods() -> Mods {
    // SAFETY: plain query; the low bit of VK_CAPITAL is the toggle.
    let caps = unsafe { GetKeyState(0x14) } & 1 != 0;
    Mods { shift: down(0x10), ctrl: down(0x11), alt: down(0x12), win: down(0x5B) || down(0x5C), caps }
}

/// Whether the keyboard is on another thread right now, read from the foreground queue itself. `OnKillThreadFocus`
/// arrives about 100 ms after the window lost the focus, so `thread_unfocused` alone still says "focused" in between.
#[cfg(all(windows, not(test)))]
fn keyboard_elsewhere_now() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};
    let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // SAFETY: `gui` is a sized out structure; thread id 0 asks for the foreground thread. The two ids are plain queries.
    unsafe {
        if GetGUIThreadInfo(0, &mut gui).is_err() {
            return false;
        }
        let receiver = if gui.hwndFocus.is_invalid() { gui.hwndActive } else { gui.hwndFocus };
        let tid = if receiver.is_invalid() { 0 } else { GetWindowThreadProcessId(receiver, None) };
        keyboard_is_elsewhere((tid != 0).then_some(tid), GetCurrentThreadId())
    }
}

/// The test process never owns the foreground: the tests say where the keyboard is.
#[cfg(all(windows, test))]
fn keyboard_elsewhere_now() -> bool {
    TEST_KEYBOARD_ELSEWHERE.with(Cell::get)
}

/// Whether `vk` is down as far as this thread's messages say.
#[cfg(all(windows, not(test)))]
fn key_still_down(vk: u32) -> bool {
    down(vk as i32)
}

/// No key is pressed in the test process: the tests say what is.
#[cfg(all(windows, test))]
fn key_still_down(vk: u32) -> bool {
    TEST_KEY_DOWN.with(Cell::get) == Some(vk)
}

#[cfg(all(windows, test))]
thread_local! {
    static TEST_KEYBOARD_ELSEWHERE: Cell<bool> = const { Cell::new(false) };
    static TEST_KEY_DOWN: Cell<Option<u32>> = const { Cell::new(None) };
}

/// A compartment holding a non-zero number.
#[cfg(windows)]
fn flag(mgr: &ITfCompartmentMgr, guid: &GUID) -> Option<bool> {
    // SAFETY: live interfaces.
    let v: VARIANT = unsafe { mgr.GetCompartment(guid).ok()?.GetValue().ok()? };
    i32::try_from(&v).ok().map(|n| n != 0)
}

/// Popup content presented by `Presentation<PopupShow>`: either a candidate/prediction window or the compact
/// hint bar (`cand::Hint`).
#[cfg(windows)]
enum PopupShow {
    Cand(cand::Show),
    Hint(cand::HintShow),
}

#[cfg(windows)]
struct Outcome {
    /// The host answered with an `Out`.
    ran: bool,
    /// A keypad symbol went into the document or the composition, or may have: an edit that fails can leave its text behind.
    inserted: bool,
    eaten: bool,
    /// `out.candidate_vertical == 1 && out.candidate_selected >= 0`.
    page_keys_open: bool,
    /// `out.candidate_selected >= 0`.
    sel_open: bool,
    /// Unified presentation action captured inside the edit session (`Cand`, `Hint`, `KeepWaitingOrHide`, or `Hide`).
    action: RowAction<PopupShow>,
    /// Mode hint target captured inside the edit session (used by `SetAscii`).
    mode_hint: Option<modehint::HintTarget>,
    /// True when full-width membership changed on this key (`Key` reply synced `full_width_ctxs`).
    fw_changed: bool,
    /// Full-width toggle hint `(target, full_width)` captured strictly via `modehint::capture_from_context`.
    fw_hint: Option<(modehint::HintTarget, bool)>,
    /// True when `SetAscii` received `Reply::Pass` (ends composition, `cand_closed()`, `poll_ended()`).
    pass: bool,
    /// The answer carried the rerank pending flag, and when it arrived (µs).
    pending: bool,
    /// The answer carried the prediction pending flag.
    pred_pending: bool,
    /// `core_error && !took_over` (`rc == 2`): leave document, flags and open UI unchanged while keeping poll alive.
    keep_ui: bool,
    /// Entered `PendingKey` recovery mode on 0-byte `ERR_TIMEOUT` (composing or idle first key).
    entered_pending: bool,
    /// `K+1` arrived while keys were in flight and was eaten; some of them still are. `keep_ui`: no answer was applied on the way.
    still_pending: bool,
    /// With `still_pending`: `K+1` was sent behind them.
    pipelined: bool,
    /// Emit `EV_KEY` for this key's own host exchange after UI update.
    emit_ev_key: bool,
    /// True when `privacy.blocks_hint()` aborted a keypad insertion inside `SYNC_WRITE` (post-session close & teardown).
    privacy_blocked: bool,
    /// True when `cand_suspend` must be cleared outside `SYNC_WRITE` (`took_over`, `apply_doc Err`, or `preedit.is_empty()`).
    clear_suspend: bool,
    t_out: u64,
}

/// `K+1` was eaten with keys still in flight. `applied`: the last answer applied on the way.
#[cfg(windows)]
fn still_pending_outcome(applied: Option<KeyApplied<PopupShow>>, pipelined: bool) -> Outcome {
    let base = Outcome { eaten: true, still_pending: true, pipelined, ..Default::default() };
    match applied {
        Some(a) => Outcome { page_keys_open: a.page_keys_open, sel_open: a.sel_open, action: a.action, ..base },
        None => Outcome { keep_ui: true, ..base },
    }
}

#[cfg(windows)]
impl Default for Outcome {
    fn default() -> Self {
        Self {
            ran: false,
            inserted: false,
            eaten: false,
            page_keys_open: false,
            sel_open: false,
            action: RowAction::Hide,
            mode_hint: None,
            fw_changed: false,
            fw_hint: None,
            pass: false,
            pending: false,
            pred_pending: false,
            keep_ui: false,
            entered_pending: false,
            still_pending: false,
            pipelined: false,
            emit_ev_key: false,
            privacy_blocked: false,
            clear_suspend: false,
            t_out: 0,
        }
    }
}

/// Whether the context takes input (not disabled, not an empty context).
#[cfg(windows)]
fn context_usable(ctx: &ITfContext) -> bool {
    match ctx.cast::<ITfCompartmentMgr>() {
        Ok(cm) => flag(&cm, &GUID_COMPARTMENT_KEYBOARD_DISABLED) != Some(true) && flag(&cm, &GUID_COMPARTMENT_EMPTYCONTEXT) != Some(true),
        Err(_) => true,
    }
}

#[cfg(windows)]
struct RealPendingKeyPort<'a> {
    svc: &'a TextService,
    ec: u32,
    ctx: &'a ITfContext,
    tid: u32,
    me: u64,
    atoms: doc::Atoms,
    sink: &'a ITfCompositionSink,
    spacing_on: bool,
    suppress_cand: Cell<bool>,
    privacy_sampled: Cell<bool>,
    last_hl_applied: Cell<bool>,
    /// The key at hand is the auto-repeat of one that is held down.
    is_repeat: bool,
}

#[cfg(windows)]
impl<'a> RealPendingKeyPort<'a> {
    fn new(svc: &'a TextService, ec: u32, ctx: &'a ITfContext, tid: u32, me: u64, atoms: doc::Atoms, sink: &'a ITfCompositionSink, spacing_on: bool) -> Self {
        Self {
            svc,
            ec,
            ctx,
            tid,
            me,
            atoms,
            sink,
            spacing_on,
            suppress_cand: Cell::new(false),
            privacy_sampled: Cell::new(false),
            last_hl_applied: Cell::new(true),
            is_repeat: false,
        }
    }

    fn sample_privacy_once(&self) -> crate::privacy_gate::ScopeVerdict {
        let comp_range = self.svc.comp.borrow().as_ref().and_then(|c| {
            if c.ctx.as_raw() != self.ctx.as_raw() {
                return None;
            }
            // SAFETY: live composition verified to belong to `self.ctx` in `self.ec`.
            unsafe { c.composition.GetRange().ok() }
        });
        // SAFETY: `self.ec` is the active edit session cookie for `self.ctx`.
        let privacy = unsafe { crate::privacy_gate::sample_context(self.ec, self.ctx, comp_range.as_ref()) };
        self.svc.last_field_sensitive.set(!privacy.allow_learning);
        self.svc.last_field_blocks_cand.set(privacy.blocks_hint());
        self.suppress_cand.set(privacy.suppress_cand);
        self.privacy_sampled.set(true);
        privacy
    }
}

/// How `settle_clipboard_chord` ended.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardSettled {
    /// The app can have the key.
    Yes,
    /// The answers in front of it have not come.
    StillPending,
    /// The app refused the edit session.
    Refused,
}

#[cfg(windows)]
impl PendingKeySessionPort<PopupShow> for RealPendingKeyPort<'_> {
    fn comp_ascii(&self) -> bool {
        self.svc.comp.borrow().as_ref().is_some_and(|c| c.ascii.get())
    }
    fn set_comp_ascii(&mut self, ascii: bool) {
        if let Some(c) = self.svc.comp.borrow().as_ref() {
            c.ascii.set(ascii);
        }
    }
    fn ascii_wanted(&self) -> bool {
        self.svc.effective_ascii(self.ctx)
    }
    fn send_set_ascii(&mut self, ascii: bool) -> Reply {
        client::set_ascii(self.me, ascii)
    }
    fn unfinished_len(&self) -> u32 {
        self.svc.unfinished_span().map_or(0, |s| s.len() as u32)
    }
    fn end_comp_without_unfinished(&mut self) {
        let here = self.svc.comp.borrow().as_ref().is_some_and(|c| same_com_identity(&c.ctx, self.ctx));
        let Some(unfinished) = self.svc.unfinished_span().filter(|_| here) else {
            return self.end_stale_comp();
        };
        let mut out = empty_out();
        out.commit = self.svc.last_preedit.borrow().0.clone();
        out.commit.drain(unfinished);
        let mut kind = self.svc.last_char_kind.get();
        let done = self.svc.apply_doc(self.ec, self.ctx, self.sink, self.atoms, &out, false, &mut kind);
        out.wipe();
        if done.is_err() {
            self.end_comp_on_apply_err();
        }
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_layout_retry();
    }
    fn with_ahead<R>(&mut self, f: impl FnOnce(&mut TypedAhead) -> R) -> R {
        f(&mut self.svc.typed_ahead.borrow_mut())
    }
    fn set_pending_ctx(&mut self) {
        self.svc.set_pending_ctx(self.ctx);
    }
    fn clear_pending_ctx(&mut self) {
        self.svc.clear_pending_ctx();
    }
    fn field_refuses_text(&mut self) -> bool {
        !self.svc.active.get() || !context_usable(self.ctx) || self.sample_privacy_once().suppress_cand
    }
    fn has_comp(&self) -> bool {
        self.svc.comp.borrow().is_some()
    }
    fn live_page_keys_open(&self) -> bool {
        self.svc.page_keys_open.get()
    }
    fn live_sel_open(&self) -> bool {
        self.svc.sel_open.get()
    }
    fn live_letters_pick(&self) -> bool {
        client::letters_pick()
    }
    fn live_marked(&self) -> bool {
        client::marked()
    }
    fn reset_last_char_kind(&mut self) {
        self.svc.last_char_kind.set(LastCharKind::Unknown);
    }
    fn end_stale_comp(&mut self) {
        let stale = self.svc.comp.borrow_mut().take();
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_anchor_cache();
        self.svc.clear_layout_retry();
        if let Some(s) = stale {
            end_stale(self.ec, self.ctx, self.tid, s);
        }
    }
    fn end_comp_on_apply_err(&mut self) {
        let open = self.svc.comp.borrow_mut().take();
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_anchor_cache();
        self.svc.clear_layout_retry();
        self.svc.clear_cand_suspend_in_session();
        if let Some(c) = open {
            let _ = doc::end_composition(self.ec, &c);
        }
    }
    fn release_host(&mut self) {
        client::release(self.me);
    }
    fn doc_apply(&mut self, out: &Out) -> std::result::Result<(), ApplyError> {
        if !out.core_error {
            let fw_before = self.svc.is_full_width_ctx(self.ctx);
            let fw_changed = self.svc.set_full_width_ctx(self.ctx, out.full_width, Some(out.config_gen));
            let adopted_fw = full_width_out_adopted(client::config(), out.config_gen, out.full_width);
            if fw_changed || adopted_fw.is_some_and(|fw| fw != fw_before) {
                self.svc.langbar_sync_pending.set(true);
            }
            if let Some(fw) = adopted_fw.filter(|&fw| fw != fw_before) {
                let privacy = self.sample_privacy_once();
                if !privacy.blocks_hint() {
                    let hint_comp = self.svc.comp.borrow().clone();
                    if let Some(target) = modehint::capture_from_context(self.ec, self.ctx, hint_comp.as_ref().map(|c| &c.composition)) {
                        if let Ok(mut slot) = self.svc.pending_fw_hint.try_borrow_mut() {
                            *slot = Some((target, fw, ctx_id(self.ctx), client::conn_gen(), out.config_gen));
                        }
                    }
                }
            }
        }
        let mut kind = self.svc.last_char_kind.get();
        match self.svc.apply_doc(self.ec, self.ctx, self.sink, self.atoms, out, self.spacing_on, &mut kind) {
            Ok(hl_applied) => {
                self.svc.last_char_kind.set(kind);
                self.last_hl_applied.set(hl_applied);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
    fn doc_apply_empty_escape(&mut self) -> bool {
        let mut kind = self.svc.last_char_kind.get();
        let ok = self.svc.apply_doc(self.ec, self.ctx, self.sink, self.atoms, &empty_out(), false, &mut kind).is_ok();
        if !ok {
            self.end_stale_comp();
        }
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        ok
    }
    fn insert_passthrough_ascii(&mut self, ch: char, vk: u32, mods: Mods) -> bool {
        let mut kind = self.svc.last_char_kind.get();
        let res = if self.spacing_on && kind == LastCharKind::Han && cjk_spacing::strict_ascii_alnum(vk, mods).is_some() {
            doc::insert_spaced_ascii(self.ec, self.ctx, ch, &mut kind)
        } else {
            let r = doc::insert_plain_ascii(self.ec, self.ctx, ch);
            if r.is_ok() {
                kind = cjk_spacing::passthrough_next_kind(vk, mods);
            }
            r
        };
        if res.is_ok() {
            self.svc.last_char_kind.set(kind);
            true
        } else {
            self.svc.last_char_kind.set(LastCharKind::Unknown);
            false
        }
    }
    fn full_width(&self) -> bool {
        self.svc.is_full_width_ctx(self.ctx)
    }
    /// As `key_down_idle_english_fw` inserts it, in the session at hand.
    fn insert_idle_full_width(&mut self, full: char, half: char) -> bool {
        let allowed = self.svc.idle_english_fw_pre_gate(self.ctx);
        let mut kind = self.svc.last_char_kind.get();
        match doc::insert_idle_english_fw_char(self.ec, self.ctx, if allowed { full } else { half }, half, &mut kind) {
            Ok(blocked) => {
                self.svc.last_char_kind.set(kind);
                if blocked || !allowed {
                    // A field that has become a password field or cannot be read: half width from now on. The host hears of it outside the session.
                    let _ = self.svc.set_full_width_ctx(self.ctx, false, None);
                    client::queue_full_width_clear(self.me);
                    self.svc.langbar_sync_pending.set(true);
                }
                true
            }
            Err(_) => {
                self.svc.last_char_kind.set(LastCharKind::Unknown);
                false
            }
        }
    }
    fn note_unhandled_passthrough(&mut self, vk: u32, mods: Mods) {
        self.svc.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
    }
    fn update_last_preedit(&mut self, out: &Out) {
        self.svc.record_last_preedit(out, self.last_hl_applied.get());
    }
    fn capture_ui_action(&mut self, out: &Out, t_out: u64) -> RowAction<PopupShow> {
        if !self.privacy_sampled.get() {
            let _ = self.sample_privacy_once();
        }
        let ascii_mode = !self.svc.keyboard_open() || self.svc.is_ascii_mode(self.ctx);
        capture_action(self.ec, self.ctx, &self.svc.comp, &self.svc.last_anchor, out, t_out, self.suppress_cand.get(), ascii_mode)
    }
    fn action_has_cand(&self, action: &RowAction<PopupShow>) -> bool {
        matches!(action, RowAction::Replace(Some(PopupShow::Cand(_))))
    }
    fn now_us(&self) -> u64 {
        timing::now_us()
    }
    fn record_timing(&mut self, event: u32, a: u64, b: u64) {
        timing::record(event, a, b);
    }
    fn now_ms(&self) -> u64 {
        client::now_ms()
    }
    fn eat_repeats_of(&mut self, vk: u32) {
        if key_still_down(vk) {
            self.svc.eat_repeats_of.set(Some(vk));
        }
    }
    fn eats_repeat(&mut self, vk: u32) -> bool {
        self.svc.eats_repeat(vk, self.is_repeat, false)
    }
    fn reap_pending_key(&mut self, wait_until_ms: Option<u64>) -> ReapResult {
        client::reap_pending_key(wait_until_ms)
    }
    fn escape_pending_key(&mut self) {
        client::escape_pending_key();
    }
    fn keys_in_flight(&self) -> usize {
        client::keys_in_flight()
    }
    fn front_key(&self) -> Option<u32> {
        client::front_key()
    }
    fn ascii_on_cfg(&self) -> bool {
        ascii_on_last_config()
    }
    fn key_scheme(&self) -> Option<u8> {
        last_key_scheme()
    }
    fn window_while_composing(&self) -> bool {
        client::last_config().is_some_and(|c| matches!(c.layout, 2 | 3))
    }
    fn allows_left_context_for(&self, k: Key) -> bool {
        self.svc.active.get() && leftctx::should_read_for_key(k) && client::allows_left_context()
    }
    fn sample_allow_learning(&mut self) -> bool {
        let privacy = self.sample_privacy_once();
        self.svc.active.get() && privacy.allow_learning
    }
    fn read_left_context(&mut self) -> Vec<u16> {
        let trim_spaces = client::last_config().is_some_and(|c| c.space_behavior == 1 && matches!(c.layout, 0 | 1));
        match appinfo::process_info() {
            Some(info) if !info.privacy_blocked => doc::read_left_context(self.ec, self.ctx, info.is_terminal, trim_spaces),
            _ => Vec::new(),
        }
    }
    fn send_key(&mut self, k: Key, composing: bool, allow_learning: bool, left_context: Vec<u16>, meta: &PendingKeyMeta) -> Reply {
        client::key(self.me, k, composing, allow_learning, left_context, meta)
    }
    fn sample_pipeline(&mut self) -> (bool, bool) {
        let privacy = self.sample_privacy_once();
        (privacy.suppress_cand || !client::allow_learning_process(), self.svc.active.get() && privacy.allow_learning)
    }
    fn pipeline_key(&mut self, k: Key, allow_learning: bool, meta: &PendingKeyMeta) -> Pipelined {
        client::key_pipeline(self.me, k, meta, allow_learning)
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn capture_action(
    ec: u32,
    ctx: &ITfContext,
    comp_slot: &CompSlot,
    last_anchor: &RefCell<CompAnchorCache>,
    out: &Out,
    t_out: u64,
    suppress_cand: bool,
    ascii_mode: bool,
) -> RowAction<PopupShow> {
    if suppress_cand {
        return RowAction::Hide;
    }
    let cfg = client::config().unwrap_or_default();
    if let Some(hint) = hint_for(out, ascii_mode) {
        let comp = comp_slot.borrow().clone();
        let shown = comp.as_ref().and_then(|c| cand::capture_hint(hint, ec, ctx, &c.composition, t_out, false, cfg.candidate_size));
        return match shown {
            Some(h) => RowAction::Replace(Some(PopupShow::Hint(h))),
            None => poll::row_action_for(out, None),
        };
    }
    if !out.candidates.is_empty() {
        let comp = comp_slot.borrow().clone();
        let show = if let Some(c) = comp.as_ref() {
            let mut cache = *last_anchor.borrow();
            let res = cand::capture(ec, ctx, Some(&c.composition), out, &cfg, t_out, false, &mut cache);
            if comp_slot.borrow().as_ref().is_some_and(|cur| same_com_identity(&cur.composition, &c.composition)) {
                *last_anchor.borrow_mut() = cache;
            }
            res
        } else if out.candidate_selected >= 0 {
            let mut cache = CompAnchorCache::default();
            cand::capture(ec, ctx, None, out, &cfg, t_out, false, &mut cache)
        } else {
            None
        }
        .map(PopupShow::Cand);
        return poll::row_action_for(out, show);
    }
    poll::row_action_for(out, None)
}

#[cfg(windows)]
struct WinFocusPort<'a>(&'a TextService);

#[cfg(windows)]
impl FocusTransferPort for WinFocusPort<'_> {
    fn clear_pending_ctx(&mut self) {
        self.0.clear_pending_ctx();
        self.0.clear_typed_ahead();
    }
    fn transfer_pending_to_late(&mut self) {
        client::transfer_pending_to_late();
    }
    fn release_host(&mut self, ctx: u64) {
        client::release(ctx);
    }
}

#[cfg(windows)]
struct RealCtrlATeardownPort<'a> {
    svc: &'a TextService,
    ec: u32,
    ctx: &'a ITfContext,
    tid: u32,
    me: u64,
    open: Option<Comp>,
}

#[cfg(windows)]
impl CtrlASessionPort for RealCtrlATeardownPort<'_> {
    fn take_and_clear_state(&mut self) -> (bool, u64) {
        let open = self.svc.comp.borrow_mut().take();
        let pending_ctx = self.svc.pending_ctx.borrow_mut().take();
        let sel_ctx = self.svc.take_sel_ctx();
        let release_ctx = open
            .as_ref()
            .map(|c| ctx_id(&c.ctx))
            .or_else(|| pending_ctx.as_ref().map(ctx_id))
            .or_else(|| sel_ctx.as_ref().map(ctx_id))
            .unwrap_or(self.me);
        drop(pending_ctx);
        drop(sel_ctx);
        self.svc.set_sel_state(false, None);
        self.svc.clear_null_focus_defer();
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_anchor_cache();
        self.svc.clear_layout_retry();
        self.svc.last_char_kind.set(LastCharKind::Unknown);
        self.svc.clear_pending_ctx();
        self.svc.clear_typed_ahead();
        let has_open = open.is_some();
        self.open = open;
        (has_open, release_ctx)
    }
    fn end_stale_open(&mut self) {
        if let Some(c) = self.open.take() {
            end_stale(self.ec, self.ctx, self.tid, c);
        }
    }
    fn transfer_pending_to_late(&mut self) {
        client::transfer_pending_to_late();
    }
    fn release_host(&mut self, ctx: u64) {
        client::release(ctx);
    }
}

#[cfg(windows)]
struct RealCtrlAOuterPort<'a>(&'a TextService_Impl);

#[cfg(windows)]
impl CtrlAOuterPort for RealCtrlAOuterPort<'_> {
    fn escape_pending_key(&mut self) {
        client::escape_pending_key();
    }
    fn clear_pending_ctx(&mut self) {
        self.0.clear_pending_ctx();
    }
    fn end_own_composition(&mut self) {
        self.0.end_own_composition();
    }
    fn reset_last_char_kind(&mut self) {
        self.0.last_char_kind.set(LastCharKind::Unknown);
    }
    fn sync_openclose_if_idle_ascii(&mut self) {
        self.0.sync_openclose_if_idle_ascii();
    }
    fn record_session_refused(&mut self, hresult: u64) {
        timing::diag_value(timing::EV_KEY_SESSION_REFUSED, hresult);
    }
    fn cand_closed(&mut self) {
        self.0.cand_closed();
    }
    fn poll_ended(&mut self) {
        self.0.poll_ended();
    }
    fn sync_layout_sink_for_comp(&mut self) {
        self.0.sync_layout_sink_for_comp();
    }
}

#[cfg(windows)]
trait SetAsciiSessionPort {
    fn end_stale_comp(&mut self);
    fn reset_last_char_kind(&mut self);
    fn apply_out(&mut self, out: &Out) -> bool;
    fn capture_cand(&mut self, out: &Out, t_out: u64) -> Option<cand::Show>;
    fn capture_hint(&mut self, out: &Out, t_out: u64) -> Option<cand::HintShow>;
    fn capture_modehint(&mut self) -> Option<modehint::HintTarget>;
    fn has_comp(&self) -> bool;
    fn on_apply_err(&mut self);
    /// The host takes the keys of the open composition in this mode now.
    fn note_mode(&mut self, ascii: bool);
}

#[cfg(windows)]
fn process_set_ascii_reply<P: SetAsciiSessionPort>(port: &mut P, reply: Reply, t_out: u64, ascii_on: bool) -> Outcome {
    let out = match reply {
        Reply::Out(o) => o,
        Reply::Pass | Reply::Pending => {
            port.end_stale_comp();
            port.reset_last_char_kind();
            return Outcome { pass: true, ..Default::default() };
        }
    };
    if out.took_over {
        port.end_stale_comp();
        port.reset_last_char_kind();
    }
    if out.core_error {
        return Outcome { ran: true, t_out, ..Default::default() };
    }
    if !port.apply_out(&out) {
        port.on_apply_err();
        return Outcome { ran: true, t_out, ..Default::default() };
    }
    port.note_mode(ascii_on);
    let page_keys_open = keys::page_keys_open(&out);
    let sel_open = out.candidate_selected >= 0;
    let action = if !out.candidates.is_empty() {
        poll::row_action_for(&out, port.capture_cand(&out, t_out).map(PopupShow::Cand))
    } else if should_show_break_hint(&out, ascii_on) && port.has_comp() {
        match port.capture_hint(&out, t_out) {
            Some(h) => RowAction::Replace(Some(PopupShow::Hint(h))),
            None => poll::row_action_for(&out, None),
        }
    } else {
        poll::row_action_for(&out, None)
    };
    let mode_hint = port.capture_modehint();
    Outcome {
        ran: true,
        page_keys_open,
        sel_open,
        action,
        mode_hint,
        pending: out.pending,
        pred_pending: out.pred_pending,
        t_out,
        ..Default::default()
    }
}

#[cfg(windows)]
struct RealSetAsciiPort<'a> {
    svc: &'a TextService,
    ec: u32,
    ctx: &'a ITfContext,
    tid: u32,
    me: u64,
    atoms: doc::Atoms,
    sink: &'a ITfCompositionSink,
    spacing_on: bool,
}

#[cfg(windows)]
impl SetAsciiSessionPort for RealSetAsciiPort<'_> {
    fn end_stale_comp(&mut self) {
        let stale = self.svc.comp.borrow_mut().take();
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_anchor_cache();
        self.svc.clear_layout_retry();
        if let Some(s) = stale {
            end_stale(self.ec, self.ctx, self.tid, s);
        }
    }
    fn reset_last_char_kind(&mut self) {
        self.svc.last_char_kind.set(LastCharKind::Unknown);
    }
    fn apply_out(&mut self, out: &Out) -> bool {
        if !out.core_error && self.svc.set_full_width_ctx(self.ctx, out.full_width, Some(out.config_gen)) {
            self.svc.langbar_sync_pending.set(true);
        }
        let mut kind = self.svc.last_char_kind.get();
        match self.svc.apply_doc(self.ec, self.ctx, self.sink, self.atoms, out, self.spacing_on, &mut kind) {
            Ok(hl_applied) => {
                self.svc.last_char_kind.set(kind);
                self.svc.record_last_preedit(out, hl_applied);
                true
            }
            Err(e) => {
                timing::record(timing::EV_DOC_APPLY_FAILED, timing::doc_apply_site::SET_ASCII, u64::from(e.hr));
                self.svc.last_char_kind.set(LastCharKind::Unknown);
                false
            }
        }
    }
    fn capture_cand(&mut self, out: &Out, t_out: u64) -> Option<cand::Show> {
        let comp = self.svc.comp.borrow().clone();
        let cfg = client::config().unwrap_or_default();
        if let Some(comp) = comp {
            let mut cache = *self.svc.last_anchor.borrow();
            let res = cand::capture(self.ec, self.ctx, Some(&comp.composition), out, &cfg, t_out, false, &mut cache);
            if self.svc.comp.borrow().as_ref().is_some_and(|cur| same_com_identity(&cur.composition, &comp.composition)) {
                *self.svc.last_anchor.borrow_mut() = cache;
            }
            res
        } else if out.candidate_selected >= 0 {
            let mut cache = CompAnchorCache::default();
            cand::capture(self.ec, self.ctx, None, out, &cfg, t_out, false, &mut cache)
        } else {
            None
        }
    }
    fn capture_hint(&mut self, _out: &Out, t_out: u64) -> Option<cand::HintShow> {
        let comp = self.svc.comp.borrow().clone()?;
        let candidate_size = client::config().unwrap_or_default().candidate_size;
        cand::capture_hint(Hint::EnglishBreak, self.ec, self.ctx, &comp.composition, t_out, false, candidate_size)
    }
    fn capture_modehint(&mut self) -> Option<modehint::HintTarget> {
        let comp = self.svc.comp.borrow().clone();
        modehint::capture_from_context(self.ec, self.ctx, comp.as_ref().map(|c| &c.composition))
    }
    fn has_comp(&self) -> bool {
        self.svc.comp.borrow().is_some()
    }
    fn on_apply_err(&mut self) {
        let open = self.svc.comp.borrow_mut().take();
        *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.svc.clear_anchor_cache();
        self.svc.clear_layout_retry();
        self.svc.clear_cand_suspend_in_session();
        if let Some(c) = open {
            let _ = doc::end_composition(self.ec, &c);
        }
        self.svc.last_char_kind.set(LastCharKind::Unknown);
        client::release(self.me);
    }
    fn note_mode(&mut self, ascii: bool) {
        if let Some(c) = self.svc.comp.borrow().as_ref() {
            c.ascii.set(ascii);
        }
    }
}

#[cfg(windows)]
trait SetAsciiOuterPort {
    fn cand_closed(&self);
    fn poll_ended(&self);
    fn apply_ui(&self, page_keys_open: bool, sel_open: bool, action: RowAction<PopupShow>);
    fn key_answered(&self, pending: bool, pred_pending: bool, t_out: u64);
    fn poll_sync(&self);
    fn sync_layout_sink(&self);
}

#[cfg(windows)]
fn finish_set_ascii<P: SetAsciiOuterPort>(port: &P, granted_ok: bool, o: Outcome) -> Option<modehint::HintTarget> {
    if o.pass {
        port.cand_closed();
        port.poll_ended();
        port.sync_layout_sink();
        return None;
    }
    if o.ran {
        if granted_ok {
            port.apply_ui(o.page_keys_open, o.sel_open, o.action);
        } else {
            port.cand_closed();
        }
        port.key_answered(o.pending && granted_ok, o.pred_pending && granted_ok, o.t_out);
        port.poll_sync();
        port.sync_layout_sink();
    }
    o.mode_hint.filter(|_| granted_ok)
}

#[cfg(windows)]
impl SetAsciiOuterPort for TextService_Impl {
    fn cand_closed(&self) {
        TextService_Impl::cand_closed(self);
    }
    fn poll_ended(&self) {
        TextService_Impl::poll_ended(self);
    }
    fn apply_ui(&self, page_keys_open: bool, sel_open: bool, action: RowAction<PopupShow>) {
        self.page_keys_open.set(page_keys_open);
        self.set_sel_state(sel_open, None);
        self.apply_row_action(action);
    }
    fn key_answered(&self, pending: bool, pred_pending: bool, t_out: u64) {
        let comp_open = self.comp.borrow().is_some();
        self.poller.borrow_mut().key_answered(pending && comp_open, pred_pending && comp_open, client::now_ms(), t_out, timing::record);
    }
    fn poll_sync(&self) {
        TextService_Impl::poll_sync(self);
    }
    fn sync_layout_sink(&self) {
        self.sync_layout_sink_for_comp();
    }
}

#[cfg(windows)]
impl TextService_Impl {
    /// The layer of a sink method (`poll::Frame`), `None` for an instance that never was activated or is in secure mode: such a one touches no thread-local
    /// (docs/spec/windows-tip.md §3.13). Both flags are asked: `active` alone is false while a deactivation cleans up. It is made outside the panic guard, so
    /// that what is cleaned up after a panic counts as inside; making and dropping it never panics.
    fn sink_frame(&self) -> Option<poll::Frame> {
        (self.active.get() || self.was_activated.get()).then(poll::Frame::enter)
    }

    /// A COM method body: panics become a bare failure code, the host is told to reset and the composition object dropped (docs/spec/windows-tip.md §3.9).
    fn guarded<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let _frame = self.sink_frame();
        guard::com_run(f, || {
            // S5-SECURE F1: never touch TLS (`client::LINK`, `keypad`, `cand`, `uielem`, `modehint`, `tip` timers)
            // on unactivated / secure-mode instances, even if another thread already latched process-global `client::attempted()`.
            if !self.was_activated.get() {
                return;
            }
            client::reset_after_panic();
            self.clear_null_focus_defer();
            self.clear_pending_ctx();
            self.clear_typed_ahead();
            drop(self.comp.try_borrow_mut().map(|mut c| c.take()));
            let _ = self.last_preedit.try_borrow_mut().map(|mut p| *p = (Vec::new(), 0, None));
            self.clear_anchor_cache();
            self.clear_layout_retry();
            let _ = self.shift_tap.try_borrow_mut().map(|mut s| s.interrupt());
            let _ = self.idle_hint.try_borrow_mut().map(|mut h| h.on_focus_or_deactivate());
            self.last_char_kind.set(LastCharKind::Unknown);
            self.last_field_blocks_cand.set(false);
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            self.eat_repeats_of.set(None);
            self.clear_cand_suspend();
            keypad::hide();
            self.cand_closed();
            modehint::hide();
            self.poll_ended();
            self.langbar_sync_pending.set(false);
            let _ = self.pending_fw_hint.try_borrow_mut().map(|mut s| s.take());
            self.idle_fw_claimed.set(None);
            if self.layout_source.try_borrow().ok().is_some_and(|s| s.is_some()) {
                self.schedule_layout_unadvise();
            }
        })
    }

    /// Lightweight COM wrapper for metadata/configure methods: catches panics as bare `E_FAIL` and
    /// resets the host connection ONLY when this instance was normally activated (`was_activated == true`),
    /// preserving per-instance zero-TLS isolation on unactivated / secure-mode threads.
    fn guarded_light<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        guard::com_run(f, || {
            if self.was_activated.get() {
                client::reset_after_panic();
            }
        })
    }

    /// A key method: on a panic or any error the answer is "not eaten", never an error code (the out parameter would stay unset).
    fn guarded_key(&self, f: impl FnOnce() -> Result<bool>) -> Result<BOOL> {
        let _frame = self.sink_frame();
        let eaten = guard::run(false, || f().unwrap_or(false), || {
            // S5-SECURE F1: never touch TLS on unactivated / secure-mode instances.
            if !self.was_activated.get() {
                return;
            }
            self.clear_null_focus_defer();
            self.clear_pending_ctx();
            self.clear_typed_ahead();
            client::reset_after_panic();
            drop(self.comp.try_borrow_mut().map(|mut c| c.take()));
            let _ = self.last_preedit.try_borrow_mut().map(|mut p| *p = (Vec::new(), 0, None));
            self.clear_anchor_cache();
            self.clear_layout_retry();
            let _ = self.shift_tap.try_borrow_mut().map(|mut s| s.interrupt());
            let _ = self.idle_hint.try_borrow_mut().map(|mut h| h.on_focus_or_deactivate());
            self.last_char_kind.set(LastCharKind::Unknown);
            self.last_field_blocks_cand.set(false);
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            self.eat_repeats_of.set(None);
            self.clear_cand_suspend();
            keypad::hide();
            self.cand_closed();
            modehint::hide();
            self.poll_ended();
            self.langbar_sync_pending.set(false);
            let _ = self.pending_fw_hint.try_borrow_mut().map(|mut s| s.take());
            self.idle_fw_claimed.set(None);
            if self.layout_source.try_borrow().ok().is_some_and(|s| s.is_some()) {
                self.schedule_layout_unadvise();
            }
        });
        Ok(eaten.into())
    }

    fn kill_present_timer(&self) {
        if !self.present_timer_armed.replace(false) {
            return;
        }
        mark_timer_tls_touched();
        let _ = PRESENT_TIMER.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some((id, _)) = slot.take() {
                    // SAFETY: a thread timer set by this thread.
                    unsafe {
                        let _ = KillTimer(None, id);
                    }
                }
            }
        });
    }

    fn kill_inertia_timer(&self) {
        if !self.inertia_timer_armed.replace(false) {
            return;
        }
        mark_timer_tls_touched();
        let _ = INERTIA_TIMER.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some((id, _)) = slot.take() {
                    // SAFETY: a thread timer set by this thread.
                    unsafe {
                        let _ = KillTimer(None, id);
                    }
                }
            }
        });
    }

    fn arm_inertia_timer(&self, delay_ms: u32) {
        mark_timer_tls_touched();
        let _ = INERTIA_TIMER.try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else { return };
            let existing = slot.as_ref().map_or(0, |(id, _)| *id);
            let delay = delay_ms.max(USER_TIMER_MINIMUM);
            // SAFETY: thread timer; procedure is guarded and DLL stays loaded (`tip::attempted()`).
            let id = unsafe { SetTimer(None, existing, delay, Some(inertia_timer)) };
            if id != 0 {
                *slot = Some((id, self.to_object()));
                self.inertia_timer_armed.set(true);
            }
        });
    }

    fn kill_layout_unadvise_timer(&self) {
        if !self.layout_unadvise_timer_armed.replace(false) {
            return;
        }
        mark_timer_tls_touched();
        let _ = LAYOUT_UNADVISE_TIMER.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some((id, _)) = slot.take() {
                    // SAFETY: a thread timer set by this thread.
                    unsafe {
                        let _ = KillTimer(None, id);
                    }
                }
            }
        });
    }

    fn schedule_layout_unadvise(&self) {
        if !self.layout_source.try_borrow().ok().is_some_and(|s| s.is_some()) {
            return;
        }
        mark_timer_tls_touched();
        let _ = LAYOUT_UNADVISE_TIMER.try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else { return };
            let existing = slot.as_ref().map_or(0, |(id, _)| *id);
            // SAFETY: thread timer (`SetTimer(None, ...)` needs no `HWND`); procedure is guarded and DLL stays loaded (`tip::attempted()`).
            let id = unsafe { SetTimer(None, existing, USER_TIMER_MINIMUM, Some(layout_unadvise_timer)) };
            if id != 0 {
                *slot = Some((id, self.to_object()));
                self.layout_unadvise_timer_armed.set(true);
            }
        });
    }

    /// Arms the deferred `OnSetFocus(NULL)` teardown timer; returns `true` iff scheduled.
    fn arm_null_focus_timer(&self, delay_ms: u32) -> bool {
        mark_timer_tls_touched();
        NULL_FOCUS_TIMER
            .try_with(|cell| {
                let Ok(mut slot) = cell.try_borrow_mut() else { return false };
                let existing = slot.as_ref().map_or(0, |(id, _)| *id);
                let delay = delay_ms.max(USER_TIMER_MINIMUM);
                // SAFETY: thread timer; procedure is guarded and DLL stays loaded (`tip::attempted()`).
                let id = unsafe { SetTimer(None, existing, delay, Some(null_focus_timer)) };
                if id != 0 {
                    *slot = Some((id, self.to_object()));
                    self.null_focus_armed.set(true);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
    }

    /// Fired when `NULL_FOCUS_GRACE_MS` elapsed after `OnSetFocus(NULL)` without returning to the same doc+context.
    fn flush_null_focus_timeout(&self) {
        let _ = self.guarded(|| {
            modehint::hide();
            self.end_own_composition();
            self.sync_openclose_if_idle_ascii();
            self.sync_langbar_icon(false);
            Ok(())
        });
    }

    /// Event 114, as `OnSetFocus` comes in: the time, and what it finds.
    #[cfg(feature = "timing")]
    fn see_focus_move(&self, to: Option<&ITfDocumentMgr>, prev: Option<&ITfDocumentMgr>) -> (u64, timing::FocusMove) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let t = timing::now_us();
        let last = self.last_focus_dim.borrow().clone();
        let number = |d: Option<&ITfDocumentMgr>| {
            d.map_or(0, |d| {
                let key = com_identity_key(d);
                self.focus_docs.borrow_mut().number(key, &NEXT)
            })
        };
        // SAFETY: live interfaces; no `RefCell` borrow is held.
        let top = to.and_then(|d| unsafe { d.GetTop() }.ok());
        let seen = timing::FocusMove {
            now: number(to),
            prev: number(prev),
            last: number(last.as_ref()),
            usable: top.as_ref().is_some_and(context_usable),
            // SAFETY: as above.
            read_only: top.as_ref().is_some_and(|c| unsafe { c.GetStatus() }.is_ok_and(|s| s.dwDynamicFlags & TF_SD_READONLY != 0)),
            has_top: top.is_some(),
            same_top: top.as_ref().is_some_and(|c| self.active_comp_matches_ctx(c)),
            composing: self.comp.borrow().is_some(),
            in_flight: client::has_pending_key(),
            waiting: self.null_focus_since_ms.get().is_some(),
            kept: false,
        };
        (t, seen)
    }

    /// Returns `true` iff any live composition or `pending_ctx` belongs to `ctx`.
    fn active_comp_matches_ctx(&self, ctx: &ITfContext) -> bool {
        if let Some(c) = self.comp.borrow().as_ref() {
            return same_com_identity(&c.ctx, ctx);
        }
        if let Some(pc) = self.pending_ctx.borrow().as_ref() {
            return same_com_identity(pc, ctx);
        }
        false
    }

    /// Called on entering `test_key_down` / `key_down`: clears `thread_unfocused` and resolves any pending
    /// `OnSetFocus(NULL)` deferral (disarming the timer; keeping `null_focus_since_ms` only for a matching `ctx`).
    /// A key that gets here before the focus sinks, or while `OPENCLOSE` holds an unattributed close, first puts the
    /// saved mode of its document back into `OPENCLOSE` (`key_restores_doc_openclose`). An open that no `OnChange`
    /// reported is taken before that (`open_awaits_read_back`), as `sync_observed_openclose` would take it.
    fn on_key_focus_reconcile(&self, ctx: &ITfContext) {
        let returning = self.thread_unfocused.replace(false);
        let was_armed = self.cancel_null_focus_timer();
        if was_armed || self.null_focus_since_ms.get().is_some() {
            if !self.active_comp_matches_ctx(ctx) {
                self.null_focus_since_ms.set(None);
                self.end_own_composition();
            }
        }
        if !self.active.get() {
            return;
        }
        let composing = self.comp.borrow().is_some();
        if key_restores_doc_openclose(returning, self.unattributed_close.get(), composing, client::has_pending_key()) {
            if let Some(d) = self.doc_mgr_for(ctx) {
                // The restore would write this open back to closed, and the read-back after it could no longer tell it apart.
                if open_awaits_read_back(self.openclose_reads_open(), self.last_openclose.get()) {
                    self.last_openclose.set(true);
                    self.unattributed_close.set(false);
                    let _ = self.remove_ascii_dim(&d);
                }
                // `open_if_new` clears `unattributed_close` once `OPENCLOSE` matches the document: a failed write leaves it for the next key.
                self.open_if_new(Some(&d), true);
                self.sync_langbar_icon(false);
            }
        }
    }

    fn flush_layout_unadvise(&self) {
        let still_needed = !self.layout_destroy_pending.get()
            && self
                .comp
                .borrow()
                .as_ref()
                .is_some_and(|c| Some(com_identity_key(&c.ctx)) == self.layout_ctx_key.get());
        if !still_needed {
            self.unadvise_layout_sink();
        }
    }

    /// Event 116. Out of the cell first: taking the sink off may call back.
    #[cfg(feature = "timing")]
    fn detach_edit_probe(&self) {
        let probe = self.edit_probe.borrow_mut().take();
        drop(probe);
    }

    /// Event 116, once the layout sink is on `c`'s context. A context that refuses the probe is not asked again while that sink stays.
    #[cfg(feature = "timing")]
    fn attach_edit_probe(&self, c: &Comp) {
        let mut probe = crate::edit_probe::Attached::attach(&c.ctx, self.tid.get(), &c.composition);
        // `AdviseSink` may have called back: the layout sink says which context still counts.
        if self.layout_ctx_key.get() == Some(com_identity_key(&c.ctx)) {
            std::mem::swap(&mut *self.edit_probe.borrow_mut(), &mut probe);
        }
        drop(probe);
    }

    fn unadvise_layout_sink(&self) {
        #[cfg(feature = "timing")]
        self.detach_edit_probe();
        self.kill_layout_unadvise_timer();
        self.layout_destroy_pending.set(false);
        let src = self.layout_source.borrow_mut().take();
        let cookie = self.layout_cookie.take();
        self.layout_ctx_key.set(None);
        self.layout_doc_mgr_key.set(None);
        if let (Some(src), Some(cookie)) = (src, cookie) {
            // SAFETY: live `ITfSource` on `ITfContext`; zero `RefCell` borrows held across `UnadviseSink`.
            unsafe {
                let _ = src.UnadviseSink(cookie);
            }
        }
    }

    fn sync_layout_sink_for_comp(&self) {
        let comp = self.comp.borrow().clone();
        let Some(c) = comp else {
            self.unadvise_layout_sink();
            return;
        };
        self.kill_layout_unadvise_timer();
        let destroy_pending = self.layout_destroy_pending.replace(false);
        let want_ctx_key = com_identity_key(&c.ctx);
        if !destroy_pending
            && self.layout_ctx_key.get() == Some(want_ctx_key)
            && self.layout_source.borrow().is_some()
            && self.layout_cookie.get().is_some()
        {
            #[cfg(feature = "timing")]
            {
                let last = self.edit_probe.borrow().as_ref().and_then(|probe| probe.follow(&c.composition));
                drop(last);
            }
            return;
        }
        self.unadvise_layout_sink();
        let Ok(src) = c.ctx.cast::<ITfSource>() else {
            return;
        };
        let Ok(sink) = self.to_interface::<ITfTextLayoutSink>().cast::<IUnknown>() else {
            return;
        };
        // SAFETY: live `ITfSource` and `ITfTextLayoutSink`; zero `RefCell` borrows held across `AdviseSink`.
        let Ok(cookie) = (unsafe { src.AdviseSink(&ITfTextLayoutSink::IID, &sink) }) else {
            return;
        };
        // SAFETY: live `ITfContext`; zero `RefCell` borrows held.
        let doc_mgr_key = unsafe { c.ctx.GetDocumentMgr() }.ok().map(|dm| com_identity_key(&dm));
        let still_same = self
            .comp
            .borrow()
            .as_ref()
            .is_some_and(|cur| com_identity_key(&cur.ctx) == want_ctx_key);
        if !still_same {
            // SAFETY: live `ITfSource`; zero `RefCell` borrows held.
            unsafe {
                let _ = src.UnadviseSink(cookie);
            }
            return;
        }
        if self.layout_source.borrow().is_some() {
            self.unadvise_layout_sink();
        }
        *self.layout_source.borrow_mut() = Some(src);
        self.layout_cookie.set(Some(cookie));
        self.layout_ctx_key.set(Some(want_ctx_key));
        self.layout_doc_mgr_key.set(doc_mgr_key);
        #[cfg(feature = "timing")]
        self.attach_edit_probe(&c);
    }

    fn on_layout_change(&self, pic: Ref<'_, ITfContext>, lcode: TfLayoutCode, _pview: Ref<'_, ITfContextView>) -> Result<()> {
        if lcode == TF_LC_DESTROY {
            if pic.ok().is_ok_and(|p| self.layout_ctx_key.get() == Some(com_identity_key(p))) {
                self.clear_layout_retry();
                self.layout_destroy_pending.set(true);
                self.schedule_layout_unadvise();
            }
            return Ok(());
        }
        if lcode != TF_LC_CHANGE || !self.active.get() {
            return Ok(());
        }
        let Ok(pic_ctx) = pic.ok() else {
            return Ok(());
        };
        let req_info = {
            let comp_guard = self.comp.borrow();
            let Some(comp) = comp_guard.as_ref() else {
                drop(comp_guard);
                self.clear_layout_retry();
                return Ok(());
            };
            if !same_com_identity(pic_ctx, &comp.ctx) {
                return Ok(());
            }
            let comp_key = com_identity_key(&comp.composition);
            let ctx_key = com_identity_key(&comp.ctx);
            let ctx = comp.ctx.clone();
            drop(comp_guard);

            let ui_gen = self.presentation.borrow().generation();
            let mut retry_slot = self.layout_retry.borrow_mut();
            let Some(retry) = retry_slot.as_mut() else {
                return Ok(());
            };
            let req_id = self.next_layout_retry_req_id();
            match retry.gate.try_begin(ui_gen, comp_key, ctx_key, req_id) {
                BeginRetry::Start => Some((ctx, ui_gen, comp_key, ctx_key, req_id)),
                BeginRetry::BusyOrExhausted => None,
                BeginRetry::Stale => {
                    let _old = retry_slot.take();
                    None
                }
            }
        };
        let Some((ctx, ui_gen, comp_key, ctx_key, req_id)) = req_info else {
            return Ok(());
        };
        let svc = self.to_object();
        // Zero `RefCell` borrows held across `RequestEditSession` (guards synchronous `TF_ES_ASYNCDONTCARE` re-entrancy).
        let asked = doc::request(&ctx, self.tid.get(), doc::ASYNC_READ, move |ec| {
            svc.layout_retry_session(ec, ui_gen, comp_key, ctx_key, req_id);
            Ok(())
        });
        if asked.is_err() {
            let exhausted = {
                let mut retry_slot = self.layout_retry.borrow_mut();
                if let Some(retry) = retry_slot.as_mut() {
                    if retry.gate.matches_in_flight(ui_gen, comp_key, ctx_key, req_id) && retry.gate.finish_failed_attempt(req_id) {
                        retry_slot.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(retry) = exhausted {
                self.handoff_retry_show_to_active(retry.show);
            }
        }
        Ok(())
    }

    fn layout_retry_session(&self, ec: u32, ui_gen: u64, comp_key: usize, ctx_key: usize, req_id: u64) {
        if !self.active.get() {
            self.clear_layout_retry();
            return;
        }
        let (comp, anchor_span) = {
            if self.presentation.borrow().generation() != ui_gen {
                // Stale read from an earlier UI generation: do NOT clear a newer generation's `LayoutRetry`.
                return;
            }
            let comp_guard = self.comp.borrow();
            let Some(c) = comp_guard.as_ref() else {
                drop(comp_guard);
                self.clear_layout_retry();
                return;
            };
            if com_identity_key(&c.composition) != comp_key || com_identity_key(&c.ctx) != ctx_key {
                // Stale read for an older composition/context: do NOT clear the newer composition's `LayoutRetry`.
                return;
            }
            let c_cloned = c.clone();
            drop(comp_guard);

            let retry_guard = self.layout_retry.borrow();
            let Some(retry) = retry_guard.as_ref() else {
                return;
            };
            if !retry.gate.matches_in_flight(ui_gen, comp_key, ctx_key, req_id) {
                return;
            }
            (c_cloned, retry.show.anchor_span)
        };

        // Re-check privacy gate inside `ASYNC_READ` before touching `GetTextExt` or keeping any fallback popup.
        // SAFETY: `comp.ctx` is a live `ITfContext` inside edit session `ec`.
        let edit_blocked = unsafe { crate::privacy_gate::classify_context_edit(&comp.ctx) } == crate::privacy_gate::HwndEditKind::Password;
        let range = if !edit_blocked {
            // SAFETY: live composition inside edit session `ec`.
            unsafe { comp.composition.GetRange().ok() }
        } else {
            None
        };
        let range_blocked = range.as_ref().is_some_and(|r| {
            // SAFETY: live interfaces inside edit session `ec`.
            unsafe { crate::privacy_gate::sample_range(ec, &comp.ctx, r, false).suppress_cand }
        });
        if edit_blocked || range_blocked {
            // Immediately zero D2D & UILess candidate copies and disable click handlers before deferred Hide timer runs.
            cand::clear_interactive_and_zero_now();
            self.clear_layout_retry();
            self.clear_anchor_cache();
            if !self.schedule_poll_action(ui_gen, RowAction::Hide) {
                cand::hide_later();
            }
            return;
        }

        let mut queried: Option<(crate::candlayout::Rect, HWND)> = None;
        if let Some(range_ref) = range.as_ref() {
            // SAFETY: live interfaces inside edit session `ec`.
            if let Ok(view) = unsafe { comp.ctx.GetActiveView() } {
                let mut r = windows::Win32::Foundation::RECT::default();
                let mut clipped = BOOL(0);
                if let Some((start, len)) = anchor_span {
                    // SAFETY: live `ec` and `range_ref`.
                    if let Some(sub) = unsafe { doc::sub_range(ec, range_ref, start, len) } {
                        // SAFETY: live interfaces inside edit session `ec`.
                        if unsafe { view.GetTextExt(ec, &sub, &mut r, &mut clipped) }.is_ok()
                            && crate::candlayout::rect_usable(r.left, r.top, r.right, r.bottom)
                        {
                            // SAFETY: live view interface.
                            queried = Some((
                                crate::candlayout::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                                unsafe { view.GetWnd() }.unwrap_or_default(),
                            ));
                        }
                    }
                }
                if queried.is_none() {
                    r = windows::Win32::Foundation::RECT::default();
                    clipped = BOOL(0);
                    // SAFETY: live interfaces inside edit session `ec`.
                    if unsafe { view.GetTextExt(ec, range_ref, &mut r, &mut clipped) }.is_ok()
                        && crate::candlayout::rect_usable(r.left, r.top, r.right, r.bottom)
                    {
                        // SAFETY: live view interface.
                        queried = Some((
                            crate::candlayout::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                            unsafe { view.GetWnd() }.unwrap_or_default(),
                        ));
                    }
                }
            }
        }

        if !self.active.get() || self.comp.borrow().is_none() {
            self.clear_layout_retry();
            return;
        }
        let still_same = self.presentation.borrow().generation() == ui_gen
            && self.comp.borrow().as_ref().is_some_and(|c| {
                com_identity_key(&c.composition) == comp_key && com_identity_key(&c.ctx) == ctx_key
            });
        if !still_same {
            // Do not clear a newer generation's or composition's `LayoutRetry`.
            return;
        }

        if let Some((new_rect, owner)) = queried {
            let taken = {
                let mut retry_slot = self.layout_retry.borrow_mut();
                if retry_slot.as_ref().is_some_and(|r| r.gate.matches_in_flight(ui_gen, comp_key, ctx_key, req_id)) {
                    retry_slot.take()
                } else {
                    None
                }
            };
            let Some(mut retry) = taken else {
                return;
            };
            self.last_anchor.borrow_mut().record(comp_key, ctx_key, new_rect, owner.0 as usize);
            if retry.gate.should_redraw(new_rect) {
                retry.show.rect = Some(windows::Win32::Foundation::RECT {
                    left: new_rect.left,
                    top: new_rect.top,
                    right: new_rect.right,
                    bottom: new_rect.bottom,
                });
                retry.show.owner = owner;
                retry.show.needs_layout_retry = false;
                if !self.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(retry.show)))) {
                    if let Some(RowAction::Replace(Some(PopupShow::Cand(show)))) =
                        self.presentation.try_borrow_mut().ok().and_then(|mut pr| pr.take_due())
                    {
                        self.handoff_retry_show_to_active(show);
                    }
                }
            } else {
                self.handoff_retry_show_to_active(retry.show);
            }
        } else {
            let exhausted = {
                let mut retry_slot = self.layout_retry.borrow_mut();
                if let Some(retry) = retry_slot.as_mut() {
                    if retry.gate.matches_in_flight(ui_gen, comp_key, ctx_key, req_id) && retry.gate.finish_failed_attempt(req_id) {
                        retry_slot.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(retry) = exhausted {
                self.handoff_retry_show_to_active(retry.show);
            }
        }
    }

    fn invalidate_presentation(&self) {
        // The timer also carries what waits for the taskbar, which is not taken back; with the row gone that is all it does.
        if !self.taskbar_waits() {
            self.kill_present_timer();
        }
        self.clear_layout_retry();
        if let Ok(mut pr) = self.presentation.try_borrow_mut() {
            pr.invalidate();
        }
    }

    fn arm_present_timer(&self) -> bool {
        mark_timer_tls_touched();
        PRESENT_TIMER
            .try_with(|cell| {
                let Ok(mut slot) = cell.try_borrow_mut() else { return false };
                let existing = slot.as_ref().map_or(0, |(id, _)| *id);
                // SAFETY: thread timer (`SetTimer(None, ...)` works even before any popup `HWND` exists).
                let id = unsafe { SetTimer(None, existing, USER_TIMER_MINIMUM, Some(present_timer)) };
                if id != 0 {
                    *slot = Some((id, self.to_object()));
                    self.present_timer_armed.set(true);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
    }

    fn schedule_poll_action(&self, expected_gen: u64, action: RowAction<PopupShow>) -> bool {
        let scheduled = self.presentation.try_borrow_mut().is_ok_and(|mut pr| pr.schedule(expected_gen, action));
        if !scheduled {
            return false;
        }
        self.row_queued_us.set(timing::now_us());
        // Invalidate any armed `LayoutRetry` from an older same-generation snapshot so an in-flight retry
        // cannot overwrite the newer `pending` action in `Presentation`.
        self.clear_layout_retry();
        self.arm_present_timer()
    }

    /// `flush_presentation`, with the time from queueing the row to having it drawn as event `event` (98: by a tick or by our own message, 99: by the present timer).
    fn flush_timed(&self, event: u32) {
        let due = self.presentation.try_borrow().is_ok_and(|p| p.has_due());
        let queued = self.row_queued_us.get();
        self.flush_presentation();
        if due {
            timing::record(event, queued, timing::now_us());
        }
    }

    fn flush_presentation(&self) {
        let due = self.presentation.try_borrow_mut().ok().and_then(|mut pr| pr.take_due());
        if let Some(action) = due {
            self.apply_row_action(action);
            self.sync_layout_sink_for_comp();
        }
        // Flush deferred taskbar sync, pending full-width hint, and queued host clears strictly outside `DoEditSession`. An App that runs its message loop inside
        // our session gets the present timer there; what waits then gets it again when the session is over. It is not set again here: it would fire every 10 ms
        // for as long as the App stays in the session.
        if !poll::in_session() {
            self.flush_pending_langbar_sync();
        } else if self.taskbar_waits() {
            mark_timer_tls_touched();
            let _ = AFTER_SESSION.try_with(|cell| cell.try_borrow_mut().map(|mut slot| slot.replace(self.to_object())));
        }
    }

    fn check_inertia(&self) {
        let _frame = poll::Frame::enter();
        let check = match self.presentation.try_borrow_mut() {
            Ok(mut pr) => pr.inertia_check(client::now_ms()),
            Err(_) => return,
        };
        match check {
            poll::InertiaCheck::Expired => cand::hide(),
            poll::InertiaCheck::Remaining(rem) => self.arm_inertia_timer(rem.min(poll::INERTIA_MS) as u32),
            poll::InertiaCheck::Inactive => {}
        }
    }

    fn atoms(&self) -> doc::Atoms {
        doc::Atoms { composing: self.atom.get(), active: self.atom_active.get() }
    }

    fn ui_elem_mgr(&self) -> Option<ITfUIElementMgr> {
        self.thread_mgr.borrow().as_ref().and_then(|m| m.cast::<ITfUIElementMgr>().ok())
    }

    fn suppresses_d2d_popups(&self) -> bool {
        let uiless_thread = self.uiless_thread.get();
        let host_draws_ui = self.host_draws_ui.get();
        should_suppress_d2d_popups(
            uiless_thread,
            host_draws_ui,
            !(uiless_thread || host_draws_ui) && is_d3d_fullscreen_process(),
        )
    }

    fn show_mode_hint(&self, target: modehint::HintTarget, ascii: bool) {
        if !self.suppresses_d2d_popups() {
            modehint::show(target, ascii);
        }
    }

    fn show_full_width_hint(&self, target: modehint::HintTarget, full_width: bool) {
        if !self.suppresses_d2d_popups() {
            modehint::show_full_width(target, full_width);
        }
    }

    fn show_simplified_hint(&self, target: modehint::HintTarget, simplified: bool) {
        if !self.suppresses_d2d_popups() {
            modehint::show_simplified(target, simplified);
        }
    }

    fn present_cand(
        &self,
        mgr: Option<&ITfUIElementMgr>,
        show: cand::Show,
        on_action: Option<cand::ActionCb>,
        retain: bool,
    ) -> cand::PresentResult {
        let was_active = self.active.get();
        let uiless_thread = self.uiless_thread.get();
        let host_draws_ui = self.host_draws_ui.get();
        let need_d3d_query = !uiless_thread && (show.selected.is_some() || !host_draws_ui);
        let d3d_fullscreen = need_d3d_query && is_d3d_fullscreen_process();
        let suppress_passive = should_suppress_d2d_popups(uiless_thread, host_draws_ui, d3d_fullscreen);
        let suppress_fallback = should_suppress_d2d_cand_fallback(uiless_thread, d3d_fullscreen);
        let res = cand::present_ui_with_options(mgr, show, on_action, retain, suppress_passive, suppress_fallback);
        if let Some(decision) = res.ui_decision {
            // Never resurrect `host_draws_ui` if a synchronous re-entrant `Deactivate` cleared `active`.
            if !was_active || self.active.get() {
                self.host_draws_ui.set(decision == uielem::Decision::HostDraws);
            }
        }
        res
    }

    fn apply_row_action(&self, action: RowAction<PopupShow>) {
        let _frame = poll::Frame::enter();
        self.clear_layout_retry();
        let keypad_open = keypad::is_open();
        let is_suspended = self.is_suspended_cand();
        let effect = match self.presentation.try_borrow_mut() {
            Ok(mut pr) => pr.resolve(action, cand::is_passive_shown(), client::now_ms()),
            Err(_) => return,
        };
        // WIN-PUNCT-KEYPAD-1 (§2.2): while keypad is open with a Suspended Flypy/Pinyin snapshot
        // (e.g. async `Layout::Pinyin` RerankJob or `PollSession::on_snapshot`), keep keypad open
        // and update the suspended snapshot in place without calling `present_ui`.
        if keypad_open && is_suspended {
            match effect {
                ApplyEffect::Show(PopupShow::Cand(new_show)) => {
                    self.kill_inertia_timer();
                    self.set_cand_suspend(CandSuspendState::Suspended(new_show));
                }
                ApplyEffect::Hide => {
                    self.kill_inertia_timer();
                    self.clear_cand_suspend();
                    if self.comp.borrow().is_some() && self.sel_open.get() {
                        self.end_own_composition();
                    }
                }
                ApplyEffect::Show(PopupShow::Hint(_)) | ApplyEffect::RetainInert => {}
            }
            return;
        }
        self.clear_cand_suspend();
        match effect {
            ApplyEffect::Show(PopupShow::Cand(show)) => {
                self.kill_inertia_timer();
                // Across ALL layouts, presenting a normal candidate window while keypad is open closes keypad first (§2.2).
                if keypad_open && show.selected.is_some() {
                    keypad::hide();
                }
                let comp_keys = self
                    .comp
                    .borrow()
                    .as_ref()
                    .map(|c| (com_identity_key(&c.composition), com_identity_key(&c.ctx)));
                let ui_gen = self.presentation.borrow().generation();
                let shown_rect = show.rect.map(|r| crate::candlayout::Rect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                });
                let retain = self.retain_for_keypad();
                let svc = self.to_object();
                let cb: cand::ActionCb = Rc::new(move |act| {
                    svc.handle_cand_action(act);
                });
                let was_active = self.active.get();
                let mgr = self.ui_elem_mgr();
                let cand::PresentResult { visible, needs_retry, retained, stale, .. } =
                    self.present_cand(mgr.as_ref(), show, Some(cb), retain);
                let still_valid = (!was_active || self.active.get())
                    && self.presentation.borrow().generation() == ui_gen
                    && comp_keys.as_ref().is_none_or(|(comp_key, ctx_key)| {
                        self.comp.borrow().as_ref().is_some_and(|c| {
                            com_identity_key(&c.composition) == *comp_key && com_identity_key(&c.ctx) == *ctx_key
                        })
                    });
                if needs_retry {
                    if let Some(retry_show) = retained {
                        if let Some((comp_key, ctx_key)) = comp_keys {
                            if self.active.get() && still_valid {
                                *self.layout_retry.borrow_mut() = Some(LayoutRetry {
                                    gate: LayoutRetryGate::new(ui_gen, comp_key, ctx_key, shown_rect),
                                    show: retry_show,
                                });
                            }
                        }
                    }
                } else if let Some(retained_show) = retained {
                    if still_valid {
                        self.set_cand_suspend(CandSuspendState::Active(retained_show));
                    }
                }
                // SEC-SM-01: if presenting an S0 symbol menu failed (non-UILess host with rect == None or D2D draw error),
                // close local modal state immediately so no invisible key-eater can remain; only call `client::release`
                // when no newer K+1 PendingKey is in flight (avoiding demoting K+1's reply to Late).
                // Guard on `!stale && still_valid` so a superseded outer call never tears down a newer S0 menu.
                if !stale && !visible && still_valid && self.comp.borrow().is_none() && self.sel_open.get() {
                    let sel_ctx = self.take_sel_ctx();
                    let release_id = sel_ctx.as_ref().map(ctx_id);
                    drop(sel_ctx);
                    if !client::has_pending_key() {
                        if let Some(id) = release_id {
                            client::release(id);
                        }
                    }
                    self.set_sel_state(false, None);
                    self.page_keys_open.set(false);
                    self.cand_closed();
                }
            }
            ApplyEffect::Show(PopupShow::Hint(shown)) => {
                self.kill_inertia_timer();
                if self.suppresses_d2d_popups() {
                    cand::hide();
                } else {
                    let passes = matches!(shown.hint, Hint::WordResult(_));
                    cand::show_hint(shown);
                    if passes {
                        if let Ok(mut pr) = self.presentation.try_borrow_mut() {
                            pr.hide_at(client::now_ms() + u64::from(modehint::AUTO_HIDE_MS));
                        }
                        self.arm_inertia_timer(modehint::AUTO_HIDE_MS);
                    }
                }
            }
            ApplyEffect::RetainInert => {
                cand::set_waiting(true);
                self.arm_inertia_timer(poll::INERTIA_MS as u32);
            }
            ApplyEffect::Hide => {
                self.kill_inertia_timer();
                cand::hide();
            }
        }
    }

    /// The composition ended or the focus left: no more polls, and a session already asked for will do nothing.
    fn poll_ended(&self) {
        if let Ok(mut p) = self.poller.try_borrow_mut() {
            p.ended();
        }
        if !client::has_pending_key() {
            self.clear_pending_ctx();
        }
        self.poll_sync();
    }

    /// The one place that decides whether this thread goes on waiting for late answers: as long as a key is in flight (docs/spec/windows-tip.md §5.4).
    /// `answered`: the pending flags and the time (µs) of the last answer that was applied, when one was.
    fn settle_inflight(&self, answered: Option<(bool, bool, u64)>) {
        if !client::has_pending_key() {
            self.clear_pending_ctx();
            self.clear_typed_ahead();
            if let Ok(mut p) = self.poller.try_borrow_mut() {
                match answered {
                    Some((pending, pred_pending, t_out)) => p.key_answered(pending, pred_pending, client::now_ms(), t_out, timing::record),
                    None if p.in_pending_key() => p.clear_pending_key(),
                    None => {}
                }
            }
        } else if let Ok(mut p) = self.poller.try_borrow_mut() {
            p.ask_again();
            // A key typed ahead may have gone into flight just now, with its own time to be answered in.
            p.extend_pending_key(client::now_ms());
        }
        self.poll_sync();
    }

    /// Gives the keys in flight up in an edit session of their context, `how` saying what becomes of the composition. An app that refuses the session
    /// keeps the text that is on the screen.
    fn give_up_inflight(&self, ctx: &ITfContext, how: fn(&mut RealPendingKeyPort<'_>)) {
        let tid = self.tid.get();
        let me = ctx_id(ctx);
        let atoms = self.atoms();
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let ctx2 = ctx.clone();
        let granted = doc::request_at(session_site::GIVE_UP_INFLIGHT, ctx, tid, doc::SYNC_WRITE, move |ec| {
            let svc = svc.get();
            how(&mut RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, false));
            Ok(())
        });
        if granted.is_err() {
            self.end_own_composition();
        } else {
            self.cand_closed();
            self.poll_ended();
            self.sync_layout_sink_for_comp();
        }
        self.last_char_kind.set(LastCharKind::Unknown);
        self.sync_openclose_if_idle_ascii();
    }

    /// The timer found the keys in flight out of their time, or the connection broken, and `client::fail_pending_key` gave them up (`process_failed_wait`). An
    /// app that refuses the session keeps the text that is on the screen, and what was typed ahead is lost: nothing of it stays in memory to wait for the app.
    fn end_failed_wait(&self, ctx: &ITfContext) {
        let (me, tid, atoms) = (ctx_id(ctx), self.tid.get(), self.atoms());
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let outcome = Rc::new(Cell::new(None));
        let (o2, ctx2) = (outcome.clone(), ctx.clone());
        let granted = doc::request_at(session_site::GIVE_UP_INFLIGHT, ctx, tid, doc::SYNC_WRITE, move |ec| {
            let mut port = RealPendingKeyPort::new(svc.get(), ec, &ctx2, tid, me, atoms, &sink, spacing_on);
            o2.set(Some(process_failed_wait(&mut port)));
            Ok(())
        });
        match outcome.take().filter(|_| granted.is_ok()) {
            Some(o) => {
                self.finish_pending_key_reap(o, Some(ctx));
                // Unless a key typed ahead found the host again.
                if self.comp.borrow().is_none() && !self.sel_open.get() && !client::has_pending_key() {
                    self.cand_closed();
                    self.poll_ended();
                }
                self.sync_layout_sink_for_comp();
            }
            None => {
                self.end_own_composition();
                self.last_char_kind.set(LastCharKind::Unknown);
                self.sync_openclose_if_idle_ascii();
            }
        }
        if !client::has_pending_key() {
            self.clear_typed_ahead();
        }
    }

    /// Both key entries, before anything lets a key through: `OnTestKeyDown` too, because most apps do not call `OnKeyDown` for a key it lets go.
    fn check_inflight_field(&self, ctx: &ITfContext, usable: bool, password: bool) {
        if !client::has_pending_key() {
            return;
        }
        self.guard_pending_ctx_for_key(ctx);
        if (!usable || password) && client::has_pending_key() {
            self.give_up_inflight(ctx, |p| void_inflight(p));
        }
    }

    /// The service is off or every key passes through (`client::blocked`): text of the keys in flight must not come after the key that is let go now.
    fn drop_inflight_for_passthrough(&self, ctx: Option<&ITfContext>) {
        if !client::has_pending_key() {
            self.clear_typed_ahead();
            return;
        }
        let own = self.pending_ctx.borrow().clone();
        match ctx.filter(|c| own.as_ref().is_some_and(|o| same_com_identity(o, c))) {
            Some(ctx) => self.give_up_inflight(ctx, |p| give_up_for_passthrough(p)),
            None => self.end_own_composition(),
        }
    }

    /// Starts or stops this thread's poll timer to match the poller. Not from inside an edit session's poll (the poller is borrowed there): the next tick does it.
    fn poll_sync(&self) {
        let Ok(mut armed) = self.poller.try_borrow().map(|p| p.armed()) else { return };
        if !armed && !self.poll_timer_armed.get() {
            return;
        }
        // The doorbell's window, before anything is borrowed: making it sends messages, and an App's hook may run inside. Not in an edit session, and not in a
        // click on a window of ours, whose DPI awareness it would take over and give to every tick it brings; the next tick of the timer makes it then.
        if armed && self.active.get() && !poll::in_session() && !poll::in_own_window() {
            crate::bell::ensure();
            // The hook may have ended this wait, deactivated this instance (its window is gone then) or let another one wait.
            let Ok(now) = self.poller.try_borrow().map(|p| p.armed()) else { return };
            armed = now;
        }
        mark_timer_tls_touched();
        let _ = POLLING.try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else { return };
            if armed && slot.is_none() {
                // SAFETY: a thread timer; its procedure is guarded, and this DLL never unloads (`tip::attempted()`).
                let id = unsafe { SetTimer(None, 0, poll::TICK_MS, Some(poll_timer)) };
                if id != 0 {
                    *slot = Some((id, self.to_object()));
                    self.poll_timer_armed.set(true);
                }
            } else if !armed {
                self.poll_timer_armed.set(false);
                // Another instance's timer is not ours to stop.
                let own = slot.take_if(|(_, svc)| std::ptr::eq::<TextService_Impl>(&**svc, self));
                if let Some((id, _svc)) = own {
                    // SAFETY: a timer this thread set.
                    unsafe {
                        let _ = KillTimer(None, id);
                    }
                }
            }
        });
    }

    /// Stops the timer and leaves the wait as it is: what a tick does then was asked for by something else.
    #[cfg(test)]
    fn kill_poll_timer_for_test(&self) {
        if let Some((id, _)) = POLLING.with_borrow(Clone::clone) {
            // SAFETY: a timer this thread set.
            let _ = unsafe { KillTimer(None, id) };
        }
    }

    /// The doorbell rang (docs/spec/windows-tip.md §5.4): the timer's tick, now, if this thread waits for a poll's answer and nothing of ours is on the stack.
    /// Otherwise nothing: the timer asks at its next tick.
    fn bell_rang(&self) -> poll::Ring {
        // `armed` is also true while the answer of a key is waited for, and a key may be in flight before the poller knows (`poll_tick_inner`).
        let armed = self.poller.try_borrow().ok().map(|p| p.armed() && !p.in_pending_key() && !client::has_pending_key());
        let choosing = || poll::choice_waits(self.sel_open.get(), queue_status);
        let ring = crate::bell::gate_ring(armed, poll::frames(), choosing, Instant::now());
        if ring == poll::Ring::Run {
            let t0 = timing::now_us();
            self.poll_tick();
            timing::record(timing::EV_BELL_TICK, t0, timing::now_us());
        } else {
            timing::diag_value(timing::EV_BELL_DROPPED, ring as u64);
        }
        ring
    }

    /// The poll timer fired: when the poller says so, ask for an asynchronous edit session on the context the composition lives in; the poll and the write
    /// happen inside it (`poll_session`), now if the app grants it at once, else when it runs it.
    ///
    /// A row the tick brought is drawn here and not left to the present timer, when this tick is the only layer of ours on the stack. Inside another layer (an
    /// App that runs its message loop in a call of ours) the outer one may be about to draw an older row over it, so there the timer draws it, afterwards.
    fn poll_tick(&self) {
        let _frame = poll::Frame::enter();
        self.poll_tick_inner();
        // What was clicked or typed while the tick waited for its answer was meant for the old row: the present timer, which comes after all input, draws then.
        let draws = poll::frames() == 1 && self.presentation.try_borrow().is_ok_and(|p| p.has_due());
        if draws && !poll::choice_waits(self.sel_open.get(), queue_status) {
            // Before the drawing, which may set it again. With no row due it stays: it also carries the deferred taskbar sync.
            self.kill_present_timer();
            self.flush_timed(timing::EV_PRESENT_DIRECT);
        }
        // Flush any deferred taskbar sync on EVERY poll_tick exit path (`in_pending_key()`, `req == None`, and normal `poll_session`), strictly outside
        // `DoEditSession`: a tick inside a session (see above) leaves it to the present timer.
        if poll::in_session() {
            self.note_langbar_sync_if_mismatched();
        } else {
            self.flush_pending_langbar_sync();
        }
    }

    fn poll_tick_inner(&self) {
        // In use: this tick fires inside the very session that asks (`poll_session` holds the poller throughout). The next tick asks.
        let Ok(in_pending_key) = self.poller.try_borrow().map(|p| p.in_pending_key()) else { return };
        if in_pending_key {
            let peek = client::peek_pending_key();
            match peek {
                PeekPending::None => {
                    self.settle_inflight(None);
                    if self.comp.borrow().is_none() {
                        self.clear_anchor_cache();
                        self.clear_layout_retry();
                        self.schedule_layout_unadvise();
                    }
                }
                PeekPending::Waiting => {}
                // No answer to write: given up now, not when the app grants a session, so that no key stays in memory past its time.
                PeekPending::Expired | PeekPending::Broken => {
                    client::fail_pending_key(peek);
                    let ctx = self.pending_ctx.borrow().clone();
                    match ctx {
                        Some(ctx) => self.end_failed_wait(&ctx),
                        None => self.end_own_composition(),
                    }
                }
                PeekPending::Ready => {
                    let ctx = self.pending_ctx.borrow().clone();
                    let Some(ctx) = ctx else {
                        self.end_own_composition();
                        return;
                    };
                    let req = match self.poller.try_borrow_mut() {
                        Ok(mut p) => p.tick_pending_key(client::now_ms()),
                        Err(_) => None,
                    };
                    if let Some(req) = req {
                        let svc = self.to_object();
                        let ctx2 = ctx.clone();
                        let asked = doc::request_at(session_site::POLL_INFLIGHT, &ctx, self.tid.get(), doc::ASYNC_WRITE, move |ec| {
                            svc.pending_key_session(ec, req, &ctx2);
                            Ok(())
                        });
                        if asked.is_err() {
                            if let Ok(mut p) = self.poller.try_borrow_mut() {
                                p.refused();
                            }
                        }
                    }
                    self.poll_sync();
                }
            }
            return;
        }
        // A key is in flight and the poller does not know it: the key timed out and `OnKeyDown` has not come to `enter_pending_key` yet, or a key that timed out
        // inside an outer layer had its wait ended by that layer's `key_answered`. A poll now would read that key's answer as its own and the connection would
        // be given up. In an outer layer the key's own handling goes on after us; as the only layer nobody else will, so the wait for the answer starts here.
        // An instance that is not active any more has no key: that one is another instance's on this thread, and this one's wait ends in `tick`.
        if self.active.get() && client::has_pending_key() {
            if poll::frames() == 1 {
                if let Ok(mut p) = self.poller.try_borrow_mut() {
                    p.enter_pending_key(client::now_ms());
                }
                self.poll_sync();
            }
            return;
        }
        let comp = self.comp.borrow().clone();
        let req = match self.poller.try_borrow_mut() {
            Ok(mut p) => p.tick(
                client::now_ms(),
                comp.as_ref().map(|c| c.composition.as_raw() as usize),
                self.sel_open.get() && client::config().is_none_or(|c| !matches!(c.layout, 2 | 3)),
            ),
            Err(_) => None,
        };
        if let (Some(req), Some(c)) = (req, comp) {
            let expected_ui_gen = self.presentation.borrow().generation();
            let svc = self.to_object();
            let asked = doc::request_at(session_site::POLL, &c.ctx, self.tid.get(), doc::ASYNC_WRITE, move |ec| {
                svc.poll_session(ec, req, expected_ui_gen);
                Ok(())
            });
            if asked.is_err() {
                // The app refused the session: the next tick may ask again.
                if let Ok(mut p) = self.poller.try_borrow_mut() {
                    p.refused();
                }
            }
        }
        self.poll_sync();
    }

    /// The edit session `poll_tick` asked for, on the context of the keys in flight then. It may run late: keys sent behind them since then change
    /// nothing, but the wait it was asked in must still be on, and in this context.
    fn pending_key_session(&self, ec: u32, req: poll::Req, ctx: &ITfContext) {
        let same_ctx = self.pending_ctx.borrow().as_ref().is_some_and(|c| same_com_identity(c, ctx));
        let ok = self.poller.try_borrow_mut().is_ok_and(|mut p| p.begin_pending_key_session(&req));
        if !ok || !same_ctx || !client::has_pending_key() {
            return;
        }
        let sink: ITfCompositionSink = self.to_interface();
        let mut port = RealPendingKeyPort::new(
            self,
            ec,
            ctx,
            self.tid.get(),
            ctx_id(ctx),
            self.atoms(),
            &sink,
            self.cjk_spacing_active(),
        );
        let outcome = process_pending_timer_reap(&mut port);
        self.finish_pending_key_reap(outcome, Some(ctx));
        self.note_langbar_sync_if_mismatched();
    }

    fn finish_pending_key_reap(&self, outcome: TimerReapOutcome<PopupShow>, ctx: Option<&ITfContext>) {
        match outcome {
            TimerReapOutcome::Applied(applied) => {
                self.page_keys_open.set(applied.page_keys_open);
                self.set_sel_state(applied.sel_open, ctx);
                let comp_open = self.comp.borrow().is_some();
                if !comp_open
                    && self.sel_open.get()
                    && (!self.keyboard_open() || ctx.is_some_and(|c| self.is_ascii_mode(c)))
                {
                    // Runs inside the ASYNC_WRITE pending-reap edit session: release host & clear local state now,
                    // and defer UI teardown via `cand::hide_later()` so `EndUIElement` stays strictly outside edit sessions.
                    let sel_ctx = self.take_sel_ctx();
                    let release_id = sel_ctx.as_ref().map(ctx_id).or_else(|| ctx.map(ctx_id));
                    drop(sel_ctx);
                    if let Some(id) = release_id {
                        client::release(id);
                    }
                    self.page_keys_open.set(false);
                    self.set_sel_state(false, None);
                    self.invalidate_presentation();
                    self.kill_inertia_timer();
                    if let Ok(mut pr) = self.presentation.try_borrow_mut() {
                        pr.clear_inertia();
                    }
                    cand::hide_later();
                } else {
                    // What was queued for the screen before this answer is out of date. The generation is taken now: keys sent since the session was
                    // asked for do not stop this answer from being shown.
                    self.invalidate_presentation();
                    let ui_gen = self.presentation.borrow().generation();
                    self.schedule_poll_action(ui_gen, applied.action);
                }
                self.settle_inflight(Some((applied.pending && comp_open, applied.pred_pending && comp_open, applied.t_out)));
                if !comp_open {
                    self.clear_anchor_cache();
                    self.clear_layout_retry();
                    self.schedule_layout_unadvise();
                    self.sync_openclose_if_idle_ascii();
                }
            }
            TimerReapOutcome::StillPending => {
                self.poll_sync();
            }
            TimerReapOutcome::Failed | TimerReapOutcome::ApplyFailed => {
                self.page_keys_open.set(false);
                self.set_sel_state(false, None);
                self.invalidate_presentation();
                self.kill_inertia_timer();
                if let Ok(mut pr) = self.presentation.try_borrow_mut() {
                    pr.clear_inertia();
                }
                self.clear_anchor_cache();
                self.clear_layout_retry();
                cand::hide_later();
                self.poll_ended();
                self.schedule_layout_unadvise();
                self.sync_openclose_if_idle_ascii();
            }
            TimerReapOutcome::NoPending => {
                self.settle_inflight(None);
                if self.comp.borrow().is_none() {
                    self.schedule_layout_unadvise();
                }
            }
        }
    }

    fn poll_session(&self, ec: u32, req: poll::Req, expected_ui_gen: u64) {
        if let Ok(mut p) = self.poller.try_borrow_mut() {
            p.session(req, &mut PollSession { ec, svc: self, expected_ui_gen, t_out: Cell::new(0) });
        }
        self.note_langbar_sync_if_mismatched();
    }

    /// The core's candidate window / prediction row is gone, or the composition it belonged to ended.
    fn cand_closed(&self) {
        self.page_keys_open.set(false);
        self.set_sel_state(false, None);
        self.invalidate_presentation();
        self.clear_layout_retry();
        self.clear_cand_suspend();
        self.kill_inertia_timer();
        if let Ok(mut pr) = self.presentation.try_borrow_mut() {
            pr.clear_inertia();
        }
        cand::hide();
    }

    /// Zero-`SYNC_WRITE` teardown of an open S0 symbol menu (`comp.is_none()`): releases the host context
    /// owning `sel_ctx` (or `fallback_ctx`), clears `sel_open`/`sel_ctx`, and hides candidate UI (SEC-SM-03).
    fn release_s0_sel_if_open(&self, fallback_ctx: Option<&ITfContext>) {
        let sel_ctx = self.take_sel_ctx();
        let was_open = self.sel_open.get();
        if !was_open && sel_ctx.is_none() {
            return;
        }
        let release_id = sel_ctx.as_ref().map(ctx_id).or_else(|| fallback_ctx.map(ctx_id));
        drop(sel_ctx);
        if let Some(id) = release_id {
            client::release(id);
        }
        self.set_sel_state(false, None);
        self.cand_closed();
    }

    fn cjk_spacing_active(&self) -> bool {
        self.active.get()
            && client::last_config().is_some_and(|c| c.cjk_spacing)
            && !cjk_spacing::host_excluded()
            && appinfo::process_info().is_some_and(|i| !i.privacy_blocked)
    }

    fn ascii_on_cfg(&self) -> bool {
        ascii_on_last_config()
    }

    fn focused_dim(&self) -> Option<ITfDocumentMgr> {
        let mgr = self.thread_mgr.borrow().clone();
        if let Some(m) = mgr {
            // SAFETY: live interface; `thread_mgr` borrow dropped before COM call.
            if let Ok(d) = unsafe { m.GetFocus() } {
                return Some(d);
            }
        }
        self.last_focus_dim.borrow().clone()
    }

    /// The document that holds the TSF focus right now. Unlike `focused_dim` it never falls back to the last one:
    /// Windows reports `OnSetFocus(NULL)` as soon as a window is left, and what is written then belongs to no document.
    fn tsf_focus_dim(&self) -> Option<ITfDocumentMgr> {
        let mgr = self.thread_mgr.borrow().clone()?;
        // SAFETY: live interface; `thread_mgr` borrow dropped before COM call.
        unsafe { mgr.GetFocus() }.ok()
    }

    /// Files an `OPENCLOSE = 0` that this text service did not write. It becomes the English choice of a document only
    /// where the user can have made it (`should_record_external_english` on the document that holds the TSF focus);
    /// anything else is kept as `unattributed_close`. Returns the document that took it.
    fn take_external_close(&self, thread_unfocused: bool) -> Option<ITfDocumentMgr> {
        let dim = self.tsf_focus_dim().filter(|d| should_record_external_english(self.is_seen_dim(d), thread_unfocused));
        if let Some(d) = dim.as_ref() {
            self.add_ascii_dim(d);
        }
        self.unattributed_close.set(dim.is_none());
        dim
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.get()
    }

    /// Returns the focused document's active view window if it is a live `HWND` on this UI thread.
    pub(crate) fn popup_owner_hwnd(&self) -> Option<HWND> {
        let dim = self.focused_dim()?;
        // SAFETY: live `ITfDocumentMgr` / `ITfContext` / `ITfContextView`; zero `RefCell` borrow held across COM calls.
        unsafe {
            let ctx = dim.GetTop().ok()?;
            let view = ctx.GetActiveView().ok()?;
            let hwnd = view.GetWnd().ok()?;
            if !hwnd.is_invalid() && IsWindow(Some(hwnd)).as_bool() && GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId() {
                Some(hwnd)
            } else {
                None
            }
        }
    }

    fn is_seen_dim(&self, dim: &ITfDocumentMgr) -> bool {
        self.seen_dims.borrow().iter().any(|x| same_com_identity(x, dim))
    }

    fn toggle_ascii_dim(&self, dim: &ITfDocumentMgr) -> bool {
        let mut dims = self.ascii_dims.borrow_mut();
        if let Some(pos) = dims.iter().position(|x| same_com_identity(x, dim)) {
            dims.remove(pos);
            false
        } else {
            dims.push(dim.clone());
            true
        }
    }

    fn add_ascii_dim(&self, dim: &ITfDocumentMgr) {
        let mut dims = self.ascii_dims.borrow_mut();
        if !dims.iter().any(|x| same_com_identity(x, dim)) {
            dims.push(dim.clone());
        }
    }

    fn remove_ascii_dim(&self, dim: &ITfDocumentMgr) -> bool {
        let mut dims = self.ascii_dims.borrow_mut();
        if let Some(pos) = dims.iter().position(|x| same_com_identity(x, dim)) {
            dims.remove(pos);
            true
        } else {
            false
        }
    }

    fn current_ascii_mode(&self) -> bool {
        !self.keyboard_open() || self.focused_dim().is_some_and(|d| self.is_ascii_dim(&d))
    }

    fn show_idle_mode_hint(&self, ctx: &ITfContext, ascii: bool) {
        if self.suppresses_d2d_popups() {
            return;
        }
        let target = Rc::new(Cell::new(None));
        let (t2, ctx2) = (target.clone(), ctx.clone());
        let granted = doc::request(ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
            t2.set(modehint::capture_from_context(ec, &ctx2, None));
            Ok(())
        });
        if granted.is_ok() {
            if let Some(hint_target) = target.take() {
                self.show_mode_hint(hint_target, ascii);
            }
        }
    }

    fn maybe_show_passthrough_idle_hint(&self, ctx: &ITfContext, vk: u32, mods: Mods, ascii: bool) {
        if !keys::is_typing_key(vk, mods) {
            return;
        }
        let shift_toggle_on = client::last_config().is_some_and(|c| c.shift_toggle);
        let composing_now = self.comp.borrow().is_some() || self.sel_open.get() || client::has_pending_key();
        if self.idle_hint.borrow_mut().on_typing_key(shift_toggle_on, composing_now, client::now_ms()) {
            self.show_idle_mode_hint(ctx, ascii);
        }
    }

    /// Registers the taskbar mode indicator button (`GUID_LBI_INPUTMODE`) when permitted by `S6`.
    /// Must be called ONLY after `TF_TMAE_SECUREMODE` early-exit and after `self.advise()` succeeds.
    fn register_langbar(&self, mgr: &ITfThreadMgr) {
        if !langbar::process_may_register_langbar() {
            return;
        }
        let Ok(lbm) = mgr.cast::<ITfLangBarItemMgr>() else {
            return;
        };
        let initial_ascii = self.current_ascii_mode();
        let initial_simplified = client::last_config().is_some_and(|c| c.simplified_output);
        let btn = ComObject::new(LangBarButton::new(self.to_object(), initial_ascii, initial_simplified));
        let item: ITfLangBarItem = btn.to_interface::<ITfLangBarItemButton>().into();
        // Zero `RefCell` borrows held across `AddItem`, because TSF synchronously calls `GetInfo`/`GetStatus`/`GetIcon`/`AdviseSink`.
        // SAFETY: live `ITfLangBarItemMgr` and live COM `ITfLangBarItem`.
        let added = unsafe { lbm.AddItem(&item) };
        if added.is_ok() {
            btn.register_thread_active();
            *self.langbar.borrow_mut() = Some(btn);
        } else {
            // Rollback on failure: break reference cycle back to `TextService` immediately (S9).
            btn.detach();
        }
    }

    /// Zero-syscall read of the live taskbar button's cached `simplified` state.
    fn cached_langbar_simplified(&self) -> Option<bool> {
        self.langbar
            .try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().and_then(|b| b.cached_simplified()))
    }

    /// Zero-syscall read of the live taskbar button's cached `full_width` state.
    fn cached_langbar_full_width(&self) -> Option<bool> {
        self.langbar
            .try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().and_then(|b| b.cached_full_width()))
    }

    /// `OnTestKeyDown` handler for idle English (`!open` or `ascii_mode && !composing`) `Shift+Space`
    /// and printable full-width output (`SEC-01`, `SEC-05`).
    /// Returns `Some(true/false)` if handled here, or `None` to fall through to existing logic.
    fn test_key_down_idle_english_fw(&self, ctx: &ITfContext, vk: u32, raw_mods: Mods) -> Option<bool> {
        if is_shift_space(vk, raw_mods) {
            if !self.idle_english_fw_pre_gate(ctx) {
                return Some(false);
            }
            // SEC-01: fail-closed `SYNC_READ` `privacy_gate::sample_context` BEFORE `client::ready()`
            // so `IS_PASSWORD` / `IS_NUMERIC_PIN` / `FAIL_CLOSED` fields never wake the host or claim `Shift+Space`.
            let sampled = Rc::new(Cell::new(None));
            let (s2, ctx2) = (sampled.clone(), ctx.clone());
            let granted = doc::request(ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
                // SAFETY: `ec` is the active read edit session for `ctx2`.
                let verdict = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, None) };
                s2.set(Some(verdict));
                Ok(())
            });
            if !idle_english_shift_space_privacy_ok(granted.is_ok(), sampled.get()) {
                return Some(false);
            }
            if !client::ready() {
                return Some(false);
            }
            self.sync_langbar_if_simplified_mismatched();
            let allowed = client::config().is_some_and(|c| c.key_scheme == 1 && c.layout <= 1);
            return Some(allowed);
        }
        if self.is_full_width_ctx(ctx) && keys::idle_english_full_width_char(vk, raw_mods).is_some() {
            if !self.idle_english_fw_pre_gate(ctx) {
                return Some(false);
            }
            self.idle_fw_claimed.set(Some((vk, mods_to_bits(raw_mods))));
            return Some(true);
        }
        None
    }

    /// `OnKeyDown` handler for idle English (`!open` or `ascii_mode && !composing`) `Shift+Space`
    /// and printable full-width output (`SEC-01`, `SEC-05`).
    /// Returns `Some(true/false)` if handled here, or `None` to fall through to existing logic.
    fn key_down_idle_english_fw(&self, ctx: &ITfContext, vk: u32, raw_mods: Mods) -> Option<bool> {
        let claimed = self.idle_fw_claimed.take();
        if is_shift_space(vk, raw_mods) {
            if !self.idle_english_fw_pre_gate(ctx) {
                return Some(false);
            }
            // SEC-01: fail-closed `SYNC_READ` `privacy_gate::sample_context` + caret target capture BEFORE `client::ready()`.
            let sampled = Rc::new(Cell::new(None));
            let target = Rc::new(Cell::new(None));
            let (s2, t2, ctx2) = (sampled.clone(), target.clone(), ctx.clone());
            let granted = doc::request(ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
                // SAFETY: `ec` is the active read edit session for `ctx2`.
                let verdict = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, None) };
                s2.set(Some(verdict));
                if !verdict.blocks_hint() {
                    t2.set(modehint::capture_from_context(ec, &ctx2, None));
                }
                Ok(())
            });
            if !idle_english_shift_space_privacy_ok(granted.is_ok(), sampled.get()) {
                return Some(false);
            }
            // SEC-05: cold-start `key_down` (skipping `test_key_down`) must connect and check live `cfg` before toggling.
            if !client::ready() {
                return Some(false);
            }
            if !client::config().is_some_and(|c| c.key_scheme == 1 && c.layout <= 1) {
                return Some(false);
            }
            let cur_fw = self.is_full_width_ctx(ctx);
            let me = ctx_id(ctx);
            if let Reply::Out(o) = client::set_full_width(me, !cur_fw) {
                if !o.core_error && self.active.get() {
                    let _ = self.set_full_width_ctx(ctx, o.full_width, Some(o.config_gen));
                    client::flush_pending_full_width_clears();
                    self.sync_langbar_icon(false);
                    if let Some(adopted_fw) = full_width_out_adopted(client::config(), o.config_gen, o.full_width) {
                        if let Some(hint_target) = target.take() {
                            self.show_full_width_hint(hint_target, adopted_fw);
                        }
                    }
                }
            }
            return Some(true);
        }
        if self.is_full_width_ctx(ctx) {
            if let Some((full_ch, half_ch)) = keys::idle_english_full_width_char(vk, raw_mods) {
                let pre_gate_ok = self.idle_english_fw_pre_gate(ctx);
                if !pre_gate_ok {
                    if !idle_fw_pre_gate_fail_needs_half_fallback(claimed, vk, mods_to_bits(raw_mods)) {
                        return Some(false);
                    }
                }
                // If `OnTestKeyDown` claimed this char and the field flipped to `ES_PASSWORD` before `OnKeyDown`,
                // route through `insert_idle_english_fw_char` with `(half_ch, half_ch)` so IMM32/CUAS never
                // loses the key while guaranteeing zero full-width characters enter a password field.
                let emit_full = if pre_gate_ok { full_ch } else { half_ch };
                let tid = self.tid.get();
                let svc = self.to_object();
                let ctx2 = ctx.clone();
                let ok = Rc::new(Cell::new(false));
                let blocked = Rc::new(Cell::new(!pre_gate_ok));
                let (ok2, b2) = (ok.clone(), blocked.clone());
                let granted = doc::request_at(session_site::IDLE_ENGLISH_FULL_WIDTH, ctx, tid, doc::SYNC_WRITE, move |ec| {
                    let svc = svc.get();
                    let mut kind = svc.last_char_kind.get();
                    match doc::insert_idle_english_fw_char(ec, &ctx2, emit_full, half_ch, &mut kind) {
                        Ok(was_blocked) => {
                            svc.last_char_kind.set(kind);
                            ok2.set(true);
                            if was_blocked {
                                b2.set(true);
                            }
                            Ok(())
                        }
                        Err(e) => {
                            svc.last_char_kind.set(LastCharKind::Unknown);
                            Err(e)
                        }
                    }
                });
                if let Err(e) = &granted {
                    self.last_char_kind.set(LastCharKind::Unknown);
                    timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
                } else if blocked.get() {
                    // Field transitioned to Password/PIN/FailClosed: downgrade this context to half-width immediately.
                    let _ = self.set_full_width_ctx(ctx, false, None);
                    client::set_full_width_if_connected(ctx_id(ctx), false);
                    self.sync_langbar_icon(false);
                }
                return Some(granted.is_ok() && ok.get());
            }
        }
        None
    }

    /// Current focused context's full-width state for `langbar.rs` right-click menu & tooltip.
    pub(crate) fn current_full_width_for_menu(&self) -> bool {
        let Some(dim) = self.focused_dim() else {
            let _ = self.sync_full_width_generations();
            return false;
        };
        // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
        let Ok(ctx) = (unsafe { dim.GetTop() }) else {
            let _ = self.sync_full_width_generations();
            return false;
        };
        self.is_full_width_ctx(&ctx)
    }

    /// Taskbar right-click menu handler for `MenuCmd::ToggleFullWidth` (`SEC-01`, `SEC-04`).
    /// Guarded by `has_pending_key`, `context_usable`, `privacy_blocked`, `classify_context_edit != Password`,
    /// and fail-closed `SYNC_READ` `privacy_gate::sample_context` before any pipe IPC.
    pub(crate) fn toggle_full_width_from_langbar(&self) {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::LANGBAR);
        if should_ignore_langbar_ascii_toggle(self.active.get(), client::blocked(), client::has_pending_key()) {
            return;
        }
        let Some(dim) = self.focused_dim() else {
            return;
        };
        // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
        let Ok(ctx) = (unsafe { dim.GetTop() }) else {
            return;
        };
        if !context_usable(&ctx) {
            return;
        }
        if !self.idle_english_fw_pre_gate(&ctx) {
            return;
        }
        let sampled = Rc::new(Cell::new(None));
        let target = Rc::new(Cell::new(None));
        let (s2, t2, ctx2) = (sampled.clone(), target.clone(), ctx.clone());
        let svc = self.to_object();
        let granted = doc::request(&ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
            let svc = svc.get();
            let comp_owned = svc.comp.try_borrow().ok().and_then(|slot| slot.clone());
            let matching_comp = comp_owned
                .filter(|c| same_com_identity(&c.ctx, &ctx2))
                .map(|c| c.composition);
            let comp_range = matching_comp.as_ref().and_then(|comp| {
                // SAFETY: live composition verified to belong to `ctx2` in `ec`.
                unsafe { comp.GetRange().ok() }
            });
            // SAFETY: `ec` is the active read edit session for `ctx2`.
            let verdict = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
            s2.set(Some(verdict));
            if !verdict.blocks_hint() {
                t2.set(modehint::capture_from_context(ec, &ctx2, matching_comp.as_ref()));
            }
            Ok(())
        });
        if !idle_english_shift_space_privacy_ok(granted.is_ok(), sampled.get()) {
            return;
        }
        if !client::ready() {
            return;
        }
        if !client::config().is_some_and(|c| c.key_scheme == 1 && c.layout <= 1) {
            return;
        }
        let cur_fw = self.is_full_width_ctx(&ctx);
        let me = ctx_id(&ctx);
        if let Reply::Out(o) = client::set_full_width(me, !cur_fw) {
            if !o.core_error && self.active.get() {
                let _ = self.set_full_width_ctx(&ctx, o.full_width, Some(o.config_gen));
                client::flush_pending_full_width_clears();
                self.sync_langbar_icon(true);
                if let Some(adopted_fw) = full_width_out_adopted(client::config(), o.config_gen, o.full_width) {
                    if let Some(hint_target) = target.take() {
                        self.show_full_width_hint(hint_target, adopted_fw);
                    }
                }
            }
        }
    }

    /// Synchronizes the taskbar icon and tooltip with the focused document's current mode (zero borrow across `OnUpdate`).
    pub(crate) fn sync_langbar_icon(&self, force_notify: bool) {
        self.langbar_sync_pending.set(false);
        let btn = self.langbar.try_borrow().ok().and_then(|slot| slot.clone());
        if let Some(btn) = btn {
            let simplified = client::last_config().is_some_and(|c| c.simplified_output);
            let full_width = self.current_full_width_for_menu();
            btn.sync_state(self.current_ascii_mode(), simplified, full_width, force_notify);
        }
    }

    /// Shows any deferred full-width mode-hint popup ONLY if the focused context, connection, and
    /// config generation that produced it are still live and valid (strictly outside `DoEditSession`).
    fn flush_pending_fw_hint(&self) {
        if let Some((target, on, saved_ctx_id, saved_conn_gen, saved_cfg_gen)) =
            self.pending_fw_hint.try_borrow_mut().ok().and_then(|mut s| s.take())
        {
            let ctx_matches = self.focused_dim().is_some_and(|dim| {
                // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
                unsafe { dim.GetTop() }
                    .ok()
                    .is_some_and(|ctx| ctx_id(&ctx) == saved_ctx_id && self.is_full_width_ctx(&ctx) == on)
            });
            if ctx_matches
                && client::conn_gen() == saved_conn_gen
                && full_width_out_adopted(client::config(), saved_cfg_gen, on) == Some(on)
            {
                self.show_full_width_hint(target, on);
            }
        }
    }

    /// Zero-syscall mismatch check against `client::last_config().simplified_output` AND the focused
    /// context's `full_width` state; also flushes any pending full-width mode-hint or queued host clears.
    /// MUST be called strictly outside `DoEditSession` with zero `RefCell` borrows held.
    fn sync_langbar_if_simplified_mismatched(&self) {
        self.flush_pending_fw_hint();
        client::flush_pending_full_width_clears();
        let latest_simp = client::last_config().is_some_and(|c| c.simplified_output);
        let latest_fw = self.current_full_width_for_menu();
        let was_pending = self.langbar_sync_pending.replace(false);
        if was_pending
            || langbar_state_mismatched(
                self.cached_langbar_simplified(),
                latest_simp,
                self.cached_langbar_full_width(),
                latest_fw,
            )
        {
            self.sync_langbar_icon(false);
        }
    }

    /// Whether anything waits for the taskbar: a sync of the icon, a hint for full-width text, a state to clear at the host. A key and a click see to it at
    /// their end; for what an asynchronous session leaves waiting the present timer is set (`note_langbar_sync_if_mismatched`). Two things could lose that
    /// timer, and both keep it: firing inside a session (`flush_presentation`, `edit_session_over`), and a row that is taken back (`invalidate_presentation`).
    fn taskbar_waits(&self) -> bool {
        self.langbar_sync_pending.get() || self.pending_fw_hint.try_borrow().ok().is_some_and(|s| s.is_some()) || client::has_pending_fw_clears()
    }

    fn set_timer_for_taskbar(&self) {
        if self.taskbar_waits() && !self.present_timer_armed.get() {
            let _ = self.arm_present_timer();
        }
    }

    /// Records a deferred taskbar sync inside `DoEditSession` (zero COM `OnUpdate` / zero registry / zero `RefCell` borrows held across calls).
    /// Arms `PRESENT_TIMER` if a deferred UI sync or pending full-width hint is waiting so async sessions
    /// always flush outside `DoEditSession` even when `RowAction` is `Keep`.
    fn note_langbar_sync_if_mismatched(&self) {
        let latest_simp = client::last_config().is_some_and(|c| c.simplified_output);
        let latest_fw = self.current_full_width_for_menu();
        if langbar_state_mismatched(
            self.cached_langbar_simplified(),
            latest_simp,
            self.cached_langbar_full_width(),
            latest_fw,
        ) {
            self.langbar_sync_pending.set(true);
        }
        self.set_timer_for_taskbar();
    }

    /// Flushes `langbar_sync_pending`, `pending_fw_hint`, and queued host full-width clears strictly
    /// outside `DoEditSession` with zero `RefCell` borrows held.
    fn flush_pending_langbar_sync(&self) {
        self.flush_pending_fw_hint();
        client::flush_pending_full_width_clears();
        let latest_simp = client::last_config().is_some_and(|c| c.simplified_output);
        let latest_fw = self.current_full_width_for_menu();
        if self.langbar_sync_pending.replace(false)
            && langbar_state_mismatched(
                self.cached_langbar_simplified(),
                latest_simp,
                self.cached_langbar_full_width(),
                latest_fw,
            )
        {
            self.sync_langbar_icon(false);
        }
    }

    /// Shared authorization & eligibility gate for `Ctrl+Alt+G` (runs in `test_key_down`, `key_down`, and
    /// `preserved_key`, strictly before repeat suppression and without calling `client::ready()`).
    fn is_simplified_hotkey_eligible(&self, ctx: &ITfContext) -> bool {
        if !client::may_connect()
            || !client::may_menu_action()
            || !client::allow_learning_process()
            || client::version_mismatch()
        {
            return false;
        }
        // SAFETY: live `ITfContext`; read-only TSF view/window query (zero `SendMessage`, zero `RefCell` borrows held).
        let edit_kind = unsafe { crate::privacy_gate::classify_context_edit(ctx) };
        simplified_hotkey_eligible(true, true, true, false, edit_kind)
    }

    /// Handles `Ctrl+Alt+G` from either `OnPreservedKey` (native TSF hosts) or `key_down` (IMM32/CUAS fallback),
    /// with zero `RefCell` borrows held across COM or pipe calls.
    fn handle_simplified_hotkey_down(&self, ctx: &ITfContext, lparam_repeat: bool) -> Result<bool> {
        let now = client::now_ms();
        // Only an already-latched press (which previously passed eligibility + SYNC_READ in this focus) may
        // short-circuit before SYNC_READ; an unlatched `lparam_repeat` still runs SYNC_READ so PASSWORD_OR_PIN
        // / FAIL_CLOSED contexts never eat or latch on autorepeat.
        let held_repeat = is_simplified_hotkey_held(self.simplified_hotkey_held.get(), now);
        match decide_simplified_hotkey_key_down(
            self.is_simplified_hotkey_eligible(ctx),
            held_repeat,
        ) {
            SimplifiedHotkeyKeyDownAction::IneligiblePass => {
                self.simplified_hotkey_held.set(None);
                self.last_char_kind.set(LastCharKind::Unknown);
                return Ok(false);
            }
            SimplifiedHotkeyKeyDownAction::RepeatEat => {
                self.simplified_hotkey_held.set(Some(now));
                return Ok(true);
            }
            SimplifiedHotkeyKeyDownAction::ProceedToPrivacyGate => {}
        }
        // Fail-closed SYNC_READ privacy gate + best-effort caret target capture strictly before any pipe IPC.
        let sampled = Rc::new(Cell::new(None));
        let target = Rc::new(Cell::new(None));
        let (s2, t2, ctx2) = (sampled.clone(), target.clone(), ctx.clone());
        let svc = self.to_object();
        let granted = doc::request(ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
            let svc = svc.get();
            // Clone `Comp` out of `self.comp` BEFORE any COM call (`same_com_identity` / `GetRange`).
            let comp_owned = svc.comp.try_borrow().ok().and_then(|slot| slot.clone());
            let matching_comp = comp_owned
                .filter(|c| same_com_identity(&c.ctx, &ctx2))
                .map(|c| c.composition);
            let comp_range = matching_comp.as_ref().and_then(|comp| {
                // SAFETY: live composition verified to belong to `ctx2` in `ec`.
                unsafe { comp.GetRange().ok() }
            });
            // SAFETY: `ec` is the active read edit session for `ctx2`.
            let verdict = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
            s2.set(Some(verdict));
            if !verdict.blocks_hint() {
                t2.set(modehint::capture_from_context(ec, &ctx2, matching_comp.as_ref()));
            }
            Ok(())
        });
        let privacy = eval_simplified_hotkey_privacy(granted.is_ok(), sampled.get());
        if let Some(sens) = privacy.field_sensitive {
            self.last_field_sensitive.set(sens);
        }
        self.last_field_blocks_cand.set(!privacy.allow_toggle);
        if privacy.reset_last_char_kind {
            self.last_char_kind.set(LastCharKind::Unknown);
        }
        match decide_simplified_hotkey_post_privacy(privacy.allow_toggle, lparam_repeat) {
            SimplifiedHotkeyPostPrivacyAction::DenyPass => {
                self.simplified_hotkey_held.set(None);
                return Ok(false);
            }
            SimplifiedHotkeyPostPrivacyAction::RepeatEatNoIpc => {
                self.simplified_hotkey_held.set(Some(now));
                return Ok(true);
            }
            SimplifiedHotkeyPostPrivacyAction::ToggleAndEat => {}
        }
        // Latch before IPC so held autorepeat or any duplicate OnKeyDown delivery is eaten without double-toggling.
        self.simplified_hotkey_held.set(Some(now));
        // All security/privacy gates passed: toggle via host (zero RefCell borrows held).
        // Return Ok(true) even if `menu_action_with_prev` returns `None` so IMM32/CUAS matches `test_key_down`.
        match client::menu_action_with_prev(shanjie_win_proto::MenuAction::ToggleSimplifiedOutput) {
            Some((prev_simplified, cfg)) => {
                if self.active.get() {
                    self.sync_langbar_icon(true);
                    if should_show_simplified_popup(prev_simplified, cfg.simplified_output) {
                        if let Some(hint_target) = target.take() {
                            self.show_simplified_hint(hint_target, cfg.simplified_output);
                        }
                    }
                }
            }
            None => {
                if self.active.get() {
                    self.sync_langbar_if_simplified_mismatched();
                }
            }
        }
        Ok(true)
    }

    /// Single choke point enforcing Invariant 3 (`WIN-PUNCT-KEYPAD-1` §2.2), called strictly outside edit sessions:
    /// hides the floating keypad and either resumes a `CandSuspendState::Suspended(show)` snapshot (only when
    /// `allow_resume == true` and all focus/open/non-blocking/non-password preconditions pass) or drops/zeroes it
    /// and tears down any orphaned `comp.is_some() && sel_open` composition via `end_own_composition()`.
    ///
    /// It draws without `apply_row_action`, so without a `poll::Frame` of its own: every caller with `allow_resume` is inside a key or a click on the keypad,
    /// which have one. A new such caller from anywhere else needs one too.
    fn close_keypad_and_maybe_resume_cand(&self, allow_resume: bool, ctx: Option<&ITfContext>) -> bool {
        struct RealCloseKeypadPort<'a> {
            svc: &'a TextService_Impl,
            ctx: Option<&'a ITfContext>,
            before_active: bool,
            before_gen: u64,
            before_comp_keys: Option<(usize, usize)>,
            resume_superseded: bool,
        }
        impl CloseKeypadPort<cand::Show> for RealCloseKeypadPort<'_> {
            fn hide_keypad(&mut self) {
                keypad::hide();
            }
            fn take_suspended(&mut self) -> Option<cand::Show> {
                self.svc.take_suspended_cand()
            }
            fn drop_show(&mut self, show: cand::Show) {
                drop(show);
            }
            fn can_resume_cand(&self, allow_resume: bool) -> bool {
                allow_resume
                    && self.svc.active.get()
                    && !self.svc.thread_unfocused.get()
                    && !keyboard_elsewhere_now()
                    && !client::blocked()
                    && self.svc.keyboard_open()
                    && !self.svc.last_field_blocks_cand.get()
                    && self.svc.sel_open.get()
                    && self.ctx.is_some_and(|c| {
                        self.svc
                            .comp
                            .borrow()
                            .as_ref()
                            .is_some_and(|comp| same_com_identity(&comp.ctx, c))
                            && context_usable(c)
                            && !self.svc.is_ascii_mode(c)
                            // SAFETY: live `ITfContext`; read-only style/class query (zero `SendMessage`).
                            && unsafe { crate::privacy_gate::classify_context_edit(c) }
                                != crate::privacy_gate::HwndEditKind::Password
                    })
            }
            fn present_cand_retained(&mut self, show: cand::Show) -> (bool, bool, Option<cand::Show>) {
                self.before_active = self.svc.active.get();
                self.before_gen = self.svc.presentation.borrow().generation();
                self.before_comp_keys = self
                    .svc
                    .comp
                    .borrow()
                    .as_ref()
                    .map(|c| (com_identity_key(&c.composition), com_identity_key(&c.ctx)));
                let svc_obj = self.svc.to_object();
                let cb: cand::ActionCb = Rc::new(move |act| {
                    svc_obj.handle_cand_action(act);
                });
                let mgr = self.svc.ui_elem_mgr();
                let res = self.svc.present_cand(mgr.as_ref(), show, Some(cb), true);
                let still_valid = (!self.before_active || self.svc.active.get())
                    && self.svc.presentation.borrow().generation() == self.before_gen
                    && self.before_comp_keys.as_ref().is_none_or(|(comp_key, ctx_key)| {
                        self.svc.comp.borrow().as_ref().is_some_and(|c| {
                            com_identity_key(&c.composition) == *comp_key && com_identity_key(&c.ctx) == *ctx_key
                        })
                    });
                self.resume_superseded = res.stale || !still_valid;
                (res.visible, res.needs_retry, res.retained)
            }
            fn store_resumed_cand(&mut self, needs_retry: bool, retained: Option<cand::Show>) {
                let ui_gen = self.before_gen;
                let comp_keys = self.before_comp_keys;
                if needs_retry {
                    if let Some(retry_show) = retained {
                        let shown_rect = retry_show.rect.map(|r| crate::candlayout::Rect {
                            left: r.left,
                            top: r.top,
                            right: r.right,
                            bottom: r.bottom,
                        });
                        if let Some((comp_key, ctx_key)) = comp_keys {
                            let still_valid = self.svc.active.get()
                                && self.svc.presentation.borrow().generation() == ui_gen
                                && self.svc.comp.borrow().as_ref().is_some_and(|c| {
                                    com_identity_key(&c.composition) == comp_key && com_identity_key(&c.ctx) == ctx_key
                                });
                            if still_valid {
                                *self.svc.layout_retry.borrow_mut() = Some(LayoutRetry {
                                    gate: LayoutRetryGate::new(ui_gen, comp_key, ctx_key, shown_rect),
                                    show: retry_show,
                                });
                            }
                        }
                    }
                } else if let Some(retained_show) = retained {
                    let still_valid = (!self.before_active || self.svc.active.get())
                        && self.svc.presentation.borrow().generation() == ui_gen
                        && comp_keys.as_ref().is_none_or(|(comp_key, ctx_key)| {
                            self.svc.comp.borrow().as_ref().is_some_and(|c| {
                                com_identity_key(&c.composition) == *comp_key && com_identity_key(&c.ctx) == *ctx_key
                            })
                        });
                    if still_valid {
                        self.svc.set_cand_suspend(CandSuspendState::Active(retained_show));
                    }
                }
            }
            fn has_comp_and_sel_open(&self) -> bool {
                !self.resume_superseded && self.svc.comp.borrow().is_some() && self.svc.sel_open.get()
            }
            fn end_own_composition(&mut self) {
                self.svc.end_own_composition();
            }
        }
        let mut port = RealCloseKeypadPort {
            svc: self,
            ctx,
            before_active: self.active.get(),
            before_gen: self.presentation.borrow().generation(),
            before_comp_keys: None,
            resume_superseded: false,
        };
        run_close_keypad_and_maybe_resume_cand(&mut port, allow_resume)
    }

    /// PR #531 deferred cross-context `pending_ctx` identity guard: if `self.pending_ctx` holds a context
    /// not matching `ctx` via `same_com_identity`, escapes the stale pending key and ends the old composition
    /// cleanly before continuing on `ctx`.
    fn guard_pending_ctx_for_key(&self, ctx: &ITfContext) {
        struct RealPendingCtxGuard<'a> {
            svc: &'a TextService_Impl,
            ctx: &'a ITfContext,
        }
        impl PendingCtxGuardPort for RealPendingCtxGuard<'_> {
            fn has_pending_key(&self) -> bool {
                client::has_pending_key()
            }
            fn pending_ctx_matches_current(&self) -> Option<bool> {
                let pc = self.svc.pending_ctx.borrow().clone()?;
                Some(same_com_identity(&pc, self.ctx))
            }
            fn escape_pending_key(&mut self) {
                client::escape_pending_key();
            }
            fn clear_pending_ctx(&mut self) {
                self.svc.clear_pending_ctx();
            }
            fn end_own_composition(&mut self) {
                self.svc.end_own_composition();
            }
            fn sync_openclose_if_idle_ascii(&mut self) {
                self.svc.sync_openclose_if_idle_ascii();
            }
        }
        let mut port = RealPendingCtxGuard { svc: self, ctx };
        let _ = guard_mismatched_pending_ctx(&mut port);
    }

    /// IMM32 / `OnTestKeyDown` eligibility gate for opening `Ctrl+Alt+,` floating keypad (§2.4).
    fn is_keypad_hotkey_eligible(&self, ctx: &ITfContext, open: bool, has_pending: bool) -> bool {
        if !open
            || has_pending
            || self.suppresses_d2d_popups()
            || self.is_ascii_mode(ctx)
            || !client::may_connect()
            || client::blocked()
            || client::version_mismatch()
            || !keypad::symbols_loaded()
        {
            return false;
        }
        // SAFETY: live `ITfContext`; read-only style/class query (zero `SendMessage`).
        let edit_kind = unsafe { crate::privacy_gate::classify_context_edit(ctx) };
        keypad_hotkey_eligible(true, false, false, true, false, false, true, edit_kind)
    }

    /// Handles `Ctrl+Alt+,` from either `OnPreservedKey` (native TSF hosts) or `key_down` (IMM32/CUAS fallback).
    fn handle_keypad_hotkey_down(&self, ctx: &ITfContext, lparam_repeat: bool) -> Result<bool> {
        let now = client::now_ms();
        let held_repeat = is_keypad_hotkey_held(self.keypad_hotkey_held.get(), now);
        // When keypad is already open: always allow closing (unless held autorepeat right after opening).
        if keypad::is_open() {
            if held_repeat || lparam_repeat {
                self.keypad_hotkey_held.set(Some(now));
                return Ok(true);
            }
            self.keypad_hotkey_held.set(Some(now));
            let degraded = !self.active.get()
                || client::blocked()
                || !self.keyboard_open()
                || self.is_ascii_mode(ctx)
                || !context_usable(ctx)
                // SAFETY: live `ITfContext`; read-only style/class query.
                || unsafe { crate::privacy_gate::classify_context_edit(ctx) } == crate::privacy_gate::HwndEditKind::Password;
            if degraded {
                self.close_keypad_and_maybe_resume_cand(false, None);
            } else {
                self.close_keypad_and_maybe_resume_cand(true, Some(ctx));
            }
            return Ok(true);
        }
        // Closed keypad: eligibility strictly before repeat latch (`[F3]`).
        let open = self.keyboard_open();
        let has_pending = client::has_pending_key();
        if !self.active.get() || !self.is_keypad_hotkey_eligible(ctx, open, has_pending) {
            self.keypad_hotkey_held.set(None);
            self.last_char_kind.set(LastCharKind::Unknown);
            return Ok(false);
        }
        if held_repeat {
            self.keypad_hotkey_held.set(Some(now));
            return Ok(true);
        }
        // Fail-closed `SYNC_READ` privacy gate + best-effort caret rect/owner capture (`[F1]`).
        let sampled = Rc::new(Cell::new(None));
        let target = Rc::new(Cell::new(None));
        let (s2, t2, ctx2) = (sampled.clone(), target.clone(), ctx.clone());
        let svc = self.to_object();
        let granted = doc::request(ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
            let svc = svc.get();
            let comp_owned = svc.comp.try_borrow().ok().and_then(|slot| slot.clone());
            let matching_comp = comp_owned
                .filter(|c| same_com_identity(&c.ctx, &ctx2))
                .map(|c| c.composition);
            let comp_range = matching_comp.as_ref().and_then(|comp| {
                // SAFETY: live composition verified to belong to `ctx2` in `ec`.
                unsafe { comp.GetRange().ok() }
            });
            // SAFETY: `ec` is the active read edit session for `ctx2`.
            let verdict = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
            s2.set(Some(verdict));
            if !verdict.blocks_hint() {
                t2.set(modehint::capture_from_context(ec, &ctx2, matching_comp.as_ref()));
            }
            Ok(())
        });
        let privacy = eval_keypad_open_privacy(granted.is_ok(), sampled.get());
        if let Some(sens) = privacy.field_sensitive {
            self.last_field_sensitive.set(sens);
        }
        self.last_field_blocks_cand.set(privacy.field_blocks_cand);
        if privacy.reset_last_char_kind {
            self.last_char_kind.set(LastCharKind::Unknown);
        }
        if !privacy.allow_open {
            self.keypad_hotkey_held.set(None);
            return Ok(false);
        }
        if lparam_repeat {
            self.keypad_hotkey_held.set(Some(now));
            return Ok(true);
        }
        self.keypad_hotkey_held.set(Some(now));

        // Mutual exclusion Scenarios 1, 2, 3 (`WIN-PUNCT-KEYPAD-1` §2.2).
        let has_comp = self.comp.borrow().is_some();
        let sel_open = self.sel_open.get();
        let mut entered_suspended = false;
        if !has_comp && sel_open {
            // Scenario 1: B1 S0 symbol menu open -> zero-SYNC_WRITE release.
            self.release_s0_sel_if_open(Some(ctx));
            if self.sel_open.get() {
                return Ok(true);
            }
        } else if has_comp && sel_open {
            let is_flypy_or_pinyin = client::config().is_some_and(|c| matches!(c.layout, 2 | 3));
            if is_flypy_or_pinyin {
                // Scenario 3: Flypy/Pinyin composing -> NEVER send Esc; suspend real `cand::Show`.
                let taken = self
                    .take_active_cand()
                    .or_else(|| self.layout_retry.try_borrow_mut().ok().and_then(|mut s| s.take()).map(|lr| lr.show));
                self.invalidate_presentation();
                if let Some(show) = taken {
                    self.set_cand_suspend(CandSuspendState::Suspended(show));
                    cand::hide();
                    entered_suspended = true;
                } else if cand::is_shown() || uielem::has_active() {
                    // Fail closed: visible candidate UI could not be suspended cleanly.
                    return Ok(true);
                }
            } else {
                // Scenario 2: Zhuyin candidate window open -> send core Esc inside `SYNC_WRITE` with full recovery.
                if !self.dismiss_zhuyin_cand_for_keypad(ctx) {
                    return Ok(true);
                }
            }
        }

        let (anchor, owner) = match target.take() {
            Some(ht) => (Some(ht.rect), ht.owner),
            None => (None, HWND::default()),
        };
        let svc = self.to_object();
        let cb: keypad::ActionCb = Rc::new(move |act| {
            svc.handle_keypad_action(act);
        });
        if !keypad::show(anchor, owner, Some(cb)) && entered_suspended {
            // If showing the keypad failed after suspending Flypy/Pinyin cand, restore or tear down immediately!
            let _ = self.close_keypad_and_maybe_resume_cand(true, Some(ctx));
        }
        Ok(true)
    }

    /// Scenario 2 (`comp.is_some() && sel_open && layout <= 1`): sends core `Esc` inside `SYNC_WRITE`
    /// with full `handle_cand_action`-parity error/pending/pass/took_over/core_error/apply_doc-Err recovery.
    /// Returns `true` iff `sel_open == false` after applying so the caller may safely open the keypad.
    fn dismiss_zhuyin_cand_for_keypad(&self, ctx: &ITfContext) -> bool {
        self.poller.borrow_mut().key();
        self.invalidate_presentation();
        let me = ctx_id(ctx);
        let tid = self.tid.get();
        let atoms = self.atoms();
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let outcome = Rc::new(Cell::new(Outcome::default()));
        let esc_res = Rc::new(Cell::new(Scenario2EscOutcome::CoreErrorKeep));
        let (o2, r2, ctx2) = (outcome.clone(), esc_res.clone(), ctx.clone());
        let granted = doc::request_at(session_site::KEYPAD_DISMISSES_CAND, ctx, tid, doc::SYNC_WRITE, move |ec| {
            let svc = svc.get();
            let comp_range = svc.comp.borrow().as_ref().and_then(|c| {
                if !same_com_identity(&c.ctx, &ctx2) {
                    return None;
                }
                // SAFETY: live composition verified above to belong to `ctx2` in `ec`.
                unsafe { c.composition.GetRange().ok() }
            });
            // SAFETY: `ec` is the active edit session cookie for `ctx2`.
            let privacy = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
            svc.last_field_sensitive.set(!privacy.allow_learning);
            svc.last_field_blocks_cand.set(privacy.blocks_hint());
            if privacy.blocks_hint() {
                o2.set(Outcome { privacy_blocked: true, ..Default::default() });
                return Ok(());
            }
            let allow_learning = svc.active.get() && privacy.allow_learning;
            let meta = PendingKeyMeta { vk: 0x1B, mods: 0, composing_before: true, is_shift_space: false, t_start_us: timing::now_us() };
            let reply = client::key(me, Key { kind: 6 /* ESC */, ch: 0, modifiers: 0 }, true, allow_learning, Vec::new(), &meta);
            let t_out = timing::now_us();

            struct RealScenario2Port<'a> {
                svc: &'a TextService,
                ec: u32,
                ctx: &'a ITfContext,
                tid: u32,
                me: u64,
                atoms: doc::Atoms,
                sink: &'a ITfCompositionSink,
                spacing_on: bool,
                suppress_cand: bool,
                o2: &'a Rc<Cell<Outcome>>,
                last_hl_applied: bool,
            }
            impl Scenario2EscPort for RealScenario2Port<'_> {
                fn record_pending(&mut self, _t_out: u64) {
                    self.svc.set_pending_ctx(self.ctx);
                    self.o2.set(Outcome {
                        eaten: true,
                        keep_ui: true,
                        entered_pending: true,
                        ..Default::default()
                    });
                }
                fn end_stale_comp(&mut self) {
                    self.svc.last_char_kind.set(LastCharKind::Unknown);
                    self.svc.clear_anchor_cache();
                    self.svc.clear_layout_retry();
                    self.svc.clear_cand_suspend_in_session();
                    let open = self.svc.comp.borrow_mut().take();
                    *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                    if let Some(c) = open {
                        end_stale(self.ec, self.ctx, self.tid, c);
                    }
                    self.o2.set(Outcome { pass: true, eaten: true, ..Default::default() });
                }
                fn apply_doc(&mut self, out: &Out) -> std::result::Result<(), u32> {
                    if self.svc.set_full_width_ctx(self.ctx, out.full_width, Some(out.config_gen)) {
                        self.svc.langbar_sync_pending.set(true);
                    }
                    let mut kind = self.svc.last_char_kind.get();
                    match self.svc.apply_doc(self.ec, self.ctx, self.sink, self.atoms, out, self.spacing_on, &mut kind) {
                        Ok(hl_applied) => {
                            self.svc.last_char_kind.set(kind);
                            self.last_hl_applied = hl_applied;
                            Ok(())
                        }
                        Err(e) => Err(e.hr),
                    }
                }
                fn end_comp_and_release_on_apply_err(&mut self) {
                    self.svc.last_char_kind.set(LastCharKind::Unknown);
                    self.svc.clear_anchor_cache();
                    self.svc.clear_layout_retry();
                    self.svc.clear_cand_suspend_in_session();
                    let open = self.svc.comp.borrow_mut().take();
                    *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                    if let Some(c) = open {
                        let _ = doc::end_composition(self.ec, &c);
                    }
                    client::release(self.me);
                    self.o2.set(Outcome { pass: true, ..Default::default() });
                }
                fn on_applied(&mut self, out: &Out, t_out: u64) -> bool {
                    self.svc.record_last_preedit(out, self.last_hl_applied);
                    let page_keys_open = keys::page_keys_open(out);
                    let sel_open = out.candidate_selected >= 0;
                    let ascii_mode = !self.svc.keyboard_open() || self.svc.is_ascii_mode(self.ctx);
                    let action = capture_action(self.ec, self.ctx, &self.svc.comp, &self.svc.last_anchor, out, t_out, self.suppress_cand, ascii_mode);
                    self.o2.set(Outcome {
                        ran: true,
                        eaten: out.handled,
                        page_keys_open,
                        sel_open,
                        action,
                        pending: out.pending,
                        pred_pending: out.pred_pending,
                        t_out,
                        ..Default::default()
                    });
                    sel_open
                }
            }
            let mut port = RealScenario2Port {
                svc,
                ec,
                ctx: &ctx2,
                tid,
                me,
                atoms,
                sink: &sink,
                spacing_on,
                suppress_cand: privacy.suppress_cand,
                o2: &o2,
                last_hl_applied: true,
            };
            r2.set(process_scenario2_esc_reply(&mut port, reply, t_out));
            Ok(())
        });

        let o = outcome.take();
        if granted.is_err() {
            if o.entered_pending {
                self.clear_pending_ctx();
                self.clear_anchor_cache();
                client::transfer_pending_to_late();
                self.cand_closed();
                self.poll_ended();
                self.sync_layout_sink_for_comp();
                self.sync_langbar_if_simplified_mismatched();
            }
            return false;
        }
        if o.privacy_blocked {
            return false;
        }
        if o.entered_pending {
            self.poller.borrow_mut().enter_pending_key(client::now_ms());
            self.poll_sync();
            self.sync_layout_sink_for_comp();
            self.sync_langbar_if_simplified_mismatched();
            return false;
        }
        if o.pass {
            self.set_sel_state(false, None);
            self.cand_closed();
            self.poll_ended();
            self.unadvise_layout_sink();
            self.sync_openclose_if_idle_ascii();
            self.sync_langbar_if_simplified_mismatched();
            return false;
        }
        if !o.ran {
            return false;
        }
        self.page_keys_open.set(o.page_keys_open);
        self.set_sel_state(o.sel_open, Some(ctx));
        self.apply_row_action(o.action);
        let comp_open = self.comp.borrow().is_some();
        self.poller
            .borrow_mut()
            .key_answered(o.pending && comp_open, o.pred_pending && comp_open, client::now_ms(), o.t_out, timing::record);
        self.poll_sync();
        self.sync_layout_sink_for_comp();
        if !comp_open {
            self.sync_openclose_if_idle_ascii();
        }
        self.sync_langbar_if_simplified_mismatched();
        esc_res.get() == Scenario2EscOutcome::ReadyToOpenKeypad && !self.sel_open.get()
    }

    /// Mouse click callback from `keypad.rs` (`WIN-PUNCT-KEYPAD-1` §2.4, `[F7]`):
    /// guards against 100 ms focus-loss race, `client::blocked()`, password fields, and English mode.
    fn handle_keypad_action(&self, action: keypad::KeypadAction) {
        let _frame = poll::Frame::own_window();
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::MOUSE);
        guard::run(
            (),
            || {
                if matches!(action, keypad::KeypadAction::Aborted) {
                    // Fail-closed redraw abort inside `keypad.rs`: always route through the Invariant 3 choke point
                    // so `CandSuspendState::Suspended` is never orphaned.
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    return;
                }
                if !self.active.get()
                    || self.thread_unfocused.get()
                    || client::blocked()
                    || keyboard_elsewhere_now()
                    || !self.keyboard_open()
                {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    return;
                }
                let ctx_opt = self
                    .focused_dim()
                    // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
                    .and_then(|d| unsafe { d.GetTop() }.ok());
                let Some(ctx) = ctx_opt else {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    return;
                };
                if !context_usable(&ctx) || self.is_ascii_mode(&ctx) {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    return;
                }
                match action {
                    keypad::KeypadAction::Close => {
                        self.close_keypad_and_maybe_resume_cand(true, Some(&ctx));
                    }
                    keypad::KeypadAction::Insert(units) => {
                        // As Microsoft Bopomofo does: a click leaves the keypad open for the next one, a key closes it.
                        self.insert_keypad_symbol(&ctx, units.as_slice());
                    }
                    keypad::KeypadAction::Aborted => {
                        self.close_keypad_and_maybe_resume_cand(false, None);
                    }
                }
            },
            || {
                self.clear_cand_suspend();
                keypad::hide();
            },
        );
    }

    /// Reaps any ready `PendingKey` and discards the keypad insert so keypad actions never race `PendingKey` (§2.3, §2.4).
    fn handle_keypad_during_pending(&self) {
        match classify_cand_action_pending(client::peek_pending_key()) {
            CandPendingAction::WaitingDiscard => {
                timing::record(timing::EV_PENDING_KEY, timing::pending_key_ev::PICK_DISCARD, 0);
            }
            CandPendingAction::NeedReapSession => {
                let ctx = self.pending_ctx.borrow().clone();
                let Some(ctx) = ctx else {
                    self.clear_pending_ctx();
                    client::transfer_pending_to_late();
                    self.cand_closed();
                    self.poll_ended();
                    self.sync_layout_sink_for_comp();
                    timing::record(timing::EV_PENDING_KEY, timing::pending_key_ev::PICK_DISCARD, 1);
                    return;
                };
                let me = ctx_id(&ctx);
                let tid = self.tid.get();
                let atoms = self.atoms();
                let sink: ITfCompositionSink = self.to_interface();
                let svc = self.to_object();
                let spacing_on = self.cjk_spacing_active();
                let outcome = Rc::new(Cell::new(Outcome::default()));
                let (o2, ctx2) = (outcome.clone(), ctx.clone());
                let granted = doc::request_at(session_site::KEYPAD_REAPS_INFLIGHT, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                    let svc = svc.get();
                    let mut port = RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, spacing_on);
                    match process_pending_timer_reap(&mut port) {
                        TimerReapOutcome::Applied(applied) => o2.set(Outcome {
                            ran: applied.ran,
                            eaten: applied.eaten,
                            page_keys_open: applied.page_keys_open,
                            sel_open: applied.sel_open,
                            action: applied.action,
                            pending: applied.pending,
                            pred_pending: applied.pred_pending,
                            t_out: applied.t_out,
                            ..Default::default()
                        }),
                        TimerReapOutcome::StillPending => o2.set(Outcome { still_pending: true, keep_ui: true, ..Default::default() }),
                        TimerReapOutcome::Failed | TimerReapOutcome::ApplyFailed => o2.set(Outcome { pass: true, ..Default::default() }),
                        TimerReapOutcome::NoPending => {}
                    }
                    Ok(())
                });
                timing::record(timing::EV_PENDING_KEY, timing::pending_key_ev::PICK_DISCARD, 1);
                if granted.is_ok() {
                    let o = outcome.take();
                    if o.still_pending {
                        self.settle_inflight(None);
                    } else if o.ran {
                        self.invalidate_presentation();
                        self.page_keys_open.set(o.page_keys_open);
                        self.set_sel_state(o.sel_open, Some(&ctx));
                        let comp_open = self.comp.borrow().is_some();
                        if !comp_open && self.sel_open.get() && (!self.keyboard_open() || self.is_ascii_mode(&ctx)) {
                            self.release_s0_sel_if_open(Some(&ctx));
                        } else {
                            self.apply_row_action(o.action);
                        }
                        self.settle_inflight(Some((o.pending && comp_open, o.pred_pending && comp_open, o.t_out)));
                        self.sync_layout_sink_for_comp();
                        if !comp_open {
                            self.sync_openclose_if_idle_ascii();
                        }
                    } else if o.pass {
                        self.cand_closed();
                        self.poll_ended();
                        self.sync_layout_sink_for_comp();
                        self.sync_openclose_if_idle_ascii();
                    } else {
                        self.settle_inflight(None);
                        self.sync_layout_sink_for_comp();
                    }
                }
                self.sync_langbar_if_simplified_mismatched();
            }
            CandPendingAction::Proceed => {}
        }
    }

    /// Inserts a symbol chosen in the floating keypad with a character key, `Enter` or the mouse (`WIN-PUNCT-KEYPAD-1` §2.3).
    /// Returns whether it was, or may have been, inserted; the key path then closes the keypad unless it is pinned, so that nobody
    /// types it again without seeing the document. If privacy blocks the field, this closes the keypad & zeroes `cand_suspend`
    /// strictly outside `SYNC_WRITE` (`[F1]`).
    fn insert_keypad_symbol(&self, ctx: &ITfContext, units: &[u16]) -> bool {
        if !shanjie_win_proto::symbol_utf16_ok(units) {
            return false;
        }
        if client::has_pending_key() {
            self.handle_keypad_during_pending();
            return false;
        }
        // Defensive guard: if an S0 symbol menu were unexpectedly open, abort and tear down.
        if self.comp.borrow().is_none() && self.sel_open.get() {
            self.release_s0_sel_if_open(Some(ctx));
            return false;
        }
        if self.comp.borrow().is_none() {
            // S0 idle direct insertion (`doc::insert_committed_text` supporting surrogate-pair Emoji).
            let tid = self.tid.get();
            let svc = self.to_object();
            let ctx2 = ctx.clone();
            let units_owned = keypad::SymbolUnits::new(units.to_vec());
            let privacy_blocked = Rc::new(Cell::new(false));
            let pb2 = privacy_blocked.clone();
            let granted = doc::request_at(session_site::KEYPAD_SYMBOL_IDLE, ctx, tid, doc::SYNC_WRITE, move |ec| {
                let svc = svc.get();
                // SAFETY: `ec` is the active write edit session for `ctx2`.
                let privacy = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, None) };
                svc.last_field_sensitive.set(!privacy.allow_learning);
                svc.last_field_blocks_cand.set(privacy.blocks_hint());
                if privacy.blocks_hint() {
                    svc.last_char_kind.set(LastCharKind::Unknown);
                    pb2.set(true);
                    return Ok(());
                }
                doc::insert_committed_text(ec, &ctx2, units_owned.as_slice())?;
                svc.last_char_kind.set(s0_keypad_insert_next_kind(privacy));
                Ok(())
            });
            if granted.is_err() || privacy_blocked.get() {
                self.last_char_kind.set(LastCharKind::Unknown);
                self.close_keypad_and_maybe_resume_cand(false, None);
                return false;
            }
            return true;
        }

        // Composing (`comp.is_some()`): send `T_INSERT_SYMBOL` inside `SYNC_WRITE` (`[F2]`).
        self.poller.borrow_mut().key();
        self.invalidate_presentation();
        let me = ctx_id(ctx);
        let tid = self.tid.get();
        let atoms = self.atoms();
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let units_owned = keypad::SymbolUnits::new(units.to_vec());
        let outcome = Rc::new(Cell::new(Outcome::default()));
        let (o2, ctx2) = (outcome.clone(), ctx.clone());
        let granted = doc::request_at(session_site::KEYPAD_SYMBOL_COMPOSING, ctx, tid, doc::SYNC_WRITE, move |ec| {
            let svc = svc.get();
            let same_ctx = svc.comp.borrow().as_ref().is_some_and(|c| same_com_identity(&c.ctx, &ctx2));
            if !same_ctx {
                return Ok(());
            }
            let comp_range = svc.comp.borrow().as_ref().and_then(|c| {
                // SAFETY: live composition verified above to belong to `ctx2` in `ec`.
                unsafe { c.composition.GetRange().ok() }
            });
            // SAFETY: `ec` is the active write edit session for `ctx2`.
            let privacy = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
            svc.last_field_sensitive.set(!privacy.allow_learning);
            svc.last_field_blocks_cand.set(privacy.blocks_hint());
            if privacy.blocks_hint() {
                svc.last_char_kind.set(LastCharKind::Unknown);
                o2.set(Outcome { privacy_blocked: true, ..Default::default() });
                return Ok(());
            }
            let allow_learning = svc.active.get() && privacy.allow_learning && client::allow_learning_process();
            let reply = client::insert_symbol(me, units_owned.as_slice(), allow_learning);
            let t_out = timing::now_us();

            struct RealInsertSymPort<'a> {
                svc: &'a TextService,
                ec: u32,
                ctx: &'a ITfContext,
                tid: u32,
                me: u64,
                atoms: doc::Atoms,
                sink: &'a ITfCompositionSink,
                spacing_on: bool,
                suppress_cand: bool,
                o2: &'a Rc<Cell<Outcome>>,
                last_hl_applied: bool,
            }
            impl InsertSymbolSessionPort for RealInsertSymPort<'_> {
                fn end_stale_comp(&mut self) {
                    self.svc.last_char_kind.set(LastCharKind::Unknown);
                    self.svc.clear_anchor_cache();
                    self.svc.clear_layout_retry();
                    self.svc.clear_cand_suspend_in_session();
                    let open = self.svc.comp.borrow_mut().take();
                    *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                    if let Some(c) = open {
                        end_stale(self.ec, self.ctx, self.tid, c);
                    }
                }
                fn apply_doc(&mut self, out: &Out) -> std::result::Result<(), u32> {
                    if self.svc.set_full_width_ctx(self.ctx, out.full_width, Some(out.config_gen)) {
                        self.svc.langbar_sync_pending.set(true);
                    }
                    let mut kind = self.svc.last_char_kind.get();
                    match self.svc.apply_doc(self.ec, self.ctx, self.sink, self.atoms, out, self.spacing_on, &mut kind) {
                        Ok(hl_applied) => {
                            self.svc.last_char_kind.set(kind);
                            self.last_hl_applied = hl_applied;
                            Ok(())
                        }
                        Err(e) => Err(e.hr),
                    }
                }
                fn end_comp_and_release_on_apply_err(&mut self) {
                    self.svc.last_char_kind.set(LastCharKind::Unknown);
                    self.svc.clear_anchor_cache();
                    self.svc.clear_layout_retry();
                    self.svc.clear_cand_suspend_in_session();
                    let open = self.svc.comp.borrow_mut().take();
                    *self.svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                    if let Some(c) = open {
                        let _ = doc::end_composition(self.ec, &c);
                    }
                    client::release(self.me);
                }
                fn on_applied(&mut self, out: &Out, t_out: u64) {
                    self.svc.record_last_preedit(out, self.last_hl_applied);
                    let page_keys_open = keys::page_keys_open(out);
                    let sel_open = out.candidate_selected >= 0;
                    let ascii_mode = !self.svc.keyboard_open() || self.svc.is_ascii_mode(self.ctx);
                    let action = capture_action(self.ec, self.ctx, &self.svc.comp, &self.svc.last_anchor, out, t_out, self.suppress_cand, ascii_mode);
                    self.o2.set(Outcome {
                        ran: true,
                        inserted: true,
                        eaten: out.handled,
                        page_keys_open,
                        sel_open,
                        action,
                        pending: out.pending,
                        pred_pending: out.pred_pending,
                        clear_suspend: out.preedit.is_empty(),
                        t_out,
                        ..Default::default()
                    });
                }
            }
            let mut port = RealInsertSymPort {
                svc,
                ec,
                ctx: &ctx2,
                tid,
                me,
                atoms,
                sink: &sink,
                spacing_on,
                suppress_cand: privacy.suppress_cand,
                o2: &o2,
                last_hl_applied: true,
            };
            match process_insert_symbol_reply(&mut port, reply, t_out) {
                InsertSymbolReplyOutcome::Applied { .. } => {}
                InsertSymbolReplyOutcome::PassCleaned => {
                    o2.set(Outcome { pass: true, clear_suspend: true, ..Default::default() });
                }
                InsertSymbolReplyOutcome::TookOverCleaned => {
                    o2.set(Outcome { ran: true, clear_suspend: true, ..Default::default() });
                }
                InsertSymbolReplyOutcome::CoreErrorKeep { pending, pred_pending } => {
                    o2.set(Outcome { ran: true, keep_ui: true, pending, pred_pending, t_out, ..Default::default() });
                }
                InsertSymbolReplyOutcome::ApplyFailed => {
                    o2.set(Outcome { ran: true, inserted: true, clear_suspend: true, ..Default::default() });
                }
            }
            Ok(())
        });

        let o = outcome.take();
        if o.privacy_blocked {
            self.close_keypad_and_maybe_resume_cand(false, None);
            return false;
        }
        if granted.is_err() {
            if o.ran {
                self.comp.borrow_mut().take();
                *self.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                self.clear_anchor_cache();
                self.clear_layout_retry();
                self.clear_cand_suspend();
                self.last_char_kind.set(LastCharKind::Unknown);
                client::release(me);
                self.cand_closed();
                self.poll_ended();
                self.sync_layout_sink_for_comp();
            }
            return false;
        }
        if o.pass {
            self.clear_cand_suspend();
            self.cand_closed();
            self.poll_ended();
            self.sync_layout_sink_for_comp();
            self.sync_openclose_if_idle_ascii();
            self.sync_langbar_if_simplified_mismatched();
            return false;
        }
        if o.clear_suspend {
            self.clear_cand_suspend();
        }
        if o.ran && !o.keep_ui {
            self.page_keys_open.set(o.page_keys_open);
            self.set_sel_state(o.sel_open, Some(ctx));
            self.apply_row_action(o.action);
        }
        if o.ran {
            let comp_open = self.comp.borrow().is_some();
            self.poller
                .borrow_mut()
                .key_answered(o.pending && comp_open, o.pred_pending && comp_open, client::now_ms(), o.t_out, timing::record);
            self.poll_sync();
            self.sync_layout_sink_for_comp();
            if !comp_open {
                self.sync_openclose_if_idle_ascii();
            }
        }
        self.sync_langbar_if_simplified_mismatched();
        o.inserted
    }

    /// Handles `ITfKeyEventSink::OnPreservedKey` for `Ctrl+Alt+G` (required on native TSF hosts such as
    /// Windows 11 Notepad and Chromium, where TSF bypasses `OnTestKeyDown`/`OnKeyDown` for `Alt`-modified chords).
    fn preserved_key(&self, pic: Ref<'_, ITfContext>, rguid: *const GUID) -> Result<bool> {
        if rguid.is_null() {
            return Ok(false);
        }
        // SAFETY: checked non-null; TSF passes a valid GUID pointer.
        let guid = unsafe { *rguid };
        if guid == GUID_PRESERVEDKEY_KEYPAD_UP {
            self.keypad_hotkey_held.set(None);
            return Ok(false);
        }
        if guid == GUID_PRESERVEDKEY_SIMPLIFIED_UP {
            self.simplified_hotkey_held.set(None);
            return Ok(false);
        }
        // S5-SECURE F5 / Seam fix (d): fast-exit before any TLS (`keypad::is_open`, `client::has_pending_key`)
        // or Win32 (`read_mods`) when in secure mode or inactive. In secure mode (`self.secure_mode.get()`),
        // short-circuit immediately even if another thread already latched process-global `keypad::attempted()`;
        // otherwise preserve degraded keypad close when `was_activated || keypad::attempted()`.
        if self.secure_mode.get() || (!self.active.get() && !self.was_activated.get() && !keypad::attempted()) {
            if guid == GUID_PRESERVEDKEY_KEYPAD {
                self.keypad_hotkey_held.set(None);
            } else if guid == GUID_PRESERVEDKEY_SIMPLIFIED {
                self.simplified_hotkey_held.set(None);
            }
            return Ok(false);
        }
        if guid == GUID_PRESERVEDKEY_KEYPAD {
            self.shift_tap.borrow_mut().interrupt();
            // Verify exact Ctrl+Alt (!Shift, !Win) via GetKeyState (`[F3]`).
            if !keys::is_keypad_hotkey(keys::VK_OEM_COMMA, read_mods()) {
                self.keypad_hotkey_held.set(None);
                return Ok(false);
            }
            if keypad::is_open() {
                if !self.active.get() || client::blocked() {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    return Ok(true);
                }
                let Ok(ctx) = pic.ok() else {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    return Ok(true);
                };
                let ctx = ctx.clone();
                self.on_key_focus_reconcile(&ctx);
                let _ = self.sync_observed_openclose();
                if !keypad::is_open() {
                    return Ok(true);
                }
                return self.handle_keypad_hotkey_down(&ctx, false);
            }
            if !self.active.get() || client::blocked() || client::has_pending_key() {
                self.keypad_hotkey_held.set(None);
                self.last_char_kind.set(LastCharKind::Unknown);
                return Ok(false);
            }
            let Ok(ctx) = pic.ok() else {
                self.keypad_hotkey_held.set(None);
                return Ok(false);
            };
            let ctx = ctx.clone();
            self.on_key_focus_reconcile(&ctx);
            let _ = self.sync_observed_openclose();
            if !context_usable(&ctx) {
                self.keypad_hotkey_held.set(None);
                self.last_char_kind.set(LastCharKind::Unknown);
                return Ok(false);
            }
            return self.handle_keypad_hotkey_down(&ctx, false);
        }
        if guid == GUID_PRESERVEDKEY_SIMPLIFIED_UP {
            self.simplified_hotkey_held.set(None);
            return Ok(false);
        }
        if guid != GUID_PRESERVEDKEY_SIMPLIFIED {
            return Ok(false);
        }
        self.shift_tap.borrow_mut().interrupt();
        if !self.active.get() || client::blocked() {
            self.simplified_hotkey_held.set(None);
            self.last_char_kind.set(LastCharKind::Unknown);
            return Ok(false);
        }
        if client::has_pending_key() {
            self.simplified_hotkey_held.set(None);
            return Ok(false);
        }
        let Ok(ctx) = pic.ok() else {
            self.simplified_hotkey_held.set(None);
            return Ok(false);
        };
        let ctx = ctx.clone();
        self.on_key_focus_reconcile(&ctx);
        let _ = self.sync_observed_openclose();
        if !context_usable(&ctx) {
            self.simplified_hotkey_held.set(None);
            self.last_char_kind.set(LastCharKind::Unknown);
            return Ok(false);
        }
        // Verify exact Ctrl+Alt (!Shift, !Win) via GetKeyState so Ctrl+Alt+Shift+G / Ctrl+Alt+Win+G pass through.
        if !keys::is_simplified_hotkey(keys::VK_G, read_mods()) {
            self.simplified_hotkey_held.set(None);
            return Ok(false);
        }
        self.handle_simplified_hotkey_down(&ctx, false)
    }

    /// Shared mode-toggle entry point for both taskbar `OnClick` and lone Shift release (WIN-SHIFT-TOGGLE §2.1).
    /// When `keyboard_open()` is false (Ctrl+Space closed keyboard), executes `REOPEN` back to Chinese (`OPENCLOSE = 1`
    /// and `T_SET_ASCII(false)` if composing, rolling back on `SYNC_WRITE` refusal).
    fn toggle_doc_english_mode(&self, dim: &ITfDocumentMgr, ctx_opt: Option<&ITfContext>) {
        if should_ignore_langbar_ascii_toggle(self.active.get(), client::blocked(), client::has_pending_key()) {
            return;
        }
        let _ = self.sync_observed_openclose();
        // WIN-PUNCT-KEYPAD-1 (§2.2): close keypad unconditionally on mode toggle; if a Flypy/Pinyin
        // candidate window was Suspended, `end_own_composition()` runs before `has_comp()` so `toggle_doc_english_mode`
        // cannot roll back to Chinese on `SYNC_WRITE` refusal leaving a hidden candidate window.
        self.close_keypad_and_maybe_resume_cand(false, None);
        struct RealToggleDocPort<'a> {
            svc: &'a TextService_Impl,
            dim: &'a ITfDocumentMgr,
            ctx_opt: Option<&'a ITfContext>,
        }
        impl ToggleDocModePort for RealToggleDocPort<'_> {
            fn keyboard_open(&self) -> bool {
                self.svc.keyboard_open()
            }
            fn set_keyboard_open(&mut self, open: bool) {
                if let Some(mgr) = self.svc.thread_mgr.borrow().clone() {
                    let _ = self.svc.set_open_val(&mgr, self.svc.tid.get(), open);
                }
            }
            fn remove_ascii_dim(&mut self) -> bool {
                self.svc.remove_ascii_dim(self.dim)
            }
            fn add_ascii_dim(&mut self) {
                self.svc.add_ascii_dim(self.dim);
            }
            fn toggle_ascii_dim(&mut self) -> bool {
                self.svc.toggle_ascii_dim(self.dim)
            }
            fn has_comp(&self) -> bool {
                self.svc.comp.borrow().is_some()
            }
            fn release_s0_sel_if_open(&mut self) {
                self.svc.release_s0_sel_if_open(self.ctx_opt);
            }
            fn sync_read_show_hint(&mut self, ascii: bool) {
                if let Some(ctx) = self.ctx_opt {
                    self.svc.show_idle_mode_hint(ctx, ascii);
                }
            }
            fn sync_write_set_ascii(&mut self, new_on: bool) -> std::result::Result<(), ()> {
                let Some(ctx) = self.svc.comp.borrow().as_ref().map(|c| c.ctx.clone()) else {
                    return Ok(());
                };
                self.svc.poller.borrow_mut().key();
                self.svc.invalidate_presentation();
                let tid = self.svc.tid.get();
                let me = ctx_id(&ctx);
                let atoms = self.svc.atoms();
                let sink: ITfCompositionSink = self.svc.to_interface();
                let svc = self.svc.to_object();
                let spacing_on = self.svc.cjk_spacing_active();
                let outcome = Rc::new(Cell::new(Outcome::default()));
                let (o2, ctx2) = (outcome.clone(), ctx.clone());
                let granted = doc::request_at(session_site::SET_ASCII, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                    let svc = svc.get();
                    let reply = client::set_ascii(me, new_on);
                    let t_out = timing::now_us();
                    let mut port = RealSetAsciiPort { svc, ec, ctx: &ctx2, tid, me, atoms, sink: &sink, spacing_on };
                    o2.set(process_set_ascii_reply(&mut port, reply, t_out, new_on));
                    Ok(())
                });
                if let Err(e) = &granted {
                    timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
                    return Err(());
                }
                let o = outcome.take();
                if o.ran {
                    cand::prewarm();
                }
                if let Some(hint_target) = finish_set_ascii(self.svc, true, o) {
                    self.svc.show_mode_hint(hint_target, new_on);
                }
                Ok(())
            }
            fn on_toggle_shown(&mut self) {
                self.svc.idle_hint.borrow_mut().on_toggle_shown(client::now_ms());
            }
            fn sync_langbar_icon(&mut self) {
                self.svc.sync_langbar_icon(false);
            }
        }
        let mut port = RealToggleDocPort { svc: self, dim, ctx_opt };
        run_toggle_doc_english_mode(&mut port);
    }

    /// Left-click handler from `LangBarButton::OnClick` (WIN-W12 §1.1, S10).
    /// Toggles Chinese/English for the focused document across Win32/MSIX/Elevated/AppContainer apps,
    /// including disabled/empty contexts (e.g. Excel Ready mode) and no-focus start screens (e.g. Word).
    pub(crate) fn toggle_ascii_from_langbar(&self) {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::LANGBAR);
        if should_ignore_langbar_ascii_toggle(self.active.get(), client::blocked(), client::has_pending_key()) {
            return;
        }
        let _frame = poll::Frame::enter();
        if let Some(dim) = self.focused_dim() {
            // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
            let top_ctx = unsafe { dim.GetTop() }.ok();
            let hint_ctx = top_ctx.as_ref().filter(|ctx| context_usable(ctx));
            self.toggle_doc_english_mode(&dim, hint_ctx);
        } else if self.comp.borrow().is_none() {
            self.close_keypad_and_maybe_resume_cand(false, None);
            self.release_s0_sel_if_open(None);
            if let Some(mgr) = self.thread_mgr.borrow().clone() {
                let want_open = !self.keyboard_open();
                let _ = self.set_open_val(&mgr, self.tid.get(), want_open);
                self.idle_hint.borrow_mut().on_toggle_shown(client::now_ms());
                self.sync_langbar_icon(true);
            }
        }
    }

    /// Samples whether personal learning is paused for the active field or host process (`InitMenu` Item 1, WIN-W12 §1.2).
    pub(crate) fn sample_learning_pause_for_menu(&self) -> LearningPause {
        let mut field_sensitive = self.last_field_sensitive.get();
        if let Some(dim) = self.focused_dim() {
            // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrows held.
            if let Ok(ctx) = unsafe { dim.GetTop() } {
                // SAFETY: live `ITfContext`; read-only TSF view/window query (zero `SendMessage`).
                if unsafe { crate::privacy_gate::classify_context_edit(&ctx) }
                    == crate::privacy_gate::HwndEditKind::Password
                {
                    self.last_field_sensitive.set(true);
                    self.last_field_blocks_cand.set(true);
                    return LearningPause::SecureInput;
                }
                let sampled = Rc::new(Cell::new(None));
                let (s2, ctx2) = (sampled.clone(), ctx.clone());
                let svc = self.to_object();
                let granted = doc::request(&ctx, self.tid.get(), doc::SYNC_READ, move |ec| {
                    let svc = svc.get();
                    let comp_range = svc.comp.borrow().as_ref().and_then(|c| {
                        if c.ctx.as_raw() != ctx2.as_raw() {
                            return None;
                        }
                        // SAFETY: live composition verified to belong to `ctx2` in `ec`.
                        unsafe { c.composition.GetRange().ok() }
                    });
                    // SAFETY: `ec` is the active read edit session for `ctx2`.
                    let verdict = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
                    s2.set(Some(!verdict.allow_learning));
                    Ok(())
                });
                if granted.is_ok() {
                    if let Some(sens) = sampled.get() {
                        self.last_field_sensitive.set(sens);
                        field_sensitive = sens;
                    }
                }
            }
        }
        if field_sensitive {
            LearningPause::SecureInput
        } else if !client::allow_learning_process() {
            LearningPause::ThisApp
        } else {
            LearningPause::None
        }
    }

    fn activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32, flags: u32) -> Result<()> {
        self.guarded(|| {
            let mgr = ptim.ok()?.clone();
            // S5-SECURE F3: defense-in-depth gate before any timing, COM sink, langbar, UILess, or shell work.
            let blocked = if flags & TF_TMAE_SECUREMODE != 0 {
                activate_blocked_for_context(flags, None, None)
            } else {
                let facts = token::process_facts().map(|f| ActivateTokenFacts::from_token(&f));
                let desktop = current_thread_desktop_name();
                activate_blocked_for_context(flags, facts, desktop.as_deref())
            };
            if blocked {
                // Seam fix (c): if this instance was previously normally activated without an intervening
                // `Deactivate()`, run full teardown FIRST (using the prior `thread_mgr`/`tid`) so a subsequent
                // `Deactivate()` cannot take F1's short path and leak active sinks, timers, or windows.
                if self.was_activated.get() {
                    let _ = self.deactivate();
                }
                self.tid.set(tid);
                let old_mgr = self.thread_mgr.borrow_mut().replace(mgr);
                drop(old_mgr);
                self.secure_mode.set(true);
                self.active.set(false);
                self.was_activated.set(false);
                self.uiless_thread.set(false);
                self.host_draws_ui.set(false);
                return Ok(());
            }
            // S5-SECURE F4: timing initialization and thread activation event run strictly AFTER the secure-mode gate.
            timing::init("timing");
            let t0 = timing::now_us();
            // SAFETY: no preconditions.
            let os_tid = unsafe { GetCurrentThreadId() } as u64;
            timing::record(timing::EV_ACTIVATE_THREAD, os_tid, os_tid);
            self.tid.set(tid);
            let old_mgr = self.thread_mgr.borrow_mut().replace(mgr.clone());
            drop(old_mgr);
            self.secure_mode.set(false);
            self.uiless_thread.set(flags & TF_TMAE_UIELEMENTENABLEDONLY != 0);
            self.host_draws_ui.set(false);
            self.was_activated.set(true);
            // No connection here: the first key opens it (docs/spec/windows-tip.md §5.4).
            if let Err(e) = self.advise(&mgr, tid) {
                self.uiless_thread.set(false);
                self.unadvise();
                self.was_activated.set(false);
                timing::diag(timing::EV_ACTIVATE_ADVISE_FAILED);
                return Err(e);
            }
            self.active.set(true);
            // advise() opened the keyboard for the document that has focus now: count it as seen, so a later visit keeps its state.
            // SAFETY: live interface.
            if let Ok(d) = unsafe { mgr.GetFocus() } {
                *self.last_focus_dim.borrow_mut() = Some(d.clone());
                self.seen_dims.borrow_mut().push(d);
            }
            // Register taskbar input-indicator button AFTER `TF_TMAE_SECUREMODE`, `advise()`, and `active.set(true)` (S6/S9).
            self.register_langbar(&mgr);
            timing::record(timing::EV_ACTIVATE, t0, timing::now_us());
            Ok(())
        })
    }

    fn advise(&self, mgr: &ITfThreadMgr, tid: u32) -> Result<()> {
        // SAFETY: live interfaces; the sinks are this object's own interfaces.
        unsafe {
            let ks: ITfKeystrokeMgr = mgr.cast()?;
            ks.AdviseKeyEventSink(tid, &self.to_interface::<ITfKeyEventSink>(), true)?;
            self.key_sink_on.set(true);
            // Best-effort TSF PreserveKey for Ctrl+Alt+G (native TSF hosts skip OnTestKeyDown/OnKeyDown
            // for Alt-modified chords). Gated on process-level privileges (zero pipe, zero HKCU) and never
            // fails ActivateEx if another TIP already reserved the chord.
            if should_preserve_simplified_hotkey(
                client::may_connect(),
                client::may_menu_action(),
                client::allow_learning_process(),
            ) {
                let desc_down: Vec<u16> = "Shanjie Toggle Simplified Output".encode_utf16().collect();
                if ks.PreserveKey(tid, &GUID_PRESERVEDKEY_SIMPLIFIED, &SIMPLIFIED_PRESERVED_KEY, &desc_down).is_ok() {
                    self.simplified_key_preserved.set(true);
                    let desc_up: Vec<u16> = "Shanjie Toggle Simplified Output (Up)".encode_utf16().collect();
                    if ks.PreserveKey(tid, &GUID_PRESERVEDKEY_SIMPLIFIED_UP, &SIMPLIFIED_PRESERVED_KEY_UP, &desc_up).is_ok() {
                        self.simplified_key_up_preserved.set(true);
                    }
                }
            }
            // Independent PreserveKey for `Ctrl+Alt+,` (`WIN-PUNCT-KEYPAD-1` §2.2, `[F3]`):
            // gated ONLY on `client::may_connect()` so AppContainer apps (Win11 MSIX Notepad, Edge) work.
            if should_preserve_keypad_hotkey(client::may_connect()) {
                let desc_down: Vec<u16> = "Shanjie Punctuation Keypad".encode_utf16().collect();
                if ks.PreserveKey(tid, &GUID_PRESERVEDKEY_KEYPAD, &KEYPAD_PRESERVED_KEY, &desc_down).is_ok() {
                    self.keypad_key_preserved.set(true);
                    let desc_up: Vec<u16> = "Shanjie Punctuation Keypad (Up)".encode_utf16().collect();
                    if ks.PreserveKey(tid, &GUID_PRESERVEDKEY_KEYPAD_UP, &KEYPAD_PRESERVED_KEY_UP, &desc_up).is_ok() {
                        self.keypad_key_up_preserved.set(true);
                    }
                }
            }
            let src: ITfSource = mgr.cast()?;
            let a: IUnknown = self.to_interface::<ITfThreadMgrEventSink>().cast()?;
            self.mgr_cookie.set(Some(src.AdviseSink(&ITfThreadMgrEventSink::IID, &a)?));
            let b: IUnknown = self.to_interface::<ITfThreadFocusSink>().cast()?;
            self.focus_cookie.set(Some(src.AdviseSink(&ITfThreadFocusSink::IID, &b)?));
            let cats: ITfCategoryMgr = CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
            self.atom.set(cats.RegisterGUID(&DISPLAY_ATTR_COMPOSING)?);
            self.atom_active.set(cats.RegisterGUID(&DISPLAY_ATTR_ACTIVE)?);
            // The keyboard is "open"; while this compartment reads closed, the key sinks pass keys through.
            Self::set_open(mgr, tid);
            self.last_openclose.set(true);
            // Subscribe to OPENCLOSE changes on the compartment's own ITfSource (fail-soft).
            if let Ok(cm) = mgr.cast::<ITfCompartmentMgr>() {
                if let Ok(comp) = cm.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) {
                    if let Ok(oc_src) = comp.cast::<ITfSource>() {
                        if let Ok(sink) = self.to_interface::<ITfCompartmentEventSink>().cast::<IUnknown>() {
                            if let Ok(cookie) = oc_src.AdviseSink(&ITfCompartmentEventSink::IID, &sink) {
                                *self.openclose_source.borrow_mut() = Some(oc_src);
                                self.openclose_cookie.set(Some(cookie));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Sets the thread's keyboard compartment to open (called from `advise` before compartment sink registration).
    fn set_open(mgr: &ITfThreadMgr, tid: u32) -> bool {
        let Ok(cm) = mgr.cast::<ITfCompartmentMgr>() else { return false };
        let was_closed = flag(&cm, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) == Some(false);
        // SAFETY: live interfaces; a failure leaves the compartment as it was.
        unsafe {
            if let Ok(c) = cm.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) {
                let _ = c.SetValue(tid, &VARIANT::from(1i32));
            }
        }
        was_closed
    }

    /// Writes `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` (`1` or `0`) under a re-entrancy guard on
    /// `reconciling_openclose`, returning whether the compartment previously read closed.
    fn set_open_val(&self, mgr: &ITfThreadMgr, tid: u32, open: bool) -> bool {
        struct ReconcileGuard<'a>(&'a Cell<bool>, bool);
        impl Drop for ReconcileGuard<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _guard = ReconcileGuard(&self.reconciling_openclose, self.reconciling_openclose.replace(true));
        let Ok(cm) = mgr.cast::<ITfCompartmentMgr>() else { return false };
        let was_closed = flag(&cm, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) == Some(false);
        // SAFETY: live interfaces; a failure leaves the compartment as it was.
        let wrote_ok = unsafe {
            cm.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
                .and_then(|c| c.SetValue(tid, &VARIANT::from(if open { 1i32 } else { 0i32 })))
                .is_ok()
        };
        if wrote_ok {
            self.last_openclose.set(open);
            self.unattributed_close.set(false);
            self.reopen_due.set(false);
        }
        was_closed
    }

    /// Reads `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` and reconciles `ascii_dims` + taskbar icon
    /// if the compartment changed externally (e.g. `Ctrl+Space`) without a prior `OnChange` call.
    /// A close goes through `take_external_close`, under the same guard as in `OnChange`.
    /// With something composed or in flight it is the same switch as in `OnChange` (`switch_composing_doc`).
    fn sync_observed_openclose(&self) -> bool {
        self.reopen_if_due();
        let open = self.openclose_reads_open();
        let prev = self.last_openclose.replace(open);
        // WIN-PUNCT-KEYPAD-1 (§2.2): close keypad unconditionally whenever `!open`, even if `comp.is_some()` or `open == prev`.
        if !open {
            self.close_keypad_and_maybe_resume_cand(false, None);
        }
        if !open && self.comp.borrow().is_none() && !client::has_pending_key() {
            self.release_s0_sel_if_open(None);
        }
        if open != prev && self.comp.borrow().is_none() && !client::has_pending_key() {
            if open {
                self.unattributed_close.set(false);
                if let Some(d) = self.focused_dim() {
                    let _ = self.remove_ascii_dim(&d);
                }
            } else {
                let _ = self.take_external_close(self.thread_unfocused.get() || keyboard_elsewhere_now());
            }
            self.sync_langbar_icon(false);
        } else if open != prev {
            let thread_unfocused = self.thread_unfocused.get() || keyboard_elsewhere_now();
            let before = self.before_openclose_change(false);
            if let OpenCloseAction::SwitchComposing { ascii } = decide_openclose_change(open, true, false, thread_unfocused, before) {
                self.reopen_due.set(false);
                self.switch_composing_doc(open, ascii);
                self.reopen_if_due();
            }
        }
        self.keyboard_open()
    }

    fn before_openclose_change(&self, same: bool) -> OpenCloseBefore {
        OpenCloseBefore {
            same,
            doc_ascii: self.focused_dim().is_some_and(|d| self.is_ascii_dim(&d)),
            reopen_due: self.reopen_due.get(),
        }
    }

    /// Opens `OPENCLOSE` again for a document that is in Chinese (`reopen_due`). Not inside `OnChange`, where the system refuses the write.
    fn reopen_if_due(&self) {
        if !self.reopen_due.get() || self.in_openclose_change.get() {
            return;
        }
        if let Some(mgr) = self.thread_mgr.borrow().clone() {
            // A failed write leaves it for the next chance.
            let _ = self.set_open_val(&mgr, self.tid.get(), true);
        }
    }

    /// The system's `Ctrl+Space` changed `OPENCLOSE` with something composed or in flight (`OpenCloseAction::SwitchComposing`): files the mode `ascii` for the
    /// document and brings the composition into it. With keys in flight that waits for their answers (`type_ahead`, `process_pending_timer_reap`).
    fn switch_composing_doc(&self, open: bool, ascii: bool) {
        if ascii && !open {
            // No document may have taken it (`unattributed_close`): the closed keyboard says English all the same.
            let _ = self.take_external_close(false);
        } else if let Some(d) = self.focused_dim() {
            if ascii {
                self.add_ascii_dim(&d);
            } else {
                let _ = self.remove_ascii_dim(&d);
                self.reopen_due.set(!open);
            }
        }
        self.idle_hint.borrow_mut().on_toggle_shown(client::now_ms());
        if client::has_pending_key() {
            self.typed_ahead.borrow_mut().push_switch(ascii);
            if ascii {
                // The window belongs to what is being left. An answer on its way may bring it back, and then the switch closes it.
                self.cand_closed();
            }
        } else if poll::frames() > 1 || !self.reconcile_comp_mode(None) {
            // Inside another call of ours, or the app refused: the window goes now, the text follows when the app lets us, at the latest before the next key.
            if ascii {
                self.cand_closed();
            }
            self.reconcile_comp_mode_later();
        }
        self.sync_langbar_icon(false);
    }

    /// Brings the open composition into the mode its document is in, when the host was not told of that yet (`switch_comp_mode`). `key_ctx`: only a
    /// composition in the context of the key at hand. `false`: the app refused the edit session, and the composition is still in the other mode.
    fn reconcile_comp_mode(&self, key_ctx: Option<&ITfContext>) -> bool {
        if client::has_pending_key() || client::blocked() {
            return true;
        }
        let Some((ctx, now)) = self.comp.borrow().as_ref().map(|c| (c.ctx.clone(), c.ascii.get())) else { return true };
        if key_ctx.is_some_and(|k| !same_com_identity(k, &ctx)) {
            return true;
        }
        let ascii = self.effective_ascii(&ctx);
        if now == ascii {
            return true;
        }
        self.poller.borrow_mut().key();
        self.invalidate_presentation();
        let (me, tid, atoms) = (ctx_id(&ctx), self.tid.get(), self.atoms());
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let done = Rc::new(Cell::new(None));
        let (d2, ctx2) = (done.clone(), ctx.clone());
        let granted = doc::request_at(session_site::MODE_SWITCH, &ctx, tid, doc::SYNC_WRITE, move |ec| {
            let svc = svc.get();
            let mut port = RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, spacing_on);
            let switched = switch_comp_mode(&mut port, ascii);
            let comp = svc.comp.borrow().clone();
            d2.set(Some((switched, modehint::capture_from_context(ec, &ctx2, comp.as_ref().map(|c| &c.composition)))));
            Ok(())
        });
        if let Err(e) = &granted {
            timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
            return false;
        }
        let Some((switched, hint)) = done.take() else { return false };
        let (applied, in_flight) = match switched {
            ModeSwitch::Same => (None, false),
            ModeSwitch::Done(a) | ModeSwitch::Ended(a) => (Some(a), false),
            ModeSwitch::Pending(a) => (a, true),
        };
        if let Some(a) = applied {
            self.page_keys_open.set(a.page_keys_open);
            self.set_sel_state(a.sel_open, Some(&ctx));
            self.apply_row_action(a.action);
            if !in_flight {
                let comp_open = self.comp.borrow().is_some();
                self.poller.borrow_mut().key_answered(a.pending && comp_open, a.pred_pending && comp_open, client::now_ms(), a.t_out, timing::record);
            }
        }
        if in_flight {
            if ascii {
                self.cand_closed();
            }
            self.poller.borrow_mut().enter_pending_key(client::now_ms());
        }
        self.poll_sync();
        self.sync_layout_sink_for_comp();
        self.sync_openclose_if_idle_ascii();
        if let Some(target) = hint {
            self.show_mode_hint(target, ascii);
        }
        true
    }

    /// `reconcile_comp_mode` in a session the app may run when it likes. Everything is asked again there: a key may have been faster.
    fn reconcile_comp_mode_later(&self) {
        let Some(ctx) = self.comp.borrow().as_ref().map(|c| c.ctx.clone()) else { return };
        let (me, tid, atoms) = (ctx_id(&ctx), self.tid.get(), self.atoms());
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let ctx2 = ctx.clone();
        let _ = doc::request_at(session_site::MODE_SWITCH_LATER, &ctx, tid, doc::ASYNC_WRITE, move |ec| {
            let here = svc.comp.borrow().as_ref().is_some_and(|c| same_com_identity(&c.ctx, &ctx2));
            if !here || !svc.active.get() || client::has_pending_key() || client::blocked() {
                return Ok(());
            }
            let ascii = svc.effective_ascii(&ctx2);
            let mut port = RealPendingKeyPort::new(svc.get(), ec, &ctx2, tid, me, atoms, &sink, spacing_on);
            match switch_comp_mode(&mut port, ascii) {
                ModeSwitch::Same => {}
                ModeSwitch::Done(a) | ModeSwitch::Ended(a) => svc.finish_pending_key_reap(TimerReapOutcome::Applied(a), Some(&ctx2)),
                ModeSwitch::Pending(_) => {
                    if let Ok(mut p) = svc.poller.try_borrow_mut() {
                        p.enter_pending_key(client::now_ms());
                    }
                    svc.poll_sync();
                }
            }
            Ok(())
        });
    }

    /// Both key entries, before a key is looked at: what the last switch of the mode left to do. What was typed ahead lives only as long as the keys in flight.
    fn settle_mode_for_key(&self, ctx: &ITfContext) -> bool {
        if client::has_pending_key() {
            return true;
        }
        self.clear_typed_ahead();
        self.reconcile_comp_mode(Some(ctx))
    }

    /// After a composition finishes, if the focused document is still in `ascii_dims` (user toggled
    /// English mid-composition and then committed), close `OPENCLOSE` so `OC` stays in lockstep
    /// with `ascii_dims` while idle. The other way round it is opened (`reopen_if_due`).
    fn sync_openclose_if_idle_ascii(&self) {
        if self.active.get() {
            self.reopen_if_due();
        }
        if self.in_openclose_change.get() {
            return;
        }
        if !self.active.get() || self.comp.borrow().is_some() || client::has_pending_key() {
            return;
        }
        if self.keyboard_open() && self.focused_dim().is_some_and(|d| self.is_ascii_dim(&d)) {
            if let Some(mgr) = self.thread_mgr.borrow().clone() {
                let _ = self.set_open_val(&mgr, self.tid.get(), false);
            }
        }
    }

    /// On a focus change to this thread or to a document: the first time a document manager gets focus, open the keyboard (see
    /// `set_open_val`); when switching between two previously-seen documents on the same thread, restore that document's
    /// `ascii_dims` state into `OPENCLOSE` so per-document English/Chinese mode stays in lockstep with `Ctrl+Space`.
    /// `dim` None means "the thread's current focus".
    fn open_if_new(&self, dim: Option<&ITfDocumentMgr>, sync_existing_doc: bool) {
        if !self.active.get() {
            return;
        }
        let Some(m) = self.thread_mgr.borrow().clone() else { return };
        // SAFETY: live interface.
        let focus = match dim {
            Some(d) => Some(d.clone()),
            None => unsafe { m.GetFocus() }.ok(),
        };
        let Some(d) = focus else { return };
        let new = !self.seen_dims.borrow().iter().any(|x| same_com_identity(x, &d));
        if new {
            let _ = self.remove_ascii_dim(&d);
            self.seen_dims.borrow_mut().push(d);
            if self.set_open_val(&m, self.tid.get(), true) {
                timing::diag(timing::EV_REOPENED);
            }
        } else if sync_existing_doc {
            let want_open = !self.is_ascii_dim(&d);
            if self.openclose_reads_open() != want_open {
                let _ = self.set_open_val(&m, self.tid.get(), want_open);
            } else {
                self.reopen_due.set(false);
                self.last_openclose.set(want_open);
                self.unattributed_close.set(false);
            }
        }
    }

    fn unadvise(&self) {
        self.unadvise_layout_sink();
        // Take BOTH `openclose_source` and `openclose_cookie` out of their cells BEFORE `UnadviseSink` (zero `RefCell` borrows held).
        let oc_src = self.openclose_source.borrow_mut().take();
        let oc_cookie = self.openclose_cookie.take();
        if let (Some(src), Some(cookie)) = (oc_src, oc_cookie) {
            // SAFETY: live `ITfSource` on `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE`; zero `RefCell` borrows held.
            unsafe {
                let _ = src.UnadviseSink(cookie);
            }
        }
        let mgr = self.thread_mgr.borrow().clone();
        // Take `langbar` out of `RefCell` BEFORE calling `RemoveItem` or `detach()` (S8/S9).
        let old_langbar = self.langbar.borrow_mut().take();
        if let Some(btn) = old_langbar {
            if let Some(mgr_ref) = mgr.as_ref() {
                if let Ok(lbm) = mgr_ref.cast::<ITfLangBarItemMgr>() {
                    let item: ITfLangBarItem = btn.to_interface::<ITfLangBarItemButton>().into();
                    // SAFETY: live `ITfLangBarItemMgr` and live COM `ITfLangBarItem`; zero `RefCell` borrows held.
                    unsafe {
                        let _ = lbm.RemoveItem(&item);
                    }
                }
            }
            btn.detach();
        }
        let Some(mgr) = mgr else { return };
        // SAFETY: live interfaces; failures at teardown are ignored.
        unsafe {
            if let Ok(src) = mgr.cast::<ITfSource>() {
                if let Some(c) = self.focus_cookie.take() {
                    let _ = src.UnadviseSink(c);
                }
                if let Some(c) = self.mgr_cookie.take() {
                    let _ = src.UnadviseSink(c);
                }
            }
            let unpreserve_down = self.simplified_key_preserved.replace(false);
            let unpreserve_up = self.simplified_key_up_preserved.replace(false);
            let unpreserve_kp_down = self.keypad_key_preserved.replace(false);
            let unpreserve_kp_up = self.keypad_key_up_preserved.replace(false);
            if unpreserve_down || unpreserve_up || unpreserve_kp_down || unpreserve_kp_up {
                if let Ok(ks) = mgr.cast::<ITfKeystrokeMgr>() {
                    if unpreserve_up {
                        let _ = ks.UnpreserveKey(&GUID_PRESERVEDKEY_SIMPLIFIED_UP, &SIMPLIFIED_PRESERVED_KEY_UP);
                    }
                    if unpreserve_down {
                        let _ = ks.UnpreserveKey(&GUID_PRESERVEDKEY_SIMPLIFIED, &SIMPLIFIED_PRESERVED_KEY);
                    }
                    if unpreserve_kp_up {
                        let _ = ks.UnpreserveKey(&GUID_PRESERVEDKEY_KEYPAD_UP, &KEYPAD_PRESERVED_KEY_UP);
                    }
                    if unpreserve_kp_down {
                        let _ = ks.UnpreserveKey(&GUID_PRESERVEDKEY_KEYPAD, &KEYPAD_PRESERVED_KEY);
                    }
                }
            }
            if self.key_sink_on.replace(false) {
                if let Ok(ks) = mgr.cast::<ITfKeystrokeMgr>() {
                    let _ = ks.UnadviseKeyEventSink(self.tid.get());
                }
            }
        }
    }

    /// Ends this instance's own composition in its own context (underline off, text stays) and tells the host to let go of it.
    fn end_own_composition(&self) {
        self.clear_null_focus_defer();
        let open = self.comp.borrow_mut().take();
        let pending_ctx = self.pending_ctx.borrow_mut().take();
        let sel_ctx = self.take_sel_ctx();
        *self.last_preedit.borrow_mut() = (Vec::new(), 0, None);
        self.clear_anchor_cache();
        self.clear_layout_retry();
        let release_ctx = open
            .as_ref()
            .map(|c| ctx_id(&c.ctx))
            .or_else(|| pending_ctx.as_ref().map(ctx_id))
            .or_else(|| sel_ctx.as_ref().map(ctx_id));
        drop(pending_ctx);
        drop(sel_ctx);
        process_focus_transfer(&mut WinFocusPort(self), release_ctx);
        if let Some(c) = open {
            doc::end_composition_later(self.tid.get(), c);
        }
        self.cand_closed();
        self.poll_ended();
        self.unadvise_layout_sink();
    }

    fn deactivate(&self) -> Result<()> {
        // S5-SECURE F1 + Seam fix (b): when never normally activated (including `TF_TMAE_SECUREMODE`),
        // run ONLY minimal zero-TLS cleanup wrapped in a cleanup-free `guard::run` so no panic can unwind
        // across COM into `LogonUI.exe`/`consent.exe` and zero `needs_drop` TLS slots are touched.
        if !self.was_activated.get() {
            return guard::run(
                Err(guard::fail()),
                || {
                    // Reset all Cell flags before borrowing `thread_mgr` so even a re-entrant borrow panic
                    // leaves no stale state, and drop `old_mgr` strictly outside the `RefCell` borrow.
                    self.tid.set(0);
                    self.active.set(false);
                    self.secure_mode.set(false);
                    self.uiless_thread.set(false);
                    self.host_draws_ui.set(false);
                    let old_mgr = self.thread_mgr.borrow_mut().take();
                    drop(old_mgr);
                    Ok(())
                },
                || {},
            );
        }
        let r = self.guarded(|| {
            self.clear_null_focus_defer();
            self.thread_unfocused.set(false);
            self.unattributed_close.set(false);
            self.close_keypad_and_maybe_resume_cand(false, None);
            self.end_own_composition();
            self.clear_anchor_cache();
            self.clear_layout_retry();
            self.shift_tap.borrow_mut().interrupt();
            self.idle_hint.borrow_mut().on_focus_or_deactivate();
            self.last_char_kind.set(LastCharKind::Unknown);
            self.last_field_sensitive.set(false);
            self.last_field_blocks_cand.set(false);
            self.langbar_sync_pending.set(false);
            let _ = self.pending_fw_hint.try_borrow_mut().map(|mut s| s.take());
            self.idle_fw_claimed.set(None);
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            self.eat_repeats_of.set(None);
            keypad::destroy();
            cand::destroy();
            self.kill_present_timer();
            self.kill_inertia_timer();
            self.kill_layout_unadvise_timer();
            modehint::destroy();
            self.unadvise();
            client::close();
            self.seen_dims.borrow_mut().clear();
            self.ascii_dims.borrow_mut().clear();
            let old_fw = self.full_width_ctxs.borrow_mut().drain_matching(|_| true);
            drop(old_fw);
            *self.last_focus_dim.borrow_mut() = None;
            *self.thread_mgr.borrow_mut() = None;
            self.tid.set(0);
            self.last_openclose.set(true);
            self.reopen_due.set(false);
            self.uiless_thread.set(false);
            self.host_draws_ui.set(false);
            self.active.set(false);
            self.secure_mode.set(false);
            self.was_activated.set(false);
            #[cfg(feature = "timing")]
            {
                self.focus_docs.borrow_mut().clear();
                doc::trace::flush_tally();
            }
            Ok(())
        });
        // Seam fix (a): unconditionally reset `active`, `secure_mode`, and `was_activated` even after a caught panic
        // in teardown so a thread transitioning normal -> deactivated -> secure mode preserves the zero-TLS invariant.
        self.active.set(false);
        self.secure_mode.set(false);
        self.was_activated.set(false);
        // After the work, not in it: a key that an App sends into one of its COM calls may make the window again, and a panic would leave it. Last of all, since
        // an App's hook may activate this instance again inside it.
        crate::bell::destroy();
        r
    }

    /// Observes a Shift key-down (from either `OnTestKeyDown` or `OnKeyDown`) or interrupts any
    /// in-progress lone-Shift press on a non-Shift key. Returns `true` iff `vk` is a Shift key.
    fn observe_shift_or_interrupt_down(&self, vk: u32, lparam: LPARAM) -> bool {
        if !shift_tap::is_shift_vk(vk) {
            self.shift_tap.borrow_mut().interrupt();
            return false;
        }
        let msg_side = shift_tap::shift_side_from_msg(vk, lparam.0);
        let zero_sc = shift_tap::is_zero_scancode_shift(vk, lparam.0);
        let env = shift_tap::read_env();
        match shift_tap::resolve_down_side(msg_side, zero_sc, env) {
            Some(side) => self.shift_tap.borrow_mut().on_shift_down(
                side,
                shift_tap::is_repeat_lparam(lparam.0),
                env,
                client::now_ms(),
            ),
            None => self.shift_tap.borrow_mut().interrupt(),
        }
        true
    }

    fn test_key_down(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<bool> {
        let vk = wparam.0 as u32;
        self.keypad_eat_close_vk.set(None);
        // S5-SECURE F5: fast-exit before any TLS (`keypad::is_open`, `client::has_pending_key`) or Win32
        // (`read_mods`, `shift_tap::read_env`) when in secure mode or inactive. In secure mode, short-circuit
        // immediately even if another thread already latched process-global `keypad::attempted()`; otherwise
        // preserve Priority 0 degraded keypad close when `was_activated || keypad::attempted()`.
        if self.secure_mode.get() || (!self.active.get() && !self.was_activated.get() && !keypad::attempted()) {
            return Ok(false);
        }
        if self.observe_shift_or_interrupt_down(vk, lparam) {
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            return Ok(false);
        }

        if self.eats_repeat(vk, shift_tap::is_repeat_lparam(lparam.0), true) {
            return Ok(true);
        }
        // WIN-PUNCT-KEYPAD-1 (§2.4 Priority 0): inspect open keypad BEFORE `!active`, `blocked()`, `pic.ok()`, or `!context_usable`.
        let raw_mods_early = read_mods();
        if clears_keypad_hotkey_held_on_down(vk, raw_mods_early, shift_tap::is_repeat_lparam(lparam.0)) {
            self.keypad_hotkey_held.set(None);
        }
        let keypad_open_entry = keypad::is_open();
        let active_now = self.active.get();
        let blocked_now = client::blocked();
        if !active_now || blocked_now {
            self.drop_inflight_for_passthrough(pic.ok().ok());
        }
        if keypad_open_entry && (!active_now || blocked_now || pic.ok().is_err()) {
            self.close_keypad_and_maybe_resume_cand(false, None);
            if matches!(
                decide_keypad_test_key_down(true, true, vk, raw_mods_early, false),
                KeypadTestKeyDecision::DegradedCloseAndEat
            ) {
                self.keypad_eat_close_vk.set(Some(vk));
                return Ok(true);
            }
        }

        if !active_now {
            self.last_char_kind.set(LastCharKind::Unknown);
            timing::diag(timing::EV_TEST_INACTIVE);
            return Ok(false);
        }
        // §5.4: the three blocks pass every key. With an empty composition the connection is checked further down (and the host
        // started from here when it is missing: explorer asks this first).
        if blocked_now {
            self.last_char_kind.set(LastCharKind::Unknown);
            timing::diag(timing::EV_TEST_UNUSABLE);
            return Ok(false);
        }
        let ctx = pic.ok()?;
        self.on_key_focus_reconcile(ctx);
        let open = self.sync_observed_openclose();
        self.idle_fw_claimed.set(None);
        let mods = raw_mods_early;
        let ctx_usable = context_usable(ctx);
        let ctx_ascii = self.is_ascii_mode(ctx);
        // SAFETY: live `ITfContext`; read-only style/class query (zero `SendMessage`).
        let ctx_password = unsafe { crate::privacy_gate::classify_context_edit(ctx) }
            == crate::privacy_gate::HwndEditKind::Password;
        self.check_inflight_field(ctx, ctx_usable, ctx_password);
        if keypad_open_entry {
            let degraded = !open || !ctx_usable || ctx_ascii || ctx_password || !keypad::is_open();
            match decide_keypad_test_key_down(true, degraded, vk, mods, false) {
                KeypadTestKeyDecision::DegradedCloseAndEat => {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                    self.keypad_eat_close_vk.set(Some(vk));
                    return Ok(true);
                }
                KeypadTestKeyDecision::DegradedCloseAndFallthrough => {
                    self.close_keypad_and_maybe_resume_cand(false, None);
                }
                KeypadTestKeyDecision::OpenEat => {
                    // SAFETY: no preconditions.
                    timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                    return Ok(true);
                }
                KeypadTestKeyDecision::ContinueNormal
                | KeypadTestKeyDecision::ClosedHotkeyEligibleEat
                | KeypadTestKeyDecision::ClosedHotkeyIneligiblePass => {}
            }
        }
        if !ctx_usable {
            self.last_char_kind.set(LastCharKind::Unknown);
            timing::diag(if open { timing::EV_TEST_CONTEXT } else { timing::EV_TEST_CLOSED });
            return Ok(false);
        }
        if clears_simplified_hotkey_held_on_down(vk, mods, shift_tap::is_repeat_lparam(lparam.0)) {
            self.simplified_hotkey_held.set(None);
        }
        // Refused here, `OnKeyDown` tries again: a key with something composed is claimed in either mode.
        let _ = self.settle_mode_for_key(ctx);
        let has_pending = client::has_pending_key();
        // WIN-PUNCT-KEYPAD-1 (§2.4 Priority 1): closed keypad IMM32 `Ctrl+Alt+,` eligibility gate.
        if !keypad::is_open() && keys::is_keypad_hotkey(vk, mods) {
            if self.is_keypad_hotkey_eligible(ctx, open, has_pending) {
                // SAFETY: no preconditions.
                timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                return Ok(true);
            }
            self.keypad_hotkey_held.set(None);
            self.last_char_kind.set(LastCharKind::Unknown);
            return Ok(false);
        }
        if !has_pending && keys::is_simplified_hotkey(vk, mods) {
            if self.is_simplified_hotkey_eligible(ctx) {
                // SAFETY: no preconditions.
                timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                return Ok(true);
            }
            self.last_char_kind.set(LastCharKind::Unknown);
            return Ok(false);
        }
        if !open && closed_keyboard_is_idle(self.comp.borrow().is_some(), self.sel_open.get(), has_pending) {
            if let Some(eat) = self.test_key_down_idle_english_fw(ctx, vk, mods) {
                if eat {
                    // SAFETY: no preconditions.
                    timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                } else if !preserves_last_char_kind(vk, mods) {
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
                }
                return Ok(eat);
            }
            if closed_openclose_allows_cjk_spacing(
                self.comp.borrow().is_some(),
                self.sel_open.get(),
                has_pending,
                self.cjk_spacing_active(),
                self.last_char_kind.get() == LastCharKind::Han,
                cjk_spacing::strict_ascii_alnum(vk, mods).is_some(),
            ) {
                // SAFETY: no preconditions.
                timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                return Ok(true);
            }
            if !preserves_last_char_kind(vk, mods) {
                self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
            }
            self.maybe_show_passthrough_idle_hint(ctx, vk, mods, true);
            timing::diag(timing::EV_TEST_CLOSED);
            return Ok(false);
        }
        let has_comp = self.comp.borrow().is_some();
        let ascii_mode = !open || self.is_ascii_mode(ctx);
        let cjk_spacing_han = self.cjk_spacing_active() && self.last_char_kind.get() == LastCharKind::Han;
        let live_cfg = if has_pending { client::last_config() } else { client::config() };
        let scheme = last_key_scheme();
        let raw_mods = mods;
        let idle = !has_comp && !self.sel_open.get() && !has_pending;
        if ascii_mode && idle {
            if let Some(eat) = self.test_key_down_idle_english_fw(ctx, vk, raw_mods) {
                if eat {
                    // SAFETY: no preconditions.
                    timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                } else if !preserves_last_char_kind(vk, raw_mods) {
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, raw_mods));
                }
                return Ok(eat);
            }
        }
        let full_width = self.is_full_width_ctx(ctx);
        let mods = keys::route_caps(vk, raw_mods, scheme, ascii_mode, idle);
        let route_mods = |s: Option<u8>| keys::route_caps(vk, raw_mods, s, ascii_mode, idle);
        match decide_test_key_down(
            vk,
            raw_mods,
            has_comp,
            self.sel_open.get(),
            self.page_keys_open.get(),
            has_pending,
            ascii_mode,
            cjk_spacing_han,
            full_width,
            live_cfg,
            scheme,
            self.window_scheme.get(),
        ) {
            TestKeyDecision::Eat => {
                // SAFETY: no preconditions.
                timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                Ok(true)
            }
            TestKeyDecision::SettleCtrlAPass => self.settle_ctrl_a_in_test_key_down(ctx, has_pending),
            TestKeyDecision::SettleClipboardPass => {
                let pass = self.settle_clipboard_chord(ctx, session_site::CLIPBOARD_IN_TEST, true) == ClipboardSettled::Yes;
                if !pass {
                    // SAFETY: no preconditions.
                    timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                }
                Ok(!pass)
            }
            TestKeyDecision::NeedReadyCheck => {
                // §5.4, §5.6: a key that would only pass through must be refused here, not let go in OnKeyDown (an IMM32 host loses it).
                if !client::ready() {
                    timing::diag(timing::EV_TEST_UNUSABLE);
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, raw_mods));
                    self.maybe_show_passthrough_idle_hint(ctx, vk, raw_mods, ascii_mode);
                    return Ok(false);
                }
                // Cold-start / post-60s-idle reconnect: Welcome just populated `LAST_CONFIG`;
                // zero-syscall mismatch check updates taskbar "解" <-> "簡" outside any edit session.
                self.sync_langbar_if_simplified_mismatched();
                // A connection made or replaced just now may belong to a host with another ClientConfig: decide again with the live one,
                // routing Caps Lock again from the raw Mods under its key scheme (WIN-CAPS-SHIFT-1: the first decision used the last-seen
                // scheme, or scheme 1 for a Caps-on key on a thread without a live connection).
                let fw_after = self.is_full_width_ctx(ctx);
                let eat = client::config().is_some_and(|cfg| {
                    eat_after_ready(vk, raw_mods, &cfg, ascii_mode, self.page_keys_open.get(), fw_after)
                });
                if eat {
                    // SAFETY: no preconditions.
                    timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
                } else {
                    let live_mods = route_mods(client::config().map(|c| c.key_scheme));
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, live_mods));
                    self.maybe_show_passthrough_idle_hint(ctx, vk, live_mods, ascii_mode);
                }
                Ok(eat)
            }
            TestKeyDecision::PassKeepKind => Ok(false),
            TestKeyDecision::PassUpdateKind => {
                self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
                self.maybe_show_passthrough_idle_hint(ctx, vk, mods, ascii_mode);
                Ok(false)
            }
        }
    }

    /// Settles an active composition (no candidate window open) on `Ctrl+A` directly inside
    /// `OnTestKeyDown` via `SYNC_WRITE` and returns `Ok(false)` (`pfEaten = FALSE`), so native TSF
    /// hosts (Win11 Notepad, Edge, Chrome, VS Code / Electron) receive the untouched `Ctrl+A` and
    /// select all. If the host refuses `SYNC_WRITE` inside `OnTestKeyDown`, leaves state untouched
    /// and returns `Ok(true)` so `OnKeyDown` runs teardown/fallback. Known limitation (188 VM):
    /// IMM32/CUAS hosts (`Win+R` `Edit`, `Notepad++` `Scintilla`) settle/commit the composition
    /// cleanly but CUAS still absorbs that `Ctrl+A` via `VK_PROCESSKEY`.
    fn settle_ctrl_a_in_test_key_down(&self, ctx: &ITfContext, has_pending: bool) -> Result<bool> {
        let me = ctx_id(ctx);
        let tid = self.tid.get();
        let svc = self.to_object();
        let ctx2 = ctx.clone();
        let granted = doc::request_at(session_site::CTRL_A_IN_TEST, ctx, tid, doc::SYNC_WRITE, move |ec| {
            let svc = svc.get();
            let mut port = RealCtrlATeardownPort { svc, ec, ctx: &ctx2, tid, me, open: None };
            let _ = process_ctrl_a_session(&mut port, has_pending);
            Ok(())
        });
        if granted.is_err() {
            // SAFETY: no preconditions.
            timing::diag_value(timing::EV_TEST_TRUE_THREAD, unsafe { GetCurrentThreadId() } as u64);
            return Ok(true);
        }
        self.poller.borrow_mut().key();
        self.invalidate_presentation();
        Ok(finish_ctrl_a(&mut RealCtrlAOuterPort(self), has_pending, false, None))
    }

    /// `Ctrl+C`, `Ctrl+X` and `Ctrl+V` with something composed or in flight (`settle_before_app_key`): in `OnTestKeyDown`, before the app gets the key, and
    /// in `OnKeyDown` where that was refused or not called. IMM32 hosts may still lose the key to the composition that ends, as with `Ctrl+A`.
    fn settle_clipboard_chord(&self, ctx: &ITfContext, site: u64, wait: bool) -> ClipboardSettled {
        let (me, tid, atoms) = (ctx_id(ctx), self.tid.get(), self.atoms());
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let done = Rc::new(Cell::new(None));
        let (d2, ctx2) = (done.clone(), ctx.clone());
        let granted = doc::request_at(site, ctx, tid, doc::SYNC_WRITE, move |ec| {
            let mut port = RealPendingKeyPort::new(svc.get(), ec, &ctx2, tid, me, atoms, &sink, spacing_on);
            d2.set(Some(settle_before_app_key(&mut port, wait)));
            Ok(())
        });
        if let Err(e) = &granted {
            timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
            return ClipboardSettled::Refused;
        }
        match done.take() {
            Some(SettleFirst::StillPending(last)) => {
                self.apply_inflight_ui(still_pending_outcome(last, false), ctx);
                self.settle_inflight(None);
                ClipboardSettled::StillPending
            }
            _ => {
                self.cand_closed();
                self.poll_ended();
                self.sync_layout_sink_for_comp();
                self.sync_openclose_if_idle_ascii();
                ClipboardSettled::Yes
            }
        }
    }

    /// `Ctrl+Z` with something composed or in flight: all of it is cleared, and the app does not get the key (Microsoft Bopomofo, measured in Edge and
    /// Notepad). An undo of the app's under an open composition mixes the two up. Its auto-repeat is eaten too: it would undo what was there before.
    fn clear_on_undo_chord(&self, ctx: &ITfContext, vk: u32) {
        self.eat_repeats_of.set(Some(vk));
        let (me, tid, atoms) = (ctx_id(ctx), self.tid.get(), self.atoms());
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let ctx2 = ctx.clone();
        let granted = doc::request_at(session_site::UNDO, ctx, tid, doc::SYNC_WRITE, move |ec| {
            void_inflight(&mut RealPendingKeyPort::new(svc.get(), ec, &ctx2, tid, me, atoms, &sink, false));
            Ok(())
        });
        if let Err(e) = &granted {
            timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
            self.end_own_composition();
        } else {
            self.cand_closed();
            self.poll_ended();
            self.sync_layout_sink_for_comp();
        }
        self.last_char_kind.set(LastCharKind::Unknown);
        self.sync_openclose_if_idle_ascii();
    }

    /// Handles a Shift key-up (from either `OnTestKeyUp` or `OnKeyUp`).
    /// `ShiftTap::on_shift_up` consumes `self.press.take()?` atomically so duplicate
    /// `OnTestKeyUp` + `OnKeyUp` notifications toggle at most once. Always returns `Ok(false)`.
    fn handle_shift_up(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<bool> {
        // S5-SECURE F5: fast-exit before `shift_tap::read_env()` or `client::now_ms()` when inactive.
        if !self.active.get() {
            return Ok(false);
        }
        let vk = wparam.0 as u32;
        if !shift_tap::is_shift_vk(vk) {
            return Ok(false);
        }
        let msg_side = shift_tap::shift_side_from_msg(vk, lparam.0);
        let zero_sc = shift_tap::is_zero_scancode_shift(vk, lparam.0);
        let env = shift_tap::read_env();
        let Some(side) = self.shift_tap.borrow().resolve_up_side(msg_side, zero_sc, env) else {
            self.shift_tap.borrow_mut().interrupt();
            return Ok(false);
        };
        let Some(side) = self.shift_tap.borrow_mut().on_shift_up(side, env, client::now_ms()) else {
            return Ok(false);
        };
        if !self.active.get() || client::blocked() || client::has_pending_key() {
            return Ok(false);
        }
        let Ok(ctx) = pic.ok() else {
            self.simplified_hotkey_held.set(None);
            return Ok(false);
        };
        let ctx = ctx.clone();
        if !context_usable(&ctx) {
            return Ok(false);
        }
        let Some(cfg) = client::config_for_shift_tap() else {
            return Ok(false);
        };
        self.sync_langbar_if_simplified_mismatched();
        if !cfg.shift_toggle || !shift_tap::side_allowed(cfg.shift_side, side) {
            return Ok(false);
        }
        let Some(dim) = self.doc_mgr_for(&ctx) else {
            return Ok(false);
        };
        self.toggle_doc_english_mode(&dim, Some(&ctx));
        Ok(false)
    }

    fn test_key_up(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<bool> {
        let vk = wparam.0 as u32;
        self.keypad_eat_close_vk.set(None);
        if clears_simplified_hotkey_held_on_up(vk) {
            self.simplified_hotkey_held.set(None);
        }
        if clears_keypad_hotkey_held_on_up(vk) {
            self.keypad_hotkey_held.set(None);
        }
        if self.eat_repeats_of.get() == Some(vk) {
            self.eat_repeats_of.set(None);
        }
        self.handle_shift_up(pic, wparam, lparam)
    }

    fn key_up(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<bool> {
        let vk = wparam.0 as u32;
        self.keypad_eat_close_vk.set(None);
        if clears_simplified_hotkey_held_on_up(vk) {
            self.simplified_hotkey_held.set(None);
        }
        if clears_keypad_hotkey_held_on_up(vk) {
            self.keypad_hotkey_held.set(None);
        }
        if self.eat_repeats_of.get() == Some(vk) {
            self.eat_repeats_of.set(None);
        }
        self.handle_shift_up(pic, wparam, lparam)
    }

    fn key_down(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<bool> {
        let vk = wparam.0 as u32;
        // S5-SECURE F5: fast-exit before any TLS (`keypad::is_open`, `client::has_pending_key`) or Win32
        // (`read_mods`, `shift_tap::read_env`) when in secure mode or inactive. In secure mode, short-circuit
        // immediately even if another thread already latched process-global `keypad::attempted()`; otherwise
        // preserve Priority 0 degraded keypad close when `was_activated || keypad::attempted()`.
        if self.secure_mode.get() || (!self.active.get() && !self.was_activated.get() && !keypad::attempted()) {
            return Ok(false);
        }
        // WIN-PUNCT-KEYPAD-1 (§2.4 Priority 0): consume paired key_down for a degraded close latched in test_key_down.
        if self.keypad_eat_close_vk.take() == Some(vk) {
            self.close_keypad_and_maybe_resume_cand(false, None);
            return Ok(true);
        }
        if self.observe_shift_or_interrupt_down(vk, lparam) {
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            return Ok(false);
        }
        if self.eats_repeat(vk, shift_tap::is_repeat_lparam(lparam.0), false) {
            return Ok(true);
        }
        let t0 = timing::now_us();
        // SAFETY: no preconditions.
        timing::diag_value(timing::EV_KEYDOWN_THREAD, unsafe { GetCurrentThreadId() } as u64);
        let raw_mods_early = read_mods();
        if clears_keypad_hotkey_held_on_down(vk, raw_mods_early, shift_tap::is_repeat_lparam(lparam.0)) {
            self.keypad_hotkey_held.set(None);
        }
        let keypad_open_entry = keypad::is_open();
        let active_now = self.active.get();
        let blocked_now = client::blocked();
        if !active_now || blocked_now {
            self.drop_inflight_for_passthrough(pic.ok().ok());
        }
        if keypad_open_entry && (!active_now || blocked_now || pic.ok().is_err()) {
            self.close_keypad_and_maybe_resume_cand(false, None);
            if matches!(
                decide_keypad_test_key_down(true, true, vk, raw_mods_early, false),
                KeypadTestKeyDecision::DegradedCloseAndEat
            ) {
                return Ok(true);
            }
        }
        if !active_now {
            self.last_char_kind.set(LastCharKind::Unknown);
            timing::diag(timing::EV_KD_INACTIVE);
            return Ok(false);
        }
        if blocked_now {
            self.last_char_kind.set(LastCharKind::Unknown);
            timing::diag(timing::EV_KD_UNUSABLE);
            return Ok(false);
        }
        let Ok(ctx) = pic.ok() else {
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            return Ok(false);
        };
        let ctx = ctx.clone();
        self.on_key_focus_reconcile(&ctx);
        let open = self.sync_observed_openclose();
        let mods = raw_mods_early;
        if clears_simplified_hotkey_held_on_down(vk, mods, shift_tap::is_repeat_lparam(lparam.0)) {
            self.simplified_hotkey_held.set(None);
        }
        let ctx_usable = context_usable(&ctx);
        let ctx_ascii = self.is_ascii_mode(&ctx);
        // SAFETY: live `ITfContext`; read-only style/class query (zero `SendMessage`).
        let ctx_password = unsafe { crate::privacy_gate::classify_context_edit(&ctx) }
            == crate::privacy_gate::HwndEditKind::Password;
        self.check_inflight_field(&ctx, ctx_usable, ctx_password);
        if keypad_open_entry {
            let degraded = !open || !ctx_usable || ctx_ascii || ctx_password || !keypad::is_open();
            if degraded {
                self.close_keypad_and_maybe_resume_cand(false, None);
                if matches!(
                    decide_keypad_test_key_down(true, true, vk, mods, false),
                    KeypadTestKeyDecision::DegradedCloseAndEat
                ) {
                    return Ok(true);
                }
            } else if keys::is_keypad_hotkey(vk, mods) {
                return self.handle_keypad_hotkey_down(&ctx, shift_tap::is_repeat_lparam(lparam.0));
            } else if let Some(nav) = keypad_key(vk, mods, self.text_is_marked(), client::has_pending_key()) {
                match nav {
                    KeypadNavKey::Escape => {
                        self.close_keypad_and_maybe_resume_cand(true, Some(&ctx));
                        if self.esc_gives_up() {
                            let me = ctx_id(&ctx);
                            let tid = self.tid.get();
                            let atoms = self.atoms();
                            let sink: ITfCompositionSink = self.to_interface();
                            let svc = self.to_object();
                            let spacing_on = self.cjk_spacing_active();
                            let ctx2 = ctx.clone();
                            let granted = doc::request_at(session_site::KEYPAD_ESC_INFLIGHT, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                                let svc = svc.get();
                                let mut port = RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, spacing_on);
                                let _ = process_pending_escape(&mut port);
                                Ok(())
                            });
                            if granted.is_err() {
                                client::escape_pending_key();
                                self.clear_pending_ctx();
                                self.end_own_composition();
                                self.sync_openclose_if_idle_ascii();
                            } else {
                                self.cand_closed();
                                self.poll_ended();
                                self.sync_layout_sink_for_comp();
                                self.sync_openclose_if_idle_ascii();
                            }
                        }
                        return Ok(true);
                    }
                    KeypadNavKey::Enter | KeypadNavKey::Slot(_) => {
                        let slot = if let KeypadNavKey::Slot(i) = nav { Some(i) } else { None };
                        // One press, one symbol, also while pinned.
                        if shift_tap::is_repeat_lparam(lparam.0) {
                            return Ok(true);
                        }
                        self.eat_repeats_of.set(Some(vk));
                        if let Some(units) = keypad::symbol(slot) {
                            if self.insert_keypad_symbol(&ctx, units.as_slice()) && !keypad::is_pinned() {
                                self.close_keypad_and_maybe_resume_cand(true, Some(&ctx));
                            }
                        }
                        return Ok(true);
                    }
                    // Held down, it would flip the pin back and forth.
                    KeypadNavKey::Pin if shift_tap::is_repeat_lparam(lparam.0) => return Ok(true),
                    other => {
                        if !keypad::handle_nav(other) {
                            self.close_keypad_and_maybe_resume_cand(false, None);
                        }
                        return Ok(true);
                    }
                }
            } else if self.is_suspended_cand() {
                // WIN-PUNCT-KEYPAD-1 (§2.4 Priority 3): non-nav key delivered to `key_down` while Flypy/Pinyin
                // candidate window is Suspended -> close keypad & restore candidate window BEFORE forwarding to core.
                let _ = self.close_keypad_and_maybe_resume_cand(true, Some(&ctx));
            }
        } else if self.is_suspended_cand() {
            // Defense-in-depth (Invariant 3): if anything closed the keypad HWND outside the choke point,
            // never leave `CandSuspendState::Suspended` orphaned across subsequent keystrokes.
            let _ = self.close_keypad_and_maybe_resume_cand(true, Some(&ctx));
        }
        if !ctx_usable {
            self.last_char_kind.set(LastCharKind::Unknown);
            timing::diag(if open { timing::EV_KD_CONTEXT } else { timing::EV_KD_CLOSED });
            return Ok(false);
        }
        if !keypad::is_open() && keys::is_keypad_hotkey(vk, mods) {
            return self.handle_keypad_hotkey_down(&ctx, shift_tap::is_repeat_lparam(lparam.0));
        }
        if !client::has_pending_key() && keys::is_simplified_hotkey(vk, mods) {
            return self.handle_simplified_hotkey_down(&ctx, shift_tap::is_repeat_lparam(lparam.0));
        }
        if !self.settle_mode_for_key(&ctx) {
            // The composition cannot be brought into the mode the key is typed in: it ends, so that the key at least comes behind it.
            self.end_own_composition();
            self.sync_openclose_if_idle_ascii();
        }
        // Every normal key: an edit session the poll timer asked for before it must not ask or write after it,
        // and any deferred poll presentation is invalidated. Not while keys are in flight: the session asked for takes their answers, and what
        // it queued for the screen stands until a newer answer is applied (`apply_inflight_ui`).
        if !client::has_pending_key() {
            self.poller.borrow_mut().key();
            self.invalidate_presentation();
        }
        if !open && closed_keyboard_is_idle(self.comp.borrow().is_some(), self.sel_open.get(), client::has_pending_key()) {
            if let Some(eat) = self.key_down_idle_english_fw(&ctx, vk, mods) {
                if !eat && !preserves_last_char_kind(vk, mods) {
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
                }
                return Ok(eat);
            }
            if !closed_openclose_allows_cjk_spacing(
                false,
                false,
                false,
                self.cjk_spacing_active(),
                self.last_char_kind.get() == LastCharKind::Han,
                cjk_spacing::strict_ascii_alnum(vk, mods).is_some(),
            ) {
                if !preserves_last_char_kind(vk, mods) {
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
                }
                self.maybe_show_passthrough_idle_hint(&ctx, vk, mods, true);
                timing::diag(timing::EV_KD_CLOSED);
                return Ok(false);
            }
        }
        let ascii_mode = !open || self.is_ascii_mode(&ctx);
        let shift_toggle_on = client::last_config().is_some_and(|c| c.shift_toggle);
        let raw_mods = mods;
        // WIN-CAPS-SHIFT-1 §2.2: same route as `OnTestKeyDown`: scheme 1 Chinese mode clears `caps` so keys behave like Caps off.
        let idle = self.comp.borrow().is_none() && !self.sel_open.get() && !client::has_pending_key();
        // A host can send `OnKeyDown` with no `OnTestKeyDown` before it (Win11 Notepad, the first key of a new process: 188 VM
        // 2026-12-19). Without a live connection the scheme is unknown or cached from before an idle close (the host may have
        // restarted with another), and a Caps-on letter would be routed under it. Connect first, as `OnTestKeyDown` does, so the
        // key is routed under the live scheme.
        if key_down_needs_ready(vk, raw_mods, idle, ascii_mode, client::config(), self.page_keys_open.get()) {
            let _ = client::ready();
        }
        let mods = keys::route_caps(vk, raw_mods, last_key_scheme(), ascii_mode, idle);
        if vk == 0x1B && !mods.alt && !mods.win && !mods.ctrl && self.esc_gives_up() {
            let me = ctx_id(&ctx);
            let tid = self.tid.get();
            let atoms = self.atoms();
            let sink: ITfCompositionSink = self.to_interface();
            let svc = self.to_object();
            let spacing_on = self.cjk_spacing_active();
            let ctx2 = ctx.clone();
            let granted = doc::request_at(session_site::ESC_INFLIGHT, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                let svc = svc.get();
                let mut port = RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, spacing_on);
                let _ = process_pending_escape(&mut port);
                Ok(())
            });
            if granted.is_err() {
                client::escape_pending_key();
                self.clear_pending_ctx();
                self.end_own_composition();
                self.sync_openclose_if_idle_ascii();
                if let Err(e) = &granted {
                    timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
                }
                return Ok(false);
            }
            self.cand_closed();
            self.poll_ended();
            self.sync_layout_sink_for_comp();
            self.sync_openclose_if_idle_ascii();
            return Ok(true);
        }
        let has_comp = self.comp.borrow().is_some();
        let sel_open = self.sel_open.get();
        let has_pending = client::has_pending_key();
        if (has_comp || sel_open || has_pending) && keys::is_ctrl_a(vk, raw_mods) {
            let me = ctx_id(&ctx);
            let tid = self.tid.get();
            let svc = self.to_object();
            let ctx2 = ctx.clone();
            let granted = doc::request_at(session_site::CTRL_A, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                let svc = svc.get();
                let mut port = RealCtrlATeardownPort { svc, ec, ctx: &ctx2, tid, me, open: None };
                let _ = process_ctrl_a_session(&mut port, has_pending);
                Ok(())
            });
            let refused_hr = granted.as_ref().err().map(|e| e.code().0 as u32 as u64);
            return Ok(finish_ctrl_a(&mut RealCtrlAOuterPort(self), has_pending, sel_open, refused_hr));
        }
        // The system's own switch, in a host that calls this without `OnTestKeyDown`: it must not wait for the answers in front.
        if has_pending && keys::is_ctrl_space(vk, raw_mods) {
            return Ok(false);
        }
        if has_comp || sel_open || has_pending {
            match keys::edit_chord(vk, raw_mods) {
                Some(EditChord::Clipboard) => {
                    return Ok(match self.settle_clipboard_chord(&ctx, session_site::CLIPBOARD, false) {
                        ClipboardSettled::Yes => false,
                        // Eaten, as every key that has to see the answers in front of it.
                        ClipboardSettled::StillPending => true,
                        ClipboardSettled::Refused => {
                            self.end_own_composition();
                            self.last_char_kind.set(LastCharKind::Unknown);
                            self.sync_openclose_if_idle_ascii();
                            false
                        }
                    });
                }
                Some(EditChord::Undo) => {
                    self.clear_on_undo_chord(&ctx, vk);
                    return Ok(true);
                }
                Some(EditChord::SelectAll) | None => {}
            }
        }
        if client::has_pending_key() {
            if keys::is_typing_key(vk, mods) {
                let _ = self.idle_hint.borrow_mut().on_typing_key(shift_toggle_on, true, client::now_ms());
            }
            // As below. When the answers come, they say what the Enter does; its repeats stay here whatever becomes of it.
            let on_mark = map_key(vk, mods, false).is_some_and(client::adds_marked) && self.text_is_marked();
            let me = ctx_id(&ctx);
            let tid = self.tid.get();
            let atoms = self.atoms();
            let sink: ITfCompositionSink = self.to_interface();
            let svc = self.to_object();
            let spacing_on = self.cjk_spacing_active();
            let is_repeat = shift_tap::is_repeat_lparam(lparam.0);
            let outcome = Rc::new(Cell::new(Outcome::default()));
            let (o2, ctx2) = (outcome.clone(), ctx.clone());
            let granted = doc::request_at(session_site::KEY_BEHIND_INFLIGHT, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                let svc = svc.get();
                let mut port = RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, spacing_on);
                port.is_repeat = is_repeat;
                let res = process_next_key_during_pending(&mut port, vk, raw_mods, ascii_mode, t0);
                let out = match res {
                    NextKeyOutcome::Applied { applied, emit_ev_key } => Outcome {
                        ran: applied.ran,
                        eaten: applied.eaten,
                        page_keys_open: applied.page_keys_open,
                        sel_open: applied.sel_open,
                        action: applied.action,
                        pending: applied.pending,
                        pred_pending: applied.pred_pending,
                        emit_ev_key,
                        t_out: applied.t_out,
                        ..Default::default()
                    },
                    NextKeyOutcome::EnteredPendingWithUi(applied_n) => Outcome {
                        ran: false,
                        eaten: true,
                        page_keys_open: applied_n.page_keys_open,
                        sel_open: applied_n.sel_open,
                        action: applied_n.action,
                        keep_ui: false,
                        entered_pending: true,
                        ..Default::default()
                    },
                    NextKeyOutcome::EnteredPendingKeepUi => Outcome {
                        eaten: true,
                        keep_ui: true,
                        entered_pending: true,
                        ..Default::default()
                    },
                    NextKeyOutcome::Pipelined(applied) => still_pending_outcome(applied, true),
                    NextKeyOutcome::KeepStillPending(applied) => still_pending_outcome(applied, false),
                    NextKeyOutcome::Aborted { eaten } => Outcome {
                        eaten,
                        pass: true,
                        ..Default::default()
                    },
                    NextKeyOutcome::Passthrough => Outcome::default(),
                };
                o2.set(out);
                Ok(())
            });
            if on_mark {
                self.eat_repeats_of.set(Some(vk));
            }
            if let Err(e) = &granted {
                timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
                // The key goes to the app: the answers still to come must not be written after it.
                self.end_own_composition();
                self.sync_openclose_if_idle_ascii();
                self.sync_langbar_if_simplified_mismatched();
                return Ok(on_mark);
            }
            let o = outcome.take();
            if o.still_pending {
                cand::prewarm();
                let pipelined = o.pipelined;
                self.apply_inflight_ui(o, &ctx);
                if pipelined {
                    self.poller.borrow_mut().extend_pending_key(client::now_ms());
                }
                self.settle_inflight(None);
                self.sync_langbar_if_simplified_mismatched();
                return Ok(true);
            }
            if o.entered_pending {
                cand::prewarm();
                self.apply_inflight_ui(o, &ctx);
                self.poller.borrow_mut().enter_pending_key(client::now_ms());
                self.poll_sync();
                self.sync_layout_sink_for_comp();
                self.sync_langbar_if_simplified_mismatched();
                return Ok(true);
            }
            if o.pass {
                self.cand_closed();
                self.poll_ended();
                self.sync_layout_sink_for_comp();
                self.sync_openclose_if_idle_ascii();
                self.sync_langbar_if_simplified_mismatched();
                return Ok(o.eaten || on_mark);
            }
            if o.ran || o.eaten {
                if o.eaten {
                    cand::prewarm();
                }
                self.invalidate_presentation();
                self.page_keys_open.set(o.page_keys_open);
                self.set_sel_state(o.sel_open, Some(&ctx));
                self.apply_row_action(o.action);
            }
            if o.ran {
                if o.emit_ev_key {
                    timing::record(timing::EV_KEY, t0, timing::now_us());
                }
                let comp_open = self.comp.borrow().is_some();
                self.settle_inflight(Some((o.pending && comp_open, o.pred_pending && comp_open, o.t_out)));
                self.sync_layout_sink_for_comp();
                if !comp_open {
                    self.sync_openclose_if_idle_ascii();
                }
            } else if o.eaten {
                self.poll_ended();
                self.sync_layout_sink_for_comp();
                self.sync_openclose_if_idle_ascii();
            } else {
                self.settle_inflight(None);
            }
            self.sync_langbar_if_simplified_mismatched();
            return Ok(o.eaten);
        }
        let window = self.sel_open.get();
        let composing_now = self.comp.borrow().is_some() || window;
        // Defer shift_toggle evaluation until after client::key() may connect and cache Welcome.config.
        let idle_due = keys::is_typing_key(vk, mods)
            && self.idle_hint.borrow_mut().on_typing_key(true, composing_now, client::now_ms());
        if ascii_mode && !composing_now {
            if let Some(eat) = self.key_down_idle_english_fw(&ctx, vk, raw_mods) {
                if !eat && !preserves_last_char_kind(vk, raw_mods) {
                    self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, raw_mods));
                }
                return Ok(eat);
            }
            if self.cjk_spacing_active() && self.last_char_kind.get() == LastCharKind::Han {
                if let Some(ch) = cjk_spacing::strict_ascii_alnum(vk, mods) {
                    let tid = self.tid.get();
                    let svc = self.to_object();
                    let ctx2 = ctx.clone();
                    let ok = Rc::new(Cell::new(false));
                    let ok2 = ok.clone();
                    let hint_target = Rc::new(Cell::new(None));
                    let ht2 = hint_target.clone();
                    let granted = doc::request_at(session_site::ENGLISH_SPACING, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                        let svc = svc.get();
                        let mut kind = svc.last_char_kind.get();
                        let r = doc::insert_spaced_ascii(ec, &ctx2, ch, &mut kind);
                        svc.last_char_kind.set(if r.is_ok() { kind } else { LastCharKind::Unknown });
                        ok2.set(r.is_ok());
                        if r.is_ok() && idle_due && shift_toggle_on {
                            ht2.set(modehint::capture_from_context(ec, &ctx2, None));
                        }
                        r
                    });
                    if let Err(e) = &granted {
                        self.last_char_kind.set(LastCharKind::Unknown);
                        timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
                    } else if ok.get() {
                        if let Some(target) = hint_target.take() {
                            self.show_mode_hint(target, true);
                        }
                    }
                    return Ok(granted.is_ok() && ok.get());
                }
            }
            if idle_due && shift_toggle_on {
                self.show_idle_mode_hint(&ctx, true);
            }
            if !preserves_last_char_kind(vk, mods) {
                self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
            }
            return Ok(false);
        }
        let Some(raw_k) = map_key(vk, mods, self.page_keys_open.get()) else {
            if idle_due && shift_toggle_on {
                self.show_idle_mode_hint(&ctx, ascii_mode);
            }
            if !composing_now && !preserves_last_char_kind(vk, mods) {
                self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
            }
            timing::diag(timing::EV_KD_UNMAPPED);
            return Ok(false);
        };
        if !composing_now && raw_k.kind == keys::KIND_KEYPAD {
            if idle_due && shift_toggle_on {
                self.show_idle_mode_hint(&ctx, ascii_mode);
            }
            self.last_char_kind.set(cjk_spacing::passthrough_next_kind(vk, mods));
            return Ok(false);
        }
        let k = if ascii_mode && composing_now && self.ascii_on_cfg() {
            keys::translate_ascii_composing(raw_k)
        } else {
            raw_k
        };
        // An Enter on marked text adds a word or does nothing: neither it nor its repeats are the app's, also when the host has gone and the text with it
        // (docs/spec/windows-tip.md §5.6). Nothing is in flight here, so the mark on the screen is the one there is.
        let on_mark = client::adds_marked(k) && self.text_is_marked();
        if on_mark {
            self.eat_repeats_of.set(Some(vk));
        }
        let me = ctx_id(&ctx);
        let tid = self.tid.get();
        let atoms = self.atoms();
        let sink: ITfCompositionSink = self.to_interface();
        let svc = self.to_object();
        let spacing_on = self.cjk_spacing_active();
        let outcome = Rc::new(Cell::new(Outcome::default()));
        let (o2, ctx2) = (outcome.clone(), ctx.clone());
        // Step 2: everything happens inside the edit session. If the app refuses the synchronous request nothing is sent to the host.
        let granted = doc::request_at(session_site::KEY_DOWN, &ctx, tid, doc::SYNC_WRITE, move |ec| {
            let svc = svc.get();
            let comp_range = svc.comp.borrow().as_ref().and_then(|c| {
                if c.ctx.as_raw() != ctx2.as_raw() {
                    return None;
                }
                // SAFETY: live composition verified to belong to `ctx2` in `ec`.
                unsafe { c.composition.GetRange().ok() }
            });
            let composing = svc.comp.borrow().is_some();
            let composing_before = composing || svc.sel_open.get();
            // WIN-W4 §1.3 (F8): sample `GUID_PROP_INPUTSCOPE` & Win32 Edit/RichEdit `ES_PASSWORD` before every `ClientMsg::Key` inside the sync edit session.
            // SAFETY: `ec` is the active edit session cookie for `ctx2`.
            let privacy = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
            svc.last_field_sensitive.set(!privacy.allow_learning);
            svc.last_field_blocks_cand.set(privacy.blocks_hint());
            // Parity with `handle_cand_action`: if an S0 symbol menu is open and the context now reports
            // PASSWORD_OR_PIN / ES_PASSWORD (`suppress_cand`), release host and close the menu before sending any key.
            if !composing && svc.sel_open.get() && privacy.suppress_cand {
                svc.last_char_kind.set(LastCharKind::Unknown);
                client::release(me);
                o2.set(Outcome {
                    ran: true,
                    eaten: false,
                    page_keys_open: false,
                    sel_open: false,
                    action: RowAction::Hide,
                    ..Default::default()
                });
                return Ok(());
            }
            let allow_learning = svc.active.get() && privacy.allow_learning;
            // WIN-W5 §1.1, §1.2: read left context ONLY at composition start on a character key (no mod or Shift),
            // when active (not TF_TMAE_SECUREMODE), token-allowed, and not a privacy-blocked / unknown app.
            let left_context = if svc.active.get()
                && !composing
                && !svc.sel_open.get()
                && leftctx::should_read_for_key(k)
                && client::allows_left_context()
            {
                let trim_spaces = client::last_config().is_some_and(|c| c.space_behavior == 1 && matches!(c.layout, 0 | 1));
                match appinfo::process_info() {
                    Some(info) if !info.privacy_blocked => doc::read_left_context(ec, &ctx2, info.is_terminal, trim_spaces),
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let fw_before = svc.is_full_width_ctx(&ctx2);
            // If the answer comes late, OnKeyDown has returned Ok(true) (pfEaten = TRUE): the deferred answer must treat the key as claimed when
            // checking Rule 21 printable-ASCII passthrough.
            let meta = PendingKeyMeta { vk, mods: mods_to_bits(raw_mods), composing_before: true, is_shift_space: false, t_start_us: t0 };
            let reply = client::key(me, k, composing_before, allow_learning, left_context, &meta);
            // Event 66 starts when the answer is in hand.
            let t_out = timing::now_us();
            let out = match reply {
                Reply::Out(o) => o,
                Reply::Pending => {
                    svc.set_pending_ctx(&ctx2);
                    o2.set(Outcome {
                        eaten: true,
                        keep_ui: true,
                        entered_pending: true,
                        ..Default::default()
                    });
                    return Ok(());
                }
                Reply::Pass => {
                    // docs/spec/windows-tip.md §5.6, first row: with a composition or S0 symbol menu open, the host's state
                    // is gone or out of reach. End composition/menu and eat the key; without either, pass the key on.
                    svc.last_char_kind.set(LastCharKind::Unknown);
                    svc.clear_anchor_cache();
                    svc.clear_layout_retry();
                    let open = svc.comp.borrow_mut().take();
                    let was_sel_open = svc.sel_open.get();
                    svc.set_sel_state(false, None);
                    *svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                    if let Some(c) = open {
                        end_stale(ec, &ctx2, tid, c);
                        o2.set(Outcome { eaten: true, ..Default::default() });
                    } else if was_sel_open {
                        o2.set(Outcome { eaten: true, ..Default::default() });
                    }
                    return Ok(());
                }
            };
            o2.set(Outcome { ran: true, ..Default::default() });
            // A composition this instance left open while another owner took the engine is stale: end it before anything else.
            if out.took_over {
                svc.last_char_kind.set(LastCharKind::Unknown);
                svc.clear_anchor_cache();
                svc.clear_layout_retry();
                let stale = svc.comp.borrow_mut().take();
                *svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                if let Some(s) = stale {
                    end_stale(ec, &ctx2, tid, s);
                }
            }
            // The core returned non-zero: not handled, the document is not touched (shanjie.h).
            if out.core_error {
                return Ok(());
            }
            let fw_synced = svc.set_full_width_ctx(&ctx2, out.full_width, Some(out.config_gen));
            let adopted_fw = full_width_out_adopted(client::config(), out.config_gen, out.full_width);
            let fw_toggled = adopted_fw.is_some_and(|fw| fw != fw_before);
            let mut kind = svc.last_char_kind.get();
            match svc.apply_doc(ec, &ctx2, &sink, atoms, &out, spacing_on, &mut kind) {
                Ok(hl_applied) => {
                    let eaten = if let Some(ch) = passthrough_commit_char(composing_before, &out, vk, raw_mods) {
                        let res = if spacing_on && kind == LastCharKind::Han && cjk_spacing::strict_ascii_alnum(vk, raw_mods).is_some() {
                            doc::insert_spaced_ascii(ec, &ctx2, ch, &mut kind)
                        } else {
                            let r = doc::insert_plain_ascii(ec, &ctx2, ch);
                            if r.is_ok() {
                                kind = cjk_spacing::passthrough_next_kind(vk, raw_mods);
                            }
                            r
                        };
                        if res.is_ok() {
                            true
                        } else {
                            kind = LastCharKind::Unknown;
                            false
                        }
                    } else {
                        if !out.handled {
                            kind = cjk_spacing::passthrough_next_kind(vk, raw_mods);
                        }
                        out.handled
                    };
                    svc.last_char_kind.set(kind);
                    svc.record_last_preedit(&out, hl_applied);
                    // The text rectangle can only be read inside this session; the window itself is touched after it (docs/spec/windows-tip.md §3.15).
                    let mut page_keys_open = keys::page_keys_open(&out);
                    let mut sel_open = out.candidate_selected >= 0;
                    let mut action = capture_action(ec, &ctx2, &svc.comp, &svc.last_anchor, &out, t_out, privacy.suppress_cand, ascii_mode);
                    // SEC-SM-01 / §2.3: if S0 symbol menu capture was suppressed or returned None, release host immediately.
                    if svc.comp.borrow().is_none() && sel_open && !matches!(action, RowAction::Replace(Some(PopupShow::Cand(_)))) {
                        client::release(me);
                        sel_open = false;
                        page_keys_open = false;
                        action = RowAction::Hide;
                    }
                    let fw_hint = if fw_toggled && !privacy.blocks_hint() {
                        let hint_comp = svc.comp.borrow().clone();
                        modehint::capture_from_context(ec, &ctx2, hint_comp.as_ref().map(|c| &c.composition))
                            .map(|t| (t, out.full_width))
                    } else {
                        None
                    };
                    let mode_hint = if fw_hint.is_none() && should_show_post_key_idle_hint(idle_due, client::last_config(), privacy.blocks_hint()) {
                        let hint_comp = svc.comp.borrow().clone();
                        modehint::capture_from_context(ec, &ctx2, hint_comp.as_ref().map(|c| &c.composition))
                    } else {
                        None
                    };
                    o2.set(Outcome {
                        ran: true,
                        eaten,
                        page_keys_open,
                        sel_open,
                        action,
                        mode_hint,
                        fw_changed: fw_synced || fw_toggled,
                        fw_hint,
                        pending: out.pending,
                        pred_pending: out.pred_pending,
                        keep_ui: false,
                        t_out,
                        ..Default::default()
                    });
                }
                Err(e) => {
                    // The document and the engine disagree now: drop both sides.
                    timing::record(timing::EV_DOC_APPLY_FAILED, timing::doc_apply_site::KEY_DOWN, u64::from(e.hr));
                    o2.set(Outcome { ran: true, eaten: e.eats_key(&out), ..Default::default() });
                    svc.last_char_kind.set(LastCharKind::Unknown);
                    svc.clear_anchor_cache();
                    svc.clear_layout_retry();
                    let open = svc.comp.borrow_mut().take();
                    *svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                    if let Some(c) = open {
                        let _ = doc::end_composition(ec, &c);
                    }
                    client::release(me);
                }
            }
            Ok(())
        });
        if let Err(e) = &granted {
            timing::diag_value(timing::EV_KEY_SESSION_REFUSED, e.code().0 as u32 as u64);
        }
        let o = outcome.take();
        if o.entered_pending {
            if granted.is_ok() {
                cand::prewarm();
                self.poller.borrow_mut().enter_pending_key(client::now_ms());
                self.poll_sync();
                self.sync_layout_sink_for_comp();
                self.sync_langbar_if_simplified_mismatched();
                return Ok(true);
            }
            self.clear_pending_ctx();
            self.clear_anchor_cache();
            client::transfer_pending_to_late();
            self.cand_closed();
            self.poll_ended();
            self.sync_layout_sink_for_comp();
            self.sync_langbar_if_simplified_mismatched();
            return Ok(on_mark);
        }
        // The candidate window / prediction bar follows the answer, outside the edit session.
        if o.ran || o.eaten {
            if o.eaten {
                cand::prewarm();
            }
            if granted.is_ok() {
                self.page_keys_open.set(o.page_keys_open);
                self.set_sel_state(o.sel_open, Some(&ctx));
                self.apply_row_action(o.action);
            } else {
                self.cand_closed();
            }
        }
        if granted.is_ok() {
            if let Some((target, fw)) = o.fw_hint {
                self.show_full_width_hint(target, fw);
            } else if let Some(hint_target) = o.mode_hint {
                self.show_mode_hint(hint_target, ascii_mode);
            }
        }
        if o.fw_changed {
            self.sync_langbar_icon(false);
        }
        if o.ran {
            // Event 3 ends after the window is updated: the DLL's whole share of one key.
            timing::record(timing::EV_KEY, t0, timing::now_us());
            if granted.is_err() {
                // The job did not finish (a panic in it): same cleanup.
                self.comp.borrow_mut().take();
                *self.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                self.clear_anchor_cache();
                self.clear_layout_retry();
                self.last_char_kind.set(LastCharKind::Unknown);
                client::release(me);
            }
            let comp_open = granted.is_ok() && self.comp.borrow().is_some();
            self.poller.borrow_mut().key_answered(o.pending && comp_open, o.pred_pending && comp_open, client::now_ms(), o.t_out, timing::record);
            self.poll_sync();
            self.sync_layout_sink_for_comp();
            if !comp_open {
                self.sync_openclose_if_idle_ascii();
            }
        } else if o.eaten {
            // The composition was ended because the host was out of reach (§5.6).
            self.poll_ended();
            self.sync_layout_sink_for_comp();
            self.sync_openclose_if_idle_ascii();
        } else if granted.is_err() {
            self.sync_layout_sink_for_comp();
        }
        self.sync_langbar_if_simplified_mismatched();
        Ok(on_mark || (o.eaten && granted.is_ok()))
    }

    /// Shows the last answer that was applied while a key at hand was eaten or went into flight (none: `keep_ui`).
    fn apply_inflight_ui(&self, o: Outcome, ctx: &ITfContext) {
        if o.keep_ui {
            return;
        }
        self.invalidate_presentation();
        self.page_keys_open.set(o.page_keys_open);
        self.set_sel_state(o.sel_open, Some(ctx));
        self.apply_row_action(o.action);
        self.sync_layout_sink_for_comp();
    }

    /// Mouse click / wheel / footer button action from `cand.rs` (WIN-W2 §1.3, WIN-W8 §1.2, §1.3, W8-01, W8-02).
    fn handle_cand_action(&self, action: cand::CandAction) {
        let _frame = poll::Frame::own_window();
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::MOUSE);
        guard::run(
            (),
            || {
                if !self.active.get() {
                    return;
                }
                if matches!(action, cand::CandAction::Settings) {
                    // Shares the exact single W8-01 `launch_settings()` gate with `ITfFnConfigure::Show`.
                    let _ = launch_settings();
                    return;
                }
                if client::blocked() {
                    return;
                }
                if client::has_pending_key() {
                    match classify_cand_action_pending(client::peek_pending_key()) {
                        CandPendingAction::WaitingDiscard => {
                            timing::record(timing::EV_PENDING_KEY, timing::pending_key_ev::PICK_DISCARD, 0);
                            return;
                        }
                        CandPendingAction::NeedReapSession => {
                            let ctx = self.pending_ctx.borrow().clone();
                            let Some(ctx) = ctx else {
                                self.clear_pending_ctx();
                                client::transfer_pending_to_late();
                                self.cand_closed();
                                self.poll_ended();
                                self.sync_layout_sink_for_comp();
                                timing::record(timing::EV_PENDING_KEY, timing::pending_key_ev::PICK_DISCARD, 1);
                                return;
                            };
                            let me = ctx_id(&ctx);
                            let tid = self.tid.get();
                            let atoms = self.atoms();
                            let sink: ITfCompositionSink = self.to_interface();
                            let svc = self.to_object();
                            let spacing_on = self.cjk_spacing_active();
                            let outcome = Rc::new(Cell::new(Outcome::default()));
                            let (o2, ctx2) = (outcome.clone(), ctx.clone());
                            let granted = doc::request_at(session_site::CAND_REAPS_INFLIGHT, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                                let svc = svc.get();
                                let mut port = RealPendingKeyPort::new(svc, ec, &ctx2, tid, me, atoms, &sink, spacing_on);
                                match process_pending_timer_reap(&mut port) {
                                    TimerReapOutcome::Applied(applied) => o2.set(Outcome {
                                        ran: applied.ran,
                                        eaten: applied.eaten,
                                        page_keys_open: applied.page_keys_open,
                                        sel_open: applied.sel_open,
                                        action: applied.action,
                                        pending: applied.pending,
                                        pred_pending: applied.pred_pending,
                                        t_out: applied.t_out,
                                        ..Default::default()
                                    }),
                                    TimerReapOutcome::StillPending => o2.set(Outcome {
                                        still_pending: true,
                                        keep_ui: true,
                                        ..Default::default()
                                    }),
                                    TimerReapOutcome::Failed | TimerReapOutcome::ApplyFailed => o2.set(Outcome {
                                        pass: true,
                                        ..Default::default()
                                    }),
                                    TimerReapOutcome::NoPending => {}
                                }
                                Ok(())
                            });
                            timing::record(timing::EV_PENDING_KEY, timing::pending_key_ev::PICK_DISCARD, 1);
                            if granted.is_ok() {
                                let o = outcome.take();
                                if o.still_pending {
                                    self.settle_inflight(None);
                                } else if o.ran {
                                    self.invalidate_presentation();
                                    self.page_keys_open.set(o.page_keys_open);
                                    self.set_sel_state(o.sel_open, Some(&ctx));
                                    let comp_open = self.comp.borrow().is_some();
                                    if !comp_open
                                        && self.sel_open.get()
                                        && (!self.keyboard_open() || self.is_ascii_mode(&ctx))
                                    {
                                        self.release_s0_sel_if_open(Some(&ctx));
                                    } else {
                                        self.apply_row_action(o.action);
                                    }
                                    self.settle_inflight(Some((o.pending && comp_open, o.pred_pending && comp_open, o.t_out)));
                                    self.sync_layout_sink_for_comp();
                                    if !comp_open {
                                        self.sync_openclose_if_idle_ascii();
                                    }
                                } else if o.pass {
                                    self.cand_closed();
                                    self.poll_ended();
                                    self.sync_layout_sink_for_comp();
                                    self.sync_openclose_if_idle_ascii();
                                } else {
                                    self.settle_inflight(None);
                                    self.sync_layout_sink_for_comp();
                                }
                            }
                            self.sync_langbar_if_simplified_mismatched();
                            return;
                        }
                        CandPendingAction::Proceed => {}
                    }
                }
                if let cand::CandAction::Expand { vertical: true } = action {
                    // Strict §1.2 safety guard: NEVER send Tab to expand vertical window under key_scheme != 1.
                    if client::config().is_none_or(|c| c.key_scheme != 1) {
                        return;
                    }
                }
                self.poller.borrow_mut().key();
                self.invalidate_presentation();
                let ctx = self
                    .comp
                    .borrow()
                    .as_ref()
                    .map(|c| c.ctx.clone())
                    .or_else(|| if self.sel_open.get() { self.sel_ctx.borrow().clone() } else { None });
                let Some(ctx) = ctx else {
                    self.cand_closed();
                    self.poll_ended();
                    self.sync_layout_sink_for_comp();
                    return;
                };
                let me = ctx_id(&ctx);
                let tid = self.tid.get();
                let atoms = self.atoms();
                let sink: ITfCompositionSink = self.to_interface();
                let svc = self.to_object();
                let spacing_on = self.cjk_spacing_active();
                let outcome = Rc::new(Cell::new(Outcome::default()));
                let (o2, ctx2) = (outcome.clone(), ctx.clone());
                let granted = doc::request_at(session_site::CAND_ACTION, &ctx, tid, doc::SYNC_WRITE, move |ec| {
                    let svc = svc.get();
                    let has_comp = svc.comp.borrow().as_ref().is_some_and(|c| same_com_identity(&c.ctx, &ctx2));
                    let has_s0_sel = !has_comp
                        && svc.comp.borrow().is_none()
                        && svc.sel_open.get()
                        && svc.sel_ctx.borrow().as_ref().is_some_and(|c| same_com_identity(c, &ctx2));
                    if !has_comp && !has_s0_sel {
                        return Ok(());
                    }
                    let comp_range = if has_comp {
                        svc.comp.borrow().as_ref().and_then(|c| {
                            // SAFETY: live composition verified above to belong to `ctx2` in `ec`.
                            unsafe { c.composition.GetRange().ok() }
                        })
                    } else {
                        None
                    };
                    // WIN-W4 §1.3 (F8): sample `GUID_PROP_INPUTSCOPE` & Win32 Edit/RichEdit `ES_PASSWORD` inside the sync edit session.
                    // SAFETY: `ec` is the active edit session cookie for `ctx2`.
                    let privacy = unsafe { crate::privacy_gate::sample_context(ec, &ctx2, comp_range.as_ref()) };
                    svc.last_field_sensitive.set(!privacy.allow_learning);
                    svc.last_field_blocks_cand.set(privacy.blocks_hint());
                    // SEC-SM-03(3): in S0 symbol menu, if the field turned into a password/PIN field, abort immediately without sending pick/page/Expand.
                    if !has_comp && privacy.suppress_cand {
                        client::release(me);
                        o2.set(Outcome {
                            ran: true,
                            eaten: false,
                            page_keys_open: false,
                            sel_open: false,
                            action: RowAction::Hide,
                            ..Default::default()
                        });
                        return Ok(());
                    }
                    let reply = match action {
                        cand::CandAction::Pick(index) => client::pick(me, index),
                        cand::CandAction::Page(delta) => client::page(me, delta),
                        cand::CandAction::Expand { vertical } => {
                            let kind = if vertical { 13 /* TAB */ } else { 10 /* DOWN */ };
                            let allow_learning = svc.active.get() && privacy.allow_learning;
                            let vk = if vertical { 0x09 } else { 0x28 };
                            let meta = PendingKeyMeta { vk, mods: 0, composing_before: true, is_shift_space: false, t_start_us: timing::now_us() };
                            client::key(me, Key { kind, ch: 0, modifiers: 0 }, true, allow_learning, Vec::new(), &meta)
                        }
                        cand::CandAction::Settings => return Ok(()),
                    };
                    let t_out = timing::now_us();
                    let out = match reply {
                        Reply::Out(o) => o,
                        Reply::Pending => {
                            svc.set_pending_ctx(&ctx2);
                            o2.set(Outcome {
                                eaten: true,
                                keep_ui: true,
                                entered_pending: true,
                                ..Default::default()
                            });
                            return Ok(());
                        }
                        Reply::Pass => {
                            svc.last_char_kind.set(LastCharKind::Unknown);
                            svc.clear_anchor_cache();
                            svc.clear_layout_retry();
                            let open = svc.comp.borrow_mut().take();
                            *svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                            if let Some(c) = open {
                                end_stale(ec, &ctx2, tid, c);
                            }
                            o2.set(Outcome { eaten: true, ..Default::default() });
                            return Ok(());
                        }
                    };
                    if out.took_over {
                        svc.last_char_kind.set(LastCharKind::Unknown);
                        svc.clear_anchor_cache();
                        svc.clear_layout_retry();
                        let stale = svc.comp.borrow_mut().take();
                        *svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                        if let Some(s) = stale {
                            end_stale(ec, &ctx2, tid, s);
                        }
                    }
                    // On `core_error && !took_over` (`rc == 2`), preserve document, UI, last_char_kind, and in-flight poll flags!
                    if out.core_error {
                        o2.set(Outcome {
                            ran: true,
                            keep_ui: !out.took_over,
                            pending: out.pending,
                            pred_pending: out.pred_pending,
                            t_out,
                            ..Default::default()
                        });
                        return Ok(());
                    }
                    if svc.set_full_width_ctx(&ctx2, out.full_width, Some(out.config_gen)) {
                        svc.langbar_sync_pending.set(true);
                    }
                    if matches!(action, cand::CandAction::Page(_)) && !out.handled {
                        o2.set(Outcome {
                            ran: true,
                            keep_ui: true,
                            pending: out.pending,
                            pred_pending: out.pred_pending,
                            t_out,
                            ..Default::default()
                        });
                        return Ok(());
                    }
                    let mut kind = svc.last_char_kind.get();
                    match svc.apply_doc(ec, &ctx2, &sink, atoms, &out, spacing_on, &mut kind) {
                        Ok(hl_applied) => {
                            svc.last_char_kind.set(kind);
                            svc.record_last_preedit(&out, hl_applied);
                            let mut page_keys_open = keys::page_keys_open(&out);
                            let mut sel_open = out.candidate_selected >= 0;
                            let mut action = capture_action(ec, &ctx2, &svc.comp, &svc.last_anchor, &out, t_out, privacy.suppress_cand, !svc.keyboard_open() || svc.is_ascii_mode(&ctx2));
                            // SEC-SM-01 / §2.3: if S0 symbol menu capture was suppressed or returned None, release host immediately.
                            if svc.comp.borrow().is_none() && sel_open && !matches!(action, RowAction::Replace(Some(PopupShow::Cand(_)))) {
                                client::release(me);
                                sel_open = false;
                                page_keys_open = false;
                                action = RowAction::Hide;
                            }
                            o2.set(Outcome {
                                ran: true,
                                eaten: out.handled,
                                page_keys_open,
                                sel_open,
                                action,
                                pending: out.pending,
                                pred_pending: out.pred_pending,
                                keep_ui: false,
                                t_out,
                                ..Default::default()
                            });
                        }
                        Err(e) => {
                            timing::record(timing::EV_DOC_APPLY_FAILED, timing::doc_apply_site::CAND_ACTION, u64::from(e.hr));
                            svc.last_char_kind.set(LastCharKind::Unknown);
                            svc.clear_anchor_cache();
                            svc.clear_layout_retry();
                            let open = svc.comp.borrow_mut().take();
                            *svc.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                            if let Some(c) = open {
                                let _ = doc::end_composition(ec, &c);
                            }
                            client::release(me);
                        }
                    }
                    Ok(())
                });
                let o = outcome.take();
                if o.entered_pending {
                    if granted.is_ok() {
                        self.poller.borrow_mut().enter_pending_key(client::now_ms());
                        self.poll_sync();
                        self.sync_layout_sink_for_comp();
                        self.sync_langbar_if_simplified_mismatched();
                        return;
                    }
                    self.clear_pending_ctx();
                    self.clear_anchor_cache();
                    client::transfer_pending_to_late();
                    self.cand_closed();
                    self.poll_ended();
                    self.sync_layout_sink_for_comp();
                    self.sync_langbar_if_simplified_mismatched();
                    return;
                }
                if o.ran || o.eaten {
                    if granted.is_ok() {
                        if !o.keep_ui {
                            self.page_keys_open.set(o.page_keys_open);
                            self.set_sel_state(o.sel_open, Some(&ctx));
                            self.apply_row_action(o.action);
                        }
                    } else {
                        self.cand_closed();
                    }
                }
                if o.ran {
                    if granted.is_err() {
                        self.comp.borrow_mut().take();
                        *self.last_preedit.borrow_mut() = (Vec::new(), 0, None);
                        self.clear_anchor_cache();
                        self.clear_layout_retry();
                        self.last_char_kind.set(LastCharKind::Unknown);
                        client::release(me);
                    }
                    let comp_open = granted.is_ok() && self.comp.borrow().is_some();
                    self.poller.borrow_mut().key_answered(o.pending && comp_open, o.pred_pending && comp_open, client::now_ms(), o.t_out, timing::record);
                    self.poll_sync();
                    self.sync_layout_sink_for_comp();
                    if !comp_open {
                        self.sync_openclose_if_idle_ascii();
                    }
                } else if o.eaten {
                    self.poll_ended();
                    self.sync_layout_sink_for_comp();
                    self.sync_openclose_if_idle_ascii();
                } else {
                    self.sync_layout_sink_for_comp();
                }
                self.sync_langbar_if_simplified_mismatched();
            },
            || {
                self.clear_null_focus_defer();
                self.clear_pending_ctx();
                self.clear_typed_ahead();
                client::reset_after_panic();
                drop(self.comp.try_borrow_mut().map(|mut c| c.take()));
                let _ = self.last_preedit.try_borrow_mut().map(|mut p| *p = (Vec::new(), 0, None));
                self.clear_anchor_cache();
                self.clear_layout_retry();
                let _ = self.shift_tap.try_borrow_mut().map(|mut s| s.interrupt());
                let _ = self.idle_hint.try_borrow_mut().map(|mut h| h.on_focus_or_deactivate());
                self.last_char_kind.set(LastCharKind::Unknown);
                self.clear_cand_suspend();
                keypad::hide();
                self.cand_closed();
                modehint::hide();
                self.poll_ended();
                self.langbar_sync_pending.set(false);
                let _ = self.pending_fw_hint.try_borrow_mut().map(|mut s| s.take());
                self.idle_fw_claimed.set(None);
                if self.layout_source.try_borrow().ok().is_some_and(|s| s.is_some()) {
                    self.schedule_layout_unadvise();
                }
            },
        );
    }

    fn composition_terminated(&self, ecwrite: u32, pcomposition: Ref<'_, ITfComposition>) -> Result<()> {
        self.guarded(|| {
            self.shift_tap.borrow_mut().interrupt();
            self.idle_hint.borrow_mut().on_focus_or_deactivate();
            self.last_char_kind.set(LastCharKind::Unknown);
            // Only the composition this instance holds (the same interface pointer) is cleared; any other one is not ours to touch.
            let Ok(done) = pcomposition.ok() else { return Ok(()) };
            let open = {
                let mut slot = self.comp.borrow_mut();
                if slot.as_ref().is_some_and(|c| same_com_identity(&c.composition, done)) {
                    slot.take()
                } else {
                    None
                }
            };
            if let Some(c) = open {
                #[cfg(feature = "timing")]
                {
                    let t = timing::now_us();
                    // SAFETY: a live composition inside the write session `ecwrite`.
                    let empty = unsafe { done.GetRange().and_then(|r| r.IsEmpty(ecwrite)) }.is_ok_and(|b| b.as_bool());
                    doc::trace::emit(timing::EV_COMP_TERMINATED, t, timing::pack_comp_terminated(empty, self.null_focus_since_ms.get().is_some()));
                }
                self.clear_null_focus_defer();
                let (shown, cursor, _) = std::mem::take(&mut *self.last_preedit.borrow_mut());
                self.clear_anchor_cache();
                self.clear_layout_retry();
                self.clear_cand_suspend_in_session();
                // The window goes with the composition; this runs inside an edit session, so the window hides a moment later from its own timer (cand.rs).
                self.page_keys_open.set(false);
                self.set_sel_state(false, None);
                self.invalidate_presentation();
                self.kill_inertia_timer();
                if let Ok(mut pr) = self.presentation.try_borrow_mut() {
                    pr.clear_inertia();
                }
                cand::hide_later();
                self.poll_ended();
                self.schedule_layout_unadvise();
                // The app ended it; the text is already in the document as displayed. Only the underline and the host's state are left.
                // SAFETY: live interfaces; best effort.
                unsafe {
                    if let Ok(range) = done.GetRange() {
                        if let Ok(p) = c.ctx.GetProperty(&GUID_PROP_ATTRIBUTE) {
                            let _ = p.Clear(ecwrite, &range);
                        }
                        if !shown.is_empty() {
                            doc::caret_past_text(ecwrite, &c.ctx, &range, Some(cursor));
                        }
                    }
                }
                process_focus_transfer(&mut WinFocusPort(self), Some(ctx_id(&c.ctx)));
                self.sync_openclose_if_idle_ascii();
            }
            Ok(())
        })
    }
}

#[cfg(windows)]
impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32) -> Result<()> {
        self.activate(ptim, tid, 0)
    }
    fn Deactivate(&self) -> Result<()> {
        self.deactivate()
    }
}

#[cfg(windows)]
impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32, dwflags: u32) -> Result<()> {
        self.activate(ptim, tid, dwflags)
    }
}

#[cfg(windows)]
impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, _fforeground: BOOL) -> Result<()> {
        self.guarded(|| {
            // S5-SECURE F5: zero-TLS / zero-Win32 fast-exit when inactive.
            if !self.active.get() {
                return Ok(());
            }
            let _ = self.shift_tap.try_borrow_mut().map(|mut s| s.interrupt());
            let _ = self.idle_hint.try_borrow_mut().map(|mut h| h.on_focus_or_deactivate());
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            Ok(())
        })
    }
    fn OnTestKeyDown(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::TEST_KEY_DOWN);
        self.guarded_key(|| self.test_key_down(pic, wparam, lparam))
    }
    fn OnTestKeyUp(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::KEY_UP);
        self.guarded_key(|| self.test_key_up(pic, wparam, lparam))
    }
    fn OnKeyDown(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::KEY_DOWN);
        self.guarded_key(|| self.key_down(pic, wparam, lparam))
    }
    fn OnKeyUp(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::KEY_UP);
        self.guarded_key(|| self.key_up(pic, wparam, lparam))
    }
    fn OnPreservedKey(&self, pic: Ref<'_, ITfContext>, rguid: *const GUID) -> Result<BOOL> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::KEY_DOWN);
        self.guarded_key(|| self.preserved_key(pic, rguid))
    }
}

#[cfg(windows)]
impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(&self, ecwrite: u32, pcomposition: Ref<'_, ITfComposition>) -> Result<()> {
        self.composition_terminated(ecwrite, pcomposition)
    }
}

#[cfg(windows)]
impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }
    /// The document manager goes away: it leaves `seen_dims`, `ascii_dims`, and `last_focus_dim` (a new one may later get the same address).
    fn OnUninitDocumentMgr(&self, pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::FOCUS);
        self.guarded(|| {
            // S5-SECURE F5 / Seam fix (d): zero-TLS / zero-Win32 fast-exit when inactive.
            if !self.active.get() {
                return Ok(());
            }
            let mut removed_ascii = false;
            let mut removed_fw = false;
            let mut matches_layout_doc_mgr = false;
            let mut matches_last_focus = false;
            let mut matches_focused_dim = false;
            if let Ok(d) = pdim.ok() {
                #[cfg(feature = "timing")]
                {
                    let key = com_identity_key(d);
                    self.focus_docs.borrow_mut().retire(key);
                }
                matches_layout_doc_mgr = self.layout_doc_mgr_key.get() == Some(com_identity_key(d));
                matches_focused_dim = self.focused_dim().is_some_and(|cur| same_com_identity(&cur, d));
                self.seen_dims.borrow_mut().retain(|x| !same_com_identity(x, d));
                {
                    let mut dims = self.ascii_dims.borrow_mut();
                    let before = dims.len();
                    dims.retain(|x| !same_com_identity(x, d));
                    removed_ascii = dims.len() != before;
                }
                removed_fw = self.clear_full_width_for_doc(d);
                {
                    let mut last = self.last_focus_dim.borrow_mut();
                    if last.as_ref().is_some_and(|x| same_com_identity(x, d)) {
                        *last = None;
                        matches_last_focus = true;
                    }
                }
            }
            if matches_last_focus || matches_focused_dim || matches_layout_doc_mgr {
                self.close_keypad_and_maybe_resume_cand(false, None);
            }
            if matches_last_focus {
                self.clear_null_focus_defer();
                if self.comp.borrow().is_some()
                    || self.pending_ctx.borrow().is_some()
                    || self.sel_ctx.borrow().is_some()
                {
                    self.end_own_composition();
                }
            }
            if removed_ascii || removed_fw {
                self.sync_langbar_icon(false);
            }
            if matches_layout_doc_mgr {
                self.clear_anchor_cache();
                self.clear_layout_retry();
                let comp_matches_layout = self
                    .comp
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| self.layout_ctx_key.get() == Some(com_identity_key(&c.ctx)));
                if comp_matches_layout {
                    self.end_own_composition();
                } else {
                    self.unadvise_layout_sink();
                }
            }
            Ok(())
        })
    }
    /// A different document got the focus: the composition of the old one ends, its text stays.
    /// When Excel transitions Ready->Edit via `OnSetFocus(NULL) -> (~1 ms) -> OnSetFocus(same_dim)`,
    /// defers composition teardown behind `NULL_FOCUS_TIMER` (`NULL_FOCUS_GRACE_MS`) and preserves
    /// the live composition if focus returns to the exact same document and top context in time.
    fn OnSetFocus(&self, pdimfocus: Ref<'_, ITfDocumentMgr>, pdimprevfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::FOCUS);
        self.guarded(|| {
            // S5-SECURE F5: zero-TLS / zero-Win32 fast-exit when inactive.
            if !self.active.get() {
                return Ok(());
            }
            #[cfg(feature = "timing")]
            let (moved_at, moved) = self.see_focus_move(pdimfocus.as_ref(), pdimprevfocus.as_ref());
            self.shift_tap.borrow_mut().interrupt();
            self.idle_hint.borrow_mut().on_focus_or_deactivate();
            self.last_char_kind.set(LastCharKind::Unknown);
            self.last_field_sensitive.set(false);
            self.last_field_blocks_cand.set(false);
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            // Released where no document had the focus: its key-up did not come here.
            if self.eat_repeats_of.get().is_some_and(|vk| !key_still_down(vk)) {
                self.eat_repeats_of.set(None);
            }
            if let Ok(d) = pdimfocus.ok() {
                self.close_keypad_and_maybe_resume_cand(false, None);
                let _ = self.cancel_null_focus_timer();
                let since = self.null_focus_since_ms.take();
                let was_deferred = was_null_focus_deferred(since, client::now_ms());
                let prev_tracked = self.last_focus_dim.borrow().clone();
                let switched_doc = focus_doc_switched(
                    prev_tracked.as_ref().map(|prev| same_com_identity(prev, d)),
                    pdimprevfocus.ok().is_ok_and(|prev| !same_com_identity(prev, d)),
                );
                // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
                let same_top_ctx = unsafe { d.GetTop() }.ok().is_some_and(|top| self.active_comp_matches_ctx(&top));
                let preserve = decide_null_focus_return(was_deferred, switched_doc, same_top_ctx) == NullFocusReturnAction::PreserveComp;
                #[cfg(feature = "timing")]
                doc::trace::emit(timing::EV_FOCUS_MOVE, moved_at, timing::FocusMove { kept: preserve, ..moved }.pack());
                if !preserve {
                    modehint::hide();
                    self.end_own_composition();
                }
                let returning = self.thread_unfocused.replace(false);
                let restore_doc = should_restore_doc_openclose(switched_doc, returning, self.unattributed_close.get());
                if !restore_doc {
                    let _ = self.sync_observed_openclose();
                }
                *self.last_focus_dim.borrow_mut() = Some(d.clone());
                self.open_if_new(Some(d), restore_doc);
                if !restore_doc {
                    self.sync_openclose_if_idle_ascii();
                }
                if !preserve && self.active.get() && self.comp.borrow().is_none() && self.pending_ctx.borrow().is_none() {
                    process_focus_transfer(&mut WinFocusPort(self), None);
                    client::get_config();
                }
                self.sync_langbar_icon(true);
            } else {
                // WIN-PUNCT-KEYPAD-1 (§2.2, `[F7]`): OnSetFocus(NULL) closes keypad immediately without waiting
                // for NULL_FOCUS_TIMER (and tears down any Suspended Flypy/Pinyin comp so PreserveComp cannot leak it).
                self.close_keypad_and_maybe_resume_cand(false, None);
                let has_comp = self.comp.borrow().is_some();
                let has_pending_ctx = self.pending_ctx.borrow().is_some();
                if should_defer_null_focus(has_comp, has_pending_ctx) && self.arm_null_focus_timer(NULL_FOCUS_GRACE_MS) {
                    self.null_focus_since_ms.set(Some(client::now_ms()));
                    #[cfg(feature = "timing")]
                    doc::trace::emit(timing::EV_FOCUS_MOVE, moved_at, timing::FocusMove { kept: true, ..moved }.pack());
                    return Ok(());
                }
                #[cfg(feature = "timing")]
                doc::trace::emit(timing::EV_FOCUS_MOVE, moved_at, moved.pack());
                self.clear_null_focus_defer();
                modehint::hide();
                self.end_own_composition();
                let _ = self.sync_observed_openclose();
                self.sync_openclose_if_idle_ascii();
                if self.active.get() && self.comp.borrow().is_none() && self.pending_ctx.borrow().is_none() {
                    process_focus_transfer(&mut WinFocusPort(self), None);
                    client::get_config();
                }
                self.sync_langbar_icon(false);
            }
            Ok(())
        })
    }
    fn OnPushContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
        Ok(())
    }
    fn OnPopContext(&self, pic: Ref<'_, ITfContext>) -> Result<()> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::FOCUS);
        self.guarded(|| {
            // S5-SECURE F5 / Seam fix (d): zero-TLS / zero-Win32 fast-exit when inactive.
            if !self.active.get() {
                return Ok(());
            }
            let Ok(ctx) = pic.ok() else {
                return Ok(());
            };
            if self.clear_full_width_for_ctx(ctx) {
                self.sync_langbar_icon(false);
            }
            let popped_key = com_identity_key(ctx);
            let matches_layout = self.layout_ctx_key.get() == Some(popped_key);
            let matches_comp = self
                .comp
                .borrow()
                .as_ref()
                .is_some_and(|c| com_identity_key(&c.ctx) == popped_key);
            let matches_pending = self
                .pending_ctx
                .borrow()
                .as_ref()
                .is_some_and(|c| com_identity_key(c) == popped_key);
            let matches_sel = self
                .sel_ctx
                .borrow()
                .as_ref()
                .is_some_and(|c| com_identity_key(c) == popped_key);
            let matches_focused_top = self
                .focused_dim()
                // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrow held.
                .and_then(|d| unsafe { d.GetTop() }.ok())
                .is_some_and(|top| com_identity_key(&top) == popped_key);
            if matches_layout || matches_comp || matches_pending || matches_sel || matches_focused_top {
                self.close_keypad_and_maybe_resume_cand(false, None);
            }
            if matches_layout || matches_comp || matches_pending || matches_sel {
                self.clear_anchor_cache();
                self.clear_layout_retry();
                if matches_comp || matches_pending || matches_sel {
                    self.clear_null_focus_defer();
                    self.end_own_composition();
                } else {
                    self.unadvise_layout_sink();
                }
            }
            Ok(())
        })
    }
}

#[cfg(windows)]
impl ITfTextLayoutSink_Impl for TextService_Impl {
    fn OnLayoutChange(&self, pic: Ref<'_, ITfContext>, lcode: TfLayoutCode, pview: Ref<'_, ITfContextView>) -> Result<()> {
        self.guarded(|| self.on_layout_change(pic, lcode, pview))
    }
}

#[cfg(windows)]
impl ITfThreadFocusSink_Impl for TextService_Impl {
    fn OnSetThreadFocus(&self) -> Result<()> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::FOCUS);
        self.guarded(|| {
            // S5-SECURE F5: zero-TLS / zero-Win32 fast-exit when inactive.
            if !self.active.get() {
                return Ok(());
            }
            self.shift_tap.borrow_mut().interrupt();
            self.idle_hint.borrow_mut().on_focus_or_deactivate();
            self.last_char_kind.set(LastCharKind::Unknown);
            self.last_field_sensitive.set(false);
            self.last_field_blocks_cand.set(false);
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            self.eat_repeats_of.set(None);
            let cur_dim = self
                .thread_mgr
                .borrow()
                .clone()
                // SAFETY: live interface; `thread_mgr` borrow dropped before COM call.
                .and_then(|m| unsafe { m.GetFocus() }.ok());
            if let Some(d) = cur_dim.as_ref() {
                self.thread_unfocused.set(false);
                *self.last_focus_dim.borrow_mut() = Some(d.clone());
            }
            // Regaining focus from another thread always restores this document's saved mode into OPENCLOSE;
            // never call `sync_observed_openclose()` here so another window's OPENCLOSE=0 cannot poison `ascii_dims`.
            self.open_if_new(cur_dim.as_ref(), true);
            if self.active.get() && self.comp.borrow().is_none() && self.pending_ctx.borrow().is_none() {
                process_focus_transfer(&mut WinFocusPort(self), None);
                client::get_config();
            }
            self.sync_langbar_icon(true);
            Ok(())
        })
    }
    /// The focus went to another thread (another window of the same process included).
    fn OnKillThreadFocus(&self) -> Result<()> {
        #[cfg(feature = "timing")]
        let _from = doc::trace::from(timing::session_origin::FOCUS);
        self.guarded(|| {
            // S5-SECURE F5 / Seam fix (d): zero-TLS / zero-Win32 fast-exit when inactive.
            if !self.active.get() {
                return Ok(());
            }
            self.thread_unfocused.set(true);
            self.clear_null_focus_defer();
            self.shift_tap.borrow_mut().interrupt();
            self.idle_hint.borrow_mut().on_focus_or_deactivate();
            self.last_char_kind.set(LastCharKind::Unknown);
            self.last_field_sensitive.set(false);
            self.last_field_blocks_cand.set(false);
            self.simplified_hotkey_held.set(None);
            self.keypad_hotkey_held.set(None);
            self.keypad_eat_close_vk.set(None);
            self.eat_repeats_of.set(None);
            self.close_keypad_and_maybe_resume_cand(false, None);
            modehint::hide();
            self.end_own_composition();
            self.sync_openclose_if_idle_ascii();
            #[cfg(feature = "timing")]
            doc::trace::flush_tally();
            Ok(())
        })
    }
}

#[cfg(windows)]
impl ITfCompartmentEventSink_Impl for TextService_Impl {
    fn OnChange(&self, rguid: *const GUID) -> Result<()> {
        self.guarded(|| {
            if rguid.is_null() {
                return Ok(());
            }
            // SAFETY: checked non-null; TSF passes a valid GUID pointer.
            let guid = unsafe { *rguid };
            if guid != GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
                return Ok(());
            }
            if !self.active.get() || self.reconciling_openclose.get() {
                return Ok(());
            }
            struct InChange<'a>(&'a Cell<bool>);
            impl Drop for InChange<'_> {
                fn drop(&mut self) {
                    self.0.set(false);
                }
            }
            self.in_openclose_change.set(true);
            let _in_change = InChange(&self.in_openclose_change);
            let open = self.openclose_reads_open();
            let before = self.before_openclose_change(self.last_openclose.replace(open) == open);
            if !before.same {
                self.reopen_due.set(false);
            }
            // WIN-PUNCT-KEYPAD-1 (§2.2): close keypad unconditionally on OPENCLOSE=0 BEFORE checking `composing`
            // so a Suspended Flypy/Pinyin composition tears down cleanly instead of going on in English.
            if !open {
                self.close_keypad_and_maybe_resume_cand(false, None);
            }
            if open {
                self.unattributed_close.set(false);
            }
            let composing = self.comp.borrow().is_some();
            let has_pending_key = client::has_pending_key();
            // SEC-SM-03(1): close any open S0 symbol menu with zero SYNC_WRITE whenever OPENCLOSE flips to 0
            // without an active composition or pending key (covers both SyncEnglishIdle and SyncIconOnly).
            if !open && !composing && !has_pending_key {
                self.release_s0_sel_if_open(None);
            }
            // `OnKillThreadFocus` is about 100 ms late: the foreground queue says where the keyboard is right now.
            let thread_unfocused = self.thread_unfocused.get() || keyboard_elsewhere_now();
            match decide_openclose_change(open, composing, has_pending_key, thread_unfocused, before) {
                OpenCloseAction::SwitchComposing { ascii } => self.switch_composing_doc(open, ascii),
                OpenCloseAction::SyncChineseIdle => {
                    if let Some(d) = self.focused_dim() {
                        let _ = self.remove_ascii_dim(&d);
                        // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrows held.
                        if let Ok(ctx) = unsafe { d.GetTop() } {
                            if context_usable(&ctx) {
                                self.show_idle_mode_hint(&ctx, false);
                            }
                        }
                    }
                    self.idle_hint.borrow_mut().on_toggle_shown(client::now_ms());
                    self.sync_langbar_icon(false);
                }
                OpenCloseAction::SyncEnglishIdle => {
                    if let Some(d) = self.take_external_close(thread_unfocused) {
                        // SAFETY: live `ITfDocumentMgr`; zero `RefCell` borrows held.
                        if let Ok(ctx) = unsafe { d.GetTop() } {
                            if context_usable(&ctx) {
                                self.show_idle_mode_hint(&ctx, true);
                            }
                        }
                        self.idle_hint.borrow_mut().on_toggle_shown(client::now_ms());
                    }
                    self.sync_langbar_icon(false);
                }
                OpenCloseAction::SyncIconOnly => {
                    // A close that lands while the keyboard is on another thread is nobody's choice either.
                    if !open && thread_unfocused {
                        self.unattributed_close.set(true);
                    }
                    self.sync_langbar_icon(false);
                }
            }
            Ok(())
        })
    }
}

#[cfg(windows)]
impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        self.guarded_light(|| Ok(DisplayEnum::new().into()))
    }
    fn GetDisplayAttributeInfo(&self, guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
        self.guarded_light(|| {
            if guid.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            // SAFETY: checked non-null; TSF passes a valid GUID pointer.
            let g = unsafe { *guid };
            if g == DISPLAY_ATTR_COMPOSING {
                Ok(DisplayInfo::composing().into())
            } else if g == DISPLAY_ATTR_ACTIVE {
                Ok(DisplayInfo::active().into())
            } else {
                Err(Error::from_hresult(E_INVALIDARG))
            }
        })
    }
}

#[cfg(windows)]
fn configure_display_name() -> &'static str {
    if cfg!(feature = "release-ids") {
        "善解輸入法設定"
    } else {
        "善解輸入法（開發版）設定"
    }
}

/// W1-01 / W8-01 caller token allowlist for launching `shanjie-settings.exe`:
/// rejects service accounts, session 0, elevated, non-Medium integrity, AppContainer, and restricted tokens.
/// Packaged Medium callers (e.g. Windows Settings, packaged Notepad) are allowed and broken out via `DESKTOP_APP_POLICY`.
#[cfg(windows)]
pub(crate) fn token_allows_settings(f: &token::Facts) -> bool {
    !token::is_service_account(&f.user)
        && f.session != 0
        && !f.elevated
        && f.integrity == token::MEDIUM_RID
        && f.app_container.is_none()
        && !f.restricted
}

/// Cached per-process token check used to hide/disable the candidate window settings gear button (W8-01).
/// `launch_settings()` still re-enforces `token_allows_settings()` unconditionally on every call.
#[cfg(windows)]
pub(crate) fn can_launch_settings() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| token::process_facts().is_some_and(|f| token_allows_settings(&f)))
}

/// 2-second rate limiter shared by `ITfFnConfigure::Show` and the candidate window gear button (W8-01).
#[cfg(windows)]
fn rate_limit_allow(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|t| now.saturating_duration_since(t) < SHOW_RATE_LIMIT) {
        return false;
    }
    *last = Some(now);
    true
}

/// Launches sibling `shanjie-settings.exe` safely (WIN-W1 §1.5, W1-01, WIN-W8 §1.2, W8-01).
/// Shared single entry point for BOTH `ITfFnConfigure::Show` AND the candidate window settings gear button.
#[cfg(windows)]
pub(crate) fn launch_settings() -> Result<()> {
    // 1. Strict caller token gate (unconditionally enforced even on spoofed clicks).
    let Some(f) = token::process_facts() else {
        return Err(Error::from_hresult(E_ACCESSDENIED));
    };
    if !token_allows_settings(&f) {
        return Err(Error::from_hresult(E_ACCESSDENIED));
    }

    // 1b. S5-SECURE F2 desktop backstop: reject Secure Desktop (`Winlogon`) or unreadable thread desktop
    // (all callers passing `token_allows_settings` above are non-AppContainer Medium-IL).
    let desktop = current_thread_desktop_name();
    if !desktop_allows_settings(desktop.as_deref()) {
        return Err(Error::from_hresult(E_ACCESSDENIED));
    }

    // 2. 2-second rate limit so repeated clicks/calls cannot spawn a storm of settings processes.
    {
        let mut last = LAST_SHOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !rate_limit_allow(&mut last, Instant::now()) {
            return Ok(());
        }
    }

    // 3. Strictly resolve `<dll_dir>\shanjie-settings.exe` from this DLL's own path.
    let dir = crate::dll::module_path().and_then(|p| p.parent().map(|d| d.to_path_buf())).ok_or_else(guard::fail)?;
    let exe = dir.join("shanjie-settings.exe");
    let app_w: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let dir_w: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();

    // 4. Build a clean user environment block (no host app env vars inherited).
    let mut htok = HANDLE::default();
    // SAFETY: pseudo handle of current process; closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut htok) }.map_err(|_| guard::fail())?;
    let mut env_block: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `htok` has TOKEN_QUERY | TOKEN_DUPLICATE; `bInherit = false`; freed with `DestroyEnvironmentBlock`.
    let env_ok = unsafe { CreateEnvironmentBlock(&mut env_block, Some(htok), false) };
    // SAFETY: token opened above.
    unsafe {
        let _ = CloseHandle(htok);
    }
    if env_ok.is_err() || env_block.is_null() {
        return Err(guard::fail());
    }

    let packaged = token::has_package();
    let mut pi = PROCESS_INFORMATION::default();
    let primary_flags = PROCESS_CREATION_FLAGS(settings_launch_flags(packaged));

    // SAFETY: NUL-terminated paths, live environment block (freed below), bInheritHandles = FALSE, no untrusted arguments.
    // Caller guarantees `startup_info` (and any referenced attribute list when `packaged`) stays valid across both attempts.
    let spawn = |startup_info: &STARTUPINFOW, pi: &mut PROCESS_INFORMATION| -> bool {
        unsafe {
            if CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                None,
                None,
                None,
                false,
                primary_flags,
                Some(env_block),
                PCWSTR(dir_w.as_ptr()),
                startup_info,
                pi,
            )
            .is_ok()
            {
                return true;
            }
            // Capture last-error immediately before `DeleteProcThreadAttributeList` or `DestroyEnvironmentBlock` can clobber it.
            let last_err = GetLastError().0;
            let Some(fallback_flags) = settings_launch_fallback_flags(packaged, last_err) else {
                return false;
            };
            *pi = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                None,
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(fallback_flags),
                Some(env_block),
                PCWSTR(dir_w.as_ptr()),
                startup_info,
                pi,
            )
            .is_ok()
        }
    };

    let started = if packaged {
        // SAFETY: attribute list is initialized, updated with live `policy`, used while live, and always deleted before returning.
        unsafe {
            let mut size = 0usize;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            let mut list_buf = vec![0usize; size.div_ceil(std::mem::size_of::<usize>()).max(1)];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(list_buf.as_mut_ptr().cast());
            let mut policy = PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_OVERRIDE;
            if InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).is_ok() {
                let ok = UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY as usize,
                    Some((&mut policy as *mut u32).cast()),
                    std::mem::size_of::<u32>(),
                    None,
                    None,
                )
                .is_ok()
                    && {
                        let si = STARTUPINFOEXW {
                            StartupInfo: STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOEXW>() as u32, ..Default::default() },
                            lpAttributeList: list,
                        };
                        spawn(&si.StartupInfo, &mut pi)
                    };
                DeleteProcThreadAttributeList(list);
                ok
            } else {
                false
            }
        }
    } else {
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        spawn(&si, &mut pi)
    };

    // SAFETY: allocated by `CreateEnvironmentBlock` above.
    unsafe {
        let _ = DestroyEnvironmentBlock(env_block);
    }

    if !started {
        return Err(guard::fail());
    }
    // SAFETY: process/thread handles returned by `CreateProcessW`.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(windows)]
impl ITfFunctionProvider_Impl for TextService_Impl {
    fn GetType(&self) -> Result<GUID> {
        self.guarded_light(|| Ok(CLSID_SHANJIE))
    }

    fn GetDescription(&self) -> Result<BSTR> {
        self.guarded_light(|| Ok(BSTR::from(configure_display_name())))
    }

    fn GetFunction(&self, rguid: *const GUID, riid: *const GUID) -> Result<IUnknown> {
        self.guarded_light(|| {
            if rguid.is_null() || riid.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            // SAFETY: checked non-null; TSF passes valid GUID pointers.
            let (g, iid) = unsafe { (*rguid, *riid) };
            if g != GUID::zeroed() && g != CLSID_SHANJIE {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            if iid != ITfFnConfigure::IID && iid != ITfFunction::IID && iid != IUnknown::IID {
                return Err(Error::from_hresult(E_NOINTERFACE));
            }
            let cfg: ITfFnConfigure = self.to_interface();
            Ok(cfg.into())
        })
    }
}

#[cfg(windows)]
impl ITfFunction_Impl for TextService_Impl {
    fn GetDisplayName(&self) -> Result<BSTR> {
        self.guarded_light(|| Ok(BSTR::from(configure_display_name())))
    }
}

#[cfg(windows)]
impl ITfFnConfigure_Impl for TextService_Impl {
    fn Show(&self, _hwndparent: HWND, langid: u16, rguidprofile: *const GUID) -> Result<()> {
        self.guarded_light(|| {
            // S5-SECURE F2: unconditionally deny settings launch on secure-mode instances.
            if self.secure_mode.get() {
                return Err(Error::from_hresult(E_ACCESSDENIED));
            }
            if langid != LANGID_ZH_TW || rguidprofile.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            // SAFETY: checked non-null; TSF passes a valid GUID pointer.
            let profile = unsafe { *rguidprofile };
            if profile != PROFILE_SHANJIE && profile != GUID::zeroed() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            launch_settings()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    #[test]
    fn activate_blocked_for_context_matrix() {
        let normal_medium = ActivateTokenFacts { is_service_account: false, integrity: 0x2000, session: 1 };
        let elevated_high = ActivateTokenFacts { is_service_account: false, integrity: 0x3000, session: 1 };
        let app_container_low = ActivateTokenFacts { is_service_account: false, integrity: 0x1000, session: 1 };
        let system_il = ActivateTokenFacts { is_service_account: false, integrity: PORTABLE_SYSTEM_RID, session: 1 };
        let protected_il = ActivateTokenFacts { is_service_account: false, integrity: 0x5000, session: 1 };
        let service_acct = ActivateTokenFacts { is_service_account: true, integrity: 0x2000, session: 1 };
        let session_zero = ActivateTokenFacts { is_service_account: false, integrity: 0x2000, session: 0 };

        // Blocked cases (fail-closed defense-in-depth).
        assert!(activate_blocked_for_context(FLAG_TF_TMAE_SECUREMODE, Some(normal_medium), Some("Default")));
        assert!(activate_blocked_for_context(FLAG_TF_TMAE_SECUREMODE, None, None));
        assert!(activate_blocked_for_context(0, None, Some("Default")), "unreadable token facts must fail closed");
        assert!(activate_blocked_for_context(0, Some(service_acct), Some("Default")), "service accounts must be blocked");
        assert!(activate_blocked_for_context(0, Some(system_il), Some("Default")), "SYSTEM integrity must be blocked");
        assert!(activate_blocked_for_context(0, Some(protected_il), Some("Default")), "above-SYSTEM integrity must be blocked");
        assert!(activate_blocked_for_context(0, Some(session_zero), Some("Default")), "session 0 must be blocked");
        assert!(activate_blocked_for_context(0, Some(normal_medium), Some("Winlogon")), "Winlogon desktop must be blocked");
        assert!(activate_blocked_for_context(0, Some(normal_medium), Some("winlogon")), "case-insensitive Winlogon must be blocked");
        assert!(activate_blocked_for_context(0, Some(elevated_high), Some("WINLOGON")), "elevated on Winlogon must be blocked");

        // Allowed cases (standard desktop, elevated admin on Default, AppContainer with unreadable desktop on Default).
        assert!(!activate_blocked_for_context(0, Some(normal_medium), Some("Default")), "Medium-IL on Default allowed");
        assert!(!activate_blocked_for_context(0, Some(elevated_high), Some("Default")), "HIGH_RID elevated admin on Default allowed");
        assert!(!activate_blocked_for_context(0, Some(app_container_low), None), "AppContainer with desktop=None allowed");
        assert!(!activate_blocked_for_context(0, Some(normal_medium), None), "unreadable desktop on activate() does not break AppContainer");
        assert!(!activate_blocked_for_context(0x0000_0004 /* TF_TMAE_UIELEMENTENABLEDONLY */, Some(normal_medium), Some("Default")));
    }

    #[test]
    fn desktop_allows_settings_matrix() {
        assert!(desktop_allows_settings(Some("Default")));
        assert!(desktop_allows_settings(Some("CustomDesktop")));
        assert!(!desktop_allows_settings(Some("Winlogon")));
        assert!(!desktop_allows_settings(Some("winlogon")));
        assert!(!desktop_allows_settings(Some("WINLOGON")));
        assert!(!desktop_allows_settings(Some("")));
        assert!(!desktop_allows_settings(None), "unreadable desktop must fail closed for launch_settings");
    }

    #[test]
    fn primary_flags_include_breakaway_and_unicode_env() {
        let unpackaged = settings_launch_flags(false);
        assert_eq!(unpackaged, FLAG_CREATE_UNICODE_ENVIRONMENT | FLAG_CREATE_BREAKAWAY_FROM_JOB);
        assert_eq!(unpackaged & FLAG_EXTENDED_STARTUPINFO_PRESENT, 0);

        let packaged = settings_launch_flags(true);
        assert_eq!(packaged, FLAG_CREATE_UNICODE_ENVIRONMENT | FLAG_CREATE_BREAKAWAY_FROM_JOB | FLAG_EXTENDED_STARTUPINFO_PRESENT);
    }

    #[test]
    fn error_access_denied_retries_without_job_breakaway_and_preserves_other_flags() {
        // Non-packaged caller in a non-breakaway Job Object: strips CREATE_BREAKAWAY_FROM_JOB, keeps CREATE_UNICODE_ENVIRONMENT.
        let fallback_unpackaged = settings_launch_fallback_flags(false, WIN32_ERROR_ACCESS_DENIED);
        assert_eq!(fallback_unpackaged, Some(FLAG_CREATE_UNICODE_ENVIRONMENT));
        assert_eq!(fallback_unpackaged.unwrap() & FLAG_CREATE_BREAKAWAY_FROM_JOB, 0);
        assert_eq!(fallback_unpackaged.unwrap() & FLAG_EXTENDED_STARTUPINFO_PRESENT, 0);

        // Packaged caller in a non-breakaway Job Object: strips CREATE_BREAKAWAY_FROM_JOB,
        // keeps BOTH CREATE_UNICODE_ENVIRONMENT and EXTENDED_STARTUPINFO_PRESENT (DESKTOP_APP_POLICY override).
        let fallback_packaged = settings_launch_fallback_flags(true, WIN32_ERROR_ACCESS_DENIED);
        assert_eq!(fallback_packaged, Some(FLAG_CREATE_UNICODE_ENVIRONMENT | FLAG_EXTENDED_STARTUPINFO_PRESENT));
        assert_eq!(fallback_packaged.unwrap() & FLAG_CREATE_BREAKAWAY_FROM_JOB, 0);
    }

    #[test]
    fn non_access_denied_errors_never_retry() {
        for &err in &[0u32, 1, 2, 3, 4, 6, 87, 193, 740, u32::MAX] {
            assert_eq!(settings_launch_fallback_flags(false, err), None, "unpackaged must not retry on error {err}");
            assert_eq!(settings_launch_fallback_flags(true, err), None, "packaged must not retry on error {err}");
        }
    }

    #[test]
    fn d2d_popup_suppression_policy_matches_uiless_and_fullscreen_matrix() {
        for uiless_thread in [false, true] {
            for host_draws_ui in [false, true] {
                for d3d_fullscreen in [false, true] {
                    assert_eq!(
                        should_suppress_d2d_popups(uiless_thread, host_draws_ui, d3d_fullscreen),
                        uiless_thread || host_draws_ui || d3d_fullscreen
                    );
                }
            }
            for d3d_fullscreen in [false, true] {
                assert_eq!(
                    should_suppress_d2d_cand_fallback(uiless_thread, d3d_fullscreen),
                    uiless_thread || d3d_fullscreen
                );
            }
        }
        assert!(!should_suppress_d2d_popups(false, false, false));
        assert!(!should_suppress_d2d_cand_fallback(false, false));
    }

    fn rule21_out() -> Out {
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: false,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: vec![0x300C],
            preedit: Vec::new(),
            cursor_utf16: 0,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: Vec::new(),
        }
    }

    #[test]
    fn passthrough_commit_char_inserts_only_on_composing_rule21_printable_ascii() {
        let out = rule21_out();
        let plain = Mods::default();
        let shift = Mods { shift: true, ..plain };
        let caps = Mods { caps: true, ..plain };
        let caps_shift = Mods { caps: true, shift: true, ..plain };

        // Positive Rule 21 cases: composing_before = true + !handled + empty preedit + candidate_selected == -1.
        assert_eq!(passthrough_commit_char(true, &out, 0x32, shift), Some('@'));
        assert_eq!(passthrough_commit_char(true, &out, 0x33, shift), Some('#'));
        assert_eq!(passthrough_commit_char(true, &out, 0xBD, shift), Some('_'));
        assert_eq!(passthrough_commit_char(true, &out, 0x41, shift), Some('A'));
        assert_eq!(passthrough_commit_char(true, &out, 0x35, plain), Some('5'));
        assert_eq!(passthrough_commit_char(true, &out, 0x36, plain), Some('6'));

        // Rule 1 (CapsLock): core leaves preedit non-empty (never hits Rule 21), and `may_eat` refuses
        // `MOD_CAPS` in `OnTestKeyDown` so CapsLock keys pass straight to the app; if a non-empty preedit
        // ever reaches `passthrough_commit_char`, it must return None. On stale-composition `took_over`
        // (empty preedit + !handled), `passthrough_ascii` still maps US CapsLock/Space accurately.
        let rule1_non_empty = Out { commit: Vec::new(), preedit: vec![0x4F60], ..out.clone() };
        assert_eq!(passthrough_commit_char(true, &rule1_non_empty, 0x41, caps), None);
        assert_eq!(passthrough_commit_char(true, &rule1_non_empty, 0x20, caps), None);
        let took_over_empty = Out { took_over: true, commit: Vec::new(), ..out.clone() };
        assert_eq!(passthrough_commit_char(true, &took_over_empty, 0x41, caps), Some('A'));
        assert_eq!(passthrough_commit_char(true, &took_over_empty, 0x41, caps_shift), Some('a'));
        assert_eq!(passthrough_commit_char(true, &took_over_empty, 0x20, caps), Some(' '));

        // composing_before = false -> None.
        assert_eq!(passthrough_commit_char(false, &out, 0x32, shift), None);
        assert_eq!(passthrough_commit_char(false, &out, 0x41, shift), None);

        // out.handled = true -> None.
        let handled = Out { handled: true, ..out.clone() };
        assert_eq!(passthrough_commit_char(true, &handled, 0x32, shift), None);

        // out.core_error = true -> None.
        let err = Out { core_error: true, ..out.clone() };
        assert_eq!(passthrough_commit_char(true, &err, 0x32, shift), None);

        // !out.preedit.is_empty() -> None.
        let with_preedit = Out { preedit: vec![0x4F60], ..out.clone() };
        assert_eq!(passthrough_commit_char(true, &with_preedit, 0x32, shift), None);

        // out.candidate_selected >= 0 -> None.
        let with_cand = Out { candidate_selected: 0, ..out.clone() };
        assert_eq!(passthrough_commit_char(true, &with_cand, 0x32, shift), None);

        // System modifiers -> None.
        assert_eq!(passthrough_commit_char(true, &out, 0x41, Mods { ctrl: true, ..plain }), None);
        assert_eq!(passthrough_commit_char(true, &out, 0x41, Mods { alt: true, ..plain }), None);
        assert_eq!(passthrough_commit_char(true, &out, 0x41, Mods { win: true, ..plain }), None);

        // Non-printable special / navigation keys -> None.
        for vk in [0x0D, 0x1B, 0x25, 0x09, 0x08, 0x2E, 0x21, 0x70] {
            assert_eq!(passthrough_commit_char(true, &out, vk, plain), None, "vk {vk:#x}");
        }
    }

    #[test]
    fn pending_key_meta_drop_zeroes_all_fields() {
        let mut slot = std::mem::MaybeUninit::<PendingKeyMeta>::new(PendingKeyMeta {
            vk: 0x41,
            mods: 0b1011,
            composing_before: true,
            is_shift_space: true,
            t_start_us: 0xDEAD_BEEF_CAFE_1234,
        });
        let p = slot.as_mut_ptr();
        // SAFETY: `p` points to initialized `PendingKeyMeta` inside `slot`, whose stack allocation stays live across read_volatile.
        unsafe {
            std::ptr::drop_in_place(p);
            assert_eq!(std::ptr::read_volatile(std::ptr::addr_of!((*p).vk)), 0);
            assert_eq!(std::ptr::read_volatile(std::ptr::addr_of!((*p).mods)), 0);
            assert!(!std::ptr::read_volatile(std::ptr::addr_of!((*p).composing_before)));
            assert!(!std::ptr::read_volatile(std::ptr::addr_of!((*p).is_shift_space)));
            assert_eq!(std::ptr::read_volatile(std::ptr::addr_of!((*p).t_start_us)), 0);
        }
    }

    #[derive(Clone, PartialEq, Eq)]
    struct TestShow {
        candidates: Vec<Vec<u16>>,
    }

    struct MockTipPort {
        /// The keys in flight and, in the same order, their answers and when they arrive (ms).
        in_flight: VecDeque<PendingKeyMeta>,
        answers: VecDeque<(u64, Out)>,
        connection_fails: bool,
        /// The connection fails once this many answers were applied.
        fails_after: Option<usize>,
        full_width: bool,
        /// The field gets no full-width text (`insert_idle_full_width`).
        half_only: bool,
        has_pending_ctx: bool,
        refuses_text: bool,
        /// The field stops taking text once this many answers were applied.
        refuses_after: Option<usize>,
        private: bool,
        learns: bool,
        /// How many answers had been applied each time the field was sampled for a key to go behind.
        sampled_after: Vec<usize>,
        /// What `pipeline_key` was given: the key and whether it may be learned from.
        pipelined: Vec<(Key, bool)>,
        pipeline_fails: bool,
        /// The app takes the focus away while the first answer is written.
        focus_leaves: bool,
        /// The timer takes one more answer while the first is written.
        timer_meanwhile: bool,
        now_ms: u64,
        applied: Vec<Vec<u16>>,
        has_comp: bool,
        live_page_keys_open: bool,
        live_sel_open: bool,
        live_letters_pick: bool,
        live_marked: bool,
        /// The key held down whose repeats are eaten, and whether the key at hand repeats.
        eat_repeats_of: Option<u32>,
        is_repeat: bool,
        preedit: Vec<u16>,
        inserted_ascii: Vec<char>,
        end_stale_calls: u32,
        end_apply_err_calls: u32,
        release_calls: u32,
        released_ctxs: Vec<u64>,
        escape_calls: u32,
        transfer_late_calls: u32,
        doc_apply_err: Option<ApplyError>,
        send_reply: Reply,
        sent_keys: Vec<(Key, bool, bool, Vec<u16>)>,
        read_left_calls: u32,
        left_context_value: Vec<u16>,
        ascii_on_cfg: bool,
        pinyin: bool,
        key_scheme: Option<u8>,
        key_scheme_after_reap: Option<Option<u8>>,
        now_us: u64,
        timings: Vec<(u32, u64, u64)>,
        kind_reset_calls: u32,
        unhandled_passthroughs: Vec<u32>,
        empty_escape_applied: bool,
        suppress_capture: bool,
        comp_ascii: bool,
        ascii_wanted: bool,
        set_ascii_calls: Vec<bool>,
        set_ascii_reply: Reply,
        /// The unfinished syllable is the last so many units of `preedit`.
        unfinished: u32,
        /// What the document kept of a composition that `end_comp_without_unfinished` ended.
        left_text: Vec<Vec<u16>>,
        ahead: TypedAhead,
        /// Answers to `send_key`, before `send_reply`.
        key_replies: VecDeque<Reply>,
    }

    impl MockTipPort {
        fn new(meta: PendingKeyMeta) -> Self {
            Self {
                in_flight: VecDeque::from([meta]),
                answers: VecDeque::new(),
                connection_fails: false,
                fails_after: None,
                full_width: false,
                half_only: false,
                has_pending_ctx: true,
                refuses_text: false,
                refuses_after: None,
                private: false,
                learns: true,
                sampled_after: Vec::new(),
                pipelined: Vec::new(),
                pipeline_fails: false,
                focus_leaves: false,
                timer_meanwhile: false,
                now_ms: 1_800,
                applied: Vec::new(),
                has_comp: true,
                live_page_keys_open: false,
                live_sel_open: false,
                live_letters_pick: false,
                live_marked: false,
                eat_repeats_of: None,
                is_repeat: false,
                preedit: "他".encode_utf16().collect(),
                inserted_ascii: Vec::new(),
                end_stale_calls: 0,
                end_apply_err_calls: 0,
                release_calls: 0,
                released_ctxs: Vec::new(),
                escape_calls: 0,
                transfer_late_calls: 0,
                doc_apply_err: None,
                send_reply: Reply::Pass,
                sent_keys: Vec::new(),
                read_left_calls: 0,
                left_context_value: "前文".encode_utf16().collect(),
                ascii_on_cfg: true,
                pinyin: false,
                key_scheme: None,
                key_scheme_after_reap: None,
                now_us: 1_800_000,
                timings: Vec::new(),
                kind_reset_calls: 0,
                unhandled_passthroughs: Vec::new(),
                empty_escape_applied: false,
                suppress_capture: false,
                comp_ascii: false,
                ascii_wanted: false,
                set_ascii_calls: Vec::new(),
                set_ascii_reply: Reply::Pass,
                unfinished: 0,
                left_text: Vec::new(),
                ahead: TypedAhead::new(),
                key_replies: VecDeque::new(),
            }
        }

        /// The next key in flight that has no answer yet is answered with `out`, at once.
        fn answer(&mut self, out: Out) {
            self.answers.push_back((0, out));
        }

        fn idle(meta: PendingKeyMeta) -> Self {
            Self {
                has_comp: false,
                preedit: Vec::new(),
                ..Self::new(meta)
            }
        }
    }

    impl PendingKeySessionPort<TestShow> for MockTipPort {
        fn comp_ascii(&self) -> bool {
            self.has_comp && self.comp_ascii
        }
        fn set_comp_ascii(&mut self, ascii: bool) {
            self.comp_ascii = ascii && self.has_comp;
        }
        fn ascii_wanted(&self) -> bool {
            self.ascii_wanted
        }
        fn send_set_ascii(&mut self, ascii: bool) -> Reply {
            assert!(self.in_flight.is_empty() && self.has_comp, "only for a composition, with nothing in flight");
            self.set_ascii_calls.push(ascii);
            self.set_ascii_reply.clone()
        }
        fn unfinished_len(&self) -> u32 {
            self.unfinished
        }
        fn end_comp_without_unfinished(&mut self) {
            if self.has_comp {
                let keep = self.preedit.len() - self.unfinished as usize;
                self.left_text.push(self.preedit[..keep].to_vec());
            }
            (self.has_comp, self.unfinished) = (false, 0);
            self.preedit.clear();
        }
        fn with_ahead<R>(&mut self, f: impl FnOnce(&mut TypedAhead) -> R) -> R {
            f(&mut self.ahead)
        }
        fn set_pending_ctx(&mut self) {
            self.has_pending_ctx = true;
        }
        fn clear_pending_ctx(&mut self) {
            self.has_pending_ctx = false;
        }
        fn field_refuses_text(&mut self) -> bool {
            self.refuses_text || self.refuses_after.is_some_and(|n| self.applied.len() >= n)
        }
        fn has_comp(&self) -> bool {
            self.has_comp
        }
        fn live_page_keys_open(&self) -> bool {
            self.live_page_keys_open
        }
        fn live_sel_open(&self) -> bool {
            self.live_sel_open
        }
        fn live_letters_pick(&self) -> bool {
            self.live_letters_pick
        }
        fn live_marked(&self) -> bool {
            self.live_marked
        }
        fn eat_repeats_of(&mut self, vk: u32) {
            self.eat_repeats_of = Some(vk);
        }
        fn eats_repeat(&mut self, vk: u32) -> bool {
            let (eat, down) = eat_repeat(self.eat_repeats_of, vk, self.is_repeat, false);
            self.eat_repeats_of = down;
            eat
        }
        fn reset_last_char_kind(&mut self) {
            self.kind_reset_calls += 1;
        }
        fn end_stale_comp(&mut self) {
            self.end_stale_calls += 1;
            self.has_comp = false;
            self.preedit.clear();
        }
        fn end_comp_on_apply_err(&mut self) {
            self.end_apply_err_calls += 1;
            self.has_comp = false;
            self.preedit.clear();
        }
        fn release_host(&mut self) {
            self.release_calls += 1;
            // `client::release` moves every key in flight into `Late` first.
            self.in_flight.clear();
            self.answers.clear();
        }
        fn doc_apply(&mut self, out: &Out) -> std::result::Result<(), ApplyError> {
            if let Some(e) = self.doc_apply_err {
                return Err(e);
            }
            self.has_comp = !out.preedit.is_empty();
            self.comp_ascii &= self.has_comp;
            self.unfinished = out.unfinished_span_utf16_len;
            self.preedit = out.preedit.clone();
            self.applied.push(out.preedit.clone());
            if std::mem::take(&mut self.timer_meanwhile) {
                self.in_flight.pop_front();
                let (_, out) = self.answers.pop_front().unwrap();
                self.applied.push(out.preedit);
            }
            if self.focus_leaves {
                PendingKeySessionPort::<TestShow>::release_host(self);
                self.has_comp = false;
            }
            Ok(())
        }
        fn doc_apply_empty_escape(&mut self) -> bool {
            self.empty_escape_applied = true;
            self.has_comp = false;
            self.preedit.clear();
            true
        }
        fn insert_passthrough_ascii(&mut self, ch: char, _vk: u32, _mods: Mods) -> bool {
            self.inserted_ascii.push(ch);
            true
        }
        fn full_width(&self) -> bool {
            self.full_width
        }
        fn insert_idle_full_width(&mut self, full: char, half: char) -> bool {
            self.inserted_ascii.push(if self.half_only { half } else { full });
            self.full_width &= !self.half_only;
            true
        }
        fn note_unhandled_passthrough(&mut self, vk: u32, _mods: Mods) {
            self.unhandled_passthroughs.push(vk);
        }
        fn update_last_preedit(&mut self, _out: &Out) {}
        fn capture_ui_action(&mut self, out: &Out, _t_out: u64) -> RowAction<TestShow> {
            if self.suppress_capture {
                return RowAction::Hide;
            }
            let show = (!out.candidates.is_empty()).then(|| TestShow { candidates: out.candidates.clone() });
            crate::poll::row_action_for(out, show)
        }
        fn now_us(&self) -> u64 {
            self.now_us
        }
        fn record_timing(&mut self, event: u32, a: u64, b: u64) {
            self.timings.push((event, a, b));
        }
        fn now_ms(&self) -> u64 {
            self.now_ms
        }
        fn reap_pending_key(&mut self, wait_until_ms: Option<u64>) -> ReapResult {
            if self.in_flight.is_empty() {
                return ReapResult::NoPending;
            }
            if self.connection_fails || self.fails_after.is_some_and(|n| self.applied.len() >= n) {
                self.in_flight.clear();
                return ReapResult::Failed { timed_out_5s: true };
            }
            let until = wait_until_ms.unwrap_or(self.now_ms).max(self.now_ms);
            if self.answers.front().is_none_or(|(at, _)| *at > until) {
                self.now_ms = until;
                return ReapResult::StillPending;
            }
            if let Some(next) = self.key_scheme_after_reap {
                self.key_scheme = next;
            }
            let (at, out) = self.answers.pop_front().unwrap();
            self.now_ms = self.now_ms.max(at);
            self.live_letters_pick = out.candidate_selected >= 0 && out.candidate_keys == 1;
            self.live_marked = out.user_word_marking;
            ReapResult::Out(out, self.in_flight.pop_front().unwrap())
        }
        fn escape_pending_key(&mut self) {
            self.escape_calls += 1;
            self.in_flight.clear();
            self.answers.clear();
        }
        fn keys_in_flight(&self) -> usize {
            self.in_flight.len()
        }
        fn front_key(&self) -> Option<u32> {
            self.in_flight.front().map(|m| m.vk)
        }
        fn ascii_on_cfg(&self) -> bool {
            self.ascii_on_cfg
        }
        fn key_scheme(&self) -> Option<u8> {
            self.key_scheme
        }
        fn window_while_composing(&self) -> bool {
            self.pinyin
        }
        fn allows_left_context_for(&self, k: Key) -> bool {
            crate::leftctx::should_read_for_key(k)
        }
        fn sample_allow_learning(&mut self) -> bool {
            true
        }
        fn read_left_context(&mut self) -> Vec<u16> {
            self.read_left_calls += 1;
            self.left_context_value.clone()
        }
        fn send_key(&mut self, k: Key, composing: bool, allow_learning: bool, left_context: Vec<u16>, meta: &PendingKeyMeta) -> Reply {
            assert!(self.in_flight.is_empty(), "nothing goes the ordinary way with keys in flight");
            self.sent_keys.push((k, composing, allow_learning, left_context));
            let reply = self.key_replies.pop_front().unwrap_or_else(|| self.send_reply.clone());
            if reply == Reply::Pending {
                self.in_flight.push_back(copy_of(meta));
            }
            reply
        }
        fn sample_pipeline(&mut self) -> (bool, bool) {
            self.sampled_after.push(self.applied.len());
            (self.private, self.learns)
        }
        fn pipeline_key(&mut self, k: Key, allow_learning: bool, meta: &PendingKeyMeta) -> Pipelined {
            if self.in_flight.len() == client::INFLIGHT_MAX {
                return Pipelined::Refused;
            }
            self.pipelined.push((k, allow_learning));
            if self.pipeline_fails {
                self.in_flight.clear();
                return Pipelined::Failed;
            }
            self.in_flight.push_back(copy_of(meta));
            Pipelined::Queued
        }
    }

    fn copy_of(m: &PendingKeyMeta) -> PendingKeyMeta {
        PendingKeyMeta { vk: m.vk, mods: m.mods, composing_before: m.composing_before, is_shift_space: m.is_shift_space, t_start_us: m.t_start_us }
    }

    fn out_with(pre: &str, commit: &str, cand_sel: i32, cand_vert: u8, cands: Vec<&str>) -> Out {
        let preedit: Vec<u16> = pre.encode_utf16().collect();
        let commit_u16: Vec<u16> = commit.encode_utf16().collect();
        let candidates: Vec<Vec<u16>> = cands.into_iter().map(|s| s.encode_utf16().collect()).collect();
        let len = candidates.len() as u32;
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: commit_u16,
            cursor_utf16: preedit.len() as u32,
            preedit,
            candidate_selected: cand_sel,
            candidate_first: 0,
            candidate_total: len,
            candidate_vertical: cand_vert,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates,
        }
    }

    #[test]
    fn pending_key_row3_out_n_flips_page_keys_open_before_k1_rederivation() {
        let mut port = MockTipPort::new(PendingKeyMeta {
            vk: 0x28, // VK_DOWN
            mods: 0,
            composing_before: true,
            is_shift_space: false,
            t_start_us: 1_000_000,
        });
        port.live_page_keys_open = false;
        // Out(N) opens vertical candidate window (page_keys_open == true).
        port.answer(out_with("他", "", 0, 1, vec!["他", "她"]));
        let k1_out = out_with("他", "", 1, 1, vec!["它", "塔"]);
        port.send_reply = Reply::Out(k1_out);

        // K+1 is VK_NEXT (0x22): unmapped when page_keys_open == false, mapped to KIND_PAGE_DOWN (15) after Out(N)!
        let res = process_next_key_during_pending(&mut port, 0x22, Mods::default(), false, 1_900_000);
        assert!(matches!(res, NextKeyOutcome::Applied { emit_ev_key: true, .. }));
        assert_eq!(port.sent_keys.len(), 1);
        assert_eq!(port.sent_keys[0].0.kind, 15, "PageDown re-derived from post-Out(N) page_keys_open=true");
        assert!(port.sent_keys[0].1, "composing_after == true");
    }

    #[test]
    fn pending_key_row3_out_n_ends_comp_with_ascii_mode_true_and_false_rule21_and_left_ctx() {
        // 1. ascii_mode = true and Out(N) ends composition -> local ASCII insert, zero ClientMsg::Key!
        let mut p_ascii = MockTipPort::new(PendingKeyMeta { vk: 0x0D, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 500_000 });
        p_ascii.answer(out_with("", "他", -1, 0, vec![]));
        let res = process_next_key_during_pending(&mut p_ascii, 0x41, Mods::default(), true, 1_000_000);
        assert!(matches!(res, NextKeyOutcome::Applied { ref applied, emit_ev_key: false } if applied.eaten));
        assert!(p_ascii.sent_keys.is_empty(), "ascii_mode && !composing_after must NOT send ClientMsg::Key");
        assert_eq!(p_ascii.inserted_ascii, vec!['a']);

        // 2. ascii_mode = false and Out(N) ends composition -> K+1 reads left_context at new comp start;
        //    also verify Out(N) Rule 21 passthrough uses N's PendingKeyMeta!
        let mut p_zh = MockTipPort::new(PendingKeyMeta {
            vk: 0x32,
            mods: mods_to_bits(Mods { shift: true, ..Mods::default() }),
            composing_before: true,
            is_shift_space: false,
            t_start_us: 500_000,
        });
        let mut out_n_rule21 = out_with("", "他", -1, 0, vec![]);
        out_n_rule21.handled = false;
        p_zh.answer(out_n_rule21);
        p_zh.send_reply = Reply::Out(out_with("ㄊ", "", -1, 0, vec![]));

        let res2 = process_next_key_during_pending(&mut p_zh, 0x57 /* 'w' */, Mods::default(), false, 1_000_000);
        assert!(matches!(res2, NextKeyOutcome::Applied { emit_ev_key: true, .. }));
        assert_eq!(p_zh.inserted_ascii, vec!['@'], "Out(N) Rule 21 inserted '@' via N's PendingKeyMeta");
        assert_eq!(p_zh.read_left_calls, 1, "K+1 read left_context at new composition start");
        assert_eq!(p_zh.sent_keys.len(), 1);
        assert!(!p_zh.sent_keys[0].1, "composing_after == false");
        assert_eq!(p_zh.sent_keys[0].3, "前文".encode_utf16().collect::<Vec<u16>>());
    }

    #[test]
    fn pending_key_row3_out_n_ends_comp_k1_s0_unhandled_printable_ascii_uses_rule21() {
        // Out(N) commits/ends composition (composing_after == false); K+1 is '[' (0xDB), which OnTestKeyDown
        // already claimed while composing. Core returns handled=false in S0 -> Rule 21 must insert '[' and eat it
        // so IMM32/CUAS never swallows VK_PROCESSKEY.
        let mut p = MockTipPort::new(PendingKeyMeta { vk: 0x0D, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 500_000 });
        p.answer(out_with("", "他", -1, 0, vec![]));
        let mut s0_unhandled = out_with("", "", -1, 0, vec![]);
        s0_unhandled.handled = false;
        p.send_reply = Reply::Out(s0_unhandled);

        let res = process_next_key_during_pending(&mut p, 0xDB /* '[' */, Mods::default(), false, 1_000_000);
        assert!(matches!(res, NextKeyOutcome::Applied { ref applied, emit_ev_key: true } if applied.eaten));
        assert_eq!(p.inserted_ascii, vec!['['], "Rule 21 inserts S0-unhandled printable ASCII claimed during PendingKey");
    }

    #[test]
    fn pending_key_row3_ascii_mode_non_printable_passes_through_and_resets_last_char_kind() {
        // ascii_mode == true, Out(N) ends composition, and K+1 is VK_RETURN (0x0D) -> must NOT swallow Enter
        // and must notify unhandled passthrough so last_char_kind resets for CjkSpacing.
        let mut p = MockTipPort::new(PendingKeyMeta { vk: 0x0D, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 500_000 });
        p.answer(out_with("", "他", -1, 0, vec![]));
        let res = process_next_key_during_pending(&mut p, 0x0D /* Enter */, Mods::default(), true, 1_000_000);
        assert!(matches!(res, NextKeyOutcome::Applied { ref applied, emit_ev_key: false } if applied.ran && !applied.eaten));
        assert!(p.sent_keys.is_empty());
        assert!(p.inserted_ascii.is_empty());
        assert_eq!(p.unhandled_passthroughs, vec![0x0D]);
    }

    #[test]
    fn pending_key_row3_out_n_failure_aborts_k1_without_sending() {
        // Case A: reap_pending_key fails (5s timeout or broken pipe).
        let mut p1 = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 100 });
        p1.connection_fails = true;
        let res1 = process_next_key_during_pending(&mut p1, 0x42, Mods::default(), false, 200);
        assert!(matches!(res1, NextKeyOutcome::Aborted { eaten: true }));
        assert!(p1.sent_keys.is_empty(), "K+1 must NOT be sent when Out(N) fails");
        assert_eq!(p1.end_stale_calls, 1);
        assert!(p1.in_flight.is_empty());

        // Case B: Out(N) arrives, doc::apply fails -> abort without sending K+1.
        let mut p2 = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 100 });
        p2.answer(out_with("他", "", -1, 0, vec![]));
        p2.doc_apply_err = Some(ApplyError { hr: 0x8000_4005, wrote: false });
        let res2 = process_next_key_during_pending(&mut p2, 0x42, Mods::default(), false, 200);
        assert!(matches!(res2, NextKeyOutcome::Aborted { eaten: true }));
        assert!(p2.sent_keys.is_empty(), "K+1 must NOT be sent when Out(N) doc::apply fails");
        assert_eq!(p2.end_apply_err_calls, 1);
        assert_eq!(p2.release_calls, 1);
        assert!(p2.timings.contains(&(timing::EV_DOC_APPLY_FAILED, timing::doc_apply_site::PENDING_REAP, 0x8000_4005)));
    }

    /// K+1's own answer fails in the document. With its text in already the key is eaten (the app would type it a second time); with nothing
    /// written, or a key the core left to the app, it goes to the app. Either way both sides are dropped.
    #[test]
    fn a_key_whose_text_went_in_before_the_failure_is_eaten() {
        for (wrote, handled) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut p = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 100 });
            p.in_flight.clear();
            p.send_reply = Reply::Out(Out { handled, ..out_with(if handled { "ㄗ" } else { "" }, "他", -1, 0, vec![]) });
            p.doc_apply_err = Some(ApplyError { hr: 0x8000_4005, wrote });
            let res = process_next_key_during_pending(&mut p, 0x42, Mods::default(), false, 200);
            assert!(matches!(res, NextKeyOutcome::Aborted { eaten } if eaten == (wrote && handled)), "wrote {wrote}, handled {handled}");
            assert_eq!((p.sent_keys.len(), p.end_apply_err_calls, p.release_calls), (1, 1, 1));
            assert!(p.timings.contains(&(timing::EV_DOC_APPLY_FAILED, timing::doc_apply_site::KEY_DOWN, 0x8000_4005)));
        }
    }

    #[test]
    fn pending_key_row3_out_n_succeeds_while_k1_times_out_still_publishes_out_n_ui() {
        let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x28, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        port.answer(out_with("他", "", 0, 1, vec!["他", "她"]));
        port.send_reply = Reply::Pending;

        let res = process_next_key_during_pending(&mut port, 0x32, Mods::default(), false, 2_000);
        match res {
            NextKeyOutcome::EnteredPendingWithUi(applied_n) => {
                assert!(applied_n.page_keys_open && applied_n.sel_open);
                assert!(matches!(applied_n.action, RowAction::Replace(Some(ref s)) if s.candidates.len() == 2));
            }
            _ => panic!("expected EnteredPendingWithUi with Out(N)'s UI"),
        }
        assert!(port.in_flight.back().is_some_and(|m| m.vk == 0x32 && m.composing_before), "new PendingKeyMeta stored for K+1");
    }

    // ---- several keys in flight ----

    fn meta_of(vk: u32) -> PendingKeyMeta {
        PendingKeyMeta { vk, mods: 0, composing_before: true, is_shift_space: false, t_start_us: u64::from(vk) }
    }

    /// `n` letters in flight, A first; none is answered yet.
    fn letters_in_flight(n: u32) -> MockTipPort {
        let mut port = MockTipPort::new(meta_of(0x41));
        port.in_flight.extend((1..n).map(|i| meta_of(0x41 + i)));
        port
    }

    fn next_key(port: &mut MockTipPort, vk: u32) -> NextKeyOutcome<TestShow> {
        process_next_key_during_pending(port, vk, Mods::default(), false, 9_000)
    }

    #[test]
    fn a_key_typed_during_a_pause_goes_behind_the_others_and_waits_for_nothing() {
        let mut port = letters_in_flight(1);
        let t0 = port.now_ms;
        for vk in [0x34 /* 4 */, 0x47 /* G */, 0x20 /* Space */, 0x08 /* Backspace */, 0xBC /* , */] {
            assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(None)), "vk {vk:#x}");
        }
        assert_eq!(port.now_ms, t0, "the app is not held up");
        assert_eq!(port.pipelined.iter().map(|(k, learn)| (k.kind, k.ch, *learn)).collect::<Vec<_>>(), [(1, 0x34, true), (1, 0x67, true), (2, 0, true), (4, 0, true), (1, 0x2C, true)]);
        assert!(port.sent_keys.is_empty() && port.has_pending_ctx);
        // What the keys behind need is with them: all count as claimed (Rule 21).
        assert!(port.in_flight.iter().all(|m| m.composing_before));
        // The answers come together: the timer takes them all, in order, and shows the last.
        for text in ["ㄇ", "ㄇˋ", "ㄇˋㄕ", "目是", "目", "目，"] {
            port.answer(out_with(text, "", -1, 0, vec![]));
        }
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(_)));
        let texts: Vec<String> = port.applied.iter().map(|t| String::from_utf16(t).unwrap()).collect();
        assert_eq!(texts, ["ㄇ", "ㄇˋ", "ㄇˋㄕ", "目是", "目", "目，"]);
        assert!(port.in_flight.is_empty());
    }

    #[test]
    fn only_the_answers_that_came_are_applied_and_the_rest_is_waited_for() {
        let mut port = letters_in_flight(3);
        port.answer(out_with("他", "", 0, 1, vec!["他", "她"]));
        // The timer.
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(ref a) if a.sel_open));
        assert!(port.in_flight.len() == 2 && port.has_pending_ctx, "still waiting, in the same context");
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::StillPending));
        // The next key: sent, and what came on the way is shown.
        port.answer(out_with("他們", "", -1, 0, vec![]));
        assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::Pipelined(Some(ref a)) if !a.sel_open));
        assert_eq!(port.in_flight.len(), 2);
        // Enter has to see them all: it waits 500 ms for both together, then it is eaten.
        let t0 = port.now_ms;
        port.answers.push_back((t0 + 400, out_with("他們ㄗ", "", -1, 0, vec![])));
        port.answers.push_back((t0 + 800, out_with("他們ㄗㄨ", "", -1, 0, vec![])));
        assert!(matches!(next_key(&mut port, 0x0D), NextKeyOutcome::KeepStillPending(Some(_))));
        assert_eq!((port.now_ms - t0, port.in_flight.len(), port.sent_keys.len()), (client::REPLY_MS, 1, 0));
        // Once they are all in it goes the ordinary way.
        port.send_reply = Reply::Out(out_with("", "他們ㄗㄨ", -1, 0, vec![]));
        assert!(matches!(next_key(&mut port, 0x0D), NextKeyOutcome::Applied { emit_ev_key: true, .. }));
        assert_eq!(port.sent_keys.len(), 1);
    }

    #[test]
    fn a_key_that_goes_behind_others_is_learned_from_as_its_field_says_now() {
        for learns in [true, false] {
            let mut port = letters_in_flight(3);
            port.learns = learns;
            port.answer(out_with("他", "", -1, 0, vec![]));
            port.answer(out_with("他們", "", -1, 0, vec![]));
            assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::Pipelined(Some(_))));
            assert_eq!(port.pipelined[0].1, learns);
            assert_eq!(port.sampled_after, [2], "sampled after the answers that came were applied");
        }
    }

    fn english_key(port: &mut MockTipPort, vk: u32) -> NextKeyOutcome<TestShow> {
        process_next_key_during_pending(port, vk, Mods::default(), true, 9_000)
    }

    /// English behind an Enter whose answer is late: nothing waits, nothing is sent, and it is typed after the answer.
    #[test]
    fn english_typed_in_a_pause_comes_after_the_answer() {
        let mut port = letters_in_flight(1);
        let t0 = port.now_ms;
        for vk in [0x4F, 0x4B, 0x20] {
            assert!(matches!(english_key(&mut port, vk), NextKeyOutcome::Pipelined(None)), "vk {vk:#x} is eaten and kept");
        }
        assert!(matches!(english_key(&mut port, 0x08), NextKeyOutcome::Pipelined(None)), "a Backspace takes the last one back");
        assert_eq!((port.now_ms, port.ahead.keys.len()), (t0, 2));
        assert!(port.inserted_ascii.is_empty() && port.sent_keys.is_empty() && port.pipelined.is_empty());
        // The Enter has to see what is in front of it. It waits and is eaten, and nothing overtakes anything.
        assert!(matches!(english_key(&mut port, 0x0D), NextKeyOutcome::KeepStillPending(None)));
        assert!(port.inserted_ascii.is_empty());
        port.ascii_wanted = true;
        port.answer(out_with("", "他", -1, 0, vec![]));
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(_)));
        assert_eq!((port.inserted_ascii.as_slice(), port.ahead.is_empty()), (['o', 'k'].as_slice(), true));
    }

    /// The host never answers: what is composed stays as text, and the English typed since goes in behind it.
    #[test]
    fn english_typed_in_a_pause_outlives_the_host() {
        let mut port = letters_in_flight(1);
        for vk in [0x4F, 0x4B] {
            let _ = english_key(&mut port, vk);
        }
        port.connection_fails = true;
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(KeyApplied { sel_open: false, action: RowAction::Hide, .. })));
        assert_eq!((port.end_stale_calls, port.inserted_ascii.as_slice()), (1, ['o', 'k'].as_slice()));
        // The timer finds it out before any session, and gives the keys in flight up itself (`poll_tick_inner`).
        let mut port = letters_in_flight(1);
        for vk in [0x4F, 0x4B] {
            let _ = english_key(&mut port, vk);
        }
        port.in_flight.clear();
        assert!(matches!(process_failed_wait(&mut port), TimerReapOutcome::Applied(KeyApplied { sel_open: false, action: RowAction::Hide, .. })));
        assert_eq!((port.end_stale_calls, port.inserted_ascii.as_slice(), port.ahead.is_empty()), (1, ['o', 'k'].as_slice(), true));
        // Nothing typed ahead: the composition ends, and that is all.
        let mut port = letters_in_flight(1);
        port.in_flight.clear();
        assert!(matches!(process_failed_wait(&mut port), TimerReapOutcome::Failed) && port.end_stale_calls == 1 && port.inserted_ascii.is_empty());
        // Nor in a field that takes no text any more.
        let mut port = letters_in_flight(1);
        let _ = english_key(&mut port, 0x4F);
        port.in_flight.clear();
        port.refuses_text = true;
        assert!(matches!(process_failed_wait(&mut port), TimerReapOutcome::Failed) && port.inserted_ascii.is_empty() && port.ahead.is_empty());
        // Every key is the app's from now on: none of it is typed, and none of it is kept.
        for refuses in [false, true] {
            let mut port = letters_in_flight(1);
            let _ = english_key(&mut port, 0x4F);
            port.refuses_text = refuses;
            assert!(!port.ahead.is_empty());
            give_up_for_passthrough(&mut port);
            assert!(port.ahead.is_empty() && port.inserted_ascii.is_empty() && !port.has_comp, "refuses {refuses}");
        }
        // The same with the next key at hand.
        let mut port = letters_in_flight(1);
        let _ = english_key(&mut port, 0x4F);
        port.connection_fails = true;
        assert!(matches!(english_key(&mut port, 0x4B), NextKeyOutcome::Applied { applied: KeyApplied { eaten: true, .. }, .. }));
        assert_eq!(port.inserted_ascii, ['o', 'k']);
        // A field that takes no text any more gets none of it.
        let mut port = letters_in_flight(1);
        let _ = english_key(&mut port, 0x4F);
        (port.connection_fails, port.refuses_text) = (true, true);
        assert!(matches!(english_key(&mut port, 0x4B), NextKeyOutcome::Aborted { eaten: true }));
        assert!(port.inserted_ascii.is_empty() && port.ahead.is_empty());
        // Esc gives up the lot.
        let mut port = letters_in_flight(1);
        let _ = english_key(&mut port, 0x4F);
        assert!(process_pending_escape(&mut port) && port.ahead.is_empty());
    }

    /// `O`, back to Chinese, `ji3`, and the host refuses the switch to English: the composition ends with its text, `O` goes in behind it, and the Zhuyin
    /// starts a composition of its own. It is lost only when that does not get through either, and then the host is asked once and not for every key.
    #[test]
    fn zhuyin_typed_in_a_pause_survives_a_switch_that_failed() {
        for sent in [true, false] {
            let mut port = letters_in_flight(1);
            let shift = Mods { shift: true, ..Mods::default() };
            assert!(matches!(process_next_key_during_pending(&mut port, 0x4F, shift, true, 9_000), NextKeyOutcome::Pipelined(None)));
            port.ahead.push_switch(false);
            for vk in [0x4A, 0x49, 0x33] {
                assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(None)));
            }
            assert!(port.pipelined.is_empty() && port.ahead.keys.len() == 5);
            port.set_ascii_reply = Reply::Pass;
            port.send_reply = if sent { Reply::Out(out_with("我", "", -1, 0, vec![])) } else { Reply::Pass };
            port.answer(out_with("他", "", -1, 0, vec![]));
            assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(_)));
            assert_eq!((port.set_ascii_calls.as_slice(), port.inserted_ascii.as_slice()), ([true].as_slice(), ['O'].as_slice()), "sent {sent}");
            assert_eq!(port.left_text, ["他".encode_utf16().collect::<Vec<u16>>()], "sent {sent}");
            let keys: String = port.sent_keys.iter().map(|(k, ..)| char::from_u32(k.ch).unwrap()).collect();
            assert_eq!((keys.as_str(), port.has_comp), if sent { ("ji3", true) } else { ("j", false) });
            assert!(!port.sent_keys[0].1, "a composition of its own");
            assert!(port.ahead.is_empty() && !port.comp_ascii);
        }
    }

    /// English typed ahead has the width it would have had without the pause, and a field that must not get full-width text gets none.
    #[test]
    fn english_typed_in_a_pause_keeps_the_full_width() {
        let shift = Mods { shift: true, ..Mods::default() };
        for (full_width, half_only, want) in [(false, false, "OK 1"), (true, false, "ＯＫ　１"), (true, true, "OK 1")] {
            let mut port = letters_in_flight(1);
            (port.full_width, port.half_only, port.ascii_wanted) = (full_width, half_only, true);
            for (vk, mods) in [(0x4F, shift), (0x4B, shift), (0x20, Mods::default()), (0x31, Mods::default())] {
                assert!(matches!(process_next_key_during_pending(&mut port, vk, mods, true, 9_000), NextKeyOutcome::Pipelined(None)));
            }
            port.answer(out_with("", "他", -1, 0, vec![]));
            assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(_)));
            assert_eq!(port.inserted_ascii.iter().collect::<String>(), want);
            assert_eq!(port.full_width, full_width && !half_only);
            assert!(port.sent_keys.is_empty());
        }
    }

    /// Ctrl+V: the first answer opened a window, the next one never comes or the app refuses it. The window went with the composition, so the English
    /// typed ahead goes into the document and not to a host that is not there.
    #[test]
    fn a_window_of_an_earlier_answer_does_not_take_the_english_after_a_failure() {
        for live_open in [false, true] {
            let mut port = letters_in_flight(2);
            for vk in [0x4F, 0x4B] {
                let _ = english_key(&mut port, vk);
            }
            (port.fails_after, port.live_sel_open) = (Some(1), live_open);
            port.answer(out_with("他", "", 0, 1, vec!["他", "她"]));
            assert!(matches!(settle_before_app_key(&mut port, true), SettleFirst::Settled));
            assert_eq!((port.applied.len(), port.end_stale_calls), (1, 1));
            assert_eq!(port.inserted_ascii, ['o', 'k'], "window on the screen before: {live_open}");
            assert!(port.sent_keys.is_empty() && port.ahead.is_empty() && !port.has_comp);
        }
    }

    /// A chord that the core has no name for waits for the answers like `Ctrl+S` does, and is the app's afterwards: not eaten, whatever the answers left.
    #[test]
    fn a_ctrl_chord_waits_for_the_answers_and_is_then_the_apps() {
        for caps in [false, true] {
            let m = Mods { ctrl: true, caps, ..Mods::default() };
            for (vk, ascii) in [0x2D, 0x21, 0x22, 0x74].into_iter().flat_map(|vk| [(vk, false), (vk, true)]) {
                for left in ["他", ""] {
                    let mut port = letters_in_flight(1);
                    port.answers.push_back((port.now_ms + 100, out_with(left, "", -1, 0, vec![])));
                    let r = process_next_key_during_pending(&mut port, vk, m, ascii, 9_000);
                    assert!(matches!(r, NextKeyOutcome::Applied { applied: KeyApplied { eaten: false, .. }, .. }), "vk {vk:#x} caps {caps} ascii {ascii} {left:?}");
                    assert!(port.in_flight.is_empty() && port.sent_keys.is_empty() && port.applied.len() == 1);
                }
                // No answer in time: it is eaten, so it does not come before them.
                let mut port = letters_in_flight(1);
                assert!(matches!(process_next_key_during_pending(&mut port, vk, m, ascii, 9_000), NextKeyOutcome::KeepStillPending(None)));
            }
        }
    }

    /// `switch_comp_mode`: every way the host can answer, and what is left on the screen and in the document.
    #[test]
    fn a_switch_of_the_mode_ends_in_that_mode_or_without_a_composition() {
        let composing = |unfinished: u32| {
            let mut port = letters_in_flight(1);
            port.in_flight.clear();
            (port.preedit, port.unfinished) = ("他ㄋ".encode_utf16().collect(), unfinished);
            port.set_ascii_reply = Reply::Out(out_with("他", "", -1, 0, vec![]));
            port
        };
        // Nothing to do: no composition, or in that mode already.
        let mut port = composing(0);
        assert!(matches!(switch_comp_mode(&mut port, false), ModeSwitch::Same));
        port.has_comp = false;
        assert!(matches!(switch_comp_mode(&mut port, true), ModeSwitch::Same) && port.set_ascii_calls.is_empty());
        // The syllable goes first, with Esc.
        let mut port = composing(1);
        port.key_replies.push_back(Reply::Out(out_with("他", "", -1, 0, vec![])));
        assert!(matches!(switch_comp_mode(&mut port, true), ModeSwitch::Done(_)) && port.comp_ascii && port.has_comp);
        assert!(port.sent_keys.len() == 1 && port.sent_keys[0].0.kind == keys::KIND_ESC && port.set_ascii_calls == [true]);
        // It was all there was: no composition is left to switch.
        let mut port = composing(1);
        port.key_replies.push_back(Reply::Out(out_with("", "", -1, 0, vec![])));
        assert!(matches!(switch_comp_mode(&mut port, true), ModeSwitch::Done(_)) && !port.has_comp && port.set_ascii_calls.is_empty());
        // The answer to the Esc is late: asked again when it has come.
        let mut port = composing(1);
        port.key_replies.push_back(Reply::Pending);
        assert!(matches!(switch_comp_mode(&mut port, true), ModeSwitch::Pending(None)) && port.has_pending_ctx && !port.comp_ascii);
        port.ascii_wanted = true;
        port.answer(out_with("他", "", -1, 0, vec![]));
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(_)) && port.comp_ascii && port.set_ascii_calls == [true]);
        // Back to Chinese drops nothing.
        let mut port = composing(0);
        port.comp_ascii = true;
        assert!(matches!(switch_comp_mode(&mut port, false), ModeSwitch::Done(_)) && !port.comp_ascii && port.sent_keys.is_empty());
        // No host, or one that refuses: what is composed stays as text without the syllable, and nothing stays open.
        let mut refused = out_with("", "", -1, 0, vec![]);
        refused.core_error = true;
        for reply in [Reply::Pass, Reply::Out(refused)] {
            let mut port = composing(1);
            port.ascii_on_cfg = false;
            port.set_ascii_reply = reply;
            assert!(matches!(switch_comp_mode(&mut port, true), ModeSwitch::Ended(KeyApplied { sel_open: false, action: RowAction::Hide, .. })));
            assert!(!port.has_comp && port.release_calls == 1);
            assert_eq!(port.left_text, ["他".encode_utf16().collect::<Vec<u16>>()]);
        }
    }

    #[test]
    fn what_is_typed_ahead_is_bounded_and_wiped() {
        let mut q = TypedAhead::new();
        for i in 0..TYPED_AHEAD_MAX as u32 {
            assert!(q.push(0x41 + i % 26, Mods { shift: true, ..Mods::default() }, true, 5));
        }
        let room = q.keys.capacity();
        assert!(!q.push(0x41, Mods::default(), true, 5), "full: the key waits like any other");
        assert_eq!(q.keys.capacity(), room, "it never moves");
        let k = q.pop().unwrap();
        assert!((k.vk, k.mods, k.ascii, k.t_start_us) == (0x41, 1, true, 5));
        let mut k = std::mem::ManuallyDrop::new(k);
        // SAFETY: dropped once, in place; the fields are plain data and stay readable.
        unsafe { std::mem::ManuallyDrop::drop(&mut k) };
        assert!((k.vk, k.mods, k.ascii, k.t_start_us) == (0, 0, false, 0));
        q.push_switch(false);
        assert!(!q.take_back_letter(), "a switch is no letter");
        q.clear();
        assert!(q.is_empty() && q.pop().is_none());
    }

    #[test]
    fn a_full_queue_makes_the_next_key_wait_and_never_closes_anything() {
        let mut port = letters_in_flight(client::INFLIGHT_MAX as u32);
        let t0 = port.now_ms;
        assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::KeepStillPending(None)));
        assert_eq!((port.now_ms - t0, port.in_flight.len(), port.end_stale_calls), (client::REPLY_MS, client::INFLIGHT_MAX, 0));
    }

    #[test]
    fn which_keys_go_unseen() {
        let shift = Mods { shift: true, ..Mods::default() };
        let sent = |vk: u32, mods: Mods, ascii: bool, window: bool, private: bool| {
            let mut port = letters_in_flight(1);
            port.live_sel_open = window;
            port.private = private;
            let r = process_next_key_during_pending(&mut port, vk, mods, ascii, 9_000);
            assert_eq!(matches!(r, NextKeyOutcome::Pipelined(_)), port.pipelined.len() == 1 || !port.ahead.is_empty());
            assert!(port.sent_keys.is_empty() && (ascii || port.ahead.is_empty()), "kept here only in English");
            port.pipelined.len() == 1
        };
        let letter = |vk: u32| (0x41..=0x5A).contains(&vk);
        let symbols: Vec<u32> = (0x30..=0x39).chain([0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE]).collect();
        for vk in 0x01..=0xFEu32 {
            let symbol = symbols.contains(&vk);
            let typing = letter(vk) || symbol || vk == 0x20 || vk == 0x08;
            assert_eq!(sent(vk, Mods::default(), false, false, false), typing, "vk {vk:#x}");
            assert_eq!(sent(vk, shift, false, false, false), typing && vk != 0x20, "Shift, vk {vk:#x}");
            assert_eq!(sent(vk, Mods::default(), false, true, false), letter(vk), "window open, vk {vk:#x}");
            assert!(!sent(vk, Mods::default(), true, false, false), "English mode, vk {vk:#x}");
            assert!(!sent(vk, Mods::default(), false, false, true), "private, vk {vk:#x}");
            for m in [Mods { ctrl: true, ..Mods::default() }, Mods { alt: true, ..Mods::default() }, Mods { win: true, ..Mods::default() }, Mods { caps: true, ..Mods::default() }] {
                assert!(!sent(vk, m, false, false, false), "a chord, vk {vk:#x}");
            }
        }
        // A key in flight may open a window that nobody has seen: what follows goes on, as it does when typed as fast without a pause.
        for at in 0..3 {
            for front in [0x28, 0x26, 0x09, 0xC0, 0x20, 0x0D, 0x41] {
                for vk in [0x33, 0x35, 0xBC, 0x20, 0x46] {
                    let mut port = letters_in_flight(3);
                    port.in_flight[at].vk = front;
                    assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(None)), "{vk:#x} behind {front:#x} at {at}");
                }
            }
        }
        // Pinyin: the window opens with the first letter, seen or not, so only letters go.
        for (vk, goes) in [(0x46, true), (0x32, false), (0xBC, false), (0x20, false), (0x08, false)] {
            for shown in [true, false] {
                let mut port = letters_in_flight(1);
                port.pinyin = true;
                port.has_comp = shown;
                assert_eq!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(_)), goes, "pinyin, {vk:#x}, composition shown: {shown}");
            }
        }
        // A window on the screen that names letters: the nine that pick wait, the others go. Without the window all of them go.
        for (window, letters) in [(true, true), (true, false), (false, true), (false, false)] {
            for vk in 0x41..=0x5Au32 {
                for mods in [Mods::default(), shift] {
                    let mut port = letters_in_flight(1);
                    (port.live_sel_open, port.live_letters_pick) = (window, letters);
                    let r = process_next_key_during_pending(&mut port, vk, mods, false, 9_000);
                    let picks = window && letters && !mods.shift && b"ASDFGHJKL".contains(&(vk as u8));
                    assert_eq!(matches!(r, NextKeyOutcome::Pipelined(_)), !picks, "{vk:#x}, window {window}, letters {letters}, Shift {}", mods.shift);
                    assert_eq!((port.pipelined.len(), port.sent_keys.len()), (usize::from(!picks), 0));
                }
            }
        }
        // As the answers on the way left it: one that opens such a window holds the letter, one that closes it lets the letter go.
        let naming = Out { candidate_keys: 1, ..out_with("他", "", 0, 1, vec!["他", "她"]) };
        let mut port = letters_in_flight(2);
        port.answer(naming.clone());
        assert!(matches!(next_key(&mut port, 0x53), NextKeyOutcome::KeepStillPending(Some(_))) && port.pipelined.is_empty());
        let mut port = letters_in_flight(3);
        (port.live_sel_open, port.live_letters_pick) = (true, true);
        port.answer(naming);
        port.answer(out_with("他", "", -1, 0, vec![]));
        assert!(matches!(next_key(&mut port, 0x53), NextKeyOutcome::Pipelined(Some(_))));
        // A mark on the screen holds Backspace, and nothing else that goes without one. Not a mark that went with its composition.
        for (marked, comp) in [(true, true), (false, true), (true, false)] {
            for vk in [0x08, 0x46, 0x33, 0xBC, 0x20] {
                let mut port = letters_in_flight(1);
                (port.live_marked, port.has_comp) = (marked, comp);
                let held = marked && comp && vk == 0x08;
                assert_eq!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(None)), !held, "{vk:#x}, marked {marked}, composing {comp}");
            }
        }
        // As the answers on the way left it.
        let marking = Out { user_word_marking: true, active_span_utf16_len: 1, ..out_with("他們", "", -1, 0, vec![]) };
        for (first, second, held) in [(true, true, true), (true, false, false), (false, true, true)] {
            let mut port = letters_in_flight(3);
            for m in [first, second] {
                port.answer(if m { marking.clone() } else { out_with("他們", "", -1, 0, vec![]) });
            }
            assert_eq!(matches!(next_key(&mut port, 0x08), NextKeyOutcome::Pipelined(Some(_))), !held, "marked {first}, then {second}");
        }
        // The app lost the focus with such a window open, which closes it without an answer, and came back on a layout whose window is always open
        // (double or Hanyu Pinyin): the letters are typed there.
        for vk in 0x41..=0x5Au32 {
            let mut port = letters_in_flight(1);
            (port.pinyin, port.live_sel_open, port.live_letters_pick) = (true, false, true);
            assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(None)), "{vk:#x} after a release");
        }
        // Enter, Backspace: the text is sent, so the Backspace is the app's. With a key typed in between it is the composition's again.
        for (front, n, goes) in [(0x0D, 1, false), (0x1B, 1, false), (0x0D, 2, true), (0x1B, 2, true), (0x41, 1, true)] {
            let mut port = letters_in_flight(n);
            port.in_flight[0].vk = front;
            assert_eq!(matches!(next_key(&mut port, 0x08), NextKeyOutcome::Pipelined(_)), goes, "Backspace, {n} in flight from {front:#x}");
            for vk in [0x46, 0x33, 0xBC, 0x20] {
                let mut port = letters_in_flight(n);
                port.in_flight[0].vk = front;
                assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Pipelined(_)), "{vk:#x}, {n} in flight from {front:#x}");
            }
        }
        // The window as the answers on the way left it, not as it was.
        let mut port = letters_in_flight(2);
        port.live_sel_open = true;
        port.answer(out_with("他", "", -1, 0, vec![]));
        assert!(matches!(next_key(&mut port, 0x31), NextKeyOutcome::Pipelined(Some(_))));
        let mut port = letters_in_flight(2);
        port.answer(out_with("他", "", 0, 1, vec!["他"]));
        assert!(matches!(next_key(&mut port, 0x31), NextKeyOutcome::KeepStillPending(Some(_))));
        assert!(port.pipelined.is_empty());
    }

    #[test]
    fn each_answer_is_applied_whole_before_the_next() {
        let mut port = letters_in_flight(4);
        port.in_flight[1] = PendingKeyMeta { mods: mods_to_bits(Mods { shift: true, ..Mods::default() }), ..meta_of(0x32) };
        port.answer(out_with("", "他", -1, 0, vec![]));
        // Rule 21: Shift+2 comes after the text sent before it and before the next composition.
        port.answer(Out { handled: false, ..out_with("", "", -1, 0, vec![]) });
        port.answer(Out { took_over: true, ..out_with("ㄗ", "", -1, 0, vec![]) });
        port.answer(out_with("ㄗㄨ", "", -1, 0, vec![]));
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Applied(ref a) if a.eaten));
        assert_eq!((port.applied.len(), port.inserted_ascii.clone(), port.end_stale_calls), (4, vec!['@'], 1));
        let starts: Vec<u64> = port.timings.iter().filter(|(e, ..)| *e == timing::EV_KEY).map(|(_, a, _)| *a).collect();
        assert_eq!(starts, [0x41, 0x32, 0x43, 0x44], "each with its own key");
    }

    #[test]
    fn a_failure_part_way_keeps_what_was_applied_and_sends_nothing() {
        // The connection.
        let mut port = letters_in_flight(3);
        port.pipeline_fails = true;
        port.answer(out_with("他", "", -1, 0, vec![]));
        assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::Aborted { eaten: true }));
        assert_eq!((port.applied.len(), port.end_stale_calls, port.sent_keys.len()), (1, 1, 0));
        assert!(port.in_flight.is_empty() && !port.has_pending_ctx);
        // The document: the host lets go too, and the keys behind are given up with it.
        let mut port = letters_in_flight(3);
        for _ in 0..3 {
            port.answer(out_with("他", "", -1, 0, vec![]));
        }
        port.doc_apply_err = Some(ApplyError { hr: 0x8000_4005, wrote: false });
        assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::Aborted { eaten: true }));
        assert_eq!((port.applied.len(), port.release_calls, port.sent_keys.len(), port.pipelined.len()), (0, 1, 0, 0));
        assert!(port.in_flight.is_empty() && !port.has_pending_ctx);
    }

    #[test]
    fn after_the_host_let_go_the_key_at_hand_is_not_sent() {
        // An answer opens a symbol menu that cannot be shown.
        for (n, vk) in [(1, 0x46), (3, 0x46), (3, 0x0D)] {
            let mut port = letters_in_flight(n);
            port.suppress_capture = true;
            port.answer(out_with("", "", 0, 1, vec!["，"]));
            assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Applied { ref applied, emit_ev_key: false } if applied.eaten && !applied.sel_open));
            assert_eq!((port.release_calls, port.sent_keys.len(), port.pipelined.len()), (1, 0, 0));
            assert!(port.in_flight.is_empty() && !port.has_pending_ctx);
        }
    }

    #[test]
    fn keys_given_up_while_an_answer_is_written_do_not_count_as_answered() {
        for vk in [0x46, 0x0D] {
            let mut port = letters_in_flight(4);
            port.focus_leaves = true;
            for _ in 0..4 {
                port.answer(out_with("他", "", -1, 0, vec![]));
            }
            assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Aborted { eaten: true }));
            assert_eq!((port.applied.len(), port.sent_keys.len(), port.pipelined.len()), (1, 0, 0));
        }
        // Only one of them gone: the timer took its answer. The wait goes on for the rest.
        let mut port = letters_in_flight(4);
        port.timer_meanwhile = true;
        port.answer(out_with("他", "", -1, 0, vec![]));
        port.answer(out_with("他們", "", -1, 0, vec![]));
        assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::Pipelined(Some(_))));
        assert!(port.in_flight.len() == 3 && port.has_pending_ctx);
    }

    #[test]
    fn late_answers_are_not_written_into_a_field_that_refuses_text() {
        let field = |n: u32| {
            let mut port = letters_in_flight(n);
            port.refuses_text = true;
            port.answer(out_with("密碼", "字", -1, 0, vec![]));
            port
        };
        let check = |port: &MockTipPort, how: &str| {
            assert!(port.applied.is_empty() && port.inserted_ascii.is_empty(), "{how}: nothing is written");
            assert!(port.empty_escape_applied && !port.has_comp, "{how}: the composition is cleared");
            assert_eq!((port.release_calls, port.sent_keys.len(), port.pipelined.len()), (1, 0, 0), "{how}");
            assert!(port.in_flight.is_empty() && !port.has_pending_ctx, "{how}");
        };
        // The timer; the candidate window and the keypad take the answers the same way.
        let mut port = field(5);
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Failed));
        check(&port, "timer");
        for vk in [0x46, 0x0D] {
            let mut port = field(5);
            assert!(matches!(next_key(&mut port, vk), NextKeyOutcome::Aborted { eaten: true }));
            check(&port, "key");
        }
        // It is asked before every answer, not once: the field changes after the second.
        let mut port = letters_in_flight(5);
        port.refuses_after = Some(2);
        for _ in 0..5 {
            port.answer(out_with("密碼", "", -1, 0, vec![]));
        }
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Failed));
        assert!(port.applied.len() == 2 && port.empty_escape_applied && port.in_flight.is_empty());
        // The two key entries find out by themselves, before any answer.
        let mut port = field(5);
        void_inflight(&mut port);
        check(&port, "key entry");
        // The connection fails after the field changed: what is composed is cleared too, not left behind.
        let mut port = field(5);
        port.connection_fails = true;
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Failed));
        check(&port, "failure");
        let mut port = letters_in_flight(5);
        port.refuses_text = true;
        port.pipeline_fails = true;
        assert!(matches!(next_key(&mut port, 0x46), NextKeyOutcome::Aborted { eaten: true }));
        assert!(port.empty_escape_applied && port.end_stale_calls == 0);
    }

    #[test]
    fn pending_key_row6_cand_action_discards_stale_click_waiting_and_ready_reap() {
        assert_eq!(classify_cand_action_pending(PeekPending::None), CandPendingAction::Proceed);
        assert_eq!(classify_cand_action_pending(PeekPending::Waiting), CandPendingAction::WaitingDiscard);
        assert_eq!(classify_cand_action_pending(PeekPending::Ready), CandPendingAction::NeedReapSession);
        assert_eq!(classify_cand_action_pending(PeekPending::Expired), CandPendingAction::NeedReapSession);
        assert_eq!(classify_cand_action_pending(PeekPending::Broken), CandPendingAction::NeedReapSession);

        // Ready-reap-then-discard applies Out(N) and never dispatches Pick/Page/Expand.
        let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x31, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        port.answer(out_with("她", "", 0, 1, vec!["她"]));
        match process_pending_timer_reap(&mut port) {
            TimerReapOutcome::Applied(a) => assert!(a.sel_open && a.page_keys_open),
            _ => panic!("expected Applied"),
        }
        assert!(port.sent_keys.is_empty());
        assert!(port.in_flight.is_empty());
    }

    #[test]
    fn pending_key_row7_langbar_set_ascii_guard_blocks_before_flipping_ascii_dims() {
        assert!(!should_ignore_langbar_ascii_toggle(true, false, false));
        assert!(should_ignore_langbar_ascii_toggle(true, false, true), "PendingKey blocks SetAscii before toggle_ascii_dim");
        assert!(should_ignore_langbar_ascii_toggle(false, false, false));
        assert!(should_ignore_langbar_ascii_toggle(true, true, false));
    }

    #[test]
    fn openclose_change_decision_covers_bidirectional_ctrl_space_rules() {
        let chinese = OpenCloseBefore::default();
        let english = OpenCloseBefore { doc_ascii: true, ..chinese };
        // 0 -> 1 while idle and focused: clear ascii_dims, show 「中」, sync icon (no re-entrant SetValue).
        assert_eq!(decide_openclose_change(true, false, false, false, english), OpenCloseAction::SyncChineseIdle);
        // 1 -> 0 while idle and focused: add ascii_dims (if seen), show 「英」, sync icon (no re-entrant SetValue).
        assert_eq!(decide_openclose_change(false, false, false, false, chinese), OpenCloseAction::SyncEnglishIdle);
        for (composing, pending) in [(true, false), (false, true), (true, true)] {
            let decide = |open, before| decide_openclose_change(open, composing, pending, false, before);
            // Issue #693: the composition goes on in the other mode, with an answer on its way too.
            assert_eq!(decide(false, chinese), OpenCloseAction::SwitchComposing { ascii: true });
            assert_eq!(decide(true, english), OpenCloseAction::SwitchComposing { ascii: false });
            // A lone Shift switched this composition to English and left OPENCLOSE open: the close means back to Chinese, in one press ...
            assert_eq!(decide(false, english), OpenCloseAction::SwitchComposing { ascii: false });
            // ... and the next press, before anything could open it again, means English.
            assert_eq!(decide(true, OpenCloseBefore { reopen_due: true, ..chinese }), OpenCloseAction::SwitchComposing { ascii: true });
            // The same value written again is no press.
            for before in [chinese, english] {
                assert_eq!(decide(false, OpenCloseBefore { same: true, ..before }), OpenCloseAction::SyncIconOnly);
                assert_eq!(decide(true, OpenCloseBefore { same: true, ..before }), OpenCloseAction::SyncIconOnly);
            }
        }
        // The thread is unfocused: nobody pressed it here.
        for (open, composing, pending) in [(false, false, false), (true, false, false), (false, true, false), (true, false, true)] {
            assert_eq!(decide_openclose_change(open, composing, pending, true, chinese), OpenCloseAction::SyncIconOnly);
        }

        // External English recording requires BOTH dim already seen AND thread focused.
        assert!(should_record_external_english(true, false));
        assert!(!should_record_external_english(false, false), "unseen pre-focus dim must not poison ascii_dims");
        assert!(!should_record_external_english(true, true), "unfocused thread must not poison ascii_dims");
        assert!(!should_record_external_english(false, true));

        // Focus restoration triggers on either doc switch OR returning after OnKillThreadFocus (incl. OnSetThreadFocus cur_dim==None).
        assert!(!should_restore_doc_openclose(false, false, false));
        assert!(should_restore_doc_openclose(true, false, false));
        assert!(should_restore_doc_openclose(false, true, false));
        assert!(should_restore_doc_openclose(true, true, false));
        // ... OR while OPENCLOSE holds a close that no document took, even on the same document with no thread loss.
        assert!(should_restore_doc_openclose(false, false, true));
    }

    #[test]
    fn keyboard_is_elsewhere_needs_a_positive_reading() {
        assert!(!keyboard_is_elsewhere(None, 7), "nothing to read is not a proof");
        assert!(!keyboard_is_elsewhere(Some(7), 7));
        assert!(keyboard_is_elsewhere(Some(8), 7));
    }

    #[test]
    fn key_restores_doc_openclose_only_while_idle() {
        assert!(!key_restores_doc_openclose(false, false, false, false), "an ordinary key restores nothing");
        assert!(key_restores_doc_openclose(true, false, false, false), "first key after OnKillThreadFocus, before any focus sink");
        assert!(key_restores_doc_openclose(false, true, false, false), "a key that meets an unattributed close");
        assert!(!key_restores_doc_openclose(true, true, true, false), "never under a live composition");
        assert!(!key_restores_doc_openclose(true, true, false, true), "never with a PendingKey in flight");
    }

    #[test]
    fn open_awaits_read_back_only_while_the_last_seen_value_is_closed() {
        assert!(open_awaits_read_back(true, false), "open now, closed when last seen");
        assert!(!open_awaits_read_back(true, true), "an open already seen is not new");
        assert!(!open_awaits_read_back(false, false));
        assert!(!open_awaits_read_back(false, true), "a close is not taken here: it goes through take_external_close");
    }

    #[test]
    fn null_focus_bounce_and_grace_window_decisions() {
        // Defer when either live comp or pending_ctx is present.
        assert!(!should_defer_null_focus(false, false));
        assert!(should_defer_null_focus(true, false));
        assert!(should_defer_null_focus(false, true));
        assert!(should_defer_null_focus(true, true));

        // Sequence 1: OnSetFocus(NULL) -> OnSetFocus(same_dim, same_ctx) within NULL_FOCUS_GRACE_MS -> PreserveComp.
        assert!(was_null_focus_deferred(Some(1000), 1002));
        assert_eq!(decide_null_focus_return(true, false, true), NullFocusReturnAction::PreserveComp);

        // Sequence 2: Exact grace boundary (inclusive) -> still PreserveComp (even if fast same-ctx key disarmed timer).
        assert!(was_null_focus_deferred(Some(1000), 1000 + u64::from(NULL_FOCUS_GRACE_MS)));
        assert_eq!(
            decide_null_focus_return(was_null_focus_deferred(Some(1000), 1002), false, true),
            NullFocusReturnAction::PreserveComp
        );

        // Sequence 3: After NULL_FOCUS_GRACE_MS expires (including low-priority WM_TIMER lag at +100 ms) -> EndComp.
        assert!(!was_null_focus_deferred(Some(1000), 1000 + u64::from(NULL_FOCUS_GRACE_MS) + 1));
        assert!(!was_null_focus_deferred(Some(1000), 1100));
        assert_eq!(
            decide_null_focus_return(
                was_null_focus_deferred(Some(1000), 1100),
                false,
                true,
            ),
            NullFocusReturnAction::EndComp
        );

        // Sequence 4: Different doc, different top ctx, or no prior NULL deferral (e.g. key on different ctx cleared since_ms) -> EndComp.
        assert!(!was_null_focus_deferred(None, 1002));
        assert_eq!(decide_null_focus_return(true, true, true), NullFocusReturnAction::EndComp);
        assert_eq!(decide_null_focus_return(true, false, false), NullFocusReturnAction::EndComp);
        assert_eq!(decide_null_focus_return(false, false, true), NullFocusReturnAction::EndComp);
    }

    /// Runs in a freshly spawned child process (triggered only when `SHANJIE_TEST_TLS_CHILD=1`)
    /// so sibling parallel tests (e.g. Windows `win_tests::layout_retry_*`) can never race on
    /// the process-wide monotonic `TIMER_TLS_TOUCHED` latch.
    #[test]
    fn timer_tls_touched_child() {
        if std::env::var_os("SHANJIE_TEST_TLS_CHILD").is_none() {
            return;
        }
        assert!(!attempted(), "TIMER_TLS_TOUCHED must start false in a fresh process");

        #[cfg(windows)]
        {
            let svc = ComObject::new(TextService::new());
            svc.poll_sync();
            svc.kill_present_timer();
            svc.kill_inertia_timer();
            svc.kill_layout_unadvise_timer();
            assert!(!svc.cancel_null_focus_timer());
            svc.deactivate().unwrap();
            assert!(
                !attempted(),
                "unarmed timer disarms and Deactivate() must leave tip::attempted() == false"
            );
        }

        mark_timer_tls_touched();
        assert!(attempted());
    }

    #[test]
    fn timer_tls_touched_latch_starts_false_and_flips_on_mark() {
        let exe = std::env::current_exe().expect("current_exe");
        let st = std::process::Command::new(exe)
            .args(["--exact", "tip::tests::timer_tls_touched_child", "--nocapture"])
            .env("SHANJIE_TEST_TLS_CHILD", "1")
            .status()
            .expect("spawn timer_tls_touched_child");
        assert!(st.success(), "timer_tls_touched_child failed with {st}");
    }

    #[test]
    fn bug4_post_enter_null_bounce_decisions() {
        // Excel commits cell on Enter -> `OnSetFocus(NULL, had_comp=0)` (does not defer)
        // -> `OnSetFocus(same_dim, switched_doc=0)` (does not restore OPENCLOSE) -> reaches
        // unconditional `sync_langbar_icon(true)` on `OnSetFocus(Some(d))`.
        // The COM-level `OnUpdate(TF_LBI_ICON | TF_LBI_TOOLTIP | TF_LBI_STATUS)` delivery on
        // unchanged `ascii` is verified behaviorally on Windows by
        // `langbar::win_tests::sync_state_force_notify_emits_icon_tooltip_and_status_on_unchanged_ascii`.
        assert!(!should_defer_null_focus(false, false));
        assert!(!should_restore_doc_openclose(false, false, false));
        assert_eq!(decide_null_focus_return(false, false, true), NullFocusReturnAction::EndComp);
    }

    #[test]
    fn closed_openclose_cjk_spacing_and_focus_doc_switch_gates() {
        // Idle + CjkSpacing + Han + strict alnum -> allowed even when OPENCLOSE == 0.
        assert!(closed_openclose_allows_cjk_spacing(false, false, false, true, true, true));
        // Composing, open candidate selection, or PendingKey -> never the spacing of idle English.
        assert!(!closed_openclose_allows_cjk_spacing(true, false, false, true, true, true));
        assert!(!closed_openclose_allows_cjk_spacing(false, true, false, true, true, true));
        assert!(!closed_openclose_allows_cjk_spacing(false, false, true, true, true, true));
        assert!(!closed_openclose_allows_cjk_spacing(false, false, false, false, true, true));
        assert!(!closed_openclose_allows_cjk_spacing(false, false, false, true, false, true));
        assert!(!closed_openclose_allows_cjk_spacing(false, false, false, true, true, false));

        // After OnUninitDocumentMgr clears last_focus_dim (None) -> treated as switched doc.
        assert!(focus_doc_switched(None, false));
        // Different tracked doc -> switched.
        assert!(focus_doc_switched(Some(false), false));
        // Same tracked doc but pdimprevfocus differs -> switched.
        assert!(focus_doc_switched(Some(true), true));
        // Same tracked doc and same/no prev -> NOT switched.
        assert!(!focus_doc_switched(Some(true), false));
    }

    struct MockToggleDocPort {
        keyboard_open: bool,
        in_ascii_dim: bool,
        has_comp: bool,
        sync_write_ok: bool,
        hints_shown: Vec<bool>,
        set_ascii_calls: Vec<bool>,
        toggle_shown_calls: u32,
        sync_icon_calls: u32,
        s0_release_calls: u32,
    }

    impl ToggleDocModePort for MockToggleDocPort {
        fn keyboard_open(&self) -> bool {
            self.keyboard_open
        }
        fn set_keyboard_open(&mut self, open: bool) {
            self.keyboard_open = open;
        }
        fn remove_ascii_dim(&mut self) -> bool {
            let had = self.in_ascii_dim;
            self.in_ascii_dim = false;
            had
        }
        fn add_ascii_dim(&mut self) {
            self.in_ascii_dim = true;
        }
        fn toggle_ascii_dim(&mut self) -> bool {
            self.in_ascii_dim = !self.in_ascii_dim;
            self.in_ascii_dim
        }
        fn has_comp(&self) -> bool {
            self.has_comp
        }
        fn release_s0_sel_if_open(&mut self) {
            self.s0_release_calls += 1;
        }
        fn sync_read_show_hint(&mut self, ascii: bool) {
            self.hints_shown.push(ascii);
        }
        fn sync_write_set_ascii(&mut self, new_on: bool) -> std::result::Result<(), ()> {
            self.set_ascii_calls.push(new_on);
            if self.sync_write_ok {
                Ok(())
            } else {
                Err(())
            }
        }
        fn on_toggle_shown(&mut self) {
            self.toggle_shown_calls += 1;
        }
        fn sync_langbar_icon(&mut self) {
            self.sync_icon_calls += 1;
        }
    }

    #[test]
    fn toggle_doc_english_mode_reopen_composing_sends_set_ascii_false_and_rolls_back_on_refusal() {
        // 1. REOPEN while idle (Ctrl+Space closed keyboard, OC=0, ad=0): reopens OC=1, shows 「中」.
        let mut p_idle = MockToggleDocPort {
            keyboard_open: false,
            in_ascii_dim: false,
            has_comp: false,
            sync_write_ok: true,
            hints_shown: Vec::new(),
            set_ascii_calls: Vec::new(),
            toggle_shown_calls: 0,
            sync_icon_calls: 0,
            s0_release_calls: 0,
        };
        run_toggle_doc_english_mode(&mut p_idle);
        assert!(p_idle.keyboard_open && !p_idle.in_ascii_dim);
        assert!(p_idle.set_ascii_calls.is_empty());
        assert_eq!(p_idle.s0_release_calls, 1, "REOPEN without comp releases any open S0 symbol menu with zero SYNC_WRITE");
        assert_eq!(p_idle.hints_shown, vec![false]);
        assert_eq!(p_idle.toggle_shown_calls, 1);
        assert_eq!(p_idle.sync_icon_calls, 1);

        // 2. REOPEN while composing (OC=0, ad=1, comp=true): clears ad, sets OC=1, sends T_SET_ASCII(false).
        let mut p_comp_ok = MockToggleDocPort {
            keyboard_open: false,
            in_ascii_dim: true,
            has_comp: true,
            sync_write_ok: true,
            hints_shown: Vec::new(),
            set_ascii_calls: Vec::new(),
            toggle_shown_calls: 0,
            sync_icon_calls: 0,
            s0_release_calls: 0,
        };
        run_toggle_doc_english_mode(&mut p_comp_ok);
        assert!(p_comp_ok.keyboard_open && !p_comp_ok.in_ascii_dim);
        assert_eq!(p_comp_ok.set_ascii_calls, vec![false]);
        assert_eq!(p_comp_ok.s0_release_calls, 0);
        assert_eq!(p_comp_ok.toggle_shown_calls, 1);
        assert_eq!(p_comp_ok.sync_icon_calls, 1);

        // 3. REOPEN while composing when SYNC_WRITE is refused: rolls back BOTH OC=0 AND had_ad=true!
        let mut p_comp_refused = MockToggleDocPort {
            keyboard_open: false,
            in_ascii_dim: true,
            has_comp: true,
            sync_write_ok: false,
            hints_shown: Vec::new(),
            set_ascii_calls: Vec::new(),
            toggle_shown_calls: 0,
            sync_icon_calls: 0,
            s0_release_calls: 0,
        };
        run_toggle_doc_english_mode(&mut p_comp_refused);
        assert!(!p_comp_refused.keyboard_open, "SYNC_WRITE refusal must roll back OPENCLOSE=0");
        assert!(p_comp_refused.in_ascii_dim, "SYNC_WRITE refusal must restore had_ad=true");
        assert_eq!(p_comp_refused.set_ascii_calls, vec![false]);
        assert_eq!(p_comp_refused.toggle_shown_calls, 0);
        assert_eq!(p_comp_refused.sync_icon_calls, 0);

        // 4. OPEN while composing when SYNC_WRITE is refused: reverts ascii_dims toggle.
        let mut p_open_refused = MockToggleDocPort {
            keyboard_open: true,
            in_ascii_dim: false,
            has_comp: true,
            sync_write_ok: false,
            hints_shown: Vec::new(),
            set_ascii_calls: Vec::new(),
            toggle_shown_calls: 0,
            sync_icon_calls: 0,
            s0_release_calls: 0,
        };
        run_toggle_doc_english_mode(&mut p_open_refused);
        assert!(p_open_refused.keyboard_open);
        assert!(!p_open_refused.in_ascii_dim, "OPEN SYNC_WRITE refusal must revert ascii_dims");
        assert_eq!(p_open_refused.set_ascii_calls, vec![true]);
        assert_eq!(p_open_refused.toggle_shown_calls, 0);
        assert_eq!(p_open_refused.sync_icon_calls, 0);

        // 5. S0 idle Chinese -> English via Shift / taskbar: releases any open S0 symbol menu with zero SYNC_WRITE,
        // then sets BOTH in_ascii_dim=true AND keyboard_open=false so a single Ctrl+Space flips 0 -> 1 natively.
        let mut p_idle_to_en = MockToggleDocPort {
            keyboard_open: true,
            in_ascii_dim: false,
            has_comp: false,
            sync_write_ok: true,
            hints_shown: Vec::new(),
            set_ascii_calls: Vec::new(),
            toggle_shown_calls: 0,
            sync_icon_calls: 0,
            s0_release_calls: 0,
        };
        run_toggle_doc_english_mode(&mut p_idle_to_en);
        assert!(!p_idle_to_en.keyboard_open, "S0 idle EN must close OPENCLOSE=0 for native Ctrl+Space parity");
        assert!(p_idle_to_en.in_ascii_dim);
        assert!(p_idle_to_en.set_ascii_calls.is_empty(), "S0 symbol menu teardown must use zero SYNC_WRITE");
        assert_eq!(p_idle_to_en.s0_release_calls, 1);
        assert_eq!(p_idle_to_en.hints_shown, vec![true]);
        assert_eq!(p_idle_to_en.toggle_shown_calls, 1);
        assert_eq!(p_idle_to_en.sync_icon_calls, 1);

        // 6. S2 composing Chinese -> English: keeps keyboard_open=true while composition stays open so TSF
        // continues delivering keys into the composition.
        let mut p_comp_to_en = MockToggleDocPort {
            keyboard_open: true,
            in_ascii_dim: false,
            has_comp: true,
            sync_write_ok: true,
            hints_shown: Vec::new(),
            set_ascii_calls: Vec::new(),
            toggle_shown_calls: 0,
            sync_icon_calls: 0,
            s0_release_calls: 0,
        };
        run_toggle_doc_english_mode(&mut p_comp_to_en);
        assert!(p_comp_to_en.keyboard_open, "mid-comp EN must keep OPENCLOSE=1 while composing");
        assert!(p_comp_to_en.in_ascii_dim);
        assert_eq!(p_comp_to_en.set_ascii_calls, vec![true]);
        assert_eq!(p_comp_to_en.s0_release_calls, 0);
        assert_eq!(p_comp_to_en.toggle_shown_calls, 1);
        assert_eq!(p_comp_to_en.sync_icon_calls, 1);
    }

    #[test]
    fn symbol_menu_s0_invisible_modal_and_pending_key_s0_guards() {
        // 1. SEC-SM-01 layer (a): apply_key_out_port releases host and clears sel_open/page_keys_open
        //    when !has_comp && candidate_selected >= 0 && capture returned RowAction::Hide (suppressed or failed).
        let make_meta = || PendingKeyMeta { vk: 0xC0, mods: 0, composing_before: false, is_shift_space: false, t_start_us: 100 };
        let mut port = MockTipPort::new(make_meta());
        port.has_comp = false;
        port.preedit.clear();
        port.suppress_capture = true;
        let mut sym_out = empty_out();
        sym_out.handled = true;
        sym_out.candidate_selected = 0;
        sym_out.candidate_vertical = 1;
        sym_out.candidate_total = 22;
        sym_out.candidates = vec!["⋯".encode_utf16().collect(), "※".encode_utf16().collect()];
        let applied = apply_key_out_port(&mut port, make_meta(), &sym_out, 200, timing::doc_apply_site::KEY_DOWN).unwrap();
        assert_eq!(port.release_calls, 1, "suppressed S0 symbol menu must call release_host immediately");
        assert!(!applied.sel_open && !applied.page_keys_open, "suppressed S0 symbol menu must clear sel_open and page_keys_open");
        assert!(matches!(applied.action, RowAction::Hide));

        // 2. SEC-SM-03(5): process_next_key_during_pending keeps S0 sel_after out of idle ASCII passthrough
        //    and forwards composing_or_sel_after == true to port.send_key.
        for ascii_mode in [false, true] {
            let mut p = MockTipPort::new(make_meta());
            p.has_comp = false;
            p.preedit.clear();
            p.answer(sym_out.clone());
            p.send_reply = Reply::Out(sym_out.clone());
            let outcome = process_next_key_during_pending(&mut p, 0x31 /* '1' */, Mods::default(), ascii_mode, 300);
            assert!(matches!(outcome, NextKeyOutcome::Applied { .. }), "ascii_mode={ascii_mode}: S0 sel_after must send K+1 to host");
            assert_eq!(p.sent_keys.len(), 1);
            assert!(p.sent_keys[0].1, "ascii_mode={ascii_mode}: port.send_key must receive composing_or_sel_after == true");
            assert!(p.inserted_ascii.is_empty(), "ascii_mode={ascii_mode}: must not take idle ASCII passthrough while S0 symbol menu is open");
        }
    }

    #[test]
    fn pending_key_row4_esc_zero_io_local_escape_clears_preedit_and_underline() {
        let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        assert!(process_pending_escape(&mut port));
        assert_eq!(port.escape_calls, 1);
        assert!(port.empty_escape_applied);
        assert!(!port.has_comp && port.preedit.is_empty());
        assert!(port.in_flight.is_empty());
        assert_eq!(port.kind_reset_calls, 1);
    }

    #[test]
    fn pending_key_row5_5s_expiry_calls_end_stale() {
        let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        port.connection_fails = true;
        assert!(matches!(process_pending_timer_reap(&mut port), TimerReapOutcome::Failed));
        assert_eq!(port.end_stale_calls, 1);
        assert!(!port.has_comp && port.preedit.is_empty());
        assert!(port.in_flight.is_empty());
    }

    impl FocusTransferPort for MockTipPort {
        fn clear_pending_ctx(&mut self) {
            self.in_flight.clear();
        }
        fn transfer_pending_to_late(&mut self) {
            self.transfer_late_calls += 1;
        }
        fn release_host(&mut self, ctx: u64) {
            self.release_calls += 1;
            self.released_ctxs.push(ctx);
        }
    }

    #[test]
    fn pending_key_row9_focus_transfer_moves_seq_to_late_and_clears_meta() {
        let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        process_focus_transfer(&mut port, Some(7));
        assert!(port.in_flight.is_empty());
        assert_eq!(port.transfer_late_calls, 1);
        assert_eq!(port.release_calls, 1);
        assert_eq!(port.released_ctxs, vec![7]);
    }

    struct MockCtrlASessionPort {
        events: Vec<&'static str>,
        has_open: bool,
        comp_ctx: Option<u64>,
        pending_ctx: Option<u64>,
        me: u64,
        last_preedit_cleared: bool,
        anchor_cleared: bool,
        layout_retry_cleared: bool,
        null_focus_cleared: bool,
        char_kind_reset: bool,
        pending_meta_cleared: bool,
        released_ctxs: Vec<u64>,
    }

    impl MockCtrlASessionPort {
        fn new(comp_ctx: Option<u64>, pending_ctx: Option<u64>, me: u64) -> Self {
            Self {
                events: Vec::new(),
                has_open: comp_ctx.is_some(),
                comp_ctx,
                pending_ctx,
                me,
                last_preedit_cleared: false,
                anchor_cleared: false,
                layout_retry_cleared: false,
                null_focus_cleared: false,
                char_kind_reset: false,
                pending_meta_cleared: false,
                released_ctxs: Vec::new(),
            }
        }
    }

    impl CtrlASessionPort for MockCtrlASessionPort {
        fn take_and_clear_state(&mut self) -> (bool, u64) {
            self.events.push("take_and_clear");
            let open = self.comp_ctx.take();
            let pending = self.pending_ctx.take();
            let release_ctx = open.or(pending).unwrap_or(self.me);
            self.null_focus_cleared = true;
            self.last_preedit_cleared = true;
            self.anchor_cleared = true;
            self.layout_retry_cleared = true;
            self.char_kind_reset = true;
            self.pending_meta_cleared = true;
            self.has_open = false;
            (open.is_some(), release_ctx)
        }
        fn end_stale_open(&mut self) {
            self.events.push("end_stale_open");
        }
        fn transfer_pending_to_late(&mut self) {
            self.events.push("transfer_pending_to_late");
        }
        fn release_host(&mut self, ctx: u64) {
            self.events.push("release_host");
            self.released_ctxs.push(ctx);
        }
    }

    #[derive(Default)]
    struct MockCtrlAOuterPort {
        events: Vec<&'static str>,
        escaped: u32,
        cleared_meta: u32,
        ended_own: u32,
        reset_kind: u32,
        synced_openclose: u32,
        refused_hrs: Vec<u64>,
        cand_closed: u32,
        poll_ended: u32,
        synced_layout: u32,
    }

    impl CtrlAOuterPort for MockCtrlAOuterPort {
        fn escape_pending_key(&mut self) {
            self.events.push("escape_pending_key");
            self.escaped += 1;
        }
        fn clear_pending_ctx(&mut self) {
            self.events.push("clear_pending_ctx");
            self.cleared_meta += 1;
        }
        fn end_own_composition(&mut self) {
            self.events.push("end_own_composition");
            self.ended_own += 1;
        }
        fn reset_last_char_kind(&mut self) {
            self.events.push("reset_last_char_kind");
            self.reset_kind += 1;
        }
        fn sync_openclose_if_idle_ascii(&mut self) {
            self.events.push("sync_openclose_if_idle_ascii");
            self.synced_openclose += 1;
        }
        fn record_session_refused(&mut self, hresult: u64) {
            self.events.push("record_session_refused");
            self.refused_hrs.push(hresult);
        }
        fn cand_closed(&mut self) {
            self.events.push("cand_closed");
            self.cand_closed += 1;
        }
        fn poll_ended(&mut self) {
            self.events.push("poll_ended");
            self.poll_ended += 1;
        }
        fn sync_layout_sink_for_comp(&mut self) {
            self.events.push("sync_layout_sink_for_comp");
            self.synced_layout += 1;
        }
    }

    #[test]
    fn decide_test_key_down_ctrl_a_eats_only_when_active_including_caps_on() {
        let plain = Mods::default();
        let ctrl_a = Mods { ctrl: true, ..plain };
        let caps_ctrl_a = Mods { ctrl: true, caps: true, ..plain };
        let ctrl_shift_a = Mods { ctrl: true, shift: true, ..plain };
        let alt_ctrl_a = Mods { ctrl: true, alt: true, ..plain };
        let win_ctrl_a = Mods { ctrl: true, win: true, ..plain };

        for scheme in [0u8, 1] {
            let cfg = Some(ClientConfig { key_scheme: scheme, ..ClientConfig::default() });
            // Idle: Ctrl+A and Caps+Ctrl+A pass through immediately without connecting.
            for m in [ctrl_a, caps_ctrl_a] {
                for full_width in [false, true] {
                    assert!(
                        decide_test_key_down(0x41, m, false, false, false, false, false, false, full_width, cfg, Some(scheme), None)
                            == TestKeyDecision::PassUpdateKind,
                        "idle scheme={scheme} fw={full_width} caps={}",
                        m.caps
                    );
                }
            }
            // Active (has_comp / window / has_pending_key): S3 (`window == true`) -> Eat;
            // S1/S2/pending (`window == false`) -> SettleCtrlAPass (regardless of Caps Lock, ascii_mode, or full_width).
            for (has_comp, window, has_pending) in [
                (true, false, false),
                (false, true, false),
                (false, false, true),
                (true, true, false),
                (false, true, true),
            ] {
                let expected = if window { TestKeyDecision::Eat } else { TestKeyDecision::SettleCtrlAPass };
                for ascii_mode in [false, true] {
                    for full_width in [false, true] {
                        for m in [ctrl_a, caps_ctrl_a] {
                            assert!(
                                decide_test_key_down(0x41, m, has_comp, window, false, has_pending, ascii_mode, false, full_width, cfg, Some(scheme), None)
                                    == expected,
                                "scheme={scheme} comp={has_comp} win={window} pending={has_pending} ascii={ascii_mode} fw={full_width} caps={}",
                                m.caps
                            );
                        }
                    }
                }
            }
            // Non-Ctrl+A variants (Alt/Win/Shift) are unaffected by the Ctrl+A rule.
            assert!(
                decide_test_key_down(0x41, alt_ctrl_a, true, false, false, false, false, false, false, cfg, Some(scheme), None)
                    == TestKeyDecision::PassKeepKind
            );
            assert!(
                decide_test_key_down(0x41, win_ctrl_a, true, false, false, false, false, false, false, cfg, Some(scheme), None)
                    == TestKeyDecision::PassKeepKind
            );
            // The core lets Ctrl+Shift+A go (rule 1), and so does the test: claimed here, an IMM32 host would lose it.
            assert!(
                decide_test_key_down(0x41, ctrl_shift_a, true, false, false, false, false, false, false, cfg, Some(scheme), None)
                    == TestKeyDecision::PassKeepKind
            );
        }

        // A closed keyboard passes keys on by itself only with nothing going on; Ctrl+A and every other key take the ordinary way otherwise.
        assert!(closed_keyboard_is_idle(false, false, false));
        for (comp, sel, pending) in [(true, false, false), (false, true, false), (false, false, true), (true, true, true)] {
            assert!(!closed_keyboard_is_idle(comp, sel, pending));
        }
    }

    /// Ctrl+C, Ctrl+X, Ctrl+V and Ctrl+Z with something composed, a window open or a key in flight, and the other chords, in every mode.
    #[test]
    fn ctrl_chords_settle_first_or_go_to_the_app() {
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        for scheme in [0u8, 1] {
            let cfg = Some(ClientConfig { key_scheme: scheme, ..ClientConfig::default() });
            let decide = |vk, m, comp, window, pending, ascii| decide_test_key_down(vk, m, comp, window, false, pending, ascii, false, false, cfg, Some(scheme), None);
            for caps in [false, true] {
                let m = Mods { caps, ..ctrl };
                for ascii in [false, true] {
                    for vk in [0x43, 0x56, 0x58, 0x5A] {
                        assert!(decide(vk, m, false, false, false, ascii) == TestKeyDecision::PassUpdateKind, "idle: the app's own");
                    }
                    for (comp, window, pending) in [(true, false, false), (true, true, false), (false, true, false), (true, false, true), (false, false, true)] {
                        let what = format!("scheme {scheme} caps {caps} ascii {ascii} comp {comp} window {window} pending {pending}");
                        for vk in [0x43, 0x56, 0x58] {
                            assert!(decide(vk, m, comp, window, pending, ascii) == TestKeyDecision::SettleClipboardPass, "{what}: vk {vk:#x}");
                        }
                        assert!(decide(0x5A, m, comp, window, pending, ascii) == TestKeyDecision::Eat, "{what}: Ctrl+Z is never the app's");
                    }
                }
            }
            for ascii in [false, true] {
                // Chords nobody here acts on: the app's, but behind the keys in flight.
                for (vk, m) in [(0x42, ctrl), (0x53, ctrl), (0x0D, ctrl), (0x08, ctrl), (0x25, ctrl), (0x56, Mods { shift: true, ..ctrl }), (0x5A, Mods { shift: true, ..ctrl })] {
                    assert!(decide(vk, m, true, false, false, ascii) == TestKeyDecision::PassKeepKind, "scheme {scheme} ascii {ascii} vk {vk:#x}");
                    assert!(decide(vk, m, true, true, false, ascii) == TestKeyDecision::PassKeepKind, "scheme {scheme} ascii {ascii} vk {vk:#x}, window");
                    assert!(decide(vk, m, true, false, true, ascii) == TestKeyDecision::Eat, "scheme {scheme} ascii {ascii} vk {vk:#x}, in flight");
                }
                // Caps Lock makes them no less the app's, nor do the keys the core has no name for: all of them behind the keys in flight, none of them else.
                let caps = Mods { caps: true, ..ctrl };
                let unnamed = [0x2D, 0x21, 0x22, 0x74, 0x70, 0x87, 0x60, 0x6B, 0x0C];
                for (vk, m) in [0x53, 0x42, 0x0D].map(|vk| (vk, caps)).into_iter().chain(unnamed.into_iter().flat_map(|vk| [(vk, ctrl), (vk, caps), (vk, Mods { shift: true, ..ctrl })])) {
                    for comp in [false, true] {
                        for window in [false, true] {
                            assert!(decide(vk, m, comp, window, true, ascii) == TestKeyDecision::Eat, "scheme {scheme} ascii {ascii} vk {vk:#x}, in flight");
                        }
                    }
                    assert!(decide(vk, m, true, false, false, ascii) == TestKeyDecision::PassKeepKind, "scheme {scheme} ascii {ascii} vk {vk:#x}");
                }
                // The modifiers themselves, AltGr (Ctrl+Alt), Win and the plain key do not wait.
                for vk in [0x10, 0x11, 0x12, 0x14, 0x5B, 0x5C, 0x90, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
                    for shift in [false, true] {
                        assert!(decide(vk, Mods { shift, ..ctrl }, true, false, true, ascii) != TestKeyDecision::Eat, "vk {vk:#x}");
                    }
                }
                for m in [Mods { alt: true, ..ctrl }, Mods { win: true, ..ctrl }, Mods::default()] {
                    assert!(decide(0x74, m, true, false, true, ascii) != TestKeyDecision::Eat);
                }
                // The system's own switch is never claimed.
                for (comp, pending) in [(false, false), (true, false), (true, true), (false, true)] {
                    assert!(!matches!(decide(0x20, ctrl, comp, false, pending, ascii), TestKeyDecision::Eat | TestKeyDecision::SettleClipboardPass), "Ctrl+Space");
                }
            }
        }
    }

    /// The settings change from the Microsoft habit to the other one, or back, while a candidate window is open. The core goes on with the window's, and so does
    /// the decision: `Ctrl+,` is a mark exactly where it was one before. Where it is not known which of the two the core goes by, both count.
    #[test]
    fn ctrl_marks_go_by_the_scheme_of_the_open_window() {
        use keys::WindowScheme::{Known, Unknown};
        const COMMA: u32 = 0xBC;
        const BACKSLASH: u32 = 0xDC;
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        // The settings of now are number 2. What becomes of `Ctrl+,` and `Ctrl+\`.
        let decide = |window, upright, layout, now: u8, opened| {
            let cfg = ClientConfig { config_gen: 2, key_scheme: now, layout, ctrl_punct_mode: 0, ..ClientConfig::default() };
            [COMMA, BACKSLASH].map(|vk| decide_test_key_down(vk, ctrl, true, window, upright, false, false, false, false, Some(cfg), Some(now), opened) == TestKeyDecision::Eat)
        };
        let of = |scheme: u8| [scheme == 1, scheme == 0];
        for now in [0, 1] {
            let before = Some(Known { scheme: 1 - now, config_gen: 1 });
            for layout in 0..=3 {
                for upright in [false, true] {
                    let exact = upright && layout <= 1;
                    assert_eq!(decide(true, upright, layout, now, before), if exact { of(1 - now) } else { [true, true] }, "layout {layout} upright {upright}");
                    // Opened under the same scheme, but the settings changed since, perhaps twice.
                    let twice = Some(Known { scheme: now, config_gen: 1 });
                    assert_eq!(decide(true, upright, layout, now, twice), if exact { of(now) } else { [true, true] }, "layout {layout} upright {upright}");
                    assert_eq!(decide(true, upright, layout, now, Some(Unknown)), [true, true]);
                    // The same settings, or no window: as they say.
                    assert_eq!(decide(true, upright, layout, now, Some(Known { scheme: now, config_gen: 2 })), of(now));
                    assert_eq!(decide(true, upright, layout, now, None), of(now));
                    assert_eq!(decide(false, false, layout, now, before), of(now));
                }
            }
            let cfg = ClientConfig { config_gen: 2, key_scheme: now, ..ClientConfig::default() };
            assert!(decide_test_key_down(0x42, ctrl, true, true, true, false, false, false, false, Some(cfg), Some(now), Some(Unknown)) == TestKeyDecision::PassKeepKind, "Ctrl+B is nobody's");
        }
    }

    /// Issue #693 and the pause: in English with something composed or in flight, no key that gives text goes to the app, Caps Lock or not.
    #[test]
    fn english_keys_never_pass_an_open_composition() {
        for scheme in [0u8, 1] {
            let cfg = Some(ClientConfig { key_scheme: scheme, ..ClientConfig::default() });
            for caps in [false, true] {
                for shift in [false, true] {
                    let m = Mods { caps, shift, ..Mods::default() };
                    for (comp, pending) in [(true, false), (true, true), (false, true)] {
                        for vk in (0x30..=0x39).chain(0x41..=0x5A).chain([0x20, 0xBA, 0xBC, 0xBE, 0xBF, 0xC0, 0xDE]) {
                            assert!(
                                decide_test_key_down(vk, m, comp, false, false, pending, true, false, false, cfg, Some(scheme), None) == TestKeyDecision::Eat,
                                "scheme {scheme} caps {caps} shift {shift} comp {comp} pending {pending} vk {vk:#x}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn ctrl_a_s1_s2_ends_comp_clears_state_releases_and_passes_through() {
        let mut session = MockCtrlASessionPort::new(Some(0x1111), None, 0x9999);
        let res = process_ctrl_a_session(&mut session, false);
        assert_eq!(
            res,
            CtrlASessionOutcome { released_ctx: 0x1111, ended_open: true, transferred_pending: false }
        );
        assert_eq!(session.events, vec!["take_and_clear", "end_stale_open", "release_host"]);
        assert_eq!(session.released_ctxs, vec![0x1111]);
        assert!(session.comp_ctx.is_none());
        assert!(session.null_focus_cleared);
        assert!(session.last_preedit_cleared);
        assert!(session.anchor_cleared);
        assert!(session.layout_retry_cleared);
        assert!(session.char_kind_reset);
        assert!(session.pending_meta_cleared);

        let mut outer = MockCtrlAOuterPort::default();
        let eaten = finish_ctrl_a(&mut outer, false, false, None);
        assert!(!eaten, "Primary S1/S2 must pass Ctrl+A through after ending composition");
        assert_eq!(
            outer.events,
            vec!["cand_closed", "poll_ended", "sync_layout_sink_for_comp", "sync_openclose_if_idle_ascii"]
        );
    }

    #[test]
    fn ctrl_a_s3_sel_open_eats_without_depending_on_page_keys_open() {
        // Horizontal candidate window or entered prediction row: `sel_open == true` while `page_keys_open == false`.
        let page_keys_open = false;
        let sel_open = true;
        let cfg = Some(ClientConfig { key_scheme: 1, ..ClientConfig::default() });
        assert!(
            decide_test_key_down(0x41, Mods { ctrl: true, ..Mods::default() }, true, sel_open, page_keys_open, false, false, false, false, cfg, Some(1), None)
                == TestKeyDecision::Eat
        );

        let mut session = MockCtrlASessionPort::new(Some(0x2222), None, 0x9999);
        let res = process_ctrl_a_session(&mut session, false);
        assert_eq!(res.released_ctx, 0x2222);
        assert!(res.ended_open);
        assert!(!res.transferred_pending);
        assert_eq!(session.events, vec!["take_and_clear", "end_stale_open", "release_host"]);

        let mut outer = MockCtrlAOuterPort::default();
        let eaten = finish_ctrl_a(&mut outer, false, sel_open, None);
        assert!(eaten, "S3 must eat Ctrl+A whenever sel_open is true, even if page_keys_open is false");
        assert_eq!(outer.cand_closed, 1);
        assert_eq!(outer.poll_ended, 1);
        assert_eq!(outer.synced_layout, 1);
        assert_eq!(outer.synced_openclose, 1);
    }

    #[test]
    fn ctrl_a_pending_key_idle_first_key_transfers_to_late_and_releases_pending_ctx() {
        let mut session = MockCtrlASessionPort::new(None, Some(0x3333), 0x9999);
        let res = process_ctrl_a_session(&mut session, true);
        assert_eq!(
            res,
            CtrlASessionOutcome { released_ctx: 0x3333, ended_open: false, transferred_pending: true }
        );
        assert_eq!(session.events, vec!["take_and_clear", "transfer_pending_to_late", "release_host"]);
        assert_eq!(session.released_ctxs, vec![0x3333]);
        assert!(session.pending_ctx.is_none());
        assert!(session.pending_meta_cleared);

        let mut outer = MockCtrlAOuterPort::default();
        assert!(!finish_ctrl_a(&mut outer, true, false, None));

        // When no open comp and no pending_ctx exist (e.g. sel_open only), release falls back to `me`.
        let mut fallback = MockCtrlASessionPort::new(None, None, 0x4444);
        let res_fb = process_ctrl_a_session(&mut fallback, true);
        assert_eq!(res_fb.released_ctx, 0x4444);
        assert!(res_fb.transferred_pending);

        // Pending + sel_open stays eaten (S3).
        let mut outer_s3 = MockCtrlAOuterPort::default();
        assert!(finish_ctrl_a(&mut outer_s3, true, true, None));
    }

    #[test]
    fn ctrl_a_sync_write_refused_falls_back_and_passes_through() {
        let mut outer_no_pending = MockCtrlAOuterPort::default();
        assert!(!finish_ctrl_a(&mut outer_no_pending, false, true, Some(0x8000_4005)));
        assert_eq!(
            outer_no_pending.events,
            vec!["end_own_composition", "reset_last_char_kind", "sync_openclose_if_idle_ascii", "record_session_refused"]
        );
        assert_eq!(outer_no_pending.escaped, 0);
        assert_eq!(outer_no_pending.refused_hrs, vec![0x8000_4005]);

        let mut outer_pending = MockCtrlAOuterPort::default();
        assert!(!finish_ctrl_a(&mut outer_pending, true, false, Some(0x8000_4005)));
        assert_eq!(
            outer_pending.events,
            vec![
                "escape_pending_key",
                "clear_pending_ctx",
                "end_own_composition",
                "reset_last_char_kind",
                "sync_openclose_if_idle_ascii",
                "record_session_refused"
            ]
        );
        assert_eq!(outer_pending.escaped, 1);
        assert_eq!(outer_pending.cleared_meta, 1);
        assert_eq!(outer_pending.refused_hrs, vec![0x8000_4005]);
    }

    #[test]
    fn test_key_down_decision_eats_space_backspace_enter_and_zhuyin_during_idle_pending_key() {
        let plain = Mods::default();
        let ms_cfg = Some(ClientConfig { key_scheme: 1, ..ClientConfig::default() });

        // Baseline idle (no PendingKey): Space/Backspace/Enter pass through; 's' needs ready() check.
        assert!(matches!(
            decide_test_key_down(0x20, plain, false, false, false, false, false, false, false, ms_cfg, None, None),
            TestKeyDecision::PassUpdateKind
        ));
        assert!(matches!(
            decide_test_key_down(0x08, plain, false, false, false, false, false, false, false, ms_cfg, None, None),
            TestKeyDecision::PassUpdateKind
        ));
        assert!(matches!(
            decide_test_key_down(0x0D, plain, false, false, false, false, false, false, false, ms_cfg, None, None),
            TestKeyDecision::PassUpdateKind
        ));
        assert!(matches!(
            decide_test_key_down(0x53 /* 's' */, plain, false, false, false, false, false, false, false, ms_cfg, None, None),
            TestKeyDecision::NeedReadyCheck
        ));

        // Idle PendingKey (has_comp=false, window=false, has_pending_key=true):
        // Space (1st tone), Backspace, Enter, arrows, Esc, Zhuyin keys, and PageUp/Down are ALL eaten immediately without NeedReadyCheck.
        for vk in [0x20u32, 0x08, 0x0D, 0x25, 0x27, 0x1B, 0x53, 0x55, 0x33, 0x21, 0x22] {
            assert!(
                matches!(
                    decide_test_key_down(vk, plain, false, false, false, true, false, false, false, ms_cfg, None, None),
                    TestKeyDecision::Eat
                ),
                "vk {vk:#x} must be eaten during idle PendingKey without calling client::ready()"
            );
        }
        // Even if ascii_mode is toggled, active PendingKey stays Eat (Wait/reap handles K+1 safely).
        assert!(matches!(
            decide_test_key_down(0x20, plain, false, false, false, true, true, false, false, ms_cfg, None, None),
            TestKeyDecision::Eat
        ));
        // CapsLock, Alt/Win shortcuts, and unmapped keys (F1) still pass through without clobbering last_char_kind.
        assert!(matches!(
            decide_test_key_down(0x41, Mods { caps: true, ..plain }, false, false, false, true, false, false, false, ms_cfg, None, None),
            TestKeyDecision::PassKeepKind
        ));
        assert!(matches!(
            decide_test_key_down(0x41, Mods { alt: true, ..plain }, false, false, false, true, false, false, false, ms_cfg, None, None),
            TestKeyDecision::PassKeepKind
        ));
        assert!(matches!(
            decide_test_key_down(0x70, plain, false, false, false, true, false, false, false, ms_cfg, None, None),
            TestKeyDecision::PassKeepKind
        ));
    }

    #[test]
    fn caps_on_scheme_1_test_key_down_decides_like_caps_off() {
        // WIN-CAPS-SHIFT-1 §3: scheme 1 Chinese mode clears Caps before map_key/may_eat so decisions match Caps off.
        let plain = Mods::default();
        let caps = Mods { caps: true, ..plain };
        let ms_cfg = Some(ClientConfig { key_scheme: 1, ..ClientConfig::default() });
        let d = |vk, m, has_comp, window, pending, live, scheme| decide_test_key_down(vk, m, has_comp, window, false, pending, false, false, false, live, scheme, None);
        // Zhuyin keys: same decision as Caps off (idle -> NeedReadyCheck; composing -> Eat).
        for vk in [0x41u32, 0x31, 0xBC, 0xBE, 0xBF, 0xBD, 0xBA] {
            assert!(d(vk, caps, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::NeedReadyCheck, "idle vk {vk:#x}");
            assert!(d(vk, plain, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::NeedReadyCheck, "idle Caps off vk {vk:#x}");
            assert!(d(vk, caps, true, false, false, None, Some(1)) == TestKeyDecision::Eat, "composing vk {vk:#x}");
        }
        // Shift+symbol and plain Space while idle in scheme 1 half-width: refused (passed straight through to Windows).
        for (vk, m) in [(0x31, Mods { shift: true, ..caps }), (0xBC, Mods { shift: true, ..caps }), (0x20, caps)] {
            assert!(d(vk, m, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::PassUpdateKind, "idle passthrough vk {vk:#x}");
            assert!(d(vk, Mods { caps: false, ..m }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::PassUpdateKind, "idle Caps off vk {vk:#x}");
        }
        // Shift+Space in scheme 1 layout <= 1 toggles full-width (Caps cleared by route_caps -> NeedReadyCheck).
        assert!(d(0x20, Mods { shift: true, ..caps }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::NeedReadyCheck);
        assert!(d(0x20, Mods { shift: true, ..plain }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::NeedReadyCheck);
        // Shift+A while idle (A1): Caps kept, refused with mixed English on or off, so Windows types `a` as Microsoft Bopomofo does.
        let no_en = Some(ClientConfig { key_scheme: 1, english: false, ..ClientConfig::default() });
        assert!(d(0x41, Mods { shift: true, ..caps }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::PassUpdateKind);
        assert!(d(0x41, Mods { shift: true, ..caps }, false, false, false, no_en, Some(1)) == TestKeyDecision::PassUpdateKind);
        // No live connection (a thread that never connected, or the pipe idle-closed with a possibly stale scheme): a Caps-on key that
        // any layout in scheme 1 would eat connects first (NeedReadyCheck); `eat_after_ready` settles it under the live scheme.
        // Includes Eten `'` (0xDE, ㄘ) and `=` (0xBB, ㄦ), plus standard Zhuyin. Shift+A passes through cold too (A1).
        for scheme in [None, Some(0u8), Some(1)] {
            assert!(d(0x41, Mods { shift: true, ..caps }, false, false, false, None, scheme) == TestKeyDecision::PassUpdateKind, "cold Shift+A scheme {scheme:?}");
            for (vk, m) in [(0x48, caps), (0x41, caps), (0x31, caps), (0xDE, caps), (0xBB, caps)] {
                assert!(d(vk, m, false, false, false, None, scheme) == TestKeyDecision::NeedReadyCheck, "cold scheme {scheme:?} vk {vk:#x}");
            }
            // Idle Space passes through in both schemes without triggering `client::ready()`, while Shift+, connects because scheme 0 eats it.
            assert!(d(0x20, caps, false, false, false, None, scheme) == TestKeyDecision::PassUpdateKind, "cold passthrough scheme {scheme:?} Space");
            assert!(d(0xBC, Mods { shift: true, ..caps }, false, false, false, None, scheme) == TestKeyDecision::NeedReadyCheck, "cold Shift+, scheme {scheme:?}");
        }
        // Composing Shift+A with Caps on under scheme 1 layout <= 1: eaten (core rule 2n emits lowercase `a`).
        assert!(d(0x41, Mods { shift: true, ..caps }, true, false, false, no_en, Some(1)) == TestKeyDecision::Eat);
        // A window or a pending key under scheme 1 layout <= 1: Shift+A with Caps on is eaten.
        assert!(d(0x41, Mods { shift: true, ..caps }, false, true, false, None, Some(1)) == d(0x41, Mods { shift: true, ..plain }, false, true, false, None, Some(1)));
        assert!(d(0x41, Mods { shift: true, ..caps }, false, false, true, None, Some(1)) == d(0x41, Mods { shift: true, ..plain }, false, false, true, None, Some(1)));
        // Live connection with scheme 0 while idle: goes through NeedReadyCheck for Caps keys that scheme 1 would eat (so a
        // restarted host now on scheme 1 is discovered via `client::ready()` and `eat_after_ready` settles scheme 0 vs 1).
        let s0_cfg = Some(ClientConfig { key_scheme: 0, ..ClientConfig::default() });
        assert!(d(0x41, caps, false, false, false, s0_cfg, Some(0)) == TestKeyDecision::NeedReadyCheck, "scheme 0 idle Zhuyin key");
        // Shift+A is refused in both schemes while idle, so it does not need the check.
        assert!(d(0x41, Mods { shift: true, ..caps }, false, false, false, s0_cfg, Some(0)) == TestKeyDecision::PassUpdateKind);
        // In scheme 0 with a live connection, an idle Ctrl+Caps key still passes through.
        assert!(d(0x41, Mods { ctrl: true, ..caps }, false, false, false, s0_cfg, Some(0)) == TestKeyDecision::PassUpdateKind);
        // English mode: passes through (including Ctrl+, with Caps on).
        assert!(decide_test_key_down(0x41, Mods { shift: true, ..caps }, false, false, false, false, true, false, false, ms_cfg, Some(1), None) == TestKeyDecision::PassUpdateKind);
        assert!(decide_test_key_down(0xBC, Mods { ctrl: true, ..caps }, false, false, false, false, true, false, false, ms_cfg, Some(1), None) == TestKeyDecision::PassUpdateKind);
        // Issue #677: Ctrl+Caps+, and Ctrl+Shift+Caps+1 route to MS Ctrl punctuation under scheme 1 Chinese mode
        // (both live, cold-start, and composing), while respecting `ctrl_punct_mode == 2` and keeping Ctrl+C /
        // Ctrl+Shift+, untouched.
        let ms_no_cp = Some(ClientConfig { key_scheme: 1, ctrl_punct_mode: 2, ..ClientConfig::default() });
        assert!(d(0xBC, Mods { ctrl: true, ..caps }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::NeedReadyCheck);
        assert!(d(0x31, Mods { ctrl: true, shift: true, ..caps }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::NeedReadyCheck);
        assert!(d(0xBC, Mods { ctrl: true, ..caps }, true, false, false, ms_cfg, Some(1)) == TestKeyDecision::Eat);
        assert!(d(0xBC, Mods { ctrl: true, ..caps }, false, false, false, None, None) == TestKeyDecision::NeedReadyCheck);
        assert!(d(0xBC, Mods { ctrl: true, ..caps }, false, false, false, s0_cfg, Some(0)) == TestKeyDecision::NeedReadyCheck);
        assert!(d(0xBC, Mods { ctrl: true, ..caps }, false, false, false, ms_no_cp, Some(1)) == TestKeyDecision::PassUpdateKind);
        assert!(d(0x43, Mods { ctrl: true, ..caps }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::PassUpdateKind);
        assert!(d(0xBC, Mods { ctrl: true, shift: true, ..caps }, false, false, false, ms_cfg, Some(1)) == TestKeyDecision::PassUpdateKind);
    }

    #[test]
    fn eat_after_ready_routes_again_under_the_live_scheme() {
        let caps = Mods { caps: true, ..Mods::default() };
        let s1 = ClientConfig { key_scheme: 1, ..ClientConfig::default() };
        let s0 = ClientConfig { key_scheme: 0, ..ClientConfig::default() };
        // Zhuyin key with Caps on: eaten under scheme 1 (Caps cleared), refused under scheme 0 (rule 1), whatever scheme decided first.
        assert!(eat_after_ready(0x41, caps, &s1, false, false, false));
        assert!(!eat_after_ready(0x41, caps, &s0, false, false, false));
        // Issue #677: Ctrl+Caps+, and Ctrl+Shift+Caps+1 eaten under scheme 1 Chinese mode (unless ctrl_punct_mode == 2),
        // refused under scheme 0 or English mode; Ctrl+Caps+C always refused.
        let s1_off = ClientConfig { ctrl_punct_mode: 2, ..s1 };
        let s0_on = ClientConfig { ctrl_punct_mode: 1, ..s0 };
        for (vk, m) in [
            (0xBCu32, Mods { ctrl: true, ..caps }),
            (0x31, Mods { ctrl: true, shift: true, ..caps }),
        ] {
            assert!(eat_after_ready(vk, m, &s1, false, false, false), "s1 eats vk {vk:#x}");
            assert!(!eat_after_ready(vk, m, &s1_off, false, false, false), "s1 off refuses vk {vk:#x}");
            assert!(!eat_after_ready(vk, m, &s1, true, false, false), "English mode refuses vk {vk:#x}");
            assert!(!eat_after_ready(vk, m, &s0, false, false, false), "s0 refuses vk {vk:#x}");
            assert!(!eat_after_ready(vk, m, &s0_on, false, false, false), "s0 ctrl_punct_mode=1 Caps refuses vk {vk:#x}");
        }
        assert!(!eat_after_ready(0x43, Mods { ctrl: true, ..caps }, &s1, false, false, false));
        // Shift+A (A1): refused under scheme 1 with english on or off, and under scheme 0.
        assert!(!eat_after_ready(0x41, Mods { shift: true, ..caps }, &s1, false, false, false));
        assert!(!eat_after_ready(0x41, Mods { shift: true, ..caps }, &ClientConfig { english: false, ..s1 }, false, false, false));
        assert!(!eat_after_ready(0x41, Mods { shift: true, ..caps }, &s0, false, false, false));
        // Idle Space / Shift+, remain passed through in half-width, while full-width eats them under scheme 1 layout <= 1.
        assert!(!eat_after_ready(0x20, caps, &s1, false, false, false));
        assert!(eat_after_ready(0x20, caps, &s1, false, false, true));
        assert!(!eat_after_ready(0xBC, Mods { shift: true, ..caps }, &s1, false, false, false));
        assert!(eat_after_ready(0xBC, Mods { shift: true, ..caps }, &s1, false, false, true));
        // Shift+Space eaten under scheme 1 layout <= 1, refused under scheme 0 or layout 2/3.
        let shift = Mods { shift: true, ..Mods::default() };
        assert!(eat_after_ready(0x20, shift, &s1, false, false, false));
        assert!(!eat_after_ready(0x20, shift, &s0, false, false, false));
        assert!(!eat_after_ready(0x20, shift, &ClientConfig { layout: 2, ..s1 }, false, false, false));
        // Caps off: the plain may_eat answer in both schemes.
        assert!(eat_after_ready(0x41, Mods::default(), &s1, false, false, false));
        assert!(eat_after_ready(0x41, Mods::default(), &s0, false, false, false));
    }

    #[test]
    fn key_down_connects_first_only_for_a_core_key_without_a_live_scheme_1() {
        let caps = Mods { caps: true, ..Mods::default() };
        let s1 = ClientConfig { key_scheme: 1, ..ClientConfig::default() };
        let s0 = ClientConfig { key_scheme: 0, ..ClientConfig::default() };
        let f = |vk, m, idle, ascii, live| key_down_needs_ready(vk, m, idle, ascii, live, false);
        // Cold thread, or a cached scheme from before an idle close: a Zhuyin key connects first.
        assert!(f(0x41, caps, true, false, None));
        // Live scheme 0 may be stale relative to a scheme-1 decision: connect (a cheap peek on a live pipe), as OnTestKeyDown does.
        assert!(f(0x41, caps, true, false, Some(s0)));
        // Live scheme 1 already routes correctly.
        assert!(!f(0x41, caps, true, false, Some(s1)));
        // Keys the core never takes do not wake the host: F1, idle Space, Shift+letter, non-punct Ctrl+C.
        assert!(!f(0x70, caps, true, false, None));
        assert!(!f(0x20, caps, true, false, None));
        assert!(!f(0x41, Mods { shift: true, ..caps }, true, false, None));
        assert!(!f(0x43, Mods { ctrl: true, ..caps }, true, false, None));
        // Issue #677: MS Ctrl / Ctrl+Shift punctuation keys connect first on cold thread / stale scheme 0.
        assert!(f(0xBC, Mods { ctrl: true, ..caps }, true, false, None));
        assert!(f(0x31, Mods { ctrl: true, shift: true, ..caps }, true, false, None));
        assert!(f(0xBC, Mods { ctrl: true, ..caps }, true, false, Some(s0)));
        assert!(!f(0xBC, Mods { ctrl: true, ..caps }, true, false, Some(s1)));
        assert!(!f(0xBC, Mods { ctrl: true, ..caps }, true, true, None));
        // Caps off, English mode, or not idle: no connect here.
        assert!(!f(0x41, Mods::default(), true, false, None));
        assert!(!f(0x41, caps, true, true, None));
        assert!(!f(0x41, caps, false, false, None));
    }

    #[test]
    fn caps_on_scheme_1_pending_next_key_sends_and_inserts_like_caps_off() {
        let run = |vk: u32, mods: Mods, handled: bool| {
            let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
            port.key_scheme = Some(1);
            port.in_flight.clear();
            let mut reply = out_with("ㄇ", "", -1, 0, vec![]);
            if !handled {
                reply = out_with("", "他", -1, 0, vec![]);
                reply.handled = false;
            }
            port.send_reply = Reply::Out(reply);
            let _ = process_next_key_during_pending(&mut port, vk, mods, false, 2_000);
            let sent: Vec<(u32, u32, u32)> = port.sent_keys.iter().map(|(k, ..)| (k.kind, k.ch, k.modifiers)).collect();
            (sent, port.inserted_ascii.clone())
        };
        let plain = Mods::default();
        // A Zhuyin key: same key to the core as with Caps off (no MOD_CAPS), nothing inserted.
        let off = run(0x41, plain, true);
        assert_eq!(run(0x41, Mods { caps: true, ..plain }, true), off);
        assert_eq!(off.0.len(), 1);
        assert_eq!(off.0[0].2 & keys::MOD_CAPS, 0);
        // Shift+A while composing with English off: Caps off sends MOD_SHIFT (inserts `A`);
        // WIN-S1-FW-CAPSHIFT-1: Caps on preserves MOD_CAPS so core emits lowercase and Rule 21 inserts `a`.
        let shift = Mods { shift: true, ..plain };
        let off = run(0x41, shift, false);
        assert_eq!(off.0, vec![(1, b'a' as u32, keys::MOD_SHIFT)]);
        assert_eq!(off.1, vec!['A']);
        let on = run(0x41, Mods { caps: true, ..shift }, false);
        assert_eq!(on.0, vec![(1, b'a' as u32, keys::MOD_SHIFT | keys::MOD_CAPS)]);
        assert_eq!(on.1, vec!['a']);

        // If `reap_pending_key` refreshes `key_scheme` from scheme 1 to scheme 0, K+1 routes under live scheme 0 (keeps MOD_CAPS).
        let mut port = MockTipPort::new(PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        port.key_scheme = Some(1);
        port.key_scheme_after_reap = Some(Some(0));
        port.answer(out_with("ㄇ", "", -1, 0, vec![]));
        let mut reply_k1 = out_with("ㄇ", "", -1, 0, vec![]);
        reply_k1.handled = false;
        port.send_reply = Reply::Out(reply_k1);
        let _ = process_next_key_during_pending(&mut port, 0x41, Mods { caps: true, ..plain }, false, 2_000);
        assert_eq!(port.sent_keys.len(), 1);
        assert_ne!(port.sent_keys[0].0.modifiers & keys::MOD_CAPS, 0);
    }

    #[test]
    fn idle_pending_key_next_key_reap_opens_comp_and_sends_space_or_backspace() {
        // First key 's' (0x53) entered idle PendingKey (has_comp = false), followed by Space (0x20, 1st tone).
        let mut port = MockTipPort::idle(PendingKeyMeta {
            vk: 0x53,
            mods: 0,
            composing_before: true,
            is_shift_space: false,
            t_start_us: 1_000_000,
        });
        port.answer(out_with("ㄋ", "", -1, 0, vec![]));
        port.send_reply = Reply::Out(out_with("呢", "", -1, 0, vec![]));

        let res = process_next_key_during_pending(&mut port, 0x20, Mods::default(), false, 1_800_000);
        assert!(matches!(res, NextKeyOutcome::Applied { ref applied, emit_ev_key: true } if applied.eaten));
        assert_eq!(port.sent_keys.len(), 1);
        assert_eq!(port.sent_keys[0].0.kind, 2, "Space mapped to KIND_SPACE (2)");
        assert!(port.sent_keys[0].1, "composing_after == true because Out(N) opened composition");
        assert!(port.has_comp);
        assert_eq!(port.preedit, "呢".encode_utf16().collect::<Vec<u16>>());
        assert!(port.in_flight.is_empty());

        // Same for Backspace (0x08 -> kind 4) arriving while idle PendingKey is active.
        let mut port2 = MockTipPort::idle(PendingKeyMeta {
            vk: 0x53,
            mods: 0,
            composing_before: true,
            is_shift_space: false,
            t_start_us: 1_000_000,
        });
        port2.answer(out_with("ㄋ", "", -1, 0, vec![]));
        port2.send_reply = Reply::Out(out_with("", "", -1, 0, vec![]));
        let res2 = process_next_key_during_pending(&mut port2, 0x08, Mods::default(), false, 1_800_000);
        assert!(matches!(res2, NextKeyOutcome::Applied { ref applied, emit_ev_key: true } if applied.eaten));
        assert_eq!(port2.sent_keys[0].0.kind, 4, "Backspace mapped to KIND_BACKSPACE (4)");
        assert!(port2.sent_keys[0].1);
        assert!(!port2.has_comp);
    }

    #[test]
    fn idle_pending_key_deferred_reap_unhandled_empty_out_inserts_passthrough_ascii() {
        // 1. Timer reap on idle PendingKey (e.g. Shift+A with english_shadow or scheme-0 symbol):
        //    OnKeyDown already returned Ok(true), so !out.handled && out.preedit.is_empty() MUST insert 'A'.
        let mut port = MockTipPort::idle(PendingKeyMeta {
            vk: 0x41,
            mods: mods_to_bits(Mods { shift: true, ..Mods::default() }),
            composing_before: true,
            is_shift_space: false,
            t_start_us: 1_000_000,
        });
        let mut unhandled_empty = out_with("", "", -1, 0, vec![]);
        unhandled_empty.handled = false;
        port.answer(unhandled_empty.clone());

        match process_pending_timer_reap(&mut port) {
            TimerReapOutcome::Applied(applied) => assert!(applied.eaten, "claimed idle PendingKey inserts passthrough ASCII and reports eaten=true"),
            _ => panic!("expected TimerReapOutcome::Applied"),
        }
        assert_eq!(port.inserted_ascii, vec!['A']);
        assert!(!port.has_comp);
        assert!(port.in_flight.is_empty());

        // 2. Next-key reap on idle PendingKey when Out(N) is !handled && empty preedit:
        //    inserts 'A' for Out(N), then K+1 ('w') sees composing_after == false and reads left_context.
        let mut port2 = MockTipPort::idle(PendingKeyMeta {
            vk: 0x41,
            mods: mods_to_bits(Mods { shift: true, ..Mods::default() }),
            composing_before: true,
            is_shift_space: false,
            t_start_us: 1_000_000,
        });
        port2.answer(unhandled_empty);
        port2.send_reply = Reply::Out(out_with("ㄊ", "", -1, 0, vec![]));

        let res2 = process_next_key_during_pending(&mut port2, 0x57, Mods::default(), false, 1_500_000);
        assert!(matches!(res2, NextKeyOutcome::Applied { emit_ev_key: true, .. }));
        assert_eq!(port2.inserted_ascii, vec!['A']);
        assert_eq!(port2.read_left_calls, 1);
        assert!(!port2.sent_keys[0].1, "composing_after == false");
    }

    #[test]
    fn idle_pending_key_esc_5s_expiry_and_focus_transfer_with_ctx_id() {
        // 1. Esc zero-I/O local escape during idle PendingKey (has_comp == false).
        let mut p_esc = MockTipPort::idle(PendingKeyMeta { vk: 0x53, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        assert!(process_pending_escape(&mut p_esc));
        assert_eq!(p_esc.escape_calls, 1);
        assert!(!p_esc.has_comp && p_esc.preedit.is_empty());
        assert!(p_esc.in_flight.is_empty());
        assert_eq!(p_esc.kind_reset_calls, 1);

        // 2. 5s expiry during idle PendingKey clears meta without leaving stale comp.
        let mut p_exp = MockTipPort::idle(PendingKeyMeta { vk: 0x53, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        p_exp.connection_fails = true;
        assert!(matches!(process_pending_timer_reap(&mut p_exp), TimerReapOutcome::Failed));
        assert!(p_exp.in_flight.is_empty());
        assert!(!p_exp.has_comp);

        // 3. Focus transfer during idle PendingKey (comp == None) passes Some(ctx_id) from pending_ctx:
        //    invokes release_host(ctx_id), transfer_pending_to_late(), and clears meta/pending_ctx.
        let mut p_focus = MockTipPort::idle(PendingKeyMeta { vk: 0x53, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 1_000 });
        process_focus_transfer(&mut p_focus, Some(0xABCD));
        assert!(p_focus.in_flight.is_empty());
        assert_eq!(p_focus.transfer_late_calls, 1);
        assert_eq!(p_focus.release_calls, 1);
        assert_eq!(p_focus.released_ctxs, vec![0xABCD]);
    }

    #[test]
    fn post_key_idle_hint_uses_welcome_shift_toggle_even_when_pre_connect_config_was_empty_or_stale() {
        #[cfg(not(windows))]
        use crate::shift_tap::IdleModeHintTracker;

        let typing_mods = Mods::default();
        assert!(keys::is_typing_key(0x41, typing_mods));

        // 1. Pre-connect last_config() is None (shift_toggle_on = false), then client::key() connects
        //    and receives Welcome { shift_toggle: true } -> first-key reminder MUST show once.
        let mut tracker = IdleModeHintTracker::default();
        let pre_connect_none: Option<ClientConfig> = None;
        assert!(!pre_connect_none.is_some_and(|c| c.shift_toggle));
        let idle_due_1 = keys::is_typing_key(0x41, typing_mods) && tracker.on_typing_key(true, false, 1_000);
        assert!(idle_due_1);
        assert_eq!(tracker.last_typing_ms(), Some(1_000));
        let (welcome_on, mismatch_on) = client::apply_welcome(
            shanjie_win_proto::BUILD_HASH,
            ClientConfig { shift_toggle: true, ..ClientConfig::default() },
        );
        assert!(!mismatch_on);
        assert!(should_show_post_key_idle_hint(idle_due_1, Some(welcome_on), false));
        // Immediate second key must not duplicate the reminder.
        let idle_due_2 = keys::is_typing_key(0x42, typing_mods) && tracker.on_typing_key(true, false, 1_050);
        assert!(!idle_due_2);
        assert!(!should_show_post_key_idle_hint(idle_due_2, Some(welcome_on), false));

        // 2. Stale pre-connect config (shift_toggle: true) followed by Welcome { shift_toggle: false }
        //    after focus reset -> post-connect reminder MUST be suppressed.
        tracker.on_focus_or_deactivate();
        let idle_due_3 = keys::is_typing_key(0x41, typing_mods) && tracker.on_typing_key(true, false, 2_000);
        assert!(idle_due_3);
        let (welcome_off, mismatch_off) = client::apply_welcome(
            shanjie_win_proto::BUILD_HASH,
            ClientConfig { shift_toggle: false, ..ClientConfig::default() },
        );
        assert!(!mismatch_off);
        assert!(!should_show_post_key_idle_hint(idle_due_3, Some(welcome_off), false));

        // 3. Stale pre-connect config (shift_toggle: false) followed by Welcome { shift_toggle: true }
        //    after focus reset -> reminder shows when !privacy.blocks_hint(), suppressed when blocked.
        tracker.on_focus_or_deactivate();
        let idle_due_4 = keys::is_typing_key(0x41, typing_mods) && tracker.on_typing_key(true, false, 3_000);
        assert!(idle_due_4);
        assert!(should_show_post_key_idle_hint(idle_due_4, Some(welcome_on), false));
        assert!(!should_show_post_key_idle_hint(idle_due_4, Some(welcome_on), true));

        // 4. Mismatched Welcome build_hash sanitizes shift_toggle to false -> suppressed.
        let (welcome_mismatch, mismatch) = client::apply_welcome(
            shanjie_win_proto::BUILD_HASH ^ 1,
            ClientConfig { shift_toggle: true, ..ClientConfig::default() },
        );
        assert!(mismatch && !welcome_mismatch.shift_toggle);
        assert!(!should_show_post_key_idle_hint(idle_due_4, Some(welcome_mismatch), false));
    }

    #[test]
    fn shift_enter_commit_only_tip_preserves_cjk_spacing_and_interrupts_shift_tap() {
        use crate::cjk_spacing::{self, LastCharKind};
        use crate::shift_tap::{ShiftEnv, ShiftSide, ShiftTap};

        let shift = Mods { shift: true, ..Mods::default() };
        let shift_bits = mods_to_bits(shift);
        let shift_enter_key = keys::map_key(0x0D, shift, false).expect("VK_RETURN maps to Key");
        assert_eq!(shift_enter_key.kind, 3);
        assert_eq!(shift_enter_key.modifiers, keys::MOD_SHIFT);
        let cfg = ClientConfig::default();

        // 1. may_eat claims Shift+Enter while composing and passes it through when idle.
        assert!(keys::may_eat(&cfg, true, false, false, shift_enter_key));
        assert!(!keys::may_eat(&cfg, false, false, false, shift_enter_key));

        // 2. When host sets `out.handled == true` with non-empty `out.commit` (`ShiftEnterCommitOnly = 1`),
        //    `apply_key_out_port` eats the key (`eaten = true`), skips `note_unhandled_passthrough`, and
        //    `cjk_spacing::apply` preserves `LastCharKind::Han`.
        let mut out_handled = out_with("", "你", -1, 0, vec![]);
        out_handled.handled = true;
        assert_eq!(passthrough_commit_char(true, &out_handled, 0x0D, shift), None);
        let (_, kind_after_commit) = cjk_spacing::apply(LastCharKind::Unknown, &out_handled.commit);
        assert_eq!(kind_after_commit, LastCharKind::Han);

        let make_meta = || PendingKeyMeta {
            vk: 0x0D,
            mods: shift_bits,
            composing_before: true,
            is_shift_space: false,
            t_start_us: 1_000,
        };
        let mut port_on = MockTipPort::new(make_meta());
        let applied_on = apply_key_out_port(&mut port_on, make_meta(), &out_handled, 2_000, 1).expect("apply ok");
        assert!(applied_on.eaten, "Shift+Enter commit-only must be eaten (no newline to app)");
        assert!(port_on.unhandled_passthroughs.is_empty(), "handled=true must not call note_unhandled_passthrough");
        assert_eq!(port_on.kind_reset_calls, 0);

        // Contrast: `out.handled == false` (`ShiftEnterCommitOnly = 0`) notifies unhandled passthrough
        // so `LastCharKind` resets to `Unknown` via `passthrough_next_kind(0x0D, shift)`.
        let mut out_unhandled = out_with("", "你", -1, 0, vec![]);
        out_unhandled.handled = false;
        assert_eq!(passthrough_commit_char(true, &out_unhandled, 0x0D, shift), None);
        let mut port_off = MockTipPort::new(make_meta());
        let applied_off = apply_key_out_port(&mut port_off, make_meta(), &out_unhandled, 2_000, 1).expect("apply ok");
        assert!(!applied_off.eaten);
        assert_eq!(port_off.unhandled_passthroughs, vec![0x0D]);
        assert_eq!(cjk_spacing::passthrough_next_kind(0x0D, shift), LastCharKind::Unknown);

        // 3. `VK_RETURN` (0x0D) is a non-Shift key -> `observe_shift_or_interrupt_down` calls `shift_tap.interrupt()`,
        //    so releasing Shift after `Shift+Enter` never triggers a Chinese/English toggle.
        #[cfg(windows)]
        assert!(!crate::shift_tap::is_shift_vk(0x0D));
        let mut tap = ShiftTap::default();
        tap.on_shift_down(ShiftSide::Left, false, ShiftEnv { left_down: true, ..Default::default() }, 1_000);
        tap.interrupt();
        assert_eq!(tap.on_shift_up(ShiftSide::Left, ShiftEnv::default(), 1_050), None);
    }

    #[cfg(windows)]
    fn well_known_sid_bytes(kind: windows::Win32::Security::WELL_KNOWN_SID_TYPE) -> Vec<u8> {
        use windows::Win32::Security::{CreateWellKnownSid, PSID};
        let mut buf = vec![0u8; 68];
        let mut sz = buf.len() as u32;
        // SAFETY: valid buffer for well-known SID.
        unsafe { CreateWellKnownSid(kind, None, Some(PSID(buf.as_mut_ptr().cast())), &mut sz) }.expect("CreateWellKnownSid");
        buf.truncate(sz as usize);
        buf
    }

    /// W8-01 / §3.1: verifies all 6 unauthorized caller token classes are rejected by `token_allows_settings`
    /// and that the shared 2-second rate limiter throttles rapid clicks.
    #[cfg(windows)]
    #[test]
    fn launch_settings_rejects_six_token_classes_and_throttles_2s() {
        use windows::Win32::Security::WinLocalSystemSid;
        // Use current user's real non-service SID for baseline facts.
        let own = token::process_facts().expect("process token facts");
        let base = token::Facts {
            user: own.user.clone(),
            session: 1,
            integrity: token::MEDIUM_RID,
            app_container: None,
            restricted: false,
            elevated: false,
        };
        if !token::is_service_account(&base.user) {
            assert!(token_allows_settings(&base), "plain Medium interactive token is allowed");
        }

        // 1. Service account (SYSTEM)
        let mut svc = token::Facts { user: well_known_sid_bytes(WinLocalSystemSid), ..token::Facts { user: vec![], ..base } };
        assert!(!token_allows_settings(&svc), "service account rejected");
        svc.user = own.user.clone();

        // 2. Session 0
        let s0 = token::Facts { session: 0, ..token::Facts { user: own.user.clone(), ..svc } };
        assert!(!token_allows_settings(&s0), "session 0 rejected");

        // 3. Elevated
        let elev = token::Facts { elevated: true, ..token::Facts { user: own.user.clone(), ..s0 } };
        let elev = token::Facts { session: 1, ..elev };
        assert!(!token_allows_settings(&elev), "elevated token rejected");

        // 4. Non-Medium integrity (Low 0x1000 and High 0x3000)
        let low = token::Facts { integrity: 0x1000, elevated: false, ..token::Facts { user: own.user.clone(), ..elev } };
        assert!(!token_allows_settings(&low), "Low integrity rejected");
        let high = token::Facts { integrity: 0x3000, ..token::Facts { user: own.user.clone(), ..low } };
        assert!(!token_allows_settings(&high), "High integrity rejected");

        // 5. AppContainer
        let ac = token::Facts { integrity: token::MEDIUM_RID, app_container: Some(vec![1, 2, 3]), ..token::Facts { user: own.user.clone(), ..high } };
        assert!(!token_allows_settings(&ac), "AppContainer token rejected");

        // 6. Restricted token
        let restr = token::Facts { app_container: None, restricted: true, ..token::Facts { user: own.user.clone(), ..ac } };
        assert!(!token_allows_settings(&restr), "restricted token rejected");

        // 2-second rate limit throttle check.
        let t0 = Instant::now();
        let mut slot = None;
        assert!(rate_limit_allow(&mut slot, t0), "first call allowed");
        assert!(!rate_limit_allow(&mut slot, t0 + Duration::from_millis(1999)), "call within 2s throttled");
        assert!(rate_limit_allow(&mut slot, t0 + Duration::from_secs(2)), "call at >= 2s allowed");
    }

    #[test]
    fn each_answer_has_its_hint() {
        let texts = |o: &Out| [false, true].map(|ascii| hint_for(o, ascii).map(Hint::text));
        let mut o = out_with("你好", "", -1, 0, vec![]);
        assert_eq!(texts(&o), [None, None]);
        o.english_run_utf16_len = 1;
        assert_eq!(texts(&o), [Some("空白：英文斷開"), None]);
        // A prediction row that is only shown gives way: it does not say what Enter does.
        for row in [vec![], vec!["嗎"]] {
            let mut o = out_with("你好", "", -1, if row.is_empty() { 0 } else { 2 }, row);
            (o.user_word_marking, o.active_span_utf16_len) = (true, 1);
            assert_eq!(texts(&o), [Some("Enter：加入自訂詞"); 2]);
            o.user_word_marking = false;
            let said: Vec<&str> = (1..=shanjie_win_proto::user_words::RESULT_MAX)
                .map(|code| {
                    o.user_word_result = code;
                    assert_eq!(hint_for(&o, false), Some(Hint::WordResult(code)));
                    let text = texts(&o)[0].unwrap();
                    assert!(!text.is_empty() && !text.contains('你'), "result {code}");
                    text
                })
                .collect();
            assert!(said.iter().enumerate().all(|(i, t)| !said[..i].contains(t)), "each result has a text of its own");
        }
        // An open window is what the keys go to.
        assert_eq!(hint_for(&out_with("你好", "", 0, 1, vec!["你好"]), false), None);
    }

    /// The Enter that added a word is still held down when its answer comes late: what it repeats is eaten, and a new press sends the text.
    #[test]
    fn a_held_enter_adds_once_and_sends_nothing() {
        let enter = || PendingKeyMeta { vk: 0x0D, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 0 };
        let press = |port: &mut MockTipPort, is_repeat: bool| {
            port.is_repeat = is_repeat;
            process_next_key_during_pending(port, 0x0D, Mods::default(), false, 9_000)
        };
        for result in 0..=7u8 {
            for is_repeat in [true, false] {
                let mut port = MockTipPort::new(enter());
                port.answer(Out { user_word_result: result, ..out_with("你好", "", -1, 0, vec![]) });
                let r = press(&mut port, is_repeat);
                let eaten = result != 0 && is_repeat;
                assert_eq!(port.sent_keys.is_empty(), eaten, "result {result}, repeat {is_repeat}");
                assert!(!eaten || matches!(r, NextKeyOutcome::Applied { applied: KeyApplied { eaten: true, .. }, .. }), "result {result}");
                assert_eq!(port.eat_repeats_of, eaten.then_some(0x0D), "it is watched until it is let go");
            }
        }
        // The answer to another key is nothing to hold Enter back for.
        let mut port = MockTipPort::new(enter());
        port.answer(Out { user_word_result: 1, ..out_with("你好", "", -1, 0, vec![]) });
        port.is_repeat = true;
        next_key(&mut port, 0x25);
        assert_eq!((port.sent_keys.len(), port.eat_repeats_of), (1, None));
    }

    /// The app gets none of the keys that make a mark or act on one.
    #[test]
    fn the_keys_of_a_mark_are_claimed() {
        for vk in [0x25, 0x27, 0x24, 0x23, 0x0D, 0x1B, 0x08, 0x2E] {
            for shift in [false, true] {
                for (key_scheme, layout) in [(0, 0), (1, 0), (1, 1), (2, 0)] {
                    let cfg = ClientConfig { key_scheme, layout, ..ClientConfig::default() };
                    let d = decide_test_key_down(vk, Mods { shift, ..Mods::default() }, true, false, false, false, false, false, false, Some(cfg), Some(key_scheme), None);
                    assert!(matches!(d, TestKeyDecision::Eat), "{vk:#x}, Shift {shift}, key scheme {key_scheme}, layout {layout}");
                }
            }
        }
    }

    #[test]
    fn break_hint_gate_matches_mode_and_run_state() {
        let mut out = empty_out();
        assert!(!should_show_break_hint(&out, false), "no open run: no break hint");
        assert!(!should_show_break_hint(&out, true), "no open run in ASCII mode: no break hint");

        out.english_run_utf16_len = 7;
        assert!(should_show_break_hint(&out, false), "Chinese mode with open run and empty candidates shows break hint");
        assert!(!should_show_break_hint(&out, true), "ASCII mode suppresses break hint even with open run and empty candidates");

        out.candidates.push("English".encode_utf16().collect());
        assert!(!should_show_break_hint(&out, false), "non-empty candidates suppress break hint in Chinese mode");
        assert!(!should_show_break_hint(&out, true), "non-empty candidates suppress break hint in ASCII mode");
    }

    #[test]
    fn simplified_hotkey_eligibility_enforces_all_five_security_gates() {
        use crate::privacy_gate::HwndEditKind;
        assert!(simplified_hotkey_eligible(true, true, true, false, HwndEditKind::Other));
        assert!(simplified_hotkey_eligible(true, true, true, false, HwndEditKind::RichEditNonPassword));
        assert!(simplified_hotkey_eligible(true, true, true, false, HwndEditKind::WordDocCanvas));
        // Each gate fails closed independently.
        assert!(!simplified_hotkey_eligible(false, true, true, false, HwndEditKind::Other), "!may_connect refused");
        assert!(!simplified_hotkey_eligible(true, false, true, false, HwndEditKind::Other), "!may_menu_action refused");
        assert!(!simplified_hotkey_eligible(true, true, false, false, HwndEditKind::Other), "password manager refused");
        assert!(!simplified_hotkey_eligible(true, true, true, true, HwndEditKind::Other), "version_mismatch refused");
        assert!(!simplified_hotkey_eligible(true, true, true, false, HwndEditKind::Password), "ES_PASSWORD refused");
    }

    #[test]
    fn simplified_hotkey_preserve_key_gate_and_repeat_latch_rules() {
        assert!(should_preserve_simplified_hotkey(true, true, true));
        assert!(!should_preserve_simplified_hotkey(false, true, true), "!may_connect skips PreserveKey");
        assert!(!should_preserve_simplified_hotkey(true, false, true), "!may_menu_action skips PreserveKey");
        assert!(!should_preserve_simplified_hotkey(true, true, false), "password manager skips PreserveKey");

        // Only an already-latched press suppresses pre-SYNC_READ within SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS.
        assert!(!is_simplified_hotkey_held(None, 1000));
        assert!(is_simplified_hotkey_held(Some(1000), 1000));
        assert!(is_simplified_hotkey_held(Some(1000), 1000 + SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS));
        // Self-heals after SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS if a host skipped key-up.
        assert!(!is_simplified_hotkey_held(Some(1000), 1000 + SIMPLIFIED_HOTKEY_REPEAT_WINDOW_MS + 1));

        // Post-SYNC_READ decision: PASSWORD_OR_PIN / FAIL_CLOSED (allow_toggle == false) NEVER eats or latches,
        // even when lparam_repeat == true; allowed unlatched autorepeat eats without IPC.
        assert_eq!(
            decide_simplified_hotkey_post_privacy(false, false),
            SimplifiedHotkeyPostPrivacyAction::DenyPass
        );
        assert_eq!(
            decide_simplified_hotkey_post_privacy(false, true),
            SimplifiedHotkeyPostPrivacyAction::DenyPass
        );
        assert_eq!(
            decide_simplified_hotkey_post_privacy(true, true),
            SimplifiedHotkeyPostPrivacyAction::RepeatEatNoIpc
        );
        assert_eq!(
            decide_simplified_hotkey_post_privacy(true, false),
            SimplifiedHotkeyPostPrivacyAction::ToggleAndEat
        );

        // Key-down clearing: Ctrl+Alt+G keeps latch; fresh Ctrl/Alt down or any other key clears latch.
        let plain = Mods::default();
        let ctrl_alt = Mods { ctrl: true, alt: true, ..plain };
        let ctrl = Mods { ctrl: true, ..plain };
        assert!(!clears_simplified_hotkey_held_on_down(keys::VK_G, ctrl_alt, false));
        assert!(!clears_simplified_hotkey_held_on_down(keys::VK_G, ctrl_alt, true));
        assert!(clears_simplified_hotkey_held_on_down(keys::VK_G, plain, false), "plain G clears stale latch");
        assert!(clears_simplified_hotkey_held_on_down(0x11, ctrl, false), "fresh Ctrl down clears latch");
        assert!(!clears_simplified_hotkey_held_on_down(0x11, ctrl, true), "autorepeat Ctrl keeps latch");
        assert!(clears_simplified_hotkey_held_on_down(0x20, plain, false), "other key clears latch");

        // Key-up clearing: G or any Ctrl/Alt releases latch; unrelated keys do not.
        for vk in [keys::VK_G, 0x11, 0xA2, 0xA3, 0x12, 0xA4, 0xA5] {
            assert!(clears_simplified_hotkey_held_on_up(vk), "vk {vk:#x} up clears latch");
        }
        assert!(!clears_simplified_hotkey_held_on_up(0x41));
        assert!(!clears_simplified_hotkey_held_on_up(0x20));
    }

    #[test]
    fn simplified_hotkey_key_down_checks_eligibility_strictly_before_repeat() {
        // Ineligible autorepeat MUST pass through (never eat VK_PROCESSKEY in disallowed contexts).
        assert_eq!(decide_simplified_hotkey_key_down(false, true), SimplifiedHotkeyKeyDownAction::IneligiblePass);
        assert_eq!(decide_simplified_hotkey_key_down(false, false), SimplifiedHotkeyKeyDownAction::IneligiblePass);
        // Eligible autorepeat eats without re-toggling.
        assert_eq!(decide_simplified_hotkey_key_down(true, true), SimplifiedHotkeyKeyDownAction::RepeatEat);
        // Eligible initial press proceeds to fail-closed SYNC_READ privacy gate.
        assert_eq!(decide_simplified_hotkey_key_down(true, false), SimplifiedHotkeyKeyDownAction::ProceedToPrivacyGate);
    }

    #[test]
    fn simplified_hotkey_privacy_gate_is_fail_closed_and_updates_sensitive_and_cjk_spacing() {
        use crate::privacy_gate::ScopeVerdict;

        // NORMAL: toggle allowed, field not sensitive, CjkSpacing last_char_kind preserved.
        assert_eq!(
            eval_simplified_hotkey_privacy(true, Some(ScopeVerdict::NORMAL)),
            SimplifiedPrivacyOutcome {
                allow_toggle: true,
                field_sensitive: Some(false),
                reset_last_char_kind: false,
            }
        );

        // PRIVATE_ONLY: toggle allowed (!blocks_hint()), marks field sensitive, resets CjkSpacing last_char_kind.
        assert_eq!(
            eval_simplified_hotkey_privacy(true, Some(ScopeVerdict::PRIVATE_ONLY)),
            SimplifiedPrivacyOutcome {
                allow_toggle: true,
                field_sensitive: Some(true),
                reset_last_char_kind: true,
            }
        );

        // PASSWORD_OR_PIN: toggle blocked, marks field sensitive, resets CjkSpacing.
        assert_eq!(
            eval_simplified_hotkey_privacy(true, Some(ScopeVerdict::PASSWORD_OR_PIN)),
            SimplifiedPrivacyOutcome {
                allow_toggle: false,
                field_sensitive: Some(true),
                reset_last_char_kind: true,
            }
        );

        // FAIL_CLOSED: toggle blocked, marks field sensitive, resets CjkSpacing.
        assert_eq!(
            eval_simplified_hotkey_privacy(true, Some(ScopeVerdict::FAIL_CLOSED)),
            SimplifiedPrivacyOutcome {
                allow_toggle: false,
                field_sensitive: Some(true),
                reset_last_char_kind: true,
            }
        );

        // SYNC_READ refused or missing verdict: fail-closed, toggle blocked, resets CjkSpacing.
        assert_eq!(
            eval_simplified_hotkey_privacy(false, None),
            SimplifiedPrivacyOutcome {
                allow_toggle: false,
                field_sensitive: None,
                reset_last_char_kind: true,
            }
        );
        assert_eq!(
            eval_simplified_hotkey_privacy(false, Some(ScopeVerdict::NORMAL)),
            SimplifiedPrivacyOutcome {
                allow_toggle: false,
                field_sensitive: None,
                reset_last_char_kind: true,
            }
        );
        assert_eq!(
            eval_simplified_hotkey_privacy(true, None),
            SimplifiedPrivacyOutcome {
                allow_toggle: false,
                field_sensitive: None,
                reset_last_char_kind: true,
            }
        );
    }

    #[test]
    fn simplified_popup_shows_on_cold_start_and_toggle_and_suppresses_rate_limited_noop() {
        assert!(should_show_simplified_popup(None, false), "cold start None -> false shows popup");
        assert!(should_show_simplified_popup(None, true), "cold start None -> true shows popup");
        assert!(should_show_simplified_popup(Some(true), false), "cold start 1 -> 0 shows '繁'");
        assert!(should_show_simplified_popup(Some(false), true), "toggle 0 -> 1 shows '簡'");
        assert!(!should_show_simplified_popup(Some(true), true), "<150ms rate-limited 1 -> 1 suppresses popup");
        assert!(!should_show_simplified_popup(Some(false), false), "<150ms rate-limited 0 -> 0 suppresses popup");
    }

    #[test]
    fn bare_ctrl_and_alt_preserve_last_char_kind_across_test_key_down_and_key_down() {
        let plain = Mods::default();
        let ctrl = Mods { ctrl: true, ..plain };
        let alt = Mods { alt: true, ..plain };
        let ctrl_alt = Mods { ctrl: true, alt: true, ..plain };
        let cfg = Some(ClientConfig::default());

        for vk in [0x11u32, 0xA2, 0xA3, 0x12, 0xA4, 0xA5] {
            for mods in [plain, ctrl, alt, ctrl_alt, Mods { ctrl: true, caps: true, ..plain }] {
                assert!(preserves_last_char_kind(vk, mods), "bare Ctrl/Alt vk {vk:#x}");
                for ascii_mode in [false, true] {
                    assert!(
                        decide_test_key_down(vk, mods, false, false, false, false, ascii_mode, true, false, cfg, None, None)
                            == TestKeyDecision::PassKeepKind,
                        "vk {vk:#x} ascii={ascii_mode} must keep LastCharKind::Han"
                    );
                }
            }
            // Shift or Win held alongside Ctrl/Alt does NOT qualify as bare Ctrl/Alt.
            assert!(!preserves_last_char_kind(vk, Mods { ctrl: true, shift: true, ..plain }));
            assert!(!preserves_last_char_kind(vk, Mods { alt: true, win: true, ..plain }));
        }
        // Non-Ctrl/Alt keys (e.g. G, Space, Shift) do not use preserves_last_char_kind.
        assert!(!preserves_last_char_kind(keys::VK_G, ctrl_alt));
        assert!(!preserves_last_char_kind(0x20, plain));
        assert!(!preserves_last_char_kind(0x10, Mods { shift: true, ..plain }));
    }

    #[test]
    fn deferred_and_mismatch_langbar_sync_flush_outside_edit_session() {
        // Detached / absent button (None) never reports mismatch or arms pending.
        let pending = Cell::new(false);
        assert!(!simplified_state_mismatched(None, true));
        assert!(!note_deferred_langbar_sync(&pending, None, true));
        assert!(!pending.get());

        // Matching state (false == false, true == true) is a zero-syscall no-op.
        assert!(!simplified_state_mismatched(Some(false), false));
        assert!(!simplified_state_mismatched(Some(true), true));
        assert!(!note_deferred_langbar_sync(&pending, Some(false), false));
        assert!(!pending.get());

        // Cold-start / poll_session / pending_key_session mismatch sets pending inside DoEditSession.
        assert!(simplified_state_mismatched(Some(false), true));
        assert!(note_deferred_langbar_sync(&pending, Some(false), true));
        assert!(pending.get());

        // Flushing outside DoEditSession (poll_tick on in_pending_key / normal / idle, or flush_presentation with due == None)
        // consumes the flag and triggers sync once.
        assert!(take_deferred_langbar_sync(&pending, Some(false), true));
        assert!(!pending.get(), "pending cleared after flush");
        assert!(!take_deferred_langbar_sync(&pending, Some(false), true), "second flush without re-arming is no-op");

        // If another path already synced the button before deferred flush ran, flush clears flag without redundant sync.
        assert!(note_deferred_langbar_sync(&pending, Some(false), true));
        assert!(!take_deferred_langbar_sync(&pending, Some(true), true));
        assert!(!pending.get());
    }

    /// WIN-S1-FW-CAPSHIFT-1 (P1-1, P1-4, SEC-01, SEC-02, SEC-05):
    /// - `decide_test_key_down` composing `Caps+Shift+a` uses live `cfg` (scheme 0 -> PassKeepKind,
    ///   scheme 1 layout 0/1 -> Eat, scheme 1 layout 2/3 -> PassKeepKind);
    /// - `process_next_key_during_pending` and `passthrough_commit_char` preserve `raw_mods` so
    ///   `Caps+Shift+a` emits lowercase `'a'` (not `'A'`);
    /// - `SEC-01` privacy gates block password managers, `ES_PASSWORD`, `PASSWORD_OR_PIN`, `FAIL_CLOSED`,
    ///   and failed `SYNC_READ`;
    /// - `SEC-02`/`SEC-05` `FullWidthTracker` clears on `conn_gen` bump (disconnect/reconnect),
    ///   `live_cfg == None`, `config_gen` change, `key_scheme == 0` or `layout >= 2`, enforces 256 cap,
    ///   and drains cleanly.
    #[test]
    fn win_s1_fw_capshift_decide_pending_privacy_and_tracker_invariants() {
        use crate::privacy_gate::{HwndEditKind, ScopeVerdict};

        let caps_shift = Mods { shift: true, caps: true, ..Mods::default() };

        // 1. decide_test_key_down composing Caps+Shift+a respects live cfg (never hardcoded ClientConfig::default()).
        let s0_l0 = Some(ClientConfig { key_scheme: 0, layout: 0, ..ClientConfig::default() });
        let s1_l0 = Some(ClientConfig { key_scheme: 1, layout: 0, ..ClientConfig::default() });
        let s1_l1 = Some(ClientConfig { key_scheme: 1, layout: 1, ..ClientConfig::default() });
        let s1_l2 = Some(ClientConfig { key_scheme: 1, layout: 2, ..ClientConfig::default() });
        let s1_l3 = Some(ClientConfig { key_scheme: 1, layout: 3, ..ClientConfig::default() });
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, false, false, false, s0_l0, Some(0), None) == TestKeyDecision::PassKeepKind);
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, false, false, false, s1_l0, Some(1), None) == TestKeyDecision::Eat);
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, false, false, false, s1_l1, Some(1), None) == TestKeyDecision::Eat);
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, false, false, false, s1_l2, Some(1), None) == TestKeyDecision::PassKeepKind);
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, false, false, false, s1_l3, Some(1), None) == TestKeyDecision::PassKeepKind);
        // English inside a composition: Caps+Shift+letter is a letter of it (issue #693), not one that the app types in front of it.
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, true, false, false, s1_l0, Some(1), None) == TestKeyDecision::Eat);
        assert!(decide_test_key_down(0x41, caps_shift, true, false, false, false, true, false, false, s1_l1, Some(1), None) == TestKeyDecision::Eat);

        // 2. P1-4: process_next_key_during_pending & passthrough_commit_char emit lowercase 'a' for Caps+Shift+a.
        let mut p_k1 = MockTipPort::new(PendingKeyMeta { vk: 0x53, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 100 });
        p_k1.answer(out_with("你", "", -1, 0, vec![]));
        let mut unhandled = out_with("", "", -1, 0, vec![]);
        unhandled.handled = false;
        unhandled.took_over = true;
        p_k1.send_reply = Reply::Out(unhandled.clone());
        let res = process_next_key_during_pending(&mut p_k1, 0x41, caps_shift, false, 200);
        assert!(matches!(res, NextKeyOutcome::Applied { emit_ev_key: true, .. }));
        assert_eq!(p_k1.inserted_ascii, vec!['a'], "P1-4: Caps+Shift+a during pending reap must emit lowercase 'a'");
        assert_eq!(passthrough_commit_char(true, &unhandled, 0x41, caps_shift), Some('a'));

        // Pending reply also stores raw_mods (with Caps bit set) in PendingKeyMeta.
        let mut p_pend = MockTipPort::new(PendingKeyMeta { vk: 0x53, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 100 });
        p_pend.answer(out_with("你", "", -1, 0, vec![]));
        p_pend.send_reply = Reply::Pending;
        let res_p = process_next_key_during_pending(&mut p_pend, 0x41, caps_shift, false, 200);
        assert!(matches!(res_p, NextKeyOutcome::EnteredPendingWithUi(_)));
        assert_eq!(p_pend.in_flight.back().map(|m| m.mods), Some(mods_to_bits(caps_shift)), "PendingKeyMeta keeps raw_mods Caps bit");

        // 3. SEC-01 privacy pre-gate & SYNC_READ Shift+Space gate.
        assert!(idle_english_fw_pre_gate_ok(true, HwndEditKind::Other));
        assert!(idle_english_fw_pre_gate_ok(true, HwndEditKind::RichEditNonPassword));
        assert!(idle_english_fw_pre_gate_ok(true, HwndEditKind::WordDocCanvas));
        assert!(!idle_english_fw_pre_gate_ok(false, HwndEditKind::Other), "privacy_blocked process denied");
        assert!(!idle_english_fw_pre_gate_ok(false, HwndEditKind::WordDocCanvas), "privacy_blocked process denied on WordDocCanvas");
        assert!(!idle_english_fw_pre_gate_ok(true, HwndEditKind::Password), "Win32 ES_PASSWORD denied");
        assert!(idle_english_shift_space_privacy_ok(true, Some(ScopeVerdict::NORMAL)));
        assert!(!idle_english_shift_space_privacy_ok(false, Some(ScopeVerdict::NORMAL)), "SYNC_READ refusal fail-closed");
        assert!(!idle_english_shift_space_privacy_ok(true, None), "missing verdict fail-closed");
        assert!(!idle_english_shift_space_privacy_ok(true, Some(ScopeVerdict::PASSWORD_OR_PIN)), "PASSWORD_OR_PIN denied");
        assert!(!idle_english_shift_space_privacy_ok(true, Some(ScopeVerdict::FAIL_CLOSED)), "FAIL_CLOSED denied");

        // 4. SEC-02 & SEC-05: FullWidthTracker syncs on conn_gen, live_cfg None, config_gen, scheme/layout, and cap 256.
        let mut tracker: FullWidthTracker<u64> = FullWidthTracker::new();
        let cfg_v1 = ClientConfig { config_gen: 10, key_scheme: 1, layout: 0, ..ClientConfig::default() };
        assert!(tracker.sync_generations(1, Some(cfg_v1)).is_empty());
        let (changed, evicted) = tracker.set(true, |&id| id == 100, || 100);
        assert!(changed && evicted.is_empty() && tracker.contains(|&id| id == 100));

        // Link::drop bumps conn_gen (1 -> 2) with live_cfg == None -> immediately clears tracked entries!
        let cleared_drop = tracker.sync_generations(2, None);
        assert_eq!(cleared_drop, vec![100]);
        assert!(!tracker.contains(|&id| id == 100));

        // Reconnect (conn_gen 3) -> re-track -> config_gen change (10 -> 11) clears entries.
        assert!(tracker.sync_generations(3, Some(cfg_v1)).is_empty());
        let _ = tracker.set(true, |&id| id == 200, || 200);
        let cfg_v2 = ClientConfig { config_gen: 11, key_scheme: 1, layout: 0, ..ClientConfig::default() };
        assert_eq!(tracker.sync_generations(3, Some(cfg_v2)), vec![200]);

        // Switching to scheme 0 or layout 2 clears entries.
        let _ = tracker.set(true, |&id| id == 201, || 201);
        let cfg_s0 = ClientConfig { config_gen: 11, key_scheme: 0, layout: 0, ..ClientConfig::default() };
        assert_eq!(tracker.sync_generations(3, Some(cfg_s0)), vec![201]);
        let _ = tracker.sync_generations(3, Some(cfg_v2));
        let _ = tracker.set(true, |&id| id == 202, || 202);
        let cfg_l2 = ClientConfig { config_gen: 11, key_scheme: 1, layout: 2, ..ClientConfig::default() };
        assert_eq!(tracker.sync_generations(3, Some(cfg_l2)), vec![202]);

        // FIFO-1 cap enforcement at FULL_WIDTH_CTXS_MAX = 256 (evicts only oldest entry for host cleanup).
        let _ = tracker.sync_generations(3, Some(cfg_v2));
        for i in 1u64..=(FULL_WIDTH_CTXS_MAX as u64) {
            let (ch, ev) = tracker.set(true, |&id| id == i, || i);
            assert!(ch && ev.is_empty());
        }
        assert_eq!(tracker.len(), FULL_WIDTH_CTXS_MAX);
        let (ch, ev) = tracker.set(true, |&id| id == 999, || 999);
        assert!(ch && ev == vec![1] && tracker.len() == FULL_WIDTH_CTXS_MAX && !tracker.contains(|&id| id == 1) && tracker.contains(|&id| id == 999));

        // 5. full_width_out_adopted rejects disconnected (None), mismatched config_gen, scheme 0, and layout >= 2.
        assert_eq!(full_width_out_adopted(Some(cfg_v2), 11, true), Some(true));
        assert_eq!(full_width_out_adopted(Some(cfg_v2), 10, true), None, "stale Out config_gen must not be adopted");
        assert_eq!(full_width_out_adopted(None, 11, true), None, "disconnected connection must not be adopted");
        assert_eq!(full_width_out_adopted(Some(cfg_s0), 11, true), None);
        assert_eq!(full_width_out_adopted(Some(cfg_l2), 11, true), None);

        // 6. langbar_state_mismatched detects full_width mismatch as well as simplified mismatch.
        assert!(langbar_state_mismatched(Some(false), false, Some(false), true));
        assert!(langbar_state_mismatched(Some(false), true, Some(false), false));
        assert!(!langbar_state_mismatched(Some(false), false, Some(true), true));

        // 7. idle_fw_pre_gate_fail_needs_half_fallback distinguishes claimed vs direct OnKeyDown.
        assert!(idle_fw_pre_gate_fail_needs_half_fallback(Some((0x41, 0)), 0x41, 0));
        assert!(!idle_fw_pre_gate_fail_needs_half_fallback(None, 0x41, 0));
        assert!(!idle_fw_pre_gate_fail_needs_half_fallback(Some((0x42, 0)), 0x41, 0));

        // drain_matching removes only matching entries.
        let _ = tracker.set(true, |&id| id == 1000, || 1000);
        assert_eq!(tracker.drain_matching(|&id| id == 999), vec![999]);
        assert!(!tracker.contains(|&id| id == 999) && tracker.contains(|&id| id == 1000));
    }

    #[test]
    fn keypad_preserve_eligibility_privacy_and_priority_routing() {
        use crate::privacy_gate::{HwndEditKind, ScopeVerdict};

        // 1. should_preserve_keypad_hotkey: AppContainer (may_connect=true, may_menu_action=false) -> true; Service/SYSTEM (may_connect=false) -> false.
        assert!(should_preserve_keypad_hotkey(true));
        assert!(!should_preserve_keypad_hotkey(false));

        // 2. Closed-keypad IMM32 eligibility gate checks every condition.
        assert!(keypad_hotkey_eligible(true, false, false, true, false, false, true, HwndEditKind::Other));
        assert!(keypad_hotkey_eligible(true, false, false, true, false, false, true, HwndEditKind::RichEditNonPassword));
        assert!(keypad_hotkey_eligible(true, false, false, true, false, false, true, HwndEditKind::WordDocCanvas));
        assert!(!keypad_hotkey_eligible(false, false, false, true, false, false, true, HwndEditKind::Other), "!open");
        assert!(!keypad_hotkey_eligible(true, true, false, true, false, false, true, HwndEditKind::Other), "has_pending");
        assert!(!keypad_hotkey_eligible(true, false, true, true, false, false, true, HwndEditKind::Other), "ascii_mode");
        assert!(!keypad_hotkey_eligible(true, false, false, false, false, false, true, HwndEditKind::Other), "!may_connect");
        assert!(!keypad_hotkey_eligible(true, false, false, true, true, false, true, HwndEditKind::Other), "blocked");
        assert!(!keypad_hotkey_eligible(true, false, false, true, false, true, true, HwndEditKind::Other), "version_mismatch");
        assert!(!keypad_hotkey_eligible(true, false, false, true, false, false, false, HwndEditKind::Other), "!symbols_loaded");
        assert!(!keypad_hotkey_eligible(true, false, false, true, false, false, true, HwndEditKind::Password), "Password");

        // 3. Privacy gate (`[F1]`): FAIL_CLOSED, PASSWORD_OR_PIN, and granted_ok=false MUST deny; PRIVATE_ONLY allows open & cand resume while resetting LastCharKind::Unknown.
        let p_normal = eval_keypad_open_privacy(true, Some(ScopeVerdict::NORMAL));
        assert!(p_normal.allow_open && !p_normal.field_blocks_cand && p_normal.field_sensitive == Some(false) && !p_normal.reset_last_char_kind);
        assert_eq!(s0_keypad_insert_next_kind(ScopeVerdict::NORMAL), LastCharKind::Other);

        let p_priv = eval_keypad_open_privacy(true, Some(ScopeVerdict::PRIVATE_ONLY));
        assert!(p_priv.allow_open && !p_priv.field_blocks_cand && p_priv.field_sensitive == Some(true) && p_priv.reset_last_char_kind);
        assert_eq!(s0_keypad_insert_next_kind(ScopeVerdict::PRIVATE_ONLY), LastCharKind::Unknown);

        for denied in [Some(ScopeVerdict::PASSWORD_OR_PIN), Some(ScopeVerdict::FAIL_CLOSED), None] {
            let p = eval_keypad_open_privacy(true, denied);
            assert!(!p.allow_open && p.field_blocks_cand && p.reset_last_char_kind);
        }
        let p_refused = eval_keypad_open_privacy(false, Some(ScopeVerdict::NORMAL));
        assert!(!p_refused.allow_open && p_refused.field_blocks_cand && p_refused.reset_last_char_kind);

        // 4. Priority 0/1/2/3 in test_key_down (`[F3]`, §2.4).
        let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
        let plain = Mods::default();
        // Priority 0: open & degraded -> Esc and Ctrl+Alt+, close & eat; other keys close & fall through.
        assert_eq!(decide_keypad_test_key_down(true, true, 0x1B, plain, false), KeypadTestKeyDecision::DegradedCloseAndEat);
        assert_eq!(decide_keypad_test_key_down(true, true, keys::VK_OEM_COMMA, ctrl_alt, false), KeypadTestKeyDecision::DegradedCloseAndEat);
        assert_eq!(decide_keypad_test_key_down(true, true, 0x41, plain, false), KeypadTestKeyDecision::DegradedCloseAndFallthrough);
        // Priority 2: open & healthy -> Ctrl+Alt+,, Esc, Enter, arrows, Tab/Shift+Tab, PageUp/PageDown eaten; Alt+Tab/Ctrl+Enter/Win+Left continue normal.
        assert_eq!(decide_keypad_test_key_down(true, false, keys::VK_OEM_COMMA, ctrl_alt, false), KeypadTestKeyDecision::OpenEat);
        assert_eq!(decide_keypad_test_key_down(true, false, 0x1B, plain, false), KeypadTestKeyDecision::OpenEat);
        assert_eq!(decide_keypad_test_key_down(true, false, 0x0D, plain, false), KeypadTestKeyDecision::OpenEat);
        assert_eq!(decide_keypad_test_key_down(true, false, 0x25, plain, false), KeypadTestKeyDecision::OpenEat);
        assert_eq!(decide_keypad_test_key_down(true, false, 0x09, Mods { shift: true, ..plain }, false), KeypadTestKeyDecision::OpenEat);
        // The character keys, Space and ` are the open keypad's; Backspace and shortcuts are not, and a closed keypad takes nothing.
        for vk in [0x41, 0x31, 0x20, 0xC0] {
            assert_eq!(decide_keypad_test_key_down(true, false, vk, plain, false), KeypadTestKeyDecision::OpenEat);
            assert_eq!(decide_keypad_test_key_down(true, false, vk, Mods { ctrl: true, ..plain }, false), KeypadTestKeyDecision::ContinueNormal);
            assert_eq!(decide_keypad_test_key_down(false, false, vk, plain, false), KeypadTestKeyDecision::ContinueNormal);
        }
        assert_eq!(decide_keypad_test_key_down(true, false, 0x08, plain, false), KeypadTestKeyDecision::ContinueNormal);
        // The key that typed the symbol: its repeats are eaten until another key or a new press of it.
        for test in [true, false] {
            assert_eq!(eat_repeat(Some(0x41), 0x41, true, test), (true, Some(0x41)));
            assert_eq!(eat_repeat(Some(0x41), 0x42, true, test), (false, None));
            assert_eq!(eat_repeat(Some(0x41), 0x42, false, test), (false, None));
            assert_eq!(eat_repeat(None, 0x41, true, test), (false, None));
        }
        // The same key without the repeat flag: a new press for OnKeyDown, maybe a stray call for OnTestKeyDown.
        assert_eq!(eat_repeat(Some(0x41), 0x41, false, false), (false, None));
        assert_eq!(eat_repeat(Some(0x41), 0x41, false, true), (false, Some(0x41)));
        assert_eq!(decide_keypad_test_key_down(true, false, 0x09, Mods { alt: true, ..plain }, false), KeypadTestKeyDecision::ContinueNormal);
        assert_eq!(decide_keypad_test_key_down(true, false, 0x0D, Mods { ctrl: true, ..plain }, false), KeypadTestKeyDecision::ContinueNormal);
        assert_eq!(decide_keypad_test_key_down(true, false, 0x25, Mods { win: true, ..plain }, false), KeypadTestKeyDecision::ContinueNormal);
        // Priority 1: closed keypad hotkey eligibility.
        assert_eq!(decide_keypad_test_key_down(false, false, keys::VK_OEM_COMMA, ctrl_alt, true), KeypadTestKeyDecision::ClosedHotkeyEligibleEat);
        assert_eq!(decide_keypad_test_key_down(false, false, keys::VK_OEM_COMMA, ctrl_alt, false), KeypadTestKeyDecision::ClosedHotkeyIneligiblePass);
    }

    #[test]
    fn pr531_pending_ctx_cross_context_identity_guard_aborts_only_on_mismatch() {
        struct MockGuardPort {
            has_pending: bool,
            matches: Option<bool>,
            log: Vec<&'static str>,
        }
        impl PendingCtxGuardPort for MockGuardPort {
            fn has_pending_key(&self) -> bool { self.has_pending }
            fn pending_ctx_matches_current(&self) -> Option<bool> { self.matches }
            fn escape_pending_key(&mut self) { self.log.push("escape"); self.has_pending = false; }
            fn clear_pending_ctx(&mut self) { self.log.push("clear_meta"); }
            fn end_own_composition(&mut self) { self.log.push("end_comp"); }
            fn sync_openclose_if_idle_ascii(&mut self) { self.log.push("sync_oc"); }
        }

        // Same context -> no-op.
        let mut p_same = MockGuardPort { has_pending: true, matches: Some(true), log: vec![] };
        assert!(!guard_mismatched_pending_ctx(&mut p_same));
        assert!(p_same.log.is_empty());

        // No pending_ctx -> no-op.
        let mut p_none = MockGuardPort { has_pending: true, matches: None, log: vec![] };
        assert!(!guard_mismatched_pending_ctx(&mut p_none));
        assert!(p_none.log.is_empty());

        // No pending key -> no-op.
        let mut p_idle = MockGuardPort { has_pending: false, matches: Some(false), log: vec![] };
        assert!(!guard_mismatched_pending_ctx(&mut p_idle));
        assert!(p_idle.log.is_empty());

        // Mismatched context with active pending key -> exact 4-step abort sequence.
        let mut p_mis = MockGuardPort { has_pending: true, matches: Some(false), log: vec![] };
        assert!(guard_mismatched_pending_ctx(&mut p_mis));
        assert_eq!(p_mis.log, vec!["escape", "clear_meta", "end_comp", "sync_oc"]);
        assert!(!p_mis.has_pending);
    }

    #[test]
    fn close_keypad_choke_point_enforces_invariant_3_on_all_teardown_and_resume_paths() {
        struct MockClosePort {
            suspend: CandSuspendState<u32>,
            can_resume_env: bool,
            present_result: (bool, bool, Option<u32>),
            comp_and_sel: bool,
            keypad_hidden: bool,
            present_calls: usize,
            dropped: Vec<u32>,
            ended_comp: bool,
        }
        impl CloseKeypadPort<u32> for MockClosePort {
            fn hide_keypad(&mut self) { self.keypad_hidden = true; }
            fn take_suspended(&mut self) -> Option<u32> { self.suspend.take_suspended() }
            fn drop_show(&mut self, show: u32) { self.dropped.push(show); }
            fn can_resume_cand(&self, allow_resume: bool) -> bool { allow_resume && self.can_resume_env }
            fn present_cand_retained(&mut self, _show: u32) -> (bool, bool, Option<u32>) {
                self.present_calls += 1;
                self.present_result
            }
            fn store_resumed_cand(&mut self, _needs_retry: bool, retained: Option<u32>) {
                if let Some(s) = retained {
                    self.suspend = CandSuspendState::Active(s);
                }
            }
            fn has_comp_and_sel_open(&self) -> bool { self.comp_and_sel }
            fn end_own_composition(&mut self) { self.ended_comp = true; self.comp_and_sel = false; }
        }

        // 1. User close with healthy env (including PRIVATE_ONLY where last_field_blocks_cand == false): resumes into Active.
        let mut p_ok = MockClosePort {
            suspend: CandSuspendState::Suspended(42),
            can_resume_env: true,
            present_result: (true, false, Some(42)),
            comp_and_sel: true,
            keypad_hidden: false,
            present_calls: 0,
            dropped: vec![],
            ended_comp: false,
        };
        assert!(run_close_keypad_and_maybe_resume_cand(&mut p_ok, true));
        assert!(p_ok.keypad_hidden && p_ok.present_calls == 1 && !p_ok.ended_comp && matches!(p_ok.suspend, CandSuspendState::Active(42)));

        // 2. Non-user / degraded close (`allow_resume = false`: toggle_doc_english_mode, privacy_blocked, Priority 0, keyboard_elsewhere, OnSetFocus(NULL), OPENCLOSE=0):
        //    ZERO present_ui calls, drops show, ends orphaned comp!
        let mut p_deny = MockClosePort {
            suspend: CandSuspendState::Suspended(99),
            can_resume_env: true,
            present_result: (true, false, Some(99)),
            comp_and_sel: true,
            keypad_hidden: false,
            present_calls: 0,
            dropped: vec![],
            ended_comp: false,
        };
        assert!(!run_close_keypad_and_maybe_resume_cand(&mut p_deny, false));
        assert!(p_deny.keypad_hidden && p_deny.present_calls == 0 && p_deny.dropped == vec![99] && p_deny.ended_comp);

        // 3. `allow_resume = true` but precondition failed (`last_field_blocks_cand == true`, `ctx == None`, `Password`): ZERO present_ui, ends comp!
        let mut p_pre = MockClosePort {
            suspend: CandSuspendState::Suspended(77),
            can_resume_env: false,
            present_result: (true, false, Some(77)),
            comp_and_sel: true,
            keypad_hidden: false,
            present_calls: 0,
            dropped: vec![],
            ended_comp: false,
        };
        assert!(!run_close_keypad_and_maybe_resume_cand(&mut p_pre, true));
        assert!(p_pre.present_calls == 0 && p_pre.dropped == vec![77] && p_pre.ended_comp);

        // 4. `allow_resume = true` but `present_ui_with_retain` returned `(false, false, None)`: ends comp so no hidden window survives!
        let mut p_fail = MockClosePort {
            suspend: CandSuspendState::Suspended(55),
            can_resume_env: true,
            present_result: (false, false, None),
            comp_and_sel: true,
            keypad_hidden: false,
            present_calls: 0,
            dropped: vec![],
            ended_comp: false,
        };
        assert!(!run_close_keypad_and_maybe_resume_cand(&mut p_fail, true));
        assert!(p_fail.present_calls == 1 && p_fail.ended_comp);
    }

    #[test]
    fn scenario2_esc_and_insert_symbol_reply_machines_cover_every_error_branch() {
        struct MockS2 {
            pending_recorded: bool,
            stale_ended: bool,
            apply_err: bool,
            apply_err_cleaned: bool,
            sel_after: bool,
        }
        impl Scenario2EscPort for MockS2 {
            fn record_pending(&mut self, _t: u64) { self.pending_recorded = true; }
            fn end_stale_comp(&mut self) { self.stale_ended = true; }
            fn apply_doc(&mut self, _o: &Out) -> std::result::Result<(), u32> {
                if self.apply_err { Err(1) } else { Ok(()) }
            }
            fn end_comp_and_release_on_apply_err(&mut self) { self.apply_err_cleaned = true; }
            fn on_applied(&mut self, _o: &Out, _t: u64) -> bool { self.sel_after }
        }

        // Reply::Pending -> EnteredPending (records pending_ctx / pending_key_meta, aborts keypad open).
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: false, apply_err_cleaned: false, sel_after: false };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Pending, 100), Scenario2EscOutcome::EnteredPending);
        assert!(m.pending_recorded);

        // Reply::Pass -> StaleCleaned.
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: false, apply_err_cleaned: false, sel_after: false };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Pass, 100), Scenario2EscOutcome::StaleCleaned);
        assert!(m.stale_ended);

        // took_over -> StaleCleaned.
        let mut o_to = out_with("你", "", -1, 0, vec![]);
        o_to.took_over = true;
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: false, apply_err_cleaned: false, sel_after: false };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Out(o_to), 100), Scenario2EscOutcome::StaleCleaned);
        assert!(m.stale_ended);

        // core_error && !took_over -> CoreErrorKeep.
        let mut o_err = out_with("你", "", 0, 1, vec!["你"]);
        o_err.core_error = true;
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: false, apply_err_cleaned: false, sel_after: false };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Out(o_err), 100), Scenario2EscOutcome::CoreErrorKeep);
        assert!(!m.stale_ended && !m.apply_err_cleaned);

        // apply_doc Err -> ApplyFailed (end_composition + release).
        let o_ok = out_with("你", "", -1, 0, vec![]);
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: true, apply_err_cleaned: false, sel_after: false };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Out(o_ok.clone()), 100), Scenario2EscOutcome::ApplyFailed);
        assert!(m.apply_err_cleaned);

        // apply_doc Ok but sel_open still true -> StillSelOpen (fail-closed!).
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: false, apply_err_cleaned: false, sel_after: true };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Out(o_ok.clone()), 100), Scenario2EscOutcome::StillSelOpen);

        // apply_doc Ok and sel_open == false -> ReadyToOpenKeypad.
        let mut m = MockS2 { pending_recorded: false, stale_ended: false, apply_err: false, apply_err_cleaned: false, sel_after: false };
        assert_eq!(process_scenario2_esc_reply(&mut m, Reply::Out(o_ok), 100), Scenario2EscOutcome::ReadyToOpenKeypad);

        // Composing insert_symbol reply handling: Pass, took_over, core_error, apply Err, comp_ended, composing.
        struct MockIns {
            stale_ended: bool,
            apply_err: bool,
            apply_err_cleaned: bool,
            applied_count: usize,
        }
        impl InsertSymbolSessionPort for MockIns {
            fn end_stale_comp(&mut self) { self.stale_ended = true; }
            fn apply_doc(&mut self, _o: &Out) -> std::result::Result<(), u32> {
                if self.apply_err { Err(1) } else { Ok(()) }
            }
            fn end_comp_and_release_on_apply_err(&mut self) { self.apply_err_cleaned = true; }
            fn on_applied(&mut self, _o: &Out, _t: u64) { self.applied_count += 1; }
        }
        let mut mi = MockIns { stale_ended: false, apply_err: false, apply_err_cleaned: false, applied_count: 0 };
        assert_eq!(process_insert_symbol_reply(&mut mi, Reply::Pass, 10), InsertSymbolReplyOutcome::PassCleaned);
        assert!(mi.stale_ended);

        let mut o_to = out_with("", "", -1, 0, vec![]);
        o_to.took_over = true;
        let mut mi = MockIns { stale_ended: false, apply_err: false, apply_err_cleaned: false, applied_count: 0 };
        assert_eq!(process_insert_symbol_reply(&mut mi, Reply::Out(o_to), 10), InsertSymbolReplyOutcome::TookOverCleaned);
        assert!(mi.stale_ended);

        let mut o_ce = out_with("你", "", -1, 0, vec![]);
        o_ce.core_error = true;
        o_ce.pending = true;
        let mut mi = MockIns { stale_ended: false, apply_err: false, apply_err_cleaned: false, applied_count: 0 };
        assert_eq!(
            process_insert_symbol_reply(&mut mi, Reply::Out(o_ce), 10),
            InsertSymbolReplyOutcome::CoreErrorKeep { pending: true, pred_pending: false }
        );

        let o_end = out_with("", "你！", -1, 0, vec![]);
        let mut mi = MockIns { stale_ended: false, apply_err: true, apply_err_cleaned: false, applied_count: 0 };
        assert_eq!(process_insert_symbol_reply(&mut mi, Reply::Out(o_end.clone()), 10), InsertSymbolReplyOutcome::ApplyFailed);
        assert!(mi.apply_err_cleaned);

        let mut mi = MockIns { stale_ended: false, apply_err: false, apply_err_cleaned: false, applied_count: 0 };
        assert_eq!(
            process_insert_symbol_reply(&mut mi, Reply::Out(o_end), 10),
            InsertSymbolReplyOutcome::Applied { comp_ended: true, pending: false, pred_pending: false }
        );
        assert_eq!(mi.applied_count, 1);
    }

    #[cfg(windows)]
    mod win_tests {
        use super::*;
        use std::cell::Cell;
        use windows::Win32::Foundation::{E_NOTIMPL, FALSE, RECT, TRUE};
        use windows::Win32::UI::TextServices::{
            IEnumTfContextViews, IEnumTfContexts, IEnumTfProperties, ITfCompartmentMgr_Impl, ITfContextView, ITfContext_Impl, ITfDocumentMgr_Impl, ITfEditSession, ITfProperty, ITfRange,
            ITfRangeBackup, ITfReadOnlyProperty, ITfThreadMgr_Impl, TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_SELECTION, TS_STATUS,
        };
        use windows_core::{OutRef, HRESULT};

        struct MockPort {
            has_comp: bool,
            end_stale_called: bool,
            reset_kind_called: bool,
            apply_called: bool,
            cand_closed_called: Cell<bool>,
            poll_ended_called: Cell<bool>,
            page_keys_open: Cell<bool>,
            sel_open: Cell<bool>,
            hint_shown: Cell<bool>,
            key_answered_called: Cell<bool>,
            poll_sync_called: Cell<bool>,
        }

        impl Default for MockPort {
            fn default() -> Self {
                Self {
                    has_comp: true,
                    end_stale_called: false,
                    reset_kind_called: false,
                    apply_called: false,
                    cand_closed_called: Cell::new(false),
                    poll_ended_called: Cell::new(false),
                    page_keys_open: Cell::new(true),
                    sel_open: Cell::new(true),
                    hint_shown: Cell::new(false),
                    key_answered_called: Cell::new(false),
                    poll_sync_called: Cell::new(false),
                }
            }
        }

        impl SetAsciiSessionPort for MockPort {
            fn note_mode(&mut self, _ascii: bool) {}
            fn end_stale_comp(&mut self) {
                self.end_stale_called = true;
                self.has_comp = false;
            }
            fn reset_last_char_kind(&mut self) {
                self.reset_kind_called = true;
            }
            fn apply_out(&mut self, _out: &Out) -> bool {
                self.apply_called = true;
                true
            }
            fn capture_cand(&mut self, _out: &Out, _t_out: u64) -> Option<cand::Show> {
                None
            }
            fn capture_hint(&mut self, _out: &Out, t_out: u64) -> Option<cand::HintShow> {
                Some(cand::HintShow { hint: Hint::EnglishBreak, rect: RECT::default(), owner: HWND::default(), t_out, candidate_size: 0 })
            }
            fn capture_modehint(&mut self) -> Option<modehint::HintTarget> {
                Some(modehint::HintTarget { rect: RECT::default(), owner: HWND::default() })
            }
            fn has_comp(&self) -> bool {
                self.has_comp
            }
            fn on_apply_err(&mut self) {}
        }

        impl SetAsciiOuterPort for MockPort {
            fn cand_closed(&self) {
                self.page_keys_open.set(false);
                self.sel_open.set(false);
                self.cand_closed_called.set(true);
            }
            fn poll_ended(&self) {
                self.poll_ended_called.set(true);
            }
            fn apply_ui(&self, page_keys_open: bool, sel_open: bool, action: RowAction<PopupShow>) {
                self.page_keys_open.set(page_keys_open);
                self.sel_open.set(sel_open);
                match action {
                    RowAction::Replace(Some(PopupShow::Hint(_))) => {
                        self.hint_shown.set(true);
                    }
                    RowAction::Replace(Some(PopupShow::Cand(_))) => {
                        self.hint_shown.set(false);
                    }
                    RowAction::Replace(None) | RowAction::Hide | RowAction::KeepWaitingOrHide => {
                        self.hint_shown.set(false);
                        self.cand_closed_called.set(true);
                    }
                }
            }
            fn key_answered(&self, _pending: bool, _pred_pending: bool, _t_out: u64) {
                self.key_answered_called.set(true);
            }
            fn poll_sync(&self) {
                self.poll_sync_called.set(true);
            }
            fn sync_layout_sink(&self) {}
        }

        fn base_out() -> Out {
            Out {
                config_gen: 1,
                ran: true,
                core_error: false,
                took_over: false,
                handled: true,
                pending: false,
                pred_pending: false,
                full_width: false,
                commit: Vec::new(),
                preedit: "abc".encode_utf16().collect(),
                cursor_utf16: 3,
                candidate_selected: -1,
                candidate_first: 0,
                candidate_total: 0,
                candidate_vertical: 0,
                candidate_columns: 0,
                english_run_utf16_start: 0,
                english_run_utf16_len: 3,
                active_span_utf16_start: 0,
                active_span_utf16_len: 0,
                unfinished_span_utf16_start: 0,
                unfinished_span_utf16_len: 0,
                candidate_keys: 0,
                user_word_marking: false,
                user_word_result: 0,
                candidates: Vec::new(),
            }
        }

        #[test]
        fn set_ascii_reply_pass_ends_stale_composition_closes_cand_and_stops_poller() {
            let mut port = MockPort::default();
            let outcome = process_set_ascii_reply(&mut port, Reply::Pass, 42, true);
            assert!(port.end_stale_called && port.reset_kind_called && !port.has_comp && !port.apply_called);
            let hint = finish_set_ascii(&port, true, outcome);
            assert!(hint.is_none());
            assert!(port.cand_closed_called.get() && !port.page_keys_open.get() && !port.sel_open.get() && port.poll_ended_called.get());
        }

        #[test]
        fn set_ascii_took_over_and_core_error_skips_doc_apply_and_ends_stale() {
            let mut port = MockPort::default();
            let mut out = base_out();
            out.took_over = true;
            out.core_error = true;
            out.handled = false;
            out.preedit.clear();
            let outcome = process_set_ascii_reply(&mut port, Reply::Out(out), 99, true);
            assert!(port.end_stale_called && port.reset_kind_called && !port.apply_called);
            let _ = finish_set_ascii(&port, true, outcome);
            assert!(port.cand_closed_called.get() && !port.page_keys_open.get() && !port.sel_open.get());
        }

        #[test]
        fn set_ascii_english_run_suppresses_break_hint_in_ascii_mode_while_keeping_cand_flags_false() {
            let mut port = MockPort::default();
            let out = base_out();
            let outcome = process_set_ascii_reply(&mut port, Reply::Out(out), 77, true);
            assert!(port.apply_called && matches!(outcome.action, RowAction::Hide));
            let mode_hint = finish_set_ascii(&port, true, outcome);
            assert!(mode_hint.is_some());
            assert!(
                !port.hint_shown.get() && !port.page_keys_open.get() && !port.sel_open.get(),
                "ASCII mode must suppress break hint while keeping page_keys_open == false and sel_open == false"
            );
        }

        #[test]
        fn set_ascii_english_run_shows_break_hint_when_not_ascii_while_keeping_cand_flags_false() {
            let mut port = MockPort::default();
            let out = base_out();
            let outcome = process_set_ascii_reply(&mut port, Reply::Out(out), 77, false);
            assert!(port.apply_called && matches!(outcome.action, RowAction::Replace(Some(PopupShow::Hint(_)))));
            let mode_hint = finish_set_ascii(&port, true, outcome);
            assert!(mode_hint.is_some());
            assert!(
                port.hint_shown.get() && !port.page_keys_open.get() && !port.sel_open.get(),
                "english break hint must keep page_keys_open == false and sel_open == false"
            );
        }

        #[implement(ITfFunction, ITfFnConfigure)]
        struct DualCom;

        impl ITfFunction_Impl for DualCom_Impl {
            fn GetDisplayName(&self) -> Result<BSTR> {
                Ok(BSTR::new())
            }
        }

        impl ITfFnConfigure_Impl for DualCom_Impl {
            fn Show(&self, _hwnd: HWND, _langid: u16, _profile: *const GUID) -> Result<()> {
                Ok(())
            }
        }

        #[test]
        fn com_identity_compares_canonical_iunknown() {
            let a = ComObject::new(DualCom);
            let b = ComObject::new(DualCom);
            let a_fn: ITfFunction = a.to_interface();
            let a_cfg: ITfFnConfigure = a.to_interface();
            let a_u1: IUnknown = a_fn.cast().unwrap();
            let a_u2: IUnknown = a_cfg.cast().unwrap();
            let b_fn: ITfFunction = b.to_interface();
            // Distinct interface vtable pointers on the same COM object have identical IUnknown.
            assert_ne!(a_fn.as_raw(), a_cfg.as_raw());
            assert!(same_com_identity(&a_u1, &a_u2));
            assert!(same_com_identity(&a_fn, &a_fn.clone()));
            assert!(!same_com_identity(&a_fn, &b_fn));
        }

        #[implement(ITfDocumentMgr)]
        struct MockDocMgr;

        impl ITfDocumentMgr_Impl for MockDocMgr_Impl {
            fn CreateContext(&self, _tidowner: u32, _dwflags: u32, _punk: Ref<'_, IUnknown>, _ppic: OutRef<'_, ITfContext>, _pectextstore: *mut u32) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Push(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Pop(&self, _dwflags: u32) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetTop(&self) -> Result<ITfContext> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetBase(&self) -> Result<ITfContext> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumContexts(&self) -> Result<IEnumTfContexts> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        /// Runs inside a call of the text service into the App, as an App's own message loop would.
        type Hook = RefCell<Option<Rc<dyn Fn()>>>;

        fn run_hook(hook: &Hook) {
            let f = hook.borrow().clone();
            if let Some(f) = f {
                f();
            }
        }

        /// What `MockContext` does with an asynchronous write session.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum AsyncWriteMode {
            Refused,
            /// Runs it before `RequestEditSession` returns.
            Now,
            /// Keeps it for `run_next_queued_write`.
            Queue,
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum AsyncReadMode {
            DefaultErr,
            ErrFail,
            SyncInvoke(u32),
            Queue,
        }

        use windows::Win32::UI::TextServices::ITfInsertAtSelection;
        #[implement(ITfContext, ITfSource, ITfInsertAtSelection, ITfCompartmentMgr)]
        struct MockContext {
            /// `GUID_COMPARTMENT_KEYBOARD_DISABLED` is set.
            disabled: Cell<bool>,
            /// The `InputScope` cannot be read (`FAIL_CLOSED`).
            scope_fails: Cell<bool>,
            /// `Some`: `InsertTextAtSelection` works, and this is what it was given.
            inserted: RefCell<Option<Vec<u16>>>,
            dim: ITfDocumentMgr,
            sync_read_requests: Cell<u32>,
            advise_count: Cell<u32>,
            unadvise_count: Cell<u32>,
            next_cookie: Cell<u32>,
            sinks: RefCell<Vec<(u32, ITfTextLayoutSink)>>,
            view: RefCell<Option<ITfContextView>>,
            input_scope_prop: RefCell<Option<ITfReadOnlyProperty>>,
            async_read_mode: Cell<AsyncReadMode>,
            async_read_requests: Cell<u32>,
            queued_reads: RefCell<Vec<ITfEditSession>>,
            selection_range: RefCell<Option<ITfRange>>,
            takes_selection: Cell<bool>,
            sync_write_requests: Cell<u32>,
            sync_write_invoke: Cell<Option<u32>>,
            async_write_requests: Cell<u32>,
            async_write_mode: Cell<AsyncWriteMode>,
            queued_writes: RefCell<Vec<ITfEditSession>>,
            /// Run at the end of every request for a write session, granted or refused, before `RequestEditSession` returns.
            before_return: Hook,
            attr_prop: RefCell<Option<ITfProperty>>,
            /// `takes_edit_sink`: `AdviseSink` takes the probe of event 116 as well (not counted in `advise_count`).
            #[cfg(feature = "timing")]
            takes_edit_sink: Cell<bool>,
            #[cfg(feature = "timing")]
            edit_sink: RefCell<Option<(u32, windows::Win32::UI::TextServices::ITfTextEditSink)>>,
            /// What `InWriteSession` says; `None`: it fails.
            #[cfg(feature = "timing")]
            in_write: Cell<Option<bool>>,
        }

        impl MockContext {
            fn new(dim: ITfDocumentMgr) -> Self {
                Self {
                    disabled: Cell::new(false),
                    scope_fails: Cell::new(false),
                    inserted: RefCell::new(None),
                    dim,
                    sync_read_requests: Cell::new(0),
                    advise_count: Cell::new(0),
                    unadvise_count: Cell::new(0),
                    next_cookie: Cell::new(1),
                    sinks: RefCell::new(Vec::new()),
                    view: RefCell::new(None),
                    input_scope_prop: RefCell::new(None),
                    async_read_mode: Cell::new(AsyncReadMode::DefaultErr),
                    async_read_requests: Cell::new(0),
                    queued_reads: RefCell::new(Vec::new()),
                    selection_range: RefCell::new(None),
                    takes_selection: Cell::new(false),
                    sync_write_requests: Cell::new(0),
                    sync_write_invoke: Cell::new(None),
                    async_write_requests: Cell::new(0),
                    async_write_mode: Cell::new(AsyncWriteMode::Refused),
                    queued_writes: RefCell::new(Vec::new()),
                    before_return: RefCell::new(None),
                    attr_prop: RefCell::new(None),
                    #[cfg(feature = "timing")]
                    takes_edit_sink: Cell::new(false),
                    #[cfg(feature = "timing")]
                    edit_sink: RefCell::new(None),
                    #[cfg(feature = "timing")]
                    in_write: Cell::new(None),
                }
            }

            fn run_next_queued_write(&self) {
                let es = self.queued_writes.borrow_mut().remove(0);
                // SAFETY: live queued edit session in test.
                unsafe { es.DoEditSession(1) }.unwrap();
            }

            fn run_next_queued_read(&self, ec: u32) -> bool {
                let es = {
                    let mut q = self.queued_reads.borrow_mut();
                    if q.is_empty() { None } else { Some(q.remove(0)) }
                };
                if let Some(es) = es {
                    // SAFETY: live queued edit session in test.
                    let _ = unsafe { es.DoEditSession(ec) };
                    true
                } else {
                    false
                }
            }

            fn fire_layout_change(&self, self_ctx: &ITfContext, code: TfLayoutCode) -> Result<()> {
                let sinks: Vec<ITfTextLayoutSink> = self.sinks.borrow().iter().map(|(_, s)| s.clone()).collect();
                let view = self.view.borrow().clone();
                for s in sinks {
                    // SAFETY: live sink and context in test.
                    unsafe {
                        match view.as_ref() {
                            Some(v) => s.OnLayoutChange(self_ctx, code, v)?,
                            None => s.OnLayoutChange(self_ctx, code, None)?,
                        }
                    }
                }
                Ok(())
            }
        }

        impl windows::Win32::UI::TextServices::ITfSource_Impl for MockContext_Impl {
            fn AdviseSink(&self, riid: *const GUID, punk: Ref<'_, IUnknown>) -> Result<u32> {
                if riid.is_null() {
                    return Err(Error::from(E_INVALIDARG));
                }
                #[cfg(feature = "timing")]
                // SAFETY: as below.
                if self.takes_edit_sink.get() && unsafe { *riid } == windows::Win32::UI::TextServices::ITfTextEditSink::IID {
                    let cookie = self.next_cookie.replace(self.next_cookie.get() + 1);
                    *self.edit_sink.borrow_mut() = Some((cookie, punk.ok()?.cast()?));
                    return Ok(cookie);
                }
                // SAFETY: caller passes valid GUID pointer in test.
                if unsafe { *riid } != ITfTextLayoutSink::IID {
                    return Err(Error::from(E_NOINTERFACE));
                }
                let sink: ITfTextLayoutSink = punk.ok()?.cast()?;
                let cookie = self.next_cookie.get();
                self.next_cookie.set(cookie + 1);
                self.advise_count.set(self.advise_count.get() + 1);
                self.sinks.borrow_mut().push((cookie, sink));
                Ok(cookie)
            }

            fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
                #[cfg(feature = "timing")]
                if self.edit_sink.borrow().as_ref().is_some_and(|(c, _)| *c == dwcookie) {
                    let gone = self.edit_sink.borrow_mut().take();
                    drop(gone);
                    return Ok(());
                }
                let mut sinks = self.sinks.borrow_mut();
                if let Some(pos) = sinks.iter().position(|(c, _)| *c == dwcookie) {
                    sinks.remove(pos);
                    self.unadvise_count.set(self.unadvise_count.get() + 1);
                    Ok(())
                } else {
                    Err(Error::from(E_INVALIDARG))
                }
            }
        }

        impl ITfCompartmentMgr_Impl for MockContext_Impl {
            fn GetCompartment(&self, rguid: *const GUID) -> Result<windows::Win32::UI::TextServices::ITfCompartment> {
                // SAFETY: caller passes valid GUID pointer in test.
                if self.disabled.get() && !rguid.is_null() && unsafe { *rguid } == GUID_COMPARTMENT_KEYBOARD_DISABLED {
                    return Ok(ComObject::new(MockModeCompartment { open: Rc::new(Cell::new(1)), set_fails: Rc::new(Cell::new(false)) }).to_interface());
                }
                Err(Error::from(E_NOTIMPL))
            }
            fn ClearCompartment(&self, _tid: u32, _rguid: *const GUID) -> Result<()> {
                Ok(())
            }
            fn EnumCompartments(&self) -> Result<windows::Win32::System::Com::IEnumGUID> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        impl windows::Win32::UI::TextServices::ITfInsertAtSelection_Impl for MockContext_Impl {
            fn InsertTextAtSelection(&self, _ec: u32, _dwflags: windows::Win32::UI::TextServices::INSERT_TEXT_AT_SELECTION_FLAGS, pchtext: &PCWSTR, cch: i32) -> Result<ITfRange> {
                let mut inserted = self.inserted.borrow_mut();
                let (Some(text), Some(range)) = (inserted.as_mut(), self.selection_range.borrow().clone()) else {
                    return Err(Error::from(E_NOTIMPL));
                };
                // SAFETY: the caller gives `cch` units at `pchtext`.
                text.extend_from_slice(unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) });
                Ok(range)
            }
            fn InsertEmbeddedAtSelection(&self, _ec: u32, _dwflags: u32, _pdataobject: Ref<'_, windows::Win32::System::Com::IDataObject>) -> Result<ITfRange> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        impl ITfContext_Impl for MockContext_Impl {
            fn RequestEditSession(&self, _tid: u32, pes: Ref<'_, ITfEditSession>, dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS) -> Result<HRESULT> {
                if dwflags == doc::SYNC_WRITE {
                    self.sync_write_requests.set(self.sync_write_requests.get() + 1);
                    if let Some(ec) = self.sync_write_invoke.get() {
                        let es = pes.ok()?;
                        // SAFETY: live edit session invoked synchronously in test.
                        unsafe { es.DoEditSession(ec)? };
                        run_hook(&self.before_return);
                        return Ok(windows::Win32::Foundation::S_OK);
                    }
                    run_hook(&self.before_return);
                }
                if dwflags == doc::ASYNC_WRITE {
                    self.async_write_requests.set(self.async_write_requests.get() + 1);
                    let granted = match self.async_write_mode.get() {
                        AsyncWriteMode::Refused => Err(Error::from(E_NOTIMPL)),
                        AsyncWriteMode::Now => {
                            let es = pes.ok()?;
                            // SAFETY: live edit session, run at once as TF_ES_ASYNCDONTCARE allows.
                            unsafe { es.DoEditSession(1)? };
                            Ok(windows::Win32::Foundation::S_OK)
                        }
                        AsyncWriteMode::Queue => {
                            self.queued_writes.borrow_mut().push(pes.ok()?.clone());
                            Ok(windows::Win32::Foundation::S_OK)
                        }
                    };
                    run_hook(&self.before_return);
                    return granted;
                }
                if dwflags == doc::SYNC_READ {
                    self.sync_read_requests.set(self.sync_read_requests.get() + 1);
                }
                if dwflags == doc::ASYNC_READ {
                    self.async_read_requests.set(self.async_read_requests.get() + 1);
                    match self.async_read_mode.get() {
                        AsyncReadMode::DefaultErr => return Err(Error::from(E_NOTIMPL)),
                        AsyncReadMode::ErrFail => return Err(Error::from(windows::Win32::Foundation::E_FAIL)),
                        AsyncReadMode::SyncInvoke(ec) => {
                            let es = pes.ok()?;
                            // SAFETY: live edit session invoking synchronously per TF_ES_ASYNCDONTCARE.
                            unsafe { es.DoEditSession(ec)? };
                            return Ok(windows::Win32::Foundation::S_OK);
                        }
                        AsyncReadMode::Queue => {
                            let es = pes.ok()?;
                            self.queued_reads.borrow_mut().push(es.clone());
                            return Ok(windows::Win32::Foundation::S_OK);
                        }
                    }
                }
                Err(Error::from(E_NOTIMPL))
            }
            fn InWriteSession(&self, _tid: u32) -> Result<BOOL> {
                #[cfg(feature = "timing")]
                if let Some(own) = self.in_write.get() {
                    return Ok(own.into());
                }
                Err(Error::from(E_NOTIMPL))
            }
            fn GetSelection(&self, _ec: u32, _ulindex: u32, ulcount: u32, pselection: *mut TF_SELECTION, pcfetched: *mut u32) -> Result<()> {
                let Some(range) = self.selection_range.borrow().clone() else {
                    return Err(Error::from(E_NOTIMPL));
                };
                if ulcount == 0 || pselection.is_null() || pcfetched.is_null() {
                    return Err(Error::from(E_INVALIDARG));
                }
                // SAFETY: caller provides writable `pselection` and `pcfetched` for at least 1 entry.
                unsafe {
                    *pselection = TF_SELECTION {
                        range: std::mem::ManuallyDrop::new(Some(range)),
                        ..Default::default()
                    };
                    *pcfetched = 1;
                }
                Ok(())
            }
            fn SetSelection(&self, _ec: u32, _ulcount: u32, _pselection: *const TF_SELECTION) -> Result<()> {
                if self.takes_selection.get() { Ok(()) } else { Err(Error::from(E_NOTIMPL)) }
            }
            fn GetStart(&self, _ec: u32) -> Result<ITfRange> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetEnd(&self, _ec: u32) -> Result<ITfRange> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetActiveView(&self) -> Result<ITfContextView> {
                self.view.borrow().clone().ok_or_else(|| Error::from(E_NOTIMPL))
            }
            fn EnumViews(&self) -> Result<IEnumTfContextViews> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetStatus(&self) -> Result<TS_STATUS> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetProperty(&self, _guidprop: *const GUID) -> Result<ITfProperty> {
                self.attr_prop.borrow().clone().ok_or_else(|| Error::from(E_NOTIMPL))
            }
            fn GetAppProperty(&self, guidprop: *const GUID) -> Result<ITfReadOnlyProperty> {
                // SAFETY: caller passes valid GUID pointer in test.
                if !guidprop.is_null() && unsafe { *guidprop } == windows::Win32::UI::TextServices::GUID_PROP_INPUTSCOPE {
                    if self.scope_fails.get() {
                        return Err(Error::from(windows::Win32::Foundation::E_FAIL));
                    }
                    if let Some(prop) = self.input_scope_prop.borrow().clone() {
                        return Ok(prop);
                    }
                }
                Err(Error::from(E_NOTIMPL))
            }
            fn TrackProperties(&self, _prgprop: *const *const GUID, _cprop: u32, _prgappprop: *const *const GUID, _cappprop: u32) -> Result<ITfReadOnlyProperty> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumProperties(&self) -> Result<IEnumTfProperties> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
                Ok(self.dim.clone())
            }
            fn CreateRangeBackup(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<ITfRangeBackup> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        #[test]
        fn on_key_down_passthrough_updates_last_char_kind_identically_to_test_key_down() {
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx: ITfContext = ComObject::new(MockContext::new(dim.clone())).to_interface();

            let svc_test = ComObject::new(TextService::new());
            let svc_key = ComObject::new(TextService::new());
            svc_test.active.set(true);
            svc_test.was_activated.set(true);
            svc_key.active.set(true);
            svc_key.was_activated.set(true);
            svc_test.ascii_dims.borrow_mut().push(dim.clone());
            svc_key.ascii_dims.borrow_mut().push(dim);

            // 1. ascii_mode && !composing_now passthrough exits: OnKeyDown updates last_char_kind identically to OnTestKeyDown.
            for (vk, expected) in [(0x41usize, LastCharKind::Ascii), (0x20, LastCharKind::Other), (0xBC, LastCharKind::Other), (0x25, LastCharKind::Unknown)] {
                svc_test.last_char_kind.set(LastCharKind::Han);
                svc_key.last_char_kind.set(LastCharKind::Han);
                assert_eq!(svc_test.OnTestKeyDown(Ref::from(&ctx), WPARAM(vk), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc_key.OnKeyDown(Ref::from(&ctx), WPARAM(vk), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc_test.last_char_kind.get(), expected, "OnTestKeyDown vk {vk:#x}");
                assert_eq!(svc_key.last_char_kind.get(), svc_test.last_char_kind.get(), "OnKeyDown parity vk {vk:#x}");
            }

            // 2. map_key == None passthrough exit (Zhuyin mode, non-composing): both invalidate to Unknown.
            // Use VKs outside `SPECIAL`/`KEYPAD`/`OEM`/alnum: VK_F1 (0x70), VK_PRIOR (0x21, unmapped when !page_keys_open), VK_F2 (0x71).
            svc_test.ascii_dims.borrow_mut().clear();
            svc_key.ascii_dims.borrow_mut().clear();
            for vk in [0x70usize, 0x21, 0x71] {
                svc_test.last_char_kind.set(LastCharKind::Han);
                svc_key.last_char_kind.set(LastCharKind::Han);
                assert_eq!(svc_test.OnTestKeyDown(Ref::from(&ctx), WPARAM(vk), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc_key.OnKeyDown(Ref::from(&ctx), WPARAM(vk), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc_test.last_char_kind.get(), LastCharKind::Unknown);
                assert_eq!(svc_key.last_char_kind.get(), svc_test.last_char_kind.get());
            }
            // 2b. Keypad digit VK_NUMPAD0 (0x60) in non-composing Zhuyin mode passes through and records Ascii.
            svc_test.last_char_kind.set(LastCharKind::Han);
            svc_key.last_char_kind.set(LastCharKind::Han);
            assert_eq!(svc_test.OnTestKeyDown(Ref::from(&ctx), WPARAM(0x60), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(svc_key.OnKeyDown(Ref::from(&ctx), WPARAM(0x60), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(svc_test.last_char_kind.get(), LastCharKind::Ascii);
            assert_eq!(svc_key.last_char_kind.get(), LastCharKind::Ascii);

            // 3. map_key == None while composing_now (sel_open == true): neither overwrites Han.
            // VK_F1 (0x70) and VK_PRIOR (0x21 when page_keys_open == false) stay unmapped even with sel_open == true.
            svc_test.sel_open.set(true);
            svc_key.sel_open.set(true);
            for vk in [0x70usize, 0x21] {
                svc_test.last_char_kind.set(LastCharKind::Han);
                svc_key.last_char_kind.set(LastCharKind::Han);
                assert_eq!(svc_test.OnTestKeyDown(Ref::from(&ctx), WPARAM(vk), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc_key.OnKeyDown(Ref::from(&ctx), WPARAM(vk), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc_test.last_char_kind.get(), LastCharKind::Han);
                assert_eq!(svc_key.last_char_kind.get(), svc_test.last_char_kind.get());
            }
        }

        struct MockPollPort {
            comp_id: usize,
            asked: Cell<bool>,
        }

        impl poll::Port for MockPollPort {
            fn comp(&self) -> Option<usize> {
                Some(self.comp_id)
            }
            fn now_us(&self) -> u64 {
                0
            }
            fn ask(&mut self, _acked: u64) -> Asked {
                self.asked.set(true);
                Asked::Idle { pending: false, pred_pending: false }
            }
            fn write(&mut self, _out: &Out) -> WriteOutcome {
                WriteOutcome::Changed
            }
            fn on_snapshot(&mut self, _out: &Out) {}
            fn on_idle(&mut self, _pred_pending: bool) {}
            fn give_up(&mut self) {}
            fn record(&mut self, _event: u32, _a: u64, _b: u64) {}
        }

        #[test]
        fn shift_msg_scancodes_and_key_sink_on_key_down_up_paths() {
            // Win11 RichEditD2DPT sends VK_SHIFT (0x10) with hardware scan code 0x2A (LShift) or 0x36 (RShift).
            let l_down = 0x002A_0001isize;
            let l_up = 0xC02A_0001u32 as i32 as isize;
            let r_down = 0x0036_0001isize;
            let r_up = 0xC036_0001u32 as i32 as isize;
            assert_eq!(shift_tap::shift_side_from_msg(0x10, l_down), Some(shift_tap::ShiftSide::Left));
            assert_eq!(shift_tap::shift_side_from_msg(0x10, l_up), Some(shift_tap::ShiftSide::Left));
            assert_eq!(shift_tap::shift_side_from_msg(0x10, r_down), Some(shift_tap::ShiftSide::Right));
            assert_eq!(shift_tap::shift_side_from_msg(0x10, r_up), Some(shift_tap::ShiftSide::Right));

            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            // Non-Shift OnKeyDown interrupts an in-progress Shift press even without OnTestKeyDown.
            svc.shift_tap.borrow_mut().on_shift_down(
                shift_tap::ShiftSide::Left,
                false,
                shift_tap::ShiftEnv { left_down: true, ..Default::default() },
                1000,
            );
            assert!(!svc.observe_shift_or_interrupt_down(0x41, LPARAM(0x001E_0001)));
            assert_eq!(svc.OnKeyUp(Ref::default(), WPARAM(0x10), LPARAM(l_up)).unwrap(), FALSE);
            assert_eq!(svc.OnKeyUp(Ref::default(), WPARAM(0x41), LPARAM(0xC01E_0001u32 as i32 as isize)).unwrap(), FALSE);
            // Direct Shift observation returns true for Shift VKs and OnKeyUp returns Ok(FALSE).
            assert!(svc.observe_shift_or_interrupt_down(0x10, LPARAM(l_down)));
            assert_eq!(svc.OnKeyUp(Ref::default(), WPARAM(0x10), LPARAM(l_up)).unwrap(), FALSE);
        }

        #[test]
        fn shift_key_down_skips_poller_bump_and_key_up_returns_false() {
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            svc.shift_tap.borrow_mut().on_shift_down(
                shift_tap::ShiftSide::Left,
                false,
                shift_tap::ShiftEnv { left_down: true, ..Default::default() },
                1000,
            );
            assert!(svc.idle_hint.borrow_mut().on_typing_key(true, false, 1000));
            assert!(!svc.idle_hint.borrow_mut().on_typing_key(true, false, 1050));
            <TextService_Impl as ITfKeyEventSink_Impl>::OnSetFocus(&svc, TRUE).unwrap();
            let env_up = shift_tap::ShiftEnv::default();
            assert_eq!(svc.shift_tap.borrow_mut().on_shift_up(shift_tap::ShiftSide::Left, env_up, 1060), None);
            assert!(svc.idle_hint.borrow_mut().on_typing_key(true, false, 1070), "OnSetFocus resets idle_hint");

            svc.last_char_kind.set(LastCharKind::Han);
            let l_down = 0x002A_0001isize;
            let l_up = 0xC02A_0001u32 as i32 as isize;
            // Arm poller and take a tick request; Shift OnKeyDown must not bump poller generation
            // or overwrite `last_char_kind`, and OnTestKeyUp / OnKeyUp always return FALSE.
            svc.poller.borrow_mut().key_answered(true, false, 100, 1000, |_, _, _| {});
            let req = svc.poller.borrow_mut().tick(130, Some(7), false).expect("tick armed");
            assert_eq!(svc.OnTestKeyDown(Ref::default(), WPARAM(0x10), LPARAM(l_down)).unwrap(), FALSE);
            assert_eq!(svc.OnKeyDown(Ref::default(), WPARAM(0x10), LPARAM(l_down)).unwrap(), FALSE);
            assert_eq!(svc.last_char_kind.get(), LastCharKind::Han);
            assert_eq!(svc.OnTestKeyUp(Ref::default(), WPARAM(0x10), LPARAM(l_up)).unwrap(), FALSE);
            assert_eq!(svc.OnKeyUp(Ref::default(), WPARAM(0x10), LPARAM(l_up)).unwrap(), FALSE);
            let mut port = MockPollPort { comp_id: 7, asked: Cell::new(false) };
            svc.poller.borrow_mut().session(req, &mut port);
            assert!(port.asked.get(), "Shift OnKeyDown must not invalidate pending poll generation");
        }

        #[implement(ITfDocumentMgr)]
        struct FakeDocMgr;

        impl windows::Win32::UI::TextServices::ITfDocumentMgr_Impl for FakeDocMgr_Impl {
            fn CreateContext(
                &self,
                _tidowner: u32,
                _dwflags: u32,
                _punk: Ref<'_, IUnknown>,
                _ppic: windows_core::OutRef<'_, ITfContext>,
                _pectextstore: *mut u32,
            ) -> Result<()> {
                Err(Error::from_hresult(E_INVALIDARG))
            }
            fn Push(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
                Ok(())
            }
            fn Pop(&self, _dwflags: u32) -> Result<()> {
                Ok(())
            }
            fn GetTop(&self) -> Result<ITfContext> {
                Err(Error::from_hresult(E_INVALIDARG))
            }
            fn GetBase(&self) -> Result<ITfContext> {
                Err(Error::from_hresult(E_INVALIDARG))
            }
            fn EnumContexts(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfContexts> {
                Err(Error::from_hresult(E_INVALIDARG))
            }
        }

        #[implement(windows::Win32::UI::TextServices::ITfLangBarItemSink)]
        struct CountingLangBarSink {
            flags: RefCell<Vec<u32>>,
        }

        impl windows::Win32::UI::TextServices::ITfLangBarItemSink_Impl for CountingLangBarSink_Impl {
            fn OnUpdate(&self, dwflags: u32) -> Result<()> {
                self.flags.borrow_mut().push(dwflags);
                Ok(())
            }
        }

        /// WIN-W12 §1.1: verifies that taskbar `OnClick` toggles per-document ASCII mode and fires
        /// `OnUpdate(TF_LBI_ICON | TF_LBI_TOOLTIP | TF_LBI_STATUS)`, and that `ascii_dims` survives across focus checks.
        #[test]
        fn langbar_onclick_toggles_ascii_mode_and_notifies_sink() {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::UI::TextServices::{ITfLangBarItemSink, TF_LBI_CLK_LEFT, TF_LBI_ICON, TF_LBI_STATUS, TF_LBI_TOOLTIP};

            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            let dim: ITfDocumentMgr = ComObject::new(FakeDocMgr).to_interface();
            *svc.last_focus_dim.borrow_mut() = Some(dim.clone());

            let btn = ComObject::new(LangBarButton::new(svc.clone(), false, false));
            *svc.langbar.borrow_mut() = Some(btn.clone());

            let sink_obj = ComObject::new(CountingLangBarSink { flags: RefCell::new(Vec::new()) });
            let sink_unk: IUnknown = sink_obj.to_interface::<ITfLangBarItemSink>().cast().unwrap();
            let src: ITfSource = btn.to_interface();
            // SAFETY: live COM objects.
            let cookie = unsafe { src.AdviseSink(&ITfLangBarItemSink::IID, &sink_unk) }.expect("AdviseSink");

            assert!(!svc.is_ascii_dim(&dim));
            let btn_if: ITfLangBarItemButton = btn.to_interface();
            // SAFETY: live COM object, left click.
            unsafe { btn_if.OnClick(TF_LBI_CLK_LEFT, POINT::default(), std::ptr::null()) }.expect("OnClick 1");
            assert!(svc.is_ascii_dim(&dim), "left click must switch document to English mode");
            assert_eq!(sink_obj.flags.borrow().last().copied(), Some(TF_LBI_ICON | TF_LBI_TOOLTIP | TF_LBI_STATUS));

            // Second left click returns to Chinese mode.
            // SAFETY: live COM object, left click.
            unsafe { btn_if.OnClick(TF_LBI_CLK_LEFT, POINT::default(), std::ptr::null()) }.expect("OnClick 2");
            assert!(!svc.is_ascii_dim(&dim), "second left click must return document to Chinese mode");
            assert_eq!(sink_obj.flags.borrow().len(), 2);

            // Cleanup: unadvise and detach to break cycle cleanly.
            // SAFETY: live COM objects.
            let _ = unsafe { src.UnadviseSink(cookie) };
            btn.detach();
            *svc.langbar.borrow_mut() = None;
        }

        #[implement(windows::Win32::UI::TextServices::ITfCompartment)]
        struct MockClosedCompartment;

        impl windows::Win32::UI::TextServices::ITfCompartment_Impl for MockClosedCompartment_Impl {
            fn SetValue(&self, _tid: u32, _pvarvalue: *const VARIANT) -> Result<()> {
                Ok(())
            }
            fn GetValue(&self) -> Result<VARIANT> {
                Ok(VARIANT::from(0i32))
            }
        }

        #[implement(ITfThreadMgr, ITfCompartmentMgr)]
        struct MockClosedThreadMgr;

        impl ITfThreadMgr_Impl for MockClosedThreadMgr_Impl {
            fn Activate(&self) -> Result<u32> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Deactivate(&self) -> Result<()> {
                Ok(())
            }
            fn CreateDocumentMgr(&self) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumDocumentMgrs(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfDocumentMgrs> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetFocus(&self) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn SetFocus(&self, _pdimfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> {
                Ok(())
            }
            fn AssociateFocus(&self, _hwnd: HWND, _pdimnew: Ref<'_, ITfDocumentMgr>) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn IsThreadFocus(&self) -> Result<BOOL> {
                Ok(TRUE)
            }
            fn GetFunctionProvider(&self, _clsid: *const GUID) -> Result<ITfFunctionProvider> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumFunctionProviders(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfFunctionProviders> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetGlobalCompartment(&self) -> Result<ITfCompartmentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        impl ITfCompartmentMgr_Impl for MockClosedThreadMgr_Impl {
            fn GetCompartment(&self, rguid: *const GUID) -> Result<windows::Win32::UI::TextServices::ITfCompartment> {
                // SAFETY: caller passes valid GUID pointer in test.
                if !rguid.is_null() && unsafe { *rguid } == GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
                    Ok(ComObject::new(MockClosedCompartment).to_interface())
                } else {
                    Err(Error::from(E_NOTIMPL))
                }
            }
            fn ClearCompartment(&self, _tid: u32, _rguid: *const GUID) -> Result<()> {
                Ok(())
            }
            fn EnumCompartments(&self) -> Result<windows::Win32::System::Com::IEnumGUID> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        #[implement(windows::Win32::UI::TextServices::ITfCompartment)]
        struct MockModeCompartment {
            open: Rc<Cell<i32>>,
            set_fails: Rc<Cell<bool>>,
        }

        impl windows::Win32::UI::TextServices::ITfCompartment_Impl for MockModeCompartment_Impl {
            fn SetValue(&self, _tid: u32, pvarvalue: *const VARIANT) -> Result<()> {
                if self.set_fails.get() {
                    return Err(Error::from(windows::Win32::Foundation::E_FAIL));
                }
                // SAFETY: the text service passes a live VARIANT.
                let value = unsafe { pvarvalue.as_ref() }.and_then(|v| i32::try_from(v).ok()).ok_or_else(|| Error::from(E_INVALIDARG))?;
                self.open.set(value);
                Ok(())
            }
            fn GetValue(&self) -> Result<VARIANT> {
                Ok(VARIANT::from(self.open.get()))
            }
        }

        /// A thread manager with the two things the mode logic reads: a real `OPENCLOSE` value and the TSF focus.
        #[implement(ITfThreadMgr, ITfCompartmentMgr)]
        struct MockModeThreadMgr {
            open: Rc<Cell<i32>>,
            set_fails: Rc<Cell<bool>>,
            focus: RefCell<Option<ITfDocumentMgr>>,
        }

        impl ITfThreadMgr_Impl for MockModeThreadMgr_Impl {
            fn Activate(&self) -> Result<u32> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Deactivate(&self) -> Result<()> {
                Ok(())
            }
            fn CreateDocumentMgr(&self) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumDocumentMgrs(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfDocumentMgrs> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetFocus(&self) -> Result<ITfDocumentMgr> {
                self.focus.borrow().clone().ok_or_else(|| Error::from(E_NOTIMPL))
            }
            fn SetFocus(&self, _pdimfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> {
                Ok(())
            }
            fn AssociateFocus(&self, _hwnd: HWND, _pdimnew: Ref<'_, ITfDocumentMgr>) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn IsThreadFocus(&self) -> Result<BOOL> {
                Ok(TRUE)
            }
            fn GetFunctionProvider(&self, _clsid: *const GUID) -> Result<ITfFunctionProvider> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumFunctionProviders(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfFunctionProviders> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetGlobalCompartment(&self) -> Result<ITfCompartmentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        impl ITfCompartmentMgr_Impl for MockModeThreadMgr_Impl {
            fn GetCompartment(&self, rguid: *const GUID) -> Result<windows::Win32::UI::TextServices::ITfCompartment> {
                // SAFETY: caller passes valid GUID pointer in test.
                if !rguid.is_null() && unsafe { *rguid } == GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
                    Ok(ComObject::new(MockModeCompartment { open: self.open.clone(), set_fails: self.set_fails.clone() }).to_interface())
                } else {
                    Err(Error::from(E_NOTIMPL))
                }
            }
            fn ClearCompartment(&self, _tid: u32, _rguid: *const GUID) -> Result<()> {
                Ok(())
            }
            fn EnumCompartments(&self) -> Result<windows::Win32::System::Com::IEnumGUID> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        /// An active text service on `MockModeThreadMgr`, driven through its real sinks in the order Windows calls them.
        struct ModeRig {
            svc: ComObject<TextService>,
            mgr: ComObject<MockModeThreadMgr>,
            open: Rc<Cell<i32>>,
            /// While set, every `SetValue` on `OPENCLOSE` fails and leaves the value as it was.
            set_fails: Rc<Cell<bool>>,
        }

        impl ModeRig {
            fn new() -> Self {
                TEST_KEYBOARD_ELSEWHERE.with(|k| k.set(false));
                let open = Rc::new(Cell::new(1));
                let set_fails = Rc::new(Cell::new(false));
                let mgr = ComObject::new(MockModeThreadMgr { open: open.clone(), set_fails: set_fails.clone(), focus: RefCell::new(None) });
                let svc = ComObject::new(TextService::new());
                svc.active.set(true);
                svc.was_activated.set(true);
                svc.last_openclose.set(true);
                *svc.thread_mgr.borrow_mut() = Some(mgr.to_interface());
                Self { svc, mgr, open, set_fails }
            }
            /// A document that has had the focus once, in Chinese mode, and has it now.
            fn focused_doc(&self) -> ITfDocumentMgr {
                let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                self.set_focus(Some(&dim), None);
                assert!(self.svc.keyboard_open() && !self.svc.is_ascii_dim(&dim));
                dim
            }
            fn set_focus(&self, to: Option<&ITfDocumentMgr>, prev: Option<&ITfDocumentMgr>) {
                let (to, prev) = (to.cloned(), prev.cloned());
                *self.mgr.focus.borrow_mut() = to.clone();
                <TextService_Impl as ITfThreadMgrEventSink_Impl>::OnSetFocus(&self.svc, Ref::from(&to), Ref::from(&prev)).unwrap();
            }
            /// `OPENCLOSE` written by somebody else (Windows, the host, or the user's `Ctrl+Space`).
            fn external_write(&self, open: bool) {
                self.open.set(i32::from(open));
                self.svc.OnChange(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE).unwrap();
            }
            fn is_chinese(&self, dim: &ITfDocumentMgr) -> bool {
                self.svc.keyboard_open() && !self.svc.is_ascii_dim(dim)
            }
        }

        #[test]
        fn close_written_right_after_the_window_was_left_does_not_stick_as_english() {
            // Order measured on Windows 11 (build 26300) with a TSF host that loses the foreground to another process:
            // OnSetFocus(NULL) at once, WM_KILLFOCUS 1 ms later, OnKillThreadFocus only about 110 ms after that.
            let rig = ModeRig::new();
            let a = rig.focused_doc();

            rig.set_focus(None, Some(&a));
            rig.external_write(false);
            assert!(!rig.svc.is_ascii_dim(&a), "a close with no document focused is not the last document's English choice");
            rig.svc.OnKillThreadFocus().unwrap();

            // Back: OnSetFocus(same document) first, OnSetThreadFocus about 100 ms later.
            rig.set_focus(Some(&a), None);
            assert!(rig.is_chinese(&a), "the document's own mode is back as soon as it has the focus");
            rig.svc.OnSetThreadFocus().unwrap();
            assert!(rig.is_chinese(&a));
            assert!(!rig.svc.unattributed_close.get());
        }

        #[test]
        fn close_written_with_no_document_focused_is_undone_when_the_same_document_returns() {
            // Same thread throughout (no OnKillThreadFocus): the focus goes to nothing and comes back to the same document.
            let rig = ModeRig::new();
            let a = rig.focused_doc();

            rig.set_focus(None, Some(&a));
            rig.external_write(false);
            assert!(rig.svc.unattributed_close.get());
            assert!(!rig.svc.is_ascii_dim(&a));

            rig.set_focus(Some(&a), None);
            assert!(rig.is_chinese(&a), "same document, no thread loss: the unattributed close alone asks for the restore");
            assert!(!rig.svc.unattributed_close.get());
        }

        #[test]
        fn close_written_while_the_keyboard_is_on_another_thread_is_not_recorded() {
            // The document still holds the TSF focus and OnKillThreadFocus has not arrived yet: only the foreground queue tells.
            let rig = ModeRig::new();
            let a = rig.focused_doc();

            TEST_KEYBOARD_ELSEWHERE.with(|k| k.set(true));
            rig.external_write(false);
            assert!(!rig.svc.is_ascii_dim(&a));
            assert!(rig.svc.unattributed_close.get());
            rig.svc.OnKillThreadFocus().unwrap();

            TEST_KEYBOARD_ELSEWHERE.with(|k| k.set(false));
            rig.svc.OnSetThreadFocus().unwrap();
            assert!(rig.is_chinese(&a));
            assert!(!rig.svc.unattributed_close.get());
        }

        #[test]
        fn first_key_after_the_return_restores_the_mode_before_any_focus_sink() {
            // OnSetThreadFocus comes about 100 ms after the window has the focus again: a key can be here first.
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let ctx: ITfContext = ComObject::new(MockContext::new(a.clone())).to_interface();

            rig.svc.OnKillThreadFocus().unwrap();
            rig.external_write(false);
            assert!(!rig.svc.keyboard_open() && !rig.svc.is_ascii_dim(&a));

            rig.svc.on_key_focus_reconcile(&ctx);
            assert!(rig.is_chinese(&a), "the key must not meet a close that nobody chose");
            assert!(!rig.svc.thread_unfocused.get() && !rig.svc.unattributed_close.get());
            assert!(rig.svc.sync_observed_openclose(), "nothing is left for the read-back to record");
            assert!(!rig.svc.is_ascii_dim(&a));
        }

        #[test]
        fn key_whose_restore_write_fails_leaves_the_restore_to_the_next_key() {
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let ctx: ITfContext = ComObject::new(MockContext::new(a.clone())).to_interface();

            rig.svc.OnKillThreadFocus().unwrap();
            rig.external_write(false);
            assert!(rig.svc.unattributed_close.get());

            rig.set_fails.set(true);
            rig.svc.on_key_focus_reconcile(&ctx);
            assert!(!rig.svc.keyboard_open(), "the write failed: OPENCLOSE is still the close nobody chose");
            assert!(rig.svc.unattributed_close.get(), "so the close is still unattributed");
            assert!(!rig.svc.is_ascii_dim(&a));

            // No focus sink in between: the next key alone has to try again.
            rig.set_fails.set(false);
            rig.svc.on_key_focus_reconcile(&ctx);
            assert!(rig.is_chinese(&a));
            assert!(!rig.svc.unattributed_close.get());
        }

        #[test]
        fn first_key_takes_an_open_that_no_onchange_reported_before_it_restores() {
            // The OPENCLOSE sink is advised fail-soft, so a write can reach no `OnChange`.
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let ctx: ITfContext = ComObject::new(MockContext::new(a.clone())).to_interface();
            rig.external_write(false);
            assert!(rig.svc.is_ascii_dim(&a) && !rig.svc.last_openclose.get());

            rig.svc.OnKillThreadFocus().unwrap();
            rig.open.set(1);

            rig.svc.on_key_focus_reconcile(&ctx);
            assert!(rig.is_chinese(&a), "the restore must not write the open back to closed");
            assert!(rig.svc.last_openclose.get() && !rig.svc.unattributed_close.get());
            assert!(rig.svc.sync_observed_openclose());
            assert!(!rig.svc.is_ascii_dim(&a));
        }

        #[test]
        fn first_key_keeps_english_over_an_open_that_onchange_reported_while_away() {
            // Same return, but the open went through `OnChange` while the thread was unfocused: the document's own mode wins,
            // as it does when a focus sink is first (`ctrl_space_on_the_focused_document_still_sets_and_keeps_english`).
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let ctx: ITfContext = ComObject::new(MockContext::new(a.clone())).to_interface();
            rig.external_write(false);

            rig.svc.OnKillThreadFocus().unwrap();
            rig.external_write(true);
            assert!(rig.svc.is_ascii_dim(&a) && rig.svc.last_openclose.get());

            rig.svc.on_key_focus_reconcile(&ctx);
            assert!(!rig.svc.keyboard_open() && rig.svc.is_ascii_dim(&a));
        }

        #[test]
        fn ctrl_space_on_the_focused_document_still_sets_and_keeps_english() {
            let rig = ModeRig::new();
            let a = rig.focused_doc();

            rig.external_write(false);
            assert!(rig.svc.is_ascii_dim(&a), "focused, seen, keyboard here: this is the user's Ctrl+Space");
            assert!(!rig.svc.unattributed_close.get());

            // English survives leaving and coming back, even if something opened the keyboard meanwhile.
            rig.set_focus(None, Some(&a));
            rig.svc.OnKillThreadFocus().unwrap();
            rig.external_write(true);
            assert!(rig.svc.is_ascii_dim(&a));
            rig.set_focus(Some(&a), None);
            rig.svc.OnSetThreadFocus().unwrap();
            assert!(!rig.svc.keyboard_open() && rig.svc.is_ascii_dim(&a));

            // A key in this state restores nothing: English stays English.
            let ctx: ITfContext = ComObject::new(MockContext::new(a.clone())).to_interface();
            rig.svc.on_key_focus_reconcile(&ctx);
            assert!(!rig.svc.keyboard_open() && rig.svc.is_ascii_dim(&a));

            // Ctrl+Space again: back to Chinese.
            rig.external_write(true);
            assert!(rig.is_chinese(&a));
        }

        #[test]
        fn read_back_of_a_close_follows_the_same_guard() {
            // `sync_observed_openclose` is the path for a change that reached no `OnChange`.
            let rig = ModeRig::new();
            let a = rig.focused_doc();

            *rig.mgr.focus.borrow_mut() = None;
            rig.open.set(0);
            assert!(!rig.svc.sync_observed_openclose());
            assert!(!rig.svc.is_ascii_dim(&a), "no document focused: the last one does not take the close");
            assert!(rig.svc.unattributed_close.get());

            rig.set_focus(Some(&a), None);
            assert!(rig.is_chinese(&a));

            rig.open.set(0);
            assert!(!rig.svc.sync_observed_openclose());
            assert!(rig.svc.is_ascii_dim(&a), "focused and seen: recorded as before");
        }

        /// A composition in `dim`, which has the focus, in an app that grants (`Some`) or refuses write sessions.
        fn composing_in(rig: &ModeRig, dim: &ITfDocumentMgr, granted: bool) -> (ComObject<MockContext>, ITfContext) {
            let ctx_obj = ComObject::new(MockContext::new(dim.clone()));
            ctx_obj.sync_write_invoke.set(granted.then_some(1));
            let ctx: ITfContext = ctx_obj.to_interface();
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let composition: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
            *rig.svc.comp.borrow_mut() = Some(Comp::new(composition, ctx.clone()));
            rig.svc.sel_open.set(true);
            (ctx_obj, ctx)
        }

        /// Issue #693: Ctrl+Space with something composed. The window goes at once, the document is in English, and where neither the app nor the host goes
        /// along the composition is not left open for the next letter to be typed in front of it.
        #[test]
        fn ctrl_space_over_a_composition_switches_it_and_leaves_no_window() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // The breaker is the whole process's: no other test may open it meanwhile.
            let _timeouts = client::test_timeouts();
            for granted in [true, false] {
                let rig = ModeRig::new();
                let a = rig.focused_doc();
                let (ctx_obj, ctx) = composing_in(&rig, &a, granted);

                rig.external_write(false);
                assert!(rig.svc.is_ascii_dim(&a) && !rig.svc.keyboard_open(), "granted {granted}: English");
                assert!(!rig.svc.sel_open.get() && !rig.svc.page_keys_open.get(), "granted {granted}: no window");
                assert!(ctx_obj.sync_write_requests.get() >= 1);
                // There is no host here, so a granted session ends the composition; a refused one asks again, later.
                assert_eq!(rig.svc.comp.borrow().is_none(), granted);
                assert_eq!(ctx_obj.async_write_requests.get(), u32::from(!granted));

                let letter = |vk: usize| rig.svc.OnTestKeyDown(Ref::from(&Some(ctx.clone())), WPARAM(vk), LPARAM(0)).unwrap();
                if granted {
                    assert_eq!(letter(0x4F), FALSE, "nothing composed: the app types it");
                } else {
                    assert_eq!(letter(0x4F), TRUE, "still composed: not the app's");
                    // The app refuses `OnKeyDown` too: the composition is given up before the letter goes.
                    assert_eq!(rig.svc.OnKeyDown(Ref::from(&Some(ctx.clone())), WPARAM(0x4F), LPARAM(0)).unwrap(), FALSE);
                    assert!(rig.svc.comp.borrow().is_none());
                }
                assert!(rig.svc.is_ascii_dim(&a) && !rig.svc.keyboard_open(), "and the icon still says so");
            }
            cand::destroy();
        }

        /// The same with a key in flight: nothing is asked of the app or the host, the switch waits for the answer, and letters are kept from the app.
        #[test]
        fn ctrl_space_behind_a_key_in_flight_waits_for_its_answer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // The breaker is the whole process's: no other test may open it meanwhile.
            let _timeouts = client::test_timeouts();
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let (ctx_obj, ctx) = composing_in(&rig, &a, true);
            let _host = client::test_link_with_keys(ctx_id(&ctx), 1);
            rig.svc.set_pending_ctx(&ctx);
            rig.svc.poller.borrow_mut().enter_pending_key(client::now_ms());

            rig.external_write(false);
            assert!(rig.svc.is_ascii_dim(&a) && !rig.svc.sel_open.get());
            assert!(rig.svc.comp.borrow().is_some() && ctx_obj.sync_write_requests.get() == 0);
            assert!(!rig.svc.typed_ahead.borrow().is_empty());

            let key = Some(ctx.clone());
            assert_eq!(rig.svc.OnTestKeyDown(Ref::from(&key), WPARAM(0x4F), LPARAM(0)).unwrap(), TRUE);
            let t0 = Instant::now();
            assert_eq!(rig.svc.OnKeyDown(Ref::from(&key), WPARAM(0x4F), LPARAM(0)).unwrap(), TRUE);
            assert!(t0.elapsed() < Duration::from_millis(client::REPLY_MS), "kept, not waited for");
            assert_eq!(client::keys_in_flight(), 1, "and not sent");

            // Whatever gives the key in flight up takes the letter with it.
            rig.svc.end_own_composition();
            assert!(rig.svc.typed_ahead.borrow().is_empty());
            client::close();
            cand::destroy();
        }

        /// A lone Shift leaves OPENCLOSE open while it switches a composition to English. Ctrl+Space then closes it, which means Chinese here, and OPENCLOSE is
        /// opened again, but not from inside `OnChange`.
        #[test]
        fn ctrl_space_after_a_lone_shift_goes_back_in_one_press() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // The breaker is the whole process's: no other test may open it meanwhile.
            let _timeouts = client::test_timeouts();
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let (_ctx_obj, _ctx) = composing_in(&rig, &a, false);
            rig.svc.comp.borrow().as_ref().unwrap().ascii.set(true);
            rig.svc.add_ascii_dim(&a);

            rig.external_write(false);
            assert!(rig.is_chinese(&a) && !rig.svc.current_ascii_mode(), "one press");
            assert!(rig.open.get() == 0 && rig.svc.reopen_due.get(), "not written inside OnChange");
            assert!(rig.svc.sync_observed_openclose() && rig.open.get() == 1 && !rig.svc.reopen_due.get(), "at the next chance");
            assert!(rig.is_chinese(&a));

            // Nothing of it outlives the instance's activation.
            rig.svc.reopen_due.set(true);
            rig.svc.deactivate().unwrap();
            assert!(!rig.svc.reopen_due.get());

            // Two presses with nothing between them: English again.
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let (_ctx_obj, _ctx) = composing_in(&rig, &a, false);
            rig.svc.add_ascii_dim(&a);
            rig.external_write(false);
            rig.external_write(true);
            assert!(rig.svc.is_ascii_dim(&a) && !rig.svc.reopen_due.get());
            cand::destroy();
        }

        /// Ctrl+Z clears what is composed and is never the app's; its auto-repeat neither. Ctrl+V finds nothing composed and is the app's.
        #[test]
        fn undo_and_paste_over_a_composition() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // The breaker is the whole process's: no other test may open it meanwhile.
            let _timeouts = client::test_timeouts();
            let rig = ModeRig::new();
            let a = rig.focused_doc();
            let (_ctx_obj, ctx) = composing_in(&rig, &a, true);
            rig.svc.clear_on_undo_chord(&ctx, 0x5A);
            assert!(rig.svc.comp.borrow().is_none() && !rig.svc.sel_open.get());
            const REPEAT: isize = 1 << 30;
            assert_eq!(rig.svc.OnTestKeyDown(Ref::from(&Some(ctx.clone())), WPARAM(0x5A), LPARAM(REPEAT)).unwrap(), TRUE);

            for (granted, want) in [(true, ClipboardSettled::Yes), (false, ClipboardSettled::Refused)] {
                let (_ctx_obj, ctx) = composing_in(&rig, &a, granted);
                assert!(rig.svc.settle_clipboard_chord(&ctx, session_site::CLIPBOARD_IN_TEST, true) == want);
                assert_eq!(rig.svc.comp.borrow().is_none() && !rig.svc.sel_open.get(), granted);
            }
            rig.svc.end_own_composition();
            cand::destroy();
        }

        struct LastConfigGuard(Option<ClientConfig>);
        impl Drop for LastConfigGuard {
            fn drop(&mut self) {
                client::set_test_last_config(self.0);
            }
        }

        #[test]
        fn test_key_down_passthrough_fires_idle_hint_once_without_key_down_double_fire() {
            let _guard = LastConfigGuard(client::last_config());
            client::set_test_last_config(Some(ClientConfig { shift_toggle: true, ..ClientConfig::default() }));

            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();

            // (a) !keyboard_open() passthrough in OnTestKeyDown fires idle_hint once & stamps last_typing_ms;
            //     a subsequent OnKeyDown for the same key does NOT double-fire.
            let ctx_closed_obj = ComObject::new(MockContext::new(dim.clone()));
            let ctx_closed: ITfContext = ctx_closed_obj.to_interface();
            let svc_closed = ComObject::new(TextService::new());
            svc_closed.active.set(true);
            svc_closed.was_activated.set(true);
            *svc_closed.thread_mgr.borrow_mut() = Some(ComObject::new(MockClosedThreadMgr).to_interface());
            assert!(!svc_closed.keyboard_open());
            assert_eq!(svc_closed.idle_hint.borrow().last_typing_ms(), None);

            assert_eq!(svc_closed.OnTestKeyDown(Ref::from(&ctx_closed), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(ctx_closed_obj.sync_read_requests.get(), 1, "!keyboard_open OnTestKeyDown must fire idle_hint once");
            assert!(svc_closed.idle_hint.borrow().last_typing_ms().is_some(), "OnTestKeyDown must stamp last_typing_ms");

            assert_eq!(svc_closed.OnKeyDown(Ref::from(&ctx_closed), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(ctx_closed_obj.sync_read_requests.get(), 1, "subsequent OnKeyDown must not double-fire idle_hint");

            // (b) ascii_mode == true passthrough in OnTestKeyDown fires idle_hint once & stamps last_typing_ms;
            //     a subsequent OnKeyDown for the same key does NOT double-fire.
            let ctx_ascii_obj = ComObject::new(MockContext::new(dim.clone()));
            let ctx_ascii: ITfContext = ctx_ascii_obj.to_interface();
            let svc_ascii = ComObject::new(TextService::new());
            svc_ascii.active.set(true);
            svc_ascii.was_activated.set(true);
            svc_ascii.ascii_dims.borrow_mut().push(dim.clone());
            assert!(svc_ascii.keyboard_open());
            assert_eq!(svc_ascii.idle_hint.borrow().last_typing_ms(), None);

            assert_eq!(svc_ascii.OnTestKeyDown(Ref::from(&ctx_ascii), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(ctx_ascii_obj.sync_read_requests.get(), 1, "ascii_mode OnTestKeyDown must fire idle_hint once");
            assert!(svc_ascii.idle_hint.borrow().last_typing_ms().is_some(), "OnTestKeyDown must stamp last_typing_ms");

            assert_eq!(svc_ascii.OnKeyDown(Ref::from(&ctx_ascii), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(ctx_ascii_obj.sync_read_requests.get(), 1, "subsequent OnKeyDown must not double-fire idle_hint");

            // (c) shift_toggle == false stamps last_typing_ms without firing idle_hint.
            client::set_test_last_config(Some(ClientConfig { shift_toggle: false, ..ClientConfig::default() }));
            let ctx_off_obj = ComObject::new(MockContext::new(dim.clone()));
            let ctx_off: ITfContext = ctx_off_obj.to_interface();
            let svc_off = ComObject::new(TextService::new());
            svc_off.active.set(true);
            svc_off.was_activated.set(true);
            svc_off.ascii_dims.borrow_mut().push(dim);
            assert_eq!(svc_off.OnTestKeyDown(Ref::from(&ctx_off), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
            assert_eq!(ctx_off_obj.sync_read_requests.get(), 0, "shift_toggle == false must not fire idle_hint");
            assert!(svc_off.idle_hint.borrow().last_typing_ms().is_some());
        }

        #[implement(ITfRange)]
        struct MockRange {
            ctx: ITfContext,
        }

        thread_local! {
            /// Every text a `MockRange` of this thread was given.
            static WRITTEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
            /// Run by every `SetText` of a `MockRange` of this thread, so inside an edit session.
            static IN_SET_TEXT: Hook = const { RefCell::new(None) };
            /// The same for `EndComposition` of a `MockComposition`.
            static IN_END_COMPOSITION: Hook = const { RefCell::new(None) };
        }

        impl windows::Win32::UI::TextServices::ITfRange_Impl for MockRange_Impl {
            fn GetText(&self, _ec: u32, _dwflags: u32, _pchtext: windows_core::PWSTR, _cchmax: u32, pcch: *mut u32) -> Result<()> {
                if !pcch.is_null() {
                    // SAFETY: valid out pointer.
                    unsafe { *pcch = 0 };
                }
                Ok(())
            }
            fn SetText(&self, _ec: u32, _dwflags: u32, pchtext: &PCWSTR, cch: i32) -> Result<()> {
                if cch > 0 {
                    // SAFETY: the caller gives `cch` units at `pchtext`.
                    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) });
                    WRITTEN.with_borrow_mut(|w| w.push(text));
                }
                IN_SET_TEXT.with(run_hook);
                Ok(())
            }
            fn GetFormattedText(&self, _ec: u32) -> Result<windows::Win32::System::Com::IDataObject> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetEmbedded(&self, _ec: u32, _rguidservice: *const GUID, _riid: *const GUID) -> Result<IUnknown> {
                Err(Error::from(E_NOTIMPL))
            }
            fn InsertEmbedded(&self, _ec: u32, _dwflags: u32, _pdataobject: Ref<'_, windows::Win32::System::Com::IDataObject>) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn ShiftStart(&self, _ec: u32, cchreq: i32, pcch: *mut i32, _phalt: *const windows::Win32::UI::TextServices::TF_HALTCOND) -> Result<()> {
                if !pcch.is_null() {
                    // SAFETY: valid out pointer.
                    unsafe { *pcch = cchreq };
                }
                Ok(())
            }
            fn ShiftEnd(&self, _ec: u32, cchreq: i32, pcch: *mut i32, _phalt: *const windows::Win32::UI::TextServices::TF_HALTCOND) -> Result<()> {
                if !pcch.is_null() {
                    // SAFETY: valid out pointer.
                    unsafe { *pcch = cchreq };
                }
                Ok(())
            }
            fn ShiftStartToRange(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<()> {
                Ok(())
            }
            fn ShiftEndToRange(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<()> {
                Ok(())
            }
            fn ShiftStartRegion(&self, _ec: u32, _dir: windows::Win32::UI::TextServices::TfShiftDir) -> Result<BOOL> {
                Ok(FALSE)
            }
            fn ShiftEndRegion(&self, _ec: u32, _dir: windows::Win32::UI::TextServices::TfShiftDir) -> Result<BOOL> {
                Ok(FALSE)
            }
            fn IsEmpty(&self, _ec: u32) -> Result<BOOL> {
                Ok(FALSE)
            }
            fn Collapse(&self, _ec: u32, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<()> {
                Ok(())
            }
            fn IsEqualStart(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<BOOL> {
                Ok(FALSE)
            }
            fn IsEqualEnd(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<BOOL> {
                Ok(FALSE)
            }
            fn CompareStart(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<i32> {
                Ok(0)
            }
            fn CompareEnd(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<i32> {
                Ok(0)
            }
            fn AdjustForInsert(&self, _ec: u32, _cch: u32) -> Result<BOOL> {
                Ok(FALSE)
            }
            fn GetGravity(
                &self,
                _pgstart: *mut windows::Win32::UI::TextServices::TfGravity,
                _pgend: *mut windows::Win32::UI::TextServices::TfGravity,
            ) -> Result<()> {
                Ok(())
            }
            fn SetGravity(
                &self,
                _ec: u32,
                _gstart: windows::Win32::UI::TextServices::TfGravity,
                _gend: windows::Win32::UI::TextServices::TfGravity,
            ) -> Result<()> {
                Ok(())
            }
            fn Clone(&self) -> Result<ITfRange> {
                Ok(ComObject::new(MockRange { ctx: self.ctx.clone() }).to_interface())
            }
            fn GetContext(&self) -> Result<ITfContext> {
                Ok(self.ctx.clone())
            }
        }

        #[implement(ITfComposition)]
        struct MockComposition {
            range: ITfRange,
        }

        impl windows::Win32::UI::TextServices::ITfComposition_Impl for MockComposition_Impl {
            fn GetRange(&self) -> Result<ITfRange> {
                Ok(self.range.clone())
            }
            fn ShiftStart(&self, _ecwrite: u32, _pnewstart: Ref<'_, ITfRange>) -> Result<()> {
                Ok(())
            }
            fn ShiftEnd(&self, _ecwrite: u32, _pnewend: Ref<'_, ITfRange>) -> Result<()> {
                Ok(())
            }
            fn EndComposition(&self, _ecwrite: u32) -> Result<()> {
                IN_END_COMPOSITION.with(run_hook);
                Ok(())
            }
        }

        /// `MockContext` takes text and refuses every caret (`SetSelection`), attribute (`GetProperty`) and new composition: once the text is in,
        /// a refused caret or underline keeps the composition, and a later failure says that the text had gone in.
        #[test]
        fn doc_apply_tells_a_refused_caret_from_a_failure_and_whether_text_went_in() {
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx: ITfContext = ComObject::new(MockContext::new(dim)).to_interface();
            let svc = ComObject::new(TextService::new());
            let sink: ITfCompositionSink = svc.to_interface();
            let out = |commit: &str, preedit: &str| Out {
                ran: true,
                handled: true,
                commit: commit.encode_utf16().collect(),
                preedit: preedit.encode_utf16().collect(),
                cursor_utf16: preedit.encode_utf16().count() as u32,
                ..empty_out()
            };
            let open = || {
                let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
                let composition: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
                *svc.comp.borrow_mut() = Some(Comp::new(composition, ctx.clone()));
            };
            let apply = |o: &Out| {
                let mut kind = LastCharKind::Unknown;
                svc.apply_doc(1, &ctx, &sink, doc::Atoms::default(), o, false, &mut kind)
            };

            open();
            assert_eq!(apply(&out("", "ㄗ")), Ok(false), "the underline was refused, to be tried again");
            assert!(svc.comp.borrow().is_some(), "the composition goes on");
            assert_eq!(apply(&out("字", "")), Ok(true), "a commit with the caret refused");
            assert!(svc.comp.borrow().is_none());

            open();
            let e = apply(&out("字", "ㄗ")).expect_err("no new composition can start");
            assert!(e.wrote, "the commit before it is in the document");
            *svc.comp.borrow_mut() = None;
            let e = apply(&out("", "ㄗ")).expect_err("no composition can start");
            assert!(!e.wrote, "nothing written: the key may go to the app");
        }

        /// A service waiting for `n` keys of its own context, with a composition open there. The last value is the host's end of the pipe.
        fn waiting_service(n: u64) -> (ComObject<TextService>, ComObject<MockContext>, ITfContext, crate::pipeio::Pipe) {
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_obj = ComObject::new(MockContext::new(dim));
            let ctx: ITfContext = ctx_obj.to_interface();
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let composition: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
            *svc.comp.borrow_mut() = Some(Comp::new(composition, ctx.clone()));
            let host = client::test_link_with_keys(ctx_id(&ctx), n);
            svc.set_pending_ctx(&ctx);
            svc.poller.borrow_mut().enter_pending_key(client::now_ms());
            (svc, ctx_obj, ctx, host)
        }

        fn waits(svc: &ComObject<TextService>) -> (usize, bool, bool) {
            (client::keys_in_flight(), svc.pending_ctx.borrow().is_some(), svc.poller.borrow().in_pending_key())
        }

        #[test]
        fn the_layout_of_the_last_settings_says_whether_only_letters_go() {
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx: ITfContext = ComObject::new(MockContext::new(dim)).to_interface();
            let svc = ComObject::new(TextService::new());
            let sink: ITfCompositionSink = svc.to_interface();
            let was = client::last_config();
            let asked: Vec<bool> = [None, Some(0), Some(1), Some(2), Some(3)]
                .into_iter()
                .map(|layout| {
                    client::set_test_last_config(layout.map(|layout| ClientConfig { layout, ..ClientConfig::default() }));
                    RealPendingKeyPort::new(&svc, 1, &ctx, 1, ctx_id(&ctx), svc.atoms(), &sink, false).window_while_composing()
                })
                .collect();
            client::set_test_last_config(was);
            println!("{asked:?}");
            assert_eq!(asked, [false, false, false, true, true]);
        }

        #[test]
        fn the_last_answer_says_whether_letters_pick_and_text_is_marked() {
            let _count = client::test_timeouts();
            let (svc, _ctx_obj, ctx, host) = waiting_service(3);
            let sink: ITfCompositionSink = svc.to_interface();
            let live = || {
                let port = RealPendingKeyPort::new(&svc, 1, &ctx, 1, ctx_id(&ctx), svc.atoms(), &sink, false);
                (port.live_letters_pick(), port.live_marked())
            };
            assert_eq!(live(), (false, false));
            let word = |c: char| vec![c as u16];
            for (seq, keys, selected) in [(1, 0, 0), (2, 1, 0), (3, 0, -1)] {
                let open = Out { candidates: vec![word('他'), word('她')], candidate_total: 2, candidate_vertical: 1, ..empty_out() };
                let out = Out { ran: true, handled: true, preedit: word('他'), cursor_utf16: 1, candidate_selected: selected, candidate_keys: keys, user_word_marking: selected < 0, active_span_utf16_len: u32::from(selected < 0), ..if selected < 0 { empty_out() } else { open } };
                let f = shanjie_win_proto::encode_server(seq, &shanjie_win_proto::ServerMsg::Out(out)).unwrap();
                host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
                assert!(matches!(client::reap_pending_key(Some(client::now_ms() + 1_000)), ReapResult::Out(..)), "answer {seq}");
                assert_eq!(live(), (keys == 1, selected < 0), "answer {seq}");
            }
            svc.deactivate().unwrap();
        }

        fn answers(host: &crate::pipeio::Pipe, seq: u64, o: Out) {
            let preedit: Vec<u16> = "你好".encode_utf16().collect();
            let out = Out { ran: true, handled: true, cursor_utf16: 2, preedit, ..o };
            let f = shanjie_win_proto::encode_server(seq, &shanjie_win_proto::ServerMsg::Out(out)).unwrap();
            host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
        }

        /// The kind of the next key the host is asked about; `None`: 200 ms brought none.
        fn asked(host: &crate::pipeio::Pipe) -> Option<u32> {
            let f = match host.read_frame(Some(Instant::now() + Duration::from_millis(200))) {
                Ok(f) => f,
                Err(client::ERR_TIMEOUT_CODE) => return None,
                Err(code) => panic!("the text service has left the connection: {code}"),
            };
            match shanjie_win_proto::decode_client(&f) {
                Some((_, shanjie_win_proto::ClientMsg::Key { key, .. })) => Some(key.kind),
                _ => panic!("only keys are sent here"),
            }
        }

        const REPEAT: isize = 1 << 30;
        /// `Key.kind`.
        const ENTER: u32 = 3;
        const ESC: u32 = 6;

        /// `waiting_service` with its one key answered: nothing is in flight, and the text is marked or not. The next key is the second.
        fn answered_service(marked: bool) -> (ComObject<TextService>, ComObject<MockContext>, ITfContext, crate::pipeio::Pipe) {
            let (svc, ctx_obj, ctx, host) = waiting_service(1);
            ctx_obj.sync_write_invoke.set(Some(1));
            answers(&host, 1, Out { user_word_marking: marked, active_span_utf16_len: 1, ..empty_out() });
            let req = svc.poller.borrow_mut().tick_pending_key(client::now_ms()).unwrap();
            svc.pending_key_session(1, req, &ctx);
            assert_eq!((client::keys_in_flight(), svc.text_is_marked()), (0, marked));
            (svc, ctx_obj, ctx, host)
        }

        /// docs/spec/windows-tip.md §5.6: Enter on a mark, held down, and the host has gone, or no longer knows the text, or the app gives no edit session.
        /// Without a mark the first two end the text just the same, and the repeats are the app's.
        #[test]
        fn an_enter_on_a_mark_never_reaches_the_app() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            let _sends = client::test_send_keys();
            for marked in [true, false] {
                for case in ["the host is gone", "the host lost the text", "no edit session"] {
                    let (svc, ctx_obj, ctx, host) = answered_service(marked);
                    let host = match case {
                        "the host is gone" => {
                            drop(host);
                            None
                        }
                        "the host lost the text" => {
                            let lost = Out { ran: true, took_over: true, handled: false, ..empty_out() };
                            let f = shanjie_win_proto::encode_server(2, &shanjie_win_proto::ServerMsg::Out(lost)).unwrap();
                            host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
                            Some(host)
                        }
                        _ => {
                            ctx_obj.sync_write_invoke.set(None);
                            Some(host)
                        }
                    };
                    let some = Some(ctx);
                    let enter = |flags: isize| svc.OnKeyDown(Ref::from(&some), WPARAM(0x0D), LPARAM(flags)).unwrap().as_bool();
                    assert_eq!(enter(0), marked || case == "the host is gone", "{case}, marked {marked}: the press");
                    assert_eq!(svc.comp.borrow().is_some(), case == "no edit session", "{case}, marked {marked}: the text");
                    if marked {
                        for _ in 0..3 {
                            assert!(svc.OnTestKeyDown(Ref::from(&some), WPARAM(0x0D), LPARAM(REPEAT)).unwrap().as_bool() && enter(REPEAT), "{case}: a repeat");
                        }
                    }
                    svc.deactivate().unwrap();
                    drop(host);
                }
            }
            cand::destroy();
        }

        /// The same when something asked for a connection before the Enter, as Ctrl+Alt+G and the menu of the taskbar do: the dead one is dropped, and there is
        /// none, or a new one to a host that does not know the text. Once the text is gone, or no mark was on it, Enter is the app's.
        #[test]
        fn an_enter_on_a_mark_stays_here_after_the_connection_was_replaced() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            let _sends = client::test_send_keys();
            for marked in [true, false] {
                for new_host in [false, true] {
                    let what = format!("marked {marked}, new host {new_host}");
                    let (svc, _ctx_obj, ctx, host) = answered_service(marked);
                    drop(host);
                    assert!(!client::ready(), "there is no host to connect to");
                    let host = new_host.then(client::test_new_host);
                    assert!(svc.comp.borrow().is_some() && svc.text_is_marked() == marked, "{what}: the screen is as it was");
                    if let Some(host) = &host {
                        let lost = Out { ran: true, took_over: true, handled: false, ..empty_out() };
                        let f = shanjie_win_proto::encode_server(1, &shanjie_win_proto::ServerMsg::Out(lost)).unwrap();
                        host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
                    }
                    let some = Some(ctx);
                    let enter = |flags: isize| svc.OnKeyDown(Ref::from(&some), WPARAM(0x0D), LPARAM(flags)).unwrap().as_bool();
                    assert_eq!(enter(0), marked || !new_host, "{what}: the press");
                    if marked {
                        for _ in 0..3 {
                            assert!(svc.OnTestKeyDown(Ref::from(&some), WPARAM(0x0D), LPARAM(REPEAT)).unwrap().as_bool() && enter(REPEAT), "{what}: a repeat");
                        }
                    }
                    assert!(!svc.text_is_marked(), "{what}: the text is gone");
                    let _ = svc.OnKeyUp(Ref::from(&some), WPARAM(0x0D), LPARAM(REPEAT)).unwrap();
                    drop(host); // it would not answer, and the key would wait
                    assert!(!enter(0), "{what}: the next Enter is the app's");
                    svc.deactivate().unwrap();
                }
            }
            cand::destroy();
        }

        /// The same with a key still in flight: the app refuses, or the host has gone, or it says nothing and its time is over while Enter is held. Without a
        /// mark nothing is held back.
        #[test]
        fn an_enter_on_a_mark_stays_here_in_a_pause() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            let _sends = client::test_send_keys();
            for marked in [true, false] {
                for case in ["refused", "gone", "silent"] {
                    let what = format!("{case}, marked {marked}");
                    let (svc, ctx_obj, ctx, host) = waiting_service(2);
                    ctx_obj.sync_write_invoke.set(Some(1));
                    answers(&host, 1, Out { user_word_marking: marked, active_span_utf16_len: 1, ..empty_out() });
                    let req = svc.poller.borrow_mut().tick_pending_key(client::now_ms()).unwrap();
                    svc.pending_key_session(1, req, &ctx);
                    assert_eq!((client::keys_in_flight(), svc.text_is_marked()), (1, marked), "{what}");
                    if case == "refused" {
                        ctx_obj.sync_write_invoke.set(None);
                    }
                    let host = (case != "gone").then_some(host);
                    let some = Some(ctx);
                    let enter = |flags: isize| svc.OnKeyDown(Ref::from(&some), WPARAM(0x0D), LPARAM(flags)).unwrap().as_bool();
                    assert_eq!(enter(0), marked || case != "refused", "{what}: the press");
                    assert_eq!(svc.comp.borrow().is_some(), case == "silent", "{what}: the text");
                    assert_eq!(svc.eat_repeats_of.get(), marked.then_some(0x0D), "{what}");
                    if marked {
                        if case == "silent" {
                            client::test_expire_keys();
                        }
                        for _ in 0..3 {
                            assert!(svc.OnTestKeyDown(Ref::from(&some), WPARAM(0x0D), LPARAM(REPEAT)).unwrap().as_bool() && enter(REPEAT), "{what}: a repeat");
                        }
                        let _ = svc.OnKeyUp(Ref::from(&some), WPARAM(0x0D), LPARAM(REPEAT)).unwrap();
                        assert_eq!(svc.eat_repeats_of.get(), None, "{what}: let go of");
                    }
                    svc.deactivate().unwrap();
                    drop(host);
                }
            }
            cand::destroy();
        }

        /// docs/spec/windows-tip.md §3.15: Enter on a mark, held down. The host is asked once, the result stands below the text for a second, and the
        /// repeats stay here until the key is let go of.
        #[test]
        fn a_held_enter_on_a_mark_asks_the_host_once() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _sends = client::test_send_keys();
            let (svc, ctx_obj, ctx, host) = answered_service(true);
            let edit = create_test_edit_hwnd(false);
            let rect = RECT { left: 100, top: 200, right: 160, bottom: 220 };
            *ctx_obj.view.borrow_mut() = Some(ComObject::new(MockContextView::new(edit.0, Some(rect))).to_interface());
            let some = Some(ctx);
            let enter = |flags: isize| {
                let (w, l) = (WPARAM(0x0D), LPARAM(flags));
                (svc.OnTestKeyDown(Ref::from(&some), w, l).unwrap(), svc.OnKeyDown(Ref::from(&some), w, l).unwrap())
            };
            let shown = || cand::window_for_test().is_some_and(|(_, shown)| shown);

            answers(&host, 2, Out { user_word_result: 1, ..empty_out() });
            assert_eq!(enter(0), (TRUE, TRUE));
            assert_eq!(asked(&host), Some(ENTER));
            assert!(shown() && svc.inertia_timer_armed.get(), "the result is on the screen and will go");
            for _ in 0..8 {
                assert_eq!(enter(REPEAT), (TRUE, TRUE));
            }
            assert_eq!(asked(&host), None, "the repeats stay here");
            assert!(shown(), "and leave the result there");
            svc.presentation.borrow_mut().hide_at(client::now_ms());
            svc.check_inertia();
            assert!(!shown(), "its time is over");

            let _ = svc.OnKeyUp(Ref::from(&some), WPARAM(0x0D), LPARAM(REPEAT)).unwrap();
            answers(&host, 3, empty_out());
            assert_eq!(enter(0), (TRUE, TRUE));
            assert_eq!(asked(&host), Some(ENTER), "a new press is asked about");
            assert_eq!(svc.eat_repeats_of.get(), None);
            svc.deactivate().unwrap();
            cand::destroy();
        }

        /// The same when the answer comes late, as long as the key is still down then. (The keys of `waiting_service` are `A`.)
        #[test]
        fn a_late_result_holds_back_the_repeats_of_a_key_that_is_still_down() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _sends = client::test_send_keys();
            for held in [true, false] {
                let (svc, ctx_obj, ctx, host) = waiting_service(1);
                ctx_obj.sync_write_invoke.set(Some(1));
                TEST_KEY_DOWN.with(|k| k.set(held.then_some(0x41)));
                answers(&host, 1, Out { user_word_result: 1, ..empty_out() });
                answers(&host, 2, empty_out());
                assert_eq!(svc.OnKeyDown(Ref::from(&Some(ctx)), WPARAM(0x41), LPARAM(REPEAT)).unwrap(), TRUE);
                TEST_KEY_DOWN.with(|k| k.set(None));
                assert_eq!(asked(&host), (!held).then_some(keys::KIND_CHAR), "still down: {held}");
                svc.deactivate().unwrap();
            }
            cand::destroy();
        }

        /// docs/spec/windows-tip.md §5.4: with a key in flight Esc gives the text up, but where something is marked it is the host's to take that back.
        #[test]
        fn esc_in_a_pause_does_not_give_up_marked_text() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _sends = client::test_send_keys();
            for marked in [true, false] {
                let (svc, ctx_obj, ctx, host) = waiting_service(2);
                ctx_obj.sync_write_invoke.set(Some(1));
                let mark = || Out { user_word_marking: marked, active_span_utf16_len: 1, ..empty_out() };
                answers(&host, 1, mark());
                let req = svc.poller.borrow_mut().tick_pending_key(client::now_ms()).unwrap();
                svc.pending_key_session(1, req, &ctx);
                assert_eq!((client::keys_in_flight(), client::marked()), (1, marked));
                answers(&host, 2, mark());
                answers(&host, 3, empty_out());
                assert_eq!(svc.OnKeyDown(Ref::from(&Some(ctx)), WPARAM(0x1B), LPARAM(0)).unwrap(), TRUE);
                assert_eq!(svc.comp.borrow().is_some(), marked, "marked {marked}: the text is still there");
                if marked {
                    assert_eq!(asked(&host), Some(ESC));
                }
                assert_eq!(client::keys_in_flight(), 0);
                svc.deactivate().unwrap();
            }
            cand::destroy();
        }

        /// docs/spec/windows-tip.md §3.16: the keypad is open over marked text. Esc in a pause closes the keypad and leaves the text; Enter in a pause does
        /// nothing, for the answers may end the mark; with all of them in, it does what the hint says, and types no symbol.
        #[test]
        fn a_mark_comes_before_the_keypad() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _sends = client::test_send_keys();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
            let bytes = std::fs::read(&path).expect("read chewing-symbols.dat");
            keypad::set_test_categories(Some(shanjie_win_proto::symbols::SymbolMenu::parse(&bytes).unwrap().to_keypad_categories()));
            let open = || assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None), "the keypad opens");
            for marked in [true, false] {
                let (svc, ctx_obj, ctx, host) = waiting_service(2);
                ctx_obj.sync_write_invoke.set(Some(1));
                let mark = || Out { user_word_marking: marked, active_span_utf16_len: 1, ..empty_out() };
                answers(&host, 1, mark());
                let req = svc.poller.borrow_mut().tick_pending_key(client::now_ms()).unwrap();
                svc.pending_key_session(1, req, &ctx);
                let some = Some(ctx);
                let down = |vk: usize| assert_eq!(svc.OnKeyDown(Ref::from(&some), WPARAM(vk), LPARAM(0)).unwrap(), TRUE, "{vk:#x}, marked {marked}");
                open();
                down(0x1B);
                assert!(!keypad::is_open(), "marked {marked}: Esc closes the keypad");
                assert_eq!((svc.comp.borrow().is_some(), client::keys_in_flight()), (marked, usize::from(marked)), "marked {marked}: the text and the key in flight");
                if marked {
                    open();
                    for answered in [false, true] {
                        if answered {
                            answers(&host, 2, mark());
                        }
                        down(0x0D);
                        assert_eq!((asked(&host), client::keys_in_flight()), (None, usize::from(!answered)), "the answer is there: {answered}");
                        assert!(svc.comp.borrow().is_some() && svc.text_is_marked() && keypad::is_open(), "the answer is there: {answered}");
                    }
                    answers(&host, 3, Out { user_word_result: 1, ..empty_out() });
                    down(0x0D);
                    assert_eq!(asked(&host), Some(ENTER));
                    assert!(keypad::is_open() && !svc.text_is_marked(), "the next Enter is the keypad's");
                }
                svc.deactivate().unwrap();
            }
            keypad::clear_test_categories();
            cand::destroy();
        }

        /// Everywhere but where nothing may be shown, a mark and its result are named, also over a prediction row that is only shown.
        #[test]
        fn a_mark_is_named_but_not_in_a_password_field() {
            use windows::Win32::UI::TextServices::{ITfInputScope, IS_PASSWORD};
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (svc, ctx_obj, ctx, _host) = waiting_service(0);
            let (plain, password) = (create_test_edit_hwnd(false), create_test_edit_hwnd(true));
            let rect = RECT { left: 100, top: 200, right: 160, bottom: 220 };
            let view = ComObject::new(MockContextView::new(plain.0, Some(rect)));
            *ctx_obj.view.borrow_mut() = Some(view.to_interface());
            let scope: IUnknown = ComObject::new(MockInputScope { code: IS_PASSWORD }).to_interface::<ITfInputScope>().cast().unwrap();
            let scope: ITfReadOnlyProperty = ComObject::new(MockReadOnlyProp { ctx: ctx.clone(), scope }).to_interface();
            let row = Out { candidates: vec![vec!['嗎' as u16]], candidate_total: 1, candidate_vertical: 2, preedit: "你好".encode_utf16().collect(), ..empty_out() };
            let (marking, added) = (Out { user_word_marking: true, active_span_utf16_len: 1, ..row.clone() }, Out { user_word_result: 1, ..row });
            for (field, hwnd, scoped, named) in [("plain", plain.0, false, true), ("password control", password.0, false, false), ("password scope", plain.0, true, false)] {
                view.wnd.set(hwnd);
                *ctx_obj.input_scope_prop.borrow_mut() = scoped.then(|| scope.clone());
                for (o, hint) in [(&marking, Hint::Marking), (&added, Hint::WordResult(1))] {
                    let shown = match capture_action(1, &ctx, &svc.comp, &svc.last_anchor, o, 0, false, false) {
                        RowAction::Replace(Some(PopupShow::Hint(h))) => Some(h.hint),
                        RowAction::Replace(Some(PopupShow::Cand(_))) => panic!("{field}: a row covers the hint"),
                        _ => None,
                    };
                    assert_eq!(shown, named.then_some(hint), "{field}");
                }
            }
            svc.deactivate().unwrap();
        }

        #[test]
        fn the_wait_ends_with_the_last_key_in_flight_and_not_before() {
            let _count = client::test_timeouts();
            let (svc, _ctx_obj, ctx, host) = waiting_service(3);
            let answer = |seq: u64, text: &str| {
                let preedit: Vec<u16> = text.encode_utf16().collect();
                let out = Out { ran: true, handled: true, cursor_utf16: preedit.len() as u32, preedit, ..empty_out() };
                let f = shanjie_win_proto::encode_server(seq, &shanjie_win_proto::ServerMsg::Out(out)).unwrap();
                host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
            };
            let ask = || svc.poller.borrow_mut().tick_pending_key(client::now_ms()).expect("a session may be asked for");
            // The session was asked for, then another key joined: it still takes the answers that are in.
            let req = ask();
            svc.poller.borrow_mut().extend_pending_key(client::now_ms());
            answer(1, "ㄗ");
            answer(2, "ㄗㄨ");
            let gen = svc.presentation.borrow().generation();
            svc.pending_key_session(1, req, &ctx);
            assert_eq!(waits(&svc), (1, true, true));
            assert_eq!(svc.last_preedit.borrow().0, "ㄗㄨ".encode_utf16().collect::<Vec<u16>>());
            assert_ne!(svc.presentation.borrow().generation(), gen, "what the screen shows follows the answer");
            // A session of another context, or of an earlier wait, takes nothing.
            answer(3, "ㄗㄨㄛ");
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let other: ITfContext = ComObject::new(MockContext::new(dim)).to_interface();
            svc.pending_key_session(1, ask(), &other);
            assert_eq!(waits(&svc), (1, true, true));
            let old = ask();
            svc.poller.borrow_mut().enter_pending_key(client::now_ms());
            svc.pending_key_session(1, old, &ctx);
            assert_eq!(waits(&svc), (1, true, true));
            svc.pending_key_session(1, ask(), &ctx);
            assert_eq!(waits(&svc), (0, false, false));
            svc.deactivate().unwrap();
        }

        /// The answers are in, and the field stopped taking text after the keys were typed: disabled, a password control, a password `InputScope` (the
        /// browsers' way), or the service is off. Whoever takes the answers, and both key entries, none of their text is written. A field that is
        /// usable, or that cannot be read, gets it.
        #[test]
        fn late_answers_never_reach_a_field_that_stopped_taking_text() {
            use windows::Win32::UI::TextServices::{ITfInputScope, IS_PASSWORD};
            #[derive(Clone, Copy, Debug, PartialEq)]
            enum Field {
                Usable,
                Unreadable,
                ServiceOff,
                Disabled,
                PasswordEdit,
                PasswordScope,
            }
            type Taker = fn(&ComObject<TextService>, &ITfContext);
            fn timer(s: &ComObject<TextService>, c: &ITfContext) {
                let req = s.poller.borrow_mut().tick_pending_key(client::now_ms());
                if let Some(req) = req {
                    s.pending_key_session(1, req, c);
                }
            }
            // F1: a key that is let through or eaten without a word to the host.
            let takers: [(&str, Taker); 5] = [
                ("OnTestKeyDown", |s, c| {
                    let _ = s.OnTestKeyDown(Ref::from(&Some(c.clone())), WPARAM(0x70), LPARAM(0)).unwrap();
                }),
                ("OnKeyDown", |s, c| {
                    let _ = s.OnKeyDown(Ref::from(&Some(c.clone())), WPARAM(0x70), LPARAM(0)).unwrap();
                }),
                ("the timer", timer),
                ("the candidate window", |s, _| s.handle_cand_action(cand::CandAction::Pick(0))),
                ("the keypad", |s, _| s.handle_keypad_during_pending()),
            ];
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (plain, password) = (create_test_edit_hwnd(false), create_test_edit_hwnd(true));
            const LATE: &str = "ㄗㄨㄛ";
            for field in [Field::Usable, Field::Unreadable, Field::ServiceOff, Field::Disabled, Field::PasswordEdit, Field::PasswordScope] {
                for (by, take) in takers {
                    let _timeouts = client::test_timeouts();
                    let (svc, ctx_obj, ctx, host) = waiting_service(5);
                    ctx_obj.sync_write_invoke.set(Some(1));
                    let preedit: Vec<u16> = LATE.encode_utf16().collect();
                    for seq in 1..=5 {
                        let out = Out { ran: true, handled: true, cursor_utf16: preedit.len() as u32, preedit: preedit.clone(), ..empty_out() };
                        let f = shanjie_win_proto::encode_server(seq, &shanjie_win_proto::ServerMsg::Out(out)).unwrap();
                        host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
                    }
                    let view = |wnd: HWND| Some(ComObject::new(MockContextView::new(wnd, None)).to_interface());
                    match field {
                        Field::Usable => *ctx_obj.view.borrow_mut() = view(plain.0),
                        Field::Unreadable => ctx_obj.scope_fails.set(true),
                        Field::ServiceOff => svc.active.set(false),
                        Field::Disabled => ctx_obj.disabled.set(true),
                        Field::PasswordEdit => *ctx_obj.view.borrow_mut() = view(password.0),
                        Field::PasswordScope => {
                            let scope: IUnknown = ComObject::new(MockInputScope { code: IS_PASSWORD }).to_interface::<ITfInputScope>().cast().unwrap();
                            *ctx_obj.input_scope_prop.borrow_mut() = Some(ComObject::new(MockReadOnlyProp { ctx: ctx.clone(), scope }).to_interface());
                        }
                    }
                    WRITTEN.with_borrow_mut(Vec::clear);
                    take(&svc, &ctx);
                    if matches!(field, Field::ServiceOff | Field::Disabled | Field::PasswordEdit) && by.starts_with("On") {
                        assert_eq!(client::keys_in_flight(), 0, "{field:?}, {by}: the key entry gives them up itself");
                    }
                    if field == Field::Unreadable {
                        // SAFETY: a mock context; the cookie is not looked at.
                        assert!(unsafe { crate::privacy_gate::sample_context(1, &ctx, None) } == crate::privacy_gate::ScopeVerdict::FAIL_CLOSED);
                    }
                    // What the taker left (a key entry that cannot see an `InputScope`, a window that is off with the service) the timer finds.
                    if client::keys_in_flight() > 0 {
                        timer(&svc, &ctx);
                    }
                    let written = WRITTEN.with_borrow(|w| w.iter().any(|t| t.contains(LATE)));
                    assert_eq!(written, matches!(field, Field::Usable | Field::Unreadable), "{field:?}, {by}");
                    assert_eq!(waits(&svc), (0, false, false), "{field:?}, {by}");
                    assert_eq!(svc.comp.borrow().is_some(), written, "{field:?}, {by}: the composition goes with the text");
                    svc.deactivate().unwrap();
                }
            }
            cand::destroy();
        }

        /// The timer finds the front key out of its time, or the pipe broken: nothing of the wait is left, whether or not the app grants a session.
        #[test]
        fn the_timer_gives_up_keys_that_failed_at_once() {
            for broken in [true, false] {
                for granted in [true, false] {
                    let _timeouts = client::test_timeouts();
                    let (svc, ctx_obj, _ctx, host) = waiting_service(5);
                    ctx_obj.sync_write_invoke.set(granted.then_some(1));
                    svc.poll_tick();
                    assert_eq!(waits(&svc), (5, true, true), "nothing has come yet");
                    if broken {
                        drop(host);
                    } else {
                        client::test_expire_keys();
                    }
                    svc.poll_tick();
                    assert_eq!(waits(&svc), (0, false, false), "broken {broken}, granted {granted}");
                    assert!(svc.comp.borrow().is_none(), "broken {broken}, granted {granted}");
                    assert!(!client::blocked(), "one timeout, however many keys, does not open the breaker");
                    svc.deactivate().unwrap();
                }
            }
        }

        /// The settings change while a candidate window is open: the core goes on with the key habit that the window was opened with, and so does
        /// `OnTestKeyDown` until it closes. An answer that is newer than the settings at hand does not say which habit that is.
        #[test]
        fn the_window_keeps_the_scheme_it_was_opened_under() {
            use keys::WindowScheme::{Known, Unknown};
            let _guard = LastConfigGuard(client::last_config());
            let under = |key_scheme, config_gen| client::set_test_last_config(Some(ClientConfig { key_scheme, config_gen, ..ClientConfig::default() }));
            let svc = ComObject::new(TextService::new());
            let out = |config_gen: u64, selected: i32| Out { config_gen, candidate_selected: selected, candidate_vertical: 1, candidates: vec!["我".encode_utf16().collect()], candidate_total: 1, preedit: "我".encode_utf16().collect(), ..empty_out() };
            under(1, 5);
            svc.record_last_preedit(&out(5, 0), true);
            assert_eq!(svc.window_scheme.get(), Some(Known { scheme: 1, config_gen: 5 }));
            under(0, 6);
            svc.record_last_preedit(&out(6, 0), true);
            assert_eq!(svc.window_scheme.get(), Some(Known { scheme: 1, config_gen: 5 }), "still the same window");
            svc.note_window(&Out { core_error: true, ..empty_out() });
            assert!(svc.window_scheme.get().is_some(), "an answer that did nothing");
            svc.record_last_preedit(&out(6, -1), true);
            assert_eq!(svc.window_scheme.get(), None, "closed by an answer");
            // The settings changed again, and with keys in flight they were not asked for yet.
            svc.record_last_preedit(&out(7, 0), true);
            assert_eq!(svc.window_scheme.get(), Some(Unknown));
            under(1, 7);
            svc.record_last_preedit(&out(7, 0), true);
            assert_eq!(svc.window_scheme.get(), Some(Unknown), "until it closes");
            svc.set_sel_state(false, None);
            assert_eq!(svc.window_scheme.get(), None, "closed from here");
        }

        /// A `waiting_service` with `OK` typed ahead in English, in an app whose document takes text.
        fn waiting_with_ok(granted: bool) -> (ComObject<TextService>, ComObject<MockContext>, ITfContext, crate::pipeio::Pipe) {
            let (svc, ctx_obj, ctx, host) = waiting_service(1);
            ctx_obj.sync_write_invoke.set(granted.then_some(1));
            *ctx_obj.inserted.borrow_mut() = Some(Vec::new());
            *ctx_obj.selection_range.borrow_mut() = Some(ComObject::new(MockRange { ctx: ctx.clone() }).to_interface());
            for vk in [0x4F, 0x4B] {
                assert!(svc.typed_ahead.borrow_mut().push(vk, Mods { shift: true, ..Mods::default() }, true, 1));
            }
            (svc, ctx_obj, ctx, host)
        }

        /// The tick of the timer itself, with a host that is out of time or gone: the composition ends with its text, `OK` goes in behind it, and nothing typed
        /// ahead is kept for a later key. An app that refuses the session loses `OK`, but it does not stay in memory either.
        #[test]
        fn the_timer_types_what_was_typed_ahead_when_the_host_is_gone() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let plain = create_test_edit_hwnd(false);
            for broken in [true, false] {
                for granted in [true, false] {
                    let _timeouts = client::test_timeouts();
                    let (svc, ctx_obj, _ctx, host) = waiting_with_ok(granted);
                    *ctx_obj.view.borrow_mut() = Some(ComObject::new(MockContextView::new(plain.0, None)).to_interface());
                    svc.poll_tick_inner();
                    assert!(waits(&svc) == (1, true, true) && !svc.typed_ahead.borrow().is_empty(), "nothing has come yet");
                    WRITTEN.with_borrow_mut(Vec::clear);
                    if broken {
                        drop(host);
                    } else {
                        client::test_expire_keys();
                    }
                    svc.poll_tick_inner();
                    let what = format!("broken {broken}, granted {granted}");
                    let ok: Vec<u16> = if granted { "OK".encode_utf16().collect() } else { Vec::new() };
                    assert_eq!(*ctx_obj.inserted.borrow(), Some(ok), "{what}");
                    assert!(svc.typed_ahead.borrow().is_empty(), "{what}: at once, without another key");
                    assert!(svc.comp.borrow().is_none() && WRITTEN.with_borrow(Vec::is_empty), "{what}: what was composed is left as it is");
                    assert_eq!(waits(&svc), (0, false, false), "{what}");
                    assert!(!svc.sel_open.get());
                    svc.deactivate().unwrap();
                }
            }
            cand::destroy();
        }

        /// Every key passes through from now on: nothing typed ahead is typed or kept, whichever way the keys in flight are dropped, or if there are none.
        #[test]
        fn what_was_typed_ahead_is_wiped_when_every_key_passes_through() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for (granted, with_ctx, in_flight) in [(true, true, true), (false, true, true), (true, false, true), (true, true, false)] {
                let _timeouts = client::test_timeouts();
                let (svc, ctx_obj, ctx, _host) = waiting_with_ok(granted);
                if !in_flight {
                    client::escape_pending_key();
                }
                svc.drop_inflight_for_passthrough(with_ctx.then_some(&ctx));
                let what = format!("granted {granted}, context {with_ctx}, in flight {in_flight}");
                assert!(svc.typed_ahead.borrow().is_empty(), "{what}");
                assert_eq!(*ctx_obj.inserted.borrow(), Some(Vec::new()), "{what}");
                svc.deactivate().unwrap();
            }
            cand::destroy();
        }

        /// A key that comes to another context finds the keys in flight of the one before, already in `OnTestKeyDown`.
        #[test]
        fn a_key_in_another_context_gives_the_keys_in_flight_up() {
            for test_only in [true, false] {
                let (svc, ctx_obj, _ctx, _host) = waiting_service(5);
                ctx_obj.sync_write_invoke.set(Some(1));
                let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                let other: Option<ITfContext> = Some(ComObject::new(MockContext::new(dim)).to_interface());
                WRITTEN.with_borrow_mut(Vec::clear);
                let eaten = if test_only {
                    svc.OnTestKeyDown(Ref::from(&other), WPARAM(0x70), LPARAM(0)).unwrap()
                } else {
                    svc.OnKeyDown(Ref::from(&other), WPARAM(0x70), LPARAM(0)).unwrap()
                };
                assert_eq!(eaten, FALSE, "the key is the app's");
                assert_eq!(waits(&svc), (0, false, false));
                assert!(svc.comp.borrow().is_none() && WRITTEN.with_borrow(Vec::is_empty));
                svc.deactivate().unwrap();
            }
        }

        /// Three keys in flight and only the first is answered: whoever takes that answer leaves the wait as it is, and no poll goes out, although the answer
        /// says that a rerank is pending. (The timer: `the_wait_ends_with_the_last_key_in_flight_and_not_before`.)
        #[test]
        fn an_answer_that_is_not_the_last_does_not_end_the_wait() {
            type Taker = fn(&ComObject<TextService>, &ITfContext);
            // The key waits its 500 ms and is eaten; so does a letter here, because a test process is no DLL of an app (`client::me` is `None`), and such
            // a process is not learned from. A letter that goes behind the others leaves by the same exit (`still_pending`).
            let takers: [(&str, Taker); 3] = [
                ("a key", |s, c| {
                    assert_eq!(s.OnKeyDown(Ref::from(&Some(c.clone())), WPARAM(0x41), LPARAM(0)).unwrap(), TRUE);
                }),
                ("the candidate window", |s, _| s.handle_cand_action(cand::CandAction::Pick(0))),
                ("the keypad", |s, _| s.handle_keypad_during_pending()),
            ];
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for (by, take) in takers {
                let _timeouts = client::test_timeouts();
                let (svc, ctx_obj, ctx, host) = waiting_service(3);
                ctx_obj.sync_write_invoke.set(Some(1));
                let preedit: Vec<u16> = "ㄗ".encode_utf16().collect();
                let out = Out { ran: true, handled: true, pending: true, cursor_utf16: 1, preedit: preedit.clone(), ..empty_out() };
                let f = shanjie_win_proto::encode_server(1, &shanjie_win_proto::ServerMsg::Out(out)).unwrap();
                host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
                let _dropped_by_the_app = svc.poller.borrow_mut().tick_pending_key(client::now_ms()).unwrap();
                take(&svc, &ctx);
                // Printed too: the panic hook of `guard` keeps the messages of failed assertions back.
                println!("{by}: {:?}, learned from {}", waits(&svc), client::allow_learning_process());
                assert_eq!(svc.last_preedit.borrow().0, preedit, "{by}: the answer was applied");
                assert_eq!(waits(&svc), (2, true, true), "{by}");
                let next = svc.poller.borrow_mut().tick(client::now_ms(), Some(1), false).map(|r| r.kind);
                assert_eq!(next, Some(poll::TickKind::PendingKeyReap), "{by}: the timer asks for the other answers, not for the rerank");
                svc.deactivate().unwrap();
            }
            cand::destroy();
        }

        /// Every way of giving the keys in flight up leaves nothing of them behind.
        #[test]
        fn keys_given_up_leave_no_wait_behind() {
            type Way = fn(&ComObject<TextService>, &ITfContext);
            let ways: [(&str, Way); 10] = [
                ("the composition ends itself", |s, _| s.end_own_composition()),
                ("the app ends it", |s, _| {
                    let c = s.comp.borrow().as_ref().unwrap().composition.clone();
                    s.composition_terminated(1, Ref::from(&c)).unwrap();
                }),
                ("the context is popped", |s, c| s.OnPopContext(Ref::from(c)).unwrap()),
                ("a key in another context", |s, _| {
                    let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                    let other: ITfContext = ComObject::new(MockContext::new(dim)).to_interface();
                    s.check_inflight_field(&other, true, false);
                }),
                ("the field is disabled", |s, c| s.check_inflight_field(c, false, false)),
                ("the field became a password field", |s, c| s.check_inflight_field(c, true, true)),
                ("every key passes through", |s, c| s.drop_inflight_for_passthrough(Some(c))),
                ("every key passes through, with no context", |s, _| s.drop_inflight_for_passthrough(None)),
                ("the app refuses the key's session", |s, c| {
                    let eaten = s.OnKeyDown(Ref::from(&Some(c.clone())), WPARAM(0x4B), LPARAM(0)).unwrap();
                    assert_eq!(eaten, FALSE);
                }),
                ("the timer finds the connection broken", |s, c| {
                    client::escape_pending_key();
                    let req = s.poller.borrow_mut().tick_pending_key(client::now_ms()).unwrap();
                    s.pending_key_session(1, req, c);
                    s.poll_tick();
                    s.end_own_composition();
                }),
            ];
            for (what, way) in ways {
                // The app grants the synchronous session, or refuses it.
                for granted in [true, false] {
                    let (svc, ctx_obj, ctx, _host) = waiting_service(5);
                    let refused = !granted || what == "the app refuses the key's session";
                    ctx_obj.sync_write_invoke.set((!refused).then_some(1));
                    svc.check_inflight_field(&ctx, true, false);
                    assert_eq!(waits(&svc), (5, true, true), "a usable field of the same context changes nothing");
                    way(&svc, &ctx);
                    assert_eq!(waits(&svc), (0, false, false), "{what}, granted {granted}");
                    assert!(svc.comp.borrow().is_none(), "{what}, granted {granted}");
                    svc.deactivate().unwrap();
                }
            }
        }

        /// Records the document writes of `doc::apply` in order: "attr" (`SetValue`) and "end" (`ITfComposition::ShiftEnd`). It takes as many
        /// attributes as the counter says and refuses the ones after them.
        #[implement(ITfProperty)]
        struct LogProperty(Rc<RefCell<Vec<&'static str>>>, Rc<Cell<usize>>);

        impl windows::Win32::UI::TextServices::ITfReadOnlyProperty_Impl for LogProperty_Impl {
            fn GetType(&self) -> Result<GUID> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumRanges(&self, _ec: u32, _ppenum: OutRef<'_, windows::Win32::UI::TextServices::IEnumTfRanges>, _target: Ref<'_, ITfRange>) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetValue(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<VARIANT> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetContext(&self) -> Result<ITfContext> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        impl windows::Win32::UI::TextServices::ITfProperty_Impl for LogProperty_Impl {
            fn FindRange(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _pprange: OutRef<'_, ITfRange>, _aanchor: windows::Win32::UI::TextServices::TfAnchor) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn SetValueStore(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _store: Ref<'_, windows::Win32::UI::TextServices::ITfPropertyStore>) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn SetValue(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _value: *const VARIANT) -> Result<()> {
                let left = self.1.get().checked_sub(1).ok_or_else(|| Error::from(E_NOTIMPL))?;
                self.1.set(left);
                self.0.borrow_mut().push("attr");
                Ok(())
            }
            fn Clear(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<()> {
                Ok(())
            }
        }

        #[implement(ITfComposition)]
        struct LogComposition {
            range: ITfRange,
            log: Rc<RefCell<Vec<&'static str>>>,
        }

        impl windows::Win32::UI::TextServices::ITfComposition_Impl for LogComposition_Impl {
            fn GetRange(&self) -> Result<ITfRange> {
                Ok(self.range.clone())
            }
            fn ShiftStart(&self, _ecwrite: u32, _pnewstart: Ref<'_, ITfRange>) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn ShiftEnd(&self, _ecwrite: u32, _pnewend: Ref<'_, ITfRange>) -> Result<()> {
                self.log.borrow_mut().push("end");
                // `apply` ignores the failure: the attributes are in the document.
                Err(Error::from(E_NOTIMPL))
            }
            fn EndComposition(&self, _ecwrite: u32) -> Result<()> {
                Ok(())
            }
        }

        /// Issue #552: a highlight that moves alone is announced to the app, after its attributes are written. What the call does in the
        /// system's TSF is `doc::tsf_tests`'s; this one also runs where there is no desktop.
        #[test]
        fn a_highlight_change_alone_is_announced_after_its_attributes() {
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_obj = ComObject::new(MockContext::new(dim));
            let ctx: ITfContext = ctx_obj.to_interface();
            let log = Rc::new(RefCell::new(Vec::new()));
            let takes = Rc::new(Cell::new(usize::MAX));
            *ctx_obj.attr_prop.borrow_mut() = Some(LogProperty(log.clone(), takes.clone()).into());
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let composition: ITfComposition = LogComposition { range, log: log.clone() }.into();
            let svc = ComObject::new(TextService::new());
            *svc.comp.borrow_mut() = Some(doc::Comp::new(composition, ctx.clone()));
            let sink: ITfCompositionSink = svc.to_interface();
            let atoms = doc::Atoms { composing: 1, active: 2 };
            let span = |start| Out { cursor_utf16: 1, active_span_utf16_start: start, active_span_utf16_len: 1, preedit: "我這".encode_utf16().collect(), ..empty_out() };
            ctx_obj.takes_selection.set(true);
            let key = |out: &Out| {
                log.borrow_mut().clear();
                let applied = svc.apply_doc(1, &ctx, &sink, atoms, out, false, &mut LastCharKind::Unknown).expect("apply");
                svc.record_last_preedit(out, applied);
                log.borrow().clone()
            };
            svc.record_last_preedit(&span(0), true);
            assert_eq!(key(&span(1)), ["attr", "attr", "end"], "`↓` in mid-composition");
            assert_eq!(key(&span(1)), [""; 0], "nothing changed");
            assert_eq!(key(&span(0)), ["attr", "attr", "end"], "Esc");
            // The app is told of these by the writes themselves.
            assert_eq!(key(&Out { cursor_utf16: 2, ..span(1) }), ["attr", "attr"], "the caret moves as well");
            assert_eq!(key(&Out { preedit: "我者".encode_utf16().collect(), ..span(0) }), ["attr", "attr"], "the text changes as well");
            assert_eq!(key(&span(0)), ["attr", "attr"], "and back");
            // The app takes the underline and refuses the highlight: the old highlight is gone from the document, which the app has to draw.
            takes.set(1);
            assert_eq!(key(&span(1)), ["attr", "end"], "the highlight refused");
            takes.set(0);
            assert_eq!(key(&span(1)), [""; 0], "all refused: nothing new to draw");
            takes.set(usize::MAX);
            assert_eq!(key(&span(1)), ["attr", "attr", "end"], "tried again at the next output");
            // The caret is to move too and the app refuses it: no selection change tells the app.
            ctx_obj.takes_selection.set(false);
            assert_eq!(key(&Out { cursor_utf16: 2, ..span(0) }), ["attr", "attr", "end"], "the caret refused");
        }

        #[implement(ITfContextView)]
        struct MockContextView {
            wnd: Cell<HWND>,
            rect: Cell<Option<RECT>>,
            get_text_ext_calls: Cell<u32>,
        }

        impl MockContextView {
            fn new(wnd: HWND, rect: Option<RECT>) -> Self {
                Self { wnd: Cell::new(wnd), rect: Cell::new(rect), get_text_ext_calls: Cell::new(0) }
            }
        }

        impl windows::Win32::UI::TextServices::ITfContextView_Impl for MockContextView_Impl {
            fn GetRangeFromPoint(&self, _ec: u32, _ppt: *const windows::Win32::Foundation::POINT, _dwflags: u32) -> Result<ITfRange> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetTextExt(&self, _ec: u32, _prange: Ref<'_, ITfRange>, prc: *mut RECT, pfclipped: *mut BOOL) -> Result<()> {
                self.get_text_ext_calls.set(self.get_text_ext_calls.get() + 1);
                if let Some(r) = self.rect.get() {
                    if !prc.is_null() {
                        // SAFETY: valid out pointer.
                        unsafe { *prc = r };
                    }
                    if !pfclipped.is_null() {
                        // SAFETY: valid out pointer.
                        unsafe { *pfclipped = FALSE };
                    }
                    Ok(())
                } else {
                    const TF_E_NOLAYOUT: i32 = 0x8004_0206u32 as i32;
                    Err(Error::from_hresult(HRESULT(TF_E_NOLAYOUT)))
                }
            }
            fn GetScreenExt(&self) -> Result<RECT> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetWnd(&self) -> Result<HWND> {
                Ok(self.wnd.get())
            }
        }

        #[implement(windows::Win32::UI::TextServices::ITfInputScope)]
        struct MockInputScope {
            code: windows::Win32::UI::TextServices::InputScope,
        }

        impl windows::Win32::UI::TextServices::ITfInputScope_Impl for MockInputScope_Impl {
            fn GetInputScopes(&self, pprginputscopes: *mut *mut windows::Win32::UI::TextServices::InputScope, pc_count: *mut u32) -> Result<()> {
                // SAFETY: allocates 1 InputScope via CoTaskMemAlloc as required by TSF.
                unsafe {
                    let p = windows::Win32::System::Com::CoTaskMemAlloc(std::mem::size_of::<windows::Win32::UI::TextServices::InputScope>())
                        .cast::<windows::Win32::UI::TextServices::InputScope>();
                    if p.is_null() {
                        return Err(Error::from(windows::Win32::Foundation::E_OUTOFMEMORY));
                    }
                    *p = self.code;
                    *pprginputscopes = p;
                    *pc_count = 1;
                }
                Ok(())
            }
            fn GetPhrase(&self, _ppbstrphrases: *mut *mut BSTR, _pc_count: *mut u32) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetRegularExpression(&self) -> Result<BSTR> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetSRGS(&self) -> Result<BSTR> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetXML(&self) -> Result<BSTR> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        #[implement(ITfReadOnlyProperty)]
        struct MockReadOnlyProp {
            ctx: ITfContext,
            scope: IUnknown,
        }

        impl windows::Win32::UI::TextServices::ITfReadOnlyProperty_Impl for MockReadOnlyProp_Impl {
            fn GetType(&self) -> Result<GUID> {
                Ok(windows::Win32::UI::TextServices::GUID_PROP_INPUTSCOPE)
            }
            fn GetContext(&self) -> Result<ITfContext> {
                Ok(self.ctx.clone())
            }
            fn EnumRanges(
                &self,
                _ec: u32,
                _ppenum: OutRef<'_, windows::Win32::UI::TextServices::IEnumTfRanges>,
                _prange: Ref<'_, ITfRange>,
            ) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetValue(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<VARIANT> {
                Ok(VARIANT::from(self.scope.clone()))
            }
        }

        struct TestHwndGuard(HWND);
        impl Drop for TestHwndGuard {
            fn drop(&mut self) {
                if !self.0 .0.is_null() {
                    // SAFETY: test-created window on current thread.
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
                    }
                }
            }
        }

        fn create_test_edit_hwnd(password: bool) -> TestHwndGuard {
            use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, ES_PASSWORD, WS_POPUP};
            let cls: Vec<u16> = "Edit".encode_utf16().chain([0]).collect();
            let style = if password { WS_POPUP | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_PASSWORD as u32) } else { WS_POPUP };
            // SAFETY: creates a hidden Edit control on the current thread.
            let hwnd = unsafe { CreateWindowExW(Default::default(), PCWSTR(cls.as_ptr()), PCWSTR::null(), style, 0, 0, 100, 24, None, None, None, None) }.expect("CreateWindowExW Edit");
            TestHwndGuard(hwnd)
        }

        fn pump_thread_timers_until(done: impl Fn() -> bool, max_ms: u64) {
            use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
            let start = Instant::now();
            while !done() && start.elapsed() < Duration::from_millis(max_ms) {
                let mut msg = MSG::default();
                // SAFETY: standard current-thread message pump.
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn cand_out() -> Out {
            let mut o = empty_out();
            o.preedit = "測試".encode_utf16().collect();
            o.cursor_utf16 = 2;
            o.candidate_selected = 0;
            o.candidate_total = 2;
            o.candidate_vertical = 1;
            o.active_span_utf16_start = 0;
            o.active_span_utf16_len = 2;
            o.candidates = vec!["測試".encode_utf16().collect(), "策士".encode_utf16().collect()];
            o
        }

        /// AC-2(2): verifies password `InputScope` and `ES_PASSWORD` block `cand::capture` without reading
        /// pre-populated `CompAnchorCache` or `GetGUIThreadInfo`, verifies `hwnd_is_edit_password(hwndCaret)`,
        /// and verifies `ASYNC_READ` privacy re-check clears cache, drops `LayoutRetry`, and schedules `Hide`.
        #[test]
        fn password_and_pin_blocks_anchor_cache_gui_caret_layout_retry_and_async_read() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_obj = ComObject::new(MockContext::new(dim));
            let ctx: ITfContext = ctx_obj.to_interface();
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let comp: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
            let comp_key = com_identity_key(&comp);
            let ctx_key = com_identity_key(&ctx);

            let out = cand_out();
            let cfg = ClientConfig::default();
            let cached_rect = crate::candlayout::Rect { left: 120, top: 240, right: 136, bottom: 264 };

            // 1. Pre-filled CompAnchorCache + IS_PASSWORD InputScope -> cand::capture returns None and never touches view/cache.
            let pw_scope: IUnknown = ComObject::new(MockInputScope { code: windows::Win32::UI::TextServices::IS_PASSWORD }).to_interface::<windows::Win32::UI::TextServices::ITfInputScope>().cast().unwrap();
            let pw_prop: ITfReadOnlyProperty = ComObject::new(MockReadOnlyProp { ctx: ctx.clone(), scope: pw_scope }).to_interface();
            let view_obj = ComObject::new(MockContextView::new(HWND::default(), None));
            *ctx_obj.view.borrow_mut() = Some(view_obj.to_interface());
            *ctx_obj.input_scope_prop.borrow_mut() = Some(pw_prop.clone());

            let mut cache = CompAnchorCache::default();
            cache.record(comp_key, ctx_key, cached_rect, 0);
            assert!(cand::capture(1, &ctx, Some(&comp), &out, &cfg, 0, false, &mut cache).is_none());
            assert_eq!(view_obj.get_text_ext_calls.get(), 0, "password InputScope must block before GetTextExt / cache / GetGUIThreadInfo");

            // 2. Pre-filled CompAnchorCache + Win32 Edit ES_PASSWORD HWND -> cand::capture returns None, no cache/GetGUIThreadInfo.
            *ctx_obj.input_scope_prop.borrow_mut() = None;
            let pw_edit = create_test_edit_hwnd(true);
            let normal_edit = create_test_edit_hwnd(false);
            view_obj.wnd.set(pw_edit.0);
            assert!(cand::capture(1, &ctx, Some(&comp), &out, &cfg, 0, false, &mut cache).is_none());
            assert_eq!(view_obj.get_text_ext_calls.get(), 0, "ES_PASSWORD HWND must block before GetTextExt / cache / GetGUIThreadInfo");

            // 3. Direct GetGUIThreadInfo caret guard: hwnd_is_edit_password(hwndCaret) rejects ES_PASSWORD, allows normal Edit.
            // SAFETY: no preconditions.
            let tid = unsafe { GetCurrentThreadId() };
            let mut gui = windows::Win32::UI::WindowsAndMessaging::GUITHREADINFO {
                cbSize: std::mem::size_of::<windows::Win32::UI::WindowsAndMessaging::GUITHREADINFO>() as u32,
                hwndCaret: pw_edit.0,
                rcCaret: RECT { left: 10, top: 20, right: 12, bottom: 38 },
                ..Default::default()
            };
            assert!(matches!(cand::gui_thread_caret_from_info(tid, &gui), cand::GuiCaret::PasswordBlocked));
            gui.hwndCaret = normal_edit.0;
            assert!(matches!(cand::gui_thread_caret_from_info(tid, &gui), cand::GuiCaret::Hit(_, h) if h == normal_edit.0));

            // 4. Fallback via CompAnchorCache mounts LayoutRetry, then ASYNC_READ re-check hits privacy_gate:
            //    must clear CompAnchorCache, drop/zero LayoutRetry, and schedule RowAction::Hide!
            view_obj.wnd.set(normal_edit.0);
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            *svc.comp.borrow_mut() = Some(Comp::new(comp.clone(), ctx.clone()));
            svc.last_anchor.borrow_mut().record(comp_key, ctx_key, cached_rect, normal_edit.0 .0 as usize);
            let show = cand::capture(1, &ctx, Some(&comp), &out, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut())
                .expect("fallback from CompAnchorCache succeeds on non-password context");
            assert!(show.needs_layout_retry);
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show))));
            svc.sync_layout_sink_for_comp();
            assert!(svc.layout_retry.borrow().is_some(), "LayoutRetry must be armed");

            // Toggle InputScope to IS_PASSWORD before OnLayoutChange triggers ASYNC_READ.
            *ctx_obj.input_scope_prop.borrow_mut() = Some(pw_prop);
            ctx_obj.async_read_mode.set(AsyncReadMode::SyncInvoke(7));
            ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap();

            assert!(svc.layout_retry.borrow().is_none(), "ASYNC_READ privacy block must drop/zero LayoutRetry");
            assert!(svc.last_anchor.borrow().is_empty(), "ASYNC_READ privacy block must clear CompAnchorCache");
            assert!(
                cand::interactive_cache_empty_for_test(),
                "ASYNC_READ privacy block must immediately clear D2D candidate copy & click state before timer runs"
            );
            let due = svc.presentation.borrow_mut().take_due();
            assert!(matches!(due, Some(RowAction::Hide)), "ASYNC_READ privacy block must schedule RowAction::Hide");

            svc.deactivate().unwrap();
            cand::destroy();
        }

        /// AC-3(a): verifies `ITfSource` advise/unadvise parity and zero `TextService` drop/COM leak across
        /// `end_own_composition`, `OnPopContext` (hit/miss), `OnUninitDocumentMgr` (hit/miss), `composition_terminated`
        /// (`LAYOUT_UNADVISE_TIMER`), `PollSession::give_up`, `pending_key_session`, `TF_LC_DESTROY`, panic, `Deactivate`,
        /// plus sync `ASYNC_READ` re-entrancy, `doc::request` `Err` `in_flight` rollback, and `needs_layout_retry == false` stop.
        #[test]
        fn layout_sink_lifecycle_reentrancy_rollback_and_zero_leak() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let normal_edit = create_test_edit_hwnd(false);
            let out = cand_out();
            let cfg = ClientConfig::default();

            let make_env = || {
                let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                let ctx_obj = ComObject::new(MockContext::new(dim.clone()));
                let ctx: ITfContext = ctx_obj.to_interface();
                let view_obj = ComObject::new(MockContextView::new(normal_edit.0, None));
                *ctx_obj.view.borrow_mut() = Some(view_obj.to_interface());
                let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
                let comp: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
                let svc = ComObject::new(TextService::new());
                let dropped = Rc::new(Cell::new(false));
                *svc.drop_flag.borrow_mut() = Some(dropped.clone());
                svc.active.set(true);
                svc.was_activated.set(true);
                (dim, ctx_obj, ctx, view_obj, comp, svc, dropped)
            };

            let arm_retry = |svc: &ComObject<TextService>, ctx: &ITfContext, comp: &ITfComposition| {
                *svc.comp.borrow_mut() = Some(Comp::new(comp.clone(), ctx.clone()));
                let show = cand::capture(1, ctx, Some(comp), &out, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("Fallback C");
                assert!(show.needs_layout_retry && show.rect.is_none());
                svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show))));
                svc.sync_layout_sink_for_comp();
                assert!(svc.layout_retry.borrow().is_some());
            };

            // 1. OnPopContext (miss background vs hit), OnUninitDocumentMgr (miss background vs hit), end_own_composition.
            {
                let (dim, ctx_obj, ctx, _view, comp, svc, dropped) = make_env();
                let bg_dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                let bg_ctx_obj = ComObject::new(MockContext::new(bg_dim.clone()));
                let bg_ctx: ITfContext = bg_ctx_obj.to_interface();

                arm_retry(&svc, &ctx, &comp);
                assert_eq!(ctx_obj.advise_count.get(), 1);
                assert_eq!(ctx_obj.sinks.borrow().len(), 1);

                // Background pop & uninit do NOT disturb foreground sink or composition.
                svc.OnPopContext(Ref::from(&bg_ctx)).unwrap();
                svc.OnUninitDocumentMgr(Ref::from(&bg_dim)).unwrap();
                assert_eq!(ctx_obj.unadvise_count.get(), 0);
                assert!(svc.comp.borrow().is_some() && svc.layout_retry.borrow().is_some());

                // Matching OnPopContext cleans up and unadvises.
                svc.OnPopContext(Ref::from(&ctx)).unwrap();
                assert_eq!(ctx_obj.unadvise_count.get(), 1);
                assert!(ctx_obj.sinks.borrow().is_empty() && svc.comp.borrow().is_none() && svc.layout_retry.borrow().is_none());

                // Re-arm and test matching OnUninitDocumentMgr.
                arm_retry(&svc, &ctx, &comp);
                assert_eq!(ctx_obj.advise_count.get(), 2);
                svc.OnUninitDocumentMgr(Ref::from(&dim)).unwrap();
                assert_eq!(ctx_obj.unadvise_count.get(), 2);
                assert!(ctx_obj.sinks.borrow().is_empty() && svc.comp.borrow().is_none());

                // Re-arm and test end_own_composition.
                arm_retry(&svc, &ctx, &comp);
                assert_eq!(ctx_obj.advise_count.get(), 3);
                svc.end_own_composition();
                assert_eq!(ctx_obj.unadvise_count.get(), 3);

                svc.deactivate().unwrap();
                drop(svc);
                assert!(dropped.get(), "TextService dropped with zero COM cycle");
            }

            // 2. Session-internal exits using LAYOUT_UNADVISE_TIMER: composition_terminated, PollSession::give_up,
            //    pending_key_session failure, TF_LC_DESTROY, and guarded panic.
            {
                let (_dim, ctx_obj, ctx, _view, comp, svc, dropped) = make_env();

                // (a) composition_terminated
                arm_retry(&svc, &ctx, &comp);
                svc.composition_terminated(1, Ref::from(&comp)).unwrap();
                assert!(svc.layout_retry.borrow().is_none());
                pump_thread_timers_until(|| ctx_obj.unadvise_count.get() == 1, 1000);
                assert_eq!(ctx_obj.unadvise_count.get(), 1, "composition_terminated must unadvise via timer");

                // (b) PollSession::give_up
                arm_retry(&svc, &ctx, &comp);
                {
                    let mut port = PollSession { ec: 1, svc: &svc, expected_ui_gen: svc.presentation.borrow().generation(), t_out: Cell::new(0) };
                    <PollSession<'_> as poll::Port>::give_up(&mut port);
                }
                assert!(svc.layout_retry.borrow().is_none());
                pump_thread_timers_until(|| ctx_obj.unadvise_count.get() == 2, 1000);
                assert_eq!(ctx_obj.unadvise_count.get(), 2, "PollSession::give_up must unadvise via timer");

                // (c) pending_key_session failure (TimerReapOutcome::Failed after end_stale_comp)
                arm_retry(&svc, &ctx, &comp);
                drop(svc.comp.borrow_mut().take());
                svc.finish_pending_key_reap(TimerReapOutcome::Failed, None);
                assert!(svc.layout_retry.borrow().is_none());
                pump_thread_timers_until(|| ctx_obj.unadvise_count.get() == 3, 1000);
                assert_eq!(ctx_obj.unadvise_count.get(), 3, "pending_key_session failure must unadvise via timer");

                // (d) the timer finds that the keys in flight went with their connection (comp == None)
                arm_retry(&svc, &ctx, &comp);
                drop(svc.comp.borrow_mut().take());
                svc.poller.borrow_mut().enter_pending_key(100);
                svc.poll_tick();
                assert!(svc.layout_retry.borrow().is_none());
                pump_thread_timers_until(|| ctx_obj.unadvise_count.get() == 4, 1000);
                assert_eq!(ctx_obj.unadvise_count.get(), 4, "a wait with nothing in flight must unadvise via timer");

                // (e) TF_LC_DESTROY (matching context unadvises; unrelated context ignored)
                arm_retry(&svc, &ctx, &comp);
                let other_dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                let other_ctx: ITfContext = ComObject::new(MockContext::new(other_dim)).to_interface();
                ctx_obj.fire_layout_change(&other_ctx, TF_LC_DESTROY).unwrap();
                assert!(svc.layout_retry.borrow().is_some(), "unrelated TF_LC_DESTROY must be ignored");
                ctx_obj.fire_layout_change(&ctx, TF_LC_DESTROY).unwrap();
                assert!(svc.layout_retry.borrow().is_none());
                pump_thread_timers_until(|| ctx_obj.unadvise_count.get() == 5, 1000);
                assert_eq!(ctx_obj.unadvise_count.get(), 5, "TF_LC_DESTROY must unadvise via timer");

                // (e2) TF_LC_DESTROY followed by sync_layout_sink_for_comp before timer fires must unadvise old cookie and re-advise.
                arm_retry(&svc, &ctx, &comp);
                let prev_adv = ctx_obj.advise_count.get();
                let prev_unadv = ctx_obj.unadvise_count.get();
                ctx_obj.fire_layout_change(&ctx, TF_LC_DESTROY).unwrap();
                svc.sync_layout_sink_for_comp();
                assert_eq!(ctx_obj.unadvise_count.get(), prev_unadv + 1, "sync after TF_LC_DESTROY must unadvise destroyed sink");
                assert_eq!(ctx_obj.advise_count.get(), prev_adv + 1, "sync after TF_LC_DESTROY must re-advise new sink");
                assert_eq!(ctx_obj.sinks.borrow().len(), 1);
                svc.unadvise_layout_sink();

                // (f) guarded panic cleanup
                arm_retry(&svc, &ctx, &comp);
                let panicked = svc.guarded(|| -> Result<()> { panic!("simulated panic") });
                assert!(panicked.is_err());
                assert!(svc.layout_retry.borrow().is_none());
                let expect_unadv = ctx_obj.advise_count.get();
                pump_thread_timers_until(|| ctx_obj.unadvise_count.get() == expect_unadv, 1000);
                assert_eq!(ctx_obj.unadvise_count.get(), expect_unadv, "panic cleanup must unadvise via timer");

                svc.deactivate().unwrap();
                cand::destroy();
                drop(svc);
                assert!(dropped.get(), "TextService dropped with zero COM cycle after timer exits");
            }

            // 3. OnLayoutChange Err rollback, sync ASYNC_READ re-entrancy (zero BorrowMutError), and needs_layout_retry == false stop.
            {
                let (_dim, ctx_obj, ctx, view_obj, comp, svc, dropped) = make_env();
                arm_retry(&svc, &ctx, &comp);

                // (a) doc::request Err rolls back in_flight without exhausting (< 3).
                ctx_obj.async_read_mode.set(AsyncReadMode::ErrFail);
                ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap();
                {
                    let guard = svc.layout_retry.borrow();
                    let retry = guard.as_ref().expect("retry remains after 1st request Err");
                    assert!(!retry.gate.in_flight(), "in_flight MUST roll back on doc::request Err");
                    assert_eq!(retry.gate.attempts, 1);
                }

                // (b) 2nd attempt: synchronous re-entrant ASYNC_READ succeeds and updates rect, owner, needs_layout_retry=false.
                let real_rect = RECT { left: 300, top: 420, right: 316, bottom: 444 };
                view_obj.rect.set(Some(real_rect));
                ctx_obj.async_read_mode.set(AsyncReadMode::SyncInvoke(9));
                ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap();
                assert!(svc.layout_retry.borrow().is_none(), "LayoutRetry taken on successful ASYNC_READ");
                assert_eq!(
                    svc.last_anchor.borrow().get(com_identity_key(&comp), com_identity_key(&ctx)),
                    Some((crate::candlayout::Rect { left: 300, top: 420, right: 316, bottom: 444 }, normal_edit.0 .0 as usize))
                );

                // Flush scheduled PRESENT_TIMER -> applies updated Show with needs_layout_retry == false -> no loop!
                svc.flush_presentation();
                assert!(svc.layout_retry.borrow().is_none(), "needs_layout_retry == false must NOT re-arm LayoutRetry");
                let prev_reqs = ctx_obj.async_read_requests.get();
                ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap();
                assert_eq!(ctx_obj.async_read_requests.get(), prev_reqs, "no further ASYNC_READ after retry succeeded");

                svc.deactivate().unwrap();
                assert_eq!(ctx_obj.advise_count.get(), ctx_obj.unadvise_count.get());
                assert!(ctx_obj.sinks.borrow().is_empty());
                cand::destroy();
                drop(svc);
                assert!(dropped.get(), "TextService dropped with zero COM cycle");
            }
        }

        /// Regression tests for queued `ASYNC_READ` race conditions:
        /// 1. Same-gen `schedule_poll_action` invalidates prior `LayoutRetry` so stale A cannot overwrite pending B.
        /// 2. FIFO queued old read #1 failing does not clear newer read #2's `active_req_id` on same `(ui_gen, comp, ctx)`.
        /// 3. Stale `ui_gen` read does not wipe a newer generation's `LayoutRetry`.
        #[test]
        fn layout_retry_queued_reads_stale_gen_and_same_gen_poll_invalidation() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let normal_edit = create_test_edit_hwnd(false);
            let cfg = ClientConfig::default();

            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_obj = ComObject::new(MockContext::new(dim));
            let ctx: ITfContext = ctx_obj.to_interface();
            let view_obj = ComObject::new(MockContextView::new(normal_edit.0, None));
            *ctx_obj.view.borrow_mut() = Some(view_obj.to_interface());
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let comp: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            *svc.comp.borrow_mut() = Some(Comp::new(comp.clone(), ctx.clone()));

            let mut out_a = cand_out();
            out_a.candidates = vec!["舊".encode_utf16().collect()];
            let mut out_b = cand_out();
            out_b.candidates = vec!["新".encode_utf16().collect()];

            // 1. Same-gen schedule_poll_action invalidates armed LayoutRetry A so queued read A cannot overwrite B.
            let show_a = cand::capture(1, &ctx, Some(&comp), &out_a, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("A");
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show_a))));
            svc.sync_layout_sink_for_comp();
            ctx_obj.async_read_mode.set(AsyncReadMode::Queue);
            ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap();
            assert_eq!(ctx_obj.queued_reads.borrow().len(), 1);

            let ui_gen = svc.presentation.borrow().generation();
            let show_b = cand::capture(1, &ctx, Some(&comp), &out_b, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("B");
            assert!(svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(show_b)))));
            assert!(svc.layout_retry.borrow().is_none(), "scheduling newer same-gen snapshot must clear old LayoutRetry");

            // Now let A's queued ASYNC_READ run with a valid rect: it MUST NOT overwrite pending B.
            view_obj.rect.set(Some(RECT { left: 200, top: 300, right: 216, bottom: 324 }));
            assert!(ctx_obj.run_next_queued_read(11));
            match svc.presentation.borrow_mut().take_due() {
                Some(RowAction::Replace(Some(PopupShow::Cand(s)))) => {
                    assert_eq!(s.items, vec!["新".encode_utf16().collect::<Vec<u16>>()], "pending B must not be overwritten by stale A");
                }
                _ => panic!("expected pending B to remain intact"),
            }

            // 2. Old queued read #1 fails before new read #2 on same (ui_gen, comp_key, ctx_key):
            //    #1 must NOT clear #2's active_req_id; #2 still queries and succeeds.
            svc.clear_anchor_cache();
            view_obj.rect.set(None);
            let show_a2 = cand::capture(1, &ctx, Some(&comp), &out_a, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("A2");
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show_a2))));
            ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap(); // queues read #1

            let show_b2 = cand::capture(1, &ctx, Some(&comp), &out_b, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("B2");
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show_b2)))); // same ui_gen!
            ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap(); // queues read #2
            assert_eq!(ctx_obj.queued_reads.borrow().len(), 2);

            // Execute read #1 while rect is None (fails): must NOT clear #2's in_flight state.
            assert!(ctx_obj.run_next_queued_read(12));
            assert!(svc.layout_retry.borrow().as_ref().is_some_and(|r| r.gate.in_flight()), "stale read #1 must not clear #2 in_flight");

            // Now set a valid rect and execute read #2: #2 must succeed and schedule redraw of B2.
            let real_rect = RECT { left: 310, top: 410, right: 326, bottom: 434 };
            view_obj.rect.set(Some(real_rect));
            assert!(ctx_obj.run_next_queued_read(13));
            assert!(svc.layout_retry.borrow().is_none(), "read #2 must take and finish LayoutRetry");
            match svc.presentation.borrow_mut().take_due() {
                Some(RowAction::Replace(Some(PopupShow::Cand(s)))) => {
                    assert_eq!(s.items, vec!["新".encode_utf16().collect::<Vec<u16>>()]);
                    assert_eq!(s.rect, Some(real_rect));
                    assert!(!s.needs_layout_retry);
                }
                _ => panic!("read #2 must schedule updated Show for B2"),
            }

            // 3. Stale ui_gen read must NOT clear a newer generation's LayoutRetry.
            svc.clear_anchor_cache();
            view_obj.rect.set(None);
            let show_g1 = cand::capture(1, &ctx, Some(&comp), &out_a, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("G1");
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show_g1))));
            ctx_obj.fire_layout_change(&ctx, TF_LC_CHANGE).unwrap(); // queues stale gen read
            svc.invalidate_presentation(); // bumps ui_gen
            let show_g2 = cand::capture(1, &ctx, Some(&comp), &out_b, &cfg, 0, false, &mut *svc.last_anchor.borrow_mut()).expect("G2");
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(show_g2))));
            assert!(svc.layout_retry.borrow().is_some());
            assert!(ctx_obj.run_next_queued_read(14)); // runs stale gen read
            assert!(svc.layout_retry.borrow().is_some(), "stale ui_gen read must NOT clear newer generation's LayoutRetry");

            // 4. Failed active-highlight SetValue (hl_applied == false) keeps attrs retriable without rewriting text.
            let mut hl_out = cand_out();
            hl_out.active_span_utf16_start = 0;
            hl_out.active_span_utf16_len = 1;
            svc.record_last_preedit(&hl_out, false);
            let retry_plan = svc.compute_doc_edit_plan(&ctx, &hl_out);
            assert!(!retry_plan.set_text && retry_plan.set_attrs && !retry_plan.set_caret, "failed highlight must retry attrs only");
            svc.record_last_preedit(&hl_out, true);
            let steady_plan = svc.compute_doc_edit_plan(&ctx, &hl_out);
            assert!(!steady_plan.set_text && !steady_plan.set_attrs && !steady_plan.set_caret, "applied highlight skips attrs");

            svc.deactivate().unwrap();
            cand::destroy();
        }

        #[test]
        fn on_preserved_key_handles_null_unknown_up_and_inactive() {
            let svc = ComObject::new(TextService::new());
            svc.simplified_hotkey_held.set(Some(1234));
            assert_eq!(svc.OnPreservedKey(Ref::default(), std::ptr::null()).unwrap(), FALSE);
            assert_eq!(svc.simplified_hotkey_held.get(), Some(1234), "null GUID leaves held state untouched");

            let other = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
            assert_eq!(svc.OnPreservedKey(Ref::default(), &other).unwrap(), FALSE);
            assert_eq!(svc.simplified_hotkey_held.get(), Some(1234), "unknown GUID leaves held state untouched");

            assert_eq!(svc.OnPreservedKey(Ref::default(), &GUID_PRESERVEDKEY_SIMPLIFIED_UP).unwrap(), FALSE);
            assert_eq!(svc.simplified_hotkey_held.get(), None, "UP preserved key clears held latch without eating");

            svc.simplified_hotkey_held.set(Some(5678));
            assert_eq!(svc.OnPreservedKey(Ref::default(), &GUID_PRESERVEDKEY_SIMPLIFIED).unwrap(), FALSE);
            assert_eq!(svc.simplified_hotkey_held.get(), None, "inactive service clears held latch and does not eat");
        }

        /// WIN-S1-FW-CAPSHIFT-1 (SEC-01, SEC-02): verifies COM-identity `full_width_ctxs` isolation
        /// across two contexts under the same `ITfDocumentMgr`, cleanup on `OnPopContext`,
        /// `OnUninitDocumentMgr`, and `deactivate()`, plus `doc::idle_english_fw_unit` half-width downgrade.
        #[test]
        fn sec01_sec02_full_width_com_identity_lifecycle_and_password_downgrade() {
            // SEC-01: SYNC_WRITE password/fail-closed downgrade returns half-width ASCII instead of full-width.
            assert_eq!(doc::idle_english_fw_unit('ａ', 'a', false), 'ａ' as u16);
            assert_eq!(doc::idle_english_fw_unit('ａ', 'a', true), 'a' as u16);
            assert_eq!(doc::idle_english_fw_unit('\u{3000}', ' ', false), '\u{3000}' as u16);
            assert_eq!(doc::idle_english_fw_unit('\u{3000}', ' ', true), ' ' as u16);

            // SEC-02: COM-identity tracking distinguishes two contexts on the same DocumentMgr,
            // and cleans up on OnPopContext, OnUninitDocumentMgr, and deactivate().
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let other_dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_a: ITfContext = ComObject::new(MockContext::new(dim.clone())).to_interface();
            let ctx_b: ITfContext = ComObject::new(MockContext::new(dim.clone())).to_interface();
            let ctx_other: ITfContext = ComObject::new(MockContext::new(other_dim.clone())).to_interface();

            // Populate tracker directly under current conn_gen (no pipe needed for lifecycle unit test).
            let _ = svc.full_width_ctxs.borrow_mut().set(
                true,
                |e| same_com_identity(&e.ctx, &ctx_a),
                || FwCtxEntry { ctx: ctx_a.clone(), dim: Some(dim.clone()), ctx_id: ctx_id(&ctx_a) },
            );
            let _ = svc.full_width_ctxs.borrow_mut().set(
                true,
                |e| same_com_identity(&e.ctx, &ctx_other),
                || FwCtxEntry { ctx: ctx_other.clone(), dim: Some(other_dim.clone()), ctx_id: ctx_id(&ctx_other) },
            );
            // Same DocumentMgr, different top ITfContext: ctx_a is tracked, ctx_b is NOT!
            assert!(svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_a)));
            assert!(!svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_b)));
            assert!(svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_other)));

            // OnPopContext(ctx_a) removes ctx_a only, leaving ctx_other intact.
            svc.OnPopContext(Ref::from(&ctx_a)).unwrap();
            assert!(!svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_a)));
            assert!(svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_other)));

            // Re-insert ctx_b under `dim`, then OnUninitDocumentMgr(dim) clears ctx_b while leaving ctx_other intact.
            let _ = svc.full_width_ctxs.borrow_mut().set(
                true,
                |e| same_com_identity(&e.ctx, &ctx_b),
                || FwCtxEntry { ctx: ctx_b.clone(), dim: Some(dim.clone()), ctx_id: ctx_id(&ctx_b) },
            );
            svc.OnUninitDocumentMgr(Ref::from(&dim)).unwrap();
            assert!(!svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_b)));
            assert!(svc.full_width_ctxs.borrow().contains(|e| same_com_identity(&e.ctx, &ctx_other)));

            // deactivate() clears remaining entries.
            svc.deactivate().unwrap();
            assert_eq!(svc.full_width_ctxs.borrow().len(), 0);
        }

        /// SYMBOL-MENU-1 §4(2) / SEC-SM-01 / SEC-SM-03: verifies S0 `cand::capture(..., None, ...)`,
        /// non-UILess invisible-modal `apply_row_action` teardown, `RealCtrlATeardownPort` cross-`ctx` `sel_ctx` release,
        /// `handle_cand_action` S0 `same_com_identity` + `privacy.suppress_cand` abort, and `OnPopContext` / `OnUninitDocumentMgr` /
        /// `OnKillThreadFocus` / `OnChange(OPENCLOSE=0)` (`SyncIconOnly`, zero `SYNC_WRITE`) cleanup.
        #[test]
        fn symbol_menu_s0_capture_privacy_visible_and_lifecycle() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_obj = ComObject::new(MockContext::new(dim.clone()));
            let ctx: ITfContext = ctx_obj.to_interface();
            let other_ctx: ITfContext = ComObject::new(MockContext::new(dim.clone())).to_interface();
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let caret_rect = RECT { left: 100, top: 200, right: 100, bottom: 220 };
            let normal_edit = create_test_edit_hwnd(false);
            let pw_edit = create_test_edit_hwnd(true);
            let view_obj = ComObject::new(MockContextView::new(normal_edit.0, Some(caret_rect)));
            *ctx_obj.view.borrow_mut() = Some(view_obj.to_interface());
            let out = cand_out();
            let cfg = ClientConfig::default();
            let mut cache = CompAnchorCache::default();

            // (a) S0 cand::capture(..., None, ...): empty/failed GetSelection -> None (never falls back to GetGUIThreadInfo).
            assert!(cand::capture(1, &ctx, None, &out, &cfg, 0, false, &mut cache).is_none());

            // With valid GetSelection, IS_PASSWORD InputScope or ES_PASSWORD HWND -> None without GetTextExt.
            *ctx_obj.selection_range.borrow_mut() = Some(range.clone());
            let pw_scope: IUnknown = ComObject::new(MockInputScope { code: windows::Win32::UI::TextServices::IS_PASSWORD })
                .to_interface::<windows::Win32::UI::TextServices::ITfInputScope>()
                .cast()
                .unwrap();
            let pw_prop: ITfReadOnlyProperty = ComObject::new(MockReadOnlyProp { ctx: ctx.clone(), scope: pw_scope }).to_interface();
            *ctx_obj.input_scope_prop.borrow_mut() = Some(pw_prop.clone());
            assert!(cand::capture(1, &ctx, None, &out, &cfg, 0, false, &mut cache).is_none());
            assert_eq!(view_obj.get_text_ext_calls.get(), 0, "S0 password InputScope must block before GetTextExt");

            *ctx_obj.input_scope_prop.borrow_mut() = None;
            view_obj.wnd.set(pw_edit.0);
            assert!(cand::capture(1, &ctx, None, &out, &cfg, 0, false, &mut cache).is_none());
            assert_eq!(view_obj.get_text_ext_calls.get(), 0, "S0 ES_PASSWORD HWND must block before GetTextExt");

            // Normal S0 field -> captures caret rect with needs_layout_retry == false and leaves CompAnchorCache empty.
            view_obj.wnd.set(normal_edit.0);
            let show = cand::capture(1, &ctx, None, &out, &cfg, 0, false, &mut cache).expect("S0 normal capture succeeds");
            assert_eq!(show.rect, Some(caret_rect));
            assert!(!show.needs_layout_retry);
            assert!(cache.is_empty(), "S0 capture must skip CompAnchorCache");
            drop(show);

            // (b) SEC-SM-01: non-UILess host with rect == None causes present_ui visible == false,
            //     so apply_row_action immediately clears sel_open, sel_ctx, and page_keys_open in S0.
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            svc.set_sel_state(true, Some(&ctx));
            svc.page_keys_open.set(true);
            assert!(svc.sel_open.get() && svc.sel_ctx.borrow().is_some());
            let no_rect_show = cand::Show {
                rect: None,
                owner: HWND::default(),
                doc_mgr: None,
                items: vec!["⋯".encode_utf16().collect()],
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
            };
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(no_rect_show))));
            assert!(!svc.sel_open.get(), "SEC-SM-01: invisible S0 present_ui must clear sel_open");
            assert!(svc.sel_ctx.borrow().is_none(), "SEC-SM-01: invisible S0 present_ui must clear sel_ctx");
            assert!(!svc.page_keys_open.get(), "SEC-SM-01: invisible S0 present_ui must clear page_keys_open");

            // (c) SEC-SM-03(2): RealCtrlATeardownPort releases sel_ctx's id even when Ctrl+A arrives on a different ctx.
            svc.set_sel_state(true, Some(&ctx));
            let mut ctrl_a_port = RealCtrlATeardownPort {
                svc: &svc,
                ec: 1,
                ctx: &other_ctx,
                tid: 1,
                me: ctx_id(&other_ctx),
                open: None,
            };
            let (has_open, release_ctx) = ctrl_a_port.take_and_clear_state();
            assert!(!has_open);
            assert_eq!(release_ctx, ctx_id(&ctx), "RealCtrlATeardownPort must release sel_ctx id across contexts");
            assert!(!svc.sel_open.get() && svc.sel_ctx.borrow().is_none());

            // (d) SEC-SM-03(3): handle_cand_action in S0 with privacy.suppress_cand aborts without calling host and clears sel state.
            *ctx_obj.input_scope_prop.borrow_mut() = Some(pw_prop);
            ctx_obj.sync_write_invoke.set(Some(5));
            svc.set_sel_state(true, Some(&ctx));
            svc.handle_cand_action(cand::CandAction::Pick(0));
            assert_eq!(ctx_obj.sync_write_requests.get(), 1);
            assert!(!svc.sel_open.get() && svc.sel_ctx.borrow().is_none(), "S0 CandAction in password field must clear sel_open/sel_ctx");

            // (e) OnPopContext, OnUninitDocumentMgr, OnKillThreadFocus, OnSetFocus, sync_observed_openclose, and
            //     OnChange(OPENCLOSE=0) (both SyncEnglishIdle and SyncIconOnly, zero SYNC_WRITE) all clear S0 sel state.
            let before_writes = ctx_obj.sync_write_requests.get();
            svc.set_sel_state(true, Some(&ctx));
            svc.OnPopContext(Ref::from(&other_ctx)).unwrap();
            assert!(svc.sel_open.get(), "unrelated OnPopContext must keep sel_ctx");
            svc.OnPopContext(Ref::from(&ctx)).unwrap();
            assert!(!svc.sel_open.get() && svc.sel_ctx.borrow().is_none(), "matching OnPopContext clears S0 sel state");

            svc.set_sel_state(true, Some(&ctx));
            *svc.last_focus_dim.borrow_mut() = Some(dim.clone());
            svc.OnUninitDocumentMgr(Ref::from(&dim)).unwrap();
            assert!(!svc.sel_open.get() && svc.sel_ctx.borrow().is_none(), "OnUninitDocumentMgr clears S0 sel state");

            svc.set_sel_state(true, Some(&ctx));
            svc.OnKillThreadFocus().unwrap();
            assert!(!svc.sel_open.get() && svc.sel_ctx.borrow().is_none(), "OnKillThreadFocus clears S0 sel state");

            // Use ModeRig for real OPENCLOSE=0 compartment transitions: SyncEnglishIdle, SyncIconOnly, sync_observed_openclose, OnSetFocus.
            let rig = ModeRig::new();
            let doc_a = rig.focused_doc();
            let doc_b: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();

            // OnSetFocus to another doc clears S0 sel state.
            rig.svc.set_sel_state(true, Some(&ctx));
            rig.set_focus(Some(&doc_b), Some(&doc_a));
            assert!(!rig.svc.sel_open.get() && rig.svc.sel_ctx.borrow().is_none(), "OnSetFocus clears S0 sel state");

            // OnChange(OPENCLOSE=0) via SyncEnglishIdle (focused) clears S0 sel state with zero SYNC_WRITE.
            rig.svc.set_sel_state(true, Some(&ctx));
            rig.external_write(false);
            assert!(!rig.svc.sel_open.get() && rig.svc.sel_ctx.borrow().is_none(), "OnChange(OPENCLOSE=0) SyncEnglishIdle clears S0 sel state");

            // OnChange(OPENCLOSE=0) via SyncIconOnly (thread_unfocused == true) clears S0 sel state with zero SYNC_WRITE.
            rig.external_write(true);
            rig.svc.set_sel_state(true, Some(&ctx));
            rig.svc.thread_unfocused.set(true);
            rig.external_write(false);
            assert!(!rig.svc.sel_open.get() && rig.svc.sel_ctx.borrow().is_none(), "OnChange(OPENCLOSE=0) SyncIconOnly clears S0 sel state");

            // sync_observed_openclose() observing OPENCLOSE=0 clears S0 sel state with zero SYNC_WRITE.
            rig.svc.thread_unfocused.set(false);
            rig.external_write(true);
            rig.svc.set_sel_state(true, Some(&ctx));
            rig.open.set(0);
            assert!(!rig.svc.sync_observed_openclose());
            assert!(!rig.svc.sel_open.get() && rig.svc.sel_ctx.borrow().is_none(), "sync_observed_openclose clears S0 sel state");
            assert_eq!(ctx_obj.sync_write_requests.get(), before_writes, "lifecycle, sync_observed_openclose & OnChange teardowns must use zero SYNC_WRITE");

            rig.svc.deactivate().unwrap();
            svc.deactivate().unwrap();
            cand::destroy();
        }

        /// docs/spec/windows-tip.md §3.16 through `OnKeyDown`: a key types its symbol and closes the keypad, the pin keeps it open, and the
        /// repeats of the key, held down, type nothing more, also after the focus has moved inside the thread.
        #[test]
        fn a_keypad_key_types_once_and_closes_unless_pinned() {
            let _lock = crate::GDI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
            let bytes = std::fs::read(&path).expect("read chewing-symbols.dat");
            keypad::set_test_categories(Some(shanjie_win_proto::symbols::SymbolMenu::parse(&bytes).unwrap().to_keypad_categories()));
            let rig = ModeRig::new();
            let dim = rig.focused_doc();
            let ctx_obj = ComObject::new(MockContext::new(dim.clone()));
            let ctx: ITfContext = ctx_obj.to_interface();
            *ctx_obj.selection_range.borrow_mut() = Some(ComObject::new(MockRange { ctx: ctx.clone() }).to_interface());
            *ctx_obj.inserted.borrow_mut() = Some(Vec::new());
            ctx_obj.sync_write_invoke.set(Some(5));
            let some = Some(ctx);
            const REPEAT: isize = 1 << 30;
            let down = |vk: u32, flags: isize| {
                let (w, l) = (WPARAM(vk as usize), LPARAM(flags));
                assert_eq!(rig.svc.OnTestKeyDown(Ref::from(&some), w, l).unwrap(), TRUE, "{vk:#x}: asked");
                assert_eq!(rig.svc.OnKeyDown(Ref::from(&some), w, l).unwrap(), TRUE, "{vk:#x}: eaten");
            };
            let up = |vk: u32| {
                let _ = rig.svc.OnKeyUp(Ref::from(&some), WPARAM(vk as usize), LPARAM(REPEAT)).unwrap();
            };
            let text = || String::from_utf16(ctx_obj.inserted.borrow().as_ref().unwrap()).unwrap();
            let open = || assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None));
            let focus_away_and_back = || {
                let other: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                rig.set_focus(Some(&other), Some(&dim));
                rig.set_focus(Some(&dim), Some(&other));
            };

            for (vk, want) in [(keys::VK_OEM_COMMA, "，"), (0x0D, "，！")] {
                open();
                down(vk, 0);
                assert!(text() == want && !keypad::is_open(), "{vk:#x} types and closes");
                down(vk, REPEAT);
                TEST_KEY_DOWN.with(|k| k.set(Some(vk)));
                focus_away_and_back();
                down(vk, REPEAT);
                assert_eq!(text(), want, "held down, {vk:#x} types nothing more");
                up(vk);
                assert!(rig.svc.eat_repeats_of.get().is_none(), "released");
                // Released while the focus was elsewhere: no key-up comes, and the next long press must repeat in the document.
                rig.svc.eat_repeats_of.set(Some(vk));
                TEST_KEY_DOWN.with(|k| k.set(None));
                focus_away_and_back();
                assert!(rig.svc.eat_repeats_of.get().is_none(), "released elsewhere");
            }

            open();
            down(0xC0, 0);
            down(0xC0, REPEAT);
            assert!(keypad::is_pinned(), "held down, the backquote key pins once");
            down(0x41, 0);
            down(0x41, REPEAT);
            up(0x41);
            down(0x41, 0);
            assert!(text() == "，！《《" && keypad::is_open(), "pinned: one symbol a press, and it stays");
            down(0xC0, 0);
            down(0x53, 0);
            assert!(text() == "，！《《》" && !keypad::is_open(), "not pinned any more");
            keypad::destroy();
            keypad::clear_test_categories();
        }

        /// WIN-PUNCT-KEYPAD-1 (§4(1)): Windows-side integration tests for `doc::insert_committed_text`
        /// (surrogate-pair Emoji `[0xD83D, 0xDE00]`), `OnPreservedKey(GUID_PRESERVEDKEY_KEYPAD(_UP))`,
        /// `CandSuspendState` + `apply_row_action` async `Suspended` update vs non-`Suspended` keypad close,
        /// `present_ui_with_retain` `HostDraws`, `OnSetFocus(NULL)` / `OnChange(OPENCLOSE=0)` / `OnKillThreadFocus`
        /// / `OnPopContext` / `OnUninitDocumentMgr` / `OnCompositionTerminated` / `PollSession::give_up` teardown,
        /// and PR #531 `guard_pending_ctx_for_key` cross-context identity guard.
        #[test]
        fn win_punct_keypad_doc_insert_suspend_lifecycle_and_pending_ctx_guard() {
            use windows::Win32::UI::TextServices::{
                IEnumTfUIElements, ITfInsertAtSelection, ITfInsertAtSelection_Impl, ITfUIElement,
                ITfUIElementMgr, ITfUIElementMgr_Impl, INSERT_TEXT_AT_SELECTION_FLAGS,
            };

            // 1. `doc::insert_committed_text` passes surrogate-pair Emoji `[0xD83D, 0xDE00]` verbatim.
            #[implement(ITfContext, ITfInsertAtSelection)]
            struct InsertMockCtx {
                inserted: RefCell<Vec<u16>>,
            }
            impl ITfInsertAtSelection_Impl for InsertMockCtx_Impl {
                fn InsertTextAtSelection(
                    &self,
                    _ec: u32,
                    _dwflags: INSERT_TEXT_AT_SELECTION_FLAGS,
                    pchtext: &PCWSTR,
                    cch: i32,
                ) -> Result<ITfRange> {
                    if !pchtext.is_null() && cch > 0 {
                        // SAFETY: caller passed `cch` UTF-16 units in `pchtext`.
                        let slice = unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) };
                        self.inserted.borrow_mut().extend_from_slice(slice);
                    }
                    Err(Error::from(E_NOTIMPL))
                }
                fn InsertEmbeddedAtSelection(
                    &self,
                    _ec: u32,
                    _dwflags: u32,
                    _pdataobject: Ref<'_, windows::Win32::System::Com::IDataObject>,
                ) -> Result<ITfRange> {
                    Err(Error::from(E_NOTIMPL))
                }
            }
            impl ITfContext_Impl for InsertMockCtx_Impl {
                fn RequestEditSession(&self, _tid: u32, _pes: Ref<'_, ITfEditSession>, _dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS) -> Result<HRESULT> { Err(Error::from(E_NOTIMPL)) }
                fn InWriteSession(&self, _tid: u32) -> Result<BOOL> { Err(Error::from(E_NOTIMPL)) }
                fn GetSelection(&self, _ec: u32, _ulindex: u32, _ulcount: u32, _pselection: *mut TF_SELECTION, _pcfetched: *mut u32) -> Result<()> { Err(Error::from(E_NOTIMPL)) }
                fn SetSelection(&self, _ec: u32, _ulcount: u32, _pselection: *const TF_SELECTION) -> Result<()> { Err(Error::from(E_NOTIMPL)) }
                fn GetStart(&self, _ec: u32) -> Result<ITfRange> { Err(Error::from(E_NOTIMPL)) }
                fn GetEnd(&self, _ec: u32) -> Result<ITfRange> { Err(Error::from(E_NOTIMPL)) }
                fn GetActiveView(&self) -> Result<ITfContextView> { Err(Error::from(E_NOTIMPL)) }
                fn EnumViews(&self) -> Result<IEnumTfContextViews> { Err(Error::from(E_NOTIMPL)) }
                fn GetStatus(&self) -> Result<TS_STATUS> { Err(Error::from(E_NOTIMPL)) }
                fn GetProperty(&self, _guidprop: *const GUID) -> Result<ITfProperty> { Err(Error::from(E_NOTIMPL)) }
                fn GetAppProperty(&self, _guidprop: *const GUID) -> Result<ITfReadOnlyProperty> { Err(Error::from(E_NOTIMPL)) }
                fn TrackProperties(&self, _prgprop: *const *const GUID, _cprop: u32, _prgappprop: *const *const GUID, _cappprop: u32) -> Result<ITfReadOnlyProperty> { Err(Error::from(E_NOTIMPL)) }
                fn EnumProperties(&self) -> Result<IEnumTfProperties> { Err(Error::from(E_NOTIMPL)) }
                fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn CreateRangeBackup(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<ITfRangeBackup> { Err(Error::from(E_NOTIMPL)) }
            }
            let ins_obj = ComObject::new(InsertMockCtx { inserted: RefCell::new(Vec::new()) });
            let ins_ctx: ITfContext = ins_obj.to_interface();
            let emoji = [0xD83Du16, 0xDE00u16];
            let _ = doc::insert_committed_text(1, &ins_ctx, &emoji);
            assert_eq!(ins_obj.inserted.borrow().as_slice(), &emoji, "surrogate-pair Emoji passed intact to InsertTextAtSelection");

            // 2. `present_ui_with_retain` under UILess `HostDraws`: `retain = true` returns `(true, false, Some(show))`,
            //    while `present_ui` (`retain = false`) returns `(None, true)`.
            #[implement(ITfUIElementMgr)]
            struct HostDrawsMgr {
                next_id: Cell<u32>,
            }
            impl ITfUIElementMgr_Impl for HostDrawsMgr_Impl {
                fn BeginUIElement(&self, _p: Ref<'_, ITfUIElement>, pbshow: *mut BOOL, pid: *mut u32) -> Result<()> {
                    let id = self.next_id.get();
                    self.next_id.set(id + 1);
                    // SAFETY: valid test out pointers.
                    unsafe {
                        *pbshow = FALSE;
                        *pid = id;
                    }
                    Ok(())
                }
                fn UpdateUIElement(&self, _id: u32) -> Result<()> { Ok(()) }
                fn EndUIElement(&self, _id: u32) -> Result<()> { Ok(()) }
                fn GetUIElement(&self, _id: u32) -> Result<ITfUIElement> { Err(Error::from(E_NOTIMPL)) }
                fn EnumUIElements(&self) -> Result<IEnumTfUIElements> { Err(Error::from(E_NOTIMPL)) }
            }
            let _lock = crate::GDI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mgr_obj = ComObject::new(HostDrawsMgr { next_id: Cell::new(1) });
            let mgr: ITfUIElementMgr = mgr_obj.to_interface();
            let make_show = |tag: u16| cand::Show {
                rect: Some(RECT { left: 100, top: 100, right: 140, bottom: 120 }),
                owner: HWND::default(),
                doc_mgr: None,
                items: vec![vec![tag]],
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
                needs_layout_retry: true,
                anchor_span: None,
            };
            let (vis, retry, retained) = cand::present_ui_with_retain(Some(&mgr), make_show(0x4F60), None, true);
            assert!(vis && !retry && retained.is_some(), "HostDraws with retain=true returns (true, false, Some(show)) without arming layout_retry");
            drop(retained);
            let (retry_legacy, vis_legacy) = cand::present_ui(Some(&mgr), make_show(0x4F60), None);
            assert!(vis_legacy && retry_legacy.is_none(), "present_ui keeps (None, true) on HostDraws");
            cand::hide();

            // 3. `apply_row_action` while keypad is open:
            //    - With `Suspended(show_1)`: `Replace(Some(Cand(show_2)))` replaces suspended snapshot in place, keeps keypad open, does NOT show D2D cand!
            //    - Without `Suspended`: `Replace(Some(Cand(show_3)))` (`selected.is_some()`) closes keypad BEFORE presenting cand!
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
            let bytes = std::fs::read(&path).expect("read chewing-symbols.dat");
            let cats = shanjie_win_proto::symbols::SymbolMenu::parse(&bytes).unwrap().to_keypad_categories();
            keypad::set_test_categories(Some(cats));

            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None));
            assert!(keypad::is_open());

            svc.set_cand_suspend(CandSuspendState::Suspended(make_show(0x4E00)));
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(make_show(0x4E01)))));
            assert!(keypad::is_open(), "async Suspended candidate update must keep keypad open");
            assert!(!cand::is_shown(), "async Suspended candidate update must NOT call present_ui");
            let updated = svc.take_suspended_cand().expect("updated Suspended show_2");
            assert_eq!(updated.items, vec![vec![0x4E01]]);
            drop(updated);

            // Non-Suspended `selected.is_some()` closes keypad first!
            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(make_show(0x4E02)))));
            assert!(!keypad::is_open(), "non-Suspended candidate presentation must close keypad");
            cand::hide();

            // 4. `OnSetFocus(NULL)` and `OnChange(OPENCLOSE=0)` close keypad immediately (and tear down Suspended).
            let rig = ModeRig::new();
            assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None));
            rig.svc.set_cand_suspend(CandSuspendState::Suspended(make_show(0x4E03)));
            rig.set_focus(None, None);
            assert!(!keypad::is_open(), "OnSetFocus(NULL) must close keypad immediately");
            assert!(!rig.svc.is_suspended_cand(), "OnSetFocus(NULL) must clear cand_suspend");

            assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None));
            rig.svc.set_cand_suspend(CandSuspendState::Suspended(make_show(0x4E04)));
            rig.external_write(false);
            assert!(!keypad::is_open(), "OnChange(OPENCLOSE=0) must close keypad immediately");
            assert!(!rig.svc.is_suspended_cand(), "OnChange(OPENCLOSE=0) must clear cand_suspend");

            // 5. `OnPreservedKey` with `GUID_PRESERVEDKEY_KEYPAD_UP` clears `keypad_hotkey_held`.
            svc.keypad_hotkey_held.set(Some(1234));
            assert_eq!(svc.OnPreservedKey(Ref::default(), &GUID_PRESERVEDKEY_KEYPAD_UP).unwrap(), FALSE);
            assert!(svc.keypad_hotkey_held.get().is_none());

            // 6. `PollSession::give_up` clears `cand_suspend`.
            svc.set_cand_suspend(CandSuspendState::Suspended(make_show(0x4E05)));
            {
                let mut ps = PollSession { ec: 1, svc: &svc, expected_ui_gen: 0, t_out: Cell::new(0) };
                <PollSession<'_> as poll::Port>::give_up(&mut ps);
            }
            assert!(!svc.is_suspended_cand(), "PollSession::give_up must clear cand_suspend");

            // 7. PR #531 `pending_ctx` cross-context identity guard and `close_keypad_and_maybe_resume_cand`
            // cross-context resume rejection on real COM `ITfContext`s sharing one `ITfDocumentMgr`.
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_a: ITfContext = ComObject::new(MockContext::new(dim.clone())).to_interface();
            let ctx_b: ITfContext = ComObject::new(MockContext::new(dim)).to_interface();
            *svc.pending_ctx.borrow_mut() = Some(ctx_a.clone());
            // Without an active client pending key, guard leaves pending_ctx untouched; with same ctx, matches == true.
            assert!(same_com_identity(&ctx_a, &ctx_a));
            assert!(!same_com_identity(&ctx_a, &ctx_b));
            svc.guard_pending_ctx_for_key(&ctx_b);

            // Cross-context candidate resume must refuse when `ctx` != `comp.ctx` (even on same `ITfDocumentMgr`).
            svc.active.set(true);
            svc.set_sel_state(true, Some(&ctx_a));
            let range_a: ITfRange = ComObject::new(MockRange { ctx: ctx_a.clone() }).to_interface();
            let comp_a: ITfComposition = ComObject::new(MockComposition { range: range_a }).to_interface();
            *svc.comp.borrow_mut() = Some(Comp::new(comp_a, ctx_a.clone()));
            svc.set_cand_suspend(CandSuspendState::Suspended(make_show(0x4E06)));
            assert!(
                !svc.close_keypad_and_maybe_resume_cand(true, Some(&ctx_b)),
                "cross-context close must never resume suspended candidates onto another ITfContext"
            );
            assert!(!svc.is_suspended_cand(), "refused cross-context resume must clear cand_suspend");

            // 8. `KeypadAction::Aborted` (fail-closed redraw failure inside `keypad.rs`) routes through
            // `close_keypad_and_maybe_resume_cand(false, None)` and clears `CandSuspendState::Suspended`.
            svc.set_sel_state(true, Some(&ctx_a));
            let range_a2: ITfRange = ComObject::new(MockRange { ctx: ctx_a.clone() }).to_interface();
            let comp_a2: ITfComposition = ComObject::new(MockComposition { range: range_a2 }).to_interface();
            *svc.comp.borrow_mut() = Some(Comp::new(comp_a2, ctx_a.clone()));
            svc.set_cand_suspend(CandSuspendState::Suspended(make_show(0x4E07)));
            svc.handle_keypad_action(keypad::KeypadAction::Aborted);
            assert!(!svc.is_suspended_cand(), "KeypadAction::Aborted must clear cand_suspend (Invariant 3)");
            assert!(svc.comp.borrow().is_none(), "KeypadAction::Aborted must tear down orphaned composition");

            rig.svc.deactivate().unwrap();
            svc.deactivate().unwrap();
            keypad::destroy();
            keypad::clear_test_categories();
            cand::destroy();
        }

        // ---- WIN-DOORBELL-1: the layers of our own code, drawing at once, nothing asked behind a key ----

        /// A document whose top context is `top`.
        #[implement(ITfDocumentMgr)]
        struct TopDocMgr {
            top: RefCell<Option<ITfContext>>,
        }

        impl ITfDocumentMgr_Impl for TopDocMgr_Impl {
            fn CreateContext(&self, _tidowner: u32, _dwflags: u32, _punk: Ref<'_, IUnknown>, _ppic: OutRef<'_, ITfContext>, _pectextstore: *mut u32) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Push(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Pop(&self, _dwflags: u32) -> Result<()> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetTop(&self) -> Result<ITfContext> {
                self.top.borrow().clone().ok_or_else(|| Error::from(E_NOTIMPL))
            }
            fn GetBase(&self) -> Result<ITfContext> {
                self.GetTop()
            }
            fn EnumContexts(&self) -> Result<IEnumTfContexts> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        /// A thread manager that is also the manager of the UI elements, of an App that draws the candidates itself. The hooks run inside our calls.
        #[implement(ITfThreadMgr, ITfUIElementMgr)]
        struct HookMgr {
            focus: ITfDocumentMgr,
            updates: Cell<u32>,
            in_update: Hook,
            in_end: Hook,
        }

        impl ITfThreadMgr_Impl for HookMgr_Impl {
            fn Activate(&self) -> Result<u32> {
                Err(Error::from(E_NOTIMPL))
            }
            fn Deactivate(&self) -> Result<()> {
                Ok(())
            }
            fn CreateDocumentMgr(&self) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumDocumentMgrs(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfDocumentMgrs> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetFocus(&self) -> Result<ITfDocumentMgr> {
                Ok(self.focus.clone())
            }
            fn SetFocus(&self, _pdimfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> {
                Ok(())
            }
            fn AssociateFocus(&self, _hwnd: HWND, _pdimnew: Ref<'_, ITfDocumentMgr>) -> Result<ITfDocumentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
            fn IsThreadFocus(&self) -> Result<BOOL> {
                Ok(TRUE)
            }
            fn GetFunctionProvider(&self, _clsid: *const GUID) -> Result<ITfFunctionProvider> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumFunctionProviders(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfFunctionProviders> {
                Err(Error::from(E_NOTIMPL))
            }
            fn GetGlobalCompartment(&self) -> Result<ITfCompartmentMgr> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        impl windows::Win32::UI::TextServices::ITfUIElementMgr_Impl for HookMgr_Impl {
            fn BeginUIElement(&self, _p: Ref<'_, windows::Win32::UI::TextServices::ITfUIElement>, pbshow: *mut BOOL, pid: *mut u32) -> Result<()> {
                // SAFETY: valid test out pointers.
                unsafe {
                    *pbshow = FALSE;
                    *pid = 1;
                }
                Ok(())
            }
            fn UpdateUIElement(&self, _id: u32) -> Result<()> {
                self.updates.set(self.updates.get() + 1);
                run_hook(&self.in_update);
                Ok(())
            }
            fn EndUIElement(&self, _id: u32) -> Result<()> {
                run_hook(&self.in_end);
                Ok(())
            }
            fn GetUIElement(&self, _id: u32) -> Result<windows::Win32::UI::TextServices::ITfUIElement> {
                Err(Error::from(E_NOTIMPL))
            }
            fn EnumUIElements(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfUIElements> {
                Err(Error::from(E_NOTIMPL))
            }
        }

        /// A text service with a composition open that waits for a poll's answer; the App runs an asynchronous session at once.
        struct Waiting {
            svc: ComObject<TextService>,
            ctx_obj: ComObject<MockContext>,
            ctx: ITfContext,
            host: crate::pipeio::Pipe,
        }

        impl Waiting {
            fn new() -> Self {
                Self::with_keys(0)
            }
            /// The same with `n` keys in flight that the poller knows nothing of.
            fn with_keys(n: u64) -> Self {
                TEST_KEYBOARD_ELSEWHERE.with(|k| k.set(false));
                let (svc, ctx_obj, ctx, host) = waiting_service(n);
                ctx_obj.takes_selection.set(true);
                ctx_obj.async_write_mode.set(AsyncWriteMode::Now);
                if n == 0 {
                    svc.clear_pending_ctx();
                }
                svc.poller.borrow_mut().key_answered(true, false, client::now_ms(), 1, |_, _, _| {});
                svc.poll_sync();
                Self { svc, ctx_obj, ctx, host }
            }
            /// The host's answer to the first poll: a composition the rerank changed, and nothing more to come.
            fn has_result(self) -> Self {
                self.says(1, Self::changed(), false)
            }
            /// The host's answer to the first poll: the job is not done. (Without an answer the poll would time out and the wait end.)
            fn still_running(self) -> Self {
                self.says(1, shanjie_win_proto::PollResult::Running, true)
            }
            fn changed() -> shanjie_win_proto::PollResult {
                let out = Out { preedit: "你好".encode_utf16().collect(), cursor_utf16: 2, ..empty_out() };
                shanjie_win_proto::PollResult::Snapshot { snap: 1, out }
            }
            /// The answer to poll number `seq`; `more`: a prediction is still being computed.
            fn says(self, seq: u64, what: shanjie_win_proto::PollResult, more: bool) -> Self {
                let polled = shanjie_win_proto::Polled { config_gen: 0, pending: false, pred_pending: more, what };
                let f = shanjie_win_proto::encode_server(seq, &shanjie_win_proto::ServerMsg::Polled(polled)).unwrap();
                self.host.write_all(&f, Some(Instant::now() + Duration::from_secs(1))).unwrap();
                self
            }
            fn mgr(&self) -> ComObject<HookMgr> {
                let focus = ComObject::new(TopDocMgr { top: RefCell::new(Some(self.ctx.clone())) }).to_interface();
                let mgr = ComObject::new(HookMgr { focus, updates: Cell::new(0), in_update: RefCell::new(None), in_end: RefCell::new(None) });
                *self.svc.thread_mgr.borrow_mut() = Some(mgr.to_interface());
                mgr
            }
            /// Whether a row waits to be drawn, and whether the present timer is set.
            fn row(&self) -> (bool, bool) {
                row(&self.svc)
            }
            /// How many polls the host was sent and has not read; anything else is an error.
            fn polls(&self) -> usize {
                let mut n = 0;
                loop {
                    match self.host.read_frame(Some(Instant::now() + Duration::from_millis(100))) {
                        Ok(f) => assert!(matches!(shanjie_win_proto::decode_client(&f), Some((_, shanjie_win_proto::ClientMsg::Poll { .. }))), "only polls are sent here"),
                        Err(client::ERR_TIMEOUT_CODE) => return n,
                        Err(code) => panic!("the text service has left the connection: {code}"),
                    }
                    n += 1;
                }
            }
            fn end(self) {
                *self.ctx_obj.before_return.borrow_mut() = None;
                IN_SET_TEXT.with(|h| *h.borrow_mut() = None);
                self.svc.deactivate().unwrap();
                cand::destroy();
            }
        }

        fn row(svc: &ComObject<TextService>) -> (bool, bool) {
            (svc.presentation.borrow().has_due(), svc.present_timer_armed.get())
        }

        /// Two candidates with the first selected, so that a `UIElement` is opened for them.
        fn doorbell_show() -> cand::Show {
            cand::Show {
                rect: Some(RECT { left: 100, top: 100, right: 160, bottom: 124 }),
                owner: HWND::default(),
                doc_mgr: None,
                items: vec![vec![0x4F60], vec![0x597D]],
                selected: Some(0),
                mode: crate::candlayout::Mode::VerticalCand,
                columns: 0,
                keys: 0,
                candidate_first: 0,
                candidate_total: 2,
                key_scheme: 1,
                candidate_size: 0,
                show_settings: false,
                t_out: 0,
                needs_layout_retry: false,
                anchor_span: None,
            }
        }

        #[test]
        fn doorbell_direct_draw_needs_exactly_one_frame() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().has_result();
            w.svc.poll_tick();
            assert_eq!((w.row(), w.svc.last_preedit.borrow().1), ((false, false), 2), "written and drawn before the tick is over");
            w.end();
            // Inside another layer the row is left to the present timer, which runs after it.
            for outer in [poll::Frame::enter, poll::Frame::session, poll::Frame::own_window] {
                let w = Waiting::new().has_result();
                let frame = outer();
                w.svc.poll_tick();
                assert_eq!((w.row(), w.svc.last_preedit.borrow().1), ((true, true), 2));
                drop(frame);
                pump_thread_timers_until(|| !w.row().0, 2_000);
                assert!(!w.row().0, "drawn by the present timer");
                w.end();
            }
        }

        #[test]
        fn doorbell_direct_draw_kills_the_present_timer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().has_result();
            assert!(w.svc.arm_present_timer());
            w.svc.poll_tick();
            assert_eq!(w.row(), (false, false), "nothing is left for the timer");
            w.end();
            // Without a row it stays: it also carries what waits for the taskbar.
            let w = Waiting::new();
            assert!(w.svc.arm_present_timer());
            w.svc.poll_tick();
            assert_eq!(w.row(), (false, true));
            w.end();
        }

        /// The App runs its message loop inside `UpdateUIElement` and a newer row is queued there: the timer that is set for it must outlive this tick.
        #[test]
        fn doorbell_a_row_queued_while_a_tick_draws_keeps_its_timer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().still_running();
            let mgr = w.mgr();
            let ui_gen = w.svc.presentation.borrow().generation();
            assert!(w.svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show())))));
            let (svc, again) = (w.svc.clone(), Cell::new(true));
            *mgr.in_update.borrow_mut() = Some(Rc::new(move || {
                if again.replace(false) {
                    svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show()))));
                }
            }));
            w.svc.poll_tick();
            assert_eq!((mgr.updates.get(), w.row()), (1, (true, true)), "one is drawn, the newer one is due and has its timer");
            *mgr.in_update.borrow_mut() = None;
            w.end();
        }

        /// The click comes while the tick waits for its answer: it was meant for the row that is on the screen, whether a ring or the timer brought the tick.
        #[test]
        fn doorbell_a_tick_draws_nothing_over_input_that_came_meanwhile() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            const KEY: u32 = 0x0001_0000;
            const CLICK: u32 = 0x0004_0000;
            for (rings, open, queued, drawn) in [(true, false, CLICK, false), (false, false, CLICK, false), (false, true, KEY, false), (false, false, KEY, true)] {
                let what = format!("rung {rings}, open {open}, queued {queued:#x}");
                let w = Waiting::new().has_result();
                TEST_QUEUE_STATUS.set(Some(0));
                let svc = w.svc.clone();
                *w.ctx_obj.before_return.borrow_mut() = Some(Rc::new(move || {
                    svc.sel_open.set(open);
                    TEST_QUEUE_STATUS.set(Some(queued));
                }));
                if rings {
                    bell_test::ring(bell_test::window().unwrap(), 0);
                } else {
                    w.svc.poll_tick();
                }
                assert_eq!((w.svc.last_preedit.borrow().1, w.row()), (2, (!drawn, !drawn)), "{what}");
                *w.ctx_obj.before_return.borrow_mut() = None;
                w.svc.sel_open.set(false);
                TEST_QUEUE_STATUS.set(None);
                if !drawn {
                    drawn_by_the_timer(&w);
                }
                w.end();
            }
        }

        #[test]
        fn doorbell_late_answers_are_drawn_at_once() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            for nested in [false, true] {
                let (svc, ctx_obj, _ctx, host) = waiting_service(1);
                ctx_obj.takes_selection.set(true);
                ctx_obj.async_write_mode.set(AsyncWriteMode::Now);
                answers(&host, 1, empty_out());
                let frame = nested.then(poll::Frame::enter);
                svc.poll_tick();
                assert_eq!((client::keys_in_flight(), row(&svc)), (0, (nested, nested)), "nested {nested}");
                drop(frame);
                svc.deactivate().unwrap();
            }
            cand::destroy();
        }

        /// The App runs the session after `RequestEditSession` has returned: the tick that asked for it is over, and the row it brought is due.
        fn late_waiting() -> Waiting {
            let w = Waiting::new().has_result();
            w.ctx_obj.async_write_mode.set(AsyncWriteMode::Queue);
            w.svc.poll_tick();
            assert_eq!(w.row(), (false, false));
            w.ctx_obj.run_next_queued_write();
            assert_eq!((w.row(), w.svc.last_preedit.borrow().1), ((true, true), 2), "written, and left to the timer");
            w
        }

        /// Takes the messages for a due row out of this thread's queue, and nothing else: no timer runs here. `handle`: the window gets them. -> how many there were
        fn row_messages(handle: bool) -> usize {
            use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};
            let (row, mut msg, mut n) = (bell_test::row_message(), MSG::default(), 0);
            assert_ne!(row, 0);
            // SAFETY: a valid out pointer; the message is one of this thread.
            while unsafe { PeekMessageW(&mut msg, None, row, row, PM_REMOVE) }.as_bool() {
                n += 1;
                if handle {
                    // SAFETY: as above.
                    unsafe { DispatchMessageW(&msg) };
                }
            }
            n
        }

        fn timer_slot_is_empty() -> bool {
            PRESENT_TIMER.with_borrow(Option::is_none)
        }

        fn drawn_by_the_timer(w: &Waiting) {
            assert_eq!(w.row(), (true, true), "left to the timer");
            // The next tick of the poll timer would draw the row too, and hide that the present timer is gone.
            w.svc.kill_poll_timer_for_test();
            pump_thread_timers_until(|| !w.row().0, 2_000);
            assert!(!w.row().0, "which draws it");
        }

        #[test]
        fn doorbell_late_row_is_drawn_by_our_own_message() {
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = late_waiting();
            assert_eq!((row_messages(true), w.row()), (1, (false, false)), "one message, and no timer had to run");
            assert!(timer_slot_is_empty(), "the timer is gone, not only its flag");
            assert_eq!(row_messages(false), 0);
            w.end();
            let w = late_waiting();
            assert_eq!(row_messages(false), 1);
            // SAFETY: a window of this thread.
            unsafe { PostMessageW(bell_test::window(), bell_test::row_message(), WPARAM(0xDEAD), LPARAM(7)) }.unwrap();
            assert_eq!((row_messages(true), w.row()), (1, (false, false)), "its parameters are not looked at");
            w.end();
        }

        #[test]
        fn doorbell_late_row_without_the_window_is_left_to_the_timer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().has_result();
            w.ctx_obj.async_write_mode.set(AsyncWriteMode::Queue);
            w.svc.poll_tick();
            crate::bell::destroy();
            w.ctx_obj.run_next_queued_write();
            assert_eq!(row_messages(false), 0);
            drawn_by_the_timer(&w);
            w.end();
        }

        /// What comes between the posting and the handling: the row is taken back, what waits for the taskbar is not.
        #[test]
        fn doorbell_late_row_that_was_taken_back_is_not_drawn() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for (what, take_back) in [("a key", TextService_Impl::invalidate_presentation as fn(&TextService_Impl)), ("the end of the composition", TextService_Impl::cand_closed)] {
                let w = late_waiting();
                w.svc.langbar_sync_pending.set(true);
                take_back(&w.svc);
                assert_eq!((row_messages(true), w.row()), (1, (false, true)), "{what}");
                taskbar_is_done_after(&w, what);
                w.end();
            }
        }

        #[test]
        fn doorbell_late_row_is_not_drawn_inside_another_layer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for outer in [poll::Frame::enter, poll::Frame::session, poll::Frame::own_window] {
                let w = late_waiting();
                let frame = outer();
                assert_eq!(row_messages(true), 1);
                drop(frame);
                drawn_by_the_timer(&w);
                w.end();
            }
        }

        /// A posted message is handled before the input that was in the queue first. A click must find the screen as it was, whatever was on it.
        #[test]
        fn doorbell_late_row_waits_for_the_input_in_the_queue() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            const KEY: u32 = 0x0001_0000;
            const CLICK: u32 = 0x0004_0000;
            #[derive(Clone, Copy, Debug, PartialEq)]
            enum Shown {
                Nothing,
                Passive,
                Open,
                Keypad,
            }
            let symbols = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat")).unwrap();
            keypad::set_test_categories(Some(shanjie_win_proto::symbols::SymbolMenu::parse(&symbols).unwrap().to_keypad_categories()));
            for (shown, open, queued, drawn) in [
                (Shown::Open, true, KEY, false),
                (Shown::Open, true, CLICK, false),
                (Shown::Open, true, 0, true),
                // The session has taken the new answer's state, the window still shows the old one.
                (Shown::Open, false, CLICK, false),
                (Shown::Passive, false, CLICK, false),
                (Shown::Passive, false, KEY, true),
                (Shown::Nothing, false, CLICK, false),
                (Shown::Keypad, false, CLICK, false),
                (Shown::Keypad, false, 0, true),
            ] {
                let what = format!("{shown:?}, open {open}, queued {queued:#x}");
                let w = late_waiting();
                match shown {
                    Shown::Nothing => {}
                    Shown::Passive => {
                        let mut row = doorbell_show();
                        (row.selected, row.mode) = (None, crate::candlayout::Mode::HorizontalPred);
                        w.svc.present_cand(None, row, None, false);
                    }
                    Shown::Open => drop(w.svc.present_cand(None, doorbell_show(), None, false)),
                    Shown::Keypad => assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None)),
                }
                assert_eq!((cand::is_shown(), cand::is_passive_shown()), (matches!(shown, Shown::Passive | Shown::Open), shown == Shown::Passive), "{what}");
                assert_eq!(w.row(), (true, true), "{what}");
                w.svc.sel_open.set(open);
                TEST_QUEUE_STATUS.set(Some(queued));
                assert_eq!((row_messages(true), w.row()), (1, (!drawn, !drawn)), "{what}");
                TEST_QUEUE_STATUS.set(None);
                w.svc.sel_open.set(false);
                keypad::hide();
                w.end();
            }
            keypad::set_test_categories(None);
        }

        /// A message sent from another thread arrives in the middle of whatever call of the App lets it in.
        #[test]
        fn doorbell_late_row_is_not_drawn_for_another_thread() {
            use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, SendMessageCallbackW, SendMessageW, SendNotifyMessageW, MSG, PM_NOREMOVE};
            unsafe extern "system" fn answered(_: HWND, _: u32, _: usize, _: windows::Win32::Foundation::LRESULT) {}
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = late_waiting();
            assert_eq!(row_messages(false), 1);
            let (to, message) = (bell_test::window().unwrap().0 as usize, bell_test::row_message());
            for way in 0..3 {
                let refused = bell_test::REFUSED.get();
                let (done, wait) = std::sync::mpsc::channel::<()>();
                let sender = std::thread::spawn(move || {
                    let to = HWND(to as *mut _);
                    // SAFETY: a window that lives until this thread is joined.
                    unsafe {
                        match way {
                            0 => drop(SendMessageW(to, message, None, None)),
                            1 => SendNotifyMessageW(to, message, WPARAM(0), LPARAM(0)).unwrap(),
                            _ => SendMessageCallbackW(to, message, WPARAM(0), LPARAM(0), Some(answered), 0).unwrap(),
                        }
                    }
                    let _ = wait.recv();
                });
                let until = Instant::now() + Duration::from_secs(5);
                while bell_test::REFUSED.get() == refused && Instant::now() < until {
                    let mut msg = MSG::default();
                    // Lets in what was sent, and takes nothing.
                    // SAFETY: a valid out pointer.
                    let _ = unsafe { PeekMessageW(&mut msg, None, message, message, PM_NOREMOVE) };
                    std::thread::sleep(Duration::from_millis(1));
                }
                drop(done);
                sender.join().unwrap();
                assert_eq!((bell_test::REFUSED.get(), w.row()), (refused + 1, (true, true)), "way {way}");
            }
            w.end();
        }

        /// Only a session with nothing of ours around it posts: in every other the layer outside goes on and draws, or leaves the row to the timer.
        #[test]
        fn doorbell_only_a_late_session_posts() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().has_result();
            w.svc.poll_tick();
            assert_eq!((w.row(), row_messages(false)), ((false, false), 0), "granted at once: the tick draws");
            w.end();

            let w = Waiting::new();
            w.ctx_obj.sync_write_invoke.set(Some(1));
            let ui_gen = w.svc.presentation.borrow().generation();
            assert!(w.svc.schedule_poll_action(ui_gen, RowAction::Hide));
            let session = |job: Box<dyn FnOnce()>| {
                doc::request(&w.ctx, 1, doc::SYNC_WRITE, move |_| {
                    job();
                    Ok(())
                })
                .unwrap()
            };
            let frame = poll::Frame::enter();
            session(Box::new(|| {}));
            assert_eq!(row_messages(false), 0, "a key's own session");
            drop(frame);
            let (ctx, inside) = (w.ctx.clone(), Rc::new(Cell::new(usize::MAX)));
            let seen = inside.clone();
            session(Box::new(move || {
                doc::request(&ctx, 1, doc::SYNC_WRITE, |_| Ok(())).unwrap();
                seen.set(row_messages(false));
            }));
            assert_eq!((inside.get(), row_messages(false)), (0, 1), "the outermost one, once");
            w.end();
        }

        /// Nothing is due: whoever posted the message has changed nothing, and the timer of the taskbar stays.
        #[test]
        fn doorbell_a_forged_row_message_does_nothing() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = waiting_for_the_taskbar();
            assert!(w.svc.arm_present_timer());
            crate::bell::post_draw();
            assert_eq!((row_messages(true), w.row(), w.svc.taskbar_waits()), (1, (false, true), true));
            assert!(!timer_slot_is_empty());
            taskbar_is_done_after(&w, "after a forged message");
            w.end();
        }

        #[test]
        fn doorbell_late_row_and_the_taskbar_are_done_by_one_message() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = late_waiting();
            w.svc.langbar_sync_pending.set(true);
            assert_eq!((row_messages(true), w.row(), w.svc.taskbar_waits()), (1, (false, false), false));
            w.end();
        }

        /// The App runs its message loop inside `UpdateUIElement` and a newer row is queued there: its timer must outlive the drawing of the older one.
        #[test]
        fn doorbell_a_row_queued_while_a_late_one_is_drawn_keeps_its_timer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            let mgr = w.mgr();
            let ui_gen = w.svc.presentation.borrow().generation();
            let due = || RowAction::Replace(Some(PopupShow::Cand(doorbell_show())));
            assert!(w.svc.schedule_poll_action(ui_gen, due()));
            let (svc, again) = (w.svc.clone(), Cell::new(true));
            *mgr.in_update.borrow_mut() = Some(Rc::new(move || {
                if again.replace(false) {
                    svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show()))));
                }
            }));
            crate::bell::post_draw();
            assert_eq!(row_messages(true), 1);
            assert_eq!(mgr.updates.get(), 1);
            drawn_by_the_timer(&w);
            *mgr.in_update.borrow_mut() = None;
            w.end();
        }

        #[test]
        fn doorbell_late_row_of_an_instance_that_is_not_active_is_not_drawn() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = late_waiting();
            w.svc.active.set(false);
            assert_eq!((row_messages(true), w.row()), (1, (true, true)));
            w.svc.active.set(true);
            w.end();
            draw_rang();
            assert!(timer_slot_is_empty() && bell_test::window().is_none(), "nothing comes back after `Deactivate`");
        }

        /// In a process of its own: nothing is touched before the DLL is marked as staying.
        #[test]
        fn doorbell_session_over_child() {
            if std::env::var_os("SHANJIE_TEST_DOORBELL_OVER").is_none() {
                return;
            }
            edit_session_over();
            draw_rang();
            crate::bell::post_draw();
            assert!(!attempted() && !crate::bell::attempted() && !bell_test::TOUCHED.get());
            assert_eq!(crate::dll::DllCanUnloadNow(), windows::Win32::Foundation::S_OK);
            let w = late_waiting();
            assert!(attempted() && crate::bell::attempted() && bell_test::TOUCHED.get());
            w.end();
        }

        #[test]
        fn doorbell_session_over_touches_nothing_in_a_fresh_process() {
            let st = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tip::tests::win_tests::doorbell_session_over_child", "--nocapture"])
                .env("SHANJIE_TEST_DOORBELL_OVER", "1")
                .status()
                .unwrap();
            assert!(st.success(), "{st}");
        }

        /// An App that runs its message loop inside a session of ours still gets the late answers of the keys: only a ring is refused there.
        #[test]
        fn doorbell_nested_timer_tick_still_runs() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            let (svc, ctx_obj, _ctx, host) = waiting_service(1);
            ctx_obj.takes_selection.set(true);
            ctx_obj.async_write_mode.set(AsyncWriteMode::Now);
            answers(&host, 1, empty_out());
            let frame = poll::Frame::session();
            svc.poll_tick();
            assert_eq!(waits(&svc), (0, false, false), "the late answer was taken");
            drop(frame);
            svc.deactivate().unwrap();
            cand::destroy();
        }

        #[test]
        fn doorbell_tick_inside_the_asking_session_returns_quietly() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().has_result();
            let seen = Rc::new(RefCell::new(Vec::new()));
            let (svc, log) = (w.svc.clone(), seen.clone());
            IN_SET_TEXT.with(|h| {
                *h.borrow_mut() = Some(Rc::new(move || {
                    assert!(poll::in_session() && svc.poller.try_borrow().is_err(), "inside the session that asks");
                    svc.langbar_sync_pending.set(true);
                    svc.poll_tick();
                    let after_tick = svc.langbar_sync_pending.get();
                    svc.flush_presentation();
                    log.borrow_mut().push((after_tick, svc.langbar_sync_pending.get()));
                }));
            });
            w.svc.poll_tick();
            assert_eq!(*seen.borrow(), [(true, true)], "neither timer touches the taskbar inside the session");
            assert!(!w.svc.langbar_sync_pending.get(), "the tick outside does");
            assert_eq!((w.row().0, w.polls(), w.svc.comp.borrow().is_some()), (false, 1, true));
            w.end();
        }

        thread_local! {
            /// What was seen inside the sessions of a test: a failed assertion there is a panic, which the guard of the session keeps to itself.
            static SEEN_INSIDE: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        }

        fn seen_inside(what: &'static str) {
            SEEN_INSIDE.with_borrow_mut(|seen| seen.push(what));
        }

        /// The App runs its message loop inside the session: the present timer fires there and leaves what waits for the taskbar alone.
        fn timer_inside_the_session(svc: &TextService_Impl) {
            let before = poll::in_session() && svc.taskbar_waits() && svc.arm_present_timer();
            pump_thread_timers_until(|| !svc.present_timer_armed.get(), 2_000);
            let fired = !svc.present_timer_armed.get() && svc.taskbar_waits();
            seen_inside(if before && fired { "fired, and it still waits" } else { "WRONG" });
        }

        fn taskbar_is_done_after(w: &Waiting, what: &str) {
            assert!(w.svc.taskbar_waits() && w.svc.present_timer_armed.get(), "{what}: the timer is set");
            pump_thread_timers_until(|| !w.svc.taskbar_waits(), 2_000);
            assert!(!w.svc.taskbar_waits() && !w.svc.present_timer_armed.get(), "{what}: done, and nothing more to do");
        }

        /// Waiting, with the poll timer stopped: only the present timer can bring the taskbar up to date before the next key.
        fn waiting_for_the_taskbar() -> Waiting {
            let w = Waiting::new();
            w.svc.poll_ended();
            w.ctx_obj.sync_write_invoke.set(Some(1));
            w.svc.langbar_sync_pending.set(true);
            w
        }

        /// The present timer fired inside a session. Every session goes through `DoEditSession`, so whoever asked for it, and however it ended, does not matter.
        #[test]
        fn doorbell_the_taskbar_is_not_forgotten_when_the_timer_fires_inside_a_session() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let ask = |w: &Waiting, flags, job: Box<dyn Fn()>| {
                let _ = doc::request(&w.ctx, 1, flags, move |_| {
                    job();
                    Ok(())
                });
            };

            let w = waiting_for_the_taskbar();
            let svc = w.svc.clone();
            ask(&w, doc::SYNC_WRITE, Box::new(move || timer_inside_the_session(&svc)));
            assert_eq!(SEEN_INSIDE.take(), ["fired, and it still waits"]);
            taskbar_is_done_after(&w, "a session that runs at once");
            w.end();

            let w = waiting_for_the_taskbar();
            w.ctx_obj.async_write_mode.set(AsyncWriteMode::Queue);
            let svc = w.svc.clone();
            ask(&w, doc::ASYNC_WRITE, Box::new(move || timer_inside_the_session(&svc)));
            assert!(!w.svc.present_timer_armed.get());
            w.ctx_obj.run_next_queued_write();
            assert_eq!(SEEN_INSIDE.take(), ["fired, and it still waits"]);
            taskbar_is_done_after(&w, "a session that runs later");
            w.end();

            let w = waiting_for_the_taskbar();
            let svc = w.svc.clone();
            ask(
                &w,
                doc::SYNC_WRITE,
                Box::new(move || {
                    timer_inside_the_session(&svc);
                    panic!("in a session");
                }),
            );
            assert_eq!(SEEN_INSIDE.take(), ["fired, and it still waits"]);
            taskbar_is_done_after(&w, "a session that panics");
            w.end();

            // Only the outermost one: set inside a session the timer would fire there again.
            let w = waiting_for_the_taskbar();
            let (svc, ctx) = (w.svc.clone(), w.ctx.clone());
            ask(
                &w,
                doc::SYNC_WRITE,
                Box::new(move || {
                    let inner = svc.clone();
                    let _ = doc::request(&ctx, 1, doc::SYNC_WRITE, move |_| {
                        timer_inside_the_session(&inner);
                        Ok(())
                    });
                    seen_inside(if svc.present_timer_armed.get() { "set again too early" } else { "not set yet" });
                }),
            );
            assert_eq!(SEEN_INSIDE.take(), ["fired, and it still waits", "not set yet"]);
            taskbar_is_done_after(&w, "a session in a session");
            w.end();

            // A composition of another context that the host gave up: ended by a session nobody waits for (`end_stale`).
            let w = waiting_for_the_taskbar();
            w.ctx_obj.async_write_mode.set(AsyncWriteMode::Queue);
            let other: ITfContext = ComObject::new(MockContext::new(ComObject::new(MockDocMgr).to_interface())).to_interface();
            let stale = w.svc.comp.borrow_mut().take().unwrap();
            end_stale(1, &other, 1, stale);
            let svc = w.svc.clone();
            IN_END_COMPOSITION.set(Some(Rc::new(move || timer_inside_the_session(&svc))));
            w.ctx_obj.run_next_queued_write();
            IN_END_COMPOSITION.set(None);
            assert_eq!(SEEN_INSIDE.take(), ["fired, and it still waits"]);
            taskbar_is_done_after(&w, "a stale composition");
            w.end();

            // Deactivated inside the session: nothing is left behind.
            let w = waiting_for_the_taskbar();
            let svc = w.svc.clone();
            ask(
                &w,
                doc::SYNC_WRITE,
                Box::new(move || {
                    timer_inside_the_session(&svc);
                    svc.deactivate().unwrap();
                }),
            );
            assert_eq!(SEEN_INSIDE.take(), ["fired, and it still waits"]);
            assert!(!w.svc.present_timer_armed.get() && AFTER_SESSION.with_borrow(Option::is_none));
            w.end();
        }

        /// A row that is taken back takes the present timer with it only if nothing else needs it.
        #[test]
        fn doorbell_the_taskbar_is_not_forgotten_when_a_row_is_taken_back() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let row = |w: &Waiting| {
                let ui_gen = w.svc.presentation.borrow().generation();
                assert!(w.svc.schedule_poll_action(ui_gen, RowAction::Hide) && w.svc.present_timer_armed.get());
            };
            let w = Waiting::new();
            w.svc.poll_ended();
            row(&w);
            w.svc.invalidate_presentation();
            assert_eq!(w.row(), (false, false), "nothing waits");
            w.end();

            type Wait = fn(&Waiting);
            let waits: [(&str, Wait); 3] = [
                ("the icon", |w| w.svc.langbar_sync_pending.set(true)),
                ("a hint", |w| {
                    let target = modehint::HintTarget { rect: RECT { left: 100, top: 100, right: 160, bottom: 124 }, owner: HWND::default() };
                    *w.svc.pending_fw_hint.borrow_mut() = Some((target, true, 0, 0, 0));
                }),
                ("a state to clear", |_| client::queue_full_width_clear(7)),
            ];
            for (what, wait) in waits {
                let w = Waiting::new();
                w.svc.poll_ended();
                wait(&w);
                row(&w);
                w.svc.cand_closed();
                assert!(!w.row().0, "{what}: the row is gone");
                taskbar_is_done_after(&w, what);
                w.end();
            }
        }

        /// docs/spec/windows-tip.md §5.4: every place where our code goes on after a call that may run the App's message loop is one layer, and here the only one.
        #[test]
        fn doorbell_every_entry_counts() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            let _sends = client::test_send_keys();
            type Seen = Rc<RefCell<Vec<(u32, bool, bool)>>>;
            let look = |seen: &Seen| -> Option<Rc<dyn Fn()>> {
                let seen = seen.clone();
                Some(Rc::new(move || seen.borrow_mut().push((poll::frames(), poll::in_session(), poll::in_own_window()))))
            };
            const PLAIN: (u32, bool, bool) = (1, false, false);
            const SESSION: (u32, bool, bool) = (1, true, false);
            const OWN_WINDOW: (u32, bool, bool) = (1, false, true);

            // Those that ask for a write session, looked at before `RequestEditSession` returns.
            type Entry = fn(&Waiting);
            let asking: [(&str, Entry, (u32, bool, bool)); 6] = [
                ("the poll timer", |w| w.svc.poll_tick(), PLAIN),
                ("a key", |w| drop(w.svc.OnKeyDown(Ref::from(&Some(w.ctx.clone())), WPARAM(0x0D), LPARAM(0)).unwrap()), PLAIN),
                (
                    "the focus",
                    |w| {
                        let to: Option<ITfDocumentMgr> = Some(ComObject::new(MockDocMgr).to_interface());
                        <TextService_Impl as ITfThreadMgrEventSink_Impl>::OnSetFocus(&w.svc, Ref::from(&to), Ref::from(&None)).unwrap();
                    },
                    PLAIN,
                ),
                ("the taskbar", |w| w.svc.toggle_ascii_from_langbar(), PLAIN),
                ("a click on a candidate", |w| w.svc.handle_cand_action(cand::CandAction::Pick(0)), OWN_WINDOW),
                (
                    "a click on the keypad",
                    |w| {
                        *w.svc.comp.borrow_mut() = None;
                        w.svc.handle_keypad_action(keypad::KeypadAction::Insert(keypad::SymbolUnits::new(vec![0x3002])));
                    },
                    OWN_WINDOW,
                ),
            ];
            for (what, enter, want) in asking {
                let w = Waiting::new();
                let _mgr = w.mgr();
                w.ctx_obj.async_write_mode.set(AsyncWriteMode::Refused);
                let seen = Seen::default();
                *w.ctx_obj.before_return.borrow_mut() = look(&seen);
                enter(&w);
                assert_eq!(seen.borrow().first(), Some(&want), "{what}");
                assert_eq!(poll::frames(), 0, "{what}: counted down");
                w.end();
            }

            // A session the App runs later is a layer by itself.
            let w = Waiting::new().has_result();
            w.ctx_obj.async_write_mode.set(AsyncWriteMode::Queue);
            w.svc.poll_tick();
            let seen = Seen::default();
            IN_SET_TEXT.with(|h| *h.borrow_mut() = look(&seen));
            w.ctx_obj.run_next_queued_write();
            assert_eq!(*seen.borrow(), [SESSION], "an edit session");
            w.end();

            // Those that draw or hide, looked at inside the calls about the `UIElement`.
            let w = Waiting::new();
            let mgr = w.mgr();
            let seen = Seen::default();
            let draw = || {
                let ui_gen = w.svc.presentation.borrow().generation();
                assert!(w.svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show())))));
                w.svc.flush_presentation();
                assert!(uielem::has_active());
            };
            *mgr.in_update.borrow_mut() = look(&seen);
            draw();
            assert_eq!(*seen.borrow(), [PLAIN], "drawing a row");
            *mgr.in_update.borrow_mut() = None;
            *mgr.in_end.borrow_mut() = look(&seen);
            seen.borrow_mut().clear();
            w.svc.presentation.borrow_mut().hide_at(0);
            w.svc.check_inertia();
            assert_eq!(*seen.borrow(), [PLAIN], "the end of the inertia");
            draw();
            seen.borrow_mut().clear();
            cand::hide_later();
            pump_thread_timers_until(|| !seen.borrow().is_empty(), 2_000);
            assert_eq!(*seen.borrow(), [PLAIN], "hiding later");
            *mgr.in_end.borrow_mut() = None;
            w.end();
            assert_eq!(poll::frames(), 0);
        }

        /// What is cleaned up after a panic ends the `UIElement`, a call into the App: it is inside the layer too.
        #[test]
        fn doorbell_the_cleanup_after_a_panic_is_inside_the_layer() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            type Entry = fn(&Waiting);
            let entries: [(&str, Entry, (u32, bool, bool)); 3] = [
                ("a sink", |w| drop(w.svc.guarded::<()>(|| panic!("in a sink"))), (1, false, false)),
                ("a key", |w| drop(w.svc.guarded_key(|| panic!("in a key"))), (1, false, false)),
                (
                    "a click on a candidate",
                    |w| {
                        // The click tells the poller, which is in use: a panic outside the edit session.
                        let _in_use = w.svc.poller.borrow();
                        w.svc.handle_cand_action(cand::CandAction::Pick(0));
                    },
                    (1, false, true),
                ),
            ];
            for (what, enter, want) in entries {
                let w = Waiting::new();
                let mgr = w.mgr();
                let ui_gen = w.svc.presentation.borrow().generation();
                w.svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show()))));
                w.svc.flush_presentation();
                assert!(uielem::has_active());
                let seen = Rc::new(RefCell::new(Vec::new()));
                let log = seen.clone();
                *mgr.in_end.borrow_mut() = Some(Rc::new(move || log.borrow_mut().push((poll::frames(), poll::in_session(), poll::in_own_window()))));
                enter(&w);
                assert_eq!(*seen.borrow(), [want], "{what}");
                assert_eq!(poll::frames(), 0, "{what}: counted down");
                *mgr.in_end.borrow_mut() = None;
                w.end();
            }
        }

        /// The composition is taken away first and its row last; an App that runs the poll timer in between must not get that row drawn.
        #[test]
        fn doorbell_row_of_an_ended_composition_is_not_drawn() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            let mgr = w.mgr();
            let ui_gen = w.svc.presentation.borrow().generation();
            assert!(w.svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show())))));
            let ticks = Rc::new(Cell::new(0));
            let (svc, n) = (w.svc.clone(), ticks.clone());
            *w.ctx_obj.before_return.borrow_mut() = Some(Rc::new(move || {
                assert!(svc.comp.borrow().is_none() && row(&svc).0, "between the two");
                svc.poll_tick();
                n.set(n.get() + 1);
            }));
            let to: Option<ITfDocumentMgr> = Some(ComObject::new(MockDocMgr).to_interface());
            <TextService_Impl as ITfThreadMgrEventSink_Impl>::OnSetFocus(&w.svc, Ref::from(&to), Ref::from(&None)).unwrap();
            assert_eq!((ticks.get(), mgr.updates.get(), w.row().0), (1, 0, false));
            w.end();
        }

        /// The key timed out and is in flight; its own handler goes on after this layer and has not told the poller yet.
        #[test]
        fn doorbell_a_timer_tick_between_a_timeout_and_the_wait_requests_no_session() {
            let _timeouts = client::test_timeouts();
            let w = Waiting::with_keys(1);
            let frame = poll::Frame::enter();
            w.svc.poll_tick();
            assert_eq!((w.ctx_obj.async_write_requests.get(), waits(&w.svc)), (0, (1, true, false)), "the outer layer goes on with it");
            drop(frame);
            w.end();
        }

        /// A key that an App sent while an outer key drew its row timed out, and the outer `key_answered` ended its wait: nobody else will start it again.
        #[test]
        fn doorbell_a_wait_cleared_by_an_outer_key_is_entered_again() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _timeouts = client::test_timeouts();
            let w = Waiting::with_keys(1);
            w.svc.poll_tick();
            assert_eq!((w.ctx_obj.async_write_requests.get(), waits(&w.svc)), (0, (1, true, true)));
            answers(&w.host, 1, empty_out());
            w.svc.poll_tick();
            assert_eq!((w.polls(), client::keys_in_flight()), (0, 0), "its answer is taken, and the connection is still good");
            w.end();
        }

        // ---- the doorbell's window ----

        use crate::bell::test as bell_test;

        #[test]
        fn doorbell_window_lives_from_the_first_wait_to_deactivate() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let idle = ComObject::new(TextService::new());
            idle.active.set(true);
            idle.was_activated.set(true);
            idle.poll_sync();
            assert!(bell_test::windows().is_empty(), "nothing is waited for");
            idle.deactivate().unwrap();

            // Made while the key's own handler is still on the stack.
            let (svc, ctx_obj, _ctx, host) = waiting_service(0);
            {
                let _key = poll::Frame::enter();
                svc.poller.borrow_mut().key_answered(true, false, client::now_ms(), 1, |_, _, _| {});
                svc.poll_sync();
                assert_eq!(bell_test::windows().len(), 1);
            }
            svc.poll_sync();
            assert_eq!(bell_test::windows().as_slice(), bell_test::window().as_slice(), "one, and the one that is remembered");
            // A key inside `Deactivate` waits again; the window it makes goes too.
            let (again, seen) = (svc.clone(), Rc::new(Cell::new(0)));
            let made = seen.clone();
            *ctx_obj.before_return.borrow_mut() = Some(Rc::new(move || {
                crate::bell::destroy();
                again.poller.borrow_mut().key_answered(true, false, client::now_ms(), 1, |_, _, _| {});
                again.poll_sync();
                made.set(bell_test::windows().len());
            }));
            svc.deactivate().unwrap();
            assert_eq!((seen.get(), bell_test::windows().len(), bell_test::window()), (1, 0, None));
            *ctx_obj.before_return.borrow_mut() = None;
            drop(host);

            // The work of `Deactivate` panics half-way.
            let w = Waiting::new();
            assert_eq!(bell_test::windows().len(), 1);
            {
                let _held = w.svc.shift_tap.borrow_mut();
                assert!(w.svc.deactivate().is_err(), "the job could not borrow it");
            }
            assert!(bell_test::windows().is_empty() && !w.svc.active.get());
            keypad::destroy();
            cand::destroy();
        }

        #[test]
        fn doorbell_window_is_not_made_inside_a_session() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().still_running();
            crate::bell::destroy();
            let session = poll::Frame::session();
            w.svc.poll_sync();
            assert!(bell_test::windows().is_empty());
            drop(session);
            w.svc.poll_tick();
            assert_eq!(bell_test::windows().len(), 1, "the tick makes it once it is out of its session");
            w.end();
        }

        #[test]
        fn doorbell_window_is_not_made_by_an_instance_that_is_not_active() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            crate::bell::destroy();
            w.svc.active.set(false);
            w.svc.poll_sync();
            assert!(w.svc.poller.borrow().armed() && bell_test::windows().is_empty() && bell_test::window().is_none());
            w.svc.active.set(true);
            w.svc.poll_sync();
            assert_eq!(bell_test::windows().len(), 1);
            w.end();
        }

        /// The click runs in the DPI awareness of the candidate window; a window made there would keep it for every tick the doorbell brings.
        #[test]
        fn doorbell_window_is_not_made_from_a_click_on_our_own_window() {
            use windows::Win32::UI::HiDpi::{AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext};
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().still_running();
            crate::bell::destroy();
            let click = poll::Frame::own_window();
            w.svc.poll_sync();
            assert!(bell_test::windows().is_empty() && w.svc.poll_timer_armed.get());
            drop(click);
            w.svc.poll_tick();
            let made = bell_test::window().expect("by the timer's next tick");
            // SAFETY: a window of this thread.
            assert!(unsafe { AreDpiAwarenessContextsEqual(GetWindowDpiAwarenessContext(made), GetThreadDpiAwarenessContext()) }.as_bool());
            w.end();
        }

        #[test]
        fn doorbell_window_survives_close_and_is_remade_after_destroy() {
            use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow, SendMessageW, WM_CLOSE};
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            let first = bell_test::window().unwrap();
            // SAFETY: a window of this thread.
            unsafe { SendMessageW(first, WM_CLOSE, None, None) };
            assert_eq!(bell_test::window(), Some(first));
            // SAFETY: as above; the App destroys it.
            unsafe { DestroyWindow(first) }.unwrap();
            assert!(bell_test::window().is_none() && bell_test::windows().is_empty(), "forgotten at once");
            w.svc.poll_sync();
            let second = bell_test::window().expect("made again while something is waited for");
            // SAFETY: as above.
            unsafe { DestroyWindow(second) }.unwrap();
            w.svc.deactivate().unwrap();
            // SAFETY: plain query.
            assert!(unsafe { !IsWindow(Some(second)).as_bool() } && bell_test::windows().is_empty());
            cand::destroy();
        }

        #[test]
        fn doorbell_forged_ncdestroy_makes_at_most_three_windows() {
            use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SendMessageW, WM_NCDESTROY};
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            for _ in 0..6 {
                if let Some(made) = bell_test::window() {
                    // SAFETY: a window of this thread; the message is the forged one.
                    unsafe { SendMessageW(made, WM_NCDESTROY, None, None) };
                }
                w.svc.poll_sync();
            }
            assert!(bell_test::windows().len() == 3 && bell_test::window().is_none());
            assert!(w.svc.poll_timer_armed.get(), "the timer goes on");
            for left in bell_test::windows() {
                // SAFETY: a window of this thread.
                let _ = unsafe { DestroyWindow(left) };
            }
            w.end();
            let w = Waiting::new();
            assert!(bell_test::window().is_some(), "the next activation starts anew");
            w.end();
        }

        /// The system gave the number of our window to a window of the App.
        #[test]
        fn doorbell_a_reused_handle_is_not_ours() {
            use windows::Win32::UI::WindowsAndMessaging::IsWindow;
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            crate::bell::destroy();
            let app = create_test_edit_hwnd(false);
            bell_test::remember(app.0);
            w.svc.poll_sync();
            assert!(bell_test::window().is_some_and(|made| made != app.0), "a window of another class is not taken for ours");
            crate::bell::destroy();
            bell_test::remember(app.0);
            w.end();
            // SAFETY: plain query.
            assert!(unsafe { IsWindow(Some(app.0)) }.as_bool(), "nor destroyed");
        }

        /// The number is now that of a doorbell window of another thread of the App: the right class, and still not ours.
        #[test]
        fn doorbell_a_window_of_another_thread_is_not_ours() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            crate::bell::destroy();
            let (tell, told) = std::sync::mpsc::channel();
            let (done, wait) = std::sync::mpsc::channel::<()>();
            let other = std::thread::spawn(move || {
                crate::bell::ensure();
                tell.send(bell_test::window().map(|w| w.0 as usize)).unwrap();
                let _ = wait.recv();
                crate::bell::destroy();
            });
            let theirs = HWND(told.recv().unwrap().expect("the other thread has a window") as *mut _);
            bell_test::remember(theirs);
            w.svc.poll_sync();
            let made = bell_test::window();
            drop(done);
            other.join().unwrap();
            assert!(made.is_some_and(|made| made != theirs), "this thread makes its own");
            assert_eq!(bell_test::windows().as_slice(), made.as_slice());
            w.end();
        }

        /// An App's hook runs inside `CreateWindowExW`.
        #[test]
        fn doorbell_window_creation_reentered_leaves_at_most_one() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for hook in [&bell_test::BEFORE, &bell_test::AFTER] {
                // Another tick.
                let w = Waiting::new();
                crate::bell::destroy();
                let svc = w.svc.clone();
                hook.set(Some(Rc::new(move || svc.poll_sync())));
                w.svc.poll_sync();
                assert_eq!((bell_test::windows().len(), bell_test::window().is_some()), (1, true));
                w.end();

                // The text service is deactivated.
                let w = Waiting::new();
                crate::bell::destroy();
                let svc = w.svc.clone();
                hook.set(Some(Rc::new(move || svc.deactivate().unwrap())));
                w.svc.poll_sync();
                assert!(bell_test::windows().is_empty() && !w.svc.poll_timer_armed.get());
                w.end();
            }
        }

        /// The hook deactivates, activates again and lets a key wait: the window made inside stays, the outer one goes.
        #[test]
        fn doorbell_creation_with_a_restart_inside_leaves_one_window() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for hook in [&bell_test::BEFORE, &bell_test::AFTER] {
                let w = Waiting::new();
                crate::bell::destroy();
                let (svc, inner) = (w.svc.clone(), Rc::new(Cell::new(None)));
                let made = inner.clone();
                hook.set(Some(Rc::new(move || {
                    svc.deactivate().unwrap();
                    svc.active.set(true);
                    svc.was_activated.set(true);
                    svc.poller.borrow_mut().key_answered(true, false, client::now_ms(), 1, |_, _, _| {});
                    svc.poll_sync();
                    made.set(bell_test::window());
                })));
                w.svc.poll_sync();
                assert!(inner.get().is_some() && bell_test::window() == inner.get());
                assert_eq!(bell_test::windows().as_slice(), inner.get().as_slice());
                w.end();
                assert!(bell_test::windows().is_empty());
            }
        }

        /// As above, but the window of the new activation cannot be made: the outer creation must not take that failure for its own mark.
        #[test]
        fn doorbell_creation_with_a_failed_restart_inside_leaves_no_window() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for hook in [&bell_test::BEFORE, &bell_test::AFTER] {
                let w = Waiting::new();
                crate::bell::destroy();
                let (svc, ran) = (w.svc.clone(), Rc::new(Cell::new(false)));
                let inside = ran.clone();
                hook.set(Some(Rc::new(move || {
                    svc.deactivate().unwrap();
                    svc.active.set(true);
                    svc.was_activated.set(true);
                    svc.poller.borrow_mut().key_answered(true, false, client::now_ms(), 1, |_, _, _| {});
                    bell_test::FAILS.set(bell_test::Fails::Pin);
                    svc.poll_sync();
                    bell_test::FAILS.set(bell_test::Fails::Nothing);
                    inside.set(svc.poll_timer_armed.get());
                })));
                w.svc.poll_sync();
                assert!(ran.get(), "the new activation waits, with the timer alone");
                assert_eq!((bell_test::windows().len(), bell_test::window()), (0, None));
                w.end();
            }
        }

        /// The hook ends this instance and lets another one of the same thread wait: its window and its timer are not touched.
        #[test]
        fn doorbell_creation_with_another_instance_inside_leaves_that_one_alone() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for hook in [&bell_test::BEFORE, &bell_test::AFTER] {
                let w = Waiting::new();
                crate::bell::destroy();
                let (old, new) = (w.svc.clone(), ComObject::new(TextService::new()));
                let next = new.clone();
                hook.set(Some(Rc::new(move || {
                    old.deactivate().unwrap();
                    next.active.set(true);
                    next.was_activated.set(true);
                    next.poller.borrow_mut().key_answered(true, false, client::now_ms(), 1, |_, _, _| {});
                    next.poll_sync();
                })));
                w.svc.poll_sync();
                assert_eq!((bell_test::windows().len(), bell_test::window().is_some()), (1, true));
                assert!(new.poll_timer_armed.get() && !w.svc.poll_timer_armed.get());
                let polls = POLLING.with_borrow(|slot| slot.as_ref().is_some_and(|(_, svc)| std::ptr::eq::<TextService_Impl>(&**svc, &*new)));
                assert!(polls, "the timer is the new instance's");
                new.deactivate().unwrap();
                assert!(bell_test::windows().is_empty() && POLLING.with_borrow(Option::is_none));
                w.end();
            }
        }

        /// Sent and not posted, by another thread: it would run in the middle of a call of the App.
        #[test]
        fn doorbell_a_message_that_was_sent_runs_nothing() {
            use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new();
            crate::bell::destroy();
            w.svc.poll_sync();
            let (to, message) = (bell_test::window().unwrap().0 as usize, bell_test::message());
            // SAFETY: a window of the test's thread, which takes messages until this thread is done.
            let sender = std::thread::spawn(move || unsafe { SendMessageW(HWND(to as *mut _), message, None, None) }.0);
            // The poll timer runs meanwhile; stopped, so that only the message could ask.
            w.svc.kill_poll_timer_for_test();
            pump_thread_timers_until(|| sender.is_finished(), 5_000);
            assert_eq!((sender.join().unwrap(), w.ctx_obj.async_write_requests.get()), (0, 0));
            assert_eq!(rung(&w, 0), 1, "posted, it does");
            w.end();
        }

        /// An instance that was deactivated while a key came in is still in `POLLING`; the key in flight on this thread belongs to the next one.
        #[test]
        fn doorbell_a_key_of_another_instance_is_not_waited_for() {
            let _timeouts = client::test_timeouts();
            let w = Waiting::with_keys(1);
            w.svc.active.set(false);
            w.svc.poll_tick();
            assert_eq!((client::keys_in_flight(), w.svc.poller.borrow().in_pending_key(), w.polls()), (1, false, 0));
            w.svc.active.set(true);
            w.end();
        }

        #[test]
        fn doorbell_without_a_message_makes_no_window() {
            no_window_when(bell_test::Fails::Message);
        }

        #[test]
        fn doorbell_no_window_without_the_pin() {
            no_window_when(bell_test::Fails::Pin);
        }

        fn no_window_when(fails: bell_test::Fails) {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            bell_test::FAILS.set(fails);
            let w = Waiting::new().has_result();
            assert!(bell_test::windows().is_empty() && w.svc.poll_timer_armed.get());
            w.svc.poll_tick();
            assert_eq!(w.svc.last_preedit.borrow().1, 2, "the timer brings the result");
            bell_test::FAILS.set(bell_test::Fails::Nothing);
            w.end();
        }

        #[test]
        fn doorbell_a_failed_creation_is_not_tried_again_until_the_next_activation() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            bell_test::FAILS.set(bell_test::Fails::Pin);
            let w = Waiting::new();
            bell_test::FAILS.set(bell_test::Fails::Nothing);
            w.svc.poll_sync();
            assert!(bell_test::windows().is_empty());
            w.end();
            let w = Waiting::new();
            assert_eq!(bell_test::windows().len(), 1);
            w.end();
        }

        /// The message to this thread's window, as the host posts it. Whether a tick ran shows in the requests for a session.
        fn rung(w: &Waiting, wparam: usize) -> u32 {
            let before = w.ctx_obj.async_write_requests.get();
            bell_test::ring(bell_test::window().unwrap(), wparam);
            w.ctx_obj.async_write_requests.get() - before
        }

        #[test]
        fn doorbell_message_runs_one_tick_only_when_free() {
            use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_NULL, WM_USER};
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().says(1, Waiting::changed(), true).says(2, shanjie_win_proto::PollResult::Running, true);
            assert_eq!(rung(&w, 0), 1);
            assert_eq!((w.row(), w.svc.last_preedit.borrow().1), ((false, false), 2), "asked, written and drawn in the one message");
            assert!(w.svc.poller.borrow().armed() && w.svc.poll_timer_armed.get(), "the timer goes on as before");
            assert_eq!(rung(&w, 0xDEAD), 1, "the parameters are not looked at");
            w.end();

            for frame in [poll::Frame::enter, poll::Frame::session, poll::Frame::own_window] {
                let w = Waiting::new();
                let _frame = frame();
                assert_eq!(rung(&w, 0), 0, "in the middle of something of ours");
                drop(_frame);
                w.end();
            }
            let w = Waiting::new();
            for other in [WM_NULL, WM_USER] {
                // SAFETY: a window of this thread.
                unsafe { SendMessageW(bell_test::window().unwrap(), other, None, None) };
            }
            assert_eq!(w.ctx_obj.async_write_requests.get(), 0, "another message");
            {
                let _held = w.svc.poller.borrow_mut();
                assert_eq!(w.svc.bell_rang(), poll::Ring::Busy, "the poller is in use");
            }
            w.svc.poll_ended();
            assert_eq!((w.svc.bell_rang(), rung(&w, 0)), (poll::Ring::NotArmed, 0), "nothing is waited for");
            w.end();
        }

        /// The ring came while the host was still at it: the 30 ms timer, the real one, asks again.
        #[test]
        fn doorbell_the_timer_asks_again_after_a_ring() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().still_running().says(2, Waiting::changed(), false);
            assert_eq!((rung(&w, 0), w.svc.last_preedit.borrow().1), (1, 0));
            pump_thread_timers_until(|| w.svc.last_preedit.borrow().1 == 2, 2_000);
            assert_eq!((w.ctx_obj.async_write_requests.get(), w.svc.last_preedit.borrow().1), (2, 2));
            w.end();
        }

        /// The gate remembers between two messages, and every thread has its own.
        #[test]
        fn doorbell_the_gate_belongs_to_the_thread() {
            let now = Instant::now();
            let ring = move || crate::bell::gate_ring(Some(true), 0, || false, now);
            assert_eq!([ring(), ring(), ring()], [poll::Ring::Run, poll::Ring::Run, poll::Ring::TooSoon]);
            assert_eq!(std::thread::spawn(ring).join().unwrap(), poll::Ring::Run);
        }

        /// A result may change the row a key or a click in the queue is about to choose from, or put one where the click is about to go.
        #[test]
        fn doorbell_waits_while_a_choice_is_queued() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            const KEY: u32 = 0x0001_0000;
            const CLICK: u32 = 0x0004_0000;
            #[derive(Debug, PartialEq)]
            enum Shown {
                Nothing,
                Passive,
                Open,
                Keypad,
            }
            let symbols = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat")).unwrap();
            keypad::set_test_categories(Some(shanjie_win_proto::symbols::SymbolMenu::parse(&symbols).unwrap().to_keypad_categories()));
            for (shown, queued, want) in [
                (Shown::Open, KEY, poll::Ring::Busy),
                (Shown::Open, CLICK, poll::Ring::Busy),
                (Shown::Open, 0, poll::Ring::Run),
                (Shown::Passive, CLICK, poll::Ring::Busy),
                (Shown::Passive, KEY, poll::Ring::Run),
                (Shown::Nothing, CLICK, poll::Ring::Busy),
                (Shown::Nothing, KEY, poll::Ring::Run),
                (Shown::Keypad, CLICK, poll::Ring::Busy),
                (Shown::Keypad, 0, poll::Ring::Run),
            ] {
                let w = Waiting::new();
                if shown == Shown::Passive {
                    let mut row = doorbell_show();
                    (row.selected, row.mode) = (None, crate::candlayout::Mode::HorizontalPred);
                    w.svc.present_cand(None, row, None, false);
                }
                if shown == Shown::Keypad {
                    assert!(keypad::show(Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }), HWND::default(), None));
                }
                assert_eq!(cand::is_passive_shown(), shown == Shown::Passive);
                w.svc.sel_open.set(shown == Shown::Open);
                TEST_QUEUE_STATUS.set(Some(queued));
                assert_eq!(w.svc.bell_rang(), want, "{shown:?}, queued {queued:#x}");
                TEST_QUEUE_STATUS.set(None);
                w.svc.sel_open.set(false);
                keypad::hide();
                w.end();
                // The gate is the thread's: the next case is not too soon after this one.
                std::thread::sleep(Duration::from_millis(12));
            }
            keypad::set_test_categories(None);
        }

        #[test]
        fn doorbell_between_a_timeout_and_the_wait_asks_nothing() {
            let _timeouts = client::test_timeouts();
            let w = Waiting::with_keys(1);
            assert!(!w.svc.poller.borrow().in_pending_key(), "the poller does not know of the key");
            assert_eq!((w.svc.bell_rang(), rung(&w, 0)), (poll::Ring::NotArmed, 0));
            w.svc.poller.borrow_mut().enter_pending_key(client::now_ms());
            assert_eq!(w.svc.bell_rang(), poll::Ring::NotArmed);
            w.end();
            // The wait for a late answer with nothing in flight any more: the timer ends it, a ring does not poll.
            let w = Waiting::new();
            w.svc.poller.borrow_mut().enter_pending_key(client::now_ms());
            assert_eq!((client::keys_in_flight(), w.svc.bell_rang()), (0, poll::Ring::NotArmed));
            w.end();
        }

        /// An App that runs its message loop inside `UpdateUIElement` or before `RequestEditSession` returns gets the bell there. The newer row must come after the
        /// outer one, not under it.
        #[test]
        fn doorbell_never_draws_under_an_outer_draw() {
            let _gdi = crate::GDI_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let w = Waiting::new().has_result();
            let mgr = w.mgr();
            let ui_gen = w.svc.presentation.borrow().generation();
            assert!(w.svc.schedule_poll_action(ui_gen, RowAction::Replace(Some(PopupShow::Cand(doorbell_show())))));
            let rings = Rc::new(RefCell::new(Vec::new()));
            let (svc, log) = (w.svc.clone(), rings.clone());
            *mgr.in_update.borrow_mut() = Some(Rc::new(move || log.borrow_mut().push(svc.bell_rang())));
            w.svc.flush_presentation();
            assert_eq!(*rings.borrow(), [poll::Ring::Busy], "the present timer's drawing is a layer too");
            assert_eq!((w.ctx_obj.async_write_requests.get(), w.svc.last_preedit.borrow().1), (0, 0));
            *mgr.in_update.borrow_mut() = None;
            // The result was not lost: the next tick brings it.
            w.svc.poll_tick();
            assert_eq!((w.svc.last_preedit.borrow().1, w.row().0), (2, false));
            w.end();

            let w = Waiting::new().still_running();
            rings.borrow_mut().clear();
            let (svc, log) = (w.svc.clone(), rings.clone());
            *w.ctx_obj.before_return.borrow_mut() = Some(Rc::new(move || log.borrow_mut().push(svc.bell_rang())));
            w.svc.poll_tick();
            assert_eq!(*rings.borrow(), [poll::Ring::Busy], "before `RequestEditSession` returns");
            w.end();
        }

        #[test]
        fn doorbell_second_thread_child() {
            if std::env::var_os("SHANJIE_TEST_DOORBELL_SECOND").is_none() {
                return;
            }
            // The first window of the process: `make` checks that the DLL was already marked as staying.
            assert!(!crate::bell::attempted());
            let w = Waiting::new();
            assert_eq!(bell_test::windows().len(), 1);
            assert!(bell_test::TOUCHED.get());
            let of_first = bell_test::window().unwrap().0 as usize;
            std::thread::spawn(move || {
                let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
                let svc = ComObject::new(TextService::new());
                svc.ActivateEx(Ref::from(&tm), 42, TF_TMAE_SECUREMODE).unwrap();
                assert!(svc.secure_mode.get());
                svc.poll_sync();
                edit_session_over();
                draw_rang();
                svc.Deactivate().unwrap();
                assert!(bell_test::window().is_none() && bell_test::windows().is_empty(), "no window on the thread in secure mode");
                assert!(!bell_test::TOUCHED.get(), "nor any state of one, though the other thread has set the flag of the process");
                // SAFETY: plain query.
                assert!(unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(of_first as *mut _))) }.as_bool(), "the other thread's is left alone");
            })
            .join()
            .unwrap();
            assert_eq!(crate::dll::DllCanUnloadNow(), windows::Win32::Foundation::S_FALSE);
            w.end();
        }

        #[test]
        fn doorbell_second_thread_in_secure_mode_makes_nothing() {
            let st = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tip::tests::win_tests::doorbell_second_thread_child", "--nocapture"])
                .env("SHANJIE_TEST_DOORBELL_SECOND", "1")
                .status()
                .unwrap();
            assert!(st.success(), "{st}");
        }

        #[test]
        fn doorbell_inactive_child() {
            let Some(probe) = std::env::var_os("SHANJIE_TEST_DOORBELL_INACTIVE") else { return };
            let svc = ComObject::new(TextService::new());
            let call = || {
                let _ = svc.guarded(|| Ok(()));
                let _ = svc.guarded::<()>(|| panic!("in a sink"));
                let _ = svc.guarded_key(|| Ok(false));
                let _ = svc.guarded_key(|| panic!("in a key"));
            };
            call();
            assert!(!poll::frames_touched(), "an instance that never was activated counts nothing");
            assert!(!crate::bell::attempted() && crate::dll::DllCanUnloadNow() == windows::Win32::Foundation::S_FALSE, "only the live object keeps the DLL");
            if probe == "active" {
                svc.active.set(true);
            } else {
                svc.was_activated.set(true);
            }
            call();
            assert!(poll::frames_touched() && poll::frames() == 0, "either flag makes it count");
        }

        #[test]
        fn doorbell_inactive_instance_counts_nothing() {
            for probe in ["active", "was_activated"] {
                let st = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "tip::tests::win_tests::doorbell_inactive_child", "--nocapture"])
                    .env("SHANJIE_TEST_DOORBELL_INACTIVE", probe)
                    .status()
                    .unwrap();
                assert!(st.success(), "{probe}: {st}");
            }
        }

        #[test]
        fn uiless_suppresses_d2d_popups_and_recovers_on_draw_d2d() {
            use windows::Win32::UI::TextServices::{IEnumTfUIElements, ITfUIElement, ITfUIElementMgr_Impl};

            #[implement(ITfUIElementMgr)]
            struct SwitchableUiMgr {
                host_draws: Cell<bool>,
                next_id: Cell<u32>,
                update_calls: Cell<u32>,
                end_calls: Cell<u32>,
            }
            impl ITfUIElementMgr_Impl for SwitchableUiMgr_Impl {
                fn BeginUIElement(&self, _p: Ref<'_, ITfUIElement>, pbshow: *mut BOOL, pid: *mut u32) -> Result<()> {
                    let id = self.next_id.get();
                    self.next_id.set(id + 1);
                    // SAFETY: valid test out pointers.
                    unsafe {
                        *pbshow = BOOL::from(!self.host_draws.get());
                        *pid = id;
                    }
                    Ok(())
                }
                fn UpdateUIElement(&self, _id: u32) -> Result<()> {
                    self.update_calls.set(self.update_calls.get() + 1);
                    Ok(())
                }
                fn EndUIElement(&self, _id: u32) -> Result<()> {
                    self.end_calls.set(self.end_calls.get() + 1);
                    Ok(())
                }
                fn GetUIElement(&self, _id: u32) -> Result<ITfUIElement> {
                    Err(Error::from(E_NOTIMPL))
                }
                fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
                    Err(Error::from(E_NOTIMPL))
                }
            }

            let _lock = crate::GDI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            cand::destroy();
            modehint::destroy();

            let rect = RECT { left: 100, top: 100, right: 160, bottom: 124 };
            let make_cand = |selected: Option<usize>| cand::Show {
                rect: Some(rect),
                owner: HWND::default(),
                doc_mgr: None,
                items: vec![vec![0x4F60], vec![0x597D]],
                selected,
                mode: if selected.is_some() {
                    crate::candlayout::Mode::VerticalCand
                } else {
                    crate::candlayout::Mode::HorizontalPred
                },
                columns: 0,
                keys: 0,
                candidate_first: 0,
                candidate_total: 2,
                key_scheme: 1,
                candidate_size: 0,
                show_settings: false,
                t_out: 0,
                needs_layout_retry: false,
                anchor_span: None,
            };

            let mgr_obj = ComObject::new(SwitchableUiMgr {
                host_draws: Cell::new(true),
                next_id: Cell::new(1),
                update_calls: Cell::new(0),
                end_calls: Cell::new(0),
            });
            let mgr: ITfUIElementMgr = mgr_obj.to_interface();

            // 1. Thread activated with TF_TMAE_UIELEMENTENABLEDONLY: suppresses modehint, show_hint,
            //    passive prediction rows, and DrawD2D fallback, while still serving HostDraws via UIElement.
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            svc.uiless_thread.set(true);

            let make_hint = || modehint::HintTarget { rect, owner: HWND::default() };
            svc.show_mode_hint(make_hint(), false);
            svc.show_full_width_hint(make_hint(), true);
            svc.show_simplified_hint(make_hint(), true);
            assert!(modehint::window_for_test().is_none(), "UILess thread must not create modehint window");

            svc.apply_row_action(RowAction::Replace(Some(PopupShow::Hint(cand::HintShow {
                hint: Hint::EnglishBreak,
                rect,
                owner: HWND::default(),
                t_out: 0,
                candidate_size: 0,
            }))));
            assert!(cand::window_for_test().is_none(), "UILess thread must not create hint popup window");

            let passive_res = svc.present_cand(Some(&mgr), make_cand(None), None, false);
            assert!(!passive_res.visible);
            assert!(cand::window_for_test().is_none(), "UILess thread must suppress passive prediction D2D popup");

            let host_res = svc.present_cand(Some(&mgr), make_cand(Some(0)), None, false);
            assert!(host_res.visible);
            assert_eq!(host_res.ui_decision, Some(uielem::Decision::HostDraws));
            assert!(svc.host_draws_ui.get());
            assert_eq!(mgr_obj.update_calls.get(), 1, "initial UpdateUIElement fired for HostDraws");
            assert!(cand::window_for_test().is_none(), "HostDraws must not create D2D popup window");
            cand::hide();

            // DrawD2D fallback under TF_TMAE_UIELEMENTENABLEDONLY is suppressed cleanly without leaking active UIElement.
            mgr_obj.host_draws.set(false);
            let fallback_res = svc.present_cand(Some(&mgr), make_cand(Some(0)), None, false);
            assert!(!fallback_res.visible, "TF_TMAE_UIELEMENTENABLEDONLY suppresses DrawD2D fallback");
            assert!(!uielem::has_active(), "suppressed DrawD2D fallback must end UIElement cleanly");
            assert!(cand::window_for_test().is_none());

            // 2. Regular thread (uiless_thread == false) where a UILess sink previously set host_draws_ui = true:
            //    passive prediction & modehint stay suppressed while host_draws_ui == true, then a later
            //    BeginUIElement returning bshow == TRUE (DrawD2D) clears host_draws_ui and restores normal D2D.
            svc.uiless_thread.set(false);
            mgr_obj.host_draws.set(true);
            let host_res2 = svc.present_cand(Some(&mgr), make_cand(Some(0)), None, false);
            assert!(host_res2.visible && svc.host_draws_ui.get());
            svc.show_mode_hint(make_hint(), true);
            assert!(modehint::window_for_test().is_none(), "active HostDraws session suppresses modehint popup");
            let passive_res2 = svc.present_cand(Some(&mgr), make_cand(None), None, false);
            assert!(!passive_res2.visible && cand::window_for_test().is_none(), "active HostDraws session suppresses passive D2D");

            mgr_obj.host_draws.set(false);
            let recovered_res = svc.present_cand(Some(&mgr), make_cand(Some(0)), None, false);
            assert!(recovered_res.visible, "live ITfUIElementMgr returning bshow == TRUE restores D2D drawing");
            assert!(!svc.host_draws_ui.get(), "DrawD2D decision clears host_draws_ui");
            assert!(cand::is_shown());

            svc.deactivate().unwrap();
            assert!(!svc.uiless_thread.get() && !svc.host_draws_ui.get());

            // 3. Re-entrant Deactivate inside UpdateUIElement must NOT resurrect `host_draws_ui` or retain `cand_suspend`.
            #[implement(ITfUIElementMgr)]
            struct DeactivatingUiMgr {
                svc: ComObject<TextService>,
            }
            impl ITfUIElementMgr_Impl for DeactivatingUiMgr_Impl {
                fn BeginUIElement(
                    &self,
                    _pelement: Ref<'_, ITfUIElement>,
                    pbshow: *mut BOOL,
                    pdwuielementid: *mut u32,
                ) -> Result<()> {
                    // SAFETY: valid test out pointers.
                    unsafe {
                        *pbshow = BOOL::from(false);
                        *pdwuielementid = 77;
                    }
                    Ok(())
                }
                fn UpdateUIElement(&self, _dwuielementid: u32) -> Result<()> {
                    let _ = self.svc.deactivate();
                    Ok(())
                }
                fn EndUIElement(&self, _dwuielementid: u32) -> Result<()> {
                    Ok(())
                }
                fn GetUIElement(&self, _dwuielementid: u32) -> Result<ITfUIElement> {
                    Err(Error::from(E_NOTIMPL))
                }
                fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
                    Err(Error::from(E_NOTIMPL))
                }
            }

            let svc_re = ComObject::new(TextService::new());
            svc_re.active.set(true);
            svc_re.was_activated.set(true);
            let deact_mgr: ITfUIElementMgr = ComObject::new(DeactivatingUiMgr { svc: svc_re.clone() }).to_interface();
            let re_res = svc_re.present_cand(Some(&deact_mgr), make_cand(Some(0)), None, true);
            assert!(!re_res.visible, "re-entrant Deactivate inside UpdateUIElement must not report visible");
            assert!(re_res.stale, "re-entrant Deactivate must set PresentResult::stale");
            assert!(re_res.retained.is_none(), "re-entrant Deactivate must not return retained Show");
            assert!(re_res.ui_decision.is_none(), "re-entrant Deactivate must return ui_decision == None (Stale)");
            assert!(!svc_re.active.get() && !svc_re.host_draws_ui.get(), "host_draws_ui must stay false after re-entrant Deactivate");
            assert!(!svc_re.is_suspended_cand());

            // 4. UILess / HostDraws popup suppression gates `is_keypad_hotkey_eligible` & `handle_keypad_hotkey_down`
            //    on a real mock `ITfContext` so `Ctrl+Alt+,` never spawns a topmost D2D keypad popup.
            #[implement(ITfContext)]
            struct SuppressTestCtx;
            impl ITfContext_Impl for SuppressTestCtx_Impl {
                fn RequestEditSession(&self, _tid: u32, _pes: Ref<'_, ITfEditSession>, _dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS) -> Result<HRESULT> { Err(Error::from(E_NOTIMPL)) }
                fn InWriteSession(&self, _tid: u32) -> Result<BOOL> { Err(Error::from(E_NOTIMPL)) }
                fn GetSelection(&self, _ec: u32, _ulindex: u32, _ulcount: u32, _pselection: *mut TF_SELECTION, _pcfetched: *mut u32) -> Result<()> { Err(Error::from(E_NOTIMPL)) }
                fn SetSelection(&self, _ec: u32, _ulcount: u32, _pselection: *const TF_SELECTION) -> Result<()> { Err(Error::from(E_NOTIMPL)) }
                fn GetStart(&self, _ec: u32) -> Result<ITfRange> { Err(Error::from(E_NOTIMPL)) }
                fn GetEnd(&self, _ec: u32) -> Result<ITfRange> { Err(Error::from(E_NOTIMPL)) }
                fn GetActiveView(&self) -> Result<ITfContextView> { Err(Error::from(E_NOTIMPL)) }
                fn EnumViews(&self) -> Result<IEnumTfContextViews> { Err(Error::from(E_NOTIMPL)) }
                fn GetStatus(&self) -> Result<TS_STATUS> { Err(Error::from(E_NOTIMPL)) }
                fn GetProperty(&self, _guidprop: *const GUID) -> Result<ITfProperty> { Err(Error::from(E_NOTIMPL)) }
                fn GetAppProperty(&self, _guidprop: *const GUID) -> Result<ITfReadOnlyProperty> { Err(Error::from(E_NOTIMPL)) }
                fn TrackProperties(&self, _prgprop: *const *const GUID, _cprop: u32, _prgappprop: *const *const GUID, _cappprop: u32) -> Result<ITfReadOnlyProperty> { Err(Error::from(E_NOTIMPL)) }
                fn EnumProperties(&self) -> Result<IEnumTfProperties> { Err(Error::from(E_NOTIMPL)) }
                fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn CreateRangeBackup(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<ITfRangeBackup> { Err(Error::from(E_NOTIMPL)) }
            }
            let kp_ctx: ITfContext = ComObject::new(SuppressTestCtx).to_interface();
            let svc_kp = ComObject::new(TextService::new());
            svc_kp.active.set(true);
            svc_kp.was_activated.set(true);
            svc_kp.uiless_thread.set(true);
            assert!(svc_kp.suppresses_d2d_popups());
            assert!(!svc_kp.is_keypad_hotkey_eligible(&kp_ctx, true, false));
            assert!(!svc_kp.handle_keypad_hotkey_down(&kp_ctx, false).unwrap());
            assert!(keypad::window_for_test().is_none());
            svc_kp.uiless_thread.set(false);
            svc_kp.host_draws_ui.set(true);
            assert!(svc_kp.suppresses_d2d_popups());
            assert!(!svc_kp.is_keypad_hotkey_eligible(&kp_ctx, true, false));
            assert!(!svc_kp.handle_keypad_hotkey_down(&kp_ctx, false).unwrap());
            assert!(keypad::window_for_test().is_none());

            // 5. End-to-end teardown guard regression tests (`tip.rs:4231` SEC-SM-01 and `tip.rs:5293`
            //    `RealCloseKeypadPort::has_comp_and_sel_open`): a mock `ITfThreadMgr + ITfUIElementMgr`
            //    triggers a synchronous nested `uielem::update_or_begin()` on the exact same manager inside
            //    `UpdateUIElement`, forcing `PresentResult { visible: false, stale: true }` while
            //    `still_valid` remains `true`. Both teardown guards MUST preserve live modal/composition
            //    state on `stale == true`, and MUST tear down on genuine non-stale failures (`stale == false`).
            #[implement(ITfThreadMgr, ITfUIElementMgr)]
            struct ReenterSameUiThreadMgr {
                host_draws: Cell<bool>,
                reenter: Cell<bool>,
                reenter_on_end: Cell<bool>,
                next_id: Cell<u32>,
            }
            impl ITfThreadMgr_Impl for ReenterSameUiThreadMgr_Impl {
                fn Activate(&self) -> Result<u32> { Err(Error::from(E_NOTIMPL)) }
                fn Deactivate(&self) -> Result<()> { Ok(()) }
                fn CreateDocumentMgr(&self) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn EnumDocumentMgrs(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfDocumentMgrs> { Err(Error::from(E_NOTIMPL)) }
                fn GetFocus(&self) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn SetFocus(&self, _pdimfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> { Ok(()) }
                fn AssociateFocus(&self, _hwnd: HWND, _pdimnew: Ref<'_, ITfDocumentMgr>) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn IsThreadFocus(&self) -> Result<BOOL> { Ok(TRUE) }
                fn GetFunctionProvider(&self, _clsid: *const GUID) -> Result<ITfFunctionProvider> { Err(Error::from(E_NOTIMPL)) }
                fn EnumFunctionProviders(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfFunctionProviders> { Err(Error::from(E_NOTIMPL)) }
                fn GetGlobalCompartment(&self) -> Result<ITfCompartmentMgr> { Err(Error::from(E_NOTIMPL)) }
            }
            impl ITfUIElementMgr_Impl for ReenterSameUiThreadMgr_Impl {
                fn BeginUIElement(
                    &self,
                    _pelement: Ref<'_, ITfUIElement>,
                    pbshow: *mut BOOL,
                    pdwuielementid: *mut u32,
                ) -> Result<()> {
                    let id = self.next_id.get();
                    self.next_id.set(id + 1);
                    // SAFETY: valid test out pointers.
                    unsafe {
                        *pbshow = BOOL::from(!self.host_draws.get());
                        *pdwuielementid = id;
                    }
                    Ok(())
                }
                fn UpdateUIElement(&self, _dwuielementid: u32) -> Result<()> {
                    if self.reenter.replace(false) {
                        let me: ITfUIElementMgr = self.to_interface();
                        let inner_items = vec!["新版".encode_utf16().collect()];
                        let d = uielem::update_or_begin(Some(&me), &inner_items, 0, 0, None);
                        assert_eq!(d, uielem::Decision::HostDraws, "inner same-mgr update must succeed");
                    }
                    Ok(())
                }
                fn EndUIElement(&self, _dwuielementid: u32) -> Result<()> {
                    if self.reenter_on_end.replace(false) {
                        let me: ITfUIElementMgr = self.to_interface();
                        let inner_items = vec!["重入B".encode_utf16().collect()];
                        let d = uielem::update_or_begin(Some(&me), &inner_items, 0, 0, None);
                        assert_eq!(d, uielem::Decision::HostDraws, "inner EndUIElement candidate B must succeed");
                    }
                    Ok(())
                }
                fn GetUIElement(&self, _dwuielementid: u32) -> Result<ITfUIElement> {
                    Err(Error::from(E_NOTIMPL))
                }
                fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
                    Err(Error::from(E_NOTIMPL))
                }
            }

            TEST_KEYBOARD_ELSEWHERE.with(|c| c.set(false));
            let s5_dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let s5_ctx: ITfContext = ComObject::new(MockContext::new(s5_dim)).to_interface();
            let s5_tm_obj = ComObject::new(ReenterSameUiThreadMgr {
                host_draws: Cell::new(true),
                reenter: Cell::new(false),
                reenter_on_end: Cell::new(false),
                next_id: Cell::new(1),
            });
            let s5_tm: ITfThreadMgr = s5_tm_obj.to_interface();
            let svc_s5 = ComObject::new(TextService::new());
            svc_s5.active.set(true);
            svc_s5.was_activated.set(true);
            *svc_s5.thread_mgr.borrow_mut() = Some(s5_tm);

            // 5a. `apply_row_action` SEC-SM-01 stale guard (`comp.is_none() && sel_open`):
            //     prime active UIElement on `s5_tm`, then trigger stale same-manager re-entrancy.
            svc_s5.set_sel_state(true, Some(&s5_ctx));
            svc_s5.page_keys_open.set(true);
            svc_s5.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(make_cand(Some(0))))));
            assert!(svc_s5.sel_open.get() && svc_s5.sel_ctx.borrow().is_some() && svc_s5.page_keys_open.get());
            assert!(uielem::has_active());

            s5_tm_obj.reenter.set(true);
            svc_s5.apply_row_action(RowAction::Replace(Some(PopupShow::Cand(make_cand(Some(0))))));
            assert!(!s5_tm_obj.reenter.get(), "UpdateUIElement re-entrancy must have fired");
            assert!(svc_s5.sel_open.get(), "stale S0 present_cand must NOT clear sel_open");
            assert!(svc_s5.sel_ctx.borrow().is_some(), "stale S0 present_cand must NOT clear sel_ctx");
            assert!(svc_s5.page_keys_open.get(), "stale S0 present_cand must NOT clear page_keys_open");
            assert!(uielem::has_active(), "newer inner UIElement must remain active");

            // 5b. `close_keypad_and_maybe_resume_cand` (`RealCloseKeypadPort::has_comp_and_sel_open`):
            //     with live `comp` + `sel_open` + suspended candidate, stale re-entrancy skips `end_own_composition()`,
            //     whereas a genuine non-stale presentation failure (`stale == false`, `rect == None`, `DrawD2D`) tears down.
            let s5_range: ITfRange = ComObject::new(MockRange { ctx: s5_ctx.clone() }).to_interface();
            let s5_comp: ITfComposition = ComObject::new(MockComposition { range: s5_range }).to_interface();
            *svc_s5.comp.borrow_mut() = Some(Comp::new(s5_comp, s5_ctx.clone()));
            svc_s5.set_sel_state(true, Some(&s5_ctx));
            svc_s5.set_cand_suspend(CandSuspendState::Suspended(make_cand(Some(0))));

            s5_tm_obj.reenter.set(true);
            svc_s5.close_keypad_and_maybe_resume_cand(true, Some(&s5_ctx));
            assert!(!s5_tm_obj.reenter.get(), "UpdateUIElement re-entrancy must have fired during keypad resume");
            assert!(svc_s5.comp.borrow().is_some(), "stale keypad resume must NOT call end_own_composition()");
            assert!(svc_s5.sel_open.get(), "stale keypad resume must preserve sel_open");
            assert!(uielem::has_active(), "newer inner UIElement must remain active after stale keypad resume");

            // Negative control: genuine non-stale failure (`host_draws = false` + `rect = None` => `visible = false, stale = false`)
            // MUST still trigger `end_own_composition()` and tear down `comp` + `sel_open`.
            uielem::end_active();
            s5_tm_obj.host_draws.set(false);
            let mut no_rect = make_cand(Some(0));
            no_rect.rect = None;
            svc_s5.set_cand_suspend(CandSuspendState::Suspended(no_rect));
            svc_s5.close_keypad_and_maybe_resume_cand(true, Some(&s5_ctx));
            assert!(svc_s5.comp.borrow().is_none(), "genuine non-stale keypad resume failure must tear down comp");
            assert!(!svc_s5.sel_open.get(), "genuine non-stale keypad resume failure must clear sel_open");

            // 5c. Passive suppressed path (`selected == None`, `suppress_passive_d2d == true`):
            //     only calls `end_active_clean()` once, and if `EndUIElement` synchronously installs
            //     candidate B, returns `stale == true` without double-ending or hiding B.
            s5_tm_obj.host_draws.set(true);
            let s5_ui_mgr: ITfUIElementMgr = s5_tm_obj.to_interface();
            let primed = svc_s5.present_cand(Some(&s5_ui_mgr), make_cand(Some(0)), None, false);
            assert!(primed.visible && svc_s5.host_draws_ui.get() && uielem::has_active());
            s5_tm_obj.reenter_on_end.set(true);
            let passive_re = svc_s5.present_cand(Some(&s5_ui_mgr), make_cand(None), None, false);
            assert!(!s5_tm_obj.reenter_on_end.get(), "EndUIElement re-entrancy must have fired");
            assert!(passive_re.stale, "re-entrant EndUIElement on passive path must return PresentResult::stale");
            assert!(!passive_re.visible && passive_re.ui_decision.is_none());
            assert!(uielem::has_active(), "candidate B installed inside EndUIElement must remain active");

            svc_s5.deactivate().unwrap();
            uielem::end_active();
            keypad::destroy();
            cand::destroy();
            modehint::destroy();
        }

        // ---- S5-SECURE (F1–F5 & Rev 3.1 seam fixes (a)–(d)) ----

        fn assert_nothing_attempted(stage: &str) {
            assert!(!crate::bell::attempted(), "{stage}: bell::attempted() must be false");
            assert!(!poll::frames_touched(), "{stage}: no layer may be counted");
            assert!(!client::attempted(), "{stage}: client::attempted() must be false");
            assert!(!cand::attempted(), "{stage}: cand::attempted() must be false");
            assert!(!keypad::attempted(), "{stage}: keypad::attempted() must be false");
            assert!(!uielem::attempted(), "{stage}: uielem::attempted() must be false");
            assert!(!modehint::attempted(), "{stage}: modehint::attempted() must be false");
            assert!(!langbar::attempted(), "{stage}: langbar::attempted() must be false");
            assert!(!crate::tip::attempted(), "{stage}: tip::attempted() must be false");
        }

        #[test]
        fn secure_mode_deactivate_child() {
            if std::env::var_os("SHANJIE_TEST_SECURE_DEACT_CHILD").is_none() {
                return;
            }
            use windows::Win32::Foundation::S_OK;
            assert_nothing_attempted("initial");
            assert_eq!(crate::dll::DllCanUnloadNow(), S_OK);
            {
                let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
                let svc = ComObject::new(TextService::new());
                svc.ActivateEx(Ref::from(&tm), 42, TF_TMAE_SECUREMODE | TF_TMAE_UIELEMENTENABLEDONLY).unwrap();
                assert!(!svc.active.get(), "secure mode must keep active == false");
                assert!(!svc.was_activated.get(), "secure mode must keep was_activated == false");
                assert!(svc.secure_mode.get(), "secure mode must set secure_mode == true");
                assert!(!svc.uiless_thread.get(), "secure mode must clear uiless_thread");
                assert!(!svc.host_draws_ui.get(), "secure mode must clear host_draws_ui");
                svc.Deactivate().unwrap();
                assert!(!svc.active.get() && !svc.was_activated.get() && !svc.secure_mode.get());
                assert!(!svc.uiless_thread.get() && !svc.host_draws_ui.get());
                assert_eq!(svc.tid.get(), 0);
                assert!(svc.thread_mgr.borrow().is_none());
            }
            assert_nothing_attempted("after ActivateEx(SECUREMODE) -> Deactivate -> Drop");
            assert_eq!(crate::dll::DllCanUnloadNow(), S_OK, "DllCanUnloadNow must be S_OK after Secure Mode teardown");
        }

        #[test]
        fn secure_mode_antivacuity_child() {
            let Some(probe) = std::env::var_os("SHANJIE_TEST_SECURE_ANTIVAC") else {
                return;
            };
            use windows::Win32::Foundation::{S_FALSE, S_OK};
            assert_nothing_attempted("anti-vacuity initial");
            assert_eq!(crate::dll::DllCanUnloadNow(), S_OK);
            match probe.to_string_lossy().as_ref() {
                "client" => {
                    let _ = client::has_pending_key();
                    assert!(client::attempted(), "client::has_pending_key must latch client::attempted()");
                }
                "keypad" => {
                    let _ = keypad::is_open();
                    assert!(keypad::attempted(), "keypad::is_open must latch keypad::attempted()");
                }
                "cand" => {
                    cand::destroy();
                    assert!(cand::attempted(), "cand::destroy must latch cand::attempted()");
                }
                "uielem" => {
                    uielem::end_active();
                    assert!(uielem::attempted(), "uielem::end_active must latch uielem::attempted()");
                }
                "bell" => {
                    crate::bell::ensure();
                    assert!(crate::bell::attempted(), "bell::ensure must latch bell::attempted()");
                }
                other => panic!("unknown anti-vacuity probe: {other}"),
            }
            assert_eq!(crate::dll::DllCanUnloadNow(), S_FALSE, "DllCanUnloadNow must flip to S_FALSE once any TLS latch flips");
        }

        /// S5-SECURE F1: child-process verified zero-TLS `ActivateEx(TF_TMAE_SECUREMODE)` -> `Deactivate()` -> `Drop`
        /// leaving all 8 `attempted()` latches `false` and `DllCanUnloadNow() == S_OK`, paired with non-vacuity probes.
        #[test]
        fn secure_mode_deactivate_leaves_all_attempted_false_and_unloadable() {
            let exe = std::env::current_exe().expect("current_exe");
            let st = std::process::Command::new(&exe)
                .args(["--exact", "tip::tests::win_tests::secure_mode_deactivate_child", "--nocapture"])
                .env("SHANJIE_TEST_SECURE_DEACT_CHILD", "1")
                .status()
                .expect("spawn secure_mode_deactivate_child");
            assert!(st.success(), "secure_mode_deactivate_child failed with {st}");

            for probe in ["client", "keypad", "cand", "uielem", "bell"] {
                let st = std::process::Command::new(&exe)
                    .args(["--exact", "tip::tests::win_tests::secure_mode_antivacuity_child", "--nocapture"])
                    .env("SHANJIE_TEST_SECURE_ANTIVAC", probe)
                    .status()
                    .expect("spawn secure_mode_antivacuity_child");
                assert!(st.success(), "secure_mode_antivacuity_child ({probe}) failed with {st}");
            }
        }

        #[test]
        fn inactive_sinks_child() {
            if std::env::var_os("SHANJIE_TEST_INACTIVE_SINKS_CHILD").is_none() {
                return;
            }
            use windows::Win32::Foundation::{E_FAIL, S_OK};
            assert_nothing_attempted("inactive_sinks initial");
            {
                let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
                let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                let ctx: ITfContext = ComObject::new(MockContext::new(dim.clone())).to_interface();
                let svc = ComObject::new(TextService::new());
                svc.ActivateEx(Ref::from(&tm), 7, TF_TMAE_SECUREMODE).unwrap();

                // Exercise ALL 10 F5 / Seam fix (d) inactive sinks (plus OnChange) on the inactive instance.
                assert_eq!(svc.OnTestKeyDown(Ref::from(&ctx), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnTestKeyDown(Ref::from(&ctx), WPARAM(0x10), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnTestKeyDown(Ref::from(&ctx), WPARAM(keys::VK_OEM_COMMA as usize), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnKeyDown(Ref::from(&ctx), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnKeyDown(Ref::from(&ctx), WPARAM(0x10), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnTestKeyUp(Ref::from(&ctx), WPARAM(0x10), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnKeyUp(Ref::from(&ctx), WPARAM(0x10), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnPreservedKey(Ref::from(&ctx), &GUID_PRESERVEDKEY_KEYPAD).unwrap(), FALSE);
                assert_eq!(svc.OnPreservedKey(Ref::from(&ctx), &GUID_PRESERVEDKEY_KEYPAD_UP).unwrap(), FALSE);
                assert_eq!(svc.OnPreservedKey(Ref::from(&ctx), &GUID_PRESERVEDKEY_SIMPLIFIED).unwrap(), FALSE);
                assert_eq!(svc.OnPreservedKey(Ref::from(&ctx), &GUID_PRESERVEDKEY_SIMPLIFIED_UP).unwrap(), FALSE);
                <TextService_Impl as ITfKeyEventSink_Impl>::OnSetFocus(&svc, TRUE).unwrap();
                <TextService_Impl as ITfThreadMgrEventSink_Impl>::OnSetFocus(&svc, Ref::from(&dim), Ref::default()).unwrap();
                <TextService_Impl as ITfThreadMgrEventSink_Impl>::OnSetFocus(&svc, Ref::default(), Ref::from(&dim)).unwrap();
                svc.OnUninitDocumentMgr(Ref::from(&dim)).unwrap();
                svc.OnPopContext(Ref::from(&ctx)).unwrap();
                svc.OnSetThreadFocus().unwrap();
                svc.OnKillThreadFocus().unwrap();
                svc.OnChange(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE).unwrap();

                // F1 panic-cleanup guard: a caught panic inside guarded() / guarded_key() while !was_activated
                // must NOT touch any TLS slot or flip any attempted() latch.
                let err = svc.guarded(|| -> Result<()> { panic!("s5_f1_guarded_probe") }).unwrap_err();
                assert_eq!(err.code(), E_FAIL);
                assert_eq!(svc.guarded_key(|| -> Result<bool> { panic!("s5_f1_guarded_key_probe") }).unwrap(), FALSE);

                svc.Deactivate().unwrap();
            }
            assert_nothing_attempted("after all inactive sinks + caught panic + Deactivate");
            assert_eq!(crate::dll::DllCanUnloadNow(), S_OK);
        }

        /// S5-SECURE F5 & Seam fix (d): invoking all inactive COM sinks on a secure-mode / inactive instance
        /// touches zero TLS slots and preserves `DllCanUnloadNow() == S_OK`.
        #[test]
        fn inactive_sinks_do_not_touch_tls() {
            let exe = std::env::current_exe().expect("current_exe");
            let st = std::process::Command::new(&exe)
                .args(["--exact", "tip::tests::win_tests::inactive_sinks_child", "--nocapture"])
                .env("SHANJIE_TEST_INACTIVE_SINKS_CHILD", "1")
                .status()
                .expect("spawn inactive_sinks_child");
            assert!(st.success(), "inactive_sinks_child failed with {st}");
        }

        /// S5-SECURE Seam fixes (a), (b), (c):
        /// - (a) normal `deactivate()` resets `was_activated` and `secure_mode` to `false`;
        /// - (b) F1 minimal `deactivate()` releases `thread_mgr` cleanly and catches pure-Rust panics inside `guard::run`;
        /// - (c) blocked `activate()` on an already-`was_activated` instance performs full teardown FIRST so sinks/state never leak.
        #[test]
        fn normal_deactivate_resets_was_activated_and_reactivate_blocked_tears_down() {
            use windows::Win32::Foundation::E_FAIL;
            // (a) Normal deactivate resets was_activated & secure_mode.
            let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
            let ctx_obj = ComObject::new(MockContext::new(dim.clone()));
            let ctx: ITfContext = ctx_obj.to_interface();
            let tm1: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
            let svc = ComObject::new(TextService::new());
            svc.active.set(true);
            svc.was_activated.set(true);
            svc.uiless_thread.set(true);
            svc.host_draws_ui.set(true);
            svc.tid.set(11);
            *svc.thread_mgr.borrow_mut() = Some(tm1.clone());
            svc.seen_dims.borrow_mut().push(dim.clone());
            svc.deactivate().unwrap();
            assert!(!svc.active.get() && !svc.was_activated.get() && !svc.secure_mode.get());
            assert!(!svc.uiless_thread.get() && !svc.host_draws_ui.get());
            assert_eq!(svc.tid.get(), 0);
            assert!(svc.seen_dims.borrow().is_empty() && svc.thread_mgr.borrow().is_none());

            // (b) Minimal F1 deactivate drops `thread_mgr`, clears all flags, and catches pure-Rust panics inside `guard::run`
            //     (never panicking inside a COM `Drop`/`extern "system"` Release, which aborts on unwind).
            #[implement(ITfThreadMgr)]
            struct TrackedDropThreadMgr {
                dropped: Rc<Cell<bool>>,
            }
            impl Drop for TrackedDropThreadMgr {
                fn drop(&mut self) {
                    self.dropped.set(true);
                }
            }
            impl ITfThreadMgr_Impl for TrackedDropThreadMgr_Impl {
                fn Activate(&self) -> Result<u32> { Err(Error::from(E_NOTIMPL)) }
                fn Deactivate(&self) -> Result<()> { Ok(()) }
                fn CreateDocumentMgr(&self) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn EnumDocumentMgrs(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfDocumentMgrs> { Err(Error::from(E_NOTIMPL)) }
                fn GetFocus(&self) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn SetFocus(&self, _pdimfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> { Ok(()) }
                fn AssociateFocus(&self, _hwnd: HWND, _pdimnew: Ref<'_, ITfDocumentMgr>) -> Result<ITfDocumentMgr> { Err(Error::from(E_NOTIMPL)) }
                fn IsThreadFocus(&self) -> Result<BOOL> { Ok(TRUE) }
                fn GetFunctionProvider(&self, _clsid: *const GUID) -> Result<ITfFunctionProvider> { Err(Error::from(E_NOTIMPL)) }
                fn EnumFunctionProviders(&self) -> Result<windows::Win32::UI::TextServices::IEnumTfFunctionProviders> { Err(Error::from(E_NOTIMPL)) }
                fn GetGlobalCompartment(&self) -> Result<ITfCompartmentMgr> { Err(Error::from(E_NOTIMPL)) }
            }
            // (b1) Clean F1 minimal deactivate drops the tracked `ITfThreadMgr` and clears all state.
            let dropped_clean = Rc::new(Cell::new(false));
            let clean_svc = ComObject::new(TextService::new());
            let clean_tm: ITfThreadMgr = ComObject::new(TrackedDropThreadMgr { dropped: dropped_clean.clone() }).to_interface();
            clean_svc.ActivateEx(Ref::from(&clean_tm), 55, TF_TMAE_SECUREMODE).unwrap();
            drop(clean_tm); // last ref now lives inside `clean_svc.thread_mgr`
            assert!(!dropped_clean.get(), "thread_mgr must stay alive until Deactivate");
            clean_svc.Deactivate().unwrap();
            assert!(dropped_clean.get(), "F1 minimal deactivate must drop thread_mgr");
            assert!(!clean_svc.active.get() && !clean_svc.was_activated.get() && !clean_svc.secure_mode.get());
            assert!(!clean_svc.uiless_thread.get() && !clean_svc.host_draws_ui.get());
            assert_eq!(clean_svc.tid.get(), 0);
            assert!(clean_svc.thread_mgr.borrow().is_none());

            // (b2) Pure-Rust RefCell borrow panic inside F1 minimal deactivate is caught by `guard::run` as `Err(E_FAIL)`
            //      without unwinding across COM, while flags are still reset; releasing the borrow allows clean Deactivate.
            let dropped_after_panic = Rc::new(Cell::new(false));
            let guard_svc = ComObject::new(TextService::new());
            let guard_tm: ITfThreadMgr = ComObject::new(TrackedDropThreadMgr { dropped: dropped_after_panic.clone() }).to_interface();
            guard_svc.ActivateEx(Ref::from(&guard_tm), 56, TF_TMAE_SECUREMODE).unwrap();
            drop(guard_tm);
            {
                let _borrow = guard_svc.thread_mgr.borrow();
                let err = guard_svc.Deactivate().expect_err("re-entrant borrow panic must be caught as Err(E_FAIL)");
                assert_eq!(err.code(), E_FAIL);
                assert!(!guard_svc.active.get() && !guard_svc.was_activated.get() && !guard_svc.secure_mode.get());
                assert!(!guard_svc.uiless_thread.get() && !guard_svc.host_draws_ui.get());
                assert_eq!(guard_svc.tid.get(), 0);
                assert!(!dropped_after_panic.get(), "thread_mgr still held while borrowed");
            }
            guard_svc.Deactivate().unwrap();
            assert!(dropped_after_panic.get(), "subsequent Deactivate after releasing borrow drops thread_mgr");
            assert!(guard_svc.thread_mgr.borrow().is_none());

            // (c) Blocked ActivateEx on an already-`was_activated` instance performs full teardown FIRST
            // (unadvising layout sink and clearing seen_dims/flags) before entering secure_mode.
            let svc_c = ComObject::new(TextService::new());
            let tm_old: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
            let tm_new: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
            svc_c.active.set(true);
            svc_c.was_activated.set(true);
            svc_c.uiless_thread.set(true);
            svc_c.host_draws_ui.set(true);
            svc_c.tid.set(12);
            *svc_c.thread_mgr.borrow_mut() = Some(tm_old);
            svc_c.seen_dims.borrow_mut().push(dim.clone());
            let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
            let comp: ITfComposition = ComObject::new(MockComposition { range }).to_interface();
            *svc_c.comp.borrow_mut() = Some(Comp::new(comp, ctx.clone()));
            svc_c.sync_layout_sink_for_comp();
            assert_eq!(ctx_obj.advise_count.get(), 1, "layout sink advised before blocked re-activation");

            svc_c.ActivateEx(Ref::from(&tm_new), 99, TF_TMAE_SECUREMODE).unwrap();
            assert_eq!(ctx_obj.unadvise_count.get(), 1, "blocked re-activation must run full teardown and unadvise active sinks");
            assert!(svc_c.comp.borrow().is_none() && svc_c.seen_dims.borrow().is_empty());
            assert!(svc_c.secure_mode.get(), "blocked re-activation must enter secure_mode");
            assert!(!svc_c.active.get() && !svc_c.was_activated.get() && !svc_c.uiless_thread.get() && !svc_c.host_draws_ui.get());
            assert_eq!(svc_c.tid.get(), 99);

            svc_c.Deactivate().unwrap();
            assert!(!svc_c.secure_mode.get() && svc_c.tid.get() == 0 && svc_c.thread_mgr.borrow().is_none());
        }

        #[test]
        fn secure_mode_timing_child() {
            if std::env::var_os("SHANJIE_TEST_TIMING_CHILD").is_none() {
                return;
            }
            assert!(!timing::initialized(), "timing must not be initialized at process start");
            let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
            let svc = ComObject::new(TextService::new());
            svc.ActivateEx(Ref::from(&tm), 1, TF_TMAE_SECUREMODE).unwrap();
            svc.Deactivate().unwrap();
            assert!(!timing::initialized(), "ActivateEx(TF_TMAE_SECUREMODE) -> Deactivate must skip timing::init");

            // Non-vacuous positive control under `--features timing`.
            timing::init("timing");
            #[cfg(feature = "timing")]
            assert!(timing::initialized(), "positive control: explicit timing::init must flip timing::initialized() to true");
            #[cfg(not(feature = "timing"))]
            assert!(!timing::initialized(), "without timing feature, timing::initialized() remains false");
        }

        /// S5-SECURE F4: `ActivateEx(TF_TMAE_SECUREMODE)` -> `Deactivate()` skips `timing::init` and `EV_ACTIVATE_THREAD`.
        #[test]
        fn secure_mode_skips_timing_init() {
            let exe = std::env::current_exe().expect("current_exe");
            let st = std::process::Command::new(&exe)
                .args(["--exact", "tip::tests::win_tests::secure_mode_timing_child", "--nocapture"])
                .env("SHANJIE_TEST_TIMING_CHILD", "1")
                .status()
                .expect("spawn secure_mode_timing_child");
            assert!(st.success(), "secure_mode_timing_child failed with {st}");
        }

        /// S5-SECURE F2: `ITfFnConfigure::Show` unconditionally returns `E_ACCESSDENIED` in `secure_mode`.
        #[test]
        fn secure_mode_configure_show_denied() {
            let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
            let svc = ComObject::new(TextService::new());
            svc.ActivateEx(Ref::from(&tm), 1, TF_TMAE_SECUREMODE).unwrap();
            assert!(svc.secure_mode.get());

            let err = <TextService_Impl as ITfFnConfigure_Impl>::Show(&svc, HWND::default(), LANGID_ZH_TW, &PROFILE_SHANJIE)
                .expect_err("ITfFnConfigure::Show must be denied in secure_mode");
            assert_eq!(err.code(), E_ACCESSDENIED);

            let zero_guid = GUID::zeroed();
            let err2 = <TextService_Impl as ITfFnConfigure_Impl>::Show(&svc, HWND::default(), LANGID_ZH_TW, &zero_guid)
                .expect_err("ITfFnConfigure::Show with GUID_NULL must also be denied in secure_mode");
            assert_eq!(err2.code(), E_ACCESSDENIED);

            svc.Deactivate().unwrap();
            assert!(!svc.secure_mode.get());
        }

        /// Cross-thread per-instance isolation (CodeRabbit #5086433250):
        /// Even after Thread A latches process-global `client::attempted() == true`, a caught panic on
        /// Thread B's unactivated / secure-mode instance (`guarded`, `guarded_key`, `guarded_light`) MUST NOT
        /// initialize Thread B's `client::LINK` TLS slot, whereas a normally-activated (`was_activated == true`)
        /// instance MUST still run `client::reset_after_panic()`.
        #[test]
        fn cross_thread_secure_mode_panic_does_not_touch_thread_client_tls() {
            use windows::Win32::Foundation::E_FAIL;
            // Thread A latches process-global `client::attempted()`.
            std::thread::spawn(|| {
                let _ = client::has_pending_key();
                assert!(client::attempted());
                assert!(client::thread_touched_for_test());
            })
            .join()
            .expect("Thread A join");
            assert!(client::attempted(), "precondition: process-global client::attempted() is true");

            // Thread B runs a fresh thread whose own `client::LINK` TLS has never been touched.
            std::thread::spawn(|| {
                assert!(client::attempted(), "process-global latch is visible on Thread B");
                assert!(!client::thread_touched_for_test(), "Thread B starts with untouched client::LINK TLS");

                let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
                let svc = ComObject::new(TextService::new());
                svc.ActivateEx(Ref::from(&tm), 1, TF_TMAE_SECUREMODE).unwrap();
                assert!(svc.secure_mode.get() && !svc.was_activated.get());

                let e1 = svc.guarded(|| -> Result<()> { panic!("cross_thread_secure_guarded") }).unwrap_err();
                assert_eq!(e1.code(), E_FAIL);
                assert_eq!(svc.guarded_key(|| -> Result<bool> { panic!("cross_thread_secure_guarded_key") }).unwrap(), FALSE);
                let e2 = svc.guarded_light(|| -> Result<()> { panic!("cross_thread_secure_guarded_light") }).unwrap_err();
                assert_eq!(e2.code(), E_FAIL);

                assert!(
                    !client::thread_touched_for_test(),
                    "secure-mode panics on Thread B must NOT touch Thread B's client::LINK TLS even when client::attempted() is true"
                );
                svc.Deactivate().unwrap();
                assert!(!client::thread_touched_for_test());

                // Positive control: a normally-activated instance (`was_activated == true`) catching a panic
                // MUST still invoke `client::reset_after_panic()`, touching Thread B's `client::LINK` TLS.
                let active_svc = ComObject::new(TextService::new());
                active_svc.active.set(true);
                active_svc.was_activated.set(true);
                let e3 = active_svc.guarded(|| -> Result<()> { panic!("cross_thread_active_guarded") }).unwrap_err();
                assert_eq!(e3.code(), E_FAIL);
                assert!(
                    client::thread_touched_for_test(),
                    "positive control: activated instance panic must still run client::reset_after_panic()"
                );
                active_svc.Deactivate().unwrap();
            })
            .join()
            .expect("Thread B join");
        }

        /// Cross-thread per-instance isolation (CodeRabbit #5086433267):
        /// Even after Thread A latches process-global `keypad::attempted() == true`, Thread B's secure-mode
        /// instance MUST short-circuit `OnTestKeyDown`, `OnKeyDown`, and `OnPreservedKey` BEFORE `keypad::is_open()`
        /// without initializing Thread B's `keypad::STATE` TLS slot, while non-secure-mode inactive instances
        /// preserve degraded keypad close inspection.
        #[test]
        fn cross_thread_secure_mode_sinks_do_not_touch_thread_keypad_tls() {
            // Thread A latches process-global `keypad::attempted()`.
            std::thread::spawn(|| {
                let _ = keypad::is_open();
                assert!(keypad::attempted());
                assert!(keypad::thread_touched_for_test());
            })
            .join()
            .expect("Thread A join");
            assert!(keypad::attempted(), "precondition: process-global keypad::attempted() is true");

            // Thread B runs a fresh thread whose own `keypad::STATE` TLS has never been touched.
            std::thread::spawn(|| {
                assert!(keypad::attempted(), "process-global latch is visible on Thread B");
                assert!(!keypad::thread_touched_for_test(), "Thread B starts with untouched keypad::STATE TLS");

                let tm: ITfThreadMgr = ComObject::new(MockClosedThreadMgr).to_interface();
                let dim: ITfDocumentMgr = ComObject::new(MockDocMgr).to_interface();
                let ctx: ITfContext = ComObject::new(MockContext::new(dim)).to_interface();
                let svc = ComObject::new(TextService::new());
                svc.ActivateEx(Ref::from(&tm), 2, TF_TMAE_SECUREMODE).unwrap();
                assert!(svc.secure_mode.get() && !svc.active.get() && !svc.was_activated.get());

                assert_eq!(svc.OnTestKeyDown(Ref::from(&ctx), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnTestKeyDown(Ref::from(&ctx), WPARAM(keys::VK_OEM_COMMA as usize), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnKeyDown(Ref::from(&ctx), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnKeyDown(Ref::from(&ctx), WPARAM(keys::VK_OEM_COMMA as usize), LPARAM(0)).unwrap(), FALSE);
                assert_eq!(svc.OnPreservedKey(Ref::from(&ctx), &GUID_PRESERVEDKEY_KEYPAD).unwrap(), FALSE);
                assert_eq!(svc.OnPreservedKey(Ref::from(&ctx), &GUID_PRESERVEDKEY_SIMPLIFIED).unwrap(), FALSE);

                assert!(
                    !keypad::thread_touched_for_test(),
                    "secure-mode sinks on Thread B must NOT touch Thread B's keypad::STATE TLS even when keypad::attempted() is true"
                );
                svc.Deactivate().unwrap();
                assert!(!keypad::thread_touched_for_test());

                // Positive control: a non-secure-mode inactive instance (`secure_mode == false`) still inspects
                // `keypad::is_open()` for Priority 0 degraded close when `keypad::attempted() == true`.
                let normal_inactive = ComObject::new(TextService::new());
                assert!(!normal_inactive.secure_mode.get() && !normal_inactive.active.get());
                assert_eq!(normal_inactive.OnTestKeyDown(Ref::from(&ctx), WPARAM(0x41), LPARAM(0)).unwrap(), FALSE);
                assert!(
                    keypad::thread_touched_for_test(),
                    "positive control: non-secure-mode inactive instance preserves degraded keypad::is_open() inspection"
                );
            })
            .join()
            .expect("Thread B join");
        }

        /// Events 110-112 and 114-116 (docs/spec/windows-tip.md §5.8). The test process has no timing file: `doc::trace::LINES` has the lines.
        #[cfg(feature = "timing")]
        mod timing_events {
            use super::*;
            use crate::timing::{session_failure, session_origin, session_site};
            use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};

            /// The lines of `event` since the last call; the others are dropped.
            fn lines(event: u32) -> Vec<(u64, u64)> {
                doc::trace::LINES.with(|l| l.take()).into_iter().filter(|(e, ..)| *e == event).map(|(_, a, b)| (a, b)).collect()
            }

            fn hr(e: HRESULT) -> u64 {
                u64::from(e.0 as u32)
            }

            fn context() -> (ComObject<MockContext>, ITfContext) {
                let obj = ComObject::new(MockContext::new(ComObject::new(MockDocMgr).to_interface()));
                let ctx = obj.to_interface();
                (obj, ctx)
            }

            fn composition(ctx: &ITfContext) -> Comp {
                let range: ITfRange = ComObject::new(MockRange { ctx: ctx.clone() }).to_interface();
                Comp::new(ComObject::new(MockComposition { range }).to_interface(), ctx.clone())
            }

            #[test]
            fn a_refusal_and_a_job_that_failed_are_told_apart() {
                let (obj, ctx) = context();
                let ask = |r: fn() -> Result<()>| doc::request_at(session_site::KEY_DOWN, &ctx, 1, doc::SYNC_WRITE, move |_| r());
                let failed = |how| timing::pack_session_failed(session_site::KEY_DOWN, session_origin::KEY_DOWN, how);
                let _from = doc::trace::from(session_origin::KEY_DOWN);
                let _ = lines(0);

                assert!(ask(|| Ok(())).is_err(), "the stand-in runs nothing");
                assert_eq!(lines(timing::EV_SESSION_FAILED), [(failed(session_failure::NOT_RUN), hr(E_NOTIMPL))]);

                obj.sync_write_invoke.set(Some(7));
                assert!(ask(|| Ok(())).is_ok());
                assert_eq!(lines(timing::EV_SESSION_FAILED), []);
                assert_eq!(ask(|| Err(Error::from(E_OUTOFMEMORY))).unwrap_err().code(), E_OUTOFMEMORY);
                assert_eq!(lines(timing::EV_SESSION_FAILED), [(failed(session_failure::JOB_FAILED), hr(E_OUTOFMEMORY))]);
                assert_eq!(ask(|| panic!("a job")).unwrap_err().code(), E_FAIL);
                assert_eq!(lines(timing::EV_SESSION_FAILED), [(failed(session_failure::JOB_FAILED), hr(E_FAIL))]);
            }

            #[test]
            fn a_queued_session_says_when_it_ran_and_reports_its_own_failure() {
                let (obj, ctx) = context();
                obj.async_read_mode.set(AsyncReadMode::Queue);
                let _ = lines(0);
                {
                    let _from = doc::trace::from(session_origin::TIMER);
                    for r in [Ok(()), Err(Error::from(E_OUTOFMEMORY))] {
                        doc::request_at(session_site::POLL, &ctx, 1, doc::ASYNC_READ, move |_| r).unwrap();
                    }
                }
                assert!(doc::trace::LINES.with(|l| l.take()).iter().all(|(e, ..)| *e == timing::EV_SESSION_TALLY), "queued: nothing to say yet");

                assert!(obj.run_next_queued_read(7));
                let ran = doc::trace::LINES.with(|l| l.take());
                assert!(matches!(ran[..], [(timing::EV_SESSION_LATE, asked, started)] if asked <= started), "{ran:?}");
                assert!(obj.run_next_queued_read(7));
                // The origin is the one it was asked from.
                let failed = timing::pack_session_failed(session_site::POLL, session_origin::TIMER, session_failure::JOB_FAILED);
                assert_eq!(lines(timing::EV_SESSION_FAILED), [(failed, hr(E_OUTOFMEMORY))]);

                // One that the app runs at once is not late.
                obj.async_read_mode.set(AsyncReadMode::SyncInvoke(7));
                doc::request_at(session_site::POLL, &ctx, 1, doc::ASYNC_READ, |_| Ok(())).unwrap();
                assert_eq!(lines(timing::EV_SESSION_LATE), []);
            }

            #[test]
            fn a_focus_move_names_documents_by_number_and_says_what_became_of_the_composition() {
                const NUMBER: u64 = 0xFF;
                let rig = ModeRig::new();
                let _ = lines(0);
                let a = rig.focused_doc();
                let first = lines(timing::EV_FOCUS_MOVE);
                assert_eq!(first.len(), 1);
                let number = first[0].1;
                assert!(number != 0 && number <= NUMBER, "no other document, no top context, no composition: {number:x}");

                let (_obj, ctx) = context();
                *rig.svc.comp.borrow_mut() = Some(composition(&ctx));
                let flags = |b: u32| 1u64 << b;
                rig.set_focus(None, Some(&a));
                assert_eq!(lines(timing::EV_FOCUS_MOVE).iter().map(|l| l.1).collect::<Vec<_>>(), [number << 8 | number << 16 | flags(27) | flags(30)], "the wait starts");
                // The stand-in document has no top context: the composition is not known to be there, and ends.
                rig.set_focus(Some(&a), None);
                assert_eq!(lines(timing::EV_FOCUS_MOVE).iter().map(|l| l.1).collect::<Vec<_>>(), [number | number << 16 | flags(27) | flags(29)], "back, not kept");
                assert!(rig.svc.comp.borrow().is_none());

                rig.svc.OnUninitDocumentMgr(Ref::from(&Some(a.clone()))).unwrap();
                rig.set_focus(Some(&a), None);
                let again = lines(timing::EV_FOCUS_MOVE)[0].1;
                assert!(again != 0 && again != number && again <= NUMBER, "the same address after the document went away is another document");
            }

            #[test]
            fn only_the_end_of_our_own_composition_is_written_down() {
                let (_obj, ctx) = context();
                let svc = ComObject::new(TextService::new());
                svc.active.set(true);
                svc.was_activated.set(true);
                let (ours, other) = (composition(&ctx), composition(&ctx));
                *svc.comp.borrow_mut() = Some(ours.clone());
                svc.null_focus_since_ms.set(Some(1));
                let _ = lines(0);
                svc.composition_terminated(7, Ref::from(&Some(other.composition))).unwrap();
                assert_eq!(lines(timing::EV_COMP_TERMINATED), []);
                svc.composition_terminated(7, Ref::from(&Some(ours.composition))).unwrap();
                assert_eq!(lines(timing::EV_COMP_TERMINATED).iter().map(|l| l.1).collect::<Vec<_>>(), [2], "text left, waiting for the focus");
                svc.deactivate().unwrap();
            }

            #[test]
            fn the_edit_probe_comes_and_goes_with_the_layout_sink_and_keeps_nothing_alive() {
                let (obj, ctx) = context();
                let svc = ComObject::new(TextService::new());
                let dropped = Rc::new(Cell::new(false));
                *svc.drop_flag.borrow_mut() = Some(dropped.clone());
                svc.active.set(true);
                svc.was_activated.set(true);
                let edit = |from: u64| {
                    let sink = obj.edit_sink.borrow().as_ref().map(|(_, s)| s.clone()).expect("the probe is on");
                    let _from = doc::trace::from(from);
                    // SAFETY: a live sink and context; no record.
                    unsafe { sink.OnEndEdit(&ctx, 7, None) }.unwrap();
                };
                let compose = |c: Comp| {
                    *svc.comp.borrow_mut() = Some(c);
                    svc.sync_layout_sink_for_comp();
                };

                // A context that refuses the probe keeps the layout sink.
                compose(composition(&ctx));
                assert!(obj.edit_sink.borrow().is_none() && svc.edit_probe.borrow().is_none());
                assert_eq!(obj.advise_count.get(), 1);
                svc.end_own_composition();

                obj.takes_edit_sink.set(true);
                compose(composition(&ctx));
                let _ = lines(0);
                obj.in_write.set(Some(true));
                edit(session_origin::KEY_DOWN);
                obj.in_write.set(None);
                edit(session_origin::KEY_DOWN);
                assert_eq!(lines(timing::EV_END_EDIT), [], "our own, and what cannot be asked, are only counted");

                obj.in_write.set(Some(false));
                edit(session_origin::KEY_DOWN);
                edit(session_origin::OTHER);
                let time = !(0xFFFFu64 << 8);
                assert_eq!(lines(timing::EV_END_EDIT).iter().map(|l| l.1 & time).collect::<Vec<_>>(), [0b10_1000, 0b00_1000], "with a composition; the first inside a key");

                // The next composition of the same context has the same probe.
                let cookie = obj.edit_sink.borrow().as_ref().map(|(c, _)| *c);
                compose(composition(&ctx));
                assert_eq!(obj.edit_sink.borrow().as_ref().map(|(c, _)| *c), cookie);

                svc.end_own_composition();
                assert!(obj.edit_sink.borrow().is_none() && svc.edit_probe.borrow().is_none());
                assert_eq!(lines(timing::EV_END_EDIT).iter().map(|l| l.1 & time).collect::<Vec<_>>(), [1 | 2 << 24], "two of our own, written when the probe goes");

                // Ended inside a session: off with the layout sink, from its timer.
                let c = composition(&ctx);
                compose(c.clone());
                svc.composition_terminated(7, Ref::from(&Some(c.composition))).unwrap();
                pump_thread_timers_until(|| obj.edit_sink.borrow().is_none(), 1000);
                assert!(obj.edit_sink.borrow().is_none());

                compose(composition(&ctx));
                svc.deactivate().unwrap();
                assert!(obj.edit_sink.borrow().is_none() && obj.sinks.borrow().is_empty());
                drop(svc);
                assert!(dropped.get(), "the probe holds no text service");
            }
        }
    }
}
