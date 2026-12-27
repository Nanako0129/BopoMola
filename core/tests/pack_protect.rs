//! A pack's own protect table (`<pack>-protect.tsv`, docs/spec/lexicon-and-packs.md §2.12, docs/spec/decoder.md §7; PACK-PROTECT): read by
//! `engine::load_lexicon_over` after `rerank-protect.tsv`, only for a pack whose bit is set and whose `-add.tsv` is in the packs directory; its words
//! join the manual mask and change no score. Fixture pack files in a scratch packs directory, the shipped lexicon directory.

use core::engine::*;
use core::lm::Profile;
use core::tinylm::{manual_mask, RerankLevel};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// 益斯得 (a drug name, not in the base or the overlay) as a medical pack row at the pack's three-character score, and its homophone 意思得.
const ROW: &str = "ㄧˋ-ㄙ-ㄉㄜˊ\t益斯得\t-4.04116568\tmedical\n";
const PROTECT: &str = "# fixture\n益斯得\tㄧˋ ㄙ ㄉㄜˊ\tpin\n";
const SYL: [&str; 3] = ["ㄧˋ", "ㄙ", "ㄉㄜˊ"];

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A packs directory with the shipped default packs (symlinked or copied) and the given medical files (name, text).
fn packs(tag: &str, medical: &[(&str, &[u8])]) -> Dir {
    let d = std::env::temp_dir().join(format!("shanjie-pack-protect-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (_, f) in PACK_FILES.iter().filter(|(b, _)| b & (PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME) == 0) {
        let from = root().join("data/packs").join(f);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&from, d.join(f)).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&from, d.join(f)).unwrap();
    }
    for (name, text) in medical {
        std::fs::write(d.join(name), text).unwrap();
    }
    Dir(d)
}

fn lexicon_dir() -> PathBuf {
    root().join("data/lexicon")
}

const DEFAULT: u32 = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;

fn protected(dir: &Path, mask: u32) -> Vec<bool> {
    let (lex, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((dir, mask))).unwrap();
    let syl: Vec<String> = SYL.iter().map(|s| s.to_string()).collect();
    manual_mask(&syl, &["益斯得", "意思得"], lex.manual())
}

#[test]
fn a_loaded_packs_table_protects_its_pack_word() {
    let d = packs("on", &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", PROTECT.as_bytes())]);
    assert_eq!(protected(&d.0, DEFAULT | PACK_MEDICAL), [false, true], "the candidate that drops 益斯得 is masked");
    let none = packs("none", &[("medical-add.tsv", ROW.as_bytes())]);
    assert_eq!(protected(&none.0, DEFAULT | PACK_MEDICAL), [false, false], "premise: no table, no protection");
}

/// Off means not read at all: with the bit clear, or the pack's -add.tsv missing, even a table of bad rows loads and protects nothing.
#[test]
fn a_pack_that_is_not_loaded_has_its_table_unread() {
    let bad: &[u8] = b"not a row\n";
    let d = packs("off", &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", bad)]);
    let (lex, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&d.0, DEFAULT))).expect("bit clear: the table is not read");
    let (base, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&packs("base", &[]).0, DEFAULT))).unwrap();
    assert_eq!(lex.manual().len(), base.manual().len(), "the same protect set as without any medical file");
    let noadd = packs("noadd", &[("medical-protect.tsv", bad)]);
    assert!(load_lexicon_packs_detailed(&lexicon_dir(), Some((&noadd.0, DEFAULT | PACK_MEDICAL))).is_ok(), "no -add.tsv: the pack is not loaded, its table not read");
}

#[test]
fn protection_changes_no_score_or_entry() {
    let with = packs("with", &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", PROTECT.as_bytes())]);
    let without = packs("without", &[("medical-add.tsv", ROW.as_bytes())]);
    let key: Vec<String> = SYL.iter().map(|s| s.to_string()).collect();
    let (a, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&with.0, DEFAULT | PACK_MEDICAL))).unwrap();
    let (b, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&without.0, DEFAULT | PACK_MEDICAL))).unwrap();
    assert_eq!(a.entries(&key), b.entries(&key));
    assert_eq!(a.reading_count(), b.reading_count());
}

/// A table that is there must hold: each bad row (or bytes that are not UTF-8) fails the load naming the pack's table, a bad row with its line.
#[test]
fn bad_tables_fail_the_load_naming_the_file_and_line() {
    for (i, (text, line)) in [
        ("# c\n益斯得\tㄧˋ ㄙ ㄉㄜˊ\n".as_bytes(), Some(2)),                 // two fields
        ("意思德\tㄧˋ ㄙ ㄉㄜˊ\tn\n".as_bytes(), Some(1)),                 // in no layer under this reading
        ("益斯得\tㄧˋ ㄙ\tn\n".as_bytes(), Some(1)),                         // length differs from the syllables
        (&[0xff, 0xfe][..], None),                                           // not UTF-8
    ]
    .into_iter()
    .enumerate()
    {
        let d = packs(&format!("bad{i}"), &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", text)]);
        let err = load_lexicon_packs_detailed(&lexicon_dir(), Some((&d.0, DEFAULT | PACK_MEDICAL))).err().unwrap_or_else(|| panic!("case {i}: accepted"));
        let msg = format!("{err:?}");
        assert!(msg.contains("medical-protect.tsv"), "case {i}: {msg}");
        if let Some(n) = line {
            assert!(msg.contains(&format!("line {n}:")), "case {i}: {msg}");
            assert!(!msg.contains(d.0.to_str().unwrap()), "case {i}: a bad row names the file, not the pack folder: {msg}");
        }
        assert!(Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&d.0, DEFAULT | PACK_MEDICAL))).is_err(), "case {i}: the engine is not built");
    }
}

fn lm_file(f: &str) -> PathBuf {
    let p = root().join("data/lm").join(f);
    assert!(p.exists(), "data/lm/{f} is needed: see data/*.sha256 and docs/releases/README.md");
    p
}

fn shipping(e: &mut Engine, profile: Profile) {
    e.load_lm(&lm_file("bigram.sjlm")).unwrap();
    e.load_tinylm(&lm_file("tinylm.sjtl")).unwrap();
    e.set_profile(profile).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();
    e.set_prediction(false).unwrap();
}

/// (the n-gram's first path, what is shown once the small model's job is applied) for `syls` typed from an empty composition, rerank on.
fn typed_syls(e: &mut Engine, syls: &[&str]) -> (String, String) {
    e.reset(ResetMode::Discard);
    e.set_rerank(true).unwrap();
    let layout = Layout::Standard;
    let mut out = None;
    for &syl in syls {
        for c in syl.chars() {
            let k = match layout.key_of_tone(c) {
                Some(tk) => Key::ch(tk, 0),
                None => Key::ch(layout.key_of_symbol(c).expect("symbol has a key"), 0),
            };
            out = Some(e.key(k).unwrap());
        }
        if !syl.chars().any(|c| layout.key_of_tone(c).is_some()) {
            out = Some(e.key(Key::new(KeyKind::Space)).unwrap());
        }
    }
    let ngram = out.unwrap().preedit;
    let shown = match e.take_rerank_job() {
        Some(job) => e.apply_rerank(job.run()).unwrap().map_or(ngram.clone(), |o| o.preedit),
        None => ngram.clone(),
    };
    (ngram, shown)
}

/// A synthetic 2-char medical pack word competing against a same-span 2-char base word (`新鈔`, so `broken_curated == 0`
/// and `GAMMA_SPLIT` does not penalize the replacement — isolating `<pack>-protect.tsv` hard `manual_mask`).
const HOMOPHONE_ROW: &str = "ㄅㄧㄢˋ-ㄌㄧˋ-ㄉㄧㄢˋ\t弁利電\t-0.8\tmedical\n";
const HOMOPHONE_PROTECT: &str = "# fixture\n弁利電\tㄅㄧㄢˋ ㄌㄧˋ ㄉㄧㄢˋ\tpin\n";
const HOMOPHONE_SYL: [&str; 3] = ["ㄅㄧㄢˋ", "ㄌㄧˋ", "ㄉㄧㄢˋ"];

/// The engine, both profiles, standard strength (shipping flags plus the medical pack): the n-gram puts the pack word
/// 弁利電 first and the small model prefers the same-span homophone 便利店 (the premise, no protect table — `broken_curated == 0`
/// so `GAMMA_SPLIT` does not intervene); with the medical protect table loaded the shown word stays 弁利電. `new_shared`
/// reads the table of its own mask: shared from an engine without the medical bit and built with it, it protects;
/// shared from the protecting engine and built without the medical bit, the word is not there at all.
#[test]
fn the_engine_keeps_the_protected_pack_word_and_share_follows_its_own_mask() {
    let plain = packs("e-plain", &[("medical-add.tsv", HOMOPHONE_ROW.as_bytes())]);
    let prot = packs("e-prot", &[("medical-add.tsv", HOMOPHONE_ROW.as_bytes()), ("medical-protect.tsv", HOMOPHONE_PROTECT.as_bytes())]);
    for profile in [Profile::Chat, Profile::Formal] {
        let mut bare = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&plain.0, DEFAULT | PACK_MEDICAL))).unwrap();
        shipping(&mut bare, profile);
        assert_eq!(
            typed_syls(&mut bare, &HOMOPHONE_SYL),
            ("弁利電".to_string(), "便利店".to_string()),
            "{profile:?} premise: without the table the rerank takes 弁利電 out"
        );
        let mut e = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&prot.0, DEFAULT | PACK_MEDICAL))).unwrap();
        shipping(&mut e, profile);
        assert_eq!(typed_syls(&mut e, &HOMOPHONE_SYL), ("弁利電".to_string(), "弁利電".to_string()), "{profile:?}: the table keeps 弁利電");

        let mut off = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&prot.0, DEFAULT))).unwrap();
        shipping(&mut off, profile);
        let mut on = Engine::new_shared(&off.share().unwrap(), Layout::Standard, Some((&prot.0, DEFAULT | PACK_MEDICAL))).unwrap();
        on.set_profile(profile).unwrap();
        on.set_rerank_level(RerankLevel::Standard).unwrap();
        on.set_prediction(false).unwrap();
        assert_eq!(
            typed_syls(&mut on, &HOMOPHONE_SYL),
            ("弁利電".to_string(), "弁利電".to_string()),
            "{profile:?}: shared, built with the medical bit, protects"
        );
        let mut back = Engine::new_shared(&e.share().unwrap(), Layout::Standard, Some((&prot.0, DEFAULT))).unwrap();
        back.set_profile(profile).unwrap();
        back.set_rerank_level(RerankLevel::Standard).unwrap();
        back.set_prediction(false).unwrap();
        assert_eq!(
            typed_syls(&mut off, &HOMOPHONE_SYL).1,
            typed_syls(&mut back, &HOMOPHONE_SYL).1,
            "{profile:?}: shared, built without the medical bit, equals the engine without it"
        );
    }
}

/// docs/spec/lexicon-and-packs.md §2.12, §12: `PACK_ASTRO` loads `astro-protect.tsv` only while bit 7 is set
/// and `astro-add.tsv` is present, and protects both pack words and base/overlay words listed in it.
#[test]
fn the_astro_pack_protect_table_loads_only_with_pack_astro() {
    let d = packs("astro-on", &[("astro-add.tsv", HOMOPHONE_ROW.as_bytes()), ("astro-protect.tsv", HOMOPHONE_PROTECT.as_bytes())]);
    let (lex_on, _) = load_lexicon_packs(&lexicon_dir(), Some((&d.0, PACK_ASTRO))).unwrap();
    let (lex_off, _) = load_lexicon_packs(&lexicon_dir(), Some((&d.0, DEFAULT))).unwrap();
    let syl = vec!["ㄅㄧㄢˋ".to_string(), "ㄌㄧˋ".to_string(), "ㄉㄧㄢˋ".to_string()];
    assert_eq!(manual_mask(&syl, &["弁利電", "便利店"], lex_on.manual()), [false, true], "astro-protect.tsv masks with PACK_ASTRO");
    assert_eq!(manual_mask(&syl, &["弁利電", "便利店"], lex_off.manual()), [false, false], "astro-protect.tsv unread without PACK_ASTRO");
}
