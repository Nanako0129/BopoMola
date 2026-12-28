//! The row from the runs against the scan it replaces: the same entries, readings, tiers and score bits in the same order, over toys that hold every
//! odd case and over the shipped data with several sets of packs.

use super::super::scan::Scan;
use super::super::*;
use super::*;
use crate::engine::{capping_overlay, load_lexicon_packs, read_packs_detailed, PACK_ALL, PACK_OOV};
use std::path::PathBuf;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

/// How many rows were compared, how many of them the runs answered, and how many items they had.
#[derive(Default, Debug)]
struct Tally {
    rows: usize,
    run: usize,
    items: usize,
}

type Item = (u32, bool, String, u64, usize, Vec<String>);

fn items(idx: &Index, row: Row) -> Vec<Item> {
    row.into_iter().map(|(h, s, t)| (h.0.wix, h.1, idx.hword(h).to_string(), s.to_bits(), t, idx.reading_names(h))).collect()
}

/// One query both ways. The buffers are the caller's, as the engine keeps them from query to query.
fn same(t: &mut Tally, idx: &Index, scan: &Scan<'_>, lm: &Lm, cfg: Scoring, v: &str, q: &Query<'_>, sc: &mut RunScratch) {
    t.rows += 1;
    let Some(new) = idx.row_run(lm, cfg, v, q, sc) else { return };
    t.run += 1;
    let (new, old) = (items(idx, new), items(idx, scan.general(lm, cfg, v, q)));
    t.items += old.len();
    if new != old {
        let at = old.iter().zip(&new).position(|(a, b)| a != b).unwrap_or(old.len().min(new.len()));
        panic!("query {}: {} units, K {} most {:?}: {} items, {} from the scan; first difference at {at}", t.rows, q.units.len(), q.limit, q.max_chars, new.len(), old.len());
    }
}

fn prefix_units(idx: &Index) -> Vec<Unit> {
    let mut p: Vec<Vec<char>> = idx.core.order.res.prefixes.iter().chain(&idx.order.prefixes).cloned().collect();
    p.sort();
    p.dedup();
    p.into_iter().map(|chars| Unit { chars, done: false, tone: None }).collect()
}

fn syllable_units(idx: &Index) -> Vec<Unit> {
    idx.core.syls.iter().chain(idx.layer.iter().flat_map(|l| &l.syls)).flatten().map(|y| Unit { chars: y.chars.clone(), done: true, tone: y.tone }).collect()
}

/// Units of two to `most` syllables out of the index's own readings, the last one cut to a prefix or finished, some with another tone.
fn long_units(idx: &Index, n: usize, most: usize, rng: &mut Rng) -> Vec<Vec<Unit>> {
    let core = idx.core.ents.len();
    let total = core + idx.layer.as_ref().map_or(0, |l| l.ents.len());
    let mut out = Vec::new();
    while out.len() < n {
        let i = rng.below(total);
        let h = if i < core { Hit(idx.core.ents.get(i), false) } else { Hit(idx.layer.as_ref().unwrap().ents.get(i - core), true) };
        let mut us: Vec<Unit> = idx.hsyl_ids(h).iter().filter_map(|s| idx.syl(s)).map(|y| Unit { chars: y.chars.clone(), done: true, tone: y.tone }).collect();
        if us.len() < 2 {
            continue;
        }
        us.truncate(2 + rng.below(us.len().min(most) - 1));
        if rng.below(8) == 0 {
            let k = rng.below(us.len());
            us[k].tone = [None, Some('ˊ'), Some('ˇ'), Some('ˋ')][rng.below(4)];
        }
        if rng.below(4) != 0 {
            let l = us.last_mut().unwrap();
            let k = 1 + rng.below(l.chars.len());
            l.chars.truncate(k);
            (l.done, l.tone) = (false, None);
        }
        out.push(us);
    }
    out
}

// ---------- toys ----------

/// Words with ties, several readings, lengths over the limits, first characters shared between syllables, and words the model lacks.
const WORDS: [&str; 14] = ["一", "一丁", "丁", "丁一", "七", "七七", "上", "上一", "下", "不", "不一", "丐", "丑", "且"];

/// `empty`: some edges with count 0, which only a version 1 model can have; their words are successors without a count. The others are of version 1 or 2, drawn; in
/// version 2 the sentence end has no row.
fn toy_model(sides: bool, empty: bool, rng: &mut Rng) -> Lm {
    let mut known: Vec<&str> = WORDS.iter().copied().filter(|w| !["丐", "丁一"].contains(w)).collect();
    known.sort_unstable();
    let all: Vec<&str> = ["<s>", "</s>"].into_iter().chain(known).collect();
    let uni: Vec<u64> = (0..all.len()).map(|i| if i < 2 { 0 } else { 1 + i as u64 % 3 }).collect();
    let two = !empty && rng.below(2) == 0;
    // A third of the edges missing, the word 3 without a row.
    let count = |c: usize, r: usize| if c == 3 || two && c == 1 { 0 } else { r as u32 };
    let rows: Vec<Vec<(u32, u32)>> = (0..all.len()).map(|c| (1..all.len() as u32).map(|w| (w, count(c, [0, 0, 1, 2, 3, 3][rng.below(6)]))).filter(|e| e.1 != 0 || empty && e.0 % 3 == 0 && c != 3).collect()).collect();
    let ctxs: Vec<(u32, u64, &[(u32, u32)])> = rows.iter().enumerate().filter(|(_, r)| !r.is_empty()).map(|(c, r)| (c as u32, r.iter().map(|e| e.1 as u64).sum::<u64>() + 2, &r[..])).collect();
    let model = if two { crate::lm::tests::lm_v2_bytes(&all, &uni, &ctxs) } else { crate::lm::tests::lm_bytes(&all, &uni, &ctxs) };
    if !sides {
        return Lm::parse(&model).unwrap();
    }
    let cls: Vec<u16> = (0..all.len()).map(|i| if i < 2 || i % 5 == 0 { 0xFFFF } else { i as u16 % 3 }).collect();
    let emit: Vec<f64> = (0..all.len()).map(|i| if cls[i] == 0xFFFF { 0.0 } else { 0.1 + i as f64 / 40.0 }).collect();
    let pc: Vec<f64> = (0..25).map(|i| 0.05 + (i * 7 % 11) as f64 / 20.0).collect();
    let mut lm = Lm::parse_with_classes(&model, &crate::lm::test_classes(&model, 2, 0.3, &cls, &emit, &pc)).unwrap();
    lm.add_kn(&crate::lm::test_kn(&model, 0.6, &(0..all.len() as u32).map(|i| i * 3 % 7).collect::<Vec<_>>())).unwrap();
    lm
}

/// Up to `n` rows, no word twice under a reading (the lexicon refuses that).
fn rows_of(n: usize, sep: [&str; 3], rng: &mut Rng) -> Vec<String> {
    const SYLS: [&str; 9] = ["ㄅ", "ㄅㄚ", "ㄅㄚˋ", "ㄅㄞ", "ㄇㄚ", "ㄇㄚ˙", "ㄉㄧㄚ", "ㄉㄧ", "ㄉㄚˇ"];
    (0..n)
        .map(|_| {
            let w = WORDS[rng.below(WORDS.len())];
            let r: Vec<&str> = w.chars().map(|_| SYLS[rng.below(SYLS.len())]).collect();
            ((r.join("-"), w), 2 + rng.below(3))
        })
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_iter()
        .map(|((r, w), lp)| format!("{r}{}{w}{}-{lp}{}\n", sep[0], sep[1], sep[2]))
        .collect()
}

/// A random lexicon, the rows of a pack over it (`packed`; else none), and the rows of its own that the prediction list leaves out, tagged so. `longest`:
/// also a word of 31 characters, the first length a record does not hold.
fn toy_lexicon(packed: bool, longest: bool, rng: &mut Rng) -> (Arc<Lexicon>, String, String) {
    let (core, pack, refill) = toy_texts(packed, longest, rng);
    let core = Arc::new(Lexicon::parse(&core).unwrap());
    (if pack.is_empty() { core } else { Arc::new(core.with_layer(&pack).unwrap()) }, pack, refill)
}

/// `toy_lexicon` as texts: the core's rows and the two others.
fn toy_texts(packed: bool, longest: bool, rng: &mut Rng) -> (String, String, String) {
    let long = longest.then(|| format!("{} {} -2\n", ["ㄅ"; 31].join("-"), "一".repeat(31)));
    let base: String = rows_of(30, [" ", " ", ""], rng).into_iter().chain(long).collect();
    // A pack may add words to a reading the core has, not a word the reading has.
    let known: HashSet<(&str, &str)> = base.lines().filter_map(|l| l.split_once(' ')).filter_map(|(r, l)| Some((r, l.split_once(' ')?.0))).collect();
    let new = |l: &String| matches!(l.split('\t').collect::<Vec<_>>()[..], [r, w, ..] if !known.contains(&(r, w)));
    let pack: String = if packed { rows_of(8, ["\t", "\t", "\tacg"], rng).into_iter().filter(new).collect() } else { String::new() };
    let refill = base.lines().filter(|_| rng.below(6) == 0).map(|l| l.splitn(3, ' ').collect::<Vec<_>>()).map(|c| format!("{}\t{}\t{}\trefill\n", c[0], c[1], c[2])).collect();
    (base, pack, refill)
}

/// The index of `capped`; in some of the rounds with a layer, as if its packs took whole readings away, which no pack does (`Index::without_readings`): else
/// an entry of the core that is no longer live has a copy in the layer, and a row that took it by mistake would look the same.
fn index_of<'a>(round: usize, capped: &'a CappedLexicon, lm: &Lm, made: &'a mut Option<Index>) -> &'a Index {
    if round % 6 == 5 { made.insert(Index::without_readings(capped, lm, &["ㄅ", "ㄅㄚ", "ㄇㄚ"])) } else { capped.predict_index(lm) }
}

/// Every prefix, syllable and pair of units after every word, for small and large `K`, with and without a length limit, over random lexicons with and
/// without a layer and side files, with readings the list leaves out.
#[test]
fn the_runs_give_the_scans_rows_on_random_small_lexicons() {
    let mut rng = Rng(0x5eed);
    let (mut t, mut start_rows, mut left_out, mut replaced) = (Tally::default(), 0, 0, 0);
    let mut sc = RunScratch::default();
    for round in 0..60 {
        let lm = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
        let (lex, pack, refill) = toy_lexicon(round % 2 == 1, false, &mut rng);
        let capped = CappedLexicon::with_packs(lex, &format!("{refill}{pack}"), &pack, &lm, None).unwrap();
        let mut made = None;
        let idx = index_of(round, &capped, &lm, &mut made);
        let scan = Scan::new(idx);
        left_out += idx.excl.len();
        replaced += idx.layer.as_ref().map_or(0, |l| l.dead_ents.iter().map(|w| w.count_ones()).sum());
        let mut units: Vec<Vec<Unit>> = prefix_units(idx).into_iter().chain(syllable_units(idx)).map(|u| vec![u]).collect();
        units.extend(syllable_units(idx).iter().flat_map(|a| prefix_units(idx).into_iter().chain(syllable_units(idx)).map(move |b| vec![a.clone(), b])));
        units.push(vec![Unit { chars: vec!['ㄓ'], done: false, tone: None }]);
        // Half of the rounds without the sentence start's table, so that its row is walked too.
        if round % 4 < 2 {
            idx.start_totals(&lm);
        }
        let before = START_ROWS.with(|c| c.get());
        for profile in [Profile::Chat, Profile::Formal] {
            for v in ["<s>", "無"].into_iter().chain(WORDS) {
                for us in &units {
                    for (limit, max_chars) in [(1, None), (3, None), (27, None), (40, None), (2, Some(1)), (9, Some(2)), (9, Some(0))] {
                        same(&mut t, idx, &scan, &lm, lm.scoring(profile), v, &Query { units: us, mode: Mode::P, limit, max_chars }, &mut sc);
                    }
                }
            }
        }
        start_rows += START_ROWS.with(|c| c.get()) - before;
    }
    println!("runs: {t:?}, {start_rows} from the sentence start's table, {left_out} readings left out, {replaced} entries replaced");
    assert_eq!(t.rows, t.run, "every one of them is a run");
    assert!(t.items > 500_000 && start_rows > 1_000 && left_out > 100 && replaced > 100, "premises");
}

/// Words of a pack that score above everything the bounds' scale was made from, which have no bound (the best is the last one looked at), and a length limit no word of the longest kind is over.
#[test]
fn words_past_the_scale_and_of_the_longest_kind_are_found() {
    let mut rng = Rng(0x31);
    let (mut t, mut sc) = (Tally::default(), RunScratch::default());
    let (mut high, mut long) = (0, 0);
    for round in 0..24 {
        let lm = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
        let (core, pack, refill) = toy_texts(true, true, &mut rng);
        let pack = format!("{pack}ㄅ\t丙\t-0.01\tacg\nㄅㄚ-ㄅ\t丙午\t-0.2\tacg\nㄅㄞ-ㄅ\t丙申\t-0.4\tacg\n");
        let lex = Arc::new(Arc::new(Lexicon::parse(&core).unwrap()).with_layer(&pack).unwrap());
        let capped = CappedLexicon::with_packs(lex, &format!("{refill}{pack}"), &pack, &lm, None).unwrap();
        let idx = capped.predict_index(&lm);
        let scan = Scan::new(idx);
        for us in prefix_units(idx).into_iter().chain(syllable_units(idx)).map(|u| [u]) {
            for v in ["<s>", "無", "一"] {
                for (limit, max_chars) in [(1, None), (3, None), (27, None), (60, Some(30)), (60, Some(31)), (60, Some(40))] {
                    let q = Query { units: &us, mode: Mode::P, limit, max_chars };
                    same(&mut t, idx, &scan, &lm, lm.scoring(Profile::Chat), v, &q, &mut sc);
                    let row = items(idx, scan.general(&lm, lm.scoring(Profile::Chat), v, &q));
                    high += usize::from(limit == 1 && row.iter().any(|x| x.2.starts_with('丙')));
                    long += usize::from(max_chars == Some(31) && row.iter().any(|x| x.2.chars().count() == 31));
                }
            }
        }
    }
    assert_eq!(t.rows, t.run, "every one of them is a run");
    assert!(high > 50 && long > 20, "premises: {high} rows led by a pack's word, {long} with the longest word");
}

/// The change of the units' sums, added up word by word, is that of the sorted list it replaced (`change_by_list::check` compares them to the bit in every
/// build of these tests): on random small lexicons, most with model sides, half with readings taken away whole, and on the shipped packs.
#[test]
fn the_change_of_the_sums_is_that_of_the_sorted_list() {
    let mut rng = Rng(0xadd);
    let before = change_by_list::seen();
    for round in 0..600 {
        let lm = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
        let (lex, pack, refill) = toy_lexicon(true, false, &mut rng);
        let capped = CappedLexicon::with_packs(lex, &format!("{refill}{pack}"), &pack, &lm, None).unwrap();
        index_of(if round % 2 == 0 { 5 } else { 0 }, &capped, &lm, &mut None); // every other one with readings taken away whole
    }
    let seen = change_by_list::seen();
    let [units, classes, gone] = [0, 1, 2].map(|i| seen[i] - before[i]);
    println!("sums on toys: {units} units, {classes} classes, {gone} with a part taken away");
    assert!(units > 2_000 && classes > 1_000 && gone > 200, "premises");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and packs: the release core job and make test-rust run it")]
fn the_change_of_the_sums_is_that_of_the_sorted_list_on_the_shipped_packs() {
    let (dir, packs) = (root().join("data/lexicon"), root().join("data/packs"));
    let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap();
    for mask in [0, 29, PACK_ALL] {
        let (lex, text) = load_lexicon_packs(&dir, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
        let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), &read_packs_detailed(&packs, mask & PACK_OOV).unwrap(), &lm, None).unwrap();
        let before = change_by_list::seen();
        capped.predict_index(&lm);
        let seen = change_by_list::seen();
        let [units, classes, gone] = [0, 1, 2].map(|i| seen[i] - before[i]);
        println!("sums, mask {mask}: {units} units, {classes} classes, {gone} with a part taken away");
        assert!(if mask == 0 { units == 0 } else { units > 1_000 && classes > 10_000 }, "premises");
    }
}

/// A count table over the toys' words: some after digits, some only after certain words, with ties and with counts of words the lexicon lacks.
fn toy_digits(rng: &mut Rng) -> DigitTable {
    let mut text = String::from("T\t1000\nN\t60\nC\t1\t4\n");
    for w in WORDS.into_iter().chain(["外", "外一"]) {
        if rng.below(3) != 0 {
            text += &format!("W\t{w}\t{}\n", 1 + rng.below(3));
        }
    }
    for v in ["<s>", "一", "丁", "上", "不"] {
        let rows: Vec<String> = WORDS.into_iter().chain(["外"]).filter(|_| rng.below(3) == 0).map(|w| format!("P\t{v}\t{w}\t")).collect();
        rows.into_iter().for_each(|r| text += &format!("{r}{}\n", 1 + rng.below(3)));
        // One of them has rows of its own but no total.
        if v != "不" {
            text += &format!("Q\t{v}\t{}\n", 20 + rng.below(9));
        }
    }
    DigitTable::parse(&text).unwrap()
}

fn toy_english(rng: &mut Rng) -> crate::english_next::EnglishTable {
    let mut text = String::new();
    for e in ["ok", "app", "none"] {
        text += &format!("E\t{e}\t90\n");
        for w in WORDS.into_iter().chain(["外"]) {
            if e != "none" && rng.below(3) == 0 {
                text += &format!("W\t{e}\t{w}\t{}\n", 1 + rng.below(3));
            }
        }
    }
    crate::english_next::EnglishTable::parse(&text).unwrap()
}

/// The rows after digits and after an English word, with units and without, against their scans, over the same kind of lexicons.
#[test]
fn the_rows_after_digits_and_english_are_the_scans_on_random_small_lexicons() {
    let mut rng = Rng(0xd161);
    let (mut rows, mut found, mut started) = (0usize, [0usize; 4], 0usize);
    let mut sc = RunScratch::default();
    for round in 0..60 {
        let lm = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
        let (lex, pack, refill) = toy_lexicon(round % 2 == 1, false, &mut rng);
        let capped = CappedLexicon::with_packs(lex, &format!("{refill}{pack}"), &pack, &lm, None).unwrap();
        let mut made = None;
        let idx = index_of(round, &capped, &lm, &mut made);
        if round % 4 < 2 {
            idx.start_totals(&lm);
        }
        let scan = Scan::new(idx);
        let (table, english) = (toy_digits(&mut rng), toy_english(&mut rng));
        let words = idx.digit_words_shared_sharded(&table.all_words_sharded());
        let sums = DigitSums::build(&table, idx, &words);
        let after = AfterDigits::build(idx, &lm, &table, &sums, &words);
        let e_words = idx.digit_words_shared(&english.all_words());
        let units: Vec<Vec<Unit>> = prefix_units(idx).into_iter().chain(syllable_units(idx)).map(|u| vec![u]).chain((0..20).flat_map(|_| {
            let (a, b) = (syllable_units(idx), prefix_units(idx));
            [vec![a[rng.below(a.len())].clone(), b[rng.below(b.len())].clone()]]
        })).collect();
        let before = START_ROWS.with(|c| c.get());
        for cfg in [Profile::Chat, Profile::Formal].map(|p| lm.scoring(p)) {
            for v in ["<s>", "無"].into_iter().chain(WORDS) {
                for limit in [1, 2, 5, 27, 40] {
                    let (new, old) = (after.bare_row(&lm, &table, &sums, &words, cfg, v, limit).unwrap(), row_digits_bare_scan(&lm, &table, &words, cfg, v, limit));
                    let bits = |r: &[(String, f64, Vec<String>)]| r.iter().map(|x| (x.0.clone(), x.1.to_bits(), x.2.clone())).collect::<Vec<_>>();
                    assert_eq!(bits(&new), bits(&old), "round {round}: the bare row after digits, K {limit}");
                    found[0] += old.len();
                }
                for us in &units {
                    for (limit, max_chars) in [(1, None), (3, None), (27, None), (40, None), (2, Some(1)), (9, Some(2))] {
                        let q = Query { units: us, mode: Mode::P, limit, max_chars };
                        let new = idx.row_digits_run(&lm, &table, &sums, &after, cfg, v, &q, &mut sc).expect("a run");
                        let old = scan.digits(&lm, &table, cfg, v, &q);
                        found[1] += old.len();
                        assert!(items(idx, new) == items(idx, old), "round {round}: digits and {} units, K {limit} most {max_chars:?}", us.len());
                        for e in ["ok", "none"] {
                            let f = english.get(e).unwrap();
                            let new = idx.row_english_run(&lm, f, &e_words, cfg, v, &q, &mut sc).expect("a run");
                            let old = scan.english(&lm, f, cfg, v, &q);
                            found[2] += old.len();
                            found[3] += old.iter().filter(|x| x.2 == 2).count();
                            assert!(items(idx, new) == items(idx, old), "round {round}: English and {} units, K {limit} most {max_chars:?}", us.len());
                        }
                        rows += 3;
                    }
                }
            }
        }
        started += START_ROWS.with(|c| c.get()) - before;
    }
    println!("runs after digits and English: {rows} rows, items {found:?}, {started} from the sentence start's table");
    assert!(found.iter().all(|&n| n > 10_000) && started > 1_000, "premises");
}

/// The walks by word of Double Pinyin for sets of syllable bodies, and the best entry of every successor, against the scans: the same words in the same
/// order, the same entries, the same score bits.
fn same_continuations(idx: &Index, lm: &Lm, cfg: Scoring, v: &str, bodies: &[Vec<char>], pick: usize, len: RangeInclusive<usize>, found: &mut usize) {
    let body = |s: usize| idx.syl(s as u32).and_then(|y| bodies.binary_search(&y.chars).ok()).map(|b| b as u32);
    let allowed: Vec<u32> = (0..bodies.len() as u32).filter(|b| pick >> (b % 60) & 1 == 1).collect();
    let (scores, ctx) = (lm.scores(cfg, lm.context_of(v)), lm.plain_ctx(lm.context_of(v)));
    let item = |wid: u32, s: f64, h: Hit| (wid, s.to_bits(), h.0.wix, h.1, idx.reading_names(h), h.0.lp.to_bits());
    let (mut new, mut old, mut sc) = (Vec::new(), Vec::new(), RunScratch::default());
    idx.seen_under(&scores, &allowed, len.clone(), body, &mut sc, |wid, s, spot| {
        assert_eq!((spot.len, spot.lp.to_bits()), (idx.hit_of(&spot).0.wlen as usize, idx.hit_of(&spot).0.lp.to_bits()));
        new.push(item(wid, s, idx.hit_of(&spot)));
    });
    idx.seen_under_scan(&ctx, &allowed, len.clone(), body, |wid, k, h| old.push(item(wid, ctx.word_kept(cfg, wid, k, h.0.lp), h)));
    assert_eq!(new, old, "after {v}, bodies {allowed:?}, lengths {len:?}");
    *found += old.len();
    let mut sc = RunScratch::default();
    for (wid, k) in ctx.seen().filter(|e| e.0 >= 2).take(600) {
        let new = idx.continuation(&scores, wid, k, &len, &mut sc).map(|(s, spot)| item(wid, s, idx.hit_of(&spot)));
        assert_eq!(new, idx.best_of_wid(wid, len.clone()).map(|h| item(wid, ctx.word_kept(cfg, wid, k, h.0.lp), h)), "after {v}: {wid}, lengths {len:?}");
    }
}

/// The row after a chosen word against its definition: of the 64 words of the row counted most (the higher id on a tie) those the lexicon has an entry
/// of, each with its best one (the core's before the layer's on a tie), scored by the model's full formula.
fn same_next_words(idx: &Index, lm: &Lm, capped: &CappedLexicon, cfg: Scoring, u: Option<&str>, v: &str, found: &mut usize) {
    let mut most: Vec<(u32, u32)> = lm.plain_ctx(lm.context_of(v)).seen().map(|(wid, k)| (k, wid)).collect();
    most.sort_unstable_by(|a, b| b.cmp(a));
    most.truncate(64);
    for demote in [false, true] {
        let mut old: Vec<(f64, String)> = Vec::new();
        for &(_, wid) in most.iter().filter(|_| lm.plain_ctx(lm.context_of(v)).tot >= PREDICT_CHAIN_MIN_TOT) {
            let [core, layer] = idx.live_of_wid(wid).map(|x| x.first().copied());
            let Some(h) = better(core, layer) else { continue };
            let word = idx.hword(h).to_string();
            let Some((lp, delta)) = capped.best_lp_delta(&idx.reading_names(h), &word).filter(|_| word.chars().all(crate::learn::is_han)) else { continue };
            let s = lm.word3_in(&mut Default::default(), cfg, u.and_then(|u| lm.word_id(u)), lm.word_id(v), Some(wid), lp);
            old.push((s - if demote { delta } else { 0.0 }, word));
        }
        old.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        old.truncate(27);
        let new = predict_next_word(idx, lm, capped, cfg, demote, u, v, 27);
        let bits = |v: &mut dyn Iterator<Item = (f64, String)>| v.map(|(s, w)| (s.to_bits(), w)).collect::<Vec<_>>();
        assert_eq!(bits(&mut new.into_iter().map(|(w, s, _)| (s, w))), bits(&mut old.into_iter().inspect(|_| *found += 1)), "after {u:?} {v}");
    }
}

/// The distinct syllables without their tones, sorted.
fn bodies_of(idx: &Index) -> Vec<Vec<char>> {
    let mut b: Vec<Vec<char>> = syllable_units(idx).into_iter().map(|u| u.chars).collect();
    b.sort();
    b.dedup();
    b
}

#[test]
fn the_continuations_are_the_scans_on_random_small_lexicons() {
    let mut rng = Rng(0xf1f1);
    let (mut found, mut next, mut ties) = (0, 0, 0);
    for round in 0..60 {
        let lm = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
        let (lex, pack, refill) = toy_lexicon(round % 2 == 1, true, &mut rng);
        let capped = CappedLexicon::with_packs(lex, &format!("{refill}{pack}"), &pack, &lm, None).unwrap();
        let idx = capped.predict_index(&lm);
        let bodies = bodies_of(idx);
        ties += (2..lm.vocab_len() as u32).filter(|&w| matches!(idx.live_of_wid(w), [c, l] if c.first().zip(l.first()).is_some_and(|(c, l)| c.0.lp == l.0.lp))).count();
        for cfg in [lm.scoring(Profile::Chat), lm.scoring(Profile::Formal), 0.5.into()] {
            for v in ["<s>", "無"].into_iter().chain(WORDS) {
                for len in [1..=1, 1..=2, 2..=40] {
                    same_continuations(idx, &lm, cfg, v, &bodies, rng.below(1 << 30), len, &mut found);
                }
                same_next_words(idx, &lm, &capped, cfg, Some(WORDS[rng.below(WORDS.len())]), v, &mut next);
            }
        }
    }
    println!("continuations: {found} words, after a chosen word {next}, {ties} words with a core and a layer entry of one score");
    assert!(found > 10_000 && next > 1_000 && ties > 20, "premise");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and packs: the release core job and make test-rust run it")]
fn the_continuations_are_the_scans_on_the_shipped_data() {
    let mut rng = Rng(0xf1f2);
    let (dir, packs) = (root().join("data/lexicon"), root().join("data/packs"));
    let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap();
    let ctxs = contexts(&lm, 12, 20, &mut rng);
    for mask in [0, 29, PACK_ALL] {
        let (lex, text) = load_lexicon_packs(&dir, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
        let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), &read_packs_detailed(&packs, mask & PACK_OOV).unwrap(), &lm, None).unwrap();
        let idx = capped.predict_index(&lm);
        let (bodies, mut found, mut next) = (bodies_of(idx), 0, 0);
        for cfg in [Profile::Chat, Profile::Formal].map(|p| lm.scoring(p)) {
            for v in &ctxs {
                same_next_words(idx, &lm, &capped, cfg, Some(&ctxs[rng.below(ctxs.len())]), v, &mut next);
                for len in [1..=1, 1..=8, 2..=8] {
                    // A handful of bodies out of about 400, as a key pair and its fuzzy sounds give.
                    let pick = 1 << rng.below(60) | 1 << rng.below(60);
                    same_continuations(idx, &lm, cfg, v, &bodies, pick, len, &mut found);
                }
            }
        }
        println!("continuations: mask {mask}: {} contexts, {found} words, after a chosen word {next}", ctxs.len());
        assert!(found > 1_000 && next > 1_000);
    }
}

/// Rows of abbreviations and of the other queries that are no run, those of one key planned together and each alone, against the definition.
fn same_cuts(idx: &Index, scan: &Scan<'_>, lm: &Lm, cfg: Scoring, v: &str, queries: &[Query<'_>], found: &mut usize) {
    let mut planned = ScanScratch::default();
    planned.plan(idx, queries.iter().map(|q| (q.units, q.mode)));
    for q in queries {
        let old = items(idx, scan.general(lm, cfg, v, q));
        for (how, scratch) in [("planned", &mut planned), ("alone", &mut ScanScratch::default())] {
            let new = items(idx, row_general(idx, lm, cfg, v, q, scratch));
            assert!(new == old, "{how}: {} units, mode {} K {} most {:?}", q.units.len(), q.mode as u8, q.limit, q.max_chars);
        }
        *found += old.len();
    }
}

/// Words of three syllables for the test below, some alike in the first two: `WORDS` has none.
const THREES: &str = "ㄅㄚ-ㄇㄚ-ㄅ 丁七上 -2\nㄅㄚ-ㄇㄚ-ㄉㄧ 丁七下 -2\nㄅㄚ-ㄇㄚ-ㄇㄚ˙ 丁七不 -3\nㄅㄞ-ㄉㄧㄚ-ㄅㄚˋ 七上一 -3\nㄅㄞ-ㄉㄧㄚ-ㄉㄚˇ 七上丑 -4\nㄉㄧ-ㄅ-ㄇㄚ 上下不 -3\n";

/// Every way to type two units and many of three, open and finished in every mix, in every mode, under both profiles and another lambda; and the rows
/// behind an English word and digits, which take the same entries.
#[test]
fn the_abbreviations_are_the_definitions_on_random_small_lexicons() {
    let mut rng = Rng(0xabb2);
    let (mut found, mut of, mut threes) = (0, [0usize; 3], 0);
    for round in 0..24 {
        // Half of them with the index of a file, where the length and the second syllable alone settle one unit and two.
        let (built, file);
        let (lm, capped) = if round % 4 < 2 {
            built = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
            let (core, pack, refill) = toy_texts(round % 2 == 1, round % 3 == 0, &mut rng);
            let core = Arc::new(Lexicon::parse(&format!("{core}{THREES}")).unwrap());
            let lex = if pack.is_empty() { core } else { Arc::new(core.with_layer(&pack).unwrap()) };
            (&built, CappedLexicon::with_packs(lex, &format!("{refill}{pack}"), &pack, &built, None).unwrap())
        } else {
            let lm = toy_model(round % 3 != 0, round % 5 == 0, &mut rng);
            let (core, pack, _) = toy_texts(round % 2 == 1, round % 3 == 0, &mut rng);
            let core = format!("{core}{THREES}");
            file = crate::predidx::tests::toy_of(&format!("abbreviations-{round}"), &format!("{core}ㄉㄚ 大 -2.9\nㄉㄚ 打 -3.1\n"), lm);
            (&file.lm, file.loaded(&pack))
        };
        let mut made = None;
        let idx = index_of(round, &capped, lm, &mut made);
        let scan = Scan::new(idx);
        // An open unit without a symbol too, which stands for any syllable but in the first place.
        let any = Unit { chars: Vec::new(), done: false, tone: None };
        let half = syllable_units(idx).into_iter().flat_map(|u| [Unit { chars: u.chars[..1].to_vec(), ..u.clone() }, u]);
        let one: Vec<Unit> = prefix_units(idx).into_iter().chain(half).chain([any]).collect();
        let mut units: Vec<Vec<Unit>> = one.iter().map(|u| vec![u.clone()]).chain(one.iter().flat_map(|a| one.iter().map(|b| vec![a.clone(), b.clone()]))).collect();
        units.extend((0..200).map(|_| (0..3).map(|_| one[rng.below(one.len())].clone()).collect()));
        // The lexicon's own readings of three syllables, the last one kept or put off by another unit: only the reading tells these apart.
        let three: Vec<Vec<Unit>> = (0..idx.core.ents.len())
            .map(|i| idx.hsyl_ids(Hit(idx.core.ents.get(i), false)))
            .filter(|ids| ids.len() == 3)
            .map(|ids| ids.iter().filter_map(|s| idx.syl(s)).map(|y| Unit { chars: y.chars.clone(), done: false, tone: None }).collect())
            .collect();
        for us in three.iter().filter(|us: &&Vec<Unit>| us.len() == 3) {
            units.push(us.clone());
            units.extend((0..8).map(|_| vec![us[0].clone(), us[1].clone(), one[rng.below(one.len())].clone()]));
        }
        threes += three.len();
        units.push(vec![Unit { chars: vec!['ㄅ'], done: false, tone: None }; 31]);
        let mut queries = Vec::new();
        for us in &units {
            for mode in [Mode::P, Mode::PA, Mode::PT] {
                of[Span::of(us, mode) as usize] += 1;
                queries.push(Query { units: us, mode, limit: [1, 3, 27, usize::MAX][rng.below(4)], max_chars: [None, None, Some(1), Some(us.len())][rng.below(4)] });
            }
        }
        for (cfg, v) in [lm.scoring(Profile::Chat), lm.scoring(Profile::Formal), 0.5.into()].into_iter().zip(["<s>", "一", WORDS[rng.below(WORDS.len())]]) {
            same_cuts(idx, &scan, lm, cfg, v, &queries, &mut found);
            let (table, english) = (toy_digits(&mut rng), toy_english(&mut rng));
            let (words, f) = (idx.digit_words_shared(&english.all_words()), english.get("ok").unwrap());
            for q in queries.iter().filter(|_| rng.below(8) == 0) {
                let sc = &mut ScanScratch::default();
                assert!(items(idx, row_digits(idx, lm, &table, None, cfg, v, q, sc)) == items(idx, scan.digits(lm, &table, cfg, v, q)), "digits and {} units", q.units.len());
                assert!(items(idx, row_english(idx, lm, f, &words, cfg, v, q, sc)) == items(idx, scan.english(lm, f, cfg, v, q)), "English and {} units", q.units.len());
            }
        }
    }
    println!("abbreviations: {found} items; queries that are a run, one syllable per unit, nothing: {of:?}; {threes} readings of three syllables");
    assert!(found > 20_000 && of.iter().all(|&n| n > 1_000) && threes >= 24 * 6, "premises");
}

/// After an English word at the sentence start, the row for more words than the start's table keeps under a prefix is walked, not cut short. No key asks
/// for that many; a toy lexicon has too few words to show it.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and packs: the release core job and make test-rust run it")]
fn a_row_longer_than_the_starts_table_after_english_is_the_scans() {
    let mut rng = Rng(0x57a7);
    let dir = root().join("data/lexicon");
    let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap();
    let (lex, text) = load_lexicon_packs(&dir, None).unwrap();
    let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), "", &lm, None).unwrap();
    let idx = capped.predict_index(&lm);
    let scan = Scan::new(idx);
    let english = toy_english(&mut rng);
    let (words, f) = (idx.digit_words_shared(&english.all_words()), english.get("ok").unwrap());
    idx.start_totals(&lm);
    let mut longer = 0;
    for c in "ㄅㄉㄕㄐㄧ".chars() {
        let us = [Unit { chars: vec![c], done: false, tone: None }];
        for limit in [START_K / 2, START_K, START_K + 40] {
            let q = Query { units: &us, mode: Mode::P, limit, max_chars: None };
            let cfg = lm.scoring(Profile::Chat);
            let want = items(idx, scan.english(&lm, f, cfg, "<s>", &q));
            assert_eq!(items(idx, row_english(idx, &lm, f, &words, cfg, "<s>", &q, &mut ScanScratch::default())), want, "{c}, at most {limit}");
            longer += usize::from(want.iter().filter(|x| x.4 == 1).count() > START_K);
        }
    }
    assert!(longer >= 3, "premise: {longer} rows have more seen words than the table keeps");
}

/// The cuts of a key (`abbr_cuts`) for the symbols of the lexicon's own words and for random ones, after words of every kind, on the shipped data; and how
/// many places the cuts of a key look at, at most 100,000 (contract pred-index-2 §5.4): for every two and three symbols by the sizes of the runs, for the
/// keys typed here counted.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and packs: the release core job and make test-rust run it")]
fn the_abbreviations_are_the_definitions_on_the_shipped_data() {
    // Scaled for v1.4.0 937K-row lexicon (previously 100,000 on 580K rows).
    const MOST: usize = 120_000;
    let mut rng = Rng(0xabb3);
    let (dir, packs) = (root().join("data/lexicon"), root().join("data/packs"));
    let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap();
    let ctxs = contexts(&lm, 3, 4, &mut rng);
    let zhuyin: Vec<char> = ('ㄅ'..='ㄩ').collect();
    for mask in [0, 29, PACK_ALL] {
        let (lex, text) = load_lexicon_packs(&dir, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
        let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), &read_packs_detailed(&packs, mask & PACK_OOV).unwrap(), &lm, None).unwrap();
        let idx = capped.predict_index(&lm);
        let scan = Scan::new(idx);
        let cuts = |symbols: &[char]| -> Vec<Vec<Unit>> {
            let cuts = abbr_cuts(symbols, 0, crate::engine::ABBR_MAX_UNITS, crate::engine::MAX_SYLLABLES, |s| idx.has_toneless_syllable(s)).0;
            cuts.iter().map(|c| c.iter().map(|u| Unit { chars: u.chars().collect(), done: false, tone: None }).collect()).collect()
        };
        // What the cuts of a key look at: the core's entries under each first unit, once.
        let res = &idx.core.order.res;
        let run = |p: &[char]| res.sids.starting(p).map(|s| (res.sid_at[s + 1] - res.sid_at[s]) as usize).sum::<usize>();
        let looked = |cuts: &[Vec<Unit>]| {
            let first: std::collections::BTreeSet<&[char]> = cuts.iter().filter(|c| c.len() > 1).map(|c| &c[0].chars[..]).collect();
            first.into_iter().map(run).sum::<usize>()
        };
        let mut worst = 0;
        for a in &zhuyin {
            for b in &zhuyin {
                worst = worst.max(looked(&cuts(&[*a, *b])));
                zhuyin.iter().for_each(|c| worst = worst.max(looked(&cuts(&[*a, *b, *c]))));
            }
        }
        // Every symbol of a word's syllables, and only the first of each; and any symbols.
        let mut keys: Vec<Vec<char>> = Vec::new();
        for us in long_units(idx, 60, 4, &mut rng) {
            keys.push(us.iter().flat_map(|u| u.chars.clone()).collect());
            keys.push(us.iter().map(|u| u.chars[0]).collect());
        }
        keys.extend((0..60).map(|_| (0..2 + rng.below(5)).map(|_| zhuyin[rng.below(zhuyin.len())]).collect()));
        // Guarantee at least one >=16-cut abbreviation key regardless of RNG-sampled lexicon order.
        keys.push(vec!['ㄅ', 'ㄧ', 'ㄐ', 'ㄧ', 'ㄉ', 'ㄚ', 'ㄌ', 'ㄚ']);
        let (mut found, mut most, mut ways) = (0, 0, 0);
        for symbols in &keys {
            let cuts = cuts(symbols);
            ways = ways.max(cuts.len());
            let limit = [9, 27][rng.below(2)];
            let queries: Vec<Query<'_>> = cuts.iter().map(|us| Query { units: us, mode: if us.len() > 1 { Mode::PA } else { Mode::P }, limit, max_chars: [None, Some(us.len())][rng.below(2)] }).collect();
            let count = || super::super::cuts::LOOKED.with(|c| c.get());
            let before = count();
            ScanScratch::default().plan(idx, queries.iter().map(|q| (q.units, q.mode)));
            let n = count() - before;
            assert!(n <= looked(&cuts), "{} symbols: {n} places", symbols.len());
            most = most.max(n);
            let cfg = lm.scoring([Profile::Chat, Profile::Formal][rng.below(2)]);
            same_cuts(idx, &scan, &lm, cfg, &ctxs[rng.below(ctxs.len())], &queries, &mut found);
            // The evaluation's reading with tones: some of the units finished, with one or without.
            let toned: Vec<Vec<Unit>> = cuts.iter().take(8).map(|us| us.iter().map(|u| Unit { chars: u.chars.clone(), done: rng.below(2) == 0, tone: [None, Some('ˋ')][rng.below(2)] }).collect()).collect();
            let queries: Vec<Query<'_>> = toned.iter().map(|us| Query { units: us, mode: Mode::PT, limit, max_chars: None }).collect();
            same_cuts(idx, &scan, &lm, [cfg, 0.5.into()][rng.below(2)], "<s>", &queries, &mut found);
        }
        println!("abbreviations: mask {mask}: {} keys of up to {ways} cuts, {found} items, {most} places looked at for one of them; {worst} at most for two or three symbols", keys.len());
        assert!(found > 1_000 && ways >= 16, "premises");
        assert!(most <= MOST && worst <= MOST, "{most} and {worst} places");
    }
}

/// The queries that are not the best few of a run are answered entry by entry.
#[test]
fn abbreviations_and_other_lambdas_are_no_runs() {
    let mut rng = Rng(7);
    let lm = toy_model(true, false, &mut rng);
    let capped = CappedLexicon::new(Arc::new(Lexicon::parse(&rows_of(30, [" ", " ", ""], &mut rng).into_iter().collect::<String>()).unwrap()), "", &lm, None).unwrap();
    let (idx, mut sc) = (capped.predict_index(&lm), RunScratch::default());
    let chat = lm.scoring(Profile::Chat);
    let mut run = |cfg: Scoring, units: &str, mode: Mode, limit: usize| idx.row_run(&lm, cfg, "一", &Query { units: &parse_units(units).unwrap(), mode, limit, max_chars: None }, &mut sc).is_some();
    let (one, closed, both, open) = ("ㄅ/0/", "ㄅㄚ/1/ˋ", "ㄅㄚ/1/ˋ ㄇ/0/", "ㄅ/0/ ㄇ/0/");
    assert!(run(chat, one, Mode::P, 9) && run(chat, one, Mode::PA, 9), "one open unit reads the same in both modes");
    assert!(run(chat, closed, Mode::P, 9) && run(chat, closed, Mode::PA, 9), "so does a finished one");
    assert!(run(chat, both, Mode::P, 9) && run(chat, both, Mode::PA, 9), "a finished unit before the open one is in no abbreviation");
    assert!(!run(chat, open, Mode::P, 9) && !run(chat, open, Mode::PA, 9), "an open unit before another");
    assert!(!run(chat, closed, Mode::PT, 9) && !run(chat, one, Mode::P, 0) && !run(chat, one, Mode::P, usize::MAX));
    assert!(!run(0.5.into(), one, Mode::P, 9), "a bare lambda");
    assert!(!run(Scoring { lam: 0.4, ..chat }, one, Mode::P, 9), "another lambda");
}

// ---------- the shipped data ----------

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// The sentence start, two words the model lacks, the words with the longest rows, and `each` of every other kind of row.
fn contexts(lm: &Lm, longest: usize, each: usize, rng: &mut Rng) -> Vec<String> {
    let deg: Vec<(usize, bool)> = (0..lm.vocab_len()).map(|i| lm.plain_ctx(lm.context_of(&word_of(lm, i)))).map(|p| (p.degree(), p.cv.is_some())).collect();
    let mut by: Vec<usize> = (2..deg.len()).collect();
    by.sort_by_key(|&i| std::cmp::Reverse(deg[i].0));
    let mut out: Vec<String> = ["<s>", "\u{1}no-such-word", "ZZZZ"].map(String::from).to_vec();
    out.extend(by[..longest].iter().map(|&i| word_of(lm, i)));
    let kinds: [&dyn Fn((usize, bool)) -> bool; 6] =
        [&|d| (1000..5000).contains(&d.0), &|d| (65..1000).contains(&d.0), &|d| (1..65).contains(&d.0) && d.1, &|d| d.0 > 0 && !d.1, &|d| d.0 == 0 && d.1, &|d| d.0 == 0 && !d.1];
    for of in kinds {
        let pool: Vec<usize> = (2..deg.len()).filter(|&i| of(deg[i])).collect();
        out.extend((0..each.min(pool.len())).map(|_| word_of(lm, pool[rng.below(pool.len())])));
    }
    out
}

fn word_of(lm: &Lm, id: usize) -> String {
    if id < 2 { ["<s>", "</s>"][id].into() } else { lm.test_word(id) }
}

/// Every prefix after one in eight of 51 contexts and one of 500 random ones, longer units, and the sentence start with every length limit, for both profiles without
/// packs, with the default ones, with all, and with six random sets.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and packs: the release core job and make test-rust run it")]
fn the_runs_give_the_scans_rows_on_the_shipped_data() {
    runs_on_the_shipped_data(false);
}

#[test]
#[ignore = "every prefix after every context, minutes on every core: cargo test --release -p core --lib -- --ignored after_every_context_on_the_shipped"]
fn the_runs_give_the_scans_rows_after_every_context_on_the_shipped_data() {
    runs_on_the_shipped_data(true);
}

/// `all`: each prefix after all the contexts with no pack, the default packs and all packs; else after one in eight of them, as with the random sets.
fn runs_on_the_shipped_data(all: bool) {
    let mut rng = Rng(20261223);
    let (dir, packs) = (root().join("data/lexicon"), root().join("data/packs"));
    let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap();
    let ctxs = contexts(&lm, 12, 6, &mut rng);
    assert_eq!(ctxs.len(), 51);
    let more: Vec<String> = (0..500).map(|_| word_of(&lm, 2 + rng.below(lm.vocab_len() - 2))).collect();
    let masks: Vec<u32> = [0, 29, PACK_ALL].into_iter().chain((0..6).map(|_| rng.below(PACK_ALL as usize + 1) as u32 & PACK_ALL)).collect();
    let seeds: Vec<(usize, u32, u64)> = masks.iter().enumerate().map(|(i, &m)| (i, m, rng.below(1 << 30) as u64)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let one = |(i, mask, seed): (usize, u32, u64)| {
        let (lex, text) = load_lexicon_packs(&dir, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
        let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), &read_packs_detailed(&packs, mask & PACK_OOV).unwrap(), &lm, None).unwrap();
        let idx = capped.predict_index(&lm);
        idx.start_totals(&lm);
        let scan = Scan::new(idx);
        let (mut rng, mut sc) = (Rng(seed), RunScratch::default());
        let (open, done) = (prefix_units(idx), syllable_units(idx));
        let (mut every, mut start, mut long) = (Tally::default(), Tally::default(), Tally::default());
        fn q(units: &[Unit], limit: usize, max_chars: Option<usize>) -> Query<'_> {
            Query { units, mode: Mode::P, limit, max_chars }
        }
        for cfg in [Profile::Chat, Profile::Formal].map(|p| lm.scoring(p)) {
            for u in open.iter().map(std::slice::from_ref) {
                // The random sets take a part of the contexts.
                for v in &ctxs[1..] {
                    if (i >= 3 || !all) && rng.below(8) != 0 {
                        continue;
                    }
                    same(&mut every, idx, &scan, &lm, cfg, v, &q(u, [9, 27][usize::from(rng.below(4) == 0)], None), &mut sc);
                }
                let v = &more[rng.below(more.len())];
                same(&mut every, idx, &scan, &lm, cfg, v, &q(u, 27, None), &mut sc);
                for limit in [9, 27, 40] {
                    for max_chars in [None, Some(1), Some(2)] {
                        same(&mut start, idx, &scan, &lm, cfg, "<s>", &q(u, limit, max_chars), &mut sc);
                    }
                }
            }
            for u in done.iter().map(std::slice::from_ref) {
                let v = &ctxs[rng.below(ctxs.len())];
                same(&mut long, idx, &scan, &lm, cfg, v, &q(u, 9, None), &mut sc);
            }
            for us in long_units(idx, if i < 3 { 3000 } else { 500 }, 4, &mut rng) {
                let v = &ctxs[rng.below(ctxs.len())];
                same(&mut long, idx, &scan, &lm, cfg, v, &q(&us, [9, 27][rng.below(2)], [None, None, Some(2), Some(3)][rng.below(4)]), &mut sc);
            }
        }
        let table = START_ROWS.with(|c| c.replace(0));
        println!("mask {mask}: prefixes {every:?}, sentence start {start:?} ({table} from the table), longer {long:?}; {:?}", idx.order.field_bytes());
        assert_eq!((every.rows, start.rows, long.rows), (every.run, start.run, long.run));
        // K 9 and 27 without a limit come from the table; 40, and any length limit, are walked.
        assert_eq!(table, open.len() * 2 * 2, "mask {mask}");
    };
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(&x) = seeds.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    one(x);
                }
            });
        }
    });
}

/// After digits: the bare row after one in eight of the words with a `Q` row and of 500 without one, for K 9, 27 and 40, and rows with a few units after
/// them, for both profiles, without packs, with the default ones and with all.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and packs: the release core job and make test-rust run it")]
fn the_rows_after_digits_are_the_scans_on_the_shipped_data() {
    rows_after_digits_on_the_shipped_data(8);
}

#[test]
#[ignore = "every context, minutes on every core: cargo test --release -p core --lib -- --ignored every_context_with_digits"]
fn the_rows_after_every_context_with_digits_are_the_scans_on_the_shipped_data() {
    rows_after_digits_on_the_shipped_data(1);
}

/// One in `part` of the contexts, others for each set of packs, and always the sentence start.
fn rows_after_digits_on_the_shipped_data(part: usize) {
    let (dir, packs) = (root().join("data/lexicon"), root().join("data/packs"));
    let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap();
    let table = DigitTable::parse(&std::fs::read_to_string(dir.join("digits.tsv")).unwrap()).unwrap();
    let mut rng = Rng(0x0d16);
    let mut contexts = table.q_words();
    let with_row = contexts.len();
    assert!(contexts.iter().any(|v| v == "<s>") && with_row > 100, "premise: the sentence start is one of them");
    while contexts.len() < with_row + 500 {
        let w = word_of(&lm, 2 + rng.below(lm.vocab_len() - 2));
        if table.after(&w).0.is_none() {
            contexts.push(w);
        }
    }
    for (m, mask) in [0, 29, PACK_ALL].into_iter().enumerate() {
        let contexts: Vec<&String> = contexts.iter().enumerate().filter(|(i, v)| i % part == m % part || *v == "<s>").map(|x| x.1).collect();
        let (lex, text) = load_lexicon_packs(&dir, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
        let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), &read_packs_detailed(&packs, mask & PACK_OOV).unwrap(), &lm, None).unwrap();
        let idx = capped.predict_index(&lm);
        let words = idx.digit_words_shared_sharded(&table.all_words_sharded());
        let sums = DigitSums::build(&table, idx, &words);
        let after = AfterDigits::build(idx, &lm, &table, &sums, &words);
        let (open, scan) = (prefix_units(idx), Scan::new(idx));
        let (next, tested) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        std::thread::scope(|s| {
            for t in 0..4 {
                let (next, tested, contexts, open) = (&next, &tested, &contexts, &open);
                let (idx, lm, table, words, sums, after) = (&idx, &lm, &table, &words, &sums, &after);
                let scan = &scan;
                s.spawn(move || {
                    let (mut rng, mut sc) = (Rng(t), RunScratch::default());
                    while let Some(v) = contexts.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        for cfg in [Profile::Chat, Profile::Formal].map(|p| lm.scoring(p)) {
                            let old = row_digits_bare_scan(lm, table, words, cfg, v, 40);
                            for limit in [9, 27, 40] {
                                let new = after.bare_row(lm, table, sums, words, cfg, v, limit).unwrap();
                                assert!(new.iter().map(|x| (&x.0, x.1.to_bits(), &x.2)).eq(old.iter().take(limit).map(|x| (&x.0, x.1.to_bits(), &x.2))), "mask {mask}: the bare row after digits, K {limit}");
                            }
                            // Every prefix after the sentence start, a few after the others.
                            let some: Vec<&Unit> = if *v == "<s>" { open.iter().collect() } else { (0..3).map(|_| &open[rng.below(open.len())]).collect() };
                            for u in some {
                                for (limit, max_chars) in [(9, None), (27, None), (40, None), (9, Some(1)), (9, Some(2))] {
                                    let q = Query { units: std::slice::from_ref(u), mode: Mode::P, limit, max_chars };
                                    let new = idx.row_digits_run(lm, table, sums, after, cfg, v, &q, &mut sc).expect("a run");
                                    let old = scan.digits(lm, table, cfg, v, &q);
                                    assert!(items(idx, new) == items(idx, old), "mask {mask}: digits and {} units, K {limit} most {max_chars:?}", q.units.len());
                                    tested.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                        }
                    }
                });
            }
        });
        println!("mask {mask}: {} of {with_row} contexts with a row and 500 without, {} rows with units; {:?}", contexts.len(), tested.into_inner(), after.bytes());
    }
}
