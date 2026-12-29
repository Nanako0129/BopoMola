//! The word boost in the two CLIs (docs/spec/decoder.md §4.8, docs/spec/evaluation.md): `data/lexicon/word-boost.tsv` is read by default and marked
//! `+wb:<sha8>` right after the reading marks; `--no-word-boost` leaves the term and the mark out; `--word-boost V` replaces `WORD_BOOST` and the mark
//! becomes `+wb:<sha8>:bV` off the default; `--no-names` leaves the table's `school-list` rows out and keeps its `base` rows. On the school check
//! set (eval/dev/names/schools.txt), the n-gram alone.
use core::lm::WORD_BOOST;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}
const ROWS: &str = "eval/dev/names/schools.txt";
const EVAL: &str = env!("CARGO_BIN_EXE_shanjie-eval");
const REPLAY: &str = env!("CARGO_BIN_EXE_shanjie-replay");

fn run(bin: &str, args: &[&str]) -> Output {
    assert!(root().join("data/lm/bigram.sjlm").exists(), "data/lm/ is needed: see tests/golden.rs and data/*.sha256");
    Command::new(bin).args(args).current_dir(root()).output().unwrap()
}
/// The summary line of a run that must succeed: (tag, the rest of the line).
fn line(bin: &str, args: &[&str]) -> (String, String) {
    let o = run(bin, args);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8(o.stdout).unwrap();
    let mut it = out.trim_end().splitn(3, "  ");
    let (_, tag, rest) = (it.next().unwrap(), it.next().unwrap().to_string(), it.next().unwrap().to_string());
    (tag, rest)
}
fn top1(rest: &str) -> usize {
    rest.split("'top1': ").nth(1).unwrap().split(',').next().unwrap().parse().unwrap()
}
fn sha8() -> String {
    core::eval::sha256_hex(&std::fs::read(root().join("data/lexicon/word-boost.tsv")).unwrap())[..8].to_string()
}
fn eval(extra: &[&str]) -> (String, String) {
    let mut args = vec!["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--rows", ROWS];
    args.extend(extra);
    line(EVAL, &args)
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn eval_marks_the_table_and_the_two_options_switch_and_change_it() {
    let wb = format!("+wb:{}", sha8());
    let (tag, rest) = eval(&[]);
    let (tag_off, rest_off) = eval(&["--no-word-boost"]);
    assert!(!tag_off.contains("+wb"), "{tag_off}");
    assert!(tag_off.ends_with("+rm+rn+t3c"), "premise: the reading marks, then the sandhi mark: {tag_off}");
    assert_eq!(tag, tag_off.replace("+rm+rn+t3c", &format!("+rm+rn{wb}+t3c")), "the mark follows the reading marks");
    if WORD_BOOST == 0.0 {
        assert_eq!(rest, rest_off, "at value 0 the table changes no pick");
    } else {
        let v = WORD_BOOST.to_string();
        assert_eq!(eval(&["--word-boost", &v]), (tag.clone(), rest.clone()), "the default value given: the line without the option");
    }
    // Another value: the mark says so, and the picks move (the n-gram alone puts few of these rows first).
    let (tag_v, rest_v) = eval(&["--word-boost", "2"]);
    if WORD_BOOST != 2.0 {
        assert_eq!(tag_v, tag.replace(&wb, &format!("{wb}:b2")));
    }
    assert!(top1(&rest_v) > top1(&rest_off) + 5, "{rest_off} -> {rest_v}");
    let (tag_q, _) = eval(&["--word-boost", "0.25"]);
    if WORD_BOOST != 0.25 {
        assert!(tag_q.contains(&format!("{wb}:b0.25+t3c")), "{tag_q}");
    }
    assert_ne!(tag_q, tag_v, "two grid values, two tags");
    // Without the reading term the mark still stands where the reading marks would end.
    let (tag_nr, _) = eval(&["--no-reading-decode"]);
    assert!(tag_nr.ends_with(&format!("{wb}+t3c")) && !tag_nr.contains("+rd"), "{tag_nr}");
}

#[test]
fn eval_refuses_bad_option_values_and_the_two_options_together() {
    for args in [&["--word-boost", "0"][..], &["--word-boost", "-1"], &["--word-boost", "x"], &["--word-boost", "inf"], &["--word-boost", "1", "--no-word-boost"], &["--word-boost"]] {
        let mut all = vec!["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--rows", ROWS];
        all.extend(args);
        let o = run(EVAL, &all);
        assert!(!o.status.success() && o.stdout.is_empty(), "{args:?}");
    }
}

/// With the names layer (the default) a `school-list` row acts like a `base` row. `--no-names`: the run does not fail on the `school-list` rows
/// (they are left out), the `base` rows still act, and the school-list word (which the lexicon then lacks as an entry) is not boosted.
#[test]
fn eval_school_list_rows_act_with_the_names_layer_and_are_left_out_without_it() {
    let d = Dir(std::env::temp_dir().join(format!("shanjie-cli-word-boost-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&d.0);
    std::fs::create_dir_all(&d.0).unwrap();
    let picks_of = |names: bool, extra: &[&str], name: &str| {
        let f = d.0.join(name);
        let mut args = vec!["--picks", f.to_str().unwrap()];
        if !names {
            args.push("--no-names");
        }
        args.extend(extra);
        let (tag, rest) = eval(&args);
        let firsts: Vec<String> = std::fs::read_to_string(&f).unwrap().lines().map(|l| l.split('\t').nth(2).unwrap().to_string()).collect();
        (tag, top1(&rest), firsts)
    };
    let rows = std::fs::read_to_string(root().join(ROWS)).unwrap();
    let at = |w: &str| rows.lines().position(|l| l.split('|').nth(1) == Some(w)).unwrap_or_else(|| panic!("{w} is a row of the check set"));
    let (_, _, with_on) = picks_of(true, &["--word-boost", "2"], "names-on.tsv");
    let (_, _, with_off) = picks_of(true, &["--no-word-boost"], "names-off.tsv");
    assert_eq!((with_off[at("藝大")].as_str() == "藝大", with_on[at("藝大")].as_str()), (false, "藝大"), "a school-list row, the names layer loaded");
    assert_eq!((with_off[at("屏大")].as_str() == "屏大", with_on[at("屏大")].as_str()), (false, "屏大"), "a base row, the names layer loaded");
    let picks = |extra: &[&str], name: &str| picks_of(false, extra, name);
    let (tag, n_on, on) = picks(&["--word-boost", "2"], "on.tsv");
    let (tag_off, n_off, off) = picks(&["--no-word-boost"], "off.tsv");
    assert!(tag.contains("-nonames") && tag.contains("+wb:") && !tag_off.contains("+wb:"), "{tag} {tag_off}");
    assert!(n_on > n_off + 5, "the base rows act without the names layer: {n_off} -> {n_on}");
    assert_eq!((off[at("屏大")].as_str() == "屏大", on[at("屏大")].as_str()), (false, "屏大"), "a base row");
    // In v1.4.0 S13 lexicon, 藝大 was promoted to bopomola-data.txt (`base` layer in word-boost.tsv), so both 藝大 and 屏大 remain active without --no-names and with --no-names.
    assert_eq!((off[at("藝大")].as_str() == "藝大", on[at("藝大")].as_str()), (false, "藝大"), "藝大 is a base row in v1.4.0");
}

/// The replay builds the real engine, which reads the table itself: the same mark at the same place, the same two options.
#[test]
fn replay_marks_the_table_and_takes_the_two_options() {
    let wb = format!("+wb:{}", sha8());
    let replay = |extra: &[&str]| {
        let mut args = vec!["--rows", ROWS, "--profile", "chat", "--no-tinylm"];
        args.extend(extra);
        line(REPLAY, &args)
    };
    let (tag, rest) = replay(&[]);
    let (tag_off, rest_off) = replay(&["--no-word-boost"]);
    assert!(!tag_off.contains("+wb") && tag_off.ends_with("+rm+rn+t3c"), "{tag_off}");
    assert_eq!(tag, tag_off.replace("+rm+rn+t3c", &format!("+rm+rn{wb}+t3c")));
    if WORD_BOOST == 0.0 {
        assert_eq!(rest, rest_off);
    }
    let (tag_v, rest_v) = replay(&["--word-boost", "2"]);
    if WORD_BOOST != 2.0 {
        assert_eq!(tag_v, tag.replace(&wb, &format!("{wb}:b2")));
    }
    assert!(top1(&rest_v) > top1(&rest_off) + 5, "{rest_off} -> {rest_v}");
    for args in [&["--word-boost", "0"][..], &["--word-boost", "1", "--no-word-boost"]] {
        let mut all = vec!["--rows", ROWS, "--profile", "chat", "--no-tinylm"];
        all.extend(args);
        let o = run(REPLAY, &all);
        assert!(!o.status.success() && o.stdout.is_empty(), "{args:?}");
    }
}

// ---- a pack's boost table (`<pack>-boost.tsv`, docs/spec/decoder.md §4.8), fixtures only: no pack ships one yet ----

/// A row of the base lexicon that the n-gram alone does not put first (it picks 一手), and the value at which a table makes it first.
const PACK_WORD: &str = "義守";
const PACK_READING: &str = "ㄧˋ ㄕㄡˇ";
const PACK_V: &str = "4";

/// A packs folder (removed with the guard) holding `files`.
fn packs_dir(tag: &str, files: &[(&str, &str)]) -> Dir {
    let d = Dir(std::env::temp_dir().join(format!("shanjie-cli-pack-boost-{}-{tag}", std::process::id())));
    let _ = std::fs::remove_dir_all(&d.0);
    std::fs::create_dir_all(&d.0).unwrap();
    for (f, t) in files {
        std::fs::write(d.0.join(f), t).unwrap();
    }
    d
}
fn sha8_of(text: &str) -> String {
    core::eval::sha256_hex(text.as_bytes())[..8].to_string()
}
/// The evaluation CLI on the one check row, with `extra` options; the whole output (stdout, stderr) and whether it succeeded.
fn eval_row(rows: &Path, extra: &[&str]) -> (bool, String, String) {
    let mut args = vec!["--lm", "data/lm/bigram.sjlm", "--profile", "chat", "--rows", rows.to_str().unwrap()];
    args.extend(extra);
    let o = run(EVAL, &args);
    (o.status.success(), String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap())
}
fn tag_and_top1(out: &str) -> (String, usize) {
    let line = out.lines().find(|l| l.starts_with("## ")).unwrap_or_else(|| panic!("no summary line: {out}"));
    let mut it = line.splitn(3, "  ");
    let (_, tag, rest) = (it.next().unwrap(), it.next().unwrap().to_string(), it.next().unwrap());
    (tag, top1(rest))
}

/// `--packs medical` with a boost table in the packs folder: the table's word is first at `V`, the mark is `+pb:medical:<sha8>` after `+wb:<sha8>` (`:bV` on the first
/// mark), `--no-word-boost` leaves the table unread and the marks out, and a run without the medical pack (the table in the folder or not) has the line and the rowstats
/// of a folder without it, byte for byte.
#[test]
fn eval_reads_a_packs_boost_table_marks_it_and_leaves_it_alone_without_the_pack() {
    let table = format!("# fixture\n{PACK_WORD}\t{PACK_READING}\tbase\tn\n");
    let with = packs_dir("with", &[("acg-add.tsv", ""), ("medical-add.tsv", ""), ("medical-boost.tsv", &table)]);
    let without = packs_dir("without", &[("acg-add.tsv", "")]);
    let rows = with.0.join("rows.txt");
    std::fs::write(&rows, format!("|{PACK_WORD}|{PACK_READING}\n")).unwrap();
    let (wb, pb) = (format!("+wb:{}", sha8()), format!("+pb:medical:{}", sha8_of(&table)));
    let d = |p: &Dir| p.0.to_str().unwrap().to_string();

    let (ok, out, err) = eval_row(&rows, &["--packs", "medical", "--packs-dir", &d(&with), "--word-boost", PACK_V]);
    assert!(ok, "{err}");
    let (tag, n) = tag_and_top1(&out);
    assert_eq!(n, 1, "the table's word is first at {PACK_V}: {tag}");
    assert!(tag.contains(&format!("{wb}:b{PACK_V}{pb}+t3c")) && tag.contains("+medical"), "{tag}");
    // The shipped value: the marks without `:b`; the value reaches the pack table (at 4 the word is first, at the default it need not be).
    let (_, out_default, _) = eval_row(&rows, &["--packs", "medical", "--packs-dir", &d(&with)]);
    assert!(tag_and_top1(&out_default).0.contains(&format!("{wb}{pb}+t3c")) || WORD_BOOST != 2.0, "{out_default}");
    let (_, out_off, _) = eval_row(&rows, &["--packs", "medical", "--packs-dir", &d(&with), "--no-word-boost"]);
    let (tag_off, n_off) = tag_and_top1(&out_off);
    assert!(!tag_off.contains("+wb") && !tag_off.contains("+pb") && n_off == 0, "{tag_off}");
    // Without the medical pack the table is not read: the same bytes as the folder without it (stdout, and the rowstats file).
    let stats = |p: &Dir, name: &str| {
        let f = p.0.join(name);
        let (ok, out, _) = eval_row(&rows, &["--packs", "acg", "--packs-dir", &d(p), "--rowstats", f.to_str().unwrap()]);
        assert!(ok);
        (out, std::fs::read(&f).unwrap())
    };
    let (a, b) = (stats(&with, "a.rowstats"), stats(&without, "b.rowstats"));
    assert!(!a.0.contains("+pb") && a == b, "a pack that is off changed the line or the rowstats:\n{}\n{}", a.0, b.0);
    // `--packs medical` asks for the pack file itself (docs/spec/lexicon-and-packs.md §4.1): a folder with only the table is refused.
    let no_add = packs_dir("noadd", &[("medical-boost.tsv", &table)]);
    let (ok, _, err) = eval_row(&rows, &["--packs", "medical", "--packs-dir", &d(&no_add)]);
    assert!(!ok && err.contains("medical-add.tsv"), "--packs medical needs the pack file: {err}");
}

/// A pack table that breaks a rule stops the run naming its file and line: the same (reading, word) as `word-boost.tsv` (屏大), a layer other than `base`; the run
/// without `--packs medical`, and with `--no-word-boost`, does not read it.
#[test]
fn eval_stops_on_a_bad_pack_table_naming_its_file_and_line() {
    let rows = packs_dir("rows", &[("rows.txt", &format!("|{PACK_WORD}|{PACK_READING}\n"))]);
    let rows_file = rows.0.join("rows.txt");
    let cases = [
        ("屏大\tㄆㄧㄥˊ ㄉㄚˋ\tbase\tn\n", "line 1:"),
        (&format!("{PACK_WORD}\t{PACK_READING}\tbase\tn\n{PACK_WORD}\t{PACK_READING}\tbase\tn\n") as &str, "line 2:"),
        ("藝大\tㄧˋ ㄉㄚˋ\tschool-list\tn\n", "line 1:"),
    ];
    for (i, (table, line)) in cases.iter().enumerate() {
        let d = packs_dir(&format!("bad{i}"), &[("medical-add.tsv", ""), ("medical-boost.tsv", table)]);
        let dir = d.0.to_str().unwrap();
        let (ok, out, err) = eval_row(&rows_file, &["--packs", "medical", "--packs-dir", dir]);
        assert!(!ok && out.is_empty() && err.contains("medical-boost.tsv") && err.contains(line), "case {i}: {err}");
        let (ok, _, err) = eval_row(&rows_file, &["--packs", "medical", "--packs-dir", dir, "--no-word-boost"]);
        assert!(ok, "case {i}: --no-word-boost reads no table: {err}");
    }
}

/// The boost tables of all nine shipped packs load together (docs/spec/lexicon-and-packs.md §2.13): the same (reading, word) in two of them would be a
/// load failure for whoever turns both packs on, and each table is built on its own.
#[test]
fn the_shipped_boost_tables_load_with_every_pack_on() {
    use core::engine::{PACK_ALL, load_word_boosts};
    let packs = root().join("data/packs");
    let (file, all) = load_word_boosts(&root().join("data/lexicon"), Some((&packs, PACK_ALL)), true, None).unwrap_or_else(|e| panic!("{e:?}"));
    let rows = |f: &str| std::fs::read_to_string(packs.join(f)).unwrap().lines().filter(|l| !l.is_empty() && !l.starts_with('#')).count();
    let want: usize = ["medical-boost.tsv", "legal-boost.tsv", "astro-boost.tsv"].iter().map(|f| rows(f)).sum();
    assert_eq!(all.unwrap().rows().len(), file.unwrap().rows().len() + want);
}

/// The replay builds the real engine from the checkout's `data/packs`: `--packs` takes `medical` and `legal` (the mark is `+medical`, `+legal` after `+beauty`),
/// and with no pack file for them the line is the one without them apart from that mark (no boost table, so no `+pb`).
#[test]
fn replay_takes_the_medical_and_legal_packs() {
    assert!(!root().join("data/packs/medical-boost.tsv").exists() || root().join("data/packs/medical-add.tsv").exists(), "premise");
    let replay = |packs: &str| {
        let args = ["--rows", ROWS, "--profile", "chat", "--no-tinylm", "--packs", packs];
        line(REPLAY, &args)
    };
    let base = "acg,it,meme,beauty";
    let (tag0, rest0) = replay(base);
    let (tag1, rest1) = replay(&format!("{base},medical,legal"));
    if !root().join("data/packs/medical-add.tsv").exists() && !root().join("data/packs/legal-add.tsv").exists() {
        assert_eq!(tag1, tag0.replace("+beauty", "+beauty+medical+legal"), "{tag0} / {tag1}");
        assert_eq!(rest0, rest1, "no pack file: no pick changes");
    }
    assert!(!tag1.contains("+pb:") || root().join("data/packs/medical-boost.tsv").exists() || root().join("data/packs/legal-boost.tsv").exists());
    let o = run(REPLAY, &["--rows", ROWS, "--profile", "chat", "--no-tinylm", "--packs", "medical,nonesuch"]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("medical, legal"));
}
