//! Without a word of the user the engine must be the one that knows nothing of such words. It is typed through fixed scripts, the development
//! rows with made-up detours (picks, forgetting, the prediction row, deletions), and every output is written down with the bits of its score.
//!
//! `dump_outputs` writes it all to `SHANJIE_DUMP`, to hold one commit against another; the test that is not ignored holds an engine without
//! the file against one with an empty file.

use core::engine::*;
use core::eval::parse_rows;
use core::flypy::pinyin_table::CANONICAL_SYLLABLES;
use core::flypy::{strip_tone, ShuangpinScheme};
use core::lm::Profile;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// What stands at the file's name.
#[derive(Clone, Copy, PartialEq)]
enum File {
    NotOpened,
    Missing,
    Empty,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Standard,
    Fuzzy,
    Windows,
    Eten,
    Formal,
    Background,
    ReadingOff,
    NoModel,
    Flypy,
    Pinyin,
}
const WAYS: [(&str, Way); 10] = [
    ("standard", Way::Standard),
    ("fuzzy", Way::Fuzzy),
    ("windows", Way::Windows),
    ("eten", Way::Eten),
    ("formal", Way::Formal),
    ("background", Way::Background),
    ("reading-off", Way::ReadingOff),
    ("no-model", Way::NoModel),
    ("flypy", Way::Flypy),
    ("pinyin", Way::Pinyin),
];

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

fn layout_of(way: Way) -> Layout {
    match way {
        Way::Eten => Layout::Eten,
        Way::Flypy => Layout::Flypy,
        Way::Pinyin => Layout::Pinyin,
        _ => Layout::Standard,
    }
}

/// Set up as the App does, with everything on that the keys can reach.
fn engine(way: Way, dir: &Path, file: File) -> Engine {
    let r = root();
    let packs = r.join("data/packs");
    let mut e = Engine::new_with_packs(&r.join("data/lexicon"), layout_of(way), Some((&packs, PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY))).unwrap();
    if way == Way::Formal {
        e.set_profile(Profile::Formal).unwrap();
    }
    if way != Way::NoModel {
        e.load_lm(&r.join("data/lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&r.join("data/lm/tinylm.sjtl")).unwrap();
        e.load_colloquial(&r.join("data/lm/colloquial.sjlm")).unwrap();
    }
    e.set_english(true).unwrap();
    e.set_learning(true);
    match way {
        Way::Fuzzy => {
            e.set_fuzzy(63).unwrap();
            e.set_abbreviation(true).unwrap();
        }
        Way::Windows => {
            e.set_key_scheme(1).unwrap();
            e.set_candidate_vertical(true).unwrap();
        }
        Way::Background => {
            e.set_pred_async(true);
            e.set_pred_model(true);
        }
        Way::ReadingOff => e.set_learning_read(false),
        _ => {}
    }
    let _ = fs::remove_dir_all(dir);
    e.learning_open(dir).unwrap();
    if file == File::Empty {
        fs::write(dir.join(core::user_store::FILE), format!("{}\n", core::user_words::HEADER)).unwrap();
    }
    if file != File::NotOpened {
        assert_eq!(e.user_words_open(dir), None);
    }
    e
}

struct Typist {
    e: Engine,
    way: Way,
    rng: Rng,
    out: String,
    keys: usize,
    last: Option<Output>,
    /// Double Pinyin or Hanyu Pinyin letters of a syllable without its tone.
    letters: HashMap<&'static str, String>,
}

impl Typist {
    fn new(way: Way, dir: &Path, file: File) -> Typist {
        let mut letters: HashMap<&'static str, String> = HashMap::new();
        if way == Way::Pinyin {
            for s in &CANONICAL_SYLLABLES {
                for b in s.bodies {
                    letters.entry(b).or_insert_with(|| s.pinyin.to_string());
                }
            }
        } else {
            let mut pairs: Vec<_> = ShuangpinScheme::builtin_microsoft().iter_pairs().map(|(k, v)| (k, v.to_vec())).collect();
            pairs.sort();
            for ((a, b), bodies) in pairs {
                for body in bodies {
                    letters.entry(body).or_insert_with(|| format!("{a}{b}"));
                }
            }
        }
        Typist { e: engine(way, dir, file), way, rng: Rng(0x9E37_79B9_7F4A_7C15), out: String::new(), keys: 0, last: None, letters }
    }

    fn note(&mut self, what: &str, o: Output) {
        let score = self.e.total_score().map_or(0, f64::to_bits);
        writeln!(
            self.out,
            "{what} {} [{}] [{}]@{} {:?}{:?} {}/{}/{} v{} e{}+{} a{}+{} s{score:x} d{}",
            o.handled, o.commit, o.preedit, o.cursor_utf16, o.candidates, o.selected, o.columns, o.first, o.total, o.vertical, o.english_run_utf16_start,
            o.english_run_utf16_len, o.active_span_utf16_start, o.active_span_utf16_len, self.e.decodes()
        )
        .unwrap();
        self.last = Some(o);
    }

    /// The row and the correction come in from another thread, in time or not.
    fn settle(&mut self) {
        if let Some(job) = self.e.take_pred_job() {
            if self.rng.below(4) != 0 {
                if let Some(o) = self.e.apply_pred_job(job.run()).unwrap() {
                    self.note("row", o);
                }
            }
        }
        if let Some(job) = self.e.take_rerank_job() {
            if self.rng.below(4) != 0 {
                if let Some(o) = self.e.apply_rerank(job.run()).unwrap() {
                    self.note("rerank", o);
                }
            }
        }
    }

    fn key(&mut self, k: Key) {
        self.keys += 1;
        let o = self.e.key(k).unwrap();
        self.note("key", o);
        self.settle();
    }

    fn kind(&mut self, k: KeyKind) {
        self.key(Key::new(k));
    }

    fn syllable(&mut self, syl: &str) {
        if matches!(self.way, Way::Flypy | Way::Pinyin) {
            let Some(l) = self.letters.get(strip_tone(syl)).cloned() else { return };
            l.chars().for_each(|c| self.key(Key::ch(c, 0)));
            return;
        }
        let layout = layout_of(self.way);
        let mut toned = false;
        for c in syl.chars() {
            let tone = layout.key_of_tone(c);
            toned |= tone.is_some();
            let Some(k) = tone.or_else(|| layout.key_of_symbol(c)) else { return };
            self.key(Key::ch(k, 0));
        }
        if !toned {
            self.kind(KeyKind::Space);
        }
    }

    /// Something else than typing on. Most of it ends in a pick, so that the learning file fills.
    fn detour(&mut self) {
        let shown = self.last.as_ref().map_or(0, |o| o.candidates.len());
        match self.rng.below(12) {
            0 => self.kind(KeyKind::Backspace),
            1 => self.kind(KeyKind::Left),
            2 => self.kind(KeyKind::Home),
            3 => self.kind(KeyKind::Tab),
            4 if shown > 0 => {
                let i = self.rng.below(shown);
                if let Some(o) = self.e.pick(i).unwrap() {
                    self.note("pick", o);
                    self.settle();
                }
            }
            n => {
                self.kind(if self.way == Way::Flypy || n % 2 == 0 { KeyKind::Down } else { KeyKind::Space });
                for _ in 0..self.rng.below(12) {
                    self.kind(KeyKind::Right);
                }
                match n {
                    5 => self.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }),
                    6 => self.kind(KeyKind::Esc),
                    _ => self.kind(KeyKind::Enter),
                }
            }
        }
    }

    fn row(&mut self, n: usize, ctx: &str, reading: &[String]) {
        self.e.set_today(Some(20_000 + n as i64 / 40));
        self.e.set_left_context(ctx);
        for syl in reading {
            self.syllable(syl);
            if self.rng.below(6) == 0 {
                self.detour();
            }
        }
        for _ in 0..self.rng.below(4) {
            self.detour();
        }
        self.kind(KeyKind::End);
        self.kind(KeyKind::Enter);
        let o = self.e.reset(ResetMode::Discard);
        self.note("reset", o);
    }

    fn finish(mut self, name: &str) -> (String, usize) {
        let mut records: Vec<String> = self.e.learner().records().iter().map(|r| format!("{} {} {} {:x} {}", r.context, r.reading.join("-"), r.word, r.weight.to_bits(), r.day)).collect();
        records.sort();
        let mut out = std::mem::take(&mut self.out);
        for r in &records {
            writeln!(out, "learned {r}").unwrap();
        }
        writeln!(out, "== {name}: {} keys, {} records", self.keys, records.len()).unwrap();
        (out, self.keys)
    }
}

/// (what stood before, reading) of the public development rows, mixed.
fn rows() -> Vec<(String, Vec<String>)> {
    let mut v = Vec::new();
    for f in ["existing", "homophones", "user-typing", "user-reported"] {
        for r in parse_rows(&fs::read_to_string(root().join(format!("eval/dev/{f}.txt"))).unwrap()).unwrap() {
            v.extend(r.reading.map(|s| (r.ctx, s)));
        }
    }
    let n = v.len();
    assert!(n > 500 && n % 7 != 0);
    (0..n).map(|i| v[i * 7 % n].clone()).collect()
}

fn dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("shanjie-user-same-{}-{tag}", std::process::id()))
}

/// `times` rounds over `rows`, one engine for all of them.
fn typed(name: &str, way: Way, file: File, rows: &[(String, Vec<String>)], times: usize) -> (String, usize) {
    let d = dir(&format!("{name}-{}", file as u8));
    let mut t = Typist::new(way, &d, file);
    for (n, (ctx, reading)) in rows.iter().cycle().take(rows.len() * times).enumerate() {
        t.row(n, ctx, reading);
    }
    let r = t.finish(name);
    fs::remove_dir_all(&d).unwrap();
    r
}

/// Compared by line: a difference must not print a whole run.
fn same(name: &str, a: &str, b: &str) {
    let (la, lb) = (a.lines().count(), b.lines().count());
    if let Some((i, (x, y))) = a.lines().zip(b.lines()).enumerate().find(|(_, (x, y))| x != y) {
        panic!("{name}: line {i} of {la}\n{x}\n{y}");
    }
    assert_eq!(la, lb, "{name}");
}

#[test]
fn an_empty_file_changes_nothing() {
    let rows = rows();
    for (name, way) in WAYS {
        // The model's own rows are slow without optimization; the long run is `dump_outputs`.
        let rows = &rows[..if cfg!(debug_assertions) { 3 } else { 20 }];
        let (want, keys) = typed(name, way, File::NotOpened, rows, 1);
        assert!(keys > 30, "{name}");
        for file in [File::Missing, File::Empty] {
            same(name, &want, &typed(name, way, file, rows, 1).0);
        }
    }
}

/// `SHANJIE_DUMP`: the folder to write to. `SHANJIE_DUMP_FILE`: `none`, `missing` or `empty`. `SHANJIE_DUMP_TIMES`: rounds over the rows.
/// `SHANJIE_DUMP_CHAIN`: only `learned_in_double_pinyin`.
#[test]
#[ignore = "writes the outputs of a long run, to compare two commits"]
fn dump_outputs() {
    let to = PathBuf::from(std::env::var_os("SHANJIE_DUMP").expect("SHANJIE_DUMP"));
    let file = match std::env::var("SHANJIE_DUMP_FILE").as_deref() {
        Ok("none") => File::NotOpened,
        Ok("missing") => File::Missing,
        Ok("empty") => File::Empty,
        _ => panic!("SHANJIE_DUMP_FILE"),
    };
    let times: usize = std::env::var("SHANJIE_DUMP_TIMES").ok().and_then(|t| t.parse().ok()).unwrap_or(1);
    fs::create_dir_all(&to).unwrap();
    let rows = &rows();
    let only_chain = std::env::var_os("SHANJIE_DUMP_CHAIN").is_some();
    std::thread::scope(|s| {
        for (name, way) in WAYS.into_iter().filter(|_| !only_chain) {
            let to = &to;
            s.spawn(move || {
                let (out, keys) = typed(name, way, file, rows, times);
                fs::write(to.join(format!("{name}.txt")), &out).unwrap();
                println!("{name}: {keys} keys, {} lines", out.lines().count());
            });
        }
    });
    let (out, chains) = learned_in_double_pinyin(file, rows);
    fs::write(to.join("chain.txt"), &out).unwrap();
    println!("chain: {chains} rows");
}

/// What a completion teaches in Double Pinyin: the text before it and the word, as one. `reading`'s first three syllables after `ctx`.
fn compose(t: &mut Typist, ctx: &str, reading: &[String]) {
    t.e.set_left_context(ctx);
    for syl in reading.iter().take(3) {
        t.syllable(syl);
    }
    let shown = t.last.as_ref().map_or(Vec::new(), |o| o.candidates.clone());
    if let Some(i) = (1..shown.len()).max_by_key(|&i| shown[i].chars().count()) {
        if let Some(o) = t.e.pick(i).unwrap() {
            t.note("pick", o);
        }
    }
    t.kind(KeyKind::Space);
    t.e.reset(ResetMode::Discard);
}

/// `word` picked from the row of its first syllable and the first symbol of the second one, and the row after that; `None` where the row lacks
/// it. With the row computed elsewhere (`set_pred_async`) it comes in here.
fn chain(e: &mut Engine, word: &str, reading: &[String]) -> Option<Output> {
    let l = Layout::Standard;
    let settled = |e: &mut Engine, o: Output| match e.take_pred_job() {
        Some(job) => e.apply_pred_job(job.run()).unwrap().unwrap(),
        None => o,
    };
    e.reset(ResetMode::Discard);
    e.set_left_context("");
    for c in reading[0].chars() {
        e.key(Key::ch(l.key_of_tone(c).or_else(|| l.key_of_symbol(c)).unwrap(), 0)).unwrap();
    }
    if !reading[0].chars().any(|c| l.key_of_tone(c).is_some()) {
        e.key(Key::new(KeyKind::Space)).unwrap();
    }
    let o = e.key(Key::ch(l.key_of_symbol(reading[1].chars().next().unwrap()).unwrap(), 0)).unwrap();
    let o = settled(e, o);
    let o = e.pick(o.candidates.iter().position(|w| w == word)?).unwrap().unwrap();
    Some(settled(e, o))
}

fn words_of_two() -> impl Fn(&str) -> Option<Vec<String>> {
    let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
    move |word| lex.to_syllables(word).filter(|r| r.len() == 2)
}

/// The one thing that does change: words learned as one in Double Pinyin that the lexicon does not have, in the row that comes after a word was
/// picked from the row in the standard layout. For an engine with the model alone and one set up as in the App, the row computed inside the
/// call and elsewhere. Tab-separated: `row`, engine, the word, its items; `item`, engine, the word, one of those the lexicon lacks, what picking it gives,
/// what stands there after the correction; `cost`, engine, the word, how often it decoded.
fn learned_in_double_pinyin(file: File, rows: &[(String, Vec<String>)]) -> (String, usize) {
    let d = dir(&format!("chain-{}", file as u8));
    let mut t = Typist::new(Way::Flypy, &d, file);
    let two = words_of_two();
    let mut firsts: Vec<(String, Vec<String>)> = Vec::new();
    for (ctx, reading) in rows {
        // Learned right after a word of two characters that the row can offer.
        let Some(word) = ctx.char_indices().rev().nth(1).map(|(i, _)| ctx[i..].to_string()) else { continue };
        let Some(r) = two(&word) else { continue };
        t.e.set_today(Some(20_000));
        compose(&mut t, &word, reading);
        firsts.push((word, r));
    }
    drop(t);
    firsts.sort();
    firsts.dedup();
    let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
    let learned = fs::read(d.join(core::learn_store::FILE)).unwrap();
    let mut out = String::new();
    let mut chains = 0;
    for name in ["model", "model-background", "app", "app-background"] {
        let mut e = if name.starts_with("app") {
            engine(Way::Standard, &d, file)
        } else {
            let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
            e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
            e.set_learning(true);
            e
        };
        fs::write(d.join(core::learn_store::FILE), &learned).unwrap();
        e.set_today(Some(20_000));
        e.learning_open(&d).unwrap();
        if file != File::NotOpened {
            e.user_words_open(&d);
        }
        e.set_pred_async(name.ends_with("background"));
        e.set_pred_model(name == "app-background");
        for (word, reading) in &firsts {
            let Some(row) = chain(&mut e, word, reading) else { continue };
            chains += 1;
            writeln!(out, "row\t{name}\t{word}\t{}", row.candidates.join("\t")).unwrap();
            let before = e.decodes();
            chain(&mut e, word, reading);
            writeln!(out, "cost\t{name}\t{word}\t{}", e.decodes() - before).unwrap();
            for (i, item) in row.candidates.iter().enumerate() {
                let learned = e.learner().records().iter().find(|r| r.word == *item).map(|r| r.reading.clone());
                if learned.is_none_or(|r| lex.has(&r, item)) {
                    continue;
                }
                chain(&mut e, word, reading).unwrap();
                e.take_rerank_job();
                let got = e.pick(i).unwrap().unwrap().preedit;
                let after = e.take_rerank_job().and_then(|j| e.apply_rerank(j.run()).unwrap()).map_or(got.clone(), |o| o.preedit);
                writeln!(out, "item\t{name}\t{word}\t{item}\t{got}\t{after}").unwrap();
            }
        }
    }
    fs::remove_dir_all(&d).unwrap();
    (out, chains)
}

/// How many learned words the row after a pick has to try, for people who type a lot in Double Pinyin: after each of 40 words, `k` things
/// were composed. Then where the words cannot be had: words of the user under a stronger homophone, picked there, then cleared. Counts only.
#[test]
#[ignore = "measurement: --release --nocapture"]
fn measure_trials() {
    let rows = rows();
    let two = words_of_two();
    let mut words: Vec<(String, Vec<String>)> = rows.iter().filter_map(|(c, _)| c.char_indices().rev().nth(1).map(|(i, _)| c[i..].to_string())).filter_map(|w| Some((w.clone(), two(&w)?))).collect();
    words.sort();
    words.dedup();
    let d = dir("trials");
    let mut t = Typist::new(Way::Flypy, &d, File::NotOpened);
    t.e.set_today(Some(20_000));
    let ks = [5, 10, 20, 40, 80];
    let plan: Vec<(usize, usize)> = (0..40).map(|w| (w * 13 % words.len(), ks[w % ks.len()])).collect();
    for (n, &(w, k)) in plan.iter().enumerate() {
        for i in 0..k {
            compose(&mut t, &words[w].0, &rows[(n * 101 + i * 3) % rows.len()].1);
        }
    }
    drop(t);
    let learned = fs::read(d.join(core::learn_store::FILE)).unwrap();
    let mut e = engine(Way::Standard, &d, File::NotOpened);
    fs::write(d.join(core::learn_store::FILE), &learned).unwrap();
    e.set_today(Some(20_000));
    e.learning_open(&d).unwrap();
    let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
    for k in ks {
        let mut seen = Vec::new();
        for (word, reading) in plan.iter().filter(|p| p.1 == k).map(|p| &words[p.0]) {
            // The pick alone: typing up to it decodes as well.
            let Some(row) = chain(&mut e, word, reading) else { continue };
            let with = e.decodes();
            chain(&mut e, word, reading);
            let with = e.decodes() - with;
            e.set_learning_read(false);
            let without = e.decodes();
            chain(&mut e, word, reading);
            let without = e.decodes() - without;
            e.set_learning_read(true);
            let lacks = |r: &&core::learn::Record| r.context == *word && !lex.has(&r.reading, &r.word);
            let held = e.learner().records().iter().filter(lacks).count();
            let shown = row.candidates.iter().filter(|w| e.learner().records().iter().filter(lacks).any(|r| r.word == **w)).count();
            seen.push((held, with - without, shown));
        }
        println!("{k} composed after each: (records the lexicon lacks, tried, in the row) {seen:?}");
    }
    drop(e);
    fs::remove_dir_all(&d).unwrap();
}

/// Time of a key without a word of the user, on the rows typed straight on: run this on two commits in turns (they build the same file). One line for each
/// round: engine, keys, median, p95, mean in microseconds.
#[test]
#[ignore = "latency: run on an idle machine, --release --nocapture"]
fn perf_no_word_per_key() {
    let limit = std::env::var("SHANJIE_ROWS").ok().and_then(|n| n.parse().ok()).unwrap_or(usize::MAX);
    let file = if std::env::var("SHANJIE_DUMP_FILE").as_deref() == Ok("empty") { File::Empty } else { File::NotOpened };
    let rows: Vec<_> = rows().into_iter().take(limit).collect();
    let l = Layout::Standard;
    let d = dir("perf");
    let mut e = engine(Way::Standard, &d, file);
    for round in 0..4 {
        let mut t = Vec::new();
        for (ctx, reading) in &rows {
            e.set_left_context(ctx);
            for c in reading.iter().flat_map(|s| s.chars().chain((!s.chars().any(|c| l.key_of_tone(c).is_some())).then_some(' '))) {
                let Some(k) = l.key_of_tone(c).or_else(|| l.key_of_symbol(c)).or((c == ' ').then_some(' ')) else { continue };
                let key = if k == ' ' { Key::new(KeyKind::Space) } else { Key::ch(k, 0) };
                let t0 = std::time::Instant::now();
                e.key(key).unwrap();
                t.push(t0.elapsed().as_secs_f64() * 1e6);
            }
            e.reset(ResetMode::Discard);
        }
        t.sort_by(f64::total_cmp);
        // The first round fills what is built once.
        if round > 0 {
            println!("PERF {} {:.1} {:.1} {:.1}", t.len(), t[t.len() / 2], t[t.len() * 95 / 100], t.iter().sum::<f64>() / t.len() as f64);
        }
    }
    drop(e);
    fs::remove_dir_all(&d).unwrap();
}
