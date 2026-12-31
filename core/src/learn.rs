//! S4 learning from candidate-window re-picks (docs/spec/learning.md §5.1).
//!
//! Records hold only the five fields of docs/spec/learning.md §10.1: context key, reading,
//! word, weight, day.
//!

/// Han characters kept as context (docs/spec/learning.md §2.1).
pub const MAX_CONTEXT: usize = 2;
/// Context key when no Han character precedes the span (sentence start, after punctuation or ASCII,
/// or no readable left context). Distinct from the global key "". The context key of a span, never a record's:
/// learning and lookup replace it by `next_key` (docs/spec/learning.md §5.3), and `learn_store` drops records that hold it.
pub const SENTINEL: &str = "^";
/// Prefix of the synthetic context keys (docs/spec/learning.md §5.3): at sentence start (`SENTINEL`) a word is learned
/// and looked up under `^>` plus the reading of the syllable right after it, `^>$` when nothing follows.
/// These keys never take part in the last-character level. A one-character word is learned under them only for a
/// syllable reading, not `^>$` or the English/digit classes (rule 10, `single_key_ok`).
pub const NEXT_PREFIX: &str = "^>";
/// Between the syllables of a mid or fine key (`mid_key`, `fine_key`). A control character: no syllable reading holds one, no existing key shape has one, and an older
/// build without the mid and fine keys drops such a record at load (its `learn_store::clean` refuses control characters in a key).
pub const FINE_SEP: char = '\u{1f}';
/// docs/spec/keys-and-composition.md §8.2: punctuation in the composition is a one-cell token under this reserved reading prefix (`_punct_，`); the
/// lexicon has no such reading. An English word kept in the composition (docs/spec/english-mixed.md §4.4, §5.2) is one too (`_punct_rust`).
pub const PUNCT_PREFIX: &str = "_punct_";
/// The reading every English token counts as in a sentence-start key.
const ENGLISH_NEXT: &str = "_punct_en";
/// The reading every digit-string token counts as in a sentence-start key.
const DIGIT_NEXT: &str = "_punct_num";
/// The global key (docs/spec/learning.md §5.4): created only after ≥ 2 distinct full keys learned the same (reading, word).
pub const GLOBAL: &str = "";
/// Half-life in days: one teach stays effective about two weeks; words in
/// regular use keep being refreshed.
pub const HALF_LIFE_DAYS: f64 = 14.0;
/// A record boosts decoding only from this weight up (docs/spec/learning.md §6.2).
pub const ACTIVE: f64 = 0.5;
/// Records decayed below this are dropped on load and on a full rewrite (docs/spec/learning.md §5.6): about 60 days unused, so a
/// repeated teach still has room to accumulate, while long-dead entries do not linger on disk.
pub const PRUNE_FLOOR: f64 = 0.05;
/// A rewrite that drops at least this many faded records, and at least half of all, keeps the file as it was (docs/spec/learning.md §10.3).
/// Day by day only a few fade; so many at once is a long absence or a clock that jumped ahead, and the second is not the user's doing.
pub const PREV_MIN: usize = 10;
/// At most this many records; the lowest weights go first (docs/spec/learning.md §5.6). New words (`NEWWORD`) are counted apart.
pub const CAPACITY: usize = 50_000;
/// What `Learner::remove_at` may spend on patching the index, for each record of the store, before it rebuilds the index instead; the unit is one
/// position of a bucket looked at. Spent in full it takes about as long as a rebuild of a store with the readings of the lexicon.
const PATCH_BUDGET: u64 = 1_600;
/// What patching one record out costs besides the positions looked at, in the same unit.
const PATCH_BASE: u64 = 3_000;

// ---- New-word B (docs/spec/learning.md §8) ----

/// Context field of a new-word record (docs/spec/learning.md §8.3): a sentinel distinct from the sentence-start keys (`NEXT_PREFIX`) and
/// the global "". Neither `context_key` nor `record_key` returns it, so the S4 lookups never match it; versions
/// without new-word B skip these lines at load, because their `legal_context` requires `context_key(c) == c` and
/// `context_key("#")` is "^".
pub const NEWWORD: &str = "#";
/// Syllables (= characters) of a learned new word (docs/spec/learning.md §8.2).
pub const NEWWORD_MIN: usize = 2;
pub const NEWWORD_MAX: usize = 4;
/// At most this many new-word records, trimmed lowest weight first apart from `CAPACITY` (docs/spec/learning.md §8.3): in memory at every
/// new-word learn (`learn_new`), on load and at every full rewrite (`prune`).
pub const NEWWORD_CAP: usize = 2_000;
/// Characters that split a run of re-picked single characters (docs/spec/learning.md §8.2): high-frequency function characters. Table T1,
/// the one the pre-study simulation used (picked after looking at dev, so in sample). It was not swept in this slice:
/// docs/spec/learning.md §15.3 keeps T1 and leaves other tables out of scope.
pub const NEWWORD_BREAK: &str = "的了是在再嗎呢吧啊喔耶囉啦欸也而就和或與及跟你我他她它們這那有沒要會很都還又給把被讓";
/// A run made only of these is never learned (docs/spec/learning.md §8.2): numbers, codes and amounts.
pub const NEWWORD_DIGITS: &str = "〇零一二三四五六七八九十百千萬億兩壹貳參肆伍陸柒捌玖拾佰仟";
/// Entry score (log10) of a new word of decayed weight w: `S_MIN + (S_MAX - S_MIN) * w / (w + 1)` (docs/spec/learning.md §8.4).
/// Chosen by the docs/spec/learning.md §15.3 sweep: of [-5,-3], [-4,-2] and [-3,-1], every range passed the
/// veto, net >= 0 and class (i) = 0 in all four cvtune/wikitune x chat/formal cells; [-3,-1] has the largest summed net
/// (190 against 186 and 181). Never tuned on the dev sets.
pub const NEWWORD_S_MIN: f64 = -3.0;
pub const NEWWORD_S_MAX: f64 = -1.0;
/// docs/spec/learning.md §8.2 item 2: a run is not learned when the best lexicon word under its reading scores above
/// this (log10, the file score before capping and demotion), so a learned word never covers a strong lexicon word. -6.5
/// sits above every wiki-sourced row of overlay-add.tsv ([-7.67, -6.61]) and the base's three count-less modes (-7.47,
/// -7.17, -7.04), which therefore do not block, and below the manual overlay rows (-6.29 to -5.43), the whole names
/// layer (-5.54 to -3.75) and the eight base words the 2026-10-10 sweep saw covered (lowest 工黨 -6.09), which do. Chosen
/// after looking at those 16 rows (in sample); the cvtune and formal sweep of docs/spec/learning.md §15.3 is its first test.
pub const NEWWORD_SHADOW: f64 = -6.5;
/// docs/spec/learning.md §8.2 item 5 (variant B, on after a measurement): a run
/// learned under docs/spec/learning.md §8.2 also teaches each contiguous sub-span of NEWWORD_MIN..=NEWWORD_MAX characters that holds a
/// re-picked character, is not all NEWWORD_DIGITS and whose reading has no lexicon word at all. Off: rule A only.
pub const NEWWORD_SUBSPANS: bool = true;

/// docs/spec/learning.md §8.4: the entry score of a new word of decayed weight `w`.
pub fn newword_score(w: f64) -> f64 {
    NEWWORD_S_MIN + (NEWWORD_S_MAX - NEWWORD_S_MIN) * (w / (w + 1.0))
}

pub(crate) fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF | 0x2A700..=0x2EBEF
        | 0x30000..=0x3134F | 0x2F800..=0x2FA1F | 0x3007)
}

/// docs/spec/learning.md §2.1: the last ≤ 2 consecutive Han characters at the end of `prefix`, stopping at any non-Han
/// character; `SENTINEL` when there is none. Shared by learning and decoding.
pub fn context_key(prefix: &str) -> String {
    let tail: Vec<char> = prefix.chars().rev().take_while(|&c| is_han(c)).take(MAX_CONTEXT).collect();
    if tail.is_empty() {
        SENTINEL.to_string()
    } else {
        tail.into_iter().rev().collect()
    }
}

/// The last `n` characters of `s` (by `chars()`, never a byte slice: docs/spec/semantic-rerank.md §5.2).
pub fn last_chars(s: &str, n: usize) -> String {
    s.chars().skip(s.chars().count().saturating_sub(n)).collect()
}

/// docs/spec/english-mixed.md §4.4, §5.2 as docs/spec/english-mixed.md §2, §3.1 widens it: the English text of a token reading (`_punct_rust` -> `rust`, `_punct_gta6` -> `gta6`):
/// the text after `PUNCT_PREFIX`, non-empty, every character in `[A-Za-z0-9,.;/-]` or, in a text that has a letter, `'` (`don't`), and not a lone
/// character of the digit alphabet (that is a digit-string token, `digit_of`). No punctuation mark (a lone `'` is one), tone symbol or space unit is one.
pub fn english_of(reading: &str) -> Option<&str> {
    let w = reading.strip_prefix(PUNCT_PREFIX)?;
    let text = !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b",.;/-'".contains(&b));
    let word = !w.contains('\'') || w.bytes().any(|b| b.is_ascii_alphabetic());
    (text && word && digit_of(reading).is_none()).then_some(w)
}

/// The key of a digit-string token (`_punct_2` -> `2`, also `.` `/` `-`; docs/spec/english-mixed.md §7.1): the text after `PUNCT_PREFIX`
/// is exactly one character of the digit alphabet. No other token is one: single marks are `[ ] \\ ' = \``, Shift marks are full-width,
/// English tokens are letters, a space unit is a space and the tone-key marks of rule 22a are tone symbols.
pub fn digit_of(reading: &str) -> Option<char> {
    let mut cs = reading.strip_prefix(PUNCT_PREFIX)?.chars();
    let (c, None) = (cs.next()?, cs.next()) else { return None };
    crate::digits::is_alphabet(c).then_some(c)
}

/// docs/spec/english-mixed.md §5.4: a space unit, the token a Space types after an English token (`_punct_ `).
pub fn is_space_unit(reading: &str) -> bool {
    reading.strip_prefix(PUNCT_PREFIX) == Some(" ")
}

/// The one test "English token or space unit": the two kinds of unit that count as one kind of neighbour (sentence-start key,
/// `next_key`) and that a Space types a space after (`Engine::breaks_with_space`).
pub fn english_or_space(reading: &str) -> bool {
    english_of(reading).is_some() || is_space_unit(reading)
}

/// The key a word under `SENTINEL` is learned and looked up with; `next` is the reading of the syllable
/// right after the word (`None`: the word ends the composition). An English token or a space unit after the word counts as
/// one kind of neighbour, not as the word it holds (docs/spec/english-mixed.md §5.5): `^>_punct_en`. Every sentence-start key comes through here.
pub fn next_key(next: Option<&str>) -> String {
    let next = if next.is_some_and(english_or_space) {
        Some(ENGLISH_NEXT)
    } else if next.is_some_and(|r| digit_of(r).is_some()) {
        Some(DIGIT_NEXT) // docs/spec/english-mixed.md §7.4: a digit string counts as one kind of neighbour, whichever digit it is
    } else {
        next
    };
    format!("{NEXT_PREFIX}{}", next.unwrap_or("$"))
}

/// A syllable reading that may stand inside a mid or fine key: not empty, not `$`, not an English token, a space unit, a digit string or punctuation
/// (every one of them is a `_punct_` reading), no control character.
fn key_syllable_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(PUNCT_PREFIX) && s != "$" && !s.chars().any(char::is_control)
}

/// docs/spec/learning.md §7.1: the mid key, the key of a sentence-start single character, `^>` plus the
/// next two syllables joined by `FINE_SEP`. `None` when one of the two is missing, or is an English token, a space unit, a digit string or punctuation
/// (every one of them is a `_punct_` reading): no mid key then, only the coarse one (`next_key`; punctuation stops only the mid and fine keys, so a punctuation mark
/// right after the word keeps its coarse key `^>_punct_，`, while English and digits stop every layer). The text of the key is a fixed format.
pub fn mid_key(a: Option<&str>, b: Option<&str>) -> Option<String> {
    let (a, b) = (a?, b?);
    (key_syllable_ok(a) && key_syllable_ok(b)).then(|| format!("{NEXT_PREFIX}{a}{FINE_SEP}{b}"))
}

/// Whether `key` is exactly a well-formed `mid_key`: `^>`, a syllable, `FINE_SEP`, a syllable.
pub fn is_mid_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix(NEXT_PREFIX) else { return false };
    let mut it = rest.split(FINE_SEP);
    matches!((it.next(), it.next(), it.next()), (Some(a), Some(b), None) if mid_key(Some(a), Some(b)).is_some_and(|k| k == key))
}

/// docs/spec/learning.md §7.1: the fine key, `^>` plus the next three syllables joined by `FINE_SEP`; `c` is the third one, and `None` means the
/// composition ends after the second (the key ends in `$`), so the caller passes `None` only for a position past the end of the composition. `None` when `a`
/// or `b` is missing or any syllable that is there is not a plain one (`mid_key`): a layer that is not recorded means no longer layer is.
pub fn fine_key(a: Option<&str>, b: Option<&str>, c: Option<&str>) -> Option<String> {
    let mid = mid_key(a, b)?;
    match c {
        None => Some(format!("{mid}{FINE_SEP}$")),
        Some(c) => key_syllable_ok(c).then(|| format!("{mid}{FINE_SEP}{c}")),
    }
}

/// Whether `key` is exactly a well-formed `fine_key`: `^>`, a syllable, `FINE_SEP`, a syllable, `FINE_SEP`, a syllable or `$`.
pub fn is_fine_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix(NEXT_PREFIX) else { return false };
    let mut it = rest.split(FINE_SEP);
    match (it.next(), it.next(), it.next(), it.next()) {
        (Some(a), Some(b), Some(c), None) => fine_key(Some(a), Some(b), (c != "$").then_some(c)).is_some_and(|k| k == key),
        _ => false,
    }
}

/// The one place a span's context key becomes the key records are learned and looked up under (sentence-start key): `^`
/// becomes `next_key(next)`, every other key is kept. Decoding, the commit and the prediction row all call it.
pub fn record_key(context: String, next: Option<&str>) -> String {
    if context == SENTINEL {
        next_key(next)
    } else {
        context
    }
}

/// Which lookup level answered (docs/spec/learning.md §6.1, §5.4): decides the boost size (`lm::LEARN_EPS` or the smaller global one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Exact,
    LastChar,
    Global,
}

/// docs/spec/learning.md §4.4: the key prefix of a pick from the prediction row of an open English run (`^en:k` for Shift+K): the prefix and
/// the English part in lower case. Only that row's order reads these records (`Learner::en_weight`): no decode, window, ordinary row or
/// rerank weight looks a context up that starts with it, and they never count toward the global level.
pub const EN_PREFIX: &str = "^en:";

/// A one-character word: no global level, no last-character level, learned only under a full two-character
/// context (docs/spec/learning.md §5.3) or at sentence start under `^>` plus the next syllable's reading (rule 10, `single_key_ok`).
pub fn is_single(word: &str) -> bool {
    word.chars().count() == 1
}

/// Exactly `MAX_CONTEXT` Han characters: the key a one-character word is learned under after Han text (two-character context).
pub fn is_full_context(key: &str) -> bool {
    key.chars().count() == MAX_CONTEXT && key.chars().all(is_han)
}

/// The keys a one-character word is learned and kept under, the one test `teach` and `learn_store::valid` share: a full
/// two-Han-character key (two-character context), or at sentence start `^>` plus the reading of the syllable right after it (rule 10, the coarse key) or
/// plus the readings of the next two (the mid key, `mid_key`) or three (the fine key, `fine_key`).
/// Not `^>$` (nothing follows), not the English/space or digit neighbour classes (`^>_punct_en`, `^>_punct_num`: one
/// teach would boost the word before any English word or any number, not only before the same reading), not bare `^`. A punctuation mark after the word is a plain
/// coarse key (`^>_punct_，`: the coarse layer only lifts and the reranker gates it); only the mid and fine keys refuse punctuation.
pub fn single_key_ok(key: &str) -> bool {
    is_full_context(key)
        || is_mid_key(key)
        || is_fine_key(key)
        || key.strip_prefix(NEXT_PREFIX).is_some_and(|next| !matches!(next, "" | "$" | ENGLISH_NEXT | DIGIT_NEXT) && !next.contains(FINE_SEP))
}

/// One learned record (docs/spec/learning.md §5.1, §10.1). `day` is the local calendar day as days since 1970-01-01.
/// No `Debug`: it holds learned words (docs/spec/c-abi.md §7, types holding input text).
#[derive(Clone, PartialEq)]
pub struct Record {
    pub context: String,
    pub reading: Vec<String>,
    pub word: String,
    pub weight: f64,
    pub day: i64,
}

/// Local calendar day as days since 1970-01-01 (the `Record::day` unit).
#[cfg(unix)]
pub fn local_day() -> i64 {
    #[repr(C)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        mday: i32,
        mon: i32,
        year: i32,
        wday: i32,
        yday: i32,
        isdst: i32,
        gmtoff: i64,
        zone: *const std::ffi::c_char,
    }
    extern "C" {
        fn time(t: *mut i64) -> i64;
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }
    // SAFETY: `time` accepts NULL; `localtime_r` fills `tm`, laid out as in <time.h> on macOS and glibc.
    let (t, off) = unsafe {
        let t = time(std::ptr::null_mut());
        let mut tm: Tm = std::mem::zeroed();
        let off = if localtime_r(&t, &mut tm).is_null() { 0 } else { tm.gmtoff };
        (t, off)
    };
    (t + off).div_euclid(86_400)
}

/// Windows: the user's local calendar date (daylight saving included) from `GetLocalTime`, converted to days since 1970-01-01.
#[cfg(windows)]
pub fn local_day() -> i64 {
    // SAFETY: `GetLocalTime` fills the whole struct and cannot fail.
    let st = unsafe {
        let mut st: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st);
        st
    };
    days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64)
}

/// Days from 1970-01-01 to the proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
#[cfg(any(windows, test))]
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Weight of `r` on `today`: halves every `HALF_LIFE_DAYS`; a clock that went back never grows it.
pub(crate) fn decayed(r: &Record, today: i64) -> f64 {
    r.weight * 0.5f64.powf((today - r.day).max(0) as f64 / HALF_LIFE_DAYS)
}

/// First Bopomofo symbol of each syllable of `reading` (for pattern lookup in `Layout::Pinyin`); `None` when empty,
/// longer than `MAX_PATTERN_LEN`, or any syllable does not start with a Bopomofo letter.
fn reading_firsts(reading: &[String]) -> Option<Vec<char>> {
    if reading.is_empty() || reading.len() > crate::pattern::MAX_PATTERN_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(reading.len());
    for s in reading {
        let c = s.chars().next()?;
        if !crate::pattern::is_bopomofo(c) {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

fn ctx_bucket(context: &str) -> Option<Option<char>> {
    if context == SENTINEL || context == GLOBAL || context == NEWWORD || context.starts_with(EN_PREFIX) {
        None
    } else if context.strip_prefix(NEXT_PREFIX) == Some("$") {
        Some(None)
    } else if context.starts_with(NEXT_PREFIX) {
        None
    } else {
        Some(Some(context.chars().next_back()?))
    }
}

fn push_ctx_idx(sentence_end: &mut Vec<usize>, by_last_han: &mut std::collections::HashMap<char, Vec<usize>>, context: &str, idx: usize) {
    match ctx_bucket(context) {
        Some(None) => sentence_end.push(idx),
        Some(Some(ch)) => by_last_han.entry(ch).or_default().push(idx),
        None => {}
    }
}

/// In-memory learning model (docs/spec/learning.md §1). `index` maps a reading (exact syllable sequence, preserving
/// syllable boundaries) to its record positions so decoding can ask "does this reading have any record" in one hash lookup.
/// `by_first` groups the reading keys in `index` by each syllable's first Bopomofo symbol so pattern decoding (`Layout::Pinyin`)
/// finds learned readings matching a pattern span in O(1) per key.
/// `by_last_han` and `sentence_end` index records by context bucket for O(bucket) Flypy completion recall.
///
/// R2: holds context strings and candidate words/readings, so never derives `Debug`.
#[derive(Default)]
pub struct Learner {
    records: Vec<Record>,
    index: std::collections::HashMap<Vec<String>, Vec<usize>>,
    by_first: std::collections::HashMap<Vec<char>, Vec<Vec<String>>>,
    by_last_han: std::collections::HashMap<char, Vec<usize>>,
    sentence_end: Vec<usize>,
    /// How many records are new words (`NEWWORD`): with none, decoding skips the new-word lookups entirely.
    new_count: usize,
    /// Monotonic mutation counter for composition-scoped decoder cache invalidation.
    gen: u64,
}

impl Learner {
    pub fn from_records(records: Vec<Record>) -> Learner {
        let mut l = Learner {
            records,
            index: Default::default(),
            by_first: Default::default(),
            by_last_han: Default::default(),
            sentence_end: Vec::new(),
            new_count: 0,
            gen: 0,
        };
        l.reindex();
        l
    }
    pub(crate) fn gen(&self) -> u64 {
        self.gen
    }
    fn reindex(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        self.index.clear();
        self.by_first.clear();
        self.by_last_han.clear();
        self.sentence_end.clear();
        for (i, r) in self.records.iter().enumerate() {
            let rk = r.reading.clone();
            let bucket = self.index.entry(rk.clone()).or_default();
            if bucket.is_empty() {
                if let Some(firsts) = reading_firsts(&r.reading) {
                    self.by_first.entry(firsts).or_default().push(rk);
                }
            }
            bucket.push(i);
            push_ctx_idx(&mut self.sentence_end, &mut self.by_last_han, &r.context, i);
        }
        self.new_count = self.records.iter().filter(|r| r.context == NEWWORD).count();
    }
    /// Pattern lookup (`Layout::Pinyin`): every learned reading whose first symbols appear in `keys` and whose syllables match
    /// `units`, with its `Unit::AnyOf` penalty sum. Empty when the learner has no matching entries.
    pub(crate) fn matching_readings(&self, keys: &[Vec<char>], units: &[crate::pattern::Unit]) -> Vec<(Vec<String>, f64)> {
        if self.by_first.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for key in keys {
            let Some(rkeys) = self.by_first.get(key.as_slice()) else {
                continue;
            };
            for rk in rkeys {
                let Some(ix) = self.index.get(rk.as_slice()) else { continue };
                let Some(&first_idx) = ix.first() else { continue };
                let reading = &self.records[first_idx].reading;
                if let Some(pen) = crate::pattern::reading_unit_penalty(reading, units) {
                    out.push((reading.clone(), pen));
                }
            }
        }
        out
    }
    fn remove_ctx_index(&mut self, i: usize, last: usize) {
        match ctx_bucket(&self.records[i].context) {
            Some(None) => self.sentence_end.retain(|&j| j != i),
            Some(Some(ch)) => {
                let empty = self.by_last_han.get_mut(&ch).is_some_and(|b| {
                    b.retain(|&j| j != i);
                    b.is_empty()
                });
                if empty {
                    self.by_last_han.remove(&ch);
                }
            }
            None => {}
        }
        if i != last {
            match ctx_bucket(&self.records[last].context) {
                Some(None) => {
                    *self.sentence_end.iter_mut().find(|j| **j == last).expect("ctx indexed") = i;
                }
                Some(Some(ch)) => {
                    let b = self.by_last_han.get_mut(&ch).expect("ctx indexed");
                    *b.iter_mut().find(|j| **j == last).expect("ctx indexed") = i;
                }
                None => {}
            }
        }
    }
    /// True when any new-word record exists.
    pub fn has_new_words(&self) -> bool {
        self.new_count > 0
    }
    /// docs/spec/learning.md §8.4: new words of `reading` with decayed weight ≥ `ACTIVE`, heaviest first (ties by word).
    pub fn new_words(&self, reading: &[String], today: i64) -> Vec<(&str, f64)> {
        let mut v = self.new_words_weighed(reading, today);
        v.retain(|x| x.1 >= ACTIVE);
        v
    }
    /// Every new word of `reading` whatever its weight, heaviest first: what the candidate window lists, so ⌘⌫ can
    /// reach any record still on disk.
    pub fn new_words_all(&self, reading: &[String], today: i64) -> Vec<&str> {
        self.new_words_weighed(reading, today).into_iter().map(|x| x.0).collect()
    }
    /// The new words of `reading` with their decayed weights, heaviest first (ties by word).
    fn new_words_weighed(&self, reading: &[String], today: i64) -> Vec<(&str, f64)> {
        if self.new_count == 0 {
            return Vec::new();
        }
        let mut v: Vec<(&str, f64)> = self.new_records(reading).map(|r| (r.word.as_str(), decayed(r, today))).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }
    fn new_records(&self, reading: &[String]) -> impl Iterator<Item = &Record> {
        self.index.get(reading).into_iter().flatten().map(|&i| &self.records[i]).filter(|r| r.context == NEWWORD)
    }
    /// Decayed weight of the new word (reading, word), whatever it is (docs/spec/learning.md §8.4: a fixed new word scores from its record
    /// without the `ACTIVE` threshold); `None` without a record.
    pub fn new_word_weight(&self, reading: &[String], word: &str, today: i64) -> Option<f64> {
        if self.new_count == 0 {
            return None;
        }
        self.find(NEWWORD, reading, word).map(|i| decayed(&self.records[i], today))
    }
    /// Every new word of `reading` with decayed weight ≥ `PRUNE_FLOOR`, heaviest first: `(word, decayed_weight, stored_weight, last_used_day)`.
    pub(crate) fn new_words_detailed(&self, reading: &[String], today: i64) -> Vec<(&str, f64, f64, i64)> {
        if self.new_count == 0 {
            return Vec::new();
        }
        let mut v: Vec<(&str, f64, f64, i64)> = self
            .new_records(reading)
            .filter_map(|r| {
                let w = decayed(r, today);
                (w >= PRUNE_FLOOR).then_some((r.word.as_str(), w, r.weight, r.day))
            })
            .collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }
    /// Distinct readings recorded for `word`, excluding `EN_PREFIX` and records decayed below `PRUNE_FLOOR`.
    pub(crate) fn readings_of_word(&self, word: &str, today: i64) -> Vec<&[String]> {
        let mut out: Vec<&[String]> = Vec::new();
        for r in &self.records {
            if r.word == word && !r.context.starts_with(EN_PREFIX) && decayed(r, today) >= PRUNE_FLOOR {
                let rs = r.reading.as_slice();
                if !out.contains(&rs) {
                    out.push(rs);
                }
            }
        }
        out
    }
    /// Exact same lookup order and filtering as `lookup`, also returning each winner record's `(stored_weight, day)`.
    pub(crate) fn lookup_detailed(&self, context: &str, reading: &[String], today: i64) -> (Level, Vec<(&str, f64, f64, i64)>) {
        let Some(ix) = self.index.get(reading) else { return (Level::Global, Vec::new()) };
        let last = context.chars().next_back().filter(|_| context != SENTINEL && context != GLOBAL && !context.starts_with(NEXT_PREFIX));
        let levels: [(Level, &dyn Fn(&str) -> bool); 3] = [
            (Level::Exact, &|c| c == context),
            (Level::LastChar, &|c| last.is_some_and(|l| c != SENTINEL && c != GLOBAL && !c.starts_with(NEXT_PREFIX) && !c.starts_with(EN_PREFIX) && c.chars().next_back() == Some(l))),
            (Level::Global, &|c| c == GLOBAL),
        ];
        for (lv, level) in levels {
            let single_barred = lv == Level::LastChar;
            let mut hits: Vec<(&str, f64, f64, i64)> = Vec::new();
            for &i in ix {
                let r = &self.records[i];
                let w = decayed(r, today);
                if w < ACTIVE || !level(&r.context) || (single_barred && is_single(&r.word)) {
                    continue;
                }
                match hits.iter_mut().find(|h| h.0 == r.word) {
                    Some(h) => {
                        if w > h.1 {
                            h.1 = w;
                            h.2 = r.weight;
                            h.3 = r.day;
                        }
                    }
                    None => hits.push((r.word.as_str(), w, r.weight, r.day)),
                }
            }
            if !hits.is_empty() {
                hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(b.0)));
                return (lv, hits);
            }
        }
        (Level::Global, Vec::new())
    }
    /// Day of the new word (reading, word)'s record; `None` without one.
    pub fn new_word_day(&self, reading: &[String], word: &str) -> Option<i64> {
        if self.new_count == 0 {
            return None;
        }
        self.find(NEWWORD, reading, word).map(|i| self.records[i].day)
    }
    /// docs/spec/learning.md §8.2 item 3: learn (or strengthen by 1 after decay) the new word (reading, word); returns the record.
    /// Past `NEWWORD_CAP` the lowest new words go at once, as `prune` would trim them (docs/spec/learning.md §8.3), so appends between full
    /// rewrites never grow the new words in memory past the cap (the returned record can be among those dropped).
    pub fn learn_new(&mut self, reading: &[String], word: &str, today: i64) -> Record {
        let r = self.bump(NEWWORD, reading, word, today, 1.0);
        if self.new_count > NEWWORD_CAP {
            let w: Vec<f64> = self.records.iter().map(|r| decayed(r, today)).collect();
            let mut new: Vec<usize> = (0..w.len()).filter(|&i| self.records[i].context == NEWWORD).collect();
            let drop = over_cap(&mut new, NEWWORD_CAP, &w).to_vec();
            self.remove_at(drop);
        }
        r
    }
    /// docs/spec/learning.md §8.5 "used": +1 after decay. `None` without a record: a use never creates one. The caller counts a word at
    /// most once per local day (the engine passes only records not dated today).
    pub fn use_new(&mut self, reading: &[String], word: &str, today: i64) -> Option<Record> {
        self.find(NEWWORD, reading, word)?;
        Some(self.bump(NEWWORD, reading, word, today, 1.0))
    }
    /// docs/spec/learning.md §8.5 "re-picked away": halve the decayed weight; `None` without a record.
    pub fn halve_new(&mut self, reading: &[String], word: &str, today: i64) -> Option<Record> {
        let i = self.find(NEWWORD, reading, word)?;
        let r = &mut self.records[i];
        r.weight = decayed(r, today) * 0.5;
        r.day = today;
        let out = r.clone();
        self.gen = self.gen.wrapping_add(1);
        Some(out)
    }
    pub fn records(&self) -> &[Record] {
        &self.records
    }
    /// Each distinct reading with the positions (in `records`) of the records that have it, in no particular order: a scan over readings visits each
    /// once (docs/spec/prediction.md §3.3 step 8, `Engine::pred_gate`). Reads only.
    pub fn by_reading(&self) -> impl Iterator<Item = (&[String], &[usize])> {
        self.index.iter().map(|(r, ix)| (r.as_slice(), ix.as_slice()))
    }
    /// Active-bucket records matching `learn_ctx` (`^>$` for sentence start, else records sharing the last Han character).
    pub fn context_records(&self, learn_ctx: &str) -> impl Iterator<Item = &Record> {
        let slice: &[usize] = match ctx_bucket(learn_ctx) {
            Some(None) => self.sentence_end.as_slice(),
            Some(Some(ch)) => self.by_last_han.get(&ch).map_or(&[], Vec::as_slice),
            None => &[],
        };
        slice.iter().map(|&i| &self.records[i])
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
    /// True when any record (under any key) exists for `reading`.
    pub fn has_reading(&self, reading: &[String]) -> bool {
        !self.index.is_empty() && self.index.contains_key(reading)
    }
    /// Every record of `NEWWORD` (`(reading, word, decayed_weight)`), filtered to weight ≥ `ACTIVE`
    /// when `active_only` is set, sorted heaviest first (ties by word). Used by toneless decoders.
    pub fn new_word_entries(&self, today: i64, active_only: bool) -> Vec<(&[String], &str, f64)> {
        if self.new_count == 0 {
            return Vec::new();
        }
        let mut v: Vec<(&[String], &str, f64)> = self
            .records
            .iter()
            .filter(|r| r.context == NEWWORD)
            .filter_map(|r| {
                let w = decayed(r, today);
                (!active_only || w >= ACTIVE).then_some((r.reading.as_slice(), r.word.as_str(), w))
            })
            .collect();
        v.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(b.1)));
        v
    }
    /// Sentence-start contexts (`^>...`) recorded under `reading`, sorted and deduplicated.
    pub fn sentence_start_contexts(&self, reading: &[String]) -> Vec<&str> {
        let mut v: Vec<&str> = self
            .index
            .get(reading)
            .map(|ix| {
                ix.iter()
                    .map(|&i| self.records[i].context.as_str())
                    .filter(|c| c.starts_with(NEXT_PREFIX))
                    .collect()
            })
            .unwrap_or_default();
        v.sort_unstable();
        v.dedup();
        v
    }
    /// Every word recorded for `reading` under any key (decoding enumerates these beyond PER_KEY).
    pub fn words_of(&self, reading: &[String]) -> Vec<&str> {
        let mut v: Vec<&str> = self
            .index
            .get(reading)
            .map(|ix| ix.iter().map(|&i| self.records[i].word.as_str()).collect())
            .unwrap_or_default();
        v.sort_unstable();
        v.dedup();
        v
    }
    fn find(&self, context: &str, reading: &[String], word: &str) -> Option<usize> {
        self.index
            .get(reading)?
            .iter()
            .copied()
            .find(|&i| self.records[i].context == context && self.records[i].word == word)
    }
    /// Adds `delta` to the decayed weight of (context, reading, word), creating the record if needed;
    /// returns the record as it now is.
    fn bump(&mut self, context: &str, reading: &[String], word: &str, today: i64, delta: f64) -> Record {
        self.gen = self.gen.wrapping_add(1);
        match self.find(context, reading, word) {
            Some(i) => {
                let r = &mut self.records[i];
                r.weight = decayed(r, today) + delta;
                r.day = today;
                r.clone()
            }
            None => {
                let idx = self.records.len();
                let rk = reading.to_vec();
                let bucket = self.index.entry(rk.clone()).or_default();
                if bucket.is_empty() {
                    if let Some(firsts) = reading_firsts(reading) {
                        self.by_first.entry(firsts).or_default().push(rk);
                    }
                }
                bucket.push(idx);
                push_ctx_idx(&mut self.sentence_end, &mut self.by_last_han, context, idx);
                self.new_count += (context == NEWWORD) as usize;
                let r = Record {
                    context: context.to_string(),
                    reading: reading.to_vec(),
                    word: word.to_string(),
                    weight: delta,
                    day: today,
                };
                self.records.push(r.clone());
                r
            }
        }
    }
    /// Halves the decayed weight of (context, reading, word) if it has a record; returns the record as it now is.
    /// A re-pick halves the displaced word under the keys it is committed with and, when different, under the keys
    /// it was picked with (docs/spec/learning.md §5.5; a sentence-start single character has up to three, docs/spec/learning.md §7.1).
    pub fn halve(&mut self, context: &str, reading: &[String], word: &str, today: i64) -> Option<Record> {
        let i = self.find(context, reading, word)?;
        self.gen = self.gen.wrapping_add(1);
        let r = &mut self.records[i];
        r.weight = decayed(r, today) * 0.5;
        r.day = today;
        Some(r.clone())
    }
    /// One re-pick at commit (docs/spec/learning.md §4.1, §5.1): `context` is a full key from `context_key`, `displaced` the
    /// word shown before the pick (its weight halves if it had a record under this key). Returns the
    /// records it changed, as they now are (displaced, taught, global; at most 3): what an append
    /// writes (docs/spec/learning.md §10.3).
    pub fn teach(&mut self, context: &str, reading: &[String], word: &str, displaced: &str, today: i64) -> Vec<Record> {
        // The bare "^" is never a record key (docs/spec/learning.md §5.3; memory matches the disk, where `valid` drops it).
        // docs/spec/learning.md §5.3, §7.1: a single character learns only under a full two-character Han context or a
        // sentence-start key `^>` plus a syllable reading (not "^", not a one-character key, not `^>$` or the
        // English/digit classes); see `single_key_ok`.
        if context == SENTINEL || (is_single(word) && !single_key_ok(context)) {
            return Vec::new();
        }
        let mut touched = Vec::with_capacity(3);
        touched.extend(self.halve(context, reading, displaced, today));
        touched.push(self.bump(context, reading, word, today, 1.0));
        if is_single(word) {
            return touched; // never globalizes (docs/spec/learning.md §5.3)
        }
        // docs/spec/learning.md §5.4 globalize: ≥ 2 distinct full keys with an active record. All sentence-start keys (`NEXT_PREFIX`)
        // count as one key, as the single "^" once did. A new-word record is never a context (docs/spec/learning.md §8.3).
        let Some(ix) = self.index.get(reading) else { return touched };
        let keys: std::collections::HashSet<&str> = ix
            .iter()
            .map(|&i| &self.records[i])
            .filter(|r| r.word == word && r.context != GLOBAL && r.context != NEWWORD && !r.context.starts_with(EN_PREFIX) && decayed(r, today) >= ACTIVE)
            .map(|r| if r.context.starts_with(NEXT_PREFIX) { NEXT_PREFIX } else { r.context.as_str() })
            .collect();
        if keys.len() >= 2 {
            let prev = self.find(GLOBAL, reading, word).map(|i| self.records[i].clone());
            let have = prev.as_ref().map_or(0.0, |r| decayed(r, today));
            let now = self.bump(GLOBAL, reading, word, today, (1.0 - have).max(0.0));
            // A global already at full weight today is unchanged: nothing to append for it.
            if prev.as_ref() != Some(&now) {
                touched.push(now);
            }
        }
        touched
    }
    /// docs/spec/learning.md §4.4: one pick from the row of an open English run, at the commit: weight + 1 under the `EN_PREFIX` key `context`.
    /// Nothing is halved and nothing globalizes. Returns the record as it now is.
    pub fn teach_en(&mut self, context: &str, reading: &[String], word: &str, today: i64) -> Record {
        debug_assert!(context.starts_with(EN_PREFIX));
        self.bump(context, reading, word, today, 1.0)
    }
    /// The decayed weight of the `EN_PREFIX` record (context, reading, word) when it is active (`ACTIVE`), else 0: what orders the row of an
    /// open English run.
    pub fn en_weight(&self, context: &str, reading: &[String], word: &str, today: i64) -> f64 {
        self.find(context, reading, word).map(|i| decayed(&self.records[i], today)).filter(|&w| w >= ACTIVE).unwrap_or(0.0)
    }
    /// Words with an active record for `reading` reachable from `context` by the docs/spec/learning.md §6.1 lookup order
    /// (exact, last character, global), with their decayed weight, and the level that answered. The
    /// first level that has any usable record answers; a word found by several records of that level
    /// keeps the highest weight. Single characters skip the last-character level (docs/spec/learning.md §5.3); a
    /// single-character record under any key but `single_key_ok`'s cannot exist (the single-character rules: teach
    /// does not make one, and load drops old ones). A synthetic key (`NEXT_PREFIX`) has no
    /// last-character level, like "^".
    pub fn lookup(&self, context: &str, reading: &[String], today: i64) -> (Level, Vec<(&str, f64)>) {
        let Some(ix) = self.index.get(reading) else { return (Level::Global, Vec::new()) };
        let last = context.chars().next_back().filter(|_| context != SENTINEL && context != GLOBAL && !context.starts_with(NEXT_PREFIX));
        let levels: [(Level, &dyn Fn(&str) -> bool); 3] = [
            (Level::Exact, &|c| c == context),
            (Level::LastChar, &|c| last.is_some_and(|l| c != SENTINEL && c != GLOBAL && !c.starts_with(NEXT_PREFIX) && !c.starts_with(EN_PREFIX) && c.chars().next_back() == Some(l))),
            (Level::Global, &|c| c == GLOBAL),
        ];
        for (lv, level) in levels {
            // No last-character level for single characters. Single-character records under any
            // key but `single_key_ok`'s do not exist: teach never makes them and load drops old ones.
            let single_barred = lv == Level::LastChar;
            let mut hits: Vec<(&str, f64)> = Vec::new();
            for &i in ix {
                let r = &self.records[i];
                let w = decayed(r, today);
                if w < ACTIVE || !level(&r.context) || (single_barred && is_single(&r.word)) {
                    continue;
                }
                match hits.iter_mut().find(|h| h.0 == r.word) {
                    Some(h) => h.1 = h.1.max(w),
                    None => hits.push((r.word.as_str(), w)),
                }
            }
            if !hits.is_empty() {
                hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(b.0)));
                return (lv, hits);
            }
        }
        (Level::Global, Vec::new())
    }
    /// Removes the records at positions `drop` with swap_remove, patching the index instead of rebuilding it: every learning Enter on a full
    /// store trims one record and the first write of a day some hundreds, and a rebuild takes a good part of the 16 ms key budget or more. A
    /// patch looks through the buckets of the record, so once `PATCH_BUDGET` is spent the rest goes without and the index is rebuilt once:
    /// a store away for months can lose all its records in one prune. Record order is not kept; it is the same however the index is mended.
    /// Returns whether the index was rebuilt.
    fn remove_at(&mut self, mut drop: Vec<usize>) -> bool {
        if drop.is_empty() {
            return false;
        }
        self.gen = self.gen.wrapping_add(1);
        // Highest first: whatever sits last is never a later victim.
        drop.sort_unstable_by(|a, b| b.cmp(a));
        let budget = PATCH_BUDGET * self.records.len() as u64;
        let mut spent = 0;
        for (n, &i) in drop.iter().enumerate() {
            if spent > budget {
                for &i in &drop[n..] {
                    self.records.swap_remove(i);
                }
                self.reindex();
                return true;
            }
            spent += self.patch_out(i);
        }
        false
    }
    /// Takes the record at `i` out with swap_remove and its index entries with it; returns the cost (`PATCH_BUDGET`).
    fn patch_out(&mut self, i: usize) -> u64 {
        let last = self.records.len() - 1;
        let mut cost = PATCH_BASE + self.ctx_bucket_len(i) + if i == last { 0 } else { self.ctx_bucket_len(last) };
        // Each reading is hashed whole; only a damaged file has one of more than a few syllables.
        let bytes = |r: &Record| r.reading.iter().map(|s| s.len() as u64 + 1).sum::<u64>();
        let own = bytes(&self.records[i]);
        cost += 8 * (own + if i == last { 0 } else { bytes(&self.records[last]) });
        self.new_count -= (self.records[i].context == NEWWORD) as usize;
        let key = self.records[i].reading.clone();
        let bucket = self.index.get_mut(key.as_slice()).expect("indexed");
        cost += bucket.len() as u64;
        bucket.retain(|&j| j != i);
        if bucket.is_empty() {
            self.index.remove(key.as_slice());
            if let Some(firsts) = reading_firsts(&key) {
                if let Some(rkeys) = self.by_first.get_mut(&firsts) {
                    cost += (16 + own) * rkeys.len() as u64; // readings are compared, not positions
                    rkeys.retain(|rk| rk != &key);
                    if rkeys.is_empty() {
                        self.by_first.remove(&firsts);
                    }
                }
            }
        }
        if i != last {
            let moved = self.index.get_mut(self.records[last].reading.as_slice()).expect("indexed");
            cost += moved.len() as u64;
            *moved.iter_mut().find(|j| **j == last).expect("indexed") = i;
        }
        self.remove_ctx_index(i, last);
        self.records.swap_remove(i);
        cost
    }
    /// How many positions the context bucket of the record at `i` holds.
    fn ctx_bucket_len(&self, i: usize) -> u64 {
        match ctx_bucket(&self.records[i].context) {
            Some(None) => self.sentence_end.len() as u64,
            Some(Some(ch)) => self.by_last_han.get(&ch).map_or(0, Vec::len) as u64,
            None => 0,
        }
    }
    /// docs/spec/learning.md §9.1: removes every record of (reading, word) under every key, including SENTINEL and GLOBAL.
    pub fn forget(&mut self, reading: &[String], word: &str) {
        let drop = self.index.get(reading).map_or(Vec::new(), |ix| {
            ix.iter().copied().filter(|&i| self.records[i].word == word).collect()
        });
        self.remove_at(drop);
    }
    /// docs/spec/learning.md §5.6: drop below PRUNE_FLOOR once decayed to `today`, then trim to CAPACITY (lowest first;
    /// among equal weights the later record goes first). New words are trimmed to NEWWORD_CAP the same way, apart
    /// from the S4 records (docs/spec/learning.md §8.3). Returns how many went by their weight alone.
    pub fn prune(&mut self, today: i64) -> usize {
        let w: Vec<f64> = self.records.iter().map(|r| decayed(r, today)).collect();
        let (live, mut drop): (Vec<usize>, Vec<usize>) = (0..w.len()).partition(|&i| w[i] >= PRUNE_FLOOR);
        let faded = drop.len();
        let (mut new, mut old): (Vec<usize>, Vec<usize>) = live.into_iter().partition(|&i| self.records[i].context == NEWWORD);
        drop.extend_from_slice(over_cap(&mut old, CAPACITY, &w));
        drop.extend_from_slice(over_cap(&mut new, NEWWORD_CAP, &w));
        self.remove_at(drop);
        faded
    }
    pub fn clear(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        self.records.clear();
        self.index.clear();
        self.by_first.clear();
        self.by_last_han.clear();
        self.sentence_end.clear();
        self.new_count = 0;
    }
}

/// The records of `live` past the `cap` heaviest (decayed weights `w`; among equal weights the later record goes
/// first); empty when `live` fits. A partition, not a sort: on a full store a save trims about one record.
fn over_cap<'a>(live: &'a mut [usize], cap: usize, w: &[f64]) -> &'a [usize] {
    if live.len() <= cap {
        return &[];
    }
    live.select_nth_unstable_by(cap, |&a, &b| w[b].total_cmp(&w[a]).then(a.cmp(&b)));
    &live[cap..]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/spec/english-mixed.md §3.1: an apostrophe is part of an English text that has a letter, and of no other.
    #[test]
    fn an_apostrophe_is_english_only_beside_a_letter() {
        for w in ["Where's", "don't", "James'", "rock'n'roll", "123"] {
            assert_eq!(english_of(&format!("{PUNCT_PREFIX}{w}")), Some(w));
        }
        for w in ["'", "''", "1'", "3", "、", "don’t"] {
            assert_eq!(english_of(&format!("{PUNCT_PREFIX}{w}")), None, "{w}");
        }
        assert_eq!(next_key(Some("_punct_Where's")), format!("{SENTINEL}>_punct_en"));
        assert_ne!(next_key(Some("_punct_'")), format!("{SENTINEL}>_punct_en"));
    }

    /// docs/spec/learning.md §4.3, §5.4: a record under an `EN_PREFIX` key is one teach of weight 1 and never a key of the global level: with it and one
    /// ordinary key there is no global record (two ordinary keys make one); no lookup from another context returns it, and pruning keeps it.
    #[test]
    fn an_en_record_is_no_context_of_the_global_level() {
        let reading = vec!["ㄕㄨ".to_string()];
        let mut l = Learner::default();
        let r = l.teach_en("^en:k", &reading, "K書", 100);
        assert!(r.context == "^en:k" && r.weight == 1.0 && l.records().len() == 1);
        assert_eq!(l.en_weight("^en:k", &reading, "K書", 100), 1.0);
        assert_eq!(l.en_weight("^en:k", &reading, "K書", 100 + 28), 0.0, "below ACTIVE after two half-lives");
        l.teach("去唱", &reading, "K書", "", 100);
        assert!(l.records().iter().all(|r| r.context != GLOBAL), "one ordinary key and the en key: not global");
        for key in ["去唱", "唱", "^>$", "^>ㄕㄨ", "k", "^en:ok"] {
            let (_, hits) = l.lookup(key, &reading, 100);
            assert!(key == "去唱" || key == "唱" || hits.is_empty(), "{key}");
        }
        l.teach("要去", &reading, "K書", "", 100);
        assert_eq!(l.records().iter().filter(|r| r.context == GLOBAL).count(), 1, "control: two ordinary keys globalize");
        l.prune(100);
        assert_eq!(l.records().iter().filter(|r| r.context.starts_with(EN_PREFIX)).count(), 1);
        assert_eq!(l.en_weight("^en:k", &reading, "K書", 100), 1.0);
    }

    /// docs/spec/learning.md §7.1: the mid key holds two syllable readings; none when one is missing or is English, a space unit, digits or
    /// punctuation (any `_punct_` reading), `$` or empty. `is_mid_key` accepts exactly what `mid_key` makes, and `single_key_ok` takes it next to the coarse and
    /// the fine key but not the shapes between.
    #[test]
    fn the_mid_key_is_two_syllables_and_nothing_else() {
        let mk = mid_key(Some("ㄐㄧㄢˋ"), Some("ㄧˋ")).unwrap();
        assert_eq!(mk, format!("^>ㄐㄧㄢˋ{FINE_SEP}ㄧˋ"), "the mid key text");
        assert!(is_mid_key(&mk) && !is_fine_key(&mk) && single_key_ok(&mk));
        assert_eq!(mid_key(None, Some("ㄧˋ")), None);
        assert_eq!(mid_key(Some("ㄐㄧㄢˋ"), None), None, "the composition ends after one syllable");
        for bad in ["_punct_rust", "_punct_7", "_punct_ ", "_punct_，", "$", "", "ㄧ\u{7}"] {
            assert_eq!(mid_key(Some(bad), Some("ㄧˋ")), None, "{bad:?} first");
            assert_eq!(mid_key(Some("ㄧˋ"), Some(bad)), None, "{bad:?} second");
        }
        for not in ["^>ㄐㄧㄢˋ", "^>", "^>ㄐㄧㄢˋ\u{1f}", "^>\u{1f}ㄧˋ", "ㄐㄧㄢˋ\u{1f}ㄧˋ", "^>ㄐㄧㄢˋ\u{1f}$", "^>ㄐㄧㄢˋ\u{1f}_punct_en"] {
            assert!(!is_mid_key(not) && (not == "^>ㄐㄧㄢˋ" || !single_key_ok(not)), "{not:?}");
        }
        assert!(single_key_ok("^>ㄐㄧㄢˋ") && !single_key_ok("^>$") && !single_key_ok("^>_punct_en") && !single_key_ok("^>_punct_num") && single_key_ok("他們"));
    }

    /// docs/spec/learning.md §7.1: the fine key holds three syllable readings, or two and `$` when the composition ends (`c` is `None`); none when `a` or `b` is missing, or
    /// any syllable that is there is English, a space unit, digits, punctuation, `$` or empty. `is_fine_key` accepts exactly what `fine_key` makes.
    #[test]
    fn the_fine_key_is_three_syllables_or_two_and_the_end() {
        let (a, b, c) = (Some("ㄐㄧㄢˋ"), Some("ㄧˋ"), Some("ㄏㄨㄟˋ"));
        let fk = fine_key(a, b, c).unwrap();
        assert_eq!(fk, format!("^>ㄐㄧㄢˋ{FINE_SEP}ㄧˋ{FINE_SEP}ㄏㄨㄟˋ"));
        assert!(is_fine_key(&fk) && !is_mid_key(&fk) && single_key_ok(&fk));
        let end = fine_key(a, b, None).unwrap();
        assert_eq!(end, format!("^>ㄐㄧㄢˋ{FINE_SEP}ㄧˋ{FINE_SEP}$"));
        assert!(is_fine_key(&end) && single_key_ok(&end));
        assert_eq!(fine_key(None, b, c), None);
        assert_eq!(fine_key(a, None, c), None, "the composition ends after one syllable");
        assert_eq!(fine_key(a, None, None), None);
        for bad in ["_punct_rust", "_punct_7", "_punct_ ", "_punct_，", "$", "", "ㄧ\u{7}"] {
            assert_eq!(fine_key(Some(bad), b, c), None, "{bad:?} first");
            assert_eq!(fine_key(a, Some(bad), c), None, "{bad:?} second");
            assert_eq!(fine_key(a, b, Some(bad)), None, "{bad:?} third");
        }
        for not in [
            "^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}", "^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}_punct_en", "^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}$\u{1f}ㄍㄜˋ", "^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}ㄍㄜˋ\u{1f}ㄍㄜˋ",
            "^>ㄐㄧㄢˋ\u{1f}$\u{1f}ㄍㄜˋ", "^>\u{1f}ㄧˋ\u{1f}ㄍㄜˋ", "^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}ㄍ\u{7}", "ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}ㄍㄜˋ", "^>$\u{1f}ㄧˋ\u{1f}ㄍㄜˋ",
        ] {
            assert!(!is_fine_key(not) && !single_key_ok(not), "{not:?}");
        }
    }

    /// docs/spec/learning.md §7.1: a sentence-start single character taught is a coarse record and (with the syllables) a mid and a fine one; `teach` on the mid and the fine key keeps
    /// and halves like the coarse key, never globalizes.
    #[test]
    fn teach_takes_the_mid_and_fine_keys_for_a_single_character() {
        let zai = vec!["ㄗㄞˋ".to_string()];
        let (mk, fk) = (mid_key(Some("ㄐㄧㄚ"), Some("ㄧˋ")).unwrap(), fine_key(Some("ㄐㄧㄚ"), Some("ㄧˋ"), None).unwrap());
        let mut l = Learner::default();
        for k in [&mk, &fk] {
            assert_eq!(l.teach(k, &zai, "再", "在", 20_000).len(), 1);
        }
        assert_eq!(l.teach("^>ㄐㄧㄚ", &zai, "再", "在", 20_000).len(), 1);
        assert_eq!(l.records().len(), 3);
        for k in [&mk, &fk] {
            let (lv, hits) = l.lookup(k, &zai, 20_000);
            assert!(lv == Level::Exact && hits == [("再", 1.0)]);
            assert!(l.teach(k, &zai, "在", "再", 20_000).len() == 2, "the displaced 再 is halved under the key");
            assert_eq!(l.lookup(k, &zai, 20_000).1, [("在", 1.0), ("再", 0.5)], "再 at 0.5 is still active");
        }
        l.forget(&zai, "再");
        assert!(l.records().iter().all(|r| r.word != "再"), "forget removes all three keys");
        assert!(l.teach("^>ㄐㄧㄚ\u{1f}", &zai, "再", "在", 20_000).is_empty(), "a malformed mid key is not taught");
        assert!(l.teach("^>ㄐㄧㄚ\u{1f}ㄧˋ\u{1f}", &zai, "再", "在", 20_000).is_empty(), "a malformed fine key is not taught");
    }

    #[test]
    fn context_key_is_the_han_tail() {
        assert_eq!(context_key("管把"), "管把");
        assert_eq!(context_key("我們今天"), "今天");
        assert_eq!(context_key("他"), "他");
        assert_eq!(context_key(""), SENTINEL);
        assert_eq!(context_key("ab\t中"), "中");
        assert_eq!(context_key("x\r國"), "國");
        assert_eq!(context_key("「中」"), SENTINEL);
        assert_eq!(context_key("好😀"), SENTINEL);
        assert_eq!(context_key("吃飯了。"), SENTINEL);
        assert_ne!(SENTINEL, GLOBAL);
    }

    fn rd(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    /// docs/spec/learning.md §8.3: a "#" record answers no S4 lookup level (exact, last character, global) for any context key
    /// decoding can ask with (`context_key` never returns "#").
    #[test]
    fn new_words_never_answer_a_context_lookup() {
        let mut l = Learner::default();
        let r = rd("ㄅㄢˇ ㄎㄨㄥˋ");
        l.learn_new(&r, "版控", 20_000);
        for ctx in ["要進", "進", SENTINEL, GLOBAL, "加入"] {
            assert!(l.lookup(ctx, &r, 20_000).1.is_empty(), "{ctx}");
        }
        assert_eq!(l.new_words(&r, 20_000), vec![("版控", 1.0)]);
    }

    /// docs/spec/learning.md §8.3: S4's globalization counts full contexts; "#" is never one, so one S4 teach next to a new-word
    /// record of the same (reading, word) makes no global record.
    #[test]
    fn globalization_does_not_count_the_new_word_record() {
        let mut l = Learner::default();
        let r = rd("ㄅㄢˇ ㄎㄨㄥˋ");
        l.learn_new(&r, "版控", 20_000);
        l.teach("要進", &r, "版控", "板控", 20_000);
        assert!(!l.records().iter().any(|x| x.context == GLOBAL), "a global record from one context");
        l.teach("加入", &r, "版控", "板控", 20_000);
        assert!(l.records().iter().any(|x| x.context == GLOBAL), "two real contexts still globalize");
    }

    /// docs/spec/learning.md §8.4 threshold, docs/spec/learning.md §8.5 once a day and halving.
    #[test]
    fn new_word_weights() {
        let mut l = Learner::default();
        let r = rd("ㄅㄢˇ ㄎㄨㄥˋ");
        assert!(l.use_new(&r, "版控", 20_000).is_none(), "a use never creates a record");
        l.learn_new(&r, "版控", 20_000);
        assert_eq!(l.new_word_day(&r, "版控"), Some(20_000));
        let u = l.use_new(&r, "版控", 20_014).unwrap();
        assert_eq!((u.weight, u.day), (1.5, 20_014), "decayed 14 days, plus one");
        let h = l.halve_new(&r, "版控", 20_014).unwrap();
        assert_eq!(h.weight, 0.75);
        l.halve_new(&r, "版控", 20_014);
        assert!(l.new_words(&r, 20_014).is_empty(), "under ACTIVE: not enumerated");
        assert_eq!(l.new_words_all(&r, 20_014), vec!["版控"], "still listed for the window");
        assert!(l.new_word_weight(&r, "版控", 20_014).is_some());
        assert_eq!(newword_score(0.0), NEWWORD_S_MIN);
        assert!(newword_score(1e9) < NEWWORD_S_MAX && newword_score(1.0) == (NEWWORD_S_MIN + NEWWORD_S_MAX) / 2.0);
        l.forget(&r, "版控");
        assert!(!l.has_new_words());
    }

    /// docs/spec/learning.md §8.3: learning a new word past NEWWORD_CAP drops the lowest new word from memory at
    /// once (appends between full rewrites never call `prune`); S4 records are not counted or touched.
    #[test]
    fn learning_past_the_cap_trims_new_words_in_memory() {
        let mut recs: Vec<Record> = (0..NEWWORD_CAP)
            .map(|i| Record { context: NEWWORD.into(), reading: rd("ㄅㄢˇ ㄎㄨㄥˋ"), word: format!("版{}", char::from_u32(0x4e00 + i as u32).unwrap()), weight: 2.0, day: 20_000 })
            .collect();
        recs[7].weight = 0.6;
        let low = recs[7].word.clone();
        recs.push(Record { context: "要進".into(), reading: rd("ㄅㄢˇ"), word: "版".into(), weight: 0.2, day: 20_000 });
        let mut l = Learner::from_records(recs);
        l.learn_new(&rd("ㄆㄞˋ ㄍㄨㄥ"), "派工", 20_000);
        let new: Vec<&Record> = l.records().iter().filter(|r| r.context == NEWWORD).collect();
        assert_eq!(new.len(), NEWWORD_CAP);
        assert!(!new.iter().any(|r| r.word == low), "the lowest new word went");
        assert!(new.iter().any(|r| r.word == "派工"));
        assert_eq!(l.records().len(), NEWWORD_CAP + 1, "the S4 record stays");
        assert!(l.has_new_words());
        assert_eq!(l.new_words(&rd("ㄆㄞˋ ㄍㄨㄥ"), 20_000), vec![("派工", 1.0)], "index rebuilt");
    }

    /// The Windows `local_day` conversion, checked on every platform: epoch, leap day, a century non-leap year, the 2000 leap year.
    #[test]
    fn days_from_civil_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(days_from_civil(2000, 2, 29), 11_016);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2100, 3, 1) - days_from_civil(2100, 2, 28), 1);
        assert_eq!(days_from_civil(2026, 11, 6), 20_763);
        assert_eq!(days_from_civil(9999, 12, 31), 2_932_896);
    }

    #[test]
    fn matching_readings_tracks_add_forget_and_clear() {
        use crate::pattern::Unit;
        let mut l = Learner::default();
        let r1 = rd("ㄕˋ ㄧㄢˊ");
        let r2 = rd("ㄕˊ ㄧㄢˋ");
        l.teach("^>$", &r1, "誓言", "", 20_000);
        l.teach("^>$", &r2, "實驗", "", 20_000);
        let keys = vec![vec!['ㄕ', 'ㄧ']];
        let units = [Unit::Full("ㄕ".into()), Unit::Full("ㄧㄢ".into())];
        let got = l.matching_readings(&keys, &units);
        assert_eq!(got.len(), 2);
        // AnyOf typo penalty is summed per matching syllable.
        let typo = [Unit::AnyOf(vec![("ㄙ".into(), 0.0), ("ㄕ".into(), 2.75)]), Unit::Full("ㄧㄢ".into())];
        let got_typo = l.matching_readings(&keys, &typo);
        assert!(got_typo.iter().all(|(_, p)| (*p - 2.75).abs() < 1e-9));
        // Forgetting one reading leaves the other; forgetting both empties by_first.
        l.forget(&r1, "誓言");
        assert_eq!(l.matching_readings(&keys, &units).len(), 1);
        l.forget(&r2, "實驗");
        assert!(l.matching_readings(&keys, &units).is_empty());
        assert!(l.by_first.is_empty());
        l.teach("^>$", &r1, "誓言", "", 20_000);
        l.clear();
        assert!(l.by_first.is_empty());
    }

    #[test]
    fn reading_index_preserves_syllable_boundaries() {
        use crate::pattern::Unit;
        // A single-syllable field containing a literal space must never collide with a two-syllable reading.
        let single_with_space = Record {
            context: "^>$".into(),
            reading: vec!["ㄋㄧˇ ㄏㄠˇ".into()],
            word: "甲乙".into(),
            weight: 2.0,
            day: 20_000,
        };
        let two_syl = Record {
            context: "^>$".into(),
            reading: vec!["ㄋㄧˇ".into(), "ㄏㄠˇ".into()],
            word: "你好".into(),
            weight: 2.0,
            day: 20_000,
        };
        for records in [vec![single_with_space.clone(), two_syl.clone()], vec![two_syl, single_with_space]] {
            let l = Learner::from_records(records);
            let got = l.matching_readings(&[vec!['ㄋ', 'ㄏ']], &[Unit::Full("ㄋㄧ".into()), Unit::Full("ㄏㄠ".into())]);
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].0, vec!["ㄋㄧˇ", "ㄏㄠˇ"]);
            assert_eq!(l.words_of(&["ㄋㄧˇ".into(), "ㄏㄠˇ".into()]), vec!["你好"]);
            assert_eq!(l.words_of(&["ㄋㄧˇ ㄏㄠˇ".into()]), vec!["甲乙"]);
        }
    }

    #[test]
    fn gen_increments_on_halve_new_and_ignores_miss() {
        let mut l = Learner::default();
        let r = vec!["ㄋㄧˇ".to_string(), "ㄏㄠˋ".to_string()];
        let g0 = l.gen();
        assert!(l.halve_new(&r, "你號", 20_000).is_none());
        assert_eq!(l.gen(), g0);
        l.learn_new(&r, "你號", 20_000);
        let g1 = l.gen();
        assert_ne!(g1, g0);
        assert!(l.halve_new(&r, "你號", 20_000).is_some());
        let g2 = l.gen();
        assert_ne!(g2, g1);
    }

    #[test]
    fn context_records_stays_consistent_across_teach_forget_prune_and_clear() {
        let mut l = Learner::default();
        l.teach("^>$", &rd("ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ"), "今天天氣", "", 100);
        l.teach("^>ㄏㄠˇ", &rd("ㄋㄧˇ"), "你", "擬", 100);
        l.teach("我是", &rd("ㄏㄞˊ"), "還", "好", 100);
        l.teach("一個", &rd("ㄏㄠˇ"), "好", "號", 100);
        l.teach("那個", &rd("ㄐㄧㄣ ㄊㄧㄢ"), "今天", "", 100);
        l.learn_new(&rd("ㄅㄢˇ ㄎㄨㄥ"), "板空", 100);
        // Trailing fresher records sit at the end so forgetting/pruning earlier entries exercises `i != last` swap-repointing.
        l.teach("這個", &rd("ㄏㄠˇ ㄔ"), "好吃", "", 190);
        l.teach("^>$", &rd("ㄇㄧㄥˊ ㄊㄧㄢ"), "明天", "", 190);

        let check = |ln: &Learner| {
            for ctx in ["^>$", "我是", "一個", "那個", "這個", "沒有"] {
                let mut got: Vec<(&str, &str)> = ln.context_records(ctx).map(|r| (r.context.as_str(), r.word.as_str())).collect();
                got.sort_unstable();
                let mut want: Vec<(&str, &str)> = match ctx_bucket(ctx) {
                    Some(None) => ln.records().iter().filter(|r| r.context == "^>$").map(|r| (r.context.as_str(), r.word.as_str())).collect(),
                    Some(Some(ch)) => ln
                        .records()
                        .iter()
                        .filter(|r| ctx_bucket(&r.context) == Some(Some(ch)))
                        .map(|r| (r.context.as_str(), r.word.as_str()))
                        .collect(),
                    None => Vec::new(),
                };
                want.sort_unstable();
                assert_eq!(got, want, "ctx={ctx}");
            }
        };

        check(&l);
        let before_forget = l.records().len();
        l.forget(&rd("ㄏㄞˊ"), "還");
        assert_eq!(l.records().len(), before_forget - 1);
        check(&l);
        let before_prune = l.records().len();
        l.prune(200);
        assert!(l.records().len() > 0 && l.records().len() < before_prune);
        check(&l);
        l.clear();
        check(&l);
        assert_eq!(l.context_records("^>$").count(), 0);
        assert_eq!(l.context_records("那個").count(), 0);
    }

    /// The learner's index as one comparable value: every bucket of the four maps, its positions in order.
    type Buckets = (Vec<(Vec<String>, Vec<usize>)>, Vec<(Vec<char>, Vec<Vec<String>>)>, Vec<(char, Vec<usize>)>, Vec<usize>, usize);
    fn buckets(l: &Learner) -> Buckets {
        fn sorted<T: Ord + Clone>(v: &[T]) -> Vec<T> {
            let mut v = v.to_vec();
            v.sort();
            v
        }
        let mut by_reading: Vec<_> = l.index.iter().map(|(k, v)| (k.clone(), sorted(v))).collect();
        let mut by_first: Vec<_> = l.by_first.iter().map(|(k, v)| (k.clone(), sorted(v))).collect();
        let mut by_han: Vec<_> = l.by_last_han.iter().map(|(k, v)| (*k, sorted(v))).collect();
        by_reading.sort();
        by_first.sort();
        by_han.sort();
        (by_reading, by_first, by_han, sorted(&l.sentence_end), l.new_count)
    }

    /// `n` records over a few contexts and readings, so the buckets are shared; the word makes each one distinct.
    fn mixed_records(n: usize, seed: u64) -> Vec<Record> {
        let mut x = seed | 1;
        let mut next = move |m: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % m as u64) as usize
        };
        let readings = ["ㄐㄧㄣ ㄊㄧㄢ", "ㄇㄧㄥˊ ㄊㄧㄢ", "ㄏㄠˇ ㄔ", "ㄏㄠˇ ㄏㄜ", "ㄅㄢˇ ㄎㄨㄥ"];
        let contexts = ["^>$", "那個", "一個", "我是", GLOBAL, NEWWORD, "^>ㄏㄠˇ", "^en:k"];
        (0..n)
            .map(|i| Record {
                context: contexts[next(contexts.len())].into(),
                reading: rd(readings[next(readings.len())]),
                word: format!("詞{i}"),
                weight: 1.0,
                day: next(300) as i64,
            })
            .collect()
    }

    /// docs/spec/learning.md §5.6: whether the index is patched to the end or rebuilt on the way, the records left, their order and the index are
    /// those of taking the records out one by one.
    #[test]
    fn removing_many_records_leaves_what_removing_them_one_by_one_leaves() {
        let mut rebuilt = 0;
        for (seed, n, gone) in [(1, 3_000, 1), (2, 3_000, 200), (3, 3_000, 1_000), (4, 3_000, 1_400), (5, 600, 599), (6, 600, 600)] {
            let records = mixed_records(n, seed);
            // Positions spread over the store, the last one included.
            let drop: Vec<usize> = (0..n).rev().step_by(n / gone).take(gone).collect();
            assert_eq!(drop.len(), gone, "premise");
            let mut one_by_one = Learner::from_records(records.clone());
            let cost: u64 = drop.iter().map(|&i| one_by_one.patch_out(i)).sum();
            rebuilt += usize::from(cost > PATCH_BUDGET * n as u64);
            let mut l = Learner::from_records(records);
            let gen = l.gen();
            l.remove_at(drop.into_iter().rev().collect());
            assert_ne!(l.gen(), gen, "{gone} of {n}: caches must notice");
            assert!(l.records() == one_by_one.records(), "{gone} of {n}: the same records in the same order");
            assert!(buckets(&l) == buckets(&one_by_one), "{gone} of {n}: the same index");
            assert!(buckets(&l) == buckets(&Learner::from_records(l.records().to_vec())), "{gone} of {n}: the index fits the records");
        }
        assert!((1..6).contains(&rebuilt), "premise: some go past the budget and some do not ({rebuilt})");
    }

    /// What decides between the two: the hundreds of records a full store loses in a day are patched out, as a rebuild would cost the first
    /// Enter of the day many times as much; records in small buckets are not, when each moves one of a large bucket into its place.
    #[test]
    fn a_day_of_a_large_store_is_patched_and_records_that_move_a_large_bucket_are_not() {
        let own_key = |i: usize| Record { context: GLOBAL.into(), reading: [i / 1_369, i / 37 % 37, i % 37].iter().map(|&k| char::from_u32(0x3105 + k as u32).unwrap().to_string()).collect(), word: format!("詞{i}"), weight: 1.0, day: 0 };
        let mut l = Learner::from_records((0..CAPACITY).map(|i| Record { context: char::from_u32(0x4e00 + (i % 2_000) as u32).unwrap().into(), ..own_key(i % 30_000) }).collect());
        assert!(!l.remove_at((0..850).map(|i| i * 50).collect()));
        let shared = |i: usize| Record { context: "^>$".into(), reading: rd("ㄐㄧㄣ ㄊㄧㄢ"), ..own_key(i) };
        let mut l = Learner::from_records((0..20_000).map(|i| if i < 5_000 { own_key(i) } else { shared(i) }).collect());
        assert!(l.remove_at((0..5_000).collect()));
    }

    /// The cost of a prune does not grow with records gone times records in one bucket: a store away for months loses
    /// most of its records at once, and all of these share the sentence start.
    #[test]
    fn pruning_a_large_store_that_shares_one_key_is_quick() {
        // One live record of a very long reading, as in a damaged file, sits last and is moved at every removal.
        let mut long: Vec<Record> = mixed_records(40_000, 7).into_iter().map(|r| Record { day: 0, ..r }).collect();
        long.push(Record { context: GLOBAL.into(), reading: vec!["ㄐ".into(); 40_000], word: "長字".into(), weight: 1.0, day: 200 });
        let mut l = Learner::from_records(long);
        let t = std::time::Instant::now();
        l.prune(200);
        assert!(l.records().len() == 1 && t.elapsed().as_secs_f64() < 0.5, "a long reading: {:?}", t.elapsed());
        for (n, day, left) in [(100_000, 0, 0), (100_000, 200, CAPACITY)] {
            let records: Vec<Record> = (0..n)
                .map(|i| Record { context: "^>$".into(), reading: rd("ㄐㄧㄣ ㄊㄧㄢ"), word: format!("詞{i}"), weight: 1.0, day })
                .collect();
            let mut l = Learner::from_records(records);
            let t = std::time::Instant::now();
            l.prune(200);
            let took = t.elapsed();
            assert_eq!(l.records().len(), left);
            assert!(took.as_secs_f64() < 0.5, "{n} records, {left} left: {took:?}");
        }
    }
}
