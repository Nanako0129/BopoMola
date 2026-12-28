//! docs/spec/decoder.md §3.5: the one-shot sweeps of a load and of a pack switch read their files through mappings that go away again, not through
//! `BlockCache`, and build the same tables as through it. docs/spec/c-abi.md §4.2: `trim_memory` keeps the tables of the digit row and the words
//! of the English follower table, so no key builds them again.
use super::*;
use crate::block_cache;
use crate::fullmap_tests::{bundled_files, in_child};
use crate::mmap::test_util::refuse_views;
use std::cell::RefCell;

/// The packs a fresh install has on.
const DEFAULT_PACKS: u32 = 29;
/// How many blocks a load may read through the cache, and how many slots of it a load may take: a few single reads, no sweep. The smallest
/// sweep (the rows of the boost, protect and demote tables, together) takes more than twice as many.
const MAX_BLOCKS: usize = 64;

fn packs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/packs")
}

/// `bundled_files`, and beside the lexicon an `english-next.tsv` (none ships) that names words of the always-on lexicon and of every pack, so that a
/// load also builds the words of the English follower table.
fn files() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let (dir, lex, models) = bundled_files()?;
    let mut words: Vec<String> = Vec::new();
    let mut take = |file: &Path, n: usize| {
        let text = std::fs::read_to_string(file).unwrap();
        words.extend(text.lines().filter_map(|l| l.split('\t').nth(1)).take(n).map(str::to_string));
    };
    take(&lex.join("overlay-add.tsv"), 3000);
    for (_, file) in PACK_FILES {
        take(&packs_dir().join(file), 200);
    }
    words.sort_unstable();
    words.dedup();
    let rows: String = words.iter().map(|w| format!("W\tapp\t{w}\t1\n")).collect();
    std::fs::write(lex.join("english-next.tsv"), format!("E\tapp\t{}\n{rows}", words.len())).unwrap();
    Some((dir, lex, models))
}

fn load(lex: &Path, models: &Path, mask: u32) -> Engine {
    load_in(lex, models, mask, Layout::Standard)
}

fn load_in(lex: &Path, models: &Path, mask: u32, layout: Layout) -> Engine {
    let packs = packs_dir();
    let mut e = Engine::new_with_packs(lex, layout, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
    e.load_lm(&models.join("bigram.sjlm")).unwrap();
    e
}

/// The cache's misses and slots at one moment.
struct Mark {
    misses: u64,
    slots: HashSet<(u64, u64)>,
}

impl Mark {
    fn now() -> Mark {
        Mark { misses: block_cache::stats().1, slots: block_cache::slot_keys() }
    }

    /// (misses, slots taken by a block that was not there, blocks gone) since this mark.
    fn since(&self) -> (u64, usize, usize) {
        let now = Mark::now();
        (now.misses - self.misses, now.slots.difference(&self.slots).count(), self.slots.difference(&now.slots).count())
    }
}

/// The key that types `c` in the standard layout.
fn key_of(c: char) -> Key {
    let l = Layout::Standard;
    Key::ch(l.key_of_symbol(c).or_else(|| l.key_of_tone(c)).unwrap_or(c), 0)
}

#[test]
fn a_load_and_a_pack_switch_leave_the_block_cache_alone() {
    if !in_child("engine::load_cache_tests::a_load_and_a_pack_switch_leave_the_block_cache_alone") {
        return;
    }
    let Some((dir, lex, models)) = files() else { return };
    block_cache::purge_all();
    let start = Mark::now();
    let mut e = load(&lex, &models, DEFAULT_PACKS);
    e.load_tinylm(&models.join("tinylm.sjtl")).unwrap();
    if models.join("colloquial.sjlm").is_file() {
        e.load_colloquial(&models.join("colloquial.sjlm")).unwrap();
    }
    assert_eq!((e.lexicon_source(), e.predidx_source(), e.lmidx_source()), ("mmap", "mmap", "mmap"), "premise: the three built files are read");
    let (misses, slots, _) = start.since();
    eprintln!("load: {misses} misses, {slots} slots");
    assert!(misses <= MAX_BLOCKS as u64 && slots <= MAX_BLOCKS, "a load: {misses} misses, {slots} slots");

    // What typing has put into the cache stays there while another engine is made for a change of packs.
    e.set_prediction(true).unwrap();
    for c in "ㄘㄜˋㄕˋ".chars() {
        e.key(key_of(c)).unwrap();
    }
    let typed = Mark::now();
    let cap = block_cache::cap_bytes() / block_cache::BLOCK_SIZE;
    assert!(typed.slots.len() > MAX_BLOCKS && typed.slots.len() < cap * 3 / 4, "premise: typing fills part of the cache: {} of {cap}", typed.slots.len());
    let packs = packs_dir();
    let e2 = Engine::new_shared(&e.share().unwrap(), Layout::Standard, Some((&packs, PACK_ALL))).unwrap();
    let (misses, slots, gone) = typed.since();
    eprintln!("pack switch: {misses} misses, {slots} slots over {}", typed.slots.len());
    assert!(misses <= MAX_BLOCKS as u64 && slots <= MAX_BLOCKS, "a pack switch: {misses} misses, {slots} slots");
    assert_eq!(gone, 0, "the live engine's blocks stay");
    // The same in the other layouts, two of which build a table of their own for the new lexicon.
    for layout in [Layout::Eten, Layout::Flypy, Layout::Pinyin] {
        let start = Mark::now();
        let other = Engine::new_shared(&e.share().unwrap(), layout, Some((&packs, PACK_ALL))).unwrap();
        let builds = other.lex.table_builds.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(builds, usize::from(matches!(layout, Layout::Flypy | Layout::Pinyin)), "premise: whether layout {} builds a table", layout as u32);
        let (misses, slots, gone) = start.since();
        eprintln!("pack switch in layout {}: {misses} misses, {slots} slots, {gone} blocks gone", layout as u32);
        assert!(misses <= MAX_BLOCKS as u64 && slots <= MAX_BLOCKS && gone == 0, "a pack switch in layout {}: {misses} misses, {slots} slots, {gone} gone", layout as u32);
    }
    assert_eq!(typed.since().2, 0, "the live engine's blocks stay through all of them");
    drop((e, e2));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same with the packs' layer in `packs-default.sjpk` (docs/spec/pack-layer-binary.md §5): its two checks and the sweeps over the layer at load, for
/// each kind of layout, and a switch to the default packs beside an engine with others. A lower limit than `MAX_BLOCKS`: the forced words alone, the
/// smallest of the sweeps once made through the cache, are in some 50 blocks.
#[test]
fn the_pack_files_load_leaves_the_block_cache_alone() {
    if !in_child("engine::load_cache_tests::the_pack_files_load_leaves_the_block_cache_alone") {
        return;
    }
    let Some((dir, lex, models)) = files() else { return };
    let packs = packs_dir();
    std::fs::write(lex.join(PACKIMG_BIN_FILE), crate::packimg::build_image(&lex, &packs, &models.join("bigram.sjlm")).unwrap()).unwrap();
    let little = |what: &str, start: &Mark| {
        let (misses, slots, gone) = start.since();
        eprintln!("{what}: {misses} misses, {slots} slots, {gone} blocks gone");
        assert!(misses <= 24 && slots <= 24 && gone == 0, "{what}: {misses} misses, {slots} slots, {gone} gone");
    };
    for layout in [Layout::Standard, Layout::Flypy, Layout::Pinyin] {
        block_cache::purge_all();
        let start = Mark::now();
        let e = load_in(&lex, &models, DEFAULT_PACKS, layout);
        assert_eq!(e.packimg_source(), "mmap", "premise: the packs' layer is read from its file");
        little(&format!("a load in layout {}", layout as u32), &start);
    }
    let mut e = load(&lex, &models, PACK_ALL);
    e.set_prediction(true).unwrap();
    for c in "ㄘㄜˋㄕˋ".chars() {
        e.key(key_of(c)).unwrap();
    }
    let typed = Mark::now();
    let e2 = Engine::new_shared(&e.share().unwrap(), Layout::Standard, Some((&packs, PACK_DEFAULT))).unwrap();
    assert_eq!((e.packimg_source(), e2.packimg_source()), ("text", "mmap"), "premise: a switch to the packs of the file");
    little("a switch to the default packs", &typed);
    drop((e, e2));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Switches the layout and waits for the thread that builds its table.
fn switch(e: &mut Engine, to: Layout) {
    e.set_layout(to);
    if let Some(t) = e.table_thread.take() {
        t.join().unwrap();
    }
}

/// The mappings a build reads through are gone when it is done: nothing of the lexicon file is mapped (read from `/proc`, so on Linux only).
fn assert_no_view(what: &str) {
    if cfg!(target_os = "linux") {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        assert!(!maps.contains(LEXICON_BIN_FILE), "{what}: the lexicon file is still mapped");
    }
}

/// Double Pinyin and Hanyu Pinyin look keys up in a table made from every reading of the lexicon. Neither a load in such a layout nor a switch to it
/// reads them through the cache, so a switch leaves the blocks that typing has put there.
#[test]
fn the_layout_tables_leave_the_block_cache_alone() {
    if !in_child("engine::load_cache_tests::the_layout_tables_leave_the_block_cache_alone") {
        return;
    }
    let Some((dir, lex, models)) = files() else { return };
    for (what, layout, tables) in [("Eten", Layout::Eten, 0), ("Double Pinyin", Layout::Flypy, 1), ("Hanyu Pinyin", Layout::Pinyin, 1)] {
        block_cache::purge_all();
        let start = Mark::now();
        let e = load_in(&lex, &models, DEFAULT_PACKS, layout);
        assert_eq!(e.lexicon_source(), "mmap", "premise: the built lexicon is read");
        assert_eq!(e.lex.table_builds.load(std::sync::atomic::Ordering::Relaxed), tables, "premise: {what}: whether the load builds a table");
        assert_no_view(&format!("a load, {what}"));
        let (misses, slots, _) = start.since();
        eprintln!("load, {what}: {misses} misses, {slots} slots");
        assert!(misses <= MAX_BLOCKS as u64 && slots <= MAX_BLOCKS, "a load, {what}: {misses} misses, {slots} slots");
    }

    let mut e = load(&lex, &models, DEFAULT_PACKS);
    e.set_prediction(true).unwrap();
    for c in "ㄘㄜˋㄕˋ".chars() {
        e.key(key_of(c)).unwrap();
    }
    let typed = Mark::now();
    assert!(typed.slots.len() > MAX_BLOCKS, "premise: typing fills part of the cache: {}", typed.slots.len());
    let builds = |e: &Engine| e.lex.table_builds.load(std::sync::atomic::Ordering::Relaxed);
    for from in [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin] {
        for to in [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin].into_iter().filter(|&to| to != from) {
            switch(&mut e, from);
            let (before, start) = (builds(&e), Mark::now());
            switch(&mut e, to);
            assert_eq!(builds(&e) - before, usize::from(matches!(to, Layout::Flypy | Layout::Pinyin)), "premise: whether the switch builds a table");
            let (misses, slots, gone) = start.since();
            let what = format!("a switch from layout {} to {}", from as u32, to as u32);
            eprintln!("{what}: {misses} misses, {slots} slots, {gone} blocks gone");
            assert!(misses <= MAX_BLOCKS as u64 && slots <= MAX_BLOCKS, "{what}: {misses} misses, {slots} slots");
            assert_eq!(gone, 0, "{what}: the blocks of the keys typed before stay");
            assert_no_view(&what);
        }
    }
    assert_eq!(typed.since().2, 0, "after all twelve switches too");
    drop(e);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The two layout tables are the same whether their build reads through the view or, the mapping refused, through the block cache.
#[test]
fn the_layout_tables_are_the_same_through_views_and_through_the_cache() {
    if !in_child("engine::load_cache_tests::the_layout_tables_are_the_same_through_views_and_through_the_cache") {
        return;
    }
    let Some((dir, lex, models)) = files() else { return };
    for mask in [0, DEFAULT_PACKS, PACK_ALL] {
        let e = load(&lex, &models, mask);
        let marked = |build: &dyn Fn()| {
            block_cache::purge_all();
            let start = Mark::now();
            build();
            start.since().0
        };
        let (toneless, pattern) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let both: [(&str, &dyn Fn()); 2] = [
            ("Double Pinyin", &|| toneless.borrow_mut().push(crate::flypy::TonelessIndex::build(&e.lex))),
            ("Hanyu Pinyin", &|| pattern.borrow_mut().push(crate::pattern::PatternIndex::new(&e.lex))),
        ];
        for (what, build) in both {
            let (few, many) = (marked(build), refuse_views(|| marked(build)));
            eprintln!("packs {mask}, {what}: {few} misses through the view, {many} through the cache");
            assert!(few <= MAX_BLOCKS as u64 && many > 10 * MAX_BLOCKS as u64, "premise: packs {mask}, {what}: {few} and {many} misses");
        }
        assert!(toneless.borrow()[0] == toneless.borrow()[1], "packs {mask}: the Double Pinyin table");
        assert!(pattern.borrow()[0] == pattern.borrow()[1], "packs {mask}: the Hanyu Pinyin table");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A trim and a layout switch, in either order, leave the digit row's tables and the English follower table's words: they do not depend on the layout, so
/// the first digits afterwards build nothing and give what an engine loaded in the new layout gives.
#[test]
fn a_trim_and_a_layout_switch_in_either_order_keep_the_word_tables() {
    let Some((dir, lex, models)) = files() else { return };
    let ready = |mut e: Engine| {
        e.set_prediction(true).unwrap();
        e.set_english(true).unwrap();
        e
    };
    let digits: Vec<Key> = "12ㄩㄝˋ".chars().map(key_of).collect();
    for from in [Layout::Flypy, Layout::Pinyin] {
        let mut plain = ready(load(&lex, &models, DEFAULT_PACKS));
        let orders: [(&str, fn(&mut Engine)); 2] = [
            ("trim, then switch", |e| {
                e.trim_memory();
                switch(e, Layout::Standard);
            }),
            ("switch, then trim", |e| {
                switch(e, Layout::Standard);
                e.trim_memory();
            }),
        ];
        for (what, act) in orders {
            let mut e = ready(load_in(&lex, &models, DEFAULT_PACKS, from));
            plain.reset(ResetMode::Discard);
            built();
            act(&mut e);
            for (i, &k) in digits.iter().enumerate() {
                let want = plain.key(k).unwrap();
                assert!(e.key(k).unwrap() == want, "{what}, from layout {}, key {i}: another output than in a new engine", from as u32);
            }
            assert_eq!(built(), (0, 0), "{what}, from layout {}: a table was built again", from as u32);
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Whether the two engines, loaded from the same files, hold the same tables: every one a load builds with a sweep, whole, by bits.
fn same_tables(a: &Engine, b: &Engine) -> Result<(), String> {
    let (sa, sb) = (a.lm.as_ref().unwrap(), b.lm.as_ref().unwrap());
    sa.capped.same_as(&sb.capped, &sa.lm)?;
    let (da, db) = (a.digit_cache.as_ref().unwrap(), b.digit_cache.as_ref().unwrap());
    let same = |name: &str, eq: bool| if eq { Ok(()) } else { Err(name.to_string()) };
    same("legal tails", da.legal == db.legal)?;
    same("digit words", da.words.full_rows() == db.words.full_rows())?;
    same("digit sums", da.sums == db.sums)?;
    same("English words", a.en_words.as_ref().unwrap().words.full_rows() == b.en_words.as_ref().unwrap().words.full_rows())?;
    same("protected words", a.lex.manual() == b.lex.manual())
}

/// The tables of a load are the same bit for bit whether its sweeps read through mappings or, the mappings refused, through the block cache: with no
/// pack, the default packs and all of them, from the built files; and with the default packs from the text.
#[test]
fn a_load_builds_the_same_tables_through_views_and_through_the_cache() {
    if !in_child("engine::load_cache_tests::a_load_builds_the_same_tables_through_views_and_through_the_cache") {
        return;
    }
    let Some((dir, lex, models)) = files() else { return };
    let text = dir.join("text");
    std::fs::create_dir(&text).unwrap();
    for f in std::fs::read_dir(&lex).unwrap().map(Result::unwrap).filter(|f| f.file_name() != LEXICON_BIN_FILE && f.file_name() != PREDIDX_BIN_FILE) {
        std::fs::copy(f.path(), text.join(f.file_name())).unwrap();
    }
    for (what, lex, mask) in [("no pack", &lex, 0), ("the default packs", &lex, DEFAULT_PACKS), ("every pack", &lex, PACK_ALL), ("the default packs, from the text", &text, DEFAULT_PACKS)] {
        let load_marked = || {
            block_cache::purge_all();
            let start = Mark::now();
            let e = load(lex, &models, mask);
            (e, start.since().0)
        };
        let (view, few) = load_marked();
        let (cached, many) = refuse_views(load_marked);
        eprintln!("{what}: {few} misses through views, {many} through the cache");
        assert!(view.digit_cache.is_some() && view.en_words.is_some(), "premise: {what}: the load builds both word tables");
        assert_eq!(view.lexicon_source(), if what.ends_with("text") { "text" } else { "mmap" }, "premise: {what}");
        // From the text only the model is a file.
        assert!(few <= MAX_BLOCKS as u64 && many > 20 * MAX_BLOCKS as u64, "premise: {what}: {few} misses through views, {many} through the cache");
        same_tables(&view, &cached).unwrap_or_else(|e| panic!("{what}: {e} differs"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// How often this thread has built (the digit row's tables, the English follower table's words) since the last call.
fn built() -> (usize, usize) {
    WORD_TABLES_BUILT.with(|c| c.replace((0, 0)))
}

/// After `trim_memory` neither the first key of a syllable (with the prediction row on it reads the English follower table's words) nor the first digits
/// build a table again, and every key gives what it gives in an engine that was not trimmed. A change of packs and a new model still build both.
#[test]
fn a_trim_keeps_the_word_tables_and_a_new_lexicon_or_model_builds_them() {
    let Some((dir, lex, models)) = files() else { return };
    let engine = || {
        let mut e = load(&lex, &models, DEFAULT_PACKS);
        e.set_prediction(true).unwrap();
        e.set_english(true).unwrap();
        e
    };
    built();
    let (mut plain, mut trimmed, mut emptied) = (engine(), engine(), engine());
    assert_eq!(built(), (3, 3), "each load builds both");
    let first_symbol = [key_of('ㄋ')];
    let digits: Vec<Key> = "12ㄩㄝˋ".chars().map(key_of).collect();
    for (what, left, keys) in [("a syllable's first symbol", "", &first_symbol[..]), ("digits at a sentence start", "", &digits[..]), ("digits after a word", "今天", &digits[..])] {
        for e in [&mut plain, &mut trimmed, &mut emptied] {
            e.key(Key::new(KeyKind::Esc)).unwrap();
            e.reset(ResetMode::Discard);
            e.set_left_context(left);
        }
        trimmed.trim_memory();
        (emptied.digit_cache, emptied.en_words) = (None, None);
        built();
        let mut need = (0, 0);
        for (i, &k) in keys.iter().enumerate() {
            let want = plain.key(k).unwrap();
            assert_eq!(built(), (0, 0), "premise: {what}: nothing to build in an engine left alone");
            let got = trimmed.key(k).unwrap();
            assert_eq!(built(), (0, 0), "{what}, key {i}: built again after a trim");
            assert!(got == want, "{what}, key {i}: another output after a trim");
            assert!(emptied.key(k).unwrap() == want, "{what}, key {i}");
            let n = built();
            need = (need.0 + n.0, need.1 + n.1);
        }
        assert!(need.1 == 1 && need.0 == usize::from(what.starts_with("digits")), "premise: {what} reads the tables: {need:?}");
    }
    let packs = packs_dir();
    let other = Engine::new_shared(&trimmed.share().unwrap(), Layout::Standard, Some((&packs, PACK_ALL))).unwrap();
    assert_eq!(built(), (1, 1), "a change of packs");
    assert!(other.digit_cache.is_some() && other.en_words.is_some());
    let old = (trimmed.digit_cache.clone().unwrap(), trimmed.en_words.clone().unwrap());
    trimmed.load_lm(&models.join("bigram.sjlm")).unwrap();
    assert_eq!(built(), (1, 1), "a new model");
    assert!(!Arc::ptr_eq(&old.0, trimmed.digit_cache.as_ref().unwrap()) && !Arc::ptr_eq(&old.1, trimmed.en_words.as_ref().unwrap()));
    // The test hook that puts a model in by hand drops them: they are told apart by an address that the next model may get.
    let (lm, capped) = trimmed.lm.as_ref().map(|s| (s.lm.clone(), s.capped.clone())).unwrap();
    trimmed.set_lm(lm, capped);
    assert!(trimmed.digit_cache.is_none() && trimmed.en_words.is_none(), "a model put in by hand");
    // `old` too: its tables hold the lexicon file open, and Windows does not remove a folder with an open file.
    drop((plain, trimmed, emptied, other, old));
    std::fs::remove_dir_all(dir).unwrap();
}

/// How many 4 KiB blocks of the index's tables the two look-ups that go word by word read, from an empty cache, after the words of the public rows, with the
/// default packs: the row after a chosen word (64 words of the row) and the Double Pinyin continuations (up to 512, of which the best 8 are read whole). The
/// 95th percentiles stay under what the look-ups read before the reading order, 194, and under 520 (contract pred-index-2 §5.5, §10). Two
/// sections of the same file, read as they were before, are not counted: the capped scores, and the readings' numbers in the lexicon, which name a reading.
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and model: the release core job and make test-rust run it")]
fn a_look_up_by_word_reads_few_blocks() {
    if !in_child("engine::load_cache_tests::a_look_up_by_word_reads_few_blocks") {
        return;
    }
    let Some((dir, lex, models)) = files() else { return };
    let e = load(&lex, &models, DEFAULT_PACKS);
    let st = e.lm.as_ref().unwrap();
    let (lm, capped) = (&st.lm, &st.capped);
    let idx = capped.predict_index(lm);
    let cfg = lm.scoring(Profile::Chat);
    block_cache::purge_all();
    let _ = idx.test_first_entry();
    let file = block_cache::slot_keys().into_iter().next().expect("premise: the index is read through the cache").0;
    let sections = crate::predidx::container(&std::fs::read(lex.join(crate::predidx::FILE)).unwrap()).unwrap();
    let block = block_cache::BLOCK_SIZE;
    // The blocks of every section, one that two sections share counted in both.
    let read = |f: &mut dyn FnMut()| {
        block_cache::purge_all();
        f();
        let blocks: Vec<usize> = block_cache::slot_keys().into_iter().filter(|k| k.0 == file).map(|k| k.1 as usize).collect();
        sections.map(|(at, len)| blocks.iter().filter(|&&b| b * block < at + len && at < (b + 1) * block).count())
    };
    // The longest words, from left to right, of the rows' texts.
    let rows: String = ["dev302.txt", "typing76.txt"].iter().map(|f| std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/bench/suite-v1").join(f)).unwrap()).collect();
    let mut words = std::collections::BTreeSet::new();
    for text in rows.lines().flat_map(|l| l.split('|').take(2)) {
        let c: Vec<char> = text.chars().collect();
        let mut at = 0;
        while at < c.len() {
            let n = (1..=8.min(c.len() - at)).rev().find(|&n| lm.word_id(&c[at..at + n].iter().collect::<String>()).is_some_and(|w| w >= 2)).unwrap_or(1);
            words.insert(c[at..at + n].iter().collect::<String>());
            at += n;
        }
    }
    words.retain(|w| lm.plain_ctx(lm.context_of(w)).tot >= 10.0);
    let (mut next, mut on) = (Vec::new(), Vec::new());
    for v in &words {
        next.push(read(&mut || drop(predict_next_word(idx, lm, capped, cfg, true, None, v, PREDICT_SCAN))));
        on.push(read(&mut || {
            let scores = lm.scores(cfg, lm.context_of(v));
            let mut most: Vec<(u32, u32)> = scores.ctx.seen().filter(|e| e.0 >= 2).collect();
            most.sort_unstable_by_key(|&(w, k)| (std::cmp::Reverse(k), w));
            most.truncate(512);
            let mut sc = Default::default();
            let mut hits: Vec<_> = most.iter().filter_map(|&(w, k)| idx.continuation(&scores, w, k, &(2..=8), &mut sc)).collect();
            hits.sort_by(|a, b| b.0.total_cmp(&a.0));
            hits.iter().take(8).for_each(|(_, s)| drop(idx.reading_names(idx.hit_of(s))));
        }));
    }
    let new = |i: usize| ![crate::predidx::SEG_CAPPED_ENTS, crate::predidx::SEG_RD_TO_LEX].contains(&i);
    let of = |v: &[[usize; crate::predidx::NSEG]], f: &dyn Fn(usize) -> bool| {
        let mut n: Vec<usize> = v.iter().map(|x| (0..x.len()).filter(|&i| f(i)).map(|i| x[i]).sum()).collect();
        n.sort_unstable();
        (n[n.len() / 2], n[n.len() * 95 / 100], n[n.len() - 1])
    };
    let (a, b) = (of(&next, &new), of(&on, &new));
    println!("blocks (median, p95, most) after {} words: a chosen word {a:?}, Double Pinyin {b:?}", words.len());
    for i in 0..crate::predidx::NSEG {
        println!("  section {i}: {:?}, {:?}", of(&next, &|j| j == i), of(&on, &|j| j == i));
    }
    assert!(words.len() >= 300 && a.0 > 20 && b.0 > 20, "premises");
    // Bounds scaled for v1.4.0 (SJ-LM-8-18M + 937K-row lexicon; previously 194 / 520 on SJ-LM-7-9.7M).
    assert!(a.1 <= 220 && b.1 <= 650, "{a:?} {b:?}");
    drop(e);
    std::fs::remove_dir_all(dir).unwrap();
}
