//! `Model` and its jobs against `Fake`, which answers as the host does (windows/host/src/user_words_tests.rs has that one against the real core) and can be
//! told what goes wrong. The texts are those of docs/spec/user-words.md §6.4, read from there.
use super::*;
use crate::freed;
use crate::test_rng::Rng;
use shanjie_win_proto::user_words::{
    UserWord, IMPORT_FULL, IMPORT_INVALID, IMPORT_UNAVAILABLE, REASON_BROKEN_TWICE, REASON_IO, REASON_OWNER, ROW_BAD_WORD,
    ROW_COLUMNS, STALE, STATE_CLOSED, STATE_UNAVAILABLE,
};
use shanjie_win_proto::wipe::utf16_of;
use shanjie_win_proto::{decode_client, encode_client};

/// What goes wrong with one question.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Fault {
    No,
    NotRunning,
    /// It never arrives.
    NoAnswer,
    /// It is done, and the answer is lost.
    Lost,
    /// The words change elsewhere just before.
    Changed,
    /// Nothing is done, and this is the answer.
    Code(u8),
    /// The host is still loading.
    NotReady,
}
use Fault::*;

/// In place of the rows, with the settings nobody has touched.
fn said(m: &Model) -> Option<&'static str> {
    m.placeholder(Settings::default)
}

pub(crate) struct Fake {
    words: Vec<UserWord>,
    pub(crate) version: u64,
    /// The rest of the status.
    pub(crate) status: Status,
    /// For the next questions, one each.
    pub(crate) faults: VecDeque<Fault>,
    pub(crate) asked: Vec<ClientMsg>,
    /// Whether the files can be deleted without the host, and how often that was tried.
    offline: (bool, u32),
    /// What `Changed` does next.
    added: u32,
    /// Every word that was removed because of a message.
    removed: Vec<Vec<u16>>,
    /// What is at the path the user picks.
    pub(crate) file: Result<Vec<u8>, FileError>,
    /// The most words there may be.
    room: usize,
}

const READING: &str = "ㄩㄝˋ ㄒㄧㄣ";
/// Where the user's file is.
pub(crate) const PATH: &str = r"C:\詞.tsv";

fn word(w: &str) -> UserWord {
    UserWord { unfinished: false, reading: utf16_of(READING), word: utf16_of(w) }
}

impl Fake {
    pub(crate) fn new(words: &[&str]) -> Fake {
        Fake {
            words: words.iter().map(|w| word(w)).collect(),
            version: 100,
            status: Status { state: STATE_READY, ..Status::default() },
            faults: VecDeque::new(),
            asked: Vec::new(),
            offline: (true, 0),
            added: 0,
            removed: Vec::new(),
            file: Err(FileError::Unreadable),
            room: 5_000,
        }
    }

    pub(crate) fn has_only(&self, words: &[&str]) -> bool {
        self.words.len() == words.len() && self.words.iter().zip(words).all(|(a, b)| b.encode_utf16().eq(a.word.iter().copied()))
    }

    fn change(&mut self) {
        self.added += 1;
        self.version += 1;
        // A word that no test uses, on top as a new one is.
        self.words.insert(0, word(&format!("新{}", char::from_u32(0x4E00 + self.added).unwrap())));
    }

    /// The word at `i` goes elsewhere.
    fn drop_word(&mut self, i: usize) {
        self.words.remove(i);
        self.version += 1;
    }

    /// As the core reads a file, as far as these tests need it: a tab or a comma between the columns, a word of two characters or more, no other rule.
    fn import(&mut self, format: u8, col_order: u8, dry_run: bool, data: &[u8]) -> ImportUserWordsResult {
        let _p = freed::pause();
        if self.status.state != STATE_READY {
            return ImportUserWordsResult::failed(IMPORT_UNAVAILABLE);
        }
        let Ok(text) = std::str::from_utf8(data) else { return ImportUserWordsResult::failed(IMPORT_INVALID) };
        let mut r = ImportUserWordsResult::default();
        let mut new = Vec::new();
        for (i, line) in text.lines().enumerate().filter(|(_, l)| !l.is_empty() && !l.starts_with('#')) {
            let by = if format == IMPORT_FORMAT_CSV || (format == IMPORT_FORMAT_AUTO && !line.contains('\t')) { ',' } else { '\t' };
            let bad = match line.split_once(by) {
                None => Some(ROW_COLUMNS),
                Some((a, b)) => {
                    let (reading, w) = if col_order == IMPORT_COLS_WORD_READING { (b, a) } else { (a, b) };
                    let w = UserWord { unfinished: false, reading: utf16_of(reading), word: utf16_of(w) };
                    if w.word.len() < 2 || w.word[0] < 0x4E00 {
                        Some(ROW_BAD_WORD)
                    } else {
                        if self.words.contains(&w) || new.contains(&w) { r.duplicate += 1 } else { new.push(w) }
                        None
                    }
                }
            };
            if let Some(reason) = bad {
                r.invalid += 1;
                if r.errors.len() < 64 {
                    r.errors.push((i as u32 + 1, reason));
                }
            }
        }
        r.valid_new = new.len() as u32;
        r.over_cap = (self.words.len() + new.len()).saturating_sub(self.room) as u32;
        if !dry_run && r.over_cap != 0 {
            return ImportUserWordsResult::failed(IMPORT_FULL);
        }
        if !dry_run && !new.is_empty() {
            r.applied = true;
            self.version += 1;
            new.into_iter().for_each(|w| self.words.insert(0, w));
        }
        r
    }

    fn done(&mut self, m: &ClientMsg) -> u8 {
        let s = self.status;
        match *m {
            ClientMsg::RemoveUserWord { version, index } => match () {
                () if s.state != STATE_READY => UNAVAILABLE,
                () if version != self.version || index as usize >= self.words.len() => STALE,
                () => {
                    let _p = freed::pause();
                    let w = self.words.remove(index as usize);
                    self.removed.push(w.word);
                    self.version += 1;
                    DONE
                }
            },
            ClientMsg::DiscardUnreadable { version, what } => match () {
                () if s.state == STATE_CLOSED => UNAVAILABLE,
                () if s.reason == REASON_BROKEN_TWICE && version == self.version && what == DISCARD_CORRUPT => {
                    self.status = Status { state: STATE_READY, reason: 0, ..s };
                    self.version += 1;
                    DONE
                }
                () if s.state != STATE_READY => UNAVAILABLE,
                () if version != self.version => STALE,
                () => {
                    if what == DISCARD_LINES {
                        self.status.unreadable = 0;
                    } else {
                        self.status.has_corrupt = false;
                    }
                    self.version += 1;
                    DONE
                }
            },
            ClientMsg::ClearUserWords => match () {
                () if s.state == STATE_CLOSED => UNAVAILABLE,
                () if s.reason == REASON_OWNER => FAILED,
                () => {
                    let _p = freed::pause();
                    self.words.clear();
                    self.status = Status { state: STATE_READY, ..Status::default() };
                    self.version += 1;
                    DONE
                }
            },
            _ => panic!("no change"),
        }
    }
}

impl Host for Fake {
    fn ask(&mut self, m: &ClientMsg) -> Result<Zeroed<ServerMsg>, Missing> {
        // As it arrives, so it has to be well-formed.
        self.asked.push(decode_client(&Zeroed::new(encode_client(1, m).unwrap())).expect("a message that the host takes").1);
        let fault = self.faults.pop_front().unwrap_or(No);
        match fault {
            NotRunning => return Err(Missing::NotRunning),
            NoAnswer => return Err(Missing::NoAnswer),
            NotReady => return Ok(Zeroed::new(ServerMsg::NotReady)),
            Changed => self.change(),
            No | Lost | Code(_) => {}
        }
        let r = match *m {
            // The words of a file that is not open are not known.
            ClientMsg::ListUserWords { .. } if self.status.state == STATE_CLOSED => ServerMsg::UserWords(UserWords { status: status_of(self), items: vec![] }),
            ClientMsg::ListUserWords { offset, limit } => {
                let items: Vec<UserWord> = self.words.iter().skip(offset as usize).take(usize::from(limit)).cloned().collect();
                ServerMsg::UserWords(UserWords { status: status_of(self), items })
            }
            ClientMsg::ImportUserWords { format, col_order, dry_run, ref data } => ServerMsg::ImportUserWordsResult(match fault {
                Code(code) => ImportUserWordsResult::failed(code),
                _ => self.import(format, col_order, dry_run, data),
            }),
            _ => match fault {
                Code(code) => {
                    // The core stops part way and marks the word (`a_removal_that_stops_part_way_is_finished_by_the_next` of the host).
                    if let (FAILED, ClientMsg::RemoveUserWord { version, index }) = (code, m) {
                        if *version == self.version {
                            self.words[*index as usize].unfinished = true;
                        }
                    }
                    ServerMsg::UserWordsDone { code }
                }
                _ => ServerMsg::UserWordsDone { code: self.done(m) },
            },
        };
        let r = Zeroed::new(r);
        if fault == Lost { Err(Missing::NoAnswer) } else { Ok(r) }
    }

    fn read_file(&mut self, path: &[u16]) -> Result<Zeroed<Vec<u8>>, FileError> {
        assert!(PATH.encode_utf16().eq(path.iter().copied()), "the file that was picked");
        self.file.clone().map(Zeroed::new)
    }

    fn clear_files(&mut self) -> bool {
        self.offline.1 += 1;
        self.offline.0
    }
}

/// How often a list with words in it was asked for.
pub(crate) fn lists(f: &Fake) -> usize {
    f.asked.iter().filter(|m| matches!(m, ClientMsg::ListUserWords { limit: 1.., .. })).count()
}

fn sent(f: &Fake) -> Vec<(u64, u32)> {
    let one = |m: &ClientMsg| if let ClientMsg::RemoveUserWord { version, index } = *m { Some((version, index)) } else { None };
    f.asked.iter().filter_map(one).collect()
}

/// One job, if there is one.
fn step(m: &mut Model, f: &mut Fake) -> bool {
    m.take_job().map(|j| m.take(j.run(f))).is_some()
}

fn serve(m: &mut Model, f: &mut Fake) {
    while step(m, f) {}
}

fn opened(f: &mut Fake) -> Model {
    let mut m = Model::new(true, 500);
    m.open();
    serve(&mut m, f);
    m
}

fn row_of(m: &Model, w: &str) -> u64 {
    let w = utf16_of(w);
    *m.rows.iter().find(|r| m.row(**r).is_some_and(|(_, x, _)| x == w)).expect("the word is in the list")
}

/// The words on the page, as the search leaves them.
fn on_page(m: &Model) -> Vec<String> {
    m.shown.iter().map(|i| String::from_utf16(m.row(m.rows[*i]).unwrap().1).unwrap()).collect()
}

fn remove(m: &mut Model, w: &str) {
    let r = row_of(m, w);
    assert!(m.remove(r));
}

// ---- docs/spec/user-words.md §6.4 ----

const SPEC: &str = include_str!("../../../docs/spec/user-words.md");

/// The cells after the first one of the row that begins with `first`.
fn spec(first: &str) -> Vec<&'static str> {
    let (_, s) = SPEC.split_once("### 6.4").expect("§6.4");
    let mut rows = s.lines().filter_map(|l| l.strip_prefix("| ")?.strip_prefix(first)?.strip_prefix(" | ")?.strip_suffix(" |"));
    let row = rows.next().unwrap_or_else(|| panic!("no row {first}"));
    assert!(rows.next().is_none(), "two rows {first}");
    row.split(" | ").collect()
}

#[test]
fn the_texts_are_those_of_the_spec() {
    let one = |first: &str| {
        let r = spec(first);
        assert_eq!(r.len(), 1, "{first}");
        r[0]
    };
    for (first, text) in [
        ("還沒收到回應", LOADING),
        ("搜尋不到", NO_MATCH),
        ("移除失敗（碼 3），或沒收到回應而詞還在", REMOVE_FAILED),
        ("移除時檔案不能用（碼 7）；沒收到回應、再要到的清單不是 state 1；排隊中的移除遇到檔案變成不能用，剩下的不送", REMOVE_UNAVAILABLE),
        ("移除時清單變過（碼 8）：同一個詞與讀音還在就自動再送一次，又是 8", REMOVE_CHANGED),
        ("清除成功", CLEARED),
        ("清除失敗，Windows", CLEAR_FAILED),
        ("清除沒收到回應，再要到的清單不乾淨，或清單也要不到", CLEAR_UNSURE),
        ("刪除行、刪除舊檔案成功", DELETED),
        ("刪除更早的那份成功，而且清單是 state 1", DELETED_OLDER),
        ("刪除行、刪除舊檔案失敗（碼 3）", DELETE_FAILED),
        ("刪除行、刪除舊檔案時檔案不能用（碼 7）", DELETE_UNAVAILABLE),
        ("刪除行、刪除舊檔案時清單變過（碼 8），不自動重送", DELETE_CHANGED),
        ("刪除行、刪除舊檔案沒收到回應", DELETE_UNSURE),
        ("重試之後檔案仍不能用", STILL_UNAVAILABLE),
    ] {
        assert_eq!(one(first), text, "{first}");
    }
    let status = |reason| Status { version: 7, reason, unreadable: 12, ..Status::default() };
    let question = |asked, reason| {
        let c = Confirm { asked, status: status(reason) };
        (c.title().into_owned(), c.body().to_owned(), c.button().to_owned())
    };
    for (first, asked, no) in [("清除自訂詞", Asked::Clear, 0), ("刪除沒使用的行", Asked::Lines, 0), ("刪除舊檔案", Asked::Corrupt, 0), ("刪除更早的那份（原因 4）", Asked::Older, REASON_BROKEN_TWICE)] {
        let r = spec(first);
        let body = if r[1] == "同上" { spec("刪除舊檔案")[1] } else { r[1] };
        let (yes, cancel) = r[2].split_once('／').unwrap();
        assert_eq!(question(asked, no), (r[0].replace(" m ", " 12 "), body.to_owned(), yes.to_owned()), "{first}");
        assert_eq!(cancel, "取消");
    }
    // Only a file of a later version is worth a word more, and only when it is cleared.
    let plain = question(Asked::Clear, 0);
    let (_, prefix) = SPEC.split_once("所以那時的內文前面加「").unwrap();
    let newer = prefix.split_once('」').unwrap().0;
    for reason in 1..=6 {
        let want = if reason == REASON_NEWER { format!("{newer}{}", plain.1) } else { plain.1.clone() };
        assert_eq!(question(Asked::Clear, reason), (plain.0.clone(), want, plain.2.clone()), "reason {reason}");
        assert_eq!(question(Asked::Lines, reason), question(Asked::Lines, 0));
    }
}

// ---- the list ----

#[test]
fn the_list_is_read_page_by_page_and_is_of_one_version() {
    let words: Vec<String> = (0..5_000u32).map(|i| format!("{}{}", char::from_u32(0x4E00 + i / 100).unwrap(), char::from_u32(0x5E00 + i % 100).unwrap())).collect();
    let words: Vec<&str> = words.iter().map(|w| &**w).collect();
    for (n, pages) in [(0, 1), (1, 1), (256, 1), (257, 2), (512, 2), (5_000, 20)] {
        let mut f = Fake::new(&words[..n]);
        let l = list(&mut f).ok().unwrap();
        assert!(l.items == f.words && l.status.total as usize == n && l.status.version == 100, "{n} words");
        assert_eq!(f.asked.len(), pages, "{n} words");
        assert!(f.asked.iter().enumerate().all(|(i, m)| *m == ClientMsg::ListUserWords { offset: 256 * i as u32, limit: 256 }));
    }
    // What went wrong, whether there is a list, and how many questions it took. Three pages without anything.
    for (faults, ok, asked) in [
        (&[No, Changed][..], true, 2 + 3),
        (&[No, No, Changed], true, 3 + 3),
        (&[Changed], true, 3),
        (&[No, Changed, No, Changed], true, 2 + 2 + 3),
        (&[No, Changed, No, Changed, No, Changed], false, 6),
        (&[No, Changed, No, No, Changed, No, Changed], false, 7),
        (&[NotReady], false, 1),
        (&[No, NotReady], false, 2),
        (&[NoAnswer], false, 1),
        (&[No, No, NoAnswer], false, 3),
        (&[No, Lost], false, 2),
    ] {
        let mut f = Fake::new(&words[..600]);
        f.faults = faults.iter().copied().collect();
        let l = list(&mut f);
        assert_eq!((l.is_ok(), f.asked.len()), (ok, asked));
        match l {
            Ok(l) => assert!(l.items == f.words && l.status.version == f.version && l.status.total as usize == l.items.len(), "the words as they are now"),
            Err(why) => assert!(why == Missing::NoAnswer),
        }
    }
    let mut f = Fake::new(&["閱心"]);
    f.faults = [NotRunning].into();
    assert!(list(&mut f).is_err_and(|e| e == Missing::NotRunning));
}

/// A host whose pages do not add up. Never more than twenty pages.
#[test]
fn a_list_that_does_not_add_up_is_no_list() {
    struct Odd {
        total: u32,
        items: usize,
        asked: usize,
    }
    impl Host for Odd {
        fn ask(&mut self, _: &ClientMsg) -> Result<Zeroed<ServerMsg>, Missing> {
            self.asked += 1;
            let status = Status { version: 1, state: STATE_READY, total: self.total, ..Status::default() };
            Ok(Zeroed::new(ServerMsg::UserWords(UserWords { status, items: vec![word("閱心"); self.items] })))
        }
        fn read_file(&mut self, _: &[u16]) -> Result<Zeroed<Vec<u8>>, FileError> {
            unreachable!()
        }
        fn clear_files(&mut self) -> bool {
            false
        }
    }
    for (total, items, asked) in [(5, 0, 2), (3, 2, 20), (u32::MAX, 256, 20), (0, 1, 20)] {
        let mut h = Odd { total, items, asked: 0 };
        assert!(list(&mut h).is_err_and(|e| e == Missing::NoAnswer));
        assert_eq!(h.asked, asked, "{total} words, {items} to a page");
    }
}

#[test]
fn a_new_list_keeps_the_rows_of_its_words_and_the_search() {
    let mut f = Fake::new(&["一心", "二心", "閱薪", "三心"]);
    let mut m = opened(&mut f);
    m.search(&utf16_of("心"));
    assert_eq!(on_page(&m), ["一心", "二心", "三心"]);
    let kept = ["一心", "二心", "閱薪", "三心"].map(|w| row_of(&m, w));
    let mut drawn = Vec::new();
    draw(&mut m, &mut drawn);
    f.words.insert(0, word("新心"));
    f.version += 1;
    m.foreground();
    serve(&mut m, &mut f);
    assert_eq!(on_page(&m), ["新心", "一心", "二心", "三心"]);
    assert_eq!(["一心", "二心", "閱薪", "三心"].map(|w| row_of(&m, w)), kept);
    assert!(!kept.contains(&row_of(&m, "新心")));
    let e = m.edits();
    assert!(e.len() == 1 && (e[0].what, e[0].at) == (EDIT_INSERT, 0), "the rows that stay are not drawn again: the list does not move");
    // The same word with another reading, and one whose removal was not finished, are other rows.
    f.words[1].reading = utf16_of("ㄧ ㄒㄧㄣ");
    f.words[2].unfinished = true;
    f.version += 1;
    m.foreground();
    serve(&mut m, &mut f);
    assert!(row_of(&m, "一心") != kept[0] && row_of(&m, "二心") != kept[1] && row_of(&m, "三心") == kept[3]);
    assert!(m.row(row_of(&m, "二心")).unwrap().2);
    m.search(&utf16_of("ㄧ ㄒ"));
    assert_eq!(on_page(&m), ["一心"], "by the reading");
    m.search(&utf16_of("不在"));
    assert_eq!((on_page(&m).len(), said(&m)), (0, Some(NO_MATCH)));
}

/// Makes the steps of `edits` as the window does.
fn draw(m: &mut Model, drawn: &mut Vec<u64>) {
    for e in m.edits() {
        match e.what {
            EDIT_CLEAR => drawn.clear(),
            EDIT_REMOVE => assert_eq!(drawn.remove(e.at as usize), e.row),
            EDIT_INSERT => drawn.insert(e.at as usize, e.row),
            _ => panic!("no such step"),
        }
    }
    assert_eq!(*drawn, m.shown.iter().map(|i| m.rows[*i]).collect::<Vec<_>>());
}

#[test]
fn the_steps_to_the_new_rows_lead_there() {
    let mut rng = Rng::new(0x5eed_0496);
    let mut m = Model::new(true, 500);
    let mut drawn = Vec::new();
    let (mut anew, mut few) = (0, 0);
    for round in 0..3_000 {
        rng.round = round;
        // Some rows go, some come, and now and then a few trade places.
        for _ in 0..rng.below(4) {
            if !m.rows.is_empty() {
                let i = rng.below(m.rows.len());
                m.rows.remove(i);
            }
        }
        for _ in 0..if rng.below(40) == 0 { 90 } else { rng.below(4) } {
            m.last_row += 1;
            let i = rng.below(m.rows.len() + 1);
            m.rows.insert(i, m.last_row);
        }
        if m.rows.len() > 1 && rng.below(3) == 0 {
            let (i, j) = (rng.below(m.rows.len()), rng.below(m.rows.len()));
            m.rows.swap(i, j);
        }
        let hide = if rng.below(20) == 0 { rng.below(5) + 2 } else { usize::MAX };
        m.shown = (0..m.rows.len()).filter(|i| hide == usize::MAX || i % hide == 0).collect();
        let before = drawn.len();
        let steps = m.edits();
        *(if steps.first().is_some_and(|e| e.what == EDIT_CLEAR) { &mut anew } else { &mut few }) += 1;
        assert!(steps.len() <= EDITS_MAX || steps[0].what == EDIT_CLEAR && steps.len() == m.shown.len() + 1, "{before}");
        m.drawn.clone_from(&drawn);
        draw(&mut m, &mut drawn);
        assert!(m.edits().is_empty(), "once");
    }
    assert!(anew > 500 && few > 500, "{anew} {few}");
}

// ---- removing ----

#[test]
fn removals_are_sent_one_at_a_time_and_each_removes_its_word() {
    let mut f = Fake::new(&["一一", "二二", "三三", "四四"]);
    let mut m = opened(&mut f);
    f.asked.clear();
    remove(&mut m, "一一");
    remove(&mut m, "三三");
    let r = row_of(&m, "一一");
    assert!(!m.remove(r) && !m.can_remove(r) && !m.can_remove(row_of(&m, "三三")) && m.can_remove(row_of(&m, "二二")));
    assert!(!m.can_change() && !m.can_clear());
    step(&mut m, &mut f);
    assert!(f.has_only(&["二二", "三三", "四四"]) && m.take_focus().is_none(), "the keyboard stays until the last one is gone");
    serve(&mut m, &mut f);
    assert!(f.has_only(&["二二", "四四"]));
    // The third row of the first list is the second one of the next, with its version.
    assert_eq!(sent(&f), [(100, 0), (101, 1)]);
    assert!(m.can_change() && m.message().is_none() && on_page(&m) == ["二二", "四四"]);
    assert!(m.take_focus() == Some(Focus::Row(row_of(&m, "四四"))));
    remove(&mut m, "四四");
    serve(&mut m, &mut f);
    assert!(m.take_focus() == Some(Focus::Row(row_of(&m, "二二"))), "the one before, when there is none after");
    remove(&mut m, "二二");
    serve(&mut m, &mut f);
    assert!(m.take_focus() == Some(Focus::Search) && said(&m) == Some("還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；組字時也能按住 Shift 用 ← → 圈選，再按 Enter 加入。"));
    // It says how to add a word with the settings of the moment.
    let with = |layout, user_word_marking| m.placeholder(|| Settings { layout, user_word_marking, ..Settings::default() });
    assert_eq!(with(0, 2), Some("還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；打開「圈選加詞」後，組字時也能圈選加入。"));
    assert_eq!(with(2, 1), Some("還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案（雙拼與漢語拼音不能圈選加詞）。"));
}

#[test]
fn a_removal_from_a_search_removes_that_word() {
    let mut f = Fake::new(&["一心", "二二", "三心", "四四", "五心"]);
    let mut m = opened(&mut f);
    m.search(&utf16_of("心"));
    let first = m.rows[m.shown[1]];
    assert!(m.remove(first));
    serve(&mut m, &mut f);
    assert!(f.has_only(&["一心", "二二", "四四", "五心"]) && on_page(&m) == ["一心", "五心"]);
    assert_eq!(sent(&f), [(100, 2)]);
    assert!(m.take_focus() == Some(Focus::Row(row_of(&m, "五心"))));
}

/// Two words that look the same, and one word with two readings.
#[test]
fn words_are_told_apart_by_their_units() {
    let mut f = Fake::new(&["神父", "\u{FA19}父", "神父"]);
    f.words[2].reading = utf16_of("ㄕㄣˊ ㄈㄨˋ");
    let mut m = opened(&mut f);
    let (a, b) = (m.rows[1], m.rows[2]);
    assert!(m.remove(b) && m.remove(a));
    serve(&mut m, &mut f);
    assert!(f.has_only(&["神父"]) && f.words[0].reading == utf16_of(READING));
    assert_eq!(sent(&f), [(100, 2), (101, 1)]);
}

#[test]
fn a_list_that_changed_is_read_again_and_the_removal_sent_once_more() {
    // The list changes just before the removal arrives, and the word is still there.
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    f.faults = [Changed].into();
    remove(&mut m, "二二");
    serve(&mut m, &mut f);
    assert_eq!(sent(&f), [(100, 1), (101, 2)]);
    assert!(f.has_only(&["新丁", "一一"]) && m.message().is_none());

    // Twice.
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    f.faults = [Changed, No, Changed].into();
    remove(&mut m, "二二");
    remove(&mut m, "一一");
    serve(&mut m, &mut f);
    assert_eq!(sent(&f), [(100, 1), (101, 2), (102, 2)], "the third is the next word");
    assert!(m.message() == Some(REMOVE_CHANGED) && f.has_only(&["新丂", "新丁", "二二"]) && m.can_change());

    // The word is not there any more: nothing is sent for it.
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    remove(&mut m, "二二");
    remove(&mut m, "一一");
    f.words.remove(1);
    f.version += 1;
    serve(&mut m, &mut f);
    assert_eq!(sent(&f), [(100, 1), (101, 0)]);
    assert!(f.words.is_empty() && m.message().is_none());

    // One that waited and is gone already.
    let mut f = Fake::new(&["一一", "二二", "三三"]);
    let mut m = opened(&mut f);
    remove(&mut m, "二二");
    remove(&mut m, "一一");
    remove(&mut m, "三三");
    f.words.remove(0);
    f.version += 1;
    serve(&mut m, &mut f);
    assert_eq!(sent(&f), [(100, 1), (101, 0), (102, 0)]);
    assert!(m.message().is_none() && m.can_change() && f.words.is_empty());

    // The last one was: the keyboard goes on all the same.
    let mut f = Fake::new(&["一一", "二二", "三三", "四四"]);
    let mut m = opened(&mut f);
    remove(&mut m, "二二");
    remove(&mut m, "三三");
    f.words.remove(2);
    f.version += 1;
    serve(&mut m, &mut f);
    assert!(f.has_only(&["一一", "四四"]) && m.take_focus() == Some(Focus::Row(row_of(&m, "四四"))));

    // Also when it was far from the one before it, and when no removal was sent at all.
    let mut f = Fake::new(&["一一", "二二", "三三", "四四", "五五", "六六", "七七", "八八"]);
    let mut m = opened(&mut f);
    remove(&mut m, "二二");
    remove(&mut m, "七七");
    f.drop_word(6);
    serve(&mut m, &mut f);
    assert!(m.take_focus() == Some(Focus::Row(row_of(&m, "八八"))));
    m.foreground();
    remove(&mut m, "五五");
    f.drop_word(3);
    let before = sent(&f).len();
    serve(&mut m, &mut f);
    assert!(sent(&f).len() == before && m.take_focus() == Some(Focus::Row(row_of(&m, "六六"))));

    // It could not be removed: back to its own button, though it is marked now.
    remove(&mut m, "三三");
    f.faults.push_back(Code(FAILED));
    serve(&mut m, &mut f);
    assert!(m.message() == Some(REMOVE_FAILED) && m.take_focus() == Some(Focus::Row(row_of(&m, "三三"))));
}

/// Whatever goes or comes elsewhere meanwhile: from the last word that was pressed to the first one after it that is still there, or else to the last row.
#[test]
fn the_keyboard_goes_to_the_next_row_in_any_order() {
    let mut rng = Rng::new(0xF0C5);
    let (mut went, mut unsent) = (0, 0);
    for round in 0..20_000 {
        rng.round = round;
        let words: Vec<String> = (0..8).map(|i| format!("{}心", char::from_u32(0x4E10 + i).unwrap())).collect();
        let mut f = Fake::new(&words.iter().map(|w| &**w).collect::<Vec<_>>());
        let mut m = opened(&mut f);
        // Every word there ever was, as the list has them.
        let mut order = on_page(&m);
        let (mut last, mut gone_elsewhere) = (String::new(), Vec::new());
        for _ in 0..30 {
            match rng.below(8) {
                0..=2 if !m.rows.is_empty() => {
                    let r = *rng.pick(&m.rows);
                    let w = String::from_utf16(m.row(r).unwrap().1).unwrap();
                    if m.remove(r) {
                        last = w;
                    }
                }
                3 if !f.words.is_empty() => {
                    let i = rng.below(f.words.len());
                    gone_elsewhere.push(String::from_utf16(&f.words[i].word).unwrap());
                    f.drop_word(i);
                }
                4 => {
                    f.change();
                    order.insert(0, String::from_utf16(&f.words[0].word).unwrap());
                }
                5 => m.foreground(),
                n => {
                    if n == 6 {
                        f.faults.push_back(Code(FAILED));
                    }
                    step(&mut m, &mut f);
                    f.faults.clear();
                }
            }
            if let Some(to) = m.take_focus() {
                let rows = on_page(&m);
                let at = order.iter().position(|x| *x == last).unwrap();
                let want = order[at..].iter().find(|x| rows.contains(x)).or(rows.last()).map_or(Focus::Search, |x| Focus::Row(row_of(&m, x)));
                assert!(to == want, "round {round}: after {last}, in {rows:?}");
                went += 1;
                unsent += u32::from(gone_elsewhere.contains(&last));
            }
        }
    }
    assert!(went > 10_000 && unsent > 2_000, "{went} {unsent}");
}

#[test]
fn what_is_said_when_a_removal_did_not_work() {
    let unavailable = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..Status::default() };
    for (fault, then, says) in [
        (Code(FAILED), None, REMOVE_FAILED),
        (Code(UNAVAILABLE), None, REMOVE_UNAVAILABLE),
        (No, Some(unavailable), REMOVE_UNAVAILABLE),
        (NoAnswer, None, REMOVE_FAILED),
        // It broke in between, and nobody said so.
        (NoAnswer, Some(unavailable), REMOVE_UNAVAILABLE),
        (Code(STALE), Some(unavailable), REMOVE_UNAVAILABLE),
    ] {
        let mut f = Fake::new(&["一一", "二二"]);
        let mut m = opened(&mut f);
        f.faults = [fault].into();
        f.status = then.unwrap_or(f.status);
        remove(&mut m, "一一");
        serve(&mut m, &mut f);
        assert!(m.message() == Some(says) && f.words.len() == 2 && m.can_change());
        assert!(!m.leaving && m.leave(), "the user has read it");
    }
    // Nobody answered, and the list after it has no words because the file cannot be used. That is no proof that the word is gone.
    let closed = Status { state: STATE_CLOSED, ..Status::default() };
    for (then, words) in [(closed, true), (unavailable, false)] {
        for (fault, late) in [(NoAnswer, false), (Lost, false), (Code(STALE), false), (NoAnswer, true)] {
            for leave in [false, true] {
                let mut f = Fake::new(&["一一"]);
                let mut m = opened(&mut f);
                f.faults = if late { [fault, NoAnswer].into() } else { [fault].into() };
                remove(&mut m, "一一");
                let r = m.take_job().unwrap();
                if !words {
                    f.words.clear();
                }
                f.status = then;
                assert!(!leave || !m.leave());
                m.take(r.run(&mut f));
                serve(&mut m, &mut f);
                if late {
                    assert!(m.is_open() && m.message().is_none());
                    m.press(Button::ListAgain);
                    serve(&mut m, &mut f);
                }
                assert!(m.is_open() && m.rows.is_empty() && m.message() == Some(REMOVE_UNAVAILABLE) && m.can_change());
            }
        }
    }
    // The file breaks while others wait: they are not sent.
    let mut f = Fake::new(&["一一", "二二", "三三"]);
    let mut m = opened(&mut f);
    remove(&mut m, "一一");
    remove(&mut m, "二二");
    remove(&mut m, "三三");
    let j = m.take_job().unwrap();
    f.faults = [No, Changed].into();
    let r = {
        let r = j.run(&mut f);
        f.status = unavailable;
        r
    };
    m.take(r);
    f.version += 1;
    serve(&mut m, &mut f);
    assert!(m.message() == Some(REMOVE_UNAVAILABLE) && m.queue.is_empty() && m.can_change());
    assert_eq!(sent(&f).len(), 2);
}

/// c. A removal nobody knows the end of is not dropped without a word: the next list tells.
#[test]
fn removals_given_up_without_a_list_are_told_when_it_is_back() {
    for (faults, left, says) in [
        // Neither the removal nor the list after it is answered; it was not made.
        (&[NoAnswer, NoAnswer][..], &["一一", "二二"][..], Some(REMOVE_FAILED)),
        // It was made. The one that waited was never sent.
        (&[Lost, NoAnswer], &["二二"], Some(REMOVE_FAILED)),
        (&[No, NoAnswer], &["二二"], Some(REMOVE_FAILED)),
        (&[NotRunning, NotRunning], &["一一", "二二"], Some(REMOVE_FAILED)),
    ] {
        for back in 0..2 {
            let mut f = Fake::new(&["一一", "二二"]);
            let mut m = opened(&mut f);
            f.faults = faults.iter().copied().collect();
            remove(&mut m, "一一");
            remove(&mut m, "二二");
            serve(&mut m, &mut f);
            assert!(m.view().unwrap().summary == "讀不到" && m.rows.is_empty() && !m.has_list() && m.can_change());
            assert!(sent(&f).len() == 1 && f.has_only(left), "nothing is sent later");
            if back == 0 && m.view().unwrap().notices[0].button.is_some() {
                m.press(Button::ListAgain);
                assert!(said(&m) == Some(LOADING) && m.view().is_none());
            } else {
                m.foreground();
            }
            serve(&mut m, &mut f);
            assert!(m.message() == says && f.has_only(left) && sent(&f).len() == 1);
            m.foreground();
            serve(&mut m, &mut f);
            remove(&mut m, "二二");
            assert!(m.message().is_none());
        }
    }
    // All of them were made: nothing to say.
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    f.faults = [Lost, NoAnswer].into();
    remove(&mut m, "一一");
    serve(&mut m, &mut f);
    m.press(Button::ListAgain);
    serve(&mut m, &mut f);
    assert!(m.message().is_none() && on_page(&m) == ["二二"]);
}

/// b. The next word moves up under the pointer, and the keyboard goes to its button.
#[test]
fn the_second_click_of_a_double_click_and_a_held_key_remove_nothing() {
    let mut f = Fake::new(&["一一", "二二", "三三", "四四", "五五", "六六"]);
    let mut m = opened(&mut f);
    let click = |m: &mut Model, f: &mut Fake, w: &str, ms: u64, y: f64| {
        m.pointer_down(ms * 1000, 700.0, y);
        let r = row_of(m, w);
        let took = m.remove(r);
        serve(m, f);
        took
    };
    assert!(click(&mut m, &mut f, "一一", 10_000, 20.0));
    assert!(!click(&mut m, &mut f, "二二", 10_200, 21.5), "the second of a double click");
    assert!(!click(&mut m, &mut f, "二二", 10_400, 20.0), "and the third");
    assert!(!click(&mut m, &mut f, "二二", 10_900, 20.0), "500 ms after the one before");
    assert!(click(&mut m, &mut f, "二二", 11_401, 20.0), "a click of its own");
    assert!(click(&mut m, &mut f, "四四", 11_500, 64.0), "another row at once");
    assert!(on_page(&m) == ["三三", "五五", "六六"]);
    // The second click on the button that opened the page.
    m.leave();
    m.pointer_down(20_000_000, 700.0, 300.0);
    m.open();
    serve(&mut m, &mut f);
    m.pointer_down(20_150_000, 701.0, 300.0);
    let r = row_of(&m, "三三");
    assert!(!m.remove(r) && m.queue.is_empty());

    // Enter on a button; it repeats, first there and then on the button the keyboard was taken to.
    let (a, b) = (row_of(&m, "三三"), row_of(&m, "五五"));
    m.key_down(a, false);
    m.key_down(a, true);
    m.key_down(a, true);
    assert!(m.remove(a), "a key that is held down is still one press");
    serve(&mut m, &mut f);
    assert!(m.take_focus() == Some(Focus::Row(b)));
    m.key_down(b, true);
    assert!(!m.remove(b));
    m.key_down(b, true);
    assert!(!m.remove(b));
    m.key_down(b, false);
    assert!(m.remove(b), "pressed again");
    serve(&mut m, &mut f);
    // It went down on a button that went away, and comes up on another.
    let c = row_of(&m, "六六");
    m.key_down(b, false);
    assert!(!m.remove(c));
    m.key_down(b, false);
    m.key_down(c, true);
    assert!(!m.remove(c));
    // A screen reader presses no key and moves no pointer.
    assert!(m.remove(c));
    serve(&mut m, &mut f);
    assert!(f.words.is_empty());
}

// ---- the other changes ----

/// As the host gives it.
fn status_of(f: &Fake) -> Status {
    if f.status.state == STATE_CLOSED {
        return Status::default();
    }
    Status { version: f.version, total: f.words.len() as u32, ..f.status }
}

#[test]
fn a_question_is_about_the_list_it_was_asked_of() {
    // While it is on the screen the window comes to the front, and the list is another one.
    let mut f = Fake::new(&["一一"]);
    f.status.unreadable = 2;
    let mut m = opened(&mut f);
    m.press(Button::DiscardLines);
    assert_eq!(m.confirm().unwrap().title(), "要刪除沒有使用的 2 行嗎？");
    f.version += 1;
    f.status.unreadable = 5;
    m.foreground();
    serve(&mut m, &mut f);
    assert_eq!((m.confirm().unwrap().title().as_ref(), m.status().unwrap().unreadable), ("要刪除沒有使用的 2 行嗎？", 5));
    f.asked.clear();
    m.answer(true);
    serve(&mut m, &mut f);
    assert!(f.asked[0] == ClientMsg::DiscardUnreadable { version: 100, what: DISCARD_LINES } && f.status.unreadable == 5);
    // The user agreed to two lines: it is not sent again.
    assert_eq!((m.message(), f.asked.len()), (Some(DELETE_CHANGED), 2));
    m.press(Button::DiscardLines);
    m.answer(true);
    serve(&mut m, &mut f);
    assert!(m.message() == Some(DELETED) && f.status.unreadable == 0);
    m.press(Button::DiscardLines);
    assert!(m.confirm().is_none(), "there is no such button any more");

    // No.
    m.clear();
    m.answer(false);
    assert!(m.confirm().is_none() && m.take_job().is_none() && m.message() == Some(DELETED));
    m.answer(true);
    assert!(m.take_job().is_none(), "one answer to one question");
}

#[test]
fn what_is_said_after_a_deletion() {
    let ready = Status { state: STATE_READY, unreadable: 3, has_corrupt: true, ..Status::default() };
    let twice = Status { state: STATE_UNAVAILABLE, reason: REASON_BROKEN_TWICE, has_corrupt: true, ..Status::default() };
    let no_list = "讀不到自訂詞。";
    for (button, status, faults, says, stays) in [
        (Button::DiscardLines, ready, &[][..], Some(DELETED), false),
        (Button::DiscardCorrupt, ready, &[], Some(DELETED), false),
        (Button::DiscardOlder, twice, &[], Some(DELETED_OLDER), false),
        // The core says 0 although the later file could not take the name.
        (Button::DiscardOlder, twice, &[Code(DONE)], Some(DELETED), false),
        (Button::DiscardLines, ready, &[Code(FAILED)], Some(DELETE_FAILED), true),
        (Button::DiscardOlder, twice, &[Code(UNAVAILABLE)], Some(DELETE_UNAVAILABLE), true),
        (Button::DiscardCorrupt, ready, &[Code(STALE)], Some(DELETE_CHANGED), true),
        (Button::DiscardCorrupt, ready, &[Lost], Some(DELETE_UNSURE), true),
        (Button::DiscardLines, ready, &[NoAnswer], Some(DELETE_UNSURE), true),
        (Button::DiscardLines, ready, &[No, NoAnswer], Some(DELETED), false),
        (Button::DiscardLines, ready, &[Code(FAILED), NoAnswer], Some(DELETE_FAILED), true),
        // Neither sentence that says that the list was read again.
        (Button::DiscardLines, ready, &[Code(STALE), NoAnswer], None, true),
        (Button::DiscardLines, ready, &[NoAnswer, NoAnswer], None, true),
    ] {
        for leave in [false, true] {
            let mut f = Fake::new(&[]);
            f.status = status;
            let mut m = opened(&mut f);
            f.asked.clear();
            f.faults = faults.iter().copied().collect();
            m.press(button);
            m.answer(true);
            assert!(!m.can_change() && !leave || !m.leave());
            serve(&mut m, &mut f);
            assert_eq!(f.asked.iter().filter(|a| matches!(a, ClientMsg::DiscardUnreadable { .. })).count(), 1);
            assert_eq!(m.is_open(), !leave || stays, "d. what did not work is read before the page goes");
            if m.is_open() {
                assert_eq!(m.message(), says);
                assert!(says.is_some() || m.view().unwrap().notices[0].text == no_list);
                assert!(m.can_change() && m.leave());
            }
        }
    }
}

#[test]
fn what_is_said_after_clearing() {
    let clean = Status { state: STATE_READY, ..Status::default() };
    // What the clearing meets, what the list says after it, whether the words are still there.
    let cases: [(&[Fault], Status, bool, &str); 13] = [
        (&[], clean, false, CLEARED),
        (&[Code(FAILED)], clean, true, CLEAR_FAILED),
        (&[Code(UNAVAILABLE)], clean, true, CLEAR_FAILED),
        (&[Code(FAILED), NoAnswer], clean, true, CLEAR_FAILED),
        (&[Lost], clean, false, CLEARED),
        // Without an answer everything has to be gone.
        (&[NoAnswer], clean, true, CLEAR_UNSURE),
        (&[NoAnswer], Status { has_corrupt: true, ..clean }, false, CLEAR_UNSURE),
        (&[NoAnswer], Status { unreadable: 1, ..clean }, false, CLEAR_UNSURE),
        (&[NoAnswer], Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..clean }, false, CLEAR_UNSURE),
        (&[NoAnswer], Status { state: STATE_CLOSED, ..clean }, false, CLEAR_UNSURE),
        (&[Lost, NoAnswer], clean, false, CLEAR_UNSURE),
        (&[NotReady, NotReady], clean, true, CLEAR_UNSURE),
        // With an answer, not even the list.
        (&[No, NoAnswer], clean, false, CLEARED),
    ];
    for (i, (faults, after, words, says)) in cases.into_iter().enumerate() {
        for leave in [false, true] {
            let mut f = Fake::new(&["一一"]);
            let mut m = opened(&mut f);
            f.faults = faults.iter().copied().collect();
            m.clear();
            m.answer(true);
            f.status = after;
            if !words {
                f.words.clear();
            }
            assert!(!leave || !m.leave());
            serve(&mut m, &mut f);
            assert_eq!(f.offline.1, 0, "case {i}: its files are not touched while it runs");
            assert_eq!(m.is_open(), !leave || says != CLEARED, "case {i}");
            assert!(!m.is_open() || m.message() == Some(says), "case {i}");
        }
    }
}

/// §4: only a host that is not there leaves the files to this program.
#[test]
fn the_files_are_deleted_here_only_without_the_host() {
    for (first, second, ok, tried, says) in [
        (NotRunning, NotRunning, true, 1, CLEARED),
        (NotRunning, NotRunning, false, 1, CLEAR_FAILED),
        // It has just come up, and still has the words.
        (NotRunning, No, false, 1, CLEAR_FAILED),
        (NoAnswer, NotRunning, true, 0, CLEAR_UNSURE),
        (NotReady, NotRunning, true, 0, CLEAR_UNSURE),
        (Lost, NotRunning, true, 0, CLEAR_UNSURE),
    ] {
        let mut f = Fake::new(&["一一"]);
        f.offline.0 = ok;
        f.faults = [NotRunning].into();
        let mut m = opened(&mut f);
        assert!(m.can_clear() && m.view().unwrap().notices[0].text == "請先切換到善解輸入法，再回到這裡。" && said(&m).is_none());
        f.faults = [first, second].into();
        m.clear();
        assert_eq!(m.confirm().unwrap().body(), "會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。");
        m.answer(true);
        serve(&mut m, &mut f);
        assert_eq!((f.offline.1, m.message()), (tried, Some(says)));
    }
    // Nothing but the clearing.
    let mut f = Fake::new(&["一一"]);
    let mut m = opened(&mut f);
    f.faults = [NotRunning, NotRunning].into();
    remove(&mut m, "一一");
    serve(&mut m, &mut f);
    assert_eq!(f.offline.1, 0);
}

#[test]
fn reading_the_file_again_changes_nothing_and_reads_the_list() {
    let mut f = Fake::new(&[]);
    f.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..Status::default() };
    let mut m = opened(&mut f);
    f.asked.clear();
    // The reason has changed: the list is read whatever the answer is.
    f.status.reason = REASON_NEWER;
    m.press(Button::ReadFileAgain);
    serve(&mut m, &mut f);
    assert!(f.asked == [ClientMsg::DiscardUnreadable { version: 0, what: DISCARD_LINES }, ClientMsg::ListUserWords { offset: 0, limit: 256 }]);
    assert!(m.message() == Some(STILL_UNAVAILABLE) && m.view().unwrap().notices[0].text.starts_with("自訂詞是較新版本"));
    f.status = Status { state: STATE_READY, ..Status::default() };
    f.words.push(word("一一"));
    m.press(Button::ReadFileAgain);
    assert!(m.message().is_none());
    serve(&mut m, &mut f);
    assert!(m.message().is_none() && on_page(&m) == ["一一"]);
    f.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..Status::default() };
    m.foreground();
    serve(&mut m, &mut f);
    f.faults = [NoAnswer, NoAnswer].into();
    m.press(Button::ReadFileAgain);
    serve(&mut m, &mut f);
    assert!(m.message().is_none() && m.view().unwrap().notices[0].text == "讀不到自訂詞。");
}

// ---- when the window comes to the front, and what the first level shows ----

#[test]
fn in_front_again_one_question_tells_whether_the_list_is_the_same() {
    let start = Status { state: STATE_READY, ..Status::default() };
    let later: [(u64, Status); 6] = [
        (100, start),
        (101, start),
        (100, Status { unreadable: 1, ..start }),
        (100, Status { has_corrupt: true, ..start }),
        (100, Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..start }),
        (100, Status { state: STATE_CLOSED, ..start }),
    ];
    for (version, status) in later {
        let mut f = Fake::new(&["一一"]);
        f.status = start;
        let mut m = opened(&mut f);
        f.asked.clear();
        (f.version, f.status) = (version, status);
        m.foreground();
        serve(&mut m, &mut f);
        let same = version == 100 && status == start;
        assert_eq!((f.asked.len(), lists(&f)), if same { (1, 0) } else { (2, 1) });
        assert!(m.status() == Some(status_of(&f)) && m.seen == Some(Seen::Status(status_of(&f))));
    }
    // Same version, same everything but the reason.
    let mut f = Fake::new(&["一一"]);
    f.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..start };
    let mut m = opened(&mut f);
    f.status.reason = REASON_NEWER;
    m.foreground();
    serve(&mut m, &mut f);
    assert_eq!(lists(&f), 2);
    // The host is gone, or does not answer.
    for (fault, says) in [(NotRunning, "請先切換到善解輸入法，再回到這裡。"), (NoAnswer, "讀不到自訂詞。")] {
        f.faults = [fault].into();
        m.foreground();
        serve(&mut m, &mut f);
        assert!(m.view().unwrap().notices[0].text == says && m.rows.is_empty());
        // Back again: the list is asked for by itself.
        m.foreground();
        serve(&mut m, &mut f);
        assert!(m.rows.len() == 1);
    }
}

/// The list may have been read before the change, and the window comes to the front while something is out.
#[test]
fn in_front_while_something_is_out_the_list_is_looked_at_once_more() {
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    remove(&mut m, "一一");
    let j = m.take_job().unwrap();
    let r = j.run(&mut f);
    f.change();
    m.foreground();
    f.asked.clear();
    m.take(r);
    serve(&mut m, &mut f);
    assert!(f.asked.len() == 2 && on_page(&m) == ["新丁", "二二"]);
    assert!(m.take_job().is_none() && !m.recheck);
}

#[test]
fn the_first_level_counts_and_only_the_last_answer_counts() {
    let mut f = Fake::new(&["一一", "二二", "三三"]);
    let mut m = Model::new(true, 500);
    assert_eq!(m.summary(), LOADING);
    m.count();
    let old = m.take_job().unwrap().run(&mut f);
    f.words.pop();
    m.count();
    let new = m.take_job().unwrap().run(&mut f);
    m.take(new);
    assert_eq!(m.summary(), "2 個");
    m.take(old);
    assert_eq!(m.summary(), "2 個", "an old answer that comes late is not taken");
    f.faults = [NoAnswer].into();
    m.count();
    assert_eq!(m.summary(), "2 個", "what is known stays until there is an answer");
    serve(&mut m, &mut f);
    assert_eq!(m.summary(), "讀不到");
    assert_eq!(lists(&f), 0);
    m.foreground();
    assert!(m.take_job().is_none(), "`count` is for the first level");
    // What the page has seen is what the first level shows when it is left.
    m.open();
    serve(&mut m, &mut f);
    remove(&mut m, "一一");
    serve(&mut m, &mut f);
    assert!(m.leave());
    assert_eq!(m.summary(), "1 個");
}

/// 13. Without it no word comes into this program.
#[test]
fn not_left_out_of_the_crash_reports_no_list_is_asked_for() {
    let mut f = Fake::new(&["一一", "二二"]);
    f.status.unreadable = 1;
    let mut m = Model::new(false, 500);
    m.count();
    serve(&mut m, &mut f);
    assert_eq!(m.summary(), "2 個");
    m.open();
    assert!(!m.has_list());
    serve(&mut m, &mut f);
    let v = m.view().unwrap();
    assert!(v.notices.len() == 1 && v.notices[0].text.starts_with("Windows 無法把這個程式排除") && said(&m).is_none() && !m.has_list() && m.rows.is_empty());
    f.version += 1;
    m.foreground();
    serve(&mut m, &mut f);
    m.press(Button::DiscardLines);
    m.press(Button::ListAgain);
    assert!(m.confirm().is_none());
    m.clear();
    m.answer(true);
    serve(&mut m, &mut f);
    assert!(m.message() == Some(CLEARED) && f.words.is_empty());
    m.foreground();
    f.faults = [NoAnswer].into();
    serve(&mut m, &mut f);
    m.foreground();
    serve(&mut m, &mut f);
    assert!(lists(&f) == 0 && f.asked.len() > 5);
}

/// A press that no click came of (a double click somewhere else, Space let go on another control) is not that of a screen reader later on.
#[test]
fn a_press_that_is_long_over_does_not_swallow_a_click_without_one() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let presses = || Presses { double_us: 500_000, last: None, now: None, ended: None };
    let twice = || {
        let mut p = presses();
        p.pointer(1_000_000, 5.0, 5.0);
        p.end(at(0));
        p.pointer(1_100_000, 5.0, 5.0);
        p
    };
    for (after, counts) in [(0, false), (999, false), (1_000, true), (60_000, true)] {
        let mut p = twice();
        p.end(at(100));
        p.end(at(5_000)); // a key that comes up later does not make the press younger
        assert_eq!(p.click(7, at(100 + after)), counts, "{after}");
        let mut p = presses();
        p.key(3, false);
        p.end(at(100));
        assert_eq!(p.click(7, at(100 + after)), counts, "Space went down on another row, {after}");
    }
    // Held down for long: it is not over, and the click that ends it is still the second one.
    let mut p = twice();
    assert!(!p.click(7, at(60_000)));
    // A new press after one that is over is judged by itself.
    let mut p = twice();
    p.end(at(100));
    p.key(7, true);
    assert!(!p.click(7, at(60_000)));
    // The model tells its presses when they end.
    let mut m = opened(&mut Fake::new(&["一一"]));
    m.pointer_down(1_000_000, 5.0, 5.0);
    assert!(m.presses.ended.is_none());
    m.press_ended();
    assert!(m.presses.ended.is_some());
    m.pointer_down(1_100_000, 5.0, 5.0);
    assert!(m.presses.ended.is_none());
}

/// The dialog lies over the list, and the window is told of no press on it.
#[test]
fn the_second_click_on_the_button_of_a_dialog_removes_nothing() {
    for yes in [true, false] {
        let mut f = Fake::new(&["一一", "二二"]);
        f.status.unreadable = 2;
        let mut m = opened(&mut f);
        let r = row_of(&m, "一一");
        m.press(Button::DiscardLines);
        m.pointer_down(10_000_000, 700.0, 20.0);
        assert!(m.confirm().is_some() && !m.remove(r), "under an open dialog");
        m.answer(yes);
        m.pointer_down(10_200_000, 700.0, 20.0);
        assert!(!m.remove(r) && m.queue.is_empty(), "{yes}");
        // Once the time of a double click is over a press counts, and a key or a screen reader always does.
        m.answered = m.answered.map(|t| t - Duration::from_millis(500));
        m.pointer_down(20_000_000, 700.0, 20.0);
        assert!(m.remove(r));
        m.answered = Some(Instant::now());
        let r = row_of(&m, "二二");
        m.key_down(r, false);
        assert!(m.remove(r));
    }
}

// ---- words that are added here (docs/spec/windows-tip.md §7) ----

const WINDOWS_SPEC: &str = include_str!("../../../docs/spec/windows-tip.md");

fn add(m: &mut Model, word: &str, reading: &str) {
    m.add(&utf16_of(word), &utf16_of(reading));
}

fn pick(m: &mut Model) -> bool {
    m.import_file(&utf16_of(PATH))
}

/// (format, order, dry run, the bytes) of the files that were sent.
fn files(f: &Fake) -> Vec<(u8, u8, bool, String)> {
    let one = |m: &ClientMsg| match m {
        ClientMsg::ImportUserWords { format, col_order, dry_run, data } => Some((*format, *col_order, *dry_run, String::from_utf8_lossy(data).into_owned())),
        _ => None,
    };
    f.asked.iter().filter_map(one).collect()
}

/// The texts of this part, and those the core's numbers stand for, are written down in the spec.
#[test]
fn the_texts_about_adding_are_in_the_spec() {
    use shanjie_win_proto::user_words::{IMPORT_FAILED, IMPORT_INTERNAL, IMPORT_NOT_NOW, ROW_BAD_QUOTE, ROW_BAD_READING, ROW_TOO_LONG};
    let mut texts = vec![TYPE_BOTH, TYPED_TOO_LONG, ADD_UNSURE, NOTHING_NEW, NO_WORDS_IN_FILE, FILE_NO_ANSWER, FILE_NOT_RUNNING];
    texts.extend([FileError::BadPath, FileError::Unreadable, FileError::Size].map(FileError::message));
    texts.extend([IMPORT_INVALID, IMPORT_FAILED, IMPORT_INTERNAL, IMPORT_NOT_NOW, IMPORT_FULL, IMPORT_UNAVAILABLE].map(|c| import_failure(c).unwrap()));
    texts.extend([ROW_TOO_LONG, ROW_BAD_QUOTE, ROW_COLUMNS, ROW_BAD_WORD, ROW_BAD_READING].map(row_reason));
    let one = |r: ImportUserWordsResult| added_one(&r);
    texts.push(one(ImportUserWordsResult { valid_new: 1, applied: true, ..Default::default() }));
    texts.push(one(ImportUserWordsResult { duplicate: 1, ..Default::default() }));
    texts.extend([ROW_BAD_WORD, ROW_BAD_READING].map(|r| one(ImportUserWordsResult { invalid: 1, errors: vec![(1, r)], ..Default::default() })));
    for t in texts {
        assert!(WINDOWS_SPEC.contains(t), "{t}");
    }
}

#[test]
fn a_typed_word_is_one_row_of_a_file() {
    let mut f = Fake::new(&["一一"]);
    let mut m = opened(&mut f);
    assert!(m.can_add() && !m.take_added());
    add(&mut m, " 閱心\n", "\tㄩㄝˋ\u{3000}  ㄒㄧㄣ ");
    assert!(!m.can_add() && !m.can_change() && f.asked.iter().all(|a| !matches!(a, ClientMsg::ImportUserWords { .. })));
    add(&mut m, "二二", "ㄦˋ ㄦˋ");
    serve(&mut m, &mut f);
    assert_eq!(files(&f), [(IMPORT_FORMAT_TSV, IMPORT_COLS_READING_WORD, false, "ㄩㄝˋ ㄒㄧㄣ\t閱心".to_owned())], "tidied, once, and the click in between is none");
    assert!(on_page(&m) == ["閱心", "一一"] && m.message() == Some("已加入自訂詞。") && m.take_added() && !m.take_added() && m.can_add());
    add(&mut m, "閱心", READING);
    serve(&mut m, &mut f);
    assert!(m.message() == Some("已經是自訂詞。") && !m.take_added() && !m.unread);

    // What would not be a row of two is not sent, and what was said before is gone.
    let n = f.asked.len();
    let long = "字".repeat(257);
    for (word, reading, text) in [("", READING, TYPE_BOTH), ("閱心", " \u{3000}", TYPE_BOTH), (&long, READING, TYPED_TOO_LONG), ("閱心", &long, TYPED_TOO_LONG)] {
        add(&mut m, word, reading);
        assert!(m.message() == Some(text) && m.can_add() && m.take_job().is_none());
    }
    m.add(&[0xD800, 0x4E00], &utf16_of(READING));
    assert!(m.message() == Some(TYPE_BOTH) && m.take_job().is_none() && f.asked.len() == n && m.leave(), "nothing to stay for");
}

/// A comment, or the names of the columns, is a row the core passes over: nothing is new, nothing is wrong. It is no word all the same.
#[test]
fn a_typed_word_that_is_none_is_said() {
    let zero = ImportUserWordsResult::default();
    assert!(zero.is_empty() && added_one(&zero) == TYPE_BOTH);
    let mut f = Fake::new(&["一一"]);
    let mut m = opened(&mut f);
    add(&mut m, "閱心", "# ㄩㄝˋ ㄒㄧㄣ");
    serve(&mut m, &mut f);
    assert!(m.message() == Some(TYPE_BOTH) && !m.take_added() && f.has_only(&["一一"]));
    add(&mut m, "x", READING);
    serve(&mut m, &mut f);
    assert_eq!(m.message(), Some("詞要是 2 到 8 個中文字。"));
    f.room = 1;
    add(&mut m, "閱心", READING);
    serve(&mut m, &mut f);
    assert_eq!(m.message(), import_failure(IMPORT_FULL));
}

#[test]
fn a_word_that_was_not_added_keeps_the_page() {
    for (faults, text) in [
        (&[Code(5)][..], import_failure(5)),
        (&[Code(3)], import_failure(3)),
        (&[Code(4)], import_failure(4)),
        (&[Code(7)], import_failure(7)),
        (&[NoAnswer], Some(ADD_UNSURE)),
        (&[NotReady], Some(ADD_UNSURE)),
        (&[NotRunning], Some(ADD_UNSURE)),
        (&[NoAnswer, NoAnswer], None),
    ] {
        let mut f = Fake::new(&["一一"]);
        let mut m = opened(&mut f);
        f.faults = faults.iter().copied().collect();
        add(&mut m, "閱心", READING);
        assert!(!m.leave());
        serve(&mut m, &mut f);
        assert!(m.is_open() && m.message() == text && !m.take_added() && f.has_only(&["一一"]), "{text:?}");
    }
    // It was done, and the answer is lost: the list shows it.
    let mut f = Fake::new(&["一一"]);
    let mut m = opened(&mut f);
    f.faults = [Lost].into();
    add(&mut m, "閱心", READING);
    serve(&mut m, &mut f);
    assert!(m.message() == Some(ADD_UNSURE) && on_page(&m) == ["閱心", "一一"]);
    add(&mut m, "閱薪", READING);
    assert!(!m.leave());
    serve(&mut m, &mut f);
    assert!(!m.is_open() && f.has_only(&["閱薪", "閱心", "一一"]), "left as soon as it is added");
}

#[test]
fn a_file_is_looked_at_chosen_how_to_read_and_added() {
    let mut f = Fake::new(&["一一"]);
    f.file = Ok("ㄩㄝˋ ㄒㄧㄣ\t閱心\n閱心,ㄩㄝˋ ㄒㄧㄣ\n沒有\n".into());
    let mut m = opened(&mut f);
    assert!(m.import_state() == ImportState::default() && m.import_summary().is_none() && !m.import_confirm());
    assert!(pick(&mut m) && !pick(&mut m) && !m.can_add());
    assert_eq!((m.import_state(), m.import_summary().as_deref()), (ImportState { open: true, looking: true, ..Default::default() }, Some(LOADING)));
    m.import_how(IMPORT_FORMAT_CSV, 0);
    assert!(!m.import_confirm(), "not before it was looked at");
    serve(&mut m, &mut f);
    assert_eq!(m.import_state(), ImportState { open: true, looking: false, has_file: true, can_confirm: true });
    assert_eq!(m.import_summary().as_deref(), Some("新增 1　重複 0　無效 2　超出上限 0"));
    assert_eq!((m.import_row(0).as_deref(), m.import_row(1).as_deref(), m.import_row(2)), (Some("第 2 行：詞要是 2 到 8 個中文字"), Some("第 3 行：要剛好有詞和注音兩欄"), None));
    assert!(m.import_note().is_none() && m.import_more().is_none() && f.has_only(&["一一"]) && f.version == 100, "nothing is changed by looking");

    m.import_how(IMPORT_FORMAT_AUTO, IMPORT_COLS_AUTO);
    m.import_how(9, 0);
    m.import_how(0, 3);
    assert!(m.take_job().is_none(), "as it is, or no such choice");
    m.import_how(IMPORT_FORMAT_CSV, IMPORT_COLS_WORD_READING);
    assert!(m.import_state().looking && !m.import_confirm());
    f.file = Err(FileError::Unreadable); // it is not read again
    serve(&mut m, &mut f);
    assert_eq!(m.import_summary().as_deref(), Some("新增 1　重複 0　無效 2　超出上限 0"));
    assert!(m.import_confirm() && !m.import_confirm() && m.import_state() == ImportState::default() && !m.can_change());
    serve(&mut m, &mut f);
    assert!(m.message() == Some("已加入 1 個詞。") && on_page(&m) == ["閱心", "一一"] && m.can_add());
    let sent: Vec<_> = files(&f).into_iter().map(|(format, order, dry, _)| (format, order, dry)).collect();
    assert_eq!(sent, [(0, 0, true), (IMPORT_FORMAT_CSV, IMPORT_COLS_WORD_READING, true), (IMPORT_FORMAT_CSV, IMPORT_COLS_WORD_READING, false)]);
}

#[test]
fn a_file_that_cannot_be_added_says_why() {
    let looked = |f: &mut Fake| {
        let mut m = opened(f);
        assert!(pick(&mut m));
        serve(&mut m, f);
        m
    };
    let not = |m: &mut Model| !m.import_state().can_confirm && !m.import_confirm() && m.import_state().open;
    for e in [FileError::BadPath, FileError::Unreadable, FileError::Size] {
        let mut f = Fake::new(&[]);
        f.file = Err(e);
        let mut m = looked(&mut f);
        assert!(m.import_summary().as_deref() == Some(e.message()) && !m.import_state().has_file && not(&mut m) && files(&f).is_empty(), "{e:?}");
        m.import_how(1, 1);
        assert!(m.take_job().is_none(), "there is nothing to look at again");
    }
    for (fault, text) in [(NotRunning, FILE_NOT_RUNNING), (NoAnswer, FILE_NO_ANSWER), (NotReady, FILE_NO_ANSWER), (Code(5), import_failure(5).unwrap()), (Code(2), import_failure(2).unwrap())] {
        let mut f = Fake::new(&[]);
        f.file = Ok("a\t一一".into());
        f.faults = [No, fault].into();
        let mut m = looked(&mut f);
        assert!(m.import_summary().as_deref() == Some(text) && m.import_state().has_file && not(&mut m));
        // It can be looked at again.
        m.import_how(1, 1);
        serve(&mut m, &mut f);
        assert!(m.import_state().can_confirm);
    }
    let mut f = Fake::new(&["一一"]);
    f.room = 2;
    f.file = Ok("a\t二二\na\t三三\na\t四四".into());
    let mut m = looked(&mut f);
    assert!(not(&mut m) && m.import_note().is_some_and(|t| t.contains("還差 2 個位置")) && m.import_summary().as_deref() == Some("新增 3　重複 0　無效 0　超出上限 2"));
    for (file, text) in [("# x\n\n", NO_WORDS_IN_FILE), ("ㄩㄝˋ ㄒㄧㄣ\t一一", NOTHING_NEW), ("x", NOTHING_NEW)] {
        f.file = Ok(file.into());
        let mut m = looked(&mut f);
        assert!(not(&mut m) && m.import_note().as_deref() == Some(text), "{file}");
    }
    // More rows than are named.
    f.file = Ok("x\n".repeat(70).into());
    let m = looked(&mut f);
    assert!(m.import_row(63).is_some() && m.import_row(64).is_none() && m.import_more().as_deref() == Some("另外還有 6 行也無效，沒有列出。"));
}

/// The dialog closed at any moment: nothing is added, nothing of the file is kept, and the list goes on as it was.
#[test]
fn a_file_that_is_given_up_changes_nothing() {
    let mut f = Fake::new(&["一一"]);
    f.file = Ok("a\t二二".into());
    for steps in 0..3 {
        let mut m = opened(&mut f);
        f.version += 1;
        pick(&mut m);
        let late = (steps == 1).then(|| m.take_job().unwrap().run(&mut f));
        if steps == 2 {
            serve(&mut m, &mut f);
            assert!(m.import_state().can_confirm);
        }
        m.import_cancel();
        assert!(m.import_state() == ImportState::default() && m.importing.is_none() && m.can_add());
        if let Some(r) = late {
            m.take(r);
            assert!(m.import_state() == ImportState::default(), "a late answer");
        }
        serve(&mut m, &mut f);
        assert!(f.has_only(&["一一"]) && m.message().is_none() && m.can_add() && m.leave());
    }
    assert!(files(&f).iter().all(|(_, _, dry, _)| *dry));
}

/// The window comes to the front when the file dialog closes, and asks for the list; a look at the file and that question do not lose each other.
#[test]
fn a_look_and_the_list_do_not_lose_each_other() {
    let mut f = Fake::new(&["一一"]);
    f.file = Ok("a\t二二".into());
    // The look comes while the list is asked for.
    let mut m = opened(&mut f);
    f.change();
    m.foreground();
    pick(&mut m);
    serve(&mut m, &mut f);
    assert!(m.import_state().can_confirm && on_page(&m).len() == 2, "both are here");
    // The list is asked for while the file is looked at.
    let j = m.take_job();
    assert!(j.is_none());
    m.import_how(1, 0);
    f.change();
    m.foreground();
    serve(&mut m, &mut f);
    assert!(m.import_state().can_confirm && on_page(&m).len() == 3);
    // The choice is made while the list is asked for again.
    f.change();
    m.foreground();
    m.import_how(1, 1);
    serve(&mut m, &mut f);
    assert!(m.import_state().can_confirm && on_page(&m).len() == 4 && m.import_confirm());
    serve(&mut m, &mut f);
    assert_eq!(on_page(&m).len(), 5);
    // The page is left with the dialog open: a look is nothing to wait for.
    pick(&mut m);
    assert!(m.leave() && m.importing.is_none());
}

/// Where Windows could not be told to leave this program out of its crash reports, and while the file cannot be used, nothing is typed in or picked.
#[test]
fn nothing_is_added_where_words_may_not_be_or_the_file_cannot_be_used() {
    let refuses = |m: &mut Model, f: &mut Fake| {
        assert!(!m.can_add() && !pick(m));
        add(m, "閱心", READING);
        assert!(m.take_job().is_none() && m.message().is_none() && files(f).is_empty());
    };
    let mut f = Fake::new(&["一一"]);
    f.file = Ok("a\t二二".into());
    let mut m = Model::new(false, 500);
    m.open();
    serve(&mut m, &mut f);
    refuses(&mut m, &mut f);
    // Not even by a job that is there all the same.
    for ask in [Ask::Add(Zeroed::new(b"a\tb".to_vec())), Ask::LookInto(Zeroed::new(utf16_of(PATH)), How { format: 0, col_order: 0 })] {
        let n = f.asked.len();
        let r = Job { number: 1, ask, may_list: false }.run(&mut f);
        assert!(r.added.is_none() && r.look.is_none() && f.asked.len() == n);
    }
    let mut m = Model::new(true, 500);
    refuses(&mut m, &mut f);
    m.open();
    drop(m.take_job()); // the list is not here yet
    refuses(&mut m, &mut f);
    let mut f = Fake::new(&["一一"]);
    f.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..Status::default() };
    let mut m = opened(&mut f);
    refuses(&mut m, &mut f);
}

// ---- leaving ----

/// No answer will come: only a panic leaves the page like this, and the window must still close.
#[test]
fn the_page_is_left_when_nothing_is_out() {
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    remove(&mut m, "一一");
    remove(&mut m, "二二");
    assert!(!m.leave() && m.is_leaving());
    m.out = None;
    assert!(m.leave() && !m.is_open() && !m.is_leaving());
}

/// d. What was asked for is finished first; the page is left when all of it worked.
#[test]
fn leaving_waits_for_the_removals() {
    let mut f = Fake::new(&["一一", "二二", "三三"]);
    let mut m = opened(&mut f);
    remove(&mut m, "一一");
    remove(&mut m, "二二");
    assert!(!m.leave() && !m.leave() && m.is_open());
    step(&mut m, &mut f);
    assert!(m.is_open());
    serve(&mut m, &mut f);
    assert!(!m.is_open() && f.has_only(&["三三"]) && m.summary() == "1 個");

    // One of them did not work: it stays, and says so. Then it goes.
    let mut f = Fake::new(&["一一", "二二", "三三"]);
    let mut m = opened(&mut f);
    f.faults = [Code(FAILED)].into();
    remove(&mut m, "一一");
    remove(&mut m, "二二");
    assert!(!m.leave());
    serve(&mut m, &mut f);
    assert!(m.is_open() && !m.leaving && m.message() == Some(REMOVE_FAILED) && f.has_only(&["一一", "三三"]));
    remove(&mut m, "一一");
    serve(&mut m, &mut f);
    assert!(m.is_open(), "the earlier wish to leave is over");
    assert!(m.leave());

    // It did not work, and another removal is asked for before the page would go.
    let mut f = Fake::new(&["一一", "二二", "三三"]);
    let mut m = opened(&mut f);
    f.faults = [Code(FAILED)].into();
    remove(&mut m, "一一");
    remove(&mut m, "二二");
    assert!(!m.leave());
    step(&mut m, &mut f);
    remove(&mut m, "三三");
    serve(&mut m, &mut f);
    assert!(m.is_open() && m.message() == Some(REMOVE_FAILED) && f.has_only(&["一一"]));

    // And when nobody knows.
    let mut f = Fake::new(&["一一", "二二"]);
    let mut m = opened(&mut f);
    f.faults = [NoAnswer, NoAnswer].into();
    remove(&mut m, "一一");
    assert!(!m.leave());
    serve(&mut m, &mut f);
    assert!(m.is_open() && m.leave());

    // Something that only reads is not waited for.
    m.open();
    assert!(m.leave());
    m.open();
    serve(&mut m, &mut f);
    m.foreground();
    assert!(m.leave() && m.leave());
}

/// e. After it was left, nothing that belongs to the page does anything or is kept.
#[test]
fn a_page_that_was_left_takes_nothing_and_keeps_nothing() {
    let mut f = Fake::new(&["一一", "二二"]);
    f.status.unreadable = 1;
    let mut m = opened(&mut f);
    let r = row_of(&m, "一一");
    let mut drawn = Vec::new();
    draw(&mut m, &mut drawn);
    m.search(&utf16_of("一"));
    m.press(Button::DiscardLines);
    f.version += 1;
    m.foreground();
    let late = m.take_job().unwrap().run(&mut f);
    let empty = |m: &Model| {
        !m.is_open() && m.view().is_none() && m.rows.is_empty() && m.shown.is_empty() && m.search.is_empty() && matches!(m.page, Page::Loading) && m.confirm().is_none()
            && m.message().is_none() && !m.has_list() && said(&m).is_none() && !m.can_change() && !m.can_clear() && m.job.is_none() && m.out.is_none() && !m.recheck
    };
    assert!(m.leave() && empty(&m));
    m.take(late);
    assert!(empty(&m), "a late answer");
    m.answer(true);
    m.clear();
    m.press(Button::DiscardLines);
    m.press(Button::ListAgain);
    m.search(&utf16_of("一"));
    m.foreground();
    assert!(!m.remove(r) && m.row(r).is_none() && !m.can_remove(r));
    assert!(empty(&m) && m.take_job().is_none() && m.take_focus().is_none(), "the buttons");
    assert_eq!(m.summary(), "2 個");
    m.count();
    serve(&mut m, &mut f);
    assert!(m.seen == Some(Seen::Status(status_of(&f))) && m.view().is_none(), "the count is of the first level");
    // Open again: from the beginning.
    m.open();
    assert!(said(&m) == Some(LOADING));
    serve(&mut m, &mut f);
    assert!(on_page(&m) == ["一一", "二二"] && row_of(&m, "一一") != r && m.edits().len() == 2);
}

/// Anything in any order, with anything going wrong. Never a word that was not pressed; no removal that is dropped without a word; nothing hangs; and the rows
/// on the screen are those of the list.
#[test]
fn any_order_of_events() {
    let mut rng = Rng::new(0x496_0a11);
    let (mut removals, mut told, mut left) = (0u32, 0u32, 0u32);
    for round in 0..20_000 {
        rng.round = round;
        let n = rng.below(7);
        let words: Vec<String> = (0..n).map(|i| format!("{}心", char::from_u32(0x4E10 + i as u32).unwrap())).collect();
        let mut f = Fake::new(&words.iter().map(|w| &**w).collect::<Vec<_>>());
        let mut m = Model::new(true, 500);
        let mut drawn = Vec::new();
        // The words that were pressed, and of those the ones nothing was said about yet.
        let (mut pressed, mut owed): (Vec<Vec<u16>>, Vec<Vec<u16>>) = (Vec::new(), Vec::new());
        let mut out: Vec<Reply> = Vec::new();
        m.open();
        for turn in 0..rng.below(40) + 5 {
            match rng.below(16) {
                0..=4 => {
                    if let Some(r) = (!drawn.is_empty()).then(|| *rng.pick(&drawn)) {
                        let w = m.row(r).map(|(_, w, _)| w.to_vec());
                        if m.remove(r) {
                            let w = w.unwrap();
                            assert!(!owed.contains(&w) || !m.queue.is_empty());
                            pressed.push(w.clone());
                            owed.push(w);
                        }
                    }
                }
                5..=8 => {
                    if let Some(j) = m.take_job() {
                        for _ in 0..3 {
                            f.faults.push_back(*rng.pick(&[No, No, No, No, No, Changed, NoAnswer, Lost, NotRunning, Code(FAILED)]));
                        }
                        let r = if rng.below(12) == 0 { j.unanswered() } else { j.run(&mut f) };
                        f.faults.clear();
                        out.push(r);
                    }
                }
                9..=12 => {
                    if !out.is_empty() {
                        let i = rng.below(out.len());
                        m.take(out.remove(i));
                    }
                }
                13 => m.foreground(),
                14 if rng.below(3) == 0 => match rng.below(6) {
                    0 | 1 => m.add(&utf16_of(rng.pick(&["加一", "加二", "", "x"])), &utf16_of("ㄐㄧㄚ")),
                    2 => {
                        f.file = rng.pick(&[Err(FileError::Size), Ok("a\t加三\nx".into()), Ok("a\t加四".into())]).clone();
                        pick(&mut m);
                    }
                    3 => m.import_how(rng.below(3) as u8, 1),
                    4 => m.import_cancel(),
                    _ => _ = m.import_confirm(),
                },
                14 => match rng.below(6) {
                    0 => m.search(&utf16_of(if rng.below(2) == 0 { "心" } else { "一" })),
                    1 => m.search(&[]),
                    2 => m.press(Button::ListAgain),
                    3 => f.change(),
                    4 => m.press(Button::ReadFileAgain),
                    _ => {
                        let broken = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..Status::default() };
                        let closed = Status { state: STATE_CLOSED, ..Status::default() };
                        f.status = if f.status.state == STATE_READY { *rng.pick(&[broken, closed]) } else { Status { state: STATE_READY, ..Status::default() } };
                    }
                },
                _ => {
                    if turn > 10 && rng.below(4) == 0 {
                        let no_list = m.status().is_none();
                        if m.leave() && no_list {
                            owed.clear(); // the user goes while the page says that it cannot read the words
                        }
                    }
                }
            }
            if m.message().is_some_and(|s| [REMOVE_FAILED, REMOVE_UNAVAILABLE, REMOVE_CHANGED].contains(&s)) {
                told += 1;
                owed.retain(|w| m.queue.iter().any(|q| *q.word == *w));
            }
            if m.is_open() {
                draw(&mut m, &mut drawn);
            } else {
                // Left, on a click or when what was out had worked.
                left += 1;
                assert!(out.iter().all(|r| m.out.as_ref().is_none_or(|o| o.number != r.number)));
                break;
            }
        }
        for r in out {
            m.take(r);
        }
        // All is well again.
        f.status = Status { state: STATE_READY, ..Status::default() };
        serve(&mut m, &mut f);
        let was_open = m.is_open();
        if was_open {
            m.foreground();
            serve(&mut m, &mut f);
            assert!(m.can_change() && m.status() == Some(status_of(&f)), "nothing hangs");
            if m.message().is_some_and(|s| [REMOVE_FAILED, REMOVE_UNAVAILABLE, REMOVE_CHANGED].contains(&s)) {
                owed.clear();
            }
        }
        for w in &f.removed {
            let i = pressed.iter().position(|p| p == w).expect("a word that was pressed");
            pressed.remove(i);
            removals += 1;
        }
        assert!(f.words.iter().all(|w| !owed.contains(&w.word)), "a removal that was dropped without a word");
    }
    assert!(removals > 5_000 && told > 1_000 && left > 200, "{removals} {told} {left}");
}

#[test]
fn message_is_error_tracks_say_validation_tell_and_unsay_without_blocking_leave() {
    let mut f = Fake::new(&["一心"]);
    let mut m = opened(&mut f);
    assert!(!m.message_is_error());

    // Validation error in add() sets message_is_error without setting unread.
    m.add(&[], &[]);
    assert_eq!(m.message(), Some(TYPE_BOTH));
    assert!(m.message_is_error());
    assert!(!m.unread, "validation error must not set unread");
    assert!(m.leave());

    // ReadFileAgain retry failure (STILL_UNAVAILABLE) sets message_is_error without setting unread.
    let mut f_unavail = Fake::new(&[]);
    f_unavail.status = Status { state: 2, reason: 6, ..Status::default() };
    let mut m_unavail = opened(&mut f_unavail);
    m_unavail.press(Button::ReadFileAgain);
    serve(&mut m_unavail, &mut f_unavail);
    assert_eq!(m_unavail.message(), Some(STILL_UNAVAILABLE));
    assert!(m_unavail.message_is_error());
    assert!(!m_unavail.unread, "retry-unavailable error must not set unread");

    // In-flight leave() during ReadFileAgain still closes on STILL_UNAVAILABLE (would stay open if say() were used).
    m_unavail.press(Button::ReadFileAgain);
    assert!(!m_unavail.leave(), "leave waits while ReadFileAgain is in flight");
    serve(&mut m_unavail, &mut f_unavail);
    assert!(!m_unavail.is_open(), "STILL_UNAVAILABLE must not block an in-flight leave()");

    // Re-open, trigger an operation failure via say(), verify message_is_error is true, then clear on tell() and unsay().
    m = opened(&mut f);
    m.say(REMOVE_FAILED);
    assert!(m.message_is_error());
    m.tell(CLEARED);
    assert!(!m.message_is_error());
    m.say(REMOVE_FAILED);
    assert!(m.message_is_error());
    m.unsay();
    assert!(!m.message_is_error());
}
