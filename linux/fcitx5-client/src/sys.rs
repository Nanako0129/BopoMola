//! The system calls of the addon's client (LINUX-C5 §2.2 items 1, 3, 4). Everything here runs inside the fcitx5 process, so:
//! sockets are non-blocking and every wait is a `poll(2)` with a deadline; writes are `send(MSG_NOSIGNAL)` (a staticlib does
//! not get Rust's SIGPIPE-ignore, and the signal would end fcitx5); no signal disposition, mask or handler is touched; only
//! the one child this client started is ever waited for. macOS (development builds and tests only) has no `MSG_NOSIGNAL`,
//! `SOCK_NONBLOCK` or `SO_PEERCRED`: `SO_NOSIGPIPE`, `fcntl` and `getpeereid` stand in.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub fn last_errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn euid() -> u32 {
    // SAFETY: geteuid cannot fail.
    unsafe { libc::geteuid() }
}

/// A new `AF_UNIX` stream socket, non-blocking and close-on-exec, that never raises SIGPIPE.
fn socket_nb() -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    // SAFETY: plain socket(2).
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
    #[cfg(not(target_os = "linux"))]
    // SAFETY: plain socket(2).
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor owned from here on.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    #[cfg(not(target_os = "linux"))]
    {
        let one: libc::c_int = 1;
        // SAFETY: valid descriptor; fcntl/setsockopt with valid arguments.
        let ok = unsafe {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) == 0
                && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) == 0
                && libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE, (&one as *const libc::c_int).cast(), std::mem::size_of::<libc::c_int>() as libc::socklen_t) == 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(fd)
}

#[cfg(target_os = "linux")]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: libc::c_int = libc::MSG_DONTWAIT;

/// Which file a path names: device, inode and the inode's change time (an inode number is given out again once its file is gone).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SockId(u64, u64, i64, i64);

/// The file at `path` itself (not followed); `None` when there is none.
pub fn sock_id(path: &Path) -> Option<SockId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| SockId(m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

/// Removes the socket file at `path` when it is still the file `id` names: a socket of this uid, in a folder of this uid that is no symbolic
/// link and closed to everyone else. Any doubt leaves it alone. Between the last look and the removal another file could take the name; an
/// engine whose socket is removed that way ends within its own check and is started again, so nothing is lost for good.
pub fn remove_socket(path: &Path, id: SockId) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return false };
    let (Ok(dir), Ok(name)) = (CString::new(dir.as_os_str().as_bytes()), CString::new(name.as_bytes())) else { return false };
    // SAFETY: a NUL-terminated path; the descriptor is owned right below.
    let fd = unsafe { libc::open(dir.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    // SAFETY: a fresh descriptor owned from here on.
    let dir = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: an all-zero stat is a valid out value.
    let (mut d, mut s): (libc::stat, libc::stat) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: open descriptor, NUL-terminated name, valid out pointers.
    let read = unsafe {
        libc::fstat(dir.as_raw_fd(), &mut d) == 0 && libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut s, libc::AT_SYMLINK_NOFOLLOW) == 0
    };
    #[allow(clippy::unnecessary_cast)] // the field types differ between Linux and macOS
    let now = SockId(s.st_dev as u64, s.st_ino as u64, s.st_ctime as i64, s.st_ctime_nsec as i64);
    let ours = read
        && d.st_uid == euid()
        && d.st_mode & 0o077 == 0
        && s.st_mode & libc::S_IFMT == libc::S_IFSOCK
        && s.st_uid == euid()
        && now == id;
    // SAFETY: open descriptor, NUL-terminated name.
    ours && unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } == 0
}

/// How a connect ended.
pub enum Connect {
    Ok(OwnedFd),
    /// `ENOENT` or `ECONNREFUSED`: no engine; the caller may start one.
    Absent,
    /// Anything else (`EAGAIN`: the backlog is full; a path too long; the deadline passed): pass this key through.
    Failed,
}

/// Connects to `path` without blocking past `deadline_ms` (of `now_ms`).
pub fn connect(path: &Path, now_ms: impl Fn() -> u64, deadline_ms: u64) -> Connect {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes[0] != b'/' || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Connect::Failed;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (d, s) in addr.sun_path.iter_mut().zip(bytes) {
        *d = *s as libc::c_char;
    }
    let Ok(fd) = socket_nb() else { return Connect::Failed };
    let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    // SAFETY: valid descriptor and address of `len` bytes.
    if unsafe { libc::connect(fd.as_raw_fd(), (&addr as *const libc::sockaddr_un).cast(), len) } == 0 {
        return Connect::Ok(fd);
    }
    match last_errno() {
        libc::ENOENT | libc::ECONNREFUSED => Connect::Absent,
        libc::EINPROGRESS => {
            if !wait(fd.as_raw_fd(), libc::POLLOUT, deadline_ms.saturating_sub(now_ms())) {
                return Connect::Failed;
            }
            let mut err: libc::c_int = 0;
            let mut l = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: valid descriptor and out pointers.
            let rc = unsafe { libc::getsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&mut err as *mut libc::c_int).cast(), &mut l) };
            match (rc, err) {
                (0, 0) => Connect::Ok(fd),
                (0, libc::ENOENT | libc::ECONNREFUSED) => Connect::Absent,
                _ => Connect::Failed,
            }
        }
        _ => Connect::Failed,
    }
}

/// Waits up to `ms` for `events` on `fd`; false on a timeout or an error. EINTR does not extend the wait past `ms` by more
/// than one round.
pub fn wait(fd: RawFd, events: libc::c_short, ms: u64) -> bool {
    let mut p = libc::pollfd { fd, events, revents: 0 };
    let ms = ms.min(i32::MAX as u64) as libc::c_int;
    loop {
        // SAFETY: one valid pollfd.
        let rc = unsafe { libc::poll(&mut p, 1, ms) };
        if rc > 0 {
            return p.revents & (events | libc::POLLHUP | libc::POLLERR) != 0;
        }
        if rc == 0 || last_errno() != libc::EINTR {
            return false;
        }
    }
}

/// The uid of the process on the other end (`SO_PEERCRED`; `getpeereid` on macOS).
pub fn peer_uid(fd: RawFd) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an all-zero ucred is valid.
        let mut c: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid descriptor and out pointers.
        let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
        (rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()).then_some(c.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
        // SAFETY: valid descriptor and out pointers.
        (unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0).then_some(uid)
    }
}

/// One `send`: bytes written, `Ok(0)` when the socket would block, `Err` when it is broken (EPIPE and the like, never a signal).
pub fn send_some(fd: RawFd, buf: &[u8]) -> io::Result<usize> {
    // SAFETY: valid descriptor and buffer.
    let n = unsafe { libc::send(fd, buf.as_ptr().cast(), buf.len(), SEND_FLAGS) };
    if n >= 0 {
        return Ok(n as usize);
    }
    match last_errno() {
        libc::EAGAIN | libc::EINTR => Ok(0),
        _ => Err(io::Error::last_os_error()),
    }
}

/// One `recv` (`peek`: leave the bytes in place): `Ok(Some(n))`, `Ok(None)` when nothing is there yet, `Err(UnexpectedEof)`
/// when the peer closed.
pub fn recv_some(fd: RawFd, buf: &mut [u8], peek: bool) -> io::Result<Option<usize>> {
    let flags = libc::MSG_DONTWAIT | if peek { libc::MSG_PEEK } else { 0 };
    // SAFETY: valid descriptor and buffer.
    let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), flags) };
    if n > 0 {
        return Ok(Some(n as usize));
    }
    if n == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    match last_errno() {
        libc::EAGAIN | libc::EINTR => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}

/// `recv_some` that also takes the descriptors sent along with those bytes, each close-on-exec, into `fds`.
pub fn recv_with_fds(fd: RawFd, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<Option<usize>> {
    // u64: aligned for `cmsghdr`. Room for 253 descriptors, the most one Linux message carries: with less, the kernel could install
    // one this function does not look for.
    let mut control = [0u64; 132];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    // SAFETY: an all-zero msghdr is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&control) as _;
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::MSG_DONTWAIT;
    // SAFETY: a valid descriptor; every buffer of `msg` outlives the call.
    let n = unsafe { libc::recvmsg(fd, &mut msg, flags) };
    if n < 0 {
        return match last_errno() {
            libc::EAGAIN | libc::EINTR => Ok(None),
            _ => Err(io::Error::last_os_error()),
        };
    }
    // SAFETY: the kernel filled `control` up to msg_controllen; the CMSG macros stay inside it, and `cmsg_len` bounds the data. Each
    // descriptor is new to this process and owned from here on.
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let bytes = ((*c).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                let data = libc::CMSG_DATA(c).cast::<RawFd>();
                for i in 0..bytes / std::mem::size_of::<RawFd>() {
                    let got = data.add(i).read_unaligned();
                    #[cfg(not(target_os = "linux"))]
                    libc::fcntl(got, libc::F_SETFD, libc::FD_CLOEXEC);
                    fds.push(OwnedFd::from_raw_fd(got));
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    if n == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(n as usize))
}

/// Whether `fd` is a socket.
pub fn is_socket(fd: &OwnedFd) -> bool {
    // SAFETY: an all-zero stat is a valid out buffer; a valid descriptor.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fd.as_raw_fd(), &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFSOCK
    }
}

/// Bytes waiting to be read (`FIONREAD`).
pub fn available(fd: RawFd) -> io::Result<usize> {
    let mut n: libc::c_int = 0;
    // SAFETY: valid descriptor, FIONREAD writes one int.
    if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) } == 0 {
        Ok(n.max(0) as usize)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The variables a started engine gets (LINUX-C5 §2.2 item 4); a development build also passes `BOPOMOLA_DATA` (a checkout's
/// models). Everything else, `PATH` and `LD_*` among them, is left behind.
pub fn engine_env_allowed(name: &[u8], dev: bool) -> bool {
    matches!(name, b"HOME" | b"XDG_RUNTIME_DIR" | b"XDG_DATA_HOME" | b"XDG_CONFIG_HOME" | b"LANG")
        || (name.starts_with(b"LC_") && name.len() > 3)
        || (dev && name == b"BOPOMOLA_DATA")
}

/// The packaging check on the engine file: a regular file without group or other write bits, owned by root (a development build
/// also accepts the effective uid).
pub fn engine_file_ok(exe: &Path, dev: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(md) = std::fs::metadata(exe) else { return false };
    (md.uid() == 0 || (dev && md.uid() == euid())) && md.is_file() && md.mode() & 0o022 == 0
}

#[cfg(target_os = "linux")]
extern "C" {
    /// glibc 2.34 and later (every supported distribution: Ubuntu 22.04 has 2.35).
    fn posix_spawn_file_actions_addclosefrom_np(actions: *mut libc::posix_spawn_file_actions_t, from: libc::c_int) -> libc::c_int;
}

/// Starts `exe --socket` with `posix_spawn`: an empty signal mask, every signal back to its default, stdin and stdout on
/// `/dev/null`, stderr inherited, descriptors from 3 up closed (Linux), and only the allowed environment `env`. Returns the
/// child's pid; never waits for it.
pub fn spawn(exe: &Path, env: &[(OsString, OsString)]) -> Option<libc::pid_t> {
    let path = CString::new(exe.as_os_str().as_bytes()).ok()?;
    let arg = CString::new("--socket").ok()?;
    let argv = [path.as_ptr() as *mut libc::c_char, arg.as_ptr() as *mut libc::c_char, std::ptr::null_mut()];
    let env_c: Vec<CString> = env
        .iter()
        .filter_map(|(k, v)| {
            let mut b = k.as_bytes().to_vec();
            b.push(b'=');
            b.extend_from_slice(v.as_bytes());
            CString::new(b).ok()
        })
        .collect();
    let mut envp: Vec<*mut libc::c_char> = env_c.iter().map(|c| c.as_ptr() as *mut libc::c_char).collect();
    envp.push(std::ptr::null_mut());
    let devnull = CString::new("/dev/null").ok()?;
    // SAFETY: the attribute and file-action objects are initialised before use and destroyed on every path; every pointer
    // handed to posix_spawn outlives the call.
    unsafe {
        let mut attr: libc::posix_spawnattr_t = std::mem::zeroed();
        let mut fa: libc::posix_spawn_file_actions_t = std::mem::zeroed();
        if libc::posix_spawnattr_init(&mut attr) != 0 {
            return None;
        }
        if libc::posix_spawn_file_actions_init(&mut fa) != 0 {
            libc::posix_spawnattr_destroy(&mut attr);
            return None;
        }
        let mut empty: libc::sigset_t = std::mem::zeroed();
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut empty);
        libc::sigfillset(&mut all);
        let flags = (libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short;
        let mut ok = libc::posix_spawnattr_setflags(&mut attr, flags) == 0
            && libc::posix_spawnattr_setsigmask(&mut attr, &empty) == 0
            && libc::posix_spawnattr_setsigdefault(&mut attr, &all) == 0
            && libc::posix_spawn_file_actions_addopen(&mut fa, 0, devnull.as_ptr(), libc::O_RDONLY, 0) == 0
            && libc::posix_spawn_file_actions_addopen(&mut fa, 1, devnull.as_ptr(), libc::O_WRONLY, 0) == 0;
        #[cfg(target_os = "linux")]
        {
            ok = ok && posix_spawn_file_actions_addclosefrom_np(&mut fa, 3) == 0;
        }
        let mut pid: libc::pid_t = 0;
        if ok {
            ok = libc::posix_spawn(&mut pid, path.as_ptr(), &fa, &attr, argv.as_ptr(), envp.as_ptr()) == 0;
        }
        libc::posix_spawn_file_actions_destroy(&mut fa);
        libc::posix_spawnattr_destroy(&mut attr);
        ok.then_some(pid)
    }
}

/// `waitpid(pid, WNOHANG)` on the one child this client started: true once it has been reaped or is not ours to wait for
/// (`ECHILD`: someone else reaped it); false while it still runs.
pub fn reaped(pid: libc::pid_t) -> bool {
    let mut st: libc::c_int = 0;
    // SAFETY: waitpid on a specific pid with WNOHANG, never -1.
    let rc = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
    rc == pid || (rc < 0 && last_errno() != libc::EINTR)
}

/// The engine's environment from this process's: the allowed names only.
pub fn engine_env(dev: bool) -> Vec<(OsString, OsString)> {
    std::env::vars_os().filter(|(k, _)| engine_env_allowed(k.as_bytes(), dev)).collect()
}

/// `$XDG_RUNTIME_DIR/bopomola/engine.sock` when `XDG_RUNTIME_DIR` is absolute (the engine checks the rest).
pub fn socket_path(xdg_runtime_dir: Option<&OsStr>) -> Option<std::path::PathBuf> {
    let d = xdg_runtime_dir.filter(|v| v.as_bytes().first() == Some(&b'/'))?;
    Some(Path::new(d).join("bopomola").join("engine.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// Under `/tmp`: a socket path has 104 bytes on macOS.
    fn scratch(tag: &str) -> PathBuf {
        let d = PathBuf::from("/tmp").join(format!("bpm-sys-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        d
    }

    #[test]
    fn connecting_to_what_is_no_engine_socket_fails_at_once() {
        let d = scratch("connect");
        let t0 = Instant::now();
        let to = |p: &Path| connect(p, || t0.elapsed().as_millis() as u64, 1_000);
        let long = d.join("a".repeat(200));
        for p in [Path::new(""), Path::new("engine.sock"), Path::new(OsStr::from_bytes(b"/tmp/a\0b")), &long] {
            assert!(matches!(to(p), Connect::Failed));
        }
        assert!(matches!(to(&d.join("none")), Connect::Absent));
        std::fs::write(d.join("plain"), b"").unwrap();
        let plain = to(&d.join("plain"));
        if cfg!(target_os = "linux") {
            assert!(matches!(plain, Connect::Absent));
        } else {
            assert!(!matches!(plain, Connect::Ok(_)));
        }
        // The deadline has passed: whatever the answer, nothing waits.
        let _l = std::os::unix::net::UnixListener::bind(d.join("live")).unwrap();
        let _ = connect(&d.join("live"), || 10, 5);
        assert!(t0.elapsed() < Duration::from_secs(5));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_engine_file_must_be_safe_to_start() {
        if euid() == 0 {
            // Every file made here would be root's.
            return;
        }
        let d = scratch("engine");
        let f = d.join("engine");
        std::fs::write(&f, b"").unwrap();
        for (mode, ok) in [(0o775, false), (0o757, false), (0o755, true)] {
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(engine_file_ok(&f, true), ok, "{mode:o}");
            assert!(!engine_file_ok(&f, false), "{mode:o}: not root's");
        }
        std::os::unix::fs::symlink(&f, d.join("link")).unwrap();
        assert!(engine_file_ok(&d.join("link"), true));
        assert!(!engine_file_ok(&d.join("none"), true) && !engine_file_ok(&d, true));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
