//! Read-only diagnostic snapshot fetch & `clear_gen` TOCTOU verification (`LINUX-PARITY-6` §3.5, `SEC-03`, `PV-03`).
//!
//! Queries `ClientMsg::GetDiag -> ServerMsg::Diag { clear_gen, empty, text }` over the hardened Unix socket IPC
//! layer (`ipc`) on `ibus.sock` and `engine.sock`. Re-validates `DIAG_MAX_UTF16`, `proto::diag_text_ok`, and
//! `!empty => !text.is_empty()` client-side, forbids `Debug` on [`DiagSnapshot`] (R2), short-circuits fail-closed
//! across both sockets, and rejects vacuous `[None, None]` in [`verify_diag_unchanged`].
//!
//! R2: nothing here prints, and no error carries diagnostic text, a path, file name, pid, or OS errno.

use crate::ipc::{self, HelloReply, IpcError, SOCKET_DEADLINE};
use crate::running_as_root;
use shanjie_win_proto::{self as proto, ClientMsg, ServerMsg};
use std::ffi::OsStr;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

/// Opaque per-socket diagnostic generation + endpoint identity (`clear_gen`, socket `(dev, ino)`, peer PID).
/// Binds a previewed snapshot to the exact live engine instance so an exit + restart at the same socket path
/// resetting `clear_gen` to `0` cannot satisfy [`verify_diag_unchanged`].
///
/// R2: intentionally omits `Debug` so peer PID / inode metadata cannot leak via `{:?}`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DiagToken {
    clear_gen: u64,
    dev: u64,
    ino: u64,
    peer_pid: Option<u32>,
}

impl DiagToken {
    /// Returns the engine's `clear_gen` recorded in this token.
    pub fn clear_gen(self) -> u64 {
        self.clear_gen
    }
}

/// Diagnostic snapshot fetched from live engine(s) with per-socket verification tokens (`[ibus, socket]`).
/// `tokens[i]` is `Some(token)` iff socket `i` returned `!empty` (contributed text), else `None` (`PV-03`).
///
/// R2 (`SEC-03`): MUST NOT derive `Debug` so diagnostic text can never leak via `{:?}`.
pub struct DiagSnapshot {
    pub text: String,
    pub tokens: [Option<DiagToken>; 2],
}

/// Why fetching or verifying diagnostics failed. Fieldless (R2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiagError {
    /// Running as root or set-uid.
    Root,
    /// Runtime directory, `bopomola/`, socket inode, connect, or peer uid failed safety checks.
    UnsafeRuntime,
    /// No live engine answered `Welcome` (`XDG_RUNTIME_DIR` unset, `bopomola/` missing, absent/stale/`NotReady` sockets).
    NoLiveEngine,
    /// At least one live engine answered `Welcome`, and all live engines reported empty diagnostic buffers.
    Empty,
    /// Wire decode, `seq`, timeout, or client-side diagnostic text validation failed.
    Protocol,
}

fn map_ipc_err(e: IpcError) -> DiagError {
    match e {
        IpcError::UnsafeRuntime => DiagError::UnsafeRuntime,
        IpcError::Protocol => DiagError::Protocol,
    }
}

/// Validates and decodes one `ServerMsg::Diag` response with client-side defense-in-depth (`SEC-03`).
fn decode_diag_reply(reply: ServerMsg) -> Result<(u64, bool, String), IpcError> {
    let ServerMsg::Diag { clear_gen, empty, text } = reply else {
        return Err(IpcError::Protocol);
    };
    if text.len() > proto::DIAG_MAX_UTF16 || !proto::diag_text_ok(&text) {
        return Err(IpcError::Protocol);
    }
    if empty && !text.is_empty() {
        return Err(IpcError::Protocol);
    }
    if !empty && text.is_empty() {
        return Err(IpcError::Protocol);
    }
    let decoded = String::from_utf16(&text).map_err(|_| IpcError::Protocol)?;
    Ok((clear_gen, empty, decoded))
}

fn query_diag_on_socket(fd: RawFd, deadline: Instant) -> Result<Option<(u64, bool, String)>, IpcError> {
    match ipc::hello(fd, deadline)? {
        HelloReply::NotReady => Ok(None),
        HelloReply::Welcome(_) => {
            let reply = ipc::send_and_recv(fd, 2, &ClientMsg::GetDiag, deadline)?;
            Ok(Some(decode_diag_reply(reply)?))
        }
    }
}

/// Fetches diagnostic text from live engine(s) using `XDG_RUNTIME_DIR` and the current effective uid.
pub fn fetch_diag() -> Result<DiagSnapshot, DiagError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    fetch_diag_with(runtime.as_deref(), uid)
}

/// [`fetch_diag`] with an explicit runtime directory and expected owner `uid`.
pub fn fetch_diag_with(xdg_runtime_dir: Option<&OsStr>, uid: u32) -> Result<DiagSnapshot, DiagError> {
    fetch_diag_inner(xdg_runtime_dir, uid, running_as_root(), SOCKET_DEADLINE)
}

fn fetch_diag_inner(
    xdg_runtime_dir: Option<&OsStr>,
    uid: u32,
    is_root: bool,
    socket_deadline: Duration,
) -> Result<DiagSnapshot, DiagError> {
    if is_root {
        return Err(DiagError::Root);
    }
    let mut live_count = 0usize;
    let mut parts: [Option<String>; 2] = [None, None];
    let mut tokens: [Option<DiagToken>; 2] = [None, None];

    ipc::for_each_socket(xdg_runtime_dir, uid, socket_deadline, |idx, fd, ident, deadline| {
        if let Some((clear_gen, empty, decoded)) = query_diag_on_socket(fd, deadline)? {
            live_count += 1;
            if !empty {
                tokens[idx] = Some(DiagToken { clear_gen, dev: ident.dev, ino: ident.ino, peer_pid: ident.peer_pid });
                parts[idx] = Some(decoded);
            } else {
                tokens[idx] = None;
            }
        }
        Ok(())
    })
    .map_err(map_ipc_err)?;

    if live_count == 0 {
        return Err(DiagError::NoLiveEngine);
    }

    match (parts[0].take(), parts[1].take()) {
        (None, None) => Err(DiagError::Empty),
        (Some(t), None) | (None, Some(t)) => Ok(DiagSnapshot { text: t, tokens }),
        (Some(t0), Some(t1)) => {
            let mut joined = String::with_capacity(t0.len() + t1.len() + 20);
            joined.push_str("# ibus\n");
            joined.push_str(&t0);
            if !joined.ends_with('\n') {
                joined.push('\n');
            }
            joined.push_str("# socket\n");
            joined.push_str(&t1);
            Ok(DiagSnapshot { text: joined, tokens })
        }
    }
}

/// Re-verifies that every engine contributing to a previously fetched snapshot is still the exact same endpoint
/// instance (`(dev, ino, peer_pid)`) with the exact same `clear_gen` and a non-empty diagnostic buffer
/// (TOCTOU guard before clipboard copy; `SEC-03`, `PV-03`).
/// Returns `Ok(false)` immediately if `expected` is all `None` (non-vacuous).
pub fn verify_diag_unchanged(expected: &[Option<DiagToken>; 2]) -> Result<bool, DiagError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    verify_diag_unchanged_with(runtime.as_deref(), uid, expected)
}

/// [`verify_diag_unchanged`] with an explicit runtime directory and expected owner `uid`.
pub fn verify_diag_unchanged_with(
    xdg_runtime_dir: Option<&OsStr>,
    uid: u32,
    expected: &[Option<DiagToken>; 2],
) -> Result<bool, DiagError> {
    verify_diag_unchanged_inner(xdg_runtime_dir, uid, running_as_root(), SOCKET_DEADLINE, expected)
}

fn verify_diag_unchanged_inner(
    xdg_runtime_dir: Option<&OsStr>,
    uid: u32,
    is_root: bool,
    socket_deadline: Duration,
    expected: &[Option<DiagToken>; 2],
) -> Result<bool, DiagError> {
    if is_root {
        return Err(DiagError::Root);
    }
    if expected.iter().all(Option::is_none) {
        return Ok(false);
    }
    let mut matched = [false; 2];

    ipc::for_each_socket(xdg_runtime_dir, uid, socket_deadline, |idx, fd, ident, deadline| {
        match ipc::hello(fd, deadline)? {
            HelloReply::NotReady => {}
            HelloReply::Welcome(_) => {
                if let Some(want) = expected[idx] {
                    let reply = ipc::send_and_recv(fd, 2, &ClientMsg::GetDiag, deadline)?;
                    let (clear_gen, empty, decoded) = decode_diag_reply(reply)?;
                    let got = DiagToken { clear_gen, dev: ident.dev, ino: ident.ino, peer_pid: ident.peer_pid };
                    if !empty && !decoded.is_empty() && got == want {
                        matched[idx] = true;
                    }
                }
            }
        }
        Ok(())
    })
    .map_err(map_ipc_err)?;

    for i in 0..2 {
        if expected[i].is_some() && !matched[i] {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shanjie_win_proto::ClientConfig;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = PathBuf::from("/tmp").join(format!("bpm-dg-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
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

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[derive(Clone)]
    enum DiagMock {
        Ok { clear_gen: u64, empty: bool, text: Vec<u16> },
        NotReady,
        WelcomeOnly,
        BadDiagSeq,
        RawDiagFrame(Vec<u8>),
    }

    fn spawn_mock_n(listener: UnixListener, replies: Vec<DiagMock>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            for mode in replies {
                let (mut s, _) = listener.accept().unwrap();
                let f1 = recv_frame(&mut s);
                let (seq1, m1) = proto::decode_client(&f1).unwrap();
                assert!(matches!(m1, ClientMsg::Hello { .. }));
                match mode {
                    DiagMock::NotReady => {
                        let _ = s.write_all(&proto::encode_server(seq1, &ServerMsg::NotReady).unwrap());
                    }
                    DiagMock::WelcomeOnly => {
                        let _ = s.write_all(
                            &proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: ClientConfig::default() }).unwrap(),
                        );
                    }
                    DiagMock::Ok { clear_gen, empty, text } => {
                        let _ = s.write_all(
                            &proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: ClientConfig::default() }).unwrap(),
                        );
                        let f2 = recv_frame(&mut s);
                        let (seq2, m2) = proto::decode_client(&f2).unwrap();
                        assert!(matches!(m2, ClientMsg::GetDiag));
                        let _ = s.write_all(&proto::encode_server(seq2, &ServerMsg::Diag { clear_gen, empty, text }).unwrap());
                    }
                    DiagMock::BadDiagSeq => {
                        let _ = s.write_all(
                            &proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: ClientConfig::default() }).unwrap(),
                        );
                        let f2 = recv_frame(&mut s);
                        let (seq2, m2) = proto::decode_client(&f2).unwrap();
                        assert!(matches!(m2, ClientMsg::GetDiag));
                        let _ = s.write_all(
                            &proto::encode_server(seq2 + 9, &ServerMsg::Diag { clear_gen: 1, empty: false, text: w("ok\n") }).unwrap(),
                        );
                    }
                    DiagMock::RawDiagFrame(frame) => {
                        let _ = s.write_all(
                            &proto::encode_server(seq1, &ServerMsg::Welcome { build_hash: 0, config: ClientConfig::default() }).unwrap(),
                        );
                        let f2 = recv_frame(&mut s);
                        let (_seq2, m2) = proto::decode_client(&f2).unwrap();
                        assert!(matches!(m2, ClientMsg::GetDiag));
                        let _ = s.write_all(&frame);
                    }
                }
            }
        })
    }

    #[test]
    fn root_unset_runtime_not_ready_and_vacuous_verify() {
        let dummy_tok = DiagToken { clear_gen: 1, dev: 1, ino: 1, peer_pid: None };
        assert_eq!(fetch_diag_inner(None, euid(), true, SOCKET_DEADLINE).err(), Some(DiagError::Root));
        assert_eq!(verify_diag_unchanged_inner(None, euid(), true, SOCKET_DEADLINE, &[Some(dummy_tok), None]), Err(DiagError::Root));
        assert_eq!(fetch_diag_with(None, euid()).err(), Some(DiagError::NoLiveEngine));
        // SEC-03: [None, None] must never vacuously succeed.
        assert_eq!(verify_diag_unchanged_with(None, euid(), &[None, None]), Ok(false));

        let rt = scratch("nr");
        let h = spawn_mock_n(bind_mock(&rt, "ibus.sock"), vec![DiagMock::NotReady]);
        assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::NoLiveEngine));
        h.join().unwrap();
        assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &[None, None]), Ok(false));
        std::fs::remove_dir_all(&rt).unwrap();
    }

    #[test]
    fn rejects_empty_false_with_empty_text_oversized_and_control_chars() {
        // !empty && text.is_empty() -> DiagError::Protocol (SEC-03).
        {
            let rt = scratch("bad-empty");
            let h = spawn_mock_n(
                bind_mock(&rt, "engine.sock"),
                vec![DiagMock::Ok { clear_gen: 1, empty: false, text: Vec::new() }],
            );
            assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::Protocol));
            h.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Control char (\r) in diag text -> DiagError::Protocol.
        {
            let rt = scratch("bad-ctrl");
            let raw = proto::encode_server(2, &ServerMsg::Diag { clear_gen: 1, empty: false, text: w("bad\r\n") }).unwrap();
            let h = spawn_mock_n(bind_mock(&rt, "engine.sock"), vec![DiagMock::RawDiagFrame(raw)]);
            assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::Protocol));
            h.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Oversized (> DIAG_MAX_UTF16) diag text -> DiagError::Protocol.
        {
            let rt = scratch("bad-big");
            let raw = proto::encode_server(
                2,
                &ServerMsg::Diag { clear_gen: 1, empty: false, text: vec![b'a' as u16; proto::DIAG_MAX_UTF16 + 1] },
            )
            .unwrap();
            let h = spawn_mock_n(bind_mock(&rt, "engine.sock"), vec![DiagMock::RawDiagFrame(raw)]);
            assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::Protocol));
            h.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Defense-in-depth helper check directly on decode_diag_reply.
        assert_eq!(
            decode_diag_reply(ServerMsg::Diag { clear_gen: 1, empty: false, text: Vec::new() }),
            Err(IpcError::Protocol)
        );
        assert_eq!(
            decode_diag_reply(ServerMsg::Diag { clear_gen: 1, empty: true, text: w("x") }),
            Err(IpcError::Protocol)
        );
        assert_eq!(
            decode_diag_reply(ServerMsg::Diag { clear_gen: 1, empty: false, text: vec![b'a' as u16; proto::DIAG_MAX_UTF16 + 1] }),
            Err(IpcError::Protocol)
        );
        assert_eq!(
            decode_diag_reply(ServerMsg::Diag { clear_gen: 1, empty: false, text: w("a\x07b") }),
            Err(IpcError::Protocol)
        );
    }

    #[test]
    fn random_diag_texts_are_plain_lines_or_refused() {
        use crate::test_support::Rng;
        let diag = |text: Vec<u16>| decode_diag_reply(ServerMsg::Diag { clear_gen: 1, empty: false, text });
        assert_eq!(diag(vec![b'a' as u16; proto::DIAG_MAX_UTF16]).map(|(_, _, t)| t.len()), Ok(proto::DIAG_MAX_UTF16));
        for bad in [vec![0xD800], vec![0xDC00, 0x61], vec![0], vec![0x85], w("a\tb")] {
            assert_eq!(diag(bad.clone()), Err(IpcError::Protocol), "{bad:04x?}");
        }
        const SEED: u64 = 0xD1A6;
        let mut rng = Rng(SEED);
        let (mut ok, mut refused) = (0, 0);
        for round in 0..20_000 {
            let text: Vec<u16> = (0..rng.below(8))
                .map(|_| match rng.below(12) {
                    0 => rng.next() as u16,
                    1 => 0xD800 + (rng.next() % 0x800) as u16,
                    2 => (rng.next() % 0xA0) as u16,
                    3 => u16::from(b'\n'),
                    _ => 0x20 + (rng.next() % 0x5F) as u16,
                })
                .collect();
            let empty = rng.below(4) == 0;
            match decode_diag_reply(ServerMsg::Diag { clear_gen: 1, empty, text: text.clone() }) {
                Ok((_, e, t)) => {
                    ok += 1;
                    assert!(e == empty && t.is_empty() == empty, "seed {SEED:#x} round {round} {text:04x?}");
                    assert!(t.chars().all(|c| c == '\n' || !c.is_control()), "seed {SEED:#x} round {round} {text:04x?}");
                }
                Err(e) => {
                    refused += 1;
                    assert_eq!(e, IpcError::Protocol);
                }
            }
        }
        assert!(ok > 3_000 && refused > 3_000, "{ok} {refused}");
    }

    #[test]
    fn mixed_dual_socket_non_empty_plus_live_empty_round_trip_and_gen_checks() {
        // PV-03: socket 0 non-empty (gen=7) + socket 1 live empty (gen=3) ->
        // fetch_diag_with sets clear_gens == [Some(7), None] and verify_diag_unchanged_with == Ok(true).
        let rt = scratch("mixed");
        let h0 = spawn_mock_n(
            bind_mock(&rt, "ibus.sock"),
            vec![
                DiagMock::Ok { clear_gen: 7, empty: false, text: w("shanjie-host diag\nt=1 event=ascii tag=ascii_on\n") },
                // verify #1: same clear_gen 7 -> Ok(true)
                DiagMock::Ok { clear_gen: 7, empty: false, text: w("shanjie-host diag\nt=1 event=ascii tag=ascii_on\n") },
                // verify #2: bumped clear_gen 8 -> Ok(false)
                DiagMock::Ok { clear_gen: 8, empty: false, text: w("shanjie-host diag\nt=2 event=ascii tag=ascii_off\n") },
                // verify #3: flipped to empty -> Ok(false)
                DiagMock::Ok { clear_gen: 7, empty: true, text: Vec::new() },
            ],
        );
        let h1 = spawn_mock_n(
            bind_mock(&rt, "engine.sock"),
            vec![
                DiagMock::Ok { clear_gen: 3, empty: true, text: Vec::new() },
                DiagMock::WelcomeOnly,
                DiagMock::WelcomeOnly,
                DiagMock::WelcomeOnly,
            ],
        );

        let snap = fetch_diag_with(Some(rt.as_os_str()), euid()).ok().expect("fetch_diag_with succeeded");
        assert_eq!(snap.tokens.map(|t| t.map(DiagToken::clear_gen)), [Some(7), None]);
        assert_eq!(snap.text, "shanjie-host diag\nt=1 event=ascii tag=ascii_on\n");

        assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &snap.tokens), Ok(true));
        assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &snap.tokens), Ok(false));
        assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &snap.tokens), Ok(false));

        h0.join().unwrap();
        h1.join().unwrap();

        // Vanished socket -> Ok(false).
        std::fs::remove_file(rt.join("bopomola/ibus.sock")).unwrap();
        std::fs::remove_file(rt.join("bopomola/engine.sock")).unwrap();
        assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &snap.tokens), Ok(false));
        std::fs::remove_dir_all(&rt).unwrap();
    }

    #[test]
    fn rebound_socket_at_same_path_with_same_clear_gen_is_rejected() {
        // Simulates an engine exiting and a fresh engine instance rebinding the same socket path with clear_gen == 0:
        // keeping the old listener open while replacing the path guarantees a distinct socket inode across all filesystems.
        let rt = scratch("rebind");
        let l1 = bind_mock(&rt, "engine.sock");
        let l1_keep = l1.try_clone().unwrap();
        let h1 = spawn_mock_n(
            l1,
            vec![DiagMock::Ok { clear_gen: 0, empty: false, text: w("shanjie-host diag\nt=1 event=ascii tag=ascii_on\n") }],
        );
        let snap = fetch_diag_with(Some(rt.as_os_str()), euid()).ok().expect("initial fetch");
        assert_eq!(snap.tokens.map(|t| t.map(DiagToken::clear_gen)), [None, Some(0)]);
        h1.join().unwrap();

        // Unlink and rebind a new listener at the exact same path, also reporting clear_gen == 0.
        let l2 = bind_mock(&rt, "engine.sock");
        let h2 = spawn_mock_n(
            l2,
            vec![DiagMock::Ok { clear_gen: 0, empty: false, text: w("shanjie-host diag\nt=1 event=ascii tag=ascii_off\n") }],
        );
        assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &snap.tokens), Ok(false));
        h2.join().unwrap();
        drop(l1_keep);
        std::fs::remove_dir_all(&rt).unwrap();
    }

    #[test]
    fn dual_non_empty_joins_with_headers_and_fail_closed_short_circuits() {
        // Both sockets non-empty -> joined with `# ibus\n...\n# socket\n...` and both tokens populated.
        {
            let rt = scratch("dual-both");
            let h0 = spawn_mock_n(
                bind_mock(&rt, "ibus.sock"),
                vec![
                    DiagMock::Ok { clear_gen: 2, empty: false, text: w("ibus-line\n") },
                    DiagMock::Ok { clear_gen: 2, empty: false, text: w("ibus-line\n") },
                ],
            );
            let h1 = spawn_mock_n(
                bind_mock(&rt, "engine.sock"),
                vec![
                    DiagMock::Ok { clear_gen: 5, empty: false, text: w("sock-line\n") },
                    DiagMock::Ok { clear_gen: 5, empty: false, text: w("sock-line\n") },
                ],
            );
            let snap = fetch_diag_with(Some(rt.as_os_str()), euid()).ok().expect("dual fetch");
            assert_eq!(snap.tokens.map(|t| t.map(DiagToken::clear_gen)), [Some(2), Some(5)]);
            assert_eq!(snap.text, "# ibus\nibus-line\n# socket\nsock-line\n");
            assert_eq!(verify_diag_unchanged_with(Some(rt.as_os_str()), euid(), &snap.tokens), Ok(true));
            h0.join().unwrap();
            h1.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Live engine returning empty -> Err(DiagError::Empty).
        {
            let rt = scratch("all-empty");
            let h = spawn_mock_n(
                bind_mock(&rt, "engine.sock"),
                vec![DiagMock::Ok { clear_gen: 0, empty: true, text: Vec::new() }],
            );
            assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::Empty));
            h.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Valid sock 0 + symlink sock 1 -> Err(DiagError::UnsafeRuntime) (SEC-03 short-circuit).
        {
            let rt = scratch("sym-short");
            let h0 = spawn_mock_n(
                bind_mock(&rt, "ibus.sock"),
                vec![DiagMock::Ok { clear_gen: 1, empty: false, text: w("ok\n") }],
            );
            let target = rt.join("t");
            std::fs::write(&target, b"x").unwrap();
            std::os::unix::fs::symlink(&target, rt.join("bopomola/engine.sock")).unwrap();
            assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::UnsafeRuntime));
            h0.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }

        // Valid sock 0 + bad-seq sock 1 -> Err(DiagError::Protocol) (SEC-03 short-circuit).
        {
            let rt = scratch("seq-short");
            let h0 = spawn_mock_n(
                bind_mock(&rt, "ibus.sock"),
                vec![DiagMock::Ok { clear_gen: 1, empty: false, text: w("ok\n") }],
            );
            let h1 = spawn_mock_n(bind_mock(&rt, "engine.sock"), vec![DiagMock::BadDiagSeq]);
            assert_eq!(fetch_diag_with(Some(rt.as_os_str()), euid()).err(), Some(DiagError::Protocol));
            h0.join().unwrap();
            h1.join().unwrap();
            std::fs::remove_dir_all(&rt).unwrap();
        }
    }
}
