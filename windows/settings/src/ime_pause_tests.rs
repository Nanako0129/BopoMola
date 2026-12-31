use super::*;
use std::cell::Cell;

extern "C" fn count(context: *mut c_void) {
    // SAFETY: every test passes a `Cell<u32>` that lives longer than its handle.
    let n = unsafe { &*context.cast::<Cell<u32>>() };
    n.set(n.get() + 1);
}

fn context(n: &Cell<u32>) -> *mut c_void {
    ptr::from_ref(n).cast_mut().cast()
}

#[test]
fn focus_events_are_routed_without_reentrant_wake() {
    assert_eq!(on_focus_event(false, false, false, false), FocusAction::Ignore);
    assert_eq!(on_focus_event(true, false, true, false), FocusAction::Ignore, "NULL focus does not wake");
    assert_eq!(on_focus_event(true, false, false, true), FocusAction::Ignore, "our own disabled doc does not wake");
    assert_eq!(on_focus_event(true, true, false, false), FocusAction::RecordOnly, "steal inside our SetFocus defers wake");
    assert_eq!(on_focus_event(true, true, true, false), FocusAction::Ignore);
    assert_eq!(on_focus_event(true, true, false, true), FocusAction::Ignore);
    assert_eq!(on_focus_event(true, false, false, false), FocusAction::RecordAndWake, "external doc triggers wake");
}

#[test]
fn reassert_guard_caps_ping_pong_and_recovers() {
    let mut g = ReassertGuard::new();
    let t0 = Instant::now();
    for i in 0..MAX_REASSERTS {
        assert!(g.allow(t0 + Duration::from_millis(u64::from(i))), "re-assert {i}");
    }
    assert!(!g.allow(t0 + Duration::from_millis(20)), "tight loop stopped");
    assert!(!g.allow(t0 + REASSERT_WINDOW - Duration::from_millis(1)), "still inside window");
    assert!(g.allow(t0 + REASSERT_WINDOW), "new window allows again");
    g.reset();
    for _ in 0..MAX_REASSERTS {
        assert!(g.allow(t0 + REASSERT_WINDOW));
    }
    assert!(!g.allow(t0 + REASSERT_WINDOW));
}

#[test]
fn null_pointers_and_missing_callback() {
    let n = Cell::new(0);
    // SAFETY: null is allowed everywhere; `h` is live until freed.
    unsafe {
        assert_eq!(sj_ime_pause_hold(ptr::null_mut(), Some(count), context(&n)), 0);
        sj_ime_pause_release(ptr::null_mut());
        sj_ime_pause_free(ptr::null_mut());

        let h = sj_ime_pause_new();
        assert_eq!(sj_ime_pause_hold(h, None, context(&n)), 0);
        sj_ime_pause_release(h);
        sj_ime_pause_free(h);
    }
    assert_eq!(n.get(), 0);
}

#[cfg(not(windows))]
#[test]
fn hold_release_and_drop_succeed_off_windows() {
    let n = Cell::new(0);
    // SAFETY: `h` is live until freed, and so is `n`.
    unsafe {
        let h = sj_ime_pause_new();
        assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
        assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
        sj_ime_pause_release(h);
        sj_ime_pause_release(h);
        assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
        sj_ime_pause_free(h);
    }
    assert_eq!(n.get(), 0);
}

/// Real Windows `ITfThreadMgr` test: verifies focus redirect to a disabled context (`GUID_COMPARTMENT_KEYBOARD_DISABLED = 1`,
/// best-effort `GUID_COMPARTMENT_EMPTYCONTEXT`), re-assert callback when another document steals focus,
/// and restoring the saved document on release/free without touching documents that already took focus.
#[cfg(windows)]
#[test]
fn redirects_focus_to_disabled_doc_and_restores_previous() {
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::TextServices::{
        CLSID_TF_ThreadMgr, ITfCompartmentMgr, ITfContext, ITfDocumentMgr, ITfThreadMgr, ITfThreadMgrEx,
        GUID_COMPARTMENT_KEYBOARD_DISABLED, TF_POPF_ALL, TF_TMAE_NOACTIVATETIP,
    };
    use windows_core::{BOOL, IUnknown, Interface, GUID};

    // `guard::run` installs a silent panic hook for R2; print the active step on panic so CI failures identify their cause.
    struct StepTrace(&'static str, bool);
    impl Drop for StepTrace {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("redirects_focus_to_disabled_doc_and_restores_previous failed at step: {} (has_thread_focus={})", self.0, self.1);
            }
        }
    }

    fn field(mgr: &ITfThreadMgr, id: u32) -> (ITfDocumentMgr, ITfContext) {
        // SAFETY: live interfaces on this thread.
        unsafe {
            let doc = mgr.CreateDocumentMgr().expect("document manager");
            let (mut ctx, mut cookie) = (None, 0u32);
            doc.CreateContext(id, 0, None::<&IUnknown>, &mut ctx, &mut cookie).expect("context");
            let ctx = ctx.expect("context");
            doc.Push(&ctx).expect("push");
            (doc, ctx)
        }
    }

    fn flag(ctx: &ITfContext, guid: &GUID) -> bool {
        // SAFETY: live interface.
        unsafe {
            ctx.cast::<ITfCompartmentMgr>()
                .ok()
                .and_then(|cm| cm.GetCompartment(guid).ok())
                .and_then(|c| c.GetValue().ok())
                .is_some_and(|v| i32::try_from(&v).is_ok_and(|n| n != 0))
        }
    }

    fn key(doc: &ITfDocumentMgr) -> usize {
        tsf::com_identity_key(doc)
    }

    // SAFETY: COM and TSF are initialized and torn down on this test thread; `h` and `n` stay live until freed.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().expect("COM");
        'tsf: {
            let mgr: ITfThreadMgr = match CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER) {
                Ok(mgr) => mgr,
                Err(e) if e.code() == E_FAIL => {
                    eprintln!("skipped, no TSF in this session");
                    break 'tsf;
                }
                Err(e) => panic!("thread manager: {e:?}"),
            };
            let mut step = StepTrace("activate", false);
            let mut id = 0u32;
            mgr.cast::<ITfThreadMgrEx>().unwrap().ActivateEx(&mut id, TF_TMAE_NOACTIVATETIP).expect("activate");
            let has_thread_focus = mgr.IsThreadFocus().is_ok_and(BOOL::as_bool);
            step.1 = has_thread_focus;
            step.0 = "create_fields";
            let ((doc_a, a), (doc_b, b)) = (field(&mgr, id), field(&mgr, id));
            // Separate activation balanced by `ActiveMgr::drop` inside `sj_ime_pause_free`.
            step.0 = "activate_pause";
            let mut pause_id = 0u32;
            mgr.cast::<ITfThreadMgrEx>().unwrap().ActivateEx(&mut pause_id, TF_TMAE_NOACTIVATETIP).expect("activate pause");
            step.0 = "from_mgr";
            let tsf_mgr = tsf::Tsf::from_mgr(mgr.clone(), pause_id).expect("private disabled doc");
            let sink = tsf_mgr.sink.clone();
            let h = Box::into_raw(Box::new(SjImePause { tsf: Some(tsf_mgr) }));
            let n = Cell::new(0);

            step.0 = "hold_redirect";
            mgr.SetFocus(&doc_a).expect("focus a");
            assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
            let paused_doc = mgr.GetFocus().expect("paused focus");
            let paused_key = key(&paused_doc);
            assert_ne!(paused_key, key(&doc_a), "focus redirected to private doc");
            let paused_ctx = paused_doc.GetTop().expect("paused top context");
            assert!(flag(&paused_ctx, &GUID_COMPARTMENT_KEYBOARD_DISABLED));
            assert!(!flag(&a, &GUID_COMPARTMENT_KEYBOARD_DISABLED), "original context left untouched");
            assert_eq!(n.get(), 0);

            // Idempotent hold.
            step.0 = "idempotent_hold";
            assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
            assert_eq!(n.get(), 0);

            // Another document steals focus: sink fires wake callback once.
            // On headless test threads without foreground window focus (`IsThreadFocus() == FALSE`), TSF updates
            // `GetFocus()` without dispatching `ITfThreadMgrEventSink::OnSetFocus`; drive the advised sink directly there.
            step.0 = "steal_focus_b";
            mgr.SetFocus(&doc_b).expect("steal focus b");
            assert_eq!(key(&mgr.GetFocus().unwrap()), key(&doc_b));
            if !has_thread_focus && n.get() == 0 {
                sink.OnSetFocus(&doc_b, None).expect("sink OnSetFocus doc_b");
            }
            assert_eq!(n.get(), 1, "wake notified on external SetFocus");

            // Re-assert redirects back to our private doc and remembers doc_b to restore.
            step.0 = "reassert_and_release";
            assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
            assert_eq!(key(&mgr.GetFocus().unwrap()), paused_key);
            sj_ime_pause_release(h);
            assert_eq!(key(&mgr.GetFocus().unwrap()), key(&doc_b), "restored latest previous doc");
            assert!(!flag(&b, &GUID_COMPARTMENT_KEYBOARD_DISABLED));

            // Release does not overwrite a document that already took focus.
            step.0 = "release_no_clobber";
            mgr.SetFocus(&doc_a).expect("focus a");
            assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
            mgr.SetFocus(&doc_b).expect("doc_b takes focus");
            sj_ime_pause_release(h);
            assert_eq!(key(&mgr.GetFocus().unwrap()), key(&doc_b), "did not clobber doc_b");

            // Free restores doc_a when still held.
            step.0 = "free_restores_doc_a";
            mgr.SetFocus(&doc_a).expect("focus a");
            assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
            assert_eq!(key(&mgr.GetFocus().unwrap()), paused_key);
            sj_ime_pause_free(h);
            assert_eq!(key(&mgr.GetFocus().unwrap()), key(&doc_a), "free restored previous doc");

            // Drop the caller's last reference to a real doc_c after it becomes prev_doc, then replace it via doc_b taking focus.
            step.0 = "stale_doc_c_replace";
            let mut stale_id = 0u32;
            mgr.cast::<ITfThreadMgrEx>().unwrap().ActivateEx(&mut stale_id, TF_TMAE_NOACTIVATETIP).expect("activate stale");
            let stale_tsf = tsf::Tsf::from_mgr(mgr.clone(), stale_id).expect("private disabled doc");
            let sink = stale_tsf.sink.clone();
            let sink_state = std::rc::Rc::clone(&stale_tsf.sink_state);
            let h = Box::into_raw(Box::new(SjImePause { tsf: Some(stale_tsf) }));
            let (doc_c, _c) = field(&mgr, id);
            let doc_c_key = key(&doc_c);
            mgr.SetFocus(&doc_c).expect("focus c");
            assert_eq!(sj_ime_pause_hold(h, Some(count), context(&n)), 1);
            let _ = doc_c.Pop(TF_POPF_ALL);
            drop(doc_c);
            // Replacing prev_doc when caller released doc_c must not re-enter RefCell borrow.
            // (`Pop(TF_POPF_ALL)` may already have triggered `OnUninitDocumentMgr(doc_c)` and cleared `prev_doc_key` to 0.)
            mgr.SetFocus(&doc_b).expect("doc_b replaces doc_c");
            if !has_thread_focus && sink_state.borrow().prev_doc_key != key(&doc_b) {
                sink.OnSetFocus(&doc_b, None).expect("sink OnSetFocus doc_b replaces doc_c");
            }
            assert_ne!(sink_state.borrow().prev_doc_key, doc_c_key);
            assert_eq!(sink_state.borrow().prev_doc_key, key(&doc_b));
            // OnUninitDocumentMgr clears a matching prev_doc cleanly.
            step.0 = "uninit_doc_b";
            sink.OnUninitDocumentMgr(&doc_b).expect("uninit doc_b");
            assert!(sink_state.borrow().prev_doc.is_none());
            assert_eq!(sink_state.borrow().prev_doc_key, 0);
            step.0 = "free_stale";
            sj_ime_pause_free(h);
            step.0 = "cleanup";

            for doc in [&doc_a, &doc_b] {
                let _ = doc.Pop(TF_POPF_ALL);
            }
            let _ = mgr.Deactivate();
        }
        CoUninitialize();
    }
}

/// Deterministically verifies that dropping the last COM reference to `prev_doc` during `OnUninitDocumentMgr` or `OnSetFocus`
/// happens strictly outside any `RefCell<SinkState>` borrow, even when `Drop` synchronously re-enters `OnUninitDocumentMgr`.
#[cfg(windows)]
#[test]
fn dropping_last_prev_doc_ref_never_reenters_borrow() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::Foundation::E_NOTIMPL;
    use windows::Win32::UI::TextServices::{IEnumTfContexts, ITfContext, ITfDocumentMgr, ITfDocumentMgr_Impl, ITfThreadMgrEventSink};
    use windows_core::{implement, Error, IUnknown, Interface, OutRef, Ref, Result};

    #[implement(ITfDocumentMgr)]
    struct ReentrantDoc {
        sink: ITfThreadMgrEventSink,
        probe_doc: ITfDocumentMgr,
        state: Rc<RefCell<tsf::SinkState>>,
        dropped: Rc<Cell<u32>>,
        borrow_blocked: Rc<Cell<bool>>,
    }

    impl Drop for ReentrantDoc {
        fn drop(&mut self) {
            self.dropped.set(self.dropped.get() + 1);
            if self.state.try_borrow_mut().is_err() {
                self.borrow_blocked.set(true);
                return;
            }
            // Simulate TSF firing `OnUninitDocumentMgr` with a non-null doc synchronously on the last `Release()` so `borrow_mut()` runs re-entrantly.
            // SAFETY: live sink and probe_doc on this test thread.
            let _ = unsafe { self.sink.OnUninitDocumentMgr(&self.probe_doc) };
        }
    }

    impl ITfDocumentMgr_Impl for ReentrantDoc_Impl {
        fn CreateContext(&self, _tidowner: u32, _dwflags: u32, _punk: Ref<'_, IUnknown>, _ppic: OutRef<'_, ITfContext>, _pectextstore: *mut u32) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn Push(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn Pop(&self, _dwflags: u32) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetTop(&self) -> Result<ITfContext> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetBase(&self) -> Result<ITfContext> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumContexts(&self) -> Result<IEnumTfContexts> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    #[implement(ITfDocumentMgr)]
    struct PlainDoc;

    impl ITfDocumentMgr_Impl for PlainDoc_Impl {
        fn CreateContext(&self, _tidowner: u32, _dwflags: u32, _punk: Ref<'_, IUnknown>, _ppic: OutRef<'_, ITfContext>, _pectextstore: *mut u32) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn Push(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn Pop(&self, _dwflags: u32) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetTop(&self) -> Result<ITfContext> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetBase(&self) -> Result<ITfContext> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumContexts(&self) -> Result<IEnumTfContexts> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    let make_sink = || {
        let state = Rc::new(RefCell::new(tsf::SinkState {
            active: true,
            in_set_focus: false,
            stole_during_set_focus: false,
            disabled_doc_key: usize::MAX,
            prev_doc: None,
            prev_doc_key: 0,
            wake: None,
            guard: ReassertGuard::new(),
        }));
        let sink: ITfThreadMgrEventSink = tsf::FocusSink { state: Rc::clone(&state) }.into();
        (sink, state)
    };

    // Case 1a: OnUninitDocumentMgr drops the sole COM reference to prev_doc strictly outside SinkState's RefCell borrow.
    {
        let (sink, state) = make_sink();
        let (dropped, borrow_blocked) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        let trigger_doc: ITfDocumentMgr = PlainDoc.into();
        let probe_doc: ITfDocumentMgr = PlainDoc.into();
        let doc: ITfDocumentMgr = ReentrantDoc {
            sink: sink.clone(),
            probe_doc,
            state: Rc::clone(&state),
            dropped: Rc::clone(&dropped),
            borrow_blocked: Rc::clone(&borrow_blocked),
        }
        .into();
        let trigger_key = tsf::com_identity_key(&trigger_doc);
        let old = state.borrow_mut().set_prev(Some(doc), trigger_key);
        drop(old);
        // SAFETY: live sink and trigger_doc on this test thread.
        unsafe {
            let uninit_res = sink.OnUninitDocumentMgr(&trigger_doc);
            assert!(uninit_res.is_ok());
        }
        assert!(state.borrow().prev_doc.is_none());
        assert_eq!(state.borrow().prev_doc_key, 0);
        assert_eq!(dropped.get(), 1, "last COM ref must drop synchronously during OnUninitDocumentMgr");
        assert!(!borrow_blocked.get(), "prev_doc dropped while SinkState was borrowed in OnUninitDocumentMgr");
    }

    // Case 1b: OnUninitDocumentMgr matches the real doc identity key and releases SinkState's reference without leaking.
    {
        let (sink, state) = make_sink();
        let (dropped, borrow_blocked) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        let probe_doc: ITfDocumentMgr = PlainDoc.into();
        let doc: ITfDocumentMgr = ReentrantDoc {
            sink: sink.clone(),
            probe_doc,
            state: Rc::clone(&state),
            dropped: Rc::clone(&dropped),
            borrow_blocked: Rc::clone(&borrow_blocked),
        }
        .into();
        let doc_key = tsf::com_identity_key(&doc);
        let old = state.borrow_mut().set_prev(Some(doc.clone()), doc_key);
        drop(old);
        // SAFETY: live sink and doc on this test thread.
        unsafe {
            let uninit_res = sink.OnUninitDocumentMgr(&doc);
            assert!(uninit_res.is_ok());
        }
        assert!(state.borrow().prev_doc.is_none());
        assert_eq!(state.borrow().prev_doc_key, 0);
        assert_eq!(dropped.get(), 0);
        drop(doc);
        assert_eq!(dropped.get(), 1);
        assert!(!borrow_blocked.get());
    }

    // Case 2: OnSetFocus (RecordOnly and RecordAndWake) replaces and drops the last ref to prev_doc.
    for in_set_focus in [true, false] {
        let (sink, state) = make_sink();
        state.borrow_mut().in_set_focus = in_set_focus;
        let (dropped, borrow_blocked) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        let probe_doc: ITfDocumentMgr = PlainDoc.into();
        let doc_a: ITfDocumentMgr = ReentrantDoc {
            sink: sink.clone(),
            probe_doc,
            state: Rc::clone(&state),
            dropped: Rc::clone(&dropped),
            borrow_blocked: Rc::clone(&borrow_blocked),
        }
        .into();
        let doc_b: ITfDocumentMgr = PlainDoc.into();
        let doc_a_key = tsf::com_identity_key(&doc_a);
        let doc_b_key = tsf::com_identity_key(&doc_b);
        let old = state.borrow_mut().set_prev(Some(doc_a), doc_a_key);
        drop(old);
        // SAFETY: live sink and doc_b on this test thread.
        unsafe {
            sink.OnSetFocus(&doc_b, None).expect("OnSetFocus");
        }
        assert_eq!(dropped.get(), 1);
        assert!(!borrow_blocked.get(), "prev_doc dropped while SinkState was borrowed in OnSetFocus (in_set_focus={in_set_focus})");
        assert_eq!(state.borrow().prev_doc_key, doc_b_key);
        assert_eq!(state.borrow().stole_during_set_focus, in_set_focus);
    }

    // Sanity: doc pointer equality check via IUnknown works on PlainDoc.
    let p: ITfDocumentMgr = PlainDoc.into();
    assert!(p.cast::<IUnknown>().is_ok());
}
