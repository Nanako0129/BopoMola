//! Core `Engine::insert_symbol` acceptance tests (`WIN-PUNCT-KEYPAD-1` §2.3, §4(1), `[F5]`).
use core::digits::DigitTable;
use core::engine::*;
use core::learn::PUNCT_PREFIX;
use core::lm::{CappedLexicon, Lm};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

fn lex() -> Arc<Lexicon> {
    Arc::new(
        Lexicon::parse(
            "ㄋㄧˇ 你 -1.0\n\
             ㄋㄧˇ 擬 -2.0\n\
             ㄏㄠˇ 好 -1.0\n\
             ㄨㄛˇ 我 -1.0\n\
             ㄘㄜˋ 測 -1.0\n\
             ㄕˋ 試 -1.0\n\
             ㄅㄚ 八 -1.0\n",
        )
        .unwrap(),
    )
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

struct RealAssets {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
    digits: Arc<DigitTable>,
}

fn real_assets() -> &'static RealAssets {
    static S: OnceLock<RealAssets> = OnceLock::new();
    S.get_or_init(|| {
        let lm_file = root().join("data/lm/bigram.sjlm");
        let lm = Lm::load_indexed_for_profile(&lm_file, core::lm::LmIdxFrom::Beside, core::lm::Profile::Chat).unwrap();
        let dir = root().join("data/lexicon");
        let (lex, pack_text) = load_lexicon_packs(&dir, None).unwrap();
        let overlay = capping_overlay(&dir, &pack_text).unwrap();
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap());
        let digits = load_digit_table(&lex, &dir).expect("digits.tsv");
        RealAssets { lex, lm: Arc::new(lm), capped, digits }
    })
}

fn send_keys(e: &mut Engine, s: &str) -> Output {
    let mut last = None;
    for c in s.chars() {
        let k = if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) };
        last = Some(e.key(k).unwrap());
    }
    last.expect("non-empty key sequence")
}

#[test]
fn s0_direct_commit_clears_left_and_handles_emoji() {
    let a = real_assets();
    let mut e = Engine::with_lexicon(a.lex.clone(), Layout::Standard);
    e.set_lm(a.lm.clone(), a.capped.clone());
    // Set left context that biases next syllable, then verify S0 insert_symbol clears left context
    // (same decode as a fresh engine with empty left context).
    e.set_left_context("前面");
    let o = e.insert_symbol("，").unwrap().expect("valid comma");
    assert!(o.handled);
    assert_eq!(o.commit, "，");
    assert!(o.preedit.is_empty());

    let mut fresh = Engine::with_lexicon(a.lex.clone(), Layout::Standard);
    fresh.set_lm(a.lm.clone(), a.capped.clone());
    let o_after = send_keys(&mut e, "su3");
    let o_fresh = send_keys(&mut fresh, "su3");
    assert_eq!(o_after.preedit, o_fresh.preedit);
    let _ = e.reset(ResetMode::Discard);

    let o = e.insert_symbol("😀").unwrap().expect("valid surrogate-pair emoji");
    assert!(o.handled);
    assert_eq!(o.commit, "😀");
    assert!(o.preedit.is_empty());
}

#[test]
fn s1_drops_unfinished_zhuyin_and_s2_inserts_at_cursor_without_learning() {
    // S1: unfinished Zhuyin alone is dropped and symbol commits directly.
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    let o = send_keys(&mut e, "s"); // ㄋ
    assert_eq!(o.preedit, "ㄋ");
    let o = e.insert_symbol("！").unwrap().expect("valid symbol");
    assert!(o.handled);
    assert_eq!(o.commit, "！");
    assert!(o.preedit.is_empty());

    // S2: cursor in middle of composition inserts PUNCT_PREFIX token at cursor (never learned).
    let o = send_keys(&mut e, "su3cl3"); // 你好
    assert_eq!(o.preedit, "你好");
    let _ = e.key(Key::new(KeyKind::Left)).unwrap();
    let o = e.insert_symbol("、").unwrap().expect("valid symbol");
    assert!(o.handled);
    assert!(o.commit.is_empty());
    assert_eq!(o.preedit, "你、好");
    assert_eq!(o.cursor_utf16, 2);
    assert_eq!(e.syllables().get(1).and_then(|s| s.strip_prefix(PUNCT_PREFIX)), Some("、"));

    // S2 with trailing unfinished Zhuyin: unfinished tail is dropped and symbol inserted after finished syllables.
    let _ = e.reset(ResetMode::Discard);
    let o = send_keys(&mut e, "su3c"); // 你ㄏ
    assert_eq!(o.preedit, "你ㄏ");
    let o = e.insert_symbol("😀").unwrap().expect("valid emoji");
    assert!(o.handled && o.commit.is_empty());
    assert_eq!(o.preedit, "你😀");
    assert_eq!(o.cursor_utf16, 3); // 1 (你) + 2 (😀 UTF-16 surrogate pair)
}

#[test]
fn visible_drun_keeps_digits_drops_tail_and_clears_pred_pending() {
    let a = real_assets();
    let mut e = Engine::with_lexicon(a.lex.clone(), Layout::Standard);
    e.set_lm(a.lm.clone(), a.capped.clone());
    e.set_digit_table(Some(a.digits.clone()));
    e.set_english(true).unwrap();
    e.set_pred_async(true);

    // Type "測試" then digits "12" (visible digit run, m > 0) + unfinished Zhuyin tail "s" (not a digit, wait: '1','2','5' are digit-layer keys).
    // '1' (ㄅ), '2' (ㄉ), '5' (ㄓ): with digit layer active, typing "2026" shows digits; adding '1' after digits keeps visible digits.
    let _ = send_keys(&mut e, "hk4g4"); // 測試
    // Type digits that enter drun with visible digits (r.m > 0) and a non-digit Zhuyin tail? Wait: check drun state with '2','0','2','6' + '1':
    let o = send_keys(&mut e, "2026");
    assert!(o.preedit.contains("2026"), "expected visible digits in preedit, got {:?}", o.preedit);
    // Append '1' (ㄅ) which extends drun with an unfinished Zhuyin tail or another digit; let's also test with a 1-key unfinished tail '5' or '8'.
    let o = send_keys(&mut e, "1");
    let before = o.preedit.clone();
    assert!(before.contains("2026"), "visible digits stay before tail: {:?}", before);
    // Verify pred_pending can be true before insert_symbol, and MUST be false after.
    let o = e.insert_symbol("，").unwrap().expect("insert comma");
    assert!(o.handled);
    assert!(!e.pred_pending(), "insert_symbol must clear pred_pending even after drun settlement");
    assert!(o.preedit.contains("2026") && o.preedit.ends_with("，"), "visible digits preserved before symbol: {:?}", o.preedit);
    assert!(!o.preedit.contains('ㄅ'), "unfinished Zhuyin tail must be dropped: {:?}", o.preedit);
}

#[test]
fn pred_owed_is_cleared_by_insert_symbol() {
    let a = real_assets();
    let mut e = Engine::with_lexicon(a.lex.clone(), Layout::Standard);
    e.set_lm(a.lm.clone(), a.capped.clone());
    e.set_pred_async(true);

    let _ = send_keys(&mut e, "su3"); // 你 -> plans async prediction job
    assert!(e.pred_pending(), "pred_owed should be true after typing syllable with pred_async");
    let o = e.insert_symbol("。").unwrap().expect("insert period");
    assert!(o.handled);
    assert!(!e.pred_pending(), "insert_symbol must clear pred_owed / pred_pending");
    assert!(e.take_pred_job().is_none(), "no stale pred job may remain after insert_symbol");
    assert_eq!(o.preedit, "你。");
}

#[test]
fn overflow_with_english_run_and_drun_prepends_sent_without_dropping_chars() {
    // 1. Key scheme 0 (MAX_SYLLABLES = 128): (MAX_SYLLABLES - 1) syllables + open English run ("AB") -> insert_symbol settles run (reaches MAX_SYLLABLES -> commits leading into `sent`),
    //    then syls is empty -> returns `commit = format!("{sent}{sym}")` without dropping `sent`!
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    e.set_english(true).unwrap();
    for _ in 0..(MAX_SYLLABLES - 1) {
        let o = send_keys(&mut e, "su3");
        assert!(o.commit.is_empty());
    }
    assert_eq!(e.syllables().len(), MAX_SYLLABLES - 1);
    // Open English run with Shift+A, 'b'
    let _ = e.key(Key::ch('a', MOD_SHIFT)).unwrap();
    let _ = e.key(Key::ch('b', 0)).unwrap();
    let o = e.insert_symbol("！").unwrap().expect("insert at MAX_SYLLABLES overflow");
    assert!(o.handled);
    assert!(o.preedit.is_empty(), "scheme 0 MAX_SYLLABLES overflow empties preedit");
    assert!(o.commit.ends_with("Ab！") || o.commit.ends_with("AB！"), "commit must preserve run + sym: {:?}", o.commit);
    assert_eq!(o.commit.chars().filter(|&c| c == '你').count(), MAX_SYLLABLES - 1, "all syllables preserved in commit");

    // 2. Key scheme 1 (MS_MAX_SYLLABLES = 31): 31 syllables + open ASCII-mode English run ("ab") ->
    //    `end_run()` overflows 31 -> 32 (committing leading segment into `sent`), then `insert_token()` overflows
    //    31 -> 32 again (committing next leading segment), and `sent` is prepended before `o.commit` (zero dropped chars)!
    let mut e1 = Engine::with_lexicon(lex(), Layout::Standard);
    e1.set_key_scheme(1).unwrap();
    e1.set_english(true).unwrap();
    for _ in 0..MS_MAX_SYLLABLES {
        let o = send_keys(&mut e1, "su3");
        assert!(o.commit.is_empty());
    }
    assert_eq!(e1.syllables().len(), MS_MAX_SYLLABLES);
    e1.set_ascii(true).unwrap();
    let o_a = e1.key(Key::ch('a', 0)).unwrap();
    assert!(o_a.commit.is_empty(), "ASCII run stays open before insert_symbol");
    let o_b = e1.key(Key::ch('b', 0)).unwrap();
    assert!(o_b.commit.is_empty());
    let o = e1.insert_symbol("！").unwrap().expect("insert at MS_MAX_SYLLABLES overflow");
    assert!(o.handled);
    let total_ni = o.commit.chars().filter(|&c| c == '你').count() + o.preedit.chars().filter(|&c| c == '你').count();
    assert_eq!(total_ni, MS_MAX_SYLLABLES, "scheme 1 overflow must not drop any syllable (commit={:?}, preedit={:?})", o.commit, o.preedit);
    assert!(o.preedit.ends_with("ab！"), "settled run + symbol stay at end of preedit: {:?}", o.preedit);
    assert_eq!(o.commit.chars().count(), 2, "both end_run (sent) and insert_token overflow commits are preserved");

    // 3. Key scheme 0 with drun overflow at MAX_SYLLABLES: (MAX_SYLLABLES - 4) syllables + 4-digit visible drun ("2026") ->
    //    `digit_end(true)` emits 4 digits (reaches MAX_SYLLABLES -> commits into `sent`), then `syls` is empty so `format!("{sent}？")` preserves every unit!
    let a = real_assets();
    let mut ed = Engine::with_lexicon(a.lex.clone(), Layout::Standard);
    ed.set_lm(a.lm.clone(), a.capped.clone());
    ed.set_digit_table(Some(a.digits.clone()));
    ed.set_english(true).unwrap();
    for _ in 0..(MAX_SYLLABLES - 4) {
        let o = send_keys(&mut ed, "su3");
        assert!(o.commit.is_empty());
    }
    let o_d = send_keys(&mut ed, "2026");
    assert!(o_d.preedit.ends_with("2026"), "expected visible digits in drun before overflow, got {:?}", o_d.preedit);
    let o = ed.insert_symbol("？").unwrap().expect("drun overflow symbol");
    assert!(o.handled);
    let total_after = o.commit.chars().count() + o.preedit.chars().count();
    assert_eq!(total_after, MAX_SYLLABLES + 1, "drun overflow must preserve all units + sym (commit={:?}, preedit={:?})", o.commit, o.preedit);
    assert!(o.commit.ends_with("2026？") || o.preedit.ends_with("2026？"), "visible digits stay immediately before symbol");
    assert!(!ed.pred_pending());
}

#[test]
fn flypy_and_pinyin_commit_atomically_without_touching_syls() {
    let a = real_assets();
    for (name, layout) in [("Flypy", Layout::Flypy), ("Pinyin", Layout::Pinyin)] {
        let mut e = Engine::with_lexicon(a.lex.clone(), layout);
        e.set_lm(a.lm.clone(), a.capped.clone());

        // S0 direct commit
        let o = e.insert_symbol("，").unwrap().expect("S0");
        assert!(o.handled && o.commit == "，" && o.preedit.is_empty());
        assert!(e.syllables().is_empty());

        // Composing atomic commit: type "ni"
        let o = send_keys(&mut e, "ni");
        assert!(!o.preedit.is_empty());
        let o = e.insert_symbol("！").unwrap().expect("composing atomic");
        assert!(o.handled);
        assert!(o.preedit.is_empty(), "{name} must clear preedit after atomic commit");
        assert!(o.commit.ends_with('！') && o.commit.chars().count() >= 2, "{name} commit={:?}", o.commit);
        assert!(e.syllables().is_empty(), "{name} must never populate Zhuyin syls");
        assert!(!e.pred_pending());
    }
}

#[test]
fn invalid_symbols_are_rejected_without_changing_state() {
    let mut e = Engine::with_lexicon(lex(), Layout::Standard);
    let before = send_keys(&mut e, "su3");
    assert_eq!(before.preedit, "你");

    let bad = [
        "",
        "123456789",                  // 9 scalars (> 8)
        "😀😀😀😀😀😀😀😀😀",            // > 8 scalars & > 16 UTF-16 & > 32 UTF-8
        "\x00",                       // NUL (C0)
        "\n",                         // LF (C0)
        "\x7F",                       // DEL
        "\u{0085}",                   // NEL (C1)
        "\u{009F}",                   // C1 upper bound
        "\u{2028}",                   // Line Separator
        "\u{2029}",                   // Paragraph Separator
        "\u{202A}",                   // BiDi LRE
        "\u{202E}",                   // BiDi RLO
        "\u{2066}",                   // BiDi LRI
        "\u{2069}",                   // BiDi PDI
    ];
    for sym in bad {
        assert!(e.insert_symbol(sym).unwrap().is_none(), "must reject {sym:?}");
    }
    // State is completely unchanged after all rejections.
    let o = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, "你");
}
