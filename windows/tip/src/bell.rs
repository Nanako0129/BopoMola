//! The doorbell's window (docs/spec/windows-tip.md §5.4): the resident host posts one empty message to it when a background job is done, and the text
//! service asks at once instead of at its next timer tick. One message-only window per thread that waits for something, from the first wait to `Deactivate`.
//!
//! The message says nothing but "now is worth asking", and whoever may post to the App may forge it: everything else is decided by `poll::BellGate` and the
//! poll itself. The timer goes on as before, so a window that cannot be made costs only the time until its next tick.
//!
//! The window has a second message, which this thread posts to itself: "a row is due", when an App ran an edit session late and only the present timer is left
//! to draw what it brought (`tip::draw_rang`). It does what the present timer would do at its next tick, so it does not go through the gate; whoever forges it gets
//! that a little earlier, or nothing. It is a registered one too: a loop of the App that looks at a message's number but not at its window takes no private one of ours for its own.
//!
//! An App's hook may run inside `CreateWindowExW` and `DestroyWindow`: nothing is borrowed around them, and the state is `Copy` values in `Cell`s without a
//! destructor (a thread that ends without `Deactivate` leaves the window to the system).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Once;
use std::time::Instant;

use shanjie_win_proto::ids::IDS;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassWord, GetWindowThreadProcessId, IsWindow, RegisterClassExW, RegisterWindowMessageW, GCW_ATOM,
    HWND_MESSAGE, InSendMessageEx, ISMEX_NOSEND, PostMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_NCDESTROY, WNDCLASSEXW,
};

use crate::poll::{BellGate, Ring};
use crate::{dll, guard};

/// The windows one activation makes at most: a program that forges `WM_NCDESTROY` makes us forget ours, and each forgotten one stays until the thread ends.
const MAX_MADE: u32 = 3;

/// Set before anything else is touched, and for good: `DllCanUnloadNow` says no from then on.
static ATTEMPTED: AtomicBool = AtomicBool::new(false);
static NAMES: Once = Once::new();
/// The registered message and the class's atom; 0 while there is none. 0 is also `WM_NULL`, so it is never compared with.
static MESSAGE: AtomicU32 = AtomicU32::new(0);
/// The registered message for a row that is due; 0 while there is none, and then none is ever posted: the present timer draws.
static ROW: AtomicU32 = AtomicU32::new(0);
/// The registered message for an Excel deferred composition end (WIN-EXCEL-DV-1, #719); 0 while there is none.
static COMMIT: AtomicU32 = AtomicU32::new(0);
static CLASS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Made {
    No,
    /// Creation number n is on its way, or failed: no other is tried until the next activation.
    Failed(u32),
    Window(HWND),
}

thread_local! {
    static MADE: Cell<Made> = const { Cell::new(Made::No) };
    /// The number of the last creation.
    static SERIAL: Cell<u32> = const { Cell::new(0) };
    /// How many this activation has made.
    static COUNT: Cell<u32> = const { Cell::new(0) };
    static GATE: Cell<BellGate> = const { Cell::new(BellGate::new()) };
}
const _: () = assert!(!std::mem::needs_drop::<Cell<Made>>() && !std::mem::needs_drop::<Cell<BellGate>>());

pub fn attempted() -> bool {
    ATTEMPTED.load(Ordering::Acquire)
}

/// Makes this thread's window if it has none. Called for every key and tick that waits, so what there is to do is mostly nothing. Not inside an edit session,
/// and not inside a click on a window of ours: those run with their own DPI awareness, which this window would keep.
pub fn ensure() {
    ATTEMPTED.store(true, Ordering::Release);
    guard::run((), make, || {});
}

fn make() {
    // `DllCanUnloadNow` must already say no when the first class, message or thread-local is touched. In tests only, and in a release build of them too
    // (what CI runs): a failure is a panic, which `ensure` turns into "no window".
    #[cfg(test)]
    {
        assert!(attempted());
        test::TOUCHED.set(true);
    }
    match MADE.get() {
        Made::Window(w) if ours(w) => return,
        Made::Failed(_) => return,
        Made::Window(_) | Made::No => {}
    }
    if COUNT.get() >= MAX_MADE {
        return;
    }
    let n = SERIAL.get().wrapping_add(1);
    SERIAL.set(n);
    COUNT.set(COUNT.get() + 1);
    // Before the creation: a tick that an App's hook runs inside it makes no second one, and a panic or a failure is not tried again at every tick.
    MADE.set(Made::Failed(n));
    if !pin() || !names() {
        return;
    }
    #[cfg(test)]
    test::run_hook(&test::BEFORE);
    // SAFETY: a class of this module, by its atom; no title (R2) and no creation parameter.
    let made = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(CLASS.load(Ordering::Acquire) as usize as *const u16),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(dll::module().into()),
            None,
        )
    };
    #[cfg(test)]
    test::run_hook(&test::AFTER);
    let Ok(w) = made else { return };
    if MADE.get() == Made::Failed(n) {
        MADE.set(Made::Window(w));
    } else {
        // Deactivated inside the creation, perhaps activated again with a window of its own: this one is nobody's.
        // SAFETY: made by this thread just now.
        let _ = unsafe { DestroyWindow(w) };
    }
}

/// Keeps this DLL loaded for good. A thread may end COM without `Deactivate`; the DLL could then go while its window is still posted to.
fn pin() -> bool {
    #[cfg(test)]
    if test::FAILS.get() == test::Fails::Pin {
        return false;
    }
    let mut module = HMODULE::default();
    // SAFETY: the address is one of this module; the handle is not used.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            PCWSTR(wnd_proc as *const () as *const u16),
            &mut module,
        )
    }
    .is_ok()
}

/// Registers the message and the class once in the process; the class stays. Without the message there is nothing to listen to, so no class either.
fn names() -> bool {
    #[cfg(test)]
    if test::FAILS.get() == test::Fails::Message {
        return false;
    }
    NAMES.call_once(|| {
        let name: Vec<u16> = IDS.doorbell.encode_utf16().chain([0]).collect();
        // SAFETY: `name` ends with a zero.
        let message = unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) };
        MESSAGE.store(message, Ordering::Release);
        let row: Vec<u16> = IDS.doorbell.encode_utf16().chain("Row".encode_utf16()).chain([0]).collect();
        // SAFETY: `row` ends with a zero.
        ROW.store(unsafe { RegisterWindowMessageW(PCWSTR(row.as_ptr())) }, Ordering::Release);
        let commit: Vec<u16> = IDS.doorbell.encode_utf16().chain("Commit".encode_utf16()).chain([0]).collect();
        // SAFETY: `commit` ends with a zero.
        COMMIT.store(unsafe { RegisterWindowMessageW(PCWSTR(commit.as_ptr())) }, Ordering::Release);
        CLASS.store(class_for(message, &name), Ordering::Release);
    });
    CLASS.load(Ordering::Acquire) != 0
}

/// The atom of the class whose windows listen to `message`; 0 without a message, or when the class cannot be registered.
fn class_for(message: u32, name: &[u16]) -> u32 {
    if message == 0 {
        return 0;
    }
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: dll::module().into(),
        lpszClassName: PCWSTR(name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `name` ends with a zero and outlives the call; the class is fully initialized.
    u32::from(unsafe { RegisterClassExW(&class) })
}

/// Whether `w` is still the window this thread made. A handle is used again by the system, and a message that says it went can be forged, so neither the
/// value nor the messages are enough.
fn ours(w: HWND) -> bool {
    // SAFETY: plain queries on a handle that may be stale.
    unsafe {
        IsWindow(Some(w)).as_bool()
            && GetWindowThreadProcessId(w, None) == GetCurrentThreadId()
            && u32::from(GetClassWord(w, GCW_ATOM.0)) == CLASS.load(Ordering::Acquire)
    }
}

/// The text service is deactivated: this thread's window goes, and the next activation starts anew.
pub fn destroy() {
    if !attempted() {
        return;
    }
    guard::run(
        (),
        || {
            #[cfg(test)]
            test::TOUCHED.set(true);
            COUNT.set(0);
            // Taken out first: `DestroyWindow` sends messages.
            if let Made::Window(w) = MADE.replace(Made::No) {
                if ours(w) {
                    // SAFETY: this thread's window.
                    let _ = unsafe { DestroyWindow(w) };
                }
            }
        },
        || {},
    );
}

/// Tells this thread's window, if it has one, that a row is due. It makes none, and a failure is no matter: the present timer is set.
pub fn post_draw() {
    if !attempted() {
        return;
    }
    #[cfg(test)]
    test::TOUCHED.set(true);
    let message = ROW.load(Ordering::Acquire);
    if let (true, Made::Window(w)) = (message != 0, MADE.get()) {
        if ours(w) {
            // SAFETY: this thread's window; nothing is in the message.
            let _ = unsafe { PostMessageW(Some(w), message, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// Tells this thread's window, if it has one, to finish an Excel deferred `EndComposition` on the next message-loop
/// turn strictly after `WM_KEYDOWN` returns (WIN-EXCEL-DV-1, #719). Makes no window and touches zero TLS when
/// `!attempted()`. Returns `true` iff `PostMessageW` succeeded; callers must fall back to immediate flush on `false`.
pub fn post_commit() -> bool {
    if !attempted() {
        return false;
    }
    #[cfg(test)]
    test::TOUCHED.set(true);
    let message = COMMIT.load(Ordering::Acquire);
    if let (true, Made::Window(w)) = (message != 0, MADE.get()) {
        if ours(w) {
            // SAFETY: this thread's window; nothing is in the message.
            return unsafe { PostMessageW(Some(w), message, WPARAM(0), LPARAM(0)) }.is_ok();
        }
    }
    false
}

/// Whether the message being handled was sent from another thread, in whichever way: it comes in the middle of whatever call of the App lets it in, where no
/// timer and no posted message would. An App that runs its message loop while it handles such a message has our posted ones turned away too; the timers make up for it.
fn from_another_thread() -> bool {
    // SAFETY: plain query.
    let sent = unsafe { InSendMessageEx(None) } != ISMEX_NOSEND;
    #[cfg(test)]
    test::REFUSED.set(test::REFUSED.get() + u32::from(sent));
    sent
}

/// `BellGate::ring` with this thread's gate.
pub fn gate_ring(armed: Option<bool>, frames: u32, choosing: impl FnOnce() -> bool, now: Instant) -> Ring {
    let mut gate = GATE.get();
    let ring = gate.ring(armed, frames, choosing, now);
    GATE.set(gate);
    ring
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    guard::run(
        LRESULT(0),
        || {
            let message = MESSAGE.load(Ordering::Acquire);
            if message != 0 && msg == message {
                // The parameters are not looked at: anyone may have sent them. The host posts.
                if !from_another_thread() {
                    crate::tip::bell_rang();
                }
                return LRESULT(0);
            }
            let row = ROW.load(Ordering::Acquire);
            if row != 0 && msg == row {
                if !from_another_thread() {
                    crate::tip::draw_rang();
                }
                return LRESULT(0);
            }
            let commit = COMMIT.load(Ordering::Acquire);
            if commit != 0 && msg == commit {
                if !from_another_thread() {
                    crate::tip::commit_rang();
                }
                return LRESULT(0);
            }
            match msg {
                // An App that closes every window of its thread does not mean this one.
                WM_CLOSE => return LRESULT(0),
                WM_NCDESTROY if MADE.get() == Made::Window(hwnd) => MADE.set(Made::No),
                _ => {}
            }
            // SAFETY: the parameters of this call.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        },
        || {},
    )
}

#[cfg(test)]
pub(crate) mod test {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, FindWindowExW, PeekMessageW, MSG, PM_REMOVE};

    #[derive(Clone, Copy, PartialEq)]
    pub enum Fails {
        Nothing,
        Pin,
        Message,
    }
    type Hook = RefCell<Option<Rc<dyn Fn()>>>;
    thread_local! {
        pub static FAILS: Cell<Fails> = const { Cell::new(Fails::Nothing) };
        /// Whether `ensure`, `destroy` or `post_draw` touched this thread's state.
        pub static TOUCHED: Cell<bool> = const { Cell::new(false) };
        /// How many messages were turned away because another thread had sent them.
        pub static REFUSED: Cell<u32> = const { Cell::new(0) };
        /// Run right before and right after `CreateWindowExW`, once, as an App's hook would.
        pub static BEFORE: Hook = const { RefCell::new(None) };
        pub static AFTER: Hook = const { RefCell::new(None) };
    }

    pub fn run_hook(hook: &'static std::thread::LocalKey<Hook>) {
        if let Some(f) = hook.take() {
            f();
        }
    }

    /// The window this thread remembers.
    pub fn window() -> Option<HWND> {
        match MADE.get() {
            Made::Window(w) => Some(w),
            _ => None,
        }
    }

    pub fn message() -> u32 {
        MESSAGE.load(Ordering::Acquire)
    }

    /// The message for a row that is due.
    pub fn row_message() -> u32 {
        ROW.load(Ordering::Acquire)
    }

    /// The message for an Excel deferred composition end.
    pub fn commit_message() -> u32 {
        COMMIT.load(Ordering::Acquire)
    }

    /// Dispatches one queued `Commit` message to `w` alone (returns `true` iff one was in the queue).
    pub fn dispatch_commit(w: HWND) -> bool {
        let message = COMMIT.load(Ordering::Acquire);
        if message == 0 {
            return false;
        }
        let mut msg = MSG::default();
        // SAFETY: a window of this thread.
        unsafe {
            if PeekMessageW(&mut msg, Some(w), message, message, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
                true
            } else {
                false
            }
        }
    }

    pub fn remember(w: HWND) {
        MADE.set(Made::Window(w));
    }

    /// Every window of the doorbell's class that this thread has, remembered or not.
    pub fn windows() -> Vec<HWND> {
        let name: Vec<u16> = IDS.doorbell.encode_utf16().chain([0]).collect();
        for _ in 0..1_000 {
            let (mut all, mut after) = (Vec::new(), None);
            // SAFETY: `name` ends with a zero; plain queries.
            unsafe {
                while let Ok(w) = FindWindowExW(Some(HWND_MESSAGE), after, PCWSTR(name.as_ptr()), PCWSTR::null()) {
                    if GetWindowThreadProcessId(w, None) == GetCurrentThreadId() {
                        all.push(w);
                    }
                    after = Some(w);
                }
                // The walk goes on from the last window. One of another test's thread may be gone by now, and then it ended early.
                if after.is_none_or(|w| IsWindow(Some(w)).as_bool()) {
                    return all;
                }
            }
        }
        panic!("the windows of other threads come and go all the time")
    }

    #[test]
    fn doorbell_no_class_without_a_message() {
        let name: Vec<u16> = "ShanjieBellTestClass".encode_utf16().chain([0]).collect();
        assert_eq!(class_for(0, &name), 0);
        assert_ne!(class_for(0xC123, &name), 0, "with one it is registered, and was not before");
    }

    /// Posts the bell's message to `w` and dispatches it alone: no timer runs here.
    pub fn ring(w: HWND, wparam: usize) {
        let message = MESSAGE.load(Ordering::Acquire);
        let mut msg = MSG::default();
        // SAFETY: a window of this thread.
        unsafe {
            PostMessageW(Some(w), message, WPARAM(wparam), LPARAM(0)).unwrap();
            assert!(PeekMessageW(&mut msg, Some(w), message, message, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
        }
    }
}
