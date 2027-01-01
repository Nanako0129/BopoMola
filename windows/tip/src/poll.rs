//! When the text service asks the host for the result of the semantic rerank, and what it does with the answer (docs/spec/windows-tip.md §5.4, §5.6). Pure:
//! no TSF, no pipe, no clock of its own, so it is built and tested on every platform. `tip.rs` owns the timer and the edit sessions and gives this module the
//! world through `Port`; the tests give it a simulated host and document.
//!
//! - `Poller`: the timer's state. The answer to a key that carries the pending flag arms it for `WINDOW_MS`; every key answer starts that span again, an answer
//!   to a poll never does. It stops when the composition ends or the focus leaves (`ended`), when an answer says nothing is pending, when the span runs out,
//!   and after one poll that timed out (until the next key answer with the flag). The next key alone never stops it: a key that does not decode again
//!   keeps the job valid (`shanjie.h`).
//! - A tick (`tick`) only asks for an asynchronous edit session and notes the generation and the composition of that moment. The session (`session`) checks
//!   both again before it sends anything, asks, and writes the snapshot in the same session, so the snapshot is never older than the composition it lands in.
//! - `Late`: the answers of polls that timed out before a byte arrived are dropped when they turn up, by their seq.
use crate::timing::{poll_result, EV_KEY_PENDING, EV_POLL, EV_RERANK_SHOWN};
use shanjie_win_proto::{self as proto, ClientConfig, Out};
use std::cell::Cell;
use std::time::{Duration, Instant};

/// How often the timer fires while it is armed.
pub const TICK_MS: u32 = 30;
/// How long after the last key answer with the flag the polls go on.
pub const WINDOW_MS: u64 = 600;
/// How long an in-flight key (composing or idle first key) that hit 0-byte `ERR_TIMEOUT` stays in `PendingKey` recovery mode.
pub const PENDING_KEY_WINDOW_MS: u64 = 5_000;
/// How long an already-shown passive prediction row stays inert (`waiting = true`) when an output has 0 candidates and `pred_pending = true`.
pub const INERTIA_MS: u64 = 100;
/// The deadline of one poll, write and read together (the key's is 500 ms): it runs on the UI thread outside any key.
pub const POLL_MS: u64 = 40;

/// Host process executable basenames covered by `BrowserFirstSyllable` (WIN-W2 §1.3, case-insensitive).
pub const BROWSER_EXES: [&str; 8] = ["chrome.exe", "msedge.exe", "brave.exe", "vivaldi.exe", "opera.exe", "arc.exe", "firefox.exe", "zen.exe"];

/// Case-insensitive match of a host process executable basename against the 8 supported browsers.
pub fn is_browser_exe(basename: &str) -> bool {
    BROWSER_EXES.iter().any(|b| basename.eq_ignore_ascii_case(b))
}

/// `docs/spec/prediction.md` §9.2: at most one syllable in `preedit`, where consecutive Zhuyin symbols (`U+3105..=U+3129`)
/// and tones (`ˊ U+02CA`, `ˇ U+02C7`, `ˋ U+02CB`, `˙ U+02D9`) count as one unit and any other scalar counts as one.
/// When `unfinished` names a valid non-empty UTF-16 range inside `preedit` that does not split a surrogate pair,
/// that entire span counts as one non-Zhuyin unit (mirroring macOS `Shell.singleSyllable` so raw-key preedit like
/// `"su"` counts as one syllable). Any unpaired UTF-16 surrogate in `preedit` returns `false`.
pub fn single_syllable(preedit: &[u16], unfinished: Option<(u32, u32)>) -> bool {
    let is_high = |u: u16| (0xD800..=0xDBFF).contains(&u);
    let is_low = |u: u16| (0xDC00..=0xDFFF).contains(&u);

    let span = unfinished.and_then(|(s, l)| {
        if l == 0 {
            return None;
        }
        let start = usize::try_from(s).ok()?;
        let len = usize::try_from(l).ok()?;
        let end = start.checked_add(len)?;
        if end > preedit.len() {
            return None;
        }
        // Reject ranges that cut through a UTF-16 surrogate pair.
        if start > 0 && is_high(preedit[start - 1]) && is_low(preedit[start]) {
            return None;
        }
        if end < preedit.len() && is_high(preedit[end - 1]) && is_low(preedit[end]) {
            return None;
        }
        Some((start, end))
    });

    fn scan(slice: &[u16], count: &mut u32, in_zhuyin: &mut bool) -> bool {
        for r in char::decode_utf16(slice.iter().copied()) {
            let Ok(ch) = r else { return false };
            let u = ch as u32;
            let zhuyin = matches!(u, 0x3105..=0x3129 | 0x02CA | 0x02C7 | 0x02CB | 0x02D9);
            if !zhuyin || !*in_zhuyin {
                *count += 1;
                if *count > 1 {
                    return false;
                }
            }
            *in_zhuyin = zhuyin;
        }
        true
    }

    let mut count = 0u32;
    let mut in_zhuyin = false;
    if let Some((start, end)) = span {
        if !scan(&preedit[..start], &mut count, &mut in_zhuyin) {
            return false;
        }
        // Unpaired surrogates inside the span still fail validation (matching UTF-8 String semantics on macOS).
        if !char::decode_utf16(preedit[start..end].iter().copied()).all(|r| r.is_ok()) {
            return false;
        }
        count += 1;
        if count > 1 {
            return false;
        }
        in_zhuyin = false;
        scan(&preedit[end..], &mut count, &mut in_zhuyin)
    } else {
        scan(preedit, &mut count, &mut in_zhuyin)
    }
}

/// Whether `BrowserFirstSyllable` hides a passive prediction row for this `Out` / `Snapshot` (WIN-W2 §1.3, WIN-RAW-PREEDIT).
pub fn hides_first_syllable_row(cfg: &ClientConfig, out: &Out, is_browser: bool) -> bool {
    let unfinished = (out.unfinished_span_utf16_len > 0)
        .then_some((out.unfinished_span_utf16_start, out.unfinished_span_utf16_len));
    !matches!(cfg.layout, 2 | 3)
        && cfg.browser_first_syllable
        && !cfg.abbreviation
        && out.candidate_selected == -1
        && !out.candidates.is_empty()
        && out.english_run_utf16_len == 0
        && is_browser
        && single_syllable(&out.preedit, unfinished)
}

/// What one poll came to.
pub enum Asked {
    /// Rerank or prediction changed the composition/row: all of it as it is now, and the number to hand back with the next poll.
    Snapshot { snap: u64, out: Out, pending: bool, pred_pending: bool },
    Idle { pending: bool, pred_pending: bool },
    /// A job is waiting or running, or the engine was busy.
    Running,
    /// No byte of the answer arrived in time. The connection stays (the late answer is dropped when it comes, `Late`).
    TimedOut,
    /// Anything else: the answer was cut off part-way, was malformed or of the wrong type, the pipe broke. The connection is closed.
    Failed,
}

/// Result of writing a snapshot into the TSF document.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    Failed,
    /// Preedit and cursor matched what is already in the document (passive prediction row snapshot): no `EV_RERANK_SHOWN`.
    Unchanged,
    /// Preedit or cursor changed (semantic rerank applied): records `EV_RERANK_SHOWN`.
    Changed,
}

/// Unified 3-way rule for `(candidates.is_empty(), pred_pending)` shared by key/pick `Out` and `PollResult::Snapshot` (WIN-W2 §1.3).
#[derive(Clone, PartialEq, Eq)]
pub enum RowAction<S> {
    /// `!candidates.is_empty()`: `Some(s)` shows/replaces and clears waiting; `None` (suppressed by password/browser/rect) hides immediately.
    Replace(Option<S>),
    /// `candidates.is_empty() && !pred_pending`: hide immediately and clear waiting.
    Hide,
    /// `candidates.is_empty() && pred_pending`: retain currently shown passive row as inert (`waiting = true`) with 100 ms timer, or hide if none.
    KeepWaitingOrHide,
}

/// Computes the unified 3-way `RowAction` for an `Out` and its captured `Option<S>`.
pub fn row_action_for<S>(out: &Out, show: Option<S>) -> RowAction<S> {
    if !out.candidates.is_empty() {
        RowAction::Replace(show)
    } else if out.pred_pending {
        RowAction::KeepWaitingOrHide
    } else {
        RowAction::Hide
    }
}

/// Effect on the popup window after resolving a `RowAction` against current passive-row visibility.
#[derive(Clone, PartialEq, Eq)]
pub enum ApplyEffect<S> {
    Show(S),
    RetainInert,
    Hide,
}

/// Generation-guarded UI presentation queue + 100 ms inertia state machine (pure, cross-platform).
pub struct Presentation<S> {
    gen: u64,
    /// How many rows were queued so far (`stamp`).
    queued: u64,
    pending: Option<(u64, RowAction<S>)>,
    /// When the row that was kept, or a hint that passes (`hide_at`), goes away.
    inertia_until_ms: Option<u64>,
}

impl<S> Default for Presentation<S> {
    fn default() -> Self {
        Self { gen: 0, queued: 0, pending: None, inertia_until_ms: None }
    }
}

/// Outcome of checking the 100 ms inertia deadline on a `WM_TIMER` wakeup (WIN-W2 §1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InertiaCheck {
    /// No inertia window is armed.
    Inactive,
    /// Timer fired early relative to QPC `Instant::now()`; re-arm for the remaining milliseconds.
    Remaining(u64),
    /// Deadline reached; hide the retained inert prediction row.
    Expired,
}

impl<S> Presentation<S> {
    pub fn generation(&self) -> u64 {
        self.gen
    }

    /// Changes with the generation and with every row that is queued, also one that was drawn since.
    pub fn stamp(&self) -> (u64, u64) {
        (self.gen, self.queued)
    }

    /// Advances the generation and drops any queued deferred poll presentation.
    pub fn invalidate(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        self.pending = None;
    }

    pub fn clear_inertia(&mut self) {
        self.inertia_until_ms = None;
    }

    /// What is shown now goes away at `until_ms`, unless something is shown or hidden before that.
    pub fn hide_at(&mut self, until_ms: u64) {
        self.inertia_until_ms = Some(until_ms);
    }

    pub fn inertia_armed(&self) -> bool {
        self.inertia_until_ms.is_some()
    }

    /// Queues a deferred presentation from `PollSession` only if `expected_gen` is still current.
    pub fn schedule(&mut self, expected_gen: u64, action: RowAction<S>) -> bool {
        if expected_gen != self.gen {
            return false;
        }
        self.pending = Some((expected_gen, action));
        self.queued = self.queued.wrapping_add(1);
        true
    }

    /// Whether `take_due` would give a row: one is queued and its generation is still current.
    pub fn has_due(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.0 == self.gen)
    }

    /// Takes the queued deferred presentation on the UI timer tick iff its generation is still current.
    pub fn take_due(&mut self) -> Option<RowAction<S>> {
        let (g, action) = self.pending.take()?;
        (g == self.gen).then_some(action)
    }

    /// Resolves a `RowAction` against `passive_shown` and updates the 100 ms inertia deadline.
    pub fn resolve(&mut self, action: RowAction<S>, passive_shown: bool, now_ms: u64) -> ApplyEffect<S> {
        match action {
            RowAction::Replace(Some(s)) => {
                self.inertia_until_ms = None;
                ApplyEffect::Show(s)
            }
            RowAction::Replace(None) | RowAction::Hide => {
                self.inertia_until_ms = None;
                ApplyEffect::Hide
            }
            RowAction::KeepWaitingOrHide => {
                if passive_shown {
                    self.inertia_until_ms = Some(now_ms + INERTIA_MS);
                    ApplyEffect::RetainInert
                } else {
                    self.inertia_until_ms = None;
                    ApplyEffect::Hide
                }
            }
        }
    }

    /// Checks the 100 ms inertia deadline: clears and returns `Expired` once `now_ms >= until`,
    /// or returns `Remaining(until - now_ms)` so the caller can re-arm a Win32 timer that fired early.
    pub fn inertia_check(&mut self, now_ms: u64) -> InertiaCheck {
        match self.inertia_until_ms {
            Some(until) if now_ms >= until => {
                self.inertia_until_ms = None;
                InertiaCheck::Expired
            }
            Some(until) => InertiaCheck::Remaining(until - now_ms),
            None => InertiaCheck::Inactive,
        }
    }

    /// Returns `true` when the 100 ms inertia window has expired and clears the deadline.
    #[cfg(test)]
    pub fn inertia_expired(&mut self, now_ms: u64) -> bool {
        self.inertia_check(now_ms) == InertiaCheck::Expired
    }
}

thread_local! {
    // `Cell<u32>` with a constant start: no destructor, so a thread that ends leaves nothing to run in this module (docs/spec/windows-tip.md §3.13).
    static OWN: Cell<u32> = const { Cell::new(0) };
    static SESSION: Cell<u32> = const { Cell::new(0) };
    static WINDOW: Cell<u32> = const { Cell::new(0) };
}
const _: () = assert!(!std::mem::needs_drop::<Cell<u32>>());

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Plain,
    Session,
    OwnWindow,
}

/// One layer of this text service's own code on the thread's stack, counted while the value lives (docs/spec/windows-tip.md §5.4). An App may run its message
/// loop inside any call we make to it, so our timer or a ring can arrive while an outer layer is half done: what may then be done depends on these counts. It
/// is made outside the panic guards, so nothing here panics, and it counts down during a panic too.
pub struct Frame {
    kind: FrameKind,
}

impl Frame {
    /// A sink, a timer, a drawn row.
    pub fn enter() -> Frame {
        Frame::of(FrameKind::Plain)
    }
    /// An edit session.
    pub fn session() -> Frame {
        Frame::of(FrameKind::Session)
    }
    /// A click on a window of ours: the thread may have another DPI awareness than its own meanwhile.
    pub fn own_window() -> Frame {
        Frame::of(FrameKind::OwnWindow)
    }

    fn of(kind: FrameKind) -> Frame {
        #[cfg(test)]
        FRAMES_TOUCHED.store(true, std::sync::atomic::Ordering::SeqCst);
        Frame::add(kind, true);
        Frame { kind }
    }

    fn add(kind: FrameKind, up: bool) {
        let step = |c: &Cell<u32>| c.set(if up { c.get().saturating_add(1) } else { c.get().saturating_sub(1) });
        let _ = OWN.try_with(step);
        match kind {
            FrameKind::Plain => {}
            FrameKind::Session => drop(SESSION.try_with(step)),
            FrameKind::OwnWindow => drop(WINDOW.try_with(step)),
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        Frame::add(self.kind, false);
    }
}

/// How many layers of our own code the thread is in. When the count cannot be read it is as high as can be: no ring is taken and no row drawn at once.
pub fn frames() -> u32 {
    OWN.try_with(Cell::get).unwrap_or(u32::MAX)
}

/// Whether one of them is an edit session.
pub fn in_session() -> bool {
    SESSION.try_with(Cell::get).map_or(true, |n| n > 0)
}

/// Whether one of them is a click on a window of ours.
pub fn in_own_window() -> bool {
    WINDOW.try_with(Cell::get).map_or(true, |n| n > 0)
}

#[cfg(test)]
static FRAMES_TOUCHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tests of the secure mode, in a process of their own: whether any `Frame` was made in it.
#[cfg(test)]
pub fn frames_touched() -> bool {
    FRAMES_TOUCHED.load(std::sync::atomic::Ordering::SeqCst)
}

/// The kinds of input `choice_waits` asks `GetQueueStatus` for: keys, and mouse buttons, touch and pen.
pub const QS_KEY: u32 = 1;
pub const QS_POINT: u32 = 0x4 | 0x800 | 0x1000;

/// Whether something in the queue was meant for the screen as it is, so that no row may change before it is handled. A click, always: which window gets it is
/// decided when it is taken from the queue, so a row that goes, changes or appears under the pointer before that would take or lose a click that was not meant for it.
/// A key only while the candidate window is open (`open`): it chooses there. A posted message is handled before the input that was there
/// first, a timer after it, so what a posted message starts has to ask. `status` is `GetQueueStatus` for the kinds it is given: its high word says what is
/// there now. It also counts what it was asked for as seen, so the keys are not asked for when they do not matter.
/// A tick asks again right before it draws: its answer took time, and input may have come meanwhile.
pub fn choice_waits(open: bool, status: impl FnOnce(u32) -> u32) -> bool {
    let kinds = if open { QS_KEY | QS_POINT } else { QS_POINT };
    (status(kinds) >> 16) & kinds != 0
}

/// What becomes of a ring. The numbers are the two columns of event 93.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ring {
    Run = 0,
    NotArmed = 2,
    Busy = 3,
    TooSoon = 4,
}

/// The shortest time in which three ticks may be run by rings: whoever posts the message without end gets no more than two ticks in it.
pub const RING_SPAN: Duration = Duration::from_millis(10);

/// When a thread's last two rings ran. It has a clock of its own: `timing::now_us` stands still in a build without the feature.
#[derive(Clone, Copy, Default)]
pub struct BellGate {
    last: Option<Instant>,
    before: Option<Instant>,
}

impl BellGate {
    pub const fn new() -> BellGate {
        BellGate { last: None, before: None }
    }

    /// Whether a ring at `now` runs a tick. `armed`: whether the thread waits for an answer to a poll, `None` when its `Poller` is in use further out. `frames`:
    /// the layers of our own code the ring arrived in. `choosing`: whether a click, or with the candidate window open a key, is still in the queue (`choice_waits`); the
    /// posted message comes before it, and the user would choose from a row they have not seen. It is asked last but for the rate, since the answer marks the
    /// queue's input as seen. A dropped ring costs nothing but time (the timer asks 30 ms later at most) and does not count as one that ran.
    pub fn ring(&mut self, armed: Option<bool>, frames: u32, choosing: impl FnOnce() -> bool, now: Instant) -> Ring {
        match armed {
            None => return Ring::Busy,
            Some(false) => return Ring::NotArmed,
            Some(true) => {}
        }
        if frames != 0 || choosing() {
            return Ring::Busy;
        }
        if self.before.is_some_and(|t| now.saturating_duration_since(t) < RING_SPAN) {
            return Ring::TooSoon;
        }
        (self.before, self.last) = (self.last, Some(now));
        Ring::Run
    }
}
const _: () = assert!(!std::mem::needs_drop::<Cell<BellGate>>());

/// The world as one asynchronous edit session sees it.
pub trait Port {
    /// The composition this text service has open, by identity (its interface pointer); `None`: none.
    fn comp(&self) -> Option<usize>;
    /// The clock of the timing file (µs); 0 in a build without it.
    fn now_us(&self) -> u64;
    /// Sends one poll that confirms snapshot `acked` (0: none) and reads its answer.
    fn ask(&mut self, acked: u64) -> Asked;
    /// Updates text/underline/caret if changed (`Changed` / `Unchanged`), or `Failed` if the document refused.
    fn write(&mut self, out: &Out) -> WriteOutcome;
    /// Captures and schedules UI presentation for a valid `Snapshot` inside the edit session.
    fn on_snapshot(&mut self, out: &Out);
    /// Notifies UI presentation when `Idle` arrives (e.g. hides an inert retained row if `!pred_pending`).
    fn on_idle(&mut self, pred_pending: bool);
    /// The host's state for the composition is out of reach or cannot be trusted (docs/spec/windows-tip.md §5.6, first row): the composition ends, its text stays, the connection closes.
    fn give_up(&mut self);
    /// One line of the timing file (numbers only).
    fn record(&mut self, event: u32, a: u64, b: u64);
}

/// What kind of work a `Poller` timer tick is requesting an edit session for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickKind {
    Poll,
    PendingKeyReap,
    PendingKeyExpired,
}

/// A tick's request for an edit session: what was true when it was made.
pub struct Req {
    generation: u64,
    /// `Poller::pending_epoch` then.
    pending_epoch: u64,
    comp: Option<usize>,
    id: u64,
    pub kind: TickKind,
}

#[derive(Default)]
pub struct Poller {
    armed: bool,
    /// The polls stop at this time (ms of the caller's clock).
    until_ms: u64,
    /// Dedicated `PendingKey` recovery deadline (ms); suppresses `ClientMsg::Poll` and ignores `sel_open`.
    pending_key_until_ms: Option<u64>,
    /// Counts the waits for late answers: a session asked for in one never takes the answers of another. A key that joins the wait does not count.
    pending_epoch: u64,
    /// Counts every key, every end of a composition and every change of focus.
    generation: u64,
    /// The number of the last snapshot written into the document; the next poll hands it back.
    acked: u64,
    /// When the last key answer with the flag arrived (µs), until a rerank is on the screen: the start of event 73.
    flagged_us: Option<u64>,
    /// A session was asked for and has not run: no second one is asked for meanwhile.
    asked: Option<u64>,
    requests: u64,
}

impl Poller {
    /// The timer should be running.
    pub fn armed(&self) -> bool {
        self.armed || self.pending_key_until_ms.is_some()
    }

    /// True while `Poller` is in dedicated `PendingKey` timeout-recovery mode.
    pub fn in_pending_key(&self) -> bool {
        self.pending_key_until_ms.is_some()
    }

    /// Enters `PendingKey` recovery mode for `PENDING_KEY_WINDOW_MS`, suppressing `ClientMsg::Poll`.
    pub fn enter_pending_key(&mut self, now_ms: u64) {
        self.generation += 1;
        self.pending_epoch += 1;
        self.pending_key_until_ms = Some(now_ms.saturating_add(PENDING_KEY_WINDOW_MS));
        self.armed = false;
        self.asked = None;
        self.flagged_us = None;
    }

    /// Another key was sent behind the ones in flight: the wait goes on, longer.
    pub fn extend_pending_key(&mut self, now_ms: u64) {
        if let Some(until) = &mut self.pending_key_until_ms {
            *until = (*until).max(now_ms.saturating_add(PENDING_KEY_WINDOW_MS));
        }
    }

    /// Clears `PendingKey` recovery mode and any in-flight session tracking.
    pub fn clear_pending_key(&mut self) {
        self.pending_epoch += 1;
        self.pending_key_until_ms = None;
        self.asked = None;
    }

    /// A key reached this text service (whatever becomes of it): sessions asked for before it must not ask or write.
    /// Preserves `PendingKey` mode.
    pub fn key(&mut self) {
        self.generation += 1;
        self.asked = None;
    }

    /// The host answered a key (or pick) with an `Out`. Clears `PendingKey` mode, then arms the timer when
    /// `rerank_pending || pred_pending`, or stops it when neither is pending. Only `rerank_pending` records
    /// `EV_KEY_PENDING` and sets `flagged_us` for `EV_RERANK_SHOWN` so passive prediction updates never misreport rerank timing (WIN-W2 §1.3).
    pub fn key_answered(&mut self, rerank_pending: bool, pred_pending: bool, now_ms: u64, now_us: u64, record: impl FnOnce(u32, u64, u64)) {
        self.pending_key_until_ms = None;
        if !rerank_pending && !pred_pending {
            return self.stop();
        }
        self.armed = true;
        self.until_ms = now_ms + WINDOW_MS;
        // A session asked for before this key will not ask (its generation is old): the next tick may ask for a new one.
        self.asked = None;
        if rerank_pending {
            self.flagged_us = Some(now_us);
            record(EV_KEY_PENDING, 1, 1);
        } else {
            self.flagged_us = None;
        }
    }

    fn stop(&mut self) {
        self.armed = false;
        self.pending_key_until_ms = None;
        self.flagged_us = None;
        self.asked = None;
    }

    /// A key's own edit session has run with keys still in flight: the next tick may ask again. A session asked for before stays valid; but an app may
    /// have taken that request and never run it, and then nothing else would fetch the answers after the last key.
    pub fn ask_again(&mut self) {
        self.asked = None;
    }

    /// The app refused the edit session a tick asked for: it will not run, so the next tick may ask again.
    pub fn refused(&mut self) {
        self.asked = None;
    }

    /// The composition ended or the focus left.
    pub fn ended(&mut self) {
        self.generation += 1;
        self.pending_epoch += 1;
        self.stop();
    }

    /// Dedicated `PendingKey` tick: does not look at the candidate window or the composition (the answers may open or end one), and
    /// emits `PendingKeyReap` or `PendingKeyExpired` without ever emitting `TickKind::Poll`.
    pub fn tick_pending_key(&mut self, now_ms: u64) -> Option<Req> {
        let deadline = self.pending_key_until_ms?;
        if self.asked.is_some() {
            return None;
        }
        self.requests += 1;
        self.asked = Some(self.requests);
        let kind = if now_ms >= deadline { TickKind::PendingKeyExpired } else { TickKind::PendingKeyReap };
        Some(Req { generation: self.generation, pending_epoch: self.pending_epoch, comp: None, id: self.requests, kind })
    }

    /// Validates an asynchronous `PendingKey` edit session: the wait it was asked in must still be on. Keys that joined it meanwhile, and what the
    /// answers did to the composition, change nothing; that it is still the same context, with keys in flight, is the caller's to check.
    pub fn begin_pending_key_session(&mut self, req: &Req) -> bool {
        if self.asked == Some(req.id) {
            self.asked = None;
        }
        self.pending_key_until_ms.is_some() && self.pending_epoch == req.pending_epoch
    }

    /// The timer fired. `comp`: the open composition; `window`: the candidate window is open (the core applies no rerank then, so nothing is asked).
    /// While `in_pending_key()`, `window` is ignored and only `PendingKeyReap`/`PendingKeyExpired` is emitted.
    pub fn tick(&mut self, now_ms: u64, comp: Option<usize>, window: bool) -> Option<Req> {
        if self.in_pending_key() {
            return self.tick_pending_key(now_ms);
        }
        if !self.armed {
            return None;
        }
        let Some(comp) = comp.filter(|_| now_ms < self.until_ms) else {
            self.stop();
            return None;
        };
        if window || self.asked.is_some() {
            return None;
        }
        self.requests += 1;
        self.asked = Some(self.requests);
        Some(Req { generation: self.generation, pending_epoch: self.pending_epoch, comp: Some(comp), id: self.requests, kind: TickKind::Poll })
    }

    /// The edit session a tick asked for is running. Nothing is sent, written or opened unless there still is a composition, it is the same object, and no
    /// key, end of composition or change of focus came in between. Then one poll, and its snapshot is written here, in the same session.
    pub fn session(&mut self, req: Req, p: &mut impl Port) {
        if self.asked == Some(req.id) {
            self.asked = None;
        }
        if req.kind != TickKind::Poll || self.in_pending_key() || !self.armed || self.generation != req.generation || p.comp().is_none() || p.comp() != req.comp {
            return;
        }
        let t0 = p.now_us();
        let asked = p.ask(self.acked);
        let result = match &asked {
            Asked::Snapshot { .. } => poll_result::SNAPSHOT,
            Asked::Idle { .. } => poll_result::IDLE,
            Asked::Running => poll_result::RUNNING,
            Asked::TimedOut => poll_result::TIMEOUT,
            Asked::Failed => poll_result::FAILED,
        };
        let t1 = p.now_us();
        p.record(EV_POLL, t1.saturating_sub(t0), result);
        match asked {
            Asked::Snapshot { snap, out, pending, pred_pending } => {
                // A snapshot that is not "this composition, changed" (it commits, it is empty, it has a candidate window) is malformed; so is one the document refuses.
                if !proto::snapshot_ok(&out) {
                    p.give_up();
                    return self.ended();
                }
                let wrote = p.write(&out);
                if wrote == WriteOutcome::Failed {
                    p.give_up();
                    return self.ended();
                }
                self.acked = snap;
                if wrote == WriteOutcome::Changed {
                    if let Some(t) = self.flagged_us.take() {
                        let now = p.now_us();
                        p.record(EV_RERANK_SHOWN, t, now.max(t));
                    }
                }
                p.on_snapshot(&out);
                if !pending && !pred_pending {
                    self.stop();
                }
            }
            Asked::Idle { pending, pred_pending } => {
                p.on_idle(pred_pending);
                if !pending && !pred_pending {
                    self.stop();
                }
            }
            Asked::Running => {}
            // One timeout stops the polls until the next key answer with the flag: a host that is slow now is not asked 20 more times.
            Asked::TimedOut => self.stop(),
            Asked::Failed => {
                p.give_up();
                self.ended();
            }
        }
    }
}

/// The most answers a connection may owe: a full queue of keys behind as many again (`client::INFLIGHT_MAX`).
pub const LATE_MAX: u32 = 128;

/// The polls of one connection that timed out before any byte of their answer arrived. Their answers are still on their way: each is dropped when it is
/// read, in front of the answer that is waited for. Lives in the connection object and goes with it.
#[derive(Default)]
pub struct Late {
    /// The seq of the last poll that timed out so.
    upto: u64,
    /// How many such answers have not turned up yet.
    owed: u32,
}

pub enum Seq {
    /// The answer that is waited for.
    Mine,
    /// The answer of a poll that timed out: drop it and read on.
    Late,
    /// Any other seq: malformed.
    Bad,
}

impl Late {
    /// How many answers are still to come.
    pub fn owed(&self) -> u32 {
        self.owed
    }

    /// True iff no timed-out poll / transferred `PendingKey` answers are still owed on the pipe.
    pub fn is_empty(&self) -> bool {
        self.owed == 0
    }

    /// The poll `seq` timed out with `read` bytes of its answer taken off the pipe. True: none, the connection stays and the answer is owed. False: the
    /// stream is cut inside a message or too many are owed, the connection must close.
    pub fn timed_out(&mut self, seq: u64, read: usize) -> bool {
        read == 0 && self.owe(seq, 1)
    }

    /// The answers to the last `n` messages up to `last` are owed from now on. False, and nothing changed: more than `LATE_MAX` would be.
    pub fn owe(&mut self, last: u64, n: u32) -> bool {
        if n > LATE_MAX - self.owed {
            return false;
        }
        self.upto = last;
        self.owed += n;
        true
    }

    /// An answer with seq `got` was read while the answer to `want` is waited for. No more answers are dropped than polls timed out, and a seq between the
    /// last such poll and `want` is never dropped.
    pub fn judge(&mut self, got: u64, want: u64) -> Seq {
        if got == want {
            return Seq::Mine;
        }
        if self.owed > 0 && got <= self.upto {
            self.owed -= 1;
            if self.owed == 0 {
                self.upto = 0;
            }
            return Seq::Late;
        }
        Seq::Bad
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::format_line;
    use std::collections::VecDeque;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn out(preedit: &str, pending: bool) -> Out {
        let preedit = w(preedit);
        Out {
            config_gen: 1,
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

    /// A poll the simulated host does not answer by its own rules.
    enum Fault {
        /// The host does its part (applies a finished job), the answer does not arrive in time.
        TimedOut,
        Failed,
        /// The host sends this as the snapshot.
        Forged(Out),
    }

    /// The host and the document, simulated: one engine composition, one job, one applied snapshot (the rules of docs/spec/windows-tip.md §5.2), and a
    /// document that is one composition's text.
    #[derive(Default)]
    struct World {
        /// The open composition: its identity and the text on the screen.
        comp: Option<(usize, Vec<u16>)>,
        /// The host's job: `Some(false)` running, `Some(true)` run and not applied.
        job: Option<bool>,
        /// What the rerank will make of the composition.
        reranked: Vec<u16>,
        /// The applied snapshot nobody confirmed yet.
        snapshot: Option<(u64, Out)>,
        snaps: u64,
        faults: VecDeque<Fault>,
        clock_us: u64,
        /// Everything the client did: the `acked` of every poll, every write, every give-up, every timing line.
        asks: Vec<u64>,
        writes: Vec<Vec<u16>>,
        gave_up: u32,
        snaps_seen: usize,
        lines: Vec<(u32, u64, u64)>,
    }

    impl World {
        /// The host's side of one poll (`engine::poll` for the owner).
        fn host(&mut self, acked: u64) -> Asked {
            match &self.snapshot {
                Some((id, out)) if *id != acked => return Asked::Snapshot { snap: *id, out: out.clone(), pending: true, pred_pending: false },
                _ => self.snapshot = None,
            }
            match self.job {
                Some(true) => {
                    self.job = None;
                    self.snaps += 1;
                    let o = Out { preedit: self.reranked.clone(), cursor_utf16: self.reranked.len() as u32, ..out("", true) };
                    self.snapshot = Some((self.snaps, o.clone()));
                    Asked::Snapshot { snap: self.snaps, out: o, pending: true, pred_pending: false }
                }
                Some(false) => Asked::Running,
                None => Asked::Idle { pending: false, pred_pending: false },
            }
        }
        fn text(&self) -> Option<&[u16]> {
            self.comp.as_ref().map(|c| c.1.as_slice())
        }
    }

    impl Port for World {
        fn comp(&self) -> Option<usize> {
            self.comp.as_ref().map(|c| c.0)
        }
        fn now_us(&self) -> u64 {
            self.clock_us
        }
        fn ask(&mut self, acked: u64) -> Asked {
            self.asks.push(acked);
            self.clock_us += 700;
            match self.faults.pop_front() {
                Some(Fault::TimedOut) => {
                    let _ = self.host(acked);
                    Asked::TimedOut
                }
                Some(Fault::Failed) => Asked::Failed,
                Some(Fault::Forged(o)) => Asked::Snapshot { snap: 99, out: o, pending: true, pred_pending: false },
                None => self.host(acked),
            }
        }
        fn write(&mut self, o: &Out) -> WriteOutcome {
            self.clock_us += 300;
            match &mut self.comp {
                Some(c) => {
                    let changed = c.1 != o.preedit;
                    c.1 = o.preedit.clone();
                    if changed {
                        self.writes.push(o.preedit.clone());
                        WriteOutcome::Changed
                    } else {
                        WriteOutcome::Unchanged
                    }
                }
                None => WriteOutcome::Failed,
            }
        }
        fn on_snapshot(&mut self, _out: &Out) {
            self.snaps_seen += 1;
        }
        fn on_idle(&mut self, _pred_pending: bool) {}
        fn give_up(&mut self) {
            self.gave_up += 1;
            self.comp = None;
        }
        fn record(&mut self, event: u32, a: u64, b: u64) {
            self.lines.push((event, a, b));
        }
    }

    /// The text service around the poller, as `tip.rs` drives it: keys, the timer, the sessions (run at once, or held back as a host app may).
    #[derive(Default)]
    struct Sim {
        p: Poller,
        w: World,
        now_ms: u64,
        /// Requests whose edit session the app has not run yet.
        held: VecDeque<Req>,
    }

    impl Sim {
        /// A key that decodes again: the screen shows the n-gram's `text`, the host has a new job that will make `reranked` of it.
        fn key(&mut self, text: &str, reranked: &str) {
            self.p.key();
            self.w.comp = Some((self.w.comp.as_ref().map_or(1, |c| c.0), w(text)));
            self.w.job = Some(false);
            self.w.snapshot = None;
            self.w.reranked = w(reranked);
            self.answered(true);
        }
        /// A key that does not decode again (an unfinished symbol): the job stays; the key's answer is the whole composition as the engine has it.
        fn symbol(&mut self, text: &str) {
            self.p.key();
            let pending = self.w.job.is_some();
            self.w.snapshot = None;
            if let Some(c) = &mut self.w.comp {
                c.1 = w(text);
            }
            self.answered(pending);
        }
        fn answered(&mut self, pending: bool) {
            let (now_ms, now_us) = (self.now_ms, self.w.clock_us);
            let w = &mut self.w;
            self.p.key_answered(pending, false, now_ms, now_us, |e, a, b| w.lines.push((e, a, b)));
        }
        /// The host's job finishes its run.
        fn job_done(&mut self) {
            self.w.job = Some(true);
        }
        /// `ms` pass; the timer fires every `TICK_MS` while it is armed, and each session it asks for runs at once.
        fn run(&mut self, ms: u64) {
            self.advance(ms, false);
        }
        /// As `run`, but the app does not run the sessions: they wait in `held`.
        fn run_holding(&mut self, ms: u64) {
            self.advance(ms, true);
        }
        fn advance(&mut self, ms: u64, hold: bool) {
            let end = self.now_ms + ms;
            while self.p.armed() && self.now_ms + u64::from(TICK_MS) <= end {
                self.now_ms += u64::from(TICK_MS);
                self.w.clock_us += u64::from(TICK_MS) * 1000;
                let comp = self.w.comp();
                if let Some(req) = self.p.tick(self.now_ms, comp, false) {
                    if hold {
                        self.held.push_back(req);
                    } else {
                        self.p.session(req, &mut self.w);
                    }
                }
            }
            self.w.clock_us += (end - self.now_ms) * 1000;
            self.now_ms = end;
        }
        /// The app runs the sessions it held back.
        fn release_held(&mut self) {
            while let Some(req) = self.held.pop_front() {
                self.p.session(req, &mut self.w);
            }
        }
        fn asks(&self) -> usize {
            self.w.asks.len()
        }
    }

    impl Sim {
        /// What `tip.rs` asks before it lets a ring through.
        fn waits(&self) -> bool {
            self.p.armed() && !self.p.in_pending_key()
        }
        /// A ring: the timer's tick, now. No time passes and the timer goes on as it was.
        fn ring(&mut self) {
            let comp = self.w.comp();
            if let Some(req) = self.waits().then(|| self.p.tick(self.now_ms, comp, false)).flatten() {
                self.p.session(req, &mut self.w);
            }
        }
    }

    #[test]
    fn doorbell_tick_is_an_early_timer_tick() {
        let start = || {
            let mut s = Sim::default();
            s.key("我在", "我再");
            s.now_ms += 7;
            s.job_done();
            s
        };
        let (mut rung, mut timed) = (start(), start());
        rung.ring();
        assert!(rung.w.text() == Some(&w("我再")[..]) && rung.now_ms == 7, "the ring's tick brings the result at once");
        timed.run(u64::from(TICK_MS));
        assert!(rung.w.writes == timed.w.writes && rung.w.asks == timed.w.asks && rung.p.armed() && timed.p.armed(), "the same tick, earlier");
        // The timer goes on: its next tick confirms the snapshot and stops, as without a ring.
        rung.run(u64::from(TICK_MS));
        timed.run(u64::from(TICK_MS));
        assert!(rung.w.asks == [0, 1] && timed.w.asks == [0, 1] && !rung.p.armed() && !timed.p.armed());
        // A ring for nothing (the job still runs) asks once and leaves the wait as it was.
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.ring();
        assert!(s.asks() == 1 && s.w.writes.is_empty() && s.p.armed());
        s.job_done();
        s.run(u64::from(TICK_MS));
        assert!(s.w.text() == Some(&w("我再")[..]));
    }

    #[test]
    fn doorbell_is_not_armed_while_keys_are_in_flight() {
        let mut s = Sim::default();
        assert!(!s.waits(), "nothing was typed");
        s.key("我在", "我再");
        assert!(s.waits());
        s.p.enter_pending_key(s.now_ms);
        assert!(s.p.armed() && !s.waits(), "the timer runs, for the late answer");
        s.p.extend_pending_key(s.now_ms + 1);
        assert!(!s.waits());
        s.p.ask_again();
        assert!(!s.waits());
        s.job_done();
        s.ring();
        assert!(s.asks() == 0, "no poll goes out behind a key in flight");
        s.answered(true);
        assert!(s.waits(), "the late answer came");
        s.answered(false);
        assert!(!s.waits());
    }

    #[test]
    fn doorbell_after_600_ms_asks_nothing_and_stops() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.now_ms += WINDOW_MS;
        s.job_done();
        s.ring();
        assert!(s.asks() == 0 && !s.p.armed() && s.w.writes.is_empty());
    }

    #[test]
    fn doorbell_has_due_needs_the_current_generation() {
        let mut p: Presentation<u32> = Presentation::default();
        assert!(!p.has_due());
        let was = p.stamp();
        assert!(p.schedule(p.generation(), RowAction::Replace(Some(1))) && p.has_due() && p.has_due(), "asking takes nothing");
        let queued = p.stamp();
        assert!(!p.schedule(p.generation() + 1, RowAction::Hide) && p.stamp() == queued && queued != was, "a row that was queued counts");
        p.invalidate();
        assert!(!p.has_due() && p.take_due().is_none());
        let old = p.generation();
        p.schedule(old, RowAction::Hide);
        let queued = p.stamp();
        assert!(p.has_due() && p.take_due().is_some() && !p.has_due());
        assert!(p.stamp() == queued && queued != was, "and still does when it was drawn");
        // `invalidate` also drops the row; a row of an older generation that is still there is not due either.
        let left: Presentation<u32> = Presentation { gen: 2, queued: 1, pending: Some((1, RowAction::Hide)), inertia_until_ms: None };
        assert!(!left.has_due());
    }

    #[test]
    fn doorbell_frames_nest_survive_a_panic_and_have_no_destructor() {
        let now = || (frames(), in_session(), in_own_window());
        assert_eq!(now(), (0, false, false));
        {
            let _a = Frame::enter();
            assert_eq!(now(), (1, false, false));
            let _b = Frame::session();
            assert_eq!(now(), (2, true, false));
            let c = Frame::own_window();
            assert_eq!(now(), (3, true, true));
            drop(c);
            assert_eq!(now(), (2, true, false));
        }
        assert_eq!(now(), (0, false, false));
        let r = std::panic::catch_unwind(|| {
            let (_a, _b, _c) = (Frame::enter(), Frame::session(), Frame::own_window());
            panic!("inside three layers");
        });
        assert!(r.is_err() && now() == (0, false, false), "counted down on the way out");
        // One count too few (nobody makes one) stays at none instead of going round.
        drop(Frame { kind: FrameKind::Session });
        assert_eq!(now(), (0, false, false));
        std::thread::spawn(|| assert_eq!(frames(), 0)).join().unwrap();
        assert!(frames_touched());
    }

    #[test]
    fn doorbell_gate_checks_armed_then_frames_then_rate() {
        let t = Instant::now();
        let never = || -> bool { panic!("asked before its turn") };
        let mut g = BellGate::new();
        assert_eq!(g.ring(None, 0, never, t), Ring::Busy, "the poller is in use further out");
        assert_eq!(g.ring(Some(false), 1, never, t), Ring::NotArmed);
        assert_eq!(g.ring(Some(true), 1, never, t), Ring::Busy);
        assert_eq!(g.ring(Some(true), u32::MAX, never, t), Ring::Busy);
        assert_eq!(g.ring(Some(true), 0, || true, t), Ring::Busy, "a key that chooses waits in the queue");
        assert_eq!(g.ring(Some(true), 0, || false, t), Ring::Run);
        assert_eq!(g.ring(Some(true), 0, || false, t), Ring::Run, "a prediction right behind a rerank");
        assert_eq!(g.ring(Some(true), 0, || false, t), Ring::TooSoon);
        assert_eq!(g.ring(Some(false), 0, never, t), Ring::NotArmed, "the rate is the last thing looked at");
        assert_eq!([Ring::Run, Ring::NotArmed, Ring::Busy, Ring::TooSoon].map(|r| r as u32), [0, 2, 3, 4]);
    }

    #[test]
    fn doorbell_queue_status_reads_the_high_word() {
        let open = |status| {
            choice_waits(true, |kinds| {
                assert_eq!(kinds, 0x1805);
                status
            })
        };
        assert!(open(0x0001_0000) && open(0x0004_0000) && open(0x0800_0000) && open(0x1000_0000));
        assert!(!open(0) && !open(0x0000_1805) && !open(0x0002_0000) && !open(0x0018_1805));
        // No candidate window is open: a click still matters, whatever is on the screen; a key does not and is not asked for.
        let closed = |status| {
            choice_waits(false, |kinds| {
                assert_eq!(kinds, 0x1804);
                status
            })
        };
        assert!(closed(0x0004_0000) && closed(0x0801_0000) && !closed(0x0001_0000) && !closed(0x0000_1805));
    }

    #[test]
    fn doorbell_gate_ignores_refused_rings() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let mut g = BellGate::new();
        assert_eq!(g.ring(Some(true), 0, || false, t), Ring::Run);
        for i in 0..50 {
            assert_ne!(g.ring([None, Some(false), Some(true)][i % 3], 1, || false, t), Ring::Run);
        }
        assert_eq!(g.ring(Some(true), 0, || false, t + ms(1)), Ring::Run, "the refused ones took no place");
        assert_eq!(g.ring(Some(true), 0, || false, t + ms(9)), Ring::TooSoon);
        assert_eq!(g.ring(Some(true), 0, || false, t + ms(10)), Ring::Run, "10 ms after the last but one");
    }

    #[test]
    fn doorbell_gate_never_runs_three_ticks_in_10_ms() {
        let t = Instant::now();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..200 {
            let (mut g, mut at, mut ran) = (BellGate::new(), Duration::ZERO, Vec::new());
            for _ in 0..400 {
                at += Duration::from_micros(next() % if round % 2 == 0 { 3_000 } else { 400 });
                if g.ring(Some(true), 0, || false, t + at) == Ring::Run {
                    ran.push(at);
                }
            }
            assert!(ran.len() > 2 && ran.windows(3).all(|r| r[2] - r[0] >= RING_SPAN), "round {round}");
        }
        // Someone who rings every millisecond keeps nobody waiting.
        let mut g = BellGate::new();
        let ran: Vec<u64> = (0..1_000).filter(|&ms| g.ring(Some(true), 0, || false, t + Duration::from_millis(ms)) == Ring::Run).collect();
        assert!(ran.windows(2).all(|r| r[1] - r[0] <= 10), "{ran:?}");
    }

    #[test]
    fn the_flag_arms_the_timer_and_the_session_asks_and_writes() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        assert!(s.p.armed());
        s.run(60);
        assert!(s.asks() == 2 && s.w.writes.is_empty(), "two ticks, two polls, the job still runs");
        s.job_done();
        s.run(30);
        assert!(s.w.text() == Some(&w("我再")[..]) && s.w.writes == [w("我再")], "the snapshot is written");
        assert!(s.p.armed(), "the snapshot is not confirmed yet: the flag is still set");
        // The next poll hands the snapshot's number back; the host then has nothing pending and the timer stops.
        s.run(30);
        assert!(s.w.asks == [0, 0, 0, 1] && !s.p.armed() && s.w.writes.len() == 1 && s.w.snapshot.is_none());
        s.run(300);
        assert!(s.asks() == 4, "no polls once the timer stopped");
        assert!(s.w.gave_up == 0);
    }

    #[test]
    fn a_key_that_does_not_decode_again_keeps_the_polls_and_the_snapshot_still_lands() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.run(30);
        // An unfinished symbol while the job runs: the timer is not cancelled, the span starts again.
        s.symbol("我在ㄋ");
        assert!(s.p.armed());
        s.w.reranked = w("我再ㄋ");
        s.job_done();
        s.run(30);
        assert!(s.w.text() == Some(&w("我再ㄋ")[..]), "the poll after the symbol still writes the reranked composition");
    }

    #[test]
    fn a_session_asked_for_before_a_key_does_not_ask_and_the_next_tick_writes() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.job_done();
        s.run_holding(30);
        assert!(s.held.len() == 1 && s.asks() == 0);
        // A key gets in before the app runs the session: the generation moved.
        s.symbol("我在ㄋ");
        s.w.reranked = w("我再ㄋ");
        s.release_held();
        assert!(s.asks() == 0 && s.w.writes.is_empty(), "the old session sends no poll and writes nothing");
        s.run(30);
        assert!(s.asks() == 1 && s.w.text() == Some(&w("我再ㄋ")[..]), "the next tick's session writes the reranked text");
    }

    #[test]
    fn a_session_whose_composition_ended_asks_nothing_writes_nothing_and_opens_nothing() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.job_done();
        s.run_holding(30);
        // The app ended the composition (`OnCompositionTerminated`) before it ran the session.
        s.w.comp = None;
        s.p.ended();
        s.release_held();
        assert!(s.asks() == 0 && s.w.writes.is_empty() && s.w.comp.is_none() && !s.p.armed());
        // A new composition (another object) before an old session runs: not the same composition, even if the timer is armed again.
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.job_done();
        s.run_holding(30);
        s.w.comp = Some((2, w("你")));
        s.release_held();
        assert!(s.asks() == 0 && s.w.text() == Some(&w("你")[..]), "a session for another composition object does nothing");
    }

    #[test]
    fn only_one_session_is_asked_for_at_a_time() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.run_holding(300);
        assert!(s.held.len() == 1, "the app sits on the first session: no pile of sessions behind it");
        s.job_done();
        s.release_held();
        assert!(s.asks() == 1 && s.w.writes.len() == 1);
    }

    #[test]
    fn the_polls_go_on_for_600_ms_after_the_last_flagged_key_answer_and_a_new_one_starts_them_again() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        // The job never finishes: a poll every 30 ms while less than 600 ms have passed, none after.
        s.run(570);
        assert!(s.asks() == 19 && s.p.armed());
        s.run(30);
        assert!(s.asks() == 19 && !s.p.armed(), "the tick at 600 ms stops the timer and asks nothing");
        s.run(1000);
        assert!(s.asks() == 19);
        // The answer to a poll (`running`, flag set) never started the span again: it ended 600 ms after the key.
        // Another key answer with the flag: the timer starts again, for 600 ms from then.
        s.symbol("我在ㄋ");
        assert!(s.p.armed());
        s.run(300);
        assert!(s.asks() == 29);
        // A key answer in the middle starts the span again.
        s.symbol("我在ㄋㄧ");
        s.run(570);
        assert!(s.asks() == 48 && s.p.armed());
        s.run(60);
        assert!(!s.p.armed());
    }

    #[test]
    fn a_poll_that_times_out_stops_the_timer_until_the_next_flagged_key_answer_and_keeps_the_connection() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.job_done();
        // The host applies the job, the answer does not arrive in time.
        s.w.faults.push_back(Fault::TimedOut);
        s.run(30);
        assert!(s.asks() == 1 && s.w.writes.is_empty() && !s.p.armed() && s.w.snapshot.is_some());
        assert!(s.w.gave_up == 0 && s.w.comp.is_some(), "the connection and the composition stay");
        s.run(300);
        assert!(s.asks() == 1, "no poll until a key answer with the flag");
        // The host kept the applied snapshot, so its flag is set in the next key's answer; the timer starts again and the next poll brings the snapshot.
        s.p.key();
        s.answered(true);
        s.run(30);
        assert!(s.asks() == 2 && s.w.text() == Some(&w("我再")[..]), "the tick after the next key writes the reranked text");
        assert!(s.w.gave_up == 0);
    }

    #[test]
    fn a_failed_poll_ends_the_composition_and_closes_the_connection() {
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.w.faults.push_back(Fault::Failed);
        s.run(30);
        assert!(s.w.gave_up == 1 && s.w.comp.is_none() && !s.p.armed() && s.w.writes.is_empty());
        s.run(300);
        assert!(s.asks() == 1);
    }

    #[test]
    fn a_snapshot_that_commits_or_is_not_a_composition_changes_nothing_in_the_document() {
        let forged: [fn(&mut Out); 4] = [
            |o| o.commit = w("壞"),
            |o| {
                o.preedit = vec![];
                o.cursor_utf16 = 0;
            },
            |o| {
                o.candidates = vec![w("壞"), w("壞")];
                o.candidate_selected = 1;
                o.candidate_total = 2;
            },
            |o| o.took_over = true,
        ];
        for f in forged {
            let mut s = Sim::default();
            s.key("我在", "我再");
            let mut o = out("我再", true);
            f(&mut o);
            s.w.faults.push_back(Fault::Forged(o));
            s.run(30);
            assert!(s.w.writes.is_empty(), "nothing is written");
            assert!(s.w.gave_up == 1 && !s.p.armed(), "it is a malformed answer: the connection closes");
        }
        // The composition is gone when the session runs (no `ended` reached the poller): nothing is asked, nothing written, nothing opened.
        let mut s = Sim::default();
        s.key("我在", "我再");
        s.job_done();
        s.w.comp = None;
        s.run(30);
        assert!(s.asks() == 0 && s.w.writes.is_empty() && s.w.comp.is_none() && !s.p.armed());
    }

    #[test]
    fn nothing_is_asked_while_the_candidate_window_is_open() {
        let mut p = Poller::default();
        p.key_answered(true, false, 0, 0, |_, _, _| {});
        assert!(p.tick(30, Some(1), true).is_none() && p.armed(), "no session with the window open, the timer stays");
        assert!(p.tick(60, Some(1), false).is_some());
    }

    #[test]
    fn the_three_timing_events_are_written_at_their_moments_with_numbers_only() {
        let mut s = Sim::default();
        s.w.clock_us = 5_000;
        s.key("我在", "我再");
        assert!(s.w.lines == [(EV_KEY_PENDING, 1, 1)], "74: the key's answer carried the flag");
        s.run(30);
        // 72: the length of the exchange (the simulated one takes 700 µs) and its result.
        assert!(s.w.lines[1] == (EV_POLL, 700, poll_result::RUNNING));
        s.job_done();
        s.run(30);
        assert!(s.w.lines[2] == (EV_POLL, 700, poll_result::SNAPSHOT));
        // 73: from the key answer with the flag (5,000) to the composition written (two ticks, two polls and the write later).
        assert!(s.w.lines[3] == (EV_RERANK_SHOWN, 5_000, 5_000 + 60_000 + 2 * 700 + 300));
        s.run(30);
        assert!(s.w.lines[4] == (EV_POLL, 700, poll_result::IDLE) && s.w.lines.len() == 5);
        // A key answer without the flag writes nothing; a timeout and a failure have their own results.
        s.p.key();
        s.answered(false);
        assert!(s.w.lines.len() == 5);
        for (fault, result) in [(Fault::TimedOut, poll_result::TIMEOUT), (Fault::Failed, poll_result::FAILED)] {
            let mut s = Sim::default();
            s.key("我在", "我再");
            s.w.faults.push_back(fault);
            s.run(30);
            assert!(s.w.lines[1] == (EV_POLL, 700, result) && s.w.lines.len() == 2);
        }
        // Every line is digits, tabs and a newline.
        for (e, a, b) in s.w.lines {
            assert!(format_line(e, a, b).bytes().all(|c| c.is_ascii_digit() || c == b'\t' || c == b'\n'));
        }
    }

    #[test]
    fn the_late_answer_of_a_poll_that_timed_out_is_dropped_and_no_other() {
        // Poll 5 timed out with nothing read; key 6 then reads the late answer first.
        let mut l = Late::default();
        assert!(l.timed_out(5, 0), "nothing read: the connection stays");
        assert!(matches!(l.judge(5, 6), Seq::Late), "the seq equal to the recorded one is dropped");
        assert!(matches!(l.judge(6, 6), Seq::Mine), "then the key's own answer is taken");
        // The record is used up: the same seq again is malformed.
        assert!(matches!(l.judge(5, 7), Seq::Bad));
        // An earlier seq is dropped too while an answer is owed, but never more answers than polls that timed out.
        let mut l = Late::default();
        assert!(l.timed_out(5, 0) && l.timed_out(8, 0));
        assert!(matches!(l.judge(5, 9), Seq::Late) && matches!(l.judge(8, 9), Seq::Late) && matches!(l.judge(7, 9), Seq::Bad));
        // A seq between the recorded one and the one waited for is malformed, as before.
        let mut l = Late::default();
        assert!(l.timed_out(5, 0));
        assert!(matches!(l.judge(6, 7), Seq::Bad) && matches!(l.judge(9, 7), Seq::Bad));
        // Nothing owed: any other seq is malformed.
        assert!(matches!(Late::default().judge(1, 2), Seq::Bad) && matches!(Late::default().judge(0, 2), Seq::Bad));
        // A new connection starts with no record (`Link` holds a fresh `Late`).
        let mut l = Late::default();
        assert!(l.timed_out(5, 0));
        l = Late::default();
        assert!(matches!(l.judge(5, 6), Seq::Bad));
    }

    #[test]
    fn a_poll_cut_off_part_way_closes_the_connection() {
        for read in [1, 3, 4, 17] {
            let mut l = Late::default();
            assert!(!l.timed_out(5, read), "{read} bytes were taken off the pipe: the stream is cut inside a message");
            assert!(matches!(l.judge(5, 6), Seq::Bad), "and nothing is owed");
        }
    }

    #[test]
    fn poller_arms_on_pred_pending_and_passive_snapshot_does_not_emit_ev_rerank_shown() {
        struct PredPort {
            comp: usize,
            asked: Option<Asked>,
            lines: Vec<(u32, u64, u64)>,
            snaps_seen: usize,
        }
        impl Port for PredPort {
            fn comp(&self) -> Option<usize> {
                Some(self.comp)
            }
            fn now_us(&self) -> u64 {
                10_000
            }
            fn ask(&mut self, _acked: u64) -> Asked {
                self.asked.take().unwrap_or(Asked::Idle { pending: false, pred_pending: false })
            }
            fn write(&mut self, _out: &Out) -> WriteOutcome {
                WriteOutcome::Unchanged
            }
            fn on_snapshot(&mut self, _out: &Out) {
                self.snaps_seen += 1;
            }
            fn on_idle(&mut self, _pred_pending: bool) {}
            fn give_up(&mut self) {}
            fn record(&mut self, event: u32, a: u64, b: u64) {
                self.lines.push((event, a, b));
            }
        }

        let mut p = Poller::default();
        let mut rec = Vec::new();
        // Key returned rerank pending = false, pred_pending = true: poller arms, NO EV_KEY_PENDING!
        p.key_answered(false, true, 100, 1_000, |e, a, b| rec.push((e, a, b)));
        assert!(p.armed());
        assert!(rec.is_empty(), "pred_pending alone does not record EV_KEY_PENDING");

        let req = p.tick(130, Some(1), false).expect("polls while pred_pending is true");
        let pred_out = Out {
            candidates: vec![w("好"), w("們")],
            candidate_total: 2,
            candidate_vertical: 2,
            ..out("你", false)
        };
        let mut port = PredPort {
            comp: 1,
            asked: Some(Asked::Snapshot { snap: 1, out: pred_out, pending: false, pred_pending: false }),
            lines: Vec::new(),
            snaps_seen: 0,
        };
        p.session(req, &mut port);
        assert_eq!(port.snaps_seen, 1);
        assert!(!p.armed(), "poller stops when both pending and pred_pending are false");
        assert!(!port.lines.iter().any(|(e, _, _)| *e == EV_RERANK_SHOWN), "passive prediction snapshot must not report EV_RERANK_SHOWN");
    }

    #[test]
    fn unified_three_way_rule_inertia_and_generation_guard() {
        let mut pres: Presentation<Vec<Vec<u16>>> = Presentation::default();
        let row_a = vec![w("好"), w("們")];

        // 1. !empty replaces and clears inertia.
        let o1 = Out { candidates: row_a.clone(), candidate_total: 2, candidate_vertical: 2, ..out("你", false) };
        let eff1 = pres.resolve(row_action_for(&o1, Some(row_a.clone())), false, 1000);
        assert!(matches!(eff1, ApplyEffect::Show(_)));
        assert!(!pres.inertia_armed());

        // 2. empty && pred_pending retains passive row inert (`RetainInert`) and arms 100 ms timer.
        let o2 = Out { pred_pending: true, ..out("你", false) };
        let eff2 = pres.resolve(row_action_for(&o2, None), true, 1050);
        assert!(matches!(eff2, ApplyEffect::RetainInert));
        assert!(pres.inertia_armed());
        assert!(!pres.inertia_expired(1149));

        // 3. Another empty && pred_pending (e.g. from rerank_apply snapshot) restarts the 100 ms timer.
        let eff3 = pres.resolve(row_action_for(&o2, None), true, 1140);
        assert!(matches!(eff3, ApplyEffect::RetainInert));
        assert!(!pres.inertia_expired(1150), "restarted deadline is 1240");
        assert!(pres.inertia_expired(1240));
        assert!(!pres.inertia_armed());

        // 4. empty && !pred_pending hides immediately and clears inertia.
        let _ = pres.resolve(row_action_for(&o2, None), true, 1300);
        assert!(pres.inertia_armed());
        let o4 = out("你", false);
        let eff4 = pres.resolve(row_action_for(&o4, None), true, 1320);
        assert!(matches!(eff4, ApplyEffect::Hide));
        assert!(!pres.inertia_armed());

        // 5. Generation guard: a queued PollSession Show is discarded if a newer key/close invalidated the generation.
        let g0 = pres.generation();
        assert!(pres.schedule(g0, RowAction::Replace(Some(row_a.clone()))));
        pres.invalidate();
        assert!(pres.take_due().is_none(), "stale deferred Show dropped after invalidate");
        assert!(!pres.schedule(g0, RowAction::Replace(Some(row_a))), "stale generation cannot schedule");
    }

    #[test]
    fn browser_first_syllable_rules_cover_all_gates() {
        for exe in ["chrome.exe", "Chrome.EXE", "msedge.exe", "BRAVE.EXE", "vivaldi.exe", "opera.exe", "arc.exe", "firefox.exe", "zen.exe"] {
            assert!(is_browser_exe(exe), "{exe} is a supported browser");
        }
        assert!(!is_browser_exe("notepad.exe") && !is_browser_exe("explorer.exe") && !is_browser_exe("electron.exe"));

        // single_syllable per docs/spec/prediction.md §9.2
        assert!(single_syllable(&w(""), None));
        assert!(single_syllable(&w("ㄘㄜ"), None));
        assert!(single_syllable(&w("ㄘㄜˋ"), None));
        assert!(single_syllable(&w("測"), None));
        assert!(single_syllable(&w("1"), None));
        assert!(!single_syllable(&w("測ㄕ"), None));
        assert!(!single_syllable(&w("ㄘ測"), None));
        assert!(!single_syllable(&w("你我"), None));

        // WIN-RAW-PREEDIT: unfinished span counts as 1 unit (even across multiple ASCII raw keys),
        // with overflow, surrogate-pair split, and unpaired surrogate safety.
        assert!(!single_syllable(&w("su"), None));
        assert!(single_syllable(&w("su"), Some((0, 2))));
        assert!(single_syllable(&w("eke"), Some((0, 3))));
        assert!(!single_syllable(&w("你su"), Some((1, 2))));
        assert!(!single_syllable(&w("ㄅsu"), Some((1, 2))));
        assert!(!single_syllable(&w("suㄅ"), Some((0, 2))));
        // Out-of-bounds / u32::MAX overflow falls back safely without panicking.
        assert!(!single_syllable(&w("su"), Some((u32::MAX, 1))));
        assert!(!single_syllable(&w("su"), Some((0, u32::MAX))));
        assert!(!single_syllable(&w("su"), Some((1, 2))));
        // Surrogate pair (U+1F600 = 2 UTF-16 units): splitting at (0, 1) falls back cleanly to 1 scalar;
        // unpaired surrogate always returns false even if inside unfinished span.
        let emoji = w("😀");
        assert_eq!(emoji.len(), 2);
        assert!(single_syllable(&emoji, None));
        assert!(single_syllable(&emoji, Some((0, 1))));
        assert!(single_syllable(&emoji, Some((0, 2))));
        assert!(!single_syllable(&[0xD800], Some((0, 1))));
        assert!(!single_syllable(&[0xD800, b's' as u16], Some((1, 1))));

        let mut cfg = ClientConfig::default();
        cfg.browser_first_syllable = true;
        cfg.abbreviation = false;
        let passive_first = Out {
            candidates: vec![w("測試")],
            candidate_total: 1,
            candidate_vertical: 2,
            ..out("ㄘㄜ", false)
        };
        // All gates met -> hide!
        assert!(hides_first_syllable_row(&cfg, &passive_first, true));
        // Not browser -> keep!
        assert!(!hides_first_syllable_row(&cfg, &passive_first, false));
        // Setting off -> keep!
        cfg.browser_first_syllable = false;
        assert!(!hides_first_syllable_row(&cfg, &passive_first, true));
        cfg.browser_first_syllable = true;
        // Abbreviation on -> keep!
        cfg.abbreviation = true;
        assert!(!hides_first_syllable_row(&cfg, &passive_first, true));
        cfg.abbreviation = false;
        // Entered (candidate_selected >= 0) -> keep!
        let entered = Out { candidate_selected: 0, ..passive_first.clone() };
        assert!(!hides_first_syllable_row(&cfg, &entered, true));
        // English run open -> keep!
        let eng_run = Out { english_run_utf16_len: 1, ..passive_first.clone() };
        assert!(!hides_first_syllable_row(&cfg, &eng_run, true));
        // Flypy (2) and Pinyin (3) have no passive prediction row -> keep!
        cfg.layout = 2;
        assert!(!hides_first_syllable_row(&cfg, &passive_first, true));
        cfg.layout = 3;
        assert!(!hides_first_syllable_row(&cfg, &passive_first, true));
        cfg.layout = 0;
        // Second syllable -> keep!
        let second_syl = Out { cursor_utf16: 2, ..out("測ㄕ", false) };
        let second_syl = Out { candidates: vec![w("測試")], candidate_total: 1, candidate_vertical: 2, ..second_syl };
        assert!(!hides_first_syllable_row(&cfg, &second_syl, true));
        // Raw-key first syllable ("su", unfinished_span=(0, 2)) -> hide; second syllable ("你su", (1, 2)) -> keep!
        let raw_first = Out {
            candidates: vec![w("你好")],
            candidate_total: 1,
            candidate_vertical: 2,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 2,
            ..out("su", false)
        };
        assert!(hides_first_syllable_row(&cfg, &raw_first, true));
        let raw_second = Out {
            candidates: vec![w("你好")],
            candidate_total: 1,
            candidate_vertical: 2,
            unfinished_span_utf16_start: 1,
            unfinished_span_utf16_len: 2,
            ..out("你su", false)
        };
        assert!(!hides_first_syllable_row(&cfg, &raw_second, true));
    }

    #[test]
    fn early_inertia_timer_wakeup_returns_remaining_until_deadline() {
        let mut pr: Presentation<u32> = Presentation::default();
        assert_eq!(pr.inertia_check(1000), InertiaCheck::Inactive);
        assert!(matches!(pr.resolve(RowAction::KeepWaitingOrHide, true, 1000), ApplyEffect::RetainInert));
        // Win32 SetTimer firing 4 ms early must report Remaining(4) and keep the deadline armed.
        assert_eq!(pr.inertia_check(1096), InertiaCheck::Remaining(4));
        assert!(pr.inertia_armed());
        // Once the deadline is reached, inertia_check clears it and returns Expired.
        assert_eq!(pr.inertia_check(1100), InertiaCheck::Expired);
        assert!(!pr.inertia_armed());
        assert_eq!(pr.inertia_check(1105), InertiaCheck::Inactive);
    }

    #[test]
    fn pending_key_mode_suppresses_poll_ignores_window_and_ticks_to_5s_deadline() {
        let mut p = Poller::default();
        // Normal rerank poll was armed before timeout; entering PendingKey clears `armed` and suppresses Poll.
        p.key_answered(true, true, 1_000, 1_000_000, |_, _, _| {});
        assert!(p.armed() && !p.in_pending_key());
        let stale_poll_req = p.tick(1_030, Some(10), false).expect("normal poll req");
        assert_eq!(stale_poll_req.kind, TickKind::Poll);

        p.enter_pending_key(1_500);
        assert!(p.armed() && p.in_pending_key());

        // Stale normal Poll session queued prior to entering PendingKey must be ignored.
        let mut s = Sim::default();
        s.w.comp = Some((10, w("你")));
        s.w.job = Some(true);
        p.session(stale_poll_req, &mut s.w);
        assert_eq!(s.asks(), 0, "PendingKey suppresses normal Poll session");

        // Ignores sel_open (`window == true`) and never emits TickKind::Poll; ticks every 30ms up to 5000ms.
        let req1 = p.tick(1_530, Some(10), true).expect("ticks even when sel_open == true");
        assert_eq!(req1.kind, TickKind::PendingKeyReap);
        assert!(p.tick(1_560, Some(10), true).is_none(), "single in-flight session guard via asked");
        assert!(p.begin_pending_key_session(&req1));

        // Still before 5000ms deadline (6500ms) -> PendingKeyReap.
        let req2 = p.tick_pending_key(6_499).expect("before 5000ms deadline");
        assert_eq!(req2.kind, TickKind::PendingKeyReap);
        assert!(p.begin_pending_key_session(&req2));

        // At/after 5000ms deadline -> PendingKeyExpired.
        let req3 = p.tick_pending_key(6_500).expect("at 5000ms deadline");
        assert_eq!(req3.kind, TickKind::PendingKeyExpired);
        assert!(p.begin_pending_key_session(&req3));

        // A session of an earlier wait does nothing in a later one.
        let req4 = p.tick_pending_key(6_530).expect("expired tick");
        p.clear_pending_key();
        assert!(!p.begin_pending_key_session(&req4));
        p.enter_pending_key(6_540);
        assert!(!p.begin_pending_key_session(&req4));
    }

    #[test]
    fn pending_key_clears_on_key_answered_ended_clear_and_outlives_the_keys_that_join() {
        // 1. A key that is sent behind the others, or eaten, leaves the session asked for before it valid: it takes that key's answer too.
        let mut p = Poller::default();
        p.enter_pending_key(100);
        let asked = p.tick_pending_key(130).unwrap();
        p.extend_pending_key(140);
        assert!(p.tick_pending_key(160).is_none(), "one session at a time");
        p.ask_again();
        let again = p.tick_pending_key(170).expect("the app may have dropped the first request");
        assert!(p.begin_pending_key_session(&again), "both are of the same wait");
        p.key();
        assert!(p.in_pending_key() && p.armed());
        assert!(p.begin_pending_key_session(&asked));
        assert_eq!(p.tick_pending_key(5_139).unwrap().kind, TickKind::PendingKeyReap, "the wait is as long as the last key's");

        // 2. key_answered clears PendingKey and arms normal Poll when pending/pred_pending set (or stops when false).
        let mut rec = Vec::new();
        p.key_answered(true, false, 200, 200_000, |e, a, b| rec.push((e, a, b)));
        assert!(!p.in_pending_key() && p.armed());
        assert_eq!(rec, [(EV_KEY_PENDING, 1, 1)]);
        assert_eq!(p.tick(230, Some(7), false).unwrap().kind, TickKind::Poll);

        p.enter_pending_key(300);
        p.key_answered(false, false, 350, 350_000, |_, _, _| {});
        assert!(!p.in_pending_key() && !p.armed());

        // 3. ended() clears PendingKey and stops timer.
        p.enter_pending_key(400);
        p.ended();
        assert!(!p.in_pending_key() && !p.armed());

        // 4. clear_pending_key() clears PendingKey and stops timer when Poll wasn't armed.
        p.enter_pending_key(500);
        p.clear_pending_key();
        assert!(!p.in_pending_key() && !p.armed());

        // 5. Normal Poll tick still stops when comp == None (only PendingKey allows comp == None).
        p.key_answered(true, false, 600, 600_000, |_, _, _| {});
        assert!(p.tick(630, None, false).is_none());
        assert!(!p.armed());
    }

    #[test]
    fn pending_key_idle_comp_none_ticks_30ms_reap_and_transitions_to_normal_poll() {
        let mut p = Poller::default();
        p.enter_pending_key(1_000);
        assert!(p.in_pending_key() && p.armed());

        // At +30 ms with comp == None, tick() emits PendingKeyReap and does NOT clear PendingKey.
        let req1 = p.tick(1_030, None, false).expect("idle PendingKey ticks with comp == None");
        assert_eq!(req1.kind, TickKind::PendingKeyReap);
        assert_eq!(req1.comp, None);
        assert!(p.in_pending_key() && p.armed());
        // Single in-flight session guard holds while asked.
        assert!(p.tick(1_060, None, false).is_none());
        assert!(p.begin_pending_key_session(&req1));

        // After 5 s deadline with comp == None, emits PendingKeyExpired.
        let req_exp = p.tick_pending_key(6_000).expect("expired tick with comp == None");
        assert_eq!(req_exp.kind, TickKind::PendingKeyExpired);
        assert!(p.begin_pending_key_session(&req_exp));

        // Simulate reap opening a new composition (comp = Some(42)) with pending rerank -> switches to normal Poll.
        let mut rec = Vec::new();
        p.key_answered(true, false, 6_010, 6_010_000, |e, a, b| rec.push((e, a, b)));
        assert!(!p.in_pending_key() && p.armed());
        assert_eq!(rec, [(EV_KEY_PENDING, 1, 1)]);
        let poll_req = p.tick(6_040, Some(42), false).expect("normal Poll after idle reap opened comp");
        assert_eq!(poll_req.kind, TickKind::Poll);
        assert_eq!(poll_req.comp, Some(42));
    }

    #[test]
    fn flypy_top_of_page_rerank_snapshot_updates_preedit_and_calls_on_snapshot() {
        let flypy_out = Out {
            candidates: vec![w("你好"), w("擬好")],
            candidate_selected: 0,
            candidate_first: 0,
            candidate_total: 2,
            candidate_vertical: 1,
            candidate_columns: 0,
            ..out("你好", true)
        };
        assert!(proto::snapshot_ok(&flypy_out), "Flypy top-of-page unexpanded bar passes snapshot_ok");

        let mut s = Sim::default();
        s.key("你號", "你好");
        s.w.snapshot = Some((1, flypy_out));
        s.run(30);
        assert_eq!(s.asks(), 1);
        assert_eq!(s.w.text(), Some(&w("你好")[..]));
        assert_eq!(s.w.snaps_seen, 1);
        assert_eq!(s.w.gave_up, 0);
        assert!(s.w.lines.iter().any(|(e, _, _)| *e == EV_RERANK_SHOWN));
    }
}
