//! `apply` against the TSF of the running Windows (`msctf.dll`), not a stand-in: which document writes reach the app as
//! `ITfContextOwnerCompositionSink::OnUpdateComposition` is decided there and Microsoft's documentation does not say (issue #552).
//! The context has the default text store and no window, so nothing is shown and no text service is involved. A session without a desktop
//! (SSH) has no TSF: the test says so and ends there; `tip::tests` has the same check on stand-ins for those machines.
use super::*;
use crate::cjk_spacing::LastCharKind;
use std::io::Write;
use std::rc::Rc;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::TextServices::{
    CLSID_TF_ThreadMgr, ITfCompositionSink_Impl, ITfCompositionView, ITfContextOwnerCompositionServices, ITfContextOwnerCompositionSink, ITfContextOwnerCompositionSink_Impl, ITfThreadMgr, ITfThreadMgrEx, TF_POPF_ALL,
    TF_TMAE_NOACTIVATETIP,
};
use windows_core::{Error, IUnknown, Ref, BOOL, HRESULT};

const COMPOSING: u32 = 101;
const ACTIVE: u32 = 202;

/// What the app would read during one `OnUpdateComposition`: the attribute of every UTF-16 unit, or `None` without a range.
type Seen = Option<Vec<i32>>;

#[derive(Default)]
struct Log {
    updates: RefCell<Vec<Seen>>,
    /// The context and the cookie of the edit session that is running: the update comes in the middle of it. (The cookie `CreateContext` gives the
    /// owner reads nothing here; it goes with a text store of the app's own, which this context does not have.)
    session: RefCell<Option<(ITfContext, u32)>>,
    /// Who was told of the end of a composition, in this order.
    ends: RefCell<Vec<&'static str>>,
}

fn attrs(ctx: &ITfContext, ec: u32, range: &ITfRange, units: u32) -> Vec<i32> {
    // SAFETY: live interfaces; `ec` can read `ctx`.
    unsafe {
        let Ok(prop) = ctx.GetProperty(&GUID_PROP_ATTRIBUTE) else { return Vec::new() };
        (0..units)
            .map(|i| {
                let v = sub_range(ec, range, i, 1).and_then(|r| prop.GetValue(ec, &r).ok());
                v.and_then(|v| i32::try_from(&v).ok()).unwrap_or(-1)
            })
            .collect()
    }
}

#[implement(ITfContextOwnerCompositionSink)]
struct Owner(Rc<Log>);

impl ITfContextOwnerCompositionSink_Impl for Owner_Impl {
    fn OnStartComposition(&self, _view: Ref<'_, ITfCompositionView>) -> Result<BOOL> {
        Ok(true.into())
    }
    fn OnUpdateComposition(&self, _view: Ref<'_, ITfCompositionView>, new: Ref<'_, ITfRange>) -> Result<()> {
        let session = self.0.session.borrow().clone();
        let seen = match (new.as_ref(), session) {
            (Some(range), Some((ctx, ec))) => Some(attrs(&ctx, ec, range, 4)),
            (Some(_), None) => Some(Vec::new()),
            (None, _) => None,
        };
        self.0.updates.borrow_mut().push(seen);
        Ok(())
    }
    fn OnEndComposition(&self, _view: Ref<'_, ITfCompositionView>) -> Result<()> {
        self.0.ends.borrow_mut().push("app");
        Ok(())
    }
}

/// The composition's sink. `left_at`: where the service left the caret, for `caret_past_text` when the app ends the composition, the call that
/// `composition_terminated` makes.
#[implement(ITfCompositionSink)]
struct Service {
    ctx: ITfContext,
    left_at: u32,
    log: Rc<Log>,
}

impl ITfCompositionSink_Impl for Service_Impl {
    fn OnCompositionTerminated(&self, ec: u32, composition: Ref<'_, ITfComposition>) -> Result<()> {
        self.log.ends.borrow_mut().push("service");
        // SAFETY: live composition; `ec` can write while the end is announced.
        let range = unsafe { composition.ok()?.GetRange()? };
        caret_past_text(ec, &self.ctx, &range, Some(self.left_at));
        Ok(())
    }
}

fn out(highlight: (u32, u32)) -> Out {
    let preedit: Vec<u16> = "我會說這".encode_utf16().collect();
    Out {
        config_gen: 1,
        ran: true,
        core_error: false,
        took_over: false,
        handled: true,
        pending: false,
        pred_pending: false,
        full_width: false,
        commit: vec![],
        preedit,
        cursor_utf16: 3,
        candidate_selected: -1,
        candidate_first: 0,
        candidate_total: 0,
        candidate_vertical: 0,
        candidate_columns: 0,
        english_run_utf16_start: 0,
        english_run_utf16_len: 0,
        active_span_utf16_start: highlight.0,
        active_span_utf16_len: highlight.1,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        candidate_keys: 0,
        user_word_marking: false,
        user_word_result: 0,
        candidates: vec![],
    }
}

/// A line in the log of a run without `--nocapture` too, which holds back only what the print macros write: a test that was skipped is `ok` like one
/// that passed.
fn say(line: &str) {
    // In one write, or the lines of other tests get in between where stdout and stderr go to one file.
    let _ = std::io::stderr().write_all(format!("doc::tsf_tests: {line}\n").as_bytes());
}

struct Rig {
    ctx: ITfContext,
    tid: u32,
    slot: Rc<CompSlot>,
    log: Rc<Log>,
}

impl Rig {
    /// Runs `job` in one write edit session and returns the updates the app was sent by the time it ended.
    fn session(&self, job: impl FnOnce(u32, &ITfContext, &CompSlot) -> Result<()> + 'static) -> Vec<Seen> {
        self.log.updates.borrow_mut().clear();
        let (ctx, slot, log) = (self.ctx.clone(), self.slot.clone(), self.log.clone());
        request(&self.ctx, self.tid, SYNC_WRITE, move |ec| {
            *log.session.borrow_mut() = Some((ctx.clone(), ec));
            let done = job(ec, &ctx, &slot);
            *log.session.borrow_mut() = None;
            done
        })
        .expect("edit session");
        self.log.updates.borrow().clone()
    }

    fn apply(&self, highlight: (u32, u32), plan: DocEditPlan) -> Vec<Seen> {
        self.apply_left_at(highlight, plan, out(highlight).cursor_utf16)
    }

    fn apply_left_at(&self, highlight: (u32, u32), plan: DocEditPlan, left_at: u32) -> Vec<Seen> {
        let log = self.log.clone();
        self.session(move |ec, ctx, slot| {
            let sink: ITfCompositionSink = Service { ctx: ctx.clone(), left_at, log }.into();
            let atoms = Atoms { composing: COMPOSING, active: ACTIVE };
            let applied = apply(ec, ctx, slot, &sink, atoms, &out(highlight), plan, false, &mut LastCharKind::Unknown).map_err(|e| Error::from_hresult(HRESULT(e.hr as i32)))?;
            assert!(applied, "highlight not applied");
            Ok(())
        })
    }

    /// The text and the attributes of the open composition.
    fn document(&self) -> (String, Vec<i32>) {
        let got = Rc::new(RefCell::new((String::new(), Vec::new())));
        let to = got.clone();
        self.session(move |ec, ctx, slot| {
            let range = {
                let slot = slot.borrow();
                // SAFETY: live composition.
                unsafe { slot.as_ref().expect("composition").composition.GetRange()? }
            };
            let (mut buf, mut n) = ([0u16; 16], 0u32);
            // SAFETY: `buf` and `n` are valid out pointers.
            unsafe { range.Clone()?.GetText(ec, 0, &mut buf, &mut n)? };
            *to.borrow_mut() = (String::from_utf16_lossy(&buf[..n as usize]), attrs(ctx, ec, &range, 4));
            Ok(())
        });
        let r = got.borrow().clone();
        r
    }
}

/// Runs `test` on a composition context of this thread's own; without TSF in the session it says so and runs nothing.
fn on_tsf(test: impl FnOnce(&Rig)) {
    // SAFETY: COM and TSF are set up and torn down on this test's own thread; every interface used is live.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().expect("COM");
        {
            let mgr: ITfThreadMgr = match CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER) {
                Ok(mgr) => mgr,
                Err(e) if e.code() == E_FAIL => {
                    say("skipped, no TSF in this session");
                    CoUninitialize();
                    return;
                }
                Err(e) => panic!("thread manager: {e:?}"),
            };
            let mut tid = 0u32;
            // Without the user's own input method, which could answer the focus or the edits below.
            mgr.cast::<ITfThreadMgrEx>().unwrap().ActivateEx(&mut tid, TF_TMAE_NOACTIVATETIP).expect("activate");
            let doc_mgr = mgr.CreateDocumentMgr().expect("document manager");
            let log = Rc::new(Log::default());
            let owner: ITfContextOwnerCompositionSink = Owner(log.clone()).into();
            let (mut ctx, mut cookie) = (None, 0u32);
            doc_mgr.CreateContext(tid, 0, &owner.cast::<IUnknown>().unwrap(), &mut ctx, &mut cookie).expect("context");
            let ctx = ctx.expect("context");
            doc_mgr.Push(&ctx).expect("push");
            mgr.SetFocus(&doc_mgr).expect("focus");
            let rig = Rig { ctx, tid, slot: Rc::new(RefCell::new(None)), log };

            test(&rig);
            let _ = doc_mgr.Pop(TF_POPF_ALL);
            drop(rig);
            let _ = mgr.Deactivate();
        }
        CoUninitialize();
    }
}

#[test]
fn a_highlight_change_alone_reaches_the_app_with_the_new_attributes() {
    const NONE: DocEditPlan = DocEditPlan { set_text: false, set_attrs: false, set_caret: false };
    const ATTRS: DocEditPlan = DocEditPlan { set_text: false, set_attrs: true, set_caret: false };
    let (c, a) = (COMPOSING as i32, ACTIVE as i32);

    on_tsf(|rig| {
        // `←` before the window opens: the word left of the caret.
        rig.apply((2, 1), DocEditPlan::ALL);
        assert_eq!(rig.document(), ("我會說這".into(), vec![c, c, a, c]));

        // What the DLL did up to 1.3.2: the attributes on their own. The app is told nothing.
        let bare = rig.session(|ec, ctx, slot| {
            let slot = slot.borrow();
            let atoms = Atoms { composing: COMPOSING, active: ACTIVE };
            // SAFETY: live composition and context.
            unsafe {
                let range = slot.as_ref().expect("composition").composition.GetRange()?;
                apply_attrs(ec, ctx, &range, atoms, &out((0, 1))).map(|_| ())
            }
        });
        // Rewriting the same text is announced too (without a range), but it makes the app lay the text out again: `↓` would lose the anchor
        // the candidate window is placed by (WIN-CAND-NOLAYOUT). For comparison only.
        let rewritten = rig.session(|ec, _, slot| {
            let slot = slot.borrow();
            // SAFETY: live composition.
            unsafe { slot.as_ref().expect("composition").composition.GetRange()?.SetText(ec, 0, &out((0, 1)).preedit) }
        });
        say(&format!("OnUpdateComposition: attributes only {bare:?}; same text rewritten {rewritten:?}"));
        rig.apply((2, 1), DocEditPlan::ALL);

        // `↓`: the window opens on the word right of the caret, text and caret unchanged.
        let opened = rig.apply((3, 1), ATTRS);
        say(&format!("OnUpdateComposition: `apply` with a new highlight {opened:?}"));
        assert_eq!(rig.document(), ("我會說這".into(), vec![c, c, c, a]), "text or attributes wrong after the update");
        let idle = rig.apply((3, 1), NONE);
        rig.session(|ec, _, slot| end_composition(ec, &slot.borrow_mut().take().expect("composition")));

        assert_eq!(bare, Vec::<Seen>::new(), "attributes alone already reach the app: `announce_attrs` is not needed");
        assert_eq!(opened.last(), Some(&Some(vec![c, c, c, a])), "the app was not told, or read the old attributes: {opened:?}");
        assert_eq!(idle, Vec::<Seen>::new(), "nothing changed, nothing to announce");
    });
}

/// How many UTF-16 units stand left of the caret, in a document that holds only what these tests typed.
fn caret(rig: &Rig) -> i32 {
    let got = Rc::new(Cell::new(-1));
    let to = got.clone();
    rig.session(move |ec, ctx, _| {
        let mut sel = [TF_SELECTION::default()];
        let mut fetched = 0u32;
        let mut moved = 0i32;
        // SAFETY: valid out pointers; the range that comes back is owned and released with `at`.
        unsafe {
            ctx.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)?;
            let [sel] = sel;
            let at = ManuallyDrop::into_inner(sel.range).expect("selection");
            at.ShiftStart(ec, -100, &mut moved, ptr::null())?;
        }
        to.set(-moved);
        Ok(())
    });
    got.get()
}

/// A Chromium page keeps of a composition that ends only the text up to the caret.
#[test]
fn the_caret_is_after_the_text_when_a_composition_ends() {
    on_tsf(|rig| {
        rig.apply((2, 1), DocEditPlan::ALL); // the caret at 3 of 4
        assert_eq!(caret(rig), 3);
        rig.session(|ec, _, slot| end_composition(ec, &slot.borrow_mut().take().expect("composition")));
        assert_eq!(caret(rig), 4, "ended by this service");

        // Ended by the app: the caret is where this service left it, or somewhere else.
        for (left_at, want) in [(3, 8), (1, 7)] {
            rig.apply_left_at((2, 1), DocEditPlan::ALL, left_at);
            let before = caret(rig);
            rig.log.ends.borrow_mut().clear();
            // SAFETY: live context; no edit session is open, as when a window loses the focus.
            unsafe { rig.ctx.cast::<ITfContextOwnerCompositionServices>().unwrap().TerminateComposition(None) }.expect("terminate");
            let _ = rig.slot.borrow_mut().take();
            say(&format!("the end of a composition by the app was told to {:?}", rig.log.ends.borrow()));
            assert_eq!((before, caret(rig)), (7, want), "left at {left_at}");
            rig.session(|ec, ctx, _| {
                // Back to the four units of the first part, for the next round.
                let mut sel = [TF_SELECTION::default()];
                let mut fetched = 0u32;
                let mut moved = 0i32;
                // SAFETY: valid out pointers.
                unsafe {
                    ctx.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)?;
                    let [sel] = sel;
                    let all = ManuallyDrop::into_inner(sel.range).expect("selection");
                    all.ShiftStart(ec, -100, &mut moved, ptr::null())?;
                    all.ShiftStart(ec, 4, &mut moved, ptr::null())?;
                    all.ShiftEnd(ec, 100, &mut moved, ptr::null())?;
                    all.SetText(ec, 0, &[])
                }
            });
        }
    });
}
