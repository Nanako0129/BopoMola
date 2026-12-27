//! `--colloquial-core` (docs/spec/semantic-rerank.md §4.6, §10): the CLI applies the term under the engine's four
//! conditions with the one `TinyLm::rerank_colloquial`, and changes nothing anywhere else. The sentence is row 25 of
//! eval/bench/suite-v1/dev302.txt; the real table is data/lm/colloquial.sjlm (fails loudly without it).
use core::eval::sha256_hex;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// A scratch directory that is removed when it goes out of scope, an assertion failure included (the flipped `.sjtl` alone is 14.6 MB).
struct Dir(PathBuf);
impl std::ops::Deref for Dir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tmp(name: &str) -> Dir {
    let d = std::env::temp_dir().join(format!("shanjie-cli-colloquial-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

const TABLE: &str = "eval/golden/kn-tiny/bigram.sjlm";
const BASE: [&str; 10] = ["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--context", "--packs", "acg", "--tinylm", "data/lm/tinylm.sjtl", "--dev"];
const NEEDS: &str = "data/lm/ (bigram.sjlm, classes.sjc, kn.sjkn, tinylm.sjtl) is needed: see tests/golden.rs and data/*.sha256";

fn sha8(path: &str) -> String {
    sha256_hex(&std::fs::read(root().join(path)).unwrap())[..8].to_string()
}

fn run(args: &[String]) -> Output {
    for f in ["bigram.sjlm", "tinylm.sjtl"] {
        assert!(root().join("data/lm").join(f).exists(), "{NEEDS}");
    }
    Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(args).current_dir(root()).output().unwrap()
}

/// What one run wrote: the summary line, dump, words, rowstats, scores.
struct Out {
    stdout: String,
    dump: String,
    words: String,
    rs: String,
    sc: String,
}

/// One run with every output file. `set` is `--dev N` (the last of BASE takes N) or the options that replace it; `extra` goes at the end.
fn full_run(dir: &Path, base: &[&str], set: &[&str], extra: &[&str]) -> Out {
    let f = |n: &str| dir.join(n).to_string_lossy().into_owned();
    let mut a: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    a.extend(set.iter().map(|s| s.to_string()));
    for (k, n) in [("--dump", "dump"), ("--dump-words", "words"), ("--rowstats", "rs")] {
        a.extend([k.to_string(), f(n)]);
    }
    if base.contains(&"--tinylm") || extra.contains(&"--tinylm") {
        a.extend(["--tinylm-scores".to_string(), f("sc")]);
    }
    a.extend(extra.iter().map(|s| s.to_string()));
    let o = run(&a);
    assert!(o.status.success(), "{}", text(&o.stderr));
    let rd = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_default();
    Out { stdout: text(&o.stdout), dump: rd("dump"), words: rd("words"), rs: rd("rs"), sc: rd("sc") }
}

/// The summary line without the tag the option adds (`+colloq:`, or `-colloq:` in chat when the term is off: contract colloq-off-tag).
fn untagged(out: &str) -> String {
    let i = out.find("+colloq:").or_else(|| out.find("-colloq:")).expect("the tag");
    format!("{}{}", &out[..i], &out[i + "+colloq:".len() + 8..])
}

/// The files and the summary line are equal, the summary tag aside (stderr holds timings).
fn same_outputs(a: &Out, b: &Out, what: &str) {
    assert_eq!((&a.dump, &a.words, &a.rs, &a.sc), (&b.dump, &b.words, &b.rs, &b.sc), "{what}: files");
    assert_eq!(untagged(&a.stdout), b.stdout, "{what}: summary line");
}

fn row25(dir: &Path) -> String {
    let p = dir.join("row25.txt");
    let line = std::fs::read_to_string(root().join("eval/bench/suite-v1/dev302.txt")).unwrap().lines().nth(24).unwrap().to_string();
    assert!(line.starts_with("|執行這個程式|"), "row 25 of dev302");
    std::fs::write(&p, line + "\n").unwrap();
    p.to_string_lossy().into_owned()
}

/// v1.4.0 retired `data/lm/colloquial.sjlm` and does not pair `SJ-SR-11-31M` with the historical colloquial table:
/// passing `--colloquial-core` without `--tinylm-paired` leaves chat outputs identical to plain rerank (tagged `-colloq:<sha8>`),
/// and the shipping `SJ-SR-11-31M` picks `程式` (c 1) on row 25 directly without a colloquial table.
#[test]
fn shipping_sj_sr_11_picks_row_25_without_colloquial() {
    let d = tmp("r25");
    let rows = row25(&d);
    let (a, b) = (tmp("r25a"), tmp("r25b"));
    let ship = full_run(&a, &BASE[..9], &["--rows", &rows], &[]);
    let unpaired = full_run(&b, &BASE[..9], &["--rows", &rows], &["--colloquial-core", TABLE]);
    assert!(ship.sc.contains("\"c\": 1,") && ship.stdout.contains("'top1': 1,"), "{}", ship.sc);
    assert!(unpaired.stdout.contains(&format!("-colloq:{}", sha8(TABLE))), "{}", unpaired.stdout);
    same_outputs(&unpaired, &ship, "unpaired SJ-SR-11-31M");
}

/// The first 60 rows of dev302 and rows 196-230 (public).
fn rows_with_the_term_rows(dir: &Path) -> String {
    let all = std::fs::read_to_string(root().join("eval/bench/suite-v1/dev302.txt")).unwrap();
    let lines: Vec<&str> = all.lines().collect();
    let p = dir.join("rows.txt");
    std::fs::write(&p, [&lines[..60], &lines[195..230]].concat().join("\n") + "\n").unwrap();
    p.to_string_lossy().into_owned()
}

/// Everywhere the term is off (formal, no small model, or unpaired small model without `--tinylm-paired`) the option changes nothing.
#[test]
fn nothing_changes_elsewhere() {
    let no_tl = ["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--context", "--packs", "acg"];
    let formal = ["--lm", "data/lm/bigram.sjlm", "--profile", "formal", "--context", "--packs", "acg", "--tinylm", "data/lm/tinylm.sjtl"];
    let unpaired = ["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--context", "--packs", "acg", "--tinylm", "data/lm/tinylm.sjtl"];
    let rows_dir = tmp("elrows");
    let rows = rows_with_the_term_rows(&rows_dir);
    let t8 = sha8(TABLE);
    let cases: [(&str, &[&str], &[&str], &str); 3] = [
        ("formal", &formal, &[], "+colloq:"),
        ("no small model", &no_tl, &[], "-colloq:"),
        ("unpaired small model", &unpaired, &[], "-colloq:"),
    ];
    for (i, (what, base, extra, sign)) in cases.iter().enumerate() {
        let (a, b) = (tmp(&format!("el{i}a")), tmp(&format!("el{i}b")));
        let plain = full_run(&a, base, &["--rows", &rows], extra);
        let mut with: Vec<&str> = extra.to_vec();
        with.extend(["--colloquial-core", TABLE]);
        let tagged = full_run(&b, base, &["--rows", &rows], &with);
        assert!(tagged.stdout.contains(&format!("{sign}{t8}")), "{what}: {}", tagged.stdout);
        same_outputs(&tagged, &plain, what);
    }
}

/// Four public rows: 25, 67 and 22 of eval/bench/suite-v1/dev302.txt, 19 of eval/dev/user-reported.txt.
fn level_rows(dir: &Path) -> String {
    let dev = std::fs::read_to_string(root().join("eval/bench/suite-v1/dev302.txt")).unwrap();
    let user = std::fs::read_to_string(root().join("eval/dev/user-reported.txt")).unwrap();
    let (dev, user): (Vec<&str>, Vec<&str>) = (dev.lines().collect(), user.lines().collect());
    let rows = [dev[24], dev[66], dev[21], user[18]];
    assert!(rows[0].starts_with("|執行這個程式|") && rows[1].starts_with("|他說得很有道理|") && rows[2].starts_with("|台北是一個很大的城市|") && rows[3].starts_with("|打開診斷頁閃退|"));
    let p = dir.join("level-rows.txt");
    std::fs::write(&p, rows.join("\n") + "\n").unwrap();
    p.to_string_lossy().into_owned()
}

/// With `--colloquial-core` and `--tinylm-paired`, the historical term runs at every strength, tags the summary with `+colloq:<t8>+pair:<m8>`,
/// and `--threads 2` agrees with `--threads 1`.
#[test]
fn historical_colloquial_with_tinylm_paired_and_threads_agree() {
    let d = tmp("throws");
    let rows = level_rows(&d);
    let set = ["--rows", rows.as_str()];
    let (a, b) = (tmp("th1"), tmp("th2"));
    let one = full_run(&a, &BASE[..9], &set, &["--colloquial-core", TABLE, "--tinylm-paired"]);
    let two = full_run(&b, &BASE[..9], &set, &["--colloquial-core", TABLE, "--tinylm-paired", "--threads", "2"]);
    assert!(one.stdout.contains(&format!("+colloq:{}+pair:{}", sha8(TABLE), sha8("data/lm/tinylm.sjtl"))), "{}", one.stdout);
    assert_eq!((&one.stdout, &one.dump, &one.words, &one.rs, &one.sc), (&two.stdout, &two.dump, &two.words, &two.rs, &two.sc));
}

#[test]
fn options_are_checked() {
    let args = |extra: &[&str]| -> Vec<String> {
        let mut a: Vec<String> = ["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--dev", "2"].map(String::from).to_vec();
        a.extend(extra.iter().map(|s| s.to_string()));
        a
    };
    let refused = |a: Vec<String>, needle: &str| {
        let o = run(&a);
        assert!(!o.status.success() && o.stdout.is_empty() && text(&o.stderr).contains(needle), "{needle}: {}", text(&o.stderr));
    };
    refused(args(&["--colloquial-core", "/nonexistent.sjlm"]), "--colloquial-core: file not found");
    // the P4b options and reading-channel switch are gone
    refused(args(&["--colloquial", TABLE, "--colloquial-mu", "0.5", "--colloquial-gamma", "0.25"]), "unknown argument");
    refused(args(&["--colloquial-core", TABLE, "--no-reading-channel"]), "unknown argument");
    refused(args(&["--colloquial-no-unseen-start-unigram"]), "--colloquial-no-unseen-start-unigram needs --colloquial-core");
    // no small model, or formal: accepted, the term simply does not apply
    assert!(run(&args(&["--colloquial-core", TABLE])).status.success());
}

/// Research flags (`--colloquial-no-unseen-start-unigram` -> `+us0`, `--colloquial-first-unigram` -> `+fu`) tag the summary when paired.
#[test]
fn research_flags_tag_the_summary() {
    let d = tmp("us0");
    let line = std::fs::read_to_string(root().join("eval/dev/user-reported.txt")).unwrap().lines().nth(178).unwrap().to_string();
    assert!(line.starts_with("|權限加好了|"), "row 179");
    let rows = d.join("row179.txt");
    std::fs::write(&rows, line + "\n").unwrap();
    let set = ["--rows", rows.to_str().unwrap()];
    let run_with = |name: &str, extra: &[&str]| full_run(&tmp(name), &BASE[..9], &set, &[&["--colloquial-core", TABLE, "--tinylm-paired"][..], extra].concat());
    let (on, off, fu) = (run_with("us-on", &[]), run_with("us-off", &["--colloquial-no-unseen-start-unigram"]), run_with("us-fu", &["--colloquial-first-unigram"]));
    let (t8, m8) = (sha8(TABLE), sha8("data/lm/tinylm.sjtl"));
    assert!(on.stdout.contains(&format!("+colloq:{t8}+pair:{m8}+rd+rx:")) && !on.stdout.contains("+us"), "{}", on.stdout);
    assert!(off.stdout.contains(&format!("+colloq:{t8}+us0+pair:{m8}+rd+rx:")), "{}", off.stdout);
    assert!(fu.stdout.contains(&format!("+colloq:{t8}+fu+pair:{m8}+rd+rx:")), "{}", fu.stdout);
}

/// The numbers of the list under `"key": [...]` in one `--tinylm-scores` line (`null` is NaN); None when the key is not there.
fn list_of(line: &str, key: &str) -> Option<Vec<f64>> {
    let rest = line.split(&format!("\"{key}\": [")).nth(1)?;
    let body = rest.split(']').next().unwrap();
    Some(body.split(',').map(str::trim).filter(|t| !t.is_empty()).map(|t| if t == "null" { f64::NAN } else { t.parse().unwrap() }).collect())
}

/// FUSE-1: with `--colloquial-core` and `--tinylm-paired` in chat, every record that has an `ll` ends with `col` (one entry per candidate),
/// and `colloquial::fused_pick` over the record's ng, ll, col and masked with the level's `cell` is the record's `c`; without the core the line has no `col` key.
#[test]
fn scores_carry_col_and_recompute_the_pick() {
    use core::colloquial::{cell, fused_pick};
    use core::tinylm::RerankLevel;
    let d = tmp("colscores");
    let rows = level_rows(&d);
    let set = ["--rows", rows.as_str()];
    let mut checked = 0;
    for (i, (name, level)) in [("standard", RerankLevel::Standard), ("conservative", RerankLevel::Conservative), ("aggressive", RerankLevel::Aggressive)].into_iter().enumerate() {
        let (a, b) = (tmp(&format!("colsc{i}a")), tmp(&format!("colsc{i}b")));
        let extra = ["--rerank-level", name];
        let with = full_run(&a, &BASE[..9], &set, &[&extra[..], &["--colloquial-core", TABLE, "--tinylm-paired"]].concat());
        let without = full_run(&b, &BASE[..9], &set, &extra);
        assert!(without.sc.lines().all(|l| !l.contains("\"col\"")), "{name}: no core, no col");
        assert_eq!(with.sc.lines().count(), without.sc.lines().count());
        for l in with.sc.lines() {
            let n = list_of(l, "ng").unwrap().len();
            assert!(l.ends_with("]}"), "{l}");
            let col = list_of(l, "col").unwrap_or_else(|| panic!("{name}: no col on {l}"));
            assert_eq!(col.len(), n, "{l}");
            assert!(col.iter().all(|x| x.is_finite()), "premise: these rows have finite col: {l}");
            let ll = list_of(l, "ll").unwrap();
            let mut masked = vec![false; n];
            for k in list_of(l, "masked").unwrap() {
                masked[k as usize] = true;
            }
            let c: usize = l.split("\"c\": ").nth(1).unwrap().split(',').next().unwrap().parse().unwrap();
            assert_eq!(fused_pick(&list_of(l, "ng").unwrap(), &ll, &col, cell(level), &masked, &[]), c, "{name}: {l}");
            checked += 1;
        }
    }
    assert!(checked >= 9, "{checked}");
}
