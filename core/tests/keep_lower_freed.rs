//! docs/spec/privacy.md §6.3: the words the user keeps in lower case are overwritten before their memory is given back: when another list takes their place,
//! when a text is refused half read, and with the engine. The allocator of this test looks at every block as it is freed.
use core::ffi::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::CString;
use std::mem::MaybeUninit;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[path = "common/bytes.rs"]
mod bytes;

/// A word no shipped file has, in the case the engine keeps it in.
const WORD: &[u8] = b"zyxwvutsrqqrstuvwxyz";
/// The blocks the core copies such a list into are smaller.
const LOOKED_AT: usize = 1 << 15;

static WATCHING: AtomicBool = AtomicBool::new(false);
static FREED_WITH_IT: AtomicUsize = AtomicUsize::new(0);
static LOOKED: AtomicUsize = AtomicUsize::new(0);

struct Watch;

#[global_allocator]
static ALLOC: Watch = Watch;

// SAFETY: every call goes to `System` as it came; a block is only read, before it is freed.
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: the caller's contract. Zeroed, so that what an earlier owner left is not taken for this one's.
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if WATCHING.load(Ordering::Relaxed) && (WORD.len()..=LOOKED_AT).contains(&l.size()) {
            let mut copy = [MaybeUninit::uninit(); LOOKED_AT];
            // SAFETY: the block is live until the call below.
            let b = unsafe { bytes::bytes_at(p, l.size(), &mut copy) };
            LOOKED.fetch_add(1, Ordering::Relaxed);
            if b.windows(WORD.len()).any(|w| w.eq_ignore_ascii_case(WORD)) {
                FREED_WITH_IT.fetch_add(1, Ordering::Relaxed);
            }
        }
        // SAFETY: the caller's contract.
        unsafe { System.dealloc(p, l) }
    }
}

/// How many blocks were freed with the word in them while `f` ran.
fn freed(f: impl FnOnce()) -> usize {
    FREED_WITH_IT.store(0, Ordering::Relaxed);
    WATCHING.store(true, Ordering::Relaxed);
    f();
    WATCHING.store(false, Ordering::Relaxed);
    FREED_WITH_IT.load(Ordering::Relaxed)
}

/// `set_english_keep_lower`; its code.
unsafe fn keep(e: *mut ShanjieEngine, words: &[u8]) -> i32 {
    let mut o = std::ptr::null_mut();
    // SAFETY: a live handle and `words` as they are; the output is freed once.
    unsafe {
        let rc = shanjie_engine_set_english_keep_lower(e, words.as_ptr(), words.len(), &mut o);
        shanjie_output_free(o);
        rc
    }
}

#[test]
fn a_list_that_goes_is_overwritten_first() {
    assert_eq!(freed(|| drop(std::hint::black_box(WORD.to_vec()))), 1, "premise: a block with the word is noticed");

    let data = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lexicon");
    let data = CString::new(data.to_str().unwrap()).unwrap();
    // The texts are made before anything is watched and freed after. The last word repeats the first in capitals: its copy goes at once.
    let word = std::str::from_utf8(WORD).unwrap();
    let many: String = (0..400).map(|i| format!("{word}{}{}\n", (b'a' + (i / 26) as u8) as char, (b'a' + (i % 26) as u8) as char)).collect();
    let list = format!("{word}\n{many}{}", word.to_uppercase());
    let refused = format!("{list}\n{word}#");
    let full: String = format!("{list}\n{}", (0..200).map(|i| format!("q{}{} ", (b'a' + (i / 26) as u8) as char, (b'a' + (i % 26) as u8) as char)).collect::<String>());
    let mut e = std::ptr::null_mut();
    // SAFETY: the handle is made, used and freed once, here, on this thread.
    unsafe {
        assert_eq!(shanjie_engine_new(data.as_ptr(), 0, &mut e), 0);
        assert_eq!(freed(|| assert_eq!(keep(e, list.as_bytes()), 0)), 0, "taken in");
        assert_eq!(freed(|| assert_eq!(keep(e, refused.as_bytes()), 2)), 0, "refused at its end");
        assert_eq!(freed(|| assert_eq!(keep(e, full.as_bytes()), 2)), 0, "too many words");
        assert_eq!(freed(|| assert_eq!(keep(e, list.as_bytes()), 0)), 0, "replaced by itself");
        assert_eq!(freed(|| assert_eq!(keep(e, b""), 0)), 0, "emptied");
        assert_eq!(keep(e, list.as_bytes()), 0);
        let before = LOOKED.load(Ordering::Relaxed);
        assert_eq!(freed(|| shanjie_engine_free(e)), 0, "freed with the engine");
        assert!(LOOKED.load(Ordering::Relaxed) > before + 400, "premise: the blocks of the words were looked at");
    }

    // The two ways through the file, as the hosts go.
    use core::english_case::*;
    assert_eq!(freed(|| {
        let mut words = parse_keep_lower_file(format!("{KEEP_LOWER_HEADER_V1}\n").as_bytes()).unwrap();
        wipe_words(&mut words);
    }), 0);
    let file = format!("{KEEP_LOWER_HEADER_V1}\n{list}\n");
    let torn = format!("{file}{word} {word}\n");
    assert_eq!(freed(|| {
        let mut words = parse_keep_lower_file(file.as_bytes()).unwrap();
        assert_eq!(words.len(), 401);
        for mut out in [format_keep_lower_file(&words), format_keep_lower_bulk(&words)] {
            wipe_bytes(&mut out);
        }
        wipe_words(&mut words);
        assert!(parse_keep_lower_file(torn.as_bytes()).is_err());
    }), 0, "the file");
}
