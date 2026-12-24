//! The engine's side of the words the user added by hand (`crate::user_store` has the file): who may add one, and what goes along when one
//! is removed. These functions have no output, so none of them recomputes what is on the screen: the next key would otherwise send
//! something the user was never shown. ⌘⌫ comes in through `forget_entry` and shows its result itself.

use super::*;
use crate::user_store::{Added, Refused, Why};
use crate::user_words::stored_form;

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
    /// Why no word can be added; `total` is not 0 then when the file broke while it was in use.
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

/// What was forgotten since the learning file was last written whole, and must not be copied out of it.
pub(super) struct Forgotten {
    pub reading: Vec<String>,
    pub word: String,
    /// Also as a part of a longer word that the lexicon does not have.
    pub inside: bool,
}

impl Forgotten {
    /// Whether (reading, word) goes with it. `known`: whether the lexicon has a word. That is asked of the lexicon as it is now, which can be
    /// another one than at the removal when the file is written late.
    pub fn covers(&self, reading: &[String], word: &str, known: impl Fn(&[String], &str) -> bool) -> bool {
        self.is(reading, word) || (self.inside && self.is_in(reading, word) && !known(reading, word))
    }

    /// Whether (reading, word) is a word of the lexicon that only happens to hold it: `台積電` stays when `台積` goes.
    fn spares(&self, reading: &[String], word: &str, known: impl Fn(&[String], &str) -> bool) -> bool {
        !self.is(reading, word) && self.is_in(reading, word) && known(reading, word)
    }

    fn is(&self, reading: &[String], word: &str) -> bool {
        reading == self.reading && word == self.word
    }

    fn is_in(&self, reading: &[String], word: &str) -> bool {
        // The word of a mixed record starts with English, which has no syllable.
        let Some(skip) = word.chars().count().checked_sub(reading.len()) else { return false };
        // As `user_words` stores it: the text on the screen, and so a record, can have the character that only looks the same.
        let chars: Vec<char> = word.chars().skip(skip).map(|c| stored_form(c).unwrap_or(c)).collect();
        let mut parts = reading.windows(self.reading.len()).zip(chars.windows(self.reading.len()));
        parts.any(|(r, w)| r == self.reading && w.iter().copied().eq(self.word.chars()))
    }
}

impl Engine {
    /// Opens the file in `dir`, the directory of the learning file. The two do not depend on each other: whatever is wrong with one, the
    /// other works. `None`: words can be added.
    pub fn user_words_open(&mut self, dir: &Path) -> Option<Why> {
        self.user_words_change();
        self.user.insert(UserStore::open(dir)).unavailable()
    }

    /// Adds `word` read as `reading`, its syllables separated by one space.
    pub fn user_word_add(&mut self, reading: &str, word: &str) -> Result<Added, Refused> {
        // First, and with one answer: whether a word is there, is allowed or fits must not be found out where nothing may be learned.
        // `paused` is only cleared by the next key, so on an empty composition it can be left from the one before.
        if !self.learning || (self.paused && !self.composition_empty()) {
            return Err(Refused::Gate);
        }
        self.user_words_change();
        let lex = &self.lex;
        self.user.as_mut().ok_or(Refused::Unavailable)?.add(reading, word, |s| lex.has_syllable(s))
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
        let what = self.trace_of(reading.clone(), word.clone());
        self.drop_waiting_learns(&what);
        if what.inside {
            // A completion that was chosen is learned as one word with the characters before it.
            let goes = |r: &&Record| what.covers(&r.reading, &r.word, |r, w| self.in_lexicon(r, w));
            let longer: Vec<Record> = self.learner.records().iter().filter(goes).cloned().collect();
            if self.store.is_some() {
                self.must_rewrite = true;
                self.forgotten.push(what);
            }
            for r in &longer {
                self.learner.forget(&r.reading, &r.word);
            }
        }
        if !self.forget_learned(&reading, &word) {
            return Err(Refused::Failed);
        }
        self.user.as_mut().ok_or(Refused::Unavailable)?.remove(&reading, &word).map(|_| ())
    }

    /// ⌘⌫ on a word of the candidate window or the prediction row.
    pub(super) fn forget_entry(&mut self, reading: &[String], word: &str) {
        let user_word = self.user.as_ref().is_some_and(|u| u.words().has(reading, word));
        // With a file that cannot be written the word stays, but what was learned is forgotten as ever.
        if !user_word || self.remove_user_word(&reading.join(" "), word) == Err(Refused::Unavailable) {
            self.drop_learns_of(reading, word, |_, _| false);
            self.forget_learned(reading, word);
        }
    }

    /// Where a word may have left something: a word of the lexicon is also a part of others that have nothing to do with the user's.
    fn trace_of(&self, reading: Vec<String>, word: String) -> Forgotten {
        let inside = !self.in_lexicon(&reading, &word);
        Forgotten { reading, word, inside }
    }

    /// The open composition may hold picks that are learned when it is sent, and would put the word back into the learning file. ⌘⌫ only
    /// meets those of the words it lists; the settings can remove any word at any time.
    fn drop_waiting_learns(&mut self, what: &Forgotten) {
        let (lex, colloq) = (self.lex.clone(), self.colloq_on());
        let known = |r: &[String], w: &str| lex.has_with(r, w, colloq);
        self.drop_learns_of(&what.reading, &what.word, |r, w| what.spares(r, w, known));
        // The state before a syllable that may turn back into digits has positions of its own. It is rare enough to drop them all.
        for f in self.reread.iter_mut().flat_map(|r| r.fixed.iter_mut()) {
            f.pre = None;
        }
        self.pinyin.drop_pending(|r, w| what.covers(r, w, known));
        // Every syllable in Double Pinyin with the pick it came from, `None` for the part that is still open. A pick without a reading
        // separates what stands around it.
        let mut syls: Vec<(&str, Option<usize>)> = Vec::new();
        for (i, c) in self.flypy.confirmed.iter().enumerate() {
            let before = syls.len();
            if c.decoded_parts.is_empty() {
                syls.extend(c.reading.iter().map(|s| (s.as_str(), Some(i))));
            } else {
                syls.extend(c.decoded_parts.iter().flat_map(|d| &d.reading).map(|s| (s.as_str(), Some(i))));
            }
            if syls.len() == before {
                syls.push(("", None));
            }
        }
        syls.extend(self.flypy.decoded.iter().flat_map(|d| &d.reading).map(|s| (s.as_str(), None)));
        let mut picks: HashSet<usize> = HashSet::new();
        for w in syls.windows(what.reading.len()) {
            if w.iter().map(|(s, _)| *s).eq(what.reading.iter().map(String::as_str)) {
                picks.extend(w.iter().filter_map(|(_, i)| *i));
            }
        }
        for i in picks {
            let c = &mut self.flypy.confirmed[i];
            if c.word == what.word || (what.inside && !what.spares(&c.reading, &c.word, known)) {
                c.displaced = None;
                c.is_new = false;
            }
        }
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
        // Nothing is forgotten, but nothing new is written after a clear either. A word that the lexicon has as well is still there to learn.
        if !self.composition_empty() {
            let traces: Vec<Forgotten> = user.words().iter().map(|(r, w)| self.trace_of(r.to_vec(), w.to_string())).collect();
            for what in traces.iter().filter(|t| t.inside) {
                self.drop_waiting_learns(what);
            }
        }
        self.user.as_mut().ok_or(Refused::Unavailable)?.clear()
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
