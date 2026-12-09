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
    built(&lm(), &a);
    built(&lm(), &b);
    let image = std::fs::read(&a).unwrap();
    assert!(image.len() > 96 && image == std::fs::read(&b).unwrap(), "two builds, the same bytes");
    // A folder whose model is the shipped one and whose bigram.sjli is not this model's index: the build neither reads nor needs it, and
    // writing the new file over it (by rename) gives the same bytes.
    let m = d.join("m");
    std::fs::create_dir_all(&m).unwrap();
    std::os::unix::fs::symlink(lm(), m.join("bigram.sjlm")).unwrap();
    let stale = m.join("bigram.sjli");
    let mut other = image.clone();
    other[16] ^= 1; // another model's hash in the header
    std::fs::write(&stale, &other).unwrap();
    built(&m.join("bigram.sjlm"), &d.join("c.sjli"));
    assert!(std::fs::read(d.join("c.sjli")).unwrap() == image, "a stale file beside the model changes nothing");
    assert!(std::fs::read(&stale).unwrap() == other, "and is left alone");
    built(&m.join("bigram.sjlm"), &stale);
    assert!(std::fs::read(&stale).unwrap() == image, "the build replaces a stale file");
    refused("no arguments", &eval(&["lmidx"]), "usage: shanjie-eval lmidx build");
    refused("an unknown argument", &eval(&["lmidx", "build", "--lexicon", "x"]), "usage: shanjie-eval lmidx build");
    refused("no such model", &build(&d.join("missing.sjlm"), &d.join("x.sjli")), "cannot load the model");
    // --out naming the model itself (a copy, so a missing guard cannot touch the shipped file): refused before anything is written.
    let copy = d.join("copy.sjlm");
    std::fs::copy(lm(), &copy).unwrap();
    refused("--out is the model", &build(&copy, &copy), "--out is the model file");
    assert!(std::fs::read(&copy).unwrap() == std::fs::read(lm()).unwrap(), "the model is left as it was");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_mapped_index_changes_no_output() {
    let d = scratch("same");
    let a = d.join("a.sjli");
    built(&lm(), &a);
    let (rows, lm) = (rows(&d), lm());
    // The prediction rows.
    let mut outs = Vec::new();
    for (mapped, source) in [(false, "text"), (true, "mmap")] {
        let out = d.join(format!("pred-{source}"));
        let mut args = vec!["--pred-row-dump", s(&out), "--rows", s(&rows), "--lm", s(&lm)];
        if mapped {
            args.extend(["--lmidx-bin", s(&a)]);
        }
        let o = eval(&args);
        assert!(o.status.success(), "{source}: {}", text(&o.stderr));
        assert!(says(&o, &format!("lmidx: source={source}")), "stderr says lmidx: source={source}: {}", text(&o.stderr));
        outs.push(std::fs::read(&out).unwrap());
    }
    assert!(outs[0].len() > 1000 && outs[0] == outs[1], "the prediction rows are the same with --lmidx-bin");
    // The replay: the summary line and --rowstats.
    let mut outs = Vec::new();
    for (mapped, source) in [(false, "text"), (true, "mmap")] {
        let rs = d.join(format!("rowstats-{source}"));
        let mut args = vec!["--rows", s(&rows), "--no-tinylm", "--no-colloquial", "--rowstats", s(&rs)];
        if mapped {
            args.extend(["--lmidx-bin", s(&a)]);
        }
        let o = replay(&args);
        assert!(o.status.success(), "replay {source}: {}", text(&o.stderr));
        assert!(says(&o, &format!("lmidx: source={source}")), "replay: stderr says lmidx: source={source}: {}", text(&o.stderr));
        outs.push((text(&o.stdout), std::fs::read(&rs).unwrap()));
    }
    assert!(!outs[0].1.is_empty() && outs[0] == outs[1], "the replay's summary line and --rowstats are the same with --lmidx-bin");
    std::fs::remove_dir_all(&d).unwrap();
}

/// With the lexicon file, the prediction index file and the model index file all given, every source is `mmap` (the digit table comes with the
/// lexicon file), and the replay writes what it writes with none of them.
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
    let (lex, pred, idx) = (dir.join("lexicon-core.sjlx"), dir.join("predidx-core.sjpi"), d.join("bigram.sjli"));
    for o in [eval(&["lexbin", "build", "--lexicon", s(&dir), "--out", s(&lex)]), eval(&["predidx", "build", "--lexicon", s(&dir), "--lm", s(&lm()), "--out", s(&pred)]), build(&lm(), &idx)] {
        assert!(o.status.success(), "{}", text(&o.stderr));
    }
    let rows = rows(&d);
    let mut outs = Vec::new();
    for (mapped, source) in [(false, "text"), (true, "mmap")] {
        let rs = d.join(format!("rowstats-{source}"));
        let mut args = vec!["--rows", s(&rows), "--no-tinylm", "--no-colloquial", "--pred", "--rowstats", s(&rs)];
        if mapped {
            args.extend(["--lexicon-bin", s(&lex), "--predidx-bin", s(&pred), "--lmidx-bin", s(&idx)]);
        }
        let o = replay(&args);
        assert!(o.status.success(), "replay {source}: {}", text(&o.stderr));
        for what in ["lexicon", "predidx", "capped", "digits", "lmidx"] {
            assert!(says(&o, &format!("{what}: source={source}")), "replay: stderr says {what}: source={source}: {}", text(&o.stderr));
        }
        outs.push((text(&o.stdout), std::fs::read(&rs).unwrap()));
    }
    assert!(!outs[0].1.is_empty() && outs[0] == outs[1], "the replay's summary line and --rowstats are the same with the three files mapped");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_bad_file_or_a_wrong_route_is_refused_by_name() {
    let d = scratch("refuse");
    let good = d.join("good.sjli");
    built(&lm(), &good);
    let (rows, lm) = (rows(&d), lm());
    let out = d.join("out");
    let dump = |extra: &[&str]| {
        let mut args = vec!["--pred-row-dump", s(&out), "--rows", s(&rows), "--lm", s(&lm)];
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
        let o = replay(&["--rows", s(&rows), "--no-tinylm", "--no-colloquial", "--lmidx-bin", s(&bad)]);
        refused(&format!("the replay, {what}"), &o, needle);
    };
    case("a changed word offset", &|b| b[96 + 40] ^= 1, "bad model index (.sjli) (Voff)");
    case("a changed back-off weight", &|b| { let n = b.len(); b[n - 3] ^= 1; }, "bad model index (.sjli) (CtxBack)");
    case("another version", &|b| b[8] = 2, "bad model index (.sjli) (Version)");
    case("a cut file", &|b| b.truncate(b.len() - 8), "bad model index (.sjli) (BackLayout)");
    case("a byte more", &|b| b.push(0), "bad model index (.sjli) (BackLayout)");
    // Built for another model (the colloquial table is one): bound to its hash.
    let other = d.join("other.sjli");
    built(&root().join("data/lm/colloquial.sjlm"), &other);
    refused("another model's index", &dump(&["--lmidx-bin", s(&other)]), "bad model index (.sjli) (ModelHash)");
    refused("a missing file", &dump(&["--lmidx-bin", s(&d.join("missing.sjli"))]), "--lmidx-bin: file not found");
    refused("the replay, a missing file", &replay(&["--rows", s(&rows), "--no-tinylm", "--lmidx-bin", s(&d.join("missing.sjli"))]), "--lmidx-bin: file not found");
    let o = eval(&["--lm", s(&lm), "--profile", "formal", "--dev", "302", "--limit", "1", "--lmidx-bin", s(&good)]);
    refused("the decode route", &o, "--lmidx-bin is only read by --pred-row-dump");
    let o = eval(&["--predict", s(&rows), "--lm", s(&lm), "--lmidx-bin", s(&good)]);
    refused("--predict", &o, "--lmidx-bin is only read by --pred-row-dump");
    std::fs::remove_dir_all(&d).unwrap();
}
