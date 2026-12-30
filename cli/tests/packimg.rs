//! docs/spec/pack-layer-binary.md §6: `shanjie-eval packimg build` writes the same bytes twice and not over an input; `packimg check` is what the three
//! platforms' packaging asks, so it must fail for a folder without the file and for a pack that changed, and say why; `--packimg-bin` fails for what
//! an engine would build around. Nothing they print names a folder.
#![cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
fn run(bin: &str, args: &[&str]) -> Output {
    Command::new(bin).args(args).output().unwrap()
}
fn eval(args: &[&str]) -> Output {
    run(env!("CARGO_BIN_EXE_shanjie-eval"), args)
}

/// Links to the files of `from`, but the precompiled ones.
fn links(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap() {
        let f = f.unwrap();
        if !["sjlx", "sjpi", "sjpk", "sjld"].iter().any(|x| f.path().extension().is_some_and(|e| e == *x)) {
            std::os::unix::fs::symlink(f.path(), to.join(f.file_name())).unwrap();
        }
    }
}

#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped lexicon, index and pack files: the release jobs and make test-rust run it")]
fn build_and_check() {
    let tmp = std::env::temp_dir().join(format!("shanjie-cli-packimg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (lex, packs, lm) = (tmp.join("lexicon"), tmp.join("packs"), root().join("data/lm/bigram.sjlm"));
    links(&root().join("data/lexicon"), &lex);
    links(&root().join("data/packs"), &packs);
    let build = |out: &Path| eval(&["packimg", "build", "--lexicon", s(&lex), "--packs", s(&packs), "--lm", s(&lm), "--out", s(out)]);
    let check = || eval(&["packimg", "check", "--lexicon", s(&lex), "--packs", s(&packs), "--lm", s(&lm)]);
    let quiet = |o: &Output| assert!(!(text(&o.stderr) + &text(&o.stdout)).contains(s(&tmp)), "no folder is named: {}", text(&o.stderr));
    let refused = |o: Output, why: &str| {
        let e = text(&o.stderr);
        assert!(o.status.code() == Some(1) && e.contains(why), "{why}: {:?} {e}", o.status.code());
        quiet(&o);
    };
    let ok = |o: Output| {
        assert!(o.status.success(), "{}", text(&o.stderr));
        quiet(&o);
        text(&o.stderr)
    };

    refused(build(&tmp.join("early.sjpk")), "no lexicon-core.sjlx");
    let (sjlx, sjpi, sjpk) = (lex.join("lexicon-core.sjlx"), lex.join("predidx-core.sjpi"), lex.join("packs-default.sjpk"));
    assert!(eval(&["lexbin", "build", "--lexicon", s(&lex), "--out", s(&sjlx)]).status.success());
    refused(build(&tmp.join("early.sjpk")), "no predidx-core.sjpi");
    assert!(eval(&["predidx", "build", "--lexicon", s(&lex), "--lm", s(&lm), "--out", s(&sjpi)]).status.success());

    refused(check(), "Missing");
    ok(build(&sjpk));
    let again = tmp.join("again.sjpk");
    ok(build(&again));
    assert!(std::fs::read(&sjpk).unwrap() == std::fs::read(&again).unwrap(), "two builds, the same bytes");
    assert!(ok(check()).contains("packimg: source=mmap"));
    // Over an input, by its own name or by a link to it.
    let before = std::fs::read(&sjlx).unwrap();
    refused(build(&sjlx), "one of the input files");
    let link = tmp.join("link.sjpk");
    std::os::unix::fs::symlink(&sjlx, &link).unwrap();
    refused(build(&link), "one of the input files");
    assert!(std::fs::read(&sjlx).unwrap() == before);
    // A folder that can be entered and not listed: the output could be one of its files. (Whoever may list any folder is not held up by the mode.)
    use std::os::unix::fs::PermissionsExt;
    let mode = |m: u32| std::fs::set_permissions(&packs, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o300);
    let unlisted = std::fs::read_dir(&packs).is_err().then(|| build(&packs.join("it-add.tsv")));
    mode(0o755); // before anything can fail: nobody can remove a folder of that mode
    if let Some(o) = unlisted {
        refused(o, "an input folder cannot be listed");
    }
    for name in ["private-name", "write", "a (b) c"] {
        let nowhere = build(&tmp.join("no-such-folder").join(name));
        assert_eq!(text(&nowhere.stderr).trim(), "error: packimg: cannot write packs-default.sjpk (NotFound)", "--out {name}");
        refused(nowhere, "NotFound");
    }
    refused(build(&tmp.join("..")), "--out has no file name");
    // Over a side file of the model, which the build reads: a folder of copies, so that nothing of the checkout is at stake.
    let models = tmp.join("lm");
    std::fs::create_dir_all(&models).unwrap();
    for f in ["bigram.sjlm", "kn.sjkn", "classes.sjc", "trigram.sjt3"] {
        std::fs::copy(lm.with_file_name(f), models.join(f)).unwrap();
    }
    for f in ["kn.sjkn", "classes.sjc", "trigram.sjt3"] {
        let (side, before) = (models.join(f), std::fs::read(models.join(f)).unwrap());
        refused(eval(&["packimg", "build", "--lexicon", s(&lex), "--packs", s(&packs), "--lm", s(&models.join("bigram.sjlm")), "--out", s(&side)]), "one of the input files");
        assert!(std::fs::read(&side).unwrap() == before, "{f}");
    }
    // Over an older output in the model's folder, which is none of the inputs.
    for old in [models.join("packs-default.sjpk"), models.join("custom.sjpk"), lex.join("custom.sjpk")] {
        for _ in 0..2 {
            ok(eval(&["packimg", "build", "--lexicon", s(&lex), "--packs", s(&packs), "--lm", s(&models.join("bigram.sjlm")), "--out", s(&old)]));
        }
        assert!(std::fs::read(&old).unwrap() == std::fs::read(&sjpk).unwrap());
        std::fs::remove_file(&old).unwrap();
    }

    // The replay: the file by name says so, and with other packs or another file it does not run.
    let rows = tmp.join("rows.txt");
    std::fs::write(&rows, std::fs::read_to_string(root().join("eval/bench/suite-v1/typing76.txt")).unwrap().lines().take(4).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    let replay = |image: Option<&Path>, more: &[&str]| {
        let mut a = vec!["--rows", s(&rows), "--no-tinylm", "--lexicon-bin", s(&sjlx), "--predidx-bin", s(&sjpi)];
        a.extend(image.iter().flat_map(|p| ["--packimg-bin", s(p)]));
        a.extend(more);
        run(env!("CARGO_BIN_EXE_shanjie-replay"), &a)
    };
    let (with, without) = (replay(Some(&sjpk), &[]), replay(None, &[]));
    assert!(text(&with.stderr).contains("packimg: source=mmap") && text(&without.stderr).contains("packimg: source=text"));
    assert!(with.status.success() && !with.stdout.is_empty() && with.stdout == without.stdout);
    refused(replay(Some(&sjpk), &["--packs", "acg"]), "Mask");
    refused(replay(Some(&sjpk), &["--packs", "none"]), "Mask");
    refused(replay(Some(&rows), &[]), "Magic");
    refused(replay(Some(&sjlx), &[]), "Size");
    refused(eval(&["--packimg-bin", s(&sjpk), "--rows", s(&rows)]), "--packimg-bin is only read by");

    // One byte of a pack; then the same file cut.
    let acg = packs.join("acg-add.tsv");
    let mut b = std::fs::read(&acg).unwrap();
    std::fs::remove_file(&acg).unwrap();
    let at = b.iter().position(|c| *c == b'-').unwrap();
    b[at] = b'_';
    std::fs::write(&acg, &b).unwrap();
    refused(check(), "PackFile");
    std::fs::remove_file(&acg).unwrap();
    refused(check(), "PackFile");
    links(&root().join("data/packs"), &tmp.join("again"));
    std::fs::rename(tmp.join("again/acg-add.tsv"), &acg).unwrap();
    ok(check());
    let whole = std::fs::read(&sjpk).unwrap();
    std::fs::write(&sjpk, &whole[..whole.len() / 2]).unwrap();
    refused(check(), "Layout");
    std::fs::remove_dir_all(&tmp).unwrap();
}
