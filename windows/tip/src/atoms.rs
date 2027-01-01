//! The atoms of the two display attributes (docs/spec/windows-tip.md §3.5, §3.10): where they come from when the text service is activated, and which
//! attribute writes are left when there is none. An atom of 0 (`TF_INVALID_GUIDATOM`) means "not registered": the text is composed without that
//! attribute, and nothing else changes.
//!
//! The order of the steps and the choice of the writes are plain functions, built and tested on every platform; only `register` and what it calls is
//! Windows.
#![cfg_attr(not(windows), allow(dead_code))]

use crate::timing::atom_step;
use std::result::Result;

/// The two `TfGuidAtom`s registered for our composition display attributes (WIN-W8 §1.5); 0 for one that could not be registered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Atoms {
    /// Dashed underline (`DISPLAY_ATTR_COMPOSING`) applied to the entire composition.
    pub composing: u32,
    /// Solid underline + system highlight (`DISPLAY_ATTR_ACTIVE`) applied to the active word/span or open English run.
    pub active: u32,
}

/// What `doc::apply_attrs` writes to `GUID_PROP_ATTRIBUTE` of the composition. The values are never 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttrWrites {
    /// The value for the whole composition. `None`: there is no underline, so what is there is cleared. Without that, a highlight that moves would
    /// leave its old place marked, which the underline written over it takes care of otherwise.
    pub whole: Option<i32>,
    /// The value for the highlight and its `(start, len)`, written after `whole`.
    pub highlight: Option<(i32, (u32, u32))>,
}

impl Atoms {
    /// The writes for a composition with this highlight. `None`: neither attribute is registered, and the property is not touched at all.
    pub fn writes(self, highlight: Option<(u32, u32)>) -> Option<AttrWrites> {
        let value = |atom: u32| (atom != 0).then_some(atom as i32);
        let (whole, active) = (value(self.composing), value(self.active));
        (whole.is_some() || active.is_some()).then(|| AttrWrites { whole, highlight: active.zip(highlight) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attribute {
    Composing,
    Active,
}

/// Gets a category manager from `exported`, which needs no COM, or else from `com`, and registers both attributes with it. Nothing here is an error for
/// the caller: a user can type without the underline, but not when `ActivateEx` fails. `failed` hears the step (`timing::atom_step`) and the `HRESULT`.
pub(crate) fn register_display_atoms<M>(
    exported: impl FnOnce() -> Option<M>,
    com: impl FnOnce() -> Result<M, u32>,
    register: impl Fn(&M, Attribute) -> Result<u32, u32>,
    mut failed: impl FnMut(u64, u32),
) -> Atoms {
    let mgr = match exported().map_or_else(com, Ok) {
        Ok(mgr) => mgr,
        Err(hr) => {
            failed(atom_step::CATEGORY_MGR, hr);
            return Atoms::default();
        }
    };
    let mut atom = |attribute, step| {
        register(&mgr, attribute).unwrap_or_else(|hr| {
            failed(step, hr);
            0
        })
    };
    Atoms { composing: atom(Attribute::Composing, atom_step::COMPOSING), active: atom(Attribute::Active, atom_step::ACTIVE) }
}

#[cfg(windows)]
pub(crate) use win::register;

#[cfg(windows)]
mod win {
    use super::{register_display_atoms, Atoms, Attribute};
    use crate::guids::{DISPLAY_ATTR_ACTIVE, DISPLAY_ATTR_COMPOSING};
    use crate::timing;
    use std::ffi::c_void;
    use windows::core::{s, w};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::UI::TextServices::{CLSID_TF_CategoryMgr, ITfCategoryMgr};
    use windows_core::{Error, Interface, HRESULT};

    /// `HRESULT TF_CreateCategoryMgr(ITfCategoryMgr **ppcat)`.
    type CreateCategoryMgr = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;

    /// Registers the display attributes of this text service for the process (`ActivateEx`).
    pub(crate) fn register() -> Atoms {
        let code = |e: Error| e.code().0 as u32;
        register_display_atoms(
            exported_category_mgr,
            // SAFETY: a plain COM call; on a thread without COM it fails with `CO_E_NOTINITIALIZED`.
            || unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) }.map_err(code),
            |mgr: &ITfCategoryMgr, attribute| {
                let guid = match attribute {
                    Attribute::Composing => &DISPLAY_ATTR_COMPOSING,
                    Attribute::Active => &DISPLAY_ATTR_ACTIVE,
                };
                // SAFETY: a live interface and a static GUID.
                unsafe { mgr.RegisterGUID(guid) }.map_err(code)
            },
            |step, hr| timing::record(timing::EV_DISPLAY_ATOM_FAILED, step, u64::from(hr)),
        )
    }

    /// The category manager from `msctf.dll`'s own export, for apps that never initialized COM on this thread. TSF is calling us, so the DLL is in the
    /// process and stays there during the call: it is looked up, never loaded, and our import table does not name it.
    fn exported_category_mgr() -> Option<ITfCategoryMgr> {
        // SAFETY: the export has the signature of `CreateCategoryMgr` (msctf.h).
        unsafe {
            let msctf = GetModuleHandleW(w!("msctf.dll")).ok()?;
            let create = GetProcAddress(msctf, s!("TF_CreateCategoryMgr"))?;
            created_by(std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateCategoryMgr>(create))
        }
    }

    /// Calls `create` and takes over the reference it hands out: `from_raw` adds none, and dropping the interface releases it.
    ///
    /// # Safety
    /// On success `create` stores null or an `ITfCategoryMgr` with a reference for the caller.
    unsafe fn created_by(create: CreateCategoryMgr) -> Option<ITfCategoryMgr> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: a valid out pointer; the caller's contract for what comes back.
        unsafe {
            let hr = create(&mut raw);
            (hr.is_ok() && !raw.is_null()).then(|| ITfCategoryMgr::from_raw(raw))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;
        use windows::Win32::Foundation::{E_FAIL, S_OK};
        use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

        /// A pointer is taken over only from a call that succeeded and gave one.
        #[test]
        fn only_a_manager_that_was_handed_out_is_adopted() {
            unsafe extern "system" fn failed_with_a_pointer(out: *mut *mut c_void) -> HRESULT {
                // SAFETY: `created_by` passes a valid out pointer. What is stored is no object: adopting it would crash on release.
                unsafe { *out = std::ptr::dangling_mut::<usize>().cast() };
                E_FAIL
            }
            unsafe extern "system" fn succeeded_with_nothing(_out: *mut *mut c_void) -> HRESULT {
                S_OK
            }
            // SAFETY: neither hands out an object on success.
            unsafe {
                assert!(created_by(failed_with_a_pointer).is_none());
                assert!(created_by(succeeded_with_nothing).is_none());
            }
        }

        /// The system's own export, on a thread that never initialized COM. Where the session has no TSF it may refuse, as `doc::tsf_tests` is refused
        /// there: the test says so and does not fail.
        #[test]
        fn the_systems_export_registers_atoms_on_a_thread_without_com() {
            // SAFETY: a system DLL from System32; the test process has no TSF of its own that would have loaded it. It stays loaded.
            unsafe { LoadLibraryExW(w!("msctf.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.expect("msctf.dll");
            let line = std::thread::spawn(|| {
                // Twice: one release too many on the first would show on the second.
                let (Some(first), Some(second)) = (exported_category_mgr(), exported_category_mgr()) else {
                    return "skipped, no category manager in this session".to_owned();
                };
                drop(first);
                // SAFETY: a live interface and static GUIDs.
                let got = unsafe { [second.RegisterGUID(&DISPLAY_ATTR_COMPOSING), second.RegisterGUID(&DISPLAY_ATTR_ACTIVE)] };
                match got {
                    [Ok(composing), Ok(active)] => {
                        assert!(composing != 0 && active != 0 && composing != active, "{composing} {active}");
                        assert_eq!(register(), Atoms { composing, active }, "the same GUIDs have the same atoms");
                        "atoms registered without COM".to_owned()
                    }
                    refused => format!("skipped, no atoms in this session: {refused:?}"),
                }
            })
            .join()
            .expect("thread");
            let _ = std::io::stderr().write_all(format!("atoms::win::tests: {line}\n").as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const CO_E_NOTINITIALIZED: u32 = 0x8004_01F0;
    const E_FAIL: u32 = 0x8000_4005;

    /// Runs the registration with a manager called "exported" or "com": the atoms, which managers were asked for, who registered, and what was reported.
    #[allow(clippy::type_complexity)]
    fn run(exported: bool, com: Result<(), u32>, composing: Result<u32, u32>, active: Result<u32, u32>) -> (Atoms, bool, Vec<(&'static str, Attribute)>, Vec<(u64, u32)>) {
        let (com_asked, calls, mut failures) = (Cell::new(false), RefCell::new(Vec::new()), Vec::new());
        let atoms = register_display_atoms(
            || exported.then_some("exported"),
            || {
                com_asked.set(true);
                com.map(|()| "com")
            },
            |mgr, attribute| {
                calls.borrow_mut().push((*mgr, attribute));
                match attribute {
                    Attribute::Composing => composing,
                    Attribute::Active => active,
                }
            },
            |step, hr| failures.push((step, hr)),
        );
        (atoms, com_asked.get(), calls.into_inner(), failures)
    }

    #[test]
    fn the_export_is_enough_and_com_is_not_asked() {
        let (atoms, com_asked, calls, failures) = run(true, Err(CO_E_NOTINITIALIZED), Ok(7), Ok(8));
        assert_eq!(atoms, Atoms { composing: 7, active: 8 });
        assert!(!com_asked);
        assert_eq!(calls, [("exported", Attribute::Composing), ("exported", Attribute::Active)]);
        assert!(failures.is_empty());
    }

    #[test]
    fn com_is_asked_when_the_export_gives_nothing() {
        let (atoms, com_asked, calls, failures) = run(false, Ok(()), Ok(7), Ok(8));
        assert_eq!(atoms, Atoms { composing: 7, active: 8 });
        assert!(com_asked);
        assert_eq!(calls, [("com", Attribute::Composing), ("com", Attribute::Active)]);
        assert!(failures.is_empty(), "the service has its atoms: nothing to report");
    }

    /// An app without COM and a system without the export: no atoms, one line in the timing file, and no error that `ActivateEx` could pass on.
    #[test]
    fn without_any_manager_there_are_no_atoms_and_the_hresult_is_reported() {
        let (atoms, com_asked, calls, failures) = run(false, Err(CO_E_NOTINITIALIZED), Ok(7), Ok(8));
        assert_eq!(atoms, Atoms { composing: 0, active: 0 });
        assert!(com_asked && calls.is_empty());
        assert_eq!(failures, [(atom_step::CATEGORY_MGR, CO_E_NOTINITIALIZED)]);
    }

    #[test]
    fn one_refused_attribute_does_not_take_the_other_with_it() {
        let (atoms, _, calls, failures) = run(true, Ok(()), Err(E_FAIL), Ok(8));
        assert_eq!((atoms, calls.len()), (Atoms { composing: 0, active: 8 }, 2));
        assert_eq!(failures, [(atom_step::COMPOSING, E_FAIL)]);

        let (atoms, com_asked, _, failures) = run(true, Ok(()), Ok(7), Err(E_FAIL));
        assert_eq!((atoms, com_asked), (Atoms { composing: 7, active: 0 }, false));
        assert_eq!(failures, [(atom_step::ACTIVE, E_FAIL)]);

        let (atoms, _, _, failures) = run(true, Ok(()), Err(E_FAIL), Err(CO_E_NOTINITIALIZED));
        assert_eq!(atoms, Atoms::default());
        assert_eq!(failures, [(atom_step::COMPOSING, E_FAIL), (atom_step::ACTIVE, CO_E_NOTINITIALIZED)]);
    }

    #[test]
    fn an_atom_of_zero_is_never_written() {
        let span = Some((2, 1));
        let writes = |composing, active, highlight| Atoms { composing, active }.writes(highlight);
        // Neither: the property is left alone, whatever the highlight.
        assert_eq!(writes(0, 0, span), None);
        assert_eq!(writes(0, 0, None), None);
        // Only the highlight: it is the one value written, after the old one is cleared.
        assert_eq!(writes(0, 8, span), Some(AttrWrites { whole: None, highlight: Some((8, (2, 1))) }));
        assert_eq!(writes(0, 8, None), Some(AttrWrites { whole: None, highlight: None }));
        // The underline, with and without the highlight.
        assert_eq!(writes(7, 8, span), Some(AttrWrites { whole: Some(7), highlight: Some((8, (2, 1))) }));
        assert_eq!(writes(7, 8, None), Some(AttrWrites { whole: Some(7), highlight: None }));
        assert_eq!(writes(7, 0, span), Some(AttrWrites { whole: Some(7), highlight: None }));
    }
}
