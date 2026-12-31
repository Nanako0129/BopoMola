//! Keeps TSF input methods out of a reading field while it has the focus (docs/spec/windows-tip.md §7).
//!
//! On WinUI 3 (`InputSiteWindowClass`), keys are delivered to TSF bypassing classic `GetMessage` `WH_KEYBOARD` hooks, and mutating WinUI 3's own internal
//! `ITfContext` compartments did not stop composition. Instead, this module creates a private `ITfDocumentMgr` whose `ITfContext` sets
//! `GUID_COMPARTMENT_KEYBOARD_DISABLED = 1` (and best-effort `GUID_COMPARTMENT_EMPTYCONTEXT = 1`), and redirects TSF thread focus to it with `ITfThreadMgr::SetFocus`.
//! Every TSF input method (including 善解's `context_usable` in `windows/tip/src/tip.rs`) passes keys through immediately before full-width conversion, spacing,
//! or mode hints, without changing `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` or using a password/PIN `InputScope`.
//!
//! An `ITfThreadMgrEventSink` watches for another `ITfDocumentMgr` taking focus while held. It never calls `SetFocus` synchronously inside `OnSetFocus`; it
//! updates the saved document to restore and calls `wake` (subject to a rolling-window re-assert limit) so the window re-applies on the dispatcher queue after
//! checking that the reading field is still focused. When released or dropped, the previous `ITfDocumentMgr` is restored only if ours still has focus.
//!
//! Of the UI thread only. Any TSF failure is silent and leaves the field to normal input and `PreviewKeyDown`.
use crate::guard;
use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

/// Upper bound on automatic re-assert requests per `REASSERT_WINDOW` to break any `OnSetFocus` ping-pong loop.
const MAX_REASSERTS: u32 = 8;
const REASSERT_WINDOW: Duration = Duration::from_millis(500);

type Wake = extern "C" fn(*mut c_void);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FocusAction {
    Ignore,
    /// Another document took focus while our own `SetFocus` call was on the stack: save it and let the caller wake after `SetFocus` returns.
    RecordOnly,
    /// Another document took focus asynchronously while held: save it and wake the window if allowed by `ReassertGuard`.
    RecordAndWake,
}

fn on_focus_event(held: bool, in_set_focus: bool, is_null: bool, is_disabled_doc: bool) -> FocusAction {
    if !held || is_null || is_disabled_doc {
        FocusAction::Ignore
    } else if in_set_focus {
        FocusAction::RecordOnly
    } else {
        FocusAction::RecordAndWake
    }
}

struct ReassertGuard {
    window_start: Option<Instant>,
    count: u32,
}

impl ReassertGuard {
    const fn new() -> Self {
        Self { window_start: None, count: 0 }
    }

    fn reset(&mut self) {
        self.window_start = None;
        self.count = 0;
    }

    fn allow(&mut self, now: Instant) -> bool {
        if self.window_start.is_none_or(|start| now.saturating_duration_since(start) >= REASSERT_WINDOW) {
            self.window_start = Some(now);
            self.count = 1;
            true
        } else if self.count < MAX_REASSERTS {
            self.count += 1;
            true
        } else {
            false
        }
    }
}

#[cfg(windows)]
mod tsf {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::TextServices::{
        CLSID_TF_ThreadMgr, ITfCompartmentMgr, ITfContext, ITfDocumentMgr, ITfSource, ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
        GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED, TF_POPF_ALL,
    };
    use windows_core::{implement, IUnknown, Interface, Ref, Result, GUID};

    pub(super) fn com_identity_key<T: Interface>(obj: &T) -> usize {
        obj.cast::<IUnknown>().map(|u| u.as_raw() as usize).unwrap_or_else(|_| obj.as_raw() as usize)
    }

    fn set_i32_compartment<T: Interface>(target: &T, guid: &GUID, client_id: u32, value: i32) -> bool {
        // SAFETY: live COM interface and client id on this UI thread.
        unsafe {
            let Ok(cm) = target.cast::<ITfCompartmentMgr>() else { return false };
            let Ok(comp) = cm.GetCompartment(guid) else { return false };
            comp.SetValue(client_id, &VARIANT::from(value)).is_ok()
        }
    }

    struct ActiveMgr {
        mgr: ITfThreadMgr,
        client_id: u32,
    }

    impl Drop for ActiveMgr {
        fn drop(&mut self) {
            // SAFETY: balances `Activate` (or `ActivateEx`) on the same thread.
            let _ = unsafe { self.mgr.Deactivate() };
        }
    }

    struct OwnedDoc(ITfDocumentMgr);

    impl Drop for OwnedDoc {
        fn drop(&mut self) {
            // SAFETY: document manager created by this module; releases all contexts pushed onto it.
            let _ = unsafe { self.0.Pop(TF_POPF_ALL) };
        }
    }

    pub(super) struct SinkState {
        pub(super) active: bool,
        pub(super) in_set_focus: bool,
        pub(super) stole_during_set_focus: bool,
        pub(super) disabled_doc_key: usize,
        pub(super) prev_doc: Option<ITfDocumentMgr>,
        pub(super) prev_doc_key: usize,
        pub(super) wake: Option<(Wake, *mut c_void)>,
        pub(super) guard: ReassertGuard,
    }

    impl SinkState {
        /// Replaces the saved document and returns the previous one so callers drop it outside any `RefCell` borrow.
        #[must_use]
        pub(super) fn set_prev(&mut self, doc: Option<ITfDocumentMgr>, key: usize) -> Option<ITfDocumentMgr> {
            self.prev_doc_key = key;
            std::mem::replace(&mut self.prev_doc, doc)
        }
    }

    #[implement(ITfThreadMgrEventSink)]
    pub(super) struct FocusSink {
        pub(super) state: Rc<RefCell<SinkState>>,
    }

    impl ITfThreadMgrEventSink_Impl for FocusSink_Impl {
        fn OnInitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
            Ok(())
        }

        fn OnUninitDocumentMgr(&self, pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
            guard::run(Ok(()), || {
                // Compute COM identity before borrowing `self.state` and drop any displaced doc after the borrow ends.
                let gone_key = pdim.ok().ok().map(com_identity_key);
                if let Some(key) = gone_key {
                    let old_prev = {
                        let mut s = self.state.borrow_mut();
                        if s.prev_doc.is_some() && s.prev_doc_key == key {
                            s.set_prev(None, 0)
                        } else {
                            None
                        }
                    };
                    drop(old_prev);
                }
                Ok(())
            })
        }

        fn OnSetFocus(&self, pdimfocus: Ref<'_, ITfDocumentMgr>, _pdimprevfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> {
            guard::run(Ok(()), || {
                let new_doc = pdimfocus.ok().ok();
                // Compute COM identity and clone before borrowing `self.state` so no COM call runs under a `RefCell` borrow.
                let new_key = new_doc.map(com_identity_key);
                let new_cloned = new_doc.cloned();
                let (old_prev, wake) = {
                    let mut s = self.state.borrow_mut();
                    let is_disabled = new_key.is_some_and(|k| k == s.disabled_doc_key);
                    match on_focus_event(s.active, s.in_set_focus, new_doc.is_none(), is_disabled) {
                        FocusAction::Ignore => (None, None),
                        FocusAction::RecordOnly => {
                            let old = s.set_prev(new_cloned, new_key.unwrap_or(0));
                            s.stole_during_set_focus = true;
                            (old, None)
                        }
                        FocusAction::RecordAndWake => {
                            let old = s.set_prev(new_cloned, new_key.unwrap_or(0));
                            let wake = if s.guard.allow(Instant::now()) { s.wake } else { None };
                            (old, wake)
                        }
                    }
                };
                drop(old_prev);
                if let Some((wake, ctx)) = wake {
                    wake(ctx);
                }
                Ok(())
            })
        }

        fn OnPushContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
            Ok(())
        }

        fn OnPopContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
            Ok(())
        }
    }

    pub(super) struct Tsf {
        pub(super) sink: ITfThreadMgrEventSink,
        pub(super) sink_state: Rc<RefCell<SinkState>>,
        sink_cookie: Option<u32>,
        held: bool,
        disabled_doc_key: usize,
        // Dropped after `release()` in `Drop::drop` so contexts are popped before `Deactivate`.
        disabled_doc: OwnedDoc,
        active: ActiveMgr,
    }

    impl Tsf {
        pub(super) fn new() -> Option<Tsf> {
            // SAFETY: COM is initialized on the UI thread; `Activate` increments the thread activation count balanced by `ActiveMgr::drop`.
            let (mgr, client_id) = unsafe {
                let mgr: ITfThreadMgr = CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER).ok()?;
                let client_id = mgr.Activate().ok()?;
                (mgr, client_id)
            };
            Self::from_active(ActiveMgr { mgr, client_id })
        }

        #[cfg(test)]
        pub(super) fn from_mgr(mgr: ITfThreadMgr, client_id: u32) -> Option<Tsf> {
            Self::from_active(ActiveMgr { mgr, client_id })
        }

        fn from_active(active: ActiveMgr) -> Option<Tsf> {
            let client_id = active.client_id;
            // SAFETY: live thread manager on this thread.
            let disabled_doc = OwnedDoc(unsafe { active.mgr.CreateDocumentMgr().ok()? });
            let ctx = unsafe {
                let (mut ctx, mut cookie) = (None, 0u32);
                disabled_doc.0.CreateContext(client_id, 0, None::<&IUnknown>, &mut ctx, &mut cookie).ok()?;
                let ctx = ctx?;
                disabled_doc.0.Push(&ctx).ok()?;
                ctx
            };
            if !set_i32_compartment(&ctx, &GUID_COMPARTMENT_KEYBOARD_DISABLED, client_id, 1) {
                return None;
            }
            // Best-effort: TSF may treat `GUID_COMPARTMENT_EMPTYCONTEXT` as read-only for contexts created without a text store,
            // and `KEYBOARD_DISABLED` alone already makes 善解 (`context_usable`) and standard TSF IMEs pass through.
            let _ = set_i32_compartment(&ctx, &GUID_COMPARTMENT_EMPTYCONTEXT, client_id, 1);
            // Best-effort belt-and-suspenders on the document manager itself; ignored if unsupported.
            let _ = set_i32_compartment(&disabled_doc.0, &GUID_COMPARTMENT_KEYBOARD_DISABLED, client_id, 1);

            let disabled_doc_key = com_identity_key(&disabled_doc.0);
            let sink_state = Rc::new(RefCell::new(SinkState {
                active: false,
                in_set_focus: false,
                stole_during_set_focus: false,
                disabled_doc_key,
                prev_doc: None,
                prev_doc_key: 0,
                wake: None,
                guard: ReassertGuard::new(),
            }));
            let sink: ITfThreadMgrEventSink = FocusSink { state: Rc::clone(&sink_state) }.into();
            Some(Tsf { sink, sink_state, sink_cookie: None, held: false, disabled_doc_key, disabled_doc, active })
        }

        fn advise(&mut self) -> bool {
            if self.sink_cookie.is_some() {
                return true;
            }
            // SAFETY: live `ITfThreadMgr` and COM sink; no `RefCell` borrow held.
            let cookie = unsafe {
                let Ok(src) = self.active.mgr.cast::<ITfSource>() else { return false };
                let Ok(unk) = self.sink.cast::<IUnknown>() else { return false };
                src.AdviseSink(&ITfThreadMgrEventSink::IID, &unk).ok()
            };
            self.sink_cookie = cookie;
            cookie.is_some()
        }

        fn unadvise(&mut self) {
            if let Some(cookie) = self.sink_cookie.take() {
                // SAFETY: balances `advise`; no `RefCell` borrow held.
                if let Ok(src) = self.active.mgr.cast::<ITfSource>() {
                    let _ = unsafe { src.UnadviseSink(cookie) };
                }
            }
        }

        pub(super) fn hold(&mut self, wake: Wake, context: *mut c_void) -> bool {
            let fresh = !self.held;
            if !self.advise() {
                self.release();
                return false;
            }
            {
                let mut s = self.sink_state.borrow_mut();
                s.wake = Some((wake, context));
                if fresh {
                    s.guard.reset();
                }
                s.active = true;
            }
            self.held = true;

            // SAFETY: live `ITfThreadMgr`; no `RefCell` borrow held across COM calls.
            let current = unsafe { self.active.mgr.GetFocus().ok() };
            let current_key = current.as_ref().map(com_identity_key);
            if current_key == Some(self.disabled_doc_key) {
                return true;
            }

            let old_prev = {
                let mut s = self.sink_state.borrow_mut();
                let old = if let (Some(doc), Some(key)) = (current, current_key) {
                    s.set_prev(Some(doc), key)
                } else if fresh {
                    s.set_prev(None, 0)
                } else {
                    None
                };
                s.in_set_focus = true;
                s.stole_during_set_focus = false;
                old
            };
            drop(old_prev);

            // SAFETY: live `ITfThreadMgr` and `ITfDocumentMgr`; no `RefCell` borrow held.
            let set_res = unsafe { self.active.mgr.SetFocus(&self.disabled_doc.0) };
            let stole = {
                let mut s = self.sink_state.borrow_mut();
                s.in_set_focus = false;
                s.stole_during_set_focus
            };
            if set_res.is_err() {
                self.release();
                return false;
            }

            // SAFETY: live `ITfThreadMgr`; no `RefCell` borrow held.
            let after = unsafe { self.active.mgr.GetFocus().ok() };
            let after_key = after.as_ref().map(com_identity_key);
            if after_key == Some(self.disabled_doc_key) {
                return true;
            }

            let (old_prev, wake_now) = {
                let mut s = self.sink_state.borrow_mut();
                let old = if let (Some(doc), Some(key)) = (after, after_key) {
                    s.set_prev(Some(doc), key)
                } else {
                    None
                };
                let wake = if (stole || after_key.is_some()) && s.guard.allow(Instant::now()) {
                    s.wake
                } else {
                    None
                };
                (old, wake)
            };
            drop(old_prev);
            if let Some((wake, ctx)) = wake_now {
                wake(ctx);
            }
            false
        }

        pub(super) fn release(&mut self) {
            self.held = false;
            let prev_doc = {
                let mut s = self.sink_state.borrow_mut();
                s.active = false;
                s.in_set_focus = false;
                s.stole_during_set_focus = false;
                s.wake = None;
                s.guard.reset();
                s.prev_doc_key = 0;
                s.prev_doc.take()
            };
            self.unadvise();
            let Some(prev) = prev_doc else { return };
            // SAFETY: restore `prev` only while our disabled document still holds TSF focus.
            let still_ours = unsafe { self.active.mgr.GetFocus().ok() }
                .is_some_and(|cur| com_identity_key(&cur) == self.disabled_doc_key);
            if still_ours {
                let _ = unsafe { self.active.mgr.SetFocus(&prev) };
            }
        }
    }

    impl Drop for Tsf {
        fn drop(&mut self) {
            self.release();
        }
    }
}

#[cfg(not(windows))]
mod tsf {
    use super::*;

    pub(super) struct Tsf;

    impl Tsf {
        pub(super) fn new() -> Option<Tsf> {
            Some(Tsf)
        }

        pub(super) fn hold(&mut self, _wake: Wake, _context: *mut c_void) -> bool {
            true
        }

        pub(super) fn release(&mut self) {}
    }
}

#[derive(Default)]
pub struct SjImePause {
    tsf: Option<tsf::Tsf>,
}

impl SjImePause {
    fn hold(&mut self, wake: Wake, context: *mut c_void) -> bool {
        if self.tsf.is_none() {
            self.tsf = tsf::Tsf::new();
        }
        self.tsf.as_mut().is_some_and(|t| t.hold(wake, context))
    }

    fn release(&mut self) {
        if let Some(t) = self.tsf.as_mut() {
            t.release();
        }
    }
}

impl Drop for SjImePause {
    fn drop(&mut self) {
        self.release();
    }
}

/// # Safety
/// `h` is null or came from `sj_ime_pause_new`, was not freed, and is used on the thread that made it.
unsafe fn with<T: Copy>(h: *mut SjImePause, none: T, f: impl FnOnce(&mut SjImePause) -> T) -> T {
    // SAFETY: caller contract.
    guard::run(none, || unsafe { h.as_mut() }.map_or(none, f))
}

#[no_mangle]
pub extern "C" fn sj_ime_pause_new() -> *mut SjImePause {
    guard::run(ptr::null_mut(), || Box::into_raw(Box::<SjImePause>::default()))
}

/// # Safety
/// `h` is null or came from `sj_ime_pause_new` and is not used again; on the thread that made it, with COM still up.
#[no_mangle]
pub unsafe extern "C" fn sj_ime_pause_free(h: *mut SjImePause) {
    if !h.is_null() {
        // SAFETY: caller contract.
        guard::run((), || drop(unsafe { Box::from_raw(h) }));
    }
}

/// # Safety
/// As `with`. `wake` may be called with `context` on this thread until `h` is released or freed.
#[no_mangle]
pub unsafe extern "C" fn sj_ime_pause_hold(h: *mut SjImePause, wake: Option<Wake>, context: *mut c_void) -> i32 {
    let Some(wake) = wake else { return 0 };
    // SAFETY: caller contract.
    unsafe { with(h, 0, |p| i32::from(p.hold(wake, context))) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_ime_pause_release(h: *mut SjImePause) {
    // SAFETY: caller contract.
    unsafe { with(h, (), SjImePause::release) }
}

#[cfg(test)]
#[path = "ime_pause_tests.rs"]
mod tests;
