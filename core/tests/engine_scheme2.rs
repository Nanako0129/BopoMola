//! Key scheme 2 (docs/spec/keys-and-composition.md §4.1.2, `Engine::set_key_scheme(2)`): libchewing's symbol menu, the `Shift+Space` full-width state and punctuation
//! layout 2, on a toy lexicon (no model): the display of a composition is the first homophone, the marks go in as punctuation units, so every expectation is a mark or a menu item.
//! Output/Key hold input text and have no Debug: compare with `assert!(a == b)`.
use core::engine::*;
use core::learn::PUNCT_PREFIX;
use core::Lexicon;
use std::sync::Arc;

fn lex() -> Arc<Lexicon> {
    Arc::new(Lexicon::parse("ㄋㄧˇ 你 -1.0\nㄋㄧˇ 擬 -2.0\nㄋㄧ 妮 -1.0\nㄨㄛˇ 我 -1.0\n").unwrap())
}

const MENU: &str = "⋯\n※\n常用=，、。．\n括號=（）「」〔〕\n數字=〇一二三\n";

/// Scheme 2, punctuation layout 2, the toy symbol menu; horizontal windows.
fn eng() -> Engine {
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    assert!(e.set_key_scheme(2).unwrap().is_some());
    assert!(e.set_punct_layout(2).unwrap().is_some());
    assert!(e.set_symbol_menu(MENU.as_bytes()));
    e
}
fn k(e: &mut Engine, key: Key) -> Output {
    e.key(key).unwrap()
}
fn ch(e: &mut Engine, c: char) -> Output {
    k(e, Key::ch(c, 0))
}
fn sh(e: &mut Engine, c: char) -> Output {
    k(e, Key::ch(c, MOD_SHIFT))
}
fn ctl(e: &mut Engine, c: char) -> Output {
    k(e, Key::ch(c, MOD_CONTROL))
}
fn kind(e: &mut Engine, kind: KeyKind) -> Output {
    k(e, Key::new(kind))
}
fn typ(e: &mut Engine, s: &str) -> Output {
    let mut o = None;
    for c in s.chars() {
        o = Some(if c == ' ' { kind(e, KeyKind::Space) } else { ch(e, c) });
    }
    o.unwrap()
}
fn list(o: &Output) -> Vec<&str> {
    o.candidates.iter().map(String::as_str).collect()
}
/// The snapshot of the engine as it is (a setter that changes nothing shown).
fn snap(e: &mut Engine) -> Output {
    let on = e.full_width();
    e.set_full_width(on).unwrap()
}
fn is_punct_unit(e: &Engine, i: usize, mark: &str) -> bool {
    e.syllables().get(i).is_some_and(|s| s.strip_prefix(PUNCT_PREFIX) == Some(mark))
}

// ---------- the setting ----------

#[test]
fn scheme_2_and_layouts_2_3_are_accepted_and_out_of_range_is_not() {
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    for bad in [3u32, 4, u32::MAX] {
        assert!(e.set_key_scheme(bad).unwrap().is_none());
    }
    for bad in [4u32, u32::MAX] {
        assert!(e.set_punct_layout(bad).unwrap().is_none());
    }
    for good in [2u32, 1, 0, 2] {
        assert!(e.set_key_scheme(good).unwrap().is_some());
    }
    for good in [2u32, 3, 1, 0, 2] {
        assert!(e.set_punct_layout(good).unwrap().is_some());
    }
}

#[test]
fn punct_layout_3_falls_back_to_chewing_layout_2_on_zhuyin_under_scheme_2() {
    for (c, shift, mark) in KEYS {
        let mut e = eng();
        e.set_punct_layout(3).unwrap();
        let o = if shift { sh(&mut e, c) } else { ch(&mut e, c) };
        assert!(o.handled && o.preedit == mark && o.commit.is_empty(), "{} {c}: {mark}", if shift { "Shift+" } else { "" });
        assert!(is_punct_unit(&e, 0, mark), "the mark is a punctuation unit");
    }
    // Down list falls back to CHEWING_DOWN_ROWS (e.g. [ -> 「『《〈【〔, Shift+- -> —-－...).
    let mut e = eng();
    e.set_punct_layout(3).unwrap();
    ch(&mut e, '[');
    let d = kind(&mut e, KeyKind::Down);
    assert!(list(&d) == ["「", "『", "《", "〈", "【", "〔"], "{:?}", list(&d));

    let mut e = eng();
    e.set_punct_layout(3).unwrap();
    sh(&mut e, '-');
    let d = kind(&mut e, KeyKind::Down);
    assert_eq!(d.candidates[0], "—");

    // Partial half-width punctuation Down on Shift+- (bit 11) also falls back to layout 2's `—`.
    let mut e = eng();
    e.set_punct_layout(3).unwrap();
    e.set_half_punct(1 << 11).unwrap();
    let o = sh(&mut e, '-');
    assert_eq!(o.preedit, "_");
    let d = kind(&mut e, KeyKind::Down);
    assert_eq!(d.candidates[0..2], ["_", "—"]);
}

#[test]
fn leaving_scheme_1_with_the_backtick_leader_open_does_not_panic_under_scheme_2() {
    for to in [0u32, 2] {
        let mut e = Engine::with_lexicon(lex(), Layout::Standard);
        e.set_key_scheme(1).unwrap();
        let o = ch(&mut e, '`');
        assert!(o.handled, "scheme 1 opens the leader");
        e.set_key_scheme(to).unwrap();
        // The leader is gone: debug_assert!(key_scheme == 1) in the key path would panic on a stale one.
        let o = typ(&mut e, "su3");
        assert!(o.handled && !o.preedit.is_empty());
        let o = ch(&mut e, '`');
        assert!(o.handled, "scheme 2 (no menu file here): the key is eaten; scheme 0: the middle dot");
        let _ = kind(&mut e, KeyKind::Esc);
    }
}

// ---------- punctuation layout 2 ----------

/// (key, shift, mark) for every cell of libchewing's standard keyboard (the plain backtick is the menu).
const KEYS: [(char, bool, &str); 26] = [
    ('`', true, "～"), ('1', true, "！"), ('2', true, "＠"), ('3', true, "＃"), ('4', true, "＄"), ('5', true, "％"), ('6', true, "︿"), ('7', true, "＆"),
    ('8', true, "＊"), ('9', true, "（"), ('0', true, "）"), ('-', true, "—"), ('=', true, "＋"), ('[', true, "『"), (']', true, "』"), ('\\', true, "｜"),
    (';', true, "："), ('\'', true, "；"), (',', true, "，"), ('.', true, "。"), ('/', true, "？"),
    ('=', false, "＝"), ('[', false, "「"), (']', false, "」"), ('\\', false, "＼"), ('\'', false, "、"),
];

#[test]
fn every_punctuation_key_gives_libchewings_mark() {
    for (c, shift, mark) in KEYS {
        let mut e = eng();
        let o = if shift { sh(&mut e, c) } else { ch(&mut e, c) };
        assert!(o.handled && o.preedit == mark && o.commit.is_empty(), "{} {c}: {mark}", if shift { "Shift+" } else { "" });
        assert!(is_punct_unit(&e, 0, mark), "the mark is a punctuation unit");
    }
}

#[test]
fn layouts_0_and_1_keep_their_own_cells_under_scheme_2() {
    // Layout 0: ' is ‘, Shift+' is “, \ is 、, and Shift+- is not a mark (the key goes on).
    let mut e = eng();
    e.set_punct_layout(0).unwrap();
    assert!(ch(&mut e, '\'').preedit == "‘");
    kind(&mut e, KeyKind::Esc);
    assert!(sh(&mut e, '\'').preedit == "“");
    kind(&mut e, KeyKind::Esc);
    assert!(ch(&mut e, '\\').preedit == "、");
    kind(&mut e, KeyKind::Esc);
    assert!(!sh(&mut e, '-').handled, "layout 0 has no cell for Shift+-");
    // Layout 1: ' is 、, Shift+' is ；, Shift+6 is ︿.
    let mut e = eng();
    e.set_punct_layout(1).unwrap();
    assert!(ch(&mut e, '\'').preedit == "、");
    kind(&mut e, KeyKind::Esc);
    assert!(sh(&mut e, '6').preedit == "︿");
}

/// What Down lists under each mark: libchewing's row, the typed mark first (P1 §5 and the contract's 19-mark table).
#[test]
fn down_lists_the_row_of_the_mark_with_the_mark_first() {
    let expect: [(char, bool, &str); 26] = [
        ('`', true, "～"),
        ('1', true, "！Ⅰ¡"),
        ('2', true, "＠Ⅱ⊕⊙㊣﹫"),
        ('3', true, "＃Ⅲ﹟"),
        ('4', true, "＄Ⅳ€﹩￠∮￡￥"),
        ('5', true, "％Ⅴ"),
        ('6', true, "︿Ⅵ﹀︽︾"),
        ('7', true, "＆Ⅶ﹠"),
        ('8', true, "＊Ⅷ×※╳﹡☯☆★"),
        ('9', true, "（Ⅸ"),
        ('0', true, "）Ⅹ"),
        ('-', true, "—-－―–←→＿￣﹍﹉﹎﹊﹏﹋…‥¯⋯"),
        ('=', true, "＋±﹢"),
        ('[', true, "『「《〈【〔"),
        (']', true, "』」》〉】〕"),
        ('\\', true, "｜↑↓∣∥︳︴"),
        (';', true, "：；︰﹕"),
        ('\'', true, "；：︰﹕"),
        (',', true, "，←"),
        ('.', true, "。→．"),
        ('/', true, "？¿"),
        ('=', false, "＝≒≠≡≦≧﹦"),
        ('[', false, "「『《〈【〔"),
        (']', false, "」』》〉】〕"),
        ('\\', false, "＼↖↘﹨"),
        ('\'', false, "、＂＇…‥"),
    ];
    for ((c, shift, want), (c2, s2, _)) in expect.iter().zip(KEYS) {
        assert!((*c, *shift) == (c2, s2), "the two tables list the keys in one order");
        let mut e = eng();
        if *shift { sh(&mut e, *c) } else { ch(&mut e, *c) };
        let mut o = kind(&mut e, KeyKind::Down);
        assert!(o.selected == Some(0) && o.candidates[0] == want.chars().next().unwrap().to_string(), "{c}: the typed mark is the first item");
        // The window shows nine at a time; Space turns the page.
        let mut all = o.candidates.concat();
        while all.chars().count() < o.total as usize {
            o = kind(&mut e, KeyKind::Space);
            all.push_str(&o.candidates.concat());
        }
        assert!(all == *want, "{c} (shift {shift}): {want} got {all}");
    }
}

#[test]
fn the_19_everyday_marks_by_their_keys_and_down_positions() {
    // (mark, key, shift, 1-based item of the Down list or None for a direct key), the contract's table.
    let marks: [(&str, char, bool, Option<usize>); 19] = [
        ("，", ',', true, None), ("。", '.', true, None), ("、", '\'', false, None), ("；", '\'', true, None), ("：", ';', true, None), ("？", '/', true, None),
        ("！", '1', true, None), ("「", '[', false, None), ("」", ']', false, None), ("『", '[', true, None), ("』", ']', true, None), ("（", '9', true, None),
        ("）", '0', true, None), ("【", '[', false, Some(5)), ("】", ']', false, Some(5)), ("《", '[', false, Some(3)), ("》", ']', false, Some(3)),
        ("—", '-', true, None), ("…", '\'', false, Some(4)),
    ];
    for (mark, c, shift, idx) in marks {
        let mut e = eng();
        if shift { sh(&mut e, c) } else { ch(&mut e, c) };
        if let Some(i) = idx {
            let o = kind(&mut e, KeyKind::Down);
            assert!(o.candidates.get(i - 1).map(String::as_str) == Some(mark), "{mark}: item {i} of {:?}", list(&o));
            ch(&mut e, char::from_digit(i as u32, 10).unwrap());
        }
        let o = kind(&mut e, KeyKind::Enter);
        assert!(o.commit == mark, "{mark}");
    }
}

#[test]
fn a_mark_without_a_row_takes_the_usual_list_and_set_punctuation_overrides() {
    let mut e = eng();
    assert!(e.set_punctuation("「\tA\tB\n"));
    ch(&mut e, '[');
    let o = kind(&mut e, KeyKind::Down);
    assert!(list(&o) == ["「", "A", "B"], "an installed table is the whole list: {:?}", list(&o));
    // Layout 0 under scheme 2 lists as scheme 0 does: the built-in table, not the 55 rows.
    let mut e = eng();
    e.set_punct_layout(0).unwrap();
    ch(&mut e, '[');
    let o = kind(&mut e, KeyKind::Down);
    assert!(list(&o) == ["「", "『", "《", "〔", "｛", "〈", "【", "〖"], "{:?}", list(&o));
}

// ---------- the symbol menu ----------

#[test]
fn the_backtick_opens_the_first_level_and_a_digit_opens_the_second() {
    let mut e = eng();
    let o = ch(&mut e, '`');
    assert!(o.handled && o.selected == Some(0) && o.total == 5);
    assert!(list(&o) == ["⋯", "※", "常用", "括號", "數字"]);
    let o = ch(&mut e, '3');
    assert!(list(&o) == ["，", "、", "。", "．"] && o.selected == Some(0), "the second level of 常用: {:?}", list(&o));
    // Choosing a symbol inserts it at the cursor and closes the menu; nothing is sent.
    let o = ch(&mut e, '2');
    assert!(o.handled && o.commit.is_empty() && o.selected.is_none() && o.candidates.is_empty() && o.preedit == "、");
    assert!(is_punct_unit(&e, 0, "、"));
    assert!(kind(&mut e, KeyKind::Enter).commit == "、");
}

#[test]
fn a_leaf_of_the_first_level_is_inserted_at_once() {
    let mut e = eng();
    ch(&mut e, '`');
    let o = ch(&mut e, '1');
    assert!(o.preedit == "⋯" && o.selected.is_none() && o.commit.is_empty());
}

#[test]
fn esc_closes_the_whole_menu_at_either_level_and_the_next_opening_starts_at_the_first() {
    let mut e = eng();
    ch(&mut e, '`');
    let o = kind(&mut e, KeyKind::Esc);
    assert!(o.handled && o.selected.is_none() && o.candidates.is_empty() && o.preedit.is_empty());
    ch(&mut e, '`');
    ch(&mut e, '4');
    let o = kind(&mut e, KeyKind::Esc);
    assert!(o.handled && o.selected.is_none() && o.candidates.is_empty() && o.preedit.is_empty(), "Esc at the second level closes it all");
    let o = ch(&mut e, '`');
    assert!(list(&o) == ["⋯", "※", "常用", "括號", "數字"], "the first level again");
    // Backspace closes it too.
    let o = kind(&mut e, KeyKind::Backspace);
    assert!(o.selected.is_none() && o.candidates.is_empty());
}

#[test]
fn ctrl_0_and_ctrl_1_open_the_same_menu_and_other_ctrl_keys_pass_through() {
    for c in ['0', '1'] {
        let mut e = eng();
        let o = ctl(&mut e, c);
        assert!(o.handled && o.total == 5 && o.selected == Some(0), "Ctrl+{c}");
    }
    let mut e = eng();
    let o = ctl(&mut e, '2');
    assert!(!o.handled && o.selected.is_none(), "Ctrl+2 is the add-word key of the next slice: it still goes to the app");
}

#[test]
fn the_menu_opens_over_a_composition_and_inserts_at_the_cursor() {
    let mut e = eng();
    typ(&mut e, "su3ji3"); // 你 我
    kind(&mut e, KeyKind::Left); // the cursor between the two
    ch(&mut e, '`');
    ch(&mut e, '3');
    let o = ch(&mut e, '3');
    assert!(o.preedit == "你。我", "inserted before 我: {}", o.preedit);
    assert!(is_punct_unit(&e, 1, "。") && !e.syllables()[0].starts_with(PUNCT_PREFIX));
}

#[test]
fn an_unfinished_syllable_or_an_open_window_or_no_file_eats_the_key() {
    let mut e = eng();
    typ(&mut e, "s");
    let before = snap(&mut e).preedit;
    let o = ch(&mut e, '`');
    assert!(o.handled && o.selected.is_none() && o.preedit == before, "the unfinished ㄋ stays and no menu opens");
    let o = ctl(&mut e, '1');
    assert!(o.handled && o.selected.is_none() && o.preedit == before);
    // An open candidate window.
    let mut e = eng();
    typ(&mut e, "su3");
    kind(&mut e, KeyKind::Down);
    let o = ch(&mut e, '`');
    assert!(o.handled && o.selected.is_some() && o.total == 2, "the lexicon window stays: {:?}", list(&o));
    // No file: the key is eaten.
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    e.set_key_scheme(2).unwrap();
    e.set_punct_layout(2).unwrap();
    let o = ch(&mut e, '`');
    assert!(o.handled && o.selected.is_none() && o.preedit.is_empty());
    assert!(!e.set_symbol_menu(b"\xff\xfe"), "a file that is not UTF-8 gives no menu");
}

#[test]
fn the_open_menu_eats_every_key_but_a_windows() {
    let mut e = eng();
    ch(&mut e, '`');
    for key in [Key::ch('a', 0), Key::ch('a', MOD_SHIFT), Key::ch('[', 0), Key::ch('3', MOD_CONTROL), Key::new(KeyKind::Tab), Key::new(KeyKind::Home), Key::ch('`', 0)] {
        let o = k(&mut e, key);
        assert!(o.handled && o.selected == Some(0) && o.total == 5 && o.preedit.is_empty() && o.commit.is_empty());
    }
    // Arrows and Space move the selection; a digit beyond the list does nothing.
    let o = kind(&mut e, KeyKind::Right);
    assert!(o.selected == Some(1));
    let o = ch(&mut e, '9');
    assert!(o.selected == Some(1) && o.total == 5, "no item 9");
}

#[test]
fn a_mouse_pick_descends_and_inserts_like_a_digit() {
    let mut e = eng();
    ch(&mut e, '`');
    let o = e.pick(4).unwrap().unwrap(); // 數字
    assert!(list(&o) == ["〇", "一", "二", "三"]);
    let o = e.pick(0).unwrap().unwrap();
    assert!(o.preedit == "〇" && o.selected.is_none());
    // The inserted cell's reading starts with the punctuation prefix, so no word can be learned or added from it.
    assert!(is_punct_unit(&e, 0, "〇"));
}

#[test]
fn vertical_windows_work_the_same() {
    let mut e = eng();
    e.set_candidate_vertical(true).unwrap();
    let o = ch(&mut e, '`');
    assert!(o.vertical == 1 && o.total == 5);
    let o = kind(&mut e, KeyKind::Down);
    assert!(o.selected == Some(1));
    let o = kind(&mut e, KeyKind::Enter); // ※, a leaf
    assert!(o.preedit == "※" && o.selected.is_none());
}

#[test]
fn schemes_0_and_1_do_not_open_the_menu() {
    for scheme in [0u32, 1] {
        let mut e = Engine::with_lexicon(lex(), Layout::Standard);
        e.set_key_scheme(scheme).unwrap();
        assert!(e.set_symbol_menu(MENU.as_bytes()));
        let o = ch(&mut e, '`');
        assert!(o.selected.is_none() && o.candidates.is_empty(), "scheme {scheme}");
        let o = ctl(&mut e, '1');
        assert!(o.selected.is_none() && !o.handled, "scheme {scheme}: Ctrl+1 goes on");
    }
}

#[test]
fn the_shipped_file_is_found_in_the_data_folder() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).expect("the engine builds on data/lexicon");
    e.set_key_scheme(2).unwrap();
    let o = ch(&mut e, '`');
    assert!(o.total == 22 && o.candidates[0] == "⋯" && o.candidates[1] == "※");
    let o = ch(&mut e, '3'); // 常用符號
    assert!(o.total == 30 && o.candidates[0] == "，");
}

// ---------- the full-width state ----------

#[test]
fn shift_space_toggles_the_state_and_changes_nothing_shown() {
    let mut e = eng();
    assert!(!e.full_width());
    let o = k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(o.handled && o.commit.is_empty() && o.preedit.is_empty() && e.full_width());
    k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(!e.full_width());
    // Over a composition (Chinese mode) it toggles too.
    typ(&mut e, "su3");
    let before = snap(&mut e).preedit;
    let o = k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(e.full_width() && o.preedit == before && o.commit.is_empty());
}

#[test]
fn shift_space_with_an_unfinished_syllable_is_the_space_that_closes_it() {
    let mut e = eng();
    typ(&mut e, "su");
    let o = k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(!e.full_width() && o.handled && !o.preedit.is_empty());
    assert!(e.syllables() == ["ㄋㄧ"]);
}

#[test]
fn the_state_is_set_and_read_by_the_shell_and_only_acts_under_scheme_2() {
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    e.set_full_width(true).unwrap();
    assert!(e.full_width());
    // Scheme 0: Space on an empty composition goes to the app, as always.
    let o = kind(&mut e, KeyKind::Space);
    assert!(!o.handled);
    e.set_key_scheme(2).unwrap();
    let o = kind(&mut e, KeyKind::Space);
    assert!(o.handled && o.commit == "\u{3000}");
    // It survives a reset.
    e.reset(ResetMode::Discard);
    assert!(e.full_width());
}

#[test]
fn chinese_mode_full_width_changes_the_space_and_the_shifted_letters_only() {
    let mut e = eng();
    e.set_full_width(true).unwrap();
    let o = kind(&mut e, KeyKind::Space);
    assert!(o.handled && o.commit == "\u{3000}" && o.preedit.is_empty());
    let o = sh(&mut e, 'a');
    assert!(o.handled && o.commit == "Ａ" && o.preedit.is_empty());
    // Letters and digits stay Zhuyin; a mark of the punctuation table stays as it is.
    let o = ch(&mut e, 's');
    assert!(o.preedit == "ㄋ");
    kind(&mut e, KeyKind::Esc);
    let o = sh(&mut e, ',');
    assert!(o.preedit == "，");
    kind(&mut e, KeyKind::Esc);
    // Over a composition the capital becomes a unit.
    typ(&mut e, "su3");
    let o = sh(&mut e, 'b');
    assert!(o.commit.is_empty() && o.preedit.ends_with('Ｂ'), "{}", o.preedit);
    assert!(is_punct_unit(&e, 1, "Ｂ"));
    // Off: Shift+letter is the English run it was, Space on an empty composition goes on.
    let mut e = eng();
    assert!(!kind(&mut e, KeyKind::Space).handled);
}

#[test]
fn ascii_state_full_width_turns_every_printable_character_into_a_full_width_unit() {
    let mut e = eng();
    e.set_ascii(true).unwrap();
    // Off: a letter goes on the English run as typed.
    let o = ch(&mut e, 'a');
    assert!(o.preedit == "a");
    e.reset(ResetMode::Discard);
    // Shift+Space toggles in the ASCII state too.
    k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(e.full_width());
    let pairs = [('a', "ａ"), ('Z', "Ｚ"), ('1', "１"), ('!', "！"), ('~', "～"), ('-', "－"), ('/', "／"), ('_', "—"), ('"', "”"), ('\'', "’"), ('`', "‵"),
        ('[', "〔"), (']', "〕"), (',', "，"), ('.', "。"), (';', "；"), ('{', "｛"), ('|', "｜")];
    for (c, full) in pairs {
        let o = ch(&mut e, c);
        assert!(o.handled && o.commit.is_empty() && o.preedit == full, "{c} gives {full}, got {}", o.preedit);
        e.reset(ResetMode::Discard);
    }
    let o = kind(&mut e, KeyKind::Space);
    assert!(o.handled && o.preedit == "\u{3000}");
    e.reset(ResetMode::Discard);
    // With the state off again an open run keeps Shift+Space as its own key: it does not toggle.
    k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(!e.full_width());
    typ(&mut e, "ab");
    k(&mut e, Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT });
    assert!(!e.full_width());
}
