//! 詞彙排序查詢 in the settings window (docs/spec/windows-tip.md §7): how the words of one reading are ranked, and why. Read-only. The core works it out
//! behind `ClientMsg::InspectReading`; here its numbers get their words. The window only draws them.
//!
//! `Inspector` belongs to the thread of the window and never waits: what it asks is a `Job` that the window runs on a thread of its own, as for the list of
//! words (`user_words`). Only the reply to the last question is taken.
//!
//! R2: what is asked and found is text and habit of the user. No `Debug` here, and every buffer with it is zeroed when it goes.
use crate::user_words::{tidy, Host, Missing};
use shanjie_win_proto::inspect::{context_label, source_label, InspectCandidate, InspectReadingResult, DONE, INVALID, LEFT_MAX, NO_MODEL, QUERY_MAX, RULE_LABELS};
use shanjie_win_proto::wipe::{utf8_of, Zeroed};
use shanjie_win_proto::{ClientMsg, ServerMsg};
use std::fmt::{self, Write};

const ASKING: &str = "查詢中…";
const TYPE_SOMETHING: &str = "請輸入詞或注音。";
const TOO_LONG: &str = "內容太長，請只查一個詞或它的注音。";
const NOT_FOUND: &str = "查不到。輸入注音時，每個音節用空格分開，並標上聲調。";
const NO_MODEL_LOADED: &str = "語言模型沒有載入，現在不能查詢。";
const FAILED: &str = "查詢失敗，請再試一次。";
const NOT_RUNNING: &str = "請先切換到善解輸入法，再回到這裡。";
const NO_ANSWER: &str = "輸入法沒有回應，請再試一次。";
const MAY_NOT: &str = "Windows 無法把這個程式排除在當機報告之外，所以不能查詢。";
const HIDDEN: &str = "現在讀不到選字記憶與自訂詞，下面只有詞庫的排序。";
const NO_LEARNING_FILE: &str = "選字記憶的檔案現在不能用，下面沒有算進存好的記憶；自訂詞讀得到時照樣算進來。";
const CUT: &str = "結果太多，每個讀音只列出排在前面的。";

/// One question; it may take seconds.
pub(crate) struct Job {
    number: u64,
    query: Zeroed<Vec<u8>>,
    left_ctx: Zeroed<Vec<u8>>,
}

pub(crate) struct Reply {
    number: u64,
    answer: Result<Zeroed<InspectReadingResult>, Missing>,
}

impl Job {
    pub(crate) fn run(&self, host: &mut impl Host) -> Reply {
        let m = Zeroed::new(ClientMsg::InspectReading { query: self.query.to_vec(), left_ctx: self.left_ctx.to_vec() });
        let answer = host.ask(&m).and_then(|mut r| match &mut *r {
            ServerMsg::InspectReadingResult(r) => Ok(Zeroed::new(std::mem::take(r))),
            _ => Err(Missing::NoAnswer),
        });
        Reply { number: self.number, answer }
    }

    /// The reply of a job that could not be run.
    pub(crate) fn unanswered(&self) -> Reply {
        Reply { number: self.number, answer: Err(Missing::NoAnswer) }
    }
}

enum Page {
    /// Nothing was asked yet.
    Empty,
    Said(&'static str),
    Found(Zeroed<InspectReadingResult>),
}

pub(crate) struct Inspector {
    /// Whether words may be shown: this program was left out of the crash reports of Windows.
    may_list: bool,
    page: Page,
    last_number: u64,
    /// The question whose answer is awaited, and its job until the window has taken it.
    out: Option<u64>,
    job: Option<Job>,
    /// 注音鍵 is on: the keys type a reading into the box of the question (`reading_fill::key`).
    reading_keys: bool,
}

impl Inspector {
    pub(crate) fn new(may_list: bool) -> Inspector {
        Inspector { may_list, page: Page::Empty, last_number: 0, out: None, job: None, reading_keys: false }
    }

    /// 查詢 was clicked, or Enter pressed. `left`: the text before, of which the last two characters count, as when typing.
    pub(crate) fn ask(&mut self, query: &[u16], left: &[u16]) {
        self.forget();
        match self.question(query, left) {
            Ok(job) => {
                self.out = Some(job.number);
                self.job = Some(job);
                self.page = Page::Said(ASKING);
            }
            Err(why) => self.page = Page::Said(why),
        }
    }

    fn question(&mut self, query: &[u16], left: &[u16]) -> Result<Job, &'static str> {
        if !self.may_list {
            return Err(MAY_NOT);
        }
        // One unit is at most three bytes: whatever is longer than this is too long in UTF-8 as well.
        if query.len() > QUERY_MAX {
            return Err(TOO_LONG);
        }
        let query = utf8_of(&tidy(query)).filter(|q| !q.is_empty()).ok_or(TYPE_SOMETHING)?;
        if query.len() > QUERY_MAX {
            return Err(TOO_LONG);
        }
        let left_ctx = utf8_of(last_two(&tidy(left))).filter(|l| l.len() <= LEFT_MAX).ok_or(TYPE_SOMETHING)?;
        self.last_number += 1;
        Ok(Job { number: self.last_number, query, left_ctx })
    }

    /// The page is left: nothing of it is kept, and 注音鍵 is off when it is opened again.
    pub(crate) fn clear(&mut self) {
        self.forget();
        self.reading_keys = false;
    }

    /// 注音鍵 was clicked.
    pub(crate) fn set_reading_keys(&mut self, on: bool) {
        self.reading_keys = on;
    }

    pub(crate) fn reading_keys(&self) -> bool {
        self.reading_keys
    }

    fn forget(&mut self) {
        (self.page, self.out, self.job) = (Page::Empty, None, None);
    }

    /// The job to run now, once.
    pub(crate) fn take_job(&mut self) -> Option<Job> {
        self.job.take()
    }

    /// Whether it is the reply to the last question. Any other changes nothing, so what is shown can stay as it is.
    pub(crate) fn take(&mut self, r: Reply) -> bool {
        if self.out.take_if(|n| *n == r.number).is_none() {
            return false;
        }
        self.page = match r.answer {
            Ok(a) => match a.code {
                DONE if a.groups.iter().all(|g| g.candidates.is_empty()) => Page::Said(NOT_FOUND),
                DONE => Page::Found(a),
                INVALID => Page::Said(NOT_FOUND),
                NO_MODEL => Page::Said(NO_MODEL_LOADED),
                _ => Page::Said(FAILED),
            },
            Err(Missing::NotRunning) => Page::Said(NOT_RUNNING),
            Err(Missing::NoAnswer) => Page::Said(NO_ANSWER),
        };
        true
    }

    // ---- what is shown ----

    pub(crate) fn is_asking(&self) -> bool {
        self.out.is_some()
    }

    /// In place of the words.
    pub(crate) fn message(&self) -> Option<&'static str> {
        match self.page {
            Page::Said(text) => Some(text),
            Page::Empty | Page::Found(_) => None,
        }
    }

    fn found(&self) -> Option<&InspectReadingResult> {
        match &self.page {
            Page::Found(r) => Some(r),
            Page::Empty | Page::Said(_) => None,
        }
    }

    /// What the user has to know about the words that are shown.
    pub(crate) fn notice(&self, i: usize) -> Option<&'static str> {
        let r = self.found()?;
        let learned = if r.learning_unavailable { NO_LEARNING_FILE } else { HIDDEN };
        [(!r.learning_read, learned), (r.truncated, CUT)].into_iter().filter(|(there, _)| *there).map(|(_, text)| text).nth(i)
    }

    pub(crate) fn groups(&self) -> usize {
        self.found().map_or(0, |r| r.groups.len())
    }

    pub(crate) fn rows(&self, group: usize) -> usize {
        self.found().and_then(|r| r.groups.get(group)).map_or(0, |g| g.candidates.len())
    }

    pub(crate) fn reading(&self, group: usize) -> Option<&[u16]> {
        Some(&self.found()?.groups.get(group)?.reading)
    }

    fn row(&self, group: usize, row: usize) -> Option<&InspectCandidate> {
        self.found()?.groups.get(group)?.candidates.get(row)
    }

    pub(crate) fn word(&self, group: usize, row: usize) -> Option<&[u16]> {
        Some(&self.row(group, row)?.word)
    }

    pub(crate) fn rank(&self, group: usize, row: usize) -> Option<String> {
        Some(self.row(group, row)?.rank.to_string())
    }

    pub(crate) fn source(&self, group: usize, row: usize) -> Option<&'static str> {
        source_label(self.row(group, row)?.source)
    }

    /// The rules that had a part in its place, one after the other; the last is how what was learned fits the text before, if anything was.
    pub(crate) fn badge(&self, group: usize, row: usize, i: usize) -> Option<&'static str> {
        let c = self.row(group, row)?;
        let rules = RULE_LABELS.iter().filter(|(bit, _)| c.rule_flags & bit != 0).map(|(_, text)| *text);
        rules.chain(context_label(c.context_match)).nth(i)
    }

    /// The numbers behind it.
    pub(crate) fn detail(&self, group: usize, row: usize) -> Option<Zeroed<String>> {
        let c = self.row(group, row)?;
        // Written in place, with room for all of it: what a growing text leaves behind would not be zeroed. Writing to a `String` cannot fail.
        let mut text = Zeroed::new(String::with_capacity(DETAIL_MAX));
        let _ = write!(text, "分數 {}　原始分數 {}", Score(c.effective_score), Score(c.base_score));
        if c.learned_weight > 0.0 {
            let _ = write!(text, "　記憶強度 {}", Score(c.learned_weight));
        }
        if let Some((y, m, d)) = date(c.last_used_day) {
            let _ = write!(text, "　上次使用 {y}-{m:02}-{d:02}");
        }
        Some(text)
    }
}

/// The last two characters of well-formed text.
fn last_two(s: &[u16]) -> &[u16] {
    let starts = |u: &u16| !(0xDC00..0xE000).contains(u);
    let at = s.iter().enumerate().rev().filter(|(_, u)| starts(u)).map(|(i, _)| i).nth(1);
    &s[at.unwrap_or(0)..]
}

/// The longest text of `detail`, in bytes: three numbers of up to 309 digits, and what stands around them.
const DETAIL_MAX: usize = 1_100;

/// Two places; never "-0.00".
struct Score(f64);

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2}", if self.0.abs() < 0.005 { 0.0 } else { self.0 })
    }
}

/// The calendar date of a day counted from 1970-01-01 (Howard Hinnant's `civil_from_days`); `None` for 0, which stands for no day, and past the year 9999.
fn date(day: i64) -> Option<(i64, i64, i64)> {
    const LAST: i64 = 2_932_896; // 9999-12-31
    if !(1..=LAST).contains(&day) {
        return None;
    }
    let z = day + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (m, d) = (if mp < 10 { mp + 3 } else { mp - 9 }, doy - (153 * mp + 2) / 5 + 1);
    Some((yoe + era * 400 + i64::from(m <= 2), m, d))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::import_io::FileError;
    use crate::user_words::tests::Fault::{self, NoAnswer, NotReady, NotRunning};
    use shanjie_win_proto::inspect::{self, InspectGroup};
    use shanjie_win_proto::wipe::utf16_of;
    use shanjie_win_proto::{decode_client, decode_server, encode_client, encode_server};

    /// A host with one answer.
    pub(crate) struct Fixed {
        pub answer: InspectReadingResult,
        pub fault: Option<Fault>,
        pub asked: Vec<ClientMsg>,
    }

    impl Host for Fixed {
        fn ask(&mut self, m: &ClientMsg) -> Result<Zeroed<ServerMsg>, Missing> {
            self.asked.push(decode_client(&Zeroed::new(encode_client(1, m).unwrap())).expect("a question the host takes").1);
            match self.fault {
                Some(NotRunning) => Err(Missing::NotRunning),
                Some(NotReady) => Ok(Zeroed::new(ServerMsg::NotReady)),
                Some(_) => Err(Missing::NoAnswer),
                None => {
                    let f = Zeroed::new(encode_server(1, &Zeroed::new(ServerMsg::InspectReadingResult(self.answer.clone()))).unwrap());
                    Ok(Zeroed::new(decode_server(&f).expect("an answer the settings app takes").1))
                }
            }
        }

        fn read_file(&mut self, _: &[u16]) -> Result<Zeroed<Vec<u8>>, FileError> {
            panic!("no file")
        }

        fn clear_files(&mut self) -> bool {
            panic!("nothing is cleared")
        }
    }

    pub(crate) fn two_words() -> InspectReadingResult {
        let first = InspectCandidate {
            word: utf16_of("閱心"),
            rank: 1,
            source: inspect::SRC_USER_WORD,
            rule_flags: inspect::RULE_USER_WORD | inspect::RULE_CONTEXT_LEARN | inspect::RULE_DECAYED,
            context_match: inspect::CTX_EXACT,
            base_score: -12.345,
            effective_score: -0.001,
            learned_weight: 0.756,
            last_used_day: 20_817,
        };
        let second = InspectCandidate { word: utf16_of("越新"), rank: 2, source: 0, rule_flags: 0, context_match: 0, effective_score: -12.345, learned_weight: 0.0, last_used_day: 0, ..first.clone() };
        InspectReadingResult { code: DONE, learning_read: true, learning_unavailable: false, truncated: false, groups: vec![InspectGroup { reading: utf16_of("ㄩㄝˋ ㄒㄧㄣ"), candidates: vec![first, second] }] }
    }

    pub(crate) fn host(answer: InspectReadingResult) -> Fixed {
        Fixed { answer, fault: None, asked: vec![] }
    }

    fn asked(f: &mut Fixed, query: &str, left: &str) -> Inspector {
        let mut i = Inspector::new(true);
        i.ask(&utf16_of(query), &utf16_of(left));
        if let Some(j) = i.take_job() {
            assert!(i.is_asking() && i.message() == Some(ASKING) && i.take_job().is_none());
            i.take(j.run(f));
        }
        assert!(!i.is_asking());
        i
    }

    #[test]
    fn the_answer_is_shown_in_words() {
        let mut f = host(two_words());
        let i = asked(&mut f, "  ㄩㄝˋ\u{3000}\tㄒㄧㄣ\n", "這是很長的前文😀好 ");
        let sent = ClientMsg::InspectReading { query: "ㄩㄝˋ ㄒㄧㄣ".as_bytes().to_vec(), left_ctx: "😀好".as_bytes().to_vec() };
        assert!(f.asked == [sent], "one space between the syllables, and two characters before");
        assert_eq!((i.message(), i.notice(0), i.groups(), i.rows(0), i.rows(1)), (None, None, 1, 2, 0));
        assert!(i.reading(0) == Some(&utf16_of("ㄩㄝˋ ㄒㄧㄣ")) && i.word(0, 0) == Some(&utf16_of("閱心")) && i.word(0, 1) == Some(&utf16_of("越新")));
        assert_eq!((i.rank(0, 0).as_deref(), i.rank(0, 1).as_deref()), (Some("1"), Some("2")));
        assert_eq!((i.source(0, 0), i.source(0, 1)), (Some("自訂詞"), Some("詞庫")));
        let badges = |row| (0..).map_while(|n| i.badge(0, row, n)).collect::<Vec<_>>();
        assert_eq!(badges(0), ["自訂詞", "照前文記得", "記憶已變淡", "前文相同"]);
        assert!(badges(1).is_empty());
        assert_eq!(i.detail(0, 0).as_deref().map(String::as_str), Some("分數 0.00　原始分數 -12.35　記憶強度 0.76　上次使用 2026-12-30"));
        assert_eq!(i.detail(0, 1).as_deref().map(String::as_str), Some("分數 -12.35　原始分數 -12.35"), "nothing was learned about it");
        assert!(i.word(0, 2).is_none() && i.word(1, 0).is_none() && i.reading(1).is_none() && i.detail(9, 9).is_none() && i.badge(0, 9, 0).is_none());
    }

    #[test]
    fn what_is_left_out_is_said() {
        for (learning_read, truncated, want) in [(true, false, &[][..]), (false, false, &[HIDDEN]), (true, true, &[CUT]), (false, true, &[HIDDEN, CUT])] {
            let i = asked(&mut host(InspectReadingResult { learning_read, truncated, ..two_words() }), "閱心", "");
            assert_eq!((0..).map_while(|n| i.notice(n)).collect::<Vec<_>>(), want);
        }
        // The words of the user still rank without the other file, and the text does not say otherwise.
        let i = asked(&mut host(InspectReadingResult { learning_read: false, learning_unavailable: true, ..two_words() }), "閱心", "");
        assert!(i.notice(0) == Some(NO_LEARNING_FILE) && i.notice(1).is_none() && i.source(0, 0) == Some("自訂詞"));
    }

    #[test]
    fn why_there_are_no_words_is_said() {
        for (code, text) in [(DONE, NOT_FOUND), (INVALID, NOT_FOUND), (NO_MODEL, NO_MODEL_LOADED), (inspect::FAILED, FAILED)] {
            assert_eq!(asked(&mut host(InspectReadingResult::failed(code, true)), "閱心", "").message(), Some(text), "code {code}");
        }
        for (fault, text) in [(NotRunning, NOT_RUNNING), (NoAnswer, NO_ANSWER), (NotReady, NO_ANSWER)] {
            assert_eq!(asked(&mut Fixed { fault: Some(fault), ..host(two_words()) }, "閱心", "").message(), Some(text));
        }
        let mut empty = two_words();
        empty.groups[0].candidates.clear();
        assert_eq!(asked(&mut host(empty), "ㄩㄝˋ ㄒㄧㄣ", "").message(), Some(NOT_FOUND), "a reading without words");
    }

    /// Nothing is sent that the host would not take, or when the program may not hold words.
    #[test]
    fn what_cannot_be_asked_is_not_sent() {
        let mut f = host(two_words());
        for (query, text) in [("", TYPE_SOMETHING), (" \u{3000}\t", TYPE_SOMETHING), (&"字".repeat(43), TOO_LONG), (&"a".repeat(129), TOO_LONG), (&"字".repeat(5_000), TOO_LONG)] {
            assert_eq!(asked(&mut f, query, "").message(), Some(text));
        }
        let mut i = Inspector::new(true);
        i.ask(&[0xD800], &[]);
        assert!(i.message() == Some(TYPE_SOMETHING) && i.take_job().is_none());
        let mut i = Inspector::new(false);
        i.ask(&utf16_of("閱心"), &[]);
        assert!(i.message() == Some(MAY_NOT) && i.take_job().is_none() && !i.is_asking());
        assert!(f.asked.is_empty());
        for query in ["字".repeat(42), "a".repeat(128)] {
            assert_eq!(asked(&mut f, &query, "").message(), None);
        }
        assert_eq!(f.asked.len(), 2);
    }

    #[test]
    fn only_the_last_question_is_answered() {
        let mut f = host(two_words());
        let mut i = Inspector::new(true);
        i.ask(&utf16_of("一"), &[]);
        let first = i.take_job().unwrap().run(&mut f);
        i.ask(&utf16_of("二"), &[]);
        let second = i.take_job().unwrap();
        assert!(!i.take(first));
        assert!(i.is_asking() && i.groups() == 0, "an answer to an earlier question");
        assert!(i.take(second.run(&mut f)));
        assert_eq!(i.groups(), 1);
        assert!(!i.take(second.run(&mut f)) && i.groups() == 1, "nor does one that comes after the answer change it");
        i.clear();
        assert!(!i.take(second.run(&mut f)));
        assert!(i.groups() == 0 && i.message().is_none(), "nor one that comes after the page was left");
        i.ask(&utf16_of("三"), &[]);
        let j = i.take_job().unwrap();
        i.take(j.unanswered());
        assert_eq!(i.message(), Some(NO_ANSWER));
    }

    #[test]
    fn the_reading_keys_are_off_until_they_are_wanted_and_when_the_page_is_left() {
        let mut f = host(two_words());
        let mut i = Inspector::new(true);
        assert!(!i.reading_keys());
        i.set_reading_keys(true);
        i.ask(&utf16_of("ㄇㄚ˙"), &[]);
        let j = i.take_job().unwrap();
        assert!(i.take(j.run(&mut f)) && i.reading_keys(), "one question after the other");
        i.set_reading_keys(false);
        assert!(!i.reading_keys() && i.groups() == 1, "what was found stays");
        i.set_reading_keys(true);
        i.clear();
        assert!(!i.reading_keys());
    }

    #[test]
    fn the_days_are_those_of_the_calendar() {
        for (day, want) in [(1, (1970, 1, 2)), (59, (1970, 3, 1)), (789, (1972, 2, 29)), (11_016, (2000, 2, 29)), (20_817, (2026, 12, 30)), (47_540, (2100, 2, 28)), (47_541, (2100, 3, 1)), (2_932_896, (9999, 12, 31))] {
            assert_eq!(date(day), Some(want), "{day}");
        }
        assert!([0, -1, i64::MIN, 2_932_897, i64::MAX].iter().all(|d| date(*d).is_none()));
        // Every day is the one after the day before.
        let mut last = (1970, 1, 1);
        for day in 1..60_000 {
            let (y, m, d) = date(day).unwrap();
            assert!((y, m, d) > last && (d == last.2 + 1 || (d == 1 && last.2 >= 28)) && (1..=12).contains(&m));
            last = (y, m, d);
        }
    }

    #[test]
    fn numbers_have_two_places() {
        for (n, s) in [(0.0, "0.00"), (-0.0, "0.00"), (-0.004, "0.00"), (-0.006, "-0.01"), (1.005, "1.00"), (-12.5, "-12.50")] {
            assert_eq!(Score(n).to_string(), s);
        }
        let mut longest = two_words();
        let c = &mut longest.groups[0].candidates[0];
        (c.base_score, c.effective_score, c.learned_weight, c.last_used_day) = (f64::MIN, f64::MIN, f64::MAX, 2_932_896);
        let text = asked(&mut host(longest), "閱心", "").detail(0, 0).unwrap();
        assert!(text.len() > 900 && text.capacity() == DETAIL_MAX, "it never grew: {}", text.len());
        assert_eq!([&[][..], &utf16_of("a"), &utf16_of("ab"), &utf16_of("abc"), &utf16_of("a😀b"), &utf16_of("😀😀😀")].map(|s| String::from_utf16(last_two(s)).unwrap()), ["", "a", "ab", "bc", "😀b", "😀😀"]);
    }
}
