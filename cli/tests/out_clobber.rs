//! docs/spec/lexicon-binary.md §7: no build command of `shanjie-eval` writes over a file it may read, by its name or by a link to it; an older output of
//! the same command is no such file. The folders here hold a few bytes each: the check comes before anything is built, so a build that gets past it
//! fails on them for another reason and leaves them as they are. Also: an argument that is not UTF-8 is an error and not a panic that prints it.
#![cfg(unix)]
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const INPUT: &str = "--out is one of the input files";

struct Dirs {
    top: PathBuf,
    lex: PathBuf,
    packs: PathBuf,
    lm: PathBuf,
}

fn dirs(name: &str) -> Dirs {
    let top = std::env::temp_dir().join(format!("shanjie-cli-clobber-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    let d = Dirs { lex: top.join("lexicon"), packs: top.join("packs"), lm: top.join("lm"), top };
    for (dir, files) in [
        (&d.lex, &["bopomola-data.txt", "overlay-add.tsv", "english.tsv", "digits.tsv"][..]),
        (&d.packs, &["it-add.tsv"][..]),
        (&d.lm, &["bigram.sjlm", "kn.sjkn", "classes.sjc"][..]),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        for f in files {
            std::fs::write(dir.join(f), format!("the bytes of {f}\n")).unwrap();
        }
    }
    d
}

/// Every build command: its name, which folders it reads, the name and the first bytes of its output.
const BUILDS: [(&str, &[&str], &str, &[u8; 8]); 6] = [
    ("lexbin", &["lexicon"], "lexicon-core.sjlx", b"SJLX0001"),
    ("predidx", &["lexicon", "lm"], "predidx-core.sjpi", b"SJPI0001"),
    ("lmidx", &["lm"], "bigram.sjli", b"SJLI0001"),
    ("engauto", &["lexicon"], "english-auto.sjea", b"SJEA0001"),
    ("packimg", &["lexicon", "packs", "lm"], "packs-default.sjpk", b"SJPK0001"),
    ("loadderived", &["lexicon", "packs"], "load-derived.sjld", b"SJLD0001"),
];

fn command(d: &Dirs, cmd: &str, reads: &[&str], out: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shanjie-eval"));
    c.args([cmd, "build", "--out"]).arg(out);
    for r in reads {
        match *r {
            "lexicon" => c.arg("--lexicon").arg(&d.lex),
            "packs" => c.arg("--packs").arg(&d.packs),
            _ => c.arg("--lm").arg(d.lm.join("bigram.sjlm")),
        };
    }
    c
}

fn build(d: &Dirs, cmd: &str, reads: &[&str], out: &Path) -> Output {
    command(d, cmd, reads, out).output().unwrap()
}

fn said(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned() + &String::from_utf8_lossy(&o.stdout)
}

#[test]
fn no_build_writes_over_an_input() {
    let d = dirs("inputs");
    for (cmd, reads, _, _) in BUILDS {
        let mut n = 0;
        for r in reads {
            for f in std::fs::read_dir(d.top.join(r)).unwrap() {
                let f = f.unwrap().path();
                let before = std::fs::read(&f).unwrap();
                let link = d.top.join("link");
                std::os::unix::fs::symlink(&f, &link).unwrap();
                for out in [&f, &link] {
                    let o = build(&d, cmd, reads, out);
                    assert!(o.status.code() == Some(1) && said(&o).contains(&format!("error: {cmd}: {INPUT}")), "{cmd} over {f:?}: {}", said(&o));
                }
                assert!(std::fs::read(&f).unwrap() == before && link.is_symlink(), "{cmd}: {f:?} is as it was");
                std::fs::remove_file(&link).unwrap();
                n += 1;
            }
        }
        assert!(n >= 3, "{cmd}: {n} files");
    }
    std::fs::remove_dir_all(&d.top).unwrap();
}

#[test]
fn an_older_output_is_no_input_and_another_commands_output_is_one() {
    let d = dirs("older");
    for (cmd, reads, own, magic) in BUILDS {
        for r in reads {
            let dir = d.top.join(r);
            // Broken, under its own name; whole, as far as its first bytes say, under another name.
            for (name, bytes) in [(own, &b"cut"[..]), ("custom.bin", &[&magic[..], b" and more"].concat()[..])] {
                let out = dir.join(name);
                std::fs::write(&out, bytes).unwrap();
                let o = build(&d, cmd, reads, &out);
                assert!(o.status.code() == Some(1) && !said(&o).contains(INPUT) && !said(&o).contains("cannot be listed"), "{cmd} over {out:?}: {}", said(&o));
                assert!(std::fs::read(&out).unwrap() == bytes, "{cmd}: a build that fails leaves the older output");
                std::fs::remove_file(&out).unwrap();
            }
            let (_, _, other, other_magic) = BUILDS.into_iter().find(|b| b.0 != cmd).unwrap();
            let out = dir.join(other);
            std::fs::write(&out, other_magic).unwrap();
            let o = build(&d, cmd, reads, &out);
            assert!(o.status.code() == Some(1) && said(&o).contains(INPUT), "{cmd} over {out:?}: {}", said(&o));
            std::fs::remove_file(&out).unwrap();
        }
    }
    std::fs::remove_dir_all(&d.top).unwrap();
}

/// A folder that can be entered and not listed: the output could be one of its files. (Whoever may list any folder is not held up by the mode.)
#[test]
fn a_folder_that_cannot_be_listed_stops_the_build() {
    use std::os::unix::fs::PermissionsExt;
    let d = dirs("unlisted");
    for (cmd, reads, _, _) in BUILDS {
        for r in reads {
            let dir = d.top.join(r);
            let f = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
            let mode = |m: u32| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
            mode(0o300);
            let o = std::fs::read_dir(&dir).is_err().then(|| build(&d, cmd, reads, &f));
            mode(0o755); // before anything can fail: nobody can remove a folder of that mode
            if let Some(o) = o {
                let said = said(&o);
                // The model itself is known without the folder.
                assert!(o.status.code() == Some(1) && (said.contains("an input folder cannot be listed") || f.ends_with("bigram.sjlm") && said.contains(INPUT)), "{cmd}, {r}: {said}");
            }
        }
    }
    std::fs::remove_dir_all(&d.top).unwrap();
}

/// A pipe nobody writes to, in a folder a build reads: the build says so at once and does not wait for its first bytes.
#[test]
fn a_pipe_in_an_input_folder_is_refused_without_reading_it() {
    let d = dirs("pipe");
    for (cmd, reads, _, _) in BUILDS {
        for r in reads {
            let pipe = d.top.join(r).join("pipe");
            assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success(), "mkfifo");
            let mut child = command(&d, cmd, reads, &pipe).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(60);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() > end {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("{cmd}, {r}: it waits for the pipe");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let o = child.wait_with_output().unwrap();
            assert!(o.status.code() == Some(1) && said(&o).contains(INPUT), "{cmd}, {r}: {}", said(&o));
            std::fs::remove_file(&pipe).unwrap();
        }
    }
    std::fs::remove_dir_all(&d.top).unwrap();
}

/// The model is an input whatever it is called and whatever it begins with.
#[test]
fn a_model_that_looks_like_an_older_output_is_still_an_input() {
    let d = dirs("model");
    for (name, bytes) in [("bigram.sjli", &b"a model"[..]), ("other.sjlm", b"SJLI0001 and more")] {
        let lm = d.lm.join(name);
        std::fs::write(&lm, bytes).unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(["lmidx", "build", "--lm"]).arg(&lm).arg("--out").arg(&lm).output().unwrap();
        assert!(o.status.code() == Some(1) && said(&o).contains(INPUT), "{name}: {}", said(&o));
        assert!(std::fs::read(&lm).unwrap() == bytes, "{name}");
    }
    std::fs::remove_dir_all(&d.top).unwrap();
}

/// A model given by its name alone is in the folder the command runs in.
#[test]
fn a_model_without_a_folder_is_in_this_one() {
    let d = dirs("bare");
    let o = Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).current_dir(&d.lm).args(["lmidx", "build", "--lm", "bigram.sjlm", "--out", "kn.sjkn"]).output().unwrap();
    assert!(o.status.code() == Some(1) && said(&o).contains(INPUT), "{}", said(&o));
    std::fs::remove_dir_all(&d.top).unwrap();
}

#[test]
fn an_argument_that_is_not_utf8_is_an_error_and_is_not_printed() {
    for bin in [env!("CARGO_BIN_EXE_shanjie-eval"), env!("CARGO_BIN_EXE_shanjie-replay")] {
        let o = Command::new(bin).arg("--rows").arg(OsStr::from_bytes(b"private-\xff-name")).output().unwrap();
        assert!(o.status.code() == Some(1) && said(&o) == "error: an argument is not valid UTF-8\n", "{bin}: {:?} {}", o.status.code(), said(&o));
    }
}
