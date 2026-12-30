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
use crate::pattern::{toneless, Unit, MAX_PATTERN_LEN};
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
/// Chosen with `measure_score` (core/tests/engine_user_words_decode.rs) on the 567 public development rows with SJ-LM-8-18M (`LAMBDA = 0.75`), chat / formal:
///
/// | score | words lexicon lacks | second homophones (of 200) | intruding (of 1341) | broken (of 445) |
/// |---|---|---|---|---|
/// | -3.0 | 37 / 38 | 70.0 % | 12.7 % | 2 |
/// | -2.33 | 37 / 38 | 89.5 % | 18.0 % | 3 |
/// | -2.0 | 38 / 38 | 95.0 % | 20.8 % | 3 |
/// | -1.5 | 38 / 38 | 98.5 % | 27.4 % | 8 |
/// | -1.0 | 38 / 38 | 100.0 % | 34.1 % | 11 |
///
/// At `LAMBDA = 0.75` (unified S1_UF), `-2.33` misses 1/38 added words and drops to 89.5% on second homophones; `-1.5` matches SJ-LM-7 chat's
/// 98.5% second-homophone recall (38/38 added words) with strictly lower intrusion (27.4% vs 31.9%) and fewer broken rows (8/445 vs 10/406).
pub const SCORE: f64 = -1.5;
/// How many words of one reading a decode tries, the newest ones; the candidate window lists them all. Each costs one entry for every path in
/// the beam at every key, where the lexicon has at most `PER_KEY` (12) for a reading. A word that was picked in the context at hand is tried
/// whatever its place. In Double Pinyin it is that many for the same keys, whatever the tones.
pub const DECODE_PER_READING: usize = 32;
/// Length of a word, in characters.
pub const WORD_MIN: usize = 2;
pub const WORD_MAX: usize = 8;

/// Batch import format selectors (matches `SHANJIE_IMPORT_FORMAT_*` in `shanjie.h`).
pub const IMPORT_FORMAT_AUTO: u32 = 0;
pub const IMPORT_FORMAT_TSV: u32 = 1;
pub const IMPORT_FORMAT_CSV: u32 = 2;

/// Batch import column order selectors (matches `SHANJIE_IMPORT_COLS_*` in `shanjie.h`).
pub const IMPORT_COLS_AUTO: u32 = 0;
pub const IMPORT_COLS_READING_WORD: u32 = 1;
pub const IMPORT_COLS_WORD_READING: u32 = 2;

/// Maximum numeric error diagnostics returned by batch import.
pub const IMPORT_MAX_ERRORS: usize = 64;
/// Streaming parser raw byte caps (per field and per record, excluding line terminator).
pub const IMPORT_MAX_FIELD_BYTES: usize = 256;
pub const IMPORT_MAX_RECORD_BYTES: usize = 512;

/// Numeric-only row rejection reason codes (matches `SHANJIE_IMPORT_ERR_*` in `shanjie.h`, R2: zero user text).
pub const IMPORT_ERR_RECORD_TOO_LONG: u32 = 1;
pub const IMPORT_ERR_MALFORMED_QUOTE: u32 = 2;
pub const IMPORT_ERR_COLUMN_COUNT: u32 = 3;
pub const IMPORT_ERR_INVALID_WORD: u32 = 4;
pub const IMPORT_ERR_INVALID_READING: u32 = 5;

/// One numeric-only batch import rejection diagnostic (R2: zero user text).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ImportError {
    pub line_no: u32,
    pub reason_code: u32,
}

/// Summary counts and bounded numeric diagnostics from a batch import preview or apply.
/// R2: holds no user text, still no `Debug` by module rule.
pub struct ImportSummary {
    pub valid_new: u32,
    pub duplicate: u32,
    pub invalid: u32,
    pub over_cap: u32,
    pub applied: bool,
    pub errors: Vec<ImportError>,
}

/// Parsed batch import result with materialized candidate entries capped at `MAX_WORDS`
/// and wiped on `Drop`. No `Debug` (R2).
pub struct ImportParsed {
    pub summary: ImportSummary,
    /// Valid new entries not present in `existing` at all (capped so `existing.len() + to_add.len() <= MAX_WORDS`).
    pub to_add: Vec<(Vec<String>, String)>,
    /// Valid entries matching a currently `suspended` entry in `existing` (serialized in-place, `net_new_lines == 0`).
    pub reactivate: Vec<(Vec<String>, String)>,
    /// Total valid new rows NOT present in `existing` (including those over `MAX_WORDS`).
    pub net_new_lines: usize,
}

pub(crate) fn zero_bytes(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(&mut *bytes);
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

pub(crate) fn wipe_bytes(bytes: &mut Vec<u8>) {
    zero_bytes(bytes);
    bytes.clear();
}

pub(crate) fn wipe_entry_vec(v: &mut Vec<(Vec<String>, String)>) {
    for (r, w) in v.drain(..) {
        for s in r {
            let mut b = s.into_bytes();
            zero_bytes(&mut b);
        }
        let mut b = w.into_bytes();
        zero_bytes(&mut b);
    }
}

fn wipe_string(s: String) {
    let mut b = s.into_bytes();
    zero_bytes(&mut b);
}

fn wipe_strings(v: Vec<String>) {
    for s in v {
        wipe_string(s);
    }
}

fn wipe_entry((r, w): (Vec<String>, String)) {
    wipe_strings(r);
    wipe_string(w);
}

fn normalize_word(word: &str) -> Option<String> {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        match stored_form(c) {
            Some(sc) => out.push(sc),
            None => {
                wipe_string(out);
                return None;
            }
        }
    }
    Some(out)
}

fn append_kept(kept: &mut Vec<u8>, line: &[u8]) {
    let need = kept.len() + line.len() + 1;
    if need > kept.capacity() {
        let new_cap = need.max(kept.capacity().saturating_mul(2)).max(64);
        let mut next = Vec::with_capacity(new_cap);
        next.extend_from_slice(kept);
        wipe_bytes(kept);
        *kept = next;
    }
    kept.extend_from_slice(line);
    kept.push(b'\n');
}

fn trim_ascii_space(b: &[u8]) -> &[u8] {
    let start = b.iter().position(|&x| x != b' ').unwrap_or(b.len());
    let end = b.iter().rposition(|&x| x != b' ').map_or(start, |i| i + 1);
    &b[start..end]
}

fn trim_ascii_space_str(s: &str) -> &str {
    s.trim_matches(' ')
}

/// Parses a single line into raw fields separated by `delim`, enforcing `IMPORT_MAX_FIELD_BYTES`
/// and single-line RFC-4180 quote rules (zero multi-line quotes, zero stray quotes, zero literal `\r`).
fn parse_delimited_row(line: &[u8], delim: u8) -> Result<Vec<String>, u32> {
    let mut fields: Vec<String> = Vec::with_capacity(2);
    let mut i = 0usize;
    let n = line.len();
    loop {
        let field_start = i;
        // Skip leading ASCII spaces before deciding whether the field is quoted.
        let mut j = i;
        while j < n && line[j] == b' ' {
            j += 1;
        }
        if j < n && line[j] == b'"' {
            j += 1;
            let mut buf: Vec<u8> = Vec::with_capacity(n - j);
            let mut closed = false;
            while j < n {
                let b = line[j];
                if b == b'\r' {
                    zero_bytes(&mut buf);
                    wipe_strings(fields);
                    return Err(IMPORT_ERR_MALFORMED_QUOTE);
                }
                if b == b'"' {
                    if j + 1 < n && line[j + 1] == b'"' {
                        buf.push(b'"');
                        j += 2;
                    } else {
                        j += 1;
                        closed = true;
                        break;
                    }
                } else {
                    buf.push(b);
                    j += 1;
                }
            }
            if !closed {
                zero_bytes(&mut buf);
                wipe_strings(fields);
                return Err(IMPORT_ERR_MALFORMED_QUOTE);
            }
            while j < n && line[j] == b' ' {
                j += 1;
            }
            if j < n && line[j] != delim {
                zero_bytes(&mut buf);
                wipe_strings(fields);
                return Err(IMPORT_ERR_MALFORMED_QUOTE);
            }
            let raw_len = j - field_start;
            if raw_len > IMPORT_MAX_FIELD_BYTES {
                zero_bytes(&mut buf);
                wipe_strings(fields);
                return Err(IMPORT_ERR_RECORD_TOO_LONG);
            }
            let s = match String::from_utf8(buf) {
                Ok(s) => s,
                Err(e) => {
                    let mut b = e.into_bytes();
                    zero_bytes(&mut b);
                    wipe_strings(fields);
                    return Err(IMPORT_ERR_INVALID_WORD);
                }
            };
            if fields.len() == 2 {
                wipe_string(s);
                wipe_strings(fields);
                return Err(IMPORT_ERR_COLUMN_COUNT);
            }
            fields.push(s);
            if j == n {
                break;
            }
            i = j + 1;
        } else {
            while j < n && line[j] != delim {
                if line[j] == b'"' || line[j] == b'\r' {
                    wipe_strings(fields);
                    return Err(IMPORT_ERR_MALFORMED_QUOTE);
                }
                j += 1;
            }
            let raw_slice = &line[field_start..j];
            if raw_slice.len() > IMPORT_MAX_FIELD_BYTES {
                wipe_strings(fields);
                return Err(IMPORT_ERR_RECORD_TOO_LONG);
            }
            let trimmed = trim_ascii_space(raw_slice);
            let Ok(utf8) = std::str::from_utf8(trimmed) else {
                wipe_strings(fields);
                return Err(IMPORT_ERR_INVALID_WORD);
            };
            let s = utf8.to_string();
            if fields.len() == 2 {
                wipe_string(s);
                wipe_strings(fields);
                return Err(IMPORT_ERR_COLUMN_COUNT);
            }
            fields.push(s);
            if j == n {
                break;
            }
            i = j + 1;
        }
    }
    if fields.len() != 2 {
        wipe_strings(fields);
        return Err(IMPORT_ERR_COLUMN_COUNT);
    }
    Ok(fields)
}

fn match_header(f0: &str, f1: &str) -> Option<u32> {
    let a = trim_ascii_space_str(f0);
    let b = trim_ascii_space_str(f1);
    if (a.eq_ignore_ascii_case("word") && b.eq_ignore_ascii_case("reading")) || (a == "詞" && b == "讀音") {
        Some(IMPORT_COLS_WORD_READING)
    } else if (a.eq_ignore_ascii_case("reading") && b.eq_ignore_ascii_case("word")) || (a == "讀音" && b == "詞") {
        Some(IMPORT_COLS_READING_WORD)
    } else {
        None
    }
}

fn validate_row(reading: &str, word: &str, known: &impl Fn(&str) -> bool) -> Result<(Vec<String>, String), u32> {
    let n = word.chars().take(WORD_MAX + 1).count();
    if !(WORD_MIN..=WORD_MAX).contains(&n) {
        return Err(IMPORT_ERR_INVALID_WORD);
    }
    let normalized = normalize_word(word).ok_or(IMPORT_ERR_INVALID_WORD)?;
    if reading.split(' ').take(n + 1).count() != n || !reading.split(' ').all(|s| is_syllable(s) && known(s)) {
        wipe_string(normalized);
        return Err(IMPORT_ERR_INVALID_READING);
    }
    let mut syls = Vec::with_capacity(n);
    for s in reading.split(' ') {
        syls.push(String::from(s));
    }
    Ok((syls, normalized))
}

/// Streaming single-pass CSV/TSV batch import parser.
///
/// Validates every row exclusively through `stored_form` + `is_syllable` + `known` (matching `user_words::check`),
/// deduplicates on post-`stored_form` `(reading, stored_word)` both in-batch and against active `existing` entries,
/// classifies matches against `existing.suspended` for in-place re-activation (`net_new_lines` unchanged),
/// caps materialized `to_add` at `MAX_WORDS - existing.len()`, and records at most `IMPORT_MAX_ERRORS` numeric diagnostics.
pub fn parse_import_bytes(
    bytes: &[u8],
    format: u32,
    col_order: u32,
    existing: &UserWords,
    known: impl Fn(&str) -> bool,
) -> Result<ImportParsed, ()> {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if text.contains(&0) || std::str::from_utf8(text).is_err() {
        return Err(());
    }
    let mut delim: Option<u8> = match format {
        IMPORT_FORMAT_TSV => Some(b'\t'),
        IMPORT_FORMAT_CSV => Some(b','),
        IMPORT_FORMAT_AUTO => None,
        _ => return Err(()),
    };
    let mut active_order = match col_order {
        IMPORT_COLS_AUTO | IMPORT_COLS_READING_WORD | IMPORT_COLS_WORD_READING => col_order,
        _ => return Err(()),
    };
    let available_cap = MAX_WORDS.saturating_sub(existing.len());
    let mut valid_new: u32 = 0;
    let mut duplicate: u32 = 0;
    let mut invalid: u32 = 0;
    let mut over_cap: u32 = 0;
    let mut errors: Vec<ImportError> = Vec::new();
    let mut to_add: Vec<(Vec<String>, String)> = Vec::new();
    let mut reactivate: Vec<(Vec<String>, String)> = Vec::new();
    let mut net_new_lines: usize = 0;
    let mut batch_seen: HashSet<(Vec<String>, String)> = HashSet::new();
    let mut header_checked = false;

    let push_err = |errors: &mut Vec<ImportError>, invalid: &mut u32, line_no: usize, reason_code: u32| {
        *invalid = invalid.saturating_add(1);
        if errors.len() < IMPORT_MAX_ERRORS {
            errors.push(ImportError { line_no: u32::try_from(line_no).unwrap_or(u32::MAX), reason_code });
        }
    };

    for (idx, raw_line_full) in text.split(|&b| b == b'\n').enumerate() {
        let line_no = idx + 1;
        let line = without_cr(raw_line_full);
        let leading_trimmed = {
            let s = line.iter().position(|&b| b != b' ').unwrap_or(line.len());
            &line[s..]
        };
        if leading_trimmed.is_empty() || leading_trimmed.starts_with(b"#") {
            continue;
        }
        if line.len() > IMPORT_MAX_RECORD_BYTES {
            push_err(&mut errors, &mut invalid, line_no, IMPORT_ERR_RECORD_TOO_LONG);
            continue;
        }
        let d = *delim.get_or_insert_with(|| if line.contains(&b'\t') { b'\t' } else { b',' });
        let fields = match parse_delimited_row(line, d) {
            Ok(f) => f,
            Err(code) => {
                push_err(&mut errors, &mut invalid, line_no, code);
                continue;
            }
        };
        let mut it = fields.into_iter();
        let f0 = it.next().unwrap();
        let f1 = it.next().unwrap();
        if !header_checked {
            header_checked = true;
            if let Some(detected) = match_header(&f0, &f1) {
                if active_order == IMPORT_COLS_AUTO {
                    active_order = detected;
                }
                wipe_string(f0);
                wipe_string(f1);
                continue;
            }
        }
        let entry = match active_order {
            IMPORT_COLS_READING_WORD => validate_row(&f0, &f1, &known),
            IMPORT_COLS_WORD_READING => validate_row(&f1, &f0, &known),
            IMPORT_COLS_AUTO => match validate_row(&f0, &f1, &known) {
                Ok(e) => {
                    active_order = IMPORT_COLS_READING_WORD;
                    Ok(e)
                }
                Err(err_rw) => match validate_row(&f1, &f0, &known) {
                    Ok(e) => {
                        active_order = IMPORT_COLS_WORD_READING;
                        Ok(e)
                    }
                    Err(err_wr) => {
                        // Prefer INVALID_READING when one column looks like a valid word shape.
                        if err_rw == IMPORT_ERR_INVALID_READING || err_wr == IMPORT_ERR_INVALID_READING {
                            Err(IMPORT_ERR_INVALID_READING)
                        } else {
                            Err(IMPORT_ERR_INVALID_WORD)
                        }
                    }
                },
            },
            _ => unreachable!(),
        };
        wipe_string(f0);
        wipe_string(f1);
        let (r, w) = match entry {
            Ok(e) => e,
            Err(code) => {
                push_err(&mut errors, &mut invalid, line_no, code);
                continue;
            }
        };
        let key = (r, w);
        if batch_seen.contains(&key) || existing.is_used(&key.0, &key.1) {
            duplicate = duplicate.saturating_add(1);
            for s in key.0 {
                wipe_string(s);
            }
            wipe_string(key.1);
            continue;
        }
        if existing.is_suspended(&key.0, &key.1) {
            batch_seen.insert(key.clone());
            valid_new = valid_new.saturating_add(1);
            reactivate.push(key);
            continue;
        }
        batch_seen.insert(key.clone());
        valid_new = valid_new.saturating_add(1);
        net_new_lines = net_new_lines.saturating_add(1);
        if to_add.len() < available_cap {
            to_add.push(key);
        } else {
            over_cap = over_cap.saturating_add(1);
            for s in key.0 {
                wipe_string(s);
            }
            wipe_string(key.1);
        }
    }
    for (r, w) in batch_seen.drain() {
        for s in r {
            wipe_string(s);
        }
        wipe_string(w);
    }
    Ok(ImportParsed {
        summary: ImportSummary {
            valid_new,
            duplicate,
            invalid,
            over_cap,
            applied: false,
            errors,
        },
        to_add,
        reactivate,
        net_new_lines,
    })
}

impl Drop for ImportParsed {
    fn drop(&mut self) {
        wipe_entry_vec(&mut self.to_add);
        wipe_entry_vec(&mut self.reactivate);
    }
}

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
    let word = normalize_word(word)?;
    let mut syls = Vec::with_capacity(n);
    for s in reading.split(' ') {
        syls.push(String::from(s));
    }
    Some((syls, word))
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

/// A word of the user that matches a Hanyu Pinyin pattern span (`units`).
pub struct PatternTyped<'a> {
    pub reading: &'a [String],
    pub word: &'a str,
    pub score: f64,
    /// Past `DECODE_PER_READING` for this pattern span (only usable with an active context-learned record).
    pub past: bool,
    /// Sum of `Unit::AnyOf` penalties for `reading` against `units`.
    pub pen: f64,
}

impl<'a> User<'a> {
    /// The words of the user matching a Hanyu Pinyin pattern span `units`, enforcing `DECODE_PER_READING`
    /// per pattern span (newest first + context-learned override, matching Double Pinyin `Toneless::pick_out`).
    pub fn pattern_tried(&self, learner: &Learner, units: &[Unit], today: i64) -> Vec<PatternTyped<'a>> {
        if units.is_empty() || units.len() > MAX_PATTERN_LEN || self.words.is_empty() {
            return Vec::new();
        }
        let n = units.len();
        // Build per-position `(first_char, is_primary)` lists matching `crate::pattern::resolve_units`:
        // exact / abbreviation / least-penalized symbols are primary so tolerant alternatives never crowd them out.
        let mut first_sets: Vec<Vec<(char, bool)>> = Vec::with_capacity(n);
        for u in units {
            let cs: Vec<(char, bool)> = match u {
                Unit::Full(s) => s.chars().next().into_iter().map(|c| (c, true)).collect(),
                Unit::Abbr(set) => {
                    let mut v: Vec<(char, bool)> = Vec::with_capacity(set.len());
                    for &c in set {
                        if !v.iter().any(|&(x, _)| x == c) {
                            v.push((c, true));
                        }
                    }
                    v
                }
                Unit::AnyOf(members) => {
                    let mut sym_pens: Vec<(char, f64)> = Vec::new();
                    let mut base_pen = f64::INFINITY;
                    for (s, pen) in members {
                        let Some(c) = s.chars().next() else { continue };
                        if *pen < base_pen {
                            base_pen = *pen;
                        }
                        match sym_pens.iter_mut().find(|(sc, _)| *sc == c) {
                            Some(sp) => sp.1 = sp.1.min(*pen),
                            None => sym_pens.push((c, *pen)),
                        }
                    }
                    sym_pens.into_iter().map(|(c, p)| (c, p <= base_pen)).collect()
                }
            };
            if cs.is_empty() {
                return Vec::new();
            }
            first_sets.push(cs);
        }
        // Two-pass primary-first enumeration matching `pattern::for_each_key_sym` (`MAX_KEYS = 64`):
        // pass 1 visits all primary combinations; pass 2 fills remaining quota with tolerant combinations.
        let mut readings: Vec<(&'a [String], f64)> = Vec::new();
        let mut seen_r: HashSet<usize> = HashSet::new();
        let words = self.words;
        let mut probe_key = |ks: &[char]| {
            if let Some(indices) = words.by_first_pattern.get(ks) {
                for &list_idx in indices {
                    if !seen_r.insert(list_idx) {
                        continue;
                    }
                    let r = words.list[list_idx].0.as_slice();
                    if let Some(pen) = crate::pattern::reading_unit_penalty(r, units) {
                        readings.push((r, pen));
                    }
                }
            }
        };
        let mut visited = 0usize;
        let mut prim_chars: Vec<Vec<char>> = Vec::with_capacity(n);
        let mut any_secondary = false;
        let mut all_have_prim = true;
        for set in &first_sets {
            let mut p = Vec::new();
            for &(c, is_prim) in set {
                if is_prim {
                    p.push(c);
                } else {
                    any_secondary = true;
                }
            }
            if p.is_empty() {
                all_have_prim = false;
            }
            prim_chars.push(p);
        }
        let mut ks = ['\0'; MAX_PATTERN_LEN];
        if all_have_prim {
            let mut digit = [0usize; MAX_PATTERN_LEN];
            'prim: loop {
                for k in 0..n {
                    ks[k] = prim_chars[k][digit[k]];
                }
                probe_key(&ks[..n]);
                visited += 1;
                if visited >= crate::pattern::MAX_KEYS {
                    break;
                }
                let mut k = n;
                loop {
                    if k == 0 {
                        break 'prim;
                    }
                    k -= 1;
                    digit[k] += 1;
                    if digit[k] < prim_chars[k].len() {
                        break;
                    }
                    digit[k] = 0;
                }
            }
        }
        if any_secondary && visited < crate::pattern::MAX_KEYS {
            let mut digit = [0usize; MAX_PATTERN_LEN];
            'all: loop {
                if !(0..n).all(|k| first_sets[k][digit[k]].1) {
                    for k in 0..n {
                        ks[k] = first_sets[k][digit[k]].0;
                    }
                    probe_key(&ks[..n]);
                    visited += 1;
                    if visited >= crate::pattern::MAX_KEYS {
                        break;
                    }
                }
                let mut k = n;
                loop {
                    if k == 0 {
                        break 'all;
                    }
                    k -= 1;
                    digit[k] += 1;
                    if digit[k] < first_sets[k].len() {
                        break;
                    }
                    digit[k] = 0;
                }
            }
        }
        if readings.is_empty() {
            return Vec::new();
        }
        // Take newest `DECODE_PER_READING` active entries across all readings matching this pattern span.
        let mut at: Vec<(usize, f64)> = readings
            .iter()
            .flat_map(|&(r, pen)| words.used(r).take(DECODE_PER_READING).map(move |i| (i, pen)))
            .collect();
        at.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        at.truncate(DECODE_PER_READING);
        let full = at.len() == DECODE_PER_READING;
        let entry = |i: usize| (words.list[i].0.as_slice(), words.list[i].1.as_str());
        let make = |i: usize, pen: f64, past: bool| {
            let (reading, word) = entry(i);
            PatternTyped {
                reading,
                word,
                score: self.score_of(learner, reading, word, today),
                past: past && !active(learner, reading, word, today),
                pen,
            }
        };
        let mut out: Vec<PatternTyped<'a>> = at.iter().map(|&(i, pen)| make(i, pen, false)).collect();
        if full && !learner.is_empty() {
            let chosen: HashSet<usize> = at.iter().map(|&(i, _)| i).collect();
            for &(r, pen) in &readings {
                let learned = learner.words_of(r);
                if !learned.is_empty() {
                    out.extend(
                        words
                            .used(r)
                            .filter(|i| !chosen.contains(i) && learned.binary_search(&entry(*i).1).is_ok())
                            .map(|i| make(i, pen, true)),
                    );
                }
            }
        }
        out
    }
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
    /// One position in `list` for each reading (len <= `MAX_PATTERN_LEN`), keyed by each syllable's first Bopomofo symbol (`Layout::Pinyin`).
    by_first_pattern: HashMap<Vec<char>, Vec<usize>>,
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
        UserWords {
            list: Vec::new(),
            at: HashMap::new(),
            first: HashMap::new(),
            by_first_pattern: HashMap::new(),
            kept: Vec::new(),
            kept_lines: 0,
            max_len: 0,
            suspended: HashSet::new(),
            gen: next_gen(),
        }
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
        for line in lines {
            let entry = without_cr(line);
            if entry.is_empty() {
                continue;
            }
            let entry = std::str::from_utf8(entry).ok().and_then(|l| l.split_once('\t')).and_then(|(r, w)| check(r, w, |_| true));
            match entry {
                Some(e) if out.has(&e.0, &e.1) => {
                    for s in e.0 {
                        wipe_string(s);
                    }
                    wipe_string(e.1);
                }
                Some(e) if out.list.len() < MAX_WORDS => {
                    out.push(e);
                }
                other => {
                    if let Some((r, w)) = other {
                        for s in r {
                            wipe_string(s);
                        }
                        wipe_string(w);
                    }
                    append_kept(&mut out.kept, line);
                    out.kept_lines += 1;
                }
            }
        }
        Ok(out)
    }

    fn push(&mut self, (reading, word): (Vec<String>, String)) {
        self.max_len = self.max_len.max(reading.len());
        let idx = self.list.len();
        if let Some(at) = self.at.get_mut(&reading) {
            at.push(idx);
        } else {
            let first_key = strip_tone(&reading[0]);
            if let Some(v) = self.first.get_mut(first_key) {
                v.push(idx);
            } else {
                self.first.insert(first_key.to_string(), vec![idx]);
            }
            if reading.len() <= MAX_PATTERN_LEN {
                let mut firsts = Vec::with_capacity(reading.len());
                let mut all_bopo = true;
                for s in &reading {
                    if let Some(c) = s.chars().next().filter(|&c| crate::pattern::is_bopomofo(c)) {
                        firsts.push(c);
                    } else {
                        all_bopo = false;
                        break;
                    }
                }
                if all_bopo {
                    if let Some(v) = self.by_first_pattern.get_mut(&firsts) {
                        v.push(idx);
                        firsts.fill('\0');
                        std::hint::black_box(&mut firsts);
                        std::sync::atomic::compiler_fence(Ordering::SeqCst);
                    } else {
                        self.by_first_pattern.insert(firsts, vec![idx]);
                    }
                } else {
                    firsts.fill('\0');
                    std::hint::black_box(&mut firsts);
                    std::sync::atomic::compiler_fence(Ordering::SeqCst);
                }
            }
            self.at.insert(reading.clone(), vec![idx]);
        }
        self.list.push((reading, word));
    }

    fn file<'a>(words: impl Iterator<Item = (&'a [String], &'a str)> + Clone, kept: &[u8]) -> Vec<u8> {
        let mut cap = HEADER.len() + 1 + kept.len();
        for (reading, word) in words.clone() {
            let r_bytes: usize = reading.iter().map(String::len).sum::<usize>() + reading.len().saturating_sub(1);
            cap += r_bytes + 1 + word.len() + 1;
        }
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(HEADER.as_bytes());
        out.push(b'\n');
        for (reading, word) in words {
            for (i, syl) in reading.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                out.extend_from_slice(syl.as_bytes());
            }
            out.push(b'\t');
            out.extend_from_slice(word.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(kept);
        out
    }

    fn entries(&self) -> impl DoubleEndedIterator<Item = (&[String], &str)> + Clone {
        self.list.iter().map(|(r, w)| (r.as_slice(), w.as_str()))
    }

    /// The file with this word added.
    pub fn with(&self, reading: &[String], word: &str) -> Vec<u8> {
        Self::file(self.entries().chain(std::iter::once((reading, word))), &self.kept)
    }

    /// The file with `added` appended after all existing entries (including any `suspended` entries, which stay in-place).
    pub fn with_batch(&self, added: &[(Vec<String>, String)]) -> Vec<u8> {
        Self::file(self.entries().chain(added.iter().map(|(r, w)| (r.as_slice(), w.as_str()))), &self.kept)
    }

    /// Active (non-suspended) readings registered for `word` (stored form normalized), newest first, deduplicated.
    pub fn readings_of_word(&self, word: &str) -> Vec<&[String]> {
        let target = as_stored(word);
        let mut out: Vec<&[String]> = Vec::new();
        for (r, w) in self.list.iter().rev() {
            if w == &target && !self.suspended.iter().any(|(sr, sw)| sr == r && sw == w) {
                let rs = r.as_slice();
                if !out.contains(&rs) {
                    out.push(rs);
                }
            }
        }
        out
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
        let changed = if on {
            if self.suspended.contains(&e) {
                wipe_entry(e);
                false
            } else {
                self.suspended.insert(e);
                true
            }
        } else if let Some(removed) = self.suspended.take(&e) {
            wipe_entry(removed);
            wipe_entry(e);
            true
        } else {
            wipe_entry(e);
            false
        };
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

    /// Zeroes all user-supplied readings, words, and kept bytes held by this table before drop.
    pub(crate) fn wipe(&mut self) {
        wipe_entry_vec(&mut self.list);
        for (r, mut idxs) in self.at.drain() {
            for s in r {
                wipe_string(s);
            }
            idxs.fill(0);
            std::hint::black_box(&mut idxs);
            std::sync::atomic::compiler_fence(Ordering::SeqCst);
        }
        for (k, mut idxs) in self.first.drain() {
            wipe_string(k);
            idxs.fill(0);
            std::hint::black_box(&mut idxs);
            std::sync::atomic::compiler_fence(Ordering::SeqCst);
        }
        for (mut k, mut idxs) in self.by_first_pattern.drain() {
            k.fill('\0');
            std::hint::black_box(&mut k);
            idxs.fill(0);
            std::hint::black_box(&mut idxs);
            std::sync::atomic::compiler_fence(Ordering::SeqCst);
        }
        wipe_bytes(&mut self.kept);
        for (r, w) in self.suspended.drain() {
            for s in r {
                wipe_string(s);
            }
            wipe_string(w);
        }
        self.kept_lines = 0;
        self.max_len = 0;
    }
}

impl Drop for UserWords {
    fn drop(&mut self) {
        self.wipe();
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

    #[test]
    fn normalize_word_and_quoted_field_and_kept_growth() {
        assert_eq!(normalize_word("甲乙丙丁").as_deref(), Some("甲乙丙丁"));
        assert_eq!(normalize_word("\u{FA0C}\u{FA0D}").as_deref(), Some("\u{5140}\u{55C0}"));
        assert!(normalize_word("甲乙丙a").is_none());

        // Quoted field > 128 bytes with escaped quotes parses in a single pre-sized buffer.
        let mut long_field = String::from("\"");
        for _ in 0..32 {
            long_field.push_str("甲\"\"");
        }
        long_field.push_str("\",ㄐㄧㄚˇ ㄧˇ");
        let parsed = parse_delimited_row(long_field.as_bytes(), b',').unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].len(), 32 * 4);
        assert_eq!(parsed[1], "ㄐㄧㄚˇ ㄧˇ");

        // Invalid UTF-8 in the second column rejects cleanly (both quoted and unquoted).
        assert_eq!(parse_delimited_row(b"\"abc\",\"\xFF\"", b','), Err(IMPORT_ERR_INVALID_WORD));
        assert_eq!(parse_delimited_row(b"abc,\xFF", b','), Err(IMPORT_ERR_INVALID_WORD));
        // Third column rejects with COLUMN_COUNT without growing fields past cap 2.
        assert_eq!(parse_delimited_row(b"a,b,c", b','), Err(IMPORT_ERR_COLUMN_COUNT));

        // Kept buffer grows across multiple unreadable lines and wipes cleanly.
        let mut raw = format!("{HEADER}\n").into_bytes();
        let mut expected_kept = Vec::new();
        for i in 0..16 {
            let line = format!("unreadable-line-{i:02}-{}", "x".repeat(24));
            raw.extend_from_slice(line.as_bytes());
            raw.push(b'\n');
            expected_kept.extend_from_slice(line.as_bytes());
            expected_kept.push(b'\n');
        }
        let mut uw = UserWords::parse(&raw).ok().unwrap();
        assert_eq!(uw.kept_lines(), 16);
        assert_eq!(uw.kept, expected_kept);
        uw.wipe();
        assert_eq!(uw.kept_lines(), 0);
        assert!(uw.kept.is_empty());

        // 5- and 6-syllable readings populate `by_first_pattern` without reallocating `firsts`,
        // and suspend/unsuspend toggles wipe temporary and removed entries cleanly.
        let six_raw = format!("{HEADER}\nㄐㄧㄚˇ ㄧˇ ㄅㄧㄥˇ ㄉㄧㄥ ㄨˋ ㄐㄧˇ\t甲乙丙丁戊己\n");
        let mut uw6 = UserWords::parse(six_raw.as_bytes()).ok().unwrap();
        let six_r: Vec<String> = ["ㄐㄧㄚˇ", "ㄧˇ", "ㄅㄧㄥˇ", "ㄉㄧㄥ", "ㄨˋ", "ㄐㄧˇ"].into_iter().map(String::from).collect();
        assert!(uw6.is_used(&six_r, "甲乙丙丁戊己"));
        let g0 = uw6.gen();
        uw6.suspend(&six_r, "甲乙丙丁戊己", true);
        let g1 = uw6.gen();
        assert_ne!(g0, g1);
        assert!(uw6.is_suspended(&six_r, "甲乙丙丁戊己"));
        assert!(uw6.readings_of_word("甲乙丙丁戊己").is_empty());
        // Duplicate suspend is a no-op and does not advance gen.
        uw6.suspend(&six_r, "甲乙丙丁戊己", true);
        assert_eq!(uw6.gen(), g1);
        // Unsuspend reactivates cleanly; duplicate unsuspend is a no-op.
        uw6.suspend(&six_r, "甲乙丙丁戊己", false);
        let g2 = uw6.gen();
        assert_ne!(g1, g2);
        assert!(uw6.is_used(&six_r, "甲乙丙丁戊己"));
        assert_eq!(uw6.readings_of_word("甲乙丙丁戊己").len(), 1);
        uw6.suspend(&six_r, "甲乙丙丁戊己", false);
        assert_eq!(uw6.gen(), g2);
    }
}
