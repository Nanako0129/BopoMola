//! `--rerank-threads 1|4` of the LM mode (docs/spec/semantic-rerank.md §2.4): 4 puts the small model's not-transposed products of every
//! decoding thread on the row-split pool and changes no output byte; given, stderr ends with `rowpool builds=<n> segments=<n>`. Needs
//! data/lm/bigram.sjlm and tinylm.sjtl (see tests/golden.rs); a missing one fails the test.
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(args).output().unwrap()
}

fn model(name: &str) -> String {
    let p = root().join("data/lm").join(name);
    assert!(p.exists(), "{} is missing: see tests/golden.rs (tinylm.sjtl: the S7 small-model release)", p.display());
    p.to_string_lossy().into_owned()
}

/// The first 40 rows of dev302 (`--dev 40`: two blocks of the CLI's 32 rows, so `--threads 2` really decodes on two threads), chat, with
/// the small model; `extra` added. Returns stdout, the rowstats file and the `rowpool` lines of stderr.
fn lm_run(tag: &str, extra: &[&str]) -> (String, String, Vec<String>) {
    let dir = std::env::temp_dir().join(format!("shanjie-cli-rerank-threads-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rs = dir.join("rowstats").to_string_lossy().into_owned();
    let (lm, tl) = (model("bigram.sjlm"), model("tinylm.sjtl"));
    let mut args = vec!["--lm", &lm, "--profile", "chat", "--context", "--tinylm", &tl, "--dev", "40", "--rowstats", &rs];
    args.extend(extra);
    let out = run(&args);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{stderr}");
    let pool: Vec<String> = stderr.lines().filter(|l| l.starts_with("rowpool")).map(String::from).collect();
    let got = (String::from_utf8(out.stdout).unwrap(), std::fs::read_to_string(&rs).unwrap(), pool);
    std::fs::remove_dir_all(dir).unwrap();
    got
}

/// (builds, segments) of the one `rowpool` line.
fn counts(lines: &[String]) -> (u64, u64) {
    assert_eq!(lines.len(), 1, "one rowpool line: {lines:?}");
    let f: Vec<u64> = lines[0]
        .strip_prefix("rowpool builds=")
        .and_then(|r| r.split_once(" segments="))
        .map(|(b, s)| vec![b.parse().unwrap(), s.parse().unwrap()])
        .unwrap_or_else(|| panic!("unexpected rowpool line: {}", lines[0]));
    (f[0], f[1])
}

/// 4 goes through the pool (built once; worker segments ran, except on Apple, where the products run on Accelerate and the pool stays
/// idle) and leaves stdout and the rowstats byte for byte those of 1, which builds nothing; so does 4 with `--threads 2`.
#[test]
fn four_threads_go_through_the_pool_and_change_no_byte() {
    let one = lm_run("one", &["--rerank-threads", "1"]);
    assert_eq!(counts(&one.2), (0, 0), "1: no pool");
    assert_eq!(one.1.lines().count(), 40);
    let four = lm_run("four", &["--rerank-threads", "4"]);
    let (builds, segments) = counts(&four.2);
    assert_eq!(builds, 1, "4: the pool is built");
    if !cfg!(target_vendor = "apple") {
        assert!(segments > 0, "4: worker segments ran ({segments})");
    }
    assert_eq!((&one.0, &one.1), (&four.0, &four.1), "4 changes no output byte");
    let both = lm_run("both", &["--rerank-threads", "4", "--threads", "2"]);
    let (builds, segments) = counts(&both.2);
    assert_eq!(builds, 1);
    if !cfg!(target_vendor = "apple") {
        assert!(segments > 0, "4 with --threads 2: worker segments ran on the decoding threads ({segments})");
    }
    assert_eq!((&one.0, &one.1), (&both.0, &both.1), "4 with --threads 2 changes no output byte");
}

/// Without the option there is no `rowpool` line (the output is as before).
#[test]
fn no_option_no_rowpool_line() {
    assert!(lm_run("none", &[]).2.is_empty());
}

#[test]
fn bad_rerank_threads_exit_2() {
    let lm = model("bigram.sjlm");
    let head = ["--lm", lm.as_str(), "--profile", "chat", "--dev", "1"];
    // the last: `--rerank-threads` with no value
    for bad in [Some("0"), Some("2"), Some("3"), Some("8"), Some("x"), Some(""), None] {
        let out = run(&[&head[..], &["--rerank-threads"], bad.as_slice()].concat());
        assert_eq!(out.status.code(), Some(2), "--rerank-threads {bad:?}");
        assert!(out.stdout.is_empty() && String::from_utf8_lossy(&out.stderr).contains("--rerank-threads"), "{bad:?}");
    }
}
