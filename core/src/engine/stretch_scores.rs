//! docs/spec/semantic-rerank.md §6.3: the small model's scores of the open composition's stretches, kept from one rerank job to the next, so that a
//! sentence with punctuation asks the model only about the stretches the last key changed.
//!
//! The newest job and the engine share one tray. The job finds in it what the jobs before it answered and puts its own answers there; the end of the
//! next call that decodes (`settle_scores`) hands on what is still the same question and drops the rest. Clearing closes the tray (`forget_scores`), so
//! a job that is waiting, running or done keeps nothing in it and can put nothing back (docs/spec/privacy.md §5.2).

use super::*;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// No composition has more stretches: every two are a unit apart. (An open English run can cut one more; a job always asks about that one.)
pub(super) const MAX_STRETCHES: usize = MAX_SYLLABLES / 2;

/// One stretch of a rerank job and what the job made of it. Holds input text, so no `Debug`; everything is overwritten with zeros when it goes.
pub(super) struct StretchScore {
    /// The context key, then the candidates in the order `rerank_ll` reads them, one behind the other. Made at its full size, so it never moves and
    /// leaves no copy behind.
    text: Vec<u8>,
    /// Where each part of `text` ends.
    ends: Vec<u32>,
    /// The scores of the candidates. Empty when there are none to use again: the job did not need the model, or a product fell back to another path
    /// (`tinylm::take_fell_back`), whose last bits may differ.
    ll: Vec<f64>,
    /// The candidate the job went on with: the text the next stretches' keys were made with.
    pick: usize,
    /// Whether `[EOS]` was omitted when scoring this stretch (open mixed-word stretch).
    omit_eos: bool,
    /// Where `text` was made, and how large.
    #[cfg(test)]
    made: (usize, usize),
    #[cfg(test)]
    counts: Arc<tests::Counts>,
}

impl StretchScore {
    fn new(key: &str, asked: &[&str], ll: Option<&[f64]>, pick: usize, omit_eos: bool) -> Self {
        let mut text = Vec::with_capacity(key.len() + asked.iter().map(|c| c.len()).sum::<usize>());
        #[cfg(test)]
        let made = (text.as_ptr() as usize, text.capacity());
        let mut ends = Vec::with_capacity(1 + asked.len());
        for part in std::iter::once(&key).chain(asked) {
            text.extend_from_slice(part.as_bytes());
            ends.push(text.len() as u32);
        }
        Self {
            text,
            ends,
            ll: ll.map_or_else(Vec::new, <[f64]>::to_vec),
            pick,
            omit_eos,
            #[cfg(test)]
            made,
            #[cfg(test)]
            counts: Arc::default(),
        }
    }

    /// The `i`-th part: 0 is the key, the candidates follow.
    fn part(&self, i: usize) -> Option<&[u8]> {
        let from = i.checked_sub(1).map_or(Some(0), |p| self.ends.get(p).copied())?;
        self.text.get(from as usize..*self.ends.get(i)? as usize)
    }

    fn has_key(&self, key: &str) -> bool {
        self.part(0) == Some(key.as_bytes())
    }

    /// The scores, when this is the question `asked` under `key` with matching `omit_eos`.
    pub(super) fn scores(&self, key: &str, asked: &[&str], omit_eos: bool) -> Option<&[f64]> {
        let same = self.omit_eos == omit_eos && self.has_key(key) && self.ends.len() == 1 + asked.len() && asked.iter().enumerate().all(|(i, c)| self.part(1 + i) == Some(c.as_bytes()));
        (same && self.ll.len() == asked.len()).then_some(&self.ll[..])
    }

    fn chosen(&self) -> &str {
        self.part(1 + self.pick).and_then(|t| std::str::from_utf8(t).ok()).unwrap_or_default()
    }
}

impl Drop for StretchScore {
    fn drop(&mut self) {
        self.text.fill(0);
        self.ends.fill(0);
        self.ll.fill(0.0);
        // The zeros are written even though the memory is given back right after.
        std::hint::black_box((&mut self.text, &mut self.ends, &mut self.ll));
        #[cfg(test)]
        self.counts.gone(self);
    }
}

/// The scores of one job's stretches, the i-th for its i-th stretch. `None`: closed, nothing gets in any more.
///
/// Only pointers move under the lock. An item is made before it is taken, and what comes out is dropped after it is free again, so a key never waits for
/// a job's work. Nothing under it can stop half way, so a poisoned tray is as good as any other, and clearing must not fail on one.
pub(super) struct ScoreTray {
    items: Mutex<Option<Vec<Arc<StretchScore>>>>,
    #[cfg(test)]
    pub(super) counts: Arc<tests::Counts>,
}

impl ScoreTray {
    fn new(mut items: Vec<Arc<StretchScore>>) -> Self {
        // Room for every stretch, so `keep` never allocates under the lock.
        items.reserve_exact(MAX_STRETCHES.saturating_sub(items.len()));
        Self {
            items: Mutex::new(Some(items)),
            #[cfg(test)]
            counts: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Vec<Arc<StretchScore>>>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the job may use, for one run of it.
    pub(super) fn items(&self) -> Vec<Arc<StretchScore>> {
        let mut out = Vec::with_capacity(MAX_STRETCHES);
        out.extend(self.lock().iter().flatten().cloned());
        out
    }

    /// Keeps what the job made of its `i`-th stretch, unless the tray is closed. `asked`: the candidates as `rerank_ll` reads them; `pick` one of them.
    pub(super) fn keep(&self, i: usize, key: &str, asked: &[&str], ll: Option<&[f64]>, pick: usize, omit_eos: bool) {
        #[allow(unused_mut)]
        let mut item = StretchScore::new(key, asked, ll, pick, omit_eos);
        #[cfg(test)]
        {
            tests::keeping(i);
            self.counts.made(&mut item);
        }
        let mut item = Some(Arc::new(item));
        let old = {
            let mut g = self.lock();
            match g.as_mut() {
                Some(v) if i < v.len() => item.take().map(|x| std::mem::replace(&mut v[i], x)),
                Some(v) if i == v.len() && i < MAX_STRETCHES => {
                    v.extend(item.take());
                    None
                }
                _ => None,
            }
        };
        drop((old, item));
    }

    /// Closes the tray and hands out what was in it.
    fn close(&self) -> Vec<Arc<StretchScore>> {
        // A statement of its own: the lock is free again before anything is dropped.
        let taken = self.lock().take();
        taken.unwrap_or_default()
    }

    /// How many items there are, and how many characters of text they hold.
    #[cfg(any(test, feature = "kept-probe"))]
    pub(super) fn held(&self) -> (usize, usize) {
        let v = self.items();
        (v.len(), v.iter().map(|x| x.text.iter().filter(|b| **b & 0xC0 != 0x80).count()).sum())
    }
}

impl Stretch {
    /// The candidates as the rerank sees them: the `paths` indices, in `order` when the pool was reordered.
    pub(super) fn view(&self) -> Vec<usize> {
        if self.order.is_empty() { (0..self.paths.len()).collect() } else { self.order.clone() }
    }

    /// Whether `x` asked about these candidates: the first `TOPK` of the view, as `rerank_ll` reads them.
    fn is_asked_in(&self, x: &StretchScore) -> bool {
        let view = self.view();
        let asked = &view[..view.len().min(TOPK)];
        x.ends.len() == 1 + asked.len()
            && asked.iter().enumerate().all(|(i, &p)| {
                let mut rest = x.part(1 + i);
                for w in &self.paths[p] {
                    rest = rest.and_then(|t| t.strip_prefix(w.0.as_bytes()));
                }
                rest == Some(&[])
            })
    }
}

impl RerankJob {
    /// What the job's tray holds (`ScoreTray::held`).
    #[cfg(any(test, feature = "kept-probe"))]
    pub(crate) fn kept_scores(&self) -> (usize, usize) {
        self.tray.as_ref().map_or((0, 0), |t| t.held())
    }

    /// How many of `kept`, from the front, this job asks again as they are: the same candidates under the key made of the text now in front of them
    /// (the left text, what stands between the stretches, and the candidate each earlier stretch went on with). The first that differs ends it: behind
    /// a change every key is another one, and an item whose key holds a character that is gone must not stay.
    fn still_asked(&self, kept: &[Arc<StretchScore>]) -> usize {
        let len = |p: &Vec<JobWord>| p.iter().map(|w| w.0.len()).sum::<usize>();
        let room = self.stretches.iter().map(|s| s.gap.len() + s.paths.iter().map(len).max().unwrap_or(0)).sum::<usize>();
        let mut before = String::with_capacity(self.left.len() + room);
        before.push_str(&self.left);
        let mut same = 0;
        for (x, s) in kept.iter().zip(&self.stretches) {
            before.push_str(&s.gap);
            if !s.is_asked_in(x) {
                break;
            }
            let longest = s.view().iter().take(TOPK).map(|&p| s.paths[p].iter().map(|w| w.0.chars().count()).sum()).max().unwrap_or(0);
            let mut key = self.model.key_for_len(&before, longest);
            let hit = x.has_key(&key);
            wipe(&mut key);
            if !hit {
                break;
            }
            before.push_str(x.chosen());
            same += 1;
        }
        wipe(&mut before);
        same
    }
}

impl Engine {
    /// docs/spec/privacy.md §5.2: the kept scores go now, from the engine and from every job that is out. (A job that runs at this moment lets go of what
    /// it is using when it ends.) Called wherever the text they were made with stops being the open composition's.
    pub(super) fn forget_scores(&mut self) {
        if let Some(t) = self.tray.take() {
            drop(t.close());
        }
    }

    /// The end of a call that decoded (`close_call`; `scores_stale`): the job of the last decode gets the scores its stretches can use again, all others go.
    /// At the end and not in `refresh_lm`, because one key may decode several times and only the last one counts. Zhuyin only: a composition of the other
    /// layouts is one stretch, which every key changes.
    pub(super) fn settle_scores(&mut self) {
        if !std::mem::take(&mut self.scores_stale) {
            return;
        }
        let mut kept = self.tray.take().map_or_else(Vec::new, |t| t.close());
        #[cfg(test)]
        if self.no_scores {
            return;
        }
        let zhuyin = matches!(self.layout, Layout::Standard | Layout::Eten);
        let Some(job) = self.rerank_job.as_mut().filter(|_| zhuyin) else { return };
        kept.truncate(job.still_asked(&kept));
        #[allow(unused_mut)]
        let mut tray = ScoreTray::new(kept);
        #[cfg(test)]
        {
            tray.counts = self.score_counts.clone();
        }
        let tray = Arc::new(tray);
        job.tray = Some(tray.clone());
        self.tray = Some(tray);
    }
}

#[cfg(test)]
#[path = "stretch_scores_tests.rs"]
pub(super) mod tests;
