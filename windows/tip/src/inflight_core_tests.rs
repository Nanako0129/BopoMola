//! The keys in flight against the real core (docs/spec/windows-tip.md §5.4): the same keys typed at a host that answers each at once and at one that
//! pauses at random and then answers what has piled up. The document must end up the same, byte for byte, with the same texts sent on the way.
//!
//! Left out, because the specification says they differ: the left context (keys sent behind others carry none; neither side has one here) and a
//! Backspace with nothing composed (behind others it is eaten, else it is the app's). A key that has to see the answers in front of it and does not
//! get them in time is eaten; the typist here notices, waits and types it again.
//!
//! In its own file and only in this crate: the Linux client shares `client.rs` and must not need the core.
use crate::client::{self, ClientPort, ConnState, KeyAttempt, PeekFrameStatus, PendingKeyMeta, Pipelined, ReapResult, Reply, ERR_TIMEOUT_CODE};
use crate::keys::{self, Key, Mods};
use crate::poll::RowAction;
use crate::tip::{process_next_key_during_pending, process_pending_timer_reap, ApplyError, NextKeyOutcome, PendingKeySessionPort, TimerReapOutcome};
use shanjie_core::engine::{load_lexicon, Engine, Key as CoreKey, KeyKind, Layout};
use shanjie_core::lm::{CappedLexicon, Lm};
use shanjie_core::Lexicon;
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Out, ServerMsg};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, OnceLock};

struct Rng(u64);

impl Rng {
    /// splitmix64.
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

fn lexicon() -> Arc<Lexicon> {
    static L: OnceLock<Arc<Lexicon>> = OnceLock::new();
    L.get_or_init(|| load_lexicon(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon")).unwrap()).clone()
}

/// The language model, where it has been fetched (it is not in the repository, and CI on Windows does without). Hanyu Pinyin shows its window only with it.
fn model() -> Option<&'static (Arc<Lm>, Arc<CappedLexicon>)> {
    static M: OnceLock<Option<(Arc<Lm>, Arc<CappedLexicon>)>> = OnceLock::new();
    M.get_or_init(|| {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let lm = Lm::load(&data.join("lm/bigram.sjlm")).ok()?;
        let overlay = std::fs::read_to_string(data.join("lexicon/overlay-add.tsv")).unwrap();
        let capped = CappedLexicon::new(lexicon(), &overlay, &lm, None).unwrap();
        Some((Arc::new(lm), Arc::new(capped)))
    })
    .as_ref()
}

/// The host: one core, one context, and a clock. It answers in order; `pauses` says how long each answer takes.
struct Host {
    engine: Engine,
    now: u64,
    free_at: u64,
    pauses: Option<Rng>,
    answers: VecDeque<(u64, Vec<u8>)>,
    keys_seen: u32,
    /// English mixing is switched before these keys, as a settings change does it: what that sends goes out in front of the key's own text.
    switches: Vec<u32>,
    english: bool,
}

impl Host {
    fn key(&mut self, k: Key) -> Out {
        self.keys_seen += 1;
        let mut held = String::new();
        if self.switches.contains(&self.keys_seen) {
            self.english = !self.english;
            held = self.engine.set_english(self.english).unwrap().commit;
        }
        let key = CoreKey { kind: KeyKind::from_code(k.kind).unwrap(), ch: char::from_u32(k.ch).unwrap(), modifiers: k.modifiers };
        let o = self.engine.key(key).unwrap();
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        Out {
            config_gen: 0,
            ran: true,
            core_error: false,
            took_over: false,
            handled: o.handled,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: w(&(held + &o.commit)),
            preedit: w(&o.preedit),
            cursor_utf16: o.cursor_utf16,
            candidate_keys: o.candidate_keys as u8,
            user_word_marking: o.user_word_marking,
            user_word_result: o.user_word_result.map_or(0, |r| r as u8),
            candidate_selected: o.selected.map_or(-1, |s| s as i32),
            candidate_first: o.first,
            candidate_total: o.total,
            candidate_vertical: o.vertical as u8,
            candidate_columns: o.columns as u8,
            english_run_utf16_start: o.english_run_utf16_start,
            english_run_utf16_len: o.english_run_utf16_len,
            active_span_utf16_start: o.active_span_utf16_start,
            active_span_utf16_len: o.active_span_utf16_len,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidates: o.candidates.iter().map(|c| w(c)).collect(),
        }
    }
}

impl ClientPort for Host {
    fn now_ms(&self) -> u64 {
        self.now
    }
    fn now_us(&self) -> u64 {
        self.now * 1000
    }
    fn write_frame(&mut self, frame: &[u8], _deadline_ms: u64) -> Result<(), u32> {
        let (seq, m) = proto::decode_client(frame).unwrap();
        let ClientMsg::Key { key, .. } = m else { panic!("only keys are sent here") };
        let out = self.key(key);
        // Never so long that a key runs out of its 5 s.
        let delay = match &mut self.pauses {
            None => 0,
            Some(r) => match r.below(12) {
                0 => 600 + r.below(3_000),
                _ => r.below(30),
            },
        };
        self.free_at = (self.free_at.max(self.now) + delay).min(self.now + 4_500);
        self.answers.push_back((self.free_at, proto::encode_server(seq, &ServerMsg::Out(out)).unwrap()));
        Ok(())
    }
    fn read_frame_counted(&mut self, deadline_ms: u64) -> Result<Vec<u8>, (u32, usize)> {
        match self.answers.front() {
            Some((at, _)) if *at <= deadline_ms.max(self.now) => {
                let (at, f) = self.answers.pop_front().unwrap();
                self.now = self.now.max(at);
                Ok(f)
            }
            _ => {
                self.now = self.now.max(deadline_ms);
                Err((ERR_TIMEOUT_CODE, 0))
            }
        }
    }
    fn peek_pipe(&mut self) -> Result<PeekFrameStatus, u32> {
        Ok(match self.answers.front() {
            Some((at, f)) if *at <= self.now => PeekFrameStatus::Ready(f.len()),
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
    fn on_failed(&mut self, code: u32) {
        panic!("the connection failed: {code}");
    }
    fn on_refused(&mut self, _m: &ServerMsg) {
        panic!("a key was refused");
    }
    fn on_config_updated(&mut self, _cfg: ClientConfig) {}
}

/// The app's document and the text service in front of it.
struct App {
    host: Host,
    link: ConnState,
    /// Every text that went in for good, in order: what the core sent, and the characters it left to the app.
    sent: Vec<Vec<u16>>,
    preedit: Vec<u16>,
    window: bool,
    page_keys: bool,
    /// The window was open at some point of the key at hand.
    window_seen: bool,
    /// And it was picked from with letters.
    letters_seen: bool,
    /// Answers with the window open.
    windows: u32,
    /// Only letters go behind others.
    pinyin: bool,
    /// Letters that waited because the window on the screen is picked from with them.
    held: u32,
}

impl App {
    fn new(layout: Layout, letters: bool, switches: Vec<u32>, pauses: Option<Rng>) -> Self {
        let mut engine = Engine::with_lexicon(lexicon(), layout);
        if let (Layout::Pinyin, Some((lm, capped))) = (layout, model()) {
            engine.set_lm(lm.clone(), capped.clone());
        }
        engine.set_today(Some(20_000));
        engine.set_english(true).unwrap();
        engine.set_letter_select(letters).unwrap();
        let host = Host { engine, now: 1_000, free_at: 0, pauses, answers: VecDeque::new(), keys_seen: 0, switches, english: true };
        Self { host, link: ConnState::new(), sent: Vec::new(), preedit: Vec::new(), window: false, page_keys: false, window_seen: false, letters_seen: false, windows: 0, pinyin: matches!(layout, Layout::Flypy | Layout::Pinyin), held: 0 }
    }

    fn shown(&mut self, a: &crate::tip::KeyApplied<()>) {
        (self.window, self.page_keys) = (a.sel_open, a.page_keys_open);
    }

    /// One key; false: it was eaten without being sent. `behind`: how many keys went behind others.
    fn press(&mut self, vk: u32, mods: Mods, behind: &mut u32) -> bool {
        let t0 = self.host.now * 1000;
        self.window_seen = self.window;
        self.letters_seen = self.window && self.link.letters_pick;
        match process_next_key_during_pending(self, vk, mods, false, t0) {
            NextKeyOutcome::Applied { applied, .. } => {
                self.shown(&applied);
                if !applied.eaten {
                    // The app types what it is given.
                    self.sent.push(vec![keys::passthrough_ascii(vk, mods).expect("only typing keys here") as u16]);
                }
            }
            NextKeyOutcome::EnteredPendingWithUi(a) => self.shown(&a),
            NextKeyOutcome::EnteredPendingKeepUi => {}
            NextKeyOutcome::Pipelined(a) => {
                *behind += 1;
                if let Some(a) = a {
                    self.shown(&a);
                }
            }
            NextKeyOutcome::KeepStillPending(a) => {
                if let Some(a) = a {
                    self.shown(&a);
                }
                // Typed again by the caller, so a key that should have gone behind the others must not hide here.
                let letter = (0x41..=0x5A).contains(&vk);
                let picks = self.letters_seen && !mods.shift && b"ASDFGHJKL".contains(&(vk as u8));
                self.held += u32::from(picks);
                assert!(self.link.inflight.is_full() || vk == 0x28 || ((!letter || picks) && (self.window_seen || self.pinyin)), "vk {vk:#x} was eaten");
                return false;
            }
            NextKeyOutcome::Aborted { .. } | NextKeyOutcome::Passthrough => panic!("vk {vk:#x} was given up"),
        }
        true
    }

    fn timer(&mut self) {
        match process_pending_timer_reap(self) {
            TimerReapOutcome::Applied(a) => self.shown(&a),
            TimerReapOutcome::StillPending | TimerReapOutcome::NoPending => {}
            TimerReapOutcome::Failed | TimerReapOutcome::ApplyFailed => panic!("the keys in flight were given up"),
        }
    }

    /// Everything on its way arrives.
    fn settle(&mut self) {
        while !self.link.inflight.is_empty() {
            self.host.now = self.host.now.max(self.host.free_at);
            self.timer();
        }
    }
}

impl PendingKeySessionPort<()> for App {
    fn set_pending_ctx(&mut self) {}
    fn clear_pending_ctx(&mut self) {}
    fn field_refuses_text(&mut self) -> bool {
        false
    }
    fn has_comp(&self) -> bool {
        !self.preedit.is_empty()
    }
    fn live_page_keys_open(&self) -> bool {
        self.page_keys
    }
    fn live_sel_open(&self) -> bool {
        self.window
    }
    fn live_letters_pick(&self) -> bool {
        self.link.letters_pick
    }
    fn live_marked(&self) -> bool {
        self.link.marked
    }
    fn reset_last_char_kind(&mut self) {}
    fn end_stale_comp(&mut self) {
        panic!("a composition was given up");
    }
    fn end_comp_on_apply_err(&mut self) {
        panic!("the document refuses nothing here");
    }
    fn release_host(&mut self) {
        panic!("the host is never told to let go here");
    }
    fn doc_apply(&mut self, out: &Out) -> Result<(), ApplyError> {
        if !out.commit.is_empty() {
            self.sent.push(out.commit.clone());
        }
        self.preedit = out.preedit.clone();
        if out.candidate_selected >= 0 {
            self.window_seen = true;
            self.letters_seen |= out.candidate_keys == 1;
            self.windows += 1;
        }
        Ok(())
    }
    fn doc_apply_empty_escape(&mut self) -> bool {
        unreachable!()
    }
    fn insert_passthrough_ascii(&mut self, ch: char, _vk: u32, _mods: Mods) -> bool {
        self.sent.push(vec![ch as u16]);
        true
    }
    fn note_unhandled_passthrough(&mut self, _vk: u32, _mods: Mods) {}
    fn update_last_preedit(&mut self, _out: &Out) {}
    fn capture_ui_action(&mut self, out: &Out, _t_out: u64) -> RowAction<()> {
        crate::poll::row_action_for(out, Some(()))
    }
    fn now_us(&self) -> u64 {
        self.host.now * 1000
    }
    fn now_ms(&self) -> u64 {
        self.host.now
    }
    fn record_timing(&mut self, _event: u32, _a: u64, _b: u64) {}
    fn reap_pending_key(&mut self, wait_until_ms: Option<u64>) -> ReapResult {
        let (r, close) = client::reap_pending_key_conn(&mut self.link, &mut self.host, wait_until_ms);
        assert!(!close);
        r
    }
    fn escape_pending_key(&mut self) {
        unreachable!()
    }
    fn keys_in_flight(&self) -> usize {
        self.link.inflight.len()
    }
    fn front_key(&self) -> Option<u32> {
        self.link.inflight.front().map(|k| k.key_code())
    }
    fn window_while_composing(&self) -> bool {
        self.pinyin
    }
    fn ascii_on_cfg(&self) -> bool {
        true
    }
    fn key_scheme(&self) -> Option<u8> {
        None
    }
    fn allows_left_context_for(&self, _k: Key) -> bool {
        false
    }
    fn sample_allow_learning(&mut self) -> bool {
        false
    }
    fn read_left_context(&mut self) -> Vec<u16> {
        unreachable!()
    }
    fn send_key(&mut self, k: Key, composing: bool, allow_learning: bool, _left_context: Vec<u16>, meta: &PendingKeyMeta) -> Reply {
        match client::key_attempt_conn(&mut self.link, &mut self.host, 1, k, composing, allow_learning, &[], meta, true) {
            (KeyAttempt::Done(r), false) => r,
            _ => panic!("the connection was given up"),
        }
    }
    fn sample_pipeline(&mut self) -> (bool, bool) {
        (false, false)
    }
    fn pipeline_key(&mut self, k: Key, allow_learning: bool, meta: &PendingKeyMeta) -> Pipelined {
        client::key_pipeline_conn(&mut self.link, &mut self.host, 1, k, meta, allow_learning, true).0
    }
}

/// Letters at random hardly ever make a syllable of Hanyu Pinyin; these do.
const PINYIN: [&str; 16] = ["ni", "hao", "wo", "men", "shi", "zhong", "guo", "tian", "qi", "da", "jia", "xue", "sheng", "lai", "yi", "ge"];

/// A key someone typing might press; Backspace only while something is composed (see the top).
fn some_key(r: &mut Rng, composing: bool) -> (u32, Mods) {
    let shift = Mods { shift: true, ..Mods::default() };
    let symbols = [0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE];
    match r.below(100) {
        0..=54 => (0x41 + r.below(26) as u32, Mods::default()),
        55..=72 => (0x30 + r.below(10) as u32, Mods::default()),
        73..=81 => (0x20, Mods::default()),
        82..=88 if composing => (0x08, Mods::default()),
        89..=92 => (0x41 + r.below(26) as u32, shift),
        93 => (0x30 + r.below(10) as u32, shift),
        94 => (symbols[r.below(symbols.len() as u64) as usize], shift),
        _ => (symbols[r.below(symbols.len() as u64) as usize], Mods::default()),
    }
}

/// A run of `n` keys on `layout`, in every other one with `asdfghjkl` picking and more windows to pick from; how many of them went behind others, how many
/// answers had the window open, and how many letters waited for it.
fn same_text(layout: Layout, seed: u64, n: u32) -> (u32, u32, u32) {
    let letters = seed % 2 == 1;
    let mut r = Rng(seed);
    let switches: Vec<u32> = (0..2).map(|_| 1 + r.below(u64::from(n)) as u32).collect();
    let mut plain = App::new(layout, letters, switches.clone(), None);
    let mut typed = Vec::new();
    let mut syllable = "".bytes();
    for _ in 0..n {
        if layout == Layout::Pinyin && syllable.len() == 0 && r.below(3) != 0 {
            syllable = PINYIN[r.below(PINYIN.len() as u64) as usize].bytes();
        }
        let (vk, mods) = match syllable.next() {
            Some(c) => (u32::from(c.to_ascii_uppercase()), Mods::default()),
            None if letters && !plain.preedit.is_empty() && r.below(6) == 0 => (0x28, Mods::default()),
            None if letters && plain.window && r.below(2) == 0 => (u32::from(b"ASDFGHJKL"[r.below(9) as usize]), Mods::default()),
            None => some_key(&mut r, !plain.preedit.is_empty()),
        };
        typed.push((vk, mods));
        assert!(plain.press(vk, mods, &mut 0));
        assert!(plain.link.inflight.is_empty());
        plain.host.now += 100;
    }
    let mut paused = App::new(layout, letters, switches, Some(Rng(!seed)));
    let mut behind = 0;
    for (vk, mods) in &typed {
        while !paused.press(*vk, *mods, &mut behind) {
            paused.settle();
        }
        paused.host.now += 10 + r.below(150);
        if r.below(3) == 0 {
            paused.timer();
        }
    }
    paused.settle();
    let text = |a: &App| (a.sent.iter().map(|t| String::from_utf16(t).unwrap()).collect::<Vec<_>>(), String::from_utf16(&a.preedit).unwrap());
    assert_eq!(text(&paused), text(&plain), "seed {seed}, keys {:x?}", typed.iter().map(|(vk, m)| (vk, m.shift)).collect::<Vec<_>>());
    (behind, paused.windows, paused.held)
}

/// `runs`: how many, unless `INFLIGHT_RUNS` says otherwise. `windows`: at least so many answers a run have the window open, where the layout shows one while composing.
/// `holds`: letters can pick on this layout.
fn on(layout: Layout, first: u64, runs: u64, windows: u64, holds: bool) {
    let runs = std::env::var("INFLIGHT_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(runs);
    let (mut behind, mut open, mut held) = (0u64, 0u64, 0u64);
    for seed in first..first + runs {
        let (b, w, h) = same_text(layout, seed, 60);
        held += u64::from(h);
        behind += u64::from(b);
        open += u64::from(w);
    }
    println!("{runs} runs: {behind} keys went behind others, {open} answers with the window open, {held} letters waited for it");
    assert_eq!(held > 0, holds, "{held} letters waited for the window");
    assert!(behind > runs * 5 && open >= runs * windows, "{runs} runs: {behind} keys went behind others, {open} answers with the window open");
}

#[test]
fn a_pause_changes_no_text_on_the_standard_layout() {
    on(Layout::Standard, 1_000, 150, 0, true);
}

#[test]
fn a_pause_changes_no_text_on_the_eten_layout() {
    on(Layout::Eten, 2_000, 150, 0, true);
}

#[test]
fn a_pause_changes_no_text_in_double_pinyin() {
    on(Layout::Flypy, 3_000, 150, 20, false);
}

#[test]
fn a_pause_changes_no_text_in_hanyu_pinyin() {
    // With the model a run takes half a second.
    let (runs, windows) = if model().is_some() { (15, 20) } else { (150, 0) };
    on(Layout::Pinyin, 4_000, runs, windows, false);
}
