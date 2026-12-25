//! docs/spec/english-mixed.md §18: the unfinished syllable is shown as its keys while they are plainly English, and the key that ends it makes
//! English of it; §16.1: keys out of column order alone do not make a rare word of letters and digits. On the shipping lexicon, model and table.

use core::engine::{Engine, Key, KeyKind, Layout, Output, ResetMode, MOD_CONTROL, MOD_SHIFT};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}
/// The App's engine: the switches as a new user has them.
fn app(scheme: u32) -> Engine {
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    e.set_english_overwrite(false).unwrap();
    e.set_key_scheme(scheme).unwrap();
    assert!(e.auto_table_loaded(), "premise: the table ships");
    e
}
fn key_of(tok: &str) -> Key {
    match tok {
        "_" => Key::new(KeyKind::Space),
        "Esc" => Key::new(KeyKind::Esc),
        "BS" => Key::new(KeyKind::Backspace),
        "Left" => Key::new(KeyKind::Left),
        "Down" => Key::new(KeyKind::Down),
        "Enter" => Key::new(KeyKind::Enter),
        "ShiftEnter" => Key { modifiers: MOD_SHIFT, ..Key::new(KeyKind::Enter) },
        "!" => Key::ch('1', MOD_SHIFT),
        t => Key::ch(t.chars().next().unwrap(), 0),
    }
}
fn run(e: &mut Engine, script: &str) -> Output {
    script.split_whitespace().map(|t| e.key(key_of(t)).unwrap()).last().expect("a script")
}
/// The keys of `word` one by one: what is shown after each.
fn shown(e: &mut Engine, word: &str) -> Vec<String> {
    word.chars().map(|c| e.key(Key::ch(c, 0)).unwrap().preedit).collect()
}

/// Once a word is shown as English it stays so to its end, whatever the columns hold, and up to there the Zhuyin is shown.
#[test]
fn a_word_turns_to_english_while_it_is_typed_and_stays() {
    for word in ["stop", "github", "hello", "google", "facebook", "windows", "iphone", "wifi", "step", "test", "apple", "good"] {
        for left in ["", "我的", "用"] {
            let mut e = app(1);
            e.set_left_context(left);
            let s = shown(&mut e, word);
            let from = s.iter().position(|p| p.is_ascii()).unwrap_or_else(|| panic!("{word} after {left:?} is never shown: {s:?}"));
            assert!((2..=3).contains(&from), "{word} after {left:?}: {s:?}");
            for (i, p) in s.iter().enumerate() {
                assert_eq!(p.is_ascii(), i >= from, "{word} after {left:?}: {s:?}");
                assert!(i < from || p == &word[..=i], "{word}: {p}");
            }
            assert!(e.syllables().is_empty() && !e.pending_units().is_empty(), "{word}: the Zhuyin is still there");
        }
    }
}

/// Words the table does not have, and a key too many in one it has: three replaced keys are enough, so the Zhuyin does not come back.
#[test]
fn a_word_the_table_lacks_stays_english() {
    for scheme in 0..2 {
        let mut e = app(scheme);
        for word in ["claudecode", "tokenbar", "bopomola", "githubb", "shanjie", "xqzkwv"] {
            e.reset(ResetMode::Discard);
            let s = shown(&mut e, word);
            let from = s.iter().position(|p| p.is_ascii()).unwrap_or(s.len());
            assert!(from <= 5 && s[from..].iter().all(|p| p.is_ascii()), "scheme {scheme} {word}: {s:?}");
            let o = run(&mut e, "Enter");
            assert!(o.commit == word && o.preedit.is_empty(), "scheme {scheme} {word}: {:?}", o.commit);
        }
    }
}

/// A letter struck too often in a word: the Zhuyin may come back for a key, the word is English at the end.
#[test]
fn a_word_with_a_letter_too_many_ends_as_english() {
    let mut e = app(0);
    for word in ["helllo", "stoppp", "gooogle"] {
        e.reset(ResetMode::Discard);
        assert_eq!(shown(&mut e, word).pop().unwrap(), word);
        assert_eq!(run(&mut e, "Enter").commit, word);
    }
}

/// A key held down replaces itself: no English, however long.
#[test]
fn a_held_key_is_no_english() {
    let mut e = app(1);
    for (keys, syl) in [("u u u u _", "ㄧ"), ("g g g g g g g g _", "ㄕ"), ("t j j j j _", "ㄔㄨ"), ("s s s s s u 3", "ㄋㄧˇ")] {
        e.reset(ResetMode::Discard);
        run(&mut e, keys);
        assert_eq!(e.syllables(), [syl], "{keys}");
    }
}

/// What is shown as English is what every closing key sends or keeps, under the three key schemes.
#[test]
fn every_closing_key_makes_the_english_that_is_shown() {
    for scheme in 0..3 {
        for (word, writing) in [("stop", "stop"), ("github", "GitHub"), ("hello", "hello")] {
            let typed = || {
                let mut e = app(scheme);
                shown(&mut e, word);
                e
            };
            for end in ["Enter", "ShiftEnter"] {
                let o = run(&mut typed(), end);
                assert!(o.commit == writing && o.preedit.is_empty(), "scheme {scheme} {word} {end}: {:?} {:?}", o.commit, o.preedit);
            }
            let mut e = typed();
            let o = run(&mut e, "_");
            assert!(o.preedit == writing && o.commit.is_empty() && e.syllables() == [format!("_punct_{word}")], "scheme {scheme} {word} Space: {:?}", o.preedit);
            let mut e = typed();
            let o = run(&mut e, "!");
            let all = format!("{}{}", o.commit, o.preedit);
            assert!(all.starts_with(writing) && all.chars().count() == writing.len() + 1, "scheme {scheme} {word} and a mark: {all:?}");
            for mode in [ResetMode::Commit, ResetMode::CommitFinished] {
                assert_eq!(typed().reset(mode).commit, writing, "scheme {scheme} {word} focus loss");
            }
            assert_eq!(typed().reset(ResetMode::Discard).commit, "", "discard");
            let o = typed().insert_symbol("★").unwrap().unwrap();
            assert_eq!(format!("{}{}", o.commit, o.preedit), format!("{writing}★"), "scheme {scheme} {word} and a symbol");
        }
        // Behind syllables: the word is a token among them.
        let mut e = app(scheme);
        run(&mut e, "j i 3 s u 3");
        shown(&mut e, "stop");
        let o = run(&mut e, "Enter");
        assert!(o.commit.ends_with("stop") && o.commit.chars().count() == 6, "scheme {scheme}: {:?}", o.commit);
    }
}

/// The `Ctrl` marks of rule 1m sit in front of the run's rules: the word stays, the mark goes behind it.
#[test]
fn a_ctrl_mark_goes_behind_the_word() {
    for (scheme, ctrl_punct) in [(0, true), (1, false), (2, true)] {
        let mut e = app(scheme);
        e.set_ctrl_punct(ctrl_punct).unwrap();
        for (ch, m) in [(',', 0), ('.', 0), (';', 0), ('\'', 0), ('[', 0), (']', 0), ('1', MOD_SHIFT), ('/', MOD_SHIFT), (';', MOD_SHIFT), ('[', MOD_SHIFT), (']', MOD_SHIFT)] {
            e.reset(ResetMode::Discard);
            shown(&mut e, "github");
            let o = e.key(Key::ch(ch, m | MOD_CONTROL)).unwrap();
            let all = format!("{}{}", o.commit, o.preedit);
            assert!(all.starts_with("GitHub") && all.chars().count() == 7 && !all.is_ascii(), "scheme {scheme} Ctrl {ch} {m}: {all:?}");
        }
    }
}

/// Digits in front of the word stay digits at every closing key.
#[test]
fn digits_in_front_of_the_word_stay() {
    for scheme in 0..3 {
        let mut e = app(scheme);
        for (left, keys) in [("有", "10days"), ("才", "50xddd"), ("看", "10nba"), ("", "20gold")] {
            for end in ["_", "Enter"] {
                e.reset(ResetMode::Discard);
                e.set_left_context(left);
                let s = shown(&mut e, keys).pop().unwrap();
                if !s.is_ascii() {
                    continue;
                }
                let o = run(&mut e, end);
                assert_eq!(format!("{}{}", o.commit, o.preedit).to_lowercase(), keys, "scheme {scheme} {keys} {end}");
            }
        }
    }
}

/// Key scheme 1 keeps a tone key that completes nothing on the screen (rule 10m; only with the key-order switch off): it goes out with the word.
#[test]
fn a_held_tone_key_goes_out_with_the_word() {
    let mut e = app(1);
    e.set_english_key_order(false).unwrap();
    for end in ["Enter", "ShiftEnter", "_", "!", "commit", "finished", "ascii"] {
        e.reset(ResetMode::Discard);
        assert_eq!(shown(&mut e, "grace6").pop().unwrap(), "grace6", "premise");
        let o = match end {
            "commit" => e.reset(ResetMode::Commit),
            "finished" => e.reset(ResetMode::CommitFinished),
            "ascii" => e.set_ascii(true).unwrap(),
            end => run(&mut e, end),
        };
        let all = format!("{}{}", o.commit, o.preedit);
        assert!(all.starts_with("grace6"), "{end}: {all:?}");
        e.set_ascii(false).unwrap();
    }
}

/// The columns are untouched: a tone key or a key no word has goes on in Zhuyin, Esc brings the Zhuyin back for good, and Backspace leaves what
/// typing the shorter record gives.
#[test]
fn the_zhuyin_is_one_key_away() {
    for scheme in 0..3 {
        let mut e = app(scheme);
        run(&mut e, "c a t ; 6");
        assert_eq!(e.syllables(), ["ㄔㄤˊ"], "scheme {scheme}");
        let mut e = app(scheme);
        assert_eq!(run(&mut e, "s t o p").preedit, "stop");
        run(&mut e, "6");
        assert_eq!(e.syllables(), ["ㄔㄣˊ"], "scheme {scheme}: a tone key");
        let mut e = app(scheme);
        let o = run(&mut e, "s t o p Esc");
        assert!(o.preedit == "ㄔㄣ" && o.commit.is_empty(), "scheme {scheme}: Esc shows the Zhuyin, {:?}", o.preedit);
        run(&mut e, "_");
        assert_eq!(e.syllables(), ["ㄔㄣ"], "scheme {scheme}: and Space closes it as Zhuyin");
        let mut e = app(scheme);
        assert!(run(&mut e, "s t o p Esc Esc").preedit.is_empty(), "scheme {scheme}: a second Esc drops it");
    }
    // Esc right after the token Space made.
    let mut e = app(1);
    run(&mut e, "s t o p _ Esc");
    assert_eq!(e.syllables(), ["ㄔㄣ"]);
    for word in ["github", "facebook", "stop", "windows", "hello"] {
        let mut e = app(1);
        shown(&mut e, word);
        for n in (0..word.len()).rev() {
            let o = run(&mut e, "BS");
            let mut fresh = app(1);
            let want = shown(&mut fresh, &word[..n]).pop().unwrap_or_default();
            assert_eq!(o.preedit, want, "{word}: Backspace to {n}");
            assert_eq!(e.pending_units(), fresh.pending_units(), "{word}: Backspace to {n}");
            if !o.preedit.is_ascii() {
                break; // where the Zhuyin is shown, Backspace takes a symbol (rule 11)
            }
        }
    }
}

/// The time of a key while a word is typed, with the prediction row and without it (run by hand, alone: `--ignored --nocapture`).
#[test]
#[ignore]
fn time_of_a_key() {
    let mut e = app(1);
    for row in [true, false] {
        e.set_prediction(row).unwrap();
        for auto in [true, false] {
            e.set_english_auto(auto).unwrap();
            let mut v = Vec::new();
            let mut third = Vec::new();
            for _ in 0..20 {
                for left in ["我的", "用", ""] {
                    for word in ["stop", "github", "hello", "facebook", "windows", "test", "google", "meeting", "speech", "wifi", "claudecode", "set", "she", "she's"] {
                        e.reset(ResetMode::Discard);
                        e.set_left_context(left);
                        for (i, c) in word.chars().filter(char::is_ascii_lowercase).enumerate() {
                            let t = std::time::Instant::now();
                            e.key(Key::ch(c, 0)).unwrap();
                            v.push(t.elapsed());
                            if i == 2 {
                                third.push(t.elapsed());
                            }
                        }
                    }
                }
            }
            v.sort();
            third.sort();
            let at = |v: &[std::time::Duration], p: usize| v[(v.len() - 1) * p / 1000];
            eprintln!("TIME row {row} comparison {auto}: p50 {:?} p95 {:?} p99 {:?} max {:?}; third key p50 {:?} p99 {:?}", at(&v, 500), at(&v, 950), at(&v, 990), at(&v, 1000), at(&third, 500), at(&third, 990));
        }
    }
}

/// Zhuyin typed in the order of the columns is never shown as English: every syllable of the lexicon, key by key.
#[test]
fn a_syllable_typed_in_order_is_never_shown_as_english() {
    let lex = std::fs::read_to_string(root().join("data/lexicon/mcbpmf-data.txt")).unwrap();
    let mut syls: Vec<&str> = lex.lines().filter_map(|l| l.split(' ').next()).flat_map(|r| r.split('-')).filter(|s| !s.is_empty()).collect();
    syls.sort_unstable();
    syls.dedup();
    let key = |sym: char| (' '..='~').find(|&k| Layout::Standard.symbol_of(k).is_some_and(|(_, s)| s == sym));
    let mut e = app(1);
    let mut n = 0;
    for s in syls {
        let keys: Vec<char> = s.chars().filter_map(key).collect();
        if keys.first().is_none_or(|k| !k.is_ascii_lowercase()) {
            continue;
        }
        e.reset(ResetMode::Discard);
        for k in keys {
            let o = e.key(Key::ch(k, 0)).unwrap();
            assert!(!o.preedit.is_ascii(), "{s}: {}", o.preedit);
        }
        n += 1;
    }
    assert!(n > 800, "premise: {n} syllables");
}

/// Without the comparison (its switch off, or no table) nothing is shown as English, and with mixing off neither.
#[test]
fn without_the_comparison_the_zhuyin_stays() {
    for off in 0..3 {
        let mut e = app(1);
        match off {
            0 => drop(e.set_english_auto(false).unwrap()),
            1 => e.set_auto_table(None),
            _ => drop(e.set_english(false).unwrap()),
        }
        assert!(shown(&mut e, "github").iter().all(|p| !p.is_ascii()), "{off}");
    }
}

/// §16.1: a syllable typed out of order, closed by a tone key or typed with a digit key, is Zhuyin unless its keys are a common word.
#[test]
fn a_reversed_syllable_with_a_digit_is_zhuyin_unless_the_word_is_common() {
    for left in ["", "我的", "這", "有", "是"] {
        for (keys, syl) in [
            ("k e 7", "ㄍㄜ˙"), ("k 2 7", "ㄉㄜ˙"), ("i 1 6", "ㄅㄛˊ"), ("i 1 7", "ㄅㄛ˙"), ("l 2 6", "ㄉㄠˊ"), ("u 1 4", "ㄅㄧˋ"),
            ("k c 3", "ㄏㄜˇ"), ("p e 3", "ㄍㄣˇ"), ("o s 3", "ㄋㄟˇ"), ("j 1 _", "ㄅㄨ"), ("j 2 _", "ㄉㄨ"), ("p 1 _", "ㄅㄣ"),
        ] {
            let mut e = app(1);
            e.set_left_context(left);
            run(&mut e, keys);
            assert_eq!(e.syllables(), [syl], "{keys} after {left:?}");
        }
        let mut e = app(1);
        e.set_left_context(left);
        assert_eq!(run(&mut e, "p s 4").preedit, "ps4", "after {left:?}");
        // Letters alone are compared as before.
        let mut e = app(1);
        e.set_left_context(left);
        assert_eq!(run(&mut e, "l s _").preedit, "ls", "after {left:?}");
    }
}
