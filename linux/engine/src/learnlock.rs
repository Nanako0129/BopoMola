//! The learning folder and its cross-session lock (LINUX-C2S §2.2; docs/spec/linux.md §5.2, docs/spec/learning.md §10.1).
//!
//! - Base folder `$XDG_DATA_HOME/bopomola` (`$HOME/.local/share/bopomola` when `XDG_DATA_HOME` is unset or not absolute). With
//!   `XDG_DATA_HOME` only the last level is created; with the default, `.local`, `share` and `bopomola` are created under the
//!   `$HOME` descriptor (owner checked) with `mkdirat(0700)` and opened with `openat(O_NOFOLLOW)`.
//! - The base is opened `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and checked on the descriptor: a directory owned by the
//!   effective uid; group or other write bits refuse it (another account may already have put files there), read or execute
//!   bits only are reset to 0700 with `fchmod`. Everything after that goes through the descriptor.
//! - `engine.lock` under the base: `openat(O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600)`, a regular file owned by the
//!   effective uid with one link, `flock(LOCK_EX | LOCK_NB)`; `EWOULDBLOCK` is retried every 200 ms, 10 times.
//! - The core gets `/proc/self/fd/<base fd>/learning`, which resolves to the pinned base inode on every save (the core opens and
//!   renames by path, core/src/learn_store.rs); no `/proc` means no learning, never a fallback to the plain path.
//! - Held: the lock and base descriptors live in process-wide `OnceLock`s for the life of the process (the loading thread
//!   returns right after install, so a local would release the lock and free the descriptor number the `/proc` path names).
//!
//! Any failure leaves the engine without a store (it learns in memory only). R2: nothing here prints a path.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

pub const BASE_NAME: &str = "bopomola";
pub const LOCK_NAME: &str = "engine.lock";
pub const LEARNING_SUBDIR: &str = "learning";
pub const RETRY_EVERY: Duration = Duration::from_millis(200);
pub const RETRIES: u32 = 10;

static LOCK_FD: OnceLock<OwnedFd> = OnceLock::new();
static BASE_FD: OnceLock<OwnedFd> = OnceLock::new();

/// The descriptors of a held lock. No `Debug` beyond the variant names: nothing here is printed with a path.
pub struct Held {
    pub base: OwnedFd,
    pub lock: OwnedFd,
}

/// Why learning is not opened.
#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    /// Neither `XDG_DATA_HOME` (absolute) nor `HOME` (absolute) gives a base.
    NoBase,
    /// A folder or the lock file failed a check or could not be created or opened.
    Unsafe,
    /// Another session of this account (or a worker still exiting) holds the lock after every retry.
    Busy,
    /// `flock` failed otherwise (e.g. `ENOLCK` on a network file system).
    LockError,
    /// `/proc/self/fd/<base fd>` does not resolve to the base.
    NoProc,
}

fn cstr(name: &str) -> CString {
    CString::new(name).expect("fixed names hold no NUL")
}

fn euid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid value for the out parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open descriptor owned by the caller; `st` is a valid out pointer.
    if unsafe { libc::fstat(fd, &mut st) } == 0 {
        Ok(st)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a fresh descriptor this module just opened and nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn open_dir(path: &CStr, nofollow: bool) -> io::Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | if nofollow { libc::O_NOFOLLOW } else { 0 };
    // SAFETY: valid NUL-terminated path.
    owned(unsafe { libc::open(path.as_ptr(), flags) })
}

/// `mkdirat(dir, name, 0700)` (an existing entry is fine), then `openat(O_NOFOLLOW)` it as a directory.
fn sub_dir(dir: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    let n = cstr(name);
    // SAFETY: `dir` is an open directory descriptor, `n` NUL-terminated.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), n.as_ptr(), 0o700) } != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EEXIST) {
            return Err(e);
        }
    }
    // SAFETY: as above.
    owned(unsafe { libc::openat(dir.as_raw_fd(), n.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) })
}

/// The base descriptor for this environment (`xdg` = `XDG_DATA_HOME`, `home` = `HOME`), created as needed and checked.
pub fn open_base(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Result<OwnedFd, Fail> {
    let absolute = |v: &OsStr| v.as_bytes().first() == Some(&b'/');
    let cpath = |v: &OsStr| CString::new(v.as_bytes()).map_err(|_| Fail::NoBase);
    let base = match (xdg.filter(|v| absolute(v)), home.filter(|v| absolute(v))) {
        (Some(x), _) => {
            // Only the last level is created; a missing XDG_DATA_HOME means no learning.
            let parent = open_dir(&cpath(x)?, false).map_err(|_| Fail::Unsafe)?;
            sub_dir(&parent, BASE_NAME).map_err(|_| Fail::Unsafe)?
        }
        (None, Some(h)) => {
            let home = open_dir(&cpath(h)?, false).map_err(|_| Fail::Unsafe)?;
            let st = fstat(home.as_raw_fd()).map_err(|_| Fail::Unsafe)?;
            if st.st_uid != euid() {
                return Err(Fail::Unsafe);
            }
            let local = sub_dir(&home, ".local").map_err(|_| Fail::Unsafe)?;
            let share = sub_dir(&local, "share").map_err(|_| Fail::Unsafe)?;
            sub_dir(&share, BASE_NAME).map_err(|_| Fail::Unsafe)?
        }
        (None, None) => return Err(Fail::NoBase),
    };
    let st = fstat(base.as_raw_fd()).map_err(|_| Fail::Unsafe)?;
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR || st.st_uid != euid() {
        return Err(Fail::Unsafe);
    }
    let mode = st.st_mode & 0o777;
    if mode & 0o022 != 0 {
        // Group or other could write here: not repaired, not used.
        return Err(Fail::Unsafe);
    }
    // SAFETY: open directory descriptor owned here.
    if mode != 0o700 && unsafe { libc::fchmod(base.as_raw_fd(), 0o700) } != 0 {
        return Err(Fail::Unsafe);
    }
    Ok(base)
}

/// `engine.lock` under `base`, checked and locked; `EWOULDBLOCK` retried `retries` times `RETRY_EVERY` apart.
pub fn lock_in(base: OwnedFd, retries: u32) -> Result<Held, Fail> {
    let n = cstr(LOCK_NAME);
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: open directory descriptor, NUL-terminated name; the mode is passed as the variadic third argument.
    let lock = owned(unsafe { libc::openat(base.as_raw_fd(), n.as_ptr(), flags, 0o600 as libc::c_uint) }).map_err(|_| Fail::Unsafe)?;
    let st = fstat(lock.as_raw_fd()).map_err(|_| Fail::Unsafe)?;
    if st.st_mode & libc::S_IFMT != libc::S_IFREG || st.st_uid != euid() || st.st_nlink != 1 {
        return Err(Fail::Unsafe);
    }
    for attempt in 0..=retries {
        // SAFETY: open descriptor owned here.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Held { base, lock });
        }
        let e = io::Error::last_os_error().raw_os_error();
        if e != Some(libc::EWOULDBLOCK) {
            return Err(Fail::LockError);
        }
        if attempt < retries {
            std::thread::sleep(RETRY_EVERY);
        }
    }
    Err(Fail::Busy)
}

/// `/proc/self/fd/<base fd>/learning`, after checking that `/proc/self/fd/<base fd>` is the base's inode.
pub fn learning_path(base: RawFd) -> Result<PathBuf, Fail> {
    use std::os::unix::fs::MetadataExt;
    let via = PathBuf::from(format!("/proc/self/fd/{base}"));
    let st = fstat(base).map_err(|_| Fail::NoProc)?;
    let md = std::fs::metadata(&via).map_err(|_| Fail::NoProc)?;
    if !md.is_dir() || md.dev() != st.st_dev as u64 || md.ino() != st.st_ino as u64 {
        return Err(Fail::NoProc);
    }
    Ok(via.join(LEARNING_SUBDIR))
}

/// The whole of §2.2 items 1-4 for this process: on success the descriptors are pinned for the life of the process and the
/// learning folder path for the core is returned. Called once, by the loading thread; a second call fails (`Unsafe`).
pub fn acquire(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf, Fail> {
    if BASE_FD.get().is_some() {
        return Err(Fail::Unsafe);
    }
    let held = lock_in(open_base(xdg, home)?, RETRIES)?;
    let path = learning_path(held.base.as_raw_fd())?;
    // Never dropped: the lock lasts until the process exits, and the descriptor number in `path` stays this base.
    let _ = LOCK_FD.set(held.lock);
    let _ = BASE_FD.set(held.base);
    Ok(path)
}

/// `None` when this process holds no learning lock; otherwise whether `engine.lock` under the held base still names the held
/// inode (LINUX-C4 §2.1 item 8: the `--socket` engine ends when it does not).
pub fn still_held() -> Option<bool> {
    let (base, lock) = (BASE_FD.get()?, LOCK_FD.get()?);
    let Ok(held) = fstat(lock.as_raw_fd()) else { return Some(false) };
    let n = cstr(LOCK_NAME);
    // SAFETY: an all-zero `stat` is a valid out value.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: open directory descriptor, NUL-terminated name, valid out pointer.
    let rc = unsafe { libc::fstatat(base.as_raw_fd(), n.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
    Some(rc == 0 && st.st_dev == held.st_dev && st.st_ino == held.st_ino)
}

/// One fixed English line for stderr (no path, R2), as on Windows.
pub fn message(f: &Fail) -> &'static str {
    match f {
        Fail::Busy => "bopomola-engine: another session holds the learning lock; learning stays in memory",
        Fail::NoBase => "bopomola-engine: no data folder (XDG_DATA_HOME and HOME unusable); learning stays in memory",
        Fail::Unsafe => "bopomola-engine: the data folder or its lock failed a safety check; learning stays in memory",
        Fail::LockError => "bopomola-engine: cannot lock the learning folder; learning stays in memory",
        Fail::NoProc => "bopomola-engine: /proc is not usable; learning stays in memory",
    }
}
