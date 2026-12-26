//! Engines of other protocol versions coming and going under a running fcitx5 (STATE-FUZZ-1), in any order: the one an upgrade left behind, a newer
//! one, the right one, one that still loads, a socket nobody listens on, no socket at all. Fixed seeds, on a real Unix socket.
//!
//! - An engine that refused the protocol is not connected to again while its socket is there: every connection restarts its idle clock, and it
//!   would never end.
//! - Whatever came before, the right engine types at the first key after it is there, with no restart of fcitx5.

#![cfg(unix)]

use bopomola_fcitx5_client::addon::{self, Client};
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Out, ServerMsg};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

const H: (u32, u32) = (b'h' as u32, 35 + 8);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// The next protocol version: `Refuse { 1 }` in its own.
    Newer,
    /// The one before: the same, and the client takes its socket away, once until an engine has welcomed it.
    Older,
    Right,
    /// The right version, its models not loaded yet.
    Loading,
    /// The socket file of an engine that was killed.
    Dead,
    Gone,
}

fn read_frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut h = [0u8; 4];
    s.read_exact(&mut h).ok()?;
    let mut f = vec![0u8; proto::frame_len(h)?];
    f[..4].copy_from_slice(&h);
    s.read_exact(&mut f[4..]).ok()?;
    Some(f)
}

fn out() -> Out {
    Out {
        config_gen: ClientConfig::default().config_gen,
        ran: true,
        core_error: false,
        took_over: false,
        handled: true,
        pending: false,
        pred_pending: false,
        full_width: false,
        commit: vec![],
        cursor_utf16: 1,
        preedit: vec![0x3118],
        candidate_selected: -1,
        candidate_first: 0,
        candidate_total: 0,
        candidate_vertical: 0,
        candidate_columns: 0,
        english_run_utf16_start: 0,
        english_run_utf16_len: 0,
        active_span_utf16_start: 0,
        active_span_utf16_len: 0,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        candidate_keys: 0,
        user_word_marking: false,
        user_word_result: 0,
        candidates: vec![],
    }
}

/// An engine process: it listens until it is stopped, and takes its socket file away then, as an idle engine does.
struct Engine {
    stop: Arc<AtomicBool>,
    connections: Arc<AtomicU32>,
    thread: std::thread::JoinHandle<()>,
}

impl Engine {
    fn start(sock: &PathBuf, kind: Kind) -> Engine {
        let l = UnixListener::bind(sock).unwrap();
        l.set_nonblocking(true).unwrap();
        let (stop, connections) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
        let (st, n) = (stop.clone(), connections.clone());
        let thread = std::thread::spawn(move || {
            while !st.load(Ordering::SeqCst) {
                let Ok((mut s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_micros(300));
                    continue;
                };
                n.fetch_add(1, Ordering::SeqCst);
                s.set_nonblocking(false).unwrap();
                s.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
                loop {
                    let Some(f) = read_frame(&mut s) else {
                        // Nothing to read for now, or the client has gone.
                        let mut b = [0u8; 1];
                        s.set_nonblocking(true).unwrap();
                        let gone = matches!(s.read(&mut b), Ok(0));
                        s.set_nonblocking(false).unwrap();
                        if gone || st.load(Ordering::SeqCst) {
                            break;
                        }
                        continue;
                    };
                    let (seq, m) = proto::decode_client(&f).unwrap();
                    let a = match (kind, m) {
                        (Kind::Newer | Kind::Older, _) => Some(ServerMsg::Refuse { reason: proto::REFUSE_PROTO }),
                        (Kind::Loading, _) => Some(ServerMsg::NotReady),
                        (_, ClientMsg::Hello { .. }) => Some(ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: ClientConfig::default() }),
                        (_, ClientMsg::Key { .. }) => Some(ServerMsg::Out(out())),
                        _ => None,
                    };
                    if let Some(a) = a {
                        let last = matches!(a, ServerMsg::Refuse { .. } | ServerMsg::NotReady);
                        let mut f = proto::encode_server(seq, &a).unwrap();
                        let version = match kind {
                            Kind::Newer => proto::PROTO + 1,
                            Kind::Older => proto::PROTO - 1,
                            _ => proto::PROTO,
                        };
                        f[4..6].copy_from_slice(&version.to_le_bytes());
                        s.write_all(&f).unwrap();
                        if last {
                            break;
                        }
                    }
                }
            }
        });
        Engine { stop, connections, thread }
    }

    fn end(self) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().unwrap();
    }
}

fn walk(seed: u64) -> [u32; 6] {
    let mut state = seed;
    let mut below = |n: u64| {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    };
    let d = std::env::temp_dir().join(format!("bpm-ver-{seed}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    // As the engine makes it: in a folder open to others no socket is taken away.
    std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let sock = d.join("engine.sock");
    let mut c = Client::new_with_xdg(Some(sock.clone()), PathBuf::from("/nonexistent/bopomola-engine"), false, d.clone());
    let mut x = c.new_ctx();
    let (mut seen, mut trail, mut ended) = ([0; 6], Vec::new(), false);
    for _ in 0..40 {
        let kind = [Kind::Newer, Kind::Older, Kind::Right, Kind::Loading, Kind::Dead, Kind::Gone][below(6) as usize];
        let keys = 1 + below(5) as usize;
        trail.push(format!("{kind:?} {keys}"));
        seen[kind as usize] += 1;
        // Moved aside, not deleted: ext4 gives the inode of a deleted file to the next one, and within one tick of its clock the same ctime,
        // so the next engine's socket would be the one that has just refused (a runtime directory is a tmpfs, which does not do that).
        let _ = std::fs::rename(&sock, d.join(format!("was-{}", trail.len())));
        let engine = match kind {
            Kind::Gone => None,
            Kind::Dead => {
                drop(UnixListener::bind(&sock).unwrap());
                None
            }
            _ => Some(Engine::start(&sock, kind)),
        };
        // The connection of the engine before is closed: the key that finds out ends its composition and may pass.
        if x.composing() || c.connected() {
            c.key(&mut x, H.0, H.1, 0, false, 0, b"kate");
        }
        for n in 0..keys {
            let (flags, _) = c.key(&mut x, H.0, H.1, 0, false, 0, b"kate");
            assert_eq!(flags & addon::EAT != 0, kind == Kind::Right, "seed {seed}, key {n} of the last of: {}", trail.join(", "));
        }
        ended &= kind != Kind::Right;
        if kind == Kind::Older {
            assert_eq!(sock.exists(), ended, "seed {seed}: ended once until a welcome, the last of: {}", trail.join(", "));
            if !ended {
                // The next engine is started by a key that finds none; see above for what a socket bound without one can look like.
                c.key(&mut x, H.0, H.1, 0, false, 0, b"kate");
            }
            ended = true;
        }
        if let Some(e) = engine {
            let n = e.connections.load(Ordering::SeqCst);
            assert!(kind == Kind::Loading || n <= 1, "seed {seed}: {n} connections to the last of: {}", trail.join(", "));
            e.end();
        }
    }
    drop(c);
    std::fs::remove_dir_all(&d).unwrap();
    seen
}

#[test]
fn the_right_engine_types_whatever_versions_came_before_it() {
    let walks: Vec<_> = (1..=24).map(|seed| std::thread::spawn(move || walk(seed))).collect();
    let mut seen = [0; 6];
    for w in walks {
        let s = w.join().unwrap_or_else(|e| panic!("{}", e.downcast_ref::<String>().cloned().unwrap_or_default()));
        (0..6).for_each(|i| seen[i] += s[i]);
    }
    assert!(seen.iter().all(|n| *n > 60), "every kind of engine came: {seen:?}");
}
