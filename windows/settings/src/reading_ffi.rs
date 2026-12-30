//! The C ABI of the fields for readings, for the window (windows/settings/include/shanjie_settings_ffi.h says what each function is for): `reading_fill` and
//! `shanjie_win_proto::reading_keys`. As in `user_words_ffi`, no text of the user goes into JSON or a C string.
use crate::guard;
use crate::inspect_ffi::units;
use crate::reading_fill::{key, Fill, Job, Mods, Reply};
use crate::user_words_ffi::{given, may_list, settings, with_host};
use shanjie_win_proto::reading_keys::{offered, Press};
use std::ptr;

const NO_LAYOUT: i32 = -1;
const KEY_PASS: i32 = -1;
const MOD_SHIFT: u32 = 1;
const MOD_OTHER: u32 = 2;

const SEEN_PUT: u32 = 1;
const SEEN_WAIT: u32 = 2;

/// The layout as it is stored now: the menu of the input method changes it too, while the window is open.
#[no_mangle]
pub extern "C" fn sj_reading_keys_layout() -> i32 {
    guard::run(NO_LAYOUT, || {
        let layout = settings().layout;
        if offered(layout) { i32::from(layout) } else { NO_LAYOUT }
    })
}

/// # Safety
/// `typed` is null or has room for two units.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_key(layout: i32, vk: u32, mods: u32, before: u16, typed: *mut u16) -> i32 {
    let Ok(layout) = u8::try_from(layout) else { return KEY_PASS };
    if typed.is_null() {
        return KEY_PASS;
    }
    let mods = Mods { shift: mods & MOD_SHIFT != 0, other: mods & MOD_OTHER != 0 };
    match key(layout, vk, mods, (before != 0).then_some(before)) {
        Press::Pass => KEY_PASS,
        Press::Nothing => 0,
        Press::Insert { space, symbol } => {
            // Every symbol is one unit.
            let (text, n) = if space { ([u16::from(b' '), symbol as u16], 2) } else { ([symbol as u16, 0], 1) };
            // SAFETY: caller contract.
            unsafe { ptr::copy_nonoverlapping(text.as_ptr(), typed, 2) };
            n
        }
    }
}

pub struct SjReadingFill(Fill);

pub struct SjReadingFillJob(Job);

pub struct SjReadingFillReply(Reply);

/// `f` on what is behind `h`; `none` for a null pointer.
///
/// # Safety
/// `h` is null or came from `sj_reading_fill_new`, was not freed, and is used by no other thread.
unsafe fn with<T: Copy>(h: *mut SjReadingFill, none: T, f: impl FnOnce(&mut Fill) -> T) -> T {
    // SAFETY: caller contract.
    guard::run(none, || unsafe { h.as_mut() }.map_or(none, |h| f(&mut h.0)))
}

#[no_mangle]
pub extern "C" fn sj_reading_fill_new() -> *mut SjReadingFill {
    guard::run(ptr::null_mut(), || Box::into_raw(Box::new(SjReadingFill(Fill::new(may_list())))))
}

/// # Safety
/// `h` is null or came from `sj_reading_fill_new` and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_free(h: *mut SjReadingFill) {
    if !h.is_null() {
        // SAFETY: caller contract.
        guard::run((), || drop(unsafe { Box::from_raw(h) }));
    }
}

/// # Safety
/// As `with`; `word` and `reading` are null or have as many units as is said.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_seen(h: *mut SjReadingFill, word: *const u16, word_len: u32, reading: *const u16, reading_len: u32, composing: i32) -> u32 {
    // SAFETY: caller contract.
    unsafe {
        with(h, 0, |f| {
            let d = f.seen(units(word, word_len), units(reading, reading_len), composing != 0);
            let bit = |yes: bool, b: u32| if yes { b } else { 0 };
            bit(d.put, SEEN_PUT) | bit(d.wait, SEEN_WAIT)
        })
    }
}

/// # Safety
/// As `with`; `len` can be written. What it gives is valid until the next call with `h`.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_text(h: *mut SjReadingFill, len: *mut u32) -> *const u16 {
    if len.is_null() {
        return ptr::null();
    }
    // SAFETY: caller contract.
    let (p, n) = unsafe { with(h, (ptr::null(), 0), |f| given(f.reading())) };
    // SAFETY: caller contract.
    unsafe { *len = n };
    p
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_clear(h: *mut SjReadingFill) {
    // SAFETY: caller contract.
    unsafe { with(h, (), Fill::clear) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_take_job(h: *mut SjReadingFill) -> *mut SjReadingFillJob {
    // SAFETY: caller contract.
    unsafe { with(h, ptr::null_mut(), |f| f.ask().map_or(ptr::null_mut(), |j| Box::into_raw(Box::new(SjReadingFillJob(j))))) }
}

/// # Safety
/// `job` came from `sj_reading_fill_take_job` and is not used again. Any thread.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_run(job: *mut SjReadingFillJob) -> *mut SjReadingFillReply {
    // SAFETY: caller contract.
    unsafe { finish(job, |j| with_host(|host| j.run(host)).unwrap_or_else(|| j.unanswered())) }
}

/// # Safety
/// As `sj_reading_fill_run`.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_give_up(job: *mut SjReadingFillJob) -> *mut SjReadingFillReply {
    // SAFETY: caller contract.
    unsafe { finish(job, Job::unanswered) }
}

/// Every job gets a reply, also one that panics.
///
/// # Safety
/// As `sj_reading_fill_run`.
unsafe fn finish(job: *mut SjReadingFillJob, f: fn(&Job) -> Reply) -> *mut SjReadingFillReply {
    if job.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller contract.
    let job = unsafe { Box::from_raw(job) }.0;
    let reply = guard::run(None, || Some(f(&job))).unwrap_or_else(|| job.unanswered());
    Box::into_raw(Box::new(SjReadingFillReply(reply)))
}

/// # Safety
/// As `with`; `reply` is null or came from `sj_reading_fill_run` or `sj_reading_fill_give_up`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_take(h: *mut SjReadingFill, reply: *mut SjReadingFillReply) -> i32 {
    if reply.is_null() {
        return 0;
    }
    // SAFETY: caller contract. Freed here also when `h` is null.
    let reply = unsafe { Box::from_raw(reply) }.0;
    // SAFETY: caller contract.
    unsafe { with(h, 0, |f| i32::from(f.take(reply))) }
}

/// # Safety
/// `reply` is null or came from `sj_reading_fill_run` or `sj_reading_fill_give_up`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_reading_fill_reply_free(reply: *mut SjReadingFillReply) {
    // SAFETY: caller contract.
    unsafe { sj_reading_fill_take(ptr::null_mut(), reply) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use crate::reading_fill::tests::host;
    use crate::user_words_ffi::set_may_list;
    use shanjie_win_proto::wipe::utf16_of;

    #[test]
    fn a_key_through_the_c_abi() {
        let mut t = [9u16; 2];
        // SAFETY: `t` has room for two units.
        unsafe {
            assert_eq!((sj_reading_key(0, 0x56, 0, 'ˋ' as u16, t.as_mut_ptr()), t), (2, [0x20, 'ㄒ' as u16]));
            assert_eq!((sj_reading_key(0, 0x56, 0, 0, t.as_mut_ptr()), t), (1, ['ㄒ' as u16, 0]));
            assert_eq!((sj_reading_key(1, 0x34, 0, 'ㄝ' as u16, t.as_mut_ptr()), t[0]), (1, 'ˋ' as u16));
            t = [9; 2];
            assert_eq!((sj_reading_key(0, 0x20, 0, 0, t.as_mut_ptr()), sj_reading_key(0, 0xDB, 0, 0, t.as_mut_ptr())), (0, 0), "taken, and nothing typed");
            assert_eq!((sj_reading_key(0, 0x56, MOD_SHIFT, 0, t.as_mut_ptr()), t), (0, [9; 2]), "the same");
            for (layout, vk, mods) in [(0, 0x56, MOD_OTHER), (0, 0x56, MOD_SHIFT | MOD_OTHER), (2, 0x56, MOD_SHIFT), (0, 0x08, 0), (0, 0x0D, 0), (2, 0x56, 0), (3, 0x56, 0), (NO_LAYOUT, 0x56, 0), (256, 0x56, 0)] {
                assert_eq!(sj_reading_key(layout, vk, mods, 0, t.as_mut_ptr()), KEY_PASS, "{layout} {vk:#x} {mods}");
            }
            assert_eq!((sj_reading_key(0, 0x56, 0, 0, ptr::null_mut()), t), (KEY_PASS, [9; 2]));
        }
    }

    /// One word through the C ABI. What is given back is zeroed: the word, its reading, and those a newer word replaces.
    #[test]
    fn a_word_and_its_reading_leave_nothing_behind() {
        set_may_list(true);
        let mut knows = host();
        let (word, other, shown) = (utf16_of("閱心"), utf16_of("銀行"), utf16_of("ㄩㄝˋ ㄒㄧㄣ"));
        // SAFETY: `h` is live until it is freed, and used by this thread only; each job and reply is used once.
        unsafe {
            let h = sj_reading_fill_new();
            let text = || {
                let mut n = 9;
                let p = sj_reading_fill_text(h, &mut n);
                if n == 0 { String::new() } else { String::from_utf16(std::slice::from_raw_parts(p, n as usize)).unwrap() }
            };
            let _w = Watch::new(&["閱心", "銀行", "ㄩㄝˋ", "ㄧㄣˊ"]);
            let mut look = |w: &[u16]| {
                let shown = sj_reading_fill_seen(h, w.as_ptr(), 2, ptr::null(), 0, 0);
                assert_eq!(shown & SEEN_WAIT, SEEN_WAIT);
                let j = Box::from_raw(sj_reading_fill_take_job(h)).0;
                assert!(sj_reading_fill_take_job(h).is_null());
                let r = j.run(&mut knows);
                drop(j);
                let _p = freed::pause();
                knows.asked.clear();
                Box::into_raw(Box::new(SjReadingFillReply(r)))
            };
            let late = look(&other);
            let r = look(&word);
            assert_eq!((sj_reading_fill_take(h, late), sj_reading_fill_take(h, r)), (0, 1));
            {
                let _p = freed::pause();
                assert_eq!(text(), "ㄩㄝˋ ㄒㄧㄣ");
            }
            // The next word takes the reading out of the box again.
            assert_eq!(sj_reading_fill_seen(h, other.as_ptr(), 2, shown.as_ptr(), shown.len() as u32, 1), SEEN_PUT);
            assert_eq!(text(), "");
            sj_reading_fill_clear(h);
            sj_reading_fill_reply_free(look(&word));
            let r = look(&other);
            assert_eq!(sj_reading_fill_take(h, r), 1);
            sj_reading_fill_free(h);
            assert_eq!(freed::seen(), 0);
        }
    }

    #[test]
    fn null_pointers_and_jobs_that_cannot_run() {
        set_may_list(true);
        let null = ptr::null_mut();
        let mut n = 7;
        // SAFETY: null is allowed everywhere; `h` is live until it is freed.
        unsafe {
            assert_eq!(sj_reading_fill_seen(null, ptr::null(), 3, ptr::null(), 3, 0), 0);
            assert!(sj_reading_fill_text(null, &mut n).is_null() && n == 0 && sj_reading_fill_text(null, ptr::null_mut()).is_null());
            sj_reading_fill_clear(null);
            sj_reading_fill_free(null);
            assert!(sj_reading_fill_take_job(null).is_null() && sj_reading_fill_run(ptr::null_mut()).is_null() && sj_reading_fill_give_up(ptr::null_mut()).is_null());
            assert_eq!(sj_reading_fill_take(null, ptr::null_mut()), 0);
            sj_reading_fill_reply_free(ptr::null_mut());
            let h = sj_reading_fill_new();
            let word = utf16_of("閱心");
            assert_eq!(sj_reading_fill_seen(h, word.as_ptr(), 2, ptr::null(), 0, 0), SEEN_WAIT);
            assert_eq!(sj_reading_fill_take(h, sj_reading_fill_give_up(sj_reading_fill_take_job(h))), 0);
            sj_reading_fill_free(h);
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn the_layout_nobody_has_changed_has_the_keys() {
        assert_eq!(sj_reading_keys_layout(), 0);
    }
}
