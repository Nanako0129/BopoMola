//! docs/spec/privacy.md §5.2: when a composition has ended, nothing of it is left in memory that is still allocated. The tests inside the core look at
//! the fields they know; this one asks the allocator for every live block under 1 MiB and searches them, through the C functions, with the core built as it
//! ships. Freed memory and the working buffers of the small model (not loaded here) are the spec's exceptions.
use core::ffi::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::{CStr, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "common/bytes.rs"]
mod bytes;

/// Before every block: its neighbors in the list of live blocks, its size, and how far it lies behind the start of the real allocation.
#[repr(C, align(64))]
struct Head {
    prev: *mut Head,
    next: *mut Head,
    size: usize,
    offset: usize,
}

const HEAD: usize = size_of::<Head>();

struct Listed;

#[global_allocator]
static ALLOC: Listed = Listed;
static LOCK: AtomicBool = AtomicBool::new(false);
/// Read and written under `LOCK`.
static mut FIRST: *mut Head = std::ptr::null_mut();

fn locked<R>(f: impl FnOnce() -> R) -> R {
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        std::hint::spin_loop();
    }
    let r = f();
    LOCK.store(false, Ordering::Release);
    r
}

// SAFETY: every block comes from `System` with room for a `Head` in front and at least the alignment asked for; `dealloc` gets the start back from it. New
// blocks are zeroed, so that all of their bytes may be read and what an earlier owner wrote is not found in them.
unsafe impl GlobalAlloc for Listed {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let offset = l.align().max(HEAD);
        // SAFETY: as above; the list is changed under its lock.
        unsafe {
            let start = System.alloc_zeroed(Layout::from_size_align_unchecked(l.size() + offset, offset));
            if start.is_null() {
                return start;
            }
            let block = start.add(offset);
            let head = block.sub(HEAD).cast::<Head>();
            locked(|| {
                head.write(Head { prev: std::ptr::null_mut(), next: FIRST, size: l.size(), offset });
                if !FIRST.is_null() {
                    (*FIRST).prev = head;
                }
                FIRST = head;
            });
            block
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, l: Layout) {
        // SAFETY: `block` came from `alloc` with the same layout; the list is changed under its lock.
        unsafe {
            let head = block.sub(HEAD).cast::<Head>();
            let offset = (*head).offset;
            locked(|| {
                // Read under the lock: another thread may be changing them.
                let (prev, next) = ((*head).prev, (*head).next);
                if prev.is_null() {
                    FIRST = next;
                } else {
                    (*prev).next = next;
                }
                if !next.is_null() {
                    (*next).prev = prev;
                }
            });
            System.dealloc(block.sub(offset), Layout::from_size_align_unchecked(l.size() + offset, offset));
        }
    }
}

/// A piece of what was typed as it can lie in memory. `None` is any byte.
struct Mark(Vec<Option<u8>>);

impl Mark {
    fn text(s: &str) -> Mark {
        Mark(s.bytes().map(Some).collect())
    }
    /// The same as an array of `char`; `_` is any one.
    fn chars(s: &str) -> Mark {
        Mark(s.chars().flat_map(|c| (c as u32).to_le_bytes().map(|b| (c != '_').then_some(b))).collect())
    }
    /// The blocks that hold it, as (size, offset). Blocks of 1 MiB and more are tables of the shipped files. One thread, so the list stands still.
    fn find(&self) -> Vec<(usize, usize)> {
        let first = self.0[0].unwrap();
        let mut found = Vec::with_capacity(256);
        // As large as the blocks that are left out, so it is not searched itself.
        let mut copy = vec![std::mem::MaybeUninit::uninit(); 1 << 20];
        // SAFETY: no other thread allocates or writes; the blocks are live.
        unsafe {
            let mut p = locked(|| FIRST);
            while !p.is_null() {
                let (block, size) = (p.cast::<u8>().add(HEAD), (*p).size);
                if size < 1 << 20 && size >= self.0.len() {
                    let b = bytes::bytes_at(block, size, &mut copy);
                    for i in 0..=size - self.0.len() {
                        if b[i] == first && self.0.iter().zip(&b[i..]).all(|(m, x)| m.is_none_or(|m| m == *x)) && found.len() < found.capacity() {
                            found.push((size, i));
                        }
                    }
                }
                p = (*p).next;
            }
        }
        found
    }
}

/// `assert!` that prints first: the C functions silence the panic messages of the process.
fn check(ok: bool, what: impl Fn() -> String) {
    if !ok {
        println!("{}", what());
        panic!();
    }
}

unsafe fn text_of(o: *mut ShanjieOutput) -> String {
    // SAFETY: an output of the engine, freed once.
    unsafe {
        let s = CStr::from_ptr((*o).preedit).to_str().unwrap().to_string();
        shanjie_output_free(o);
        s
    }
}

/// A key by `kind` (`shanjie.h`); the composition after it.
unsafe fn key(e: *mut ShanjieEngine, kind: u32, ch: char, modifiers: u32) -> String {
    let mut o = std::ptr::null_mut();
    // SAFETY: a live handle.
    unsafe {
        assert_eq!(shanjie_engine_key(e, ShanjieKey { kind, ch: ch as u32, modifiers }, &mut o), 0);
        text_of(o)
    }
}

const CHAR: u32 = 1;
const SPACE: u32 = 2;
const ENTER: u32 = 3;
const BACKSPACE: u32 = 4;
const ESC: u32 = 6;
const ENDS: [&str; 5] = ["Enter", "Esc", "Backspace", "reset, commit", "reset, discard"];

/// Ends the open composition in one of the `ENDS`; whether it is gone.
unsafe fn end_with(e: *mut ShanjieEngine, end: &str) -> bool {
    // SAFETY: a live handle.
    unsafe {
        let one = |kind| (0..200).any(|_| key(e, kind, '\0', 0).is_empty());
        match end {
            "Enter" => one(ENTER),
            "Esc" => one(ESC),
            "Backspace" => one(BACKSPACE),
            _ => {
                let mut o = std::ptr::null_mut();
                assert_eq!(shanjie_engine_reset(e, u32::from(end.ends_with("discard")), &mut o), 0);
                text_of(o).is_empty()
            }
        }
    }
}

/// docs/spec/user-words.md: a word the user added stays, in the list and nowhere else. One that is removed while a composition shows it goes with that
/// composition, although the engine has to know it until then so as not to learn it again (`Engine::barred`).
fn words_of_the_user(path: impl Fn(&str) -> CString) {
    let dir = std::env::temp_dir().join(format!("shanjie-ended-user-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let (reading, word) = (CString::new("ㄩㄝˋ ㄒㄧㄣ").unwrap(), CString::new("閱心").unwrap());
    let mark = Mark::text("閱心");
    for (layout, keys) in [(0, "m,4vup "), (2, "ytxn"), (3, "yuexin")] {
        // SAFETY: the handle and the outputs are made, used and freed once, here, on this thread.
        unsafe {
            let mut e = std::ptr::null_mut();
            assert_eq!(shanjie_engine_new(path("data/lexicon").as_ptr(), layout, &mut e), 0);
            assert_eq!(shanjie_engine_load_lm(e, path("data/lm/bigram.sjlm").as_ptr()), 0);
            assert_eq!(shanjie_engine_set_learning(e, 1), 0);
            assert_eq!(shanjie_engine_user_words_open(e, cdir.as_ptr()), 0);
            let none = mark.find().len();
            for end in ENDS {
                for remove in [false, true] {
                    assert_eq!(shanjie_engine_user_word_add(e, reading.as_ptr(), word.as_ptr()), 0);
                    let listed = mark.find().len();
                    let mut last_out: *mut ShanjieOutput = std::ptr::null_mut();
                    for c in keys.chars() {
                        if !last_out.is_null() {
                            shanjie_output_free(last_out);
                        }
                        last_out = std::ptr::null_mut();
                        let (kind, ch) = if c == ' ' { (SPACE, '\0') } else { (CHAR, c) };
                        assert_eq!(shanjie_engine_key(e, ShanjieKey { kind, ch: ch as u32, modifiers: 0 }, &mut last_out), 0);
                    }
                    let shown = CStr::from_ptr((*last_out).preedit).to_str().unwrap().to_string();
                    let has_cand = (0..(*last_out).candidate_count as usize).any(|i| CStr::from_ptr(*(*last_out).candidates.add(i)).to_str().unwrap() == "閱心");
                    shanjie_output_free(last_out);
                    let visible = if layout == 3 { has_cand } else { shown == "閱心" };
                    check(visible && listed > none && mark.find().len() > listed, || format!("premise: layout {layout}: it is listed and shown"));
                    drop(shown);
                    if remove {
                        assert_eq!(shanjie_engine_user_word_remove(e, reading.as_ptr(), word.as_ptr()), 0);
                        check(mark.find().len() > none, || format!("premise: layout {layout}: the open composition still has it"));
                    }
                    check(end_with(e, end), || format!("premise: layout {layout}, {end}: ended"));
                    let (found, may) = (mark.find(), if remove { none } else { listed });
                    check(found.len() <= may, || format!("layout {layout}, {end}, removed: {remove}: {found:?} (block size, offset), {may} may stay"));
                }
            }
            shanjie_engine_free(e);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The words of the default packs read from `packs-default.sjpk` (docs/spec/pack-layer-binary.md) come out of the block cache as copies, where a layer built
/// on the heap lends its own: a word that was typed leaves none of them behind.
#[cfg(unix)]
fn words_of_a_pack_in_its_file(root: &Path) {
    let dir = std::env::temp_dir().join(format!("shanjie-ended-packs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for f in std::fs::read_dir(root.join("data/lexicon")).unwrap() {
        let f = f.unwrap();
        if !["sjlx", "sjpi", "sjpk", "sjld"].iter().any(|x| f.path().extension().is_some_and(|e| e == *x)) {
            std::os::unix::fs::symlink(f.path(), dir.join(f.file_name())).unwrap();
        }
    }
    let (packs, lm) = (root.join("data/packs"), root.join("data/lm/bigram.sjlm"));
    let write = |name: &str, b: Vec<u8>| core::lexbin::write_atomic(&dir.join(name), &b).unwrap();
    write(core::engine::LEXICON_BIN_FILE, core::lexbin::build_image(&dir).unwrap());
    write(core::engine::PREDIDX_BIN_FILE, core::predidx::build_image(&dir, &lm).unwrap());
    write(core::engine::PACKIMG_BIN_FILE, core::packimg::build_image(&dir, &packs, &lm).unwrap());
    let mut check_source = core::engine::Engine::new_with_packs(&dir, core::engine::Layout::Standard, Some((&packs, core::engine::PACK_DEFAULT))).unwrap();
    check_source.load_lm(&lm).unwrap();
    check(check_source.packimg_source() == "mmap", || "premise: the packs are read from their file".into());
    drop(check_source);

    let c = |p: &Path| CString::new(p.to_str().unwrap()).unwrap();
    let mark = Mark::text("貝魯梅伯");
    // SAFETY: the handle and the outputs are made, used and freed once, here, on this thread.
    unsafe {
        let (mut e, mut o) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(shanjie_engine_new_packs(c(&dir).as_ptr(), 0, c(&packs).as_ptr(), core::engine::PACK_DEFAULT, &mut e), 0);
        assert_eq!(shanjie_engine_load_lm(e, c(&lm).as_ptr()), 0);
        assert_eq!(shanjie_engine_set_prediction(e, 1, &mut o), 0);
        shanjie_output_free(o);
        assert_eq!(shanjie_engine_set_learning(e, 0), 0);
        let before = mark.find().len();
        for end in ENDS {
            let shown = "1o4xj3ao61i6".chars().map(|c| key(e, CHAR, c, 0)).last().unwrap();
            check(shown == "貝魯梅伯" && mark.find().len() > before, || "premise: the pack's word is shown".into());
            drop(shown);
            check(end_with(e, end), || format!("premise: a pack's word, {end}: ended"));
            let found = mark.find();
            check(found.len() <= before, || format!("a pack's word, {end}: {found:?} (block size, offset), {before} before it was typed"));
        }
        shanjie_engine_free(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "searches the whole heap many times: release build only")]
fn nothing_of_an_ended_composition_is_on_the_heap() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let path = |p: &str| CString::new(root.join(p).to_str().unwrap()).unwrap();
    // The keys (a capital is Shift with the letter), and pieces of them or of the text they show that no shipped word has.
    let cases: [(u32, &str, Vec<Mark>); 11] = [
        (0, "rup wu0 wu0 fu4cp3cl3", vec![Mark::text("今天天氣很好")]),
        (0, "ji3Zebrafi", vec![Mark::text("Zebrafi"), Mark::text("zebrafi")]),
        (0, "ji31234", vec![Mark::chars("1234")]),
        // A syllable that is no word goes back to its keys: the symbols in their three columns.
        (0, "wi6", vec![Mark::chars("ㄊ_ㄛ")]),
        (0, "ji3wi6", vec![Mark::chars("ㄊ_ㄛ")]),
        (2, "jntmtmqihfhkwoxd", vec![Mark::text("jntmtmqihfhk"), Mark::text("今天天氣很好"), Mark::chars("jntmtm")]),
        (2, "Nanako ", vec![Mark::text("nanako"), Mark::text("Nanako")]),
        (2, "wohfQzxvkj ", vec![Mark::text("qzxvkj"), Mark::text("Qzxvkj")]),
        (2, "Iphone wohf", vec![Mark::text("Iphone")]),
        (3, "jintiantianqihenhao", vec![Mark::text("jintiantianqi"), Mark::text("今天天氣很好")]),
        (3, "womenxqzwkv", vec![Mark::text("womenxqz")]),
    ];
    // Numbers only until the end: a message with the keys would itself be found.
    let (mut left, mut unseen) = (Vec::new(), Vec::new());
    for layout in [0, 2, 3] {
        // SAFETY: the handle and the outputs are made, used and freed once, here, on this thread.
        unsafe {
            let (mut e, mut o) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(shanjie_engine_new(path("data/lexicon").as_ptr(), layout, &mut e), 0);
            assert_eq!(shanjie_engine_load_lm(e, path("data/lm/bigram.sjlm").as_ptr()), 0);
            assert_eq!(shanjie_engine_set_english(e, 1, &mut o), 0);
            shanjie_output_free(o);
            assert_eq!(shanjie_engine_set_prediction(e, 1, &mut o), 0);
            shanjie_output_free(o);
            // What was learned may stay (docs/spec/privacy.md §6).
            assert_eq!(shanjie_engine_set_learning(e, 0), 0);
            for (n, (_, keys, marks)) in cases.iter().enumerate().filter(|(_, c)| c.0 == layout) {
                let before: Vec<_> = marks.iter().map(Mark::find).map(|f| f.len()).collect();
                let mut seen = vec![false; marks.len()];
                for end in ENDS {
                    for c in keys.chars() {
                        match c {
                            ' ' => drop(key(e, SPACE, '\0', 0)),
                            c if c.is_ascii_uppercase() => drop(key(e, CHAR, c.to_ascii_lowercase(), 1)),
                            c => drop(key(e, CHAR, c, 0)),
                        }
                    }
                    for (m, (seen, &before)) in marks.iter().zip(seen.iter_mut().zip(&before)) {
                        *seen |= m.find().len() > before;
                    }
                    check(end_with(e, end), || format!("premise: {keys:?}, {end}: ended"));
                    for (i, (m, &before)) in marks.iter().zip(&before).enumerate() {
                        let found = m.find();
                        if found.len() > before {
                            left.push((n, end, i, found, before));
                        }
                    }
                }
                if !seen.contains(&true) {
                    unseen.push(n);
                }
            }
            shanjie_engine_free(e);
        }
    }
    check(left.is_empty(), || {
        let line = |(n, end, i, found, before): &(usize, &str, usize, Vec<(usize, usize)>, usize)| {
            format!("layout {}, {:?}, {end}: piece {i} in {found:?} (block size, offset); before it was typed: {before}", cases[*n].0, cases[*n].1)
        };
        left.iter().map(line).collect::<Vec<_>>().join("\n")
    });
    check(unseen.is_empty(), || format!("premise: no piece is found while these are open: {:?}", unseen.iter().map(|&n| cases[n].1).collect::<Vec<_>>()));
    // In this test and not in one of its own: two at once would find each other's blocks.
    words_of_the_user(path);
    #[cfg(unix)]
    words_of_a_pack_in_its_file(root);
}
