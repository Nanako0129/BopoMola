//! `set_candidate_forward` (docs/spec/keys-and-composition.md §6.1): under key scheme 0, Space and Down open the window over the range rule 15d
//! takes under key scheme 1, with the shown item first, and a pick moves the cursor to the end of its span. Every expectation is that rule's
//! result under key scheme 1, so the two schemes cannot drift apart; the keys inside the window stay key scheme 0's. Output has no Debug:
//! compare with `assert!(a == b)`.
use core::engine::*;
use core::Lexicon;
use std::sync::Arc;

/// The lexicon of `engine_scheme.rs`'s rule 15d test: 他很喜歡 (`w8 cp3vu3cj0 `), with 他很 and 喜歡 as words.
fn lex() -> Arc<Lexicon> {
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

const SENTENCE: &str = "w8 cp3vu3cj0 "; // ㄊㄚ ㄏㄣˇ ㄒㄧˇ ㄏㄨㄢ

/// `scheme` None never calls `set_key_scheme`; `forward` None never calls `set_candidate_forward`.
fn eng(scheme: Option<u32>, forward: Option<bool>, vertical: bool) -> Engine {
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    e.set_candidate_vertical(vertical).unwrap();
    if let Some(s) = scheme {
        assert!(e.set_key_scheme(s).unwrap().is_some());
    }
    if let Some(f) = forward {
        e.set_candidate_forward(f).unwrap();
    }
    e
}
fn k(e: &mut Engine, key: Key) -> Output {
    e.key(key).unwrap()
}
fn kk(e: &mut Engine, kind: KeyKind) -> Output {
    k(e, Key::new(kind))
}
fn typ(e: &mut Engine, s: &str) -> Output {
    let mut o = None;
    for c in s.chars() {
        o = Some(k(e, if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }));
    }
    o.unwrap()
}
fn lefts(e: &mut Engine, n: usize) {
    for _ in 0..n {
        kk(e, KeyKind::Left);
    }
}
fn same_window(a: &Output, b: &Output) -> bool {
    a.preedit == b.preedit
        && a.cursor_utf16 == b.cursor_utf16
        && a.candidates == b.candidates
        && a.selected == b.selected
        && a.first == b.first
        && a.vertical == b.vertical
        && (a.active_span_utf16_start, a.active_span_utf16_len) == (b.active_span_utf16_start, b.active_span_utf16_len)
}

/// The sentence typed, `back` Lefts, then `opener`.
fn opened(e: &mut Engine, back: usize, opener: KeyKind) -> Output {
    typ(e, SENTENCE);
    lefts(e, back);
    kk(e, opener)
}

#[test]
fn space_and_down_open_the_window_rule_15d_opens_at_every_cursor() {
    for vertical in [false, true] {
        for back in 0..=4 {
            for opener in [KeyKind::Space, KeyKind::Down] {
                let mut ms = eng(Some(1), None, vertical);
                let want = opened(&mut ms, back, KeyKind::Down);
                assert!(want.selected.is_some(), "premise: rule 15d opens a window ({back} left)");
                let mut e = eng(None, Some(true), vertical);
                let got = opened(&mut e, back, opener);
                assert!(same_window(&got, &want), "{back} left, vertical {vertical}: the window of rule 15d");
                // A pick replaces the span and moves the cursor to its end, as under key scheme 1; the next window starts there.
                for (a, b) in [(Key::ch('2', 0), Key::ch('2', 0)), (Key::new(KeyKind::Enter), Key::new(KeyKind::Enter))] {
                    let (w, g) = (k(&mut ms, a), k(&mut e, b));
                    assert!(g.preedit == w.preedit && g.cursor_utf16 == w.cursor_utf16, "{back} left: the pick");
                    let (w, g) = (kk(&mut ms, KeyKind::Down), kk(&mut e, opener));
                    assert!(same_window(&g, &w), "{back} left: the window after the pick");
                }
            }
        }
    }
}

#[test]
fn the_examples_of_the_spec() {
    // 你｜好 lists 好: here 他很喜｜歡 lists 歡, the shown item first; at the end the last unit (他很喜歡｜ lists 歡 too).
    for back in [1, 0] {
        let mut e = eng(None, Some(true), false);
        let o = opened(&mut e, back, KeyKind::Space);
        assert!(o.candidates == ["歡", "獾", "驩"] && o.selected == Some(0), "{back} left");
        assert!((o.active_span_utf16_start, o.active_span_utf16_len) == (3, 1));
    }
    // Mid-sentence the window covers the words starting at the cursor: 他很｜喜歡 lists 喜歡 first.
    let mut e = eng(None, Some(true), false);
    let o = opened(&mut e, 2, KeyKind::Space);
    assert!(o.candidates == ["喜歡", "喜", "洗", "徙"] && o.selected == Some(0));
    // The default lists the words ending at the cursor.
    let mut e = eng(None, None, false);
    let o = opened(&mut e, 2, KeyKind::Space);
    assert!(o.candidates[0] == "他很");
}

#[test]
fn off_is_the_default_output_by_output() {
    for opener in [KeyKind::Space, KeyKind::Down] {
        for back in 0..=4 {
            let mut a = eng(None, None, false);
            let mut b = eng(None, Some(false), false);
            assert!(opened(&mut a, back, opener) == opened(&mut b, back, opener));
            for key in [Key::ch('2', 0), Key::new(KeyKind::Down), Key::new(KeyKind::Space)] {
                assert!(k(&mut a, key) == k(&mut b, key));
            }
        }
    }
}

#[test]
fn an_unfinished_syllable_keeps_its_rules() {
    // Down on an unfinished syllable lists the prediction row as before (here none, so nothing opens); Space closes the syllable.
    for keys in ["w8 cp3vu", "w8 cp3vu3c"] {
        let mut a = eng(None, None, false);
        let mut b = eng(None, Some(true), false);
        assert!(typ(&mut a, keys) == typ(&mut b, keys));
        for (name, kind) in [("Down", KeyKind::Down), ("Space", KeyKind::Space)] {
            assert!(kk(&mut a, kind) == kk(&mut b, kind), "{keys}: {name}");
        }
    }
}

#[test]
fn the_keys_inside_the_window_stay_key_scheme_0s() {
    // Shift+, inside a scheme 0 window closes it and inserts ， at the cursor (rule 2); rule 2m of scheme 1 would eat it and keep the window.
    let mut e = eng(None, Some(true), false);
    opened(&mut e, 0, KeyKind::Space);
    let o = k(&mut e, Key::ch(',', MOD_SHIFT));
    assert!(o.selected.is_none() && o.preedit == "他很喜歡，");
    let mut ms = eng(Some(1), None, false);
    opened(&mut ms, 0, KeyKind::Down);
    assert!(k(&mut ms, Key::ch(',', MOD_SHIFT)).selected.is_some(), "premise: scheme 1 keeps its window");
    // Space inside the window pages (rule 3) instead of inserting a space unit.
    let mut e = eng(None, Some(true), false);
    opened(&mut e, 2, KeyKind::Space);
    let o = kk(&mut e, KeyKind::Space);
    assert!(o.selected.is_some() && o.preedit == "他很喜歡");
}

#[test]
fn an_open_window_keeps_the_range_it_opened_with() {
    for on in [true, false] {
        let mut e = eng(None, Some(on), false);
        let before = opened(&mut e, 2, KeyKind::Space);
        let snap = e.set_candidate_forward(!on).unwrap();
        assert!(same_window(&snap, &before), "the snapshot is the output before the call");
        let picked = kk(&mut e, KeyKind::Enter);
        let mut want = eng(None, Some(on), false);
        opened(&mut want, 2, KeyKind::Space);
        assert!(picked == kk(&mut want, KeyKind::Enter), "the pick follows the range the window opened with");
    }
}

#[test]
fn key_scheme_1_ignores_it() {
    for back in 0..=4 {
        let mut a = eng(Some(1), Some(false), false);
        let mut b = eng(Some(1), Some(true), false);
        for kind in [KeyKind::Space, KeyKind::Down] {
            assert!(opened(&mut a, back, kind) == opened(&mut b, back, kind), "{back} left");
            a.reset(ResetMode::Discard);
            b.reset(ResetMode::Discard);
        }
    }
}
