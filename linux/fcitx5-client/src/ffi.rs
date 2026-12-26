//! The C ABI the fcitx5 addon calls (LINUX-C5 §2.2 item 1; `include/bopomola_client.h`). Rules:
//! - every function body runs under `catch_unwind` with a silent panic hook; a panic gives the pass-through answer (and drops
//!   the connection), never an unwind into C++;
//! - handles are opaque and owned by Rust: `BopomolaClient`, `BopomolaCtx` and `BopomolaOut` are freed only by their own
//!   `_free` (NULL is accepted); an `Out`'s strings are borrowed (pointer, length; UTF-8, not NUL-terminated) until that `Out`
//!   is freed;
//! - Rust keeps no pointer the C++ side passes in (the program name is copied and cleaned at once);
//! - only the thread that made the client may use it (checked on every call: another thread gets the pass-through answer).

use crate::addon::{self, Client, Ctx, PASS};
use shanjie_win_proto::Out;
use std::ffi::c_int;
use std::os::fd::IntoRawFd;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

/// The engine file `--socket` is started from: fixed when the addon is built (`BOPOMOLA_ENGINE_PATH`, else the packaged
/// `/usr/libexec/bopomola-engine`); never the environment, `PATH` or `/proc/self/exe` (that is fcitx5).
const ENGINE: &str = match option_env!("BOPOMOLA_ENGINE_PATH") {
    Some(p) => p,
    None => "/usr/libexec/bopomola-engine",
};

/// An answer as the C++ side shows it.
pub struct BopomolaOut {
    commit: String,
    preedit: String,
    /// The caret as a byte offset into `preedit`.
    cursor: usize,
    /// What the user marked, as byte offsets into `preedit`.
    mark: Option<(usize, usize)>,
    candidates: Vec<String>,
    selected: i32,
    vertical: bool,
    candidate_keys: u8,
}

/// A UTF-16 caret as a UTF-8 byte offset (clamped to the end).
fn byte_cursor(s: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        if units >= utf16 {
            return i;
        }
        units += c.len_utf16();
    }
    s.len()
}

impl BopomolaOut {
    fn from(o: &Out) -> Self {
        let preedit = String::from_utf16_lossy(&o.preedit);
        let from = o.active_span_utf16_start as usize;
        let mark = (byte_cursor(&preedit, from), byte_cursor(&preedit, from.saturating_add(o.active_span_utf16_len as usize)));
        BopomolaOut {
            commit: String::from_utf16_lossy(&o.commit),
            mark: Some(mark).filter(|(from, to)| o.user_word_marking && from < to),
            cursor: byte_cursor(&preedit, o.cursor_utf16 as usize),
            preedit,
            candidates: o.candidates.iter().map(|c| String::from_utf16_lossy(c)).collect(),
            selected: o.candidate_selected,
            vertical: o.candidate_vertical != 0,
            candidate_keys: o.candidate_keys,
        }
    }
}

fn quiet() {
    // Not in the unit tests: the hook is process-wide, so it would also hide the message of every other test's failed assertion.
    #[cfg(not(test))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        // A panic message may hold typed text (R2): this library's panics print nothing. The hook is this library's own copy of std.
        ONCE.call_once(|| std::panic::set_hook(Box::new(|_| {})));
    }
}

/// `f` on the client (and context) from the client's own thread, under `catch_unwind`; `fail` otherwise.
fn with<T>(c: *mut Client, fail: T, f: impl FnOnce(&mut Client) -> T) -> T {
    // SAFETY: the C++ side passes the pointer bopomola_client_new returned, or NULL.
    let Some(client) = (unsafe { c.as_mut() }) else { return fail };
    if !client.on_own_thread() {
        return fail;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut *client))) {
        Ok(v) => v,
        Err(_) => {
            client.disconnect();
            fail
        }
    }
}

/// Read-only `f` on the client from the client's own thread, under `catch_unwind`; `fail` otherwise.
fn with_ref<T>(c: *const Client, fail: T, f: impl FnOnce(&Client) -> T) -> T {
    // SAFETY: the C++ side passes the pointer bopomola_client_new returned, or NULL.
    let Some(client) = (unsafe { c.as_ref() }) else { return fail };
    if !client.on_own_thread() {
        return fail;
    }
    catch_unwind(AssertUnwindSafe(|| f(client))).unwrap_or(fail)
}

/// The bytes of a (pointer, length) the C++ side passes for this call only.
fn bytes<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: the caller passes a buffer of `len` bytes alive for the duration of this call; it is copied before return.
        unsafe { std::slice::from_raw_parts(p, len) }
    }
}

fn give(out: *mut *mut BopomolaOut, o: Option<Out>) {
    if out.is_null() {
        return;
    }
    let v = o.map_or(std::ptr::null_mut(), |o| Box::into_raw(Box::new(BopomolaOut::from(&o))));
    // SAFETY: `out` is a valid out pointer from the caller.
    unsafe { *out = v };
}

fn clear(out: *mut *mut BopomolaOut) {
    if !out.is_null() {
        // SAFETY: valid out pointer.
        unsafe { *out = std::ptr::null_mut() };
    }
}

#[no_mangle]
pub extern "C" fn bopomola_client_new() -> *mut Client {
    quiet();
    catch_unwind(|| {
        let path = crate::sys::socket_path(std::env::var_os("XDG_RUNTIME_DIR").as_deref());
        Box::into_raw(Box::new(Client::new(path, PathBuf::from(ENGINE), cfg!(feature = "dev"))))
    })
    .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "C" fn bopomola_client_free(c: *mut Client) {
    if c.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: a pointer from bopomola_client_new, freed once.
        drop(unsafe { Box::from_raw(c) });
    }));
}

#[no_mangle]
pub extern "C" fn bopomola_ctx_new(c: *mut Client) -> *mut Ctx {
    with(c, std::ptr::null_mut(), |c| Box::into_raw(Box::new(c.new_ctx())))
}

#[no_mangle]
pub extern "C" fn bopomola_ctx_free(x: *mut Ctx) {
    if x.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: a pointer from bopomola_ctx_new, freed once.
        drop(unsafe { Box::from_raw(x) });
    }));
}

/// `f` on a live context; `fail` for NULL.
fn ctx<'a>(x: *mut Ctx) -> Option<&'a mut Ctx> {
    // SAFETY: the C++ side passes a pointer from bopomola_ctx_new, or NULL.
    unsafe { x.as_mut() }
}

#[no_mangle]
pub extern "C" fn bopomola_key(
    c: *mut Client,
    x: *mut Ctx,
    sym: u32,
    code: u32,
    states: u32,
    release: bool,
    time: u32,
    caps: u64,
    program: *const u8,
    program_len: usize,
    out: *mut *mut BopomolaOut,
) -> u32 {
    clear(out);
    with(c, PASS, |c| {
        let Some(x) = ctx(x) else { return PASS };
        let (flags, o) = c.key_at(x, sym, code, states, release, time, caps, bytes(program, program_len));
        give(out, o);
        flags
    })
}

#[no_mangle]
pub extern "C" fn bopomola_pick(c: *mut Client, x: *mut Ctx, index: u32, caps: u64, program: *const u8, program_len: usize, out: *mut *mut BopomolaOut) -> u32 {
    clear(out);
    with(c, PASS, |c| {
        let Some(x) = ctx(x) else { return PASS };
        let (flags, o) = c.pick(x, index, caps, bytes(program, program_len));
        give(out, o);
        flags
    })
}

#[no_mangle]
pub extern "C" fn bopomola_tick(c: *mut Client, x: *mut Ctx, out: *mut *mut BopomolaOut) -> u32 {
    clear(out);
    with(c, PASS, |c| {
        let Some(x) = ctx(x) else { return PASS };
        let (flags, o) = c.tick(x);
        give(out, o);
        flags
    })
}

#[no_mangle]
pub extern "C" fn bopomola_update(c: *mut Client, x: *mut Ctx, caps: u64, program: *const u8, program_len: usize) -> u32 {
    with(c, PASS, |c| ctx(x).map_or(PASS, |x| c.update(x, caps, bytes(program, program_len))))
}

#[no_mangle]
pub extern "C" fn bopomola_focus_in(c: *mut Client, x: *mut Ctx, program: *const u8, program_len: usize) {
    with(c, (), |c| {
        if let Some(x) = ctx(x) {
            c.focus_in(x, bytes(program, program_len));
        }
    })
}

#[no_mangle]
pub extern "C" fn bopomola_release(c: *mut Client, x: *mut Ctx) -> u32 {
    with(c, PASS, |c| ctx(x).map_or(PASS, |x| c.release(x)))
}

#[no_mangle]
pub extern "C" fn bopomola_ascii(x: *const Ctx) -> bool {
    // SAFETY: a pointer from bopomola_ctx_new, or NULL.
    catch_unwind(AssertUnwindSafe(|| unsafe { x.as_ref() }.is_some_and(Ctx::ascii))).unwrap_or(false)
}

/// What to show beside the composition: one of a few fixed texts, which stay valid. It can change with any call that takes `x`.
#[no_mangle]
pub extern "C" fn bopomola_hint(x: *const Ctx, ptr: *mut *const u8, len: *mut usize) {
    // SAFETY: a pointer from bopomola_ctx_new, or NULL.
    let hint = catch_unwind(AssertUnwindSafe(|| unsafe { x.as_ref() }.map_or("", Ctx::hint))).unwrap_or("");
    lend(hint, ptr, len);
}

#[no_mangle]
pub extern "C" fn bopomola_full_width_enabled(c: *const Client) -> bool {
    with_ref(c, false, Client::full_width_enabled)
}

#[no_mangle]
pub extern "C" fn bopomola_full_width(c: *const Client, x: *const Ctx) -> bool {
    with_ref(c, false, |c| {
        // SAFETY: the C++ side passes a pointer from bopomola_ctx_new, or NULL.
        unsafe { x.as_ref() }.is_some_and(|x| c.full_width(x))
    })
}

#[no_mangle]
pub extern "C" fn bopomola_toggle_full_width(
    c: *mut Client,
    x: *mut Ctx,
    caps: u64,
    program: *const u8,
    program_len: usize,
) -> u32 {
    with(c, PASS, |c| ctx(x).map_or(PASS, |x| c.toggle_full_width(x, caps, bytes(program, program_len))))
}

#[no_mangle]
pub extern "C" fn bopomola_simplified_output(c: *const Client) -> bool {
    with_ref(c, false, Client::simplified_output)
}

#[no_mangle]
pub extern "C" fn bopomola_toggle_simplified_output(
    c: *mut Client,
    x: *mut Ctx,
    caps: u64,
    program: *const u8,
    program_len: usize,
) -> u32 {
    with(c, PASS, |c| ctx(x).map_or(PASS, |x| c.toggle_simplified_output(x, caps, bytes(program, program_len))))
}

/// The engine's doorbell, once per connection; the caller owns (and closes) the descriptor. -1: none.
#[no_mangle]
pub extern "C" fn bopomola_take_bell(c: *mut Client) -> c_int {
    with(c, -1, |c| c.take_bell().map_or(-1, IntoRawFd::into_raw_fd))
}

#[no_mangle]
pub extern "C" fn bopomola_reap(c: *mut Client) -> bool {
    with(c, false, Client::reap)
}

#[no_mangle]
pub extern "C" fn bopomola_settings_read(c: *mut Client, out: *mut addon::QuickSettings) -> bool {
    if out.is_null() {
        return false;
    }
    with(c, false, |c| {
        let v = c.settings_read();
        // SAFETY: `out` is a non-null writable pointer provided by the caller.
        unsafe { *out = v };
        true
    })
}

#[no_mangle]
pub extern "C" fn bopomola_settings_apply_async(
    c: *mut Client,
    prev: *const addon::QuickSettings,
    next: *const addon::QuickSettings,
) -> bool {
    if prev.is_null() || next.is_null() {
        return false;
    }
    with(c, false, |c| {
        // SAFETY: `prev` and `next` are non-null readable pointers valid for this call.
        let (p, n) = unsafe { (*prev, *next) };
        c.settings_apply_async(p, n)
    })
}

#[no_mangle]
pub extern "C" fn bopomola_out_free(o: *mut BopomolaOut) {
    if o.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: a pointer handed out by `give`, freed once.
        drop(unsafe { Box::from_raw(o) });
    }));
}

fn out<'a>(o: *const BopomolaOut) -> Option<&'a BopomolaOut> {
    // SAFETY: a pointer handed out by `give` and not yet freed, or NULL.
    unsafe { o.as_ref() }
}

fn lend(s: &str, ptr: *mut *const u8, len: *mut usize) {
    if !ptr.is_null() && !len.is_null() {
        // SAFETY: valid out pointers from the caller.
        unsafe {
            *ptr = s.as_ptr();
            *len = s.len();
        }
    }
}

#[no_mangle]
pub extern "C" fn bopomola_out_commit(o: *const BopomolaOut, ptr: *mut *const u8, len: *mut usize) {
    lend(out(o).map_or("", |o| o.commit.as_str()), ptr, len);
}

#[no_mangle]
pub extern "C" fn bopomola_out_preedit(o: *const BopomolaOut, ptr: *mut *const u8, len: *mut usize) {
    lend(out(o).map_or("", |o| o.preedit.as_str()), ptr, len);
}

#[no_mangle]
pub extern "C" fn bopomola_out_cursor(o: *const BopomolaOut) -> usize {
    out(o).map_or(0, |o| o.cursor)
}

/// What the user marked: `*from` to `*to` of the preedit. False: nothing, and neither is written.
#[no_mangle]
pub extern "C" fn bopomola_out_mark(o: *const BopomolaOut, from: *mut usize, to: *mut usize) -> bool {
    let Some(mark) = out(o).and_then(|o| o.mark) else { return false };
    if from.is_null() || to.is_null() {
        return false;
    }
    // SAFETY: valid out pointers from the caller.
    unsafe { (*from, *to) = mark };
    true
}

#[no_mangle]
pub extern "C" fn bopomola_out_candidate_count(o: *const BopomolaOut) -> usize {
    out(o).map_or(0, |o| o.candidates.len())
}

#[no_mangle]
pub extern "C" fn bopomola_out_candidate(o: *const BopomolaOut, i: usize, ptr: *mut *const u8, len: *mut usize) -> bool {
    match out(o).and_then(|o| o.candidates.get(i)) {
        Some(s) => {
            lend(s, ptr, len);
            true
        }
        None => {
            lend("", ptr, len);
            false
        }
    }
}

/// The selected candidate, or -1: the passive prediction row (or no list).
#[no_mangle]
pub extern "C" fn bopomola_out_selected(o: *const BopomolaOut) -> i32 {
    out(o).map_or(-1, |o| o.selected)
}

#[no_mangle]
pub extern "C" fn bopomola_out_vertical(o: *const BopomolaOut) -> bool {
    out(o).is_some_and(|o| o.vertical)
}

/// The label of candidate `i`. With a selection: the keys that pick, on the row it is in, nine cells to a row (a column of an expanded vertical window;
/// docs/spec/keys-and-composition.md §4.1, §4.3): 1-9 or the letters, as `Out.candidate_keys` says (§4.1.6). The passive prediction row: the Tab glyph on
/// its first cell. Empty for every other cell.
#[no_mangle]
pub extern "C" fn bopomola_out_candidate_label(o: *const BopomolaOut, i: usize, ptr: *mut *const u8, len: *mut usize) {
    let label = match out(o) {
        Some(o) if i < o.candidates.len() => match usize::try_from(o.selected) {
            Ok(selected) => {
                let row = if o.candidate_keys == 1 { "ASDFGHJKL" } else { "123456789" };
                i.checked_sub(selected / 9 * 9).and_then(|k| row.get(k..=k)).unwrap_or("")
            }
            Err(_) if i == 0 => "\u{21e5}",
            Err(_) => "",
        },
        _ => "",
    };
    lend(label, ptr, len);
}

/// The flag values the header names, checked against `addon` so the two never drift.
const _: () = {
    assert!(addon::PASS == 0 && addon::EAT == 1 && addon::APPLY == 2 && addon::CLEAR == 4 && addon::END == 8);
    assert!(addon::POLL == 16 && addon::MODE == 32 && addon::REAP == 64 && addon::FULL_WIDTH == 128 && addon::SIMPLIFIED == 256);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_carets_become_byte_offsets() {
        assert_eq!(byte_cursor("測試", 0), 0);
        assert_eq!(byte_cursor("測試", 1), 3);
        assert_eq!(byte_cursor("測試", 2), 6);
        assert_eq!(byte_cursor("a😀b", 3), 5);
        assert_eq!(byte_cursor("ab", 9), 2);
    }

    /// docs/spec/keys-and-composition.md §4.1.6: the C++ side labels an open window by what the engine's answer says.
    #[test]
    fn the_answer_says_which_keys_pick() {
        for (keys, second) in [(0u8, "2"), (1, "S")] {
            let o = BopomolaOut::from(&Out { candidate_selected: 0, candidate_total: 2, candidate_keys: keys, candidates: vec![vec![0x5B57], vec![0x81EA]], ..answer("字") });
            assert_eq!((bopomola_out_selected(&o), label(&o, 1).as_str()), (0, second));
        }
    }

    #[test]
    fn what_is_marked_is_given_in_bytes() {
        let mark = |o: &Out| {
            let o = BopomolaOut::from(o);
            let (mut from, mut to) = (99, 99);
            let there = bopomola_out_mark(&o, &mut from, &mut to);
            assert!(there || (from, to) == (99, 99));
            there.then(|| o.preedit[from..to].to_string())
        };
        // One character of two units and four bytes in front.
        let o = answer("\u{20BB7}在測試字");
        for (start, len, want) in [(3, 2, "測試"), (0, 3, "\u{20BB7}在"), (0, 6, "\u{20BB7}在測試字"), (5, 9, "字"), (2, u32::MAX, "在測試字")] {
            let marked = Out { user_word_marking: true, active_span_utf16_start: start, active_span_utf16_len: len, ..o.clone() };
            assert_eq!(mark(&marked).as_deref(), Some(want), "{start} {len}");
            // The word that is worked on is none of the C++ side's business.
            assert_eq!(mark(&Out { user_word_marking: false, ..marked }), None);
        }
        assert_eq!(mark(&Out { user_word_marking: true, active_span_utf16_start: 9, active_span_utf16_len: 1, ..o }), None, "past the end");
    }

    #[test]
    fn null_handles_are_harmless() {
        let mut o: *mut BopomolaOut = std::ptr::dangling_mut();
        assert_eq!(bopomola_key(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, 0, false, 0, 0, std::ptr::null(), 0, &mut o), PASS);
        assert!(o.is_null());
        bopomola_out_free(std::ptr::null_mut());
        bopomola_ctx_free(std::ptr::null_mut());
        bopomola_client_free(std::ptr::null_mut());
        assert_eq!(bopomola_out_selected(std::ptr::null()), -1);
        let (mut p, mut n) = (std::ptr::null(), 7usize);
        bopomola_out_commit(std::ptr::null(), &mut p, &mut n);
        assert_eq!(n, 0);
        n = 7;
        bopomola_hint(std::ptr::null(), &mut p, &mut n);
        assert_eq!(n, 0);
        let (mut from, mut to) = (7usize, 7usize);
        assert!(!bopomola_out_mark(std::ptr::null(), &mut from, &mut to) && (from, to) == (7, 7));
        assert!(!bopomola_full_width_enabled(std::ptr::null()));
        assert!(!bopomola_full_width(std::ptr::null(), std::ptr::null()));
        assert_eq!(bopomola_toggle_full_width(std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null(), 0), PASS);
        assert!(!bopomola_simplified_output(std::ptr::null()));
        assert_eq!(bopomola_toggle_simplified_output(std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null(), 0), PASS);
        assert_eq!(bopomola_release(std::ptr::null_mut(), std::ptr::null_mut()), PASS);
        assert_eq!(bopomola_take_bell(std::ptr::null_mut()), -1);
    }

    /// An answer with this composition and the cursor at its end.
    fn answer(preedit: &str) -> Out {
        let preedit: Vec<u16> = preedit.encode_utf16().collect();
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            cursor_utf16: preedit.len() as u32,
            preedit,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 1,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 1,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: vec![],
        }
    }

    /// The label of cell `i`, as the C++ side reads it.
    fn label(o: &BopomolaOut, i: usize) -> String {
        let (mut p, mut len) = (std::ptr::null(), 7usize);
        bopomola_out_candidate_label(o, i, &mut p, &mut len);
        // SAFETY: the function lends `len` bytes of a static string.
        String::from_utf8(unsafe { std::slice::from_raw_parts(p, len) }.to_vec()).unwrap()
    }

    /// The labels of `n` candidates with `selected` selected and `candidate_keys` picking.
    fn labels(n: usize, selected: i32, candidate_keys: u8) -> Vec<String> {
        let o = BopomolaOut { commit: String::new(), preedit: "字".into(), cursor: 0, mark: None, candidates: vec!["字".into(); n], selected, vertical: false, candidate_keys };
        assert_eq!(label(&o, n), "", "no cell, no label");
        (0..n).map(|i| label(&o, i)).collect()
    }

    #[test]
    fn the_labels_stand_on_the_row_the_keys_pick_in() {
        // The cells, the selected one, the first one of its row.
        for (n, selected, first) in [
            (2, 1, 0), (9, 8, 0), (27, 0, 0), (27, 8, 0), (27, 9, 9), (27, 17, 9), (27, 26, 18),
            (45, 0, 0), (45, 8, 0), (45, 9, 9), (45, 17, 9), (45, 26, 18), (45, 44, 36),
            (40, 38, 36), (20, 19, 18),
        ] {
            for (keys, row) in [(0, "123456789"), (1, "ASDFGHJKL")] {
                let mut want = vec![String::new(); n];
                for (cell, key) in want[first..].iter_mut().zip(row.chars()) {
                    *cell = key.to_string();
                }
                assert_eq!(labels(n, selected, keys), want, "{n} cells, {selected} selected");
            }
        }
        assert_eq!(labels(3, -1, 1), ["\u{21e5}", "", ""], "the passive prediction row");
        let (mut p, mut len) = (std::ptr::null(), 7usize);
        bopomola_out_candidate_label(std::ptr::null(), 0, &mut p, &mut len);
        assert_eq!(len, 0);
    }

    #[test]
    fn another_thread_gets_pass_through() {
        let c = bopomola_client_new();
        let x = bopomola_ctx_new(c);
        assert!(!x.is_null());
        let (cp, xp) = (c as usize, x as usize);
        let r = std::thread::spawn(move || {
            let mut qs = addon::QuickSettings { key_scheme: 2, prediction: 1, rerank: 1, candidate_vertical: 1 };
            bopomola_ctx_new(cp as *mut Client).is_null()
                && bopomola_update(cp as *mut Client, xp as *mut Ctx, 0, std::ptr::null(), 0) == PASS
                && bopomola_release(cp as *mut Client, xp as *mut Ctx) == PASS
                && bopomola_take_bell(cp as *mut Client) == -1
                && !bopomola_settings_read(cp as *mut Client, &mut qs)
                && !bopomola_settings_apply_async(cp as *mut Client, &qs, &qs)
                && !bopomola_full_width_enabled(cp as *const Client)
                && !bopomola_full_width(cp as *const Client, xp as *const Ctx)
                && bopomola_toggle_full_width(cp as *mut Client, xp as *mut Ctx, 0, std::ptr::null(), 0) == PASS
                && !bopomola_simplified_output(cp as *const Client)
                && bopomola_toggle_simplified_output(cp as *mut Client, xp as *mut Ctx, 0, std::ptr::null(), 0) == PASS
        });
        assert!(r.join().unwrap());
        assert!(!bopomola_full_width(c, std::ptr::null()));
        assert!(!bopomola_full_width(std::ptr::null(), x));
        assert_eq!(bopomola_toggle_full_width(c, std::ptr::null_mut(), 0, std::ptr::null(), 0), PASS);
        assert_eq!(bopomola_toggle_full_width(std::ptr::null_mut(), x, 0, std::ptr::null(), 0), PASS);
        assert_eq!(bopomola_toggle_simplified_output(c, std::ptr::null_mut(), 0, std::ptr::null(), 0), PASS);
        assert_eq!(bopomola_toggle_simplified_output(std::ptr::null_mut(), x, 0, std::ptr::null(), 0), PASS);
        let mut qs = addon::QuickSettings { key_scheme: 2, prediction: 1, rerank: 1, candidate_vertical: 1 };
        assert!(!bopomola_settings_read(std::ptr::null_mut(), &mut qs));
        assert!(!bopomola_settings_read(c, std::ptr::null_mut()));
        assert!(!bopomola_settings_apply_async(std::ptr::null_mut(), &qs, &qs));
        assert!(!bopomola_settings_apply_async(c, std::ptr::null(), &qs));
        assert!(!bopomola_settings_apply_async(c, &qs, std::ptr::null()));
        let bad = addon::QuickSettings { key_scheme: 9, ..qs };
        assert!(!bopomola_settings_apply_async(c, &qs, &bad));
        bopomola_ctx_free(x);
        bopomola_client_free(c);
    }
}
