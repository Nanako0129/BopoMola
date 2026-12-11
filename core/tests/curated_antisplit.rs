//! Curated Span Anti-Split Soft Margin (`GAMMA_SPLIT = 3.0`, docs/spec/semantic-rerank.md §3.4.1):
//! verifies all four curated membership sources (`names-add.tsv`, `overlay-add.tsv` `slang`,
//! `ROW_PACK` pack words, active `word-boost`), `--no-names`, `--extra-overlay` exclusion,
//! empty-`curated_bits` safety, mapped `capped_source() == "mmap"` parity, `Engine::new_shared`
//! pack switching without stale bits, and end-to-end `Engine` + `rerank_pattern` protection.
#![cfg(unix)]

use core::engine::{
    capped_core_streamed, capping_overlay_detailed, load_capped_core, load_curated_mask, load_lexicon_extra_detailed,
    load_lexicon_packs_detailed, load_word_boosts, read_packs_detailed, Engine, Key, KeyKind, Layout, ResetMode,
    LEXICON_BIN_FILE, PACK_ACG, PACK_BEAUTY, PACK_IT, PACK_MEDICAL, PACK_MEME, PACK_OOV, PREDIDX_BIN_FILE,
};
use core::lm::{CappedLexicon, Demote, Lm, Profile, WORD_BOOST};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_temp_dir(tag: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!("shanjie-curated-antisplit-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

fn keys_of(syl: &str) -> Vec<Key> {
    let layout = Layout::Standard;
    let mut v = Vec::new();
    let mut toned = false;
    for c in syl.chars() {
        match layout.key_of_tone(c) {
            Some(tk) => {
                v.push(Key::ch(tk, 0));
                toned = true;
            }
            None => v.push(Key::ch(layout.key_of_symbol(c).expect("symbol has a key"), 0)),
        }
    }
    if !toned {
        v.push(Key::new(KeyKind::Space));
    }
    v
}

#[test]
fn is_curated_empty_curated_bits_is_safe_and_covers_all_sources() {
    let r = root();
    let dir = r.join("data/lexicon");
    let pdir = r.join("data/packs");
    let lm_path = r.join("data/lm/bigram.sjlm");
    let lm = Lm::load(&lm_path).unwrap();
    let demote = Demote::parse(&std::fs::read_to_string(dir.join("demote.tsv")).unwrap()).unwrap();

    // 1. Empty curated_bits on CappedLexicon::new / with_packs_ceil(..., None) never panics.
    let (lex_no_pack, ovl_no_pack) = load_lexicon_extra_detailed(&dir, None, None, true).unwrap();
    let cap_ovl_none = capping_overlay_detailed(&dir, &ovl_no_pack).unwrap();
    let plain_new = CappedLexicon::new(lex_no_pack.clone(), &cap_ovl_none, &lm, Some(&demote)).unwrap();
    assert!(!plain_new.is_curated("臺灣藝大"));
    assert!(!plain_new.is_curated("不意外"));
    assert!(!plain_new.is_curated("一一對應"));
    assert!(!plain_new.is_curated("不存在的詞彙"));

    let plain_ceil = CappedLexicon::with_packs_ceil(lex_no_pack.clone(), &cap_ovl_none, "", &lm, Some(&demote), None).unwrap();
    assert!(!plain_ceil.is_curated("臺灣藝大"));
    assert!(!plain_ceil.is_curated("不意外"));

    // 2. All 4 curated sources on real shipped lexicon + packs + --extra-overlay + word-boost.
    let tmp = make_temp_dir("sources");
    let extra_path = tmp.0.join("extra-overlay.tsv");
    std::fs::write(&extra_path, "ㄘㄜˋ-ㄕˋ\t測試外掛詞彙\t-6.5\textra\n").unwrap();

    let med_mask = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL;
    let (lex_med, layer_rows) = load_lexicon_extra_detailed(&dir, Some((&pdir, med_mask)), Some(&extra_path), true).unwrap();
    let ovl_med = capping_overlay_detailed(&dir, &layer_rows).unwrap();
    let pack_oov_rows = read_packs_detailed(&pdir, med_mask & PACK_OOV).unwrap();
    let curated = load_curated_mask(&lex_med, &dir, true).unwrap();
    let capped_med = CappedLexicon::with_packs_ceil_curated(
        lex_med.clone(),
        &ovl_med,
        &pack_oov_rows,
        &lm,
        Some(&demote),
        None,
        Some(&curated),
    )
    .unwrap();
    let wb = load_word_boosts(&dir, Some((&pdir, med_mask)), true, None).unwrap().1.unwrap();
    let capped_med = capped_med.with_word_boost(&wb);
    capped_med.set_word_boost(true, WORD_BOOST);

    // Source 1: names-add.tsv
    assert!(capped_med.is_curated("臺灣藝大"), "names-add.tsv word must be curated");
    assert!(capped_med.is_curated("台灣藝大"), "names-add.tsv word must be curated");
    // Source 2: overlay-add.tsv `slang` ONLY vs non-slang (`wikt`, `manual`)
    assert!(capped_med.is_curated("不意外"), "overlay-add.tsv slang word must be curated");
    assert!(!capped_med.is_curated("一一對應"), "overlay-add.tsv wikt word must NOT be curated");
    assert!(!capped_med.is_curated("米雅歌"), "overlay-add.tsv manual word must NOT be curated");
    // Source 3: ROW_PACK pack words vs --extra-overlay
    assert!(lex_med.is_pack_word("鼻中膈矯正"));
    assert!(capped_med.is_curated("鼻中膈矯正"), "enabled medical pack word must be curated");
    assert!(!lex_med.is_pack_word("測試外掛詞彙"), "--extra-overlay must NOT set ROW_PACK");
    assert!(!capped_med.is_curated("測試外掛詞彙"), "--extra-overlay word must NOT be curated");
    // Source 4: active word-boost (`word-boost.tsv` + `<pack>-boost.tsv`)
    assert!(capped_med.is_curated("屏大"), "active word-boost.tsv word must be curated");
    assert!(capped_med.is_curated("白質"), "active medical-boost.tsv word must be curated");
    // Toggling word-boost off or to 0.0 removes boost-only words from is_curated (while keeping names/slang/packs).
    capped_med.set_word_boost(false, WORD_BOOST);
    assert!(!capped_med.is_curated("屏大"), "disabled word-boost must NOT be curated");
    assert!(!capped_med.is_curated("白質"), "disabled medical-boost must NOT be curated");
    assert!(capped_med.is_curated("不意外"), "slang remains curated when boost is off");
    capped_med.set_word_boost(true, 0.0);
    assert!(!capped_med.is_curated("屏大"), "0.0 word-boost must NOT be curated");
    assert!(!capped_med.is_curated("白質"), "0.0 medical-boost must NOT be curated");
    capped_med.set_word_boost(true, WORD_BOOST);
    assert!(capped_med.is_curated("白質"), "re-enabled word-boost is curated again");

    // 3. `--no-names` omits names-add.tsv while preserving slang, packs, and base word-boost.
    let (lex_nonames, layer_nonames) = load_lexicon_extra_detailed(&dir, Some((&pdir, med_mask)), None, false).unwrap();
    let ovl_nonames = capping_overlay_detailed(&dir, &layer_nonames).unwrap();
    let cur_nonames = load_curated_mask(&lex_nonames, &dir, false).unwrap();
    let wb_nonames = load_word_boosts(&dir, Some((&pdir, med_mask)), false, None).unwrap().1.unwrap();
    let capped_nonames = CappedLexicon::with_packs_ceil_curated(
        lex_nonames,
        &ovl_nonames,
        &pack_oov_rows,
        &lm,
        Some(&demote),
        None,
        Some(&cur_nonames),
    )
    .unwrap()
    .with_word_boost(&wb_nonames);
    capped_nonames.set_word_boost(true, WORD_BOOST);
    assert!(!capped_nonames.is_curated("臺灣藝大"), "--no-names must omit names-add.tsv");
    assert!(!capped_nonames.is_curated("台灣藝大"), "--no-names must omit names-add.tsv");
    assert!(capped_nonames.is_curated("不意外"), "--no-names keeps slang");
    assert!(capped_nonames.is_curated("鼻中膈矯正"), "--no-names keeps enabled packs");
    assert!(capped_nonames.is_curated("白質"), "--no-names keeps base word-boost");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "builds lexicon/predidx images on shipped data: make test-rust runs it")]
fn mapped_capped_core_and_engine_share_pack_switching_preserve_curated_parity() {
    let r = root();
    let src_dir = r.join("data/lexicon");
    let pdir = r.join("data/packs");
    let lm_path = r.join("data/lm/bigram.sjlm");
    let tl_path = r.join("data/lm/tinylm.sjtl");
    let col_path = r.join("data/lm/colloquial.sjlm");

    let tmp = make_temp_dir("mapped");
    for e in std::fs::read_dir(&src_dir).unwrap() {
        let e = e.unwrap();
        std::os::unix::fs::symlink(e.path(), tmp.0.join(e.file_name())).unwrap();
    }
    core::lexbin::write_atomic(&tmp.0.join(LEXICON_BIN_FILE), &core::lexbin::build_image(&tmp.0).unwrap()).unwrap();
    core::lexbin::write_atomic(&tmp.0.join(PREDIDX_BIN_FILE), &core::predidx::build_image(&tmp.0, &lm_path).unwrap()).unwrap();

    // Verify mapped load_capped_core vs text capped_core_streamed parity for is_curated.
    let lm = Lm::load(&lm_path).unwrap();
    let demote = Demote::parse(&std::fs::read_to_string(src_dir.join("demote.tsv")).unwrap()).unwrap();
    let def_mask = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;
    let med_mask = def_mask | PACK_MEDICAL;

    let (lex_mapped, _) = load_lexicon_packs_detailed(&tmp.0, Some((&pdir, med_mask))).unwrap();
    assert_eq!(lex_mapped.core_source(), "mmap");
    let core_mapped = Arc::new(load_capped_core(&lex_mapped.core_view(), &tmp.0, &lm, Some(&demote)).unwrap());
    assert_eq!((core_mapped.source(), core_mapped.index_source()), ("mmap", "mmap"));
    let capped_mapped = CappedLexicon::layered(lex_mapped, core_mapped, &lm, Some(&demote)).unwrap();

    let (lex_text, _) = load_lexicon_packs_detailed(&src_dir, Some((&pdir, med_mask))).unwrap();
    assert_eq!(lex_text.core_source(), "text");
    let core_text = Arc::new(capped_core_streamed(&lex_text.core_view(), &src_dir, &lm, Some(&demote)).unwrap());
    assert_eq!(core_text.source(), "text");
    let capped_text = CappedLexicon::layered(lex_text, core_text, &lm, Some(&demote)).unwrap();

    for w in ["臺灣藝大", "台灣藝大", "不意外", "鼻中膈矯正", "一一對應", "米雅歌"] {
        assert_eq!(
            capped_mapped.is_curated(w),
            capped_text.is_curated(w),
            "mapped vs text is_curated mismatch for {w}"
        );
    }
    assert!(capped_mapped.is_curated("臺灣藝大"));
    assert!(capped_mapped.is_curated("不意外"));
    assert!(capped_mapped.is_curated("鼻中膈矯正"));
    assert!(!capped_mapped.is_curated("一一對應"));

    // Verify mapped Engine (`capped_source() == "mmap"`) + `Engine::new_shared` pack switching (enabling/disabling PACK_MEDICAL).
    let mut e_def = Engine::new_with_packs(&tmp.0, Layout::Standard, Some((&pdir, def_mask))).unwrap();
    e_def.load_lm(&lm_path).unwrap();
    e_def.load_tinylm(&tl_path).unwrap();
    e_def.load_colloquial(&col_path).unwrap();
    e_def.set_profile(Profile::Formal).unwrap();
    e_def.set_rerank(true).unwrap();
    assert_eq!((e_def.lexicon_source(), e_def.predidx_source(), e_def.capped_source()), ("mmap", "mmap", "mmap"));

    let shared = e_def.share().unwrap();
    let mut e_med = Engine::new_shared(&shared, Layout::Standard, Some((&pdir, med_mask))).unwrap();
    e_med.set_profile(Profile::Formal).unwrap();
    e_med.set_rerank(true).unwrap();
    assert_eq!((e_med.lexicon_source(), e_med.predidx_source(), e_med.capped_source()), ("mmap", "mmap", "mmap"));

    let mut e_back = Engine::new_shared(&e_med.share().unwrap(), Layout::Standard, Some((&pdir, def_mask))).unwrap();
    e_back.set_profile(Profile::Formal).unwrap();
    e_back.set_rerank(true).unwrap();

    // `鼻中膈` is in medical-add.tsv (not core); `白質` is in medical-boost.tsv.
    // Check `rerank_pattern` with synthetic ng gap 0.0 vs curated span: when medical pack is on,
    // `鼻中膈矯正` is protected from splitting to `鼻 中 膈 矯 正` or `比 中 格 ...` if LL gain < 3.0;
    // when switched back off (`e_back`), `鼻中膈矯正` is not in medical pack so `is_pack_word` is false.
    let run_zhuyin = |e: &mut Engine, syls: &str| -> String {
        e.reset(ResetMode::Discard);
        let mut shown = String::new();
        for k in syls.split(' ').flat_map(keys_of) {
            shown = e.key(k).unwrap().preedit;
            if let Some(job) = e.take_rerank_job() {
                if let Some(o) = e.apply_rerank(job.run()).unwrap() {
                    shown = o.preedit;
                }
            }
        }
        shown
    };
    // Both `e_def` and `e_back` have identical pack mask (`def_mask`): verify `e_back` matches `e_def` on medical & names inputs,
    // and `e_med` shows the medical pack's word (`鼻中膈矯正`) cleanly without stale pack/boost bits.
    let med_out = run_zhuyin(&mut e_med, "ㄅㄧˊ ㄓㄨㄥ ㄍㄜˊ ㄐㄧㄠˇ ㄓㄥˋ");
    assert_eq!(med_out, "鼻中膈矯正");
    let def_out = run_zhuyin(&mut e_def, "ㄅㄧˊ ㄓㄨㄥ ㄍㄜˊ ㄐㄧㄠˇ ㄓㄥˋ");
    let back_out = run_zhuyin(&mut e_back, "ㄅㄧˊ ㄓㄨㄥ ㄍㄜˊ ㄐㄧㄠˇ ㄓㄥˋ");
    assert_eq!(def_out, back_out, "new_shared pack switch off must not leak medical pack/boost state");
    assert_ne!(med_out, def_out, "premise: medical pack changes 鼻中膈矯正");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "loads shipped lexicon + TinyLm: make test-rust runs it")]
fn real_shipped_engine_and_rerank_pattern_protect_curated_medical_span() {
    let r = root();
    let dir = r.join("data/lexicon");
    let pdir = r.join("data/packs");
    let lm_path = r.join("data/lm/bigram.sjlm");
    let tl_path = r.join("data/lm/tinylm.sjtl");
    let col_path = r.join("data/lm/colloquial.sjlm");
    let med_mask = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL;

    let mut e = Engine::new_with_packs(&dir, Layout::Standard, Some((&pdir, med_mask))).unwrap();
    e.load_lm(&lm_path).unwrap();
    e.load_tinylm(&tl_path).unwrap();
    e.load_colloquial(&col_path).unwrap();
    e.set_profile(Profile::Formal).unwrap();
    e.set_rerank(true).unwrap();

    // `癌友` (2 chars, in medical-add.tsv) and `原廠藥` (3 chars, in medical-add.tsv):
    // without GAMMA_SPLIT=3.0, Formal TinyLm overturns both (gain 1.307 and 1.154 < 3.0);
    // with GAMMA_SPLIT=3.0, Zhuyin Engine protects both.
    let type_zhuyin = |e: &mut Engine, syls: &str| -> String {
        e.reset(ResetMode::Discard);
        let mut shown = String::new();
        for k in syls.split(' ').flat_map(keys_of) {
            shown = e.key(k).unwrap().preedit;
            if let Some(job) = e.take_rerank_job() {
                if let Some(o) = e.apply_rerank(job.run()).unwrap() {
                    shown = o.preedit;
                }
            }
        }
        shown
    };
    assert_eq!(type_zhuyin(&mut e, "ㄞˊ ㄧㄡˇ"), "癌友", "Zhuyin Engine protects curated medical word 癌友 in Formal");
    assert_eq!(type_zhuyin(&mut e, "ㄩㄢˊ ㄔㄤˇ ㄧㄠˋ"), "原廠藥", "Zhuyin Engine protects curated medical word 原廠藥 in Formal");

    // Verify synchronous `Engine::rerank_pattern` protects curated span ("原廠藥") vs split homophone ("原場要")
    // when TinyLm's LL advantage is < 3.0.
    let pat_pick = e.rerank_pattern(&[("原廠藥".to_string(), -1.0), ("原場要".to_string(), -1.05)]);
    assert_eq!(pat_pick, Some(0), "Engine::rerank_pattern must protect curated span 原廠藥");
}
