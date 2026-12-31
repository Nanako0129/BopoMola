//! The C ABI of `inspect`, for the window (windows/settings/include/shanjie_settings_ffi.h says what each function is for). As in `user_words_ffi`, what the
//! user asked and what was found never go into JSON or a C string.
use crate::guard;
use crate::inspect::{Inspector, Job, Reply};
use crate::user_words_ffi::{given, may_list, with_host};
use shanjie_win_proto::wipe::{utf16_of, Zeroed};
use std::borrow::Cow;
use std::ptr;

pub struct SjInspect {
    model: Inspector,
    /// The text that was asked for last, when it is not in the model as it is.
    text: Zeroed<Vec<u16>>,
}

pub struct SjInspectJob(Job);

pub struct SjInspectReply(Reply);

const TEXT_MESSAGE: u32 = 0;
const TEXT_NOTICE: u32 = 1;
const TEXT_READING: u32 = 2;
const TEXT_RANK: u32 = 3;
const TEXT_WORD: u32 = 4;
const TEXT_SOURCE: u32 = 5;
const TEXT_BADGE: u32 = 6;
const TEXT_DETAIL: u32 = 7;

/// `f` on what is behind `h`; `none` for a null pointer.
///
/// # Safety
/// `h` is null or came from `sj_inspect_new`, was not freed, and is used by no other thread.
unsafe fn with<T: Copy>(h: *mut SjInspect, none: T, f: impl FnOnce(&mut SjInspect) -> T) -> T {
    // SAFETY: caller contract.
    guard::run(none, || unsafe { h.as_mut() }.map_or(none, f))
}

/// # Safety
/// `text` is null or has `len` units, for as long as the slice is used.
pub(crate) unsafe fn units<'a>(text: *const u16, len: u32) -> &'a [u16] {
    // SAFETY: caller contract.
    if text.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(text, len as usize) } }
}

#[no_mangle]
pub extern "C" fn sj_inspect_new() -> *mut SjInspect {
    guard::run(ptr::null_mut(), || Box::into_raw(Box::new(SjInspect { model: Inspector::new(may_list()), text: Zeroed::new(Vec::new()) })))
}

/// # Safety
/// `h` is null or came from `sj_inspect_new` and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_free(h: *mut SjInspect) {
    if !h.is_null() {
        // SAFETY: caller contract.
        guard::run((), || drop(unsafe { Box::from_raw(h) }));
    }
}

/// # Safety
/// As `with`; `query` and `left` are null or have as many units as is said.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_ask(h: *mut SjInspect, query: *const u16, query_len: u32, left: *const u16, left_len: u32) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.ask(units(query, query_len), units(left, left_len))) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_clear(h: *mut SjInspect) {
    // SAFETY: caller contract.
    unsafe {
        with(h, (), |s| {
            s.model.clear();
            s.text = Zeroed::new(Vec::new());
        })
    }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_set_reading_keys(h: *mut SjInspect, on: i32) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.set_reading_keys(on != 0)) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_reading_keys(h: *mut SjInspect) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| i32::from(s.model.reading_keys())) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_take_job(h: *mut SjInspect) -> *mut SjInspectJob {
    // SAFETY: caller contract.
    unsafe { with(h, ptr::null_mut(), |s| s.model.take_job().map_or(ptr::null_mut(), |j| Box::into_raw(Box::new(SjInspectJob(j))))) }
}

/// # Safety
/// `job` came from `sj_inspect_take_job` and is not used again. Any thread.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_run(job: *mut SjInspectJob) -> *mut SjInspectReply {
    // SAFETY: caller contract.
    unsafe { finish(job, |j| with_host(|host| j.run(host)).unwrap_or_else(|| j.unanswered())) }
}

/// # Safety
/// As `sj_inspect_run`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_give_up(job: *mut SjInspectJob) -> *mut SjInspectReply {
    // SAFETY: caller contract.
    unsafe { finish(job, Job::unanswered) }
}

/// Every job gets a reply, also one that panics: the page would wait for it for ever.
///
/// # Safety
/// As `sj_inspect_run`.
unsafe fn finish(job: *mut SjInspectJob, f: fn(&Job) -> Reply) -> *mut SjInspectReply {
    if job.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller contract.
    let job = unsafe { Box::from_raw(job) }.0;
    let reply = guard::run(None, || Some(f(&job))).unwrap_or_else(|| job.unanswered());
    Box::into_raw(Box::new(SjInspectReply(reply)))
}

/// # Safety
/// As `with`; `reply` is null or came from `sj_inspect_run` or `sj_inspect_give_up`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_take(h: *mut SjInspect, reply: *mut SjInspectReply) -> i32 {
    if reply.is_null() {
        return 0;
    }
    // SAFETY: caller contract. Freed here also when `h` is null.
    let reply = unsafe { Box::from_raw(reply) }.0;
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| i32::from(s.model.take(reply))) }
}

/// # Safety
/// `reply` is null or came from `sj_inspect_run` or `sj_inspect_give_up`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_reply_free(reply: *mut SjInspectReply) {
    // SAFETY: caller contract.
    unsafe { sj_inspect_take(ptr::null_mut(), reply) };
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_is_asking(h: *mut SjInspect) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| i32::from(s.model.is_asking())) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_groups(h: *mut SjInspect) -> u32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| s.model.groups() as u32) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_rows(h: *mut SjInspect, group: u32) -> u32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| s.model.rows(group as usize) as u32) }
}

/// # Safety
/// As `with`; `len` can be written. What it gives is valid until the next call with `h`.
#[no_mangle]
pub unsafe extern "C" fn sj_inspect_text(h: *mut SjInspect, which: u32, group: u32, row: u32, index: u32, len: *mut u32) -> *const u16 {
    if len.is_null() {
        return ptr::null();
    }
    // SAFETY: caller contract.
    unsafe { *len = 0 };
    let (g, r, i) = (group as usize, row as usize, index as usize);
    // SAFETY: caller contract.
    let (p, n) = unsafe {
        with(h, (ptr::null(), 0), |s| {
            let m = &s.model;
            let text: Option<Cow<'static, str>> = match which {
                TEXT_MESSAGE => m.message().map(Cow::from),
                TEXT_NOTICE => m.notice(i).map(Cow::from),
                TEXT_READING => return m.reading(g).map_or((ptr::null(), 0), given),
                TEXT_WORD => return m.word(g, r).map_or((ptr::null(), 0), given),
                TEXT_RANK => m.rank(g, r).map(Cow::from),
                TEXT_SOURCE => m.source(g, r).map(Cow::from),
                TEXT_BADGE => m.badge(g, r, i).map(Cow::from),
                TEXT_DETAIL => {
                    let Some(text) = m.detail(g, r) else { return (ptr::null(), 0) };
                    s.text = Zeroed::new(utf16_of(&text));
                    return given(&s.text);
                }
                _ => None,
            };
            let Some(text) = text else { return (ptr::null(), 0) };
            s.text = Zeroed::new(utf16_of(&text));
            given(&s.text)
        })
    };
    // SAFETY: caller contract.
    unsafe { *len = n };
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use crate::inspect::tests::{host, two_words};
    use crate::user_words_ffi::set_may_list;

    fn text(h: *mut SjInspect, which: u32, group: u32, row: u32, index: u32) -> Option<String> {
        let mut n = 9;
        // SAFETY: `h` is live; what is given is read at once.
        unsafe {
            let p = sj_inspect_text(h, which, group, row, index, &mut n);
            assert!(!p.is_null() || n == 0);
            (!p.is_null()).then(|| String::from_utf16(std::slice::from_raw_parts(p, n as usize)).unwrap())
        }
    }

    /// One visit through the C ABI. What was asked and found is zeroed: the answer a newer one replaces, one that came too late or to a window that is gone.
    #[test]
    fn a_visit_through_the_c_abi_leaves_no_word_behind() {
        set_may_list(true);
        let mut f = host(two_words());
        let (query, left) = (utf16_of("閱心"), utf16_of("越新"));
        // SAFETY: `h` is live until it is freed, and used by this thread only; each job and reply is used once.
        unsafe {
            let h = sj_inspect_new();
            assert_eq!((sj_inspect_groups(h), sj_inspect_is_asking(h), text(h, TEXT_MESSAGE, 0, 0, 0)), (0, 0, None));
            let ask = || {
                sj_inspect_ask(h, query.as_ptr(), 2, left.as_ptr(), 2);
                let j = sj_inspect_take_job(h);
                assert!(!j.is_null() && sj_inspect_is_asking(h) == 1);
                Box::from_raw(j).0
            };
            let mut reply = |j: Job| {
                let r = j.run(&mut f);
                // What the test's host has of it is its own.
                let _p = freed::pause();
                f.asked.clear();
                Box::into_raw(Box::new(SjInspectReply(r)))
            };
            let w = Watch::new(&["閱心", "越新", "ㄩㄝˋ"]);
            let r = reply(ask());
            sj_inspect_take(h, r);
            assert_eq!((sj_inspect_groups(h), sj_inspect_rows(h, 0), sj_inspect_rows(h, 1), sj_inspect_is_asking(h)), (1, 2, 0, 0));
            assert_eq!(freed::seen(), 0, "the answer came in");
            drop(w);
            assert_eq!(text(h, TEXT_READING, 0, 0, 0).as_deref(), Some("ㄩㄝˋ ㄒㄧㄣ"));
            assert_eq!((text(h, TEXT_RANK, 0, 1, 0).as_deref(), text(h, TEXT_WORD, 0, 1, 0).as_deref(), text(h, TEXT_SOURCE, 0, 1, 0).as_deref()), (Some("2"), Some("越新"), Some("詞庫")));
            assert_eq!((text(h, TEXT_BADGE, 0, 0, 1).as_deref(), text(h, TEXT_BADGE, 0, 1, 0)), (Some("照前文記得"), None));
            assert!(text(h, TEXT_DETAIL, 0, 0, 0).is_some_and(|t| t.ends_with("上次使用 2026-12-30")));
            assert_eq!((text(h, TEXT_WORD, 0, 2, 0), text(h, TEXT_WORD, u32::MAX, 0, 0), text(h, TEXT_NOTICE, 0, 0, 0), text(h, 8, 0, 0, 0)), (None, None, None, None));

            let _w = Watch::new(&["閱心", "越新", "ㄩㄝˋ"]);
            let late = reply(ask());
            let r = reply(ask());
            assert_eq!(sj_inspect_take(h, late), 0);
            assert_eq!(sj_inspect_groups(h), 0, "the answer to the earlier question");
            assert_eq!(sj_inspect_take(h, r), 1);
            sj_inspect_clear(h);
            assert_eq!((sj_inspect_groups(h), text(h, TEXT_MESSAGE, 0, 0, 0)), (0, None));
            sj_inspect_reply_free(reply(ask()));
            let r = reply(ask());
            sj_inspect_take(h, r);
            sj_inspect_free(h);
            assert_eq!(freed::seen(), 0, "the window closed with an answer on the page");
        }
    }

    #[test]
    fn null_pointers_and_jobs_that_cannot_run() {
        let null = ptr::null_mut();
        let mut n = 7;
        // SAFETY: null is allowed everywhere; `h` is live until it is freed.
        unsafe {
            sj_inspect_ask(null, ptr::null(), 3, ptr::null(), 0);
            sj_inspect_clear(null);
            sj_inspect_set_reading_keys(null, 1);
            assert_eq!(sj_inspect_reading_keys(null), 0);
            sj_inspect_take(null, ptr::null_mut());
            assert!(sj_inspect_take_job(null).is_null() && sj_inspect_run(ptr::null_mut()).is_null() && sj_inspect_give_up(ptr::null_mut()).is_null());
            assert_eq!((sj_inspect_groups(null), sj_inspect_rows(null, 0), sj_inspect_is_asking(null)), (0, 0, 0));
            assert!(sj_inspect_text(null, 0, 0, 0, 0, &mut n).is_null() && n == 0 && sj_inspect_text(null, 0, 0, 0, 0, ptr::null_mut()).is_null());
            sj_inspect_free(null);
            set_may_list(true);
            let h = sj_inspect_new();
            sj_inspect_set_reading_keys(h, 1);
            assert_eq!(sj_inspect_reading_keys(h), 1);
            sj_inspect_clear(h);
            assert_eq!(sj_inspect_reading_keys(h), 0);
            sj_inspect_ask(h, ptr::null(), 0, ptr::null(), 0);
            assert!(sj_inspect_take_job(h).is_null() && text(h, TEXT_MESSAGE, 0, 0, 0).is_some());
            sj_inspect_ask(h, utf16_of("一").as_ptr(), 1, ptr::null(), 0);
            sj_inspect_take(h, sj_inspect_give_up(sj_inspect_take_job(h)));
            assert_eq!(text(h, TEXT_MESSAGE, 0, 0, 0).as_deref(), Some("輸入法沒有回應，請再試一次。"));
            sj_inspect_free(h);
        }
    }
}
