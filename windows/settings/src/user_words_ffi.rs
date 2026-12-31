//! The C ABI of `user_words`, for the window (windows/settings/include/shanjie_settings_ffi.h says what each function is for).
//!
//! `SjUserWords` belongs to the thread of the window: every pointer that `sj_user_words_text` or `sj_user_words_edits` gives points into it. Only a job, once
//! it is taken, and its reply go to another thread. The words are never put into JSON or a C string: those buffers grow and leave copies behind.
use crate::guard;
use crate::user_words::{Edit, Focus, Job, Model, Reply};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::user_words::Button;
use shanjie_win_proto::wipe::{utf16_of, Zeroed};
use std::borrow::Cow;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether this program was left out of the crash reports of Windows. Until it is, no word comes into it.
static MAY_LIST: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn set_may_list(yes: bool) {
    MAY_LIST.store(yes, Ordering::Release);
}

pub(crate) fn may_list() -> bool {
    MAY_LIST.load(Ordering::Acquire)
}

/// As they are stored now.
pub(crate) fn settings() -> Settings {
    #[cfg(windows)]
    return crate::reg::read_settings();
    #[cfg(not(windows))]
    Settings::default()
}

pub struct SjUserWords {
    model: Model,
    /// The text that was asked for last, when it is not in the model as it is.
    text: Zeroed<Vec<u16>>,
    edits: Vec<Edit>,
}

pub struct SjUserWordsJob(Job);

pub struct SjUserWordsReply(Reply);

const STATE_OPEN: u32 = 1;
const STATE_LIST: u32 = 2;
const STATE_CAN_CHANGE: u32 = 4;
const STATE_CAN_CLEAR: u32 = 8;
const STATE_LEAVING: u32 = 16;
const STATE_CAN_ADD: u32 = 32;
const STATE_MESSAGE_ERROR: u32 = 64;

const IMPORT_OPEN: u32 = 1;
const IMPORT_LOOKING: u32 = 2;
const IMPORT_HAS_FILE: u32 = 4;
const IMPORT_CAN_CONFIRM: u32 = 8;

const ROW_CAN_REMOVE: u32 = 1;
const ROW_UNFINISHED: u32 = 2;

const TEXT_SUMMARY: u32 = 0;
const TEXT_PLACEHOLDER: u32 = 1;
const TEXT_MESSAGE: u32 = 2;
const TEXT_NOTICE: u32 = 3;
const TEXT_NOTICE_BUTTON: u32 = 4;
const TEXT_WORD: u32 = 5;
const TEXT_READING: u32 = 6;
const TEXT_CONFIRM_TITLE: u32 = 7;
const TEXT_CONFIRM_BODY: u32 = 8;
const TEXT_CONFIRM_BUTTON: u32 = 9;
const TEXT_IMPORT_SUMMARY: u32 = 10;
const TEXT_IMPORT_NOTE: u32 = 11;
const TEXT_IMPORT_ROW: u32 = 12;
const TEXT_IMPORT_MORE: u32 = 13;

const BUTTONS: [Button; 5] = [Button::DiscardLines, Button::DiscardCorrupt, Button::DiscardOlder, Button::ReadFileAgain, Button::ListAgain];

/// `f` on the words behind `h`; `none` for a null pointer.
///
/// # Safety
/// `h` is null or came from `sj_user_words_new`, was not freed, and is used by no other thread.
unsafe fn with<T: Copy>(h: *mut SjUserWords, none: T, f: impl FnOnce(&mut SjUserWords) -> T) -> T {
    // SAFETY: caller contract.
    guard::run(none, || unsafe { h.as_mut() }.map_or(none, f))
}

#[no_mangle]
pub extern "C" fn sj_user_words_new() -> *mut SjUserWords {
    guard::run(ptr::null_mut(), || {
        #[cfg(windows)]
        // SAFETY: plain query.
        let double_click = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
        #[cfg(not(windows))]
        let double_click = 500;
        let model = Model::new(may_list(), double_click);
        Box::into_raw(Box::new(SjUserWords { model, text: Zeroed::new(Vec::new()), edits: Vec::new() }))
    })
}

/// # Safety
/// `h` is null or came from `sj_user_words_new` and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_free(h: *mut SjUserWords) {
    if !h.is_null() {
        // SAFETY: caller contract.
        guard::run((), || drop(unsafe { Box::from_raw(h) }));
    }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_count(h: *mut SjUserWords) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.count()) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_open(h: *mut SjUserWords) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.open()) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_foreground(h: *mut SjUserWords) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.foreground()) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_leave(h: *mut SjUserWords) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 1, |s| i32::from(s.model.leave())) }
}

/// # Safety
/// As `with`; `text` is null or has `len` units.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_search(h: *mut SjUserWords, text: *const u16, len: u32) {
    // SAFETY: caller contract.
    let text = if text.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(text, len as usize) } };
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.search(text)) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_pointer_down(h: *mut SjUserWords, at_us: u64, x: f64, y: f64) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.pointer_down(at_us, x, y)) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_key_down(h: *mut SjUserWords, row: u64, repeat: i32) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.key_down(row, repeat != 0)) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_press_ended(h: *mut SjUserWords) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.press_ended()) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_remove(h: *mut SjUserWords, row: u64) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| i32::from(s.model.remove(row))) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_press(h: *mut SjUserWords, button: u32) {
    // SAFETY: caller contract.
    unsafe {
        with(h, (), |s| {
            if let Some(b) = (button as usize).checked_sub(1).and_then(|i| BUTTONS.get(i)) {
                s.model.press(*b);
            }
        })
    }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_clear(h: *mut SjUserWords) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.clear()) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_answer(h: *mut SjUserWords, yes: i32) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.answer(yes != 0)) }
}

/// # Safety
/// As `with`; `word` and `reading` are null or have as many units as is said.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_add(h: *mut SjUserWords, word: *const u16, word_len: u32, reading: *const u16, reading_len: u32) {
    // SAFETY: caller contract.
    let units = |p: *const u16, n: u32| if p.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(p, n as usize) } };
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.add(units(word, word_len), units(reading, reading_len))) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_take_added(h: *mut SjUserWords) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| i32::from(s.model.take_added())) }
}

/// # Safety
/// As `with`; `path` is null or ends with a NUL.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_import_file(h: *mut SjUserWords, path: *const u16) -> i32 {
    // SAFETY: caller contract.
    let path = Zeroed::new(guard::run(None, || unsafe { crate::shuangpin_store::scan_path(path) }).unwrap_or_default());
    // SAFETY: caller contract. No path, or one that is too long, is refused like any other that is not of a local file.
    unsafe { with(h, 0, |s| i32::from(s.model.import_file(&path))) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_import_how(h: *mut SjUserWords, format: u32, col_order: u32) {
    let (Ok(format), Ok(col_order)) = (u8::try_from(format), u8::try_from(col_order)) else { return };
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.import_how(format, col_order)) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_import_confirm(h: *mut SjUserWords) -> i32 {
    // SAFETY: caller contract.
    unsafe { with(h, 0, |s| i32::from(s.model.import_confirm())) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_import_cancel(h: *mut SjUserWords) {
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.import_cancel()) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_import_state(h: *mut SjUserWords) -> u32 {
    let bit = |yes: bool, b: u32| if yes { b } else { 0 };
    // SAFETY: caller contract.
    unsafe {
        with(h, 0, |s| {
            let i = s.model.import_state();
            bit(i.open, IMPORT_OPEN) | bit(i.looking, IMPORT_LOOKING) | bit(i.has_file, IMPORT_HAS_FILE) | bit(i.can_confirm, IMPORT_CAN_CONFIRM)
        })
    }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_take_job(h: *mut SjUserWords) -> *mut SjUserWordsJob {
    // SAFETY: caller contract.
    unsafe { with(h, ptr::null_mut(), |s| s.model.take_job().map_or(ptr::null_mut(), |j| Box::into_raw(Box::new(SjUserWordsJob(j))))) }
}

/// # Safety
/// `job` came from `sj_user_words_take_job` and is not used again. Any thread.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_run(job: *mut SjUserWordsJob) -> *mut SjUserWordsReply {
    // SAFETY: caller contract.
    unsafe { finish(job, run) }
}

/// # Safety
/// As `sj_user_words_run`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_give_up(job: *mut SjUserWordsJob) -> *mut SjUserWordsReply {
    // SAFETY: caller contract.
    unsafe { finish(job, Job::unanswered) }
}

/// Every job gets a reply, also one that panics: the page would wait for it for ever.
///
/// # Safety
/// As `sj_user_words_run`.
unsafe fn finish(job: *mut SjUserWordsJob, f: fn(&Job) -> Reply) -> *mut SjUserWordsReply {
    if job.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller contract.
    let job = unsafe { Box::from_raw(job) }.0;
    let reply = guard::run(None, || Some(f(&job))).unwrap_or_else(|| job.unanswered());
    Box::into_raw(Box::new(SjUserWordsReply(reply)))
}

fn run(job: &Job) -> Reply {
    with_host(|host| job.run(host)).unwrap_or_else(|| job.unanswered())
}

/// `f` with the input method, for one job. `None`: this program is not one that may ask it.
#[cfg(windows)]
pub(crate) fn with_host<T>(f: impl FnOnce(&mut crate::pipe::Caller) -> T) -> Option<T> {
    let me = crate::token::process_facts().filter(crate::helpers::self_check)?;
    Some(f(&mut crate::pipe::Caller::new(&me)))
}

/// There is none to ask.
#[cfg(not(windows))]
pub(crate) fn with_host<T>(_: impl FnOnce(&mut Nobody) -> T) -> Option<T> {
    None
}

#[cfg(not(windows))]
pub(crate) enum Nobody {}

#[cfg(not(windows))]
impl crate::user_words::Host for Nobody {
    fn ask(&mut self, _: &shanjie_win_proto::ClientMsg) -> Result<Zeroed<shanjie_win_proto::ServerMsg>, crate::user_words::Missing> {
        match *self {}
    }
    fn read_file(&mut self, _: &[u16]) -> Result<Zeroed<Vec<u8>>, crate::import_io::FileError> {
        match *self {}
    }
    fn clear_files(&mut self) -> bool {
        match *self {}
    }
}

/// # Safety
/// As `with`; `reply` is null or came from `sj_user_words_run` or `sj_user_words_give_up`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_take(h: *mut SjUserWords, reply: *mut SjUserWordsReply) {
    if reply.is_null() {
        return;
    }
    // SAFETY: caller contract. Freed here also when `h` is null.
    let reply = unsafe { Box::from_raw(reply) }.0;
    // SAFETY: caller contract.
    unsafe { with(h, (), |s| s.model.take(reply)) }
}

/// # Safety
/// `reply` is null or came from `sj_user_words_run` or `sj_user_words_give_up`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_reply_free(reply: *mut SjUserWordsReply) {
    // SAFETY: caller contract.
    unsafe { sj_user_words_take(ptr::null_mut(), reply) }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_state(h: *mut SjUserWords) -> u32 {
    let bit = |yes: bool, b: u32| if yes { b } else { 0 };
    // SAFETY: caller contract.
    unsafe {
        with(h, 0, |s| {
            let m = &s.model;
            bit(m.is_open(), STATE_OPEN) | bit(m.has_list(), STATE_LIST) | bit(m.can_change(), STATE_CAN_CHANGE) | bit(m.can_clear(), STATE_CAN_CLEAR) | bit(m.is_leaving(), STATE_LEAVING)
                | bit(m.can_add(), STATE_CAN_ADD) | bit(m.message_is_error(), STATE_MESSAGE_ERROR)
        })
    }
}

/// # Safety
/// As `with`; `len` can be written. What it gives is valid until the next call with `h`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_text(h: *mut SjUserWords, which: u32, of: u64, len: *mut u32) -> *const u16 {
    if len.is_null() {
        return ptr::null();
    }
    // SAFETY: caller contract.
    unsafe { *len = 0 };
    // SAFETY: caller contract.
    let (p, n) = unsafe {
        with(h, (ptr::null(), 0), |s| {
            let m = &s.model;
            let notice = || m.view().and_then(|mut v| usize::try_from(of).ok().filter(|i| *i < v.notices.len()).map(|i| v.notices.swap_remove(i)));
            let text: Option<Cow<'static, str>> = match which {
                TEXT_SUMMARY => Some(m.summary()),
                TEXT_PLACEHOLDER => m.placeholder(settings).map(Cow::from),
                TEXT_MESSAGE => m.message().map(|t| t.to_owned().into()),
                TEXT_IMPORT_SUMMARY => m.import_summary(),
                TEXT_IMPORT_NOTE => m.import_note(),
                TEXT_IMPORT_ROW => usize::try_from(of).ok().and_then(|i| m.import_row(i)).map(Cow::from),
                TEXT_IMPORT_MORE => m.import_more().map(Cow::from),
                TEXT_NOTICE => notice().map(|n| n.text),
                TEXT_NOTICE_BUTTON => notice().and_then(|n| n.button).map(|b| b.label().into()),
                TEXT_CONFIRM_TITLE => m.confirm().map(|c| c.title()),
                TEXT_CONFIRM_BODY => m.confirm().map(|c| c.body().into()),
                TEXT_CONFIRM_BUTTON => m.confirm().map(|c| c.button().into()),
                TEXT_WORD | TEXT_READING => {
                    return match m.row(of) {
                        Some((reading, word, _)) => given(if which == TEXT_WORD { word } else { reading }),
                        None => (ptr::null(), 0),
                    };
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

pub(crate) fn given(s: &[u16]) -> (*const u16, u32) {
    (s.as_ptr(), s.len() as u32)
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_notice_button(h: *mut SjUserWords, index: u32) -> u32 {
    // SAFETY: caller contract.
    unsafe {
        with(h, 0, |s| {
            let button = s.model.view().and_then(|v| v.notices.get(index as usize).and_then(|n| n.button));
            button.and_then(|b| BUTTONS.iter().position(|x| *x == b)).map_or(0, |i| i as u32 + 1)
        })
    }
}

/// # Safety
/// As `with`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_row(h: *mut SjUserWords, row: u64) -> u32 {
    // SAFETY: caller contract.
    unsafe {
        with(h, 0, |s| {
            let unfinished = s.model.row(row).is_some_and(|(_, _, unfinished)| unfinished);
            u32::from(s.model.can_remove(row)) * ROW_CAN_REMOVE + u32::from(unfinished) * ROW_UNFINISHED
        })
    }
}

/// # Safety
/// As `with`; `count` can be written. What it gives is valid until the next call of this function with `h`.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_edits(h: *mut SjUserWords, count: *mut u32) -> *const Edit {
    if count.is_null() {
        return ptr::null();
    }
    // SAFETY: caller contract.
    let (p, n) = unsafe {
        with(h, (ptr::null(), 0), |s| {
            s.edits = s.model.edits();
            (s.edits.as_ptr(), s.edits.len() as u32)
        })
    };
    // SAFETY: caller contract.
    unsafe { *count = n };
    p
}

/// # Safety
/// As `with`; `row` can be written.
#[no_mangle]
pub unsafe extern "C" fn sj_user_words_take_focus(h: *mut SjUserWords, row: *mut u64) -> u32 {
    // SAFETY: caller contract.
    let focus = unsafe { with(h, None, |s| s.model.take_focus()) };
    match focus {
        None => 0,
        Some(Focus::Row(r)) => {
            if !row.is_null() {
                // SAFETY: caller contract.
                unsafe { *row = r };
            }
            1
        }
        Some(Focus::Search) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use crate::user_words::tests::{lists, Fake};

    fn text(h: *mut SjUserWords, which: u32, of: u64) -> Option<String> {
        let mut n = 9;
        // SAFETY: `h` is live; what is given is read at once.
        unsafe {
            let p = sj_user_words_text(h, which, of, &mut n);
            assert!(!p.is_null() || n == 0);
            (!p.is_null()).then(|| String::from_utf16(std::slice::from_raw_parts(p, n as usize)).unwrap())
        }
    }

    /// Runs what the window is to run, with `host` in place of the input method.
    fn serve(h: *mut SjUserWords, host: &mut Fake) {
        // SAFETY: `h` is live, and each job and reply is used once.
        unsafe {
            loop {
                let job = sj_user_words_take_job(h);
                if job.is_null() {
                    return;
                }
                let reply = Box::from_raw(job).0.run(host);
                sj_user_words_take(h, Box::into_raw(Box::new(SjUserWordsReply(reply))));
            }
        }
    }

    /// The job that there has to be.
    fn job(h: *mut SjUserWords) -> Job {
        // SAFETY: `h` is live, and the job is used once.
        unsafe {
            let j = sj_user_words_take_job(h);
            assert!(!j.is_null(), "there is a job");
            Box::from_raw(j).0
        }
    }

    fn rows(h: *mut SjUserWords) -> Vec<(u32, u32, u64)> {
        let mut n = 9;
        // SAFETY: `h` is live; what is given is copied at once.
        unsafe {
            let p = sj_user_words_edits(h, &mut n);
            std::slice::from_raw_parts(p, n as usize).iter().map(|e| (e.what, e.at, e.row)).collect()
        }
    }

    /// One visit to the page through the C ABI. Everything that held a word is zeroed: the list that a newer one replaces, a reply that came too late or to a
    /// window that is gone, the page that is left, and the window that is closed with the page open.
    #[test]
    fn a_visit_through_the_c_abi_leaves_no_word_behind() {
        set_may_list(true);
        let mut host = Fake::new(&["閱心", "閱薪", "一心"]);
        host.status.unreadable = 2;
        // SAFETY: `h` is live until it is freed, and used by this thread only.
        unsafe {
            let h = sj_user_words_new();
            assert_eq!(text(h, TEXT_SUMMARY, 0).as_deref(), Some("讀取中…"));
            sj_user_words_count(h);
            serve(h, &mut host);
            assert_eq!(text(h, TEXT_SUMMARY, 0).as_deref(), Some("3 個"));
            assert!(sj_user_words_state(h) == 0 && lists(&host) == 0, "the first level asks for no word");
            sj_user_words_open(h);
            assert_eq!((sj_user_words_state(h), text(h, TEXT_PLACEHOLDER, 0).as_deref()), (STATE_OPEN | STATE_LIST | STATE_CAN_CHANGE, Some("讀取中…")));

            let w = Watch::new(&["閱心", "ㄩㄝˋ"]);
            serve(h, &mut host);
            assert_eq!(sj_user_words_state(h), STATE_OPEN | STATE_LIST | STATE_CAN_CHANGE | STATE_CAN_CLEAR | STATE_CAN_ADD);
            assert_eq!((text(h, TEXT_PLACEHOLDER, 0), text(h, TEXT_MESSAGE, 0)), (None, None));
            assert_eq!((text(h, TEXT_NOTICE, 0).as_deref(), text(h, TEXT_NOTICE_BUTTON, 0).as_deref()), (Some("有 2 行沒有使用。"), Some("刪除這些行…")));
            assert_eq!((text(h, TEXT_NOTICE, 1), text(h, TEXT_NOTICE, u64::MAX), text(h, 10, 0)), (None, None, None));
            assert_eq!((sj_user_words_notice_button(h, 0), sj_user_words_notice_button(h, 1)), (1, 0));
            let e = rows(h);
            assert_eq!(e.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(), [(2, 0), (2, 1), (2, 2)]);
            assert!(rows(h).is_empty(), "once");
            assert_eq!(freed::seen(), 0, "the list came in");
            drop(w);
            assert_eq!((text(h, TEXT_WORD, e[0].2).as_deref(), text(h, TEXT_READING, e[0].2).as_deref()), (Some("閱心"), Some("ㄩㄝˋ ㄒㄧㄣ")));
            assert_eq!((text(h, TEXT_WORD, 0), sj_user_words_row(h, 0), sj_user_words_row(h, e[0].2)), (None, 0, ROW_CAN_REMOVE));

            let _w = Watch::new(&["閱心", "ㄩㄝˋ"]);
            let search = utf16_of("心");
            sj_user_words_search(h, search.as_ptr(), 1);
            assert_eq!(rows(h), [(1, 1, e[1].2)]);
            sj_user_words_search(h, ptr::null(), 0);
            assert_eq!(rows(h), [(2, 1, e[1].2)]);
            sj_user_words_press(h, 0);
            sj_user_words_press(h, 6);
            assert_eq!(text(h, TEXT_CONFIRM_TITLE, 0), None, "no such button");
            sj_user_words_press(h, 1);
            assert_eq!(text(h, TEXT_CONFIRM_TITLE, 0).as_deref(), Some("要刪除沒有使用的 2 行嗎？"));
            assert_eq!(text(h, TEXT_CONFIRM_BUTTON, 0).as_deref(), Some("刪除"));
            sj_user_words_answer(h, 0);
            assert_eq!(text(h, TEXT_CONFIRM_BODY, 0), None);
            assert_eq!((sj_user_words_remove(h, e[1].2), sj_user_words_row(h, e[1].2)), (1, 0));
            serve(h, &mut host);
            assert!(host.has_only(&["閱心", "一心"]));
            let mut row = 0;
            assert_eq!((sj_user_words_take_focus(h, &mut row), row), (1, e[2].2));
            assert_eq!((sj_user_words_take_focus(h, &mut row), rows(h)), (0, vec![(1, 1, e[1].2)]));
            assert_eq!(freed::seen(), 0, "the first list went when the second came");

            // A reply that nobody waits for any more, and one whose window is gone.
            host.version += 1;
            sj_user_words_foreground(h);
            let check = job(h);
            sj_user_words_take(h, Box::into_raw(Box::new(SjUserWordsReply(check.run(&mut host)))));
            let late = job(h);
            sj_user_words_clear(h);
            sj_user_words_answer(h, 1);
            sj_user_words_take(h, Box::into_raw(Box::new(SjUserWordsReply(late.run(&mut host)))));
            sj_user_words_take(h, sj_user_words_give_up(sj_user_words_take_job(h)));
            assert_eq!(text(h, TEXT_MESSAGE, 0).as_deref(), Some("不確定有沒有清掉，請再試一次。"));
            sj_user_words_press(h, 5);
            sj_user_words_reply_free(Box::into_raw(Box::new(SjUserWordsReply(job(h).run(&mut host)))));
            assert_eq!(freed::seen(), 0, "replies");

            assert_eq!((sj_user_words_leave(h), sj_user_words_state(h)), (1, 0));
            sj_user_words_open(h);
            serve(h, &mut host);
            assert_eq!(rows(h).len(), 2);
            sj_user_words_free(h);
            assert_eq!(freed::seen(), 0, "the window closed with the list open");
            drop(std::hint::black_box(utf16_of("閱心")));
            assert_eq!(freed::seen(), 1, "the watch works");
        }
    }

    /// A word that is typed in and a file, through the C ABI: the texts, the choices, and nothing left of either, also when the dialog or the window goes first.
    #[test]
    fn a_word_and_a_file_through_the_c_abi_leave_nothing_behind() {
        use crate::user_words::tests::PATH;
        set_may_list(true);
        let mut host = Fake::new(&["一心"]);
        host.file = Ok("ㄩㄝˋ ㄒㄧㄣ\t閱薪\n閱\n".repeat(200).into());
        let path: Vec<u16> = PATH.encode_utf16().chain([0]).collect();
        let (word, reading) = (utf16_of("閱心"), utf16_of("ㄩㄝˋ  ㄒㄧㄣ"));
        // SAFETY: `h` is live until it is freed, and used by this thread only.
        unsafe {
            let h = sj_user_words_new();
            sj_user_words_open(h);
            serve(h, &mut host);
            assert_ne!(sj_user_words_state(h) & STATE_CAN_ADD, 0);
            let clean = |host: &mut Fake| {
                // What the test's host has of it is its own.
                let _p = freed::pause();
                host.asked = Vec::new();
            };
            let _w = Watch::new(&["閱心", "閱薪", "ㄩㄝˋ", "詞.tsv"]);
            sj_user_words_add(h, word.as_ptr(), 2, reading.as_ptr(), reading.len() as u32);
            assert_eq!(sj_user_words_state(h) & (STATE_CAN_ADD | STATE_CAN_CHANGE), 0);
            serve(h, &mut host);
            clean(&mut host);
            assert_eq!((text(h, TEXT_MESSAGE, 0).as_deref(), sj_user_words_take_added(h), sj_user_words_take_added(h)), (Some("已加入自訂詞。"), 1, 0));

            assert_eq!((sj_user_words_import_state(h), text(h, TEXT_IMPORT_SUMMARY, 0)), (0, None));
            assert_eq!((sj_user_words_import_file(h, path.as_ptr()), sj_user_words_import_state(h)), (1, IMPORT_OPEN | IMPORT_LOOKING));
            serve(h, &mut host);
            clean(&mut host);
            assert_eq!(sj_user_words_import_state(h), IMPORT_OPEN | IMPORT_HAS_FILE | IMPORT_CAN_CONFIRM);
            assert_eq!(text(h, TEXT_IMPORT_SUMMARY, 0).as_deref(), Some("新增 1　重複 199　無效 200　超出上限 0"));
            assert_eq!((text(h, TEXT_IMPORT_ROW, 0).as_deref(), text(h, TEXT_IMPORT_ROW, 64), text(h, TEXT_IMPORT_ROW, u64::MAX)), (Some("第 2 行：要剛好有詞和注音兩欄"), None, None));
            assert_eq!((text(h, TEXT_IMPORT_MORE, 0).as_deref(), text(h, TEXT_IMPORT_NOTE, 0)), (Some("另外還有 136 行也無效，沒有列出。"), None));
            sj_user_words_import_how(h, 256, 0);
            sj_user_words_import_how(h, 1, 1);
            assert_ne!(sj_user_words_import_state(h) & IMPORT_LOOKING, 0);
            // Closed while it is looked at: the job is the last that has the file.
            let late = job(h);
            sj_user_words_import_cancel(h);
            assert_eq!(sj_user_words_import_state(h), 0);
            sj_user_words_take(h, Box::into_raw(Box::new(SjUserWordsReply(late.run(&mut host)))));
            drop(late);
            clean(&mut host);
            assert_eq!((sj_user_words_import_confirm(h), freed::seen()), (0, 0), "given up");

            sj_user_words_import_file(h, path.as_ptr());
            serve(h, &mut host);
            assert_eq!((sj_user_words_import_confirm(h), sj_user_words_import_state(h)), (1, 0));
            serve(h, &mut host);
            clean(&mut host);
            assert_eq!(text(h, TEXT_MESSAGE, 0).as_deref(), Some("已加入 1 個詞。"));
            assert_eq!(sj_user_words_state(h) & STATE_MESSAGE_ERROR, 0, "success message is not an error");
            assert!(host.has_only(&["閱薪", "閱心", "一心"]));

            // Invalid add sets STATE_MESSAGE_ERROR so the UI can style the error message semantically.
            let empty: [u16; 0] = [];
            sj_user_words_add(h, empty.as_ptr(), 0, empty.as_ptr(), 0);
            assert_ne!(sj_user_words_state(h) & STATE_MESSAGE_ERROR, 0, "error message sets STATE_MESSAGE_ERROR");

            // No path, and the window closed with a file open.
            sj_user_words_import_file(h, ptr::null());
            sj_user_words_import_cancel(h);
            sj_user_words_import_file(h, path.as_ptr());
            serve(h, &mut host);
            sj_user_words_free(h);
            clean(&mut host);
            assert_eq!(freed::seen(), 0);
        }
    }

    /// Without the input method, away from Windows, or with a null pointer, nothing hangs and nothing is read.
    #[test]
    fn null_pointers_and_jobs_that_cannot_run() {
        let null = ptr::null_mut();
        let mut n = 7;
        // SAFETY: null is allowed everywhere; `h` is live until it is freed.
        unsafe {
            sj_user_words_count(null);
            sj_user_words_open(null);
            sj_user_words_foreground(null);
            sj_user_words_search(null, ptr::null(), 0);
            sj_user_words_add(null, ptr::null(), 0, ptr::null(), 0);
            sj_user_words_import_how(null, 0, 0);
            sj_user_words_import_cancel(null);
            assert_eq!((sj_user_words_import_file(null, ptr::null()), sj_user_words_import_confirm(null), sj_user_words_import_state(null), sj_user_words_take_added(null)), (0, 0, 0, 0));
            sj_user_words_take(null, ptr::null_mut());
            assert!(sj_user_words_take_job(null).is_null() && sj_user_words_run(ptr::null_mut()).is_null());
            assert!(sj_user_words_text(null, 0, 0, &mut n).is_null() && n == 0 && sj_user_words_text(null, 0, 0, ptr::null_mut()).is_null());
            assert_eq!((sj_user_words_leave(null), sj_user_words_state(null), sj_user_words_row(null, 0)), (1, 0, 0));
            sj_user_words_free(null);
            #[cfg(not(windows))]
            {
                let h = sj_user_words_new();
                sj_user_words_count(h);
                sj_user_words_take(h, sj_user_words_run(sj_user_words_take_job(h)));
                assert_eq!(text(h, TEXT_SUMMARY, 0).as_deref(), Some("讀不到"));
                sj_user_words_free(h);
            }
        }
    }
}
