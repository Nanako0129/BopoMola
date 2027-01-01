//! Key scheme (docs/spec/keys-and-composition.md §4.1.1, `Engine::set_key_scheme`): every `m` row under both schemes, the whole-page vertical window of scheme 1,
//! the 128-unit limit for the rows that insert units, and a check that setting scheme 0 equals the default (output by output). Each K test asserts the existing
//! rule's result for scheme 0 explicitly. Output/Key hold input text and have no Debug: compare with `assert!(a == b)`. The lexicon is a toy one (no model), so the display of a
//! composition is `base`, whatever the first homophone is; expectations are written against `base` and the window's own list, never against a character.
use core::engine::*;
use core::Lexicon;
use std::sync::Arc;

/// ㄋㄧˇ (`su3`) has `n` one-character homophones (list order from `list_of`); ㄨㄛˇ (`ji3`) has 我.
fn lex(n: usize) -> Arc<Lexicon> {
    let mut text: String = (0..n).map(|i| format!("ㄋㄧˇ {} -1.0\n", char::from_u32(0x4E00 + i as u32).unwrap())).collect();
    text.push_str("ㄨㄛˇ 我 -1.0\n");
    Arc::new(Lexicon::parse(&text).unwrap())
}
fn list_of(l: &Lexicon) -> Vec<String> {
    l.entries(&["ㄋㄧˇ".to_string()]).into_iter().map(|(w, _)| w.to_string()).collect()
}
/// A vertical-window engine; `scheme` None never calls `set_key_scheme`.
fn eng(n: usize, scheme: Option<u32>) -> Engine {
    let mut e = Engine::with_lexicon(lex(n), Layout::Standard);
    e.set_candidate_vertical(true).unwrap();
    if let Some(s) = scheme {
        assert!(e.set_key_scheme(s).unwrap().is_some());
    }
    e
}
fn k(e: &mut Engine, key: Key) -> Output {
    e.key(key).unwrap()
}
fn kk(e: &mut Engine, kind: KeyKind) -> Output {
    k(e, Key::new(kind))
}
fn kn(kind: KeyKind) -> Key {
    Key::new(kind)
}
fn with_mod(kind: KeyKind, modifiers: u32) -> Key {
    Key { kind, ch: '\0', modifiers }
}
fn sh(c: char) -> Key {
    Key::ch(c, MOD_SHIFT)
}
fn ctl(c: char) -> Key {
    Key::ch(c, MOD_CONTROL)
}
/// Plain keys of a string; a space is the Space key.
fn t(s: &str) -> Vec<Key> {
    s.chars().map(|c| if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }).collect()
}
fn run(e: &mut Engine, keys: &[Key]) -> Output {
    let mut o = None;
    for &key in keys {
        o = Some(k(e, key));
    }
    o.unwrap()
}
fn typ(e: &mut Engine, s: &str) -> Output {
    run(e, &t(s))
}
fn presses(e: &mut Engine, n: usize, kind: KeyKind) -> Output {
    let mut o = None;
    for _ in 0..n {
        o = Some(kk(e, kind));
    }
    o.unwrap()
}
/// `su3`, then Down: the window of ㄋㄧˇ (the same key opens it in both schemes; scheme 1 gives Space to the space unit).
fn open_win(e: &mut Engine) -> Output {
    typ(e, "su3");
    let o = kk(e, KeyKind::Down);
    assert!(o.handled && o.vertical == 1 && o.selected == Some(0) && o.first == 0, "the window is open");
    o
}
fn at(o: &Output) -> usize {
    (o.first + o.selected.unwrap() as u32) as usize
}
/// `su3` typed: the display of the composition.
fn base_of(e: &mut Engine) -> String {
    typ(e, "su3").preedit
}
const SCHEMES: [u32; 2] = [0, 1];

// ---------- the setting ----------

#[test]
fn the_setting_codes_and_the_snapshot() {
    let mut e = eng(30, None);
    // 2 is the third scheme (docs/spec/keys-and-composition.md §4.1.2; core/tests/engine_scheme2.rs); the first value out of range is 3.
    for bad in [3u32, 4, u32::MAX] {
        assert!(e.set_key_scheme(bad).unwrap().is_none(), "scheme {bad} changes nothing");
    }
    // Still scheme 0: Space opens the window.
    typ(&mut e, "su3");
    assert!(kk(&mut e, KeyKind::Space).selected == Some(0));
    kk(&mut e, KeyKind::Esc);
    // The snapshot with a window open equals the output before the call, as set_candidate_vertical's does.
    let before = kk(&mut e, KeyKind::Down);
    assert!(before.vertical == 1);
    assert!(e.set_key_scheme(1).unwrap().unwrap() == before);
    assert!(e.set_key_scheme(1).unwrap().unwrap() == before);
    // Nothing shown: handled 1, commit empty.
    let mut f = eng(30, None);
    let s = f.set_key_scheme(1).unwrap().unwrap();
    assert!(s.handled && s.commit.is_empty() && s.preedit.is_empty() && s.candidates.is_empty() && s.selected.is_none());
}

#[test]
fn an_open_window_keeps_the_scheme_it_opened_with() {
    // Opened under 0, then 1: the window still moves by one (no wrap at the first row); a window opened afterwards wraps.
    let mut e = eng(30, Some(0));
    let w = open_win(&mut e);
    e.set_key_scheme(1).unwrap();
    assert!(kk(&mut e, KeyKind::Up) == w, "scheme 0 window: Up at the first row does nothing");
    kk(&mut e, KeyKind::Esc);
    let w = kk(&mut e, KeyKind::Down);
    assert!(w.vertical == 1);
    let o = kk(&mut e, KeyKind::Up);
    assert!(o.first == 27 && at(&o) == 29, "scheme 1 window: Up at the first row goes to the last");
    // Opened under 1, then 0: still whole pages.
    e.set_key_scheme(0).unwrap();
    let o = kk(&mut e, KeyKind::PageUp);
    assert!(o.first == 18 && o.selected == Some(0), "scheme 1 window turns whole pages");
    let o = kk(&mut e, KeyKind::Backspace);
    assert!(o.vertical == 1 && o.first == 18, "scheme 1 window: Backspace is eaten, the window stays");
}

/// The scheme in force for a key is the open window's, read once when the key arrives (docs/spec/keys-and-composition.md §4.1.1): the setting changed with a window open
/// reaches no row, not even one the window closes under and lets the key go on to.
#[test]
fn the_keys_of_an_open_window_follow_the_scheme_it_opened_with() {
    // (a) A scheme 1 window, the setting then 0: every key still takes its scheme 1 row.
    let fresh = |open: u32, then: u32| {
        let mut e = eng(30, Some(open));
        let w = open_win(&mut e);
        e.set_key_scheme(then).unwrap();
        (e, w)
    };
    for key in [sh(','), sh('.'), sh('/'), sh('1'), Key::ch('[', 0), sh('a'), kn(KeyKind::Tab), with_mod(KeyKind::Tab, MOD_SHIFT), kn(KeyKind::Backspace)] {
        let (mut e, w) = fresh(1, 0);
        assert!(k(&mut e, key) == w, "scheme 1 window: K24a, K24, K17, K12 eat the key and the window stays");
    }
    for (key, mark) in [(',', '，'), ('.', '。'), (';', '；'), ('\'', '、'), ('[', '【'), (']', '】')] {
        let (mut e, w) = fresh(1, 0);
        let o = k(&mut e, ctl(key));
        assert!(o.handled && o.selected.is_none() && o.preedit == format!("{}{mark}", w.preedit), "scheme 1 window: K11 Ctrl+{key}");
    }
    let (mut e, w) = fresh(1, 0);
    let o = k(&mut e, ctl('\\'));
    assert!(!o.handled && o.candidates == w.candidates && o.selected == Some(0), "scheme 1 window: Ctrl+\\ passes through");
    // (b) A scheme 0 window, the setting then 1: every key still takes its scheme 0 row.
    for (key, full) in [(',', '，'), ('.', '。')] {
        let (mut e, w) = fresh(0, 1);
        let o = k(&mut e, sh(key));
        assert!(o.handled && o.selected.is_none() && o.preedit == format!("{}{full}", w.preedit), "scheme 0 window: rule 2 closes the window and inserts the full-width mark");
        let (mut e, w) = fresh(0, 1);
        let o = k(&mut e, ctl(key));
        assert!(!o.handled && o.candidates == w.candidates && o.selected == Some(0), "scheme 0 window: rule 1 passes Ctrl+{key} on, the window stays");
    }
    for key in [';', '\'', '[', ']'] {
        let (mut e, w) = fresh(0, 1);
        let o = k(&mut e, ctl(key));
        assert!(!o.handled && o.candidates == w.candidates && o.selected == Some(0), "scheme 0 window: rule 1 passes Ctrl+{key} on");
    }
    let (mut e, w) = fresh(0, 1);
    let o = k(&mut e, ctl('\\'));
    assert!(o.handled && o.selected.is_none() && o.preedit == format!("{}、", w.preedit), "scheme 0 window: Ctrl+\\ inserts 、");
    let (mut e, w) = fresh(0, 1);
    let o = k(&mut e, sh('a'));
    assert!(!o.handled && o.commit == w.preedit && o.selected.is_none(), "scheme 0 window: the window closes, rule 21 sends the composition and passes Shift+a on (not K7)");
    for key in [kn(KeyKind::Tab), with_mod(KeyKind::Tab, MOD_SHIFT)] {
        let (mut e, w) = fresh(0, 1);
        let o = k(&mut e, key);
        assert!(!o.handled && o.commit == w.preedit && o.selected.is_none(), "scheme 0 window: the window closes, rule 21 sends the composition and passes Tab on (not K6)");
    }
    // The next window opens under the new setting.
    let (mut e, _) = fresh(0, 1);
    kk(&mut e, KeyKind::Esc);
    kk(&mut e, KeyKind::Down);
    assert!(kk(&mut e, KeyKind::Backspace).vertical == 1, "a window opened after the change is a scheme 1 window");
}

// ---------- S1 ----------

#[test]
fn k1_k2_enter_on_an_unfinished_syllable() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let before = typ(&mut e, "s");
        assert!(before.preedit == "ㄋ");
        let o = kk(&mut e, KeyKind::Enter);
        if scheme == 0 {
            assert!(o.handled && o.commit == "ㄋ" && o.preedit.is_empty(), "12a");
        } else {
            assert!(o == before, "K1: eaten, nothing changes");
        }
        let mut e = eng(30, Some(scheme));
        typ(&mut e, "s");
        let o = k(&mut e, with_mod(KeyKind::Enter, MOD_SHIFT));
        if scheme == 0 {
            assert!(!o.handled && o.commit == "ㄋ", "12b");
        } else {
            assert!(o.handled && o.commit.is_empty() && o.preedit == "ㄋ", "K2");
        }
    }
}

#[test]
fn k3_shift_letter_on_an_unfinished_syllable() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        typ(&mut e, "s");
        let o = k(&mut e, sh('a'));
        if scheme == 0 {
            assert!(o.handled && o.commit.is_empty() && o.preedit == "ㄋ", "13: ignored");
        } else {
            assert!(o.handled && o.commit == "A" && o.preedit.is_empty() && o.cursor_utf16 == 0, "K3: the character is committed, never passed on");
            // Composition empty again: a plain key starts a new syllable.
            assert!(typ(&mut e, "s").preedit == "ㄋ");
        }
    }
}

#[test]
fn k3a_shift_letter_after_a_unit() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let base = base_of(&mut e);
        typ(&mut e, "s");
        let o = k(&mut e, sh('a'));
        if scheme == 0 {
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}ㄋ"), "13: ignored");
        } else {
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}A"), "K3a: ㄋ goes, the letter is a unit, the earlier unit stays");
        }
    }
}

#[test]
fn k4_space_on_an_unfinished_syllable_that_is_not_one() {
    // ㄋ alone is no syllable of the lexicon: Space does nothing under rule 10 already, so no `m` row. Checked on the toy and the real lexicon.
    let real = load_lexicon(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon")).unwrap();
    for lx in [lex(30), real] {
        for scheme in SCHEMES {
            let mut e = Engine::with_lexicon(lx.clone(), Layout::Standard);
            e.set_key_scheme(scheme).unwrap();
            let before = typ(&mut e, "s");
            let o = kk(&mut e, KeyKind::Space);
            assert!(o == before && o.commit.is_empty() && o.preedit == "ㄋ", "scheme {scheme}");
        }
    }
}

#[test]
fn k8_k9_k9a_k10_shift_comma_and_period() {
    for (key, full, half) in [(',', '，', '<'), ('.', '。', '>')] {
        for scheme in SCHEMES {
            // K8: nothing composed.
            let mut e = eng(30, Some(scheme));
            let o = k(&mut e, sh(key));
            if scheme == 0 {
                assert!(o.handled && o.preedit == full.to_string() && o.commit.is_empty(), "rule 2");
            } else {
                assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "K8: passed on");
            }
            // K9: only an unfinished syllable.
            let mut e = eng(30, Some(scheme));
            typ(&mut e, "s");
            let o = k(&mut e, sh(key));
            if scheme == 0 {
                assert!(o.handled && o.commit.is_empty() && o.preedit == full.to_string(), "rule 2");
            } else {
                assert!(o.handled && o.commit == half.to_string() && o.preedit.is_empty(), "K9: committed, never passed on");
            }
            // K9a: a unit before the unfinished syllable.
            let mut e = eng(30, Some(scheme));
            let base = base_of(&mut e);
            typ(&mut e, "s");
            let o = k(&mut e, sh(key));
            let mark = if scheme == 0 { full } else { half };
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{mark}"), "K9a, scheme {scheme}");
            // K10: after a unit.
            let mut e = eng(30, Some(scheme));
            let base = base_of(&mut e);
            let o = k(&mut e, sh(key));
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{mark}"), "K10, scheme {scheme}");
            // The half-width unit is one unit: Backspace takes it whole.
            let o = kk(&mut e, KeyKind::Backspace);
            assert!(o.preedit == base);
        }
    }
}

// ---------- S2 ----------

#[test]
fn k5_space_in_a_composition() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let base = base_of(&mut e);
        let o = kk(&mut e, KeyKind::Space);
        if scheme == 0 {
            assert!(o.vertical == 1 && o.selected == Some(0), "rule 15 opens the window");
            continue;
        }
        assert!(o.handled && o.commit.is_empty() && o.selected.is_none() && o.preedit == format!("{base} "), "K5: a space unit");
        // Typing goes on, Down opens the window of the syllable before the cursor, picking and sending keep the space.
        typ(&mut e, "ji3");
        let o = kk(&mut e, KeyKind::Down);
        assert!(o.selected == Some(0) && o.preedit == format!("{base} 我"));
        let o = kk(&mut e, KeyKind::Enter);
        assert!(o.selected.is_none() && o.preedit == format!("{base} 我"), "the pick closes the window");
        let o = kk(&mut e, KeyKind::Enter);
        assert!(o.handled && o.commit == format!("{base} 我") && o.preedit.is_empty());
    }
}

#[test]
fn k6_tab_in_a_composition() {
    for scheme in SCHEMES {
        for key in [kn(KeyKind::Tab), with_mod(KeyKind::Tab, MOD_SHIFT)] {
            let mut e = eng(30, Some(scheme));
            let base = base_of(&mut e);
            let o = k(&mut e, key);
            if scheme == 0 {
                assert!(!o.handled && o.commit == base, "rule 21: sent, then passed on");
            } else {
                assert!(o.handled && o.commit.is_empty() && o.preedit == base, "K6: eaten");
            }
        }
    }
}

#[test]
fn k7_shift_letter_in_a_composition_and_backspace() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let base = base_of(&mut e);
        let o = k(&mut e, sh('a'));
        if scheme == 0 {
            assert!(!o.handled && o.commit == base, "rule 21");
            continue;
        }
        assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}A"), "K7");
        let o = typ(&mut e, "ji3");
        assert!(o.preedit == format!("{base}A我"));
        let o = kk(&mut e, KeyKind::Backspace);
        assert!(o.preedit == format!("{base}A"), "the syllable goes");
        let o = kk(&mut e, KeyKind::Backspace);
        assert!(o.preedit == base, "the letter goes whole");
    }
}

#[test]
fn k25_tone_keys_in_a_composition() {
    for scheme in SCHEMES {
        for (key, mark) in [('3', 'ˇ'), ('4', 'ˋ'), ('6', 'ˊ'), ('7', '˙')] {
            let mut e = eng(30, Some(scheme));
            let base = base_of(&mut e);
            let o = k(&mut e, Key::ch(key, 0));
            if scheme == 0 {
                assert!(o.handled && o.commit.is_empty() && o.preedit == base, "rule 16: ignored");
            } else {
                assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{mark}"), "K25 {key}");
            }
        }
    }
}

// ---------- K18: rules 16u and 15d (Up swaps the character before the cursor; Down opens with the shown item first) ----------

/// The toy lexicon plus ㄉㄚˋ 大 with the word 大小 over ㄉㄚˋ ㄉㄚˋ (its second character is not a single of ㄉㄚˋ), ㄇㄚ only in 媽媽 (no single), and two
/// two-syllable words over ㄋㄧˇ ㄨㄛˇ.
fn lex_k18(n: usize) -> Arc<Lexicon> {
    let mut text: String = (0..n).map(|i| format!("ㄋㄧˇ {} -1.0\n", char::from_u32(0x4E00 + i as u32).unwrap())).collect();
    text.push_str("ㄨㄛˇ 我 -1.0\nㄉㄚˋ 大 -1.0\nㄉㄚˋ-ㄉㄚˋ 大小 -0.1\nㄇㄚ-ㄇㄚ 媽媽 -0.1\nㄋㄧˇ-ㄨㄛˇ 甲乙 -0.1\nㄋㄧˇ-ㄨㄛˇ 丙丁 -0.2\n");
    Arc::new(Lexicon::parse(&text).unwrap())
}
fn eng_k18(n: usize, scheme: u32) -> Engine {
    let mut e = Engine::with_lexicon(lex_k18(n), Layout::Standard);
    e.set_candidate_vertical(true).unwrap();
    assert!(e.set_key_scheme(scheme).unwrap().is_some());
    e
}
fn singles(n: usize) -> Vec<String> {
    list_of(&lex_k18(n))
}
fn up(e: &mut Engine) -> Output {
    kk(e, KeyKind::Up)
}
/// The window is open on `first_item`, selected at the top of the first page.
fn opened_on(o: &Output, first_item: &str) -> bool {
    o.selected == Some(0) && o.first == 0 && o.candidates.first().map(String::as_str) == Some(first_item)
}
/// Every item of the open window, page by page (Space turns the page in scheme 1; the window stays open).
fn whole_list(e: &mut Engine, mut o: Output) -> Vec<String> {
    let mut v = Vec::new();
    loop {
        v.extend(o.candidates.clone());
        if o.first as usize + 9 >= o.total as usize {
            return v;
        }
        o = kk(e, KeyKind::Space);
    }
}

#[test]
fn k18_scheme0_ignores_up_in_a_composition() {
    // Rule 16 in scheme 0, field by field, however many presses.
    let mut e = eng_k18(30, 0);
    let before = typ(&mut e, "su3");
    for _ in 0..4 {
        let o = up(&mut e);
        assert!(o == before && o.handled && o.commit.is_empty());
    }
}

#[test]
fn k18_three_presses_swap_third_then_second_then_open_with_the_shown_first() {
    let l = singles(30);
    let mut e = eng_k18(30, 1);
    assert_eq!(typ(&mut e, "su3").preedit, l[0]);
    let o = up(&mut e);
    assert!(o.handled && o.commit.is_empty() && o.selected.is_none() && o.preedit == l[2], "1st: the 3rd item of [shown, rest]");
    let o = up(&mut e);
    assert!(o.selected.is_none() && o.preedit == l[1], "2nd: the 2nd item");
    let o = up(&mut e);
    assert!(opened_on(&o, &l[1]) && o.preedit == l[1], "3rd: the window, the shown character first");
    // The others keep the lexicon order behind it.
    let full = whole_list(&mut e, o);
    let rest: Vec<String> = l.iter().filter(|w| **w != l[1]).cloned().collect();
    assert!(full.len() == l.len() && full[0] == l[1] && full[1..] == rest[..], "the rest keep their order");
    // Back on the first page (Space after the last page), a 4th Up is K13: the last item of the last page.
    kk(&mut e, KeyKind::Space);
    let o = up(&mut e);
    assert!(o.selected.is_some() && at(&o) == l.len() - 1, "4th: K13");
}

#[test]
fn k18_a_shown_character_that_is_not_the_first_single() {
    // Pick the 6th single first: the base is [it, the rest in order], so the presses take the 2nd and 1st singles of the lexicon.
    let l = singles(30);
    let mut e = eng_k18(30, 1);
    open_win(&mut e);
    let o = k(&mut e, Key::ch('6', 0));
    assert!(o.selected.is_none() && o.preedit == l[5]);
    assert!(up(&mut e).preedit == l[1], "1st: base [l5, l0, l1, ...][2]");
    assert!(up(&mut e).preedit == l[0], "2nd: base[1]");
    assert!(opened_on(&up(&mut e), &l[0]), "3rd: the shown one first");
}

#[test]
fn k18_short_lists() {
    // Two singles: the first press takes the 2nd, the second opens. One single: the first press opens.
    let l = singles(2);
    let mut e = eng_k18(2, 1);
    typ(&mut e, "su3");
    assert!(up(&mut e).preedit == l[1]);
    assert!(opened_on(&up(&mut e), &l[1]));
    let mut e = eng_k18(1, 1);
    typ(&mut e, "su3");
    assert!(opened_on(&up(&mut e), &singles(1)[0]));
}

#[test]
fn k18_only_the_character_before_the_cursor_changes() {
    let l = singles(30);
    // At the end of 我 + ㄋㄧˇ.
    let mut e = eng_k18(30, 1);
    typ(&mut e, "ji3su3");
    assert_eq!(up(&mut e).preedit, format!("我{}", l[2]));
    // In the middle: ㄋㄧˇ ㄋㄧˇ, cursor between them.
    let mut e = eng_k18(30, 1);
    let shown = typ(&mut e, "su3su3").preedit;
    kk(&mut e, KeyKind::Left);
    let o = up(&mut e);
    let second: String = shown.chars().nth(1).unwrap().to_string();
    assert_eq!(o.preedit, format!("{}{second}", l[2]));
    assert_eq!(o.cursor_utf16, 1);
}

#[test]
fn k18_ignored_like_rule_16() {
    // Cursor at 0; punctuation (Ctrl+, in scheme 1) before the cursor; a shown character that is not one of the syllable's singles (the 小 of 大小 over
    // ㄉㄚˋ). Each: the output is the one before the key, field by field. A syllable with no single at all cannot be typed: one that only words have
    // (ㄇㄚ in 媽媽) is not accepted (docs/spec/keys-and-composition.md §3.2), checked here too.
    let mut e = eng_k18(30, 1);
    assert_eq!(typ(&mut e, "a8 ").preedit, "ㄇㄚ", "not accepted: still unfinished");
    let mut cases: Vec<(&str, Engine, Output)> = Vec::new();
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    let o = kk(&mut e, KeyKind::Home);
    cases.push(("cursor 0", e, o));
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    let o = k(&mut e, ctl(','));
    cases.push(("punctuation", e, o));
    let mut e = eng_k18(30, 1);
    let o = typ(&mut e, "284284");
    assert_eq!(o.preedit, "大小");
    cases.push(("not a single", e, o));
    for (name, mut e, before) in cases {
        let o = up(&mut e);
        assert!(o == before && o.handled, "{name}");
        assert!(up(&mut e) == before, "{name}, again");
    }
}

#[test]
fn k18_a_key_in_between_starts_a_new_run_except_rule_1() {
    let l = singles(30);
    // Up, (Left Right | Down Esc), Up, Up: the run starts again from [l2, l0, l1, ...], so the last Up swaps (to l0) instead of opening.
    for between in [vec![kn(KeyKind::Left), kn(KeyKind::Right)], vec![kn(KeyKind::Down), kn(KeyKind::Esc)]] {
        let mut e = eng_k18(30, 1);
        typ(&mut e, "su3");
        assert!(up(&mut e).preedit == l[2]);
        run(&mut e, &between);
        assert!(up(&mut e).preedit == l[1]);
        let o = up(&mut e);
        assert!(o.selected.is_none() && o.preedit == l[0], "a new run, not the 3rd press");
    }
    // After the 3rd press opened the window and Esc closed it, Up starts a new run (a swap, not K13).
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    presses(&mut e, 3, KeyKind::Up);
    kk(&mut e, KeyKind::Esc);
    let o = up(&mut e);
    assert!(o.selected.is_none() && o.preedit == l[2], "base [l1, l0, l2, ...][2]");
    // A rule 1 key (Ctrl+A) changes nothing: the third Up still opens.
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    up(&mut e);
    assert!(!k(&mut e, ctl('a')).handled);
    up(&mut e);
    assert!(opened_on(&up(&mut e), &l[1]));
}

#[test]
fn k18_calls_that_are_not_keys() {
    let l = singles(30);
    // set_profile changes neither the syllables, the cursor nor the shown character: the run goes on, and the third Up opens.
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    up(&mut e);
    e.set_profile(core::lm::Profile::Formal).unwrap();
    assert!(up(&mut e).preedit == l[1]);
    assert!(opened_on(&up(&mut e), &l[1]));
    // reset and the same syllable typed again: the shown character is not the one the last press put there, so a new run.
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    up(&mut e);
    e.reset(ResetMode::Discard);
    typ(&mut e, "su3");
    assert!(up(&mut e).preedit == l[2], "a new run");
    assert!(up(&mut e).preedit == l[1]);
    assert!(opened_on(&up(&mut e), &l[1]));
}

#[test]
fn k18_down_then_esc_then_up_is_up() {
    let mut a = eng_k18(30, 1);
    typ(&mut a, "su3");
    let direct = up(&mut a);
    let mut b = eng_k18(30, 1);
    typ(&mut b, "su3");
    kk(&mut b, KeyKind::Down);
    kk(&mut b, KeyKind::Esc);
    assert!(up(&mut b) == direct);
}

#[test]
fn k18_down_opens_with_the_shown_item_first() {
    let l = singles(30);
    // After one Up the window starts with the shown character, selected (rule 15d).
    let mut e = eng_k18(30, 1);
    typ(&mut e, "su3");
    up(&mut e);
    assert!(opened_on(&kk(&mut e, KeyKind::Down), &l[2]));
    // Scheme 0: the 3rd single picked through the window, then Down keeps the lexicon order.
    let mut e = eng_k18(30, 0);
    open_win(&mut e);
    assert!(k(&mut e, Key::ch('3', 0)).preedit == l[2]);
    assert!(opened_on(&kk(&mut e, KeyKind::Down), &l[0]), "scheme 0: the lexicon order");
    // Two syllables under scheme 1: Home + Down anchors at 0 (甲乙 is first and selected; pick 丙丁, cursor moves to 2);
    // Home + Down again starts with 丙丁, 甲乙 behind it; End + Down at sentence end lists only the last unit [1..2).
    let mut e = eng_k18(30, 1);
    assert_eq!(typ(&mut e, "su3ji3").preedit, "甲乙");
    kk(&mut e, KeyKind::Home);
    let o = kk(&mut e, KeyKind::Down);
    assert!(opened_on(&o, "甲乙") && o.candidates.get(1).map(String::as_str) == Some("丙丁"));
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (0, 2));
    let picked = k(&mut e, Key::ch('2', 0));
    assert_eq!(picked.preedit, "丙丁");
    assert_eq!(picked.cursor_utf16, 2);
    kk(&mut e, KeyKind::Home);
    let o = kk(&mut e, KeyKind::Down);
    assert!(opened_on(&o, "丙丁") && o.candidates.get(1).map(String::as_str) == Some("甲乙"));
    kk(&mut e, KeyKind::Esc);
    kk(&mut e, KeyKind::End);
    let o = kk(&mut e, KeyKind::Down);
    assert_eq!(o.candidates, vec!["我"]);
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (1, 1));
}

/// Issue #552: under key scheme 1 (forward selection), the closed state already highlights the decoded word at
/// `min(cursor, len - 1)` so moving the caret between words aligns pre-selection highlight with the right-hand
/// candidate target. At the end of a multi-character word, opening the window still changes nothing but
/// `active_span` (from the whole word to its last unit), so a shell must not take equal text and caret for
/// "nothing to draw".
#[test]
fn opening_the_window_moves_the_active_span_to_what_the_window_lists() {
    // Between two single-character words (`ji3|su3`): closed active_span already aligns with the right-hand unit.
    let mut e = eng(3, Some(1));
    typ(&mut e, "ji3su3");
    let closed = kk(&mut e, KeyKind::Left);
    assert_eq!((closed.cursor_utf16, closed.selected), (1, None));
    assert_eq!((closed.active_span_utf16_start, closed.active_span_utf16_len), (1, 1));
    let open = kk(&mut e, KeyKind::Down);
    assert_eq!(open.candidates, list_of(&lex(3)), "the window lists the unit right of the caret");
    assert_eq!((open.active_span_utf16_start, open.active_span_utf16_len), (1, 1));
    assert!(open.preedit == closed.preedit && open.cursor_utf16 == closed.cursor_utf16);
    let back = kk(&mut e, KeyKind::Esc);
    assert_eq!((back.active_span_utf16_start, back.active_span_utf16_len), (1, 1));
    assert!(back.preedit == closed.preedit && back.cursor_utf16 == closed.cursor_utf16);

    // Between two multi-character words (`他很|喜歡`): closed active_span highlights `喜歡` (2, 2), matching Down.
    let mut w = eng_win_fix_e(1);
    typ(&mut w, "w8 cp3vu3cj0 ");
    presses(&mut w, 2, KeyKind::Left);
    let mid_closed = kk(&mut w, KeyKind::Right); // cursor 3 (`他很喜|歡`), then Left back to cursor 2 (`他很|喜歡`)
    assert_eq!((mid_closed.cursor_utf16, mid_closed.active_span_utf16_start, mid_closed.active_span_utf16_len), (3, 2, 2));
    let mid_closed = kk(&mut w, KeyKind::Left);
    assert_eq!((mid_closed.cursor_utf16, mid_closed.selected), (2, None));
    assert_eq!((mid_closed.active_span_utf16_start, mid_closed.active_span_utf16_len), (2, 2));
    let mid_open = kk(&mut w, KeyKind::Down);
    assert_eq!((mid_open.active_span_utf16_start, mid_open.active_span_utf16_len), (2, 2));
    let mid_back = kk(&mut w, KeyKind::Esc);
    assert_eq!((mid_back.active_span_utf16_start, mid_back.active_span_utf16_len), (2, 2));

    // At sentence end (`他很喜歡|`): closed highlights the decoded word `喜歡` (2, 2), while Down narrows to
    // the last character `歡` (3, 1) with equal preedit and cursor_utf16, and Esc restores (2, 2).
    let end_closed = kk(&mut w, KeyKind::End);
    assert_eq!((end_closed.cursor_utf16, end_closed.selected), (4, None));
    assert_eq!((end_closed.active_span_utf16_start, end_closed.active_span_utf16_len), (2, 2));
    let end_open = kk(&mut w, KeyKind::Down);
    assert_eq!((end_open.active_span_utf16_start, end_open.active_span_utf16_len), (3, 1));
    assert!(end_open.preedit == end_closed.preedit && end_open.cursor_utf16 == end_closed.cursor_utf16);
    let end_back = kk(&mut w, KeyKind::Esc);
    assert_eq!((end_back.active_span_utf16_start, end_back.active_span_utf16_len), (2, 2));
    assert!(end_back.preedit == end_closed.preedit && end_back.cursor_utf16 == end_closed.cursor_utf16);
}

#[test]
fn k19_shift_enter_in_a_composition() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let base = base_of(&mut e);
        let o = k(&mut e, with_mod(KeyKind::Enter, MOD_SHIFT));
        assert!(o.commit == base && o.preedit.is_empty(), "the composition is sent as it is");
        assert!(o.handled == (scheme == 1), "19a passes the line break on; K19 does not");
    }
}

// ---------- any state ----------

#[test]
fn k11_ctrl_comma_and_period() {
    for scheme in SCHEMES {
        for (key, mark) in [(',', '，'), ('.', '。'), (';', '；'), ('\'', '、'), ('[', '【'), (']', '】')] {
            // S0
            let mut e = eng(30, Some(scheme));
            let o = k(&mut e, ctl(key));
            if scheme == 0 {
                assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "rule 1 Ctrl+{key}");
            } else {
                assert!(o.handled && o.commit.is_empty() && o.preedit == mark.to_string(), "K11 in S0 Ctrl+{key}");
            }
            // S1: the unfinished syllable goes.
            let mut e = eng(30, Some(scheme));
            let before = typ(&mut e, "s");
            let o = k(&mut e, ctl(key));
            if scheme == 0 {
                assert!(!o.handled && o == Output { handled: false, ..before.clone() }, "rule 1 Ctrl+{key} changes nothing");
            } else {
                assert!(o.handled && o.preedit == mark.to_string(), "K11 in S1 Ctrl+{key}");
            }
            // S2: after the composition.
            let mut e = eng(30, Some(scheme));
            let base = base_of(&mut e);
            let o = k(&mut e, ctl(key));
            if scheme == 0 {
                assert!(!o.handled && o.preedit == base, "rule 1 Ctrl+{key}");
            } else {
                assert!(o.handled && o.preedit == format!("{base}{mark}"), "K11 in S2 Ctrl+{key}");
            }
            // S3: the window closes first.
            let mut e = eng(30, Some(scheme));
            let w = open_win(&mut e);
            let base = w.preedit.clone();
            let o = k(&mut e, ctl(key));
            if scheme == 0 {
                assert!(!o.handled && o.candidates == w.candidates && o.selected == Some(0), "rule 1 Ctrl+{key}: the window stays");
            } else {
                assert!(o.handled && o.selected.is_none() && o.preedit == format!("{base}{mark}"), "K11 in S3 Ctrl+{key}");
            }
        }
    }
    // Ctrl+\ inserts 、 in scheme 0 (S0..S3), and passes through in scheme 1 (S0..S3).
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let o = k(&mut e, ctl('\\'));
        if scheme == 0 {
            assert!(o.handled && o.preedit == "、");
        } else {
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty());
        }
        let mut e = eng(30, Some(scheme));
        let before = typ(&mut e, "s");
        let o = k(&mut e, ctl('\\'));
        if scheme == 0 {
            assert!(o.handled && o.preedit == "、");
        } else {
            assert!(!o.handled && o == Output { handled: false, ..before });
        }
        let mut e = eng(30, Some(scheme));
        let base = base_of(&mut e);
        let o = k(&mut e, ctl('\\'));
        if scheme == 0 {
            assert!(o.handled && o.preedit == format!("{base}、"));
        } else {
            assert!(!o.handled && o.preedit == base);
        }
        let mut e = eng(30, Some(scheme));
        let w = open_win(&mut e);
        let base = w.preedit.clone();
        let o = k(&mut e, ctl('\\'));
        if scheme == 0 {
            assert!(o.handled && o.selected.is_none() && o.preedit == format!("{base}、"));
        } else {
            assert!(!o.handled && o.candidates == w.candidates && o.selected == Some(0));
        }
    }
    // All remaining 14 Ctrl+<key> (and Ctrl+a, Ctrl+Shift+,) pass through in scheme 1 across S0..S3.
    let inactive = ['/', '`', '-', '=', '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', 'a'];
    for ch in inactive {
        let mut e = eng(30, Some(1));
        assert!(!k(&mut e, ctl(ch)).handled, "S0 Ctrl+{ch}");
        let mut e = eng(30, Some(1));
        let s1 = typ(&mut e, "s");
        let o = k(&mut e, ctl(ch));
        assert!(!o.handled && o == Output { handled: false, ..s1 }, "S1 Ctrl+{ch}");
        let mut e = eng(30, Some(1));
        let s2 = typ(&mut e, "su3");
        let o = k(&mut e, ctl(ch));
        assert!(!o.handled && o == Output { handled: false, ..s2 }, "S2 Ctrl+{ch}");
        let mut e = eng(30, Some(1));
        let w = open_win(&mut e);
        let o = k(&mut e, ctl(ch));
        assert!(!o.handled && o.candidates == w.candidates && o.selected == Some(0), "S3 Ctrl+{ch}");
    }
    let mut e = eng(30, Some(1));
    let before = typ(&mut e, "su3");
    assert!(!k(&mut e, Key::ch(',', MOD_CONTROL | MOD_SHIFT)).handled && k(&mut e, ctl('a')).preedit == before.preedit);
}

#[test]
fn rule_2m_all_plain_and_shifted_symbols_and_mac_preserved() {
    const MS_SHIFT: [(char, char); 21] = [
        ('\'', '"'), (',', '<'), ('-', '_'), ('.', '>'), ('/', '?'),
        ('0', ')'), ('1', '!'), ('2', '@'), ('3', '#'), ('4', '$'),
        ('5', '%'), ('6', '^'), ('7', '&'), ('8', '*'), ('9', '('),
        (';', ':'), ('=', '+'), ('[', '{'), ('\\', '|'), (']', '}'),
        ('`', '~'),
    ];
    const MS_PLAIN: [char; 5] = ['[', ']', '\\', '\'', '='];

    // Scheme 1: all 21 Shift+<symbol> and 6 plain symbol keys follow Rule 2m in S0/S1/S2/S3,
    // even if punct_layout=1 or half_punct_mask=ALL is set.
    for (punct_layout, hp_mask) in [(0, 0), (1, HALF_PUNCT_ALL_MASK)] {
        for (ch, ascii, is_shift) in MS_SHIFT.iter().map(|&(k, a)| (k, a, true)).chain(MS_PLAIN.iter().map(|&k| (k, k, false))) {
            let key = if is_shift { sh(ch) } else { Key::ch(ch, 0) };
            // S0: passthrough.
            let mut e = eng(30, Some(1));
            e.set_punct_layout(punct_layout).unwrap();
            e.set_half_punct(hp_mask).unwrap();
            let o = k(&mut e, key);
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "scheme 1 S0 {ch} shift={is_shift}");
            // S1: pending dropped, half-width ASCII committed.
            let mut e = eng(30, Some(1));
            e.set_punct_layout(punct_layout).unwrap();
            e.set_half_punct(hp_mask).unwrap();
            typ(&mut e, "s");
            let o = k(&mut e, key);
            assert!(o.handled && o.commit == ascii.to_string() && o.preedit.is_empty(), "scheme 1 S1 {ch} shift={is_shift}");
            // S2: inserted as half-width unit at cursor.
            let mut e = eng(30, Some(1));
            e.set_punct_layout(punct_layout).unwrap();
            e.set_half_punct(hp_mask).unwrap();
            let base = base_of(&mut e);
            let o = k(&mut e, key);
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{ascii}"), "scheme 1 S2 {ch} shift={is_shift}");
            // S3: eaten, window stays open.
            let mut e = eng(30, Some(1));
            e.set_punct_layout(punct_layout).unwrap();
            e.set_half_punct(hp_mask).unwrap();
            let w = open_win(&mut e);
            let o = k(&mut e, key);
            assert!(o == w, "scheme 1 S3 {ch} shift={is_shift} eats & keeps window open");
        }
    }

    // Scheme 1 ETen: plain ' and = stay Zhuyin (ㄘ, ㄦ), [ ] \ take Rule 2m, and plain ` opens the Rule 2b backtick leader.
    for (ch, zh) in [('\'', "ㄘ"), ('=', "ㄦ")] {
        let mut e = Engine::with_lexicon(lex(30), Layout::Eten);
        e.set_key_scheme(1).unwrap();
        let o = k(&mut e, Key::ch(ch, 0));
        assert!(o.handled && o.preedit == zh, "ETen scheme 1 plain {ch} stays Zhuyin");
    }
    for ch in ['[', ']', '\\'] {
        let mut e = Engine::with_lexicon(lex(30), Layout::Eten);
        e.set_key_scheme(1).unwrap();
        let o = k(&mut e, Key::ch(ch, 0));
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "ETen scheme 1 plain {ch} passes through in S0");
    }
    {
        let mut e = Engine::with_lexicon(lex(30), Layout::Eten);
        e.set_key_scheme(1).unwrap();
        let o = k(&mut e, Key::ch('`', 0));
        assert!(o.handled && o.commit.is_empty() && o.preedit == "`", "ETen scheme 1 plain ` enters Rule 2b leader");
    }

    // Scheme 0 (Mac): full-width punctuation across PunctLayout 0/1 and HalfPunctMask remains untouched.
    let mac_shift0 = [
        (',', '，'), ('.', '。'), ('/', '？'), ('1', '！'), (';', '：'),
        ('[', '『'), (']', '』'), ('9', '（'), ('0', '）'), ('`', '～'),
        ('\\', '｜'), ('\'', '“'), ('=', '＋'),
    ];
    let mac_plain0 = [('[', '「'), (']', '」'), ('\\', '、'), ('\'', '‘'), ('=', '＝'), ('`', '·')];
    for (ch, full) in mac_shift0 {
        let mut e = eng(30, Some(0));
        let o = k(&mut e, sh(ch));
        assert!(o.handled && o.preedit == full.to_string(), "Mac layout 0 Shift+{ch}");
    }
    for (ch, full) in mac_plain0 {
        let mut e = eng(30, Some(0));
        let o = k(&mut e, Key::ch(ch, 0));
        assert!(o.handled && o.preedit == full.to_string(), "Mac layout 0 plain {ch}");
    }
    let mut e1 = eng(30, Some(0));
    e1.set_punct_layout(1).unwrap();
    assert_eq!(k(&mut e1, Key::ch('\'', 0)).preedit, "、");
    e1.reset(ResetMode::Discard);
    assert_eq!(k(&mut e1, sh('\'')).preedit, "；");
    e1.reset(ResetMode::Discard);
    assert_eq!(k(&mut e1, Key::ch('\\', 0)).preedit, "＼");
    e1.reset(ResetMode::Discard);
    assert_eq!(k(&mut e1, sh('2')).preedit, "＠");
}

#[test]
fn scheme_1_punctuation_shortcuts_and_candidates() {
    let custom_table = concat!(
        "，\t〈\t《\t︿\t︽\n",
        "。\t．\t〉\t》\t﹀\t︾\t……\t⋯⋯\t…\n",
        "：\t；\n",
        "、\t＼\t／\t——\t—\n",
        "【\t「\t『\t（\t《\t〔\t｛\t〈\t〖\n",
        "】\t」\t』\t）\t》\t〕\t｝\t〉\t〗\n",
        "；\t：\n",
        "｛\t（\t「\t『\t【\t《\t〔\t〈\n",
        "｝\t）\t」\t』\t】\t》\t〕\t〉\n",
    );
    let ctls = |c: char| Key::ch(c, MOD_CONTROL | MOD_SHIFT);

    // 1. Scheme 1 built-in defaults (without set_punctuation): DEFAULT_PUNCT + MS_DEFAULT_PUNCT expand on Down.
    let mut e_def = eng(30, Some(1));
    for (key, mark, want_head_alts) in [
        (ctl(','), "，", &["，", "〈", "《", "︿", "︽"][..]),
        (ctl('.'), "。", &["。", "．", "〉", "》", "﹀", "︾"][..]),
        (ctl(';'), "；", &["；", "："][..]),
        (ctl('\''), "、", &["、", "＼", "／"][..]),
        (ctl('['), "【", &["【", "「", "『", "（", "《", "〔", "｛", "〈", "〖"][..]),
        (ctl(']'), "】", &["】", "」", "』", "）", "》", "〕", "｝", "〉", "〗"][..]),
        (ctls('1'), "！", &["！"][..]),
        (ctls('/'), "？", &["？"][..]),
        (ctls(';'), "：", &["：", "；"][..]),
        (ctls('['), "｛", &["｛", "（", "「", "『", "【", "《", "〔", "〈"][..]),
        (ctls(']'), "｝", &["｝", "）", "」", "』", "】", "》", "〕", "〉"][..]),
    ] {
        e_def.reset(ResetMode::Discard);
        let ins = k(&mut e_def, key);
        assert!(ins.handled && ins.preedit == mark, "scheme 1 inserts {mark}");
        let d = kk(&mut e_def, KeyKind::Down);
        assert_eq!(d.candidates, want_head_alts, "scheme 1 built-in Down candidates for {mark}");
    }

    // 2. Ctrl+Shift+<symbol> works across S0, S1 (drops pending), S2 (appends), S3 (closes window & appends);
    //    unmapped Ctrl+Shift keys pass through in S0.
    for (c, mark) in [('1', "！"), ('/', "？"), (';', "："), ('[', "｛"), (']', "｝")] {
        let mut e = eng(30, Some(1));
        k(&mut e, Key::ch('s', 0)); // S1 pending ㄋ
        let o1 = k(&mut e, ctls(c));
        assert!(o1.handled && o1.preedit == mark, "S1 Ctrl+Shift+{c} drops pending and inserts {mark}");

        e.reset(ResetMode::Discard);
        let syl = base_of(&mut e);
        let o2 = k(&mut e, ctls(c));
        assert!(o2.handled && o2.preedit == format!("{syl}{mark}"), "S2 Ctrl+Shift+{c} appends {mark}");

        e.reset(ResetMode::Discard);
        open_win(&mut e);
        let o3 = k(&mut e, ctls(c));
        assert!(o3.handled && o3.selected.is_none() && o3.preedit.ends_with(mark), "S3 Ctrl+Shift+{c} closes window and appends {mark}");
    }
    let mut e_pass = eng(30, Some(1));
    for c in ['`', '2', '3', '9', '0', '-', '=', '\\', '\'', ',', '.'] {
        let o = k(&mut e_pass, ctls(c));
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "S0 unmapped Ctrl+Shift+{c} passes through");
    }

    // 3. Scheme 1 with custom Windows table reaches ALL 19 everyday Taiwan marks (，。、；：？！「」『』（）【】《》—…) within page 1.
    let mut e_win = eng(30, Some(1));
    assert!(e_win.set_punctuation(custom_table));
    for (key, target) in [
        (ctl(','), "，"),
        (ctl('.'), "。"),
        (ctl('\''), "、"),
        (ctl(';'), "；"),
        (ctls(';'), "："),
        (ctls('/'), "？"),
        (ctls('1'), "！"),
        (ctl('['), "【"),
        (ctl(']'), "】"),
        (ctl('['), "「"),
        (ctl(']'), "」"),
        (ctl('['), "『"),
        (ctl(']'), "』"),
        (ctl('['), "（"),
        (ctl(']'), "）"),
        (ctl('['), "《"),
        (ctl(']'), "》"),
        (ctl('\''), "—"),
        (ctl('.'), "…"),
    ] {
        e_win.reset(ResetMode::Discard);
        k(&mut e_win, key);
        let d = kk(&mut e_win, KeyKind::Down);
        let pos = d.candidates.iter().position(|w| w == target).unwrap_or_else(|| panic!("missing {target} in {:?}", d.candidates));
        assert!(pos < 9, "{target} must fit on page 1");
        let pick = k(&mut e_win, Key::ch(char::from_digit((pos + 1) as u32, 10).unwrap(), 0));
        assert!(pick.selected.is_none() && pick.preedit == target);
        assert_eq!(kk(&mut e_win, KeyKind::Enter).commit, target);
    }

    // 3b. Reopening punctuation candidates in scheme 1 puts the currently shown mark first (`shown_first`, rule 15d)
    //     while retaining the original typed mark in the list.
    e_win.reset(ResetMode::Discard);
    k(&mut e_win, ctl('.'));
    let _ = kk(&mut e_win, KeyKind::Down);
    let picked = k(&mut e_win, Key::ch('9', 0));
    assert_eq!(picked.preedit, "…");
    let reopened = kk(&mut e_win, KeyKind::Down);
    assert_eq!(reopened.candidates.first().map(String::as_str), Some("…"));
    assert_eq!(reopened.selected, Some(0));
    assert!(reopened.candidates.iter().any(|w| w == "。"));

    // 4. Rule 2m half-width ASCII marks in S2 still list ONLY themselves on Down (no half-to-full expansion in scheme 1),
    //    even if a caller installs a custom table containing an ASCII key like "?\t？\n"; full-width Ctrl+Shift+/ still looks up the table.
    let mut e_half = eng(30, Some(1));
    assert!(e_half.set_punctuation("?\t？\n？\t⁈\t⁉\n"));
    base_of(&mut e_half);
    let _ = k(&mut e_half, sh('/')); // '?' in S2
    let d_half = kk(&mut e_half, KeyKind::Down);
    assert_eq!(d_half.candidates, vec!["?"]);
    e_half.reset(ResetMode::Discard);
    let _ = k(&mut e_half, ctls('/')); // '？' full-width via Ctrl+Shift+/
    let d_full = kk(&mut e_half, KeyKind::Down);
    assert_eq!(d_full.candidates, vec!["？", "⁈", "⁉"]);

    // 5. Scheme 0 (Mac): DEFAULT_PUNCT (strictly 10 rows) and set_punctuation remain 100% unchanged!
    //    Specifically verify `Option+;` (rule 1o -> `；`) and `punct_layout == 1` `Shift+'` (`；`) without
    //    `set_punctuation` STILL list ONLY `["；"]` (MS_DEFAULT_PUNCT must NEVER leak into scheme 0).
    let mut m_def = eng(30, Some(0));
    k(&mut m_def, sh('.'));
    assert_eq!(kk(&mut m_def, KeyKind::Down).candidates, vec!["。", "．", "〉", "》", "﹀", "︾"]);

    m_def.reset(ResetMode::Discard);
    k(&mut m_def, Key::ch(';', MOD_OPTION));
    assert_eq!(kk(&mut m_def, KeyKind::Down).candidates, vec!["；"], "scheme 0 Option+; must not see MS_DEFAULT_PUNCT");

    m_def.reset(ResetMode::Discard);
    m_def.set_punct_layout(1).unwrap();
    k(&mut m_def, sh('\''));
    assert_eq!(kk(&mut m_def, KeyKind::Down).candidates, vec!["；"], "scheme 0 punct_layout=1 Shift+' must not see MS_DEFAULT_PUNCT");

    let mut m_tbl = eng(30, Some(0));
    assert!(m_tbl.set_punctuation("。\t．\t……\t⋯⋯\n、\t——\n～\t——\n"));
    k(&mut m_tbl, sh('.'));
    assert_eq!(kk(&mut m_tbl, KeyKind::Down).candidates, vec!["。", "．", "……", "⋯⋯"]);
    assert_eq!(k(&mut m_tbl, Key::ch('3', 0)).preedit, "……");
}

#[test]
fn scheme_1_backtick_leader_matrix_and_states() {
    let plain_42: [(char, &str); 21] = [
        ('`', "‵"),
        ('1', "１"), ('2', "２"), ('3', "３"), ('4', "４"), ('5', "５"),
        ('6', "６"), ('7', "７"), ('8', "８"), ('9', "９"), ('0', "０"),
        ('-', "－"), ('=', "＝"), ('[', "［"), (']', "］"), ('\\', "＼"),
        (';', "；"), ('\'', "、"), (',', "，"), ('.', "。"), ('/', "／"),
    ];
    let shift_42: [(char, &str); 21] = [
        ('`', "～"),
        ('1', "！"), ('2', "＠"), ('3', "＃"), ('4', "＄"), ('5', "％"),
        ('6', "︿"), ('7', "＆"), ('8', "＊"), ('9', "（"), ('0', "）"),
        ('-', "＿"), ('=', "＋"), ('[', "｛"), (']', "｝"), ('\\', "｜"),
        (';', "："), ('\'', "＂"), (',', "＜"), ('.', "＞"), ('/', "？"),
    ];

    // 1. All 42 measured follow-up keys in S0 (21 plain + 21 Shift) insert full-width marks into composition.
    for (ch, want) in plain_42 {
        let mut e = eng(30, Some(1));
        let lead = k(&mut e, Key::ch('`', 0));
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "`" && lead.cursor_utf16 == 1 && lead.active_span_utf16_start == 0 && lead.active_span_utf16_len == 1, "S0 plain `{ch} leader");
        let o = k(&mut e, Key::ch(ch, 0));
        assert!(o.handled && o.commit.is_empty() && o.preedit == want, "S0 `{ch} -> {want}");
        assert_eq!(kk(&mut e, KeyKind::Enter).commit, want);
    }
    for (ch, want) in shift_42 {
        let mut e = eng(30, Some(1));
        let lead = k(&mut e, Key::ch('`', 0));
        assert!(lead.handled && lead.preedit == "`");
        let o = k(&mut e, sh(ch));
        assert!(o.handled && o.commit.is_empty() && o.preedit == want, "S0 `Shift+{ch} -> {want}");
        assert_eq!(kk(&mut e, KeyKind::Enter).commit, want);
    }

    // 2. S0 control keys while leader is open: Enter/Shift+Enter commit literal `; Esc/BS cancel;
    //    Space/Tab/arrows/Home/End/Delete/letters are eaten no-op; Ctrl+, drops leader and inserts `，`;
    //    double backtick (` `) inserts `‵` and exits leader so `,` types Zhuyin `ㄝ`.
    for enter_key in [Key::new(KeyKind::Enter), Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }] {
        let mut e = eng(30, Some(1));
        let _ = k(&mut e, Key::ch('`', 0));
        let o = k(&mut e, enter_key);
        assert!(o.handled && o.preedit.is_empty() && o.commit == "`", "S0 backtick + Enter/Shift+Enter commits literal `");
    }
    for (cancel, label) in [(KeyKind::Esc, "Esc"), (KeyKind::Backspace, "BS")] {
        let mut e = eng(30, Some(1));
        let _ = k(&mut e, Key::ch('`', 0));
        let o = kk(&mut e, cancel);
        assert!(o.handled && o.preedit.is_empty() && o.commit.is_empty(), "S0 backtick + {label} cancels cleanly");
    }
    {
        let mut e = eng(30, Some(1));
        let _ = k(&mut e, Key::ch('`', 0));
        for noop in [
            Key::new(KeyKind::Space), Key::new(KeyKind::Tab),
            Key::new(KeyKind::Up), Key::new(KeyKind::Down),
            Key::new(KeyKind::Left), Key::new(KeyKind::Right),
            Key::new(KeyKind::Home), Key::new(KeyKind::End), Key::new(KeyKind::Delete),
            Key::ch('a', 0), Key::ch('u', 0), sh('a'),
        ] {
            let o = k(&mut e, noop);
            assert!(o.handled && o.commit.is_empty() && o.preedit == "`" && o.candidates.is_empty(), "S0 backtick no-op keeps leader");
        }
        let c = k(&mut e, ctl(','));
        assert!(c.handled && c.commit.is_empty() && c.preedit == "，", "Ctrl+, drops leader and inserts ，");
    }
    {
        let mut e = eng(30, Some(1));
        let _ = k(&mut e, Key::ch('`', 0));
        let d = k(&mut e, Key::ch('`', 0));
        assert_eq!(d.preedit, "‵");
        let after = k(&mut e, Key::ch(',', 0));
        assert_eq!(after.preedit, "‵ㄝ", "double backtick exits leader so `,` is Zhuyin ㄝ");
    }

    // 3. S1 (pending `s` = ㄋ, plus `drun_is_s1()` `1` = ㄅ with English mixing on): ` drops pending & enters leader.
    {
        let mut e = eng(30, Some(1));
        let _ = k(&mut e, Key::ch('s', 0));
        let lead = k(&mut e, Key::ch('`', 0));
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "`");
        let out = k(&mut e, Key::ch(',', 0));
        assert!(out.handled && out.commit.is_empty() && out.preedit == "，");
    }
    {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        e.set_key_scheme(1).unwrap();
        e.set_english(true).unwrap();
        // `1` alone is `drun_is_s1()` showing unfinished `ㄅ` (no digits yet).
        let p = k(&mut e, Key::ch('1', 0));
        assert_eq!(p.preedit, "ㄅ");
        let lead = k(&mut e, Key::ch('`', 0));
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "`", "drun_is_s1 + ` drops ㄅ and opens leader");
        assert_eq!(k(&mut e, Key::ch(',', 0)).preedit, "，");
        // Real digit run `1 0` (not `drun_is_s1`): ` settles `"10"` as digit tokens then opens leader -> `10` -> `10，`.
        e.reset(ResetMode::Discard);
        let _ = k(&mut e, Key::ch('1', 0));
        let _ = k(&mut e, Key::ch('0', 0));
        let lead_d = k(&mut e, Key::ch('`', 0));
        assert!(lead_d.handled && lead_d.commit.is_empty() && lead_d.preedit == "10`", "digit run settles 10 then opens leader");
        assert_eq!(k(&mut e, Key::ch(',', 0)).preedit, "10，");
        // Open English run `Shift+a` (`A`): ` settles `A` as English token then opens leader -> `A` -> `A，`.
        e.reset(ResetMode::Discard);
        let _ = k(&mut e, sh('a'));
        let lead_e = k(&mut e, Key::ch('`', 0));
        assert!(lead_e.handled && lead_e.commit.is_empty() && lead_e.preedit == "A`", "English run settles A then opens leader");
        assert_eq!(k(&mut e, Key::ch(',', 0)).preedit, "A，");
    }

    // 4. S2 end, mid-cursor, Backspace/Esc cancel keeping S2, Enter committing S2+`, and 31-unit cap.
    {
        let mut e = eng(30, Some(1));
        let base = base_of(&mut e);
        let lead = k(&mut e, Key::ch('`', 0));
        assert_eq!(lead.preedit, format!("{base}`"));
        assert_eq!(k(&mut e, Key::ch(',', 0)).preedit, format!("{base}，"));
    }
    for (cancel, label) in [(KeyKind::Backspace, "BS"), (KeyKind::Esc, "Esc")] {
        let mut e = eng(30, Some(1));
        let base = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        let o = kk(&mut e, cancel);
        assert!(o.handled && o.commit.is_empty() && o.preedit == base, "S2 + ` + {label} keeps composition");
    }
    {
        let mut e = eng(30, Some(1));
        let base = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        let o = kk(&mut e, KeyKind::Enter);
        assert!(o.handled && o.preedit.is_empty() && o.commit == format!("{base}`"));
    }
    {
        let mut e = eng(30, Some(1));
        let w1 = base_of(&mut e);
        let w2 = typ(&mut e, "ji3").preedit.strip_prefix(&w1).unwrap().to_string();
        let _ = kk(&mut e, KeyKind::Left);
        let lead = k(&mut e, Key::ch('`', 0));
        assert_eq!(lead.preedit, format!("{w1}`{w2}"));
        let o = k(&mut e, Key::ch(',', 0));
        assert_eq!(o.preedit, format!("{w1}，{w2}"));
        let _ = k(&mut e, Key::ch('`', 0));
        let ent = kk(&mut e, KeyKind::Enter);
        assert!(ent.handled && ent.preedit.is_empty() && ent.commit == format!("{w1}，`{w2}"));
    }
    // The 128-unit limit with ` + , and ` + Enter.
    {
        let mut e = eng(30, Some(1));
        for _ in 0..MAX_SYLLABLES - 2 {
            typ(&mut e, "su3");
        }
        let _ = k(&mut e, Key::ch('`', 0));
        let o = k(&mut e, Key::ch(',', 0));
        assert!(o.handled && o.commit.is_empty() && o.preedit.ends_with('，') && o.preedit.chars().count() == MAX_SYLLABLES - 1);
        let _ = k(&mut e, Key::ch('`', 0));
        let ent = kk(&mut e, KeyKind::Enter);
        assert!(ent.handled && ent.preedit.is_empty() && ent.commit == format!("{}`", o.preedit));
    }

    // 5. Built-in MS_DEFAULT_PUNCT `［` / `］` on Down after `` ` ``+`[` / `` ` ``+`]` (scheme 1 only!).
    {
        let mut e = eng(30, Some(1));
        let _ = k(&mut e, Key::ch('`', 0));
        let _ = k(&mut e, Key::ch('[', 0));
        let d = kk(&mut e, KeyKind::Down);
        assert_eq!(d.candidates, vec!["［", "「", "『", "【", "（", "《", "〔", "｛", "〈"]);
        assert_eq!(k(&mut e, Key::ch('2', 0)).preedit, "「");
        e.reset(ResetMode::Discard);
        let _ = k(&mut e, Key::ch('`', 0));
        let _ = k(&mut e, Key::ch(']', 0));
        let d2 = kk(&mut e, KeyKind::Down);
        assert_eq!(d2.candidates, vec!["］", "」", "』", "】", "）", "》", "〕", "｝", "〉"]);
        assert_eq!(k(&mut e, Key::ch('2', 0)).preedit, "」");
    }

    // 6. S3 (candidate window open): plain ` is eaten no-op and leaves window open.
    {
        let mut e = eng(30, Some(1));
        let w = open_win(&mut e);
        let o = k(&mut e, Key::ch('`', 0));
        assert!(o == w, "S3 plain ` is eaten and keeps candidate window open");
    }

    // 7. ETen layout under scheme 1: ` + ' -> 、 and ` + = -> ＝; ETen / abbreviation + set_ascii(true) clears open leader and does NOT enter leader.
    {
        let mut e = Engine::with_lexicon(lex(30), Layout::Eten);
        e.set_key_scheme(1).unwrap();
        let _ = k(&mut e, Key::ch('`', 0));
        assert_eq!(k(&mut e, Key::ch('\'', 0)).preedit, "、");
        e.reset(ResetMode::Discard);
        let _ = k(&mut e, Key::ch('`', 0));
        assert_eq!(k(&mut e, Key::ch('=', 0)).preedit, "＝");
        e.reset(ResetMode::Discard);
        let _ = k(&mut e, Key::ch('`', 0));
        let a = e.set_ascii(true).unwrap();
        assert!(a.preedit.is_empty(), "ETen set_ascii(true) clears open backtick leader");
        let o = k(&mut e, Key::ch('`', 0));
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "ETen scheme 1 + set_ascii(true) must not enter leader");
    }
    {
        let mut e = eng(30, Some(1));
        e.set_abbreviation(true).unwrap();
        let _ = k(&mut e, Key::ch('`', 0));
        let a = e.set_ascii(true).unwrap();
        assert!(a.preedit.is_empty(), "set_ascii(true) with abbreviation clears open backtick leader");
        let o = k(&mut e, Key::ch('`', 0));
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "abbreviation + set_ascii(true) must not enter leader");
    }

    // 8. set_ascii(true) (Standard), set_key_scheme(0), and reset(Commit / CommitFinished / Discard) while leader is open.
    {
        let mut e = eng(30, Some(1));
        let base = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        let asc = e.set_ascii(true).unwrap();
        assert_eq!(asc.preedit, base, "Standard set_ascii(true) clears open backtick leader");
        let bt_in_ascii = k(&mut e, Key::ch('`', 0));
        assert!(bt_in_ascii.handled && bt_in_ascii.preedit == format!("{base}`"), "Standard ASCII mode inserts literal ASCII ` instead of leader");
        let comma_in_ascii = k(&mut e, Key::ch(',', 0));
        assert_eq!(comma_in_ascii.preedit, format!("{base}`,"), "Standard ASCII mode does not interpret ` + , as leader -> full-width comma");
        e.set_ascii(false).unwrap();
        e.reset(ResetMode::Discard);

        let base = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        let switched = e.set_key_scheme(0).unwrap().unwrap();
        assert_eq!(switched.preedit, base, "set_key_scheme(0) clears open backtick leader");

        e.reset(ResetMode::Discard);
        e.set_key_scheme(1).unwrap();
        let base = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        assert_eq!(e.reset(ResetMode::Commit).commit, format!("{base}`"));

        let base = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        assert_eq!(e.reset(ResetMode::CommitFinished).commit, base);

        let _ = base_of(&mut e);
        let _ = k(&mut e, Key::ch('`', 0));
        let disc = e.reset(ResetMode::Discard);
        assert!(disc.commit.is_empty() && disc.preedit.is_empty());
    }

    // 9. Scheme 0 invariance: plain ` stays `·` (or HalfPunct `` ` ``), and `Option+;`, `Shift+'`, `［`, `］` do NOT see MS_DEFAULT_PUNCT.
    {
        let mut e0 = eng(30, Some(0));
        assert_eq!(k(&mut e0, Key::ch('`', 0)).preedit, "·");
        assert_eq!(kk(&mut e0, KeyKind::Down).candidates, vec!["·"]);

        e0.reset(ResetMode::Discard);
        e0.set_half_punct(1u32 << 21).unwrap();
        assert_eq!(k(&mut e0, Key::ch('`', 0)).preedit, "`");
        e0.set_half_punct(0).unwrap();

        e0.reset(ResetMode::Discard);
        assert_eq!(k(&mut e0, Key::ch(';', MOD_OPTION)).preedit, "；");
        assert_eq!(kk(&mut e0, KeyKind::Down).candidates, vec!["；"], "scheme 0 Option+; must not read MS_DEFAULT_PUNCT");

        e0.reset(ResetMode::Discard);
        assert_eq!(k(&mut e0, Key::ch('\'', MOD_SHIFT)).preedit, "“");
        assert_eq!(kk(&mut e0, KeyKind::Down).candidates, vec!["“", "”"], "scheme 0 Shift+' keeps DEFAULT_PUNCT row and never reads MS_DEFAULT_PUNCT");

        for (ch, want) in [('[', "［"), (']', "］")] {
            e0.reset(ResetMode::Discard);
            e0.set_key_scheme(1).unwrap();
            let _ = k(&mut e0, Key::ch('`', 0));
            assert_eq!(k(&mut e0, Key::ch(ch, 0)).preedit, want);
            e0.set_key_scheme(0).unwrap();
            assert_eq!(kk(&mut e0, KeyKind::Down).candidates, vec![want], "scheme 0 `{want}` must not read MS_DEFAULT_PUNCT");
        }
    }
}

#[test]
fn mac_scheme0_punct_matrix_unchanged() {
    const ALL_SHIFT_SYMBOLS: [char; 21] = [
        '\'', ',', '-', '.', '/', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ';', '=', '[', '\\', ']', '`',
    ];
    const PLAIN_SYMBOLS: [char; 6] = ['[', ']', '\\', '\'', '=', '`'];
    const ALL_CTRL_SYMBOLS: [char; 21] = [
        ',', '.', ';', '\'', '[', ']', '\\', '/', '`', '-', '=', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
    ];
    const SHIFT_PUNCT_0: [(char, char); 13] = [
        (',', '，'), ('.', '。'), ('/', '？'), ('1', '！'), (';', '：'),
        ('[', '『'), (']', '』'), ('9', '（'), ('0', '）'), ('`', '～'),
        ('\\', '｜'), ('\'', '“'), ('=', '＋'),
    ];
    const PLAIN_PUNCT_0: [(char, char); 6] = [('[', '「'), (']', '」'), ('\\', '、'), ('\'', '‘'), ('=', '＝'), ('`', '·')];
    const SHIFT_PUNCT_1: [(char, char); 8] = [('\'', '；'), ('2', '＠'), ('3', '＃'), ('4', '＄'), ('5', '％'), ('6', '︿'), ('7', '＆'), ('8', '＊')];
    const PLAIN_PUNCT_1: [(char, char); 2] = [('\'', '、'), ('\\', '＼')];

    let pair = |layout: Layout, punct_layout: u32, hp_mask: u32| -> (Engine, Engine) {
        let mut s0 = Engine::with_lexicon(lex(30), layout);
        s0.set_candidate_vertical(true).unwrap();
        s0.set_key_scheme(0).unwrap();
        s0.set_punct_layout(punct_layout).unwrap();
        s0.set_half_punct(hp_mask).unwrap();

        let mut def = Engine::with_lexicon(lex(30), layout);
        def.set_candidate_vertical(true).unwrap();
        def.set_punct_layout(punct_layout).unwrap();
        def.set_half_punct(hp_mask).unwrap();
        (s0, def)
    };
    let send_both = |s0: &mut Engine, def: &mut Engine, key: Key| -> Output {
        let o0 = k(s0, key);
        let od = k(def, key);
        assert!(o0 == od, "scheme 0 output differs from default for ch={:?} mod={}", key.ch, key.modifiers);
        o0
    };

    // 1. All 21 Shift+<symbol> keys across PunctLayout {0, 1} and S0..S3.
    for punct_layout in [0u32, 1] {
        for ch in ALL_SHIFT_SYMBOLS {
            let expected = if punct_layout == 1 {
                SHIFT_PUNCT_1.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
                    .or_else(|| SHIFT_PUNCT_0.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p))
            } else {
                SHIFT_PUNCT_0.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
            };
            let key = sh(ch);

            // S0
            let (mut s0, mut def) = pair(Layout::Standard, punct_layout, 0);
            let o = send_both(&mut s0, &mut def, key);
            if let Some(mark) = expected {
                assert!(o.handled && o.commit.is_empty() && o.preedit == mark.to_string(), "pl={punct_layout} S0 Shift+{ch}");
            } else {
                assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "pl={punct_layout} S0 Shift+{ch} passthrough");
            }

            // S1 (pending 's' = ㄋ)
            let (mut s0, mut def) = pair(Layout::Standard, punct_layout, 0);
            let before = run_pair(&mut s0, &mut def, &t("s"));
            let o = send_both(&mut s0, &mut def, key);
            if let Some(mark) = expected {
                assert!(o.handled && o.commit.is_empty() && o.preedit == mark.to_string(), "pl={punct_layout} S1 Shift+{ch}");
            } else {
                assert!(o == before && o.handled && o.preedit == "ㄋ", "pl={punct_layout} S1 Shift+{ch} ignored");
            }

            // S2 (composition)
            let (mut s0, mut def) = pair(Layout::Standard, punct_layout, 0);
            let base = run_pair(&mut s0, &mut def, &t("su3")).preedit;
            let o = send_both(&mut s0, &mut def, key);
            if let Some(mark) = expected {
                assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{mark}"), "pl={punct_layout} S2 Shift+{ch}");
            } else {
                assert!(!o.handled && o.commit == base && o.preedit.is_empty(), "pl={punct_layout} S2 Shift+{ch} rule 21");
            }

            // S3 (candidate window open)
            let (mut s0, mut def) = pair(Layout::Standard, punct_layout, 0);
            let mut keys = t("su3");
            keys.push(kn(KeyKind::Down));
            let w = run_pair(&mut s0, &mut def, &keys);
            let o = send_both(&mut s0, &mut def, key);
            assert!(o.selected.is_none());
            if let Some(mark) = expected {
                assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{}{mark}", w.preedit), "pl={punct_layout} S3 Shift+{ch}");
            } else {
                assert!(!o.handled && o.commit == w.preedit && o.preedit.is_empty(), "pl={punct_layout} S3 Shift+{ch} rule 8+21");
            }
        }
    }

    // 2. All 6 plain symbol keys across Standard (PunctLayout {0, 1}) and ETen (`'`=ㄘ, `=`=ㄦ) in S0..S3.
    for punct_layout in [0u32, 1] {
        for ch in PLAIN_SYMBOLS {
            let expected = if punct_layout == 1 {
                PLAIN_PUNCT_1.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
                    .or_else(|| PLAIN_PUNCT_0.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p))
            } else {
                PLAIN_PUNCT_0.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
            }.unwrap();
            let key = Key::ch(ch, 0);

            for (state, seq) in [("S0", vec![]), ("S1", t("s")), ("S2", t("su3")), ("S3", [t("su3"), vec![kn(KeyKind::Down)]].concat())] {
                let (mut s0, mut def) = pair(Layout::Standard, punct_layout, 0);
                let prefix = if seq.is_empty() { String::new() } else { run_pair(&mut s0, &mut def, &seq).preedit };
                let o = send_both(&mut s0, &mut def, key);
                let want = if state == "S0" || state == "S1" { expected.to_string() } else { format!("{prefix}{expected}") };
                assert!(o.handled && o.commit.is_empty() && o.selected.is_none() && o.preedit == want, "Std pl={punct_layout} {state} plain {ch}");
            }
        }
    }
    for ch in PLAIN_SYMBOLS {
        let (mut s0, mut def) = pair(Layout::Eten, 0, HALF_PUNCT_ALL_MASK);
        let o = send_both(&mut s0, &mut def, Key::ch(ch, 0));
        if ch == '\'' {
            assert!(o.handled && o.preedit == "ㄘ", "ETen scheme 0 plain ' stays ㄘ");
        } else if ch == '=' {
            assert!(o.handled && o.preedit == "ㄦ", "ETen scheme 0 plain = stays ㄦ");
        } else {
            assert!(o.handled && o.preedit == ch.to_string(), "ETen scheme 0 half_punct plain {ch}");
        }
    }

    // 3. All 21 Ctrl+<symbol> keys in scheme 0 across S0..S3 (`Ctrl+\` inserts 、; all other 20 pass through).
    for ch in ALL_CTRL_SYMBOLS {
        let key = ctl(ch);
        let is_bs = ch == '\\';

        let (mut s0, mut def) = pair(Layout::Standard, 0, 0);
        let o = send_both(&mut s0, &mut def, key);
        assert!(o.handled == is_bs && o.commit.is_empty() && o.preedit == if is_bs { "、" } else { "" }, "S0 Ctrl+{ch}");

        let (mut s0, mut def) = pair(Layout::Standard, 0, 0);
        let before = run_pair(&mut s0, &mut def, &t("s"));
        let o = send_both(&mut s0, &mut def, key);
        if is_bs {
            assert!(o.handled && o.preedit == "、", "S1 Ctrl+\\");
        } else {
            assert!(!o.handled && o == Output { handled: false, ..before }, "S1 Ctrl+{ch}");
        }

        let (mut s0, mut def) = pair(Layout::Standard, 0, 0);
        let before = run_pair(&mut s0, &mut def, &t("su3"));
        let o = send_both(&mut s0, &mut def, key);
        if is_bs {
            assert!(o.handled && o.preedit == format!("{}、", before.preedit), "S2 Ctrl+\\");
        } else {
            assert!(!o.handled && o == Output { handled: false, ..before }, "S2 Ctrl+{ch}");
        }

        let (mut s0, mut def) = pair(Layout::Standard, 0, 0);
        let mut keys = t("su3");
        keys.push(kn(KeyKind::Down));
        let w = run_pair(&mut s0, &mut def, &keys);
        let o = send_both(&mut s0, &mut def, key);
        if is_bs {
            assert!(o.handled && o.selected.is_none() && o.preedit == format!("{}、", w.preedit), "S3 Ctrl+\\");
        } else {
            assert!(!o.handled && o == Output { handled: false, ..w }, "S3 Ctrl+{ch}");
        }
    }

    // 4. All 10 DEFAULT_PUNCT candidate tables, custom table (`……`/`⋯⋯`/`——`), and HalfPunctMask expansion in scheme 0.
    let default_cases: &[(Key, &[&str])] = &[
        (sh(','), &["，", "〈", "《", "︿", "︽"]),
        (sh('.'), &["。", "．", "〉", "》", "﹀", "︾"]),
        (sh(';'), &["：", "；"]),
        (Key::ch('[', 0), &["「", "『", "《", "〔", "｛", "〈", "【", "〖"]),
        (Key::ch(']', 0), &["」", "』", "》", "〕", "｝", "〉", "】", "〗"]),
        (Key::ch('\\', 0), &["、", "＼", "／"]),
        (ctl('\\'), &["、", "＼", "／"]),
        (sh('['), &["『", "「", "《", "〔", "｛", "〈", "【", "〖"]),
        (sh(']'), &["』", "」", "》", "〕", "｝", "〉", "】", "〗"]),
        (Key::ch('\'', 0), &["‘", "’"]),
        (sh('\''), &["“", "”"]),
    ];
    for &(key, want) in default_cases {
        for (open_name, open_key) in [("Down", KeyKind::Down), ("Space", KeyKind::Space)] {
            let (mut s0, mut def) = pair(Layout::Standard, 0, 0);
            send_both(&mut s0, &mut def, key);
            let d = send_both(&mut s0, &mut def, kn(open_key));
            assert_eq!(d.candidates, *want, "DEFAULT_PUNCT mismatch for ch={:?} mod={} via {open_name}", key.ch, key.modifiers);
        }
    }

    let custom = "。\t．\t……\t⋯⋯\n、\t——\n～\t——\n，\t、\t《\n";
    for (key, want, pick_digit, picked) in [
        (sh('.'), &["。", "．", "……", "⋯⋯"][..], '3', "……"),
        (ctl('\\'), &["、", "——"][..], '2', "——"),
        (sh('`'), &["～", "——"][..], '2', "——"),
        (sh(','), &["，", "、", "《"][..], '3', "《"),
    ] {
        let (mut s0, mut def) = pair(Layout::Standard, 0, 0);
        assert!(s0.set_punctuation(custom) && def.set_punctuation(custom));
        send_both(&mut s0, &mut def, key);
        let d = send_both(&mut s0, &mut def, kn(KeyKind::Down));
        assert_eq!(d.candidates, want);
        let p = send_both(&mut s0, &mut def, Key::ch(pick_digit, 0));
        assert_eq!(p.preedit, picked);
        assert_eq!(send_both(&mut s0, &mut def, kn(KeyKind::Enter)).commit, picked);
    }

    for (key, want, want_total) in [
        (sh(','), &["<", "，", "＜", "〈", "《", "︿", "︽"][..], 7u32),
        (Key::ch('[', 0), &["[", "「", "［", "『", "《", "〔", "｛", "〈", "【"][..], 10u32),
        (sh('`'), &["~", "～"][..], 2u32),
    ] {
        let (mut s0, mut def) = pair(Layout::Standard, 0, HALF_PUNCT_ALL_MASK);
        send_both(&mut s0, &mut def, key);
        let d = send_both(&mut s0, &mut def, kn(KeyKind::Down));
        assert_eq!(d.candidates, want);
        assert_eq!(d.total, want_total);
    }

    fn run_pair(s0: &mut Engine, def: &mut Engine, keys: &[Key]) -> Output {
        let mut out = None;
        for &key in keys {
            let o0 = k(s0, key);
            let od = k(def, key);
            assert!(o0 == od, "scheme 0 output differs from default for ch={:?} mod={}", key.ch, key.modifiers);
            out = Some(o0);
        }
        out.unwrap()
    }
}

#[test]
fn rule_1m_ends_a_run_and_a_drun_and_passes_through_in_ascii() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut app = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
    app.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
    app.set_key_scheme(1).unwrap();
    app.set_english(true).unwrap();

    let keys: Vec<(Key, char)> = [(',', '，'), ('.', '。'), (';', '；'), ('\'', '、'), ('[', '【'), (']', '】')]
        .into_iter()
        .map(|(c, mark)| (ctl(c), mark))
        .chain([('1', '！'), ('/', '？'), (';', '：'), ('[', '｛'), (']', '｝')].into_iter().map(|(c, mark)| (Key::ch(c, MOD_CONTROL | MOD_SHIFT), mark)))
        .collect();
    for (key, mark) in keys {
        // 1. Open English run (`Shift+a` -> `run` non-empty).
        app.reset(ResetMode::Discard);
        let run_out = k(&mut app, sh('a'));
        assert_eq!(run_out.preedit, "A");
        let o = k(&mut app, key);
        assert!(o.handled && o.commit.is_empty() && o.preedit == format!("A{mark}") && o.english_run_utf16_len == 0, "run active: {:?} mod {} ends it", key.ch, key.modifiers);

        // 2. Open digit run (`1` + `0` -> `drun` active with `"10"`).
        app.reset(ResetMode::Discard);
        k(&mut app, Key::ch('1', 0));
        let drun_out = k(&mut app, Key::ch('0', 0));
        assert_eq!(drun_out.preedit, "10");
        let o = k(&mut app, key);
        assert!(o.handled && o.commit.is_empty() && o.preedit == format!("10{mark}"), "drun active: {:?} mod {} ends it", key.ch, key.modifiers);

        // 3. ASCII state (`set_ascii(true)`).
        app.reset(ResetMode::Discard);
        app.set_ascii(true).unwrap();
        let o = k(&mut app, key);
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "ascii active: {:?} mod {} passes through", key.ch, key.modifiers);
        app.set_ascii(false).unwrap();
    }
}

// ---------- S3 ----------

#[test]
fn digits_pick_the_nth_row_in_both_schemes() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let all = list_of(&lex(30));
        open_win(&mut e);
        let o = k(&mut e, Key::ch('2', 0));
        assert!(o.selected.is_none() && o.preedit == all[1], "scheme {scheme}");
    }
}

#[test]
fn k12_backspace_in_a_window() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let w = open_win(&mut e);
        let o = kk(&mut e, KeyKind::Backspace);
        if scheme == 0 {
            assert!(o.selected.is_none() && o.preedit == w.preedit, "rule 7: the window closes");
        } else {
            assert!(o == w, "K12: eaten, the window stays");
        }
    }
}

#[test]
fn k13_up_in_a_window() {
    for scheme in SCHEMES {
        // At the very first row.
        let mut e = eng(30, Some(scheme));
        let w = open_win(&mut e);
        let o = kk(&mut e, KeyKind::Up);
        if scheme == 0 {
            assert!(o == w, "4w: nothing");
        } else {
            assert!(o.first == 27 && o.selected == Some(2) && at(&o) == 29 && o.candidates.len() == 3, "K13: the last row of the last page");
        }
        // Across a page boundary.
        let mut e = eng(30, Some(scheme));
        open_win(&mut e);
        kk(&mut e, KeyKind::PageDown);
        let o = kk(&mut e, KeyKind::Up);
        if scheme == 0 {
            assert!(at(&o) == 8 && o.first == 8, "4w scrolls by one row");
        } else {
            assert!(at(&o) == 8 && o.first == 0 && o.selected == Some(8), "K13: the previous page");
        }
    }
}

#[test]
fn k14_space_and_page_down_in_a_window() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        open_win(&mut e);
        presses(&mut e, 3, KeyKind::Down);
        let o = kk(&mut e, KeyKind::PageDown);
        assert!(o.first == 9 && at(&o) == 9, "scheme {scheme}: Page Down ends on the first row of the next page");
    }
    let mut e = eng(30, Some(0));
    open_win(&mut e);
    assert!(at(&kk(&mut e, KeyKind::Space)) == 1, "5v: Space is Down");
    // Scheme 1: Space and Page Down turn the page, the position inside it is not kept, and after the last page comes the first.
    for key in [KeyKind::Space, KeyKind::PageDown] {
        let mut e = eng(30, Some(1));
        open_win(&mut e);
        presses(&mut e, 3, KeyKind::Down);
        let o = kk(&mut e, key);
        assert!(o.first == 9 && o.selected == Some(0), "K14");
        presses(&mut e, 2, KeyKind::PageDown);
        let o = kk(&mut e, key);
        assert!(o.first == 0 && o.selected == Some(0), "K14: after the last page (27) the first");
    }
}

#[test]
fn k15_page_up_in_a_window() {
    let mut e = eng(30, Some(0));
    let w = open_win(&mut e);
    assert!(kk(&mut e, KeyKind::PageUp) == w, "5p: nothing at the first page");
    let mut e = eng(30, Some(1));
    open_win(&mut e);
    let o = kk(&mut e, KeyKind::PageUp);
    assert!(o.first == 27 && o.selected == Some(0), "K15: from the first page to the last, its first row");
    let o = kk(&mut e, KeyKind::PageUp);
    assert!(o.first == 18 && o.selected == Some(0));
    kk(&mut e, KeyKind::PageDown);
    let o = kk(&mut e, KeyKind::PageUp);
    assert!(o.first == 18 && o.selected == Some(0), "the previous page, its first row");
}

#[test]
fn k16_down_in_a_window() {
    for scheme in SCHEMES {
        // Across a page boundary.
        let mut e = eng(30, Some(scheme));
        open_win(&mut e);
        presses(&mut e, 8, KeyKind::Down);
        let o = kk(&mut e, KeyKind::Down);
        if scheme == 0 {
            assert!(at(&o) == 9 && o.first == 1, "4v scrolls by one row");
        } else {
            assert!(at(&o) == 9 && o.first == 9 && o.selected == Some(0), "K16: the next page");
        }
        // At the very last row.
        let mut e = eng(30, Some(scheme));
        open_win(&mut e);
        let last = presses(&mut e, 29, KeyKind::Down);
        assert!(at(&last) == 29);
        let o = kk(&mut e, KeyKind::Down);
        if scheme == 0 {
            assert!(o == last, "4v: nothing");
        } else {
            assert!(o.first == 0 && o.selected == Some(0), "K16: back to the first row");
        }
    }
}

#[test]
fn k17_k21_tab_right_left_home_delete_in_a_window() {
    for scheme in SCHEMES {
        // Tab, Shift+Tab: rule 8 closes the window and rule 21 sends the composition.
        for key in [kn(KeyKind::Tab), with_mod(KeyKind::Tab, MOD_SHIFT)] {
            let mut e = eng(30, Some(scheme));
            let w = open_win(&mut e);
            let o = k(&mut e, key);
            if scheme == 0 {
                assert!(!o.handled && !o.commit.is_empty() && o.selected.is_none());
            } else {
                assert!(o == w, "K17: eaten, the window stays");
            }
        }
        // Right and Left move by one in scheme 0, nothing in scheme 1.
        let mut e = eng(30, Some(scheme));
        let w = open_win(&mut e);
        let o = kk(&mut e, KeyKind::Right);
        if scheme == 0 {
            assert!(at(&o) == 1);
            assert!(at(&kk(&mut e, KeyKind::Left)) == 0);
        } else {
            assert!(o == w, "K17: →");
            let down = kk(&mut e, KeyKind::Down);
            assert!(kk(&mut e, KeyKind::Left) == down, "K21: ←");
        }
        for kind in [KeyKind::Home, KeyKind::Delete] {
            let mut e = eng(30, Some(scheme));
            let w = open_win(&mut e);
            let o = kk(&mut e, kind);
            if scheme == 0 {
                assert!(o.selected.is_none() && o.vertical == 0, "rule 8: the window closes");
            } else {
                assert!(o == w, "K21");
            }
        }
    }
}

#[test]
fn k22_end_in_a_window() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        open_win(&mut e);
        let o = kk(&mut e, KeyKind::End);
        if scheme == 0 {
            assert!(o.selected.is_none(), "rule 8: the window closes");
        } else {
            assert!(o.first == 27 && o.selected == Some(2) && at(&o) == 29, "K22: the last row");
        }
    }
}

#[test]
fn k23_shift_enter_in_a_window() {
    for scheme in SCHEMES {
        let mut e = eng(30, Some(scheme));
        let all = list_of(&lex(30));
        let w = open_win(&mut e);
        kk(&mut e, KeyKind::Down);
        let o = k(&mut e, with_mod(KeyKind::Enter, MOD_SHIFT));
        assert!(o.handled && o.commit.is_empty() && o.selected.is_none());
        if scheme == 0 {
            assert!(o.preedit == all[1], "rule 6: the highlighted row is chosen");
        } else {
            assert!(o.preedit == w.preedit, "K23: the window closes, nothing is chosen, the composition stays");
        }
    }
}

#[test]
fn k24_zhuyin_keys_and_shift_letter_in_a_window() {
    for scheme in SCHEMES {
        for key in [Key::ch('a', 0), Key::ch(';', 0), Key::ch('0', 0), Key::ch('-', 0), Key::ch(',', 0), Key::ch('.', 0), sh('a'), sh('z')] {
            let mut e = eng(30, Some(scheme));
            let w = open_win(&mut e);
            let o = k(&mut e, key);
            if scheme == 0 {
                assert!(o.selected.is_none(), "rule 8: the window closes");
            } else {
                assert!(o == w, "K24: eaten, the window stays");
            }
        }
    }
}

/// K24 with English mixing on (the Windows default): the window eats Shift+letter all the same, no English run opens (docs/spec/keys-and-composition.md §4.1.1 rule 8m).
#[test]
fn k24_shift_letter_in_a_window_with_english_mixing_on() {
    let open = |scheme: u32| {
        let mut e = eng(30, Some(scheme));
        e.set_english(true).unwrap();
        let w = open_win(&mut e);
        (e, w)
    };
    for c in 'a'..='z' {
        let (mut e, w) = open(1);
        assert!(k(&mut e, sh(c)) == w && k(&mut e, sh(c)) == w, "K24: Shift+{c} is eaten, the window stays");
        // Nothing was left behind: the window still picks, and the composition takes the next syllable.
        let o = k(&mut e, Key::ch('2', 0));
        assert!(o.selected.is_none() && o.preedit == list_of(&lex(30))[1] && o.english_run_utf16_len == 0);
        assert!(typ(&mut e, "ji3").preedit == format!("{}我", o.preedit));
        // Key schemes 0 and 2: the window closes and the letter opens a run (docs/spec/english-mixed.md §4.1).
        for scheme in [0, 2] {
            let (mut e, w) = open(scheme);
            let o = k(&mut e, sh(c));
            assert!(o.handled && o.commit.is_empty() && o.selected.is_none(), "scheme {scheme} Shift+{c}");
            assert!(o.preedit == format!("{}{}", w.preedit, c.to_ascii_uppercase()) && o.english_run_utf16_len == 1, "scheme {scheme} Shift+{c}");
        }
    }
    // The window's own scheme decides, not the setting changed while it is open.
    let (mut e, w) = open(1);
    e.set_key_scheme(0).unwrap();
    assert!(k(&mut e, sh('a')) == w, "opened under 1, then 0: eaten");
    let (mut e, _) = open(0);
    e.set_key_scheme(1).unwrap();
    let o = k(&mut e, sh('a'));
    assert!(o.selected.is_none() && o.english_run_utf16_len == 1, "opened under 0, then 1: closes, a run opens");
    // `set_shift_letter` asks for the keys of a composition, not of a window.
    for mode in 0..=2 {
        let (mut e, w) = open(1);
        e.set_shift_letter(mode).unwrap().unwrap();
        assert!(k(&mut e, sh('a')) == w, "set_shift_letter({mode})");
    }
    // Without a window key scheme 1 is as before: a letter unit in a composition, a run on an empty one.
    let (mut e, w) = open(1);
    kk(&mut e, KeyKind::Esc);
    let o = k(&mut e, sh('a'));
    assert!(o.preedit == format!("{}A", w.preedit) && o.english_run_utf16_len == 0, "K7");
    kk(&mut e, KeyKind::Esc);
    assert!(k(&mut e, sh('a')).english_run_utf16_len == 1, "S0");
    // Rules 3m-8m are the vertical window's; a horizontal one keeps rule 8 under key scheme 1 too.
    let mut e = eng(30, Some(1));
    e.set_english(true).unwrap();
    e.set_candidate_vertical(false).unwrap();
    typ(&mut e, "su3");
    assert!(kk(&mut e, KeyKind::Down).selected == Some(0));
    let o = k(&mut e, sh('a'));
    assert!(o.selected.is_none() && o.english_run_utf16_len == 1, "horizontal: rule 8");
}

#[test]
fn k24a_shift_comma_and_period_in_a_window() {
    for scheme in SCHEMES {
        for (key, full) in [(',', '，'), ('.', '。')] {
            let mut e = eng(30, Some(scheme));
            let w = open_win(&mut e);
            let o = k(&mut e, sh(key));
            if scheme == 0 {
                assert!(o.selected.is_none() && o.preedit == format!("{}{full}", w.preedit), "rule 2");
            } else {
                assert!(o == w, "K24a: eaten, the window stays, the composition is unchanged");
            }
        }
    }
}

// ---------- the whole-page model ----------

#[test]
fn scheme_1_windows_always_start_on_a_page_boundary() {
    let pool: Vec<Key> = vec![
        kn(KeyKind::Down), kn(KeyKind::Up), kn(KeyKind::Space), kn(KeyKind::PageDown), kn(KeyKind::PageUp), kn(KeyKind::End), kn(KeyKind::Home),
        kn(KeyKind::Left), kn(KeyKind::Right), kn(KeyKind::Tab), kn(KeyKind::Backspace), kn(KeyKind::Delete), kn(KeyKind::Esc), kn(KeyKind::Enter),
        with_mod(KeyKind::Enter, MOD_SHIFT), Key::ch('a', 0), Key::ch('3', 0), Key::ch('9', 0), sh('a'), sh(','),
    ];
    for n in [1, 8, 9, 10, 18, 19, 30, 100] {
        let mut e = eng(n, Some(1));
        let mut seed = 12345u32 + n as u32;
        let mut last = e.reset(ResetMode::Discard);
        let mut windows = 0;
        for _ in 0..3000 {
            if last.vertical != 1 {
                e.reset(ResetMode::Discard);
                typ(&mut e, "su3");
                last = kk(&mut e, KeyKind::Down);
                assert!(last.vertical == 1, "n = {n}: the window opens");
                windows += 1;
            }
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let key = pool[(seed >> 16) as usize % pool.len()];
            let o = k(&mut e, key);
            if o.vertical == 1 {
                let (first, total) = (o.first as usize, o.total as usize);
                assert!(first % 9 == 0 && total == list_of(&lex(n)).len(), "n = {n}: first {first}");
                assert!(o.candidates.len() == (total - first).min(9) && o.selected.is_some_and(|s| s < o.candidates.len()), "n = {n}: a whole page with a selection");
            }
            last = o;
        }
        assert!(windows > 5, "the walk reopened windows");
    }
}

// ---------- 128 units, every scheme ----------

/// `su3`, then `key` until the 128th unit: nothing is sent before it, and it sends everything.
fn fills_128(scheme: u32, key: Key, unit: char) {
    let mut e = eng(30, Some(scheme));
    let base = base_of(&mut e);
    for i in 0..MAX_SYLLABLES - 2 {
        let o = k(&mut e, key);
        assert!(o.handled && o.commit.is_empty() && o.preedit.chars().count() == i + 2, "scheme {scheme}, {unit:?}, press {i}");
    }
    let o = k(&mut e, key);
    assert!(o.handled && o.preedit.is_empty() && o.cursor_utf16 == 0, "scheme {scheme}, {unit:?}: the 128th unit sends everything");
    assert_eq!(o.commit, format!("{base}{}", unit.to_string().repeat(MAX_SYLLABLES - 1)), "scheme {scheme}");
}

#[test]
fn the_rows_that_insert_units_send_everything_at_the_128th_under_every_scheme() {
    fills_128(1, kn(KeyKind::Space), ' '); // K5
    fills_128(1, sh('a'), 'A'); // K7
    fills_128(1, sh(','), '<'); // K10
    fills_128(1, Key::ch('3', 0), 'ˇ'); // K25
    fills_128(1, ctl(','), '，'); // K11
    fills_128(0, sh(','), '，');
    fills_128(2, sh(','), '，');
}

/// Syllables with two words re-picked, one of them the first: past 31 units both stay as picked and nothing is sent or learned; the 128th unit sends them all
/// and teaches both.
#[test]
fn a_long_composition_keeps_its_picks_and_teaches_them_at_the_128th_unit() {
    let cands = list_of(&lex(30));
    let picks = [(0, '2', &cands[1]), (10, '3', &cands[2])];
    let shown = |o: &Output| picks.iter().all(|&(at, _, w)| o.preedit.chars().nth(at).unwrap().to_string() == *w);
    for scheme in 0..3 {
        let fill = |e: &mut Engine, n: usize| {
            for i in 0..n {
                let o = typ(e, "su3");
                assert!(o.commit.is_empty() && o.preedit.chars().count() == i + 1, "scheme {scheme}: unit {} stays", i + 1);
                if let Some(&(_, digit, _)) = picks.iter().find(|p| p.0 == i) {
                    kk(e, KeyKind::Down);
                    k(e, Key::ch(digit, 0));
                }
            }
        };
        let mut e = eng(30, Some(scheme));
        e.set_learning(true);
        fill(&mut e, 40);
        assert!(shown(&typ(&mut e, "su3")), "scheme {scheme}: both picks stay past 31 units");
        assert!(e.learner().records().is_empty(), "scheme {scheme}: nothing is learned while it is open");
        let esc = kk(&mut e, KeyKind::Esc);
        assert!(esc.preedit.is_empty() && esc.commit.is_empty() && e.learner().records().is_empty(), "scheme {scheme}: Esc drops them");

        fill(&mut e, MAX_SYLLABLES - 1);
        let o = typ(&mut e, "su3");
        assert!(o.preedit.is_empty() && o.commit.chars().count() == MAX_SYLLABLES, "scheme {scheme}: the 128th unit sends everything");
        for (at, _, w) in picks {
            assert_eq!(o.commit.chars().nth(at).unwrap().to_string(), *w, "scheme {scheme}");
            assert!(e.learner().records().iter().any(|r| r.word == *w), "scheme {scheme}: {w} is learned");
        }
    }
}

/// Build a self-contained bigram `Lm` in memory (words[2..] in UTF-8 byte order).
fn tiny_lm(words: &[&str], uni: &[u64], ctxs: &[(u32, u64, &[(u32, u32)])]) -> Arc<core::lm::Lm> {
    let mut b = b"SJLM0001".to_vec();
    b.extend((words.len() as u32).to_le_bytes());
    b.extend(uni.iter().sum::<u64>().max(1).to_le_bytes());
    b.extend(4u64.to_le_bytes());
    b.extend(0.75f64.to_le_bytes());
    for w in words {
        b.extend((w.len() as u16).to_le_bytes());
        b.extend(w.as_bytes());
    }
    uni.iter().for_each(|u| b.extend(u.to_le_bytes()));
    b.extend((ctxs.len() as u32).to_le_bytes());
    ctxs.iter().for_each(|c| b.extend(c.0.to_le_bytes()));
    ctxs.iter().for_each(|c| b.extend(c.1.to_le_bytes()));
    let mut at = 0u32;
    b.extend(0u32.to_le_bytes());
    for c in ctxs {
        at += c.2.len() as u32;
        b.extend(at.to_le_bytes());
    }
    b.extend(at.to_le_bytes());
    ctxs.iter().flat_map(|c| c.2).for_each(|e| b.extend(e.0.to_le_bytes()));
    ctxs.iter().flat_map(|c| c.2).for_each(|e| b.extend(e.1.to_le_bytes()));
    Arc::new(core::lm::Lm::parse(&b).unwrap())
}

// ---------- Rule 2: S1 tone key on incomplete/missing syllable ----------

#[test]
fn rule2_ms_s1_tone_key_highlights_whole_segment_without_converting() {
    for (tone_key, mark) in [('3', 'ˇ'), ('4', 'ˋ'), ('6', 'ˊ'), ('7', '˙')] {
        // Scheme 1: bare ㄋ + tone > 0 displays ㄋ + tone mark, whole-segment active_span.
        let mut e = eng(30, Some(1));
        typ(&mut e, "s");
        let o = k(&mut e, Key::ch(tone_key, 0));
        assert!(o.handled && o.commit.is_empty());
        assert_eq!(o.preedit, format!("ㄋ{mark}"));
        assert_eq!(o.cursor_utf16, 2);
        assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (0, 2));

        // Scheme 0: unchanged (ignores tone on bare ㄋ).
        let mut mac = eng(30, Some(0));
        let before = typ(&mut mac, "s");
        let mo = k(&mut mac, Key::ch(tone_key, 0));
        assert!(mo == before);
        assert_eq!(mo.preedit, "ㄋ");
    }

    // Preceded by completed syllable ("你ㄋˇ"): active_span covers the entire preedit segment (0, 3).
    let mut e = eng(30, Some(1));
    let base = base_of(&mut e);
    typ(&mut e, "s");
    let o = k(&mut e, Key::ch('3', 0));
    assert_eq!(o.preedit, format!("{base}ㄋˇ"));
    assert_eq!(o.cursor_utf16, 3);
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (0, 3));

    // Space on ㄋˇ does nothing; Enter & Shift+Enter do nothing.
    let sp = kk(&mut e, KeyKind::Space);
    assert_eq!(sp.preedit, format!("{base}ㄋˇ"));
    let ent = kk(&mut e, KeyKind::Enter);
    assert!(ent.handled && ent.commit.is_empty() && ent.preedit == format!("{base}ㄋˇ"));
    let sent = k(&mut e, with_mod(KeyKind::Enter, MOD_SHIFT));
    assert!(sent.handled && sent.commit.is_empty() && sent.preedit == format!("{base}ㄋˇ"));

    // Tone key replaces pending tone (ㄋˇ -> ㄋˋ).
    let o4 = k(&mut e, Key::ch('4', 0));
    assert_eq!(o4.preedit, format!("{base}ㄋˋ"));
    assert_eq!((o4.active_span_utf16_start, o4.active_span_utf16_len), (0, 3));

    // Backspace strips tone first (leaving ㄋ), then removes ㄋ.
    let b1 = kk(&mut e, KeyKind::Backspace);
    assert_eq!(b1.preedit, format!("{base}ㄋ"));
    assert_eq!((b1.active_span_utf16_start, b1.active_span_utf16_len), (1, 1));
    let b2 = kk(&mut e, KeyKind::Backspace);
    assert_eq!(b2.preedit, base);

    // Zhuyin key clears pend_tone and continues syllable (ㄋˇ + ㄧ -> ㄋㄧ, then 3 -> 你).
    typ(&mut e, "s3");
    let zy = k(&mut e, Key::ch('u', 0));
    assert_eq!(zy.preedit, format!("{base}ㄋㄧ"));
    assert_eq!((zy.active_span_utf16_start, zy.active_span_utf16_len), (1, 2));
    let done = k(&mut e, Key::ch('3', 0));
    assert_eq!(done.preedit, format!("{base}{base}"));

    // Esc clears both pend and pend_tone.
    let mut e = eng(30, Some(1));
    typ(&mut e, "s3");
    let esc = kk(&mut e, KeyKind::Esc);
    assert!(esc.preedit.is_empty() && esc.commit.is_empty());

    // Valid syllable (ㄋㄧ + 3 -> 你) still completes normally; Space on bare ㄋ still does nothing.
    let mut e = eng(30, Some(1));
    let bare = typ(&mut e, "s");
    assert!(kk(&mut e, KeyKind::Space) == bare);
    assert_eq!(typ(&mut e, "u3").preedit, base);

    // Shift+letter drops pend + pend_tone.
    let mut e = eng(30, Some(1));
    typ(&mut e, "s3");
    let sa = k(&mut e, sh('a'));
    assert!(sa.handled && sa.commit == "A" && sa.preedit.is_empty());

    // Switching key_scheme 1 -> 0 clears pend_tone so it never lingers.
    let mut e = eng(30, Some(1));
    assert_eq!(typ(&mut e, "s3").preedit, "ㄋˇ");
    let sw = e.set_key_scheme(0).unwrap().unwrap();
    assert_eq!(sw.preedit, "ㄋ");
    assert_eq!((sw.active_span_utf16_start, sw.active_span_utf16_len), (0, 1));
}

// ---------- Rule 3: S1 Shift+letter with mixed-English ON ----------

#[test]
fn rule3_ms_s1_shift_letter_with_english_on_drops_s1_including_digit_layer() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let lex_dir = root.join("data/lexicon");
    let real_lex = load_lexicon(&lex_dir).unwrap();
    // Self-contained LM: ids <s>(0) </s>(1) 不(2) 你(3) 我(4) 的(5)
    // "不" (ㄅㄨˋ) and "的" (ㄉㄜ˙) have high probability so `1` (ㄅ) and `2` (ㄉ) start with m=0 (Zhuyin S1, not digits).
    let words = ["<s>", "</s>", "不", "你", "我", "的"];
    let lm = tiny_lm(
        &words,
        &[0, 0, 1000, 10, 10, 1000],
        &[(0, 2020, &[(2, 1000), (3, 10), (4, 10), (5, 1000)]), (3, 2000, &[(2, 1000), (5, 1000)])],
    );
    let capped = Arc::new(core::lm::CappedLexicon::new(real_lex.clone(), "", &lm, None).unwrap());
    let dtable = Arc::new(
        core::digits::DigitTable::parse(&std::fs::read_to_string(lex_dir.join("digits.tsv")).unwrap()).unwrap(),
    );

    let make = |scheme: u32| {
        let mut e = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        e.set_lm(lm.clone(), capped.clone());
        e.set_digit_table(Some(dtable.clone()));
        e.set_english(true).unwrap();
        e.set_key_scheme(scheme).unwrap();
        e
    };

    // 1. Standard S1 (ㄋ) + Shift+A with english=true:
    // Scheme 1 drops ㄋ and commits "A", never opening an English run.
    let mut e = make(1);
    assert_eq!(typ(&mut e, "s").preedit, "ㄋ");
    let o = k(&mut e, sh('a'));
    assert!(o.handled && o.commit == "A" && o.preedit.is_empty() && o.english_run_utf16_len == 0);
    // Scheme 0 opens an English run "sA".
    let mut mac = make(0);
    typ(&mut mac, "s");
    let mo = k(&mut mac, sh('a'));
    assert!(mo.handled && mo.commit.is_empty() && mo.preedit == "sA" && mo.english_run_utf16_len == 2);

    // 2. Standard S1 after a unit (你ㄋ) + Shift+A with english=true:
    // Scheme 1 drops ㄋ and inserts 'A' -> "你A".
    let mut e = make(1);
    let base = typ(&mut e, "su3").preedit;
    typ(&mut e, "s");
    let o = k(&mut e, sh('a'));
    assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}A") && o.english_run_utf16_len == 0);

    // 3. Digit-key S1 (`1` = ㄅ, `2` = ㄉ with drun.emitted.is_empty() && drun.m == 0) + Shift+A:
    // Scheme 1 drops pending drun/Zhuyin and commits "A" (when syls empty) or gives "你A" (when syls non-empty).
    for (digit_key, zh_char) in [('1', "ㄅ"), ('2', "ㄉ")] {
        let mut e = make(1);
        let s1 = k(&mut e, Key::ch(digit_key, 0));
        assert_eq!(s1.preedit, zh_char);
        let o = k(&mut e, sh('a'));
        assert!(o.handled && o.commit == "A" && o.preedit.is_empty() && o.english_run_utf16_len == 0, "digit {digit_key} empty syls");

        let mut e = make(1);
        let base = typ(&mut e, "su3").preedit;
        let s1 = k(&mut e, Key::ch(digit_key, 0));
        assert_eq!(s1.preedit, format!("{base}{zh_char}"));
        let o = k(&mut e, sh('a'));
        assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}A") && o.english_run_utf16_len == 0, "digit {digit_key} non-empty syls");
    }

    // 4. Multi-char buffered digits (`123`) + Shift+A keeps digit-run boundary normal ("123A").
    let mut e = make(1);
    assert_eq!(typ(&mut e, "123").preedit, "123");
    let o = k(&mut e, sh('a'));
    assert!(o.handled && o.commit.is_empty() && o.preedit == "123A" && o.english_run_utf16_len == 0);

    // 5. S0 + Shift+A with english=true STILL opens an English run under scheme 1.
    let mut e = make(1);
    let o = k(&mut e, sh('a'));
    assert!(o.handled && o.commit.is_empty() && o.preedit == "A" && o.english_run_utf16_len == 1);

    // 6. Digit-key S1 (`1` = ㄅ, `2` = ㄉ) + Ctrl+, / Ctrl+. and Shift+, / Shift+. (empty and non-empty syls),
    //    vs multi-char buffered digits (`123`) + Ctrl+, / Ctrl+. (the digits stay and the mark goes in behind them).
    for (digit_key, zh_char) in [('1', "ㄅ"), ('2', "ㄉ")] {
        for (punct_ch, full) in [(',', '，'), ('.', '。')] {
            let mut e = make(1);
            assert_eq!(k(&mut e, Key::ch(digit_key, 0)).preedit, zh_char);
            let o = k(&mut e, ctl(punct_ch));
            assert!(o.handled && o.commit.is_empty() && o.preedit == full.to_string(), "digit {digit_key} empty + Ctrl+{punct_ch}");

            let mut e = make(1);
            let base = typ(&mut e, "su3").preedit;
            assert_eq!(k(&mut e, Key::ch(digit_key, 0)).preedit, format!("{base}{zh_char}"));
            let o = k(&mut e, ctl(punct_ch));
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{full}"), "digit {digit_key} non-empty + Ctrl+{punct_ch}");
        }
        for (key, half) in [(sh(','), '<'), (sh('.'), '>'), (Key::ch('[', 0), '['), (sh('/'), '?')] {
            let mut e = make(1);
            assert_eq!(k(&mut e, Key::ch(digit_key, 0)).preedit, zh_char);
            let o = k(&mut e, key);
            assert!(o.handled && o.commit == half.to_string() && o.preedit.is_empty(), "digit {digit_key} empty + rule 2m {half}");

            let mut e = make(1);
            let base = typ(&mut e, "su3").preedit;
            assert_eq!(k(&mut e, Key::ch(digit_key, 0)).preedit, format!("{base}{zh_char}"));
            let o = k(&mut e, key);
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{base}{half}"), "digit {digit_key} non-empty + rule 2m {half}");
        }
    }
    for (punct_ch, full) in [(',', '，'), ('.', '。')] {
        let mut e = make(1);
        assert_eq!(typ(&mut e, "123").preedit, "123");
        let o = k(&mut e, ctl(punct_ch));
        assert!(o.handled && o.commit.is_empty() && o.preedit == format!("123{full}"), "123 + Ctrl+{punct_ch}");
    }
}

#[test]
fn mac_scheme0_item_h_invariance_unchanged() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let lex_dir = root.join("data/lexicon");
    let real_lex = load_lexicon(&lex_dir).unwrap();
    let words = ["<s>", "</s>", "不", "你", "你好", "好", "我", "的"];
    let lm = tiny_lm(
        &words,
        &[0, 0, 1000, 10, 1000, 1, 100, 1000],
        &[(0, 2020, &[(2, 1000), (3, 10), (4, 1000), (6, 100), (7, 1000)]), (4, 100, &[(6, 100)]), (6, 100, &[(6, 100)])],
    );
    let capped = Arc::new(core::lm::CappedLexicon::new(real_lex.clone(), "", &lm, None).unwrap());
    let dtable = Arc::new(
        core::digits::DigitTable::parse(&std::fs::read_to_string(lex_dir.join("digits.tsv")).unwrap()).unwrap(),
    );

    let send_both = |s0: &mut Engine, def: &mut Engine, key: Key, label: &str| -> Output {
        let o0 = k(s0, key);
        let od = k(def, key);
        assert!(o0 == od, "{label}: scheme 0 output differs from default for ch={:?} mod={}", key.ch, key.modifiers);
        o0
    };
    let run_both = |s0: &mut Engine, def: &mut Engine, keys: &[Key], label: &str| -> Output {
        let mut last = None;
        for &key in keys {
            last = Some(send_both(s0, def, key, label));
        }
        last.unwrap()
    };

    // 1. The composition cap: the 128th unit commits everything, nothing before it does.
    let pair_cap = || -> (Engine, Engine) {
        let mut s0 = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        s0.set_lm(lm.clone(), capped.clone());
        s0.set_key_scheme(0).unwrap();
        let mut def = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        def.set_lm(lm.clone(), capped.clone());
        (s0, def)
    };
    let (mut s0, mut def) = pair_cap();
    run_both(&mut s0, &mut def, &t("su3cl3"), "cap128 lead");
    for i in 2..MAX_SYLLABLES - 1 {
        let o = run_both(&mut s0, &mut def, &t("ji3"), "cap128 mid");
        assert!(o.commit.is_empty(), "KeyScheme=0 must not auto-commit at unit {}", i + 1);
    }
    let o128 = run_both(&mut s0, &mut def, &t("ji3"), "cap128 final");
    assert_eq!(o128.commit.chars().count(), MAX_SYLLABLES);
    assert!(o128.preedit.is_empty());

    // 2. S1 missing-syllable tone 3/4/6/7: KeyScheme=0 matches default engine field-by-field (no unconverted highlight).
    for tone_key in ['3', '4', '6', '7'] {
        for prefix in ["", "su3"] {
            let mut s0 = eng(30, Some(0));
            let mut def = eng(30, None);
            if !prefix.is_empty() {
                run_both(&mut s0, &mut def, &t(prefix), "s1 tone prefix");
            }
            let before = run_both(&mut s0, &mut def, &t("s"), "s1 tone bare");
            let after = send_both(&mut s0, &mut def, Key::ch(tone_key, 0), "s1 tone ignored");
            assert!(after == before, "KeyScheme=0 ignores tone {tone_key} on missing S1");
            assert!(after.preedit.ends_with('ㄋ'));
            let enter = send_both(&mut s0, &mut def, kn(KeyKind::Enter), "s1 tone enter");
            assert!(!enter.commit.is_empty() && enter.preedit.is_empty());
        }
    }
    // Also with Tone3Sandhi=0 (`ji6` = ㄨㄛˊ) and with mixed-English ON (`s` + `3/4/6/7`).
    for (tone3, seq) in [(false, "ji6"), (true, "s3")] {
        let mut s0 = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        s0.set_lm(lm.clone(), capped.clone());
        s0.set_tone3(tone3).unwrap();
        s0.set_english(true).unwrap();
        s0.set_key_scheme(0).unwrap();
        let mut def = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        def.set_lm(lm.clone(), capped.clone());
        def.set_tone3(tone3).unwrap();
        def.set_english(true).unwrap();
        run_both(&mut s0, &mut def, &t(seq), "s1 tone sandhi/english");
        send_both(&mut s0, &mut def, kn(KeyKind::Backspace), "s1 tone bs");
        send_both(&mut s0, &mut def, kn(KeyKind::Esc), "s1 tone esc");
    }

    // 3. S1 Shift+letter with mixed-English ON (standard S1 and digit-layer S1): opens English run identically to default.
    let pair_en = || -> (Engine, Engine) {
        let mut s0 = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        s0.set_lm(lm.clone(), capped.clone());
        s0.set_digit_table(Some(dtable.clone()));
        s0.set_english(true).unwrap();
        s0.set_key_scheme(0).unwrap();
        let mut def = Engine::with_lexicon(real_lex.clone(), Layout::Standard);
        def.set_lm(lm.clone(), capped.clone());
        def.set_digit_table(Some(dtable.clone()));
        def.set_english(true).unwrap();
        (s0, def)
    };
    for prefix in ["", "su3"] {
        for s1_key in ["s", "1", "2"] {
            let (mut s0, mut def) = pair_en();
            if !prefix.is_empty() {
                run_both(&mut s0, &mut def, &t(prefix), "s1 shift+letter prefix");
            }
            run_both(&mut s0, &mut def, &t(s1_key), "s1 shift+letter s1");
            let opened = send_both(&mut s0, &mut def, sh('a'), "s1 shift+letter open run");
            assert!(opened.commit.is_empty() && opened.english_run_utf16_len > 0, "KeyScheme=0 opens English run");
            send_both(&mut s0, &mut def, kn(KeyKind::Enter), "s1 shift+letter enter");
        }
    }
}

// ---------- scheme 0 is what it was ----------

/// One entry per row: the keys of the K tests above. Used to check that setting scheme 0 equals the default (both are the new code; it cannot see a regression of scheme 0 itself: that is
/// the explicit scheme 0 assertion of each K test and the unchanged suites of the other test files).
fn control_rows() -> Vec<(&'static str, Vec<Key>)> {
    let enter = kn(KeyKind::Enter);
    let senter = with_mod(KeyKind::Enter, MOD_SHIFT);
    let c = |parts: &[Vec<Key>]| parts.concat();
    let su3 = t("su3");
    let win = c(&[t("su3"), vec![kn(KeyKind::Down)]]);
    vec![
        ("K1", c(&[t("s"), vec![enter]])),
        ("K2", c(&[t("s"), vec![senter]])),
        ("K3", c(&[t("s"), vec![sh('a')]])),
        ("K3a", c(&[su3.clone(), t("s"), vec![sh('a')]])),
        ("K4", c(&[t("s"), t(" ")])),
        ("K5", c(&[su3.clone(), t(" "), t("ji3"), vec![kn(KeyKind::Down), enter, enter]])),
        ("K6", c(&[su3.clone(), vec![kn(KeyKind::Tab)]])),
        ("K6s", c(&[su3.clone(), vec![with_mod(KeyKind::Tab, MOD_SHIFT)]])),
        ("K7", c(&[su3.clone(), vec![sh('a')]])),
        ("K8", vec![sh(','), sh('.')]),
        ("K9", c(&[t("s"), vec![sh(',')]])),
        ("K9a", c(&[su3.clone(), t("s"), vec![sh('.')]])),
        ("K10", c(&[su3.clone(), vec![sh(','), sh('.')]])),
        ("K11 S0", vec![ctl(','), ctl('.')]),
        ("K11 S1", c(&[t("s"), vec![ctl(',')]])),
        ("K11 S2", c(&[su3.clone(), vec![ctl('.')]])),
        ("K11 S3", c(&[win.clone(), vec![ctl(',')]])),
        ("K12", c(&[win.clone(), vec![kn(KeyKind::Backspace)]])),
        ("K13", c(&[win.clone(), vec![kn(KeyKind::Up), kn(KeyKind::PageDown), kn(KeyKind::Up)]])),
        ("K14", c(&[win.clone(), vec![kn(KeyKind::Down), kn(KeyKind::PageDown), kn(KeyKind::Space), kn(KeyKind::PageDown), kn(KeyKind::PageDown), kn(KeyKind::Space)]])),
        ("K15", c(&[win.clone(), vec![kn(KeyKind::PageUp), kn(KeyKind::PageDown), kn(KeyKind::PageUp)]])),
        ("K16", c(&[win.clone(), vec![kn(KeyKind::Down); 31]])),
        ("K17 Tab", c(&[win.clone(), vec![kn(KeyKind::Tab)]])),
        ("K17 Right", c(&[win.clone(), vec![kn(KeyKind::Right), kn(KeyKind::Right)]])),
        ("K18", c(&[su3.clone(), vec![kn(KeyKind::Up), kn(KeyKind::Up)]])),
        ("K19", c(&[su3.clone(), vec![senter]])),
        ("K21 Left", c(&[win.clone(), vec![kn(KeyKind::Down), kn(KeyKind::Left)]])),
        ("K21 Home", c(&[win.clone(), vec![kn(KeyKind::Home)]])),
        ("K21 Delete", c(&[win.clone(), vec![kn(KeyKind::Delete)]])),
        ("K22", c(&[win.clone(), vec![kn(KeyKind::End)]])),
        ("K23", c(&[win.clone(), vec![kn(KeyKind::Down), senter]])),
        ("K24", c(&[win.clone(), t("a;0-,."), vec![sh('a')]])),
        ("K24a", c(&[win.clone(), vec![sh(','), sh('.')]])),
        ("K25", c(&[su3.clone(), t("3467")])),
    ]
}

#[test]
fn setting_scheme_0_equals_the_default_field_by_field() {
    for (name, keys) in control_rows() {
        let mut a = eng(30, Some(0));
        let mut b = eng(30, None);
        for (i, &key) in keys.iter().enumerate() {
            assert!(k(&mut a, key) == k(&mut b, key), "{name}: output {i} differs");
        }
    }
}

#[test]
fn every_control_row_runs_to_the_end_in_scheme_1() {
    // The same keys never fail in scheme 1 (an error from `key` would unwrap-panic).
    for (_, keys) in control_rows() {
        let mut e = eng(30, Some(1));
        run(&mut e, &keys);
    }
}

// ---------- WIN-FIX-E: key_scheme == 1 cursor-anchored Down window & post-pick cursor ----------

fn lex_win_fix_e() -> Arc<Lexicon> {
    Arc::new(
        Lexicon::parse(
            "ㄊㄚ 他 -0.5\nㄊㄚ 她 -1.0\nㄊㄚ 它 -1.5\n\
             ㄏㄣˇ 很 -0.5\nㄏㄣˇ 狠 -1.0\nㄏㄣˇ 哏 -1.5\n\
             ㄒㄧˇ 喜 -0.5\nㄒㄧˇ 洗 -1.0\nㄒㄧˇ 徙 -1.5\n\
             ㄏㄨㄢ 歡 -0.5\nㄏㄨㄢ 獾 -1.0\nㄏㄨㄢ 驩 -1.5\n\
             ㄊㄚ-ㄏㄣˇ 他很 -0.2\nㄊㄚ-ㄏㄣˇ 她很 -0.4\n\
             ㄒㄧˇ-ㄏㄨㄢ 喜歡 -0.1\n\
             ㄏㄣˇ-ㄒㄧˇ-ㄏㄨㄢ 很喜歡 -0.05\n",
        )
        .unwrap(),
    )
}

fn eng_win_fix_e(scheme: u32) -> Engine {
    let mut e = Engine::with_lexicon(lex_win_fix_e(), Layout::Standard);
    e.set_candidate_vertical(true).unwrap();
    e.set_key_scheme(scheme).unwrap();
    e
}

#[test]
fn ms_down_sentence_start_middle_end_and_post_pick_cursor() {
    let sentence = "w8 cp3vu3cj0 "; // ㄊㄚ ㄏㄣˇ ㄒㄧˇ ㄏㄨㄢ

    // 1. 句首：Home + Down 與 ←×4 + Down 結果完全一致，列 [0..l) 多字詞與單字、目前顯示項置首、active_span 起點為 0、選 l=2 後游標移至 2。
    let mut a = eng_win_fix_e(1);
    assert_eq!(typ(&mut a, sentence).preedit, "他很喜歡");
    kk(&mut a, KeyKind::Home);
    let o_home = kk(&mut a, KeyKind::Down);

    let mut b = eng_win_fix_e(1);
    typ(&mut b, sentence);
    presses(&mut b, 4, KeyKind::Left);
    let o_left4 = kk(&mut b, KeyKind::Down);

    assert!(o_home == o_left4, "Home + Down and Left*4 + Down must match");
    assert_eq!(o_home.candidates, vec!["他很", "她很", "他", "她", "它"]);
    assert_eq!(o_home.selected, Some(0));
    assert_eq!((o_home.active_span_utf16_start, o_home.active_span_utf16_len), (0, 2));
    // 移動選取至單字「他」(l=1) 時 active_span 長度跟著縮成 1、起點仍為 0。
    let o_single = presses(&mut a, 2, KeyKind::Down);
    assert_eq!(o_single.candidates[o_single.selected.unwrap()], "他");
    assert_eq!((o_single.active_span_utf16_start, o_single.active_span_utf16_len), (0, 1));
    // 回到第 2 項「她很」(l=2) 並選字：游標移至 0 + 2 = 2，再按 Down 改以「喜」(idx 2) 為起點。
    kk(&mut a, KeyKind::Up);
    let picked = kk(&mut a, KeyKind::Enter);
    assert_eq!(picked.preedit, "她很喜歡");
    assert_eq!(picked.cursor_utf16, 2);
    let next_win = kk(&mut a, KeyKind::Down);
    assert_eq!(next_win.candidates, vec!["喜歡", "喜", "洗", "徙"]);
    assert_eq!(next_win.selected, Some(0));
    assert_eq!((next_win.active_span_utf16_start, next_win.active_span_utf16_len), (2, 2));

    // 2. 句中：←×2 + Down 與 ←×3 → + Down 一致，列 [2..2+l)；選單字 l=1 後游標移至 2 + 1 = 3。
    let mut m1 = eng_win_fix_e(1);
    typ(&mut m1, sentence);
    presses(&mut m1, 2, KeyKind::Left);
    let om1 = kk(&mut m1, KeyKind::Down);

    let mut m2 = eng_win_fix_e(1);
    typ(&mut m2, sentence);
    presses(&mut m2, 3, KeyKind::Left);
    kk(&mut m2, KeyKind::Right);
    let om2 = kk(&mut m2, KeyKind::Down);

    assert!(om1 == om2, "Left*2 + Down and Left*3 Right + Down must match");
    assert_eq!(om1.candidates, vec!["喜歡", "喜", "洗", "徙"]);
    assert_eq!(om1.selected, Some(0));
    assert_eq!((om1.active_span_utf16_start, om1.active_span_utf16_len), (2, 2));
    let om_single = kk(&mut m1, KeyKind::Down);
    assert_eq!(om_single.candidates[om_single.selected.unwrap()], "喜");
    assert_eq!((om_single.active_span_utf16_start, om_single.active_span_utf16_len), (2, 1));
    let after_pick_mid = k(&mut m1, Key::ch('3', 0)); // 選「洗」(l=1)
    assert_eq!(after_pick_mid.preedit, "他很洗歡");
    assert_eq!(after_pick_mid.cursor_utf16, 3);
    let next_mid = kk(&mut m1, KeyKind::Down);
    assert_eq!(next_mid.candidates, vec!["歡", "獾", "驩"]);
    assert_eq!((next_mid.active_span_utf16_start, next_mid.active_span_utf16_len), (3, 1));

    // 句中 cursor = 3 (← + Down)：對齊 idx 3「歡」。
    let mut m3 = eng_win_fix_e(1);
    typ(&mut m3, sentence);
    kk(&mut m3, KeyKind::Left);
    let om3 = kk(&mut m3, KeyKind::Down);
    assert_eq!(om3.candidates, vec!["歡", "獾", "驩"]);
    assert_eq!((om3.active_span_utf16_start, om3.active_span_utf16_len), (3, 1));

    // 3. 句尾：直接按 Down 僅列最後一字 [3..4)，不包含「喜歡」／「很喜歡」；選「獾」後游標仍留 4，再按 Down「獾」排第 1。
    let mut end_eng = eng_win_fix_e(1);
    typ(&mut end_eng, sentence);
    let o_end = kk(&mut end_eng, KeyKind::Down);
    assert_eq!(o_end.candidates, vec!["歡", "獾", "驩"]);
    assert_eq!(o_end.selected, Some(0));
    assert_eq!((o_end.active_span_utf16_start, o_end.active_span_utf16_len), (3, 1));
    let picked_end = k(&mut end_eng, Key::ch('2', 0)); // 「獾」
    assert_eq!(picked_end.preedit, "他很喜獾");
    assert_eq!(picked_end.cursor_utf16, 4);
    let o_end2 = kk(&mut end_eng, KeyKind::Down);
    assert_eq!(o_end2.candidates, vec!["獾", "歡", "驩"]);
    assert_eq!(o_end2.selected, Some(0));
    assert_eq!((o_end2.active_span_utf16_start, o_end2.active_span_utf16_len), (3, 1));

    // 標點邊界：句首往右不跨越標點（他很，喜歡 -> Home + Down 只列「他很／她很／他／她／它」）。
    let mut p = eng_win_fix_e(1);
    typ(&mut p, "w8 cp3");
    k(&mut p, ctl(','));
    typ(&mut p, "vu3cj0 ");
    kk(&mut p, KeyKind::Home);
    let op = kk(&mut p, KeyKind::Down);
    assert_eq!(op.candidates, vec!["他很", "她很", "他", "她", "它"]);
    assert_eq!((op.active_span_utf16_start, op.active_span_utf16_len), (0, 2));
}

#[test]
fn ms_down_does_not_prepend_prediction_rows() {
    // 即使開啟 prediction 且在句尾產生左向預測列，key_scheme == 1 按 Down 仍不混入預測列項目，只列最後一字。
    let lex = Arc::new(
        Lexicon::parse(
            "ㄊㄚ 他 -0.5\nㄏㄣˇ 很 -0.5\nㄒㄧˇ 喜 -0.5\nㄏㄨㄢ 歡 -0.5\nㄏㄨㄢ 獾 -1.0\n\
             ㄏㄣˇ-ㄒㄧˇ-ㄏㄨㄢ 很喜歡 -0.1\n",
        )
        .unwrap(),
    );
    let lm_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lm/bigram.sjlm");
    let lm = Arc::new(core::lm::Lm::load(&lm_path).unwrap());
    let capped = Arc::new(core::lm::CappedLexicon::new(lex.clone(), "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Standard);
    e.set_lm(lm, capped);
    e.set_candidate_vertical(true).unwrap();
    e.set_prediction(true).unwrap();
    e.set_key_scheme(1).unwrap();
    let typed = typ(&mut e, "w8 cp3vu3cj0 ");
    assert!(!typed.candidates.is_empty(), "premise: passive prediction row present while typing");
    let o = kk(&mut e, KeyKind::Down);
    assert_eq!(o.candidates, vec!["歡", "獾"]);
    assert_eq!(o.selected, Some(0));
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (3, 1));
}

#[test]
fn ms_mixed_word_cmd_backspace_leaves_window_and_learning_untouched() {
    let lex = Arc::new(Lexicon::parse("ㄨㄛˇ 我 -0.5\nㄓˊ 值 -0.5\nㄓˊ 直 -1.0\n").unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Standard);
    e.set_candidate_vertical(true).unwrap();
    e.set_key_scheme(1).unwrap();
    e.set_english(true).unwrap();
    e.set_learning(true);
    assert!(e.set_mixed_words("cp\tㄓˊ\tCP值\t100\n"));

    // 先對「ㄓˊ」教一筆「直」（在兩字「我我」後，符合單字學習的兩字語境），確認後面在 c.mixed 項目上按 Cmd+Backspace 絕不會誤刪學習紀錄或破壞 c.list。
    assert_eq!(typ(&mut e, "ji3ji356").preedit, "我我值");
    kk(&mut e, KeyKind::Down);
    assert_eq!(k(&mut e, Key::ch('2', 0)).preedit, "我我直");
    assert_eq!(kk(&mut e, KeyKind::Enter).commit, "我我直");
    let learned_before = e.learner().records().to_vec();
    assert!(!learned_before.is_empty(), "premise: learning recorded");

    // 打 CP值 -> Down 開窗 -> Up 移到索引 0 的 c.mixed（「CP值」）-> Cmd+Backspace。
    assert_eq!(run(&mut e, &[sh('c'), sh('p'), Key::new(KeyKind::Space), Key::ch('5', 0), Key::ch('6', 0)]).preedit, "CP值");
    let o = kk(&mut e, KeyKind::Down);
    assert_eq!(o.candidates[0], "CP值");
    assert_eq!(o.selected, Some(1));
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (2, 1));
    let on_mixed = kk(&mut e, KeyKind::Up);
    assert_eq!(on_mixed.selected, Some(0));
    assert_eq!((on_mixed.active_span_utf16_start, on_mixed.active_span_utf16_len), (0, 3));

    let after_forget = k(&mut e, with_mod(KeyKind::Backspace, MOD_COMMAND));
    assert!(after_forget == on_mixed, "Cmd+Backspace on c.mixed leaves window and active_span untouched");
    assert!(e.learner().records() == learned_before.as_slice(), "learning records untouched");
    // 確認 c.mixed 仍完整有效：Enter 選中後仍是單一混合詞「CP值」。
    let chosen = kk(&mut e, KeyKind::Enter);
    assert_eq!(chosen.preedit, "CP值");
    assert_eq!(chosen.selected, None);
}

// ---------- WIN-S1-FW-CAPSHIFT-1: key scheme 1 full-width & composing Caps+Shift+letter ----------

#[test]
fn s1_shift_space_full_width_toggle_and_layout_gates() {
    // 1. Standard & ETen under scheme 1: Shift+Space toggles in Chinese & ASCII modes.
    for layout in [Layout::Standard, Layout::Eten] {
        let mut e = Engine::with_lexicon(lex(30), layout);
        e.set_candidate_vertical(true).unwrap();
        e.set_key_scheme(1).unwrap();
        assert!(!e.full_width());

        let o = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(o.handled && o.commit.is_empty() && o.preedit.is_empty() && e.full_width());
        let o2 = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(o2.handled && o2.commit.is_empty() && !e.full_width());

        // ASCII mode also toggles full_width.
        e.set_ascii(true).unwrap();
        let oa = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(oa.handled && oa.commit.is_empty() && e.full_width());
        let oa2 = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(oa2.handled && oa2.commit.is_empty() && !e.full_width());
        e.set_ascii(false).unwrap();

        // Candidate window open: Shift+Space is eaten without toggling full_width.
        let syl_keys = if layout == Layout::Standard { "su3" } else { "ne3" };
        typ(&mut e, syl_keys);
        let w = kk(&mut e, KeyKind::Down);
        assert!(w.selected == Some(0));
        let in_win = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(in_win == w && !e.full_width(), "Shift+Space in open candidate window must not toggle");
        kk(&mut e, KeyKind::Esc);
        kk(&mut e, KeyKind::Esc);

        // Backtick leader open: Shift+Space is eaten without toggling full_width.
        let lead = k(&mut e, Key::ch('`', 0));
        assert!(lead.handled && lead.preedit == "`");
        let in_lead = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(in_lead.handled && in_lead.preedit == "`" && !e.full_width(), "Shift+Space in backtick leader must not toggle");
    }

    // 2. Flypy & Pinyin (layout 2 & 3) do NOT enable full-width under scheme 1.
    for layout in [Layout::Flypy, Layout::Pinyin] {
        let mut e = Engine::with_lexicon(lex(30), layout);
        e.set_key_scheme(1).unwrap();
        e.set_full_width(true).unwrap();
        // Plain Space on empty composition passes through (not U+3000).
        let sp = kk(&mut e, KeyKind::Space);
        assert!(!sp.handled && sp.commit.is_empty(), "layout {} must not apply full-width", layout as u8);
        // Shift+Space on empty composition passes through (does not toggle).
        let sh_sp = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT));
        assert!(!sh_sp.handled && e.full_width(), "layout {} Shift+Space must not toggle full_width", layout as u8);
    }
}

#[test]
fn s1_full_width_chinese_mode_matrix_and_punct_reachability() {
    let mut e = eng(30, Some(1));
    e.set_full_width(true).unwrap();

    // S0 Space -> U+3000 (empty preedit).
    let sp = kk(&mut e, KeyKind::Space);
    assert!(sp.handled && sp.commit == "\u{3000}" && sp.preedit.is_empty());

    // S0 Shift+letter -> full-width upper-case (empty preedit).
    let sa = k(&mut e, sh('a'));
    assert!(sa.handled && sa.commit == "Ａ" && sa.preedit.is_empty());

    // S0 Rule 2m Shift+<symbol> & plain non-Zhuyin/non-tone symbols -> pure Unicode full_ascii_s1 (no scheme-2 overrides!).
    for (key, want) in [
        (sh('1'), "！"),
        (sh('2'), "＠"),
        (sh('9'), "（"),
        (sh('0'), "）"),
        (sh('-'), "＿"),      // pure Unicode U+FF3F, NOT scheme-2 '—'
        (sh('\''), "＂"),     // pure Unicode U+FF02, NOT scheme-2 '”'
        (sh(','), "＜"),
        (sh('.'), "＞"),
        (Key::ch('[', 0), "［"),  // pure Unicode U+FF3B, NOT scheme-2 '〔'
        (Key::ch(']', 0), "］"),  // pure Unicode U+FF3D, NOT scheme-2 '〕'
        (Key::ch('\'', 0), "＇"), // pure Unicode U+FF07, NOT scheme-2 '’'
        (Key::ch('=', 0), "＝"),
        (Key::ch('\\', 0), "＼"),
    ] {
        let o = k(&mut e, key);
        assert!(o.handled && o.commit == want && o.preedit.is_empty(), "S0 full-width rule 2m {:?} -> expected {want}", key.ch);
    }

    // S1 (unfinished syllable) + Rule 2m -> clears pending & commits full_ascii_s1.
    assert_eq!(typ(&mut e, "s").preedit, "ㄋ");
    let s1_p = k(&mut e, sh('1'));
    assert!(s1_p.handled && s1_p.commit == "！" && s1_p.preedit.is_empty());

    // S2 (active composition) + Rule 2m -> inserts full_ascii_s1 unit.
    let base = base_of(&mut e);
    let s2_p = k(&mut e, Key::ch('[', 0));
    assert!(s2_p.handled && s2_p.commit.is_empty() && s2_p.preedit == format!("{base}［"));

    // S2 Space (space_behavior == 0, Rule 15m/K5) -> inserts U+3000; Down still opens candidate window.
    let s2_sp = kk(&mut e, KeyKind::Space);
    assert!(s2_sp.handled && s2_sp.commit.is_empty() && s2_sp.preedit == format!("{base}［\u{3000}"));
    // S3 (window open) + Rule 2m -> eaten no-op.
    kk(&mut e, KeyKind::Home);
    let win = kk(&mut e, KeyKind::Down);
    assert!(win.selected == Some(0));
    let s3_p = k(&mut e, sh('1'));
    assert!(s3_p == win, "S3 full-width rule 2m eaten no-op");
    kk(&mut e, KeyKind::Esc);
    kk(&mut e, KeyKind::Esc);

    // S2 Space with space_behavior == 1 (commit at end) -> commits composition + U+3000.
    e.set_space_behavior(1).unwrap();
    let b2 = base_of(&mut e);
    let sp_commit = kk(&mut e, KeyKind::Space);
    assert!(sp_commit.handled && sp_commit.commit == format!("{b2}\u{3000}") && sp_commit.preedit.is_empty());
    e.set_space_behavior(0).unwrap();

    // S2 Space after an English token (`breaks_with_space`) under scheme 1 full-width -> U+3000.
    e.set_full_width(false).unwrap();
    e.set_english(true).unwrap();
    assert_eq!(k(&mut e, sh('h')).preedit, "H");
    assert_eq!(kk(&mut e, KeyKind::Space).preedit, "H"); // closes English run into an English token
    e.set_full_width(true).unwrap();
    let o_sp_after = kk(&mut e, KeyKind::Space);
    assert!(o_sp_after.handled && o_sp_after.commit.is_empty() && o_sp_after.preedit == "H\u{3000}");
    kk(&mut e, KeyKind::Esc);

    // Non-empty composition ASCII & keypad keys use full_ascii_s1 (e.g. '.' -> '．' U+FF0E, NOT '。'; ',' -> '，' U+FF0C; '[' -> '［').
    let b4 = base_of(&mut e);
    let kp_dot = k(&mut e, Key::keypad('.', 0));
    assert!(kp_dot.handled && kp_dot.commit.is_empty() && kp_dot.preedit == format!("{b4}．"), "keypad '.' uses full_ascii_s1 U+FF0E");
    e.set_ascii(true).unwrap();
    let asc_quote = k(&mut e, Key::ch('\'', 0));
    assert!(asc_quote.handled && asc_quote.commit.is_empty() && asc_quote.preedit == format!("{b4}．＇"), "non-empty ASCII '\'' uses full_ascii_s1 U+FF07");
    let asc_dot = k(&mut e, Key::ch('.', 0));
    assert!(asc_dot.handled && asc_dot.commit.is_empty() && asc_dot.preedit == format!("{b4}．＇．"), "non-empty ASCII '.' uses full_ascii_s1 U+FF0E");
    e.set_ascii(false).unwrap();
    kk(&mut e, KeyKind::Esc);

    // Zhuyin & tone keys (3/4/6/7) compose normally, and daily TW full-width punctuation remains reachable.
    let zh = typ(&mut e, "su3");
    assert!(zh.handled && !zh.preedit.is_empty());
    for (ctrl_key, want) in [
        (ctl(','), "，"),
        (ctl('.'), "。"),
        (ctl(';'), "；"),
        (ctl('\''), "、"),
        (ctl('['), "【"),
        (ctl(']'), "】"),
        (Key::ch('1', MOD_CONTROL | MOD_SHIFT), "！"),
        (Key::ch('/', MOD_CONTROL | MOD_SHIFT), "？"),
        (Key::ch(';', MOD_CONTROL | MOD_SHIFT), "："),
        (Key::ch('[', MOD_CONTROL | MOD_SHIFT), "｛"),
        (Key::ch(']', MOD_CONTROL | MOD_SHIFT), "｝"),
    ] {
        let mut p = eng(30, Some(1));
        p.set_full_width(true).unwrap();
        let o = k(&mut p, ctrl_key);
        assert!(o.handled && o.preedit == want, "daily TW punct {:?} reachable in full-width", ctrl_key.ch);
    }
    // Backtick leader still opens and produces full-width marks in full-width mode.
    let mut bt = eng(30, Some(1));
    bt.set_full_width(true).unwrap();
    assert_eq!(k(&mut bt, Key::ch('`', 0)).preedit, "`");
    assert_eq!(k(&mut bt, Key::ch(',', 0)).preedit, "，");

    // ETen S0 plain '5' and '6' pass through even in full-width mode.
    let mut eten = Engine::with_lexicon(lex(30), Layout::Eten);
    eten.set_key_scheme(1).unwrap();
    eten.set_full_width(true).unwrap();
    for ch in ['5', '6'] {
        let o = k(&mut eten, Key::ch(ch, 0));
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "ETen S0 plain {ch} passes through in full-width");
    }
}

#[test]
fn s1_full_width_idle_ascii_direct_commit_empty_preedit() {
    for layout in [Layout::Standard, Layout::Eten] {
        for abbr in [false, true] {
            let mut e = Engine::with_lexicon(lex(30), layout);
            e.set_key_scheme(1).unwrap();
            e.set_abbreviation(abbr).unwrap();
            e.set_ascii(true).unwrap();
            e.set_full_width(true).unwrap();

            for (key, want) in [
                (Key::ch('a', 0), "ａ"),
                (Key::ch('1', 0), "１"),
                (Key::new(KeyKind::Space), "\u{3000}"),
                (Key::ch('a', MOD_SHIFT), "Ａ"),
                (Key::ch('1', MOD_SHIFT), "！"),
                (Key::ch('a', MOD_CAPSLOCK), "Ａ"),
                (Key::ch('1', MOD_CAPSLOCK), "１"),
                (Key::ch('a', MOD_SHIFT | MOD_CAPSLOCK), "ａ"),
                (Key::ch('1', MOD_SHIFT | MOD_CAPSLOCK), "！"),
                (Key::ch('\'', 0), "＇"),
                (Key::ch('.', 0), "．"),
            ] {
                let o = k(&mut e, key);
                assert!(
                    o.handled && o.commit == want && o.preedit.is_empty(),
                    "idle ASCII fw layout={} abbr={abbr} ch={:?} mod={} -> expected {want}",
                    layout as u8,
                    key.ch,
                    key.modifiers
                );
            }
            // Non-printable / Ctrl+Caps still pass through.
            let ctrl_caps = k(&mut e, Key::ch('a', MOD_CONTROL | MOD_CAPSLOCK));
            assert!(!ctrl_caps.handled && ctrl_caps.commit.is_empty());
        }
    }
}

/// `set_full_width_keys(false)`: the shell cannot show the full-width state, so `Shift+Space` is a space again and `CapsLock` keys pass through.
#[test]
fn s1_without_the_full_width_keys_shift_space_types_a_space() {
    let shift_space = || with_mod(KeyKind::Space, MOD_SHIFT);
    for layout in [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin] {
        let word = ["su3", "ne3", "nihk", "nihao"][layout as usize];
        let mut e = Engine::with_lexicon(lex(30), layout);
        e.set_candidate_vertical(true).unwrap();
        e.set_key_scheme(1).unwrap();
        assert!(e.set_full_width_keys(false).unwrap().commit.is_empty());
        let zhuyin = matches!(layout, Layout::Standard | Layout::Eten);

        // Nothing typed: the app gets it, in the ASCII state too, and the state stays half-width.
        for ascii in [false, true] {
            e.set_ascii(ascii).unwrap();
            let o = k(&mut e, shift_space());
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty() && !e.full_width(), "layout {} idle", layout as u8);
        }
        e.set_ascii(false).unwrap();
        if !zhuyin {
            continue;
        }

        // In a composition a space goes in and nothing is sent, also when a plain Space would commit.
        for behavior in 0..=2 {
            e.set_space_behavior(behavior).unwrap();
            let before = typ(&mut e, word).preedit;
            let o = k(&mut e, shift_space());
            assert!(o.handled && o.commit.is_empty() && o.preedit == format!("{before} ") && !e.full_width(), "layout {} behavior {behavior}", layout as u8);
            e.reset(ResetMode::Discard);
        }
        e.set_space_behavior(0).unwrap();

        // In a window it does what Space does.
        let mut next = Vec::new();
        for m in [0, MOD_SHIFT] {
            typ(&mut e, word);
            let w = kk(&mut e, KeyKind::Down);
            assert!(w.selected == Some(0));
            next.push(k(&mut e, with_mod(KeyKind::Space, m)));
            e.reset(ResetMode::Discard);
        }
        assert!(next[0] == next[1], "Shift+Space in a window is Space");

        // CapsLock+Shift+letter goes to the app whatever is open; the composition stays.
        for keys in 1..=word.len() {
            let before = typ(&mut e, &word[..keys]).preedit;
            let o = k(&mut e, Key::ch('a', MOD_SHIFT | MOD_CAPSLOCK));
            assert!(!o.handled && o.commit.is_empty() && o.preedit == before);
            e.reset(ResetMode::Discard);
        }

        // Back on, the two keys are back.
        e.set_full_width_keys(true).unwrap();
        assert!(k(&mut e, shift_space()).handled && e.full_width());
    }
}

#[test]
fn s1_composing_caps_shift_letter_emits_lowercase_and_respects_gates() {
    let caps_sh = |c: char| Key::ch(c, MOD_SHIFT | MOD_CAPSLOCK);

    // 1. Standard & ETen under scheme 1: S0 idle passes through (Rule 1); S1/S2/S3 handle Caps+Shift+letter.
    for layout in [Layout::Standard, Layout::Eten] {
        let syl_keys = if layout == Layout::Standard { "su3" } else { "ne3" };
        let pend_key = if layout == Layout::Standard { "s" } else { "n" };

        // S0 idle -> Rule 1 passthrough (even with full_width on).
        let mut e = Engine::with_lexicon(lex(30), layout);
        e.set_candidate_vertical(true).unwrap();
        e.set_key_scheme(1).unwrap();
        let s0 = k(&mut e, caps_sh('a'));
        assert!(!s0.handled && s0.commit.is_empty());
        e.set_full_width(true).unwrap();
        let s0_fw = k(&mut e, caps_sh('a'));
        assert!(!s0_fw.handled && s0_fw.commit.is_empty());
        e.set_full_width(false).unwrap();

        // S1 (unfinished syllable) half-width -> drops pending & commits lowercase 'a'.
        typ(&mut e, pend_key);
        let s1 = k(&mut e, caps_sh('a'));
        assert!(s1.handled && s1.commit == "a" && s1.preedit.is_empty());

        // S1 full-width -> drops pending & commits full-width lowercase 'ａ'.
        e.set_full_width(true).unwrap();
        typ(&mut e, pend_key);
        let s1_fw = k(&mut e, caps_sh('a'));
        assert!(s1_fw.handled && s1_fw.commit == "ａ" && s1_fw.preedit.is_empty());
        e.set_full_width(false).unwrap();

        // S2 (composing) half-width -> inserts lowercase 'a'.
        let base = typ(&mut e, syl_keys).preedit;
        let s2 = k(&mut e, caps_sh('a'));
        assert!(s2.handled && s2.commit.is_empty() && s2.preedit == format!("{base}a"));
        kk(&mut e, KeyKind::Esc);

        // S2 full-width -> inserts full-width lowercase 'ａ'.
        e.set_full_width(true).unwrap();
        let base_fw = typ(&mut e, syl_keys).preedit;
        let s2_fw = k(&mut e, caps_sh('a'));
        assert!(s2_fw.handled && s2_fw.commit.is_empty() && s2_fw.preedit == format!("{base_fw}ａ"));
        e.set_full_width(false).unwrap();
        kk(&mut e, KeyKind::Esc);

        // S3 (candidate window open) -> eaten no-op, window stays open.
        typ(&mut e, syl_keys);
        let win = kk(&mut e, KeyKind::Down);
        assert!(win.selected == Some(0));
        let s3 = k(&mut e, caps_sh('a'));
        assert!(s3 == win, "S3 Caps+Shift+letter eaten no-op");
        kk(&mut e, KeyKind::Esc);
        kk(&mut e, KeyKind::Esc);

        // Backtick leader open -> eaten no-op.
        let lead = k(&mut e, Key::ch('`', 0));
        assert_eq!(lead.preedit, "`");
        let in_lead = k(&mut e, caps_sh('a'));
        assert!(in_lead.handled && in_lead.preedit == "`");
        kk(&mut e, KeyKind::Esc);

        // Plain CapsLock (no Shift) while composing -> STILL Rule 1 passthrough!
        typ(&mut e, syl_keys);
        let plain_caps = k(&mut e, Key::ch('a', MOD_CAPSLOCK));
        assert!(!plain_caps.handled && plain_caps.commit.is_empty());
        kk(&mut e, KeyKind::Esc);
    }

    // 2. Open English run (`run_key`) under scheme 1: Caps+Shift+letter pushes lowercase.
    let mut e_run = eng(30, Some(1));
    e_run.set_english(true).unwrap();
    let r0 = k(&mut e_run, sh('h'));
    assert!(r0.handled && r0.preedit == "H");
    let r1 = k(&mut e_run, caps_sh('i'));
    assert!(r1.handled && r1.preedit == "Hi", "run_key Caps+Shift+i pushes lowercase 'i'");

    // 3. Digit-layer (`drun_boundary`) under scheme 1: drun_is_s1 + Caps+Shift+a -> commits lowercase 'a';
    //    real buffered digits ("123") + Caps+Shift+a -> "123a".
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let lex_dir = root.join("data/lexicon");
    let real_lex = load_lexicon(&lex_dir).unwrap();
    let words = ["<s>", "</s>", "不", "你", "我", "的"];
    let lm = tiny_lm(
        &words,
        &[0, 0, 1000, 10, 10, 1000],
        &[(0, 2020, &[(2, 1000), (3, 10), (4, 10), (5, 1000)]), (3, 2000, &[(2, 1000), (5, 1000)])],
    );
    let capped = Arc::new(core::lm::CappedLexicon::new(real_lex.clone(), "", &lm, None).unwrap());
    let dtable = Arc::new(
        core::digits::DigitTable::parse(&std::fs::read_to_string(lex_dir.join("digits.tsv")).unwrap()).unwrap(),
    );
    let mut ed = Engine::with_lexicon(real_lex, Layout::Standard);
    ed.set_lm(lm, capped);
    ed.set_digit_table(Some(dtable));
    ed.set_english(true).unwrap();
    ed.set_key_scheme(1).unwrap();
    assert_eq!(k(&mut ed, Key::ch('1', 0)).preedit, "ㄅ");
    let o_d1 = k(&mut ed, caps_sh('a'));
    assert!(o_d1.handled && o_d1.commit == "a" && o_d1.preedit.is_empty());
    assert_eq!(typ(&mut ed, "123").preedit, "123");
    let o_d2 = k(&mut ed, caps_sh('a'));
    assert!(o_d2.handled && o_d2.commit.is_empty() && o_d2.preedit == "123a");

    // 4. Scheme 0 and Flypy / Pinyin (layout 2 & 3) keep Rule 1 passthrough while composing.
    let mut s0_eng = eng(30, Some(0));
    typ(&mut s0_eng, "su3");
    let s0_out = k(&mut s0_eng, caps_sh('a'));
    assert!(!s0_out.handled && s0_out.commit.is_empty(), "scheme 0 composing Caps+Shift+a stays Rule 1 passthrough");

    for layout in [Layout::Flypy, Layout::Pinyin] {
        let mut e_py = Engine::with_lexicon(lex(30), layout);
        e_py.set_key_scheme(1).unwrap();
        let started = k(&mut e_py, Key::ch('n', 0));
        assert!(started.handled && !started.preedit.is_empty());
        let py_out = k(&mut e_py, caps_sh('a'));
        assert!(!py_out.handled && py_out.commit.is_empty(), "layout {} composing Caps+Shift+a stays Rule 1 passthrough", layout as u8);
    }
}

#[test]
fn s1_shift_space_respects_latched_window_scheme_and_ascii_composing_shift_letter_full_width() {
    // 1. Scheme-0 horizontal candidate window (>= 2 pages) stays scheme-0 after `set_key_scheme(1)`:
    //    `Shift+Space` must turn page (rule 5) instead of being swallowed by scheme-1 `Shift+Space`.
    let mut e0 = Engine::with_lexicon(lex(30), Layout::Standard);
    e0.set_key_scheme(0).unwrap();
    e0.set_candidate_vertical(false).unwrap();
    typ(&mut e0, "su3");
    let w0 = kk(&mut e0, KeyKind::Down);
    assert_eq!(w0.selected, Some(0));
    assert_eq!(w0.first, 0);
    assert!(w0.total > 9, "need >= 2 pages for page-turn check");
    e0.set_key_scheme(1).unwrap();
    let w1 = k(&mut e0, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(w1.handled && w1.first > 0, "latched scheme-0 window must page on Shift+Space after set_key_scheme(1)");
    assert!(!e0.full_width(), "Shift+Space on latched scheme-0 window must not toggle full_width");

    // 2. Non-empty ASCII composition + full_width under scheme 1: `Shift+letter` inserts full-width `Ａ` (`full_ascii_s1`),
    //    and with an open ASCII English run (`a` then `set_full_width(true)` then `Shift+b`), settles `a` and inserts `Ｂ`.
    let mut e1 = Engine::with_lexicon(lex(30), Layout::Standard);
    e1.set_key_scheme(1).unwrap();
    let base = typ(&mut e1, "su3").preedit;
    e1.set_ascii(true).unwrap();
    e1.set_full_width(true).unwrap();
    let out = k(&mut e1, Key::ch('a', MOD_SHIFT));
    assert!(out.handled && out.commit.is_empty());
    assert_eq!(out.preedit, format!("{base}Ａ"), "non-empty ASCII composing + full_width Shift+a must insert full-width Ａ");

    let mut e2 = Engine::with_lexicon(lex(30), Layout::Standard);
    e2.set_key_scheme(1).unwrap();
    let base2 = typ(&mut e2, "su3").preedit;
    e2.set_ascii(true).unwrap();
    let _ = k(&mut e2, Key::ch('a', 0));
    e2.set_full_width(true).unwrap();
    let out2 = k(&mut e2, Key::ch('b', MOD_SHIFT));
    assert!(out2.handled && out2.commit.is_empty());
    assert_eq!(out2.preedit, format!("{base2}aＢ"), "open ASCII run + full_width Shift+b must settle run and insert Ｂ");
}

// ---------- the ASCII state while composing: Shift+Space, Ctrl+\ ----------

/// 你 typed, then the ASCII state on.
fn ascii_behind_ni(scheme: u32, english: bool) -> Engine {
    let mut e = Engine::with_lexicon(Arc::new(Lexicon::parse("ㄋㄧˇ 你 -1.0\n").unwrap()), Layout::Standard);
    e.set_candidate_vertical(true).unwrap();
    e.set_key_scheme(scheme).unwrap().unwrap();
    e.set_english(english).unwrap();
    assert_eq!(typ(&mut e, "su3").preedit, "你");
    assert_eq!(e.set_ascii(true).unwrap().preedit, "你");
    e
}

/// docs/spec/keys-and-composition.md §9.3: a lone Shift (`set_ascii(true)`) drops the unfinished syllable under key scheme 1, as the Microsoft keys do and as
/// rule 2n does for Shift+letter, English mixing on or off. Under key schemes 0 and 2 its keys open the English run with mixing on.
#[test]
fn a_lone_shift_drops_the_unfinished_syllable_under_key_scheme_1() {
    let lex = Arc::new(Lexicon::parse("ㄨㄛˇ 我 -1.0\nㄋㄧˇ 你 -1.0\n").unwrap());
    for scheme in 0..3 {
        for english in [false, true] {
            for raw in [false, true] {
                // (keys before, what they show, the unfinished keys)
                for (pre, shown) in [("", ""), ("ji3", "我")] {
                    for keys in ["s", "su"] {
                        let what = format!("scheme {scheme}, mixing {english}, raw keys shown {raw}, {shown} {keys}");
                        let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
                        e.set_key_scheme(scheme).unwrap().unwrap();
                        e.set_english(english).unwrap();
                        e.set_english_raw_preedit(raw).unwrap();
                        typ(&mut e, &format!("{pre}{keys}"));
                        let kept = if english && scheme != 1 { keys } else { "" };
                        let o = e.set_ascii(true).unwrap();
                        assert!(o.handled && o.commit.is_empty(), "{what}");
                        assert_eq!((o.preedit, o.english_run_utf16_len as usize), (format!("{shown}{kept}"), kept.len()), "{what}: the snapshot");
                        assert_eq!(e.english_record(), "", "{what}: no key record stays behind");
                        assert_eq!(typ(&mut e, "hi").preedit, format!("{shown}{kept}hi"), "{what}");
                        let o = kk(&mut e, KeyKind::Enter);
                        assert!(o.preedit.is_empty(), "{what}");
                        assert_eq!(o.commit, format!("{shown}{kept}hi"), "{what}");
                    }
                }
            }
        }
    }
    // In front of a unit: the syllable goes, the cursor and the units stay, and back in Chinese the next syllable goes in there.
    for (scheme, kept) in [(0, "s"), (1, ""), (2, "s")] {
        let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
        e.set_key_scheme(scheme).unwrap().unwrap();
        e.set_english(true).unwrap();
        typ(&mut e, "ji3ji3");
        kk(&mut e, KeyKind::Left);
        typ(&mut e, "s");
        let o = e.set_ascii(true).unwrap();
        assert_eq!((o.preedit, o.cursor_utf16), (format!("我{kept}我"), 1 + kept.len() as u32), "scheme {scheme}");
        assert_eq!(typ(&mut e, "hi").preedit, format!("我{kept}hi我"), "scheme {scheme}");
        assert_eq!(e.set_ascii(false).unwrap().preedit, format!("我{kept}hi我"), "scheme {scheme}");
        assert_eq!(typ(&mut e, "su3").preedit, format!("我{kept}hi你我"), "scheme {scheme}");
    }
    // Shift+letter set to open an English run (`set_shift_letter`, §4.1.5) is that key's own setting: the lone Shift drops the syllable all the same.
    for letter in 0..3 {
        let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
        e.set_key_scheme(1).unwrap().unwrap();
        e.set_english(true).unwrap();
        assert!(e.set_shift_letter(letter).unwrap().is_some());
        typ(&mut e, "ji3s");
        assert_eq!(e.set_ascii(true).unwrap().preedit, "我", "set_shift_letter {letter}");
    }
    // An English run that is open already is no unfinished syllable: it goes on.
    let mut e = Engine::with_lexicon(lex, Layout::Standard);
    e.set_key_scheme(1).unwrap().unwrap();
    e.set_english(true).unwrap();
    assert_eq!(k(&mut e, sh('h')).preedit, "H", "premise");
    assert_eq!(e.set_ascii(true).unwrap().preedit, "H");
    assert_eq!(typ(&mut e, "i").preedit, "Hi");
}

/// What the lone Shift dropped leaves nothing behind: back in Chinese, every key gives the output it gives when the syllable was never typed (the App's engine,
/// prediction row on).
#[test]
fn a_syllable_a_lone_shift_dropped_leaves_nothing_behind() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let app = || {
        let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        e.set_english(true).unwrap();
        e.set_prediction(true).unwrap();
        e.set_key_scheme(1).unwrap().unwrap();
        e
    };
    let (mut with, mut without) = (app(), app());
    let nexts: Vec<Vec<Key>> = vec![
        vec![kn(KeyKind::Up), kn(KeyKind::Tab)],
        vec![kn(KeyKind::Tab), kn(KeyKind::Down)],
        vec![kn(KeyKind::Down), kn(KeyKind::Enter)],
        vec![kn(KeyKind::Left), kn(KeyKind::Right)],
        vec![ctl('a'), kn(KeyKind::Backspace)],
        t("3"),
        t("10 "),
        t("su3"),
    ];
    let mut compared = 0;
    for pre in ["", "su3", "su3cl3", "100"] {
        for dropped in ["s", "su", "1", "20", "a8"] {
            for next in &nexts {
                for back in [true, false] {
                    for e in [&mut with, &mut without] {
                        e.reset(ResetMode::Discard);
                        e.set_ascii(false).unwrap();
                        if !pre.is_empty() {
                            typ(e, pre);
                        }
                    }
                    // Digit-row keys may show digits here (100, then 1): those are no unfinished syllable.
                    if typ(&mut with, dropped).preedit.ends_with(|c: char| c.is_ascii_digit()) {
                        continue;
                    }
                    for e in [&mut with, &mut without] {
                        e.set_ascii(true).unwrap();
                        if back {
                            e.set_ascii(false).unwrap();
                        }
                    }
                    for (i, &key) in next.iter().enumerate() {
                        assert!(k(&mut with, key) == k(&mut without, key), "{pre:?} + {dropped:?}, back {back}: key {i} ({:?})", key.kind as u32);
                    }
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 200, "{compared} compared");
}

/// The same with the digit layer on (the App's engine): digit-row keys that show only an unfinished syllable go under key scheme 1, as for rule 2n; digits stay,
/// and a tail behind digits is digits (docs/spec/english-mixed.md §7.4). Under key schemes 0 and 2 the keys are digits.
#[test]
fn a_lone_shift_drops_digit_row_keys_that_show_zhuyin_under_key_scheme_1() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    for (keys, shows, ms, others) in [
        ("1", "ㄅ", "", "1"),
        ("20", "ㄉㄢ", "", "20"),
        ("su31", "你ㄅ", "你", "你1"),
        ("su310", "你ㄅㄢ", "你", "你10"),
        ("10", "10", "10", "10"),
        ("2026", "2026", "2026", "2026"),
        ("12345", "1234ㄓ", "12345", "12345"),
    ] {
        for scheme in 0..3 {
            e.reset(ResetMode::Discard);
            e.set_ascii(false).unwrap();
            e.set_key_scheme(scheme).unwrap().unwrap();
            assert_eq!(typ(&mut e, keys).preedit, shows, "premise: scheme {scheme}, {keys}");
            let want = if scheme == 1 { ms } else { others };
            let o = e.set_ascii(true).unwrap();
            assert!(o.handled && o.commit.is_empty() && e.digits_typed().is_none(), "scheme {scheme}, {keys}");
            assert_eq!(o.preedit, want, "scheme {scheme}, {keys}");
            typ(&mut e, "hi");
            assert_eq!(kk(&mut e, KeyKind::Enter).commit, format!("{want}hi"), "scheme {scheme}, {keys}");
        }
    }
}

/// docs/spec/keys-and-composition.md §9.3: Space with a run open types a space unit, with Shift still held too.
#[test]
fn shift_space_in_the_ascii_state_types_the_space() {
    let shift_space = with_mod(KeyKind::Space, MOD_SHIFT);
    for scheme in 0..3 {
        for english in [false, true] {
            let what = format!("scheme {scheme}, mixing {english}");
            let mut e = ascii_behind_ni(scheme, english);
            let mut plain = ascii_behind_ni(scheme, english);
            assert_eq!(typ(&mut e, "HELLO").preedit, "你HELLO", "{what}");
            typ(&mut plain, "HELLO");
            let o = k(&mut e, shift_space);
            assert!(o == kk(&mut plain, KeyKind::Space), "{what}: field by field the plain Space's");
            assert!(o.handled && o.commit.is_empty() && o.preedit == "你HELLO " && !e.full_width(), "{what}");
            assert_eq!(typ(&mut e, "WORLD").preedit, "你HELLO WORLD", "{what}");
            let sent = kk(&mut e, KeyKind::Enter);
            assert!(sent.commit == "你HELLO WORLD" && sent.preedit.is_empty(), "{what}");

            // No run open, behind a token: key scheme 0 types the space; under 1 and 2 the key is the full-width toggle (§4.1.1, §4.1.2), which changes nothing shown.
            let mut e = ascii_behind_ni(scheme, english);
            typ(&mut e, "HI!");
            let o = k(&mut e, shift_space);
            assert!(o.handled && o.commit.is_empty(), "{what}");
            assert_eq!((o.preedit.as_str(), e.full_width()), if scheme == 0 { ("你HI! ", false) } else { ("你HI!", true) }, "{what}");
        }
    }
    // Nothing composed: the app gets the key under key scheme 0.
    let mut e = eng(1, Some(0));
    e.set_ascii(true).unwrap();
    let o = k(&mut e, shift_space);
    assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty());
    // Ctrl, Option, Command or Caps Lock with it: rule 1 passes the key on and the run stays open.
    for extra in [MOD_CONTROL, MOD_OPTION, MOD_COMMAND, MOD_CAPSLOCK] {
        let mut e = ascii_behind_ni(0, true);
        let before = typ(&mut e, "HELLO");
        let o = k(&mut e, with_mod(KeyKind::Space, MOD_SHIFT | extra));
        assert!(!o.handled && o == Output { handled: false, ..before }, "mod {extra}");
    }
    // The Space preference is a plain Space's (§4.1.4): commit mode does not send on Shift+Space.
    for behavior in 0..=2 {
        for scheme in 0..3 {
            let mut e = ascii_behind_ni(scheme, true);
            e.set_space_behavior(behavior).unwrap().unwrap();
            typ(&mut e, "HELLO");
            let o = k(&mut e, shift_space);
            assert!(o.commit.is_empty() && o.preedit == "你HELLO ", "scheme {scheme} behavior {behavior}");
        }
    }
    // A shell without the full-width state (`set_full_width_keys(false)`): a space with no run open either.
    let mut e = ascii_behind_ni(1, true);
    e.set_full_width_keys(false).unwrap();
    typ(&mut e, "HELLO");
    k(&mut e, shift_space);
    assert!(k(&mut e, shift_space).preedit == "你HELLO  " && !e.full_width());
}

/// `Ctrl+\` passes on in the ASCII state under every key scheme, as rule 1m's keys do: no `、`, and the run stays open. In Chinese mode it is the scheme's.
#[test]
fn ctrl_backslash_passes_on_in_the_ascii_state() {
    for scheme in 0..3 {
        for english in [false, true] {
            for typed in ["", "HELLO", "HI!"] {
                let what = format!("scheme {scheme}, mixing {english}, {typed:?}");
                let mut e = ascii_behind_ni(scheme, english);
                if !typed.is_empty() {
                    typ(&mut e, typed);
                }
                let before = e.set_ascii(true).unwrap();
                for key in [ctl('\\'), ctl(','), Key::ch('\\', MOD_CONTROL | MOD_SHIFT)] {
                    let o = k(&mut e, key);
                    assert!(!o.handled && o == Output { handled: false, ..before.clone() }, "{what}: {} mod {}", key.ch, key.modifiers);
                }
                assert_eq!(typ(&mut e, "x").preedit, format!("你{typed}x"), "{what}: the next key goes on as typed");
            }
        }
        // Nothing composed, and back in Chinese mode.
        let mut e = eng(1, Some(scheme));
        e.set_ascii(true).unwrap();
        let o = k(&mut e, ctl('\\'));
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "scheme {scheme}, empty");
        e.set_ascii(false).unwrap();
        let o = k(&mut e, ctl('\\'));
        assert!(o.handled == (scheme != 1) && o.preedit == if scheme == 1 { "" } else { "、" }, "scheme {scheme}, Chinese mode");
    }
}
