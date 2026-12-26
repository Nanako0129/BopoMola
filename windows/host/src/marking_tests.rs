//! Marking a word in the composition and adding it with Enter (docs/spec/keys-and-composition.md §4.1.7), over a connection, against the real core and a
//! folder of the test's own. What the keys do is the core's (core/tests/engine_user_words_marking.rs); here it is who gets it, what the answers carry, and
//! what the host itself does with Enter. Runs on every platform, like `conn_tests`.
use crate::conn_tests::{App, Plan, Token, DESKTOP, OLD};
use crate::engine::tests::WithUserFiles;
use crate::engine::{self, probe, Answer, LearnAuth};
use crate::profile::ClientPolicy;
use crate::testkit::{check, fail, kind, parse_keys, w, Direct, Need, ENTER, ESC};
use shanjie_core::user_store::FILE;
use shanjie_win_proto::compat::WireVer;
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::user_words::{RESULT_ADDED, RESULT_ALREADY, RESULT_FAILED, RESULT_INVALID, RESULT_NOT_HERE};
use shanjie_win_proto::{decode_server, ClientMsg, Key, Out, ServerMsg, BUILD_HASH};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::Ordering;

const SHIFT: u32 = 1;
/// 你好
const WORD: &str = "s u 3 c l 3";

fn settings(key_scheme: u8, user_word_marking: u8) -> Settings {
    Settings { key_scheme, user_word_marking, rerank: false, prediction: false, ..Settings::default() }
}

/// The host's whole answer to a key of a DLL that speaks this protocol.
fn press(a: &mut App, key: Key, allow_learning: bool) -> Out {
    let f = a.call_frame(&ClientMsg::Key { ctx: 1, key, allow_learning, left_context: vec![] }).need("an answer");
    match decode_server(&f) {
        Some((_, ServerMsg::Out(o))) => o,
        _ => fail("an Out"),
    }
}

fn typed(a: &mut App, keys: &str) -> Out {
    parse_keys(keys).into_iter().map(|k| press(a, k, true)).last().need("a key")
}

fn stored(dir: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(dir.join(FILE)).ok()?;
    Some(text.lines().skip(1).map(|l| l.split('\t').nth(1).need("a word").to_owned()).collect())
}

/// A DLL that speaks this protocol and came with another host.
fn of_another_build() -> App {
    let mut a = App::dial(WireVer::V20, Plan::default());
    check(a.call(&ClientMsg::Hello { build_hash: BUILD_HASH ^ 1, pid: 1, tid: 2, app_id: w("notepad.exe") }).is_some(), "it is welcomed");
    a
}

/// Shift marks, Enter adds and sends nothing, and only the Enter after it sends, whichever way Shift+Enter is set and whether Shift is still down.
#[test]
fn enter_on_a_mark_adds_the_word_and_sends_nothing() {
    let e = WithUserFiles::new("marking-adds", |_| {});
    let mut a = App::new(WireVer::V20);
    let mut added = RESULT_ADDED;
    for shift_enter_commit_only in [false, true] {
        engine::apply_settings_in_place(&Settings { shift_enter_commit_only, ..settings(1, 0) });
        for modifiers in [0, SHIFT] {
            check(typed(&mut a, WORD).preedit == w("你好"), "the word");
            let o = typed(&mut a, "S+home");
            check(o.user_word_marking && (o.active_span_utf16_start, o.active_span_utf16_len, o.cursor_utf16) == (0, 2, 0), "it is marked");
            let o = press(&mut a, Key { modifiers, ..kind(ENTER) }, true);
            check(o.user_word_result == added && !o.user_word_marking, "Enter says what became of it");
            check(o.handled && o.commit.is_empty() && o.preedit == w("你好") && o.cursor_utf16 == 0, "and the composition stays");
            check(stored(&e.dir).is_some_and(|l| l == ["你好"]), "it is in the file");
            added = RESULT_ALREADY;
            let o = press(&mut a, Key { modifiers, ..kind(ENTER) }, true);
            if modifiers == 0 || shift_enter_commit_only {
                check(o.commit == w("你好") && o.handled && o.user_word_result == 0, "the next one sends it");
            }
            typed(&mut a, "esc esc");
        }
    }
}

/// No file is touched by what is no word, nor where nothing may be learned: a field of the app that is private, and a program that may not write.
#[test]
fn a_mark_that_is_no_word_or_may_not_be_learned_adds_nothing() {
    let e = WithUserFiles::new("marking-refused", |_| {});
    engine::apply_settings_in_place(&settings(1, 0));
    let mut a = App::new(WireVer::V20);
    typed(&mut a, WORD);
    check(typed(&mut a, "S+left").user_word_marking, "one character is marked");
    check(typed(&mut a, "enter").user_word_result == RESULT_INVALID, "which is no word");
    typed(&mut a, "esc esc");

    typed(&mut a, WORD);
    typed(&mut a, "S+home");
    let o = press(&mut a, kind(ENTER), false);
    check(o.user_word_result == RESULT_NOT_HERE && o.commit.is_empty() && o.preedit == w("你好"), "the field became private");
    typed(&mut a, "esc esc");
    drop(a);
    for token in [Token { app_container: true, ..DESKTOP }, Token { integrity: 0x1000, ..DESKTOP }] {
        let mut a = App::open(WireVer::V20, Plan { token: Some(token), ..Plan::default() });
        typed(&mut a, WORD);
        check(typed(&mut a, "S+home").user_word_marking, "the word can be marked");
        check(typed(&mut a, "enter").user_word_result == RESULT_NOT_HERE, "and is not added");
    }
    check(stored(&e.dir).is_none(), "there is no file");
}

/// A setting that is changed over an open composition takes the mark away. The client still shows it, so the Enter that was to add the word does nothing
/// but say so, and the next one sends.
#[test]
fn the_setting_reaches_an_open_connection() {
    let e = WithUserFiles::new("marking-setting", |_| {});
    let mut a = App::new(WireVer::V20);
    // (key scheme, stored choice, whether it is on)
    for (key_scheme, choice, on) in [(1, 0, true), (1, 2, false), (0, 0, false), (0, 1, true), (1, 1, true), (0, 2, false), (1, 0, true)] {
        engine::apply_settings_in_place(&settings(key_scheme, choice));
        typed(&mut a, WORD);
        let o = typed(&mut a, "S+home");
        check(o.user_word_marking == on && o.cursor_utf16 == 0, &format!("key scheme {key_scheme}, choice {choice}"));
        engine::apply_settings_in_place(&settings(1 - key_scheme, choice));
        let mut o = typed(&mut a, "enter");
        if on {
            check(o.handled && o.commit.is_empty() && o.preedit == w("你好") && o.user_word_result == RESULT_FAILED, "Enter on what was marked");
            o = typed(&mut a, "enter");
        }
        check(o.commit == w("你好") && o.user_word_result == 0, "Enter sends the text");
    }
    check(stored(&e.dir).is_none(), "and nothing was added");
    for (key_scheme, choice, on) in [(1, 0, true), (0, 0, false), (0, 1, true), (1, 2, false)] {
        let core = Direct::with_settings(&settings(key_scheme, choice));
        let o = parse_keys(WORD).into_iter().chain(parse_keys("S+home")).map(|k| core.key(k)).last().need("a key");
        check(o.marking == on, "a new engine has it from the start");
    }
}

/// The settings `base` names, and each other state that one more value can bring them to. Every name they are read by is tried: a new setting is in here
/// without anyone thinking of it.
fn every_change(base: &[(&str, u32)]) -> (Settings, Vec<(String, Settings)>) {
    let names = RefCell::new(Vec::new());
    let read = |change: Option<(&str, u32)>| {
        let get = |name: &str| {
            names.borrow_mut().push(name.to_owned());
            change.iter().chain(base).find(|(n, _)| *n == name).map(|(_, v)| *v)
        };
        Settings::from_lookup(get, [])
    };
    let from = read(None);
    let mut changes: Vec<(String, Settings)> = Vec::new();
    let all = names.borrow().clone();
    for name in &all {
        for v in (0..4).chain([u32::MAX]) {
            let to = read(Some((name, v)));
            if to != from && !changes.iter().any(|(_, s)| *s == to) {
                changes.push((format!("{name} = {v}"), to));
            }
        }
    }
    (from, changes)
}

/// Any setting that changes under a mark, from the settings page or from the menu: as long as the client shows that Enter adds the word, Enter sends
/// nothing. It adds the word, or it says that the word was not saved; Esc, Backspace and Delete never take more than the mark covers.
#[test]
fn a_mark_on_the_screen_is_never_sent_whatever_setting_changes() {
    let e = WithUserFiles::new("marking-every-setting", |_| {});
    let (from, changes) = every_change(&[("UserWordMarking", 1), ("HalfPunct", 1), ("Rerank", 0), ("Prediction", 0)]);
    engine::apply_settings_in_place(&from);
    let mut a = App::new(WireVer::V20);
    let (mut lost, mut kept) = (0, 0);
    for (what, to) in &changes {
        let rebuilds = engine::affects_rebuild(&from, to);
        let change = |menu: bool, s: &Settings| match (rebuilds, menu) {
            (true, _) => e.rebuild(s),
            (false, false) => _ = engine::apply_settings_in_place(s),
            (false, true) => _ = engine::update_in_place_field(|now| *now = s.clone()),
        };
        // The menu has none of the ones that take a new engine or another way to write Double Pinyin.
        for menu in if rebuilds || from.affects_shuangpin(to) { &[false][..] } else { &[false, true] } {
            let mut gone = false;
            let keys = ["enter", "S+enter", "esc", "bksp", "del"];
            for key in &keys[..if rebuilds { 1 } else { 5 }] {
                typed(&mut a, WORD);
                check(typed(&mut a, "S+home").user_word_marking, "it is marked");
                change(*menu, to);
                let o = typed(&mut a, key);
                let what = format!("{what}, menu {menu}, {key}");
                check(o.handled && o.commit.is_empty() && !o.user_word_marking, &format!("{what}: nothing is sent"));
                if key.ends_with("enter") {
                    gone = o.user_word_result == RESULT_FAILED;
                    check(gone || matches!(o.user_word_result, RESULT_ADDED | RESULT_ALREADY), &format!("{what}: it says what became of the word"));
                    if gone { lost += 1 } else { kept += 1 }
                } else {
                    check(o.user_word_result == 0, &format!("{what}: no word was to be added"));
                }
                // Another way to write Double Pinyin clears any composition.
                let empty = from.affects_shuangpin(to) || (!gone && matches!(*key, "bksp" | "del"));
                check(o.preedit == if empty { vec![] } else { w("你好") }, &format!("{what}: the text"));
                typed(&mut a, "esc esc");
                change(*menu, &from);
            }
        }
    }
    println!("{} changes; {lost} times the mark was gone, {kept} times not", changes.len());
    check(changes.len() > 60 && lost > 100 && kept > 20, "both come up");
}

/// What else reaches the core between a mark and its Enter.
#[test]
fn a_mark_on_the_screen_is_never_sent_whatever_else_happens() {
    let e = WithUserFiles::new("marking-everything-else", |_| {});
    engine::apply_settings_in_place(&settings(1, 0));
    let mut a = App::new(WireVer::V20);
    let auth = LearnAuth { write: true, read: true };
    let marked = |a: &mut App| {
        typed(a, WORD);
        check(typed(a, "S+home").user_word_marking, "it is marked");
    };

    marked(&mut a);
    a.call_frame(&ClientMsg::SetFullWidth { ctx: 1, on: true }).need("an answer");
    let o = typed(&mut a, "enter");
    check(o.commit.is_empty() && o.preedit == w("你好") && o.user_word_result == RESULT_FAILED, "the full-width state from the menu");
    a.call_frame(&ClientMsg::SetFullWidth { ctx: 1, on: false }).need("an answer");
    typed(&mut a, "esc esc");

    // A client that draws the answer has no mark on the screen any more, and its Enter sends.
    marked(&mut a);
    let Answer::Out(o) = engine::set_full_width(a.me(), true, true) else { fail("an answer") };
    check(!o.user_word_marking && o.preedit == w("你好"), "the answer has the text without the mark");
    let o = typed(&mut a, "enter");
    check(o.commit == w("你好") && o.user_word_result == 0, "the full-width state from the menu, drawn at once");

    // The state that is on already takes nothing away.
    a.call_frame(&ClientMsg::SetFullWidth { ctx: 1, on: true }).need("an answer");
    marked(&mut a);
    let o = typed(&mut a, "enter");
    check(o.commit.is_empty() && matches!(o.user_word_result, RESULT_ADDED | RESULT_ALREADY), "full width all along");
    a.call_frame(&ClientMsg::SetFullWidth { ctx: 1, on: false }).need("an answer");
    typed(&mut a, "esc esc");

    // The client draws what comes of this one too.
    marked(&mut a);
    let f = a.call_frame(&ClientMsg::SetAscii { ctx: 1, on: true, allow_learning: true }).need("an answer");
    let Some((_, ServerMsg::Out(o))) = decode_server(&f) else { fail("an Out") };
    check(!o.user_word_marking, "the answer has no mark");
    if !o.preedit.is_empty() {
        let o = typed(&mut a, "enter");
        check(!o.commit.is_empty() && o.user_word_result == 0, "the switch to English, drawn at once");
    }
    a.call_frame(&ClientMsg::SetAscii { ctx: 1, on: false, allow_learning: true }).need("an answer");
    typed(&mut a, "esc esc");

    // A key that does not act on a mark goes on as it always does, also when the mark is gone and the client does not know.
    marked(&mut a);
    engine::apply_settings_in_place(&settings(1, 2));
    let o = press(&mut a, Key { modifiers: 2, ..kind(ENTER) }, true);
    check(!o.handled && o.user_word_result == 0, "Ctrl+Enter is the app's");
    engine::apply_settings_in_place(&settings(1, 0));
    typed(&mut a, "esc esc");

    // Another client has no mark on its screen.
    marked(&mut a);
    let mut b = App::new(WireVer::V20);
    let o = typed(&mut b, "enter");
    check(!o.handled && o.user_word_result == 0, "the first Enter of another client");

    // Linux gives the state it holds with each key; and the profile goes to the core right before the key.
    let (plain, chat) = (ClientPolicy::desktop_app("notepad.exe"), ClientPolicy::chat_desktop());
    for (what, policy, on, result) in [("the same", plain, false, RESULT_ALREADY), ("full width", plain, true, RESULT_FAILED), ("the chat profile", chat, false, RESULT_FAILED)] {
        marked(&mut a);
        let (Answer::Out(o), _) = engine::key_with_full_width(a.me(), kind(ENTER), policy, &[], auth, on) else { fail("an answer") };
        check(o.commit.is_empty() && o.preedit == w("你好") && o.user_word_result == result, &format!("with the key: {what}"));
        typed(&mut a, "esc esc");
    }

    // These do not take a mark away.
    let page = |m: ClientMsg| engine::user_words(&m).need("an answer");
    for (what, act) in [
        ("learning is cleared", (&|| check(engine::clear_learning(), "cleared")) as &dyn Fn()),
        ("the list is read", &|| _ = page(ClientMsg::ListUserWords { offset: 0, limit: 10 })),
        ("the words are cleared", &|| _ = page(ClientMsg::ClearUserWords)),
        ("memory is given back", &|| _ = engine::trim_memory(true)),
    ] {
        marked(&mut a);
        act();
        let o = typed(&mut a, "enter");
        check(o.commit.is_empty() && matches!(o.user_word_result, RESULT_ADDED | RESULT_ALREADY), what);
        typed(&mut a, "esc esc");
    }
    check(stored(&e.dir).is_some_and(|l| l == ["你好"]), "the word is in the file");
}

/// A DLL of another version or build has no hint and does not know that Enter must not repeat. With the setting on, every key does for it what it does with
/// the setting off, in answers that are the same to the byte.
#[test]
fn a_dll_that_came_with_another_host_marks_nothing() {
    let e = WithUserFiles::new("marking-old", |_| {});
    let keys: Vec<Key> = ["s u 3 c l 3 j i 3 space ,", "S+left S+right S+home S+end left right home end enter S+enter esc bksp del down S+a"]
        .iter()
        .flat_map(|l| parse_keys(l))
        .collect();
    let frames = |dll: Option<WireVer>, on: bool| -> Vec<Vec<u8>> {
        engine::apply_settings_in_place(&settings(1, if on { 1 } else { 2 }));
        let mut a = dll.map_or_else(of_another_build, App::new);
        let mut bits = 0x2545_F491_4F6C_DD1Du64;
        (0..600)
            .map(|_| {
                bits ^= bits << 13;
                bits ^= bits >> 7;
                bits ^= bits << 17;
                // Half of the keys from the first line, so that there is something to mark.
                let n = if bits & 1 == 0 { (bits >> 8) as usize % 11 } else { 11 + (bits >> 8) as usize % (keys.len() - 11) };
                let mut f = a.call_frame(&ClientMsg::Key { ctx: 1, key: keys[n], allow_learning: true, left_context: vec![] }).need("an answer");
                f[16..24].fill(0); // `config_gen` counts the changes of the settings
                f
            })
            .collect()
    };
    for dll in OLD.into_iter().map(Some).chain([None]) {
        check(frames(dll, true) == frames(dll, false), &format!("the same answers for {:?}", dll.map(WireVer::proto)));
    }
    check(stored(&e.dir).is_none(), "nothing was added");
    // The same keys mark for a DLL of this host.
    engine::apply_settings_in_place(&settings(1, 1));
    let mut a = App::new(WireVer::V20);
    typed(&mut a, WORD);
    check(typed(&mut a, "S+left").user_word_marking, "which the setting is for");
}

/// Enter waits for the rerank because it sends the text. On a mark it does not send, so it does not wait; anything that takes the mark away makes it wait again.
#[test]
fn enter_on_a_mark_does_not_wait_for_the_rerank() {
    let _e = WithUserFiles::new("marking-rerank", |_| {});
    engine::apply_settings_in_place(&Settings { rerank: true, ..settings(1, 0) });
    let mut a = App::new(WireVer::V20);
    // 我等一下在過去: a sentence that leaves a job (`rerank_tests`).
    const SENTENCE: &str = "j i 3 2 / 3 u space v u 8 4 y 9 4 e j i 4 f m 4";
    let gate = probe::GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let waits = || probe::ENTER_WAITS.load(Ordering::SeqCst);
    let before = waits();
    check(typed(&mut a, SENTENCE).pending, "a job is on its way");
    check(typed(&mut a, "S+left S+left").user_word_marking, "two characters are marked");
    let o = typed(&mut a, "enter");
    check(o.user_word_result != 0 && o.commit.is_empty(), "the answer to the mark");
    check(waits() == before, "came without a wait");

    // Marked again, and then something typed by hand: that is new text with a job of its own.
    typed(&mut a, "end");
    check(typed(&mut a, "S+left S+left").user_word_marking, "marked again");
    a.call_frame(&ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("，"), allow_learning: true }).need("an answer");
    check(probe::in_flight(a.me()), "the new text has a job");
    let o = typed(&mut a, "enter");
    check(!o.commit.is_empty(), "Enter sends");
    check(waits() == before + 1, "and waited for it");
    drop(gate);
    press(&mut a, kind(ESC), true);
}
