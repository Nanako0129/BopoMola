//! The compression function of SHA-256 (FIPS 180-4) over whole 64-byte blocks, with the CPU's SHA-256 instructions where they are available
//! (LOAD-HASH-HW). `eval::Sha256` owns everything else: buffering, padding and the length.
//!
//! Three functions with the same result for every input: `scalar` (plain Rust, the reference and the fallback), the aarch64 SHA2 and the x86-64
//! SHA instructions. `hw` is the one place that chooses, and nothing outside this file can influence it:
//! - x86-64 Windows and Linux: the standard library's runtime detection of `sha`, `ssse3` and `sse4.1` (cached there);
//! - aarch64 macOS: `sha2` is part of the target's baseline, so the condition is a `cfg` and needs no detection;
//! - aarch64 Linux: runtime detection of `sha2`;
//! - everything else, iOS and aarch64 Windows included: `scalar`. CI only compiles for those two and runs no test there, and a hand-written kernel
//!   that has never run on a target is not used on it (the rule of the NEON kernels, docs/spec/semantic-rerank.md §2.4).
//!
//! The files that ship with the input method are checked against hashes made here, and the tools that write those files use the same function, so a
//! wrong kernel would not always show as a refused file. The tests below are what guards it: literal digests on both paths, and equality with `scalar`.

type State = [u32; 8];
type Block = [u8; 64];

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Feeds `blocks`, in order, into the state `h`.
pub(crate) fn compress(h: &mut State, blocks: &[Block]) {
    #[cfg(test)]
    if tests::scalar_forced() {
        return scalar(h, blocks);
    }
    if !hw(h, blocks) {
        scalar(h, blocks);
    }
}

/// `blocks` with the CPU's SHA-256 instructions; false, with `h` untouched, when this CPU or this build has none.
#[cfg(all(target_arch = "x86_64", any(target_os = "windows", target_os = "linux")))]
fn hw(h: &mut State, blocks: &[Block]) -> bool {
    if !(std::arch::is_x86_feature_detected!("sha") && std::arch::is_x86_feature_detected!("ssse3") && std::arch::is_x86_feature_detected!("sse4.1")) {
        return false;
    }
    // SAFETY: the CPU has every feature the function enables (checked on the line above).
    unsafe { x86::compress(h, blocks) }
    true
}

#[cfg(all(target_arch = "aarch64", target_endian = "little", target_os = "linux"))]
fn hw(h: &mut State, blocks: &[Block]) -> bool {
    if !std::arch::is_aarch64_feature_detected!("sha2") {
        return false;
    }
    // SAFETY: the CPU has SHA2, which implies NEON (checked on the line above).
    unsafe { arm::compress(h, blocks) }
    true
}

#[cfg(all(target_arch = "aarch64", target_os = "macos", target_feature = "sha2"))]
fn hw(h: &mut State, blocks: &[Block]) -> bool {
    // SAFETY: this function exists only in a build with SHA2 (and so NEON) among its target features (the `cfg`), so every CPU the build may run on
    // has it.
    unsafe { arm::compress(h, blocks) }
    true
}

#[cfg(not(any(
    all(target_arch = "x86_64", any(target_os = "windows", target_os = "linux")),
    all(target_arch = "aarch64", target_endian = "little", target_os = "linux"),
    all(target_arch = "aarch64", target_os = "macos", target_feature = "sha2"),
)))]
fn hw(_h: &mut State, _blocks: &[Block]) -> bool {
    false
}

/// The reference: FIPS 180-4 §6.2.2 as written.
fn scalar(h: &mut State, blocks: &[Block]) {
    #[cfg(test)]
    tests::ran(false);
    for block in blocks {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = *h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let t2 = s0.wrapping_add((v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]));
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
}

/// The aarch64 SHA2 instructions. Four rounds per step; `w` is a ring of the last 16 schedule words, `w[r % 4]` being the four of step `r`.
#[cfg(any(
    all(target_arch = "aarch64", target_endian = "little", target_os = "linux"),
    all(target_arch = "aarch64", target_os = "macos", target_feature = "sha2"),
))]
mod arm {
    use super::{Block, State, K};
    use std::arch::aarch64::*;

    #[inline]
    #[target_feature(enable = "neon,sha2")]
    fn ld(x: &[u32; 4]) -> uint32x4_t {
        // SAFETY: the reference covers the 16 bytes read; the instruction needs no more than the array's alignment.
        unsafe { vld1q_u32(x.as_ptr()) }
    }

    #[inline]
    #[target_feature(enable = "neon,sha2")]
    fn st(x: &mut [u32; 4], v: uint32x4_t) {
        // SAFETY: the reference covers the 16 bytes written, and is exclusive.
        unsafe { vst1q_u32(x.as_mut_ptr(), v) }
    }

    /// Four big-endian message words.
    #[inline]
    #[target_feature(enable = "neon,sha2")]
    fn words(x: &[u8; 16]) -> uint32x4_t {
        // SAFETY: the reference covers the 16 bytes read; a byte load has no alignment requirement.
        let bytes = unsafe { vld1q_u8(x.as_ptr()) };
        vreinterpretq_u32_u8(vrev32q_u8(bytes))
    }

    #[target_feature(enable = "neon,sha2")]
    pub(super) fn compress(h: &mut State, blocks: &[Block]) {
        #[cfg(test)]
        super::tests::ran(true);
        let (k, _) = K.as_chunks::<4>();
        let (state, _) = h.as_chunks_mut::<4>();
        let (mut abcd, mut efgh) = (ld(&state[0]), ld(&state[1]));
        for block in blocks {
            let (b, _) = block.as_chunks::<16>();
            let mut w = [words(&b[0]), words(&b[1]), words(&b[2]), words(&b[3])];
            let (abcd0, efgh0) = (abcd, efgh);
            for r in 0..16 {
                let i = r % 4;
                if r >= 4 {
                    w[i] = vsha256su1q_u32(vsha256su0q_u32(w[i], w[(i + 1) % 4]), w[(i + 2) % 4], w[(i + 3) % 4]);
                }
                let wk = vaddq_u32(w[i], ld(&k[r]));
                let before = abcd;
                abcd = vsha256hq_u32(abcd, efgh, wk);
                efgh = vsha256h2q_u32(efgh, before, wk);
            }
            abcd = vaddq_u32(abcd, abcd0);
            efgh = vaddq_u32(efgh, efgh0);
        }
        st(&mut state[0], abcd);
        st(&mut state[1], efgh);
    }
}

/// The x86-64 SHA instructions. The steps and the ring `w` are those of `arm`; the instructions keep the state as (a b e f) and (c d g h).
#[cfg(all(target_arch = "x86_64", any(target_os = "windows", target_os = "linux")))]
mod x86 {
    use super::{Block, State, K};
    use std::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "sha,ssse3,sse4.1")]
    fn ld(x: &[u32; 4]) -> __m128i {
        // SAFETY: the reference covers the 16 bytes read; the load is an unaligned one.
        unsafe { _mm_loadu_si128(x.as_ptr().cast()) }
    }

    #[inline]
    #[target_feature(enable = "sha,ssse3,sse4.1")]
    fn st(x: &mut [u32; 4], v: __m128i) {
        // SAFETY: the reference covers the 16 bytes written, and is exclusive; the store is an unaligned one.
        unsafe { _mm_storeu_si128(x.as_mut_ptr().cast(), v) }
    }

    /// Four big-endian message words.
    #[inline]
    #[target_feature(enable = "sha,ssse3,sse4.1")]
    fn words(x: &[u8; 16]) -> __m128i {
        // SAFETY: the reference covers the 16 bytes read; the load is an unaligned one.
        let bytes = unsafe { _mm_loadu_si128(x.as_ptr().cast()) };
        _mm_shuffle_epi8(bytes, _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203))
    }

    #[target_feature(enable = "sha,ssse3,sse4.1")]
    pub(super) fn compress(h: &mut State, blocks: &[Block]) {
        #[cfg(test)]
        super::tests::ran(true);
        let (k, _) = K.as_chunks::<4>();
        let (state, _) = h.as_chunks_mut::<4>();
        let badc = _mm_shuffle_epi32::<0xB1>(ld(&state[0]));
        let hgfe = _mm_shuffle_epi32::<0x1B>(ld(&state[1]));
        let mut abef = _mm_alignr_epi8::<8>(badc, hgfe);
        let mut cdgh = _mm_blend_epi16::<0xF0>(hgfe, badc);
        for block in blocks {
            let (b, _) = block.as_chunks::<16>();
            let mut w = [words(&b[0]), words(&b[1]), words(&b[2]), words(&b[3])];
            let (abef0, cdgh0) = (abef, cdgh);
            for r in 0..16 {
                let i = r % 4;
                if r >= 4 {
                    let (w1, w2, w3) = (w[(i + 1) % 4], w[(i + 2) % 4], w[(i + 3) % 4]);
                    let x = _mm_add_epi32(_mm_sha256msg1_epu32(w[i], w1), _mm_alignr_epi8::<4>(w3, w2));
                    w[i] = _mm_sha256msg2_epu32(x, w3);
                }
                let wk = _mm_add_epi32(w[i], ld(&k[r]));
                cdgh = _mm_sha256rnds2_epu32(cdgh, abef, wk);
                abef = _mm_sha256rnds2_epu32(abef, cdgh, _mm_shuffle_epi32::<0x0E>(wk));
            }
            abef = _mm_add_epi32(abef, abef0);
            cdgh = _mm_add_epi32(cdgh, cdgh0);
        }
        let feba = _mm_shuffle_epi32::<0x1B>(abef);
        let dchg = _mm_shuffle_epi32::<0xB1>(cdgh);
        st(&mut state[0], _mm_blend_epi16::<0xF0>(feba, dchg));
        st(&mut state[1], _mm_alignr_epi8::<8>(dchg, feba));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::{sha256_hex, Sha256};
    use std::cell::Cell;

    thread_local! {
        static SCALAR: Cell<bool> = const { Cell::new(false) };
        /// Which kind of kernel ran last on this thread, set by the kernels themselves: true for a hardware one.
        static RAN: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(super) fn ran(hardware: bool) {
        RAN.set(Some(hardware));
    }

    /// `f`'s result and which kind of kernel it ran last.
    fn traced<T>(f: impl FnOnce() -> T) -> (T, Option<bool>) {
        RAN.set(None);
        let r = f();
        (r, RAN.get())
    }

    pub(super) fn scalar_forced() -> bool {
        SCALAR.get()
    }

    /// Runs `f` with every hash of this thread on the scalar path.
    fn on_scalar<T>(f: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SCALAR.set(false);
            }
        }
        let _reset = Reset;
        SCALAR.set(true);
        f()
    }

    /// Whether this CPU runs the hardware path; prints it. Fails instead of passing without it where it must be there: on aarch64 macOS, and
    /// wherever `SHANJIE_TEST_REQUIRE_SHA_HW=1` says so (the recorded run of each platform; CI's CPUs are not fixed, so CI does not set it).
    fn has_hw() -> bool {
        let on = hw(&mut [0; 8], &[]);
        println!("sha256 hardware path on {} {}: {on}", std::env::consts::OS, std::env::consts::ARCH);
        let must = cfg!(all(target_arch = "aarch64", target_os = "macos")) || std::env::var("SHANJIE_TEST_REQUIRE_SHA_HW").is_ok_and(|v| v == "1");
        assert!(on || !must, "this machine must run the hardware path");
        on
    }

    /// xorshift64*: fixed bytes, no dependency.
    fn bytes(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed;
        let mut next = || {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        };
        (0..n).map(|_| next()).collect()
    }

    #[test]
    fn the_hardware_blocks_equal_the_scalar_ones() {
        let on = has_hw();
        let data = bytes(1, 64 * 64 + 16);
        for n in [0usize, 1, 2, 3, 7, 64] {
            for shift in 0..16 {
                let (blocks, _) = data[shift..shift + 64 * n].as_chunks::<64>();
                let seed = bytes(100 + (n * 16 + shift) as u64, 32);
                let start: State = std::array::from_fn(|i| u32::from_le_bytes(seed[4 * i..4 * i + 4].try_into().unwrap()));
                let (mut a, mut b) = (start, start);
                scalar(&mut a, blocks);
                assert_eq!(hw(&mut b, blocks), on);
                assert_eq!(b, if on { a } else { start }, "{n} blocks at offset {shift}");
                // What the callers get, whichever path that is.
                let mut c = start;
                compress(&mut c, blocks);
                assert_eq!(c, a, "{n} blocks at offset {shift}, dispatched");
            }
        }
    }

    /// Digests as literals (FIPS 180-4 examples; all of them equal `shasum -a 256`), so an error shared by both paths shows too.
    #[test]
    fn the_standard_messages_on_both_paths() {
        let on = has_hw();
        let million = vec![b'a'; 1_000_000];
        let cases: [(&[u8], &str); 5] = [
            (b"", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            (b"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            (b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq", "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
            (&million, "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"),
        ];
        for (m, want) in cases {
            // Also that each path is the one it is called: a dispatch that never used the hardware would still give the right digest.
            assert_eq!(traced(|| sha256_hex(m)), (want.to_string(), Some(on)), "{} bytes, dispatched", m.len());
            assert_eq!(traced(|| on_scalar(|| sha256_hex(m))), (want.to_string(), Some(false)), "{} bytes, scalar", m.len());
        }
    }

    #[test]
    fn every_length_and_split_on_both_paths() {
        has_hw();
        let split = |m: &[u8], at: usize| {
            let mut s = Sha256::new();
            s.update(&m[..at]);
            s.update(&m[at..]);
            s.finish_hex()
        };
        let data = bytes(2, 200);
        for n in 0..=200 {
            let want = on_scalar(|| sha256_hex(&data[..n]));
            for at in 0..=n {
                assert_eq!(split(&data[..n], at), want, "{n} bytes split at {at}");
            }
        }
        // One call with every block of a big file, and the same bytes in pieces that never end on a block.
        let big = bytes(3, 4 << 20);
        let want = on_scalar(|| sha256_hex(&big));
        assert_eq!(sha256_hex(&big), want);
        let pieces = || {
            let mut s = Sha256::new();
            big.chunks(4097).for_each(|p| s.update(p));
            s.finish_hex()
        };
        assert_eq!(pieces(), want);
        assert_eq!(on_scalar(pieces), want);
    }

    /// Every shipped model file: the digest `data/<file>.sha256` pins (made with `shasum`), on both paths.
    #[test]
    fn the_model_files_have_their_pinned_digests() {
        has_hw();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut seen = 0;
        for e in std::fs::read_dir(root.join("data")).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_none_or(|x| x != "sha256") {
                continue;
            }
            for line in std::fs::read_to_string(&p).unwrap().lines() {
                let (want, file) = line.split_once("  ").expect("`<digest>  <path>`");
                let data = std::fs::read(root.join(file)).unwrap();
                assert_eq!(sha256_hex(&data), want, "{file}, dispatched");
                assert_eq!(on_scalar(|| sha256_hex(&data)), want, "{file}, scalar");
                seen += 1;
            }
        }
        assert!(seen >= 8, "{seen} files");
    }
}
