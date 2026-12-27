//! The addon's client against fake engines on a real Unix socket (LINUX-C5 §3, the fcitx5-stability and pass-through checks
//! that need no fcitx5): a server that closes before the key, one that never answers (a stopped engine), `NotReady`, a missing
//! socket (start the engine, reap it, no zombie, only the allowed environment), and the messages a normal key sends.

#![cfg(unix)]

use bopomola_fcitx5_client::addon::{self, Client, Ctx};
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Out, ServerMsg};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const H_SYM: u32 = b'h' as u32;
/// X keycode of KEY_H (evdev 35 + 8).
const H_CODE: u32 = 43;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bpm-cl-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    d
}

fn read_frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut h = [0u8; 4];
    s.read_exact(&mut h).ok()?;
    let n = proto::frame_len(h)?;
    let mut f = vec![0u8; n];
    f[..4].copy_from_slice(&h);
    s.read_exact(&mut f[4..]).ok()?;
    Some(f)
}

fn send(s: &mut UnixStream, seq: u64, m: &ServerMsg) {
    s.write_all(&proto::encode_server(seq, m).unwrap()).unwrap();
}

fn welcome(s: &mut UnixStream) -> Option<()> {
    let (seq, m) = proto::decode_client(&read_frame(s)?)?;
    assert!(matches!(m, ClientMsg::Hello { ref app_id, .. } if app_id.is_empty()), "Hello first, with no app");
    send(s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: ClientConfig::default() });
    Some(())
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn out_with(preedit: &str) -> Out {
    let preedit = w(preedit);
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
        cursor_utf16: preedit.len() as u32,
        preedit,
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

fn client(sock: &Path) -> Client {
    Client::new(Some(sock.to_path_buf()), PathBuf::from("/nonexistent/bopomola-engine"), false)
}

#[test]
fn a_normal_key_names_the_app_then_types_and_release_follows() {
    types_and_releases("normal", b"kate", true);
}

#[test]
fn an_app_with_a_malformed_name_types_but_never_learns() {
    types_and_releases("malformed", b"kate\n", false);
}

/// Two keys, the second in a `Sensitive` field of `kate`, and a release; `learns`: whether the first one may. The app is named
/// once: `program` is `kate` too once cleaned.
fn types_and_releases(tag: &str, program: &[u8], learns: bool) {
    let d = tmp(tag);
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let mut seen = Vec::new();
        loop {
            let Some(f) = read_frame(&mut s) else { break };
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::SetApp { ctx, app_id } => seen.push(format!("app {ctx} {}", String::from_utf16(&app_id).unwrap())),
                ClientMsg::Key { ctx, key, allow_learning, left_context } => {
                    seen.push(format!("key {ctx} {} {allow_learning} {}", char::from_u32(key.ch).unwrap(), left_context.len()));
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                }
                ClientMsg::Release { ctx } => {
                    seen.push(format!("release {ctx}"));
                    break;
                }
                _ => seen.push("other".into()),
            }
        }
        seen
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, program);
    assert_eq!(flags & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&o.unwrap().preedit).unwrap(), "ㄘ");
    assert!(x.composing());
    // A Sensitive field: the next key may not learn.
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, addon::CAP_SENSITIVE, b"kate");
    assert!(flags & addon::EAT != 0);
    c.release(&mut x);
    let seen = server.join().unwrap();
    assert_eq!(seen, vec![format!("app {} kate", x.id), format!("key {} h {learns} 0", x.id), format!("key {} h false 0", x.id), format!("release {}", x.id)]);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_sensitive_field_marks_only_a_composition_open_while_focus_passes_through() {
    let d = tmp("passing");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let mut seen = Vec::new();
        loop {
            let Some(f) = read_frame(&mut s) else { break };
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::SetApp { .. } => {}
                ClientMsg::Key { allow_learning, .. } => {
                    seen.push(allow_learning);
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                }
                ClientMsg::Release { .. } => break,
                _ => panic!("unexpected message"),
            }
        }
        seen
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    // (a) Focus passes through a Sensitive field with no composition open: the next composition may learn.
    assert_eq!(c.update(&mut x, addon::CAP_SENSITIVE, b"kate"), addon::PASS);
    assert_eq!(c.update(&mut x, 0, b"kate"), addon::PASS);
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(x.composing());
    // (b) The field turns Sensitive while this composition is open and Normal again before its next key: that key may not learn.
    assert_eq!(c.update(&mut x, addon::CAP_SENSITIVE, b"kate"), addon::PASS);
    assert_eq!(c.update(&mut x, 0, b"kate"), addon::PASS);
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    c.release(&mut x);
    assert_eq!(server.join().unwrap(), vec![true, false]);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_server_closing_before_the_key_passes_it_through() {
    let d = tmp("closed");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        // Read the first key and answer it, then close: the next write meets a closed peer.
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let _ = proto::decode_client(&read_frame(&mut s).unwrap());
        send(&mut s, seq + 1, &ServerMsg::Out(out_with("ㄘ")));
        drop(s);
        drop(l);
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(flags & addon::EAT != 0);
    server.join().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let t0 = Instant::now();
    let (flags, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    // Composing when the engine went away: the composition ends (its text stays), the key goes on.
    assert_eq!(flags & addon::EAT, 0);
    assert!(flags & addon::END != 0 && o.is_none());
    assert!(t0.elapsed() < Duration::from_millis(600));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_stopped_engine_costs_at_most_500_ms_a_key_then_the_breaker_opens() {
    let d = tmp("stopped");
    let sock = d.join("engine.sock");
    // Bound and listening but never accepting: the connect lands in the backlog, the Hello is never answered.
    let _l = UnixListener::bind(&sock).unwrap();
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    for _ in 0..2 {
        let t0 = Instant::now();
        let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
        let took = t0.elapsed();
        assert_eq!(flags & addon::EAT, 0);
        assert!(took >= Duration::from_millis(450) && took < Duration::from_millis(650), "{took:?}");
    }
    // Two timeouts in a row: the breaker passes keys at once for 10 s.
    assert!(c.blocked());
    let t0 = Instant::now();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(flags, addon::PASS);
    assert!(t0.elapsed() < Duration::from_millis(50));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn not_ready_passes_the_key_and_keeps_no_connection() {
    let d = tmp("notready");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        send(&mut s, seq, &ServerMsg::NotReady);
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(flags & addon::EAT, 0);
    assert!(!c.connected() && !c.blocked());
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// Answers one Hello with `Refuse { reason }` and closes, as an engine that does not speak this client's protocol does.
fn refuse_one(l: &UnixListener, reason: u32) {
    refuse_one_as(l, reason, proto::PROTO, || ());
}

/// `refuse_one` by an engine of protocol `version`; `first` runs between the connect and the answer.
fn refuse_one_as(l: &UnixListener, reason: u32, version: u16, first: impl FnOnce()) {
    let (mut s, _) = l.accept().unwrap();
    let (seq, m) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
    assert!(matches!(m, ClientMsg::Hello { .. }));
    first();
    let mut f = proto::encode_server(seq, &ServerMsg::Refuse { reason }).unwrap();
    f[4..6].copy_from_slice(&version.to_le_bytes());
    s.write_all(&f).unwrap();
}

fn chmod(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// An upgrade leaves the engine of the old package running, and fcitx5 is restarted onto it. An engine restarts its idle clock at
/// every connection, so the keys typed meanwhile must not connect again, or it would never end; once it has gone, the client
/// types with the engine of the new package without another restart of fcitx5.
#[test]
fn an_engine_of_another_protocol_is_left_alone_until_its_socket_goes() {
    let d = tmp("refuse-proto");
    let sock = d.join("engine.sock");
    let old = UnixListener::bind(&sock).unwrap();
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let old = std::thread::spawn(move || {
        refuse_one(&old, proto::REFUSE_PROTO);
        old
    });
    assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0 & addon::EAT, 0, "the refused key passes through");
    let old = old.join().unwrap();
    old.set_nonblocking(true).unwrap();
    for _ in 0..20 {
        assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0, addon::PASS);
    }
    assert!(c.blocked() && !c.connected());
    assert!(old.accept().is_err(), "no key connected to the refusing engine again");

    // The old engine ends when idle: it removes its socket. The listener stays open to the end of the test: on ext4 the next socket would else get
    // its inode, and within one clock tick its change time too, and the two would be one file to the client. Engines do not follow each other that fast.
    std::fs::remove_file(&sock).unwrap();
    assert!(!c.blocked(), "the refusing engine is gone");
    assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0 & addon::EAT, 0, "no engine yet: the key passes through");

    // The engine of the new package.
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if matches!(m, ClientMsg::Key { .. }) {
                send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
            }
        }
    });
    let (flags, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(flags & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY, "typing works again");
    assert_eq!(String::from_utf16(&o.unwrap().preedit).unwrap(), "ㄘ");
    assert!(c.connected() && !c.blocked() && x.composing());
    drop((c, old));
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// The socket may be replaced between two keys: the new one is tried at the next key, and a second refusal is held against it alone.
#[test]
fn a_replaced_socket_is_tried_at_once_and_may_refuse_again() {
    let d = tmp("refuse-twice");
    let sock = d.join("engine.sock");
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let mut kept = Vec::new();
    for round in 0..3 {
        // The replaced listener stays open, so its inode is not given to the next one.
        let _ = std::fs::remove_file(&sock);
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            refuse_one(&l, proto::REFUSE_PROTO);
            l
        });
        assert!(!c.blocked(), "round {round}: a new socket");
        assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0 & addon::EAT, 0);
        assert!(c.blocked(), "round {round}: refused");
        kept.push(server.join().unwrap());
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// An engine of an older protocol is told to end by taking its socket file away (it looks every 30 s); its lock stays, and the next key starts
/// the installed engine. One of the same or a newer protocol keeps its socket.
#[test]
fn only_an_older_engine_loses_its_socket_and_never_its_lock() {
    for (version, goes) in [(12, true), (proto::PROTO - 1, true), (proto::PROTO, false), (proto::PROTO + 1, false)] {
        let d = tmp(&format!("older-{version}"));
        chmod(&d, 0o700);
        let (sock, lock, fake) = (d.join("engine.sock"), d.join("engine.sock.lock"), d.join("fake-engine"));
        std::fs::write(&lock, "").unwrap();
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(&fake, 0o755);
        let l = UnixListener::bind(&sock).unwrap();
        let mut c = Client::new(Some(sock.clone()), fake, true);
        let mut x = c.new_ctx();
        let server = std::thread::spawn(move || {
            refuse_one_as(&l, proto::REFUSE_PROTO, version, || ());
            l
        });
        assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0 & addon::EAT, 0, "the refused key passes through");
        let _still_listening = server.join().unwrap();
        assert_eq!(!sock.exists(), goes, "protocol {version}");
        assert_eq!(!c.blocked(), goes, "protocol {version}");
        assert!(lock.exists());
        let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert_eq!(flags & addon::REAP != 0, goes, "protocol {version}: the next key starts the installed engine");
        let deadline = Instant::now() + Duration::from_secs(3);
        while c.reap() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// An installed engine older than the addon (a downgrade, fcitx5 not restarted) comes back older every time: its socket goes once, then the
/// client waits. After a welcome an older engine may lose its socket again.
#[test]
fn an_installed_engine_that_is_older_is_ended_once() {
    let d = tmp("older-installed");
    chmod(&d, 0o700);
    let (sock, fake) = (d.join("engine.sock"), d.join("fake-engine"));
    std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
    chmod(&fake, 0o755);
    let mut c = Client::new(Some(sock.clone()), fake, true);
    let mut x = c.new_ctx();
    let mut kept = Vec::new(); // every listener stays open, so no socket gets the inode of one before it
    let mut older = |c: &mut Client, x: &mut _| {
        let _ = std::fs::remove_file(&sock);
        let l = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            refuse_one_as(&l, proto::REFUSE_PROTO, proto::PROTO - 1, || ());
            l
        });
        c.key(x, H_SYM, H_CODE, 0, false, 0, b"kate");
        kept.push(server.join().unwrap());
        sock.exists()
    };
    assert!(!older(&mut c, &mut x), "the first is ended");
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate"); // finds no engine and starts one, which is as old
    assert!(older(&mut c, &mut x) && c.blocked(), "the second is waited for");
    // An engine of this protocol welcomes the client and goes; then an older one is ended again.
    std::fs::remove_file(&sock).unwrap();
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).expect("Hello");
        l
    });
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    let _welcomed = server.join().unwrap();
    assert!(!older(&mut c, &mut x), "ended again after a welcome");
    std::fs::remove_dir_all(&d).unwrap();
}

/// When the older engine's socket cannot be taken away for certain, the client waits for that engine without connecting, as for any other
/// protocol: here the folder is open to others.
#[test]
fn an_older_engine_in_a_folder_open_to_others_is_waited_for() {
    let d = tmp("older-open-folder");
    chmod(&d, 0o755);
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let server = std::thread::spawn(move || {
        refuse_one_as(&l, proto::REFUSE_PROTO, proto::PROTO - 1, || ());
        l
    });
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    let l = server.join().unwrap();
    l.set_nonblocking(true).unwrap();
    assert!(sock.exists() && c.blocked());
    assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0, addon::PASS);
    assert!(l.accept().is_err(), "not connected to again");
    std::fs::remove_dir_all(&d).unwrap();
}

/// The old engine ends and another binds while the refusal is on its way: the new engine's socket is not the one that was refused.
#[test]
fn a_socket_bound_during_the_refusal_is_not_removed() {
    let d = tmp("older-replaced");
    chmod(&d, 0o700);
    let sock = d.join("engine.sock");
    let old = UnixListener::bind(&sock).unwrap();
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let path = sock.clone();
    let server = std::thread::spawn(move || {
        let mut new = None;
        refuse_one_as(&old, proto::REFUSE_PROTO, proto::PROTO - 1, || {
            std::fs::remove_file(&path).unwrap();
            new = Some(UnixListener::bind(&path).unwrap());
        });
        (old, new)
    });
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    let _listeners = server.join().unwrap();
    assert!(sock.exists() && !c.blocked(), "the new engine is there and tried at the next key");
    std::fs::remove_dir_all(&d).unwrap();
}

/// `remove_socket` takes one named socket and nothing else.
#[test]
fn remove_socket_leaves_everything_it_cannot_be_sure_of() {
    use bopomola_fcitx5_client::sys;
    let d = tmp("remove-socket");
    chmod(&d, 0o700);
    let (sock, other, file, link) = (d.join("engine.sock"), d.join("other.sock"), d.join("file"), d.join("link"));
    let _l = UnixListener::bind(&sock).unwrap();
    let _o = UnixListener::bind(&other).unwrap();
    std::fs::write(&file, "x").unwrap();
    std::os::unix::fs::symlink(&sock, &link).unwrap();
    let id = sys::sock_id(&sock).unwrap();
    assert!(!sys::remove_socket(&other, id), "another socket");
    assert!(!sys::remove_socket(&file, sys::sock_id(&file).unwrap()), "not a socket");
    assert!(!sys::remove_socket(&link, id) && !sys::remove_socket(&link, sys::sock_id(&link).unwrap()), "a symbolic link");
    assert!(!sys::remove_socket(&d.join("none"), id), "no file");
    let by_link = d.with_extension("link");
    let _ = std::fs::remove_file(&by_link);
    std::os::unix::fs::symlink(&d, &by_link).unwrap();
    assert!(!sys::remove_socket(&by_link.join("engine.sock"), id), "the folder is a symbolic link");
    std::fs::remove_file(&by_link).unwrap();
    chmod(&d, 0o710);
    assert!(!sys::remove_socket(&sock, id), "a folder open to the group");
    chmod(&d, 0o700);
    assert!(sock.exists() && other.exists() && file.exists());
    assert!(sys::remove_socket(&sock, id) && !sock.exists() && other.exists());
    std::fs::remove_dir_all(&d).unwrap();
}

/// The other refusals keep their rules: `REFUSE_CLIENT` is a cool-down of time whatever socket is there, a connection limit or an unknown code
/// passes one key and the next connects again.
#[test]
fn the_other_refusals_do_not_depend_on_the_socket() {
    for (reason, blocks) in [(proto::REFUSE_CLIENT, true), (proto::REFUSE_LIMIT, false), (99, false)] {
        let d = tmp(&format!("refuse-{reason}"));
        let sock = d.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let mut c = client(&sock);
        let mut x = c.new_ctx();
        let server = std::thread::spawn(move || {
            refuse_one(&l, reason);
            l
        });
        assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0 & addon::EAT, 0);
        let _l = server.join().unwrap();
        assert_eq!(c.blocked(), blocks, "Refuse {reason}");
        std::fs::remove_file(&sock).unwrap();
        assert_eq!(c.blocked(), blocks, "Refuse {reason}, the socket gone");
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[test]
fn a_password_field_never_reaches_the_engine() {
    let d = tmp("password");
    let sock = d.join("engine.sock");
    // No server at all: a password key must not even try (no connect, no engine start).
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let t0 = Instant::now();
    assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, addon::CAP_PASSWORD, b"kate").0, addon::PASS);
    assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"KeePassXC").0, addon::PASS);
    assert!(c.child().is_none() && !c.connected() && t0.elapsed() < Duration::from_millis(50));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn no_spelling_of_a_password_manager_reaches_the_engine() {
    let d = tmp("managers");
    let sock = d.join("engine.sock");
    // A listener that is there but never answers: a key the gate lets through shows up as a connection.
    let l = UnixListener::bind(&sock).unwrap();
    l.set_nonblocking(true).unwrap();
    let asked = || l.accept().is_ok();
    for manager in ["KeePassXC", "org.keepassxc.KeePassXC.desktop", "1password.desktop", "com.bitwarden.desktop.desktop", "/usr/bin/keepassxc", "/usr/share/applications/1PASSWORD.DESKTOP"] {
        let mut c = client(&sock);
        let mut x = c.new_ctx();
        assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, 0, manager.as_bytes()).0, addon::PASS, "{manager}");
        assert!(!asked(), "{manager}");
    }
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(asked(), "an ordinary app's key does ask the engine");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_missing_engine_is_started_reaped_and_given_only_the_allowed_environment() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("spawn");
    let sock = d.join("engine.sock");
    let env_out = d.join("env.txt");
    let fake = d.join("fake-engine");
    std::fs::write(&fake, format!("#!/bin/sh\n/usr/bin/env > '{}'\necho \"$1\" >> '{}'\nexit 0\n", env_out.display(), env_out.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = Client::new(Some(sock.clone()), fake, true);
    let mut x = c.new_ctx();
    let t0 = Instant::now();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(flags & addon::EAT, 0, "the key passes through");
    assert!(flags & addon::REAP != 0, "an engine was started");
    assert!(t0.elapsed() < Duration::from_millis(500));
    let pid = c.child().expect("child pid");
    let deadline = Instant::now() + Duration::from_secs(3);
    while c.reap() {
        assert!(Instant::now() < deadline, "reap timer ran past its limit");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Reaped: not even a zombie answers kill(pid, 0).
    // SAFETY: signal 0 only checks existence; the pid was this test's own child.
    let gone = unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    assert!(gone, "no zombie left");
    // A second miss within 10 s does not start another.
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(flags & addon::REAP, 0);
    let text = std::fs::read_to_string(&env_out).unwrap();
    assert!(text.lines().last() == Some("--socket"), "argv[1] is --socket");
    // The shell adds PWD, SHLVL, OLDPWD and _ itself, and macOS adds __CF_USER_TEXT_ENCODING to every process.
    let added_below = ["PWD", "SHLVL", "OLDPWD", "_", "__CF_USER_TEXT_ENCODING"];
    for line in text.lines().filter(|l| l.contains('=')) {
        let name = line.split('=').next().unwrap();
        assert!(bopomola_fcitx5_client::sys::engine_env_allowed(name.as_bytes(), true) || added_below.contains(&name), "unexpected variable {name}");
    }
    assert!(!text.contains("PATH="), "no PATH");
    std::fs::remove_dir_all(&d).unwrap();
}

/// P1-2 of the security review: an engine whose listen backlog is full must not hold fcitx5 in `connect`. The backlog is
/// filled with non-blocking connects until the kernel refuses one; the client's connect then fails at once and the key passes.
/// The backlog is made short first: `UnixListener` asks for the system's limit, which can be beyond the limit on open files.
#[test]
fn a_full_backlog_passes_the_key_at_once() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let d = tmp("backlog");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    // SAFETY: a listening socket this test owns; listening again only changes the backlog.
    assert_eq!(unsafe { libc::listen(l.as_raw_fd(), 4) }, 0);
    // SAFETY: an all-zero sockaddr_un is valid; the path fits (checked below).
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = sock.as_os_str().to_str().unwrap().as_bytes();
    assert!(bytes.len() < addr.sun_path.len());
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (d, s) in addr.sun_path.iter_mut().zip(bytes) {
        *d = *s as libc::c_char;
    }
    let mut held: Vec<OwnedFd> = Vec::new();
    let mut full = false;
    for _ in 0..64 {
        // SAFETY: plain socket/fcntl/connect on descriptors this test owns.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            let owned = OwnedFd::from_raw_fd(fd);
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
            let rc = libc::connect(fd, (&addr as *const libc::sockaddr_un).cast(), std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t);
            if rc != 0 {
                let e = std::io::Error::last_os_error();
                // Linux and macOS.
                assert!(matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::ECONNREFUSED)), "{e}");
                full = true;
                break;
            }
            held.push(owned);
        }
    }
    assert!(full, "the backlog never filled: {} connections", held.len());
    // A `connect` that waits after all ends with the listener, so the test fails and does not hang.
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let listener = std::thread::spawn(move || {
        let _ = wait.recv_timeout(Duration::from_secs(5));
        drop(l);
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let t0 = Instant::now();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(flags & addon::EAT, 0);
    assert!(t0.elapsed() < Duration::from_millis(100), "{:?}", t0.elapsed());
    drop((done, held));
    listener.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// §7.4: an owed answer that arrives late is applied before the composition ends. The engine answers the owed key late (a
/// preedit and an open window) and then goes away, so the next key's write fails mid-composition (`END`). `END` must not
/// travel with that answer: the C++ side would commit the preedit shown before it and leave its window drawn. The answer's
/// preedit is committed with its commit, and nothing it drew is left.
#[test]
fn a_late_owed_answer_then_end_commits_the_answer_and_draws_nothing() {
    let d = tmp("owedend");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (gone_tx, gone_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let _ = read_frame(&mut s).unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        rx.recv().unwrap();
        let mut late = out_with("ㄘㄜ");
        late.commit = w("前");
        late.candidates = vec![w("測"), w("側")];
        late.candidate_selected = 0;
        late.candidate_total = 2;
        send(&mut s, seq, &ServerMsg::Out(late));
        drop(s);
        drop(l);
        gone_tx.send(()).unwrap();
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(flags & addon::POLL != 0, "owed");
    tx.send(()).unwrap();
    gone_rx.recv().unwrap();
    server.join().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let (flags, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    let o = o.expect("the late answer is applied");
    assert_eq!(flags & addon::END, 0, "END never comes with an answer");
    assert!(flags & addon::APPLY != 0);
    assert_eq!(String::from_utf16(&o.commit).unwrap(), "前ㄘㄜ", "the answer's commit, then its preedit");
    assert!(o.preedit.is_empty() && o.candidates.is_empty() && o.candidate_selected < 0, "nothing the answer drew stays");
    assert!(!x.composing());
    std::fs::remove_dir_all(&d).unwrap();
}

/// §7.6: a connection made again inside one key (`RetryReconnect` after the old one turned out closed) hears the context's
/// app before the key, so the key is decoded with the right profile.
#[test]
fn a_reconnect_inside_a_key_names_the_app_before_the_key() {
    let d = tmp("reconnapp");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let (gone_tx, gone_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let _ = read_frame(&mut s).unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        // Nothing composing after this key: the next key's failed write reconnects instead of passing.
        send(&mut s, seq, &ServerMsg::Out(out_with("")));
        drop(s);
        gone_tx.send(()).unwrap();
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let mut seen = Vec::new();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::SetApp { app_id, .. } => seen.push(format!("app {}", String::from_utf16(&app_id).unwrap())),
                ClientMsg::Key { .. } => {
                    seen.push("key".into());
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                    break;
                }
                _ => seen.push("other".into()),
            }
        }
        seen
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"org.telegram.desktop");
    assert!(flags & addon::EAT != 0 && !x.composing());
    gone_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let (flags, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"org.telegram.desktop");
    assert!(flags & addon::EAT != 0, "typed on the new connection");
    assert_eq!(String::from_utf16(&o.unwrap().preedit).unwrap(), "ㄘ");
    assert_eq!(server.join().unwrap(), vec!["app org.telegram.desktop".to_string(), "key".to_string()]);
    std::fs::remove_dir_all(&d).unwrap();
}

/// LINUX-C5 §2.2 item 5: into a password field while a key's answer is still owed, the answer is dropped (late, by seq) and
/// nothing lands in the field.
#[test]
fn an_owed_answer_never_lands_in_a_password_field() {
    let d = tmp("owedpw");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let _ = read_frame(&mut s).unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        rx.recv().unwrap();
        send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
        // The Release that followed the password switch.
        let mut seen_release = false;
        while let Some(f) = read_frame(&mut s) {
            if matches!(proto::decode_client(&f), Some((_, ClientMsg::Release { .. }))) {
                seen_release = true;
                break;
            }
        }
        seen_release
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(flags & addon::POLL != 0, "owed");
    assert_eq!(c.update(&mut x, addon::CAP_PASSWORD, b"kate"), addon::CLEAR);
    tx.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    for _ in 0..10 {
        let (_, o) = c.tick(&mut x);
        assert!(o.is_none(), "nothing applied in a password field");
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(c.key(&mut x, H_SYM, H_CODE, 0, false, addon::CAP_PASSWORD, b"kate").0, addon::PASS);
    drop(c);
    assert!(server.join().unwrap(), "Release sent");
    std::fs::remove_dir_all(&d).unwrap();
}

/// LINUX-C4C5 revision 3 (c): a mouse pick and a right-Shift toggle carry the gate sampled with them (§2.2 items 5, 6, 8). A
/// pick in a field that turned `Sensitive` with no capability event says `false`; one after a `Sensitive` event and back to
/// normal still says `false` (the composition is private for good); the next composition after the commit says `true`; the
/// same for `SetAscii`. Controls: a pick and a toggle in a composition that was never private say `true`.
#[test]
fn a_pick_and_a_toggle_carry_the_gate_sampled_with_them() {
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    let d = tmp("r3flag");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let config = ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config });
        let mut seen = Vec::new();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::Key { allow_learning, .. } => {
                    seen.push(format!("key {allow_learning}"));
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                }
                // A pick commits: the composition ends.
                ClientMsg::Pick { allow_learning, .. } => {
                    seen.push(format!("pick {allow_learning}"));
                    send(&mut s, seq, &ServerMsg::Out(Out { commit: w("測"), ..out_with("") }));
                }
                ClientMsg::SetAscii { allow_learning, .. } => {
                    seen.push(format!("ascii {allow_learning}"));
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                }
                ClientMsg::SetApp { .. } => {}
                _ => seen.push("other".into()),
            }
        }
        seen
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let type_h = |c: &mut Client, x: &mut addon::Ctx| {
        let (flags, _) = c.key(x, H_SYM, H_CODE, 0, false, 0, b"kate");
        assert!(flags & addon::EAT != 0 && x.composing());
    };
    let pick = |c: &mut Client, x: &mut addon::Ctx, caps: u64| {
        let (_, o) = c.pick(x, 1, caps, b"kate");
        assert_eq!(String::from_utf16(&o.unwrap().commit).unwrap(), "測");
        assert!(!x.composing());
    };
    let shift_tap = |c: &mut Client, x: &mut addon::Ctx, caps: u64| {
        let _ = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, false, caps, b"kate");
        let (flags, o) = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, true, caps, b"kate");
        assert!(flags & addon::MODE != 0 && o.is_some(), "the right Shift tap toggled and was sent");
    };
    // Control: a composition never private picks with `true`.
    type_h(&mut c, &mut x);
    pick(&mut c, &mut x, 0);
    // The field turned Sensitive with no capability event: the click itself carries the new flags.
    type_h(&mut c, &mut x);
    pick(&mut c, &mut x, addon::CAP_SENSITIVE);
    // A Sensitive event mid-composition, then back to normal before the click: still private.
    type_h(&mut c, &mut x);
    assert_eq!(c.update(&mut x, addon::CAP_SENSITIVE, b"kate"), addon::PASS);
    assert_eq!(c.update(&mut x, 0, b"kate"), addon::PASS);
    pick(&mut c, &mut x, 0);
    // The next composition after the commit starts clean.
    type_h(&mut c, &mut x);
    pick(&mut c, &mut x, 0);
    // SetAscii: control, no-event Sensitive at the toggle, sticky after an event (each on a context of its own: the toggle
    // keeps its 中／英 state per context).
    let mut y = c.new_ctx();
    type_h(&mut c, &mut y);
    shift_tap(&mut c, &mut y, 0);
    let mut z = c.new_ctx();
    type_h(&mut c, &mut z);
    shift_tap(&mut c, &mut z, addon::CAP_SENSITIVE);
    let mut v = c.new_ctx();
    type_h(&mut c, &mut v);
    assert_eq!(c.update(&mut v, addon::CAP_SENSITIVE, b"kate"), addon::PASS);
    assert_eq!(c.update(&mut v, 0, b"kate"), addon::PASS);
    shift_tap(&mut c, &mut v, 0);
    drop(c);
    let seen = server.join().unwrap();
    let expect = [
        "key true", "pick true", "key true", "pick false", "key true", "pick false", "key true", "pick true", "key true", "ascii true",
        "key true", "ascii false", "key true", "ascii false",
    ];
    assert_eq!(seen, expect);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A right Shift tap while a key is still owed: nothing is sent after the owed key (its answer would come first and read as malformed), the state
/// does not flip, and the answer still arrives. The tap after it toggles as usual.
#[test]
fn a_shift_tap_while_a_key_is_owed_does_nothing() {
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    let d = tmp("owedshift");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let config = ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config });
        let mut seen = Vec::new();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::Key { .. } => {
                    seen.push("key".to_string());
                    if seen.len() == 2 {
                        rx.recv().unwrap();
                    }
                    send(&mut s, seq, &ServerMsg::Out(out_with(if seen.len() == 1 { "ㄘ" } else { "ㄘㄜ" })));
                }
                ClientMsg::SetAscii { on, .. } => {
                    seen.push(format!("ascii {on}"));
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘㄜ")));
                }
                _ => {}
            }
        }
        seen
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let tap = |c: &mut Client, x: &mut addon::Ctx| {
        let _ = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
        c.key(x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate")
    };
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    let (flags, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(flags & addon::POLL != 0 && o.is_none(), "the second key is owed");
    let t0 = Instant::now();
    let (flags, o) = tap(&mut c, &mut x);
    assert_eq!(flags & (addon::MODE | addon::END), 0, "no toggle, and the composition goes on");
    assert!(o.is_none() && c.connected() && x.composing() && t0.elapsed() < Duration::from_millis(100));
    tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got = None;
    while Instant::now() < deadline && got.is_none() {
        std::thread::sleep(Duration::from_millis(30));
        got = c.tick(&mut x).1;
    }
    assert_eq!(String::from_utf16(&got.expect("the owed answer").preedit).unwrap(), "ㄘㄜ");
    let (flags, o) = tap(&mut c, &mut x);
    assert!(flags & addon::MODE != 0 && o.is_some(), "the next tap toggles");
    drop(c);
    assert_eq!(server.join().unwrap(), ["key", "key", "ascii true"]);
    std::fs::remove_dir_all(&d).unwrap();
}

/// What the engine answers to a toggle counts like its answer to a key: after a refusal the client leaves it alone for a while.
#[test]
fn a_toggle_the_engine_refuses_starts_the_cooldown() {
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    let d = tmp("toggle-refused");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let config = ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config });
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::Key { .. } => send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ"))),
                ClientMsg::SetAscii { .. } => {
                    send(&mut s, seq, &ServerMsg::Refuse { reason: proto::REFUSE_CLIENT });
                    return;
                }
                _ => {}
            }
        }
        panic!("no toggle came");
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(x.composing() && !c.blocked(), "premise");
    let _ = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
    let (flags, _) = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate");
    assert!(flags & addon::MODE != 0 && flags & addon::END != 0 && !c.connected());
    assert!(c.blocked(), "no new connection for a while");
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// A toggle without an answer is one of the two timeouts in a row that open the breaker.
#[test]
fn a_toggle_with_no_answer_counts_toward_the_breaker() {
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    let d = tmp("toggle-timeout");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let config = ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config });
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if matches!(m, ClientMsg::Key { .. }) {
                send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
            }
        }
        // Still listening, and answering nothing: the next connection lands in the backlog.
        l
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(x.composing() && !c.blocked(), "premise");
    let _ = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
    let (flags, _) = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate");
    assert!(flags & addon::MODE != 0 && flags & addon::END != 0 && !c.connected() && !c.blocked(), "one timeout");
    let _l = server.join().unwrap();
    // Back to Zhuyin, so that the next key asks the engine again.
    let _ = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
    let _ = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate");
    let _ = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(c.blocked(), "the second one in a row");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn cjk_spacing_disabled_leaves_commits_and_english_keys_verbatim() {
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    let d = tmp("cjkoff");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let cfg = ClientConfig { cjk_spacing: false, shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if matches!(m, ClientMsg::Key { .. }) {
                send(&mut s, seq, &ServerMsg::Out(Out { commit: w("我用GPT寫"), ..out_with("") }));
            }
        }
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");
    let (_, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o.unwrap().commit).unwrap(), "我用GPT寫");
    // Right-Shift to English -> 'a' passes through without synthetic space.
    let _ = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
    let (fm, _) = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate");
    assert!(fm & addon::MODE != 0 && x.ascii());
    let (fa, oa) = c.key(&mut x, b'a' as u32, 30 + 8, 0, false, 0, b"kate");
    assert_eq!(fa, addon::PASS);
    assert!(oa.is_none());
    drop(c);
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn cjk_spacing_enabled_covers_kate_english_exclusions_privacy_and_resets() {
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    const A_KEY: (u32, u32) = (b'a' as u32, 30 + 8);
    const B_KEY: (u32, u32) = (b'b' as u32, 48 + 8);
    const SPACE_KEY: (u32, u32) = (0x0020, 57 + 8);
    const LEFT_KEY: (u32, u32) = (0xff51, 105 + 8);

    let d = tmp("cjkon");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        let cfg = ClientConfig { cjk_spacing: true, shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        let mut step = 0u32;
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if matches!(m, ClientMsg::Key { .. }) {
                step += 1;
                let out = match step {
                    // 1: mixed commit
                    1 => Out { commit: w("我用GPT寫"), ..out_with("") },
                    // 2: cross-commit after Han -> " GPT"
                    2 => Out { commit: w("GPT"), ..out_with("") },
                    // 3: cross-commit after Ascii -> " 中文"
                    3 => Out { commit: w("中文"), ..out_with("") },
                    // 4: commit after Shift-tap + 'a'(" a") + 'b'(pass) + Shift-tap -> " 測試"
                    4 => Out { commit: w("測試"), ..out_with("") },
                    // 5: commit after English Space -> "測試" (no double space)
                    5 => Out { commit: w("測試"), ..out_with("") },
                    // 6: commit after English Left arrow -> "測試" (invalidated)
                    6 => Out { commit: w("測試"), ..out_with("") },
                    // 7: fresh window took_over composing key (empty commit)
                    7 => Out { took_over: true, ..out_with("ㄘ") },
                    // 8: fresh window Enter commits "測試" -> " 測試"
                    8 => Out { commit: w("測試"), ..out_with("") },
                    // 9..=11: excluded apps (konsole, code, app.devsuite.ptyxis)
                    9..=11 => Out { commit: w("我用GPT寫"), ..out_with("") },
                    // 12: empty program commit -> spaced "我用 GPT 寫"
                    12 => Out { commit: w("我用GPT寫"), ..out_with("") },
                    // 13: empty program commit after English 'a' (which reset to Unknown) -> "測試" (no leading space)
                    13 => Out { commit: w("測試"), ..out_with("") },
                    // 14: CAP_SENSITIVE commit -> verbatim "我用GPT寫"
                    14 => Out { commit: w("我用GPT寫"), ..out_with("") },
                    // 15: Normal commit after PrivateOnly English 'a' -> "測試" (no cross-privacy leak)
                    15 => Out { commit: w("測試"), ..out_with("") },
                    // 16: sticky private: start composing under CAP_SENSITIVE
                    16 => out_with("測"),
                    // 17: sticky private: return to Normal, commit "我用GPT寫" -> verbatim
                    17 => Out { commit: w("我用GPT寫"), ..out_with("") },
                    // 18: commit "測試" before focus_in reset
                    18 => Out { commit: w("測試"), ..out_with("") },
                    // 19: commit "GPT" after focus_in reset -> "GPT" (no leading space)
                    19 => Out { commit: w("GPT"), ..out_with("") },
                    // 20: commit "測試" before release reset
                    20 => Out { commit: w("測試"), ..out_with("") },
                    // 21: commit "GPT" after release reset -> "GPT" (no leading space)
                    _ => Out { commit: w("GPT"), ..out_with("") },
                };
                send(&mut s, seq, &ServerMsg::Out(out));
            }
        }
    });

    let shift_tap = |c: &mut Client, x: &mut addon::Ctx, caps: u64, prog: &[u8]| {
        let _ = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, false, caps, prog);
        let (f, _) = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, true, caps, prog);
        assert!(f & addon::MODE != 0);
    };

    let mut c = client(&sock);
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");

    // 1-3: Mixed-English & bidirectional cross-commit spacing in kate.
    let (_, o1) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o1.unwrap().commit).unwrap(), "我用 GPT 寫");
    let (_, o2) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o2.unwrap().commit).unwrap(), " GPT");
    let (_, o3) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o3.unwrap().commit).unwrap(), " 中文");

    // 4: Shift-tap -> 'a' commits " a" (EAT|APPLY) -> 'b' passes -> Shift-tap -> Chinese commits " 測試".
    shift_tap(&mut c, &mut x, 0, b"kate");
    assert!(x.ascii());
    let (fa, oa) = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fa & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&oa.unwrap().commit).unwrap(), " a");
    let (fb, ob) = c.key(&mut x, B_KEY.0, B_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fb, addon::PASS);
    assert!(ob.is_none());
    shift_tap(&mut c, &mut x, 0, b"kate");
    assert!(!x.ascii());
    let (_, o4) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o4.unwrap().commit).unwrap(), " 測試");

    // 5: Space in English mode prevents double space.
    shift_tap(&mut c, &mut x, 0, b"kate");
    let (fa2, oa2) = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fa2 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&oa2.unwrap().commit).unwrap(), " a");
    let (fsp, osp) = c.key(&mut x, SPACE_KEY.0, SPACE_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fsp, addon::PASS);
    assert!(osp.is_none());
    shift_tap(&mut c, &mut x, 0, b"kate");
    let (_, o5) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o5.unwrap().commit).unwrap(), "測試");

    // 6: Arrow key invalidation in English mode.
    shift_tap(&mut c, &mut x, 0, b"kate");
    let _ = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    let (fleft, oleft) = c.key(&mut x, LEFT_KEY.0, LEFT_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fleft, addon::PASS);
    assert!(oleft.is_none());
    shift_tap(&mut c, &mut x, 0, b"kate");
    let (_, o6) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o6.unwrap().commit).unwrap(), "測試");

    // 7-8: Fresh window English -> Chinese took_over preserves Ascii and spaces commit.
    let mut fresh = c.new_ctx();
    c.focus_in(&mut fresh, b"kate");
    shift_tap(&mut c, &mut fresh, 0, b"kate");
    let (ffa, ofa) = c.key(&mut fresh, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(ffa, addon::PASS);
    assert!(ofa.is_none());
    shift_tap(&mut c, &mut fresh, 0, b"kate");
    let (_, o7) = c.key(&mut fresh, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(o7.unwrap().took_over);
    let (_, o8) = c.key(&mut fresh, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o8.unwrap().commit).unwrap(), " 測試");

    // 9-11: Excluded apps (konsole, code, Flatpak app.devsuite.ptyxis) suppress commit & ascii spacing.
    for app in [&b"konsole"[..], &b"code"[..], &b"app.devsuite.ptyxis"[..]] {
        let mut ex = c.new_ctx();
        c.focus_in(&mut ex, app);
        let (_, oe) = c.key(&mut ex, H_SYM, H_CODE, 0, false, 0, app);
        assert_eq!(String::from_utf16(&oe.unwrap().commit).unwrap(), "我用GPT寫");
        shift_tap(&mut c, &mut ex, 0, app);
        let (fe, oea) = c.key(&mut ex, A_KEY.0, A_KEY.1, 0, false, 0, app);
        assert_eq!(fe, addon::PASS);
        assert!(oea.is_none());
    }

    // 12-13: Empty program allows commit spacing, but English passthrough resets to Unknown and does not inject.
    let mut emp = c.new_ctx();
    c.focus_in(&mut emp, b"");
    let (_, o12) = c.key(&mut emp, H_SYM, H_CODE, 0, false, 0, b"");
    assert_eq!(String::from_utf16(&o12.unwrap().commit).unwrap(), "我用 GPT 寫");
    shift_tap(&mut c, &mut emp, 0, b"");
    let (femp, oemp) = c.key(&mut emp, A_KEY.0, A_KEY.1, 0, false, 0, b"");
    assert_eq!(femp, addon::PASS);
    assert!(oemp.is_none());
    shift_tap(&mut c, &mut emp, 0, b"");
    let (_, o13) = c.key(&mut emp, H_SYM, H_CODE, 0, false, 0, b"");
    assert_eq!(String::from_utf16(&o13.unwrap().commit).unwrap(), "測試");

    // 14-17: CAP_SENSITIVE suppression, PrivateOnly -> Normal no-leak, and sticky private blocked.
    let mut priv_ctx = c.new_ctx();
    c.focus_in(&mut priv_ctx, b"kate");
    let (_, o14) = c.key(&mut priv_ctx, H_SYM, H_CODE, 0, false, addon::CAP_SENSITIVE, b"kate");
    assert_eq!(String::from_utf16(&o14.unwrap().commit).unwrap(), "我用GPT寫");
    shift_tap(&mut c, &mut priv_ctx, addon::CAP_SENSITIVE, b"kate");
    let (fp, op) = c.key(&mut priv_ctx, A_KEY.0, A_KEY.1, 0, false, addon::CAP_SENSITIVE, b"kate");
    assert_eq!(fp, addon::PASS);
    assert!(op.is_none());
    // Return to Normal & Chinese: no leading space from private 'a'.
    shift_tap(&mut c, &mut priv_ctx, 0, b"kate");
    let (_, o15) = c.key(&mut priv_ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o15.unwrap().commit).unwrap(), "測試");
    // Sticky private: compose under CAP_SENSITIVE, return to Normal, commit must stay verbatim.
    let (_, _) = c.key(&mut priv_ctx, H_SYM, H_CODE, 0, false, addon::CAP_SENSITIVE, b"kate");
    let (_, o17) = c.key(&mut priv_ctx, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o17.unwrap().commit).unwrap(), "我用GPT寫");

    // 18-21: focus_in and release reset last_char_kind.
    let (_, o18) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o18.unwrap().commit).unwrap(), "測試");
    c.focus_in(&mut x, b"kate");
    let (_, o19) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o19.unwrap().commit).unwrap(), "GPT");
    let (_, o20) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o20.unwrap().commit).unwrap(), " 測試");
    c.release(&mut x);
    let (_, o21) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o21.unwrap().commit).unwrap(), "GPT");

    drop(c);
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn ctrl_punct_and_space_behavior_forwarding() {
    const SHIFT: u32 = 1 << 0;
    const CAPS: u32 = 1 << 1;
    const CTRL: u32 = 1 << 2;
    const COMMA: (u32, u32) = (b',' as u32, 51 + 8);
    const SEMI: (u32, u32) = (b';' as u32, 39 + 8);
    const COLON: (u32, u32) = (b':' as u32, 39 + 8);
    const RETURN: (u32, u32) = (0xff0d, 28 + 8);
    const SPACE: (u32, u32) = (0x0020, 57 + 8);

    let d = tmp("ctrlpunct");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, m) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        assert!(matches!(m, ClientMsg::Hello { .. }));
        let cfg = ClientConfig { ctrl_punct: true, ctrl_punct_mode: 1, space_behavior: 1, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        let mut seen: Vec<(u32, u32, u32)> = Vec::new();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if let ClientMsg::Key { key, .. } = m {
                seen.push((key.kind, key.ch, key.modifiers));
                let out = match seen.len() {
                    // 1: idle Ctrl+, -> preedit "，"
                    1 => out_with("，"),
                    // 2: Return -> commit "，"
                    2 => Out { commit: w("，"), ..out_with("") },
                    // 3: idle Ctrl+Shift+; -> preedit "："
                    3 => out_with("："),
                    // 4: Return -> commit "："
                    4 => Out { commit: w("："), ..out_with("") },
                    // 5: 'h' -> composing "測"
                    5 => out_with("測"),
                    // 6: mid-composition Ctrl+; -> preedit "測；"
                    6 => out_with("測；"),
                    // 7: plain Space under SpaceBehavior=1 -> commit "測； "
                    _ => Out { commit: w("測； "), ..out_with("") },
                };
                send(&mut s, seq, &ServerMsg::Out(out));
            }
        }
        seen
    });

    let mut c = client(&sock);
    let mut x = c.new_ctx();

    // Idle plain Ctrl+; and CapsLock + Ctrl+; pass through locally without connecting.
    for st in [CTRL, CTRL | CAPS] {
        let (f, o) = c.key(&mut x, SEMI.0, SEMI.1, st, false, 0, b"kate");
        assert_eq!(f, addon::PASS);
        assert!(o.is_none());
        assert!(!c.connected());
    }

    // Idle Ctrl+, connects and reaches the engine; Return commits "，".
    let (f1, o1) = c.key(&mut x, COMMA.0, COMMA.1, CTRL, false, 0, b"kate");
    assert_eq!(f1 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&o1.unwrap().preedit).unwrap(), "，");
    assert!(x.composing());
    let (_, o2) = c.key(&mut x, RETURN.0, RETURN.1, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o2.unwrap().commit).unwrap(), "，");
    assert!(!x.composing());

    // Connected and idle: plain Ctrl+; and CapsLock + Ctrl+; still pass through locally.
    for st in [CTRL, CTRL | CAPS] {
        let (f, o) = c.key(&mut x, SEMI.0, SEMI.1, st, false, 0, b"kate");
        assert_eq!(f, addon::PASS);
        assert!(o.is_none());
    }

    // Idle Ctrl+Shift+; forwards to the engine; Return commits "：".
    let (f3, o3) = c.key(&mut x, COLON.0, COLON.1, CTRL | SHIFT, false, 0, b"kate");
    assert_eq!(f3 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&o3.unwrap().preedit).unwrap(), "：");
    let (_, o4) = c.key(&mut x, RETURN.0, RETURN.1, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o4.unwrap().commit).unwrap(), "：");
    assert!(!x.composing());

    // Mid-composition Ctrl+; and plain Space both forward cleanly to the engine.
    let (f5, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert_eq!(f5 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert!(x.composing());
    let (f6, o6) = c.key(&mut x, SEMI.0, SEMI.1, CTRL, false, 0, b"kate");
    assert_eq!(f6 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&o6.unwrap().preedit).unwrap(), "測；");
    let (f7, o7) = c.key(&mut x, SPACE.0, SPACE.1, 0, false, 0, b"kate");
    assert_eq!(f7 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&o7.unwrap().commit).unwrap(), "測； ");
    assert!(!x.composing());

    drop(c);
    let seen = server.join().unwrap();
    assert_eq!(
        seen,
        vec![
            (1, u32::from(','), 2),
            (3, 0, 0),
            (1, u32::from(';'), 2 | 1),
            (3, 0, 0),
            (1, u32::from('h'), 0),
            (1, u32::from(';'), 2),
            (2, 0, 0),
        ]
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn simplified_output_config_sync_toggle_persistence_and_password_gate() {
    use std::os::unix::fs::PermissionsExt;

    let d = tmp("simplified");
    let xdg = d.join("xdg");
    std::fs::create_dir_all(&xdg).unwrap();
    std::fs::set_permissions(&xdg, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, m) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        assert!(matches!(m, ClientMsg::Hello { .. }));
        let cfg = ClientConfig { config_gen: 1, simplified_output: true, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if matches!(m, ClientMsg::Key { .. }) {
                send(&mut s, seq, &ServerMsg::Out(Out { config_gen: 1, commit: w("测试"), ..out_with("") }));
            }
        }
    });

    let mut c = Client::new_with_xdg(Some(sock.clone()), PathBuf::from("/nonexistent/bopomola-engine"), false, xdg.clone());
    assert!(!c.simplified_output(), "starts false with empty isolated XDG");
    let mut x = c.new_ctx();

    // Connecting and receiving Welcome { simplified_output: true } syncs simplified_output and emits SIMPLIFIED.
    let (f1, o1) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(f1 & addon::SIMPLIFIED != 0, "Welcome sync must emit BOPOMOLA_SIMPLIFIED");
    assert!(c.simplified_output());
    assert_eq!(String::from_utf16(&o1.unwrap().commit).unwrap(), "测试");

    // CAP_PASSWORD and password manager reject toggle without mutating state or creating settings.conf.
    let conf_path = xdg.join("bopomola/settings.conf");
    assert_eq!(c.toggle_simplified_output(&mut x, addon::CAP_PASSWORD, b"kate"), addon::PASS);
    assert_eq!(c.toggle_simplified_output(&mut x, 0, b"KeePassXC"), addon::PASS);
    assert!(c.simplified_output());
    assert!(!conf_path.exists(), "password rejection must never create settings.conf");

    // Toggle off -> emits SIMPLIFIED and persists SimplifiedOutput=0 to isolated settings.conf.
    let f_off = c.toggle_simplified_output(&mut x, 0, b"kate");
    assert!(f_off & addon::SIMPLIFIED != 0 && !c.simplified_output());
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(t) = std::fs::read_to_string(&conf_path) {
            if t.contains("SimplifiedOutput=0") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(std::fs::read_to_string(&conf_path).unwrap().contains("SimplifiedOutput=0"));

    // Toggle on -> emits SIMPLIFIED and persists SimplifiedOutput=1 to isolated settings.conf.
    let f_on = c.toggle_simplified_output(&mut x, 0, b"kate");
    assert!(f_on & addon::SIMPLIFIED != 0 && c.simplified_output());
    drop(c);
    server.join().unwrap();
    assert!(std::fs::read_to_string(&conf_path).unwrap().contains("SimplifiedOutput=1"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn shift_enter_commit_only_eats_and_preserves_cjk_spacing_context() {
    const SHIFT: u32 = 1 << 0;
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    const A_KEY: (u32, u32) = (b'a' as u32, 30 + 8);
    const RETURN: (u32, u32) = (0xff0d, 28 + 8);
    const KP_ENTER: (u32, u32) = (0xff8d, 96 + 8);

    let d = tmp("shiftenter");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, m) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        assert!(matches!(m, ClientMsg::Hello { .. }));
        let cfg = ClientConfig { cjk_spacing: true, shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        let mut seen: Vec<(u32, u32, u32)> = Vec::new();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::Key { key, .. } => {
                    seen.push((key.kind, key.ch, key.modifiers));
                    let out = match seen.len() {
                        // 1, 3, 5: 'h' starts composition
                        1 | 3 | 5 => out_with("測"),
                        // 2 (Shift+Return), 4 (Shift+KP_Enter): commit-only on -> handled = true
                        2 | 4 => Out { handled: true, commit: w("測試"), ..out_with("") },
                        // 6 (Shift+Return): commit-only off -> handled = false
                        _ => Out { handled: false, commit: w("測試"), ..out_with("") },
                    };
                    send(&mut s, seq, &ServerMsg::Out(out));
                }
                ClientMsg::SetAscii { .. } => {
                    send(&mut s, seq, &ServerMsg::Out(out_with("")));
                }
                _ => {}
            }
        }
        seen
    });

    let shift_tap = |c: &mut Client, x: &mut addon::Ctx| {
        let _ = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
        let (f, _) = c.key(x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate");
        assert!(f & addon::MODE != 0);
    };

    let mut c = client(&sock);
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");

    // 1. Shift+Return with commit-only on: EAT | APPLY, commits "測試", preserves CjkSpacing Han context for 'a' -> " a".
    let (fh, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(fh & addon::EAT != 0 && x.composing());
    let (fr, or) = c.key(&mut x, RETURN.0, RETURN.1, SHIFT, false, 0, b"kate");
    assert_eq!(fr & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&or.unwrap().commit).unwrap(), "測試");
    assert!(!x.composing());
    shift_tap(&mut c, &mut x);
    assert!(x.ascii());
    let (fa, oa) = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fa & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&oa.unwrap().commit).unwrap(), " a");
    shift_tap(&mut c, &mut x);
    assert!(!x.ascii());

    // 2. Shift+KP_Enter with commit-only on: identical EAT | APPLY and CjkSpacing preservation.
    c.focus_in(&mut x, b"kate");
    let (fh2, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(fh2 & addon::EAT != 0 && x.composing());
    let (fk, ok) = c.key(&mut x, KP_ENTER.0, KP_ENTER.1, SHIFT, false, 0, b"kate");
    assert_eq!(fk & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&ok.unwrap().commit).unwrap(), "測試");
    assert!(!x.composing());
    shift_tap(&mut c, &mut x);
    assert!(x.ascii());
    let (fa2, oa2) = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fa2 & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&oa2.unwrap().commit).unwrap(), " a");
    shift_tap(&mut c, &mut x);
    assert!(!x.ascii());

    // 3. Contrast: Shift+Return with commit-only off (handled == false): no EAT, commits "測試", resets last_char_kind so 'a' passes through.
    c.focus_in(&mut x, b"kate");
    let (fh3, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(fh3 & addon::EAT != 0 && x.composing());
    let (fu, ou) = c.key(&mut x, RETURN.0, RETURN.1, SHIFT, false, 0, b"kate");
    assert_eq!(fu & addon::EAT, 0);
    assert!(fu & addon::APPLY != 0);
    assert_eq!(String::from_utf16(&ou.unwrap().commit).unwrap(), "測試");
    assert!(!x.composing());
    shift_tap(&mut c, &mut x);
    assert!(x.ascii());
    let (fa3, oa3) = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fa3, addon::PASS);
    assert!(oa3.is_none());

    drop(c);
    let seen = server.join().unwrap();
    assert_eq!(
        seen,
        vec![
            (1, u32::from('h'), 0),
            (3, 0, 1),
            (1, u32::from('h'), 0),
            (3, 0, 1),
            (1, u32::from('h'), 0),
            (3, 0, 1),
        ]
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn ctrl_alt_g_hotkey_preserves_composition_and_cjk_spacing_over_socket() {
    use std::os::unix::fs::PermissionsExt;

    const CTRL: u32 = 1 << 2;
    const ALT: u32 = 1 << 3;
    const REPEAT: u32 = 1 << 31;
    const CTRL_L: (u32, u32) = (0xffe3, 29 + 8);
    const ALT_L: (u32, u32) = (0xffe9, 56 + 8);
    const G_KEY: (u32, u32) = (0x0067, 34 + 8);
    const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
    const A_KEY: (u32, u32) = (b'a' as u32, 30 + 8);
    const RETURN: (u32, u32) = (0xff0d, 28 + 8);

    let d = tmp("hotkey-simp");
    let xdg = d.join("xdg");
    std::fs::create_dir_all(&xdg).unwrap();
    std::fs::set_permissions(&xdg, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, m) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        assert!(matches!(m, ClientMsg::Hello { .. }));
        let cfg = ClientConfig {
            config_gen: 1,
            cjk_spacing: true,
            shift_toggle: true,
            shift_side: 0,
            simplified_output: false,
            ..ClientConfig::default()
        };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        let mut keys_seen = 0u32;
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::Key { .. } => {
                    keys_seen += 1;
                    let out = match keys_seen {
                        1 => Out { config_gen: 1, ..out_with("測") },
                        _ => Out { config_gen: 1, commit: w("測試"), ..out_with("") },
                    };
                    send(&mut s, seq, &ServerMsg::Out(out));
                }
                ClientMsg::SetAscii { .. } => send(&mut s, seq, &ServerMsg::Out(Out { config_gen: 1, ..out_with("") })),
                _ => {}
            }
        }
        keys_seen
    });

    let mut c = Client::new_with_xdg(Some(sock.clone()), PathBuf::from("/nonexistent/bopomola-engine"), false, xdg.clone());
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");

    // Start composition ("測"), press Control_L -> Alt_L -> g: composition stays intact and SimplifiedOutput flips on.
    let (fh, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    assert!(fh & addon::EAT != 0 && x.composing());
    let (fc, _) = c.key(&mut x, CTRL_L.0, CTRL_L.1, 0, false, 0, b"kate");
    assert_eq!(fc, addon::PASS);
    let (fa_mod, _) = c.key(&mut x, ALT_L.0, ALT_L.1, CTRL, false, 0, b"kate");
    assert_eq!(fa_mod, addon::PASS);
    let (fg, og) = c.key(&mut x, G_KEY.0, G_KEY.1, CTRL | ALT, false, 0, b"kate");
    assert_eq!(fg & (addon::EAT | addon::SIMPLIFIED), addon::EAT | addon::SIMPLIFIED);
    assert!(og.is_none());
    assert!(x.composing(), "Ctrl+Alt+G must preserve active composition");
    assert!(c.simplified_output());
    // Repeat ignored.
    let (fg_rep, _) = c.key(&mut x, G_KEY.0, G_KEY.1, CTRL | ALT | REPEAT, false, 0, b"kate");
    assert_eq!(fg_rep, addon::EAT);
    assert!(c.simplified_output());
    let _ = c.key(&mut x, G_KEY.0, G_KEY.1, CTRL | ALT, true, 0, b"kate");

    // Return commits "測試", setting CjkSpacing last_char_kind = Han.
    let (_, o_ret) = c.key(&mut x, RETURN.0, RETURN.1, 0, false, 0, b"kate");
    assert_eq!(String::from_utf16(&o_ret.unwrap().commit).unwrap(), "測試");
    assert!(!x.composing());

    // Physical Control_L -> Alt_L -> g after commit toggles back off AND preserves CjkSpacing Han context into English 'a'.
    let _ = c.key(&mut x, CTRL_L.0, CTRL_L.1, 0, false, 0, b"kate");
    let _ = c.key(&mut x, ALT_L.0, ALT_L.1, CTRL, false, 0, b"kate");
    let (fg2, _) = c.key(&mut x, G_KEY.0, G_KEY.1, CTRL | ALT, false, 0, b"kate");
    assert_eq!(fg2 & (addon::EAT | addon::SIMPLIFIED), addon::EAT | addon::SIMPLIFIED);
    assert!(!c.simplified_output());
    let _ = c.key(&mut x, G_KEY.0, G_KEY.1, CTRL | ALT, true, 0, b"kate");
    let _ = c.key(&mut x, ALT_L.0, ALT_L.1, CTRL, true, 0, b"kate");
    let _ = c.key(&mut x, CTRL_L.0, CTRL_L.1, 0, true, 0, b"kate");

    // Switch to English via Shift_R tap, press 'a': must emit " a" proving Han context survived Ctrl+Alt+G.
    let _ = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, false, 0, b"kate");
    let (fm, _) = c.key(&mut x, SHIFT_R.0, SHIFT_R.1, 0, true, 0, b"kate");
    assert!(fm & addon::MODE != 0 && x.ascii());
    let (fa, oa) = c.key(&mut x, A_KEY.0, A_KEY.1, 0, false, 0, b"kate");
    assert_eq!(fa & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY);
    assert_eq!(String::from_utf16(&oa.unwrap().commit).unwrap(), " a");

    // CAP_PASSWORD passes Ctrl+Alt+G through untouched.
    let (fpw, _) = c.key(&mut x, G_KEY.0, G_KEY.1, CTRL | ALT, false, addon::CAP_PASSWORD, b"kate");
    assert_eq!(fpw, addon::PASS);
    assert!(!c.simplified_output());

    drop(c);
    let keys_seen = server.join().unwrap();
    assert_eq!(keys_seen, 2, "Ctrl+Alt+G and bare modifiers must never reach the engine socket");
    let conf = std::fs::read_to_string(xdg.join("bopomola/settings.conf")).unwrap();
    assert!(conf.contains("SimplifiedOutput=0"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn browser_first_syllable_filters_passive_row_across_browsers_and_preserves_other_cases() {
    let d = tmp("browser-first-syl");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let (seq, m) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
        assert!(matches!(m, ClientMsg::Hello { .. }));
        let cfg = ClientConfig {
            config_gen: 1,
            layout: 0,
            prediction: true,
            browser_first_syllable: true,
            abbreviation: false,
            ..ClientConfig::default()
        };
        send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
        let mut step = 0u32;
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            if matches!(m, ClientMsg::Key { .. }) {
                step += 1;
                let out = match step {
                    // 1-syllable passive prediction row (google-chrome, firefox.desktop, org.mozilla.firefox, kate).
                    1 | 2 | 3 | 6 => Out {
                        config_gen: 1,
                        preedit: w("測"),
                        candidate_selected: -1,
                        candidate_total: 2,
                        candidates: vec![w("測試"), w("測驗")],
                        ..out_with("測")
                    },
                    // 4: 2-syllable passive prediction row in browser -> must NOT hide.
                    4 => Out {
                        config_gen: 1,
                        preedit: w("測試"),
                        candidate_selected: -1,
                        candidate_total: 2,
                        candidates: vec![w("測試一下"), w("測試版")],
                        ..out_with("測試")
                    },
                    // 5: 1-syllable OPEN candidate window (candidate_selected == 0) in browser -> must NOT hide.
                    _ => Out {
                        config_gen: 1,
                        preedit: w("測"),
                        candidate_selected: 0,
                        candidate_total: 2,
                        candidates: vec![w("測"), w("策")],
                        ..out_with("測")
                    },
                };
                send(&mut s, seq, &ServerMsg::Out(out));
            }
        }
    });

    let mut c = client(&sock);
    let mut x = c.new_ctx();

    // 1..=3: 1-syllable passive prediction row hidden in google-chrome, firefox.desktop, org.mozilla.firefox.
    for browser in [b"google-chrome".as_slice(), b"firefox.desktop", b"org.mozilla.firefox"] {
        c.focus_in(&mut x, browser);
        let (_, o) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, browser);
        let o = o.unwrap();
        assert!(o.candidates.is_empty() && o.candidate_total == 0, "must hide 1-syllable passive row on {:?}", String::from_utf8_lossy(browser));
    }

    // 4: 2-syllable passive row in browser -> kept.
    let (_, o4) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"google-chrome");
    let o4 = o4.unwrap();
    assert_eq!(o4.candidates.len(), 2);
    assert_eq!(o4.candidate_total, 2);

    // 5: 1-syllable open candidate window (candidate_selected == 0) in browser -> kept.
    let (_, o5) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"google-chrome");
    let o5 = o5.unwrap();
    assert_eq!(o5.candidates.len(), 2);
    assert_eq!(o5.candidate_selected, 0);

    // 6: 1-syllable passive row in non-browser `kate` -> kept.
    c.focus_in(&mut x, b"kate");
    let (_, o6) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
    let o6 = o6.unwrap();
    assert_eq!(o6.candidates.len(), 2);
    assert_eq!(o6.candidate_total, 2);

    drop(c);
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_program_that_cannot_be_told_is_named_cleanly_and_never_learns() {
    let d = tmp("unknown-app");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        welcome(&mut s).unwrap();
        let mut seen = Vec::new();
        while let Some(f) = read_frame(&mut s) {
            let (seq, m) = proto::decode_client(&f).unwrap();
            match m {
                ClientMsg::SetApp { app_id, .. } => seen.push(String::from_utf16(&app_id).unwrap()),
                ClientMsg::Key { allow_learning, .. } => {
                    seen.push(format!("learn {allow_learning}"));
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                }
                _ => {}
            }
        }
        seen
    });
    let mut c = client(&sock);
    let mut x = c.new_ctx();
    let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate\n");
    assert!(flags & addon::EAT != 0, "it still composes");
    drop(c);
    assert_eq!(server.join().unwrap(), ["kate", "learn false"]);
    std::fs::remove_dir_all(&d).unwrap();
}

/// One key against an engine that answers every key with `answer` and closes. Returns the flags, whether the client is still
/// connected, and the time the key took.
fn key_against(sock: &Path, l: &UnixListener, answer: &[u8]) -> (u32, bool, Duration) {
    let done = &std::sync::atomic::AtomicBool::new(false);
    l.set_nonblocking(true).unwrap();
    std::thread::scope(|s| {
        s.spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok((mut s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_micros(200));
                    continue;
                };
                s.set_nonblocking(false).unwrap();
                if welcome(&mut s).is_none() {
                    continue;
                }
                while let Some(f) = read_frame(&mut s) {
                    if matches!(proto::decode_client(&f), Some((_, ClientMsg::Key { .. }))) {
                        let _ = s.write_all(answer);
                        break;
                    }
                }
            }
        });
        let mut c = client(sock);
        let mut x = c.new_ctx();
        let t0 = Instant::now();
        let (flags, _) = c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate");
        let took = t0.elapsed();
        let connected = c.connected();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (flags, connected, took)
    })
}

#[test]
fn a_hostile_engine_costs_at_most_the_key_limit() {
    // The key's own limit is 500 ms; the rest is for a loaded machine.
    const LIMIT: Duration = Duration::from_secs(3);
    let d = tmp("hostile");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    // Hello is 1, SetApp 2, the key 3.
    let good = proto::encode_server(3, &ServerMsg::Out(out_with("ㄘ"))).unwrap();
    let (flags, _, _) = key_against(&sock, &l, &good);
    assert_eq!(flags & (addon::EAT | addon::APPLY), addon::EAT | addon::APPLY, "the undamaged answer is taken");

    let mut unknown_type = good.clone();
    unknown_type[6] = 0x7F;
    for (what, bytes) in [
        ("length 0", 0u32.to_le_bytes().to_vec()),
        ("length 15", 15u32.to_le_bytes().to_vec()),
        ("length 65537", 65_537u32.to_le_bytes().to_vec()),
        ("length max", u32::MAX.to_le_bytes().to_vec()),
        ("half a frame", good[..good.len() / 2].to_vec()),
        ("unknown type", unknown_type),
    ] {
        let (flags, connected, took) = key_against(&sock, &l, &bytes);
        assert_eq!((flags & (addon::EAT | addon::APPLY), connected), (0, false), "{what}");
        assert!(took < LIMIT, "{what}: {took:?}");
    }

    for bit in 0..good.len() * 8 {
        let mut f = good.clone();
        f[bit / 8] ^= 1 << (bit % 8);
        let (_, _, took) = key_against(&sock, &l, &f);
        assert!(took < LIMIT, "bit {bit}: {took:?}");
    }
    std::fs::remove_dir_all(&d).unwrap();
}

// ---- the engine's doorbell (LINUX-WAKE-1) ----

/// `buf` on `s` with `fds` attached (one SCM_RIGHTS message).
fn send_fds(s: &UnixStream, buf: &[u8], fds: &[OwnedFd]) {
    let raw: Vec<i32> = fds.iter().map(AsRawFd::as_raw_fd).collect();
    let mut control = [0u64; 16];
    let mut iov = libc::iovec { iov_base: buf.as_ptr().cast_mut().cast(), iov_len: buf.len() };
    let size = std::mem::size_of_val(raw.as_slice()) as libc::c_uint;
    // SAFETY: `control` holds CMSG_SPACE of the few descriptors a test sends; every pointer outlives the call.
    let n = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(size) as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(size) as _;
        std::ptr::copy_nonoverlapping(raw.as_ptr(), libc::CMSG_DATA(c).cast::<i32>(), raw.len());
        libc::sendmsg(s.as_raw_fd(), &msg, 0)
    };
    assert_eq!(n, buf.len() as isize, "{}", std::io::Error::last_os_error());
}

/// `n` bells: the ends the fake engine keeps, and the ends it sends.
fn bells(n: usize) -> (Vec<UnixStream>, Vec<OwnedFd>) {
    (0..n).map(|_| UnixStream::pair().unwrap()).map(|(a, b)| (a, OwnedFd::from(b))).unzip()
}

/// Whether the client closed the other end of `kept` (its only copy) within `ms`.
fn closed(kept: &mut UnixStream, ms: u64) -> bool {
    let mut p = libc::pollfd { fd: kept.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(&mut p, 1, ms as libc::c_int) } == 1;
    ready && matches!(kept.read(&mut [0u8; 1]), Ok(0))
}

/// A fake engine for `conns` connections in turn: reads the Hello, lets `greet` answer it (its frame, and the stream), then answers
/// keys until the client goes. What `greet` returns is the engine's copies of what it sent; they are closed once the client's next
/// message (or its end) shows that it has the Welcome: macOS may discard a socket that is only in flight.
fn belled(l: UnixListener, conns: usize, greet: impl Fn(usize, &UnixStream, Vec<u8>) -> Vec<OwnedFd> + Send + 'static, refuse: bool) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for i in 0..conns {
            let (mut s, _) = l.accept().unwrap();
            let (seq, _) = proto::decode_client(&read_frame(&mut s).unwrap()).unwrap();
            let m = if refuse {
                ServerMsg::Refuse { reason: 3 }
            } else {
                ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: ClientConfig::default() }
            };
            let mut copies = greet(i, &s, proto::encode_server(seq, &m).unwrap());
            loop {
                let f = read_frame(&mut s);
                copies.clear();
                let Some(f) = f else { break };
                if let Some((seq, ClientMsg::Key { .. })) = proto::decode_client(&f) {
                    send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                }
            }
        }
    })
}

fn press(c: &mut Client) -> u32 {
    let mut x = c.new_ctx();
    c.key(&mut x, H_SYM, H_CODE, 0, false, 0, b"kate").0
}

/// Types one key at an engine that sends the bells of `sent` with its Welcome, `cut` saying which of them go with which first bytes.
fn with_bells(tag: &str, sent: Vec<OwnedFd>, cut: &'static [usize], refuse: bool) -> (Client, u32, PathBuf, std::thread::JoinHandle<()>) {
    let d = tmp(tag);
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let sent = std::sync::Mutex::new(sent);
    let server = belled(
        l,
        1,
        move |_, s, frame| {
            let sent = std::mem::take(&mut *sent.lock().unwrap());
            let (mut off, mut next) = (0, 0);
            for &n in cut {
                let last = next + n == sent.len();
                let end = if last { frame.len() } else { off + 1 };
                send_fds(s, &frame[off..end], &sent[next..next + n]);
                (off, next) = (end, next + n);
            }
            assert_eq!((off, next), (frame.len(), sent.len()));
            sent
        },
        refuse,
    );
    let mut c = client(&sock);
    let flags = press(&mut c);
    (c, flags, d, server)
}

#[test]
fn the_bell_of_the_welcome_is_handed_over_once_and_survives_the_connection() {
    let (mut kept, sent) = bells(1);
    let (mut c, flags, d, server) = with_bells("bell1", sent, &[1], false);
    assert!(flags & addon::EAT != 0);
    let bell = c.take_bell().expect("the bell");
    assert!(c.take_bell().is_none(), "once per connection");
    // SAFETY: a live descriptor.
    assert_eq!(unsafe { libc::fcntl(bell.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
    c.disconnect();
    assert!(!closed(&mut kept[0], 200), "the caller's bell outlives the connection");
    kept[0].write_all(&[0]).unwrap();
    let mut b = [9u8];
    UnixStream::from(bell).read_exact(&mut b).unwrap();
    assert_eq!(b, [0]);
    assert!(closed(&mut kept[0], 2000), "and goes with its owner");
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_bell_nobody_took_is_closed_with_the_connection() {
    let (mut kept, sent) = bells(1);
    let (mut c, _, d, server) = with_bells("bell2", sent, &[1], false);
    assert!(!closed(&mut kept[0], 200));
    c.disconnect();
    assert!(closed(&mut kept[0], 2000));
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn of_several_bells_the_first_is_kept_and_every_other_one_closed() {
    // Two in one message, three in one message, and one with each of the first two header bytes.
    for (tag, n, cut) in [("bell3a", 2, &[2usize][..]), ("bell3b", 3, &[3]), ("bell3c", 2, &[1, 1])] {
        let (mut kept, sent) = bells(n);
        let (mut c, flags, d, server) = with_bells(tag, sent, cut, false);
        assert!(flags & addon::EAT != 0, "{tag}: the key is typed");
        for k in &mut kept[1..] {
            assert!(closed(k, 2000), "{tag}: a further descriptor is closed");
        }
        let bell = c.take_bell();
        assert!(bell.is_some() && !closed(&mut kept[0], 200), "{tag}");
        drop((bell, c));
        server.join().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[test]
fn a_descriptor_that_is_no_socket_is_closed_and_typing_goes_on() {
    let mut p = [0i32; 2];
    // SAFETY: a valid out array; both ends are new and owned from here on.
    let (r, w) = unsafe {
        assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
        use std::os::fd::FromRawFd;
        (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1]))
    };
    let (mut c, flags, d, server) = with_bells("bell4", vec![w], &[1], false);
    assert!(flags & addon::EAT != 0);
    assert!(c.take_bell().is_none());
    let mut pfd = libc::pollfd { fd: r.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    assert_eq!(unsafe { libc::poll(&mut pfd, 1, 2000) }, 1, "the pipe's reader sees the end: its writer was closed");
    drop(c);
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_refused_hello_leaves_no_descriptor_open() {
    let (mut kept, sent) = bells(1);
    let (mut c, flags, d, server) = with_bells("bell5", sent, &[1], true);
    assert_eq!(flags & addon::EAT, 0);
    assert!(closed(&mut kept[0], 2000) && c.take_bell().is_none());
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn an_engine_without_a_bell_is_typed_into_as_before_and_a_new_connection_brings_a_new_bell() {
    let d = tmp("bell6");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let (mut kept, sent) = bells(2);
    let sent = std::sync::Mutex::new(sent);
    let server = belled(
        l,
        3,
        move |i, s, frame| {
            if i == 0 {
                (&mut &*s).write_all(&frame).unwrap();
                return vec![];
            }
            let one = vec![sent.lock().unwrap().remove(0)];
            send_fds(s, &frame, &one);
            one
        },
        false,
    );
    let mut c = client(&sock);
    assert!(press(&mut c) & addon::EAT != 0);
    assert!(c.take_bell().is_none(), "no bell from this engine");
    for k in &mut kept {
        c.disconnect();
        assert!(press(&mut c) & addon::EAT != 0);
        let bell = c.take_bell().expect("this connection's bell");
        k.write_all(&[0]).unwrap();
        UnixStream::from(bell).read_exact(&mut [0u8]).unwrap();
    }
    drop(c);
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// The kernel closes a descriptor nobody asks for: only a header's read takes any.
#[cfg(target_os = "linux")]
#[test]
fn a_descriptor_with_the_body_of_a_frame_is_never_received() {
    let d = tmp("bell7");
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let (mut kept, sent) = bells(1);
    let sent = std::sync::Mutex::new(sent);
    let server = belled(
        l,
        1,
        move |_, s, frame| {
            (&mut &*s).write_all(&frame[..4]).unwrap();
            let sent = std::mem::take(&mut *sent.lock().unwrap());
            send_fds(s, &frame[4..], &sent);
            sent
        },
        false,
    );
    let mut c = client(&sock);
    assert!(press(&mut c) & addon::EAT != 0);
    assert!(c.take_bell().is_none());
    assert!(closed(&mut kept[0], 2000), "closed while the connection is still open");
    drop(c);
    server.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// An engine that answers each key at once until it is told to pause; then the test answers for it. It takes any number of connections.
struct Engine {
    /// Connection, seq, message, in the order they came; the `Hello`s are left out.
    log: Arc<Mutex<Vec<(usize, u64, ClientMsg)>>>,
    conns: Arc<Mutex<Vec<UnixStream>>>,
    paused: Arc<AtomicBool>,
    /// What it answers to `GetConfig`.
    config: Arc<Mutex<ClientConfig>>,
    dir: PathBuf,
}

/// Keysym and X keycode.
type Sym = (u32, u32);
const H: Sym = (H_SYM, H_CODE);
const ONE: Sym = (0x31, 10);
const ENTER: Sym = (0xff0d, 36);
const BACKSPACE: Sym = (0xff08, 22);

impl Engine {
    fn start(tag: &str, config: ClientConfig) -> (Self, Client) {
        let dir = tmp(tag);
        let sock = dir.join("engine.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let e = Self { log: Arc::default(), conns: Arc::default(), paused: Arc::default(), config: Arc::new(Mutex::new(config)), dir };
        let (log, conns, paused, now) = (e.log.clone(), e.conns.clone(), e.paused.clone(), e.config.clone());
        std::thread::spawn(move || {
            for (n, s) in l.incoming().enumerate() {
                let Ok(mut s) = s else { return };
                let (log, conns, paused, now) = (log.clone(), conns.clone(), paused.clone(), now.clone());
                std::thread::spawn(move || {
                    let Some((seq, ClientMsg::Hello { .. })) = read_frame(&mut s).and_then(|f| proto::decode_client(&f)) else { return };
                    conns.lock().unwrap().push(s.try_clone().unwrap());
                    send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config });
                    while let Some((seq, m)) = read_frame(&mut s).and_then(|f| proto::decode_client(&f)) {
                        let answer = matches!(m, ClientMsg::Key { .. }) && !paused.load(Ordering::SeqCst);
                        let asked = matches!(m, ClientMsg::GetConfig);
                        log.lock().unwrap().push((n, seq, m));
                        if asked {
                            let config = *now.lock().unwrap();
                            send(&mut s, seq, &ServerMsg::Config(config));
                        }
                        if answer {
                            send(&mut s, seq, &ServerMsg::Out(out_with("ㄘ")));
                        }
                    }
                });
            }
        });
        let c = client(&sock);
        (e, c)
    }

    fn pause(&self, on: bool) {
        self.paused.store(on, Ordering::SeqCst);
    }

    /// The keys that came: connection, seq, context, whether it may learn.
    fn keys(&self) -> Vec<(usize, u64, u64, bool)> {
        let log = self.log.lock().unwrap();
        log.iter().filter_map(|(n, seq, m)| if let ClientMsg::Key { ctx, allow_learning, .. } = m { Some((*n, *seq, *ctx, *allow_learning)) } else { None }).collect()
    }

    /// Waits until `n` keys have come in all, and a little for one too many.
    fn wait_keys(&self, n: usize) -> Vec<(usize, u64, u64, bool)> {
        let by = Instant::now() + Duration::from_secs(2);
        while self.keys().len() < n && Instant::now() < by {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(20));
        let keys = self.keys();
        assert_eq!(keys.len(), n, "{keys:?}");
        keys
    }

    /// The messages that are no keys, by name.
    fn others(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        let name = |m: &ClientMsg| match m {
            ClientMsg::SetApp { ctx, .. } => format!("app {ctx}"),
            ClientMsg::Release { ctx } => format!("release {ctx}"),
            ClientMsg::Poll { ctx, .. } => format!("poll {ctx}"),
            ClientMsg::GetConfig => "config".into(),
            _ => "other".into(),
        };
        log.iter().filter(|(_, _, m)| !matches!(m, ClientMsg::Key { .. })).map(|(_, _, m)| name(m)).collect()
    }

    fn answer(&self, conn: usize, seq: u64, out: Out) {
        send(&mut self.conns.lock().unwrap()[conn], seq, &ServerMsg::Out(out));
    }

    fn conns(&self) -> usize {
        self.conns.lock().unwrap().len()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn type_key(c: &mut Client, x: &mut Ctx, k: Sym) -> (u32, Option<Out>) {
    c.key(x, k.0, k.1, 0, false, 0, b"kate")
}

/// The flags of a call that brought no answer.
fn alone(r: (u32, Option<Out>)) -> u32 {
    assert!(r.1.is_none(), "an answer with flags {}", r.0);
    r.0
}

fn text(o: &Out) -> (String, String) {
    (String::from_utf16(&o.commit).unwrap(), String::from_utf16(&o.preedit).unwrap())
}

fn sends(commit: &str, preedit: &str) -> Out {
    Out { commit: w(commit), ..out_with(preedit) }
}

/// Ticks of `x` until one has something to say, 2 s at most.
fn tick_until(c: &mut Client, x: &mut Ctx) -> (u32, Option<Out>) {
    let by = Instant::now() + Duration::from_secs(2);
    loop {
        std::thread::sleep(Duration::from_millis(30));
        let (f, o) = c.tick(x);
        if o.is_some() || f & !addon::POLL != 0 || Instant::now() >= by {
            return (f, o);
        }
    }
}

/// `n` keys (`H`) typed into a context while the engine pauses, one answered before if `composing`. The seqs of the keys in flight.
fn typed_in_a_pause(e: &Engine, c: &mut Client, x: &mut Ctx, composing: bool, n: usize) -> Vec<u64> {
    if composing {
        assert_eq!(text(&type_key(c, x, H).1.unwrap()).1, "ㄘ");
    }
    e.pause(true);
    let before = e.keys().len();
    for i in 0..n {
        let t0 = Instant::now();
        let (f, o) = type_key(c, x, H);
        // The first connection may change what the status area shows.
        assert_eq!(f & !addon::FULL_WIDTH, addon::EAT | addon::POLL);
        assert!(o.is_none());
        assert!(t0.elapsed() < Duration::from_millis(if i == 0 { 650 } else { 100 }), "only the first key waits");
    }
    let keys = e.wait_keys(before + n);
    assert!(keys[before..].iter().all(|k| k.2 == x.id && k.0 == keys[before].0));
    keys[before..].iter().map(|k| k.1).collect()
}

#[test]
fn keys_typed_in_a_pause_are_sent_at_once_and_none_is_lost() {
    let (e, mut c) = Engine::start("pause", ClientConfig::default());
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 6);
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    // Some of the answers: they go out as one, and the wait goes on.
    e.answer(0, seqs[0], out_with("ㄗ"));
    e.answer(0, seqs[1], sends("他", "ㄘ"));
    std::thread::sleep(Duration::from_millis(20));
    let (f, o) = c.tick(&mut x);
    assert_eq!((f, text(&o.unwrap())), (addon::APPLY | addon::POLL, ("他".into(), "ㄘ".into())));
    // The rest, a character that the core left to the app among them, in its place.
    e.answer(0, seqs[2], sends("們", ""));
    e.answer(0, seqs[3], Out { handled: false, ..out_with("") });
    e.answer(0, seqs[4], sends("好", "ㄙ"));
    e.answer(0, seqs[5], out_with("ㄙㄨ"));
    let (f, o) = tick_until(&mut c, &mut x);
    assert_eq!((f, text(&o.unwrap())), (addon::APPLY, ("們h好".into(), "ㄙㄨ".into())), "and the timer stops");
    e.pause(false);
    assert_eq!(text(&type_key(&mut c, &mut x, H).1.unwrap()).1, "ㄘ", "typing goes on on the same connection");
    assert_eq!((e.conns(), e.others()), (1, vec![format!("app {}", x.id)]));
}

#[test]
fn the_sixty_fifth_key_is_eaten_and_the_others_are_kept() {
    let (e, mut c) = Engine::start("full", ClientConfig::default());
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 64);
    assert_eq!(type_key(&mut c, &mut x, H).0, addon::EAT | addon::POLL);
    e.wait_keys(64);
    for s in &seqs {
        e.answer(0, *s, sends("字", ""));
    }
    let mut got = String::new();
    while got.chars().count() < 64 {
        got += &text(&tick_until(&mut c, &mut x).1.expect("every answer comes")).0;
    }
    assert_eq!((got, e.conns()), ("字".repeat(64), 1));
}

/// A key that may not go behind others is eaten; one that may goes, and nothing of either opens another connection or asks for an answer of its own.
#[test]
fn with_answers_still_to_come_no_key_goes_the_ordinary_way() {
    for (layout, k, goes) in [(0, H, true), (0, ONE, true), (0, BACKSPACE, true), (0, ENTER, false), (2, H, true), (2, ONE, false), (3, BACKSPACE, false)] {
        let (e, mut c) = Engine::start(&format!("partly-{layout}-{}", k.0), ClientConfig { layout, ..ClientConfig::default() });
        let mut x = c.new_ctx();
        let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 3);
        e.answer(0, seqs[0], out_with("ㄗ"));
        std::thread::sleep(Duration::from_millis(20));
        let t0 = Instant::now();
        let (f, o) = type_key(&mut c, &mut x, k);
        assert!(t0.elapsed() < Duration::from_millis(100));
        assert_eq!((f, text(&o.unwrap()).1), (addon::EAT | addon::APPLY | addon::POLL, "ㄗ".into()), "what came is shown, layout {layout}, {:#x}", k.0);
        e.wait_keys(3 + usize::from(goes));
        assert!(c.connected() && e.conns() == 1);
    }
}

#[test]
fn with_the_window_open_only_letters_go_behind_others() {
    let (e, mut c) = Engine::start("window", ClientConfig::default());
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 2);
    e.answer(0, seqs[0], Out { candidate_selected: 0, candidate_total: 1, candidates: vec![w("他")], ..out_with("他") });
    std::thread::sleep(Duration::from_millis(20));
    type_key(&mut c, &mut x, ONE);
    e.wait_keys(2);
    type_key(&mut c, &mut x, H);
    e.wait_keys(3);
}

#[test]
fn with_letters_in_the_window_only_the_others_go_behind_others() {
    let (e, mut c) = Engine::start("letters", ClientConfig::default());
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 2);
    e.answer(0, seqs[0], Out { candidate_selected: 0, candidate_total: 1, candidates: vec![w("他")], candidate_keys: 1, ..out_with("他") });
    std::thread::sleep(Duration::from_millis(20));
    // It would pick from the window.
    let (f, _) = type_key(&mut c, &mut x, H);
    assert!(f & addon::EAT != 0, "not the app's either");
    e.wait_keys(2);
    type_key(&mut c, &mut x, (0x71, 24));
    e.wait_keys(3);
    // The next window names digits: the letter is typed again.
    e.answer(0, seqs[1], Out { candidate_selected: 0, candidate_total: 1, candidates: vec![w("他")], ..out_with("他") });
    std::thread::sleep(Duration::from_millis(20));
    type_key(&mut c, &mut x, H);
    e.wait_keys(4);
}

#[test]
fn a_release_in_a_pause_drops_the_answers_that_come_later() {
    let (e, mut c) = Engine::start("released", ClientConfig::default());
    let (mut x, mut y) = (c.new_ctx(), c.new_ctx());
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, true, 5);
    c.release(&mut x);
    for s in seqs {
        e.answer(0, s, sends("舊", "舊"));
    }
    e.pause(false);
    let (f, o) = type_key(&mut c, &mut y, H);
    assert_eq!((f & !addon::POLL, text(&o.unwrap())), (addon::EAT | addon::APPLY, (String::new(), "ㄘ".into())));
    assert_eq!(alone(c.tick(&mut x)), addon::PASS, "nothing for the one that was released");
    assert_eq!((e.conns(), e.others()), (1, vec![format!("app {}", x.id), format!("release {}", x.id), format!("app {}", y.id)]));
}

#[test]
fn late_answers_never_reach_a_password_field_or_a_closed_connection() {
    for (partly, disconnect) in [(false, false), (true, false), (false, true)] {
        let (e, mut c) = Engine::start(&format!("secret-{partly}-{disconnect}"), ClientConfig::default());
        let mut x = c.new_ctx();
        let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 5);
        if partly {
            // The text is sent, so nothing is composed any more, but keys are still in flight.
            e.answer(0, seqs[0], sends("他", ""));
            assert!(tick_until(&mut c, &mut x).1.is_some() && !x.composing());
        }
        if disconnect {
            c.disconnect();
        } else {
            assert_eq!(c.update(&mut x, addon::CAP_PASSWORD, b"kate"), addon::CLEAR, "{partly}");
        }
        for s in &seqs[usize::from(partly)..] {
            if disconnect {
                break;
            }
            e.answer(0, *s, sends("舊", "舊"));
        }
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(30));
            let (_, o) = c.tick(&mut x);
            assert!(o.is_none(), "{partly}, {disconnect}");
        }
        assert_eq!(alone(c.key(&mut x, H.0, H.1, 0, false, addon::CAP_PASSWORD, b"kate")), addon::PASS);
        e.wait_keys(5);
    }
}

#[test]
fn a_key_of_another_context_is_not_eaten_and_the_first_composition_ends_once() {
    for by_key in [false, true] {
        let (e, mut c) = Engine::start(&format!("switch-{by_key}"), ClientConfig::default());
        let (mut a, mut b) = (c.new_ctx(), c.new_ctx());
        typed_in_a_pause(&e, &mut c, &mut a, true, 2);
        e.pause(false);
        let (f, o) = type_key(&mut c, &mut b, H);
        assert_eq!((f & !addon::POLL, text(&o.unwrap()).1), (addon::EAT | addon::APPLY, "ㄘ".into()), "b types on a new connection");
        assert!(c.connected() && e.conns() == 2);
        // a shows text that no engine has any more, although there is a connection.
        if by_key {
            let (f, o) = type_key(&mut c, &mut a, H);
            assert_eq!((f & !addon::POLL, text(&o.unwrap()).1), (addon::EAT | addon::APPLY | addon::END, "ㄘ".into()));
        } else {
            assert_eq!(alone(tick_until(&mut c, &mut a)), addon::END);
            assert_eq!(alone(c.tick(&mut a)), addon::PASS, "once");
        }
    }
}

#[test]
fn the_timer_of_one_context_leaves_the_keys_of_another_alone() {
    let (e, mut c) = Engine::start("timers", ClientConfig::default());
    let (mut a, mut b) = (c.new_ctx(), c.new_ctx());
    // a waits for its keys, b takes the connection, pauses too, and a's timer fires: a's composition ends, b's keys stay.
    typed_in_a_pause(&e, &mut c, &mut a, true, 2);
    e.pause(false);
    type_key(&mut c, &mut b, H);
    let seqs = typed_in_a_pause(&e, &mut c, &mut b, false, 2);
    e.answer(1, seqs[0], out_with("ㄗ"));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(alone(tick_until(&mut c, &mut a)), addon::END);
    // Nor do its focus and its release touch them.
    let before = e.others();
    c.focus_in(&mut a, b"gedit");
    c.release(&mut a);
    e.answer(1, seqs[1], out_with("ㄗㄨ"));
    assert_eq!(text(&tick_until(&mut c, &mut b).1.expect("b's answers")).1, "ㄗㄨ");
    assert_eq!((e.others(), e.conns()), (before, 2));
}

#[test]
fn an_ordinary_poll_does_not_go_behind_the_keys_of_another_context() {
    for b_types in [false, true] {
        let (e, mut c) = Engine::start(&format!("polls-{b_types}"), ClientConfig::default());
        let (mut a, mut b) = (c.new_ctx(), c.new_ctx());
        e.pause(true);
        // a's answer says that something is still being worked out: for 600 ms its timer asks with `Poll`.
        type_key(&mut c, &mut a, H);
        e.answer(0, e.wait_keys(1)[0].1, Out { pending: true, ..out_with("ㄗ") });
        let (f, o) = tick_until(&mut c, &mut a);
        assert!(o.is_some() && f & addon::POLL != 0);
        if b_types {
            assert_eq!(alone(type_key(&mut c, &mut b, H)), addon::EAT | addon::POLL);
        }
        // This engine does not answer a `Poll`, and one that times out stops the timer; one that was not sent does not.
        assert_eq!(alone(c.tick(&mut a)), if b_types { addon::POLL } else { addon::PASS });
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(e.others().contains(&format!("poll {}", a.id)), !b_types, "{:?}", e.others());
        assert!(c.connected() && a.composing());
        if b_types {
            e.answer(0, e.wait_keys(2)[1].1, out_with("ㄘ"));
            assert_eq!(text(&tick_until(&mut c, &mut b).1.unwrap()).1, "ㄘ", "b's key and the connection are untouched");
        }
    }
}

#[test]
fn a_bad_answer_in_the_middle_keeps_the_text_before_it_and_sends_nothing_more() {
    for by_key in [false, true] {
        let (e, mut c) = Engine::start(&format!("bad-{by_key}"), ClientConfig::default());
        let mut x = c.new_ctx();
        let seqs = typed_in_a_pause(&e, &mut c, &mut x, true, 4);
        e.answer(0, seqs[0], sends("他", "ㄇ"));
        e.answer(0, seqs[1], sends("們", "ㄏ"));
        e.answer(0, 9_999, sends("壞", "壞"));
        std::thread::sleep(Duration::from_millis(20));
        let (f, o) = if by_key { type_key(&mut c, &mut x, H) } else { c.tick(&mut x) };
        assert_eq!((f, text(&o.unwrap())), (addon::APPLY | if by_key { addon::EAT } else { 0 }, ("他們ㄏ".into(), String::new())));
        assert!(!c.connected() && !x.composing());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!((e.conns(), e.wait_keys(5).len()), (1, 5), "no new connection and no other key");
        // And the next key types.
        e.pause(false);
        assert_eq!(text(&type_key(&mut c, &mut x, H).1.unwrap()).1, "ㄘ");
    }
}

#[test]
fn a_sensitive_field_is_not_learned_from_while_keys_are_in_flight() {
    let (e, mut c) = Engine::start("sensitive", ClientConfig::default());
    let mut x = c.new_ctx();
    e.pause(true);
    let key = |c: &mut Client, x: &mut Ctx, caps: u64| c.key(x, H.0, H.1, 0, false, caps, b"kate");
    key(&mut c, &mut x, 0);
    key(&mut c, &mut x, addon::CAP_SENSITIVE);
    // The answers so far end the composition, but not all have come.
    let keys = e.wait_keys(2);
    e.answer(0, keys[0].1, sends("他", ""));
    assert!(tick_until(&mut c, &mut x).1.is_some() && !x.composing());
    // The field says it is an ordinary one again: what is typed now still belongs to what was private.
    key(&mut c, &mut x, 0);
    let keys = e.wait_keys(3);
    assert_eq!(keys.iter().map(|k| k.3).collect::<Vec<_>>(), [true, false, false]);
    e.answer(0, keys[1].1, out_with(""));
    e.answer(0, keys[2].1, out_with(""));
    tick_until(&mut c, &mut x);
    key(&mut c, &mut x, 0);
    assert!(e.wait_keys(4)[3].3, "all answered and nothing composed: a new start");
}

#[test]
fn a_changed_settings_file_waits_until_no_key_is_in_flight() {
    let xdg = tmp("scheme-xdg");
    let (e, c) = Engine::start("scheme", ClientConfig { key_scheme: 0, ..ClientConfig::default() });
    drop(c);
    let mut c = Client::new_with_xdg(Some(e.dir.join("engine.sock")), PathBuf::from("/nonexistent/bopomola-engine"), false, xdg.clone());
    let (mut a, mut b) = (c.new_ctx(), c.new_ctx());
    let seqs = typed_in_a_pause(&e, &mut c, &mut a, false, 2);
    // Another key scheme, one that keeps the full width: taking it over drops the connection.
    // SAFETY: geteuid cannot fail.
    let me = unsafe { libc::geteuid() };
    bopomola_settings_file::write_with(Some(xdg.as_os_str()), None, me, &[("KeyScheme", 2)]).unwrap();
    std::thread::sleep(Duration::from_millis(1_050));
    c.focus_in(&mut b, b"kate");
    assert!(c.connected(), "not while keys are in flight");
    for s in seqs {
        e.answer(0, s, sends("字", ""));
    }
    assert_eq!(text(&tick_until(&mut c, &mut a).1.expect("the answers of a")).0, "字字");
    c.focus_in(&mut b, b"kate");
    assert!(!c.connected(), "at the next focus, without another second's wait");
    std::fs::remove_dir_all(&xdg).unwrap();
}

#[test]
fn an_engine_that_sends_its_answers_drop_by_drop_does_not_hold_the_timer_up() {
    let (e, mut c) = Engine::start("drops", ClientConfig::default());
    let (mut x, mut y) = (c.new_ctx(), c.new_ctx());
    // Twenty answers are owed to a context that was left, and the engine keeps them back; then twenty keys are in flight.
    let old = typed_in_a_pause(&e, &mut c, &mut x, false, 20);
    c.release(&mut x);
    e.pause(false);
    assert_eq!(text(&type_key(&mut c, &mut y, H).1.unwrap()).1, "ㄘ");
    let new = typed_in_a_pause(&e, &mut c, &mut y, false, 20);
    // An old one, 30 ms, and the one that is waited for: every read finds something and then has to wait.
    let mut s = e.conns.lock().unwrap()[0].try_clone().unwrap();
    let engine = std::thread::spawn(move || {
        for (o, n) in old.into_iter().zip(new) {
            send(&mut s, o, &ServerMsg::Out(sends("舊", "")));
            std::thread::sleep(Duration::from_millis(30));
            send(&mut s, n, &ServerMsg::Out(sends("新", "")));
        }
    });
    let mut got = String::new();
    let (by, mut longest) = (Instant::now() + Duration::from_secs(5), Duration::ZERO);
    while got.chars().count() < 20 && Instant::now() < by {
        let t0 = Instant::now();
        let (_, o) = c.tick(&mut y);
        longest = longest.max(t0.elapsed());
        got += &o.map(|o| text(&o).0).unwrap_or_default();
        std::thread::sleep(Duration::from_millis(5));
    }
    engine.join().unwrap();
    assert_eq!(got, "新".repeat(20));
    assert!(longest < Duration::from_millis(150), "one tick took {longest:?}");
}

#[test]
fn new_settings_are_asked_for_after_the_last_answer_only() {
    let old = ClientConfig { config_gen: 1, ..ClientConfig::default() };
    let (e, mut c) = Engine::start("settings", old);
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 4);
    *e.config.lock().unwrap() = ClientConfig { config_gen: 2, ..old };
    let asked = || e.others().iter().filter(|m| *m == "config").count();
    let made_under_the_new = |commit: &str| Out { config_gen: 2, ..sends(commit, "") };
    e.answer(0, seqs[0], Out { config_gen: 1, ..sends("一", "") });
    e.answer(0, seqs[1], made_under_the_new("二"));
    let mut got = text(&tick_until(&mut c, &mut x).1.unwrap()).0;
    assert!(c.connected() && asked() == 0, "keys are still in flight");
    e.answer(0, seqs[2], made_under_the_new("三"));
    e.answer(0, seqs[3], made_under_the_new("四"));
    while got.chars().count() < 4 {
        got += &text(&tick_until(&mut c, &mut x).1.expect("every answer comes")).0;
    }
    assert_eq!((got.as_str(), e.conns(), asked()), ("一二三四", 1, 1));
    assert!(c.connected());
}

#[test]
fn an_engine_that_begins_anew_in_the_middle_gets_no_space_put_in() {
    let (e, mut c) = Engine::start("anew", ClientConfig { cjk_spacing: true, ..ClientConfig::default() });
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 4);
    // Without it: a space between Han and ASCII, also in front of the character that is left to the app.
    e.answer(0, seqs[0], sends("他", ""));
    e.answer(0, seqs[1], Out { handled: false, ..out_with("") });
    // With it: what was composed (`ab`) goes in between, so nothing is known about the character before.
    e.answer(0, seqs[2], sends("他", "ab"));
    e.answer(0, seqs[3], Out { took_over: true, handled: false, ..out_with("") });
    let mut got = String::new();
    while !got.ends_with("abh") {
        got += &text(&tick_until(&mut c, &mut x).1.expect("every answer comes")).0;
    }
    assert_eq!(got, "他 h 他abh");
}

/// A composition whose connection is gone ends at the next event of its context, whatever that is, although another context has connected again.
#[test]
fn every_event_of_a_context_notices_that_its_connection_is_gone() {
    type Event = fn(&mut Client, &mut Ctx) -> (u32, Option<Out>);
    let right_shift = |c: &mut Client, x: &mut Ctx, release: bool| c.key(x, 0xffe2, 62, 0, release, 0, b"kate");
    let events: [(&str, u32, Event); 2] = [
        ("its poll timer", addon::END, |c, x| c.tick(x)),
        ("a click", addon::END, |c, x| c.pick(x, 0, 0, b"kate")),
    ];
    for i in 0..3 {
        let (e, mut c) = Engine::start(&format!("gone-{i}"), ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() });
        let (mut a, mut b) = (c.new_ctx(), c.new_ctx());
        e.pause(true);
        type_key(&mut c, &mut a, H);
        // Something is still being worked out, so the timer of `a` goes on.
        e.answer(0, e.wait_keys(1)[0].1, Out { pending: true, ..out_with("ㄗ") });
        assert!(tick_until(&mut c, &mut a).0 & addon::POLL != 0);
        e.pause(false);
        c.disconnect();
        type_key(&mut c, &mut b, H);
        assert!(c.connected() && a.composing());
        if let Some((what, flags, event)) = events.get(i) {
            assert_eq!(alone(event(&mut c, &mut a)), *flags, "{what}");
        } else {
            assert_eq!(alone(right_shift(&mut c, &mut a, false)), addon::PASS);
            assert_eq!(alone(right_shift(&mut c, &mut a, true)), addon::MODE | addon::END, "the Shift that switches");
        }
        assert!(!a.composing());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(e.others(), [format!("app {}", a.id), format!("app {}", b.id)], "nothing was asked for it");
    }
}

#[test]
fn what_a_key_means_is_worked_out_after_the_answers() {
    let (e, mut c) = Engine::start("meaning", ClientConfig::default());
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, true, 1);
    // Nothing is composed any more, so Ctrl+; is the clipboard of fcitx5 again.
    e.answer(0, seqs[0], out_with(""));
    std::thread::sleep(Duration::from_millis(20));
    let (f, o) = c.key(&mut x, 0x3b, 47, 1 << 2, false, 0, b"kate");
    assert_eq!((f, text(&o.unwrap())), (addon::APPLY, (String::new(), String::new())), "not eaten");
    e.wait_keys(2);
}

#[test]
fn the_first_key_after_a_change_of_owner_keeps_its_space_when_it_is_late() {
    let (e, mut c) = Engine::start("owner", ClientConfig { cjk_spacing: true, ..ClientConfig::default() });
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");
    let first = typed_in_a_pause(&e, &mut c, &mut x, false, 1);
    e.answer(0, first[0], Out { handled: false, ..out_with("") });
    assert_eq!(text(&tick_until(&mut c, &mut x).1.unwrap()).0, "h");
    // The engine says `took_over` to the first key of every new owner; nothing was composed before it here.
    let next = typed_in_a_pause(&e, &mut c, &mut x, false, 1);
    e.answer(0, next[0], Out { took_over: true, ..sends("測", "") });
    assert_eq!(text(&tick_until(&mut c, &mut x).1.unwrap()).0, " 測");
}

#[test]
fn a_key_answered_at_once_behind_a_late_one_follows_what_that_one_composed() {
    let (e, mut c) = Engine::start("behind-late", ClientConfig { cjk_spacing: true, ..ClientConfig::default() });
    let mut x = c.new_ctx();
    c.focus_in(&mut x, b"kate");
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 1);
    e.answer(0, seqs[0], sends("他", "ab"));
    std::thread::sleep(Duration::from_millis(20));
    let (f, o) = std::thread::scope(|s| {
        s.spawn(|| e.answer(0, e.wait_keys(2)[1].1, Out { took_over: true, handled: false, ..out_with("") }));
        type_key(&mut c, &mut x, H)
    });
    // `ab` was never drawn, and the letter is the app's: no space for it, since what is before it is no longer the Han character.
    assert_eq!((f, text(&o.unwrap())), (addon::APPLY, ("他ab".into(), String::new())));
}

/// Right Shift, down and up: English mode with a composition, which this engine answers for.
fn to_english(e: &Engine, c: &mut Client, x: &mut Ctx) {
    std::thread::scope(|s| {
        s.spawn(|| {
            let by = Instant::now() + Duration::from_secs(1);
            loop {
                let asked = e.log.lock().unwrap().iter().find(|(_, _, m)| matches!(m, ClientMsg::SetAscii { .. })).map(|(n, seq, _)| (*n, *seq));
                if let Some((n, seq)) = asked {
                    return e.answer(n, seq, out_with("ㄘ"));
                }
                assert!(Instant::now() < by, "asked for English mode");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        c.key(x, 0xffe2, 62, 0, false, 0, b"kate");
        c.key(x, 0xffe2, 62, 0, true, 0, b"kate");
    });
    assert!(x.ascii() && x.composing());
}

#[test]
fn a_letter_after_the_composition_went_with_its_connection_is_the_apps_in_english_mode() {
    let (e, mut c) = Engine::start("english-gone", ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() });
    let mut x = c.new_ctx();
    type_key(&mut c, &mut x, H);
    to_english(&e, &mut c, &mut x);
    c.disconnect();
    // Sent to the engine it could come back after the next one, which goes straight to the app.
    assert_eq!(alone(type_key(&mut c, &mut x, H)), addon::END);
    assert_eq!(alone(type_key(&mut c, &mut x, ONE)), addon::PASS);
    e.wait_keys(1);
}

#[test]
fn a_page_key_behind_the_answer_that_closed_the_window_is_the_apps() {
    let (e, mut c) = Engine::start("page", ClientConfig::default());
    let mut x = c.new_ctx();
    let window = || Out { candidate_selected: 0, candidate_total: 1, candidates: vec![w("他")], ..out_with("他") };
    let first = typed_in_a_pause(&e, &mut c, &mut x, false, 1);
    e.answer(0, first[0], window());
    tick_until(&mut c, &mut x);
    let next = typed_in_a_pause(&e, &mut c, &mut x, false, 1);
    e.answer(0, next[0], sends("他", ""));
    std::thread::sleep(Duration::from_millis(20));
    let (f, o) = type_key(&mut c, &mut x, (0xff56, 117));
    assert_eq!((f, text(&o.unwrap()).0), (addon::APPLY, "他".into()), "not eaten");
    e.wait_keys(2);
}

#[test]
fn a_character_left_to_the_app_comes_after_the_text_of_the_same_answer() {
    let (e, mut c) = Engine::start("same-answer", ClientConfig::default());
    let mut x = c.new_ctx();
    let seqs = typed_in_a_pause(&e, &mut c, &mut x, false, 1);
    e.answer(0, seqs[0], Out { handled: false, ..sends("他", "") });
    assert_eq!(text(&tick_until(&mut c, &mut x).1.unwrap()).0, "他h");
}

#[test]
fn a_key_that_cannot_be_written_behind_the_others_ends_the_composition() {
    for composing in [false, true] {
        let (e, mut c) = Engine::start(&format!("write-{composing}"), ClientConfig::default());
        let mut x = c.new_ctx();
        typed_in_a_pause(&e, &mut c, &mut x, composing, 2);
        // The engine takes no more, but its end is not closed: there is nothing to read, and a write fails.
        e.conns.lock().unwrap()[0].shutdown(std::net::Shutdown::Read).unwrap();
        let f = alone(type_key(&mut c, &mut x, H));
        assert_eq!(f, addon::EAT | if composing { addon::END } else { addon::CLEAR });
        assert!(!c.connected() && !x.composing() && e.conns() == 1);
        e.pause(false);
        assert_eq!(text(&type_key(&mut c, &mut x, H).1.unwrap()).1, "ㄘ", "typing goes on");
    }
}

/// A window can be open with nothing composed (the symbol menu). What was private before it stays private while it is.
#[test]
fn a_window_with_nothing_composed_keeps_the_private_mark() {
    let (e, mut c) = Engine::start("private-window", ClientConfig::default());
    let mut x = c.new_ctx();
    e.pause(true);
    let key = |c: &mut Client, x: &mut Ctx, caps: u64| c.key(x, H.0, H.1, 0, false, caps, b"kate");
    key(&mut c, &mut x, 0);
    key(&mut c, &mut x, addon::CAP_SENSITIVE);
    let keys = e.wait_keys(2);
    e.answer(0, keys[0].1, out_with("ㄗ"));
    e.answer(0, keys[1].1, Out { candidate_selected: 0, candidate_total: 1, candidates: vec![w("，")], ..out_with("") });
    while tick_until(&mut c, &mut x).0 & addon::POLL != 0 {}
    key(&mut c, &mut x, 0);
    let keys = e.wait_keys(3);
    assert_eq!(keys.iter().map(|k| k.3).collect::<Vec<_>>(), [true, false, false]);
    e.answer(0, keys[2].1, out_with(""));
    tick_until(&mut c, &mut x);
    key(&mut c, &mut x, 0);
    assert!(e.wait_keys(4)[3].3, "closed, and nothing composed");
}
