//! The measurement file (docs/spec/windows-tip.md §3.11 and §5.8). The line format is pure and always
//! compiled; the file exists only with the cargo feature `timing`. Numbers only: `<event>\t<start>\t<end>\n`, microseconds of one
//! `QueryPerformanceCounter` clock (the same clock in every process, so the DLL's and the host's times compare). Shared by the text
//! service (`timing-<pid>.txt`) and the resident host (`host-<pid>.txt`, which includes this file by path): the event codes of both
//! are listed here, in one place.

// Each program uses its own events of the one list, and a build without the feature records nothing.
#![allow(dead_code)]

#[cfg(any(test, feature = "timing"))]
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub const EV_ACTIVATE: u32 = 1;
/// The model load: written by the host only since the resident host (§5; the DLL loads nothing).
pub const EV_LOAD: u32 = 2;
/// One key: in the DLL from entering `OnKeyDown` to the document edited and the candidate window updated (shown, moved, redrawn or hidden; docs/spec/windows-tip.md §3.15);
/// in the host from the key received to the answer sent.
pub const EV_KEY: u32 = 3;
/// Diagnostic events (docs/spec/windows-tip.md §3.11): a point in time (start = end) with a numeric reason, never any key or text.
/// 41-44: OnTestKeyDown answered FALSE because the instance is not active, the client is blocked (since the resident host, §5: the circuit
/// breaker, the permanent pass-through after `Refuse { 1 }`, the cool-down after `Refuse { 3 }`, or, with an empty composition, no
/// working connection to the host: §5.4), the keyboard compartment is
/// closed, or the context is disabled or empty. 47: ActivateEx could not advise its sinks. 48: ActivateEx in secure mode.
pub const EV_TEST_INACTIVE: u32 = 41;
pub const EV_TEST_UNUSABLE: u32 = 42;
pub const EV_TEST_CLOSED: u32 = 43;
pub const EV_TEST_CONTEXT: u32 = 44;
pub const EV_ACTIVATE_ADVISE_FAILED: u32 = 47;
pub const EV_ACTIVATE_SECURE: u32 = 48;
/// 49: ActivateEx on a thread; both columns are the thread id (not a time), so runs show which threads activated the TIP.
pub const EV_ACTIVATE_THREAD: u32 = 49;
/// 40: OnTestKeyDown answered TRUE; 50: OnKeyDown entered. Both columns are the OS thread id, so runs show which threads get keys.
pub const EV_TEST_TRUE_THREAD: u32 = 40;
pub const EV_KEYDOWN_THREAD: u32 = 50;
/// 45: OnKeyDown's synchronous edit session was not granted; both columns are the HRESULT (as u32). 46 (the DLL's engine lock was
/// busy) is no longer written: a busy host engine is event 63 with reason `pass::BUSY`.
pub const EV_KEY_SESSION_REFUSED: u32 = 45;
/// 51-55: OnKeyDown returned before calling the host because the instance is not active, the client is blocked (as 42), the keyboard
/// compartment is closed, the context is disabled or empty, or the key has no mapping. 56: the keyboard compartment read closed when the
/// TIP opened it for a document manager getting focus for the first time (docs/spec/windows-tip.md §3.11).
pub const EV_KD_INACTIVE: u32 = 51;
pub const EV_KD_UNUSABLE: u32 = 52;
pub const EV_KD_CLOSED: u32 = 53;
pub const EV_KD_CONTEXT: u32 = 54;
pub const EV_KD_UNMAPPED: u32 = 55;
pub const EV_REOPENED: u32 = 56;
/// docs/spec/windows-tip.md §5.8. 60: the DLL waited for the host's answer to a key (start = sent, end = received). 61: the DLL's
/// `CreateProcessW` of the host succeeded (start = end = now). 62: a timeout or a broken connection (both columns: the Win32 code).
/// 63: the DLL passed a key through for a reason below (both columns: the reason). 64: the host accepted an AppContainer client
/// (both columns 1). 65: the host's number of simultaneous connections reached a new high (both columns: that number).
pub const EV_WAIT: u32 = 60;
pub const EV_LAUNCHED: u32 = 61;
pub const EV_IO_FAILED: u32 = 62;
pub const EV_PASS: u32 = 63;
pub const EV_HOST_APPCONTAINER: u32 = 64;
pub const EV_HOST_PEAK: u32 = 65;
/// docs/spec/windows-tip.md §3.15, written by the DLL (a Medium process) only. 66: one update of the candidate window (start = the `Out` arrived, end = `UpdateLayeredWindow` returned, µs).
/// 67: the first window of the process was made (start = before the Direct2D and DirectWrite factories, end = after `CreateWindowExW`, µs). 68: where a window was shown,
/// as six lines in a row whose two columns both hold one number (an `i32` as `u32`): the composition rectangle's left, top, right, bottom, then the window's x, y; physical screen pixels.
pub const EV_CAND_UPDATE: u32 = 66;
pub const EV_CAND_FIRST: u32 = 67;
pub const EV_CAND_POS: u32 = 68;
/// docs/spec/windows-tip.md §5.2, written by the host only. 69: the warm-up before `install` (start = before the first key, end = after the reset, µs).
/// 70: a warm-up key the core refused (both columns numbers: its 0-based position in the key list, the return code).
pub const EV_WARM: u32 = 69;
pub const EV_WARM_FAILED: u32 = 70;
/// docs/spec/windows-tip.md §5.2, §5.8, written by the host only. 71: the key scheme the host started with: both columns are numbers, not times: the scheme given to the core
/// (0 or 1) and where it came from (0 no value, 1 a valid value, 2 an invalid one, which gave 1).
pub const EV_KEY_SCHEME: u32 = 71;
/// The semantic rerank (docs/spec/windows-tip.md §5.8). Written by the DLL: 72 one `Poll` exchange: the first column is its length in µs (from just before the `Poll` is sent
/// to its answer read, or to the timeout), the second its result (`poll_result` below); both are numbers, not times. 73: a rerank reached the screen (start = the
/// answer to the last key that carried the pending flag arrived, end = the asynchronous edit session wrote the composition, µs). 74: the answer to a key
/// carried the pending flag, so a rerank was not finished when the key was answered (both columns 1).
/// Written by the host: 75 one run of a rerank job on the rerank thread (start, end, µs). 76: the `Rerank` setting the host started with, as 71: the value given to the
/// core (0 or 1) and where it came from (0 no value, 1 a valid value, 2 an invalid one, which gave 1); numbers, not times.
pub const EV_POLL: u32 = 72;
pub const EV_RERANK_SHOWN: u32 = 73;
pub const EV_KEY_PENDING: u32 = 74;
pub const EV_RERANK_RUN: u32 = 75;
pub const EV_RERANK_SETTING: u32 = 76;
/// WIN-W5 §1.3, written by the host only (numbers only, not times): first column `0` no left context / `1` left context applied;
/// second column `0` normal / `1` blocked by token gate (elevated, non-Medium, AppContainer, or restricted).
pub const EV_LEFT_CTX: u32 = 77;
/// 78: the DLL connected to a host whose `Welcome.build_hash` differs from `proto::BUILD_HASH` (written once per mismatched connection,
/// start = end = now_us(), numbers only, R2-safe; docs/spec/windows-tip.md §5.3, §5.8).
pub const EV_BUILD_MISMATCH: u32 = 78;
/// 79: a TSF document edit failed (`doc::apply` or `doc::apply_snapshot` returned `Err(e)`). Both columns are numbers, not times:
/// column 1 = caller site tag (`doc_apply_site`), column 2 = `HRESULT` (`e.code().0 as u32 as u64`), R2-safe (docs/spec/windows-tip.md §3.11, §5.8).
pub const EV_DOC_APPLY_FAILED: u32 = 79;
/// 80: written once by host on startup after priority normalization; two packed numeric columns (`pack_host_prio`),
/// exempt from `start <= end`, R2 numeric-only (docs/spec/windows-tip.md §5.2, §5.8).
pub const EV_HOST_PRIO: u32 = 80;
/// 81: `PendingKey` timeout-recovery state machine event (DLL only); two numeric columns, exempt from `start <= end`,
/// R2 numeric-only (`col1` = `pending_key_ev`, `col2` = elapsed ms, Win32 code for `BROKEN_OR_BAD`, `0`/`1` for `PICK_DISCARD`, for `ENTER`: `0` = composing, `1` = idle first key, or for `PIPELINED`: the keys in flight).
pub const EV_PENDING_KEY: u32 = 81;
/// 82: one run of a prediction job on the host's prediction thread (start, end, µs), the prediction row's counterpart of 75
/// (docs/spec/windows-tip.md §5.8). Written by the host only.
pub const EV_PRED_RUN: u32 = 82;
/// 83: one idle trim on the host (60 s after the last activity): engine trim and working-set trim, start and end, µs
/// (docs/spec/windows-tip.md §5.8). Written by the host only.
pub const EV_TRIM_IDLE: u32 = 83;
/// 84: one low-memory trim on the host (the system's low-memory notification, whatever the activity): engine trim and
/// working-set trim, start and end, µs (docs/spec/windows-tip.md §5.8). Written by the host only.
pub const EV_TRIM_LOW_MEM: u32 = 84;
/// 85: one deferred low-memory trim (LOWMEM-DEFER-1): from the first notification that found the user typing to the start of
/// the trim that finally ran, µs. Written right before that trim's 84, whose start column it equals. Written by the host only.
pub const EV_TRIM_LOW_MEM_DEFERRED: u32 = 85;
/// The doorbell (docs/spec/windows-tip.md §5.4, §5.8). Written by the host: 86, 87 a prediction job, a rerank job is done and its result kept (start = end);
/// 88 looking for the client's window and posting to it (start, end); 89 numbers, not times: windows found + posted * 2^16 + looked at * 2^32, then the last
/// error code or 0; 90, 91 a poll arrived that got a result, that got none (start = end).
/// Written by the DLL: 92 one tick that a ring ran (start, end); 93 a ring that was dropped, both columns `poll::Ring` (2 to 4); 98 a row drawn by a
/// tick of the timer or a ring (the one that got it, or a later one when the App ran the session late or input was waiting) or by the message this thread posts to itself when its outermost session leaves a row, 99 a row drawn by the present timer (start = the row was queued, end = it was drawn). A row that is taken away counts as well.
pub const EV_PRED_DONE: u32 = 86;
pub const EV_RERANK_DONE: u32 = 87;
pub const EV_BELL_LOOK: u32 = 88;
pub const EV_BELL_POSTED: u32 = 89;
pub const EV_ASKED_RESULT: u32 = 90;
pub const EV_ASKED_NONE: u32 = 91;
pub const EV_BELL_TICK: u32 = 92;
pub const EV_BELL_DROPPED: u32 = 93;
pub const EV_PRESENT_DIRECT: u32 = 98;
pub const EV_PRESENT_TIMER: u32 = 99;
/// 110-112, 114-116 (docs/spec/windows-tip.md §5.8), written by the DLL only: what the app did with our edit sessions, the focus and the
/// composition. Packed numbers, never a key, a text, a pointer or a process name. 113 is kept free for the outcome of a deferred write.
///
/// 110: an edit session of `session_site` failed: `pack_session_failed`, then the `HRESULT`.
pub const EV_SESSION_FAILED: u32 = 110;
/// 111: the denominator of 110: `pack_session_tally`, then the failures so far. Counted per process; a reader takes the largest line of a site.
pub const EV_SESSION_TALLY: u32 = 111;
/// 112: a session that ran after its request had returned: when it was asked for and when it started, µs.
pub const EV_SESSION_LATE: u32 = 112;
/// 114: `ITfThreadMgrEventSink::OnSetFocus`: the time (µs), then `FocusMove::pack`.
pub const EV_FOCUS_MOVE: u32 = 114;
/// 115: the app ended the composition of this text service: the time (µs), then `pack_comp_terminated`.
pub const EV_COMP_TERMINATED: u32 = 115;
/// 116: `ITfTextEditSink::OnEndEdit` on the context of the composition: the time (µs), then `EndEdit::pack`.
pub const EV_END_EDIT: u32 = 116;
/// 117: a display attribute has no atom since this `ActivateEx`, which goes on without it (docs/spec/windows-tip.md §3.5, §3.11), written by the DLL only:
/// `atom_step`, then the `HRESULT`. Both are numbers, not times. Not 47: that one is an activation that failed.
pub const EV_DISPLAY_ATOM_FAILED: u32 = 117;

/// Where an edit session was asked for (bits 0-7 of the first column of 110 and 111). 1-16: the synchronous write sessions.
pub mod session_site {
    pub const GIVE_UP_INFLIGHT: u64 = 1;
    pub const IDLE_ENGLISH_FULL_WIDTH: u64 = 2;
    pub const KEYPAD_DISMISSES_CAND: u64 = 3;
    pub const KEYPAD_REAPS_INFLIGHT: u64 = 4;
    pub const KEYPAD_SYMBOL_IDLE: u64 = 5;
    pub const KEYPAD_SYMBOL_COMPOSING: u64 = 6;
    pub const SET_ASCII: u64 = 7;
    pub const CTRL_A_IN_TEST: u64 = 8;
    pub const KEYPAD_ESC_INFLIGHT: u64 = 9;
    pub const ESC_INFLIGHT: u64 = 10;
    pub const CTRL_A: u64 = 11;
    pub const KEY_BEHIND_INFLIGHT: u64 = 12;
    pub const ENGLISH_SPACING: u64 = 13;
    pub const KEY_DOWN: u64 = 14;
    pub const CAND_REAPS_INFLIGHT: u64 = 15;
    pub const CAND_ACTION: u64 = 16;
    /// `doc::end_composition_later`, asynchronous.
    pub const END_COMPOSITION_LATER: u64 = 17;
    /// The poll timer's two asynchronous writes: the answer to a key in flight, and the rerank or prediction.
    pub const POLL_INFLIGHT: u64 = 18;
    pub const POLL: u64 = 19;
    /// The open composition goes on in the other mode, or is brought into it before a key (`reconcile_comp_mode`).
    pub const MODE_SWITCH: u64 = 20;
    /// The same, asynchronous, where the app refused 20.
    pub const MODE_SWITCH_LATER: u64 = 21;
    /// `Ctrl+C`, `Ctrl+X` and `Ctrl+V` in `OnTestKeyDown`, and in `OnKeyDown`.
    pub const CLIPBOARD_IN_TEST: u64 = 22;
    pub const CLIPBOARD: u64 = 23;
    /// `Ctrl+Z`.
    pub const UNDO: u64 = 24;
    /// One more than the largest site.
    pub const END: usize = 25;
}

/// What this text service was called for when it asked (bits 8-11 of the first column of 110).
pub mod session_origin {
    /// None of the below, e.g. `Deactivate` and the keyboard compartment's `OnChange`.
    pub const OTHER: u64 = 0;
    /// `OnKeyDown`, and `OnPreservedKey`, which stands in for it.
    pub const KEY_DOWN: u64 = 1;
    pub const TEST_KEY_DOWN: u64 = 2;
    /// `OnKeyUp` and `OnTestKeyUp`.
    pub const KEY_UP: u64 = 3;
    pub const MOUSE: u64 = 4;
    /// A timer, or the doorbell, which only makes the poll timer's tick come sooner.
    pub const TIMER: u64 = 5;
    pub const FOCUS: u64 = 6;
    pub const LANGBAR: u64 = 7;
}

/// How a session failed (bits 12-15 of the first column of 110).
pub mod session_failure {
    /// The app did not run it: nothing was written, nothing was sent to the host.
    pub const NOT_RUN: u64 = 1;
    /// It ran and failed: the document may have changed.
    pub const JOB_FAILED: u64 = 2;
}

/// Tells a refusal from a session that ran and failed, which the `HRESULT` alone does not. `ran` is set by the job itself, first thing in
/// `DoEditSession`; `ok`: the request came back without an error (granted, or queued).
pub const fn session_failed_how(ran: bool, ok: bool) -> Option<u64> {
    match (ran, ok) {
        (_, true) => None,
        (false, false) => Some(session_failure::NOT_RUN),
        (true, false) => Some(session_failure::JOB_FAILED),
    }
}

pub const fn pack_session_failed(site: u64, origin: u64, failure: u64) -> u64 {
    (site & 0xFF) | ((origin & 0xF) << 8) | ((failure & 0xF) << 12)
}

/// Bits 0-7 the site, bits 8-39 how many sessions it has asked for.
pub const fn pack_session_tally(site: u64, asked: u32) -> u64 {
    (site & 0xFF) | ((asked as u64) << 8)
}

/// Requests and failures of every site. A line per request would cost every key one more flush, so each site has its line after every
/// `EVERY` requests, and `lines` gives all of them when the thread loses the focus or the service is deactivated.
#[cfg(any(test, feature = "timing"))]
pub struct SessionTally {
    asked: [AtomicU32; session_site::END],
    failed: [AtomicU32; session_site::END],
}

#[cfg(any(test, feature = "timing"))]
impl SessionTally {
    pub const EVERY: u32 = 32;

    pub const fn new() -> Self {
        Self { asked: [const { AtomicU32::new(0) }; session_site::END], failed: [const { AtomicU32::new(0) }; session_site::END] }
    }

    fn line(&self, site: usize) -> (u64, u64) {
        (pack_session_tally(site as u64, self.asked[site].load(Relaxed)), u64::from(self.failed[site].load(Relaxed)))
    }

    /// A request came back; the two columns of 111 when the site's line is due.
    pub fn asked(&self, site: u64, failed: bool) -> Option<(u64, u64)> {
        let site = usize::try_from(site).ok().filter(|s| *s < session_site::END)?;
        if failed {
            self.failed[site].fetch_add(1, Relaxed);
        }
        let n = self.asked[site].fetch_add(1, Relaxed).wrapping_add(1);
        (n % Self::EVERY == 0).then(|| self.line(site))
    }

    /// A session that was queued, and counted as asked for then, ran and failed.
    pub fn failed_late(&self, site: u64) {
        if let Some(n) = usize::try_from(site).ok().and_then(|s| self.failed.get(s)) {
            n.fetch_add(1, Relaxed);
        }
    }

    pub fn lines(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        (0..session_site::END).filter(|s| self.asked[*s].load(Relaxed) != 0).map(|s| self.line(s))
    }
}

/// Names documents by the order they were first seen in, 1 to 255 and then round again; 0 is no document. The key (a COM identity) stays
/// in here: it never reaches the file, and it is forgotten when the document goes away, because its address may be used again.
#[cfg(any(test, feature = "timing"))]
#[derive(Default)]
pub struct DocNumbers {
    live: Vec<(usize, u8)>,
}

#[cfg(any(test, feature = "timing"))]
impl DocNumbers {
    /// `next` is one counter for the whole process, whose threads share one file. A number that is still in use here is skipped.
    pub fn number(&mut self, key: usize, next: &AtomicU32) -> u8 {
        if let Some((_, n)) = self.live.iter().find(|(k, _)| *k == key) {
            return *n;
        }
        let mut n = 0;
        for _ in 0..u8::MAX {
            n = (next.fetch_add(1, Relaxed) % u32::from(u8::MAX)) as u8 + 1;
            if self.live.iter().all(|(_, used)| *used != n) {
                break;
            }
        }
        self.live.push((key, n));
        n
    }

    pub fn retire(&mut self, key: usize) {
        self.live.retain(|(k, _)| *k != key);
    }

    pub fn clear(&mut self) {
        self.live.clear();
    }
}

/// The second column of 114. Everything but `kept` is as the call came in, before anything was done about it.
#[derive(Clone, Copy, Default)]
pub struct FocusMove {
    /// `DocNumbers` of the document that has the focus now, of the one TSF says had it, and of the last one this instance saw focused.
    pub now: u8,
    pub prev: u8,
    pub last: u8,
    /// Of the document's top context: the keyboard is not disabled there and it is not empty; it is read-only; there is one; it is the
    /// context of the composition or of the keys in flight.
    pub usable: bool,
    pub read_only: bool,
    pub has_top: bool,
    pub same_top: bool,
    pub composing: bool,
    pub in_flight: bool,
    /// The composition was already waiting for the focus to come back from no document.
    pub waiting: bool,
    /// The composition goes on: the focus came back in time or, with no document focused, the wait for it starts.
    pub kept: bool,
}

impl FocusMove {
    pub const fn pack(self) -> u64 {
        self.now as u64
            | (self.prev as u64) << 8
            | (self.last as u64) << 16
            | (self.usable as u64) << 24
            | (self.read_only as u64) << 25
            | (self.has_top as u64) << 26
            | (self.composing as u64) << 27
            | (self.in_flight as u64) << 28
            | (self.waiting as u64) << 29
            | (self.kept as u64) << 30
            | (self.same_top as u64) << 31
    }
}

/// The second column of 115: bit 0 nothing is left in the composition's range, bit 1 it was waiting for the focus to come back.
pub const fn pack_comp_terminated(empty: bool, waiting: bool) -> u64 {
    empty as u64 | (waiting as u64) << 1
}

/// The second column of 116. An edit of someone else's has its own line. Our own are only counted: one line with `own` when the sink is
/// taken off, where `us` is the time of all of them, `own_count` how many there were, and the other bits are 0.
#[derive(Clone, Copy, Default)]
pub struct EndEdit {
    pub own: bool,
    pub selection_changed: bool,
    pub text_changed: bool,
    pub composing: bool,
    /// The composition is there and nothing is left in its range.
    pub comp_empty: bool,
    /// It came while a key method of ours was running.
    pub in_key: bool,
    pub us: u64,
    pub own_count: u32,
}

impl EndEdit {
    /// Bits 0-5 the flags, 8-23 `us`, 24-39 `own_count`; a number that does not fit gives the largest that does.
    pub const fn pack(self) -> u64 {
        const MAX: u64 = 0xFFFF;
        let us = if self.us > MAX { MAX } else { self.us };
        let own_count = if self.own_count as u64 > MAX { MAX } else { self.own_count as u64 };
        self.own as u64
            | (self.selection_changed as u64) << 1
            | (self.text_changed as u64) << 2
            | (self.composing as u64) << 3
            | (self.comp_empty as u64) << 4
            | (self.in_key as u64) << 5
            | us << 8
            | own_count << 24
    }
}

/// Numeric `col1` tags for event 81 (`EV_PENDING_KEY`).
pub mod pending_key_ev {
    pub const ENTER: u64 = 1;
    pub const REAP_TIMER: u64 = 2;
    pub const REAP_NEXT_KEY: u64 = 3;
    pub const STILL_PENDING_EAT: u64 = 4;
    pub const ESC_ESCAPE: u64 = 5;
    pub const TIMEOUT_5S: u64 = 6;
    pub const BROKEN_OR_BAD: u64 = 7;
    pub const PICK_DISCARD: u64 = 8;
    pub const FOCUS_LATE: u64 = 9;
    /// A key was sent behind the ones in flight; `col2`: how many are in flight now.
    pub const PIPELINED: u64 = 10;
}

/// Packs host startup priority readback into two R2-safe decimal columns for `EV_HOST_PRIO` (80):
/// - `col1`: `prio_class` (bits 0..32) | `mem_prio & 0xFF` (bits 32..40) | `mem_ok` (bit 40)
/// - `col2`: `eco_ctrl & 0xFF` (bits 0..8) | `eco_state & 0xFF` (bits 8..16) | `eco_err` (bits 16..48)
pub const fn pack_host_prio(prio_class: u32, mem_prio: u32, mem_ok: bool, eco_ctrl: u32, eco_state: u32, eco_err: u32) -> (u64, u64) {
    let col1 = (prio_class as u64) | (((mem_prio & 0xFF) as u64) << 32) | ((mem_ok as u64) << 40);
    let col2 = ((eco_ctrl & 0xFF) as u64) | (((eco_state & 0xFF) as u64) << 8) | ((eco_err as u64) << 16);
    (col1, col2)
}

/// The first column of event 79 (`EV_DOC_APPLY_FAILED`).
pub mod doc_apply_site {
    pub const KEY_DOWN: u64 = 1;
    pub const SET_ASCII: u64 = 2;
    pub const CAND_ACTION: u64 = 3;
    pub const POLL_REPLACE: u64 = 4;
    pub const PENDING_REAP: u64 = 5;
}

/// The first column of event 117 (`EV_DISPLAY_ATOM_FAILED`).
pub mod atom_step {
    /// No category manager: `msctf.dll`'s export gave none and `CoCreateInstance` failed. Neither attribute has an atom.
    pub const CATEGORY_MGR: u64 = 1;
    /// `RegisterGUID` of the underline, and of the highlight.
    pub const COMPOSING: u64 = 2;
    pub const ACTIVE: u64 = 3;
}

/// The second column of event 72.
pub mod poll_result {
    pub const SNAPSHOT: u64 = 0;
    pub const IDLE: u64 = 1;
    pub const RUNNING: u64 = 2;
    /// No byte of the answer arrived in time; the connection stays.
    pub const TIMEOUT: u64 = 3;
    /// Any other failure; the connection is closed.
    pub const FAILED: u64 = 4;
}

/// Reasons of event 63.
pub mod pass {
    /// This process may not connect (SYSTEM or a service account, integrity System or above).
    pub const NO_CONNECT: u64 = 1;
    /// The host is not running and this process may not start it (package identity, AppContainer, elevated, restricted, session 0).
    pub const NOT_ELIGIBLE: u64 = 2;
    /// The host is not running; a start by this process is less than 10 s old (or in progress on another thread).
    pub const BACKOFF: u64 = 3;
    /// `CreateProcessW` failed (a job that refuses breakaway among the causes).
    pub const LAUNCH_FAILED: u64 = 4;
    /// Still no pipe 15 s after this process started the host, or the host it started has exited (noted once per start).
    pub const STILL_MISSING: u64 = 5;
    /// `ERROR_PIPE_BUSY`: every instance is taken.
    pub const PIPE_BUSY: u64 = 6;
    pub const NOT_READY: u64 = 7;
    pub const BUSY: u64 = 8;
    /// The server check of §5.5 item 1 failed.
    pub const SERVER_CHECK: u64 = 9;
    pub const REFUSE_PROTO: u64 = 10;
    pub const REFUSE_LIMIT: u64 = 11;
    pub const REFUSE_CLIENT: u64 = 12;
    /// An answer of the wrong type for the request.
    pub const UNEXPECTED: u64 = 13;
}

/// Records a diagnostic event whose two columns carry one number (a thread id or an HRESULT), not times.
pub fn diag_value(event: u32, value: u64) {
    record(event, value, value);
}

/// Records a diagnostic event at the current time (no-op without the `timing` feature).
pub fn diag(event: u32) {
    let t = now_us();
    record(event, t, t);
}

/// One line: three decimal numbers, tabs, newline; nothing else ever reaches the file.
pub fn format_line(event: u32, start_us: u64, end_us: u64) -> String {
    format!("{event}\t{start_us}\t{end_us}\n")
}

#[cfg(all(windows, feature = "timing"))]
mod file {
    use std::io::Write;
    use std::sync::{Mutex, Once};
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL, TOKEN_QUERY};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_NO_PACKAGE_REDIRECTION};

    /// SECURITY_MANDATORY_MEDIUM_RID: only a process of exactly this level writes (docs/spec/windows-tip.md §3.11).
    const MEDIUM_RID: u32 = 0x2000;

    static SINK: Mutex<Option<std::fs::File>> = Mutex::new(None);
    static OPEN: Once = Once::new();

    pub fn now_us() -> u64 {
        let (mut c, mut f) = (0i64, 0i64);
        // SAFETY: both pointers are to live locals.
        unsafe {
            let _ = QueryPerformanceCounter(&mut c);
            let _ = QueryPerformanceFrequency(&mut f);
        }
        if f <= 0 {
            return 0;
        }
        (c as u128 * 1_000_000 / f as u128) as u64
    }

    fn is_medium() -> bool {
        // SAFETY: standard token query; the buffer is sized by the first call and the label points into it.
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut len = 0u32;
            let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)]; // 8-byte aligned
            let ok = len != 0 && GetTokenInformation(token, TokenIntegrityLevel, Some(buf.as_mut_ptr().cast()), len, &mut len).is_ok();
            let _ = CloseHandle(token);
            if !ok {
                return false;
            }
            let sid = (*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            if sid.0.is_null() {
                return false;
            }
            let n = *GetSidSubAuthorityCount(sid);
            n > 0 && *GetSidSubAuthority(sid, u32::from(n) - 1) == MEDIUM_RID
        }
    }

    /// `%LOCALAPPDATA%\<ids::IDS.timing_dir>\timing\<prefix>-<pid>.txt` (`shanjie-dev` or `Shanjie`); the folder is made by the driver script, never by the TIP or the host.
    fn open_file(prefix: &str) -> Option<std::fs::File> {
        if !is_medium() {
            return None;
        }
        // SAFETY: the returned string is CoTaskMem memory, copied and freed here.
        let dir = unsafe {
            let p: PWSTR = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_NO_PACKAGE_REDIRECTION, None).ok()?;
            let s = p.to_string();
            CoTaskMemFree(Some(p.0.cast()));
            s.ok()?
        };
        // SAFETY: plain query.
        let pid = unsafe { GetCurrentProcessId() };
        let path = std::path::Path::new(&dir).join(shanjie_win_proto::ids::IDS.timing_dir).join("timing").join(format!("{prefix}-{pid}.txt"));
        std::fs::OpenOptions::new().write(true).create_new(true).open(path).ok()
    }

    /// Opens the file once per process (`prefix`: "timing" for the DLL, "host" for the host); any failure leaves the process without timing.
    pub fn init(prefix: &str) {
        OPEN.call_once(|| {
            WAIT.store(prefix == "host", std::sync::atomic::Ordering::Relaxed);
            if let Ok(mut g) = SINK.lock() {
                *g = open_file(prefix);
            }
        });
    }

    /// Zero-side-effect probe reporting whether `init()` has already run in this process (S5-SECURE F4).
    pub fn initialized() -> bool {
        OPEN.is_completed()
    }

    /// The host waits for the file lock: it has many connection threads and no UI thread, and a dropped load event (2) would fail the
    /// VM acceptance. The DLL keeps `try_lock` (a UI thread never waits on the timing file; a contended line is dropped).
    static WAIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    pub fn record(event: u32, start_us: u64, end_us: u64) {
        let g = if WAIT.load(std::sync::atomic::Ordering::Relaxed) { SINK.lock().ok() } else { SINK.try_lock().ok() };
        if let Some(mut g) = g {
            if let Some(f) = g.as_mut() {
                let line = super::format_line(event, start_us, end_us);
                if f.write_all(line.as_bytes()).and_then(|_| f.flush()).is_err() {
                    *g = None;
                }
            }
        }
    }
}

#[cfg(all(windows, feature = "timing"))]
#[allow(unused_imports)]
pub use file::{init, initialized, now_us, record};

#[cfg(not(all(windows, feature = "timing")))]
pub fn initialized() -> bool {
    false
}

/// Linux (docs/spec/linux.md §2.2): the engine and the fcitx5 addon include this file by path; only the engine records (the shared
/// host modules: 69/70 warm-up, 75 a rerank job, 77 left context on each key, 82 a prediction job), the addon's hooks are empty. Off unless the folder `$HOME/.cache/bopomola/timing/` already
/// exists when the first event comes (the measurement driver makes it; nothing here creates it): then one file
/// `<comm>-<pid>.txt` (0600, created new, `comm` from `/proc/self/comm`, so `bopomola-engine-<pid>.txt` for the engine), the same
/// three-column lines, microseconds of `CLOCK_MONOTONIC` (one clock for every process on the machine). Without the folder the
/// first event costs one failed `stat` and every later one an atomic load; nothing is written. Not in test builds.
#[cfg(all(target_os = "linux", not(test)))]
mod linux_file {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::{Mutex, OnceLock};

    static SINK: OnceLock<Option<Mutex<Option<std::fs::File>>>> = OnceLock::new();

    pub fn now_us() -> u64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: a live local; CLOCK_MONOTONIC always exists on Linux.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
            return 0;
        }
        ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
    }

    fn open() -> Option<Mutex<Option<std::fs::File>>> {
        let home = std::env::var_os("HOME")?;
        let dir = std::path::Path::new(&home).join(".cache/bopomola/timing");
        if !dir.is_dir() {
            return None;
        }
        let comm = std::fs::read_to_string("/proc/self/comm").ok()?;
        let comm: String = comm.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
        let name = format!("{}-{}.txt", if comm.is_empty() { "proc" } else { &comm }, std::process::id());
        let f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dir.join(name)).ok()?;
        Some(Mutex::new(Some(f)))
    }

    pub fn init(_prefix: &str) {
        let _ = SINK.get_or_init(open);
    }

    /// Waits for the lock: the callers are worker threads (rerank, prediction, D-Bus), never a UI thread. A failed write stops timing.
    pub fn record(event: u32, start_us: u64, end_us: u64) {
        if let Some(m) = SINK.get_or_init(open) {
            if let Ok(mut g) = m.lock() {
                if let Some(f) = g.as_mut() {
                    if f.write_all(super::format_line(event, start_us, end_us).as_bytes()).is_err() {
                        *g = None;
                    }
                }
            }
        }
    }
}

// Not every includer calls all three (the fcitx5 addon calls none).
#[cfg(all(target_os = "linux", not(test)))]
#[allow(unused_imports)]
pub use linux_file::{init, now_us, record};

// Elsewhere (macOS, and the host's portable tests on every platform): no file, whatever the feature.
#[cfg(not(any(all(windows, feature = "timing"), all(target_os = "linux", not(test)))))]
pub fn init(_prefix: &str) {}
#[cfg(not(any(all(windows, feature = "timing"), all(target_os = "linux", not(test)))))]
pub fn now_us() -> u64 {
    0
}
#[cfg(not(any(all(windows, feature = "timing"), all(target_os = "linux", not(test)))))]
pub fn record(_event: u32, _start_us: u64, _end_us: u64) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_three_numeric_columns() {
        let l = format_line(3, 12, 4_000_000_000_000);
        assert!(l == "3\t12\t4000000000000\n");
        assert!(l.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
        assert!(l.matches('\t').count() == 2 && l.matches('\n').count() == 1 && l.ends_with('\n'));
        for ev in [EV_ACTIVATE, EV_LOAD, EV_KEY, EV_WAIT, EV_LAUNCHED, EV_IO_FAILED, EV_PASS, EV_HOST_APPCONTAINER, EV_HOST_PEAK, EV_CAND_UPDATE, EV_CAND_FIRST, EV_CAND_POS, EV_WARM, EV_WARM_FAILED, EV_KEY_SCHEME, EV_POLL, EV_RERANK_SHOWN, EV_KEY_PENDING, EV_RERANK_RUN, EV_RERANK_SETTING, EV_LEFT_CTX, EV_BUILD_MISMATCH, EV_DOC_APPLY_FAILED, EV_HOST_PRIO, EV_PENDING_KEY, EV_PRED_RUN, EV_TRIM_IDLE, EV_TRIM_LOW_MEM, EV_TRIM_LOW_MEM_DEFERRED, EV_SESSION_FAILED, EV_SESSION_TALLY, EV_SESSION_LATE, EV_FOCUS_MOVE, EV_COMP_TERMINATED, EV_END_EDIT, EV_DISPLAY_ATOM_FAILED] {
            let l = format_line(ev, 0, u64::MAX);
            assert!(l.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
        }
    }

    /// The scripts that read the timing files know these numbers.
    #[test]
    fn doorbell_events_have_fixed_numbers() {
        assert_eq!((EV_PRED_DONE, EV_RERANK_DONE, EV_BELL_LOOK, EV_BELL_POSTED, EV_ASKED_RESULT, EV_ASKED_NONE), (86, 87, 88, 89, 90, 91));
        assert_eq!((EV_BELL_TICK, EV_BELL_DROPPED, EV_PRESENT_DIRECT, EV_PRESENT_TIMER), (92, 93, 98, 99));
    }

    #[test]
    fn pred_run_is_its_own_code() {
        assert_eq!(EV_PRED_RUN, 82);
        assert_ne!(EV_PRED_RUN, EV_RERANK_RUN);
        assert_eq!(format_line(EV_PRED_RUN, 10, 25), "82\t10\t25\n");
        // The two trim causes are told apart by the code alone.
        assert_eq!((EV_TRIM_IDLE, EV_TRIM_LOW_MEM, EV_TRIM_LOW_MEM_DEFERRED), (83, 84, 85));
    }

    #[test]
    fn host_prio_event_and_packing_are_r2_numeric() {
        assert_eq!(EV_HOST_PRIO, 80);
        // Win11 readback: NORMAL_PRIORITY_CLASS (0x20), MEMORY_PRIORITY_NORMAL (5), eco_ctrl=1, eco_state=0, eco_err=0.
        let (c1, c2) = pack_host_prio(0x20, 5, true, 1, 0, 0);
        assert_eq!(c1 & 0xFFFF_FFFF, 0x20);
        assert_eq!((c1 >> 32) & 0xFF, 5);
        assert_eq!((c1 >> 40) & 1, 1);
        assert_eq!(c2 & 0xFF, 1);
        assert_eq!((c2 >> 8) & 0xFF, 0);
        assert_eq!(c2 >> 16, 0);
        let l1 = format_line(EV_HOST_PRIO, c1, c2);
        assert!(l1.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
        assert_eq!(l1.matches('\t').count(), 2);
        assert_eq!(l1.matches('\n').count(), 1);
        assert!(l1.ends_with('\n'));

        // Win10 readback: ProcessPowerThrottling unsupported -> ERROR_INVALID_PARAMETER (87), mem_ok=false.
        let (c1_w10, c2_w10) = pack_host_prio(0x20, 0, false, 0, 0, 87);
        assert_eq!(c1_w10, 0x20);
        assert_eq!(c2_w10 >> 16, 87);
        let l2 = format_line(EV_HOST_PRIO, c1_w10, c2_w10);
        assert!(l2.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
        assert_eq!(l2, format!("80\t{c1_w10}\t{c2_w10}\n"));
    }

    #[test]
    fn doc_apply_failed_event_and_sites_are_r2_numeric() {
        assert_eq!(EV_DOC_APPLY_FAILED, 79);
        let sites = [
            doc_apply_site::KEY_DOWN,
            doc_apply_site::SET_ASCII,
            doc_apply_site::CAND_ACTION,
            doc_apply_site::POLL_REPLACE,
        ];
        assert_eq!(sites, [1, 2, 3, 4]);
        for site in sites {
            for hr in [0u64, 0x8000_4005u64, u32::MAX as u64] {
                let l = format_line(EV_DOC_APPLY_FAILED, site, hr);
                assert!(l.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
                assert_eq!(l.matches('\t').count(), 2);
                assert_eq!(l.matches('\n').count(), 1);
                assert!(l.ends_with('\n'));
                assert_eq!(l, format!("79\t{site}\t{hr}\n"));
            }
        }
    }

    #[test]
    fn pending_key_event_and_sites_are_r2_numeric() {
        assert_eq!(EV_PENDING_KEY, 81);
        assert_eq!(doc_apply_site::PENDING_REAP, 5);
        let tags = [
            pending_key_ev::ENTER,
            pending_key_ev::REAP_TIMER,
            pending_key_ev::REAP_NEXT_KEY,
            pending_key_ev::STILL_PENDING_EAT,
            pending_key_ev::ESC_ESCAPE,
            pending_key_ev::TIMEOUT_5S,
            pending_key_ev::BROKEN_OR_BAD,
            pending_key_ev::PICK_DISCARD,
            pending_key_ev::FOCUS_LATE,
            pending_key_ev::PIPELINED,
        ];
        assert_eq!(tags, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        for tag in tags {
            for col2 in [0u64, 1, 796, 1460, 5_000] {
                let l = format_line(EV_PENDING_KEY, tag, col2);
                assert!(l.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
                assert_eq!(l.matches('\t').count(), 2);
                assert_eq!(l.matches('\n').count(), 1);
                assert!(l.ends_with('\n'));
                assert_eq!(l, format!("81\t{tag}\t{col2}\n"));
            }
        }
        let reap_line = format_line(EV_DOC_APPLY_FAILED, doc_apply_site::PENDING_REAP, 0x8000_4005);
        assert!(reap_line.bytes().all(|b| b.is_ascii_digit() || b == b'\t' || b == b'\n'));
    }

    fn assert_line(event: u32, a: u64, b: u64) {
        let l = format_line(event, a, b);
        assert_eq!(l, format!("{event}\t{a}\t{b}\n"));
        assert!(l.bytes().all(|c| c.is_ascii_digit() || c == b'\t' || c == b'\n'));
    }

    #[test]
    fn session_focus_and_edit_events_have_their_own_codes() {
        // 113 is kept for the outcome of a deferred write.
        assert_eq!([EV_SESSION_FAILED, EV_SESSION_TALLY, EV_SESSION_LATE, EV_FOCUS_MOVE, EV_COMP_TERMINATED, EV_END_EDIT], [110, 111, 112, 114, 115, 116]);
        assert_eq!(EV_KEY_SESSION_REFUSED, 45, "the older event stays as it is");
    }

    #[test]
    fn a_missing_atom_has_its_own_code_and_an_activation_that_failed_keeps_its() {
        assert_eq!((EV_DISPLAY_ATOM_FAILED, EV_ACTIVATE_ADVISE_FAILED), (117, 47));
        assert_eq!([atom_step::CATEGORY_MGR, atom_step::COMPOSING, atom_step::ACTIVE], [1, 2, 3]);
        // CO_E_NOTINITIALIZED.
        assert_line(EV_DISPLAY_ATOM_FAILED, atom_step::CATEGORY_MGR, 0x8004_01F0);
    }

    #[test]
    fn a_session_that_ran_and_failed_is_not_a_refusal() {
        assert_eq!(session_failed_how(false, false), Some(session_failure::NOT_RUN));
        assert_eq!(session_failed_how(true, false), Some(session_failure::JOB_FAILED));
        assert_eq!(session_failed_how(true, true), None);
        assert_eq!(session_failed_how(false, true), None, "queued");
        // TF_E_SYNCHRONOUS for a click on a candidate.
        let c1 = pack_session_failed(session_site::CAND_ACTION, session_origin::MOUSE, session_failure::NOT_RUN);
        assert_eq!((c1 & 0xFF, c1 >> 8 & 0xF, c1 >> 12), (16, 4, 1));
        assert_line(EV_SESSION_FAILED, c1, 0x8004_0208);
        assert_eq!(pack_session_failed(19, 7, 2), 19 | 7 << 8 | 2 << 12);
    }

    #[test]
    fn the_tally_has_a_line_every_32_requests_and_all_sites_at_the_end() {
        let t = SessionTally::new();
        assert_eq!(t.lines().count(), 0, "nothing asked for, nothing to say");
        for i in 1..=64u32 {
            let line = t.asked(session_site::KEY_DOWN, i == 5);
            assert_eq!(line, (i % 32 == 0).then_some((14 | u64::from(i) << 8, 1)), "{i}");
        }
        assert_eq!(t.asked(session_site::POLL, false), None);
        t.failed_late(session_site::POLL);
        assert_eq!(t.lines().collect::<Vec<_>>(), [(14 | 64 << 8, 1), (19 | 1 << 8, 1)]);
        // The failure of the 32nd request is in the line it brings.
        let t = SessionTally::new();
        let last = (1..=32).filter_map(|i| t.asked(1, i == 32)).last();
        assert_eq!(last, Some((1 | 32 << 8, 1)));
        // A number that is no site counts nowhere.
        assert_eq!(t.asked(session_site::END as u64, true), None);
        t.failed_late(u64::MAX);
        assert_eq!(t.lines().count(), 1);
        assert_eq!(pack_session_tally(1, u32::MAX) >> 8, u64::from(u32::MAX));
    }

    #[test]
    fn documents_are_numbered_as_they_come_and_a_reused_address_is_a_new_document() {
        let next = AtomicU32::new(0);
        let mut d = DocNumbers::default();
        assert_eq!((d.number(0xA0, &next), d.number(0xB0, &next), d.number(0xA0, &next)), (1, 2, 1));
        d.retire(0xA0);
        assert_eq!(d.number(0xA0, &next), 3);
        // Another thread of the process has numbers of its own.
        assert_eq!(DocNumbers::default().number(0xC0, &next), 4);
        // Round again: never 0, and not the number of a document that is still here.
        for i in 5..=255u32 {
            assert_eq!(u32::from(d.number(0x1000, &next)), i);
            d.retire(0x1000);
        }
        assert_eq!(d.number(0x1000, &next), 1);
        assert_eq!(d.number(0x2000, &next), 4, "2 and 3 are in use");
        d.clear();
        // More documents than numbers: it ends, with some number.
        for k in 0..300 {
            assert_ne!(d.number(k, &next), 0);
        }
    }

    #[test]
    fn focus_and_edit_columns_keep_every_field_apart() {
        let m = FocusMove { now: 3, prev: 2, last: 1, ..Default::default() };
        assert_eq!(m.pack(), 0x01_02_03);
        for (bit, m) in [
            (24, FocusMove { usable: true, ..Default::default() }),
            (25, FocusMove { read_only: true, ..Default::default() }),
            (26, FocusMove { has_top: true, ..Default::default() }),
            (27, FocusMove { composing: true, ..Default::default() }),
            (28, FocusMove { in_flight: true, ..Default::default() }),
            (29, FocusMove { waiting: true, ..Default::default() }),
            (30, FocusMove { kept: true, ..Default::default() }),
            (31, FocusMove { same_top: true, ..Default::default() }),
        ] {
            assert_eq!(m.pack(), 1 << bit);
            assert_line(EV_FOCUS_MOVE, 1_000, m.pack());
        }
        assert_eq!([(false, false), (true, false), (false, true), (true, true)].map(|(e, w)| pack_comp_terminated(e, w)), [0, 1, 2, 3]);
        for (bit, e) in [
            (0, EndEdit { own: true, ..Default::default() }),
            (1, EndEdit { selection_changed: true, ..Default::default() }),
            (2, EndEdit { text_changed: true, ..Default::default() }),
            (3, EndEdit { composing: true, ..Default::default() }),
            (4, EndEdit { comp_empty: true, ..Default::default() }),
            (5, EndEdit { in_key: true, ..Default::default() }),
            (8, EndEdit { us: 1, ..Default::default() }),
            (24, EndEdit { own_count: 1, ..Default::default() }),
        ] {
            assert_eq!(e.pack(), 1 << bit);
            assert_line(EV_END_EDIT, 1_000, e.pack());
        }
        let full = EndEdit { us: 1 << 40, own_count: u32::MAX, ..Default::default() }.pack();
        assert_eq!((full >> 8 & 0xFFFF, full >> 24), (0xFFFF, 0xFFFF), "too large a number does not reach the next field");
    }
}
