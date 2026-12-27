//! Right-hand numeric keypad (`KeyKind::Keypad = 16`, `NUMPAD-1`) integration tests across
//! Standard, ETen, Flypy, and Pinyin layouts, key schemes 0/1/2 (including `full_width`),
//! candidate/symbol/prediction windows, `drun`/`run`/`backtick_leader`, `MOD_SHIFT`, and `set_ascii`.
use core::digits::DigitTable;
use core::engine::*;
use core::lm::{CappedLexicon, Lm};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT")
        .map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}

struct Shared {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
    table: Arc<DigitTable>,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let lm_file = root().join("data/lm/bigram.sjlm");
        let lm = Lm::load_indexed_for_profile(&lm_file, core::lm::LmIdxFrom::Beside, core::lm::Profile::Chat).unwrap();
        let dir = root().join("data/lexicon");
        let (lex, pack_text) = load_lexicon_packs(&dir, None).unwrap();
        let overlay = capping_overlay(&dir, &pack_text).unwrap();
        let capped = if dir.join(PREDIDX_BIN_FILE).exists() {
            let core_cap = load_capped_core(&lex.core_view(), &dir, &lm, None).unwrap();
            Arc::new(CappedLexicon::layered(lex.clone(), Arc::new(core_cap), &lm, None).unwrap())
        } else {
            Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap())
        };
        let table = load_digit_table(&lex, &dir).expect("digits.tsv");
        Shared { lex, lm: Arc::new(lm), capped, table }
    })
}

fn eng(layout: Layout) -> Engine {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), layout);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_digit_table(Some(s.table.clone()));
    e.set_english(true).unwrap();
    e
}

fn type_str(e: &mut Engine, s: &str) -> Output {
    let mut last = Output {
        handled: false,
        commit: String::new(),
        preedit: String::new(),
        cursor_utf16: 0,
        candidates: Vec::new(),
        selected: None,
        columns: 0,
        first: 0,
        total: 0,
        vertical: 0,
        english_run_utf16_start: 0,
        english_run_utf16_len: 0,
        active_span_utf16_start: 0,
        active_span_utf16_len: 0,
        candidate_keys: 0,
        user_word_marking: false,
        user_word_result: None,
    };
    for c in s.chars() {
        let k = if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) };
        last = e.key(k).unwrap();
    }
    last
}

#[test]
fn empty_and_rule1_modifiers_pass_through_all_layouts() {
    let all_kp = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.', '+', '-', '*', '/', '='];
    for layout in [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin] {
        let mut e = eng(layout);
        for &c in &all_kp {
            let o = e.key(Key::keypad(c, 0)).unwrap();
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "empty passthrough {c}");
            let o = e.key(Key::keypad(c, MOD_SHIFT)).unwrap();
            assert!(!o.handled && o.commit.is_empty() && o.preedit.is_empty(), "empty shift passthrough {c}");
        }
        // Compose something, then check Rule 1 modifiers pass through untouched.
        match layout {
            Layout::Standard => { type_str(&mut e, "hk4"); }
            Layout::Eten => { type_str(&mut e, "h'4"); }
            Layout::Flypy | Layout::Pinyin => { type_str(&mut e, "ce"); }
        }
        for mods in [MOD_CONTROL, MOD_OPTION, MOD_COMMAND, MOD_CAPSLOCK] {
            let o = e.key(Key::keypad('1', mods)).unwrap();
            assert!(!o.handled && o.commit.is_empty() && !o.preedit.is_empty(), "rule 1 mods={mods}");
        }
    }
}

#[test]
fn standard_and_eten_composing_in_underline_middle_and_unfinished() {
    // Standard: 測試 + keypad 1 2 3 . + - * / = stays inside underline and commits in order.
    let mut e = eng(Layout::Standard);
    let o = type_str(&mut e, "hk4g4");
    assert_eq!(o.preedit, "測試");
    for c in ['1', '2', '3', '.', '+', '-', '*', '/', '='] {
        let o = e.key(Key::keypad(c, 0)).unwrap();
        assert!(o.handled && o.commit.is_empty(), "composing keypad {c}");
    }
    let o = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(o.handled && o.commit == "測試123.+-*/=" && o.preedit.is_empty());

    // Cursor in middle: 你好 + Left + keypad 5 -> 你5好.
    type_str(&mut e, "su3cl3");
    e.key(Key::new(KeyKind::Left)).unwrap();
    let o = e.key(Key::keypad('5', 0)).unwrap();
    assert!(o.handled && o.preedit == "你5好" && o.commit.is_empty(), "got {:?}", o.preedit);
    let o = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, "你5好");

    // Unfinished Zhuyin alone (ㄘㄜ) + keypad 1 -> drops unfinished syllable and commits "1" (handled = true).
    let o = type_str(&mut e, "hk");
    assert_eq!(o.preedit, "ㄘㄜ");
    let o = e.key(Key::keypad('1', 0)).unwrap();
    assert!(o.handled && o.commit == "1" && o.preedit.is_empty());

    // ETen layout: ㄋㄧˇ (ne3) + keypad 8 stays in underline.
    let mut et = eng(Layout::Eten);
    let o = type_str(&mut et, "ne3");
    assert_eq!(o.preedit, "你");
    let o = et.key(Key::keypad('8', 0)).unwrap();
    assert!(o.handled && o.preedit == "你8" && o.commit.is_empty());
    let o = et.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, "你8");
}

#[test]
fn candidate_window_picks_and_non_digit_schemes() {
    // Scheme 0 (horizontal & vertical): 1-9 picks; 0/+ closes window and inserts literally.
    for vertical in [false, true] {
        let mut e = eng(Layout::Standard);
        e.set_candidate_vertical(vertical).unwrap();
        type_str(&mut e, "g4");
        let open = e.key(Key::new(KeyKind::Down)).unwrap();
        assert!(open.selected.is_some() && open.candidates.len() >= 2);
        let second = open.candidates[1].clone();
        let pick = e.key(Key::keypad('2', 0)).unwrap();
        assert!(pick.handled && pick.selected.is_none() && pick.preedit == second);

        // Reopen window and press keypad '0' -> closes window and inserts '0'.
        let open2 = e.key(Key::new(KeyKind::Down)).unwrap();
        assert!(open2.selected.is_some());
        let o = e.key(Key::keypad('0', 0)).unwrap();
        assert!(o.handled && o.selected.is_none() && o.preedit == format!("{second}0"));
    }

    // Scheme 1 (MS): horizontal AND vertical keep window open on keypad '0' / '+', while '2' picks.
    for vertical in [false, true] {
        let mut e = eng(Layout::Standard);
        e.set_key_scheme(1).unwrap();
        e.set_candidate_vertical(vertical).unwrap();
        type_str(&mut e, "g4");
        let open = e.key(Key::new(KeyKind::Down)).unwrap();
        assert!(open.selected.is_some() && open.candidates.len() >= 2);
        for c in ['0', '+', '.'] {
            let stay = e.key(Key::keypad(c, 0)).unwrap();
            assert!(stay.handled && stay.selected.is_some(), "scheme 1 vertical={vertical} keeps window on {c}");
        }
        let second = open.candidates[1].clone();
        let pick = e.key(Key::keypad('2', 0)).unwrap();
        assert!(pick.handled && pick.selected.is_none() && pick.preedit == second);
    }

    // Scheme 2 + full_width & symbol menu (use Engine::new so symbols.tsv is loaded).
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.set_key_scheme(2).unwrap();
    // Open symbol menu with backtick: keypad '1' picks first category/symbol; '0'/'+' and Shift+Keypad eaten.
    let sym = e.key(Key::ch('`', 0)).unwrap();
    assert!(sym.handled && sym.selected.is_some());
    for k in [Key::keypad('0', 0), Key::keypad('+', 0), Key::keypad('1', MOD_SHIFT)] {
        let stay = e.key(k).unwrap();
        assert!(stay.handled && stay.selected.is_some(), "symbol menu eats non-pick keypad");
    }
    let picked_sym = e.key(Key::keypad('1', 0)).unwrap();
    assert!(picked_sym.handled);
    e.reset(ResetMode::Discard);

    // Toggle full_width (Shift+Space) in scheme 2: composing keypad '1' inserts full-width '１'.
    let fw = e.key(Key::new(KeyKind::Space)).unwrap();
    assert!(!fw.handled);
    let _ = e.key(Key { kind: KeyKind::Space, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
    type_str(&mut e, "su3");
    let o = e.key(Key::keypad('1', 0)).unwrap();
    assert!(o.handled && o.preedit == "你１" && o.commit.is_empty(), "got {:?}", o.preedit);
}

#[test]
fn prediction_row_entered_and_post_commit_empty_and_shift_preserves_passive() {
    let mut e = eng(Layout::Standard);
    e.set_prediction(true).unwrap();

    // Composing with passive prediction row: Shift+Keypad preserves passive row and preedit.
    let o = type_str(&mut e, "su3"); // 你 -> synchronous passive prediction row
    assert!(!o.candidates.is_empty() && o.selected.is_none(), "expected passive prediction row");
    let after_shift = e.key(Key::keypad('1', MOD_SHIFT)).unwrap();
    assert!(
        after_shift.handled && after_shift.preedit == o.preedit && after_shift.commit.is_empty() && after_shift.candidates == o.candidates && after_shift.selected.is_none(),
        "Shift+Keypad must preserve passive prediction row"
    );
    // Enter prediction row with Tab: proves passive row was NOT wiped by Shift+Keypad!
    let entered = e.key(Key::new(KeyKind::Tab)).unwrap();
    assert!(entered.handled && entered.selected == Some(0) && !entered.candidates.is_empty(), "Shift+Keypad preserved passive pred row");
    // Keypad '1' picks item 0 from entered prediction row.
    let chosen = e.key(Key::keypad('1', 0)).unwrap();
    assert!(chosen.handled && chosen.selected.is_none());

    // Post-commit empty prediction row (`pred_sel` entered when composition is empty):
    // keypad '0' / '+' exits row with handled == true and clears stale pred.
    e.reset(ResetMode::Discard);
    type_str(&mut e, "su3");
    let committed = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(committed.commit, "你");
    let enter_post = e.key(Key::new(KeyKind::Tab)).unwrap();
    if enter_post.selected.is_some() {
        let exit_op = e.key(Key::keypad('+', 0)).unwrap();
        assert!(exit_op.handled && exit_op.selected.is_none() && exit_op.candidates.is_empty() && exit_op.preedit.is_empty() && exit_op.commit.is_empty());
    }
}

#[test]
fn backtick_leader_drun_and_english_run_interactions() {
    // Scheme 1 backtick_leader eats keypad without dropping composition (preedit shows trailing '`').
    let mut ms = eng(Layout::Standard);
    ms.set_key_scheme(1).unwrap();
    type_str(&mut ms, "hk4");
    let _ = ms.key(Key::ch('`', 0)).unwrap();
    let o = ms.key(Key::keypad('1', 0)).unwrap();
    assert!(o.handled && o.preedit == "測`" && o.commit.is_empty(), "got {:?}", o.preedit);
    // Backtick leader is still active: Esc closes it.
    let esc = ms.key(Key::new(KeyKind::Esc)).unwrap();
    assert!(esc.handled && esc.preedit == "測");

    // drun_is_s1() with empty syls: main-row '2' shows 'ㄉ', then keypad '1' drops 'ㄉ' and commits "1" (empty preedit).
    let mut e = eng(Layout::Standard);
    let d1 = e.key(Key::ch('2', 0)).unwrap();
    assert_eq!(d1.preedit, "ㄉ");
    let kp = e.key(Key::keypad('1', 0)).unwrap();
    assert!(kp.handled && kp.commit == "1" && kp.preedit.is_empty(), "drun_is_s1 empty syls commits keypad char");

    // drun_is_s1() with non-empty syls: 測試 + main-row '2' (shows 測試ㄉ) + keypad '1' -> preedit "測試1", commit "".
    type_str(&mut e, "hk4g4");
    let d2 = e.key(Key::ch('2', 0)).unwrap();
    assert!(d2.preedit.ends_with('ㄉ'));
    let kp2 = e.key(Key::keypad('1', 0)).unwrap();
    assert!(kp2.handled && kp2.preedit == "測試1" && kp2.commit.is_empty());

    // Shift+Keypad during open drun does NOT flush drun.
    e.reset(ResetMode::Discard);
    let _ = e.key(Key::ch('2', 0)).unwrap();
    let _ = e.key(Key::ch('0', 0)).unwrap();
    let before_shift = e.key(Key::keypad('1', MOD_SHIFT)).unwrap();
    assert!(before_shift.handled && before_shift.commit.is_empty());
    // Continue drun with '2' '6' -> 2026 still works cleanly.
    let _ = e.key(Key::ch('2', 0)).unwrap();
    let _ = e.key(Key::ch('6', 0)).unwrap();
    let done = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(done.commit, "2026");

    // Open English run: Shift+V + keypad '2' extends run (`V2`) and clears alphabetic prediction row;
    // Shift+V + keypad '+' settles run and inserts `+` (`V+`).
    let mut er = eng(Layout::Standard);
    er.set_prediction(true).unwrap();
    let v = er.key(Key::ch('v', MOD_SHIFT)).unwrap();
    assert_eq!(v.preedit, "V");
    // Shift+Keypad while run is open: no-op, run preserved.
    let sk = er.key(Key::keypad('1', MOD_SHIFT)).unwrap();
    assert!(sk.handled && sk.preedit == "V");
    let v2 = er.key(Key::keypad('2', 0)).unwrap();
    assert!(v2.handled && v2.preedit == "V2" && v2.candidates.is_empty(), "V2 clears alphabetic pred row");
    let vp = er.key(Key::keypad('+', 0)).unwrap();
    assert!(vp.handled && vp.preedit == "V2+" && vp.commit.is_empty());
    let fin = er.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(fin.commit, "V2+");

    // drun flush at MAX_SYLLABLES preserves overflow commit when keypad key arrives.
    let mut cap = eng(Layout::Standard);
    // Fill MAX_SYLLABLES - 2 syllables, then open a 4-digit drun ('2','0','2','6' -> shown as digits "2026"),
    // then press keypad '5' -> digit_end(true) reaches MAX_SYLLABLES: the run goes out whole, and insert_punct('5') opens the next composition.
    for _ in 0..(MAX_SYLLABLES - 2) {
        type_str(&mut cap, "g4");
    }
    for d in ['2', '0', '2', '6'] {
        let _ = cap.key(Key::ch(d, 0)).unwrap();
    }
    let ov = cap.key(Key::keypad('5', 0)).unwrap();
    let total = format!("{}{}", ov.commit, ov.preedit);
    assert!(
        ov.handled && ov.commit.ends_with("是2026") && ov.preedit == "5" && total.ends_with("20265"),
        "overflow commit preserved: commit={:?} preedit={:?}",
        ov.commit,
        ov.preedit
    );
}

#[test]
fn ascii_mode_standard_and_flypy_and_pinyin_atomic_commit() {
    // Standard ASCII mode: empty passes through; composing extends run on digit/'.' and inserts token on '+'.
    let mut std_ascii = eng(Layout::Standard);
    std_ascii.set_ascii(true).unwrap();
    let empty_kp = std_ascii.key(Key::keypad('1', 0)).unwrap();
    assert!(!empty_kp.handled && empty_kp.commit.is_empty());
    std_ascii.set_ascii(false).unwrap();
    type_str(&mut std_ascii, "hk4");
    std_ascii.set_ascii(true).unwrap();
    let shift_kp = std_ascii.key(Key::keypad('1', MOD_SHIFT)).unwrap();
    assert!(shift_kp.handled && shift_kp.preedit == "測");
    let d = std_ascii.key(Key::keypad('1', 0)).unwrap();
    assert!(d.handled && d.preedit == "測1");
    let op = std_ascii.key(Key::keypad('+', 0)).unwrap();
    assert!(op.handled && op.preedit == "測1+");
    let fin = std_ascii.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(fin.commit, "測1+");

    // Flypy: keypad 1-9 picks candidate; keypad 0/./+ commits best Chinese + literal char atomically; Shift+Keypad eaten.
    let mut fl = eng(Layout::Flypy);
    let open = type_str(&mut fl, "ceui"); // 測試
    assert!(!open.candidates.is_empty());
    let sk = fl.key(Key::keypad('1', MOD_SHIFT)).unwrap();
    assert!(sk.handled && sk.commit.is_empty() && !sk.preedit.is_empty());
    let dot = fl.key(Key::keypad('.', 0)).unwrap();
    assert!(dot.handled && dot.preedit.is_empty() && dot.commit.ends_with('.') && !dot.commit.ends_with('。'), "Flypy keypad '.' must NOT map to Chinese full-width period: {:?}", dot.commit);
    // Candidate pick with keypad '1'.
    let open2 = type_str(&mut fl, "nihk");
    assert!(!open2.candidates.is_empty());
    let first = open2.candidates[0].clone();
    let pick = fl.key(Key::keypad('1', 0)).unwrap();
    assert!(pick.handled && pick.commit == first && pick.preedit.is_empty());

    // Flypy English run (`Shift+V`) + keypad '2' extends run; keypad '+' commits atomically.
    let fv = fl.key(Key::ch('v', MOD_SHIFT)).unwrap();
    assert!(fv.handled && fv.preedit == "V");
    let fv2 = fl.key(Key::keypad('2', 0)).unwrap();
    assert!(fv2.handled && fv2.preedit == "V2" && fv2.commit.is_empty());
    let fvp = fl.key(Key::keypad('+', 0)).unwrap();
    assert!(fvp.handled && fvp.preedit.is_empty() && fvp.commit == "V2+", "got {:?}", fvp.commit);

    // Flypy `set_ascii(true)` while composing: keypad '1' extends run, '+' appends symbol, Enter commits.
    type_str(&mut fl, "nihk");
    fl.set_ascii(true).unwrap();
    let fa1 = fl.key(Key::keypad('1', 0)).unwrap();
    assert!(fa1.handled && fa1.preedit.ends_with('1') && fa1.commit.is_empty());
    let fap = fl.key(Key::keypad('+', 0)).unwrap();
    assert!(fap.handled && fap.preedit.ends_with("1+") && fap.commit.is_empty());
    let fa_done = fl.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(fa_done.handled && fa_done.commit.ends_with("1+") && fa_done.preedit.is_empty());
    fl.set_ascii(false).unwrap();

    // Pinyin: keypad 1-9 picks candidate; keypad 0/./+ commits best Chinese + literal atomically;
    // empty-candidate-list + keypad '1' commits atomically; set_ascii(true) + keypad '1' commits raw + '1' with handled == true.
    let mut py = eng(Layout::Pinyin);
    let open = type_str(&mut py, "nihao");
    assert!(!open.candidates.is_empty());
    let first = open.candidates[0].clone();
    let pick = py.key(Key::keypad('1', 0)).unwrap();
    assert!(pick.handled && pick.commit == first && pick.preedit.is_empty());

    type_str(&mut py, "ceshi");
    let sk = py.key(Key::keypad('1', MOD_SHIFT)).unwrap();
    assert!(sk.handled && sk.commit.is_empty() && !sk.preedit.is_empty());
    let plus = py.key(Key::keypad('+', 0)).unwrap();
    assert!(plus.handled && plus.preedit.is_empty() && plus.commit == "測試+", "got {:?}", plus.commit);

    // Pinyin ASCII mode while composing: handled == true, commits raw + '1'.
    type_str(&mut py, "nihao");
    py.set_ascii(true).unwrap();
    let asc = py.key(Key::keypad('1', 0)).unwrap();
    assert!(asc.handled && asc.commit == "nihao1" && asc.preedit.is_empty(), "Pinyin ASCII keypad must commit atomically with handled=true: {:?}", asc.commit);
    py.set_ascii(false).unwrap();

    // Pinyin with empty candidate list (invalid syllable 'vvv') + keypad '1' commits raw + '1' with handled == true.
    let bad = type_str(&mut py, "vvv");
    assert!(bad.candidates.is_empty());
    let bad_kp = py.key(Key::keypad('1', 0)).unwrap();
    assert!(bad_kp.handled && bad_kp.commit == "vvv1" && bad_kp.preedit.is_empty());
}
