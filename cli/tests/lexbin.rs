//! docs/spec/lexicon-binary.md §5, §7, §8: `shanjie-eval lexbin build` builds the same file twice; `--lexicon-bin` maps it and changes no
//! output (the summary line, `--rowstats` and `--picks` byte for byte, with the shipping flags), says `lexicon: source=mmap` on stderr where the
//! run without it says `source=text`, and is refused with `--no-names` or another neutral delta; a damaged file's reason is named by the replay too.
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("shanjie-cli-lexbin-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn eval(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(args).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn build(out: &Path) {
    let o = eval(&["lexbin", "build", "--out", out.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o.stderr));
}

/// The shipping flags of a profile (docs/spec/evaluation.md §7.3) on the first rows of dev302.
fn shipping(profile: &str) -> Vec<String> {
    let r = root();
    let mut a: Vec<String> = ["--lm", r.join("data/lm/bigram.sjlm").to_str().unwrap(), "--profile", profile, "--context", "--packs", "acg,it,meme,beauty", "--tinylm", r.join("data/lm/tinylm.sjtl").to_str().unwrap(), "--dev", "302", "--limit", "40"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if profile == "chat" {
        a.extend(["--colloquial-core".to_string(), r.join("data/lm/colloquial.sjlm").to_str().unwrap().to_string()]);
    }
    a
}

#[test]
fn the_mapped_lexicon_changes_no_output_and_the_build_is_reproducible() {
    let d = scratch("same");
    let (a, b) = (d.join("a.sjlx"), d.join("b.sjlx"));
    build(&a);
    build(&b);
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap(), "two builds, the same bytes");
    for profile in ["chat", "formal"] {
        let mut outs = Vec::new();
        for (bin, source) in [(None, "text"), (Some(&a), "mmap")] {
            let (rs, pk) = (d.join(format!("rowstats-{profile}-{source}")), d.join(format!("picks-{profile}-{source}")));
            let mut args = shipping(profile);
            args.extend(["--rowstats".into(), rs.to_str().unwrap().into(), "--picks".into(), pk.to_str().unwrap().into()]);
            if let Some(f) = bin {
                args.extend(["--lexicon-bin".into(), f.to_str().unwrap().into()]);
            }
            let o = eval(&args.iter().map(String::as_str).collect::<Vec<_>>());
            assert!(o.status.success(), "{profile} {source}: {}", text(&o.stderr));
            assert!(text(&o.stderr).lines().any(|l| l == format!("lexicon: source={source}")), "{profile}: stderr says source={source}: {}", text(&o.stderr));
            let summary = text(&o.stdout).lines().find(|l| l.starts_with("## ")).expect("a summary line").to_string();
            outs.push((summary, std::fs::read(&rs).unwrap(), std::fs::read(&pk).unwrap()));
        }
        assert!(outs[0] == outs[1], "{profile}: the summary line, --rowstats and --picks are the same with --lexicon-bin");
    }
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_mapped_lexicon_is_refused_with_other_settings() {
    let d = scratch("refused");
    let a = d.join("a.sjlx");
    build(&a);
    let lm = root().join("data/lm/bigram.sjlm");
    let base = ["--lm", lm.to_str().unwrap(), "--profile", "formal", "--dev", "302", "--limit", "1", "--lexicon-bin", a.to_str().unwrap()];
    for (extra, needle) in [(&["--no-names"][..], "--lexicon-bin cannot be combined with --no-names"), (&["--neutral-delta", "3"][..], "built with other settings")] {
        let o = eval(&base.iter().chain(extra).copied().collect::<Vec<_>>());
        assert!(!o.status.success() && text(&o.stderr).contains(needle), "{extra:?}: {}", text(&o.stderr));
    }
    let o = eval(&["--lm", lm.to_str().unwrap(), "--profile", "formal", "--dev", "302", "--limit", "1", "--lexicon-bin", d.join("missing.sjlx").to_str().unwrap()]);
    assert!(!o.status.success() && text(&o.stderr).contains("--lexicon-bin: file not found"), "{}", text(&o.stderr));
    std::fs::remove_dir_all(&d).unwrap();
}

/// A damaged file is refused by name of the check in both tools: `shanjie-replay --lexicon-bin` says why, like `shanjie-eval`.
#[test]
fn a_damaged_file_names_its_reason_in_the_eval_and_the_replay() {
    let d = scratch("damaged");
    let a = d.join("a.sjlx");
    build(&a);
    let mut b = std::fs::read(&a).unwrap();
    let last = b.len() - 1;
    b[last] ^= 1;
    std::fs::write(&a, &b).unwrap();
    let lm = root().join("data/lm/bigram.sjlm");
    let o = eval(&["--lm", lm.to_str().unwrap(), "--profile", "formal", "--dev", "302", "--limit", "1", "--lexicon-bin", a.to_str().unwrap()]);
    let eval_err = text(&o.stderr);
    assert!(
        !o.status.success()
            && eval_err.contains("bad lexicon-core.sjlx (Hash)")
            && eval_err.contains(a.to_str().unwrap())
            && !eval_err.contains("data/lexicon/a.sjlx"),
        "eval: {eval_err}"
    );
    let o = Command::new(env!("CARGO_BIN_EXE_shanjie-replay")).args(["--dev", "302", "--no-tinylm", "--lexicon-bin", a.to_str().unwrap()]).output().unwrap();
    let replay_err = text(&o.stderr);
    assert!(
        !o.status.success()
            && replay_err.contains("bad lexicon-core.sjlx (Hash)")
            && replay_err.contains(a.to_str().unwrap())
            && !replay_err.contains("data/lexicon/a.sjlx"),
        "replay: {replay_err}"
    );
    std::fs::remove_dir_all(&d).unwrap();
}

/// docs/spec/lexicon-binary.md §5: `digits.tsv` is a source of the file like the five the lexicon needs. A file built from a folder whose
/// digits.tsv has the same size and other bytes is refused by `--lexicon-bin` (the SHA-256 of the checkout's digits.tsv is not the header's),
/// in both tools, by name, with a nonzero status that is not a panic's.
#[cfg(unix)]
#[test]
fn a_file_built_from_another_digit_table_is_refused_by_its_hash() {
    let d = scratch("digits");
    let (src, dir) = (root().join("data/lexicon"), d.join("lexicon"));
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(&src).unwrap() {
        let e = e.unwrap();
        if e.file_name() != "digits.tsv" {
            std::os::unix::fs::symlink(e.path(), dir.join(e.file_name())).unwrap();
        }
    }
    // The same size, one count changed: the last digit of the first `W` row.
    let mut table = std::fs::read(src.join("digits.tsv")).unwrap();
    let row = table.windows(3).position(|w| w == b"\nW\t").expect("a W row") + 1;
    let end = row + table[row..].iter().position(|&c| c == b'\n').expect("the row ends");
    table[end - 1] = if table[end - 1] == b'1' { b'2' } else { b'1' };
    std::fs::write(dir.join("digits.tsv"), &table).unwrap();
    let a = d.join("a.sjlx");
    let o = eval(&["lexbin", "build", "--lexicon", dir.to_str().unwrap(), "--out", a.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    let lm = root().join("data/lm/bigram.sjlm");
    let needle = "lexicon-core.sjlx was not built from this digits.tsv (SHA-256 differs)";
    let refused = |what: &str, o: Output| {
        let err = text(&o.stderr);
        assert!(!o.status.success() && o.status.code() != Some(101) && !err.contains("panicked") && err.contains(needle), "{what}: status {:?}: {err}", o.status.code());
    };
    refused("eval", eval(&["--lm", lm.to_str().unwrap(), "--profile", "formal", "--dev", "302", "--limit", "1", "--lexicon-bin", a.to_str().unwrap()]));
    refused("replay", Command::new(env!("CARGO_BIN_EXE_shanjie-replay")).args(["--dev", "302", "--no-tinylm", "--lexicon-bin", a.to_str().unwrap()]).output().unwrap());
    std::fs::remove_dir_all(&d).unwrap();
}
