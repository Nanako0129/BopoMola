//! Raw-key display is opt-in; it does not change parsing or candidate selection. Backspace on the raw keys takes the last key shown
//! (docs/spec/english-mixed.md §17).
use core::engine::*;
use std::sync::Arc;

fn engine() -> Engine {
    let lex = core::Lexicon::parse("ㄋㄧˇ 你 -1\nㄏㄠˇ 好 -1\nㄋㄧˇ-ㄏㄠˇ 你好 -0.1\nㄍㄜ 歌 -1\nㄇㄛ 摸 -1\nㄧ 😀 -1\n").unwrap();
    let mut e = Engine::with_lexicon(Arc::new(lex), Layout::Standard);
    e.set_english(true).unwrap();
    e.set_english_overwrite(false).unwrap();
    e
}

fn keys(e: &mut Engine, text: &str) -> Output {
    let mut out = e.set_english_raw_preedit(true).unwrap();
    for c in text.chars() {
        out = e.key(if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }).unwrap();
    }
    out
}

#[test]
fn raw_keys_become_chinese_at_the_existing_closing_key() {
    let mut e = engine();
    let raw = keys(&mut e, "su");
    assert!(raw.preedit == "su" && raw.cursor_utf16 == 2 && raw.commit.is_empty());
    assert!(raw.english_run_utf16_len == 0, "an unfinished syllable is not an English run");
    assert!(e.pending_units() == ["ㄋㄧ"]);
    let closed = keys(&mut e, "3cl3");
    assert!(closed.preedit == "你好" && closed.commit.is_empty());
    assert!(e.syllables() == ["ㄋㄧˇ", "ㄏㄠˇ"]);
    e.reset(ResetMode::Discard);
    assert!(keys(&mut e, "ai ").preedit == "摸", "Space still closes tone 1");
}

#[test]
fn enter_and_focus_loss_send_the_visible_raw_keys() {
    for reset in [false, true] {
        let mut e = engine();
        keys(&mut e, "su3cl");
        let o = if reset { e.reset(ResetMode::Commit) } else { e.key(Key::new(KeyKind::Enter)).unwrap() };
        assert!(o.commit == "你cl" && o.preedit.is_empty());
        assert!(e.syllables().is_empty() && e.pending_units().is_empty());
    }
    let mut e = engine();
    keys(&mut e, "su");
    let o = e.reset(ResetMode::Discard);
    assert!(o.commit.is_empty() && o.preedit.is_empty());
    keys(&mut e, "su3cl");
    assert!(e.reset(ResetMode::CommitFinished).commit == "你", "finished-only reset still drops the unfinished syllable");
    keys(&mut e, "su");
    let o = e.key(Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
    assert!(!o.handled && o.commit == "su" && o.preedit.is_empty());
}

#[test]
fn backspace_takes_the_last_raw_key_and_escape_cancels_the_syllable() {
    let mut e = engine();
    assert!(keys(&mut e, "eke").preedit == "eke");
    let o = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert!(o.preedit == "ek" && e.pending_units() == ["ㄍㄜ"], "the last key shown goes; the Zhuyin is that of `ek`");
    let o = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert!(o.preedit == "e" && e.pending_units() == ["ㄍ"]);
    keys(&mut e, "k");
    assert!(e.key(Key::new(KeyKind::Esc)).unwrap().preedit.is_empty());
    // A reverted run's Escape explicitly asks for Zhuyin: the display choice must not hide that recovery.
    e.set_english_overwrite(true).unwrap();
    keys(&mut e, "su");
    keys(&mut e, "s");
    assert!(e.key(Key::new(KeyKind::Esc)).unwrap().preedit == "ㄋㄧ");
}

/// The keys of one column replace each other (`swift` is ㄔㄛ inside), so the column rule used to leave only the keys still in a column
/// (`t`). Backspace now goes back one shown key at a time, and what is left closes as if only those keys had been typed.
#[test]
fn backspace_goes_back_one_shown_key_at_a_time() {
    let bs = Key::new(KeyKind::Backspace);
    let mut e = engine();
    assert!(keys(&mut e, "swift").preedit == "swift" && e.pending_units() == ["ㄔㄛ"]);
    for want in ["swif", "swi", "sw", "s", ""] {
        let o = e.key(bs).unwrap();
        assert!(o.handled && o.preedit == want, "{want:?}");
        let mut fresh = engine();
        let f = keys(&mut fresh, want);
        assert!(e.pending_units() == fresh.pending_units() && o.preedit == f.preedit && o.cursor_utf16 == f.cursor_utf16);
    }
    assert!(e.pending_units().is_empty() && e.unfinished_span() == (0, 0));
    // What is left closes as typing it would: `aiu` back to `ai`, then Space, is 摸.
    let mut e = engine();
    assert!(keys(&mut e, "aiu").preedit == "aiu" && e.pending_units() == ["ㄇㄧㄛ"], "premise: still one unfinished syllable");
    e.key(bs).unwrap();
    assert!(keys(&mut e, " ").preedit == "摸" && e.syllables() == ["ㄇㄛ"]);
    // In the middle of a composition too: the cursor stays after the unfinished keys.
    let mut e = engine();
    keys(&mut e, "u su3");
    e.key(Key::new(KeyKind::Left)).unwrap();
    keys(&mut e, "hello");
    let o = e.key(bs).unwrap();
    assert!(o.preedit == "😀hell你" && o.cursor_utf16 == 6);
}

/// Esc puts the Zhuyin back. A full, unedited record still shows every key and Backspace takes just one.
#[test]
fn backspace_keeps_the_column_rule_only_where_the_zhuyin_is_shown() {
    let bs = Key::new(KeyKind::Backspace);
    let mut e = engine();
    e.set_english_overwrite(true).unwrap();
    keys(&mut e, "sus");
    assert!(e.key(Key::new(KeyKind::Esc)).unwrap().preedit == "ㄋㄧ", "premise: Esc asked for the Zhuyin");
    assert!(e.key(bs).unwrap().preedit == "ㄋ");
    let mut e = engine();
    let full = format!("{}u", "s".repeat(ENGLISH_RECORD_MAX - 1));
    assert_eq!(keys(&mut e, &full).preedit, full);
    let o = e.key(bs).unwrap();
    assert!(e.pending_units() == ["ㄋ"] && o.preedit == "s".repeat(ENGLISH_RECORD_MAX - 1));
}

#[test]
fn raw_display_in_the_middle_preserves_utf16_coordinates() {
    let mut e = engine();
    keys(&mut e, "u su3");
    e.key(Key::new(KeyKind::Left)).unwrap();
    let o = keys(&mut e, "cl");
    assert!(o.preedit == "😀cl你" && o.cursor_utf16 == 4);
    let o = keys(&mut e, "3");
    assert!(o.preedit == "😀好你" && o.cursor_utf16 == 3);
}

#[test]
fn the_display_choice_does_not_change_parsing_or_candidates() {
    for script in ["su3cl3", "aia ", "su3hello ", "eke ", "ai "] {
        let (mut base, mut raw) = (engine(), engine());
        for c in script.chars() {
            let k = if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) };
            raw.set_english_raw_preedit(true).unwrap();
            let actual = raw.key(k).unwrap();
            let expected = base.key(k).unwrap();
            assert!(actual.commit == expected.commit);
            let projected = raw.set_english_raw_preedit(false).unwrap();
            assert!(projected == expected, "only presentation may differ");
            assert!(raw.syllables() == base.syllables() && raw.pending_units() == base.pending_units());
        }
        raw.set_english_raw_preedit(true).unwrap();
        let k = Key::new(KeyKind::Down);
        assert!(raw.key(k).unwrap() == base.key(k).unwrap());
        assert!(raw.pick(0).unwrap() == base.pick(0).unwrap());
    }
}

#[test]
fn default_off_and_unsupported_modes_keep_existing_output() {
    let (mut base, mut off) = (engine(), engine());
    off.set_english_raw_preedit(false).unwrap();
    for k in [Key::ch('s', 0), Key::ch('u', 0), Key::new(KeyKind::Backspace), Key::new(KeyKind::Enter)] {
        assert!(base.key(k).unwrap() == off.key(k).unwrap());
    }
    let mut e = engine();
    e.set_english(false).unwrap();
    assert!(keys(&mut e, "su").preedit == "ㄋㄧ");
    e.reset(ResetMode::Discard);
    e.set_english(true).unwrap();
    e.set_abbreviation(true).unwrap();
    assert!(keys(&mut e, "su").preedit == "ㄋㄧ");
    let lex = core::Lexicon::parse("ㄋㄧˇ 你 -1\n").unwrap();
    let mut eten = Engine::with_lexicon(Arc::new(lex), Layout::Eten);
    eten.set_english(true).unwrap();
    assert!(keys(&mut eten, "ne").preedit == "ㄋㄧ");
}

#[test]
fn a_full_key_record_never_displays_a_truncated_raw_string() {
    let mut e = engine();
    assert!(keys(&mut e, &"s".repeat(ENGLISH_RECORD_MAX - 1)).preedit == "s".repeat(ENGLISH_RECORD_MAX - 1));
    let full = "s".repeat(ENGLISH_RECORD_MAX);
    assert_eq!(keys(&mut e, "s").preedit, full);
    assert_eq!(keys(&mut e, "c").preedit, format!("{full}c"));
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, format!("{full}c"));
}

#[test]
fn unfinished_range_tracks_the_display_without_mutating_state() {
    let mut e = engine();
    assert_eq!(e.unfinished_span(), (0, 0));
    keys(&mut e, "eke");
    let decodes = e.decodes();
    assert_eq!(e.unfinished_span(), (0, 3));
    assert_eq!(e.pending_units(), ["ㄍㄜ"]);
    assert_eq!(e.decodes(), decodes);
    e.set_english_raw_preedit(false).unwrap();
    assert_eq!(e.unfinished_span(), (0, 2));
    e.reset(ResetMode::Discard);
    keys(&mut e, "u su3");
    e.key(Key::new(KeyKind::Left)).unwrap();
    assert_eq!(keys(&mut e, "cl").preedit, "😀cl你");
    assert_eq!(e.unfinished_span(), (2, 2), "offsets are UTF-16, including the supplementary character");
}

#[test]
fn key_scheme_1_pending_tone_shows_raw_tone_key_and_clears_on_backspace() {
    let mut e = engine();
    e.set_key_scheme(1).unwrap();
    e.set_english_key_order(false).unwrap();
    e.set_english_raw_preedit(true).unwrap();

    // `s` (`ㄋ`) + `3` (`ˇ`) is missing from the lexicon, so key_scheme 1 stores `pend_tone` (`ˇ` -> `3`).
    let _ = e.key(Key::ch('s', 0)).unwrap();
    let o = e.key(Key::ch('3', 0)).unwrap();
    assert_eq!(o.preedit, "s3");
    assert_eq!(e.unfinished_span(), (0, 2));
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (0, 2));

    let after_bs = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(after_bs.preedit, "s");
    assert_eq!(e.unfinished_span(), (0, 1));

    let _ = e.key(Key::ch('4', 0)).unwrap();
    assert_eq!(e.reset(ResetMode::Commit).commit, "s4");
}
