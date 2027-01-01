//! The fcitx5 addon's client (LINUX-C5 §2.2; docs/spec/linux.md §7): one connection per fcitx5 process to the engine's socket,
//! the Windows text service's state machine (`client::ConnState`, `key_attempt_conn`, `reap_pending_key_conn`, `poll::Late`,
//! `poll::Poller`) over a socket `ClientPort`, the privacy gate (`privacy::Gate`, fed from fcitx5's capability flags and the
//! password manager list), the key mapping of the IBus entry (`keys::map_key`), the lone right-Shift toggle (`shift_tap`), and
//! starting the engine. The C++ side only converts between fcitx5 and these calls (`ffi`).
//!
//! Every call is bounded: whatever the state machine's own deadlines say, the port never waits past the call's own limit
//! (500 ms for a key or a pick, 40 ms for a poll, a release or a `SetApp`). R2: nothing typed, shown or named is kept beyond
//! the call except what the engine's answer needs on screen, and nothing reaches a log.

use crate::cjk_spacing::{self, LastCharKind};
use crate::client::{self, ClientPort, ConnState, KeyAttempt, PeekFrameStatus, PendingKeyMeta, PipeKey, PipeState, Pipelined, ReapResult, Reply, Step};
use crate::marking::{Marks, When};
use crate::poll::{self, Asked, Poller, TickKind, WriteOutcome};
use crate::privacy::{self, Gate, Program};
use crate::shift_tap::{self, ShiftEnv, ShiftSide, ShiftTap};
use crate::{keys, sys};
use bopomola_settings_file as sf;
use shanjie_win_proto::settings as ws;
use shanjie_win_proto::wipe::Wipe;
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Out, ServerMsg};
use std::collections::HashSet;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

/// Let the key go on to fcitx5 and the app.
pub const PASS: u32 = 0;
/// The key is the engine's (`filterAndAccept`).
pub const EAT: u32 = 1;
/// An answer is attached: show it (commit, then preedit and candidates).
pub const APPLY: u32 = 2;
/// Drop the shown composition without committing anything (into a password field).
pub const CLEAR: u32 = 4;
/// The engine's state for the composition is gone: the composition ends, the text it showed is committed.
pub const END: u32 = 8;
/// Keep (or start) the poll timer.
pub const POLL: u32 = 16;
/// 中／英 changed.
pub const MODE: u32 = 32;
/// An engine was started: run the reap timer.
pub const REAP: u32 = 64;
/// FullWidth state or status-area availability changed.
pub const FULL_WIDTH: u32 = 128;
/// SimplifiedOutput state changed.
pub const SIMPLIFIED: u32 = 256;

/// Core `KIND_SPACE` (`shanjie.h: 2`, local copy so `linux/engine/src/keys.rs` stays untouched).
const KIND_SPACE: u32 = 2;
/// Bounded settle window (ms) covering the engine's 2-poll x 1 s settings hot-reload debounce.
const SETTINGS_SETTLE_MS: u64 = 3_000;
/// Throttle interval (ms) for re-reading `settings.conf` on `focus_in` to pick up external edits.
const SCHEME_CHECK_GAP_MS: u64 = 1_000;
/// Per-connection full-width context cap matching `APPS_MAX` in `linux/engine/src/serve.rs`.
const FULL_WIDTH_MAX: usize = 4096;

/// One key or pick, whole (connect, Hello, Welcome and the key share it).
pub const KEY_MS: u64 = client::REPLY_MS;
/// One poll, release or `SetApp`.
pub const SHORT_MS: u64 = poll::POLL_MS;
/// Engines are started at most this often.
pub const SPAWN_GAP_MS: u64 = 10_000;
/// How long the reap timer looks for the started child.
pub const REAP_FOR_MS: u64 = 2_000;
/// The breaker and the cool-down of the Windows client.
const BREAKER_MS: u64 = 10_000;
const COOLDOWN_MS: u64 = 60_000;
/// How long after `Refuse { 1 }` the same socket is tried again. An engine restarts its idle clock at every connection, a refused one
/// too, so this must stay longer than the engine's `IDLE_EXIT` (600 s) plus one `STALE_CHECK` (30 s), or the retries would keep the old
/// engine alive. An engine that ended by itself has removed its socket, which is noticed at the next key; this is for one that was killed.
const PROTO_RETRY_MS: u64 = 660_000;

/// fcitx5 `CapabilityFlag::Password` and `CapabilityFlag::Sensitive` (fcitx-utils `capabilityflags.h`; `Sensitive` is not in the
/// 5.0.14 header, the bit is the same).
pub const CAP_PASSWORD: u64 = 1 << 3;
pub const CAP_SENSITIVE: u64 = 1 << 36;

/// fcitx5 `KeyState` bits (fcitx-utils `keysym.h`, the same in 5.0.x and 5.1.x).
mod ks {
    pub const SHIFT: u32 = 1 << 0;
    pub const CAPS: u32 = 1 << 1;
    pub const CTRL: u32 = 1 << 2;
    pub const ALT: u32 = 1 << 3;
    pub const HYPER: u32 = 1 << 5;
    pub const SUPER: u32 = 1 << 6;
    pub const MOD5: u32 = 1 << 7;
    pub const MOUSE: u32 = 1 << 8;
    pub const SUPER2: u32 = 1 << 26;
    pub const HYPER2: u32 = 1 << 27;
    pub const META: u32 = 1 << 28;
    pub const REPEAT: u32 = 1 << 31;
}
const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;

/// fcitx5 key state (and release) as the IBus modifier bits `keys::map_key` reads.
pub fn ibus_state(states: u32, release: bool) -> u32 {
    let mut s = states & (ks::SHIFT | ks::CAPS | ks::CTRL | ks::ALT | ks::MOD5);
    if states & (ks::SUPER | ks::SUPER2) != 0 {
        s |= keys::IBUS_SUPER_MASK;
    }
    if states & (ks::HYPER | ks::HYPER2) != 0 {
        s |= keys::IBUS_HYPER_MASK;
    }
    if states & ks::META != 0 {
        s |= keys::IBUS_META_MASK;
    }
    if release {
        s |= keys::IBUS_RELEASE_MASK;
    }
    s
}

/// The `(purpose, hints)` the IBus gate would see for these fcitx5 capability flags and program name: `Password` or a password
/// manager is a password field (every key passes through); `Sensitive` is private (composes, never learns), and so is a
/// malformed program name, which could be a password manager's. No name at all is an ordinary app: many never give one.
pub fn gate_bits(caps: u64, program: &[u8]) -> (u32, u32) {
    let program = Program::parse(program);
    if caps & CAP_PASSWORD != 0 || program.any(privacy::is_password_manager) {
        (privacy::PURPOSE_PASSWORD, 0)
    } else if caps & CAP_SENSITIVE != 0 || program == Program::Malformed {
        (0, privacy::HINT_PRIVATE)
    } else {
        (0, 0)
    }
}

/// `program()` as `SetApp.app_id` (§2.2 item 9): lossy UTF-8, no control characters, no U+2028 / U+2029, cut at a character
/// boundary to `APP_ID_MAX_UTF16` units, so the engine's `line_text_ok` never drops the connection over an odd name.
pub fn sanitize_app_id(raw: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    for c in String::from_utf8_lossy(raw).chars().filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')) {
        let mut b = [0u16; 2];
        let e = c.encode_utf16(&mut b);
        if out.len() + e.len() > proto::APP_ID_MAX_UTF16 {
            break;
        }
        out.extend_from_slice(e);
    }
    out
}

/// Linux browser binary names and Flatpak/Wayland reverse-DNS IDs covered by `BrowserFirstSyllable` (`SEC-07`).
const LINUX_BROWSER_APPS: &[&str] = &[
    "chrome",
    "google-chrome",
    "google-chrome-stable",
    "google-chrome-beta",
    "google-chrome-unstable",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "brave",
    "brave-browser",
    "vivaldi",
    "vivaldi-bin",
    "opera",
    "firefox",
    "firefox-esr",
    "zen",
    "zen-bin",
    "zen-browser",
    "arc",
    "com.google.chrome",
    "org.chromium.chromium",
    "com.brave.browser",
    "com.microsoft.edge",
    "com.vivaldi.vivaldi",
    "com.opera.opera",
    "org.mozilla.firefox",
    "app.zen_browser.zen",
];

fn matches_browser_name(name: &str) -> bool {
    LINUX_BROWSER_APPS.iter().any(|b| name.eq_ignore_ascii_case(b))
}

/// Classifies fcitx5 `program` into a 1-bit browser flag (`SEC-07`) by the names `Program` reduces it to; no name or a
/// malformed one is not a browser.
pub fn is_browser_program(program: &[u8]) -> bool {
    Program::parse(program).any(matches_browser_name)
}

/// The server's uid must be this process's (`SO_PEERCRED` after connect); anything else, or no answer, closes the socket.
pub fn server_uid_ok(peer: Option<u32>, me: u32) -> bool {
    peer == Some(me)
}

/// One fcitx5 input context.
pub struct Ctx {
    /// The addon's own counter, never a pointer value (pointers are reused).
    pub id: u64,
    gate: Gate,
    composing: bool,
    window_open: bool,
    ascii: bool,
    full_width: bool,
    fw_gen: u64,
    /// `Client::conn_gen` when the composition was last heard of (`Client::stale_comp`).
    comp_conn_gen: u64,
    poller: Poller,
    /// Memory-only previous-character category for `CjkSpacing` (R2: zero characters stored).
    last_char_kind: LastCharKind,
    /// Cached 1-bit exclusion for commit spacing (initialized fail-closed `true`; zero program strings kept, SEC-1).
    excluded_commit: bool,
    /// Cached 1-bit exclusion for English/Rule-21 passthrough spacing (initialized fail-closed `true`, SEC-1).
    excluded_ascii: bool,
    /// Cached 1-bit browser flag for `BrowserFirstSyllable` (zero program strings kept on `Ctx`, `SEC-07`).
    is_browser: bool,
    /// Suppresses key-repeat while `Ctrl+Alt+G` stays held (cleared on release, `Shift`, `focus_in`, `end`, `passthrough`; `SEC-05`).
    simplified_hotkey_held: bool,
    /// The hint while a word is marked and added, and the Enter that is held after it.
    marks: Marks,
}

impl Ctx {
    pub fn ascii(&self) -> bool {
        self.ascii
    }

    pub fn composing(&self) -> bool {
        self.composing
    }

    /// What to show beside the composition now, whatever the last call gave back; empty: nothing.
    pub fn hint(&self) -> &'static str {
        self.marks.hint()
    }

    /// What an answer says about the composition, whether or not others are still to come. Every answer comes by here by itself: two taken together
    /// (`then`) have the result of the second one only.
    fn note_out(&mut self, o: &Out) {
        self.marks.answer(o);
        self.composing = !o.preedit.is_empty() || o.candidate_selected >= 0;
        self.window_open = o.candidate_selected >= 0 && !o.candidates.is_empty();
    }

    /// After the last answer. Only then may the composition be over for the gate: while keys are in flight its private mark stays, or what is typed
    /// next in a sensitive field would be learned.
    fn settle(&mut self, o: &Out, now_ms: u64, now_us: u64) -> u32 {
        if o.preedit.is_empty() && !self.window_open {
            self.gate.composition_ended();
        }
        self.poller.key_answered(o.pending, o.pred_pending, now_ms, now_us, |_, _, _| {});
        APPLY | if self.poller.armed() { POLL } else { 0 }
    }

    fn end(&mut self) {
        self.composing = false;
        self.window_open = false;
        self.last_char_kind = LastCharKind::Unknown;
        self.simplified_hotkey_held = false;
        self.marks.ended();
        self.gate.composition_ended();
        self.poller.ended();
    }
}

/// Applies `CjkSpacing` to `out.commit` BEFORE `ctx.take_out` calls `gate.composition_ended()`.
/// Returns `blocked_before_end` so Rule 21 reuses the exact pre-`composition_ended()` gate state (`SEC-2`, `SEC-4`).
fn apply_cjk_commit(ctx: &mut Ctx, spacing_on: bool, config_synced: bool, out: &mut Out) -> bool {
    let blocked_before_end = ctx.gate.blocks_cjk_spacing() || ctx.excluded_commit || !config_synced;
    if out.core_error || !spacing_on || blocked_before_end {
        ctx.last_char_kind = LastCharKind::Unknown;
    } else if !out.commit.is_empty() {
        let spaced = cjk_spacing::apply_commit_utf16(&out.commit, true, false, &mut ctx.last_char_kind);
        out.commit.wipe();
        out.commit = spaced;
    }
    blocked_before_end
}

/// Suppresses the passive 1-syllable prediction row in supported browsers when `BrowserFirstSyllable` is active (`SEC-07`).
fn apply_browser_first_syllable(cfg: &ClientConfig, is_browser: bool, config_synced: bool, out: &mut Out) {
    if config_synced && poll::hides_first_syllable_row(cfg, out, is_browser) {
        out.candidates.iter_mut().for_each(Wipe::wipe);
        out.candidates.clear();
        out.candidate_total = 0;
    }
}

/// `more` behind `to`; the text both held before is zeroed.
fn append(to: &mut Vec<u16>, more: &mut Vec<u16>) {
    let mut whole = Vec::with_capacity(to.len() + more.len());
    whole.extend_from_slice(to);
    whole.extend_from_slice(more);
    to.wipe();
    more.wipe();
    *to = whole;
}

/// Two answers as one, for a call hands back one `Out`: what they commit, in order, and the state after the second. When the engine began anew in
/// between (`took_over`, `core_error`), the preedit of the first was never drawn and nothing else will commit it.
fn then(first: Option<Out>, mut second: Out) -> Out {
    let Some(mut first) = first else { return second };
    if second.took_over || second.core_error {
        append(&mut first.commit, &mut first.preedit);
    }
    append(&mut first.commit, &mut second.commit);
    second.commit = std::mem::take(&mut first.commit);
    first.wipe();
    second
}

/// The composition ends with this answer: its preedit is committed and nothing it drew stays.
fn end_with(o: &mut Out) {
    append(&mut o.commit, &mut o.preedit);
    o.cursor_utf16 = 0;
    o.candidates.iter_mut().for_each(Wipe::wipe);
    o.candidates.clear();
    o.candidate_selected = -1;
    o.candidate_total = 0;
    o.pending = false;
    o.pred_pending = false;
}

/// Rule 21 for an answer that comes late: the key was eaten when it was typed, so a character the core leaves to the app is put in here. Printable ASCII
/// only (the keysym is the character), never a key with a chord.
fn left_to_the_app(o: &Out, sym: u32, states: u32) -> Option<char> {
    let chord = ks::CTRL | ks::ALT | ks::SUPER | ks::SUPER2 | ks::HYPER | ks::HYPER2 | ks::META | ks::MOD5;
    if o.handled || o.core_error || !o.preedit.is_empty() || o.candidate_selected >= 0 || states & chord != 0 {
        return None;
    }
    char::from_u32(sym).filter(|c| matches!(c, ' '..='~'))
}

/// Plain `Ctrl+;` (including with CapsLock) with nothing composing is fcitx5's clipboard; `Ctrl+Shift+;` (`：`) reaches the core.
fn clipboard_key(ctx: &Ctx, k: &keys::Key) -> bool {
    k.kind == keys::KIND_CHAR && k.ch == u32::from(';') && (k.modifiers & !keys::MOD_CAPS) == keys::MOD_CONTROL && !ctx.composing && !ctx.window_open
}

/// Whether the key may go behind the ones in flight, by the table both platforms share. The keypad (`XK_KP_*`) may not. `letters_pick` and `marked` are the connection's.
fn may_pipeline(ctx: &Ctx, layout: u8, (letters_pick, marked): (bool, bool), sym: u32, states: u32, k: &keys::Key) -> bool {
    let key = match (sym, k.kind) {
        (0xff80..=0xffbe, _) => PipeKey::Other,
        (0x20, KIND_SPACE) => PipeKey::Space,
        (0xff08, _) => PipeKey::Backspace,
        (_, keys::KIND_CHAR) if char::from_u32(k.ch).is_some_and(|c| "asdfghjkl".contains(c)) => PipeKey::PickLetter,
        (_, keys::KIND_CHAR) if char::from_u32(k.ch).is_some_and(|c| c.is_ascii_alphabetic()) => PipeKey::Letter,
        (_, keys::KIND_CHAR) => PipeKey::Symbol,
        _ => PipeKey::Other,
    };
    let chord = ks::CTRL | ks::ALT | ks::SUPER | ks::SUPER2 | ks::HYPER | ks::HYPER2 | ks::META | ks::MOD5 | ks::CAPS;
    let state = PipeState {
        chord: states & chord != 0,
        shift: states & ks::SHIFT != 0,
        ascii_mode: ctx.ascii,
        // In double and Hanyu Pinyin the window is open all the while something is composed, drawn yet or not.
        window: ctx.window_open || matches!(layout, 2 | 3),
        // Only a window that is drawn: with none to look at, a letter is typed.
        letters_pick: ctx.window_open && letters_pick,
        marked: ctx.composing && marked,
        // `key_inner` let every key of such a field through.
        private: ctx.gate.passthrough(),
    };
    client::may_pipeline(key, state)
}

/// How `reap_owed` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReapState {
    /// Nothing of this context is in flight any more.
    Drained,
    /// Answers are still to come, whether or not some came.
    StillPending,
    /// The connection is gone, and every key in flight and the composition with it. The key at hand is not sent.
    Failed,
}

/// Constructs a synthetic `Out` carrying only a single commit string (for English-mode `CjkSpacing`).
fn synthetic_commit_out(config_gen: u64, commit: Vec<u16>) -> Out {
    Out {
        config_gen,
        ran: true,
        core_error: false,
        took_over: false,
        handled: true,
        pending: false,
        pred_pending: false,
        full_width: false,
        commit,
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

#[derive(Default)]
struct Breaker {
    timeouts: u32,
    breaker_until: u64,
    cooldown_until: u64,
    /// The socket file as it was just before the last connect.
    sock: Option<sys::SockId>,
    /// The protocol version of the last frame read: `Refuse` is the one answer that may carry another than this client's.
    peer_proto: Option<u16>,
    /// `Refuse { 1 }`: an engine of another protocol version.
    refused: Option<ProtoRefusal>,
}

/// An engine refused this client's protocol version: the one an upgrade left running, or the newer one when fcitx5 itself was not restarted.
/// It cannot change its mind, so nothing connects to it while its socket is there ([`PROTO_RETRY_MS`] at most).
struct ProtoRefusal {
    /// The socket file that led to it. `None` (no file was seen just before the connect): not held against any.
    sock: Option<sys::SockId>,
    until: u64,
}

struct Conn {
    fd: OwnedFd,
    /// The engine's doorbell (LINUX-WAKE-1) until the caller takes it (`Client::take_bell`); an old engine sends none.
    bell: Option<OwnedFd>,
    core: ConnState,
    /// The last `SetApp` sent on this connection.
    last_app: Option<(u64, Vec<u16>)>,
    /// Mirror of `serve.rs`'s per-connection `full_width` set so hitting `FULL_WIDTH_MAX` clears both sides in lockstep.
    fw_ctxs: HashSet<u64>,
}

/// The `ClientPort` of one call: the socket, the call's hard limit, the breaker.
struct Port<'a> {
    fd: RawFd,
    base: Instant,
    hard_ms: u64,
    br: &'a mut Breaker,
    /// Where descriptors that come with a frame's first bytes go; `None` (every read but the `Welcome`'s): not asked for, and the
    /// Linux kernel closes any.
    fds: Option<&'a mut Vec<OwnedFd>>,
}

impl Port<'_> {
    fn now(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    fn read_exact(&mut self, buf: &mut [u8], by: u64, before: usize) -> Result<(), (u32, usize)> {
        let mut got = 0;
        while got < buf.len() {
            // `before == 0`: the frame's header, whose first byte carries the descriptor.
            let read = match self.fds.as_deref_mut().filter(|_| before == 0) {
                Some(fds) => sys::recv_with_fds(self.fd, &mut buf[got..], fds),
                None => sys::recv_some(self.fd, &mut buf[got..], false),
            };
            match read {
                Ok(Some(n)) => got += n,
                Ok(None) => {
                    let now = self.now();
                    if now >= by || !sys::wait(self.fd, libc::POLLIN, by - now) {
                        return Err((client::ERR_TIMEOUT_CODE, before + got));
                    }
                }
                Err(_) => return Err((client::ERR_BROKEN_PIPE_CODE, before + got)),
            }
        }
        Ok(())
    }
}

impl ClientPort for Port<'_> {
    fn now_ms(&self) -> u64 {
        self.now()
    }
    fn now_us(&self) -> u64 {
        self.base.elapsed().as_micros() as u64
    }
    fn write_frame(&mut self, frame: &[u8], deadline_ms: u64) -> Result<(), u32> {
        let by = deadline_ms.min(self.hard_ms);
        let mut off = 0;
        while off < frame.len() {
            match sys::send_some(self.fd, &frame[off..]) {
                Ok(0) => {
                    let now = self.now();
                    if now >= by || !sys::wait(self.fd, libc::POLLOUT, by - now) {
                        return Err(client::ERR_TIMEOUT_CODE);
                    }
                }
                Ok(n) => off += n,
                Err(_) => return Err(client::ERR_BROKEN_PIPE_CODE),
            }
        }
        Ok(())
    }
    fn read_frame_counted(&mut self, deadline_ms: u64) -> Result<Vec<u8>, (u32, usize)> {
        let by = deadline_ms.min(self.hard_ms);
        let mut head = [0u8; 4];
        self.read_exact(&mut head, by, 0)?;
        let n = proto::frame_len(head).ok_or((client::ERR_BAD_DATA_CODE, 4))?;
        let mut f = vec![0u8; n];
        f[..4].copy_from_slice(&head);
        if let Err(e) = self.read_exact(&mut f[4..], by, 4) {
            // Half an answer is typed text too (R2).
            f.wipe();
            return Err(e);
        }
        self.br.peer_proto = proto::header(&f).map(|h| h.proto);
        Ok(f)
    }
    fn peek_pipe(&mut self) -> Result<PeekFrameStatus, u32> {
        let mut h = [0u8; 4];
        let n = match sys::recv_some(self.fd, &mut h, true) {
            Ok(Some(n)) => n,
            Ok(None) => 0,
            Err(_) => return Err(client::ERR_BROKEN_PIPE_CODE),
        };
        let avail = sys::available(self.fd).map_err(|_| client::ERR_BROKEN_PIPE_CODE)?;
        Ok(client::classify_peek_bytes(n, avail, h))
    }
    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms.min(self.hard_ms.saturating_sub(self.now()))));
    }
    fn mark_active(&mut self) {}
    fn record_timing(&mut self, _event: u32, _a: u64, _b: u64) {}
    fn diag_value(&mut self, _event: u32, _value: u64) {}
    fn on_timeouts_reset(&mut self) {
        self.br.timeouts = 0;
    }
    fn on_failed(&mut self, code: u32) {
        if code == client::ERR_TIMEOUT_CODE {
            self.br.timeouts += 1;
            if self.br.timeouts >= 2 {
                self.br.breaker_until = self.now() + BREAKER_MS;
                self.br.timeouts = 0;
            }
        } else {
            self.br.timeouts = 0;
        }
    }
    fn on_refused(&mut self, m: &ServerMsg) {
        self.br.timeouts = 0;
        match m {
            ServerMsg::Refuse { reason: proto::REFUSE_PROTO } => {
                self.br.refused = Some(ProtoRefusal { sock: self.br.sock, until: self.now() + PROTO_RETRY_MS });
            }
            ServerMsg::Refuse { reason: proto::REFUSE_CLIENT } => self.br.cooldown_until = self.now() + COOLDOWN_MS,
            // NotReady, Busy, a limit or an unknown code: this key passes; the next one connects again.
            _ => {}
        }
    }
    fn on_config_updated(&mut self, _cfg: ClientConfig) {}
}

/// The rerank poll's view of one context (`poll::Poller::session`).
struct PollPort<'a> {
    core: &'a mut ConnState,
    sock: Port<'a>,
    ctx: u64,
    comp: Option<usize>,
    out: Option<Out>,
    gave_up: bool,
}

impl poll::Port for PollPort<'_> {
    fn comp(&self) -> Option<usize> {
        self.comp
    }
    fn now_us(&self) -> u64 {
        self.sock.now_us()
    }
    fn ask(&mut self, acked: u64) -> Asked {
        client::poll_conn(self.core, &mut self.sock, self.ctx, acked)
    }
    fn write(&mut self, out: &Out) -> WriteOutcome {
        self.out = Some(out.clone());
        WriteOutcome::Changed
    }
    fn on_snapshot(&mut self, _out: &Out) {}
    fn on_idle(&mut self, _pred_pending: bool) {}
    fn give_up(&mut self) {
        self.gave_up = true;
    }
    fn record(&mut self, _event: u32, _a: u64, _b: u64) {}
}

/// The four quick settings exposed in fcitx5's Configuration page (LINUX-W2-CLEAR-FCITX §3.2).
/// Matches `BopomolaQuickSettings` in `include/bopomola_client.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuickSettings {
    /// `0` Mac / `1` Microsoft / `2` Chewing.
    pub key_scheme: u32,
    /// `0` off / `1` on.
    pub prediction: u32,
    /// `0` off / `1` on.
    pub rerank: u32,
    /// `0` horizontal / `1` vertical.
    pub candidate_vertical: u32,
}

const WRITER_SLOTS: usize = 5;
const SLOT_SIMPLIFIED: usize = 4;
const WRITER_KEYS: [&str; WRITER_SLOTS] = [
    ws::VAL_KEY_SCHEME,
    ws::VAL_PREDICTION,
    ws::VAL_RERANK,
    ws::VAL_CANDIDATE_VERTICAL,
    ws::VAL_SIMPLIFIED_OUTPUT,
];

impl QuickSettings {
    pub fn valid(&self) -> bool {
        self.key_scheme <= 2 && self.prediction <= 1 && self.rerank <= 1 && self.candidate_vertical <= 1
    }

    pub fn from_settings(s: &ws::Settings) -> Self {
        Self {
            key_scheme: u32::from(s.key_scheme),
            prediction: u32::from(s.prediction),
            rerank: u32::from(s.rerank),
            candidate_vertical: u32::from(s.candidate_vertical),
        }
    }

    fn as_array(&self) -> [u32; 4] {
        [self.key_scheme, self.prediction, self.rerank, self.candidate_vertical]
    }

    fn overlay(&mut self, slots: &[Option<u32>; WRITER_SLOTS]) {
        if let Some(v) = slots[0] {
            self.key_scheme = v;
        }
        if let Some(v) = slots[1] {
            self.prediction = v;
        }
        if let Some(v) = slots[2] {
            self.rerank = v;
        }
        if let Some(v) = slots[3] {
            self.candidate_vertical = v;
        }
    }
}

#[derive(Default)]
struct WriterState {
    pending: [Option<u32>; WRITER_SLOTS],
    in_flight: [Option<u32>; WRITER_SLOTS],
    /// The text of the last settings file that was not refused (empty: there was none). These settings stay in use while the file is refused, so a
    /// file with broken content is replaced by this one plus the change.
    in_use: String,
    /// Tracks per-slot keys whose background write failed so a subsequent apply retries them (0..4)
    /// or `reconcile_simplified_writer` rolls back slot 4 (`SEC-02`).
    failed_slots: [bool; WRITER_SLOTS],
    shutdown: bool,
}

#[cfg(test)]
#[derive(Default)]
struct WriterTestHooks {
    on_before_write: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    on_after_write_before_clear: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    on_after_read_before_overlay: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    on_in_flight_cleared: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

#[cfg(test)]
impl WriterTestHooks {
    fn run(slot: &Mutex<Option<Box<dyn Fn() + Send + Sync>>>) {
        if let Some(f) = slot.lock().unwrap().as_ref() {
            f();
        }
    }
}

/// O(1) coalescing background settings writer bound strictly to `Client`'s lifetime (`Drop` shuts down and `join`s).
struct SettingsWriter {
    shared: Arc<(Mutex<WriterState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
    /// Isolated config root for unit & integration tests (`None` in production `Client::new`).
    xdg_override: Option<PathBuf>,
    #[cfg(test)]
    hooks: Arc<WriterTestHooks>,
}

impl SettingsWriter {
    fn new() -> Self {
        Self {
            shared: Arc::new((Mutex::new(WriterState::default()), Condvar::new())),
            handle: None,
            xdg_override: None,
            #[cfg(test)]
            hooks: Arc::new(WriterTestHooks::default()),
        }
    }

    fn settings_path(&self) -> Option<PathBuf> {
        settings_path(self.xdg_override.as_deref())
    }

    fn ensure_started(&mut self) -> bool {
        if self.handle.is_some() {
            return true;
        }
        let shared = Arc::clone(&self.shared);
        let xdg_override = self.xdg_override.clone();
        #[cfg(test)]
        let hooks = Arc::clone(&self.hooks);
        match std::thread::Builder::new().name("bopomola-cfg".into()).spawn(move || {
            writer_loop(
                shared,
                xdg_override,
                #[cfg(test)]
                hooks,
            );
        }) {
            Ok(h) => {
                self.handle = Some(h);
                true
            }
            Err(_) => false,
        }
    }
}

impl Drop for SettingsWriter {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let (lock, cv) = &*self.shared;
            {
                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                g.shutdown = true;
            }
            cv.notify_one();
            let _ = handle.join();
        }
    }
}

fn settings_path(xdg_override: Option<&Path>) -> Option<PathBuf> {
    xdg_override.map_or_else(sf::path, |xdg| Some(xdg.join(sf::DIR_NAME).join(sf::FILE_NAME)))
}

fn writer_loop(
    shared: Arc<(Mutex<WriterState>, Condvar)>,
    xdg_override: Option<PathBuf>,
    #[cfg(test)] hooks: Arc<WriterTestHooks>,
) {
    let (lock, cv) = &*shared;
    loop {
        let (batch, in_use) = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            while g.pending.iter().all(Option::is_none) && !g.shutdown {
                g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            if g.pending.iter().all(Option::is_none) && g.shutdown {
                break;
            }
            let taken = g.pending;
            g.pending = [None; WRITER_SLOTS];
            g.in_flight = taken;
            (taken, g.in_use.clone())
        };

        let mut changes: Vec<(&str, u32)> = Vec::with_capacity(WRITER_SLOTS);
        for (i, val) in batch.iter().enumerate() {
            if let Some(v) = *val {
                changes.push((WRITER_KEYS[i], v));
            }
        }
        let mut write_failed = false;
        if !changes.is_empty() {
            #[cfg(test)]
            WriterTestHooks::run(&hooks.on_before_write);

            let res = if let Some(ref xdg) = xdg_override {
                sf::write_keeping_with(Some(xdg.as_os_str()), None, sys::euid(), &changes, &in_use)
            } else {
                sf::write_keeping(&changes, &in_use)
            };

            if let Err(_e) = res {
                write_failed = true;
                #[cfg(not(test))]
                if xdg_override.is_none() {
                    // Not `eprintln!`: it panics where stderr is a closed terminal.
                    let _ = std::io::Write::write_all(&mut std::io::stderr(), b"bopomola: failed to save settings\n");
                }
            }

            #[cfg(test)]
            WriterTestHooks::run(&hooks.on_after_write_before_clear);
        }

        {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.in_flight = [None; WRITER_SLOTS];
            if !write_failed {
                // What was just written is in use as well.
                if let Some(text) = sf::file_text(settings_path(xdg_override.as_deref()).as_deref()) {
                    g.in_use = text;
                }
            }
            for (i, val) in batch.iter().enumerate() {
                if val.is_some() {
                    g.failed_slots[i] = write_failed;
                }
            }
            #[cfg(test)]
            WriterTestHooks::run(&hooks.on_in_flight_cleared);
        }
    }
}

/// The addon's client: one per fcitx5 process (one engine instance), used only from the thread that made it.
pub struct Client {
    thread: ThreadId,
    base: Instant,
    path: Option<PathBuf>,
    engine: PathBuf,
    dev: bool,
    conn: Option<Conn>,
    br: Breaker,
    last_spawn_ms: Option<u64>,
    /// [`Client::end_older_engine`] has taken a socket away, and no engine has welcomed this addon since.
    ended_older: bool,
    child: Option<(libc::pid_t, u64)>,
    next_ctx: u64,
    shift: ShiftTap,
    shift_down: (bool, bool),
    /// The latest `ClientConfig` seen (kept across reconnects for the Shift toggle).
    config: ClientConfig,
    /// Current key scheme (`0` Mac / `1` Microsoft / `2` Chewing); FullWidth is enabled iff `matches!(key_scheme, 1 | 2) && layout <= 1`.
    key_scheme: u8,
    /// Current keyboard layout (`0` Standard / `1` ETen / `2` Flypy / `3` Pinyin); FullWidth is enabled only for `layout <= 1`.
    layout: u8,
    /// Timestamp (`self.now()`) of the last disk re-check in `focus_in`.
    last_scheme_check_ms: u64,
    /// Last `ClientConfig.config_gen` synchronized from the engine (`0` before first `Welcome`).
    last_config_gen: u64,
    /// Another number for every connection and for every time without one.
    conn_gen: u64,
    /// Monotonic generation bumped on every disconnect or FullWidth disablement so stale per-`Ctx` flags read false.
    fw_gen: u64,
    /// Effective `SimplifiedOutput` state (initialized from disk, updated optimistically on panel toggle and reconciled from engine/disk).
    simplified_output: bool,
    /// Bounded deadline (`now() + SETTINGS_SETTLE_MS`) while a `SimplifiedOutput` toggle settles across the engine's hot-reload window.
    simplified_settle_until_ms: Option<u64>,
    /// Background settings writer; joined in `Drop` before `dlclose`.
    writer: SettingsWriter,
}

impl Client {
    /// `path`: the engine's socket; `engine`: the file `--socket` is started from; `dev`: a development build (the engine file may
    /// be owned by the user, `BOPOMOLA_DATA` passes).
    pub fn new(path: Option<PathBuf>, engine: PathBuf, dev: bool) -> Self {
        Self::new_inner(path, engine, dev, SettingsWriter::new())
    }

    /// Integration-test constructor with an isolated `XDG_CONFIG_HOME` (never mutates process environment).
    #[doc(hidden)]
    pub fn new_with_xdg(path: Option<PathBuf>, engine: PathBuf, dev: bool, xdg: PathBuf) -> Self {
        let mut w = SettingsWriter::new();
        w.xdg_override = Some(xdg);
        Self::new_inner(path, engine, dev, w)
    }

    fn new_inner(path: Option<PathBuf>, engine: PathBuf, dev: bool, writer: SettingsWriter) -> Self {
        let mut c = Client {
            thread: std::thread::current().id(),
            base: Instant::now(),
            path,
            engine,
            dev,
            conn: None,
            br: Breaker::default(),
            last_spawn_ms: None,
            ended_older: false,
            child: None,
            next_ctx: 1,
            shift: ShiftTap::default(),
            shift_down: (false, false),
            // Linux keeps ShiftToggle off by default until Welcome delivers the engine's settings (docs/spec/linux.md §4.1).
            config: ClientConfig { shift_toggle: false, ..ClientConfig::default() },
            key_scheme: 0,
            layout: 0,
            last_scheme_check_ms: 0,
            last_config_gen: 0,
            fw_gen: 1,
            conn_gen: 0,
            simplified_output: false,
            simplified_settle_until_ms: None,
            writer,
        };
        let (disk, _) = c.read_disk_settings();
        c.key_scheme = disk.key_scheme;
        c.layout = disk.layout;
        c.config.cjk_spacing = disk.cjk_spacing;
        // SEC-05: seed both `simplified_output` and `config.simplified_output` from disk at startup.
        c.simplified_output = disk.simplified_output;
        c.config.simplified_output = disk.simplified_output;
        c
    }

    /// Reads the on-disk `settings.conf` (without overlaying `in_flight`/`pending`) under the writer mutex, returning
    /// `(parsed_settings, key_scheme_clean)` where `key_scheme_clean` is true iff slot 0 has no pending/in-flight/failed write.
    fn read_disk_settings(&self) -> (ws::Settings, bool) {
        let (lock, _cv) = &*self.writer.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let text = sf::file_text(self.writer.settings_path().as_deref());
        let parsed = sf::parse(text.as_deref().unwrap_or(""));
        if let Some(text) = text {
            g.in_use = text;
        }
        let key_scheme_clean = g.pending[0].is_none() && g.in_flight[0].is_none() && !g.failed_slots[0];
        (parsed, key_scheme_clean)
    }

    fn bump_fw_gen(&mut self) {
        self.fw_gen = self.fw_gen.wrapping_add(1).max(1);
        if let Some(conn) = self.conn.as_mut() {
            conn.fw_ctxs.clear();
        }
    }

    fn apply_authoritative_full_width(&mut self, ctx: &mut Ctx, on: bool) {
        let next_fw = self.connected() && self.full_width_enabled() && on;
        if next_fw {
            let over_cap = self.conn.as_ref().is_some_and(|c| c.fw_ctxs.len() >= FULL_WIDTH_MAX && !c.fw_ctxs.contains(&ctx.id));
            if over_cap {
                self.bump_fw_gen();
            }
            if let Some(conn) = self.conn.as_mut() {
                conn.fw_ctxs.insert(ctx.id);
            }
        } else if let Some(conn) = self.conn.as_mut() {
            conn.fw_ctxs.remove(&ctx.id);
        }
        ctx.full_width = next_fw;
        ctx.fw_gen = self.fw_gen;
    }

    /// True iff `KeyScheme ∈ {1, 2}` (Microsoft/Chewing) and `Layout <= 1` (Standard/ETen): only then does the core support FullWidth.
    pub fn full_width_enabled(&self) -> bool {
        matches!(self.key_scheme, 1 | 2) && self.layout <= 1
    }

    /// Current full-width state of `ctx` (always `false` when disconnected, FullWidth disabled, or generation mismatched).
    pub fn full_width(&self, ctx: &Ctx) -> bool {
        self.connected() && self.full_width_enabled() && ctx.full_width && ctx.fw_gen == self.fw_gen
    }

    /// Current `SimplifiedOutput` state (initialized from disk, updated on panel toggles and engine/disk sync).
    pub fn simplified_output(&self) -> bool {
        self.simplified_output
    }

    /// Fast mutex-only rollback if background slot 4 (`SimplifiedOutput`) failed while idle (`SEC-02`).
    /// Only reads disk in the rare failure case when disconnected (or before first `Welcome`).
    fn reconcile_simplified_writer(&mut self) {
        let rollback = {
            let mut g = self.writer.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if !g.failed_slots[SLOT_SIMPLIFIED]
                || g.pending[SLOT_SIMPLIFIED].is_some()
                || g.in_flight[SLOT_SIMPLIFIED].is_some()
            {
                return;
            }
            g.failed_slots[SLOT_SIMPLIFIED] = false;
            if self.connected() && self.last_config_gen > 0 {
                self.config.simplified_output
            } else {
                // A refused file says nothing: back to the last value known from the file or an engine.
                sf::file_state(self.writer.settings_path().as_deref())
                    .settings()
                    .map_or(self.config.simplified_output, |(s, _)| s.simplified_output)
            }
        };
        self.simplified_settle_until_ms = None;
        self.simplified_output = rollback;
    }

    fn simplified_slot_busy(&self) -> bool {
        let g = self.writer.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.pending[SLOT_SIMPLIFIED].is_some() || g.in_flight[SLOT_SIMPLIFIED].is_some()
    }

    fn status_state(&self, ctx: &Ctx) -> (bool, bool, bool) {
        (self.full_width_enabled(), self.full_width(ctx), self.simplified_output)
    }

    fn with_status_flags(&mut self, ctx: &mut Ctx, f: impl FnOnce(&mut Self, &mut Ctx) -> u32) -> u32 {
        let before = self.status_state(ctx);
        let mut flags = f(self, ctx);
        self.reconcile_simplified_writer();
        let after = self.status_state(ctx);
        if (after.0, after.1) != (before.0, before.1) {
            flags |= FULL_WIDTH;
        }
        if after.2 != before.2 {
            flags |= SIMPLIFIED;
        }
        flags
    }

    fn with_status_flags_out(&mut self, ctx: &mut Ctx, f: impl FnOnce(&mut Self, &mut Ctx) -> (u32, Option<Out>)) -> (u32, Option<Out>) {
        let before = self.status_state(ctx);
        let (mut flags, out) = f(self, ctx);
        self.reconcile_simplified_writer();
        let after = self.status_state(ctx);
        if (after.0, after.1) != (before.0, before.1) {
            flags |= FULL_WIDTH;
        }
        if after.2 != before.2 {
            flags |= SIMPLIFIED;
        }
        (flags, out)
    }

    /// Synchronizes `Client` config, `layout`, and `key_scheme` against an engine `ClientConfig`
    /// (`Welcome`, `Out.config_gen` refresh, or `Poll` refresh).
    fn sync_engine_config(&mut self, cfg: ClientConfig) {
        let was_enabled = self.full_width_enabled();
        let prev_config_gen = self.last_config_gen;
        let config_gen_changed = prev_config_gen != 0 && cfg.config_gen != prev_config_gen;
        self.config = cfg;
        self.key_scheme = cfg.key_scheme;
        self.layout = cfg.layout;
        self.last_config_gen = cfg.config_gen;
        // SEC-02: ignore stale `cfg.simplified_output` while settle window is active until either the window
        // expires or the engine converges to the local target after slot 4 finishes writing (prevents a rapid
        // double-toggle or unrelated config reload advancing `config_gen` from overwriting the pending target).
        let simplified_settled = match self.simplified_settle_until_ms {
            None => true,
            Some(until) => {
                self.now() >= until
                    || (cfg.simplified_output == self.simplified_output && !self.simplified_slot_busy())
            }
        };
        if simplified_settled {
            self.simplified_output = cfg.simplified_output;
            self.simplified_settle_until_ms = None;
        }
        // Any engine config reload (`config_gen` advance) clears `full_width` in `serve.rs`, so bump `fw_gen` in lockstep.
        if config_gen_changed || (was_enabled && !self.full_width_enabled()) {
            self.bump_fw_gen();
        }
    }

    fn sync_conn_config(&mut self) {
        let Some(cfg) = self.conn.as_ref().map(|c| c.core.config) else { return };
        if cfg != self.config
            || cfg.config_gen != self.last_config_gen
            || self.simplified_settle_until_ms.is_some_and(|until| self.now() >= until)
        {
            self.sync_engine_config(cfg);
        }
    }

    /// Whether `out_config_gen` matches the last synced generation without disconnecting (for `!keep` / disconnected paths).
    fn config_gen_matches(&self, out_config_gen: u64) -> bool {
        out_config_gen == 0 || self.last_config_gen == 0 || out_config_gen == self.last_config_gen
    }

    /// Ensures `self.last_config_gen` caught up with `out_config_gen` after `sync_conn_config()`.
    /// If `finish_out`'s `GetConfig` timed out with 0 bytes (`keep == true`), `conn.core.config.config_gen`
    /// stayed stale while `serve.rs` already cleared `full_width` for the new generation; drop the socket
    /// so both sides reset cleanly instead of showing stale state.
    fn ensure_config_gen_synced(&mut self, out_config_gen: u64) -> bool {
        if !self.config_gen_matches(out_config_gen) {
            self.disconnect();
            return false;
        }
        true
    }

    /// Reads the four quick settings from `settings.conf` while holding the worker `Mutex` across `read_hardened`, `parse`,
    /// and overlaying `in_flight` then `pending`. The worker never holds this `Mutex` during `write`/`fsync`, so this call
    /// never blocks on `fsync`, while mathematically preventing the stale-read TOCTOU race against `in_flight` clearing.
    /// While the file is refused these are the last ones read, which stay in use (the defaults when there were none). A change made in the
    /// configuration window meanwhile is written when only the content is refused, and not when the file is not the user's own plain one.
    pub fn settings_read(&mut self) -> QuickSettings {
        let (lock, _cv) = &*self.writer.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(text) = sf::file_text(self.writer.settings_path().as_deref()) {
            g.in_use = text;
        }
        let mut out = QuickSettings::from_settings(&sf::parse(&g.in_use));
        #[cfg(test)]
        WriterTestHooks::run(&self.writer.hooks.on_after_read_before_overlay);
        out.overlay(&g.in_flight);
        out.overlay(&g.pending);
        out
    }

    /// Validates `next`, extracts only `next != prev` diffs, and enqueues them into the O(1) coalescing background writer.
    pub fn settings_apply_async(&mut self, prev: QuickSettings, next: QuickSettings) -> bool {
        if !next.valid() {
            return false;
        }
        let p = prev.as_array();
        let n = next.as_array();
        let mut diffs = [None; 4];
        let mut any = false;
        for i in 0..4 {
            if n[i] != p[i] {
                diffs[i] = Some(n[i]);
                any = true;
            }
        }
        let needs_retry = {
            let g = self.writer.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            // SEC-02: only check quick-settings slots 0..4 so slot 4 (SimplifiedOutput) failures never spin empty batches.
            g.failed_slots[..4].iter().any(|&f| f)
        };
        if !any && !needs_retry {
            return true;
        }
        if !self.writer.ensure_started() {
            return false;
        }
        let (lock, cv) = &*self.writer.shared;
        let mut retried_key_scheme = false;
        {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            for i in 0..4 {
                if let Some(v) = diffs[i] {
                    g.pending[i] = Some(v);
                    g.failed_slots[i] = false;
                } else if g.failed_slots[i] {
                    if i == 0 {
                        retried_key_scheme = true;
                    }
                    if g.pending[i].is_none() {
                        g.pending[i] = Some(n[i]);
                    }
                    g.failed_slots[i] = false;
                }
            }
        }
        cv.notify_one();
        if diffs[0].is_some() || retried_key_scheme {
            let changed = next.key_scheme != prev.key_scheme || retried_key_scheme;
            self.key_scheme = next.key_scheme as u8;
            if changed {
                // Drop the socket immediately on any KeyScheme switch so `serve.rs` clears per-connection
                // `full_width` and both sides reset cleanly to half-width.
                self.disconnect();
            }
        }
        true
    }

    /// Called from the thread that made this client.
    pub fn on_own_thread(&self) -> bool {
        std::thread::current().id() == self.thread
    }

    pub fn new_ctx(&mut self) -> Ctx {
        let id = self.next_ctx;
        self.next_ctx += 1;
        Ctx {
            id,
            gate: Gate::default(),
            composing: false,
            window_open: false,
            ascii: false,
            full_width: false,
            fw_gen: 0,
            comp_conn_gen: 0,
            poller: Poller::default(),
            last_char_kind: LastCharKind::Unknown,
            // SEC-1: fail-closed until `focus_in` or `update_inner` classifies `program`.
            excluded_commit: true,
            excluded_ascii: true,
            is_browser: false,
            simplified_hotkey_held: false,
            marks: Marks::default(),
        }
    }

    fn now(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    /// Every key passes through: the breaker, the engine that answered `Refuse { 1 }` or the `Refuse { 3 }` cool-down.
    pub fn blocked(&self) -> bool {
        let now = self.now();
        now < self.br.breaker_until || now < self.br.cooldown_until || self.refused_by_this_engine(now)
    }

    /// The socket file is still the one whose engine answered `Refuse { 1 }`. Only looks at the file: a connect would restart that
    /// engine's idle clock. One `lstat` a call, and only after such a refusal.
    fn refused_by_this_engine(&self, now: u64) -> bool {
        let Some(r) = &self.br.refused else { return false };
        now < r.until && r.sock.is_some() && self.path.as_deref().and_then(sys::sock_id) == r.sock
    }

    /// Right after `Refuse { 1 }`: an engine of an older protocol is one an upgrade left running, and it ends within its `STALE_CHECK`
    /// (30 s) once its socket file is gone, instead of after 10 idle minutes; every released engine does. Only the socket goes, never the bind
    /// lock beside it: the old engine holds that until it ends, so an engine started before then ends at once and two never serve. An engine of
    /// the same or a newer protocol is left alone (this addon is then the old one), or two versions could go on ending each other's engine.
    /// Once until an engine has welcomed this addon: when the next one is older too, the installed engine is (a downgrade without a restart of
    /// fcitx5), and ending it again and again would only load the models for nothing. When the file stays,
    /// [`Client::refused_by_this_engine`] waits for that engine as before.
    fn end_older_engine(&mut self, path: &std::path::Path) {
        if self.ended_older || self.br.peer_proto.is_none_or(|p| p >= proto::PROTO) {
            return;
        }
        if let Some(id) = self.br.refused.as_ref().and_then(|r| r.sock) {
            self.ended_older = sys::remove_socket(path, id);
        }
    }

    pub fn connected(&self) -> bool {
        self.conn.is_some()
    }

    /// The context shows a composition that no engine has any more: the connection it lives on is gone, and another one may have taken its place (a key
    /// of another context connects at once).
    fn stale_comp(&self, ctx: &Ctx) -> bool {
        ctx.composing && (!self.connected() || ctx.comp_conn_gen != self.conn_gen)
    }

    /// An answer with none behind it.
    fn take_out(&mut self, ctx: &mut Ctx, o: &Out) -> u32 {
        ctx.note_out(o);
        ctx.comp_conn_gen = self.conn_gen;
        ctx.settle(o, self.now(), self.base.elapsed().as_micros() as u64)
    }

    /// The doorbell of the current connection, once: the caller owns it from then on, so dropping the connection cannot close a
    /// descriptor the caller's event loop still watches. Readable (one zero byte per ring): call `tick` now. End of file: the
    /// connection is gone.
    pub fn take_bell(&mut self) -> Option<OwnedFd> {
        self.conn.as_mut()?.bell.take()
    }

    /// Drops the connection and bumps `fw_gen` so every context's full-width flag reads `false` across disconnects.
    pub fn disconnect(&mut self) {
        self.conn = None;
        self.conn_gen += 1;
        self.bump_fw_gen();
    }

    fn port(&mut self, hard_ms: u64) -> Option<(&mut Conn, Port<'_>)> {
        let base = self.base;
        let conn = self.conn.as_mut()?;
        let fd = conn.fd.as_raw_fd();
        Some((conn, Port { fd, base, hard_ms, br: &mut self.br, fds: None }))
    }

    /// Starts the engine, at most once per [`SPAWN_GAP_MS`], when its file passes the packaging check. True when a child was
    /// started (the caller runs the reap timer).
    fn spawn_engine(&mut self) -> bool {
        let now = self.now();
        if self.last_spawn_ms.is_some_and(|t| now.saturating_sub(t) < SPAWN_GAP_MS) || self.child.is_some() {
            return false;
        }
        self.last_spawn_ms = Some(now);
        if !sys::engine_file_ok(&self.engine, self.dev) {
            return false;
        }
        match sys::spawn(&self.engine, &sys::engine_env(self.dev)) {
            Some(pid) => {
                self.child = Some((pid, now));
                true
            }
            None => false,
        }
    }

    /// The pid of a started engine not yet reaped (tests).
    #[doc(hidden)]
    pub fn child(&self) -> Option<i32> {
        self.child.map(|(p, _)| p)
    }

    /// The reap timer (every 50 ms, up to [`REAP_FOR_MS`]): true while it should run again. Only the started pid is waited for.
    pub fn reap(&mut self) -> bool {
        let Some((pid, started)) = self.child else { return false };
        if sys::reaped(pid) || self.now().saturating_sub(started) >= REAP_FOR_MS {
            self.child = None;
            return false;
        }
        true
    }

    /// Connects, checks the server's uid and says Hello within the call's limit. On `ENOENT` / `ECONNREFUSED` starts the engine
    /// (`REAP` in `flags`); every failure leaves no connection (the key passes through).
    fn ensure(&mut self, hard_ms: u64, flags: &mut u32) -> bool {
        if self.conn.is_some() {
            return true;
        }
        let Some(path) = self.path.clone() else { return false };
        let base = self.base;
        // Before the connect: if the socket is replaced in between, a refusal is held against the file that is gone, and the next key tries again.
        self.br.sock = sys::sock_id(&path);
        let fd = match sys::connect(&path, || base.elapsed().as_millis() as u64, hard_ms) {
            sys::Connect::Ok(fd) => fd,
            sys::Connect::Absent => {
                // The engine that refused is gone, so the next one is asked whatever its socket file looks like: on Linux a file made right
                // after another was removed can have the same inode number and change time.
                self.br.refused = None;
                if self.spawn_engine() {
                    *flags |= REAP;
                }
                return false;
            }
            sys::Connect::Failed => return false,
        };
        if !server_uid_ok(sys::peer_uid(fd.as_raw_fd()), sys::euid()) {
            return false;
        }
        let mut core = ConnState::new();
        // On every path out of here but the last, what arrived is closed.
        let mut fds = Vec::new();
        let mut port = Port { fd: fd.as_raw_fd(), base, hard_ms, br: &mut self.br, fds: Some(&mut fds) };
        // SAFETY: getpid cannot fail.
        let pid = unsafe { libc::getpid() } as u32;
        // One connection serves every app: Hello names none (each context's app goes in SetApp).
        let hello = ClientMsg::Hello { build_hash: proto::BUILD_HASH, pid, tid: 0, app_id: Vec::new() };
        let welcome_cfg = match core.send(&mut port, &hello, hard_ms).map_err(|e| (e, 0)).and_then(|seq| core.answer_counted(&mut port, seq, hard_ms)) {
            Ok(ServerMsg::Welcome { build_hash, config }) => {
                let (cfg, mismatch) = client::apply_welcome(build_hash, config);
                core.config = cfg;
                core.version_mismatch = mismatch;
                cfg
            }
            Ok(m) => {
                port.on_refused(&m);
                if matches!(m, ServerMsg::Refuse { reason: proto::REFUSE_PROTO }) {
                    self.end_older_engine(&path);
                }
                return false;
            }
            Err((code, _)) => {
                port.on_failed(code);
                return false;
            }
        };
        self.sync_engine_config(welcome_cfg);
        self.br.refused = None;
        self.ended_older = false;
        // The first one, if it is a socket; the others are closed here.
        let bell = fds.into_iter().next().filter(sys::is_socket);
        self.conn = Some(Conn { fd, bell, core, last_app: None, fw_ctxs: HashSet::new() });
        self.conn_gen += 1;
        true
    }

    /// Sends `SetApp` when this context's app differs from the last one sent on this connection (no answer; a failed write
    /// closes the connection).
    fn sync_app(&mut self, ctx: u64, program: &[u8], hard_ms: u64) {
        let app = sanitize_app_id(program);
        let Some((conn, mut port)) = self.port(hard_ms) else { return };
        if conn.last_app.as_ref().is_some_and(|(c, a)| *c == ctx && *a == app) {
            return;
        }
        let m = ClientMsg::SetApp { ctx, app_id: app.clone() };
        if conn.core.send(&mut port, &m, hard_ms).is_ok() {
            conn.last_app = Some((ctx, app));
        } else {
            self.disconnect();
        }
    }

    /// Takes over external `settings.conf` edits. No file: the defaults. A refused file (docs/spec/linux.md §4.1) changes nothing,
    /// as in the engine, which keeps its settings too: the connection and the status area stay as they are.
    fn sync_settings_file(&mut self, now: u64) {
        let was_enabled = self.full_width_enabled();
        let simplified_settling = self.simplified_settle_until_ms.is_some_and(|until| now < until);
        let (disk, key_scheme_clean, simplified_sync) = {
            let (lock, _cv) = &*self.writer.shared;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let Some(text) = sf::file_text(self.writer.settings_path().as_deref()) else { return };
            let parsed = sf::parse(&text);
            g.in_use = text;
            let key_scheme_clean = g.pending[0].is_none() && g.in_flight[0].is_none() && !g.failed_slots[0];
            let slot4_idle = g.pending[SLOT_SIMPLIFIED].is_none() && g.in_flight[SLOT_SIMPLIFIED].is_none();
            let sync_simp = slot4_idle && !simplified_settling;
            if sync_simp {
                g.failed_slots[SLOT_SIMPLIFIED] = false;
            }
            (parsed, key_scheme_clean, sync_simp)
        };
        if key_scheme_clean {
            let was_fw_scheme = matches!(self.key_scheme, 1 | 2);
            let next_fw_scheme = matches!(disk.key_scheme, 1 | 2);
            if next_fw_scheme != was_fw_scheme {
                self.key_scheme = disk.key_scheme;
                // Drop the socket immediately so `serve.rs` clears per-connection `full_width` when
                // external settings cross `0 <-> 1/2`.
                self.disconnect();
            } else if !self.connected() {
                self.key_scheme = disk.key_scheme;
            }
        }
        // SEC-05: sync external `SimplifiedOutput` edits regardless of `self.connected()` when slot 4 is idle and not settling.
        if simplified_sync {
            self.simplified_output = disk.simplified_output;
            self.simplified_settle_until_ms = None;
        }
        if !self.connected() {
            self.layout = disk.layout;
            self.config.cjk_spacing = disk.cjk_spacing;
            self.config.simplified_output = disk.simplified_output;
        }
        if was_enabled && !self.full_width_enabled() {
            self.bump_fw_gen();
        }
    }

    /// The context took the focus: its app is named to the engine when connected (never connects by itself), and external
    /// `settings.conf` edits (from `bopomola-settings`) are re-read at most once per second.
    pub fn focus_in(&mut self, ctx: &mut Ctx, program: &[u8]) {
        ctx.last_char_kind = LastCharKind::Unknown;
        ctx.simplified_hotkey_held = false;
        ctx.excluded_commit = cjk_spacing::is_excluded_commit_program(program);
        ctx.excluded_ascii = cjk_spacing::is_excluded_ascii_program(program);
        ctx.is_browser = is_browser_program(program);
        // With keys in flight, whichever context they are of, the file waits for the next focus: a change of the key scheme in it drops the connection, and
        // the keys with it.
        let quiet = !self.key_in_flight();
        let now = self.now();
        if quiet && now.saturating_sub(self.last_scheme_check_ms) >= SCHEME_CHECK_GAP_MS {
            self.last_scheme_check_ms = now;
            self.sync_settings_file(now);
        }
        self.reconcile_simplified_writer();
        // Nor does anything but a key go behind them; the next key that is sent alone names the app.
        if quiet {
            let hard = self.now() + SHORT_MS;
            self.sync_app(ctx.id, program, hard);
        }
    }

    /// `deactivate`, `reset`, focus out, or into a password field: the engine drops the context's composition (`Release`, 40 ms,
    /// never sent again); a key still owed becomes late (dropped by its seq), except an owed `Shift+Space` forces disconnect so
    /// the server clears its full-width state instead of leaving it desynced. Returns `FULL_WIDTH` when disconnecting cleared
    /// this context's full-width indicator (normal focus-out returns `PASS` and preserves per-context full-width).
    pub fn release(&mut self, ctx: &mut Ctx) -> u32 {
        self.with_status_flags(ctx, |c, x| {
            c.release_inner(x);
            PASS
        })
    }

    /// A key's answer is still owed on this connection, whichever context it is for.
    fn key_in_flight(&self) -> bool {
        self.inflight_owner().is_some()
    }

    /// The context of the keys in flight.
    fn inflight_owner(&self) -> Option<u64> {
        self.conn.as_ref().and_then(|c| c.core.inflight_owner_ctx())
    }

    fn release_inner(&mut self, ctx: &mut Ctx) {
        ctx.marks.left();
        // The keys in flight of another context have taken the engine from this one already; they and their answers are not this one's to give up.
        if self.inflight_owner().is_some_and(|c| c != ctx.id) {
            ctx.end();
            return;
        }
        if self.conn.as_ref().is_some_and(|c| c.core.inflight.front().is_some_and(|k| k.is_shift_space())) {
            ctx.end();
            self.disconnect();
            return;
        }
        ctx.end();
        let hard = self.now() + SHORT_MS;
        let Some((conn, mut port)) = self.port(hard) else { return };
        let mut close = client::transfer_pending_to_late_conn(&mut conn.core, &mut port);
        conn.core.composing = false;
        close |= conn.core.send(&mut port, &ClientMsg::Release { ctx: ctx.id }, hard).is_err();
        if close {
            self.disconnect();
        }
    }

    /// The capability flags or the program changed: entering a password field mid-composition (or with a key's answer still
    /// owed, which would otherwise land in the field) drops it (`CLEAR`).
    pub fn update(&mut self, ctx: &mut Ctx, caps: u64, program: &[u8]) -> u32 {
        self.with_status_flags(ctx, |c, x| c.update_inner(x, caps, program))
    }

    fn update_inner(&mut self, ctx: &mut Ctx, caps: u64, program: &[u8]) -> u32 {
        // SEC-1: recompute both exclusion flags and browser flag from `program` before checking the reset condition.
        ctx.excluded_commit = cjk_spacing::is_excluded_commit_program(program);
        ctx.excluded_ascii = cjk_spacing::is_excluded_ascii_program(program);
        ctx.is_browser = is_browser_program(program);
        let (purpose, hints) = gate_bits(caps, program);
        let was_composing = ctx.composing || ctx.poller.in_pending_key() || self.inflight_owner() == Some(ctx.id);
        // A key whose answer is still owed already reached the core, so it counts as composing (marks the composition private).
        if ctx.gate.set_content_type(purpose, hints, was_composing) && was_composing {
            self.release_inner(ctx);
            return CLEAR;
        }
        if ctx.gate.blocks_cjk_spacing() || ctx.excluded_commit {
            ctx.last_char_kind = LastCharKind::Unknown;
        }
        PASS
    }

    /// Toggle full-width for `ctx` (invoked from the fcitx5 StatusArea `FullWidthAction::activate`).
    pub fn toggle_full_width(&mut self, ctx: &mut Ctx, caps: u64, program: &[u8]) -> u32 {
        self.with_status_flags(ctx, |c, x| c.toggle_full_width_inner(x, caps, program))
    }

    /// Toggle Simplified Chinese output (invoked from the fcitx5 StatusArea `SimplifiedAction::activate`).
    /// Persists asynchronously via slot 4 of `SettingsWriter`; fail-closed on password fields/managers (`SEC-02`).
    pub fn toggle_simplified_output(&mut self, ctx: &mut Ctx, caps: u64, program: &[u8]) -> u32 {
        self.with_status_flags(ctx, |c, x| c.toggle_simplified_output_inner(x, caps, program))
    }

    fn toggle_simplified_output_inner(&mut self, ctx: &mut Ctx, caps: u64, program: &[u8]) -> u32 {
        let flags = self.update_inner(ctx, caps, program);
        if ctx.gate.passthrough() {
            return flags;
        }
        // SEC-02: roll back any prior failed slot-4 write before flipping so a second click retries `1` instead of writing `0`.
        self.reconcile_simplified_writer();
        if !self.writer.ensure_started() {
            return flags;
        }
        let next = !self.simplified_output;
        let (lock, cv) = &*self.writer.shared;
        {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.pending[SLOT_SIMPLIFIED] = Some(u32::from(next));
            g.failed_slots[SLOT_SIMPLIFIED] = false;
        }
        cv.notify_one();
        self.simplified_output = next;
        self.simplified_settle_until_ms = Some(self.now().saturating_add(SETTINGS_SETTLE_MS));
        flags | SIMPLIFIED
    }

    fn toggle_full_width_inner(&mut self, ctx: &mut Ctx, caps: u64, program: &[u8]) -> u32 {
        let mut flags = self.update(ctx, caps, program);
        if ctx.gate.passthrough()
            || self.blocked()
            || !self.full_width_enabled()
            || ctx.composing
            || ctx.window_open
            || ctx.poller.in_pending_key()
            || self.key_in_flight()
        {
            return flags;
        }
        let hard = self.now() + KEY_MS;
        for again in [false, true] {
            if !self.ensure(hard, &mut flags) {
                break;
            }
            if !self.full_width_enabled() {
                break;
            }
            self.sync_app(ctx.id, program, hard);
            let target = !self.full_width(ctx);
            let Some((conn, mut port)) = self.port(hard) else {
                if again {
                    break;
                }
                continue;
            };
            match client::set_full_width_conn(&mut conn.core, &mut port, ctx.id, target) {
                Ok((o, keep)) => {
                    if !keep {
                        self.disconnect();
                    } else {
                        self.sync_conn_config();
                        if self.ensure_config_gen_synced(o.config_gen) {
                            self.apply_authoritative_full_width(ctx, o.full_width);
                        }
                    }
                    break;
                }
                Err(step) => {
                    if !again && matches!(step, Step::Write(_)) {
                        self.disconnect();
                        continue;
                    }
                    match step {
                        Step::Behind => {}
                        Step::Write(e) | Step::Read { code: e, .. } => port.on_failed(e),
                        Step::Answer(m) => port.on_refused(&m),
                    }
                    self.disconnect();
                    break;
                }
            }
        }
        flags
    }

    /// One fcitx5 key event (`sym` keysym, `code` X keycode = evdev + 8, `states` fcitx5 `KeyStates`).
    #[allow(clippy::too_many_arguments)]
    pub fn key(&mut self, ctx: &mut Ctx, sym: u32, code: u32, states: u32, release: bool, caps: u64, program: &[u8]) -> (u32, Option<Out>) {
        self.key_at(ctx, sym, code, states, release, 0, caps, program)
    }

    /// `key`, with what fcitx5 says about when it happened (milliseconds; 0: the frontend does not say).
    #[allow(clippy::too_many_arguments)]
    pub fn key_at(&mut self, ctx: &mut Ctx, sym: u32, code: u32, states: u32, release: bool, time: u32, caps: u64, program: &[u8]) -> (u32, Option<Out>) {
        self.with_status_flags_out(ctx, |c, x| c.key_inner(x, sym, code, states, release, time, caps, program))
    }

    #[allow(clippy::too_many_arguments)]
    fn key_inner(&mut self, ctx: &mut Ctx, sym: u32, code: u32, states: u32, release: bool, time: u32, caps: u64, program: &[u8]) -> (u32, Option<Out>) {
        let at = When { told: time, seen: self.now() };
        // The gate is sampled on every key, never cached.
        let flags = self.update(ctx, caps, program);
        if ctx.gate.passthrough() {
            ctx.simplified_hotkey_held = false;
            self.shift.interrupt();
            return (flags, None);
        }
        if sym == XK_SHIFT_L || sym == XK_SHIFT_R {
            if !release {
                ctx.simplified_hotkey_held = false;
            }
            let (f, o) = self.shift_key(ctx, sym == XK_SHIFT_R, states, release);
            return (flags | f, o);
        }
        if release {
            ctx.marks.release(sym, at);
            if keys::is_simplified_hotkey_release_key(sym) {
                ctx.simplified_hotkey_held = false;
            }
            return (flags, None);
        }
        self.shift.interrupt();
        if ctx.marks.press(sym, ibus_state(states, false), states & ks::REPEAT != 0, at) {
            // Enter was pressed on a mark and is still down: its repeats are not to send the text.
            return (flags | EAT, None);
        }
        let (flags, out) = self.key_press(ctx, sym, code, states, flags, caps, program);
        // The screen says that this Enter adds the word. When the engine is gone the text is sent all the same (`END`), but the Enter is not the app's.
        (if ctx.marks.dealt(sym) { flags | EAT } else { flags }, out)
    }

    /// A key that went down, past the gate, the Shifts and the Enter that is held on a mark.
    #[allow(clippy::too_many_arguments)]
    fn key_press(&mut self, ctx: &mut Ctx, sym: u32, code: u32, states: u32, mut flags: u32, caps: u64, program: &[u8]) -> (u32, Option<Out>) {
        let repeats = states & ks::REPEAT != 0;
        let ibus_st = ibus_state(states, false);
        if keys::is_simplified_hotkey(sym, ibus_st) {
            if !ctx.simplified_hotkey_held && !repeats {
                ctx.simplified_hotkey_held = true;
                flags |= self.toggle_simplified_output_inner(ctx, caps, program);
            }
            return (flags | EAT, None);
        }
        ctx.simplified_hotkey_held = false;
        let extra_mods = keys::IBUS_MOD4_MASK
            | keys::IBUS_MOD5_MASK
            | keys::IBUS_SUPER_MASK
            | keys::IBUS_HYPER_MASK
            | keys::IBUS_META_MASK;
        if keys::is_ctrl_or_alt_keysym(sym) && (ibus_st & extra_mods) == 0 {
            return (flags, None);
        }
        if ctx.ascii && !ctx.composing {
            // SEC-2 & SEC-4: gate synthetic injection on `!self.blocked() && !pending_key`, and
            // unconditionally reset `last_char_kind = Unknown` whenever disabled/blocked/excluded/pending.
            let pending = ctx.poller.in_pending_key()
                || self.key_in_flight();
            if self.blocked()
                || pending
                || !self.config.cjk_spacing
                || ctx.gate.blocks_cjk_spacing()
                || ctx.excluded_commit
                || ctx.excluded_ascii
            {
                ctx.last_char_kind = LastCharKind::Unknown;
                return (flags, None);
            }
            if ctx.last_char_kind == LastCharKind::Han {
                if let Some(ch) = cjk_spacing::strict_ascii_alnum(sym, ibus_st) {
                    let commit = cjk_spacing::spaced_ascii_utf16(ch, false, &mut ctx.last_char_kind);
                    return (flags | EAT | APPLY, Some(synthetic_commit_out(self.last_config_gen, commit)));
                }
            }
            ctx.last_char_kind = cjk_spacing::passthrough_next_kind(sym, ibus_st);
            return (flags, None);
        }
        let Some(mut k) = keys::map_key(sym, code.saturating_sub(8), ibus_st, ctx.window_open) else {
            ctx.last_char_kind = LastCharKind::Unknown;
            return (flags, None);
        };
        if clipboard_key(ctx, &k) {
            ctx.last_char_kind = LastCharKind::Unknown;
            return (flags, None);
        }
        if self.blocked() {
            ctx.last_char_kind = LastCharKind::Unknown;
            return (flags, None);
        }
        let now = self.now();
        let hard = now + KEY_MS;
        let mut owed: Option<Out> = None;
        // The composition or the window is not as it was when `k` was worked out.
        let mut changed = false;
        match self.inflight_owner() {
            None => {}
            Some(owner) if owner != ctx.id => {
                // Another context's keys: their answers must not be read here, and this key may not wait for them. That context ends its composition
                // at its next event (`stale_comp`).
                self.disconnect();
            }
            Some(_) => {
                // docs/spec/linux.md §7.4: take what has arrived; with nothing left in flight the key goes the ordinary way, else it goes behind the others or,
                // when it may not, is eaten. It never waits.
                let (state, f, out) = self.reap_owed(ctx);
                flags |= f;
                owed = out;
                match state {
                    ReapState::Drained => {}
                    ReapState::StillPending => {
                        if self.pipeline(ctx, sym, code, states) == Pipelined::Failed {
                            self.disconnect();
                            flags &= !(APPLY | POLL);
                            if ctx.composing {
                                flags |= END;
                            } else if owed.is_none() {
                                flags |= CLEAR;
                            }
                            ctx.end();
                        }
                        return finish(flags | EAT, owed);
                    }
                    ReapState::Failed => return (flags | EAT, owed),
                }
                changed = true;
            }
        }
        // Sync connection config first (e.g. expired settle window + external 2 -> 1 may disconnect here)
        // so any resulting disconnect is caught by the composition-end check below before reconnecting.
        self.sync_conn_config();
        // If an out-of-band disconnect (or `reap_owed` with `close == true`) dropped the socket while this context
        // was composing, end the stale composition before reconnecting. When an unrendered `owed` answer is present,
        // fold its preedit into `owed.commit` instead of emitting `END` alongside `Some(Out)` (preserving `finish()`'s
        // invariant so the panel's stale preedit is never double-committed and `owed.preedit` is never dropped).
        if self.stale_comp(ctx) {
            ctx.end();
            if let Some(prev) = owed.as_mut() {
                end_with(prev);
                flags &= !POLL;
            } else {
                flags |= END;
            }
            changed = true;
        }
        if changed {
            let mapped = keys::map_key(sym, code.saturating_sub(8), ibus_st, ctx.window_open);
            let Some(now_means) = mapped.filter(|k| (!ctx.ascii || ctx.composing) && !clipboard_key(ctx, k)) else {
                // The app's: it comes after what was typed before it, for nothing is in flight any more.
                ctx.last_char_kind = LastCharKind::Unknown;
                return finish(flags, owed);
            };
            k = now_means;
        }
        if !self.ensure(hard, &mut flags) {
            if ctx.composing {
                ctx.end();
                flags |= END;
            } else {
                ctx.last_char_kind = LastCharKind::Unknown;
            }
            return finish(flags, owed);
        }
        let is_shift_space = k.kind == KIND_SPACE && k.modifiers == keys::MOD_SHIFT;
        let (allow_learning, _) = ctx.gate.sample();
        let composing = ctx.composing;
        let meta = PendingKeyMeta { vk: sym, mods: states, composing_before: composing, is_shift_space, t_start_us: 0 };
        ctx.marks.sent();
        let mut reply = Reply::Pass;
        for again in [false, true] {
            if !self.ensure(hard, &mut flags) {
                break;
            }
            // Every connection, including one made again inside this key, hears the context's app before its key (§7.6).
            self.sync_app(ctx.id, program, hard);
            let Some((conn, mut port)) = self.port(hard) else {
                // The SetApp write failed: the same rule as the key's own failed write (never again while composing).
                if composing || again {
                    break;
                }
                continue;
            };
            let (attempt, close) = client::key_attempt_conn(&mut conn.core, &mut port, ctx.id, k, composing, allow_learning, &[], &meta, again);
            if close {
                self.disconnect();
            }
            match attempt {
                KeyAttempt::Done(r) => {
                    reply = r;
                    break;
                }
                KeyAttempt::RetryReconnect => continue,
            }
        }
        ctx.poller.key();
        match reply {
            Reply::Out(mut o) => {
                let config_synced = if self.connected() {
                    self.sync_conn_config();
                    let synced = self.ensure_config_gen_synced(o.config_gen);
                    if synced {
                        self.apply_authoritative_full_width(ctx, o.full_width);
                    }
                    synced
                } else {
                    self.config_gen_matches(o.config_gen)
                };
                let spacing_on = self.config.cjk_spacing;
                if o.took_over && owed.is_some() {
                    ctx.last_char_kind = LastCharKind::Unknown;
                }
                let blocked_before_end = apply_cjk_commit(ctx, spacing_on, config_synced, &mut o);
                apply_browser_first_syllable(&self.config, ctx.is_browser, config_synced, &mut o);
                flags |= self.take_out(ctx, &o);
                if o.handled {
                    flags |= EAT;
                } else if !spacing_on
                    || blocked_before_end
                    || ctx.excluded_ascii
                    || o.core_error
                    || !o.preedit.is_empty()
                    || o.candidate_selected >= 0
                {
                    // SEC-2: Rule 21 fail-closed guard reusing `blocked_before_end` sampled before `composition_ended()`.
                    ctx.last_char_kind = LastCharKind::Unknown;
                } else if ctx.last_char_kind == LastCharKind::Han {
                    if let Some(ch) = cjk_spacing::strict_ascii_alnum(sym, ibus_st) {
                        let extra = cjk_spacing::spaced_ascii_utf16(ch, false, &mut ctx.last_char_kind);
                        o.commit.extend_from_slice(&extra);
                        flags |= EAT | APPLY;
                    } else {
                        ctx.last_char_kind = cjk_spacing::passthrough_next_kind(sym, ibus_st);
                    }
                } else {
                    ctx.last_char_kind = cjk_spacing::passthrough_next_kind(sym, ibus_st);
                }
                // The owed keys committed first (already spaced in `reap_owed`).
                (flags, Some(then(owed, o)))
            }
            Reply::Pending => {
                ctx.poller.enter_pending_key(self.now());
                ctx.comp_conn_gen = self.conn_gen;
                finish(flags | EAT | POLL, owed)
            }
            Reply::Pass => {
                if composing {
                    ctx.end();
                    flags |= END;
                } else {
                    ctx.last_char_kind = LastCharKind::Unknown;
                }
                finish(flags, owed)
            }
        }
    }

    /// Sends the key behind the ones in flight, without waiting. `Refused`: it may not go there, and is eaten.
    fn pipeline(&mut self, ctx: &mut Ctx, sym: u32, code: u32, states: u32) -> Pipelined {
        let now = self.now();
        let (allow_learning, _) = ctx.gate.sample();
        let Some((conn, mut port)) = self.port(now + SHORT_MS) else { return Pipelined::Refused };
        let Some(k) = keys::map_key(sym, code.saturating_sub(8), ibus_state(states, false), ctx.window_open) else { return Pipelined::Refused };
        if !may_pipeline(ctx, conn.core.config.layout, (conn.core.letters_pick, conn.core.marked), sym, states, &k) {
            return Pipelined::Refused;
        }
        let meta = PendingKeyMeta { vk: sym, mods: states, composing_before: true, is_shift_space: false, t_start_us: 0 };
        // The app was named before the first of these keys.
        let (sent, _) = client::key_pipeline_conn(&mut conn.core, &mut port, ctx.id, k, &meta, allow_learning, true);
        if sent == Pipelined::Queued {
            ctx.poller.extend_pending_key(now);
        }
        sent
    }

    /// A mouse click on candidate `index`. Never connects: with no connection the click does nothing.
    pub fn pick(&mut self, ctx: &mut Ctx, index: u32, caps: u64, program: &[u8]) -> (u32, Option<Out>) {
        self.with_status_flags_out(ctx, |c, x| c.pick_inner(x, index, caps, program))
    }

    fn pick_inner(&mut self, ctx: &mut Ctx, index: u32, caps: u64, program: &[u8]) -> (u32, Option<Out>) {
        let mut flags = self.update(ctx, caps, program);
        if ctx.gate.passthrough() || self.blocked() {
            return (flags, None);
        }
        if self.stale_comp(ctx) {
            ctx.end();
            return (flags | END, None);
        }
        if !self.connected() {
            return (flags, None);
        }
        if self.key_in_flight() {
            return (flags, None);
        }
        // The gate, updated above from this call's capability flags, sampled with the click (§2.2 item 5): a composition that
        // was private at any point, or a field that is private now, picks without learning. The engine also ANDs it with the
        // composition's own flag.
        let (allow_learning, _) = ctx.gate.sample();
        let hard = self.now() + KEY_MS;
        ctx.poller.key();
        let Some((conn, mut port)) = self.port(hard) else { return (flags, None) };
        match conn.core.call_msg(&mut port, ClientMsg::Pick { ctx: ctx.id, index, allow_learning }) {
            Ok((mut o, keep)) => {
                let config_synced = if !keep {
                    self.disconnect();
                    self.config_gen_matches(o.config_gen)
                } else {
                    self.sync_conn_config();
                    let synced = self.ensure_config_gen_synced(o.config_gen);
                    if synced {
                        self.apply_authoritative_full_width(ctx, o.full_width);
                    }
                    synced
                };
                let _ = apply_cjk_commit(ctx, self.config.cjk_spacing, config_synced, &mut o);
                apply_browser_first_syllable(&self.config, ctx.is_browser, config_synced, &mut o);
                flags |= self.take_out(ctx, &o);
                (flags, Some(o))
            }
            Err(step) => {
                match step {
                    Step::Behind => {}
                    Step::Write(e) | Step::Read { code: e, .. } => port.on_failed(e),
                    Step::Answer(m) => port.on_refused(&m),
                }
                self.disconnect();
                if ctx.composing {
                    ctx.end();
                    flags |= END;
                }
                (flags, None)
            }
        }
    }

    /// The poll timer of a context: a rerank / prediction poll (40 ms), or the owed key's answer.
    pub fn tick(&mut self, ctx: &mut Ctx) -> (u32, Option<Out>) {
        self.with_status_flags_out(ctx, |c, x| c.tick_inner(x))
    }

    fn tick_inner(&mut self, ctx: &mut Ctx) -> (u32, Option<Out>) {
        let now = self.now();
        let comp = ctx.composing.then_some(ctx.id as usize);
        let Some(req) = ctx.poller.tick(now, comp, ctx.window_open) else {
            return (if ctx.poller.armed() { POLL } else { PASS }, None);
        };
        if req.kind != TickKind::Poll {
            if !ctx.poller.begin_pending_key_session(&req) {
                return (if ctx.poller.armed() { POLL } else { PASS }, None);
            }
            let (_, flags, out) = self.reap_owed(ctx);
            return (flags, out);
        }
        if self.stale_comp(ctx) {
            ctx.end();
            return (END, None);
        }
        if self.key_in_flight() {
            // Another context's keys: nothing is asked behind them. The next tick tries again.
            ctx.poller.refused();
            return (POLL, None);
        }
        let hard = now + SHORT_MS;
        let base = self.base;
        let Some(conn) = self.conn.as_mut() else {
            ctx.poller.ended();
            return (PASS, None);
        };
        let fd = conn.fd.as_raw_fd();
        let mut p = PollPort { core: &mut conn.core, sock: Port { fd, base, hard_ms: hard, br: &mut self.br, fds: None }, ctx: ctx.id, comp, out: None, gave_up: false };
        ctx.poller.session(req, &mut p);
        let (mut out, gave_up) = (p.out.take(), p.gave_up);
        if gave_up {
            self.disconnect();
            ctx.end();
            return (END, None);
        }
        self.sync_conn_config();
        let mut flags = if ctx.poller.armed() { POLL } else { PASS };
        if let Some(o) = out.as_mut() {
            let config_synced = self.ensure_config_gen_synced(o.config_gen);
            if config_synced {
                self.apply_authoritative_full_width(ctx, o.full_width);
            }
            let _ = apply_cjk_commit(ctx, self.config.cjk_spacing, config_synced, o);
            apply_browser_first_syllable(&self.config, ctx.is_browser, config_synced, o);
            ctx.note_out(o);
            flags |= APPLY;
        }
        (flags, out)
    }

    /// Takes every answer that has arrived for the keys in flight of this context, in order and as one `Out`. With none there it does not wait;
    /// behind one that is there (it may be owed from before) it waits 50 ms at most. After [`SHORT_MS`] it leaves the rest to the next call, so that an engine that sends them drop by drop cannot hold fcitx5 up.
    fn reap_owed(&mut self, ctx: &mut Ctx) -> (ReapState, u32, Option<Out>) {
        let mut taken: Option<Out> = None;
        let until = self.now() + SHORT_MS;
        loop {
            if self.inflight_owner() != Some(ctx.id) {
                // Given up with the connection, or another context's now, whose answers are not to be read or counted here.
                ctx.poller.clear_pending_key();
                let stale = self.stale_comp(ctx);
                if stale {
                    ctx.end();
                }
                let (flags, out) = finish(if stale { END } else { PASS }, taken);
                return (ReapState::Drained, flags, out);
            }
            let hard = self.now() + 50;
            let Some((conn, mut port)) = self.port(hard) else { continue };
            let (res, close) = client::reap_pending_key_conn(&mut conn.core, &mut port, None);
            let last = conn.core.inflight.is_empty();
            if close {
                self.disconnect();
            }
            match res {
                ReapResult::Out(mut o, meta) => {
                    self.take_late(ctx, &mut o, &meta, taken.is_some(), last);
                    let o = then(taken.take(), o);
                    if last {
                        ctx.poller.clear_pending_key();
                        let flags = self.take_out(ctx, &o);
                        return (ReapState::Drained, flags, Some(o));
                    }
                    ctx.note_out(&o);
                    ctx.comp_conn_gen = self.conn_gen;
                    taken = Some(o);
                    if self.now() >= until {
                        return (ReapState::StillPending, POLL | APPLY, taken);
                    }
                }
                ReapResult::StillPending => {
                    let flags = if taken.is_some() { POLL | APPLY } else { POLL };
                    return (ReapState::StillPending, flags, taken);
                }
                ReapResult::NoPending => {}
                ReapResult::Failed { .. } => {
                    let was = ctx.composing;
                    ctx.end();
                    // The answers that came before are not lost with the rest.
                    let (flags, out) = finish(if was { END } else { CLEAR }, taken);
                    return (ReapState::Failed, flags, out);
                }
            }
        }
    }

    /// One late answer, before it is shown: the settings it was made under, the spaces between Han and ASCII, the character the core left to the app.
    /// `behind`: it is taken together with one in front of it. `last`: none is behind it.
    fn take_late(&mut self, ctx: &mut Ctx, o: &mut Out, meta: &PendingKeyMeta, behind: bool, last: bool) {
        if o.took_over && behind {
            // What the one in front composed goes in between (`then`), so the character before this answer is not the one that was sent last. (By itself the
            // answer to the first key after a change of owner says `took_over` too.)
            ctx.last_char_kind = LastCharKind::Unknown;
        }
        let config_synced = if !self.connected() {
            self.config_gen_matches(o.config_gen)
        } else {
            self.sync_conn_config();
            // With keys behind it the settings are not asked for yet, so an answer made under newer ones is no reason to disconnect.
            let synced = if last { self.ensure_config_gen_synced(o.config_gen) } else { self.config_gen_matches(o.config_gen) };
            if synced {
                self.apply_authoritative_full_width(ctx, o.full_width);
            }
            synced
        };
        let spacing_on = self.config.cjk_spacing;
        let blocked = apply_cjk_commit(ctx, spacing_on, config_synced, o);
        if let Some(c) = left_to_the_app(o, meta.vk, meta.mods) {
            let ibus = ibus_state(meta.mods, false);
            let spaced = spacing_on && !blocked && !ctx.excluded_ascii;
            let mut text = match cjk_spacing::strict_ascii_alnum(meta.vk, ibus).filter(|_| spaced && ctx.last_char_kind == LastCharKind::Han) {
                Some(ch) => cjk_spacing::spaced_ascii_utf16(ch, false, &mut ctx.last_char_kind),
                None => {
                    ctx.last_char_kind = if spaced { cjk_spacing::passthrough_next_kind(meta.vk, ibus) } else { LastCharKind::Unknown };
                    vec![c as u16]
                }
            };
            append(&mut o.commit, &mut text);
        } else if !o.handled {
            ctx.last_char_kind = LastCharKind::Unknown;
        }
        apply_browser_first_syllable(&self.config, ctx.is_browser, config_synced, o);
    }

    /// A Shift key event: only a clean lone tap of the right Shift toggles 中／英 (`ShiftToggle` on, `ShiftSide` both or right;
    /// fcitx5 keeps the left Shift for its own). Shift itself always goes on to fcitx5.
    fn shift_key(&mut self, ctx: &mut Ctx, right: bool, states: u32, release: bool) -> (u32, Option<Out>) {
        self.with_status_flags_out(ctx, |c, x| c.shift_key_inner(x, right, states, release))
    }

    fn shift_key_inner(&mut self, ctx: &mut Ctx, right: bool, states: u32, release: bool) -> (u32, Option<Out>) {
        let side = if right { ShiftSide::Right } else { ShiftSide::Left };
        let now = self.now();
        let others = ks::CTRL | ks::ALT | ks::SUPER | ks::SUPER2 | ks::HYPER | ks::HYPER2 | ks::META | ks::MOD5;
        let env = |down: (bool, bool)| ShiftEnv {
            other_mods: states & others != 0,
            caps_lock: states & ks::CAPS != 0,
            // Linux keeps rejecting every tap while Caps Lock is on (the Windows-only system setting is WIN-CAPS-SHIFT-1).
            shift_unlocks_caps: true,
            mouse_down: states & ks::MOUSE != 0,
            left_down: down.0,
            right_down: down.1,
        };
        if !release {
            self.shift.on_shift_down(side, states & ks::REPEAT != 0, env(self.shift_down), now);
            if right {
                self.shift_down.1 = true;
            } else {
                self.shift_down.0 = true;
            }
            return (PASS, None);
        }
        if right {
            self.shift_down.1 = false;
        } else {
            self.shift_down.0 = false;
        }
        let tapped = self.shift.on_shift_up(side, env(self.shift_down), now);
        let cfg = self.conn.as_ref().map_or(self.config, |c| c.core.config);
        if tapped != Some(ShiftSide::Right) || !cfg.shift_toggle || !shift_tap::side_allowed(cfg.shift_side, ShiftSide::Right) {
            return (PASS, None);
        }
        // As `pick` and the full-width toggle (and the Shift of the Windows DLL): nothing is asked while a key's answer is still owed. That
        // answer would come first, read as malformed, and close the connection with the key and the composition.
        if self.key_in_flight() {
            return (PASS, None);
        }
        ctx.ascii = !ctx.ascii;
        if self.stale_comp(ctx) {
            ctx.end();
            return (MODE | END, None);
        }
        if self.blocked() {
            ctx.last_char_kind = LastCharKind::Unknown;
            return (MODE, None);
        }
        if !ctx.composing {
            return (MODE, None);
        }
        // `key` updated the gate from this event's capability flags before calling here; sampled now, with the toggle.
        let (allow_learning, _) = ctx.gate.sample();
        let hard = now + KEY_MS;
        let Some((conn, mut port)) = self.port(hard) else {
            ctx.end();
            return (MODE | END, None);
        };
        match conn.core.call_msg(&mut port, ClientMsg::SetAscii { ctx: ctx.id, on: ctx.ascii, allow_learning }) {
            Ok((mut o, keep)) => {
                let config_synced = if !keep {
                    self.disconnect();
                    self.config_gen_matches(o.config_gen)
                } else {
                    self.sync_conn_config();
                    let synced = self.ensure_config_gen_synced(o.config_gen);
                    if synced {
                        self.apply_authoritative_full_width(ctx, o.full_width);
                    }
                    synced
                };
                let _ = apply_cjk_commit(ctx, self.config.cjk_spacing, config_synced, &mut o);
                apply_browser_first_syllable(&self.config, ctx.is_browser, config_synced, &mut o);
                let f = self.take_out(ctx, &o);
                (MODE | f, Some(o))
            }
            Err(step) => {
                match step {
                    Step::Behind => {}
                    Step::Write(e) | Step::Read { code: e, .. } => port.on_failed(e),
                    Step::Answer(m) => port.on_refused(&m),
                }
                self.disconnect();
                ctx.end();
                (MODE | END, None)
            }
        }
    }
}

/// The owed key's answer, if any, goes out with this key's flags. `END` never travels with an answer: the owed answer is the
/// engine's later state of the composition, applied before it ends (§7.4), so its preedit is committed after its commit and
/// nothing it drew stays (the C++ side would otherwise commit the preedit shown before the answer and keep its window).
fn finish(flags: u32, owed: Option<Out>) -> (u32, Option<Out>) {
    let Some(mut o) = owed else { return (flags, None) };
    if flags & END == 0 {
        return (flags | APPLY, Some(o));
    }
    end_with(&mut o);
    ((flags & !(END | POLL)) | APPLY, Some(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_are_cleaned_to_one_line_within_the_cap() {
        assert_eq!(String::from_utf16(&sanitize_app_id(b"org.telegram.desktop")).unwrap(), "org.telegram.desktop");
        assert_eq!(String::from_utf16(&sanitize_app_id(b"a\nb\tc\x00d\x7f")).unwrap(), "abcd");
        assert_eq!(String::from_utf16(&sanitize_app_id("a\u{2028}b\u{2029}c\u{85}".as_bytes())).unwrap(), "abc");
        assert_eq!(String::from_utf16(&sanitize_app_id(b"ok\xffok")).unwrap(), "ok\u{fffd}ok");
        let long = "字".repeat(300);
        assert_eq!(sanitize_app_id(long.as_bytes()).len(), proto::APP_ID_MAX_UTF16);
        // A pair is never cut in half.
        let pairs = format!("a{}", "😀".repeat(200));
        let s = sanitize_app_id(pairs.as_bytes());
        assert_eq!(s.len(), proto::APP_ID_MAX_UTF16 - 1);
        assert!(proto::line_text_ok(&s));
        assert!(sanitize_app_id(b"").is_empty());
    }

    #[test]
    fn capability_flags_and_program_give_the_gate_level() {
        assert_eq!(gate_bits(0, b"kate"), (0, 0));
        assert_eq!(gate_bits(CAP_PASSWORD, b"kate"), (privacy::PURPOSE_PASSWORD, 0));
        assert_eq!(gate_bits(CAP_SENSITIVE, b"kate"), (0, privacy::HINT_PRIVATE));
        assert_eq!(gate_bits(CAP_SENSITIVE | CAP_PASSWORD, b"kate"), (privacy::PURPOSE_PASSWORD, 0));
        assert_eq!(gate_bits(0, b"org.keepassxc.KeePassXC"), (privacy::PURPOSE_PASSWORD, 0));
        assert_eq!(gate_bits(1 << 37, b""), (0, 0));
    }

    #[test]
    fn every_spelling_of_a_password_manager_is_a_password_field() {
        for pm in privacy::PASSWORD_MANAGERS {
            for name in [pm.to_string(), pm.to_ascii_uppercase()] {
                for suffix in ["", ".desktop", ".DESKTOP"] {
                    for dir in ["", "/usr/bin/", "/usr/share/applications/", "./", "C:\\Apps\\"] {
                        let program = format!("{dir}{name}{suffix}");
                        for caps in [0, CAP_SENSITIVE] {
                            assert_eq!(gate_bits(caps, program.as_bytes()), (privacy::PURPOSE_PASSWORD, 0), "{program}");
                        }
                    }
                }
            }
        }
        // Mixed case, as in the app IDs themselves.
        for program in ["org.keepassxc.KeePassXC.desktop", "com.onepassword.OnePassword.desktop", "/opt/1Password/1password", "me.proton.Pass.desktop"] {
            assert_eq!(gate_bits(0, program.as_bytes()), (privacy::PURPOSE_PASSWORD, 0), "{program}");
        }
        // A listed name must be the whole name, and a manager's folder does not make another program one.
        for program in ["keepass.desktop", "keepassxc-proxy", "org.telegram.desktop", "/opt/keepassxc/kate", "文字編輯器.desktop"] {
            assert_eq!(gate_bits(0, program.as_bytes()), (0, 0), "{program}");
        }
    }

    #[test]
    fn a_malformed_program_name_never_learns() {
        for program in [b"keepassxc\xff".as_slice(), b"\xff\xfe", b"keepassxc\n", b"keepassxc\0", "keepassxc\u{2028}".as_bytes(), b"/usr/bin/", b".desktop"] {
            assert_eq!(gate_bits(0, program), (0, privacy::HINT_PRIVATE), "{program:?}");
            assert_eq!(gate_bits(CAP_PASSWORD, program), (privacy::PURPOSE_PASSWORD, 0), "{program:?}");
        }
    }

    /// SplitMix64: the same numbers on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn random_program_names_never_panic_and_clean_names_stay_clean() {
        const SEED: u64 = 0xA991D;
        const PARTS: [&[u8]; 10] =
            [b"firefox", b".desktop", b".DESKTOP", b"/", "字".as_bytes(), "😀".as_bytes(), b"\xFF", b"\n", "\u{2029}".as_bytes(), b"keepassxc"];
        let mut rng = Rng(SEED);
        let (mut browsers, mut managers, mut unknown, mut cut) = (0, 0, 0, 0);
        for round in 0..50_000 {
            let mut raw: Vec<u8> = (0..rng.below(4)).flat_map(|_| PARTS[rng.below(PARTS.len())].to_vec()).collect();
            if rng.below(4) == 0 {
                raw.extend((0..rng.below(12)).map(|_| rng.next() as u8));
            }
            if rng.below(50) == 0 {
                raw = raw.repeat(100);
            }
            let at = || format!("seed {SEED:#x} round {round} name {raw:02x?}");
            let app = sanitize_app_id(&raw);
            assert!(proto::line_text_ok(&app) && app.len() <= proto::APP_ID_MAX_UTF16, "{}", at());
            assert!(sanitize_app_id(String::from_utf16(&app).unwrap().as_bytes()) == app, "{}", at());
            cut += usize::from(app.len() + 1 >= proto::APP_ID_MAX_UTF16);
            let bits = gate_bits(0, &raw);
            // The two gates read a name the same way: whatever this one holds back gets no space added either.
            assert!(bits == (0, 0) || cjk_spacing::is_excluded_commit_program(&raw), "{}", at());
            browsers += usize::from(is_browser_program(&raw));
            managers += usize::from(bits == (privacy::PURPOSE_PASSWORD, 0));
            unknown += usize::from(bits == (0, privacy::HINT_PRIVATE));
        }
        assert!(browsers > 1_000 && managers > 1_000 && unknown > 5_000 && cut > 100, "{browsers} {managers} {unknown} {cut}");
    }

    #[test]
    fn fcitx_states_map_to_the_ibus_bits() {
        assert_eq!(ibus_state(ks::SHIFT | ks::CTRL | ks::CAPS, false), keys::IBUS_SHIFT_MASK | keys::IBUS_CONTROL_MASK | keys::IBUS_LOCK_MASK);
        assert_eq!(ibus_state(ks::ALT, false), keys::IBUS_MOD1_MASK);
        assert_eq!(ibus_state(ks::SUPER, false), keys::IBUS_SUPER_MASK);
        assert_eq!(ibus_state(ks::SUPER2 | ks::META | ks::HYPER, true), keys::IBUS_SUPER_MASK | keys::IBUS_META_MASK | keys::IBUS_HYPER_MASK | keys::IBUS_RELEASE_MASK);
        assert_eq!(ibus_state(ks::MOD5, false), keys::IBUS_MOD5_MASK);
        // NumLock (Mod2) and Repeat change nothing.
        assert_eq!(ibus_state((1 << 4) | ks::REPEAT, false), 0);
        // h on the X keycode of KEY_H (35 + 8).
        let k = keys::map_key(u32::from('h'), 43 - 8, ibus_state(0, false), false).unwrap();
        assert_eq!((k.kind, k.ch), (keys::KIND_CHAR, u32::from('h')));
    }

    #[test]
    fn the_server_must_be_this_uid() {
        assert!(server_uid_ok(Some(1000), 1000));
        assert!(!server_uid_ok(Some(0), 1000));
        assert!(!server_uid_ok(Some(1001), 1000));
        assert!(!server_uid_ok(None, 1000));
    }

    #[test]
    fn engine_environment_is_the_short_list() {
        for n in ["HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "LANG", "LC_ALL", "LC_CTYPE"] {
            assert!(sys::engine_env_allowed(n.as_bytes(), false), "{n}");
        }
        for n in ["PATH", "LD_PRELOAD", "LD_LIBRARY_PATH", "XDG_CURRENT_DESKTOP", "LC_", "BOPOMOLA_DATA", "DBUS_SESSION_BUS_ADDRESS", "IBUS_ADDRESS"] {
            assert!(!sys::engine_env_allowed(n.as_bytes(), false), "{n}");
        }
        assert!(sys::engine_env_allowed(b"BOPOMOLA_DATA", true));
    }

    #[test]
    fn client_starts_with_shift_toggle_off_for_linux() {
        let mut c = Client::new(None, PathBuf::from("/nonexistent"), false);
        assert!(!c.config.shift_toggle);
        let mut x = c.new_ctx();
        let (f_down, _) = c.key(&mut x, XK_SHIFT_R, 54 + 8, 0, false, 0, b"kate");
        let (f_up, _) = c.key(&mut x, XK_SHIFT_R, 54 + 8, 0, true, 0, b"kate");
        assert_eq!(f_down, PASS);
        assert_eq!(f_up, PASS);
        assert!(!x.ascii);
    }

    fn temp_xdg(tag: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("bpm-fcitx-cfg-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn client_with_xdg(xdg: &PathBuf) -> Client {
        let mut w = SettingsWriter::new();
        w.xdg_override = Some(xdg.clone());
        Client::new_inner(None, PathBuf::from("/nonexistent"), false, w)
    }

    fn client_with_sock_and_xdg(sock: &std::path::Path, engine: PathBuf, dev: bool, xdg: &PathBuf) -> Client {
        let mut w = SettingsWriter::new();
        w.xdg_override = Some(xdg.clone());
        Client::new_inner(Some(sock.to_path_buf()), engine, dev, w)
    }

    #[test]
    fn settings_apply_rejects_out_of_range_and_reads_pending_immediately() {
        let xdg = temp_xdg("range");
        let mut c = client_with_xdg(&xdg);
        let def = c.settings_read();
        assert_eq!(def, QuickSettings { key_scheme: 2, prediction: 1, rerank: 1, candidate_vertical: 1 });

        for bad in [
            QuickSettings { key_scheme: 3, ..def },
            QuickSettings { prediction: 2, ..def },
            QuickSettings { rerank: 2, ..def },
            QuickSettings { candidate_vertical: 2, ..def },
        ] {
            assert!(!c.settings_apply_async(def, bad));
        }
        assert!(!xdg.join("bopomola/settings.conf").exists(), "out-of-range values must not create settings.conf");

        // Enqueue a change and immediately read back before worker necessarily flushes: must see new value at once.
        let next = QuickSettings { key_scheme: 1, prediction: 0, rerank: 1, candidate_vertical: 0 };
        assert!(c.settings_apply_async(def, next));
        assert_eq!(c.settings_read(), next);
        drop(c);

        // After Drop::join(), disk holds the exact written values.
        let text = std::fs::read_to_string(xdg.join("bopomola/settings.conf")).unwrap();
        let parsed = sf::parse(&text);
        assert_eq!(QuickSettings::from_settings(&parsed), next);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn settings_read_holds_worker_mutex_against_in_flight_clear_race() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        // Deterministic interleaving proof (LINUX-W2-CLEAR-FCITX §4 item 3):
        // 1) Disk starts at V0 (KeyScheme=0). apply_async enqueues V1 (KeyScheme=1).
        //    Worker moves V1 into `in_flight` and pauses BEFORE disk rename.
        // 2) Main thread calls `settings_read()`, reads stale V0 from disk, and pauses in
        //    `on_after_read_before_overlay` (holding worker Mutex).
        // 3) Hook releases worker to complete disk rename to V1 and reach `lock.lock()` before clearing `in_flight`.
        //    Assert `in_flight_cleared` remains `false` while main holds Mutex.
        // 4) Hook returns; `settings_read()` overlays `in_flight` and must return V1 (never stale V0).
        // 5) After `settings_read()` releases Mutex, worker acquires it and sets `in_flight_cleared = true`.
        let xdg = temp_xdg("race");
        sf::write_with(Some(xdg.as_os_str()), None, sys::euid(), &[(ws::VAL_KEY_SCHEME, 0)]).unwrap();

        let mut c = client_with_xdg(&xdg);
        let (tx_before_write, rx_before_write) = mpsc::channel::<()>();
        let (tx_allow_write, rx_allow_write) = mpsc::channel::<()>();
        let (tx_after_rename, rx_after_rename) = mpsc::channel::<()>();
        let (tx_cleared, rx_cleared) = mpsc::channel::<()>();
        let in_flight_cleared = Arc::new(AtomicBool::new(false));

        let rx_allow_write = Mutex::new(rx_allow_write);
        let tx_before_write = Mutex::new(tx_before_write);
        let tx_after_rename = Mutex::new(tx_after_rename);
        let tx_cleared = Mutex::new(tx_cleared);
        let tx_allow_write = Mutex::new(tx_allow_write);
        let rx_after_rename = Mutex::new(rx_after_rename);

        *c.writer.hooks.on_before_write.lock().unwrap() = Some(Box::new(move || {
            let _ = tx_before_write.lock().unwrap().send(());
            let _ = rx_allow_write.lock().unwrap().recv();
        }));
        *c.writer.hooks.on_after_write_before_clear.lock().unwrap() = Some(Box::new(move || {
            let _ = tx_after_rename.lock().unwrap().send(());
        }));
        let cleared_flag = Arc::clone(&in_flight_cleared);
        *c.writer.hooks.on_in_flight_cleared.lock().unwrap() = Some(Box::new(move || {
            cleared_flag.store(true, Ordering::Release);
            let _ = tx_cleared.lock().unwrap().send(());
        }));
        let cleared_check = Arc::clone(&in_flight_cleared);
        *c.writer.hooks.on_after_read_before_overlay.lock().unwrap() = Some(Box::new(move || {
            // Release worker to finish atomic rename to V1 and attempt to lock Mutex to clear `in_flight`.
            let _ = tx_allow_write.lock().unwrap().send(());
            rx_after_rename.lock().unwrap().recv_timeout(Duration::from_secs(5)).expect("worker finished rename");
            // Give worker time to hit `lock.lock()`; because we hold Mutex, it MUST NOT clear `in_flight` yet.
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !cleared_check.load(Ordering::Acquire),
                "worker cleared in_flight while settings_read was between read_hardened and overlay (missing Mutex)"
            );
        }));

        let v0 = QuickSettings { key_scheme: 0, prediction: 1, rerank: 1, candidate_vertical: 1 };
        let v1 = QuickSettings { key_scheme: 1, ..v0 };
        assert!(c.settings_apply_async(v0, v1));
        rx_before_write.recv_timeout(Duration::from_secs(5)).expect("worker paused before rename");

        // Disk is still V0, in_flight is V1.
        let disk_before = sf::parse(&std::fs::read_to_string(xdg.join("bopomola/settings.conf")).unwrap());
        assert_eq!(disk_before.key_scheme, 0);

        let read_res = c.settings_read();
        assert_eq!(read_res, v1, "settings_read must return V1, never stale V0");

        // Now that settings_read released Mutex, worker must acquire it and finish clearing `in_flight`.
        rx_cleared.recv_timeout(Duration::from_secs(5)).expect("worker cleared in_flight after read released Mutex");
        assert!(in_flight_cleared.load(Ordering::Acquire));

        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn settings_1000_alternating_writes_then_immediate_drop_finishes_cleanly() {
        let xdg = temp_xdg("burst");
        let mut c = client_with_xdg(&xdg);
        let mut prev = c.settings_read();
        let mut final_val = prev;
        for i in 0..1000u32 {
            let next = QuickSettings {
                key_scheme: i % 3,
                prediction: (i / 2) % 2,
                rerank: (i / 3) % 2,
                candidate_vertical: (i / 5) % 2,
            };
            assert!(c.settings_apply_async(prev, next));
            prev = next;
            final_val = next;
        }
        // Immediate drop must join the background worker cleanly and leave final state with zero `.tmp` files.
        drop(c);

        let bdir = xdg.join("bopomola");
        let text = std::fs::read_to_string(bdir.join("settings.conf")).unwrap();
        assert_eq!(QuickSettings::from_settings(&sf::parse(&text)), final_val);
        let tmps: Vec<_> = std::fs::read_dir(&bdir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(tmps.is_empty(), "leftover tmp files: {tmps:?}");
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn settings_write_failure_is_recorded_and_retried_on_same_next() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_xdg("retry");
        let missing = root.join("not-yet-created");
        let mut c = client_with_xdg(&missing);
        let (tx_cleared, rx_cleared) = std::sync::mpsc::channel();
        *c.writer.hooks.on_in_flight_cleared.lock().unwrap() = Some(Box::new(move || {
            let _ = tx_cleared.send(());
        }));

        let prev = c.settings_read();
        let next = QuickSettings { key_scheme: 0, prediction: 0, rerank: 1, candidate_vertical: 0 };
        // First write fails because `missing` does not exist (`WriteError::NoFolder`).
        assert!(c.settings_apply_async(prev, next));
        rx_cleared.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!missing.join("bopomola/settings.conf").exists());

        // Create the config root, then retry with prev == next (as C++ does when `last_sent_` already advanced).
        std::fs::create_dir_all(&missing).unwrap();
        std::fs::set_permissions(&missing, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(c.settings_apply_async(next, next));
        rx_cleared.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(c);

        let text = std::fs::read_to_string(missing.join("bopomola/settings.conf")).unwrap();
        assert_eq!(QuickSettings::from_settings(&sf::parse(&text)), next);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- FullWidth isolated regression tests (LINUX-W2-FCITX-FULLWIDTH §4 item 1) ----

    const SPACE_SYM: u32 = 0x0020;
    const SPACE_CODE: u32 = 57 + 8;
    const H_SYM: u32 = b'h' as u32;
    const H_CODE: u32 = 35 + 8;

    fn read_sock_frame(s: &mut std::os::unix::net::UnixStream) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut h = [0u8; 4];
        s.read_exact(&mut h).ok()?;
        let n = proto::frame_len(h)?;
        let mut f = vec![0u8; n];
        f[..4].copy_from_slice(&h);
        s.read_exact(&mut f[4..]).ok()?;
        Some(f)
    }

    fn send_sock_msg(s: &mut std::os::unix::net::UnixStream, seq: u64, m: &ServerMsg) {
        use std::io::Write;
        s.write_all(&proto::encode_server(seq, m).unwrap()).unwrap();
    }

    fn send_welcome_cfg(s: &mut std::os::unix::net::UnixStream, build_hash: u64, cfg: ClientConfig) {
        let (seq, m) = proto::decode_client(&read_sock_frame(s).unwrap()).unwrap();
        assert!(matches!(m, ClientMsg::Hello { .. }));
        send_sock_msg(s, seq, &ServerMsg::Welcome { build_hash, config: cfg });
    }

    fn cfg_for(config_gen: u64, key_scheme: u8, layout: u8) -> ClientConfig {
        ClientConfig { config_gen, key_scheme, layout, shift_toggle: false, ..ClientConfig::default() }
    }

    fn out_for(config_gen: u64, preedit: &str) -> Out {
        out_for_fw(config_gen, preedit, false)
    }

    fn out_for_fw(config_gen: u64, preedit: &str, full_width: bool) -> Out {
        let preedit: Vec<u16> = preedit.encode_utf16().collect();
        Out {
            config_gen,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width,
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

    fn write_conf_xdg(xdg: &std::path::Path, pairs: &[(&str, u32)]) {
        sf::write_with(Some(xdg.as_os_str()), None, sys::euid(), pairs).unwrap();
    }

    fn wait_writer_clean(c: &Client) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if c.read_disk_settings().1 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("settings writer did not become clean in time");
    }

    #[test]
    fn full_width_gated_by_scheme_1_or_2_and_zhuyin_layouts() {
        use std::os::unix::net::UnixListener;
        // Layout >= 2 hides FullWidth even under KeyScheme 1 or 2.
        for scheme in [1u32, 2u32] {
            for layout in [2u8, 3u8] {
                let xdg = temp_xdg(&format!("fw-lay-{scheme}-{layout}"));
                write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, scheme), (ws::VAL_LAYOUT, u32::from(layout))]);
                let sock = xdg.join("engine.sock");
                let l = UnixListener::bind(&sock).unwrap();
                let server = std::thread::spawn(move || {
                    let (mut s, _) = l.accept().unwrap();
                    send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, layout));
                    while let Some(f) = read_sock_frame(&mut s) {
                        let (seq, m) = proto::decode_client(&f).unwrap();
                        if matches!(m, ClientMsg::Key { .. }) {
                            send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", false)));
                        }
                    }
                });
                let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
                let mut ctx = c.new_ctx();
                assert!(!c.full_width_enabled(), "Layout={layout} must hide FullWidth");
                assert_eq!(c.toggle_full_width(&mut ctx, 0, b"kate"), PASS);
                assert!(!c.connected(), "toggle_full_width must not connect when disabled");
                let (flags, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
                assert_eq!(flags & FULL_WIDTH, 0);
                assert!(!c.full_width(&ctx), "Shift+Space must not flip FullWidth on Layout={layout}");
                drop(c);
                server.join().unwrap();
                std::fs::remove_dir_all(&xdg).unwrap();
            }
        }
        // KeyScheme=0 hides FullWidth even on Layout=0; KeyScheme=1 and KeyScheme=2 enable it on Layout=0/1.
        for (scheme, layout, expected) in [(0u32, 0u32, false), (1, 0, true), (1, 1, true), (2, 0, true), (2, 1, true)] {
            let xdg = temp_xdg(&format!("fw-en-{scheme}-{layout}"));
            write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, scheme), (ws::VAL_LAYOUT, layout)]);
            let c = client_with_xdg(&xdg);
            assert_eq!(c.full_width_enabled(), expected, "scheme={scheme} layout={layout}");
            drop(c);
            std::fs::remove_dir_all(&xdg).unwrap();
        }
    }

    #[test]
    fn settings_apply_0_to_1_follows_engine_welcome_and_authoritative_out() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-0to1");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 0)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            // Engine has not reloaded yet: Welcome reports KeyScheme=0 (config_gen=1).
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 0, 0));
            let mut key_count = 0u32;
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::SetApp { .. } => {}
                    ClientMsg::Key { .. } => {
                        key_count += 1;
                        match key_count {
                            1 => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "測", false))),
                            // Mid-composition Shift+Space while engine still on KeyScheme=0 (gen=1): authoritative false.
                            2 => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "測", false))),
                            // Next key signals engine reload to config_gen=2 (KeyScheme=1).
                            3 => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(2, "測", false))),
                            // Mid-composition Shift+Space under KeyScheme=1: authoritative true.
                            _ => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(2, "測", true))),
                        }
                    }
                    ClientMsg::GetConfig => send_sock_msg(&mut s, seq, &ServerMsg::Config(cfg_for(2, 1, 0))),
                    _ => {}
                }
            }
        });
        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let prev = QuickSettings { key_scheme: 0, prediction: 1, rerank: 1, candidate_vertical: 1 };
        let next = QuickSettings { key_scheme: 1, ..prev };
        assert!(c.settings_apply_async(prev, next));
        wait_writer_clean(&c);

        // First key connects -> Welcome(gen=1, key_scheme=0) disables FullWidth.
        let (f1, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f1 & FULL_WIDTH != 0, "Welcome key_scheme=0 disabled FullWidth");
        assert!(!c.full_width_enabled());

        // Mid-composition Shift+Space while engine still on KeyScheme=0 stays false.
        let (f2, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert_eq!(f2 & FULL_WIDTH, 0);
        assert!(!c.full_width(&ctx));

        // Engine reloads to config_gen=2, key_scheme=1 -> GetConfig sync re-enables FullWidth.
        let (f3, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f3 & FULL_WIDTH != 0, "reload to KeyScheme=1 re-enabled FullWidth");
        assert!(c.full_width_enabled());

        // Mid-composition Shift+Space reads authoritative Out.full_width == true.
        let (f4, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f4 & FULL_WIDTH != 0);
        assert!(c.full_width(&ctx));

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn focus_in_external_key_scheme_cross_0_disconnects_and_resets_full_width() {
        use std::os::unix::net::UnixListener;
        for start_scheme in [1u32, 2u32] {
            let xdg = temp_xdg(&format!("fw-ext-{start_scheme}"));
            write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, start_scheme)]);
            let sock = xdg.join("engine.sock");
            let l = UnixListener::bind(&sock).unwrap();
            let server = std::thread::spawn(move || {
                // Connection 1: Shift+Space sets authoritative full_width = true, then client disconnects on external -> 0.
                let (mut s1, _) = l.accept().unwrap();
                send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
                while let Some(f) = read_sock_frame(&mut s1) {
                    let (seq, m) = proto::decode_client(&f).unwrap();
                    if matches!(m, ClientMsg::Key { .. }) {
                        send_sock_msg(&mut s1, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
                    }
                }
                // Connection 2 (after external bounce back to start_scheme): fresh per-connection server_fw starts false.
                let (mut s2, _) = l.accept().unwrap();
                send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(2, 1, 0));
                let mut server_fw = false;
                while let Some(f) = read_sock_frame(&mut s2) {
                    let (seq, m) = proto::decode_client(&f).unwrap();
                    if matches!(m, ClientMsg::Key { .. }) {
                        server_fw = !server_fw;
                        send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(2, "", server_fw)));
                    }
                }
                server_fw
            });

            let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
            let mut ctx = c.new_ctx();
            let (_, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
            assert!(c.full_width_enabled() && c.full_width(&ctx) && c.connected());

            // External edit start_scheme -> 0, then focus_in past 1s throttle: must disconnect so server drops full_width.
            write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 0)]);
            c.base = Instant::now() - Duration::from_secs(2);
            c.last_scheme_check_ms = 0;
            c.focus_in(&mut ctx, b"kate");
            assert!(!c.full_width_enabled());
            assert!(!c.connected(), "external {start_scheme} -> 0 must disconnect to clear serve.rs full_width");
            assert!(!c.full_width(&ctx));

            // External edit back to start_scheme while disconnected.
            write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, start_scheme)]);
            c.last_scheme_check_ms = 0;
            c.focus_in(&mut ctx, b"kate");
            assert!(c.full_width_enabled());
            assert!(!c.full_width(&ctx));

            // Reconnect on Shift+Space: server_fw flips false -> true and client matches authoritative Out.full_width.
            let (flags, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
            assert!(flags & FULL_WIDTH != 0);
            assert!(c.full_width(&ctx), "client must match fresh server connection after external {start_scheme} -> 0 -> {start_scheme} bounce");

            drop(c);
            let server_fw = server.join().unwrap();
            assert!(server_fw, "fresh server connection must agree with client full_width == true");
            std::fs::remove_dir_all(&xdg).unwrap();
        }
    }

    #[test]
    fn retry_reconnect_shift_space_follows_authoritative_out() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-reconn");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let (gone_tx, gone_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            // Connection 1: Shift+Space turns full_width on, then server closes connection.
            let (mut s1, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let _ = read_sock_frame(&mut s1).unwrap(); // SetApp
            let (seq, _) = proto::decode_client(&read_sock_frame(&mut s1).unwrap()).unwrap();
            send_sock_msg(&mut s1, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
            drop(s1);
            gone_tx.send(()).unwrap();

            // Connection 2: fresh connection starts with server full_width = false; Shift+Space toggles server to true.
            let (mut s2, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s2) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
                    break;
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let (f1, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f1 & FULL_WIDTH != 0 && c.full_width(&ctx));

        gone_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));

        // RetryReconnect drops old conn (bumping fw_gen), reconnects, and applies authoritative full_width == true.
        let (f2, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f2 & EAT != 0);
        assert!(c.connected());
        assert!(c.full_width(&ctx), "RetryReconnect Shift+Space must land at true (matching fresh server)");

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn shift_space_out_with_failed_get_config_disconnects_and_stays_false_on_reconnect() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-getcfg-fail");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            // Conn 1: Shift+Space replies Out(config_gen=2, full_width=true), then closes on GetConfig -> close == true.
            let (mut s1, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s1) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::SetApp { .. } => {}
                    ClientMsg::Key { .. } => send_sock_msg(&mut s1, seq, &ServerMsg::Out(out_for_fw(2, "", true))),
                    ClientMsg::GetConfig => {
                        drop(s1);
                        break;
                    }
                    _ => {}
                }
            }
            // Conn 2: normal reconnect on a regular key.
            let (mut s2, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(2, 1, 0));
            while let Some(f) = read_sock_frame(&mut s2) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(2, "ㄘ", false)));
                    break;
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let (f1, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f1 & EAT != 0);
        assert!(!c.connected(), "GetConfig failure must disconnect");
        assert!(!c.full_width(&ctx), "disconnected Shift+Space must not flip full_width to true");

        // Reconnect on next key: full_width must remain false.
        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(c.connected());
        assert!(!c.full_width(&ctx), "full_width must remain false after reconnect");

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    /// The context of the key in flight and whether it is `Shift+Space`.
    fn in_flight(c: &Client) -> Option<(u64, bool)> {
        c.conn.as_ref().unwrap().core.inflight.front().map(|k| (k.ctx, k.is_shift_space()))
    }

    #[test]
    fn pending_key_shift_space_survives_still_pending_tick_then_flips_on_reap() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-pending");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let _ = read_sock_frame(&mut s).unwrap(); // SetApp
            let (seq, m) = proto::decode_client(&read_sock_frame(&mut s).unwrap()).unwrap();
            assert!(matches!(m, ClientMsg::Key { .. }));
            rx.recv().unwrap();
            send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
            let _ = read_sock_frame(&mut s);
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let (f_key, o_key) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert_eq!(f_key & (EAT | POLL | FULL_WIDTH), EAT | POLL);
        assert!(o_key.is_none());
        assert!(!c.full_width(&ctx));
        assert_eq!(in_flight(&c), Some((ctx.id, true)));

        // At least one tick while StillPending: must NOT consume the key or flip.
        std::thread::sleep(Duration::from_millis(35));
        let (f_still, o_still) = c.tick(&mut ctx);
        assert_eq!(f_still & (POLL | FULL_WIDTH), POLL);
        assert!(o_still.is_none());
        assert!(!c.full_width(&ctx));
        assert_eq!(in_flight(&c), Some((ctx.id, true)), "StillPending must leave the key in flight");

        // Now deliver Out(full_width=true) and reap on tick(): must sync full_width and emit APPLY | FULL_WIDTH.
        tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut reaped_flags = 0u32;
        let mut reaped_out = None;
        while Instant::now() < deadline && reaped_out.is_none() {
            std::thread::sleep(Duration::from_millis(35));
            let (f, o) = c.tick(&mut ctx);
            if o.is_some() {
                reaped_flags = f;
                reaped_out = o;
            }
        }
        assert!(reaped_out.is_some());
        assert!(reaped_flags & (APPLY | FULL_WIDTH) == (APPLY | FULL_WIDTH), "reap must emit APPLY | FULL_WIDTH, got {reaped_flags}");
        assert!(c.full_width(&ctx));

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn two_answers_become_one_and_leave_no_text_in_freed_memory() {
        use crate::freed::{self, Watch};
        let text = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let out = |commit: &str, preedit: &str| Out { commit: text(commit), candidates: vec![text("善解")], ..out_for(1, preedit) };
        let took_over = |o: Out| Out { took_over: true, ..o };
        let core_error = |o: Out| Out { core_error: true, ..o };
        for (first, second, commit, preedit) in [
            (None, out("甲", "乙"), "甲", "乙"),
            (Some(out("善解", "丙丁")), out("甲", "乙"), "善解甲", "乙"),
            // The engine began anew: what the first left composed was never drawn.
            (Some(out("善解", "丙丁")), took_over(out("甲", "乙")), "善解丙丁甲", "乙"),
            (Some(out("善解", "丙丁")), core_error(out("", "")), "善解丙丁", ""),
        ] {
            let _w = Watch::new(&["善解", "丙丁"]);
            let o = then(first, second);
            assert_eq!(freed::seen(), 0, "{commit}");
            assert_eq!((o.commit.clone(), o.preedit.clone()), (text(commit), text(preedit)));
            std::mem::forget(o);
        }
        let mut o = out("甲", "善解");
        o.candidate_total = 1;
        let _w = Watch::new(&["善解"]);
        end_with(&mut o);
        assert_eq!(freed::seen(), 0);
        assert!(o.commit == text("甲善解") && o.preedit.is_empty() && o.candidates.is_empty() && o.candidate_total == 0);
        std::mem::forget(o);
    }

    #[test]
    fn spacing_and_the_hidden_row_leave_no_text_in_freed_memory() {
        use crate::freed::{self, Watch};
        let xdg = temp_xdg("spaced");
        let mut c = client_with_xdg(&xdg);
        let mut x = c.new_ctx();
        x.excluded_commit = false;
        let text = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let mut o = Out { commit: text("善解abc"), ..out_for(1, "") };
        let w = Watch::new(&["善解"]);
        assert!(!apply_cjk_commit(&mut x, true, true, &mut o));
        assert_eq!(freed::seen(), 0);
        drop(w);
        assert!(o.commit == text("善解 abc"));
        let cfg = ClientConfig { browser_first_syllable: true, abbreviation: false, ..cfg_for(1, 0, 0) };
        let mut o = Out { candidates: vec![text("善解")], candidate_total: 1, ..out_for(1, "測") };
        let w = Watch::new(&["善解"]);
        apply_browser_first_syllable(&cfg, true, true, &mut o);
        assert!(o.candidates.is_empty() && o.candidate_total == 0, "the row is hidden");
        assert_eq!(freed::seen(), 0);
        drop(w);
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn half_an_answer_leaves_no_text_in_freed_memory() {
        use crate::freed::{self, Watch};
        use std::io::Write;
        let (mut engine, mine) = std::os::unix::net::UnixStream::pair().unwrap();
        mine.set_nonblocking(true).unwrap();
        let f = proto::encode_server(1, &ServerMsg::Out(out_for(1, "善解善解善解"))).unwrap();
        engine.write_all(&f[..f.len() - 1]).unwrap();
        let mut br = Breaker::default();
        let mut port = Port { fd: mine.as_raw_fd(), base: Instant::now(), hard_ms: 30, br: &mut br, fds: None };
        let _w = Watch::new(&["善解"]);
        assert!(matches!(port.read_frame_counted(30), Err((client::ERR_TIMEOUT_CODE, n)) if n == f.len() - 1));
        assert_eq!(freed::seen(), 0);
        drop(std::hint::black_box("善解".encode_utf16().collect::<Vec<u16>>()));
        assert_eq!(freed::seen(), 1, "the watch sees such text");
    }

    /// The key that finds the others out of time, when that is the timeout which opens the breaker: eaten, and nothing is sent or connected for it.
    #[test]
    fn a_failure_that_opens_the_breaker_eats_the_key_at_hand() {
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicU32, Ordering};
        let xdg = temp_xdg("pipe-breaker");
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let (conns, keys) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (n, k) = (conns.clone(), keys.clone());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                n.fetch_add(1, Ordering::SeqCst);
                send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 0, 0));
                while let Some((_, m)) = read_sock_frame(&mut s).and_then(|f| proto::decode_client(&f)) {
                    k.fetch_add(u32::from(matches!(m, ClientMsg::Key { .. })), Ordering::SeqCst);
                }
            }
        });
        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut x = c.new_ctx();
        let press = |c: &mut Client, x: &mut Ctx| c.key(x, H_SYM, H_CODE, 0, false, 0, b"kate");
        for _ in 0..3 {
            assert!(press(&mut c, &mut x).0 & EAT != 0);
        }
        c.br.timeouts = 1;
        std::thread::sleep(Duration::from_millis(5_550));
        let (f, o) = press(&mut c, &mut x);
        assert!(f == EAT | CLEAR && o.is_none() && c.blocked() && !c.connected(), "{f}");
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!((conns.load(Ordering::SeqCst), keys.load(Ordering::SeqCst)), (1, 3));
        assert_eq!(press(&mut c, &mut x).0, PASS, "the next one is the app's");
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn a_key_in_flight_counts_as_composing_whatever_the_timer_knows() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("pipe-password");
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 0, 0));
            let mut seen = Vec::new();
            while let Some((_, m)) = read_sock_frame(&mut s).and_then(|f| proto::decode_client(&f)) {
                seen.push(matches!(m, ClientMsg::Release { .. }));
            }
            seen
        });
        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut x = c.new_ctx();
        assert!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0 & POLL != 0);
        x.poller.clear_pending_key();
        assert!(!x.composing() && c.key_in_flight());
        assert_eq!(c.update(&mut x, CAP_PASSWORD, b"kate"), CLEAR);
        assert!(!c.key_in_flight());
        drop(c);
        assert_eq!(server.join().unwrap(), [false, false, true], "SetApp, the key, Release");
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn only_a_visible_character_the_core_left_to_the_app_is_put_in() {
        let left = Out { handled: false, ..out_for(1, "") };
        for (sym, states, c) in [(0x31, 0, Some('1')), (0x20, 0, Some(' ')), (0x7e, ks::SHIFT, Some('~')), (0x41, ks::CAPS, Some('A'))] {
            assert_eq!(left_to_the_app(&left, sym, states), c, "{sym:#x}");
        }
        for sym in [0x1f, 0x7f, 0xe9, 0xff08, 0xff0d, 0xff1b, 0xff51, 0xffb1, 0x0100_4e00, u32::MAX] {
            assert_eq!(left_to_the_app(&left, sym, 0), None, "{sym:#x}");
        }
        for chord in [ks::CTRL, ks::ALT, ks::SUPER, ks::SUPER2, ks::HYPER, ks::HYPER2, ks::META, ks::MOD5] {
            assert_eq!(left_to_the_app(&left, 0x31, chord), None);
        }
        for o in [out_for(1, ""), Out { core_error: true, ..left.clone() }, Out { handled: false, ..out_for(1, "ㄗ") }, Out { candidate_selected: 0, ..left.clone() }] {
            assert_eq!(left_to_the_app(&o, 0x31, 0), None);
        }
    }

    #[test]
    fn which_keys_go_behind_others() {
        let xdg = temp_xdg("pipe-keys");
        let mut c = client_with_xdg(&xdg);
        let mut x = c.new_ctx();
        let key = |sym: u32, code: u32, states: u32, window: bool| keys::map_key(sym, code.saturating_sub(8), ibus_state(states, false), window);
        // (keysym, X keycode, with no window, with one or in pinyin)
        for (sym, code, plain, window) in [
            (0x68, 43, true, true),
            (0x31, 10, true, false),
            (0x2c, 59, true, false),
            (0x20, 65, true, false),
            (0xff08, 22, true, false),
            (0xff0d, 36, false, false),
            (0xff54, 116, false, false),
            (0xff09, 23, false, false),
            (0xff1b, 9, false, false),
            (0xffb1, 87, false, false),
        ] {
            let k = key(sym, code, 0, false).expect("the core's");
            for layout in 0..=3 {
                x.window_open = false;
                assert_eq!(may_pipeline(&x, layout, (false, false), sym, 0, &k), if layout < 2 { plain } else { window }, "{sym:#x}, layout {layout}");
                x.window_open = true;
                assert_eq!(may_pipeline(&x, layout, (false, false), sym, 0, &k), window, "{sym:#x}, layout {layout}, window open");
            }
            x.window_open = false;
            for chord in [ks::CTRL, ks::CAPS, ks::ALT, ks::SUPER] {
                assert!(!may_pipeline(&x, 0, (false, false), sym, chord, &k), "{sym:#x} with {chord:#x}");
            }
            assert_eq!(may_pipeline(&x, 0, (false, false), sym, ks::SHIFT, &k), plain && sym != 0x20, "Shift, {sym:#x}");
            x.ascii = true;
            assert!(!may_pipeline(&x, 0, (false, false), sym, 0, &k), "{sym:#x} in English mode");
            x.ascii = false;
        }
        // A mark in what is composed holds Backspace, and it only.
        for (sym, code) in [(0xff08, 22), (0x68, 43), (0x31, 10), (0x2c, 59), (0x20, 65)] {
            let k = key(sym, code, 0, false).expect("the core's");
            for (composing, marked) in [(true, true), (true, false), (false, true)] {
                (x.composing, x.window_open) = (composing, false);
                assert_eq!(may_pipeline(&x, 0, (false, marked), sym, 0, &k), !(composing && marked && sym == 0xff08), "{sym:#x}, composing {composing}, marked {marked}");
            }
        }
        x.composing = false;
        // The letters that pick wait while a window that names them is drawn, the others and those with Shift do not.
        for (sym, code) in [0x61, 0x73, 0x64, 0x66, 0x67, 0x68, 0x6a, 0x6b, 0x6c].into_iter().zip([38, 39, 40, 41, 42, 43, 44, 45, 46]).chain([(0x71, 24), (0x3b, 47)]) {
            let k = key(sym, code, 0, false).expect("the core's");
            let shifted = key(sym, code, ks::SHIFT, false).expect("the core's");
            for layout in 0..=3 {
                for (window, letters) in [(false, false), (false, true), (true, false), (true, true)] {
                    x.window_open = window;
                    let held = if sym == 0x3b { window || layout >= 2 } else { sym != 0x71 && window && letters };
                    assert_eq!(may_pipeline(&x, layout, (letters, false), sym, 0, &k), !held, "{sym:#x}, layout {layout}, window {window}, letters {letters}");
                    if sym != 0x3b {
                        assert!(may_pipeline(&x, layout, (letters, false), sym, ks::SHIFT, &shifted), "Shift, {sym:#x}, layout {layout}, window {window}, letters {letters}");
                    }
                }
            }
        }
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn a_key_of_another_context_never_reads_the_answer_that_is_owed() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-cross-ctx");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (sent_tx, sent_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let _ = read_sock_frame(&mut s).unwrap(); // SetApp
            let (seq, _) = proto::decode_client(&read_sock_frame(&mut s).unwrap()).unwrap();
            rx.recv().unwrap();
            // Send Out with bumped config_gen=2 and preedit "測", then close on GetConfig so close == true!
            send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(2, "測", true)));
            sent_tx.send(()).unwrap();
            let _ = read_sock_frame(&mut s); // the end
            drop(s);
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx1 = c.new_ctx();
        let mut ctx2 = c.new_ctx();

        let (f1, _) = c.key(&mut ctx1, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f1 & POLL != 0);
        tx.send(()).unwrap();
        sent_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(30));

        // ctx2 presses a key while the key in flight belongs to ctx1: the connection goes, and the key asks a new one (which nobody accepts here, so it is
        // the app's in the end, not eaten).
        let (f2, o2) = c.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f2 & EAT == 0);
        assert!(o2.is_none(), "ctx2 must NOT receive ctx1's Out");
        assert!(!ctx2.composing(), "ctx2 must NOT take_out ctx1's preedit");
        assert!(!c.connected(), "cross-ctx mismatch must disconnect");
        assert!(!c.full_width(&ctx1) && !c.full_width(&ctx2));

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn pending_key_shift_space_on_release_disconnects_and_resets_full_width() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-rel-pending");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let _ = read_sock_frame(&mut s).unwrap(); // SetApp
            // Key 1: Shift+Space -> authoritative full_width = true.
            let (seq1, _) = proto::decode_client(&read_sock_frame(&mut s).unwrap()).unwrap();
            send_sock_msg(&mut s, seq1, &ServerMsg::Out(out_for_fw(1, "", true)));
            // Key 2: Shift+Space -> hold without answering so client enters PendingKey.
            let _ = read_sock_frame(&mut s).unwrap();
            // Expect EOF (disconnect), NOT a Release message!
            let next = read_sock_frame(&mut s);
            assert!(next.is_none(), "release with pending Shift+Space must disconnect without sending Release");
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let (_, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(c.full_width(&ctx));

        let (f_pend, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f_pend & POLL != 0);
        assert_eq!(in_flight(&c), Some((ctx.id, true)));

        let f_rel = c.release(&mut ctx);
        assert!(f_rel & FULL_WIDTH != 0, "release disconnecting pending Shift+Space must emit FULL_WIDTH, got {f_rel}");
        assert!(!c.connected(), "release must force disconnect when pending Shift+Space is set");
        assert!(!c.full_width(&ctx));

        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn toggle_full_width_spawn_reap_password_clear_and_idle_reconnect() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        // (a) Missing engine -> returns REAP and spawns child.
        let xdg1 = temp_xdg("fw-tog-reap");
        write_conf_xdg(&xdg1, &[(ws::VAL_KEY_SCHEME, 1)]);
        let sock1 = xdg1.join("engine.sock");
        let fake = xdg1.join("fake-engine");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut c1 = client_with_sock_and_xdg(&sock1, fake, true, &xdg1);
        let mut ctx1 = c1.new_ctx();
        let f_reap = c1.toggle_full_width(&mut ctx1, 0, b"kate");
        assert!(f_reap & REAP != 0, "toggle_full_width on absent engine must return REAP");
        assert!(!c1.full_width(&ctx1));
        while c1.reap() {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(c1);
        std::fs::remove_dir_all(&xdg1).unwrap();

        // (b) Composing + CAP_PASSWORD -> returns CLEAR, drops composition, does not flip or send SetFullWidth.
        let xdg2 = temp_xdg("fw-tog-pw");
        write_conf_xdg(&xdg2, &[(ws::VAL_KEY_SCHEME, 1)]);
        let sock2 = xdg2.join("engine.sock");
        let l2 = UnixListener::bind(&sock2).unwrap();
        let server2 = std::thread::spawn(move || {
            let (mut s, _) = l2.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::Key { .. } => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "測", false))),
                    ClientMsg::Release { .. } => break,
                    ClientMsg::SetFullWidth { .. } => panic!("SetFullWidth must never be sent under CAP_PASSWORD"),
                    _ => {}
                }
            }
        });
        let mut c2 = client_with_sock_and_xdg(&sock2, PathBuf::from("/nonexistent"), false, &xdg2);
        let mut ctx2 = c2.new_ctx();
        let (_, _) = c2.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(ctx2.composing());
        let f_pw = c2.toggle_full_width(&mut ctx2, CAP_PASSWORD, b"kate");
        assert_eq!(f_pw, CLEAR, "toggle_full_width entering Password mid-composition must return CLEAR");
        assert!(!ctx2.composing());
        assert!(!c2.full_width(&ctx2));
        drop(c2);
        server2.join().unwrap();
        std::fs::remove_dir_all(&xdg2).unwrap();

        // (c) Idle disconnect -> toggle_full_width reconnects on Step::Write and sends ClientMsg::SetFullWidth.
        let xdg3 = temp_xdg("fw-tog-reconn");
        write_conf_xdg(&xdg3, &[(ws::VAL_KEY_SCHEME, 1)]);
        let sock3 = xdg3.join("engine.sock");
        let l3 = UnixListener::bind(&sock3).unwrap();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel::<()>();
        let server3 = std::thread::spawn(move || {
            // Conn 1: answers one empty key, then closes (idle exit).
            let (mut s1, _) = l3.accept().unwrap();
            send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let _ = read_sock_frame(&mut s1).unwrap(); // SetApp
            let (seq, _) = proto::decode_client(&read_sock_frame(&mut s1).unwrap()).unwrap();
            send_sock_msg(&mut s1, seq, &ServerMsg::Out(out_for_fw(1, "", false)));
            drop(s1);
            closed_tx.send(()).unwrap();
            // Conn 2: accepts reconnect from toggle_full_width and receives ClientMsg::SetFullWidth { on: true }.
            let (mut s2, _) = l3.accept().unwrap();
            send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s2) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if let ClientMsg::SetFullWidth { on, .. } = m {
                    assert!(on);
                    send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
                    break;
                }
            }
        });
        let mut c3 = client_with_sock_and_xdg(&sock3, PathBuf::from("/nonexistent"), false, &xdg3);
        let mut ctx3 = c3.new_ctx();
        let (_, _) = c3.key(&mut ctx3, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(!ctx3.composing());
        closed_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));

        let f_tog = c3.toggle_full_width(&mut ctx3, 0, b"kate");
        assert!(f_tog & FULL_WIDTH != 0, "toggle_full_width after idle disconnect must reconnect and flip");
        assert!(c3.connected() && c3.full_width(&ctx3));
        drop(c3);
        server3.join().unwrap();
        std::fs::remove_dir_all(&xdg3).unwrap();
    }

    #[test]
    fn full_width_isolated_across_contexts_and_authoritative_on_all_out_paths() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-iso");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 1)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let mut fw_set = HashSet::<u64>::new();
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::SetApp { .. } => {}
                    ClientMsg::SetFullWidth { ctx, on } => {
                        if on {
                            fw_set.insert(ctx);
                        } else {
                            fw_set.remove(&ctx);
                        }
                        send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", fw_set.contains(&ctx))));
                    }
                    ClientMsg::Key { ctx, key, .. } => {
                        if key.kind == KIND_SPACE && key.modifiers == keys::MOD_SHIFT {
                            if !fw_set.remove(&ctx) {
                                fw_set.insert(ctx);
                            }
                            send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", fw_set.contains(&ctx))));
                        } else {
                            let mut o = out_for_fw(1, "5", fw_set.contains(&ctx));
                            o.pending = true;
                            send_sock_msg(&mut s, seq, &ServerMsg::Out(o));
                        }
                    }
                    ClientMsg::Poll { ctx, .. } => {
                        // Simulate authoritative Out.full_width == true arriving on Poll Snapshot.
                        fw_set.insert(ctx);
                        let polled = proto::Polled {
                            config_gen: 1,
                            pending: false,
                            pred_pending: false,
                            what: proto::PollResult::Snapshot { snap: 1, out: out_for_fw(1, "之", true) },
                        };
                        send_sock_msg(&mut s, seq, &ServerMsg::Polled(polled));
                    }
                    ClientMsg::Pick { ctx, .. } => {
                        // Simulate authoritative Out.full_width == false arriving on Pick.
                        fw_set.remove(&ctx);
                        send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", false)));
                    }
                    _ => {}
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx1 = c.new_ctx();
        let mut ctx2 = c.new_ctx();

        // ctx1 toggles via Shift+Space -> ctx1 true, ctx2 stays false.
        let (f1, _) = c.key(&mut ctx1, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f1 & FULL_WIDTH != 0);
        assert!(c.full_width(&ctx1) && !c.full_width(&ctx2));

        // ctx2 toggles via SetFullWidth -> both true.
        let f2 = c.toggle_full_width(&mut ctx2, 0, b"kate");
        assert!(f2 & FULL_WIDTH != 0);
        assert!(c.full_width(&ctx1) && c.full_width(&ctx2));

        // ctx1 toggles back via SetFullWidth -> ctx1 false, ctx2 still true.
        let f3 = c.toggle_full_width(&mut ctx1, 0, b"kate");
        assert!(f3 & FULL_WIDTH != 0);
        assert!(!c.full_width(&ctx1) && c.full_width(&ctx2));

        // ctx1 types "5" (pending=true), tick() receives Snapshot with authoritative full_width=true -> flips to true!
        let (f4, _) = c.key(&mut ctx1, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f4 & POLL != 0);
        std::thread::sleep(Duration::from_millis(35));
        let (f_tick, o_tick) = c.tick(&mut ctx1);
        assert!(f_tick & (APPLY | FULL_WIDTH) == (APPLY | FULL_WIDTH) && o_tick.is_some());
        assert!(c.full_width(&ctx1), "Poll Snapshot must sync authoritative Out.full_width");

        // ctx1 picks candidate with authoritative full_width=false -> flips to false!
        let (f_pick, o_pick) = c.pick(&mut ctx1, 0, 0, b"kate");
        assert!(f_pick & (APPLY | FULL_WIDTH) == (APPLY | FULL_WIDTH) && o_pick.is_some());
        assert!(!c.full_width(&ctx1), "Pick must sync authoritative Out.full_width");

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn config_gen_advance_between_keys_clears_full_width_and_keeps_toggle_in_lockstep() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-cfggen");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let mut key_n = 0u32;
            let mut srv_gen = 3u64;
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::SetApp { .. } => {}
                    ClientMsg::Key { .. } => {
                        key_n += 1;
                        let (gen, fw) = match key_n {
                            1 => (1, true),
                            2 => (3, false),
                            _ => (3, true),
                        };
                        send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(gen, "", fw)));
                    }
                    ClientMsg::SetFullWidth { on, .. } => {
                        // Server received explicit SetFullWidth { on } at gen 5 and echoes authoritative `on`.
                        srv_gen = 5;
                        send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(5, "", on)));
                    }
                    ClientMsg::GetConfig => {
                        send_sock_msg(&mut s, seq, &ServerMsg::Config(cfg_for(srv_gen, 1, 0)));
                    }
                    _ => {}
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();

        // Key 1: Shift+Space -> 全.
        let (f1, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f1 & FULL_WIDTH != 0 && c.full_width(&ctx));

        // Key 2: Space sees config_gen jump 1 -> 3 (authoritative false) -> clears client full_width & emits FULL_WIDTH!
        let (f2, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, 0, false, 0, b"kate");
        assert!(f2 & FULL_WIDTH != 0, "config_gen jump 1->3 must emit FULL_WIDTH, got {f2}");
        assert!(!c.full_width(&ctx), "config_gen jump must clear client full_width in lockstep with serve.rs");

        // Key 3: Shift+Space at gen 3 -> 全.
        let (f3, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f3 & FULL_WIDTH != 0 && c.full_width(&ctx));

        // Toggle via SetFullWidth { on: false } at gen 5 -> authoritative false AND stays connected at gen 5!
        let f4 = c.toggle_full_width(&mut ctx, 0, b"kate");
        assert!(f4 & FULL_WIDTH != 0 && !c.full_width(&ctx));
        assert!(c.connected(), "SetFullWidth gen 5 must sync cleanly without disconnecting");
        assert_eq!(c.conn.as_ref().unwrap().core.config.config_gen, 5);

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn full_width_cap_overflow_and_settings_apply_disconnect_emits_end() {
        use std::os::unix::net::UnixListener;
        // (a) 4097th context hitting FULL_WIDTH_MAX bumps fw_gen so earlier contexts read false.
        let xdg = temp_xdg("fw-cap");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
                }
            }
        });
        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx_first = c.new_ctx();
        let mut ctx_new = c.new_ctx();
        let (_, _) = c.key(&mut ctx_first, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(c.full_width(&ctx_first));
        // Pre-fill conn.fw_ctxs to FULL_WIDTH_MAX (simulating 4096 contexts already toggled).
        {
            let set = &mut c.conn.as_mut().unwrap().fw_ctxs;
            for id in 1000..(1000 + FULL_WIDTH_MAX as u64 - 1) {
                set.insert(id);
            }
            assert_eq!(set.len(), FULL_WIDTH_MAX);
        }
        let (f_ov, _) = c.key(&mut ctx_new, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f_ov & FULL_WIDTH != 0);
        assert!(c.full_width(&ctx_new), "4097th ctx must be true");
        assert!(!c.full_width(&ctx_first), "overflow at FULL_WIDTH_MAX must invalidate earlier ctxs in lockstep with serve.rs");
        // Normal release preserves full_width and returns PASS.
        assert_eq!(c.release(&mut ctx_new), PASS);
        assert!(c.full_width(&ctx_new));
        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();

        // (b) settings_apply_async KeyScheme switch while composing disconnects and emits END on next key.
        let xdg2 = temp_xdg("fw-apply-end");
        write_conf_xdg(&xdg2, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock2 = xdg2.join("engine.sock");
        let l2 = UnixListener::bind(&sock2).unwrap();
        let server2 = std::thread::spawn(move || {
            let (mut s1, _) = l2.accept().unwrap();
            send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s1) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s1, seq, &ServerMsg::Out(out_for_fw(1, "測", false)));
                }
            }
            let (mut s2, _) = l2.accept().unwrap();
            send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s2) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(1, "新", false)));
                    break;
                }
            }
        });

        let mut c2 = client_with_sock_and_xdg(&sock2, PathBuf::from("/nonexistent"), false, &xdg2);
        let mut ctx2 = c2.new_ctx();
        let (_, _) = c2.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(ctx2.composing());

        let q2 = QuickSettings { key_scheme: 2, prediction: 1, rerank: 1, candidate_vertical: 1 };
        let q1 = QuickSettings { key_scheme: 1, ..q2 };
        assert!(c2.settings_apply_async(q2, q1));
        assert!(!c2.connected(), "KeyScheme 2 -> 1 must disconnect immediately");
        assert!(c2.full_width_enabled(), "KeyScheme 1 still enables FullWidth on Layout 0");

        let (f_next, o_next) = c2.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f_next & END != 0, "next key after out-of-band disconnect while composing must emit END, got {f_next}");
        assert!(o_next.is_some() && ctx2.composing());

        drop(c2);
        server2.join().unwrap();
        std::fs::remove_dir_all(&xdg2).unwrap();
    }

    #[test]
    fn post_disconnect_shift_space_and_pick_emit_end() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-p1-snap");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s1, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s1) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s1, seq, &ServerMsg::Out(out_for_fw(1, "測", false)));
                }
            }
            let (mut s2, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s2) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if let ClientMsg::Key { key, .. } = m {
                    if key.kind == KIND_SPACE && key.modifiers == keys::MOD_SHIFT {
                        send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(1, "", true)));
                    } else {
                        send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for_fw(1, "測", true)));
                    }
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();

        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(ctx.composing());
        c.disconnect();
        let (f_ss, _) = c.key(&mut ctx, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f_ss & END != 0, "post-disconnect Shift+Space while composing must emit END, got {f_ss}");
        assert!(f_ss & FULL_WIDTH != 0, "post-disconnect Shift+Space must sync authoritative FULL_WIDTH, got {f_ss}");
        assert!(c.full_width(&ctx), "client must match fresh server connection (true)");

        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(ctx.composing());
        c.disconnect();
        let (f_pick, o_pick) = c.pick(&mut ctx, 0, 0, b"kate");
        assert!(f_pick & END != 0, "pick on disconnected composing ctx must emit END, got {f_pick}");
        assert!(o_pick.is_none() && !ctx.composing());

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn owed_out_with_close_folds_preedit_into_commit_without_end() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("fw-p2-owed");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (sent_tx, sent_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            // Conn 1: hold first key to enter PendingKey, then reply Out(commit="舊", preedit="測", gen=2) and close on GetConfig.
            let (mut s1, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s1, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let _ = read_sock_frame(&mut s1).unwrap(); // SetApp
            let (seq1, _) = proto::decode_client(&read_sock_frame(&mut s1).unwrap()).unwrap();
            rx.recv().unwrap();
            let mut owed_out = out_for(2, "測");
            owed_out.commit = "舊".encode_utf16().collect();
            send_sock_msg(&mut s1, seq1, &ServerMsg::Out(owed_out));
            sent_tx.send(()).unwrap();
            let _ = read_sock_frame(&mut s1); // GetConfig -> drop socket so close == true
            drop(s1);

            // Conn 2: reconnect on next key and reply Out(preedit="新").
            let (mut s2, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s2, proto::BUILD_HASH, cfg_for(2, 1, 0));
            while let Some(f) = read_sock_frame(&mut s2) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s2, seq, &ServerMsg::Out(out_for(2, "新")));
                    break;
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let (f1, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f1 & POLL != 0);
        tx.send(()).unwrap();
        sent_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(30));

        // Next key reaps owed Out (close==true), folds "測" into "舊" without END, reconnects, and returns Out(commit="舊測", preedit="新").
        let (f2, o2) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert_eq!(f2 & END, 0, "END must never travel alongside an owed+new Out, got flags={f2}");
        let out = o2.expect("expected reconnected Out");
        assert_eq!(String::from_utf16(&out.commit).unwrap(), "舊測");
        assert_eq!(String::from_utf16(&out.preedit).unwrap(), "新");

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn zero_byte_get_config_timeout_disconnects_on_key_and_pick() {
        use std::os::unix::net::UnixListener;
        // (a) 0-byte GetConfig timeout (keep==true) on config_gen-advancing Shift+Space must disconnect.
        let xdg1 = temp_xdg("fw-p2-getcfg-to");
        write_conf_xdg(&xdg1, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock1 = xdg1.join("engine.sock");
        let l1 = UnixListener::bind(&sock1).unwrap();
        let server1 = std::thread::spawn(move || {
            let (mut s, _) = l1.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            let mut key_n = 0u32;
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::Key { .. } => {
                        key_n += 1;
                        let (gen, fw) = if key_n == 1 { (1, true) } else { (2, true) };
                        send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(gen, "", fw)));
                    }
                    ClientMsg::GetConfig => {
                        std::thread::sleep(Duration::from_millis(80));
                        if let Some(frame) = proto::encode_server(seq, &ServerMsg::Config(cfg_for(2, 1, 0))) {
                            let _ = std::io::Write::write_all(&mut s, &frame);
                        }
                    }
                    _ => {}
                }
            }
        });
        let mut c1 = client_with_sock_and_xdg(&sock1, PathBuf::from("/nonexistent"), false, &xdg1);
        let mut ctx1 = c1.new_ctx();
        let (f_on, _) = c1.key(&mut ctx1, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f_on & FULL_WIDTH != 0 && c1.full_width(&ctx1));

        let (f_to, _) = c1.key(&mut ctx1, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f_to & FULL_WIDTH != 0, "0-byte GetConfig timeout disconnect must emit FULL_WIDTH, got {f_to}");
        assert!(!c1.connected(), "stale config_gen after 0-byte GetConfig timeout must disconnect");
        assert!(!c1.full_width(&ctx1));

        drop(c1);
        server1.join().unwrap();
        std::fs::remove_dir_all(&xdg1).unwrap();

        // (b) Pick with config_gen jump and 0-byte GetConfig timeout disconnects and emits FULL_WIDTH.
        let xdg2 = temp_xdg("fw-pick-getcfg-to");
        write_conf_xdg(&xdg2, &[(ws::VAL_KEY_SCHEME, 2)]);
        let sock2 = xdg2.join("engine.sock");
        let l2 = UnixListener::bind(&sock2).unwrap();
        let server2 = std::thread::spawn(move || {
            let (mut s, _) = l2.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg_for(1, 1, 0));
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::Key { .. } => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(1, "", true))),
                    ClientMsg::Pick { .. } => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for_fw(2, "", false))),
                    ClientMsg::GetConfig => {
                        std::thread::sleep(Duration::from_millis(80));
                        if let Some(frame) = proto::encode_server(seq, &ServerMsg::Config(cfg_for(2, 1, 0))) {
                            let _ = std::io::Write::write_all(&mut s, &frame);
                        }
                    }
                    _ => {}
                }
            }
        });
        let mut c2 = client_with_sock_and_xdg(&sock2, PathBuf::from("/nonexistent"), false, &xdg2);
        let mut ctx2 = c2.new_ctx();
        let (f_on, _) = c2.key(&mut ctx2, SPACE_SYM, SPACE_CODE, ks::SHIFT, false, 0, b"kate");
        assert!(f_on & FULL_WIDTH != 0 && c2.full_width(&ctx2));
        let (f_pick, _) = c2.pick(&mut ctx2, 0, 0, b"kate");
        assert!(f_pick & FULL_WIDTH != 0, "Pick with stale config_gen after 0-byte GetConfig timeout must emit FULL_WIDTH, got {f_pick}");
        assert!(!c2.connected() && !c2.full_width(&ctx2));
        drop(c2);
        server2.join().unwrap();
        std::fs::remove_dir_all(&xdg2).unwrap();
    }

    // ---- CjkSpacing security regression tests (LINUX-PARITY-2 SEC-1, SEC-2, SEC-4, SEC-6) ----

    const A_SYM: u32 = b'a' as u32;
    const A_CODE: u32 = 30 + 8;
    const SHIFT_R_CODE: u32 = 54 + 8;

    fn cjk_cfg(config_gen: u64, cjk_spacing: bool, shift_toggle: bool) -> ClientConfig {
        ClientConfig { config_gen, key_scheme: 1, layout: 0, cjk_spacing, shift_toggle, shift_side: 0, ..ClientConfig::default() }
    }

    #[test]
    fn sec1_ctx_starts_fail_closed_and_update_recomputes_exclusion() {
        let xdg = temp_xdg("cjk-sec1");
        let mut c = client_with_xdg(&xdg);
        let mut ctx = c.new_ctx();

        // Pre-focus_in / pre-update: Ctx MUST start fail-closed (both excluded_* == true).
        assert!(ctx.excluded_commit && ctx.excluded_ascii);
        assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);
        let mut o = out_for(1, "");
        o.commit = "我用GPT寫".encode_utf16().collect();
        assert!(apply_cjk_commit(&mut ctx, true, true, &mut o));
        assert_eq!(String::from_utf16(&o.commit).unwrap(), "我用GPT寫");
        assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);

        // update() with normal app clears both flags.
        assert_eq!(c.update(&mut ctx, 0, b"kate"), PASS);
        assert!(!ctx.excluded_commit && !ctx.excluded_ascii);
        ctx.last_char_kind = LastCharKind::Han;

        // Mid-session update() to excluded terminal/invalid UTF-8/control char recomputes both flags & resets last_char_kind.
        for bad in [&b"konsole"[..], &b"app.devsuite.ptyxis"[..], &b"\xff"[..], &b"kate\n"[..]] {
            assert_eq!(c.update(&mut ctx, 0, b"kate"), PASS);
            ctx.last_char_kind = LastCharKind::Han;
            assert_eq!(c.update(&mut ctx, 0, bad), PASS);
            assert!(ctx.excluded_commit && ctx.excluded_ascii, "expected excluded for {bad:?}");
            assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);
        }

        // focus_in() resets last_char_kind and recomputes exclusions (empty program: commit allowed, ascii excluded).
        assert_eq!(c.update(&mut ctx, 0, b"kate"), PASS);
        ctx.last_char_kind = LastCharKind::Han;
        c.focus_in(&mut ctx, b"");
        assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);
        assert!(!ctx.excluded_commit && ctx.excluded_ascii);

        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn sec2_private_to_normal_no_leak_and_rule21_guards() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("cjk-sec2");
        write_conf_xdg(&xdg, &[(ws::VAL_CJK_SPACING, 1), (ws::VAL_SHIFT_TOGGLE, 1)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cjk_cfg(1, true, true));
            let mut key_n = 0u32;
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if let ClientMsg::Key { .. } = m {
                    key_n += 1;
                    let out = match key_n {
                        // 1: Normal commit "測試" after PrivateOnly English 'a' -> must NOT have leading space.
                        1 => {
                            let mut o = out_for(1, "");
                            o.commit = "測試".encode_utf16().collect();
                            o
                        }
                        // 2: Start composing "測" under CAP_SENSITIVE.
                        2 => out_for(1, "測"),
                        // 3: Return to Normal, press 'a' -> Rule 21 (!handled) commits "測" verbatim and must NOT inject " a".
                        3 => {
                            let mut o = out_for(1, "");
                            o.commit = "測".encode_utf16().collect();
                            o.handled = false;
                            o
                        }
                        // 4: Normal commit "測" -> sets Han.
                        4 => {
                            let mut o = out_for(1, "");
                            o.commit = "測".encode_utf16().collect();
                            o
                        }
                        // 5: Rule 21 with core_error=true -> must NOT inject and must reset to Unknown.
                        5 => {
                            let mut o = out_for(1, "");
                            o.core_error = true;
                            o.handled = false;
                            o
                        }
                        // 6: Normal commit "測" -> sets Han.
                        6 => {
                            let mut o = out_for(1, "");
                            o.commit = "測".encode_utf16().collect();
                            o
                        }
                        // 7: Rule 21 with non-empty preedit -> must NOT inject and must reset to Unknown.
                        7 => {
                            let mut o = out_for(1, "ㄘ");
                            o.handled = false;
                            o
                        }
                        // 8: Normal commit "測" -> sets Han.
                        8 => {
                            let mut o = out_for(1, "");
                            o.commit = "測".encode_utf16().collect();
                            o
                        }
                        // 9: Rule 21 with candidate_selected >= 0 -> must NOT inject and must reset to Unknown.
                        9 => {
                            let mut o = out_for(1, "ㄘ");
                            o.candidates = vec!["測".encode_utf16().collect()];
                            o.candidate_selected = 0;
                            o.candidate_total = 1;
                            o.handled = false;
                            o
                        }
                        // 10: Normal commit "測" with empty program -> sets Han.
                        10 => {
                            let mut o = out_for(1, "");
                            o.commit = "測".encode_utf16().collect();
                            o
                        }
                        // 11: Rule 21 with empty program -> excluded_ascii blocks injection & resets to Unknown.
                        _ => {
                            let mut o = out_for(1, "");
                            o.handled = false;
                            o
                        }
                    };
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out));
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        c.focus_in(&mut ctx, b"kate");
        // Connect first via an initial commit so Welcome sets shift_toggle=true, cjk_spacing=true.
        // Instead, trigger English mode under CAP_SENSITIVE after Welcome:
        // First connect via key 1? Better: toggle ascii directly after connecting, or do PrivateOnly -> Normal first!
        ctx.ascii = true;
        ctx.last_char_kind = LastCharKind::Han;
        // (a) Under CAP_SENSITIVE: English 'a' must pass through and reset last_char_kind = Unknown (never Ascii).
        let (f_priv, o_priv) = c.key(&mut ctx, A_SYM, A_CODE, 0, false, CAP_SENSITIVE, b"kate");
        assert_eq!(f_priv, PASS);
        assert!(o_priv.is_none());
        assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);
        // Return to Normal + Chinese: commit "測試" must have NO leading space (zero cross-privacy leak).
        ctx.ascii = false;
        let (_, o1) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert_eq!(String::from_utf16(&o1.unwrap().commit).unwrap(), "測試");
        assert_eq!(ctx.last_char_kind, LastCharKind::Han);

        // (b) Sticky private composition -> Normal -> Rule 21 (!handled) reuses blocked_before_end.
        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, CAP_SENSITIVE, b"kate");
        assert!(ctx.composing());
        let (f3, o3) = c.key(&mut ctx, A_SYM, A_CODE, 0, false, 0, b"kate");
        assert_eq!(f3 & EAT, 0, "sticky-private Rule 21 must not eat/inject");
        assert_eq!(String::from_utf16(&o3.unwrap().commit).unwrap(), "測");
        assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);

        // (c) Rule 21 with core_error, non-empty preedit, or candidate_selected >= 0 must fail closed.
        for _ in 0..3 {
            let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
            assert_eq!(ctx.last_char_kind, LastCharKind::Han);
            let (f_r21, o_r21) = c.key(&mut ctx, A_SYM, A_CODE, 0, false, 0, b"kate");
            assert_eq!(f_r21 & EAT, 0);
            assert!(o_r21.unwrap().commit.is_empty());
            assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);
            ctx.end();
        }

        // (d) Empty program allows commit spacing (sets Han) but Rule 21 resets to Unknown without injecting.
        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"");
        assert_eq!(ctx.last_char_kind, LastCharKind::Han);
        let (f_emp, o_emp) = c.key(&mut ctx, A_SYM, A_CODE, 0, false, 0, b"");
        assert_eq!(f_emp & EAT, 0);
        assert!(o_emp.unwrap().commit.is_empty());
        assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    /// A refusal holds for the socket file that led to it: not for another file, not for none, not past `PROTO_RETRY_MS` (a killed engine
    /// leaves its file behind), and not when no file was seen before the connect.
    #[test]
    fn a_protocol_refusal_is_held_against_one_socket_file_and_not_for_ever() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("proto-refusal");
        let path = xdg.join("engine.sock");
        let mut c = client_with_sock_and_xdg(&path, PathBuf::from("/nonexistent"), false, &xdg);
        let old = UnixListener::bind(&path).unwrap();
        let sock = sys::sock_id(&path);
        assert!(sock.is_some() && sock == sys::sock_id(&path));
        c.br.refused = Some(ProtoRefusal { sock, until: PROTO_RETRY_MS });
        assert!(c.blocked());
        assert!(c.refused_by_this_engine(PROTO_RETRY_MS - 1) && !c.refused_by_this_engine(PROTO_RETRY_MS), "the same file is tried again in the end");
        std::fs::remove_file(&path).unwrap();
        assert!(!c.blocked(), "no file");
        let _new = UnixListener::bind(&path).unwrap();
        assert!(sys::sock_id(&path) != sock && !c.blocked(), "another file");
        c.br.refused = Some(ProtoRefusal { sock: None, until: PROTO_RETRY_MS });
        assert!(!c.blocked(), "no file was seen before the connect");

        // A key that finds no engine ends the refusal, so that a new file that looks the same (one inode number, one clock tick) is tried.
        std::fs::remove_file(&path).unwrap();
        c.br.refused = Some(ProtoRefusal { sock, until: PROTO_RETRY_MS });
        let mut ctx = c.new_ctx();
        c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(c.br.refused.is_none(), "the engine that refused is gone");
        drop((old, c));
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn sec4_english_blocked_or_pending_and_unsynced_config_gen_fail_closed() {
        use std::os::unix::net::UnixListener;
        // (a) Blocked client or active PendingKey must suppress English-mode synthetic injection and reset to Unknown.
        let xdg1 = temp_xdg("cjk-sec4-blk");
        write_conf_xdg(&xdg1, &[(ws::VAL_CJK_SPACING, 1)]);
        let mut c1 = client_with_xdg(&xdg1);
        let mut ctx1 = c1.new_ctx();
        c1.focus_in(&mut ctx1, b"kate");
        ctx1.ascii = true;

        // A blocked client blocks injection.
        ctx1.last_char_kind = LastCharKind::Han;
        c1.br.cooldown_until = u64::MAX;
        let (f_b, o_b) = c1.key(&mut ctx1, A_SYM, A_CODE, 0, false, 0, b"kate");
        assert_eq!(f_b, PASS);
        assert!(o_b.is_none());
        assert_eq!(ctx1.last_char_kind, LastCharKind::Unknown);

        // PendingKey in poller blocks injection.
        c1.br.cooldown_until = 0;
        ctx1.last_char_kind = LastCharKind::Han;
        ctx1.poller.enter_pending_key(c1.now());
        let (f_p, o_p) = c1.key(&mut ctx1, A_SYM, A_CODE, 0, false, 0, b"kate");
        assert_eq!(f_p, PASS);
        assert!(o_p.is_none());
        assert_eq!(ctx1.last_char_kind, LastCharKind::Unknown);
        drop(c1);
        std::fs::remove_dir_all(&xdg1).unwrap();

        // (b) 0-byte GetConfig timeout (keep==true) AND broken-pipe GetConfig (!keep) on bumped config_gen fail closed.
        for close_on_get_config in [false, true] {
            let xdg2 = temp_xdg(&format!("cjk-sec4-gen-{close_on_get_config}"));
            write_conf_xdg(&xdg2, &[(ws::VAL_CJK_SPACING, 1)]);
            let sock2 = xdg2.join("engine.sock");
            let l2 = UnixListener::bind(&sock2).unwrap();
            let server2 = std::thread::spawn(move || {
                let (mut s, _) = l2.accept().unwrap();
                send_welcome_cfg(&mut s, proto::BUILD_HASH, cjk_cfg(1, true, false));
                let mut key_n = 0u32;
                while let Some(f) = read_sock_frame(&mut s) {
                    let (seq, m) = proto::decode_client(&f).unwrap();
                    match m {
                        ClientMsg::Key { .. } => {
                            key_n += 1;
                            let mut o = out_for(if key_n == 1 { 1 } else { 2 }, "");
                            o.commit = (if key_n == 1 { "測試" } else { "我用GPT寫" }).encode_utf16().collect();
                            send_sock_msg(&mut s, seq, &ServerMsg::Out(o));
                        }
                        ClientMsg::GetConfig => {
                            if close_on_get_config {
                                drop(s);
                                break;
                            } else {
                                std::thread::sleep(Duration::from_millis(80));
                                if let Some(frame) = proto::encode_server(seq, &ServerMsg::Config(cjk_cfg(2, false, false))) {
                                    let _ = std::io::Write::write_all(&mut s, &frame);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });

            let mut c2 = client_with_sock_and_xdg(&sock2, PathBuf::from("/nonexistent"), false, &xdg2);
            let mut ctx2 = c2.new_ctx();
            c2.focus_in(&mut ctx2, b"kate");
            let (_, o1) = c2.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
            assert_eq!(String::from_utf16(&o1.unwrap().commit).unwrap(), "測試");
            assert_eq!(ctx2.last_char_kind, LastCharKind::Han);

            // Key 2 returns config_gen=2 with failed/timed-out GetConfig -> MUST fail closed (no spacing, Unknown).
            let (_, o2) = c2.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
            assert_eq!(String::from_utf16(&o2.unwrap().commit).unwrap(), "我用GPT寫");
            assert_eq!(ctx2.last_char_kind, LastCharKind::Unknown);
            assert!(!c2.connected());

            drop(c2);
            server2.join().unwrap();
            std::fs::remove_dir_all(&xdg2).unwrap();
        }
    }

    #[test]
    fn sec6_fresh_window_english_to_chinese_took_over_spaces_commit() {
        use std::os::unix::net::UnixListener;
        let xdg = temp_xdg("cjk-sec6-to");
        write_conf_xdg(&xdg, &[(ws::VAL_CJK_SPACING, 1), (ws::VAL_SHIFT_TOGGLE, 1)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cjk_cfg(1, true, true));
            let mut key_n = 0u32;
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if let ClientMsg::Key { .. } = m {
                    key_n += 1;
                    let out = match key_n {
                        // ctx1 initial connection key
                        1 => out_for(1, ""),
                        // ctx2 first Chinese key takes over ownership from ctx1 with empty commit
                        2 => {
                            let mut o = out_for(1, "ㄘ");
                            o.took_over = true;
                            o
                        }
                        // ctx2 Enter commits "測試" -> must see Ascii preserved across took_over and emit " 測試".
                        _ => {
                            let mut o = out_for(1, "");
                            o.commit = "測試".encode_utf16().collect();
                            o
                        }
                    };
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out));
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx1 = c.new_ctx();
        let (_, _) = c.key(&mut ctx1, H_SYM, H_CODE, 0, false, 0, b"kate");

        // Fresh window (ctx2): right-Shift to English, type 'a' (sets Ascii), right-Shift back to Chinese,
        // first key returns took_over=true (preserves Ascii), commit "測試" -> " 測試".
        let mut ctx2 = c.new_ctx();
        c.focus_in(&mut ctx2, b"kate");
        let _ = c.key(&mut ctx2, XK_SHIFT_R, SHIFT_R_CODE, 0, false, 0, b"kate");
        let (fm1, _) = c.key(&mut ctx2, XK_SHIFT_R, SHIFT_R_CODE, 0, true, 0, b"kate");
        assert!(fm1 & MODE != 0 && ctx2.ascii());
        let (fa, oa) = c.key(&mut ctx2, A_SYM, A_CODE, 0, false, 0, b"kate");
        assert_eq!(fa, PASS);
        assert!(oa.is_none());
        assert_eq!(ctx2.last_char_kind, LastCharKind::Ascii);
        let _ = c.key(&mut ctx2, XK_SHIFT_R, SHIFT_R_CODE, 0, false, 0, b"kate");
        let (fm2, _) = c.key(&mut ctx2, XK_SHIFT_R, SHIFT_R_CODE, 0, true, 0, b"kate");
        assert!(fm2 & MODE != 0 && !ctx2.ascii());

        let (_, _) = c.key(&mut ctx2, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert_eq!(ctx2.last_char_kind, LastCharKind::Ascii, "normal took_over with empty commit must preserve Ascii");
        let (_, oc) = c.key(&mut ctx2, 0xff0d, 28 + 8, 0, false, 0, b"kate");
        assert_eq!(String::from_utf16(&oc.unwrap().commit).unwrap(), " 測試");
        assert_eq!(ctx2.last_char_kind, LastCharKind::Han);

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn ctrl_semicolon_clipboard_vs_ctrl_shift_semicolon_and_mid_composition() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        const SEMI_SYM: u32 = b';' as u32;
        const COLON_SYM: u32 = b':' as u32;
        const SEMI_CODE: u32 = 39 + 8;
        const RET_SYM: u32 = 0xff0d;
        const RET_CODE: u32 = 28 + 8;

        // (a) Disconnected with a spawnable fake engine: idle plain Ctrl+; and idle CapsLock + Ctrl+;
        //     must stay local passthrough without connecting or spawning, and reset last_char_kind.
        let xdg_idle = temp_xdg("ctrl-semi-idle");
        let sock_absent = xdg_idle.join("absent.sock");
        let fake_engine = xdg_idle.join("fake-engine");
        std::fs::write(&fake_engine, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_engine, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut c_idle = client_with_sock_and_xdg(&sock_absent, fake_engine, true, &xdg_idle);
        let mut ctx_idle = c_idle.new_ctx();
        for states in [ks::CTRL, ks::CTRL | ks::CAPS] {
            ctx_idle.last_char_kind = LastCharKind::Han;
            let (f, o) = c_idle.key(&mut ctx_idle, SEMI_SYM, SEMI_CODE, states, false, 0, b"kate");
            assert_eq!(f, PASS, "idle Ctrl+; states={states:#x} must pass through locally");
            assert!(o.is_none());
            assert!(!c_idle.connected() && c_idle.child().is_none(), "must not connect or spawn");
            assert_eq!(ctx_idle.last_char_kind, LastCharKind::Unknown);
        }
        drop(c_idle);
        std::fs::remove_dir_all(&xdg_idle).unwrap();

        // (b) Connected to a mock server: idle Ctrl+Shift+; reaches the core, idle plain / CapsLock Ctrl+;
        //     never reaches the server, mid-composition Ctrl+; reaches the core, and CAP_PASSWORD blocks Ctrl+Shift+;.
        let xdg = temp_xdg("ctrl-semi-fwd");
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let cfg = ClientConfig { ctrl_punct: true, ctrl_punct_mode: 1, shift_toggle: false, ..ClientConfig::default() };
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg);
            let mut seen: Vec<(u32, u32, u32)> = Vec::new();
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if let ClientMsg::Key { key, .. } = m {
                    seen.push((key.kind, key.ch, key.modifiers));
                    let out = match seen.len() {
                        // 1: idle Ctrl+Shift+; -> preedit "："
                        1 => out_for(1, "："),
                        // 2: Return -> commit "："
                        2 => {
                            let mut o = out_for(1, "");
                            o.commit = "：".encode_utf16().collect();
                            o
                        }
                        // 3: 'h' -> composing "測"
                        3 => out_for(1, "測"),
                        // 4: mid-composition Ctrl+; -> preedit "測；"
                        _ => out_for(1, "測；"),
                    };
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out));
                }
            }
            seen
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();

        // Idle Ctrl+Shift+; forwards to core.
        let (f1, o1) = c.key(&mut ctx, COLON_SYM, SEMI_CODE, ks::CTRL | ks::SHIFT, false, 0, b"kate");
        assert_eq!(f1 & (EAT | APPLY), EAT | APPLY);
        assert_eq!(String::from_utf16(&o1.unwrap().preedit).unwrap(), "：");
        assert!(ctx.composing());

        // Return commits and returns to idle.
        let (f2, o2) = c.key(&mut ctx, RET_SYM, RET_CODE, 0, false, 0, b"kate");
        assert_eq!(f2 & (EAT | APPLY), EAT | APPLY);
        assert_eq!(String::from_utf16(&o2.unwrap().commit).unwrap(), "：");
        assert!(!ctx.composing());

        // While connected and idle: plain Ctrl+; and CapsLock + Ctrl+; stay local (never sent to server).
        for states in [ks::CTRL, ks::CTRL | ks::CAPS] {
            ctx.last_char_kind = LastCharKind::Han;
            let (f, o) = c.key(&mut ctx, SEMI_SYM, SEMI_CODE, states, false, 0, b"kate");
            assert_eq!(f, PASS);
            assert!(o.is_none());
            assert_eq!(ctx.last_char_kind, LastCharKind::Unknown);
        }

        // Under CAP_PASSWORD: even Ctrl+Shift+; must stay passthrough and never reach the server.
        let (fpw, opw) = c.key(&mut ctx, COLON_SYM, SEMI_CODE, ks::CTRL | ks::SHIFT, false, CAP_PASSWORD, b"kate");
        assert_eq!(fpw, PASS);
        assert!(opw.is_none());

        // Mid-composition Ctrl+; forwards to core.
        let (f3, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert_eq!(f3 & (EAT | APPLY), EAT | APPLY);
        assert!(ctx.composing());
        let (f4, o4) = c.key(&mut ctx, SEMI_SYM, SEMI_CODE, ks::CTRL, false, 0, b"kate");
        assert_eq!(f4 & (EAT | APPLY), EAT | APPLY);
        assert_eq!(String::from_utf16(&o4.unwrap().preedit).unwrap(), "測；");

        drop(c);
        let seen = server.join().unwrap();
        assert_eq!(
            seen,
            vec![
                (keys::KIND_CHAR, u32::from(';'), keys::MOD_CONTROL | keys::MOD_SHIFT),
                (3, 0, 0),
                (keys::KIND_CHAR, u32::from('h'), 0),
                (keys::KIND_CHAR, u32::from(';'), keys::MOD_CONTROL),
            ]
        );
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    // ---- SimplifiedOutput regression tests (LINUX-PARITY-4, SEC-02 & SEC-05) ----

    /// Holds every background settings write until one `()` is sent for it. A write that is refused at once can fail before the
    /// toggle that queued it returns; the toggle then rolls back within the same call, and its optimistic value is never seen.
    /// Declare it after the client: dropped first, it lets the writer finish, so a failed assertion does not hang the join.
    fn hold_writes(c: &Client) -> std::sync::mpsc::Sender<()> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let rx = Mutex::new(rx);
        *c.writer.hooks.on_before_write.lock().unwrap() = Some(Box::new(move || {
            let _ = rx.lock().unwrap().recv();
        }));
        tx
    }

    #[test]
    fn simplified_slot4_failure_rolls_back_immediately_and_does_not_spin_quick_settings() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;

        let xdg = temp_xdg("simp-fail");
        let bdir = xdg.join("bopomola");
        std::fs::create_dir_all(&bdir).unwrap();
        std::fs::set_permissions(&bdir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let real = xdg.join("real.conf");
        std::fs::write(&real, "SimplifiedOutput=0\n").unwrap();
        let conf = bdir.join("settings.conf");
        std::os::unix::fs::symlink(&real, &conf).unwrap();

        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let cfg = ClientConfig { config_gen: 1, simplified_output: false, ..ClientConfig::default() };
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg);
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for(1, "")));
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let allow_write = hold_writes(&c);
        let (tx_cleared, rx_cleared) = mpsc::channel();
        let cleared_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cc = Arc::clone(&cleared_count);
        *c.writer.hooks.on_in_flight_cleared.lock().unwrap() = Some(Box::new(move || {
            cc.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            let _ = tx_cleared.send(());
        }));

        let mut ctx = c.new_ctx();
        // Connect first (config_gen = 1, simplified_output = false).
        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(c.connected() && !c.simplified_output());

        // (1) Toggle -> optimistic true; background write fails on symlink settings.conf -> failed_slots[4] = true.
        let ft = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(ft & SIMPLIFIED != 0 && c.simplified_output());
        allow_write.send(()).unwrap();
        rx_cleared.recv_timeout(Duration::from_secs(5)).expect("slot 4 write finished");
        assert_eq!(cleared_count.load(std::sync::atomic::Ordering::Acquire), 1);

        // (3) settings_apply_async(prev, prev) must NOT wake the writer on failed_slots[4] (`failed_slots[..4]`).
        let qs = c.settings_read();
        assert_eq!(qs, QuickSettings::from_settings(&sf::parse("")), "the symlink is refused, and nothing was read before it");
        assert!(c.settings_apply_async(qs, qs));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(cleared_count.load(std::sync::atomic::Ordering::Acquire), 1, "failed_slots[4] must not spin quick settings");

        // (1) Next tick / key / release while connected with unchanged config_gen rolls back immediately and emits SIMPLIFIED.
        let (ftick, _) = c.tick(&mut ctx);
        assert!(ftick & SIMPLIFIED != 0, "tick must emit SIMPLIFIED on failed slot 4 rollback");
        assert!(!c.simplified_output(), "simplified_output rolled back to false");
        assert!(c.simplified_settle_until_ms.is_none());

        // Same test for key() path: toggle again -> fails -> key() rolls back with SIMPLIFIED.
        let ft2 = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(ft2 & SIMPLIFIED != 0 && c.simplified_output());
        allow_write.send(()).unwrap();
        rx_cleared.recv_timeout(Duration::from_secs(5)).unwrap();
        let (fkey, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(fkey & SIMPLIFIED != 0 && !c.simplified_output());

        // (2) Click 1 fails -> replace symlink with regular writable file -> Click 2 retries `1` (not `0`)!
        let ft3 = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(ft3 & SIMPLIFIED != 0 && c.simplified_output());
        allow_write.send(()).unwrap();
        rx_cleared.recv_timeout(Duration::from_secs(5)).unwrap();
        // Fix settings.conf before Click 2 (without calling tick/key in between).
        std::fs::remove_file(&conf).unwrap();
        std::fs::write(&conf, "SimplifiedOutput=0\n").unwrap();
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).unwrap();

        let ft4 = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(ft4 & SIMPLIFIED != 0 && c.simplified_output());
        allow_write.send(()).unwrap();
        rx_cleared.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(c);
        server.join().unwrap();

        let persisted = sf::parse(&std::fs::read_to_string(&conf).unwrap());
        assert!(persisted.simplified_output, "second click after failure must retry 1, not write 0");
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn simplified_settle_window_prevents_flicker_and_expiry_reconciles() {
        use std::os::unix::net::UnixListener;

        let xdg = temp_xdg("simp-settle");
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let cfg = ClientConfig { config_gen: 1, simplified_output: false, ..ClientConfig::default() };
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg);
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if matches!(m, ClientMsg::Key { .. }) {
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for(1, "")));
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(c.connected() && !c.simplified_output());

        // Toggle on -> settle window active; stale ClientConfig { simplified_output: false } must NOT flicker back.
        let ft = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(ft & SIMPLIFIED != 0 && c.simplified_output());
        let (f_mid, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert_eq!(f_mid & SIMPLIFIED, 0, "stale engine config during settle window must not flicker");
        assert!(c.simplified_output());

        // Expire the 3 s settle window while engine still reports simplified_output = false: next key reconciles.
        c.simplified_settle_until_ms = Some(0);
        let (f_exp, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(f_exp & SIMPLIFIED != 0, "settle expiry must emit SIMPLIFIED and reconcile");
        assert!(!c.simplified_output());
        assert!(c.simplified_settle_until_ms.is_none());

        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn simplified_external_edit_synced_on_connected_focus_in_and_password_rejected() {
        use std::os::unix::net::UnixListener;

        let xdg = temp_xdg("simp-focus-pw");
        write_conf_xdg(&xdg, &[(ws::VAL_SIMPLIFIED_OUTPUT, 0)]);
        let sock = xdg.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let cfg = ClientConfig { config_gen: 1, simplified_output: false, ..ClientConfig::default() };
            send_welcome_cfg(&mut s, proto::BUILD_HASH, cfg);
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                match m {
                    ClientMsg::Key { .. } => send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for(1, "測"))),
                    ClientMsg::Release { .. } => {}
                    _ => {}
                }
            }
        });

        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        assert!(!c.simplified_output() && !c.config.simplified_output);
        let mut ctx = c.new_ctx();
        let (_, _) = c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(c.connected() && ctx.composing());

        // (6) CAP_PASSWORD mid-composition: returns CLEAR, drops composition, does NOT flip or write settings.conf.
        let f_pw = c.toggle_simplified_output(&mut ctx, CAP_PASSWORD, b"kate");
        assert_eq!(f_pw & CLEAR, CLEAR);
        assert_eq!(f_pw & SIMPLIFIED, 0);
        assert!(!ctx.composing() && !c.simplified_output());

        // (6) Password manager (KeePassXC): returns PASS, does NOT flip or write settings.conf.
        let f_pm = c.toggle_simplified_output(&mut ctx, 0, b"org.keepassxc.KeePassXC");
        assert_eq!(f_pm, PASS);
        assert!(!c.simplified_output());
        assert!(!sf::parse(&std::fs::read_to_string(xdg.join("bopomola/settings.conf")).unwrap()).simplified_output);

        // (5) External edit SimplifiedOutput=1 while connected: focus_in picks it up before any key event (`SEC-05`).
        write_conf_xdg(&xdg, &[(ws::VAL_SIMPLIFIED_OUTPUT, 1)]);
        c.base = Instant::now() - Duration::from_secs(2);
        c.last_scheme_check_ms = 0;
        c.focus_in(&mut ctx, b"kate");
        assert!(c.connected(), "focus_in keeps connection alive");
        assert!(c.simplified_output(), "connected focus_in must sync external SimplifiedOutput=1 from disk");

        // Fresh Client::new_inner initializes both simplified_output and config.simplified_output from disk (`SEC-05`).
        let c2 = client_with_xdg(&xdg);
        assert!(c2.simplified_output() && c2.config.simplified_output);

        drop(c2);
        drop(c);
        server.join().unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    /// A client connected to an engine that has `KeyScheme=0` and `SimplifiedOutput=1`, as the settings file does.
    fn connected_to_scheme_0(tag: &str) -> (PathBuf, PathBuf, Client, Ctx, std::thread::JoinHandle<()>) {
        let xdg = temp_xdg(tag);
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 0), (ws::VAL_SIMPLIFIED_OUTPUT, 1)]);
        let sock = xdg.join("engine.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            send_welcome_cfg(&mut s, proto::BUILD_HASH, ClientConfig { simplified_output: true, ..cfg_for(1, 0, 0) });
            while let Some(f) = read_sock_frame(&mut s) {
                let (seq, m) = proto::decode_client(&f).unwrap();
                if let ClientMsg::Key { .. } = m {
                    send_sock_msg(&mut s, seq, &ServerMsg::Out(out_for(1, "測")));
                }
            }
        });
        let mut c = client_with_sock_and_xdg(&sock, PathBuf::from("/nonexistent"), false, &xdg);
        let mut ctx = c.new_ctx();
        c.key(&mut ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(c.connected() && c.key_scheme == 0 && c.simplified_output());
        let conf = xdg.join("bopomola/settings.conf");
        (xdg, conf, c, ctx, server)
    }

    /// Lets the next `focus_in` look at the file again.
    fn file_check_due(c: &mut Client) {
        c.base = Instant::now() - Duration::from_secs(2);
        c.last_scheme_check_ms = 0;
    }

    #[test]
    fn a_refused_settings_file_changes_nothing_on_focus_in() {
        for how in ["hard link", "NUL", "deleted"] {
            let (xdg, conf, mut c, mut ctx, server) = connected_to_scheme_0("refused");
            match how {
                "hard link" => std::fs::hard_link(&conf, xdg.join("hard")).unwrap(),
                "NUL" => std::fs::write(&conf, b"KeyScheme=1\n\0").unwrap(),
                _ => std::fs::remove_file(&conf).unwrap(),
            }
            file_check_due(&mut c);
            c.focus_in(&mut ctx, b"kate");
            let got = (c.connected(), c.key_scheme, c.simplified_output());
            if how == "deleted" {
                assert_eq!(got, (false, 2, false), "no file: the defaults, as the engine");
            } else {
                assert_eq!(got, (true, 0, true), "{how}: what was in use stays");
            }
            // Without a connection as well.
            c.disconnect();
            file_check_due(&mut c);
            c.focus_in(&mut ctx, b"kate");
            assert_eq!((c.key_scheme, c.simplified_output(), c.config.simplified_output), (got.1, got.2, got.2), "{how}");
            drop(c);
            server.join().unwrap();
            std::fs::remove_dir_all(&xdg).unwrap();
        }
    }

    #[test]
    fn a_failed_toggle_over_a_refused_file_goes_back_to_what_was_in_use() {
        let xdg = temp_xdg("refused-toggle");
        write_conf_xdg(&xdg, &[(ws::VAL_SIMPLIFIED_OUTPUT, 1)]);
        let mut c = client_with_xdg(&xdg);
        let mut ctx = c.new_ctx();
        std::fs::hard_link(xdg.join("bopomola/settings.conf"), xdg.join("hard")).unwrap();
        assert!(c.toggle_simplified_output(&mut ctx, 0, b"kate") & SIMPLIFIED != 0, "premise: it was toggled");
        let by = Instant::now() + Duration::from_secs(5);
        while !c.simplified_output() && Instant::now() < by {
            std::thread::sleep(Duration::from_millis(5));
            c.update(&mut ctx, 0, b"kate");
        }
        assert!(c.simplified_output(), "the write was refused, and the file's refusal is no reason for the default");
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn the_quick_settings_of_a_refused_file_are_not_the_defaults() {
        let xdg = temp_xdg("refused-quick");
        write_conf_xdg(&xdg, &[(ws::VAL_KEY_SCHEME, 0), (ws::VAL_PREDICTION, 0)]);
        let mut c = client_with_xdg(&xdg);
        let conf = xdg.join("bopomola/settings.conf");
        let read = c.settings_read();
        assert_eq!((read.key_scheme, read.prediction), (0, 0));
        let hard = xdg.join("hard");
        std::fs::hard_link(&conf, &hard).unwrap();
        assert_eq!(c.settings_read(), read);
        std::fs::remove_file(&hard).unwrap();

        // A change made in the configuration window meanwhile is written, and what the window showed stays.
        std::fs::write(&conf, b"KeyScheme=1\n\0").unwrap();
        assert_eq!(c.settings_read(), read);
        let next = QuickSettings { rerank: 0, ..read };
        assert!(c.settings_apply_async(read, next));
        written(&c, &conf, "KeyScheme=0\nPrediction=0\nRerank=0\n");
        assert_eq!(c.settings_read(), next);
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    /// Waits for `want` in the file, and until the writer has read it back: it must not meet what the test does to the file next.
    fn written(c: &Client, conf: &std::path::Path, want: &str) {
        let busy = || {
            let g = c.writer.shared.0.lock().unwrap();
            g.pending.iter().chain(&g.in_flight).any(Option::is_some)
        };
        let by = Instant::now() + Duration::from_secs(5);
        while busy() || std::fs::read(conf).unwrap_or_default() != want.as_bytes() {
            assert!(Instant::now() < by, "{want:?} not written: {:?}", std::fs::read(conf));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_change_over_a_file_with_broken_content_keeps_every_setting_in_use() {
        let xdg = temp_xdg("refused-keep");
        let conf = xdg.join("bopomola/settings.conf");
        std::fs::create_dir(xdg.join("bopomola")).unwrap();
        std::fs::write(&conf, "Layout=2\n").unwrap();
        // Read at the start only.
        let mut c = client_with_xdg(&xdg);
        let mut ctx = c.new_ctx();
        std::fs::write(&conf, b"\xFF").unwrap();
        assert!(c.toggle_simplified_output(&mut ctx, 0, b"kate") & SIMPLIFIED != 0);
        written(&c, &conf, "Layout=2\nSimplifiedOutput=1\n");
        // What the client wrote itself counts as well.
        std::fs::write(&conf, b"\xFF").unwrap();
        let q = QuickSettings::from_settings(&sf::parse(""));
        assert!(c.settings_apply_async(q, QuickSettings { rerank: 0, ..q }));
        written(&c, &conf, "Layout=2\nSimplifiedOutput=1\nRerank=0\n");

        // Changed since, and seen when a context took the focus.
        std::fs::write(&conf, "Layout=2\nSimplifiedOutput=1\nPackIt=1\n").unwrap();
        file_check_due(&mut c);
        c.focus_in(&mut ctx, b"kate");
        std::fs::write(&conf, b"\xFF").unwrap();
        assert!(c.settings_apply_async(q, QuickSettings { prediction: 0, ..q }));
        written(&c, &conf, "Layout=2\nSimplifiedOutput=1\nPackIt=1\nPrediction=0\n");
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn settings_apply_writes_nothing_out_of_range_or_through_a_symlink() {
        let xdg = temp_xdg("apply-hostile");
        let mut c = client_with_xdg(&xdg);
        let prev = c.settings_read();
        let max = QuickSettings { key_scheme: u32::MAX, prediction: u32::MAX, rerank: u32::MAX, candidate_vertical: u32::MAX };
        assert!(!c.settings_apply_async(prev, max));
        assert!(!xdg.join("bopomola").exists());

        std::fs::create_dir(xdg.join("bopomola")).unwrap();
        let target = xdg.join("target");
        std::fs::write(&target, b"KeyScheme=2\n").unwrap();
        std::os::unix::fs::symlink(&target, xdg.join("bopomola/settings.conf")).unwrap();
        assert!(c.settings_apply_async(prev, QuickSettings { key_scheme: 0, ..prev }));
        let by = Instant::now() + Duration::from_secs(5);
        while !c.writer.shared.0.lock().unwrap().failed_slots[0] {
            assert!(Instant::now() < by, "the refused write was not recorded");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"KeyScheme=2\n");
        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn browser_program_classification_matches_binaries_desktop_and_flatpak_and_rejects_bad() {
        for ok in [
            b"chrome".as_slice(),
            b"google-chrome",
            b"google-chrome-stable",
            b"google-chrome-beta",
            b"google-chrome-unstable",
            b"chromium",
            b"chromium-browser",
            b"microsoft-edge",
            b"microsoft-edge-stable",
            b"microsoft-edge-beta",
            b"microsoft-edge-dev",
            b"brave",
            b"brave-browser",
            b"vivaldi",
            b"vivaldi-bin",
            b"opera",
            b"firefox",
            b"firefox-esr",
            b"zen",
            b"zen-bin",
            b"zen-browser",
            b"arc",
            b"com.google.chrome",
            b"org.chromium.chromium",
            b"com.brave.browser",
            b"com.microsoft.edge",
            b"com.vivaldi.vivaldi",
            b"com.opera.opera",
            b"org.mozilla.firefox",
            b"app.zen_browser.zen",
            b"/usr/bin/google-chrome",
            b"C:\\Program Files\\firefox.desktop",
            b"firefox.desktop",
            b"ORG.MOZILLA.FIREFOX.DESKTOP",
            b"Com.Google.Chrome",
        ] {
            assert!(is_browser_program(ok), "expected browser: {:?}", String::from_utf8_lossy(ok));
        }

        for bad in [
            b"".as_slice(),
            b"kate",
            b"konsole",
            b"code",
            b".desktop",
            b"/usr/bin/firefox/",
            b"firefox\x00",
            b"firefox\n",
            "firefox\u{2028}".as_bytes(),
            "firefox\u{2029}".as_bytes(),
            "火狐.desktop".as_bytes(),
            "火狐".as_bytes(),
            b"\xff\xfe",
            b"firefox\xff",
        ] {
            assert!(!is_browser_program(bad), "expected non-browser: {:?}", bad);
        }
    }

    #[test]
    fn simplified_hotkey_toggles_suppresses_repeat_preserves_state_and_rolls_back_on_error() {
        use std::os::unix::fs::PermissionsExt;

        const CTRL_L: (u32, u32) = (0xffe3, 29 + 8);
        const ALT_L: (u32, u32) = (0xffe9, 56 + 8);
        const META_L: (u32, u32) = (0xffe7, 56 + 8);
        const G_KEY: (u32, u32) = (0x0067, 34 + 8);
        const SHIFT_L: (u32, u32) = (0xffe1, 42 + 8);
        const CA: u32 = ks::CTRL | ks::ALT;

        let xdg = temp_xdg("simp-hotkey");
        let mut c = client_with_xdg(&xdg);
        let mut ctx = c.new_ctx();
        c.focus_in(&mut ctx, b"kate");
        assert!(!c.simplified_output());

        // Set up CjkSpacing `Han` state and English mode to confirm both are preserved across `Control_L -> Alt_L -> g`.
        ctx.last_char_kind = LastCharKind::Han;
        ctx.ascii = true;

        let (f_ctrl, _) = c.key(&mut ctx, CTRL_L.0, CTRL_L.1, 0, false, 0, b"kate");
        assert_eq!(f_ctrl, PASS);
        assert_eq!(ctx.last_char_kind, LastCharKind::Han);
        let (f_alt, _) = c.key(&mut ctx, ALT_L.0, ALT_L.1, ks::CTRL, false, 0, b"kate");
        assert_eq!(f_alt, PASS);
        assert_eq!(ctx.last_char_kind, LastCharKind::Han);

        // Initial Ctrl+Alt+G press: toggles `false -> true`, emits `EAT | SIMPLIFIED`, keeps `config.simplified_output == false` (`SEC-05`).
        let (f1, o1) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA, false, 0, b"kate");
        assert_eq!(f1 & (EAT | SIMPLIFIED), EAT | SIMPLIFIED);
        assert!(o1.is_none());
        assert!(c.simplified_output());
        assert!(!c.config.simplified_output, "config.simplified_output must stay intact for rollback (SEC-05)");
        assert_eq!(ctx.last_char_kind, LastCharKind::Han);
        assert!(ctx.ascii);

        // Repeat while held (both without and with ks::REPEAT): eats key without double-toggling.
        let (f_rep1, _) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA, false, 0, b"kate");
        assert_eq!(f_rep1, EAT);
        assert!(c.simplified_output());
        let (f_rep2, _) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA | ks::REPEAT, false, 0, b"kate");
        assert_eq!(f_rep2, EAT);
        assert!(c.simplified_output());

        // Release Meta_L clears held latch (`SEC-05`), allowing next press to toggle back off.
        let (f_rel, _) = c.key(&mut ctx, META_L.0, META_L.1, CA, true, 0, b"kate");
        assert_eq!(f_rel, PASS);
        assert!(!ctx.simplified_hotkey_held);
        let (f2, _) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA, false, 0, b"kate");
        assert_eq!(f2 & (EAT | SIMPLIFIED), EAT | SIMPLIFIED);
        assert!(!c.simplified_output());

        // CAP_PASSWORD clears held latch and passes through untouched without flipping.
        assert!(ctx.simplified_hotkey_held);
        let (f_pw, _) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA, false, CAP_PASSWORD, b"kate");
        assert_eq!(f_pw, PASS);
        assert!(!ctx.simplified_hotkey_held);
        assert!(!c.simplified_output());

        // Password manager KeePassXC also passes through untouched.
        let (f_pm, _) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA, false, 0, b"org.keepassxc.KeePassXC");
        assert_eq!(f_pm, PASS);
        assert!(!c.simplified_output());

        // Shift press clears held latch (`SEC-05`).
        let (f3, _) = c.key(&mut ctx, G_KEY.0, G_KEY.1, CA, false, 0, b"kate");
        assert_eq!(f3 & (EAT | SIMPLIFIED), EAT | SIMPLIFIED);
        assert!(ctx.simplified_hotkey_held);
        let _ = c.key(&mut ctx, SHIFT_L.0, SHIFT_L.1, 0, false, 0, b"kate");
        assert!(!ctx.simplified_hotkey_held);
        let _ = c.key(&mut ctx, SHIFT_L.0, SHIFT_L.1, 0, true, 0, b"kate");

        // Flush settings.conf by dropping `c`, verify persisted SimplifiedOutput=1.
        drop(c);
        let conf_path = xdg.join("bopomola/settings.conf");
        assert!(sf::parse(&std::fs::read_to_string(&conf_path).unwrap()).simplified_output);

        // Rollback on slot-4 write failure: make `bopomola` dir group-writable (`0o770`) so `sf::write_with` refuses it.
        std::fs::set_permissions(xdg.join("bopomola"), std::fs::Permissions::from_mode(0o770)).unwrap();
        let mut c2 = client_with_xdg(&xdg);
        let mut ctx2 = c2.new_ctx();
        c2.focus_in(&mut ctx2, b"kate");
        assert!(c2.simplified_output());
        let allow_write = hold_writes(&c2);
        let (ft, _) = c2.key(&mut ctx2, G_KEY.0, G_KEY.1, CA, false, 0, b"kate");
        assert_eq!(ft & (EAT | SIMPLIFIED), EAT | SIMPLIFIED);
        assert!(!c2.simplified_output());
        allow_write.send(()).unwrap();
        // Wait until worker records failure on slot 4.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let g = c2.writer.shared.0.lock().unwrap();
            if g.failed_slots[SLOT_SIMPLIFIED] && g.in_flight[SLOT_SIMPLIFIED].is_none() {
                break;
            }
            drop(g);
            std::thread::sleep(Duration::from_millis(10));
        }
        let f_reconcile = c2.update(&mut ctx2, 0, b"kate");
        assert!(f_reconcile & SIMPLIFIED != 0, "failed slot-4 write must roll back and emit SIMPLIFIED");
        assert!(c2.simplified_output(), "rolled back to persisted true");
        drop(c2);
        std::fs::set_permissions(xdg.join("bopomola"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn simplified_rapid_double_toggle_ignores_stale_intermediate_gen_and_converges() {
        let xdg = temp_xdg("simp-dbl");
        let mut c = client_with_xdg(&xdg);
        let mut ctx = c.new_ctx();
        c.focus_in(&mut ctx, b"kate");
        c.sync_engine_config(ClientConfig { config_gen: 1, simplified_output: false, ..ClientConfig::default() });
        assert!(!c.simplified_output());

        // Rapid double-toggle: false -> true -> false before client receives gen 2 (true).
        let _ = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(c.simplified_output());
        let _ = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(!c.simplified_output());

        // Wait until writer drains slot 4 so we exercise engine-side reload lag specifically.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && c.simplified_slot_busy() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!c.simplified_slot_busy());

        // Stale intermediate engine reload (`gen=2, simplified_output=true` from toggle #1) must NOT clobber `false`.
        c.sync_engine_config(ClientConfig { config_gen: 2, simplified_output: true, ..ClientConfig::default() });
        assert!(!c.simplified_output(), "stale intermediate gen=2 must not overwrite pending local false");
        assert!(c.simplified_settle_until_ms.is_some());

        // Final reload (`gen=3, simplified_output=false`) converges and clears settle window.
        c.sync_engine_config(ClientConfig { config_gen: 3, simplified_output: false, ..ClientConfig::default() });
        assert!(!c.simplified_output());
        assert!(c.simplified_settle_until_ms.is_none());

        // If an external editor genuinely overrides during settle window, expiry still converges to engine truth.
        let _ = c.toggle_simplified_output(&mut ctx, 0, b"kate");
        assert!(c.simplified_output());
        c.simplified_settle_until_ms = Some(0);
        c.sync_engine_config(ClientConfig { config_gen: 4, simplified_output: false, ..ClientConfig::default() });
        assert!(!c.simplified_output());
        assert!(c.simplified_settle_until_ms.is_none());

        drop(c);
        std::fs::remove_dir_all(&xdg).unwrap();
    }

    #[test]
    fn browser_first_syllable_hides_passive_one_syllable_row_only() {
        let mut cfg = ClientConfig {
            layout: 0,
            prediction: true,
            browser_first_syllable: true,
            abbreviation: false,
            ..ClientConfig::default()
        };
        let passive_one = || Out {
            preedit: "測".encode_utf16().collect(),
            candidate_selected: -1,
            candidate_total: 2,
            candidates: vec!["測試".encode_utf16().collect(), "測驗".encode_utf16().collect()],
            ..out_for(1, "測")
        };

        // 1-syllable passive row on browser -> hidden.
        let mut o = passive_one();
        apply_browser_first_syllable(&cfg, true, true, &mut o);
        assert!(o.candidates.is_empty() && o.candidate_total == 0);

        // Non-browser -> kept.
        let mut o = passive_one();
        apply_browser_first_syllable(&cfg, false, true, &mut o);
        assert_eq!(o.candidates.len(), 2);
        assert_eq!(o.candidate_total, 2);

        // Unsynced config -> kept.
        let mut o = passive_one();
        apply_browser_first_syllable(&cfg, true, false, &mut o);
        assert_eq!(o.candidates.len(), 2);

        // Open candidate window (candidate_selected >= 0) -> kept.
        let mut o = passive_one();
        o.candidate_selected = 0;
        apply_browser_first_syllable(&cfg, true, true, &mut o);
        assert_eq!(o.candidates.len(), 2);

        // 2-syllable passive row -> kept.
        let mut o = passive_one();
        o.preedit = "測試".encode_utf16().collect();
        apply_browser_first_syllable(&cfg, true, true, &mut o);
        assert_eq!(o.candidates.len(), 2);

        // Abbreviation=1 -> kept.
        cfg.abbreviation = true;
        let mut o = passive_one();
        apply_browser_first_syllable(&cfg, true, true, &mut o);
        assert_eq!(o.candidates.len(), 2);
        cfg.abbreviation = false;

        // Layout >= 2 -> kept.
        for layout in [2u8, 3] {
            cfg.layout = layout;
            let mut o = passive_one();
            apply_browser_first_syllable(&cfg, true, true, &mut o);
            assert_eq!(o.candidates.len(), 2);
        }
    }
}
