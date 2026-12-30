//! Keeps the input method out of a field for readings while it has the focus (docs/spec/windows-tip.md §7): `GUID_COMPARTMENT_KEYBOARD_DISABLED` on the TSF
//! context of that field. An input method leaves the keys of such a context alone (善解: `context_usable` in `windows/tip/src/tip.rs`), so they come to the
//! window as they are. No `InputScope` is used for it: those of passwords would make the field a private one to every input method.
//!
//! Of the thread of the window only. Whatever TSF refuses leaves the input method as it was, and the window works on.
use crate::guard;
use std::ptr;
use windows::core::Interface;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::TextServices::{CLSID_TF_ThreadMgr, ITfCompartment, ITfCompartmentMgr, ITfContext, ITfThreadMgr, GUID_COMPARTMENT_KEYBOARD_DISABLED};

/// The thread manager of this thread, which the text fields use too, and the number that changes made here go by.
struct Tsf {
    mgr: ITfThreadMgr,
    id: u32,
}

impl Tsf {
    fn new() -> Option<Tsf> {
        // SAFETY: COM is up on the thread of the window; a thread that is active already is only counted once more, until `drop`.
        unsafe {
            let mgr: ITfThreadMgr = CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER).ok()?;
            let id = mgr.Activate().ok()?;
            Some(Tsf { mgr, id })
        }
    }

    /// The context that the keys go to now.
    fn focus(&self) -> Option<ITfContext> {
        // SAFETY: live interfaces. No focus is an error or no object, both `None`.
        unsafe { self.mgr.GetFocus().ok()?.GetTop().ok() }
    }
}

impl Drop for Tsf {
    fn drop(&mut self) {
        // SAFETY: balances `Activate` in `new`.
        let _ = unsafe { self.mgr.Deactivate() };
    }
}

fn switch(ctx: &ITfContext) -> Option<ITfCompartment> {
    // SAFETY: live interfaces.
    unsafe { ctx.cast::<ITfCompartmentMgr>().ok()?.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED).ok() }
}

fn is_off(switch: &ITfCompartment) -> bool {
    // SAFETY: live interface. A compartment that was never set is empty, and no number.
    unsafe { switch.GetValue() }.is_ok_and(|v| i32::try_from(&v).is_ok_and(|n| n != 0))
}

#[derive(Default)]
pub struct SjImePause {
    tsf: Option<Tsf>,
    /// The context that was switched off here, and has to be switched on again.
    held: Option<ITfContext>,
}

impl SjImePause {
    /// Switches the input method off where the focus is, and on again where it was switched off before. Again for the same field: nothing.
    fn hold(&mut self) -> bool {
        if self.tsf.is_none() {
            self.tsf = Tsf::new();
        }
        let Some(ctx) = self.tsf.as_ref().and_then(Tsf::focus) else {
            self.release();
            return false;
        };
        if self.held.as_ref() == Some(&ctx) {
            return true;
        }
        self.release();
        let (Some(tsf), Some(switch)) = (&self.tsf, switch(&ctx)) else { return false };
        if is_off(&switch) {
            return true; // not by us: whoever did it switches it on again
        }
        // SAFETY: live interface and value.
        let off = unsafe { switch.SetValue(tsf.id, &VARIANT::from(1i32)) }.is_ok();
        if off {
            self.held = Some(ctx);
        }
        off
    }

    fn release(&mut self) {
        if let (Some(ctx), Some(tsf)) = (self.held.take(), &self.tsf) {
            if let Some(switch) = switch(&ctx) {
                // SAFETY: live interface and value.
                let _ = unsafe { switch.SetValue(tsf.id, &VARIANT::from(0i32)) };
            }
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
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_ime_pause_hold(h: *mut SjImePause) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |p| i32::from(p.hold())) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_ime_pause_release(h: *mut SjImePause) {
    // SAFETY: caller contract.
    unsafe { with(h, (), SjImePause::release) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::IUnknown;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::TextServices::{ITfDocumentMgr, ITfThreadMgrEx, TF_POPF_ALL, TF_TMAE_NOACTIVATETIP};

    /// A field with a TSF context of its own.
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

    fn off(ctx: &ITfContext) -> bool {
        is_off(&switch(ctx).expect("compartment"))
    }

    /// With the thread manager of Windows itself; without TSF in the session it says so and looks at nothing.
    #[test]
    fn the_input_method_is_off_only_where_the_focus_is_and_only_while_it_is_held() {
        // SAFETY: COM and TSF are set up and torn down on this test's own thread; every interface used is live, and `h` is until it is freed.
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
                let mut id = 0u32;
                mgr.cast::<ITfThreadMgrEx>().unwrap().ActivateEx(&mut id, TF_TMAE_NOACTIVATETIP).expect("activate");
                let ((doc_a, a), (doc_b, b)) = (field(&mgr, id), field(&mgr, id));

                let h = sj_ime_pause_new();
                sj_ime_pause_release(h);
                mgr.SetFocus(&doc_a).expect("focus");
                assert!(!off(&a) && sj_ime_pause_hold(h) == 1 && sj_ime_pause_hold(h) == 1);
                assert!(off(&a) && !off(&b));
                sj_ime_pause_release(h);
                sj_ime_pause_release(h);
                assert!(!off(&a), "the field was left");

                // The focus went on without a word in between.
                sj_ime_pause_hold(h);
                mgr.SetFocus(&doc_b).expect("focus");
                assert_eq!(sj_ime_pause_hold(h), 1);
                assert!(!off(&a) && off(&b));

                // What someone else has switched off stays off.
                let other = switch(&a).unwrap();
                other.SetValue(id, &VARIANT::from(1i32)).expect("set");
                mgr.SetFocus(&doc_a).expect("focus");
                assert_eq!(sj_ime_pause_hold(h), 1);
                sj_ime_pause_release(h);
                assert!(off(&a) && !off(&b));
                other.SetValue(id, &VARIANT::from(0i32)).expect("set");

                // The window closes with the focus in the field.
                sj_ime_pause_hold(h);
                assert!(off(&a));
                sj_ime_pause_free(h);
                assert!(!off(&a));

                for doc in [&doc_a, &doc_b] {
                    let _ = doc.Pop(TF_POPF_ALL);
                }
                let _ = mgr.Deactivate();
            }
            CoUninitialize();
        }
    }

    #[test]
    fn null_pointers() {
        // SAFETY: null is allowed everywhere.
        unsafe {
            assert_eq!(sj_ime_pause_hold(ptr::null_mut()), 0);
            sj_ime_pause_release(ptr::null_mut());
            sj_ime_pause_free(ptr::null_mut());
        }
    }
}
