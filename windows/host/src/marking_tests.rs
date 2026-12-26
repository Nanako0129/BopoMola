//! Marking a word in the composition and adding it with Enter (docs/spec/keys-and-composition.md §4.1.7), over a connection, against the real core and a
//! folder of the test's own. What the keys do is the core's (core/tests/engine_user_words_marking.rs); here it is who gets it, what the answers carry, and
//! what the host itself does with Enter. Runs on every platform, like `conn_tests`.
use crate::conn_tests::{App, Plan, Token, DESKTOP, OLD};
use crate::engine::tests::WithUserFiles;
use crate::engine::{self, probe};
use crate::testkit::{check, fail, kind, parse_keys, w, Direct, Need, ENTER, ESC};
use shanjie_core::user_store::FILE;
use shanjie_win_proto::compat::WireVer;
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::user_words::{RESULT_ADDED, RESULT_ALREADY, RESULT_INVALID, RESULT_NOT_HERE};
use shanjie_win_proto::{decode_server, ClientMsg, Key, Out, ServerMsg, BUILD_HASH};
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

/// A setting that is changed over an open composition takes the mark away, and Enter sends: no word is added that nothing marks any more.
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
        let o = typed(&mut a, "enter");
        check(o.commit == w("你好") && o.user_word_result == 0, "Enter sends the text");
    }
    check(stored(&e.dir).is_none(), "and nothing was added");
    for (key_scheme, choice, on) in [(1, 0, true), (0, 0, false), (0, 1, true), (1, 2, false)] {
        let core = Direct::with_settings(&settings(key_scheme, choice));
        let o = parse_keys(WORD).into_iter().chain(parse_keys("S+home")).map(|k| core.key(k)).last().need("a key");
        check(o.marking == on, "a new engine has it from the start");
    }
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
