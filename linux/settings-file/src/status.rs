//! Read-only learning memory status probe (`LINUX-PARITY-6` §3.5, `SEC-03`).
//!
//! Reuses the hardened Unix socket IPC helper (`ipc`) to query `Welcome.config.learning_status_flags`
//! on `ibus.sock` and `engine.sock`. Strictly read-only: never sends `ClearLearning` and never touches
//! `$XDG_DATA_HOME` or `engine.lock`. Any safety, peer-uid, protocol, bad-`seq`, or timeout error on
//! either socket short-circuits fail-closed to [`LearningStatus::UnsafeRuntime`].
//!
//! R2: nothing here prints, and no error carries a path, file name, pid, or OS errno.

use crate::ipc::{self, HelloReply, SOCKET_DEADLINE};
use crate::running_as_root;
use shanjie_win_proto as proto;
use std::ffi::OsStr;
use std::time::Duration;

/// Aggregated learning memory status reported by live engine(s). Fieldless (R2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LearningStatus {
    /// At least one live engine answered `Welcome` with healthy persistent learning.
    Ok,
    /// At least one live engine is running without persistent learning (memory-only fallback).
    Unavailable,
    /// At least one live engine reported a save failure (`LEARNING_STATUS_CANNOT_SAVE`).
    CannotSave,
    /// At least one engine socket answered `NotReady` (still loading models) and none answered `Welcome`.
    NotReady,
    /// No live engine answered (`XDG_RUNTIME_DIR` unset, `bopomola/` missing, or no live socket).
    NotRunning,
    /// Running as root/set-uid, or a runtime-dir/socket/peer-uid/protocol/timeout check failed.
    UnsafeRuntime,
}

/// Probes learning memory status using `XDG_RUNTIME_DIR` and the current effective uid.
pub fn probe_learning_status() -> LearningStatus {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    probe_learning_status_with(runtime.as_deref(), uid)
}

/// [`probe_learning_status`] with an explicit runtime directory and expected owner `uid`.
pub fn probe_learning_status_with(xdg_runtime_dir: Option<&OsStr>, uid: u32) -> LearningStatus {
    probe_learning_status_inner(xdg_runtime_dir, uid, running_as_root(), SOCKET_DEADLINE)
}

fn probe_learning_status_inner(
    xdg_runtime_dir: Option<&OsStr>,
    uid: u32,
    is_root: bool,
    socket_deadline: Duration,
) -> LearningStatus {
    if is_root {
        return LearningStatus::UnsafeRuntime;
    }
    let mut saw_welcome = false;
    let mut any_unavailable = false;
    let mut any_cannot_save = false;
    let mut saw_not_ready = false;

    let res = ipc::for_each_socket(xdg_runtime_dir, uid, socket_deadline, |_idx, fd, _ident, deadline| {
        match ipc::hello(fd, deadline)? {
            HelloReply::Welcome(cfg) => {
                saw_welcome = true;
                if cfg.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE != 0 {
                    any_unavailable = true;
                }
                if cfg.learning_status_flags & proto::LEARNING_STATUS_CANNOT_SAVE != 0 {
                    any_cannot_save = true;
                }
            }
            HelloReply::NotReady => {
                saw_not_ready = true;
            }
        }
        Ok(())
    });

    if res.is_err() {
        return LearningStatus::UnsafeRuntime;
    }

    if any_unavailable {
        LearningStatus::Unavailable
    } else if any_cannot_save {
        LearningStatus::CannotSave
    } else if saw_welcome {
        LearningStatus::Ok
    } else if saw_not_ready {
        LearningStatus::NotReady
    } else {
        LearningStatus::NotRunning
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shanjie_win_proto::{ClientConfig, ClientMsg, ServerMsg};
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = PathBuf::from("/tmp").join(format!("bpm-st-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn euid() -> u32 {
        // SAFETY: no preconditions.
        unsafe { libc::geteuid() }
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

    fn recv_frame(s: &mut UnixStream) -> Vec<u8> {
        let mut head = [0u8; 4];
        s.read_exact(&mut head).unwrap();
        let n = proto::frame_len(head).unwrap();
        let mut buf = vec![0u8; n];
        buf[..4].copy_from_slice(&head);
        s.read_exact(&mut buf[4..]).unwrap();
        buf
    }

    #[derive(Clone, Copy)]
    enum Reply {
        Welcome(u8),
        NotReady,
        BadSeq,
        Hang,
    }

    fn spawn_mock(listener: UnixListener, reply: Reply) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            if matches!(reply, Reply::Hang) {
                std::thread::sleep(Duration::from_millis(500));
                return;
            }
            let f1 = recv_frame(&mut s);
            let (seq1, m1) = proto::decode_client(&f1).unwrap();
            assert!(matches!(m1, ClientMsg::Hello { .. }));
            let resp = match reply {
                Reply::Welcome(flags) => {
                    let cfg = ClientConfig { learning_status_flags: flags, ..ClientConfig::default() };
                    proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: cfg }).unwrap()
                }
                Reply::NotReady => proto::encode_server(seq1, &ServerMsg::NotReady).unwrap(),
                Reply::BadSeq => {
                    let cfg = ClientConfig::default();
                    proto::encode_server(seq1 + 7, &ServerMsg::Welcome { build_hash: 0, config: cfg }).unwrap()
                }
                Reply::Hang => unreachable!(),
            };
            let _ = s.write_all(&resp);
            // Confirm client closes cleanly without sending ClearLearning or any second frame.
            let mut extra = [0u8; 1];
            let n = s.read(&mut extra).unwrap_or(0);
            assert_eq!(n, 0, "probe_learning_status must be strictly read-only (no second message)");
        })
    }

    #[test]
    fn root_unset_runtime_and_absent_sockets() {
        assert_eq!(probe_learning_status_inner(None, euid(), true, SOCKET_DEADLINE), LearningStatus::UnsafeRuntime);
        assert_eq!(probe_learning_status_with(None, euid()), LearningStatus::NotRunning);

        let rt = scratch("empty");
        assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), LearningStatus::NotRunning);
        // Stale socket -> NotRunning.
        let l = bind_mock(&rt, "engine.sock");
        drop(l);
        assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), LearningStatus::NotRunning);
        std::fs::remove_dir_all(&rt).unwrap();
    }

    #[test]
    fn single_and_dual_socket_aggregation_and_precedence() {
        // Single Ok / Unavailable / CannotSave / NotReady.
        for (tag, reply, want) in [
            ("ok", Reply::Welcome(0), LearningStatus::Ok),
            ("unavail", Reply::Welcome(proto::LEARNING_STATUS_UNAVAILABLE), LearningStatus::Unavailable),
            ("nosave", Reply::Welcome(proto::LEARNING_STATUS_CANNOT_SAVE), LearningStatus::CannotSave),
            ("nr", Reply::NotReady, LearningStatus::NotReady),
        ] {
            let rt = scratch(tag);
            let h = spawn_mock(bind_mock(&rt, "engine.sock"), reply);
            assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), want, "{tag}");
            h.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Dual: Unavailable dominates CannotSave; CannotSave dominates Ok; Ok dominates NotReady.
        for (tag, r0, r1, want) in [
            ("u-cs", Reply::Welcome(proto::LEARNING_STATUS_CANNOT_SAVE), Reply::Welcome(proto::LEARNING_STATUS_UNAVAILABLE), LearningStatus::Unavailable),
            ("cs-ok", Reply::Welcome(0), Reply::Welcome(proto::LEARNING_STATUS_CANNOT_SAVE), LearningStatus::CannotSave),
            ("ok-nr", Reply::NotReady, Reply::Welcome(0), LearningStatus::Ok),
        ] {
            let rt = scratch(tag);
            let h0 = spawn_mock(bind_mock(&rt, "ibus.sock"), r0);
            let h1 = spawn_mock(bind_mock(&rt, "engine.sock"), r1);
            assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), want, "{tag}");
            h0.join().unwrap();
            h1.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }
    }

    #[test]
    fn one_wrong_bit_in_the_welcome_never_hangs_or_passes_a_bad_header() {
        let config = ClientConfig { learning_status_flags: 0, ..ClientConfig::default() };
        let good = proto::encode_server(1, &ServerMsg::Welcome { build_hash: 0, config }).unwrap();
        let rt = scratch("bits");
        let l = bind_mock(&rt, "engine.sock");
        let frame = good.clone();
        let server = std::thread::spawn(move || {
            for bit in 0..frame.len() * 8 {
                let (mut s, _) = l.accept().unwrap();
                recv_frame(&mut s);
                let mut f = frame.clone();
                f[bit / 8] ^= 1 << (bit % 8);
                let _ = s.write_all(&f);
            }
        });
        let mut answered = 0;
        for bit in 0..good.len() * 8 {
            let t0 = std::time::Instant::now();
            let got = probe_learning_status_with(Some(rt.as_os_str()), euid());
            assert!(t0.elapsed() < SOCKET_DEADLINE, "bit {bit}: waited for the deadline");
            // Length, version, type and sequence number.
            if bit < 16 * 8 {
                assert_eq!(got, LearningStatus::UnsafeRuntime, "bit {bit}");
            } else {
                answered += usize::from(got != LearningStatus::UnsafeRuntime);
            }
        }
        assert!(answered > 50, "{answered}");
        server.join().unwrap();
        std::fs::remove_dir_all(&rt).unwrap();
    }

    #[test]
    fn fail_closed_short_circuit_when_second_socket_is_unsafe_or_protocol_error() {
        // Valid ibus.sock + symlink engine.sock -> UnsafeRuntime (not masked by ibus.sock Ok).
        {
            let rt = scratch("dual-sym");
            let h0 = spawn_mock(bind_mock(&rt, "ibus.sock"), Reply::Welcome(0));
            let target = rt.join("target");
            std::fs::write(&target, b"x").unwrap();
            std::os::unix::fs::symlink(&target, rt.join("bopomola/engine.sock")).unwrap();
            assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), LearningStatus::UnsafeRuntime);
            h0.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Valid ibus.sock + 0777 engine.sock -> UnsafeRuntime.
        {
            let rt = scratch("dual-mode");
            let h0 = spawn_mock(bind_mock(&rt, "ibus.sock"), Reply::Welcome(0));
            let l1 = bind_mock(&rt, "engine.sock");
            std::fs::set_permissions(rt.join("bopomola/engine.sock"), std::fs::Permissions::from_mode(0o777)).unwrap();
            assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), LearningStatus::UnsafeRuntime);
            drop(l1);
            h0.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Valid ibus.sock + bad-seq engine.sock -> UnsafeRuntime.
        {
            let rt = scratch("dual-seq");
            let h0 = spawn_mock(bind_mock(&rt, "ibus.sock"), Reply::Welcome(0));
            let h1 = spawn_mock(bind_mock(&rt, "engine.sock"), Reply::BadSeq);
            assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), LearningStatus::UnsafeRuntime);
            h0.join().unwrap();
            h1.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Valid ibus.sock + hung engine.sock -> UnsafeRuntime.
        {
            let rt = scratch("dual-hang");
            let h0 = spawn_mock(bind_mock(&rt, "ibus.sock"), Reply::Welcome(0));
            let h1 = spawn_mock(bind_mock(&rt, "engine.sock"), Reply::Hang);
            assert_eq!(
                probe_learning_status_inner(Some(rt.as_os_str()), euid(), false, Duration::from_millis(150)),
                LearningStatus::UnsafeRuntime
            );
            h0.join().unwrap();
            h1.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Bad runtime dir perms (0755) -> UnsafeRuntime.
        {
            let rt = scratch("bad-rt");
            std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(probe_learning_status_with(Some(rt.as_os_str()), euid()), LearningStatus::UnsafeRuntime);
            std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }
    }
}
