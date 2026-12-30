//! Abbreviations: the queries with one syllable per unit, `Mode::PA` with open units only and `Mode::PT` (contract pred-index-2 §5.4, 2-6). What they take is
//! spread over the first unit's entries, so every one of those is looked at: the length and the second syllable stand beside its place, and an entry is
//! read only when both fit. Queries with the same first unit are looked for in one pass.

use super::run::{bit, IN_LAYER};
use super::{compat_in, Hit, Index, Mode, Unit};
use crate::predidx::order::{Sids, Window, LEN_MOST};

/// A query and the positions of the live entries it takes, the layer's marked `IN_LAYER`, in no order.
pub(super) struct Cut {
    units: Vec<Unit>,
    mode: Mode,
    pub(super) positions: Vec<u32>,
}

impl Cut {
    pub(super) fn is(&self, units: &[Unit], mode: Mode) -> bool {
        self.mode == mode && self.units == units
    }
}

#[cfg(test)]
thread_local! {
    /// How many places were looked at.
    pub(super) static LOOKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A set of queries of one pass: a bit each.
type Set = u64;

fn set(queries: &[&mut Cut], holds: impl Fn(&[Unit]) -> bool) -> Set {
    queries.iter().enumerate().map(|(i, c)| Set::from(holds(&c.units)) << i).sum()
}

/// Per syllable, the queries whose `k`-th unit may be it. A tone counts with `Mode::PT` only: no other query here has a finished unit.
fn takers(queries: &[&mut Cut], sids: &Sids, k: usize) -> Vec<Set> {
    let mut of = vec![0; sids.len()];
    for (i, c) in queries.iter().enumerate() {
        if let Some(u) = c.units.get(k) {
            sids.starting(&u.chars).filter(|&s| !u.done || sids.tone(s) == u.tone).for_each(|s| of[s] |= 1 << i);
        }
    }
    of
}

impl Index {
    /// What each of the queries takes (`Span::Each`, all of them), in any order.
    pub(super) fn cuts(&self, queries: Vec<(&[Unit], Mode)>) -> Vec<Cut> {
        let mut cuts: Vec<Cut> = queries.into_iter().map(|(units, mode)| Cut { units: units.to_vec(), mode, positions: Vec::new() }).collect();
        cuts.sort_by(|a, b| a.units[0].chars.cmp(&b.units[0].chars));
        for same_first in cuts.chunk_by_mut(|a, b| a.units[0].chars == b.units[0].chars) {
            for some in same_first.chunks_mut(Set::BITS as usize) {
                self.pass(&mut some.iter_mut().collect::<Vec<_>>());
            }
        }
        cuts
    }

    /// One pass over the entries under the first unit the queries share.
    fn pass(&self, queries: &mut [&mut Cut]) {
        let (t, o) = (&self.core.order, &self.order);
        let first = queries[0].units[0].chars.clone();
        let alone = set(queries, |units| units.len() == 1);
        let mapped = self.core.ents.is_mapped();
        // A file's words are as long as their readings (checked at load); a core made from text may hold others, which the reading then decides.
        let of_length: Vec<Set> = (0..=LEN_MOST as usize).map(|n| set(queries, |units| !mapped || units.len().min(LEN_MOST as usize) == n)).collect();
        let settled = set(queries, |units| mapped && units.len() <= 2);
        // For each part: per first syllable, and per second syllable's number plus one (0: none).
        let sets = |sids: &Sids| -> [Vec<Set>; 2] { [takers(queries, sids, 0), std::iter::once(alone).chain(takers(queries, sids, 1)).collect()] };
        let (core, layer) = (sets(&t.res.sids), sets(&o.sids));
        let mut put = |at: u32, hit: &dyn Fn() -> Hit, mut fit: Set, settled: Set| {
            let entry = std::cell::OnceCell::new();
            while fit != 0 {
                let one = fit & fit.wrapping_neg();
                let c = &mut queries[one.trailing_zeros() as usize];
                // From the third syllable on only the reading tells.
                if one & settled != 0 || compat_in(&c.units, c.mode, &self.hsyl_ids(*entry.get_or_init(hit)), |s| self.syl(s)) {
                    c.positions.push(at);
                }
                fit ^= one;
            }
        };
        let mut window = Window::default();
        for s in t.res.sids.starting(&first).filter(|&s| core[0][s] != 0) {
            for place in t.res.sid_at[s]..t.res.sid_at[s + 1] {
                #[cfg(test)]
                LOOKED.with(|c| c.set(c.get() + 1));
                let (length, second) = t.length_and_second(&mut window, place);
                let fit = core[0][s] & core[1][second as usize] & of_length[length];
                if fit != 0 {
                    let pos = t.pos_in(t.bytes(), place);
                    if !self.layer.as_ref().is_some_and(|l| bit(&l.dead_ents, pos)) {
                        put(pos, &|| Hit(self.core.ents.get(pos as usize), false), fit, settled);
                    }
                }
            }
        }
        let Some(l) = &self.layer else { return };
        for s in o.sids.starting(&first).filter(|&s| layer[0][s] != 0) {
            for place in o.sid_at[s] as usize..o.sid_at[s + 1] as usize {
                let fit = layer[0][s] & layer[1][o.second.get(place) as usize];
                if fit != 0 {
                    let pos = o.rx.get(place);
                    put(pos | IN_LAYER, &|| Hit(l.ents.get(pos as usize), true), fit, 0);
                }
            }
        }
    }
}
