//! Tests only: watches the memory a thread gives back, to see typed text that was not zeroed (docs/spec/windows-tip.md §5.5 item 9). Shared by path with the
//! host's tests; each test binary that includes it runs on this allocator.
//!
//! A thread that holds a `Watch` has every block it frees searched for the marks: a given text in UTF-8, UTF-16 and UTF-32. A block that grows
//! counts as freed at its old size, wherever the system allocator would have kept it. `pause` leaves out code that is not the shell's (the core).
//!
//! New memory is zeroed. An allocator may hand out a block with what its last user left in it (Windows does; macOS clears freed blocks): the text of
//! the test's own client, or of the core, would be found in a block that never held any. So a mark that is found was written in the life of the block.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Watching;

#[global_allocator]
static ALLOC: Watching = Watching;

type Marks = &'static [Vec<u8>];

thread_local! {
    static MARKS: Cell<Marks> = const { Cell::new(&[]) };
    static PAUSED: Cell<u32> = const { Cell::new(0) };
    static SEEN: Cell<usize> = const { Cell::new(0) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    let _ = LARGEST.try_with(|l| l.set(l.get().max(size)));
}

/// # Safety
/// `p` is a live block of `len` bytes.
unsafe fn search(p: *const u8, len: usize) {
    let marks = MARKS.try_with(Cell::get).unwrap_or(&[]);
    if marks.is_empty() || PAUSED.try_with(Cell::get).unwrap_or(1) != 0 {
        return;
    }
    // Part of the block may never have been written, and reading that is undefined. To the compiler this assembly, which is empty, may write any of
    // the block: what is in memory after it is a value like any other, and what was written before it is there.
    // SAFETY: no instructions.
    unsafe { std::arch::asm!("/* {0} */", in(reg) p, options(nostack, preserves_flags)) };
    // SAFETY: caller contract; every byte has a value (above).
    let block = unsafe { std::slice::from_raw_parts(p, len) };
    let found = marks.iter().any(|m| block.windows(m.len()).any(|w| w == &m[..]));
    if found {
        let _ = SEEN.try_with(|s| s.set(s.get() + 1));
    }
}

// SAFETY: every block comes from and goes back to `System`; `search` only reads a block that is still live.
unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note(l.size());
        // SAFETY: caller contract.
        unsafe { System.alloc_zeroed(l) }
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        note(l.size());
        // SAFETY: caller contract.
        unsafe { System.alloc_zeroed(l) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: caller contract.
        unsafe {
            search(p, l.size());
            System.dealloc(p, l);
        }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        // SAFETY: caller contract.
        unsafe {
            search(p, l.size());
            note(n);
            let q = System.realloc(p, l, n);
            if !q.is_null() && n > l.size() {
                q.add(l.size()).write_bytes(0, n - l.size());
            }
            q
        }
    }
}

/// While it lives, this thread's freed blocks are searched for the marks. One at a time on a thread.
pub struct Watch(());

impl Watch {
    pub fn new(texts: &[&str]) -> Watch {
        let marks: Vec<Vec<u8>> = texts
            .iter()
            .flat_map(|t| {
                assert!(t.chars().count() >= 2, "a mark is long enough not to turn up by chance");
                let wide: Vec<u8> = t.encode_utf16().flat_map(u16::to_le_bytes).collect();
                let scalars: Vec<u8> = t.chars().flat_map(|c| (c as u32).to_le_bytes()).collect();
                [t.as_bytes().to_vec(), wide, scalars]
            })
            .collect();
        SEEN.set(0);
        // Kept for the life of the test process, so the marks are never freed under watch.
        MARKS.set(Box::leak(marks.into_boxed_slice()));
        LARGEST.set(0);
        Watch(())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        MARKS.set(&[]);
    }
}

/// How many blocks this thread freed with a mark in them since its `Watch` began.
pub fn seen() -> usize {
    SEEN.get()
}

/// The size of the largest block this thread asked for since its last `Watch` began.
#[allow(dead_code)] // proto's own tests
pub fn largest() -> usize {
    LARGEST.get()
}

/// What this thread frees while it lives is not searched.
#[allow(dead_code)] // the host's tests
pub struct Pause(());

#[allow(dead_code)] // the host's tests
pub fn pause() -> Pause {
    PAUSED.set(PAUSED.get() + 1);
    Pause(())
}

impl Drop for Pause {
    fn drop(&mut self) {
        PAUSED.set(PAUSED.get() - 1);
    }
}
