#![cfg(target_os = "linux")]
//! Integration tests running `bopomola_settings_file::clear::clear_learning_with` and the pages of the words the user added
//! (`bopomola_settings_file::user_words`) against real `PR_SET_DUMPABLE=0` `bopomola-engine` (`--socket` and `--ibus-worker`)
//! processes (LINUX-W2-CLEAR-FCITX §4; docs/spec/user-words.md §6).
//!
//! Run in Linux CI after building `target/release/bopomola-engine` (`--features dev`):
//!   dbus-run-session -- env BOPOMOLA_TEST_ENGINE="$PWD/target/release/bopomola-engine" \
//!     BOPOMOLA_DATA="$PWD" cargo test --release --locked -p bopomola-settings-file \
//!     --test clear_engine -- --ignored --nocapture

use bopomola_settings_file::clear::{clear_learning_with, ClearError};
use bopomola_settings_file::diag::{fetch_diag_with, verify_diag_unchanged_with, DiagError};
use bopomola_settings_file::status::{probe_learning_status_with, LearningStatus};
use bopomola_settings_file::user_words::{Env, Job, Model, Pressed};
use shanjie_win_proto::user_words::Button;
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, ServerMsg};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

fn require_env(name: &str) -> PathBuf {
    let val = std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set when running clear_engine"));
    assert!(!val.is_empty(), "{name} must not be empty");
    PathBuf::from(val)
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn peer_pid(stream: &UnixStream) -> i32 {
    // SAFETY: all-zero ucred is valid.
    let mut c: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: valid socket fd and out pointers.
    let rc = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
    assert_eq!(rc, 0, "SO_PEERCRED failed");
    c.pid
}

fn assert_non_dumpable(pid: i32) {
    assert!(pid > 0, "expected positive engine pid, got {pid}");
    let err = std::fs::read(format!("/proc/{pid}/environ")).expect_err("expected PR_SET_DUMPABLE=0 engine /proc/<pid>/environ to deny access");
    assert_eq!(err.kind(), ErrorKind::PermissionDenied, "expected PermissionDenied on /proc/{pid}/environ, got {err:?}");
}

fn kill_pid(pid: i32) {
    if pid <= 0 {
        return;
    }
    // SAFETY: sending SIGTERM to the test's own engine pid learned via SO_PEERCRED.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        // SAFETY: kill(pid, 0) existence probe.
        if unsafe { libc::kill(pid, 0) } != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct TempEnv {
    root: PathBuf,
    run: PathBuf,
    data: PathBuf,
    config: PathBuf,
}

impl TempEnv {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let root = PathBuf::from("/tmp").join(format!("bpm-ce-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        let run = root.join("r");
        let data = root.join("d");
        let config = root.join("c");
        for d in [&root, &run, &data, &config] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self { root, run, data, config }
    }

    fn seed_learning_file(&self) -> PathBuf {
        let base = self.data.join("bopomola");
        let learn = base.join("learning");
        std::fs::create_dir_all(&learn).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&learn, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = learn.join("learning.tsv");
        std::fs::write(&file, "#shanjie-learning v1\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        file
    }
}

impl TempEnv {
    /// `userwords.tsv` with three words and a line that is not one, beside `learning.tsv`; returns their folder.
    fn seed_words(&self) -> PathBuf {
        let dir = self.seed_learning_file().parent().unwrap().to_owned();
        write_words(&dir, "ㄩㄝˋ ㄒㄧㄣ\t閱心\nㄘㄜˋ ㄕˋ\t測試\nnot a word\nㄕㄢˋ ㄐㄧㄝˇ\t善解\n");
        dir
    }

    fn words(&self) -> Env {
        Env::new(Some(self.run.as_os_str()), Some(self.data.as_os_str()), None, euid())
    }
}

const WORDS_HEAD: &str = "#shanjie-userwords v1\n";

fn write_words(dir: &Path, lines: &str) {
    let file = dir.join("userwords.tsv");
    std::fs::write(&file, format!("{WORDS_HEAD}{lines}")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Runs a job of the pages and those that follow it.
fn drive(m: &mut Model, job: Option<Job>, at: &Env) {
    let mut next = job;
    while let Some(job) = next {
        next = m.finished(job.run(at));
    }
}

fn opened(at: &Env) -> Model {
    let mut m = Model::default();
    let job = m.open();
    drive(&mut m, job, at);
    m
}

fn shown(m: &Model) -> Vec<String> {
    m.rows().iter().map(|w| w.word().to_string()).collect()
}

fn notices(m: &Model) -> Vec<String> {
    m.view().unwrap().notices.iter().map(|n| n.text.to_string()).collect()
}

fn try_again(m: &mut Model, at: &Env) {
    let Pressed::Start(job) = m.press(Button::ReadFileAgain) else { panic!("a job") };
    drive(m, Some(job), at);
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct PidGuard(i32);

impl Drop for PidGuard {
    fn drop(&mut self) {
        kill_pid(self.0);
    }
}

fn recv_frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut head = [0u8; 4];
    s.read_exact(&mut head).ok()?;
    let n = proto::frame_len(head)?;
    let mut frame = vec![0u8; n];
    frame[..4].copy_from_slice(&head);
    s.read_exact(&mut frame[4..]).ok()?;
    Some(frame)
}

fn wait_welcome(sock: &Path, limit: Duration) -> (i32, ClientConfig) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Ok(mut s) = UnixStream::connect(sock) {
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
            let pid = peer_pid(&s);
            let hello = proto::encode_client(
                1,
                &ClientMsg::Hello { build_hash: proto::BUILD_HASH, pid: std::process::id(), tid: 0, app_id: Vec::new() },
            )
            .unwrap();
            if s.write_all(&hello).is_ok() {
                if let Some(frame) = recv_frame(&mut s) {
                    if let Some((1, ServerMsg::Welcome { config, .. })) = proto::decode_server(&frame) {
                        return (pid, config);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("engine at {} did not return Welcome within {limit:?}", sock.display());
}

fn spawn_socket_engine(engine: &Path, data_root: &Path, env: &TempEnv) {
    let st = Command::new(engine)
        .arg("--socket")
        .env_clear()
        .env("HOME", &env.root)
        .env("XDG_RUNTIME_DIR", &env.run)
        .env("XDG_DATA_HOME", &env.data)
        .env("XDG_CONFIG_HOME", &env.config)
        .env("BOPOMOLA_DATA", data_root)
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status()
        .expect("failed to start bopomola-engine --socket");
    assert!(st.success(), "bopomola-engine --socket parent exited with {st}");
}

/// A private `ibus-daemon`, and an engine on it.
fn spawn_ibus_worker(engine: &Path, data_root: &Path, env: &TempEnv) -> (ChildGuard, ChildGuard) {
    let ibus_sock = env.root.join("ibus-bus.sock");
    let ibus_addr = format!("unix:path={}", ibus_sock.display());
    let daemon = Command::new("ibus-daemon")
        .args(["--single", "--panel=disable", "--config=disable", "--cache=none", &format!("--address={ibus_addr}")])
        .env("IBUS_ADDRESS", &ibus_addr)
        .env("HOME", &env.root)
        .env("XDG_RUNTIME_DIR", &env.run)
        .env("XDG_DATA_HOME", &env.data)
        .env("XDG_CONFIG_HOME", &env.config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start private ibus-daemon (run under dbus-run-session)");
    let daemon_guard = ChildGuard(Some(daemon));

    let bus_deadline = Instant::now() + Duration::from_secs(10);
    while !ibus_sock.exists() && Instant::now() < bus_deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ibus_sock.exists(), "private ibus-daemon did not create bus socket");

    let worker = Command::new(engine)
        .arg("--ibus-worker")
        .env_clear()
        .env("IBUS_ADDRESS", &ibus_addr)
        .env("HOME", &env.root)
        .env("XDG_RUNTIME_DIR", &env.run)
        .env("XDG_DATA_HOME", &env.data)
        .env("XDG_CONFIG_HOME", &env.config)
        .env("BOPOMOLA_DATA", data_root)
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to start bopomola-engine --ibus-worker");
    (daemon_guard, ChildGuard(Some(worker)))
}

#[test]
#[ignore]
fn socket_engine_normal_clear_removes_learning_file() {
    let engine = require_env("BOPOMOLA_TEST_ENGINE");
    let data_root = require_env("BOPOMOLA_DATA");
    let env = TempEnv::new("sock-ok");
    let learn_file = env.seed_learning_file();

    spawn_socket_engine(&engine, &data_root, &env);
    let sock = env.run.join("bopomola/engine.sock");
    let (pid, cfg) = wait_welcome(&sock, Duration::from_secs(90));
    let _guard = PidGuard(pid);

    assert_non_dumpable(pid);
    assert_eq!(cfg.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE, 0, "expected store-holding engine");
    assert!(learn_file.exists());
    assert_eq!(probe_learning_status_with(Some(env.run.as_os_str()), euid()), LearningStatus::Ok);
    assert_eq!(fetch_diag_with(Some(env.run.as_os_str()), euid()).err(), Some(DiagError::Empty));

    assert_eq!(
        clear_learning_with(Some(env.run.as_os_str()), Some(env.data.as_os_str()), None, euid()),
        Ok(())
    );
    assert!(!learn_file.exists(), "learning.tsv must be removed by online clear");
}

#[test]
#[ignore]
fn socket_engine_memory_only_refuses_and_preserves_disk() {
    let engine = require_env("BOPOMOLA_TEST_ENGINE");
    let data_root = require_env("BOPOMOLA_DATA");
    let env = TempEnv::new("sock-mem");
    let learn_file = env.seed_learning_file();

    // Hold `engine.lock` before starting the engine so it falls back to memory-only mode.
    let lock_path = env.data.join("bopomola/engine.lock");
    let lock_file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path).unwrap();
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    // SAFETY: valid file descriptor owned here.
    assert_eq!(unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);

    spawn_socket_engine(&engine, &data_root, &env);
    let sock = env.run.join("bopomola/engine.sock");
    let (pid, cfg) = wait_welcome(&sock, Duration::from_secs(90));
    let _guard = PidGuard(pid);

    assert_non_dumpable(pid);
    assert_ne!(
        cfg.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE,
        0,
        "expected memory-only engine when engine.lock is pre-held"
    );
    assert_eq!(probe_learning_status_with(Some(env.run.as_os_str()), euid()), LearningStatus::Unavailable);

    assert_eq!(
        clear_learning_with(Some(env.run.as_os_str()), Some(env.data.as_os_str()), None, euid()),
        Err(ClearError::EngineRefused)
    );
    assert!(learn_file.exists(), "memory-only engine refusal must not fall back to offline deletion");
    drop(lock_file);
}

#[test]
#[ignore]
fn ibus_worker_clear_removes_learning_file_and_unlinks_socket_on_exit() {
    let engine = require_env("BOPOMOLA_TEST_ENGINE");
    let data_root = require_env("BOPOMOLA_DATA");
    let env = TempEnv::new("ibus-ok");
    let learn_file = env.seed_learning_file();

    let (mut daemon_guard, mut worker_guard) = spawn_ibus_worker(&engine, &data_root, &env);

    let ctrl_sock = env.run.join("bopomola/ibus.sock");
    let (pid, cfg) = wait_welcome(&ctrl_sock, Duration::from_secs(90));
    assert_non_dumpable(pid);
    assert_eq!(cfg.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE, 0, "expected store-holding IBus worker");
    assert!(learn_file.exists());
    assert_eq!(probe_learning_status_with(Some(env.run.as_os_str()), euid()), LearningStatus::Ok);
    assert_eq!(fetch_diag_with(Some(env.run.as_os_str()), euid()).err(), Some(DiagError::Empty));

    // Trigger a settings hot-reload so `fetch_diag_with` observes `event=settings_reload` on `ibus.sock`.
    let conf_dir = env.config.join("bopomola");
    std::fs::create_dir_all(&conf_dir).unwrap();
    std::fs::set_permissions(&conf_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let conf_path = conf_dir.join("settings.conf");
    std::fs::write(&conf_path, "DiagLog=1\nPrediction=0\n").unwrap();
    std::fs::set_permissions(&conf_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let diag_deadline = Instant::now() + Duration::from_secs(8);
    let snap = loop {
        match fetch_diag_with(Some(env.run.as_os_str()), euid()) {
            Ok(s) => break s,
            Err(DiagError::Empty) if Instant::now() < diag_deadline => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => panic!("unexpected fetch_diag_with error on ibus.sock: {e:?}"),
        }
    };
    assert!(snap.text.contains("event=settings_reload"), "expected settings_reload event in ibus.sock diag");
    assert!(snap.tokens[0].is_some() && snap.tokens[1].is_none());
    assert_eq!(
        verify_diag_unchanged_with(Some(env.run.as_os_str()), euid(), &snap.tokens),
        Ok(true)
    );

    // Must succeed without `/proc/<pid>/root` EACCES false failure.
    assert_eq!(
        clear_learning_with(Some(env.run.as_os_str()), Some(env.data.as_os_str()), None, euid()),
        Ok(())
    );
    assert!(!learn_file.exists(), "learning.tsv must be removed by IBus online clear");

    // Shut down ibus-daemon cleanly -> worker exits 0 and UnlinkGuard removes ibus.sock.
    if let Some(mut d) = daemon_guard.0.take() {
        let _ = d.kill();
        let _ = d.wait();
    }
    if let Some(mut w) = worker_guard.0.take() {
        let status = w.wait().expect("failed to wait for --ibus-worker");
        assert!(status.success(), "expected clean --ibus-worker exit after bus close, got {status}");
    }
    assert!(!ctrl_sock.exists(), "ibus.sock must be unlinked on clean worker exit");
    assert_eq!(probe_learning_status_with(Some(env.run.as_os_str()), euid()), LearningStatus::NotRunning);
    assert_eq!(fetch_diag_with(Some(env.run.as_os_str()), euid()).err(), Some(DiagError::NoLiveEngine));
}

/// Lists, removes, deletes the line that is not used, tries a file again that broke, and clears; what was learned stays.
#[test]
#[ignore]
fn the_words_the_user_added_are_managed_through_the_socket_engine() {
    let engine = require_env("BOPOMOLA_TEST_ENGINE");
    let data_root = require_env("BOPOMOLA_DATA");
    let env = TempEnv::new("words");
    let dir = env.seed_words();
    let file = dir.join("userwords.tsv");
    let on_disk = || std::fs::read_to_string(&file).unwrap();
    spawn_socket_engine(&engine, &data_root, &env);
    let (pid, _) = wait_welcome(&env.run.join("bopomola/engine.sock"), Duration::from_secs(90));
    let _guard = PidGuard(pid);
    assert_non_dumpable(pid);

    let at = env.words();
    let mut m = opened(&at);
    assert_eq!(shown(&m), ["善解", "測試", "閱心"]);
    assert_eq!((notices(&m), m.summary().as_ref()), (vec!["有 1 行沒有使用。".to_owned()], "3 個"));
    let rows = m.rows();
    // Two at once: the places in the list move after the first.
    let job = m.remove(&rows[0]);
    assert!(m.remove(&rows[2]).is_none());
    drive(&mut m, job, &at);
    assert_eq!((shown(&m), m.said()), (vec!["測試".to_owned()], None));
    assert_eq!(on_disk(), format!("{WORDS_HEAD}ㄘㄜˋ ㄕˋ\t測試\nnot a word\n"));

    let Pressed::Ask(q) = m.press(Button::DiscardLines) else { panic!("a question") };
    let job = m.accept(&q);
    drive(&mut m, job, &at);
    assert_eq!((m.said(), notices(&m).len()), (Some("已刪除。"), 0));
    assert_eq!(on_disk(), format!("{WORDS_HEAD}ㄘㄜˋ ㄕˋ\t測試\n"));

    // Broken while in use: the first removal finds out.
    std::fs::write(&file, "nonsense\n").unwrap();
    let last = m.rows().remove(0);
    let job = m.remove(&last);
    drive(&mut m, job, &at);
    assert_eq!((m.said(), m.summary().as_ref()), (Some("沒有移除，自訂詞的檔案現在不能用。"), "1 個，檔案有問題"));
    try_again(&mut m, &at);
    assert_eq!(m.said(), Some("還是不能用。"));
    write_words(&dir, "ㄩㄝˋ ㄒㄧㄣ\t閱心\n");
    try_again(&mut m, &at);
    assert_eq!((shown(&m), m.said()), (vec!["閱心".to_owned()], None));

    let q = m.ask_clear().unwrap();
    let job = m.accept(&q);
    drive(&mut m, job, &at);
    assert_eq!((m.said(), shown(&m).len()), (Some("已清除自訂詞。"), 0));
    assert!(!file.exists() && dir.join("learning.tsv").exists());
}

/// The engine that did not get the lock has no list, and does not hide the one of the other. Without any engine, clearing deletes the files.
#[test]
#[ignore]
fn of_two_real_engines_the_one_with_the_lock_has_the_words() {
    let engine = require_env("BOPOMOLA_TEST_ENGINE");
    let data_root = require_env("BOPOMOLA_DATA");
    let env = TempEnv::new("words2");
    let dir = env.seed_words();
    let at = env.words();

    let ibus = spawn_ibus_worker(&engine, &data_root, &env);
    let (_, first) = wait_welcome(&env.run.join("bopomola/ibus.sock"), Duration::from_secs(90));
    assert_eq!(first.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE, 0, "the first engine has the lock");
    spawn_socket_engine(&engine, &data_root, &env);
    let (pid, second) = wait_welcome(&env.run.join("bopomola/engine.sock"), Duration::from_secs(90));
    let socket = PidGuard(pid);
    assert_ne!(second.learning_status_flags & proto::LEARNING_STATUS_UNAVAILABLE, 0, "the second has not");
    let mut m = opened(&at);
    assert_eq!(shown(&m), ["善解", "測試", "閱心"]);
    let middle = m.rows().remove(1);
    let job = m.remove(&middle);
    drive(&mut m, job, &at);
    assert_eq!((shown(&m), m.said()), (vec!["善解".to_owned(), "閱心".to_owned()], None));

    // Only the one without the file is left. It lives, so nothing can be cleared behind its back.
    drop(ibus);
    let m = opened(&at);
    assert_eq!((m.summary().as_ref(), shown(&m).len(), m.can_clear()), ("無法使用", 0, false));
    assert!(dir.join("userwords.tsv").exists());

    drop(socket);
    let mut m = opened(&at);
    assert_eq!((m.summary().as_ref(), notices(&m)), ("讀不到", vec!["請先切換到善解輸入法，再回到這裡。".to_owned()]));
    let q = m.ask_clear().unwrap();
    let job = m.accept(&q);
    drive(&mut m, job, &at);
    assert_eq!(m.said(), Some("已清除自訂詞。"));
    assert!(!dir.join("userwords.tsv").exists() && dir.join("learning.tsv").exists());
}
