//! The word-boost table (docs/spec/decoder.md §4.8, docs/spec/lexicon-and-packs.md §2.13): `engine::load_word_boost` and its checks against the
//! layers, the engine built on a data directory with and without `word-boost.tsv`, and what the boost reaches (the decoder's path score,
//! `total_score`, the rerank job's n-gram scores) and what it does not (the candidate window, the prediction row). Real lexicon and models
//! (data/lm/, fail loudly without them). The shipped value `WORD_BOOST` may be anything: every test that needs the boost to act sets `V`.
use core::engine::*;
use core::lm::{decode_from_fuzzy_scored, CappedLexicon, Lm, Profile, MIXED_BONUS, WORD_BOOST};
use core::BEAM_S1;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The value the tests set: the top of the selection grid.
const V: f64 = 2.0;
/// A `base` row of the shipped table and the homophone string the n-gram shows for its reading without the boost.
const WORD: &str = "屏大";
const READING: &str = "ㄆㄧㄥˊ ㄉㄚˋ";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn lexicon_dir() -> PathBuf {
    root().join("data/lexicon")
}
fn lm_file(f: &str) -> PathBuf {
    let p = root().join("data/lm").join(f);
    assert!(p.exists(), "data/lm/{f} is needed: see data/*.sha256 and docs/releases/README.md");
    p
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// A new directory holding every file of data/lexicon (symlinked, or copied where there are no symlinks) except word-boost.tsv, which is written
/// with `table` (left out when `None`).
fn dir_with(tag: &str, table: Option<&str>) -> Dir {
    let d = std::env::temp_dir().join(format!("shanjie-word-boost-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for f in std::fs::read_dir(lexicon_dir()).unwrap() {
        let f = f.unwrap();
        let name = f.file_name();
        if name != WORD_BOOST_FILE {
            #[cfg(unix)]
            std::os::unix::fs::symlink(f.path(), d.join(&name)).unwrap();
            #[cfg(not(unix))]
            std::fs::copy(f.path(), d.join(&name)).unwrap();
        }
    }
    if let Some(t) = table {
        std::fs::write(d.join(WORD_BOOST_FILE), t).unwrap();
    }
    Dir(d)
}

fn keys_of(syl: &str) -> Vec<Key> {
    let layout = Layout::Standard;
    let (mut v, mut toned) = (Vec::new(), false);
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
/// Types the syllables (space separated) from an empty composition; every output.
fn type_all(e: &mut Engine, reading: &str) -> Vec<Output> {
    e.reset(ResetMode::Discard);
    reading.split(' ').flat_map(keys_of).map(|k| e.key(k).unwrap()).collect()
}
fn typed(e: &mut Engine, reading: &str) -> String {
    type_all(e, reading).pop().unwrap().preedit
}

/// The engine on `dir` with the n-gram model, chat, the prediction row off.
fn engine(dir: &Path) -> Engine {
    let mut e = Engine::new_with_packs(dir, Layout::Standard, None).unwrap();
    e.load_lm(&lm_file("bigram.sjlm")).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    e.set_prediction(false).unwrap();
    e
}

/// The first row of `file` (an overlay-format file under the repository root) whose tag column is `tag`: (word, reading with spaces).
fn first_row(file: &str, tag: &str) -> (String, String) {
    let text = std::fs::read_to_string(root().join(file)).unwrap();
    let row = text.lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|f| f.len() == 4 && f[3] == tag).unwrap_or_else(|| panic!("{file} has a {tag} row"));
    (row[1].to_string(), row[0].replace('-', " "))
}
/// Whether (reading, word) is a row of the base or of overlay-add.tsv (the test's own scan).
fn in_base_or_overlay(word: &str, reading: &str) -> bool {
    let r = reading.replace(' ', "-");
    let base = std::fs::read_to_string(lexicon_dir().join("mcbpmf-data.txt")).unwrap();
    let overlay = std::fs::read_to_string(lexicon_dir().join("overlay-add.tsv")).unwrap();
    base.lines().any(|l| l.split_whitespace().take(2).eq([r.as_str(), word])) || overlay.lines().any(|l| l.split('\t').take(2).eq([r.as_str(), word]))
}

/// The shipped table loads; with the names layer its `school-list` rows are in effect, without it (`--no-names`) they are left out and the
/// `base` rows stay.
#[test]
fn the_shipped_table_loads_and_no_names_leaves_the_school_list_rows_out() {
    let text = std::fs::read_to_string(lexicon_dir().join(WORD_BOOST_FILE)).unwrap();
    let rows = core::lm::WordBoost::parse_rows(&text).unwrap();
    let school = rows.iter().filter(|r| r.school).count();
    assert!(school >= 1 && rows.len() > school, "premise: the shipped table has rows of both layers");
    let with = load_word_boost(&lexicon_dir(), true, None).unwrap().expect("the file is there");
    let without = load_word_boost(&lexicon_dir(), false, None).unwrap().expect("the file is there");
    assert_eq!((with.len(), without.len()), (rows.len(), rows.len() - school));
    assert_eq!(with.sha256(), core::eval::sha256_hex(text.as_bytes()));
    // A table that was checked is handed back when the file still holds its bytes.
    assert!(Arc::ptr_eq(&load_word_boost(&lexicon_dir(), true, Some(&with)).unwrap().unwrap(), &with));
    let e = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, None).unwrap();
    assert!(e.word_boost_loaded());
}

/// Every kind of bad row fails the load naming its line, and the engine is not built (`LoadFailed`, the C ABI's code 3).
#[test]
fn bad_rows_fail_the_load_and_name_the_line() {
    let (names, names_r) = first_row("data/lexicon/names-add.tsv", "names");
    let (creator, creator_r) = first_row("data/lexicon/names-add.tsv", "creator");
    let (store, store_r) = first_row("data/lexicon/names-add.tsv", "store");
    let (school, school_r) = first_row("data/lexicon/names-add.tsv", "school-list");
    let (pack, pack_r) = first_row("data/packs/acg-add.tsv", "acg");
    let (sandhi, sandhi_r) = first_row("data/lexicon/sandhi-add.tsv", "sandhi");
    for (w, r) in [(&names, &names_r), (&creator, &creator_r), (&store, &store_r), (&school, &school_r), (&pack, &pack_r), (&sandhi, &sandhi_r)] {
        assert!(!in_base_or_overlay(w, r), "premise: this row is in neither the base nor overlay-add.tsv");
    }
    assert!(in_base_or_overlay(WORD, READING), "premise: a base word");
    let good = format!("{WORD}\t{READING}\tbase\tn\n");
    let cases: Vec<(String, usize, &str)> = vec![
        (format!("{WORD}\t{READING}\tbase\n"), 1, "three fields"),
        (format!("# c\n{good}{WORD}\tㄆㄧㄥˊ-ㄉㄚˋ\tbase\tn\n"), 3, "a reading joined with hyphens"),
        (format!("{good}\n{good}"), 3, "the same key twice"),
        (format!("{WORD}\t{READING}\tnames\tn\n"), 1, "a layer that is neither name"),
        (format!("{good}屏屏\tㄆㄧㄥˊ ㄆㄧㄥˊ\tbase\tn\n"), 2, "base: in no layer"),
        (format!("{good}{WORD}\tㄆㄧㄥˊ ㄉㄚ\tbase\tn\n"), 2, "base: not under this reading"),
        (format!("{good}{names}\t{names_r}\tbase\tn\n"), 2, "base: a names-layer word"),
        (format!("{good}{school}\t{school_r}\tbase\tn\n"), 2, "base: a school-list word"),
        (format!("{good}{sandhi}\t{sandhi_r}\tbase\tn\n"), 2, "base: a sandhi row"),
        (format!("{good}{pack}\t{pack_r}\tbase\tn\n"), 2, "base: a pack word"),
        (format!("{good}{names}\t{names_r}\tschool-list\tn\n"), 2, "school-list: a names row"),
        (format!("{good}{creator}\t{creator_r}\tschool-list\tn\n"), 2, "school-list: a creator row"),
        (format!("{good}{store}\t{store_r}\tschool-list\tn\n"), 2, "school-list: a store row"),
        (format!("{good}{pack}\t{pack_r}\tschool-list\tn\n"), 2, "school-list: a pack word"),
        (format!("{school}\t{school_r}\tschool-list\tn\n{WORD}\t{READING}\tschool-list\tn\n"), 2, "school-list: a base word"),
    ];
    let pdir = root().join("data/packs");
    for (i, (table, line, what)) in cases.iter().enumerate() {
        let d = dir_with(&format!("bad{i}"), Some(table));
        match load_word_boost(&d.0, true, None) {
            Err(LoadError::Parse { file, detail, .. }) => {
                assert!(file == WORD_BOOST_FILE && detail.starts_with(&format!("line {line}:")), "{what}: {detail}");
            }
            _ => panic!("{what}: not a parse error"),
        }
        // The pack word is refused with its pack enabled too.
        assert!(matches!(Engine::new_with_packs(&d.0, Layout::Standard, Some((&pdir, PACK_ACG))), Err(EngineError::LoadFailed)), "{what}: the engine was built");
    }
    // The rows above, each right in its layer, load.
    let d = dir_with("good", Some(&format!("{good}{school}\t{school_r}\tschool-list\tn\n")));
    assert_eq!(load_word_boost(&d.0, true, None).unwrap().unwrap().len(), 2);
    // A file that is there and cannot be read as text is a read error, not a missing table.
    let d = dir_with("notutf8", None);
    std::fs::write(d.0.join(WORD_BOOST_FILE), [0xff, 0xfe]).unwrap();
    assert!(matches!(load_word_boost(&d.0, true, None), Err(LoadError::Read { .. })));
    assert!(Engine::new_with_packs(&d.0, Layout::Standard, None).is_err());
}

/// Without the names layer (`--no-names`): a `school-list` row is left out without being checked, right or wrong; a `base` row is checked as
/// always, so a mistyped one still fails naming its line, and a right one is in effect.
#[test]
fn without_the_names_layer_school_list_rows_are_skipped_and_base_rows_are_still_checked() {
    let (school, school_r) = first_row("data/lexicon/names-add.tsv", "school-list");
    let (store, store_r) = first_row("data/lexicon/names-add.tsv", "store");
    let good = format!("{WORD}\t{READING}\tbase\tn\n");
    let d = dir_with("nn-ok", Some(&format!("{good}{school}\t{school_r}\tschool-list\tn\n{store}\t{store_r}\tschool-list\tn\n")));
    assert_eq!(load_word_boost(&d.0, false, None).unwrap().unwrap().len(), 1, "the base row alone");
    assert!(load_word_boost(&d.0, true, None).is_err(), "premise: with the names layer the store row fails");
    let d = dir_with("nn-bad", Some(&format!("{school}\t{school_r}\tschool-list\tn\n屏屏\tㄆㄧㄥˊ ㄆㄧㄥˊ\tbase\tn\n")));
    match load_word_boost(&d.0, false, None) {
        Err(LoadError::Parse { detail, .. }) => assert!(detail.starts_with("line 2:"), "{detail}"),
        _ => panic!("a base row in no layer was accepted without the names layer"),
    }
    // The format is checked before the layer: a malformed school-list row fails with or without the names layer.
    let d = dir_with("nn-format", Some(&format!("{good}{school}\t{school_r}\tschool-list\n")));
    assert!(load_word_boost(&d.0, false, None).is_err());
}

/// A data directory without the file is the engine before the feature; the engine with the file and the switch off is that engine output for
/// output (every key's display, the candidate window, the total score bit for bit, no mark). With the boost at `V` the table's word is first.
#[test]
fn a_missing_file_and_the_switch_off_are_the_engine_without_the_feature() {
    let none = dir_with("none", None);
    let (mut a, mut b, mut c) = (engine(&none.0), engine(&lexicon_dir()), engine(&lexicon_dir()));
    assert!(!a.word_boost_loaded() && b.word_boost_loaded());
    b.set_word_boost(false, V);
    c.set_word_boost(true, V);
    assert_eq!((a.word_boost_tag(), b.word_boost_tag()), (String::new(), String::new()));
    let sha8 = core::eval::sha256_hex(&std::fs::read(lexicon_dir().join(WORD_BOOST_FILE)).unwrap())[..8].to_string();
    // The value suffix appears only off the shipped value (`V` may equal `WORD_BOOST`).
    let want = if V == WORD_BOOST { format!("+wb:{sha8}") } else { format!("+wb:{sha8}:b{V}") };
    assert_eq!(c.word_boost_tag(), want);
    let down = Key::new(KeyKind::Down);
    for reading in [READING, "ㄨㄛˇ ㄉㄨˊ ㄆㄧㄥˊ ㄉㄚˋ", "ㄕˋ ㄒㄧㄣ ㄉㄚˋ ㄒㄩㄝˊ", "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ"] {
        let (oa, ob) = (type_all(&mut a, reading), type_all(&mut b, reading));
        assert!(oa == ob, "every key's output");
        assert_eq!(a.total_score().unwrap().to_bits(), b.total_score().unwrap().to_bits());
        assert!(a.key(down).unwrap() == b.key(down).unwrap(), "the candidate window");
    }
    assert_ne!(typed(&mut a, READING), WORD, "premise: without the boost the n-gram shows a homophone string");
    assert_eq!(typed(&mut c, READING), WORD);
    assert!(typed(&mut c, "ㄨㄛˇ ㄉㄨˊ ㄆㄧㄥˊ ㄉㄚˋ").ends_with(WORD), "inside a longer composition too");
    // The default value: the mark has no `:b`, and the engine is the one that was never switched.
    c.set_word_boost(true, WORD_BOOST);
    let mut fresh = engine(&lexicon_dir());
    assert_eq!((c.word_boost_tag(), fresh.word_boost_tag()), (format!("+wb:{sha8}"), format!("+wb:{sha8}")));
    assert!(type_all(&mut c, READING) == type_all(&mut fresh, READING));
}

/// `total_score` equals the score of the decoder's first path with the boost in it (the gain rides in the word's delta), here against the same
/// decode the evaluation CLI runs on a capped lexicon it gave the table to; the reading term is off on both sides (it is not in `total_score`).
#[test]
fn total_score_is_the_first_path_score_with_the_boost_in_it() {
    let dir = lexicon_dir();
    let lm = Lm::load(&lm_file("bigram.sjlm")).unwrap();
    let (lex, pack_text) = load_lexicon_packs(&dir, None).unwrap();
    let overlay = capping_overlay(&dir, &pack_text).unwrap();
    let capped = |boost: bool| {
        let c = CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap();
        if !boost {
            return c;
        }
        let c = c.with_word_boost(&load_word_boost(&dir, true, None).unwrap().unwrap());
        c.set_word_boost(true, V);
        c
    };
    let (plain, boosted) = (capped(false), capped(true));
    let syls: Vec<String> = READING.split(' ').map(String::from).collect();
    let top = |c: &CappedLexicon| {
        let nb = decode_from_fuzzy_scored(c, &syls, &lm, Profile::Chat, BEAM_S1, "<s>", true, 0, core::fuzzy::DELTA_SOUND, None, None).unwrap();
        (nb[0].0, nb[0].1.iter().map(|w| w.0.as_str()).collect::<String>(), nb[0].1.len())
    };
    let ((_, text0, _), (score1, text1, words1)) = (top(&plain), top(&boosted));
    assert!(text0 != WORD && text1 == WORD && words1 == 1, "premise: the boost puts the table's entry first ({text0}, {text1})");
    let mut e = engine(&dir);
    e.set_reading_decode(false);
    e.set_tone3(false).unwrap();
    e.set_word_boost(true, V);
    assert_eq!(typed(&mut e, READING), WORD);
    let total = e.total_score().unwrap();
    assert!((total - score1).abs() < 1e-9, "{total} {score1}");
}

/// The n-gram scores the rerank job hands the small model are the decoder's path scores: with the boost, every pool candidate that uses the table's
/// word carries `V` more than the same candidate without it, the others the same score; without the boost the job is the engine's before the feature.
#[test]
fn the_rerank_job_gets_the_boosted_ngram_scores() {
    let none = dir_with("job-none", None);
    let job_of = |dir: &Path, boost: Option<f64>| {
        let mut e = engine(dir);
        e.load_tinylm(&lm_file("tinylm.sjtl")).unwrap();
        e.set_rerank(true).unwrap();
        if let Some(v) = boost {
            e.set_word_boost(true, v);
        }
        type_all(&mut e, READING);
        let job = e.take_rerank_job().expect("a rerank job for the two syllables");
        let (c, ng) = (job.candidates(), job.ng_scores());
        assert_eq!((c.len(), ng.len()), (1, 1), "one stretch");
        c[0].iter().cloned().zip(ng[0].iter().copied()).collect::<Vec<(String, f64)>>()
    };
    let (before, off, on) = (job_of(&none.0, None), job_of(&lexicon_dir(), None).clone(), job_of(&lexicon_dir(), Some(V)));
    if WORD_BOOST == 0.0 {
        assert!(before.iter().map(|(t, s)| (t, s.to_bits())).eq(off.iter().map(|(t, s)| (t, s.to_bits()))), "at value 0 the table changes no score");
    }
    let score = |job: &[(String, f64)], t: &str| job.iter().find(|x| x.0 == t).map(|x| x.1);
    assert_ne!(before[0].0, WORD, "premise: without the boost the pool's first candidate is another string");
    assert_eq!(on[0].0, WORD, "with it the table's word leads the pool");
    // A pool candidate is the best path of its text: without the boost that may be the two single characters, with it the one entry plus V, so
    // the text's score rises by more than 0 and at most V.
    let (s0, s1) = (score(&before, WORD).expect("the word is in the pool without the boost"), score(&on, WORD).unwrap());
    assert!(s1 > s0 && s1 - s0 <= V + 1e-9, "the candidate gained up to V: {s0} {s1}");
    let other = &before[0].0;
    assert!((score(&on, other).expect("the old first is still in the pool") - before[0].1).abs() < 1e-9, "a candidate without a table word keeps its score");
}

/// The candidate window lists the lexicon's order and the prediction row is built without the boost: the window opened on the same display is
/// the same with the boost on and off, and so is every output while the composition holds one syllable (no table row is one syllable long, so
/// the display is the same and only the row could differ).
#[test]
fn the_candidate_window_and_the_prediction_row_do_not_see_the_boost() {
    let (mut off, mut on) = (engine(&lexicon_dir()), engine(&lexicon_dir()));
    off.set_word_boost(false, V);
    on.set_word_boost(true, V);
    for e in [&mut off, &mut on] {
        e.set_prediction(true).unwrap();
    }
    let first = READING.split(' ').next().unwrap();
    let (o_off, o_on) = (type_all(&mut off, first), type_all(&mut on, first));
    assert!(o_off == o_on, "one syllable: the display and the prediction row");
    assert!(!o_on.last().unwrap().candidates.is_empty(), "premise: there is a prediction row");
    // The window of the single characters and of the two-syllable words: walk from the end of the composition.
    for e in [&mut off, &mut on] {
        e.set_prediction(false).unwrap();
        type_all(e, READING);
    }
    let down = Key::new(KeyKind::Down);
    let window = |e: &mut Engine| {
        let o = e.key(down).unwrap();
        let mut v = vec![o.candidates[o.selected.unwrap()].clone()];
        for _ in 1..o.total {
            let o = e.key(Key::new(KeyKind::Right)).unwrap();
            v.push(o.candidates[o.selected.unwrap()].clone());
        }
        v
    };
    let (w_off, w_on) = (window(&mut off), window(&mut on));
    assert!(w_off.contains(&WORD.to_string()), "premise: the window lists the table's word");
    assert_eq!(w_off, w_on);
}

/// `new_shared` reads `word-boost.tsv` again (docs/spec/c-abi.md §5.4): the same bytes give the source engine's table, a row gone bad fails the
/// new engine, a file gone leaves it without the feature. `load_lm` does not read it: the engine keeps the table it was built with.
#[test]
fn new_shared_reads_the_file_again_and_load_lm_does_not() {
    let table = format!("{WORD}\t{READING}\tbase\tn\n");
    let d = dir_with("shared", Some(&table));
    let mut src = engine(&d.0);
    src.set_word_boost(true, V);
    assert_eq!(typed(&mut src, READING), WORD);
    let shared = src.share().unwrap();
    let mut same = Engine::new_shared(&shared, Layout::Standard, None).unwrap();
    assert!(same.word_boost_loaded());
    same.set_word_boost(true, V);
    assert_eq!(typed(&mut same, READING), WORD);
    // Another table (still right): read and checked again.
    std::fs::write(d.0.join(WORD_BOOST_FILE), "世新\tㄕˋ ㄒㄧㄣ\tbase\tn\n").unwrap();
    let mut other = Engine::new_shared(&shared, Layout::Standard, None).unwrap();
    other.set_word_boost(true, V);
    assert_ne!(typed(&mut other, READING), WORD, "the new table has no row for it");
    assert_ne!(other.word_boost_tag(), same.word_boost_tag());
    std::fs::write(d.0.join(WORD_BOOST_FILE), "屏屏\tㄆㄧㄥˊ ㄆㄧㄥˊ\tbase\tn\n").unwrap();
    assert!(matches!(Engine::new_shared(&shared, Layout::Standard, None), Err(EngineError::LoadFailed)));
    std::fs::remove_file(d.0.join(WORD_BOOST_FILE)).unwrap();
    assert!(!Engine::new_shared(&shared, Layout::Standard, None).unwrap().word_boost_loaded());
    // The source engine: the file is gone, `load_lm` gives the capped lexicon the table read at creation.
    src.load_lm(&lm_file("bigram.sjlm")).unwrap();
    src.set_profile(Profile::Chat).unwrap();
    assert!(src.word_boost_loaded() && !src.word_boost_tag().is_empty());
    assert_eq!(typed(&mut src, READING), WORD);
}

/// docs/spec/decoder.md §4.7 with a table row under the mixed word's reading: the edge's score is the best ordinary path over its syllables plus
/// `MIXED_BONUS`, and that path carries its own boost once; the edge adds no second one. `cp` then ㄕˋ ㄒㄧㄣ with the test row CP世新: the
/// composition's total is the ordinary decode's first score (世新, boosted) plus the bonus.
#[test]
fn a_mixed_word_edge_scores_the_boosted_ordinary_path_and_adds_nothing() {
    const MIXED: &str = "ㄕˋ ㄒㄧㄣ";
    let dir = lexicon_dir();
    let lm = Arc::new(Lm::load(&lm_file("bigram.sjlm")).unwrap());
    let (lex, pack_text) = load_lexicon_packs(&dir, None).unwrap();
    let overlay = capping_overlay(&dir, &pack_text).unwrap();
    let capped = CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap().with_word_boost(&load_word_boost(&dir, true, None).unwrap().unwrap());
    let capped = Arc::new(capped);
    let syls: Vec<String> = MIXED.split(' ').map(String::from).collect();
    let top = |on: bool| {
        capped.set_word_boost(on, V);
        let nb = decode_from_fuzzy_scored(&capped, &syls, &lm, Profile::Chat, BEAM_S1, "<s>", true, 0, core::fuzzy::DELTA_SOUND, None, None).unwrap();
        (nb[0].0, nb[0].1.iter().map(|w| w.0.as_str()).collect::<String>())
    };
    let ((_, text0), (score1, text1)) = (top(false), top(true));
    assert!(text0 != "世新" && text1 == "世新", "premise: only the boost puts 世新 first over these syllables ({text0}, {text1})");
    let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
    e.set_lm(lm.clone(), capped.clone());
    e.set_prediction(false).unwrap();
    e.set_english(true).unwrap();
    e.set_tone3(false).unwrap();
    assert!(e.set_mixed_words("cp\tㄕˋ ㄒㄧㄣ\tCP世新\t10\n"));
    for c in ['c', 'p'] {
        e.key(Key::ch(c, 0)).unwrap();
    }
    e.key(Key::new(KeyKind::Space)).unwrap();
    let mut out = None;
    for k in MIXED.split(' ').flat_map(keys_of) {
        out = Some(e.key(k).unwrap());
    }
    assert_eq!(out.unwrap().preedit, "CP世新", "the edge is taken");
    let total = e.total_score().unwrap();
    assert!((total - (score1 + MIXED_BONUS)).abs() < 1e-9, "the boosted path plus the bonus, no second boost: {total} vs {score1} + {MIXED_BONUS}");
}

// ---- pack tables: `<pack>-boost.tsv` (docs/spec/decoder.md §4.8, docs/spec/lexicon-and-packs.md §4.4), fixtures only ----

/// A new packs directory holding `files` (name, text).
fn packs_dir(tag: &str, files: &[(&str, &str)]) -> Dir {
    let d = std::env::temp_dir().join(format!("shanjie-word-boost-packs-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (f, t) in files {
        std::fs::write(d.join(f), t).unwrap();
    }
    Dir(d)
}
fn sha8_of(text: &str) -> String {
    core::eval::sha256_hex(text.as_bytes())[..8].to_string()
}
/// The engine of `dir` with `packs`, the n-gram model, chat, the prediction row off, and the boost at `V`.
fn engine_packs(dir: &Path, packs: Option<(&Path, u32)>) -> Engine {
    let mut e = Engine::new_with_packs(dir, Layout::Standard, packs).unwrap();
    e.load_lm(&lm_file("bigram.sjlm")).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    e.set_prediction(false).unwrap();
    e.set_word_boost(true, V);
    e
}
/// `V` as the tag writes it after the first mark: nothing at the shipped value.
fn v_suffix() -> String {
    if V == WORD_BOOST { String::new() } else { format!(":b{V}") }
}

/// A pack's table acts while its pack is on and not otherwise: with the bit clear the file is not read (so the outputs, the mark and `word_boost_loaded` are those of a
/// folder without it); with it set the table's word is first. It works with no `word-boost.tsv` at all, and with one it is merged: both tables' words act, the marks
/// are `+wb:` then `+pb:<pack>:` in `PACK_FILES` order (medical before legal), `:b<V>` on the first.
#[test]
fn a_pack_table_acts_only_while_its_pack_is_on_and_is_marked_after_word_boost_tsv() {
    let (second, second_r) = ("世新", "ㄕˋ ㄒㄧㄣ");
    let m_table = format!("{WORD}\t{READING}\tbase\tn\n");
    // The legal table's row only has to be a right row (its mark and the load are what is looked at).
    let l_table = "醫大\tㄧ ㄉㄚˋ\tbase\tn\n".to_string();
    let pd = packs_dir("act", &[("medical-add.tsv", ""), ("medical-boost.tsv", &m_table), ("legal-add.tsv", ""), ("legal-boost.tsv", &l_table)]);
    let none = dir_with("pt-none", None);
    let mut plain = engine_packs(&none.0, None);
    assert_ne!(typed(&mut plain, READING), WORD, "premise: without the table the n-gram shows a homophone string");
    // The bit clear: the file is not read.
    for mask in [0, PACK_LEGAL, PACK_ACG] {
        let mut e = engine_packs(&none.0, Some((&pd.0, mask)));
        let l_on = mask & PACK_LEGAL != 0;
        assert_eq!(typed(&mut e, READING), typed(&mut plain, READING), "mask {mask}: the medical table was read with its bit clear");
        assert_eq!(e.word_boost_loaded(), l_on, "mask {mask}");
        assert_eq!(e.word_boost_tag(), if l_on { format!("+pb:legal:{}{}", sha8_of(&l_table), v_suffix()) } else { String::new() }, "mask {mask}");
    }
    // The bit set, no word-boost.tsv: the table acts and is the only mark.
    let mut m = engine_packs(&none.0, Some((&pd.0, PACK_MEDICAL)));
    assert!(m.word_boost_loaded());
    assert_eq!(typed(&mut m, READING), WORD);
    assert_eq!(m.word_boost_tag(), format!("+pb:medical:{}{}", sha8_of(&m_table), v_suffix()));
    // `--no-word-boost` switches the pack table off with the rest.
    m.set_word_boost(false, V);
    assert_ne!(typed(&mut m, READING), WORD);
    assert_eq!(m.word_boost_tag(), "");
    // With a word-boost.tsv: merged, the mark order is wb, then the packs in PACK_FILES order.
    let wb_text = format!("{second}\t{second_r}\tbase\tn\n");
    let dwb = dir_with("pt-wb", Some(&wb_text));
    let l2 = l_table.as_str();
    let pd2 = packs_dir("act2", &[("medical-add.tsv", ""), ("medical-boost.tsv", &m_table), ("legal-add.tsv", ""), ("legal-boost.tsv", l2)]);
    let mut e = engine_packs(&dwb.0, Some((&pd2.0, PACK_LEGAL | PACK_MEDICAL)));
    assert_eq!(e.word_boost_tag(), format!("+wb:{}{}+pb:medical:{}+pb:legal:{}", sha8_of(&wb_text), v_suffix(), sha8_of(&m_table), sha8_of(l2)));
    assert_eq!(typed(&mut e, READING), WORD, "the pack table's row");
    assert_eq!(typed(&mut e, second_r), second, "word-boost.tsv's row");
    // The bit of one pack clear: only the other's table (and word-boost.tsv's) act.
    let mut e = engine_packs(&dwb.0, Some((&pd2.0, PACK_LEGAL)));
    assert_eq!(e.word_boost_tag(), format!("+wb:{}{}+pb:legal:{}", sha8_of(&wb_text), v_suffix(), sha8_of(l2)));
    assert_ne!(typed(&mut e, READING), WORD);
    // The bit set but the pack file missing: the pack is not loaded, so its table is not read either (docs/spec/lexicon-and-packs.md §1.1).
    let pd3 = packs_dir("act3", &[("medical-boost.tsv", &m_table)]);
    let mut e = engine_packs(&none.0, Some((&pd3.0, PACK_MEDICAL)));
    assert!(!e.word_boost_loaded(), "a boost table was read for a pack whose -add.tsv is missing");
    assert_eq!(e.word_boost_tag(), "");
    assert_eq!(typed(&mut e, READING), typed(&mut plain, READING));
}

/// A pack table breaks the load (`LoadFailed`, the C ABI's 3) naming its own file and line: the rules of `word-boost.tsv`, a layer other than `base`, and a (reading, word)
/// that `word-boost.tsv` or an earlier pack table has. A table of a pack that is off is not read, so even a broken one changes nothing.
#[test]
fn a_bad_pack_table_fails_the_load_naming_its_file_and_line_and_an_off_pack_is_not_read() {
    let good = format!("{WORD}\t{READING}\tbase\tn\n");
    let (school, school_r) = first_row("data/lexicon/names-add.tsv", "school-list");
    let d = dir_with("pt-bad", Some("醫大\tㄧ ㄉㄚˋ\tbase\tn\n"));
    // (medical table, legal table, the file named, its line, what)
    let cases: Vec<(String, Option<String>, &str, usize, &str)> = vec![
        (format!("# c\n{good}{good}"), None, "medical-boost.tsv", 3, "the same key twice"),
        ("醫大\tㄧ ㄉㄚˋ\tbase\tn\n".to_string(), None, "medical-boost.tsv", 1, "a row of word-boost.tsv"),
        ("屏屏\tㄆㄧㄥˊ ㄆㄧㄥˊ\tbase\tn\n".to_string(), None, "medical-boost.tsv", 1, "in no layer"),
        (format!("{good}{school}\t{school_r}\tschool-list\tn\n"), None, "medical-boost.tsv", 2, "a layer other than base"),
        (format!("{WORD}\t{READING}\tbase\n"), None, "medical-boost.tsv", 1, "three fields"),
        (good.clone(), Some(good.clone()), "legal-boost.tsv", 1, "a row of the medical table before it"),
    ];
    for (i, (medical, legal, file, line, what)) in cases.iter().enumerate() {
        let mut files = vec![("medical-add.tsv", ""), ("legal-add.tsv", ""), ("medical-boost.tsv", medical.as_str())];
        files.extend(legal.as_deref().map(|l| ("legal-boost.tsv", l)));
        let pd = packs_dir(&format!("bad{i}"), &files);
        let mask = PACK_MEDICAL | PACK_LEGAL;
        match load_word_boosts(&d.0, Some((&pd.0, mask)), true, None) {
            Err(LoadError::Parse { file: got, detail, .. }) => assert!(got == *file && detail.starts_with(&format!("line {line}:")), "{what}: {got:?} {detail}"),
            other => panic!("{what}: {other:?}"),
        }
        assert!(matches!(Engine::new_with_packs(&d.0, Layout::Standard, Some((&pd.0, mask))), Err(EngineError::LoadFailed)), "{what}: the engine was built");
        // The pack whose table is the broken one off: nothing is read from it.
        let off = if legal.is_some() { PACK_MEDICAL } else { PACK_LEGAL };
        assert!(load_word_boosts(&d.0, Some((&pd.0, off)), true, None).is_ok(), "{what}: a table of a pack that is off was read");
        assert!(Engine::new_with_packs(&d.0, Layout::Standard, Some((&pd.0, off))).is_ok(), "{what}: the engine of the pack that is off");
    }
    // A table that cannot be read as text is a read error, not a missing table.
    let pd = packs_dir("notutf8", &[("medical-add.tsv", "")]);
    std::fs::write(pd.0.join("medical-boost.tsv"), [0xff, 0xfe]).unwrap();
    assert!(matches!(load_word_boosts(&d.0, Some((&pd.0, PACK_MEDICAL)), true, None), Err(LoadError::Read { .. })));
    assert!(load_word_boosts(&d.0, Some((&pd.0, PACK_LEGAL)), true, None).is_ok(), "the medical table was read with its bit clear");
    // A missing table is no error, and no table at all is `None` for both.
    let pd = packs_dir("missing", &[("medical-add.tsv", "")]);
    let none = dir_with("pt-missing", None);
    let (file, all) = load_word_boosts(&none.0, Some((&pd.0, PACK_MEDICAL | PACK_LEGAL)), true, None).unwrap();
    assert!(file.is_none() && all.is_none());
}

/// `Shared` keeps `word-boost.tsv`'s table alone: an engine built from it with another mask reads the tables of its own packs, so switching a pack off (or on, or
/// to another one) never carries the pack table of the source engine over; the source engine's own tag and table are untouched.
#[test]
fn new_shared_merges_the_pack_tables_of_its_own_mask_only() {
    let m_table = format!("{WORD}\t{READING}\tbase\tn\n");
    let pd = packs_dir("shared", &[("medical-add.tsv", ""), ("medical-boost.tsv", &m_table)]);
    let wb_text = "醫大\tㄧ ㄉㄚˋ\tbase\tn\n";
    let d = dir_with("shared-pt", Some(wb_text));
    let mut src = engine_packs(&d.0, Some((&pd.0, PACK_MEDICAL)));
    let shared = src.share().unwrap();
    let wb_mark = format!("+wb:{}{}", sha8_of(wb_text), v_suffix());
    let med_mark = format!("+pb:medical:{}", sha8_of(&m_table));
    assert_eq!(src.word_boost_tag(), format!("{wb_mark}{med_mark}"));
    let tag_of = |packs: Option<(&Path, u32)>| {
        let mut e = Engine::new_shared(&shared, Layout::Standard, packs).unwrap();
        e.set_word_boost(true, V);
        e.load_lm(&lm_file("bigram.sjlm")).unwrap();
        e.set_profile(Profile::Chat).unwrap();
        (e.word_boost_tag(), typed(&mut e, READING))
    };
    // medical -> none -> medical -> none: each step is the engine built from files with the same mask.
    for mask in [0, PACK_MEDICAL, 0, PACK_MEDICAL, PACK_LEGAL] {
        let mut files = engine_packs(&d.0, Some((&pd.0, mask)));
        let want = (files.word_boost_tag(), typed(&mut files, READING));
        assert_eq!(tag_of(Some((&pd.0, mask))), want, "mask {mask}");
        assert_eq!(want.0, if mask & PACK_MEDICAL != 0 { format!("{wb_mark}{med_mark}") } else { wb_mark.clone() }, "mask {mask}");
        assert_eq!(want.1 == WORD, mask & PACK_MEDICAL != 0, "mask {mask}");
    }
    // The source engine kept its own table and its tag.
    assert_eq!(src.word_boost_tag(), format!("{wb_mark}{med_mark}"));
    // A pack table gone bad after the share fails the new engine, as `word-boost.tsv` does.
    std::fs::write(pd.0.join("medical-boost.tsv"), "屏屏\tㄆㄧㄥˊ ㄆㄧㄥˊ\tbase\tn\n").unwrap();
    assert!(matches!(Engine::new_shared(&shared, Layout::Standard, Some((&pd.0, PACK_MEDICAL))), Err(EngineError::LoadFailed)));
    assert!(Engine::new_shared(&shared, Layout::Standard, Some((&pd.0, 0))).is_ok());
}

/// docs/spec/lexicon-and-packs.md §4.4, §12: `PACK_ASTRO` loads `astro-boost.tsv` when bit 7 is set and `astro-add.tsv` exists.
#[test]
fn the_astro_pack_boost_table_acts_only_with_pack_astro() {
    let a_table = format!("{WORD}\t{READING}\tbase\tn\n");
    let pd = packs_dir("astro-boost", &[("astro-add.tsv", ""), ("astro-boost.tsv", &a_table)]);
    let d = dir_with("astro-wb", None);
    let (_, on) = load_word_boosts(&d.0, Some((&pd.0, PACK_ASTRO)), true, None).unwrap();
    let (_, off) = load_word_boosts(&d.0, Some((&pd.0, PACK_LEGAL)), true, None).unwrap();
    assert!(on.is_some(), "astro-boost.tsv loads with PACK_ASTRO");
    assert!(off.is_none(), "astro-boost.tsv is unread without PACK_ASTRO");
    let mut e = engine_packs(&d.0, Some((&pd.0, PACK_ASTRO)));
    assert!(e.word_boost_tag().contains(&format!("+pb:astro:{}", sha8_of(&a_table))));
    assert_eq!(typed(&mut e, READING), WORD);
}

/// Regression guard (`TW-GAME-SLANG-1`): adding `減傷` (`ㄐㄧㄢˇ ㄕㄤ`) to always-on `slang-add.tsv`
/// (without col-4 boost) makes `減傷` curated and top-1 when `PACK_MEDICAL` is off, while enabling
/// `PACK_MEDICAL` (`medical-boost.tsv` carries `檢傷`) still decodes `ㄐㄧㄢˇ ㄕㄤ` as `檢傷` and
/// `ㄐㄧˊ ㄓㄣˇ ㄐㄧㄢˇ ㄕㄤ` as `急診檢傷` in both chat and formal profiles.
#[test]
fn slang_jianshang_yields_to_medical_triage_when_medical_pack_is_on() {
    let dir = lexicon_dir();
    let pdir = root().join("data/packs");
    let lm = Lm::load(&lm_file("bigram.sjlm")).unwrap();
    let demote = core::lm::Demote::parse(&std::fs::read_to_string(dir.join("demote.tsv")).unwrap()).unwrap();
    let base_packs = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;
    let med_packs = base_packs | PACK_MEDICAL;

    // 1. Lexicon & curated membership: `減傷` is always-on slang (`is_curated`), `檢傷` is overlay.
    let (lex_off, layer_off) = load_lexicon_extra_detailed(&dir, Some((&pdir, base_packs)), None, true).unwrap();
    let ovl_off = capping_overlay_detailed(&dir, &layer_off).unwrap();
    let pack_oov_off = read_packs_detailed(&pdir, base_packs & PACK_OOV).unwrap();
    let curated_off = load_curated_mask(&lex_off, &dir, true).unwrap();
    let capped_off = CappedLexicon::with_packs_ceil_curated(
        lex_off,
        &ovl_off,
        &pack_oov_off,
        &lm,
        Some(&demote),
        None,
        Some(&curated_off),
    )
    .unwrap();
    assert!(capped_off.is_curated("減傷"), "`減傷` must be in the curated slang set");

    // 2. End-to-end Engine decoding on real shipped lexicon, packs, and LM:
    //    `medical` OFF -> `減傷`; `medical` ON -> `檢傷` and `急診檢傷`.
    for profile in [Profile::Chat, Profile::Formal] {
        let mut e_off = Engine::new_with_packs(&dir, Layout::Standard, Some((&pdir, base_packs))).unwrap();
        e_off.load_lm(&lm_file("bigram.sjlm")).unwrap();
        e_off.set_profile(profile).unwrap();
        e_off.set_prediction(false).unwrap();
        assert_eq!(typed(&mut e_off, "ㄐㄧㄢˇ ㄕㄤ"), "減傷", "{profile:?} med=OFF n-gram");

        let mut e_on = Engine::new_with_packs(&dir, Layout::Standard, Some((&pdir, med_packs))).unwrap();
        e_on.load_lm(&lm_file("bigram.sjlm")).unwrap();
        e_on.set_profile(profile).unwrap();
        e_on.set_prediction(false).unwrap();
        assert_eq!(typed(&mut e_on, "ㄐㄧㄢˇ ㄕㄤ"), "檢傷", "{profile:?} med=ON n-gram");
        assert_eq!(typed(&mut e_on, "ㄐㄧˊ ㄓㄣˇ ㄐㄧㄢˇ ㄕㄤ"), "急診檢傷", "{profile:?} med=ON n-gram context");
    }
}
