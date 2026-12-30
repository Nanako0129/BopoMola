//! docs/spec/load-derived-binary.md §5: `shanjie-eval loadderived build` writes the same bytes twice, not over an input, and only from texts the lexicon file
//! was built from and boost tables whose every row is there; `loadderived check` is what the three platforms' packaging asks, so it must see a folder without
//! the file, a text that changed and a table with a row of no file even when the file vouches for it, and say which. Nothing they print names a folder.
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
fn eval(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(args).output().unwrap()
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

/// `path` as a file of its own with these bytes, not a link into the checkout.
fn put(path: &Path, bytes: &[u8]) {
    let _ = std::fs::remove_file(path);
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn an_unknown_argument_is_not_repeated() {
    for which in ["build", "check"] {
        let o = eval(&["loadderived", which, "/some/folder"]);
        let said = text(&o.stderr) + &text(&o.stdout);
        assert!(o.status.code() == Some(1) && said.contains("unknown argument; usage: ") && !said.contains("/some/folder"), "{which}: {said}");
    }
}

#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped lexicon and index files: the release jobs and make test-rust run it")]
fn build_and_check() {
    let tmp = std::env::temp_dir().join(format!("shanjie-cli-loadderived-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (lex, packs, lm) = (tmp.join("lexicon"), tmp.join("packs"), root().join("data/lm/bigram.sjlm"));
    links(&root().join("data/lexicon"), &lex);
    links(&root().join("data/packs"), &packs);
    let build = |out: &Path| eval(&["loadderived", "build", "--lexicon", s(&lex), "--packs", s(&packs), "--out", s(out)]);
    let check = || eval(&["loadderived", "check", "--lexicon", s(&lex), "--packs", s(&packs), "--lm", s(&lm), "--exact"]);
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

    refused(build(&tmp.join("early.sjld")), "no lexicon-core.sjlx");
    let (sjlx, sjpi, sjld) = (lex.join("lexicon-core.sjlx"), lex.join("predidx-core.sjpi"), lex.join("load-derived.sjld"));
    assert!(eval(&["lexbin", "build", "--lexicon", s(&lex), "--out", s(&sjlx)]).status.success());
    assert!(eval(&["predidx", "build", "--lexicon", s(&lex), "--lm", s(&lm), "--out", s(&sjpi)]).status.success());
    refused(check(), "reading: source=text");
    ok(build(&sjld));
    let good = std::fs::read(&sjld).unwrap();
    let again = tmp.join("again.sjld");
    ok(build(&again));
    assert!(good == std::fs::read(&again).unwrap(), "two builds, the same bytes");
    ok(build(&sjld));
    let said = ok(check());
    assert!(said.lines().filter(|l| l.contains("reading=file word-boost=file") && l.contains("differing_bits=0") && l.contains("keys=same")).count() == 3, "{said}");

    // Over an input, by its own name or by a link to it.
    let before = std::fs::read(&sjlx).unwrap();
    refused(build(&sjlx), "one of the input files");
    let link = tmp.join("link.sjld");
    std::os::unix::fs::symlink(packs.join("medical-boost.tsv"), &link).unwrap();
    refused(build(&link), "one of the input files");
    assert!(std::fs::read(&sjlx).unwrap() == before);

    // A folder that can be entered and not listed: the output could be one of its files. (Whoever may list any folder is not held up by the mode.)
    use std::os::unix::fs::PermissionsExt;
    let mode = |m: u32| std::fs::set_permissions(&packs, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o300);
    let unlisted = std::fs::read_dir(&packs).is_err().then(|| build(&packs.join("medical-boost.tsv")));
    mode(0o755); // before anything can fail: nobody can remove a folder of that mode
    if let Some(o) = unlisted {
        refused(o, "an input folder cannot be listed");
    }
    for name in ["private-name", "write", "a (b) c"] {
        let nowhere = build(&tmp.join("no-such-folder").join(name));
        assert_eq!(text(&nowhere.stderr).trim(), "error: loadderived: cannot write load-derived.sjld (NotFound)", "--out {name}");
        refused(nowhere, "NotFound");
    }
    refused(build(&tmp.join("..")), "--out has no file name");

    // A text of the same length that differs in a note only: no table changes, so nothing but the hash of the source can tell.
    let base = lex.join("bopomola-data.txt");
    let whole = std::fs::read(&base).unwrap();
    assert_eq!(whole[0], b'#', "premise: the first line is a note");
    let mut other = whole.clone();
    other[1] = b'~';
    put(&base, &other);
    refused(build(&tmp.join("other.sjld")), "bopomola-data.txt");
    refused(check(), "bopomola-data.txt");
    put(&base, &whole);
    ok(check());

    // A boost table with a row of no file: the builder refuses it, and the check does although the file says the table was looked up.
    let boost = packs.join("medical-boost.tsv");
    let table = std::fs::read(&boost).unwrap();
    let bad = [&table[..], "龘龘\tㄅㄚ ㄅㄚ\tbase\ta word of no file\n".as_bytes()].concat();
    put(&boost, &bad);
    refused(build(&tmp.join("other.sjld")), "medical-boost.tsv");
    let (old, new) = (core::eval::sha256(&table), core::eval::sha256(&bad));
    let mut vouch = good.clone();
    let at = vouch.windows(32).position(|w| w == old).expect("the file has the table's hash");
    vouch[at..at + 32].copy_from_slice(&new);
    vouch[1528..1560].fill(0);
    let hash = core::eval::sha256(&vouch);
    vouch[1528..1560].copy_from_slice(&hash);
    put(&sjld, &vouch);
    refused(check(), "medical-boost.tsv");
    put(&boost, &table);
    put(&sjld, &good);
    ok(check());

    // A pack's table that is good but not the one the file knows: an engine takes it, the packaging does not.
    put(&boost, &[&table[..], b"# a note\n"].concat());
    refused(check(), "word-boost: source=mixed");
    put(&boost, &table);
    put(&sjld, &good[..good.len() - 1]);
    refused(check(), "bad load-derived.sjld (Layout)");
    refused(eval(&["packimg", "check", "--lexicon", s(&lex), "--packs", s(&packs), "--lm", s(&lm)]), "bad load-derived.sjld (Layout)");

    // The replay: the file by name, the same answers without it, and no run with a bad one or with none there.
    let rows = tmp.join("rows.txt");
    put(&rows, std::fs::read_to_string(root().join("eval/bench/suite-v1/typing76.txt")).unwrap().lines().take(4).map(|l| format!("{l}\n")).collect::<String>().as_bytes());
    let replay = |file: Option<&Path>| {
        let mut a = vec!["--rows", s(&rows), "--no-tinylm", "--lexicon-bin", s(&sjlx), "--predidx-bin", s(&sjpi)];
        a.extend(file.iter().flat_map(|p| ["--load-derived-bin", s(p)]));
        Command::new(env!("CARGO_BIN_EXE_shanjie-replay")).args(a).output().unwrap()
    };
    let (with, without) = (replay(Some(&again)), replay(None));
    assert!(text(&with.stderr).contains("reading: source=file") && text(&without.stderr).contains("reading: source=text"));
    assert!(with.status.success() && !with.stdout.is_empty() && with.stdout == without.stdout);
    refused(replay(Some(&sjld)), "bad load-derived.sjld (Layout)");
    refused(replay(Some(&tmp.join("none.sjld"))), "file not found");
    let _ = std::fs::remove_dir_all(&tmp);
}
