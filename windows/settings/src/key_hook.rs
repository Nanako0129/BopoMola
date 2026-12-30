//! The keys of a field for readings, taken before any input method sees them (docs/spec/windows-tip.md §7).
//!
//! Windows gives a key to the input method while `GetMessage` fetches it, so by the time the window has its `WM_KEYDOWN` the key may be part of a composition
//! already. A `WH_KEYBOARD` hook of the thread is called before that. A key it takes is gone: no input method, no `WM_KEYDOWN`, and so no `WM_CHAR` either.
//!
//! The hook runs inside `GetMessage`, where the window must not be touched. It only notes the key and wakes the window, which takes the keys with `next` when it
//! gets to run, or earlier, before it handles a key that was not taken. In that way every key acts in the order in which it was typed.
//!
//! Of the thread of the window only: the hook is one of that thread, and so is what it notes. It exists only while the field has the keyboard.
use crate::guard;
use crate::reading_fill::{key, Mods};
use shanjie_win_proto::reading_keys::Press;
use std::cell::RefCell;
use std::ffi::c_void;

const ROOM: usize = 64;

/// The keys that were taken and not typed yet. They are text of the user (R2): no `Debug`, and a place that is not in use is zero.
struct Taken {
    keys: [u8; ROOM],
    first: usize,
    n: usize,
}

impl Taken {
    const fn new() -> Taken {
        Taken { keys: [0; ROOM], first: 0, n: 0 }
    }

    /// Whether there was room. There always is, unless the window has not run for 64 keys.
    fn push(&mut self, vk: u8) -> bool {
        if self.n == ROOM {
            return false;
        }
        self.keys[(self.first + self.n) % ROOM] = vk;
        self.n += 1;
        true
    }

    fn pop(&mut self) -> Option<u8> {
        if self.n == 0 {
            return None;
        }
        let vk = std::mem::take(&mut self.keys[self.first]);
        self.first = (self.first + 1) % ROOM;
        self.n -= 1;
        Some(vk)
    }

    fn clear(&mut self) {
        while self.pop().is_some() {}
    }
}

/// What the hook does with a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hook {
    /// The key goes on, to the input method and the window.
    Pass,
    /// Nobody else gets it, and nothing comes of it. Shift is down with it, and the input method saw that one: `hook::no_lone_shift`.
    Drop,
    /// Nobody else gets it, and the window types it.
    Type,
}

/// `removed`: the message leaves the queue; one that is only looked at comes again. `down`: pressed, or repeated. A key that goes up types nothing and is
/// nobody's concern.
fn decide(layout: u8, vk: u32, mods: Mods, removed: bool, down: bool) -> Hook {
    if !removed || !down || key(layout, vk, mods, None) == Press::Pass {
        Hook::Pass
    } else if mods.shift {
        Hook::Drop
    } else {
        Hook::Type
    }
}

type Wake = extern "C" fn(*mut c_void);

/// What the hook of this thread works with.
struct Held {
    layout: u8,
    wake: Wake,
    context: *mut c_void,
}

struct State {
    held: Option<Held>,
    taken: Taken,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { held: None, taken: Taken::new() }) };
}

/// Decides about a key and notes it. The window is woken without a borrow, whatever it does then.
fn on_key(vk: u32, mods: Mods, removed: bool, down: bool) -> Hook {
    let (what, wake) = STATE.with_borrow_mut(|s| {
        let Some(held) = &s.held else { return (Hook::Pass, None) };
        let what = decide(held.layout, vk, mods, removed, down);
        let wake = (held.wake, held.context);
        (what, (what == Hook::Type && u8::try_from(vk).is_ok_and(|vk| s.taken.push(vk))).then_some(wake))
    });
    if let Some((wake, context)) = wake {
        wake(context);
    }
    what
}

#[cfg(windows)]
mod hook {
    use super::*;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
        VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetGUIThreadInfo, SetWindowsHookExW, UnhookWindowsHookEx, GUITHREADINFO, GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, HC_ACTION,
        HHOOK, WH_KEYBOARD,
    };

    /// A virtual key that Windows gives to nobody.
    pub(super) const NO_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

    pub(super) fn input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } } }
    }

    /// An input method that goes over to English when Shift is pressed alone saw Shift, but not the key that was dropped. This one tells it that Shift was not
    /// alone; it does nothing else to anyone.
    fn no_lone_shift() {
        // SAFETY: whole structures of the size that is said.
        unsafe { SendInput(&[input(NO_KEY, false), input(NO_KEY, true)], size_of::<INPUT>() as i32) };
    }

    /// The hook sees every key of the thread. While a menu is open (Alt+Space) they are the menu's.
    fn in_menu() -> bool {
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        // SAFETY: a whole structure of the size that is said.
        unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut info) }.is_ok() && info.flags.0 & (GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE).0 != 0
    }

    extern "system" fn proc(code: i32, vk: WPARAM, about: LPARAM) -> LRESULT {
        let what = if code < 0 {
            Hook::Pass
        } else {
            guard::run(Hook::Pass, || {
                if in_menu() {
                    return Hook::Pass;
                }
                // SAFETY: no preconditions.
                let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(k.0)) } < 0;
                let mods = Mods { shift: down(VK_SHIFT), other: [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(down) };
                // Bit 31: the key goes up.
                let what = on_key(vk.0 as u32, mods, code as u32 == HC_ACTION, about.0 & (1 << 31) == 0);
                if what == Hook::Drop {
                    no_lone_shift();
                }
                what
            })
        };
        if what != Hook::Pass {
            return LRESULT(1);
        }
        // SAFETY: the arguments of this very call.
        unsafe { CallNextHookEx(None, code, vk, about) }
    }

    pub(super) struct Hooked(HHOOK);

    impl Hooked {
        /// The hook that was set last is called first, so this one comes before what input methods have set themselves.
        pub(super) fn set() -> Option<Hooked> {
            // SAFETY: `proc` is in this process and the thread is this one, so no module is named.
            unsafe { SetWindowsHookExW(WH_KEYBOARD, Some(proc), None, GetCurrentThreadId()) }.ok().map(Hooked)
        }
    }

    impl Drop for Hooked {
        fn drop(&mut self) {
            // SAFETY: set in `set` and removed once.
            let _ = unsafe { UnhookWindowsHookEx(self.0) };
        }
    }
}

#[cfg(not(windows))]
mod hook {
    pub(super) struct Hooked;

    impl Hooked {
        pub(super) fn set() -> Option<Hooked> {
            Some(Hooked)
        }
    }
}

#[derive(Default)]
pub struct SjKeyHook {
    hooked: Option<hook::Hooked>,
}

impl SjKeyHook {
    fn hold(&mut self, layout: u8, wake: Wake, context: *mut c_void) -> bool {
        STATE.with_borrow_mut(|s| s.held = Some(Held { layout, wake, context }));
        if self.hooked.is_none() {
            self.hooked = hook::Hooked::set();
        }
        if self.hooked.is_none() {
            self.release();
        }
        self.hooked.is_some()
    }

    fn release(&mut self) {
        self.hooked = None;
        STATE.with_borrow_mut(|s| {
            s.held = None;
            s.taken.clear();
        });
    }
}

impl Drop for SjKeyHook {
    fn drop(&mut self) {
        self.release();
    }
}

/// # Safety
/// `h` is null or came from `sj_key_hook_new`, was not freed, and is used on the thread that made it.
unsafe fn with<T: Copy>(h: *mut SjKeyHook, none: T, f: impl FnOnce(&mut SjKeyHook) -> T) -> T {
    // SAFETY: caller contract.
    guard::run(none, || unsafe { h.as_mut() }.map_or(none, f))
}

#[no_mangle]
pub extern "C" fn sj_key_hook_new() -> *mut SjKeyHook {
    guard::run(std::ptr::null_mut(), || Box::into_raw(Box::<SjKeyHook>::default()))
}

/// # Safety
/// `h` is null or came from `sj_key_hook_new` and is not used again; on the thread that made it.
#[no_mangle]
pub unsafe extern "C" fn sj_key_hook_free(h: *mut SjKeyHook) {
    if !h.is_null() {
        // SAFETY: caller contract.
        guard::run((), || drop(unsafe { Box::from_raw(h) }));
    }
}

/// # Safety
/// As `with`. `wake` can be called with `context` on this thread until `h` is released or freed.
#[no_mangle]
pub unsafe extern "C" fn sj_key_hook_hold(h: *mut SjKeyHook, layout: i32, wake: Option<Wake>, context: *mut c_void) -> i32 {
    let (Ok(layout), Some(wake)) = (u8::try_from(layout), wake) else { return 0 };
    // SAFETY: caller contract.
    unsafe { with(h, 0, |k| i32::from(k.hold(layout, wake, context))) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_key_hook_release(h: *mut SjKeyHook) {
    // SAFETY: caller contract.
    unsafe { with(h, (), SjKeyHook::release) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_key_hook_next(h: *mut SjKeyHook) -> u32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |_| STATE.with_borrow_mut(|s| s.taken.pop()).map_or(0, u32::from)) }
}

#[cfg(test)]
#[path = "key_hook_tests.rs"]
mod tests;
