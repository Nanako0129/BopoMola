//! The transport and the safety checks of `bopomola-engine --socket` (LINUX-C4 §2.1; docs/spec/linux.md §7): the process
//! setup, the socket's folder and path, binding under a lock, the peer checks (same uid, not sandboxed), the frame reader with
//! its deadlines, and the 30-second "still ours" check. What a message does is the binary's (`serve.rs`, the shared
//! `engine.rs`). Built on every Unix so the frame reader and the folder checks are tested on macOS too; the peer checks are
//! Linux's (`--socket` exists on other Unix systems only in a development build). R2: nothing here prints a path, a frame or
//! a peer's pid.

use shanjie_win_proto::wipe::Zeroed;
use std::ffi::{CString, OsStr};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const DIR_NAME: &str = "bopomola";
pub const SOCK_NAME: &str = "engine.sock";
pub const BIND_LOCK_NAME: &str = "engine.sock.lock";
pub const IBUS_SOCK_NAME: &str = "ibus.sock";
pub const IBUS_BIND_LOCK_NAME: &str = "ibus.sock.lock";
/// `sizeof(sun_path) - 1`: the longest pathname a `sockaddr_un` holds with its NUL.
pub const SUN_PATH_MAX: usize = 107;
/// Connections open at once; the 17th is closed at accept.
pub const MAX_CONNS: u32 = 16;
/// The `Hello` must be in within this of the accept.
pub const HELLO: Duration = Duration::from_secs(1);
/// Once the first byte of a frame is in, the rest must follow within this.
pub const FRAME: Duration = Duration::from_secs(1);
/// One write may take this long.
pub const WRITE: Duration = Duration::from_secs(1);
/// How often the socket path and the learning lock are checked.
pub const STALE_CHECK: Duration = Duration::from_secs(30);
/// With no connection for this long the engine ends (the addon starts it again).
pub const IDLE_EXIT: Duration = Duration::from_secs(600);

/// `XDG_RUNTIME_DIR` unset, not absolute, not a 0700 folder of the effective uid, or the socket path too long.
pub const EXIT_RUNTIME_DIR: i32 = 11;
/// The `bopomola` folder, its lock or the socket failed a check or could not be made.
pub const EXIT_BIND: i32 = 12;
/// Run as root, or with an effective uid other than the real one, or the setup (fork) failed.
pub const EXIT_SETUP: i32 = 13;

fn euid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a fresh descriptor nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid out value.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: open descriptor, valid out pointer.
    if unsafe { libc::fstat(fd, &mut st) } == 0 {
        Ok(st)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn cstr(b: &[u8]) -> io::Result<CString> {
    CString::new(b).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Process setup, first thing in `--socket` and before any thread (§2.1 item 2): one `fork` whose parent `_exit(0)`s at once
/// (the addon reaps that one child; the engine goes on as the grandchild), `umask(077)` for good, every descriptor from 3 up
/// closed, no core dump and not dumpable, and no root or setuid run. `Err` is the exit code.
pub fn detach_and_harden() -> Result<(), i32> {
    // SAFETY: called while the process has a single thread; the child only continues ordinary Rust code.
    match unsafe { libc::fork() } {
        -1 => return Err(EXIT_SETUP),
        0 => {}
        // SAFETY: the parent ends at once without running destructors or atexit handlers.
        _ => unsafe { libc::_exit(0) },
    }
    // SAFETY: umask cannot fail.
    unsafe { libc::umask(0o077) };
    close_from_3();
    #[cfg(target_os = "linux")]
    crate::supervisor::harden();
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    if euid() == 0 || euid() != uid {
        return Err(EXIT_SETUP);
    }
    Ok(())
}

/// Closes every descriptor from 3 up: `close_range(3, ~0U, 0)`, else one by one from the descriptor folder.
fn close_from_3() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: close_range(2) with valid arguments; failure (kernel < 5.9) falls through to the loop.
        if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, 0 as libc::c_uint) } == 0 {
            return;
        }
    }
    let dir = if cfg!(target_os = "linux") { "/proc/self/fd" } else { "/dev/fd" };
    let fds: Vec<RawFd> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).filter(|&n| n >= 3).collect(),
        Err(_) => return,
    };
    // The folder's own descriptor is closed once the iterator is dropped; closing its number again only gives EBADF.
    for fd in fds {
        // SAFETY: closing descriptors this process inherited; nothing in this process uses them yet.
        unsafe { libc::close(fd) };
    }
}

/// Why the socket could not be set up.
#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    RuntimeDir,
    Unsafe,
    /// Another engine of this account holds the bind lock: it serves the socket.
    Busy,
}

impl Fail {
    pub fn code(&self) -> i32 {
        match self {
            Fail::RuntimeDir => EXIT_RUNTIME_DIR,
            Fail::Unsafe => EXIT_BIND,
            Fail::Busy => 0,
        }
    }

    /// One fixed English line for stderr (R2: no path).
    pub fn message(&self) -> &'static str {
        match self {
            Fail::RuntimeDir => "bopomola-engine: XDG_RUNTIME_DIR is unset or unsafe; no socket",
            Fail::Unsafe => "bopomola-engine: the socket folder or its lock failed a safety check; no socket",
            Fail::Busy => "bopomola-engine: another engine serves the socket",
        }
    }
}

/// `$XDG_RUNTIME_DIR/bopomola/<sock_name>` for this value of `XDG_RUNTIME_DIR`: absolute, and the whole path within
/// [`SUN_PATH_MAX`] bytes. Never a fallback to `/tmp`.
pub fn socket_path_named(xdg_runtime_dir: Option<&OsStr>, sock_name: &str) -> Result<PathBuf, Fail> {
    let d = xdg_runtime_dir.filter(|v| v.as_bytes().first() == Some(&b'/')).ok_or(Fail::RuntimeDir)?;
    let p = Path::new(d).join(DIR_NAME).join(sock_name);
    if p.as_os_str().len() > SUN_PATH_MAX || p.as_os_str().as_bytes().contains(&0) {
        return Err(Fail::RuntimeDir);
    }
    Ok(p)
}

/// `$XDG_RUNTIME_DIR/bopomola/engine.sock` for this value of `XDG_RUNTIME_DIR`: absolute, and the whole path within
/// [`SUN_PATH_MAX`] bytes. Never a fallback to `/tmp`.
pub fn socket_path(xdg_runtime_dir: Option<&OsStr>) -> Result<PathBuf, Fail> {
    socket_path_named(xdg_runtime_dir, SOCK_NAME)
}

/// A folder this process may keep a socket in: a directory owned by the effective uid with no group or other bits (`exact`: mode
/// exactly 0700, for `XDG_RUNTIME_DIR` itself).
fn dir_ok(st: &libc::stat, exact: bool) -> bool {
    let mode = st.st_mode as u32 & 0o777;
    st.st_mode & libc::S_IFMT == libc::S_IFDIR && st.st_uid == euid() && if exact { mode == 0o700 } else { mode & 0o077 == 0 }
}

/// A bound, listening socket and what keeps it ours.
pub struct Bound {
    pub listener: UnixListener,
    pub path: PathBuf,
    dev_ino: (u64, u64),
    _lock: OwnedFd,
}

/// (device, inode) of `p` itself (not followed).
fn dev_ino(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// Creates (0700, `mkdirat`) and opens (`O_NOFOLLOW`) `name` under `parent`, checked like [`dir_ok`].
fn sub_dir(parent: &OwnedFd, name: &str) -> Result<OwnedFd, Fail> {
    let n = cstr(name.as_bytes()).map_err(|_| Fail::Unsafe)?;
    // SAFETY: open directory descriptor, NUL-terminated name.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), n.as_ptr(), 0o700) } != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
        return Err(Fail::Unsafe);
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: as above.
    let fd = owned(unsafe { libc::openat(parent.as_raw_fd(), n.as_ptr(), flags) }).map_err(|_| Fail::Unsafe)?;
    match fstat(fd.as_raw_fd()) {
        Ok(st) if dir_ok(&st, false) => Ok(fd),
        _ => Err(Fail::Unsafe),
    }
}

/// `<lock_name>` under `dir`, opened like the learning lock and taken with `flock(LOCK_EX | LOCK_NB)`: only its holder may
/// remove a stale socket and bind.
fn take_bind_lock(dir: &OwnedFd, lock_name: &str) -> Result<OwnedFd, Fail> {
    let n = cstr(lock_name.as_bytes()).map_err(|_| Fail::Unsafe)?;
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: open directory descriptor, NUL-terminated name, the mode as the variadic argument.
    let lock = owned(unsafe { libc::openat(dir.as_raw_fd(), n.as_ptr(), flags, 0o600 as libc::c_uint) }).map_err(|_| Fail::Unsafe)?;
    let st = fstat(lock.as_raw_fd()).map_err(|_| Fail::Unsafe)?;
    if st.st_mode & libc::S_IFMT != libc::S_IFREG || st.st_uid != euid() || st.st_nlink != 1 {
        return Err(Fail::Unsafe);
    }
    // SAFETY: open descriptor owned here.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(if io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK) { Fail::Busy } else { Fail::Unsafe });
    }
    Ok(lock)
}

/// Removes a stale socket under the lock, binds `dir/<sock_name>`, and checks what was bound.
fn bind_in(dir: &OwnedFd, path: PathBuf, sock_name: &str, lock_name: &str, open_to_all: bool) -> Result<Bound, Fail> {
    let lock = take_bind_lock(dir, lock_name)?;
    let n = cstr(sock_name.as_bytes()).map_err(|_| Fail::Unsafe)?;
    // SAFETY: open directory descriptor, NUL-terminated name; ENOENT is the usual answer.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), n.as_ptr(), 0) } != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
        return Err(Fail::Unsafe);
    }
    // A pathname socket only: the path is absolute, so it never starts with the NUL of an abstract name.
    debug_assert!(path.as_os_str().as_bytes().first() == Some(&b'/'));
    let listener = UnixListener::bind(&path).map_err(|_| Fail::Unsafe)?;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let cleanup = || {
        // SAFETY: open directory descriptor, NUL-terminated name of the socket just bound under our lock.
        unsafe { libc::unlinkat(dir.as_raw_fd(), n.as_ptr(), 0) };
    };
    let Ok(md) = std::fs::symlink_metadata(&path) else {
        cleanup();
        return Err(Fail::Unsafe);
    };
    // Under umask 077 the socket is 0700 (not required to be exactly 0600): no group or other bit at all.
    if !md.file_type().is_socket() || md.uid() != euid() || md.mode() & 0o077 != 0 {
        cleanup();
        return Err(Fail::Unsafe);
    }
    if open_to_all && std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).is_err() {
        cleanup();
        return Err(Fail::Unsafe);
    }
    Ok(Bound { listener, dev_ino: (md.dev(), md.ino()), path, _lock: lock })
}

fn refuse_root_or_setuid() -> bool {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    euid() == 0 || euid() != uid
}

/// Binds a named engine socket (`sock_name`, guarded by `lock_name`) under `$XDG_RUNTIME_DIR/bopomola`.
/// Refuses root or set-uid processes before touching the filesystem.
pub fn bind_named(xdg_runtime_dir: Option<&OsStr>, sock_name: &str, lock_name: &str) -> Result<Bound, Fail> {
    if refuse_root_or_setuid() {
        return Err(Fail::Unsafe);
    }
    let path = socket_path_named(xdg_runtime_dir, sock_name)?;
    let runtime = path.parent().and_then(Path::parent).ok_or(Fail::RuntimeDir)?;
    let c = cstr(runtime.as_os_str().as_bytes()).map_err(|_| Fail::RuntimeDir)?;
    // SAFETY: NUL-terminated path.
    let rt = owned(unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }).map_err(|_| Fail::RuntimeDir)?;
    match fstat(rt.as_raw_fd()) {
        Ok(st) if dir_ok(&st, true) => {}
        _ => return Err(Fail::RuntimeDir),
    }
    let dir = sub_dir(&rt, DIR_NAME)?;
    bind_in(&dir, path, sock_name, lock_name, false)
}

/// Binds the engine's socket for this `XDG_RUNTIME_DIR` (§2.1 items 3-4).
pub fn bind(xdg_runtime_dir: Option<&OsStr>) -> Result<Bound, Fail> {
    #[cfg(feature = "dev")]
    if let Some(d) = std::env::var_os("BOPOMOLA_TEST_SOCKET_DIR") {
        if refuse_root_or_setuid() {
            return Err(Fail::Unsafe);
        }
        return bind_for_test(Path::new(&d));
    }
    bind_named(xdg_runtime_dir, SOCK_NAME, BIND_LOCK_NAME)
}

/// Development builds only (§3, the other-uid test): the socket in the given folder (which may be 0777), opened to everyone so
/// a connect from another uid gets as far as the `SO_PEERCRED` check.
#[cfg(feature = "dev")]
fn bind_for_test(d: &Path) -> Result<Bound, Fail> {
    let c = cstr(d.as_os_str().as_bytes()).map_err(|_| Fail::RuntimeDir)?;
    // SAFETY: NUL-terminated path.
    let dir = owned(unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }).map_err(|_| Fail::RuntimeDir)?;
    let path = d.join(SOCK_NAME);
    if path.as_os_str().len() > SUN_PATH_MAX {
        return Err(Fail::RuntimeDir);
    }
    bind_in(&dir, path, SOCK_NAME, BIND_LOCK_NAME, true)
}

impl Bound {
    /// The socket path still names the socket this process bound (§2.1 item 8).
    pub fn still_ours(&self) -> bool {
        dev_ino(&self.path) == Some(self.dev_ino)
    }

    /// Removes the socket file when it is still the one bound here (on a clean end; the bind lock is still held).
    pub fn unlink_if_ours(&self) {
        if self.still_ours() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The connecting process as the kernel saw it at `connect`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Peer {
    pub uid: u32,
    /// 0 when not known (another pid namespace, or the platform does not say).
    pub pid: i32,
}

/// `SO_PEERCRED` (Linux); `getpeereid` and `LOCAL_PEERPID` (macOS, development builds).
pub fn peer(fd: RawFd) -> Option<Peer> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an all-zero ucred is valid; getsockopt writes at most `len` bytes.
        let mut c: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid socket descriptor and out pointers.
        let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
        (rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()).then_some(Peer { uid: c.uid, pid: c.pid })
    }
    #[cfg(target_os = "macos")]
    {
        let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
        // SAFETY: valid socket descriptor and out pointers.
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return None;
        }
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: as above; LOCAL_PEERPID writes a pid_t.
        let ok = unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&mut pid as *mut libc::pid_t).cast(), &mut len) } == 0;
        Some(Peer { uid, pid: if ok { pid } else { 0 } })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = fd;
        None
    }
}

/// Whether the peer runs in a Flatpak or Snap sandbox (§2.1 item 5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sandbox {
    No,
    Yes,
    /// The checks could not be made, or the process ended or changed while they were made: treated as sandboxed.
    Unknown,
}

/// Whether a `/proc/<pid>/cgroup` text is a sandboxed app's: one component of a path starts as a Flatpak app scope (`app-flatpak-`) does, or as
/// a Snap scope or service (`snap.`) does and the snap confines the process (`snap_confines`, asked only then). The same letters inside a name
/// (`mysnap.service`) say nothing.
pub fn cgroup_sandboxed(cgroup: &str, confined: impl FnOnce() -> bool) -> bool {
    let any = |mark: &str| cgroup.split(['/', '\n']).any(|c| c.starts_with(mark));
    any("app-flatpak-") || (any("snap.") && confined())
}

/// Whether `pid`, in a Snap scope, is confined by the snap. Whatever is started from the terminal of a classic snap, which is not confined,
/// inherits its scope, a plain fcitx5 too. Such a process has this one's mounts or, where snapd gives every classic snap a mount namespace of its
/// own (`parallel-instances`), still the same root and no AppArmor profile that is enforced. A strictly confined snap runs in the root of its base
/// under an enforced profile; the profile is asked for because the system's root can be reached from in there (`/var/lib/snapd/hostfs`). What
/// cannot be read counts as confined.
#[cfg(target_os = "linux")]
fn snap_confines(pid: i32) -> bool {
    let label = std::fs::read_to_string(format!("/proc/{pid}/attr/current")).ok();
    confined_by(same_mounts(pid), same_root(pid), label.as_deref())
}

/// The rule of `snap_confines`; `label` is `None` when it cannot be read.
pub fn confined_by(same_mounts: bool, same_root: bool, label: Option<&str>) -> bool {
    !(same_mounts || same_root && label.is_some_and(apparmor_free))
}

/// An AppArmor label (`/proc/<pid>/attr/current`) under which nothing is refused. Any other text, another security module's too, is not one.
pub fn apparmor_free(label: &str) -> bool {
    let l = label.trim_end_matches(['\0', '\n']);
    l == "unconfined" || l.ends_with(" (complain)") || l.ends_with(" (unconfined)")
}

/// The root folder of `pid` is this process's; `false` when either cannot be read.
#[cfg(target_os = "linux")]
fn same_root(pid: i32) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata("/"), std::fs::metadata(format!("/proc/{pid}/root/"))) {
        (Ok(own), Ok(peer)) => (own.dev(), own.ino()) == (peer.dev(), peer.ino()),
        _ => false,
    }
}

/// `pid` runs in this process's mount namespace; `false` when either cannot be read.
#[cfg(target_os = "linux")]
fn same_mounts(pid: i32) -> bool {
    match (std::fs::read_link("/proc/self/ns/mnt"), std::fs::read_link(format!("/proc/{pid}/ns/mnt"))) {
        (Ok(own), Ok(peer)) => own == peer,
        _ => false,
    }
}

/// Whether a connection just accepted may be served: a peer of this uid that is not sandboxed. A refusal for the sandbox is told once per
/// process, in a fixed line on stderr: the user sees nothing but keys that pass through.
pub fn admitted(fd: RawFd) -> bool {
    let Some(p) = peer(fd).filter(|p| p.uid == euid()) else { return false };
    if sandbox(fd, p.pid) == Sandbox::No {
        return true;
    }
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| crate::say!("bopomola-engine: refused a program that runs in a Snap or Flatpak sandbox, or that could not be checked"));
    false
}

/// Whether the peer of `fd` has the files of this process: the same mount namespace. Asked on top of `admitted`, which also lets in programs with mounts of
/// their own, for the messages that show or delete the words the user added (docs/spec/user-words.md §6.2). What cannot be read is not the same.
#[cfg(target_os = "linux")]
pub fn shares_mounts(fd: RawFd) -> bool {
    peer(fd).is_some_and(|p| peer_has_mounts(fd, p.pid))
}

/// `shares_mounts` of the peer of `fd` whose pid is `pid`.
#[cfg(target_os = "linux")]
fn peer_has_mounts(fd: RawFd, pid: i32) -> bool {
    let Some(pidfd) = peer_pidfd(fd, pid) else { return false };
    // Alive is asked last, as in `sandbox`: until then the pid was the peer's.
    same_mounts(pid) && alive(&pidfd)
}

/// Non-Linux Unix (`--socket` in a development build only): there are no mount namespaces.
#[cfg(not(target_os = "linux"))]
pub fn shares_mounts(_fd: RawFd) -> bool {
    true
}

/// `SO_PEERPIDFD` (Linux 6.5; asm-generic value, the same on x86_64 and aarch64).
#[cfg(target_os = "linux")]
const SO_PEERPIDFD: libc::c_int = 77;

/// A pidfd of the peer: `SO_PEERPIDFD` names the very process that connected. Only on a kernel that does not know it (< 6.5) `pidfd_open(pid)`,
/// which a pid reused in the meantime could fool (a window of microseconds between the connect and this call). Any other error leaves the
/// peer unknown. It may have ended (6.5 to 6.15 say so with an error), and its pid may be another process by now.
#[cfg(target_os = "linux")]
fn peer_pidfd(fd: RawFd, pid: i32) -> Option<OwnedFd> {
    let mut pfd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: valid socket descriptor and out pointers.
    if unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, SO_PEERPIDFD, (&mut pfd as *mut libc::c_int).cast(), &mut len) } == 0 && pfd >= 0 {
        return owned(pfd).ok();
    }
    if io::Error::last_os_error().raw_os_error() != Some(libc::ENOPROTOOPT) {
        return None;
    }
    // SAFETY: pidfd_open(2) with flags 0.
    owned(unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as libc::c_int).ok()
}

/// The process of `pidfd` is still running (a pidfd is readable once it has exited).
#[cfg(target_os = "linux")]
fn alive(pidfd: &OwnedFd) -> bool {
    let mut p = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, no wait.
    (unsafe { libc::poll(&mut p, 1, 0) }) == 0
}

/// Whether the root folder of `pid` holds `/.flatpak-info`. The root is opened first and the file looked up in it: a process whose first thread has
/// ended while others run shows no root any more, and a path through it fails with the same "not found" as a missing file.
#[cfg(target_os = "linux")]
fn flatpak_marked(pid: i32) -> io::Result<bool> {
    let c = CString::new(format!("/proc/{pid}/root"))?;
    // SAFETY: a valid C string; the descriptor is owned below.
    let root = owned(unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: a live directory descriptor, a valid C string and room for one `stat`, which is not read.
    if unsafe { libc::fstatat(root.as_raw_fd(), c".flatpak-info".as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } == 0 {
        return Ok(true);
    }
    match io::Error::last_os_error() {
        e if e.kind() == io::ErrorKind::NotFound => Ok(false),
        e => Err(e),
    }
}

/// The sandbox check of §2.1 item 5 on the connected socket `fd` whose peer is `pid`: `/proc/<pid>/root/.flatpak-info` exists,
/// or `/proc/<pid>/cgroup` names a Flatpak scope, or a Snap one of a process that the snap confines (`snap_confines`). The pid is used for nothing else and never recorded.
#[cfg(target_os = "linux")]
pub fn sandbox(fd: RawFd, pid: i32) -> Sandbox {
    if pid <= 0 {
        return Sandbox::Unknown;
    }
    let Some(pidfd) = peer_pidfd(fd, pid) else { return Sandbox::Unknown };
    let verdict = match flatpak_marked(pid) {
        Ok(true) => Sandbox::Yes,
        Ok(false) => match std::fs::read_to_string(format!("/proc/{pid}/cgroup")) {
            Ok(t) if cgroup_sandboxed(&t, || snap_confines(pid)) => Sandbox::Yes,
            Ok(_) => Sandbox::No,
            Err(_) => Sandbox::Unknown,
        },
        Err(_) => Sandbox::Unknown,
    };
    // Read after the checks: an ended process (or, through `pidfd_open`, a reused pid) cannot pass as "No".
    if alive(&pidfd) {
        verdict
    } else {
        Sandbox::Unknown
    }
}

/// Non-Linux Unix (`--socket` in a development build only): there is no Flatpak or Snap to check.
#[cfg(not(target_os = "linux"))]
pub fn sandbox(_fd: RawFd, _pid: i32) -> Sandbox {
    Sandbox::No
}

/// Reads exactly `buf` by `deadline` (`None`: no limit). `there`: past it, what has already arrived is still taken, without waiting. When this process
/// itself was held up in the middle of a frame (stopped, or paged out), the clock went on but the client had sent everything in time.
fn read_exact_by(s: &mut UnixStream, buf: &mut [u8], deadline: Option<Instant>, there: bool) -> io::Result<()> {
    let mut got = 0;
    while got < buf.len() {
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let read = if left.is_some_and(|l| l.is_zero()) {
            if !there {
                return Err(io::ErrorKind::TimedOut.into());
            }
            read_now(s, &mut buf[got..])
        } else {
            // std refuses a zero timeout.
            s.set_read_timeout(left.map(|l| l.max(Duration::from_millis(1))))?;
            match s.read(&mut buf[got..]) {
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                r => r,
            }
        };
        match read {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(io::ErrorKind::TimedOut.into()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// What is there now; `WouldBlock` when nothing is. The socket itself stays blocking, or its writes would lose their time limit.
fn read_now(s: &UnixStream, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: a live socket and a live buffer of that length.
    let n = unsafe { libc::recv(s.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n as usize)
}

/// One frame of a connection (§2.1 item 5): its first byte by `first_by` (`None`: a connection may idle forever), then the whole
/// frame within [`FRAME`] of that byte and by `all_by`. `all_by` is the limit of a peer that is not let in yet and holds whatever has arrived; [`FRAME`]
/// alone is about a peer that stops in the middle, so a frame that is there is read however late this process gets to it. The length is checked (`frame_len`) before anything is allocated.
/// Strictly capped at `MAX_LEN` (64 KiB); partial reads are zeroed on error.
pub fn read_frame(s: &mut UnixStream, first_by: Option<Instant>, all_by: Option<Instant>) -> io::Result<Vec<u8>> {
    read_frame_within(s, first_by, all_by, FRAME, None).map(Zeroed::into_inner)
}

/// Post-`Hello` header-first frame reader: permits `len` in `(MAX_LEN + 1)..=MAX_IMPORT_FRAME_LEN` ONLY when
/// `proto == PROTO && ty == T_IMPORT_USER_WORDS && shares_mounts(fd)` BEFORE allocating `> MAX_LEN`, and returns
/// `Zeroed<Vec<u8>>` (zeroing partial reads on error and wiping on drop).
pub fn read_frame_after_hello(s: &mut UnixStream, first_by: Option<Instant>, all_by: Option<Instant>) -> io::Result<Zeroed<Vec<u8>>> {
    let fd = s.as_raw_fd();
    let allow = || shares_mounts(fd);
    read_frame_within(s, first_by, all_by, FRAME, Some(&allow))
}

fn read_frame_within(
    s: &mut UnixStream,
    first_by: Option<Instant>,
    all_by: Option<Instant>,
    frame: Duration,
    allow_import: Option<&dyn Fn() -> bool>,
) -> io::Result<Zeroed<Vec<u8>>> {
    let mut head = [0u8; shanjie_win_proto::HEADER_LEN];
    read_exact_by(s, &mut head[..1], first_by, false)?;
    let by = Instant::now() + frame;
    let (by, there) = all_by.map_or((by, true), |a| (a.min(by), false));
    read_exact_by(s, &mut head[1..4], Some(by), there)?;
    let prefix = [head[0], head[1], head[2], head[3]];
    let n = u32::from_le_bytes(prefix) as usize;
    let mut have = 4;
    if shanjie_win_proto::frame_len(prefix).is_none() {
        let Some(may_import) = allow_import else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        if !(shanjie_win_proto::MAX_LEN + 1..=shanjie_win_proto::MAX_IMPORT_FRAME_LEN).contains(&n) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        read_exact_by(s, &mut head[4..shanjie_win_proto::HEADER_LEN], Some(by), there)?;
        have = shanjie_win_proto::HEADER_LEN;
        let proto = u16::from_le_bytes([head[4], head[5]]);
        let ty = u16::from_le_bytes([head[6], head[7]]);
        if proto != shanjie_win_proto::PROTO || ty != shanjie_win_proto::T_IMPORT_USER_WORDS || !may_import() {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let mut f = Zeroed::new(vec![0u8; n]);
    f[..have].copy_from_slice(&head[..have]);
    read_exact_by(s, &mut f[have..], Some(by), there)?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn socket_path_rules() {
        assert_eq!(socket_path(Some(OsStr::new("/run/user/1000"))).unwrap(), PathBuf::from("/run/user/1000/bopomola/engine.sock"));
        assert_eq!(socket_path(None), Err(Fail::RuntimeDir));
        assert_eq!(socket_path(Some(OsStr::new("run/user/1000"))), Err(Fail::RuntimeDir));
        assert_eq!(socket_path(Some(OsStr::new(""))), Err(Fail::RuntimeDir));
        // "/bopomola/engine.sock" is 21 bytes: an 86-byte folder fits 107 exactly, 87 does not.
        let fits = format!("/{}", "a".repeat(85));
        assert_eq!(socket_path(Some(OsStr::new(&fits))).unwrap().as_os_str().len(), SUN_PATH_MAX);
        let long = format!("/{}", "a".repeat(86));
        assert_eq!(socket_path(Some(OsStr::new(&long))), Err(Fail::RuntimeDir));
    }

    #[test]
    fn cgroup_marks() {
        let sandboxed = |t: &str| cgroup_sandboxed(t, || true);
        assert!(sandboxed("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.example.App-12.scope\n"));
        assert!(sandboxed("0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.firefox.firefox-1.scope\n"));
        assert!(!sandboxed("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.kate-1.scope\n"));
        assert!(!sandboxed(""));
        // A scope below the marked one, and the older layout with one line per controller.
        assert!(sandboxed("0::/user.slice/user@1000.service/app.slice/snap.code.code-1.scope/inner\n"));
        assert!(sandboxed("12:pids:/user.slice\n1:name=systemd:/user.slice/snap.firefox.firefox.service\n"));
        // The letters inside a component.
        assert!(!sandboxed("0::/user.slice/user@1000.service/app.slice/mysnap.service\n"));
        assert!(!sandboxed("0::/user.slice/user@1000.service/app.slice/app-org.snap.viewer-1.scope\n"));
        assert!(!sandboxed("0::/user.slice/user@1000.service/app.slice/run-app-flatpak-tool.scope\n"));
        // Inherited from a snap that is not confined. A Flatpak scope is refused all the same.
        let shared = |t: &str| cgroup_sandboxed(t, || false);
        assert!(!shared("0::/user.slice/user@1000.service/app.slice/snap.code.code-1.scope\n"));
        assert!(shared("0::/user.slice/user@1000.service/app.slice/app-flatpak-org.example.App-12.scope\n"));
        assert!(shared("0::/user.slice/snap.code.code-1.scope/app-flatpak-org.example.App-12.scope\n"));
        // Asked for a Snap scope only.
        assert!(!cgroup_sandboxed("0::/user.slice/plain.scope\n", || unreachable!()));
    }

    #[test]
    fn who_a_snap_confines() {
        let (free, enforced) = (Some("snap.nvim.nvim (complain)\n"), Some("snap.firefox.firefox (enforce)\n"));
        for label in [free, enforced, None] {
            assert!(!confined_by(true, true, label) && !confined_by(true, false, label), "the engine's own mounts: {label:?}");
            assert!(confined_by(false, false, label), "another root: {label:?}");
        }
        assert!(!confined_by(false, true, free), "a classic snap with mounts of its own");
        assert!(confined_by(false, true, enforced), "a strict snap that reached the system's root");
        assert!(confined_by(false, true, None), "no label to be read");
    }

    #[test]
    fn apparmor_labels() {
        for free in ["unconfined", "unconfined\n", "snap.nvim.nvim (complain)", "snap.nvim.nvim (complain)\n", "vscode (unconfined)\0"] {
            assert!(apparmor_free(free), "{free:?}");
        }
        for not in ["", "\n", "snap.firefox.firefox (enforce)\n", "snap.a.a (kill)", "a//&b (mixed)", "unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023\0", "x (complain) (enforce)", "x (unconfined) (enforce)\n", "a (user)", "a (prompt)", "not unconfined"] {
            assert!(!apparmor_free(not), "{not:?}");
        }
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("bpm-sock-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    #[test]
    fn bind_refuses_unsafe_runtime_dirs_and_a_second_engine() {
        use std::os::unix::fs::PermissionsExt;
        // The engine's umask (detach_and_harden); the test process's own may let group bits onto the socket.
        // SAFETY: umask cannot fail.
        unsafe { libc::umask(0o077) };
        let d = tmp();
        if d.as_os_str().len() + 21 > SUN_PATH_MAX {
            crate::say!("SKIP bind test: the temp folder path is too long for a socket");
            return;
        }
        // 0755 runtime dir: refused.
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(bind(Some(d.as_os_str())).err(), Some(Fail::RuntimeDir));
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A bopomola folder with group bits: refused.
        std::fs::create_dir(d.join(DIR_NAME)).unwrap();
        std::fs::set_permissions(d.join(DIR_NAME), std::fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(bind(Some(d.as_os_str())).err(), Some(Fail::Unsafe));
        std::fs::set_permissions(d.join(DIR_NAME), std::fs::Permissions::from_mode(0o700)).unwrap();
        // A stale socket file is replaced; the second binder finds the lock held.
        std::fs::write(d.join(DIR_NAME).join(SOCK_NAME), b"stale").unwrap();
        let b = bind(Some(d.as_os_str())).expect("binds");
        assert!(b.still_ours());
        assert_eq!(std::fs::symlink_metadata(&b.path).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(bind(Some(d.as_os_str())).err(), Some(Fail::Busy));
        // Named socket (`ibus.sock`) coexists independently with `engine.sock`.
        let ib = bind_named(Some(d.as_os_str()), IBUS_SOCK_NAME, IBUS_BIND_LOCK_NAME).expect("binds ibus.sock");
        assert!(ib.still_ours());
        assert_eq!(bind_named(Some(d.as_os_str()), IBUS_SOCK_NAME, IBUS_BIND_LOCK_NAME).err(), Some(Fail::Busy));
        ib.unlink_if_ours();
        assert!(!ib.path.exists());
        drop(ib);
        // Under a permissive umask (0o022), bind fails Unsafe and unlinks the non-compliant socket rather than leaving it behind.
        // SAFETY: umask cannot fail; restored unconditionally right after.
        let prev_mask = unsafe { libc::umask(0o022) };
        let res = bind_named(Some(d.as_os_str()), IBUS_SOCK_NAME, IBUS_BIND_LOCK_NAME);
        // SAFETY: restoring previous umask.
        unsafe { libc::umask(prev_mask) };
        assert_eq!(res.err(), Some(Fail::Unsafe));
        assert!(!d.join(DIR_NAME).join(IBUS_SOCK_NAME).exists(), "non-compliant socket must be unlinked on bind failure");
        // Replaced behind its back: no longer ours.
        std::fs::remove_file(&b.path).unwrap();
        std::fs::write(&b.path, b"x").unwrap();
        assert!(!b.still_ours());
        drop(b);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A pause of this process in the middle of a frame: the deadline has gone by, and the rest of the frame is there.
    #[test]
    fn what_arrived_in_time_is_read_after_the_deadline() {
        let gone = Some(Instant::now() - Duration::from_secs(1));
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(b"abcd").unwrap();
        let mut buf = [0u8; 4];
        read_exact_by(&mut b, &mut buf, gone, true).unwrap();
        assert_eq!(&buf, b"abcd");
        // Not where the limit is a peer's that is not let in yet.
        a.write_all(b"abcd").unwrap();
        assert_eq!(read_exact_by(&mut b, &mut buf, gone, false).unwrap_err().kind(), io::ErrorKind::TimedOut);
        read_exact_by(&mut b, &mut buf, gone, true).unwrap();
        // Only part of it is there: a timeout, and no further wait. The bound is far more than a busy machine takes and less than another `FRAME`.
        a.write_all(b"ab").unwrap();
        let t0 = Instant::now();
        assert_eq!(read_exact_by(&mut b, &mut buf, gone, true).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(t0.elapsed() < FRAME / 2, "{:?}", t0.elapsed());
        // A client that is gone is no timeout.
        drop(a);
        assert_eq!(read_exact_by(&mut b, &mut buf, gone, true).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    /// The same for a whole frame: no time at all for the rest of it is what a pause longer than `FRAME` after the first byte comes to.
    #[test]
    fn a_frame_that_is_there_outlives_a_pause_of_this_process() {
        let mut f = vec![7u8; 41];
        f[..4].copy_from_slice(&41u32.to_le_bytes());
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&f).unwrap();
        a.write_all(&f).unwrap();
        assert_eq!(*read_frame_within(&mut b, None, None, Duration::ZERO, None).unwrap(), f);
        assert_eq!(*read_frame_within(&mut b, None, None, Duration::ZERO, None).unwrap(), f, "and the next one starts where it ended");
        a.write_all(&f[..40]).unwrap();
        assert_eq!(read_frame_within(&mut b, None, None, Duration::ZERO, None).err().unwrap().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn post_hello_import_frame_cap_and_header_gate() {
        use shanjie_win_proto::{
            encode_client, ClientMsg, HEADER_LEN, MAX_IMPORT_FRAME_LEN, MAX_LEN, PROTO, T_IMPORT_USER_WORDS, T_KEY,
        };
        let header_of = |len: usize, proto: u16, ty: u16| -> [u8; HEADER_LEN] {
            let mut h = [0u8; HEADER_LEN];
            h[..4].copy_from_slice(&(len as u32).to_le_bytes());
            h[4..6].copy_from_slice(&proto.to_le_bytes());
            h[6..8].copy_from_slice(&ty.to_le_bytes());
            h[8..16].copy_from_slice(&2u64.to_le_bytes());
            h
        };
        let yes = || true;
        let no = || false;

        // Pre-Hello (`read_frame`) strictly rejects > 64 KiB even for a valid ImportUserWords header.
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&header_of(MAX_LEN + 1, PROTO, T_IMPORT_USER_WORDS)).unwrap();
        assert_eq!(read_frame(&mut b, None, None).unwrap_err().kind(), io::ErrorKind::InvalidData);

        // Post-Hello rejects > 64 KiB when shares_mounts returns false, BEFORE reading body or allocating.
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&header_of(MAX_LEN + 1, PROTO, T_IMPORT_USER_WORDS)).unwrap();
        assert_eq!(
            read_frame_within(&mut b, None, None, FRAME, Some(&no)).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );

        // Post-Hello rejects > 64 KiB for non-import type or wrong proto even when shares_mounts is true.
        for (proto, ty) in [(PROTO, T_KEY), (PROTO - 1, T_IMPORT_USER_WORDS)] {
            let (mut a, mut b) = UnixStream::pair().unwrap();
            a.write_all(&header_of(MAX_LEN + 1, proto, ty)).unwrap();
            assert_eq!(
                read_frame_within(&mut b, None, None, FRAME, Some(&yes)).err().unwrap().kind(),
                io::ErrorKind::InvalidData
            );
        }

        // Post-Hello rejects > MAX_IMPORT_FRAME_LEN immediately after 4 bytes.
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&((MAX_IMPORT_FRAME_LEN + 1) as u32).to_le_bytes()).unwrap();
        assert_eq!(
            read_frame_within(&mut b, None, None, FRAME, Some(&yes)).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );

        // Post-Hello accepts a valid > 64 KiB ImportUserWords frame when shares_mounts is true.
        let payload = vec![b'a'; MAX_LEN + 128];
        let msg = ClientMsg::ImportUserWords {
            format: 1,
            col_order: 1,
            dry_run: true,
            data: Zeroed::new(payload),
        };
        let encoded = Zeroed::new(encode_client(7, &msg).unwrap());
        assert!(encoded.len() > MAX_LEN && encoded.len() <= MAX_IMPORT_FRAME_LEN);
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let bytes = encoded.to_vec();
        let writer = std::thread::spawn(move || a.write_all(&bytes).unwrap());
        let got = read_frame_after_hello(&mut b, None, None).unwrap();
        writer.join().unwrap();
        assert!(*got == *encoded);

        // Truncated > 64 KiB import frame fails cleanly (Zeroed wipes partial bytes on drop).
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&encoded[..1024]).unwrap();
        drop(a);
        assert!(read_frame_after_hello(&mut b, None, None).is_err());
    }

    /// A client that sends byte by byte is cut off at the deadline as before.
    #[test]
    fn a_slow_frame_is_not_read_beyond_its_deadline() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let slow = std::thread::spawn(move || {
            for _ in 0..200 {
                if a.write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let t0 = Instant::now();
        let mut buf = [0u8; 200];
        assert_eq!(read_exact_by(&mut b, &mut buf, Some(t0 + Duration::from_millis(100)), true).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(t0.elapsed() < Duration::from_millis(300), "{:?}", t0.elapsed());
        drop(b);
        slow.join().unwrap();
    }

    #[test]
    fn frames_are_bounded_and_timed() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        // A good frame in two parts.
        let f = shanjie_win_proto::encode_client(1, &shanjie_win_proto::ClientMsg::Release { ctx: 3 }).unwrap();
        a.write_all(&f[..5]).unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            a.write_all(&f[5..]).unwrap();
            a
        });
        let got = read_frame(&mut b, None, None).unwrap();
        assert_eq!(shanjie_win_proto::header(&got).unwrap().ty, shanjie_win_proto::T_RELEASE);
        let mut a = t.join().unwrap();
        // Length below 16 and above 64 KiB: refused before reading on.
        a.write_all(&15u32.to_le_bytes()).unwrap();
        assert_eq!(read_frame(&mut b, None, None).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&(64 * 1024 + 1u32).to_le_bytes()).unwrap();
        assert_eq!(read_frame(&mut b, None, None).unwrap_err().kind(), io::ErrorKind::InvalidData);
        // First byte, then silence: cut after FRAME.
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&[20]).unwrap();
        let t0 = Instant::now();
        assert_eq!(read_frame(&mut b, None, None).unwrap_err().kind(), io::ErrorKind::TimedOut);
        let took = t0.elapsed();
        assert!(took >= FRAME && took < FRAME + Duration::from_millis(500), "{took:?}");
        // Nothing at all within the first-byte deadline.
        let t0 = Instant::now();
        let (_a, mut b) = UnixStream::pair().unwrap();
        let by = Instant::now() + Duration::from_millis(200);
        assert_eq!(read_frame(&mut b, Some(by), Some(by)).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(t0.elapsed() < Duration::from_millis(600));
        // The peer closes: an error, not a hang.
        let (a, mut b) = UnixStream::pair().unwrap();
        drop(a);
        // UnexpectedEof on Linux; macOS already refuses the timeout on a closed peer (EINVAL).
        assert!(read_frame(&mut b, None, None).is_err());
    }

    #[test]
    fn peer_of_a_socket_pair_is_this_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        let p = peer(a.as_raw_fd()).expect("peer credentials");
        assert_eq!(p.uid, euid());
        #[cfg(target_os = "linux")]
        assert_eq!(p.pid, std::process::id() as i32);
    }

    /// The peer connected and ended, and its pid names a running process of this uid that would pass: only `SO_PEERPIDFD` can tell.
    /// From about Linux 6.16 it succeeds for an ended peer too, and `alive` tells: there this test does not notice a fallback to the pid.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_peer_that_has_ended_is_not_the_process_that_has_its_pid_now() {
        let (a, b) = UnixStream::pair().unwrap();
        let own = std::process::id() as i32;
        let mut fd: libc::c_int = -1;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: a valid socket descriptor and out pointers.
        let known = unsafe { libc::getsockopt(a.as_raw_fd(), libc::SOL_SOCKET, SO_PEERPIDFD, (&mut fd as *mut libc::c_int).cast(), &mut len) } == 0;
        drop((owned(fd), b));
        if !known {
            println!("SKIP: no SO_PEERPIDFD (kernel before 6.5)");
            return;
        }
        let path = std::env::temp_dir().join(format!("bpm-peer-ended-{own}.sock"));
        if path.as_os_str().len() > SUN_PATH_MAX {
            crate::say!("SKIP ended peer test: the temp folder path is too long for a socket");
            return;
        }
        let _ = std::fs::remove_file(&path);
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let (mut c, to) = (std::process::Command::new("/bin/true"), path.clone());
        // SAFETY: the closure only makes a socket and connects it; it stays open until the exec closes it.
        unsafe { std::os::unix::process::CommandExt::pre_exec(&mut c, move || UnixStream::connect(&to).map(std::mem::forget)) };
        assert!(c.status().unwrap().success());
        let (s, _) = l.accept().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(sandbox(s.as_raw_fd(), own), Sandbox::Unknown);
        assert!(!peer_has_mounts(s.as_raw_fd(), own) && !shares_mounts(s.as_raw_fd()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_peer_that_has_ended_is_unknown() {
        // §3 (d): the pid of a process that has exited and been reaped gives Unknown, never No.
        let (a, _b) = UnixStream::pair().unwrap();
        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = child.id() as i32;
        child.wait().unwrap();
        // The pair's own peer (this process) answers No and stays alive; nothing can be read of a dead pid.
        assert_eq!(sandbox(a.as_raw_fd(), pid), Sandbox::Unknown);
        assert_eq!(sandbox(-1, std::process::id() as i32), Sandbox::Unknown);
        assert_eq!(sandbox(a.as_raw_fd(), 0), Sandbox::Unknown);
        assert_eq!(sandbox(a.as_raw_fd(), std::process::id() as i32), Sandbox::No);
        assert!(admitted(a.as_raw_fd()) && !admitted(-1));
        assert!(shares_mounts(a.as_raw_fd()) && !shares_mounts(-1));
        let own = std::process::id() as i32;
        assert!(same_mounts(own) && !same_mounts(pid) && same_root(own) && !same_root(pid), "an ended process shares nothing");
        assert!(!snap_confines(own) && snap_confines(pid), "what cannot be read counts as confined");
    }
}
