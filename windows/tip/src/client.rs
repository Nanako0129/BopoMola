//! The thin client (docs/spec/windows-tip.md §5.2, §5.4, §5.5 item 1 and §5.6): the text service no longer holds an
//! engine; each key goes to the resident host over a named pipe and back, synchronously, inside the key's edit session.
//!
//! - One connection per UI thread (one TIP instance per thread), opened by the first key, never in `ActivateEx`. A thread timer closes
//!   it after 60 s idle with no composition; it is also closed on `Deactivate`, after any failure, and after any answer other than `Out`
//!   (except transient `Busy`, which retries on the same live pipe within the single 500 ms `REPLY` deadline).
//! - Before anything is sent the host is checked (§5.5 item 1): the pipe's owner SID and session (handle only), then, outside an
//!   AppContainer, the server process's token and image path. A failure passes the key through.
//! - Every exchange has a 500 ms deadline; a wait that runs out is cancelled and its cancellation awaited (`pipeio`). Two timeouts in
//!   a row open the circuit breaker for 10 s. `Refuse { 1 }` passes every key through for the life of the process, `Refuse { 3 }`
//!   for 60 s.
//! - `ERROR_FILE_NOT_FOUND` starts the host without waiting for it, only from a process that meets every condition of §5.2.
//! - The semantic rerank is pulled (`poll`, from the timer of `tip.rs`, inside an asynchronous edit session): one `Poll`, one `Polled`, a 40 ms deadline of
//!   its own. A poll whose answer has not begun to arrive in time keeps the connection and is not counted by the circuit breaker; its late answer is dropped
//!   by its seq when it turns up (`poll::Late`, kept in the connection). An answer cut off part-way closes the connection like any other read failure.
//!
//! The host is the only holder of composition state: nothing typed is kept or replayed here. R2: no key or text reaches a log, a file
//! or an error; the timing file gets numbers only.
#[cfg(windows)]
use crate::appinfo;
#[cfg(windows)]
use crate::guard;
#[cfg(windows)]
use crate::leftctx;
#[cfg(windows)]
use crate::pipeio::{self, Pipe, ERR_BAD_DATA, ERR_TIMEOUT};
use crate::poll::Asked;
use crate::poll::{Late, Seq, LATE_MAX, PENDING_KEY_WINDOW_MS, POLL_MS};
use crate::timing::{self, pending_key_ev};
#[cfg(windows)]
use crate::timing::pass;
#[cfg(windows)]
use crate::token::{self, Facts};
use shanjie_win_proto::wipe::{Wipe, Zeroed};
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Key, Out, ServerMsg};
use shanjie_win_proto::PollResult;
use std::cell::Cell;
#[cfg(windows)]
use std::cell::RefCell;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;
#[cfg(windows)]
use windows::core::{PCSTR, PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE, HLOCAL, HWND, WAIT_OBJECT_0};
#[cfg(windows)]
use windows::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
#[cfg(windows)]
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
#[cfg(windows)]
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, FILE_FLAGS_AND_ATTRIBUTES,
};
#[cfg(windows)]
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringA;
#[cfg(windows)]
use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, GetNamedPipeServerSessionId, PeekNamedPipe};
#[cfg(windows)]
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
#[cfg(windows)]
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcessId, GetCurrentThreadId, InitializeProcThreadAttributeList, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, NORMAL_PRIORITY_CLASS, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

/// Clamps UI feature flags to safe single-column defaults when `Welcome.build_hash != proto::BUILD_HASH`,
/// preserving `key_scheme`, `layout`, and `config_gen` so basic composition continues cleanly.
pub(crate) fn sanitize_mismatched_config(mut cfg: ClientConfig) -> ClientConfig {
    cfg.candidate_vertical = true;
    cfg.prediction = false;
    cfg.english = false;
    cfg.shift_toggle = false;
    cfg.shift_side = 0;
    cfg.browser_first_syllable = false;
    cfg.abbreviation = false;
    cfg.cjk_spacing = false;
    // PROTO 6 fields degraded safely on build_hash mismatch (WIN-W12).
    cfg.loaded_packs_mask = 0;
    cfg.app_chat_state = shanjie_win_proto::APP_CHAT_HIDDEN;
    cfg.update_avail = (0, 0, 0);
    // PROTO 11 field degraded safely to standard size (WIN-CAND-SIZE).
    cfg.candidate_size = 0;
    // PROTO 15 fields degraded safely on build_hash mismatch (WIN-PARITY-1).
    cfg.ctrl_punct = false;
    // PROTO 20: the Ctrl marks turned on go back to the key scheme's, like `ctrl_punct`. Turned off they stay off, and `shift_punct` stays as it is: a
    // host that speaks this protocol runs its core with both, and this DLL must not take a key that core passes on, nor pass on one it takes.
    if cfg.ctrl_punct_mode == 1 {
        cfg.ctrl_punct_mode = 0;
    }
    cfg.space_behavior = 0;
    // PROTO 16 field degraded safely on build_hash mismatch (WIN-PARITY-2).
    cfg.simplified_output = false;
    cfg
}

/// Pure token eligibility predicate matching host `startup::may_menu_action` (WIN-W12 S2):
/// `!app_container && !restricted && integrity >= MEDIUM_RID (0x2000)`.
pub(crate) const fn token_may_menu_action(app_container: bool, restricted: bool, integrity: u32) -> bool {
    !app_container && !restricted && integrity >= 0x2000
}

/// Returns whether a polled `Out` snapshot is valid for `layout`:
/// `proto::snapshot_ok(out)` must hold, and an open top-of-page candidate bar
/// (`candidate_selected >= 0`) is allowed only for Flypy (`layout == 2`) and Pinyin (`layout == 3`).
pub(crate) fn poll_snapshot_allowed(layout: u8, out: &Out) -> bool {
    proto::snapshot_ok(out) && (out.candidate_selected < 0 || matches!(layout, 2 | 3))
}

// Thread-local monotonic connection generation matching `LINK`'s thread-local scope,
// incremented on BOTH connect (after `Hello` handshake) and `Link::drop` (disconnect / 60 s idle close;
// `WIN-S1-FW-CAPSHIFT-1`, `SEC-05`). Thread B connecting or dropping never invalidates Thread A's
// valid per-context `full_width` state.
thread_local! {
    static CONN_GEN: Cell<u64> = const { Cell::new(0) };
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn conn_gen() -> u64 {
    CONN_GEN.with(Cell::get)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn bump_conn_gen() -> u64 {
    CONN_GEN.with(|c| {
        let next = c.get().wrapping_add(1);
        c.set(next);
        next
    })
}

/// Degrades an `Out` from a mismatched host build into safe single-column vertical form
/// satisfying `proto::out_ok`: clears closed/empty/passive-prediction candidate states
/// uniformly, caps open candidate windows at `MAX_VISIBLE_ROWS` (9) single-column
/// vertical rows (`candidate_vertical = 1`, `candidate_columns = 0`), clamps
/// `candidate_selected` into `0..(candidates.len() as i32)`, keeps `candidate_first` /
/// `candidate_total` consistent with `proto::out_ok`, and clears newer UI metadata
/// (`pred_pending`, `english_run_utf16_*`, `active_span_utf16_*`, `unfinished_span_utf16_*`, `user_word_*`),
/// while intentionally preserving `out.full_width` (`SEC-05`) and, with an open window, `candidate_keys`:
/// the core has the user's `SelectionKeys` for this connection, so the labels must say which keys pick.
pub(crate) fn sanitize_mismatched_out(out: &mut Out) {
    out.pred_pending = false;
    out.english_run_utf16_start = 0;
    out.english_run_utf16_len = 0;
    out.active_span_utf16_start = 0;
    out.active_span_utf16_len = 0;
    out.unfinished_span_utf16_start = 0;
    out.unfinished_span_utf16_len = 0;
    out.user_word_marking = false;
    out.user_word_result = 0;
    if out.candidate_selected < 0 || out.candidates.is_empty() || out.preedit.is_empty() {
        out.candidates.clear();
        out.candidate_selected = -1;
        out.candidate_first = 0;
        out.candidate_total = 0;
        out.candidate_vertical = 0;
        out.candidate_columns = 0;
        out.candidate_keys = 0;
    } else {
        out.candidate_vertical = 1;
        out.candidate_columns = 0;
        out.candidates.truncate(crate::cand::MAX_VISIBLE_ROWS);
        let max_sel = (out.candidates.len() - 1) as i32;
        out.candidate_selected = out.candidate_selected.clamp(0, max_sel);
        let len = out.candidates.len() as u32;
        out.candidate_first = out.candidate_first.min(u32::MAX - len);
        out.candidate_total = out.candidate_total.max(out.candidate_first + len);
    }
}

/// Evaluates `Welcome.build_hash` against `proto::BUILD_HASH`, returning `(sanitized_or_raw_config, version_mismatch)`.
pub(crate) fn apply_welcome(build_hash: u64, config: ClientConfig) -> (ClientConfig, bool) {
    let mismatch = build_hash != shanjie_win_proto::BUILD_HASH;
    let cfg = if mismatch { sanitize_mismatched_config(config) } else { config };
    (cfg, mismatch)
}

#[cfg(windows)]
const MISMATCH_DIAG: &[u8] = b"shanjie_tip: build_hash mismatch; degrading candidate UI\0";

#[cfg(windows)]
fn emit_build_mismatch_diag() {
    timing::diag(timing::EV_BUILD_MISMATCH);
    // SAFETY: static NUL-terminated ASCII literal with zero paths, user text, or build hashes (R2).
    unsafe {
        OutputDebugStringA(PCSTR(MISMATCH_DIAG.as_ptr()));
    }
}

/// §5.4's 500 ms deadline. The in-DLL engine measured a per-key p95 of 5.5 ms and a maximum of 12.5 ms (§3.13); 500 ms is far above both.
pub const REPLY_MS: u64 = 500;
/// 5,000 ms maximum recovery window for an in-flight key (composing or idle first key) whose first 500 ms wait timed out with 0 bytes read.
pub const PENDING_KEY_TIMEOUT_MS: u64 = PENDING_KEY_WINDOW_MS;
pub const ERR_TIMEOUT_CODE: u32 = 1460;
pub const ERR_BAD_DATA_CODE: u32 = 13;
#[allow(dead_code)]
pub const ERR_BROKEN_PIPE_CODE: u32 = 109;

#[cfg(windows)]
const _: () = {
    assert!(ERR_TIMEOUT_CODE == ERR_TIMEOUT);
    assert!(ERR_BAD_DATA_CODE == ERR_BAD_DATA);
    assert!(ERR_BROKEN_PIPE_CODE == windows::Win32::Foundation::ERROR_BROKEN_PIPE.0);
};

#[cfg(windows)]
pub(crate) const REPLY: Duration = Duration::from_millis(REPLY_MS);
#[cfg(windows)]
const IDLE: Duration = Duration::from_secs(60);
/// How often the idle check runs (the connection closes between 60 and 75 s idle).
#[cfg(windows)]
const IDLE_TICK_MS: u32 = 15_000;
#[cfg(windows)]
const BREAKER: Duration = Duration::from_secs(10);
#[cfg(windows)]
const COOLDOWN: Duration = Duration::from_secs(60);
#[cfg(windows)]
const BACKOFF: Duration = Duration::from_secs(10);
#[cfg(windows)]
const STILL_MISSING: Duration = Duration::from_secs(15);
/// `FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE | READ_CONTROL` (§5.5 item 2): exactly what the pipe's DACL grants an
/// AppContainer. `GENERIC_READ`/`GENERIC_WRITE` would ask for more and make every AppContainer look shut out.
#[cfg(windows)]
pub const PIPE_ACCESS: u32 = 0x0000_0001 | 0x0000_0002 | 0x0010_0000 | 0x0002_0000;
/// §5.5 item 3: the host can identify the client, never act as it.
#[cfg(windows)]
pub const PIPE_FLAGS: FILE_FLAGS_AND_ATTRIBUTES = FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0);
#[cfg(windows)]
const HOST_EXE: &str = "shanjie-host.exe";
/// The one fixed argument of the host's command line (§5.2).
#[cfg(windows)]
const HOST_FLAG: &str = "--resident";

/// The most keys that may wait for their answers on one connection (docs/spec/windows-tip.md §5.4). A `Key` without left context is 41 bytes, so a
/// full queue (2,624 bytes) fits in the 4,096-byte pipe buffer even while the host reads nothing.
pub const INFLIGHT_MAX: usize = 64;
/// The bytes of a `Key` without left context, the longest message that is sent while keys are in flight.
const KEY_BYTES: usize = 41;
/// What a key sent behind others leaves free in the 4,096-byte pipe buffer: one change of focus, a `Release` (24 bytes) and a first key with the longest
/// left context.
const PIPE_RESERVE: usize = 24 + KEY_BYTES + LEFT_BYTES_MAX;
/// The longest left context: 64 characters, up to 4 bytes each (checked against `leftctx::MAX_LEFT_CHARS` there).
pub const LEFT_BYTES_MAX: usize = 256;
/// The most bytes the host may have left unread (`ConnState::unread`) once another key is sent behind others. Past it the key is refused; written into a
/// full pipe it would time out, and that gives every key in flight up.
const UNREAD_MAX: usize = 4_096 - PIPE_RESERVE;
const _: () = assert!(INFLIGHT_MAX * KEY_BYTES + LEFT_BYTES_MAX <= UNREAD_MAX, "one field can fill the queue");
/// A full queue can always move into `Late` behind as many answers again that are already owed there.
const _: () = assert!(LATE_MAX as usize == 2 * INFLIGHT_MAX);

/// What applying a late answer needs to know about its key. Never the text, never kept once the answer is applied (R2): zeroed on drop, and
/// neither `Debug` nor `Clone`, so it is not printed or copied by accident.
#[derive(PartialEq, Eq)]
pub(crate) struct PendingKeyMeta {
    /// The virtual key on Windows, the keysym on Linux.
    pub vk: u32,
    pub mods: u32,
    pub composing_before: bool,
    /// Linux: the key was `Shift+Space`, which may flip the full-width state.
    pub is_shift_space: bool,
    pub t_start_us: u64,
}

impl Drop for PendingKeyMeta {
    fn drop(&mut self) {
        // SAFETY: aligned mutable references to own fields; volatile writes + SeqCst compiler fence prevent dead-store elimination (R2).
        unsafe {
            std::ptr::write_volatile(&mut self.vk, 0);
            std::ptr::write_volatile(&mut self.mods, 0);
            std::ptr::write_volatile(&mut self.composing_before, false);
            std::ptr::write_volatile(&mut self.is_shift_space, false);
            std::ptr::write_volatile(&mut self.t_start_us, 0);
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

const FLAG_COMPOSING_BEFORE: u8 = 1;
const FLAG_SHIFT_SPACE: u8 = 2;
const FLAG_BEGINS_MARK: u8 = 4;

/// Whether the core can begin a mark on this key: Shift alone with the left and right arrows, Home and End (docs/spec/keys-and-composition.md §4.1.7).
/// Asked of the key as it is sent, not of what is held down: under key scheme 1 Caps Lock is on without going along (`keys::route_caps`).
pub(crate) fn begins_mark(k: Key) -> bool {
    k.modifiers == 1 && matches!(k.kind, 7 /* LEFT */ | 8 /* RIGHT */ | 11 /* HOME */ | 12 /* END */)
}

/// Whether this key, pressed on a mark, adds the marked word: Enter, also with Shift. With Ctrl it is the app's, and the mark stays.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn adds_marked(k: Key) -> bool {
    k.kind == 3 /* ENTER */ && k.modifiers & !1 == 0
}

/// One key that was sent and whose answer is still to come: its seq, its deadline and what applying the answer needs, in one place.
#[repr(C)]
pub(crate) struct InflightKey {
    pub(crate) seq: u64,
    pub(crate) deadline_ms: u64,
    pub(crate) started_us: u64,
    pub(crate) ctx: u64,
    t_start_us: u64,
    key_code: u32,
    mods: u32,
    flags: u8,
    /// Named, so that zeroing the fields zeroes every byte.
    _pad: [u8; 7],
}

const _: () = assert!(std::mem::size_of::<InflightKey>() == 56);

impl InflightKey {
    const EMPTY: Self = Self { seq: 0, deadline_ms: 0, started_us: 0, ctx: 0, t_start_us: 0, key_code: 0, mods: 0, flags: 0, _pad: [0; 7] };

    /// `k`: the key as it was sent; `meta` has the one that was pressed.
    pub(crate) fn new(seq: u64, deadline_ms: u64, started_us: u64, ctx: u64, k: Key, meta: &PendingKeyMeta) -> Self {
        let flag = |on: bool, flag: u8| if on { flag } else { 0 };
        let flags = flag(meta.composing_before, FLAG_COMPOSING_BEFORE) | flag(meta.is_shift_space, FLAG_SHIFT_SPACE) | flag(begins_mark(k), FLAG_BEGINS_MARK);
        Self { seq, deadline_ms, started_us, ctx, t_start_us: meta.t_start_us, key_code: meta.vk, mods: meta.mods, flags, _pad: [0; 7] }
    }

    /// The virtual key (Linux: the keysym).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn key_code(&self) -> u32 {
        self.key_code
    }

    pub(crate) fn is_shift_space(&self) -> bool {
        self.flags & FLAG_SHIFT_SPACE != 0
    }

    fn meta(&self) -> PendingKeyMeta {
        PendingKeyMeta {
            vk: self.key_code,
            mods: self.mods,
            composing_before: self.flags & FLAG_COMPOSING_BEFORE != 0,
            is_shift_space: self.is_shift_space(),
            t_start_us: self.t_start_us,
        }
    }

    fn wipe(&mut self) {
        // SAFETY: aligned mutable references to own fields; the volatile writes and the fence keep the compiler from dropping them (R2).
        unsafe {
            std::ptr::write_volatile(&mut self.seq, 0);
            std::ptr::write_volatile(&mut self.deadline_ms, 0);
            std::ptr::write_volatile(&mut self.started_us, 0);
            std::ptr::write_volatile(&mut self.ctx, 0);
            std::ptr::write_volatile(&mut self.t_start_us, 0);
            std::ptr::write_volatile(&mut self.key_code, 0);
            std::ptr::write_volatile(&mut self.mods, 0);
            std::ptr::write_volatile(&mut self.flags, 0);
            std::ptr::write_volatile(&mut self._pad, [0; 7]);
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// The keys in flight on one connection, in the order they were sent. Only the front is ever answered. A ring in place: nothing is reallocated, and
/// an entry is zeroed where it lies when it leaves (`pop_front`, `clear`, `Drop`).
pub(crate) struct Inflight {
    keys: [InflightKey; INFLIGHT_MAX],
    head: usize,
    len: usize,
}

impl Inflight {
    const fn new() -> Self {
        Self { keys: [InflightKey::EMPTY; INFLIGHT_MAX], head: 0, len: 0 }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn is_full(&self) -> bool {
        self.len == INFLIGHT_MAX
    }

    pub(crate) fn front(&self) -> Option<&InflightKey> {
        (self.len > 0).then(|| &self.keys[self.head])
    }

    fn last_seq(&self) -> Option<u64> {
        (self.len > 0).then(|| self.keys[(self.head + self.len - 1) % INFLIGHT_MAX].seq)
    }

    /// `false`, and nothing kept, when the queue is full.
    pub(crate) fn push(&mut self, mut key: InflightKey) -> bool {
        let room = !self.is_full();
        if room {
            // Copied field by field into its place, so that the argument can be zeroed too.
            let at = &mut self.keys[(self.head + self.len) % INFLIGHT_MAX];
            let InflightKey { seq, deadline_ms, started_us, ctx, t_start_us, key_code, mods, flags, _pad } = key;
            *at = InflightKey { seq, deadline_ms, started_us, ctx, t_start_us, key_code, mods, flags, _pad };
            self.len += 1;
        }
        key.wipe();
        room
    }

    fn pop_front(&mut self) -> Option<PendingKeyMeta> {
        if self.len == 0 {
            return None;
        }
        let front = &mut self.keys[self.head];
        let meta = front.meta();
        front.wipe();
        self.head = (self.head + 1) % INFLIGHT_MAX;
        self.len -= 1;
        Some(meta)
    }

    pub(crate) fn clear(&mut self) {
        while self.len > 0 {
            self.keys[self.head].wipe();
            self.head = (self.head + 1) % INFLIGHT_MAX;
            self.len -= 1;
        }
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Zeroes the text of a value that is dropped before `take` hands it on (`proto::wipe::Zeroed` can only be opened for a type with a `Default`).
struct WipeOnDrop<T: Wipe>(Option<T>);

impl<T: Wipe> WipeOnDrop<T> {
    fn take(mut self) -> Option<T> {
        self.0.take()
    }
}

impl<T: Wipe> Drop for WipeOnDrop<T> {
    fn drop(&mut self) {
        if let Some(v) = &mut self.0 {
            v.wipe();
        }
    }
}

/// What a key is, for `may_pipeline`; each platform maps its own key codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipeKey {
    Letter,
    /// One of `asdfghjkl`, which can pick from the candidate window (docs/spec/keys-and-composition.md §4.1.6).
    PickLetter,
    /// A digit or a punctuation key of the main block.
    Symbol,
    Space,
    Backspace,
    /// Enter, the arrows, Tab, the numeric keypad and everything else: the user has to see the answer first.
    Other,
}

/// The state a key would be sent in while earlier keys still wait for their answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PipeState {
    /// Ctrl, Alt, Win or Caps Lock.
    pub chord: bool,
    pub shift: bool,
    /// English mode is in effect.
    pub ascii_mode: bool,
    /// The candidate window on the screen is open.
    pub window: bool,
    /// The candidate window on the screen is open and names letters, not digits (`ConnState::letters_pick`).
    pub letters_pick: bool,
    /// Part of the composition on the screen is marked (`ConnState::marked`).
    pub marked: bool,
    /// A password field, or an app that is not learned from.
    pub private: bool,
}

/// Whether a key may be sent while earlier keys still wait for their answers (docs/spec/windows-tip.md §5.4): only when what it does cannot depend on
/// something the user has not seen yet. One table for both platforms.
pub(crate) fn may_pipeline(k: PipeKey, s: PipeState) -> bool {
    if s.chord || s.ascii_mode || s.private {
        return false;
    }
    match k {
        PipeKey::Letter => true,
        // With Shift it is typed.
        PipeKey::PickLetter => s.shift || !s.letters_pick,
        PipeKey::Symbol => !s.window,
        // It deletes all that is marked, and a key in flight may have ended the mark.
        PipeKey::Backspace => !s.window && !s.marked,
        // Shift+Space may switch the width.
        PipeKey::Space => !s.window && !s.shift,
        PipeKey::Other => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeekPending {
    None,
    Waiting,
    Ready,
    Expired,
    Broken,
}

#[derive(PartialEq)]
pub(crate) enum ReapResult {
    NoPending,
    StillPending,
    /// The answer to the front key, and what applying it needs.
    Out(Out, PendingKeyMeta),
    Failed {
        #[cfg_attr(not(test), allow(dead_code))]
        timed_out_5s: bool,
    },
}

#[derive(Clone, PartialEq)]
pub enum Reply {
    /// The host's answer (checked: seq, caret, the candidate window's fields, no control characters; `proto::out_ok`).
    Out(Out),
    /// Keys are in flight and the connection stays open in `PendingKey` recovery mode: this key, which timed out with 0 bytes read, or one that came
    /// in before this one (or this click) could be sent, which then does nothing (`Step::Behind`).
    Pending,
    /// No answer to use: pass the key through (or, with a composition open, end it; §5.6). The connection is closed.
    Pass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeekFrameStatus {
    Waiting,
    Ready(#[cfg_attr(not(test), allow(dead_code))] usize),
    Broken,
}

/// Classifies a non-blocking 4-byte `PeekNamedPipe` read against `proto::frame_len` so half-frames never block the UI thread.
pub fn classify_peek_bytes(bytes_read: usize, total_avail: usize, hdr4: [u8; 4]) -> PeekFrameStatus {
    if bytes_read < 4 {
        return PeekFrameStatus::Waiting;
    }
    match proto::frame_len(hdr4) {
        None => PeekFrameStatus::Broken,
        Some(want) => {
            if total_avail < want {
                PeekFrameStatus::Waiting
            } else {
                PeekFrameStatus::Ready(want)
            }
        }
    }
}

// ---- this process ----

#[cfg(windows)]
struct Me {
    facts: Facts,
    /// The pipe name, NUL-terminated.
    pipe: Vec<u16>,
    dir: PathBuf,
    host: PathBuf,
    may_connect: bool,
    may_launch: bool,
    allows_left_context: bool,
    /// Cached once at `Me` init (WIN-W4 §1.3, F8): `false` for the 10 password managers or unavailable image path.
    allow_learning_process: bool,
}

#[cfg(all(windows, test))]
thread_local! {
    static TEST_ME: Cell<Option<&'static Me>> = const { Cell::new(None) };
}

/// A test process is no DLL of an app: it has no `Me`, and `key` sends nothing from it, but answers `Reply::Pass`, on which the composition ends. After
/// this, and until the value goes, the keys of this thread go out on the connection that `test_link_with_keys` made, from a program that is learned from;
/// it makes no connection itself.
#[cfg(all(windows, test))]
pub(crate) fn test_send_keys() -> impl Drop {
    struct Sends;
    impl Drop for Sends {
        fn drop(&mut self) {
            TEST_ME.set(None);
        }
    }
    let facts = token::process_facts().expect("the facts of the test process");
    let nowhere = PathBuf::new();
    let me = Me { facts, pipe: vec![0], dir: nowhere.clone(), host: nowhere, may_connect: false, may_launch: false, allows_left_context: false, allow_learning_process: true };
    TEST_ME.set(Some(Box::leak(Box::new(me))));
    Sends
}

#[cfg(windows)]
fn me() -> Option<&'static Me> {
    #[cfg(test)]
    if let Some(me) = TEST_ME.get() {
        return Some(me);
    }
    static ME: OnceLock<Option<Me>> = OnceLock::new();
    ME.get_or_init(|| {
        let facts = token::process_facts()?;
        // The host sits beside this DLL (§5.1); a path that is not complete gives no client at all (dll::module_path).
        let dir = crate::dll::module_path()?.parent()?.to_path_buf();
        let sid = token::sid_string(&facts.user)?;
        let pipe = proto::pipe_name(&sid, facts.session).encode_utf16().chain([0]).collect();
        let may_connect = !token::is_service_account(&facts.user) && facts.integrity < token::SYSTEM_RID;
        let may_launch = may_connect
            && facts.integrity == token::MEDIUM_RID
            && facts.app_container.is_none()
            && !facts.elevated
            && !facts.restricted
            && facts.session != 0
            && !token::has_package();
        let allows_left_context = leftctx::token_allows_left_context(
            facts.elevated,
            facts.integrity,
            facts.app_container.is_some(),
            facts.restricted,
        );
        let allow_learning_process = crate::privacy_gate::query_current_process_allows_learning();
        Some(Me { host: dir.join(HOST_EXE), dir, pipe, facts, may_connect, may_launch, allows_left_context, allow_learning_process })
    })
    .as_ref()
}

/// Whether this process's token permits reading and sending left context (WIN-W5 §1.1, F1, F2).
#[cfg(windows)]
pub fn allows_left_context() -> bool {
    me().is_some_and(|m| m.allows_left_context)
}

/// Whether this process is eligible to connect to the resident host (WIN-W12 S6).
#[cfg(windows)]
pub fn may_connect() -> bool {
    me().is_some_and(|m| m.may_connect)
}

/// Whether this process's token satisfies `S2` (`!app_container && !restricted && integrity >= MEDIUM_RID`).
#[cfg(windows)]
pub fn may_menu_action() -> bool {
    me().is_some_and(|m| token_may_menu_action(m.facts.app_container.is_some(), m.facts.restricted, m.facts.integrity))
}

/// Whether this process is NOT on the 10-entry password manager list (cached once in `Me`, WIN-W4 F8 / WIN-W12 §1.2).
#[cfg(windows)]
pub fn allow_learning_process() -> bool {
    me().is_some_and(|m| m.allow_learning_process)
}

/// Milliseconds since this process first asked (for the process-wide deadlines below, kept in atomics, and for the poll timer of `tip.rs`).
#[cfg(windows)]
pub fn now_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[cfg(windows)]
fn later(d: Duration) -> u64 {
    now_ms() + d.as_millis() as u64
}

/// `Refuse { 1 }`: a host of another protocol version; only restarting the app helps (§5.6).
#[cfg(windows)]
static PERMANENT: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static BREAKER_UNTIL: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static COOLDOWN_UNTIL: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static TIMEOUTS: AtomicU32 = AtomicU32::new(0);
/// A connection (with its thread timer and thread-local destructor) has existed in this process.
#[cfg(windows)]
static ATTEMPTED: AtomicBool = AtomicBool::new(false);

/// Every key passes through: the circuit breaker, the permanent pass-through or the `Refuse { 3 }` cool-down (§5.4). The only
/// connection state `OnTestKeyDown` looks at.
#[cfg(windows)]
pub fn blocked() -> bool {
    let now = now_ms();
    PERMANENT.load(Ordering::Acquire) || now < BREAKER_UNTIL.load(Ordering::Acquire) || now < COOLDOWN_UNTIL.load(Ordering::Acquire)
}

/// The DLL must stay loaded: a thread timer or a thread-local destructor of this DLL may exist.
#[cfg(windows)]
pub fn attempted() -> bool {
    ATTEMPTED.load(Ordering::Acquire)
}

#[cfg(windows)]
fn failed(code: u32) {
    timing::diag_value(timing::EV_IO_FAILED, u64::from(code));
    if code == ERR_TIMEOUT {
        if TIMEOUTS.fetch_add(1, Ordering::AcqRel) + 1 >= 2 {
            BREAKER_UNTIL.store(later(BREAKER), Ordering::Release);
            TIMEOUTS.store(0, Ordering::Release);
        }
    } else {
        TIMEOUTS.store(0, Ordering::Release);
    }
}

#[cfg(windows)]
fn passed(reason: u64) {
    timing::diag_value(timing::EV_PASS, reason);
}

/// Any answer but the one wanted (§5.6): the reason is noted and its rule applied.
#[cfg(windows)]
fn refused(m: &ServerMsg) {
    TIMEOUTS.store(0, Ordering::Release);
    passed(match m {
        ServerMsg::Refuse { reason: proto::REFUSE_PROTO } => {
            PERMANENT.store(true, Ordering::Release);
            pass::REFUSE_PROTO
        }
        ServerMsg::Refuse { reason: proto::REFUSE_CLIENT } => {
            COOLDOWN_UNTIL.store(later(COOLDOWN), Ordering::Release);
            pass::REFUSE_CLIENT
        }
        // Rate-limited, or a code this build does not know: this key passes, the next one connects again.
        ServerMsg::Refuse { .. } => pass::REFUSE_LIMIT,
        ServerMsg::NotReady => pass::NOT_READY,
        ServerMsg::Busy => pass::BUSY,
        _ => pass::UNEXPECTED,
    });
}

// ---- the connection of this thread ----

/// Maximum deferred host `SetFullWidth { on: false }` clears queued on one connection while a
/// `PendingKey` is in flight or after tracker FIFO eviction (`WIN-S1-FW-CAPSHIFT-1`, `SEC-02`).
const PENDING_FW_CLEARS_MAX: usize = 512;

/// Portable per-connection protocol state shared between the Win32 `Link` and cross-platform state-machine tests.
pub(crate) struct ConnState {
    pub(crate) seq: u64,
    /// At most this many bytes sent on this connection have not been read by the host yet.
    unread: usize,
    /// The last answer had a composition (non-empty preedit); idle close also waits for `PendingKey` to finish.
    pub(crate) composing: bool,
    /// The last answer had a window whose cells are picked with letters (`Out.candidate_keys` 1). It says nothing about whether that window is still on
    /// the screen: a release closes it without an answer.
    pub(crate) letters_pick: bool,
    /// The last answer had part of the composition marked (`Out.user_word_marking`); as `letters_pick`, it outlives a release, and the next connection
    /// takes it over (`MARKED_BEFORE`).
    pub(crate) marked: bool,
    /// The host's latest `ClientConfig` snapshot (from `Welcome` or `T_CONFIG`; WIN-W1 §1.2, W1-05).
    pub(crate) config: ClientConfig,
    /// The polls, config refreshes, and focus-abandoned `PendingKey` answers of this connection whose answers are still to come; gone with the connection.
    pub(crate) late: Late,
    /// True when `Welcome.build_hash != proto::BUILD_HASH` (old DLL talking to upgraded host, or vice versa).
    pub(crate) version_mismatch: bool,
    /// The keys that were sent and wait for their answers: the first after a 0-byte `ERR_TIMEOUT`, the others sent behind it (`key_pipeline_conn`).
    /// While it is not empty nothing else that wants an answer is sent.
    pub(crate) inflight: Inflight,
    /// Deferred `SetFullWidth { ctx, on: false }` clears queued while keys are in flight or when
    /// `FullWidthTracker` evicts an oldest context inside `DoEditSession`; flushed strictly when no
    /// `PendingKey` is in flight so background cleanup never breaks foreground recovery.
    pub(crate) pending_fw_clears: Vec<u64>,
}

impl ConnState {
    pub(crate) fn new() -> Self {
        Self {
            seq: 0,
            unread: 0,
            composing: false,
            letters_pick: false,
            marked: false,
            config: ClientConfig::default(),
            late: Late::default(),
            version_mismatch: false,
            inflight: Inflight::new(),
            pending_fw_clears: Vec::new(),
        }
    }

    /// Queues a host `SetFullWidth { ctx, on: false }` clear without touching the pipe.
    /// Returns `false` if the queue overflows `PENDING_FW_CLEARS_MAX` (caller closes `LINK`, which clears all host contexts).
    pub(crate) fn queue_fw_clear(&mut self, ctx: u64) -> bool {
        if self.pending_fw_clears.contains(&ctx) {
            return true;
        }
        if self.pending_fw_clears.len() >= PENDING_FW_CLEARS_MAX {
            self.pending_fw_clears.clear();
            return false;
        }
        self.pending_fw_clears.push(ctx);
        true
    }

    pub(crate) fn unqueue_fw_clear(&mut self, ctx: u64) {
        self.pending_fw_clears.retain(|&id| id != ctx);
    }

    /// Flushes deferred `SetFullWidth { ctx, on: false }` clears strictly outside `DoEditSession`,
    /// once no `PendingKey` is in flight and no owed `Late` answers remain on the pipe.
    /// Returns `true` if the connection stays usable, or `false` if the caller should drop `LINK`.
    pub(crate) fn flush_fw_clears(&mut self, port: &mut impl ClientPort) -> bool {
        if !self.inflight.is_empty() || !self.late.is_empty() || self.pending_fw_clears.is_empty() {
            return true;
        }
        let clears = std::mem::take(&mut self.pending_fw_clears);
        for ctx in clears {
            match set_full_width_conn(self, port, ctx, false) {
                Ok((_, true)) => {}
                Ok((_, false)) | Err(_) => return false,
            }
        }
        true
    }

    /// True iff no composition is open AND no `PendingKey` is in flight, so the 60 s idle timer may close the pipe.
    pub(crate) fn may_idle_close(&self) -> bool {
        !self.composing && self.inflight.is_empty()
    }

    #[cfg(test)]
    fn inflight_seqs(&self) -> std::collections::VecDeque<u64> {
        (0..self.inflight.len).map(|i| self.inflight.keys[(self.inflight.head + i) % INFLIGHT_MAX].seq).collect()
    }

    /// Whether part of the composition is marked, or may be once the keys in flight are answered. Then Esc is there to take the mark back, and must
    /// not give up the text with it.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn may_be_marked(&self, composing: bool) -> bool {
        let i = &self.inflight;
        (composing && self.marked) || (0..i.len).any(|n| i.keys[(i.head + n) % INFLIGHT_MAX].flags & FLAG_BEGINS_MARK != 0)
    }

    /// The context whose keys are in flight.
    pub(crate) fn inflight_owner_ctx(&self) -> Option<u64> {
        self.inflight.front().map(|k| k.ctx)
    }
}

pub(crate) trait ClientPort {
    fn now_ms(&self) -> u64;
    fn now_us(&self) -> u64;
    fn write_frame(&mut self, frame: &[u8], deadline_ms: u64) -> Result<(), u32>;
    fn read_frame_counted(&mut self, deadline_ms: u64) -> Result<Vec<u8>, (u32, usize)>;
    fn peek_pipe(&mut self) -> Result<PeekFrameStatus, u32>;
    fn sleep_ms(&mut self, ms: u64);
    fn mark_active(&mut self);
    fn record_timing(&mut self, event: u32, a: u64, b: u64);
    fn diag_value(&mut self, event: u32, value: u64);
    fn on_timeouts_reset(&mut self);
    fn on_failed(&mut self, code: u32);
    fn on_refused(&mut self, m: &ServerMsg);
    fn on_config_updated(&mut self, cfg: ClientConfig);
}

#[cfg(windows)]
struct Link {
    pipe: Pipe,
    core: ConnState,
    last: Instant,
    /// The thread timer of the idle check (0: none).
    timer: usize,
}

#[cfg(windows)]
impl Link {
    /// A new connection of this thread, with what is on the screen still that of the one before.
    fn after_the_last(pipe: Pipe) -> Link {
        let core = ConnState { marked: MARKED_BEFORE.try_with(Cell::get).unwrap_or(false), ..ConnState::new() };
        Link { pipe, core, last: Instant::now(), timer: 0 }
    }
}

#[cfg(windows)]
impl Drop for Link {
    fn drop(&mut self) {
        // SEC-05: advance connection generation on every disconnect (including 60 s idle close)
        // so `tip.rs` immediately clears per-context full-width state without waiting for reconnect.
        bump_conn_gen();
        let _ = MARKED_BEFORE.try_with(|m| m.set(self.core.marked));
        if self.timer != 0 {
            // SAFETY: a timer this thread set; failure is ignored.
            unsafe {
                let _ = KillTimer(None, self.timer);
            }
        }
    }
}

#[cfg(windows)]
struct WinPort<'a> {
    pipe: &'a Pipe,
    last: &'a mut Instant,
}

#[cfg(windows)]
impl WinPort<'_> {
    fn deadline_from_ms(&self, deadline_ms: u64) -> Instant {
        let rem = deadline_ms.saturating_sub(now_ms());
        Instant::now() + Duration::from_millis(rem)
    }
}

#[cfg(windows)]
impl ClientPort for WinPort<'_> {
    fn now_ms(&self) -> u64 {
        now_ms()
    }
    fn now_us(&self) -> u64 {
        timing::now_us()
    }
    fn write_frame(&mut self, frame: &[u8], deadline_ms: u64) -> Result<(), u32> {
        self.pipe.write_all(frame, Some(self.deadline_from_ms(deadline_ms)))
    }
    fn read_frame_counted(&mut self, deadline_ms: u64) -> Result<Vec<u8>, (u32, usize)> {
        self.pipe.read_frame_counted(Some(self.deadline_from_ms(deadline_ms)))
    }
    fn peek_pipe(&mut self) -> Result<PeekFrameStatus, u32> {
        let mut hdr4 = [0u8; 4];
        let mut bytes_read = 0u32;
        let mut total_avail = 0u32;
        // SAFETY: `self.pipe.handle()` is owned by `Link`; pointers and 4-byte buffer are valid for this call.
        unsafe {
            PeekNamedPipe(
                self.pipe.handle(),
                Some(hdr4.as_mut_ptr().cast()),
                4,
                Some(&mut bytes_read),
                Some(&mut total_avail),
                None,
            )
        }
        .map_err(|e| pipeio::win32(&e))?;
        Ok(classify_peek_bytes(bytes_read as usize, total_avail as usize, hdr4))
    }
    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn mark_active(&mut self) {
        *self.last = Instant::now();
    }
    fn record_timing(&mut self, event: u32, a: u64, b: u64) {
        timing::record(event, a, b);
    }
    fn diag_value(&mut self, event: u32, value: u64) {
        timing::diag_value(event, value);
    }
    fn on_timeouts_reset(&mut self) {
        TIMEOUTS.store(0, Ordering::Release);
    }
    fn on_failed(&mut self, code: u32) {
        failed(code);
    }
    fn on_refused(&mut self, m: &ServerMsg) {
        refused(m);
    }
    fn on_config_updated(&mut self, cfg: ClientConfig) {
        cache_last_config(cfg);
    }
}

#[cfg(all(windows, test))]
thread_local! {
    /// Per-thread `!needs_drop` probe recording whether this thread has ever accessed `LINK` TLS.
    static THREAD_LINK_TOUCHED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(all(windows, test))]
pub(crate) fn thread_touched_for_test() -> bool {
    THREAD_LINK_TOUCHED.with(Cell::get)
}

#[cfg(windows)]
fn try_with_link<R>(f: impl FnOnce(&RefCell<Option<Box<Link>>>) -> R) -> std::result::Result<R, std::thread::AccessError> {
    ATTEMPTED.store(true, Ordering::Release);
    #[cfg(test)]
    THREAD_LINK_TOUCHED.with(|c| c.set(true));
    LINK.try_with(f)
}

#[cfg(all(windows, test))]
fn with_link<R>(f: impl FnOnce(&RefCell<Option<Box<Link>>>) -> R) -> R {
    ATTEMPTED.store(true, Ordering::Release);
    THREAD_LINK_TOUCHED.with(|c| c.set(true));
    LINK.with(f)
}

#[cfg(windows)]
thread_local! {
    // Boxed: the DLL is loaded into every app, and what a `thread_local` holds is allocated for each of its threads.
    static LINK: RefCell<Option<Box<Link>>> = const { RefCell::new(None) };
    static LAST_CONFIG: RefCell<Option<ClientConfig>> = const { RefCell::new(None) };
    /// `ConnState::marked` of the connection before. The composition and the mark on the screen stay when a dead connection is dropped or replaced other
    /// than by a key (Ctrl+Alt+G, the menu of the taskbar), and an Enter on them is still not the app's.
    static MARKED_BEFORE: Cell<bool> = const { Cell::new(false) };
}

#[cfg(windows)]
fn cache_last_config(cfg: ClientConfig) {
    let _ = LAST_CONFIG.try_with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            *g = Some(cfg);
        }
    });
}

impl ConnState {
    pub(crate) fn send(&mut self, port: &mut impl ClientPort, m: &ClientMsg, deadline_ms: u64) -> Result<u64, u32> {
        self.seq += 1;
        let mut f = proto::encode_client(self.seq, m).ok_or(ERR_BAD_DATA_CODE)?;
        self.unread += f.len();
        let res = port.write_frame(&f, deadline_ms);
        f.fill(0);
        std::hint::black_box(&f);
        res?;
        Ok(self.seq)
    }

    /// The answer to the message `seq`. The late answer of a poll that timed out is dropped in front of it (`Late`); any other seq, a type this direction does
    /// not have (`T_PUSHED` among them) and an `Out` that fails the client's checks are malformed. A failure also says how many bytes of the message it
    /// stopped in had been read: 0 means the stream still stands at a message boundary.
    pub(crate) fn answer_counted(&mut self, port: &mut impl ClientPort, seq: u64, deadline_ms: u64) -> Result<ServerMsg, (u32, usize)> {
        loop {
            // Both are zeroed unless the message is handed on: an answer that comes late or is malformed holds typed text too (R2).
            let f = Zeroed::new(port.read_frame_counted(deadline_ms)?);
            let bad = (ERR_BAD_DATA_CODE, f.len());
            let (s, m) = proto::decode_server(&f).ok_or(bad)?;
            let m = WipeOnDrop(Some(m));
            match self.late.judge(s, seq) {
                // The host had read everything up to `s`. Behind it there are only messages sent while keys were in flight, none longer than a key.
                Seq::Mine => self.unread = self.unread.min(self.seq.saturating_sub(s) as usize * KEY_BYTES),
                Seq::Late => continue,
                Seq::Bad => return Err(bad),
            }
            if let Some(ServerMsg::Out(o)) = &m.0 {
                if !o.ran || !proto::out_ok(o) {
                    return Err(bad);
                }
            }
            return m.take().ok_or(bad);
        }
    }

    fn get_config_on(&mut self, port: &mut impl ClientPort) -> bool {
        // The answers to the keys in flight would come first and read as malformed. The settings are asked for again at the next chance; every
        // answer to a key carries `config_gen` too, so the last one asks.
        if !self.inflight.is_empty() {
            return true;
        }
        let deadline_ms = port.now_ms().saturating_add(POLL_MS);
        let seq = match self.send(port, &ClientMsg::GetConfig, deadline_ms) {
            Ok(seq) => seq,
            Err(e) => {
                port.diag_value(timing::EV_IO_FAILED, u64::from(e));
                return false;
            }
        };
        match self.answer_counted(port, seq, deadline_ms) {
            Ok(ServerMsg::Config(cfg)) => {
                let sanitized = if self.version_mismatch { sanitize_mismatched_config(cfg) } else { cfg };
                self.config = sanitized;
                port.on_config_updated(sanitized);
                port.mark_active();
                true
            }
            Ok(m) => {
                port.on_refused(&m);
                false
            }
            Err((code, read)) => {
                port.diag_value(timing::EV_IO_FAILED, u64::from(code));
                code == ERR_TIMEOUT_CODE && self.late.timed_out(seq, read)
            }
        }
    }

    fn finish_out(&mut self, port: &mut impl ClientPort, o: Out, t0: u64, pending_ev: Option<u64>) -> (Out, bool) {
        self.finish_out_with(port, o, t0, pending_ev, true)
    }

    fn finish_out_with(&mut self, port: &mut impl ClientPort, mut o: Out, t0: u64, pending_ev: Option<u64>, update_composing: bool) -> (Out, bool) {
        let now_us = port.now_us();
        port.record_timing(timing::EV_WAIT, t0, now_us);
        if let Some(ev) = pending_ev {
            let elapsed_ms = now_us.saturating_sub(t0) / 1000;
            port.record_timing(timing::EV_PENDING_KEY, ev, elapsed_ms);
        }
        port.on_timeouts_reset();
        port.mark_active();
        if self.version_mismatch {
            sanitize_mismatched_out(&mut o);
        }
        if update_composing {
            self.composing = !o.preedit.is_empty() || o.candidate_selected >= 0;
            self.letters_pick = o.candidate_selected >= 0 && o.candidate_keys == 1;
            // Nothing was done, and what is on the screen stays.
            if !o.core_error {
                self.marked = o.user_word_marking;
            }
        }
        let keep = if o.config_gen != self.config.config_gen { self.get_config_on(port) } else { true };
        (o, keep)
    }

    pub(crate) fn call_msg(&mut self, port: &mut impl ClientPort, m: ClientMsg) -> Result<(Out, bool), Step> {
        self.call_msg_with(port, m, true)
    }

    fn call_msg_with(&mut self, port: &mut impl ClientPort, m: ClientMsg, update_composing: bool) -> Result<(Out, bool), Step> {
        let m = ZeroClientMsg(m);
        // The caller looked before it asked the App for a session, and a key came in and timed out on the way there. The next answer is that key's.
        if !self.inflight.is_empty() {
            port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::STILL_PENDING_EAT, 0);
            return Err(Step::Behind);
        }
        let deadline_ms = port.now_ms().saturating_add(REPLY_MS);
        let t0 = port.now_us();
        let mut attempt: u32 = 0;
        loop {
            let seq = self.send(port, &m.0, deadline_ms).map_err(Step::Write)?;
            match self.answer_counted(port, seq, deadline_ms) {
                Ok(ServerMsg::Out(o)) => return Ok(self.finish_out_with(port, o, t0, None, update_composing)),
                Ok(ServerMsg::Busy) => {
                    let remaining = Duration::from_millis(deadline_ms.saturating_sub(port.now_ms()));
                    if let Some(wait) = busy_retry_delay(attempt, remaining) {
                        port.sleep_ms(wait.as_millis() as u64);
                        let after_sleep = Duration::from_millis(deadline_ms.saturating_sub(port.now_ms()));
                        if has_retry_roundtrip_budget(after_sleep) {
                            attempt = attempt.saturating_add(1);
                            continue;
                        }
                    }
                    return Err(Step::Answer(ServerMsg::Busy));
                }
                Ok(mut other) => {
                    // Only what kind of answer it was matters from here on.
                    other.wipe();
                    return Err(Step::Answer(other));
                }
                Err((code, read)) => return Err(Step::Read { code, read, seq, started_us: t0 }),
            }
        }
    }
}

/// Sends `T_SET_FULL_WIDTH` without overwriting `core.composing` (`SEC-05`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_full_width_conn(core: &mut ConnState, port: &mut impl ClientPort, ctx: u64, on: bool) -> Result<(Out, bool), Step> {
    if on {
        core.unqueue_fw_clear(ctx);
    }
    core.call_msg_with(port, ClientMsg::SetFullWidth { ctx, on }, false)
}

/// Sends `T_SET_FULL_WIDTH` on an already-open connection, deferring `on == false` clears while
/// keys are in flight or `core.late` has owed answers so background document teardown
/// never disrupts foreground recovery or blocks behind a late response (`WIN-S1-FW-CAPSHIFT-1`).
/// Returns `true` iff the connection stays alive.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_full_width_if_connected_conn(core: &mut ConnState, port: &mut impl ClientPort, ctx: u64, on: bool) -> bool {
    if !on && (!core.inflight.is_empty() || !core.late.is_empty()) {
        return core.queue_fw_clear(ctx);
    }
    if on {
        core.unqueue_fw_clear(ctx);
    }
    if !core.flush_fw_clears(port) {
        return false;
    }
    matches!(set_full_width_conn(core, port, ctx, on), Ok((_, true)) | Err(Step::Behind))
}

/// How a key exchange ended without an `Out`.
pub(crate) enum Step {
    /// The host did not get the key (§5.4: reconnect once, send once more).
    Write(u32),
    /// Not sent: a key is in flight, and the next answer on the pipe is its. The connection and the key in flight are as they were.
    Behind,
    /// Sent; the answer failed or was malformed: never sent again (the host may have acted on it).
    Read { code: u32, read: usize, seq: u64, started_us: u64 },
    Answer(ServerMsg),
}

#[cfg(windows)]
impl Link {
    fn send(&mut self, m: &ClientMsg, deadline: Instant) -> Result<u64, u32> {
        let deadline_ms = now_ms().saturating_add(deadline.saturating_duration_since(Instant::now()).as_millis() as u64);
        let mut port = WinPort { pipe: &self.pipe, last: &mut self.last };
        self.core.send(&mut port, m, deadline_ms)
    }

    fn answer(&mut self, seq: u64, deadline: Instant) -> Result<ServerMsg, u32> {
        let deadline_ms = now_ms().saturating_add(deadline.saturating_duration_since(Instant::now()).as_millis() as u64);
        let mut port = WinPort { pipe: &self.pipe, last: &mut self.last };
        self.core.answer_counted(&mut port, seq, deadline_ms).map_err(|(code, _)| code)
    }
}

/// Sends `T_GET_CONFIG` on `link` with a 40 ms deadline (`POLL_MS`). Never trips the key circuit breaker.
/// Returns `true` if the connection remains usable (updated or timed out cleanly before any byte arrived),
/// or `false` if the stream was cut / malformed / broken and the connection must close.
#[cfg(windows)]
fn get_config_on(link: &mut Link) -> bool {
    let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
    link.core.get_config_on(&mut port)
}

/// Sends `T_MENU_ACTION` on `link` with a 40 ms deadline (`POLL_MS`), following `get_config_on` semantics:
/// 0-byte timeout keeps the connection and never trips the key circuit breaker; partial-frame timeout or
/// malformed answer closes the connection; `ServerMsg::Config` updates `link.config` and `LAST_CONFIG` (WIN-W12 §1.3).
#[cfg(all(windows, test))]
fn menu_action_on(link: &mut Link, action: proto::MenuAction) -> (Option<ClientConfig>, bool) {
    let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
    menu_action_conn(&mut link.core, &mut port, action)
}

#[cfg(windows)]
fn menu_action_with_prev_on(link: &mut Link, action: proto::MenuAction) -> (Option<(Option<bool>, ClientConfig)>, bool) {
    let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
    menu_action_with_prev_conn(&mut link.core, &mut port, action)
}

pub(crate) fn menu_action_conn(core: &mut ConnState, port: &mut impl ClientPort, action: proto::MenuAction) -> (Option<ClientConfig>, bool) {
    if !core.inflight.is_empty() {
        return (None, true);
    }
    if core.version_mismatch && action == proto::MenuAction::ToggleSimplifiedOutput {
        return (None, true);
    }
    let deadline_ms = port.now_ms().saturating_add(POLL_MS);
    let seq = match core.send(port, &ClientMsg::MenuAction { action: action as u8 }, deadline_ms) {
        Ok(seq) => seq,
        Err(e) => {
            port.diag_value(timing::EV_IO_FAILED, u64::from(e));
            return (None, false);
        }
    };
    match core.answer_counted(port, seq, deadline_ms) {
        Ok(ServerMsg::Config(cfg)) => {
            let effective = if core.version_mismatch { sanitize_mismatched_config(cfg) } else { cfg };
            core.config = effective;
            port.on_config_updated(effective);
            port.mark_active();
            (Some(effective), true)
        }
        Ok(m) => {
            port.on_refused(&m);
            (None, false)
        }
        Err((code, read)) => {
            port.diag_value(timing::EV_IO_FAILED, u64::from(code));
            let keep = code == ERR_TIMEOUT_CODE && core.late.timed_out(seq, read);
            (None, keep)
        }
    }
}

/// Captures `prev_simplified = Some(core.config.simplified_output)` immediately before invoking
/// `menu_action_conn`, allowing callers to distinguish a cold-start `1 -> 0` toggle from a `<150 ms`
/// `MENU_WRITE_LAST` rate-limited no-op.
pub(crate) fn menu_action_with_prev_conn(
    core: &mut ConnState,
    port: &mut impl ClientPort,
    action: proto::MenuAction,
) -> (Option<(Option<bool>, ClientConfig)>, bool) {
    let prev_simplified = Some(core.config.simplified_output);
    let (cfg, keep) = menu_action_conn(core, port, action);
    (cfg.map(|c| (prev_simplified, c)), keep)
}

/// Sends a closed-enum taskbar/hotkey menu action (`T_MENU_ACTION`) to the host and returns
/// `(prev_simplified, updated_config)`, capturing `prev_simplified` after `ready()` and before
/// writing `T_MENU_ACTION`. Caller MUST hold zero `TextService` / `LangBarButton` `RefCell` borrows (WIN-W12 §1.3, S2, S8).
#[cfg(windows)]
pub fn menu_action_with_prev(action: proto::MenuAction) -> Option<(Option<bool>, ClientConfig)> {
    if blocked() || !may_menu_action() || has_pending_key() {
        return None;
    }
    if !ready() {
        return None;
    }
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return None };
        let link = slot.as_mut()?;
        if !link.core.inflight.is_empty() {
            return None;
        }
        let (res, keep) = menu_action_with_prev_on(link, action);
        if !keep {
            *slot = None;
        }
        res
    })
    .ok()
    .flatten()
}

/// Sends a closed-enum taskbar menu action (`T_MENU_ACTION`) to the host and returns the refreshed `ClientConfig`.
/// Caller MUST hold zero `TextService` / `LangBarButton` `RefCell` borrows (WIN-W12 §1.3, S2, S8).
#[cfg(windows)]
pub fn menu_action(action: proto::MenuAction) -> Option<ClientConfig> {
    menu_action_with_prev(action).map(|(_, cfg)| cfg)
}

/// Zeroes a temporary UTF-16 left-context buffer on every exit path (R2 / F5 defense-in-depth).
#[cfg(windows)]
struct ZeroU16(Vec<u16>);

#[cfg(windows)]
impl Drop for ZeroU16 {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

/// Short bounded backoff steps (ms) when the host replies `ServerMsg::Busy` due to a transient `SHARED.try_lock()` hold
/// (e.g. concurrent `Poll`, `GetConfig`, or settings hot-reload). Retries stay on the SAME live pipe and strictly inside
/// the single 500 ms `REPLY` deadline so transient contention never aborts an open composition or drops a keystroke.
const BUSY_BACKOFF_MS: [u64; 5] = [5, 10, 15, 20, 25];
/// Minimum remaining budget (ms) inside `REPLY` required AFTER waking from backoff sleep to safely send and read one
/// retry round-trip without turning `Busy` into `ERR_TIMEOUT` (well above the 5.5 ms p95 key decode time).
const BUSY_MIN_REMAIN_MS: u64 = 25;
/// Extra pre-sleep margin (ms) accounting for Windows' default 15.625 ms system timer quantization on `thread::sleep`.
const BUSY_TIMER_SLACK_MS: u64 = 16;

/// Computes how long to sleep before retrying on the same live pipe after `ServerMsg::Busy`,
/// given zero-based `attempt` and the time remaining until the overall `REPLY` deadline.
/// Returns `None` unless `remaining` covers the backoff step plus Windows timer slack and a full retry round-trip.
fn busy_retry_delay(attempt: u32, remaining: std::time::Duration) -> Option<std::time::Duration> {
    let idx = (attempt as usize).min(BUSY_BACKOFF_MS.len() - 1);
    let step = std::time::Duration::from_millis(BUSY_BACKOFF_MS[idx]);
    let required = step + std::time::Duration::from_millis(BUSY_MIN_REMAIN_MS + BUSY_TIMER_SLACK_MS);
    if remaining < required {
        return None;
    }
    Some(step)
}

/// Post-sleep guard: returns `true` iff enough time remains before `deadline` to send and read another retry
/// without risking `wait_ms == 0` -> `ERR_TIMEOUT` -> `TIMEOUTS` circuit-breaker corruption.
fn has_retry_roundtrip_budget(remaining: std::time::Duration) -> bool {
    remaining >= std::time::Duration::from_millis(BUSY_MIN_REMAIN_MS)
}

/// Zeroes temporary UTF-16 buffers inside `ClientMsg::Key` and `ClientMsg::InsertSymbol` on every exit path (R2 / F5 / `[F8]` defense-in-depth).
struct ZeroClientMsg(ClientMsg);

impl Drop for ZeroClientMsg {
    fn drop(&mut self) {
        match &mut self.0 {
            ClientMsg::Key { left_context, .. } => {
                left_context.fill(0);
                std::hint::black_box(left_context);
            }
            ClientMsg::InsertSymbol { symbol_utf16, .. } => {
                symbol_utf16.fill(0);
                std::hint::black_box(symbol_utf16);
            }
            _ => {}
        }
    }
}

pub(crate) fn peek_pending_key_conn(core: &ConnState, port: &mut impl ClientPort) -> PeekPending {
    let Some(front) = core.inflight.front() else {
        return PeekPending::None;
    };
    match port.peek_pipe() {
        Err(_) | Ok(PeekFrameStatus::Broken) => PeekPending::Broken,
        Ok(PeekFrameStatus::Ready(_)) => PeekPending::Ready,
        Ok(PeekFrameStatus::Waiting) => {
            if port.now_ms() >= front.deadline_ms {
                PeekPending::Expired
            } else {
                PeekPending::Waiting
            }
        }
    }
}

/// The front key failed: every key in flight goes, and the connection with them (the keys behind it cannot be told apart from it any more).
fn inflight_failed(core: &mut ConnState, port: &mut impl ClientPort, code: u32) -> (ReapResult, bool) {
    core.inflight.clear();
    port.on_failed(code);
    port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::BROKEN_OR_BAD, u64::from(code));
    (ReapResult::Failed { timed_out_5s: false }, true)
}

/// The front key ran out of its time. Counted once, however many keys are behind it.
fn inflight_expired(core: &mut ConnState, port: &mut impl ClientPort, started_us: u64) -> (ReapResult, bool) {
    core.inflight.clear();
    port.on_failed(ERR_TIMEOUT_CODE);
    let elapsed_ms = port.now_us().saturating_sub(started_us) / 1000;
    port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::TIMEOUT_5S, elapsed_ms);
    (ReapResult::Failed { timed_out_5s: true }, true)
}

/// Nothing to take yet. `waited`: for a key that cannot be sent behind the others and is eaten now.
fn still_pending(port: &mut impl ClientPort, started_us: u64, waited: bool) -> (ReapResult, bool) {
    if waited {
        let elapsed_ms = port.now_us().saturating_sub(started_us) / 1000;
        port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::STILL_PENDING_EAT, elapsed_ms);
    }
    (ReapResult::StillPending, false)
}

/// Takes the answer to the front key. `wait_until_ms`: `None` only takes what has arrived (timer, click, before a key is sent); `Some` waits until then
/// at the latest (this clock's milliseconds, so that a loop over several keys shares one deadline). The key leaves the queue before its answer is
/// looked at (`finish_out`), so whatever that asks for sees the keys still in flight. After `Failed` the queue is empty and the connection must
/// close (the second value); an empty queue alone does not mean that everything was answered.
pub(crate) fn reap_pending_key_conn(core: &mut ConnState, port: &mut impl ClientPort, wait_until_ms: Option<u64>) -> (ReapResult, bool) {
    let Some(front) = core.inflight.front() else {
        return (ReapResult::NoPending, false);
    };
    let (seq, deadline_ms, started_us) = (front.seq, front.deadline_ms, front.started_us);
    let now_ms = port.now_ms();
    let read_by_ms = match wait_until_ms.filter(|t| *t > now_ms) {
        Some(_) if now_ms >= deadline_ms => return inflight_expired(core, port, started_us),
        Some(until) => until.min(deadline_ms),
        // Never blocks: a 4-byte peek first.
        None => match port.peek_pipe() {
            Err(code) => return inflight_failed(core, port, code),
            Ok(PeekFrameStatus::Broken) => return inflight_failed(core, port, ERR_BAD_DATA_CODE),
            Ok(PeekFrameStatus::Waiting) if now_ms >= deadline_ms => return inflight_expired(core, port, started_us),
            Ok(PeekFrameStatus::Waiting) => return still_pending(port, started_us, wait_until_ms.is_some()),
            // A whole frame (it may be an answer owed from before, in front of this key's).
            Ok(PeekFrameStatus::Ready(_)) => now_ms.saturating_add(50),
        },
    };
    match core.answer_counted(port, seq, read_by_ms) {
        Ok(ServerMsg::Out(o)) => {
            let Some(meta) = core.inflight.pop_front() else { return (ReapResult::NoPending, false) };
            let ev = if wait_until_ms.is_some() { pending_key_ev::REAP_NEXT_KEY } else { pending_key_ev::REAP_TIMER };
            let (out, keep) = core.finish_out(port, o, started_us, Some(ev));
            (ReapResult::Out(out, meta), !keep)
        }
        Err((ERR_TIMEOUT_CODE, 0)) if port.now_ms() >= deadline_ms => inflight_expired(core, port, started_us),
        Err((ERR_TIMEOUT_CODE, 0)) => still_pending(port, started_us, wait_until_ms.is_some()),
        // `Busy` too: the host may have taken the keys behind this one already, and a second try would come after them.
        Ok(mut other) => {
            core.inflight.clear();
            port.on_refused(&other);
            other.wipe();
            port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::BROKEN_OR_BAD, u64::from(ERR_BAD_DATA_CODE));
            (ReapResult::Failed { timed_out_5s: false }, true)
        }
        Err((code, _read)) => inflight_failed(core, port, code),
    }
}

/// The timer's peek found the front key out of time or the pipe broken: gives every key in flight up there and then. True: the connection must close.
pub(crate) fn fail_pending_key_conn(core: &mut ConnState, port: &mut impl ClientPort, peek: PeekPending) -> bool {
    let Some(started_us) = core.inflight.front().map(|k| k.started_us) else { return false };
    match peek {
        PeekPending::Expired => inflight_expired(core, port, started_us).1,
        PeekPending::Broken => inflight_failed(core, port, ERR_BAD_DATA_CODE).1,
        PeekPending::None | PeekPending::Waiting | PeekPending::Ready => false,
    }
}

/// `Esc`: every key in flight is given up, with no I/O. True: there were some, the connection must close.
pub(crate) fn escape_pending_key_conn(core: &mut ConnState, port: &mut impl ClientPort) -> bool {
    let Some(started_us) = core.inflight.front().map(|k| k.started_us) else { return false };
    core.inflight.clear();
    let elapsed_ms = port.now_us().saturating_sub(started_us) / 1000;
    port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::ESC_ESCAPE, elapsed_ms);
    true
}

/// The keys in flight are given up but the connection stays: their answers are dropped when they come (`Late`). True: too many are owed already, and
/// the connection must close.
pub(crate) fn transfer_pending_to_late_conn(core: &mut ConnState, port: &mut impl ClientPort) -> bool {
    let (Some(started_us), Some(last)) = (core.inflight.front().map(|k| k.started_us), core.inflight.last_seq()) else { return false };
    let ok = core.late.owe(last, core.inflight.len() as u32);
    core.inflight.clear();
    let elapsed_ms = port.now_us().saturating_sub(started_us) / 1000;
    port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::FOCUS_LATE, elapsed_ms);
    !ok
}

/// How `key_pipeline_conn` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pipelined {
    /// Sent; its answer comes after those of the keys in front of it.
    Queued,
    /// Not sent: no key is in flight, the queue or the pipe is full, the front key has run out of time or belongs to another context.
    Refused,
    /// The write failed. Every key in flight is given up and the connection must close; the key is not sent again.
    Failed,
}

/// Sends a key behind the ones that still wait for their answers, and does not wait for its own. `may_pipeline` has said that it may be sent.
/// It carries no left context: the text before the caret is not known until the answers in front are applied.
#[allow(clippy::too_many_arguments)]
pub(crate) fn key_pipeline_conn(
    core: &mut ConnState,
    port: &mut impl ClientPort,
    ctx: u64,
    k: Key,
    meta: &PendingKeyMeta,
    allow_learning: bool,
    allow_learning_process: bool,
) -> (Pipelined, bool) {
    let now_ms = port.now_ms();
    let room = !core.inflight.is_full() && core.unread + KEY_BYTES <= UNREAD_MAX;
    let sendable = room && core.inflight.front().is_some_and(|f| f.ctx == ctx && now_ms < f.deadline_ms);
    if !sendable {
        return (Pipelined::Refused, false);
    }
    let started_us = port.now_us();
    let msg = ClientMsg::Key { ctx, key: k, allow_learning: allow_learning_process && allow_learning, left_context: Vec::new() };
    match core.send(port, &msg, now_ms.saturating_add(POLL_MS)) {
        Ok(seq) => {
            core.inflight.push(InflightKey::new(seq, now_ms.saturating_add(REPLY_MS + PENDING_KEY_TIMEOUT_MS), started_us, ctx, k, meta));
            port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::PIPELINED, core.inflight.len() as u64);
            (Pipelined::Queued, false)
        }
        Err(code) => {
            inflight_failed(core, port, code);
            (Pipelined::Failed, true)
        }
    }
}

pub(crate) enum KeyAttempt {
    Done(Reply),
    RetryReconnect,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn key_attempt_conn(
    core: &mut ConnState,
    port: &mut impl ClientPort,
    ctx: u64,
    k: Key,
    composing: bool,
    allow_learning: bool,
    left_context: &[u16],
    meta: &PendingKeyMeta,
    again: bool,
) -> (KeyAttempt, bool) {
    let msg = ClientMsg::Key { ctx, key: k, allow_learning, left_context: left_context.to_vec() };
    match core.call_msg(port, msg) {
        Ok((o, keep)) => (KeyAttempt::Done(Reply::Out(o)), !keep),
        // Eaten and not sent: behind the key in flight it would reach the host after one that was typed later.
        Err(Step::Behind) => (KeyAttempt::Done(Reply::Pending), false),
        Err(Step::Write(e)) => {
            port.on_failed(e);
            let done = composing || again;
            (if done { KeyAttempt::Done(Reply::Pass) } else { KeyAttempt::RetryReconnect }, true)
        }
        Err(Step::Read { code, read, seq, started_us }) => {
            if code == ERR_TIMEOUT_CODE && read == 0 {
                core.composing = composing;
                core.inflight.push(InflightKey::new(seq, port.now_ms().saturating_add(PENDING_KEY_TIMEOUT_MS), started_us, ctx, k, meta));
                port.diag_value(timing::EV_IO_FAILED, u64::from(ERR_TIMEOUT_CODE));
                port.record_timing(timing::EV_PENDING_KEY, pending_key_ev::ENTER, if composing { 0 } else { 1 });
                (KeyAttempt::Done(Reply::Pending), false)
            } else {
                port.on_failed(code);
                (KeyAttempt::Done(Reply::Pass), true)
            }
        }
        Err(Step::Answer(m)) => {
            port.on_refused(&m);
            (KeyAttempt::Done(Reply::Pass), true)
        }
    }
}

#[cfg(windows)]
fn call_msg(link: &mut Link, m: ClientMsg) -> Result<(Out, bool), Step> {
    let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
    link.core.call_msg(&mut port, m)
}

#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
fn call(link: &mut Link, ctx: u64, k: Key, allow_learning: bool, left_context: &[u16]) -> Result<(Out, bool), Step> {
    call_msg(link, ClientMsg::Key { ctx, key: k, allow_learning, left_context: left_context.to_vec() })
}

/// Sends `T_INSERT_SYMBOL` on an already-open connection (`WIN-PUNCT-KEYPAD-1` §2.3, `[F2]`, `[F8]`):
/// - Validates `symbol_utf16` locally via `proto::symbol_utf16_ok` before allocating/sending.
/// - Monotonically narrows `allow_learning` with `allow_learning_process`.
/// - Never reconnects or retries on write failure (`close = true` -> caller drops link).
/// - Zeroes `symbol_utf16` on every exit path via `ZeroClientMsg::drop`.
pub(crate) fn insert_symbol_conn(
    core: &mut ConnState,
    port: &mut impl ClientPort,
    ctx: u64,
    symbol_utf16: &[u16],
    allow_learning: bool,
    allow_learning_process: bool,
) -> (Reply, bool) {
    if !proto::symbol_utf16_ok(symbol_utf16) {
        return (Reply::Pass, false);
    }
    let effective_allow = allow_learning_process && allow_learning;
    match core.call_msg(
        port,
        ClientMsg::InsertSymbol {
            ctx,
            symbol_utf16: symbol_utf16.to_vec(),
            allow_learning: effective_allow,
        },
    ) {
        Ok((o, keep)) => (Reply::Out(o), !keep),
        Err(Step::Behind) => (Reply::Pending, false),
        Err(step) => {
            match step {
                Step::Behind => {}
                Step::Write(e) | Step::Read { code: e, .. } => port.on_failed(e),
                Step::Answer(m) => port.on_refused(&m),
            }
            (Reply::Pass, true)
        }
    }
}

/// Inserts a floating-keypad punctuation/symbol string into `ctx`'s active composition (`T_INSERT_SYMBOL`, PROTO 19).
/// Narrows `allow_learning` by `me.allow_learning_process`; NEVER reconnects or retries on write failure (`[F2]`).
#[cfg(windows)]
pub fn insert_symbol(ctx: u64, symbol_utf16: &[u16], allow_learning: bool) -> Reply {
    if blocked() || !proto::symbol_utf16_ok(symbol_utf16) {
        return Reply::Pass;
    }
    let Some(me) = me() else { return Reply::Pass };
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Reply::Pass };
        let Some(link) = slot.as_mut() else { return Reply::Pass };
        let (reply, close) = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            insert_symbol_conn(&mut link.core, &mut port, ctx, symbol_utf16, allow_learning, me.allow_learning_process)
        };
        if close {
            *slot = None;
        }
        reply
    })
    .unwrap_or(Reply::Pass)
}

/// Mouse pick of candidate/prediction index `index` for `ctx` (WIN-W2 §1.3, WIN-W8 §1.3).
/// Never reconnects on pipe failure (an open composition's host state cannot survive a dropped pipe);
/// transient `ServerMsg::Busy` retries on the same live pipe inside the 500 ms `REPLY` deadline.
#[cfg(windows)]
pub fn pick(ctx: u64, index: u32) -> Reply {
    if blocked() {
        return Reply::Pass;
    }
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Reply::Pass };
        let Some(link) = slot.as_mut() else { return Reply::Pass };
        // ponytail: `true` keeps the host's write at its own gate AND `ctx_allow_learning` (the behaviour before PROTO 10);
        // filling the gate sampled at the click is WIN-PICK-LEARN-1.
        match call_msg(link, ClientMsg::Pick { ctx, index, allow_learning: true }) {
            Ok((o, keep)) => {
                if !keep {
                    *slot = None;
                }
                Reply::Out(o)
            }
            Err(Step::Behind) => Reply::Pending,
            Err(step) => {
                *slot = None;
                match step {
                    Step::Behind => {}
                    Step::Write(e) | Step::Read { code: e, .. } => failed(e),
                    Step::Answer(m) => refused(&m),
                }
                Reply::Pass
            }
        }
    })
    .unwrap_or(Reply::Pass)
}

/// Candidate page turn (`delta` ∈ {-1, +1}) for `ctx` (WIN-W8 §1.2, §1.3, W8-05).
/// Never reconnects on pipe failure; transient `ServerMsg::Busy` retries on the same live pipe within `REPLY`;
/// rejects any `delta` outside `{-1, 1}` locally before encoding.
#[cfg(windows)]
pub fn page(ctx: u64, delta: i8) -> Reply {
    if blocked() || (delta != -1 && delta != 1) {
        return Reply::Pass;
    }
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Reply::Pass };
        let Some(link) = slot.as_mut() else { return Reply::Pass };
        match call_msg(link, ClientMsg::Page { ctx, delta }) {
            Ok((o, keep)) => {
                if !keep {
                    *slot = None;
                }
                Reply::Out(o)
            }
            Err(Step::Behind) => Reply::Pending,
            Err(step) => {
                *slot = None;
                match step {
                    Step::Behind => {}
                    Step::Write(e) | Step::Read { code: e, .. } => failed(e),
                    Step::Answer(m) => refused(&m),
                }
                Reply::Pass
            }
        }
    })
    .unwrap_or(Reply::Pass)
}

/// One key for `ctx` (this thread's context; its meaning stays inside this connection). `composing`: this instance has a composition
/// open; then a failed write is not sent again, because the host's state for that composition is gone (§5.6, first row).
/// `allow_learning`: per-key InputScope verdict, further narrowed by the cached password-manager process gate (`me.allow_learning_process`).
/// `left_context` is never cached and is zeroed on return. `meta`: what applying the answer needs if it comes late (`Reply::Pending`).
#[cfg(windows)]
pub(crate) fn key(ctx: u64, k: Key, composing: bool, allow_learning: bool, left_context: Vec<u16>, meta: &PendingKeyMeta) -> Reply {
    let left_context = ZeroU16(left_context);
    if blocked() {
        return Reply::Pass;
    }
    let Some(me) = me() else { return Reply::Pass };
    let effective_allow = me.allow_learning_process && allow_learning;
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Reply::Pass };
        for again in [false, true] {
            if slot.is_none() {
                *slot = connect(me);
            }
            let Some(link) = slot.as_mut() else { return Reply::Pass };
            let (attempt, close) = {
                let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
                key_attempt_conn(&mut link.core, &mut port, ctx, k, composing, effective_allow, &left_context.0, meta, again)
            };
            if close {
                *slot = None;
            }
            match attempt {
                KeyAttempt::Done(reply) => return reply,
                KeyAttempt::RetryReconnect => continue,
            }
        }
        Reply::Pass
    })
    .unwrap_or(Reply::Pass)
}

/// Sends a key behind the ones in flight (`key_pipeline_conn`). Never connects, never sends again.
#[cfg(windows)]
pub(crate) fn key_pipeline(ctx: u64, k: Key, meta: &PendingKeyMeta, allow_learning: bool) -> Pipelined {
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Pipelined::Refused };
        let Some(link) = slot.as_mut() else { return Pipelined::Refused };
        let (res, close) = match me() {
            Some(me) => {
                let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
                key_pipeline_conn(&mut link.core, &mut port, ctx, k, meta, allow_learning, me.allow_learning_process)
            }
            None => (Pipelined::Failed, true),
        };
        if close {
            *slot = None;
        }
        res
    })
    .unwrap_or(Pipelined::Refused)
}

/// Non-blocking check of the front key in flight via 4-byte `PeekNamedPipe`.
#[cfg(windows)]
pub fn peek_pending_key() -> PeekPending {
    try_with_link(|cell| {
        let Ok(slot) = cell.try_borrow() else { return PeekPending::None };
        let Some(link) = slot.as_ref() else { return PeekPending::None };
        let mut last_scratch = link.last;
        let mut port = WinPort { pipe: &link.pipe, last: &mut last_scratch };
        peek_pending_key_conn(&link.core, &mut port)
    })
    .unwrap_or(PeekPending::None)
}

/// Takes the answer to the front key in flight: `None` only what has arrived, `Some` waits until then (`now_ms`) at the latest.
#[cfg(windows)]
pub(crate) fn reap_pending_key(wait_until_ms: Option<u64>) -> ReapResult {
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return ReapResult::NoPending };
        let Some(link) = slot.as_mut() else { return ReapResult::NoPending };
        let (res, close) = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            reap_pending_key_conn(&mut link.core, &mut port, wait_until_ms)
        };
        if close {
            *slot = None;
        }
        res
    })
    .unwrap_or(ReapResult::NoPending)
}

/// Gives the keys in flight up when the timer's peek says that they failed (`fail_pending_key_conn`).
#[cfg(windows)]
pub fn fail_pending_key(peek: PeekPending) {
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        let close = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            fail_pending_key_conn(&mut link.core, &mut port, peek)
        };
        if close {
            *slot = None;
        }
    });
}

/// Zero-I/O local `Esc` escape while keys are in flight: drops them and the pipe immediately without incrementing `TIMEOUTS`.
#[cfg(windows)]
pub fn escape_pending_key() {
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        let close = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            escape_pending_key_conn(&mut link.core, &mut port)
        };
        if close {
            *slot = None;
        }
    });
}

/// True iff keys are in flight on this thread's connection.
#[cfg(windows)]
pub fn has_pending_key() -> bool {
    try_with_link(|cell| {
        cell.try_borrow().ok().is_some_and(|slot| slot.as_ref().is_some_and(|l| !l.core.inflight.is_empty()))
    })
    .unwrap_or(false)
}

/// The virtual key of the front key in flight.
#[cfg(windows)]
pub(crate) fn front_key() -> Option<u32> {
    try_with_link(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().and_then(|l| l.core.inflight.front().map(InflightKey::key_code)))).ok().flatten()
}

/// How many keys are in flight on this thread's connection.
#[cfg(windows)]
pub(crate) fn keys_in_flight() -> usize {
    try_with_link(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().map(|l| l.core.inflight.len())).unwrap_or(0)).unwrap_or(0)
}

/// `ConnState::inflight_owner_ctx` of this thread's connection.
#[cfg(windows)]
pub(crate) fn inflight_owner_ctx() -> Option<u64> {
    try_with_link(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().and_then(|l| l.core.inflight_owner_ctx()))).ok().flatten()
}

/// `ConnState::letters_pick` of this thread's connection.
#[cfg(windows)]
pub(crate) fn letters_pick() -> bool {
    try_with_link(|cell| cell.try_borrow().ok().is_some_and(|slot| slot.as_ref().is_some_and(|l| l.core.letters_pick))).unwrap_or(false)
}

/// `ConnState::marked` of this thread's connection, or of the last one when there is none now.
#[cfg(windows)]
pub(crate) fn marked() -> bool {
    let before = || MARKED_BEFORE.try_with(Cell::get).unwrap_or(false);
    try_with_link(|cell| cell.try_borrow().ok().is_some_and(|slot| slot.as_ref().map_or_else(before, |l| l.core.marked))).unwrap_or(false)
}

/// `ConnState::may_be_marked` of this thread's connection.
#[cfg(windows)]
pub(crate) fn may_be_marked(composing: bool) -> bool {
    try_with_link(|cell| cell.try_borrow().ok().is_some_and(|slot| slot.as_ref().is_some_and(|l| l.core.may_be_marked(composing)))).unwrap_or(false)
}

/// Moves the keys in flight into `link.late` on a focus change or a release, so that what is asked next skips their answers.
#[cfg(windows)]
pub fn transfer_pending_to_late() {
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        let close = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            transfer_pending_to_late_conn(&mut link.core, &mut port)
        };
        if close {
            *slot = None;
        }
    });
}

/// Switches engine ASCII mode (`T_SET_ASCII`) for an open composition in `ctx` (WIN-W3 §1.2).
/// Routes through `call_msg` so `version_mismatch` output sanitization and `EV_WAIT` apply.
/// Never reconnects/retries on write failure because the host's composition state is gone if the pipe dropped.
#[cfg(windows)]
pub fn set_ascii(ctx: u64, on: bool) -> Reply {
    if blocked() {
        return Reply::Pass;
    }
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Reply::Pass };
        let Some(link) = slot.as_mut() else { return Reply::Pass };
        // ponytail: `true` as in `pick` (WIN-PICK-LEARN-1).
        match call_msg(link, ClientMsg::SetAscii { ctx, on, allow_learning: true }) {
            Ok((o, keep)) => {
                if !keep {
                    *slot = None;
                }
                Reply::Out(o)
            }
            Err(Step::Behind) => Reply::Pending,
            Err(step) => {
                *slot = None;
                match step {
                    Step::Behind => {}
                    Step::Write(e) | Step::Read { code: e, .. } => failed(e),
                    Step::Answer(m) => refused(&m),
                }
                Reply::Pass
            }
        }
    })
    .unwrap_or(Reply::Pass)
}

/// Switches per-context full-width state (`T_SET_FULL_WIDTH`, PROTO 18; `WIN-S1-FW-CAPSHIFT-1`).
/// Connects if needed; NEVER overwrites `ConnState.composing` (`SEC-05`).
#[cfg(windows)]
pub fn set_full_width(ctx: u64, on: bool) -> Reply {
    if blocked() {
        return Reply::Pass;
    }
    let Some(me) = me() else { return Reply::Pass };
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return Reply::Pass };
        if slot.is_none() {
            *slot = connect(me);
        }
        let Some(link) = slot.as_mut() else { return Reply::Pass };
        let res = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            if on {
                link.core.unqueue_fw_clear(ctx);
            }
            if !link.core.flush_fw_clears(&mut port) {
                Err(Step::Write(ERR_BAD_DATA))
            } else {
                set_full_width_conn(&mut link.core, &mut port, ctx, on)
            }
        };
        match res {
            Ok((o, keep)) => {
                if !keep {
                    *slot = None;
                }
                Reply::Out(o)
            }
            Err(Step::Behind) => Reply::Pending,
            Err(step) => {
                *slot = None;
                match step {
                    Step::Behind => {}
                    Step::Write(e) | Step::Read { code: e, .. } => failed(e),
                    Step::Answer(m) => refused(&m),
                }
                Reply::Pass
            }
        }
    })
    .unwrap_or(Reply::Pass)
}

/// Clears or updates `ctx` full-width on the host ONLY if a live pipe connection is already open
/// (used by `OnUninitDocumentMgr` / `OnPopContext` cleanup so document teardown never spawns or connects
/// the host; `SEC-02`). If a `PendingKey` is in flight, defers `on == false` clears until recovery completes.
#[cfg(windows)]
pub fn set_full_width_if_connected(ctx: u64, on: bool) {
    if blocked() {
        return;
    }
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        let keep = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            set_full_width_if_connected_conn(&mut link.core, &mut port, ctx, on)
        };
        if !keep {
            *slot = None;
        }
    });
}

/// Queues a host `SetFullWidth { ctx, on: false }` clear without performing pipe I/O
/// (safe to call inside `DoEditSession` on `FullWidthTracker` FIFO eviction).
#[cfg(windows)]
pub fn queue_full_width_clear(ctx: u64) {
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        if !link.core.queue_fw_clear(ctx) {
            *slot = None;
        }
    });
}

/// Cancels any stale queued `SetFullWidth { ctx, on: false }` clear without pipe I/O
/// when `ctx` re-adopts `full_width = true` from a normal key reply.
#[cfg(windows)]
pub fn unqueue_full_width_clear(ctx: u64) {
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        link.core.unqueue_fw_clear(ctx);
    });
}

/// True iff queued host full-width clears exist and are ready to flush outside `DoEditSession`
/// (no active `PendingKey` and no owed `Late` answers).
#[cfg(windows)]
pub fn has_pending_fw_clears() -> bool {
    try_with_link(|cell| {
        cell.try_borrow().ok().is_some_and(|slot| {
            slot.as_ref().is_some_and(|l| {
                !l.core.pending_fw_clears.is_empty() && l.core.inflight.is_empty() && l.core.late.is_empty()
            })
        })
    })
    .unwrap_or(false)
}

/// Flushes queued `SetFullWidth { ctx, on: false }` clears strictly outside `DoEditSession` when connected,
/// no `PendingKey` is in flight, and no owed `Late` answers remain.
#[cfg(windows)]
pub fn flush_pending_full_width_clears() {
    if blocked() {
        return;
    }
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        let keep = {
            let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
            link.core.flush_fw_clears(&mut port)
        };
        if !keep {
            *slot = None;
        }
    });
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) trait ShiftTapConfigPort {
    fn blocked(&self) -> bool;
    fn peek_alive(&self, core: &ConnState) -> bool;
    fn get_config(&mut self, core: &mut ConnState) -> bool;
    fn connect_existing(&mut self) -> Option<ConnState>;
}

/// Non-spawning config refresh for lone-Shift release:
/// - If `slot` is connected and alive, refreshes via `get_config` (40 ms timeout); on dead pipe or
///   failed `get_config`, drops `slot` and tries `connect_existing` once.
/// - If `slot` is `None` (fresh window or 60 s idle close), connects to an ALREADY running host
///   via `connect_existing` (never launches `shanjie-host.exe` / `CreateProcessW`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn config_for_shift_tap_conn(
    slot: &mut Option<ConnState>,
    port: &mut impl ShiftTapConfigPort,
) -> Option<ClientConfig> {
    if port.blocked() {
        return None;
    }
    if let Some(core) = slot.as_mut() {
        if !core.inflight.is_empty() {
            return Some(core.config);
        }
        if !port.peek_alive(core) || !port.get_config(core) {
            *slot = None;
        }
    }
    if slot.is_none() && !port.blocked() {
        *slot = port.connect_existing();
    }
    slot.as_ref().map(|c| c.config)
}

/// Refreshes this thread's cached `ClientConfig` from the host if already connected (WIN-W1 §1.2, W1-05).
/// Called from `OnSetThreadFocus` and `OnSetFocus` when no composition is open. 40 ms timeout; never opens
/// a new connection, never starts the host, and never trips the key circuit breaker.
#[cfg(windows)]
pub fn get_config() {
    if blocked() {
        return;
    }
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(link) = slot.as_mut() else { return };
        if !get_config_on(link) {
            *slot = None;
        }
    });
}

/// Non-spawning `ClientConfig` refresh used on lone-Shift key-up (`handle_shift_up`).
/// Never calls `launch()` / `CreateProcessW` and never trips the key circuit breaker when the host
/// is not running, while still picking up `ShiftToggle`/`ShiftSide` flips after 60 s idle disconnects.
#[cfg(windows)]
pub fn config_for_shift_tap() -> Option<ClientConfig> {
    if blocked() {
        return None;
    }
    let me = me()?;
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return None };
        if let Some(link) = slot.as_mut() {
            if !link.core.inflight.is_empty() {
                return Some(link.core.config);
            }
            // SAFETY: a pipe handle this connection owns; no buffers.
            let alive = unsafe { PeekNamedPipe(link.pipe.handle(), None, 0, None, None, None) }.is_ok();
            if !alive || !get_config_on(link) {
                *slot = None;
            }
        }
        if slot.is_none() && !blocked() {
            *slot = connect_existing(me);
        }
        slot.as_ref().map(|l| l.core.config)
    })
    .ok()
    .flatten()
}

/// One poll for the rerank of the composition in `ctx` (docs/spec/windows-tip.md §5.4), from an asynchronous edit session: `acked` is the number of the last snapshot written.
/// Never connects and never starts the host: with no connection (or the client blocked) there is nothing to ask, and the next key deals with that (§5.6).
/// - No byte of the answer within `POLL_MS`: `TimedOut`. The connection stays, the circuit breaker does not count it, the late answer is dropped later.
/// - The answer cut off part-way, a failed write, a malformed message, a broken pipe, an answer of another type: `Failed`, the connection is closed.
/// The snapshot's own checks (`proto::snapshot_ok`) are the caller's (`poll::Poller::session`).
#[cfg(windows)]
pub fn poll(ctx: u64, acked: u64) -> Asked {
    const NOTHING: Asked = Asked::Idle { pending: false, pred_pending: false };
    if blocked() {
        return NOTHING;
    }
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return NOTHING };
        let Some(link) = slot.as_mut() else { return NOTHING };
        let asked = poll_on(link, ctx, acked);
        if matches!(asked, Asked::Failed) {
            *slot = None;
        }
        asked
    })
    .unwrap_or(NOTHING)
}

#[cfg(windows)]
fn poll_on(link: &mut Link, ctx: u64, acked: u64) -> Asked {
    let mut port = WinPort { pipe: &link.pipe, last: &mut link.last };
    poll_conn(&mut link.core, &mut port, ctx, acked)
}

/// One `Poll` and its `Polled` on any `ClientPort` (the Windows pipe, the Linux socket of LINUX-C5): the body of `poll` without
/// the thread's connection slot. Its failures are noted (event 62) but never counted by the circuit breaker.
///
/// With a key in flight nothing is sent: that key's answer would come first and be taken for this one's. The host is `Running`, the caller asks again.
pub(crate) fn poll_conn(core: &mut ConnState, port: &mut impl ClientPort, ctx: u64, acked: u64) -> Asked {
    if !core.inflight.is_empty() {
        return Asked::Running;
    }
    let deadline_ms = port.now_ms().saturating_add(POLL_MS);
    // A poll's failures are noted (event 62) but never counted by the circuit breaker: that is for keys.
    let seq = match core.send(port, &ClientMsg::Poll { ctx, snap: acked }, deadline_ms) {
        Ok(seq) => seq,
        Err(e) => {
            port.diag_value(timing::EV_IO_FAILED, u64::from(e));
            return Asked::Failed;
        }
    };
    match core.answer_counted(port, seq, deadline_ms) {
        Ok(ServerMsg::Polled(p)) => {
            if p.config_gen != core.config.config_gen && !core.get_config_on(port) {
                return Asked::Failed;
            }
            let pred_pending = !core.version_mismatch && p.pred_pending;
            match p.what {
                PollResult::Snapshot { snap, mut out } => {
                    if !poll_snapshot_allowed(core.config.layout, &out) {
                        return Asked::Failed;
                    }
                    if core.version_mismatch {
                        sanitize_mismatched_out(&mut out);
                    }
                    Asked::Snapshot { snap, out, pending: p.pending, pred_pending }
                }
                PollResult::Idle => Asked::Idle { pending: p.pending, pred_pending },
                PollResult::Running => {
                    if core.version_mismatch && !p.pending {
                        Asked::Idle { pending: false, pred_pending: false }
                    } else {
                        Asked::Running
                    }
                }
            }
        }
        Ok(m) => {
            port.on_refused(&m);
            Asked::Failed
        }
        Err((code, read)) => {
            port.diag_value(timing::EV_IO_FAILED, u64::from(code));
            if code == ERR_TIMEOUT_CODE && core.late.timed_out(seq, read) {
                Asked::TimedOut
            } else {
                Asked::Failed
            }
        }
    }
}

/// Called from `OnTestKeyDown` with an empty composition (§5.4): makes sure this thread has a working connection, connecting (and
/// starting the host when the pipe is missing and this process may) as `key` would. `false` means the key must pass through, and
/// `OnTestKeyDown` must say so itself: in an IMM32 (CUAS) host such as the Run dialog, a key `OnTestKeyDown` claimed reaches the app
/// as `VK_PROCESSKEY` and is lost when `OnKeyDown` then lets it go (seen in the VM: the passed-through `s` never appeared).
#[cfg(windows)]
pub fn ready() -> bool {
    if blocked() {
        return false;
    }
    let Some(me) = me() else { return false };
    try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return false };
        // A connection kept from an earlier key may point at a host that has since ended: a broken pipe fails a zero-byte peek at
        // once (no wait), so it is dropped and a new one made here, before the key is claimed.
        // SAFETY: a pipe handle this connection owns; no buffers.
        if slot.as_ref().is_some_and(|l| unsafe { PeekNamedPipe(l.pipe.handle(), None, 0, None, None, None) }.is_err()) {
            *slot = None;
        }
        if slot.is_none() {
            *slot = connect(me);
        }
        slot.is_some()
    })
    .unwrap_or(false)
}

/// The key scheme of this thread's live connection (from its `Welcome` or latest `T_CONFIG`), or `None` when not connected.
#[cfg(windows)]
#[allow(dead_code)]
pub fn scheme() -> Option<u8> {
    try_with_link(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().map(|l| l.core.config.key_scheme))).ok().flatten()
}

/// The latest `ClientConfig` cached on this thread's live connection (for W2–W8 consumers).
#[cfg(windows)]
pub fn config() -> Option<ClientConfig> {
    try_with_link(|cell| cell.try_borrow().ok().and_then(|slot| slot.as_ref().map(|l| l.core.config))).ok().flatten()
}

/// The live connection's `ClientConfig` if connected, else the most recent sanitized `ClientConfig` observed on this thread
/// (preserves `cjk_spacing` / `shift_toggle` across 60 s idle pipe closes without waking the host).
#[cfg(windows)]
pub fn last_config() -> Option<ClientConfig> {
    config().or_else(|| LAST_CONFIG.try_with(|c| c.try_borrow().ok().and_then(|g| *g)).ok().flatten())
}

/// True iff this thread's live connection observed `Welcome.build_hash != proto::BUILD_HASH`.
#[cfg(windows)]
pub fn version_mismatch() -> bool {
    try_with_link(|cell| {
        cell.try_borrow()
            .ok()
            .is_some_and(|slot| slot.as_ref().is_some_and(|l| l.core.version_mismatch))
    })
    .unwrap_or(false)
}

/// For the tests of the text service: this thread's connection, with `n` keys (`A`, seqs 1 to `n`) of `ctx` in flight. Returns the host's end.
#[cfg(all(windows, test))]
pub(crate) fn test_link_with_keys(ctx: u64, n: u64) -> Pipe {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let (server, client) = tests::pair(&format!("keys{}", COUNT.fetch_add(1, Ordering::Relaxed)));
    let mut link = tests::link(client);
    link.core.seq = n;
    for seq in 1..=n {
        let meta = PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 0 };
        assert!(link.core.inflight.push(InflightKey::new(seq, now_ms() + PENDING_KEY_TIMEOUT_MS, timing::now_us(), ctx, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, &meta)));
    }
    with_link(|cell| *cell.borrow_mut() = Some(Box::new(link)));
    server
}

/// For the tests of the text service: a new connection of this thread, as `connect` makes it, to a host that knows nothing yet. Returns the host's end.
#[cfg(all(windows, test))]
pub(crate) fn test_new_host() -> Pipe {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let (server, client) = tests::pair(&format!("new{}", COUNT.fetch_add(1, Ordering::Relaxed)));
    with_link(|cell| *cell.borrow_mut() = Some(Box::new(Link::after_the_last(client))));
    server
}

/// For a test that lets keys run out of their time: the count of timeouts and the breaker are the whole process's, so no other test that counts them
/// runs meanwhile, and both are back at zero when the value goes. Two timeouts under one guard would open the breaker for every test beside it.
#[cfg(all(windows, test))]
pub(crate) fn test_timeouts() -> impl Drop {
    struct Both(#[allow(dead_code)] tests::ResetBreakerGuard, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Both {
        fn drop(&mut self) {}
    }
    Both(tests::ResetBreakerGuard, tests::TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The keys in flight on this thread's connection are out of time.
#[cfg(all(windows, test))]
pub(crate) fn test_expire_keys() {
    with_link(|cell| cell.borrow_mut().as_mut().unwrap().core.inflight.keys.iter_mut().for_each(|k| k.deadline_ms = 0));
}

#[cfg(all(windows, test))]
pub(crate) fn set_test_last_config(cfg: Option<ClientConfig>) {
    let _ = LAST_CONFIG.try_with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            *g = cfg;
        }
    });
}

/// A message without an answer (`Release`, `Reset`); a failed write closes the connection.
#[cfg(windows)]
fn tell(m: ClientMsg) {
    let _ = try_with_link(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let ok = match slot.as_mut() {
            Some(link) => {
                let sent = link.send(&m, Instant::now() + REPLY).is_ok();
                link.core.composing = false;
                link.last = Instant::now();
                sent
            }
            None => true,
        };
        if !ok {
            *slot = None;
        }
    });
}

/// This instance's composition in `ctx` ended (focus moved, `Deactivate`, the app ended it, a failed edit): the host drops it if this
/// connection and `ctx` still own its engine. Any active `PendingKey` seq is transferred to `Late` first so subsequent `GetConfig` skips it.
#[cfg(windows)]
pub fn release(ctx: u64) {
    transfer_pending_to_late();
    tell(ClientMsg::Release { ctx });
}

/// After a caught panic: the host resets whatever this connection owns, and the connection is closed (an exchange may have been cut
/// in the middle). Zero-TLS fast-exit when `attempted()` is false (S5-SECURE F1).
#[cfg(windows)]
pub fn reset_after_panic() {
    if !attempted() {
        return;
    }
    tell(ClientMsg::Reset { ctx: 0 });
    close();
}

/// `Deactivate`: this thread's connection closes.
#[cfg(windows)]
pub fn close() {
    let _ = try_with_link(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

/// The idle check (a thread timer: it runs on this UI thread, from its message loop). It never waits and never runs inside a key's
/// exchange (the link is borrowed then).
#[cfg(windows)]
unsafe extern "system" fn idle_tick(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    guard::run(
        (),
        || {
            let _ = try_with_link(|cell| {
                let Ok(mut slot) = cell.try_borrow_mut() else { return };
                match slot.as_ref() {
                    Some(l) if l.timer == id => {
                        if l.core.may_idle_close() && l.last.elapsed() >= IDLE {
                            *slot = None;
                        }
                    }
                    // A timer whose connection is gone.
                    _ => {
                        // SAFETY: a timer of this thread.
                        unsafe {
                            let _ = KillTimer(None, id);
                        }
                    }
                }
            });
        },
        || {},
    );
}

// ---- connecting ----

/// Opens the pipe exactly as §5.5 items 2 and 3 say (access and impersonation level). The Win32 code on failure.
#[cfg(windows)]
pub fn open(name: &[u16]) -> Result<Pipe, u32> {
    // SAFETY: `name` is NUL-terminated.
    let h = unsafe { CreateFileW(PCWSTR(name.as_ptr()), PIPE_ACCESS, FILE_SHARE_MODE(0), None, OPEN_EXISTING, PIPE_FLAGS, None) }.map_err(|e| pipeio::win32(&e))?;
    Pipe::new(h).ok_or(ERR_BAD_DATA)
}

#[cfg(windows)]
fn handshake(link: &mut Link, pid: u32, tid: u32) -> bool {
    let deadline = Instant::now() + REPLY;
    let hello = ClientMsg::Hello { build_hash: proto::BUILD_HASH, pid, tid, app_id: appinfo::hello_app_id() };
    match link.send(&hello, deadline).and_then(|seq| link.answer(seq, deadline)) {
        Ok(ServerMsg::Welcome { build_hash, config }) => {
            let (cfg, mismatch) = apply_welcome(build_hash, config);
            link.core.version_mismatch = mismatch;
            link.core.config = cfg;
            cache_last_config(cfg);
            if mismatch {
                emit_build_mismatch_diag();
            }
            true
        }
        Ok(m) => {
            refused(&m);
            false
        }
        Err(e) => {
            failed(e);
            false
        }
    }
}

#[cfg(windows)]
fn connect(me: &Me) -> Option<Box<Link>> {
    connect_inner(me, true)
}

#[cfg(windows)]
fn connect_existing(me: &Me) -> Option<Box<Link>> {
    connect_inner(me, false)
}

#[cfg(windows)]
fn connect_inner(me: &Me, allow_launch: bool) -> Option<Box<Link>> {
    if !me.may_connect {
        passed(pass::NO_CONNECT);
        return None;
    }
    let pipe = match open(&me.pipe) {
        Ok(p) => p,
        Err(e) if e == ERROR_FILE_NOT_FOUND.0 => {
            if allow_launch {
                launch(me);
            }
            return None;
        }
        Err(e) if e == ERROR_PIPE_BUSY.0 => {
            passed(pass::PIPE_BUSY);
            return None;
        }
        // ERROR_ACCESS_DENIED for a sandbox the DACL does not let in, among others.
        Err(e) => {
            failed(e);
            return None;
        }
    };
    if !server_ok(me, pipe.handle()) {
        passed(pass::SERVER_CHECK);
        return None;
    }
    let mut link = Box::new(Link::after_the_last(pipe));
    // SAFETY: plain queries.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    if !handshake(&mut link, pid, tid) {
        return None;
    }
    // SEC-05: advance connection generation on connect as well as on `Link::drop`.
    bump_conn_gen();
    ATTEMPTED.store(true, Ordering::Release);
    // SAFETY: a thread timer; its procedure is guarded and this DLL never unloads once `attempted`.
    link.timer = unsafe { SetTimer(None, 0, IDLE_TICK_MS, Some(idle_tick)) };
    Some(link)
}

/// The pipe's owner SID, from the handle alone.
#[cfg(windows)]
fn pipe_owner(h: HANDLE) -> Option<Vec<u8>> {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid out pointers; the descriptor is LocalAlloc memory, freed after the SID is copied out of it.
    unsafe {
        if GetSecurityInfo(h, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut sd)) != ERROR_SUCCESS {
            return None;
        }
        let b = token::sid_bytes(owner);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        b
    }
}

/// §5.5 item 1: (a) the pipe's owner is this user and the server is in this session (every client, AppContainer included);
/// (b) outside an AppContainer, the server process's token is this user at exactly Medium, not an AppContainer, not restricted; (c)
/// its image is the `shanjie-host.exe` beside this DLL, as a supplement. An AppContainer cannot open the server process, so it gets
/// (a) only: the residual risk §5.5 item 1 accepts.
#[cfg(windows)]
fn server_ok(me: &Me, h: HANDLE) -> bool {
    let mut session = u32::MAX;
    // SAFETY: valid out pointer.
    let same_session = unsafe { GetNamedPipeServerSessionId(h, &mut session) }.is_ok() && session == me.facts.session;
    if !same_session || pipe_owner(h).as_deref() != Some(me.facts.user.as_slice()) {
        return false;
    }
    if me.facts.app_container.is_some() {
        return true;
    }
    let mut pid = 0u32;
    // SAFETY: valid out pointer.
    if unsafe { GetNamedPipeServerProcessId(h, &mut pid) }.is_err() {
        return false;
    }
    // SAFETY: a query-only handle, closed below.
    let Ok(p) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
    let ok = server_token_ok(me, p) && image_ok(me, p);
    // SAFETY: opened above.
    unsafe {
        let _ = CloseHandle(p);
    }
    ok
}

#[cfg(windows)]
fn server_token_ok(me: &Me, p: HANDLE) -> bool {
    let mut t = HANDLE::default();
    // SAFETY: valid out pointer; the token is closed below.
    if unsafe { OpenProcessToken(p, TOKEN_QUERY, &mut t) }.is_err() {
        return false;
    }
    let f = token::facts(t);
    // SAFETY: opened above.
    unsafe {
        let _ = CloseHandle(t);
    }
    f.is_some_and(|f| f.user == me.facts.user && f.integrity == token::MEDIUM_RID && f.app_container.is_none() && !f.restricted)
}

/// Win32 path, compared ordinally without case; a path that cannot be read fails.
#[cfg(windows)]
fn image_ok(me: &Me, p: HANDLE) -> bool {
    let mut buf = vec![0u16; 32_768];
    let mut n = buf.len() as u32;
    // SAFETY: `buf` holds `n` units.
    if unsafe { QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n) }.is_err() {
        return false;
    }
    let want: Vec<u16> = me.host.as_os_str().encode_wide().collect();
    // SAFETY: two live slices.
    unsafe { CompareStringOrdinal(&buf[..n as usize], &want, true) == CSTR_EQUAL }
}

// ---- starting the host (§5.2) ----

#[cfg(windows)]
struct Launched {
    at: Instant,
    /// The process handle (as a number, so the state can sit in a static) of a start that succeeded.
    process: Option<isize>,
    noted_missing: bool,
}

#[cfg(windows)]
static LAUNCH: Mutex<Option<Launched>> = Mutex::new(None);

/// The pipe is not there. Starts the host when this process may, without waiting: this key passes through either way. One start at a
/// time per process (`try_lock`), at most one per 10 s.
#[cfg(windows)]
fn launch(me: &Me) {
    if !me.may_launch {
        passed(pass::NOT_ELIGIBLE);
        return;
    }
    let Ok(mut g) = LAUNCH.try_lock() else {
        passed(pass::BACKOFF);
        return;
    };
    if let Some(l) = g.as_mut() {
        if let Some(h) = l.process {
            // SAFETY: a process handle this process owns; a zero wait.
            let exited = unsafe { WaitForSingleObject(HANDLE(h as *mut _), 0) } == WAIT_OBJECT_0;
            if !l.noted_missing && (exited || l.at.elapsed() >= STILL_MISSING) {
                l.noted_missing = true;
                passed(pass::STILL_MISSING);
            }
        }
        if l.at.elapsed() < BACKOFF {
            passed(pass::BACKOFF);
            return;
        }
    }
    let process = spawn(me);
    match process {
        Some(_) => timing::diag(timing::EV_LAUNCHED),
        None => passed(pass::LAUNCH_FAILED),
    }
    if let Some(old) = g.take().and_then(|l| l.process) {
        // SAFETY: the handle of the previous start, closed once.
        unsafe {
            let _ = CloseHandle(HANDLE(old as *mut _));
        }
    }
    *g = Some(Launched { at: Instant::now(), process, noted_missing: false });
}

#[cfg(windows)]
fn wide_nul(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// `SystemRoot=<Windows folder>` and nothing else: no `PATH`, `__COMPAT_LAYER` or `RUST_*` of the host app reaches the host.
#[cfg(windows)]
fn minimal_environment() -> Option<Vec<u16>> {
    let mut dir = vec![0u16; 512];
    // SAFETY: `dir` is a live buffer.
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
    if n == 0 || n >= dir.len() {
        return None;
    }
    let mut env: Vec<u16> = "SystemRoot=".encode_utf16().collect();
    env.extend_from_slice(&dir[..n]);
    env.extend_from_slice(&[0, 0]);
    Some(env)
}

/// `CreateProcessW` of §5.2: the absolute path beside this DLL, a quoted command line with one fixed flag, the install folder
/// as the working directory, the minimal environment, only an inheritable NUL handle as the three standard handles (the handle list
/// lets nothing else through), no window, detached, out of the app's job: a job that refuses breakaway makes this fail, and then the
/// host is not started at all. The process handle on success.
#[cfg(windows)]
fn spawn(me: &Me) -> Option<isize> {
    let app = wide_nul(me.host.as_os_str());
    let quote = u16::from(b'"');
    let mut cmd: Vec<u16> = std::iter::once(quote).chain(me.host.as_os_str().encode_wide()).chain([quote]).chain(format!(" {HOST_FLAG}").encode_utf16()).chain([0]).collect();
    let dir = wide_nul(me.dir.as_os_str());
    let env = minimal_environment()?;
    let nul_name: Vec<u16> = "NUL".encode_utf16().chain([0]).collect();
    let inherit = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
    // SAFETY: plain calls with live, NUL-terminated buffers; every handle and the attribute list are released before returning.
    unsafe {
        let nul = CreateFileW(PCWSTR(nul_name.as_ptr()), (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0, FILE_SHARE_READ | FILE_SHARE_WRITE, Some(&inherit), OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        // usize elements: the list is pointer-aligned.
        let mut list_buf = vec![0usize; size.div_ceil(std::mem::size_of::<usize>()).max(1)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(list_buf.as_mut_ptr().cast());
        let mut pi = PROCESS_INFORMATION::default();
        let handles = [nul];
        let started = InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).is_ok() && {
            let ok = UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, Some(handles.as_ptr().cast()), std::mem::size_of_val(&handles), None, None).is_ok()
                && {
                    let si = STARTUPINFOEXW {
                        StartupInfo: STARTUPINFOW {
                            cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                            dwFlags: STARTF_USESTDHANDLES,
                            hStdInput: nul,
                            hStdOutput: nul,
                            hStdError: nul,
                            ..Default::default()
                        },
                        lpAttributeList: list,
                    };
                    let flags = CREATE_NO_WINDOW | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | NORMAL_PRIORITY_CLASS;
                    CreateProcessW(PCWSTR(app.as_ptr()), Some(PWSTR(cmd.as_mut_ptr())), None, None, true, flags, Some(env.as_ptr().cast()), PCWSTR(dir.as_ptr()), &si.StartupInfo, &mut pi)
                        .is_ok()
                };
            DeleteProcThreadAttributeList(list);
            ok
        };
        let _ = CloseHandle(nul);
        if !started {
            return None;
        }
        let _ = CloseHandle(pi.hThread);
        Some(pi.hProcess.0 as isize)
    }
}

#[cfg(all(windows, test))]
mod tests {
    //! §5.5 item 3 (§5.11 item 10): a test server impersonates a client opened with the production `open`, and the
    //! impersonation level it gets is `SecurityIdentification`.
    use super::open;
    use crate::pipeio::{self, Pipe};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows::Win32::Security::{GetTokenInformation, RevertToSelf, SecurityIdentification, TokenImpersonationLevel, SECURITY_IMPERSONATION_LEVEL, TOKEN_QUERY};
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
    use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    #[test]
    fn the_host_can_only_identify_the_client() {
        let name: Vec<u16> = format!(r"\\.\pipe\shanjie-test-sqos-{}", std::process::id()).encode_utf16().chain([0]).collect();
        // SAFETY: plain calls; the handles are owned by `Pipe`.
        let server = unsafe {
            let h = CreateNamedPipeW(PCWSTR(name.as_ptr()), PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 4096, 4096, 0, None);
            assert!(h != INVALID_HANDLE_VALUE, "test pipe created");
            Pipe::new(h).expect("event")
        };
        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            let c = open(&client_name).expect("the production open reaches the test pipe");
            c.write_all(&[7], Some(Instant::now() + Duration::from_secs(5))).expect("one byte written");
            let mut done = [0u8; 1];
            let _ = c.read_exact(&mut done, Some(Instant::now() + Duration::from_secs(5)));
        });
        // SAFETY: `ov` stays alive until the connect has completed (a pending one is waited for with bWait = TRUE).
        unsafe {
            let mut ov = OVERLAPPED { hEvent: server.event(), ..Default::default() };
            if let Err(e) = ConnectNamedPipe(server.handle(), Some(&mut ov)) {
                if pipeio::win32(&e) == ERROR_IO_PENDING.0 {
                    let mut n = 0u32;
                    GetOverlappedResult(server.handle(), &ov, &mut n, true).expect("client connected");
                } else {
                    assert!(pipeio::win32(&e) == ERROR_PIPE_CONNECTED.0, "client connected");
                }
            }
        }
        // A pipe server can impersonate only after it has read from the client.
        let mut b = [0u8; 1];
        server.read_exact(&mut b, Some(Instant::now() + Duration::from_secs(5))).expect("byte read");
        let mut level = SECURITY_IMPERSONATION_LEVEL(-1);
        // SAFETY: impersonation is reverted before anything else runs on this thread.
        unsafe {
            ImpersonateNamedPipeClient(server.handle()).expect("impersonate");
            let mut t = HANDLE::default();
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut t);
            let mut len = 0u32;
            let read = opened.is_ok() && GetTokenInformation(t, TokenImpersonationLevel, Some((&mut level as *mut SECURITY_IMPERSONATION_LEVEL).cast()), 4, &mut len).is_ok();
            if opened.is_ok() {
                let _ = CloseHandle(t);
            }
            RevertToSelf().expect("revert");
            assert!(read, "the impersonation token can be read with OpenAsSelf");
        }
        assert!(level == SecurityIdentification, "the client allows identification only");
        server.write_all(&[1], Some(Instant::now() + Duration::from_secs(5))).expect("release the client");
        client.join().expect("client thread");
    }

    /// A one-instance test pipe and the server's end of it, connected to a client opened with the production `open`.
    pub(super) fn pair(tag: &str) -> (Pipe, Pipe) {
        let name: Vec<u16> = format!(r"\\.\pipe\shanjie-test-{tag}-{}", std::process::id()).encode_utf16().chain([0]).collect();
        // SAFETY: plain calls; the handles are owned by `Pipe`; `ov` stays alive until the connect has completed.
        unsafe {
            let h = CreateNamedPipeW(PCWSTR(name.as_ptr()), PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 4096, 4096, 0, None);
            assert!(h != INVALID_HANDLE_VALUE, "test pipe created");
            let server = Pipe::new(h).expect("event");
            let mut ov = OVERLAPPED { hEvent: server.event(), ..Default::default() };
            let pending = ConnectNamedPipe(server.handle(), Some(&mut ov));
            let client = open(&name).expect("the production open reaches the test pipe");
            if let Err(e) = pending {
                if pipeio::win32(&e) == ERROR_IO_PENDING.0 {
                    let mut n = 0u32;
                    GetOverlappedResult(server.handle(), &ov, &mut n, true).expect("client connected");
                } else {
                    assert!(pipeio::win32(&e) == ERROR_PIPE_CONNECTED.0, "client connected");
                }
            }
            (server, client)
        }
    }

    fn soon() -> Option<Instant> {
        Some(Instant::now() + Duration::from_secs(5))
    }

    fn composition(text: &str, pending: bool) -> super::Out {
        let preedit: Vec<u16> = text.encode_utf16().collect();
        super::Out {
            config_gen: 0,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            cursor_utf16: preedit.len() as u32,
            preedit,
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
            candidates: vec![],
        }
    }

    pub(super) static TIMEOUTS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(super) struct ResetBreakerGuard;
    impl Drop for ResetBreakerGuard {
        fn drop(&mut self) {
            super::TIMEOUTS.store(0, std::sync::atomic::Ordering::Release);
            super::BREAKER_UNTIL.store(0, std::sync::atomic::Ordering::Release);
        }
    }

    pub(super) fn link(pipe: Pipe) -> super::Link {
        let mut core = super::ConnState::new();
        core.composing = true;
        super::Link { pipe, core, last: Instant::now(), timer: 0 }
    }

    /// docs/spec/windows-tip.md §5.6: a poll whose answer has not begun to arrive in 40 ms keeps the connection and is not counted by the circuit breaker; its late answer is
    /// dropped in front of the next key's answer, whose composition is then the right one.
    #[test]
    fn a_poll_that_times_out_with_nothing_read_keeps_the_connection_and_its_late_answer_is_dropped() {
        use super::{proto, Asked, ClientMsg, Key, PollResult, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("late");
        let mut l = link(client);
        let before = super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire);
        let t0 = Instant::now();
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::TimedOut), "no answer in time: a timeout, not a failure");
        let took = t0.elapsed();
        assert!(took >= Duration::from_millis(35) && took < Duration::from_millis(1000), "the poll has its own short deadline (40 ms)");
        assert!(super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire) == before, "the circuit breaker does not count a poll");
        let late = proto::encode_server(1, &ServerMsg::Polled(proto::Polled { config_gen: 0, pending: true, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: composition("我再", true) } })).unwrap();
        server.write_all(&late, soon()).expect("late answer written");
        server.write_all(&proto::encode_server(2, &ServerMsg::Out(composition("我再ㄋ", true))).unwrap(), soon()).expect("key answer written");
        match super::call(&mut l, 7, Key { kind: 1, ch: 's' as u32, modifiers: 0 }, true, &[]) {
            Ok((o, true)) => assert!(o.preedit == "我再ㄋ".encode_utf16().collect::<Vec<u16>>(), "the key's own answer is taken, the late one dropped"),
            _ => panic!("the key after a timed-out poll failed"),
        }
        let seq = l.send(&ClientMsg::Release { ctx: 7 }, Instant::now() + Duration::from_secs(1)).expect("write");
        assert!(seq == 3);
        server.write_all(&late, soon()).expect("written");
        assert!(l.answer(seq, Instant::now() + Duration::from_secs(1)).is_err(), "an old seq with nothing owed is malformed");
        let (_server2, client2) = pair("late2");
        assert!(matches!(link(client2).core.late.judge(1, 2), super::Seq::Bad), "the record of late answers does not outlive its connection");
    }

    #[test]
    fn a_poll_whose_answer_is_cut_off_part_way_fails_and_the_connection_is_closed() {
        use super::{proto, Asked, PollResult, ServerMsg, LINK};
        for cut in [1usize, 4, 26] {
            let (server, client) = pair(&format!("cut{cut}"));
            let f = proto::encode_server(1, &ServerMsg::Polled(proto::Polled { config_gen: 0, pending: true, pred_pending: false, what: PollResult::Running })).unwrap();
            assert!(f.len() == 27);
            server.write_all(&f[..cut], soon()).expect("part of an answer written");
            LINK.with(|cell| *cell.borrow_mut() = Some(Box::new(link(client))));
            assert!(matches!(super::poll(7, 0), Asked::Failed), "{cut} bytes read, then the deadline: a failure");
            assert!(LINK.with(|cell| cell.borrow().is_none()), "the connection is closed");
            assert!(matches!(super::poll(7, 0), Asked::Idle { pending: false, pred_pending: false }), "with no connection a poll asks nothing");
        }
    }

    #[test]
    fn a_poll_reads_polled_and_nothing_else() {
        use super::{proto, Asked, PollResult, ServerMsg};
        let (server, client) = pair("types");
        let mut l = link(client);
        for (seq, what) in [(1, PollResult::Running), (2, PollResult::Idle), (3, PollResult::Snapshot { snap: 3, out: composition("我再", true) })] {
            server.write_all(&proto::encode_server(seq, &ServerMsg::Polled(proto::Polled { config_gen: 0, pending: true, pred_pending: false, what })).unwrap(), soon()).expect("written");
        }
        let mut f = proto::encode_server(4, &ServerMsg::Busy).unwrap();
        f[6..8].copy_from_slice(&proto::T_PUSHED.to_le_bytes());
        server.write_all(&f, soon()).expect("written");
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::Running));
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::Idle { pending: true, pred_pending: false }));
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::Snapshot { snap: 3, pending: true, pred_pending: false, .. }));
        assert!(matches!(super::poll_on(&mut l, 7, 3), Asked::Failed), "T_PUSHED is malformed");
        assert!(matches!(super::poll(7, 0), Asked::Idle { pending: false, pred_pending: false }));
    }

    /// WIN-W1 §1.2 (W1-05): `config_gen` mismatch on `Out` triggers `T_GET_CONFIG` refresh,
    /// and a 40 ms timeout on `T_GET_CONFIG` keeps the connection without tripping the key breaker.
    #[test]
    fn config_gen_mismatch_refreshes_config_and_timeout_does_not_trip_breaker() {
        use super::{proto, ClientConfig, Key, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("cfg");
        let mut l = link(client);
        assert!(l.core.config.config_gen == 0 && l.core.config.key_scheme == 1);
        // 1. Key answer (seq 1) announces config_gen=2, followed by Config (seq 2) switching key_scheme to 0.
        let mut out_v2 = composition("你", false);
        out_v2.config_gen = 2;
        let cfg_v2 = ClientConfig { config_gen: 2, key_scheme: 0, ..ClientConfig::default() };
        server.write_all(&proto::encode_server(1, &ServerMsg::Out(out_v2)).unwrap(), soon()).expect("out written");
        server.write_all(&proto::encode_server(2, &ServerMsg::Config(cfg_v2)).unwrap(), soon()).expect("cfg written");
        let Ok((o, keep)) = super::call(&mut l, 7, Key { kind: 1, ch: 's' as u32, modifiers: 0 }, true, &[]) else { panic!("key call") };
        assert!(keep && o.config_gen == 2);
        assert!(l.core.config == cfg_v2 && l.core.config.key_scheme == 0, "ClientConfig updated on config_gen mismatch");

        // 2. Explicit get_config timeout with 0 bytes read keeps connection and leaves TIMEOUTS untouched.
        let before = super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire);
        assert!(super::get_config_on(&mut l), "0-byte timeout keeps link alive");
        assert!(super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire) == before, "circuit breaker not tripped by get_config");
    }

    #[test]
    fn handshake_with_mismatched_build_hash_marks_mismatch_and_sanitizes() {
        use super::{proto, Asked, ClientConfig, Key, PollResult, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("mismatch");
        let mut l = link(client);
        let mismatched_hash = proto::BUILD_HASH ^ 0xDEAD_BEEF_CAFE_BABEu64;
        let raw_cfg = ClientConfig {
            config_gen: 7,
            key_scheme: 0,
            layout: 1,
            candidate_vertical: false,
            prediction: true,
            english: true,
            ..ClientConfig::default()
        };
        server.write_all(&proto::encode_server(1, &ServerMsg::Welcome { build_hash: mismatched_hash, config: raw_cfg }).unwrap(), soon()).expect("welcome written");
        assert!(super::handshake(&mut l, 100, 200));
        assert!(l.core.version_mismatch, "mismatched build_hash must mark version_mismatch");
        assert!(l.core.config.candidate_vertical && !l.core.config.prediction && !l.core.config.english);
        assert!(l.core.config.key_scheme == 0 && l.core.config.layout == 1 && l.core.config.config_gen == 7);

        let mut expanded = composition("你", false);
        expanded.config_gen = 7;
        expanded.pred_pending = true;
        expanded.candidate_vertical = 1;
        expanded.candidate_columns = 3;
        expanded.candidate_selected = 15;
        expanded.candidate_total = 27;
        expanded.candidates = (0..27).map(|i| vec![0x4E00 + i as u16]).collect();
        expanded.english_run_utf16_len = 1;
        expanded.active_span_utf16_len = 1;
        expanded.unfinished_span_utf16_len = 1;
        assert!(proto::out_ok(&expanded));
        server.write_all(&proto::encode_server(2, &ServerMsg::Out(expanded)).unwrap(), soon()).expect("out written");
        let Ok((o, keep)) = super::call(&mut l, 7, Key { kind: 1, ch: 's' as u32, modifiers: 0 }, true, &[]) else { panic!("key call") };
        assert!(keep);
        assert!(proto::out_ok(&o));
        assert!(o.candidate_vertical == 1 && o.candidate_columns == 0);
        assert!(o.candidates.len() == 9 && o.candidate_selected == 8);
        assert!(!o.pred_pending && o.english_run_utf16_start == 0 && o.english_run_utf16_len == 0);
        assert!(o.active_span_utf16_start == 0 && o.active_span_utf16_len == 0);
        assert!(o.unfinished_span_utf16_start == 0 && o.unfinished_span_utf16_len == 0);

        // T_CONFIG refresh also sanitizes under version_mismatch == true.
        let raw_cfg_v2 = ClientConfig {
            config_gen: 8,
            key_scheme: 0,
            layout: 1,
            candidate_vertical: false,
            prediction: true,
            english: true,
            shift_toggle: true,
            shift_side: 2,
            browser_first_syllable: true,
            abbreviation: true,
            cjk_spacing: true,
            ..ClientConfig::default()
        };
        server.write_all(&proto::encode_server(3, &ServerMsg::Config(raw_cfg_v2)).unwrap(), soon()).expect("config written");
        assert!(super::get_config_on(&mut l));
        assert!(l.core.config.candidate_vertical && !l.core.config.prediction && !l.core.config.english);
        assert!(!l.core.config.shift_toggle && l.core.config.shift_side == 0);
        assert!(!l.core.config.browser_first_syllable && !l.core.config.abbreviation && !l.core.config.cjk_spacing);
        assert!(l.core.config.key_scheme == 0 && l.core.config.layout == 1 && l.core.config.config_gen == 8);

        // PollResult::Snapshot with passive prediction row sanitizes and remains snapshot_ok.
        let mut snap_out = composition("你", true);
        snap_out.config_gen = 8;
        snap_out.pred_pending = true;
        snap_out.candidate_selected = -1;
        snap_out.candidate_vertical = 2;
        snap_out.candidate_columns = 0;
        snap_out.candidate_first = 0;
        snap_out.candidate_total = 3;
        snap_out.candidates = (0..3).map(|i| vec![0x4E00 + i as u16]).collect();
        snap_out.english_run_utf16_len = 1;
        snap_out.active_span_utf16_len = 1;
        assert!(proto::snapshot_ok(&snap_out));
        server
            .write_all(
                &proto::encode_server(
                    4,
                    &ServerMsg::Polled(proto::Polled {
                        config_gen: 8,
                        pending: true,
                        pred_pending: true,
                        what: PollResult::Snapshot { snap: 1, out: snap_out },
                    }),
                )
                .unwrap(),
                soon(),
            )
            .expect("snapshot written");
        match super::poll_on(&mut l, 7, 0) {
            Asked::Snapshot { snap: 1, out, pending: true, pred_pending: false } => {
                assert!(proto::snapshot_ok(&out));
                assert!(out.candidates.is_empty() && out.candidate_selected == -1);
                assert!(out.candidate_first == 0 && out.candidate_total == 0);
                assert!(out.candidate_vertical == 0 && out.candidate_columns == 0);
                assert!(!out.pred_pending && out.english_run_utf16_start == 0 && out.english_run_utf16_len == 0);
                assert!(out.active_span_utf16_start == 0 && out.active_span_utf16_len == 0);
            }
            _ => panic!("expected sanitized Snapshot"),
        }

        // Under version_mismatch, poll_on clamps pred_pending to false on Idle and collapses
        // prediction-only Running (pending == false) to Idle, while keeping key Running alive.
        for (seq, pending, what) in [
            (5, false, PollResult::Idle),
            (6, false, PollResult::Running),
            (7, true, PollResult::Running),
        ] {
            server
                .write_all(
                    &proto::encode_server(
                        seq,
                        &ServerMsg::Polled(proto::Polled {
                            config_gen: 8,
                            pending,
                            pred_pending: true,
                            what,
                        }),
                    )
                    .unwrap(),
                    soon(),
                )
                .expect("polled written");
        }
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::Idle { pending: false, pred_pending: false }));
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::Idle { pending: false, pred_pending: false }));
        assert!(matches!(super::poll_on(&mut l, 7, 0), Asked::Running));
    }

    /// WIN-W2 §3.1: `client::pick` sends `T_PICK` over the live pipe without reconnecting/retrying on failure.
    #[test]
    fn pick_sends_t_pick_and_does_not_retry_on_failure() {
        use super::{proto, ClientMsg, Reply, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        struct ClearLink;
        impl Drop for ClearLink {
            fn drop(&mut self) {
                super::LINK.with(|cell| *cell.borrow_mut() = None);
            }
        }
        let _clear = ClearLink;

        let (server, client) = pair("pick");
        let l = link(client);
        super::LINK.with(|cell| *cell.borrow_mut() = Some(Box::new(l)));

        let reply_out = composition("你", false);
        server.write_all(&proto::encode_server(1, &ServerMsg::Out(reply_out)).unwrap(), soon()).expect("out written");
        match super::pick(7, 2) {
            Reply::Out(o) => assert!(o.ran && o.preedit == "你".encode_utf16().collect::<Vec<u16>>()),
            _ => panic!("pick did not return Out"),
        }
        let req_frame = server.read_frame(soon()).expect("server reads T_PICK request");
        // PROTO 10: the text service sends `allow_learning: true` (the host's own gate decides, as before; WIN-PICK-LEARN-1).
        assert!(matches!(proto::decode_client(&req_frame), Some((1, ClientMsg::Pick { ctx: 7, index: 2, allow_learning: true }))));
        // `client::set_ascii` likewise.
        server.write_all(&proto::encode_server(2, &ServerMsg::Out(composition("你", false))).unwrap(), soon()).expect("out written");
        assert!(matches!(super::set_ascii(7, true), Reply::Out(_)));
        let req_frame = server.read_frame(soon()).expect("server reads T_SET_ASCII request");
        assert!(matches!(proto::decode_client(&req_frame), Some((2, ClientMsg::SetAscii { ctx: 7, on: true, allow_learning: true }))));

        // Broken pipe: `client::pick` returns `Pass`, drops the dead link, and NEVER retries/reconnects.
        drop(server);
        assert!(matches!(super::pick(7, 0), Reply::Pass));
        assert!(super::LINK.with(|cell| cell.borrow().is_none()), "failed pick clears LINK without retrying");
    }

    #[test]
    fn menu_action_updates_config_and_zero_byte_timeout_preserves_link() {
        use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, MenuAction, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("menu-action");
        let soon = || Some(Instant::now() + Duration::from_secs(5));
        let mut l = link(client);

        // 1. Normal reply updates `l.core.config` and keeps the link.
        let updated = ClientConfig {
            config_gen: 12,
            prediction: false,
            rerank: false,
            app_chat_state: proto::APP_CHAT_CHAT,
            ..ClientConfig::default()
        };
        server
            .write_all(&proto::encode_server(1, &ServerMsg::Config(updated)).unwrap(), soon())
            .expect("config reply written");
        let (ok, keep) = super::menu_action_on(&mut l, MenuAction::TogglePrediction);
        assert!(ok.is_some() && keep, "normal Config reply succeeds and keeps link");
        assert_eq!(l.core.config.config_gen, 12);
        assert!(!l.core.config.prediction && !l.core.config.rerank);
        assert_eq!(l.core.config.app_chat_state, proto::APP_CHAT_CHAT);

        let req_frame = server.read_frame(soon()).expect("server reads T_MENU_ACTION request");
        assert!(matches!(
            proto::decode_client(&req_frame),
            Some((1, ClientMsg::MenuAction { action })) if action == MenuAction::TogglePrediction as u8
        ));

        // 2. 0-byte timeout (server does not answer within 40 ms): returns (None, true) and does NOT trip TIMEOUTS breaker.
        let before_timeouts = super::TIMEOUTS.load(std::sync::atomic::Ordering::Relaxed);
        let (ok2, keep2) = super::menu_action_on(&mut l, MenuAction::OpenSettings);
        assert!(ok2.is_none() && keep2, "0-byte 40ms timeout must preserve link");
        assert_eq!(
            super::TIMEOUTS.load(std::sync::atomic::Ordering::Relaxed),
            before_timeouts,
            "menu_action timeout must never increment key-path TIMEOUTS breaker"
        );
    }

    #[test]
    fn busy_retries_on_same_live_pipe_and_preserves_composition() {
        use super::{proto, ClientMsg, Key, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("busyok");
        let mut l = link(client);
        let left_ctx: Vec<u16> = "前文".encode_utf16().collect();
        // Simulate two transient `ServerMsg::Busy` replies (e.g. concurrent Poll/GetConfig holding SHARED),
        // followed by the real `Out` on seq 3 over the exact same live pipe.
        server.write_all(&proto::encode_server(1, &ServerMsg::Busy).unwrap(), soon()).expect("busy1");
        server.write_all(&proto::encode_server(2, &ServerMsg::Busy).unwrap(), soon()).expect("busy2");
        server.write_all(&proto::encode_server(3, &ServerMsg::Out(composition("ㄊㄚ", true))).unwrap(), soon()).expect("out3");
        match super::call(&mut l, 7, Key { kind: 1, ch: '8' as u32, modifiers: 0 }, true, &left_ctx) {
            Ok((o, true)) => {
                assert_eq!(o.preedit, "ㄊㄚ".encode_utf16().collect::<Vec<u16>>());
                assert_eq!(l.core.seq, 3, "retried on the same live pipe without tearing it down");
            }
            _ => panic!("expected retry after transient Busy to succeed"),
        }
        // Verify all three client attempts carried identical Key + left_context payloads.
        for expected_seq in 1..=3u64 {
            let frame = server.read_frame(soon()).expect("server reads retried Key frame");
            match proto::decode_client(&frame) {
                Some((seq, ClientMsg::Key { ctx, key, allow_learning, left_context })) => {
                    assert_eq!(seq, expected_seq);
                    assert_eq!(ctx, 7);
                    assert_eq!(key.kind, 1);
                    assert_eq!(key.ch, '8' as u32);
                    assert!(allow_learning);
                    assert_eq!(left_context, left_ctx);
                }
                _ => panic!("unexpected decoded client frame on retry seq {expected_seq}"),
            }
        }
    }

    #[test]
    fn persistent_busy_exhausts_within_reply_deadline() {
        use super::{proto, Key, ServerMsg, Step};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("busyfail");
        let mut l = link(client);
        let before_timeouts = super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire);
        let responder = std::thread::spawn(move || {
            for seq in 1..=64u64 {
                if server.read_frame(soon()).is_err() {
                    break;
                }
                if server.write_all(&proto::encode_server(seq, &ServerMsg::Busy).unwrap(), soon()).is_err() {
                    break;
                }
            }
        });
        let t0 = Instant::now();
        let res = super::call(&mut l, 7, Key { kind: 1, ch: '8' as u32, modifiers: 0 }, true, &[]);
        let took = t0.elapsed();
        drop(l);
        let _ = responder.join();
        assert!(matches!(res, Err(Step::Answer(ServerMsg::Busy))), "persistent Busy must return Step::Answer(Busy)");
        assert!(took < Duration::from_millis(1000), "persistent Busy must stay bounded by REPLY deadline, took {took:?}");
        assert_eq!(
            super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire),
            before_timeouts,
            "persistent Busy must never increment TIMEOUTS circuit breaker"
        );
    }

    struct ClearWinLink;
    impl Drop for ClearWinLink {
        fn drop(&mut self) {
            super::LINK.with(|cell| *cell.borrow_mut() = None);
        }
    }

    fn enter_pending_key_on_link(l: &mut super::Link, seq_ctx: u64, ch: char) -> super::Reply {
        let mut port = super::WinPort { pipe: &l.pipe, last: &mut l.last };
        let (attempt, close) = super::key_attempt_conn(
            &mut l.core,
            &mut port,
            seq_ctx,
            super::Key { kind: 1, ch: ch as u32, modifiers: 0 },
            true,
            true,
            &[],
            &super::PendingKeyMeta { vk: ch as u32, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 0 },
            false,
        );
        assert!(!close, "composing 0-byte timeout must keep pipe open");
        match attempt {
            super::KeyAttempt::Done(r) => r,
            super::KeyAttempt::RetryReconnect => panic!("composing key never reconnects"),
        }
    }

    #[test]
    fn win_peek_named_pipe_partial_vs_full_frame() {
        use super::{proto, ClientPort, PeekFrameStatus, ServerMsg};
        let (server, client) = pair("win-peek");
        let mut l = link(client);
        let frame = proto::encode_server(1, &ServerMsg::Out(composition("你好", false))).unwrap();
        // 1. 0 bytes -> Waiting.
        {
            let mut port = super::WinPort { pipe: &l.pipe, last: &mut l.last };
            assert_eq!(port.peek_pipe().unwrap(), PeekFrameStatus::Waiting);
        }
        // 2. Partial 2-byte header -> Waiting.
        server.write_all(&frame[..2], soon()).expect("write 2 bytes");
        std::thread::sleep(Duration::from_millis(10));
        {
            let mut port = super::WinPort { pipe: &l.pipe, last: &mut l.last };
            assert_eq!(port.peek_pipe().unwrap(), PeekFrameStatus::Waiting);
        }
        // 3. Half-frame (4-byte length + partial body) -> Waiting.
        server.write_all(&frame[2..10], soon()).expect("write up to 10 bytes");
        std::thread::sleep(Duration::from_millis(10));
        {
            let mut port = super::WinPort { pipe: &l.pipe, last: &mut l.last };
            assert_eq!(port.peek_pipe().unwrap(), PeekFrameStatus::Waiting);
        }
        // 4. Remainder arrives -> Ready(frame.len()).
        server.write_all(&frame[10..], soon()).expect("write remainder");
        std::thread::sleep(Duration::from_millis(10));
        {
            let mut port = super::WinPort { pipe: &l.pipe, last: &mut l.last };
            assert_eq!(port.peek_pipe().unwrap(), PeekFrameStatus::Ready(frame.len()));
        }
        // Drain frame, then send invalid length header -> Broken.
        let _ = l.pipe.read_frame(soon()).expect("drain");
        server.write_all(&[1, 0, 0, 0], soon()).expect("write invalid len");
        std::thread::sleep(Duration::from_millis(10));
        {
            let mut port = super::WinPort { pipe: &l.pipe, last: &mut l.last };
            assert_eq!(port.peek_pipe().unwrap(), PeekFrameStatus::Broken);
        }
    }

    #[test]
    fn win_pending_key_reaps_delayed_796ms_reply_over_pipe() {
        use super::{proto, PeekPending, ReapResult, Reply, ServerMsg, LINK};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let _clear = ClearWinLink;
        let (server, client) = pair("win-reap-796");
        let mut l = link(client);
        let reply = enter_pending_key_on_link(&mut l, 7, 'a');
        assert!(matches!(reply, Reply::Pending));
        assert_eq!(super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire), 0, "PendingKey entry does not touch TIMEOUTS");
        LINK.with(|cell| *cell.borrow_mut() = Some(Box::new(l)));
        assert!(super::has_pending_key());
        assert_eq!(super::peek_pending_key(), PeekPending::Waiting);
        assert!(matches!(super::reap_pending_key(None), ReapResult::StillPending));

        // Host finishes after ~796ms total (already spent ~500ms waiting on initial call, sleep ~300ms more).
        std::thread::sleep(Duration::from_millis(300));
        let delayed = proto::encode_server(1, &ServerMsg::Out(composition("他ㄗ", true))).unwrap();
        server.write_all(&delayed, soon()).expect("delayed out written");
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(super::peek_pending_key(), PeekPending::Ready);
        match super::reap_pending_key(None) {
            ReapResult::Out(o, _) => assert_eq!(o.preedit, "他ㄗ".encode_utf16().collect::<Vec<u16>>()),
            _ => panic!("expected ReapResult::Out"),
        }
        assert!(!super::has_pending_key());
        assert_eq!(super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire), 0);
        assert!(LINK.with(|cell| cell.borrow().is_some()), "pipe remains open after reap");
    }

    #[test]
    fn win_pending_key_escape_closes_pipe_with_zero_io_and_preserves_timeouts() {
        use super::{Reply, LINK};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let _clear = ClearWinLink;
        let (_server, client) = pair("win-esc");
        let mut l = link(client);
        assert!(matches!(enter_pending_key_on_link(&mut l, 7, 'a'), Reply::Pending));
        LINK.with(|cell| *cell.borrow_mut() = Some(Box::new(l)));
        super::TIMEOUTS.store(1, std::sync::atomic::Ordering::Release);
        super::escape_pending_key();
        assert!(!super::has_pending_key());
        assert!(LINK.with(|cell| cell.borrow().is_none()), "Esc closes pipe immediately");
        assert_eq!(super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire), 1, "Esc does not alter TIMEOUTS");
    }

    #[test]
    fn win_pending_key_5s_expiry_closes_pipe_and_increments_timeouts() {
        use super::{PeekPending, ReapResult, Reply, LINK};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let _clear = ClearWinLink;
        let (_server, client) = pair("win-5s");
        let mut l = link(client);
        assert!(matches!(enter_pending_key_on_link(&mut l, 7, 'a'), Reply::Pending));
        // Force deadline expired right now so the real pipe test runs in ~500ms without sleeping 5s.
        l.core.inflight.keys[l.core.inflight.head].deadline_ms = super::now_ms();
        LINK.with(|cell| *cell.borrow_mut() = Some(Box::new(l)));
        assert_eq!(super::peek_pending_key(), PeekPending::Expired);
        assert!(matches!(super::reap_pending_key(None), ReapResult::Failed { timed_out_5s: true }));
        assert!(LINK.with(|cell| cell.borrow().is_none()), "5s expiry closes pipe");
        assert_eq!(super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire), 1, "5s expiry increments TIMEOUTS");
    }

    #[test]
    fn win_pending_key_transfer_to_late_allows_get_config_to_skip_late_out() {
        use super::{proto, ClientConfig, Reply, ServerMsg, LINK};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let _clear = ClearWinLink;
        let (server, client) = pair("win-late-xfer");
        let mut l = link(client);
        assert!(matches!(enter_pending_key_on_link(&mut l, 7, 'a'), Reply::Pending));
        LINK.with(|cell| *cell.borrow_mut() = Some(Box::new(l)));
        super::transfer_pending_to_late();
        assert!(!super::has_pending_key());
        assert!(LINK.with(|cell| cell.borrow().is_some()), "pipe stays open after transfer");

        // Host sends late Out(1) followed by Config(2) for GetConfig.
        let cfg_v5 = ClientConfig { config_gen: 5, ..ClientConfig::default() };
        server.write_all(&proto::encode_server(1, &ServerMsg::Out(composition("他", true))).unwrap(), soon()).expect("late out");
        server.write_all(&proto::encode_server(2, &ServerMsg::Config(cfg_v5)).unwrap(), soon()).expect("cfg");
        super::get_config();
        assert_eq!(super::config().unwrap().config_gen, 5, "GetConfig skipped late Out(1) and applied Config(2)");
    }

    #[test]
    fn win_handshake_preserves_timeouts_while_server_out_resets_it() {
        use super::{proto, ClientConfig, Key, ServerMsg};
        let _lock = TIMEOUTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = ResetBreakerGuard;
        let (server, client) = pair("win-timeouts-handshake");
        let mut l = link(client);
        super::TIMEOUTS.store(1, std::sync::atomic::Ordering::Release);
        server
            .write_all(
                &proto::encode_server(1, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: ClientConfig::default() }).unwrap(),
                soon(),
            )
            .expect("welcome");
        assert!(super::handshake(&mut l, 100, 200));
        assert_eq!(
            super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire),
            1,
            "Welcome handshake must preserve TIMEOUTS"
        );
        server
            .write_all(&proto::encode_server(2, &ServerMsg::Out(composition("你", true))).unwrap(), soon())
            .expect("out");
        assert!(super::call(&mut l, 7, Key { kind: 1, ch: 's' as u32, modifiers: 0 }, true, &[]).is_ok());
        assert_eq!(
            super::TIMEOUTS.load(std::sync::atomic::Ordering::Acquire),
            0,
            "ServerMsg::Out must reset TIMEOUTS to 0"
        );
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    use shanjie_win_proto as proto;

    fn sample_out() -> Out {
        Out {
            config_gen: 3,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: true,
            full_width: false,
            commit: vec![],
            preedit: vec![0x4F60, 0x597D],
            cursor_utf16: 2,
            candidate_selected: 15,
            candidate_first: 0,
            candidate_total: 27,
            candidate_vertical: 0,
            candidate_columns: 3,
            english_run_utf16_start: 0,
            english_run_utf16_len: 2,
            active_span_utf16_start: 1,
            active_span_utf16_len: 1,
            unfinished_span_utf16_start: 1,
            unfinished_span_utf16_len: 1,
            candidate_keys: 1,
            user_word_marking: false,
            user_word_result: 0,
            candidates: (0..27).map(|i| vec![0x4E00 + i as u16]).collect(),
        }
    }

    #[test]
    fn sanitize_mismatched_out_clamps_grid_and_clears_new_fields() {
        // Horizontal 5x9 (vertical=0, columns=9) and vertical 3x9 (vertical=1, columns=3) across selections.
        for (vertical, columns) in [(0u8, 9u8), (1u8, 3u8), (2u8, 3u8)] {
            for sel in [0i32, 8, 9, 26] {
                let mut out = sample_out();
                out.candidate_vertical = vertical;
                out.candidate_columns = columns;
                out.candidate_selected = sel;
                (out.user_word_marking, out.user_word_result) = (true, 1);
                sanitize_mismatched_out(&mut out);
                assert!(proto::out_ok(&out));
                assert_eq!(out.candidate_vertical, 1);
                assert_eq!(out.candidate_columns, 0);
                assert_eq!(out.candidates.len(), 9);
                assert_eq!(out.candidate_selected, sel.min(8));
                assert_eq!(out.candidate_keys, 1, "the letters pick in this window, so its labels say so");
                assert!(!out.pred_pending);
                assert_eq!(out.english_run_utf16_start, 0);
                assert_eq!(out.english_run_utf16_len, 0);
                assert_eq!(out.active_span_utf16_start, 0);
                assert_eq!(out.active_span_utf16_len, 0);
                assert_eq!(out.unfinished_span_utf16_start, 0);
                assert_eq!(out.unfinished_span_utf16_len, 0);
                assert_eq!((out.user_word_marking, out.user_word_result), (false, 0));
            }
        }

        // Empty candidates with selected = -1 and selected = 0 (malformed) both clear uniformly.
        for sel in [-1i32, 0] {
            let mut empty = sample_out();
            empty.candidates.clear();
            empty.candidate_selected = sel;
            empty.candidate_first = 3;
            empty.candidate_total = 10;
            empty.candidate_vertical = 1;
            empty.candidate_columns = 9;
            sanitize_mismatched_out(&mut empty);
            assert!(proto::out_ok(&empty));
            assert!(empty.candidates.is_empty());
            assert_eq!(empty.candidate_selected, -1);
            assert_eq!(empty.candidate_first, 0);
            assert_eq!(empty.candidate_total, 0);
            assert_eq!(empty.candidate_vertical, 0);
            assert_eq!(empty.candidate_columns, 0);
            assert_eq!(empty.candidate_keys, 0);
            assert!(!empty.pred_pending);
            assert_eq!(empty.english_run_utf16_start, 0);
            assert_eq!(empty.english_run_utf16_len, 0);
            assert_eq!(empty.active_span_utf16_start, 0);
            assert_eq!(empty.active_span_utf16_len, 0);
            assert_eq!(empty.unfinished_span_utf16_start, 0);
            assert_eq!(empty.unfinished_span_utf16_len, 0);
        }

        // Passive prediction row (candidate_vertical = 2, candidate_selected = -1, candidates.len() = 5)
        // clears all candidate fields uniformly and satisfies both out_ok and snapshot_ok.
        let mut pred = sample_out();
        pred.candidate_vertical = 2;
        pred.candidate_columns = 0;
        pred.candidate_selected = -1;
        pred.candidate_first = 0;
        pred.candidate_total = 5;
        pred.candidates = (0..5).map(|i| vec![0x4E00 + i as u16]).collect();
        assert!(proto::out_ok(&pred));
        assert!(proto::snapshot_ok(&pred));
        sanitize_mismatched_out(&mut pred);
        assert!(proto::out_ok(&pred));
        assert!(proto::snapshot_ok(&pred));
        assert!(pred.candidates.is_empty());
        assert_eq!(pred.candidate_selected, -1);
        assert_eq!(pred.candidate_first, 0);
        assert_eq!(pred.candidate_total, 0);
        assert_eq!(pred.candidate_vertical, 0);
        assert_eq!(pred.candidate_columns, 0);
        assert_eq!(pred.candidate_keys, 0);
        assert!(!pred.pred_pending);
        assert_eq!(pred.english_run_utf16_start, 0);
        assert_eq!(pred.english_run_utf16_len, 0);
        assert_eq!(pred.active_span_utf16_start, 0);
        assert_eq!(pred.active_span_utf16_len, 0);
        assert_eq!(pred.unfinished_span_utf16_start, 0);
        assert_eq!(pred.unfinished_span_utf16_len, 0);

        // Snapshot with empty candidates also remains snapshot_ok.
        let mut snap_empty = sample_out();
        snap_empty.candidates.clear();
        snap_empty.candidate_selected = -1;
        snap_empty.candidate_first = 0;
        snap_empty.candidate_total = 0;
        snap_empty.candidate_vertical = 0;
        snap_empty.candidate_columns = 0;
        assert!(proto::snapshot_ok(&snap_empty));
        sanitize_mismatched_out(&mut snap_empty);
        assert!(proto::snapshot_ok(&snap_empty));

        // Malformed/new-format edge cases: negative < -1, candidate_total < candidate_first + len,
        // candidate_first near u32::MAX, empty preedit with open candidates, nonzero span starts.
        let mut neg = sample_out();
        neg.candidate_selected = -2;
        sanitize_mismatched_out(&mut neg);
        assert!(proto::out_ok(&neg));
        assert!(neg.candidates.is_empty() && neg.candidate_selected == -1 && neg.candidate_keys == 0);

        let mut short_total = sample_out();
        short_total.candidates = (0..5).map(|i| vec![0x4E00 + i as u16]).collect();
        short_total.candidate_selected = 9;
        short_total.candidate_first = 10;
        short_total.candidate_total = 4;
        sanitize_mismatched_out(&mut short_total);
        assert!(proto::out_ok(&short_total));
        assert_eq!(short_total.candidate_selected, 4);
        assert_eq!(short_total.candidate_first, 10);
        assert_eq!(short_total.candidate_total, 15);

        let mut max_first = sample_out();
        max_first.candidate_first = u32::MAX;
        max_first.candidate_total = u32::MAX;
        sanitize_mismatched_out(&mut max_first);
        assert!(proto::out_ok(&max_first));
        assert_eq!(max_first.candidate_first, u32::MAX - 9);
        assert_eq!(max_first.candidate_total, u32::MAX);

        let mut empty_preedit = sample_out();
        empty_preedit.preedit.clear();
        empty_preedit.cursor_utf16 = 0;
        sanitize_mismatched_out(&mut empty_preedit);
        assert!(proto::out_ok(&empty_preedit));
        assert!(empty_preedit.candidates.is_empty() && empty_preedit.candidate_selected == -1 && empty_preedit.candidate_keys == 0);
    }

    #[test]
    fn sanitize_mismatched_config_clamps_ui_flags_and_preserves_composition_fields() {
        let cfg = ClientConfig {
            config_gen: 42,
            key_scheme: 0,
            layout: 1,
            candidate_vertical: false,
            prediction: true,
            english: true,
            shift_toggle: true,
            shift_side: 1,
            browser_first_syllable: true,
            abbreviation: true,
            cjk_spacing: true,
            loaded_packs_mask: 0x1F,
            app_chat_state: 2,
            update_avail: (1, 2, 3),
            candidate_size: 2,
            ctrl_punct: true,
            space_behavior: 1,
            simplified_output: true,
            shift_punct: 1,
            ctrl_punct_mode: 1,
            ..ClientConfig::default()
        };
        let sanitized = sanitize_mismatched_config(cfg);
        assert!(sanitized.candidate_vertical);
        assert!(!sanitized.prediction);
        assert!(!sanitized.english);
        assert!(!sanitized.shift_toggle);
        assert_eq!(sanitized.shift_side, 0);
        assert!(!sanitized.browser_first_syllable);
        assert!(!sanitized.abbreviation);
        assert!(!sanitized.cjk_spacing);
        assert_eq!(sanitized.loaded_packs_mask, 0);
        assert_eq!(sanitized.app_chat_state, 0);
        assert_eq!(sanitized.update_avail, (0, 0, 0));
        assert_eq!(sanitized.candidate_size, 0);
        assert!(!sanitized.ctrl_punct);
        assert_eq!((sanitized.ctrl_punct_mode, sanitized.shift_punct), (0, 1), "the Ctrl marks go back to the key scheme's; what the core takes with Shift does not change");
        assert_eq!(sanitize_mismatched_config(ClientConfig { ctrl_punct_mode: 2, ..cfg }).ctrl_punct_mode, 2, "off stays off: the core passes those keys on");
        assert_eq!(sanitized.space_behavior, 0);
        assert!(!sanitized.simplified_output);
        assert_eq!(sanitized.key_scheme, 0);
        assert_eq!(sanitized.layout, 1);
        assert_eq!(sanitized.config_gen, 42);
        // MEME9-S3: the PROTO 17 u32 mask with all nine pack bits (bit 256 included) is cleared too.
        let all_nine = sanitize_mismatched_config(ClientConfig { loaded_packs_mask: 0x1FF, ..cfg });
        assert_eq!(all_nine.loaded_packs_mask, 0);
    }

    #[test]
    fn token_may_menu_action_matches_s2_policy() {
        assert!(token_may_menu_action(false, false, 0x2000));
        assert!(token_may_menu_action(false, false, 0x3000));
        assert!(!token_may_menu_action(true, false, 0x2000));
        assert!(!token_may_menu_action(false, true, 0x2000));
        assert!(!token_may_menu_action(false, false, 0x1000));
    }

    #[test]
    fn apply_welcome_detects_mismatch_and_sanitizes_config() {
        let cfg = ClientConfig {
            config_gen: 9,
            key_scheme: 0,
            layout: 1,
            candidate_vertical: false,
            prediction: true,
            ..ClientConfig::default()
        };
        let (matched_cfg, matched_flag) = apply_welcome(proto::BUILD_HASH, cfg);
        assert!(!matched_flag);
        assert!(matched_cfg == cfg);

        let (mismatched_cfg, mismatch_flag) = apply_welcome(proto::BUILD_HASH ^ 1, cfg);
        assert!(mismatch_flag);
        assert!(mismatched_cfg.candidate_vertical);
        assert!(!mismatched_cfg.prediction);
        assert_eq!(mismatched_cfg.key_scheme, 0);
        assert_eq!(mismatched_cfg.layout, 1);
        assert_eq!(mismatched_cfg.config_gen, 9);
    }

    #[test]
    fn busy_retry_delay_backs_off_and_stops_within_budget() {
        use std::time::Duration;
        assert_eq!(busy_retry_delay(0, Duration::from_millis(500)), Some(Duration::from_millis(5)));
        assert_eq!(busy_retry_delay(0, Duration::from_millis(200)), Some(Duration::from_millis(5)));
        assert_eq!(busy_retry_delay(1, Duration::from_millis(190)), Some(Duration::from_millis(10)));
        assert_eq!(busy_retry_delay(2, Duration::from_millis(175)), Some(Duration::from_millis(15)));
        assert_eq!(busy_retry_delay(3, Duration::from_millis(155)), Some(Duration::from_millis(20)));
        assert_eq!(busy_retry_delay(4, Duration::from_millis(130)), Some(Duration::from_millis(25)));
        assert_eq!(busy_retry_delay(99, Duration::from_millis(100)), Some(Duration::from_millis(25)));
        // Exact threshold: step + BUSY_MIN_REMAIN_MS (25) + BUSY_TIMER_SLACK_MS (16) = step + 41 ms.
        assert_eq!(busy_retry_delay(0, Duration::from_millis(46)), Some(Duration::from_millis(5)));
        assert_eq!(busy_retry_delay(0, Duration::from_millis(45)), None);
        assert_eq!(busy_retry_delay(4, Duration::from_millis(66)), Some(Duration::from_millis(25)));
        assert_eq!(busy_retry_delay(4, Duration::from_millis(65)), None);
        assert_eq!(busy_retry_delay(0, Duration::from_millis(0)), None);
        // Post-sleep round-trip budget guard rejects overslept wakes below BUSY_MIN_REMAIN_MS (25 ms).
        assert!(has_retry_roundtrip_budget(Duration::from_millis(25)));
        assert!(!has_retry_roundtrip_budget(Duration::from_millis(24)));
        assert!(!has_retry_roundtrip_budget(Duration::from_millis(0)));
    }
}

#[cfg(test)]
mod pending_key_tests {
    use super::*;
    use shanjie_win_proto::{self as proto, ClientConfig, Key, MenuAction, Out, PollResult, ServerMsg};
    use std::collections::VecDeque;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn out_pre(text: &str, pending: bool) -> Out {
        let preedit = w(text);
        Out {
            config_gen: 0,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            cursor_utf16: preedit.len() as u32,
            preedit,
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
            candidates: vec![],
        }
    }

    fn meta(vk: u32) -> PendingKeyMeta {
        PendingKeyMeta { vk, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 0 }
    }

    enum MockRead {
        Frame(Vec<u8>),
        Err(u32, usize, u64),
        DelayThenFrame { wait_ms: u64, frame: Vec<u8> },
    }

    struct MockPipe {
        now_ms: u64,
        timeouts: u32,
        breaker_until_ms: u64,
        reads: VecDeque<MockRead>,
        peek_override: Option<Result<PeekFrameStatus, u32>>,
        write_err: Option<u32>,
        written: Vec<Vec<u8>>,
        timings: Vec<(u32, u64, u64)>,
        diags: Vec<(u32, u64)>,
        last_cfg: Option<ClientConfig>,
        connect_count: u32,
    }

    impl MockPipe {
        fn new(now_ms: u64) -> Self {
            Self {
                now_ms,
                timeouts: 0,
                breaker_until_ms: 0,
                reads: VecDeque::new(),
                peek_override: None,
                write_err: None,
                written: Vec::new(),
                timings: Vec::new(),
                diags: Vec::new(),
                last_cfg: None,
                connect_count: 0,
            }
        }

        fn blocked(&self) -> bool {
            self.now_ms < self.breaker_until_ms
        }

        fn connect_preserve_timeouts(&mut self, slot: &mut Option<ConnState>) {
            self.connect_count += 1;
            // Models connect(): Welcome handshake does NOT reset `timeouts`.
            *slot = Some(ConnState::new());
        }

        fn send_key(&mut self, slot: &mut Option<ConnState>, ctx: u64, k: Key, composing: bool) -> Reply {
            if self.blocked() {
                return Reply::Pass;
            }
            for again in [false, true] {
                if slot.is_none() {
                    self.connect_preserve_timeouts(slot);
                }
                let Some(core) = slot.as_mut() else { return Reply::Pass };
                let (attempt, close) = key_attempt_conn(core, self, ctx, k, composing, true, &[], &meta(k.ch), again);
                if close {
                    *slot = None;
                }
                match attempt {
                    KeyAttempt::Done(r) => return r,
                    KeyAttempt::RetryReconnect => continue,
                }
            }
            Reply::Pass
        }

        fn peek(&mut self, slot: &Option<ConnState>) -> PeekPending {
            let Some(core) = slot.as_ref() else { return PeekPending::None };
            peek_pending_key_conn(core, self)
        }

        fn reap(&mut self, slot: &mut Option<ConnState>, wait_up_to_ms: Option<u64>) -> ReapResult {
            let Some(core) = slot.as_mut() else { return ReapResult::NoPending };
            let (res, close) = reap_pending_key_conn(core, self, wait_up_to_ms.map(|w| self.now_ms + w));
            if close {
                *slot = None;
            }
            res
        }

        fn escape(&mut self, slot: &mut Option<ConnState>) {
            if let Some(core) = slot.as_mut() {
                if escape_pending_key_conn(core, self) {
                    *slot = None;
                }
            }
        }

        fn transfer_to_late(&mut self, slot: &mut Option<ConnState>) {
            if let Some(core) = slot.as_mut() {
                if transfer_pending_to_late_conn(core, self) {
                    *slot = None;
                }
            }
        }

        fn get_config(&mut self, slot: &mut Option<ConnState>) -> bool {
            let Some(core) = slot.as_mut() else { return false };
            let keep = core.get_config_on(self);
            if !keep {
                *slot = None;
            }
            keep
        }

        fn menu_action(&mut self, slot: &mut Option<ConnState>, action: MenuAction) -> Option<ClientConfig> {
            let core = slot.as_mut()?;
            if !core.inflight.is_empty() {
                return None;
            }
            let (cfg, keep) = menu_action_conn(core, self, action);
            if !keep {
                *slot = None;
            }
            cfg
        }
    }

    impl ClientPort for MockPipe {
        fn now_ms(&self) -> u64 {
            self.now_ms
        }
        fn now_us(&self) -> u64 {
            self.now_ms * 1000
        }
        fn write_frame(&mut self, frame: &[u8], _deadline_ms: u64) -> Result<(), u32> {
            if let Some(e) = self.write_err.take() {
                return Err(e);
            }
            self.written.push(frame.to_vec());
            Ok(())
        }
        fn read_frame_counted(&mut self, deadline_ms: u64) -> Result<Vec<u8>, (u32, usize)> {
            match self.reads.pop_front() {
                Some(MockRead::Frame(f)) => Ok(f),
                Some(MockRead::Err(code, read, advance_ms)) => {
                    self.now_ms += advance_ms;
                    Err((code, read))
                }
                Some(MockRead::DelayThenFrame { wait_ms, frame }) => {
                    let budget = deadline_ms.saturating_sub(self.now_ms);
                    if wait_ms <= budget {
                        self.now_ms += wait_ms;
                        Ok(frame)
                    } else {
                        self.now_ms = deadline_ms;
                        self.reads.push_front(MockRead::DelayThenFrame { wait_ms: wait_ms - budget, frame });
                        Err((ERR_TIMEOUT_CODE, 0))
                    }
                }
                None => {
                    self.now_ms = deadline_ms.max(self.now_ms);
                    Err((ERR_TIMEOUT_CODE, 0))
                }
            }
        }
        fn peek_pipe(&mut self) -> Result<PeekFrameStatus, u32> {
            if let Some(over) = self.peek_override.take() {
                return over;
            }
            match self.reads.front() {
                Some(MockRead::Frame(f)) => Ok(classify_peek_bytes(4, f.len(), [f[0], f[1], f[2], f[3]])),
                Some(MockRead::DelayThenFrame { wait_ms: 0, frame }) => Ok(classify_peek_bytes(4, frame.len(), [frame[0], frame[1], frame[2], frame[3]])),
                Some(MockRead::Err(code, 0, _)) if *code == ERR_BROKEN_PIPE_CODE => Err(ERR_BROKEN_PIPE_CODE),
                _ => Ok(PeekFrameStatus::Waiting),
            }
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.now_ms += ms;
        }
        fn mark_active(&mut self) {}
        fn record_timing(&mut self, event: u32, a: u64, b: u64) {
            self.timings.push((event, a, b));
        }
        fn diag_value(&mut self, event: u32, value: u64) {
            self.diags.push((event, value));
        }
        fn on_timeouts_reset(&mut self) {
            self.timeouts = 0;
        }
        fn on_failed(&mut self, code: u32) {
            self.diag_value(timing::EV_IO_FAILED, u64::from(code));
            if code == ERR_TIMEOUT_CODE {
                self.timeouts += 1;
                if self.timeouts >= 2 {
                    self.breaker_until_ms = self.now_ms + 10_000;
                    self.timeouts = 0;
                }
            } else {
                self.timeouts = 0;
            }
        }
        fn on_refused(&mut self, _m: &ServerMsg) {
            self.timeouts = 0;
        }
        fn on_config_updated(&mut self, cfg: ClientConfig) {
            self.last_cfg = Some(cfg);
        }
    }

    #[test]
    fn pending_key_classify_peek_bytes_handles_partial_header_invalid_len_and_half_frame() {
        assert_eq!(classify_peek_bytes(0, 0, [0; 4]), PeekFrameStatus::Waiting);
        assert_eq!(classify_peek_bytes(3, 3, [20, 0, 0, 0]), PeekFrameStatus::Waiting);
        // Invalid frame length (< HEADER_LEN = 16 or > MAX_LEN = 65536).
        assert_eq!(classify_peek_bytes(4, 16, 15u32.to_le_bytes()), PeekFrameStatus::Broken);
        assert_eq!(classify_peek_bytes(4, 70_000, ((proto::MAX_LEN as u32) + 1).to_le_bytes()), PeekFrameStatus::Broken);
        // Valid length 32, but only 16 bytes currently in pipe -> Waiting (half-frame guard).
        assert_eq!(classify_peek_bytes(4, 16, 32u32.to_le_bytes()), PeekFrameStatus::Waiting);
        // Full 32 bytes available -> Ready(32).
        assert_eq!(classify_peek_bytes(4, 32, 32u32.to_le_bytes()), PeekFrameStatus::Ready(32));
    }

    #[test]
    fn pending_key_row1_row2_enters_on_composing_0byte_timeout_and_reaps_via_timer() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        // Prior Poll timed out on seq 1 before key on seq 2.
        slot.as_mut().unwrap().late.timed_out(1, 0);
        slot.as_mut().unwrap().seq = 1;

        // Key seq 2 times out at 500ms with 0 bytes read -> enters PendingKey without incrementing timeouts.
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        let r = p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true);
        assert!(matches!(r, Reply::Pending));
        assert!(slot.as_ref().unwrap().composing);
        let pk = slot.as_ref().unwrap().inflight.front().expect("a key in flight");
        assert_eq!(pk.seq, 2);
        assert_eq!(pk.deadline_ms, 6_500);
        assert_eq!(p.timeouts, 0);
        assert!(p.diags.contains(&(timing::EV_IO_FAILED, u64::from(ERR_TIMEOUT_CODE))));
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::ENTER, 0)));

        // Half-frame in pipe -> PeekPending::Waiting -> ReapResult::StillPending.
        p.peek_override = Some(Ok(PeekFrameStatus::Waiting));
        assert_eq!(p.peek(&slot), PeekPending::Waiting);
        p.peek_override = Some(Ok(PeekFrameStatus::Waiting));
        assert!(matches!(p.reap(&mut slot, None), ReapResult::StillPending));

        // Prior Seq::Late (seq 1) arrives ahead of Out(seq 2): answer_counted drains Late and hits 0-byte timeout -> StillPending!
        let late_polled = proto::encode_server(1, &ServerMsg::Polled(proto::Polled {
            config_gen: 0,
            pending: false,
            pred_pending: false,
            what: PollResult::Idle,
        }))
        .unwrap();
        p.reads.push_back(MockRead::Frame(late_polled));
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 50));
        assert_eq!(p.peek(&slot), PeekPending::Ready);
        assert!(matches!(p.reap(&mut slot, None), ReapResult::StillPending));
        assert!(!slot.as_ref().unwrap().inflight.is_empty(), "PendingKey kept when Late frame preceded Out(N)");

        // At +796ms total (1000 -> 1796ms), Out(seq 2) with config_gen=2 arrives -> reaped via timer + config refreshed!
        p.now_ms = 1_796;
        let mut out_n = out_pre("他ㄗ", true);
        out_n.config_gen = 2;
        let cfg_v2 = ClientConfig { config_gen: 2, ..ClientConfig::default() };
        p.reads.push_back(MockRead::Frame(proto::encode_server(2, &ServerMsg::Out(out_n)).unwrap()));
        p.reads.push_back(MockRead::Frame(proto::encode_server(3, &ServerMsg::Config(cfg_v2)).unwrap()));
        p.timeouts = 1; // verify ServerMsg::Out reap resets timeouts to 0
        assert_eq!(p.peek(&slot), PeekPending::Ready);
        match p.reap(&mut slot, None) {
            ReapResult::Out(o, _) => assert_eq!(o.preedit, w("他ㄗ")),
            _ => panic!("expected Out(N) from timer reap"),
        }
        assert!(slot.as_ref().unwrap().inflight.is_empty());
        assert_eq!(p.timeouts, 0);
        assert_eq!(slot.as_ref().unwrap().config.config_gen, 2);
        assert!(p.timings.contains(&(timing::EV_WAIT, 1_000_000, 1_796_000)));
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::REAP_TIMER, 796)));
    }

    #[test]
    fn pending_key_read_gt_zero_or_broken_never_enters_pending_key() {
        // 1. Both composing and idle: ERR_TIMEOUT with read > 0 (half-frame cut) -> closes pipe, increments timeouts, returns Pass.
        for composing in [false, true] {
            let mut p = MockPipe::new(100);
            let mut slot = Some(ConnState::new());
            slot.as_mut().unwrap().composing = composing;
            p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 7, 500));
            assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, composing), Reply::Pass));
            assert!(slot.is_none());
            assert_eq!(p.timeouts, 1);
        }

        // 2. Both composing and idle: ERROR_BROKEN_PIPE -> closes pipe without incrementing timeouts, returns Pass.
        for composing in [false, true] {
            let mut p = MockPipe::new(100);
            let mut slot = Some(ConnState::new());
            slot.as_mut().unwrap().composing = composing;
            p.timeouts = 1;
            p.reads.push_back(MockRead::Err(ERR_BROKEN_PIPE_CODE, 0, 1));
            assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, composing), Reply::Pass));
            assert!(slot.is_none());
            assert_eq!(p.timeouts, 0);
            assert!(!p.blocked());
        }

        // 3. composing == true, write error -> closes pipe, returns Pass.
        let mut p = MockPipe::new(100);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        p.write_err = Some(ERR_BROKEN_PIPE_CODE);
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pass));
        assert!(slot.is_none());
    }

    #[test]
    fn pending_key_idle_first_key_0byte_timeout_enters_and_reaps_without_touching_timeouts() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        assert!(!slot.as_ref().unwrap().composing);

        // Idle first key hits 0-byte ERR_TIMEOUT -> enters PendingKey with ENTER(col2=1), core.composing stays false,
        // pipe stays open (and may_idle_close() is false so idle_tick keeps it open), TIMEOUTS stays 0.
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        let r = p.send_key(&mut slot, 7, Key { kind: 1, ch: 'w' as u32, modifiers: 0 }, false);
        assert!(matches!(r, Reply::Pending));
        let core = slot.as_ref().unwrap();
        assert!(!core.composing, "idle first key must NOT force core.composing = true");
        assert!(!core.may_idle_close(), "idle_tick must keep pipe open while PendingKey is active");
        let pk = core.inflight.front().expect("a key in flight");
        assert_eq!(pk.seq, 1);
        assert_eq!(pk.deadline_ms, 6_500);
        assert_eq!(p.timeouts, 0);
        assert!(p.diags.contains(&(timing::EV_IO_FAILED, u64::from(ERR_TIMEOUT_CODE))));
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::ENTER, 1)));

        // Timer reap receives Out(preedit="ㄊ") -> updates core.composing = true, resets timeouts to 0.
        p.now_ms = 1_800;
        p.timeouts = 1;
        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(out_pre("ㄊ", false))).unwrap()));
        assert_eq!(p.peek(&slot), PeekPending::Ready);
        match p.reap(&mut slot, None) {
            ReapResult::Out(o, _) => assert_eq!(o.preedit, w("ㄊ")),
            _ => panic!("expected ReapResult::Out"),
        }
        let core = slot.as_ref().unwrap();
        assert!(core.inflight.is_empty());
        assert!(core.composing, "finish_out updates core.composing from !out.preedit.is_empty()");
        assert!(!core.may_idle_close());
        assert_eq!(p.timeouts, 0);
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::REAP_TIMER, 800)));

        // Subsequent idle Out(preedit="") clears core.composing and allows idle_tick close again.
        p.reads.push_back(MockRead::Frame(proto::encode_server(2, &ServerMsg::Out(out_pre("", false))).unwrap()));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: ' ' as u32, modifiers: 0 }, true), Reply::Out(_)));
        assert!(!slot.as_ref().unwrap().composing);
        assert!(slot.as_ref().unwrap().may_idle_close());
    }

    #[test]
    fn s0_symbol_menu_out_passes_wire_validation_and_keeps_conn_composing() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        let mut s0_open = out_pre("", false);
        s0_open.candidate_selected = 0;
        s0_open.candidate_first = 0;
        s0_open.candidate_total = 9;
        s0_open.candidate_vertical = 1;
        s0_open.candidates = vec![vec![0x5E38, 0x7528, 0x7B26, 0x865F]];
        s0_open.candidate_keys = 1;
        let s0_close = out_pre("", false);

        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(s0_open)).unwrap()));
        p.reads.push_back(MockRead::Frame(proto::encode_server(2, &ServerMsg::Out(s0_close)).unwrap()));

        let r1 = p.send_key(&mut slot, 7, Key { kind: 1, ch: '`' as u32, modifiers: 0 }, false);
        assert!(matches!(r1, Reply::Out(ref o) if o.preedit.is_empty() && o.candidate_selected == 0), "S0 open passes wire out_ok");
        assert!(slot.as_ref().unwrap().composing, "S0 symbol menu keeps ConnState.composing = true");
        assert!(slot.as_ref().unwrap().letters_pick, "its window names letters");
        assert!(!slot.as_ref().unwrap().may_idle_close());

        let r2 = p.send_key(&mut slot, 7, Key { kind: 6, ch: 0, modifiers: 0 }, true);
        assert!(matches!(r2, Reply::Out(ref o) if o.preedit.is_empty() && o.candidate_selected == -1), "S0 close passes wire out_ok");
        assert!(!slot.as_ref().unwrap().composing, "closing S0 symbol menu clears ConnState.composing");
        assert!(!slot.as_ref().unwrap().letters_pick, "no window, no letters");
        assert!(slot.as_ref().unwrap().may_idle_close());

        for (seq, marked) in [(3, true), (4, false)] {
            let o = Out { user_word_marking: marked, active_span_utf16_len: 1, ..out_pre("他", false) };
            p.reads.push_back(MockRead::Frame(proto::encode_server(seq, &ServerMsg::Out(o)).unwrap()));
            p.send_key(&mut slot, 7, Key { kind: 9, ch: 0, modifiers: 1 }, true);
            assert_eq!(slot.as_ref().unwrap().marked, marked, "answer {seq}");
        }
        // The core refused to do what it was asked: the mark is still on the screen.
        for (seq, o) in [(5, Out { user_word_marking: true, active_span_utf16_len: 1, ..out_pre("他", false) }), (6, Out { core_error: true, handled: false, ..out_pre("", false) })] {
            p.reads.push_back(MockRead::Frame(proto::encode_server(seq, &ServerMsg::Out(o)).unwrap()));
            p.send_key(&mut slot, 7, Key { kind: 9, ch: 0, modifiers: 1 }, true);
            assert!(slot.as_ref().unwrap().marked, "answer {seq}");
        }
    }

    #[test]
    fn idle_pending_key_esc_5s_single_vs_double_timeout_and_broken_pipe() {
        // 1. Esc during idle PendingKey closes pipe with 0 writes and leaves TIMEOUTS untouched.
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'w' as u32, modifiers: 0 }, false), Reply::Pending));
        let writes_before = p.written.len();
        p.timeouts = 1;
        p.now_ms = 1_600;
        p.escape(&mut slot);
        assert!(slot.is_none());
        assert_eq!(p.written.len(), writes_before);
        assert_eq!(p.timeouts, 1);
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::ESC_ESCAPE, 600)));

        // 2. Single 5s expiry on idle PendingKey increments TIMEOUTS 0 -> 1 without tripping 10s breaker;
        //    2nd consecutive 5s expiry on idle PendingKey trips 10s breaker.
        let mut p2 = MockPipe::new(1_000);
        let mut slot2 = Some(ConnState::new());
        p2.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p2.send_key(&mut slot2, 7, Key { kind: 1, ch: 'w' as u32, modifiers: 0 }, false), Reply::Pending));
        p2.now_ms = 6_500;
        assert!(matches!(p2.reap(&mut slot2, None), ReapResult::Failed { timed_out_5s: true }));
        assert!(slot2.is_none());
        assert_eq!(p2.timeouts, 1);
        assert!(!p2.blocked(), "single 5s timeout must NOT trip 10s breaker");

        p2.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p2.send_key(&mut slot2, 7, Key { kind: 1, ch: 'w' as u32, modifiers: 0 }, false), Reply::Pending));
        p2.now_ms = 12_000;
        assert!(matches!(p2.reap(&mut slot2, None), ReapResult::Failed { timed_out_5s: true }));
        assert!(slot2.is_none());
        assert_eq!(p2.timeouts, 0);
        assert!(p2.blocked(), "2nd consecutive 5s timeout must trip 10s breaker");

        // 3. BROKEN_OR_BAD during idle PendingKey reap closes pipe without incrementing TIMEOUTS.
        for bad_read in [
            MockRead::Err(ERR_BROKEN_PIPE_CODE, 0, 1),
            MockRead::Frame(proto::encode_server(1, &ServerMsg::NotReady).unwrap()),
        ] {
            let mut p3 = MockPipe::new(1_000);
            let mut slot3 = Some(ConnState::new());
            p3.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
            assert!(matches!(p3.send_key(&mut slot3, 7, Key { kind: 1, ch: 'w' as u32, modifiers: 0 }, false), Reply::Pending));
            p3.timeouts = 1;
            p3.reads.push_back(bad_read);
            assert!(matches!(p3.reap(&mut slot3, None), ReapResult::Failed { timed_out_5s: false }));
            assert!(slot3.is_none());
            assert_eq!(p3.timeouts, 0, "BROKEN_OR_BAD must never increment TIMEOUTS");
            assert!(!p3.blocked());
            assert!(p3.timings.iter().any(|(ev, tag, _)| *ev == timing::EV_PENDING_KEY && *tag == timing::pending_key_ev::BROKEN_OR_BAD));
        }
    }

    #[test]
    fn pending_key_row3_next_key_reaps_796ms_and_still_pending_eats_without_breaker() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        // Key 1 enters PendingKey at 1500ms (deadline = 6500ms).
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));

        // K+1 arrives at 1550ms; Out(N) takes another 700ms so K+1's 500ms reap hits StillPending!
        p.now_ms = 1_550;
        p.reads.push_back(MockRead::DelayThenFrame {
            wait_ms: 700,
            frame: proto::encode_server(1, &ServerMsg::Out(out_pre("他ㄗ", true))).unwrap(),
        });
        assert!(matches!(p.reap(&mut slot, Some(REPLY_MS)), ReapResult::StillPending));
        assert_eq!(p.now_ms, 2_050);
        assert_eq!(p.timeouts, 0, "StillPending on K+1 must NEVER increment TIMEOUTS");
        assert!(slot.is_some() && !slot.as_ref().unwrap().inflight.is_empty());
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::STILL_PENDING_EAT, 1_050)));

        // K+2 arrives at 2100ms; remaining 200ms arrives inside budget -> ReapResult::Out!
        p.now_ms = 2_100;
        match p.reap(&mut slot, Some(REPLY_MS)) {
            ReapResult::Out(o, _) => assert_eq!(o.preedit, w("他ㄗ")),
            _ => panic!("expected ReapResult::Out on K+2"),
        }
        assert_eq!(p.now_ms, 2_300);
        assert_eq!(p.timeouts, 0);
        assert!(slot.as_ref().unwrap().inflight.is_empty());
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::REAP_NEXT_KEY, 1_300)));
    }

    #[test]
    fn pending_key_row4_esc_zero_io_closes_pipe_without_incrementing_timeouts() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));
        let writes_before = p.written.len();
        p.timeouts = 1;
        p.now_ms = 1_800;
        p.escape(&mut slot);
        assert!(slot.is_none(), "Esc closes pipe immediately");
        assert_eq!(p.written.len(), writes_before, "Esc performs ZERO pipe writes");
        assert_eq!(p.timeouts, 1, "Esc does not increment or reset TIMEOUTS");
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::ESC_ESCAPE, 800)));
    }

    #[test]
    fn pending_key_row5_5s_expiry_and_broken_pipe_open_breaker_on_second_timeout() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));

        // 5s deadline expires at 6500ms -> closes pipe, increments timeouts to 1.
        p.now_ms = 6_500;
        assert_eq!(p.peek(&slot), PeekPending::Expired);
        assert!(matches!(p.reap(&mut slot, None), ReapResult::Failed { timed_out_5s: true }));
        assert!(slot.is_none());
        assert_eq!(p.timeouts, 1);
        assert!(!p.blocked());
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::TIMEOUT_5S, 5_500)));

        // Reconnect on next key (connect preserves timeouts == 1!), then a non-PendingKey timeout (read > 0) opens 10s breaker!
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 4, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, false), Reply::Pass));
        assert!(p.blocked(), "2nd timeout after reconnect must open 10s circuit breaker");

        // Invalid header during PendingKey -> PeekPending::Broken -> ReapResult::Failed { timed_out_5s: false }.
        let mut p2 = MockPipe::new(1_000);
        let mut slot2 = Some(ConnState::new());
        slot2.as_mut().unwrap().composing = true;
        p2.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p2.send_key(&mut slot2, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));
        p2.peek_override = Some(Ok(PeekFrameStatus::Broken));
        assert_eq!(p2.peek(&slot2), PeekPending::Broken);
        p2.peek_override = Some(Ok(PeekFrameStatus::Broken));
        assert!(matches!(p2.reap(&mut slot2, None), ReapResult::Failed { timed_out_5s: false }));
        assert!(slot2.is_none());
        assert!(p2.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::BROKEN_OR_BAD, u64::from(ERR_BAD_DATA_CODE))));
    }

    #[test]
    fn pending_key_row8_menu_action_ignored_during_pending_key() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));
        let writes_before = p.written.len();
        assert!(p.menu_action(&mut slot, MenuAction::TogglePrediction).is_none());
        assert_eq!(p.written.len(), writes_before, "MenuAction sends nothing while PendingKey is active");
        assert!(slot.is_some());
    }

    /// The taskbar menu refreshes the settings; with a key owed that would put a second question behind it, and the key's answer would
    /// then read as malformed.
    #[test]
    fn get_config_while_a_key_is_pending_asks_nothing_and_keeps_the_key() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));
        let sent = p.written.len();
        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(out_pre("他", true))).unwrap()));
        assert!(p.get_config(&mut slot));
        assert_eq!(p.written.len(), sent, "nothing sent");
        assert_eq!((p.reads.len(), slot.as_ref().unwrap().inflight.front().unwrap().seq), (1, 1), "the answer is left for the key");
    }

    #[test]
    fn pending_key_row9_transfer_to_late_lets_get_config_skip_late_out() {
        let mut p = MockPipe::new(1_000);
        let mut slot = Some(ConnState::new());
        slot.as_mut().unwrap().composing = true;
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 0, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, true), Reply::Pending));
        assert_eq!(slot.as_ref().unwrap().inflight.front().unwrap().seq, 1);

        p.now_ms = 1_700;
        p.transfer_to_late(&mut slot);
        assert!(slot.is_some() && slot.as_ref().unwrap().inflight.is_empty());
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::FOCUS_LATE, 700)));

        // Late Out(seq 1) arrives before Config(seq 2) for GetConfig -> skipped cleanly!
        let cfg_v3 = ClientConfig { config_gen: 3, ..ClientConfig::default() };
        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(out_pre("他", true))).unwrap()));
        p.reads.push_back(MockRead::Frame(proto::encode_server(2, &ServerMsg::Config(cfg_v3)).unwrap()));
        assert!(p.get_config(&mut slot));
        assert_eq!(slot.as_ref().unwrap().config.config_gen, 3);
    }

    #[test]
    fn connect_preserves_timeouts_and_second_timeout_opens_breaker_while_out_resets_it() {
        // Case A: timeout 1 (read > 0) -> reconnect -> timeout 2 (read > 0) => opens breaker (client.rs:1046 fix).
        let mut p = MockPipe::new(1_000);
        let mut slot = None;
        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 4, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, false), Reply::Pass));
        assert_eq!(p.timeouts, 1);
        assert!(!p.blocked());

        p.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 4, 500));
        assert!(matches!(p.send_key(&mut slot, 7, Key { kind: 1, ch: 'b' as u32, modifiers: 0 }, false), Reply::Pass));
        assert_eq!(p.connect_count, 2, "reconnected before second timeout");
        assert!(p.blocked(), "connect() must NOT reset TIMEOUTS; second timeout opens breaker");

        // Case B: timeout 1 (read > 0) -> reconnect -> ServerMsg::Out resets TIMEOUTS to 0 -> another single timeout does not trip breaker.
        let mut p2 = MockPipe::new(1_000);
        let mut slot2 = None;
        p2.reads.push_back(MockRead::Err(ERR_TIMEOUT_CODE, 4, 500));
        assert!(matches!(p2.send_key(&mut slot2, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, false), Reply::Pass));
        assert_eq!(p2.timeouts, 1);

        p2.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(out_pre("ㄊ", true))).unwrap()));
        assert!(matches!(p2.send_key(&mut slot2, 7, Key { kind: 1, ch: 'w' as u32, modifiers: 0 }, false), Reply::Out(_)));
        assert_eq!(p2.timeouts, 0, "ServerMsg::Out resets TIMEOUTS to 0");
    }

    // ---- several keys in flight ----

    fn key_of(i: u32) -> Key {
        Key { kind: 1, ch: 0x4E00 + i, modifiers: 0 }
    }

    fn answer(seq: u64, config_gen: u64, text: &str) -> Vec<u8> {
        proto::encode_server(seq, &ServerMsg::Out(Out { config_gen, ..out_pre(text, false) })).unwrap()
    }

    fn config_frame(seq: u64, config_gen: u64) -> Vec<u8> {
        proto::encode_server(seq, &ServerMsg::Config(ClientConfig { config_gen, ..ClientConfig::default() })).unwrap()
    }

    impl MockPipe {
        fn pipeline(&mut self, slot: &mut Option<ConnState>, i: u32) -> Pipelined {
            let core = slot.as_mut().unwrap();
            let (r, close) = key_pipeline_conn(core, self, 7, key_of(i), &meta(i), true, true);
            assert_eq!(close, r == Pipelined::Failed);
            if close {
                *slot = None;
            }
            r
        }

        /// A connection with `n` keys in flight: the first timed out, the others were sent behind it, 10 ms apart. Seqs 1 to `n`.
        fn in_flight(n: u32) -> (Self, Option<ConnState>) {
            let mut p = Self::new(10_000);
            let mut slot = Some(ConnState::new());
            let reply = p.send_key(&mut slot, 7, key_of(1), true);
            assert!(reply == Reply::Pending);
            for i in 2..=n {
                p.now_ms += 10;
                assert_eq!(p.pipeline(&mut slot, i), Pipelined::Queued);
            }
            assert_eq!(slot.as_ref().unwrap().inflight.len(), n as usize);
            (p, slot)
        }
    }

    fn seq_of(frame: &[u8]) -> (u64, ClientMsg) {
        proto::decode_client(frame).unwrap()
    }

    #[test]
    fn keys_typed_in_a_pause_are_all_answered_in_order() {
        for n in [1u32, 2, 8, 63, 64] {
            let (mut p, mut slot) = MockPipe::in_flight(n);
            // Every key went out once, in order, before anything was answered.
            let sent: Vec<(u64, u32)> = p.written.iter().map(|f| match seq_of(f) {
                (seq, ClientMsg::Key { ctx: 7, key, left_context, .. }) if left_context.is_empty() => (seq, key.ch - 0x4E00),
                _ => panic!("only keys of this context, without left context"),
            }).collect();
            assert_eq!(sent, (1..=n).map(|i| (u64::from(i), i)).collect::<Vec<_>>());
            // The host goes on 750 ms after the first timeout: the pause was 1.25 s.
            p.reads.push_back(MockRead::DelayThenFrame { wait_ms: 200, frame: answer(1, 0, "1") });
            p.reads.extend((2..=n).map(|i| MockRead::Frame(answer(u64::from(i), 0, &i.to_string()))));
            for i in 1..=n {
                match p.reap(&mut slot, Some(REPLY_MS)) {
                    ReapResult::Out(o, m) => assert!(o.preedit == w(&i.to_string()) && m.vk == if i == 1 { 0x4E01 } else { i }, "{i} of {n}"),
                    _ => panic!("{i} of {n}"),
                }
            }
            assert!(slot.as_ref().unwrap().inflight.is_empty() && p.reap(&mut slot, None) == ReapResult::NoPending);
            assert_eq!((p.timeouts, p.written.len()), (0, n as usize));
        }
    }

    #[test]
    fn the_65th_key_is_not_sent_and_the_connection_stays() {
        let (mut p, mut slot) = MockPipe::in_flight(64);
        assert_eq!(p.pipeline(&mut slot, 65), Pipelined::Refused);
        assert_eq!((p.written.len(), slot.as_ref().unwrap().inflight.len()), (64, 64));
        assert_eq!(p.written.iter().map(Vec::len).sum::<usize>(), 64 * 41, "a full queue fits in the 4,096 bytes of the pipe");
        // One answer makes room for one key.
        p.reads.push_back(MockRead::Frame(answer(1, 0, "1")));
        assert!(matches!(p.reap(&mut slot, None), ReapResult::Out(..)));
        assert_eq!(p.pipeline(&mut slot, 65), Pipelined::Queued);
        assert_eq!(p.pipeline(&mut slot, 66), Pipelined::Refused);
        assert!(p.timings.contains(&(timing::EV_PENDING_KEY, timing::pending_key_ev::PIPELINED, 64)));
    }

    #[test]
    fn a_key_is_not_sent_behind_keys_of_another_context_or_out_of_time() {
        let (mut p, mut slot) = MockPipe::in_flight(2);
        let core = slot.as_mut().unwrap();
        assert_eq!(core.inflight_owner_ctx(), Some(7));
        assert!(key_pipeline_conn(core, &mut p, 8, key_of(3), &meta(3), true, true) == (Pipelined::Refused, false));
        p.now_ms = 10_000 + REPLY_MS + PENDING_KEY_TIMEOUT_MS;
        assert_eq!(p.pipeline(&mut slot, 3), Pipelined::Refused);
        let mut idle = Some(ConnState::new());
        assert_eq!(p.pipeline(&mut idle, 3), Pipelined::Refused, "with nothing in flight a key goes the ordinary way");
        assert_eq!(p.written.len(), 2);
    }

    #[test]
    fn changed_settings_are_asked_for_once_after_the_last_answer() {
        let (mut p, mut slot) = MockPipe::in_flight(4);
        p.reads.extend((1..=4).map(|i| MockRead::Frame(answer(i, 9, "a"))));
        p.reads.push_back(MockRead::Frame(config_frame(5, 9)));
        for i in 1..=4 {
            assert!(matches!(p.reap(&mut slot, None), ReapResult::Out(..)), "answer {i}");
            let asked = p.written.iter().filter(|f| matches!(seq_of(f).1, ClientMsg::GetConfig)).count();
            assert_eq!(asked, usize::from(i == 4), "after answer {i}");
        }
        assert_eq!(slot.unwrap().config.config_gen, 9);
    }

    #[test]
    fn one_failure_gives_up_every_key_in_flight() {
        let mut half = answer(2, 0, "b");
        half.truncate(10);
        for at in [1u64, 2] {
            let bad: Vec<(&str, MockRead)> = vec![
                ("busy", MockRead::Frame(proto::encode_server(at, &ServerMsg::Busy).unwrap())),
                ("not ready", MockRead::Frame(proto::encode_server(at, &ServerMsg::NotReady).unwrap())),
                ("the answer to a later key", MockRead::Frame(answer(at + 1, 0, "x"))),
                ("half a frame", MockRead::Err(ERR_TIMEOUT_CODE, 10, 0)),
                ("a broken pipe", MockRead::Err(ERR_BROKEN_PIPE_CODE, 0, 0)),
            ];
            for (what, read) in bad {
                let (mut p, mut slot) = MockPipe::in_flight(4);
                let before = p.written.len();
                if at == 2 {
                    p.reads.push_back(MockRead::Frame(answer(1, 0, "a")));
                    assert!(matches!(p.reap(&mut slot, None), ReapResult::Out(..)));
                }
                p.reads.push_back(read);
                p.reads.extend((at + 1..=4).map(|i| MockRead::Frame(answer(i, 0, "z"))));
                assert!(p.reap(&mut slot, Some(REPLY_MS)) == ReapResult::Failed { timed_out_5s: false }, "{what} at {at}");
                assert!(slot.is_none(), "{what} at {at}: the connection closes");
                assert!(p.timeouts <= 1 && p.written.len() == before, "{what} at {at}: nothing is sent again");
            }
        }
        // The queue is empty as soon as a failure is known, not only when the connection is dropped.
        let (mut p, mut slot) = MockPipe::in_flight(4);
        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Busy).unwrap()));
        let core = slot.as_mut().unwrap();
        assert!(reap_pending_key_conn(core, &mut p, None) == (ReapResult::Failed { timed_out_5s: false }, true) && core.inflight.is_empty());
        for (peek, timeouts) in [(PeekPending::Expired, 1), (PeekPending::Broken, 0)] {
            let (mut p, mut slot) = MockPipe::in_flight(4);
            let core = slot.as_mut().unwrap();
            for nothing in [PeekPending::None, PeekPending::Waiting, PeekPending::Ready] {
                assert!(!fail_pending_key_conn(core, &mut p, nothing) && core.inflight.len() == 4);
            }
            assert!(fail_pending_key_conn(core, &mut p, peek) && core.inflight.is_empty() && p.timeouts == timeouts, "{peek:?}");
        }
        // Out of time: counted once, not once for each key.
        let (mut p, mut slot) = MockPipe::in_flight(8);
        p.now_ms = 10_000 + REPLY_MS + PENDING_KEY_TIMEOUT_MS;
        assert!(p.reap(&mut slot, None) == ReapResult::Failed { timed_out_5s: true });
        assert!(slot.is_none() && p.timeouts == 1 && !p.blocked());
    }

    #[test]
    fn each_key_has_its_own_five_and_a_half_seconds() {
        // The first went out at 10,000 and timed out at 10,500; the second went out at 10,510.
        let (mut p, mut slot) = MockPipe::in_flight(2);
        p.reads.push_back(MockRead::Frame(answer(1, 0, "a")));
        assert!(matches!(p.reap(&mut slot, None), ReapResult::Out(..)));
        p.now_ms = 16_009;
        assert_eq!(p.peek(&slot), PeekPending::Waiting);
        p.now_ms = 16_010;
        assert_eq!(p.peek(&slot), PeekPending::Expired);
        assert!(p.reap(&mut slot, None) == ReapResult::Failed { timed_out_5s: true } && p.timeouts == 1);
    }

    #[test]
    fn a_key_that_cannot_be_written_gives_up_the_ones_in_front() {
        let (mut p, mut slot) = MockPipe::in_flight(3);
        p.write_err = Some(ERR_TIMEOUT_CODE);
        assert_eq!(p.pipeline(&mut slot, 4), Pipelined::Failed);
        assert!(slot.is_none() && p.timeouts == 1 && p.written.len() == 3);
    }

    #[test]
    fn nothing_else_is_asked_while_keys_are_in_flight() {
        let (mut p, mut slot) = MockPipe::in_flight(5);
        assert!(p.get_config(&mut slot));
        let core = slot.as_mut().unwrap();
        assert!(menu_action_conn(core, &mut p, MenuAction::ToggleRerank) == (None, true));
        assert!(set_full_width_if_connected_conn(core, &mut p, 9, false) && core.pending_fw_clears == [9]);
        assert!(core.flush_fw_clears(&mut p) && !core.may_idle_close());
        core.composing = false;
        assert!(!core.may_idle_close());
        let mut tap = MockShiftTapConfigPort::new(true, ClientConfig::default());
        assert!(config_for_shift_tap_conn(&mut slot, &mut tap).is_some());
        assert_eq!((p.written.len(), slot.unwrap().inflight.len()), (5, 5));
    }

    /// The App ran its message loop while a session was asked for, and a key came in there and timed out: what was to be sent in that session is not.
    #[test]
    fn what_comes_behind_a_key_in_flight_unseen_is_not_sent_and_breaks_nothing() {
        let (mut p, mut slot) = MockPipe::in_flight(3);
        assert!(p.send_key(&mut slot, 7, key_of(4), true) == Reply::Pending);
        assert!(p.send_key(&mut slot, 9, key_of(4), false) == Reply::Pending, "nor one of another field");
        let core = slot.as_mut().unwrap();
        for m in [
            ClientMsg::Pick { ctx: 7, index: 0, allow_learning: true },
            ClientMsg::Page { ctx: 7, delta: 1 },
            ClientMsg::SetAscii { ctx: 7, on: true, allow_learning: true },
        ] {
            assert!(matches!(core.call_msg(&mut p, m), Err(Step::Behind)));
        }
        assert!(matches!(set_full_width_conn(core, &mut p, 7, true), Err(Step::Behind)));
        assert!(set_full_width_if_connected_conn(core, &mut p, 7, true), "the connection stays");
        assert!(insert_symbol_conn(core, &mut p, 7, &[0x3001], true, true) == (Reply::Pending, false));
        assert!(core.unread == 3 * KEY_BYTES && core.composing && core.late.is_empty());
        assert_eq!((p.written.len(), core.inflight_seqs().len(), p.timeouts), (3, 3, 0));
        // Every key in flight still gets its own answer, and the next key goes out.
        p.reads.extend((1..=4).map(|i| MockRead::Frame(answer(i, 0, &i.to_string()))));
        for i in 1..=3 {
            let ReapResult::Out(o, m) = p.reap(&mut slot, None) else { panic!("key {i}") };
            assert!(o == out_pre(&i.to_string(), false) && m == meta(if i == 1 { key_of(1).ch } else { i }));
        }
        assert!(p.send_key(&mut slot, 7, key_of(5), true) == Reply::Out(out_pre("4", false)));
    }

    #[test]
    fn keys_left_behind_by_the_focus_are_answered_into_nothing() {
        let (mut p, mut slot) = MockPipe::in_flight(8);
        p.transfer_to_late(&mut slot);
        let core = slot.as_mut().unwrap();
        assert!(core.inflight.is_empty() && core.late.owed() == 8);
        let by = p.now_ms + POLL_MS;
        assert!(core.send(&mut p, &ClientMsg::Release { ctx: 7 }, by).is_ok());
        p.reads.extend((1..=8).map(|i| MockRead::Frame(answer(i, 0, "舊"))));
        p.reads.push_back(MockRead::Frame(answer(10, 0, "新")));
        assert!(p.send_key(&mut slot, 8, key_of(1), false) == Reply::Out(out_pre("新", false)));
        assert!(slot.unwrap().late.is_empty());
    }

    #[test]
    fn a_pipe_that_would_run_full_refuses_the_key_and_keeps_the_others() {
        // 64 keys in one field, the focus moves, and the user goes on in another: the host has read none of it. `units`: the left context of a first key.
        for units in [0usize, 28, 64, 128] {
            let left = vec![0x4E00u16; units];
            let (mut p, mut slot) = (MockPipe::new(10_000), Some(ConnState::new()));
            let first = |p: &mut MockPipe, slot: &mut Option<ConnState>| {
                let (attempt, close) = key_attempt_conn(slot.as_mut().unwrap(), p, 7, key_of(1), false, false, &left, &meta(1), false);
                assert!(matches!(attempt, KeyAttempt::Done(Reply::Pending)) && !close, "{units}");
            };
            first(&mut p, &mut slot);
            assert_eq!((2..100).take_while(|i| p.pipeline(&mut slot, *i) == Pipelined::Queued).count(), 63, "one field fills the queue, {units}");
            p.transfer_to_late(&mut slot);
            let by = p.now_ms + POLL_MS;
            slot.as_mut().unwrap().send(&mut p, &ClientMsg::Release { ctx: 7 }, by).unwrap();
            first(&mut p, &mut slot);
            let sent = (2..100).take_while(|i| p.pipeline(&mut slot, *i) == Pipelined::Queued).count();
            assert!((14..63).contains(&sent), "{sent} keys behind the first, {units}");
            assert_eq!(slot.as_ref().unwrap().inflight.len(), sent + 1, "and they are all kept");
            // One more change of focus still fits.
            p.transfer_to_late(&mut slot);
            slot.as_mut().unwrap().send(&mut p, &ClientMsg::Release { ctx: 7 }, by).unwrap();
            first(&mut p, &mut slot);
            let bytes = p.written.iter().map(Vec::len).sum::<usize>();
            assert!(bytes <= 4_096 && slot.as_ref().unwrap().unread == bytes, "{bytes} bytes, {units}");
        }
    }

    #[test]
    fn an_answer_says_how_much_the_host_has_read() {
        let (mut p, mut slot) = MockPipe::in_flight(4);
        assert_eq!(slot.as_ref().unwrap().unread, 4 * KEY_BYTES);
        for (seq, left) in [(1u64, 3usize), (2, 2), (3, 1), (4, 0)] {
            p.reads.push_back(MockRead::Frame(answer(seq, 0, "字")));
            assert!(matches!(p.reap(&mut slot, None), ReapResult::Out(..)));
            assert_eq!(slot.as_ref().unwrap().unread, left * KEY_BYTES, "after answer {seq}");
        }
    }

    #[test]
    fn an_answer_owed_to_the_field_before_says_nothing_about_what_lies_behind_it() {
        // Behind the 8 keys of the field before come a `Release` and a first key with 256 bytes of left context: more than 41 bytes a message.
        let (mut p, mut slot) = MockPipe::in_flight(8);
        p.transfer_to_late(&mut slot);
        let by = p.now_ms + POLL_MS;
        let core = slot.as_mut().unwrap();
        core.send(&mut p, &ClientMsg::Release { ctx: 7 }, by).unwrap();
        let (attempt, close) = key_attempt_conn(core, &mut p, 7, key_of(1), false, false, &[0x4E00; 128], &meta(1), false);
        assert!(matches!(attempt, KeyAttempt::Done(Reply::Pending)) && !close);
        let bytes = p.written.iter().map(Vec::len).sum::<usize>();
        assert_eq!(core.unread, bytes);
        p.reads.extend((1..=8).map(|i| MockRead::Frame(answer(i, 0, "舊"))));
        assert!(matches!(p.reap(&mut slot, None), ReapResult::StillPending));
        let core = slot.as_ref().unwrap();
        assert!(core.late.is_empty() && core.unread == bytes, "{} of {bytes}", core.unread);
        p.reads.push_back(MockRead::Frame(answer(10, 0, "新")));
        assert!(matches!(p.reap(&mut slot, None), ReapResult::Out(..)));
        assert_eq!(slot.unwrap().unread, 0);
    }

    #[test]
    fn a_connection_owes_at_most_two_full_queues() {
        for (owed, keep) in [(64u32, true), (65, false)] {
            let (mut p, mut slot) = MockPipe::in_flight(64);
            let core = slot.as_mut().unwrap();
            assert!(core.late.owe(0, owed));
            p.transfer_to_late(&mut slot);
            assert_eq!(slot.is_some(), keep, "{owed} owed before");
            if let Some(core) = &slot {
                assert_eq!(core.late.owed(), 128);
            }
        }
        let mut late = Late::default();
        assert!(late.owe(5, 128) && !late.owe(9, 1) && !late.timed_out(9, 0));
        assert_eq!(late.owed(), 128, "refused whole, nothing changed");
        assert!(matches!(late.judge(9, 10), Seq::Bad), "and the refused seq is not one that is owed");
    }

    #[test]
    fn esc_gives_up_every_key_without_io() {
        let (mut p, mut slot) = MockPipe::in_flight(6);
        p.escape(&mut slot);
        assert!(slot.is_none() && p.written.len() == 6 && p.timeouts == 0);
    }

    /// The queue's memory, to see that nothing is left of a key that is gone.
    fn raw(q: &Inflight) -> Vec<u8> {
        let p = q.keys.as_ptr().cast::<u8>();
        // SAFETY: `InflightKey` has no padding (its size is the sum of its fields), so every byte of the array is initialized; read-only.
        (0..std::mem::size_of_val(&q.keys)).map(|i| unsafe { p.add(i).read_volatile() }).collect()
    }

    #[test]
    fn a_key_that_leaves_the_queue_is_zeroed_where_it_lay() {
        let entry = |i: u64| {
            let m = PendingKeyMeta { vk: 0x41, mods: 0x1F, composing_before: true, is_shift_space: true, t_start_us: u64::MAX };
            InflightKey { _pad: [0xFF; 7], ..InflightKey::new(i, u64::MAX, u64::MAX, u64::MAX, Key { kind: 7, ch: 0, modifiers: 1 }, &m) }
        };
        let mut q = Inflight::new();
        // Round the end of the ring twice.
        for round in 0..3 {
            for i in 1..=40 {
                assert!(q.push(entry(i)));
            }
            assert!(raw(&q).iter().any(|b| *b != 0));
            for i in 1..=40 {
                assert_eq!(q.front().unwrap().seq, i);
                assert!(q.pop_front().unwrap() == PendingKeyMeta { vk: 0x41, mods: 0x1F, composing_before: true, is_shift_space: true, t_start_us: u64::MAX });
            }
            assert!(q.pop_front().is_none() && raw(&q).iter().all(|b| *b == 0), "round {round}");
        }
        for i in 0..64 {
            assert!(q.push(entry(i)));
        }
        assert!(!q.push(entry(64)) && q.is_full() && q.last_seq() == Some(63));
        q.clear();
        assert!(q.is_empty() && raw(&q).iter().all(|b| *b == 0));
        // And when the connection goes.
        let mut q = std::mem::ManuallyDrop::new(q);
        assert!(q.push(entry(1)));
        // SAFETY: dropped once; its memory stays in place and `raw` reads bytes that were written.
        unsafe { std::mem::ManuallyDrop::drop(&mut q) };
        assert!(raw(&q).iter().all(|b| *b == 0));
    }

    #[test]
    fn learning_is_allowed_only_by_both() {
        for (field, process) in [(true, true), (true, false), (false, true), (false, false)] {
            let (mut p, mut slot) = MockPipe::in_flight(1);
            let r = key_pipeline_conn(slot.as_mut().unwrap(), &mut p, 7, key_of(2), &meta(2), field, process);
            assert!(r == (Pipelined::Queued, false));
            assert!(matches!(seq_of(p.written.last().unwrap()).1, ClientMsg::Key { allow_learning, .. } if allow_learning == (field && process)));
        }
    }

    #[test]
    fn waiting_for_several_keys_shares_one_deadline() {
        let (mut p, mut slot) = MockPipe::in_flight(64);
        p.reads.extend((1..=64).map(|i| MockRead::DelayThenFrame { wait_ms: 400, frame: answer(i, 0, "a") }));
        let (t0, until) = (p.now_ms, p.now_ms + REPLY_MS);
        let mut taken = 0;
        while let (ReapResult::Out(..), false) = reap_pending_key_conn(slot.as_mut().unwrap(), &mut p, Some(until)) {
            taken += 1;
        }
        assert_eq!((taken, p.now_ms - t0), (1, REPLY_MS));
        assert_eq!(slot.unwrap().inflight.len(), 63);
    }

    #[test]
    fn answers_that_are_dropped_leave_no_text_in_freed_memory() {
        use crate::freed::{self, Watch};
        const MARK: &str = "善解";
        let (mut p, mut slot) = MockPipe::in_flight(64);
        p.transfer_to_late(&mut slot);
        let core = slot.as_mut().unwrap();
        for i in 1..=64 {
            p.reads.push_back(MockRead::Frame(answer(i, 0, MARK)));
        }
        // Then one that is malformed: a seq nobody waits for.
        p.reads.push_back(MockRead::Frame(answer(99, 0, MARK)));
        let _w = Watch::new(&[MARK]);
        let by = p.now_ms + REPLY_MS;
        assert!(core.answer_counted(&mut p, 65, by).is_err());
        assert_eq!(freed::seen(), 0, "64 late answers and a malformed one");
        // Well-formed on the wire, refused by the client's own checks.
        let bad = Out { ran: false, ..out_pre(MARK, false) };
        p.reads.push_back(MockRead::Frame(proto::encode_server(66, &ServerMsg::Out(bad)).unwrap()));
        let before = freed::seen();
        assert!(core.answer_counted(&mut p, 66, by).is_err());
        assert_eq!(freed::seen(), before);
        // Well-formed, and of a kind that is no answer to a key.
        let polled = |seq| proto::encode_server(seq, &ServerMsg::Polled(proto::Polled { config_gen: 0, pending: true, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: out_pre(MARK, true) } })).unwrap();
        p.reads.push_back(MockRead::Frame(polled(core.seq + 1)));
        let before = freed::seen();
        assert!(matches!(core.call_msg(&mut p, ClientMsg::Pick { ctx: 7, index: 0, allow_learning: false }), Err(Step::Answer(_))));
        assert_eq!(freed::seen(), before);
        // What is handed on is the caller's, and the watch does see text.
        p.reads.push_back(MockRead::Frame(answer(67, 0, MARK)));
        drop(std::hint::black_box(core.answer_counted(&mut p, 67, by)));
        assert!(freed::seen() > before);
    }

    #[test]
    fn text_may_be_marked_by_the_last_answer_or_by_a_key_in_flight() {
        let mut core = ConnState::new();
        assert!(!core.may_be_marked(true));
        core.marked = true;
        assert!(core.may_be_marked(true) && !core.may_be_marked(false), "a mark goes with its composition");
        core.marked = false;
        // Round the end of the queue too.
        for start in 0..INFLIGHT_MAX {
            for at in 0..3u64 {
                core.inflight = Inflight::new();
                core.inflight.head = start;
                for i in 0..3 {
                    // Pressed with Caps Lock on, which does not say what was sent.
                    let meta = PendingKeyMeta { vk: 0x25, mods: 0x11, composing_before: true, is_shift_space: false, t_start_us: 0 };
                    let sent = Key { kind: 7, ch: 0, modifiers: if i == at { 1 } else { 0x11 } };
                    assert!(core.inflight.push(InflightKey::new(i + 1, 0, 0, 7, sent, &meta)));
                }
                assert!(core.may_be_marked(true) && core.may_be_marked(false));
                for i in 0..3 {
                    core.inflight.pop_front();
                    assert_eq!(core.may_be_marked(true), i < at, "from {start}, key {at}, {i} answered");
                }
            }
        }
    }

    #[test]
    fn may_pipeline_only_what_does_not_hang_on_the_screen() {
        use PipeKey::*;
        let plain = PipeState::default();
        for (k, plain_ok, window_ok, shift_ok) in [
            (Letter, true, true, true),
            (PickLetter, true, true, true),
            (Symbol, true, false, true),
            (Space, true, false, false),
            (Backspace, true, false, true),
            (Other, false, false, false),
        ] {
            assert_eq!(may_pipeline(k, plain), plain_ok, "{k:?}");
            assert_eq!(may_pipeline(k, PipeState { window: true, ..plain }), window_ok, "{k:?} with the window open");
            assert_eq!(may_pipeline(k, PipeState { shift: true, ..plain }), shift_ok, "{k:?} with Shift");
            // A window that names letters holds the letters that pick from it, and them only.
            let named = PipeState { window: true, letters_pick: true, ..plain };
            assert_eq!(may_pipeline(k, named), window_ok && k != PickLetter, "{k:?} with letters named");
            assert_eq!(may_pipeline(k, PipeState { shift: true, ..named }), may_pipeline(k, PipeState { shift: true, window: true, ..plain }), "{k:?} with letters named, and Shift");
            // What is marked holds Backspace, and it only.
            assert_eq!(may_pipeline(k, PipeState { marked: true, ..plain }), plain_ok && k != Backspace, "{k:?} with a mark");
            for never in [PipeState { chord: true, ..plain }, PipeState { ascii_mode: true, ..plain }, PipeState { private: true, ..plain }] {
                assert!(!may_pipeline(k, never), "{k:?} {never:?}");
            }
        }
    }

    struct MockShiftTapConfigPort {
        pipe: MockPipe,
        pipe_alive: bool,
        host_pipe_present: bool,
        welcome_cfg: ClientConfig,
        launched: bool,
        connect_existing_calls: u32,
    }

    impl MockShiftTapConfigPort {
        fn new(host_pipe_present: bool, welcome_cfg: ClientConfig) -> Self {
            Self {
                pipe: MockPipe::new(1_000),
                pipe_alive: true,
                host_pipe_present,
                welcome_cfg,
                launched: false,
                connect_existing_calls: 0,
            }
        }
    }

    impl ShiftTapConfigPort for MockShiftTapConfigPort {
        fn blocked(&self) -> bool {
            self.pipe.blocked()
        }
        fn peek_alive(&self, _core: &ConnState) -> bool {
            self.pipe_alive
        }
        fn get_config(&mut self, core: &mut ConnState) -> bool {
            core.get_config_on(&mut self.pipe)
        }
        fn connect_existing(&mut self) -> Option<ConnState> {
            self.connect_existing_calls += 1;
            if !self.host_pipe_present {
                // ERROR_FILE_NOT_FOUND in connect_inner(..., allow_launch=false):
                // returns None immediately without setting `launched` or tripping circuit breaker.
                return None;
            }
            let mut cs = ConnState::new();
            cs.config = self.welcome_cfg;
            self.pipe.last_cfg = Some(self.welcome_cfg);
            Some(cs)
        }
    }

    #[test]
    fn config_for_shift_tap_refreshes_live_reconnects_after_60s_idle_and_never_launches_host() {
        // (a) Live connection refreshes stale shift_toggle / shift_side via T_GET_CONFIG.
        let stale_cfg = ClientConfig { config_gen: 1, shift_toggle: false, shift_side: 0, ..ClientConfig::default() };
        let fresh_cfg = ClientConfig { config_gen: 2, shift_toggle: true, shift_side: 1, ..ClientConfig::default() };
        let mut port_a = MockShiftTapConfigPort::new(true, fresh_cfg);
        let mut slot_a = Some(ConnState { config: stale_cfg, ..ConnState::new() });
        port_a.pipe.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Config(fresh_cfg)).unwrap()));
        let got_a = config_for_shift_tap_conn(&mut slot_a, &mut port_a).expect("live config");
        assert!(got_a.shift_toggle && got_a.shift_side == 1 && got_a.config_gen == 2);
        assert!(port_a.pipe.last_cfg == Some(fresh_cfg));
        assert_eq!(port_a.connect_existing_calls, 0);
        assert!(!port_a.launched);

        // (b) Disconnected after 60 s idle (slot == None) with stale LAST_CONFIG (shift_toggle = false)
        //     reconnects via connect_existing, picks up flipped shift_toggle = true, and updates LAST_CONFIG.
        let flipped_cfg = ClientConfig { config_gen: 3, shift_toggle: true, shift_side: 2, ..ClientConfig::default() };
        let mut port_b = MockShiftTapConfigPort::new(true, flipped_cfg);
        port_b.pipe.last_cfg = Some(stale_cfg);
        let mut slot_b = None;
        let got_b = config_for_shift_tap_conn(&mut slot_b, &mut port_b).expect("reconnected existing host");
        assert!(got_b.shift_toggle && got_b.shift_side == 2);
        assert!(port_b.pipe.last_cfg == Some(flipped_cfg));
        assert_eq!(port_b.connect_existing_calls, 1);
        assert!(!port_b.launched);

        // (c) No running host pipe returns None, NEVER launches host (`launched == false`), and never trips breaker.
        let mut port_c = MockShiftTapConfigPort::new(false, fresh_cfg);
        let mut slot_c = None;
        assert!(config_for_shift_tap_conn(&mut slot_c, &mut port_c).is_none());
        assert!(slot_c.is_none());
        assert!(!port_c.launched, "config_for_shift_tap must NEVER spawn shanjie-host.exe");
        assert_eq!(port_c.pipe.timeouts, 0);
        assert!(!port_c.blocked());

        // (d) Dead live pipe falls back once to connect_existing.
        let mut port_d = MockShiftTapConfigPort::new(true, flipped_cfg);
        port_d.pipe_alive = false;
        let mut slot_d = Some(ConnState { config: stale_cfg, ..ConnState::new() });
        let got_d = config_for_shift_tap_conn(&mut slot_d, &mut port_d).expect("reconnect on dead peek");
        assert!(got_d.shift_toggle && got_d.shift_side == 2);
        assert_eq!(port_d.connect_existing_calls, 1);
        assert!(!port_d.launched);
    }

    /// The key's answer comes first: a poll sent behind it would take that for its own, and the connection would be given up.
    #[test]
    fn doorbell_poll_conn_sends_nothing_behind_a_key_in_flight() {
        let mut p = MockPipe::new(1_000);
        let mut core = ConnState::new();
        let meta = PendingKeyMeta { vk: 0x41, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 0 };
        assert!(core.inflight.push(InflightKey::new(1, 5_000, 0, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, &meta)));
        let seq = core.seq;
        assert!(matches!(poll_conn(&mut core, &mut p, 7, 0), Asked::Running), "ask again later");
        assert!(p.written.is_empty() && p.now_ms == 1_000 && core.seq == seq && core.inflight.front().is_some_and(|k| k.seq == 1));
    }

    #[test]
    fn poll_snapshot_allowed_restricts_open_bar_to_flypy_and_pinyin() {
        let passive = out_pre("你", false);
        for layout in [0u8, 1, 2, 3] {
            assert!(poll_snapshot_allowed(layout, &passive), "closed/passive snapshot allowed for layout {layout}");
        }

        let mut open_bar = out_pre("你好", false);
        open_bar.candidates = vec![w("你好"), w("擬好")];
        open_bar.candidate_selected = 0;
        open_bar.candidate_first = 0;
        open_bar.candidate_total = 2;
        open_bar.candidate_columns = 0;

        assert!(!poll_snapshot_allowed(0, &open_bar), "Standard must reject open-bar snapshot");
        assert!(!poll_snapshot_allowed(1, &open_bar), "ETen must reject open-bar snapshot");
        assert!(poll_snapshot_allowed(2, &open_bar), "Flypy allows top-of-page unexpanded open-bar snapshot");
        assert!(poll_snapshot_allowed(3, &open_bar), "Pinyin allows top-of-page unexpanded open-bar snapshot");

        let mut moved = open_bar.clone();
        moved.candidate_selected = 1;
        assert!(!poll_snapshot_allowed(2, &moved), "moved selection must fail snapshot check for Flypy");
        assert!(!poll_snapshot_allowed(3, &moved), "moved selection must fail snapshot check for Pinyin");

        let mut paged = open_bar.clone();
        paged.candidate_first = 9;
        paged.candidate_total = 11;
        assert!(!poll_snapshot_allowed(2, &paged), "non-first-page snapshot must fail for Flypy");
        assert!(!poll_snapshot_allowed(3, &paged), "non-first-page snapshot must fail for Pinyin");

        let mut expanded = open_bar;
        expanded.candidate_columns = 9;
        assert!(!poll_snapshot_allowed(2, &expanded), "expanded grid snapshot must fail for Flypy");
        assert!(!poll_snapshot_allowed(3, &expanded), "expanded grid snapshot must fail for Pinyin");
    }

    #[test]
    fn menu_action_short_circuits_toggle_simplified_on_version_mismatch_and_keeps_link() {
        let mut p = MockPipe::new(1_000);
        let mut core = ConnState::new();
        core.version_mismatch = true;
        core.config.simplified_output = false;

        let (cfg, keep) = menu_action_conn(&mut core, &mut p, MenuAction::ToggleSimplifiedOutput);
        assert!(cfg.is_none(), "version_mismatch must refuse ToggleSimplifiedOutput");
        assert!(keep, "short-circuit must keep connection alive");
        assert!(p.written.is_empty(), "zero frames may be written on pipe under version_mismatch");
        assert_eq!(core.seq, 0, "seq must not advance on short-circuit");

        let (res, keep2) = menu_action_with_prev_conn(&mut core, &mut p, MenuAction::ToggleSimplifiedOutput);
        assert!(res.is_none() && keep2);
        assert!(p.written.is_empty(), "menu_action_with_prev_conn must also write zero frames");
    }

    #[test]
    fn menu_action_with_prev_captures_pre_toggle_state_for_cold_start_and_rate_limit() {
        let mut p = MockPipe::new(2_000);
        let mut core = ConnState::new();
        // Simulate cold-start Welcome having populated simplified_output = true before sending T_MENU_ACTION.
        core.config = ClientConfig { config_gen: 3, simplified_output: true, ..ClientConfig::default() };

        // 1. Cold-start 1 -> 0 toggle: prev_simplified = Some(true), updated = false.
        let cfg_off = ClientConfig { config_gen: 4, simplified_output: false, ..ClientConfig::default() };
        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Config(cfg_off)).unwrap()));
        let (res, keep) = menu_action_with_prev_conn(&mut core, &mut p, MenuAction::ToggleSimplifiedOutput);
        assert!(keep);
        let (prev, got) = res.expect("cold-start toggle succeeded");
        assert_eq!(prev, Some(true), "prev_simplified captured from post-Welcome config");
        assert!(!got.simplified_output);
        assert_eq!(p.written.len(), 1);
        assert!(matches!(
            proto::decode_client(&p.written[0]),
            Some((1, ClientMsg::MenuAction { action })) if action == MenuAction::ToggleSimplifiedOutput as u8
        ));

        // 2. Normal 0 -> 1 toggle: prev_simplified = Some(false), updated = true.
        let cfg_on = ClientConfig { config_gen: 5, simplified_output: true, ..ClientConfig::default() };
        p.reads.push_back(MockRead::Frame(proto::encode_server(2, &ServerMsg::Config(cfg_on)).unwrap()));
        let (res2, keep2) = menu_action_with_prev_conn(&mut core, &mut p, MenuAction::ToggleSimplifiedOutput);
        assert!(keep2);
        let (prev2, got2) = res2.expect("0 -> 1 toggle succeeded");
        assert_eq!(prev2, Some(false));
        assert!(got2.simplified_output);

        // 3. Host <150 ms MENU_WRITE_LAST rate-limited no-op (1 -> 1): prev == Some(got.simplified_output).
        p.reads.push_back(MockRead::Frame(proto::encode_server(3, &ServerMsg::Config(cfg_on)).unwrap()));
        let (res3, keep3) = menu_action_with_prev_conn(&mut core, &mut p, MenuAction::ToggleSimplifiedOutput);
        assert!(keep3);
        let (prev3, got3) = res3.expect("rate-limited Config reply returned");
        assert_eq!(prev3, Some(true));
        assert!(got3.simplified_output);
    }

    /// WIN-S1-FW-CAPSHIFT-1 (SEC-05): `set_full_width_conn` NEVER overwrites `ConnState.composing`,
    /// `sanitize_mismatched_out` preserves `out.full_width`, and `bump_conn_gen` advances `conn_gen()`.
    #[test]
    fn sec05_set_full_width_preserves_composing_and_mismatch_preserves_full_width() {
        let mut p = MockPipe::new(3_000);
        let mut core = ConnState::new();
        core.composing = true;
        core.letters_pick = true;
        core.version_mismatch = true;

        // Reply with empty preedit + full_width = true (simulating non-owner or version-mismatched reply):
        // ConnState.composing MUST remain true, and out.full_width MUST survive sanitize_mismatched_out!
        let mut reply = out_pre("", false);
        reply.full_width = true;
        p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(reply)).unwrap()));

        let (o, keep) = set_full_width_conn(&mut core, &mut p, 42, true).ok().expect("set_full_width_conn succeeds");
        assert!(keep);
        assert!(o.full_width, "SEC-05: sanitize_mismatched_out preserves out.full_width");
        assert!(core.composing, "SEC-05: set_full_width_conn MUST NOT clear ConnState.composing");
        assert!(core.letters_pick, "nor what the window of the last key's answer is picked from with");
        assert!(matches!(
            proto::decode_client(&p.written[0]),
            Some((1, ClientMsg::SetFullWidth { ctx: 42, on: true }))
        ));

        // Direct sanitize_mismatched_out check on both true and false.
        for fw in [false, true] {
            let mut o2 = out_pre("測試", false);
            o2.full_width = fw;
            sanitize_mismatched_out(&mut o2);
            assert_eq!(o2.full_width, fw, "sanitize_mismatched_out preserves full_width={fw}");
        }

        // CONN_GEN advances monotonically on bump_conn_gen on this thread, and is isolated from other threads.
        let g0 = conn_gen();
        let other_g = std::thread::spawn(|| bump_conn_gen()).join().unwrap();
        assert_ne!(other_g, 0);
        assert_eq!(conn_gen(), g0, "thread B bumping CONN_GEN must not invalidate thread A's conn_gen");
        let g1 = bump_conn_gen();
        assert_ne!(g1, g0);
        assert_eq!(conn_gen(), g1);
    }

    #[test]
    fn set_full_width_if_connected_defers_while_pending_key_or_late_and_flushes_outside_reap() {
        // 1. Timer reap (wait_up_to_ms == None) & next-key reap (Some(..)): zero extra pipe writes inside reap;
        //    queued clear flushes cleanly afterward when `flush_fw_clears` runs outside `DoEditSession`.
        for wait in [None, Some(500)] {
            let mut p = MockPipe::new(5_000);
            let mut core = ConnState::new();
            core.seq = 1;
            core.inflight.push(InflightKey::new(1, 10_000, 5_000_000, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, &meta(0)));

            // Background context teardown during active PendingKey(1) must NOT write to pipe.
            assert!(set_full_width_if_connected_conn(&mut core, &mut p, 77, false));
            assert!(p.written.is_empty(), "deferred clear must not write while PendingKey is in flight");
            assert_eq!(core.pending_fw_clears, vec![77]);

            // Reaping Out(1) succeeds with ZERO extra SetFullWidth writes inside reap (non-blocking inside DoEditSession).
            p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(out_pre("你", false))).unwrap()));
            let (reap, close) = reap_pending_key_conn(&mut core, &mut p, wait);
            assert!(!close, "reap must keep connection alive");
            assert!(matches!(reap, ReapResult::Out(o, _) if !o.preedit.is_empty()));
            assert!(p.written.is_empty(), "reap must not perform blocking SetFullWidth pipe I/O");
            assert_eq!(core.pending_fw_clears, vec![77], "clear stays queued for post-DoEditSession flush");

            // Post-DoEditSession flush sends SetFullWidth { ctx: 77, on: false } as seq 2.
            p.reads.push_back(MockRead::Frame(proto::encode_server(2, &ServerMsg::Out(out_pre("", false))).unwrap()));
            assert!(core.flush_fw_clears(&mut p));
            assert!(core.pending_fw_clears.is_empty());
            assert_eq!(p.written.len(), 1);
            assert!(matches!(
                proto::decode_client(&p.written[0]),
                Some((2, ClientMsg::SetFullWidth { ctx: 77, on: false }))
            ));
        }

        // 2. Focus transfer (`transfer_pending_to_late_conn`) with 0 host frames ready: strictly 0-I/O,
        //    keeps connection alive (`close == false`), and `flush_fw_clears` defers while `late` owes Out(1).
        let mut p2 = MockPipe::new(5_000);
        let mut core2 = ConnState::new();
        core2.seq = 1;
        core2.inflight.push(InflightKey::new(1, 10_000, 5_000_000, 7, Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, &meta(0)));
        assert!(set_full_width_if_connected_conn(&mut core2, &mut p2, 77, false));
        let close2 = transfer_pending_to_late_conn(&mut core2, &mut p2);
        assert!(!close2, "transfer_pending_to_late_conn must be 0-I/O and keep connection alive");
        assert!(p2.written.is_empty(), "transfer_pending_to_late_conn must write 0 frames");
        assert_eq!(core2.pending_fw_clears, vec![77]);
        assert!(!core2.late.is_empty());
        // Calling flush_fw_clears while late owes Out(1) must also defer without blocking!
        assert!(core2.flush_fw_clears(&mut p2));
        assert!(p2.written.is_empty(), "flush_fw_clears must defer while core.late has owed answers");
        assert_eq!(core2.pending_fw_clears, vec![77]);
    }

    #[test]
    fn insert_symbol_conn_narrows_learning_never_retries_write_and_rejects_invalid() {
        let emoji: Vec<u16> = "😀".encode_utf16().collect();
        // 1. Narrows allow_learning with allow_learning_process.
        for (req_allow, proc_allow, want) in [(true, true, true), (true, false, false), (false, true, false), (false, false, false)] {
            let mut p = MockPipe::new(1_000);
            let mut core = ConnState::new();
            p.reads.push_back(MockRead::Frame(proto::encode_server(1, &ServerMsg::Out(out_pre("你😀", false))).unwrap()));
            let (reply, close) = insert_symbol_conn(&mut core, &mut p, 42, &emoji, req_allow, proc_allow);
            assert!(!close);
            assert!(matches!(reply, Reply::Out(_)));
            assert_eq!(p.written.len(), 1);
            assert!(matches!(
                proto::decode_client(&p.written[0]),
                Some((1, ClientMsg::InsertSymbol { ctx: 42, symbol_utf16, allow_learning }))
                if symbol_utf16 == emoji && allow_learning == want
            ));
        }

        // 2. Write failure closes connection and NEVER retries (only 1 write attempt).
        let mut p_err = MockPipe::new(1_000);
        p_err.write_err = Some(232);
        let mut core_err = ConnState::new();
        let (reply, close) = insert_symbol_conn(&mut core_err, &mut p_err, 42, &emoji, true, true);
        assert!(close, "write failure must close connection");
        assert!(matches!(reply, Reply::Pass));
        assert!(p_err.written.is_empty(), "failed write must not retry");
        assert!(p_err.diags.iter().any(|&(_, v)| v == 232), "write failure recorded");

        // 3. Invalid symbol rejected locally without touching the pipe or closing the connection.
        let mut p_inv = MockPipe::new(1_000);
        let mut core_inv = ConnState::new();
        let (reply, close) = insert_symbol_conn(&mut core_inv, &mut p_inv, 42, &[0x202E], true, true);
        assert!(!close);
        assert!(matches!(reply, Reply::Pass));
        assert!(p_inv.written.is_empty());

        // 4. ZeroClientMsg::drop zeroes InsertSymbol.symbol_utf16.
        let msg = ZeroClientMsg(ClientMsg::InsertSymbol {
            ctx: 1,
            symbol_utf16: vec![0xD83D, 0xDE00],
            allow_learning: false,
        });
        // Verify drop executes cleanly without panic (coverage for ZeroClientMsg::InsertSymbol arm).
        if let ClientMsg::InsertSymbol { ref symbol_utf16, .. } = msg.0 {
            assert_eq!(symbol_utf16, &[0xD83D, 0xDE00]);
        }
        drop(msg);
    }
}

#[cfg(test)]
#[path = "client_state_tests.rs"]
mod client_state_tests;
