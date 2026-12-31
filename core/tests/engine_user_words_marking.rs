//! Marking a part of the composition with Shift and adding it to the words of the user (docs/spec/keys-and-composition.md §4.1.7,
//! core/src/engine/marking.rs). Invented words. The tests with the real data need data/lm.

use core::engine::*;
use core::fuzzy::{FUZZY_ADJACENT, FUZZY_ONE_SYM, FUZZY_SOUND};
use core::lm::{CappedLexicon, Lm};
use core::user_store::{FILE, TMP};
use core::user_words::{HEADER, MAX_WORDS};
use core::Lexicon;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::scratch;

const DAY: i64 = 20_000;
const LEARNING: &str = core::learn_store::FILE;
/// Each character is one a syllable; 喜歡 and 月薪 are words.
const LEX: &str = "ㄊㄚ 他 -2.0\nㄏㄣˇ 很 -2.0\nㄒㄧˇ 喜 -3.0\nㄒㄧˇ 洗 -3.1\nㄏㄨㄢ 歡 -3.0\nㄒㄧˇ-ㄏㄨㄢ 喜歡 -2.5\nㄋㄧˇ 你 -2.0\nㄩㄝˋ 月 -4.0\nㄩㄝˋ 閱 -4.5\nㄒㄧㄣ 心 -4.0\nㄒㄧㄣ 薪 -4.5\nㄩㄝˋ-ㄒㄧㄣ 月薪 -5.28\n";
const TEXT: &str = "ㄊㄚ ㄏㄣˇ ㄒㄧˇ ㄏㄨㄢ";
const SHOWN: &str = "他很喜歡";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn dir() -> PathBuf {
    let d = scratch("user-marking");
    fs::create_dir_all(&d).unwrap();
    d
}
/// A model that knows no word: the lexicon's scores decide.
fn no_model() -> Arc<Lm> {
    static M: OnceLock<Arc<Lm>> = OnceLock::new();
    M.get_or_init(|| {
        let mut b = b"SJLM0001".to_vec();
        b.extend(4u32.to_le_bytes());
        b.extend(10u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            b.extend((w.len() as u16).to_le_bytes());
            b.extend(w.as_bytes());
        }
        [0u64, 0, 6, 4].iter().for_each(|v| b.extend(v.to_le_bytes()));
        b.extend(2u32.to_le_bytes());
        [0u32, 2].iter().for_each(|v| b.extend(v.to_le_bytes()));
        [5u64, 4].iter().for_each(|v| b.extend(v.to_le_bytes()));
        [0u32, 2, 3].iter().for_each(|v| b.extend(v.to_le_bytes()));
        b.extend(3u32.to_le_bytes());
        [2u32, 3, 1, 3, 2, 2].iter().for_each(|v| b.extend(v.to_le_bytes()));
        Arc::new(Lm::parse(&b).unwrap())
    })
    .clone()
}
fn open(e: &mut Engine, d: &Path) {
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.learning_open(d).unwrap();
    assert_eq!(e.user_words_open(d), None);
}
fn tiny_in(layout: Layout, d: &Path) -> Engine {
    let lex = Arc::new(Lexicon::parse(LEX).unwrap());
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), None).unwrap());
    let mut e = Engine::with_lexicon(lex, layout);
    e.set_lm(no_model(), capped);
    e.set_prediction(false).unwrap();
    open(&mut e, d);
    e
}
/// The small lexicon, marking on.
fn tiny(d: &Path) -> Engine {
    let mut e = tiny_in(Layout::Standard, d);
    assert!(!e.set_user_word_marking(true).user_word_marking);
    e
}
/// The same with more words in the lexicon, nothing learned.
fn tiny_with(more: &str) -> Engine {
    let lex = Arc::new(Lexicon::parse(&format!("{LEX}{more}")).unwrap());
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Standard);
    e.set_lm(no_model(), capped);
    e.set_prediction(false).unwrap();
    open(&mut e, &dir());
    e.set_user_word_marking(true);
    e
}
/// As in the App, with the correction; `d` for what is learned and added.
fn shared_real() -> &'static core::engine::Shared {
    static S: std::sync::OnceLock<core::engine::Shared> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        let data = root().join("data");
        let mut e = Engine::new(&data.join("lexicon"), Layout::Standard).unwrap();
        e.load_lm(&data.join("lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&data.join("lm/tinylm.sjtl")).unwrap();
        e.share().unwrap()
    })
}

fn real(layout: Layout, d: &Path) -> Engine {
    let mut e = Engine::new_shared(shared_real(), layout, None).unwrap();
    e.set_rerank(true).unwrap();
    open(&mut e, d);
    e
}

fn k(kind: KeyKind) -> Key {
    Key::new(kind)
}
fn shift(kind: KeyKind) -> Key {
    Key { kind, ch: '\0', modifiers: MOD_SHIFT }
}
use KeyKind::{Backspace, Delete, Down, End, Enter, Esc, Home, Left, PageDown, PageUp, Right, Space, Tab, Up};
fn keys_of(layout: Layout, reading: &str) -> Vec<Key> {
    let mut v = Vec::new();
    for syl in reading.split(' ').filter(|s| !s.is_empty()) {
        let mut toned = false;
        for c in syl.chars() {
            v.push(Key::ch(layout.key_of_tone(c).inspect(|_| toned = true).or_else(|| layout.key_of_symbol(c)).unwrap(), 0));
        }
        if !toned {
            v.push(k(Space));
        }
    }
    v
}
fn press(e: &mut Engine, keys: &[Key]) -> Output {
    keys.iter().map(|&key| e.key(key).unwrap()).last().unwrap()
}
fn typed(e: &mut Engine, before: &str, reading: &str) -> Output {
    e.reset(ResetMode::Discard);
    e.set_left_context(before);
    press(e, &keys_of(Layout::Standard, reading))
}
/// `n` characters marked, back from the cursor.
fn mark(e: &mut Engine, n: usize) -> Output {
    press(e, &vec![shift(Left); n])
}
/// What is marked, None when nothing is.
fn marked(o: &Output) -> Option<String> {
    let (s, n) = (o.active_span_utf16_start as usize, o.active_span_utf16_len as usize);
    o.user_word_marking.then(|| String::from_utf16(&o.preedit.encode_utf16().skip(s).take(n).collect::<Vec<_>>()).unwrap())
}
fn list(e: &Engine) -> Vec<(String, String)> {
    e.user_words_page(0, 256).items.into_iter().map(|w| (w.reading.clone(), w.word.clone())).collect()
}
fn pair(reading: &str, word: &str) -> (String, String) {
    (reading.to_string(), word.to_string())
}
/// `word` picked in the window for the span that ends at the cursor, which goes back to the end.
fn pick(e: &mut Engine, word: &str) -> Option<Output> {
    let mut o = e.key(k(Space)).unwrap();
    for _ in 0..o.total {
        if o.candidates[o.selected.unwrap()] == word {
            e.key(k(Enter)).unwrap();
            return Some(e.key(k(End)).unwrap());
        }
        o = e.key(k(Right)).unwrap();
    }
    e.key(k(Esc)).unwrap();
    None
}

// ---- the mark ----

/// One character at a time, past where it began, to the ends; the text and the cursor are what they are without marking.
#[test]
fn shift_and_the_arrows_move_the_mark() {
    for layout in [Layout::Standard, Layout::Eten] {
        for scheme in 0..3 {
            let (mut e, mut off) = (tiny_in(layout, &dir()), tiny_in(layout, &dir()));
            e.set_user_word_marking(true);
            for e in [&mut e, &mut off] {
                e.set_key_scheme(scheme).unwrap();
                press(e, &keys_of(layout, TEXT));
            }
            for (key, want, cursor) in [
                (shift(Right), None, 4),
                (shift(Left), Some("歡"), 3),
                (shift(Left), Some("喜歡"), 2),
                (shift(Left), Some("很喜歡"), 1),
                (shift(Left), Some(SHOWN), 0),
                (shift(Left), Some(SHOWN), 0),
                (shift(Right), Some("很喜歡"), 1),
                (shift(End), None, 4),
                (shift(Home), Some(SHOWN), 0),
                (shift(End), None, 4),
                (k(Left), None, 3),
                (k(Left), None, 2),
                (shift(Left), Some("很"), 1),
                (shift(Right), None, 2),
                (shift(Right), Some("喜"), 3),
                (shift(End), Some("喜歡"), 4),
                (shift(Home), Some("他很"), 0),
                (k(Right), None, 1),
                (shift(End), Some("很喜歡"), 4),
                (k(Left), None, 3),
                (shift(Left), Some("喜"), 2),
                (k(End), None, 4),
                (k(Home), None, 0),
                (shift(Left), None, 0),
                (shift(Home), None, 0),
            ] {
                let (mut o, plain) = (e.key(key).unwrap(), off.key(key).unwrap());
                assert_eq!((marked(&o).as_deref(), o.cursor_utf16, o.preedit.as_str()), (want, cursor, SHOWN), "scheme {scheme}");
                if want.is_some() {
                    (o.user_word_marking, o.active_span_utf16_start, o.active_span_utf16_len) = (false, plain.active_span_utf16_start, plain.active_span_utf16_len);
                }
                assert!(o == plain, "scheme {scheme}: only the mark differs");
            }
        }
    }
}

/// With something open or unfinished the arrows do what they did, and afterwards nothing is marked.
#[test]
fn nothing_is_marked_while_something_is_open() {
    let syl = |e: &mut Engine, r: &str| press(e, &keys_of(Layout::Standard, r));
    type Setup<'a> = (&'a str, u32, &'a dyn Fn(&mut Engine));
    let setups: [Setup; 11] = [
        ("nothing", 0, &|_| {}),
        ("an unfinished syllable", 0, &|e| drop(press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[Key::ch('s', 0)]].concat()))),
        ("the same, Microsoft's keys", 1, &|e| drop(press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[Key::ch('s', 0)]].concat()))),
        ("the same, and it may be English", 0, &|e| {
            e.set_english(true).unwrap();
            press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[Key::ch('s', 0), Key::ch('u', 0)]].concat());
        }),
        ("the window", 0, &|e| drop(press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[k(Space)]].concat()))),
        ("the window, Microsoft's keys", 1, &|e| drop(press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[k(Down)]].concat()))),
        ("the symbol leader", 1, &|e| drop(press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[Key::ch('`', 0)]].concat()))),
        ("the symbol leader, set by itself", 0, &|e| {
            e.set_backtick_key(2).unwrap();
            press(e, &[&keys_of(Layout::Standard, TEXT)[..], &[Key::ch('`', 0)]].concat());
        }),
        ("the English state", 0, &|e| {
            syl(e, TEXT);
            e.set_ascii(true).unwrap();
        }),
        ("an English run", 0, &|e| {
            e.set_english(true).unwrap();
            syl(e, TEXT);
            e.key(Key::ch('a', MOD_SHIFT)).unwrap();
        }),
        ("the entered row", 0, &|e| {
            e.set_prediction(true).unwrap();
            let o = syl(e, "ㄒㄧˇ");
            assert!(!o.candidates.is_empty(), "premise: a row");
            assert_eq!(e.key(k(Tab)).unwrap().selected, Some(0), "premise: entered");
        }),
    ];
    for (what, scheme, setup) in setups {
        for key in [shift(Left), shift(Right), shift(Home), shift(End)] {
            let run = |on: bool| {
                let mut e = tiny_in(Layout::Standard, &dir());
                e.set_user_word_marking(on);
                e.set_key_scheme(scheme).unwrap();
                setup(&mut e);
                let mut all = vec![e.key(key).unwrap()];
                assert!(!all[0].user_word_marking, "{what}");
                all.push(e.key(k(Esc)).unwrap());
                all.push(e.key(k(Enter)).unwrap());
                all
            };
            assert!(run(true) == run(false), "{what}");
        }
    }
}

/// The same for a run of digits, which needs the real data: 1 is also ㄅ.
#[test]
fn nothing_is_marked_in_a_run_of_digits() {
    let run = |on: bool| {
        let mut e = real(Layout::Standard, &dir());
        e.set_english(true).unwrap();
        e.set_user_word_marking(on);
        let mut all = Vec::new();
        for key in [shift(Left), shift(Home), shift(Right), shift(End)] {
            e.reset(ResetMode::Discard);
            press(&mut e, &keys_of(Layout::Standard, TEXT));
            let o = press(&mut e, &[Key::ch('1', 0), Key::ch('0', 0), Key::ch('0', 0)]);
            assert_eq!(o.preedit.chars().count(), 7, "premise: the digits are still open: {}", o.preedit);
            all.extend([key, k(Enter), k(Enter)].map(|key| e.key(key).unwrap()));
            assert!(all.iter().all(|o| !o.user_word_marking && o.user_word_result.is_none()));
        }
        all
    };
    assert!(run(true) == run(false));
}

/// Every other key first gives the mark up and then does what it always does, at the cursor and without replacing anything.
#[test]
fn other_keys_do_what_they_did() {
    let keys = [
        k(Left),
        k(Right),
        k(Home),
        k(End),
        k(Up),
        k(Down),
        k(Space),
        shift(Space),
        k(Tab),
        shift(Tab),
        shift(Up),
        Key::ch('s', 0),
        Key::ch('3', 0),
        Key::ch(',', MOD_SHIFT),
        Key::ch(',', MOD_CONTROL),
        Key::ch('a', MOD_SHIFT),
        Key::ch('=', 0),
        Key::ch('q', MOD_OPTION),
        Key { kind: Backspace, ch: '\0', modifiers: MOD_OPTION },
        Key::keypad('5', 0),
        Key::keypad('5', MOD_SHIFT),
    ];
    let mut tested = 0;
    for scheme in 0..3 {
        for english in [false, true] {
            for key in keys {
                let run = |on: bool| {
                    let mut e = tiny_in(Layout::Standard, &dir());
                    e.set_user_word_marking(on);
                    e.set_key_scheme(scheme).unwrap();
                    e.set_english(english).unwrap();
                    press(&mut e, &keys_of(Layout::Standard, TEXT));
                    assert_eq!(mark(&mut e, 2).user_word_marking, on);
                    let mut all = vec![e.key(key).unwrap()];
                    all.extend(keys_of(Layout::Standard, "ㄋㄧˇ").into_iter().map(|key| e.key(key).unwrap()));
                    all.extend([k(Enter), k(Enter)].map(|key| e.key(key).unwrap()));
                    all
                };
                let (on, off) = (run(true), run(false));
                if !off[0].handled && off[0].commit.is_empty() {
                    continue; // passed on: the next test
                }
                tested += 1;
                assert!(on == off, "key scheme {scheme}, English {english}: {:?} {:?}", on[0].preedit, off[0].preedit);
            }
        }
    }
    assert!(tested > 100, "premise: {tested}");
    // Typed at the end that moved: in front of what was marked from the right, behind what was marked from the left.
    let mut e = tiny(&dir());
    typed(&mut e, "", TEXT);
    mark(&mut e, 2);
    assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit, "他很你喜歡");
    typed(&mut e, "", TEXT);
    press(&mut e, &[k(Home), shift(Right), shift(Right)]);
    assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit, "他很你喜歡");
}

/// Keys that the engine passes on leave the mark: a shortcut of the App, or the Shift key itself on its way.
#[test]
fn keys_that_are_passed_on_leave_the_mark() {
    for scheme in 0..3 {
        let mut e = tiny(&dir());
        e.set_key_scheme(scheme).unwrap();
        typed(&mut e, "", TEXT);
        mark(&mut e, 2);
        for key in [
            Key::ch('c', MOD_COMMAND),
            Key::ch('c', MOD_CONTROL),
            k(PageUp),
            k(PageDown),
            Key { kind: Enter, ch: '\0', modifiers: MOD_COMMAND },
            Key { kind: Esc, ch: '\0', modifiers: MOD_CONTROL },
            Key { kind: Backspace, ch: '\0', modifiers: MOD_COMMAND },
            Key { kind: Left, ch: '\0', modifiers: MOD_OPTION | MOD_SHIFT },
            Key { kind: Enter, ch: '\0', modifiers: MOD_CAPSLOCK },
        ] {
            let o = e.key(key).unwrap();
            assert_eq!((o.handled, o.commit.as_str(), marked(&o).as_deref(), o.user_word_result), (false, "", Some("喜歡"), None), "key scheme {scheme}");
        }
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added), "key scheme {scheme}");
    }
}

#[test]
fn esc_gives_up_the_mark_and_nothing_else() {
    let mut e = tiny(&dir());
    typed(&mut e, "", TEXT);
    for key in [k(Esc), shift(Esc)] {
        mark(&mut e, 2);
        let o = e.key(key).unwrap();
        assert_eq!((o.handled, o.preedit.as_str(), o.cursor_utf16, marked(&o)), (true, SHOWN, 2, None));
        e.key(k(End)).unwrap();
    }
    assert_eq!(e.key(k(Esc)).unwrap().preedit, "", "and the next one goes on as ever");
    assert!(list(&e).is_empty());
}

#[test]
fn backspace_and_delete_take_all_that_is_marked() {
    for key in [k(Backspace), k(Delete), shift(Backspace), shift(Delete)] {
        let mut e = tiny(&dir());
        typed(&mut e, "", TEXT);
        mark(&mut e, 3);
        press(&mut e, &[shift(Right)]);
        let o = e.key(key).unwrap();
        assert_eq!((o.handled, o.preedit.as_str(), o.cursor_utf16, marked(&o)), (true, "他很", 2, None));
        // From the left, with something behind it.
        typed(&mut e, "", TEXT);
        press(&mut e, &[k(Home), k(Right), shift(Right), shift(Right)]);
        let o = e.key(key).unwrap();
        assert_eq!((o.preedit.as_str(), o.cursor_utf16), ("他歡", 1));
        assert_eq!(e.key(k(Backspace)).unwrap().preedit, "歡", "one again");
        // Everything.
        typed(&mut e, "", TEXT);
        press(&mut e, &[shift(Home)]);
        let o = e.key(key).unwrap();
        assert_eq!((o.handled, o.preedit.as_str(), o.commit.as_str()), (true, "", ""));
        assert!(!e.key(k(Enter)).unwrap().handled, "nothing is composed");
        assert!(list(&e).is_empty());
    }
}

/// Settings, a click, a symbol put in, a reset: whatever comes from outside gives the mark up, and nothing is added.
#[test]
fn what_comes_from_outside_gives_up_the_mark() {
    type Act<'a> = (&'a str, &'a dyn Fn(&mut Engine) -> Option<Output>);
    let acts: [Act; 9] = [
        ("the English state", &|e| Some(e.set_ascii(true).unwrap())),
        ("a setting of the keys", &|e| e.set_key_scheme(1).unwrap()),
        ("a detail of the keys", &|e| e.set_shift_letter(1).unwrap()),
        ("another layout", &|e| Some(e.set_layout(Layout::Eten))),
        ("a setting that decodes again", &|e| Some(e.set_tone3(true).unwrap())),
        ("marking off", &|e| Some(e.set_user_word_marking(false))),
        ("a symbol", &|e| e.insert_symbol("★").unwrap()),
        ("a commit", &|e| Some(e.reset(ResetMode::CommitFinished))),
        ("a reset", &|e| Some(e.reset(ResetMode::Discard))),
    ];
    for (what, act) in acts {
        let d = dir();
        let mut e = tiny(&d);
        typed(&mut e, "", TEXT);
        assert!(mark(&mut e, 2).user_word_marking);
        let o = act(&mut e).unwrap();
        assert!(!o.user_word_marking, "{what}");
        let o = e.key(k(Enter)).unwrap();
        assert!(o.user_word_result.is_none() && o.preedit.is_empty(), "{what}: sent, or nothing left to send");
        assert!(list(&e).is_empty() && !d.join(FILE).exists(), "{what}");
    }
    // What decodes nothing leaves it: the text under it is the same. Learning off is found out when the word is added.
    let d = dir();
    let mut e = tiny(&d);
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "", TEXT);
    mark(&mut e, 2);
    e.user_word_remove("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    e.set_learning(true);
    e.set_left_context("");
    e.set_learning_read(false);
    e.set_learning_read(true);
    assert!(e.set_punctuation("!\t！\n"), "premise");
    assert!(e.set_english_raw_preedit(true).unwrap().user_word_marking);
    assert!(e.set_english_lower_first(true).unwrap().user_word_marking);
    assert!(e.set_layout(Layout::Standard).user_word_marking, "the layout it has");
    assert!(e.set_full_width(false).unwrap().user_word_marking, "it was off");
    assert_eq!(e.pick(0).unwrap().map(|o| o.preedit), None, "nothing to click on");
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Added), SHOWN));
}

/// Learning turned off under a mark (the user went to a password field, say) leaves the mark: Enter finds out, and neither adds nor sends.
#[test]
fn learning_turned_off_under_a_mark_leaves_it() {
    let d = dir();
    let mut e = tiny(&d);
    typed(&mut e, "", TEXT);
    mark(&mut e, 2);
    e.set_learning(false);
    let o = e.key(Key::ch('c', MOD_COMMAND)).unwrap();
    assert_eq!(marked(&o).as_deref(), Some("喜歡"));
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.handled, o.commit.as_str(), o.preedit.as_str(), o.user_word_result, o.user_word_marking), (true, "", SHOWN, Some(MarkedWord::NotHere), false));
    assert!(list(&e).is_empty() && !d.join(FILE).exists());
    assert_eq!(e.key(k(Enter)).unwrap().commit, SHOWN);
}

// ---- adding ----

/// The composition stays as it is, the cursor at the end that moved; the next Enter sends it.
#[test]
fn enter_adds_the_marked_word_and_sends_nothing() {
    for scheme in 0..3 {
        for key in [k(Enter), shift(Enter)] {
            for (from_left, cursor) in [(false, 2), (true, 4)] {
                let d = dir();
                let mut e = tiny(&d);
                e.set_key_scheme(scheme).unwrap();
                typed(&mut e, "", TEXT);
                if from_left {
                    press(&mut e, &[k(Left), k(Left), shift(Right), shift(Right)]);
                } else {
                    mark(&mut e, 2);
                }
                let o = e.key(key).unwrap();
                assert_eq!((o.handled, o.commit.as_str(), o.preedit.as_str(), o.cursor_utf16, marked(&o), o.user_word_result), (true, "", SHOWN, cursor, None, Some(MarkedWord::Added)));
                assert_eq!(list(&e), [pair("ㄒㄧˇ ㄏㄨㄢ", "喜歡")]);
                assert_eq!(fs::read_to_string(d.join(FILE)).unwrap(), format!("{HEADER}\nㄒㄧˇ ㄏㄨㄢ\t喜歡\n"));
                // Again: it is there.
                press(&mut e, &[k(End), shift(Left), shift(Left)]);
                let o = e.key(key).unwrap();
                assert_eq!((o.preedit.as_str(), o.user_word_result), (SHOWN, Some(MarkedWord::Already)));
                let o = e.key(k(Enter)).unwrap();
                assert_eq!((o.commit.as_str(), o.user_word_result, list(&e).len()), (SHOWN, None, 1));
            }
        }
    }
}

/// Whatever goes wrong, the text, the cursor and both files are as before, and the next Enter sends the text.
#[test]
fn a_word_that_is_not_added_changes_nothing() {
    let text = "ㄊㄚ ㄏㄣˇ ㄒㄧˇ ㄏㄨㄢ ㄊㄚ ㄏㄣˇ ㄒㄧˇ ㄏㄨㄢ ㄋㄧˇ";
    let full = || (0..MAX_WORDS).map(|i| format!("ㄩㄝˋ ㄒㄧㄣ\t{}{}\n", char::from_u32(0x4E00 + i as u32 / 100).unwrap(), char::from_u32(0x5000 + i as u32 % 100).unwrap())).collect::<String>();
    type Case<'a> = (&'a str, MarkedWord, &'a dyn Fn(&Path) -> Engine, &'a dyn Fn(&mut Engine, &Path), Vec<Key>);
    let plain = |d: &Path| tiny(d);
    let nothing = |_: &mut Engine, _: &Path| {};
    let two = || vec![shift(Left); 2];
    let cases: [Case; 9] = [
        ("one character", MarkedWord::Invalid, &plain, &nothing, vec![shift(Left)]),
        ("nine", MarkedWord::Invalid, &plain, &nothing, vec![shift(Home)]),
        ("a mark in it", MarkedWord::Invalid, &plain, &|e, _| drop(press(e, &[k(Left), Key::ch(',', MOD_SHIFT), k(End)])), vec![shift(Left); 3]),
        (
            "English in it",
            MarkedWord::Invalid,
            &plain,
            &|e, _| {
                e.set_english(true).unwrap();
                press(e, &[Key::ch('a', MOD_SHIFT), k(Space)]);
            },
            vec![shift(Left); 3],
        ),
        ("learning off", MarkedWord::NotHere, &plain, &|e, _| e.set_learning(false), two()),
        ("a key was typed with learning off", MarkedWord::NotHere, &plain, &|e, _| {
            e.set_learning(false);
            press(e, &keys_of(Layout::Standard, "ㄊㄚ"));
            e.set_learning(true);
        }, two()),
        ("it cannot be written", MarkedWord::Failed, &plain, &|_, d| fs::create_dir(d.join(TMP)).unwrap(), two()),
        (
            "the list is full",
            MarkedWord::Full,
            &|d| {
                fs::write(d.join(FILE), format!("{HEADER}\n{}", full())).unwrap();
                tiny(d)
            },
            &nothing,
            two(),
        ),
        ("the file broke", MarkedWord::Unavailable, &plain, &|_, d| fs::write(d.join(FILE), "broken").unwrap(), two()),
    ];
    for (what, want, engine, setup, keys) in cases {
        let d = dir();
        let mut e = engine(&d);
        // Something is learned, so that there is a file of that as well.
        typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
        pick(&mut e, "閱").or_else(|| pick(&mut e, "薪")).unwrap();
        e.key(k(Enter)).unwrap();
        typed(&mut e, "", text);
        setup(&mut e, &d);
        let files = || [FILE, LEARNING].map(|f| fs::read(d.join(f)).ok());
        let before = files();
        let was = press(&mut e, &keys);
        assert!(was.user_word_marking, "{what}");
        let o = e.key(k(Enter)).unwrap();
        assert_eq!((o.handled, o.commit.as_str(), o.user_word_result, o.user_word_marking), (true, "", Some(want), false), "{what}");
        assert_eq!((&o.preedit, o.cursor_utf16), (&was.preedit, was.cursor_utf16), "{what}");
        assert!(files() == before, "{what}: no file changed");
        assert_eq!(e.key(k(Enter)).unwrap().commit, was.preedit, "{what}");
    }
}

/// A word that stood still beside a pick is held by the user from then on: it is not let go of again when something is typed next to it.
#[test]
fn a_word_beside_a_pick_is_held_when_it_is_added() {
    let mut e = tiny(&dir());
    typed(&mut e, "", "ㄒㄧˇ ㄏㄨㄢ ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(pick(&mut e, "心").unwrap().preedit, "喜歡月心");
    assert!(e.frozen_words().contains(&(0, 2, "喜歡".to_string())), "premise");
    press(&mut e, &[k(Home), shift(Right), shift(Right)]);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Added), "喜歡月心"));
    assert_eq!(e.frozen_words(), [(2, 3, "月".to_string())]);
}

/// Without a model the words are only listed, but what is marked is added and held all the same.
#[test]
fn a_word_is_added_without_a_model() {
    let mut e = Engine::with_lexicon(Arc::new(Lexicon::parse(LEX).unwrap()), Layout::Standard);
    open(&mut e, &dir());
    e.set_user_word_marking(true);
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "心").unwrap();
    e.key(k(Left)).unwrap();
    assert_eq!(pick(&mut e, "閱").unwrap().preedit, "閱心");
    mark(&mut e, 2);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Added), "閱心"));
    e.key(k(End)).unwrap();
    assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit, "閱心你");
    // The words around are not held then; adding by itself changes none of them all the same.
    let mut e = Engine::with_lexicon(Arc::new(Lexicon::parse(&format!("{LEX}ㄒㄧˇ-ㄏㄨㄢ 洗歡 -1.0\n")).unwrap()), Layout::Standard);
    open(&mut e, &dir());
    e.set_user_word_marking(true);
    assert_eq!(typed(&mut e, "", "ㄒㄧˇ ㄏㄨㄢ ㄋㄧˇ").preedit, "洗歡你", "premise");
    mark(&mut e, 2);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Added), "洗歡你"));
}

/// A word of the lexicon with fewer characters than syllables: which characters stand over the marked syllables is not known, and nothing is added.
#[test]
fn nothing_is_added_where_characters_and_syllables_differ() {
    let lex = Arc::new(Lexicon::parse_with(&format!("{LEX}ㄐㄧㄣ 金 -4.0\nㄊㄧㄢ 天 -4.0\n"), Some("ㄐㄧㄣ-ㄊㄧㄢ\t今\t-0.1\twikt\n")).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Standard);
    open(&mut e, &dir());
    e.set_user_word_marking(true);
    assert_eq!(typed(&mut e, "", "ㄐㄧㄣ ㄊㄧㄢ ㄒㄧˇ ㄏㄨㄢ ㄋㄧˇ").preedit, "今喜歡你", "premise");
    press(&mut e, &[k(Left), shift(Left), shift(Left)]);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Invalid), "今喜歡你"));
    assert!(list(&e).is_empty());
    // Nor where another word has as many characters more.
    let lex = Arc::new(Lexicon::parse_with(&format!("{LEX}ㄐㄧㄣ 金 -4.0\nㄊㄧㄢ 天 -4.0\n"), Some("ㄐㄧㄣ-ㄊㄧㄢ\t今\t-0.1\twikt\nㄋㄧˇ\t你們\t-0.1\twikt\n")).unwrap());
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Standard);
    e.set_lm(no_model(), capped);
    open(&mut e, &dir());
    e.set_user_word_marking(true);
    assert_eq!(typed(&mut e, "", "ㄐㄧㄣ ㄊㄧㄢ ㄒㄧˇ ㄏㄨㄢ ㄋㄧˇ").preedit, "今喜歡你們", "premise");
    press(&mut e, &[k(Left), shift(Left), shift(Left)]);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Invalid), "今喜歡你們"));
}

/// The text beside the word is what it was, right away and when more is typed.
#[test]
fn the_text_beside_the_word_stays() {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let rows: Vec<(String, Vec<String>)> = rows.into_iter().filter_map(|r| Some((r.ctx, r.reading?))).filter(|r| r.1.len() > 6 && r.1.iter().all(|s| !s.starts_with('_'))).collect();
    let mut e = real(Layout::Standard, &dir());
    e.set_user_word_marking(true);
    let (mut added, mut cut, mut same) = (0, 0, 0);
    for (i, (before, reading)) in rows.iter().enumerate().take(60) {
        e.set_demote(i % 2 == 0).unwrap();
        typed(&mut e, before, &reading.join(" "));
        // In some, punctuation stands before the word.
        let units = reading.len() + usize::from(i % 4 == 1);
        if units > reading.len() {
            press(&mut e, &[k(Home), k(Right), k(Right), Key::ch(',', MOD_SHIFT), k(End)]);
        }
        if let Some(job) = e.take_rerank_job() {
            e.apply_rerank(job.run()).unwrap();
        }
        // Away from the end, two to four characters.
        let (back, n) = (1 + i % 3, 2 + i % 3);
        press(&mut e, &vec![k(Left); back]);
        let o = mark(&mut e, n);
        let words: Vec<usize> = e.path_starts();
        cut += usize::from(!words.contains(&(units - back - n)) || !words.contains(&(units - back)));
        let o2 = e.key(k(Enter)).unwrap();
        if o2.user_word_result != Some(MarkedWord::Added) && o2.user_word_result != Some(MarkedWord::Already) {
            continue;
        }
        added += 1;
        assert_eq!((&o2.preedit, o2.cursor_utf16), (&o.preedit, o.cursor_utf16), "{i}");
        assert!(e.take_rerank_job().is_none(), "{i}: nothing is corrected behind the user's back");
        assert!(e.path_starts().contains(&(units - back - n)) && !(1..n).any(|j| e.path_starts().contains(&(units - back - j))), "{i}: one word");
        // What was put together without a decode is what one gives.
        let state = |e: &Engine| (e.path_starts(), e.total_score().map(f64::to_bits), e.frozen_words());
        let (put, o3) = (state(&e), e.set_demote(i % 2 == 0).unwrap());
        assert_eq!(o3.preedit, o.preedit, "{i}");
        same += usize::from(put == state(&e));
        e.key(k(End)).unwrap();
        let more = press(&mut e, &keys_of(Layout::Standard, "ㄆㄧㄚ ㄏㄠˇ"));
        assert!(more.preedit.starts_with(&o.preedit), "{i}: {} became {}", o.preedit, more.preedit);
    }
    assert!(added > 50 && cut > 15, "premise: {added}, {cut}");
    assert_eq!(same, added);
}

/// So are what is left of a word the mark cuts and a word beside it, though the lexicon does not have them under the sounds as typed: 媽 and 友 have no
/// entry in the neutral tone by themselves, and 師歡 and 喜歡 are read here through a syllable that is like theirs.
#[test]
fn what_the_typed_sounds_do_not_have_stays_beside_the_word() {
    let mut sound = tiny_with("ㄕ 師 -3.0\nㄙ 思 -3.0\nㄕ-ㄏㄨㄢ 師歡 -0.5\n");
    sound.set_fuzzy(FUZZY_SOUND).unwrap();
    let mut slip = tiny(&dir());
    slip.set_fuzzy(FUZZY_ONE_SYM).unwrap();
    let mut engines = [real(Layout::Standard, &dir()), sound, slip];
    for e in &mut engines {
        e.set_user_word_marking(true);
        e.set_prediction(false).unwrap();
    }
    for (i, reading, shown, at) in [
        (0, "ㄔㄣˊ ㄇㄚ ㄇㄚ˙ ㄏㄣˇ ㄏㄠˇ", "陳媽媽很好", 0),
        (0, "ㄨㄤˊ ㄅㄚˋ ㄅㄚ˙ ㄏㄣˇ ㄏㄠˇ", "王爸爸很好", 0),
        (0, "ㄇㄞˇ ㄉㄨㄥ ㄒㄧ˙ ㄏㄣˇ ㄏㄠˇ", "買東西很好", 0),
        (0, "ㄌㄠˇ ㄆㄥˊ ㄧㄡ˙ ㄏㄣˇ ㄏㄠˇ", "老朋友很好", 0),
        (1, "ㄊㄚ ㄙ ㄏㄨㄢ ㄩㄝˋ ㄒㄧㄣ", "他師歡月薪", 3),
        (1, "ㄊㄚ ㄙ ㄏㄨㄢ ㄩㄝˋ ㄒㄧㄣ", "他師歡月薪", 0),
        (2, "ㄩㄝˋ ㄒㄧㄣ ㄒㄧˇ ㄏㄨㄤ", "月薪喜歡", 0),
    ] {
        let e = &mut engines[i];
        assert_eq!(typed(e, "", reading).preedit, shown, "premise");
        press(e, &[&[k(Home)][..], &vec![k(Right); at], &[shift(Right), shift(Right)]].concat());
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added), "{shown}");
        let state = |e: &Engine| (e.path_starts(), e.total_score().map(f64::to_bits), e.frozen_words());
        let was = state(e);
        assert_eq!(e.frozen_words().iter().map(|f| f.1 - f.0).sum::<usize>(), shown.chars().count() - 2, "all of it is held");
        assert_eq!(e.set_demote(true).unwrap().preedit, shown, "decoded again");
        assert!(state(e) == was, "{shown}");
        e.key(k(End)).unwrap();
        let more = press(e, &keys_of(Layout::Standard, "ㄊㄚ")).preedit;
        assert!(more.starts_with(shown) && more.chars().count() == shown.chars().count() + 1, "{shown} became {more}");
        // Picking a word beside it lets go of nothing.
        press(e, &[k(Home)]);
        press(e, &vec![k(Right); at + 2]);
        let c = shown.chars().nth(at + 1).unwrap().to_string();
        assert_eq!(pick(e, &c).unwrap().preedit, more);
    }
}

/// What is held has the score it is shown with, so that what is typed on is read as before.
#[test]
fn what_is_held_keeps_its_score() {
    let mut e = tiny_with("ㄕ-ㄏㄨㄢ 師歡 -0.5\nㄙ 思 -3.0\n");
    e.set_fuzzy(FUZZY_SOUND).unwrap();
    assert_eq!(typed(&mut e, "", "ㄙ ㄏㄨㄢ ㄩㄝˋ ㄒㄧㄣ").preedit, "師歡月薪", "premise");
    let was = e.total_score().unwrap();
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    assert_eq!(e.path_starts(), [0, 2]);
    assert!((e.total_score().unwrap() - was).abs() < 1e-9, "{} was {was}", e.total_score().unwrap());
}

/// Turning off what a held word was read through lets go of it, and its syllables become ones of the lexicon as those of the other words do: else
/// nothing could be decoded once it is let go of.
#[test]
fn a_held_word_goes_with_the_setting_it_was_read_through() {
    type Off<'a> = &'a dyn Fn(&mut Engine) -> Output;
    let cases: [(u32, &str, &str, Off); 2] = [
        (FUZZY_ONE_SYM, "ㄒㄧˇ ㄏㄨㄤ", "ㄒㄧˇ ㄏㄨㄢ", &|e| e.set_fuzzy(0).unwrap()),
        (0, "ㄒㄧˊ ㄏㄣˇ", "ㄒㄧˇ ㄏㄣˇ", &|e| e.set_tone3(false).unwrap()),
    ];
    for (flags, reading, written, off) in cases {
        let mut e = tiny_with("ㄒㄧˇ-ㄏㄣˇ 喜很 -0.5\n");
        e.set_fuzzy(flags).unwrap();
        let shown = typed(&mut e, "", &format!("{reading} ㄩㄝˋ ㄒㄧㄣ")).preedit;
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        assert!(e.frozen_words().iter().any(|f| (f.0, f.1) == (0, 2)) && e.syllables().join(" ").starts_with(reading), "premise: {shown} {:?}", e.frozen_words());
        assert_eq!(off(&mut e).preedit, shown);
        assert_eq!(e.syllables().join(" "), format!("{written} ㄩㄝˋ ㄒㄧㄣ"));
        assert!(e.frozen_words().is_empty());
        press(&mut e, &[k(Home), k(Right), k(Delete)]);
        assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄊㄚ")).preedit.chars().count(), 4, "it still decodes");
    }
}

/// A pick beside the added word is no such word: the lexicon has it, and it stays the user's choice over a setting.
#[test]
fn a_pick_beside_the_added_word_outlives_a_setting() {
    for off in [(|e| e.set_fuzzy(0).unwrap()) as fn(&mut Engine) -> Output, |e| e.set_tone3(false).unwrap()] {
        let mut e = tiny(&dir());
        e.set_fuzzy(FUZZY_ONE_SYM).unwrap();
        assert_eq!(typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄒㄧˇ ㄏㄨㄢ").preedit, "月薪喜歡", "premise");
        press(&mut e, &[k(Left), k(Left), k(Left)]);
        assert_eq!(pick(&mut e, "閱").unwrap().preedit, "閱薪喜歡", "premise");
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        assert_eq!(off(&mut e).preedit, "閱薪喜歡");
        press(&mut e, &[k(End)]);
        assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄊㄚ")).preedit, "閱薪喜歡他");
    }
}

/// A long text is kept short for the decoder by fixing its head, but not on a key typed at its start: that is left to the next one that decodes. A
/// mark and an added word are none.
#[test]
fn a_long_text_is_not_decoded_by_a_mark() {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let long: Vec<String> = rows.into_iter().filter_map(|r| r.reading).filter(|r| r.iter().all(|s| !s.starts_with('_'))).flatten().take(60).collect();
    let mut e = real(Layout::Standard, &dir());
    e.set_user_word_marking(true);
    typed(&mut e, "", &long.join(" "));
    assert!(e.frozen_words().is_empty(), "premise: just short enough");
    e.key(k(Home)).unwrap();
    let was = press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ ㄏㄠˇ ㄇㄚ˙"));
    assert!(e.frozen_words().is_empty() && was.preedit.chars().count() == 63, "premise: too long, and nothing is fixed");
    e.key(k(Right)).unwrap();
    let o = mark(&mut e, 2);
    assert_eq!((marked(&o).as_deref(), &o.preedit, e.frozen_words().len()), (Some("嗎輸"), &was.preedit, 0));
    // Neither does one that is not read now, which leaves the text as it was.
    e.set_learning_read(false);
    let o = e.key(k(Enter)).unwrap();
    assert!(matches!(o.user_word_result, Some(MarkedWord::Added | MarkedWord::Already)));
    assert_eq!((&o.preedit, o.cursor_utf16, e.frozen_words().len()), (&was.preedit, 2, 0));
    e.set_learning_read(true);
    mark(&mut e, 2);
    let o = e.key(k(Enter)).unwrap();
    assert!(matches!(o.user_word_result, Some(MarkedWord::Added | MarkedWord::Already)));
    assert_eq!((&o.preedit, o.cursor_utf16), (&was.preedit, 0));
}

/// The same beside a word that comes up because it was picked before: once it is held it has the score of a held word.
#[test]
fn a_word_picked_before_is_held_beside_the_added_one() {
    let mut e = tiny(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "他", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "月薪").unwrap();
    e.key(k(Enter)).unwrap();
    assert_eq!(typed(&mut e, "", "ㄊㄚ ㄩㄝˋ ㄒㄧㄣ ㄒㄧˇ ㄏㄨㄢ").preedit, "他月薪喜歡", "premise");
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    let state = |e: &Engine| (e.path_starts(), e.total_score(), e.frozen_words());
    let put = state(&e);
    assert_eq!(e.set_demote(true).unwrap().preedit, "他月薪喜歡");
    assert_eq!(put, state(&e));
}

/// The correction of the text before the mark comes too late: what is added is what is shown.
#[test]
fn a_correction_does_not_change_the_text_under_the_mark() {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let mut e = real(Layout::Standard, &dir());
    e.set_user_word_marking(true);
    let mut late = 0;
    for r in rows.into_iter().take(80) {
        let Some(reading) = r.reading.filter(|r| r.iter().all(|s| !s.starts_with('_'))) else { continue };
        let shown = typed(&mut e, &r.ctx, &reading.join(" ")).preedit;
        let Some(job) = e.take_rerank_job() else { continue };
        let again = job.run();
        mark(&mut e, 2);
        let o = e.apply_rerank(again).unwrap();
        assert!(o.is_none() && e.take_rerank_job().is_none());
        late += 1;
        let o = e.key(k(Enter)).unwrap();
        assert_eq!(o.preedit, shown);
        assert_eq!(list(&e)[0].1, shown.chars().skip(shown.chars().count() - 2).collect::<String>());
        e.user_words_clear().unwrap();
    }
    assert!(late > 40, "premise: {late}");
}

/// A word the engine does not read now cannot be held in the composition: the text stays all the same.
#[test]
fn a_word_added_while_they_are_hidden_leaves_the_text() {
    let mut e = tiny(&dir());
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "心").unwrap();
    press(&mut e, &[k(Left)]);
    let o = pick(&mut e, "閱").unwrap();
    assert_eq!(o.preedit, "閱心");
    e.set_learning_read(false);
    mark(&mut e, 2);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Added), "閱心"));
    e.key(k(End)).unwrap();
    assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit, "閱心你");
}

/// An English token before the word keeps the writing it shows, though the mixed word it had it from is taken apart.
#[test]
fn an_english_token_before_the_word_keeps_its_writing() {
    let (cp, ban) = (("cp", "CP", "ㄓˊ", "ㄉㄜ˙"), ("ban", "ban", "ㄉㄧㄠˋ", "ㄏㄣˇ"));
    for ((keys, writing, reading, more), lower_first) in [(cp, false), (cp, true), (ban, false)] {
        let mut e = real(Layout::Standard, &dir());
        e.set_english(true).unwrap();
        e.set_english_lower_first(lower_first).unwrap();
        e.set_user_word_marking(true);
        for (i, c) in keys.char_indices() {
            e.key(Key::ch(c, if i == 0 { MOD_SHIFT } else { 0 })).unwrap();
        }
        let o = e.key(k(Space)).unwrap();
        assert!(!o.preedit.starts_with(writing), "premise: {} before the word", o.preedit);
        let shown = press(&mut e, &keys_of(Layout::Standard, &format!("{reading} {more}"))).preedit;
        assert!(shown.starts_with(writing), "premise: {shown}");
        mark(&mut e, 2);
        let o = e.key(k(Enter)).unwrap();
        assert_eq!((o.user_word_result, &o.preedit), (Some(MarkedWord::Added), &shown));
        e.key(k(End)).unwrap();
        assert!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit.starts_with(&shown), "{shown}");
    }
}

/// Nor does it get one from the characters that are left of a word the mark cuts.
#[test]
fn an_english_token_gets_no_writing_from_what_is_left_of_a_word() {
    let mut e = real(Layout::Standard, &dir());
    e.set_english(true).unwrap();
    e.set_user_word_marking(true);
    assert!(e.set_mixed_words("cp\tㄓˊ\tCP直\t1\n"));
    press(&mut e, &[Key::ch('c', MOD_SHIFT), Key::ch('p', 0), k(Space)]);
    let before = press(&mut e, &keys_of(Layout::Standard, "ㄓˊ")).preedit;
    assert_eq!(before, "CP直", "premise: the table has it");
    let shown = press(&mut e, &keys_of(Layout::Standard, "ㄐㄧㄝ ㄋㄧˇ")).preedit;
    assert!(shown.ends_with("直接你") && !shown.starts_with("CP"), "premise: {shown}");
    mark(&mut e, 2);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, &o.preedit), (Some(MarkedWord::Added), &shown));
    e.key(k(End)).unwrap();
    assert!(press(&mut e, &keys_of(Layout::Standard, "ㄏㄠˇ")).preedit.starts_with(&shown), "{shown}");
}

// ---- what is learned ----

/// (context, reading, word, weight) of all that was learned.
fn all_known(e: &Engine) -> Vec<(String, String, String, u64)> {
    let mut v: Vec<_> = e.learner().records().iter().map(|r| (r.context.clone(), r.reading.join(" "), r.word.clone(), r.weight.to_bits())).collect();
    v.sort();
    v
}

/// (context, word, weight) of what is known about `R`.
fn known(e: &Engine) -> Vec<(String, String, f64)> {
    let mut v: Vec<_> = e.learner().records().iter().filter(|r| r.reading.join(" ") == "ㄩㄝˋ ㄒㄧㄣ").map(|r| (r.context.clone(), r.word.clone(), r.weight)).collect();
    v.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    v
}
fn spelled(e: &mut Engine, before: &str) -> Output {
    typed(e, before, "ㄩㄝˋ ㄒㄧㄣ");
    pick(e, "心").unwrap();
    e.key(k(Left)).unwrap();
    pick(e, "閱").unwrap()
}
/// A word that is added counts as picked over what would come up there without the user's hand, now that it is in the list.
#[test]
fn adding_a_word_counts_as_a_pick_of_it() {
    // 月薪 was picked here before.
    let start = |d: &Path| {
        let mut e = tiny(d);
        e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "月心").unwrap();
        typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ");
        pick(&mut e, "月薪").unwrap();
        assert_eq!(e.key(k(Enter)).unwrap().commit, "月薪");
        e.user_word_remove("ㄩㄝˋ ㄒㄧㄣ", "月心").unwrap();
        assert_eq!(known(&e), [("我們".to_string(), "月薪".to_string(), 1.0)]);
        e
    };
    let mut e = start(&dir());
    assert_eq!(spelled(&mut e, "我們").preedit, "閱心");
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    assert_eq!(known(&e).len(), 1, "nothing before it is sent");
    assert_eq!(e.key(k(Enter)).unwrap().commit, "閱心");
    assert_eq!(known(&e), [("我們".to_string(), "月薪".to_string(), 0.5), ("我們".to_string(), "閱心".to_string(), 1.0)]);
    assert_eq!(typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ").preedit, "閱心");

    // The same when it is in the list already.
    let mut e = start(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    assert_eq!(typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ").preedit, "月薪", "premise");
    spelled(&mut e, "我們");
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
    e.key(k(Enter)).unwrap();
    assert_eq!(typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ").preedit, "閱心");

    // Nothing is learned when it comes up by itself, when the text is thrown away, and with learning off when it is sent.
    for what in ["by itself", "thrown away", "learning off"] {
        let mut e = if what == "by itself" { tiny(&dir()) } else { start(&dir()) };
        let was = known(&e);
        spelled(&mut e, "我們");
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        match what {
            "thrown away" => assert_eq!(e.key(k(Esc)).unwrap().preedit, ""),
            "learning off" => {
                e.set_learning(false);
                e.key(k(Enter)).unwrap();
            }
            _ => assert_eq!(e.key(k(Enter)).unwrap().commit, "閱心"),
        }
        assert_eq!(known(&e), was, "{what}");
        assert_eq!(list(&e), [pair("ㄩㄝˋ ㄒㄧㄣ", "閱心")], "{what}: the word is in the list");
    }
    // The word itself was picked over the same characters: that pick stays as it was made.
    let mut e = tiny(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "月薪").unwrap();
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    e.key(k(Enter)).unwrap();
    assert_eq!(known(&e), [("我們".to_string(), "月薪".to_string(), 1.0)]);
}

/// A pick of the word when it was already spelled there teaches nothing, since it changed nothing. Adding the word does.
#[test]
fn a_pick_that_taught_nothing_is_not_enough() {
    let mut e = tiny(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "月薪").unwrap();
    e.key(k(Enter)).unwrap();
    assert_eq!(spelled(&mut e, "我們").preedit, "閱心");
    pick(&mut e, "閱心").unwrap();
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
    e.key(k(Enter)).unwrap();
    assert_eq!(typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ").preedit, "閱心");
}

/// What is learned from it is what a pick of the word in the window teaches, also at the start of a sentence, where a pick is learned under more keys.
#[test]
fn an_added_word_teaches_what_a_pick_does() {
    for before in ["", "我們"] {
        // Another word is there from the start, or is typed after the pick.
        for (behind, later) in [("", ""), (" ㄊㄚ", ""), ("", "ㄊㄚ")] {
            let text = format!("ㄩㄝˋ ㄒㄧㄣ{behind}");
            let all = |mark_it: bool| {
                let mut e = tiny(&dir());
                e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
                let at = |e: &mut Engine, n: usize| drop(press(e, &[&[k(Home)][..], &vec![k(Right); n]].concat()));
                typed(&mut e, before, &text);
                at(&mut e, 2);
                pick(&mut e, "月薪").unwrap();
                e.key(k(Enter)).unwrap();
                assert!(typed(&mut e, before, &text).preedit.starts_with("月薪"), "premise");
                if mark_it {
                    at(&mut e, 2);
                    pick(&mut e, "心").unwrap();
                    at(&mut e, 1);
                    pick(&mut e, "閱").unwrap();
                    press(&mut e, &[k(Home), shift(Right), shift(Right)]);
                    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
                } else {
                    at(&mut e, 2);
                    pick(&mut e, "閱心").unwrap();
                }
                e.key(k(End)).unwrap();
                keys_of(Layout::Standard, later).into_iter().for_each(|key| drop(e.key(key).unwrap()));
                assert!(e.key(k(Enter)).unwrap().commit.starts_with("閱心"));
                known(&e)
            };
            let (marked, picked) = (all(true), all(false));
            assert_eq!(marked, picked, "{before:?} {behind:?} {later:?}");
            assert!(marked.iter().any(|r| r.1 == "閱心") && marked.iter().any(|r| r.1 == "月薪" && r.2 < 1.0), "premise: {marked:?}");
        }
    }
}

/// Another pick of the user in the text counts, the characters held beside the picks do not: with 洗歡 picked, 薪他 comes up over the edge of 閱心;
/// with nothing picked 他喜歡 would keep it away.
#[test]
fn what_comes_up_beside_another_pick_is_replaced() {
    let mut e = tiny_with("ㄩㄝˋ 月 -2.0\nㄒㄧㄣ-ㄊㄚ 薪他 -0.1\nㄒㄧˇ-ㄏㄨㄢ 洗歡 -6.0\nㄊㄚ-ㄒㄧˇ-ㄏㄨㄢ 他喜歡 -1.0\n");
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    let text = "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ ㄒㄧˇ ㄏㄨㄢ";
    assert_eq!(typed(&mut e, "", text).preedit, "閱心他喜歡", "premise: nothing picked");
    e.user_word_remove("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "", text);
    pick(&mut e, "洗歡").unwrap();
    for (at, c) in [(2, "心"), (1, "閱")] {
        press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
        pick(&mut e, c).unwrap();
    }
    let o = press(&mut e, &[k(Home), shift(Right), shift(Right)]);
    assert_eq!((o.preedit.as_str(), marked(&o).as_deref()), ("閱心他洗歡", Some("閱心")));
    e.key(k(Enter)).unwrap();
    e.key(k(Enter)).unwrap();
    assert!(known(&e).iter().any(|r| r.1 == "閱心"), "{:?}", all_known(&e));
}

/// A pick that taught nothing does not come back by itself, so what it keeps away counts as well: 他, picked as it stood, holds 薪他 apart. Punctuation
/// stays what it is.
#[test]
fn what_another_pick_keeps_away_is_replaced() {
    let mut e = tiny_with("ㄩㄝˋ 月 -2.0\nㄒㄧㄣ-ㄊㄚ 薪他 -0.1\n");
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ");
    assert_eq!(e.key(Key::ch(',', MOD_SHIFT)).unwrap().preedit, "月薪他，", "premise");
    for (at, c) in [(3, "他"), (2, "心"), (1, "閱")] {
        press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
        pick(&mut e, c).unwrap();
    }
    let o = press(&mut e, &[k(Home), shift(Right), shift(Right)]);
    assert_eq!((o.preedit.as_str(), marked(&o).as_deref()), ("閱心他，", Some("閱心")));
    e.key(k(Enter)).unwrap();
    e.key(k(Enter)).unwrap();
    assert!(known(&e).iter().any(|r| r.1 == "閱心"), "{:?}", all_known(&e));
}

/// 月薪 at `at`, spelled 閱心 there, marked and added, and all of it sent. Whether that taught anything about its reading.
fn taught(e: &mut Engine) -> bool {
    let at = e.syllables().iter().position(|s| s == "ㄩㄝˋ").unwrap();
    for (n, c) in [(2, "心"), (1, "閱")] {
        press(e, &[&[k(Home)][..], &vec![k(Right); at + n]].concat());
        pick(e, c).unwrap();
    }
    let o = press(e, &[&[k(Home)][..], &vec![k(Right); at], &[shift(Right), shift(Right)]].concat());
    assert_eq!(marked(&o).as_deref(), Some("閱心"));
    let was = known(e);
    assert!(matches!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added | MarkedWord::Already)));
    assert!(!e.key(k(Enter)).unwrap().commit.is_empty());
    known(e) != was
}

/// Typed again the text has the sounds that were typed, not those of the other picks: with ㄙ 薪思 comes up over the edge, with the ㄕ of 師 it does
/// not. Where the lexicon has no 薪思 the word comes up by itself, and nothing is learned. Whatever happens in between, the sound stays with its place.
#[test]
fn what_a_pick_read_otherwise_is_typed_again_as_it_was() {
    let end = |e: &mut Engine, reading: &str| drop(press(e, &[&[k(End)][..], &keys_of(Layout::Standard, reading)].concat()));
    type Then<'a> = (&'a str, &'a str, &'a dyn Fn(&mut Engine));
    let cases: [Then; 7] = [
        ("nothing", "", &|_| {}),
        ("picked again", "", &|e| drop(pick(e, "詩").unwrap())),
        ("picked back", "", &|e| drop(pick(e, "思").unwrap())),
        ("in a longer word", "", &|e| drop(pick(e, "心師").unwrap())),
        ("one before it", "", &|e| drop(press(e, &[&[k(Home)][..], &keys_of(Layout::Standard, "ㄋㄧˇ")].concat()))),
        ("one less before it", "ㄋㄧˇ ㄊㄚ ", &|e| drop(press(e, &[k(Home), k(Right), k(Backspace)]))),
        ("one behind it and gone", "", &|e| {
            end(e, "ㄊㄚ ㄊㄚ");
            press(e, &[k(Backspace), k(Left), k(Delete)]);
        }),
    ];
    for (what, front, then) in cases {
        for over in ["", "ㄒㄧㄣ-ㄙ 薪思 -0.1\n"] {
            let mut e = tiny_with(&format!("ㄙ 思 -3.0\nㄕ 師 -3.0\nㄕ 詩 -3.1\nㄒㄧㄣ-ㄕ 心師 -9.0\n{over}"));
            e.set_fuzzy(FUZZY_SOUND).unwrap();
            assert_eq!(typed(&mut e, "", &format!("{front}ㄩㄝˋ ㄒㄧㄣ ㄙ")).preedit.chars().last(), Some('思'), "premise");
            pick(&mut e, "師").unwrap();
            then(&mut e);
            assert!(e.syllables().iter().any(|s| s == "ㄕ") || what == "picked back", "premise: {what}");
            assert_eq!(taught(&mut e), !over.is_empty(), "{what}, over the edge: {over:?}");
        }
    }
}

/// It is the sound that was typed, not the one before the last pick, and it goes with its syllable.
#[test]
fn the_first_sound_is_the_one_that_was_typed() {
    for (what, want) in [("two picks", true), ("another syllable", false), ("another text", false)] {
        let mut e = tiny_with("ㄗㄣ 怎 -3.0\nㄓㄣ 真 -3.0\nㄓㄥ 爭 -3.0\nㄒㄧㄣ-ㄗㄣ 薪怎 -0.1\n");
        e.set_fuzzy(FUZZY_SOUND).unwrap();
        assert_eq!(typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄗㄣ").preedit, "月薪怎", "premise");
        pick(&mut e, "真").unwrap();
        pick(&mut e, "爭").unwrap();
        assert_eq!(e.syllables()[2], "ㄓㄥ", "premise");
        match what {
            "another syllable" => drop(press(&mut e, &[&[k(Backspace)][..], &keys_of(Layout::Standard, "ㄊㄚ")].concat())),
            "another text" => drop(press(&mut e, &[&[k(Esc)][..], &keys_of(Layout::Standard, "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ")].concat())),
            _ => {}
        }
        assert_eq!(taught(&mut e), want, "{what}");
    }
}

/// A syllable that was read as a number again behind it takes nothing with it either.
#[test]
fn a_sound_stays_with_its_place_when_digits_come_back() {
    let mut e = real(Layout::Standard, &dir());
    e.set_prediction(false).unwrap();
    e.set_user_word_marking(true);
    e.set_english(true).unwrap();
    e.set_english_overwrite(false).unwrap();
    e.set_digit_run_reorder(Some(5.0));
    let text = "ㄧㄡˋ ㄉㄤˋ ㄐㄧ ㄌㄜ˙";
    assert!(typed(&mut e, "", text).preedit.ends_with("機了"), "premise");
    pick(&mut e, "雞肋").unwrap();
    assert_eq!(e.syllables()[3], "ㄌㄜˋ", "premise");
    e.key(k(Home)).unwrap();
    press(&mut e, &keys_of(Layout::Standard, "ㄅㄧㄠˇ"));
    let mut read = false;
    for c in "924236".chars() {
        e.key(Key::ch(c, 0)).unwrap();
        read |= e.syllables()[1] == "ㄉㄞˋ";
    }
    let o = e.key(k(Right)).unwrap();
    assert!(read && o.preedit.starts_with("表924236又當") && e.syllables().len() == 11, "premise: {read} {} {:?}", o.preedit, e.syllables());
    for (n, c) in [(9, "蕩"), (8, "右")] {
        press(&mut e, &[&[k(Home)][..], &vec![k(Right); n]].concat());
        pick(&mut e, c).unwrap();
    }
    press(&mut e, &[&[k(Home)][..], &vec![k(Right); 7], &[shift(Right), shift(Right)]].concat());
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    assert_eq!(e.key(k(Enter)).unwrap().commit, "表924236右蕩雞肋");
}

/// A pick inside the marked word can have written another sound over the typed one. The word is stored and learned under what was typed, takes the place
/// of what that gave before, and the same keys bring it up. The sound of the pick is that of another word: what is known of it stays as it is.
#[test]
fn a_word_is_stored_under_the_typed_sounds() {
    for listed in [false, true] {
        let mut e = tiny_with("ㄙ 思 -3.0\nㄕ 師 -3.0\nㄩㄝˋ-ㄙ 月思 -5.0\nㄩㄝˋ-ㄙ 月絲 -6.0\nㄩㄝˋ-ㄕ 月詩 -9.0\n");
        e.set_fuzzy(FUZZY_SOUND).unwrap();
        if listed {
            e.user_word_add("ㄩㄝˋ ㄙ", "閱師").unwrap();
        }
        typed(&mut e, "我們", "ㄩㄝˋ ㄙ");
        pick(&mut e, "月詩").unwrap();
        e.key(k(Enter)).unwrap();
        typed(&mut e, "我們", "ㄩㄝˋ ㄙ");
        pick(&mut e, "月絲").unwrap();
        e.key(k(Enter)).unwrap();
        assert_eq!(typed(&mut e, "我們", "ㄩㄝˋ ㄙ").preedit, "月絲", "premise");
        let weights = |e: &Engine| {
            let mut v: Vec<_> = e.learner().records().iter().filter(|r| r.context == "我們").map(|r| (r.reading.join(" "), r.word.clone(), r.weight)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            v
        };
        assert_eq!(weights(&e).iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["月詩", "月絲"], "premise");
        pick(&mut e, "師").unwrap();
        press(&mut e, &[k(Home), k(Right)]);
        assert_eq!(pick(&mut e, "閱").unwrap().preedit, "閱師");
        assert_eq!(e.syllables().join(" "), "ㄩㄝˋ ㄕ", "premise");
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(if listed { MarkedWord::Already } else { MarkedWord::Added }));
        assert_eq!(list(&e), [pair("ㄩㄝˋ ㄙ", "閱師")]);
        assert_eq!(e.syllables().join(" "), "ㄩㄝˋ ㄙ");
        // Marked again it is the same word.
        press(&mut e, &[shift(Right), shift(Right)]);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
        e.key(k(Enter)).unwrap();
        let row = |r: &str, w: &str, n: f64| (r.to_string(), w.to_string(), n);
        assert_eq!(weights(&e), [row("ㄩㄝˋ ㄕ", "月詩", 1.0), row("ㄩㄝˋ ㄙ", "月絲", 0.5), row("ㄩㄝˋ ㄙ", "閱師", 1.0)]);
        assert_eq!(typed(&mut e, "我們", "ㄩㄝˋ ㄙ").preedit, "閱師");
    }
}

/// What can be done with the text after a word was added that a pick read otherwise: the typed sounds are back under it, and everything goes on from them.
#[test]
fn a_word_with_its_typed_sounds_is_a_word_like_any_other() {
    let ready = || {
        let mut e = real(Layout::Standard, &dir());
        e.set_rerank(false).unwrap();
        e.set_prediction(false).unwrap();
        e.set_user_word_marking(true);
        typed(&mut e, "", "ㄌㄠˊ ㄌㄧˇ ㄗㄞˋ ㄐㄧㄚ");
        for (at, c) in [(1, "老"), (2, "李")] {
            press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
            pick(&mut e, c).unwrap();
        }
        assert_eq!(e.syllables().join(" "), "ㄌㄠˇ ㄌㄧˇ ㄗㄞˋ ㄐㄧㄚ", "premise");
        press(&mut e, &[k(Home), shift(Right), shift(Right)]);
        let o = e.key(k(Enter)).unwrap();
        assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Added), "老李在家"));
        assert_eq!((list(&e), e.syllables().join(" ")), (vec![pair("ㄌㄠˊ ㄌㄧˇ", "老李")], "ㄌㄠˊ ㄌㄧˇ ㄗㄞˋ ㄐㄧㄚ".to_string()));
        e
    };
    let at = |e: &mut Engine, n: usize| drop(press(e, &[&[k(Home)][..], &vec![k(Right); n]].concat()));
    // Sent, and typed again.
    let mut e = ready();
    assert_eq!(e.key(k(Enter)).unwrap().commit, "老李在家");
    assert_eq!(typed(&mut e, "", "ㄌㄠˊ ㄌㄧˇ ㄗㄞˋ ㄐㄧㄚ").preedit, "老李在家");
    assert!(all_known(&e).iter().all(|r| r.1 != "ㄌㄠˇ ㄌㄧˇ"), "nothing under the other sound");
    // Picked away and back.
    let mut e = ready();
    at(&mut e, 2);
    let o = e.key(k(Space)).unwrap();
    assert_eq!(o.candidates.iter().filter(|c| *c == "老李").count(), 1);
    e.key(k(Esc)).unwrap();
    let other = o.candidates.iter().find(|c| c.chars().count() == 2 && *c != "老李").unwrap().clone();
    assert!(pick(&mut e, &other).unwrap().preedit.starts_with(&other));
    at(&mut e, 2);
    assert_eq!(pick(&mut e, "老李").unwrap().preedit, "老李在家");
    assert_eq!(e.key(k(Enter)).unwrap().commit, "老李在家");
    // Taken apart, with the setting that hears it as the third tone on and off.
    for off in [false, true] {
        for keys in [&[k(Backspace)][..], &[k(Left), k(Backspace)], &[k(Left), k(Delete)]] {
            let mut e = ready();
            if off {
                assert_eq!(e.set_tone3(false).unwrap().preedit, "老李在家");
            }
            at(&mut e, 2);
            let o = press(&mut e, keys);
            assert!(o.preedit.ends_with("在家") && o.preedit.chars().count() == 3, "{}", o.preedit);
        }
        let mut e = ready();
        if off {
            e.set_tone3(false).unwrap();
        }
        at(&mut e, 1);
        assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄏㄣˇ")).preedit.chars().count(), 5);
    }
    // Taken out with the window open on it.
    let mut e = ready();
    at(&mut e, 2);
    let mut o = e.key(k(Space)).unwrap();
    for _ in 0..o.total {
        if o.candidates[o.selected.unwrap()] == "老李" {
            break;
        }
        o = e.key(k(Right)).unwrap();
    }
    e.key(Key { kind: Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert!(list(&e).is_empty());
    let o = e.key(k(Esc)).unwrap();
    assert!(o.preedit.ends_with("在家") && !o.preedit.starts_with("老李"), "{}", o.preedit);
}

/// A sound that a pick wrote over is stored as long as it can still be typed. A setting that was turned off since can have taken it away, and then the word
/// has the sound of the pick, which can.
#[test]
fn a_typed_sound_is_stored_while_it_can_be_typed() {
    let cases: [(&str, u32, &str, &str, bool, u32, bool); 8] = [
        // (what, setting, typed, picked, the sandhi rule then, the setting then, whether the typed one is stored)
        ("raised, nothing turned off", 0, "ㄨㄛˊ", "我", true, FUZZY_SOUND, true),
        ("raised, the rule off", 0, "ㄨㄛˊ", "我", false, 0, false),
        ("light, nothing turned off", 0, "ㄕㄥ˙", "生", true, FUZZY_SOUND, true),
        ("light, the rule off", 0, "ㄕㄥ˙", "生", false, 0, false),
        ("a slip, still read", FUZZY_ONE_SYM, "ㄍㄜ", "科", true, FUZZY_ONE_SYM | FUZZY_SOUND, true),
        ("a slip, not read any more", FUZZY_ONE_SYM, "ㄍㄜ", "科", true, 0, false),
        ("a sound of the lexicon", FUZZY_SOUND, "ㄙ", "師", true, 0, true),
        ("a sound of the lexicon, both off", FUZZY_SOUND, "ㄙ", "師", false, 0, true),
    ];
    for (what, flags, typed_, picked, tone3, then, kept) in cases {
        let mut e = tiny_with("ㄨㄛˇ 我 -2.0\nㄕㄥ 生 -4.0\nㄎㄜ 科 -3.0\nㄙ 思 -3.0\nㄕ 師 -3.0\n");
        e.set_fuzzy(flags).unwrap();
        typed(&mut e, "", &format!("ㄊㄚ {typed_}"));
        assert_eq!(e.syllables()[1], typed_, "premise: {what}");
        assert_eq!(pick(&mut e, picked).unwrap().preedit, format!("他{picked}"), "premise: {what}");
        let own = e.syllables()[1].clone();
        assert_ne!(own, typed_, "premise: {what}");
        e.set_tone3(tone3).unwrap();
        e.set_fuzzy(then).unwrap();
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added), "{what}");
        assert_eq!(list(&e), [pair(&format!("ㄊㄚ {}", if kept { typed_ } else { &own }), &format!("他{picked}"))], "{what}");
        e.key(k(Enter)).unwrap();
        let stored = list(&e)[0].0.clone();
        assert_eq!(typed(&mut e, "", &stored).preedit, format!("他{picked}"), "{what}");
    }
}

/// Two words side by side, both picked, each on a sound that no setting reads any more: when one of them goes, its sound becomes one of the lexicon, and
/// the other word keeps its own.
#[test]
fn a_lost_sound_under_another_picked_word_stays() {
    let words = [("ㄊㄚ ㄕㄥ˙", "他生"), ("ㄨㄛˇ ㄇㄠ˙", "我貓")];
    for first in [true, false] {
        let mut e = tiny_with("ㄨㄛˇ 我 -2.0\nㄕㄥ 生 -4.0\nㄇㄠ 貓 -2.0\n");
        for (reading, _) in words {
            typed(&mut e, "", reading);
            mark(&mut e, 2);
            assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added), "premise");
        }
        typed(&mut e, "", "ㄊㄚ ㄕㄥ˙ ㄨㄛˇ ㄇㄠ˙");
        for (after, (_, word)) in [2, 4].into_iter().zip(words) {
            e.key(k(Home)).unwrap();
            press(&mut e, &vec![k(Right); after]);
            pick(&mut e, word).unwrap();
        }
        e.set_tone3(false).unwrap();
        assert_eq!(e.syllables().join(" "), "ㄊㄚ ㄕㄥ˙ ㄨㄛˇ ㄇㄠ˙", "premise: both are held");
        let (reading, word) = words[usize::from(!first)];
        e.user_word_remove(reading, word).unwrap();
        e.key(k(End)).unwrap(); // the next decode lets go of the word
        assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄊㄚ")).preedit, "他生我貓他");
        assert_eq!(e.syllables().join(" "), if first { "ㄊㄚ ㄕㄥ ㄨㄛˇ ㄇㄠ˙ ㄊㄚ" } else { "ㄊㄚ ㄕㄥ˙ ㄨㄛˇ ㄇㄠ ㄊㄚ" });
    }
}

/// A character that was picked for an English token has the sound of the character: a token is none, and the word is one to add.
#[test]
fn a_character_picked_for_a_token_has_its_own_sound() {
    let mut e = tiny_with("ㄇㄠ 貓 -2.0\n");
    e.set_english(true).unwrap();
    e.set_english_reversal_guard(false).unwrap();
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    press(&mut e, &[Key::ch('l', 0), Key::ch('a', 0)]);
    assert_eq!(e.key(k(Space)).unwrap().preedit, "月薪la", "premise");
    let n = e.key(k(Down)).unwrap().total;
    press(&mut e, &vec![k(Right); n as usize - 1]);
    assert_eq!(e.key(k(Enter)).unwrap().preedit, "月薪貓", "premise");
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    assert_eq!((list(&e), e.syllables()[2].as_str()), (vec![pair("ㄒㄧㄣ ㄇㄠ", "薪貓")], "ㄇㄠ"));
    assert_eq!(e.key(k(Enter)).unwrap().commit, "月薪貓");
}

/// An English word picked for a syllable is that syllable when the text is typed again, and a syllable picked for an English token is that token.
#[test]
fn a_token_and_a_syllable_are_typed_again_as_they_were() {
    let eng = |more: &str| {
        let mut e = tiny_with(more);
        e.set_english(true).unwrap();
        e.set_english_reversal_guard(false).unwrap();
        e
    };
    let keys = |e: &mut Engine, s: &str| s.chars().map(|c| e.key(if c == ' ' { k(Space) } else { Key::ch(c, 0) }).unwrap()).last().unwrap();
    // The last item of the window at the end.
    let last = |e: &mut Engine| {
        let n = e.key(k(Down)).unwrap().total;
        press(e, &vec![k(Right); n as usize - 1]);
        e.key(k(Enter)).unwrap()
    };
    for (over, want) in [("", false), ("ㄩㄝˋ 月 -2.0\nㄒㄧㄣ-ㄇㄛ 薪摸 -0.1\n", true)] {
        let mut e = eng(&format!("ㄇㄛ 摸 -2.0\n{over}"));
        typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
        assert_eq!(keys(&mut e, "ai ").preedit, "月薪摸", "premise");
        assert_eq!(last(&mut e).preedit, "月薪AI", "premise");
        assert_eq!(taught(&mut e), want, "{over:?}");
    }
    // Whatever is set meanwhile, a token is typed again as one.
    let off = |e: &mut Engine| {
        typed(e, "", "ㄩㄝˋ ㄒㄧㄣ");
        assert_eq!(keys(e, "la ").preedit, "月薪la", "premise");
        assert_eq!(last(e).preedit, "月薪貓", "premise");
        e.set_tone3(false).unwrap();
        assert!(!taught(e), "nor with a setting turned off");
    };
    off(&mut eng("ㄇㄠ 貓 -2.0\nㄒㄧㄣ-ㄇㄠ 薪貓 -0.1\n"));
    let mut e = eng("ㄇㄠ 貓 -2.0\nㄒㄧㄣ-ㄇㄠ 薪貓 -0.1\n");
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(keys(&mut e, "la ").preedit, "月薪la", "premise");
    assert_eq!(last(&mut e).preedit, "月薪貓", "premise");
    assert!(!taught(&mut e), "薪貓 does not come up in front of the token");
    e.key(k(Esc)).unwrap();
    keys(&mut e, "la ");
    last(&mut e);
    assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄩㄝˋ ㄒㄧㄣ")).preedit, "貓閱心", "premise: in the list now");
    assert!(!taught(&mut e), "nor behind it");
    // 月薪 was picked in front of that token before: it comes up there again, and not in front of 貓.
    let mut e = eng("ㄇㄠ 貓 -2.0\n");
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(keys(&mut e, "la ").preedit, "閱心la", "premise");
    e.key(k(Left)).unwrap();
    pick(&mut e, "月薪").unwrap();
    e.key(k(Enter)).unwrap();
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(keys(&mut e, "la ").preedit, "月薪la", "premise");
    last(&mut e);
    assert!(taught(&mut e));
}

/// Turning off what a sound was read through leaves the text as it is written then: the sound as typed could not be read any more.
#[test]
fn a_sound_that_cannot_be_read_any_more_is_not_typed_again() {
    let mut e = tiny_with("ㄒㄧㄣ-ㄒㄧˇ 薪喜 -0.1\n");
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄒㄧˊ ㄏㄣˇ");
    e.key(k(Left)).unwrap();
    pick(&mut e, "洗").unwrap();
    assert_eq!(e.syllables()[2], "ㄒㄧˇ", "premise");
    e.set_tone3(false).unwrap();
    assert!(taught(&mut e));
}

/// A pick over the edge of the mark goes with the text that is marked: what it holds is no reason to learn the word, which comes up by itself.
#[test]
fn a_pick_over_the_edge_does_not_stay() {
    for beside in [false, true] {
        let mut e = tiny_with("ㄒㄧㄣ-ㄊㄚ 心他 -9.0\n");
        assert_eq!(typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ ㄏㄣˇ").preedit, "月薪他很", "premise");
        if beside {
            pick(&mut e, "很").unwrap();
        }
        for (at, c) in [(3, "心他"), (1, "閱")] {
            press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
            pick(&mut e, c).unwrap();
        }
        let o = press(&mut e, &[k(Home), shift(Right), shift(Right)]);
        assert_eq!(marked(&o).as_deref(), Some("閱心"));
        assert_eq!(e.path_starts(), [0, 1, 3], "premise: over the edge");
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        assert_eq!(e.key(k(Enter)).unwrap().commit, "閱心他很");
        assert!(known(&e).is_empty(), "{beside}: {:?}", all_known(&e));
    }
}

/// Where one word comes up with the user's other picks and another without them, the first is the one that is replaced: it is what was there.
#[test]
fn what_comes_up_with_the_other_picks_is_replaced_first() {
    let mut e = tiny_with("ㄩㄝˋ-ㄒㄧㄣ-ㄊㄚ-ㄒㄧˇ-ㄏㄨㄢ 月心他喜歡 -0.1\nㄒㄧˇ-ㄏㄨㄢ 洗歡 -6.0\n");
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "月薪").unwrap();
    e.key(k(Enter)).unwrap();
    let text = "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ ㄒㄧˇ ㄏㄨㄢ";
    assert_eq!(typed(&mut e, "我們", text).preedit, "月心他喜歡", "premise: without them, though 月薪 was picked here");
    pick(&mut e, "洗歡").unwrap();
    assert!(taught(&mut e));
    assert_eq!(known(&e), [("我們".to_string(), "月薪".to_string(), 0.5), ("我們".to_string(), "閱心".to_string(), 1.0)]);
}

/// The same word twice in one text: a pick of the one is none of the other.
#[test]
fn the_same_word_elsewhere_is_another() {
    let mut e = tiny(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "他", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "月薪").unwrap();
    e.key(k(Enter)).unwrap();
    let text = "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ ㄩㄝˋ ㄒㄧㄣ";
    assert_eq!(typed(&mut e, "他", text).preedit, "月薪他月薪", "premise");
    press(&mut e, &[k(Left), k(Left), k(Left)]);
    pick(&mut e, "閱心").unwrap();
    pick(&mut e, "心").unwrap();
    e.key(k(Left)).unwrap();
    assert_eq!(pick(&mut e, "閱").unwrap().preedit, "閱心他閱心");
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
    e.key(k(Enter)).unwrap();
    assert_eq!(known(&e), [("他", "月薪", 0.5), ("", "閱心", 1.0), ("他", "閱心", 1.0), ("心他", "閱心", 1.0)].map(|(c, w, n)| (c.to_string(), w.to_string(), n)));
}

/// A word that was learned from the text and picked away before the other word was added is halved, as after a pick in the window; one that is
/// marked itself is not.
#[test]
fn a_learned_word_that_the_added_one_replaces_is_halved() {
    let weight = |e: &Engine| e.learner().records().iter().find(|r| r.context == "#" && r.word == "薪月").map(|r| r.weight);
    // Fresh, it would still come up over the word in the list; faded it does not, but it did when the word was put together.
    for (days, by_itself) in [(0, false), (14, true)] {
        for back in [false, true] {
            let mut e = tiny(&dir());
            e.set_today(Some(DAY - 3));
            typed(&mut e, "我們", "ㄒㄧㄣ ㄩㄝˋ");
            e.key(k(Left)).unwrap();
            pick(&mut e, "薪").unwrap();
            assert_eq!(e.key(k(Enter)).unwrap().commit, "薪月");
            for d in 1..4 {
                e.set_today(Some(DAY - 3 + d));
                assert_eq!(typed(&mut e, "我們", "ㄒㄧㄣ ㄩㄝˋ").preedit, "薪月");
                assert_eq!(e.key(k(Enter)).unwrap().commit, "薪月");
            }
            e.set_today(Some(DAY));
            let w0 = weight(&e).expect("premise: learned");
            assert!(w0 > 3.0, "premise: learned weight {w0} beats user_words::SCORE");
            e.set_today(Some(DAY + days));
            let left = w0 * 0.5f64.powf(days as f64 / 14.0);
            assert_eq!(typed(&mut e, "", "ㄒㄧㄣ ㄩㄝˋ").preedit, "薪月", "premise: and it comes up");
            pick(&mut e, "閱").unwrap();
            if back {
                pick(&mut e, "月").unwrap();
            }
            let o = mark(&mut e, 2);
            assert_eq!(marked(&o).as_deref(), Some(if back { "薪月" } else { "薪閱" }));
            assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
            e.key(k(Enter)).unwrap();
            let now = weight(&e).unwrap();
            assert!(if back { now >= left } else { (now - left / 2.0).abs() < 1e-9 }, "{days} {back}: {now}");
            if !back {
                assert_eq!(e.learner().records().iter().any(|r| r.word == "薪閱"), !by_itself, "{:?}", all_known(&e));
            }
        }
    }
}

/// Once, though another pick in the text displaced it as well: 薪月 was picked away by the 心 in front of the word.
#[test]
fn a_learned_word_is_halved_once() {
    let mut e = tiny(&dir());
    typed(&mut e, "我們", "ㄒㄧㄣ ㄩㄝˋ");
    e.key(k(Left)).unwrap();
    pick(&mut e, "薪").unwrap();
    assert_eq!(e.key(k(Enter)).unwrap().commit, "薪月");
    assert_eq!(typed(&mut e, "", "ㄒㄧㄣ ㄩㄝˋ ㄒㄧㄣ").preedit, "薪月心", "premise: and it comes up");
    press(&mut e, &[k(Home), k(Right)]);
    pick(&mut e, "心").unwrap();
    for (at, c) in [(3, "心"), (2, "閱")] {
        press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
        pick(&mut e, c).unwrap();
    }
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
    assert_eq!(e.key(k(Enter)).unwrap().commit, "心閱心");
    assert_eq!(e.learner().records().iter().find(|r| r.word == "薪月").map(|r| r.weight), Some(0.5));
}

/// What comes up is decoded once, and a second time only where the user's other picks may make a difference and did not. The key that adds also puts
/// the path together from what is held, which counts as one.
#[test]
fn the_text_is_not_decoded_twice_for_nothing() {
    let more = "ㄙ 思 -3.0\nㄕ 師 -3.0\n";
    for (what, want) in [("", 2), ("another pick", 3), ("another sound", 3), ("punctuation", 2)] {
        let mut e = tiny_with(more);
        e.set_fuzzy(FUZZY_SOUND).unwrap();
        typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄙ");
        match what {
            "another pick" => drop(pick(&mut e, "思").unwrap()),
            "another sound" => drop(pick(&mut e, "師").unwrap()),
            "punctuation" => drop(e.key(Key::ch(',', MOD_SHIFT)).unwrap()),
            _ => {}
        }
        for (at, c) in [(2, "心"), (1, "閱")] {
            press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
            pick(&mut e, c).unwrap();
        }
        press(&mut e, &[k(Home), shift(Right), shift(Right)]);
        let was = e.decodes();
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        assert_eq!(e.decodes() - was, want, "{what}");
    }
}

/// One that stands elsewhere in the text is not.
#[test]
fn a_learned_word_beside_the_added_one_stays_as_it_is() {
    let mut e = tiny(&dir());
    typed(&mut e, "我們", "ㄒㄧㄣ ㄩㄝˋ");
    e.key(k(Left)).unwrap();
    pick(&mut e, "薪").unwrap();
    e.key(k(Enter)).unwrap();
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    typed(&mut e, "他", "ㄩㄝˋ ㄒㄧㄣ");
    pick(&mut e, "月薪").unwrap();
    e.key(k(Enter)).unwrap();
    assert_eq!(typed(&mut e, "他", "ㄩㄝˋ ㄒㄧㄣ ㄊㄚ ㄒㄧㄣ ㄩㄝˋ").preedit, "月薪他薪月", "premise");
    for (at, c) in [(2, "心"), (1, "閱")] {
        press(&mut e, &[&[k(Home)][..], &vec![k(Right); at]].concat());
        pick(&mut e, c).unwrap();
    }
    press(&mut e, &[k(Home), shift(Right), shift(Right)]);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
    assert_eq!(e.key(k(Enter)).unwrap().commit, "閱心他薪月");
    assert!(known(&e).iter().any(|r| r.1 == "閱心"), "premise: a pick");
    assert_eq!(e.learner().records().iter().find(|r| r.word == "薪月").map(|r| r.weight), Some(1.0));
}

/// The real words and the real model. A word the lexicon lacks is put together character by character, added where it stands and sent. Typed again in
/// the same place it comes up, however often another word of that reading was picked there before. In the middle of a sentence the words behind it
/// can outweigh one pick; there it comes up wherever it does after it was picked in the window.
#[test]
fn an_added_word_comes_up_where_it_was_added() {
    let lex = core::engine::load_lexicon(&root().join("data/lexicon")).unwrap();
    let mut by: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for l in fs::read_to_string(root().join("data/lexicon/bopomola-data.txt")).unwrap().lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 2 && f[0].matches('-').count() == 1 && f[1].chars().count() == 2 && f[0].starts_with(|c| ('ㄅ'..='ㄩ').contains(&c)) {
            by.entry(f[0].replace('-', " ")).or_default().push(f[1].to_string());
        }
    }
    let all: Vec<(String, Vec<String>)> = by.into_iter().filter(|(_, w)| w.len() >= 2).collect();
    let rounds: usize = std::env::var("MARK_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(30);
    let mut seed = 7u64;
    let mut rnd = |m: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % m
    };
    let mut e = real(Layout::Standard, &dir());
    e.set_rerank(false).unwrap();
    e.set_prediction(false).unwrap();
    e.set_user_word_marking(true);
    let (mut n, mut lost, mut nor_picked) = (0, Vec::new(), 0);
    for _ in 0..rounds {
        let (reading, words) = &all[rnd(all.len())];
        let s: Vec<String> = reading.split(' ').map(String::from).collect();
        let one = |i: usize| lex.words_of(&s[i..i + 1]).into_iter().map(|(w, _)| w.to_string()).filter(|w| w.chars().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))).take(6).collect::<Vec<_>>();
        let (a, b) = (one(0), one(1));
        let word = format!("{}{}", a[rnd(a.len())], b[rnd(b.len())]);
        if word.chars().count() != 2 || lex.words_of(&s).iter().any(|(w, _)| w.to_string() == word) {
            continue;
        }
        // (how often another word was picked there before, the context, more on both sides)
        for (before_it, before, beside) in [(0, "", false), (0, "我的", false), (1, "", false), (1, "我的", false), (3, "我的", false), (1, "我的", true), (1, "", true)] {
            let d = dir();
            e.reset(ResetMode::Discard);
            e.learning_open(&d).unwrap();
            assert_eq!(e.user_words_open(&d), None);
            let text = if beside { format!("ㄨㄛˇ ㄐㄩㄝˊ ㄉㄜ˙ {reading} ㄏㄣˇ ㄏㄠˇ") } else { reading.clone() };
            let (at, len) = (if beside { 3 } else { 0 }, if beside { 7 } else { 2 });
            let end = len - at - 2;
            let place = |t: &str| t.chars().skip(at).take(2).collect::<String>();
            let first = place(&typed(&mut e, before, &text).preedit);
            let Some(other) = words.iter().find(|w| **w != first) else { continue };
            // `word` picked in the window where it stands, and sent.
            let picked = |e: &mut Engine, word: &str| {
                typed(e, before, &text);
                press(e, &[&[k(End)][..], &vec![k(Left); end]].concat());
                if pick(e, word).is_some() {
                    e.key(k(Enter)).unwrap();
                }
            };
            for _ in 0..before_it {
                picked(&mut e, other);
            }
            typed(&mut e, before, &text);
            let w: Vec<char> = word.chars().collect();
            press(&mut e, &[&[k(End)][..], &vec![k(Left); end]].concat());
            if pick(&mut e, &w[1].to_string()).is_none() {
                continue;
            }
            press(&mut e, &vec![k(Left); end + 1]);
            if pick(&mut e, &w[0].to_string()).is_none_or(|o| place(&o.preedit) != word) {
                continue;
            }
            press(&mut e, &[&vec![k(Left); end][..], &[shift(Left), shift(Left)]].concat());
            let o = e.key(k(Enter)).unwrap();
            assert_eq!((o.user_word_result, place(&o.preedit)), (Some(MarkedWord::Added), word.clone()));
            let sent = e.key(k(Enter)).unwrap().commit;
            assert_eq!(place(&sent), word);
            n += 1;
            let again = typed(&mut e, before, &text).preedit;
            if place(&again) != word && beside {
                let d = dir();
                e.learning_open(&d).unwrap();
                assert_eq!(e.user_words_open(&d), None);
                for _ in 0..before_it {
                    picked(&mut e, other);
                }
                e.user_word_add(reading, &word).unwrap();
                picked(&mut e, &word);
                if place(&typed(&mut e, before, &text).preedit) != word {
                    nor_picked += 1;
                    continue;
                }
            }
            if place(&again) != word {
                lost.push(format!("{before_it} {before} {beside} {reading} {word}: {again}, other {other}"));
            }
            let _ = fs::remove_dir_all(&d);
        }
    }
    println!("{n} words, {} did not come up again, and {nor_picked} that do not either when picked in the window", lost.len());
    assert!(lost.is_empty() && nor_picked * 100 <= n && n > rounds * 3, "{n}: {lost:#?}");
}

/// The same inside sentences where nothing was picked before. What comes up there is often a word over the edge of the marked part (唯一的 over 維依),
/// which the characters held beside the picks hide. Wherever one pick in the window brings the word up, adding it does; and where nothing else is
/// picked in the text it teaches the same, no less and no other word or reading, also when a word over the edge had been picked before.
#[test]
fn a_word_added_in_a_sentence_comes_up_as_a_picked_one_does() {
    let names = ["ㄧˋ ㄒㄧㄣ 奕欣", "ㄕˋ ㄑㄧˊ 士奇", "ㄅㄛˊ ㄧˋ 柏奕", "ㄨㄟˊ ㄧ 維依", "ㄧˋ ㄓˊ 奕職", "ㄕㄥ ㄧˋ 昇奕", "ㄧㄡˋ ㄧˊ 又怡", "ㄏㄨㄟˋ ㄧˊ 惠怡", "ㄐㄩㄣ ㄧˋ 君奕", "ㄕˊ ㄐㄧㄢˋ 石健"];
    let names = names.map(|n| n.rsplit_once(' ').unwrap());
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let rows: Vec<(String, Vec<String>)> = rows.into_iter().filter_map(|r| Some((r.ctx, r.reading?))).filter(|r| (4..=12).contains(&r.1.len()) && r.1.iter().all(|s| !s.starts_with('_'))).collect();
    // (before, text, where the word is, the word, what the user picks behind it first: nothing, what is shown, something else; how far down the window is
    // what was picked there in a text before, over the edge where there is such a word)
    type Case<'a> = (String, String, usize, &'a str, usize, Option<usize>);
    let mut cases: Vec<Case> = [
        ("ㄋㄧˇ ㄨㄟˊ ㄧ ㄉㄜ˙", 1, "維依", None),
        ("ㄓㄜˋ ㄧˋ ㄓˊ ㄕˋ", 1, "奕職", None),
        ("ㄐㄧˋ ㄧˋ ㄒㄧㄣ ㄉㄜ˙", 1, "議欣", None),
        ("ㄨㄛˇ ㄉㄥˇ ㄋㄧˇ ㄉㄜ˙ ㄒㄧㄠ ㄕˋ ㄑㄧˊ ㄒㄧˊ", 5, "士奇", Some(0)),
        ("ㄨㄛˇ ㄉㄥˇ ㄋㄧˇ ㄉㄜ˙ ㄒㄧㄠ ㄕˋ ㄑㄧˊ ㄒㄧˊ", 5, "士奇", Some(1)),
        ("ㄨㄛˇ ㄉㄥˇ ㄋㄧˇ ㄉㄜ˙ ㄒㄧㄠ ㄕˋ ㄑㄧˊ ㄒㄧˊ", 5, "士奇", Some(2)),
        ("ㄨㄛˇ ㄉㄥˇ ㄋㄧˇ ㄉㄜ˙ ㄒㄧㄠ ㄕˋ ㄑㄧˊ ㄒㄧˊ", 5, "士奇", Some(3)),
        ("ㄨㄛˇ ㄉㄥˇ ㄋㄧˇ ㄉㄜ˙ ㄒㄧㄠ ㄕˋ ㄑㄧˊ ㄒㄧˊ", 5, "士奇", Some(4)),
    ]
    .map(|(r, at, w, earlier)| (String::new(), r.to_string(), at, w, 0, earlier))
    .to_vec();
    let known = cases.len();
    let n: usize = std::env::var("MARK_SENTENCES").ok().and_then(|n| n.parse().ok()).unwrap_or(240);
    let mut g = Rng(std::env::var("MARK_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(11));
    for i in 0..n {
        let ((before, text), (reading, word)) = (&rows[g.below(rows.len())], names[g.below(names.len())]);
        let at = 1 + g.below(text.len() - 1);
        cases.push((before.clone(), format!("{} {reading} {}", text[..at].join(" "), text[at..].join(" ")), at, word, i % 3, (i % 6 == 0).then_some(i % 5)));
    }
    let mut e = real(Layout::Standard, &dir());
    e.set_rerank(false).unwrap();
    e.set_prediction(false).unwrap();
    e.set_user_word_marking(true);
    let to = |e: &mut Engine, at: usize| drop(press(e, &[&[k(Home)][..], &vec![k(Right); at]].concat()));
    let place = |t: &str, at: usize| t.chars().skip(at).take(2).collect::<String>();
    let (mut added, mut lost, mut nor_picked, mut over) = ([0; 3], Vec::new(), 0, 0);
    for (i, (before, text, at, word, behind, earlier)) in cases.iter().enumerate() {
        let (at, behind) = (*at, *behind);
        // The text with the word in it, sent by `how`, and typed again; what is learned then.
        let mut again = |how: &dyn Fn(&mut Engine) -> bool, listed: bool| {
            let d = dir();
            e.reset(ResetMode::Discard);
            e.learning_open(&d).unwrap();
            assert_eq!(e.user_words_open(&d), None);
            if let Some(down) = earlier {
                typed(&mut e, before, text);
                to(&mut e, at + 3);
                let mut o = e.key(k(Space)).unwrap();
                for _ in 0..*down {
                    o = e.key(k(Right)).unwrap();
                }
                over += usize::from(o.candidates[o.selected.unwrap()].chars().count() > 1);
                e.key(k(Enter)).unwrap();
                e.key(k(Enter)).unwrap();
            }
            let reading: Vec<&str> = text.split(' ').collect();
            if listed {
                e.user_word_add(&reading[at..at + 2].join(" "), word).unwrap();
            }
            let shown = typed(&mut e, before, text).preedit;
            if behind > 0 {
                to(&mut e, at + 3);
                let mut o = e.key(k(Space)).unwrap();
                let c = shown.chars().nth(at + 2).unwrap().to_string();
                let wanted = |o: &Output| o.candidates[o.selected.unwrap()].chars().count() == 1 && (o.candidates[o.selected.unwrap()] == c) == (behind == 1);
                for _ in 0..o.total {
                    if wanted(&o) {
                        break;
                    }
                    o = e.key(k(Right)).unwrap();
                }
                e.key(k(if wanted(&o) { Enter } else { Esc })).unwrap();
            }
            let sent = how(&mut e) && place(&e.key(k(Enter)).unwrap().commit, at) == *word;
            let again = sent.then(|| (typed(&mut e, before, text).preedit, all_known(&e)));
            let _ = fs::remove_dir_all(&d);
            again
        };
        let marked = again(&|e| {
            for (j, c) in word.chars().enumerate().collect::<Vec<_>>().into_iter().rev() {
                to(e, at + j + 1);
                if pick(e, &c.to_string()).is_none() {
                    return false;
                }
            }
            to(e, at);
            let was = press(e, &[shift(Right), shift(Right)]);
            let o = e.key(k(Enter)).unwrap();
            assert_eq!((o.user_word_result, &o.preedit), (Some(MarkedWord::Added), &was.preedit));
            true
        }, false);
        let Some((marked, taught)) = marked else { continue };
        added[behind] += 1;
        if place(&marked, at) == *word && behind > 0 {
            continue;
        }
        let picked = again(&|e| {
            to(e, at + 2);
            pick(e, word).is_some()
        }, true);
        if behind == 0 {
            // Putting the word together already picked away a word learned from the text (`#`) that a word in the list keeps from coming up at all:
            // that one is weaker by it.
            let but_new = |v: &[(String, String, String, u64)]| v.iter().map(|r| (r.0.clone(), r.1.clone(), r.2.clone(), if r.0 == "#" { 0 } else { r.3 })).collect::<Vec<_>>();
            assert_eq!(Some(but_new(&taught)), picked.as_ref().map(|p| but_new(&p.1)), "{before} {text} {word}");
        }
        if place(&marked, at) == *word {
        } else if picked.is_some_and(|(t, _)| place(&t, at) == *word) || i < known {
            lost.push(format!("{behind} {earlier:?} {before} {text} {word}: {marked}"));
        } else {
            nor_picked += 1;
        }
    }
    println!("{added:?} words in sentences, {} did not come up again, and {nor_picked} that do not either when picked in the window", lost.len());
    assert!(lost.is_empty() && added.iter().all(|&a| a * 4 > n) && over * 20 > n, "{added:?} {over}: {lost:#?}");
}

/// Syllables that no reading of the lexicon has, which only a tolerance reads: the light tone of 先生, 朋友 and 月亮, a third tone that rises before
/// another. The marked word is stored with them as they were typed, in a file that a new engine reads, and the same keys bring it up.
#[test]
fn a_word_with_a_syllable_that_the_lexicon_lacks_can_be_added() {
    let lex = core::engine::load_lexicon(&root().join("data/lexicon")).unwrap();
    let off: [fn(&mut Engine) -> Output; 2] = [|e| e.set_tone3(false).unwrap(), |e| e.set_fuzzy(0).unwrap()];
    let mut e = real(Layout::Standard, &dir());
    e.set_rerank(false).unwrap();
    e.set_prediction(false).unwrap();
    e.set_user_word_marking(true);
    for (reading, flags) in [
        ("ㄌㄧㄣˊ ㄒㄧㄢ ㄕㄥ˙", 0),
        ("ㄒㄧㄠˇ ㄆㄥˊ ㄧㄡ˙", 0),
        ("ㄌㄧㄣˊ ㄩㄝˋ ㄌㄧㄤ˙", 0),
        ("ㄗㄨㄥˊ ㄊㄨㄥˇ", 0),
        ("ㄒㄧㄠˊ ㄗㄨㄥˊ ㄊㄨㄥˇ", 0),
        ("ㄨㄛˇ ㄒㄧˇ ㄏㄨㄤˊ", FUZZY_ONE_SYM),
        ("ㄋㄧˇ ㄏㄡˊ ㄇㄚ˙", FUZZY_ONE_SYM),
    ] {
        let unknown = reading.split(' ').filter(|s| !lex.has_single(s)).count();
        assert!(unknown > 0 || flags != 0, "premise: {reading}");
        // With a file of `listed` and nothing learned.
        let fresh = |e: &mut Engine, listed: &str| {
            let d = dir();
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(core::user_store::FILE), format!("{}\n{listed}", core::user_words::HEADER)).unwrap();
            e.reset(ResetMode::Discard);
            e.set_tone3(true).unwrap();
            e.set_fuzzy(flags).unwrap();
            e.set_learning_read(true);
            e.learning_open(&d).unwrap();
            assert_eq!(e.user_words_open(&d), None);
            d
        };
        let d = fresh(&mut e, "");
        let n = reading.split(' ').count();
        typed(&mut e, "", reading);
        assert_eq!(e.syllables().join(" "), reading, "premise: all of it was taken");
        // Its first character is another one than is shown.
        press(&mut e, &[k(Home), k(Right)]);
        let mut o = e.key(k(Space)).unwrap();
        while o.candidates[o.selected.unwrap()].chars().count() != 1 || o.preedit.starts_with(&o.candidates[o.selected.unwrap()]) {
            o = e.key(k(Right)).unwrap();
        }
        e.key(k(Enter)).unwrap();
        press(&mut e, &[&[k(Home)][..], &vec![shift(Right); n]].concat());
        let o = e.key(k(Enter)).unwrap();
        let word = o.preedit.clone();
        assert_eq!((o.user_word_result, list(&e)), (Some(MarkedWord::Added), vec![pair(reading, &word)]));
        assert_eq!(e.key(k(Enter)).unwrap().commit, word);
        assert_eq!(typed(&mut e, "", reading).preedit, word);
        assert_eq!(typed(&mut e, "我們", reading).preedit, word, "where nothing was learned");
        let o = e.key(k(Space)).unwrap();
        assert_eq!((o.candidates.first(), o.candidates.iter().filter(|c| **c == word).count()), (Some(&word), 1));
        e.key(k(Esc)).unwrap();
        let _ = fs::remove_dir_all(&d);
        // The setting that reads the syllable goes: the word stays, and what is left when it goes too is still a text that can be edited and sent.
        for off in off {
            for gone in ["removed", "hidden", "cleared", "a syllable less", "one in between", "picked away"] {
                let d = fresh(&mut e, &format!("{reading}\t{word}\n"));
                assert_eq!(typed(&mut e, "", &format!("{reading} ㄗㄞˋ ㄐㄧㄚ")).preedit, format!("{word}在家"), "{gone}");
                press(&mut e, &[&[k(Home)][..], &vec![k(Right); n]].concat());
                if e.key(k(Space)).unwrap().candidates[0] != word {
                    panic!("premise");
                }
                e.key(k(Enter)).unwrap();
                assert_eq!(off(&mut e).preedit, format!("{word}在家"), "{gone}");
                let mut left = n + 2;
                match gone {
                    "removed" => e.user_word_remove(reading, &word).unwrap(),
                    "hidden" => drop(e.set_learning_read(false)),
                    "cleared" => e.user_words_clear().unwrap(),
                    "a syllable less" => {
                        press(&mut e, &[k(Home), k(Right), k(Backspace)]);
                        left -= 1;
                    }
                    "one in between" => {
                        press(&mut e, &[&[k(Home), k(Right)][..], &keys_of(Layout::Standard, "ㄏㄣˇ")].concat());
                        left += 1;
                    }
                    _ => {
                        e.key(k(Space)).unwrap();
                        press(&mut e, &[k(Right), k(Enter)]);
                    }
                }
                e.key(k(End)).unwrap();
                let o = press(&mut e, &keys_of(Layout::Standard, "ㄊㄚ"));
                assert_eq!(o.preedit.chars().count(), left + 1, "{reading}, {gone}: {}", o.preedit);
                assert!(o.preedit.ends_with("在家他"), "{reading}, {gone}: {}", o.preedit);
                for i in 0..=left {
                    press(&mut e, &[&[k(Home)][..], &vec![k(Right); i + 1], &[k(Space), k(Esc)]].concat());
                }
                assert_eq!(e.key(k(Enter)).unwrap().commit, o.preedit, "{reading}, {gone}");
                let _ = fs::remove_dir_all(&d);
            }
        }
    }
}

/// Which reading such a syllable gets, once no setting reads it and the word that held it is gone: the third tone for the second, as when the setting is
/// turned off over free syllables, else the tone with the best character, also where a slip makes a better one of it, else what a slip makes of it.
#[test]
fn a_syllable_that_nothing_reads_any_more_gets_a_reading() {
    for (flags, typed_, now, text) in [(0, "ㄨㄛˊ", "ㄨㄛˇ", "我心"), (0, "ㄕㄥ˙", "ㄕㄥˋ", "聖心"), (FUZZY_ONE_SYM, "ㄍㄜ", "ㄎㄜ", "科心")] {
        for gone in ["removed", "taken apart"] {
            let mut e = tiny_with("ㄨㄛˇ 我 -2.0\nㄨㄛˋ 握 -1.0\nㄕㄥ 生 -4.0\nㄕㄥˋ 聖 -3.0\nㄔㄥ˙ 稱 -1.0\nㄎㄜ 科 -3.0\n");
            e.set_fuzzy(flags).unwrap();
            // A light tone is taken behind another syllable only.
            assert_eq!(typed(&mut e, "", &format!("ㄊㄚ {typed_} ㄒㄧㄣ")).preedit, format!("他{text}"), "premise");
            assert_eq!(e.syllables()[1], typed_, "premise");
            assert_eq!(marked(&mark(&mut e, 2)).as_deref(), Some(text));
            assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
            e.set_tone3(false).unwrap();
            assert_eq!((e.set_fuzzy(0).unwrap().preedit, e.syllables()[1].as_str()), (format!("他{text}"), typed_), "the word holds it");
            if gone == "removed" {
                e.user_word_remove(&format!("{typed_} ㄒㄧㄣ"), text).unwrap();
                e.key(k(End)).unwrap();
            } else {
                press(&mut e, &[k(End), k(Backspace)]);
            }
            let o = press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ"));
            assert_eq!((e.syllables()[1].as_str(), o.preedit.chars().nth(1)), (now, text.chars().next()), "{typed_}, {gone}");
        }
    }
}

/// Bit 4 goes off over a word that holds a slip: the text and the sounds that were typed stay, whether the slip's own row reads it (ㄅㄧㄞ) or only the row
/// above (ㄇㄩ˙), and whether the word was added by the user or learned. When a word over the latter goes, the composition keeps a path, also with bit 5 on by then.
#[test]
fn a_word_over_a_slip_keeps_it_when_bit_4_goes_off() {
    const MORE: &str = "ㄅㄧㄢ 邊 -3.0\nㄇㄜ˙ 麼 -3.0\n";
    for (typed_, text) in [("ㄅㄧㄞ", "邊心"), ("ㄇㄩ˙", "麼心")] {
        for learned in [false, true] {
            for (from, to) in [(FUZZY_ADJACENT, 0), (FUZZY_ADJACENT | FUZZY_ONE_SYM, FUZZY_ONE_SYM)] {
                let what = format!("{typed_}, learned {learned}, {from} -> {to}");
                let d = dir();
                let reading = format!("{typed_} ㄒㄧㄣ");
                if learned {
                    fs::create_dir_all(&d).unwrap();
                    let rows = format!("{}\n#\t{}\t{text}\t5\t{DAY}\n", core::learn_store::HEADER, reading.replace(' ', "-"));
                    fs::write(d.join(LEARNING), &rows).unwrap();
                    fs::write(d.join(core::learn_store::PREV), &rows).unwrap();
                }
                let lex = Arc::new(Lexicon::parse(&format!("{LEX}{MORE}")).unwrap());
                let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), None).unwrap());
                let mut e = Engine::with_lexicon(lex, Layout::Standard);
                e.set_lm(no_model(), capped);
                e.set_prediction(false).unwrap();
                open(&mut e, &d);
                e.set_user_word_marking(true);
                e.set_fuzzy(from).unwrap();
                assert_eq!(typed(&mut e, "", &format!("ㄊㄚ {reading}")).preedit, format!("他{text}"), "{what}: premise");
                if !learned {
                    assert_eq!(marked(&mark(&mut e, 2)).as_deref(), Some(text), "{what}: premise");
                    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added), "{what}: premise");
                }
                let before = e.syllables().to_vec();
                assert_eq!(before[1], typed_, "{what}: premise");
                assert_eq!(e.set_fuzzy(to).unwrap().preedit, format!("他{text}"), "{what}: the text");
                if to == 0 {
                    assert_eq!(e.syllables(), before, "{what}: the sounds typed");
                }
                if !learned {
                    e.user_word_remove(&reading, text).unwrap();
                }
                e.key(k(End)).unwrap();
                press(&mut e, &[k(Backspace)]);
                let o = press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ"));
                assert!(o.preedit.starts_with('他') && o.preedit.ends_with('你') && o.preedit.chars().count() == 3, "{what}: the composition goes on: {}", o.preedit);
                if to == FUZZY_ONE_SYM && typed_ == "ㄇㄩ˙" {
                    assert_eq!(e.syllables()[1], "ㄇㄜ˙", "{what}: nothing reads it any more, so it is what the row above makes of it");
                }
                let _ = fs::remove_dir_all(&d);
            }
        }
    }
}

/// The lexicon has one number for every syllable that it lacks. The words of the user are told apart by the syllables themselves: in the text (with what
/// the decoder keeps from the key before), in the window, in what is learned and forgotten, in both files and in Double Pinyin, also where no syllable of
/// that sound is in the lexicon in any tone.
#[test]
fn two_syllables_that_the_lexicon_lacks_are_not_one() {
    // The light tones of 生 and 朋 are read by the rule for light tones, ㄍㄥ and ㄎㄥ as ㄏㄥ by the one for a slip.
    let more = "ㄕㄥ 生 -4.0\nㄆㄥˊ 朋 -4.0\nㄏㄥ 哼 -4.0\n";
    for (a, b, flags, keys) in [(("ㄩㄝˋ ㄕㄥ˙", "閱生"), ("ㄩㄝˋ ㄆㄥ˙", "閱朋"), 0, ("ytug", "ytpg")), (("ㄩㄝˋ ㄍㄥ", "閱更"), ("ㄩㄝˋ ㄎㄥ", "閱坑"), FUZZY_ONE_SYM, ("ytgg", "ytkg"))] {
        let d = dir();
        fs::create_dir_all(&d).unwrap();
        let words = |list: &[(&str, &str)]| list.iter().map(|(r, w)| format!("{r}\t{w}\n")).collect::<String>();
        fs::write(d.join(core::user_store::FILE), format!("{}\n{}", core::user_words::HEADER, words(&[a, b]))).unwrap();
        let line = |c: &str, (r, w): (&str, &str)| format!("{c}\t{}\t{w}\t2\t{DAY}\n", r.replace(' ', "-"));
        let rows = format!("{}\n{}{}", core::learn_store::HEADER, line("我們", a), line("我們", b));
        for f in [LEARNING, core::learn_store::PREV] {
            fs::write(d.join(f), &rows).unwrap();
        }
        let lex = Arc::new(Lexicon::parse(&format!("{LEX}{more}")).unwrap());
        assert!([a.0, b.0].iter().all(|r| !lex.has_syllable(r.split(' ').nth(1).unwrap())), "premise");
        let mut e = tiny_with(more);
        e.set_fuzzy(flags).unwrap();
        e.learning_open(&d).unwrap();
        assert_eq!(e.user_words_open(&d), None);
        assert_eq!((list(&e).len(), e.user_words_page(0, 1).unreadable), (2, 0), "both lines are read");
        for before in ["", "我們", "他"] {
            for (mine, other) in [(a, b), (b, a), (a, b)] {
                // Only the last syllable is typed anew.
                let shown = if before == "他" && mine == b { press(&mut e, &[&[k(Backspace)][..], &keys_of(Layout::Standard, mine.0.split(' ').nth(1).unwrap())].concat()) } else { typed(&mut e, before, mine.0) };
                assert_eq!(shown.preedit, mine.1, "{before}");
                let o = e.key(k(Space)).unwrap();
                assert!(o.candidates[0] == mine.1 && !o.candidates.iter().any(|c| *c == other.1), "{before} {:?}", o.candidates);
                e.key(k(Esc)).unwrap();
            }
        }
        let double = |e: &mut Engine| {
            e.set_layout(Layout::Flypy);
            let shown = [(keys.0, a), (keys.1, b)].map(|(keys, w)| {
                e.reset(ResetMode::Discard);
                let other = if w == a { b } else { a };
                // With half of the last syllable a word is listed when the lexicon has that sound in some tone; typed in full it always is.
                let lists: Vec<_> = keys.chars().map(|c| e.key(Key::ch(c, 0)).unwrap().candidates).skip(2).collect();
                assert!(lists.iter().all(|l| !l.contains(&other.1.to_string())), "{lists:?}");
                let has = lists.iter().map(|l| l.contains(&w.1.to_string())).collect::<Vec<_>>();
                assert_eq!(has[0], has[1] && flags == 0, "{keys}");
                has[1]
            });
            e.reset(ResetMode::Discard);
            e.set_layout(Layout::Standard);
            shown
        };
        assert_eq!(double(&mut e), [true, true]);
        // One goes, with what was learned about it. The other stays, and so does its record.
        assert_eq!(e.user_word_remove(a.0, a.1), Ok(()));
        for f in [LEARNING, core::learn_store::PREV, core::user_store::FILE] {
            let text = fs::read_to_string(d.join(f)).unwrap();
            assert!(!text.contains(a.1) && text.contains(b.1), "{f}");
        }
        assert_eq!(typed(&mut e, "我們", b.0).preedit, b.1);
        assert_ne!(typed(&mut e, "我們", a.0).preedit, a.1);
        assert_eq!(double(&mut e), [false, true]);
        let _ = fs::remove_dir_all(&d);
    }
}

/// A syllable that only the rule for a slip reads is in no record, as nobody says it is right. In a word of the user it is: the word is there under it, and
/// has no other way back over another one that was picked in the same place.
#[test]
fn a_word_with_such_a_syllable_is_learned_like_any_other() {
    for marked_ in [false, true] {
        let mut e = tiny_with("ㄒㄧˇ-ㄏㄨㄢ 喜歡 -1.6\n");
        e.set_fuzzy(FUZZY_ONE_SYM).unwrap();
        let sound = "ㄒㄧˇ ㄏㄨㄤ";
        typed(&mut e, "我們", sound);
        press(&mut e, &[k(Home), k(Right)]);
        assert_eq!(pick(&mut e, "洗").unwrap().preedit, "洗歡", "premise");
        assert_eq!(e.syllables().join(" "), sound, "premise");
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        e.reset(ResetMode::Discard);
        assert_eq!(typed(&mut e, "我們", sound).preedit, "洗歡");
        pick(&mut e, "喜歡").unwrap();
        e.key(k(Enter)).unwrap();
        assert_eq!(typed(&mut e, "我們", sound).preedit, "喜歡", "premise: picked away from");
        if marked_ {
            press(&mut e, &[k(Home), k(Right)]);
            pick(&mut e, "洗").unwrap();
            mark(&mut e, 2);
            assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
        } else {
            pick(&mut e, "洗歡").unwrap();
        }
        assert_eq!(e.key(k(Enter)).unwrap().commit, "洗歡");
        assert_eq!(typed(&mut e, "我們", sound).preedit, "洗歡", "marked: {marked_}");
        assert_eq!(all_known(&e).iter().filter(|r| r.1.contains("ㄏㄨㄤ")).map(|r| r.2.as_str()).collect::<Vec<_>>(), ["洗歡"], "and no other");
    }
}

/// The word is no longer in the list, or the list is not read any more, when the text is sent: nothing of that syllable is learned, as in any other text.
#[test]
fn a_word_that_is_not_read_teaches_no_such_syllable() {
    for gone in ["not read", "another folder", "neither"] {
        let mut e = tiny_with("ㄒㄧˇ-ㄏㄨㄢ 喜歡 -1.6\n");
        e.set_fuzzy(FUZZY_ONE_SYM).unwrap();
        let sound = "ㄒㄧˇ ㄏㄨㄤ";
        typed(&mut e, "我們", sound);
        press(&mut e, &[k(Home), k(Right)]);
        pick(&mut e, "洗").unwrap();
        mark(&mut e, 2);
        assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
        e.reset(ResetMode::Discard);
        typed(&mut e, "我們", sound);
        pick(&mut e, "喜歡").unwrap();
        e.key(k(Enter)).unwrap();
        typed(&mut e, "我們", sound);
        pick(&mut e, "洗歡").unwrap();
        match gone {
            "not read" => e.set_learning_read(false),
            "another folder" => assert!(e.user_words_open(&dir()).is_none()),
            _ => {}
        }
        assert_eq!(e.key(k(Enter)).unwrap().commit, "洗歡");
        let words: Vec<_> = e.learner().records().iter().map(|r| r.word.clone()).collect();
        assert_eq!(words.contains(&"洗歡".to_string()), gone == "neither", "{gone}: {words:?}");
    }
}

/// The colloquial rows have syllables of their own, which no other reading has. A word of the user under one of them stands beside the row, with the switch
/// that reads those rows on; with it off neither the row nor the syllable is there, and nothing goes wrong.
#[test]
fn a_word_beside_a_colloquial_row_with_a_syllable_of_its_own() {
    let lex = core::engine::load_lexicon(&root().join("data/lexicon")).unwrap();
    let rows: Vec<_> = lex.colloq_rows().into_iter().filter(|(k, _)| k.iter().any(|s| !lex.has_single(s))).collect();
    assert!(!rows.is_empty(), "premise");
    let mut e = real(Layout::Standard, &dir());
    e.set_rerank(false).unwrap();
    e.set_prediction(false).unwrap();
    let mut both = 0;
    for (k_, row) in rows {
        let (reading, word) = (k_.join(" "), format!("閱{}", row.chars().skip(1).collect::<String>()));
        let d = dir();
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(core::user_store::FILE), format!("{}\n{reading}\t{word}\n", core::user_words::HEADER)).unwrap();
        e.reset(ResetMode::Discard);
        e.set_tone3(true).unwrap();
        e.learning_open(&d).unwrap();
        assert_eq!(e.user_words_open(&d), None);
        typed(&mut e, "", &reading);
        if e.syllables() != k_ {
            continue; // the key does not take the syllable there
        }
        both += 1;
        let o = e.key(k(Space)).unwrap();
        assert!(o.candidates[0] == word && o.candidates.contains(&row), "{reading} {row}: {:?}", o.candidates);
        e.key(k(Esc)).unwrap();
        assert_eq!(pick(&mut e, &row).unwrap().preedit, row);
        e.key(k(Enter)).unwrap();
        assert_eq!(typed(&mut e, "", &reading).preedit, row, "picked away from");
        assert_eq!(pick(&mut e, &word).unwrap().preedit, word);
        assert_eq!(e.set_tone3(false).unwrap().preedit, word);
        e.user_word_remove(&reading, &word).unwrap();
        let o = press(&mut e, &keys_of(Layout::Standard, "ㄊㄚ"));
        assert_eq!(o.preedit.chars().count(), k_.len() + 1, "{reading}: {}", o.preedit);
        assert!(all_known(&e).iter().any(|r| r.2 == row) && !all_known(&e).iter().any(|r| r.2 == word), "{reading}");
        let _ = fs::remove_dir_all(&d);
    }
    assert!(both > 0, "premise");
}

/// `syl` as it is typed by someone who mixes up two sounds (1), raises a third tone before another (2), says the last syllable of a word lightly (3), or
/// slips by one key in the column (4). What the engine does not take is not used.
fn heard(syl: &str, how: usize, next: Option<&str>, g: &mut Rng) -> String {
    let swap = |s: &str, sets: &[&str], g: &mut Rng| -> String {
        let at = g.below(s.chars().count());
        let c = s.chars().nth(at).unwrap();
        let Some(set) = sets.iter().find(|x| x.contains(c)) else { return s.to_string() };
        let to = set.chars().nth(g.below(set.chars().count())).unwrap();
        s.chars().enumerate().map(|(i, x)| if i == at { to } else { x }).collect()
    };
    match how {
        1 => swap(syl, &["ㄓㄗ", "ㄔㄘ", "ㄕㄙ", "ㄣㄥ", "ㄢㄤ", "ㄋㄌ", "ㄈㄏ"], g),
        2 if syl.ends_with('ˇ') && next.is_some_and(|n| n.ends_with('ˇ')) => syl.replace('ˇ', "ˊ"),
        3 if next.is_none() => format!("{}˙", syl.trim_end_matches(['ˊ', 'ˇ', 'ˋ', '˙'])),
        4 => swap(syl, &["ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙ", "ㄧㄨㄩ", "ㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦ"], g),
        _ => syl.to_string(),
    }
}

/// At the start of a text a word is learned with the syllable behind it, as that stands when the text is sent. A pick of the character behind may have
/// written another sound there, and then the same keys do not bring the word up: one that was added no more than one that was picked in the window.
#[test]
fn the_next_sound_at_the_start_is_learned_as_it_was_picked() {
    for by_window in [false, true] {
        for rewritten in [false, true] {
            let mut e = tiny_with("ㄩㄝˋ-ㄒㄧㄣ 月新 -0.1\nㄨㄛˇ 我 -2.0\n");
            let own = "ㄩㄝˋ ㄒㄧㄣ";
            if by_window {
                e.user_word_add(own, "閱心").unwrap();
            }
            assert_eq!(typed(&mut e, "", &format!("{own} ㄨㄛˊ")).preedit, "月新我", "premise");
            press(&mut e, &[k(Home), k(Right)]);
            if by_window {
                e.key(k(Right)).unwrap();
                assert_eq!(pick(&mut e, "閱心").unwrap().preedit, "閱心我", "premise");
            } else {
                pick(&mut e, "閱").unwrap();
                press(&mut e, &[k(Home), k(Right), k(Right)]);
                assert_eq!(pick(&mut e, "心").unwrap().preedit, "閱心我", "premise");
                press(&mut e, &[k(Home), shift(Right), shift(Right)]);
                assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Added));
                e.key(k(End)).unwrap();
            }
            if rewritten {
                pick(&mut e, "我").unwrap();
            }
            assert_eq!(e.syllables().join(" "), format!("{own} {}", if rewritten { "ㄨㄛˇ" } else { "ㄨㄛˊ" }), "premise");
            assert_eq!(e.key(k(Enter)).unwrap().commit, "閱心我");
            let again = typed(&mut e, "", &format!("{own} ㄨㄛˊ")).preedit;
            assert_eq!(again, if rewritten { "月新我" } else { "閱心我" }, "in the window: {by_window}");
        }
    }
}

/// Words of the real lexicon one after another, typed as the lexicon has them or as they are heard; characters picked in the window, wherever that writes
/// another sound; a part of it marked and added, and sent. The list has the typed sounds, and the same keys bring the word up, wherever one pick of it in
/// the window does.
#[test]
fn the_same_keys_bring_an_added_word_up() {
    let n: usize = std::env::var("MARK_SOUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(600);
    let mut g = Rng(std::env::var("MARK_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(3));
    let mut words: Vec<Vec<String>> = Vec::new();
    for l in fs::read_to_string(root().join("data/lexicon/bopomola-data.txt")).unwrap().lines() {
        let f: Vec<&str> = l.split(' ').collect();
        if f.len() >= 3 && f[0].starts_with(|c| ('ㄅ'..='ㄩ').contains(&c)) && (1..=4).contains(&f[1].chars().count()) && f[2].parse::<f64>().is_ok_and(|p| p > -4.6) {
            words.push(f[0].split('-').map(String::from).collect());
        }
    }
    let lex = core::engine::load_lexicon(&root().join("data/lexicon")).unwrap();
    let mut e = real(Layout::Standard, &dir());
    e.set_rerank(false).unwrap();
    e.set_prediction(false).unwrap();
    e.set_user_word_marking(true);
    let to = |e: &mut Engine, at: usize| drop(press(e, &[&[k(Home)][..], &vec![k(Right); at]].concat()));
    let part = |t: &str, at: usize, n: usize| t.chars().skip(at).take(n).collect::<String>();
    // (added, stored under another sound than the composition had, lost) for each way of typing
    let (mut added, mut other, mut unknown, mut lost, mut nor_picked, mut elsewhere, mut pulled, mut start) = ([0; 5], [0; 5], [0; 5], Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for i in 0..n {
        let how = i % 5;
        let flags = [0, FUZZY_SOUND, 0, 0, if g.below(2) == 0 { FUZZY_ONE_SYM } else { FUZZY_ADJACENT }][how];
        let mut sounds: Vec<String> = Vec::new();
        for _ in 0..1 + g.below(3) {
            let w = &words[g.below(words.len())];
            for (j, s) in w.iter().enumerate() {
                let way = if g.below(3) == 0 { 0 } else { how };
                sounds.push(heard(s, way, w.get(j + 1).map(String::as_str), &mut g));
            }
        }
        let before = ["", "", "我們", "今天的"][g.below(4)];
        let text = sounds.join(" ");
        if sounds.len() < 2 {
            continue;
        }
        let fresh = |e: &mut Engine, listed: &str| {
            let d = dir();
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(core::user_store::FILE), format!("{}\n{listed}", core::user_words::HEADER)).unwrap();
            e.reset(ResetMode::Discard);
            e.learning_open(&d).unwrap();
            assert_eq!(e.user_words_open(&d), None);
            e.set_fuzzy(flags).unwrap();
            d
        };
        let d = fresh(&mut e, "");
        typed(&mut e, before, &text);
        if e.syllables() != sounds {
            let _ = fs::remove_dir_all(&d);
            continue; // not all of it was taken
        }
        // How the picks go: at which place, and how far down the window.
        let picks: Vec<(usize, usize)> = (0..g.below(4)).map(|_| (1 + g.below(sounds.len()), g.below(14))).collect();
        let picked = |e: &mut Engine, at: usize, down: usize| {
            to(e, at);
            let mut o = e.key(k(Space)).unwrap();
            for _ in 0..down % o.total.max(1) as usize {
                o = e.key(k(Right)).unwrap();
            }
            e.key(k(if o.selected.is_some() { Enter } else { Esc })).unwrap();
        };
        for &(at, down) in &picks {
            picked(&mut e, at, down);
        }
        if e.syllables().len() != sounds.len() {
            let _ = fs::remove_dir_all(&d);
            continue;
        }
        let len = (2 + g.below(3)).min(sounds.len());
        let from = g.below(sounds.len() - len + 1);
        let now = e.syllables()[from..from + len].join(" ");
        let own = sounds[from..from + len].join(" ");
        to(&mut e, from);
        let was = press(&mut e, &vec![shift(Right); len]);
        let word = marked(&was).unwrap();
        if word.chars().any(|c| core::user_words::stored_form(c).is_none()) {
            let _ = fs::remove_dir_all(&d);
            continue; // a picture or a symbol was picked
        }
        let o = e.key(k(Enter)).unwrap();
        let what = format!("{how} {flags} [{before}] {text}, picks {picks:?}, {word} at {from}, {now}");
        assert_eq!((o.user_word_result, &o.preedit, o.cursor_utf16), (Some(MarkedWord::Added), &was.preedit, was.cursor_utf16), "{what}");
        assert_eq!(list(&e), [pair(&own, &core::user_words::as_stored(&word))], "{what}");
        added[how] += 1;
        other[how] += usize::from(now != own);
        unknown[how] += usize::from(sounds[from..from + len].iter().any(|s| !lex.has_syllable(s)));
        assert_eq!(e.key(k(Enter)).unwrap().commit, was.preedit, "{what}");
        let (learned, beside) = (all_known(&e), picks.iter().any(|p| p.0 <= from || p.0 > from + len));
        let again = typed(&mut e, before, &text).preedit;
        let _ = fs::remove_dir_all(&d);
        if part(&again, from, len) == word {
            continue;
        }
        // What was learned is learned behind the text that was sent. A pick that the mark cut is not, so what it left in front can be another text now.
        if part(&again, 0, from) != part(&was.preedit, 0, from) {
            elsewhere.push(format!("{what}: {} then {again}", was.preedit));
            continue;
        }
        // The word in the list beforehand, and picked in the window after the same picks; without those in it when they wrote another sound there, and
        // without any when one over its edge did.
        let d = fresh(&mut e, &format!("{own}\t{word}\n"));
        assert_eq!(list(&e), [pair(&own, &core::user_words::as_stored(&word))], "{what}");
        for kept in 0..3 {
            typed(&mut e, before, &text);
            for &(at, down) in picks.iter().filter(|p| kept == 0 || kept == 1 && (p.0 <= from || p.0 > from + len)) {
                picked(&mut e, at, down);
            }
            if e.syllables().len() == sounds.len() && e.syllables()[from..from + len] == sounds[from..from + len] {
                break;
            }
        }
        to(&mut e, from + len);
        assert!(pick(&mut e, &word).is_some(), "{what}: {again}");
        e.key(k(Enter)).unwrap();
        let by_pick = typed(&mut e, before, &text).preedit;
        let _ = fs::remove_dir_all(&d);
        let what = format!("{what}: {again}; picked in the window: {by_pick}");
        if part(&by_pick, from, len) != word {
            nor_picked.push(what);
        } else if beside && !learned.is_empty() && !learned.iter().any(|r| r.1 == own) {
            // The word came up by itself, so nothing was to be learned; a pick beside it was, behind the text of before, and pulls that back.
            pulled.push(format!("{what}, {learned:?}"));
        } else if from == 0 && before.is_empty() && learned.iter().any(|r| r.1 == own && sounds.get(len).is_some_and(|s| r.0.starts_with("^>") && r.0 != format!("^>{s}"))) {
            start.push(format!("{what}, {learned:?}")); // `the_next_sound_at_the_start_is_learned_as_it_was_picked`
        } else {
            lost.push(format!("{what}, {learned:?}"));
        }
    }
    println!("{added:?} words, {other:?} with another sound under them, {unknown:?} with a syllable the lexicon lacks");
    println!("{} that do not come up when picked in the window either: {nor_picked:#?}", nor_picked.len());
    println!("{} behind another text than was sent: {elsewhere:#?}", elsewhere.len());
    println!("{} pulled back by a pick beside them: {pulled:#?}", pulled.len());
    println!("{} at the start, in front of a sound that a pick wrote over: {start:#?}", start.len());
    assert!(lost.is_empty(), "{} of {added:?}: {lost:#?}", lost.len());
    let few = |v: &[String]| v.len() * 50 <= added.iter().sum::<usize>();
    assert!(few(&nor_picked) && few(&elsewhere) && few(&pulled) && few(&start), "{} {} {} {}", nor_picked.len(), elsewhere.len(), pulled.len(), start.len());
    assert!(added.iter().all(|&a| a * 12 > n) && other[1] > 0 && other[2] + other[3] > 0 && unknown[3] > 0 && unknown[4] > 0, "{added:?} {other:?} {unknown:?}");
}

// ---- the list and its file ----

/// The directory of the list could not be used. Once it is put right, the word is added by marking it again.
#[test]
fn a_word_is_added_once_the_directory_is_put_right() {
    let d = dir().join("store");
    let mut e = tiny(&dir());
    fs::write(&d, b"no folder").unwrap();
    assert!(e.user_words_open(&d).is_some());
    typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ");
    mark(&mut e, 2);
    assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Unavailable));
    fs::remove_file(&d).unwrap();
    e.key(k(End)).unwrap();
    mark(&mut e, 2);
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str(), list(&e).len()), (Some(MarkedWord::Added), "月薪", 1));
}

/// 兀 is in the lexicon a second time, as U+FA0C, which looks the same. The list has the ordinary one, and the composition goes on with that: it is
/// held, sent and learned, so that it comes up again where another word was picked before. Beside the mark the other one stays.
#[test]
fn a_second_spelling_becomes_the_one_in_the_list() {
    let (sound, ordinary, other) = ("ㄨˋ ㄒㄧㄣ", "\u{5140}心", "\u{FA0C}心");
    let learned = |e: &Engine| all_known(e).into_iter().filter(|r| r.1 == sound).map(|r| (r.0, r.2, f64::from_bits(r.3))).collect::<Vec<_>>();
    let mut e = tiny_with("ㄨˋ \u{5140} -4.0\nㄨˋ \u{FA0C} -4.1\nㄨˋ-ㄒㄧㄣ 物薪 -5.0\n");
    e.user_word_add(sound, "物心").unwrap();
    typed(&mut e, "我們", sound);
    pick(&mut e, "物薪").unwrap();
    e.key(k(Enter)).unwrap();
    e.user_word_remove(sound, "物心").unwrap();
    assert_eq!(learned(&e), [("我們".to_string(), "物薪".to_string(), 1.0)], "premise");
    let spell = |e: &mut Engine, before: &str, reading: &str| {
        let n = reading.split(' ').count();
        typed(e, before, reading);
        for (at, word) in [(n, "心"), (n - 1, "\u{FA0C}"), (n - 2, "\u{FA0C}")] {
            if at > 0 {
                press(e, &[vec![k(Home)], vec![k(Right); at]].concat());
                assert!(pick(e, word).is_some(), "premise: {at}");
            }
        }
        mark(e, 2)
    };
    let o = spell(&mut e, "我們", sound);
    assert_eq!(marked(&o).as_deref(), Some(other), "premise");
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str(), o.cursor_utf16), (Some(MarkedWord::Added), ordinary, 0));
    assert_eq!(list(&e), [pair(sound, ordinary)]);
    assert_eq!(e.key(k(Enter)).unwrap().commit, ordinary);
    assert_eq!(learned(&e), [("我們".to_string(), ordinary.to_string(), 1.0), ("我們".to_string(), "物薪".to_string(), 0.5)]);
    assert_eq!(typed(&mut e, "我們", sound).preedit, ordinary);
    // It is there now in this spelling too; typing beside it does not take it apart.
    let o = spell(&mut e, "", &format!("ㄨˋ {sound}"));
    assert_eq!((o.preedit.as_str(), marked(&o).as_deref()), (&*format!("\u{FA0C}{other}"), Some(other)), "premise");
    let o = e.key(k(Enter)).unwrap();
    assert_eq!((o.user_word_result, o.preedit.as_str()), (Some(MarkedWord::Already), &*format!("\u{FA0C}{ordinary}")));
    e.key(k(End)).unwrap();
    assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit, format!("\u{FA0C}{ordinary}你"));
}

/// Another program writes the file while the text stands there. Adding reads it again: what is in it then counts, the text beside the word stays.
#[test]
fn a_file_that_was_changed_outside_is_read_before_a_word_is_added() {
    let (sound, word) = ("ㄩㄝˋ ㄒㄧㄣ", "閱心");
    let lines = |words: &[(&str, &str)]| words.iter().fold(format!("{HEADER}\n"), |s, (r, w)| format!("{s}{r}\t{w}\n"));
    let like = ("ㄒㄧˇ ㄏㄨㄢ", "洗歡");
    // 洗歡 is in the list from the start and picked: the text is 他洗歡閱心, with 閱心 marked.
    let start = |d: &Path| {
        let mut e = tiny(d);
        e.user_word_add(like.0, like.1).unwrap();
        typed(&mut e, "", &format!("ㄊㄚ {} {sound}", like.0));
        for (word, to) in [("心", 5), ("閱", 4), ("洗歡", 3)] {
            press(&mut e, &[vec![k(Home)], vec![k(Right); to]].concat());
            assert!(pick(&mut e, word).is_some(), "premise: {word}");
        }
        assert_eq!(marked(&mark(&mut e, 2)).as_deref(), Some(word), "premise");
        e
    };
    type Case<'a> = (&'a str, Option<String>, MarkedWord, Vec<(&'a str, &'a str)>);
    let cases: [Case; 5] = [
        ("another word", Some(lines(&[like, ("ㄊㄚ ㄒㄧˇ", "他喜")])), MarkedWord::Added, vec![like, ("ㄊㄚ ㄒㄧˇ", "他喜"), (sound, word)]),
        ("the word itself", Some(lines(&[like, (sound, word)])), MarkedWord::Already, vec![like, (sound, word)]),
        ("the picked word went", Some(lines(&[("ㄊㄚ ㄒㄧˇ", "他喜")])), MarkedWord::Added, vec![("ㄊㄚ ㄒㄧˇ", "他喜"), (sound, word)]),
        ("the file went", None, MarkedWord::Added, vec![(sound, word)]),
        ("a later version wrote it", Some("#shanjie-userwords v9\n".into()), MarkedWord::Unavailable, vec![like]),
    ];
    for (what, text, want, left) in cases {
        let d = dir();
        let mut e = start(&d);
        match &text {
            Some(t) => fs::write(d.join(FILE), t).unwrap(),
            None => fs::remove_file(d.join(FILE)).unwrap(),
        }
        let o = e.key(k(Enter)).unwrap();
        assert_eq!((o.user_word_result, o.preedit.as_str(), o.commit.as_str()), (Some(want), "他洗歡閱心", ""), "{what}");
        let mut there = list(&e);
        there.reverse(); // the word added last comes first
        assert_eq!(there, left.iter().map(|(r, w)| pair(r, w)).collect::<Vec<_>>(), "{what}");
        let file = if want == MarkedWord::Unavailable { text.unwrap() } else { lines(&left) };
        assert_eq!(fs::read_to_string(d.join(FILE)).unwrap(), file, "{what}");
        if want != MarkedWord::Unavailable {
            // The next decode finds the word and what stands beside it held.
            press(&mut e, &[k(End)]);
            assert_eq!(press(&mut e, &keys_of(Layout::Standard, "ㄋㄧˇ")).preedit, "他洗歡閱心你", "{what}");
            press(&mut e, &[k(Backspace)]);
        }
        assert_eq!(e.key(k(Enter)).unwrap().commit, "他洗歡閱心", "{what}");
    }
}

/// Every candidate of the open window, which goes back to its first page.
fn all_pages(e: &mut Engine, o: Output) -> Vec<String> {
    let mut all = o.candidates;
    while all.len() < o.total as usize {
        all.extend(e.page(1).unwrap().unwrap().candidates);
    }
    while e.page(-1).unwrap().unwrap().first > 0 {}
    all
}

/// The window opened right after a word was added has it once, and taking it from there changes nothing. When the text is typed again, a window that
/// opens over a prediction row has it once as well, on the first page.
#[test]
fn a_window_has_the_added_word_once() {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let rows: Vec<Vec<String>> = rows.into_iter().filter_map(|r| r.reading).filter(|r| r.len() > 4 && r.iter().all(|s| !s.starts_with('_'))).collect();
    let run = |seed: u64| {
        let mut g = Rng(seed);
        let mut e = real(Layout::Standard, &dir());
        e.set_user_word_marking(true);
        let (mut seen, mut over) = (0, 0);
        for _ in 0..60 {
            let (scheme, forward) = (g.below(3) as u32, g.below(2) == 1);
            e.set_key_scheme(scheme).unwrap();
            e.set_candidate_forward(forward).unwrap();
            let from_the_cursor = scheme == 1 || forward;
            let r = &rows[g.below(rows.len())];
            let n = 2 + g.below(3);
            let (before, text) = (["", "我們"][g.below(2)], r[..n + g.below(r.len() - n + 1)].join(" "));
            let len = typed(&mut e, before, &text).preedit.chars().count();
            // Another character than comes up, so that it is a new word.
            let at = len - 1 - g.below(n);
            press(&mut e, &[vec![k(Home)], vec![k(Right); if scheme == 1 { at } else { at + 1 }]].concat());
            e.key(k(if scheme == 1 { Down } else { Space })).unwrap();
            e.pick(1 + g.below(4)).unwrap();
            let marks = if from_the_cursor { vec![shift(Left); n] } else { [vec![k(Left); n], vec![shift(Right); n]].concat() };
            let word = marked(&press(&mut e, &[vec![k(End)], marks].concat())).unwrap();
            let o = e.key(k(Enter)).unwrap();
            if o.user_word_result != Some(MarkedWord::Added) {
                e.reset(ResetMode::Discard);
                continue;
            }
            let what = format!("seed {seed}, scheme {scheme}, {forward}: {} {word}", o.preedit);
            let shown = o.preedit;
            let o = e.key(k(Down)).unwrap();
            let all = all_pages(&mut e, o);
            let places: Vec<usize> = (0..all.len()).filter(|&i| all[i] == word).collect();
            assert_eq!(places.len(), 1, "{what} {all:?}");
            for _ in 0..places[0] / 9 {
                e.page(1).unwrap();
            }
            assert_eq!(e.pick(places[0] % 9).unwrap().unwrap().preedit, shown, "{what}");
            e.key(k(End)).unwrap();
            assert_eq!(e.key(k(Enter)).unwrap().commit, shown, "{what}");
            seen += 1;
            if !from_the_cursor && !typed(&mut e, before, &text).candidates.is_empty() {
                let o = e.key(k(Down)).unwrap();
                let first = o.candidates.contains(&word);
                let all = all_pages(&mut e, o);
                assert!(first && all.iter().filter(|w| **w == word).count() == 1, "{what}, over a row: {all:?}");
                over += 1;
            }
            e.reset(ResetMode::Discard);
        }
        (seen, over)
    };
    let done: Vec<_> = std::thread::scope(|s| [1, 2, 3, 4].map(|seed| s.spawn(move || run(seed))).into_iter().map(|t| t.join().unwrap()).collect());
    println!("{done:?}");
    let (seen, over) = done.iter().fold((0, 0), |a, d| (a.0 + d.0, a.1 + d.1));
    assert!(seen > 150 && over > 30, "premise: {done:?}");
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

// ---- the letters that pick (docs/spec/keys-and-composition.md §4.1.6) ----

/// Two engines with marking on, one of them with `asdfghjkl` that pick. The other gets the digit of the cell where the letters stand on the cells.
struct Letters {
    on: Engine,
    off: Engine,
    last: Output,
    picked: usize,
}
impl Letters {
    fn new(engine: impl Fn() -> Engine, scheme: u32) -> Letters {
        let [mut on, mut off] = [engine(), engine()];
        for e in [&mut on, &mut off] {
            e.set_user_word_marking(true);
            e.set_key_scheme(scheme).unwrap();
        }
        let last = on.set_letter_select(true).unwrap();
        Letters { on, off, last, picked: 0 }
    }
    fn key(&mut self, key: Key) -> Output {
        let cell = SELECT_LETTERS.find(key.ch).filter(|_| self.last.candidate_keys == 1 && key.kind == KeyKind::Char && key.modifiers == 0);
        self.picked += usize::from(cell.is_some());
        let digit = cell.map_or(key, |n| Key::ch((b'1' + n as u8) as char, 0));
        self.last = self.on.key(key).unwrap();
        let other = self.off.key(digit).unwrap();
        assert!(Output { candidate_keys: 0, ..self.last.clone() } == other, "{} {}: {} {}", key.kind as u32, key.ch, self.last.preedit, other.preedit);
        assert!(self.last.candidate_keys == 0 || !self.last.user_word_marking, "a window and a mark");
        self.last.clone()
    }
    fn keys(&mut self, keys: &[Key]) -> Output {
        keys.iter().map(|&key| self.key(key)).last().unwrap()
    }
}

/// Under a mark no window is open, so the nine letters are the Zhuyin keys they are elsewhere: the mark is given up and the symbol typed at the cursor.
/// In the window that is opened after a word was added they pick, and there nothing can be marked.
#[test]
fn letters_that_pick_type_under_a_mark() {
    for layout in [Layout::Standard, Layout::Eten] {
        for scheme in 0..3 {
            for (n, letter) in SELECT_LETTERS.chars().enumerate() {
                let mut t = Letters::new(|| tiny_in(layout, &dir()), scheme);
                let back = t.keys(&[&keys_of(layout, TEXT)[..], &[shift(Left); 2]].concat());
                assert_eq!((marked(&back).as_deref(), back.candidate_keys), (Some("喜歡"), 0));
                let (_, symbol) = layout.symbol_of(letter).unwrap();
                let o = t.key(Key::ch(letter, 0));
                assert_eq!((o.preedit, o.user_word_marking, o.candidate_keys), (format!("他很{symbol}喜歡"), false, 0), "{} {scheme}", layout as u32);
                t.keys(&[k(Backspace), k(End)]);
                // Key scheme 1 opens the window forward from the cursor.
                let marks = if scheme == 1 { vec![shift(Left); 2] } else { vec![k(Left), k(Left), shift(Right), shift(Right)] };
                assert_eq!(marked(&t.keys(&marks)).as_deref(), Some("喜歡"));
                assert_eq!(t.key(k(Enter)).user_word_result, Some(MarkedWord::Added));
                let o = t.key(k(Down));
                assert_eq!((o.candidate_keys, o.candidates[0].as_str()), (1, "喜歡"), "{} {scheme}", layout as u32);
                assert!(!t.key(shift(Right)).user_word_marking, "nothing is marked in the window");
                t.keys(&[k(Esc), k(Down)]);
                // What the digit does (`Letters::key`); of the first cell, take the word that is there.
                let o = t.key(Key::ch(letter, 0));
                assert!(t.picked == 1 && (n > 0 || (o.preedit == SHOWN && o.candidate_keys == 0)), "{letter}: {}", o.preedit);
            }
        }
    }
}

/// The same with real words and anything typed: letters and digits come to the same, with marks, words added by them, windows and rows in between.
#[test]
fn letters_pick_what_digits_do_with_marking_on() {
    let run = |n: usize| {
        let (layout, scheme) = ([Layout::Standard, Layout::Eten][n % 2], n as u32 / 2);
        let mut g = Rng(n as u64 + 77);
        let mut t = Letters::new(|| real(layout, &dir()), scheme);
        for e in [&mut t.on, &mut t.off] {
            e.set_english(true).unwrap();
            e.set_symbol_menu_enabled(true).unwrap();
            e.set_candidate_vertical(n % 4 > 1).unwrap();
        }
        let (mut under, mut added) = (0, 0);
        for _ in 0..500 {
            let letter = Key::ch(SELECT_LETTERS.as_bytes()[g.below(9)] as char, 0);
            match g.below(12) {
                0..=2 => t.keys(&keys_of(layout, ["ㄋㄧˇ ㄏㄠˇ", "ㄊㄧㄢ ㄑㄧˋ", "ㄍㄨㄥ ㄙ", "ㄉㄜ˙"][g.below(4)])),
                3 | 4 => t.key(letter),
                5 => t.keys(&[k([Down, Space][g.below(2)]), letter]),
                6 => t.keys(&[k(Tab), letter]),
                7..=9 => {
                    let mut o = t.keys(&vec![shift([Left, Left, Right, Home, End][g.below(5)]); 1 + g.below(3)]);
                    if o.user_word_marking {
                        match g.below(3) {
                            0 => {
                                o = t.key(k(Enter));
                                added += usize::from(o.user_word_result == Some(MarkedWord::Added));
                                o = t.keys(&[k(Down), letter]);
                            }
                            1 => {
                                o = t.key(letter);
                                assert!(!o.user_word_marking);
                                under += 1;
                            }
                            _ => {}
                        }
                    }
                    o
                }
                10 => t.key(Key::ch(['`', ',', 'g', '3'][g.below(4)], [0, MOD_SHIFT][g.below(2)])),
                _ => t.key(k([Esc, Enter, Backspace, Left, Right, Up, End][g.below(7)])),
            };
        }
        assert!(list(&t.on) == list(&t.off) && all_known(&t.on) == all_known(&t.off));
        (t.picked, under, added)
    };
    let done: Vec<_> = std::thread::scope(|s| [0, 1, 2, 3, 4, 5].map(|n| s.spawn(move || run(n))).into_iter().map(|t| t.join().unwrap()).collect());
    let (picked, under, added) = done.iter().fold((0, 0, 0), |a, d| (a.0 + d.0, a.1 + d.1, a.2 + d.2));
    println!("{picked} letters picked, {under} typed under a mark, {added} words added");
    assert!(picked > 200 && under > 60 && added > 20, "premise: {done:?}");
}

// ---- nothing else changes ----

/// Two engines get the same keys, one with marking on. Where nothing is marked every output is the same, and under a mark all but the mark. The
/// keys that act on a mark go to that engine alone: Esc, and Enter where nothing can be added, leave what was there without marking.
#[test]
fn marking_changes_nothing_but_the_marked() {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let rows: Vec<String> = rows.into_iter().filter_map(|r| r.reading).filter(|r| r.iter().all(|s| !s.starts_with('_'))).map(|r| r.join(" ")).collect();
    let steps: usize = std::env::var("MARK_STEPS").ok().and_then(|n| n.parse().ok()).unwrap_or(1_200);
    let run = |seed: u64| {
        let layout = [Layout::Standard, Layout::Eten][seed as usize % 2];
        let mut g = Rng(seed);
        // No list is open, so nothing can be added (`Unavailable`), and what a pick teaches is the same on both sides.
        let engine = |on: bool| {
            let mut e = real(layout, &dir());
            let file = dir().join("file");
            fs::write(&file, "").unwrap();
            assert!(e.user_words_open(&file.join("no")).is_some(), "premise: there is no directory under a file");
            e.set_user_word_marking(on);
            e.set_english(seed % 3 != 0).unwrap();
            e
        };
        let (mut on, mut off) = (engine(true), engine(false));
        let mut last = off.reset(ResetMode::Discard);
        let (mut under, mut acted, mut long) = (0, 0, 0);
        let mut queue: Vec<Key> = Vec::new();
        for step in 0..steps {
            if step % 400 == 0 {
                let scheme = g.below(3) as u32;
                let habits = [g.below(2), g.below(3), g.below(3), g.below(2)].map(|n| n as u32);
                for e in [&mut on, &mut off] {
                    e.set_key_scheme(scheme).unwrap();
                    e.set_shift_punct(habits[0]).unwrap();
                    e.set_backtick_key(habits[1]).unwrap();
                    e.set_shift_letter(habits[2]).unwrap();
                    e.set_english_lower_first(habits[3] == 1).unwrap();
                    e.set_letter_select(habits[0] == 1).unwrap();
                }
                last = off.reset(ResetMode::Discard);
                on.reset(ResetMode::Discard);
            }
            if queue.is_empty() {
                queue = match g.below(20) {
                    0..=4 => keys_of(layout, &rows[g.below(rows.len())]),
                    5..=11 => {
                        let mut v = vec![shift([Left, Left, Left, Right, Home, End][g.below(6)]); 1 + g.below(3)];
                        v.extend([k(Esc), k(Enter), shift(Enter), k(Backspace)].into_iter().nth(g.below(8)));
                        v
                    }
                    12 => vec![k([Left, Right, Home, End][g.below(4)]); 1 + g.below(2)],
                    13 => vec![k([Up, Down, Tab, Space][g.below(4)])],
                    14 => vec![[k(Esc), k(Enter), shift(Enter)][g.below(3)]],
                    15 => vec![k([Backspace, Delete][g.below(2)]); 1 + g.below(2)],
                    16 => vec![[Key::ch(',', MOD_SHIFT), Key::ch('/', MOD_SHIFT), Key::ch('1', MOD_SHIFT), Key::ch('`', 0)][g.below(4)]],
                    17 => vec![Key::ch(['a', 'k', 'p'][g.below(3)], MOD_SHIFT), Key::ch('o', 0), k(Space)],
                    18 => vec![Key::ch(['c', '\\', ','][g.below(3)], [MOD_COMMAND, MOD_CONTROL, MOD_OPTION][g.below(3)])],
                    _ => keys_of(layout, "ㄋㄧˇ"),
                };
                queue.reverse();
            }
            let key = queue.pop().unwrap();
            let is_marked = on.key(Key::ch('z', MOD_COMMAND)).unwrap().user_word_marking;
            off.key(Key::ch('z', MOD_COMMAND)).unwrap();
            long = long.max(last.preedit.chars().count());
            if is_marked && key.modifiers & !MOD_SHIFT == 0 && matches!(key.kind, Esc | Enter | Backspace | Delete) {
                let key = if matches!(key.kind, Backspace | Delete) { k(Esc) } else { key };
                let mut o = on.key(key).unwrap();
                assert_eq!(o.user_word_result, (key.kind == Enter).then_some(MarkedWord::Unavailable), "seed {seed} step {step}");
                (o.user_word_result, o.handled) = (None, last.handled);
                assert!(o == last, "seed {seed} step {step}: {} became {}", last.preedit, o.preedit);
                acted += 1;
                continue;
            }
            let (mut a, b) = (on.key(key).unwrap(), off.key(key).unwrap());
            last = Output { commit: String::new(), ..b.clone() };
            if a.user_word_marking {
                under += 1;
                assert!((is_marked || key.modifiers == MOD_SHIFT) && a.active_span_utf16_len > 0 && a.candidates.is_empty(), "seed {seed} step {step}");
                (a.user_word_marking, a.active_span_utf16_start, a.active_span_utf16_len) = (false, b.active_span_utf16_start, b.active_span_utf16_len);
            }
            assert!(a == b, "seed {seed} step {step}: {:?} {:?}", a.preedit, b.preedit);
            // The correction comes before the next arrow, so that none is on its way when a mark begins.
            if queue.last().is_some_and(|key| key.modifiers != MOD_SHIFT) {
                continue;
            }
            let (x, y) = (on.take_rerank_job(), off.take_rerank_job());
            assert_eq!(x.is_some(), y.is_some(), "seed {seed} step {step}");
            if let (Some(x), Some(y)) = (x, y) {
                let (x, y) = (on.apply_rerank(x.run()).unwrap(), off.apply_rerank(y.run()).unwrap());
                assert!(x == y, "seed {seed} step {step}: corrected");
                last = y.unwrap_or(last);
            }
        }
        let learned = |e: &Engine| e.learner().records().iter().map(|r| (r.context.clone(), r.reading.clone(), r.word.clone(), r.weight.to_bits())).collect::<Vec<_>>();
        assert!(learned(&on) == learned(&off), "seed {seed}: what was learned");
        (under, acted, long)
    };
    let done: Vec<_> = std::thread::scope(|s| [1, 2, 3, 4].map(|seed| s.spawn(move || run(seed))).into_iter().map(|t| t.join().unwrap()).collect());
    let (under, acted, long) = done.iter().fold((0, 0, 0), |a, d| (a.0 + d.0, a.1 + d.1, a.2.max(d.2)));
    assert!(under > steps / 6 && acted > steps / 25 && long > 61, "premise: {done:?}");
}

/// The key that makes the text 128 long sends all of it, with an added word in it and with a mark that was open: the mark goes, and the word was learned.
#[test]
fn the_key_that_fills_the_text_sends_it_with_the_word() {
    for marked_then in [false, true] {
        for behind in [false, true] {
            let mut e = tiny(&dir());
            let filler = |n: usize| vec!["ㄊㄚ"; n].join(" ");
            let n = MAX_SYLLABLES - 3;
            assert_eq!(typed(&mut e, "", &format!("ㄩㄝˋ ㄒㄧㄣ {}", filler(n))).preedit.chars().count(), MAX_SYLLABLES - 1, "premise");
            press(&mut e, &[k(Home), k(Right)]);
            pick(&mut e, "閱").unwrap();
            let was = press(&mut e, &[k(Home), shift(Right), shift(Right)]);
            let o = e.key(k(Enter)).unwrap();
            assert_eq!((o.user_word_result, &o.preedit, o.commit.as_str()), (Some(MarkedWord::Added), &was.preedit, ""), "adding sends nothing");
            let word: String = was.preedit.chars().take(2).collect();
            if behind {
                e.key(k(End)).unwrap();
            }
            if marked_then {
                assert!(mark(&mut e, 1).user_word_marking);
            }
            // The first symbol takes the mark away, as any key does; the tone or the space makes the syllable.
            let keys = keys_of(Layout::Standard, "ㄏㄣˇ");
            let (last, first) = keys.split_last().unwrap();
            assert!(!press(&mut e, first).user_word_marking);
            let o = e.key(*last).unwrap();
            assert_eq!((o.commit.chars().count(), o.preedit.as_str(), o.user_word_marking), (MAX_SYLLABLES, "", false));
            let split = marked_then && !behind; // the syllable went where the mark ended, into the word
            assert!(o.commit.contains(&word) != split && o.commit.contains('很'), "{}", o.commit);
            assert!(!e.key(shift(Left)).unwrap().user_word_marking, "nothing to mark");
            assert_eq!(typed(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ").preedit, word);
        }
    }
}

/// Another layout chosen while something is marked: the text goes with the mark, as without one, the words stay, and the new layout starts afresh.
#[test]
fn a_layout_chosen_under_a_mark_starts_afresh() {
    use Layout::{Eten, Flypy, Pinyin, Standard};
    for (from, to) in [(Standard, Eten), (Eten, Standard), (Standard, Flypy), (Eten, Pinyin), (Standard, Pinyin)] {
        let mut e = tiny(&dir());
        e.set_layout(from);
        press(&mut e, &keys_of(from, "ㄩㄝˋ ㄒㄧㄣ"));
        e.key(k(Home)).unwrap();
        e.key(k(Right)).unwrap();
        pick(&mut e, "閱").unwrap();
        press(&mut e, &[k(End), shift(Left), shift(Left)]);
        let word = e.key(k(Enter)).unwrap().preedit;
        e.key(k(Left)).unwrap();
        let o = press(&mut e, &[k(End), shift(Left)]);
        assert!(o.user_word_marking && o.preedit == word, "premise");
        let o = e.set_layout(to);
        assert_eq!((o.preedit.as_str(), o.commit.as_str(), o.user_word_marking, o.user_word_result), ("", "", false, None));
        let o = e.key(shift(Left)).unwrap();
        assert!(!o.user_word_marking && !o.handled);
        assert_eq!(list(&e), [pair("ㄩㄝˋ ㄒㄧㄣ", &word)]);
        if matches!(to, Standard | Eten) {
            assert_eq!(press(&mut e, &keys_of(to, "ㄩㄝˋ ㄒㄧㄣ")).preedit, word);
            assert_eq!(marked(&mark(&mut e, 2)).as_deref(), Some(word.as_str()));
            assert_eq!(e.key(k(Enter)).unwrap().user_word_result, Some(MarkedWord::Already));
        }
        e.reset(ResetMode::Discard);
        e.set_layout(from);
        press(&mut e, &keys_of(from, "ㄩㄝˋ ㄒㄧㄣ"));
        assert_eq!(marked(&mark(&mut e, 2)).as_deref(), Some(word.as_str()));
        // The same layout again is no switch: the mark stays.
        assert_eq!(marked(&e.set_layout(from)).as_deref(), Some(word.as_str()));
    }
}

/// Double Pinyin has no cursor in its composition and Hanyu Pinyin takes no words of the user: nothing is marked there.
#[test]
fn the_other_layouts_have_no_mark() {
    for layout in [Layout::Flypy, Layout::Pinyin] {
        let mut g = Rng(5);
        let engine = |on: bool| {
            let mut e = real(layout, &dir());
            e.set_user_word_marking(on);
            e
        };
        let (mut on, mut off) = (engine(true), engine(false));
        for step in 0..700 {
            let key = match g.below(10) {
                0..=4 => Key::ch(b"nihkmajuzwoyxds"[g.below(15)] as char, 0),
                5..=7 => shift([Left, Right, Home, End][g.below(4)]),
                8 => k([Enter, Esc, Backspace, Space, Delete, Down][g.below(6)]),
                _ => shift([Enter, Esc, Backspace, Delete][g.below(4)]),
            };
            let (a, b) = (on.key(key).unwrap(), off.key(key).unwrap());
            assert!(a == b && !a.user_word_marking && a.user_word_result.is_none(), "step {step}: {} {}", a.preedit, b.preedit);
        }
        assert!(list(&on).is_empty());
    }
}
