//! The key-habit details (docs/spec/keys-and-composition.md §4.1.5): `set_shift_punct`, `set_ctrl_punct_mode`, `set_backtick_key`, `set_shift_letter`. Each sets
//! one key of a key scheme apart from it, so an expectation is what the other key scheme does with the same keys wherever that is the rule. Output has no
//! Debug: compare with `assert!(a == b)`.
use core::digits::DigitTable;
use core::engine::*;
use core::lm::{CappedLexicon, Lm};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn lex() -> Arc<Lexicon> {
    static L: OnceLock<Arc<Lexicon>> = OnceLock::new();
    L.get_or_init(|| load_lexicon(&root().join("data/lexicon")).unwrap()).clone()
}
#[derive(Clone, Copy, Default)]
struct Habit {
    shift_punct: u32,
    ctrl: u32,
    backtick: u32,
    letter: u32,
}
const FOLLOW: Habit = Habit { shift_punct: 0, ctrl: 0, backtick: 0, letter: 0 };
fn set(e: &mut Engine, h: Habit) {
    assert!(e.set_shift_punct(h.shift_punct).unwrap().is_some());
    assert!(e.set_ctrl_punct_mode(h.ctrl).unwrap().is_some());
    assert!(e.set_backtick_key(h.backtick).unwrap().is_some());
    assert!(e.set_shift_letter(h.letter).unwrap().is_some());
}
/// English mixing on, no model; the symbol menu off, so key scheme 2's backtick is the plain one.
fn eng(layout: Layout, scheme: u32, h: Habit) -> Engine {
    let mut e = Engine::with_lexicon(lex(), layout);
    e.set_key_scheme(scheme).unwrap().unwrap();
    e.set_symbol_menu_enabled(false).unwrap();
    e.set_english(true).unwrap();
    set(&mut e, h);
    e
}
fn k(e: &mut Engine, key: Key) -> Output {
    e.key(key).unwrap()
}
fn sh(c: char) -> Key {
    Key::ch(c, MOD_SHIFT)
}
fn typ(e: &mut Engine, s: &str) {
    for c in s.chars() {
        k(e, Key::ch(c, 0));
    }
}
/// ㄋㄧˇ ㄏㄠˇ and ㄋ in the layout's keys.
fn keys(layout: Layout) -> (&'static str, &'static str) {
    if layout == Layout::Eten { ("ne3hz3", "n") } else { ("su3cl3", "s") }
}
/// 0 empty, 1 an unfinished syllable alone, 2 a composition, 3 a composition and an unfinished syllable, 4 a window open, 5 the full-width state (a composition).
const STATES: [&str; 6] = ["empty", "unfinished", "composed", "composed+unfinished", "window", "full width"];
fn reach(e: &mut Engine, layout: Layout, state: usize) {
    let (word, part) = keys(layout);
    match state {
        0 => {}
        1 => typ(e, part),
        2 => typ(e, word),
        3 => {
            typ(e, word);
            typ(e, part);
        }
        4 => {
            typ(e, word);
            assert!(k(e, Key::new(KeyKind::Down)).selected.is_some(), "premise: a window");
        }
        _ => {
            typ(e, word);
            e.set_full_width(true).unwrap();
        }
    }
}
/// What the user sees of a key: a window is compared by whether one is open (its list is the scheme's).
fn seen(o: &Output) -> (bool, String, String, u32, (u32, u32), bool) {
    (o.handled, o.commit.clone(), o.preedit.clone(), o.cursor_utf16, (o.english_run_utf16_start, o.english_run_utf16_len), o.selected.is_some())
}
/// `key` in `state`, then the same key again: the second shows what state the first left.
fn press(layout: Layout, scheme: u32, h: Habit, state: usize, key: Key) -> Vec<(bool, String, String, u32, (u32, u32), bool)> {
    let mut e = eng(layout, scheme, h);
    reach(&mut e, layout, state);
    vec![seen(&k(&mut e, key)), seen(&k(&mut e, key))]
}
const SHIFT_KEYS: &str = "`1234567890-=[]\\;',./";
/// The Shift keys Apple's table has no mark for (docs/spec/keys-and-composition.md §8.1).
const NO_MARK: &str = "2345678-";
const ZHUYIN: [(Layout, &str); 2] = [(Layout::Standard, "standard"), (Layout::Eten, "eten")];

#[test]
fn values_out_of_range_change_nothing() {
    let mut e = eng(Layout::Standard, 1, Habit { shift_punct: 1, ctrl: 2, backtick: 1, letter: 2 });
    assert!(e.set_shift_punct(2).unwrap().is_none() && e.set_ctrl_punct_mode(3).unwrap().is_none());
    assert!(e.set_backtick_key(3).unwrap().is_none() && e.set_shift_letter(3).unwrap().is_none());
    typ(&mut e, "su3");
    assert_eq!(k(&mut e, sh(',')).preedit, "你，");
    assert!(!k(&mut e, Key::ch(',', MOD_CONTROL)).handled);
    assert_eq!(k(&mut e, Key::ch('`', 0)).preedit, "你，·");
    assert_eq!(k(&mut e, sh('b')).english_run_utf16_len, 1);
}

/// `set_shift_punct(1)`: under key scheme 1 the Shift symbols are key scheme 0's; with a window open and in the full-width state they stay key scheme 1's.
#[test]
fn shift_symbols_full_width_under_scheme_1() {
    let full = Habit { shift_punct: 1, ..FOLLOW };
    for (layout, name) in ZHUYIN {
        for c in SHIFT_KEYS.chars() {
            for (state, at) in STATES.iter().enumerate() {
                let got = press(layout, 1, full, state, sh(c));
                let like = if state >= 4 || NO_MARK.contains(c) { press(layout, 1, FOLLOW, state, sh(c)) } else { press(layout, 0, FOLLOW, state, sh(c)) };
                assert!(got == like, "{name} Shift+{c} {at}: {got:?} for {like:?}");
            }
            // The plain symbol keys, and key schemes 0 and 2, do not ask it.
            for (state, at) in STATES.iter().enumerate() {
                assert!(press(layout, 1, full, state, Key::ch(c, 0)) == press(layout, 1, FOLLOW, state, Key::ch(c, 0)), "{name} {c} {at}");
                for scheme in [0, 2] {
                    assert!(press(layout, scheme, full, state, sh(c)) == press(layout, scheme, FOLLOW, state, sh(c)), "{name} scheme {scheme} Shift+{c} {at}");
                }
            }
        }
    }
    let mut e = eng(Layout::Standard, 1, full);
    assert_eq!(k(&mut e, sh('1')).preedit, "！", "an empty composition takes the mark in");
    // Partial half-width punctuation and the mark layout are key scheme 0's too.
    for (mask, layout) in [(1u32 << 0, 0), (HALF_ALL, 0), (0, 1)] {
        for c in SHIFT_KEYS.chars().filter(|c| !NO_MARK.contains(*c)) {
            let out = [(1, full), (0, FOLLOW)].map(|(scheme, h)| {
                let mut e = eng(Layout::Standard, scheme, h);
                assert!(e.set_half_punct(mask).unwrap().is_some() && e.set_punct_layout(layout).unwrap().is_some());
                typ(&mut e, "su3");
                seen(&k(&mut e, sh(c)))
            });
            assert!(out[0] == out[1], "mask {mask:x} layout {layout} Shift+{c}: {out:?}");
        }
    }
}
const HALF_ALL: u32 = 0x07FF_FFFF;

/// `set_ctrl_punct_mode(2)`: rule 1m's keys pass on under every key scheme and layout, as they do under key scheme 0 by default; `Ctrl+\` stays the scheme's.
#[test]
fn ctrl_symbols_off_under_every_scheme() {
    let off = Habit { ctrl: 2, ..FOLLOW };
    let marks = [(',', MOD_CONTROL), ('.', MOD_CONTROL), (';', MOD_CONTROL), ('\'', MOD_CONTROL), ('[', MOD_CONTROL), (']', MOD_CONTROL)];
    let shifted = ['1', '/', ';', '[', ']'].map(|c| (c, MOD_CONTROL | MOD_SHIFT));
    for (layout, name, word) in [(Layout::Standard, "standard", "su3"), (Layout::Eten, "eten", "ne3"), (Layout::Flypy, "flypy", "ni"), (Layout::Pinyin, "pinyin", "ni")] {
        for scheme in 0..3 {
            for (c, m) in marks.into_iter().chain(shifted) {
                for before in ["", word] {
                    let mut e = eng(layout, scheme, off);
                    typ(&mut e, before);
                    let was = e.set_ctrl_punct_mode(2).unwrap().unwrap().preedit;
                    let o = k(&mut e, Key::ch(c, m));
                    assert!(!o.handled && o.commit.is_empty() && o.preedit == was, "{name} scheme {scheme} mod {m} {c} after {before:?}");
                    let mut on = eng(layout, scheme, Habit { ctrl: 1, ..FOLLOW });
                    typ(&mut on, before);
                    assert!(k(&mut on, Key::ch(c, m)).handled, "{name} scheme {scheme}: 1 is on");
                }
            }
            for before in ["", word] {
                let out = [off, FOLLOW].map(|h| {
                    let mut e = eng(layout, scheme, h);
                    typ(&mut e, before);
                    seen(&k(&mut e, Key::ch('\\', MOD_CONTROL)))
                });
                assert!(out[0] == out[1], "{name} scheme {scheme} Ctrl+backslash");
            }
        }
        // The window of the leader in the two pinyin layouts asks the same.
        if matches!(layout, Layout::Flypy | Layout::Pinyin) {
            let mut e = eng(layout, 1, off);
            typ(&mut e, word);
            assert!(k(&mut e, Key::ch('`', 0)).handled);
            assert!(!k(&mut e, Key::ch(',', MOD_CONTROL)).handled, "{name}: with the leader open");
        }
    }
}

/// `set_backtick_key`: 2 gives key schemes 0 and 2 the leader of key scheme 1, 1 gives key scheme 1 the `·` of key scheme 0.
#[test]
fn the_backtick_goes_either_way() {
    let (dot, leader) = (Habit { backtick: 1, ..FOLLOW }, Habit { backtick: 2, ..FOLLOW });
    let tick = Key::ch('`', 0);
    let next: Vec<Key> = SHIFT_KEYS.chars().flat_map(|c| [Key::ch(c, 0), sh(c)])
        .chain([KeyKind::Enter, KeyKind::Esc, KeyKind::Backspace, KeyKind::Space, KeyKind::Left, KeyKind::Down, KeyKind::Tab].map(Key::new))
        .chain([Key::ch('a', 0), sh('a')])
        .collect();
    for (layout, name) in ZHUYIN {
        for state in 0..4 {
            for &key in &next {
                let after = |scheme, h| {
                    let mut e = eng(layout, scheme, h);
                    reach(&mut e, layout, state);
                    let open = seen(&k(&mut e, tick));
                    (open, seen(&k(&mut e, key)))
                };
                let want = after(1, FOLLOW);
                assert!(want.0 .2.ends_with('`'), "premise: the leader shows");
                for scheme in [0, 2] {
                    assert!(after(scheme, leader) == want, "{name} scheme {scheme} {} then {:?}", STATES[state], key.ch);
                }
                assert!(after(1, leader) == want, "{name}: 2 is what key scheme 1 follows");
            }
            for (scheme, like) in [(1, 0), (0, 0), (2, 2)] {
                assert!(press(layout, scheme, dot, state, tick) == press(layout, like, FOLLOW, state, tick), "{name} scheme {scheme} dot {}", STATES[state]);
            }
            assert!(press(layout, 1, dot, state, tick)[0].2.ends_with('·'));
        }
        // With a window open key scheme 1 eats the key whatever it is set to; the leader does not open over a window under the others either.
        for h in [dot, leader] {
            assert!(press(layout, 1, h, 4, tick) == press(layout, 1, FOLLOW, 4, tick), "{name}");
        }
        assert!(press(layout, 0, leader, 4, tick) == press(layout, 1, FOLLOW, 4, tick), "{name}");
    }
}

#[test]
fn an_open_leader_follows_the_settings() {
    let opened = |scheme, h| {
        let mut e = eng(Layout::Standard, scheme, h);
        typ(&mut e, "su3");
        assert_eq!(k(&mut e, Key::ch('`', 0)).preedit, "你`");
        e
    };
    let leader = Habit { backtick: 2, ..FOLLOW };
    // Closed by a value without one, kept by one that has it; the same for a change of key scheme.
    assert_eq!(opened(0, leader).set_backtick_key(0).unwrap().unwrap().preedit, "你");
    assert_eq!(opened(1, FOLLOW).set_backtick_key(1).unwrap().unwrap().preedit, "你");
    assert_eq!(opened(1, FOLLOW).set_backtick_key(2).unwrap().unwrap().preedit, "你`");
    assert_eq!(opened(1, FOLLOW).set_key_scheme(0).unwrap().unwrap().preedit, "你");
    let mut e = opened(1, leader);
    assert_eq!(e.set_key_scheme(0).unwrap().unwrap().preedit, "你`");
    assert_eq!(k(&mut e, Key::ch(',', 0)).preedit, "你，");
    // Option+Backspace under key scheme 0 closes the leader and deletes nothing before it.
    let mut e = opened(0, leader);
    let word_back = Key { modifiers: MOD_OPTION, ..Key::new(KeyKind::Backspace) };
    assert_eq!(k(&mut e, word_back).preedit, "你");
    assert_eq!(k(&mut e, word_back).preedit, "");
    // `Ctrl+\` with the leader open: eaten under key schemes 0 and 2, passed on under 1; the leader stays.
    for scheme in 0..3 {
        let mut e = opened(scheme, leader);
        let o = k(&mut e, Key::ch('\\', MOD_CONTROL));
        assert_eq!((o.handled, o.commit.as_str()), (scheme != 1, ""), "{scheme}");
        assert_eq!(k(&mut e, Key::ch(',', 0)).preedit, "你，", "{scheme}");
    }
    // The symbol menu comes first, and an ASCII state has no leader.
    let mut e = eng(Layout::Standard, 0, leader);
    assert!(e.set_symbol_menu(&std::fs::read(root().join("data/lexicon/chewing-symbols.dat")).unwrap()));
    e.set_symbol_menu_enabled(true).unwrap();
    assert!(k(&mut e, Key::ch('`', 0)).selected.is_some(), "the menu");
    let mut e = opened(0, leader);
    assert_eq!(e.set_ascii(true).unwrap().preedit, "你");
}

/// `set_shift_letter`: 1 gives key schemes 0 and 2 the letter unit of key scheme 1 in a composition, 2 gives key scheme 1 the English run of key scheme 0.
#[test]
fn shift_letters_go_either_way() {
    let (unit, run) = (Habit { letter: 1, ..FOLLOW }, Habit { letter: 2, ..FOLLOW });
    for c in ['b', 'z'] {
        for state in 0..4 {
            for scheme in [0, 2] {
                assert!(press(Layout::Standard, scheme, unit, state, sh(c)) == press(Layout::Standard, 1, FOLLOW, state, sh(c)), "scheme {scheme} {} Shift+{c}", STATES[state]);
            }
            assert!(press(Layout::Standard, 1, run, state, sh(c)) == press(Layout::Standard, 0, FOLLOW, state, sh(c)), "{} Shift+{c}", STATES[state]);
        }
        // Eten has no English run: 2 is what the scheme does, 1 is the unit.
        for state in 0..4 {
            for scheme in 0..3 {
                assert!(press(Layout::Eten, scheme, run, state, sh(c)) == press(Layout::Eten, scheme, FOLLOW, state, sh(c)), "eten scheme {scheme} {}", STATES[state]);
            }
        }
        assert!(press(Layout::Eten, 0, unit, 2, sh(c)) == press(Layout::Eten, 1, FOLLOW, 2, sh(c)));
        // Full-width state, and a window under key scheme 1: as with 0.
        for state in [4, 5] {
            for h in [unit, run] {
                assert!(press(Layout::Standard, 1, h, state, sh(c)) == press(Layout::Standard, 1, FOLLOW, state, sh(c)), "{}", STATES[state]);
            }
        }
        // Caps+Shift+letter stays key scheme 1's lower-case unit.
        let caps = Key::ch(c, MOD_SHIFT | MOD_CAPSLOCK);
        assert!(press(Layout::Standard, 1, run, 2, caps) == press(Layout::Standard, 1, FOLLOW, 2, caps));
    }
    // A window under key scheme 0 closes and the unit goes in, as it closes for an English run.
    let o = press(Layout::Standard, 0, unit, 4, sh('b')).remove(0);
    assert!(o.2 == "你好B" && !o.5 && o.4 == (0, 0), "{o:?}");
    // The full-width state asks for no detail, with a window open either.
    for (layout, name) in ZHUYIN {
        for scheme in [1, 2] {
            for english in [false, true] {
                for window in [false, true] {
                    for h in [unit, run] {
                        let out = [h, FOLLOW].map(|h| {
                            let mut e = eng(layout, scheme, h);
                            e.set_english(english).unwrap();
                            e.set_full_width(true).unwrap();
                            typ(&mut e, keys(layout).0);
                            if window {
                                assert!(k(&mut e, Key::new(KeyKind::Down)).selected.is_some(), "premise: a window");
                            }
                            [seen(&k(&mut e, sh('b'))), seen(&k(&mut e, sh('b')))]
                        });
                        assert!(out[0] == out[1], "{name} scheme {scheme} mixing {english} window {window} value {}: {out:?}", h.letter);
                    }
                }
            }
        }
    }
    // English mixing off: 2 is what the scheme does.
    for scheme in 0..3 {
        let out = [run, FOLLOW].map(|h| {
            let mut e = eng(Layout::Standard, scheme, h);
            e.set_english(false).unwrap();
            typ(&mut e, "su3");
            seen(&k(&mut e, sh('b')))
        });
        assert!(out[0] == out[1], "scheme {scheme}");
    }
    // With the first letter in lower case (docs/spec/english-mixed.md §4.8), which key scheme 1 has in a composition only this way.
    let mut e = eng(Layout::Standard, 1, run);
    e.set_english_lower_first(true).unwrap();
    typ(&mut e, "su3");
    k(&mut e, sh('b'));
    typ(&mut e, "ug");
    assert_eq!(k(&mut e, Key::new(KeyKind::Enter)).commit, "你bug");
}

/// The value a scheme has anyway gives its outputs, and the ASCII state asks none of them.
#[test]
fn the_schemes_own_value_and_the_ascii_state_change_nothing() {
    let all: Vec<Key> = SHIFT_KEYS.chars().flat_map(|c| [Key::ch(c, 0), sh(c), Key::ch(c, MOD_CONTROL), Key::ch(c, MOD_CONTROL | MOD_SHIFT)]).chain([sh('b'), Key::ch('b', 0)]).collect();
    let own = [Habit { ctrl: 0, backtick: 1, letter: 2, ..FOLLOW }, Habit { ctrl: 1, backtick: 2, letter: 1, ..FOLLOW }, Habit { ctrl: 0, backtick: 1, letter: 2, ..FOLLOW }];
    for (layout, name) in ZHUYIN {
        for scheme in 0..3 {
            for (state, at) in STATES.iter().enumerate() {
                for &key in &all {
                    assert!(press(layout, scheme, own[scheme as usize], state, key) == press(layout, scheme, FOLLOW, state, key), "{name} scheme {scheme} {at} {:?} mod {}", key.ch, key.modifiers);
                }
            }
            for h in [Habit { shift_punct: 1, ctrl: 0, backtick: 1, letter: 1 }, Habit { shift_punct: 1, ctrl: 0, backtick: 2, letter: 2 }] {
                for &key in &all {
                    let out = [h, FOLLOW].map(|h| {
                        let mut e = eng(layout, scheme, h);
                        typ(&mut e, keys(layout).0);
                        e.set_ascii(true).unwrap();
                        [seen(&k(&mut e, key)), seen(&k(&mut e, key))]
                    });
                    assert!(out[0] == out[1], "{name} scheme {scheme} ASCII {:?} mod {}", key.ch, key.modifiers);
                }
            }
        }
    }
}

/// Double Pinyin and Hanyu Pinyin have their own rules for these keys: only the Ctrl keys ask.
#[test]
fn the_two_pinyin_layouts_ignore_the_other_three() {
    let all: Vec<Key> = SHIFT_KEYS.chars().flat_map(|c| [Key::ch(c, 0), sh(c)]).chain([sh('b'), Key::new(KeyKind::Enter)]).collect();
    for (layout, name) in [(Layout::Flypy, "flypy"), (Layout::Pinyin, "pinyin")] {
        for scheme in 0..3 {
            for h in [Habit { shift_punct: 1, ctrl: 0, backtick: 1, letter: 1 }, Habit { shift_punct: 1, ctrl: 0, backtick: 2, letter: 2 }] {
                for before in ["", "ni", "nihao"] {
                    for &key in &all {
                        let out = [h, FOLLOW].map(|h| {
                            let mut e = eng(layout, scheme, h);
                            typ(&mut e, before);
                            [k(&mut e, key), k(&mut e, key)]
                        });
                        assert!(out[0] == out[1], "{name} scheme {scheme} {before:?} {:?}", key.ch);
                    }
                }
            }
        }
    }
}

/// An open run of digit keys that shows an unfinished syllable (docs/spec/english-mixed.md §7.4): the key that ends it acts as it does behind the same syllable
/// typed with no digit layer.
#[test]
fn an_open_digit_run_ends_by_the_detail() {
    static T: OnceLock<(Arc<Lm>, Arc<CappedLexicon>, Arc<DigitTable>)> = OnceLock::new();
    let (lm, capped, table) = T.get_or_init(|| {
        let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).expect("data/lm/bigram.sjlm");
        let overlay = std::fs::read_to_string(root().join("data/lexicon/overlay-add.tsv")).unwrap();
        let capped = CappedLexicon::new(lex(), &overlay, &lm, None).unwrap();
        let digits = std::fs::read_to_string(root().join("data/lexicon/digits.tsv")).unwrap();
        (Arc::new(lm), Arc::new(capped), Arc::new(DigitTable::parse(&digits).unwrap()))
    });
    let menu = std::fs::read(root().join("data/lexicon/chewing-symbols.dat")).unwrap();
    let after = |digits: bool, scheme: u32, h: Habit, key: Key, menu_on: bool| {
        let mut e = eng(Layout::Standard, scheme, h);
        assert!(e.set_symbol_menu(&menu));
        e.set_symbol_menu_enabled(menu_on).unwrap();
        e.set_lm(lm.clone(), capped.clone());
        e.set_prediction(false).unwrap();
        if digits {
            e.set_digit_table(Some(table.clone()));
        }
        typ(&mut e, "su3cl3");
        let o = k(&mut e, Key::ch('1', 0));
        assert!(o.preedit == "你好ㄅ" && digits == e.digits_typed().is_some_and(|d| !d.is_empty()), "premise: the key shows as Zhuyin, {digits}: {}", o.preedit);
        seen(&k(&mut e, key))
    };
    // (scheme, detail, key, the unfinished syllable ends as the screen shows it)
    let cases = [
        (0, Habit { backtick: 2, ..FOLLOW }, Key::ch('`', 0), true),
        (2, Habit { backtick: 2, ..FOLLOW }, Key::ch('`', 0), true),
        (1, FOLLOW, Key::ch('`', 0), true),
        (1, Habit { backtick: 1, ..FOLLOW }, Key::ch('`', 0), false),
        (0, FOLLOW, Key::ch('`', 0), false),
        (1, FOLLOW, sh(','), true),
        (1, Habit { shift_punct: 1, ..FOLLOW }, sh(','), false),
        (1, Habit { shift_punct: 1, ..FOLLOW }, sh('2'), true),
        (0, Habit { shift_punct: 1, ..FOLLOW }, sh(','), false),
        (1, FOLLOW, sh('b'), true),
        (1, Habit { letter: 2, ..FOLLOW }, sh('b'), false),
        (0, Habit { letter: 1, ..FOLLOW }, sh('b'), true),
        (0, FOLLOW, sh('b'), false),
        (1, Habit { letter: 2, ..FOLLOW }, Key::ch('b', MOD_SHIFT | MOD_CAPSLOCK), true),
        (1, Habit { ctrl: 0, ..FOLLOW }, Key::ch('[', 0), true),
    ];
    for (i, (scheme, h, key, by_screen)) in cases.into_iter().enumerate() {
        let got = after(true, scheme, h, key, false);
        if by_screen {
            assert!(got == after(false, scheme, h, key, false), "case {i}: {got:?}");
            assert!(!got.2.contains('1'), "case {i}: {got:?}");
        } else {
            assert!(got.2.starts_with("你好1"), "case {i}: the key was a digit: {got:?}");
        }
    }
    // The symbol menu takes the backtick before the detail: key scheme 1 ends the run as the screen shows it, the others as digits, whatever the detail is.
    for backtick in 0..3 {
        let h = Habit { backtick, ..FOLLOW };
        let got = after(true, 1, h, Key::ch('`', 0), true);
        assert!(got == after(false, 1, h, Key::ch('`', 0), true) && got.2 == "你好ㄅ", "menu, backtick {backtick}: {got:?}");
        for scheme in [0, 2] {
            let got = after(true, scheme, h, Key::ch('`', 0), true);
            assert!(got.2 == "你好1" && got.5, "menu, scheme {scheme}, backtick {backtick}: {got:?}");
        }
    }
}
