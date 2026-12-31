//! Integration tests for read-only homophone inspector (`core/src/inspect.rs`, `#631`/`#632`).
use core::engine::{Engine, Key, KeyKind, Layout};
use core::inspect::*;
use core::learn::{Learner, Record, EN_PREFIX, NEWWORD, PRUNE_FLOOR};
use core::lm::{decode_segment_fuzzy, CappedLexicon, End, Learn, Lm, Profile, Sinit, LEARN_EPS_GLOBAL};
use core::{BEAM_S1, Lexicon};
use std::fs;
use std::path::Path;
use std::sync::{Arc, OnceLock};

struct Real {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
}

fn real() -> &'static Real {
    static R: OnceLock<Real> = OnceLock::new();
    R.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let dir = root.join("data/lexicon");
        let lm_dir = root.join("data/lm");
        let lex = core::engine::load_lexicon(&dir).unwrap();
        let mut lm = Lm::load(&lm_dir.join("bigram.sjlm")).unwrap();
        lm.add_kn(&fs::read(lm_dir.join("kn.sjkn")).unwrap()).unwrap();
        let overlay = fs::read_to_string(dir.join("overlay-add.tsv")).unwrap();
        let lm = Arc::new(lm);
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap());
        Real { lex, lm, capped }
    })
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let p = std::env::temp_dir().join(format!(
        "shanjie-inspect-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn make_engine() -> Engine {
    let r = real();
    let mut e = Engine::with_lexicon(r.lex.clone(), Layout::Standard);
    e.set_lm(r.lm.clone(), r.capped.clone());
    e
}

#[test]
fn inspect_without_lm_returns_err_and_unknown_query_returns_empty() {
    let e = Engine::with_lexicon(real().lex.clone(), Layout::Standard);
    assert!(matches!(e.inspect_reading("ㄧˋ ㄕㄡˇ", ""), Err(InspectError::NoLm)));

    let e2 = make_engine();
    let res = e2.inspect_reading("不存在的詞語甲乙丙", "").ok().unwrap();
    assert!(res.groups.is_empty());
}

#[test]
fn inspect_matches_lm_order_and_reports_decayed_exact_and_last_char_without_raw_context() {
    let today = core::learn::local_day();
    let reading: Vec<String> = ["ㄧˋ", "ㄕㄡˇ"].into_iter().map(String::from).collect();
    let mut e = make_engine();
    let clean = e.inspect_reading("ㄧˋ ㄕㄡˇ", "").ok().unwrap();
    assert_eq!(clean.groups.len(), 1);
    let g = &clean.groups[0];
    assert_eq!(g.reading, "ㄧˋ ㄕㄡˇ");
    assert!(!g.candidates.is_empty());
    // Verify ranks are strictly 1..=len and effective_score matches descending order.
    for (i, c) in g.candidates.iter().enumerate() {
        assert_eq!(c.rank as usize, i + 1);
        if i > 0 {
            assert!(g.candidates[i - 1].effective_score >= c.effective_score);
        }
    }
    // Compare top candidate against `lm::decode_segment_fuzzy` on the same reading.
    let decoded = decode_segment_fuzzy(
        &real().capped,
        &reading,
        &real().lm,
        real().lm.scoring(Profile::Chat),
        "<s>",
        End::Eos,
        BEAM_S1,
        None,
        true,
        0,
        core::fuzzy::DELTA_SOUND,
        None,
        None,
        None,
    )
    .unwrap();
    let top_one_word = decoded
        .iter()
        .find(|(_, ws)| ws.len() == 1)
        .map(|(_, ws)| ws[0].0.as_str().to_string())
        .unwrap();
    assert_eq!(g.candidates[0].word, top_one_word, "inspector rank 1 must match lm.rs 1-word winner");

    // Seed learning records: Exact (decayed, 14 days old), LastChar ("開心"), EN_PREFIX, and below PRUNE_FLOOR.
    let d = temp_dir("learn");
    let rec_exact = Record {
        context: "我讀".into(),
        reading: reading.clone(),
        word: "義守".into(),
        weight: 2.0,
        day: today - 14,
    };
    let rec_last = Record {
        context: "開心".into(),
        reading: reading.clone(),
        word: "義守".into(),
        weight: 2.0,
        day: today,
    };
    let rec_en = Record {
        context: format!("{EN_PREFIX}y"),
        reading: reading.clone(),
        word: "乙守".into(),
        weight: 5.0,
        day: today,
    };
    let rec_dead = Record {
        context: NEWWORD.into(),
        reading: reading.clone(),
        word: "死詞".into(),
        weight: PRUNE_FLOOR * 0.5,
        day: today,
    };
    let mut tsv = String::from("#shanjie-learning v1\n");
    for rec in [&rec_exact, &rec_last, &rec_en, &rec_dead] {
        tsv.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", rec.context, rec.reading.join("-"), rec.word, rec.weight, rec.day));
    }
    fs::write(d.join("learning.tsv"), tsv).unwrap();
    e.set_learning(true);
    e.set_learning_read(true);
    e.set_today(Some(today));
    e.learning_open(&d).unwrap();

    // 1. Exact decayed match under left_ctx = "我讀".
    let exact_res = e.inspect_reading("ㄧˋ ㄕㄡˇ", "我讀").ok().unwrap();
    let cand = exact_res.groups[0].candidates.iter().find(|c| c.word == "義守").unwrap();
    assert_eq!(cand.context_match, CTX_EXACT);
    assert!(cand.rule_flags & RULE_CONTEXT_LEARN != 0);
    assert!(cand.rule_flags & RULE_DECAYED != 0);
    assert!((cand.learned_weight - 1.0).abs() < 1e-6, "half-life decayed weight should be 1.0, got {}", cand.learned_weight);
    assert_eq!(cand.last_used_day, today - 14);
    assert!(!exact_res.groups[0].candidates.iter().any(|c| c.word == "死詞"), "< PRUNE_FLOOR must be excluded");

    // 2. LastChar match under left_ctx = "心": reports CTX_LAST_CHAR and NEVER leaks "開".
    let last_res = e.inspect_reading("ㄧˋ ㄕㄡˇ", "心").ok().unwrap();
    let cand_last = last_res.groups[0].candidates.iter().find(|c| c.word == "義守").unwrap();
    assert_eq!(cand_last.context_match, CTX_LAST_CHAR);
    assert!(cand_last.rule_flags & RULE_CONTEXT_LEARN != 0);
    assert!(cand_last.rule_flags & RULE_DECAYED == 0);
    assert!(last_res.groups[0].candidates.iter().all(|c| !c.word.contains('開')));
    assert!(!last_res.groups[0].reading.contains('開'));

    // 3. EN_PREFIX excluded even when Han-word query matches it.
    let en_res = e.inspect_reading("乙守", "").ok().unwrap();
    assert!(!en_res.groups.iter().any(|gr| gr.reading == "ㄧˋ ㄕㄡˇ"));

    // 4. learning_read = false short-circuits BOTH Han-word resolution and candidates (compare against clean engine with SAME left_ctx).
    let clean_ctx = make_engine().inspect_reading("ㄧˋ ㄕㄡˇ", "我讀").ok().unwrap();
    e.set_learning_read(false);
    let hidden = e.inspect_reading("ㄧˋ ㄕㄡˇ", "我讀").ok().unwrap();
    assert_eq!(hidden.groups.len(), clean_ctx.groups.len());
    assert_eq!(hidden.groups[0].candidates.len(), clean_ctx.groups[0].candidates.len());
    for (a, b) in hidden.groups[0].candidates.iter().zip(clean_ctx.groups[0].candidates.iter()) {
        assert_eq!(a.word, b.word);
        assert_eq!(a.rule_flags, b.rule_flags);
        assert_eq!(a.context_match, CTX_NONE);
        assert_eq!(a.learned_weight, 0.0);
        assert_eq!(a.last_used_day, 0);
    }

    let _ = fs::remove_dir_all(&d);
}

#[test]
fn inspect_han_word_resolution_and_suspended_user_word_exclusion() {
    let d = temp_dir("han");
    let mut e = make_engine();
    e.set_learning(true);
    e.set_learning_read(true);
    e.user_words_open(&d);
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();

    // Primary lexicon winner via O(1) by_word.
    let lex_res = e.inspect_reading("義守", "").ok().unwrap();
    assert!(lex_res.groups.iter().any(|gr| gr.reading == "ㄧˋ ㄕㄡˇ"));

    // UserWords-only Han word surfaces when learning_read == true, hidden when false.
    let uw_on = e.inspect_reading("閱心", "").ok().unwrap();
    assert_eq!(uw_on.groups.len(), 1);
    assert_eq!(uw_on.groups[0].reading, "ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(uw_on.groups[0].candidates[0].source, SRC_USER_WORD);
    assert!(uw_on.groups[0].candidates[0].rule_flags & RULE_USER_WORD != 0);

    e.set_learning_read(false);
    let uw_off = e.inspect_reading("閱心", "").ok().unwrap();
    assert!(uw_off.groups.is_empty());
    e.set_learning_read(true);

    // Positive Learner-only Han word (>= PRUNE_FLOOR, non-EN_PREFIX): surfaces when learning_read == true, hidden when false.
    let today = core::learn::local_day();
    let mut learn_tsv = String::from("#shanjie-learning v1\n");
    learn_tsv.push_str(&format!("{NEWWORD}\tㄆㄨˋ-ㄆㄞˋ-ㄒㄧㄣ\t瀑派心\t2.5\t{today}\n"));
    fs::write(d.join("learning.tsv"), learn_tsv).unwrap();
    e.set_today(Some(today));
    e.learning_open(&d).unwrap();
    let l_on = e.inspect_reading("瀑派心", "").ok().unwrap();
    assert_eq!(l_on.groups.len(), 1, "positive Learner-only Han word must resolve when learning_read == 1");
    assert_eq!(l_on.groups[0].reading, "ㄆㄨˋ ㄆㄞˋ ㄒㄧㄣ");
    assert!(l_on.groups[0].candidates.iter().any(|c| c.word == "瀑派心" && c.source == SRC_NEW_WORD));
    e.set_learning_read(false);
    let l_off = e.inspect_reading("瀑派心", "").ok().unwrap();
    assert!(l_off.groups.is_empty(), "positive Learner-only Han word must hide when learning_read == 0");
    e.set_learning_read(true);

    // Suspended user word exclusion in BOTH Han-word query and reading query:
    // make the user-words directory read-only so `user_word_remove` suspends in memory then fails disk write.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: reads the effective UID of this process with no side effects.
        if unsafe { geteuid() } != 0 {
            let perms_orig = fs::metadata(&d).unwrap().permissions();
            fs::set_permissions(&d, fs::Permissions::from_mode(0o500)).unwrap();
            let rm_res = e.user_word_remove("ㄩㄝˋ ㄒㄧㄣ", "閱心");
            assert!(rm_res.is_err(), "read-only store dir must make user_word_remove fail after suspending");
            assert_eq!(
                e.user_words_page(0, 100).total,
                1,
                "failed remove must leave entry suspended (still listed)"
            );
            let susp_han = e.inspect_reading("閱心", "").ok().unwrap();
            assert!(
                susp_han.groups.is_empty(),
                "suspended user word must be excluded from Han-word inspect_reading"
            );
            let susp_rd = e.inspect_reading("ㄩㄝˋ ㄒㄧㄣ", "").ok().unwrap();
            assert!(
                !susp_rd.groups.iter().flat_map(|g| &g.candidates).any(|c| c.word == "閱心"),
                "suspended user word must be excluded from reading inspect_reading"
            );
            fs::set_permissions(&d, perms_orig).unwrap();
        }
    }
    let _ = fs::remove_dir_all(&d);

    // Read-only guarantee: active composition + set_left_context untouched by inspect_reading.
    e.set_left_context("原本");
    let _ = e.key(Key::ch('v', 0)).unwrap();
    let before = e.key(Key::ch('u', 0)).unwrap();
    let _ = e.inspect_reading("ㄧˋ ㄕㄡˇ", "不同前文").ok().unwrap();
    let after = e.key(Key::new(KeyKind::Enter)).unwrap();
    assert!(!before.preedit.is_empty() && !after.commit.is_empty());
}

#[test]
fn inspect_full_engine_reordered_capped_lexicon_packs_and_variant_order() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let lex_dir = root.join("data/lexicon");
    let packs_dir = root.join("data/packs");
    let lm_path = root.join("data/lm/bigram.sjlm");
    let mut e = Engine::new_with_packs(&lex_dir, Layout::Standard, Some((&packs_dir, core::engine::PACK_MEDICAL))).unwrap();
    e.load_lm(&lm_path).unwrap();
    e.set_demote(true).unwrap();

    // 1. One-syllable readings with `with_reading` + `with_one_syllable` enabled via `Engine::load_lm`:
    // inspecting reordered 1-syllable readings must never panic (`one_syllable::check_use`) and must surface valid ranks.
    for syl in ["ㄕˋ", "ㄧˋ", "ㄉㄜ˙", "ㄨㄛˇ", "ㄐㄧㄝˇ", "ㄔㄤˊ"] {
        let res = e.inspect_reading(syl, "").ok().unwrap();
        assert_eq!(res.groups.len(), 1, "1-syllable reading {syl}");
        assert!(!res.groups[0].candidates.is_empty());
        assert_eq!(res.groups[0].candidates[0].rank, 1);
    }

    // 2. Base variant-order row (`ㄕ ㄆㄛˊ`: `溼婆` reduced vs `濕婆`): `RULE_VARIANT_ORDER` must fire on `溼婆` only.
    let vo = e.inspect_reading("ㄕ ㄆㄛˊ", "").ok().unwrap();
    assert_eq!(vo.groups.len(), 1);
    let less = vo.groups[0].candidates.iter().find(|c| c.word == "溼婆").expect("溼婆 present");
    let more = vo.groups[0].candidates.iter().find(|c| c.word == "濕婆").expect("濕婆 present");
    assert!(less.rule_flags & RULE_VARIANT_ORDER != 0, "base variant-order less word must set RULE_VARIANT_ORDER");
    assert_eq!(more.rule_flags & RULE_VARIANT_ORDER, 0, "preferred variant must not set RULE_VARIANT_ORDER");

    // 3. Base lexicon entries sharing a reading with an enabled domain pack must still report `SRC_BASE` (not `SRC_OVERLAY`),
    // while pack entries on the same reading report `SRC_PACK`.
    let med_tsv = fs::read_to_string(packs_dir.join("medical-add.tsv")).unwrap();
    let mut tested_shared_reading = false;
    for line in med_tsv.lines() {
        let mut cols = line.split('\t');
        let (Some(rd), Some(pack_word)) = (cols.next(), cols.next()) else { continue };
        if rd.starts_with('#') || rd.is_empty() {
            continue;
        }
        let query = rd.replace('-', " ");
        let Ok(res) = e.inspect_reading(&query, "") else { continue };
        let Some(g) = res.groups.first() else { continue };
        if g.candidates.iter().any(|c| c.word == pack_word && c.source == SRC_PACK)
            && g.candidates.iter().any(|c| c.source == SRC_BASE)
        {
            tested_shared_reading = true;
            break;
        }
    }
    assert!(
        tested_shared_reading,
        "must find a reading shared by a base lexicon entry (SRC_BASE) and a PACK_MEDICAL entry (SRC_PACK)"
    );
}

#[test]
fn inspect_effective_score_matches_lm_with_learning() {
    let r = real();
    let today = core::learn::local_day();
    let reading: Vec<String> = ["ㄧˋ", "ㄕㄡˇ"].into_iter().map(String::from).collect();
    let d = temp_dir("eff");
    let mut tsv = String::from("#shanjie-learning v1\n");
    tsv.push_str(&format!("我讀\tㄧˋ-ㄕㄡˇ\t義守\t3.0\t{today}\n"));
    fs::write(d.join("learning.tsv"), tsv).unwrap();
    let mut e = make_engine();
    e.set_learning(true);
    e.set_learning_read(true);
    e.set_today(Some(today));
    e.learning_open(&d).unwrap();
    let res = e.inspect_reading("ㄧˋ ㄕㄡˇ", "我讀").ok().unwrap();
    let learner = Learner::from_records(vec![Record {
        context: "我讀".into(),
        reading: reading.clone(),
        word: "義守".into(),
        weight: 3.0,
        day: today,
    }]);
    let learn = Learn {
        learner: &learner,
        before: "我讀",
        after: None,
        today,
        eps_global: LEARN_EPS_GLOBAL,
        sinit: Sinit::Off,
        user: None,
    };
    let decoded = decode_segment_fuzzy(
        &r.capped,
        &reading,
        &r.lm,
        r.lm.scoring(Profile::Chat),
        "<s>",
        End::Eos,
        BEAM_S1,
        Some(&learn),
        true,
        0,
        core::fuzzy::DELTA_SOUND,
        None,
        None,
        None,
    )
    .unwrap();
    let top_one = decoded.iter().find(|(_, ws)| ws.len() == 1).unwrap();
    assert_eq!(res.groups[0].candidates[0].word, top_one.1[0].0.as_str());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn inspect_entry_source_global_flag_and_tie_order() {
    let today = core::learn::local_day();
    // 1. Global learning hit with default `eps_global == 0.0` must report `CTX_GLOBAL` and weight/day
    //    without setting `RULE_GLOBAL_LEARN` (because `lp` was not raised).
    let d_glob = temp_dir("global-zero-eps");
    let tsv = format!("#shanjie-learning v1\n\tㄧˋ-ㄕㄡˇ\t義守\t3.0\t{today}\n");
    fs::write(d_glob.join("learning.tsv"), tsv).unwrap();
    let mut e_glob = make_engine();
    e_glob.set_learning(true);
    e_glob.set_learning_read(true);
    e_glob.set_today(Some(today));
    e_glob.learning_open(&d_glob).unwrap();
    let g_res = e_glob.inspect_reading("ㄧˋ ㄕㄡˇ", "").ok().unwrap();
    let c_glob = g_res.groups[0].candidates.iter().find(|c| c.word == "義守").expect("義守 present");
    assert_eq!(c_glob.context_match, CTX_GLOBAL);
    assert!(c_glob.learned_weight > 0.0);
    assert_eq!(c_glob.last_used_day, today);
    assert_eq!(
        c_glob.rule_flags & RULE_GLOBAL_LEARN,
        0,
        "RULE_GLOBAL_LEARN must not be set when eps_global == 0.0 did not raise lp"
    );
    let _ = fs::remove_dir_all(&d_glob);

    // 2. Exact effective_score tie must preserve lexicon source order (`甲甲` before `乙乙`, even though `"乙乙" < "甲甲"`).
    let base = "ㄆㄚ-ㄆㄚ\t甲甲\t-1.0\nㄆㄚ-ㄆㄚ\t乙乙\t-1.0\n";
    let lex_tie = Arc::new(Lexicon::parse(base).unwrap());
    let lm = real().lm.clone();
    let capped_tie = Arc::new(CappedLexicon::new(lex_tie.clone(), "", &lm, None).unwrap());
    let mut e_tie = Engine::with_lexicon(lex_tie, Layout::Standard);
    e_tie.set_lm(lm, capped_tie);
    let tie_res = e_tie.inspect_reading("ㄆㄚ ㄆㄚ", "").ok().unwrap();
    let tie_words: Vec<&str> = tie_res.groups[0].candidates.iter().map(|c| c.word.as_str()).collect();
    assert_eq!(tie_words, ["甲甲", "乙乙"], "equal effective_score must preserve lexicon source order");

    // 3. Same word with a base row on reading A and a pack row on reading B must report `SRC_BASE` on A and `SRC_PACK` on B.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let lex_dir = root.join("data/lexicon");
    let lm_path = root.join("data/lm/bigram.sjlm");
    let d_pack = temp_dir("pack-entry-source");
    fs::write(d_pack.join("medical-add.tsv"), "ㄆㄚ-ㄆㄚ\t今天\t-1.0\tpack-oov\n").unwrap();
    let mut e_pack = Engine::new_with_packs(&lex_dir, Layout::Standard, Some((&d_pack, core::engine::PACK_MEDICAL))).unwrap();
    e_pack.load_lm(&lm_path).unwrap();
    let res_base = e_pack.inspect_reading("ㄐㄧㄣ ㄊㄧㄢ", "").ok().unwrap();
    let c_base = res_base.groups[0].candidates.iter().find(|c| c.word == "今天").expect("今天 on base reading");
    assert_eq!(c_base.source, SRC_BASE, "base entry on reading A must report SRC_BASE even when word has a pack row on reading B");
    let res_pack = e_pack.inspect_reading("ㄆㄚ ㄆㄚ", "").ok().unwrap();
    let c_pack = res_pack.groups[0].candidates.iter().find(|c| c.word == "今天").expect("今天 on pack reading");
    assert_eq!(c_pack.source, SRC_PACK, "pack entry on reading B must report SRC_PACK");
    let _ = fs::remove_dir_all(&d_pack);

    // 4. Same word with an `--extra-overlay` row on reading A and a pack row on reading B must report
    //    `SRC_OVERLAY` on A and `SRC_PACK` on B (per-entry source, never collapsed by word-level pack flags).
    let d_mix = temp_dir("pack-vs-extra-source");
    let extra_file = d_mix.join("extra.tsv");
    fs::write(d_mix.join("medical-add.tsv"), "ㄇㄚ-ㄇㄚ\t測詞\t-1.0\tpack-oov\n").unwrap();
    fs::write(&extra_file, "ㄆㄚ-ㄆㄚ\t測詞\t-1.0\textra\n").unwrap();
    let (lex_mix, extra_text) = core::engine::load_lexicon_extra_detailed(
        &lex_dir,
        Some((&d_mix, core::engine::PACK_MEDICAL)),
        Some(&extra_file),
        true,
    )
    .unwrap();
    let lm_mix = real().lm.clone();
    let capped_mix = Arc::new(CappedLexicon::new(lex_mix.clone(), &extra_text, &lm_mix, None).unwrap());
    let mut e_mix = Engine::with_lexicon(lex_mix, Layout::Standard);
    e_mix.set_lm(lm_mix, capped_mix);
    let res_extra = e_mix.inspect_reading("ㄆㄚ ㄆㄚ", "").ok().unwrap();
    let c_extra = res_extra.groups[0].candidates.iter().find(|c| c.word == "測詞").expect("測詞 on extra-overlay reading");
    assert_eq!(c_extra.source, SRC_OVERLAY, "extra-overlay entry on reading A must report SRC_OVERLAY even when word has a pack row on reading B");
    let res_mix_pack = e_mix.inspect_reading("ㄇㄚ ㄇㄚ", "").ok().unwrap();
    let c_mix_pack = res_mix_pack.groups[0].candidates.iter().find(|c| c.word == "測詞").expect("測詞 on pack reading");
    assert_eq!(c_mix_pack.source, SRC_PACK, "pack entry on reading B must report SRC_PACK");
    let _ = fs::remove_dir_all(&d_mix);
}
