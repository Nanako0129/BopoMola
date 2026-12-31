//! 注音 on the page 自訂詞 (docs/spec/windows-tip.md §7): what the keys type into it, and the reading that comes by itself for the word in 詞.
//!
//! `Fill` belongs to the thread of the window and never waits: the window tells it what is in the two boxes, waits a moment, and runs its `Job` on a thread
//! of its own. The job only asks what 詞彙排序查詢 asks (`ClientMsg::InspectReading`), so nothing waits for it and nothing is changed by it. When it finds
//! nothing, or nobody answers, 注音 stays empty and nothing is said: the user types it, as before.
//!
//! R2: both boxes hold text of the user. No `Debug` here, and every buffer with it is zeroed when it goes.
use crate::user_words::{tidy, Host};
use shanjie_win_proto::inspect::{InspectReadingResult, DONE};
use shanjie_win_proto::reading_keys::{press, Press};
use shanjie_win_proto::wipe::{utf8_of, Zeroed};
use shanjie_win_proto::{ClientMsg, ServerMsg};

// ---- the keys ----

/// The cap of a key on a US keyboard, as the text service has it (`windows/tip/src/keys.rs`), so that a key types here what it types in 善解. The number
/// pad is not in it and types its numbers.
fn cap(vk: u32) -> Option<char> {
    const OEM: [(u32, char); 12] = [
        (0xBA, ';'),
        (0xBB, '='),
        (0xBC, ','),
        (0xBD, '-'),
        (0xBE, '.'),
        (0xBF, '/'),
        (0xC0, '`'),
        (0xDB, '['),
        (0xDC, '\\'),
        (0xDD, ']'),
        (0xDE, '\''),
        (0xE2, '\\'), // VK_OEM_102, the key beside the left Shift of a European keyboard
    ];
    match vk {
        0x20 | 0x30..=0x39 => char::from_u32(vk),
        0x41..=0x5A => char::from_u32(vk + 0x20),
        _ => OEM.iter().find(|(v, _)| *v == vk).map(|(_, c)| *c),
    }
}

/// What is held down together with a key.
#[derive(Clone, Copy)]
pub(crate) struct Mods {
    pub(crate) shift: bool,
    /// Ctrl, Alt or the Windows key.
    pub(crate) other: bool,
}

/// What the key `vk` does to a field for readings. With Ctrl, Alt or the Windows key it is a shortcut and goes its way. With Shift alone it is a capital letter
/// or another mark, which no reading has in it either, and an input method would begin a word of English with it. `before`: the UTF-16 unit before the selection.
pub(crate) fn key(layout: u8, vk: u32, mods: Mods, before: Option<u16>) -> Press {
    let Some(c) = cap(vk).filter(|_| !mods.other) else { return Press::Pass };
    // Half of a surrogate pair is no tone mark and no space, which is all that matters.
    match press(layout, c, before.map(|u| char::from_u32(u32::from(u)).unwrap_or(char::REPLACEMENT_CHARACTER))) {
        Press::Insert { .. } if mods.shift => Press::Nothing,
        p => p,
    }
}

// ---- the reading of the word ----

/// The core's `learn::is_han`: what a word may be made of.
fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF | 0x2A700..=0x2EBEF
        | 0x30000..=0x3134F | 0x2F800..=0x2FA1F | 0x3007)
}

/// Whether the core would take `word` as a word of the user: two to eight Han characters.
fn is_word(word: &[u16]) -> bool {
    let mut n = 0;
    char::decode_utf16(word.iter().copied()).all(|c| {
        n += 1;
        c.is_ok_and(is_han)
    }) && (2..=8).contains(&n)
}

/// The characters of well-formed text.
fn characters(s: &[u16]) -> impl Iterator<Item = &[u16]> {
    s.chunk_by(|a, b| (0xD800..0xDC00).contains(a) && (0xDC00..0xE000).contains(b))
}

/// One word to look up; it may take seconds.
pub(crate) struct Job {
    number: u64,
    word: Zeroed<Vec<u16>>,
}

pub(crate) struct Reply {
    number: u64,
    reading: Option<Zeroed<Vec<u16>>>,
}

impl Job {
    pub(crate) fn run(&self, host: &mut impl Host) -> Reply {
        Reply { number: self.number, reading: reading_of(host, &self.word) }
    }

    /// The reply of a job that could not be run.
    pub(crate) fn unanswered(&self) -> Reply {
        Reply { number: self.number, reading: None }
    }
}

/// The reading of `word`: its own when it is known (銀行 is not read as 銀 and 行 are), or else that of each character.
fn reading_of(host: &mut impl Host, word: &[u16]) -> Option<Zeroed<Vec<u16>>> {
    let whole = first_reading(&mut *ask(host, word)?, characters(word).count());
    if whole.is_some() {
        return whole;
    }
    let mut found: Vec<(&[u16], Zeroed<Vec<u16>>)> = Vec::new();
    for c in characters(word) {
        if !found.iter().any(|(known, _)| *known == c) {
            found.push((c, first_reading(&mut *ask(host, c)?, 1)?));
        }
    }
    let of = |c: &[u16]| found.iter().find(|(known, _)| *known == c).map(|(_, r)| &r[..]);
    // In one allocation: what a growing one leaves behind would not be zeroed.
    let mut all = Zeroed::new(Vec::with_capacity(characters(word).filter_map(of).map(|r| r.len() + 1).sum()));
    for r in characters(word).filter_map(of) {
        if !all.is_empty() {
            all.push(u16::from(b' '));
        }
        all.extend_from_slice(r);
    }
    Some(all)
}

/// `None`: there was no answer, or the host could not look.
fn ask(host: &mut impl Host, query: &[u16]) -> Option<Zeroed<InspectReadingResult>> {
    let m = Zeroed::new(ClientMsg::InspectReading { query: utf8_of(query)?.to_vec(), left_ctx: Vec::new() });
    match &mut *host.ask(&m).ok()? {
        ServerMsg::InspectReadingResult(r) if r.code == DONE => Some(Zeroed::new(std::mem::take(r))),
        _ => None,
    }
}

/// The first reading with that many syllables.
fn first_reading(r: &mut InspectReadingResult, syllables: usize) -> Option<Zeroed<Vec<u16>>> {
    let count = |reading: &[u16]| reading.split(|u| *u == u16::from(b' ')).filter(|s| !s.is_empty()).count();
    r.groups.iter_mut().find(|g| count(&g.reading) == syllables).map(|g| Zeroed::new(std::mem::take(&mut g.reading)))
}

/// What the window does after `Fill::seen`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(crate) struct Do {
    /// `Fill::reading` goes into 注音.
    pub(crate) put: bool,
    /// `Fill::ask` is called when nothing has changed for a moment. False: not any more.
    pub(crate) wait: bool,
}

pub(crate) struct Fill {
    /// Whether words may be asked about: this program was left out of the crash reports of Windows.
    may_ask: bool,
    /// What is in 詞, without the space around it.
    word: Zeroed<Vec<u16>>,
    /// What is in 注音: what the window said last, or what it was told to put there.
    reading: Zeroed<Vec<u16>>,
    /// The user has typed or changed what is in 注音, and it is left alone.
    by_user: bool,
    /// `word` is to be looked up.
    due: bool,
    last_number: u64,
    /// The lookup whose reply is awaited.
    out: Option<u64>,
}

impl Fill {
    pub(crate) fn new(may_ask: bool) -> Fill {
        let empty = || Zeroed::new(Vec::new());
        Fill { may_ask, word: empty(), reading: empty(), by_user: false, due: false, last_number: 0, out: None }
    }

    /// What is in the two boxes now, after any change of either; saying the same again changes nothing. `composing`: an input method is still at work in 詞.
    ///
    /// The window hears of a change after it was made, its own ones too. So whether the user made it is told by what is there, not by who says so.
    pub(crate) fn seen(&mut self, word: &[u16], reading: &[u16], composing: bool) -> Do {
        if self.reading[..] != *reading {
            self.reading = Zeroed::new(reading.to_vec());
            self.by_user = !reading.is_empty();
            // Whoever empties the box to type another reading does not get this one back.
            (self.due, self.out) = (false, None);
        }
        let word = tidy(word);
        let mut put = false;
        if self.word[..] != word[..] {
            self.word = word;
            self.out = None;
            self.due = !self.by_user && self.may_ask && is_word(&self.word);
            if !self.by_user && !self.reading.is_empty() {
                // It is the reading of the word that was there: added with this one, it would be wrong.
                self.reading = Zeroed::new(Vec::new());
                put = true;
            }
        }
        Do { put, wait: self.due && !composing }
    }

    /// The job to run now, if there is one.
    pub(crate) fn ask(&mut self) -> Option<Job> {
        if !std::mem::take(&mut self.due) {
            return None;
        }
        self.last_number += 1;
        self.out = Some(self.last_number);
        Some(Job { number: self.last_number, word: Zeroed::new(self.word.to_vec()) })
    }

    /// Whether `reading` goes into 注音 now. Only the reply for the word that is there does, and only into a box the user has not touched: `seen` comes first.
    pub(crate) fn take(&mut self, r: Reply) -> bool {
        if self.out.take_if(|n| *n == r.number).is_none() {
            return false;
        }
        let Some(reading) = r.reading else { return false };
        self.reading = reading;
        true
    }

    pub(crate) fn reading(&self) -> &[u16] {
        &self.reading
    }

    /// The word was added and its reading is gone from the box, or the page is left: nothing of it is kept.
    pub(crate) fn clear(&mut self) {
        let last_number = self.last_number;
        *self = Fill { last_number, ..Fill::new(self.may_ask) };
    }
}

#[cfg(test)]
#[path = "reading_fill_tests.rs"]
pub(crate) mod tests;
