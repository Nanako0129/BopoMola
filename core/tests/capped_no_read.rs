//! docs/spec/prediction-index-binary.md §9: with a `predidx-core.sjpi` in the data folder, `load_lm` caps the always-on lexicon from that
//! file and does not read overlay-add.tsv or names-add.tsv to cap it. The engine is built on a folder, the way the App builds it (no
//! `set_lexicon_bin`, no `set_predidx_bin`: the lexicon file's sources are then held by size only), and one row of overlay-add.tsv is given
//! another word of as many bytes after the two files were built. The capped scores of the word taken out and of the word put in, read from the
//! mapped capped core, and everything the engine shows for a fixed set of keys stay bit for bit what they were. The control: the cap of version
//! 1 of the file (`capped_core_streamed`, which reads the changed overlay-add.tsv) on the same mapped lexicon gives both words another score,
//! so the same comparison fails there.
#![cfg(unix)]
use core::engine::{capped_core_streamed, load_capped_core, load_lexicon_packs_detailed, Engine, Key, KeyKind, Layout, LEXICON_BIN_FILE, PREDIDX_BIN_FILE};
use core::lm::{CappedCore, CappedLexicon, Demote, Lm};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The row of overlay-add.tsv that is changed, and what it becomes: `關係` gives way to `我們`, a word of the base with as many bytes that no
/// row of overlay-add.tsv or names-add.tsv has. `關係` is the word of this one row among the two files, so without the row it is no
/// overlay word any more and its entries (this reading's and the base's `ㄍㄨㄢ-ㄒㄧˋ`) keep their file score, -3.44047507, where the cap
/// has them at the word's corpus frequency, -3.741592524221788; `我們` becomes an overlay word, capped from -2.57390298 to -3.2121290203967563.
const ROW: &str = "ㄍㄨㄢ-ㄒㄧ\t關係\t-3.44047507\tmanual\n";
const ROW_SWAPPED: &str = "ㄍㄨㄢ-ㄒㄧ\t我們\t-3.44047507\tmanual\n";
/// The entries whose capped score is compared: (reading, word).
const ENTRIES: [(&[&str], &str); 4] = [(&["ㄍㄨㄢ", "ㄒㄧ"], "關係"), (&["ㄍㄨㄢ", "ㄒㄧˋ"], "關係"), (&["ㄨㄛˇ", "ㄇㄣ˙"], "我們"), (&["ㄨㄛˇ", "ㄇㄣˊ"], "我們")];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// The capped score (its bits) of each of `ENTRIES` in `core`, the capped core of the always-on lexicon `lex`.
fn scores(lex: &Arc<core::Lexicon>, core: CappedCore, lm: &Lm, demote: &Demote) -> Vec<u64> {
    let capped = CappedLexicon::layered(lex.clone(), Arc::new(core), lm, Some(demote)).unwrap();
    let key = |syls: &[&str]| syls.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    ENTRIES.iter().map(|(syls, word)| capped.best_lp(&key(syls), word).unwrap_or_else(|| panic!("premise: {word} is an entry of {syls:?}")).to_bits()).collect()
}

/// What the engine over `dir` shows for the key rows: after every key the committed text, the composition and the candidates (the prediction
/// row is on, so while typing these are its words).
fn typed(dir: &Path, lm_path: &Path, rows: &[String]) -> Vec<(String, String, Vec<String>)> {
    let l = Layout::Standard;
    let mut e = Engine::new(dir, l).unwrap();
    e.load_lm(lm_path).unwrap();
    assert_eq!((e.lexicon_source(), e.predidx_source(), e.capped_source()), ("mmap", "mmap", "mmap"));
    e.set_prediction(true).unwrap();
    let mut out = Vec::new();
    for row in rows {
        let mut keys = Vec::new();
        for syl in row.split(' ') {
            let tone = syl.chars().find(|c| "ˊˇˋ˙".contains(*c));
            keys.extend(syl.chars().filter(|c| !"ˊˇˋ˙".contains(*c)).map(|c| Key::ch(l.key_of_symbol(c).unwrap(), 0)));
            keys.push(tone.map_or(Key::new(KeyKind::Space), |t| Key::ch(l.key_of_tone(t).unwrap(), 0)));
        }
        keys.push(Key::new(KeyKind::Enter));
        for k in keys {
            let o = e.key(k).unwrap();
            out.push((o.commit, o.preedit, o.candidates));
        }
    }
    out
}

#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped lexicon file and index and loads the model several times: make test-rust runs it")]
fn the_mapped_cap_does_not_read_the_overlay_files() {
    let (src, lm_path) = (root().join("data/lexicon"), root().join("data/lm/bigram.sjlm"));
    let dir = std::env::temp_dir().join(format!("shanjie-capped-no-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The shipped lexicon folder: overlay-add.tsv a copy (it is changed below), the rest links; then the two files, built from these.
    let overlay = dir.join("overlay-add.tsv");
    for e in std::fs::read_dir(&src).unwrap() {
        let e = e.unwrap();
        if e.file_name() == "overlay-add.tsv" {
            std::fs::copy(e.path(), &overlay).unwrap();
        } else {
            std::os::unix::fs::symlink(e.path(), dir.join(e.file_name())).unwrap();
        }
    }
    core::lexbin::write_atomic(&dir.join(LEXICON_BIN_FILE), &core::lexbin::build_image(&dir).unwrap()).unwrap();
    core::lexbin::write_atomic(&dir.join(PREDIDX_BIN_FILE), &core::predidx::build_image(&dir, &lm_path).unwrap()).unwrap();

    // The premises of the change: the row is there once and `關係` is no other row's word in the two files the cap reads; `我們` is no row's
    // word there; the word-boost table, which `Engine::new` checks against overlay-add.tsv, names neither.
    let text = std::fs::read_to_string(&overlay).unwrap();
    let names = std::fs::read_to_string(dir.join("names-add.tsv")).unwrap();
    let rows_of = |w: &str| text.lines().chain(names.lines()).filter(|l| l.split('\t').nth(1) == Some(w)).count();
    assert_eq!((text.matches(ROW).count(), rows_of("關係"), rows_of("我們"), ROW.len()), (1, 1, 0, ROW_SWAPPED.len()));
    let boost = std::fs::read_to_string(dir.join("word-boost.tsv")).unwrap();
    assert!(boost.lines().all(|l| !["關係", "我們"].contains(&l.split('\t').next().unwrap())), "premise: no word-boost row of either word");

    // The keys: the first 30 rows of the typing test, then the readings of the two words (alone, and with a word before them).
    let typing = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let mut rows: Vec<String> = typing.lines().take(30).map(|l| l.rsplit('|').next().unwrap().to_string()).collect();
    assert_eq!(rows.len(), 30);
    rows.extend(["ㄍㄨㄢ ㄒㄧˋ", "ㄍㄨㄢ ㄒㄧ", "ㄨㄛˇ ㄇㄣ˙", "ㄨㄛˇ ㄇㄣ˙ ㄉㄜ˙ ㄍㄨㄢ ㄒㄧˋ", "ㄇㄟˊ ㄍㄨㄢ ㄒㄧ", "ㄊㄚ ㄍㄣ ㄨㄛˇ ㄇㄣ˙ ㄇㄟˊ ㄧㄡˇ ㄍㄨㄢ ㄒㄧˋ"].map(String::from));

    let lm = Lm::load(&lm_path).unwrap();
    let demote = Demote::parse(&std::fs::read_to_string(dir.join("demote.tsv")).unwrap()).unwrap();
    // The always-on lexicon mapped from the folder as the engine maps it, and its capped core as `load_lm` gets it.
    let lex = || {
        let lex = load_lexicon_packs_detailed(&dir, None).unwrap().0;
        assert_eq!(lex.core_source(), "mmap");
        lex
    };
    let mapped_scores = || {
        let lex = lex();
        let core = load_capped_core(&lex.core_view(), &dir, &lm, Some(&demote)).unwrap();
        assert_eq!((core.source(), core.index_source()), ("mmap", "mmap"));
        scores(&lex, core, &lm, &demote)
    };
    let (scores_before, typed_before) = (mapped_scores(), typed(&dir, &lm_path, &rows));
    assert!(typed_before.iter().any(|o| o.0.contains("關係")) && typed_before.iter().any(|o| o.0.contains("我們")), "premise: the keys commit both words");

    // The row changed, the size kept: the lexicon file and the index are not rebuilt.
    std::fs::write(&overlay, text.replacen(ROW, ROW_SWAPPED, 1)).unwrap();
    assert_eq!(std::fs::metadata(&overlay).unwrap().len(), text.len() as u64);
    assert_ne!(std::fs::read_to_string(&overlay).unwrap(), text);

    // (a) The capped scores of both words, read from the mapped capped core: the same bits. (b) What the engine shows: the same.
    let scores_after = mapped_scores();
    assert_eq!(scores_after, scores_before, "the mapped cap did not read the changed overlay-add.tsv");
    let typed_after = typed(&dir, &lm_path, &rows);
    assert_eq!(typed_after.len(), typed_before.len());
    for (i, (a, b)) in typed_before.iter().zip(&typed_after).enumerate() {
        assert_eq!(a, b, "key {i}: the engine's output changed with overlay-add.tsv");
    }

    // The control: on the same mapped lexicon, the cap that reads the two overlay files (what `load_lm` did before the capped scores were in
    // the file) sees the changed row, and every one of the four entries gets another score.
    let lex = lex();
    let streamed = scores(&lex, capped_core_streamed(&lex.core_view(), &dir, &lm, Some(&demote)).unwrap(), &lm, &demote);
    let f = |v: &[u64]| v.iter().map(|b| f64::from_bits(*b)).collect::<Vec<_>>();
    println!("capped-no-read: mapped {:?}, the streamed cap on the changed file {:?}", f(&scores_before), f(&streamed));
    for (i, (syls, word)) in ENTRIES.iter().enumerate() {
        assert_ne!(streamed[i], scores_before[i], "{word} under {syls:?}: the streamed cap reads the changed row");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
