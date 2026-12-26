//! Marking a part of the composition and adding it to the words of the user (docs/spec/keys-and-composition.md §4.1.7). The mark is where it
//! began (`Engine::mark`); its other end is the cursor. It is there only as long as nothing was decoded since, so it always stands over the text
//! it was made on: `refresh`, `clear_all` and `setting_changed` take it away, and so does every key but those that move it or change nothing.

use super::*;
use crate::user_store::{Added, Refused};
use crate::user_words::as_stored;

/// What became of the marked word. No text of the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MarkedWord {
    Added = 1,
    /// It was in the list before.
    Already = 2,
    /// Not 2 to 8 Han characters. The sounds are no reason: what the engine took is good enough.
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
        let (reading, word) = (self.typed_sounds(start, end), if known { self.span_text(start, end) } else { String::new() });
        let result = MarkedWord::from(self.add_user_word(&reading.join(" "), &word, true));
        self.cap = None; // as in `dispatch_marking`: a new generation, and nothing was decoded
        if matches!(result, MarkedWord::Added | MarkedWord::Already) {
            self.hold_marked(start, end, reading, as_stored(&word));
        }
        let mut o = self.view(true, String::new());
        o.user_word_result = Some(result);
        o
    }

    /// The sounds that were typed for `[start, end)`. A character picked through another sound wrote that one over them (`read_as`), and the word is to
    /// come up when the same keys are typed again. A syllable that was picked for an English token stays: the token is no sound.
    fn typed_sounds(&self, start: usize, end: usize) -> Vec<String> {
        let typed = |i: usize| self.as_typed.iter().find(|t| t.0 == i && !t.1.starts_with(PUNCT_PREFIX)).map(|t| &t.1);
        (start..end).map(|i| typed(i).unwrap_or(&self.syls[i]).clone()).collect()
    }

    /// Fixes the word, as the list has it, over `[start, end)` as a pick in the window does, and everything around it, so that what is shown stays.
    /// The syllables under it are those of the list again.
    fn hold_marked(&mut self, start: usize, end: usize, reading: Vec<String>, word: String) {
        if !self.is_user_word(&reading, &word) && !self.in_lexicon(&reading, &word) {
            return; // the words of the user are hidden (`set_learning_read`), and a decode would let go of it
        }
        let held = self.hold_outside(start, end);
        self.syls[start..end].clone_from_slice(&reading);
        self.as_typed.retain(|t| !(start..end).contains(&t.0) || t.1.starts_with(PUNCT_PREFIX));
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

    /// `freeze_outside` with nothing left to the decoder: what the typed syllables do not have keeps the score it is shown with. So does a word that
    /// was fixed before and is in no list any more: adding reads the file of the user's words again, and another program may have taken it out.
    fn hold_outside(&mut self, start: usize, end: usize) -> Vec<Fixed> {
        let Some(st) = self.lm.clone() else { return Vec::new() };
        let mut out = self.freeze_outside(start, end);
        let (today, mut lost) = (self.today(), Vec::new());
        let mut p = 0;
        for w in &self.path {
            let q = p + w.syllables;
            let parts: Vec<(usize, usize, String)> = if q <= start || end <= p {
                vec![(p, q, w.word.clone())]
            } else {
                (p..q).zip(w.word.chars()).filter(|(i, _)| !(start..end).contains(i)).map(|(i, ch)| (i, i + 1, ch.to_string())).collect()
            };
            let shown_lp = Some((w.lp, w.delta));
            for (a, b, text) in parts {
                if let Some(i) = self.fixed.iter().position(|f| f.start == a && f.end == b) {
                    if self.fixed_score(&st, &self.fixed[i], today).is_none() {
                        lost.push((i, shown_lp));
                    }
                } else if !out.iter().any(|f| f.start == a && f.end == b) {
                    out.push(Fixed { shown_lp, ..Fixed::frozen(a, b, text) });
                }
            }
            p = q;
        }
        for (i, shown_lp) in lost {
            self.fixed[i].shown_lp = shown_lp;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_store::fault::{meanwhile, Step};

    /// Another program saves the file while the marked word is being written. Once: the word goes into the file that is there now. Twice: it is not
    /// added. The text is as it was both times, and what the other program wrote stays.
    #[test]
    fn a_file_saved_during_the_write_is_not_lost() {
        let lex = Arc::new(Lexicon::parse("ㄅㄢˇ 板 -1.0\nㄅㄢˇ 版 -1.1\nㄎㄨㄥ 空 -1.0\n").unwrap());
        for times in [1, 2] {
            let d = std::env::temp_dir().join(format!("shanjie-mark-race-{}-{times}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
            e.set_learning(true);
            assert!(e.user_words_open(&d).is_none());
            e.set_user_word_marking(true);
            "103dj/ ".chars().for_each(|c| drop(e.key(if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }).unwrap()));
            let shift = |kind| Key { modifiers: MOD_SHIFT, ..Key::new(kind) };
            let was = e.key(shift(KeyKind::Home)).unwrap();
            assert!(was.user_word_marking && was.preedit == "板空", "premise: {}", was.preedit);
            let saved = |n: usize| format!("{}\n{}", crate::user_words::HEADER, "ㄅㄢˇ ㄎㄨㄥ\t版空\n".repeat(n));
            for n in 1..=times {
                let (file, text) = (d.join(crate::user_store::FILE), saved(n));
                meanwhile(Step::Rename, move || std::fs::write(file, text).unwrap());
            }
            let o = e.key(Key::new(KeyKind::Enter)).unwrap();
            assert!(o.user_word_result == Some(if times == 1 { MarkedWord::Added } else { MarkedWord::Failed }) && o.preedit == "板空" && o.commit.is_empty());
            let file = std::fs::read_to_string(d.join(crate::user_store::FILE)).unwrap();
            assert_eq!(file, if times == 1 { format!("{}ㄅㄢˇ ㄎㄨㄥ\t板空\n", saved(1)) } else { saved(2) });
            assert_eq!(e.key(Key::new(KeyKind::Enter)).unwrap().commit, "板空");
            drop(e);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
