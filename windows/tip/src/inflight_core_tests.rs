//! The keys in flight against the real core (docs/spec/windows-tip.md §5.4): the same keys typed at a host that answers each at once and at one that
//! pauses at random and then answers what has piled up. The document must end up the same, byte for byte, with the same texts sent on the way.
//!
//! Left out, because the specification says they differ: the left context (keys sent behind others carry none; neither side has one here) and a
//! Backspace with nothing composed (behind others it is eaten, else it is the app's). A key that has to see the answers in front of it and does not
//! get them in time is eaten; the typist here notices, waits and types it again. Esc behind keys that can have nothing to do with a mark gives them up,
//! with the text; the typist waits first.
//!
//! In its own file and only in this crate: the Linux client shares `client.rs` and must not need the core.
use crate::client::{self, ClientPort, ConnState, KeyAttempt, PeekFrameStatus, PendingKeyMeta, Pipelined, ReapResult, Reply, ERR_TIMEOUT_CODE};
use crate::keys::{self, Key, KeypadNavKey, Mods};
use crate::poll::RowAction;
use crate::tip::{eat_repeat, keypad_key, process_next_key_during_pending, process_pending_timer_reap, ApplyError, NextKeyOutcome, PendingKeySessionPort, TimerReapOutcome};
use shanjie_core::engine::{load_lexicon, Engine, Key as CoreKey, KeyKind, Layout};
use shanjie_core::lm::{CappedLexicon, Lm};
use shanjie_core::Lexicon;
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Out, ServerMsg};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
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
    /// One answer in so many takes long.
    long: u64,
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
        Self::out(held, o)
    }

    fn out(held: String, o: shanjie_core::engine::Output) -> Out {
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
            Some(r) => match r.below(self.long) {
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
    /// The key habit the text service knows of, by which it lets Caps Lock go along or not (`keys::route_caps`).
    key_scheme: Option<u8>,
    /// Letters that waited because the window on the screen is picked from with them.
    held: u32,
    /// Something was marked on the screen at some point of the key at hand.
    mark_seen: bool,
    /// The key at hand, whether it repeats, and the one whose repeats are eaten.
    down: u32,
    is_repeat: bool,
    eat_repeats_of: Option<u32>,
    /// The symbol keypad is open.
    keypad: bool,
    seen: Seen,
}

/// What came up in a run with marks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Seen {
    /// Answers with a mark.
    marks: u32,
    /// Enters on a mark.
    enters: u32,
    /// Those that added a word, or found it there.
    added: u32,
    /// Repeats of an Enter on a mark, eaten.
    repeats: u32,
    /// Backspaces that waited for a mark.
    backspaces: u32,
    /// Escs that took a mark back, or waited to, with keys in flight.
    escs: u32,
    /// Of those, with Caps Lock on.
    caps_escs: u32,
    /// Enters on a mark with the keypad open, and those with keys in flight, which are eaten.
    keypad_enters: u32,
    keypad_eaten: u32,
}

impl std::ops::AddAssign for Seen {
    fn add_assign(&mut self, o: Self) {
        self.marks += o.marks;
        self.enters += o.enters;
        self.added += o.added;
        self.repeats += o.repeats;
        self.backspaces += o.backspaces;
        self.escs += o.escs;
        self.caps_escs += o.caps_escs;
        self.keypad_enters += o.keypad_enters;
        self.keypad_eaten += o.keypad_eaten;
    }
}

const BACKSPACE: u32 = 0x08;
const ENTER: u32 = 0x0D;
const ESC: u32 = 0x1B;
const DOWN: u32 = 0x28;

/// Enter, Esc, the cursor keys and Delete: never sent behind others.
fn waits(vk: u32) -> bool {
    matches!(vk, ENTER | ESC | 0x23..=DOWN | 0x2E)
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
        let host = Host { engine, now: 1_000, free_at: 0, pauses, long: 12, answers: VecDeque::new(), keys_seen: 0, switches, english: true };
        Self { host, link: ConnState::new(), sent: Vec::new(), preedit: Vec::new(), window: false, page_keys: false, window_seen: false, letters_seen: false, windows: 0, pinyin: matches!(layout, Layout::Flypy | Layout::Pinyin), key_scheme: None, held: 0, mark_seen: false, down: 0, is_repeat: false, eat_repeats_of: None, keypad: false, seen: Seen::default() }
    }

    /// With marking on, and the user's words in `dir`.
    fn marking(layout: Layout, key_scheme: u8, dir: &Path, pauses: Option<Rng>) -> Self {
        let mut a = Self::new(layout, false, Vec::new(), pauses);
        a.key_scheme = Some(key_scheme);
        a.host.long = 5;
        let e = &mut a.host.engine;
        e.set_key_scheme(u32::from(key_scheme)).unwrap();
        e.set_learning(true);
        e.learning_open(dir).unwrap();
        assert_eq!(e.user_words_open(dir), None);
        e.set_user_word_marking(true);
        a
    }

    fn shown(&mut self, a: &crate::tip::KeyApplied<()>) {
        (self.window, self.page_keys) = (a.sel_open, a.page_keys_open);
        // The window takes its place.
        self.keypad &= !self.window;
    }

    /// A key that the open keypad takes. A symbol closes it; `false`: with keys in flight nothing is typed.
    fn keypad_press(&mut self, nav: KeypadNavKey, vk: u32, is_repeat: bool) -> bool {
        match nav {
            KeypadNavKey::Escape => {
                if !self.link.may_be_marked(self.has_comp()) {
                    self.settle();
                }
                self.keypad = false;
            }
            KeypadNavKey::Enter | KeypadNavKey::Slot(_) if !is_repeat => {
                self.eat_repeats_of = Some(vk);
                if !self.link.inflight.is_empty() {
                    self.timer();
                    return false;
                }
                if self.preedit.is_empty() {
                    self.sent.push("、".encode_utf16().collect());
                } else {
                    let out = Host::out(String::new(), self.host.engine.insert_symbol("、").unwrap().unwrap());
                    self.link.marked = out.user_word_marking;
                    self.doc_apply(&out).unwrap();
                    (self.window, self.page_keys) = (out.candidate_selected >= 0, keys::page_keys_open(&out));
                }
                self.keypad = false;
            }
            _ => {}
        }
        true
    }

    /// One key; false: it was eaten without being sent. `behind`: how many keys went behind others.
    fn press(&mut self, vk: u32, mods: Mods, behind: &mut u32) -> bool {
        self.press_or_repeat(vk, mods, false, behind)
    }

    /// As `OnKeyDown` does it.
    fn press_or_repeat(&mut self, vk: u32, mods: Mods, is_repeat: bool, behind: &mut u32) -> bool {
        (self.down, self.is_repeat) = (vk, is_repeat);
        let (eat, down) = eat_repeat(self.eat_repeats_of, vk, is_repeat, false);
        self.eat_repeats_of = down;
        if eat {
            self.seen.repeats += 1;
            return true;
        }
        let in_flight = !self.link.inflight.is_empty();
        if keys::is_keypad_hotkey(vk, mods) {
            // With keys in flight it does not open.
            self.keypad = !self.keypad && !in_flight;
            return self.keypad || !in_flight;
        }
        if self.keypad {
            let marked = self.has_comp() && self.link.marked;
            self.seen.keypad_enters += u32::from(vk == ENTER && marked && !is_repeat);
            self.seen.keypad_eaten += u32::from(vk == ENTER && marked && !is_repeat && in_flight);
            if let Some(nav) = keypad_key(vk, mods, marked, in_flight) {
                return self.keypad_press(nav, vk, is_repeat);
            }
        }
        if vk == ESC && in_flight {
            if self.link.may_be_marked(self.has_comp()) {
                self.seen.escs += 1;
                self.seen.caps_escs += u32::from(mods.caps);
            } else {
                self.settle();
            }
        }
        let t0 = self.host.now * 1000;
        self.window_seen = self.window;
        self.letters_seen = self.window && self.link.letters_pick;
        self.mark_seen = self.link.marked;
        match process_next_key_during_pending(self, vk, mods, false, t0) {
            NextKeyOutcome::Applied { applied, .. } => {
                self.shown(&applied);
                if !applied.eaten {
                    // The app types what it is given.
                    self.sent.push(vec![keys::passthrough_ascii(vk, mods).unwrap_or_else(|| panic!("vk {vk:#x} went to the app")) as u16]);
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
                let app_backspace = vk == BACKSPACE && self.link.inflight.len() == 1 && matches!(self.front_key(), Some(ENTER | ESC));
                let marked = vk == BACKSPACE && self.mark_seen;
                self.seen.backspaces += u32::from(marked);
                assert!(self.link.inflight.is_full() || waits(vk) || mods.caps || app_backspace || marked || ((!letter || picks) && (self.window_seen || self.pinyin)), "vk {vk:#x} was eaten");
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
    fn eat_repeats_of(&mut self, vk: u32) {
        if self.down == vk {
            self.eat_repeats_of = Some(vk);
        }
    }
    fn eats_repeat(&mut self, vk: u32) -> bool {
        let (eat, down) = eat_repeat(self.eat_repeats_of, vk, self.is_repeat, false);
        self.eat_repeats_of = down;
        self.seen.repeats += u32::from(eat);
        eat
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
        self.mark_seen |= out.user_word_marking;
        self.seen.marks += u32::from(out.user_word_marking);
        self.seen.enters += u32::from(out.user_word_result != 0);
        self.seen.added += u32::from(matches!(out.user_word_result, 1 | 2));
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
        self.key_scheme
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

/// Folders of one run, gone with it.
struct Folders(PathBuf);

impl Folders {
    fn new(what: &str) -> Self {
        let d = std::env::temp_dir().join(format!("shanjie-tip-marks-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in ["plain", "paused"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        Self(d)
    }

    fn words(&self, sub: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(sub).join(shanjie_core::user_store::FILE)).ok()
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Ctrl+Alt+comma: the symbol keypad opens or closes.
const KEYPAD: (u32, Mods, bool) = (0xBC, Mods { shift: false, ctrl: true, alt: true, win: false, caps: false }, false);

/// One syllable each, as it is typed. Letters at random make too few to mark.
fn syllables(layout: Layout) -> &'static [&'static str] {
    match layout {
        Layout::Eten => &["ne3", "hz3", "xo3", "/4", "da4", "te8 "],
        _ => &["su3", "cl3", "ji3", "g4", "284", "wu0 ", "5j/ "],
    }
}

/// A run of about `n` keys with a word marked again and again, and Enter, Esc, Backspace and Delete pressed on it; Enter is held down now and then. The
/// text, the composition and the user's words end up the same. Now and then the symbol keypad is open over it. All three key habits, one after the other; under the Microsoft one Caps Lock is on now and
/// then, where it changes nothing but Shift with a letter. Under the others a key with it is the app's.
fn same_marks(layout: Layout, seed: u64, n: usize) -> Seen {
    let folders = Folders::new(&format!("{seed}"));
    let mut r = Rng(seed);
    let key_scheme = [1, 0, 1, 2][(seed % 4) as usize];
    let mut caps = false;
    let mut plain = App::marking(layout, key_scheme, &folders.0.join("plain"), None);
    let mut typed: Vec<(u32, Mods, bool)> = Vec::new();
    let (none, shift) = (Mods::default(), Mods { shift: true, ..Mods::default() });
    while typed.len() < n {
        let comp = !plain.preedit.is_empty();
        if key_scheme == 1 && r.below(12) == 0 {
            caps = !caps;
        }
        // On a mark, half of the time what is there for it.
        let what = if plain.link.marked && r.below(2) == 0 { [13, 13, 14, 15, 16, 17][r.below(6) as usize] } else { r.below(20) };
        let mut next: Vec<(u32, Mods, bool)> = match what {
            0..=9 => syllables(layout)[r.below(syllables(layout).len() as u64) as usize]
                .bytes()
                .map(|c| match c {
                    b' ' => 0x20,
                    b'/' => 0xBF,
                    c => u32::from(c.to_ascii_uppercase()),
                })
                .map(|vk| (vk, none, false))
                .collect(),
            // A mark under the keypad, a key that may end it, and Enter.
            10 if comp && !plain.keypad && !plain.window && r.below(2) == 0 => {
                let (vk, mods) = [(ENTER, none), (0x27, shift), (0x25, shift), (BACKSPACE, none)][r.below(4) as usize];
                vec![KEYPAD, (0x25, shift, false), (vk, mods, false), (ENTER, none, false)]
            }
            10..=12 if comp => (0..1 + r.below(4)).map(|_| ([0x25, 0x25, 0x25, 0x27, 0x24, 0x23][r.below(6) as usize], shift, false)).collect(),
            // With Shift and no mark it sends the text and starts a new line in the app, which a late answer cannot do any more.
            13 | 14 if comp => vec![(ENTER, if plain.link.marked && r.below(3) == 0 { shift } else { none }, false)],
            15 if comp => vec![(ESC, none, false)],
            16 if comp => vec![(BACKSPACE, none, false)],
            17 if comp => vec![(0x2E, none, false)],
            18 if comp => vec![([0x25, 0x27, 0x24, 0x23][r.below(4) as usize], none, false)],
            _ => {
                let (vk, mods) = some_key(&mut r, comp);
                vec![(vk, mods, false)]
            }
        };
        for (vk, mods, _) in next.iter_mut().filter(|(vk, mods, _)| !keys::is_keypad_hotkey(*vk, *mods)) {
            mods.caps = caps && !(mods.shift && (0x41..=0x5A).contains(vk));
        }
        // Held down: only an Enter on a mark repeats here, for the repeats of one that sent the text are the app's.
        let enters = plain.seen.enters;
        for (i, (vk, mods, _)) in next.iter().enumerate() {
            if waits(*vk) && plain.preedit.is_empty() {
                next.truncate(i);
                break;
            }
            assert!(plain.press(*vk, *mods, &mut 0));
            plain.host.now += 100;
        }
        if plain.seen.enters > enters {
            for _ in 0..r.below(9) {
                let mods = Mods { caps, ..none };
                next.push((ENTER, mods, true));
                assert!(plain.press_or_repeat(ENTER, mods, true, &mut 0));
            }
        }
        typed.append(&mut next);
    }
    let mut paused = App::marking(layout, key_scheme, &folders.0.join("paused"), Some(Rng(!seed)));
    for (vk, mods, is_repeat) in &typed {
        while !paused.press_or_repeat(*vk, *mods, *is_repeat, &mut 0) {
            paused.settle();
        }
        paused.host.now += 10 + r.below(150);
        if r.below(3) == 0 {
            paused.timer();
        }
    }
    paused.settle();
    let state = |a: &App, sub: &str| {
        let sent: Vec<String> = a.sent.iter().map(|t| String::from_utf16(t).unwrap()).collect();
        (sent, String::from_utf16(&a.preedit).unwrap(), a.link.marked, folders.words(sub))
    };
    assert_eq!(state(&paused, "paused"), state(&plain, "plain"), "seed {seed}, key scheme {key_scheme}, keys {:x?}", typed.iter().map(|(vk, m, rep)| (vk, m.shift, m.caps, *rep)).collect::<Vec<_>>());
    paused.seen
}

#[test]
fn a_pause_changes_nothing_about_a_mark() {
    let runs = std::env::var("INFLIGHT_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(200u64);
    for (layout, first) in [(Layout::Standard, 5_000), (Layout::Eten, 6_000)] {
        let mut seen = Seen::default();
        for seed in first..first + runs {
            seen += same_marks(layout, seed, 120);
        }
        println!("{runs} runs: {seen:?}");
        let Seen { marks, enters, added, repeats, backspaces, escs, caps_escs, keypad_enters, keypad_eaten } = seen;
        let enough = [(marks, 1), (enters, 3), (added, 10), (repeats, 1), (backspaces, 40), (escs, 20), (caps_escs, 200), (keypad_enters, 5), (keypad_eaten, 20)].iter().all(|&(n, of)| u64::from(n) > runs / of);
        assert!(enough, "{runs} runs: {seen:?}");
    }
}

/// 你好 and the cursor between them, so that all four keys that can begin a mark move it.
fn between(a: &mut App) {
    for vk in [0x53, 0x55, 0x33, 0x43, 0x4C, 0x33, 0x25] {
        assert!(a.press(vk, Mods::default(), &mut 0));
    }
}

/// Every key there is, with everything that can be held down, under each key habit: what the text service sends for it begins a mark in the core, or
/// `begins_mark` says that it cannot; and on a mark it adds the word, or `adds_marked` says that it does not.
#[test]
fn a_key_that_begins_a_mark_or_adds_it_is_known_to() {
    let folders = Folders::new("known");
    let (mut begun, mut with_caps, mut added) = (0, 0, 0);
    for key_scheme in 0..=2u8 {
        for held in 0..32u32 {
            let raw = Mods { shift: held & 1 != 0, ctrl: held & 2 != 0, alt: held & 4 != 0, win: held & 8 != 0, caps: held & 16 != 0 };
            for vk in 0..=0xFFu32 {
                let Some(k) = keys::map_key(vk, keys::route_caps(vk, raw, Some(key_scheme), false, false), false) else { continue };
                let mut a = App::marking(Layout::Standard, key_scheme, &folders.0.join("plain"), None);
                between(&mut a);
                let marks = a.host.key(k).user_word_marking;
                assert_eq!(client::begins_mark(k), marks, "key scheme {key_scheme}, vk {vk:#x}, held down {held:#b}");
                begun += u32::from(marks);
                with_caps += u32::from(marks && raw.caps);

                let mut a = App::marking(Layout::Standard, key_scheme, &folders.0.join("plain"), None);
                between(&mut a);
                assert!(a.press(0x24, Mods { shift: true, ..Mods::default() }, &mut 0) && a.link.marked);
                let adds = a.host.key(k).user_word_result != 0;
                assert_eq!(client::adds_marked(k), adds, "key scheme {key_scheme}, vk {vk:#x}, held down {held:#b}, on a mark");
                added += u32::from(adds);
            }
        }
    }
    assert_eq!((begun, with_caps), (16, 4), "four keys under each habit, and with Caps Lock under the Microsoft one");
    assert_eq!(added, 8, "Enter, alone and with Shift");
}

/// Shift and a cursor key, a pause, and Esc: the mark goes and the text stays, with Caps Lock on too.
#[test]
fn esc_in_a_pause_takes_back_a_mark_nobody_has_seen() {
    let folders = Folders::new("esc");
    for caps in [false, true] {
        for vk in [0x25, 0x27, 0x24, 0x23] {
            let mut a = App::marking(Layout::Standard, 1, &folders.0.join("plain"), None);
            between(&mut a);
            a.host.free_at = a.host.now + 700;
            assert!(a.press(vk, Mods { shift: true, caps, ..Mods::default() }, &mut 0));
            assert!(!a.link.inflight.is_empty() && !a.link.marked, "the answer is on its way");
            while !a.press(ESC, Mods { caps, ..Mods::default() }, &mut 0) {
                a.settle();
            }
            a.settle();
            assert_eq!((String::from_utf16(&a.preedit).unwrap().as_str(), a.link.marked, a.seen.marks, a.seen.escs), ("你好", false, 1, 1), "vk {vk:#x}, Caps Lock {caps}");
        }
    }
}

/// Over marked text with the keypad open, a pause, and Enter behind a key that may end the mark. Answered at once, that Enter types a symbol; in the pause
/// it may be eaten, but the text is never sent.
#[test]
fn an_enter_under_the_keypad_does_not_send_the_text_in_a_pause() {
    let (none, shift) = (Mods::default(), Mods { shift: true, ..Mods::default() });
    for (before, plain, paused) in [
        ((ENTER, none), "你、好", "你好"),
        ((0x27, shift), "你好、", "你好"),
        ((BACKSPACE, none), "你、", "你"),
        ((0x25, shift), "你好", "你好"),
    ] {
        for (pause, expected) in [(0, plain), (700, paused)] {
            let folders = Folders::new("keypad");
            let mut a = App::marking(Layout::Standard, 1, &folders.0.join("plain"), None);
            for vk in [0x53, 0x55, 0x33, 0x43, 0x4C, 0x33] {
                assert!(a.press(vk, none, &mut 0));
            }
            assert!(a.press(KEYPAD.0, KEYPAD.1, &mut 0) && a.press(0x25, shift, &mut 0));
            assert!(a.link.marked && a.keypad);
            a.host.free_at = a.host.now + pause;
            assert!(a.press(before.0, before.1, &mut 0));
            assert_eq!(a.link.inflight.len(), usize::from(pause > 0));
            a.host.now += 90;
            assert_eq!(a.press(ENTER, none, &mut 0), pause == 0, "after {before:x?}", before = before.0);
            a.settle();
            assert_eq!((a.sent.len(), String::from_utf16(&a.preedit).unwrap().as_str()), (0, expected), "vk {:#x}, a pause of {pause} ms", before.0);
        }
    }
}
