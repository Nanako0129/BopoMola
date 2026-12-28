//! docs/spec/lexicon-and-packs.md §2.15 (reading refill, data/lexicon/reading-refill.tsv): the G5 observation. For each reading listed in
//! `REFILL_DUMP_KEYS` (one reading per line, syllables joined with `-`), write the candidate window's list (the uncapped always-on lexicon,
//! every entry, as the window pages through them) and the decoder's list (the capped lexicon as `load_lm` builds it from the folder, best
//! first; the decoder tries its first `PER_KEY`) for the data folder `REFILL_DUMP_LEX`, to `REFILL_DUMP_OUT`. Run once on the folder before the
//! refill rows and once after; the comparison (first entry, relative order of the entries both runs have, the entries pushed out of the first
//! `PER_KEY`) is done on the two dumps. `C` lines give the language model's count of every word on a decoder list. Ignored by default: it
//! needs the three variables.
//! `REFILL_DUMP_LEX=… REFILL_DUMP_KEYS=… REFILL_DUMP_OUT=… cargo test --release --locked -p core --test reading_refill -- --ignored`
use core::engine::{capped_core_streamed, load_lexicon_packs_detailed};
use core::lm::{CappedLexicon, Demote, Lm};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[test]
#[ignore]
fn dump_window_and_decoder_lists() {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
    let dir = PathBuf::from(var("REFILL_DUMP_LEX"));
    let keys = std::fs::read_to_string(var("REFILL_DUMP_KEYS")).unwrap();
    let lm_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lm/bigram.sjlm");
    let lex = load_lexicon_packs_detailed(&dir, None).unwrap().0;
    let lm = Lm::load(&lm_path).unwrap();
    let demote = Demote::parse(&std::fs::read_to_string(dir.join("demote.tsv")).unwrap()).unwrap();
    let capped_core = capped_core_streamed(&lex.core_view(), &dir, &lm, Some(&demote)).unwrap();
    let capped = CappedLexicon::layered(lex.clone(), Arc::new(capped_core), &lm, Some(&demote)).unwrap();
    let mut out = String::new();
    let mut words = std::collections::BTreeSet::new();
    for line in keys.lines().filter(|l| !l.trim().is_empty()) {
        let key: Vec<String> = line.trim().split('-').map(str::to_string).collect();
        let window: Vec<String> = lex.entries(&key).iter().map(|(w, s)| format!("{w}:{s}")).collect();
        let decoder: Vec<String> = capped.entries(&key).iter().map(|(w, s)| format!("{w}:{s}")).collect();
        words.extend(capped.entries(&key).into_iter().map(|(w, _)| w.to_string()));
        writeln!(out, "W\t{}\t{}", line.trim(), window.join(" ")).unwrap();
        writeln!(out, "D\t{}\t{}", line.trim(), decoder.join(" ")).unwrap();
    }
    // The language model's count of every word on a decoder list (`tools/reading_refill_audit.py pushcap` protects the counted ones).
    for w in &words {
        writeln!(out, "C\t{w}\t{}", lm.count(w)).unwrap();
    }
    std::fs::write(var("REFILL_DUMP_OUT"), out).unwrap();
}

/// docs/spec/lexicon-and-packs.md §2.15 (push-out guard) on the shipped data: the decoder lists of data/lexicon and of a copy whose
/// overlay-add.tsv and names-add.tsv have no `refill`/`refill-pred` rows. On the reading of every `primary`/`secondary`/`twin` row of reading-refill.tsv, an entry of the
/// copy's first `PER_KEY` that the shipped first `PER_KEY` lacks must be free: window score −7.90389321, no model count, in none of the four
/// protection lists. With the table's score caps taken out every capped reading breaks this.
#[test]
fn refill_rows_push_out_only_free_entries() {
    use core::lm::{REFILL_PRED_TAG, REFILL_TAG};
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
    let copy = std::env::temp_dir().join(format!("shanjie-refill-pushout-{}", std::process::id()));
    std::fs::create_dir_all(&copy).unwrap();
    for e in std::fs::read_dir(&data).unwrap() {
        let p = e.unwrap().path();
        if p.is_file() {
            std::fs::copy(&p, copy.join(p.file_name().unwrap())).unwrap();
        }
    }
    for (file, must) in [("overlay-add.tsv", true), ("names-add.tsv", false)] {
        let text = std::fs::read_to_string(data.join(file)).unwrap();
        let kept: String = text.lines().filter(|l| !matches!(l.split('\t').nth(3), Some(REFILL_TAG | REFILL_PRED_TAG))).map(|l| format!("{l}\n")).collect();
        assert!(!must || kept.len() < text.len(), "{file} has no {REFILL_TAG}/{REFILL_PRED_TAG} rows");
        std::fs::write(copy.join(file), kept).unwrap();
    }
    let lm = Lm::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lm/bigram.sjlm")).unwrap();
    let decoder = |dir: &Path| {
        let lex = load_lexicon_packs_detailed(dir, None).unwrap().0;
        let demote = Demote::parse(&std::fs::read_to_string(dir.join("demote.tsv")).unwrap()).unwrap();
        let core = capped_core_streamed(&lex.core_view(), dir, &lm, Some(&demote)).unwrap();
        (lex.clone(), CappedLexicon::layered(lex, Arc::new(core), &lm, Some(&demote)).unwrap())
    };
    let shipped = decoder(&data).1;
    let (window, before) = decoder(&copy);
    let protect: std::collections::HashSet<String> = ["overlay-manual.tsv", "slang-add.tsv", "rerank-protect.tsv", "word-boost.tsv"]
        .iter()
        .flat_map(|f| std::fs::read_to_string(data.join(f)).unwrap().lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.split('\t').next().unwrap().to_string()).collect::<Vec<_>>())
        .collect();
    let table = std::fs::read_to_string(data.join("reading-refill.tsv")).unwrap();
    let keys: std::collections::BTreeSet<&str> = table
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .filter(|p| p.len() == 7 && matches!(p[3], "primary" | "secondary" | "twin"))
        .map(|p| p[2])
        .collect();
    let mut bad = Vec::new();
    for r in &keys {
        let key: Vec<String> = r.split(' ').map(str::to_string).collect();
        let raw: std::collections::HashMap<String, f64> = window.entries(&key).iter().map(|(w, s)| (w.to_string(), *s)).collect();
        let now: Vec<String> = shipped.entries(&key).iter().take(core::PER_KEY).map(|(w, _)| w.to_string()).collect();
        for (w, s) in before.entries(&key).iter().take(core::PER_KEY) {
            let free = (raw.get(&w.to_string()).copied().unwrap_or(*s) - (-7.90389321)).abs() < 1e-9 && lm.count(w) == 0 && !protect.contains(&w.to_string());
            if !free && !now.iter().any(|x| *x == w.to_string()) {
                bad.push(format!("{r} {w}"));
            }
        }
    }
    std::fs::remove_dir_all(&copy).unwrap();
    assert!(!keys.is_empty());
    assert!(bad.is_empty(), "refill rows pushed protected entries out of the decoder's first {}: {bad:?}", core::PER_KEY);
}

/// The reading term's three tables for the data folder `REFILL_DUMP_LEX` (docs/spec/decoder.md §5): without the mass rule, with it, and as
/// `load_reading_decode` builds it (after the syllable normalisation), written to `REFILL_DUMP_OUT` with the suffixes `.without`, `.mass` and
/// `.final`. The two pin files of core/tests/reading_mass.rs are the rows where the second differs from the first and the third from the second;
/// the final tables of the folder before and after the refill rows show which existing pairs the rows move. Ignored by default: it needs the variables.
/// `REFILL_DUMP_LEX=… REFILL_DUMP_OUT=… cargo test --release --locked -p core --test reading_refill dump_reading_tables -- --ignored`
#[test]
#[ignore]
fn dump_reading_tables() {
    use core::engine::{load_reading_decode, READING_EXEMPT_FILE};
    use core::reading::ReadingDecode;
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
    let dir = PathBuf::from(var("REFILL_DUMP_LEX"));
    let out = var("REFILL_DUMP_OUT");
    let lex = load_lexicon_packs_detailed(&dir, None).unwrap().0;
    let base = std::fs::read_to_string(dir.join("bopomola-data.txt")).unwrap();
    let exempt = std::fs::read_to_string(dir.join(READING_EXEMPT_FILE)).unwrap();
    let without = ReadingDecode::new(&lex, &base).with_exempt(&exempt).unwrap();
    let mass = ReadingDecode::new(&lex, &base).with_exempt(&exempt).unwrap().with_mass(&lex, &base);
    std::fs::write(format!("{out}.without"), without.dump_table(&lex)).unwrap();
    std::fs::write(format!("{out}.mass"), mass.dump_table(&lex)).unwrap();
    std::fs::write(format!("{out}.final"), load_reading_decode(&lex, &dir).unwrap().dump_table(&lex)).unwrap();
}
