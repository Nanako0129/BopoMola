//! `set_ctrl_punct` (docs/spec/keys-and-composition.md §4.1.1): under key scheme 0, rule 1m's 11 `Ctrl+<symbol>` / `Ctrl+Shift+<symbol>` keys put
//! their full-width mark in as they do under key scheme 1. Every expectation is key scheme 1's result for the same keys, so the two schemes cannot
//! drift apart; `Ctrl+\` and the other keys stay key scheme 0's. Flypy and pinyin are in engine_flypy.rs and pinyin_compose.rs. Output has no
//! Debug: compare with `assert!(a == b)`.
use core::engine::*;
use core::Lexicon;
use std::sync::Arc;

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

/// With the real lexicon and model, as engine_scheme.rs's `rule_1m_passes_through_during_run_drun_and_ascii`: an English run, a digit run and the
/// ASCII state pass the keys on under key scheme 0 with the setting on, as they do under key scheme 1.
#[test]
fn an_english_run_a_digit_run_and_the_ascii_state_pass_the_keys_on() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut app = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
    app.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
    app.set_english(true).unwrap();
    app.set_ctrl_punct(true).unwrap();
    for (ch, m, _) in MARKS {
        let key = Key::ch(ch, m);
        app.reset(ResetMode::Discard);
        assert_eq!(k(&mut app, Key::ch('a', MOD_SHIFT)).preedit, "A");
        let o = k(&mut app, key);
        assert!(!o.handled && o.commit.is_empty() && o.preedit == "A", "run: {ch} mod {m}");

        for (digits, shown) in [("10", "ㄅㄢ"), ("100", "100")] {
            app.reset(ResetMode::Discard);
            let out = digits.chars().map(|d| k(&mut app, Key::ch(d, 0))).last().unwrap();
            assert_eq!(out.preedit, shown);
            let o = k(&mut app, key);
            assert!(!o.handled && o.commit.is_empty() && o.preedit == shown, "digit run: {ch} mod {m}");
        }

        app.reset(ResetMode::Discard);
        app.set_ascii(true).unwrap();
        let o = k(&mut app, key);
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "ascii: {ch} mod {m}");
        app.set_ascii(false).unwrap();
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
