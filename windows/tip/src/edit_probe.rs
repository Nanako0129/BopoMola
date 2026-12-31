//! Event 116 (docs/spec/windows-tip.md §5.8), only in a build with the `timing` feature: who edits the context of an open composition, and
//! what is left of the composition then. A small COM object of its own, because the interface list of `TextService` cannot depend on a feature.
//! It asks yes-or-no questions only and never reads a text, never writes to the document, and changes nothing the text service does.
//!
//! It knows the composition but not the `TextService`: the context holds the sink, so a sink that held the service would keep it alive.
//! `Attached` takes the sink off when it is dropped; `tip.rs` keeps it exactly as long as the layout sink.
use crate::doc::trace;
use crate::guard;
use crate::timing;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfContext, ITfEditRecord, ITfSource, ITfTextEditSink, ITfTextEditSink_Impl, TF_GTP_INCL_TEXT,
};
use windows_core::{implement, IUnknown, Interface, Ref, Result};

struct Watched {
    tid: u32,
    composition: RefCell<Option<ITfComposition>>,
    /// The edits of this text service: how many, and how long the calls took together (µs).
    own: Cell<u32>,
    own_us: Cell<u64>,
}

#[implement(ITfTextEditSink)]
struct EditProbe(Rc<Watched>);

/// Whether text changed; the ranges are counted, not read.
fn text_changed(record: &ITfEditRecord) -> bool {
    let mut first = [None];
    let mut fetched = 0u32;
    // SAFETY: a live record inside `OnEndEdit`; no properties are asked for; both out pointers are live locals.
    unsafe { record.GetTextAndPropertyUpdates(TF_GTP_INCL_TEXT, &[]).and_then(|ranges| ranges.Next(&mut first, &mut fetched)) }.is_ok() && fetched > 0
}

impl Watched {
    fn end_edit(&self, ctx: Option<&ITfContext>, ec: u32, record: Option<&ITfEditRecord>) {
        let t0 = timing::now_us();
        // SAFETY: a live context inside its own callback. When it cannot be asked, the edit counts as ours: only what is known to be
        // someone else's has a line.
        let own = ctx.and_then(|c| unsafe { c.InWriteSession(self.tid) }.ok()).is_none_or(|own| own.as_bool());
        if own {
            self.own.set(self.own.get().saturating_add(1));
            self.own_us.set(self.own_us.get().saturating_add(timing::now_us().saturating_sub(t0)));
            return;
        }
        let composition = self.composition.borrow().clone();
        // SAFETY: live interfaces; `ec` may read the context. A composition that has ended has no range.
        let range = composition.and_then(|c| unsafe { c.GetRange() }.ok());
        let seen = timing::EndEdit {
            // SAFETY: a live record.
            selection_changed: record.is_some_and(|r| unsafe { r.GetSelectionStatus() }.is_ok_and(|b| b.as_bool())),
            text_changed: record.is_some_and(text_changed),
            composing: range.is_some(),
            // SAFETY: as above.
            comp_empty: range.is_some_and(|r| unsafe { r.IsEmpty(ec) }.is_ok_and(|b| b.as_bool())),
            in_key: trace::in_key(),
            us: timing::now_us().saturating_sub(t0),
            ..Default::default()
        };
        trace::emit(timing::EV_END_EDIT, t0, seen.pack());
    }
}

impl ITfTextEditSink_Impl for EditProbe_Impl {
    fn OnEndEdit(&self, pic: Ref<'_, ITfContext>, ecreadonly: u32, peditrecord: Ref<'_, ITfEditRecord>) -> Result<()> {
        // Not `guard::com`: a failure to measure must not reset the connection to the host.
        guard::com_run(
            || {
                self.0.end_edit(pic.as_ref(), ecreadonly, peditrecord.as_ref());
                Ok(())
            },
            || {},
        )
    }
}

/// The probe on the context of a composition; dropping it takes the sink off and writes the count of our own edits.
pub struct Attached {
    source: ITfSource,
    cookie: u32,
    watched: Rc<Watched>,
}

impl Attached {
    /// `None`: the context takes no such sink, and nothing is measured there. No `RefCell` borrow may be held: `AdviseSink` may call back.
    pub fn attach(ctx: &ITfContext, tid: u32, composition: &ITfComposition) -> Option<Self> {
        let source: ITfSource = ctx.cast().ok()?;
        let watched = Rc::new(Watched { tid, composition: RefCell::new(Some(composition.clone())), own: Cell::new(0), own_us: Cell::new(0) });
        let sink: ITfTextEditSink = EditProbe(watched.clone()).into();
        let sink: IUnknown = sink.cast().ok()?;
        // SAFETY: a live source and a live sink of the interface named.
        let cookie = unsafe { source.AdviseSink(&ITfTextEditSink::IID, &sink) }.ok()?;
        Some(Self { source, cookie, watched })
    }

    /// The next composition in the same context. Returns the last one, for the caller to let go of when nothing is borrowed.
    #[must_use]
    pub fn follow(&self, composition: &ITfComposition) -> Option<ITfComposition> {
        self.watched.composition.replace(Some(composition.clone()))
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        // SAFETY: the source and the cookie of `attach`, given back once.
        unsafe {
            let _ = self.source.UnadviseSink(self.cookie);
        }
        // Even if someone keeps the sink, it keeps no composition.
        let old = self.watched.composition.take();
        drop(old);
        let own_count = self.watched.own.get();
        if own_count != 0 {
            let all = timing::EndEdit { own: true, own_count, us: self.watched.own_us.get(), ..Default::default() };
            trace::emit(timing::EV_END_EDIT, timing::now_us(), all.pack());
        }
    }
}
