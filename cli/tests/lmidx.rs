//! docs/spec/models.md §2.4: `shanjie-eval lmidx build` builds the same file twice, also with a stale `.sjli` beside the model; `--pred-row-dump`
//! and `shanjie-replay` with `--lmidx-bin` write what they write without it and say `lmidx: source=mmap` on stderr where the run without says
//! `source=text`; with `--lexicon-bin --predidx-bin --lmidx-bin` all five sources are `mmap`; every refusal (a damaged file, another model's,
//! a missing file, the decode route, `--predict`) ends with a nonzero status that is not a panic's and names its reason.
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("shanjie-cli-lmidx-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn eval(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(args).output().unwrap()
}

fn replay(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shanjie-replay")).args(args).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn lm() -> PathBuf {
    root().join("data/lm/bigram.sjlm")
}

/// A real SJLM0001 model for `.sjli` side-index tests (the shipped `data/lm/bigram.sjlm` is SJLM0002 with an embedded index).
fn lm_v1() -> PathBuf {
    root().join("eval/golden/kn-tiny/bigram.sjlm")
}

fn build(lm: &Path, out: &Path) -> Output {
    eval(&["lmidx", "build", "--lm", s(lm), "--out", s(out)])
}

fn built(lm: &Path, out: &Path) {
    let o = build(lm, out);
    assert!(o.status.success(), "{}", text(&o.stderr));
}

/// The first rows of the typing test, as a rows file.
fn rows(d: &Path) -> PathBuf {
    let all = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let f = d.join("rows.txt");
    std::fs::write(&f, all.lines().take(12).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    f
}

fn says(o: &Output, line: &str) -> bool {
    text(&o.stderr).lines().any(|l| l == line)
}

/// Nonzero, not a panic (status 101, `panicked` on stderr), and the reason on stderr.
fn refused(what: &str, o: &Output, needle: &str) {
    let err = text(&o.stderr);
    assert!(!o.status.success() && o.status.code() != Some(101) && !err.contains("panicked"), "{what}: status {:?}: {err}", o.status.code());
    assert!(err.contains(needle), "{what}: stderr names {needle:?}: {err}");
}

#[cfg(unix)]
#[test]
fn the_build_is_reproducible_and_never_reads_the_file_beside_the_model() {
    let d = scratch("build");
    let (a, b) = (d.join("a.sjli"), d.join("b.sjli"));
    built(&lm_v1(), &a);
    built(&lm_v1(), &b);
    let image = std::fs::read(&a).unwrap();
    assert!(image.len() > 96 && image == std::fs::read(&b).unwrap(), "two builds, the same bytes");
    // A folder whose SJLM0001 model has a stale bigram.sjli beside it: the build neither reads nor needs it, and
    // writing the new file over it (by rename) gives the same bytes.
    let m = d.join("m");
    std::fs::create_dir_all(&m).unwrap();
    std::os::unix::fs::symlink(lm_v1(), m.join("bigram.sjlm")).unwrap();
    let stale = m.join("bigram.sjli");
    let mut other = image.clone();
    other[16] ^= 1; // another model's hash in the header
    std::fs::write(&stale, &other).unwrap();
    built(&m.join("bigram.sjlm"), &d.join("c.sjli"));
    assert!(std::fs::read(d.join("c.sjli")).unwrap() == image, "a stale file beside the model changes nothing");
    assert!(std::fs::read(&stale).unwrap() == other, "and is left alone");
    built(&m.join("bigram.sjlm"), &stale);
    assert!(std::fs::read(&stale).unwrap() == image, "the build replaces a stale file");
    refused("SJLM0002 model (embedded index)", &build(&lm(), &d.join("v2.sjli")), "UnsupportedModel");
    refused("no arguments", &eval(&["lmidx"]), "usage: shanjie-eval lmidx build");
    refused("an unknown argument", &eval(&["lmidx", "build", "--lexicon", "x"]), "usage: shanjie-eval lmidx build");
    refused("no such model", &build(&d.join("missing.sjlm"), &d.join("x.sjli")), "cannot load the model");
    // --out naming the model itself (a copy, so a missing guard cannot touch the fixture): refused before anything is written.
    let copy = d.join("copy.sjlm");
    std::fs::copy(lm_v1(), &copy).unwrap();
    refused("--out is the model", &build(&copy, &copy), "lmidx: --out is one of the input files");
    assert!(std::fs::read(&copy).unwrap() == std::fs::read(lm_v1()).unwrap(), "the model is left as it was");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_mapped_index_changes_no_output() {
    let d = scratch("same");
    let a = d.join("a.sjli");
    built(&lm_v1(), &a);
    let (rows, lm1) = (rows(&d), lm_v1());
    // The prediction rows on an SJLM0001 model with and without `--lmidx-bin`.
    let mut outs = Vec::new();
    for (mapped, source) in [(false, "text"), (true, "mmap")] {
        let out = d.join(format!("pred-{source}"));
        let mut args = vec!["--pred-row-dump", s(&out), "--rows", s(&rows), "--lm", s(&lm1)];
        if mapped {
            args.extend(["--lmidx-bin", s(&a)]);
        }
        let o = eval(&args);
        assert!(o.status.success(), "{source}: {}", text(&o.stderr));
        assert!(says(&o, &format!("lmidx: source={source}")), "stderr says lmidx: source={source}: {}", text(&o.stderr));
        outs.push(std::fs::read(&out).unwrap());
    }
    assert!(!outs[0].is_empty() && outs[0] == outs[1], "the prediction rows are the same with --lmidx-bin");
    // Shipped SJLM0002 embeds its mmap index automatically without `--lmidx-bin`.
    let o = replay(&["--rows", s(&rows), "--no-tinylm", "--no-colloquial"]);
    assert!(o.status.success(), "replay SJLM0002: {}", text(&o.stderr));
    assert!(says(&o, "lmidx: source=mmap"), "replay on SJLM0002 says lmidx: source=mmap: {}", text(&o.stderr));
    std::fs::remove_dir_all(&d).unwrap();
}

/// With the lexicon file, the prediction index file and the embedded SJLM0002 model index, every source is `mmap` (the digit table comes with the
/// lexicon file), and the replay writes what it writes with none of the side files.
#[cfg(unix)]
#[test]
fn all_five_sources_are_mapped_together() {
    let d = scratch("five");
    let dir = d.join("lexicon");
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(root().join("data/lexicon")).unwrap() {
        let e = e.unwrap();
        std::os::unix::fs::symlink(e.path(), dir.join(e.file_name())).unwrap();
    }
    let (lex, pred) = (dir.join("lexicon-core.sjlx"), dir.join("predidx-core.sjpi"));
    for o in [eval(&["lexbin", "build", "--lexicon", s(&dir), "--out", s(&lex)]), eval(&["predidx", "build", "--lexicon", s(&dir), "--lm", s(&lm()), "--out", s(&pred)])] {
        assert!(o.status.success(), "{}", text(&o.stderr));
    }
    let rows = rows(&d);
    let mut outs = Vec::new();
    for (mapped, source) in [(false, "text"), (true, "mmap")] {
        let rs = d.join(format!("rowstats-{source}"));
        let mut args = vec!["--rows", s(&rows), "--no-tinylm", "--no-colloquial", "--pred", "--rowstats", s(&rs)];
        if mapped {
            args.extend(["--lexicon-bin", s(&lex), "--predidx-bin", s(&pred)]);
        }
        let o = replay(&args);
        assert!(o.status.success(), "replay {source}: {}", text(&o.stderr));
        for what in ["lexicon", "predidx", "capped", "digits"] {
            assert!(says(&o, &format!("{what}: source={source}")), "replay: stderr says {what}: source={source}: {}", text(&o.stderr));
        }
        assert!(says(&o, "lmidx: source=mmap"), "SJLM0002 always reports lmidx: source=mmap: {}", text(&o.stderr));
        outs.push((text(&o.stdout), std::fs::read(&rs).unwrap()));
    }
    assert!(!outs[0].1.is_empty() && outs[0] == outs[1], "the replay's summary line and --rowstats are the same with the files mapped");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_bad_file_or_a_wrong_route_is_refused_by_name() {
    let d = scratch("refuse");
    let good = d.join("good.sjli");
    built(&lm_v1(), &good);
    let (rows, lm1) = (rows(&d), lm_v1());
    let out = d.join("out");
    let dump = |extra: &[&str]| {
        let mut args = vec!["--pred-row-dump", s(&out), "--rows", s(&rows), "--lm", s(&lm1)];
        args.extend(extra);
        eval(&args)
    };
    let image = std::fs::read(&good).unwrap();
    let bad = d.join("bad.sjli");
    let case = |what: &str, f: &dyn Fn(&mut Vec<u8>), needle: &str| {
        let mut b = image.clone();
        f(&mut b);
        std::fs::write(&bad, &b).unwrap();
        refused(what, &dump(&["--lmidx-bin", s(&bad)]), needle);
    };
    case("a changed word offset", &|b| b[96 + 4] ^= 1, "bad model index (.sjli) (Voff)");
    case("a changed back-off weight", &|b| { let n = b.len(); b[n - 3] ^= 1; }, "bad model index (.sjli) (CtxBack)");
    case("another version", &|b| b[8] = 2, "bad model index (.sjli) (Version)");
    case("a cut file", &|b| b.truncate(b.len() - 8), "bad model index (.sjli) (BackLayout)");
    case("a byte more", &|b| b.push(0), "bad model index (.sjli) (BackLayout)");
    // Another model's hash in the header: bound to its model hash.
    case("another model's index", &|b| b[16] ^= 1, "bad model index (.sjli) (ModelHash)");
    refused("a missing file", &dump(&["--lmidx-bin", s(&d.join("missing.sjli"))]), "--lmidx-bin: file not found");
    refused("the replay, a missing file", &replay(&["--rows", s(&rows), "--no-tinylm", "--lmidx-bin", s(&d.join("missing.sjli"))]), "--lmidx-bin: file not found");
    let o = eval(&["--lm", s(&lm1), "--profile", "formal", "--dev", "302", "--limit", "1", "--lmidx-bin", s(&good)]);
    refused("the decode route", &o, "--lmidx-bin is only read by --pred-row-dump");
    let o = eval(&["--predict", s(&rows), "--lm", s(&lm1), "--lmidx-bin", s(&good)]);
    refused("--predict", &o, "--lmidx-bin is only read by --pred-row-dump");
    std::fs::remove_dir_all(&d).unwrap();
}
