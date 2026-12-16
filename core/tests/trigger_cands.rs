//! Integration and security regression tests for unified trigger-word auxiliary candidates
//! (Issue #425 emoji/kaomoji + Issue #316 punctuation names; SEC-1 through SEC-9).
use core::engine::{
    Engine, Key, KeyKind, Layout, Output, ResetMode, Shared, TriggerTable, TriggerTables,
    MOD_COMMAND, PACK_ACG, PACK_BEAUTY, PACK_IT, PACK_MEME, TRIGGER_ALL, TRIGGER_DEFAULT,
    TRIGGER_EMOJI, TRIGGER_KAOMOJI, TRIGGER_PUNCT,
};
use core::learn_store::FILE as LEARN_FILE;
use core::lm::Profile;
use core::tinylm::RerankLevel;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const DEFAULT_PACKS: u32 = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let r = root();
        let lm = r.join("data/lm/bigram.sjlm");
        assert!(lm.exists(), "missing data/lm/bigram.sjlm");
        let packs = r.join("data/packs");
        let mut e = Engine::new_with_packs(&r.join("data/lexicon"), Layout::Standard, Some((&packs, DEFAULT_PACKS)))
            .expect("build engine");
        e.load_lm(&lm).expect("load_lm");
        let tinylm = r.join("data/lm/tinylm.sjtl");
        if tinylm.exists() {
            e.load_tinylm(&tinylm).expect("load_tinylm");
            let colloquial = r.join("data/lm/colloquial.sjlm");
            if colloquial.exists() {
                e.load_colloquial(&colloquial).expect("load_colloquial");
            }
        }
        e.share().expect("share engine")
    })
}

fn new_engine(layout: Layout) -> Engine {
    let packs = root().join("data/packs");
    let mut e = Engine::new_shared(shared(), layout, Some((&packs, DEFAULT_PACKS))).expect("new_shared");
    e.set_profile(Profile::Chat).unwrap();
    e
}

fn is_tone(c: char) -> bool {
    "ˊˇˋ˙".contains(c)
}

fn syl_keys(syl: &str) -> Vec<Key> {
    let mut v = Vec::new();
    let mut toned = false;
    for c in syl.chars() {
        match Layout::Standard.key_of_tone(c) {
            Some(tk) if is_tone(c) => {
                v.push(Key::ch(tk, 0));
                toned = true;
            }
            _ => v.push(Key::ch(Layout::Standard.key_of_symbol(c).expect("symbol key"), 0)),
        }
    }
    if !toned {
        v.push(Key::new(KeyKind::Space));
    }
    v
}

fn type_syls(e: &mut Engine, syls: &[&str]) -> Output {
    let mut last = None;
    for s in syls {
        for k in syl_keys(s) {
            last = Some(e.key(k).unwrap());
        }
    }
    last.expect("non-empty syls")
}

fn type_ascii(e: &mut Engine, s: &str) -> Output {
    let mut last = None;
    for c in s.chars() {
        last = Some(e.key(Key::ch(c, 0)).unwrap());
    }
    last.expect("non-empty ascii")
}

fn pick(e: &mut Engine, idx: usize) -> Output {
    e.pick(idx).unwrap().expect("valid pick index")
}

fn cmd_backspace(e: &mut Engine) -> Output {
    e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }).unwrap()
}

/// Collect full candidate list across pages by paging right/down until wrapping or hitting the end.
fn all_cands_zhuyin(e: &mut Engine) -> Vec<String> {
    let mut out = Vec::new();
    let first_view = e.key(Key::new(KeyKind::Down)).unwrap();
    if first_view.candidates.is_empty() {
        return out;
    }
    out.extend(first_view.candidates.iter().cloned());
    let total = first_view.total as usize;
    let mut guard = 0;
    while out.len() < total && guard < 30 {
        let Some(o) = e.page(1).unwrap() else { break };
        if o.candidates.is_empty() || o.first as usize == 0 {
            break;
        }
        out.extend(o.candidates.iter().cloned());
        guard += 1;
    }
    out
}

fn tempdir(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("shanjie-trig-test-{}-{name}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Acceptance (2)① + ②: Immediate successor placement (`idx(trigger_word) + 1`), slot-2 guarantee when
/// rank-#1, canonical `PUNCT -> EMOJI -> KAOMOJI` priority on `問號`, and zero Han / `c.rows` reordering
/// across Zhuyin (key_scheme 0/1/2, with and without prediction rows), Flypy, and Pinyin.
#[test]
fn placement_and_canonical_order_across_all_layouts() {
    // 1. Toned Zhuyin without prepended `c.rows` (key_scheme 0 + pred off, key_scheme 1, candidate_forward)
    let cases: [(&[&str], &str, &str, u32); 8] = [
        (&["ㄒㄧㄠˋ", "ㄙˇ"], "笑死", "🤣", TRIGGER_EMOJI),
        (&["ㄎㄨ", "ㄒㄧㄠˋ"], "哭笑", "😂", TRIGGER_EMOJI),
        (&["ㄐㄧㄚ", "ㄧㄡˊ"], "加油", "💪", TRIGGER_EMOJI),
        (&["ㄖㄨㄥˊ", "ㄏㄨㄚˋ"], "融化", "🫠", TRIGGER_EMOJI),
        (&["ㄎㄨˇ", "ㄒㄧㄠˋ"], "苦笑", "🥲", TRIGGER_EMOJI),
        (&["ㄉㄡˋ", "ㄏㄠˋ"], "逗號", "，", TRIGGER_PUNCT),
        (&["ㄉㄨㄣˋ", "ㄏㄠˋ"], "頓號", "、", TRIGGER_PUNCT),
        (&["ㄨㄣˋ", "ㄏㄠˋ"], "問號", "？", TRIGGER_PUNCT),
    ];

    for (scheme, cand_fwd, pred) in [(0u32, false, false), (1u32, false, false), (0u32, true, false), (2u32, false, false)] {
        let mut e = new_engine(Layout::Standard);
        e.set_key_scheme(scheme).unwrap();
        e.set_candidate_forward(cand_fwd).unwrap();
        e.set_prediction(pred).unwrap();
        assert_eq!(e.trigger_cands(), TRIGGER_DEFAULT);

        for (syls, word, expected_aux, bit) in cases {
            e.set_trigger_cands(0).unwrap();
            e.reset(ResetMode::Discard);
            type_syls(&mut e, syls);
            if scheme == 1 || cand_fwd {
                // Move cursor to start so forward anchor covers the whole 2-syllable word.
                e.key(Key::new(KeyKind::Home)).unwrap();
            }
            let base_o = e.key(Key::new(KeyKind::Down)).unwrap();
            assert_eq!(base_o.candidates[0], word, "expected {word} at index 0 (scheme={scheme}, fwd={cand_fwd})");

            e.set_trigger_cands(bit).unwrap();
            e.reset(ResetMode::Discard);
            type_syls(&mut e, syls);
            if scheme == 1 || cand_fwd {
                e.key(Key::new(KeyKind::Home)).unwrap();
            }
            let trig_o = e.key(Key::new(KeyKind::Down)).unwrap();
            assert_eq!(trig_o.candidates[0], word);
            assert_eq!(trig_o.candidates[1], expected_aux, "expected {expected_aux} at slot 2 after {word} (scheme={scheme}, fwd={cand_fwd})");
        }
    }

    // 2. Toned Zhuyin with prediction row ON (key_scheme 0/2): `c.rows` items stay in front & untouched,
    //    while `idx(trigger_word) + 1` holds the aux candidate.
    for scheme in [0u32, 2u32] {
        let mut e = new_engine(Layout::Standard);
        e.set_key_scheme(scheme).unwrap();
        e.set_prediction(true).unwrap();

        e.set_trigger_cands(0).unwrap();
        e.reset(ResetMode::Discard);
        type_syls(&mut e, &["ㄐㄧㄚ", "ㄧㄡˊ"]);
        let base_cands = all_cands_zhuyin(&mut e);

        e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        e.reset(ResetMode::Discard);
        type_syls(&mut e, &["ㄐㄧㄚ", "ㄧㄡˊ"]);
        let trig_cands = all_cands_zhuyin(&mut e);

        let pos = trig_cands.iter().position(|w| w == "加油").expect("加油 present");
        assert_eq!(trig_cands[pos + 1], "💪");
        // Removing aux items leaves original Han & c.rows relative order intact for the prefix.
        let filtered: Vec<&String> = trig_cands.iter().filter(|w| *w != "💪" && base_cands.contains(w)).collect();
        let base_sub: Vec<&String> = base_cands.iter().filter(|w| filtered.contains(&w)).collect();
        assert_eq!(filtered, base_sub, "Han and c.rows relative order must not change");
    }

    // 3. Canonical order on `問號` with both PUNCT + EMOJI enabled: `？` strictly precedes `❓`.
    {
        let mut e = new_engine(Layout::Standard);
        e.set_prediction(false).unwrap();
        e.set_trigger_cands(TRIGGER_ALL).unwrap();
        type_syls(&mut e, &["ㄨㄣˋ", "ㄏㄠˋ"]);
        let o = e.key(Key::new(KeyKind::Down)).unwrap();
        assert_eq!(o.candidates[0], "問號");
        assert_eq!(o.candidates[1], "？");
        assert_eq!(o.candidates[2], "❓");

        // Kaomoji-only bit (`TRIGGER_KAOMOJI`) independently enables kaomoji without emoji/punct
        e.set_trigger_cands(TRIGGER_KAOMOJI).unwrap();
        e.reset(ResetMode::Discard);
        type_syls(&mut e, &["ㄎㄨ", "ㄎㄨ"]);
        let ko = e.key(Key::new(KeyKind::Down)).unwrap();
        let kpos = ko.candidates.iter().position(|w| w == "哭哭").expect("哭哭 present");
        assert!(ko.candidates.get(kpos + 1).is_some_and(|w| w == "QAQ" || w.contains('ω') || w.contains(';')));
        assert!(!ko.candidates.contains(&"😭".to_string()));
    }

    // 4. Toneless Flypy (Microsoft Double Pinyin): rank-#1 words get index 1; toneless homophones
    //    (`都好`/`逗號`, `苦笑`/`哭笑`) preserve original Han order and place aux at `idx(trigger) + 1`.
    {
        let mut e = new_engine(Layout::Flypy);
        e.set_prediction(false).unwrap();
        e.set_trigger_cands(TRIGGER_EMOJI | TRIGGER_PUNCT).unwrap();
        // Microsoft Double Pinyin: jia=jw you=yb -> jwyb (加油); ku=ku xiao=xc -> kuxc (苦笑 / 哭笑);
        // dou=db hao=hk -> dbhk (都好 / 逗號); dun=dp hao=hk -> dphk (頓號); wen=wf hao=hk -> wfhk (問號).
        for (keys, word, aux, must_be_slot2) in [
            ("jwyb", "加油", "💪", true),
            ("kuxc", "苦笑", "🥲", true),
            ("kuxc", "哭笑", "😂", false),
            ("dbhk", "逗號", "，", false),
            ("dphk", "頓號", "、", true),
            ("wfhk", "問號", "？", true),
        ] {
            e.reset(ResetMode::Discard);
            let o = type_ascii(&mut e, keys);
            let pos = o.candidates.iter().position(|w| w == word).expect("trigger word on page 1");
            if must_be_slot2 {
                assert_eq!(pos, 0, "expected {word} rank #1 in Flypy ({keys})");
                assert_eq!(o.candidates[1], aux);
            } else {
                assert_eq!(o.candidates[pos + 1], aux, "expected {aux} right after {word} in Flypy ({keys})");
            }
        }
    }

    // 5. Toneless Pinyin: same invariants.
    {
        let mut e = new_engine(Layout::Pinyin);
        e.set_trigger_cands(TRIGGER_EMOJI | TRIGGER_PUNCT).unwrap();
        for (keys, word, aux, must_be_slot2) in [
            ("jiayou", "加油", "💪", true),
            ("ronghua", "融化", "🫠", true),
            ("kuxiao", "苦笑", "🥲", true),
            ("kuxiao", "哭笑", "😂", false),
            ("douhao", "逗號", "，", false),
            ("dunhao", "頓號", "、", true),
            ("wenhao", "問號", "？", true),
        ] {
            e.reset(ResetMode::Discard);
            let o = type_ascii(&mut e, keys);
            let pos = o.candidates.iter().position(|w| w == word).expect("trigger word on page 1");
            if must_be_slot2 {
                assert_eq!(pos, 0, "expected {word} rank #1 in Pinyin ({keys})");
                assert_eq!(o.candidates[1], aux);
            } else {
                assert_eq!(o.candidates[pos + 1], aux, "expected {aux} right after {word} in Pinyin ({keys})");
            }
        }
    }
}

/// Acceptance (2)③ + ④ + SEC-1 + Envelope r1:
/// - Multi-syllable trigger selection at end-of-composition, mid-composition, near MS_MAX_SYLLABLES,
///   and when cutting a decoded 3+-syllable PathWord (replacing `[1, 3)`): zero panic, zero duplicated
///   chars, surrounding Han words frozen intact, exact cursor_utf16, and deterministic across repeated picks.
#[test]
fn sec1_aux_selection_cursor_freeze_cut_pathword_and_determinism() {
    let dir = tempdir("sec1");
    let mut e = new_engine(Layout::Standard);
    e.set_prediction(false).unwrap();
    e.set_trigger_cands(TRIGGER_EMOJI | TRIGGER_PUNCT).unwrap();
    e.learning_open(&dir).unwrap();
    e.set_learning(true);

    // End-of-composition 2-syllable selection (`笑死` -> `🤣`), repeated 5 times + learning another word in between.
    let mut first_cands = Vec::new();
    for round in 0..5 {
        e.reset(ResetMode::Discard);
        type_syls(&mut e, &["ㄒㄧㄠˋ", "ㄙˇ"]);
        let o = e.key(Key::new(KeyKind::Down)).unwrap();
        if round == 0 {
            first_cands = o.candidates.clone();
        } else {
            assert_eq!(o.candidates, first_cands, "trigger list and positions must stay 100% deterministic");
        }
        assert_eq!(o.candidates[0], "笑死");
        assert_eq!(o.candidates[1], "🤣");
        // Pick slot 2 (`🤣`)
        let picked = pick(&mut e, 1);
        assert_eq!(picked.preedit, "🤣");
        assert_eq!(picked.cursor_utf16, "🤣".encode_utf16().count() as u32);
        let committed = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(committed.commit, "🤣");

        // Learn an unrelated word between rounds (`ㄐㄧㄣ ㄊㄧㄢ` re-pick)
        if round == 1 {
            type_syls(&mut e, &["ㄐㄧㄣ", "ㄊㄧㄢ"]);
            e.key(Key::new(KeyKind::Down)).unwrap();
            pick(&mut e, 1);
            e.key(Key::new(KeyKind::Enter)).unwrap();
        }
    }

    // Mid-composition selection: `今天笑死我了` -> move left 2 -> open candidates -> pick `🤣` -> `今天🤣我了`
    e.reset(ResetMode::Discard);
    type_syls(&mut e, &["ㄐㄧㄣ", "ㄊㄧㄢ", "ㄒㄧㄠˋ", "ㄙˇ", "ㄨㄛˇ", "ㄌㄜ˙"]);
    e.key(Key::new(KeyKind::Left)).unwrap();
    e.key(Key::new(KeyKind::Left)).unwrap();
    let o = e.key(Key::new(KeyKind::Down)).unwrap();
    let pos = o.candidates.iter().position(|w| w == "笑死").expect("笑死 in mid-comp candidates");
    assert_eq!(o.candidates[pos + 1], "🤣");
    let picked = pick(&mut e, pos + 1);
    assert_eq!(picked.preedit, "今天🤣我了");
    assert_eq!(picked.cursor_utf16, "今天🤣".encode_utf16().count() as u32);
    let committed = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(committed.commit, "今天🤣我了");

    // Envelope r1: cutting a decoded 3-syllable `PathWord` (`圖書館` = `ㄊㄨˊ-ㄕㄨ-ㄍㄨㄢˇ`
    // with synthetic trigger on `書館` so `[1, 3)` literally cuts a 3-syllable `PathWord` in the real lexicon!).
    {
        let mut e2 = new_engine(Layout::Standard);
        e2.set_prediction(false).unwrap();
        e2.set_trigger_tables(TriggerTables {
            emoji: TriggerTable::parse("書館\t📚\n").unwrap(),
            punct: TriggerTable::default(),
            kaomoji: TriggerTable::default(),
        });
        e2.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        let pre = type_syls(&mut e2, &["ㄊㄨˊ", "ㄕㄨ", "ㄍㄨㄢˇ"]);
        assert_eq!(pre.preedit, "圖書館");
        let o = e2.key(Key::new(KeyKind::Down)).unwrap();
        let pos = o.candidates.iter().position(|w| w == "書館").expect("書館 in candidates");
        assert_eq!(o.candidates[pos + 1], "📚");
        let picked = pick(&mut e2, pos + 1);
        assert_eq!(picked.preedit, "圖📚", "must not duplicate surviving char 圖");
        assert_eq!(picked.cursor_utf16, "圖📚".encode_utf16().count() as u32);
        let committed = e2.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(committed.commit, "圖📚");
    }

    // key_scheme == 1 (MS) with `shown_first` + approaching `MS_MAX_SYLLABLES` (31)
    {
        let mut e3 = new_engine(Layout::Standard);
        e3.set_key_scheme(1).unwrap();
        e3.set_prediction(false).unwrap();
        e3.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        for _ in 0..14 {
            type_syls(&mut e3, &["ㄐㄧㄣ", "ㄊㄧㄢ"]);
        }
        type_syls(&mut e3, &["ㄒㄧㄠˋ", "ㄙˇ"]);
        // cursor is at 30; move left 2 to start of `笑死`
        e3.key(Key::new(KeyKind::Left)).unwrap();
        e3.key(Key::new(KeyKind::Left)).unwrap();
        let o = e3.key(Key::new(KeyKind::Down)).unwrap();
        assert_eq!(o.candidates[0], "笑死");
        assert_eq!(o.candidates[1], "🤣");
        let picked = pick(&mut e3, 1);
        assert!(picked.preedit.ends_with("🤣"));
        let committed = e3.key(Key::new(KeyKind::Enter)).unwrap();
        assert!(committed.commit.ends_with("🤣"));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Acceptance (2)⑤ + SEC-2 + Envelope r1:
/// Re-picking a sentence-start 1-char or 2-char Han word (both fresh and with 1 prior context record)
/// immediately before selecting an auxiliary emoji/kaomoji candidate writes ZERO `_punct_aux`/aux-literal
/// records and ZERO unintended `GLOBAL` records to both disk (`learning.tsv`) and in-memory `Learner`.
#[test]
fn sec2_learning_and_r2_isolation_disk_and_memory() {
    let dir = tempdir("sec2");
    let mut e = new_engine(Layout::Standard);
    e.set_prediction(false).unwrap();
    e.set_trigger_cands(TRIGGER_ALL).unwrap();
    e.learning_open(&dir).unwrap();
    e.set_learning(true);

    // Step 1: Give a 2-char word under `ㄐㄧㄣ-ㄊㄧㄢ` one prior non-start context
    // so if `^>_punct_aux` erroneously counted as a 2nd context in `Learner::teach`, it would trigger `GLOBAL`!
    type_syls(&mut e, &["ㄨㄛˇ", "ㄉㄜ˙", "ㄐㄧㄣ", "ㄊㄧㄢ"]);
    let o = e.key(Key::new(KeyKind::Down)).unwrap();
    let alt_word = o.candidates.iter().find(|w| w.chars().count() == 2 && w.as_str() != "今天").cloned().expect("2-char homophone");
    let alt_idx = o.candidates.iter().position(|w| w == &alt_word).unwrap();
    pick(&mut e, alt_idx);
    e.key(Key::new(KeyKind::Enter)).unwrap();

    let before_disk = std::fs::read_to_string(dir.join(LEARN_FILE)).unwrap_or_default();
    assert!(!before_disk.contains("\t\t"), "no GLOBAL record yet");

    // Step 2: Now type `ㄐㄧㄣ ㄊㄧㄢ ㄒㄧㄠˋ ㄙˇ` at sentence start, re-pick `alt_word` at `[0..2)`,
    // then select `🤣` for `[2..4)` and commit.
    e.set_left_context("");
    type_syls(&mut e, &["ㄐㄧㄣ", "ㄊㄧㄢ", "ㄒㄧㄠˋ", "ㄙˇ"]);
    e.key(Key::new(KeyKind::Left)).unwrap();
    e.key(Key::new(KeyKind::Left)).unwrap();
    let o2 = e.key(Key::new(KeyKind::Down)).unwrap();
    let alt_idx2 = o2.candidates.iter().position(|w| w == &alt_word).unwrap();
    pick(&mut e, alt_idx2);
    // Move to end and pick `🤣`
    e.key(Key::new(KeyKind::End)).unwrap();
    let o3 = e.key(Key::new(KeyKind::Down)).unwrap();
    let xiao_pos = o3.candidates.iter().position(|w| w == "笑死").unwrap();
    assert_eq!(o3.candidates[xiao_pos + 1], "🤣");
    pick(&mut e, xiao_pos + 1);
    let c1 = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert_eq!(c1.commit, format!("{alt_word}🤣"));

    // Step 3: Also test sentence-start 1-char re-pick followed by kaomoji (`哭哭` -> `(´;ω;`)` / `QAQ`).
    e.set_left_context("");
    type_syls(&mut e, &["ㄨㄛˇ", "ㄎㄨ", "ㄎㄨ"]);
    e.key(Key::new(KeyKind::Left)).unwrap();
    e.key(Key::new(KeyKind::Left)).unwrap();
    let o4 = e.key(Key::new(KeyKind::Down)).unwrap();
    assert!(o4.candidates.len() > 1, "the 哭 window must offer a re-pick");
    pick(&mut e, 1);
    e.key(Key::new(KeyKind::End)).unwrap();
    let o5 = e.key(Key::new(KeyKind::Down)).unwrap();
    let k_pos = o5.candidates.iter().position(|w| w == "哭哭").unwrap();
    // Pick a kaomoji candidate after 哭哭
    let kao_idx = o5.candidates[k_pos + 1..].iter().position(|w| w == "QAQ" || w.contains('ω')).map(|i| k_pos + 1 + i).expect("kaomoji present");
    let kao_text = o5.candidates[kao_idx].clone();
    pick(&mut e, kao_idx);
    let c2 = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(c2.commit.ends_with(&kao_text));

    // Verify disk `learning.tsv` has ZERO `_punct_aux`, ZERO `🤣`, ZERO kaomoji, and ZERO new `GLOBAL` record!
    let after_disk = std::fs::read_to_string(dir.join(LEARN_FILE)).unwrap_or_default();
    assert!(!after_disk.contains("_punct_aux"), "learning.tsv must never contain _punct_aux");
    assert!(!after_disk.contains("🤣"), "learning.tsv must never contain emoji");
    assert!(!after_disk.contains(&kao_text), "learning.tsv must never contain kaomoji");
    // Ensure no GLOBAL record (empty context field at start of line) was added for `alt_word`.
    let has_global_for_alt = after_disk.lines().any(|l| l.starts_with('\t') && l.contains(&format!("\t{alt_word}\t")));
    assert!(!has_global_for_alt, "re-picking 2-char word before aux token must NOT trigger GLOBAL globalization");

    // Also verify in-memory Learner matches disk: typing `ㄐㄧㄣ ㄊㄧㄢ` under a brand-new context `你好`
    // must NOT be boosted to `alt_word` via a rogue in-memory GLOBAL record!
    e.set_left_context("你好");
    let check_mem = type_syls(&mut e, &["ㄐㄧㄣ", "ㄊㄧㄢ"]);
    assert_eq!(check_mem.preedit, "今天", "in-memory Learner must not have created a rogue GLOBAL record for alt_word");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Acceptance (2)⑦ + SEC-4: `forget_highlighted` (⌘⌫) on an aux candidate is a no-op; forgetting a
/// learned new word in the same window keeps all remaining trigger & aux indices 100% synchronized.
#[test]
fn sec4_forget_highlighted_sync() {
    let dir = tempdir("sec4");
    let mut e = new_engine(Layout::Standard);
    e.set_prediction(false).unwrap();
    e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
    e.learning_open(&dir).unwrap();
    e.set_learning(true);

    // 1. ⌘⌫ on an aux candidate is a safe no-op.
    type_syls(&mut e, &["ㄒㄧㄠˋ", "ㄙˇ"]);
    let o = e.key(Key::new(KeyKind::Down)).unwrap();
    assert_eq!(o.candidates[1], "🤣");
    e.key(Key::new(KeyKind::Right)).unwrap(); // select `🤣`
    let after_forget = cmd_backspace(&mut e);
    assert_eq!(after_forget.candidates[1], "🤣");
    let picked = pick(&mut e, 1);
    assert_eq!(picked.preedit, "🤣");
    e.reset(ResetMode::Discard);

    // 2. Forget a learned new word in a window that also holds an auxiliary item. 正彬 (ㄓㄥˋ ㄅㄧㄣ) has no lexicon word
    //    under its reading, so re-picking 彬 at sentence start learns it as a new word (a strong lexicon word such as 笑死
    //    would block new-word learning). A test table puts 🙂 after the one-syllable 賓 in the same window.
    e.set_newword(true);
    e.set_trigger_tables(TriggerTables {
        emoji: TriggerTable::parse("賓\t🙂\n").unwrap(),
        punct: TriggerTable::default(),
        kaomoji: TriggerTable::default(),
    });
    e.set_left_context("");
    assert_eq!(type_syls(&mut e, &["ㄓㄥˋ", "ㄅㄧㄣ"]).preedit, "正賓");
    let c = e.key(Key::new(KeyKind::Down)).unwrap();
    let bin_i = c.candidates.iter().position(|w| w == "彬").expect("彬 present");
    pick(&mut e, bin_i);
    assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "正彬");
    e.set_left_context("");
    assert_eq!(type_syls(&mut e, &["ㄓㄥˋ", "ㄅㄧㄣ"]).preedit, "正彬", "正彬 learned as a new word");
    let o_new = e.key(Key::new(KeyKind::Down)).unwrap();
    let new_idx = o_new.candidates.iter().position(|w| w == "正彬").expect("正彬 listed");
    let bin_pos = o_new.candidates.iter().position(|w| w == "賓").expect("賓 listed");
    assert_eq!(o_new.candidates[bin_pos + 1], "🙂");
    // Move the highlight to 正彬 (from wherever the window opened) and forget it with ⌘⌫.
    let cur = o_new.selected.unwrap_or(0);
    for _ in cur..new_idx {
        e.key(Key::new(KeyKind::Right)).unwrap();
    }
    for _ in new_idx..cur {
        e.key(Key::new(KeyKind::Left)).unwrap();
    }
    let after = cmd_backspace(&mut e);
    assert!(!after.candidates.iter().any(|w| w == "正彬"), "forgotten new word leaves the window");
    let pos = after.candidates.iter().position(|w| w == "賓").expect("賓 still present");
    assert_eq!(after.candidates[pos + 1], "🙂", "aux item stays right after its trigger word");
    assert_eq!(after.candidates.iter().filter(|w| *w == "🙂").count(), 1);
    let picked = pick(&mut e, pos + 1);
    assert!(picked.preedit.ends_with("🙂"), "picking the aux item replaces 賓's span");
    assert!(e.learner().records().iter().all(|r| r.word != "正彬"), "no record of the forgotten word is left");
    assert!(e.learner().records().iter().all(|r| !r.word.contains('🙂')), "aux item never learned");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Acceptance (2)⑧ + SEC-5: Mid-composition `set_trigger_cands` in Zhuyin (preserves open window),
/// Flypy (refreshes open list), and Pinyin (refreshes open list + retains aux after async `apply_rerank`).
#[test]
fn sec5_mid_composition_toggle_and_pinyin_apply_rerank() {
    // Zhuyin preserves already-open candidate window (host Shared.window stays in sync).
    {
        let mut e = new_engine(Layout::Standard);
        e.set_prediction(false).unwrap();
        e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        type_syls(&mut e, &["ㄒㄧㄠˋ", "ㄙˇ"]);
        let open = e.key(Key::new(KeyKind::Down)).unwrap();
        assert_eq!(open.candidates[1], "🤣");
        let snap = e.set_trigger_cands(0).unwrap();
        assert_eq!(snap.candidates[1], "🤣", "open Zhuyin window stays intact");
        let picked = pick(&mut e, 1);
        assert_eq!(picked.preedit, "🤣", "in-flight pick still succeeds");
        // Next opened window uses the new mask (0 = off).
        e.reset(ResetMode::Discard);
        type_syls(&mut e, &["ㄒㄧㄠˋ", "ㄙˇ"]);
        let next_open = e.key(Key::new(KeyKind::Down)).unwrap();
        assert!(!next_open.candidates.contains(&"🤣".to_string()));
    }

    // Flypy refreshes open candidate list immediately on toggle.
    {
        let mut e = new_engine(Layout::Flypy);
        e.set_prediction(false).unwrap();
        e.set_trigger_cands(0).unwrap();
        let o0 = type_ascii(&mut e, "jwyb");
        assert!(!o0.candidates.contains(&"💪".to_string()));
        let o1 = e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        assert_eq!(o1.candidates[0], "加油");
        assert_eq!(o1.candidates[1], "💪");
        let o2 = e.set_trigger_cands(0).unwrap();
        assert!(!o2.candidates.contains(&"💪".to_string()));
    }

    // Pinyin refreshes open list on toggle AND keeps aux candidates after `apply_rerank`.
    {
        let mut e = new_engine(Layout::Pinyin);
        e.set_rerank(true).unwrap();
        e.set_rerank_level(RerankLevel::Standard).unwrap();
        e.set_trigger_cands(0).unwrap();
        let o0 = type_ascii(&mut e, "jiayou");
        assert!(!o0.candidates.contains(&"💪".to_string()));
        let o1 = e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        assert_eq!(o1.candidates[0], "加油");
        assert_eq!(o1.candidates[1], "💪");
        if let Some(job) = e.take_rerank_job() {
            let res = job.run();
            if let Ok(Some(applied)) = e.apply_rerank(res) {
                let pos = applied.candidates.iter().position(|w| w == "加油").expect("加油 after rerank");
                assert_eq!(applied.candidates[pos + 1], "💪", "aux must survive Pinyin apply_rerank");
            }
        }
    }
}

/// Acceptance (2)⑨ + ⑩ + SEC-8 + SEC-9:
/// - Single ASCII char in `trigger-punct.tsv` routes to `AUX_PREFIX` (not `english_of`/`digit_of`).
/// - Kaomoji (`QAQ`, `orz`, `(´・ω・`)`) are not misclassified as English and pressing Down does not open `(` punct menu.
/// - Flypy `set_ascii(1)` does not treat `is_aux` as ASCII token on Space, and Backspace pops atomically.
/// - Pinyin Backspace deletes a multi-scalar ZWJ emoji (`👨‍👩‍👧` / `❤️‍🔥`) atomically with zero dangling ZWJ.
/// - SEC-9: `shown_first()` with a `-8` reading-based emoji (`🌷`) displayed never deletes `c.sel`.
#[test]
fn sec8_and_sec9_hygiene_and_edge_cases() {
    // 1. Single ASCII punct + kaomoji `QAQ` / `(´・ω・`)`
    {
        let mut e = new_engine(Layout::Standard);
        e.set_prediction(false).unwrap();
        e.set_english(true).unwrap();
        e.set_trigger_tables(TriggerTables {
            emoji: TriggerTable::parse("愛心\t❤️‍🔥\n").unwrap(),
            punct: TriggerTable::parse("逗號\t,\n").unwrap(),
            kaomoji: TriggerTable::parse("哭哭\tQAQ\t(´・ω・`)\n").unwrap(),
        });
        e.set_trigger_cands(TRIGGER_ALL).unwrap();

        // Single ASCII `,` in punct table takes AUX_PREFIX -> Down after picking it does not open punct/English menu
        type_syls(&mut e, &["ㄉㄡˋ", "ㄏㄠˋ"]);
        let o = e.key(Key::new(KeyKind::Down)).unwrap();
        assert_eq!(o.candidates[1], ",");
        let p = pick(&mut e, 1);
        assert_eq!(p.preedit, ",");
        let down = e.key(Key::new(KeyKind::Down)).unwrap();
        assert!(down.candidates.is_empty(), "AUX_PREFIX token must not open punct/english menu");

        // `QAQ` and `(´・ω・`)` do not trigger `english_of` or `(` punct alternatives on Down
        for kao in ["QAQ", "(´・ω・`)"] {
            e.reset(ResetMode::Discard);
            type_syls(&mut e, &["ㄎㄨ", "ㄎㄨ"]);
            let o = e.key(Key::new(KeyKind::Down)).unwrap();
            let idx = o.candidates.iter().position(|w| w == kao).unwrap();
            let p = pick(&mut e, idx);
            assert_eq!(p.preedit, kao);
            let down = e.key(Key::new(KeyKind::Down)).unwrap();
            assert!(down.candidates.is_empty(), "Down on {kao} must not open English or `(` punct menu");
        }
    }

    // 2. Flypy `set_ascii(true)` after picking aux (`is_aux` must NOT count as `is_ascii_token`) + atomic Backspace
    {
        let mut e = new_engine(Layout::Flypy);
        e.set_prediction(false).unwrap();
        e.set_trigger_cands(TRIGGER_EMOJI).unwrap();

        // Pick `💪` with trailing `jw`, backspace `jw` so `confirmed` ends with `💪` (`is_aux = true`),
        // then switch to in-composition ASCII state (`set_ascii(true)`) and press Space:
        // must commit `💪` directly (NOT append `" "` as `is_ascii_token` would).
        let o = type_ascii(&mut e, "jwybjw");
        let m_idx = o.candidates.iter().position(|w| w == "💪").expect("💪 in Flypy candidates");
        let p = pick(&mut e, m_idx);
        assert!(p.preedit.starts_with("💪"));
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        let after_raw = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert_eq!(after_raw.preedit, "💪");
        e.set_ascii(true).unwrap();
        let after_space = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(after_space.commit, "💪", "aux must not trigger is_ascii_token space insertion");
        assert!(after_space.preedit.is_empty());

        // Atomic Backspace on `💪` in Flypy
        e.set_ascii(false).unwrap();
        let o2 = type_ascii(&mut e, "jwybjw");
        let m_idx2 = o2.candidates.iter().position(|w| w == "💪").expect("💪 in Flypy candidates");
        pick(&mut e, m_idx2);
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        let after_bs = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert!(after_bs.preedit.is_empty());
    }

    // 3. Pinyin atomic Backspace on 3-scalar ZWJ emoji `❤️‍🔥` (never leaves dangling ZWJ)
    {
        let mut e = new_engine(Layout::Pinyin);
        e.set_trigger_tables(TriggerTables {
            emoji: TriggerTable::parse("愛心\t❤️‍🔥\n").unwrap(),
            punct: TriggerTable::default(),
            kaomoji: TriggerTable::default(),
        });
        e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
        let o = type_ascii(&mut e, "aixinnihao");
        let pos = o.candidates.iter().position(|w| w == "愛心").expect("愛心 prefix word");
        assert_eq!(o.candidates[pos + 1], "❤️‍🔥");
        let p = pick(&mut e, pos + 1);
        assert!(p.preedit.starts_with("❤️‍🔥"));
        // Delete remaining letters `nihao` (5 backspaces)
        for _ in 0..5 {
            e.key(Key::new(KeyKind::Backspace)).unwrap();
        }
        // One more Backspace must atomically delete the entire `❤️‍🔥` sequence (0 dangling U+200D)
        let after = e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert!(!after.preedit.contains('\u{200D}'), "must not leave dangling ZWJ after Backspace");
        assert!(after.preedit.is_empty());
    }

    // 4. SEC-9: `shown_first()` with a `-8` reading-based emoji (`🌷` under `ㄏㄨㄚ`) displayed
    {
        let mut e = new_engine(Layout::Standard);
        e.set_key_scheme(1).unwrap();
        e.set_prediction(false).unwrap();
        e.set_trigger_tables(TriggerTables {
            emoji: TriggerTable::parse("花\t🌷\n").unwrap(),
            punct: TriggerTable::default(),
            kaomoji: TriggerTable::default(),
        });
        // First pick `🌷` via trigger off (from base lexicon `-8`), so composition displays `🌷`
        e.set_trigger_cands(0).unwrap();
        type_syls(&mut e, &["ㄏㄨㄚ"]);
        e.key(Key::new(KeyKind::Home)).unwrap();
        let all = all_cands_zhuyin(&mut e);
        if let Some(tulip_idx) = all.iter().position(|w| w == "🌷") {
            e.reset(ResetMode::Discard);
            type_syls(&mut e, &["ㄏㄨㄚ"]);
            e.key(Key::new(KeyKind::Home)).unwrap();
            e.key(Key::new(KeyKind::Down)).unwrap();
            let page = tulip_idx / 9;
            for _ in 0..page {
                e.page(1).unwrap();
            }
            let picked = pick(&mut e, tulip_idx % 9);
            assert_eq!(picked.preedit, "🌷");
            // Now enable trigger on `花 -> 🌷` and re-open window with `shown_first`: `c.sel` stays `🌷`!
            e.set_trigger_cands(TRIGGER_EMOJI).unwrap();
            e.key(Key::new(KeyKind::Home)).unwrap();
            let reopened = e.key(Key::new(KeyKind::Down)).unwrap();
            assert_eq!(reopened.selected, Some(0));
            assert_eq!(reopened.candidates[0], "🌷", "shown_first item `🌷` must never be stripped");
        }
    }
}

/// Verify the three real shipped trigger tables in `data/lexicon/` load with zero silent drops
/// and match every row of `eval/dev/trigger-cands/cases.tsv` on the first auxiliary candidate.
#[test]
fn shipped_tables_and_cases_tsv_parity() {
    let tables = TriggerTables::load_dir(&root().join("data/lexicon"));
    assert_eq!(tables.emoji.len(), 1090, "trigger-emoji.tsv entry count mismatch");
    assert_eq!(tables.punct.len(), 62, "trigger-punct.tsv entry count mismatch");
    assert_eq!(tables.kaomoji.len(), 80, "trigger-kaomoji.tsv entry count mismatch");

    let cases = std::fs::read_to_string(root().join("eval/dev/trigger-cands/cases.tsv"))
        .expect("read cases.tsv");
    let mut checked = 0usize;
    for (lineno, raw) in cases.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 4, "cases.tsv line {} must have 4 columns", lineno + 1);
        let (word, kind, expected) = (cols[0], cols[2], cols[3]);
        let mask = match kind {
            "emoji" => TRIGGER_EMOJI,
            "punct" => TRIGGER_PUNCT,
            "kaomoji" => TRIGGER_KAOMOJI,
            other => panic!("unexpected kind {other}"),
        };
        let got = tables.lookup(mask, word);
        assert!(
            !got.is_empty(),
            "cases.tsv line {}: no trigger candidates for {word} ({kind})",
            lineno + 1
        );
        assert_eq!(
            got[0].1, expected,
            "cases.tsv line {}: first aux for {word} ({kind}) mismatch",
            lineno + 1
        );
        checked += 1;
    }
    assert_eq!(checked, 20, "expected 20 rows in eval/dev/trigger-cands/cases.tsv");
}

/// Default mask (`TRIGGER_DEFAULT` = emoji + punctuation, kaomoji off) in Flypy with English mixing on: typing `nihkfq`
/// (valid syllables plus an unrecognized raw tail) lists 你好, then its emoji right after it, then the raw-key item.
/// Same engine set-up as `engine_flypy.rs` `flypy_raw_key_english_candidates_and_completions`, which turns the mask off.
#[test]
fn default_mask_flypy_raw_tail_keeps_aux_right_after_trigger() {
    let r = root();
    let mut e = Engine::new(&r.join("data/lexicon"), Layout::Flypy).unwrap();
    e.load_lm(&r.join("data/lm/bigram.sjlm")).unwrap();
    assert_eq!(e.trigger_cands(), TRIGGER_DEFAULT);
    e.set_english(true).unwrap();
    let o = type_ascii(&mut e, "nihkfq");
    assert_eq!(o.candidates.first().map(String::as_str), Some("你好"));
    assert_eq!(o.candidates.get(1).map(String::as_str), Some("👋"));
    assert_eq!(o.candidates.get(2).map(String::as_str), Some("nihkfq"));
    // Kaomoji is off by default: none of 你好's kaomoji items is listed.
    assert!(!o.candidates.iter().any(|w| w == "(・∀・)ノ" || w == "(´▽`)ﾉ"));
    e.reset(ResetMode::Discard);
}
