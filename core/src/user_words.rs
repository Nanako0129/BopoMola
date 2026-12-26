//! Words the user added by hand: which ones are allowed, and what `userwords.tsv` looks like. No I/O here (`user_store`).
//!
//! Format: the header `#shanjie-userwords v1`, then one word per line in the order they were added: the reading (its syllables separated
//! by one space), a tab, the word. No date, count, context or app.
//!
//! Unlike a learned record, a word lost here cannot be learned again. So a line that is not usable is not dropped: its bytes are kept and
//! written back, and a file of a newer version is told apart from a broken one.
//!
//! R2: everything here is text of the user, so nothing derives `Debug`.

use crate::flypy::{reading_matches_segs, strip_tone, FirstKeyBodies, FlySeg, TonelessIndex};
use crate::learn::{is_han, newword_score, Learner, ACTIVE};
use crate::pattern::toneless;
use crate::Lexicon;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub const HEADER: &str = "#shanjie-userwords v1";
/// What the header of any version starts with; the version number follows.
const HEADER_PREFIX: &str = "#shanjie-userwords v";
/// Every change writes the whole file while the caller may hold a lock that typing waits for, so the file stays small.
pub const MAX_BYTES: u64 = 1 << 20;
pub const MAX_WORDS: usize = 5_000;
/// The score (log10, as in the lexicon) of a word wherever the decoder meets it, one of the lexicon that is below it included; no word of the
/// lexicon with two syllables or more is above it (the best is at -2.39). Learning in a context still goes above it: it starts from the best
/// score of the reading, the words of the user included.
///
/// Chosen with `measure_score` (core/tests/engine_user_words_decode.rs) on the 562 public development rows, chat / formal:
///
/// | score | a second homophone comes up | text it takes the place of | rows broken, of 406 / 418 |
/// |---|---|---|---|
/// | -3.0 | 94.6 / 87.2 % | 22.7 / 16.1 % | 6 / 4 |
/// | -2.33 | 98.5 / 95.3 % | 31.9 / 23.6 % | 10 / 8 |
/// | -2.0 | 99.4 / 97.7 % | 38.7 / 28.1 % | 13 / 11 |
/// | -1.5 | 99.5 / 98.9 % | 48.8 / 34.0 % | 15 / 14 |
/// | -1.0 | 99.6 / 99.2 % | 58.1 / 43.2 % | 15 / 17 |
///
/// The first and the last column add 200 words of the lexicon that lose to a homophone. The middle one is an upper bound and not how often it
/// happens: for every place where two words of a row meet, a word was made up that sounds just like it. Words the lexicon lacks come up at
/// every value and break no row, so they do not decide. Above -2.33 the cost grows faster than the gain, and the two do not weigh the same: a
/// word that does not come up is picked once and then comes first in that context, while text that changes by itself was right before.
pub const SCORE: f64 = -2.33;
/// How many words of one reading a decode tries, the newest ones; the candidate window lists them all. Each costs one entry for every path in
/// the beam at every key, where the lexicon has at most `PER_KEY` (12) for a reading. A word that was picked in the context at hand is tried
/// whatever its place. In Double Pinyin it is that many for the same keys, whatever the tones.
pub const DECODE_PER_READING: usize = 32;
/// Length of a word, in characters.
pub const WORD_MIN: usize = 2;
pub const WORD_MAX: usize = 8;

/// Why the bytes of a file are not a version 1 file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// Written by a later version: nothing is wrong with it.
    Newer,
    /// A broken header, or over `MAX_BYTES`.
    Bad,
}

/// One syllable as the lexicon spells it: an initial, a medial and a final, each at most once and in this order, then at most one tone mark.
///
/// A loaded line is held to this shape and not to the syllables of the lexicon: those depend on the packs that are on and on the version of
/// the data, and a word must not become unreadable because one of them changed.
fn is_syllable(s: &str) -> bool {
    let body = toneless(s);
    let mut last = 0;
    !body.is_empty()
        && body.chars().all(|c| {
            let part = match c {
                'ㄅ'..='ㄙ' => 1,
                'ㄧ'..='ㄩ' => 2,
                'ㄚ'..='ㄦ' => 3,
                _ => return false,
            };
            let in_order = part > last;
            last = part;
            in_order
        })
}

/// The character `c` is stored as, `None` when it is not allowed in a word.
///
/// A compatibility ideograph looks exactly like the ordinary character it stands for, so the list would show two equal words, and a
/// comparison by canonical equivalence (Swift's `==`) would take one for the other. The lexicon has two of them, which a word on the screen
/// can hold: they are stored as the ordinary character. The rest are refused, except the twelve in that block that are ordinary characters
/// themselves (they have no decomposition).
pub fn stored_form(c: char) -> Option<char> {
    match c as u32 {
        0xFA0C => Some('\u{5140}'),
        0xFA0D => Some('\u{55C0}'),
        0xFA0E | 0xFA0F | 0xFA11 | 0xFA13 | 0xFA14 | 0xFA1F | 0xFA21 | 0xFA23 | 0xFA24 | 0xFA27..=0xFA29 => Some(c),
        0xF900..=0xFAFF | 0x2F800..=0x2FA1F => None,
        _ => is_han(c).then_some(c),
    }
}

/// Text from the screen or a record as the list would store it, to ask the list about. What is not allowed in a word stays as it is.
pub fn as_stored(word: &str) -> String {
    word.chars().map(|c| stored_form(c).unwrap_or(c)).collect()
}

/// The entry for `word` read as `reading` (as in the file), if it is allowed: `WORD_MIN` to `WORD_MAX` Han characters and one syllable for
/// each. `known` says whether a syllable is one of the lexicon's; only adding asks (see `is_syllable`).
pub fn check(reading: &str, word: &str, known: impl Fn(&str) -> bool) -> Option<(Vec<String>, String)> {
    // Counted no further than the limits, so an argument of any length costs nothing.
    let n = word.chars().take(WORD_MAX + 1).count();
    if !(WORD_MIN..=WORD_MAX).contains(&n) || reading.split(' ').take(n + 1).count() != n {
        return None;
    }
    if !reading.split(' ').all(|s| is_syllable(s) && known(s)) {
        return None;
    }
    let word = word.chars().map(stored_form).collect::<Option<String>>()?;
    Some((reading.split(' ').map(String::from).collect(), word))
}

/// The words as a decode reads them.
#[derive(Clone, Copy)]
pub struct User<'a> {
    pub words: &'a UserWords,
    /// `SCORE`, except where an evaluation sweeps it (`Engine::set_user_score`).
    pub score: f64,
}

impl<'a> User<'a> {
    /// The score of a word in use. The engine can have learned the same word by itself; then the higher one holds.
    pub fn score_of(&self, learner: &Learner, reading: &[String], word: &str, today: i64) -> f64 {
        learner.new_word_weight(reading, word, today).map_or(self.score, |w| newword_score(w).max(self.score))
    }

    /// The words of `reading` a decode tries, with their scores. The flag: past `DECODE_PER_READING`, so only for a path whose context has a
    /// record of the word.
    pub fn tried(&self, learner: &Learner, reading: &[String], today: i64) -> Vec<(&'a str, f64, bool)> {
        let mut out = Vec::new();
        let mut learned: Option<Vec<&str>> = None;
        for (i, word) in self.words.words(reading).enumerate() {
            let past = i >= DECODE_PER_READING;
            if past {
                let learned = learned.get_or_insert_with(|| learner.words_of(reading));
                if learned.is_empty() {
                    break;
                }
                if learned.binary_search(&word).is_err() {
                    continue;
                }
            }
            out.push((word, self.score_of(learner, reading, word, today), past && !active(learner, reading, word, today)));
        }
        out
    }
}

/// One the engine learned by itself as well is tried in any context, as it would be without its line in the file.
fn active(learner: &Learner, reading: &[String], word: &str, today: i64) -> bool {
    learner.new_word_weight(reading, word, today).is_some_and(|w| w >= ACTIVE)
}

/// Whether the two readings are the same without their tones.
pub fn same_sound(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| strip_tone(a) == strip_tone(b))
}

/// A word of the user that fits what was typed without tones.
pub struct Typed<'a> {
    /// Its position in the list, the newest at the end.
    pub at: usize,
    pub reading: &'a [String],
    pub word: &'a str,
    pub score: f64,
    /// As the flag of `User::tried`.
    pub past: bool,
}

/// The words of the user for Double Pinyin, which has no tones: found by the keys, for the decoder, the candidate window and its completions.
#[derive(Clone, Copy)]
pub struct Toneless<'a> {
    pub user: User<'a>,
    pub learner: &'a Learner,
    pub today: i64,
}

impl<'a> Toneless<'a> {
    /// The words for exactly `segs` that a decode tries, the newest first.
    pub fn tried(&self, segs: &[FlySeg]) -> Vec<Typed<'a>> {
        self.of(segs, DECODE_PER_READING, |r| reading_matches_segs(r, segs))
    }

    /// All of the words for exactly `segs`.
    pub fn listed(&self, segs: &[FlySeg]) -> Vec<Typed<'a>> {
        self.of(segs, usize::MAX, |r| reading_matches_segs(r, segs))
    }

    /// The words for `segs` and one more syllable, of which only the first key is typed.
    pub fn with_tail(&self, segs: &[FlySeg], tail_key: char, tl: &TonelessIndex, fkb: &FirstKeyBodies) -> Vec<Typed<'a>> {
        self.of(segs, DECODE_PER_READING, |r| tl.reading_matches_segs_and_tail(r, segs, tail_key, fkb))
    }

    /// The words that go on after `segs` and the syllable of `tail_key`.
    pub fn longer(&self, segs: &[FlySeg], tail_key: Option<char>, tl: &TonelessIndex, fkb: &FirstKeyBodies) -> Vec<Typed<'a>> {
        self.of(segs, DECODE_PER_READING, |r| tl.reading_has_prefix_segs(r, segs, tail_key, fkb))
    }

    /// The readings of the words that sound like `reading` without tones.
    pub fn sounding_like<'b>(&self, reading: &'b [String]) -> impl Iterator<Item = &'a [String]> + use<'a, 'b> {
        let first = reading.first().map_or("", |s| strip_tone(s));
        self.user.words.first(first).filter(move |r| same_sound(r, reading))
    }

    /// The best score of the words that sound like `reading` without tones.
    pub fn best(&self, reading: &[String]) -> Option<f64> {
        self.pick_out(self.sounding_like(reading).collect(), DECODE_PER_READING).iter().map(|t| t.score).reduce(f64::max)
    }

    pub fn score_of(&self, reading: &[String], word: &str) -> f64 {
        self.user.score_of(self.learner, reading, word, self.today)
    }

    fn of(&self, segs: &[FlySeg], limit: usize, fits: impl Fn(&[String]) -> bool) -> Vec<Typed<'a>> {
        let bodies = segs.first().map_or(&[][..], FlySeg::bodies);
        self.pick_out(bodies.iter().flat_map(|b| self.user.words.first(b)).filter(|r| fits(r)).collect(), limit)
    }

    fn pick_out(&self, readings: Vec<&'a [String]>, limit: usize) -> Vec<Typed<'a>> {
        let words = self.user.words;
        let mut at: Vec<usize> = readings.iter().flat_map(|r| words.used(r).take(limit)).collect();
        at.sort_unstable_by(|a, b| b.cmp(a));
        debug_assert!(at.windows(2).all(|w| w[0] != w[1]), "a pair of keys has no syllable twice");
        at.truncate(limit);
        let full = at.len() == limit;
        let entry = |i: usize| (words.list[i].0.as_slice(), words.list[i].1.as_str());
        let typed = |i: usize, past: bool| {
            let (reading, word) = entry(i);
            Typed { at: i, reading, word, score: self.score_of(reading, word), past: past && !active(self.learner, reading, word, self.today) }
        };
        let mut out: Vec<Typed<'a>> = at.iter().map(|&i| typed(i, false)).collect();
        if full {
            for r in readings {
                let learned = self.learner.words_of(r);
                if !learned.is_empty() {
                    out.extend(words.used(r).filter(|i| !at.contains(i) && learned.binary_search(&entry(*i).1).is_ok()).map(|i| typed(i, true)));
                }
            }
        }
        out
    }
}

fn without_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// A number no other content of this process has had. It starts at a random value, so that a page of a list and the next one never look like
/// the same list when the process that serves them was restarted in between.
fn next_gen() -> u64 {
    static START: OnceLock<u64> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let start = *START.get_or_init(|| RandomState::new().build_hasher().finish());
    // 0 stands for "no user words" where a version is compared.
    start.wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed)).max(1)
}

/// The content of the file, in memory.
pub struct UserWords {
    /// (reading, word), oldest first, as in the file.
    list: Vec<(Vec<String>, String)>,
    /// Positions in `list` of each reading, oldest first.
    at: HashMap<Vec<String>, Vec<usize>>,
    /// One position in `list` for each reading, by its first syllable without the tone, for keys that say no tone. Going through all words at every
    /// place of a text would cost more than the decode.
    first: HashMap<String, Vec<usize>>,
    /// The lines that are not used (not allowed, or past `MAX_WORDS`), each with its newline. One block: a file of short lines has half a
    /// million of them.
    kept: Vec<u8>,
    kept_lines: usize,
    max_len: usize,
    /// Words whose removal has not reached the file. The file does not say so: after a restart they are ordinary words again.
    suspended: HashSet<(Vec<String>, String)>,
    gen: u64,
}

impl Default for UserWords {
    fn default() -> Self {
        UserWords { list: Vec::new(), at: HashMap::new(), first: HashMap::new(), kept: Vec::new(), kept_lines: 0, max_len: 0, suspended: HashSet::new(), gen: next_gen() }
    }
}

impl UserWords {
    /// Reads a file. A byte order mark and CR line ends are accepted (an editor adds them), and gone after the next write.
    pub fn parse(bytes: &[u8]) -> Result<UserWords, Unreadable> {
        let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut lines = text.split(|&b| b == b'\n');
        let header = without_cr(lines.next().unwrap_or_default());
        if header != HEADER.as_bytes() {
            // Compared as text: a version of any number of digits is a later one.
            let version = header.strip_prefix(HEADER_PREFIX.as_bytes()).unwrap_or_default();
            let newer = !version.is_empty() && version.iter().all(u8::is_ascii_digit);
            return Err(if newer { Unreadable::Newer } else { Unreadable::Bad });
        }
        // After the header: a later version may allow a larger file.
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Unreadable::Bad);
        }
        let mut out = UserWords::default();
        let mut seen = HashSet::new();
        for line in lines {
            let entry = without_cr(line);
            if entry.is_empty() {
                continue;
            }
            let entry = std::str::from_utf8(entry).ok().and_then(|l| l.split_once('\t')).and_then(|(r, w)| check(r, w, |_| true));
            match entry {
                Some(e) if seen.contains(&e) => {}
                Some(e) if out.list.len() < MAX_WORDS => {
                    seen.insert(e.clone());
                    out.push(e);
                }
                _ => {
                    out.kept.extend_from_slice(line);
                    out.kept.push(b'\n');
                    out.kept_lines += 1;
                }
            }
        }
        Ok(out)
    }

    fn push(&mut self, (reading, word): (Vec<String>, String)) {
        self.max_len = self.max_len.max(reading.len());
        let at = self.at.entry(reading.clone()).or_default();
        if at.is_empty() {
            self.first.entry(strip_tone(&reading[0]).to_string()).or_default().push(self.list.len());
        }
        at.push(self.list.len());
        self.list.push((reading, word));
    }

    fn file<'a>(words: impl Iterator<Item = (&'a [String], &'a str)>, kept: &[u8]) -> Vec<u8> {
        let mut out = Vec::from(HEADER);
        out.push(b'\n');
        for (reading, word) in words {
            out.extend_from_slice(reading.join(" ").as_bytes());
            out.push(b'\t');
            out.extend_from_slice(word.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(kept);
        out
    }

    fn entries(&self) -> impl DoubleEndedIterator<Item = (&[String], &str)> {
        self.list.iter().map(|(r, w)| (r.as_slice(), w.as_str()))
    }

    /// The file with this word added.
    pub fn with(&self, reading: &[String], word: &str) -> Vec<u8> {
        Self::file(self.entries().chain(std::iter::once((reading, word))), &self.kept)
    }

    /// The file with this word removed.
    pub fn without(&self, reading: &[String], word: &str) -> Vec<u8> {
        Self::file(self.entries().filter(|&(r, w)| r != reading || w != word), &self.kept)
    }

    /// The file with the unused lines removed.
    pub fn without_kept(&self) -> Vec<u8> {
        Self::file(self.entries(), &[])
    }

    /// Every word, the one added last first.
    pub fn iter(&self) -> impl Iterator<Item = (&[String], &str)> {
        self.entries().rev()
    }

    /// The words of one reading that are in use, the one added last first.
    pub fn words(&self, reading: &[String]) -> impl Iterator<Item = &str> {
        self.used(reading).map(|i| self.list[i].1.as_str())
    }

    /// The word at a position of the list (`Typed::at`).
    pub fn word_at(&self, at: usize) -> Option<&str> {
        self.list.get(at).map(|e| e.1.as_str())
    }

    /// Their positions in `list`.
    fn used(&self, reading: &[String]) -> impl Iterator<Item = usize> + '_ {
        self.at.get(reading).into_iter().flatten().rev().copied().filter(|&i| !self.suspended.contains(&self.list[i]))
    }

    /// The readings that start with the syllable `body`, which has no tone.
    fn first(&self, body: &str) -> impl Iterator<Item = &[String]> {
        self.first.get(body).into_iter().flatten().map(|&i| self.list[i].0.as_slice())
    }

    fn entry(&self, reading: &[String], word: &str) -> Option<&(Vec<String>, String)> {
        self.at.get(reading)?.iter().map(|&i| &self.list[i]).find(|e| e.1 == word)
    }

    pub fn has(&self, reading: &[String], word: &str) -> bool {
        self.entry(reading, word).is_some()
    }

    /// Whether the word is in the list and in use.
    pub fn is_used(&self, reading: &[String], word: &str) -> bool {
        self.entry(reading, word).is_some_and(|e| !self.suspended.contains(e))
    }

    /// Whether what was learned about `word` in Double Pinyin concerns a word in use: this one, or one it ends in, for a completion is learned
    /// with the characters before the word. Something the lexicon has as it is stays a word of the lexicon, whatever it ends in.
    pub fn concerns(&self, reading: &[String], word: &str, lex: &Lexicon, colloq: bool) -> bool {
        let ends_in_one = || {
            let starts = word.char_indices().enumerate().skip(1);
            reading.len() == word.chars().count() && starts.into_iter().any(|(i, (at, _))| self.is_used(&reading[i..], &word[at..]))
        };
        self.is_used(reading, word) || (ends_in_one() && !lex.has_with(reading, word, colloq))
    }

    pub fn is_suspended(&self, reading: &[String], word: &str) -> bool {
        self.entry(reading, word).is_some_and(|e| self.suspended.contains(e))
    }

    /// Takes a word of the list out of use, or with `false` back into it.
    pub fn suspend(&mut self, reading: &[String], word: &str, on: bool) {
        let Some(e) = self.entry(reading, word).cloned() else { return };
        let changed = if on { self.suspended.insert(e) } else { self.suspended.remove(&e) };
        if changed {
            self.gen = next_gen();
        }
    }

    /// The words out of use in `old` that this list has as well are out of use here.
    pub fn keep_suspended(&mut self, old: &UserWords) {
        self.suspended = old.suspended.iter().filter(|(r, w)| self.has(r, w)).cloned().collect();
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Lines of the file that are kept and not used.
    pub fn kept_lines(&self) -> usize {
        self.kept_lines
    }

    /// Length of the longest word, 0 without one.
    pub fn max_len(&self) -> usize {
        self.max_len
    }

    /// Different for every content this process has loaded or written.
    pub fn gen(&self) -> u64 {
        self.gen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// The shape is written down here a second time, so it is held against every syllable the lexicon really has.
    #[test]
    fn every_lexicon_syllable_has_the_shape() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lexicon");
        let lex = crate::engine::load_lexicon(&data).unwrap();
        // The others are the keys of punctuation and the four tone marks, which are entries of themselves.
        let (names, others): (Vec<&String>, Vec<&String>) = lex.syl_names().iter().partition(|s| s.contains(crate::pattern::is_bopomofo));
        assert!(names.len() > 1_000 && !others.is_empty(), "{} syllables", names.len());
        let odd: Vec<&&String> = names.iter().filter(|s| !is_syllable(s)).collect();
        assert!(odd.is_empty(), "{odd:?}");
        assert!(others.iter().all(|s| !is_syllable(s)));
    }

    #[test]
    fn versions_are_never_reused() {
        let (a, b) = (UserWords::default(), UserWords::default());
        let c = UserWords::parse(HEADER.as_bytes()).ok().unwrap();
        assert!(a.gen() != b.gen() && b.gen() != c.gen() && a.gen() != c.gen());
        assert!(a.gen() > 1 << 20, "starts at a random value, not at a small count");
    }
}
