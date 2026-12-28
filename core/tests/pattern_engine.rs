//! Integration tests for `Engine`'s pattern-input methods (`pattern_index`, `decode_pattern`,
//! `pattern_words`, `rerank_pattern`) against the real lexicon and models in `data/lm/`.
use core::engine::{Engine, Layout, Shared, PACK_ACG, PACK_BEAUTY, PACK_IT, PACK_MEME};
use core::lm::Profile;
use core::pattern::Unit;
use core::tinylm::{RerankLevel, TOPK};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

const DEFAULT_PACKS: u32 = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn lm_path() -> Option<PathBuf> {
    let p = root().join("data/lm/bigram.sjlm");
    p.exists().then_some(p)
}

/// Loads the real lexicon and models once per test binary; returns `None` if `data/lm/bigram.sjlm` is absent.
fn shared() -> Option<&'static Shared> {
    static S: OnceLock<Option<Shared>> = OnceLock::new();
    S.get_or_init(|| {
        let lm = lm_path()?;
        let r = root();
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
        e.share()
    })
    .as_ref()
}

fn build_engine(rerank: bool) -> Option<Engine> {
    let s = shared()?;
    let packs = root().join("data/packs");
    let mut e = Engine::new_shared(s, Layout::Standard, Some((&packs, DEFAULT_PACKS))).expect("new_shared");
    e.set_demote(true).expect("set_demote");
    e.set_profile(Profile::Chat).expect("set_profile");
    e.set_rerank(rerank).expect("set_rerank");
    e.set_rerank_level(RerankLevel::Standard).expect("set_rerank_level");
    Some(e)
}

fn full_units(syls: &[&str]) -> Vec<Unit> {
    syls.iter().map(|s| Unit::Full((*s).to_string())).collect()
}

#[test]
fn pattern_before_lm_loaded() {
    let lex_dir = root().join("data/lexicon");
    if !lex_dir.join("bopomola-data.txt").exists() && !lex_dir.join("lexicon-core.sjlx").exists() {
        return;
    }
    let mut e = Engine::new(&lex_dir, Layout::Standard).expect("Engine::new");
    assert!(e.pattern_index().is_none());
    assert!(e.decode_pattern(&full_units(&["ㄋㄧ", "ㄏㄠ"]), 5).is_err());
    assert!(e.pattern_words(&full_units(&["ㄒㄧㄥ", "ㄑㄧ"]), 10).is_empty());
    assert!(e.rerank_pattern(&[("你好".into(), -1.0), ("擬好".into(), -2.0)]).is_none());
}

#[test]
fn pattern_index_is_cached() {
    let Some(mut e) = build_engine(false) else {
        eprintln!("skipping pattern_index_is_cached: data/lm/bigram.sjlm missing");
        return;
    };
    let first = e.pattern_index().expect("pattern_index first");
    let second = e.pattern_index().expect("pattern_index second");
    assert!(Arc::ptr_eq(&first, &second), "pattern_index should return the same cached Arc");
}

#[test]
fn decode_pattern_nihao() {
    let Some(mut e) = build_engine(false) else {
        eprintln!("skipping decode_pattern_nihao: data/lm/bigram.sjlm missing");
        return;
    };
    let res = e.decode_pattern(&full_units(&["ㄋㄧ", "ㄏㄠ"]), 8).expect("decode_pattern 你好");
    assert!(!res.is_empty());
    assert_eq!(res[0].0, "你好", "top candidates: {res:?}");
}

#[test]
fn decode_pattern_sentence_and_timing() {
    let Some(mut e) = build_engine(false) else {
        eprintln!("skipping decode_pattern_sentence_and_timing: data/lm/bigram.sjlm missing");
        return;
    };
    let units = full_units(&["ㄨㄛ", "ㄗㄨㄟ", "ㄒㄧ", "ㄏㄨㄢ", "ㄑㄩ", "ㄊㄞ", "ㄨㄢ"]);
    // Warm-up (also builds and caches PatternIndex).
    let res = e.decode_pattern(&units, 8).expect("decode_pattern 我最喜歡去台灣");
    let top3: Vec<&str> = res.iter().take(3).map(|(t, _)| t.as_str()).collect();
    assert!(
        top3.contains(&"我最喜歡去台灣"),
        "expected 我最喜歡去台灣 in top 3, got: {top3:?} (all: {res:?})"
    );

    const RUNS: u32 = 20;
    let start = Instant::now();
    for _ in 0..RUNS {
        let out = e.decode_pattern(&units, 8).expect("timed decode_pattern");
        assert!(!out.is_empty());
    }
    let avg = start.elapsed() / RUNS;
    eprintln!("decode_pattern(7 units, 我最喜歡去台灣) avg over {RUNS} runs: {:.3} ms", avg.as_secs_f64() * 1000.0);
}

#[test]
fn decode_pattern_abbreviations_shibushi() {
    let Some(mut e) = build_engine(false) else {
        eprintln!("skipping decode_pattern_abbreviations_shibushi: data/lm/bigram.sjlm missing");
        return;
    };
    let units = [
        Unit::Abbr(vec!['ㄕ', 'ㄙ']),
        Unit::Abbr(vec!['ㄅ']),
        Unit::Abbr(vec!['ㄕ', 'ㄙ']),
    ];
    let res = e.decode_pattern(&units, 8).expect("decode_pattern 是不是");
    assert!(!res.is_empty());
    assert_eq!(res[0].0, "是不是", "top candidates: {res:?}");
}

#[test]
fn pattern_words_xingqi() {
    let Some(mut e) = build_engine(false) else {
        eprintln!("skipping pattern_words_xingqi: data/lm/bigram.sjlm missing");
        return;
    };
    let words = e.pattern_words(&full_units(&["ㄒㄧㄥ", "ㄑㄧ"]), 10);
    assert!(words.len() <= 10);
    assert!(
        words.iter().any(|(w, _)| w == "星期"),
        "expected 星期 in pattern_words, got: {words:?}"
    );
}

#[test]
fn rerank_pattern_behavior() {
    let Some(mut e) = build_engine(true) else {
        eprintln!("skipping rerank_pattern_behavior: data/lm/bigram.sjlm missing");
        return;
    };
    if !root().join("data/lm/tinylm.sjtl").exists() {
        eprintln!("skipping rerank_pattern_behavior: data/lm/tinylm.sjtl missing");
        return;
    }
    let units = full_units(&["ㄨㄛ", "ㄗㄨㄟ", "ㄒㄧ", "ㄏㄨㄢ", "ㄑㄩ", "ㄊㄞ", "ㄨㄢ"]);
    let cands = e.decode_pattern(&units, 12).expect("decode_pattern for rerank");
    assert!(cands.len() >= 2, "need at least 2 candidates, got {}", cands.len());

    // Empty or single candidate -> None.
    assert_eq!(e.rerank_pattern(&[]), None);
    assert_eq!(e.rerank_pattern(&cands[..1]), None);

    // Several candidates with small model loaded and rerank on (Chat + colloquial) -> Some(i) with i < min(len, TOPK).
    let picked = e.rerank_pattern(&cands);
    let bound = cands.len().min(TOPK);
    assert!(
        matches!(picked, Some(i) if i < bound),
        "expected Some(i) with i < {bound}, got {picked:?}"
    );

    // Formal profile (plain TinyLm::rerank without colloquial term) and non-empty left context.
    e.set_profile(Profile::Formal).expect("set_profile Formal");
    e.set_left_context("今天");
    let picked_formal = e.rerank_pattern(&cands);
    assert!(
        matches!(picked_formal, Some(i) if i < bound),
        "expected Some(i) with i < {bound} in Formal, got {picked_formal:?}"
    );

    // Turning rerank off -> None.
    e.set_rerank(false).expect("set_rerank false");
    assert_eq!(e.rerank_pattern(&cands), None);
}
