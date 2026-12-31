//! Hardened non-blocking bounded reader for user-words CSV/TSV import files (docs/spec/linux.md §10.3).
//!
//! Enforces:
//! - Refuses root or set-uid processes (`running_as_root()`)
//! - Opens with `O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC | O_NOCTTY` (rejects symlinks and never blocks on FIFOs)
//! - Verifies `fstat` `S_ISREG` and `1 <= st_size <= IMPORT_MAX_BYTES` (`1_048_576`)
//! - Reads into a single fixed-capacity `Zeroed<Vec<u8>>` via `take(IMPORT_MAX_BYTES + 1)` (zero heap reallocations)
//!   and re-verifies `1 <= bytes.len() <= IMPORT_MAX_BYTES` after reading
//!
//! R2: no path, file content, byte count, or OS errno reaches a log or an error; the buffer is zeroed on drop or error.

use crate::running_as_root;
use crate::write::{fstat, owned};
use shanjie_win_proto::user_words::IMPORT_MAX_BYTES;
use shanjie_win_proto::wipe::Zeroed;
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Why an import file could not be read. Fieldless (R2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileError {
    /// Root/set-uid, symlink, non-regular file (directory, FIFO, device, socket), missing file, or I/O failure.
    Unreadable,
    /// Empty (`0` bytes, including `/proc` or `/sys` virtual files) or larger than `1 MiB` (`IMPORT_MAX_BYTES`).
    Size,
}

impl FileError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Unreadable => "無法讀取這個檔案。",
            Self::Size => "檔案是空的或超過 1 MiB。",
        }
    }
}

/// Reads a user-picked CSV/TSV file into a `Zeroed<Vec<u8>>` using the current process's root check.
pub fn read(path: &Path) -> Result<Zeroed<Vec<u8>>, FileError> {
    read_with_root(path, running_as_root())
}

pub(crate) fn read_with_root(path: &Path, is_root: bool) -> Result<Zeroed<Vec<u8>>, FileError> {
    if is_root {
        return Err(FileError::Unreadable);
    }
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|_| FileError::Unreadable)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY;
    // SAFETY: `cpath` is a valid NUL-terminated path.
    let fd = owned(unsafe { libc::open(cpath.as_ptr(), flags) }).map_err(|_| FileError::Unreadable)?;
    let st = fstat(fd.as_raw_fd()).map_err(|_| FileError::Unreadable)?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(FileError::Unreadable);
    }
    if st.st_size <= 0 || (st.st_size as u64) > (IMPORT_MAX_BYTES as u64) {
        return Err(FileError::Size);
    }
    let file = std::fs::File::from(fd);
    read_bounded_file(file)
}

fn read_bounded_file(file: std::fs::File) -> Result<Zeroed<Vec<u8>>, FileError> {
    // Fixed capacity of `IMPORT_MAX_BYTES + 1` guarantees zero reallocations even if the file grows mid-read,
    // so no partial copy can ever be left unzeroed on the heap.
    let mut buf = Zeroed::new(vec![0u8; IMPORT_MAX_BYTES + 1]);
    let mut got = 0usize;
    let mut limited = (&file).take(IMPORT_MAX_BYTES as u64 + 1);
    loop {
        match limited.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => {
                got += n;
                if got > IMPORT_MAX_BYTES {
                    return Err(FileError::Size);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(FileError::Unreadable),
        }
    }
    if got == 0 || got > IMPORT_MAX_BYTES {
        return Err(FileError::Size);
    }
    buf.truncate(got);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "bpm-import-io-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn regular_files_within_bounds_are_read_and_wiped() {
        let dir = Scratch::new("ok");
        for n in [1usize, 65_536, 65_537, IMPORT_MAX_BYTES] {
            let data: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
            let p = dir.write("words.tsv", &data);
            let got = read(&p).ok().expect("valid size");
            assert_eq!(&*got, &data);
        }
        let mark = "閱心";
        let secret = dir.write("secret.tsv", format!("ㄩㄝˋ ㄒㄧㄣ\t{mark}\n").as_bytes());
        let _w = Watch::new(&[mark]);
        let got = read(&secret).ok().expect("read secret");
        drop(got);
        assert_eq!(freed::seen(), 0);
    }

    #[test]
    fn empty_and_oversize_files_are_refused() {
        let dir = Scratch::new("size");
        assert_eq!(read(&dir.write("empty.tsv", b"")).err(), Some(FileError::Size));
        assert_eq!(read(&dir.write("big.tsv", &vec![b'a'; IMPORT_MAX_BYTES + 1])).err(), Some(FileError::Size));
        // Also exercise post-read bound check directly (simulating a file growing past 1 MiB after fstat).
        let big = dir.write("grown.tsv", &vec![b'x'; IMPORT_MAX_BYTES + 1]);
        let f = std::fs::File::open(&big).unwrap();
        assert_eq!(read_bounded_file(f).err(), Some(FileError::Size));
        // And post-read 0-byte check (simulating a file truncated to 0 after fstat).
        let empty = dir.write("shrunk.tsv", b"");
        let f = std::fs::File::open(&empty).unwrap();
        assert_eq!(read_bounded_file(f).err(), Some(FileError::Size));
    }

    #[test]
    fn symlink_dir_fifo_and_root_are_refused_without_blocking() {
        let dir = Scratch::new("unsafe");
        let real = dir.write("real.tsv", b"a\tb\n");
        let link = dir.0.join("link.tsv");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(read(&link).err(), Some(FileError::Unreadable));
        assert_eq!(read(&dir.0).err(), Some(FileError::Unreadable));
        assert_eq!(read(&dir.0.join("missing.tsv")).err(), Some(FileError::Unreadable));
        assert_eq!(read_with_root(&real, true).err(), Some(FileError::Unreadable));

        // FIFO: must reject immediately without blocking (O_NONBLOCK + S_ISREG).
        let fifo = dir.0.join("pipe.tsv");
        let cfifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path and mode.
        assert_eq!(unsafe { libc::mkfifo(cfifo.as_ptr(), 0o600) }, 0);
        let t0 = Instant::now();
        assert_eq!(read(&fifo).err(), Some(FileError::Unreadable));
        assert!(t0.elapsed() < Duration::from_secs(1), "FIFO check blocked: {:?}", t0.elapsed());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_virtual_files_are_refused() {
        assert_eq!(read(Path::new("/proc/self/stat")).err(), Some(FileError::Size));
    }
}
