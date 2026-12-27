//! Clearing learned choice memory (LINUX-W2-CLEAR-FCITX §3.1; docs/spec/linux.md §10.3):
//!
//! - Step A (online IPC): if `XDG_RUNTIME_DIR` is set, verifies `$XDG_RUNTIME_DIR` (absolute, `0700`, owned by `euid`),
//!   `bopomola/` (`O_NOFOLLOW`, `0700`/`mode & 0o077 == 0`, owned by `euid`), and `ibus.sock` / `engine.sock` (`S_IFSOCK`,
//!   owned by `euid`, `mode & 0o077 == 0`). Connects non-blocking (2s per-socket total deadline, `MSG_NOSIGNAL`), verifies
//!   peer uid (`SO_PEERCRED` on Linux, `getpeereid` on macOS; never stats `/proc/<pid>/root` because engines set
//!   `PR_SET_DUMPABLE=0`), sends `Hello` and `ClearLearning`, and validates `seq`, `Welcome`, `LEARNING_STATUS_UNAVAILABLE`,
//!   and `Cleared { ok }`. Any runtime-dir/socket safety failure or live-engine protocol/timeout/refusal error fails closed
//!   without falling back to offline deletion.
//! - Step B (offline hardened deletion, only when no live engine answered on either socket): walks `$XDG_DATA_HOME/bopomola`
//!   or `$HOME/.local/share/bopomola` step-by-step with `openat(O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` without
//!   creating any directory; opens and verifies `learning/` BEFORE opening `engine.lock` (so missing `learning/` never creates
//!   `engine.lock`); locks `engine.lock` with `flock(LOCK_EX | LOCK_NB)`; re-verifies `learning/` `(st_dev, st_ino)` under the
//!   lock; unlinks only the exact 4 allowlisted regular single-link files owned by `euid` (`learning.tsv`, `learning.tsv.tmp`,
//!   `learning.tsv.corrupt`, `learning.tsv.prev`) and `fsync`s `learning/`. Never deletes, renames, or truncates `engine.lock`.
//!
//! The words the user added (docs/spec/user-words.md) are cleared the same way: online by `user_words`, offline by step B here with a list of their own.
//!
//! R2: nothing here prints, and no error carries a path, file name, pid, or OS errno.

use crate::ipc::{self, last_errno, HelloReply, IpcError, SOCKET_DEADLINE};
use crate::running_as_root;
use crate::write::{cstr, fstat, fstatat_nofollow, owned};
use shanjie_win_proto::{self as proto, ClientMsg, ServerMsg};
use std::ffi::{CStr, CString, OsStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

const DATA_DIR_NAME: &str = "bopomola";
const LEARNING_DIR_NAME: &str = "learning";
const LOCK_FILE_NAME: &str = "engine.lock";
/// Exact allowlist of files written by core `LearnStore::clear`.
const LEARNING_FILES: [&str; 4] = ["learning.tsv", "learning.tsv.tmp", "learning.tsv.corrupt", "learning.tsv.prev"];
/// Those of core `UserStore::clear`, in the same folder.
const USER_WORDS_FILES: [&str; 3] = ["userwords.tsv", "userwords.tsv.tmp", "userwords.tsv.corrupt"];

/// Why clearing learned choice memory failed. Fieldless (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ClearError {
    /// Running as root or set-uid.
    Root,
    /// `XDG_RUNTIME_DIR`, `bopomola/`, or a socket failed safety checks, or an online engine returned
    /// `NotReady` / protocol error / timeout / I/O error (fail-closed; never falls back to offline).
    OnlineFailed,
    /// At least one live engine answered, and clearing was refused (e.g. memory-only mode returning `ok: false`,
    /// or a store-holding engine returning `ok: false`).
    EngineRefused,
    /// Neither `XDG_DATA_HOME` nor `HOME` is usable for offline clearing.
    NoFolder,
    /// Data directory, `learning/`, `engine.lock`, or a target file failed safety checks.
    Unsafe,
    /// `engine.lock` is held by another process (`EWOULDBLOCK`).
    Busy,
    /// A system call failed.
    Io,
}

impl ClearError {
    /// Fixed zh-TW status line for the settings window (R2: no path or errno).
    pub fn message(self) -> &'static str {
        match self {
            ClearError::Busy => "輸入法正在使用中，請稍後再試。",
            _ => "有檔案沒有刪掉，請再試一次。",
        }
    }
}

/// Clears learned choice memory using the process environment (`XDG_RUNTIME_DIR`, `XDG_DATA_HOME`, `HOME`).
pub fn clear_learning() -> Result<(), ClearError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    let xdg_data = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    clear_learning_with(runtime.as_deref(), xdg_data.as_deref(), home.as_deref(), uid)
}

/// [`clear_learning`] with explicit environment variables and expected owner `uid`.
pub fn clear_learning_with(
    xdg_runtime_dir: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
    uid: u32,
) -> Result<(), ClearError> {
    clear_learning_inner(xdg_runtime_dir, xdg_data_home, home, uid, running_as_root(), SOCKET_DEADLINE)
}

fn clear_learning_inner(
    xdg_runtime_dir: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
    uid: u32,
    is_root: bool,
    socket_deadline: Duration,
) -> Result<(), ClearError> {
    if is_root {
        return Err(ClearError::Root);
    }
    match try_clear_online(xdg_runtime_dir, uid, socket_deadline)? {
        OnlineOutcome::Cleared => Ok(()),
        OnlineOutcome::NoLiveEngine => clear_offline(&LEARNING_FILES, xdg_data_home, home, uid),
    }
}

enum OnlineOutcome {
    Cleared,
    NoLiveEngine,
}

// ---- Step A: online IPC ----

fn try_clear_online(xdg_runtime_dir: Option<&OsStr>, uid: u32, socket_deadline: Duration) -> Result<OnlineOutcome, ClearError> {
    let mut results: Vec<(bool, bool)> = Vec::with_capacity(ipc::SOCKETS.len());
    ipc::for_each_socket(xdg_runtime_dir, uid, socket_deadline, |_idx, fd, _ident, deadline| {
        let HelloReply::Welcome(config) = ipc::hello(fd, deadline)? else {
            return Err(IpcError::Protocol);
        };
        let has_store = (config.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE) == 0;
        let ServerMsg::Cleared { ok } = ipc::send_and_recv(fd, 2, &ClientMsg::ClearLearning, deadline)? else {
            return Err(IpcError::Protocol);
        };
        results.push((has_store, ok));
        Ok(())
    })
    .map_err(|_| ClearError::OnlineFailed)?;

    if results.is_empty() {
        return Ok(OnlineOutcome::NoLiveEngine);
    }
    let all_store_ok = results.iter().filter(|&&(has_store, _)| has_store).all(|&(_, ok)| ok);
    let any_ok = results.iter().any(|&(_, ok)| ok);
    if all_store_ok && any_ok {
        Ok(OnlineOutcome::Cleared)
    } else {
        Err(ClearError::EngineRefused)
    }
}

// ---- Step B: offline hardened deletion ----

fn open_dir_follow(path: &CStr) -> Result<Option<OwnedFd>, ClearError> {
    // SAFETY: valid NUL-terminated path.
    match owned(unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }) {
        Ok(fd) => Ok(Some(fd)),
        Err(e) => match e.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(ClearError::Unsafe),
            _ => Err(ClearError::Io),
        },
    }
}

fn open_sub_dir_nofollow(parent: &OwnedFd, name: &str) -> Result<Option<OwnedFd>, ClearError> {
    let cname = cstr(name);
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `parent` is an open directory descriptor; `cname` is NUL-terminated.
    match owned(unsafe { libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags) }) {
        Ok(fd) => Ok(Some(fd)),
        Err(e) => match e.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(ClearError::Unsafe),
            _ => Err(ClearError::Io),
        },
    }
}

fn open_data_base_ro(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<Option<OwnedFd>, ClearError> {
    let absolute = |v: &&OsStr| v.as_bytes().first() == Some(&b'/');
    let cpath = |v: &OsStr| CString::new(v.as_bytes()).map_err(|_| ClearError::NoFolder);
    let base = match (xdg_data_home.filter(absolute), home.filter(absolute)) {
        (Some(x), _) => {
            let Some(parent) = open_dir_follow(&cpath(x)?)? else {
                return Ok(None);
            };
            let Some(base) = open_sub_dir_nofollow(&parent, DATA_DIR_NAME)? else {
                return Ok(None);
            };
            base
        }
        (None, Some(h)) => {
            let Some(home_fd) = open_dir_follow(&cpath(h)?)? else {
                return Ok(None);
            };
            let hst = fstat(home_fd.as_raw_fd()).map_err(|_| ClearError::Io)?;
            if (hst.st_mode & libc::S_IFMT) != libc::S_IFDIR || hst.st_uid != uid {
                return Err(ClearError::Unsafe);
            }
            let Some(local) = open_sub_dir_nofollow(&home_fd, ".local")? else {
                return Ok(None);
            };
            let lst = fstat(local.as_raw_fd()).map_err(|_| ClearError::Io)?;
            if (lst.st_mode & libc::S_IFMT) != libc::S_IFDIR || lst.st_uid != uid {
                return Err(ClearError::Unsafe);
            }
            let Some(share) = open_sub_dir_nofollow(&local, "share")? else {
                return Ok(None);
            };
            let sst = fstat(share.as_raw_fd()).map_err(|_| ClearError::Io)?;
            if (sst.st_mode & libc::S_IFMT) != libc::S_IFDIR || sst.st_uid != uid {
                return Err(ClearError::Unsafe);
            }
            let Some(base) = open_sub_dir_nofollow(&share, DATA_DIR_NAME)? else {
                return Ok(None);
            };
            base
        }
        (None, None) => return Err(ClearError::NoFolder),
    };
    let bst = fstat(base.as_raw_fd()).map_err(|_| ClearError::Io)?;
    if (bst.st_mode & libc::S_IFMT) != libc::S_IFDIR || bst.st_uid != uid || (bst.st_mode as u32 & 0o022) != 0 {
        return Err(ClearError::Unsafe);
    }
    Ok(Some(base))
}

/// Deletes the words the user added. Only for when no engine lives: `user_words` asks one that does.
pub(crate) fn clear_user_words_offline(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<(), ClearError> {
    clear_offline(&USER_WORDS_FILES, xdg_data_home, home, uid)
}

/// Deletes those of `files` that are in the learning folder; none of them when one is not a plain file of the user's.
fn clear_offline(files: &[&str], xdg_data_home: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<(), ClearError> {
    let Some(base_fd) = open_data_base_ro(xdg_data_home, home, uid)? else {
        return Ok(());
    };
    // Verify `learning/` exists and is safe BEFORE opening/creating `engine.lock`.
    let Some(learning_fd) = open_sub_dir_nofollow(&base_fd, LEARNING_DIR_NAME)? else {
        return Ok(());
    };
    let learning_st = fstat(learning_fd.as_raw_fd()).map_err(|_| ClearError::Io)?;
    if (learning_st.st_mode & libc::S_IFMT) != libc::S_IFDIR
        || learning_st.st_uid != uid
        || (learning_st.st_mode as u32 & 0o022) != 0
    {
        return Err(ClearError::Unsafe);
    }
    let learning_id = (learning_st.st_dev, learning_st.st_ino);

    // Acquire exclusive non-blocking flock on `engine.lock`. Never delete, rename, or truncate `engine.lock`.
    let lock_name = cstr(LOCK_FILE_NAME);
    let lock_flags = libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `base_fd` is an open directory descriptor; `lock_name` is NUL-terminated; mode is variadic third arg.
    let lock_fd = match owned(unsafe { libc::openat(base_fd.as_raw_fd(), lock_name.as_ptr(), lock_flags, 0o600 as libc::c_uint) }) {
        Ok(fd) => fd,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENXIO) | Some(libc::EISDIR)) => {
            return Err(ClearError::Unsafe);
        }
        Err(_) => return Err(ClearError::Io),
    };
    let lock_st = fstat(lock_fd.as_raw_fd()).map_err(|_| ClearError::Io)?;
    if (lock_st.st_mode & libc::S_IFMT) != libc::S_IFREG || lock_st.st_uid != uid || lock_st.st_nlink != 1 {
        return Err(ClearError::Unsafe);
    }
    // SAFETY: `lock_fd` is an open descriptor owned here.
    if unsafe { libc::flock(lock_fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(if last_errno() == libc::EWOULDBLOCK {
            ClearError::Busy
        } else {
            ClearError::Io
        });
    }

    // Re-verify `learning/` `(st_dev, st_ino)` under the lock to defeat pre-lock directory swap.
    let recheck = fstatat_nofollow(&base_fd, &cstr(LEARNING_DIR_NAME)).map_err(|_| ClearError::Unsafe)?;
    if (recheck.st_mode & libc::S_IFMT) != libc::S_IFDIR || (recheck.st_dev, recheck.st_ino) != learning_id {
        return Err(ClearError::Unsafe);
    }

    // Preflight all allowlisted files before unlinking any of them.
    let mut to_unlink: Vec<CString> = Vec::with_capacity(files.len());
    for name in files {
        let cname = cstr(name);
        match fstatat_nofollow(&learning_fd, &cname) {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
            Err(_) => return Err(ClearError::Io),
            Ok(st) => {
                if (st.st_mode & libc::S_IFMT) != libc::S_IFREG || st.st_uid != uid || st.st_nlink != 1 {
                    return Err(ClearError::Unsafe);
                }
                to_unlink.push(cname);
            }
        }
    }

    for cname in &to_unlink {
        // SAFETY: `learning_fd` is an open directory descriptor; `cname` is NUL-terminated.
        if unsafe { libc::unlinkat(learning_fd.as_raw_fd(), cname.as_ptr(), 0) } != 0 && last_errno() != libc::ENOENT {
            return Err(ClearError::Io);
        }
    }
    // Always sync the opened `learning/` directory after preflight + unlink under `engine.lock`,
    // so retrying after a prior `fsync` failure still guarantees durability before returning `Ok(())`.
    // SAFETY: `learning_fd` is an open directory descriptor.
    if unsafe { libc::fsync(learning_fd.as_raw_fd()) } != 0 {
        return Err(ClearError::Io);
    }
    // `lock_fd` drops here, releasing `flock` while keeping `engine.lock` intact.
    drop(lock_fd);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shanjie_win_proto::ClientConfig;
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        // Keep path short so Unix socket paths stay well within sun_path (104 on macOS, 107 on Linux).
        let d = PathBuf::from("/tmp").join(format!("bpm-clr-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn euid() -> u32 {
        // SAFETY: no preconditions.
        unsafe { libc::geteuid() }
    }

    fn make_learning_tree(data: &Path) -> PathBuf {
        let base = data.join("bopomola");
        let learn = base.join("learning");
        std::fs::create_dir_all(&learn).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&learn, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(LEARNING_FILES, ["learning.tsv", "learning.tsv.tmp", "learning.tsv.corrupt", "learning.tsv.prev"], "every file core/src/learn_store.rs writes");
        for f in LEARNING_FILES {
            let p = learn.join(f);
            std::fs::write(&p, b"data").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        learn
    }

    fn bind_mock(rt: &Path, name: &str) -> UnixListener {
        let dir = rt.join("bopomola");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock = dir.join(name);
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o700)).unwrap();
        listener
    }

    fn recv_frame(s: &mut std::os::unix::net::UnixStream) -> Vec<u8> {
        let mut head = [0u8; 4];
        s.read_exact(&mut head).unwrap();
        let n = proto::frame_len(head).unwrap();
        let mut buf = vec![0u8; n];
        buf[..4].copy_from_slice(&head);
        s.read_exact(&mut buf[4..]).unwrap();
        buf
    }

    #[derive(Clone, Copy)]
    enum MockReply {
        Normal { has_store: bool, cleared_ok: bool },
        NotReady,
        BadWelcomeSeq,
        BadClearedSeq,
        HangAfterAccept,
    }

    fn spawn_mock(listener: UnixListener, mode: MockReply) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            if matches!(mode, MockReply::HangAfterAccept) {
                std::thread::sleep(Duration::from_millis(600));
                return;
            }
            let f1 = recv_frame(&mut s);
            let (seq1, m1) = proto::decode_client(&f1).unwrap();
            assert!(matches!(m1, ClientMsg::Hello { .. }));
            match mode {
                MockReply::NotReady => {
                    let resp = proto::encode_server(seq1, &ServerMsg::NotReady).unwrap();
                    let _ = s.write_all(&resp);
                    return;
                }
                MockReply::BadWelcomeSeq => {
                    let cfg = ClientConfig { learning_status_flags: 0, ..ClientConfig::default() };
                    let resp = proto::encode_server(seq1 + 99, &ServerMsg::Welcome { build_hash: 0, config: cfg }).unwrap();
                    let _ = s.write_all(&resp);
                    return;
                }
                MockReply::Normal { has_store, cleared_ok } => {
                    let flags = if has_store { 0 } else { proto::LEARNING_STATUS_UNAVAILABLE };
                    let cfg = ClientConfig { learning_status_flags: flags, ..ClientConfig::default() };
                    let resp = proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: cfg }).unwrap();
                    s.write_all(&resp).unwrap();
                    let f2 = recv_frame(&mut s);
                    let (seq2, m2) = proto::decode_client(&f2).unwrap();
                    assert!(matches!(m2, ClientMsg::ClearLearning));
                    let resp2 = proto::encode_server(seq2, &ServerMsg::Cleared { ok: cleared_ok }).unwrap();
                    let _ = s.write_all(&resp2);
                }
                MockReply::BadClearedSeq => {
                    let cfg = ClientConfig { learning_status_flags: 0, ..ClientConfig::default() };
                    let resp = proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: cfg }).unwrap();
                    s.write_all(&resp).unwrap();
                    let f2 = recv_frame(&mut s);
                    let (seq2, m2) = proto::decode_client(&f2).unwrap();
                    assert!(matches!(m2, ClientMsg::ClearLearning));
                    let resp2 = proto::encode_server(seq2 + 42, &ServerMsg::Cleared { ok: true }).unwrap();
                    let _ = s.write_all(&resp2);
                }
                MockReply::HangAfterAccept => unreachable!(),
            }
        })
    }

    #[test]
    fn offline_missing_dirs_never_create_anything_or_engine_lock() {
        let d = scratch("miss");
        let gone = d.join("gone");
        assert_eq!(clear_learning_with(None, Some(gone.as_os_str()), None, euid()), Ok(()));
        assert!(!gone.exists());

        // Base exists without `learning/`: returns Ok(()) and must NOT create `engine.lock`.
        let base = d.join("bopomola");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Ok(()));
        assert!(!base.join("engine.lock").exists(), "engine.lock must not be created when learning/ is absent");
        assert!(!base.join("learning").exists());

        // Unset/relative XDG_DATA_HOME and HOME -> NoFolder.
        assert_eq!(clear_learning_with(None, None, None, euid()), Err(ClearError::NoFolder));
        assert_eq!(clear_learning_with(None, Some(OsStr::new("rel")), Some(OsStr::new("rel")), euid()), Err(ClearError::NoFolder));

        // Root / set-uid refused.
        assert_eq!(clear_learning_inner(None, Some(d.as_os_str()), None, euid(), true, SOCKET_DEADLINE), Err(ClearError::Root));

        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn offline_symlinks_refused_without_creating_engine_lock() {
        // `.local` symlink under HOME.
        let h = scratch("sym-home");
        let real = h.join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, h.join(".local")).unwrap();
        assert_eq!(clear_learning_with(None, None, Some(h.as_os_str()), euid()), Err(ClearError::Unsafe));
        assert!(!real.join("share/bopomola/engine.lock").exists());
        std::fs::remove_dir_all(&h).unwrap();

        // `learning` symlink under base: must refuse BEFORE creating `engine.lock`.
        let d = scratch("sym-lrn");
        let base = d.join("bopomola");
        let target = d.join("target");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(target.join("learning.tsv"), b"keep").unwrap();
        std::os::unix::fs::symlink(&target, base.join("learning")).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert!(!base.join("engine.lock").exists(), "engine.lock must not be created when learning is a symlink");
        assert!(target.join("learning.tsv").exists(), "target file must stay untouched");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn offline_busy_lock_and_exact_file_allowlist_and_lock_preserved() {
        let d = scratch("ok");
        let learn = make_learning_tree(&d);
        let userwords = learn.join("userwords.tsv");
        let extra = learn.join("other.txt");
        std::fs::write(&userwords, b"keep-userwords").unwrap();
        std::fs::write(&extra, b"keep-extra").unwrap();

        let lock_path = d.join("bopomola/engine.lock");
        let lock_file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path).unwrap();
        std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let lock_md_before = std::fs::symlink_metadata(&lock_path).unwrap();
        // Hold flock -> Busy and no files deleted.
        assert_eq!(unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Busy));
        assert!(learn.join("learning.tsv").exists());
        drop(lock_file);

        // Release flock -> succeeds, deletes exactly the allowlisted files, preserves userwords.tsv, other.txt, and engine.lock (dev, ino).
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Ok(()));
        for f in LEARNING_FILES {
            assert!(!learn.join(f).exists(), "{f} should be removed");
        }
        assert_eq!(std::fs::read(&userwords).unwrap(), b"keep-userwords");
        assert_eq!(std::fs::read(&extra).unwrap(), b"keep-extra");
        let lock_md_after = std::fs::symlink_metadata(&lock_path).unwrap();
        assert_eq!((lock_md_after.dev(), lock_md_after.ino()), (lock_md_before.dev(), lock_md_before.ino()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn offline_refuses_symlink_hardlink_fifo_dir_and_bad_dir_perms() {
        // 1. Symlink target file.
        let d = scratch("f-sym");
        let learn = make_learning_tree(&d);
        let outside = d.join("outside.tsv");
        std::fs::write(&outside, b"secret").unwrap();
        std::fs::remove_file(learn.join("learning.tsv")).unwrap();
        std::os::unix::fs::symlink(&outside, learn.join("learning.tsv")).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert!(std::fs::symlink_metadata(learn.join("learning.tsv")).unwrap().file_type().is_symlink());
        assert!(outside.exists());
        std::fs::remove_dir_all(&d).unwrap();

        // 2. Hard link (nlink == 2).
        let d = scratch("f-hl");
        let learn = make_learning_tree(&d);
        let hard = d.join("hard.tsv");
        std::fs::hard_link(learn.join("learning.tsv.tmp"), &hard).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert!(learn.join("learning.tsv.tmp").exists());
        std::fs::remove_dir_all(&d).unwrap();

        // 3. FIFO.
        let d = scratch("f-fifo");
        let learn = make_learning_tree(&d);
        std::fs::remove_file(learn.join("learning.tsv.corrupt")).unwrap();
        let cfifo = CString::new(learn.join("learning.tsv.corrupt").as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(cfifo.as_ptr(), 0o600) }, 0);
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert!(learn.join("learning.tsv.corrupt").exists());
        std::fs::remove_dir_all(&d).unwrap();

        // 4. Directory in place of learning.tsv.
        let d = scratch("f-dir");
        let learn = make_learning_tree(&d);
        std::fs::remove_file(learn.join("learning.tsv")).unwrap();
        std::fs::create_dir(learn.join("learning.tsv")).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert!(learn.join("learning.tsv").is_dir());
        std::fs::remove_dir_all(&d).unwrap();

        // 5. Group-writable learning/ dir or wrong uid.
        let d = scratch("f-perm");
        let learn = make_learning_tree(&d);
        std::fs::set_permissions(&learn, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert!(learn.join("learning.tsv").exists());
        std::fs::set_permissions(&learn, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid() + 1), Err(ClearError::Unsafe));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn runtime_dir_safety_failures_fail_closed_without_offline_fallback() {
        let rt = scratch("rt-bad");
        let data = scratch("rt-bad-d");
        let learn = make_learning_tree(&data);

        // XDG_RUNTIME_DIR with mode 0755 -> fail-closed OnlineFailed, disk untouched.
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(clear_learning_with(Some(rt.as_os_str()), Some(data.as_os_str()), None, euid()), Err(ClearError::OnlineFailed));
        assert!(learn.join("learning.tsv").exists());

        // Restore 0700, put a regular file where `engine.sock` belongs -> fail-closed OnlineFailed, disk untouched.
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bdir = rt.join("bopomola");
        std::fs::create_dir(&bdir).unwrap();
        std::fs::set_permissions(&bdir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(bdir.join("engine.sock"), b"not-a-socket").unwrap();
        std::fs::set_permissions(bdir.join("engine.sock"), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(clear_learning_with(Some(rt.as_os_str()), Some(data.as_os_str()), None, euid()), Err(ClearError::OnlineFailed));
        assert!(learn.join("learning.tsv").exists());

        std::fs::remove_dir_all(&rt).unwrap();
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn online_mock_servers_cover_ok_notready_seq_timeout_memory_and_dual_socket() {
        // 1. Normal single engine (has_store=true, ok=true) -> Ok(()), does not run offline delete.
        {
            let rt = scratch("m-ok");
            let data = scratch("m-ok-d");
            let learn = make_learning_tree(&data);
            let h = spawn_mock(bind_mock(&rt, "engine.sock"), MockReply::Normal { has_store: true, cleared_ok: true });
            assert_eq!(clear_learning_with(Some(rt.as_os_str()), Some(data.as_os_str()), None, euid()), Ok(()));
            h.join().unwrap();
            // Mock didn't touch disk; proves offline path was NOT entered.
            assert!(learn.join("learning.tsv").exists());
            std::fs::remove_dir_all(&rt).unwrap();
            std::fs::remove_dir_all(&data).unwrap();
        }

        // 2. NotReady / bad Welcome seq / bad Cleared seq / timeout -> OnlineFailed, never touches disk.
        for (tag, mode) in [
            ("m-nr", MockReply::NotReady),
            ("m-ws", MockReply::BadWelcomeSeq),
            ("m-cs", MockReply::BadClearedSeq),
            ("m-to", MockReply::HangAfterAccept),
        ] {
            let rt = scratch(tag);
            let data = scratch(&format!("{tag}-d"));
            let learn = make_learning_tree(&data);
            let h = spawn_mock(bind_mock(&rt, "ibus.sock"), mode);
            let res = clear_learning_inner(
                Some(rt.as_os_str()),
                Some(data.as_os_str()),
                None,
                euid(),
                false,
                Duration::from_millis(200),
            );
            assert_eq!(res, Err(ClearError::OnlineFailed), "{tag}");
            assert!(learn.join("learning.tsv").exists(), "{tag} must not fall back to offline");
            h.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
            std::fs::remove_dir_all(&data).unwrap();
        }

        // 3. Single memory-only engine (has_store=false, ok=false) -> EngineRefused, never touches disk.
        {
            let rt = scratch("m-mem");
            let data = scratch("m-mem-d");
            let learn = make_learning_tree(&data);
            let h = spawn_mock(bind_mock(&rt, "engine.sock"), MockReply::Normal { has_store: false, cleared_ok: false });
            assert_eq!(clear_learning_with(Some(rt.as_os_str()), Some(data.as_os_str()), None, euid()), Err(ClearError::EngineRefused));
            h.join().unwrap();
            assert!(learn.join("learning.tsv").exists());
            std::fs::remove_dir_all(&rt).unwrap();
            std::fs::remove_dir_all(&data).unwrap();
        }

        // 4. Dual sockets: ibus.sock memory-only (has_store=false, ok=false) + engine.sock store-holder (has_store=true, ok=true) -> Ok(()).
        {
            let rt = scratch("m-dual");
            let data = scratch("m-dual-d");
            let learn = make_learning_tree(&data);
            let h1 = spawn_mock(bind_mock(&rt, "ibus.sock"), MockReply::Normal { has_store: false, cleared_ok: false });
            let h2 = spawn_mock(bind_mock(&rt, "engine.sock"), MockReply::Normal { has_store: true, cleared_ok: true });
            assert_eq!(clear_learning_with(Some(rt.as_os_str()), Some(data.as_os_str()), None, euid()), Ok(()));
            h1.join().unwrap();
            h2.join().unwrap();
            assert!(learn.join("learning.tsv").exists());
            std::fs::remove_dir_all(&rt).unwrap();
            std::fs::remove_dir_all(&data).unwrap();
        }

        // 5. Stale socket (listener dropped -> ECONNREFUSED) falls back to offline and clears disk.
        {
            let rt = scratch("m-stale");
            let data = scratch("m-stale-d");
            let learn = make_learning_tree(&data);
            let listener = bind_mock(&rt, "engine.sock");
            drop(listener); // leaves socket inode behind -> ECONNREFUSED
            assert_eq!(clear_learning_with(Some(rt.as_os_str()), Some(data.as_os_str()), None, euid()), Ok(()));
            assert!(!learn.join("learning.tsv").exists());
            std::fs::remove_dir_all(&rt).unwrap();
            std::fs::remove_dir_all(&data).unwrap();
        }
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::*;
    use crate::test_support::{euid, mkfifo, scratch};
    use shanjie_win_proto::ClientConfig;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    fn chmod(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// `data/bopomola/learning` with all the learning files; returns the `bopomola` folder.
    fn tree(data: &Path) -> PathBuf {
        let base = data.join(DATA_DIR_NAME);
        std::fs::create_dir_all(base.join(LEARNING_DIR_NAME)).unwrap();
        chmod(&base, 0o700);
        chmod(&base.join(LEARNING_DIR_NAME), 0o700);
        for f in LEARNING_FILES {
            std::fs::write(base.join(LEARNING_DIR_NAME).join(f), b"data").unwrap();
        }
        base
    }

    fn learned(base: &Path) -> usize {
        LEARNING_FILES.iter().filter(|f| std::fs::read(base.join(LEARNING_DIR_NAME).join(f)).is_ok_and(|b| b == b"data")).count()
    }

    #[test]
    fn unsafe_data_folders_are_refused_before_the_lock_is_made() {
        // The base folder writable by the group, and a symlink.
        let d = scratch("cl-base");
        let base = tree(&d);
        chmod(&base, 0o770);
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        chmod(&base, 0o700);
        std::fs::rename(&base, d.join("real")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), &base).unwrap();
        assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe));
        assert_eq!(learned(&d.join("real")), LEARNING_FILES.len());
        assert!(!d.join("real").join(LOCK_FILE_NAME).exists());
        // XDG_DATA_HOME is a regular file.
        std::fs::write(d.join("plain"), b"").unwrap();
        assert_eq!(clear_learning_with(None, Some(d.join("plain").as_os_str()), None, euid()), Err(ClearError::Unsafe));
        std::fs::remove_dir_all(&d).unwrap();
        // `.local/share` is a symlink.
        let h = scratch("cl-share");
        let base = tree(&h.join("elsewhere"));
        std::fs::create_dir(h.join(".local")).unwrap();
        std::os::unix::fs::symlink(h.join("elsewhere"), h.join(".local/share")).unwrap();
        assert_eq!(clear_learning_with(None, None, Some(h.as_os_str()), euid()), Err(ClearError::Unsafe));
        assert!(learned(&base) == LEARNING_FILES.len() && !base.join(LOCK_FILE_NAME).exists());
        std::fs::remove_dir_all(&h).unwrap();
        // An empty XDG_DATA_HOME is unset: HOME is used.
        let h = scratch("cl-home");
        let base = tree(&h.join(".local/share"));
        assert_eq!(clear_learning_with(None, Some(OsStr::new("")), Some(h.as_os_str()), euid()), Ok(()));
        assert_eq!(learned(&base), 0);
        std::fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn an_unsafe_lock_file_stops_the_clearing() {
        for how in ["symlink", "fifo", "folder", "hard link"] {
            let d = scratch("cl-lock");
            let base = tree(&d);
            let (lock, target) = (base.join(LOCK_FILE_NAME), d.join("target"));
            std::fs::write(&target, b"keep").unwrap();
            match how {
                "symlink" => std::os::unix::fs::symlink(&target, &lock).unwrap(),
                "fifo" => mkfifo(&lock),
                "folder" => std::fs::create_dir(&lock).unwrap(),
                _ => std::fs::hard_link(&target, &lock).unwrap(),
            }
            assert_eq!(clear_learning_with(None, Some(d.as_os_str()), None, euid()), Err(ClearError::Unsafe), "{how}");
            assert_eq!((learned(&base), std::fs::read(&target).unwrap().as_slice()), (LEARNING_FILES.len(), b"keep".as_slice()), "{how}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn an_unusable_runtime_folder_never_falls_back_to_the_files() {
        let d = scratch("cl-rt");
        let base = tree(&d.join("data"));
        let check = |rt: &OsStr, what: &str| {
            let got = clear_learning_with(Some(rt), Some(d.join("data").as_os_str()), None, euid());
            assert_eq!((got, learned(&base)), (Err(ClearError::OnlineFailed), LEARNING_FILES.len()), "{what}");
        };
        check(OsStr::new(""), "empty");
        check(OsStr::new("run"), "relative");
        check(d.join("none").as_os_str(), "missing");
        std::fs::write(d.join("plain"), b"").unwrap();
        check(d.join("plain").as_os_str(), "a file");

        let rt = d.join("rt");
        let dir = rt.join(ipc::RUNTIME_DIR_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        chmod(&rt, 0o700);
        chmod(&dir, 0o750);
        check(rt.as_os_str(), "group bits");
        chmod(&dir, 0o700);
        std::fs::rename(&dir, d.join("real")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), &dir).unwrap();
        check(rt.as_os_str(), "a symlink");
        std::fs::remove_file(&dir).unwrap();
        std::fs::rename(d.join("real"), &dir).unwrap();

        // A live socket whose path does not fit a socket address (the folder is renamed after the bind).
        let listener = UnixListener::bind(dir.join("engine.sock")).unwrap();
        chmod(&dir.join("engine.sock"), 0o700);
        let long = d.join("r".repeat(120));
        std::fs::rename(&rt, &long).unwrap();
        check(long.as_os_str(), "a path too long");
        drop(listener);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn bind(rt: &Path, name: &str) -> UnixListener {
        let dir = rt.join(ipc::RUNTIME_DIR_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        chmod(&dir, 0o700);
        let l = UnixListener::bind(dir.join(name)).unwrap();
        chmod(&dir.join(name), 0o700);
        l
    }

    fn frame(s: &mut UnixStream) -> (u64, ClientMsg) {
        let mut head = [0u8; 4];
        s.read_exact(&mut head).unwrap();
        let mut buf = vec![0u8; proto::frame_len(head).unwrap()];
        buf[..4].copy_from_slice(&head);
        s.read_exact(&mut buf[4..]).unwrap();
        proto::decode_client(&buf).unwrap()
    }

    fn welcome(seq: u64, has_store: bool) -> Vec<u8> {
        let flags = if has_store { 0 } else { proto::LEARNING_STATUS_UNAVAILABLE };
        let config = ClientConfig { learning_status_flags: flags, ..ClientConfig::default() };
        proto::encode_server(seq, &ServerMsg::Welcome { build_hash: 0, config }).unwrap()
    }

    #[test]
    fn hostile_answers_to_the_hello_clear_nothing() {
        let good = welcome(1, true);
        let answers: Vec<(&str, Vec<u8>)> = vec![
            ("Cleared", proto::encode_server(1, &ServerMsg::Cleared { ok: true }).unwrap()),
            ("Refuse", proto::encode_server(1, &ServerMsg::Refuse { reason: 1 }).unwrap()),
            ("length 0", 0u32.to_le_bytes().to_vec()),
            ("length 15", 15u32.to_le_bytes().to_vec()),
            ("length 65537", 65_537u32.to_le_bytes().to_vec()),
            ("length max", u32::MAX.to_le_bytes().to_vec()),
            ("half a frame", good[..good.len() / 2].to_vec()),
        ];
        for (what, bytes) in answers {
            let d = scratch("cl-raw");
            let base = tree(&d.join("data"));
            let l = bind(&d, "engine.sock");
            let h = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                assert!(matches!(frame(&mut s).1, ClientMsg::Hello { .. }));
                let _ = s.write_all(&bytes);
            });
            assert_eq!(clear_learning_with(Some(d.as_os_str()), Some(d.join("data").as_os_str()), None, euid()), Err(ClearError::OnlineFailed), "{what}");
            h.join().unwrap();
            assert_eq!(learned(&base), LEARNING_FILES.len(), "{what}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn an_answer_in_drips_is_cut_at_the_deadline() {
        const DEADLINE: Duration = Duration::from_millis(300);
        let d = scratch("cl-drip");
        let base = tree(&d.join("data"));
        let l = bind(&d, "engine.sock");
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            frame(&mut s);
            for b in welcome(1, true) {
                if s.write_all(&[b]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let t0 = Instant::now();
        let got = clear_learning_inner(Some(d.as_os_str()), Some(d.join("data").as_os_str()), None, euid(), false, DEADLINE);
        let took = t0.elapsed();
        assert_eq!((got, learned(&base)), (Err(ClearError::OnlineFailed), LEARNING_FILES.len()));
        // poll counts whole milliseconds, so it may end just before the deadline.
        assert!(took >= DEADLINE - Duration::from_millis(1) && took < Duration::from_millis(2_500), "{took:?}: the whole answer takes longer");
        h.join().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn one_store_that_could_not_clear_is_a_refusal() {
        let d = scratch("cl-two");
        let base = tree(&d.join("data"));
        let hs = [("ibus.sock", false), ("engine.sock", true)].map(|(name, ok)| {
            let l = bind(&d, name);
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let (seq, _) = frame(&mut s);
                s.write_all(&welcome(seq, true)).unwrap();
                let (seq, m) = frame(&mut s);
                assert!(matches!(m, ClientMsg::ClearLearning));
                s.write_all(&proto::encode_server(seq, &ServerMsg::Cleared { ok }).unwrap()).unwrap();
            })
        });
        assert_eq!(clear_learning_with(Some(d.as_os_str()), Some(d.join("data").as_os_str()), None, euid()), Err(ClearError::EngineRefused));
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(learned(&base), LEARNING_FILES.len());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
