//! The engine's side of the words the user added by hand (`crate::user_store` has the file): who may add one, and what goes along when one
//! is removed. These functions have no output, so none of them recomputes what is on the screen: the next key would otherwise send
//! something the user was never shown. ⌘⌫ comes in through `forget_entry` and shows its result itself.

use super::*;
use crate::user_store::{Added, Refused, Why};
use crate::user_words::{as_stored, check, parse_import_bytes, same_sound, ImportSummary, User, UserWords, WORD_MIN};

/// One word of the list. R2: text of the user, no `Debug`.
pub struct UserWordItem {
    /// Its syllables separated by one space, as `user_word_remove` takes it.
    pub reading: String,
    pub word: String,
    /// Its removal failed part way. It is not used any more, and removing it again finishes the job.
    pub unfinished: bool,
}

/// A part of the list, and what holds for all of it.
pub struct UserWordsPage {
    /// Whether `user_words_open` was called.
    pub open: bool,
    /// Why no word can be added; `total` is not 0 then when the file went wrong after it was read.
    pub why: Option<Why>,
    /// Changes with every change of the list, 0 when it is not open.
    pub version: u64,
    pub total: usize,
    /// Lines of the file that are kept and not used.
    pub unreadable: usize,
    pub has_corrupt: bool,
    /// The word added last comes first.
    pub items: Vec<UserWordItem>,
}

/// A word that was forgotten: must not be copied out of the learning file as long as that is not written whole, and not be learned again from
/// the composition it was removed in.
#[derive(Clone)]
pub(super) struct Forgotten {
    pub reading: Vec<String>,
    pub word: String,
    pub reach: Reach,
    /// With `Inside`: the longer words of the list that it was not to take along when it was removed. The file can be written much later, when they are
    /// no longer in the list for another reason (a clear, which forgets nothing).
    pub spared: Vec<(Vec<String>, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reach {
    /// The one record that is highlighted.
    Record,
    /// The word also in the spelling that only looks the same (`as_stored`): the list has one entry for both.
    Word,
    /// `Word`, and as a part of a longer word that is not `Known` by itself.
    Inside,
}

/// The words that stand by themselves, so that they stay when one inside them goes: those of the lexicon (`台積電` stays when `台積` goes) and
/// those that are still in the user's list and not on their way out, also while the switch hides them (`read_user`). As they are now; those that
/// were in the list at a removal are kept with it (`Forgotten::spared`).
pub(super) struct Known<'a> {
    pub lex: &'a Lexicon,
    /// Whether the colloquial rows of the lexicon count.
    pub colloq: bool,
    pub user: Option<&'a UserWords>,
}

impl<'a> Known<'a> {
    pub fn of(lex: &'a Lexicon, colloq: bool, user: &'a Option<UserStore>) -> Known<'a> {
        Known { lex, colloq, user: user.as_ref().map(UserStore::words) }
    }

    /// The list has one entry for a word and its spelling that only looks the same; the lexicon has the two characters for themselves.
    fn has(&self, reading: &[String], word: &str) -> bool {
        self.lex.has_with(reading, word, self.colloq) || self.user.is_some_and(|w| w.is_used(reading, &as_stored(word)))
    }
}

impl Forgotten {
    /// Whether (reading, word) goes with it.
    pub fn covers(&self, reading: &[String], word: &str, known: &Known) -> bool {
        if self.reach == Reach::Record {
            return reading == self.reading && word == self.word;
        }
        self.is_in(reading, word) && (word.chars().count() == self.reading.len() || (self.reach == Reach::Inside && !known.has(reading, word) && !self.spares(reading, word)))
    }

    fn spares(&self, reading: &[String], word: &str) -> bool {
        !self.spared.is_empty() && self.spared.iter().any(|(r, w)| r == reading && *w == as_stored(word))
    }

    fn is_in(&self, reading: &[String], word: &str) -> bool {
        // The word of a mixed record starts with English, which has no syllable.
        let Some(skip) = word.chars().count().checked_sub(reading.len()) else { return false };
        // The text on the screen, and so a record, can have the character that only looks the same.
        let chars: Vec<char> = as_stored(word).chars().skip(skip).collect();
        let mut parts = reading.windows(self.reading.len()).zip(chars.windows(self.reading.len()));
        parts.any(|(r, w)| r == self.reading && w.iter().copied().eq(self.word.chars()))
    }
}

/// The words of the user that are read now; `None` without one, so that everything is as if there were no such thing. From the fields, for
/// where the engine is changed meanwhile.
pub(super) fn user_words_of(user: &Option<UserStore>, read: bool, score: f64) -> Option<User<'_>> {
    user.as_ref().map(UserStore::words).filter(|w| read && !w.is_empty()).map(|words| User { words, score })
}

/// A word on a path and where it stands: its first syllable, the word, and its reading where the keys leave that open (Double Pinyin; else none).
pub(super) type Placed<'a> = (usize, &'a str, &'a [String]);

fn placed<'a>(words: impl Iterator<Item = (&'a str, usize, &'a [String])>) -> Vec<Placed<'a>> {
    let mut next = 0;
    words
        .map(|(word, syllables, reading)| {
            let from = next;
            next += syllables;
            (from, word, reading)
        })
        .collect()
}

pub(super) fn placed_of<'a>(path: &'a [DecodedWord]) -> Vec<Placed<'a>> {
    placed(path.iter().map(|w| (w.0.as_str(), w.3, &[][..])))
}

pub(super) fn placed_of_toneless<'a>(path: &'a [crate::lm::DecodedTonelessWord<'_>]) -> Vec<Placed<'a>> {
    placed(path.iter().map(|(w, reading)| (w.0.as_str(), w.3, &reading[..])))
}

pub(super) fn placed_of_pattern<'a>(path: &'a [PatternWord]) -> Vec<Placed<'a>> {
    placed(path.iter().map(|pw| (pw.word.as_str(), pw.syllables, pw.reading.as_slice())))
}

/// docs/spec/semantic-rerank.md §3.1: whether a path has every one of `own`, the words of the user on the first path, at the same place. The
/// correction chooses only among such paths, so it changes what stands beside a word of the user and never the word.
pub(super) fn keeps<'a>(own: &[Placed<'a>], path: impl FnOnce() -> Vec<Placed<'a>>) -> bool {
    own.is_empty() || {
        let path = path();
        own.iter().all(|w| path.contains(w))
    }
}

/// What stood where a word was picked in Double Pinyin. R2: text of the user, no `Debug`.
pub(super) struct Displaced {
    /// Empty when nothing is weakened.
    pub word: String,
    /// Its reading, when that matters: the pick or the word it takes the place of is the user's.
    pub reading: Option<Vec<String>>,
}

/// What one composition teaches. The learner is changed here and nowhere else when a composition ends (`learn_commit`, `learn_flypy_commit`,
/// `pinyin_learn_commit`), so that what waits to be learned, in whatever form, cannot bring back a word that was removed meanwhile.
pub(super) struct Lessons<'a> {
    learner: &'a mut Learner,
    barred: &'a [Forgotten],
    known: Known<'a>,
    today: i64,
    /// The records that changed.
    pub touched: Vec<Record>,
}

impl<'a> Lessons<'a> {
    pub fn new(learner: &'a mut Learner, barred: &'a [Forgotten], known: Known<'a>, today: i64) -> Lessons<'a> {
        Lessons { learner, barred, known, today, touched: Vec::new() }
    }

    pub fn bars(&self, reading: &[String], word: &str) -> bool {
        self.barred.iter().any(|f| f.covers(reading, word, &self.known))
    }

    /// Whether it was learned.
    pub fn teach(&mut self, context: &str, reading: &[String], word: &str, displaced: &str) -> bool {
        let ok = !self.bars(reading, word);
        if ok {
            self.touched.extend(self.learner.teach(context, reading, word, displaced, self.today));
        }
        ok
    }

    /// docs/spec/learning.md §5.5: without tones the word that is replaced can have another reading, and so a record of its own.
    pub fn teach_over(&mut self, context: &str, reading: &[String], word: &str, displaced: &Displaced) {
        if self.teach(context, reading, word, &displaced.word) {
            if let Some(own) = displaced.reading.as_ref().filter(|r| *r != reading) {
                self.halve(context, own, &displaced.word);
            }
        }
    }

    pub fn teach_en(&mut self, key: &str, reading: &[String], word: &str) {
        if !self.bars(reading, word) {
            self.touched.push(self.learner.teach_en(key, reading, word, self.today));
        }
    }

    pub fn learn_new(&mut self, reading: &[String], word: &str) {
        if !self.bars(reading, word) {
            self.touched.push(self.learner.learn_new(reading, word, self.today));
        }
    }

    pub fn use_new(&mut self, reading: &[String], word: &str) {
        if !self.bars(reading, word) {
            self.touched.extend(self.learner.use_new(reading, word, self.today));
        }
    }

    // These only weaken a record that is there.
    pub fn halve(&mut self, context: &str, reading: &[String], word: &str) {
        self.touched.extend(self.learner.halve(context, reading, word, self.today));
    }

    pub fn halve_new(&mut self, reading: &[String], word: &str) {
        self.touched.extend(self.learner.halve_new(reading, word, self.today));
    }
}

impl Engine {
    /// The one way in for everything that reads the words. The switch that hides what was learned (`set_learning_read`) hides them too.
    pub(super) fn read_user(&self) -> Option<User<'_>> {
        user_words_of(&self.user, self.learning_read, self.user_score)
    }

    pub(super) fn known(&self) -> Known<'_> {
        Known::of(&self.lex, self.colloq_on(), &self.user)
    }

    /// Whether the user added the word, and it is read now.
    pub(super) fn is_user_word(&self, reading: &[String], word: &str) -> bool {
        self.read_user().is_some_and(|u| u.words.is_used(reading, word))
    }

    /// docs/spec/prediction.md §5: the words of the user over the typed syllables go into a prediction row that a window opens with. The row
    /// itself never lists them, and its items stand before everything else in the window, so they could be pages away. What was learned stays in
    /// front; behind that a word goes before the first item that starts no earlier than it. The word added last comes first.
    pub(super) fn user_words_into_row(&self, rows: &mut Vec<Pred>, longest: usize) {
        let Some(user) = self.read_user().filter(|_| !rows.is_empty()) else { return };
        for l in (WORD_MIN..=user.words.max_len().min(longest).min(self.cursor)).rev() {
            let start = self.cursor - l;
            let key = &self.syls[start..self.cursor];
            let own: Vec<&str> = user.words.words(key).filter(|w| !rows.iter().any(|p| p.weight > 0.0 && p.word == *w)).collect();
            // The same text as a word that starts later would put more behind what was typed.
            rows.retain(|p| p.reading.len() != l || !own.contains(&p.word.as_str()));
            let at = rows.iter().position(|p| p.weight <= 0.0 && p.start >= start).unwrap_or(rows.len());
            // Picked, it is a candidate like the lexicon's (`choose`), which does not read the key.
            let item = |w: &str| Pred { word: w.to_string(), reading: key.to_vec(), start, key: String::new(), weight: 0.0, from_next: false };
            rows.splice(at..at, own.into_iter().map(item));
        }
    }

    /// `UserWords::concerns`, for the words that are read now.
    fn concerns_user_word(&self, reading: &[String], word: &str) -> bool {
        self.read_user().is_some_and(|u| u.words.concerns(reading, word, &self.lex, self.colloq_on()))
    }

    /// What a pick of (reading, word) in Double Pinyin takes the place of: `shown`, the start of the decoded text.
    pub(super) fn flypy_displaced(&self, shown: String, reading: &[String], word: &str) -> Displaced {
        let mut own = Vec::new();
        for d in &self.flypy.decoded {
            if own.len() >= reading.len() || d.reading.len() != d.span_len {
                break;
            }
            own.extend_from_slice(&d.reading);
        }
        own.truncate(reading.len());
        let counts = own.len() == reading.len() && (self.concerns_user_word(reading, word) || self.concerns_user_word(&own, &shown));
        Displaced { word: shown, reading: counts.then_some(own) }
    }

    /// The same for the completion at `index` of the window. It takes the place of the first one that sounds like it, as when it is typed in full;
    /// between words that are not the user's of none (docs/spec/learning.md §4.1).
    pub(super) fn flypy_displaced_completion(&self, index: usize, reading: &[String], word: &str) -> Displaced {
        let first = self.flypy.cand_meta[..index].iter().position(|m| m.is_completion && same_sound(&m.reading, reading));
        let first = first.and_then(|i| Some((&self.flypy.cand_meta[i].reading, &self.cands.as_ref()?.list.get(i)?.0)));
        match first.filter(|(r, w)| self.concerns_user_word(reading, word) || self.concerns_user_word(r, w)) {
            Some((r, w)) => Displaced { word: w.clone(), reading: Some(r.clone()) },
            None => Displaced { word: String::new(), reading: None },
        }
    }

    /// Whether the engine leaves it alone instead of learning a new word or counting a use of one: the list has it, read or not, in this spelling or in
    /// the one that looks the same. That record would outlive a clear of the list.
    pub(super) fn not_new(&self, reading: &[String], word: &str) -> bool {
        self.user.as_ref().is_some_and(|u| u.words().has(reading, &as_stored(word)))
    }

    /// What a word of the user scores as (`User::score_of`).
    pub(super) fn user_lp(&self, reading: &[String], word: &str, today: i64) -> Option<f64> {
        self.read_user().filter(|u| u.words.is_used(reading, word)).map(|u| u.score_of(&self.learner, reading, word, today))
    }

    /// Those of `path` that are words of the user. `typed`: the syllables of the path, for one that has no readings.
    pub(super) fn own_words<'a>(&self, mut path: Vec<Placed<'a>>, typed: &[String]) -> Vec<Placed<'a>> {
        path.retain(|&(from, word, reading)| {
            let typed = typed.get(from..from + word.chars().count());
            Some(reading).filter(|r| !r.is_empty()).or(typed).is_some_and(|r| self.is_user_word(r, word))
        });
        path
    }

    /// What a word scores where nothing was taught: `row`, its score in the lexicon, or as a word of the user when that is more.
    pub(super) fn untaught_lp(&self, reading: &[String], word: &str, row: Option<f64>, today: i64) -> Option<f64> {
        self.user_lp(reading, word, today).into_iter().chain(row).reduce(f64::max)
    }

    /// Evaluation hook: another `user_words::SCORE`.
    #[doc(hidden)]
    pub fn set_user_score(&mut self, score: f64) {
        self.user_score = score;
        self.user_words_change();
    }

    /// Opens the file in `dir`, the directory of the learning file. The two do not depend on each other: whatever is wrong with one, the
    /// other works. `None`: words can be added.
    pub fn user_words_open(&mut self, dir: &Path) -> Option<Why> {
        self.user_words_change();
        self.user.insert(UserStore::open(dir)).unavailable()
    }

    /// Adds `word` read as `reading`, its syllables separated by one space. They must be syllables of the lexicon: it cannot be asked what was meant.
    pub fn user_word_add(&mut self, reading: &str, word: &str) -> Result<Added, Refused> {
        self.add_user_word(reading, word, false)
    }

    /// Previews (`dry_run = true`, zero disk I/O against in-memory `UserWords`) or atomically applies
    /// (`dry_run = false`, via `UserStore::change`) a CSV/TSV batch import of `userwords.tsv` rows.
    /// Fail-closed privacy gate (docs/spec/privacy.md §6.2): returns `Refused::Gate` when
    /// `(!self.composition_empty() && (!self.learning || self.paused)) || !self.learning_read`.
    pub fn user_words_import(&mut self, bytes: &[u8], format: u32, col_order: u32, dry_run: bool) -> Result<ImportSummary, Refused> {
        if (!self.composition_empty() && (!self.learning || self.paused)) || !self.learning_read {
            return Err(Refused::Gate);
        }
        if dry_run {
            let store = self.user.as_ref().ok_or(Refused::Unavailable)?;
            if store.unavailable().is_some() {
                return Err(Refused::Unavailable);
            }
            let lex = &self.lex;
            let mut parsed = parse_import_bytes(bytes, format, col_order, store.words(), |s| lex.has_syllable(s)).map_err(|()| Refused::Invalid)?;
            let summary = ImportSummary {
                valid_new: parsed.summary.valid_new,
                duplicate: parsed.summary.duplicate,
                invalid: parsed.summary.invalid,
                over_cap: parsed.summary.over_cap,
                applied: false,
                errors: std::mem::take(&mut parsed.summary.errors),
            };
            return Ok(summary);
        }
        if self.user.is_none() {
            return Err(Refused::Unavailable);
        }
        self.user_words_change();
        let lex = &self.lex;
        let (summary, mut reactivated) = self
            .user
            .as_mut()
            .ok_or(Refused::Unavailable)?
            .import_words(bytes, format, col_order, |s| lex.has_syllable(s))?;
        for (r, w) in &reactivated {
            self.barred.retain(|f| !(f.reading == *r && f.word == *w));
        }
        crate::user_words::wipe_entry_vec(&mut reactivated);
        Ok(summary)
    }

    /// `typed`: the reading is what the engine took from the keys, so also with a syllable that only a tolerance reads and the lexicon does not have
    /// (docs/spec/user-words.md §2.2).
    pub(super) fn add_user_word(&mut self, reading: &str, word: &str, typed: bool) -> Result<Added, Refused> {
        // First, and with one answer: whether a word is there, is allowed or fits must not be found out where nothing may be learned.
        // `paused` is only cleared by the next key, so on an empty composition it can be left from the one before.
        if !self.learning || (self.paused && !self.composition_empty()) {
            return Err(Refused::Gate);
        }
        self.user_words_change();
        let lex = &self.lex;
        let added = self.user.as_mut().ok_or(Refused::Unavailable)?.add(reading, word, |s| typed || lex.has_syllable(s))?;
        let (reading, word) = check(reading, word, |_| true).ok_or(Refused::Invalid)?;
        self.barred.retain(|f| !(f.reading == reading && f.word == word));
        Ok(added)
    }

    /// Removes the word, and everything that was learned about it. Also when learning is off, and when the word is not there any more:
    /// something may still be learned about it. Without a learning file there is none to look after.
    pub fn user_word_remove(&mut self, reading: &str, word: &str) -> Result<(), Refused> {
        self.user_words_change();
        self.remove_user_word(reading, word)
    }

    /// The line goes last: until then it is what the user can try again from, also after a restart. A file that cannot be written is found
    /// out first, before anything is forgotten.
    fn remove_user_word(&mut self, reading: &str, word: &str) -> Result<(), Refused> {
        let (reading, word) = self.user.as_mut().ok_or(Refused::Unavailable)?.suspend(reading, word)?;
        let mut what = self.trace_of(reading.clone(), word.clone());
        if let (Reach::Inside, Some(user)) = (what.reach, &self.user) {
            let words = user.words();
            let longer = words.iter().filter(|(r, w)| r.len() > reading.len() && words.is_used(r, w) && what.is_in(r, w));
            what.spared = longer.map(|(r, w)| (r.to_vec(), w.to_string())).collect();
        }
        if !self.composition_empty() {
            self.barred.push(what.clone());
        }
        // Longer words too: a completion that was chosen is learned as one word with the characters before it.
        let known = self.known();
        let goes = |r: &&Record| what.covers(&r.reading, &r.word, &known);
        let gone: Vec<Record> = self.learner.records().iter().filter(goes).cloned().collect();
        if self.store.is_some() {
            self.must_rewrite = true;
            self.forgotten.push(what);
        }
        for r in &gone {
            self.learner.forget(&r.reading, &r.word);
        }
        if !self.forget_learned(&reading, &word) {
            return Err(Refused::Failed);
        }
        // From here on it is a removal that got half way, whatever stops it: `Unavailable` is the answer for when nothing was touched.
        self.user.as_mut().ok_or(Refused::Failed)?.remove(&reading, &word).map(|_| ()).map_err(|_| Refused::Failed)
    }

    /// ⌘⌫ on a word of the candidate window or the prediction row. It leaves the list only where the list is read. While that is hidden
    /// (`set_learning_read`) the item is one of the lexicon, and nothing on the screen says that the user added the same word.
    pub(super) fn forget_entry(&mut self, reading: &[String], word: &str) {
        let user_word = self.read_user().is_some_and(|u| u.words.has(reading, word));
        // With a file that cannot be written nothing was touched: the word stays, but what was learned is forgotten as ever.
        if !user_word || self.remove_user_word(&reading.join(" "), word) == Err(Refused::Unavailable) {
            self.drop_learns_of(reading, word);
            self.forget_learned(reading, word);
        }
    }

    /// Where a word may have left something: a word of the lexicon is also a part of others that have nothing to do with the user's.
    fn trace_of(&self, reading: Vec<String>, word: String) -> Forgotten {
        let reach = if self.in_lexicon(&reading, &word) { Reach::Word } else { Reach::Inside };
        Forgotten { reading, word, reach, spared: Vec::new() }
    }

    /// Removes for good what cannot be read (`UserStore::discard`); `version` is that of the page the user saw.
    pub fn user_words_discard(&mut self, version: u64, kept: bool, corrupt: bool) -> Result<(), Refused> {
        self.user_words_change();
        self.user.as_mut().ok_or(Refused::Unavailable)?.discard(version, kept, corrupt)
    }

    /// Deletes all words and the file. What was learned stays: it has a clear of its own.
    pub fn user_words_clear(&mut self) -> Result<(), Refused> {
        self.user_words_change();
        let user = self.user.as_ref().ok_or(Refused::Unavailable)?;
        let mut gone = Vec::new();
        if !self.composition_empty() {
            gone.extend(user.words().iter().map(|(r, w)| self.trace_of(r.to_vec(), w.to_string())));
        }
        let user = self.user.as_mut().ok_or(Refused::Unavailable)?;
        let done = user.clear();
        // Nothing is forgotten, but nothing new is written after a clear either. A word that the lexicon has as well is still there to learn, and
        // so are all of them when the file could not be deleted.
        gone.retain(|f| f.reach == Reach::Inside && !user.words().has(&f.reading, &f.word));
        self.barred.append(&mut gone);
        done
    }

    /// `limit` words from position `offset` on.
    pub fn user_words_page(&self, offset: usize, limit: usize) -> UserWordsPage {
        let Some(user) = &self.user else {
            return UserWordsPage { open: false, why: None, version: 0, total: 0, unreadable: 0, has_corrupt: false, items: Vec::new() };
        };
        let words = user.words();
        let item = |(r, w): (&[String], &str)| UserWordItem { reading: r.join(" "), word: w.to_string(), unfinished: words.is_suspended(r, w) };
        UserWordsPage {
            open: true,
            why: user.unavailable(),
            version: words.gen(),
            total: words.len(),
            unreadable: words.kept_lines(),
            has_corrupt: user.has_corrupt(),
            items: words.iter().skip(offset).take(limit).map(item).collect(),
        }
    }

    /// Before the words change: whatever was computed with them is out of date. An owed prediction row is computed first, as in
    /// `learning_clear`.
    fn user_words_change(&mut self) {
        self.catch_up_pred();
        self.invalidate();
        self.clear_decode_caches();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_keeps_a_word_only_where_and_as_it_is_read() {
        let (a, b) = (["ㄩㄝˋ".to_string(), "ㄒㄧㄣ".to_string()], ["ㄩㄝˋ".to_string(), "ㄒㄧㄣˋ".to_string()]);
        let path = |ws: &[(&'static str, usize, &'static str)]| -> Vec<Placed<'_>> {
            placed(ws.iter().map(|&(w, n, r)| (w, n, match r { "a" => &a[..], "b" => &b[..], _ => &[][..] })))
        };
        let own = [(0, "閱心", &a[..]), (3, "閱心", &a[..])];
        assert!(keeps(&own, || path(&[("閱心", 2, "a"), ("我", 1, ""), ("閱心", 2, "a")])));
        for other in [
            &[("閱心", 2, "a"), ("我", 1, ""), ("月薪", 2, "a")][..],
            &[("月薪", 2, "a"), ("我", 1, ""), ("閱心", 2, "a")],
            &[("我", 1, ""), ("閱心", 2, "a"), ("閱心", 2, "a")],
            &[("閱心", 2, "a"), ("我", 1, ""), ("閱心", 2, "b")],
            &[("閱", 1, ""), ("心", 1, ""), ("我", 1, ""), ("閱心", 2, "a")],
        ] {
            assert!(!keeps(&own, || path(other)), "{other:?}");
        }
        assert!(keeps(&[], || panic!("nothing to look for")));
    }

    /// Every way to learn, for the word, a longer one with it, and one of the lexicon and of the user's list that hold it.
    #[test]
    fn nothing_that_was_removed_is_learned() {
        let lex = Lexicon::parse("ㄊㄞˊ 台 -1.0\nㄐㄧ 積 -1.0\nㄉㄧㄢˋ 電 -1.0\nㄊㄞˊ-ㄐㄧ-ㄉㄧㄢˋ 台積電 -3.0\n").unwrap();
        let syls = |r: &str| r.split(' ').map(String::from).collect::<Vec<_>>();
        let barred = [Forgotten { reading: syls("ㄊㄞˊ ㄐㄧ"), word: "台積".into(), reach: Reach::Inside, spared: Vec::new() }];
        let mut list = crate::user_words::UserWords::parse("#shanjie-userwords v1\nㄓㄨㄥ ㄊㄞˊ ㄐㄧ\t中台積\nㄒㄧㄣ ㄊㄞˊ ㄐㄧ\t新台積\n".as_bytes()).ok().unwrap();
        // The removal of this one is not finished.
        list.suspend(&syls("ㄒㄧㄣ ㄊㄞˊ ㄐㄧ"), "新台積", true);
        let known = || Known { lex: &lex, colloq: false, user: Some(&list) };
        type Way = fn(&mut Lessons, &[String], &str);
        let ways: [(&str, Way); 4] = [
            ("a pick", |l, r, w| {
                l.teach("我們", r, w, "別的");
            }),
            ("a pick in an English run", |l, r, w| l.teach_en("^en:k", r, w)),
            ("a new word", |l, r, w| l.learn_new(r, w)),
            ("a use of one", |l, r, w| l.use_new(r, w)),
        ];
        for (what, way) in ways {
            for (reading, word, stays) in [
                ("ㄊㄞˊ ㄐㄧ", "台積", false),
                ("ㄉㄧㄢˋ ㄊㄞˊ ㄐㄧ", "電台積", false),
                ("ㄊㄞˊ ㄐㄧ ㄉㄧㄢˋ", "台積電", true),
                ("ㄐㄧ ㄊㄞˊ", "積台", true),
                ("ㄓㄨㄥ ㄊㄞˊ ㄐㄧ", "中台積", true),
                ("ㄒㄧㄣ ㄊㄞˊ ㄐㄧ", "新台積", false),
            ] {
                for bars in [&barred[..], &[]] {
                    // Known from before: a use needs a record.
                    let mut learner = Learner::default();
                    learner.learn_new(&syls(reading), word, 1);
                    let before = learner.records().len();
                    let mut l = Lessons::new(&mut learner, bars, known(), 2);
                    way(&mut l, &syls(reading), word);
                    let touched = l.touched.len();
                    let learned = stays || bars.is_empty();
                    assert_eq!(touched > 0, learned, "{what}: {word}");
                    assert!(learned || learner.records().len() == before && learner.new_word_day(&syls(reading), word) == Some(1), "{what}: {word}");
                }
            }
        }
        // What only weakens a record goes on.
        let mut learner = Learner::default();
        learner.learn_new(&barred[0].reading, "台積", 1);
        let mut l = Lessons::new(&mut learner, &barred, known(), 1);
        l.halve_new(&barred[0].reading, "台積");
        assert_eq!(l.touched.len(), 1);
    }

    /// What was learned is gone by the time the list is written, so what happens to the file then is a removal that got half way (`Failed`), not
    /// one that touched nothing (`Unavailable`).
    #[test]
    fn a_file_that_goes_bad_during_a_removal_is_a_failure() {
        use crate::user_store::fault::{meanwhile, Step};
        let (r, w) = ("ㄅㄢˇ ㄎㄨㄥ", "板空");
        let lex = Arc::new(Lexicon::parse("ㄅㄢˇ 板 -1.0\nㄎㄨㄥ 空 -1.0\n").unwrap());
        let d = std::env::temp_dir().join(format!("shanjie-user-half-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        let learned = d.join(crate::learn_store::FILE);
        let own = d.join(crate::user_store::FILE);
        std::fs::write(&learned, format!("{}\n#\tㄅㄢˇ-ㄎㄨㄥ\t{w}\t9\t1\n", crate::learn_store::HEADER)).unwrap();
        let mut e = Engine::with_lexicon(lex, Layout::Standard);
        e.set_today(Some(1));
        e.set_learning(true);
        e.learning_open(&d).unwrap();
        assert!(e.user_words_open(&d).is_none());
        e.user_word_add(r, w).unwrap();
        let good = std::fs::read(&own).unwrap();
        // Bad from the start: nothing is touched.
        std::fs::write(&own, "no header\n").unwrap();
        assert!(e.user_word_remove(r, w) == Err(Refused::Unavailable) && e.learner().records().len() == 1);
        std::fs::write(&own, &good).unwrap();
        // Bad after the first look.
        let file = own.clone();
        meanwhile(Step::Refresh, move || meanwhile(Step::Refresh, move || std::fs::write(file, "no header\n").unwrap()));
        assert!(e.user_word_remove(r, w) == Err(Refused::Failed));
        assert!(e.learner().records().is_empty() && !std::fs::read_to_string(&learned).unwrap().contains(w));
        assert!(std::fs::read_to_string(&own).unwrap() == "no header\n", "and it is not replaced");
        let page = e.user_words_page(0, 9);
        assert!(page.why.is_some() && page.items.len() == 1 && page.items[0].unfinished);
        std::fs::write(&own, &good).unwrap();
        assert!(e.user_word_remove(r, w) == Ok(()) && e.user_words_page(0, 9).total == 0);
        drop(e);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// What was removed is text of the user: it is kept as long as the composition is open, not until the next key.
    #[test]
    fn a_removed_word_is_not_kept_after_the_composition() {
        let mut b = b"SJLM0001".to_vec();
        b.extend(4u32.to_le_bytes());
        b.extend(10u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            b.extend((w.len() as u16).to_le_bytes());
            b.extend(w.as_bytes());
        }
        [0u64, 0, 6, 4].iter().for_each(|v| b.extend(v.to_le_bytes()));
        b.extend(2u32.to_le_bytes());
        [0u32, 2].iter().for_each(|v| b.extend(v.to_le_bytes()));
        [5u64, 4].iter().for_each(|v| b.extend(v.to_le_bytes()));
        [0u32, 2, 3].iter().for_each(|v| b.extend(v.to_le_bytes()));
        b.extend(3u32.to_le_bytes());
        [2u32, 3, 1, 3, 2, 2].iter().for_each(|v| b.extend(v.to_le_bytes()));
        let lm = Arc::new(crate::lm::Lm::parse(&b).unwrap());
        let lex = Arc::new(Lexicon::parse("ㄅㄢˇ 板 -1.0\nㄎㄨㄥ 空 -1.0\n").unwrap());
        let d = std::env::temp_dir().join(format!("shanjie-user-barred-{}", std::process::id()));
        for (layout, keys, end) in [(Layout::Standard, "103", KeyKind::Enter), (Layout::Standard, "103", KeyKind::Esc), (Layout::Flypy, "bj", KeyKind::Space), (Layout::Pinyin, "ban", KeyKind::Space)] {
            let _ = std::fs::remove_dir_all(&d);
            let mut e = Engine::with_lexicon(lex.clone(), layout);
            e.set_lm(lm.clone(), Arc::new(crate::lm::CappedLexicon::new(lex.clone(), "", &lm, None).unwrap()));
            e.set_learning(true);
            assert!(e.user_words_open(&d).is_none());
            let remove = |e: &mut Engine| {
                e.user_word_add("ㄅㄢˇ ㄎㄨㄥ", "板空").unwrap();
                e.user_word_remove("ㄅㄢˇ ㄎㄨㄥ", "板空").unwrap();
                e.barred.len()
            };
            assert_eq!(remove(&mut e), 0, "nothing is open");
            keys.chars().for_each(|c| drop(e.key(Key::ch(c, 0)).unwrap()));
            assert_eq!(remove(&mut e), 1);
            e.trim_memory();
            assert_eq!(e.barred.len(), 1, "a trim with the composition open leaves it");
            while !e.key(Key::new(end)).unwrap().preedit.is_empty() {}
            assert_eq!(e.barred.len(), 0, "{} {}", layout as u8, end as u8);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
