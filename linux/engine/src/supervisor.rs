//! `bopomola-engine --ibus` (LINUX-C2S §2.4; docs/spec/linux.md §2.1): the supervisor ibus-daemon starts from the component's
//! `<exec>`. It loads no model and never joins the bus; it runs the worker `bopomola-engine --ibus-worker` and restarts it after
//! an abnormal exit ([`crate::restart`]). It signals only its own child, through a pidfd.

use crate::restart::{passes_env, resolve_ibus_address, Restarts};
use std::ffi::OsString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// No IBus address: the worker without `IBUS_ADDRESS`, the supervisor without it and without `/usr/bin/ibus address`.
pub const EXIT_NO_ADDRESS: i32 = 3;
/// The engine file failed the packaging check, or the supervisor could not set itself up.
pub const EXIT_SETUP: i32 = 6;
/// The 5th abnormal worker exit within 60 s: no more restarts.
pub const EXIT_GAVE_UP: i32 = 7;
/// After forwarding TERM or HUP, how long the worker gets before KILL.
pub const TERM_GRACE: Duration = Duration::from_secs(3);

/// No core dump and no ptrace-style reads of this process (`PR_SET_DUMPABLE` 0, `RLIMIT_CORE` 0): a dump would carry the
/// composition, commits and the learning data in memory (R2). Both the supervisor and the worker call it first thing in `main`
/// (dumpable is reset by `execve`).
pub fn harden() {
    let zero = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: plain prctl/setrlimit calls with valid arguments.
    unsafe {
        // prctl is variadic and reads unsigned longs.
        libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong);
        libc::setrlimit(libc::RLIMIT_CORE, &zero);
    }
}

/// The stdout of `/usr/bin/ibus address` (absolute path, no `PATH` lookup; it reads the address file the daemon wrote, so it
/// runs with the supervisor's own environment). `None` when it cannot run or fails.
fn ibus_address_output() -> Option<Vec<u8>> {
    let out = Command::new("/usr/bin/ibus")
        .arg("address")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// The packaging check on the file the worker is executed from: a regular file without group or other write bits, owned by
/// root (a development build also accepts the effective uid).
pub fn engine_file_ok(exe: &Path, dev: bool) -> bool {
    let Ok(md) = std::fs::metadata(exe) else { return false };
    // SAFETY: geteuid has no preconditions and cannot fail.
    let owner_ok = md.uid() == 0 || (dev && md.uid() == unsafe { libc::geteuid() });
    md.is_file() && owner_ok && md.mode() & 0o022 == 0
}

fn signal_fd(mask: &libc::sigset_t) -> Option<OwnedFd> {
    // SAFETY: valid signal set; a new descriptor is returned or -1.
    let fd = unsafe { libc::signalfd(-1, mask, libc::SFD_CLOEXEC) };
    // SAFETY: a fresh descriptor owned here.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

fn pidfd_open(pid: u32) -> Option<OwnedFd> {
    // SAFETY: pidfd_open(2) with flags 0; returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as libc::c_int;
    // SAFETY: a fresh descriptor owned here.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

fn pidfd_signal(pidfd: &OwnedFd, sig: libc::c_int) {
    // SAFETY: pidfd_send_signal(2) on our own child's pidfd, no siginfo, flags 0.
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, pidfd.as_raw_fd(), sig, std::ptr::null::<libc::siginfo_t>(), 0) };
}

/// Waits until one of `fds` is readable or `timeout` passes (`None`: forever). Returns the readable flags in order.
fn wait_readable<const N: usize>(fds: [&OwnedFd; N], timeout: Option<Duration>) -> [bool; N] {
    let mut p = fds.map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 });
    let ms = timeout.map_or(-1, |d| d.as_millis().min(i32::MAX as u128) as libc::c_int);
    loop {
        // SAFETY: `p` is a valid array of N pollfd.
        let rc = unsafe { libc::poll(p.as_mut_ptr(), N as libc::nfds_t, ms) };
        if rc >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
    p.map(|x| x.revents != 0)
}

/// The signal waiting on the signalfd (consumed).
fn take_signal(sfd: &OwnedFd) -> libc::c_int {
    // SAFETY: an all-zero siginfo is a valid buffer.
    let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
    let n = std::mem::size_of::<libc::signalfd_siginfo>();
    // SAFETY: reading into a buffer of exactly `n` bytes.
    let got = unsafe { libc::read(sfd.as_raw_fd(), (&mut info as *mut libc::signalfd_siginfo).cast(), n) };
    if got as usize == n {
        info.ssi_signo as libc::c_int
    } else {
        libc::SIGTERM
    }
}

fn spawn(exe: &Path, restarted: bool, env: &[(OsString, OsString)]) -> std::io::Result<Child> {
    let mut c = Command::new(exe);
    c.arg("--ibus-worker");
    if restarted {
        c.arg("--restarted");
    }
    c.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    let me = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe calls between fork and exec. PR_SET_PDEATHSIG survives execve; checking the parent right
    // after setting it closes the race where the supervisor died before the setting (the worker would hold the bus name and
    // the learning lock as an orphan).
    unsafe {
        c.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) != 0 || libc::getppid() != me {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
    // std's spawn resets the signal mask in the child, so the worker does not inherit the blocked TERM/HUP.
    c.spawn()
}

enum Ended {
    Exited(std::process::ExitStatus),
    /// TERM or HUP reached the supervisor: the worker was stopped and reaped.
    Stopped,
    /// No pidfd (kernel older than 5.3): the worker was stopped and reaped; the supervisor gives up.
    NoPidfd,
}

/// Runs one worker to its end, forwarding TERM/HUP through its pidfd (KILL after [`TERM_GRACE`]).
fn run_one(mut child: Child, sfd: &OwnedFd) -> Ended {
    let Some(pidfd) = pidfd_open(child.id()) else {
        // No pidfd (kernel < 5.3): the child is unreaped, so its pid cannot be reused yet.
        let _ = child.kill();
        let _ = child.wait();
        return Ended::NoPidfd;
    };
    let [exited, signalled] = wait_readable([&pidfd, sfd], None);
    if signalled && !exited {
        let sig = take_signal(sfd);
        pidfd_signal(&pidfd, sig);
        if !wait_readable([&pidfd], Some(TERM_GRACE))[0] {
            pidfd_signal(&pidfd, libc::SIGKILL);
        }
        let _ = child.wait();
        return Ended::Stopped;
    }
    match child.wait() {
        Ok(st) => Ended::Exited(st),
        Err(_) => Ended::Stopped,
    }
}

/// The supervisor's whole life; returns the process exit code.
pub fn run(exe: &Path, dev: bool) -> i32 {
    let Some(address) = resolve_ibus_address(std::env::var_os("IBUS_ADDRESS"), ibus_address_output) else {
        crate::say!("bopomola-engine: no IBus address (IBUS_ADDRESS unset and /usr/bin/ibus address gave none)");
        return EXIT_NO_ADDRESS;
    };
    if !engine_file_ok(exe, dev) {
        crate::say!("bopomola-engine: the engine file failed the installation check");
        return EXIT_SETUP;
    }
    // TERM and HUP are taken through a signalfd: blocked here, read in the wait loop.
    // SAFETY: building and installing a signal mask with valid pointers.
    let sfd = unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGTERM);
        libc::sigaddset(&mut mask, libc::SIGHUP);
        if libc::sigprocmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
            return EXIT_SETUP;
        }
        signal_fd(&mask)
    };
    let Some(sfd) = sfd else { return EXIT_SETUP };
    let mut env: Vec<(OsString, OsString)> =
        std::env::vars_os().filter(|(k, _)| passes_env(k.as_bytes(), dev) && k.as_bytes() != b"IBUS_ADDRESS").collect();
    env.push(("IBUS_ADDRESS".into(), address.into()));
    let mut restarts = Restarts::default();
    let mut restarted = false;
    loop {
        let started = Instant::now();
        let status = match spawn(exe, restarted, &env) {
            Ok(child) => match run_one(child, &sfd) {
                Ended::Stopped => return 0,
                Ended::NoPidfd => {
                    crate::say!("bopomola-engine: pidfd_open is not available (Linux 5.3 or later is required)");
                    return EXIT_SETUP;
                }
                Ended::Exited(st) => Some(st),
            },
            Err(_) => None,
        };
        // A clean exit is the bus going away (ibus-daemon exited or restarted): leave the next start to the daemon.
        if status.is_some_and(|st| st.success()) {
            return 0;
        }
        let how = match status {
            Some(st) if st.signal().is_some() => "was killed by a signal",
            Some(_) => "exited with an error",
            None => "could not be started",
        };
        let Some(delay) = restarts.abnormal_exit(started, Instant::now()) else {
            crate::say!("bopomola-engine: the engine worker {how}; 5 failures within 60 s, not restarting");
            return EXIT_GAVE_UP;
        };
        crate::say!("bopomola-engine: the engine worker {how}; restarting");
        // The backoff ends early only for TERM/HUP, which ends the supervisor.
        if wait_readable([&sfd], Some(delay))[0] {
            return 0;
        }
        restarted = true;
    }
}
