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

#[test]
fn effective_fuzzy_strips_non_sound_bits_and_learning_forgets() {
    assert_eq!(effective_fuzzy_for(Layout::Flypy, FUZZY_ALL), FUZZY_SOUND);

    // Build a small in-memory SJLM0001 model so LM learning and fuzzy-sound rescue run end-to-end.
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
    let lm = Arc::new(core::lm::Lm::parse(&lm_bytes).unwrap());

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
