//! Memory as plain numbers, for the tests that look at what a value leaves behind (ended_composition.rs, src/engine/kept_clear_tests.rs).
use std::mem::MaybeUninit;

/// The `n` bytes at `p` as they are now, whatever lies there: also padding, the unused part of an enum or a part of an allocation that was never written,
/// which must not be read as `u8`. They are copied into `to` as bytes of any kind; the assembly block may have written the copy for all the compiler
/// knows, so from there on it is made of numbers.
///
/// # Safety
/// `p` points to `n` bytes of one live allocation that nothing writes meanwhile.
pub unsafe fn bytes_at(p: *const u8, n: usize, to: &mut [MaybeUninit<u8>]) -> &[u8] {
    let to = &mut to[..n];
    // SAFETY: the caller's contract; the block writes nothing in fact, and what it may have written is the copy.
    unsafe {
        std::ptr::copy_nonoverlapping(p.cast::<MaybeUninit<u8>>(), to.as_mut_ptr(), n);
        std::arch::asm!("/* {0} */", in(reg) to.as_mut_ptr(), options(nostack, preserves_flags));
        std::slice::from_raw_parts(to.as_ptr().cast::<u8>(), n)
    }
}
