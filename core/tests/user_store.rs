//! `userwords.tsv` (core/src/user_words.rs, core/src/user_store.rs): what is accepted, and that nothing the user added is lost. Temporary
//! directories only. The faults in the middle of a write are unit tests of user_store.rs (they need its test hook); Windows links, owners
//! and security descriptors are in core/tests/user_store_win.rs.

use core::engine::load_lexicon;
use core::user_store::{Added, Refused, UserStore, Why, CORRUPT, FILE, TMP};
use core::user_words::{HEADER, MAX_BYTES, MAX_WORDS};
use core::Lexicon;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::scratch;

#[cfg(unix)]
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lexicon")
}

fn lexicon() -> &'static Lexicon {
    static L: OnceLock<Arc<Lexicon>> = OnceLock::new();
    L.get_or_init(|| load_lexicon(&data()).unwrap())
}

/// (a parent for things outside the store, the store's directory, which does not exist yet)
fn temp() -> (PathBuf, PathBuf) {
    let parent = scratch("user-store");
    fs::create_dir(&parent).unwrap();
    let dir = parent.join("store");
    (parent, dir)
}

/// A store directory whose file holds `bytes`.
fn holding(bytes: &[u8]) -> (PathBuf, PathBuf) {
    let (parent, dir) = temp();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(FILE), bytes).unwrap();
    (parent, dir)
}

fn add(s: &mut UserStore, reading: &str, word: &str) -> Result<Added, Refused> {
    s.add(reading, word, |x| lexicon().has_syllable(x))
}

fn syls(reading: &str) -> Vec<String> {
    reading.split(' ').map(String::from).collect()
}

/// "reading word" of every word, the newest first.
fn all(s: &UserStore) -> Vec<String> {
    s.words().iter().map(|(r, w)| format!("{} {w}", r.join(" "))).collect()
}

/// `n` different words of two characters under one reading, as lines.
fn many(n: usize) -> String {
    (0..n).map(|i| format!("ㄅㄚ ㄅㄚ\t{}{}\n", han(i / 1000), han(i % 1000))).collect()
}

fn han(i: usize) -> char {
    char::from_u32(0x4E00 + i as u32).unwrap()
}

/// What stands at each name of the store: nothing, or the kind of entry and its bytes.
fn look(dir: &Path) -> Vec<Option<(String, Vec<u8>)>> {
    [FILE, TMP, CORRUPT]
        .iter()
        .map(|n| {
            let p = dir.join(n);
            let t = fs::symlink_metadata(&p).ok()?.file_type();
            let bytes = if t.is_file() {
                fs::read(&p).unwrap()
            } else if t.is_symlink() {
                fs::read_link(&p).unwrap().to_str().unwrap().into()
            } else {
                Vec::new()
            };
            Some((format!("{t:?}"), bytes))
        })
        .collect()
}

/// Adding, removing and discarding are refused and leave every entry of the directory as it is.
fn refuses_every_change(dir: &Path, why: Why, what: &str) {
    let before = look(dir);
    let mut s = UserStore::open(dir);
    assert_eq!(s.unavailable(), Some(why), "{what}");
    assert!(s.words().is_empty(), "{what}");
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Err(Refused::Unavailable), "{what}");
    assert_eq!(s.remove(&syls("ㄩㄝˋ ㄒㄧㄣ"), "閱心"), Err(Refused::Unavailable), "{what}");
    assert_eq!(s.discard(s.words().gen(), true, false), Err(Refused::Unavailable), "{what}");
    assert_eq!(s.discard(s.words().gen(), true, true), Err(Refused::Unavailable), "{what}");
    assert!(look(dir) == before, "{what}: something changed on disk");
}

// ---- words and readings ----

#[test]
fn accepts_and_rejects_words() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Ok(Added::New));
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n"));
    let before = fs::read(dir.join(FILE)).unwrap();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Ok(Added::Already));

    let one = |n: usize| vec!["ㄅㄚ"; n].join(" ");
    let rejected: Vec<(String, String)> = [
        ("心", 1),
        ("一二三四五六七八九", 9),
        ("閱\t心", 3),
        ("閱\t心", 2),
        ("閱\r", 2),
        ("閱\n", 2),
        ("閱\u{0085}", 2),
        ("閱\u{2028}", 2),
        ("閱\u{2029}", 2),
        ("閱\u{202E}", 2),
        ("閱\u{2066}", 2),
        ("閱\u{2069}", 2),
        ("閱\u{200E}", 2),
        ("閱\u{061C}", 2),
        ("閱\u{200B}", 2),
        ("閱\u{200D}", 2),
        ("閱\u{FEFF}", 2),
        ("閱\u{FE00}心", 3),
        ("閱\u{FE00}心", 2),
        ("閱\u{E0100}", 2),
        ("閱\u{E000}", 2),
        ("心\u{0301}", 2),
        ("\u{2F00}心", 2),
        ("A心", 2),
        ("１心", 2),
        ("閱，心", 3),
        ("閱 心", 3),
        ("", 1),
        ("", 0),
    ]
    .iter()
    .map(|&(w, n)| (one(n), w.to_string()))
    .collect();
    for (r, w) in rejected {
        assert_eq!(add(&mut s, &r, &w), Err(Refused::Invalid), "{:?}", w.escape_unicode().to_string());
    }
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), before);

    // Counted in characters: eight of them are 16 UTF-16 units and 32 bytes here.
    let long: String = (0..8).map(|i| char::from_u32(0x20000 + i).unwrap()).collect();
    assert_eq!(long.len(), 32);
    assert_eq!(add(&mut s, &one(8), &long), Ok(Added::New));
    assert_eq!(s.words().max_len(), 8);
}

#[test]
fn accepts_and_rejects_readings() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    let long = "ㄅ".repeat(350_000);
    for (r, w) in [
        ("ㄩㄝˋ", "閱心"),
        ("ㄩㄝˋ ㄒㄧㄣ ㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋ  ㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋ  ㄒㄧㄣ", "閱心心"),
        (" ㄩㄝˋ ㄒㄧㄣ", "閱心"),
        (" ㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋ ", "閱心"),
        ("ㄩㄝˋ\tㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋ\u{3000}ㄒㄧㄣ", "閱心"),
        ("ㄅㄅ ㄒㄧㄣ", "閱心"),
        ("ㄧㄒㄣ ㄒㄧㄣ", "閱心"),
        ("ˋㄩㄝ ㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋˋ ㄒㄧㄣ", "閱心"),
        ("ˋ ㄒㄧㄣ", "閱心"),
        // A syllable by its shape that no word of the lexicon has.
        ("ㄅㄨㄥˊ ㄒㄧㄣ", "閱心"),
        ("yue xin", "閱心"),
        ("ㄩㄝˋ\u{202E} ㄒㄧㄣ", "閱心"),
        ("_punct_a ㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋ-ㄒㄧㄣ", "閱心"),
        ("ㄩㄝˋ-ㄒㄧㄣ ㄒㄧㄣ", "閱心"),
        ("", "閱心"),
        (long.as_str(), "閱心"),
    ] {
        assert_eq!(add(&mut s, r, w), Err(Refused::Invalid), "{:?} {w}", r.chars().take(20).collect::<String>());
    }
    assert!(!dir.join(FILE).exists(), "nothing was written");
}

/// What the lexicon knows today decides what can be added, never what is still there after another version or pack set.
#[test]
fn a_loaded_word_does_not_need_the_lexicon() {
    let (_p, dir) = holding(format!("{HEADER}\nㄅㄨㄥˊ ㄒㄧㄣ\t閱心\nㄅㄅ ㄒㄧㄣ\t閱心\n").as_bytes());
    let s = UserStore::open(&dir);
    assert_eq!(all(&s), ["ㄅㄨㄥˊ ㄒㄧㄣ 閱心"]);
    assert_eq!(s.words().kept_lines(), 1);
}

#[test]
fn compat_ideographs_have_one_form() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    let r = "ㄨˋ ㄒㄧㄣ";
    assert_eq!(add(&mut s, r, "\u{FA0C}心"), Ok(Added::New));
    assert_eq!(add(&mut s, r, "\u{5140}心"), Ok(Added::Already), "the same word in the other form");
    assert_eq!(all(&s), [format!("{r} \u{5140}心")]);
    assert_eq!(add(&mut s, r, "\u{F900}心"), Err(Refused::Invalid));
    assert_eq!(add(&mut s, r, "\u{2F800}心"), Err(Refused::Invalid));
    // Ordinary characters that only stand in that block.
    assert_eq!(add(&mut s, r, "\u{FA0E}心"), Ok(Added::New));
    // A file edited by hand can have both forms.
    let (_p, dir) = holding(format!("{HEADER}\n{r}\t\u{FA0C}心\n{r}\t\u{5140}心\n").as_bytes());
    assert_eq!(all(&UserStore::open(&dir)), [format!("{r} \u{5140}心")]);
}

/// A word on the screen can hold any character of the lexicon, so each compatibility ideograph there needs a form it is stored as.
#[test]
fn lexicon_has_no_other_compat_ideograph() {
    let mut found = Vec::new();
    for f in fs::read_dir(data()).unwrap().map(|f| f.unwrap().path()) {
        if f.extension().is_some_and(|e| e == "tsv" || e == "txt") {
            let text = fs::read_to_string(&f).unwrap();
            found.extend(text.chars().filter(|&c| matches!(c as u32, 0xF900..=0xFAFF | 0x2F800..=0x2FA1F)));
        }
    }
    found.sort_unstable();
    found.dedup();
    assert!(!found.is_empty(), "the scan reads the lexicon");
    let refused: Vec<String> = found
        .iter()
        .filter(|&&c| core::user_words::check("ㄅㄚ ㄅㄚ", &format!("{c}心"), |_| true).is_none())
        .map(|c| c.escape_unicode().to_string())
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
}

#[test]
fn the_newest_word_comes_first_and_versions_move() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    let mut versions = vec![s.words().gen()];
    for w in ["閱心", "悅心", "月心"] {
        add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", w).unwrap();
        versions.push(s.words().gen());
    }
    let r = syls("ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(s.words().words(&r).collect::<Vec<_>>(), ["月心", "悅心", "閱心"]);
    assert_eq!(s.remove(&r, "悅心"), Ok(true));
    versions.push(s.words().gen());
    assert_eq!(s.words().words(&r).collect::<Vec<_>>(), ["月心", "閱心"]);
    assert!(s.words().has(&r, "閱心") && !s.words().has(&r, "悅心") && !s.words().has(&syls("ㄩㄝˋ ㄒㄧㄣˋ"), "閱心"));
    let same = s.words().gen();
    assert_eq!(s.remove(&r, "悅心"), Ok(false));
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Ok(Added::Already));
    assert_eq!(s.words().gen(), same, "nothing changed");
    versions.push(UserStore::open(&dir).words().gen());
    let n = versions.len();
    versions.sort_unstable();
    versions.dedup();
    assert_eq!(versions.len(), n);
}

// ---- opening ----

/// The same word under another reading is another entry.
#[test]
fn removing_takes_one_reading() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    add(&mut s, "ㄧㄣˊ ㄏㄤˊ", "銀行").unwrap();
    add(&mut s, "ㄧㄣˊ ㄒㄧㄥˊ", "銀行").unwrap();
    assert_eq!(s.remove(&syls("ㄧㄣˊ ㄏㄤˊ"), "銀行"), Ok(true));
    assert_eq!(all(&s), ["ㄧㄣˊ ㄒㄧㄥˊ 銀行"]);
    assert_eq!(all(&s), all(&UserStore::open(&dir)));
}

#[test]
fn nothing_is_created_before_the_first_word() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    assert_eq!((s.unavailable(), s.words().len(), s.has_corrupt()), (None, 0, false));
    assert_eq!(look(&dir), [None, None, None]);
    assert_eq!(s.remove(&syls("ㄩㄝˋ ㄒㄧㄣ"), "閱心"), Ok(false));
    assert_eq!(look(&dir), [None, None, None]);
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    assert!(!dir.join(TMP).exists());
    #[cfg(unix)]
    {
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(dir.join(FILE)).unwrap().mode() & 0o777, 0o600);
    }
    assert_eq!(all(&UserStore::open(&dir)), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
}

#[test]
fn a_directory_that_is_not_ours_is_refused() {
    let (p, dir) = temp();
    fs::write(p.join("plain"), b"x").unwrap();
    let mut s = UserStore::open(&p.join("plain"));
    assert_eq!(s.unavailable(), Some(Why::Io));
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Err(Refused::Unavailable));
    assert_eq!(s.clear(), Err(Refused::Unavailable));
    #[cfg(unix)]
    {
        fs::create_dir(p.join("real")).unwrap();
        symlink(p.join("real"), &dir).unwrap();
        assert_eq!(UserStore::open(&dir).unavailable(), Some(Why::Io));
        // Owned by root, so for root itself it is a directory of ours, which opening makes private.
        if fs::metadata(&p).unwrap().uid() == 0 {
            eprintln!("not checked as root: a directory of another account");
        } else {
            assert_eq!(UserStore::open(Path::new("/usr")).unavailable(), Some(Why::Owner));
        }
    }
    let _ = dir;
}

/// A store directory `base/usr` of ours with a word and an unused line in its file, and something in the way of it: a plain file, a link, a parent
/// that lets nothing be made, or (`/usr`) the directory of another account.
struct InTheWay {
    parent: PathBuf,
    dir: PathBuf,
    what: &'static str,
}

impl InTheWay {
    fn kinds() -> Vec<&'static str> {
        #[cfg(unix)]
        {
            let (p, _) = temp();
            // For root nothing is another account's, and opening `/usr` would make it private.
            if fs::metadata(&p).unwrap().uid() != 0 && fs::metadata("/usr").unwrap().uid() == 0 {
                return vec!["file", "link", "closed", "owner"];
            }
            eprintln!("not checked as root: a closed parent, a directory of another account");
            vec!["file", "link"]
        }
        #[cfg(not(unix))]
        vec!["file"]
    }

    fn new(what: &'static str) -> InTheWay {
        let (parent, _) = temp();
        let base = parent.join("base");
        fs::create_dir_all(base.join("usr")).unwrap();
        fs::write(base.join("usr").join(FILE), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\nunused\n")).unwrap();
        let mut w = InTheWay { dir: base.join("usr"), parent, what: "" };
        w.put(what);
        w
    }

    fn why(&self) -> Why {
        if self.what == "owner" { Why::Owner } else { Why::Io }
    }

    /// Where the good one is meanwhile.
    fn good(&self) -> PathBuf {
        self.parent.join(if self.what == "owner" { "mine/usr" } else { "good" })
    }

    fn put(&mut self, what: &'static str) {
        self.what = what;
        if what == "owner" {
            fs::rename(self.parent.join("base"), self.parent.join("mine")).unwrap();
        } else {
            fs::rename(&self.dir, self.good()).unwrap();
        }
        match what {
            "file" => fs::write(&self.dir, b"x").unwrap(),
            #[cfg(unix)]
            "link" => symlink(self.good(), &self.dir).unwrap(),
            #[cfg(unix)]
            "closed" => fs::set_permissions(self.parent.join("base"), fs::Permissions::from_mode(0o500)).unwrap(),
            #[cfg(unix)]
            "owner" => symlink("/", self.parent.join("base")).unwrap(),
            _ => unreachable!(),
        }
    }

    fn put_right(&mut self) {
        match self.what {
            "file" | "link" => fs::remove_file(&self.dir).unwrap(),
            #[cfg(unix)]
            "closed" => fs::set_permissions(self.parent.join("base"), fs::Permissions::from_mode(0o700)).unwrap(),
            #[cfg(unix)]
            "owner" => {
                fs::remove_file(self.parent.join("base")).unwrap();
                fs::rename(self.parent.join("mine"), self.parent.join("base")).unwrap();
                return;
            }
            _ => unreachable!(),
        }
        fs::rename(self.good(), &self.dir).unwrap();
    }
}

type Try = fn(&mut UserStore) -> Result<(), Refused>;
/// What the user can do with the list: read the file again (the settings do it with a version that no list has), add, remove, clear.
const TRIES: [(&str, Try); 4] = [
    ("again", |s| s.discard(0, true, false)),
    ("add", |s| add(s, "ㄩㄝˋ ㄒㄧㄣ", "悅心").map(|_| ())),
    ("remove", |s| s.suspend("ㄩㄝˋ ㄒㄧㄣ", "閱心").and_then(|(r, w)| s.remove(&r, &w)).map(|_| ())),
    ("clear", UserStore::clear),
];

/// A directory that could not be used is tried again with each of them, and with nothing else: once it is put right, one is enough.
#[test]
fn a_directory_that_was_put_right_is_used() {
    for what in InTheWay::kinds() {
        for (name, op) in TRIES {
            let mut w = InTheWay::new(what);
            let mut s = UserStore::open(&w.dir);
            let shown = s.words().gen();
            let good = look(&w.good());
            for (other, op) in TRIES {
                assert_eq!(op(&mut s), Err(Refused::Unavailable), "{what}, {other}");
                assert_eq!((s.unavailable(), s.words().len(), s.words().gen()), (Some(w.why()), 0, shown), "{what}, {other}: as before");
                assert!(look(&w.good()) == good && !s.has_corrupt(), "{what}, {other}: something changed on disk");
            }
            w.put_right();
            #[cfg(unix)]
            fs::set_permissions(&w.dir, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!((s.unavailable(), s.words().len(), s.has_corrupt()), (Some(w.why()), 0, false), "{what}: reading does not try");
            let done = op(&mut s);
            assert_eq!(done, if name == "again" { Err(Refused::Stale) } else { Ok(()) }, "{what}, {name}");
            assert_eq!(s.unavailable(), None, "{what}, {name}");
            assert_ne!(s.words().gen(), shown, "{what}, {name}: another list");
            let (words, lines): (&[&str], &str) = match name {
                "again" => (&["ㄩㄝˋ ㄒㄧㄣ 閱心"], "ㄩㄝˋ ㄒㄧㄣ\t閱心\nunused\n"),
                "add" => (&["ㄩㄝˋ ㄒㄧㄣ 悅心", "ㄩㄝˋ ㄒㄧㄣ 閱心"], "ㄩㄝˋ ㄒㄧㄣ\t閱心\nㄩㄝˋ ㄒㄧㄣ\t悅心\nunused\n"),
                "remove" => (&[], "unused\n"),
                _ => (&[], ""),
            };
            assert_eq!(all(&s), words, "{what}, {name}");
            let file = fs::read_to_string(w.dir.join(FILE)).ok();
            assert_eq!(file, (name != "clear").then(|| format!("{HEADER}\n{lines}")), "{what}, {name}");
            #[cfg(unix)]
            assert_eq!(fs::metadata(&w.dir).unwrap().mode() & 0o777, 0o700, "{what}, {name}: private, as after the first opening");
            // And it goes on from there.
            assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱新"), Ok(Added::New), "{what}, {name}");
            assert!(all(&UserStore::open(&w.dir)) == all(&s), "{what}, {name}");
        }
    }
}

/// The reason is the one of now, also when it is another one than before; and what is in the directory is looked at as at the first opening.
#[test]
fn a_directory_that_is_tried_again_says_what_is_wrong_now() {
    for (name, op) in TRIES {
        let kinds = InTheWay::kinds();
        let mut w = InTheWay::new(kinds[0]);
        let mut s = UserStore::open(&w.dir);
        let shown = s.words().gen();
        for &what in kinds.iter().skip(1).chain([&kinds[0]]) {
            w.put_right();
            w.put(what);
            assert_eq!((op(&mut s), s.unavailable(), s.words().gen()), (Err(Refused::Unavailable), Some(w.why()), shown), "{name}, {what}");
        }
        // Usable, with a file in it that is not: of a later version, broken, broken with an older broken one, left half written.
        for (file, corrupt, why) in [("#shanjie-userwords v2\n", false, Some(Why::Newer)), ("no header\n", false, None), ("no header\n", true, Some(Why::CorruptKept))] {
            let mut w = InTheWay::new(kinds[0]);
            let mut s = UserStore::open(&w.dir);
            let shown = s.words().gen();
            w.put_right();
            fs::write(w.dir.join(FILE), file).unwrap();
            fs::write(w.dir.join(TMP), b"t").unwrap();
            if corrupt {
                fs::write(w.dir.join(CORRUPT), b"older").unwrap();
            }
            let done = op(&mut s);
            assert_ne!(s.words().gen(), shown, "{name}, {file:?}");
            if name == "clear" {
                assert_eq!((done, s.unavailable(), look(&w.dir)), (Ok(()), None, vec![None, None, None]), "{file:?}");
                continue;
            }
            assert_eq!(s.unavailable(), why, "{name}, {file:?}, {corrupt}");
            assert_eq!(done == Err(Refused::Unavailable), why.is_some(), "{name}, {file:?}, {corrupt}");
            assert_eq!(w.dir.join(TMP).exists(), why.is_some(), "{name}, {file:?}, {corrupt}");
            let set_aside = fs::read_to_string(w.dir.join(CORRUPT)).ok();
            assert_eq!(set_aside.as_deref(), if corrupt { Some("older") } else { why.is_none().then_some(file) }, "{name}, {file:?}");
            assert_eq!(all(&s).len(), usize::from(name == "add" && why.is_none()), "{name}, {file:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn links_fifo_and_foreign_files_are_never_written() {
    let body = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n");
    let (p, dir) = temp();
    fs::create_dir(&dir).unwrap();
    let target = p.join("target");
    fs::write(&target, &body).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    let file = dir.join(FILE);

    symlink(&target, &file).unwrap();
    refuses_every_change(&dir, Why::Link, "symbolic link");
    fs::remove_file(&file).unwrap();

    symlink(p.join("nowhere"), &file).unwrap();
    refuses_every_change(&dir, Why::Link, "dangling symbolic link");
    assert!(!p.join("nowhere").exists());
    fs::remove_file(&file).unwrap();

    fs::hard_link(&target, &file).unwrap();
    refuses_every_change(&dir, Why::Link, "hard link");
    assert_eq!(fs::metadata(&target).unwrap().nlink(), 2, "still the same file");
    fs::remove_file(&file).unwrap();

    fs::create_dir(&file).unwrap();
    refuses_every_change(&dir, Why::Link, "directory");
    fs::remove_dir(&file).unwrap();

    assert!(std::process::Command::new("/usr/bin/mkfifo").arg(&file).status().unwrap().success());
    // Opening a FIFO waits for a writer unless it is told not to.
    let (tx, rx) = std::sync::mpsc::channel();
    let d = dir.clone();
    std::thread::spawn(move || {
        refuses_every_change(&d, Why::Link, "FIFO");
        let _ = tx.send(());
    });
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("blocked or failed on a FIFO");

    assert_eq!(fs::read_to_string(&target).unwrap(), body);
    assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o644);
}

#[test]
fn bom_and_crlf_load_and_rewrite_as_lf() {
    for text in [
        format!("\u{FEFF}{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n"),
        format!("{HEADER}\r\nㄩㄝˋ ㄒㄧㄣ\t閱心\r\n"),
        format!("\u{FEFF}{HEADER}\r\n\r\nㄩㄝˋ ㄒㄧㄣ\t閱心\r\n\r\n"),
        format!("{HEADER}\n\nㄩㄝˋ ㄒㄧㄣ\t閱心\nㄩㄝˋ ㄒㄧㄣ\t閱心"),
    ] {
        let (_p, dir) = holding(text.as_bytes());
        let mut s = UserStore::open(&dir);
        assert_eq!((s.unavailable(), s.words().kept_lines()), (None, 0));
        assert_eq!(all(&s), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
        assert_eq!(fs::read(dir.join(FILE)).unwrap(), text.as_bytes(), "opening writes nothing");
        add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心").unwrap();
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\nㄩㄝˋ ㄒㄧㄣ\t悅心\n"));
    }
    let (_p, dir) = holding(HEADER.as_bytes());
    assert_eq!(UserStore::open(&dir).unavailable(), None, "a header without its newline");
}

#[test]
fn newer_header_is_left_alone() {
    let large = format!("#shanjie-userwords v2\n{}", "x\n".repeat(MAX_BYTES as usize / 2));
    for text in [
        "#shanjie-userwords v2\nnew\tformat\n",
        "#shanjie-userwords v2\r\n",
        "#shanjie-userwords v99999999999999999999\n",
        "#shanjie-userwords v10",
        large.as_str(),
    ] {
        let (_p, dir) = holding(text.as_bytes());
        refuses_every_change(&dir, Why::Newer, &text[..22]);
        let mut s = UserStore::open(&dir);
        assert_eq!(s.discard(s.words().gen(), false, true), Err(Refused::Unavailable));
        assert_eq!(fs::read(dir.join(FILE)).unwrap(), text.as_bytes());
        assert!(!dir.join(CORRUPT).exists());
    }
}

#[test]
fn bad_header_is_set_aside_once() {
    let short = &HEADER[..HEADER.len() - 1];
    for text in ["", "\n", "#shanjie-userwords v1x\n", "#shanjie-userwords v1 \n", short, &HEADER[1..], "\u{FEFF}\u{FEFF}#shanjie-userwords v1\n", "#shanjie-learning v1\n"] {
        let (_p, dir) = holding(text.as_bytes());
        let mut s = UserStore::open(&dir);
        assert_eq!((s.unavailable(), s.words().len(), s.has_corrupt()), (None, 0, true), "{text:?}");
        assert_eq!(fs::read(dir.join(CORRUPT)).unwrap(), text.as_bytes());
        assert!(!dir.join(FILE).exists());
        #[cfg(unix)]
        assert_eq!(fs::metadata(dir.join(CORRUPT)).unwrap().mode() & 0o777, 0o600);
        add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
        assert_eq!(all(&UserStore::open(&dir)), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
        assert_eq!(fs::read(dir.join(CORRUPT)).unwrap(), text.as_bytes(), "still there for the user to look at");
    }
}

#[test]
fn bad_file_with_a_kept_corrupt_is_unavailable() {
    let (_p, dir) = holding(b"second broken file");
    fs::write(dir.join(CORRUPT), b"first broken file").unwrap();
    refuses_every_change(&dir, Why::CorruptKept, "two broken files");
    // Discarding the older one is the way out: the other takes its place.
    let mut s = UserStore::open(&dir);
    assert_eq!(s.discard(s.words().gen().wrapping_add(1), false, true), Err(Refused::Stale));
    assert_eq!(s.discard(s.words().gen(), false, true), Ok(()));
    assert_eq!((s.unavailable(), s.has_corrupt()), (None, true));
    assert_eq!(fs::read(dir.join(CORRUPT)).unwrap(), b"second broken file");
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    assert_eq!(s.discard(s.words().gen(), false, true), Ok(()));
    assert_eq!((all(&s), s.has_corrupt()), (vec!["ㄩㄝˋ ㄒㄧㄣ 閱心".to_string()], false), "the words are not what was discarded");
    assert_eq!(all(&UserStore::open(&dir)), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
}

/// The version a caller hands back is that of the list. The broken file that was set aside has none: what stands there is deleted, whether or not it is
/// the one the user was told of. A list that cannot be read any more is not a changed one.
#[test]
fn the_version_speaks_for_the_list_alone() {
    let good = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\nunused\n");
    for (what, change, result) in [
        ("nothing", None, Ok(())),
        ("another broken file set aside", Some((CORRUPT, "another one".to_string())), Ok(())),
        ("the list", Some((FILE, format!("{good}ㄩㄝˋ ㄒㄧㄣ\t悅心\n"))), Err(Refused::Stale)),
        ("the list, not to be read", Some((FILE, "no header\n".to_string())), Err(Refused::Unavailable)),
        ("the list, by a later version", Some((FILE, "#shanjie-userwords v2\n".to_string())), Err(Refused::Unavailable)),
    ] {
        for kept in [false, true] {
            let (_p, dir) = holding(good.as_bytes());
            fs::write(dir.join(CORRUPT), "a broken one").unwrap();
            let mut s = UserStore::open(&dir);
            let shown = s.words().gen();
            if let Some((name, text)) = &change {
                fs::write(dir.join(name), text).unwrap();
            }
            assert_eq!(s.discard(shown, kept, true), result, "{what}, {kept}");
            assert_eq!(dir.join(CORRUPT).exists(), result.is_err(), "{what}, {kept}");
            assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap().contains("unused"), !(kept && result.is_ok()) && result != Err(Refused::Unavailable), "{what}, {kept}");
        }
    }
}

#[test]
fn leftover_temporary_goes_at_open() {
    let (_p, dir) = holding(format!("{HEADER}\n").as_bytes());
    fs::write(dir.join(TMP), "ㄩㄝˋ ㄒㄧㄣ\t閱心").unwrap();
    UserStore::open(&dir);
    assert!(!dir.join(TMP).exists());
}

// ---- writing ----

#[cfg(unix)]
#[test]
fn a_link_at_the_temporary_is_not_written_through() {
    let (p, dir) = temp();
    let mut s = UserStore::open(&dir);
    fs::write(p.join("victim"), b"keep").unwrap();
    symlink(p.join("victim"), dir.join(TMP)).unwrap();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Ok(Added::New));
    assert_eq!(fs::read(p.join("victim")).unwrap(), b"keep");
    assert!(fs::symlink_metadata(dir.join(FILE)).unwrap().is_file());
}

#[test]
fn a_directory_at_the_temporary_fails_and_changes_nothing() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    fs::create_dir(dir.join(TMP)).unwrap();
    let (before, gen) = (look(&dir), s.words().gen());
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心"), Err(Refused::Failed));
    assert_eq!(s.remove(&syls("ㄩㄝˋ ㄒㄧㄣ"), "閱心"), Err(Refused::Failed));
    assert!(look(&dir) == before);
    assert_eq!((all(&s), s.words().gen()), (vec!["ㄩㄝˋ ㄒㄧㄣ 閱心".to_string()], gen));
    fs::remove_dir(dir.join(TMP)).unwrap();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心"), Ok(Added::New), "works again once the cause is gone");
}

#[test]
fn kept_lines_survive_byte_for_byte() {
    let kept: [&[u8]; 6] = [
        "ㄅㄚ ㄅㄚ ㄅㄚ ㄅㄚ ㄅㄚ ㄅㄚ ㄅㄚ ㄅㄚ ㄅㄚ\t一二三四五六七八九".as_bytes(),
        b"\xED\xA0\x80 not UTF-8 \xFF",
        "ㄩㄝˋ ㄒㄧㄣ\t閱心\t3".as_bytes(),
        b"trailing cr\r",
        "ㄩㄝˋ\u{202E} ㄒㄧㄣ\t閱心".as_bytes(),
        b"last line without a newline",
    ];
    let mut text = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n").into_bytes();
    text.extend(kept.join(&b'\n'));
    let (_p, dir) = holding(&text);
    let mut s = UserStore::open(&dir);
    assert_eq!((all(&s), s.words().kept_lines()), (vec!["ㄩㄝˋ ㄒㄧㄣ 閱心".to_string()], 6));
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心").unwrap();
    s.remove(&syls("ㄩㄝˋ ㄒㄧㄣ"), "閱心").unwrap();
    let mut want = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t悅心\n").into_bytes();
    want.extend(kept.join(&b'\n'));
    want.push(b'\n');
    assert!(fs::read(dir.join(FILE)).unwrap() == want);
    assert_eq!(s.words().kept_lines(), 6);
    // Discarded, they do not come back with a later write.
    fs::write(dir.join(CORRUPT), b"c").unwrap();
    assert_eq!(s.discard(s.words().gen(), true, true), Ok(()));
    assert!(!s.has_corrupt());
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t悅心\nㄩㄝˋ ㄒㄧㄣ\t閱心\n"));
}

#[test]
fn exactly_one_mebibyte_loads() {
    let start = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n");
    let full = |n: usize| [start.as_bytes(), &vec![b'x'; n - start.len()]].concat();
    let (_p, dir) = holding(&full(MAX_BYTES as usize));
    assert_eq!(all(&UserStore::open(&dir)), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
    let over = full(MAX_BYTES as usize + 1);
    let (_p, dir) = holding(&over);
    let s = UserStore::open(&dir);
    assert_eq!((s.unavailable(), s.words().len()), (None, 0));
    assert!(fs::read(dir.join(CORRUPT)).unwrap() == over, "set aside whole");
}

#[test]
fn a_write_over_the_cap_changes_nothing() {
    let start = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n");
    let line = "ㄩㄝˋ ㄒㄧㄣ\t悅心\n".len();
    // One byte short of what one more word needs (the line at the end gets its newline back).
    let text = [start.as_bytes(), &vec![b'x'; MAX_BYTES as usize - start.len() - line]].concat();
    let (_p, dir) = holding(&text);
    let mut s = UserStore::open(&dir);
    let gen = s.words().gen();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心"), Err(Refused::Full));
    assert!(fs::read(dir.join(FILE)).unwrap() == text);
    assert_eq!(s.words().gen(), gen);
    assert_eq!(all(&UserStore::open(&dir)), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
    // One byte less, and it fits exactly.
    fs::write(dir.join(FILE), &text[..text.len() - 1]).unwrap();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心"), Ok(Added::New));
    assert_eq!(fs::metadata(dir.join(FILE)).unwrap().len(), MAX_BYTES);
    assert_eq!(UserStore::open(&dir).words().len(), 2);
}

#[test]
fn five_thousand_and_one_words() {
    let (_p, dir) = holding(format!("{HEADER}\n{}", many(MAX_WORDS + 1)).as_bytes());
    let mut s = UserStore::open(&dir);
    assert_eq!((s.words().len(), s.words().kept_lines()), (MAX_WORDS, 1));
    let before = fs::read(dir.join(FILE)).unwrap();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Err(Refused::Full));
    assert_eq!(add(&mut s, "ㄅㄚ ㄅㄚ", &format!("{}{}", han(0), han(0))), Ok(Added::Already), "said before full");
    assert!(fs::read(dir.join(FILE)).unwrap() == before);
    // The one that had no place is used as soon as there is one, as it would be after opening the file again.
    assert_eq!(s.remove(&syls("ㄅㄚ ㄅㄚ"), &format!("{}{}", han(0), han(7))), Ok(true));
    assert_eq!((s.words().len(), s.words().kept_lines()), (MAX_WORDS, 0));
    assert_eq!(all(&s), all(&UserStore::open(&dir)));
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap().lines().count(), MAX_WORDS + 1);
}

#[test]
fn an_outside_edit_is_merged() {
    let (p, dir) = temp();
    let mut s = UserStore::open(&dir);
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    // Edited in place.
    let mut text = fs::read_to_string(dir.join(FILE)).unwrap();
    text.push_str("ㄩㄝˋ ㄒㄧㄣ\t悅心\n");
    fs::write(dir.join(FILE), &text).unwrap();
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "月心").unwrap();
    assert_eq!(all(&s), ["ㄩㄝˋ ㄒㄧㄣ 月心", "ㄩㄝˋ ㄒㄧㄣ 悅心", "ㄩㄝˋ ㄒㄧㄣ 閱心"]);
    // Replaced by another file of the same length.
    fs::write(p.join("restored"), text.replace("閱心", "約心").replace("悅心", "越心") + "ㄩㄝˋ ㄒㄧㄣ\t月心\n").unwrap();
    fs::rename(p.join("restored"), dir.join(FILE)).unwrap();
    assert_eq!(s.remove(&syls("ㄩㄝˋ ㄒㄧㄣ"), "月心"), Ok(true));
    assert_eq!(all(&s), ["ㄩㄝˋ ㄒㄧㄣ 越心", "ㄩㄝˋ ㄒㄧㄣ 約心"]);
    assert_eq!(all(&s), all(&UserStore::open(&dir)));
    // A word that is only on disk by now can be removed, and one that is gone there is not found.
    fs::write(dir.join(FILE), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n")).unwrap();
    assert_eq!(s.remove(&syls("ㄩㄝˋ ㄒㄧㄣ"), "越心"), Ok(false));
    assert_eq!(all(&s), ["ㄩㄝˋ ㄒㄧㄣ 閱心"]);
}

/// A sync tool or an editor that leaves the file empty for a moment must not cost the user every word at the next change.
#[test]
fn a_file_that_breaks_while_in_use_costs_nothing() {
    let good = format!("{HEADER}\n{}", many(300));
    let large = format!("{HEADER}\n{}", "x\n".repeat(MAX_BYTES as usize / 2));
    for (bad, why) in [("", Why::Broken), ("#shanjie-userwords v1x\n", Why::Broken), (large.as_str(), Why::Broken), ("#shanjie-userwords v2\n", Why::Newer)] {
        let (_p, dir) = holding(good.as_bytes());
        let mut s = UserStore::open(&dir);
        let (words, gen) = (all(&s), s.words().gen());
        assert_eq!(words.len(), 300);
        fs::write(dir.join(FILE), bad).unwrap();
        for _ in 0..2 {
            assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Err(Refused::Unavailable));
            assert_eq!(s.remove(&syls("ㄅㄚ ㄅㄚ"), &format!("{}{}", han(0), han(7))), Err(Refused::Unavailable));
            assert_eq!(s.discard(gen, true, false), Err(Refused::Unavailable));
            assert_eq!(s.discard(gen, false, true), Err(Refused::Unavailable));
        }
        assert_eq!(s.unavailable(), Some(why));
        assert!(all(&s) == words && s.words().gen() == gen, "the words in use stay");
        assert!(fs::read(dir.join(FILE)).unwrap() == bad.as_bytes());
        assert_eq!((dir.join(CORRUPT).exists(), dir.join(TMP).exists()), (false, false));
        // Put right again, it goes on from what is there.
        fs::write(dir.join(FILE), &good).unwrap();
        assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Ok(Added::New));
        assert_eq!((s.unavailable(), s.words().len()), (None, 301));
    }
}

/// Written over in place with as many bytes, and with the old time put back as some tools do: only the time of the change itself tells.
#[cfg(unix)]
#[test]
fn an_edit_with_the_old_time_is_seen() {
    let (_p, dir) = holding(format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n").as_bytes());
    let mut s = UserStore::open(&dir);
    let file = dir.join(FILE);
    let was = fs::metadata(&file).unwrap();
    // The clock of a file system can stand still for some milliseconds.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(&file, format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t悅心\n")).unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(was.modified().unwrap()).unwrap();
    let now = fs::metadata(&file).unwrap();
    assert_eq!((now.len(), now.modified().unwrap(), now.ino()), (was.len(), was.modified().unwrap(), was.ino()), "premise");
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "月心").unwrap();
    assert_eq!(all(&s), ["ㄩㄝˋ ㄒㄧㄣ 月心", "ㄩㄝˋ ㄒㄧㄣ 悅心"]);
}

#[cfg(unix)]
#[test]
fn a_link_put_in_place_while_in_use_is_not_replaced() {
    let (p, dir) = holding(format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n").as_bytes());
    let mut s = UserStore::open(&dir);
    fs::rename(dir.join(FILE), p.join("moved")).unwrap();
    symlink(p.join("moved"), dir.join(FILE)).unwrap();
    let before = look(&dir);
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心"), Err(Refused::Unavailable));
    assert_eq!((s.unavailable(), all(&s)), (Some(Why::Link), vec!["ㄩㄝˋ ㄒㄧㄣ 閱心".to_string()]));
    assert!(look(&dir) == before);
    assert_eq!(fs::read_to_string(p.join("moved")).unwrap(), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n"));
}

#[test]
fn discarding_needs_the_list_that_was_shown() {
    let start = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\nfirst\n");
    let (_p, dir) = holding(start.as_bytes());
    let mut s = UserStore::open(&dir);
    let shown = s.words().gen();
    let edited = format!("{start}second\n");
    fs::write(dir.join(FILE), &edited).unwrap();
    fs::write(dir.join(CORRUPT), b"c").unwrap();
    for (kept, corrupt) in [(true, false), (true, true), (false, true)] {
        assert_eq!(s.discard(shown, kept, corrupt), Err(Refused::Stale));
    }
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), edited);
    assert!(s.has_corrupt());
    assert_eq!(s.words().kept_lines(), 2, "what a new list shows");
    assert_eq!(s.discard(s.words().gen(), true, false), Ok(()));
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n"));
    assert!(s.has_corrupt(), "asked for separately");
}

#[test]
fn a_file_taken_away_is_not_brought_back() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    fs::remove_file(dir.join(FILE)).unwrap();
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心").unwrap();
    assert_eq!(all(&UserStore::open(&dir)), ["ㄩㄝˋ ㄒㄧㄣ 悅心"]);
}

// ---- clearing ----

#[test]
fn clearing_takes_every_copy() {
    let (_p, dir) = holding(format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\nunused line\n").as_bytes());
    let mut s = UserStore::open(&dir);
    fs::write(dir.join(TMP), b"t").unwrap();
    fs::write(dir.join(CORRUPT), b"c").unwrap();
    assert_eq!(s.clear(), Ok(()));
    assert_eq!(look(&dir), [None, None, None]);
    assert_eq!((s.unavailable(), s.words().len(), s.words().kept_lines()), (None, 0, 0));
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "悅心").unwrap();
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t悅心\n"));
}

#[test]
fn clearing_an_unavailable_file_makes_room() {
    let (_p, dir) = holding(b"#shanjie-userwords v2\n");
    let mut s = UserStore::open(&dir);
    assert_eq!(s.clear(), Ok(()));
    assert_eq!(s.unavailable(), None);
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    #[cfg(unix)]
    {
        let (p, dir) = temp();
        fs::create_dir(&dir).unwrap();
        fs::write(p.join("target"), b"keep").unwrap();
        symlink(p.join("target"), dir.join(FILE)).unwrap();
        let mut s = UserStore::open(&dir);
        assert_eq!(s.clear(), Ok(()));
        assert_eq!(look(&dir), [None, None, None]);
        assert_eq!(fs::read(p.join("target")).unwrap(), b"keep", "only the link goes");
    }
}

/// What is no file is not deleted, and what cannot be read is not listed.
#[cfg(unix)]
#[test]
fn clearing_leaves_what_is_no_file() {
    let (_p, dir) = holding(format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n").as_bytes());
    let mut s = UserStore::open(&dir);
    fs::remove_file(dir.join(FILE)).unwrap();
    assert!(std::process::Command::new("/usr/bin/mkfifo").arg(dir.join(FILE)).status().unwrap().success());
    assert_eq!(s.clear(), Err(Refused::Failed));
    assert!(!fs::symlink_metadata(dir.join(FILE)).unwrap().is_file(), "still there");
    assert_eq!((s.unavailable(), s.words().len()), (Some(Why::Link), 0));
}

#[test]
fn clearing_reports_what_it_could_not_delete() {
    let (_p, dir) = temp();
    fs::create_dir_all(dir.join(FILE)).unwrap();
    fs::write(dir.join(CORRUPT), b"c").unwrap();
    let mut s = UserStore::open(&dir);
    assert_eq!(s.clear(), Err(Refused::Failed));
    assert!(!dir.join(CORRUPT).exists(), "the rest goes all the same");
    assert_eq!(s.unavailable(), Some(Why::Link), "still nothing to write to");
}

/// A removal in two steps (the engine forgets what was learned in between): after the first the word is in the list and in the file, and is
/// not used.
#[test]
fn a_suspended_word_is_only_listed() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱新").unwrap();
    let file = fs::read(dir.join(FILE)).unwrap();
    let r = syls("ㄩㄝˋ ㄒㄧㄣ");
    let used = |s: &UserStore| s.words().words(&r).map(String::from).collect::<Vec<_>>();
    let gen = s.words().gen();
    assert!(s.suspend("ㄩㄝˋ ㄒㄧㄣ", "閱欣") == Ok((r.clone(), "閱欣".into())), "no such word: nothing to do");
    assert_eq!(s.suspend("ㄩㄝˋ", "閱心").err(), Some(Refused::Invalid));
    assert_eq!(s.words().gen(), gen);
    assert!(s.suspend("ㄩㄝˋ ㄒㄧㄣ", "閱心").is_ok());
    assert_ne!(s.words().gen(), gen, "what was decoded with it is out of date");
    let still = |s: &UserStore| s.words().has(&r, "閱心") && s.words().is_suspended(&r, "閱心") && all(s).len() == s.words().len();
    assert!(used(&s) == ["閱新"] && still(&s) && s.words().len() == 2);
    assert!(fs::read(dir.join(FILE)).unwrap() == file);
    // Also after a write and after an edit from outside.
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "約心").unwrap();
    fs::write(dir.join(FILE), fs::read_to_string(dir.join(FILE)).unwrap() + "ㄩㄝˋ ㄒㄧㄣ\t月心\n").unwrap();
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱新"), Ok(Added::Already));
    assert!(used(&s) == ["月心", "約心", "閱新"] && still(&s));
    // Added again.
    assert_eq!(add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心"), Ok(Added::New));
    assert!(used(&s) == ["月心", "約心", "閱新", "閱心"] && !s.words().is_suspended(&r, "閱心"));
    // Gone, and nothing is left of the mark when the word comes back.
    s.suspend("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    assert_eq!(s.remove(&r, "閱心"), Ok(true));
    assert!(!s.words().has(&r, "閱心") && !s.words().is_suspended(&r, "閱心"));
    add(&mut s, "ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    assert!(!s.words().is_suspended(&r, "閱心"));
}

#[test]
fn import_respects_unavailable_files_and_max_bytes() {
    // 1. Newer version header -> Refused::Unavailable, target untouched.
    let newer = b"#shanjie-userwords v99\n";
    let (_p, dir) = holding(newer);
    let mut s = UserStore::open(&dir);
    assert_eq!(s.import_words("ㄩㄝˋ ㄒㄧㄣ\t閱心\n".as_bytes(), 1, 1, |_| true).err(), Some(Refused::Unavailable));
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), newer);

    // 2. Symlink, hardlink, FIFO -> Refused::Unavailable, target untouched.
    #[cfg(unix)]
    {
        let (p, dir) = temp();
        fs::create_dir(&dir).unwrap();
        let target = p.join("real");
        let orig = format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n");
        fs::write(&target, &orig).unwrap();
        symlink(&target, dir.join(FILE)).unwrap();
        let mut s = UserStore::open(&dir);
        assert_eq!(s.import_words("ㄩㄝˋ ㄒㄧㄣ\t月心\n".as_bytes(), 1, 1, |_| true).err(), Some(Refused::Unavailable));
        assert_eq!(fs::read_to_string(&target).unwrap(), orig);

        let (p2, dir2) = temp();
        fs::create_dir(&dir2).unwrap();
        let target2 = p2.join("real2");
        fs::write(&target2, &orig).unwrap();
        fs::hard_link(&target2, dir2.join(FILE)).unwrap();
        let mut s2 = UserStore::open(&dir2);
        assert_eq!(s2.import_words("ㄩㄝˋ ㄒㄧㄣ\t月心\n".as_bytes(), 1, 1, |_| true).err(), Some(Refused::Unavailable));
        assert_eq!(fs::read_to_string(&target2).unwrap(), orig);

        let (_p3, dir3) = temp();
        fs::create_dir(&dir3).unwrap();
        assert!(std::process::Command::new("/usr/bin/mkfifo").arg(dir3.join(FILE)).status().unwrap().success());
        let mut s3 = UserStore::open(&dir3);
        assert_eq!(s3.import_words("ㄩㄝˋ ㄒㄧㄣ\t月心\n".as_bytes(), 1, 1, |_| true).err(), Some(Refused::Unavailable));
    }

    // 3. MAX_BYTES (incl. existing kept lines) -> fail-closed Refused::Full, zero spillover into kept.
    let kept_len = (core::user_words::MAX_BYTES as usize) - HEADER.len() - 10;
    let mut big = String::from(HEADER);
    big.push('\n');
    big.push_str(&"x".repeat(kept_len));
    big.push('\n');
    let (_p, dir) = holding(big.as_bytes());
    let mut s = UserStore::open(&dir);
    assert_eq!(s.words().kept_lines(), 1);
    let res = s.import_words("ㄩㄝˋ ㄒㄧㄣ\t閱心\n".as_bytes(), 1, 1, |_| true);
    assert_eq!(res.err(), Some(Refused::Full));
    assert_eq!(s.words().kept_lines(), 1);
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), big.as_bytes());
}
