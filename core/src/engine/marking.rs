//! Marking a part of the composition and adding it to the words of the user (docs/spec/keys-and-composition.md §4.1.7). The mark is where it
//! began (`Engine::mark`); its other end is the cursor. It is there only as long as nothing was decoded since, so it always stands over the text
//! it was made on: `refresh`, `clear_all` and `setting_changed` take it away, and so does every key but those that move it or change nothing.

use super::*;
use crate::user_store::{Added, Refused};

/// What became of the marked word. No text of the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MarkedWord {
    Added = 1,
    /// It was in the list before.
    Already = 2,
    /// Not 2 to 8 Han characters.
    Invalid = 3,
    /// Nothing may be learned from this text.
    NotHere = 4,
    /// It could not be written.
    Failed = 5,
    /// The list is full.
    Full = 6,
    /// The list cannot be used now.
    Unavailable = 7,
}

impl From<Result<Added, Refused>> for MarkedWord {
    fn from(r: Result<Added, Refused>) -> MarkedWord {
        match r {
            Ok(Added::New) => MarkedWord::Added,
            Ok(Added::Already) => MarkedWord::Already,
            Err(Refused::Invalid) => MarkedWord::Invalid,
            Err(Refused::Gate) => MarkedWord::NotHere,
            Err(Refused::Full) => MarkedWord::Full,
            Err(Refused::Unavailable) => MarkedWord::Unavailable,
            Err(Refused::Failed | Refused::Stale) => MarkedWord::Failed,
        }
    }
}

impl Engine {
    /// Whether Shift with the arrows, Home and End marks (default off, and then every key does what it did without this). Zhuyin layouts only.
    pub fn set_user_word_marking(&mut self, on: bool) -> Output {
        self.setting_changed();
        self.marking_on = on;
        self.view(true, String::new())
    }

    /// The marked syllables.
    pub(super) fn marked(&self) -> Option<(usize, usize)> {
        self.mark.map(|from| (from.min(self.cursor), from.max(self.cursor)))
    }

    /// Whether a key that moves the cursor may begin a mark: nothing is open. (With nothing typed or an unfinished syllable it does not move.)
    fn can_mark(&self) -> bool {
        !self.ascii && self.cands.is_none() && self.pred_sel.is_none() && self.run.is_empty() && self.drun.is_none()
    }

    /// `dispatch_key` with marking on.
    pub(super) fn dispatch_marking(&mut self, k: Key) -> Result<Output, EngineError> {
        let (marked, mark) = (self.marked(), self.mark.take());
        if let (Some((start, end)), 0) = (marked, k.modifiers & !MOD_SHIFT) {
            match k.kind {
                KeyKind::Enter => return Ok(self.add_marked(start, end)),
                KeyKind::Esc => return self.handled(),
                KeyKind::Backspace | KeyKind::Delete => {
                    self.cursor = start;
                    self.remove_syllables(start, end)?;
                    return self.handled();
                }
                _ => {}
            }
        }
        let moves = k.modifiers == MOD_SHIFT && matches!(k.kind, KeyKind::Left | KeyKind::Right | KeyKind::Home | KeyKind::End) && (mark.is_some() || self.can_mark());
        let (cursor, generation) = (self.cursor, self.generation);
        let mut o = self.dispatch_key(k)?;
        let from = mark.unwrap_or(cursor);
        if moves && self.cursor != from {
            if mark.is_none() {
                // A correction that is still on its way would change the text under the mark. The new generation is no decode, which `cap_freeze`
                // would take it for: where the last key left a long stretch as it was, it would freeze that and decode again.
                self.invalidate();
                self.cap = None;
            }
            self.mark = Some(from);
        } else if !o.handled && o.commit.is_empty() && (self.cursor, self.generation) == (cursor, generation) {
            self.mark = mark; // the key was passed on
        }
        if self.mark.is_some() {
            o = self.view(o.handled, o.commit);
        }
        Ok(o)
    }

    /// Adds the marked word. The composition stays as it is shown, and so does the cursor, whatever comes of it.
    fn add_marked(&mut self, start: usize, end: usize) -> Output {
        // Where a word shows fewer characters than it has syllables, it is not known which characters are marked: no word, and refused as one.
        let known = self.display.chars().count() == (0..self.syls.len()).map(|i| self.token_width(i)).sum::<usize>();
        let (reading, word) = (self.syls[start..end].join(" "), if known { self.span_text(start, end) } else { String::new() });
        let result = MarkedWord::from(self.user_word_add(&reading, &word));
        self.cap = None; // as in `dispatch_marking`: a new generation, and nothing was decoded
        if matches!(result, MarkedWord::Added | MarkedWord::Already) {
            self.hold_marked(start, end, word);
        }
        let mut o = self.view(true, String::new());
        o.user_word_result = Some(result);
        o
    }

    /// Fixes the word over `[start, end)` as a pick in the window does, the words around it with it, but without a decode: what is shown stays,
    /// also where a word around it cannot be fixed.
    fn hold_marked(&mut self, start: usize, end: usize, word: String) {
        let frozen = self.freeze_outside(start, end);
        let reading = self.syls[start..end].to_vec();
        if !self.is_user_word(&reading, &word) && !self.in_lexicon(&reading, &word) {
            return; // the words of the user are hidden (`set_learning_read`), and a decode would let go of it
        }
        let teaches = |f: &Fixed| f.start == start && f.end == end && f.word == word && f.pre.as_ref().is_some_and(|p| *p != word);
        if !self.fixed.iter().any(teaches) {
            // docs/spec/learning.md §4.2: it counts as a pick, or a word that was picked here before would go on coming up. It takes the place of what
            // comes up without the user's picks in it, now that it is in the list. The words held beside those picks are let go of too: a word
            // over the edge (`唯一的` over `維依`) comes up again when the text is typed again. So may one that only the user's other picks keep away,
            // which do not all come back by themselves: nothing is learned only when the word comes up with them and without.
            let without = [true, false].into_iter().find_map(|picks| {
                let comes_up = self.trial(|e| {
                    let token = |f: &Fixed| e.syls[f.start].starts_with(PUNCT_PREFIX);
                    e.fixed.retain(|f| token(f) || (picks && !f.frozen && !(f.start < end && start < f.end)));
                    e.refresh().ok().map(|()| (e.span_text(start, end), e.path_new_words()))
                });
                comes_up.filter(|(text, _)| *text != word)
            });
            let (pre, path_new) = without.unzip();
            // docs/spec/learning.md §8.5: the words learned from the text that it takes the place of, now and in the picks that put it together.
            let now = path_new.into_iter().flatten().filter(|&(s, e, ..)| s < end && start < e).map(|(_, _, r, w)| (r, w));
            let before = self.fixed.iter().filter(|f| f.start < end && start < f.end).flat_map(|f| f.displaced_new.iter().cloned());
            let mut displaced_new: Vec<(Vec<String>, String)> = Vec::new();
            for x in before.chain(now) {
                if !(x.0 == reading && x.1 == word) && !displaced_new.contains(&x) {
                    displaced_new.push(x);
                }
            }
            let pick_keys = self.pick_keys(start, end, false);
            self.fixed.retain(|f| !(f.start < end && start < f.end));
            self.fixed.push(Fixed { pre, pick_keys, displaced_new, frozen: false, ..Fixed::frozen(start, end, word.clone()) });
        }
        self.fixed.extend(frozen);
        self.fixed.sort_by_key(|f| f.start);
        self.put_on_path(start, end, word);
    }

    /// `word` over `[start, end)` of the path, and the characters of the words it cuts by themselves: the path a decode with the fixed words gives.
    fn put_on_path(&mut self, start: usize, end: usize, word: String) {
        let Some(st) = self.lm.clone() else { return };
        let today = self.today();
        let held = |e: &Engine, a: usize, b: usize, word: String, was: f64| {
            let (lp, delta) = e.fixed_score(&st, a, b, &word, today).unwrap_or((was, 0.0));
            PathWord { word, lp, sinit: false, is_punct: false, delta, syllables: b - a, mixed: false }
        };
        let (mut out, mut p, mut put) = (Vec::with_capacity(self.path.len() + 2), 0, false);
        for w in std::mem::take(&mut self.path) {
            let q = p + w.syllables;
            if q <= start || p >= end {
                // One that is held now no longer has what an earlier pick gave it.
                let stands = !w.is_punct && self.fixed.iter().any(|f| f.start == p && f.end == q);
                out.push(if stands { held(self, p, q, w.word, w.lp) } else { w });
            } else {
                // docs/spec/english-mixed.md §4.4: an English token before it keeps the writing it shows, whatever stands behind it now.
                if let Some(token) = self.fixed.iter_mut().find(|f| f.end == p) {
                    token.own = None;
                }
                for (i, ch) in (p..q).zip(w.word.chars()) {
                    if !(start..end).contains(&i) {
                        out.push(held(self, i, i + 1, ch.to_string(), w.lp));
                    } else if !std::mem::replace(&mut put, true) {
                        out.push(held(self, start, end, word.clone(), w.lp));
                    }
                }
            }
            p = q;
        }
        self.path = out;
    }
}
