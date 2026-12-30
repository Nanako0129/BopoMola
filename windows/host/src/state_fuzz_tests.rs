//! Random state-machine tests of the engine module (STATE-FUZZ-1), on the shipping models, with fixed seeds: any settings, any keys, clicks, pages and
//! symbols, settings that change in the middle of a composition, another connection that asks in between. Runs on every platform. `STATE_FUZZ_SEED` and
//! `STATE_FUZZ_EPISODES` run other or more rounds by hand. A failure prints the seed, the settings and the last steps: synthetic keys, never a user's.
//!
//! - `every_answer_is_one_the_client_takes`: a client closes the connection on an answer that fails its own checks (`proto::out_ok`, or no frame
//!   at all for an old DLL), which ends the composition, so no state of the engine may lead to one.
//! - `no_text_is_lost_whatever_changes_in_between`: the text a connection gets is, key by key, what a core of its own gives for the same calls.
use crate::engine::{self, probe, Answer, LearnAuth, Owner, SharedHandle};
use crate::profile::ClientPolicy;
use crate::testkit::{check, chr, fail, installed, kind, quiet, repo_root, restore_test_baseline, w, Direct, Need, DOWN, ENTER, ONE_AT_A_TIME};
use shanjie_win_proto::compat::{to_wire, WireVer};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::{self as proto, Key, Out, PollResult, ServerMsg};
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const NO_LEARNING: LearnAuth = LearnAuth { write: false, read: false };

/// splitmix64: a fixed seed, the same steps every run, on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n)) as u32
    }
    fn coin(&mut self) -> bool {
        self.next() & 1 == 1
    }
    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u32) as usize]
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

struct Session {
    _one: MutexGuard<'static, ()>,
    /// The tables every engine of the test is built from.
    tables: SharedHandle,
}

fn session() -> Session {
    let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    settle();
    let src = Direct::with_settings(&Settings::default());
    // SAFETY: a live engine of this thread.
    let tables = unsafe { engine::share(src.0) }.need("the tables are shared");
    Session { _one: one, tables }
}

impl Session {
    /// An engine built for `s` (its layout and packs too), installed with nobody composing.
    fn use_settings(&self, s: &Settings) {
        engine::install_rebuilt(engine::rebuild_from_shared(&self.tables, repo_root(), s).need("a rebuilt engine"), s);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(o) = probe::owner() {
            engine::release(o);
        }
        self.use_settings(&Settings::default());
        restore_test_baseline();
    }
}

fn settle() {
    let until = Instant::now() + Duration::from_secs(60);
    while !probe::idle() || !probe::pred_idle() {
        check(Instant::now() < until, "the job threads come to rest");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn owner(conn: u64) -> Owner {
    Owner { conn: (1 << 42) + conn, ctx: 1 }
}

/// Asks again while the job threads hold the engine, as the client does.
fn answer(mut ask: impl FnMut() -> Answer) -> Out {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match ask() {
            Answer::Out(o) => return o,
            Answer::Busy => check(Instant::now() < until, "the engine answers"),
            Answer::NotReady => fail("the engine is there"),
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The DLL of a release that speaks `ver`; the one of today is of this build.
fn dll(ver: WireVer) -> engine::OwnerDll {
    engine::OwnerDll { ver, same_build: !ver.is_old() }
}

/// One key; `full_width` is what the connection remembers for the document (conn.rs), and is kept as the core leaves it.
fn key(ver: WireVer, me: Owner, k: Key, full_width: &mut bool) -> Out {
    let before = *full_width;
    answer(|| {
        let (a, now) = engine::key_from_dll(dll(ver), me, k, ClientPolicy::chat_desktop(), &[], NO_LEARNING, before);
        *full_width = now;
        a
    })
}

/// The keys of real syllables: whole words are what fills a composition and opens windows with something in them.
fn word(layout: u8, r: &mut Rng) -> Vec<Key> {
    let s = match layout {
        2 => r.of(&["nihk", "uiui", "womf", "de", "jbtm", "vsgo"]),
        3 => r.of(&["nihao", "shi", "women", "xian", "zhongguo"]),
        1 => r.of(&["n3", "hz3", "x8", "g4", "de1"]),
        _ => r.of(&["su3", "cl3", "ji3", "g4", "rup ", "a8 ", "2k7", "su3cl3", "g4g4", "hk4g4"]),
    };
    s.chars().map(|c| if c == ' ' { kind(2) } else { chr(c) }).collect()
}

/// `n` units, mostly marks: a long run of syllables is decoded anew at every key.
fn filled(n: u32) -> Vec<Key> {
    (0..n).flat_map(|i| if i % 8 == 0 { "su3".chars().map(chr).collect() } else { vec![Key { modifiers: 1, ..chr(',') }] }).collect()
}

fn any_key(r: &mut Rng) -> Key {
    let modifiers = match r.below(20) {
        0..=2 => 1,
        3 => 2,
        4 => 4,
        5 => 16,
        6 => 17,
        _ => 0,
    };
    let (kind, ch) = match r.below(100) {
        0..=54 => (1, u32::from(r.of(b"1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-3467`=[]\\'"))),
        55..=57 => (16, u32::from(r.of(b"0123456789.+-*/="))),
        58..=72 => (10, 0),
        _ => (2 + r.below(14), 0),
    };
    Key { kind, ch, modifiers }
}

fn any_settings(r: &mut Rng) -> Settings {
    Settings {
        key_scheme: r.below(3) as u8,
        layout: r.of(&[0, 0, 0, 1, 2, 2, 3]),
        punct_layout: r.below(4) as u8,
        rerank: r.coin(),
        prediction: r.coin(),
        ..change(&Settings::default(), r, 8)
    }
}

/// `s` with up to `n` of the settings that apply to the running engine set anew.
fn change(s: &Settings, r: &mut Rng, n: u32) -> Settings {
    let mut s = s.clone();
    for _ in 0..r.below(n + 1) {
        let on = r.coin();
        match r.below(24) {
            0 => s.key_scheme = r.below(3) as u8,
            1 => s.punct_layout = r.below(4) as u8,
            2 => s.ctrl_punct = on,
            3 => s.symbol_menu = on,
            4 => s.space_behavior = r.below(3) as u8,
            5 => (s.half_punct, s.half_punct_mask) = (on, r.next() as u32 & 0x07FF_FFFF),
            6 => s.candidate_forward = on,
            7 => s.prediction = on,
            8 => s.abbreviation = on,
            9 => s.english = on,
            10 => s.english_reversal_guard = on,
            11 => s.english_key_order = on,
            12 => s.english_overwrite = on,
            13 => s.english_raw_preedit = on,
            14 => s.fuzzy_flags = r.below(64),
            15 => s.tone3_sandhi = on,
            16 => s.candidate_vertical = on,
            // `None` where only the older `ctrl_punct` and `symbol_menu` were ever stored.
            17 => s.ctrl_punct_mode = r.of(&[None, Some(0), Some(1), Some(2)]),
            18 => s.backtick_key = r.of(&[None, Some(0), Some(1), Some(2), Some(3)]),
            19 => s.shift_punct = r.below(2) as u8,
            20 => s.shift_letter = r.below(3) as u8,
            21 => s.english_lower_first = on,
            22 => s.selection_keys = on as u8,
            _ => s.shift_enter_commit_only = on,
        }
    }
    s
}

/// The steps so far, for the message of a failure.
struct Trail {
    seed: u64,
    settings: Settings,
    steps: Vec<String>,
}

impl Trail {
    fn need(&self, ok: bool, what: &str, o: Option<&Out>) {
        if ok {
            return;
        }
        let s = &self.settings;
        eprintln!("seed {} layout {} scheme {} punct {} vertical {} english {} abbreviation {} prediction {} rerank {} fuzzy {}", self.seed, s.layout, s.key_scheme, s.punct_layout, s.candidate_vertical, s.english, s.abbreviation, s.prediction, s.rerank, s.fuzzy_flags);
        eprintln!("after {} steps, the last: {}", self.steps.len(), self.steps[self.steps.len().saturating_sub(16)..].join(" | "));
        if let Some(o) = o {
            eprintln!(
                "handled {} commit {} preedit {} cursor {} candidates {} (longest {}) selected {} first {} total {} vertical {} columns {} english {}+{} active {}+{} unfinished {}+{}",
                o.handled, o.commit.len(), o.preedit.len(), o.cursor_utf16, o.candidates.len(), o.candidates.iter().map(Vec::len).max().unwrap_or(0), o.candidate_selected, o.candidate_first,
                o.candidate_total, o.candidate_vertical, o.candidate_columns, o.english_run_utf16_start, o.english_run_utf16_len, o.active_span_utf16_start, o.active_span_utf16_len,
                o.unfinished_span_utf16_start, o.unfinished_span_utf16_len
            );
        }
        fail(what);
    }

    /// The client of `ver` takes `o`, and every offset in it stands between two characters.
    fn takes(&self, ver: WireVer, o: &Out) {
        self.need(proto::out_ok(o), "the answer passes the client's checks", Some(o));
        self.need(to_wire(ver, 1, &ServerMsg::Out(o.clone())).is_some(), "the answer can be sent", Some(o));
        let letters = o.candidate_selected >= 0 && self.settings.selection_keys == 1 && self.settings.layout < 2 && ver.knows_v20_habits();
        self.need(o.candidate_keys == 0 || letters, "the letters are named only where they pick", Some(o));
        let between = |at: u32| o.preedit.get(at as usize).is_none_or(|u| !(0xDC00..0xE000).contains(u));
        let ends = [(o.cursor_utf16, 0), (o.english_run_utf16_start, o.english_run_utf16_len), (o.active_span_utf16_start, o.active_span_utf16_len), (o.unfinished_span_utf16_start, o.unfinished_span_utf16_len)];
        self.need(ends.iter().all(|(s, l)| between(*s) && between(s + l)), "no offset cuts a character", Some(o));
    }
}

#[test]
fn every_answer_is_one_the_client_takes() {
    let host = session();
    let first = env("STATE_FUZZ_SEED", 1);
    let (mut windows, mut commits, mut english, mut snaps, mut long) = (0, 0, 0, 0, 0);
    let (mut letters, mut old_client, mut other_layout) = (0u32, 0u32, 0u32);
    for seed in first..first + env("STATE_FUZZ_EPISODES", 16) {
        let mut r = Rng(seed);
        let ver = r.of(&[WireVer::V21, WireVer::V21, WireVer::V21, WireVer::V20, WireVer::V19, WireVer::V18, WireVer::V17, WireVer::V12]);
        // On at the start, or the few episodes would hardly meet it with every kind of layout and client. `change` turns it off now and then.
        let settings = Settings { selection_keys: 1, ..any_settings(&mut r) };
        let mut t = Trail { seed, settings, steps: Vec::new() };
        host.use_settings(&t.settings);
        let (me, other) = (owner(2 * seed), owner(2 * seed + 1));
        let (mut acked, mut wide) = (0, false);
        for _ in 0..90 {
            let mut keys = Vec::new();
            let mut out = None;
            match r.below(100) {
                0..=25 => keys = word(t.settings.layout, &mut r),
                26..=29 => keys = r.of(&["hello", "ok ", "meeting", "3c"]).chars().map(chr).collect(),
                // A sentence with nothing picked: 33 units, now and then past 64 (what a candidate may hold) and past the cap of 128. Then it is
                // sent: every key of a long composition decodes all of it.
                30 => {
                    let units = r.of(&[33, 33, 33, 70, 135]);
                    while keys.len() < 2 * units {
                        keys.extend(word(t.settings.layout, &mut r));
                    }
                    keys.push(kind(ENTER));
                    long += 1;
                }
                31..=36 => {
                    let i = r.below(12);
                    t.steps.push(format!("pick {i}"));
                    out = Some(answer(|| engine::pick_with_auth(me, i, NO_LEARNING)));
                }
                37..=39 => {
                    let d = if r.coin() { 1 } else { -1 };
                    t.steps.push(format!("page {d}"));
                    out = Some(answer(|| engine::page_with_auth(me, d, NO_LEARNING)));
                }
                40..=41 => {
                    let s = r.of(&["，", "😀", "𠀀", "a"]);
                    t.steps.push(format!("symbol {s}"));
                    out = Some(answer(|| engine::insert_symbol_with_auth(me, &w(s), NO_LEARNING)));
                }
                42..=43 => {
                    let on = r.coin();
                    t.steps.push(format!("ascii {on}"));
                    out = Some(answer(|| engine::set_ascii_with_auth(me, on, NO_LEARNING)));
                }
                44..=48 => {
                    t.steps.push("word, poll".into());
                    for k in word(t.settings.layout, &mut r) {
                        t.takes(ver, &key(ver, me, k, &mut wide));
                    }
                    if r.coin() {
                        settle();
                    }
                    if let PollResult::Snapshot { snap, out } = engine::poll(me, acked).what {
                        t.need(proto::snapshot_ok(&out), "the snapshot passes the client's checks", Some(&out));
                        t.takes(ver, &out);
                        acked = snap;
                        snaps += 1;
                    }
                }
                49..=51 => {
                    t.settings = change(&t.settings, &mut r, 2);
                    t.steps.push("settings".into());
                    engine::apply_settings_in_place(&t.settings);
                }
                52 => {
                    t.steps.push("another connection".into());
                    let o = key(WireVer::V21, other, chr('s'), &mut false);
                    t.takes(WireVer::V21, &o);
                    engine::release(other);
                }
                _ => keys.push(any_key(&mut r)),
            }
            for k in keys {
                t.steps.push(format!("{}:{:?}+{}", k.kind, char::from_u32(k.ch).unwrap_or('?'), k.modifiers));
                let o = key(ver, me, k, &mut wide);
                t.need(!o.core_error, "the core does not fail", Some(&o));
                t.takes(ver, &o);
                windows += u32::from(o.candidate_selected >= 0);
                let on = t.settings.selection_keys == 1 && o.candidate_selected >= 0;
                letters += u32::from(o.candidate_keys == 1);
                old_client += u32::from(on && !ver.knows_v20_habits() && t.settings.layout < 2);
                other_layout += u32::from(on && ver.knows_v20_habits() && t.settings.layout >= 2);
                commits += u32::from(!o.commit.is_empty());
                english += u32::from(o.english_run_utf16_len > 0);
            }
            if let Some(o) = out {
                t.takes(ver, &o);
            }
        }
        engine::release(me);
    }
    eprintln!("windows picked by letters {letters}; by digits with the setting on: old client {old_client}, other layout {other_layout}");
    eprintln!("windows {windows} commits {commits} english {english} snapshots {snaps} long sentences {long}");
    if first == 1 {
        check(windows > 500 && commits > 50 && english > 100 && snaps >= 3 && long >= 8, "the walk saw windows, sent text, English runs, snapshots and long sentences");
        check(letters > 10 && old_client > 3 && other_layout > 100, "the walk saw windows the letters pick in, and those where they do not with the setting on");
    }
}

/// The two settings whose setters may send text (shanjie.h: an open run ends as a token, and a composition that is full then goes out).
fn on_the_core(core: &Direct, old: &Settings, new: &Settings) -> Vec<u16> {
    let mut sent = Vec::new();
    if old.abbreviation != new.abbreviation {
        sent.extend(core.set_abbreviation(new.abbreviation).commit);
    }
    if old.english != new.english {
        sent.extend(core.set_english(new.english).commit);
    }
    sent
}

#[derive(Clone, Copy)]
enum Step {
    Key(Key),
    Set { english: bool, abbreviation: bool },
    /// Another connection asks for things that are the owner's.
    NotTheOwner,
}

#[test]
fn no_text_is_lost_whatever_changes_in_between() {
    let host = session();
    let first = env("STATE_FUZZ_SEED", 1);
    let (mut by_setting, mut commits) = (0, 0);
    for seed in first..first + env("STATE_FUZZ_EPISODES", 8) {
        let mut r = Rng(seed ^ 0x7E57);
        let mut s = Settings { key_scheme: 1, english: r.coin(), abbreviation: r.coin(), rerank: false, prediction: false, ..Settings::default() };
        let mut t = Trail { seed, settings: s.clone(), steps: Vec::new() };
        host.use_settings(&s);
        let core = Direct::with_settings(&s);
        let (me, other) = (owner(2 * seed), owner(2 * seed + 1));
        let (mut got, mut want): (Vec<u16>, Vec<u16>) = (Vec::new(), Vec::new());
        let mut wide = false;
        for _ in 0..60 {
            let mut steps: Vec<Step> = Vec::new();
            match r.below(100) {
                0..=34 => steps.extend(word(0, &mut r).into_iter().map(Step::Key)),
                // Full to about the cap with a number or an English run open: where a setting has text to send. Then a few more keys, or none, and Enter.
                35..=39 => {
                    steps.extend([Step::Key(kind(ENTER)), Step::Set { english: true, abbreviation: false }]);
                    steps.extend(filled(126 + r.below(2)).into_iter().map(Step::Key));
                    steps.extend(r.of(&["12", "100", "aji3"]).chars().map(|c| Step::Key(chr(c))));
                    steps.push(if r.coin() { Step::Set { english: false, abbreviation: false } } else { Step::Set { english: true, abbreviation: true } });
                    if r.coin() {
                        steps.push(Step::NotTheOwner);
                    }
                    if r.coin() {
                        steps.push(Step::Set { english: r.coin(), abbreviation: r.coin() });
                    }
                    for _ in 0..r.below(4) {
                        steps.push(Step::Key(any_key(&mut r)));
                    }
                    steps.push(Step::Key(kind(ENTER)));
                }
                40..=54 => steps.push(Step::Set { english: r.coin(), abbreviation: r.coin() }),
                55..=60 => steps.push(Step::NotTheOwner),
                61..=66 => steps.push(Step::Key(kind(ENTER))),
                _ => steps.push(Step::Key(any_key(&mut r))),
            }
            for step in steps {
                match step {
                    Step::Set { english, abbreviation } => {
                        t.steps.push(format!("english {english} abbreviation {abbreviation}"));
                        let n = Settings { english, abbreviation, ..s.clone() };
                        engine::apply_settings_in_place(&n);
                        let sent = on_the_core(&core, &s, &n);
                        by_setting += u32::from(!sent.is_empty());
                        want.extend(sent);
                        s = n;
                    }
                    Step::NotTheOwner => {
                        t.steps.push("not the owner".into());
                        let _ = (engine::pick_with_auth(other, 0, NO_LEARNING), engine::page_with_auth(other, 1, NO_LEARNING), engine::set_ascii_with_auth(other, true, NO_LEARNING));
                        let _ = engine::poll(other, 0);
                        engine::release(other);
                    }
                    Step::Key(k) => {
                        t.steps.push(format!("{}:{:?}+{}", k.kind, char::from_u32(k.ch).unwrap_or('?'), k.modifiers));
                        // Whatever a poll shows in between, it takes no text off the screen without sending it.
                        if let PollResult::Snapshot { out, .. } = engine::poll(me, 0).what {
                            t.need(proto::snapshot_ok(&out) && got == want, "no snapshot while text is held back", Some(&out));
                        }
                        let o = key(WireVer::V21, me, k, &mut wide);
                        // The host strips Command and the like before the core sees them.
                        let c = core.key(Key { modifiers: crate::startup::sanitize_modifiers(k.modifiers), ..k });
                        got.extend(&o.commit);
                        want.extend(&c.commit);
                        commits += u32::from(!o.commit.is_empty());
                        t.need(got == want, "all text the core sent reaches the client", Some(&o));
                        t.need(o.preedit == c.preedit && o.handled == c.handled, "the composition is the core's", Some(&o));
                    }
                }
            }
        }
        engine::release(me);
    }
    eprintln!("commits {commits}, of settings {by_setting}");
    if first == 1 {
        check(by_setting >= 5 && commits > 50, "the walk saw settings that send text");
    }
}

/// Text a settings call sent waits for the owner's next answer whose text the client writes, and no longer than the owner stays: the Windows client
/// then keeps the composition it shows, which still has that text. The Windows client writes no text from the answer to a change of width, nor from a
/// page turn that did nothing (tip.rs): text in one of those is lost, so it stays for the key after it.
#[test]
fn text_a_setting_sent_goes_out_with_the_next_answer_the_client_writes_or_not_at_all() {
    let host = session();
    let on = Settings { key_scheme: 1, english: true, abbreviation: false, rerank: false, prediction: false, ..Settings::default() };
    let off = Settings { abbreviation: true, ..on.clone() };
    let t = Trail { seed: 0, settings: on.clone(), steps: Vec::new() };
    let me = owner(1 << 21);
    let full = || {
        host.use_settings(&on);
        let mut o = engine::empty_out(false);
        for k in filled(127).into_iter().chain("100".chars().map(chr)) {
            o = key(WireVer::V21, me, k, &mut false);
        }
        engine::apply_settings_in_place(&off);
        o.preedit
    };
    let first = |shown: &[u16]| shown[..1].to_vec();
    type Ask = fn(Owner) -> Answer;
    let asks: [(&str, bool, Ask); 5] = [
        ("a key", true, |me| engine::key_from_dll(engine::OwnerDll::CURRENT, me, kind(7), ClientPolicy::chat_desktop(), &[], NO_LEARNING, false).0),
        ("a symbol", true, |me| engine::insert_symbol_with_auth(me, &w("，"), NO_LEARNING)),
        ("the mode", true, |me| engine::set_ascii_with_auth(me, true, NO_LEARNING)),
        ("the width", false, |me| engine::set_full_width(me, true, false)),
        ("a page with no window open", false, |me| engine::page_with_auth(me, 1, NO_LEARNING)),
    ];
    for (what, written, ask) in asks {
        let shown = full();
        check(matches!(engine::poll(me, 0).what, PollResult::Idle), "a poll has nothing to show meanwhile");
        let mut o = answer(|| ask(me));
        t.takes(WireVer::V21, &o);
        if !written {
            check(o.commit.is_empty(), "no text in an answer the client writes nothing from");
            check(matches!(engine::poll(me, 0).what, PollResult::Idle), "the text is still held");
            o = key(WireVer::V21, me, kind(7), &mut false);
            t.takes(WireVer::V21, &o);
        }
        check(o.commit.starts_with(&first(&shown)), what);
        let again = key(WireVer::V21, me, kind(7), &mut false);
        check(again.commit.is_empty(), "sent once");
        engine::release(me);
    }
    full();
    engine::release(me);
    let o = key(WireVer::V21, me, chr('s'), &mut false);
    check(o.commit.is_empty(), "nothing left over for the next composition");
    engine::release(me);
}

/// A page turn that did something is written by the client, so it carries held text. No setting is known to leave text while a window is open, so the
/// text is put there by hand.
#[test]
fn a_page_turn_that_did_something_carries_held_text_once() {
    let host = session();
    host.use_settings(&Settings { key_scheme: 1, rerank: false, prediction: false, ..Settings::default() });
    let me = owner((1 << 21) + 1);
    key(WireVer::V21, me, chr('g'), &mut false);
    key(WireVer::V21, me, chr('4'), &mut false);
    let o = key(WireVer::V21, me, kind(DOWN), &mut false);
    check(o.candidate_selected >= 0 && o.candidate_total > 9, "a window of more than a page");
    engine::probe::hold_text("前");
    let o = answer(|| engine::page_with_auth(me, 1, NO_LEARNING));
    check(o.handled && o.commit == w("前"), "the page turn carries it");
    let o = answer(|| engine::page_with_auth(me, -1, NO_LEARNING));
    check(o.handled && o.commit.is_empty(), "sent once");
    engine::release(me);
}

/// So does a pick, in front of what it picks.
#[test]
fn a_pick_carries_held_text_once() {
    let host = session();
    host.use_settings(&Settings { key_scheme: 1, rerank: false, prediction: false, ..Settings::default() });
    let me = owner((1 << 21) + 2);
    key(WireVer::V21, me, chr('g'), &mut false);
    key(WireVer::V21, me, chr('4'), &mut false);
    let o = key(WireVer::V21, me, kind(DOWN), &mut false);
    check(o.candidate_selected >= 0, "a window");
    engine::probe::hold_text("前");
    let o = answer(|| engine::pick_with_auth(me, 0, NO_LEARNING));
    check(o.commit.starts_with(&w("前")), "the pick carries it");
    let o = key(WireVer::V21, me, chr('g'), &mut false);
    check(!o.commit.starts_with(&w("前")), "sent once");
    engine::release(me);
}

/// Double Pinyin takes 128 syllables under every key scheme, and the whole sentence is the first candidate: past 64 UTF-16 units every client
/// refused the answer and closed the connection. The text a pick or Space sends is still the whole sentence.
#[test]
fn a_long_double_pinyin_sentence_is_one_the_client_takes() {
    let host = session();
    for (key_scheme, ver) in [(0, WireVer::V21), (1, WireVer::V21), (2, WireVer::V21), (1, WireVer::V20), (0, WireVer::V19), (0, WireVer::V18), (0, WireVer::V12)] {
        let s = Settings { key_scheme, layout: 2, rerank: false, prediction: false, ..Settings::default() };
        host.use_settings(&s);
        let me = owner((1 << 20) + u64::from(key_scheme));
        let t = Trail { seed: 0, settings: s, steps: Vec::new() };
        let mut o = engine::empty_out(false);
        for i in 0..200 {
            o = key(ver, me, chr(if i % 2 == 0 { 'n' } else { 'i' }), &mut false);
            t.takes(ver, &o);
        }
        check(o.preedit.len() == 100 && o.candidates.iter().any(|c| c.len() == proto::CAND_MAX_UTF16), "the sentence is there, its candidate cut to what a client takes");
        let sent = key(ver, me, kind(2), &mut false);
        t.takes(ver, &sent);
        check(sent.commit.len() == 100, "the whole sentence is sent");
        engine::release(me);
    }
}
