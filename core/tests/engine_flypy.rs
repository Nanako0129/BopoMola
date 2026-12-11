//! Integration tests for the Xiaohe Shuangpin (小鶴雙拼 / Flypy) frontend (`Layout::Flypy`).

use core::engine::*;
use core::fuzzy::{FUZZY_ALL, FUZZY_SOUND};
use core::Lexicon;
use std::path::Path;
use std::sync::{Arc, OnceLock};

fn real_lex() -> Arc<Lexicon> {
    static L: OnceLock<Arc<Lexicon>> = OnceLock::new();
    L.get_or_init(|| load_lexicon(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon")).unwrap())
        .clone()
}

fn flypy() -> Engine {
    Engine::with_lexicon(real_lex(), Layout::Flypy)
}

fn plain(c: char) -> Key {
    if c == ' ' {
        Key::new(KeyKind::Space)
    } else {
        Key::ch(c, 0)
    }
}

fn shift(c: char) -> Key {
    Key::ch(c, MOD_SHIFT)
}

fn typ(e: &mut Engine, s: &str) -> Output {
    let mut last = None;
    for c in s.chars() {
        last = Some(e.key(plain(c)).unwrap());
    }
    last.unwrap()
}

#[test]
fn basic_shuangpin_sentence_and_space_commit() {
    let mut e = flypy();
    let o = typ(&mut e, "nihc");
    assert!(o.handled);
    assert_eq!(o.preedit, "你好");
    assert_eq!(o.selected, Some(0));
    assert!(o.candidates.first().map(String::as_str) == Some("你好"));
    assert_eq!((o.active_span_utf16_start, o.active_span_utf16_len), (0, 2));

    let committed = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(committed.handled);
    assert_eq!(committed.commit, "你好");
    assert!(committed.preedit.is_empty());
    assert!(committed.candidates.is_empty());
    assert!(committed.selected.is_none());

    // Multi-syllable continuous sentence: jbtmtmqihfhc -> 今天天氣很好
    let o2 = typ(&mut e, "jbtmtmqihfhc");
    assert_eq!(o2.preedit, "今天天氣很好");
    assert_eq!(o2.candidates.first().map(String::as_str), Some("今天天氣很好"));
    let c2 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c2.commit, "今天天氣很好");
}

#[test]
fn partial_prefix_pick_and_backspace_into_confirmed() {
    let mut e = flypy();
    let o = typ(&mut e, "jbtmtm");
    assert_eq!(o.preedit, "今天天");
    // Locate a 2-syllable prefix "今天" in candidates; page with '=' if needed.
    let mut page_out = o;
    let mut pos = page_out.candidates.iter().position(|w| w == "今天");
    for _ in 0..8 {
        if pos.is_some() {
            break;
        }
        page_out = e.key(plain('=')).unwrap();
        pos = page_out.candidates.iter().position(|w| w == "今天");
    }
    let idx = pos.expect("prefix '今天' appears in candidate list");
    let picked = e.pick(idx).unwrap().unwrap();
    assert_eq!(picked.preedit, "今天天");
    assert!(picked.commit.is_empty());
    assert_eq!((picked.active_span_utf16_start, picked.active_span_utf16_len), (2, 1));

    // Backspace removes unconfirmed tail back to confirmed, then unconfirms prefix back to raw keys.
    let b1 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b1.preedit, "今天t");
    let b2 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b2.preedit, "今天");
    assert!(b2.candidates.is_empty());
    // Next Backspace pops confirmed "今天" back to its raw "jbtm".
    let b3 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b3.preedit, "今天");
    assert!(!b3.candidates.is_empty());
    let b4 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b4.preedit, "進t");
}

#[test]
fn enter_commits_raw_ascii_without_learning_and_shift_enter_passes_through() {
    let mut e = flypy();
    e.set_learning(true);
    let _ = typ(&mut e, "nihc");
    let raw = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(raw.handled);
    assert_eq!(raw.commit, "nihc");
    assert!(raw.preedit.is_empty());
    assert!(e.learner().is_empty());

    // Shift+Enter commits raw ASCII and lets the host submit/pass through (handled == false).
    let _ = typ(&mut e, "nihc");
    let sraw = e.key(Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
    assert!(!sraw.handled);
    assert_eq!(sraw.commit, "nihc");
    assert!(sraw.preedit.is_empty());
}

#[test]
fn empty_keys_digits_minus_equals_and_paging_while_composing() {
    let mut e = flypy();
    // Empty state passes digits, '-', '=', Space, Enter, Shift+letter through.
    for k in [plain('1'), plain('0'), plain('-'), plain('='), Key::new(KeyKind::Space), Key::new(KeyKind::Enter), shift('a')] {
        let o = e.key(k).unwrap();
        assert!(!o.handled);
        assert!(o.commit.is_empty());
        assert!(o.preedit.is_empty());
    }

    // Composing: '-' and '=' turn pages cleanly.
    let o0 = typ(&mut e, "nihc");
    assert!(o0.total as usize > PAGE_SIZE);
    let p1 = e.key(plain('=')).unwrap();
    assert!(p1.handled);
    assert_eq!(p1.first as usize, PAGE_SIZE);
    let p0 = e.key(plain('-')).unwrap();
    assert!(p0.handled);
    assert_eq!(p0.first, 0);

    // Digit '1' commits first visible candidate on current page.
    let c = e.key(plain('1')).unwrap();
    assert!(c.handled);
    assert_eq!(c.commit, p0.candidates[0]);
    assert!(c.preedit.is_empty());
}

#[test]
fn punctuation_empty_and_composing_both_schemes_and_half_punct() {
    let mut e = flypy();
    // Scheme 0 empty punctuation
    let comma = e.key(plain(',')).unwrap();
    assert!(comma.handled && comma.commit == "，" && comma.preedit.is_empty());
    let period = e.key(plain('.')).unwrap();
    assert!(period.handled && period.commit == "。");
    let qmark = e.key(shift('/')).unwrap();
    assert!(qmark.handled && qmark.commit == "？");
    let lbracket = e.key(plain('[')).unwrap();
    assert!(lbracket.handled && lbracket.commit == "「");

    // Partial half-width punctuation mask (e.g., Shift+1 `!` bit 1 and `[` bit 23)
    e.set_half_punct((1 << 1) | (1 << 23)).unwrap();
    let bang = e.key(shift('1')).unwrap();
    assert!(bang.handled && bang.commit == "!");
    let lb = e.key(plain('[')).unwrap();
    assert!(lb.handled && lb.commit == "[");

    // Composing + punctuation commits best Chinese + punctuation mark.
    e.set_half_punct(0).unwrap();
    let _ = typ(&mut e, "nihc");
    let sent = e.key(plain(',')).unwrap();
    assert!(sent.handled);
    assert_eq!(sent.commit, "你好，");
    assert!(sent.preedit.is_empty());

    // Scheme 1 (MS style): ',' '.' empty still commit full-width, Shift+symbol passes through empty,
    // MS Ctrl+, and Ctrl+Shift+/ commit full-width, composing + '[' commits Chinese + half-width '['.
    e.set_key_scheme(1).unwrap();
    let c1 = e.key(plain(',')).unwrap();
    assert!(c1.handled && c1.commit == "，");
    let sh_empty = e.key(shift('/')).unwrap();
    assert!(!sh_empty.handled && sh_empty.commit.is_empty());
    let ctrl_c = e.key(Key::ch(',', MOD_CONTROL)).unwrap();
    assert!(ctrl_c.handled && ctrl_c.commit == "，");
    let ctrl_sh_q = e.key(Key::ch('/', MOD_CONTROL | MOD_SHIFT)).unwrap();
    assert!(ctrl_sh_q.handled && ctrl_sh_q.commit == "？");

    let _ = typ(&mut e, "nihc");
    let comp_lb = e.key(plain('[')).unwrap();
    assert!(comp_lb.handled && comp_lb.commit == "你好[");

    let _ = typ(&mut e, "nihc");
    let comp_cs1 = e.key(Key::ch('1', MOD_CONTROL | MOD_SHIFT)).unwrap();
    assert!(comp_cs1.handled && comp_cs1.commit == "你好！");
}

#[test]
fn esc_incomplete_key_invalid_pair_and_reset_modes() {
    let mut e = flypy();
    let single = typ(&mut e, "n");
    assert!(single.handled && single.preedit == "n" && !single.candidates.is_empty());
    let esc = e.key(Key::new(KeyKind::Esc)).unwrap();
    assert!(esc.handled && esc.preedit.is_empty() && esc.commit.is_empty());

    // Invalid pair "fq" stays raw and Space is safe no-op; Enter commits raw "fq".
    let bad = typ(&mut e, "fq");
    assert!(bad.handled && bad.preedit == "fq" && bad.candidates.is_empty());
    let sp = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(sp.handled && sp.preedit == "fq" && sp.commit.is_empty());
    let ent = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(ent.commit, "fq");

    // ResetMode::CommitFinished drops trailing incomplete key while preserving decoded prefix.
    let _ = typ(&mut e, "nih");
    let r_fin = e.reset(ResetMode::CommitFinished);
    assert_eq!(r_fin.commit, "你");
    assert!(r_fin.preedit.is_empty());

    // ResetMode::Discard drops everything.
    let _ = typ(&mut e, "nihc");
    let r_disc = e.reset(ResetMode::Discard);
    assert!(r_disc.commit.is_empty() && r_disc.preedit.is_empty());
}

fn small_lm() -> Arc<core::lm::Lm> {
    let mut lm_bytes = b"SJLM0001".to_vec();
    lm_bytes.extend(4u32.to_le_bytes());
    lm_bytes.extend(10u64.to_le_bytes());
    lm_bytes.extend(4u64.to_le_bytes());
    lm_bytes.extend(0.75f64.to_le_bytes());
    for w in ["<s>", "</s>", "a", "b"] {
        lm_bytes.extend((w.len() as u16).to_le_bytes());
        lm_bytes.extend(w.as_bytes());
    }
    for u in [0u64, 0, 6, 4] {
        lm_bytes.extend(u.to_le_bytes());
    }
    lm_bytes.extend(2u32.to_le_bytes());
    for c in [0u32, 2] {
        lm_bytes.extend(c.to_le_bytes());
    }
    for t in [5u64, 4] {
        lm_bytes.extend(t.to_le_bytes());
    }
    for o in [0u32, 2, 3] {
        lm_bytes.extend(o.to_le_bytes());
    }
    lm_bytes.extend(3u32.to_le_bytes());
    for n in [2u32, 3, 1] {
        lm_bytes.extend(n.to_le_bytes());
    }
    for c in [3u32, 2, 2] {
        lm_bytes.extend(c.to_le_bytes());
    }
    Arc::new(core::lm::Lm::parse(&lm_bytes).unwrap())
}

#[test]
fn effective_fuzzy_strips_non_sound_bits_and_learning_forgets() {
    assert_eq!(effective_fuzzy_for(Layout::Flypy, FUZZY_ALL), FUZZY_SOUND);

    // Build a small in-memory SJLM0001 model so LM learning and fuzzy-sound rescue run end-to-end.
    let lm = small_lm();

    // Cross-tone learning and Cmd+Backspace forget on a small synthetic lexicon.
    let lex_text = "\
ㄋㄧˇ 你 -1.5
ㄏㄠˇ 好 -1.4
ㄋㄧˇ-ㄏㄠˇ 你好 -1.8
ㄋㄧˋ-ㄏㄠˋ 匿號 -4.5
ㄓㄨㄥ 中 -6.5
ㄗㄨㄥ 宗 -1.0
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let capped = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_lm(lm, capped);
    e.set_demote(false).unwrap();
    e.set_learning(true);
    e.set_today(Some(100));
    e.set_left_context("他");

    let o = typ(&mut e, "nihc");
    let idx = o.candidates.iter().position(|w| w == "匿號").unwrap();
    assert!(idx > 0);
    let c = e.pick(idx).unwrap().unwrap();
    assert_eq!(c.commit, "匿號");
    assert!(!e.learner().is_empty());

    // Repeating with context "他": "匿號" is now top candidate via learned weight; forget with Cmd+Backspace.
    e.set_left_context("他");
    let o2 = typ(&mut e, "nihc");
    assert_eq!(o2.candidates[0], "匿號");
    let after_forget = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(after_forget.candidates[0], "你好");
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Fuzzy-sound rescue: bit 1 (ㄓ/ㄗ) rescues "宗" on "vs" ("ㄓㄨㄥ").
    e.set_fuzzy(1 << 1).unwrap();
    let fz = typ(&mut e, "vs");
    assert_eq!(fz.preedit, "宗");
    assert_eq!(fz.candidates[0], "宗");
}

#[test]
fn undecodable_tail_preserves_prefix_and_raw_keys_in_both_modes() {
    let lex_text = "ㄋㄧˇ 你 -1.5\n";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let lm = small_lm();

    for with_lm in [false, true] {
        let mut e = Engine::with_lexicon(lex.clone(), Layout::Flypy);
        if with_lm {
            let capped = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
            e.set_lm(lm.clone(), capped);
        }

        let o = typ(&mut e, "nihc");
        assert!(o.handled);
        assert_eq!(o.preedit, "你hc");
        assert_eq!(o.candidates.first().map(String::as_str), Some("你"));

        let raw = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw.commit, "nihc");
        assert!(raw.preedit.is_empty());

        // Confirming decoded prefix leaves undecodable tail raw; Enter still commits full raw keys.
        let _ = typ(&mut e, "nihc");
        let after_sp = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(after_sp.preedit, "你hc");
        assert!(after_sp.commit.is_empty());
        assert!(after_sp.candidates.is_empty());
        let raw2 = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw2.commit, "nihc");

        // Backspace trims trailing raw key, then Enter commits "nih".
        let _ = typ(&mut e, "nihc");
        let b1 = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert_eq!(b1.preedit, "你h");
        let raw3 = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw3.commit, "nih");

        // All-undecodable syntactically valid pair stays raw without clearing or erroring.
        let only_bad = typ(&mut e, "hc");
        assert!(only_bad.handled);
        assert_eq!(only_bad.preedit, "hc");
        assert!(only_bad.candidates.is_empty());
        let raw4 = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw4.commit, "hc");
    }
}

#[test]
fn learning_pause_and_clear_drop_flypy_pending_picks() {
    let lm = small_lm();
    let lex_text = "\
ㄋㄧˇ 你 -1.5
ㄋㄧˋ 逆 -2.5
ㄏㄠˇ 好 -1.4
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let capped = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_lm(lm, capped);
    e.set_demote(false).unwrap();
    e.set_today(Some(100));

    // 1. Re-pick while learning is off, then re-enable learning before commit: must not learn.
    e.set_learning(false);
    let o = typ(&mut e, "nihc");
    let idx = o.candidates.iter().position(|w| w == "逆").unwrap();
    let _ = e.pick(idx).unwrap().unwrap();
    e.set_learning(true);
    let c = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c.commit, "逆好");
    assert!(e.learner().is_empty());

    // 2. Re-pick while learning is on, pause mid-composition, then re-enable before commit: must not learn.
    let o = typ(&mut e, "nihc");
    let idx = o.candidates.iter().position(|w| w == "逆").unwrap();
    let _ = e.pick(idx).unwrap().unwrap();
    e.set_learning(false);
    e.set_learning(true);
    let c2 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c2.commit, "逆好");
    assert!(e.learner().is_empty());

    // 3. Re-pick while learning is on, call learning_clear() mid-composition, then commit: must not learn.
    let o = typ(&mut e, "nihc");
    let idx = o.candidates.iter().position(|w| w == "逆").unwrap();
    let _ = e.pick(idx).unwrap().unwrap();
    let _ = e.learning_clear();
    let c3 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c3.commit, "逆好");
    assert!(e.learner().is_empty());
}

#[test]
fn flypy_new_word_creation_reuse_and_boundaries() {
    let lm = small_lm();
    let lex_text = "\
ㄅㄢˇ 板 -2.0
ㄅㄢˋ 半 -1.0
ㄎㄨㄥ 空 -1.4
ㄎㄨㄥˇ 孔 -2.0
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let capped = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_lm(lm, capped);
    e.set_demote(false).unwrap();
    e.set_learning(true);
    e.set_today(Some(100));

    // 1. Re-pick "板" and Space-commit "空": creates new word "板空" under ["ㄅㄢˇ", "ㄎㄨㄥ"].
    let o = typ(&mut e, "bjks");
    assert_eq!(o.preedit, "半空");
    let idx = o.candidates.iter().position(|w| w == "板").unwrap();
    let after_pick = e.pick(idx).unwrap().unwrap();
    assert_eq!(after_pick.preedit, "板空");
    let committed = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(committed.commit, "板空");
    let reading_bk = vec!["ㄅㄢˇ".to_string(), "ㄎㄨㄥ".to_string()];
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), Some(100));

    // 2. Re-typing "bjks" surfaces "板空" in candidates and Space commits it; use_new updates day on day 101.
    e.set_today(Some(101));
    let o2 = typ(&mut e, "bjks");
    assert!(o2.candidates.iter().any(|w| w == "板空"));
    assert_eq!(o2.preedit, "板空");
    let c2 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c2.commit, "板空");
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), Some(101));

    // 3. Cmd+Backspace forgets the new word record.
    let o3 = typ(&mut e, "bjks");
    assert_eq!(o3.candidates[0], "板空");
    let after_forget = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert!(!after_forget.candidates.iter().any(|w| w == "板空"));
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), None);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // 4. Picking a character that matches the screen text ("半") + punctuation does not create a new word.
    let o4 = typ(&mut e, "bjks");
    let idx4 = o4.candidates.iter().position(|w| w == "半").unwrap();
    let _ = e.pick(idx4).unwrap().unwrap();
    let o4_c = e.key(plain(',')).unwrap();
    assert_eq!(o4_c.commit, "半空，");
    assert_eq!(e.learner().new_word_day(&["ㄅㄢˋ".into(), "ㄎㄨㄥ".into()], "半空"), None);

    // 5. Punctuation commit with an actual re-pick ("半" -> "板") learns "板空".
    let o5 = typ(&mut e, "bjks");
    let idx5 = o5.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e.pick(idx5).unwrap().unwrap();
    let p_comm = e.key(plain(',')).unwrap();
    assert_eq!(p_comm.commit, "板空，");
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), Some(101));
    let _ = e.learning_clear();

    // 6. Enter raw ASCII commit and paused learning never create a new word.
    let o6 = typ(&mut e, "bjks");
    let idx6 = o6.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e.pick(idx6).unwrap().unwrap();
    let raw = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(raw.commit, "bjks");
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), None);

    let o7 = typ(&mut e, "bjks");
    let idx7 = o7.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e.pick(idx7).unwrap().unwrap();
    e.set_learning(false);
    e.set_learning(true);
    let paused_comm = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(paused_comm.commit, "板空");
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), None);
}

#[test]
fn zero_initial_compat_aliases_decode_like_canonical_and_keep_raw_keys() {
    let pairs = [
        ("ac", "ao"),
        ("ad", "ai"),
        ("aj", "an"),
        ("ef", "en"),
        ("ew", "ei"),
        ("oz", "ou"),
    ];
    for (alias, canonical) in pairs {
        let mut e_alias = flypy();
        let mut e_canon = flypy();
        let o_alias = typ(&mut e_alias, alias);
        let o_canon = typ(&mut e_canon, canonical);
        assert!(o_alias.handled);
        assert!(!o_alias.candidates.is_empty(), "{alias} should produce candidates");
        assert_eq!(o_alias.preedit, o_canon.preedit, "preedit mismatch for {alias} vs {canonical}");
        assert_eq!(o_alias.candidates, o_canon.candidates, "candidates mismatch for {alias} vs {canonical}");

        let c_alias = e_alias.key(Key::new(KeyKind::Space)).unwrap();
        let c_canon = e_canon.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(c_alias.commit, c_canon.commit, "space commit mismatch for {alias} vs {canonical}");

        let _ = typ(&mut e_alias, alias);
        let raw = e_alias.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw.commit, alias, "Enter must commit typed raw keys {alias}");
    }

    // Multi-syllable word: "ajqr" decodes identically to "anqr" ("安全"), while Enter preserves "ajqr".
    let mut e_aj = flypy();
    let mut e_an = flypy();
    let o_aj = typ(&mut e_aj, "ajqr");
    let o_an = typ(&mut e_an, "anqr");
    assert_eq!(o_aj.preedit, "安全");
    assert_eq!(o_aj.preedit, o_an.preedit);
    assert_eq!(o_aj.candidates, o_an.candidates);
    let raw_aj = e_aj.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(raw_aj.commit, "ajqr");

    // Fuzzy-sound rescue (bit 0: ㄣ/ㄥ): "ef" rescues "ㄥ" identically to "en".
    let lex_fz = Arc::new(Lexicon::parse("ㄣ 恩 -6.5\nㄥ 鞥 -1.0\n").unwrap());
    let mut e_fz_ef = Engine::with_lexicon(lex_fz.clone(), Layout::Flypy);
    let mut e_fz_en = Engine::with_lexicon(lex_fz, Layout::Flypy);
    e_fz_ef.set_fuzzy(1 << 0).unwrap();
    e_fz_en.set_fuzzy(1 << 0).unwrap();
    let o_fz_ef = typ(&mut e_fz_ef, "ef");
    let o_fz_en = typ(&mut e_fz_en, "en");
    assert_eq!(o_fz_ef.preedit, "鞥");
    assert_eq!(o_fz_ef.preedit, o_fz_en.preedit);
    assert_eq!(o_fz_ef.candidates, o_fz_en.candidates);

    let mut e_real_plain = flypy();
    let o_real_plain = typ(&mut e_real_plain, "ef");
    let mut e_real_ef = flypy();
    let mut e_real_en = flypy();
    e_real_ef.set_fuzzy(1 << 0).unwrap();
    e_real_en.set_fuzzy(1 << 0).unwrap();
    let o_real_ef = typ(&mut e_real_ef, "ef");
    let o_real_en = typ(&mut e_real_en, "en");
    assert!(o_real_ef.total > o_real_plain.total);
    assert_eq!(o_real_ef.total, o_real_en.total);
    assert_eq!(o_real_ef.preedit, o_real_en.preedit);
    assert_eq!(o_real_ef.candidates, o_real_en.candidates);
}

#[test]
fn horizontal_expanded_digit_picks_highlighted_row() {
    let mut e = flypy();
    let o0 = typ(&mut e, "ni");
    assert!(o0.total as usize > PAGE_SIZE);
    let expanded = e.key(Key::new(KeyKind::Down)).unwrap();
    assert_eq!(expanded.selected, Some(0));
    assert!(expanded.candidates.len() > PAGE_SIZE);
    let row2 = e.key(Key::new(KeyKind::Down)).unwrap();
    assert_eq!(row2.selected, Some(PAGE_SIZE));
    let expected = row2.candidates[PAGE_SIZE].clone();
    assert_ne!(expected, row2.candidates[0]);
    let picked = e.key(plain('1')).unwrap();
    assert_eq!(picked.commit, expected);
    assert!(picked.preedit.is_empty());
}

#[test]
fn decode_beam_toneless_keeps_highest_scoring_fuzzy_reading() {
    let lex_text = "\
ㄓㄨㄥ 中 -10.0
ㄗㄨㄥ 宗 -8.0
ㄗㄨㄥˇ 宗 -1.0
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let segs = core::flypy::segment("vs");
    let paths = core::decode_beam_toneless(&lex, &segs, core::BEAM_S1, false, 1 << 1).unwrap();
    assert_eq!(paths[0].1[0].0, "宗");
    assert_eq!(paths[0].1[0].2, vec!["ㄗㄨㄥˇ".to_string()]);

    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_fuzzy(1 << 1).unwrap();
    let out = typ(&mut e, "vs");
    assert_eq!(out.preedit, "宗");
    assert_eq!(out.candidates.first().map(String::as_str), Some("宗"));
}

#[test]
fn in_place_setter_preserves_open_flypy_selection_and_candidate_list() {
    let mut e = flypy();
    let o0 = typ(&mut e, "nihc");
    assert_eq!(o0.selected, Some(0));
    let o1 = e.key(Key::new(KeyKind::Right)).unwrap();
    assert_eq!(o1.selected, Some(1));
    let expected_list = o1.candidates.clone();
    let expected_item = expected_list[1].clone();
    assert_ne!(expected_item, expected_list[0]);

    let s1 = e.set_demote(false).unwrap();
    assert_eq!(s1.selected, Some(1));
    assert_eq!(s1.candidates, expected_list);

    let s2 = e.set_rerank(false).unwrap();
    assert_eq!(s2.selected, Some(1));
    assert_eq!(s2.candidates, expected_list);

    let s3 = e.set_fuzzy(1 << 0).unwrap();
    assert_eq!(s3.selected, Some(1));
    assert_eq!(s3.candidates, expected_list);

    let committed = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(committed.commit, expected_item);
}

#[test]
fn space_commits_confirmed_prefix_when_unconfirmed_buffer_is_backspaced_empty() {
    let mut e = flypy();
    let o0 = typ(&mut e, "nihc");
    // Find a single-char candidate for `ni` so choosing it leaves `hc` in `raw_buf`.
    let single_idx = o0
        .candidates
        .iter()
        .position(|c| c.chars().count() == 1)
        .expect("single-character prefix candidate for ni");
    assert!(single_idx < 9, "expected single-char candidate on first page, got {single_idx}");
    let chosen_prefix = o0.candidates[single_idx].clone();
    let after_pick = e.key(Key::ch((b'1' + single_idx as u8) as char, 0)).unwrap();
    assert!(after_pick.commit.is_empty(), "partial pick must stay composing");
    assert!(after_pick.preedit.starts_with(&chosen_prefix));

    // Backspace both unconfirmed keys (`c`, `h`) so confirmed prefix remains while raw_buf is empty.
    let _ = e.key(Key::new(KeyKind::Backspace)).unwrap();
    let after_bs = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(after_bs.preedit, chosen_prefix);
    assert!(after_bs.candidates.is_empty());

    // Pressing Space now must commit the confirmed prefix instead of being swallowed.
    let committed = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(committed.handled);
    assert_eq!(committed.commit, chosen_prefix);
    assert!(committed.preedit.is_empty());
    assert!(committed.candidates.is_empty());
}

/// docs/spec/keys-and-composition.md §6.1: `set_candidate_forward` is a Zhuyin-composition option; Flypy keeps its own
/// always-open candidate window, so on equals off output by output.
#[test]
fn candidate_forward_does_not_change_flypy_mode() {
    for (i, keys) in [
        &[KeyKind::Space][..],
        &[KeyKind::Down, KeyKind::Down, KeyKind::Space],
        &[KeyKind::Right, KeyKind::Space],
        &[KeyKind::Enter],
    ]
    .into_iter()
    .enumerate()
    {
        let mut off = flypy();
        let mut on = flypy();
        on.set_candidate_forward(true).unwrap();
        for c in "nihc".chars() {
            assert!(off.key(plain(c)).unwrap() == on.key(plain(c)).unwrap(), "typing {c}");
        }
        for &kind in keys {
            assert!(off.key(Key::new(kind)).unwrap() == on.key(Key::new(kind)).unwrap(), "sequence {i}");
        }
    }
}

fn flypy_real_lm() -> Engine {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut e = Engine::new(&root.join("data/lexicon"), Layout::Flypy).unwrap();
    e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
    e
}

fn sjlm_with_bigrams(pairs: &[(&str, &str)]) -> Arc<core::lm::Lm> {
    let mut extras: Vec<&str> = pairs.iter().flat_map(|&(a, b)| [a, b]).collect();
    extras.sort();
    extras.dedup();
    let mut words = vec!["<s>", "</s>"];
    words.extend(extras);
    let total_unigrams = (words.len() - 2) as u64 * 10;
    let vocab_count = words.len() as u64;
    let wid_of = |w: &str| words.iter().position(|&x| x == w).unwrap() as u32;
    let mut b = b"SJLM0001".to_vec();
    b.extend((words.len() as u32).to_le_bytes());
    b.extend(total_unigrams.to_le_bytes());
    b.extend(vocab_count.to_le_bytes());
    b.extend(0.75f64.to_le_bytes());
    for w in &words {
        b.extend((w.len() as u16).to_le_bytes());
        b.extend(w.as_bytes());
    }
    b.extend(0u64.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    for _ in 2..words.len() {
        b.extend(10u64.to_le_bytes());
    }
    let mut ctxs: std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, u32>> = std::collections::BTreeMap::new();
    for &(w1, w2) in pairs {
        let idx1 = wid_of(w1);
        let idx2 = wid_of(w2);
        ctxs.entry(0).or_default().insert(idx1, 5);
        ctxs.entry(idx1).or_default().insert(idx2, 8);
    }
    b.extend((ctxs.len() as u32).to_le_bytes());
    for &ctx_id in ctxs.keys() {
        b.extend(ctx_id.to_le_bytes());
    }
    for targets in ctxs.values() {
        let total: u64 = targets.values().map(|&c| c as u64).sum();
        b.extend(total.to_le_bytes());
    }
    let mut off = 0u32;
    b.extend(off.to_le_bytes());
    for targets in ctxs.values() {
        off += targets.len() as u32;
        b.extend(off.to_le_bytes());
    }
    b.extend(off.to_le_bytes());
    for targets in ctxs.values() {
        for &wid in targets.keys() {
            b.extend(wid.to_le_bytes());
        }
    }
    for targets in ctxs.values() {
        for &cnt in targets.values() {
            b.extend(cnt.to_le_bytes());
        }
    }
    Arc::new(core::lm::Lm::parse(&b).unwrap())
}

#[test]
fn trailing_key_completion_works_without_and_with_real_lm() {
    // 1. Lexicon-only mode: trailing key still completes (n + 1) lexicon & tail-lexicon words.
    let mut e_nolm = flypy();
    let o_nih_nolm = typ(&mut e_nolm, "nih");
    assert_eq!(o_nih_nolm.preedit, "你h");
    assert!(o_nih_nolm.candidates.iter().any(|w| w == "你好"), "nih without LM surfaces 你好: {:?}", o_nih_nolm.candidates);
    let mut e_jbt_nolm = flypy();
    let o_jbt = typ(&mut e_jbt_nolm, "jbt");
    assert_eq!(o_jbt.preedit, "進t");
    assert_eq!(o_jbt.candidates.first().map(String::as_str), Some("今天"));
    let c_jbt = e_jbt_nolm.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c_jbt.commit, "今天");

    // 2. Real LM mode: nih, jbt, ZeroStart (woy/woa), multi-word tail-lexicon (womfjbt),
    //    and bigram continuations (womfh, jbtmt).
    let mut e = flypy_real_lm();
    let o_nih = typ(&mut e, "nih");
    assert_eq!(o_nih.preedit, "你h");
    assert!(o_nih.candidates.iter().any(|w| w == "你好"), "nih page 0 has 你好: {:?}", o_nih.candidates);
    assert!(o_nih.candidates.iter().any(|w| w == "你會"), "nih page 0 has 你會: {:?}", o_nih.candidates);
    assert!(o_nih.candidates.iter().any(|w| w == "你還"), "nih page 0 has 你還: {:?}", o_nih.candidates);
    let nh_idx = o_nih.candidates.iter().position(|w| w == "你好").unwrap();
    let c_nh = e.pick(nh_idx).unwrap().unwrap();
    assert_eq!(c_nh.commit, "你好");
    assert!(c_nh.preedit.is_empty());

    let o_jbt_lm = typ(&mut e, "jbt");
    assert_eq!(o_jbt_lm.preedit, "金t");
    assert_eq!(o_jbt_lm.candidates.first().map(String::as_str), Some("今天"));
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "今天");

    // ZeroStart trailing keys: woy -> 我要, woa -> 我愛
    let o_woy = typ(&mut e, "woy");
    assert_eq!(o_woy.preedit, "我y");
    assert!(o_woy.candidates.iter().any(|w| w == "我要"), "woy has 我要: {:?}", o_woy.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_woa = typ(&mut e, "woa");
    assert_eq!(o_woa.preedit, "我a");
    assert!(o_woa.candidates.iter().any(|w| w == "我愛"), "woa has 我愛: {:?}", o_woa.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Multi-word tail-lexicon: womfjbt -> 我們今天
    let o_womfjbt = typ(&mut e, "womfjbt");
    assert!(o_womfjbt.candidates.iter().any(|w| w == "我們今天"), "womfjbt has 我們今天: {:?}", o_womfjbt.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Bigram continuations with trailing key: womfh -> 我們會 / 我們還, jbtmt -> 今天天氣
    let o_womfh = typ(&mut e, "womfh");
    assert!(o_womfh.candidates.iter().any(|w| w == "我們會"), "womfh has 我們會: {:?}", o_womfh.candidates);
    assert!(o_womfh.candidates.iter().any(|w| w == "我們還"), "womfh has 我們還: {:?}", o_womfh.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    let o_jbtmt = typ(&mut e, "jbtmt");
    assert!(o_jbtmt.candidates.iter().any(|w| w == "今天天氣"), "jbtmt has 今天天氣: {:?}", o_jbtmt.candidates);
    let off_jbtmt = e.set_prediction(false).unwrap();
    assert!(
        !off_jbtmt.candidates.iter().any(|w| w == "今天天氣"),
        "set_prediction(false) drops longer trailing completion 今天天氣: {:?}",
        off_jbtmt.candidates
    );
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_nih_off = typ(&mut e, "nih");
    assert!(o_nih_off.candidates.iter().any(|w| w == "你好"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_jbt_off = typ(&mut e, "jbt");
    assert_eq!(o_jbt_off.candidates.first().map(String::as_str), Some("今天"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let _ = e.set_prediction(true).unwrap();

    // Partial pick of shorter decoded prefix ("你") leaves trailing key "h" for further editing.
    let o_nih2 = typ(&mut e, "nih");
    let mut page_out = o_nih2.clone();
    let mut ni_pos = page_out.candidates.iter().position(|w| w == "你");
    for _ in 0..8 {
        if ni_pos.is_some() {
            break;
        }
        page_out = e.key(plain('=')).unwrap();
        ni_pos = page_out.candidates.iter().position(|w| w == "你");
    }
    let ni_idx = ni_pos.expect("shorter exact candidate '你' remains reachable while trailing 'h' is present");
    let partial = e.pick(ni_idx).unwrap().unwrap();
    assert_eq!(partial.preedit, "你h");
    assert!(partial.commit.is_empty());
    let bs = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(bs.preedit, "你");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "你");

    // Enter still commits raw ASCII "nih", and ResetMode::CommitFinished drops trailing 'h'.
    let _ = typ(&mut e, "nih");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "nih");
    let _ = typ(&mut e, "nih");
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "你");
}

#[test]
fn phrase_prefix_completion_and_prediction_toggles() {
    // 1. Real LM: jbtm keeps "今天" at index 0, includes longer completions, and toggles cleanly.
    let mut e = flypy_real_lm();
    let o_jbtm = typ(&mut e, "jbtm");
    assert_eq!(o_jbtm.preedit, "今天");
    assert_eq!(o_jbtm.candidates.first().map(String::as_str), Some("今天"));
    assert!(
        o_jbtm.candidates.iter().any(|w| w.starts_with("今天") && w.chars().count() > 2),
        "jbtm suggests phrase prefix completions: {:?}",
        o_jbtm.candidates
    );

    // Turning prediction off immediately removes >2 char completions while preserving candidate 0 "今天".
    let off = e.set_prediction(false).unwrap();
    assert_eq!(off.candidates.first().map(String::as_str), Some("今天"));
    assert!(
        off.candidates.iter().all(|w| w.chars().count() <= 2),
        "set_prediction(false) drops phrase prefix completions: {:?}",
        off.candidates
    );
    // Space commits "今天".
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "今天");

    // Re-enable prediction and verify buke + length cap.
    let _ = e.set_prediction(true).unwrap();
    let o_buke = typ(&mut e, "buke");
    assert_eq!(o_buke.candidates.first().map(String::as_str), Some("不可"));
    assert!(
        o_buke.candidates.iter().any(|w| w == "不可能" || w == "不可以"),
        "buke suggests 不可能/不可以: {:?}",
        o_buke.candidates
    );

    let capped = e.set_candidate_length_cap(true).unwrap();
    assert_eq!(capped.candidates.first().map(String::as_str), Some("不可"));
    assert!(
        capped.candidates.iter().all(|w| w.chars().count() <= 2),
        "set_candidate_length_cap(true) suppresses >2 char completions: {:?}",
        capped.candidates
    );
    let uncapped = e.set_candidate_length_cap(false).unwrap();
    assert!(uncapped.candidates.iter().any(|w| w == "不可能" || w == "不可以"));

    // Toggling prediction or length cap preserves highlight on a surviving candidate, and falls back cleanly when dropped.
    let surviving_pos = uncapped
        .candidates
        .iter()
        .rposition(|w| w.chars().count() == 2 && w != "不可")
        .expect("non-completion 2-char buke candidate on page 0");
    let surviving_word = uncapped.candidates[surviving_pos].clone();
    for _ in 0..surviving_pos {
        let _ = e.key(Key::new(KeyKind::Right)).unwrap();
    }
    let kept_cap = e.set_candidate_length_cap(true).unwrap();
    let kept_sel_word = kept_cap.selected.and_then(|i| kept_cap.candidates.get(i)).cloned();
    assert_eq!(kept_sel_word.as_deref(), Some(surviving_word.as_str()));
    let kept_uncap = e.set_candidate_length_cap(false).unwrap();
    let kept_uncap_word = kept_uncap.selected.and_then(|i| kept_uncap.candidates.get(i)).cloned();
    assert_eq!(kept_uncap_word.as_deref(), Some(surviving_word.as_str()));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Move selection onto a completion item and toggle prediction off -> falls back to #0 ("不可").
    let o_buke2 = typ(&mut e, "buke");
    let comp_pos = o_buke2.candidates.iter().position(|w| w == "不可能" || w == "不可以").unwrap();
    for _ in 0..comp_pos {
        let _ = e.key(Key::new(KeyKind::Right)).unwrap();
    }
    let dropped_pred = e.set_prediction(false).unwrap();
    assert_eq!(dropped_pred.selected, Some(0));
    assert_eq!(dropped_pred.candidates.first().map(String::as_str), Some("不可"));
    let _ = e.set_prediction(true).unwrap();
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Spec §2.3 (#15): phrase-prefix completions do NOT appear when an undecodable Raw tail or NoPath truncation exists.
    let raw_tail = typ(&mut e, "jbtmbq");
    assert_eq!(raw_tail.preedit, "今天bq");
    assert!(
        raw_tail.candidates.iter().all(|w| w.chars().count() <= 2),
        "raw tail suppresses phrase-prefix completions: {:?}",
        raw_tail.candidates
    );
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    let nopath_lex = Arc::new(
        Lexicon::parse("ㄐㄧㄣ 今 -1.5\nㄊㄧㄢ 天 -1.5\nㄐㄧㄣ-ㄊㄧㄢ 今天 -1.2\nㄊㄧㄢ-ㄑㄧˋ 天氣 -1.0\nㄐㄧㄣ-ㄊㄧㄢ-ㄊㄧㄢ-ㄑㄧˋ 今天天氣 -1.0\n")
            .unwrap(),
    );
    let nopath_lm = sjlm_with_bigrams(&[("今天", "天氣")]);
    let nopath_capped = Arc::new(core::lm::CappedLexicon::with_packs(nopath_lex.clone(), "", "", &nopath_lm, None).unwrap());
    let mut e_nopath = Engine::with_lexicon(nopath_lex, Layout::Flypy);
    e_nopath.set_lm(nopath_lm, nopath_capped);
    let o_nopath_base = typ(&mut e_nopath, "jbtm");
    assert!(o_nopath_base.candidates.iter().any(|w| w == "今天天氣"));
    let o_nopath = typ(&mut e_nopath, "hh"); // "hh" (ㄏㄤ) is FlySeg::Full but absent in synthetic lex -> NoPath fallback to decoded_n = 2 < valid_n = 3
    assert!(
        o_nopath.candidates.iter().all(|w| w.chars().count() <= 2),
        "NoPath truncation suppresses phrase-prefix completions: {:?}",
        o_nopath.candidates
    );

    // 2. Synthetic LM bigram continuation: 今天 -> 天氣 surfaces "今天天氣" on jbtm and commits it.
    let lex_text = "\
ㄐㄧㄣ 今 -2.0
ㄊㄧㄢ 天 -2.0
ㄐㄧㄣ-ㄊㄧㄢ 今天 -1.5
ㄊㄧㄢ-ㄑㄧˋ 天氣 -2.2
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let lm = sjlm_with_bigrams(&[("今天", "天氣")]);
    let capped_lex = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
    let mut e_syn = Engine::with_lexicon(lex, Layout::Flypy);
    e_syn.set_lm(lm, capped_lex);
    e_syn.set_demote(false).unwrap();

    let o_syn = typ(&mut e_syn, "jbtm");
    assert_eq!(o_syn.candidates[0], "今天");
    let tq_idx = o_syn.candidates.iter().position(|w| w == "今天天氣").expect("bigram continuation 今天天氣 appears on jbtm");
    let committed = e_syn.pick(tq_idx).unwrap().unwrap();
    assert_eq!(committed.commit, "今天天氣");
    assert!(committed.preedit.is_empty());

    // Without prediction, jbtm drops 今天天氣.
    e_syn.set_prediction(false).unwrap();
    let o_syn_off = typ(&mut e_syn, "jbtm");
    assert!(!o_syn_off.candidates.iter().any(|w| w == "今天天氣"));
}

#[test]
fn flypy_completion_learning_and_cmd_backspace_forgetting() {
    let lex_text = "\
ㄋㄧˇ 你 -1.5
ㄏㄞˊ 還 -2.8
ㄏㄠˇ 好 -1.4
ㄋㄧˇ-ㄏㄠˇ 你好 -1.8
ㄐㄧㄣ-ㄊㄧㄢ 今天 -1.5
ㄊㄧㄢ-ㄑㄧˋ 天氣 -2.2
ㄅㄢˇ 板 -2.0
ㄅㄢˋ 半 -1.0
ㄎㄨㄥ 空 -1.4
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let lm = sjlm_with_bigrams(&[("你", "還"), ("今天", "天氣")]);
    let capped = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_lm(lm, capped);
    e.set_demote(false).unwrap();
    e.set_learning(true);
    e.set_today(Some(100));

    // 0. Accepting the default trailing-key completion at index 0 with Space commits without writing a record.
    e.set_left_context("我");
    let o0 = typ(&mut e, "nih");
    assert_eq!(o0.candidates[0], "你好");
    let space_commit = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(space_commit.commit, "你好");
    assert!(e.learner().is_empty(), "default index-0 completion pick must not teach");

    // 1. Learning + Cmd+Backspace forgetting on non-first trailing-key completion (nih -> "你好" vs "你還").
    e.set_left_context("我");
    let o1 = typ(&mut e, "nih");
    assert_eq!(o1.candidates[0], "你好");
    let h_idx = o1.candidates.iter().position(|w| w == "你還").expect("trailing bigram continuation 你還");
    assert!(h_idx > 0);
    assert_eq!(e.pick(h_idx).unwrap().unwrap().commit, "你還");

    e.set_left_context("我");
    let o2 = typ(&mut e, "nih");
    assert_eq!(o2.candidates[0], "你還", "learned trailing completion promotes to #0");
    let after_forget = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(after_forget.candidates[0], "你好", "Cmd+Backspace forgets learned trailing completion");
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // 2. Learning + Cmd+Backspace forgetting on phrase prefix completion (jbtm -> "今天天氣" at sentence start).
    let o3 = typ(&mut e, "jbtm");
    let tq_idx = o3.candidates.iter().position(|w| w == "今天天氣").unwrap();
    assert!(tq_idx > 0);
    assert_eq!(e.pick(tq_idx).unwrap().unwrap().commit, "今天天氣");
    // Re-typing jbtm keeps "今天" at #0 and promotes "今天天氣" to #1 (right after decoded_text).
    let o4 = typ(&mut e, "jbtm");
    assert_eq!(o4.candidates[0], "今天");
    assert_eq!(o4.candidates[1], "今天天氣");
    let right = e.key(Key::new(KeyKind::Right)).unwrap(); // select #1 ("今天天氣")
    assert_eq!(right.selected, Some(1));
    let after_forget_phrase = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(after_forget_phrase.candidates[0], "今天");
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    assert!(e.learner().records().iter().all(|r| r.word != "今天天氣"));

    // 3. Learned NEWWORD ("板空") surfaces via trailing-key completion "bjk" and forgets cleanly.
    let o5 = typ(&mut e, "bjks");
    let ban_idx = o5.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e.pick(ban_idx).unwrap().unwrap();
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "板空");
    e.set_today(Some(101));
    let o_bjk = typ(&mut e, "bjk");
    assert!(o_bjk.candidates.iter().any(|w| w == "板空"), "learned newword appears on trailing key bjk: {:?}", o_bjk.candidates);
    let bk_idx = o_bjk.candidates.iter().position(|w| w == "板空").unwrap();
    assert_eq!(e.pick(bk_idx).unwrap().unwrap().commit, "板空");
    assert_eq!(e.learner().new_word_day(&["ㄅㄢˇ".into(), "ㄎㄨㄥ".into()], "板空"), Some(101));

    // Learning disabled at pick time must not learn a picked completion.
    let _ = e.learning_clear();
    e.set_left_context("我");
    let o_pause = typ(&mut e, "nih");
    let h2 = o_pause.candidates.iter().position(|w| w == "你還").unwrap();
    e.set_learning(false);
    assert_eq!(e.pick(h2).unwrap().unwrap().commit, "你還");
    assert!(e.learner().is_empty());
    e.set_learning(true);
}

#[test]
fn flypy_decayed_newword_excluded_from_completions_and_compound_tail_newword_learns_and_forgets() {
    let lex_text = "\
ㄨㄛˇ 我 -1.0
ㄅㄢˇ 板 -2.0
ㄅㄢˋ 半 -1.0
ㄅㄢˋ-ㄎㄨㄥ 半空 -1.2
ㄎㄨㄥ 空 -1.4
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let reading_bk = vec!["ㄅㄢˇ".to_string(), "ㄎㄨㄥ".to_string()];

    // 1a. LM engine: decayed NEWWORD (< ACTIVE = 0.5) must stay out of trailing & prefix completions
    // while still remaining visible on full readings for Cmd+Backspace forgetting.
    let lm = small_lm();
    let capped = Arc::new(core::lm::CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex.clone(), Layout::Flypy);
    e.set_lm(lm.clone(), capped);
    e.set_demote(false).unwrap();
    e.set_learning(true);
    e.set_prediction(true).unwrap();
    e.set_today(Some(100));

    let o_teach = typ(&mut e, "bjks");
    let ban_idx = o_teach.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e.pick(ban_idx).unwrap().unwrap();
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "板空");
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), Some(100));

    // Active (day 100): appears in trailing-key and phrase-prefix completions.
    assert!(typ(&mut e, "bjk").candidates.iter().any(|w| w == "板空"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    assert!(typ(&mut e, "bj").candidates.iter().any(|w| w == "板空"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Decayed below ACTIVE on day 120 (0.5^(20/14) < 0.5): excluded from completions, still in exact_cands.
    e.set_today(Some(120));
    let o_tr_decayed = typ(&mut e, "bjk");
    assert!(!o_tr_decayed.candidates.iter().any(|w| w == "板空"), "decayed newword must not appear on trailing key: {:?}", o_tr_decayed.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_pf_decayed = typ(&mut e, "bj");
    assert!(!o_pf_decayed.candidates.iter().any(|w| w == "板空"), "decayed newword must not appear in phrase prefix: {:?}", o_pf_decayed.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    let o_full = typ(&mut e, "bjks");
    let full_bk_idx = o_full.candidates.iter().position(|w| w == "板空").expect("decayed newword remains visible on full reading");
    for _ in 0..full_bk_idx {
        let _ = e.key(Key::new(KeyKind::Right)).unwrap();
    }
    let after_forget_decayed = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert!(!after_forget_decayed.candidates.iter().any(|w| w == "板空"));
    assert_eq!(e.learner().new_word_day(&reading_bk, "板空"), None);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // 1b. No-LM engine: decayed NEWWORD also stays out of trailing completions while remaining on full readings.
    let mut e_nolm = Engine::with_lexicon(lex.clone(), Layout::Flypy);
    e_nolm.set_learning(true);
    e_nolm.set_today(Some(100));
    let o_teach_nolm = typ(&mut e_nolm, "bjks");
    let ban_nolm = o_teach_nolm.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e_nolm.pick(ban_nolm).unwrap().unwrap();
    assert_eq!(e_nolm.key(Key::new(KeyKind::Space)).unwrap().commit, "板空");
    assert!(typ(&mut e_nolm, "bjk").candidates.iter().any(|w| w == "板空"));
    let _ = e_nolm.key(Key::new(KeyKind::Esc)).unwrap();

    e_nolm.set_today(Some(120));
    assert!(!typ(&mut e_nolm, "bjk").candidates.iter().any(|w| w == "板空"));
    let _ = e_nolm.key(Key::new(KeyKind::Esc)).unwrap();
    let o_full_nolm = typ(&mut e_nolm, "bjks");
    let nolm_idx = o_full_nolm.candidates.iter().position(|w| w == "板空").expect("decayed newword visible on no-LM full reading");
    for _ in 0..nolm_idx {
        let _ = e_nolm.key(Key::new(KeyKind::Right)).unwrap();
    }
    let _ = e_nolm.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(e_nolm.learner().new_word_day(&reading_bk, "板空"), None);
    let _ = e_nolm.key(Key::new(KeyKind::Esc)).unwrap();

    // 2. Compound prefix + tail NEWWORD completion (`learned_new: false`) learns on non-first pick and forgets cleanly.
    e.set_today(Some(100));
    let o_re = typ(&mut e, "bjks");
    let ban2 = o_re.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e.pick(ban2).unwrap().unwrap();
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "板空");

    let o_comp = typ(&mut e, "wobjk");
    assert_eq!(o_comp.candidates[0], "我半空");
    let wb_idx = o_comp.candidates.iter().position(|w| w == "我板空").expect("compound tail newword 我板空 appears on wobjk");
    assert!(wb_idx > 0);
    assert_eq!(e.pick(wb_idx).unwrap().unwrap().commit, "我板空");
    assert!(e.learner().records().iter().any(|r| r.word == "我板空"), "compound tail completion must write learned record");

    let o_comp_promoted = typ(&mut e, "wobjk");
    assert_eq!(o_comp_promoted.candidates[0], "我板空", "learned compound tail completion promotes to #0");
    let after_forget_comp = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(after_forget_comp.candidates[0], "我半空", "Cmd+Backspace forgets compound tail completion");
    assert!(e.learner().records().iter().all(|r| r.word != "我板空"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Also verify compound tail NEWWORD pick learns in no-LM mode.
    e_nolm.set_today(Some(100));
    let o_re_nolm = typ(&mut e_nolm, "bjks");
    let ban3 = o_re_nolm.candidates.iter().position(|w| w == "板").unwrap();
    let _ = e_nolm.pick(ban3).unwrap().unwrap();
    assert_eq!(e_nolm.key(Key::new(KeyKind::Space)).unwrap().commit, "板空");
    let o_comp_nolm = typ(&mut e_nolm, "wobjk");
    assert_eq!(o_comp_nolm.candidates[0], "我半空");
    let wb_nolm_idx = o_comp_nolm.candidates.iter().position(|w| w == "我板空").expect("no-LM compound tail newword 我板空");
    assert!(wb_nolm_idx > 0);
    assert_eq!(e_nolm.pick(wb_nolm_idx).unwrap().unwrap().commit, "我板空");
    assert!(e_nolm.learner().records().iter().any(|r| r.word == "我板空"));
}

#[test]
fn flypy_completions_handle_high_fanout_and_long_sequences_on_real_model() {
    let mut e = flypy_real_lm();
    let seqs = ["nihc", "jbtmtmqihfhc", "womfjbt", "yiyiyi", "buhcyi", "de", "wo", "ui", "nih", "jbt", "jbtm", "jbtmt"];
    for seq in seqs {
        for ch in seq.chars() {
            let o = e.key(plain(ch)).unwrap();
            assert!(o.handled);
        }
        let _ = e.key(Key::new(KeyKind::Backspace)).unwrap();
        let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    }
}

#[test]
#[ignore]
fn timing_flypy_completions_real_model_and_50k_records() {
    use core::learn::{Record, CAPACITY};
    use core::learn_store::LearnStore;

    let bench = |e: &mut Engine, label: &str| {
        let seqs = ["nihc", "jbtmtmqihfhc", "womfjbt", "yiyiyi", "buhcyi", "de", "wo", "ui", "nih", "jbt", "jbtm", "jbtmt"];
        // Warm up lazy TonelessIndex & PredictIndex once.
        let _ = typ(e, "ni");
        let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
        let mut times_us = Vec::new();
        for _ in 0..3 {
            for seq in seqs {
                for ch in seq.chars() {
                    let t0 = std::time::Instant::now();
                    let o = e.key(plain(ch)).unwrap();
                    times_us.push(t0.elapsed().as_secs_f64() * 1_000.0);
                    assert!(o.handled);
                }
                let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
            }
        }
        times_us.sort_by(f64::total_cmp);
        let n = times_us.len();
        println!(
            "## flypy_time:{label} keys={n} p50_ms={:.3} p95_ms={:.3} max_ms={:.3}",
            times_us[n / 2],
            times_us[(n * 95) / 100],
            times_us[n - 1]
        );
    };

    let mut e_off = flypy_real_lm();
    e_off.set_prediction(false).unwrap();
    bench(&mut e_off, "0_pred_off");

    let mut e_on = flypy_real_lm();
    e_on.set_prediction(true).unwrap();
    bench(&mut e_on, "0_pred_on");

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dev_txt = std::fs::read_to_string(root.join("eval/dev/user-typing.txt")).unwrap();
    let mut reading_pool: Vec<Vec<String>> = Vec::new();
    for line in dev_txt.lines() {
        let Some(rd) = line.split('|').nth(2) else { continue };
        let syls: Vec<String> = rd.split_whitespace().map(str::to_string).collect();
        for len in 1..=3usize {
            for win in syls.windows(len) {
                reading_pool.push(win.to_vec());
            }
        }
    }
    assert!(!reading_pool.is_empty());
    let flypy_readings: [Vec<String>; 4] = [
        vec!["ㄋㄧˇ".into(), "ㄏㄠˇ".into()],
        vec!["ㄐㄧㄣ".into(), "ㄊㄧㄢ".into(), "ㄊㄧㄢ".into(), "ㄑㄧˋ".into()],
        vec!["ㄨㄛˇ".into(), "ㄇㄣ˙".into()],
        vec!["ㄊㄧㄢ".into(), "ㄑㄧˋ".into()],
    ];

    let dir = std::env::temp_dir().join(format!("shanjie-flypy-50k-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (store, _, _) = LearnStore::open(&dir).unwrap();
    let ctxs: Vec<String> = "我你他這那的會是可以有在們"
        .chars()
        .flat_map(|a| "我你他這那的會是可以".chars().map(move |b| format!("{a}{b}")))
        .chain(std::iter::once("^>$".to_string()))
        .collect();
    let records: Vec<Record> = (0..CAPACITY)
        .map(|i| {
            let reading = if i < 50 {
                flypy_readings[i % flypy_readings.len()].clone()
            } else {
                reading_pool[(i - 50) % reading_pool.len()].clone()
            };
            Record {
                context: ctxs[i % ctxs.len()].clone(),
                reading,
                word: format!("詞{}", char::from_u32(0x4e00 + (i % 1000) as u32).unwrap()),
                weight: 2.0,
                day: 20_763,
            }
        })
        .collect();
    store.save(&records).unwrap();
    drop(store);

    let mut e_50k = flypy_real_lm();
    e_50k.set_learning(true);
    e_50k.set_today(Some(20_763));
    e_50k.learning_open(&dir).unwrap();
    e_50k.set_prediction(false).unwrap();
    bench(&mut e_50k, "50k_pred_off");
    e_50k.set_prediction(true).unwrap();
    bench(&mut e_50k, "50k_pred_on");
    let _ = std::fs::remove_dir_all(&dir);
}

/// docs/spec/keys-and-composition.md §4.1.1: under key scheme 0, `set_ctrl_punct` gives Flypy rule 1m's 11 keys as key scheme 1 does (the same code in
/// `dispatch_flypy`): on an empty composition the mark is sent, while composing the sentence is sent with the mark after it. `Ctrl+\` stays key scheme 0's.
#[test]
fn ctrl_punct_does_in_flypy_what_key_scheme_1_does() {
    let marks = [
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
    for (ch, m, mark) in marks {
        for typed in ["", "nihc"] {
            let mut ms = flypy();
            ms.set_key_scheme(1).unwrap();
            let mut on = flypy();
            on.set_ctrl_punct(true).unwrap();
            let mut off = flypy();
            for c in typed.chars() {
                ms.key(plain(c)).unwrap();
                on.key(plain(c)).unwrap();
                off.key(plain(c)).unwrap();
            }
            let want = ms.key(Key::ch(ch, m)).unwrap();
            let got = on.key(Key::ch(ch, m)).unwrap();
            assert!(got.handled == want.handled && got.commit == want.commit && got.preedit == want.preedit, "{ch} mod {m} after {typed:?}");
            let sent = if typed.is_empty() { mark.to_string() } else { format!("你好{mark}") };
            assert!(got.handled && got.commit == sent && got.preedit.is_empty(), "{ch} mod {m} after {typed:?}");
            assert!(!off.key(Key::ch(ch, m)).unwrap().handled, "{ch} mod {m} after {typed:?}: off, rule 1 passes it on");
        }
    }
    let mut on = flypy();
    on.set_ctrl_punct(true).unwrap();
    let o = on.key(Key::ch('\\', MOD_CONTROL)).unwrap();
    assert!(o.handled && o.commit == "、", "Ctrl+\\ stays key scheme 0's");
}

/// The ASCII state passes rule 1m's keys on in Flypy as in the other layouts, under key scheme 1 and with `set_ctrl_punct` alike.
#[test]
fn ctrl_punct_keys_pass_on_in_the_ascii_state_in_flypy() {
    for scheme_1 in [true, false] {
        let mut e = flypy();
        if scheme_1 {
            e.set_key_scheme(1).unwrap();
        } else {
            e.set_ctrl_punct(true).unwrap();
        }
        e.set_ascii(true).unwrap();
        for (ch, m) in [(',', MOD_CONTROL), ('.', MOD_CONTROL), ('/', MOD_CONTROL | MOD_SHIFT), ('1', MOD_CONTROL | MOD_SHIFT)] {
            let o = e.key(Key::ch(ch, m)).unwrap();
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "{ch} mod {m}, scheme 1 {scheme_1}");
        }
    }
}
