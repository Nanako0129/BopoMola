//! Hardened Unix domain socket IPC helpers shared by `clear`, `status`, `diag` and `user_words` (`SEC-03`).
//!
//! Enforces:
//! - `$XDG_RUNTIME_DIR` absolute, directory, `0700`, owned by `euid`
//! - `bopomola/` opened `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC`, owned by `euid`, `mode & 0o077 == 0`
//! - Each socket (`ibus.sock`, `engine.sock`) checked via `fstatat(AT_SYMLINK_NOFOLLOW)` (`S_IFSOCK`,
//!   owned by `euid`, `mode & 0o077 == 0`), connected non-blocking within per-socket deadline, and peer
//!   verified via `SO_PEERCRED` (Linux) / `getpeereid` (macOS) without touching `/proc/<pid>/root`
//! - Strict fail-closed short-circuiting across both sockets: any safety, peer-uid, connect, protocol,
//!   bad-`seq`, or timeout error on either socket aborts immediately (`user_words` asks one socket at a time, `connect_socket`).
//! - What was received is zeroed when it goes away: it may be the words the user added.
//!
//! R2: nothing here prints, and no error carries a path, file name, pid, or OS errno.

use crate::write::{cstr, fstat, fstatat_nofollow, owned};
use shanjie_win_proto::wipe::Zeroed;
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, ServerMsg};
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const RUNTIME_DIR_NAME: &str = "bopomola";
pub(crate) const SOCKETS: [&str; 2] = ["ibus.sock", "engine.sock"];
/// Total deadline per socket (connect + handshake + optional command).
pub(crate) const SOCKET_DEADLINE: Duration = Duration::from_secs(2);

#[cfg(target_os = "linux")]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: libc::c_int = libc::MSG_DONTWAIT;

/// Failure while validating runtime dir/sockets or speaking the wire protocol. Fieldless (R2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum IpcError {
    /// Runtime directory, `bopomola/`, socket inode, connect, or peer uid failed safety checks.
    UnsafeRuntime,
    /// Wire encode/decode, `seq`, timeout, EOF, or unexpected server reply failed.
    Protocol,
}

/// Result of a verified `Hello` (`seq == 1`) handshake.
pub(crate) enum HelloReply {
    Welcome(ClientConfig),
    NotReady,
}

/// Verified endpoint identity for one live Unix socket (`(st_dev, st_ino)` + peer PID via `SO_PEERCRED` on Linux).
/// R2: intentionally omits `Debug` so inode/PID metadata cannot be printed via `{:?}`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SocketIdentity {
    pub dev: u64,
    pub ino: u64,
    pub peer_pid: Option<u32>,
}

pub(crate) fn last_errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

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
    // SAFETY: fresh descriptor owned from here on.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    #[cfg(not(target_os = "linux"))]
    {
        let one: libc::c_int = 1;
        // SAFETY: valid descriptor; fcntl/setsockopt with valid arguments.
        let ok = unsafe {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) == 0
                && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) == 0
                && libc::setsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_NOSIGPIPE,
                    (&one as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                ) == 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(fd)
}

fn poll_wait(fd: RawFd, events: libc::c_short, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let ms = left.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut p = libc::pollfd { fd, events, revents: 0 };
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

enum Connect {
    Connected(OwnedFd),
    Absent,
    Failed,
}

fn connect_nb(path: &Path, deadline: Instant) -> Connect {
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
        return Connect::Connected(fd);
    }
    match last_errno() {
        libc::ENOENT | libc::ECONNREFUSED => Connect::Absent,
        libc::EINPROGRESS => {
            if !poll_wait(fd.as_raw_fd(), libc::POLLOUT, deadline) {
                return Connect::Failed;
            }
            let mut err: libc::c_int = 0;
            let mut l = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: valid descriptor and out pointers.
            let rc = unsafe { libc::getsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&mut err as *mut libc::c_int).cast(), &mut l) };
            match (rc, err) {
                (0, 0) => Connect::Connected(fd),
                (0, libc::ENOENT | libc::ECONNREFUSED) => Connect::Absent,
                _ => Connect::Failed,
            }
        }
        _ => Connect::Failed,
    }
}

/// Peer `(uid, pid)` via `SO_PEERCRED` (Linux) or `getpeereid` (macOS). Never stats `/proc/<pid>/root`.
fn peer_cred(fd: RawFd) -> Option<(u32, Option<u32>)> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an all-zero ucred is valid.
        let mut c: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid descriptor and out pointers.
        let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
        if rc == 0 && len as usize == std::mem::size_of::<libc::ucred>() {
            let pid = u32::try_from(c.pid).ok().filter(|&p| p != 0);
            Some((c.uid, pid))
        } else {
            None
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
        // SAFETY: valid descriptor and out pointers.
        (unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0).then_some((uid, None))
    }
}

pub(crate) fn send_all_by(fd: RawFd, buf: &[u8], deadline: Instant) -> bool {
    let mut off = 0;
    while off < buf.len() {
        // SAFETY: valid descriptor and buffer slice.
        let n = unsafe { libc::send(fd, buf[off..].as_ptr().cast(), buf.len() - off, SEND_FLAGS) };
        if n > 0 {
            off += n as usize;
        } else if n < 0 && matches!(last_errno(), libc::EAGAIN | libc::EINTR) {
            if !poll_wait(fd, libc::POLLOUT, deadline) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

fn recv_exact_by(fd: RawFd, buf: &mut [u8], deadline: Instant) -> bool {
    let mut got = 0;
    while got < buf.len() {
        // SAFETY: valid descriptor and buffer slice.
        let n = unsafe { libc::recv(fd, buf[got..].as_mut_ptr().cast(), buf.len() - got, libc::MSG_DONTWAIT) };
        if n > 0 {
            got += n as usize;
        } else if n == 0 {
            return false;
        } else if matches!(last_errno(), libc::EAGAIN | libc::EINTR) {
            if !poll_wait(fd, libc::POLLIN, deadline) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

pub(crate) fn read_frame_by(fd: RawFd, deadline: Instant) -> Option<Zeroed<Vec<u8>>> {
    let mut head = [0u8; 4];
    if !recv_exact_by(fd, &mut head, deadline) {
        return None;
    }
    let n = proto::frame_len(head)?;
    let mut frame = Zeroed::new(vec![0u8; n]);
    frame[..4].copy_from_slice(&head);
    recv_exact_by(fd, &mut frame[4..], deadline).then_some(frame)
}

/// Performs `Hello` (`seq = 1`) and validates `seq == 1` on `Welcome` or `NotReady`.
pub(crate) fn hello(fd: RawFd, deadline: Instant) -> Result<HelloReply, IpcError> {
    let msg = ClientMsg::Hello {
        build_hash: proto::BUILD_HASH,
        pid: std::process::id(),
        tid: 0,
        app_id: Vec::new(),
    };
    match send_and_recv(fd, 1, &msg, deadline)? {
        ServerMsg::Welcome { config, .. } => Ok(HelloReply::Welcome(config)),
        ServerMsg::NotReady => Ok(HelloReply::NotReady),
        _ => Err(IpcError::Protocol),
    }
}

/// Encodes, sends `msg` with `seq`, reads the reply within `deadline`, and verifies the returned `seq`. Both the encoded request frame
/// (up to `MAX_IMPORT_FRAME_LEN` solely for `T_IMPORT_USER_WORDS`) and the raw reply frame are wrapped in `Zeroed` so sensitive text
/// is wiped on drop/error. A reply with words in it is the caller's to zero.
pub(crate) fn send_and_recv(fd: RawFd, seq: u64, msg: &ClientMsg, deadline: Instant) -> Result<ServerMsg, IpcError> {
    let encoded = Zeroed::new(proto::encode_client(seq, msg).ok_or(IpcError::Protocol)?);
    if !send_all_by(fd, &encoded, deadline) {
        return Err(IpcError::Protocol);
    }
    let frame = read_frame_by(fd, deadline).ok_or(IpcError::Protocol)?;
    match proto::decode_server(&frame) {
        Some((got_seq, reply)) if got_seq == seq => Ok(reply),
        other => {
            drop(other.map(|(_, reply)| Zeroed::new(reply)));
            Err(IpcError::Protocol)
        }
    }
}

enum RuntimeDir {
    Absent,
    Ready { dir_fd: OwnedFd, base_path: PathBuf },
}

fn open_runtime_dir(xdg_runtime_dir: Option<&OsStr>, uid: u32) -> Result<RuntimeDir, IpcError> {
    let Some(rt) = xdg_runtime_dir else {
        return Ok(RuntimeDir::Absent);
    };
    if rt.as_bytes().first() != Some(&b'/') {
        return Err(IpcError::UnsafeRuntime);
    }
    let crt = CString::new(rt.as_bytes()).map_err(|_| IpcError::UnsafeRuntime)?;
    // SAFETY: valid NUL-terminated path.
    let rt_fd = owned(unsafe { libc::open(crt.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) })
        .map_err(|_| IpcError::UnsafeRuntime)?;
    let rt_st = fstat(rt_fd.as_raw_fd()).map_err(|_| IpcError::UnsafeRuntime)?;
    if (rt_st.st_mode & libc::S_IFMT) != libc::S_IFDIR
        || rt_st.st_uid != uid
        || (rt_st.st_mode as u32 & 0o777) != 0o700
    {
        return Err(IpcError::UnsafeRuntime);
    }

    let cdir = cstr(RUNTIME_DIR_NAME);
    // SAFETY: `rt_fd` is an open directory descriptor; `cdir` is NUL-terminated.
    let dir_fd = match owned(unsafe {
        libc::openat(rt_fd.as_raw_fd(), cdir.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
    }) {
        Ok(fd) => fd,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(RuntimeDir::Absent),
        Err(_) => return Err(IpcError::UnsafeRuntime),
    };
    let dir_st = fstat(dir_fd.as_raw_fd()).map_err(|_| IpcError::UnsafeRuntime)?;
    if (dir_st.st_mode & libc::S_IFMT) != libc::S_IFDIR
        || dir_st.st_uid != uid
        || (dir_st.st_mode as u32 & 0o077) != 0
    {
        return Err(IpcError::UnsafeRuntime);
    }

    Ok(RuntimeDir::Ready { dir_fd, base_path: Path::new(rt).join(RUNTIME_DIR_NAME) })
}

/// A connection to a live engine that passed the checks of this file.
pub(crate) struct Live {
    pub fd: OwnedFd,
    pub ident: SocketIdentity,
    pub deadline: Instant,
}

/// Connects to one of `SOCKETS` in the checked folder; `None` when no engine listens there.
fn connect_in(dir_fd: &OwnedFd, base_path: &Path, idx: usize, uid: u32, socket_deadline: Duration) -> Result<Option<Live>, IpcError> {
    let st = match fstatat_nofollow(dir_fd, &cstr(SOCKETS[idx])) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        Err(_) => return Err(IpcError::UnsafeRuntime),
        Ok(st) => {
            if (st.st_mode & libc::S_IFMT) != libc::S_IFSOCK
                || st.st_uid != uid
                || (st.st_mode as u32 & 0o077) != 0
            {
                return Err(IpcError::UnsafeRuntime);
            }
            st
        }
    };
    let deadline = Instant::now() + socket_deadline;
    let fd = match connect_nb(&base_path.join(SOCKETS[idx]), deadline) {
        Connect::Connected(fd) => fd,
        Connect::Absent => return Ok(None),
        Connect::Failed => return Err(IpcError::UnsafeRuntime),
    };
    let Some((puid, peer_pid)) = peer_cred(fd.as_raw_fd()) else {
        return Err(IpcError::UnsafeRuntime);
    };
    if puid != uid {
        return Err(IpcError::UnsafeRuntime);
    }
    let ident = SocketIdentity { dev: st.st_dev as u64, ino: st.st_ino as u64, peer_pid };
    Ok(Some(Live { fd, ident, deadline }))
}

/// Connects to socket `idx` of `SOCKETS` alone; `None` when no engine listens there.
pub(crate) fn connect_socket(
    xdg_runtime_dir: Option<&OsStr>,
    uid: u32,
    socket_deadline: Duration,
    idx: usize,
) -> Result<Option<Live>, IpcError> {
    match open_runtime_dir(xdg_runtime_dir, uid)? {
        RuntimeDir::Absent => Ok(None),
        RuntimeDir::Ready { dir_fd, base_path } => connect_in(&dir_fd, &base_path, idx, uid, socket_deadline),
    }
}

/// Visits every live verified socket (`0 = ibus.sock`, `1 = engine.sock`), strictly short-circuiting
/// fail-closed on any runtime-dir, socket, connect, peer-uid, or callback error (`SEC-03`).
/// Returns `Ok(())` when `xdg_runtime_dir` is `None`, `bopomola/` is absent, or all present sockets succeeded.
pub(crate) fn for_each_socket<F>(
    xdg_runtime_dir: Option<&OsStr>,
    uid: u32,
    socket_deadline: Duration,
    mut visit: F,
) -> Result<(), IpcError>
where
    F: FnMut(usize, RawFd, SocketIdentity, Instant) -> Result<(), IpcError>,
{
    let RuntimeDir::Ready { dir_fd, base_path } = open_runtime_dir(xdg_runtime_dir, uid)? else {
        return Ok(());
    };
    for idx in 0..SOCKETS.len() {
        if let Some(live) = connect_in(&dir_fd, &base_path, idx, uid, socket_deadline)? {
            visit(idx, live.fd.as_raw_fd(), live.ident, live.deadline)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{hex, Rng};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    fn random_reply(rng: &mut Rng, seq: u64) -> Vec<u8> {
        let m = match rng.below(5) {
            0 => ServerMsg::Welcome { build_hash: rng.next(), config: ClientConfig::default() },
            1 => ServerMsg::NotReady,
            2 => ServerMsg::Cleared { ok: rng.below(2) == 0 },
            3 => ServerMsg::Refuse { reason: rng.next() as u32 },
            _ => ServerMsg::Diag { clear_gen: rng.next(), empty: false, text: vec![u16::from(b'a'); 1 + rng.below(600)] },
        };
        proto::encode_server(seq, &m).unwrap()
    }

    #[test]
    fn frames_cut_anywhere_come_back_whole() {
        const SEED: u64 = 0xF4A3;
        let mut rng = Rng(SEED);
        let frames: Vec<Vec<u8>> = (0..2_500).map(|i| random_reply(&mut rng, i)).collect();
        let (mut a, b) = UnixStream::pair().unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                let all = frames.concat();
                let mut rest = &all[..];
                while !rest.is_empty() {
                    let n = (1 + rng.below(90)).min(rest.len());
                    a.write_all(&rest[..n]).unwrap();
                    rest = &rest[n..];
                }
            });
            let by = Instant::now() + Duration::from_secs(20);
            for (i, f) in frames.iter().enumerate() {
                assert!(read_frame_by(b.as_raw_fd(), by).as_deref() == Some(f), "seed {SEED:#x} frame {i}");
            }
        });
    }

    #[test]
    fn damaged_frames_are_refused_without_waiting() {
        const SEED: u64 = 0xBADF;
        const WAIT: Duration = Duration::from_secs(20);
        let mut rng = Rng(SEED);
        let (mut bad_length, mut short, mut read) = (0, 0, 0);
        for round in 0..2_500 {
            let mut f = random_reply(&mut rng, 7);
            if rng.below(2) == 0 {
                f.truncate(rng.below(f.len()));
            } else {
                // Half of the flips hit the length.
                let i = if rng.below(2) == 0 { rng.below(4) } else { rng.below(f.len()) };
                f[i] ^= 1 << rng.below(8);
            }
            let at = || format!("seed {SEED:#x} round {round} frame {}", hex(&f));
            let (mut a, b) = UnixStream::pair().unwrap();
            a.write_all(&f).unwrap();
            a.shutdown(std::net::Shutdown::Write).unwrap();
            let by = Instant::now() + WAIT;
            let got = read_frame_by(b.as_raw_fd(), by);
            assert!(Instant::now() < by, "waited: {}", at());
            let announced = f.first_chunk::<4>().and_then(|h| proto::frame_len(*h));
            let want = announced.and_then(|n| f.get(..n));
            assert!(got.as_deref().map(Vec::as_slice) == want, "{}", at());
            match (f.len() >= 4, announced, want) {
                (true, None, _) => bad_length += 1,
                (_, _, None) => short += 1,
                _ => read += 1,
            }
        }
        assert!(bad_length > 100 && short > 500 && read > 300, "{bad_length} {short} {read}");
    }

    #[test]
    fn a_damaged_answer_is_an_error_or_a_message_of_the_same_number() {
        const SEED: u64 = 0xA25;
        let mut rng = Rng(SEED);
        let (mut ok, mut refused) = (0, 0);
        for round in 0..500 {
            let mut f = random_reply(&mut rng, 7);
            // From the version field on; a damaged length is the test above.
            let i = if rng.below(2) == 0 { 4 + rng.below(12) } else { 4 + rng.below(f.len() - 4) };
            f[i] ^= 1 << rng.below(8);
            let (mut a, b) = UnixStream::pair().unwrap();
            a.write_all(&f).unwrap();
            let got = send_and_recv(b.as_raw_fd(), 7, &ClientMsg::GetDiag, Instant::now() + Duration::from_secs(1));
            match got {
                Ok(_) => {
                    ok += 1;
                    assert_eq!(proto::header(&f).map(|h| h.seq), Some(7), "seed {SEED:#x} round {round} frame {}", hex(&f));
                }
                Err(e) => {
                    refused += 1;
                    assert_eq!(e, IpcError::Protocol);
                }
            }
            let mut sent = [0u8; 16];
            a.read_exact(&mut sent).unwrap();
            assert_eq!(proto::header(&sent).map(|h| (h.ty, h.seq)), Some((proto::T_GET_DIAG, 7)));
        }
        assert!(ok > 50 && refused > 150, "{ok} {refused}");
    }

    #[test]
    fn silence_ends_at_the_deadline() {
        let (_a, b) = UnixStream::pair().unwrap();
        let t0 = Instant::now();
        assert!(read_frame_by(b.as_raw_fd(), t0 + Duration::from_millis(100)).is_none());
        let took = t0.elapsed();
        // poll counts whole milliseconds, so it may end just before the deadline.
        assert!(took >= Duration::from_millis(99) && took < Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn large_import_request_is_sent_and_wiped() {
        use crate::freed::{self, Watch};
        use shanjie_win_proto::user_words::ImportUserWordsResult;
        let mark = "閱心";
        // > 64 KiB payload to prove send_and_recv handles MAX_IMPORT_FRAME_LEN and wipes the encoded frame.
        let line = format!("ㄩㄝˋ ㄒㄧㄣ\t{mark}\n");
        let payload = Zeroed::new(line.repeat(4_000).into_bytes());
        assert!(payload.len() > proto::MAX_LEN && payload.len() < proto::user_words::IMPORT_MAX_BYTES);
        let msg = Zeroed::new(ClientMsg::ImportUserWords { format: 1, col_order: 1, dry_run: true, data: payload });

        let (mut server, client) = UnixStream::pair().unwrap();
        let want_res = ImportUserWordsResult { code: 0, valid_new: 1, duplicate: 3999, invalid: 0, over_cap: 0, applied: false, errors: vec![] };
        let reply_bytes = proto::encode_server(2, &ServerMsg::ImportUserWordsResult(want_res.clone())).unwrap();
        let t = std::thread::spawn(move || {
            let mut head = [0u8; proto::HEADER_LEN];
            server.read_exact(&mut head).unwrap();
            let n = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
            assert!(n > proto::MAX_LEN && n <= proto::MAX_IMPORT_FRAME_LEN);
            let mut rest = Zeroed::new(vec![0u8; n - proto::HEADER_LEN]);
            server.read_exact(&mut rest).unwrap();
            server.write_all(&reply_bytes).unwrap();
        });
        let _w = Watch::new(&[mark]);
        let got = send_and_recv(client.as_raw_fd(), 2, &msg, Instant::now() + Duration::from_secs(5)).unwrap();
        t.join().unwrap();
        assert!(got == ServerMsg::ImportUserWordsResult(want_res));
        // Also verify wipe on send/recv error (closed peer).
        let (closed_peer, client2) = UnixStream::pair().unwrap();
        drop(closed_peer);
        let ask = Zeroed::new(ClientMsg::InspectReading { query: mark.as_bytes().to_vec(), left_ctx: Vec::new() });
        assert_eq!(send_and_recv(client2.as_raw_fd(), 2, &ask, Instant::now() + Duration::from_secs(1)).err(), Some(IpcError::Protocol));
        drop((msg, ask));
        assert_eq!(freed::seen(), 0);
    }
}
