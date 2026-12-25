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
        let known = self.display.chars().count() == (0..self.syls.len()).map(|i| self.token_width(i)).sum::<usize>()
            && self.path.iter().all(|w| w.is_punct || w.word.chars().count() == w.syllables);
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

    /// Fixes the word over `[start, end)` as a pick in the window does, and everything around it, so that what is shown stays.
    fn hold_marked(&mut self, start: usize, end: usize, word: String) {
        let reading = self.syls[start..end].to_vec();
        if !self.is_user_word(&reading, &word) && !self.in_lexicon(&reading, &word) {
            return; // the words of the user are hidden (`set_learning_read`), and a decode would let go of it
        }
        let held = self.hold_outside(start, end);
        let teaches = |f: &Fixed| f.start == start && f.end == end && f.word == word && f.pre.as_ref().is_some_and(|p| *p != word);
        if !self.fixed.iter().any(teaches) {
            let (pre, path_new) = self.replaces(start, end, &word).unzip();
            // docs/spec/learning.md §8.5: the words learned from the text that it takes the place of, now and in the picks that put it together. One
            // that another pick in the text displaced is halved for that one already.
            let (over, beside): (Vec<Fixed>, Vec<Fixed>) = std::mem::take(&mut self.fixed).into_iter().partition(|f| f.start < end && start < f.end);
            let now = path_new.into_iter().flatten().filter(|&(s, e, ..)| s < end && start < e).map(|(_, _, r, w)| (r, w));
            let now = now.filter(|x| !beside.iter().any(|f| f.displaced_new.contains(x)));
            let mut displaced_new: Vec<(Vec<String>, String)> = Vec::new();
            for x in over.into_iter().flat_map(|f| f.displaced_new).chain(now) {
                if !(x.0 == reading && x.1 == word) && !displaced_new.contains(&x) {
                    displaced_new.push(x);
                }
            }
            self.fixed = beside;
            let pick_keys = self.pick_keys(start, end, false);
            self.fixed.push(Fixed { pre, pick_keys, displaced_new, frozen: false, ..Fixed::frozen(start, end, word) });
        }
        self.fixed.extend(held);
        self.fixed.sort_by_key(|f| f.start);
        self.show_held();
    }

    /// docs/spec/learning.md §4.2: what comes up over `[start, end)` without the user's picks in it, now that `word` is in the list, and the new words of
    /// that path; `None` when `word` does. It counts as a pick, or a word that was picked here before would go on coming up. The words held beside
    /// the picks are let go of too: a word over the edge (`唯一的` over `維依`) comes up again when the text is typed again. So may one that only the
    /// user's other picks keep away, which do not all come back by themselves, nor do the readings they wrote over what was typed: nothing is
    /// learned only when the word comes up with them and without.
    #[allow(clippy::type_complexity)]
    fn replaces(&mut self, start: usize, end: usize, word: &str) -> Option<(String, Vec<(usize, usize, Vec<String>, String)>)> {
        let comes_up = |e: &mut Engine| e.refresh().ok().map(|()| (e.span_text(start, end), e.path_new_words())).filter(|(text, _)| text != word);
        let beside = |f: &Fixed| !f.frozen && (f.end <= start || end <= f.start);
        // One trial, so that the second decode goes on from the first where the text before is the same.
        self.trial(|e| {
            let token = |syls: &[String], f: &Fixed| syls[f.start].starts_with(PUNCT_PREFIX);
            // Without another pick or another sound there is only the one to ask.
            if !e.as_typed.is_empty() || e.fixed.iter().any(|f| beside(f) && !token(&e.syls, f)) {
                let syls = &e.syls;
                e.fixed.retain(|f| beside(f) || token(syls, f));
                if let Some(other) = comes_up(e) {
                    return Some(other);
                }
            }
            for (i, typed) in std::mem::take(&mut e.as_typed) {
                if let Some(english) = english_of(&typed) {
                    e.fixed.retain(|f| !(f.start <= i && i < f.end));
                    e.fixed.push(Fixed::frozen(i, i + 1, english.to_string()));
                }
                e.syls[i] = typed;
            }
            let syls = &e.syls;
            e.fixed.retain(|f| token(syls, f));
            e.fixed.sort_by_key(|f| f.start);
            comes_up(e)
        })
    }

    /// `freeze_outside` with nothing left to the decoder: what the typed syllables do not have keeps the score it is shown with.
    fn hold_outside(&self, start: usize, end: usize) -> Vec<Fixed> {
        let mut out = self.freeze_outside(start, end);
        let mut p = 0;
        for w in &self.path {
            let q = p + w.syllables;
            let parts: Vec<(usize, usize, String)> = if q <= start || end <= p {
                vec![(p, q, w.word.clone())]
            } else {
                (p..q).zip(w.word.chars()).filter(|(i, _)| !(start..end).contains(i)).map(|(i, ch)| (i, i + 1, ch.to_string())).collect()
            };
            for (a, b, text) in parts {
                if !self.fixed.iter().chain(&out).any(|f| f.start == a && f.end == b) {
                    out.push(Fixed { shown_lp: Some((w.lp, w.delta)), ..Fixed::frozen(a, b, text) });
                }
            }
            p = q;
        }
        out
    }

    /// The path of the fixed words, which are all there is: `refresh` has nothing to decode. Without a model the words around are not held, and what
    /// is shown is left as it is.
    fn show_held(&mut self) {
        if self.fixed.iter().map(|f| f.end - f.start).sum::<usize>() != self.syls.len() {
            return;
        }
        let tokens: Vec<Fixed> = self.fixed.iter().filter(|f| self.is_punct(f.start)).cloned().collect();
        let _ = self.refresh(); // an error leaves the path as it was
        // docs/spec/english-mixed.md §4.4: an English token keeps the writing it shows, though the mixed word behind it is taken apart, or put together by
        // the characters that are held now.
        let changed: Vec<Fixed> = tokens.into_iter().filter(|t| self.fixed.iter().any(|f| f.start == t.start && f.word != t.word)).collect();
        if !changed.is_empty() {
            for t in changed {
                self.fixed.retain(|f| f.start != t.start);
                self.fixed.push(Fixed { own: None, mixed: MixedMark { dead: true, ..t.mixed }, ..t });
            }
            self.fixed.sort_by_key(|f| f.start);
            let _ = self.refresh();
        }
    }
}
