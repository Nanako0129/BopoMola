//! What the randomised tests of this crate share: a fixed-seed generator and random `settings.conf` texts.

use crate::{valid, LINE_MAX, RANGES};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// SplitMix64.
pub(crate) struct Rng(pub u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (close enough for tests).
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub(crate) fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(n + 8);
        while v.len() < n {
            v.extend_from_slice(&self.next().to_le_bytes());
        }
        v.truncate(n);
        v
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn euid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::geteuid() }
}

/// A fresh 0700 folder under `/tmp` (short: socket paths have 104 bytes on macOS), removed by the test at its end.
pub(crate) fn scratch(tag: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    static N: AtomicU32 = AtomicU32::new(0);
    let d = PathBuf::from("/tmp").join(format!("bpm-sf-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

pub(crate) fn mkfifo(p: &std::path::Path) {
    let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    // SAFETY: valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// A settings text made of the pieces that matter to the line rule: known and unknown names, comments, odd numbers, every kind
/// of line end, BOMs, and lines padded to 255..=258 bytes.
pub(crate) fn random_text(rng: &mut Rng) -> String {
    const VALUES: [&str; 14] = ["0", "1", "2", "3", "7", "007", "+1", "-1", "63", "4294967295", "4294967296", "x", "1 # c", ""];
    const ENDS: [&str; 6] = ["\n", "\n", "\n", "\r\n", "\r", "\n\n"];
    let mut t = String::new();
    if rng.below(8) == 0 {
        t.push_str(&"\u{FEFF}".repeat(1 + rng.below(3)));
    }
    let lines = rng.below(7);
    for i in 0..lines {
        let start = t.len();
        match rng.below(10) {
            0 => t.push_str("# note"),
            1 => t.push_str("Unknown=3"),
            2 => t.push_str("no equals sign"),
            3 => t.push('\u{FEFF}'),
            _ => {
                let eq = *rng.pick(&["=", " = ", "=\t"]);
                t.push_str(rng.pick(&["", "", " ", "\u{3000}"]));
                t.push_str(random_name(rng));
                t.push_str(eq);
                t.push_str(rng.pick(&VALUES));
            }
        }
        if rng.below(4) == 0 {
            let want = LINE_MAX - 1 + rng.below(4);
            while t.len() - start < want {
                t.push(' ');
            }
        }
        // The last line often has no end, or only a carriage return.
        if i + 1 < lines {
            t.push_str(rng.pick(&ENDS));
        } else {
            t.push_str(rng.pick(&["", "\r", "\n", "\r\n"]));
        }
    }
    t
}

/// A few names only, so that repeats and changes of a present name are common.
fn random_name(rng: &mut Rng) -> &'static str {
    RANGES[rng.below(5)].0
}

/// Up to three changes the writer accepts.
pub(crate) fn random_changes(rng: &mut Rng) -> Vec<(&'static str, u32)> {
    (0..rng.below(4))
        .map(|_| {
            let (name, max) = RANGES[rng.below(5)];
            let v = (rng.next() % (u64::from(max) + 1)) as u32;
            assert!(valid(name, v));
            (name, v)
        })
        .collect()
}
