//! Invariants 22 and 23 as they were checked before the bit per entry (`CoreView::check_entries_by_word`): a search of `by_word` for every main
//! entry. Kept word for word as the reference of the tests, which run a whole `parse` both ways and compare the answers, and the count of the
//! searches either way makes.
use super::*;
use std::cell::Cell;

thread_local! {
    static FORCED: Cell<bool> = const { Cell::new(false) };
    static SEARCHES: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn forced() -> bool {
    FORCED.get()
}

/// One entry's word is searched for. Called by the two loops, not by `word_index`, which the check of `overlay_extra` calls too.
pub(super) fn searched() {
    SEARCHES.set(SEARCHES.get() + 1);
}

/// How many entries this thread searched for while `f` ran, and `f`'s result.
pub(super) fn counted<T>(f: impl FnOnce() -> T) -> (T, usize) {
    SEARCHES.set(0);
    let r = f();
    (r, SEARCHES.get())
}

/// Runs `f` with every check of this thread done by the search of every entry.
pub(super) fn on_search<T>(f: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCED.set(false);
        }
    }
    let _reset = Reset;
    FORCED.set(true);
    f()
}

impl CoreView<'_> {
    pub(super) fn search_every_entry(&self) -> R<()> {
        use LexbinError as E;
        let core = self.core;
        for p in 0..core.main_ents {
            searched();
            let Ok(i) = self.word_index(self.word(p)) else { return Err(E::ByWordMissing) };
            // The winner: the highest score of the word, a tie going to the row first in the file (the smallest pool offset).
            let (q, e, x) = (self.by_word_at(i) as usize, self.ent(p), self.ent(self.by_word_at(i) as usize));
            if q != p && (e.score > x.score || (e.score == x.score && e.off < x.off)) {
                return Err(E::ByWordWinner);
            }
        }
        Ok(())
    }
}
