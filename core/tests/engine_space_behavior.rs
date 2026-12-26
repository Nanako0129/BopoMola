//! `set_space_behavior` (docs/spec/keys-and-composition.md §4.1.4): what a plain Space does on a composition, in every key scheme, Zhuyin layouts
//! only. 0 the rules as they are, 1 commit and a space at the end (a space unit elsewhere), 2 a space unit at the cursor. Output has no Debug:
//! compare with `assert!(a == b)`.
use core::engine::*;
use std::sync::Arc;

/// ㄋㄧˇ (`su3`), ㄏㄠˇ (`cl3`), ㄇㄛ (`ai`) and 你好: the toy lexicon of the tests below.
fn lex() -> Arc<core::Lexicon> {
    Arc::new(core::Lexicon::parse("ㄋㄧˇ 你 -1\nㄋㄧˇ 祢 -2\nㄏㄠˇ 好 -1\nㄏㄠˇ 郝 -2\nㄋㄧˇ-ㄏㄠˇ 你好 -0.1\nㄇㄛ 摸 -1\nㄟˋ 欸 -1\n").unwrap())
}

/// English mixing on (so 16a and runs are reachable); `scheme` None never calls `set_key_scheme`, `behavior` None never calls `set_space_behavior`.
fn eng_in(layout: Layout, scheme: Option<u32>, behavior: Option<u32>) -> Engine {
    let mut e = Engine::with_lexicon(lex(), layout);
    e.set_english(true).unwrap();
    e.set_english_overwrite(false).unwrap();
    if let Some(s) = scheme {
        assert!(e.set_key_scheme(s).unwrap().is_some());
    }
    if let Some(b) = behavior {
        assert!(e.set_space_behavior(b).unwrap().is_some());
    }
    e
}
fn eng(scheme: Option<u32>, behavior: Option<u32>) -> Engine {
    eng_in(Layout::Standard, scheme, behavior)
}
const SPACE: Key = Key { kind: KeyKind::Space, ch: '\0', modifiers: 0 };
fn k(e: &mut Engine, key: Key) -> Output {
    e.key(key).unwrap()
}
/// ' ' is Space, an upper-case letter is Shift+letter.
fn typ(e: &mut Engine, s: &str) -> Output {
    let mut o = None;
    for c in s.chars() {
        let key = match c {
            ' ' => SPACE,
            c if c.is_ascii_uppercase() => Key::ch(c.to_ascii_lowercase(), MOD_SHIFT),
            c => Key::ch(c, 0),
        };
        o = Some(k(e, key));
    }
    o.unwrap()
}

#[test]
fn the_default_is_the_rules_as_they_are_and_bad_values_change_nothing() {
    for scheme in [None, Some(1), Some(2)] {
        let (mut a, mut b) = (eng(scheme, None), eng(scheme, Some(0)));
        assert_eq!(a.space_behavior(), 0);
        assert!(b.set_space_behavior(3).unwrap().is_none());
        assert!(b.set_space_behavior(256).unwrap().is_none());
        assert!(b.set_space_behavior(u32::MAX).unwrap().is_none());
        assert_eq!(b.space_behavior(), 0);
        for c in "su3cl3 Hello ai  ".chars() {
            let key = if c == ' ' { SPACE } else { Key::ch(c, 0) };
            assert!(k(&mut a, key) == k(&mut b, key), "{scheme:?} {c:?}");
        }
    }
    let mut e = eng(None, Some(0));
    typ(&mut e, "su3");
    let o = k(&mut e, SPACE);
    assert!(o.commit.is_empty() && o.candidates == ["你", "祢"], "rule 15 opens the window");
}

#[test]
fn commit_sends_what_is_shown_and_one_space_at_the_end() {
    for scheme in [None, Some(1), Some(2)] {
        let mut e = eng(scheme, Some(1));
        typ(&mut e, "su3cl3");
        let o = k(&mut e, SPACE);
        assert!(o.handled && o.commit == "你好 " && o.preedit.is_empty() && o.candidates.is_empty(), "{scheme:?}");
        assert!(typ(&mut e, "cl3").preedit == "好", "{scheme:?}: a new composition starts without Enter");
    }
}

#[test]
fn compose_types_a_space_unit_and_the_text_stays_editable() {
    for scheme in [None, Some(2)] {
        let mut e = eng(scheme, Some(2));
        let o = typ(&mut e, "su3 cl3 ");
        assert!(o.preedit == "你 好 " && o.commit.is_empty() && o.candidates.is_empty(), "{scheme:?}");
        k(&mut e, Key::new(KeyKind::Home));
        let o = k(&mut e, Key::new(KeyKind::Down));
        assert!(o.candidates == ["你", "祢"], "{scheme:?}: Down still opens the window");
        assert!(e.pick(1).unwrap().unwrap().preedit == "祢 好 ", "{scheme:?}");
    }
}

#[test]
fn in_the_middle_or_at_the_start_both_type_a_space_unit() {
    for b in [1, 2] {
        for scheme in [None, Some(1), Some(2)] {
            let mut e = eng(scheme, Some(b));
            typ(&mut e, "su3cl3");
            k(&mut e, Key::new(KeyKind::Left));
            let o = k(&mut e, SPACE);
            assert!(o.preedit == "你 好" && o.commit.is_empty() && o.cursor_utf16 == 2, "{b} {scheme:?}");
            assert!(k(&mut e, Key::new(KeyKind::Backspace)).preedit == "你好", "{b} {scheme:?}");
            k(&mut e, Key::new(KeyKind::Home));
            let o = k(&mut e, SPACE);
            assert!(o.preedit == " 你好" && o.commit.is_empty() && o.cursor_utf16 == 1, "{b} {scheme:?}");
        }
    }
}

#[test]
fn an_unfinished_syllable_and_an_open_window_keep_their_space() {
    for b in [1, 2] {
        for scheme in [None, Some(1), Some(2)] {
            let mut on = eng(scheme, Some(b));
            let mut off = eng(scheme, Some(0));
            for e in [&mut on, &mut off] {
                typ(e, "su3ai");
            }
            assert!(k(&mut on, SPACE) == k(&mut off, SPACE), "{b} {scheme:?}: Space closes the syllable (rule 10)");
            let mut on = eng(scheme, Some(b));
            let mut off = eng(scheme, Some(0));
            for e in [&mut on, &mut off] {
                typ(e, "su3");
                k(e, Key::new(KeyKind::Down));
            }
            assert!(k(&mut on, SPACE) == k(&mut off, SPACE), "{b} {scheme:?}: the window's Space");
        }
    }
}

#[test]
fn an_empty_composition_still_passes_space_on() {
    for b in [1, 2] {
        for scheme in [None, Some(1), Some(2)] {
            let mut e = eng(scheme, Some(b));
            let o = k(&mut e, SPACE);
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "{b} {scheme:?}");
        }
    }
}

#[test]
fn a_modified_space_keeps_the_rules() {
    for b in [1, 2] {
        for scheme in [None, Some(1), Some(2)] {
            for m in [MOD_SHIFT, MOD_CONTROL] {
                let mut on = eng(scheme, Some(b));
                let mut off = eng(scheme, Some(0));
                for e in [&mut on, &mut off] {
                    typ(e, "su3");
                }
                let key = Key { kind: KeyKind::Space, ch: '\0', modifiers: m };
                assert!(k(&mut on, key) == k(&mut off, key), "{b} {scheme:?} mod {m}");
            }
        }
    }
}

/// Key scheme 1's rule 15m is the compose mode: output by output the same, and commit mode differs only at the end of the composition.
#[test]
fn key_scheme_1_compose_is_rule_15m() {
    let mut on = eng(Some(1), Some(2));
    let mut off = eng(Some(1), Some(0));
    for c in "su3 cl3 ".chars() {
        let key = if c == ' ' { SPACE } else { Key::ch(c, 0) };
        assert!(k(&mut on, key) == k(&mut off, key), "{c:?}");
    }
    let mut ms = eng(Some(1), Some(1));
    typ(&mut ms, "su3");
    assert!(k(&mut ms, SPACE).commit == "你 ", "commit mode before rule 15m at the end");
}

/// An open English run (Chinese mode): the rules as they are end it with the first Space and type the space with the second (§5.4);
/// the preference does both in one press.
#[test]
fn an_english_run_ends_and_the_space_follows_in_one_press() {
    let mut off = eng(None, Some(0));
    assert!(typ(&mut off, "Hi").preedit == "Hi");
    assert!(k(&mut off, SPACE).preedit == "Hi", "the rules as they are: the first Space only ends the run");
    let mut on = eng(None, Some(2));
    typ(&mut on, "su3Hi");
    let o = k(&mut on, SPACE);
    assert!(o.preedit == "你Hi " && o.commit.is_empty());
    let mut on = eng(None, Some(1));
    typ(&mut on, "su3Hi");
    let o = k(&mut on, SPACE);
    assert!(o.commit == "你Hi " && o.preedit.is_empty());
}

/// Right after an English token (rule 16a) compose mode types the same space unit, and commit mode commits at the end.
#[test]
fn after_an_english_token_compose_is_rule_16a() {
    // Reach the token the same way (the rules as they are: the first Space ends the run), then set the preference.
    let mut off = eng(None, Some(0));
    let mut on = eng(None, Some(0));
    let mut c = eng(None, Some(0));
    for e in [&mut off, &mut on, &mut c] {
        assert!(typ(e, "Hi ").preedit == "Hi");
    }
    on.set_space_behavior(2).unwrap();
    c.set_space_behavior(1).unwrap();
    let o = k(&mut off, SPACE);
    assert!(o.preedit == "Hi " && k(&mut on, SPACE) == o);
    assert!(k(&mut c, SPACE).commit == "Hi ");
}

#[test]
fn the_ascii_state_types_the_space_in_one_press_or_commits() {
    for b in [1, 2] {
        let mut e = eng(None, Some(b));
        typ(&mut e, "su3");
        e.set_ascii(true).unwrap();
        typ(&mut e, "pr");
        let o = k(&mut e, SPACE);
        if b == 1 {
            assert!(o.commit == "你pr " && o.preedit.is_empty());
        } else {
            assert!(o.preedit == "你pr " && o.commit.is_empty());
        }
        e.set_ascii(false).unwrap();
        assert!(typ(&mut e, "cl3").preedit == if b == 1 { "好" } else { "你pr 好" });
    }
}

/// Key scheme 2's full-width state (§4.1.2): the space the preference types is U+3000, in Chinese mode and in the ASCII state.
#[test]
fn key_scheme_2_full_width_types_a_full_width_space() {
    for b in [1, 2] {
        let mut e = eng(Some(2), Some(b));
        e.set_full_width(true).unwrap();
        typ(&mut e, "su3");
        let o = k(&mut e, SPACE);
        if b == 1 {
            assert!(o.commit == "你\u{3000}" && o.preedit.is_empty(), "{b}");
        } else {
            assert!(o.preedit == "你\u{3000}" && o.commit.is_empty(), "{b}");
        }
        let mut e = eng(Some(2), Some(b));
        e.set_full_width(true).unwrap();
        typ(&mut e, "su3");
        e.set_ascii(true).unwrap();
        let o = k(&mut e, SPACE);
        if b == 1 {
            assert!(o.commit == "你\u{3000}" && o.preedit.is_empty(), "{b}: ASCII state");
        } else {
            assert!(o.preedit == "你\u{3000}" && o.commit.is_empty(), "{b}: ASCII state");
        }
    }
}

#[test]
fn an_open_symbol_menu_keeps_its_space() {
    for b in [1, 2] {
        let mut on = eng(Some(2), Some(b));
        let mut off = eng(Some(2), Some(0));
        for e in [&mut on, &mut off] {
            assert!(e.set_symbol_menu("常用=，、。．\n括號=（）「」\n".as_bytes()));
            typ(e, "su3");
            assert!(k(e, Key::ch('`', 0)).candidates.len() > 1, "the menu is open");
        }
        assert!(k(&mut on, SPACE) == k(&mut off, SPACE), "{b}");
    }
}

/// Double Pinyin and Hanyu Pinyin keep Space as their choosing key: the preference changes nothing there.
#[test]
fn double_pinyin_and_hanyu_pinyin_ignore_it() {
    for layout in [Layout::Flypy, Layout::Pinyin] {
        for b in [1, 2] {
            let mut on = eng_in(layout, None, Some(b));
            let mut off = eng_in(layout, None, Some(0));
            for c in "nihao  ni ".chars() {
                let key = if c == ' ' { SPACE } else { Key::ch(c, 0) };
                assert!(k(&mut on, key) == k(&mut off, key), "{b} {c:?}");
            }
        }
    }
}

#[test]
fn changing_it_commits_nothing_and_shows_nothing_new() {
    let mut e = eng(None, Some(0));
    let before = typ(&mut e, "su3cl");
    let o = e.set_space_behavior(1).unwrap().unwrap();
    assert!(o.handled && o.commit.is_empty() && o.preedit == before.preedit && o.cursor_utf16 == before.cursor_utf16);
    typ(&mut e, "3");
    assert!(k(&mut e, SPACE).commit == "你好 ");
    typ(&mut e, "cl3");
    assert!(k(&mut e, SPACE).commit == "好 ", "a commit keeps the preference");
    e.reset(ResetMode::Discard);
    typ(&mut e, "su3");
    assert!(k(&mut e, SPACE).commit == "你 ", "so does reset");
}

/// The 128-unit cap (§5.2): space units count, the cap's commit goes out once, and no space is lost or doubled.
#[test]
fn spaces_across_the_cap_are_neither_lost_nor_doubled() {
    for scheme in [None, Some(2)] {
        let mut e = eng(scheme, Some(2));
        typ(&mut e, "su3");
        let mut sent = String::new();
        for _ in 0..140 {
            let o = k(&mut e, SPACE);
            sent.push_str(&o.commit);
            if !o.handled {
                sent.push(' '); // the app types a Space passed on
            }
        }
        sent.push_str(&e.reset(ResetMode::Commit).commit);
        assert!(sent == format!("你{}", " ".repeat(140)), "{scheme:?}");
    }
}

/// §4.1.4: Space that turns an unfinished syllable's keys into English (the revert (c) of english-mixed.md §3.4; with raw preedit on this is
/// how a typed English word usually ends) types the space in the same press under 1 and 2; one the keys close into Chinese is still tone 1.
#[test]
fn space_that_turns_keys_into_english_also_types_the_space() {
    for raw in [false, true] {
        let mut a = eng(None, None);
        a.set_english_raw_preedit(raw).unwrap();
        let o = typ(&mut a, "hello ");
        assert!(o.preedit == "hello" && o.commit.is_empty(), "original: the first Space only makes the token");
        assert!(typ(&mut a, " ").preedit == "hello ");

        let mut c = eng(None, Some(2));
        c.set_english_raw_preedit(raw).unwrap();
        let o = typ(&mut c, "su3hello ");
        assert!(o.preedit == "你hello " && o.commit.is_empty() && c.pending_units().is_empty());
        assert!(typ(&mut c, " ").preedit == "你hello  ", "the next Space is an ordinary space unit");

        let mut s = eng(None, Some(1));
        s.set_english_raw_preedit(raw).unwrap();
        let o = typ(&mut s, "su3hello ");
        assert!(o.commit == "你hello " && o.preedit.is_empty());

        // A syllable the Space closes into Chinese is tone 1 and nothing more, in every mode.
        for b in [None, Some(1), Some(2)] {
            let mut z = eng(None, b);
            z.set_english_raw_preedit(raw).unwrap();
            let o = typ(&mut z, "ai ");
            assert!(o.preedit == "摸" && o.commit.is_empty());
        }
        // Behind the cursor (not at the end) commit mode types the unit instead of committing.
        let mut m = eng(None, Some(1));
        m.set_english_raw_preedit(raw).unwrap();
        typ(&mut m, "su3");
        k(&mut m, Key::new(KeyKind::Left));
        let o = typ(&mut m, "hello ");
        assert!(o.commit.is_empty() && o.preedit == "hello 你");
    }
}

/// Key scheme 0 or 2 on the Eten layout: the preference is the layout's too (`ne3` is ㄋㄧˇ, `hz3` ㄏㄠˇ there).
#[test]
fn the_eten_layout_takes_the_preference() {
    for scheme in [None, Some(2)] {
        let mut c = eng_in(Layout::Eten, scheme, Some(1));
        let o = typ(&mut c, "ne3hz3 ");
        assert!(o.commit == "你好 " && o.preedit.is_empty(), "{scheme:?}");
        let mut p = eng_in(Layout::Eten, scheme, Some(2));
        let o = typ(&mut p, "ne3hz3 ");
        assert!(o.preedit == "你好 " && o.commit.is_empty(), "{scheme:?}");
        // The unfinished syllable's Space is still tone 1 there (`ma` is ㄇㄛ).
        let mut t = eng_in(Layout::Eten, scheme, Some(2));
        assert!(typ(&mut t, "mo ").preedit == "摸", "{scheme:?}");
    }
}

/// The unit cap (128 in every key scheme) reached by the English token the Space made: the space follows the cap's commit, as it does
/// after a run (`pref_space_after_run`); commit mode sends all of it with the space.
#[test]
fn space_after_keys_turned_english_at_the_unit_cap() {
    let before = 127;
    for scheme in [None, Some(2), Some(1)] {
        let keys = format!("{}hello ", "su3".repeat(before));
        let mut c = eng(scheme, Some(1));
        c.set_english_raw_preedit(true).unwrap();
        let o = typ(&mut c, &keys);
        assert!(o.commit == format!("{}hello ", "你".repeat(before)) && o.preedit.is_empty(), "{scheme:?} commit: {:?} / {:?}", o.commit, o.preedit);
        let mut p = eng(scheme, Some(2));
        let mut sent = String::new();
        let mut last = None;
        for ch in keys.chars() {
            let o = k(&mut p, if ch == ' ' { SPACE } else { Key::ch(ch, 0) });
            sent.push_str(&o.commit);
            last = Some(o);
        }
        let shown = last.unwrap().preedit;
        assert!(format!("{sent}{shown}") == format!("{}hello ", "你".repeat(before)) && shown.ends_with(' '), "{scheme:?} compose: {sent:?} / {shown:?}");
    }
}
