//! The keys of a field for readings against the core's own layouts, and `Fill` with its jobs against a host that knows a few words.
use super::*;
use crate::import_io::FileError;
use crate::user_words::Missing;
use shanjie_core::engine::Layout;
use shanjie_win_proto::inspect::{InspectCandidate, InspectGroup, FAILED, INVALID, NO_MODEL};
use shanjie_win_proto::wipe::utf16_of;
use shanjie_win_proto::{decode_client, decode_server, encode_client, encode_server};

const VK_0: u32 = 0x30;
const VK_A: u32 = 0x41;
const PLAIN: Mods = Mods { shift: false, other: false };

/// The virtual key of a US key cap.
fn vk(cap_of: char) -> u32 {
    (0..=0xFF).find(|v| cap(*v) == Some(cap_of)).unwrap_or_else(|| panic!("no key for {cap_of}"))
}

#[test]
fn every_key_types_what_it_types_in_the_input_method() {
    for (layout, core) in [(0, Layout::Standard), (1, Layout::Eten)] {
        let (mut symbols, mut tones) = (0, 0);
        for c in ('!'..='~').filter(|c| !c.is_ascii_uppercase() && !"~!@#$%^&*()_+{}|:\"<>?".contains(*c)) {
            let tone = ['ˊ', 'ˇ', 'ˋ', '˙'].into_iter().find(|m| core.key_of_tone(*m) == Some(c));
            let want = match (core.symbol_of(c), tone) {
                (Some((_, symbol)), None) => {
                    symbols += 1;
                    Press::Insert { space: false, symbol }
                }
                (None, Some(symbol)) => {
                    tones += 1;
                    Press::Insert { space: false, symbol }
                }
                (None, None) => Press::Nothing,
                _ => panic!("{c} does two things"),
            };
            assert!(key(layout, vk(c), PLAIN, None) == want, "{c} in layout {layout}");
        }
        assert_eq!((symbols, tones), (37, 4));
    }
}

#[test]
fn everything_but_the_plain_keys_goes_its_usual_way() {
    let ours = |v: u32| matches!(v, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDE | 0xE2);
    for v in 0..=0x1FF {
        // Among them Backspace, Tab, Enter, Esc, End, Home, the arrows, Delete, the number pad, and what an input method has taken (0xE5).
        assert_eq!(key(0, v, PLAIN, Some(0x02CB)) == Press::Pass, !ours(v), "virtual key {v:#x}");
        for layout in 0..=4 {
            let with = |shift, other| key(layout, v, Mods { shift, other }, Some(0x3105));
            assert!(with(false, true) == Press::Pass && with(true, true) == Press::Pass, "a shortcut, {v:#x}");
            assert!(with(true, false) == if layout < 2 && ours(v) { Press::Nothing } else { Press::Pass }, "a capital letter or another mark, {v:#x}");
            assert!(layout < 2 || with(false, false) == Press::Pass, "a Pinyin layout, {v:#x}");
        }
    }
    assert!(key(0, VK_A, PLAIN, Some(0x02CB)) == Press::Insert { space: true, symbol: 'ㄇ' } && key(1, VK_0 + 1, PLAIN, None) == Press::Insert { space: false, symbol: '˙' });
    // What is before the caret may be half of a character.
    assert!(key(0, 0x20, PLAIN, Some(0xDE00)) == Press::Insert { space: false, symbol: ' ' });
}

/// A host that knows these words, each with its readings.
#[derive(Default)]
pub(crate) struct Knows {
    pub(crate) words: Vec<(&'static str, &'static [&'static str])>,
    pub(crate) asked: Vec<String>,
    /// The question that goes wrong, counted from 0, and how.
    fault: Option<(usize, Result<u8, Missing>)>,
}

impl Host for Knows {
    fn ask(&mut self, m: &ClientMsg) -> Result<Zeroed<ServerMsg>, Missing> {
        // What the host has of it is its own.
        let _p = crate::freed::pause();
        let (_, ClientMsg::InspectReading { query, left_ctx }) = decode_client(&encode_client(1, m).unwrap()).expect("a question the host takes") else {
            panic!("another question")
        };
        assert!(left_ctx.is_empty());
        let query = String::from_utf8(query).unwrap();
        let number = self.asked.len();
        self.asked.push(query.clone());
        let r = match self.fault.filter(|(n, _)| *n == number) {
            Some((_, Err(why))) => return Err(why),
            Some((_, Ok(code))) => InspectReadingResult::failed(code, true),
            None => {
                let candidate = InspectCandidate {
                    word: utf16_of(&query),
                    rank: 1,
                    source: 0,
                    rule_flags: 0,
                    context_match: 0,
                    base_score: -1.0,
                    effective_score: -1.0,
                    learned_weight: 0.0,
                    last_used_day: 0,
                };
                let readings = self.words.iter().find(|(w, _)| *w == query).map_or(&[][..], |(_, r)| r);
                let groups = readings.iter().map(|r| InspectGroup { reading: utf16_of(r), candidates: vec![candidate.clone()] }).collect();
                InspectReadingResult { code: DONE, learning_read: true, learning_unavailable: false, truncated: false, groups }
            }
        };
        let answer = decode_server(&encode_server(1, &ServerMsg::InspectReadingResult(r)).unwrap()).expect("an answer the settings app takes").1;
        Ok(Zeroed::new(answer))
    }

    fn read_file(&mut self, _: &[u16]) -> Result<Zeroed<Vec<u8>>, FileError> {
        panic!("no file")
    }

    fn clear_files(&mut self) -> bool {
        panic!("nothing is cleared")
    }
}

pub(crate) fn host() -> Knows {
    let words: Vec<(&str, &[&str])> = vec![
        ("銀行", &["ㄧㄣˊ ㄏㄤˊ"]),
        ("銀", &["ㄧㄣˊ"]),
        ("行", &["ㄒㄧㄥˊ", "ㄏㄤˊ"]),
        ("閱", &["ㄩㄝˋ"]),
        ("心", &["ㄒㄧㄣ"]),
        ("天", &["ㄊㄧㄢ"]),
        ("好天", &["ㄏㄠˇ"]),
        ("好", &["ㄏㄠˇ ㄏㄠˇ", "ㄏㄠˇ"]),
        ("𠮷", &["ㄐㄧˊ"]),
    ];
    Knows { words, ..Knows::default() }
}

/// The two boxes and what drives them, as the window does.
struct Page {
    fill: Fill,
    word: String,
    reading: String,
    composing: bool,
    /// The timer runs.
    waits: bool,
}

impl Page {
    fn new() -> Page {
        Page { fill: Fill::new(true), word: String::new(), reading: String::new(), composing: false, waits: false }
    }

    fn put(&mut self) {
        self.reading = String::from_utf16(self.fill.reading()).unwrap();
    }

    fn changed(&mut self) {
        let d = self.fill.seen(&utf16_of(&self.word), &utf16_of(&self.reading), self.composing);
        if d.put {
            self.put();
        }
        self.waits = d.wait;
        // The window hears of its own change as well, and later.
        let again = self.fill.seen(&utf16_of(&self.word), &utf16_of(&self.reading), self.composing);
        assert_eq!(again, Do { put: false, ..d });
    }

    fn word(&mut self, w: &str) {
        self.word = w.into();
        self.changed();
    }

    /// The user changes 注音.
    fn reading(&mut self, r: &str) {
        self.reading = r.into();
        self.changed();
    }

    fn job(&mut self) -> Option<Job> {
        std::mem::take(&mut self.waits).then(|| self.fill.ask()).flatten()
    }

    fn reply(&mut self, r: Reply) -> bool {
        self.changed();
        let put = self.fill.take(r);
        if put {
            self.put();
            self.changed();
        }
        put
    }

    fn look_up(&mut self, host: &mut Knows) {
        if let Some(j) = self.job() {
            self.reply(j.run(host));
        }
    }

    fn typed(word: &str, host: &mut Knows) -> Page {
        let mut p = Page::new();
        p.word(word);
        p.look_up(host);
        p
    }
}

#[test]
fn a_known_word_brings_its_own_reading() {
    let mut h = host();
    assert_eq!(Page::typed("銀行", &mut h).reading, "ㄧㄣˊ ㄏㄤˊ", "not that of 行 alone");
    assert_eq!(h.asked, ["銀行"]);
    assert_eq!(Page::typed("\u{3000}銀行 ", &mut h).reading, "ㄧㄣˊ ㄏㄤˊ");
}

#[test]
fn an_unknown_word_brings_those_of_its_characters() {
    let mut h = host();
    assert_eq!(Page::typed("閱心", &mut h).reading, "ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(h.asked, ["閱心", "閱", "心"]);
    h.asked.clear();
    assert_eq!(Page::typed("天天心天", &mut h).reading, "ㄊㄧㄢ ㄊㄧㄢ ㄒㄧㄣ ㄊㄧㄢ");
    assert_eq!(h.asked, ["天天心天", "天", "心"], "each character once");
    h.asked.clear();
    // Readings that do not fit are passed over: one syllable for two characters, two for one.
    assert_eq!(Page::typed("好天", &mut h).reading, "ㄏㄠˇ ㄊㄧㄢ");
    assert_eq!(Page::typed("𠮷心", &mut h).reading, "ㄐㄧˊ ㄒㄧㄣ", "a character of two units");
}

#[test]
fn what_cannot_be_found_leaves_the_box_empty() {
    assert_eq!(Page::typed("閱兵", &mut host()).reading, "", "half a reading is none");
    for fault in [Err(Missing::NotRunning), Err(Missing::NoAnswer), Ok(NO_MODEL), Ok(FAILED), Ok(INVALID)] {
        for at in 0..3 {
            let mut h = Knows { fault: Some((at, fault)), ..host() };
            assert_eq!(Page::typed("閱心", &mut h).reading, "");
            assert_eq!(h.asked.len(), at + 1, "nobody is asked again after that");
        }
    }
    let mut p = Page::new();
    p.word("閱心");
    let j = p.job().unwrap();
    assert!(!p.reply(j.unanswered()) && p.reading.is_empty());
}

#[test]
fn only_what_can_be_a_word_is_looked_up() {
    for no in ["", "心", "天天天天天天天天天", "閱心a", "閱 心", "ㄩㄝˋㄒㄧㄣ", "閱，心", "かな"] {
        let mut p = Page::new();
        p.word(no);
        assert!(!p.waits && p.fill.ask().is_none(), "{no}");
    }
    for yes in ["天天", "天天天天天天天天", "〇一", "𠮷𠮷"] {
        let mut p = Page::new();
        p.word(yes);
        assert!(p.waits, "{yes}");
    }
    let lone = [0xD800, 0x5929];
    assert_eq!(Fill::new(true).seen(&lone, &[], false), Do { put: false, wait: false });
    // Not when the program may not hold words.
    let mut f = Fill::new(false);
    assert_eq!(f.seen(&utf16_of("銀行"), &[], false), Do { put: false, wait: false });
    assert!(f.ask().is_none());
}

#[test]
fn a_reading_goes_with_its_word() {
    let mut h = host();
    let mut p = Page::typed("銀行", &mut h);
    p.word("銀行員");
    assert!(p.reading.is_empty() && p.waits, "the reading of 銀行 is not that of another word");
    p.look_up(&mut h);
    assert_eq!(p.reading, "", "員 is not known here, and nothing of the other word is left");
    p.word("閱心");
    p.look_up(&mut h);
    assert_eq!(p.reading, "ㄩㄝˋ ㄒㄧㄣ");
    p.word(" 閱心 ");
    assert!(p.reading == "ㄩㄝˋ ㄒㄧㄣ" && !p.waits, "still the same word");
    p.word("");
    assert!(p.reading.is_empty() && !p.waits);
}

#[test]
fn what_the_user_typed_is_left_alone() {
    let mut h = host();
    let mut p = Page::typed("行心", &mut h);
    assert_eq!(p.reading, "ㄒㄧㄥˊ ㄒㄧㄣ");
    p.reading("ㄏㄤˊ ㄒㄧㄣ");
    h.asked.clear();
    for w in ["行心天", "天", "", "銀行"] {
        p.word(w);
        assert!(p.reading == "ㄏㄤˊ ㄒㄧㄣ" && !p.waits, "{w}");
    }
    // The box is emptied: nothing comes back into it by itself, until there is another word.
    p.reading("");
    assert!(!p.waits && p.reading.is_empty());
    p.word("閱心");
    p.look_up(&mut h);
    assert_eq!((p.reading.as_str(), h.asked.len()), ("ㄩㄝˋ ㄒㄧㄣ", 3));
}

#[test]
fn a_late_reply_is_dropped() {
    let mut h = host();
    // Another word has come.
    let mut p = Page::new();
    p.word("銀行");
    let first = p.job().unwrap().run(&mut h);
    p.word("閱心");
    assert!(!p.reply(first) && p.reading.is_empty() && p.waits);
    let second = p.job().unwrap();
    // The same word again is another lookup.
    p.word("銀行");
    p.word("閱心");
    let third = p.job().unwrap();
    assert!(!p.reply(second.run(&mut h)));
    assert!(p.reply(third.run(&mut h)) && !p.reply(third.run(&mut h)));
    assert_eq!(p.reading, "ㄩㄝˋ ㄒㄧㄣ");

    // The user was faster, also when the window has not heard of the change before the reply.
    let mut p = Page::new();
    p.word("銀行");
    let j = p.job().unwrap();
    p.reading = "ㄧ".into();
    assert!(!p.reply(j.run(&mut h)) && p.reading == "ㄧ");
    // Or has typed something and taken it back.
    let mut p = Page::new();
    p.word("銀行");
    let j = p.job().unwrap();
    p.reading("ㄧ");
    p.reading("");
    assert!(!p.reply(j.run(&mut h)) && p.reading.is_empty());
    // The page was left and opened again with the same word.
    let mut p = Page::new();
    p.word("銀行");
    let j = p.job().unwrap();
    p.fill.clear();
    p.changed();
    assert!(!p.reply(j.run(&mut h)) && p.waits);
}

#[test]
fn nothing_is_looked_up_while_an_input_method_is_at_work() {
    let mut h = host();
    let mut p = Page::typed("銀行", &mut h);
    h.asked.clear();
    p.composing = true;
    for w in ["銀行ㄩㄝˋ", "閱", "閱心"] {
        p.word(w);
        assert!(!p.waits && p.reading.is_empty(), "{w}");
    }
    p.composing = false;
    p.changed();
    assert!(p.waits && h.asked.is_empty());
    p.look_up(&mut h);
    assert_eq!(p.reading, "ㄩㄝˋ ㄒㄧㄣ");
}

#[test]
fn the_next_word_starts_afresh_after_one_was_added() {
    let mut h = host();
    let mut p = Page::typed("行心", &mut h);
    p.reading("ㄏㄤˊ ㄒㄧㄣ");
    // It was added; both boxes are cleared.
    (p.word, p.reading) = (String::new(), String::new());
    p.fill.clear();
    p.changed();
    assert!(!p.waits);
    p.word("銀行");
    p.look_up(&mut h);
    assert_eq!(p.reading, "ㄧㄣˊ ㄏㄤˊ");

    // The next word was typed while the answer was awaited: only 注音 is cleared, and that word gets its reading.
    let mut p = Page::typed("行心", &mut h);
    p.reading("ㄏㄤˊ ㄒㄧㄣ");
    p.word("閱心");
    assert!(!p.waits);
    p.reading = String::new();
    p.fill.clear();
    p.changed();
    p.look_up(&mut h);
    assert_eq!(p.reading, "ㄩㄝˋ ㄒㄧㄣ");
}
