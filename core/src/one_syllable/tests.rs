//! The table against the functions it stands for, taken at the words the decoders see (`CappedLexicon::cent_entry`), and the decoders with the table
//! against the same decoders without it. In these builds every single use of the table is checked as well (`CappedLexicon::term_at`, `model_id_at`); the
//! tests below ask `CHECKED` whether that check ran.
use super::CHECKED;
use crate::engine::{AssetMode, Engine, Key, KeyKind, Layout, Output, PACK_ALL};
use crate::flypy::{segment_with, FirstKeyBodies, FlySeg, ShuangpinScheme};
use crate::fullmap_tests::bundled_files;
use crate::learn::Learner;
use crate::lm::tests::lm_bytes;
use crate::lm::{decode_segment_fuzzy, decode_segment_toneless, test_classes, CappedLexicon, End, Learn, Lm, Profile, Sinit};
use crate::mmap::test_util::refuse_views;
use crate::pattern::Unit;
use crate::reading::test_support::built;
use crate::BEAM_S1;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The packs a fresh install has on.
const DEFAULT_PACKS: u32 = 29;

fn data(dir: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../data").join(dir)
}

fn load(lex: &Path, models: &Path, packs: &Path, mask: u32, layout: Layout, mode: AssetMode) -> Engine {
    let mut e = Engine::new_with_mode(lex, layout, (mask != 0).then_some((packs, mask)), mode).unwrap();
    e.load_lm(&models.join("bigram.sjlm")).unwrap();
    e
}

fn from_text(lex: &Path, packs: &Path, mask: u32, layout: Layout) -> Engine {
    load(lex, &data("lm"), packs, mask, layout, AssetMode::MemoryFirst)
}

fn temp(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("shanjie-one-syllable-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_folder(from: &Path, tag: &str) -> PathBuf {
    let dir = temp(tag);
    for f in std::fs::read_dir(from).unwrap() {
        let f = f.unwrap();
        if f.file_type().unwrap().is_file() {
            std::fs::copy(f.path(), dir.join(f.file_name())).unwrap();
        }
    }
    dir
}

/// How many uses of a table have been checked on this thread since `f` began.
fn checked<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = CHECKED.with(|c| c.get());
    let got = f();
    (got, CHECKED.with(|c| c.get()) - before)
}

/// What `against_use` met.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    entries: usize,
    /// Entries with a term that is not 0, and with no model id.
    terms: usize,
    no_id: usize,
    /// Positions where the plain lexicon has another word than the capped one, and those of them where that word has another term or another id.
    moved: usize,
    moved_term: usize,
    moved_id: usize,
}

/// Every entry of the one-syllable readings: the table's two answers are, bit for bit, those of the functions called with the word a decoder sees there.
/// The table is built from the capped entries in one pass over all readings; this asks for each entry on its own, through the path of a key.
fn against_use(capped: &CappedLexicon, lm: &Lm) -> Seen {
    let (table, lex, rd) = (capped.one_syllable().expect("a table"), capped.base(), capped.reading_table().unwrap());
    let mut seen = Seen::default();
    for (syl, range) in lex.single_readings() {
        let syl = lex.syl_names()[syl as usize].as_str();
        for p in range {
            let word = capped.cent_entry(p).0;
            let (term, id) = (rd.term(lex, syl, &word), capped.model_id(lm, &word));
            assert_eq!(table.term(p).map(f64::to_bits), Some(term.to_bits()), "the term of entry {p}");
            assert_eq!(table.id(p), Some(id), "the id of entry {p}");
            let plain = lex.entry(p).0;
            seen.entries += 1;
            seen.terms += usize::from(term != 0.0);
            seen.no_id += usize::from(id.is_none());
            if *plain != *word {
                seen.moved += 1;
                seen.moved_term += usize::from(rd.term(lex, syl, &plain).to_bits() != term.to_bits());
                seen.moved_id += usize::from(capped.model_id(lm, &plain) != id);
            }
        }
    }
    seen
}

fn table(e: &Engine) -> Seen {
    let (lm, capped) = e.model_parts();
    against_use(&capped, &lm)
}

fn same_table(a: &Engine, b: &Engine) -> bool {
    a.model_parts().1.one_syllable() == b.model_parts().1.one_syllable()
}

/// Every key's output.
fn typed(e: &mut Engine, keys: impl IntoIterator<Item = Key>) -> Vec<Output> {
    keys.into_iter().map(|k| e.key(k).unwrap()).collect()
}

fn letters(s: &str) -> Vec<Key> {
    s.chars().map(|c| Key::ch(c, 0)).collect()
}

fn keys_of(l: Layout, syl: &str) -> Vec<Key> {
    let mut keys: Vec<Key> = syl.chars().map(|c| Key::ch(l.key_of_symbol(c).or_else(|| l.key_of_tone(c)).unwrap(), 0)).collect();
    if !syl.ends_with(['ˊ', 'ˇ', 'ˋ', '˙']) {
        keys.push(Key::new(KeyKind::Space));
    }
    keys
}

/// A small lexicon, its overlay's words capped by a small model, with its reading table and the table built for it.
fn small(base: &str, overlay: &str, words: &[&str], uni: &[u64]) -> (CappedLexicon, Lm) {
    let lm = Lm::parse(&lm_bytes(words, uni, &[])).unwrap();
    let (lex, rd) = built(base, Some(overlay), "");
    let capped = CappedLexicon::new(Arc::new(lex), overlay, &lm, None).unwrap().with_reading(rd).with_one_syllable(&lm);
    (capped, lm)
}

/// The model's count puts 甲, an overlay word, behind 乙: entry 0 is 乙 for the decoders and 甲 in the plain lexicon.
#[test]
fn a_position_is_that_of_the_capped_order() {
    let words = ["<s>", "</s>", "乙", "甲"];
    // N is 20 (`lm_bytes`): 甲, counted once, is capped to log10(1/20) = -1.3.
    let (capped, lm) = small("ㄚ 甲 -1.0\nㄚ 乙 -1.2\nㄅ 甲 -0.5\nㄅ 乙 -3.0\n", "ㄆ\t甲\t-1.0\twikt\n", &words, &[0, 4, 9, 1]);
    let seen = against_use(&capped, &lm);
    assert_eq!((seen.entries, seen.moved), (5, 2), "{seen:?}");
    assert!(seen.moved_term == 2 && seen.moved_id == 2, "premise: the two characters differ in both answers: {seen:?}");
    let range = capped.base().single_readings().into_iter().find(|(s, _)| capped.base().syl_names()[*s as usize] == "ㄚ").unwrap().1;
    assert_eq!(&*capped.cent_entry(range.start).0, "乙");
    assert_eq!(capped.one_syllable().unwrap().id(range.start), Some(Some(2)));
}

/// A character written twice under a reading has the first row's score in both places, a word of two characters has no term but has an id, or none when
/// the model lacks it, and a position past the last entry or of a longer reading is not in the table.
#[test]
fn repeated_rows_longer_words_and_longer_readings() {
    let words = ["<s>", "</s>", "乙", "乙乙", "甲"];
    let (capped, lm) = small("ㄅ 甲 -2.0\nㄅ 甲 -4.0\nㄆ 甲 -1.0\nㄅ-ㄆ 乙乙 -1.5\n", "ㄅ\t乙乙\t-3.0\twikt\nㄅ\t丙丙\t-3.5\twikt\n", &words, &[0, 4, 3, 2, 5]);
    let seen = against_use(&capped, &lm);
    assert_eq!((seen.entries, seen.no_id), (5, 1), "{seen:?}");
    let table = capped.one_syllable().unwrap();
    let (lex, rd) = (capped.base(), capped.reading_table().unwrap());
    let singles = lex.single_readings();
    let range = singles.iter().find(|(s, _)| lex.syl_names()[*s as usize] == "ㄅ").unwrap().1.clone();
    let of = |w: &str| range.clone().filter(|&p| *capped.cent_entry(p).0 == *w).map(|p| table.term(p).unwrap()).collect::<Vec<_>>();
    assert_eq!(of("甲"), [rd.term(lex, "ㄅ", "甲"); 2]);
    assert!(of("甲")[0] < 0.0, "premise: 甲 is rarer under ㄅ");
    assert_eq!(of("乙乙"), [0.0]);
    let id = |w: &str| range.clone().find(|&p| *capped.cent_entry(p).0 == *w).map(|p| table.id(p).unwrap());
    assert_eq!((id("乙乙"), id("丙丙")), (Some(Some(3)), Some(None)));
    let ends: BTreeSet<usize> = singles.iter().flat_map(|(_, r)| r.clone()).collect();
    for p in 0..6 {
        assert_eq!((table.term(p).is_some(), table.id(p).is_some()), (ends.contains(&p), ends.contains(&p)), "entry {p}");
    }
    assert_eq!((ends.len(), table.term(6), table.id(usize::MAX)), (5, None, None));
}

/// A term of -0.0 stays -0.0: only +0.0 is left out of the list. The shipped data has none, so it comes from a table read from a text.
#[test]
fn a_negative_zero_is_kept() {
    let lm = Lm::parse(&lm_bytes(&["<s>", "</s>", "甲"], &[0, 4, 5], &[])).unwrap();
    let (lex, rd) = built("ㄅ 甲 -1.0\nㄆ 甲 -2.0\n", None, "");
    let rd = rd.with_table(&lex, "甲\tㄅ\t-0\n甲\tㄆ\t0\n").unwrap_or_else(|e| panic!("{e}"));
    let capped = CappedLexicon::new(Arc::new(lex), "", &lm, None).unwrap().with_reading(rd).with_one_syllable(&lm);
    against_use(&capped, &lm);
    let zeros: Vec<bool> = (0..2).map(|p| capped.one_syllable().unwrap().term(p).unwrap().is_sign_negative()).collect();
    assert_eq!(zeros.iter().filter(|z| **z).count(), 1, "premise: one term is -0.0");
}

/// A word that learning lifts takes no reading term, from the table either: its scores are those with the term switched off, in the Zhuyin and Double Pinyin
/// decoders and in the Double Pinyin list. The same word without the record takes the term.
#[test]
fn a_word_learning_lifted_takes_no_term() {
    let base = "ㄔㄤˊ 長 -2.0\nㄓㄤˇ 長 -4.0\nㄓㄤˇ 掌 -3.0\n";
    let (capped, lm) = small(base, "", &["<s>", "</s>", "掌", "長"], &[0, 4, 5, 5]);
    let (cfg, reading) = (lm.scoring(Profile::Chat), ["ㄓㄤˇ".to_string()]);
    let mut learner = Learner::default();
    learner.teach("他們", &reading, "長", "掌", 1);
    let scheme = ShuangpinScheme::builtin(0).unwrap();
    let (fkb, segs) = (FirstKeyBodies::build(&capped.base().toneless(), &scheme), segment_with(&scheme, "vh"));
    // The scores of 長 read ㄓㄤˇ after 他們 (a single character is learned only after two): the list for the syllable, the list for its first key, and the best path that is 長 in each decoder.
    let scores = |taught: bool, term: bool| {
        capped.set_reading_active(term);
        let learn = taught.then_some(Learn { learner: &learner, before: "他們", after: None, today: 1, eps_global: 0.0, sinit: Sinit::Off, user: None });
        let list = |segs: &[FlySeg], first| {
            let known = taught.then_some((&learner, 1, 0.0));
            let list = capped.toneless_candidates(segs, first, &fkb, &lm, Profile::Chat, "他們", known, true, 0, crate::fuzzy::DELTA_SOUND, true, &[], None);
            list.into_iter().find(|c| c.word == "長").expect("長 is listed").score
        };
        let zhuyin = decode_segment_fuzzy(&capped, &reading, &lm, cfg, "他們", End::Eos, BEAM_S1, learn.as_ref(), true, 0, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap();
        let double = decode_segment_toneless(&capped, &segs, &lm, cfg, "他們", End::Eos, BEAM_S1, learn.as_ref(), true, 0, crate::fuzzy::DELTA_SOUND, None, true, None).unwrap();
        let zhuyin = zhuyin.iter().find(|(_, ws)| ws[0].0.as_str() == "長").expect("a Zhuyin path").0;
        let double = double.iter().find(|(_, ws)| ws[0].0 .0.as_str() == "長").expect("a Double Pinyin path").0;
        [list(&segs, None), list(&[], Some('v')), zhuyin, double]
    };
    let ((lifted, uses), off) = (checked(|| scores(true, true)), scores(true, false));
    assert_eq!(lifted.map(f64::to_bits), off.map(f64::to_bits), "the lifted word");
    assert!(uses > 0, "the table was used");
    let (plain, off) = (scores(false, true), scores(false, false));
    assert!(plain.iter().zip(off).all(|(a, b)| *a < b - 1.0), "premise: without the record the term costs it: {plain:?} {off:?}");
}

/// The ids are those of the model the lexicon was capped with: another vocabulary, another table.
#[test]
fn another_model_gives_other_ids() {
    let base = "ㄅ 甲 -1.0\nㄅ 乙 -2.0\n";
    let (a, la) = small(base, "", &["<s>", "</s>", "乙", "甲"], &[0, 4, 5, 5]);
    let (b, lb) = small(base, "", &["<s>", "</s>", "丙", "甲"], &[0, 4, 5, 5]);
    against_use(&a, &la);
    against_use(&b, &lb);
    let ids = |c: &CappedLexicon| (0..2).map(|p| c.one_syllable().unwrap().id(p).unwrap()).collect::<Vec<_>>();
    assert_eq!((ids(&a), ids(&b)), (vec![Some(3), Some(2)], vec![Some(3), None]));
}

/// The shipped lexicon with no pack, the default ones and all of them: from the texts, from the files an installer builds, with those kept mapped, and with
/// the load-time mappings refused. Whether capping moves an entry of this data is only printed: today none does, and the next test makes data where it does.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon many times: far too slow in an opt-level 1 debug build; make test-rust runs it")]
fn every_entry_of_the_shipped_lexicon_is_as_worked_out_at_use() {
    let Some((dir, lex, models)) = bundled_files() else { return };
    let packs = data("packs");
    for mask in [0, DEFAULT_PACKS, PACK_ALL] {
        let text = from_text(&data("lexicon"), &packs, mask, Layout::Standard);
        let seen = table(&text);
        eprintln!("packs {mask}: {seen:?}");
        assert!(seen.entries > 20_000 && seen.terms > 500 && seen.no_id > 1_000, "packs {mask}: {seen:?}");
        let of_files = |mode| load(&lex, &models, &packs, mask, Layout::Standard, mode);
        for (what, e) in [("read at use", of_files(AssetMode::MemoryFirst)), ("mapped", of_files(AssetMode::SpeedFirst)), ("no views", refuse_views(|| of_files(AssetMode::MemoryFirst)))] {
            assert_eq!((e.lexicon_source(), e.predidx_source()), ("mmap", "mmap"), "premise: the built files are read");
            assert_eq!(table(&e), seen, "packs {mask}, {what}");
            assert!(same_table(&e, &text), "packs {mask}, {what}: the table of the texts");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A copy of the lexicon folder whose overlay names common characters under one more reading. That makes them overlay words, so capping lowers their scores
/// to the model's count, and in many readings they fall behind the next character.
fn folder_that_capping_reorders() -> PathBuf {
    let dir = copy_folder(&data("lexicon"), "capped-order");
    let overlay = std::fs::read_to_string(dir.join("overlay-add.tsv")).unwrap();
    let base = std::fs::read_to_string(dir.join("bopomola-data.txt")).unwrap();
    let rows = base.lines().filter(|l| !l.starts_with(['#', '_'])).filter_map(|l| {
        let mut it = l.split_whitespace();
        Some((it.next()?, it.next()?, it.next()?.parse::<f64>().ok()?))
    });
    let single: Vec<(&str, &str, f64)> = rows.filter(|(r, w, _)| !r.contains('-') && w.chars().count() == 1).collect();
    let taken: BTreeSet<&str> = single
        .iter()
        .filter(|(r, ..)| *r == "ㄅ")
        .map(|x| x.1)
        .chain(overlay.lines().filter_map(|l| l.strip_prefix("ㄅ\t")?.split('\t').next()))
        .collect();
    let common: BTreeSet<&str> = single.iter().filter(|(_, w, score)| *score > -5.5 && !taken.contains(w)).map(|x| x.1).collect();
    let more: Vec<String> = common.iter().step_by(4).take(600).map(|w| format!("ㄅ\t{w}\t-7.9\tmanual\n")).collect();
    assert!(more.len() > 300, "premise: common characters to add ({})", more.len());
    std::fs::write(dir.join("overlay-add.tsv"), format!("{}\n{}", overlay.trim_end(), more.concat())).unwrap();
    dir
}

/// `CappedLexicon::toneless_candidates` with the scores as bits.
fn candidates(capped: &CappedLexicon, segs: &[FlySeg], first: Option<char>, fkb: &FirstKeyBodies, lm: &Lm) -> Vec<(String, u64, Vec<String>)> {
    let list = capped.toneless_candidates(segs, first, fkb, lm, Profile::Chat, "", None, true, 0, crate::fuzzy::DELTA_SOUND, true, &[], None);
    list.into_iter().map(|c| (c.word, c.score.to_bits(), c.reading)).collect()
}

/// Where capping moves entries, a position has another word than in the plain lexicon. The table is still right, and the decoders with it give every path,
/// every candidate and every score they give without it, for the readings it moves, alone and inside a line, in the three layouts.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon many times: far too slow in an opt-level 1 debug build; make test-rust runs it")]
fn the_decoders_are_right_where_capping_moves_entries() {
    let dir = folder_that_capping_reorders();
    let packs = data("packs");
    // The same engine twice, the second without its table.
    let mut a = from_text(&dir, &packs, DEFAULT_PACKS, Layout::Standard);
    let mut b = from_text(&dir, &packs, DEFAULT_PACKS, Layout::Standard);
    b.forget_one_syllable();
    std::fs::remove_dir_all(&dir).unwrap();
    let ((lm, with), without) = (a.model_parts(), b.model_parts().1);
    assert!(without.one_syllable().is_none());
    let lex = with.base();
    let moved: Vec<String> = lex
        .single_readings()
        .into_iter()
        .filter(|(_, range)| range.clone().any(|p| *lex.entry(p).0 != *with.cent_entry(p).0))
        .map(|(syl, _)| lex.syl_names()[syl as usize].clone())
        .collect();
    assert!(moved.len() > 30, "premise: {} readings", moved.len());
    // Both ways on the same input; the one with the table has every use of it checked, the other one has nothing to check.
    let both = |what: &str, run: &dyn Fn(&CappedLexicon) -> Vec<(u64, String)>| {
        let ((a, uses), (b, none)) = (checked(|| run(&with)), checked(|| run(&without)));
        assert!(a == b, "{what}");
        assert_eq!(none, 0, "{what}: the lexicon without a table used one");
        (a.len(), uses)
    };

    let cfg = lm.scoring(Profile::Chat);

    // Zhuyin: every path of the beam, with its score, alone and between two other syllables, with the fuzzy sounds on and off.
    let (mut paths, mut uses) = (0, 0);
    for syl in &moved {
        for line in [vec![syl.as_str()], vec!["ㄨㄛˇ", syl, "ㄉㄜ˙"]] {
            let syls: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            for fuzzy in [0, crate::fuzzy::FUZZY_SOUND] {
                let (n, u) = both(&format!("{line:?}, fuzzy {fuzzy}"), &|capped| {
                    let out = decode_segment_fuzzy(capped, &syls, &lm, cfg, "<s>", End::Eos, BEAM_S1, None, true, fuzzy, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap();
                    out.iter().map(|(score, ws)| (score.to_bits(), format!("{:?}", ws.iter().map(|w| (w.0.as_str(), w.1.to_bits(), w.2.to_bits(), w.3)).collect::<Vec<_>>()))).collect()
                });
                (paths, uses) = (paths + n, uses + u);
            }
        }
    }
    assert!(paths > 1_000 && uses > 1_000, "Zhuyin: {paths} paths, {uses} uses of the table checked");

    // Double Pinyin: the paths and the candidate list of every pair of keys, which read all the tones of a syllable, and the list of every first key.
    let scheme = ShuangpinScheme::builtin(0).unwrap();
    let fkb = FirstKeyBodies::build(&lex.toneless(), &scheme);
    let keys = || (b'a'..=b'z').map(char::from);
    let (mut listed, mut uses) = (0, 0);
    let list = |capped: &CappedLexicon, segs: &[FlySeg], first| candidates(capped, segs, first, &fkb, &lm).into_iter().map(|(w, score, r)| (score, format!("{w} {r:?}"))).collect::<Vec<_>>();
    for pair in keys().flat_map(|a| keys().map(move |b| String::from_iter([a, b]))) {
        let segs = segment_with(&scheme, &pair);
        let (n, u) = both(&format!("the keys {pair}"), &|capped| {
            let paths = decode_segment_toneless(capped, &segs, &lm, cfg, "<s>", End::Eos, BEAM_S1, None, true, 0, crate::fuzzy::DELTA_SOUND, None, true, None).unwrap_or_default();
            let paths = paths.iter().map(|(score, ws)| (score.to_bits(), format!("{:?}", ws.iter().map(|((w, lp, delta, ..), r)| (w.as_str(), lp.to_bits(), delta.to_bits(), r)).collect::<Vec<_>>())));
            paths.chain(list(capped, &segs, None)).collect()
        });
        (listed, uses) = (listed + n, uses + u);
    }
    for key in keys() {
        let (n, u) = both(&format!("the first key {key}"), &|capped| list(capped, &[], Some(key)));
        (listed, uses) = (listed + n, uses + u);
    }
    assert!(listed > 20_000 && uses > 20_000, "Double Pinyin: {listed} paths and candidates, {uses} uses checked");

    // Hanyu Pinyin: every path of its decoder, for every syllable it can type, alone and before another one.
    a.set_layout(Layout::Pinyin);
    b.set_layout(Layout::Pinyin);
    let (mut paths, mut uses) = (0, 0);
    let mut bodies: Vec<String> = moved.iter().map(|s| s.trim_end_matches(['ˊ', 'ˇ', 'ˋ', '˙']).to_string()).collect();
    bodies.dedup();
    for body in &bodies {
        for units in [vec![Unit::Full(body.clone())], vec![Unit::Full(body.clone()), Unit::Full("ㄉㄜ".into())]] {
            let run = |e: &mut Engine| e.decode_pattern(&units, usize::MAX).unwrap().into_iter().map(|(t, score)| (t, score.to_bits())).collect::<Vec<_>>();
            let ((x, u), y) = (checked(|| run(&mut a)), run(&mut b));
            assert!(x == y, "{body} in {} syllables", units.len());
            (paths, uses) = (paths + x.len(), uses + u);
        }
    }
    assert!(paths > 500 && uses > 1_000, "Hanyu Pinyin: {paths} paths, {uses} uses checked");

    // As typed.
    for layout in [Layout::Standard, Layout::Flypy, Layout::Pinyin] {
        a.set_layout(layout);
        b.set_layout(layout);
        let lines: Vec<Vec<Key>> = match layout {
            Layout::Standard => moved.iter().map(|s| [keys_of(layout, s), keys_of(layout, "ㄉㄜ˙")].concat()).collect(),
            Layout::Flypy => keys().map(|c| letters(&format!("{c}iwo{c}u"))).collect(),
            _ => crate::pinyin::zhuyin::syllables().iter().step_by(3).map(|s| letters(&format!("{s}wo{s}"))).collect(),
        };
        let mut uses = 0;
        for line in lines {
            for key in line {
                let ((x, u), y) = (checked(|| a.key(key).unwrap()), b.key(key).unwrap());
                assert!(x == y, "layout {}", layout as u32);
                uses += u;
            }
            typed(&mut a, [Key::new(KeyKind::Esc)]);
            typed(&mut b, [Key::new(KeyKind::Esc)]);
        }
        assert!(uses > 500, "layout {}: {uses} uses checked", layout as u32);
    }

    // The table itself, last: the decoders above find a wrong one by themselves.
    let seen = table(&a);
    eprintln!("{seen:?}");
    assert!(seen.moved > 100 && seen.moved_term > 20 && seen.moved_id > 20, "premise: capping moves entries whose terms and ids differ: {seen:?}");
}

/// A pack folder with one file.
fn pack(tag: &str, rows: &str) -> PathBuf {
    let dir = temp(tag);
    std::fs::write(dir.join("acg-add.tsv"), rows).unwrap();
    dir
}

/// What the table holds for `word` under `syl`: its term and whether it has an id.
fn answer(e: &Engine, syl: &str, word: &str) -> Option<(f64, bool)> {
    let (_, capped) = e.model_parts();
    let lex = capped.base();
    let (_, range) = lex.single_readings().into_iter().find(|(s, _)| lex.syl_names()[*s as usize] == syl)?;
    let p = range.clone().find(|&p| *capped.cent_entry(p).0 == *word)?;
    let table = capped.one_syllable().unwrap();
    Some((table.term(p).unwrap(), table.id(p).unwrap().is_some()))
}

/// The four kinds of pack row that change what the table holds, each alone and all at once, in an engine made from another's parts: the table is right entry
/// by entry, it is that of an engine built from the files, and so is every key's output. The shipped packs have none of these rows.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon many times: far too slow in an opt-level 1 debug build; make test-rust runs it")]
fn a_pack_row_that_changes_the_table_changes_it_at_a_switch() {
    let (lexicon, shipped) = (data("lexicon"), data("packs"));
    let rows = [
        ("new-reading", "ㄌㄧˇ\t妳\t-6.8\tacg\n"),
        // The best score of 妳 rises, which its term under ㄋㄧˇ is measured against. No one-syllable row: the reading table is the source's.
        ("best-score", "ㄋㄧˇ-ㄌㄧˇ\t妳\t-0.5\tacg\n"),
        ("unknown", "ㄌㄧˇ\t好\t-6.8\tacg-oov\n"),
        ("two-characters", "ㄌㄧˇ\t妳好\t-6.5\tacg\n"),
    ];
    let none = from_text(&lexicon, &shipped, 0, Layout::Standard);
    let plain = |syl, word| answer(&none, syl, word);
    assert_eq!((plain("ㄌㄧˇ", "妳"), plain("ㄌㄧˇ", "好"), plain("ㄌㄧˇ", "妳好")), (None, None, None), "premise: new entries");
    let all: String = rows.iter().filter(|(k, _)| *k != "unknown").map(|r| r.1).collect();
    let mut dirs: Vec<(&str, PathBuf)> = rows.iter().map(|(tag, rows)| (*tag, pack(tag, rows))).collect();
    dirs.push(("all", pack("all", &all)));
    let files: Vec<Engine> = dirs.iter().map(|(_, dir)| from_text(&lexicon, dir, 1, Layout::Standard)).collect();

    // The rows do what they are for.
    let got = |i: usize, syl, word| answer(&files[i], syl, word);
    let (term, known) = got(0, "ㄌㄧˇ", "妳").unwrap();
    assert!(term < 0.0 && known, "a rare reading of 妳: {term}");
    let (before, after) = (plain("ㄋㄧˇ", "妳").unwrap().0, got(1, "ㄋㄧˇ", "妳").unwrap().0);
    assert!(after < before, "the best score of 妳: {before} and {after}");
    assert!(plain("ㄏㄠˇ", "好").unwrap().1 && !got(2, "ㄏㄠˇ", "好").unwrap().1, "好 as an unknown word");
    assert_eq!(got(3, "ㄌㄧˇ", "妳好"), Some((0.0, plain_id(&none, "妳好"))), "a word of two characters");

    let typing: Vec<Key> = ["ㄌㄧˇ", "ㄏㄠˇ", "ㄏㄠˋ", "ㄏㄠˇ", "ㄌㄧˇ", "ㄋㄧˇ"].iter().flat_map(|s| keys_of(Layout::Standard, s)).collect();
    let default = from_text(&lexicon, &shipped, DEFAULT_PACKS, Layout::Standard);
    // Each set of packs with an engine built from the files and what it gives for these keys without a table.
    let mut sets: Vec<(String, Option<(&Path, u32)>, &Engine)> = vec![("no pack".into(), None, &none), ("the default packs".into(), Some((&shipped, DEFAULT_PACKS)), &default)];
    sets.extend(dirs.iter().zip(&files).map(|((tag, dir), e)| (tag.to_string(), Some((dir.as_path(), 1)), e)));
    let at_use: Vec<Vec<Output>> = sets
        .iter()
        .map(|(_, packs, files)| {
            let mut e = Engine::new_shared(&files.share().unwrap(), Layout::Standard, *packs).unwrap();
            e.forget_one_syllable();
            typed(&mut e, typing.iter().copied())
        })
        .collect();
    let switch = |from: usize, to: usize| {
        let (what, (_, packs, files)) = (format!("{} to {}", sets[from].0, sets[to].0), &sets[to]);
        let mut e = Engine::new_shared(&sets[from].2.share().unwrap(), Layout::Standard, *packs).unwrap();
        table(&e);
        assert!(same_table(&e, files), "{what}: the table of the files");
        let (out, uses) = checked(|| typed(&mut e, typing.iter().copied()));
        assert!(uses > 100, "{what}: {uses} uses checked");
        assert!(out == at_use[to], "{what}: the keys");
    };
    for i in 2..sets.len() {
        table(sets[i].2);
        assert!(!same_table(sets[i].2, &none), "premise: {} changes the table", sets[i].0);
        let next = if i + 1 < sets.len() { i + 1 } else { 2 };
        [(0, i), (i, 0), (i, next), (1, i), (i, 1)].map(|(from, to)| switch(from, to));
    }

    // A row that repeats an entry of the lexicon never gets as far as a table: the load fails, and the engine it was to be made from goes on.
    let repeat = pack("repeat", "ㄋㄧˇ\t妳\t-6.8\tacg\n");
    assert!(plain("ㄋㄧˇ", "妳").is_some(), "premise: 妳 is there");
    let mut src = Engine::new_shared(&none.share().unwrap(), Layout::Standard, None).unwrap();
    assert!(Engine::new_shared(&src.share().unwrap(), Layout::Standard, Some((&repeat, 1))).is_err());
    assert!(Engine::new_with_packs(&lexicon, Layout::Standard, Some((&repeat, 1))).is_err());
    assert!(same_table(&src, &none) && typed(&mut src, typing.iter().copied()).last().is_some_and(|o| !o.preedit.is_empty()));
    for dir in dirs.iter().map(|d| &d.1).chain([&repeat]) {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

fn plain_id(e: &Engine, word: &str) -> bool {
    e.model_parts().0.word_id(word).is_some()
}

/// Two engines with their own packs, one made from the other's parts, typed by turns: each keeps its own table, whichever goes first. Another model brings
/// another table, and a layout switch, a trim and the end of a composition leave the one there is alone.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon many times: far too slow in an opt-level 1 debug build; make test-rust runs it")]
fn every_engine_has_the_table_of_its_own_packs_and_model() {
    let (lexicon, shipped) = (data("lexicon"), data("packs"));
    let dir = pack("of-its-own", "ㄌㄧˇ\t妳\t-6.8\tacg\nㄌㄧˇ\t好\t-6.8\tacg-oov\n");
    let keys: Vec<Key> = ["ㄌㄧˇ", "ㄏㄠˇ", "ㄋㄧˇ"].iter().flat_map(|s| keys_of(Layout::Standard, s)).collect();
    for first_goes_first in [true, false] {
        let mut a = from_text(&lexicon, &shipped, DEFAULT_PACKS, Layout::Standard);
        let mut b = Engine::new_shared(&a.share().unwrap(), Layout::Standard, Some((&dir, 1))).unwrap();
        assert!(!same_table(&a, &b), "premise: two tables");
        let (_, uses) = checked(|| {
            for &key in &keys {
                a.key(key).unwrap();
                b.key(key).unwrap();
            }
        });
        assert!(uses > 100, "{uses} uses checked");
        let mut left = if first_goes_first {
            drop(a);
            b
        } else {
            drop(b);
            a
        };
        table(&left);
        assert!(checked(|| typed(&mut left, keys.iter().copied())).1 > 50, "the one that is left types on");
    }

    let mut e = from_text(&lexicon, &shipped, DEFAULT_PACKS, Layout::Standard);
    let (_, before) = e.model_parts();
    for layout in [Layout::Flypy, Layout::Pinyin, Layout::Standard] {
        e.set_layout(layout);
        typed(&mut e, letters("jihao"));
        e.trim_memory();
        typed(&mut e, [Key::new(KeyKind::Esc)]);
        assert!(Arc::ptr_eq(&before, &e.model_parts().1), "layout {}: the lexicon and its table stay", layout as u32);
    }
    against_use(&before, &e.model_parts().0);
    let small = dir.join("small.sjlm");
    let model = lm_bytes(&["<s>", "</s>", "好", "妳"], &[0, 4, 9, 1], &[(0, 4, &[(2, 3), (3, 1)])]);
    std::fs::write(dir.join("classes.sjc"), test_classes(&model, 2, 0.5, &[3, 4, 0, 1], &[1.0; 4], &[0.2; 25])).unwrap();
    std::fs::write(&small, model).unwrap();
    e.load_lm(&small).unwrap();
    let seen = table(&e);
    assert_eq!(seen.entries - seen.no_id, (before.base().single_readings().iter().flat_map(|(_, r)| r.clone()).filter(|&p| matches!(&*before.cent_entry(p).0, "好" | "妳")).count()), "the ids of a model of two characters");
    assert!(checked(|| typed(&mut e, keys.iter().copied())).1 > 50);
    e.load_lm(&data("lm").join("bigram.sjlm")).unwrap();
    assert!(e.model_parts().1.one_syllable() == before.one_syllable(), "the first model again");
    std::fs::remove_dir_all(dir).unwrap();
}
