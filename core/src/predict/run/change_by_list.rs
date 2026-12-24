//! `ChangeSums` the way it was first written, kept for the unit tests: a list of every word's part, sorted by unit, and each unit added up over all classes.
//! Every `LayerOrder::build` of a unit test works its sums out this way too, and the two must agree to the bit.
use super::*;
use std::cell::Cell;

/// A word joins or leaves the sums of a unit: (unit, whether it joins, its back-off terms, its class term).
pub(super) type Join = (u32, bool, [f64; 2], Option<(usize, f64)>);

/// `joins` by unit, those of one unit in the order they are to be added; the units from `finished` on are the syllables.
fn of(joins: &[Join], finished: u32, slots: usize) -> Change {
    let by_unit = || joins.chunk_by(|a, b| a.0 == b.0);
    let n = by_unit().count();
    let open = by_unit().take_while(|c| c[0].0 < finished).count();
    let (mut units, mut delta, mut off, mut gone) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n + 1), Vec::with_capacity(n - open));
    let (mut class, mut emit, mut gone_emit) = (Vec::new(), Vec::new(), Vec::new());
    off.push(0);
    let mut dense = vec![(0.0, 0.0); slots];
    for of in by_unit() {
        let (mut d, mut g) = (PrefixTabHead::default(), PrefixTabHead::default());
        dense.fill((0.0, 0.0));
        for &(_, plus, pb, c) in of {
            d.put(plus, pb, c, &mut |cw, x| dense[cw].0 += x);
            if !plus {
                g.put(true, pb, c, &mut |cw, x| dense[cw].1 += x);
            }
        }
        let done = of[0].0 >= finished;
        (units.push(of[0].0), delta.push(d));
        for (cw, x) in dense.iter().enumerate().filter(|(_, x)| x.0 != 0.0 || done && x.1 != 0.0) {
            (class.push(cw as u16), emit.push(x.0));
            if done {
                gone_emit.push(x.1);
            }
        }
        if done {
            gone.push(g);
        }
        off.push(class.len() as u32);
    }
    Change { units: units.into(), delta: delta.into(), off: off.into(), class: class.into(), emit: emit.into(), open, gone: gone.into(), gone_emit: gone_emit.into() }
}

thread_local! {
    /// What this thread's `check`s compared: the units, the classes, and of those the ones a word was taken from.
    static SEEN: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
}

pub(super) fn check(mut joins: Vec<Join>, finished: u32, slots: usize, got: &Change) {
    joins.sort_by_key(|j| j.0);
    let want = of(&joins, finished, slots);
    let heads = |v: &[PrefixTabHead]| v.iter().map(|h| h.to_le()).collect::<Vec<_>>();
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert!(got.units == want.units && got.off == want.off && got.class == want.class && got.open == want.open, "units and classes");
    assert!(heads(&got.delta) == heads(&want.delta) && heads(&got.gone) == heads(&want.gone), "sums");
    assert!(bits(&got.emit) == bits(&want.emit) && bits(&got.gone_emit) == bits(&want.gone_emit), "class sums");
    let gone = got.gone_emit.iter().filter(|x| **x != 0.0).count();
    SEEN.with(|s| s.set([s.get()[0] + got.units.len(), s.get()[1] + got.class.len(), s.get()[2] + gone]));
}

pub(crate) fn seen() -> [usize; 3] {
    SEEN.with(Cell::get)
}
