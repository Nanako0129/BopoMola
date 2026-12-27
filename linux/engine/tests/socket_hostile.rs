//! The socket folder and the frame reader against what another program of the same account may leave or send (docs/spec/linux.md
//! §7). Every test sets the engine's own umask, 077.
#![cfg(unix)]

use bopomola_engine::socket::{bind_named, read_frame, socket_path_named, Fail, DIR_NAME, FRAME, IBUS_SOCK_NAME, SUN_PATH_MAX};
use shanjie_win_proto::{encode_client, ClientMsg};
use std::ffi::OsStr;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SOCK: &str = "t.sock";
const LOCK: &str = "t.sock.lock";

/// A fresh 0700 runtime folder with an empty `bopomola` in it; under `/tmp`, since a socket path has 104 bytes on macOS.
fn runtime(tag: &str) -> (PathBuf, PathBuf) {
    // SAFETY: umask cannot fail.
    unsafe { libc::umask(0o077) };
    let d = PathBuf::from("/tmp").join(format!("bpm-sh-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir(d.join(DIR_NAME)).unwrap();
    (d.clone(), d.join(DIR_NAME))
}

fn mkfifo(p: &Path) {
    let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    // SAFETY: valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

fn bind(d: &Path) -> Result<bopomola_engine::socket::Bound, Fail> {
    bind_named(Some(d.as_os_str()), SOCK, LOCK)
}

#[test]
fn what_may_sit_at_the_lock_the_socket_and_the_folder() {
    for how in ["symlink", "fifo", "folder", "hard link"] {
        let (d, b) = runtime("lock");
        let (lock, target) = (b.join(LOCK), d.join("target"));
        std::fs::write(&target, b"keep").unwrap();
        match how {
            "symlink" => std::os::unix::fs::symlink(&target, &lock).unwrap(),
            "fifo" => mkfifo(&lock),
            "folder" => std::fs::create_dir(&lock).unwrap(),
            _ => std::fs::hard_link(&target, &lock).unwrap(),
        }
        assert_eq!(bind(&d).err(), Some(Fail::Unsafe), "{how}");
        assert!(!b.join(SOCK).exists() && std::fs::read(&target).unwrap() == b"keep", "{how}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    // A folder at the socket's name stays; a symlink and a FIFO are removed themselves.
    let (d, b) = runtime("sock");
    let (sock, target) = (b.join(SOCK), d.join("target"));
    std::fs::create_dir(&sock).unwrap();
    assert_eq!(bind(&d).err(), Some(Fail::Unsafe));
    assert!(sock.is_dir());
    std::fs::remove_dir(&sock).unwrap();
    std::fs::write(&target, b"keep").unwrap();
    std::os::unix::fs::symlink(&target, &sock).unwrap();
    drop(bind(&d).expect("binds over a symlink"));
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    std::fs::remove_file(&sock).unwrap();
    mkfifo(&sock);
    let bound = bind(&d).expect("binds over a FIFO");
    assert!(bound.still_ours() && std::fs::symlink_metadata(&sock).unwrap().file_type().is_socket());
    drop(bound);

    // The `bopomola` folder is a symlink.
    std::fs::rename(&b, d.join("real")).unwrap();
    std::os::unix::fs::symlink(d.join("real"), &b).unwrap();
    assert_eq!(bind(&d).err(), Some(Fail::Unsafe));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn odd_runtime_folder_paths() {
    let path = |rt: &[u8]| socket_path_named(Some(OsStr::from_bytes(rt)), IBUS_SOCK_NAME);
    assert_eq!(path(b"/run\0/x"), Err(Fail::RuntimeDir));
    assert_eq!(path(b"/"), Ok(PathBuf::from("/bopomola/ibus.sock")));
    assert_eq!(path(b"/run/"), Ok(PathBuf::from("/run/bopomola/ibus.sock")));
    let rt = |total: usize| vec![b"/".to_vec(), vec![b'a'; total - "//bopomola/ibus.sock".len()]].concat();
    assert_eq!(path(&rt(SUN_PATH_MAX)).unwrap().as_os_str().len(), SUN_PATH_MAX);
    assert_eq!(path(&rt(SUN_PATH_MAX + 1)), Err(Fail::RuntimeDir));
}

fn frame_of(n: u32) -> Vec<u8> {
    let mut f = vec![7u8; n as usize];
    f[..4].copy_from_slice(&n.to_le_bytes());
    f
}

#[test]
fn announced_lengths_and_deadlines() {
    for (n, ok) in [(0, false), (15, false), (16, true), (65_536, true), (65_537, false), (u32::MAX, false)] {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let sent = if ok { frame_of(n) } else { n.to_le_bytes().to_vec() };
        let want = sent.clone();
        let t = std::thread::spawn(move || a.write_all(&sent).map(|()| a));
        let got = read_frame(&mut b, None, None);
        if ok {
            assert!(got.unwrap() == want, "{n}");
        } else {
            assert_eq!(got.unwrap_err().kind(), ErrorKind::InvalidData, "{n}");
        }
        t.join().unwrap().unwrap();
    }

    // The limit for the whole frame has passed although its bytes are there.
    let (mut a, mut b) = UnixStream::pair().unwrap();
    a.write_all(&frame_of(16)).unwrap();
    assert_eq!(read_frame(&mut b, None, Some(Instant::now())).unwrap_err().kind(), ErrorKind::TimedOut);

    // One byte every 200 ms: cut `FRAME` after the first byte.
    let (mut a, mut b) = UnixStream::pair().unwrap();
    let t = std::thread::spawn(move || {
        for x in frame_of(16) {
            if a.write_all(&[x]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let t0 = Instant::now();
    assert_eq!(read_frame(&mut b, None, None).unwrap_err().kind(), ErrorKind::TimedOut);
    let took = t0.elapsed();
    assert!(took >= FRAME && took < Duration::from_millis(2_800), "{took:?}: the whole frame takes longer");
    drop(b);
    t.join().unwrap();
}

/// SplitMix64: the same numbers on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn frames_sent_together_and_cut_anywhere_come_back_one_by_one() {
    const SEED: u64 = 0xF2A;
    let mut rng = Rng(SEED);
    let frames: Vec<Vec<u8>> = (0..3_000)
        .map(|seq| {
            let ctx = rng.next();
            let app_id = vec![u16::from(b'a'); rng.below(200)];
            let m = [ClientMsg::Release { ctx }, ClientMsg::GetConfig, ClientMsg::SetApp { ctx, app_id }].into_iter().nth(rng.below(3)).unwrap();
            encode_client(seq, &m).unwrap()
        })
        .collect();
    let all = frames.concat();
    let (mut a, mut b) = UnixStream::pair().unwrap();
    let t = std::thread::spawn(move || {
        let mut rest = &all[..];
        while !rest.is_empty() {
            let n = (1 + rng.below(300)).min(rest.len());
            a.write_all(&rest[..n]).unwrap();
            rest = &rest[n..];
        }
        a
    });
    for (i, f) in frames.iter().enumerate() {
        assert!(read_frame(&mut b, None, None).unwrap() == *f, "seed {SEED:#x} frame {i}");
    }
    let _open = t.join().unwrap();
    let by = Instant::now() + Duration::from_millis(50);
    assert_eq!(read_frame(&mut b, Some(by), None).unwrap_err().kind(), ErrorKind::TimedOut, "nothing is left over");
}
