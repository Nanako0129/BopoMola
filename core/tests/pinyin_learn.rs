//! Pinyin mode user learning (docs/spec/pinyin.md §4.1, docs/spec/learning.md), against the real lexicon and models in `data/lm/`.
use core::engine::{Engine, Key, KeyKind, Layout, Output, ResetMode, Shared, PACK_ACG, PACK_BEAUTY, PACK_IT, PACK_MEME, PAGE_SIZE};
use core::lm::Profile;
use core::tinylm::RerankLevel;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

const DEFAULT_PACKS: u32 = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn shared() -> Option<&'static Shared> {
    static S: OnceLock<Option<Shared>> = OnceLock::new();
    S.get_or_init(|| {
        let r = root();
        let lm = r.join("data/lm/bigram.sjlm");
        if !lm.exists() {
            return None;
        }
        let packs = r.join("data/packs");
        let mut e = Engine::new_with_packs(&r.join("data/lexicon"), Layout::Standard, Some((&packs, DEFAULT_PACKS))).expect("build engine");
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

fn engine() -> Option<Engine> {
    let s = shared()?;
    let packs = root().join("data/packs");
    let mut e = Engine::new_shared(s, Layout::Pinyin, Some((&packs, DEFAULT_PACKS))).expect("new_shared");
    e.set_demote(true).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    e.set_rerank(true).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();
    e.set_learning(true);
    e.set_today(Some(20_000));
    Some(e)
}

fn ch(e: &mut Engine, c: char) -> Output {
    e.key(Key::ch(c, 0)).unwrap()
}

fn typ(e: &mut Engine, s: &str) -> Output {
    let mut last = None;
    for c in s.chars() {
        last = Some(ch(e, c));
    }
    last.expect("something typed")
}

fn special(e: &mut Engine, kind: KeyKind) -> Output {
    e.key(Key::new(kind)).unwrap()
}

/// Finds `want` across candidate pages (paging forward with `=`) and picks it; panics if not found.
fn pick_candidate(e: &mut Engine, mut out: Output, want: &str) -> Output {
    loop {
        if let Some(i) = out.candidates.iter().position(|c| c == want) {
            return e.pick(i).unwrap().expect("candidate on current page");
        }
        let next_first = out.first as usize + PAGE_SIZE;
        if next_first >= out.total as usize {
            panic!("candidate {want:?} not found (total {})", out.total);
        }
        out = e.page(1).unwrap().expect("next page");
    }
}

fn tmp_dir(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("shanjie-pinyin-learn-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn non_first_pick_becomes_first_and_shares_with_abbr_and_typo() {
    let Some(mut e) = engine() else { return };
    let o = typ(&mut e, "shiyan");
    let first = o.candidates[0].clone();
    let target = "誓言";
    assert_ne!(first, target, "baseline top candidate should differ from {target}");

    let o = pick_candidate(&mut e, o, target);
    assert_eq!(o.commit, target);
    assert!(
        e.learner().records().iter().any(|r| r.word == target && r.context == "^>$" && r.reading == ["ㄕˋ", "ㄧㄢˊ"]),
        "expected toned lexicon reading stored under ^>$"
    );

    // Same full pinyin: learned word is now #1 (protected by learning guard from semantic rerank too).
    let o = typ(&mut e, "shiyan");
    assert_eq!(o.candidates[0], target, "full pinyin shiyan should rank {target} first");
    special(&mut e, KeyKind::Esc);

    // Initial-only abbreviation `sy`: shares the same reading record.
    let o = typ(&mut e, "sy");
    assert_eq!(o.candidates[0], target, "abbr sy should rank {target} first");
    special(&mut e, KeyKind::Esc);

    // Typo `siyan` (s/sh confusion): shares the same reading record.
    let o = typ(&mut e, "siyan");
    assert_eq!(o.candidates[0], target, "typo siyan should rank {target} first");
    special(&mut e, KeyKind::Esc);
}

#[test]
fn repick_back_to_original_halves_displaced_across_tones() {
    let Some(mut e) = engine() else { return };
    let o = typ(&mut e, "shiyan");
    let orig = o.candidates[0].clone();
    assert_ne!(orig, "誓言");
    pick_candidate(&mut e, o, "誓言");

    let o = typ(&mut e, "shiyan");
    assert_eq!(o.candidates[0], "誓言");
    // Re-pick the original top candidate (different tones vs 誓言's ㄕˋ-ㄧㄢˊ).
    let o = pick_candidate(&mut e, o, &orig);
    assert_eq!(o.commit, orig);

    let shiyan_w = e
        .learner()
        .records()
        .iter()
        .find(|r| r.word == "誓言" && r.context == "^>$")
        .map(|r| r.weight)
        .expect("誓言 record still present");
    assert!((shiyan_w - 0.5).abs() < 1e-6, "displaced word weight should be halved to 0.5, got {shiyan_w}");

    let o = typ(&mut e, "shiyan");
    assert_eq!(o.candidates[0], orig, "re-picked original word should be #1 again");
    special(&mut e, KeyKind::Esc);
}

#[test]
fn picking_first_candidate_adds_no_record() {
    let Some(mut e) = engine() else { return };
    let o = typ(&mut e, "shiyan");
    let first = o.candidates[0].clone();
    let o = special(&mut e, KeyKind::Space);
    assert_eq!(o.commit, first);
    assert!(e.learner().is_empty(), "direct Space on #1 adds no record");

    typ(&mut e, "womenmingtian");
    let o = ch(&mut e, '1');
    assert_eq!(o.commit, "我們明天");
    assert!(e.learner().is_empty(), "direct digit 1 on #1 adds no record");

    // Picking a prefix word that matches sentence #1's own first word, then #1 for the rest, adds no record.
    let o = typ(&mut e, "womenmingtian");
    assert_eq!(o.candidates[0], "我們明天");
    let o = pick_candidate(&mut e, o, "我們");
    assert_eq!(o.preedit, "我們mingtian");
    let o = special(&mut e, KeyKind::Space);
    assert_eq!(o.commit, "我們明天");
    assert!(e.learner().is_empty(), "picking unchanged prefix word + #1 rest adds no record");
}

#[test]
fn sentence_two_to_four_learns_only_differing_segments() {
    let Some(mut e) = engine() else { return };
    // Find a multi-word input where sentence #1 and one of #2..#4 share a leading word and differ later.
    let o = typ(&mut e, "womenkaishishiyan");
    assert!(o.candidates.len() >= 2);
    let top = o.candidates[0].clone();
    assert!(top.starts_with("我們開始"), "unexpected top sentence: {top}");
    let alt_idx = (1..o.candidates.len().min(4))
        .find(|&i| o.candidates[i].starts_with("我們開始") && o.candidates[i] != top)
        .expect("expected a sentence #2..#4 sharing 我們開始");
    let alt = o.candidates[alt_idx].clone();

    let o = e.pick(alt_idx).unwrap().unwrap();
    assert_eq!(o.commit, alt);
    assert!(!e.learner().is_empty(), "differing segment should be learned");
    assert!(
        !e.learner().records().iter().any(|r| r.word == "我們" || r.word == "開始"),
        "unchanged leading words should not be recorded"
    );

    let o = typ(&mut e, "womenkaishishiyan");
    assert_eq!(o.candidates[0], alt, "chosen sentence #2..#4 should now rank #1");
    special(&mut e, KeyKind::Esc);
}

#[test]
fn prefix_word_then_rest_learns_each_segment() {
    let Some(mut e) = engine() else { return };
    let o = typ(&mut e, "shiyanjinian");
    assert_ne!(o.candidates[0], "誓言紀念");
    // Step 1: pick non-#1 prefix word 誓言 for shiyan.
    let o = pick_candidate(&mut e, o, "誓言");
    assert_eq!(o.preedit, "誓言jinian");
    // Step 2: pick a non-#1 candidate for jinian (whatever is at index 1).
    let second_rest = o.candidates[1].clone();
    assert_ne!(second_rest, o.candidates[0]);
    let o = e.pick(1).unwrap().unwrap();
    assert_eq!(o.commit, format!("誓言{second_rest}"));

    // Both segments learned: 誓言 under ^>$ and second_rest under context 誓言.
    assert!(e.learner().records().iter().any(|r| r.word == "誓言" && r.context == "^>$"));
    assert!(e.learner().records().iter().any(|r| r.word == second_rest && r.context == "誓言"));

    let o = typ(&mut e, "shiyanjinian");
    assert_eq!(o.candidates[0], format!("誓言{second_rest}"));
    special(&mut e, KeyKind::Esc);
}

#[test]
fn different_contexts_are_separated_and_single_char_rule_holds() {
    let Some(mut e) = engine() else { return };
    e.set_left_context("我的");
    let o = typ(&mut e, "shiyan");
    let base_wd = o.candidates[0].clone();
    assert_ne!(base_wd, "誓言");
    pick_candidate(&mut e, o, "誓言");
    assert!(e.learner().records().iter().any(|r| r.word == "誓言" && r.context == "我的"));

    // Same context: 誓言 is #1.
    e.set_left_context("我的");
    let o = typ(&mut e, "shiyan");
    assert_eq!(o.candidates[0], "誓言");
    special(&mut e, KeyKind::Esc);

    // Different two-char context (different last char too): 誓言 is NOT #1.
    e.set_left_context("這個");
    let o = typ(&mut e, "shiyan");
    assert_ne!(o.candidates[0], "誓言");
    special(&mut e, KeyKind::Esc);

    // Sentence start (no left context): 誓言 is NOT #1.
    let o = typ(&mut e, "shiyan");
    assert_ne!(o.candidates[0], "誓言");
    special(&mut e, KeyKind::Esc);

    // Single-character rule: not learned at sentence start or after 1 Han char; learned after 2 Han chars.
    let Some(mut e2) = engine() else { return };
    let o = typ(&mut e2, "shi");
    let alt_char = o.candidates.iter().skip(1).find(|c| c.chars().count() == 1 && **c != o.candidates[0]).unwrap().clone();
    pick_candidate(&mut e2, o, &alt_char);
    assert!(e2.learner().is_empty(), "single char at sentence start is not learned");

    e2.set_left_context("我");
    let o = typ(&mut e2, "shi");
    pick_candidate(&mut e2, o, &alt_char);
    assert!(e2.learner().is_empty(), "single char after 1 Han char is not learned");

    e2.set_left_context("我們");
    let o = typ(&mut e2, "shi");
    let alt2 = o.candidates.iter().skip(1).find(|c| c.chars().count() == 1 && **c != o.candidates[0]).unwrap().clone();
    pick_candidate(&mut e2, o, &alt2);
    assert!(e2.learner().records().iter().any(|r| r.word == alt2 && r.context == "我們"));

    e2.set_left_context("我們");
    let o = typ(&mut e2, "shi");
    assert_eq!(o.candidates[0], alt2, "single char learned after 2 Han chars should rank #1");
    special(&mut e2, KeyKind::Esc);
}

#[test]
fn privacy_gate_and_learning_read_mask() {
    let Some(mut e) = engine() else { return };
    e.set_learning(false);
    let o = typ(&mut e, "shiyan");
    pick_candidate(&mut e, o, "誓言");
    assert!(e.learner().is_empty(), "learning off at pick/commit records nothing");

    // Turned off mid-composition after picking a non-#1 prefix word drops pending learns.
    e.set_learning(true);
    let o = typ(&mut e, "shiyanmingtian");
    let _ = pick_candidate(&mut e, o, "誓言");
    e.set_learning(false);
    // Turning learning back on before commit must NOT revive dropped pending learns.
    e.set_learning(true);
    let o = special(&mut e, KeyKind::Space);
    assert_eq!(o.commit, "誓言明天");
    assert!(e.learner().is_empty(), "pending learns dropped by set_learning(false) stay dropped");

    // Learn normally, then mask reads with set_learning_read(false).
    let o = typ(&mut e, "shiyan");
    let orig = o.candidates[0].clone();
    assert_ne!(orig, "誓言");
    pick_candidate(&mut e, o, "誓言");
    assert!(!e.learner().is_empty());

    e.set_learning_read(false);
    let o = typ(&mut e, "shiyan");
    assert_eq!(o.candidates[0], orig, "set_learning_read(false) hides learned records");
    special(&mut e, KeyKind::Esc);

    e.set_learning_read(true);
    let o = typ(&mut e, "shiyan");
    assert_eq!(o.candidates[0], "誓言", "set_learning_read(true) restores learned records");
    special(&mut e, KeyKind::Esc);
}

#[test]
fn esc_reset_and_backspace_do_not_learn() {
    let Some(mut e) = engine() else { return };

    // Esc after picking non-#1 prefix word.
    let o = typ(&mut e, "shiyanmingtian");
    pick_candidate(&mut e, o, "誓言");
    special(&mut e, KeyKind::Esc);
    assert!(e.learner().is_empty(), "Esc must not learn");

    // Reset (Commit and Discard) after picking non-#1 prefix word.
    let o = typ(&mut e, "shiyanmingtian");
    pick_candidate(&mut e, o, "誓言");
    let r = e.reset(ResetMode::Commit);
    assert_eq!(r.commit, "誓言mingtian");
    assert!(e.learner().is_empty(), "reset(Commit) must not learn");

    let o = typ(&mut e, "shiyanmingtian");
    pick_candidate(&mut e, o, "誓言");
    e.reset(ResetMode::Discard);
    assert!(e.learner().is_empty(), "reset(Discard) must not learn");

    // Backspace deleting into the picked word drops its pending learn.
    let o = typ(&mut e, "shiyanmingtian");
    pick_candidate(&mut e, o, "誓言");
    for _ in 0.."mingtian".len() {
        special(&mut e, KeyKind::Backspace);
    }
    let o = special(&mut e, KeyKind::Backspace);
    assert_eq!(o.preedit, "誓");
    let o = special(&mut e, KeyKind::Enter);
    assert_eq!(o.commit, "誓");
    assert!(e.learner().is_empty(), "Backspace into picked word drops its pending learn");
}

#[test]
fn persistence_round_trip_clear_and_panic_safety() {
    let Some(mut e) = engine() else { return };
    let dir = tmp_dir("persist");
    e.learning_open(&dir).expect("open fresh store");

    let o = typ(&mut e, "shiyan");
    let orig = o.candidates[0].clone();
    assert_ne!(orig, "誓言");
    pick_candidate(&mut e, o, "誓言");
    assert!(dir.join("learning.tsv").exists());

    // Reopen on a new engine: persisted record works for both full pinyin and abbr.
    let mut e2 = engine().unwrap();
    e2.learning_open(&dir).expect("reload store");
    let o = typ(&mut e2, "shiyan");
    assert_eq!(o.candidates[0], "誓言");
    special(&mut e2, KeyKind::Esc);
    let o = typ(&mut e2, "sy");
    assert_eq!(o.candidates[0], "誓言");
    special(&mut e2, KeyKind::Esc);

    // Clear removes memory and file.
    e2.learning_clear().expect("clear");
    assert!(!dir.join("learning.tsv").exists());
    let o = typ(&mut e2, "shiyan");
    assert_eq!(o.candidates[0], orig);
    special(&mut e2, KeyKind::Esc);

    // Injected panic inside learning still delivers the commit text.
    e2.inject_learn_panic();
    let o = typ(&mut e2, "shiyan");
    let o = pick_candidate(&mut e2, o, "誓言");
    assert_eq!(o.commit, "誓言");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zhuyin_mode_is_unaffected() {
    let Some(s) = shared() else { return };
    let packs = root().join("data/packs");
    let mut e = Engine::new_shared(s, Layout::Standard, Some((&packs, DEFAULT_PACKS))).expect("new_shared");
    e.set_learning(true);
    e.set_today(Some(20_000));
    // Type ㄕˊ ㄧㄢˋ (g 6 u 0 4) -> 實驗.
    for c in ['g', '6', 'u', '0', '4'] {
        ch(&mut e, c);
    }
    let o = special(&mut e, KeyKind::Enter);
    assert_eq!(o.commit, "實驗");
    assert!(e.learner().is_empty(), "zhuyin direct Enter without re-pick adds no record");
}

#[test]
fn punctuation_commit_learns_prior_prefix_pick() {
    let Some(mut e) = engine() else { return };
    let o = typ(&mut e, "shiyanmingtian");
    pick_candidate(&mut e, o, "誓言");
    let o = ch(&mut e, ',');
    assert_eq!(o.commit, "誓言明天，");
    assert!(e.learner().records().iter().any(|r| r.word == "誓言" && r.context == "^>$"));
    assert!(!e.learner().records().iter().any(|r| r.word == "明天"), "unchanged first sentence after prefix pick is not learned");
}
