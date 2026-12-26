//! The addon's client against the real engine (LINUX-C5 §2.3 item 2, the "engine absent" path without fcitx5): with no engine
//! the first key passes through within 500 ms and starts `bopomola-engine --socket`, the started child is reaped (no zombie),
//! and once the models load the same client types hk4g4 Enter into 測試. Needs a development build of the engine and the
//! models: `BOPOMOLA_TEST_ENGINE=<target/release/bopomola-engine built with --features dev>` and `BOPOMOLA_DATA=<repo root>`;
//! skipped (and says so) without them. Its own test binary: it sets this process's environment for the started engine.

#![cfg(unix)]

use bopomola_fcitx5_client::addon::{self, Client};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant};

#[path = "engine/marks.rs"]
mod marks;

/// (keysym, X keycode) of a US keycap.
fn key_of(c: char) -> (u32, u32) {
    let rows = [("1234567890-=", 2), ("qwertyuiop[]", 16), ("asdfghjkl;'`", 30), ("zxcvbnm,./", 44)];
    for (row, first) in rows {
        if let Some(i) = row.find(c) {
            return (u32::from(c), first + i as u32 + 8);
        }
    }
    panic!("no keycap {c}");
}

/// Written by the test that measures the time of a key: the others load many engines at once.
static ALONE: RwLock<()> = RwLock::new(());

const RETURN: (u32, u32) = (0xff0d, 28 + 8);
const ESCAPE: (u32, u32) = (0xff1b, 1 + 8);

fn peer_pid(s: &UnixStream) -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: zeroed ucred; getsockopt writes at most `len` bytes.
        let mut c: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid socket and out pointers.
        let rc = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
        (rc == 0).then_some(c.pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: valid socket and out pointers.
        let rc = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&mut pid as *mut libc::pid_t).cast(), &mut len) };
        (rc == 0).then_some(pid)
    }
}

#[test]
fn absent_engine_is_started_and_then_types() {
    let (Some(engine), Some(_data)) = (std::env::var_os("BOPOMOLA_TEST_ENGINE"), std::env::var_os("BOPOMOLA_DATA")) else {
        eprintln!("SKIP absent_engine_is_started_and_then_types: BOPOMOLA_TEST_ENGINE and BOPOMOLA_DATA are not both set");
        return;
    };
    let _alone = ALONE.write().unwrap_or_else(|e| e.into_inner());
    let run = PathBuf::from(format!("/tmp/bpm-cl-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&run);
    std::fs::create_dir(&run).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = run.join("data");
    std::fs::create_dir(&data).unwrap();
    // The started engine's environment comes from this process (the allowed names only).
    std::env::set_var("XDG_RUNTIME_DIR", &run);
    std::env::set_var("XDG_DATA_HOME", &data);
    std::env::set_var("XDG_CONFIG_HOME", run.join("config"));
    let sock = run.join("bopomola").join("engine.sock");
    let mut c = Client::new(Some(sock.clone()), PathBuf::from(engine), true);
    let mut x = c.new_ctx();
    let (sym, code) = key_of('h');
    let t0 = Instant::now();
    let (flags, _) = c.key(&mut x, sym, code, 0, false, 0, b"kate");
    assert!(t0.elapsed() < Duration::from_millis(500), "the first key passes within 500 ms");
    assert_eq!(flags & addon::EAT, 0);
    assert!(flags & addon::REAP != 0, "the engine was started");
    let child = c.child().unwrap();
    while c.reap() {
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: signal 0 only checks existence of this test's own child pid.
    let gone = unsafe { libc::kill(child, 0) } == -1;
    assert!(gone, "the started child (the engine's short-lived parent) is reaped");
    // Typing works once the models are in.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (flags, _) = c.key(&mut x, sym, code, 0, false, 0, b"kate");
        if flags & addon::EAT != 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the engine never answered a key within 90 s");
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = c.key(&mut x, ESCAPE.0, ESCAPE.1, 0, false, 0, b"kate");
    let mut commit = String::new();
    for ch in "hk4g4".chars() {
        let (s, k) = key_of(ch);
        let (_, o) = c.key(&mut x, s, k, 0, false, 0, b"kate");
        commit += &String::from_utf16_lossy(&o.map(|o| o.commit).unwrap_or_default());
    }
    let (_, o) = c.key(&mut x, RETURN.0, RETURN.1, 0, false, 0, b"kate");
    commit += &String::from_utf16_lossy(&o.map(|o| o.commit).unwrap_or_default());
    // Stop the engine this test started (its pid from SO_PEERCRED of a connection of our own), then clean up.
    let pid = UnixStream::connect(&sock).ok().and_then(|s| peer_pid(&s));
    if let Some(pid) = pid {
        // SAFETY: the engine started by this test.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let _ = std::fs::remove_dir_all(&run);
    assert_eq!(commit, "測試");
}
