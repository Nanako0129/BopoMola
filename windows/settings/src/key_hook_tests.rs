use super::*;
use std::cell::Cell;
use std::ptr;

const NONE: Mods = Mods { shift: false, other: false };
const SHIFT: Mods = Mods { shift: true, other: false };
const CTRL: Mods = Mods { shift: false, other: true };
/// `m,4vup[` on a US keyboard: 閱心 and a key that no reading has.
const TYPED: [u32; 7] = [0x4D, 0xBC, 0x34, 0x56, 0x55, 0x50, 0xDB];

extern "C" fn count(context: *mut c_void) {
    // SAFETY: every test passes a `Cell<u32>` that lives longer than its hook.
    let n = unsafe { &*context.cast::<Cell<u32>>() };
    n.set(n.get() + 1);
}

fn context(n: &Cell<u32>) -> *mut c_void {
    ptr::from_ref(n).cast_mut().cast()
}

fn all(h: *mut SjKeyHook) -> Vec<u32> {
    // SAFETY: `h` is live.
    std::iter::from_fn(|| Some(unsafe { sj_key_hook_next(h) }).filter(|vk| *vk != 0)).collect()
}

#[test]
fn only_a_key_that_types_goes_no_further() {
    for vk in TYPED.into_iter().chain([0x20]) {
        assert_eq!(decide(0, vk, NONE, true, true), Hook::Type, "{vk:#x}");
        assert_eq!(decide(0, vk, SHIFT, true, true), Hook::Drop, "with Shift, {vk:#x}");
        assert_eq!(decide(0, vk, CTRL, true, true), Hook::Pass, "a shortcut, {vk:#x}");
        assert_eq!(decide(0, vk, Mods { shift: true, other: true }, true, true), Hook::Pass, "a shortcut, {vk:#x}");
        assert_eq!(decide(0, vk, NONE, false, true), Hook::Pass, "it is only looked at and comes again, {vk:#x}");
        assert_eq!(decide(0, vk, NONE, true, false), Hook::Pass, "it goes up, {vk:#x}");
        assert_eq!(decide(2, vk, NONE, true, true), Hook::Pass, "a Pinyin layout, {vk:#x}");
    }
    // Backspace, Tab, Enter, Shift, Ctrl, Esc, End, Home, the arrows, Delete, the number pad, F1, and a key that an input method has taken.
    for vk in [0x08, 0x09, 0x0D, 0x10, 0x11, 0x1B, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2E, 0x60, 0x69, 0x6E, 0x70, 0xE5] {
        for mods in [NONE, SHIFT, CTRL] {
            assert_eq!(decide(0, vk, mods, true, true), Hook::Pass, "{vk:#x}");
        }
    }
}

#[test]
fn the_keys_come_in_order_and_leave_nothing() {
    let mut t = Taken::new();
    for round in 0..3 {
        for i in 1..=ROOM as u8 {
            assert!(t.push(i), "round {round}");
        }
        assert!(!t.push(99), "it is full");
        for i in 1..=40 {
            assert_eq!(t.pop(), Some(i));
        }
        assert_eq!(t.keys.iter().filter(|k| **k != 0).count(), ROOM - 40, "what was typed is gone");
        t.clear();
        assert!(t.keys == [0; ROOM] && t.pop().is_none());
    }
}

#[test]
fn keys_are_taken_only_while_it_is_held() {
    let n = Cell::new(0);
    let typed = || TYPED.into_iter().filter(|vk| on_key(*vk, NONE, true, true) == Hook::Type).count();
    // SAFETY: `h` is live until it is freed, and so is `n`.
    unsafe {
        let h = sj_key_hook_new();
        assert_eq!((typed(), all(h)), (0, vec![]));
        assert_eq!((sj_key_hook_hold(h, -1, Some(count), context(&n)), sj_key_hook_hold(h, 0, None, context(&n))), (0, 0));
        assert_eq!(typed(), 0);

        assert_eq!(sj_key_hook_hold(h, 0, Some(count), context(&n)), 1);
        assert_eq!((typed(), n.get()), (7, 7));
        assert_eq!((on_key(0x4D, SHIFT, true, true), n.get()), (Hook::Drop, 7), "nothing comes of it");
        assert_eq!((all(h), all(h)), (TYPED.to_vec(), vec![]));

        // Another layout, without a word in between.
        assert_eq!((sj_key_hook_hold(h, 2, Some(count), context(&n)), typed()), (1, 0));
        assert_eq!((sj_key_hook_hold(h, 1, Some(count), context(&n)), typed()), (1, 7));
        sj_key_hook_release(h);
        assert_eq!((typed(), all(h)), (0, vec![]), "what was not typed when the field was left is given up");

        sj_key_hook_hold(h, 0, Some(count), context(&n));
        assert_eq!(typed(), 7);
        sj_key_hook_free(h);
        assert_eq!(typed(), 0);
        STATE.with_borrow(|s| assert!(s.held.is_none() && s.taken.keys == [0; ROOM]));
    }
}

#[test]
fn null_pointers() {
    // SAFETY: null is allowed everywhere.
    unsafe {
        assert_eq!(sj_key_hook_hold(ptr::null_mut(), 0, Some(count), ptr::null_mut()), 0);
        assert_eq!(sj_key_hook_next(ptr::null_mut()), 0);
        sj_key_hook_release(ptr::null_mut());
        sj_key_hook_free(ptr::null_mut());
    }
}

/// Real keys to a real window. Where no key reaches a window (a session without a desktop, or another window in front) it says so and looks at nothing.
#[cfg(windows)]
#[test]
fn a_key_that_is_taken_reaches_no_window() {
    use super::hook::{input, NO_KEY};
    use windows::core::w;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, SetFocus, INPUT, VIRTUAL_KEY};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, PeekMessageW, SetForegroundWindow, TranslateMessage, MSG, PM_REMOVE, WINDOW_EX_STYLE,
        WM_CHAR, WM_KEYDOWN, WS_POPUP, WS_VISIBLE,
    };
    const BACK: u32 = 0x08;
    const SHIFT_KEY: u32 = 0x10;

    /// Sends the keys, each down (`false`) or up (`true`): the `WM_KEYDOWN` that come until that of `last`, without it, and how many `WM_CHAR`. `None`: `last`
    /// has not come, or the window is not in front.
    fn send(window: HWND, keys: &[(u32, bool)], last: u32) -> Option<(Vec<u32>, usize)> {
        // SAFETY: the window is one of this thread, and the structures are whole.
        unsafe {
            if GetForegroundWindow() != window {
                return None;
            }
            let inputs: Vec<INPUT> = keys.iter().map(|(vk, up)| input(VIRTUAL_KEY(*vk as u16), *up)).collect();
            SendInput(&inputs, size_of::<INPUT>() as i32);
            let (mut down, mut chars) = (vec![], 0);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < end {
                let mut m = MSG::default();
                if !PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
                match m.message {
                    WM_KEYDOWN if m.wParam.0 as u32 == last => return Some((down, chars)),
                    WM_KEYDOWN => down.push(m.wParam.0 as u32),
                    WM_CHAR if m.wParam.0 as u32 != BACK => chars += 1,
                    _ => {}
                }
            }
            None
        }
    }
    /// `TYPED`, then Backspace.
    fn type_all(window: HWND) -> Option<(Vec<u32>, usize)> {
        let keys: Vec<_> = TYPED.into_iter().chain([BACK]).flat_map(|vk| [(vk, false), (vk, true)]).collect();
        send(window, &keys, BACK)
    }

    // SAFETY: a window of this thread, destroyed at the end; `h` is live until it is freed, and so is `n`.
    unsafe {
        let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("keys"), WS_POPUP | WS_VISIBLE, 0, 0, 80, 40, None, None, None, None).expect("window");
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(window));
        let n = Cell::new(0);
        let h = sj_key_hook_new();
        'keys: {
            if type_all(window).is_none_or(|(down, _)| down.len() != TYPED.len()) {
                eprintln!("skipped, no key reaches a window in this session");
                break 'keys;
            }
            assert_eq!(sj_key_hook_hold(h, 0, Some(count), context(&n)), 1);
            // Backspace comes through, and none of the others: neither as a key nor as a character.
            let Some(seen) = type_all(window) else { break 'keys eprintln!("cut short, another window came in front") };
            assert_eq!((seen, all(h), n.get()), ((vec![], 0), TYPED.to_vec(), 7));

            // Shift+A: the A is gone, and Shift was not alone.
            let shifted = send(window, &[(SHIFT_KEY, false), (0x41, false)], u32::from(NO_KEY.0));
            let after = send(window, &[(0x41, true), (SHIFT_KEY, true), (BACK, false), (BACK, true)], BACK);
            let (Some(shifted), Some(after)) = (shifted, after) else { break 'keys eprintln!("cut short, another window came in front") };
            assert_eq!((shifted, after, all(h), n.get()), ((vec![SHIFT_KEY], 0), (vec![], 0), vec![], 7));

            sj_key_hook_release(h);
            let Some(seen) = type_all(window) else { break 'keys eprintln!("cut short, another window came in front") };
            assert_eq!(seen.0.len(), TYPED.len(), "the keys are the window's again");
        }
        sj_key_hook_free(h);
        let _ = DestroyWindow(window);
    }
}
