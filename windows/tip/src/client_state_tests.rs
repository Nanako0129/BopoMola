//! Random walks of one connection (STATE-FUZZ-1) against a model host on a clock of its own: every order of keys, reaps, menu and settings
//! questions, polls, width changes and focus changes, with answers that come at once, after a poll's 40 ms, after a key's 500 ms or after the 5 s of
//! a pending key, and with a pipe that breaks. Fixed seeds; `CLIENT_FUZZ_SEED` and `CLIENT_FUZZ_WALKS` run others or more by hand.
//!
//! What holds in every walk:
//! - nothing but a key that is sent behind the others wants an answer while a key's answer is still owed: that answer would come first and read as
//!   malformed;
//! - the connection closes only when it broke, or when a pending key ran out of its 5 s;
//! - no call waits longer than its limit;
//! - when nothing is on its way, the document holds what the host sent and shows, each key once: none lost, none twice, none in the app as well.
use super::*;
use shanjie_win_proto::{MenuAction, Polled};
use std::collections::{HashMap, VecDeque};

struct Rng(u64);

impl Rng {
    /// splitmix64.
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// What the host has of one document: the text it sent and the composition. A key adds its own character; the sixth sends all.
#[derive(Default, Clone, PartialEq, Debug)]
struct Doc {
    sent: Vec<u16>,
    shown: Vec<u16>,
}

/// The host at the other end and the pipe between.
struct Model {
    now: u64,
    r: Rng,
    /// The host answers in order: it is busy until then.
    free_at: u64,
    /// (when it can be read, seq, frame).
    on_its_way: VecDeque<(u64, u64, Vec<u8>)>,
    docs: HashMap<u64, Doc>,
    config_gen: u64,
    /// Every this many frames something breaks (0: never).
    breaks_one_in: u64,
    broken: bool,
    /// The seqs of the keys the client still waits for, as the walk saw them after the last call.
    owed: VecDeque<u64>,
    /// The key at hand is meant to go behind them.
    pipelining: bool,
    /// The first message asked behind an owed key.
    asked_behind: Option<String>,
    busy_in_a_row: u32,
}

impl Model {
    fn delay(&mut self) -> u64 {
        match self.r.below(20) {
            0 => 60 + self.r.below(300),
            1 => 450 + self.r.below(1500),
            2 => 2000 + self.r.below(2500),
            _ => self.r.below(6),
        }
    }

    fn breaks(&mut self) -> bool {
        if self.breaks_one_in != 0 && self.r.below(self.breaks_one_in) == 0 {
            self.broken = true;
        }
        self.broken
    }

    fn out(&self, ctx: u64, commit: Vec<u16>) -> Out {
        let preedit = self.docs.get(&ctx).map_or(Vec::new(), |d| d.shown.clone());
        Out {
            config_gen: self.config_gen,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit,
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

    fn config(&self) -> ClientConfig {
        ClientConfig { config_gen: self.config_gen, ..ClientConfig::default() }
    }
}

impl ClientPort for Model {
    fn now_ms(&self) -> u64 {
        self.now
    }
    fn now_us(&self) -> u64 {
        self.now * 1000
    }
    fn write_frame(&mut self, frame: &[u8], _deadline_ms: u64) -> Result<(), u32> {
        if self.breaks() {
            return Err(ERR_BROKEN_PIPE_CODE);
        }
        let (seq, m) = proto::decode_client(frame).expect("the client writes what the host reads");
        if self.r.below(40) == 0 {
            self.config_gen += 1;
        }
        let behind = matches!(m, ClientMsg::Key { .. }) && self.pipelining;
        let answer = match m {
            ClientMsg::Key { ctx, key, .. } => {
                // `Busy` is said at once, when another thread holds the engine. (Said late, as the answer to a key that already timed out, it closes the
                // connection: `reap_pending_key_conn` takes only an `Out`.)
                if self.free_at <= self.now && self.busy_in_a_row < 3 && self.r.below(12) == 0 {
                    self.busy_in_a_row += 1;
                    self.on_its_way.push_back((self.now + 1, seq, proto::encode_server(seq, &ServerMsg::Busy).unwrap()));
                    return Ok(());
                }
                self.busy_in_a_row = 0;
                let d = self.docs.entry(ctx).or_default();
                d.shown.push(key.ch as u16);
                let commit = if d.shown.len() > 5 { std::mem::take(&mut d.shown) } else { Vec::new() };
                d.sent.extend(&commit);
                Some(ServerMsg::Out(self.out(ctx, commit)))
            }
            ClientMsg::SetFullWidth { ctx, .. } => Some(ServerMsg::Out(self.out(ctx, vec![]))),
            ClientMsg::GetConfig | ClientMsg::MenuAction { .. } => Some(ServerMsg::Config(self.config())),
            ClientMsg::Poll { .. } => Some(ServerMsg::Polled(Polled { config_gen: self.config_gen, pending: false, pred_pending: false, what: PollResult::Idle })),
            ClientMsg::Release { ctx } => {
                self.docs.remove(&ctx);
                None
            }
            _ => panic!("the walk sends no other message"),
        };
        if let Some(a) = answer {
            if !self.owed.is_empty() && !behind && self.asked_behind.is_none() {
                self.asked_behind = Some(format!("seq {seq} behind the key {:?}", self.owed));
            }
            self.free_at = self.now.max(self.free_at) + self.delay();
            self.on_its_way.push_back((self.free_at, seq, proto::encode_server(seq, &a).unwrap()));
        }
        Ok(())
    }
    fn read_frame_counted(&mut self, deadline_ms: u64) -> Result<Vec<u8>, (u32, usize)> {
        if self.breaks() {
            return Err((ERR_BROKEN_PIPE_CODE, 0));
        }
        match self.on_its_way.front() {
            Some((at, ..)) if *at <= deadline_ms.max(self.now) => {
                let (at, seq, f) = self.on_its_way.pop_front().unwrap();
                self.now = self.now.max(at);
                if self.owed.front() == Some(&seq) {
                    self.owed.pop_front();
                }
                Ok(f)
            }
            _ => {
                self.now = self.now.max(deadline_ms);
                Err((ERR_TIMEOUT_CODE, 0))
            }
        }
    }
    fn peek_pipe(&mut self) -> Result<PeekFrameStatus, u32> {
        if self.broken {
            return Err(ERR_BROKEN_PIPE_CODE);
        }
        Ok(match self.on_its_way.front() {
            Some((at, _, f)) if *at <= self.now => PeekFrameStatus::Ready(f.len()),
            _ => PeekFrameStatus::Waiting,
        })
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }
    fn mark_active(&mut self) {}
    fn record_timing(&mut self, _event: u32, _a: u64, _b: u64) {}
    fn diag_value(&mut self, _event: u32, _value: u64) {}
    fn on_timeouts_reset(&mut self) {}
    fn on_failed(&mut self, _code: u32) {}
    fn on_refused(&mut self, _m: &ServerMsg) {}
    fn on_config_updated(&mut self, _cfg: ClientConfig) {}
}

/// The text service's side: one document in front, the connection, and what the app's document holds.
struct App {
    link: Option<ConnState>,
    ctx: u64,
    doc: Doc,
    /// Characters the app was given because the client passed the key on.
    passed: Vec<u16>,
    composing: bool,
    /// The characters of the keys in flight.
    in_flight: VecDeque<u32>,
    steps: Vec<String>,
}

impl App {
    fn take(&mut self, o: &Out) {
        assert!(proto::out_ok(o));
        self.doc.sent.extend(&o.commit);
        self.doc.shown = o.preedit.clone();
        self.composing = !o.preedit.is_empty();
    }

    /// The composition ends where it is: its text stays in the document. The host's side went with the connection.
    fn end(&mut self) {
        self.composing = false;
        self.in_flight.clear();
    }

    /// The document as it starts anew with an empty connection or after a focus change.
    fn fresh(&mut self) {
        self.doc = Doc::default();
        self.end();
    }
}

/// One key, as `process_next_key_during_pending` does it: what has arrived is taken; still owed, the key goes behind it (`unseen`) or waits for all of
/// it, 500 ms at most, and is eaten when that is not enough. Returns whether the connection must close and whether a key ran out of its time.
fn press(a: &mut App, m: &mut Model, ch: u32, unseen: bool, seen: &mut [u32; 8]) -> (bool, bool) {
    let core = a.link.as_mut().unwrap();
    let meta = PendingKeyMeta { vk: ch, mods: 0, composing_before: true, is_shift_space: false, t_start_us: 0 };
    let k = Key { kind: 1, ch, modifiers: 0 };
    let mut until = None;
    loop {
        let (res, close) = reap_pending_key_conn(core, m, until);
        match res {
            ReapResult::NoPending => break,
            ReapResult::Out(o, meta) => {
                // The answers come in the order of the keys, each with its own.
                assert_eq!(a.in_flight.pop_front(), Some(meta.vk));
                a.doc.sent.extend(&o.commit);
                a.doc.shown = o.preedit.clone();
                a.composing = !o.preedit.is_empty();
                if close {
                    return (true, false);
                }
            }
            ReapResult::Failed { timed_out_5s } => {
                a.end();
                return (close, timed_out_5s);
            }
            ReapResult::StillPending if until.is_some() => return (false, false),
            ReapResult::StillPending => {
                if unseen {
                    m.pipelining = true;
                    let (sent, close) = key_pipeline_conn(core, m, a.ctx, k, &meta, false, true);
                    m.pipelining = false;
                    match sent {
                        Pipelined::Queued => {
                            a.in_flight.push_back(ch);
                            seen[6] += 1;
                            return (close, false);
                        }
                        Pipelined::Failed => {
                            a.end();
                            return (close, false);
                        }
                        Pipelined::Refused => {
                            assert!(core.inflight.is_full() || core.unread + KEY_BYTES > UNREAD_MAX);
                            seen[7] += 1;
                        }
                    }
                }
                until = Some(m.now + REPLY_MS);
            }
        }
    }
    let (attempt, close) = key_attempt_conn(core, m, a.ctx, k, a.composing, false, &[], &meta, true);
    match attempt {
        KeyAttempt::Done(Reply::Out(o)) => a.take(&o),
        KeyAttempt::Done(Reply::Pending) => {
            a.in_flight.push_back(ch);
            seen[0] += 1;
        }
        KeyAttempt::Done(_) => {
            a.passed.push(ch as u16);
            a.end();
        }
        KeyAttempt::RetryReconnect => unreachable!("asked not to"),
    }
    (close, false)
}

fn walk(seed: u64, breaks_one_in: u64, seen: &mut [u32; 8]) -> Result<(), String> {
    let mut m = Model {
        now: 1_000,
        r: Rng(seed),
        free_at: 0,
        on_its_way: VecDeque::new(),
        docs: HashMap::new(),
        config_gen: 1,
        breaks_one_in,
        broken: false,
        owed: VecDeque::new(),
        pipelining: false,
        asked_behind: None,
        busy_in_a_row: 0,
    };
    let mut a = App { link: Some(ConnState::new()), ctx: 1, doc: Doc::default(), passed: vec![], composing: false, in_flight: VecDeque::new(), steps: vec![] };
    let mut next_char = 0x4E00u32;
    for step in 0..120 {
        let t0 = m.now;
        let mut limit = 0;
        let mut expired = false;
        // A new connection: the host knows nothing of the old one's documents.
        if a.link.is_none() {
            a.link = Some(ConnState::new());
            m.broken = false;
            m.owed.clear();
            m.on_its_way.clear();
            m.docs.clear();
            a.fresh();
        }
        let core = a.link.as_mut().unwrap();
        let pending = !core.inflight.is_empty();
        let mut close = false;
        let what = m.r.below(100);
        match what {
            // A key; now and then a run of them, faster than anyone types, up to more than can be in flight.
            0..=44 => {
                let run = if what < 3 { 5 + m.r.below(75) } else { 1 };
                let mut typed = 0;
                while typed < run && !close && !expired {
                    if typed > 0 {
                        m.now += 12;
                        limit += 12;
                    }
                    next_char += 1;
                    limit += 2 * REPLY_MS + 2 * POLL_MS + 1;
                    let unseen = m.r.below(5) != 0;
                    a.steps.push(format!("key {next_char:x}{}", if unseen { "" } else { " (to be seen)" }));
                    (close, expired) = press(&mut a, &mut m, next_char, unseen, seen);
                    m.owed = a.link.as_ref().unwrap().inflight_seqs();
                    typed += 1;
                }
            }
            45..=59 => {
                a.steps.push("timer".into());
                limit = 50 + POLL_MS;
                let (res, c) = reap_pending_key_conn(core, &mut m, None);
                close = c;
                match res {
                    ReapResult::Out(o, meta) => {
                        seen[1] += 1;
                        assert_eq!(a.in_flight.pop_front(), Some(meta.vk));
                        a.take(&o);
                    }
                    ReapResult::Failed { timed_out_5s } => {
                        expired = timed_out_5s;
                        a.end();
                    }
                    _ => {}
                }
            }
            60..=66 => {
                a.steps.push("get config".into());
                limit = POLL_MS;
                close = !core.get_config_on(&mut m);
            }
            67..=70 => {
                a.steps.push("menu".into());
                limit = POLL_MS;
                close = !menu_action_conn(core, &mut m, MenuAction::ToggleRerank).1;
            }
            // The poller does not run while a key is pending.
            71..=77 if !pending => {
                a.steps.push("poll".into());
                limit = 2 * POLL_MS;
                close = matches!(poll_conn(core, &mut m, a.ctx, 0), Asked::Failed);
            }
            78..=80 => {
                a.steps.push("width off, another document".into());
                // Each clear queued before it has a limit of its own (`flush_fw_clears`).
                limit = (core.pending_fw_clears.len() as u64 + 1) * (REPLY_MS + POLL_MS);
                close = !set_full_width_if_connected_conn(core, &mut m, 77, false);
                // Not answered in time it closes the connection, as it always did: it is no key and has no pending state.
                expired = m.now - t0 >= REPLY_MS;
            }
            // The focus goes to another document: the owed answer is left behind, the composition let go.
            81..=84 => {
                a.steps.push("focus".into());
                seen[2] += u32::from(pending);
                // More than `LATE_MAX` answers owed: the connection closes by itself.
                expired = core.late.owed() as usize + core.inflight.len() > LATE_MAX as usize;
                close = transfer_pending_to_late_conn(core, &mut m);
                m.owed.clear();
                if !close {
                    let by = m.now + POLL_MS;
                    close = core.send(&mut m, &ClientMsg::Release { ctx: a.ctx }, by).is_err();
                }
                a.ctx += 1;
                a.fresh();
            }
            85 if pending => {
                a.steps.push("esc".into());
                close = escape_pending_key_conn(core, &mut m);
                expired = true; // its own way to close
            }
            _ => {
                let ms = [5, 30, 200, 1200, 5200][m.r.below(5) as usize];
                a.steps.push(format!("{ms} ms"));
                m.now += ms;
                limit = ms;
            }
        }
        let fail = |what: &str| Err(format!("seed {seed} breaks {breaks_one_in} step {step}: {what}; the last steps: {}", a.steps[a.steps.len().saturating_sub(14)..].join(", ")));
        if m.now - t0 > limit {
            return fail(&format!("waited {} ms of {limit}", m.now - t0));
        }
        if let Some(b) = &m.asked_behind {
            return fail(b);
        }
        if close && !m.broken && !expired {
            return fail("a sound connection was closed");
        }
        seen[3] += u32::from(close);
        if close {
            a.link = None;
            continue;
        }
        let core = a.link.as_ref().unwrap();
        m.owed = core.inflight_seqs();
        if !core.inflight.is_empty() && core.may_idle_close() {
            return fail("the idle timer may close a connection that owes a key");
        }
        if m.on_its_way.is_empty() && !m.broken {
            seen[4] += 1;
            if !core.inflight.is_empty() || !core.late.is_empty() {
                return fail("an answer is waited for that will never come");
            }
            if m.docs.get(&a.ctx).cloned().unwrap_or_default() != a.doc {
                return fail("the document is not what the host sent and shows");
            }
        }
    }
    seen[5] += a.doc.sent.len() as u32;
    // A key the app got was refused by a connection that broke: a sound one takes them all.
    if breaks_one_in == 0 && !a.passed.is_empty() {
        return Err(format!("seed {seed}: {} keys went to the app", a.passed.len()));
    }
    Ok(())
}

#[test]
fn any_order_of_questions_and_late_answers_keeps_the_connection_and_the_text() {
    let env = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let first = env("CLIENT_FUZZ_SEED", 1);
    let walks = env("CLIENT_FUZZ_WALKS", 3000);
    // Keys that became pending, answers the timer took, keys left behind by the focus, closes, quiet moments, characters sent, keys sent behind
    // others, keys that found the queue full.
    let mut seen = [0u32; 8];
    let failures: Vec<String> = (first..first + walks).filter_map(|seed| walk(seed, [0, 0, 60][(seed % 3) as usize], &mut seen).err()).collect();
    println!("{seen:?}");
    assert!(failures.is_empty(), "{} of {walks} walks, the first:\n{}", failures.len(), failures[..failures.len().min(3)].join("\n"));
    if first == 1 && walks >= 3000 {
        assert!(seen[..7].iter().all(|n| *n > 500) && seen[7] > 20, "the walks saw enough: {seen:?}");
    }
}
