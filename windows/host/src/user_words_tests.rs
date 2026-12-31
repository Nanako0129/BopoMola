//! The words the user added, as the settings app asks for them over a connection: against the real core and a folder of the test's own
//! (docs/spec/user-words.md §6). Runs on every platform, like `conn_tests`.
use crate::conn_tests::{of_the_settings_app, plain, session, App, Got, Plan, Token, ABOUT_WORDS, DESKTOP};
use crate::engine::{self, probe, tests::WithUserFiles};
use shanjie_core::ffi::{ShanjieInspectCandidate, ShanjieInspectGroup, ShanjieInspectResult};
use crate::testkit::{check, fail, repo_root, w, Need};
use shanjie_core::user_store::{CORRUPT, FILE};
use shanjie_core::user_words::{stored_form, HEADER};
use shanjie_win_proto::compat::WireVer;
use shanjie_win_proto::user_words::{Button, Seen, Status, UserWords, View, DISCARD_CORRUPT, DISCARD_LINES, DONE, FAILED, PAGE_MAX, STALE, UNAVAILABLE};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::inspect::{self, InspectCandidate, InspectReadingResult};
use shanjie_win_proto::user_words::{
    ImportUserWordsResult, IMPORT_DONE, IMPORT_FULL, IMPORT_INVALID, IMPORT_MAX_BYTES, IMPORT_NOT_NOW, IMPORT_UNAVAILABLE, ROW_BAD_READING, ROW_BAD_WORD, ROW_COLUMNS,
};
use shanjie_win_proto::{ClientMsg, ServerMsg, LEARNING_STATUS_CANNOT_SAVE, MAX_LEN};
use std::collections::BTreeMap;
use std::fs;
use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::Ordering;

fn settings_app() -> Plan {
    Plan { settings_app: true, ..Plan::default() }
}

/// The settings app, connected.
struct Asker(App);

impl Asker {
    fn new() -> Asker {
        Asker(App::open(WireVer::V21, settings_app()))
    }

    fn page(&mut self, offset: u32, limit: u16) -> UserWords {
        match self.0.call(&ClientMsg::ListUserWords { offset, limit }) {
            Some(Got::UserWords(u)) => u,
            _ => fail("a page of the list"),
        }
    }

    fn list(&mut self) -> UserWords {
        self.page(0, PAGE_MAX)
    }

    fn done(&mut self, m: ClientMsg) -> u8 {
        match self.0.call(&m) {
            Some(Got::UserWordsDone(code)) => code,
            _ => fail("what became of a change"),
        }
    }

    fn remove(&mut self, version: u64, index: u32) -> u8 {
        self.done(ClientMsg::RemoveUserWord { version, index })
    }

    fn discard(&mut self, version: u64, what: u8) -> u8 {
        self.done(ClientMsg::DiscardUnreadable { version, what })
    }

    fn clear(&mut self) -> u8 {
        self.done(ClientMsg::ClearUserWords)
    }

    fn import(&mut self, dry_run: bool, text: &str) -> ImportUserWordsResult {
        match self.0.call(&import(dry_run, text)) {
            Some(Got::Import(r)) => r,
            _ => fail("what is in a file"),
        }
    }

    fn inspect(&mut self, query: &str) -> InspectReadingResult {
        match self.0.call(&ClientMsg::InspectReading { query: query.as_bytes().to_vec(), left_ctx: vec![] }) {
            Some(Got::Inspect(r)) => r,
            _ => fail("how a reading is ranked"),
        }
    }
}

fn import(dry_run: bool, text: &str) -> ClientMsg {
    ClientMsg::ImportUserWords { format: 0, col_order: 0, dry_run, data: text.as_bytes().to_vec().into() }
}

fn found<'a>(r: &'a InspectReadingResult, word: &str) -> Option<&'a InspectCandidate> {
    r.groups.iter().flat_map(|g| &g.candidates).find(|c| c.word == w(word))
}

/// (reading, word) of a page.
fn words(u: &UserWords) -> Vec<(String, String)> {
    u.items.iter().map(|i| (String::from_utf16(&i.reading).need("text"), String::from_utf16(&i.word).need("text"))).collect()
}

/// Every file of the folder with its bytes; what cannot be read is there without them.
fn on_disk(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let entries = fs::read_dir(dir).need("the folder").map(|e| e.need("an entry"));
    entries.map(|e| (e.file_name().to_string_lossy().into_owned(), fs::read(e.path()).ok())).collect()
}

fn file<S: AsRef<str>>(lines: &[S]) -> String {
    let mut out = format!("{HEADER}\n");
    for l in lines {
        out.push_str(l.as_ref());
        out.push('\n');
    }
    out
}

const TWO: [&str; 2] = ["ㄩㄝˋ ㄒㄧㄣ\t閱心", "ㄩㄝˋ ㄒㄧㄣ\t閱薪"];

/// Everything the core takes gets through, or one such word would keep the whole list from being shown: the ends of every block of Han characters, those of
/// the compatibility block that stand for themselves, every length of a syllable, and the longest word.
#[test]
fn a_page_takes_every_word_the_core_takes() {
    let own = |c: u32| char::from_u32(c).is_some_and(|c| stored_form(c) == Some(c));
    let ends: Vec<char> = (1..=0x10_FFFF).filter(|&c| own(c) && !(own(c - 1) && own(c + 1))).filter_map(char::from_u32).collect();
    check(ends.len() > 20 && ends.contains(&'\u{3400}') && ends.contains(&'\u{FA0E}') && ends.iter().any(|&c| c > '\u{FFFF}'), "the ends of the blocks");
    let mut lines: Vec<String> = ends.iter().map(|c| format!("ㄧ ㄧ\t{c}{c}")).collect();
    for syllable in ["ㄧ", "ㄧˊ", "ㄅㄚ˙", "ㄒㄧㄣ", "ㄓㄨㄤˋ"] {
        for n in 2..=8 {
            for c in ["二", "𠮷"] {
                lines.push(format!("{}\t{}", vec![syllable; n].join(" "), c.repeat(n)));
            }
        }
    }
    check(lines.len() <= usize::from(PAGE_MAX), "one page");
    let _e = WithUserFiles::new("words-taken", |d| fs::write(d.join(FILE), file(&lines)).unwrap());
    let u = Asker::new().list();
    check(u.status.total as usize == lines.len() && u.status.unreadable == 0, "the core takes them all");
    let got: Vec<String> = words(&u).into_iter().rev().map(|(r, w)| format!("{r}\t{w}")).collect();
    check(got == lines, "and the page has them as they are");
}

#[test]
fn the_pages_make_the_whole_list() {
    let lines: Vec<String> = (0..600).map(|i| format!("ㄧ ㄧ\t{}一", char::from_u32(0x4E01 + i).unwrap())).chain(["not a word".to_owned()]).collect();
    let _e = WithUserFiles::new("words-pages", |d| fs::write(d.join(FILE), file(&lines)).unwrap());
    let mut a = Asker::new();
    let mut all = Vec::new();
    let status = a.list().status;
    check(status == Status { version: status.version, state: 1, reason: 0, total: 600, unreadable: 1, has_corrupt: false }, "what holds for the list");
    for (offset, n) in [(0, 256), (256, 256), (512, 88), (600, 0)] {
        let u = a.page(offset, PAGE_MAX);
        check(u.status == status && u.items.len() == n, &format!("the page from {offset}"));
        all.extend(words(&u));
    }
    let want: Vec<_> = lines[..600].iter().rev().map(|l| l.split_once('\t').unwrap()).map(|(r, w)| (r.to_owned(), w.to_owned())).collect();
    check(all == want, "the word added last comes first");
    check(words(&a.page(599, 1)) == want[599..], "a page of one");
    // No words, whatever the position: only what holds for the list.
    for (offset, limit) in [(u32::MAX, PAGE_MAX), (u32::MAX, 0), (0, 0), (3, 0)] {
        let u = a.page(offset, limit);
        check(u.status == status && u.items.is_empty(), &format!("offset {offset}, limit {limit}"));
    }
}

#[test]
fn a_removal_takes_the_word_that_was_shown() {
    let lines = ["ㄧ ㄧ\t一一", "ㄧ ㄦˋ\t一二", "ㄧ ㄙㄢ\t一三", "ㄧ ㄙˋ\t一四"];
    let mut e = WithUserFiles::new("words-remove", |d| fs::write(d.join(FILE), file(&lines)).unwrap());
    let (dir, mut a) = (e.dir.clone(), Asker::new());
    let shown = a.list();
    // Shown as 四 三 二 一.
    check(a.remove(shown.status.version, 1) == DONE, "removed");
    let now = a.list();
    check(words(&now).iter().map(|w| w.1.as_str()).eq(["一四", "一二", "一一"]), "the second one is gone, and no other");
    check(fs::read_to_string(dir.join(FILE)).unwrap() == file(&[lines[0], lines[1], lines[3]]), "from the file too");

    let before = on_disk(&dir);
    let same = |a: &mut Asker, what: &str| check(on_disk(&dir) == before && a.list().items == now.items, what);
    for index in [3, 256, u32::MAX] {
        check(a.remove(now.status.version, index) == STALE, &format!("there is no word {index}"));
    }
    for version in [shown.status.version, now.status.version + 1, 0] {
        check(a.remove(version, 0) == STALE, "another version of the list");
    }
    same(&mut a, "nothing is removed for a list that was not shown");
    // Another keyboard layout or another pack between the page and the click.
    e.swap();
    check(a.remove(now.status.version, 0) == STALE, "the list of the engine before");
    same(&mut a, "nothing is removed for a list of the engine before");

    // Another program changes the file; the list that is in memory still has the version that was shown.
    let v = a.list().status.version;
    fs::write(dir.join(FILE), file(&[lines[1], lines[3], "ㄧ ㄨˇ\t一五"])).unwrap();
    check(a.list().status.version == v && a.remove(v, 0) == DONE, "a word that is still there");
    check(fs::read_to_string(dir.join(FILE)).unwrap() == file(&[lines[1], "ㄧ ㄨˇ\t一五"]), "is removed from the file as it is now");
    let v = a.list().status.version;
    fs::write(dir.join(FILE), file(&[lines[1]])).unwrap();
    check(a.remove(v, 0) == DONE && words(&a.list()).len() == 1, "a word that is gone already");
    let v = a.list().status.version;
    fs::write(dir.join(FILE), "#shanjie-userwords v2\n").unwrap();
    let before = on_disk(&dir);
    check(a.remove(v, 0) == UNAVAILABLE && on_disk(&dir) == before, "a file that cannot be read any more");
}

/// What was learned is forgotten first; when that cannot be written, the word stays in the list, marked, until a second removal.
#[test]
fn a_removal_that_stops_part_way_is_finished_by_the_next() {
    let e = WithUserFiles::new("words-part-way", |d| fs::write(d.join(FILE), file(&TWO)).unwrap());
    let cannot_save = || crate::engine::client_config().learning_status_flags & LEARNING_STATUS_CANNOT_SAVE != 0;
    let mut a = Asker::new();
    // A folder where the new learning file has to go.
    let blocks = e.dir.join("learning.tsv.tmp");
    fs::create_dir(&blocks).unwrap();
    fs::write(blocks.join("x"), "x").unwrap();
    let before = on_disk(&e.dir);
    let version = a.list().status.version;
    check(a.remove(version, 0) == FAILED && on_disk(&e.dir) == before, "it stops");
    let now = a.list();
    check(now.items.iter().map(|i| i.unfinished).eq([true, false]) && now.status.state == 1, "the word is marked");
    check(cannot_save(), "and the settings page is told that learning cannot be stored");
    fs::remove_dir_all(&blocks).unwrap();
    check(a.remove(now.status.version, 0) == DONE, "the second time");
    check(words(&a.list()).iter().map(|w| w.1.as_str()).eq(["閱心"]) && !cannot_save(), "it is gone, and learning can be stored");
}

/// How the file goes wrong, and right again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wrong {
    /// A second name for it (reason 1); a link needs a right of its own on Windows.
    Linked,
    /// Of a later version (3).
    Newer,
    /// Not to be read (5).
    #[cfg(unix)]
    Closed,
    /// Not a list of words (4 or 6).
    Broken,
}

impl Wrong {
    fn make(self, dir: &Path) {
        let p = dir.join(FILE);
        match self {
            Wrong::Linked => fs::hard_link(&p, dir.join("second")).unwrap(),
            // Not of the same length: two writes this close together can have the same time.
            Wrong::Newer => fs::write(p, "#shanjie-userwords v22\n").unwrap(),
            #[cfg(unix)]
            Wrong::Closed => fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0)).unwrap(),
            Wrong::Broken => fs::write(p, "broken\n").unwrap(),
        }
    }

    fn undo(self, dir: &Path, good: &str) {
        let p = dir.join(FILE);
        match self {
            Wrong::Linked => fs::remove_file(dir.join("second")).unwrap(),
            #[cfg(unix)]
            Wrong::Closed => fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap(),
            Wrong::Newer | Wrong::Broken => fs::write(p, good).unwrap(),
        }
    }
}

struct Case {
    words: usize,
    lines: usize,
    corrupt: bool,
    /// With `opened` the file was wrong already when it was opened.
    wrong: Option<(Wrong, bool)>,
    /// What the list has to say: state, reason, words, unused lines, a broken file.
    want: (u8, u8, u32, u32, bool),
}

impl Case {
    fn good(&self) -> String {
        file(&[&TWO[..self.words], &["not a word"][..self.lines]].concat())
    }

    /// The files, opened, and what happens to them then.
    fn set_up(&self, e: &WithUserFiles, a: &mut Asker) -> Status {
        for f in on_disk(&e.dir).keys().filter(|f| !f.starts_with("learning")) {
            fs::remove_file(e.dir.join(f)).unwrap();
        }
        // Without words and lines no file, unless it is needed to go wrong.
        if self.words + self.lines > 0 || self.wrong.is_some() {
            fs::write(e.dir.join(FILE), self.good()).unwrap();
        }
        if self.corrupt {
            fs::write(e.dir.join(CORRUPT), "earlier\n").unwrap();
        }
        match self.wrong {
            Some((wrong, true)) => {
                wrong.make(&e.dir);
                e.reopen();
            }
            Some((wrong, false)) => {
                e.reopen();
                wrong.make(&e.dir);
                check(a.list().status.state == 1, "the list does not look at the file");
                check(a.discard(0, DISCARD_LINES) == UNAVAILABLE, "it is found out at the next change");
            }
            None => e.reopen(),
        }
        let s = a.list().status;
        check((s.state, s.reason, s.total, s.unreadable, s.has_corrupt) == self.want, &format!("the state: {:?}", (s.state, s.reason, s.total, s.unreadable, s.has_corrupt)));
        s
    }
}

fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    for (words, lines) in [(0, 0), (2, 0), (0, 1), (2, 1)] {
        let (n, m) = (words as u32, lines as u32);
        for corrupt in [false, true] {
            let mut case = |wrong, want| all.push(Case { words, lines, corrupt, wrong, want });
            case(None, (1, 0, n, m, corrupt));
            #[allow(unused_mut)]
            let mut wrongs = vec![(Wrong::Linked, 1), (Wrong::Newer, 3), (Wrong::Broken, 6)];
            // SAFETY: no preconditions. Root reads it all the same.
            #[cfg(unix)]
            if unsafe { libc::geteuid() } != 0 {
                wrongs.push((Wrong::Closed, 5));
            }
            for (wrong, reason) in wrongs {
                case(Some((wrong, false)), (2, reason, n, m, corrupt));
                if (words, lines) == (0, 0) && wrong != Wrong::Broken {
                    case(Some((wrong, true)), (2, reason, 0, 0, corrupt));
                }
            }
        }
    }
    // Broken when it is opened: set aside, unless there is one already.
    all.push(Case { words: 0, lines: 0, corrupt: false, wrong: Some((Wrong::Broken, true)), want: (1, 0, 0, 0, true) });
    all.push(Case { words: 0, lines: 0, corrupt: true, wrong: Some((Wrong::Broken, true)), want: (2, 4, 0, 0, true) });
    all
}

/// The table of docs/spec/user-words.md §6.3 against the core: every state it has (but the file of another account, which takes one to make), and in it
/// every button. One that can be pressed does its work, and what the page does not offer the core refuses.
#[test]
fn every_button_does_what_it_says_in_every_state() {
    let e = WithUserFiles::new("words-states", |_| ());
    let mut a = Asker::new();
    let cases = cases();
    check(cases.len() >= 8 * 4 + 2 * 2 + 2, "the states");
    for (i, c) in cases.iter().enumerate() {
        let name = |what: &str| format!("case {i} {:?} {:?}: {what}", c.wrong, c.want);
        eprintln!("{}", name("begins"));
        let s = c.set_up(&e, &mut a);
        let v = View::of(&Seen::Status(s), true);
        let offered: Vec<Button> = v.notices.iter().filter_map(|n| n.button).collect();
        let dir = e.dir.clone();
        let refused = |a: &mut Asker, m: ClientMsg, code: u8, what: &str| {
            let before = on_disk(&dir);
            check(a.done(m) == code && on_disk(&dir) == before && a.list().status == s, &name(what));
        };

        // What is not offered, and what is asked for a list that was not shown.
        for (what, buttons) in [(DISCARD_LINES, &[Button::DiscardLines][..]), (DISCARD_CORRUPT, &[Button::DiscardCorrupt, Button::DiscardOlder])] {
            if s.state != 1 && !offered.iter().any(|b| buttons.contains(b)) {
                refused(&mut a, ClientMsg::DiscardUnreadable { version: s.version, what }, UNAVAILABLE, "nothing can be discarded");
            }
        }
        if !v.can_remove && c.words > 0 {
            refused(&mut a, ClientMsg::RemoveUserWord { version: s.version, index: 0 }, UNAVAILABLE, "nothing can be removed");
        }
        if s.state == 1 {
            refused(&mut a, ClientMsg::DiscardUnreadable { version: s.version + 1, what: DISCARD_LINES }, STALE, "another version of the list");
            refused(&mut a, ClientMsg::DiscardUnreadable { version: s.version + 1, what: DISCARD_CORRUPT }, STALE, "another version of the list");
            refused(&mut a, ClientMsg::DiscardUnreadable { version: 0, what: DISCARD_LINES }, STALE, "to read the file again changes nothing");
        }

        for b in offered {
            let s = c.set_up(&e, &mut a);
            match b {
                Button::DiscardLines => {
                    check(a.discard(s.version, DISCARD_LINES) == DONE, &name("the lines are deleted"));
                    let now = a.list();
                    check((now.status.unreadable, now.items.len(), now.status.has_corrupt) == (0, c.words, c.want.4), &name("and nothing else"));
                }
                Button::DiscardCorrupt => {
                    check(a.discard(s.version, DISCARD_CORRUPT) == DONE, &name("the old file is deleted"));
                    let now = a.list();
                    check((now.status.unreadable, now.items.len(), now.status.has_corrupt) == (c.want.3, c.words, false), &name("and nothing else"));
                }
                Button::DiscardOlder => {
                    check(a.discard(s.version, DISCARD_CORRUPT) == DONE, &name("the older one is deleted"));
                    let now = a.list().status;
                    check((now.state, now.total, now.has_corrupt) == (1, 0, true), &name("and the later one takes its place"));
                    check(fs::read_to_string(e.dir.join(CORRUPT)).unwrap() == "broken\n", &name("as it was"));
                }
                Button::ReadFileAgain => {
                    let before = on_disk(&e.dir);
                    check(a.discard(0, DISCARD_LINES) == UNAVAILABLE && on_disk(&e.dir) == before, &name("still wrong"));
                    c.wrong.need("something to undo").0.undo(&e.dir, &c.good());
                    let before = on_disk(&e.dir);
                    check(a.discard(0, DISCARD_LINES) == STALE && on_disk(&e.dir) == before, &name("read again"));
                    let now = a.list();
                    check((now.status.state, now.items.len(), now.status.unreadable) == (1, c.words, c.lines as u32), &name("the words are back"));
                }
                Button::ListAgain => fail("only without an answer"),
            }
        }
        if v.can_remove && c.words > 0 {
            let s = c.set_up(&e, &mut a);
            check(a.remove(s.version, 0) == DONE && a.list().items.len() == c.words - 1, &name("a word is removed"));
        }
        // The one state in which it cannot be pressed has no folder (`without_the_file_there_is_no_list`).
        check(v.can_clear, &name("everything can be cleared"));
        c.set_up(&e, &mut a);
        check(a.clear() == DONE, &name("cleared"));
        let s = a.list().status;
        check((s.state, s.total, s.unreadable, s.has_corrupt) == (1, 0, 0, false), &name("nothing is left in the list"));
        check(on_disk(&e.dir).keys().all(|f| !f.starts_with("userwords")), &name("nor on disk"));
    }
}

/// Another process has the lock on the folder: this one did not open the file.
#[test]
fn without_the_file_there_is_no_list() {
    let _s = session(&plain());
    // Some tests leave an engine behind that has a folder of the user.
    engine::install(engine::load(repo_root(), 0, true).need("an engine"), 0, true);
    let mut a = Asker::new();
    check(a.list() == UserWords::default(), "no version, no state, no words");
    let v = View::of(&Seen::Status(a.page(0, 0).status), true);
    check(!v.can_remove && !v.can_clear && v.notices.iter().all(|n| n.button.is_none()), "and nothing to press");
    for m in &ABOUT_WORDS[1..] {
        check(a.0.call(m) == Some(Got::UserWordsDone(UNAVAILABLE)), "every change says so");
    }
    check(a.discard(0, DISCARD_CORRUPT) == UNAVAILABLE, "every change says so");
}

/// §6.2: one condition for all four, and each part of it alone is enough to be refused. The connection ends without an answer, and nothing happens.
#[test]
fn only_the_settings_app_is_answered() {
    let lines = [TWO[0], TWO[1], "not a word"];
    let e = WithUserFiles::new("words-rights", |d| {
        fs::write(d.join(FILE), file(&lines)).unwrap();
        fs::write(d.join(CORRUPT), "earlier\n").unwrap();
    });
    let mut a = Asker::new();
    let (before, shown) = (on_disk(&e.dir), a.list());
    check(shown.items.len() == 2 && shown.status.has_corrupt, "there is something to lose");
    let version = shown.status.version;
    let refused = [
        ("another program", Plan::default()),
        ("a sandboxed one", Plan { token: Some(Token { app_container: true, ..DESKTOP }), ..settings_app() }),
        ("a restricted one", Plan { token: Some(Token { restricted: true, ..DESKTOP }), ..settings_app() }),
        ("one with more rights", Plan { token: Some(Token { elevated: true, ..DESKTOP }), ..settings_app() }),
        ("low integrity", Plan { token: Some(Token { integrity: 0x1000, ..DESKTOP }), ..settings_app() }),
        ("high integrity", Plan { token: Some(Token { integrity: 0x3000, ..DESKTOP }), ..settings_app() }),
    ];
    for (who, plan) in refused {
        for m in [
            ClientMsg::ListUserWords { offset: 0, limit: 256 },
            ClientMsg::ListUserWords { offset: 0, limit: 0 },
            ClientMsg::RemoveUserWord { version, index: 0 },
            ClientMsg::DiscardUnreadable { version, what: DISCARD_LINES },
            ClientMsg::DiscardUnreadable { version, what: DISCARD_CORRUPT },
            ClientMsg::ClearUserWords,
        ] {
            let mut b = App::open(WireVer::V21, plan.clone());
            check(b.call(&m).is_none(), &format!("{who} is not answered"));
        }
    }
    check(on_disk(&e.dir) == before && a.list() == shown, "and does nothing");
    check(a.clear() == DONE && on_disk(&e.dir) != before, "the settings app does");
}

/// What was learned and the words the user added are cleared apart.
#[test]
fn clearing_one_leaves_the_other() {
    const LEARNED: &str = "learning.tsv";
    let e = WithUserFiles::new("words-clear", |d| fs::write(d.join(FILE), file(&TWO)).unwrap());
    let learn = |a: &mut App| {
        a.keys("q / 6 c j i 3 u 4 down");
        a.out(&ClientMsg::Pick { ctx: 1, index: 1, allow_learning: true });
        a.keys("enter");
        fs::read(e.dir.join(LEARNED)).need("something was learned")
    };
    let mut a = Asker::new();
    let learned = learn(&mut a.0);
    check(a.clear() == DONE && !e.dir.join(FILE).exists(), "the words are gone");
    check(fs::read(e.dir.join(LEARNED)).ok() == Some(learned), "what was learned is as it was");

    fs::write(e.dir.join(FILE), file(&TWO)).unwrap();
    check(a.discard(0, DISCARD_LINES) == STALE && a.list().items.len() == 2, "the words are back");
    let before = fs::read(e.dir.join(FILE)).unwrap();
    check(a.0.call(&ClientMsg::ClearLearning) == Some(Got::Cleared(true)) && !e.dir.join(LEARNED).exists(), "what was learned is gone");
    check(fs::read(e.dir.join(FILE)).unwrap() == before && a.list().items.len() == 2, "the words are as they were");
}

/// The page of the core, the message and its bytes.
#[test]
fn a_connection_about_the_words_leaves_no_text_behind() {
    // The long reading has more units than an estimate from its bytes allows for: a buffer that is not sized first would leave its beginning behind.
    let long = "ㄩㄝˋ ㄒㄧㄣ ㄧˋ ㄧˋ ㄧˋ ㄧˋ ㄧˋ ㄧˋ\t閱心一一一一一一";
    let _e = WithUserFiles::new("words-wiped", |d| fs::write(d.join(FILE), file(&[long, TWO[0], TWO[1]])).unwrap());
    let run = |plan: Plan| {
        let mut a = Asker(App::open(WireVer::V21, Plan { marks: &["閱心", "閱薪", "ㄩㄝˋ ㄒㄧㄣ"], ..plan }));
        let u = a.list();
        check(u.items.len() == 3 && u.items[1].word == w("閱心"), "the words");
        check(a.remove(u.status.version, 0) == DONE, "a removal");
        check(a.done(ClientMsg::RemoveUserWord { version: u.status.version, index: 0 }) == STALE, "one that is late");
        a.0.close()
    };
    check(run(settings_app()) == 0, "nothing is left in freed memory");
    // Not kept by the engine either, with the connection gone in the middle of an answer.
    let mut gone = Asker(App::open(WireVer::V21, Plan { marks: &["閱心", "ㄩㄝˋ ㄒㄧㄣ"], gone_at: Some(1), ..settings_app() }));
    check(gone.0.call(&ClientMsg::ListUserWords { offset: 0, limit: 256 }).is_none(), "nobody reads the answer");
    check(gone.0.close() == 0, "and it is zeroed");
    let mut leaks = Asker(App::open(WireVer::V21, Plan { marks: &["閱心"], leaks: true, ..settings_app() }));
    leaks.list();
    check(leaks.0.close() > 0, "the watch works");
}

/// A look at a file changes nothing on disk or in the list, and says what adding it would do; adding it then does that.
#[test]
fn a_file_is_looked_at_and_then_added() {
    let e = WithUserFiles::new("words-import", |d| fs::write(d.join(FILE), file(&TWO[..1])).unwrap());
    let mut a = Asker::new();
    // A header, a new word, one that is there, the same new word again, and three rows that are not taken.
    let text = "reading,word\nㄩㄝˋ ㄒㄧㄣ,閱薪\nㄩㄝˋ ㄒㄧㄣ,閱心\nㄩㄝˋ ㄒㄧㄣ,閱薪\nㄩㄝˋ,閱\nㄩㄝˋ,閱心\n閱心\n";
    let (before, list) = (on_disk(&e.dir), a.list());
    let looked = a.import(true, text);
    let want = ImportUserWordsResult {
        code: IMPORT_DONE,
        valid_new: 1,
        duplicate: 2,
        invalid: 3,
        over_cap: 0,
        applied: false,
        errors: vec![(5, ROW_BAD_WORD), (6, ROW_BAD_READING), (7, ROW_COLUMNS)],
    };
    check(looked == want, &format!("the numbers: {} {} {} {:?}", looked.valid_new, looked.duplicate, looked.invalid, looked.errors));
    check(looked.can_apply() && on_disk(&e.dir) == before && a.list() == list, "nothing is changed by looking");
    check(a.import(false, text) == ImportUserWordsResult { applied: true, ..want }, "added, with the same numbers");
    check(words(&a.list()).iter().map(|w| w.1.as_str()).eq(["閱薪", "閱心"]), "the new one is in the list");
    check(fs::read_to_string(e.dir.join(FILE)).unwrap() == file(&TWO), "and in the file");
    let before = on_disk(&e.dir);
    let again = a.import(false, text);
    check((again.valid_new, again.duplicate, again.applied) == (0, 3, false) && on_disk(&e.dir) == before, "a second time there is nothing to add");
    check(a.import(false, "# a comment\n\n").is_empty() && a.import(true, "word\treading\n").is_empty(), "nothing in it");
    for bad in [&b"\xFF\xFE"[..], b"a\0b"] {
        let m = ClientMsg::ImportUserWords { format: 0, col_order: 0, dry_run: true, data: bad.to_vec().into() };
        check(matches!(a.0.call(&m), Some(Got::Import(r)) if r == ImportUserWordsResult::failed(IMPORT_INVALID)), "not a text");
    }
}

/// A file of 1 MiB goes through one message; one with more words than there is room for is not cut short.
#[test]
fn a_long_file_goes_through_and_a_full_list_takes_nothing() {
    let char_at = |i: u32| char::from_u32(0x4E00 + i).unwrap();
    let rows = |n: u32| (0..n).map(|i| format!("ㄧ ㄧ\t{}{}\n", char_at(i / 100), char_at(100 + i % 100))).collect::<String>();
    let e = WithUserFiles::new("words-long", |_| ());
    let mut a = Asker::new();
    let mut text = rows(4_990);
    // Comments up to the longest file there is.
    while text.len() + 100 <= IMPORT_MAX_BYTES {
        text.push_str(&format!("#{}\n", "x".repeat(98)));
    }
    text.push_str(&" ".repeat(IMPORT_MAX_BYTES - text.len()));
    check(text.len() == IMPORT_MAX_BYTES && text.len() > MAX_LEN, "the longest file");
    let looked = a.import(true, &text);
    check((looked.code, looked.valid_new, looked.over_cap) == (IMPORT_DONE, 4_990, 0), &format!("looked at: {} {} {}", looked.code, looked.valid_new, looked.invalid));
    check(a.import(false, &text).applied && a.list().status.total == 4_990, "added");
    let before = on_disk(&e.dir);
    let more = rows(5_010);
    let looked = a.import(true, &more);
    check((looked.valid_new, looked.duplicate, looked.over_cap) == (20, 4_990, 10) && !looked.can_apply(), "10 too many");
    check(a.import(false, &more) == ImportUserWordsResult::failed(IMPORT_FULL) && on_disk(&e.dir) == before, "and none of them is added");
    check(a.import(false, &rows(5_000)).applied && a.list().status.total == 5_000, "up to the last place");
}

/// A sandboxed app may not see what was learned nor the words of the user, so the core hides them for its keys. That ends with its composition: the settings
/// app finds its words again, and while the composition is open nothing is shown or added.
#[test]
fn a_sandboxed_app_hides_the_words_only_while_it_composes() {
    let _e = WithUserFiles::new("words-sandbox", |d| fs::write(d.join(FILE), file(&TWO[..1])).unwrap());
    let sandbox = || App::open(WireVer::V21, Plan { token: Some(Token { app_container: true, integrity: 0x1000, ..DESKTOP }), ..Plan::default() });
    let row = "ㄩㄝˋ ㄒㄧㄣ\t閱薪\n";
    let mut a = Asker::new();
    let shown = |a: &mut Asker, what: &str| {
        let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
        check(r.learning_read && found(&r, "閱心").is_some_and(|c| c.source == inspect::SRC_USER_WORD), what);
        check(a.import(true, row).valid_new == 1, what);
        check(probe::learning_read(), what);
    };
    shown(&mut a, "nobody has typed");
    for end in ["enter", "esc esc esc", "bksp bksp bksp"] {
        let mut b = sandbox();
        check(!b.keys("m , 4").preedit.is_empty(), "a composition");
        check(!probe::learning_read(), "hidden from the sandboxed app");
        let owner = probe::owner();
        for dry_run in [true, false] {
            check(a.import(dry_run, row) == ImportUserWordsResult::failed(IMPORT_NOT_NOW), "nothing is added while it composes");
        }
        let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
        check(r.code == inspect::DONE && !r.learning_read && !r.learning_unavailable && found(&r, "閱心").is_none(), "nor is anything of the user shown, and the answer says so");
        check(!probe::learning_read() && probe::owner() == owner, "asking does not show it to the app either");
        // The composition goes on, and still without the word of the user.
        let t = b.keys("v u p space");
        check(!t.took_over && !t.preedit.is_empty() && t.preedit != w("閱心"), "the composition goes on without the word");
        b.keys(end);
        check(b.keys("esc").preedit.is_empty(), "it is over");
        shown(&mut a, &format!("after {end}"));
        // And hidden again at its next key.
        b.keys("m");
        check(!probe::learning_read(), "hidden again");
        drop(b);
        shown(&mut a, "after the app is gone");
    }
    // A desktop app may see them: its composition is nothing to wait for. In a field where nothing may be learned nothing is added either.
    let mut b = App::new(WireVer::V21);
    b.keys("m , 4");
    check(a.import(true, row).valid_new == 1 && a.inspect("ㄩㄝˋ ㄒㄧㄣ").learning_read, "a desktop app composes");
    b.keys("esc esc esc");
    let private = |key| ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: vec![] };
    for k in crate::testkit::parse_keys("m , 4") {
        b.out(&private(k));
    }
    check(a.import(false, row) == ImportUserWordsResult::failed(IMPORT_NOT_NOW), "not while something private is typed");
    b.keys("esc esc esc");
    check(a.import(false, row).applied, "and then it is");
}

/// A new engine reads what was learned, whoever typed on the one before; without a folder of the user there is nothing to read or to add to.
#[test]
fn a_new_engine_starts_with_the_words_shown() {
    let e = WithUserFiles::new("words-swap", |d| fs::write(d.join(FILE), file(&TWO[..1])).unwrap());
    let mut a = Asker::new();
    let mut b = App::open(WireVer::V21, Plan { token: Some(Token { app_container: true, integrity: 0x1000, ..DESKTOP }), ..Plan::default() });
    b.keys("m , 4");
    e.rebuild(&Settings { pack_it: true, key_scheme: 0, rerank: false, prediction: false, ..Settings::default() });
    check(!probe::learning_read() && probe::has_pending_eng(), "the new engine waits, the old one hides them");
    // To the key that ends the composition: the one after it would hide them again.
    for _ in 0..4 {
        if probe::has_pending_eng() {
            b.keys("esc");
        }
    }
    check(probe::learning_read() && !probe::has_pending_eng(), "the new one is in");
    let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
    check(r.learning_read && found(&r, "閱心").is_some(), "with the words");
    drop((a, b, e));

    let _s = session(&plain());
    engine::install(engine::load(repo_root(), 0, true).need("an engine"), 0, true);
    let mut a = Asker::new();
    check(a.import(true, "ㄩㄝˋ ㄒㄧㄣ\t閱心\n") == ImportUserWordsResult::failed(IMPORT_UNAVAILABLE), "no list to add to");
    let r = a.inspect("ㄧˋ");
    check(r.code == inspect::DONE && !r.learning_read && r.learning_unavailable && r.groups.len() == 1 && !r.groups[0].candidates.is_empty(), "the lexicon alone, and the answer says so");
}

/// The two files of the user are opened each on its own. Without that of what was learned the words the user added still rank, and the answer tells this from a
/// moment where nothing of the user is looked at.
#[test]
fn the_words_rank_without_the_file_of_what_was_learned() {
    let mut e = WithUserFiles::new("words-no-learning", |d| {
        fs::write(d.join(FILE), file(&TWO[..1])).unwrap();
        // A broken file is moved out of the way, which this keeps from working.
        fs::write(d.join("learning.tsv"), "broken\n").unwrap();
        fs::create_dir(d.join("learning.tsv.corrupt")).unwrap();
    });
    let mut a = Asker::new();
    let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
    check((r.learning_read, r.learning_unavailable) == (false, true), "only the one file is missing");
    check(found(&r, "閱心").is_some_and(|c| c.source == inspect::SRC_USER_WORD), "and the word of the user is ranked");
    {
        let mut app = App::open(WireVer::V21, Plan { token: Some(Token { app_container: true, integrity: 0x1000, ..DESKTOP }), ..Plan::default() });
        app.keys("m");
        let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
        check((r.learning_read, r.learning_unavailable) == (false, false) && found(&r, "閱心").is_none(), "nothing of the user while it is hidden");
        app.keys("esc");
    }
    fs::remove_dir(e.dir.join("learning.tsv.corrupt")).unwrap();
    e.swap();
    let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
    check((r.learning_read, r.learning_unavailable) == (true, false) && found(&r, "閱心").is_some(), "both files again");
}

/// What the page shows of a reading is what the core says, in its order.
#[test]
fn a_reading_is_answered_as_the_core_ranks_it() {
    let _e = WithUserFiles::new("words-inspect", |d| fs::write(d.join(FILE), file(&TWO)).unwrap());
    let mut a = Asker::new();
    let r = a.inspect("ㄩㄝˋ ㄒㄧㄣ");
    check(r.code == inspect::DONE && r.groups.len() == 1 && r.groups[0].reading == w("ㄩㄝˋ ㄒㄧㄣ") && !r.truncated, "one reading");
    let c = &r.groups[0].candidates;
    check(c.iter().enumerate().all(|(i, c)| c.rank as usize == i + 1) && c.windows(2).all(|p| p[0].effective_score >= p[1].effective_score), "in the order of the rank");
    check(TWO.iter().all(|t| found(&r, &t[t.len() - 6..]).is_some_and(|c| c.rule_flags & inspect::RULE_USER_WORD != 0)), "the words of the user are named");
    // By a word: its readings.
    let r = a.inspect("行");
    check(r.code == inspect::DONE && !r.groups.is_empty() && found(&r, "行").is_some(), "a character");
    // The first reading is the usual one: the settings app takes it for a word that is being added (windows/settings/src/reading_fill.rs).
    for (word, reading) in [("銀行", "ㄧㄣˊ ㄏㄤˊ"), ("閱", "ㄩㄝˋ"), ("心", "ㄒㄧㄣ")] {
        let r = a.inspect(word);
        check(r.groups.first().is_some_and(|g| g.reading == w(reading)), word);
    }
    check(found(&a.inspect("ㄇㄚ˙"), "嗎").is_some(), "the light tone, with its mark last as it is typed");
    let r = a.inspect("ㄧˋ");
    let n: usize = r.groups.iter().map(|g| g.candidates.len()).sum();
    check(n > 50 && n <= inspect::CANDS_MAX && r.truncated == (n == inspect::CANDS_MAX), &format!("a syllable with many: {n}"));
    let r = a.inspect("not a reading");
    check(r.code == inspect::DONE && r.groups.is_empty(), "nothing is found");
}

/// More than a message holds: the first 16 readings and the same number of words of each, the best ones; what the page could not show is left out alone.
#[test]
fn an_answer_that_is_too_long_is_cut_and_says_so() {
    let texts: Vec<CString> = ["ㄧˋ", "義", "a\u{202E}b"].iter().map(|s| CString::new(*s).unwrap()).chain([CString::new("字".repeat(33)).unwrap(), CString::new("ㄧ".repeat(129)).unwrap()]).collect();
    let cand = |rank: u32, text: usize| ShanjieInspectCandidate {
        word: texts[text].as_ptr(),
        rank,
        source: 0,
        rule_flags: u32::MAX,
        context_match: 0,
        base_score: -1.0,
        effective_score: -f64::from(rank),
        learned_weight: 0.0,
        last_used_day: 0,
    };
    let message = |groups: &[(usize, Vec<ShanjieInspectCandidate>)]| {
        let c: Vec<ShanjieInspectGroup> =
            groups.iter().map(|(t, c)| ShanjieInspectGroup { reading: texts[*t].as_ptr(), candidate_count: c.len() as u32, candidates: c.as_ptr() }).collect();
        let r = ShanjieInspectResult { group_count: c.len() as u32, groups: c.as_ptr() };
        // SAFETY: everything `r` points to lives to the end of this call.
        let m = unsafe { engine::inspect_message(&r, true) }.into_inner();
        let f = shanjie_win_proto::encode_server(1, &ServerMsg::InspectReadingResult(m.clone())).need("it fits");
        check(matches!(shanjie_win_proto::decode_server(&f), Some((1, ServerMsg::InspectReadingResult(got))) if got == m), "the settings app takes it");
        m
    };
    let many = |n: u32| (0, (1..=n).map(|i| cand(i, 1)).collect::<Vec<_>>());
    let sizes = |m: &InspectReadingResult| m.groups.iter().map(|g| g.candidates.len()).collect::<Vec<_>>();
    let m = message(&[many(512)]);
    check(sizes(&m) == [512] && !m.truncated && m.groups[0].candidates[0].rule_flags == inspect::RULES_MASK, "all of it, with the rules that are known");
    let m = message(&[many(600), many(3)]);
    check(sizes(&m) == [509, 3] && m.truncated, "the long reading is cut, the short one is whole");
    check(m.groups[0].candidates.iter().enumerate().all(|(i, c)| c.rank as usize == i + 1), "the best ones are kept");
    let m = message(&(0..17).map(|_| many(1)).collect::<Vec<_>>());
    check(sizes(&m) == [1; 16] && m.truncated, "17 readings");
    let m = message(&(0..16).map(|_| many(40)).collect::<Vec<_>>());
    check(sizes(&m) == [32; 16] && m.truncated, "16 long ones");
    // A text that is not taken costs itself, not the answer.
    let m = message(&[(0, vec![cand(1, 1), cand(2, 2), cand(3, 3), cand(4, 1)]), (4, vec![cand(1, 1)])]);
    check(sizes(&m) == [2] && m.truncated, "the rest is there");
    // A number that is none is a failure.
    let sets: [fn(&mut ShanjieInspectCandidate); 3] = [|c| c.base_score = f64::NAN, |c| c.effective_score = f64::NEG_INFINITY, |c| c.learned_weight = f64::INFINITY];
    for set in sets {
        let mut c = vec![cand(1, 1), cand(2, 1)];
        set(&mut c[1]);
        check(message(&[(0, c)]) == InspectReadingResult::failed(inspect::FAILED, true), "nothing is shown");
    }
    check(message(&[]) == InspectReadingResult { code: inspect::DONE, learning_read: true, ..Default::default() }, "nothing found");
}

/// Files of words and questions about a reading are the settings app's alone. Nobody else is answered, changes anything, or has the host take in more than
/// any message may have.
#[test]
fn only_the_settings_app_may_send_a_file_or_ask_how_words_are_ranked() {
    let e = WithUserFiles::new("words-import-rights", |d| fs::write(d.join(FILE), file(&TWO[..1])).unwrap());
    let before = on_disk(&e.dir);
    let row = "ㄩㄝˋ ㄒㄧㄣ\t閱薪\n";
    let long = format!("{row}{}", format!("#{}\n", "x".repeat(98)).repeat(9_000));
    check(long.len() > 8 * MAX_LEN, "a long file");
    let refused = [
        ("another program", Plan::default()),
        ("a sandboxed one", Plan { token: Some(Token { app_container: true, ..DESKTOP }), ..settings_app() }),
        ("a restricted one", Plan { token: Some(Token { restricted: true, ..DESKTOP }), ..settings_app() }),
        ("one with more rights", Plan { token: Some(Token { elevated: true, ..DESKTOP }), ..settings_app() }),
        ("low integrity", Plan { token: Some(Token { integrity: 0x1000, ..DESKTOP }), ..settings_app() }),
        ("high integrity", Plan { token: Some(Token { integrity: 0x3000, ..DESKTOP }), ..settings_app() }),
    ];
    for (who, plan) in refused {
        let mut asked = vec![import(false, &long)];
        asked.extend(of_the_settings_app().into_iter().skip(ABOUT_WORDS.len()));
        asked.push(import(false, row));
        for m in asked {
            let mut b = App::open(WireVer::V21, plan.clone());
            check(b.call(&m).is_none(), &format!("{who} is not answered"));
            let largest = b.largest.load(Ordering::SeqCst);
            check(largest <= MAX_LEN, &format!("{who}: the host asked for {largest} bytes"));
        }
    }
    check(on_disk(&e.dir) == before, "and does nothing");
    // A long message that says it is something else ends the connection of the settings app too.
    let mut b = App::open(WireVer::V21, settings_app());
    let mut f = b.frame(&import(false, &long));
    f[6..8].copy_from_slice(&shanjie_win_proto::T_KEY.to_le_bytes());
    b.raw(f);
    check(b.is_over() && b.largest.load(Ordering::SeqCst) <= MAX_LEN, "no other message may be long");
    let mut a = Asker::new();
    check(a.import(false, &long).applied && on_disk(&e.dir) != before, "the settings app does");
    let largest = a.0.largest.clone();
    a.0.close();
    check(largest.load(Ordering::SeqCst) > MAX_LEN, "the watch works");
}

/// The file, the question and the answer, and everything made of them on the way.
#[test]
fn a_file_and_a_question_leave_no_text_behind() {
    let _e = WithUserFiles::new("words-import-wiped", |d| fs::write(d.join(FILE), file(&TWO[..1])).unwrap());
    let run = |plan: Plan| {
        let mut a = Asker(App::open(WireVer::V21, Plan { marks: &["閱心", "閱薪", "ㄩㄝˋ ㄒㄧㄣ"], ..plan }));
        let long = "ㄩㄝˋ ㄒㄧㄣ\t閱薪\n".repeat(4_000);
        check(long.len() > MAX_LEN && a.import(true, &long).valid_new == 1, "a long file");
        check(a.import(false, "ㄩㄝˋ ㄒㄧㄣ\t閱薪\n").applied, "a word");
        check(found(&a.inspect("ㄩㄝˋ ㄒㄧㄣ"), "閱薪").is_some() && !a.inspect("閱心").groups.is_empty(), "the answers");
        a.0.close()
    };
    let seen = run(settings_app());
    check(seen == 0, &format!("{seen} freed blocks with text"));
    for m in [import(true, "ㄩㄝˋ ㄒㄧㄣ\t閱薪\n"), ClientMsg::InspectReading { query: "閱心".as_bytes().to_vec(), left_ctx: vec![] }] {
        let mut b = App::open(WireVer::V21, Plan { marks: &["閱心", "閱薪", "ㄩㄝˋ ㄒㄧㄣ"], ..Plan::default() });
        check(b.call(&m).is_none() && b.close() == 0, "nor of one that is refused");
    }
}

/// Any other message is not for `engine::user_words`.
#[test]
fn other_messages_have_no_answer_there() {
    let _s = session(&plain());
    check(crate::engine::user_words(&ClientMsg::ClearLearning).is_none() && crate::engine::user_words(&ClientMsg::GetDiag).is_none(), "no answer");
    check(matches!(crate::engine::user_words(&ClientMsg::ListUserWords { offset: 0, limit: 0 }).as_deref(), Some(ServerMsg::UserWords(_))), "an answer");
}
