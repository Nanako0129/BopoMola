//! WIN-PROTO-COMPAT §6.1: today's core behind the DLLs of 1.2.x to 1.3.2. Runs on every platform.
use crate::compat_matrix::{Dll, Press, Shown, State, RELEASES};
use crate::engine::{self, probe, Answer, LearnAuth, Owner, OwnerDll};
use crate::profile::ClientPolicy;
use crate::testkit::{check, chr, fail, installed, kind, parse_keys, quiet, repo_root, restore_test_baseline, Direct, Need, Snap, ESC, ONE_AT_A_TIME, SPACE};
use shanjie_win_proto::compat::{to_wire, WireVer, OLD_WIRES};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::{Key, Out, ServerMsg, LEARNING_STATUS_UNAVAILABLE};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub fn ver_of(proto: u16) -> WireVer {
    OLD_WIRES.iter().find(|w| w.proto == proto).need("an old protocol").ver
}

/// The answer of the core as the host sends it.
fn out_of(s: &Snap) -> Out {
    let open = !s.candidates.is_empty();
    Out {
        config_gen: 1,
        ran: true,
        core_error: false,
        took_over: false,
        handled: s.handled,
        pending: false,
        pred_pending: false,
        full_width: false,
        commit: s.commit.clone(),
        preedit: s.preedit.clone(),
        cursor_utf16: s.cursor,
        candidate_selected: if open { s.selected } else { -1 },
        candidate_first: if open { s.first } else { 0 },
        candidate_total: if open { s.total } else { 0 },
        candidate_vertical: if open { s.vertical } else { 0 },
        candidate_columns: if open { s.columns } else { 0 },
        english_run_utf16_start: s.english_run_utf16_start,
        english_run_utf16_len: s.english_run_utf16_len,
        active_span_utf16_start: s.active_span_start,
        active_span_utf16_len: s.active_span_len,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        candidate_keys: s.keys,
        user_word_marking: s.marking,
        user_word_result: s.result,
        candidates: s.candidates.clone(),
    }
}

/// The frame an old DLL gets for an answer of the core. There must be one: an answer it could not take would end its connection.
pub fn out_frame(s: &Snap, proto: u16) -> Vec<u8> {
    to_wire(ver_of(proto), 1, &ServerMsg::Out(out_of(s))).need("the answer can be sent to an old DLL")
}

pub fn config_frame(s: &Settings, proto: u16) -> Vec<u8> {
    to_wire(ver_of(proto), 1, &ServerMsg::Config(s.to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE))).need("the config can be sent to an old DLL")
}

/// Today's core with the settings `s`, owned by an old DLL's connection.
pub fn old_owned(s: &Settings, ver: WireVer) -> Direct {
    let core = Direct::with_settings(s);
    // SAFETY: a live engine of this thread.
    check(unsafe { probe::owned_by(core.0, s, OwnerDll { ver, same_build: false }) }, "the settings of an old owner apply");
    core
}

// ---- what is shown is what is picked ----

const VK_TAB: u32 = 0x09;
const VK_ENTER: u32 = 0x0D;
const VK_SPACE: u32 = 0x20;
const VK_PAGE_UP: u32 = 0x21;
const VK_PAGE_DOWN: u32 = 0x22;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_BACKTICK: u32 = 0xC0;

fn press(vk: u32) -> Press {
    Press { vk, shift: false, ctrl: false, caps: false }
}

/// What the core itself says of the screen, beyond what the DLL shows of it: the whole of its answer but for the text it sends.
type Inside = (Vec<u16>, u32, i32, u32, u32, u8, u8, Vec<Vec<u16>>);

/// The same core behind every released DLL at once: they must agree on every key and every screen here.
struct Screens {
    core: Direct,
    dlls: Vec<(u16, Box<dyn Dll>)>,
}

impl Screens {
    fn new(s: &Settings) -> Screens {
        let dlls = RELEASES.iter().map(|r| (r.proto, (r.open)(&config_frame(s, r.proto), true))).collect();
        Screens { core: old_owned(s, WireVer::V12), dlls }
    }

    /// Types `vks` from an empty composition the way the DLLs would: what is shown after the last, and all text sent.
    fn typed(&self, vks: &[u32]) -> (Shown, Vec<u16>) {
        let (shown, sent, _) = self.typed_inside(vks);
        (shown, sent)
    }

    fn typed_inside(&self, vks: &[u32]) -> (Shown, Vec<u16>, Inside) {
        self.core.reset();
        let mut shown = Shown { preedit: vec![], candidates: vec![], selected: -1 };
        let mut states = vec![State::default(); self.dlls.len()];
        let mut sent = Vec::new();
        let mut inside = Inside::default();
        for vk in vks {
            let key = self.dlls[0].1.key(states[0], false, press(*vk));
            for ((_, d), st) in self.dlls.iter().zip(&states) {
                check(d.key(*st, false, press(*vk)) == key, "every released DLL takes the same keys here");
            }
            // A key the DLL does not take changes nothing on the host's side.
            let Some(key) = key else { continue };
            let snap = self.core.key(key);
            sent.extend_from_slice(&snap.commit);
            inside = (snap.preedit.clone(), snap.cursor, snap.selected, snap.first, snap.total, snap.vertical, snap.columns, snap.candidates.clone());
            for (i, (proto, d)) in self.dlls.iter().enumerate() {
                let frame = out_frame(&snap, *proto);
                states[i] = d.state(&frame);
                let s = d.shown(&frame);
                check(i == 0 || s == shown, "every released DLL shows the same");
                shown = s;
            }
        }
        (shown, sent, inside)
    }
}

/// Whatever keys lead there, the N-th candidate an old DLL shows is what N sends, and the highlighted one is what Enter sends (Space on the Pinyin-like
/// layouts, where Enter always sends the letters). With no candidate shown, Enter sends the composition as shown.
/// Too long for the Windows job, which runs the sample below in its place; every other platform runs both.
#[test]
#[cfg_attr(windows, ignore = "the_sampled_screens_of_an_old_dll_are_what_is_picked runs a fixed part of it on Windows")]
fn what_an_old_dll_shows_is_what_is_picked() {
    let reached = shown_is_picked(&all_runs(), &all_walks());
    let sum = |f: fn(&Reached) -> u64| reached.iter().map(f).sum::<u64>();
    let (windows, rows, ninth) = (sum(|r| r.windows), sum(|r| r.rows), sum(|r| r.ninth));
    let what = format!("{windows} screens, {rows} rows, {ninth} with the ninth row highlighted");
    eprintln!("{what}");
    check(windows > 300 && rows > 2_000 && ninth > 10, &format!("the walks reach open windows: {what}"));
}

/// A fixed part of the same: each layout once, both orientations and key schemes with a Zhuyin and with a Pinyin-like layout, and the shorter walks.
/// Every platform runs it, so what it has to reach is checked everywhere.
#[test]
fn the_sampled_screens_of_an_old_dll_are_what_is_picked() {
    let runs = sampled_runs();
    let has = |f: &dyn Fn(&Settings) -> bool| runs.iter().any(f);
    for zhuyin in [true, false] {
        check((0..2u8).all(|v| has(&|s| s.key_scheme == v && (s.layout <= 1) == zhuyin)), "both key schemes");
        check([true, false].iter().all(|v| has(&|s| s.candidate_vertical == *v && (s.layout <= 1) == zhuyin)), "both orientations");
    }
    check((0..4u8).all(|v| has(&|s| s.layout == v)), "all layouts");
    for (s, r) in runs.iter().zip(shown_is_picked(&runs, &sampled_walks())) {
        let what = format!("scheme {} layout {} vertical {}: {r:?}", s.key_scheme, s.layout, s.candidate_vertical);
        check(r.windows > 0 && r.rows > 0 && r.ninth > 0 && r.over_nine > 0, &what);
        check((r.prediction_rows > 0) == (s.layout <= 1), &what);
    }
}

fn all_runs() -> Vec<Settings> {
    let mut runs = Vec::new();
    for scheme in [0u8, 1] {
        for candidate_vertical in [true, false] {
            for layout in 0u8..4 {
                runs.push(run(scheme, layout, candidate_vertical));
            }
        }
    }
    runs
}

fn sampled_runs() -> Vec<Settings> {
    vec![run(0, 0, false), run(1, 1, true), run(1, 2, false), run(0, 3, true)]
}

fn run(key_scheme: u8, layout: u8, candidate_vertical: bool) -> Settings {
    Settings { key_scheme, candidate_vertical, layout, symbol_menu: true, ..Settings::default() }
}

const NAV: [u32; 7] = [VK_DOWN, VK_TAB, VK_RIGHT, VK_PAGE_DOWN, VK_PAGE_UP, VK_UP, VK_LEFT];

fn sampled_walks() -> Vec<Vec<u32>> {
    let mut walks: Vec<Vec<u32>> = vec![vec![]];
    walks.extend(NAV.map(|a| vec![a]));
    walks.extend(NAV.map(|a| vec![VK_DOWN, a]));
    walks.extend(NAV.map(|a| vec![VK_TAB, a]));
    // Past the ninth row: how the window was opened decides which of the counts ends on it.
    for first in [VK_DOWN, VK_TAB] {
        walks.extend([8, 9, 10].map(|n| [vec![first], vec![VK_DOWN; n]].concat()));
    }
    walks.push([vec![VK_DOWN], vec![VK_PAGE_DOWN; 3]].concat());
    walks
}

fn all_walks() -> Vec<Vec<u32>> {
    let mut walks: Vec<Vec<u32>> = vec![vec![]];
    walks.extend(NAV.map(|a| vec![a]));
    walks.extend(NAV.iter().flat_map(|a| NAV.map(|b| vec![*a, b])));
    for first in [VK_DOWN, VK_TAB] {
        walks.extend(NAV.iter().flat_map(|a| NAV.map(|b| vec![first, *a, b])));
        // Past the ninth row, by one and by pages.
        for (key, n) in [(VK_DOWN, 8), (VK_DOWN, 9), (VK_DOWN, 10), (VK_RIGHT, 10), (VK_PAGE_DOWN, 3), (VK_PAGE_DOWN, 40)] {
            walks.push([vec![first], vec![key; n]].concat());
        }
        walks.push([vec![first, VK_TAB], vec![VK_DOWN; 10]].concat());
        walks.push([vec![first, VK_RIGHT], vec![VK_DOWN; 10]].concat());
    }
    walks
}

/// The composition `shown` with the row `c` picked. Unfinished input (Zhuyin, letters) gives way to `c` as a whole. In finished text `c` takes the place of as
/// many characters as it has, or of what there is: those in front of the caret under key scheme 0, those behind it under 1, and the other side at the end
/// where that side has none. In front of the caret, a word that goes on from what is there takes the place of only what it goes on from.
fn picked(key_scheme: u8, shown: &[u16], caret: usize, c: &[u16]) -> Vec<u16> {
    let (shown, c) = (String::from_utf16_lossy(shown), String::from_utf16_lossy(c));
    let text: Vec<char> = shown.chars().collect();
    if text.iter().any(|ch| *ch < '\u{80}' || ('\u{3100}'..'\u{3130}').contains(ch)) {
        return c.encode_utf16().collect();
    }
    // The texts here have no character of two units; the candidates do.
    check(shown.encode_utf16().count() == text.len() && caret <= text.len(), "a caret between two characters");
    let long = c.chars().count();
    let behind = caret == 0 || (key_scheme == 1 && caret < text.len());
    let most = long.min(caret);
    let goes_on = (1..=most).rev().find(|n| c.chars().zip(&text[caret - n..caret]).all(|(a, b)| a == *b));
    let (from, to) = if behind { (caret, text.len().min(caret + long)) } else { (caret - goes_on.unwrap_or(most), caret) };
    [text[..from].iter().collect(), c, text[to..].iter().collect::<String>()].concat().encode_utf16().collect()
}

#[test]
fn a_picked_row_replaces_the_word_at_the_caret() {
    let p = |scheme: u8, shown: &str, caret: usize, c: &str| {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        String::from_utf16_lossy(&picked(scheme, &w(shown), caret, &w(c)))
    };
    for scheme in [0, 1] {
        check(p(scheme, "ㄅㄚ", 2, "爸") == "爸" && p(scheme, "yi", 2, "已") == "已" && p(scheme, "`", 1, "，") == "，", "what it was typed with goes");
        check(p(scheme, "你好", 2, "號") == "你號" && p(scheme, "你好", 2, "擬好") == "擬好", "the word at the end");
        check(p(scheme, "你", 1, "你是") == "你是" && p(scheme, "你好", 2, "你好嗎") == "你好嗎", "a word that goes on");
        check(p(scheme, "你好", 2, "好像") == "你好像" && p(scheme, "你好", 2, "好好") == "你好好", "one that goes on from the last character");
        check(p(scheme, "你好", 0, "擬") == "擬好" && p(scheme, "你好", 2, "𠊎") == "你𠊎", "the caret in front, a character of two units");
    }
    check(p(0, "你好", 1, "擬") == "擬好" && p(1, "你好", 1, "號") == "你號", "the caret in the middle");
}

/// What the walks of one run came by.
#[derive(Clone, Copy, Default, Debug)]
struct Reached {
    /// Screens with a highlighted row.
    windows: u64,
    /// Rows picked by their digit.
    rows: u64,
    /// Screens with the ninth row highlighted.
    ninth: u64,
    /// Screens of a list with more than 9 candidates.
    over_nine: u64,
    /// Words whose prediction row was entered and paged.
    prediction_rows: u64,
}

/// Picks every row of every screen the walks reach from every word, with the settings of each run.
fn shown_is_picked(runs: &[Settings], walks: &[Vec<u32>]) -> Vec<Reached> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let reached = std::sync::Mutex::new(vec![Reached::default(); runs.len()]);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::SeqCst);
                let Some(s) = runs.get(at) else { return };
                let mut r = Reached::default();
                let screens = Screens::new(s);
                let words: Vec<Vec<u32>> = match s.layout {
                    0 => vec![vec![0x55, 0x34], vec![0x53, 0x55, 0x33, 0x43, 0x4C, 0x33], vec![VK_BACKTICK]],
                    1 => vec![vec![0x45, 0x34], vec![0x4E, 0x45, 0x33], vec![VK_BACKTICK]],
                    _ => vec![vec![0x59, 0x49], vec![0x4E, 0x49]],
                };
                for word in &words {
                    let (typed, _) = screens.typed(word);
                    // Many walks end on the same screen; its rows are picked once.
                    let mut seen = std::collections::HashSet::new();
                    for walk in walks {
                        let keys = [word.clone(), walk.clone()].concat();
                        let (shown, sent, inside) = screens.typed_inside(&keys);
                        let (before, caret) = (inside.0.clone(), inside.1 as usize);
                        let holds = |text: &[u16], c: &[u16]| picked(s.key_scheme, &before, caret, c) == text;
                        let total = inside.4;
                        if !seen.insert(inside) {
                            continue;
                        }
                        let what = |k: &str| format!("scheme {} layout {} vertical {}, keys {keys:x?}, then {k}", s.key_scheme, s.layout, s.candidate_vertical);
                        check(shown.candidates.len() <= 9, &what("nothing: at most 9 rows"));
                        // The text after one more key: what was sent before it does not count.
                        let after = |vk: u32| {
                            let (now, all) = screens.typed(&[keys.clone(), vec![vk]].concat());
                            [all[sent.len()..].to_vec(), now.preedit].concat()
                        };
                        if shown.selected < 0 {
                            if !shown.preedit.is_empty() && s.layout <= 1 {
                                check(after(VK_ENTER) == shown.preedit, &what("Enter: the composition as shown"));
                            }
                            continue;
                        }
                        r.windows += 1;
                        r.ninth += u64::from(shown.selected == 8);
                        r.over_nine += u64::from(total > 9);
                        for (i, c) in shown.candidates.iter().enumerate() {
                            check(holds(&after(0x31 + i as u32), c), &what(&format!("{}: that row", i + 1)));
                            r.rows += 1;
                        }
                        let send = if s.layout <= 1 { VK_ENTER } else { VK_SPACE };
                        check(holds(&after(send), &shown.candidates[shown.selected as usize]), &what("the key that sends: the highlighted row"));
                    }
                    if s.layout <= 1 && word[0] != VK_BACKTICK {
                        // The prediction row, once entered, does not page: the DLL now sends it the page keys, and they change nothing.
                        let (row, _) = screens.typed(&[word.clone(), vec![VK_TAB]].concat());
                        check(row.selected == 0 && row.preedit == typed.preedit, "Tab enters the prediction row and shows it");
                        for page in [VK_PAGE_DOWN, VK_PAGE_UP] {
                            let (after, sent) = screens.typed(&[word.clone(), vec![VK_TAB, page]].concat());
                            check(after == row && sent.is_empty(), "a page key on the entered prediction row changes nothing");
                        }
                        r.prediction_rows += 1;
                    }
                }
                eprintln!("scheme {} layout {} vertical {}: {r:?}", s.key_scheme, s.layout, s.candidate_vertical);
                reached.lock().unwrap_or_else(PoisonError::into_inner)[at] = r;
            });
        }
    });
    reached.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Why the symbol menu is off for an owner of 1.3.2 too. Its `out_ok` takes a window over an empty composition, so the answer is sent; but with a host of another
/// build the DLL clears the window, and the next key would go to a menu that nobody sees. With its own host it shows it.
#[test]
fn the_dll_of_1_3_2_drops_a_menu_it_was_sent() {
    let s = Settings { symbol_menu: true, ..Settings::default() };
    let core = Direct::with_settings(&s);
    let menu = core.key(chr('`'));
    check(menu.preedit.is_empty() && menu.selected == 0 && !menu.candidates.is_empty(), "the menu of a current owner opens over nothing");
    let r = RELEASES.iter().find(|r| r.proto == 19).need("1.3.2");
    let (config, frame) = (config_frame(&s, 19), out_frame(&menu, 19));
    let (own, other) = ((r.open)(&config, false), (r.open)(&config, true));
    check(own.state(&frame).open && own.shown(&frame).candidates.len() == menu.candidates.len(), "shown with a host of the same build");
    let (st, shown) = (other.state(&frame), other.shown(&frame));
    check(!st.open && !st.composing && shown.candidates.is_empty() && shown.selected == -1, "dropped with a host of another build");
}

// ---- the settings that follow the owner (§4.3.1) ----

struct Session(#[allow(dead_code)] MutexGuard<'static, ()>);

fn session() -> Session {
    let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    settle();
    Session(one)
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(o) = probe::owner() {
            engine::release(o);
        }
        restore_test_baseline();
    }
}

fn settle() {
    let until = Instant::now() + Duration::from_secs(60);
    while !probe::idle() || !probe::pred_idle() {
        check(Instant::now() < until, "the job threads come to rest");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A connection of a protocol version, with one document.
#[derive(Clone, Copy)]
struct Conn {
    ver: WireVer,
    same_build: bool,
    me: Owner,
}

impl Conn {
    /// A DLL of a released version, or for the current protocol the one that came with this host.
    fn new(ver: WireVer) -> Conn {
        static NEXT: AtomicU64 = AtomicU64::new(1 << 41);
        Conn { ver, same_build: !ver.is_old(), me: Owner { conn: NEXT.fetch_add(1, Ordering::SeqCst), ctx: 1 } }
    }

    /// A DLL that speaks the current protocol and is of another build.
    fn of_another_build() -> Conn {
        Conn { same_build: false, ..Conn::new(WireVer::V21) }
    }

    fn raw(self, k: Key) -> Out {
        let auth = LearnAuth { write: false, read: true };
        match engine::key_from_dll(OwnerDll { ver: self.ver, same_build: self.same_build }, self.me, k, ClientPolicy::chat_desktop(), &[], auth, false).0 {
            Answer::Out(o) => o,
            _ => fail("the engine answers"),
        }
    }

    fn keys(self, keys: &str) -> Out {
        let o = parse_keys(keys).into_iter().map(|k| self.raw(k)).last().need("a key");
        check(o.ran && !o.core_error, "the core answers");
        check(to_wire(self.ver, 1, &ServerMsg::Out(o.clone())).is_some(), "the answer can be sent on this connection");
        o
    }

    fn clear(self) {
        for _ in 0..4 {
            self.raw(kind(ESC));
        }
        check(self.keys("esc").preedit.is_empty(), "Esc empties the composition");
    }

    /// What the core does for this owner now: (the symbol menu opens, the orientation of a window, its columns after the key that expands it, `Shift+Space`
    /// is the full-width key, the selection letters pick, Shift marks a word for Enter to add).
    fn features(self) -> Features {
        self.clear();
        let full_width = self.raw(Key { modifiers: 1, ..kind(SPACE) }).handled;
        let o = self.raw(chr('`'));
        let menu = o.candidate_selected >= 0 && o.preedit.is_empty();
        self.clear();
        let w = self.keys("u 4 down");
        check(w.candidate_selected >= 0 && w.candidate_total > 27, "the window opens");
        let e = self.keys(if w.candidate_vertical == 1 { "tab" } else { "down" });
        self.clear();
        self.keys("u 4 down");
        let p = self.keys("s");
        let letters = p.candidate_selected < 0 && p.preedit == w.candidates[1];
        check(w.candidate_keys == u8::from(letters) && e.candidate_keys == w.candidate_keys && p.candidate_keys == 0, "the labels are the keys that pick");
        self.clear();
        let text = self.keys("s u 3 c l 3").preedit;
        let marking = self.keys("S+left S+left").user_word_marking;
        let o = self.keys("enter");
        check(if marking { o.user_word_result != 0 && o.commit.is_empty() && o.preedit == text } else { o.user_word_result == 0 && o.commit == text }, "Enter adds the mark or sends");
        let f = (menu, w.candidate_vertical, e.candidate_columns, full_width, letters, marking);
        self.clear();
        f
    }
}

const OLD_VERS: [WireVer; 5] = [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20];
type Features = (bool, u8, u8, bool, bool, bool);
/// These settings as an old DLL needs them, whatever the user's are; but 1.4.0 knows the selection letters, `letters` as the user has them.
fn for_old(ver: WireVer, letters: bool) -> Features {
    (false, 1, 0, matches!(ver, WireVer::V18 | WireVer::V19 | WireVer::V20), letters && ver == WireVer::V20, false)
}
/// As the user set them: `user(menu, vertical)`.
const MENU_HORIZONTAL: Features = (true, 0, 9, true, true, true);
const VERTICAL: Features = (false, 1, 3, true, false, true);

/// The selection letters come with the symbol menu, so that every switch between the two sets below turns them on or off too.
fn user(symbol_menu: bool, candidate_vertical: bool) -> Settings {
    Settings { symbol_menu, candidate_vertical, selection_keys: u8::from(symbol_menu), rerank: false, prediction: false, ..Settings::default() }
}

#[test]
fn the_six_settings_follow_the_owner() {
    let _s = session();
    engine::apply_settings_in_place(&user(true, false));
    let new = Conn::new(WireVer::V21);
    check(new.features() == MENU_HORIZONTAL, "a current connection has the user's settings");
    for ver in OLD_VERS {
        let old = Conn::new(ver);
        check(old.features() == for_old(old.ver, true), "an old connection has what it can draw");
        // Again and again, with a composition left open by the one before, or after it let go.
        old.keys("s u 3");
        check(new.features() == MENU_HORIZONTAL, "and leaves nothing behind for a current one");
        new.keys("s u 3 down");
        check(old.features() == for_old(old.ver, true), "a takeover from an open window");
        engine::release(old.me);
        check(new.features() == MENU_HORIZONTAL, "after a release");
        check(old.features() == for_old(old.ver, true), "back to the old one");
        engine::drop_connection(old.me.conn);
        check(new.features() == MENU_HORIZONTAL, "after a dropped connection");
    }
    // The entry without a version (Linux, and Windows until the host passes one) is a current owner.
    let old = Conn::new(WireVer::V12);
    old.keys("s u 3");
    let me = Conn::new(WireVer::V21).me;
    let auth = LearnAuth { write: false, read: true };
    let (Answer::Out(o), _) = engine::key_with_full_width(me, chr('`'), ClientPolicy::chat_desktop(), &[], auth, false) else { fail("the engine answers") };
    check(o.candidate_selected == 0 && o.preedit.is_empty(), "the symbol menu opens on the entry without a version");
    engine::release(me);
}

/// docs/spec/keys-and-composition.md §4.1.5: a DLL older than 1.4.0 takes the Ctrl marks of key scheme 1 and passes its Shift symbols on, whatever the user
/// chose since. The core does the same for it, so no key is taken and then lost; a current connection, and one of 1.4.0, has the user's choice.
#[test]
fn the_ctrl_and_shift_marks_follow_the_key_scheme_for_an_old_owner() {
    let _s = session();
    let details = Settings { ctrl_punct_mode: Some(2), shift_punct: 1, ..user(false, true) };
    let one = |c: &Conn, keys: &str| {
        c.clear();
        let o = c.keys(keys);
        c.clear();
        (o.handled, String::from_utf16_lossy(&o.preedit))
    };
    let marks = |c: &Conn| [one(c, "C+,"), one(c, "C+S+1"), one(c, "S+,")];
    let (yes, no) = (|s: &str| (true, s.to_string()), (false, String::new()));
    engine::apply_settings_in_place(&details);
    let new = Conn::new(WireVer::V21);
    let users = [no.clone(), no.clone(), yes("，")];
    let schemes = [yes("，"), yes("！"), no.clone()];
    check(marks(&new) == users, "a current connection has the user's");
    for ver in OLD_VERS {
        let old = Conn::new(ver);
        let chosen = if ver == WireVer::V20 { users.clone() } else { schemes.clone() };
        check(marks(&old) == chosen, "an old one has the key scheme's, that of 1.4.0 the user's");
        check(marks(&new) == users, "and leaves nothing behind");
        // Chosen while the old connection owns the engine.
        old.keys("s u 3");
        engine::apply_settings_in_place(&user(false, true));
        check(marks(&old) == schemes, "without the details");
        old.keys("s u 3");
        engine::apply_settings_in_place(&details);
        check(marks(&old) == chosen, "and with them again");
        check(marks(&new) == users, "which the next current one gets");
        // Turned on under key scheme 0, the Ctrl marks reach an old owner as before.
        engine::apply_settings_in_place(&Settings { key_scheme: 0, ctrl_punct_mode: Some(1), ..user(false, true) });
        check(one(&old, "C+,") == yes("，"), "on is on");
        engine::apply_settings_in_place(&details);
        engine::release(old.me);
    }
    engine::release(new.me);
}

/// The protocol stays and the build changes: the DLL still drops the window of a menu and draws nine rows in one column (`sanitize_mismatched_out`), so
/// the core opens no more than that for it. What the DLL knows from the protocol stays the user's: the full-width state, the Ctrl and Shift marks, the keys
/// that pick (`features` checks that the answer names them, and the DLL keeps what it names).
#[test]
fn a_dll_of_another_build_has_the_windows_it_draws_and_the_users_keys() {
    const DRAWS: Features = (false, 1, 0, true, true, false);
    let _s = session();
    let details = Settings { shift_punct: 1, ..user(true, false) };
    engine::apply_settings_in_place(&details);
    let (other, new) = (Conn::of_another_build(), Conn::new(WireVer::V21));
    let marks = |c: &Conn| {
        ["C+,", "S+,"].map(|k| {
            c.clear();
            let o = c.keys(k);
            c.clear();
            (o.handled, String::from_utf16_lossy(&o.preedit))
        })
    };
    let users = [(true, "，".to_string()), (true, "，".to_string())];
    check(new.features() == MENU_HORIZONTAL && marks(&new) == users, "the DLL of this build has the user's settings");
    check(other.features() == DRAWS && marks(&other) == users, "the other one has the windows it draws");
    // The backtick does what it does with the menu off, and the letters after it are typed.
    let o = other.raw(chr('`'));
    check(o.candidate_selected < 0 && o.preedit == [u16::from(b'`')], "the leader, which is shown");
    other.clear();
    check(!other.keys("s u 3").preedit.is_empty(), "the next letters are a syllable");
    check(new.features() == MENU_HORIZONTAL, "nothing is left behind for the DLL of this build");
    // The Ctrl keys off, which takes the menu with them (docs/spec/keys-and-composition.md §4.1.5).
    engine::apply_settings_in_place(&Settings { ctrl_punct_mode: Some(2), ..details.clone() });
    let users = [(false, String::new()), (true, "，".to_string())];
    check(marks(&new) == users && marks(&other) == users, "both have the Ctrl keys off");
    check(new.raw(chr('`')).preedit == [u16::from(b'`')], "the leader in place of the menu");
    new.clear();
    engine::apply_settings_in_place(&details);
    // Settings changed in the middle of its composition, both ways.
    for by_field in [false, true] {
        for (menu, vertical, want) in [(false, true, VERTICAL), (true, false, MENU_HORIZONTAL)] {
            other.keys("s u 3");
            if by_field {
                engine::update_in_place_field(|s| {
                    s.symbol_menu = menu;
                    s.candidate_vertical = vertical;
                    s.selection_keys = u8::from(menu);
                });
            } else {
                engine::apply_settings_in_place(&Settings { symbol_menu: menu, candidate_vertical: vertical, selection_keys: u8::from(menu), ..details.clone() });
            }
            let (m, v, columns, full_width, _, marking) = DRAWS;
            check(other.features() == (m, v, columns, full_width, menu, marking), "only the keys that pick reach it");
            check(new.features() == want, "and reaches the DLL of this build");
        }
    }
    engine::release(other.me);
    engine::release(new.me);
}

/// docs/spec/keys-and-composition.md §4.1.6: a DLL older than 1.4.0 numbers its cells 1-9 whatever the core says, so `SelectionKeys` 1 changes nothing for it: each letter
/// does in an open window what it did, and no answer differs. The digits pick for both.
#[test]
fn the_selection_letters_pick_nothing_for_an_old_owner() {
    let _s = session();
    let set = |key_scheme: u8, vertical: bool, selection_keys: u8| {
        engine::apply_settings_in_place(&Settings { key_scheme, selection_keys, ..user(false, vertical) });
    };
    // A window, and the answer to `k` in it (but for `config_gen`, which counts the changes of the settings).
    let run = |c: &Conn, k: char| {
        c.clear();
        let [open, o] = [c.keys("u 4 down"), c.raw(chr(k))].map(|o| Out { config_gen: 0, ..o });
        check(open.candidate_selected == 0 && open.candidates.len() == 9, "a full window opens");
        c.clear();
        (open, o)
    };
    // The window's first cell is what the composition shows already: picked is the window gone, too.
    let picked = |(open, o): &(Out, Out), n: usize| o.candidate_selected < 0 && o.preedit == open.candidates[n];
    for key_scheme in [0, 1] {
        for vertical in [true, false] {
            let new = Conn::new(WireVer::V21);
            for (n, letter) in "asdfghjkl".chars().enumerate() {
                let digit = char::from(b'1' + n as u8);
                set(key_scheme, vertical, 1);
                let (by_letter, by_digit) = (run(&new, letter), run(&new, digit));
                check(by_letter == by_digit && by_letter.0.candidate_keys == 1, "the letter is the digit for a current owner");
                check(picked(&by_letter, n), "which picks its cell");
                let known = Conn::new(WireVer::V20);
                let (by_letter, by_digit) = (run(&known, letter), run(&known, digit));
                check(by_letter == by_digit && by_letter.0.candidate_keys == 1 && picked(&by_letter, n), "and for one of 1.4.0, which labels the cells so");
                engine::release(known.me);
                for ver in OLD_VERS.into_iter().filter(|v| *v != WireVer::V20) {
                    let old = Conn::new(ver);
                    set(key_scheme, vertical, 1);
                    let (on, digit_on) = (run(&old, letter), run(&old, digit));
                    set(key_scheme, vertical, 0);
                    let off = run(&old, letter);
                    check(on == off, "the letter does what it did for an old owner");
                    check(on.0.candidate_keys == 0 && on.1.candidate_keys == 0 && !picked(&on, n), "and picks nothing");
                    check(picked(&digit_on, n), "the digit picks");
                    // Turned on in the middle of its composition, with the window open, by both ways a setting is applied in place.
                    for by_field in [false, true] {
                        old.keys("u 4 down");
                        if by_field {
                            engine::update_in_place_field(|s| s.selection_keys = 1);
                        } else {
                            set(key_scheme, vertical, 1);
                        }
                        let o = old.raw(chr(letter));
                        check(Out { config_gen: 0, ..o } == off.1, "nor in the window that was open when it was turned on");
                        old.clear();
                        set(key_scheme, vertical, 0);
                    }
                    engine::release(old.me);
                }
            }
            engine::release(new.me);
        }
    }
}

/// A DLL of another build clears a window over an empty composition and one without a selection (`sanitize_mismatched_out`), and `asdfghjkl` and the digits pick
/// wherever the core has a selection. So the core has none that this DLL does not show, whatever is typed: a prediction row is there over a composition only,
/// and entering it with Tab shows it.
#[test]
fn a_dll_of_another_build_shows_every_window_the_keys_pick_from() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let keys: Vec<Key> = ["a s d f g h j k l u i o c 8 3 4 6 1 2 5 `", "S+a S+s S+, C+, tab tab tab S+tab down down up left right home end pgup pgdn space S+space enter esc bksp del"]
        .iter()
        .flat_map(|line| parse_keys(line))
        .collect();
    let (mut windows, mut rows, mut bits) = (0u32, 0u32, 0x2545_F491_4F6C_DD1Du64);
    for (key_scheme, layout, candidate_vertical) in [(0, 0, true), (0, 1, false), (1, 0, true), (1, 1, false), (2, 0, true), (2, 0, false)] {
        let s = Settings { key_scheme, layout, candidate_vertical, symbol_menu: true, selection_keys: 1, ..Settings::default() };
        let core = Direct::with_settings(&s);
        // SAFETY: a live engine of this thread.
        check(unsafe { probe::owned_by(core.0, &s, OwnerDll { ver: WireVer::V21, same_build: false }) }, "the settings of a DLL of another build apply");
        for _ in 0..1_500 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            let o = core.key(keys[(bits % keys.len() as u64) as usize]);
            if o.selected >= 0 {
                check(!o.preedit.is_empty() && (1..=9).contains(&o.candidates.len()), "a window that is open is shown");
                check(o.keys == 1, "and labelled with the letters");
                windows += 1;
            }
        }
        // The row it does not show before Tab: a letter is typed. After Tab it is shown, and the letter picks what the digit does.
        core.set_pred_async(false);
        let first = if layout == 0 { 's' } else { 'n' };
        let after = |keys: &[Key]| {
            core.reset();
            keys.iter().map(|k| core.key(*k)).last().need("a key")
        };
        let tab = kind(13);
        let passive = after(&[chr(first)]);
        check(passive.selected < 0 && !passive.candidates.is_empty() && passive.keys == 0, "a row that is not entered");
        let row = after(&[chr(first), tab]);
        check(row.selected == 0 && !row.preedit.is_empty() && row.keys == 1, "Tab shows it");
        for (n, letter) in "asdfghjkl".chars().enumerate().take(row.candidates.len()) {
            let digit = chr(char::from(b'1' + n as u8));
            check(after(&[chr(first), tab, chr(letter)]) == after(&[chr(first), tab, digit]), "the letter is the digit in the entered row");
            check(after(&[chr(first), chr(letter)]) != after(&[chr(first), tab, digit]), "and typed before");
            rows += 1;
        }
    }
    eprintln!("{windows} screens with a selection, {rows} rows picked");
    check(windows > 200 && rows >= 40, "the keys reach open windows");
}

#[test]
fn a_settings_change_reaches_an_old_owner_only_as_far_as_it_can_draw() {
    let _s = session();
    for ver in OLD_VERS {
        engine::apply_settings_in_place(&user(false, true));
        let (old, new) = (Conn::new(ver), Conn::new(WireVer::V21));
        // Both ways a setting is applied in place, in the middle of a composition of the old connection.
        for by_field in [false, true] {
            let set = |menu: bool, vertical: bool| {
                if by_field {
                    engine::update_in_place_field(|s| {
                        s.symbol_menu = menu;
                        s.candidate_vertical = vertical;
                        s.selection_keys = u8::from(menu);
                    });
                } else {
                    engine::apply_settings_in_place(&user(menu, vertical));
                }
            };
            old.keys("s u 3");
            set(true, false);
            check(!engine::client_config().candidate_vertical, "the config sent to clients is the user's");
            let w = old.keys("down");
            check(w.candidate_vertical == 1 && old.keys("tab").candidate_columns == 0, "the open composition stays vertical and does not expand");
            check(old.features() == for_old(old.ver, true), "turning them on does not reach an old owner, but for the letters of 1.4.0");
            check(new.features() == MENU_HORIZONTAL, "but does reach the next current one");
            old.keys("s u 3");
            set(false, true);
            check(old.features() == for_old(old.ver, false), "turning them off changes nothing else for an old owner");
            check(new.features() == VERTICAL, "and does for the next current one");
            // Another setting still reaches the old owner at once.
            old.keys("s u 3");
            engine::update_in_place_field(|s| s.key_scheme = 0);
            old.clear();
            check(old.keys("u space").preedit == new_scheme_0_text(), "the key scheme changes under an old owner");
            engine::update_in_place_field(|s| s.key_scheme = 1);
        }
        engine::release(old.me);
        engine::release(new.me);
    }
}

/// `u space` under key scheme 0 (Space is the first tone), from the core itself.
fn new_scheme_0_text() -> Vec<u16> {
    let core = Direct::with_settings(&Settings { key_scheme: 0, ..user(false, true) });
    parse_keys("u space").into_iter().map(|k| core.key(k)).last().need("a key").preedit
}

#[test]
fn a_rebuilt_engine_is_the_users_until_an_old_connection_takes_it() {
    let _s = session();
    let cfg = user(true, false);
    engine::apply_settings_in_place(&cfg);
    let src = Direct::with_settings(&cfg);
    // SAFETY: a live engine of this thread.
    let shared = unsafe { engine::share(src.0) }.need("the tables are shared");
    let rebuilt = || engine::rebuild_from_shared(&shared, repo_root(), &cfg).need("a rebuilt engine");
    for ver in OLD_VERS {
        let (old, new) = (Conn::new(ver), Conn::new(WireVer::V21));
        // Parked behind a composition of the old connection, then promoted when it lets go.
        old.keys("s u 3");
        engine::install_rebuilt(rebuilt(), &cfg);
        check(probe::has_pending_eng(), "the rebuilt engine waits for the composition");
        check(old.keys("down").candidate_vertical == 1 && old.keys("tab").candidate_columns == 0, "the composition goes on as before");
        engine::release(old.me);
        check(!probe::has_pending_eng(), "the rebuilt engine is in");
        check(new.features() == MENU_HORIZONTAL, "a current connection finds the user's settings in it");
        // The same, but the old connection is the next one to type.
        old.keys("s u 3");
        engine::install_rebuilt(rebuilt(), &cfg);
        engine::release(old.me);
        check(old.features() == for_old(old.ver, true), "an old connection finds its own in it");
        // Installed at once while the old connection owns the engine with nothing composed: it has to take over again.
        engine::install_rebuilt(rebuilt(), &cfg);
        check(!probe::has_pending_eng() && probe::owner().is_none(), "the rebuilt engine is in and has no owner");
        check(old.features() == for_old(old.ver, true), "the old connection takes over again");
        // Parked while the old one composes, with other settings that change in place meanwhile.
        old.keys("s u 3");
        engine::install_rebuilt(rebuilt(), &cfg);
        engine::apply_settings_in_place(&user(false, true));
        check(old.keys("down").candidate_vertical == 1, "still vertical");
        engine::release(old.me);
        check(new.features() == VERTICAL, "the promoted engine has the settings of now");
        check(old.features() == for_old(old.ver, false), "and those of an old owner after it");
        // A rebuild that itself brings other settings, while the old one composes: they do not reach it.
        old.keys("s u 3");
        engine::install_rebuilt(rebuilt(), &cfg);
        check(probe::has_pending_eng(), "parked");
        let w = old.keys("down");
        check(w.candidate_vertical == 1 && old.keys("tab").candidate_columns == 0, "still vertical, no columns");
        old.clear();
        check(old.raw(chr('`')).candidate_selected < 0, "and no symbol menu");
        engine::release(old.me);
        engine::apply_settings_in_place(&cfg);
    }
}

/// A setting that cannot be applied before a key ends that key with a core error and leaves no owner; the next key takes over again and applies everything.
#[test]
fn a_failure_before_a_key_is_an_error_and_the_next_key_applies_again() {
    let _s = session();
    let cfg = user(true, false);
    engine::apply_settings_in_place(&cfg);
    for ver in OLD_VERS {
        let (old, new) = (Conn::new(ver), Conn::new(WireVer::V21));
        for (to, from, want) in [(old, new, for_old(old.ver, true)), (new, old, MENU_HORIZONTAL)] {
            // The settings of the owner themselves.
            from.keys("s u 3");
            probe::FAIL_OWNER_SETTINGS.store(true, Ordering::SeqCst);
            let o = to.raw(chr('s'));
            check(!probe::FAIL_OWNER_SETTINGS.load(Ordering::SeqCst), "the takeover applies them");
            check(o.core_error && o.took_over && !o.handled && o.commit.is_empty() && o.preedit.is_empty() && o.candidates.is_empty(), "a core error and nothing else");
            check(to_wire(to.ver, 1, &ServerMsg::Out(o)).is_some(), "which can be sent");
            check(probe::owner().is_none(), "nobody owns the engine after it");
            let o = to.raw(chr('s'));
            check(o.took_over && !o.core_error && o.handled, "the next key takes over again");
            check(to.features() == want, "with everything applied");

            // The profile, right after the takeover of a connection of the other kind: it must not leave the engine with the settings of either.
            from.keys("s u 3");
            engine::update_in_place_field(|s| s.profile_mode = 2);
            probe::FAIL_PROFILE.store(true, Ordering::SeqCst);
            let o = to.raw(chr('s'));
            check(!probe::FAIL_PROFILE.load(Ordering::SeqCst) && o.core_error && probe::owner().is_none(), "the profile switch fails");
            check(from.features() == if from.ver.is_old() { for_old(from.ver, true) } else { MENU_HORIZONTAL }, "the other connection has its own settings");
            check(to.features() == want, "and so has this one");
            engine::update_in_place_field(|s| s.profile_mode = 0);
        }
        engine::release(old.me);
        engine::release(new.me);
    }
}
