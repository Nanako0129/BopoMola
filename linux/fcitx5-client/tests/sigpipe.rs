//! LINUX-C5 §2.2 item 1 and §3 (fcitx5 stability): with SIGPIPE at its default action, as it is in fcitx5 (a staticlib does
//! not get Rust's ignore), writing to an engine that has closed the connection must not kill the process: the key passes
//! through. Its own test binary, because it changes the process's SIGPIPE disposition.

#![cfg(unix)]

use bopomola_fcitx5_client::addon::{self, Client};
use shanjie_win_proto::{self as proto, ClientConfig, ServerMsg};
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn writing_to_a_closed_engine_does_not_raise_sigpipe() {
    // SAFETY: restores the default action of one signal in this test process.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let d = std::env::temp_dir().join(format!("bpm-cl-sigpipe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut h = [0u8; 4];
        s.read_exact(&mut h).unwrap();
        let mut f = vec![0u8; proto::frame_len(h).unwrap()];
        f[..4].copy_from_slice(&h);
        s.read_exact(&mut f[4..]).unwrap();
        let (seq, _) = proto::decode_client(&f).unwrap();
        s.write_all(&proto::encode_server(seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: ClientConfig::default() }).unwrap()).unwrap();
        // Close right after the Welcome.
    });
    let mut c = Client::new(Some(sock), PathBuf::from("/nonexistent/bopomola-engine"), false);
    let mut x = c.new_ctx();
    // Connects and gets the Welcome, then the SetApp/Key writes meet the closed socket.
    let (flags, _) = c.key(&mut x, u32::from(b'h'), 43, 0, false, 0, b"kate");
    server.join().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let (flags2, _) = c.key(&mut x, u32::from(b'h'), 43, 0, false, 0, b"kate");
    // Still alive here, and nothing was eaten.
    assert_eq!((flags | flags2) & addon::EAT, 0);
    std::fs::remove_dir_all(&d).unwrap();
}
