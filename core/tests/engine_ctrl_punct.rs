//! `set_ctrl_punct` (docs/spec/keys-and-composition.md §4.1.1): under key scheme 0, rule 1m's 11 `Ctrl+<symbol>` / `Ctrl+Shift+<symbol>` keys put
//! their full-width mark in as they do under key scheme 1. Every expectation is key scheme 1's result for the same keys, so the two schemes cannot
//! drift apart; `Ctrl+\` and the other keys stay key scheme 0's. Flypy and pinyin are in engine_flypy.rs and pinyin_compose.rs. Output has no
//! Debug: compare with `assert!(a == b)`.
use core::engine::*;
use core::Lexicon;
use std::sync::{Arc, OnceLock};

/// ㄋㄧˇ (`su3`) with three homophones, ㄨㄛˇ (`ji3`) with 我: the toy lexicon of engine_scheme.rs.
fn lex() -> Arc<Lexicon> {
    Arc::new(Lexicon::parse("ㄋㄧˇ 你 -0.5\nㄋㄧˇ 妳 -1.0\nㄋㄧˇ 擬 -1.5\nㄨㄛˇ 我 -1.0\n").unwrap())
}

/// `scheme` None never calls `set_key_scheme`; `ctrl` None never calls `set_ctrl_punct`.
fn eng(scheme: Option<u32>, ctrl: Option<bool>) -> Engine {
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    if let Some(s) = scheme {
        assert!(e.set_key_scheme(s).unwrap().is_some());
    }
    if let Some(c) = ctrl {
        e.set_ctrl_punct(c).unwrap();
    }
    e
}
fn k(e: &mut Engine, key: Key) -> Output {
    e.key(key).unwrap()
}
fn typ(e: &mut Engine, s: &str) -> Output {
    let mut o = None;
    for c in s.chars() {
        o = Some(k(e, if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }));
    }
    o.unwrap()
}

/// Rule 1m's keys and their marks (the tables of docs/spec/keys-and-composition.md §4.1.1, written out so a change to either side shows).
const MARKS: [(char, u32, char); 11] = [
    (',', MOD_CONTROL, '，'),
    ('.', MOD_CONTROL, '。'),
    (';', MOD_CONTROL, '；'),
    ('\'', MOD_CONTROL, '、'),
    ('[', MOD_CONTROL, '【'),
    (']', MOD_CONTROL, '】'),
    ('1', MOD_CONTROL | MOD_SHIFT, '！'),
    ('/', MOD_CONTROL | MOD_SHIFT, '？'),
    (';', MOD_CONTROL | MOD_SHIFT, '：'),
    ('[', MOD_CONTROL | MOD_SHIFT, '｛'),
    (']', MOD_CONTROL | MOD_SHIFT, '｝'),
];

/// The states rule 1m names: S0 empty, S1 an unfinished syllable, S2 a composition, S3 a window open (Down opens one in both schemes).
fn reach(e: &mut Engine, state: usize) -> Output {
    match state {
        0 => k(e, Key::new(KeyKind::Esc)),
        1 => typ(e, "s"),
        2 => typ(e, "su3ji3"),
        _ => {
            typ(e, "su3ji3");
            let o = k(e, Key::new(KeyKind::Down));
            assert!(o.selected.is_some(), "the window is open");
            o
        }
    }
}

/// What the user sees of the key's effect. The window's own contents differ between the schemes (rule 15d's range), so a window is
/// compared only by whether one is open.
fn seen(o: &Output) -> (bool, String, String, u32, bool) {
    (o.handled, o.commit.clone(), o.preedit.clone(), o.cursor_utf16, o.selected.is_some())
}

#[test]
fn every_key_in_every_state_does_what_key_scheme_1_does() {
    for (ch, m, mark) in MARKS {
        for state in 0..4 {
            let mut ms = eng(Some(1), None);
            let mut on = eng(None, Some(true));
            let before = reach(&mut on, state);
            reach(&mut ms, state);
            let want = k(&mut ms, Key::ch(ch, m));
            let got = k(&mut on, Key::ch(ch, m));
            assert!(seen(&got) == seen(&want), "{ch} mod {m} in S{state}");
            // Spelled out: the mark goes in at the cursor, nothing is sent, an unfinished syllable goes and a window closes.
            let kept = if state == 1 { String::new() } else { before.preedit.clone() };
            assert!(got.handled && got.commit.is_empty() && got.selected.is_none(), "{ch} mod {m} in S{state}");
            assert!(got.preedit == format!("{kept}{mark}"), "{ch} mod {m} in S{state}");
        }
    }
}

#[test]
fn the_mark_goes_in_at_the_cursor_as_under_key_scheme_1() {
    for (ch, m, mark) in MARKS {
        let mut ms = eng(Some(1), None);
        let mut on = eng(None, Some(true));
        for e in [&mut ms, &mut on] {
            typ(e, "su3ji3");
            k(e, Key::new(KeyKind::Left));
        }
        let want = k(&mut ms, Key::ch(ch, m));
        let got = k(&mut on, Key::ch(ch, m));
        assert!(seen(&got) == seen(&want), "{ch} mod {m}");
        assert!(got.preedit.chars().nth(1) == Some(mark), "{ch} mod {m}: between the two characters");
    }
}

#[test]
fn off_is_the_default_output_by_output() {
    let keys: Vec<Key> = MARKS.iter().map(|&(c, m, _)| Key::ch(c, m)).chain([Key::ch('\\', MOD_CONTROL), Key::ch('a', MOD_CONTROL)]).collect();
    for state in 0..4 {
        let mut def = eng(None, None);
        let mut off = eng(None, Some(false));
        assert!(reach(&mut def, state) == reach(&mut off, state), "S{state}");
        for &key in &keys {
            assert!(k(&mut def, key) == k(&mut off, key), "S{state}");
        }
    }
    // And off, rule 1 passes the keys on: nothing changes.
    for (ch, m, _) in MARKS {
        let mut off = eng(None, Some(false));
        let before = typ(&mut off, "su3");
        let o = k(&mut off, Key::ch(ch, m));
        assert!(!o.handled && o == Output { handled: false, ..before }, "{ch} mod {m}");
    }
}

#[test]
fn ctrl_backslash_stays_key_scheme_0s() {
    for on in [false, true] {
        let mut e = eng(None, Some(on));
        let o = k(&mut e, Key::ch('\\', MOD_CONTROL));
        assert!(o.handled && o.preedit == "、", "S0, on {on}");
        let mut e = eng(None, Some(on));
        let base = typ(&mut e, "su3").preedit;
        let o = k(&mut e, Key::ch('\\', MOD_CONTROL));
        assert!(o.handled && o.preedit == format!("{base}、"), "S2, on {on}");
    }
}

#[test]
fn the_other_ctrl_keys_still_pass_through() {
    // Not in the tables: other symbols, letters, the tables' keys with the other modifier set, and Option or Command added.
    let others = [
        Key::ch('/', MOD_CONTROL),
        Key::ch('1', MOD_CONTROL),
        Key::ch('a', MOD_CONTROL),
        Key::ch(',', MOD_CONTROL | MOD_SHIFT),
        Key::ch('.', MOD_CONTROL | MOD_SHIFT),
        Key::ch(',', MOD_CONTROL | MOD_OPTION),
        Key::ch(',', MOD_CONTROL | MOD_COMMAND),
        Key::ch('\\', MOD_CONTROL | MOD_SHIFT),
    ];
    for key in others {
        for state in 0..4 {
            let mut e = eng(None, Some(true));
            let before = reach(&mut e, state);
            let o = k(&mut e, key);
            assert!(!o.handled && o == Output { handled: false, ..before }, "{} mod {} in S{state}", key.ch, key.modifiers);
        }
    }
}

#[test]
fn half_width_punctuation_does_not_change_the_marks() {
    // Every half-width cell on: Ctrl+, is still the full-width mark, as under key scheme 1 (which never applies half_punct).
    for (ch, m, mark) in MARKS {
        let mut e = eng(None, Some(true));
        e.set_half_punct(0x07FF_FFFF).unwrap();
        let o = k(&mut e, Key::ch(ch, m));
        assert!(o.handled && o.preedit == mark.to_string(), "{ch} mod {m}");
    }
}

#[test]
fn key_scheme_1_ignores_it() {
    for (ch, m, _) in MARKS {
        for state in 0..4 {
            let mut a = eng(Some(1), Some(false));
            let mut b = eng(Some(1), Some(true));
            assert!(reach(&mut a, state) == reach(&mut b, state), "S{state}");
            assert!(k(&mut a, Key::ch(ch, m)) == k(&mut b, Key::ch(ch, m)), "{ch} mod {m} in S{state}");
        }
    }
}

#[test]
fn turning_it_on_or_off_shows_nothing_new() {
    for state in 0..4 {
        for on in [true, false] {
            let mut e = eng(None, Some(!on));
            let before = reach(&mut e, state);
            let snap = e.set_ctrl_punct(on).unwrap();
            assert!(seen(&snap) == (true, String::new(), before.preedit.clone(), before.cursor_utf16, before.selected.is_some()), "S{state}");
            assert!(snap.candidates == before.candidates, "S{state}");
        }
    }
}

/// The real lexicon and model with English mixing on, `hello` opening a run by itself (`set_english_overwrite`), under `scheme` with rule 1m's keys on.
fn app(scheme: u32) -> Engine {
    static S: OnceLock<Shared> = OnceLock::new();
    let shared = S.get_or_init(|| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        e.share().unwrap()
    });
    let mut e = Engine::new_shared(shared, Layout::Standard, None).unwrap();
    e.set_english(true).unwrap();
    e.set_english_overwrite(true).unwrap();
    assert!(e.set_key_scheme(scheme).unwrap().is_some());
    if scheme != 1 {
        e.set_ctrl_punct(true).unwrap();
    }
    e
}
/// `typ`, with an upper-case letter as Shift+letter.
fn mixed(e: &mut Engine, s: &str) -> Output {
    let mut o = None;
    for c in s.chars() {
        o = Some(if c.is_ascii_uppercase() { k(e, Key::ch(c, MOD_SHIFT)) } else { typ(e, &c.to_string()) });
    }
    o.unwrap()
}
/// docs/spec/english-mixed.md §4.2, §7.4: an open English run and a digit run that shows digits end first, then the mark goes in behind them. At the start,
/// behind a unit and in front of one, under every key scheme.
#[test]
fn an_english_run_and_a_digit_run_end_and_the_mark_goes_in() {
    for scheme in 0..3 {
        let mut e = app(scheme);
        for (typed, shows) in [("hello", "hello"), ("Hello", "Hello"), ("10", "10"), ("123", "123")] {
            for (ch, m, mark) in MARKS {
                for place in ["alone", "behind", "between"] {
                    let what = format!("scheme {scheme}, {typed} {place}, {ch} mod {m}");
                    // Key scheme 1 takes Shift+letter inside a composition as a letter unit: no run there to end.
                    if scheme == 1 && typed == "Hello" && place != "alone" {
                        continue;
                    }
                    // Behind 你 the keys `10` show ㄅㄢ, an unfinished syllable (`drun_is_s1`): not digits, and dropped as any other.
                    if typed == "10" && place != "alone" {
                        continue;
                    }
                    e.reset(ResetMode::Discard);
                    let (mut left, mut right) = (String::new(), String::new());
                    if place != "alone" {
                        left = typ(&mut e, "su3").preedit;
                    }
                    if place == "between" {
                        let all = typ(&mut e, "ji3").preedit;
                        k(&mut e, Key::new(KeyKind::Left));
                        left = all.chars().take(1).collect();
                        right = all.chars().skip(1).collect();
                    }
                    let before = mixed(&mut e, typed);
                    assert_eq!(before.preedit, format!("{left}{shows}{right}"), "premise: {what}");
                    assert_eq!(before.english_run_utf16_len > 0, !typed.starts_with('1'), "premise, the run is open: {what}");
                    let o = k(&mut e, Key::ch(ch, m));
                    assert!(o.handled && o.commit.is_empty() && o.english_run_utf16_len == 0, "{what}");
                    assert_eq!(o.preedit, format!("{left}{shows}{mark}{right}"), "{what}");
                    assert_eq!(o.cursor_utf16, before.cursor_utf16 + 1, "{what}: the cursor is behind the mark");
                    // The run is a unit now: the next letters are not part of it, and Enter sends everything once.
                    let next = typ(&mut e, "su3");
                    assert!(next.preedit.starts_with(&format!("{left}{shows}{mark}")) && next.commit.is_empty(), "{what}: {}", next.preedit);
                    let sent = k(&mut e, Key::new(KeyKind::Enter));
                    assert!(sent.commit == next.preedit && sent.preedit.is_empty(), "{what}");
                }
            }
        }
    }
}

/// The keys that have a Shift twin under key scheme 0 give the same output as it, field by field, also with the prediction row on, passive or entered.
#[test]
fn in_a_run_the_keys_do_what_shift_punctuation_does() {
    let twins = [(',', MOD_CONTROL, ','), ('.', MOD_CONTROL, '.'), ('1', MOD_CONTROL | MOD_SHIFT, '1'), ('/', MOD_CONTROL | MOD_SHIFT, '/'), (';', MOD_CONTROL | MOD_SHIFT, ';')];
    let (mut a, mut b) = (app(0), app(0));
    let mut entered = [0; 2];
    for prediction in [false, true] {
        for e in [&mut a, &mut b] {
            e.set_prediction(prediction).unwrap();
        }
        for (ch, m, twin) in twins {
            for typed in ["hello", "Hel", "su3hel", "10", "123", "su3100"] {
                for tab in [false, true] {
                    for e in [&mut a, &mut b] {
                        e.reset(ResetMode::Discard);
                        let row = !mixed(e, typed).candidates.is_empty();
                        if tab && row {
                            assert!(k(e, Key::new(KeyKind::Tab)).selected.is_some(), "premise: the row is entered");
                            entered[usize::from(typed.ends_with('0') || typed.ends_with('3'))] += 1;
                        }
                    }
                    assert!(k(&mut a, Key::ch(ch, m)) == k(&mut b, Key::ch(twin, MOD_SHIFT)), "{typed}, {ch} mod {m}, prediction {prediction}, entered {tab}");
                    assert!(typ(&mut a, "su3") == typ(&mut b, "su3"), "{typed}, {ch} mod {m}, prediction {prediction}, entered {tab}: the next syllable");
                }
            }
        }
    }
    assert!(entered.iter().all(|&n| n > 0), "premise: a row was entered with an English run and with a digit run: {entered:?}");
}

/// docs/spec/keys-and-composition.md §5.2: the run ends into one unit (digits: one each, sent together) and the mark is another, so either can reach the
/// limit. What is sent and what stays make the text once.
#[test]
fn at_the_unit_limit_nothing_is_lost_or_sent_twice() {
    let mut e = app(1);
    for (typed, units, befores) in [("hello", 1, [125, 126, 127]), ("123", 3, [123, 124, 126])] {
        for before in befores {
            e.reset(ResetMode::Discard);
            for i in 0..before {
                assert!(typ(&mut e, "su3").commit.is_empty(), "unit {i} is not sent");
            }
            let mut sent = String::new();
            let mut shown = String::new();
            for c in typed.chars() {
                let o = k(&mut e, Key::ch(c, 0));
                sent.push_str(&o.commit);
                shown = o.preedit;
            }
            let all = format!("{sent}{shown}，");
            assert!(all.chars().count() == before + typed.len() + 1 && all.ends_with(&format!("{typed}，")), "premise: {typed} behind {before}");
            let o = k(&mut e, Key::ch(',', MOD_CONTROL));
            assert!(o.handled, "{typed} behind {before}");
            assert_eq!(format!("{sent}{}{}", o.commit, o.preedit), all, "{typed} behind {before}");
            // Under the limit nothing is sent; at it the mark goes out with the rest; a run that reaches it goes out first and the mark opens the next composition.
            let stays = match (before + units + 1).cmp(&MAX_SYLLABLES) {
                std::cmp::Ordering::Less => all.as_str(),
                std::cmp::Ordering::Equal => "",
                std::cmp::Ordering::Greater => "，",
            };
            assert_eq!(o.preedit, stays, "{typed} behind {before}");
        }
    }
}

/// docs/spec/english-mixed.md §4.2: an apostrophe at the end of the run is `、` where the plain key types that, else it stays; the key's own mark comes behind it.
#[test]
fn a_run_that_ends_in_an_apostrophe() {
    for (scheme, layout, shows) in [(1, 0, "API'"), (0, 0, "API'"), (0, 1, "API、"), (2, 2, "API、")] {
        let mut e = app(scheme);
        assert!(e.set_punct_layout(layout).unwrap().is_some());
        for (ch, mark) in [(',', '，'), ('\'', '、')] {
            e.reset(ResetMode::Discard);
            assert_eq!(mixed(&mut e, "API'").preedit, "API'", "premise: the run holds it");
            let o = k(&mut e, Key::ch(ch, MOD_CONTROL));
            assert!(o.handled && o.commit.is_empty(), "scheme {scheme}, layout {layout}, Ctrl+{ch}");
            assert_eq!(o.preedit, format!("{shows}{mark}"), "scheme {scheme}, layout {layout}, Ctrl+{ch}");
            // Without the apostrophe Ctrl+' is the mark, not the letter of `don't`.
            e.reset(ResetMode::Discard);
            mixed(&mut e, "don");
            assert_eq!(k(&mut e, Key::ch('\'', MOD_CONTROL)).preedit, "don、", "scheme {scheme}, layout {layout}");
        }
    }
}

/// `ENGLISH_RUN_MAX`: a run one letter short, full, and one that went on into the next.
#[test]
fn a_full_run_ends_as_any_other() {
    let mut e = app(1);
    for n in [ENGLISH_RUN_MAX - 1, ENGLISH_RUN_MAX, ENGLISH_RUN_MAX + 1] {
        e.reset(ResetMode::Discard);
        let text = format!("Q{}", "x".repeat(n - 1));
        assert_eq!(mixed(&mut e, &text).preedit, text, "premise");
        let o = k(&mut e, Key::ch(',', MOD_CONTROL));
        assert!(o.handled && o.commit.is_empty() && o.english_run_utf16_len == 0, "{n} letters");
        assert_eq!(o.preedit, format!("{text}，"), "{n} letters");
    }
}

/// Rule 1 still passes on, with the run or the digits left open: other Ctrl keys, every one of the 11 with the setting off, and all of them in the ASCII state.
#[test]
fn what_still_passes_on_leaves_the_run_open() {
    for scheme in 0..3 {
        let (mut e, mut same) = (app(scheme), app(scheme));
        for typed in ["hello", "10"] {
            let mut check = |mode: u32, ascii: bool, key: Key| {
                let what = format!("scheme {scheme}, {typed}, mode {mode}, ascii {ascii}, {} mod {}", key.ch, key.modifiers);
                let mut before = None;
                for e in [&mut e, &mut same] {
                    e.reset(ResetMode::Discard);
                    e.set_ascii(false).unwrap();
                    assert!(e.set_ctrl_punct_mode(mode).unwrap().is_some());
                    let o = mixed(e, typed);
                    before = Some(if ascii { e.set_ascii(true).unwrap() } else { o });
                }
                let before = before.unwrap();
                assert_eq!(before.preedit, typed, "premise: {what}");
                let o = k(&mut e, key);
                assert!(!o.handled && o == Output { handled: false, commit: String::new(), ..before }, "{what}");
                assert!(typ(&mut e, "w") == typ(&mut same, "w"), "{what}: the next key is as if it was not pressed");
            };
            check(1, false, Key::ch('a', MOD_CONTROL));
            check(1, false, Key::ch('/', MOD_CONTROL));
            check(1, false, Key::ch(',', MOD_CONTROL | MOD_SHIFT));
            for (ch, m, _) in MARKS {
                check(2, false, Key::ch(ch, m));
                check(1, true, Key::ch(ch, m));
                if scheme != 1 {
                    check(0, false, Key::ch(ch, m));
                }
            }
        }
        // The ASCII state with nothing composed.
        e.reset(ResetMode::Discard);
        e.set_ctrl_punct_mode(1).unwrap();
        e.set_ascii(true).unwrap();
        for (ch, m, _) in MARKS {
            let o = k(&mut e, Key::ch(ch, m));
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "scheme {scheme}, ascii, empty: {ch} mod {m}");
        }
    }
}

/// Key scheme 2 (docs/spec/keys-and-composition.md §4.1.2) is key scheme 0 underneath, so the setting acts there too, with the same result as key scheme 1;
/// off, the keys pass on as under key scheme 0 (`Ctrl+1` of the symbol menu has no Shift, so it is not one of them).
#[test]
fn key_scheme_2_takes_it_as_key_scheme_0_does() {
    for (ch, m, mark) in MARKS {
        for state in 0..4 {
            let mut ms = eng(Some(1), None);
            let mut on = eng(Some(2), Some(true));
            let before = reach(&mut on, state);
            reach(&mut ms, state);
            let want = k(&mut ms, Key::ch(ch, m));
            let got = k(&mut on, Key::ch(ch, m));
            assert!(seen(&got) == seen(&want), "{ch} mod {m} in S{state}");
            let kept = if state == 1 { String::new() } else { before.preedit.clone() };
            assert!(got.preedit == format!("{kept}{mark}"), "{ch} mod {m} in S{state}");
        }
        let mut off = eng(Some(2), Some(false));
        let before = typ(&mut off, "su3");
        let o = k(&mut off, Key::ch(ch, m));
        assert!(!o.handled && o == Output { handled: false, ..before }, "{ch} mod {m}: off, rule 1");
    }
}

/// Key scheme 2's open symbol menu eats every key with any modifier before rule 1 (§4.1.2), and so before rule 1m: the setting changes nothing there.
#[test]
fn an_open_symbol_menu_still_eats_the_keys() {
    for (ch, m, _) in MARKS {
        let mut on = eng(Some(2), Some(true));
        let mut off = eng(Some(2), Some(false));
        for e in [&mut on, &mut off] {
            assert!(e.set_symbol_menu("常用=，、。．\n括號=（）「」\n".as_bytes()));
            let o = k(e, Key::ch('`', 0));
            assert!(o.handled && !o.candidates.is_empty(), "the menu is open");
        }
        assert!(k(&mut on, Key::ch(ch, m)) == k(&mut off, Key::ch(ch, m)), "{ch} mod {m}");
    }
}

/// Eten, where `'` is a Zhuyin key: `Ctrl+'` is still rule 1m's 、, as under key scheme 1 (the Control bit keeps it from being the Zhuyin key).
#[test]
fn ctrl_prime_in_eten_does_what_key_scheme_1_does() {
    for typed in ["", "n"] {
        let mut ms = Engine::with_lexicon(lex(), Layout::Eten);
        ms.set_key_scheme(1).unwrap();
        let mut on = Engine::with_lexicon(lex(), Layout::Eten);
        on.set_ctrl_punct(true).unwrap();
        for c in typed.chars() {
            k(&mut ms, Key::ch(c, 0));
            k(&mut on, Key::ch(c, 0));
        }
        let want = k(&mut ms, Key::ch('\'', MOD_CONTROL));
        let got = k(&mut on, Key::ch('\'', MOD_CONTROL));
        assert!(seen(&got) == seen(&want), "after {typed:?}");
        assert!(got.handled && got.preedit == "、", "after {typed:?}: an unfinished syllable goes, the mark goes in");
    }
}
