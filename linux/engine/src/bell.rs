//! The doorbell of a `--socket` connection (LINUX-WAKE-1, docs/spec/linux.md §7.2-§7.3): one end of a socketpair rides on the
//! `Welcome` as `SCM_RIGHTS`; when a background job of that connection finished, the engine puts one zero byte in the other end, so
//! the client polls at once instead of at its next timer tick. The bytes of the protocol do not change: a client that reads without
//! asking for ancillary data never sees the descriptor (the kernel closes it) and keeps its timer.
//! The engine never reads the bell and nothing but the zero goes into it.

use std::io::{self, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, MutexGuard};

#[cfg(target_os = "linux")]
const NO_SIGPIPE: libc::c_int = libc::MSG_NOSIGNAL;
/// macOS (development builds) has no such flag; Rust's runtime ignores SIGPIPE in the engine.
#[cfg(not(target_os = "linux"))]
const NO_SIGPIPE: libc::c_int = 0;

/// The bells of the open connections, by connection id.
pub struct Bells(Mutex<Vec<(u64, UnixStream)>>);

/// The process's bells (`serve` hangs them, the finished-job sink rings them).
pub static BELLS: Bells = Bells::new();

/// Takes the bell of its connection down when dropped.
pub struct Hung<'a> {
    bells: &'a Bells,
    conn: u64,
}

impl Drop for Hung<'_> {
    fn drop(&mut self) {
        self.bells.lock().retain(|(c, _)| *c != self.conn);
    }
}

impl Bells {
    pub const fn new() -> Self {
        Bells(Mutex::new(Vec::new()))
    }

    // Never a panic here: a job thread that panics ends the engine.
    fn lock(&self) -> MutexGuard<'_, Vec<(u64, UnixStream)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn hang(&self, conn: u64, end: UnixStream) -> Hung<'_> {
        // Beside the flag of each `send`, which macOS does not honour. Only this end has the flag, and only this process has this end.
        let _ = end.set_nonblocking(true);
        self.lock().push((conn, end));
        Hung { bells: self, conn }
    }

    /// Rings the bell of `conn`, if it has one. Never blocks and reports nothing: a full bell has rings the client has not read
    /// yet, and a closed one goes with its connection.
    pub fn ring(&self, conn: u64) {
        if let Some((_, end)) = self.lock().iter().find(|(c, _)| *c == conn) {
            // SAFETY: a live descriptor and one readable byte.
            let _ = unsafe { libc::send(end.as_raw_fd(), [0u8].as_ptr().cast(), 1, libc::MSG_DONTWAIT | NO_SIGPIPE) };
        }
    }
}

impl Default for Bells {
    fn default() -> Self {
        Self::new()
    }
}

/// One `sendmsg` of `buf` with `fd` attached; how many bytes went out (the descriptor goes with the first).
fn send_with_fd(s: RawFd, buf: &[u8], fd: RawFd) -> io::Result<usize> {
    // u64: aligned for `cmsghdr`; 8 of them hold CMSG_SPACE of one descriptor on every platform.
    let mut control = [0u64; 8];
    let mut iov = libc::iovec { iov_base: buf.as_ptr().cast_mut().cast(), iov_len: buf.len() };
    // SAFETY: an all-zero msghdr is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    let size = std::mem::size_of::<RawFd>() as libc::c_uint;
    // SAFETY: `control` is larger than CMSG_SPACE(4), so the first header and its data lie inside it; `buf` is only read.
    let n = unsafe {
        msg.msg_controllen = libc::CMSG_SPACE(size) as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(size) as _;
        libc::CMSG_DATA(c).cast::<RawFd>().write_unaligned(fd);
        libc::sendmsg(s, &msg, NO_SIGPIPE)
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// `frame` on `s` with `fd` attached; false when it went without (nothing had been sent, so the whole frame went plainly).
fn send_attached(s: &mut UnixStream, frame: &[u8], fd: RawFd) -> io::Result<bool> {
    loop {
        match send_with_fd(s.as_raw_fd(), frame, fd) {
            Ok(n) => return s.write_all(&frame[n..]).map(|()| true),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // Too many descriptors in flight for this user, no memory, or a dead peer: typing must not depend on the bell, and a dead
            // peer fails the plain write too.
            Err(_) => return s.write_all(frame).map(|()| false),
        }
    }
}

/// Development builds only: with this file in `XDG_RUNTIME_DIR` no connection gets a bell, so a test can time the addon's poll timer alone.
#[cfg(feature = "dev")]
fn bells_off() -> bool {
    std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| std::path::Path::new(&d).join("bopomola-test-no-bell").exists())
}

/// Sends `frame` whole, with a new bell attached when one can be made: `Some(the engine's end)`, or `None` when it went without.
pub fn send_with_bell(s: &mut UnixStream, frame: &[u8]) -> io::Result<Option<UnixStream>> {
    #[cfg(feature = "dev")]
    if bells_off() {
        return s.write_all(frame).map(|()| None);
    }
    let Ok((ours, theirs)) = UnixStream::pair() else {
        return s.write_all(frame).map(|()| None);
    };
    let _ = ours.shutdown(Shutdown::Read);
    Ok(send_attached(s, frame, theirs.as_raw_fd())?.then_some(ours))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::{Duration, Instant};

    fn has_byte(s: &mut UnixStream) -> bool {
        s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut b = [9u8; 1];
        match s.read(&mut b) {
            Ok(1) => {
                assert_eq!(b, [0], "only zeros go into a bell");
                true
            }
            _ => false,
        }
    }

    #[test]
    fn only_the_bell_of_that_connection_rings() {
        let bells = Bells::new();
        let ((a, mut a2), (b, mut b2)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let (_a, _b) = (bells.hang(1, a), bells.hang(2, b));
        bells.ring(2);
        bells.ring(3);
        assert!(has_byte(&mut b2));
        assert!(!has_byte(&mut a2));
    }

    #[test]
    fn a_full_or_closed_bell_never_blocks() {
        let bells = Bells::new();
        let ((a, a2), (b, b2)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let (_a, _b) = (bells.hang(1, a), bells.hang(2, b));
        drop(b2);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|t| {
            t.spawn(|| {
                for _ in 0..20_000 {
                    bells.ring(1);
                }
                bells.ring(2);
                tx.send(()).unwrap();
            });
            let ended = rx.recv_timeout(Duration::from_secs(10)).is_ok();
            // Lets a ring that did block return, so the scope ends and the failure shows.
            drop(a2);
            assert!(ended, "ringing a full bell blocked");
        });
    }

    #[test]
    fn a_bell_comes_down_with_its_connection_also_on_a_panic() {
        let bells = Bells::new();
        let (a, mut a2) = UnixStream::pair().unwrap();
        drop(bells.hang(1, a));
        assert!(bells.lock().is_empty());
        assert_eq!(a2.read(&mut [0u8; 1]).unwrap(), 0, "the client's end reads the end");
        let (b, _b2) = UnixStream::pair().unwrap();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _hung = bells.hang(2, b);
            panic!("the connection's thread");
        }));
        assert!(r.is_err() && bells.lock().is_empty());
    }

    /// What `peer` gets of what `send` writes to its other end, to the end.
    fn received(send: impl FnOnce(&mut UnixStream)) -> Vec<u8> {
        let (mut s, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        send(&mut s);
        drop(s);
        let mut got = Vec::new();
        peer.read_to_end(&mut got).unwrap();
        got
    }

    #[test]
    fn the_frame_arrives_unchanged_with_a_bell_and_without() {
        let frame: Vec<u8> = (0..=255).collect();
        assert_eq!(received(|s| assert!(send_with_bell(s, &frame).unwrap().is_some())), frame);
        // A descriptor that cannot be attached: the same bytes, no bell.
        assert_eq!(received(|s| assert!(!send_attached(s, &frame, -1).unwrap())), frame);
    }

    #[test]
    fn a_reader_that_asks_for_nothing_gets_the_frame_and_the_bell_just_fails() {
        let bells = Bells::new();
        let (mut s, mut peer) = UnixStream::pair().unwrap();
        let _hung = bells.hang(1, send_with_bell(&mut s, b"welcome").unwrap().unwrap());
        let mut got = [0u8; 7];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"welcome");
        let t = Instant::now();
        bells.ring(1);
        bells.ring(1);
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
