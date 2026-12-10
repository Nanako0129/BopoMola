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
