//! packimg_gate: what reading the layer of the default packs from `packs-default.sjpk` saves and costs (docs/spec/pack-layer-binary.md §8). Two lexicon folders
//! with the same files, one of them with the file too; one binary for both. CI builds it and does not run it.
//!
//! The same source built twice: without a feature for the times, and with `--features block-cache-probe` for the counts (blocks read, live heap bytes),
//! whose counters would be in the times. From the repo root, in an idle window:
//!   packimg_gate times  <timing binary>   <folder without> <folder with> <data/packs> <data/lm> <raw file> [rounds]
//!   packimg_gate counts <counting binary> <folder without> <folder with> <data/packs> <data/lm> <raw file> [rounds]
//!   packimg_gate verdict <raw file of the times> <raw file of the counts> [rounds]
//! `times` runs every measurement below in processes of its own, the arms A (without), B (with) and A2 (without, the control) in turn, and appends their lines
//! to a new raw file; it starts one only while the load average is below 5. `counts` does the same with the counting binary, the three arms at once and at
//! any load: what it counts is the same however long it takes, and a control that differs is an error. `verdict` prints passed, failed or void for each, by
//! rules fixed before the first run, and ends with status 1 unless all passed. Single measurements, for a look:
//!   packimg_gate memory|keys|cold|load|switch <arm> <lexicon folder> <data/packs> <data/lm> [cell]
//! Lines are `gate: name=value …` and hold numbers only.
use core::engine::*;
use core::flypy::{strip_tone, ShuangpinScheme};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

const ROUNDS: usize = 5;
const MAX_LOAD: f64 = 5.0;
const MIB: f64 = 1048576.0;

/// The live bytes of the heap, counted in the build that counts.
#[cfg(feature = "block-cache-probe")]
mod heap {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub static LIVE: AtomicUsize = AtomicUsize::new(0);

    struct Counting;
    #[global_allocator]
    static ALLOC: Counting = Counting;

    // SAFETY: every call goes to `System` as it came; only a number is kept beside it.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            LIVE.fetch_add(l.size(), Ordering::Relaxed);
            // SAFETY: as above.
            unsafe { System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            LIVE.fetch_sub(l.size(), Ordering::Relaxed);
            // SAFETY: as above.
            unsafe { System.dealloc(p, l) }
        }
    }
}

fn live_heap() -> Option<f64> {
    #[cfg(feature = "block-cache-probe")]
    return Some(heap::LIVE.load(std::sync::atomic::Ordering::Relaxed) as f64 / MIB);
    #[cfg(not(feature = "block-cache-probe"))]
    None
}

/// Blocks read from the files so far.
fn misses() -> u64 {
    #[cfg(feature = "block-cache-probe")]
    return core::block_cache_probe::stats().1;
    #[cfg(not(feature = "block-cache-probe"))]
    0
}

/// (footprint, resident) in MiB, `None` off macOS.
fn process_memory() -> Option<(f64, f64)> {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
            fn getpid() -> i32;
        }
        let mut b = [0u64; 64];
        // SAFETY: flavor 2 fills a `rusage_info_v2`, which fits in 64 u64 (16 bytes of uuid, then u64 fields: resident the 7th, footprint the 8th).
        let rc = unsafe { proc_pid_rusage(getpid(), 2, b.as_mut_ptr()) };
        assert_eq!(rc, 0, "proc_pid_rusage");
        Some((b[9] as f64 / MIB, b[8] as f64 / MIB))
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn load_average() -> Option<f64> {
    #[cfg(unix)]
    {
        extern "C" {
            fn getloadavg(a: *mut f64, n: i32) -> i32;
        }
        let mut a = [0f64; 3];
        // SAFETY: `a` holds the three doubles getloadavg(3) writes at most.
        if unsafe { getloadavg(a.as_mut_ptr(), 3) } >= 1 {
            return Some(a[0]);
        }
    }
    None
}

// ---- the cells ----

#[derive(Clone, Copy, PartialEq)]
enum Row {
    Off,
    On,
    /// The row worked out by a job, as the shell does in the background: its time is listed beside the key's.
    Now,
}

#[derive(Clone, Copy)]
struct Cell {
    name: &'static str,
    layout: Layout,
    rerank: bool,
    abbreviation: bool,
    row: Row,
}

const fn cell(name: &'static str, layout: Layout, rerank: bool, abbreviation: bool, row: Row) -> Cell {
    Cell { name, layout, rerank, abbreviation, row }
}

const CELLS: [Cell; 10] = [
    cell("zhuyin-rerank-off", Layout::Standard, true, false, Row::Off),
    cell("zhuyin-rerank-on", Layout::Standard, true, false, Row::On),
    cell("zhuyin-rerank-now", Layout::Standard, true, false, Row::Now),
    cell("zhuyin-ngram-off", Layout::Standard, false, false, Row::Off),
    cell("zhuyin-ngram-on", Layout::Standard, false, false, Row::On),
    cell("double-rerank-off", Layout::Flypy, true, false, Row::Off),
    cell("double-rerank-on", Layout::Flypy, true, false, Row::On),
    cell("double-rerank-now", Layout::Flypy, true, false, Row::Now),
    cell("abbreviated-rerank-on", Layout::Standard, true, true, Row::On),
    cell("abbreviated-rerank-now", Layout::Standard, true, true, Row::Now),
];

struct Dirs {
    lex: PathBuf,
    packs: PathBuf,
    lm: PathBuf,
}

/// The engine as the shell builds it, with `mask`'s packs; its layer comes from where the arm says, or the run is void.
fn engine(d: &Dirs, arm: &str, layout: Layout, mask: u32) -> Engine {
    let mut e = Engine::new_with_packs(&d.lex, layout, Some((&d.packs, mask))).expect("new_with_packs");
    e.load_lm(&d.lm.join("bigram.sjlm")).expect("load_lm");
    if mask == PACK_DEFAULT {
        assert_eq!(e.packimg_source(), if arm == "B" { "mmap" } else { "text" }, "the arm's own source");
    }
    e
}

fn with_models(mut e: Engine, d: &Dirs) -> Engine {
    e.load_tinylm(&d.lm.join("tinylm.sjtl")).expect("load_tinylm");
    if d.lm.join("colloquial.sjlm").is_file() {
        e.load_colloquial(&d.lm.join("colloquial.sjlm")).expect("load_colloquial");
    }
    e
}

fn setup(e: &mut Engine, c: Cell) {
    e.set_rerank(c.rerank).expect("set_rerank");
    e.set_abbreviation(c.abbreviation).expect("set_abbreviation");
    e.set_prediction(c.row != Row::Off).expect("set_prediction");
    e.set_pred_async(c.row == Row::Now);
}

/// The public sentences as (left context, keys): the 76 of the typing test, then every `stride`-th of dev302.
fn sentences(c: Cell, stride: usize) -> Vec<(String, Vec<Key>)> {
    let root = Path::new("eval/bench/suite-v1");
    let read = |f: &str| std::fs::read_to_string(root.join(f)).expect("run it from the repo root");
    let (typing, dev) = (read("typing76.txt"), read("dev302.txt"));
    let scheme = ShuangpinScheme::builtin_microsoft();
    let mut pairs: BTreeMap<&str, (char, char)> = BTreeMap::new();
    let mut all: Vec<_> = scheme.iter_pairs().collect();
    all.sort_unstable_by_key(|x| x.0);
    all.iter().for_each(|(k, bodies)| bodies.iter().for_each(|b| { pairs.entry(b).or_insert(*k); }));
    const L: Layout = Layout::Standard;
    let keys = |syl: &str| -> Option<Vec<Key>> {
        if c.layout == Layout::Flypy {
            return pairs.get(strip_tone(syl)).map(|&(a, b)| vec![Key::ch(a, 0), Key::ch(b, 0)]);
        }
        let mut v: Vec<Key> = syl.chars().map(|x| L.key_of_tone(x).or_else(|| L.key_of_symbol(x)).map(|k| Key::ch(k, 0))).collect::<Option<_>>()?;
        if c.abbreviation {
            v.truncate(1);
        } else if !syl.contains(['ˊ', 'ˇ', 'ˋ', '˙']) {
            v.push(Key::new(KeyKind::Space));
        }
        Some(v)
    };
    let row = |l: &str| -> Option<(String, Vec<Key>)> {
        let p: Vec<&str> = l.split('|').collect();
        let [left, _, syls] = p[..] else { return None };
        let mut k = syls.split_whitespace().map(&keys).collect::<Option<Vec<_>>>()?.concat();
        k.push(Key::new(KeyKind::Enter));
        Some((left.to_string(), k))
    };
    typing.lines().chain(dev.lines().step_by(stride)).filter_map(row).collect()
}

#[derive(Default)]
struct Typed {
    keys: Vec<f64>,
    /// The prediction's jobs, for `Row::Now`.
    jobs: Vec<f64>,
    first: Vec<f64>,
    misses: Vec<f64>,
    shown: DefaultHasher,
}

fn us(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e6
}

/// Types the sentences; the time of a key is `Engine::key`'s alone. The rerank's job is run and applied between the keys, untimed, as the shell runs it.
fn type_all(e: &mut Engine, sentences: &[(String, Vec<Key>)], cold: bool) -> Typed {
    let mut out = Typed::default();
    for (left, keys) in sentences {
        e.reset(ResetMode::Discard);
        if cold {
            e.trim_memory();
        }
        e.set_left_context(left);
        for (i, &k) in keys.iter().enumerate() {
            if cold && i > 0 {
                break;
            }
            let (m, t) = (misses(), Instant::now());
            let o = e.key(k).expect("key");
            let took = us(t);
            out.keys.push(took);
            if i == 0 {
                out.first.push(took);
            }
            (&o.preedit, &o.candidates).hash(&mut out.shown);
            if let Some(job) = e.take_pred_job() {
                let t = Instant::now();
                let r = job.run();
                out.jobs.push(us(t));
                if let Some(o) = e.apply_pred_job(r).expect("apply_pred_job") {
                    o.candidates.hash(&mut out.shown);
                }
            }
            out.misses.push((misses() - m) as f64);
            if let Some(job) = e.take_rerank_job() {
                e.apply_rerank(job.run()).expect("apply_rerank");
            }
        }
    }
    e.reset(ResetMode::Discard);
    out
}

fn percentile(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    if s.is_empty() { 0.0 } else { s[((s.len() - 1) as f64 * p).round() as usize] }
}

fn median(v: &[f64]) -> f64 {
    percentile(v, 0.5)
}

fn say(arm: &str, what: &str, fields: &str) {
    println!("gate: what={what} arm={arm} load={:.2} counting={} mask={PACK_DEFAULT} {fields}", load_average().unwrap_or(-1.0), cfg!(feature = "block-cache-probe") as u8);
}

fn measure(mode: &str, arm: &str, d: &Dirs, name: Option<&str>) {
    match mode {
        "memory" => {
            let c = CELLS[1];
            let mut e = with_models(engine(d, arm, c.layout, PACK_DEFAULT), d);
            setup(&mut e, c);
            let sentences = sentences(c, 12);
            let mut f = format!("packimg={} reading={} word_boost={}", e.packimg_source(), e.reading_source(), e.word_boost_source());
            let mut point = |name: &str| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if let Some(h) = live_heap() {
                    f += &format!(" heap_{name}={h:.3}");
                }
                if let Some((foot, resident)) = process_memory() {
                    f += &format!(" footprint_{name}={foot:.2} rss_{name}={resident:.2}");
                }
            };
            point("loaded");
            let n = type_all(&mut e, &sentences, false).keys.len();
            point("typed");
            e.trim_memory();
            point("trimmed");
            say(arm, "memory", &format!("keys={n} {f}"));
        }
        "keys" | "cold" => {
            let c = *CELLS.iter().find(|c| Some(c.name) == name).expect("a cell's name");
            let mut e = with_models(engine(d, arm, c.layout, PACK_DEFAULT), d);
            setup(&mut e, c);
            let sentences = sentences(c, 4);
            // The first sentences are not counted: they fill what a running engine has filled long ago.
            type_all(&mut e, &sentences[..10], false);
            let t = type_all(&mut e, &sentences, mode == "cold");
            let p = |v: &[f64]| format!("p50={:.1} p95={:.1} p99={:.1}", percentile(v, 0.5), percentile(v, 0.95), percentile(v, 0.99));
            say(
                arm,
                &format!("{mode}/{}", c.name),
                &format!("packimg={} keys={} {} jobs={} job_p95={:.1} misses={} misses_p95={} shown={:016x}", e.packimg_source(), t.keys.len(), p(&t.keys), t.jobs.len(), percentile(&t.jobs, 0.95), t.misses.iter().sum::<f64>(), percentile(&t.misses, 0.95), t.shown.finish()),
            );
        }
        "load" | "switch" => {
            let from = with_models(engine(d, arm, Layout::Standard, PACK_DEFAULT & !PACK_ACG), d);
            let shared = from.share().expect("share");
            let mut times = Vec::new();
            for _ in 0..5 {
                let t = Instant::now();
                let e = if mode == "load" { engine(d, arm, Layout::Standard, PACK_DEFAULT) } else { Engine::new_shared(&shared, Layout::Standard, Some((&d.packs, PACK_DEFAULT))).expect("new_shared") };
                times.push(us(t) / 1e3);
                assert_eq!(e.packimg_source(), if arm == "B" { "mmap" } else { "text" });
            }
            say(arm, mode, &format!("ms={:.2} least={:.2}", median(&times), percentile(&times, 0.0)));
        }
        _ => panic!("unknown measurement"),
    }
}

// ---- driving and judging ----

/// Every measurement: what it is called in the raw file, whether the counting binary makes it, its arguments.
fn plan() -> Vec<(String, bool, Vec<String>)> {
    let one = |mode: &str, counting: bool, cell: Option<&str>| (cell.map_or(mode.to_string(), |c| format!("{mode}/{c}")), counting, std::iter::once(mode).chain(cell).map(String::from).collect());
    let mut v = vec![one("memory", true, None), one("memory", false, None), one("load", false, None), one("switch", false, None), one("cold", false, Some(CELLS[0].name))];
    CELLS.iter().for_each(|c| v.extend([one("keys", true, Some(c.name)), one("keys", false, Some(c.name))]));
    v
}

type Fields = BTreeMap<String, String>;

fn parse(raw: &str) -> Vec<Fields> {
    raw.lines().filter_map(|l| l.strip_prefix("gate: ")).map(|l| l.split(' ').filter_map(|f| f.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()).collect()
}

/// The medians over the rounds of the last attempt at `what`, per arm and field; an arm without the expected rounds is no result.
struct Medians<'a> {
    lines: Vec<&'a Fields>,
}

impl<'a> Medians<'a> {
    fn of(all: &'a [Fields], what: &str, counting: bool) -> Medians<'a> {
        let mine: Vec<&Fields> = all.iter().filter(|f| f["what"] == what && f["counting"] == if counting { "1" } else { "0" }).collect();
        let last = mine.iter().map(|f| f["attempt"].parse::<u32>().unwrap()).max().unwrap_or(0);
        Medians { lines: mine.into_iter().filter(|f| f["attempt"] == last.to_string()).collect() }
    }
    fn values(&self, arm: &str, field: &str) -> Vec<f64> {
        self.lines.iter().filter(|f| f["arm"] == arm).map(|f| f[field].parse().expect("a number")).collect()
    }
    fn get(&self, arm: &str, field: &str) -> f64 {
        median(&self.values(arm, field))
    }
    fn rounds(&self) -> [usize; 3] {
        ["A", "B", "A2"].map(|a| self.lines.iter().filter(|f| f["arm"] == a).count())
    }
    /// Whether the control arm says that the machine was not quiet enough for the times.
    fn void(&self) -> bool {
        let off = |field: &str, share: f64, least: f64| {
            let (a, c) = (self.get("A", field), self.get("A2", field));
            (a - c).abs() > (a * share).max(least)
        };
        off("p95", 0.02, 10.0) || off("p99", 0.05, 50.0)
    }
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Verdict {
    Passed,
    Failed,
    Void,
}

/// The rules of docs/spec/pack-layer-binary.md §8 on the medians: per measurement its verdict and the numbers it rests on.
fn judge(all: &[Fields], rounds: usize) -> Vec<(String, Verdict, String)> {
    let mut out = Vec::new();
    let made = |counting: bool| all.iter().any(|f| f["counting"] == if counting { "1" } else { "0" });
    // `times` asks for its own cells alone; `verdict` is given both files.
    for (what, counting, _) in plan().into_iter().filter(|p| made(p.1)) {
        let m = Medians::of(all, &what, counting);
        let name = format!("{what}{}", if counting { " (counts)" } else { "" });
        if m.rounds() != [rounds; 3] {
            out.push((name, Verdict::Void, format!("rounds per arm {:?}, not {rounds}", m.rounds())));
            continue;
        }
        let (mut ok, mut why, mut void) = (true, String::new(), false);
        let mut rule = |label: &str, a: f64, b: f64, pass: bool| {
            ok &= pass;
            why += &format!(" {label} {a:.2}->{b:.2}{}", if pass { "" } else { " (!)" });
        };
        let (a, b) = (|f: &str| m.get("A", f), |f: &str| m.get("B", f));
        match what.split('/').next().unwrap() {
            "memory" if counting => ["loaded", "typed", "trimmed"].map(|p| format!("heap_{p}")).iter().for_each(|f| rule(f, a(f), b(f), a(f) - b(f) >= 5.5)),
            "memory" => {
                ["typed", "trimmed"].map(|p| format!("footprint_{p}")).iter().for_each(|f| rule(f, a(f), b(f), a(f) - b(f) >= 5.0));
                ["loaded", "typed", "trimmed"].map(|p| format!("rss_{p}")).iter().for_each(|f| rule(f, a(f), b(f), b(f) <= a(f)));
            }
            "load" | "switch" => rule("ms", a("ms"), b("ms"), b("ms") <= a("ms")),
            "keys" if counting => ["misses", "misses_p95"].iter().for_each(|f| {
                assert!(a(f) == m.get("A2", f), "{name}: the control counted another {f}");
                rule(f, a(f), b(f), b(f) <= a(f) * 1.10)
            }),
            _ => {
                rule("p95", a("p95"), b("p95"), b("p95") <= a("p95") + (a("p95") * 0.03).max(20.0));
                rule("p99", a("p99"), b("p99"), b("p99") <= a("p99") * 1.10);
                void = m.void();
                why += &format!(" [control p95 {:.2} p99 {:.2}; job p95 {:.2}->{:.2}]", m.get("A2", "p95"), m.get("A2", "p99"), a("job_p95"), b("job_p95"));
            }
        }
        // The arms typed the same keys and showed the same text, or the tool is wrong.
        for f in ["keys", "shown"] {
            let seen: std::collections::BTreeSet<&String> = m.lines.iter().filter_map(|l| l.get(f)).collect();
            assert!(seen.len() <= 1, "{name}: the arms differ in {f}: {seen:?}");
        }
        out.push((name, if void { Verdict::Void } else if ok { Verdict::Passed } else { Verdict::Failed }, why));
    }
    out
}

/// One measurement in a process of its own; its line.
fn child(binary: &str, args: &[String], arm: &str, d: &[&String; 4]) -> String {
    let [without, with, packs, lm] = d;
    let out = std::process::Command::new(binary).arg(&args[0]).args([arm, if arm == "B" { with } else { without }, packs, lm]).args(&args[1..]).output().expect("the measurement starts");
    assert!(out.status.success(), "{args:?} {arm}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim_end().to_string()
}

fn drive(counting: bool, a: &[String]) {
    let [binary, without, with, packs, lm, raw, rest @ ..] = a else { panic!("six arguments: see the head of this file") };
    let rounds = rest.first().map_or(ROUNDS, |r| r.parse().expect("rounds"));
    assert!(counting || process_memory().is_some(), "the times are judged with the process's footprint, which only macOS gives here");
    let d = [without, with, packs, lm];
    let mut file = std::fs::OpenOptions::new().create_new(true).append(true).open(raw).expect("a new raw file");
    let mut run = |items: &[(String, bool, Vec<String>)], attempt: u32| {
        for round in 1..=rounds {
            for (what, _, args) in items {
                let arms = if round % 2 == 1 { ["A", "B", "A2"] } else { ["A2", "B", "A"] };
                let lines: Vec<String> = if counting {
                    std::thread::scope(|s| arms.map(|arm| s.spawn(move || child(binary, args, arm, &d))).map(|h| h.join().unwrap()).to_vec())
                } else {
                    let one = |arm: &str| {
                        while load_average().is_some_and(|l| l >= MAX_LOAD) {
                            std::thread::sleep(std::time::Duration::from_secs(5));
                        }
                        child(binary, args, arm, &d)
                    };
                    arms.map(one).to_vec()
                };
                for line in &lines {
                    writeln!(file, "{line} attempt={attempt} round={round}").unwrap();
                }
                eprintln!("attempt {attempt} round {round}/{rounds} {what} done, load {:.2}", load_average().unwrap_or(-1.0));
            }
        }
    };
    let mine: Vec<_> = plan().into_iter().filter(|p| p.1 == counting).collect();
    run(&mine, 1);
    if counting {
        return;
    }
    // A cell whose control was off is measured once more, whole.
    let void: Vec<String> = judge(&parse(&std::fs::read_to_string(raw).unwrap()), rounds).into_iter().filter(|j| j.1 == Verdict::Void).map(|j| j.0).collect();
    let again: Vec<_> = mine.into_iter().filter(|p| void.contains(&p.0)).collect();
    if !again.is_empty() {
        eprintln!("measured again: {:?}", again.iter().map(|p| &p.0).collect::<Vec<_>>());
        run(&again, 2);
    }
}

fn verdict(raw: [&String; 2], rounds: usize) -> bool {
    let judged = judge(&raw.iter().flat_map(|f| parse(&std::fs::read_to_string(f).expect("a raw file"))).collect::<Vec<_>>(), rounds);
    judged.iter().for_each(|(name, v, why)| println!("{v:?} {name}:{why}"));
    let all = judged.len() == plan().len() && judged.iter().all(|j| j.1 == Verdict::Passed);
    println!("gate: {}", if all { "passed" } else { "NOT passed" });
    all
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("times") => drive(false, &a[1..]),
        Some("counts") => drive(true, &a[1..]),
        Some("verdict") if a.len() >= 3 => {
            let rounds = a.get(3).map_or(ROUNDS, |r| r.parse().expect("rounds"));
            if !verdict([&a[1], &a[2]], rounds) {
                std::process::exit(1);
            }
        }
        Some(mode @ ("memory" | "keys" | "cold" | "load" | "switch")) if a.len() >= 5 => {
            let d = Dirs { lex: PathBuf::from(&a[2]), packs: PathBuf::from(&a[3]), lm: PathBuf::from(&a[4]) };
            measure(mode, &a[1], &d, a.get(5).map(String::as_str));
        }
        _ => {
            eprintln!("usage: see the head of core/examples/packimg_gate.rs");
            std::process::exit(2);
        }
    }
}
