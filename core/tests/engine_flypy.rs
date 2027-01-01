//! Integration tests for the Double Pinyin (`Layout::Flypy`, default Microsoft Double Pinyin) frontend,
//! built-in Microsoft (`0`) & GB/T 34947-2017 (`1`) schemes, four-format custom import, and security matrix.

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
    let o = typ(&mut e, "nihk");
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

    // Multi-syllable continuous sentence (Microsoft Double Pinyin): jntmtmqihfhk -> 今天天氣很好
    let o2 = typ(&mut e, "jntmtmqihfhk");
    assert_eq!(o2.preedit, "今天天氣很好");
    assert_eq!(o2.candidates.first().map(String::as_str), Some("今天天氣很好"));
    let c2 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c2.commit, "今天天氣很好");
}

#[test]
fn option_backspace_deletes_a_flypy_word_or_unfinished_tail() {
    let mut e = flypy();
    let delete = Key { modifiers: MOD_OPTION, ..Key::new(KeyKind::Backspace) };
    assert!(!e.key(delete).unwrap().handled);
    assert_eq!(typ(&mut e, "jntmtmqihfhk").preedit, "今天天氣很好");
    let word = e.key(delete).unwrap();
    assert!(word.handled && word.commit.is_empty());
    assert_eq!(word.preedit, "今天天氣");
    assert_eq!(typ(&mut e, "h").preedit, "今天天氣h");
    assert_eq!(e.key(delete).unwrap().preedit, "今天天氣");

    e.set_english(true).unwrap();
    e.key(shift('x')).unwrap();
    assert_eq!(e.key(delete).unwrap().preedit, "今天天氣");
    assert_eq!(e.key(delete).unwrap().preedit, "今天", "remove only the last confirmed word");
    let empty = e.key(delete).unwrap();
    assert!(empty.handled && empty.preedit.is_empty() && empty.candidates.is_empty());
    assert!(!e.key(delete).unwrap().handled);
}

#[test]
fn partial_prefix_pick_and_backspace_into_confirmed() {
    let mut e = flypy();
    let o = typ(&mut e, "jntmtm");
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
    // Next Backspace pops confirmed "今天" back to its raw "jntm".
    let b3 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b3.preedit, "今天");
    assert!(!b3.candidates.is_empty());
    let b4 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b4.preedit, "近t");
}

#[test]
fn enter_commits_raw_ascii_without_learning_and_shift_enter_passes_through() {
    let mut e = flypy();
    e.set_learning(true);
    let _ = typ(&mut e, "nihk");
    let raw = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(raw.handled);
    assert_eq!(raw.commit, "nihk");
    assert!(raw.preedit.is_empty());
    assert!(e.learner().is_empty());

    // Shift+Enter commits raw ASCII and lets the host submit/pass through (handled == false).
    let _ = typ(&mut e, "nihk");
    let sraw = e.key(Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
    assert!(!sraw.handled);
    assert_eq!(sraw.commit, "nihk");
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
    let o0 = typ(&mut e, "nihk");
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
    let _ = typ(&mut e, "nihk");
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

    let _ = typ(&mut e, "nihk");
    let comp_lb = e.key(plain('[')).unwrap();
    assert!(comp_lb.handled && comp_lb.commit == "你好[");

    let _ = typ(&mut e, "nihk");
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
    let _ = typ(&mut e, "nihk");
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

    let o = typ(&mut e, "nihk");
    let idx = o.candidates.iter().position(|w| w == "匿號").unwrap();
    assert!(idx > 0);
    let c = e.pick(idx).unwrap().unwrap();
    assert_eq!(c.commit, "匿號");
    assert!(!e.learner().is_empty());

    // Repeating with context "他": "匿號" is now top candidate via learned weight; forget with Cmd+Backspace.
    e.set_left_context("他");
    let o2 = typ(&mut e, "nihk");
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

        let o = typ(&mut e, "nihk");
        assert!(o.handled);
        assert_eq!(o.preedit, "你hk");
        assert_eq!(o.candidates.first().map(String::as_str), Some("你"));

        let raw = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw.commit, "nihk");
        assert!(raw.preedit.is_empty());

        // Confirming decoded prefix leaves undecodable tail raw; Enter still commits full raw keys.
        let _ = typ(&mut e, "nihk");
        let after_sp = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(after_sp.preedit, "你hk");
        assert!(after_sp.commit.is_empty());
        assert!(after_sp.candidates.is_empty());
        let raw2 = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw2.commit, "nihk");

        // Backspace trims trailing raw key, then Enter commits "nih".
        let _ = typ(&mut e, "nihk");
        let b1 = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert_eq!(b1.preedit, "你h");
        let raw3 = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw3.commit, "nih");

        // All-undecodable syntactically valid pair stays raw without clearing or erroring.
        let only_bad = typ(&mut e, "hk");
        assert!(only_bad.handled);
        assert_eq!(only_bad.preedit, "hk");
        assert!(only_bad.candidates.is_empty());
        let raw4 = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw4.commit, "hk");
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
    let o = typ(&mut e, "nihk");
    let idx = o.candidates.iter().position(|w| w == "逆").unwrap();
    let _ = e.pick(idx).unwrap().unwrap();
    e.set_learning(true);
    let c = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c.commit, "逆好");
    assert!(e.learner().is_empty());

    // 2. Re-pick while learning is on, pause mid-composition, then re-enable before commit: must not learn.
    let o = typ(&mut e, "nihk");
    let idx = o.candidates.iter().position(|w| w == "逆").unwrap();
    let _ = e.pick(idx).unwrap().unwrap();
    e.set_learning(false);
    e.set_learning(true);
    let c2 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c2.commit, "逆好");
    assert!(e.learner().is_empty());

    // 3. Re-pick while learning is on, call learning_clear() mid-composition, then commit: must not learn.
    let o = typ(&mut e, "nihk");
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
fn microsoft_ue_u_compat_aliases_decode_like_canonical_and_keep_raw_keys() {
    let pairs = [
        ("nt", "nv"),
        ("lt", "lv"),
        ("jv", "jt"),
        ("qv", "qt"),
        ("xv", "xt"),
        ("yv", "yt"),
        ("jy", "ju"),
        ("qy", "qu"),
        ("xy", "xu"),
        ("yy", "yu"),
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

    // Multi-syllable word: "ojqr" (an quan) decodes "安全" under Microsoft Double Pinyin (`an=j`, `uan=r`, zero=`o`).
    let mut e_ms = flypy();
    let o_ms = typ(&mut e_ms, "ojqr");
    assert_eq!(o_ms.preedit, "安全");
    let raw_ms = e_ms.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(raw_ms.commit, "ojqr");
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
fn fuzzy_ties_follow_lexicon_load_order_not_reading_bucket_order() {
    // 乙 (reading ㄓㄨㄥˇ) is loaded before 甲 (ㄓㄨㄥ) at the same score: it must list first, though the
    // ㄓㄨㄥ bucket is walked before ㄓㄨㄥˇ. 中 scores lower, so it comes after both.
    let lex_text = "\
ㄗㄨㄥ 宗 -10.0
ㄓㄨㄥ 中 -10.0
ㄓㄨㄥˇ 乙 -1.0
ㄓㄨㄥ 甲 -1.0
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_fuzzy(1 << 1).unwrap();
    let out = typ(&mut e, "zs");
    let at = |w: &str| out.candidates.iter().position(|c| c == w).unwrap_or_else(|| panic!("{w} missing: {:?}", out.candidates));
    assert!(at("乙") < at("甲"), "{:?}", out.candidates);
    assert!(at("甲") < at("中"), "{:?}", out.candidates);
}

#[test]
fn in_place_setter_preserves_open_flypy_selection_and_candidate_list() {
    let mut e = flypy();
    let o0 = typ(&mut e, "nihk");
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
    let o0 = typ(&mut e, "nihk");
    // Find a single-char candidate for `ni` so choosing it leaves `hk` in `raw_buf`.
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

    // Backspace both unconfirmed keys (`k`, `h`) so confirmed prefix remains while raw_buf is empty.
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
        for c in "nihk".chars() {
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
    let mut e_jnt_nolm = flypy();
    let o_jnt = typ(&mut e_jnt_nolm, "jnt");
    assert_eq!(o_jnt.preedit, "近t");
    assert_eq!(o_jnt.candidates.first().map(String::as_str), Some("今天"));
    let c_jnt = e_jnt_nolm.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(c_jnt.commit, "今天");

    // 2. Real LM mode: nih, jnt, ZeroStart (woy/woo), multi-word tail-lexicon (womfjnt),
    //    and bigram continuations (womfh, jntmt).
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

    let o_jnt_lm = typ(&mut e, "jnt");
    assert_eq!(o_jnt_lm.preedit, "今t");
    assert_eq!(o_jnt_lm.candidates.first().map(String::as_str), Some("今天"));
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "今天");

    // ZeroStart trailing keys in Microsoft Double Pinyin: woy -> 我要, woo -> 我愛
    let o_woy = typ(&mut e, "woy");
    assert_eq!(o_woy.preedit, "我y");
    assert!(o_woy.candidates.iter().any(|w| w == "我要"), "woy has 我要: {:?}", o_woy.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_woo = typ(&mut e, "woo");
    assert_eq!(o_woo.preedit, "我o");
    assert!(o_woo.candidates.iter().any(|w| w == "我愛"), "woo has 我愛: {:?}", o_woo.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Multi-word tail-lexicon: womfjnt -> 我們今天
    let o_womfjnt = typ(&mut e, "womfjnt");
    assert!(o_womfjnt.candidates.iter().any(|w| w == "我們今天"), "womfjnt has 我們今天: {:?}", o_womfjnt.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Bigram continuations with trailing key: womfh -> 我們會 / 我們還, jntmt -> 今天天氣
    let o_womfh = typ(&mut e, "womfh");
    assert!(o_womfh.candidates.iter().any(|w| w == "我們會"), "womfh has 我們會: {:?}", o_womfh.candidates);
    assert!(o_womfh.candidates.iter().any(|w| w == "我們還"), "womfh has 我們還: {:?}", o_womfh.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    let o_jntmt = typ(&mut e, "jntmt");
    assert!(o_jntmt.candidates.iter().any(|w| w == "今天天氣"), "jntmt has 今天天氣: {:?}", o_jntmt.candidates);
    let off_jntmt = e.set_prediction(false).unwrap();
    assert!(
        !off_jntmt.candidates.iter().any(|w| w == "今天天氣"),
        "set_prediction(false) drops longer trailing completion 今天天氣: {:?}",
        off_jntmt.candidates
    );
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_nih_off = typ(&mut e, "nih");
    assert!(o_nih_off.candidates.iter().any(|w| w == "你好"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    let o_jnt_off = typ(&mut e, "jnt");
    assert_eq!(o_jnt_off.candidates.first().map(String::as_str), Some("今天"));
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
    // 1. Real LM: jntm keeps "今天" at index 0, includes longer completions, and toggles cleanly.
    let mut e = flypy_real_lm();
    let o_jntm = typ(&mut e, "jntm");
    assert_eq!(o_jntm.preedit, "今天");
    assert_eq!(o_jntm.candidates.first().map(String::as_str), Some("今天"));
    assert!(
        o_jntm.candidates.iter().any(|w| w.starts_with("今天") && w.chars().count() > 2),
        "jntm suggests phrase prefix completions: {:?}",
        o_jntm.candidates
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
    let raw_tail = typ(&mut e, "jntmbq");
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
    let o_nopath_base = typ(&mut e_nopath, "jntm");
    assert!(o_nopath_base.candidates.iter().any(|w| w == "今天天氣"));
    let o_nopath = typ(&mut e_nopath, "hh"); // "hh" (ㄏㄤ) is FlySeg::Full but absent in synthetic lex -> NoPath fallback to decoded_n = 2 < valid_n = 3
    assert!(
        o_nopath.candidates.iter().all(|w| w.chars().count() <= 2),
        "NoPath truncation suppresses phrase-prefix completions: {:?}",
        o_nopath.candidates
    );

    // 2. Synthetic LM bigram continuation: 今天 -> 天氣 surfaces "今天天氣" on jntm and commits it.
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

    let o_syn = typ(&mut e_syn, "jntm");
    assert_eq!(o_syn.candidates[0], "今天");
    let tq_idx = o_syn.candidates.iter().position(|w| w == "今天天氣").expect("bigram continuation 今天天氣 appears on jntm");
    let committed = e_syn.pick(tq_idx).unwrap().unwrap();
    assert_eq!(committed.commit, "今天天氣");
    assert!(committed.preedit.is_empty());

    // Without prediction, jntm drops 今天天氣.
    e_syn.set_prediction(false).unwrap();
    let o_syn_off = typ(&mut e_syn, "jntm");
    assert!(!o_syn_off.candidates.iter().any(|w| w == "今天天氣"));
}

#[test]
fn flypy_completion_learning_and_cmd_backspace_forgetting() {
    let lex_text = "\
ㄋㄧˇ 你 -1.5
ㄏㄞˊ 還 -7.0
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

    // 2. Learning + Cmd+Backspace forgetting on phrase prefix completion (jntm -> "今天天氣" at sentence start).
    let o3 = typ(&mut e, "jntm");
    let tq_idx = o3.candidates.iter().position(|w| w == "今天天氣").unwrap();
    assert!(tq_idx > 0);
    assert_eq!(e.pick(tq_idx).unwrap().unwrap().commit, "今天天氣");
    // Re-typing jntm keeps "今天" at #0 and promotes "今天天氣" to #1 (right after decoded_text).
    let o4 = typ(&mut e, "jntm");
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
    let seqs = ["nihk", "jntmtmqihfhk", "womfjnt", "yiyiyi", "buhkyi", "de", "wo", "ui", "nih", "jnt", "jntm", "jntmt"];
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
        let seqs = ["nihk", "jntmtmqihfhk", "womfjnt", "yiyiyi", "buhkyi", "de", "wo", "ui", "nih", "jnt", "jntm", "jntmt"];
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
        for typed in ["", "nihk"] {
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

/// docs/spec/english-mixed.md §4.2: an open English run ends and goes out with the mark, in one commit, behind a Chinese word too. Passed on as before: another
/// Ctrl key, the setting off, and the ASCII state.
#[test]
fn ctrl_punct_ends_an_open_english_run_in_flypy() {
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
    for scheme in 0..3 {
        let mut e = flypy();
        e.set_english(true).unwrap();
        assert!(e.set_key_scheme(scheme).unwrap().is_some());
        for (ch, m, mark) in marks {
            for (chinese, shown) in [("", ""), ("nihk", "你好")] {
                let what = format!("scheme {scheme}, {ch} mod {m} after {chinese:?}");
                let open = |e: &mut Engine, mode: u32| {
                    e.reset(ResetMode::Discard);
                    assert!(e.set_ctrl_punct_mode(mode).unwrap().is_some());
                    if !chinese.is_empty() {
                        typ(e, chinese);
                    }
                    e.key(shift('H')).unwrap();
                    let o = typ(e, "ello");
                    assert!(o.preedit == format!("{shown}Hello") && o.english_run_utf16_len == 5, "premise: {what}");
                    o
                };
                open(&mut e, 1);
                let o = e.key(Key::ch(ch, m)).unwrap();
                assert!(o.handled && o.preedit.is_empty() && o.english_run_utf16_len == 0, "{what}");
                assert_eq!(o.commit, format!("{shown}Hello{mark}"), "{what}");
                let after = e.key(Key::new(KeyKind::Enter)).unwrap();
                assert!(!after.handled && after.commit.is_empty(), "{what}: nothing is left to send");

                let before = open(&mut e, 2);
                let off = e.key(Key::ch(ch, m)).unwrap();
                assert!(!off.handled && off == Output { handled: false, ..before }, "{what}: off");
                let before = open(&mut e, 1);
                let other = e.key(Key::ch('a', MOD_CONTROL)).unwrap();
                assert!(!other.handled && other == Output { handled: false, ..before }, "{what}: Ctrl+a");
                open(&mut e, 1);
                let before = e.set_ascii(true).unwrap();
                let ascii = e.key(Key::ch(ch, m)).unwrap();
                assert!(!ascii.handled && ascii == Output { handled: false, ..before }, "{what}: the ASCII state");
                e.set_ascii(false).unwrap();
            }
        }
    }
}

/// Rule 1o (docs/spec/keys-and-composition.md §2.3, §4.1): behind an open English run Option's full-width character ends the run and goes out with the sentence, as
/// every other mark does. Still eaten: unfinished keys, a confirmed word, and the run's row entered. Passed on in the ASCII state.
#[test]
fn option_ends_an_open_english_run_in_flypy() {
    let cells = [(';', 0, '；'), (';', MOD_SHIFT, '：'), (',', 0, '，'), (',', MOD_SHIFT, '《'), ('1', 0, '１'), ('1', MOD_SHIFT, '！'), ('a', 0, 'ａ'), ('a', MOD_SHIFT, 'Ａ')];
    for scheme in 0..3 {
        let mut e = flypy();
        e.set_english(true).unwrap();
        assert!(e.set_key_scheme(scheme).unwrap().is_some());
        for (ch, m, mark) in cells {
            let key = Key::ch(ch, MOD_OPTION | m);
            for (chinese, shown) in [("", ""), ("nihk", "你好")] {
                let what = format!("scheme {scheme}, Option+{ch} mod {m} after {chinese:?}");
                let open = |e: &mut Engine| {
                    e.reset(ResetMode::Discard);
                    e.set_ascii(false).unwrap();
                    if !chinese.is_empty() {
                        typ(e, chinese);
                    }
                    e.key(shift('H')).unwrap();
                    let o = typ(e, "ello");
                    assert!(o.preedit == format!("{shown}Hello") && o.english_run_utf16_len == 5, "premise: {what}");
                    o
                };
                open(&mut e);
                let o = e.key(key).unwrap();
                assert!(o.handled && o.preedit.is_empty() && o.english_run_utf16_len == 0, "{what}");
                assert_eq!(o.commit, format!("{shown}Hello{mark}"), "{what}");
                let after = e.key(Key::new(KeyKind::Enter)).unwrap();
                assert!(!after.handled && after.commit.is_empty(), "{what}: nothing is left to send");

                if !open(&mut e).candidates.is_empty() {
                    let before = e.key(Key::new(KeyKind::Tab)).unwrap();
                    assert!(before.selected.is_some(), "premise, the row is entered: {what}");
                    assert!(e.key(key).unwrap() == before, "{what}: the row entered");
                }
                open(&mut e);
                let before = e.key(Key::new(KeyKind::Space)).unwrap();
                assert!(before.preedit == format!("{shown}Hello") && before.english_run_utf16_len == 0, "premise, a confirmed word: {what}");
                let o = e.key(key).unwrap();
                assert!(o.handled && o.commit.is_empty() && o.preedit == before.preedit, "{what}: a confirmed word");
                open(&mut e);
                let before = e.set_ascii(true).unwrap();
                let ascii = e.key(key).unwrap();
                assert!(!ascii.handled && ascii == Output { handled: false, ..before }, "{what}: the ASCII state");
                e.set_ascii(false).unwrap();
            }
            for unfinished in ["n", "nihk", "nih"] {
                e.reset(ResetMode::Discard);
                let before = typ(&mut e, unfinished);
                let o = e.key(key).unwrap();
                assert!(o.handled && o.commit.is_empty() && o.preedit == before.preedit, "scheme {scheme}, Option+{ch} mod {m} after {unfinished}");
            }
        }
    }
}

/// `set_ascii(true)` in Flypy moves the unfinished keys into the English run under every key scheme (docs/spec/keys-and-composition.md §9.3): only the Zhuyin
/// layouts drop the unfinished syllable under key scheme 1.
#[test]
fn a_lone_shift_keeps_the_unfinished_keys_in_flypy_under_every_key_scheme() {
    for scheme in 0..3 {
        let mut e = flypy();
        e.set_english(true).unwrap();
        assert!(e.set_key_scheme(scheme).unwrap().is_some());
        typ(&mut e, "nih");
        assert_eq!(e.set_ascii(true).unwrap().preedit, "你h", "scheme {scheme}");
        assert_eq!(typ(&mut e, "i").preedit, "你hi", "scheme {scheme}");
    }
}

/// What a run in the sentence does to the learning records does not depend on the mark that sends it: Ctrl+, as the plain comma, and `Hello，` alone learns nothing.
#[test]
fn ctrl_punct_behind_an_english_run_learns_as_the_plain_comma_in_flypy() {
    let sent = |keys: &str, pick: Option<&str>, comma: Key| {
        let mut e = flypy();
        e.set_english(true).unwrap();
        e.set_ctrl_punct(true).unwrap();
        e.set_learning(true);
        e.set_today(Some(100));
        if !keys.is_empty() {
            let o = typ(&mut e, keys);
            if let Some(word) = pick {
                let at = o.candidates.iter().position(|w| w == word).expect("the word is listed");
                e.pick(at).unwrap().unwrap();
            }
        }
        e.key(shift('H')).unwrap();
        typ(&mut e, "ello");
        let o = e.key(comma).unwrap();
        assert!(o.handled && o.preedit.is_empty());
        (o.commit, e)
    };
    let (text, e) = sent("", None, Key::ch(',', MOD_CONTROL));
    assert_eq!(text, "Hello，");
    assert!(e.learner().is_empty(), "an English word alone is not learned");

    let (text, with_ctrl) = sent("bjks", Some("板"), Key::ch(',', MOD_CONTROL));
    let (plain_text, with_plain) = sent("bjks", Some("板"), plain(','));
    assert_eq!(text, "板空Hello，");
    assert_eq!(text, plain_text);
    assert!(!with_plain.learner().is_empty(), "premise: the re-pick is learned");
    assert!(with_ctrl.learner().records() == with_plain.learner().records(), "the same records");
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

/// `Ctrl+\` too: in the ASCII state it passes on and the composition stays; in Chinese mode key schemes 0 and 2 send it with the `、`.
#[test]
fn ctrl_backslash_passes_on_in_the_ascii_state_in_flypy() {
    let ctrl_bs = Key::ch('\\', MOD_CONTROL);
    for scheme in 0..3 {
        for typed in ["", "HELLO", "HI!"] {
            let mut e = flypy();
            e.set_key_scheme(scheme).unwrap().unwrap();
            assert_eq!(typ(&mut e, "nihk").preedit, "你好");
            e.set_ascii(true).unwrap();
            if !typed.is_empty() {
                typ(&mut e, typed);
            }
            let before = e.set_ascii(true).unwrap();
            let o = e.key(ctrl_bs).unwrap();
            assert!(!o.handled && o == Output { handled: false, ..before }, "scheme {scheme}, {typed:?}");
            assert_eq!(o.preedit, format!("你好{typed}"), "scheme {scheme}");
        }
        let mut e = flypy();
        e.set_key_scheme(scheme).unwrap().unwrap();
        e.set_ascii(true).unwrap();
        let o = e.key(ctrl_bs).unwrap();
        assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "scheme {scheme}, empty");
        e.set_ascii(false).unwrap();
        typ(&mut e, "nihk");
        let o = e.key(ctrl_bs).unwrap();
        assert_eq!((o.handled, o.commit.as_str()), if scheme == 1 { (false, "") } else { (true, "你好、") }, "scheme {scheme}, Chinese mode");
    }
}

/// docs/spec/keys-and-composition.md §9.3: Shift+Space is the Space of the ASCII state here too.
#[test]
fn shift_space_in_the_ascii_state_types_the_space_in_flypy() {
    let shift_space = Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT };
    for scheme in 0..3 {
        let mut e = flypy();
        e.set_key_scheme(scheme).unwrap().unwrap();
        typ(&mut e, "nihk");
        e.set_ascii(true).unwrap();
        typ(&mut e, "HELLO");
        let o = e.key(shift_space).unwrap();
        assert!(o.handled && o.commit.is_empty() && o.preedit == "你好HELLO ", "scheme {scheme}");
        assert_eq!(typ(&mut e, "WORLD").preedit, "你好HELLO WORLD", "scheme {scheme}");
        assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "你好HELLO WORLD", "scheme {scheme}");
    }
}

// ============================================================================
// SHUANGPIN-SCHEME-1: Built-in completeness, `;` routing, 4-format equivalence,
// full security matrix, DoS caps, Shared/async isolation, and 10k+ fuzz tests.
// ============================================================================

fn serialize_shanjie_json(scheme: &core::flypy::ShuangpinScheme) -> String {
    let mut out = String::from("{\"format\":\"shanjie.shuangpin.v1\",\"initials\":{");
    for (i, (k, b)) in scheme.iter_initials().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("\"{k}\":\"{b}\""));
    }
    out.push_str("},\"zero_starts\":[");
    for (i, k) in scheme.iter_zero_starts().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("\"{k}\""));
    }
    out.push_str("],\"pairs\":{");
    for (i, ((k1, k2), bodies)) in scheme.iter_pairs().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("\"{k1}{k2}\":["));
        for (j, &b) in bodies.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&format!("\"{b}\""));
        }
        out.push(']');
    }
    out.push_str("}}");
    out
}

#[test]
fn semicolon_positive_and_negative_routing_and_first_key_bodies() {
    use core::flypy::{ShuangpinScheme, SCHEME_ID_GB, SCHEME_ID_MICROSOFT};

    let ms = ShuangpinScheme::builtin(SCHEME_ID_MICROSOFT).unwrap();
    let gb = ShuangpinScheme::builtin(SCHEME_ID_GB).unwrap();
    assert_eq!(ms.unique_body_count(), 414);
    assert_eq!(ms.pair_count(), 422);
    assert_eq!(ms.max_bodies_per_pair(), 2);
    assert_eq!(gb.unique_body_count(), 414);
    assert_eq!(gb.pair_count(), 412);
    assert_eq!(gb.max_bodies_per_pair(), 2);

    // 1. Positive Microsoft `;` routing & FirstKeyBodies inclusion (`b;` -> ㄅㄧㄥ; single-key & trailing `b` include ㄅㄧㄥ).
    let lex_text = "\
ㄋㄧˇ 你 -1.0
ㄅㄚ 八 -1.2
ㄅㄧㄥ 冰 -1.0
ㄋㄧˇ-ㄅㄧㄥ 你冰 -1.0
";
    let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);

    // Idle `;` -> commits full-width `；`.
    let idle_semi = e.key(plain(';')).unwrap();
    assert!(idle_semi.handled && idle_semi.commit == "；" && idle_semi.preedit.is_empty());

    // Odd-key `b` followed by `;` -> decodes `ㄅㄧㄥ` ("冰").
    let single_b = e.key(plain('b')).unwrap();
    assert!(
        single_b.candidates.iter().any(|c| c == "冰"),
        "single-key 'b' must include ㄅㄧㄥ ('冰') from FirstKeyBodies: {:?}",
        single_b.candidates
    );
    let b_semi = e.key(plain(';')).unwrap();
    assert!(b_semi.handled && b_semi.commit.is_empty());
    assert_eq!(b_semi.preedit, "冰");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "冰");

    // Trailing-key `b` after `ni` -> suggests "你冰" (`FirstKeyBodies` includes `;`).
    let nib = typ(&mut e, "nib");
    assert_eq!(nib.preedit, "你b");
    assert!(
        nib.candidates.iter().any(|c| c == "你冰"),
        "trailing 'b' after 'ni' must surface ㄅㄧㄥ completion '你冰': {:?}",
        nib.candidates
    );
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // 2. Negative `;` routing in Microsoft:
    // (a) `f;` is not a valid syllable -> commits `f` + `；`, never enters raw_buf.
    let _ = e.key(plain('f')).unwrap();
    let f_semi = e.key(plain(';')).unwrap();
    assert!(f_semi.handled && f_semi.commit == "f；" && f_semi.preedit.is_empty());

    // (b) Even position `ni;` -> commits `你；`, never enters raw_buf.
    let _ = typ(&mut e, "ni");
    let ni_semi = e.key(plain(';')).unwrap();
    assert!(ni_semi.handled && ni_semi.commit == "你；" && ni_semi.preedit.is_empty());

    // (c) Shift+; on odd `b` -> punctuation (`：`), never enters raw_buf.
    let _ = e.key(plain('b')).unwrap();
    let sh_semi = e.key(shift(';')).unwrap();
    assert!(sh_semi.handled && sh_semi.commit == "b：" && sh_semi.preedit.is_empty());

    // (d) Ctrl+; on odd `b`: under scheme 0 passes through without altering raw_buf; under scheme 1 commits `b；`.
    let _ = e.key(plain('b')).unwrap();
    let ctrl_semi_0 = e.key(Key::ch(';', MOD_CONTROL)).unwrap();
    assert!(!ctrl_semi_0.handled && ctrl_semi_0.preedit == "b");
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    e.set_key_scheme(1).unwrap();
    let _ = e.key(plain('b')).unwrap();
    let ctrl_semi_1 = e.key(Key::ch(';', MOD_CONTROL)).unwrap();
    assert!(ctrl_semi_1.handled && ctrl_semi_1.commit == "b；" && ctrl_semi_1.preedit.is_empty());
    e.set_key_scheme(0).unwrap();

    // 3. Negative `;` routing in GB/T 34947-2017 (`scheme_id = 1`): `b;` commits `b；` (no `;` in GB/T).
    e.set_shuangpin_scheme(SCHEME_ID_GB).unwrap();
    let _ = e.key(plain('b')).unwrap();
    let gb_b_semi = e.key(plain(';')).unwrap();
    assert!(gb_b_semi.handled && gb_b_semi.commit == "b；" && gb_b_semi.preedit.is_empty());
    let gb_bj = typ(&mut e, "bj");
    assert_eq!(gb_bj.preedit, "冰");
}

#[test]
fn four_format_import_exact_equivalence() {
    use core::flypy::ShuangpinScheme;

    let ms = ShuangpinScheme::builtin_microsoft();
    let gb = ShuangpinScheme::builtin_gb();

    // --- (a) vChewing Dualpin Config JSON ---
    // Microsoft Double Pinyin as single-line minified vChewing JSON (using fixedKey object + aliases + optional display fields).
    let vchewing_ms = concat!(
        r#"{"$schema":"https://example.invalid/vChewing_dualpin_Schema.schema.json","rawID":"ms_sp","rawTitle":"Microsoft Double Pinyin","#,
        r#""localizedTitle":{"zh-Hant":"微軟雙拼","en":"Microsoft"},"keyInterception":{"semicolon":true},"autochopPolicy":"default","acknowledgedUnreachable":[],"#,
        r#""initials":{"zh":"v","ch":"i","sh":"u","b":"b","p":"p","m":"m","f":"f","d":"d","t":"t","n":"n","l":"l","g":"g","k":"k","h":"h","j":"j","q":"q","x":"x","r":"r","z":"z","c":"c","s":"s","y":"y","w":"w"},"#,
        r#""finals":{"a":"a","o":"o","uo":"o","e":"e","i":"i","u":"u","iu":"q","ia":"w","ua":"w","er":"r","uan":"r","ue":"t","uai":"y","v":"y","un":"p","ong":"s","iong":"s","iang":"d","uang":"d","en":"f","eng":"g","ang":"h","an":"j","ao":"k","ai":"l","ing":";","ei":"z","ie":"x","iao":"c","ui":"v","ve":"v","ou":"b","in":"n","ian":"m"},"#,
        r#""nullOnset":{"fixedKey":"o"},"#,
        r#""aliases":{"nt":"nve","lt":"lve","jv":"jue","qv":"que","xv":"xue","yv":"yue","jy":"ju","qy":"qu","xy":"xu","yy":"yu"}}"#
    );
    let parsed_vc_ms = ShuangpinScheme::from_bytes(vchewing_ms.as_bytes()).expect("vChewing MS JSON");
    assert!(parsed_vc_ms.equivalent_to(&ms), "vChewing MS must match built-in MS bit-for-bit");

    // GB/T 34947-2017 as vChewing JSON (string fixedKey `"a"`).
    let vchewing_gb = concat!(
        r#"{"rawID":"gb_sp","rawTitle":"GB/T 34947-2017","#,
        r#""initials":{"zh":"v","ch":"i","sh":"u"},"#,
        r#""finals":{"ia":"q","ua":"q","uan":"w","en":"r","ie":"t","iu":"y","uai":"y","ou":"p","ong":"s","iong":"s","ian":"d","an":"f","ang":"g","eng":"h","ing":"j","ai":"k","er":"l","in":"l","un":"z","ue":"x","ve":"x","ao":"c","ui":"v","v":"v","ei":"b","iang":"n","uang":"n","iao":"m","uo":"o"},"#,
        r#""nullOnset":"a"}"#
    );
    let parsed_vc_gb = ShuangpinScheme::from_bytes(vchewing_gb.as_bytes()).expect("vChewing GB JSON");
    assert!(parsed_vc_gb.equivalent_to(&gb), "vChewing GB must match built-in GB bit-for-bit");

    // vChewing `finalInitial`, `finalInitialOrVerbatimDigraph`, `overrides`, and `aliases` (Pinyin Jiajia style).
    let vchewing_fi = concat!(
        r#"{"rawID":"fi_test","rawTitle":"FinalInitial","#,
        r#""initials":{"zh":"v","ch":"u","sh":"i"},"#,
        r#""finals":{"er":"q","ing":"q","ei":"w","en":"r","eng":"t","ong":"y","iong":"y","ou":"p","uo":"o","ai":"s","ao":"d","an":"f","ang":"g","iang":"h","uang":"h","ian":"j","iao":"k","in":"l","un":"z","ue":"x","ve":"x","uan":"c","ui":"v","v":"v","ia":"b","ua":"b","iu":"n","ie":"m"},"#,
        r#""nullOnset":"finalInitial","overrides":{"dei":"dw"},"aliases":{"ae":"ai"}}"#
    );
    let parsed_fi = ShuangpinScheme::from_bytes(vchewing_fi.as_bytes()).expect("vChewing finalInitial");
    assert_eq!(parsed_fi.parse_syllable('a', 's'), Some(["ㄞ"].as_slice())); // a + final(ai)=s
    assert_eq!(parsed_fi.parse_syllable('a', 'e'), Some(["ㄞ"].as_slice())); // alias
    assert_eq!(parsed_fi.parse_syllable('d', 'w'), Some(["ㄉㄟ"].as_slice())); // override

    let vchewing_vd = vchewing_fi.replace("\"finalInitial\"", "\"finalInitialOrVerbatimDigraph\"");
    let parsed_vd = ShuangpinScheme::from_bytes(vchewing_vd.as_bytes()).expect("vChewing verbatim digraph");
    assert_eq!(parsed_vd.parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(parsed_vd.parse_syllable('a', 'i'), Some(["ㄞ"].as_slice())); // verbatim digraph
    assert_eq!(parsed_vd.parse_syllable('a', 'g'), Some(["ㄤ"].as_slice())); // 3-char first + final(ang)=g

    // --- (b) Shanjie Native JSON (`shanjie.shuangpin.v1`) ---
    let native_ms = serialize_shanjie_json(&ms);
    assert!(!native_ms.contains('\n'), "minified single-line JSON");
    assert!(native_ms.len() > 2048, "minified JSON exceeds 512 B line cap and must still pass");
    let parsed_nat_ms = ShuangpinScheme::from_bytes(native_ms.as_bytes()).expect("native MS JSON");
    assert!(parsed_nat_ms.equivalent_to(&ms));

    let native_gb = serialize_shanjie_json(&gb);
    let parsed_nat_gb = ShuangpinScheme::from_bytes(native_gb.as_bytes()).expect("native GB JSON");
    assert!(parsed_nat_gb.equivalent_to(&gb));

    // Full 702-pair `MAX_PAIRS` boundary (`26 * 27 = 702`) in minified single-line JSON!
    let mut full702 = String::from(r#"{"format":"shanjie.shuangpin.v1","initials":{"b":"ㄅ"},"zero_starts":["a"],"pairs":{"#);
    let mut first = true;
    for k1 in 'a'..='z' {
        for k2 in ('a'..='z').chain(std::iter::once(';')) {
            if !first {
                full702.push(',');
            }
            first = false;
            full702.push_str(&format!("\"{k1}{k2}\":[\"ㄅㄚ\"]"));
        }
    }
    full702.push_str("}}");
    let parsed_702 = ShuangpinScheme::from_bytes(full702.as_bytes()).expect("702-pair MAX_PAIRS boundary must pass");
    assert_eq!(parsed_702.pair_count(), 702);

    // --- (c) Fcitx5 `libime` INI ---
    // GB/T 34947-2017 INI with uppercase RHS keys and `[音节]`.
    let ini_gb = "\
# GB/T 34947-2017
[方案]
方案名称=国标双拼
[零声母标识]
=a
[声母]
zh=V
ch=I
sh=U
[韵母]
ia=Q
ua=q
uan=W
en=r
ie=t
iu=y
uai=Y
ou=p
ong=s
iong=S
ian=d
an=f
ang=g
eng=h
ing=j
ai=k
in=l
un=z
ue=x
ve=X
ao=c
ui=v
v=V
ei=b
iang=n
uang=N
iao=m
uo=o
[音节]
er=AL
";
    let parsed_ini_gb = ShuangpinScheme::from_bytes(ini_gb.as_bytes()).expect("Fcitx5 INI GB");
    assert!(parsed_ini_gb.equivalent_to(&gb), "INI GB must match built-in GB bit-for-bit");

    // Microsoft Double Pinyin INI (`=o`, `;`, `[音节]` with compat aliases).
    let ini_ms = "\
[方案]
方案名称=微软双拼
[零声母标识]
=o
[声母]
zh=V
ch=I
sh=U
[韵母]
iu=Q
ia=W
ua=w
uan=R
ue=t
uai=Y
v=y
un=P
ong=s
iong=S
iang=d
uang=D
en=f
eng=g
ang=h
an=j
ao=k
ai=l
ing=;
ei=z
ie=x
iao=c
ui=v
ve=V
ou=b
in=n
ian=m
uo=o
[音节]
er=OR
nve=nv,nt
lve=lv,lt
jue=jt,jv
que=qt,qv
xue=xt,xv
yue=yt,yv
ju=ju,jy
qu=qu,qy
xu=xu,xy
yu=yu,yy
";
    let parsed_ini_ms = ShuangpinScheme::from_bytes(ini_ms.as_bytes()).expect("Fcitx5 INI MS");
    assert!(parsed_ini_ms.equivalent_to(&ms), "INI MS must match built-in MS bit-for-bit");

    // Case-sensitive `=O*`, `=OO`, `=O` vs `=o` tested against the exact same finals table.
    let ini_base = "[零声母标识]\n={MODE}\n[声母]\nzh=v\nch=i\nsh=u\n[韵母]\nai=l\nang=h\neng=g\ner=r\n";
    let s_ostar = ShuangpinScheme::from_bytes(ini_base.replace("{MODE}", "O*").as_bytes()).unwrap();
    let s_oo = ShuangpinScheme::from_bytes(ini_base.replace("{MODE}", "OO").as_bytes()).unwrap();
    let s_cap_o = ShuangpinScheme::from_bytes(ini_base.replace("{MODE}", "O").as_bytes()).unwrap();
    let s_low_o = ShuangpinScheme::from_bytes(ini_base.replace("{MODE}", "o").as_bytes()).unwrap();

    // `=OO`: direct only (1-char doubled, 2-char verbatim, 3-char first + final_key; no `o` prefix).
    assert_eq!(s_oo.parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s_oo.parse_syllable('a', 'i'), Some(["ㄞ"].as_slice()));
    assert_eq!(s_oo.parse_syllable('a', 'l'), None);
    assert_eq!(s_oo.parse_syllable('a', 'h'), Some(["ㄤ"].as_slice()));
    assert_eq!(s_oo.parse_syllable('e', 'g'), Some(["ㄥ"].as_slice()));
    assert_eq!(s_oo.parse_syllable('e', 'r'), Some(["ㄦ"].as_slice()));
    assert_eq!(s_oo.parse_syllable('o', 'a'), None);
    assert_eq!(s_oo.parse_syllable('o', 'l'), None);

    // `=O`: fixed `'o'` prefix only (same pairs as `=o`).
    assert_eq!(s_cap_o.parse_syllable('o', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s_cap_o.parse_syllable('o', 'l'), Some(["ㄞ"].as_slice()));
    assert_eq!(s_cap_o.parse_syllable('o', 'h'), Some(["ㄤ"].as_slice()));
    assert_eq!(s_cap_o.parse_syllable('o', 'g'), Some(["ㄥ"].as_slice()));
    assert_eq!(s_cap_o.parse_syllable('o', 'r'), Some(["ㄦ"].as_slice()));
    assert_eq!(s_cap_o.parse_syllable('a', 'a'), None);
    assert_eq!(s_cap_o.parse_syllable('a', 'i'), None);
    assert_eq!(s_cap_o.parse_syllable('a', 'h'), None);

    // `=O*`: both fixed `'o'` prefix AND direct input.
    assert_eq!(s_ostar.parse_syllable('o', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('o', 'l'), Some(["ㄞ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('a', 'i'), Some(["ㄞ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('o', 'h'), Some(["ㄤ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('a', 'h'), Some(["ㄤ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('o', 'g'), Some(["ㄥ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('e', 'g'), Some(["ㄥ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('o', 'r'), Some(["ㄦ"].as_slice()));
    assert_eq!(s_ostar.parse_syllable('e', 'r'), Some(["ㄦ"].as_slice()));

    // `=o`: fixed `'o'` prefix.
    assert_eq!(s_low_o.parse_syllable('o', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s_low_o.parse_syllable('o', 'l'), Some(["ㄞ"].as_slice()));
    assert_eq!(s_low_o.parse_syllable('o', 'h'), Some(["ㄤ"].as_slice()));
    assert_eq!(s_low_o.parse_syllable('o', 'g'), Some(["ㄥ"].as_slice()));
    assert_eq!(s_low_o.parse_syllable('o', 'r'), Some(["ㄦ"].as_slice()));
    assert_eq!(s_low_o.parse_syllable('a', 'a'), None);

    // `[音节]` keeps normal initial+final pairs alongside added syllable pairs.
    let ini_keep_normal = "[零声母标识]\n=o\n[声母]\nzh=v\n[韵母]\ni=i\n[音节]\nni=nz\n";
    let s_keep = ShuangpinScheme::from_bytes(ini_keep_normal.as_bytes()).unwrap();
    assert_eq!(s_keep.parse_syllable('n', 'i'), Some(["ㄋㄧ"].as_slice()));
    assert_eq!(s_keep.parse_syllable('n', 'z'), Some(["ㄋㄧ"].as_slice()));

    // --- (d) Rime `double_pinyin_*.schema.yaml` ---
    let rime_ms = "\
---
schema:
  schema_id: double_pinyin_mspy
  name: Microsoft Double Pinyin
  description: |
    Block scalar text that mentions speller: and &anchor safely.
    speller:
      __include: fake_inside_block

punctuator:
  import_preset: default
  half_shape:
    '*': '＊'
    '!': '！'

speller:
  alphabet: zyxwvutsrqponmlkjihgfedcba;
  delimiter: \" '\"
  algebra:
    - 'erase/^xx$/'
    - \"derive/^([jqxy])u$/$1v/\"
    - xform/^([aoe].*)$/O$1/
    - xform/iu$/Q/
    - xform/[iu]a$/W/
    - xform/er$|[uv]an$/R/
    - xform/[uv]e$/T/
    - xform/v$|uai$/Y/
    - xform/^sh/U/
    - xform/^ch/I/
    - xform/^zh/V/
    - xform/uo$/O/
    - xform/[uv]n$/P/
    - xform/i?ong$/S/
    - xform/[iu]ang$/D/
    - xform/(.)en$/$1F/
    - xform/(.)eng$/$1G/
    - xform/(.)ang$/$1H/
    - xform/ian$/M/
    - xform/(.)an$/$1J/
    - xform/iao$/C/
    - xform/(.)ao$/$1K/
    - xform/(.)ai$/$1L/
    - xform/(.)ei$/$1Z/
    - xform/ie$/X/
    - xform/ui$/V/
    - derive/T$/V/
    - xform/(.)ou$/$1B/
    - xform/in$/N/
    - 'xform/ing$/;/'
    - abbrev/^([a-z]).+$/$1/
    - xlit/QWRTYUIOPSDFGHJKLZXCVBNM/qwrtyuiopsdfghjklzxcvbnm/
";
    let parsed_rime_ms = ShuangpinScheme::from_bytes(rime_ms.as_bytes()).expect("Rime MSPY YAML");
    assert!(parsed_rime_ms.equivalent_to(&ms), "Rime MSPY must match built-in MS bit-for-bit");

    let rime_gb = "\
schema:
  schema_id: double_pinyin_gb
  name: GB/T 34947-2017
speller:
  algebra:
    - xform/^([aoe].*)$/A$1/
    - xform/[iu]ang$/N/
    - xform/iao$/M/
    - xform/ian$/D/
    - xform/[iu]a$/Q/
    - xform/[uv]an$/W/
    - xform/(.)en$/$1R/
    - xform/ie$/T/
    - xform/iu$|uai$/Y/
    - xform/(.)ou$/$1P/
    - xform/^sh/U/
    - xform/^ch/I/
    - xform/^zh/V/
    - xform/uo$/O/
    - xform/i?ong$/S/
    - xform/(.)an$/$1F/
    - xform/(.)ang$/$1G/
    - xform/(.)eng$/$1H/
    - xform/ing$/J/
    - xform/(.)ai$/$1K/
    - xform/er$|in$/L/
    - xform/[uv]n$/Z/
    - xform/[uv]e$/X/
    - xform/(.)ao$/$1C/
    - xform/ui$|v$/V/
    - xform/(.)ei$/$1B/
    - xlit/QWRTYUIOPSDFGHJKLZXCVBNMA/qwrtyuiopsdfghjklzxcvbnma/
";
    let parsed_rime_gb = ShuangpinScheme::from_bytes(rime_gb.as_bytes()).expect("Rime GB YAML");
    assert!(parsed_rime_gb.equivalent_to(&gb), "Rime GB must match built-in GB bit-for-bit");
}

#[test]
fn security_common_hygiene_and_exclusive_autodetect() {
    use core::flypy::{ShuangpinScheme, SCHEME_MAX_BYTES, SCHEME_MAX_LINES, SCHEME_MAX_LINE_BYTES};

    let base_json = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"]}}"#;

    // 1. Pre-BOM 64 KiB boundary.
    assert!(ShuangpinScheme::from_bytes(b"").is_err());
    let pad_65536 = format!("{}{}", " ".repeat(SCHEME_MAX_BYTES - base_json.len()), base_json);
    assert_eq!(pad_65536.len(), SCHEME_MAX_BYTES);
    assert!(ShuangpinScheme::from_bytes(pad_65536.as_bytes()).is_ok());

    let pad_65537 = format!(" {pad_65536}");
    assert_eq!(pad_65537.len(), SCHEME_MAX_BYTES + 1);
    assert!(ShuangpinScheme::from_bytes(pad_65537.as_bytes()).is_err());

    // 3B BOM + 65533B = 65536B (pass), 3B BOM + 65534B = 65537B (fail pre-BOM!).
    let mut bom_ok = vec![0xEF, 0xBB, 0xBF];
    bom_ok.extend(std::iter::repeat_n(b' ', SCHEME_MAX_BYTES - 3 - base_json.len()));
    bom_ok.extend_from_slice(base_json.as_bytes());
    assert_eq!(bom_ok.len(), SCHEME_MAX_BYTES);
    assert!(ShuangpinScheme::from_bytes(&bom_ok).is_ok());

    let mut bom_too_big = vec![0xEF, 0xBB, 0xBF];
    bom_too_big.extend(std::iter::repeat_n(b' ', SCHEME_MAX_BYTES - 2 - base_json.len()));
    bom_too_big.extend_from_slice(base_json.as_bytes());
    assert_eq!(bom_too_big.len(), SCHEME_MAX_BYTES + 1);
    assert!(ShuangpinScheme::from_bytes(&bom_too_big).is_err());

    // 2. INI & YAML line length (512 pass / 513 fail) and line count (2048 pass / 2049 fail).
    let ini_core = "[零声母标识]\n=o\n[声母]\nzh=v\n";
    let line_512 = format!("#{}\n{ini_core}", "a".repeat(SCHEME_MAX_LINE_BYTES - 1));
    assert!(ShuangpinScheme::from_bytes(line_512.as_bytes()).is_ok());
    let line_513 = format!("#{}\n{ini_core}", "a".repeat(SCHEME_MAX_LINE_BYTES));
    assert!(ShuangpinScheme::from_bytes(line_513.as_bytes()).is_err());

    let ini_2048 = format!("{}{ini_core}", "#\n".repeat(SCHEME_MAX_LINES - 4));
    assert_eq!(ini_2048.lines().count(), SCHEME_MAX_LINES);
    assert!(ShuangpinScheme::from_bytes(ini_2048.as_bytes()).is_ok());
    let ini_2049 = format!("#\n{ini_2048}");
    assert_eq!(ini_2049.lines().count(), SCHEME_MAX_LINES + 1);
    assert!(ShuangpinScheme::from_bytes(ini_2049.as_bytes()).is_err());

    let rime_core = "speller:\n  algebra:\n    - xform/^zh/v/\n";
    let yaml_512 = format!("#{}\n{rime_core}", "a".repeat(SCHEME_MAX_LINE_BYTES - 1));
    assert!(ShuangpinScheme::from_bytes(yaml_512.as_bytes()).is_ok());
    let yaml_513 = format!("#{}\n{rime_core}", "a".repeat(SCHEME_MAX_LINE_BYTES));
    assert!(ShuangpinScheme::from_bytes(yaml_513.as_bytes()).is_err());
    let yaml_2049 = format!("{}{rime_core}", "#\n".repeat(SCHEME_MAX_LINES));
    assert!(ShuangpinScheme::from_bytes(yaml_2049.as_bytes()).is_err());

    // 3. Disallowed raw scalars (NUL, lone CR, ASCII ctrl, C1 U+0085, U+061C, U+180E, U+2028/U+2029, bidi, ZWSP, non-leading BOM).
    let bad_chars: &[char] = &[
        '\0', '\r', '\x01', '\x1B', '\x7F', '\u{0085}', '\u{009F}', '\u{061C}', '\u{180E}', '\u{200B}', '\u{200F}',
        '\u{2028}', '\u{2029}', '\u{202A}', '\u{202E}', '\u{2060}', '\u{2066}', '\u{2069}', '\u{FEFF}',
    ];
    for &c in bad_chars {
        let mut s = format!("# {c}x\n{ini_core}");
        assert!(ShuangpinScheme::from_bytes(s.as_bytes()).is_err(), "scalar U+{:04X} must be rejected", c as u32);
        s = format!("{{\"format\":\"shanjie.shuangpin.v1\",\"initials\":{{\"n\":\"ㄋ\"}},\"zero_starts\":[\"o\"],\"pairs\":{{\"ni\":[\"ㄋㄧ\"]}}}} {c}x");
        assert!(ShuangpinScheme::from_bytes(s.as_bytes()).is_err(), "trailing scalar U+{:04X} must be rejected", c as u32);
    }

    // 4. Exclusive auto-detect: invalid JSON containing valid Rime YAML never falls back to YAML.
    let fake_json_yaml = "{\n  bad json\nspeller:\n  algebra:\n    - xform/^zh/v/\n";
    assert!(ShuangpinScheme::from_bytes(fake_json_yaml.as_bytes()).is_err());
}

#[test]
fn security_json_matrix() {
    use core::flypy::ShuangpinScheme;

    let vc_with_extra = |extra: &str| {
        format!(
            r#"{{"rawID":"t","rawTitle":"T","initials":{{"zh":"v"}},"finals":{{"a":"a"}},"nullOnset":"o","keyInterception":{extra}}}"#
        )
    };

    // Depth 8 pass / depth 9 fail (root `{` = 1, `[`×7 = depths 2..8 pass; `[`×8 = depths 2..9 fail).
    assert!(ShuangpinScheme::from_bytes(vc_with_extra("[[[[[[[]]]]]]]").as_bytes()).is_ok());
    assert!(ShuangpinScheme::from_bytes(vc_with_extra("[[[[[[[[]]]]]]]]").as_bytes()).is_err());

    // Keys > 1024 fail.
    let mut keys_1025 = String::from("{");
    for i in 0..1025 {
        if i > 0 {
            keys_1025.push(',');
        }
        keys_1025.push_str(&format!("\"k{i}\":1"));
    }
    keys_1025.push('}');
    assert!(ShuangpinScheme::from_bytes(vc_with_extra(&keys_1025).as_bytes()).is_err());

    // Tokens > 8192 fail (array of 256 arrays of 32 ints = > 8192 tokens, well under 64 KiB).
    let inner_arr = format!("[{}]", vec!["0"; 40].join(","));
    let big_toks = format!("[{}]", vec![inner_arr.as_str(); 220].join(","));
    assert!(big_toks.len() < 60_000);
    assert!(ShuangpinScheme::from_bytes(vc_with_extra(&big_toks).as_bytes()).is_err());

    // Number > 64 B, leading zero, +1, NaN, Infinity, trailing comma, comment, trailing garbage.
    let num_65 = "1".repeat(65);
    for bad_extra in [
        num_65.as_str(),
        "01",
        "+1",
        "NaN",
        "Infinity",
        "[1,]",
        "{\"a\":1,}",
        "1 /* comment */",
        "1 // comment\n",
    ] {
        assert!(
            ShuangpinScheme::from_bytes(vc_with_extra(bad_extra).as_bytes()).is_err(),
            "malformed JSON value `{bad_extra}` must be rejected"
        );
    }
    let trailing_garbage = format!("{} trailing", vc_with_extra("1"));
    assert!(ShuangpinScheme::from_bytes(trailing_garbage.as_bytes()).is_err());

    // Escaped disallowed scalars inside JSON strings (including inside discarded `rawTitle`!).
    for esc in ["\\u0000", "\\u001B", "\\u0085", "\\u061C", "\\u200B", "\\u2028", "\\u202E", "\\uFEFF"] {
        let s = format!(
            r#"{{"rawID":"t","rawTitle":"bad{esc}title","initials":{{"zh":"v"}},"finals":{{"a":"a"}},"nullOnset":"o"}}"#
        );
        assert!(
            ShuangpinScheme::from_bytes(s.as_bytes()).is_err(),
            "escaped `{esc}` in rawTitle must be rejected"
        );
    }

    // Post-unescape duplicate key `{"a":...,"\u0061":...}` and case-folded `"A"` + `"a"` collision.
    let dup_unesc = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ","\u006e":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"]}}"#;
    assert!(ShuangpinScheme::from_bytes(dup_unesc.as_bytes()).is_err());
    let dup_case = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ","N":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"]}}"#;
    assert!(ShuangpinScheme::from_bytes(dup_case.as_bytes()).is_err());

    // Lone high and lone low UTF-16 surrogates.
    assert!(ShuangpinScheme::from_bytes(vc_with_extra(r#""\uD800""#).as_bytes()).is_err());
    assert!(ShuangpinScheme::from_bytes(vc_with_extra(r#""\uDC00""#).as_bytes()).is_err());
    // Valid surrogate pair (U+1F600) passes hygiene!
    assert!(ShuangpinScheme::from_bytes(vc_with_extra(r#""\uD83D\uDE00""#).as_bytes()).is_ok());

    // Mixed `format` + vChewing keys rejected.
    let mixed = r#"{"format":"shanjie.shuangpin.v1","rawID":"x","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"]}}"#;
    assert!(ShuangpinScheme::from_bytes(mixed.as_bytes()).is_err());

    // I ∩ Z != empty rejected.
    let overlap_iz = r#"{"format":"shanjie.shuangpin.v1","initials":{"o":"ㄋ"},"zero_starts":["o"],"pairs":{"oi":["ㄋㄧ"]}}"#;
    assert!(ShuangpinScheme::from_bytes(overlap_iz.as_bytes()).is_err());

    // > 2 bodies per pair rejected.
    let three_bodies = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ","ㄋㄚ","ㄋㄜ"]}}"#;
    assert!(ShuangpinScheme::from_bytes(three_bodies.as_bytes()).is_err());
}

#[test]
fn security_ini_matrix() {
    use core::flypy::ShuangpinScheme;

    // `=O` vs `=OO` vs `=o` distinction; uppercase non-O fixed key `=A` rejected.
    let ini_cap_o = "[零声母标识]\n=O\n[声母]\nzh=v\n[韵母]\na=a\n";
    let ini_double_o = "[零声母标识]\n=OO\n[声母]\nzh=v\n[韵母]\na=a\n";
    let ini_low_o = "[零声母标识]\n=o\n[声母]\nzh=v\n[韵母]\na=a\n";
    let s1 = ShuangpinScheme::from_bytes(ini_cap_o.as_bytes()).unwrap();
    let s2 = ShuangpinScheme::from_bytes(ini_double_o.as_bytes()).unwrap();
    let s3 = ShuangpinScheme::from_bytes(ini_low_o.as_bytes()).unwrap();
    assert_eq!(s1.parse_syllable('o', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s1.parse_syllable('a', 'a'), None);
    assert_eq!(s2.parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s2.parse_syllable('o', 'a'), None);
    assert_eq!(s3.parse_syllable('o', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(s3.parse_syllable('a', 'a'), None);

    // #4: vChewing alias colliding with a different syllable rejected, same-syllable dedup accepted.
    let vc_alias_collide = concat!(
        r#"{"rawID":"ms_sp","rawTitle":"MS","#,
        r#""initials":{"zh":"v"},"finals":{"i":"i","ve":"v"},"nullOnset":"o","#,
        r#""aliases":{"ni":"lve"}}"#
    );
    assert!(ShuangpinScheme::from_bytes(vc_alias_collide.as_bytes()).is_err());
    let vc_alias_same = concat!(
        r#"{"rawID":"ms_sp","rawTitle":"MS","#,
        r#""initials":{"zh":"v"},"finals":{"i":"i","ve":"v"},"nullOnset":"o","#,
        r#""aliases":{"ni":"ni","lt":"lve"}}"#
    );
    let parsed_vc_same = ShuangpinScheme::from_bytes(vc_alias_same.as_bytes()).unwrap();
    assert_eq!(parsed_vc_same.parse_syllable('n', 'i'), Some(["ㄋㄧ"].as_slice()));
    assert_eq!(parsed_vc_same.parse_syllable('l', 't'), Some(["ㄌㄩㄝ"].as_slice()));

    // #11: 2,048-line INI passes with no trailing newline, LF, or CRLF; 2,049 lines rejected.
    let mut lines_2048 = String::from("[零声母标识]\n=o\n[声母]\nzh=v\n[韵母]\na=a\n");
    for _ in 6..2048 {
        lines_2048.push_str("# pad\n");
    }
    let no_eof_nl = lines_2048.trim_end_matches('\n');
    let with_lf = format!("{no_eof_nl}\n");
    let with_crlf = with_lf.replace('\n', "\r\n");
    let s_no_nl = ShuangpinScheme::from_bytes(no_eof_nl.as_bytes()).expect("2048 lines without trailing newline");
    let s_lf = ShuangpinScheme::from_bytes(with_lf.as_bytes()).expect("2048 lines with trailing LF");
    let s_crlf = ShuangpinScheme::from_bytes(with_crlf.as_bytes()).expect("2048 lines with trailing CRLF");
    assert!(s_no_nl.equivalent_to(&s_lf));
    assert!(s_no_nl.equivalent_to(&s_crlf));
    let lines_2049 = format!("{with_lf}# line 2049\n");
    assert!(ShuangpinScheme::from_bytes(lines_2049.as_bytes()).is_err());

    let bad_inis = [
        "[零声母标识]\n=A\n[声母]\nzh=v\n",                       // uppercase non-O fixed carrier
        "garbage=1\n[零声母标识]\n=o\n[声母]\nzh=v\n",             // line before section
        "[未知区段]\na=b\n",                                      // unknown section
        "[声母]\nzh=v\n[声母]\nch=i\n",                           // duplicate section
        "[声母]\nzh=v\nZH=v\n",                                   // duplicate LHS key
        "[声母]\nzhv\n",                                          // missing '='
        "[零声母标识]\n=o\n=a\n[声母]\nzh=v\n",                    // double directive in [零声母标识]
        "[零声母标识]\nx=o\n[声母]\nzh=v\n",                       // non-empty LHS in [零声母标识]
        "[零声母标识]\n=b\n[声母]\nb=b\n",                         // I ∩ Z != empty
        "[零声母标识]\n=o\n[声母]\nzh=v\n[韵母]\na=a\ni=i\ne=e\n[音节]\ne=oa\n", // >2 bodies on `oa` (`ㄚ`,`ㄜ`,`ㄝ`)
    ];
    for bad in bad_inis {
        assert!(ShuangpinScheme::from_bytes(bad.as_bytes()).is_err(), "INI must reject:\n{bad}");
    }
}

#[test]
fn security_rime_yaml_and_pikevm_matrix() {
    use core::flypy::ShuangpinScheme;

    // 1. Expansion bombs hitting MAX_SYL_BYTES = 16.
    let bomb1 = "\
speller:
  algebra:
    - xform/a/aaaaaaaaaa/
    - xform/a/aaaaaaaaaa/
    - xform/a/aaaaaaaaaa/
    - xform/a/aaaaaaaaaa/
    - xform/a/aaaaaaaaaa/
    - xform/a/aaaaaaaaaa/
";
    assert!(ShuangpinScheme::from_bytes(bomb1.as_bytes()).is_err());

    let bomb2 = "\
speller:
  algebra:
    - xform/(a)/$1$1$1$1$1$1$1$1/
    - xform/(a)/$1$1$1$1$1$1$1$1/
";
    assert!(ShuangpinScheme::from_bytes(bomb2.as_bytes()).is_err());

    // 2. Adversarial ReDoS patterns (`a?`×30 + `q$` and `(a|a)*q$`) succeed cleanly with valid pairs in < 50 ms under PikeVM.
    let redos_yaml = format!(
        "speller:\n  algebra:\n    - xform/{}q$/z/\n    - xform/(a|a)*q$/z/\n    - xform/^zh/v/\n    - xform/^([bpmfdtnlgkhjqxrzcsywv])ao$/$1k/\n",
        "a?".repeat(30)
    );
    let t0 = std::time::Instant::now();
    let redos_scheme = ShuangpinScheme::from_bytes(redos_yaml.as_bytes()).expect("non-conflicting ReDoS test rules must import cleanly");
    let dt = t0.elapsed();
    assert_eq!(redos_scheme.parse_syllable('v', 'k'), Some(["ㄓㄠ"].as_slice()));
    // Single-string PikeVM ReDoS < 5 ms is enforced in core/src/flypy/mod.rs; full 413-syllable YAML parse stays < 50 ms (release).
    let redos_limit_ms: u128 = if cfg!(debug_assertions) { 500 } else { 50 };
    assert!(dt.as_millis() < redos_limit_ms, "PikeVM ReDoS full-table YAML took {dt:?}, must be < {redos_limit_ms} ms");

    // 3. Empty match, out-of-bounds $9 / $0, xlit Unicode length mismatch, >128 rules, >500,000 steps.
    let bad_rules: &[&str] = &[
        "speller:\n  algebra:\n    - xform/a?/x/\n",
        "speller:\n  algebra:\n    - xform//x/\n",
        "speller:\n  algebra:\n    - xform/(a)/$9/\n",
        "speller:\n  algebra:\n    - xform/(a)/$0/\n",
        "speller:\n  algebra:\n    - xlit/ab/一/\n",
        "speller:\n  algebra:\n    - xlit/aa/bc/\n",
        "speller:\n  algebra:\n    - xform/(a)\\1/x/\n",     // pattern backreference
        "speller:\n  algebra:\n    - xform/(?=a)a/x/\n",     // lookahead
        "speller:\n  algebra:\n    - xform/a{1,2}/x/\n",     // bounded quantifier
        "speller:\n  algebra:\n    - unknown/a/b/\n",        // unknown op
        "speller:\n  algebra:\n    - xform/a/b/extra\n",     // trailing garbage
    ];
    for bad in bad_rules {
        assert!(ShuangpinScheme::from_bytes(bad.as_bytes()).is_err(), "Rime must reject:\n{bad}");
    }

    // > 128 rules rejected.
    let mut rules_129 = String::from("speller:\n  algebra:\n");
    for _ in 0..129 {
        rules_129.push_str("    - erase/^xx$/\n");
    }
    assert!(ShuangpinScheme::from_bytes(rules_129.as_bytes()).is_err());

    // #15: > 500,000 NFA steps rejected strictly by step budget (non-matching high-cost rules; lower-rule control passes).
    let wide_pat = format!("{}Q", "a?".repeat(30)); // 61 bytes; 'Q' never matches lowercase pinyin
    let mut heavy_ok = String::from("speller:\n  algebra:\n    - xform/^a$/aa/\n");
    for _ in 0..2 {
        heavy_ok.push_str(&format!("    - xform/{wide_pat}/x/\n"));
    }
    let ok_scheme = ShuangpinScheme::from_bytes(heavy_ok.as_bytes()).expect("2 wide non-matching rules within step budget");
    assert_eq!(ok_scheme.parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));

    let mut heavy_steps = String::from("speller:\n  algebra:\n    - xform/^a$/aa/\n");
    for _ in 0..120 {
        heavy_steps.push_str(&format!("    - xform/{wide_pat}/x/\n"));
    }
    assert!(ShuangpinScheme::from_bytes(heavy_steps.as_bytes()).is_err());

    // #5, #6, #12: Rime quoted top-level `speller`, direct `speller/algebra` only, and explicit `erase` suppression.
    let quoted_speller = "\"speller\":\n  algebra:\n    - xform/^a$/aa/\n";
    assert_eq!(ShuangpinScheme::from_bytes(quoted_speller.as_bytes()).unwrap().parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));
    let single_quoted_speller = "'speller':\n  algebra:\n    - xform/^a$/aa/\n";
    assert_eq!(ShuangpinScheme::from_bytes(single_quoted_speller.as_bytes()).unwrap().parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));

    // Nested `speller -> other -> algebra` without direct `speller/algebra` must be rejected.
    let nested_only_algebra = "speller:\n  other:\n    algebra:\n      - xform/^a$/aa/\n";
    assert!(ShuangpinScheme::from_bytes(nested_only_algebra.as_bytes()).is_err());
    // Direct `speller/algebra` works even when `speller/other/algebra` is also present.
    let nested_plus_direct = "speller:\n  other:\n    algebra:\n      - xform/^a$/ab/\n  algebra:\n    - xform/^a$/aa/\n";
    let parsed_nested_plus = ShuangpinScheme::from_bytes(nested_plus_direct.as_bytes()).unwrap();
    assert_eq!(parsed_nested_plus.parse_syllable('a', 'a'), Some(["ㄚ"].as_slice()));
    assert_eq!(parsed_nested_plus.parse_syllable('a', 'b'), None);

    // Explicit `erase` must not be resurrected by `luan` -> `lvan` or `nue`/`lue` -> `nve`/`lve` fallbacks.
    let erase_lvan = "speller:\n  algebra:\n    - xform/^luan$/lw/\n    - erase/^lvan$/\n";
    let parsed_erase_lvan = ShuangpinScheme::from_bytes(erase_lvan.as_bytes()).unwrap();
    assert_eq!(parsed_erase_lvan.parse_syllable('l', 'w'), Some(["ㄌㄨㄢ"].as_slice()));
    let erase_nve_lve = "speller:\n  algebra:\n    - erase/^nve$/\n    - erase/^lve$/\n    - xform/ue$/t/\n";
    let parsed_erase_nl = ShuangpinScheme::from_bytes(erase_nve_lve.as_bytes()).unwrap();
    assert_eq!(parsed_erase_nl.parse_syllable('n', 't'), None);
    assert_eq!(parsed_erase_nl.parse_syllable('l', 't'), None);

    // 4. YAML structural attacks: &anchor, *alias, !tag, non-first `---`/`...`, Tab indent,
    //    `__include`/`__patch`/`import_preset` in `speller:`, double-quoted `\u202E`, conflicting `derive/^zh/z/`.
    let bad_yamls: &[&str] = &[
        "a: &anc x\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "a: *anc\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "a: !tag x\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "schema:\n  name: x\n---\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "schema:\n  name: x\n...\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "speller:\n\talgebra:\n    - xform/^zh/v/\n",
        "speller:\n  __include: double_pinyin:/speller\n  algebra:\n    - xform/^zh/v/\n",
        "speller:\n  __patch: other\n  algebra:\n    - xform/^zh/v/\n",
        "speller:\n  import_preset: default\n  algebra:\n    - xform/^zh/v/\n",
        "speller:\n  algebra:\n    - \"xform/a/\\u202Eb/\"\n",
        "--- &anc\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "--- !tag\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "--- \"\\u202E\"\nspeller:\n  algebra:\n    - xform/^zh/v/\n",
        "speller:\n  other:\n    - __include: other\n  algebra:\n    - xform/^zh/v/\n",
        "speller:\n  algebra:\n    - derive/^zh/z/\n    - xform/^sh/u/\n    - xform/^ch/i/\n    - xform/^zh/v/\n",
    ];
    for bad in bad_yamls {
        assert!(ShuangpinScheme::from_bytes(bad.as_bytes()).is_err(), "YAML must reject:\n{bad}");
    }

    // 5. Linear-time O(N) guard on 64 KiB multibyte string-dense JSON (catches O(N^2) UTF-8 re-validation).
    let mut dense = String::from("{\"rawID\":\"dualPin.Dense\",\"rawTitle\":\"Dense\",\"acknowledgedUnreachable\":[");
    let big_str = "中".repeat(170); // 510 bytes <= MAX_JSON_STR_BYTES (512)
    for i in 0..120 {
        if i > 0 {
            dense.push(',');
        }
        dense.push('"');
        dense.push_str(&big_str);
        dense.push('"');
    }
    dense.push_str("],\"initials\":{\"zh\":\"v\"},\"finals\":{\"a\":\"a\"},\"nullOnset\":\"o\"}");
    assert!(dense.len() < 65536);
    let t_json = std::time::Instant::now();
    let dense_parsed = ShuangpinScheme::from_bytes(dense.as_bytes()).expect("64 KiB multibyte string-dense JSON must succeed");
    let dt_json = t_json.elapsed();
    assert_eq!(dense_parsed.parse_syllable('o', 'a'), Some(["ㄚ"].as_slice()));
    let json_limit_ms: u128 = if cfg!(debug_assertions) { 500 } else { 50 };
    assert!(dt_json.as_millis() < json_limit_ms, "64 KiB string-dense JSON took {dt_json:?} (expected O(N) < {json_limit_ms} ms)");
}

#[test]
fn security_dos_64_syl_fuzzy_even_and_odd_trailing_under_50ms() {
    use core::flypy::{segment_with, FirstKeyBodies, ShuangpinScheme, MAX_COMBOS};

    // Build a custom scheme where pairs have 2 bodies with distinct fuzzy alternatives outside exact choices:
    // `ba` -> ["ㄈㄣ", "ㄈㄥ"] (2^9 = 512 > 256 for body/prefix/trailing),
    // `bf` -> ["ㄈㄣ", "ㄓㄨㄥ"] (fuzzy alts `ㄈㄥ`, `ㄗㄨㄥ` are NOT in exact `bf`, giving >256 fuzzy combos),
    // `na` -> ["ㄋㄧ", "ㄋㄚ"] (2 trailing bodies for `'n'`).
    let mut custom_json = String::from(r#"{"format":"shanjie.shuangpin.v1","initials":{"b":"ㄅ","n":"ㄋ"},"zero_starts":["o"],"pairs":{"#);
    let pairs_data = [
        ("ba", "[\"ㄈㄣ\",\"ㄈㄥ\"]"),
        ("bf", "[\"ㄈㄣ\",\"ㄓㄨㄥ\"]"),
        ("na", "[\"ㄋㄧ\",\"ㄋㄚ\"]"),
        // `bz` -> ㄔㄨㄥ: the lexicon has that body only inside a two-syllable word, so a lone `bz` only matches
        // through the ㄔ/ㄘ fuzzy pair (`ㄘㄨㄥ 蔥`).
        ("bz", "[\"ㄔㄨㄥ\"]"),
    ];
    for (i, (k, v)) in pairs_data.iter().enumerate() {
        if i > 0 {
            custom_json.push(',');
        }
        custom_json.push_str(&format!("\"{k}\":{v}"));
    }
    custom_json.push_str("}}");
    let scheme = ShuangpinScheme::from_bytes(custom_json.as_bytes()).unwrap();

    // Build a lexicon whose untruncated combination counts exceed MAX_COMBOS (256) on all 5 paths,
    // plus shorter spans below MAX_COMBOS for control assertions.
    let mut lex_text = String::from("ㄈㄣ 分 -1.0\nㄈㄥ 風 -1.0\nㄓㄨㄥ 中 -1.0\nㄗㄨㄥ 宗 -1.0\nㄋㄧ 你 -1.0\nㄋㄚ 那 -1.0\nㄘㄨㄥ 蔥 -1.0\nㄔㄨㄥ-ㄔㄨㄥ 重重 -1.0\nㄈㄣ-ㄈㄣ 補全 -1.0\n");
    // 4-syllable `ba`×4 (16 < 256) and 9-syllable `ba`×9 (512 > 256) + 10-syllable `ba`×8 + `na` + `ba` (512 > 256).
    let pool_ba = ["ㄈㄣ", "ㄈㄥ"];
    let w4_ba = "四".repeat(4);
    for a in pool_ba {
        for b in pool_ba {
            for c in pool_ba {
                for d in pool_ba {
                    lex_text.push_str(&format!("{a}-{b}-{c}-{d} {w4_ba} -2.0\n"));
                }
            }
        }
    }
    let w9 = "九".repeat(9);
    let w10 = "長".repeat(10);
    for mask in 0u16..512 {
        let s9: Vec<&str> = (0..9).map(|bit| pool_ba[((mask >> bit) & 1) as usize]).collect();
        lex_text.push_str(&format!("{} {w9} -2.5\n", s9.join("-")));
        let tail_n = if (mask & 1) == 0 { "ㄋㄧ" } else { "ㄋㄚ" };
        let s8_n: Vec<&str> = (1..9).map(|bit| pool_ba[((mask >> bit) & 1) as usize]).chain(std::iter::once(tail_n)).collect();
        lex_text.push_str(&format!("{} {w9} -2.6\n", s8_n.join("-")));
        lex_text.push_str(&format!("{}-ㄈㄣ {w10} -2.7\n", s8_n.join("-")));
    }
    // 6-syllable `ba`×6 + `na` control (`2^6 * 2 = 128 < 256` exact & prefix trailing).
    let w7 = "控".repeat(7);
    let w8 = "前".repeat(8);
    for mask in 0u16..64 {
        for tail_n in ["ㄋㄧ", "ㄋㄚ"] {
            let s6: Vec<&str> = (0..6).map(|bit| pool_ba[((mask >> bit) & 1) as usize]).chain(std::iter::once(tail_n)).collect();
            lex_text.push_str(&format!("{} {w7} -2.4\n", s6.join("-")));
            lex_text.push_str(&format!("{}-ㄈㄣ {w8} -2.5\n", s6.join("-")));
        }
    }
    // Fuzzy combos: `bf`×4 control (4 * 2 * 2^3 = 64 < 256) and `bf`×8 overflow (8 * 2 * 2^7 = 2048 > 256).
    let pool_bf = ["ㄈㄣ", "ㄓㄨㄥ"];
    let fuzzy_of = ["ㄈㄥ", "ㄗㄨㄥ"];
    let w4 = "模".repeat(4);
    for fpos in 0..4usize {
        for falt in fuzzy_of {
            for mask in 0u8..8 {
                let mut cur = Vec::with_capacity(4);
                let mut m = mask;
                for pos in 0..4usize {
                    if pos == fpos {
                        cur.push(falt);
                    } else {
                        cur.push(pool_bf[(m & 1) as usize]);
                        m >>= 1;
                    }
                }
                lex_text.push_str(&format!("{} {w4} -3.0\n", cur.join("-")));
            }
        }
    }
    for fpos in 0..2usize {
        for falt in fuzzy_of {
            for mask in 0u8..128 {
                let mut cur = Vec::with_capacity(8);
                let mut m = mask;
                for pos in 0..8usize {
                    if pos == fpos {
                        cur.push(falt);
                    } else {
                        cur.push(pool_bf[(m & 1) as usize]);
                        m >>= 1;
                    }
                }
                lex_text.push_str(&format!("{} {w8} -3.0\n", cur.join("-")));
            }
        }
    }

    // Trailing-key completion completes the whole buffer plus the trailing key into one word, so the odd 63-syllable case needs a
    // 64-syllable entry: the buffer's first readings (31 ㄈㄣ, ㄔㄨㄥ, 31 ㄈㄣ) then a `b`-first body no `ba` reads (ㄓㄨㄥ or ㄔㄨㄥ).
    // It goes only into a second lexicon: a 64-syllable word raises the lexicon's longest word and so the decode's span length, which
    // would change what the timing checks below measure.
    let mut lex64_text = lex_text.clone();
    for tail in ["ㄓㄨㄥ", "ㄔㄨㄥ"] {
        let syls: Vec<&str> = std::iter::repeat_n("ㄈㄣ", 31).chain(std::iter::once("ㄔㄨㄥ")).chain(std::iter::repeat_n("ㄈㄣ", 31)).chain(std::iter::once(tail)).collect();
        lex64_text.push_str(&format!("{} {} -3.0\n", syls.join("-"), "尾".repeat(64)));
    }
    let lex = Arc::new(Lexicon::parse(&lex_text).unwrap());
    let tl = lex.toneless();
    let fkb = FirstKeyBodies::build(&tl, &scheme);

    // Below-limit controls verify normal expansion is untruncated.
    let segs_ba4 = segment_with(&scheme, "babababa");
    assert_eq!(tl.span_body_combos(&segs_ba4).len(), 16);
    assert_eq!(tl.span_prefix_combos(&segs_ba4).len(), 16);
    let segs_bf4 = segment_with(&scheme, "bfbfbfbf");
    assert_eq!(tl.span_fuzzy_indexed(&segs_bf4, FUZZY_SOUND).len(), 64);
    let segs_ba6 = segment_with(&scheme, &"ba".repeat(6));
    assert_eq!(tl.span_trailing_exact_combos(&segs_ba6, 'n', &fkb).len(), 128);
    assert_eq!(tl.span_trailing_prefix_combos(&segs_ba6, 'n', &fkb).len(), 128);

    // Overflow cases verify every expansion helper truncates strictly at MAX_COMBOS (256).
    let segs_ba9 = segment_with(&scheme, &"ba".repeat(9));
    assert_eq!(tl.span_body_combos(&segs_ba9).len(), MAX_COMBOS);
    assert_eq!(tl.span_prefix_combos(&segs_ba9).len(), MAX_COMBOS);
    let segs_bf8 = segment_with(&scheme, &"bf".repeat(8));
    assert_eq!(tl.span_fuzzy_indexed(&segs_bf8, FUZZY_SOUND).len(), MAX_COMBOS);
    let segs_ba8 = segment_with(&scheme, &"ba".repeat(8));
    assert_eq!(tl.span_trailing_exact_combos(&segs_ba8, 'n', &fkb).len(), MAX_COMBOS);
    assert_eq!(tl.span_trailing_prefix_combos(&segs_ba8, 'n', &fkb).len(), MAX_COMBOS);

    // End-to-end 64-syllable (128 keys) + FUZZY_SOUND all bits: single 64-syl even decode AND 63-syl + odd trailing completion < 50 ms!
    // The key string has one fuzzy-only syllable (`bz`) in the middle: 31 `ba`, `bz`, 31 `ba` (63 syllables), then `ba` for the 64th.
    let keys63 = format!("{}bz{}", "ba".repeat(31), "ba".repeat(31));
    let segs64 = segment_with(&scheme, &format!("{keys63}ba"));
    // It decodes (through 蔥) only with the fuzzy sound bits on.
    let on = core::decode_beam_toneless(&lex, &segs64, core::BEAM_S1, false, FUZZY_SOUND).unwrap();
    assert!(on[0].1.iter().any(|w| w.0 == "蔥" && w.3), "FUZZY_SOUND on must reach 蔥 through ㄔ/ㄘ");
    assert!(core::decode_beam_toneless(&lex, &segs64, core::BEAM_S1, false, 0).is_err(), "FUZZY_SOUND off must not match `bz`");
    // Each wall-clock guard keeps the best of `RUNS` runs: one scheduler stall on a shared CI runner slows a single run
    // (Windows runners measured 50.3 ms and 65.1 ms on single runs), while a combinatorial blow-up slows every run.
    const RUNS: usize = 5;
    // The decode < 50 ms, 63-syllable + odd trailing key 'b' completion < 50 ms, then completing the 64th syllable (even 64-syl decode) < 50 ms;
    // a fresh engine per run so every run times the same two keys. Typing the 63 keys takes seconds, so the runs of each are far apart: five
    // decodes in a row take 0.1 s, and one busy moment of the machine slowed them all.
    let mut dt_beam = std::time::Duration::MAX;
    let mut dt_odd = std::time::Duration::MAX;
    let mut dt_even = std::time::Duration::MAX;
    for _ in 0..RUNS {
        let mut e = Engine::with_lexicon(lex.clone(), Layout::Flypy);
        e.set_shuangpin_custom(custom_json.as_bytes()).unwrap();
        e.set_fuzzy(FUZZY_SOUND).unwrap();
        for c in keys63.chars() {
            let _ = e.key(plain(c)).unwrap();
        }
        let t_beam = std::time::Instant::now();
        let _ = core::decode_beam_toneless(&lex, &segs64, core::BEAM_S1, false, FUZZY_SOUND).unwrap();
        dt_beam = dt_beam.min(t_beam.elapsed());
        let t_odd = std::time::Instant::now();
        let odd_out = e.key(plain('b')).unwrap();
        dt_odd = dt_odd.min(t_odd.elapsed());
        assert!(odd_out.handled);
        let t_even = std::time::Instant::now();
        let even_out = e.key(plain('a')).unwrap();
        dt_even = dt_even.min(t_even.elapsed());
        assert!(even_out.handled);
    }
    assert!(dt_beam.as_millis() < 50, "64-syl decode_beam_toneless with FUZZY_SOUND took {dt_beam:?} (best of {RUNS})");
    assert!(dt_odd.as_millis() < 50, "63-syl + odd trailing completion took {dt_odd:?} (best of {RUNS})");
    assert!(dt_even.as_millis() < 50, "64-syl even decode with FUZZY_SOUND took {dt_even:?} (best of {RUNS})");

    // The same 63 keys and trailing `b` on the lexicon with the 64-syllable entry: the trailing key completes the whole buffer into 尾×64.
    // Its last reading is a `b`-first body that no key pair in the buffer reads, so the word can only come from trailing-key completion.
    let mut e64 = Engine::with_lexicon(Arc::new(Lexicon::parse(&lex64_text).unwrap()), Layout::Flypy);
    e64.set_shuangpin_custom(custom_json.as_bytes()).unwrap();
    e64.set_fuzzy(FUZZY_SOUND).unwrap();
    for c in keys63.chars() {
        let _ = e64.key(plain(c)).unwrap();
    }
    let odd64 = e64.key(plain('b')).unwrap();
    let w64 = "尾".repeat(64);
    assert!(odd64.candidates.iter().any(|c| *c == w64), "odd trailing completion must list the 64-syllable word: {:?}", &odd64.candidates[..odd64.candidates.len().min(12)]);
}

#[test]
fn dual_engine_shared_isolation_and_pending_async_job_invalidation() {
    use core::flypy::{SCHEME_ID_GB, SCHEME_ID_MICROSOFT};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut base = Engine::new(&root.join("data/lexicon"), Layout::Flypy).unwrap();
    base.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
    let tinylm = root.join("data/lm/tinylm.sjtl");
    if tinylm.exists() {
        base.load_tinylm(&tinylm).unwrap();
    }
    let shared = base.share().expect("share engine");

    let mut eng_a = Engine::new_shared(&shared, Layout::Flypy, None).unwrap();
    let mut eng_b = Engine::new_shared(&shared, Layout::Flypy, None).unwrap();

    // Engine A switches to GB/T 34947-2017 (`1`); Engine B remains Microsoft (`0`) with zero cross-contamination.
    eng_a.set_shuangpin_scheme(SCHEME_ID_GB).unwrap();
    assert_eq!(typ(&mut eng_a, "nihc").preedit, "你好");
    assert_eq!(typ(&mut eng_b, "nihk").preedit, "你好");
    // In Engine A (GB/T), `b;` does NOT enter syllable; in Engine B (MS), `b;` decodes ㄅㄧㄥ.
    let _ = eng_a.key(Key::new(KeyKind::Esc)).unwrap();
    let _ = eng_b.key(Key::new(KeyKind::Esc)).unwrap();
    let _ = eng_a.key(plain('b')).unwrap();
    assert_eq!(eng_a.key(plain(';')).unwrap().commit, "b；");
    let ms_bsemi = typ(&mut eng_b, "b;");
    assert!(!ms_bsemi.preedit.contains(';') && !ms_bsemi.candidates.is_empty());

    // Invalid scheme switch preserves active scheme and active composition.
    assert!(eng_b.set_shuangpin_scheme(99).is_err());
    assert!(eng_b.set_shuangpin_custom(b"not a valid scheme").is_err());
    assert!(!eng_b.key(Key::new(KeyKind::Space)).unwrap().commit.is_empty());

    // Pending RerankJob invalidation on scheme switch -> apply_rerank returns Ok(None) (C ABI SHANJIE_NO_CHANGE = 5).
    if tinylm.exists() {
        eng_b.set_rerank(true).unwrap();
        let _ = typ(&mut eng_b, "wodgyixwzlgoqu");
        let job = eng_b.take_rerank_job().expect("pending Flypy rerank job");
        eng_b.set_shuangpin_scheme(SCHEME_ID_GB).unwrap();
        let res = job.run();
        assert!(eng_b.apply_rerank(res).unwrap().is_none(), "rerank job must be stale after scheme switch");
    }

    // Pending PredJob invalidation on scheme switch (Standard layout Engine with pred_async -> SHANJIE_NO_CHANGE).
    let mut eng_pred = Engine::new_shared(&shared, Layout::Standard, None).unwrap();
    eng_pred.set_pred_async(true);
    let _ = eng_pred.key(plain('s')).unwrap(); // ㄋ triggers owed prediction row
    let pjob = eng_pred.take_pred_job().expect("pending pred job");
    eng_pred.set_shuangpin_scheme(SCHEME_ID_MICROSOFT).unwrap();
    let pres = pjob.run();
    assert!(eng_pred.apply_pred_job(pres).unwrap().is_none(), "pred job must be stale after scheme switch");
}

#[test]
fn fuzz_four_formats_10000_randomized_and_mutated_zero_panic() {
    use core::flypy::ShuangpinScheme;

    let seeds: &[&[u8]] = &[
        r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"]}}"#.as_bytes(),
        br#"{"rawID":"a","rawTitle":"b","initials":{"zh":"v"},"finals":{"a":"a","ing":";"},"nullOnset":"o"}"#,
        "[方案]\n方案名称=x\n[零声母标识]\n=o\n[声母]\nzh=v\n[韵母]\nao=k\n[音节]\ner=or\n".as_bytes(),
        "schema:\n  name: x\nspeller:\n  algebra:\n    - xform/^([aoe].*)$/O$1/\n    - xform/ao$/K/\n    - xlit/OK/ok/\n".as_bytes(),
    ];

    // Deterministic xorshift64 PRNG (zero external deps, 10,240 iterations).
    let mut state: u64 = 0x5EED_CAFE_BABE_1337;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for i in 0..10_240usize {
        let mode = i % 4;
        let mut buf: Vec<u8> = if mode < 3 {
            seeds[(next_u64() as usize) % seeds.len()].to_vec()
        } else {
            let len = (next_u64() as usize) % 512;
            (0..len).map(|_| (next_u64() & 0xFF) as u8).collect()
        };

        // Apply 1..=6 random mutations (flip, insert, delete, truncate, splice control/special bytes).
        let n_mut = ((next_u64() as usize) % 6) + 1;
        for _ in 0..n_mut {
            let op = (next_u64() as usize) % 5;
            match op {
                0 if !buf.is_empty() => {
                    let pos = (next_u64() as usize) % buf.len();
                    buf[pos] ^= (next_u64() & 0xFF) as u8;
                }
                1 => {
                    let pos = if buf.is_empty() { 0 } else { (next_u64() as usize) % buf.len() };
                    const SPECIALS: &[u8] = b"{}[]\":,\\u0000\n\r\t#=*&!/-^$.+?()|;$123456789";
                    let b = SPECIALS[(next_u64() as usize) % SPECIALS.len()];
                    buf.insert(pos, b);
                }
                2 if !buf.is_empty() => {
                    let pos = (next_u64() as usize) % buf.len();
                    buf.remove(pos);
                }
                3 if !buf.is_empty() => {
                    let new_len = (next_u64() as usize) % buf.len();
                    buf.truncate(new_len);
                }
                _ => {
                    let pos = if buf.is_empty() { 0 } else { (next_u64() as usize) % buf.len() };
                    buf.insert(pos, (next_u64() & 0xFF) as u8);
                }
            }
        }
        // Must NEVER panic regardless of input bytes!
        let _ = ShuangpinScheme::from_bytes(&buf);
    }
}

/// The same Xiaohe scheme in the three importable formats, complete tables.
const XIAOHE_INI: &str = "[方案]\n方案名称=小鹤双拼\n[零声母标识]\n=OO\n[声母]\nzh=V\nch=I\nsh=U\n[韵母]\niu=Q\nei=W\nuan=R\nue=T\nve=T\nun=Y\nuo=O\nie=P\nong=S\niong=S\nai=D\nen=F\neng=G\nang=H\nan=J\ning=K\nuai=K\niang=L\nuang=L\nou=Z\nia=X\nua=X\nao=C\nui=V\nv=V\nin=B\niao=N\nian=M\n";
const XIAOHE_YAML: &str = "schema:
  schema_id: double_pinyin_flypy
  name: Xiaohe
speller:
  algebra:
    - erase/^xx$/
    - derive/^([jqxy])u$/$1v/
    - xform/^([aoe])(ng)?$/$1$1$2/
    - xform/iu$/Q/
    - xform/(.)ei$/$1W/
    - xform/uan$/R/
    - xform/[uv]e$/T/
    - xform/un$/Y/
    - xform/^sh/U/
    - xform/^ch/I/
    - xform/^zh/V/
    - xform/uo$/O/
    - xform/ie$/P/
    - xform/i?ong$/S/
    - xform/ing$|uai$/K/
    - xform/(.)ai$/$1D/
    - xform/(.)en$/$1F/
    - xform/(.)eng$/$1G/
    - xform/[iu]ang$/L/
    - xform/(.)ang$/$1H/
    - xform/ian$/M/
    - xform/(.)an$/$1J/
    - xform/(.)ou$/$1Z/
    - xform/[iu]a$/X/
    - xform/iao$/N/
    - xform/(.)ao$/$1C/
    - xform/ui$/V/
    - xform/in$/B/
    - xlit/QWRTYUIOPSDFGHJKLZXCVBNM/qwrtyuiopsdfghjklzxcvbnm/
";
const XIAOHE_JSON: &str = r#"{"rawID":"xiaohe","rawTitle":"Xiaohe","initials":{"zh":"v","ch":"i","sh":"u"},"finals":{"iu":"q","ei":"w","uan":"r","ue":"t","ve":"t","un":"y","uo":"o","ie":"p","ong":"s","iong":"s","ai":"d","en":"f","eng":"g","ang":"h","an":"j","ing":"k","uai":"k","iang":"l","uang":"l","ou":"z","ia":"x","ua":"x","ao":"c","ui":"v","v":"v","in":"b","iao":"n","ian":"m"},"nullOnset":"finalInitialOrVerbatimDigraph"}"#;

/// One to six flips, insertions, removals or (rarely, so that most files stay whole) truncations, half the time only one, so that some
/// files still parse. `below(n)` is the caller's generator.
fn mutate_scheme(buf: &mut Vec<u8>, below: &mut impl FnMut(usize) -> usize) {
    const SPECIALS: &[u8] = b"{}[]\":,\\\n\r\t#=/^$.?()|abKZ1 ";
    let n = if below(2) == 0 { 1 } else { 1 + below(6) };
    for _ in 0..n {
        let at = below(buf.len().max(1));
        match below(12) {
            _ if buf.is_empty() => buf.push(b'x'),
            0..=2 => buf[at] ^= 1 << below(8),
            3..=6 => buf.insert(at, SPECIALS[below(SPECIALS.len())]),
            7..=10 => {
                buf.remove(at);
            }
            _ => buf.truncate(at),
        }
    }
}

#[test]
fn scheme_size_line_and_encoding_bounds() {
    use core::flypy::ShuangpinScheme;
    let ok = |data: &[u8]| ShuangpinScheme::from_bytes(data).is_ok();
    // Comment lines fill the file up to the size cap.
    let filled = |size: usize| {
        let mut s = String::from(XIAOHE_INI);
        while s.len() < size {
            let n = (size - s.len()).min(400);
            s.push_str(&"#".repeat(n - 1));
            s.push('\n');
        }
        assert_eq!(s.len(), size);
        s
    };
    assert!(ok(XIAOHE_INI.as_bytes()));
    assert!(ok(filled(65_536).as_bytes()), "65,536 bytes");
    assert!(!ok(filled(65_537).as_bytes()), "65,537 bytes");
    assert!(ok(format!("\u{feff}{XIAOHE_INI}").as_bytes()), "one byte order mark");
    assert!(!ok(format!("\u{feff}\u{feff}{XIAOHE_INI}").as_bytes()), "two byte order marks");
    let utf16: Vec<u8> = "\u{feff}".encode_utf16().chain(XIAOHE_INI.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    assert!(!ok(&utf16), "UTF-16LE");
    assert!(ok(XIAOHE_INI.replace('\n', "\r\n").as_bytes()), "CRLF");
    assert!(!ok(XIAOHE_INI.replacen('\n', "\r", 1).as_bytes()), "a lone CR");
    assert!(ok(format!("{XIAOHE_INI}{}\n", "#".repeat(512)).as_bytes()), "a line of 512 bytes");
    assert!(!ok(format!("{XIAOHE_INI}{}\n", "#".repeat(513)).as_bytes()), "a line of 513 bytes");
}

#[test]
fn a_refused_scheme_changes_nothing_mid_composition() {
    use core::flypy::ShuangpinScheme;
    const SEED: u64 = 0x5EED_CFC0_0006_0002;
    let mut state = SEED;
    let mut below = |n: usize| -> usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let microsoft = ShuangpinScheme::builtin_microsoft();
    let mut e = flypy();
    let _ = typ(&mut e, "nihk");
    // A setter that changes nothing shown: its output is the current snapshot.
    let before = e.set_ctrl_punct(false).unwrap();
    assert!(before.preedit == "你好" && !before.candidates.is_empty());
    let mut refused = 0;
    for round in 0..1_000 {
        let mut buf = [XIAOHE_INI, XIAOHE_YAML, XIAOHE_JSON][round % 3].as_bytes().to_vec();
        mutate_scheme(&mut buf, &mut below);
        if e.set_shuangpin_custom(&buf).is_ok() {
            // Taken: the composition is gone by design. Back to the start for the next file.
            e.set_shuangpin_scheme(0).unwrap();
            let _ = typ(&mut e, "nihk");
            continue;
        }
        refused += 1;
        assert!(e.set_ctrl_punct(false).unwrap() == before, "seed {SEED:#x} round {round}: the composition changed");
        assert!(e.shuangpin_scheme().equivalent_to(&microsoft), "seed {SEED:#x} round {round}: the scheme changed");
    }
    assert!(refused >= 300, "only {refused} files were refused");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "你好");
}

/// Complete tables as seeds (the test above starts from tiny ones), so many damaged files still parse and their tables are checked.
#[test]
fn damaged_complete_schemes_parse_the_same_twice_within_the_table_limits() {
    use core::flypy::{ShuangpinScheme, MAX_PAIRS};
    const SEED: u64 = 0x5EED_CFC0_0006_0001;
    let mut state = SEED;
    let mut below = |n: usize| -> usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    // The first C call of a process silences panics for good (the shell must not print input); put the default back, or every failure in this
    // file loses its message. The files here are not input.
    assert_eq!(unsafe { core::ffi::shanjie_shuangpin_validate(std::ptr::null(), 0) }, 1);
    let _ = std::panic::take_hook();
    for (name, seed) in [("ini", XIAOHE_INI), ("yaml", XIAOHE_YAML), ("json", XIAOHE_JSON)] {
        let mut taken = 0;
        for round in 0..2_000 {
            let mut buf = seed.as_bytes().to_vec();
            mutate_scheme(&mut buf, &mut below);
            let at = format!("{name}, seed {SEED:#x} round {round}");
            let t0 = std::time::Instant::now();
            let first = ShuangpinScheme::from_bytes(&buf);
            let mut took = t0.elapsed();
            let second = ShuangpinScheme::from_bytes(&buf);
            // SAFETY: `buf` is readable for its length.
            let code = unsafe { core::ffi::shanjie_shuangpin_validate(buf.as_ptr(), buf.len()) };
            assert_eq!(code, if first.is_ok() { 0 } else { 2 }, "{at}: the C check disagrees");
            match (&first, &second) {
                (Ok(a), Ok(b)) => {
                    taken += 1;
                    assert!(a.equivalent_to(b), "{at}: two parses differ");
                    assert!((1..=MAX_PAIRS).contains(&a.pair_count()), "{at}");
                    assert!(a.max_bodies_per_pair() <= 2, "{at}");
                    assert!(('a'..='z').all(|c| a.initial_bopo(c).is_none() || !a.is_zero_start(c)), "{at}: a key in both roles");
                }
                (Err(_), Err(_)) => {}
                _ => panic!("{at}: one parse failed, the other did not"),
            }
            // Far above a parse (well under a millisecond) and best of a few runs: only a blow-up is this slow every time, a busy machine is not.
            for _ in 0..4 {
                if took.as_secs() < 2 {
                    break;
                }
                let t0 = std::time::Instant::now();
                let _ = ShuangpinScheme::from_bytes(&buf);
                took = took.min(t0.elapsed());
            }
            assert!(took.as_secs() < 2, "{at}: {took:?}");
        }
        println!("{name}: {taken} damaged files parsed");
        assert!(taken >= 80, "{name}: only {taken} damaged files parsed");
    }
}

#[test]
fn toneless_beam_tie_order_and_colloq_completion_len() {
    use core::flypy::{segment_with, FirstKeyBodies, ShuangpinScheme};

    let ms = ShuangpinScheme::builtin_microsoft();

    // #13: Equal-score ties in decode_beam_toneless preserve lexicon load order (`甲` before `乙`, even though `"乙" < "甲"` in UTF-8 bytes).
    let tie_lex = Lexicon::parse("ㄋㄧˇ 甲 -1.0\nㄋㄧˇ 乙 -1.0\n").unwrap();
    let ni = segment_with(&ms, "ni");
    let paths = core::decode_beam_toneless(&tie_lex, &ni, core::BEAM_S1, false, 0).unwrap();
    assert_eq!(paths[0].1[0].0, "甲", "equal-score tie must keep lexicon load order");

    // #14: General lexicon has max_len == 1, while separate `colloq` table holds a 2-syllable colloquial word.
    let colloq_lex = Lexicon::parse_layers(
        "ㄋㄧˇ 你 -1.0\nㄏㄠˇ 好 -1.0\n",
        &[("ㄋㄧˇ-ㄏㄠ˙\t你好\t-1.5\tcolloq\n", core::OverlayLayer::Extra)],
        None,
    )
    .unwrap();
    assert_eq!(colloq_lex.max_len, 1);
    let fkb = FirstKeyBodies::build(&colloq_lex.toneless(), &ms);

    let with_colloq = colloq_lex.toneless_candidates(&ni, Some('h'), &fkb, true, 0, &[], None);
    assert!(with_colloq.iter().any(|c| c.word == "你好" && c.span_len == 2), "colloq = true must surface 2-syl colloquial completion");

    let without_colloq = colloq_lex.toneless_candidates(&ni, Some('h'), &fkb, false, 0, &[], None);
    assert!(!without_colloq.iter().any(|c| c.word == "你好"), "colloq = false must exclude colloquial completion");

    let nihk = segment_with(&ms, "nihk");
    let beam_on = core::decode_beam_toneless(&colloq_lex, &nihk, core::BEAM_S1, true, 0).unwrap();
    assert_eq!(beam_on[0].1.len(), 1, "colloq = true must decode as one 2-syllable entry");
    assert_eq!(beam_on[0].1[0].0, "你好");
    assert_eq!(beam_on[0].1[0].1, 2);
    assert_eq!(beam_on[0].1[0].2, vec!["ㄋㄧˇ".to_string(), "ㄏㄠ˙".to_string()]);
    let beam_off = core::decode_beam_toneless(&colloq_lex, &nihk, core::BEAM_S1, false, 0).unwrap();
    assert_eq!(beam_off[0].1.len(), 2);
}

#[test]
fn raw_first_key_with_custom_pairs_enters_completion_without_initial_or_zero_start() {
    use core::flypy::{segment_with, FlySeg, ShuangpinScheme};

    let custom_json = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"],"qa":["ㄅㄚ"]}}"#;
    let scheme = ShuangpinScheme::from_bytes(custom_json.as_bytes()).unwrap();
    assert!(scheme.initial_bopo('q').is_none(), "q must not be forced into initials");
    assert!(!scheme.is_zero_start('q'), "q must not be forced into zero_starts");
    assert!(matches!(segment_with(&scheme, "q").as_slice(), [FlySeg::Raw { first: 'q', second: None }]));

    let lex = Arc::new(Lexicon::parse("ㄋㄧˇ 你 -1.0\nㄅㄚ 八 -1.0\nㄋㄧˇ-ㄅㄚ 你八 -1.5\n").unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_shuangpin_custom(custom_json.as_bytes()).unwrap();

    // Single `Raw { first: 'q', second: None }` enters single-key completion.
    let o_q = typ(&mut e, "q");
    assert_eq!(o_q.preedit, "q");
    assert!(o_q.candidates.iter().any(|c| c == "八"), "single-key q must surface ㄅㄚ candidate: {:?}", o_q.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Invalid 2-key pair `qx` (`Raw { second: Some('x') }`) and unmapped `z` stay on the raw input path.
    let o_qx = typ(&mut e, "qx");
    assert_eq!(o_qx.preedit, "qx");
    assert!(o_qx.candidates.is_empty(), "invalid 2-key pair qx must stay raw: {:?}", o_qx.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    let o_z = typ(&mut e, "z");
    assert_eq!(o_z.preedit, "z");
    assert!(o_z.candidates.is_empty(), "unmapped key z must stay raw: {:?}", o_z.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Trailing `Raw { first: 'q', second: None }` after decoded prefix enters trailing-key completion.
    let o_niq = typ(&mut e, "niq");
    assert_eq!(o_niq.preedit, "你q");
    assert!(o_niq.candidates.iter().any(|c| c == "你八"), "trailing q after ni must surface 你八: {:?}", o_niq.candidates);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Trailing unmapped `z` and invalid 2-key `qx` after decoded prefix do not enter completion.
    let o_niz = typ(&mut e, "niz");
    assert_eq!(o_niz.preedit, "你z");
    assert!(!o_niz.candidates.iter().any(|c| c == "你八"));
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    let o_niqx = typ(&mut e, "niqx");
    assert_eq!(o_niqx.preedit, "你qx");
    assert!(!o_niqx.candidates.iter().any(|c| c == "你八"));
}

#[test]
fn shift_english_run_official_writings_backspace_esc_and_toggle_off() {
    let mut e = flypy();

    // With english off (default), Shift+letter passes through.
    let pass = e.key(shift('C')).unwrap();
    assert!(!pass.handled && pass.commit.is_empty() && pass.preedit.is_empty());

    e.set_english(true).unwrap();

    // Shift+letter opens en_run with official writing on Space / Enter / Shift+Enter.
    let o1 = e.key(shift('C')).unwrap();
    assert!(o1.handled && o1.preedit == "C");
    assert_eq!((o1.english_run_utf16_start, o1.english_run_utf16_len), (0, 1));
    assert_eq!((o1.active_span_utf16_start, o1.active_span_utf16_len), (0, 1));
    let _ = typ(&mut e, "hatgpt");
    let sp = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(sp.handled && sp.commit.is_empty() && sp.preedit == "ChatGPT");
    assert_eq!((sp.english_run_utf16_start, sp.english_run_utf16_len), (0, 0));
    let commit_sp = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(commit_sp.handled && commit_sp.commit == "ChatGPT" && commit_sp.preedit.is_empty());

    // Enter after finalized token with closed en_run (Chinese mode) sends raw ASCII without learning.
    e.key(shift('C')).unwrap();
    let _ = typ(&mut e, "hatgpt");
    e.key(Key::new(KeyKind::Space)).unwrap();
    let raw_ent = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(raw_ent.handled && raw_ent.commit == "Chatgpt" && raw_ent.preedit.is_empty());

    // Shift+Enter ends run with official writing and lets host receive Enter (handled == false).
    e.key(shift('G')).unwrap();
    let _ = typ(&mut e, "ithub");
    let sh_ent = e.key(Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
    assert!(!sh_ent.handled && sh_ent.commit == "GitHub" && sh_ent.preedit.is_empty());

    // Mid-composition Shift+letter confirms decoded prefix (and carries trailing raw), then punctuation ends+commits+appends mark.
    let _ = typ(&mut e, "nih");
    let mid = e.key(shift('G')).unwrap();
    assert!(mid.handled && mid.preedit == "你hG");
    assert_eq!((mid.english_run_utf16_start, mid.english_run_utf16_len), (1, 2));
    let esc = e.key(Key::new(KeyKind::Esc)).unwrap();
    assert!(esc.handled && esc.preedit == "你" && esc.commit.is_empty());
    assert_eq!((esc.english_run_utf16_start, esc.english_run_utf16_len), (0, 0));
    e.key(shift('C')).unwrap();
    let _ = typ(&mut e, "hatgpt");
    let comma = e.key(plain(',')).unwrap();
    assert!(comma.handled && comma.commit == "你ChatGPT，" && comma.preedit.is_empty());

    // Backspace pops open run char-by-char and reopens finalized English token (`ChatGPT` -> `Chatgp`).
    e.key(shift('C')).unwrap();
    let _ = typ(&mut e, "hatgpt");
    e.key(Key::new(KeyKind::Space)).unwrap();
    let reopen = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert!(reopen.handled && reopen.preedit == "Chatgp");
    assert_eq!((reopen.english_run_utf16_start, reopen.english_run_utf16_len), (0, 6));
    let b1 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(b1.preedit, "Chatg");
    let _ = typ(&mut e, "pt");
    let ent2 = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(ent2.commit, "ChatGPT");

    // Key scheme 1 also opens Shift English run when english == true; Zhuyin-only overwrite toggles do not revert Flypy Chinese.
    e.set_key_scheme(1).unwrap();
    e.set_english_overwrite(true).unwrap();
    e.key(shift('C')).unwrap();
    let _ = typ(&mut e, "p");
    let ms_sp = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(ms_sp.preedit == "Cp" && ms_sp.commit.is_empty());
    let ms_ent = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(ms_ent.commit, "Cp");
    let zh = typ(&mut e, "nini");
    assert_ne!(zh.preedit, "nini", "Flypy does not run Zhuyin overwrite reverts");
    e.reset(ResetMode::Discard);
}

#[test]
fn flypy_open_run_prediction_row_mixed_words_completions_and_learning() {
    let mut e = flypy_real_lm();
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();
    e.set_learning(true);
    e.set_today(Some(20_800));

    // Open Shift run surfaces passive mixed words + English completions.
    let _o = e.key(shift('C')).unwrap();
    let o = e.key(shift('P')).unwrap();
    assert!(o.handled && o.preedit == "CP" && o.selected.is_none());
    assert_eq!((o.english_run_utf16_start, o.english_run_utf16_len), (0, 2));
    assert!(o.candidates.iter().any(|w| w == "CP值"), "candidates={:?}", o.candidates);

    // set_prediction(false) hides row; set_prediction(true) restores row immediately.
    let off = e.set_prediction(false).unwrap();
    assert!(off.candidates.is_empty());
    let on = e.set_prediction(true).unwrap();
    assert!(on.candidates.iter().any(|w| w == "CP值"));

    // Tab enters row and Enter commits selected mixed word; stays in composition until final Enter.
    let tab = e.key(Key::new(KeyKind::Tab)).unwrap();
    assert_eq!(tab.selected, Some(0));
    let picked = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(picked.commit.is_empty() && picked.preedit == "CP值");
    assert_eq!((picked.english_run_utf16_start, picked.english_run_utf16_len), (0, 0));
    let committed = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(committed.commit, "CP值");

    // Learning `^en:` boosts non-top mixed word ("T台" over "T恤"), and Cmd+Backspace in entered row forgets it.
    let row_before = e.key(shift('T')).unwrap();
    let tai_idx = row_before.candidates.iter().position(|w| w == "T台").expect("T台 in open run row");
    assert!(tai_idx > 0, "premise: T台 starts below T恤: {:?}", row_before.candidates);
    let picked_tai = e.pick(tai_idx).unwrap().unwrap();
    assert_eq!(picked_tai.preedit, "T台");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "T台");

    let row_after = e.key(shift('T')).unwrap();
    assert_eq!(row_after.candidates.first().map(String::as_str), Some("T台"));
    let tab_t = e.key(Key::new(KeyKind::Tab)).unwrap();
    assert_eq!(tab_t.selected, Some(0));
    let forgot = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_ne!(forgot.candidates.first().map(String::as_str), Some("T台"), "forgetting ^en: demotes T台: {:?}", forgot.candidates);
    e.reset(ResetMode::Discard);

    // English completion pick & set_english(false) ends open run as token.
    e.key(shift('G')).unwrap();
    let r = typ(&mut e, "ithu");
    let gh_idx = r.candidates.iter().position(|w| w == "GitHub").expect("GitHub completion in row");
    let picked_gh = e.pick(gh_idx).unwrap().unwrap();
    assert_eq!(picked_gh.preedit, "GitHub");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "GitHub");

    e.key(shift('O')).unwrap();
    typ(&mut e, "k");
    let settled = e.set_english(false).unwrap();
    assert!(settled.candidates.is_empty() && settled.preedit == "Ok" && settled.commit.is_empty());
    assert_eq!((settled.english_run_utf16_start, settled.english_run_utf16_len), (0, 0));
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "Ok");
}

#[test]
fn flypy_set_ascii_retains_composition_types_verbatim_and_symbols() {
    let mut e = flypy_real_lm();
    e.set_english(true).unwrap();

    // Decode Chinese prefix, toggle ASCII on, type verbatim English + Space unit + non-run symbols, return to Flypy.
    let zh = typ(&mut e, "nihk");
    assert_eq!(zh.preedit, "你好");
    assert!(!zh.candidates.is_empty());

    let asc = e.set_ascii(true).unwrap();
    assert!(asc.handled && asc.preedit == "你好" && asc.candidates.is_empty() && asc.commit.is_empty());

    let o = typ(&mut e, "macos");
    assert_eq!(o.preedit, "你好macos");
    assert_eq!((o.english_run_utf16_start, o.english_run_utf16_len), (2, 5));

    // First Space settles ASCII run verbatim ("macos", NOT "macOS") and types a half-width space.
    let sp1 = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(sp1.preedit, "你好macos ");
    assert_eq!((sp1.english_run_utf16_start, sp1.english_run_utf16_len), (0, 0));

    // Non-run ASCII symbols (`!`, `@`) insert directly; `set_ascii(false)` keeps composition and returns to Flypy.
    let exc = e.key(plain('!')).unwrap();
    let at = e.key(plain('@')).unwrap();
    assert_eq!(exc.preedit, "你好macos !");
    assert_eq!(at.preedit, "你好macos !@");

    let off = e.set_ascii(false).unwrap();
    assert!(off.handled && off.preedit == "你好macos !@");
    let more = typ(&mut e, "ni");
    assert_eq!(more.preedit, "你好macos !@你");
    let final_c = e.key(Key::new(KeyKind::Space)).unwrap();
    assert_eq!(final_c.commit, "你好macos !@你");

    // Trailing raw moves into ASCII run when `english == true`, and drops when `english == false`.
    typ(&mut e, "nih");
    let asc_keep = e.set_ascii(true).unwrap();
    assert_eq!(asc_keep.preedit, "你h");
    assert_eq!((asc_keep.english_run_utf16_start, asc_keep.english_run_utf16_len), (1, 1));
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "你h");

    e.set_ascii(false).unwrap();
    e.set_english(false).unwrap();
    typ(&mut e, "nih");
    let asc_drop = e.set_ascii(true).unwrap();
    assert_eq!(asc_drop.preedit, "你");
    assert_eq!((asc_drop.english_run_utf16_start, asc_drop.english_run_utf16_len), (0, 0));
    let v = typ(&mut e, "ok");
    assert_eq!(v.preedit, "你ok");
    let back_off = e.set_ascii(false).unwrap();
    assert_eq!(back_off.preedit, "你ok");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "你ok");

    // In set_ascii(true) with empty raw_buf, Enter commits finalized composition; outside set_ascii(1) with closed en_run,
    // Space commits mixed text while Enter sends raw ASCII without learning.
    e.set_learning(true);
    e.set_english(true).unwrap();
    typ(&mut e, "nihk");
    e.set_ascii(true).unwrap();
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "你好");

    e.set_ascii(false).unwrap();
    typ(&mut e, "nihk");
    e.set_ascii(true).unwrap();
    typ(&mut e, "macos");
    e.set_ascii(false).unwrap();
    typ(&mut e, "ma");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "nihkmacosma");
    typ(&mut e, "nihk");
    e.set_ascii(true).unwrap();
    typ(&mut e, "macos");
    e.set_ascii(false).unwrap();
    let after_ma = typ(&mut e, "ma");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, after_ma.preedit);

    // Pure-Chinese partial pick + Backspace to empty raw_buf + Enter commits raw ASCII without learning (`english = false` and `true`).
    for en_on in [false, true] {
        e.set_english(en_on).unwrap();
        let comp = typ(&mut e, "nihk");
        let idx = comp.candidates.iter().position(|w| w.chars().count() == 1 && w != "你").unwrap();
        e.pick(idx).unwrap().unwrap();
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        let after_bs = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert_eq!(after_bs.candidates, Vec::<String>::new());
        assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "ni");
        assert!(e.learner().is_empty(), "Enter must not learn on partial Chinese pick (en={en_on})");
    }
}

#[test]
fn flypy_mixed_word_decoding_lm_and_no_lm_casing_sync_and_reset() {
    for with_lm in [false, true] {
        let mut e = if with_lm {
            flypy_real_lm()
        } else {
            let mut eng = flypy();
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let mixed_txt = std::fs::read_to_string(root.join("data/lexicon/mixed-words.tsv")).unwrap();
            assert!(eng.set_mixed_words(&mixed_txt));
            eng
        };
        e.set_english(true).unwrap();

        for (prefix_keys, han_keys, want) in [
            ("CP", "vi", "CP值"),
            ("OK", "bg", "OK繃"),
            ("T", "xu", "T恤"),
            ("K", "uu", "K書"),
            ("C", "yuyj", "C語言"),
            ("get", "budk", "get不到"),
        ] {
            for (i, ch) in prefix_keys.chars().enumerate() {
                let key = if i == 0 || ch.is_ascii_uppercase() {
                    shift(ch)
                } else {
                    plain(ch)
                };
                e.key(key).unwrap();
            }
            e.key(Key::new(KeyKind::Space)).unwrap();
            let o = typ(&mut e, han_keys);
            assert_eq!(o.preedit, want, "with_lm={with_lm} ({prefix_keys} + {han_keys})");
            let c = e.key(Key::new(KeyKind::Space)).unwrap();
            assert_eq!(c.commit, want, "with_lm={with_lm} commit");
        }

        // Prefix casing sync (`Cp` -> `CP`) and revert on Backspace or non-mixed candidate pick (`Cp直`).
        e.key(shift('C')).unwrap();
        typ(&mut e, "p");
        e.key(Key::new(KeyKind::Space)).unwrap();
        let o_mix = typ(&mut e, "vi");
        assert_eq!(o_mix.preedit, "CP值", "with_lm={with_lm}");
        let bs = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert_eq!(bs.preedit, "Cpv", "Backspace reverts synced casing");
        let o_mix2 = typ(&mut e, "i");
        assert_eq!(o_mix2.preedit, "CP值");
        let alt_idx = o_mix2.candidates.iter().position(|w| w.chars().count() == 1 && w != "值").expect("non-mixed single-char candidate on vi");
        let alt_word = o_mix2.candidates[alt_idx].clone();
        let picked = e.pick(alt_idx).unwrap().unwrap();
        assert_eq!(picked.commit, format!("Cp{alt_word}"), "picking non-mixed candidate reverts CP -> Cp");
    }

    // ResetMode::Commit and CommitFinished flush open Shift en_run using official writing.
    let mut e = flypy();
    e.set_english(true).unwrap();
    e.key(shift('C')).unwrap();
    typ(&mut e, "hatgpt");
    let r1 = e.reset(ResetMode::Commit);
    assert_eq!(r1.commit, "ChatGPT");

    e.key(shift('G')).unwrap();
    typ(&mut e, "ithub");
    let r2 = e.reset(ResetMode::CommitFinished);
    assert_eq!(r2.commit, "GitHub");
}

#[test]
fn flypy_raw_key_english_candidates_and_completions() {
    let mut e = flypy_real_lm();
    e.set_english(true).unwrap();
    e.set_learning(true);

    // Invalid Flypy pairs matching official writing / english.tsv promote English to item 0 and preserve preedit as raw keys.
    for (keys, want_top, want_second) in [
        ("github", "GitHub", Some("github")),
        ("rust", "rust", None),
        ("youtube", "YouTube", None),
        ("chatgpt", "ChatGPT", Some("chatgpt")),
    ] {
        let o = typ(&mut e, keys);
        assert_eq!(o.preedit, keys, "promoted raw preedit for {keys}");
        assert_eq!(o.candidates.first().map(String::as_str), Some(want_top), "top candidate for {keys}: {:?}", o.candidates);
        if let Some(sec) = want_second {
            assert_eq!(o.candidates.get(1).map(String::as_str), Some(sec), "second candidate for {keys}");
        }
        // Cmd+Backspace on highlighted raw English candidate is a safe no-op.
        let noop = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
        assert_eq!(noop.preedit, keys);
        assert_eq!(noop.candidates.first().map(String::as_str), Some(want_top));

        // Space commits selected English candidate without Chinese learning.
        let c = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(c.commit, want_top);
        assert!(e.learner().is_empty(), "choosing raw English '{want_top}' must not write Chinese learning");

        // Enter always commits lowercase raw ASCII without learning.
        typ(&mut e, keys);
        let raw_c = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(raw_c.commit, keys);
        assert!(e.learner().is_empty());
    }

    // Raw prefix completions when decoded_n == 0 ("gith" -> includes "gith" and "GitHub").
    let gith = typ(&mut e, "gith");
    assert_eq!(gith.preedit, "gith");
    let gh_pos = gith.candidates.iter().position(|w| w == "GitHub").expect("gith offers GitHub completion");
    let picked_gh = e.pick(gh_pos).unwrap().unwrap();
    assert_eq!(picked_gh.commit, "GitHub");

    // High-probability Flypy Chinese phrase ("code" -> "錯的") keeps Chinese at 0 and places "code" right after 0,
    // while low-probability valid-pair Chinese ("macos") promotes "macOS" + "macos" via LM scoring.
    let code = typ(&mut e, "code");
    assert_ne!(code.candidates.first().map(String::as_str), Some("code"));
    let code_idx = code.candidates.iter().position(|w| w == "code").expect("code in candidates");
    assert!(code_idx >= 1);
    assert_eq!(e.pick(code_idx).unwrap().unwrap().commit, "code");
    assert!(e.learner().is_empty());

    let mac = typ(&mut e, "macos");
    assert_eq!(mac.preedit, "macos");
    assert_eq!(mac.candidates.first().map(String::as_str), Some("macOS"));
    assert_eq!(mac.candidates.get(1).map(String::as_str), Some("macos"));
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "macOS");
    assert!(e.learner().is_empty());

    // Enter on "macos" or "code" still commits lowercase raw ASCII.
    typ(&mut e, "macos");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "macos");
    typ(&mut e, "code");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "code");

    // Unrecognized raw tail after valid syllables ("nihkfq") keeps "你好" at 0 and inserts "nihkfq" after item 0.
    let mix_raw = typ(&mut e, "nihkfq");
    assert_eq!(mix_raw.candidates.first().map(String::as_str), Some("你好"));
    assert_eq!(mix_raw.candidates.get(1).map(String::as_str), Some("nihkfq"));
    e.reset(ResetMode::Discard);

    // Turning english off suppresses raw-key English candidates again.
    e.set_english(false).unwrap();
    let fq = typ(&mut e, "fq");
    assert!(fq.candidates.is_empty());
    e.reset(ResetMode::Discard);
    let mac_off = typ(&mut e, "macos");
    assert!(!mac_off.candidates.iter().any(|w| w == "macOS"));
}

#[test]
fn flypy_review_regressions_enter_promoted_english_and_row_reopen() {
    let mut e = flypy_real_lm();
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();

    // 1. Must-fix #1: Enter after trailing raw following a row-picked mixed word preserves the Han token (`CP值` + `de` -> `CP值de`).
    e.key(shift('C')).unwrap();
    let cp_row = e.key(shift('P')).unwrap();
    let cp_idx = cp_row.candidates.iter().position(|w| w == "CP值").expect("CP值 in CP row");
    e.key(Key::new(KeyKind::Tab)).unwrap();
    let picked_cp = e.pick(cp_idx).unwrap().unwrap();
    assert_eq!(picked_cp.preedit, "CP值");
    let with_de = typ(&mut e, "de");
    assert_eq!(with_de.preedit, "CP值的");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "CP值de");

    // Backspace after picking "CP值" removes "值" and leaves "CP" without leaking Han chars into raw_buf.
    e.key(shift('C')).unwrap();
    let cp_row2 = e.key(shift('P')).unwrap();
    let cp_idx2 = cp_row2.candidates.iter().position(|w| w == "CP值").unwrap();
    e.pick(cp_idx2).unwrap().unwrap();
    let bs_han = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(bs_han.preedit, "CP");
    let bs_p = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(bs_p.preedit, "C");
    assert_eq!((bs_p.english_run_utf16_start, bs_p.english_run_utf16_len), (0, 1));
    e.reset(ResetMode::Discard);

    // 2. Should-fix #2: Promoted English clears `flypy.decoded` (CommitFinished, punctuation learning, set_ascii).
    e.set_learning(true);
    for keys in ["rust", "chatgpt"] {
        let o = typ(&mut e, keys);
        assert_eq!(o.preedit, keys);
        assert_eq!(e.reset(ResetMode::CommitFinished).commit, "", "CommitFinished on '{keys}' must not commit Chinese");
        typ(&mut e, keys);
        assert_eq!(e.reset(ResetMode::Commit).commit, keys, "Commit on '{keys}' commits shown raw keys");
    }
    typ(&mut e, "rust");
    let comma = e.key(plain(',')).unwrap();
    assert_eq!(comma.commit, "rust，");
    assert!(e.learner().is_empty(), "punct after promoted English must not credit Chinese decode learning");

    typ(&mut e, "rust");
    let asc_keep = e.set_ascii(true).unwrap();
    assert_eq!(asc_keep.preedit, "rust");
    assert_eq!((asc_keep.english_run_utf16_start, asc_keep.english_run_utf16_len), (0, 4));
    e.set_ascii(false).unwrap();
    e.reset(ResetMode::Discard);

    // Same CommitFinished/Commit check without LM loaded.
    let mut e_nolm = flypy();
    e_nolm.set_english(true).unwrap();
    typ(&mut e_nolm, "chatgpt");
    assert_eq!(e_nolm.reset(ResetMode::CommitFinished).commit, "");
    typ(&mut e_nolm, "chatgpt");
    assert_eq!(e_nolm.reset(ResetMode::Commit).commit, "chatgpt");

    // 3. Should-fix #3 (parity with Standard Zhuyin): ASCII state keeps standalone writing verbatim,
    // while returning to Chinese mode still lets mixed-words.tsv decode & sync prefix casing.
    typ(&mut e, "ni");
    e.set_ascii(true).unwrap();
    typ(&mut e, "chatgpt");
    e.set_ascii(false).unwrap();
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "你chatgpt");

    typ(&mut e, "ni");
    e.set_ascii(true).unwrap();
    typ(&mut e, "cp");
    e.set_ascii(false).unwrap();
    let mix_ascii = typ(&mut e, "vi");
    assert_eq!(mix_ascii.preedit, "你CP值");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "你CP值");

    // 4. Nit #2: Row-picked mixed word whose table casing differs (`GET` -> `get不到`) restores original casing on
    // Han deletion and reopens with prediction row intact on the next Backspace.
    e.key(shift('G')).unwrap();
    e.key(shift('E')).unwrap();
    let get_row = e.key(shift('T')).unwrap();
    let get_idx = get_row.candidates.iter().position(|w| w == "get不到").expect("get不到 in GET row");
    let picked_get = e.pick(get_idx).unwrap().unwrap();
    assert_eq!(picked_get.preedit, "get不到");
    let bs_get1 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(bs_get1.preedit, "GET");
    let bs_get2 = e.key(Key::new(KeyKind::Backspace)).unwrap();
    assert_eq!(bs_get2.preedit, "GE");
    assert_eq!((bs_get2.english_run_utf16_start, bs_get2.english_run_utf16_len), (0, 2));
    assert!(!bs_get2.candidates.is_empty(), "reopened Shift run keeps passive prediction row");
    let get_row_again = e.key(shift('T')).unwrap();
    assert!(get_row_again.candidates.iter().any(|w| w == "get不到"), "candidates={:?}", get_row_again.candidates);
    e.reset(ResetMode::Discard);
}

#[test]
fn flypy_lm_english_promotion_and_trailing_raw_english_suffix() {
    let mut e = flypy_real_lm();
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();
    e.set_learning(true);

    // User scenario: `我 push 到 github 以下`
    let wo = typ(&mut e, "wo");
    assert_eq!(wo.candidates.first().map(String::as_str), Some("我"));
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "我");

    let push_o = typ(&mut e, "push");
    assert_eq!(push_o.preedit, "push");
    assert_eq!(push_o.candidates.first().map(String::as_str), Some("push"), "candidates={:?}", push_o.candidates);
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "push");
    assert!(e.learner().is_empty());

    let dkgh = typ(&mut e, "dkgithub");
    assert_eq!(dkgh.preedit, "到github");
    assert_eq!(dkgh.candidates.get(0).map(String::as_str), Some("到GitHub"), "candidates={:?}", dkgh.candidates);
    assert_eq!(dkgh.candidates.get(1).map(String::as_str), Some("到github"));
    assert_eq!(dkgh.candidates.get(2).map(String::as_str), Some("到"));
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "到GitHub");
    assert!(e.learner().is_empty());

    // Picking index 1 (`到github`) and pressing Enter (`dkgithub`)
    typ(&mut e, "dkgithub");
    assert_eq!(e.pick(1).unwrap().unwrap().commit, "到github");
    typ(&mut e, "dkgithub");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "dkgithub");

    let yixw = typ(&mut e, "yixw");
    let pos = yixw.candidates.iter().position(|w| w == "以下").expect("以下 on yixw page 1");
    let digit = char::from_digit((pos + 1) as u32, 10).unwrap();
    assert_eq!(e.key(plain(digit)).unwrap().commit, "以下");
    let _ = e.learning_clear();

    // Positive valid-pair LM promotion checks (and fallback Chinese pick still works)
    for (keys, want_top) in [
        ("push", "push"),
        ("line", "line"),
        ("game", "game"),
        ("time", "time"),
        ("link", "link"),
        ("port", "port"),
        ("merge", "merge"),
        ("macos", "macOS"),
        ("linux", "Linux"),
    ] {
        let o = typ(&mut e, keys);
        assert_eq!(o.preedit, keys, "promoted preedit for {keys}, candidates={:?}", o.candidates);
        assert_eq!(o.candidates.first().map(String::as_str), Some(want_top), "top for {keys}: {:?}", o.candidates);
        e.reset(ResetMode::Discard);
    }

    // Fallback Chinese selectable behind promoted `push`
    let p_fallback = typ(&mut e, "push");
    let zh_idx = p_fallback.candidates.iter().position(|w| w != "push").expect("Chinese fallback behind push");
    let zh_word = p_fallback.candidates[zh_idx].clone();
    assert_eq!(e.pick(zh_idx).unwrap().unwrap().commit, zh_word);

    // Negative guards: Chinese words/bigrams/trailing prefixes MUST stay Chinese at candidate 0
    for keys in ["name", "like", "make", "haha", "code", "nide", "key", "soy", "rug", "women"] {
        let o = typ(&mut e, keys);
        let top = o.candidates.first().map(String::as_str).unwrap_or("");
        assert!(!top.eq_ignore_ascii_case(keys), "Chinese guard '{keys}' falsely promoted English: {:?}", o.candidates);
        e.reset(ResetMode::Discard);
    }

    // set_english_auto(false) disables LM valid-pair promotion (`push` stays Chinese)
    e.set_english_auto(false).unwrap();
    let push_off = typ(&mut e, "push");
    assert_ne!(push_off.candidates.first().map(String::as_str), Some("push"));
    e.reset(ResetMode::Discard);
    e.set_english_auto(true).unwrap();

    // Trailing raw-English suffix checks (`dkgithub`, `dkrust`, `dkchatgpt`, `dkgith`, `nihkfq`, mixed-word `CP值github`)
    let dkgh2 = typ(&mut e, "dkgithub");
    let noop = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(noop.candidates, dkgh2.candidates);
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "到");

    let dkrust = typ(&mut e, "dkrust");
    assert_eq!(dkrust.preedit, "到rust");
    assert_eq!(dkrust.candidates.first().map(String::as_str), Some("到rust"), "dkrust={:?}", dkrust.candidates);
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "到rust");
    typ(&mut e, "dkrust");
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "到");

    let dkchat = typ(&mut e, "dkchatgpt");
    assert_eq!(dkchat.preedit, "到chatgpt");
    assert_eq!(dkchat.candidates.get(0).map(String::as_str), Some("到ChatGPT"), "dkchatgpt={:?}", dkchat.candidates);
    assert_eq!(dkchat.candidates.get(1).map(String::as_str), Some("到chatgpt"));
    e.reset(ResetMode::Discard);

    let dkgith = typ(&mut e, "dkgith");
    assert_eq!(dkgith.preedit, "到gith");
    assert_eq!(dkgith.candidates.first().map(String::as_str), Some("到"));
    let gh_tail_pos = dkgith.candidates.iter().position(|w| w == "到GitHub").expect("dkgith offers 到GitHub");
    assert_eq!(e.pick(gh_tail_pos).unwrap().unwrap().commit, "到GitHub");

    let nihkfq = typ(&mut e, "nihkfq");
    assert_eq!(nihkfq.preedit, "你好fq");
    assert_eq!(nihkfq.candidates.first().map(String::as_str), Some("你好"));
    assert_eq!(nihkfq.candidates.get(1).map(String::as_str), Some("nihkfq"));
    e.reset(ResetMode::Discard);

    // Mixed-word prefix + trailing English: `CP值github`
    e.key(shift('C')).unwrap();
    typ(&mut e, "p");
    e.key(Key::new(KeyKind::Space)).unwrap();
    let vigh = typ(&mut e, "vigithub");
    assert_eq!(vigh.preedit, "CP值github");
    assert_eq!(vigh.candidates.first().map(String::as_str), Some("值GitHub"), "vigh={:?}", vigh.candidates);
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "CP值GitHub");

    // Trailing raw-English suffix also works without LM (`dkgithub`)
    let mut e_nolm = flypy();
    e_nolm.set_english(true).unwrap();
    let nolm_gh = typ(&mut e_nolm, "dkgithub");
    assert_eq!(nolm_gh.preedit, "到github");
    assert_eq!(nolm_gh.candidates.first().map(String::as_str), Some("到GitHub"));
    assert_eq!(nolm_gh.candidates.get(1).map(String::as_str), Some("到github"));
    assert_eq!(e_nolm.key(Key::new(KeyKind::Space)).unwrap().commit, "到GitHub");
}

#[test]
fn flypy_shift_run_tab_space_and_lowercase_mixed_words() {
    for pred_async in [false, true] {
        let mut e = flypy_real_lm();
        e.set_english(true).unwrap();
        e.set_prediction(true).unwrap();
        e.set_pred_async(pred_async);

        // 1. Shift+C Shift+P -> Tab -> Space selects "CP值"; 2nd Space commits "CP值".
        e.key(shift('C')).unwrap();
        let row = e.key(shift('P')).unwrap();
        assert_eq!(row.preedit, "CP");
        assert!(row.selected.is_none());
        assert_eq!(row.candidates.first().map(String::as_str), Some("CP值"), "pred_async={pred_async}");

        let tab = e.key(Key::new(KeyKind::Tab)).unwrap();
        assert_eq!(tab.selected, Some(0), "Tab enters row when pred_async={pred_async}");
        let picked = e.key(Key::new(KeyKind::Space)).unwrap();
        assert!(picked.commit.is_empty());
        assert_eq!(picked.preedit, "CP值");
        let committed = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(committed.commit, "CP值");

        // 2. Shift+Tab enters passive row at 0, 2nd Shift+Tab exits back to None; Down + Space selects "CP值".
        e.key(shift('C')).unwrap();
        e.key(shift('P')).unwrap();
        let stab1 = e.key(Key { kind: KeyKind::Tab, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
        assert_eq!(stab1.selected, Some(0));
        let stab2 = e.key(Key { kind: KeyKind::Tab, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
        assert!(stab2.selected.is_none());
        let down = e.key(Key::new(KeyKind::Down)).unwrap();
        assert_eq!(down.selected, Some(0));
        let down_space = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(down_space.preedit, "CP值");
        assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "CP值");

        // 3. UPPER + Flypy inside Shift run (`Shift+C Shift+P v i`) shows "CP值"; Space splits, Tab+Space selects, Enter keeps literal "CPvi".
        e.key(shift('C')).unwrap();
        e.key(shift('P')).unwrap();
        let cpvi_row = typ(&mut e, "vi");
        assert_eq!(cpvi_row.preedit, "CPvi");
        assert!(cpvi_row.selected.is_none());
        assert_eq!(cpvi_row.candidates.first().map(String::as_str), Some("CP值"), "CPvi row={:?}", cpvi_row.candidates);
        let split = e.key(Key::new(KeyKind::Space)).unwrap();
        assert!(split.commit.is_empty());
        assert_eq!(split.preedit, "CP值");
        assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "CP值");

        e.key(shift('C')).unwrap();
        e.key(shift('P')).unwrap();
        typ(&mut e, "vi");
        assert_eq!(e.key(Key::new(KeyKind::Tab)).unwrap().selected, Some(0));
        let tab_space = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(tab_space.preedit, "CP值");
        assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "CP值");

        e.key(shift('C')).unwrap();
        e.key(shift('P')).unwrap();
        typ(&mut e, "vi");
        assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "CPvi");
    }

    // 4. Direct lowercase mixed words, partial prefix continuation, punctuation/Enter/Cmd+Backspace, and negative guards.
    let mut e = flypy_real_lm();
    e.set_english(true).unwrap();
    e.set_learning(true);

    let prvi = typ(&mut e, "prvi");
    assert_eq!(prvi.preedit, "PR值");
    assert_eq!(prvi.candidates.first().map(String::as_str), Some("PR值"), "prvi={:?}", prvi.candidates);
    let noop = e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap();
    assert_eq!(noop.candidates, prvi.candidates);
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "PR值");
    assert!(e.learner().is_empty());

    typ(&mut e, "prvi");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "prvi");
    typ(&mut e, "prvi");
    assert_eq!(e.key(plain('.')).unwrap().commit, "PR值。");
    assert!(e.learner().is_empty());

    for (keys, want) in [
        ("okbg", "OK繃"),
        ("icka", "IC卡"),
        ("getbudk", "get不到"),
        ("holdvu", "hold住"),
        ("simka", "SIM卡"),
        ("pvi", "P值"),
        ("bvj", "B站"),
    ] {
        let o = typ(&mut e, keys);
        assert_eq!(o.preedit, want, "preedit for {keys}, candidates={:?}", o.candidates);
        assert_eq!(o.candidates.first().map(String::as_str), Some(want), "top for {keys}: {:?}", o.candidates);
        assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, want);
    }

    // Prefix continuation: `prvihfgk` -> Space picks `PR值`, decodes `PR值很高`, 2nd Space commits.
    let prefix = typ(&mut e, "prvihfgk");
    assert_eq!(prefix.candidates.first().map(String::as_str), Some("PR值"), "prvihfgk={:?}", prefix.candidates);
    let cont = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(cont.commit.is_empty());
    assert_eq!(cont.preedit, "PR值很高");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "PR值很高");

    // Trailing mixed word behind Chinese prefix: `vegeprvi` -> `這個PR值`.
    let vegepr = typ(&mut e, "vegeprvi");
    assert_eq!(vegepr.candidates.first().map(String::as_str), Some("這個PR值"), "vegeprvi={:?}", vegepr.candidates);
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "這個PR值");
    typ(&mut e, "vegeprvi");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "vegeprvi");

    // Negative guards:
    // - `cpvi`, `qrma`, `phvi`, `powf`: single lexicon word stays at 0 with mixed word at 1.
    for (keys, mixed_want) in [("cpvi", "CP值"), ("qrma", "QR碼"), ("phvi", "pH值"), ("powf", "PO文")] {
        let o = typ(&mut e, keys);
        assert_ne!(o.candidates.first().map(String::as_str), Some(mixed_want), "{keys} should keep Chinese first: {:?}", o.candidates);
        assert_eq!(o.candidates.get(1).map(String::as_str), Some(mixed_want), "{keys} mixed at 1: {:?}", o.candidates);
        e.reset(ResetMode::Discard);
    }
    // - `kuu`, `txu`: 1-letter mixed does not hijack valid Chinese prefix.
    for (keys, mixed_bad) in [("kuu", "K書"), ("txu", "T恤")] {
        let o = typ(&mut e, keys);
        assert_ne!(o.candidates.first().map(String::as_str), Some(mixed_bad), "{keys} must stay Chinese: {:?}", o.candidates);
        e.reset(ResetMode::Discard);
    }
    // - `aka`: stays real English word "aka" at 0 rather than "A卡".
    let aka = typ(&mut e, "aka");
    assert_eq!(aka.candidates.first().map(String::as_str), Some("aka"), "aka={:?}", aka.candidates);
    e.reset(ResetMode::Discard);

    // - `set_english(false)` disables lowercase mixed-word matching.
    e.set_english(false).unwrap();
    let off = typ(&mut e, "prvi");
    assert_ne!(off.preedit, "PR值");
    assert!(!off.candidates.iter().any(|w| w == "PR值"));
    e.reset(ResetMode::Discard);

    // 5. Bug regressions:
    // - `nopredict` mixed entries (`A片`, `G點`) are excluded from the passive open Shift-run row.
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();
    e.set_pred_async(false);
    e.key(shift('A')).unwrap();
    let apm = typ(&mut e, "pm");
    assert!(!apm.candidates.iter().any(|w| w == "A片"), "nopredict A片 leaked: {:?}", apm.candidates);
    e.reset(ResetMode::Discard);
    e.key(shift('G')).unwrap();
    let gdm = typ(&mut e, "dm");
    assert!(!gdm.candidates.iter().any(|w| w == "G點"), "nopredict G點 leaked: {:?}", gdm.candidates);
    e.reset(ResetMode::Discard);

    // - Horizontal Down exits an active passive prediction row without immediately snapping back to 0.
    e.key(shift('C')).unwrap();
    let cp_row = e.key(shift('P')).unwrap();
    assert!(cp_row.candidates.iter().any(|w| w == "CP值"));
    assert_eq!(e.key(Key::new(KeyKind::Tab)).unwrap().selected, Some(0));
    let exited = e.key(Key::new(KeyKind::Down)).unwrap();
    assert!(exited.selected.is_none(), "Down should exit passive row rather than snapping to 0");
    assert_eq!(exited.candidates, cp_row.candidates);
    let reentered = e.key(Key::new(KeyKind::Down)).unwrap();
    assert_eq!(reentered.selected, Some(0));
    e.reset(ResetMode::Discard);

    // - Promoted mixed words (`prvi` zero-decoded path & `simka` valid-prefix path) survive Shift+<letter>, set_ascii(1), and reset(CommitFinished).
    let prvi = typ(&mut e, "prvi");
    assert_eq!(prvi.preedit, "PR值");
    let shifted = e.key(shift('M')).unwrap();
    assert_eq!(shifted.preedit, "PR值M");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().preedit, "PR值M");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "PR值M");

    assert_eq!(typ(&mut e, "prvi").preedit, "PR值");
    let ascii_on = e.set_ascii(true).unwrap();
    assert_eq!(ascii_on.preedit, "PR值");
    let ascii_m = typ(&mut e, "m");
    assert_eq!(ascii_m.preedit, "PR值m");
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "PR值m");
    e.set_ascii(false).unwrap();

    assert_eq!(typ(&mut e, "prvi").preedit, "PR值");
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "PR值");

    let simka = typ(&mut e, "simka");
    assert_eq!(simka.preedit, "SIM卡");
    let simka_m = e.key(shift('M')).unwrap();
    assert_eq!(simka_m.preedit, "SIM卡M");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().preedit, "SIM卡M");
    assert_eq!(e.key(Key::new(KeyKind::Space)).unwrap().commit, "SIM卡M");

    assert_eq!(typ(&mut e, "simka").preedit, "SIM卡");
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "SIM卡");
}

#[test]
fn punct_layout_3_keys_half_punct_and_schemes_in_flypy() {
    const SHIFT_KEYS: [(char, &str); 21] = [
        ('`', "～"), ('1', "！"), ('2', "＠"), ('3', "＃"), ('4', "＄"), ('5', "％"), ('6', "\u{2026}\u{2026}"),
        ('7', "＆"), ('8', "＊"), ('9', "（"), ('0', "）"), ('-', "\u{2014}\u{2014}"), ('=', "＋"), ('[', "『"),
        (']', "』"), ('\\', "｜"), (';', "："), ('\'', "\u{FF02}"), (',', "《"), ('.', "》"), ('/', "？"),
    ];
    const PLAIN_KEYS: [(char, &str); 8] = [
        (',', "，"), ('.', "。"), (';', "；"), ('/', "／"),
        ('[', "「"), (']', "」"), ('\\', "、"), ('\'', "、"),
    ];

    for scheme in [0u32, 2] {
        for (ch, want) in SHIFT_KEYS {
            let mut e = flypy();
            e.set_key_scheme(scheme).unwrap();
            e.set_punct_layout(3).unwrap();
            let o = e.key(shift(ch)).unwrap();
            assert!(o.handled && o.commit == want && o.preedit.is_empty(), "scheme {scheme} empty Shift+{ch}: got {:?}", o.commit);

            typ(&mut e, "nihk");
            let o = e.key(shift(ch)).unwrap();
            assert!(o.handled && o.commit == format!("你好{want}") && o.preedit.is_empty(), "scheme {scheme} comp Shift+{ch}");
        }
        for (ch, want) in PLAIN_KEYS {
            let mut e = flypy();
            e.set_key_scheme(scheme).unwrap();
            e.set_punct_layout(3).unwrap();
            let o = e.key(plain(ch)).unwrap();
            assert!(o.handled && o.commit == want && o.preedit.is_empty(), "scheme {scheme} empty {ch}");

            typ(&mut e, "nihk");
            let o = e.key(plain(ch)).unwrap();
            assert!(o.handled && o.commit == format!("你好{want}") && o.preedit.is_empty(), "scheme {scheme} comp {ch}");
        }
        // Plain '`' opens the punctuation leader when half_punct bit 21 is off, then '`' + '`' commits '·'.
        let mut e = flypy();
        e.set_key_scheme(scheme).unwrap();
        e.set_punct_layout(3).unwrap();
        let lead = e.key(plain('`')).unwrap();
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "`");
        let o = e.key(plain('`')).unwrap();
        assert!(o.handled && o.commit == "·" && o.preedit.is_empty(), "scheme {scheme} empty ` + `");

        typ(&mut e, "nihk");
        let lead = e.key(plain('`')).unwrap();
        assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "你好`");
        let o = e.key(plain('`')).unwrap();
        assert!(o.handled && o.commit == "你好·" && o.preedit.is_empty(), "scheme {scheme} comp ` + `");
        // Plain '-' / '=' pass through on empty and page candidates while composing; Ctrl+\ gives 、.
        let mut e = flypy();
        e.set_key_scheme(scheme).unwrap();
        e.set_punct_layout(3).unwrap();
        assert!(!e.key(plain('-')).unwrap().handled);
        assert!(!e.key(plain('=')).unwrap().handled);
        let cbs = e.key(Key::ch('\\', MOD_CONTROL)).unwrap();
        assert!(cbs.handled && cbs.commit == "、");
        typ(&mut e, "nihk");
        let paged = e.key(plain('=')).unwrap();
        assert!(paged.handled && paged.commit.is_empty() && !paged.preedit.is_empty());
        let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    }

    // key_scheme == 1 keeps MS behavior even when punct_layout == 3 is stored.
    let mut ms = flypy();
    ms.set_key_scheme(1).unwrap();
    ms.set_punct_layout(3).unwrap();
    assert!(!ms.key(shift(',')).unwrap().handled);
    assert!(!ms.key(shift('6')).unwrap().handled);
    assert!(!ms.key(shift('-')).unwrap().handled);
    assert!(!ms.key(plain('\'')).unwrap().handled);
    typ(&mut ms, "nihk");
    assert_eq!(ms.key(shift(',')).unwrap().commit, "你好<");
    typ(&mut ms, "nihk");
    assert_eq!(ms.key(shift('6')).unwrap().commit, "你好^");
    typ(&mut ms, "nihk");
    assert_eq!(ms.key(shift('-')).unwrap().commit, "你好_");

    // half_punct_mask overrides layout 3 with single ASCII characters (even for …… and ——).
    let mut hp = flypy();
    hp.set_punct_layout(3).unwrap();
    hp.set_half_punct(HALF_PUNCT_ALL_MASK).unwrap();
    for (key, ascii) in [
        (shift('6'), "^"),
        (shift('-'), "_"),
        (shift(','), "<"),
        (shift('.'), ">"),
        (shift('\''), "\""),
        (plain('\\'), "\\"),
        (plain('\''), "'"),
        (plain('`'), "`"),
    ] {
        let o = hp.key(key).unwrap();
        assert!(o.handled && o.commit == ascii, "all-mask {ascii}");
        typ(&mut hp, "nihk");
        let o = hp.key(key).unwrap();
        assert_eq!(o.commit, format!("你好{ascii}"));
    }
    // Bit 22 (`=`) stays inactive in Flypy.
    assert!(!hp.key(plain('=')).unwrap().handled);

    // Default mask splits: Shift+6/^ and Shift+-/_ give single ASCII, while Shift+,/. Shift+' and plain '/\ give layout 3.
    let mut def_hp = flypy();
    def_hp.set_punct_layout(3).unwrap();
    def_hp.set_half_punct(HALF_PUNCT_DEFAULT_MASK).unwrap();
    assert_eq!(def_hp.key(shift('6')).unwrap().commit, "^");
    assert_eq!(def_hp.key(shift('-')).unwrap().commit, "_");
    assert_eq!(def_hp.key(shift(',')).unwrap().commit, "《");
    assert_eq!(def_hp.key(shift('.')).unwrap().commit, "》");
    assert_eq!(def_hp.key(shift('\'')).unwrap().commit, "\u{FF02}");
    assert_eq!(def_hp.key(plain('\'')).unwrap().commit, "、");
    assert_eq!(def_hp.key(plain('\\')).unwrap().commit, "、");

    // Rule 1o and set_ctrl_punct stay intact under punct_layout = 3.
    let mut opt_e = flypy();
    opt_e.set_punct_layout(3).unwrap();
    opt_e.set_ctrl_punct(true).unwrap();
    assert_eq!(opt_e.key(Key::ch('6', MOD_OPTION | MOD_SHIFT)).unwrap().commit, "＾");
    assert_eq!(opt_e.key(Key::ch(',', MOD_CONTROL)).unwrap().commit, "，");

    // Switching key_scheme 0 -> 1 while a candidate window is open preserves latched !ms -> layout 3.
    let mut latched = flypy();
    latched.set_key_scheme(0).unwrap();
    latched.set_punct_layout(3).unwrap();
    typ(&mut latched, "nihk");
    latched.set_key_scheme(1).unwrap();
    assert_eq!(latched.key(shift(',')).unwrap().commit, "你好《");
    latched.set_key_scheme(0).unwrap();
    typ(&mut latched, "nihk");
    latched.set_key_scheme(1).unwrap();
    let lead = latched.key(plain('`')).unwrap();
    assert!(lead.handled && lead.commit.is_empty() && lead.preedit == "你好`");
    assert_eq!(latched.key(plain('`')).unwrap().commit, "你好·");
}

#[test]
fn flypy_scheme_1_backtick_leader_matrix_and_states() {
    const MS_PLAIN: [(char, &str); 21] = [
        ('`', "‵"), ('1', "１"), ('2', "２"), ('3', "３"), ('4', "４"), ('5', "５"),
        ('6', "６"), ('7', "７"), ('8', "８"), ('9', "９"), ('0', "０"), ('-', "－"),
        ('=', "＝"), ('[', "［"), (']', "］"), ('\\', "＼"), (';', "；"), ('\'', "、"),
        (',', "，"), ('.', "。"), ('/', "／"),
    ];
    const MS_SHIFT: [(char, &str); 21] = [
        ('`', "～"), ('1', "！"), ('2', "＠"), ('3', "＃"), ('4', "＄"), ('5', "％"),
        ('6', "︿"), ('7', "＆"), ('8', "＊"), ('9', "（"), ('0', "）"), ('-', "＿"),
        ('=', "＋"), ('[', "｛"), (']', "｝"), ('\\', "｜"), (';', "："), ('\'', "＂"),
        (',', "＜"), ('.', "＞"), ('/', "？"),
    ];
    let has_alts = |mark: &str| matches!(mark, "［" | "］" | "；" | "、" | "，" | "。" | "｛" | "｝" | "：");

    // All 42 follow-up keys on both empty and composing states.
    for (is_shift, table) in [(false, &MS_PLAIN[..]), (true, &MS_SHIFT[..])] {
        for &(ch, want) in table {
            for composing in [false, true] {
                let mut e = flypy();
                e.set_key_scheme(1).unwrap();
                e.set_half_punct(HALF_PUNCT_ALL_MASK).unwrap();
                let prefix = if composing {
                    typ(&mut e, "nihk");
                    "你好"
                } else {
                    ""
                };
                let prefix_u16 = prefix.encode_utf16().count() as u32;
                let lead = e.key(plain('`')).unwrap();
                assert!(lead.handled && lead.commit.is_empty() && lead.preedit == format!("{prefix}`"));
                assert!(lead.candidates.is_empty() && lead.selected.is_none());
                assert_eq!((lead.active_span_utf16_start, lead.active_span_utf16_len), (prefix_u16, 1));

                let k = if is_shift { shift(ch) } else { plain(ch) };
                let out = e.key(k).unwrap();
                assert!(out.handled, "shift={is_shift} ch={ch} comp={composing}");
                if has_alts(want) {
                    assert!(out.commit.is_empty(), "multi-entry {want} opens window instead of committing");
                    assert_eq!(out.preedit, format!("{prefix}{want}"));
                    assert_eq!(out.candidates.first().map(String::as_str), Some(want));
                    assert!(out.candidates.len() > 1);
                    assert_eq!(out.selected, Some(0));
                    assert_eq!((out.active_span_utf16_start, out.active_span_utf16_len), (prefix_u16, 1));
                    let chosen = e.key(Key::new(KeyKind::Space)).unwrap();
                    assert!(chosen.handled && chosen.commit == format!("{prefix}{want}") && chosen.preedit.is_empty());
                } else {
                    assert_eq!(out.commit, format!("{prefix}{want}"), "single-entry {want}");
                    assert!(out.preedit.is_empty() && out.candidates.is_empty());
                }
            }
        }
    }

    // Canceling leader (Esc / Backspace) restores empty or underlying nihk composition + candidates intact.
    for cancel in [KeyKind::Esc, KeyKind::Backspace] {
        let mut empty = flypy();
        empty.set_key_scheme(1).unwrap();
        let _ = empty.key(plain('`')).unwrap();
        let out = empty.key(Key::new(cancel)).unwrap();
        assert!(out.handled && out.preedit.is_empty() && out.commit.is_empty() && out.candidates.is_empty());

        let mut comp = flypy();
        comp.set_key_scheme(1).unwrap();
        let before = typ(&mut comp, "nihk");
        let _ = comp.key(plain('`')).unwrap();
        let out = comp.key(Key::new(cancel)).unwrap();
        assert!(out.handled && out.commit.is_empty());
        assert_eq!(out.preedit, before.preedit);
        assert_eq!(out.candidates, before.candidates);
        assert_eq!(out.selected, before.selected);
    }

    // Enter / Shift+Enter in Leader commits [prefix] + '`'.
    for m in [0u32, MOD_SHIFT] {
        let mut e = flypy();
        e.set_key_scheme(1).unwrap();
        let _ = e.key(plain('`')).unwrap();
        let o = e.key(Key { modifiers: m, ..Key::new(KeyKind::Enter) }).unwrap();
        assert!(o.handled && o.commit == "`" && o.preedit.is_empty());

        typ(&mut e, "nihk");
        let _ = e.key(plain('`')).unwrap();
        let o = e.key(Key { modifiers: m, ..Key::new(KeyKind::Enter) }).unwrap();
        assert!(o.handled && o.commit == "你好`" && o.preedit.is_empty());
    }

    // Open English run settles into confirmed token before entering Leader; Esc restores run token.
    let mut en = flypy();
    en.set_english(true).unwrap();
    en.set_key_scheme(1).unwrap();
    let _ = en.key(shift('A')).unwrap();
    let lead = en.key(plain('`')).unwrap();
    assert_eq!(lead.preedit, "A`");
    let esc = en.key(Key::new(KeyKind::Esc)).unwrap();
    assert_eq!(esc.preedit, "A");
    let _ = en.key(plain('`')).unwrap();
    let done = en.key(plain('1')).unwrap();
    assert_eq!(done.commit, "A１");

    // Rule 1m, Rule 1o, Rule 1, keypad, and page/pick behavior inside Leader & Window.
    let mut e = flypy();
    e.set_key_scheme(1).unwrap();
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    // Keypad keys are eaten in Leader without dropping Leader.
    let kp = e.key(Key::keypad('1', 0)).unwrap();
    assert!(kp.handled && kp.commit.is_empty() && kp.preedit == "你好`");
    // Rule 1o eaten without dropping Leader.
    let opt = e.key(Key::ch('1', MOD_OPTION)).unwrap();
    assert!(opt.handled && opt.commit.is_empty() && opt.preedit == "你好`");
    // Rule 1 passes through without dropping Leader.
    let caps = e.key(Key::ch('a', MOD_CAPSLOCK)).unwrap();
    assert!(!caps.handled && caps.commit.is_empty());
    let ctrl_a = e.key(Key::ch('a', MOD_CONTROL)).unwrap();
    assert!(!ctrl_a.handled && ctrl_a.commit.is_empty());
    // pick / page in Leader do not select or mutate.
    assert!(e.pick(0).unwrap().is_none());
    assert!(!e.page(1).unwrap().unwrap().handled);
    // Rule 1m drops Leader and commits composition + mark.
    let r1m = e.key(Key::ch(',', MOD_CONTROL)).unwrap();
    assert_eq!(r1m.commit, "你好，");
    assert!(r1m.preedit.is_empty());

    // Inside Window: Rule 1o & Rule 1 preserve window; keypad '2' picks 2nd MS_DEFAULT_PUNCT item; Rule 1m drops window.
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    let win = e.key(plain('[')).unwrap();
    assert_eq!(win.candidates[0], "［");
    assert_eq!(win.candidates[1], "「");
    assert!(e.key(Key::ch('6', MOD_OPTION | MOD_SHIFT)).unwrap().handled);
    assert!(!e.key(Key::ch('a', MOD_CAPSLOCK)).unwrap().handled);
    let kp_pick = e.key(Key::keypad('2', 0)).unwrap();
    assert_eq!(kp_pick.commit, "你好「");
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    let _ = e.key(plain('[')).unwrap();
    assert_eq!(e.key(Key::ch('1', MOD_CONTROL | MOD_SHIFT)).unwrap().commit, "你好！");

    // State lifecycle: set_ascii(true), set_key_scheme switches, and ResetMode::{Commit,CommitFinished,Discard}.
    let _ = e.key(plain('`')).unwrap();
    let asc = e.set_ascii(true).unwrap();
    assert!(asc.preedit.is_empty() && asc.commit.is_empty());
    e.set_ascii(false).unwrap();
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    e.set_key_scheme(0).unwrap();
    let after_sw = e.key(Key::new(KeyKind::Esc)).unwrap();
    assert!(after_sw.preedit.is_empty(), "switching scheme dropped Leader so Esc cleared nihk");

    // Window stays latched to ms=true after set_key_scheme(0).
    e.set_key_scheme(1).unwrap();
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    let _ = e.key(plain('[')).unwrap();
    e.set_key_scheme(0).unwrap();
    let sh_enter = e.key(Key { modifiers: MOD_SHIFT, ..Key::new(KeyKind::Enter) }).unwrap();
    assert_eq!(sh_enter.preedit, "你好", "latched ms=true Window closes on Shift+Enter rather than committing");
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // ResetMode handling.
    e.set_key_scheme(1).unwrap();
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    assert_eq!(e.reset(ResetMode::Commit).commit, "你好`");
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    let _ = e.key(plain('[')).unwrap();
    assert_eq!(e.reset(ResetMode::Commit).commit, "你好［");
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    let _ = e.key(plain('[')).unwrap();
    assert_eq!(e.reset(ResetMode::CommitFinished).commit, "你好");
    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    assert!(e.reset(ResetMode::Discard).commit.is_empty());

    // MS_DEFAULT_PUNCT never leaks into key_scheme == 0 (via ` + `;` under custom scheme where `;` -> `；` has no DEFAULT_PUNCT entry).
    let mut mac = flypy();
    mac.set_key_scheme(0).unwrap();
    let _ = mac.key(plain('`')).unwrap();
    let o = mac.key(plain(';')).unwrap();
    assert_eq!(o.commit, "；", "scheme 0 must not open MS_DEFAULT_PUNCT for ；");
}

#[test]
fn flypy_punctuation_candidate_window_tables_navigation_and_half_punct() {
    // 1. Key scheme 0 DEFAULT_PUNCT, Ctrl+\, single-entry immediate commit.
    let mut e = flypy();
    let _ = e.key(plain('`')).unwrap();
    let win = e.key(plain(',')).unwrap();
    assert_eq!(win.candidates, ["，", "〈", "《", "︿", "︽"]);
    let picked = e.key(plain('3')).unwrap();
    assert_eq!(picked.commit, "《");

    // Ctrl+\ commits 、 immediately from both Leader and Window under scheme 0; ` + \ opens ["、", "＼", "／"].
    let _ = e.key(plain('`')).unwrap();
    let cbs_leader = e.key(Key::ch('\\', MOD_CONTROL)).unwrap();
    assert!(cbs_leader.handled && cbs_leader.commit == "、" && cbs_leader.preedit.is_empty());

    let _ = e.key(plain('`')).unwrap();
    let _ = e.key(plain(',')).unwrap();
    let cbs_win = e.key(Key::ch('\\', MOD_CONTROL)).unwrap();
    assert!(cbs_win.handled && cbs_win.commit == "、" && cbs_win.preedit.is_empty());

    let _ = e.key(plain('`')).unwrap();
    let bs_win = e.key(plain('\\')).unwrap();
    assert_eq!(bs_win.candidates, ["、", "＼", "／"]);
    let _ = e.key(Key::new(KeyKind::Esc)).unwrap();

    // Stray letters / '0' in an open Window are eaten without closing it (both schemes 0 and 1); scheme 0 -> 1/2 drops Leader.
    for scheme in [0u32, 1] {
        e.set_key_scheme(scheme).unwrap();
        let _ = e.key(plain('`')).unwrap();
        let _ = e.key(plain(',')).unwrap();
        let eat_a = e.key(plain('a')).unwrap();
        assert!(eat_a.handled && eat_a.commit.is_empty() && !eat_a.candidates.is_empty(), "scheme {scheme} letter eaten in Window");
        let eat_0 = e.key(plain('0')).unwrap();
        assert!(eat_0.handled && eat_0.commit.is_empty() && !eat_0.candidates.is_empty(), "scheme {scheme} '0' eaten in Window");
        let _ = e.key(Key::new(KeyKind::Esc)).unwrap();
    }
    e.set_key_scheme(0).unwrap();
    for target_scheme in [1u32, 2] {
        typ(&mut e, "nihk");
        let _ = e.key(plain('`')).unwrap();
        e.set_key_scheme(target_scheme).unwrap();
        assert!(e.key(Key::new(KeyKind::Esc)).unwrap().preedit.is_empty(), "switching scheme 0->{target_scheme} drops Leader");
        e.set_key_scheme(0).unwrap();
    }

    let _ = e.key(plain('`')).unwrap();
    let excl = e.key(shift('1')).unwrap();
    assert_eq!(excl.commit, "！");

    // 2. Custom set_punctuation (……, ——, 《》, 【】 and >9 items) + paging + nav + horizontal/vertical grids + Shift+Enter/Cmd+BS/Option+BS.
    let custom = "，\t、\t《\t︿\t︽\t¹\t²\t³\t⁴\t⁵\t⁶\t⁷\n\
                  。\t．\t……\t⋯⋯\n\
                  、\t——\t—\n\
                  「\t『\t【\t】\t《\t》\n";
    assert!(e.set_punctuation(custom));
    e.set_candidate_vertical(true).unwrap();

    typ(&mut e, "nihk");
    let _ = e.key(plain('`')).unwrap();
    let dot_win = e.key(plain('.')).unwrap();
    assert!(dot_win.candidates.contains(&"\u{2026}\u{2026}".to_string()));
    assert_eq!(e.key(Key::new(KeyKind::Down)).unwrap().selected, Some(1));
    // Cmd+Backspace in Window is an eaten no-op and preserves window + Chinese state.
    let cmd_bs = e.key(Key { modifiers: MOD_COMMAND, ..Key::new(KeyKind::Backspace) }).unwrap();
    assert!(cmd_bs.handled && cmd_bs.preedit == "你好。" && cmd_bs.selected == Some(1));
    // Option+Backspace in scheme 0 cancels Window and restores nihk.
    let opt_bs = e.key(Key { modifiers: MOD_OPTION, ..Key::new(KeyKind::Backspace) }).unwrap();
    assert!(opt_bs.handled && opt_bs.preedit == "你好" && opt_bs.candidates[0] == "你好");

    // Multi-page >9 items: '-', '=', PageDown/PageUp, Engine::page, Engine::pick.
    let _ = e.key(plain('`')).unwrap();
    let p0 = e.key(plain(',')).unwrap();
    assert_eq!(p0.total as usize, 12);
    assert_eq!(p0.first, 0);
    assert_eq!(p0.candidates.len(), PAGE_SIZE);
    let p1 = e.key(Key::new(KeyKind::PageDown)).unwrap();
    assert_eq!(p1.first, 3);
    assert_eq!(p1.candidates.len(), PAGE_SIZE);
    let p0_back = e.key(Key::new(KeyKind::PageUp)).unwrap();
    assert_eq!(p0_back.first, 0);
    assert_eq!(e.key(plain('=')).unwrap().first, 3);
    assert_eq!(e.key(plain('-')).unwrap().first, 0);
    assert!(e.page(2).unwrap().is_none());
    assert_eq!(e.page(1).unwrap().unwrap().first, 3);
    assert!(e.pick(9).unwrap().is_none());
    let picked = e.pick(1).unwrap().unwrap();
    assert_eq!(picked.commit, "你好︽");

    // Horizontal mode: PageDown passes through; Down expands 5x9 grid and second Down moves to row 2; Shift+Enter in !ms confirms highlighted item.
    e.set_candidate_vertical(false).unwrap();
    let _ = e.key(plain('`')).unwrap();
    let _ = e.key(plain(',')).unwrap();
    assert!(!e.key(Key::new(KeyKind::PageDown)).unwrap().handled);
    let exp = e.key(Key::new(KeyKind::Down)).unwrap();
    assert_eq!(exp.columns, PAGE_SIZE as u32);
    let moved = e.key(Key::new(KeyKind::Down)).unwrap();
    assert_eq!(moved.selected, Some(PAGE_SIZE));
    let sh_enter = e.key(Key { modifiers: MOD_SHIFT, ..Key::new(KeyKind::Enter) }).unwrap();
    assert!(sh_enter.handled && sh_enter.commit == "⁵");

    // Vertical 3x9 expansion and End navigation under ms=true.
    let big = "［\t「\t『\t【\t】\t《\t》\t（\t）\t〔\t〕\t｛\t｝\t〈\t〉\t〖\t〗\t～\t！\t？\t；\t：\t、\t。\t，\t…\t—\t·\t‧\n";
    let mut ms = flypy();
    ms.set_key_scheme(1).unwrap();
    ms.set_candidate_vertical(true).unwrap();
    ms.set_vertical_expand(true).unwrap();
    assert!(ms.set_punctuation(big));
    let _ = ms.key(plain('`')).unwrap();
    let w = ms.key(plain('[')).unwrap();
    assert_eq!(w.vertical, 1);
    let expanded = ms.key(Key::new(KeyKind::Tab)).unwrap();
    assert_eq!(expanded.columns, 3);
    let end = ms.key(Key::new(KeyKind::End)).unwrap();
    assert_eq!(end.selected, Some((end.total - 1 - end.first) as usize));
    let _ = ms.key(Key::new(KeyKind::Esc)).unwrap();

    // 3. Key scheme 2 + punct_layout 2 uses CHEWING_DOWN_ROWS.
    let mut s2 = flypy();
    s2.set_key_scheme(2).unwrap();
    s2.set_punct_layout(2).unwrap();
    let _ = s2.key(plain('`')).unwrap();
    assert_eq!(s2.key(plain('[')).unwrap().candidates, ["「", "『", "《", "〈", "【", "〔"]);
    let _ = s2.key(Key::new(KeyKind::Esc)).unwrap();
    let _ = s2.key(plain('`')).unwrap();
    assert_eq!(s2.key(plain('\'')).unwrap().candidates, ["、", "＂", "＇", "…", "‥"]);
    let _ = s2.key(Key::new(KeyKind::Esc)).unwrap();

    // 4. half_punct bit 21 & half_punct_full under schemes 0 and 2.
    for scheme in [0u32, 2] {
        let mut hp = flypy();
        hp.set_key_scheme(scheme).unwrap();
        hp.set_half_punct(1 << 21).unwrap();
        assert_eq!(hp.key(plain('`')).unwrap().commit, "`");
        typ(&mut hp, "nihk");
        assert_eq!(hp.key(plain('`')).unwrap().commit, "你好`");

        hp.set_half_punct(HALF_PUNCT_DEFAULT_MASK).unwrap();
        assert_eq!(hp.key(plain('`')).unwrap().commit, "`");

        // Bit 21 OFF + other bits ON: '`' opens leader, follow-up expands half_punct_full.
        hp.set_half_punct(HALF_PUNCT_ALL_MASK & !(1 << 21)).unwrap();
        hp.set_punct_layout(3).unwrap();
        let _ = hp.key(plain('`')).unwrap();
        assert_eq!(hp.key(shift('6')).unwrap().candidates, ["^", "\u{2026}\u{2026}", "＾"]);
        let _ = hp.key(Key::new(KeyKind::Esc)).unwrap();
        let _ = hp.key(plain('`')).unwrap();
        assert_eq!(hp.key(shift('-')).unwrap().candidates, ["_", "\u{2014}\u{2014}", "＿"]);
        let _ = hp.key(Key::new(KeyKind::Esc)).unwrap();
        let _ = hp.key(plain('`')).unwrap();
        let brk = hp.key(plain('[')).unwrap();
        assert_eq!(&brk.candidates[..3], ["[", "「", "［"]);
        let _ = hp.key(Key::new(KeyKind::Esc)).unwrap();

        hp.set_punct_layout(0).unwrap();
        let _ = hp.key(plain('`')).unwrap();
        assert_eq!(hp.key(shift(',')).unwrap().candidates, ["<", "，", "＜", "〈", "《", "︿", "︽"]);
        let _ = hp.key(Key::new(KeyKind::Esc)).unwrap();
    }

    // 5. apply_rerank returns Ok(None) while PunctPopup Leader or Window is open (when tinylm.sjtl exists).
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tinylm = root.join("data/lm/tinylm.sjtl");
    if tinylm.exists() {
        let mut base = Engine::new(&root.join("data/lexicon"), Layout::Flypy).unwrap();
        base.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        base.load_tinylm(&tinylm).unwrap();
        let shared = base.share().unwrap();
        let mut re = Engine::new_shared(&shared, Layout::Flypy, None).unwrap();
        re.set_rerank(true).unwrap();
        re.set_key_scheme(1).unwrap();
        let _ = typ(&mut re, "wodgyixwzlgoqu");
        let job = re.take_rerank_job().expect("pending Flypy rerank job");
        let _ = re.key(plain('`')).unwrap();
        let res = job.run();
        assert!(re.apply_rerank(res).unwrap().is_none(), "rerank must not overwrite open Leader");
    }
}

#[test]
fn punct_popup_vertical_expand_and_latched_half_punct_regressions() {
    // 1. Only key_scheme 1 vertical punctuation popups expand into 3 columns on Tab;
    //    key_scheme 0 and 2 stay single-column even with vertical_expand enabled.
    let custom_12 = "，\t①\t②\t③\t④\t⑤\t⑥\t⑦\t⑧\t⑨\t⑩\t⑪\n";
    for scheme in [0u32, 2] {
        let mut e = flypy();
        e.set_key_scheme(scheme).unwrap();
        e.set_candidate_vertical(true).unwrap();
        e.set_vertical_expand(true).unwrap();
        assert!(e.set_punctuation(custom_12));
        let _ = e.key(plain('`')).unwrap();
        let open = e.key(plain(',')).unwrap();
        assert_eq!(open.total, 12, "scheme {scheme} should open 12 comma candidates");
        assert_eq!(open.columns, 0);
        let after_tab = e.key(Key::new(KeyKind::Tab)).unwrap();
        assert_eq!(after_tab.columns, 0, "scheme {scheme} must not expand to 3 columns on Tab");
    }
    {
        let mut e = flypy();
        e.set_key_scheme(1).unwrap();
        e.set_candidate_vertical(true).unwrap();
        e.set_vertical_expand(true).unwrap();
        assert!(e.set_punctuation(custom_12));
        let _ = e.key(plain('`')).unwrap();
        let open = e.key(plain(',')).unwrap();
        assert_eq!(open.total, 12);
        let after_tab = e.key(Key::new(KeyKind::Tab)).unwrap();
        assert_eq!(after_tab.columns, 3, "scheme 1 vertical popup should still expand to 3 columns on Tab");
    }

    // 2. Flypy and Pinyin: switching key_scheme 0 -> 1 while Chinese candidates are open latches ms=false
    //    for the backtick leader and its half_punct_full lookup under punct_layout 3.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (name, layout, keys) in [("Flypy", Layout::Flypy, "nihk"), ("Pinyin", Layout::Pinyin, "nihao")] {
        let mut e = Engine::new(&root.join("data/lexicon"), layout).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        e.set_key_scheme(0).unwrap();
        e.set_punct_layout(3).unwrap();
        e.set_half_punct(1 << 6).unwrap();
        let comp = typ(&mut e, keys);
        assert!(!comp.candidates.is_empty(), "layout {name}: prerequisite Chinese candidates open");
        e.set_key_scheme(1).unwrap();
        let _ = e.key(plain('`')).unwrap();
        let popup = e.key(shift('6')).unwrap();
        assert_eq!(
            popup.candidates,
            ["^", "\u{2026}\u{2026}", "＾"],
            "layout {name}: half_punct_full must follow latched scheme (not live key_scheme 1)"
        );
    }
}

// ---------- docs/spec/english-mixed.md §4.2: an apostrophe in an open English run ----------

fn apos(scheme: u32, layout: u32) -> Engine {
    let mut e = flypy();
    e.set_english(true).unwrap();
    e.set_key_scheme(scheme).unwrap().unwrap();
    e.set_punct_layout(layout).unwrap().unwrap();
    e
}
/// Types `s`, an upper-case letter with Shift.
fn word(e: &mut Engine, s: &str) -> Output {
    s.chars().map(|c| e.key(if c.is_ascii_uppercase() { shift(c) } else { plain(c) }).unwrap()).last().unwrap()
}
fn press(e: &mut Engine, kind: KeyKind) -> Output {
    e.key(Key::new(kind)).unwrap()
}
/// The settings under which a plain `'` types `、`.
const PAUSE: [(u32, u32); 5] = [(0, 1), (2, 1), (0, 3), (2, 3), (2, 2)];
const HALF_APOSTROPHE: u32 = 1 << 26;

/// The premise of the list: it is what the key types behind a decoded word.
#[test]
fn flypy_apostrophe_settings_are_as_the_key_types_them() {
    for scheme in 0..3 {
        for layout in 0..4 {
            let mut e = apos(scheme, layout);
            typ(&mut e, "ni");
            let o = e.key(plain('\'')).unwrap();
            assert_eq!(o.commit == "你、", PAUSE.contains(&(scheme, layout)), "({scheme}, {layout}): {}", o.commit);
        }
    }
}

#[test]
fn flypy_a_contraction_is_one_word_under_every_setting() {
    for scheme in 0..3 {
        for layout in 0..4 {
            for (half, full_width) in [(0, false), (HALF_APOSTROPHE, false), (0, true)] {
                for text in ["Where's", "Don't", "I'm", "You're", "Rock'n'roll"] {
                    let mut e = apos(scheme, layout);
                    e.set_half_punct(half).unwrap().unwrap();
                    e.set_full_width(full_width).unwrap();
                    let at = format!("({scheme}, {layout}) half {half} full {full_width}");
                    let o = word(&mut e, text);
                    assert!(o.preedit == text && o.commit.is_empty(), "{at}: {} {}", o.preedit, o.commit);
                    assert_eq!(press(&mut e, KeyKind::Enter).commit, text, "{at}");
                }
            }
        }
    }
}

#[test]
fn flypy_where_the_apostrophe_is_a_pause_it_still_lists_words() {
    for (scheme, layout) in PAUSE {
        let at = format!("({scheme}, {layout})");
        let mut e = apos(scheme, layout);
        assert_eq!(word(&mut e, "Mac'Windows").preedit, "Mac、Windows", "{at}");
        assert_eq!(press(&mut e, KeyKind::Enter).commit, "Mac、Windows", "{at}");
        e.set_english_lower_first(true).unwrap();
        word(&mut e, "Mac'Windows");
        assert_eq!(press(&mut e, KeyKind::Enter).commit, "mac、windows", "{at}");
        e.set_english_lower_first(false).unwrap();

        // Space ends the run; Space again, Enter or `reset` sends it.
        word(&mut e, "API'");
        let o = press(&mut e, KeyKind::Space);
        assert!(o.preedit == "API、" && o.commit.is_empty(), "{at}: {} {}", o.preedit, o.commit);
        assert_eq!(press(&mut e, KeyKind::Space).commit, "API、", "{at}");
        word(&mut e, "API'");
        assert_eq!(press(&mut e, KeyKind::Enter).commit, "API、", "{at}");
        for mode in [ResetMode::Commit, ResetMode::CommitFinished] {
            word(&mut e, "API'");
            assert_eq!(e.reset(mode).commit, "API、", "{at}");
            word(&mut e, "Chatgpt'");
            assert_eq!(e.reset(mode).commit, "ChatGPT、", "{at}");
        }
        // Enter sends the keys of a settled word: they are without the apostrophe, which is the mark.
        word(&mut e, "Chatgpt'");
        assert_eq!(press(&mut e, KeyKind::Space).preedit, "ChatGPT、", "{at}");
        assert_eq!(press(&mut e, KeyKind::Enter).commit, "Chatgpt、", "{at}");
        word(&mut e, "Chatgpt'");
        press(&mut e, KeyKind::Space);
        assert_eq!(press(&mut e, KeyKind::Backspace).preedit, "ChatGPT", "{at}");
        assert_eq!(press(&mut e, KeyKind::Backspace).preedit, "Chatgp", "{at}");
        assert_eq!(word(&mut e, "t").preedit, "Chatgpt", "{at}");
        assert_eq!(press(&mut e, KeyKind::Enter).commit, "ChatGPT", "{at}");

        // A digit or `-` sends all in this key's output, and the next one is the App's.
        let o = word(&mut e, "API'1");
        assert!(o.handled && o.commit == "API、1" && o.preedit.is_empty(), "{at}: {}", o.commit);
        for _ in 0..2 {
            let o = e.key(plain('0')).unwrap();
            assert!(!o.handled && o.commit.is_empty(), "{at}");
        }
        let o = word(&mut e, "API'-");
        assert!(o.handled && o.commit == "API、-" && o.preedit.is_empty(), "{at}: {}", o.commit);
        word(&mut e, "API'");
        let o = e.key(Key { kind: KeyKind::Keypad, ch: '1', modifiers: 0 }).unwrap();
        assert!(o.handled && o.commit == "API、1" && o.preedit.is_empty(), "{at}: {}", o.commit);
        word(&mut e, "API'");
        let o = e.insert_symbol("！").unwrap().unwrap();
        assert!(o.commit == "API、！" && o.preedit.is_empty(), "{at}: {}", o.commit);

        // Half-width, the key types itself and stays.
        e.set_half_punct(HALF_APOSTROPHE).unwrap().unwrap();
        word(&mut e, "James'");
        assert_eq!(press(&mut e, KeyKind::Enter).commit, "James'", "{at}: half");
    }
}

#[test]
fn flypy_where_the_apostrophe_is_no_pause_it_stays() {
    for scheme in 0..3 {
        for layout in (0..4).filter(|&l| !PAUSE.contains(&(scheme, l))) {
            for text in ["O'Brien", "James'", "James'1"] {
                let mut e = apos(scheme, layout);
                assert_eq!(word(&mut e, text).preedit, text, "({scheme}, {layout})");
                assert_eq!(press(&mut e, KeyKind::Enter).commit, text, "({scheme}, {layout})");
                word(&mut e, text);
                assert_eq!(e.reset(ResetMode::Commit).commit, text, "({scheme}, {layout})");
            }
        }
    }
}

#[test]
fn flypy_an_apostrophe_word_is_deleted_whole() {
    let delete = Key { modifiers: MOD_OPTION, ..Key::new(KeyKind::Backspace) };
    for layout in [0, 1] {
        let mut e = apos(0, layout);
        typ(&mut e, "ni");
        word(&mut e, "Where's");
        assert_eq!(e.key(delete).unwrap().preedit, "你");
        // The room of a run, and what may stand before the apostrophe, are those of the Zhuyin layouts.
        let mut e = apos(0, layout);
        word(&mut e, &format!("A{}", "b".repeat(ENGLISH_RUN_MAX - 1)));
        assert!(!e.key(plain('\'')).unwrap().commit.is_empty(), "no room: the key is the mark");
        word(&mut e, "Win11");
        assert!(!e.key(plain('\'')).unwrap().commit.is_empty(), "behind a digit: the key is the mark");
    }
}
