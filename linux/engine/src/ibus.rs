//! The IBus entry (LINUX-C1 §2.2 items 3-4, LINUX-C2S, LINUX-C2; docs/spec/linux.md §2): the worker `bopomola-engine --ibus-worker`, run
//! by the supervisor (`--ibus`, started by ibus-daemon from the component's `<exec>`), connects to the IBus bus (`IBUS_ADDRESS`
//! only), owns `org.freedesktop.IBus.Bopomola` and serves `org.freedesktop.IBus.Factory`; each `CreateEngine` adds one
//! `org.freedesktop.IBus.Engine` object. Keys go to the shared `engine.rs` (the Windows host's state machine) and its `Out` becomes
//! preedit, lookup table and commit signals; the entry computes nothing itself. Every call that may learn takes its `LearnAuth` from
//! the object's privacy gate at that moment (`privacy`, LINUX-C2S §2.1); learning opens under the cross-session lock (`learnlock`,
//! §2.2); the settings file is watched and hot-reloaded (§2.3). A worker the supervisor restarted retries re-selecting the engine
//! for up to 5 s until ibus-daemon creates an engine object again (§2.4 item 1, `SET_GLOBAL_ENGINE_ON_RESTART`), logging one
//! token line per round to stderr and the journal. The restart diagnostics (`restartlog`, LINUX-C2S-HEAL step 0) write a `ready`
//! line, and in a restarted worker per-object `first=` lines and one `keys` line, through the same path. R2: no typed text,
//! candidate or key reaches stderr, a log or an error.
//!
//! LINUX-C2 (docs/spec/linux.md §2.2-§2.5): the entry also owns the Chinese/English flag of each engine object (the core
//! only keeps the ASCII state of a composition), shows the passive prediction row, pushes background rerank and prediction results to
//! the screen by polling `engine::poll` when a job finished (`done`) and every 15 ms, and tells the daemon the `InputMode` property. The core computes the
//! composition, the candidates and the prediction; the entry only formats and keeps the flag. None of these paths runs at the
//! `PasswordOrPin` level, and every core call they make takes its `LearnAuth` from the gate like a key does.

use crate::engine::{self, Answer, LearnAuth};
use crate::profile::{AppIdentity, ClientPolicy};
use crate::rerank::Owner;
use bopomola_engine::bell;
use bopomola_engine::cjk_spacing::{self, LastCharKind};
use bopomola_engine::done::{self, Done};
use bopomola_engine::marking::{Marks, When};
use bopomola_engine::notready_buf::{self, NotReadyBuf, PushOutcome, RegisterOutcome, ReplayRegistry};
use bopomola_engine::ordered_props::serve_ordered;
use bopomola_engine::privacy::Gate;
use bopomola_engine::restartlog::{self as rl, Answered, Diag, First};
use bopomola_engine::round::Round;
use bopomola_engine::shift_keys::{Seen, ShiftKeys};
use bopomola_engine::shift_tap::side_allowed;
use bopomola_engine::watchdog::{self, Busy};
use bopomola_engine::startup::{self, Prepared};
use bopomola_engine::{config, ibus_types as t, keys, reload, socket};
use bopomola_settings_file as sf;
use shanjie_core::ffi as core_ffi;
use shanjie_win_proto::settings as ws;
use shanjie_win_proto::wipe::Zeroed;
use shanjie_win_proto::{self as proto, Accept, ClientMsg, HostSession, Key, Out, PollResult, ServerMsg};
use std::borrow::Cow;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};
use zbus::{interface, ObjectServer};

pub const BUS_NAME: &str = "org.freedesktop.IBus.Bopomola";
const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";
const ENGINE_NAME: &str = "bopomola";
/// All IBus input contexts share one connection id; each engine object is one context (`Owner.ctx`).
const CONN: u64 = 1;
static NEXT_ENGINE: AtomicU64 = AtomicU64::new(1);
/// Key scheme 1 or 2 is in force (read from the settings file before any engine object exists): combined with `layout() <= 1`, decides whether the full-width property is registered.
static SCHEME_FW: AtomicBool = AtomicBool::new(false);
/// Simplified Chinese output is in force (read from the settings file before any engine object exists; updated on hot-reload).
static SIMPLIFIED: AtomicBool = AtomicBool::new(false);
/// Keyboard layout (`0`..=`3`, mirrored from `config::load()` and every hot-reload for `NotReadyBuf` digit gating; `SEC-03`).
static LAYOUT: AtomicU8 = AtomicU8::new(0);
/// `Shift + Enter` commit-only mode (read from `settings.conf` at startup and updated unconditionally on every hot-reload).
static SHIFT_ENTER_COMMIT_ONLY: AtomicBool = AtomicBool::new(false);
/// Non-blocking channel from IBus `PropertyActivate("SimplifiedOutput")` and `Ctrl+Alt+G` to the reloader thread (`SEC-01`).
type SimplifiedWriteMeta = Option<(ObjectServer, OwnedObjectPath)>;
static SIMPLIFIED_WRITER: OnceLock<reload::WriteChannel<bool, SimplifiedWriteMeta>> = OnceLock::new();
/// Bounded registry of engine objects with buffered `NotReady` keys awaiting the single sequential drain thread (leaf lock L7; `SEC-01`).
static REPLAY_REG: Mutex<ReplayRegistry<ObjectServer, OwnedObjectPath>> = Mutex::new(ReplayRegistry::new());
/// Shared timestamp captured once right when `engine::install_with_learning` completes so background and foreground
/// replay paths judge `BUF_TTL` against the same readiness instant.
static READY_AT: OnceLock<Instant> = OnceLock::new();

fn replay_now() -> Instant {
    READY_AT.get().copied().unwrap_or_else(Instant::now)
}

fn notready_ttl() -> Duration {
    #[cfg(feature = "dev")]
    {
        static TTL: OnceLock<Duration> = OnceLock::new();
        *TTL.get_or_init(|| {
            std::env::var("BOPOMOLA_TEST_BUF_TTL_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&ms| ms > 0)
                .map(|ms| Duration::from_millis(ms.min(60_000)))
                .unwrap_or(notready_buf::BUF_TTL)
        })
    }
    #[cfg(not(feature = "dev"))]
    {
        notready_buf::BUF_TTL
    }
}

fn drain_pending_replays(pending: Vec<(ObjectServer, OwnedObjectPath)>, ready_at: Instant) {
    for (server, path) in pending {
        zbus::block_on(async {
            let Ok(r) = server.interface::<_, Engine>(ObjectPath::from(&path)).await else { return };
            let mut g = r.get_mut().await;
            let _busy = Busy::enter();
            g.replay_notready(r.signal_emitter(), ready_at).await;
            g.flush(r.signal_emitter()).await;
        });
    }
}

fn full_width_allowed() -> bool {
    SCHEME_FW.load(Ordering::Acquire) && layout() <= 1
}

fn simplified() -> bool {
    SIMPLIFIED.load(Ordering::Acquire)
}

fn layout() -> u8 {
    if engine::ready() {
        engine::client_config().layout
    } else {
        LAYOUT.load(Ordering::Acquire)
    }
}

fn replay_register(server: ObjectServer, path: OwnedObjectPath) -> RegisterOutcome {
    REPLAY_REG.lock().unwrap_or_else(|e| e.into_inner()).register(server, path)
}

fn replay_unregister(path: &OwnedObjectPath) {
    REPLAY_REG.lock().unwrap_or_else(|e| e.into_inner()).unregister(path);
}

pub(crate) fn shift_enter_commit_only() -> bool {
    SHIFT_ENTER_COMMIT_ONLY.load(Ordering::Acquire)
}

/// `FocusId` (LINUX-C2S §2.1 item 4, probe P2). Stays false: with it true ibus-daemon serves every input context with one engine
/// object (so the per-object privacy state would be shared) and calls `FocusInId` instead of `FocusIn`. The X11 program-name
/// gate needs per-context state first (follow-up slice LINUX-C2S2); this slice does no name matching.
const FOCUS_ID: bool = false;

/// Re-select the engine after a restart (LINUX-C2S §2.4 item 1): ibus-daemon does not recreate the engine objects for a new
/// Factory by itself (probe P1). A restarted worker (`--restarted`; never on the first start), on its own thread so the Factory
/// keeps being served, checks at 0, 0.25, 0.5, 1, 2, 3, 4 and 5 s after joining the bus until our Factory has received a
/// `CreateEngine`: it reads `GlobalEngine` and calls `SetGlobalEngine("bopomola")` only when it is unset; `bopomola` (the dead
/// engine not yet dropped) or unreadable skips the round, another name stops for good (`ibus_types::reselect_rounds`). Retried
/// because one call was missed on IBus 1.5.35 (revised 2026-12-10). Each call waits at most `RESELECT_CALL_TIMEOUT`; each round
/// writes one token line to stderr and to the journal (`bopomola-engine`).
const SET_GLOBAL_ENGINE_ON_RESTART: bool = true;
const RESELECT_CALL_TIMEOUT: Duration = Duration::from_secs(1);
/// Timestamp (ms since `JOINED`) of the Factory's first successful `CreateEngine`, or `t::CREATED_UNSET` before it (`SEC-07`).
static CREATED_MS: AtomicU64 = AtomicU64::new(t::CREATED_UNSET);
/// Set on the worker's first `FocusIn` (or `FocusInId`) so `reselect_rounds_with_focus` knows focus attached (`SEC-07`).
static FOCUSED: AtomicBool = AtomicBool::new(false);
/// When the worker joined the bus (set right after it did); the reselection, the restart diagnostics and their `ms=` count from it.
static JOINED: OnceLock<Instant> = OnceLock::new();
/// The restart diagnostics (LINUX-C2S-HEAL step 0, `restartlog`); `run` sets whether this worker was restarted before joining.
static DIAG: Mutex<Diag> = Mutex::new(Diag::new(false));
/// journald's native socket; fixed, never from the environment (ibus-daemon starts components with stderr on /dev/null).
#[cfg(target_os = "linux")]
const JOURNAL_SOCKET: &str = "/run/systemd/journal/socket";

/// The folder holding `data/` (lexicon, packs, lm): the installed `/usr/share/bopomola`; a development build reads
/// `BOPOMOLA_DATA` first.
fn data_root() -> PathBuf {
    #[cfg(feature = "dev")]
    if let Some(d) = std::env::var_os("BOPOMOLA_DATA") {
        return PathBuf::from(d);
    }
    PathBuf::from("/usr/share/bopomola")
}

/// Only the environment: the supervisor cleared `PATH`, so there is no `ibus address` fallback.
fn ibus_address() -> Option<String> {
    std::env::var_os("IBUS_ADDRESS").and_then(|a| a.into_string().ok()).filter(|a| !a.is_empty())
}

fn policy() -> ClientPolicy {
    // No app identity on IBus in this slice (docs/spec/linux.md §5); no left context is read.
    ClientPolicy { allow_left_context: false, is_app_container: false, identity: AppIdentity { is_builtin_chat: false, app_id_hash: None } }
}

/// While a rerank or prediction is pending the timer asks the shared engine whenever a job finished (`JOBS_DONE`), and at least this
/// often: a finish can go unseen (`engine::poll` found the engine lock taken), and a passive row's hold has to end.
const TICK: Duration = Duration::from_millis(15);
/// Advanced by the job threads of the shared engine (`engine::set_job_done_sink`).
static JOBS_DONE: Done = Done::new();
/// How long a shown passive prediction row stays while its replacement is being computed (docs/spec/windows-tip.md §3.15).
const INERTIA: Duration = Duration::from_millis(100);

/// The daemon understands `IBUS_ATTR_TYPE_HINT` (IBus 1.5.33 or later); set once at startup from `/usr/bin/ibus version`.
static TYPE_HINT: OnceLock<bool> = OnceLock::new();

fn type_hint() -> bool {
    TYPE_HINT.get().copied().unwrap_or(false)
}

/// The version of the installed IBus, from `/usr/bin/ibus version` ("IBus 1.5.29"); an absolute path, because the supervisor starts
/// the worker without `PATH` (as for `ibus address`). `None` (an unknown, old version) when it cannot be run, exits with an error,
/// or prints something `parse_version` does not recognise.
fn ibus_version() -> Option<(u32, u32, u32)> {
    let out = std::process::Command::new("/usr/bin/ibus")
        .arg("version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    t::parse_version(&String::from_utf8_lossy(&out.stdout))
}

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Reads the Double Pinyin payload outside `SHARED` (LINUX-W2-PARITY §3.3): custom scheme bytes when `ShuangpinScheme == 2`
/// and the hardened reader succeeds, otherwise the built-in scheme (`Builtin(0)` Microsoft fail-closed on missing/refused file).
pub(crate) fn shuangpin_payload(s: &shanjie_win_proto::settings::Settings) -> engine::ShuangpinPayload {
    match config::load_shuangpin_custom(s) {
        Some(bytes) => engine::ShuangpinPayload::Custom(bytes),
        None => engine::ShuangpinPayload::builtin_of(s),
    }
}

/// Returns freed glibc heap pages back to the OS (`SEC-3B-07`). No-op on non-glibc targets.
fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases free heap pages to the OS.
        unsafe {
            let _ = libc::malloc_trim(0);
        }
    }
}

/// How long a key waits out `Busy` (another holder of `SHARED`, such as the idle trim) before it is answered as such: a key
/// answered `Busy` goes to the app. IBus and the fcitx5 socket (`serve.rs`, inside the client's 500 ms reply deadline) both use it;
/// the Windows TIP retries the same way within its 500 ms reply deadline.
pub(crate) const KEY_BUSY_BUDGET: Duration = Duration::from_millis(200);
pub(crate) const KEY_BUSY_BACKOFF: Duration = Duration::from_millis(2);

/// Whether the process's idle memory-trim thread is running (or being started).
static TRIM_THREAD: AtomicBool = AtomicBool::new(false);

/// Starts the process's single idle memory-trim thread (`SEC-3B-07`). Shared by both `--ibus-worker` and `--socket`: called once
/// by `load_and_install` and again on every key, so a spawn the OS refused at startup is retried; a running thread makes it one
/// atomic load. At most one thread ever runs: the flag is claimed before the spawn and given back only when the spawn failed.
pub(crate) fn spawn_idle_trim_thread() {
    if TRIM_THREAD.load(Ordering::Acquire) || TRIM_THREAD.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().spawn(|| {
        let mut marks = engine::IdleMarks::default();
        loop {
            crate::guard::run((), || {
                std::thread::sleep(std::time::Duration::from_secs(30));
                let now = engine::now_secs();
                engine::memory_round(&mut marks, now, |marks| engine::idle_trim(marks, now, trim_allocator));
            });
        }
    });
    if spawned.is_err() {
        TRIM_THREAD.store(false, Ordering::Release);
    }
}

/// Loads, sets the rerank threads, opens learning under the lock, installs, and starts the settings watcher (LINUX-C2S §2.2 item 5,
/// §2.3; LINUX-MT-2). Also the `--socket` entry's loading thread (LINUX-C4 §2.1 item 1). `s` and `stamp` come from `config::load()`
/// read by the caller: on IBus, `run` reads them before any engine object can exist (LINUX-C8: `SCHEME2` is set from them first).
/// On IBus (`Some(restarted)`) it then writes the `ready` line (LINUX-C2S-HEAL step 0), on the first start too; the `--socket` entry
/// passes `None` and writes none (that line times the IBus worker's bus join, which the socket entry does not have).
pub(crate) fn load_and_install(
    s: shanjie_win_proto::settings::Settings,
    extras: config::LinuxExtras,
    stamp: Option<bopomola_engine::reload::Stamp>,
    restarted: Option<bool>,
) {
    // SEC-04: initialize diagnostics before data-dir / OpenCC load so startup opencc_load errors are never wiped.
    crate::diag::init(s.diag_log);
    let dir = data_root();
    // SEC-07: pin `<data_root>` unconditionally before startup load & install; lazily load OpenCC tables strictly outside `SHARED`.
    engine::init_data_dir(&dir);
    // OPENCC-PIN-1: the idle-trim thread may already run (keys start it); the pin is dropped once `install_with_learning` publishes
    // the setting.
    let simplified_pin = engine::preload_simplified(s.simplified_output);
    let payload = shuangpin_payload(&s);
    // LINUX-MT-2 (docs/spec/linux.md §2): on 4 or more CPUs the engine that gets installed (the one warm-up returns, which may be a
    // reloaded one) runs its small-model products on 4 threads; the value is read back and printed, which the E2E checks. A rebuild
    // on a settings reload gets the same count (the Reloader below).
    let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    let prepared = startup::prepare(
        cpus,
        || engine::load_with_settings_with_payload(&dir, &s, &payload),
        |e| engine::warmed_with_settings_with_payload(&dir, &s, e, &payload),
        |e| {
            // SAFETY: `e` is the live engine warm-up returned, used by this thread alone until it is installed below. A non-zero
            // code (the pool's threads could not start) leaves it at 1, which the read-back shows.
            let _ = unsafe { core_ffi::shanjie_engine_set_rerank_threads(e, 4) };
        },
        |e| {
            let mut n = 0u32;
            // SAFETY: as above; `n` is a valid out parameter.
            if unsafe { core_ffi::shanjie_engine_rerank_threads(e, &mut n) } == 0 {
                n
            } else {
                0
            }
        },
    );
    let (e, threads) = match prepared {
        Prepared::LoadFailed => {
            bopomola_engine::say!("bopomola-engine: model load failed");
            std::process::exit(5);
        }
        Prepared::WarmFailed => {
            bopomola_engine::say!("bopomola-engine: warm-up failed");
            std::process::exit(5);
        }
        Prepared::Ready { engine, threads } => (engine, threads),
    };
    bopomola_engine::say!("bopomola-engine: rerank threads {threads} (parallelism {cpus})");
    // MEM-MODE-SWITCH-1: the load mode the engine took, as one line to stderr and the journal (docs/spec/linux.md §2).
    engine::set_asset_mode_sink(asset_mode_sink);
    // LINUX-WAKE-1: ask as soon as a background job finished: the timers of the engine objects here, the owner's client there.
    engine::set_job_done_sink(if restarted.is_some() {
        |_, _| JOBS_DONE.bump()
    } else {
        |_, owner| bell::BELLS.ring(owner.conn)
    });
    // SAFETY: `e` is live and used by this thread only, not installed yet.
    unsafe { engine::report_asset_mode(e, &s, "startup") };
    // The process's sole `ShanjieShared`, for rebuilds on hot reload (held by the watcher thread), taken before install.
    // SAFETY: `e` is live and not yet shared with any other thread.
    let shared = unsafe { engine::share(e) };
    let learning = open_learning(e);
    LAYOUT.store(s.layout, Ordering::Release);
    SHIFT_ENTER_COMMIT_ONLY.store(extras.shift_enter_commit_only, Ordering::Release);
    engine::install_with_learning(e, &s, learning);
    drop(simplified_pin);
    // Keys stop being NotReady here. 0 ms when the models were ready before the worker joined the bus.
    let ready_at = *READY_AT.get_or_init(Instant::now);
    if let Some(restarted) = restarted {
        record(rl::ready_line(JOINED.get().map_or(0, |j| j.elapsed().as_millis()), restarted));
        // SEC-01: acquire leaf lock L7 strictly after `engine::install_with_learning` released `SHARED` (L3);
        // spawn at most ONE thread to drain buffered objects sequentially (eliminates thread-DoS and Busy contention).
        // If OS thread creation fails, fall back inline on this load thread so accepted keys are never stranded.
        let pending = REPLAY_REG.lock().unwrap_or_else(|e| e.into_inner()).mark_ready_and_take();
        if !pending.is_empty() {
            let slot = std::sync::Arc::new(Mutex::new(Some(pending)));
            let worker_slot = std::sync::Arc::clone(&slot);
            if std::thread::Builder::new()
                .spawn(move || {
                    crate::guard::run((), || {
                        if let Some(batch) = worker_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            drain_pending_replays(batch, ready_at);
                        }
                    })
                })
                .is_err()
            {
                if let Some(batch) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    drain_pending_replays(batch, ready_at);
                }
            }
        }
    }
    // After `READY_AT` and the replay are settled, so the trim's time never counts against a buffered key's deadline.
    trim_allocator();
    spawn_idle_trim_thread();
    if let Some(path) = config::path() {
        if restarted.is_some() {
            let ch = reload::WriteChannel::new();
            let ch_worker = ch.clone();
            if std::thread::Builder::new()
                .spawn(move || {
                    crate::guard::run((), || {
                        let mut r = crate::reloader::Reloader::new(dir, shared, s, threads);
                        let apply_snapshot = |next: ws::Settings, next_extras: config::LinuxExtras| {
                            // LINUX-C8 / WIN-S1-FW-CAPSHIFT-1 / SEC-03: keep `SCHEME_FW`, `SIMPLIFIED`, `LAYOUT`, and `SHIFT_ENTER_COMMIT_ONLY` synced on every reload.
                            r.apply(next);
                            SCHEME_FW.store(matches!(r.key_scheme(), 1 | 2), Ordering::Release);
                            SIMPLIFIED.store(r.simplified_output(), Ordering::Release);
                            LAYOUT.store(engine::client_config().layout, Ordering::Release);
                            SHIFT_ENTER_COMMIT_ONLY.store(next_extras.shift_enter_commit_only, Ordering::Release);
                        };
                        reload::watch_with_writes(
                            &path,
                            stamp,
                            ch_worker,
                            |desired: bool, in_use: &str| sf::write_keeping(&[(ws::VAL_SIMPLIFIED_OUTPUT, u32::from(desired))], in_use),
                            apply_snapshot,
                            |meta: Option<(ObjectServer, OwnedObjectPath)>| {
                                let Some((server, obj_path)) = meta else { return };
                                let applied = simplified();
                                zbus::block_on(async {
                                    if let Ok(iface) = server.interface::<_, Engine>(ObjectPath::from(&obj_path)).await {
                                        let mut g = iface.get_mut().await;
                                        let _busy = Busy::enter();
                                        if g.destroyed {
                                            return;
                                        }
                                        g.registered_simplified = Some(applied);
                                        let _ = Engine::update_property(
                                            iface.signal_emitter(),
                                            t::simplified_output_property(applied),
                                        )
                                        .await;
                                    }
                                });
                            },
                        )
                    })
                })
                .is_ok()
            {
                let _ = SIMPLIFIED_WRITER.set(ch);
            }
        } else {
            let _ = std::thread::Builder::new().spawn(move || {
                crate::guard::run((), || {
                    let mut r = crate::reloader::Reloader::new(dir, shared, s, threads);
                    reload::watch(&path, stamp, |next, next_extras| {
                        r.apply(next);
                        SCHEME_FW.store(matches!(r.key_scheme(), 1 | 2), Ordering::Release);
                        SIMPLIFIED.store(r.simplified_output(), Ordering::Release);
                        LAYOUT.store(engine::client_config().layout, Ordering::Release);
                        SHIFT_ENTER_COMMIT_ONLY.store(next_extras.shift_enter_commit_only, Ordering::Release);
                    })
                })
            });
        }
    }
}

/// The user's files opened on the not-yet-installed engine, or `None` (no store: learning in memory only).
#[cfg(target_os = "linux")]
fn open_learning(e: *mut shanjie_core::ffi::ShanjieEngine) -> Option<engine::UserDir> {
    use bopomola_engine::learnlock;
    let xdg = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    match learnlock::acquire(xdg.as_deref(), home.as_deref()) {
        // SAFETY: `e` is warmed and not yet exposed to any client thread.
        Ok(dir) => unsafe { engine::open_user_files_raw(e, &dir) },
        Err(f) => {
            bopomola_engine::say!("{}", learnlock::message(&f));
            None
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn open_learning(_e: *mut shanjie_core::ffi::ShanjieEngine) -> Option<engine::UserDir> {
    None
}

const IBUS: &str = "org.freedesktop.IBus";
const IBUS_PATH: &str = "/org/freedesktop/IBus";

/// One method call to ibus-daemon, waiting at most `RESELECT_CALL_TIMEOUT` (`None` on timeout). zbus has only a per-connection
/// timeout, which would also bound joining the bus, so the call runs on a helper thread; a late reply is dropped with it.
fn call_with_timeout(
    conn: &zbus::blocking::Connection,
    call: impl FnOnce(&zbus::blocking::Connection) -> zbus::Result<zbus::Message> + Send + 'static,
) -> Option<zbus::Result<zbus::Message>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let conn = conn.clone();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(call(&conn));
        })
        .ok()?;
    rx.recv_timeout(RESELECT_CALL_TIMEOUT).ok()
}

fn read_global_engine(conn: &zbus::blocking::Connection) -> t::Seen {
    let global = match call_with_timeout(conn, |c| c.call_method(Some(IBUS), IBUS_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(IBUS, "GlobalEngine"))) {
        Some(Ok(m)) => match m.body().deserialize::<zbus::zvariant::OwnedValue>() {
            Ok(v) => t::global_engine(Ok(&v)),
            Err(_) => t::GlobalEngine::Unknown,
        },
        Some(Err(zbus::Error::MethodError(_, msg, _))) => t::global_engine(Err(msg.as_deref())),
        Some(Err(_)) | None => t::GlobalEngine::Unknown,
    };
    t::Seen::of(&global, ENGINE_NAME)
}

fn set_global_engine(conn: &zbus::blocking::Connection) -> t::CallOutcome {
    match call_with_timeout(conn, |c| c.call_method(Some(IBUS), IBUS_PATH, Some(IBUS), "SetGlobalEngine", &(ENGINE_NAME,))) {
        Some(Ok(_)) => t::CallOutcome::Ok,
        Some(Err(zbus::Error::MethodError(name, _, _))) => t::CallOutcome::Err(name.as_str().to_string()),
        Some(Err(_)) => t::CallOutcome::Err("failed".into()),
        None => t::CallOutcome::Err("timeout".into()),
    }
}

/// Every journal line (the reselect rounds and the restart diagnostics) to stderr (on /dev/null under ibus-daemon) and, as one non-blocking datagram, to the journal; a missing
/// socket or a failed send is skipped.
fn record(line: String) {
    bopomola_engine::say!("{line}");
    #[cfg(target_os = "linux")]
    if let Ok(s) = std::os::unix::net::UnixDatagram::unbound() {
        if s.set_nonblocking(true).is_ok() {
            let _ = s.send_to(t::journal_datagram(&line).as_bytes(), JOURNAL_SOCKET);
        }
    }
}

/// The `ASSET-MODE` line (fixed words and numbers) through the same path as the journal lines.
fn asset_mode_sink(line: &str) {
    record(line.to_string());
}

fn since_joined() -> Duration {
    JOINED.get().map_or(Duration::ZERO, Instant::elapsed)
}

/// The object's line for the first `kind` (restarted worker, first 30 s, first 8 objects only; `restartlog`).
fn note_first(obj: u64, kind: First) {
    let line = rl::lock(&DIAG).first(obj, kind, since_joined());
    if let Some(l) = line {
        record(l);
    }
}

/// The diagnostics' reading of the core's answer to a key.
fn answered(a: &Answer) -> Answered {
    match a {
        Answer::NotReady => Answered::NotReady,
        Answer::Busy => Answered::Busy,
        Answer::Out(o) if o.handled => Answered::Handled,
        Answer::Out(_) => Answered::Unhandled,
    }
}

/// The retried reselection (`SET_GLOBAL_ENGINE_ON_RESTART`), timed from `joined`.
fn reselect_after_restart(conn: &zbus::blocking::Connection, joined: Instant) {
    t::reselect_rounds_with_focus(
        |at| match t::reselect_wait(at, joined.elapsed()) {
            Some(d) => {
                std::thread::sleep(d);
                let after = joined.elapsed();
                (after <= t::RESELECT_CAP).then(|| u64::try_from(after.as_millis()).unwrap_or(u64::MAX))
            }
            None => None,
        },
        || u64::try_from(joined.elapsed().as_millis()).unwrap_or(u64::MAX),
        || t::first_created_ms(&CREATED_MS),
        || FOCUSED.load(Ordering::Acquire),
        || read_global_engine(conn),
        || set_global_engine(conn),
        record,
    );
}

/// Live control-socket connections (`ibus.sock`, capped at `socket::MAX_CONNS`).
static CTRL_LIVE: AtomicU32 = AtomicU32::new(0);
/// Whole-connection deadline for `ibus.sock` (`Hello` and one message).
const CTRL_DEADLINE: Duration = Duration::from_secs(2);

/// Removes `ibus.sock` on every return path of `ibus::run` (including bus-join `return 4`) while the bind lock is still held.
struct UnlinkGuard(socket::Bound);

impl Drop for UnlinkGuard {
    fn drop(&mut self) {
        self.0.unlink_if_ours();
    }
}

fn ctrl_send(s: &mut UnixStream, seq: u64, m: &ServerMsg) -> bool {
    proto::encode_server(seq, m).map(Zeroed::new).is_some_and(|f| s.write_all(&f).is_ok())
}

/// One control connection on `ibus.sock`: fixed `accepted + 2s` deadline, accepts only `Hello` (`Welcome` or `NotReady`)
/// followed by a single `ClearLearning` (`Cleared { ok }`), `GetDiag` (`Diag { clear_gen, empty, text }`), user-words message,
/// or `InspectReading` (docs/spec/user-words.md §6, docs/spec/linux.md §7.3), then immediately closes. Everything else drops silently.
fn ctrl_serve(mut s: UnixStream, accepted: Instant) {
    if s.set_write_timeout(Some(socket::WRITE)).is_err() {
        return;
    }
    let deadline = accepted + CTRL_DEADLINE;
    let Ok(first) = socket::read_frame(&mut s, Some(deadline), Some(deadline)).map(Zeroed::new) else { return };
    let mut session = HostSession::default();
    let seq = match session.accept(&first) {
        Accept::Msg(seq, ClientMsg::Hello { .. }) => seq,
        Accept::VersionMismatch(seq) => {
            let _ = ctrl_send(&mut s, seq, &ServerMsg::Refuse { reason: proto::REFUSE_PROTO });
            return;
        }
        _ => return,
    };
    if !engine::ready() {
        let _ = ctrl_send(&mut s, seq, &ServerMsg::NotReady);
        return;
    }
    if !ctrl_send(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: engine::client_config() }) {
        return;
    }
    let Ok(second) = socket::read_frame_after_hello(&mut s, Some(deadline), Some(deadline)) else { return };
    match session.accept(&second) {
        Accept::Msg(seq, ClientMsg::ClearLearning) => {
            let _ = ctrl_send(&mut s, seq, &ServerMsg::Cleared { ok: engine::clear_learning() });
        }
        Accept::Msg(seq, ClientMsg::GetDiag) => {
            let (clear_gen, empty, text) = crate::diag::export();
            let _ = ctrl_send(&mut s, seq, &ServerMsg::Diag { clear_gen, empty, text });
        }
        Accept::Msg(
            seq,
            m @ (ClientMsg::ListUserWords { .. }
                | ClientMsg::RemoveUserWord { .. }
                | ClientMsg::DiscardUnreadable { .. }
                | ClientMsg::ClearUserWords
                | ClientMsg::ImportUserWords { .. }
                | ClientMsg::InspectReading { .. }),
        ) => {
            let m = Zeroed::new(m);
            if socket::shares_mounts(s.as_raw_fd()) {
                if let Some(a) = engine::user_words(&m) {
                    let _ = ctrl_send(&mut s, seq, &a);
                }
            }
        }
        _ => {}
    }
}

/// Accept loop for `ibus.sock`: enforces same-uid (`SO_PEERCRED`) and non-sandboxed peer (`Sandbox::No`) before allocating a slot.
fn ctrl_accept_loop(listener: UnixListener) {
    for stream in listener.incoming() {
        let s = match stream {
            Ok(s) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let accepted = Instant::now();
        let fd = s.as_raw_fd();
        if !socket::admitted(fd) {
            continue;
        }
        if CTRL_LIVE.fetch_add(1, Ordering::AcqRel) >= socket::MAX_CONNS {
            CTRL_LIVE.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let spawned = std::thread::Builder::new().spawn(move || {
            crate::guard::run((), || ctrl_serve(s, accepted));
            CTRL_LIVE.fetch_sub(1, Ordering::AcqRel);
        });
        if spawned.is_err() {
            CTRL_LIVE.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// The worker's whole life; `restarted`: started again by the supervisor after an abnormal exit.
pub fn run(restarted: bool) -> i32 {
    // Set restrictive umask on the main thread before spawning any thread so `ibus.sock` is created 0700 (no group/other bits).
    // SAFETY: umask has no preconditions and cannot fail.
    unsafe { libc::umask(0o077) };
    let Some(addr) = ibus_address() else {
        bopomola_engine::say!("bopomola-engine: no IBUS_ADDRESS");
        return 3;
    };
    watchdog::spawn();
    // An old daemon's reaction to an attribute type it does not know is unmeasured (docs/spec/linux.md §2, §2.3): send it only when sure.
    let _ = TYPE_HINT.set(t::supports_type_hint(ibus_version()));
    *rl::lock(&DIAG) = Diag::new(restarted);
    // LINUX-C8 / WIN-S1-FW-CAPSHIFT-1: libchewing's habits (key scheme 2, punctuation layout 2) unless the file says otherwise; `engine::load_with_settings`
    // adds the Linux punctuation table (the Windows one) for the other habits. Read here, before the bus is joined, so `SCHEME_FW` and `LAYOUT`
    // are set before any engine object exists.
    let (s, extras, stamp) = config::load();
    SCHEME_FW.store(matches!(s.key_scheme, 1 | 2), Ordering::Release);
    SIMPLIFIED.store(s.simplified_output, Ordering::Release);
    LAYOUT.store(s.layout, Ordering::Release);
    SHIFT_ENTER_COMMIT_ONLY.store(extras.shift_enter_commit_only, Ordering::Release);
    // Synchronously bind `ibus.sock` before spawning model loading; RAII guard unlinks it on every exit path (including bus-join return 4).
    // Any bind failure (RuntimeDir, Unsafe, Busy) logs a fixed line and lets the IBus input method continue serving normally.
    let _ctrl_guard = match socket::bind_named(
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        socket::IBUS_SOCK_NAME,
        socket::IBUS_BIND_LOCK_NAME,
    ) {
        Ok(bound) => match bound.listener.try_clone() {
            Ok(listener) => match std::thread::Builder::new().spawn(move || {
                crate::guard::run((), || ctrl_accept_loop(listener));
            }) {
                Ok(_) => Some(UnlinkGuard(bound)),
                Err(_) => {
                    bound.unlink_if_ours();
                    bopomola_engine::say!("bopomola-engine: cannot use the socket");
                    None
                }
            },
            Err(_) => {
                bound.unlink_if_ours();
                bopomola_engine::say!("bopomola-engine: cannot use the socket");
                None
            }
        },
        Err(f) => {
            bopomola_engine::say!("{}", f.message());
            None
        }
    };
    // Models load off the bus thread: until `engine::ready()`, allowlisted Chinese composing keys are buffered in
    // `NotReadyBuf` and replayed once installed, while `PasswordOrPin`, English mode, and non-allowlisted keys pass through.
    std::thread::spawn(move || {
        #[cfg(feature = "dev")]
        if let Some(ms) = std::env::var("BOPOMOLA_TEST_LOAD_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
            std::thread::sleep(Duration::from_millis(ms.min(60_000)));
        }
        load_and_install(s, extras, stamp, Some(restarted));
    });
    let conn = zbus::blocking::connection::Builder::address(addr.as_str())
        .and_then(|b| b.serve_at(FACTORY_PATH, Factory))
        .and_then(|b| b.name(BUS_NAME))
        .and_then(|b| b.build());
    let conn = match conn {
        Ok(c) => c,
        Err(_) => {
            bopomola_engine::say!("bopomola-engine: cannot join the IBus bus");
            return 4;
        }
    };
    let joined = *JOINED.get_or_init(Instant::now);
    if SET_GLOBAL_ENGINE_ON_RESTART && restarted {
        let c = conn.clone();
        let _ = std::thread::Builder::new().spawn(move || crate::guard::run((), || reselect_after_restart(&c, joined)));
    }
    if restarted {
        // The `keys` line, once, when the 30 s window ends.
        let _ = std::thread::Builder::new().spawn(move || {
            crate::guard::run((), || {
                std::thread::sleep(rl::WINDOW.saturating_sub(joined.elapsed()));
                let line = rl::lock(&DIAG).keys_line();
                if let Some(l) = line {
                    record(l);
                }
            })
        });
    }
    // The stream ends when the bus connection closes (ibus-daemon exited or restarted): the worker exits 0, the supervisor goes
    // with it, and a restarted daemon starts a new one from the component's <exec>.
    for _ in zbus::blocking::MessageIterator::from(&conn) {}
    0
}

struct Factory;

#[interface(name = "org.freedesktop.IBus.Factory")]
impl Factory {
    async fn create_engine(&self, name: &str, #[zbus(object_server)] server: &ObjectServer) -> zbus::fdo::Result<OwnedObjectPath> {
        let _busy = Busy::enter();
        if name != ENGINE_NAME {
            return Err(zbus::fdo::Error::InvalidArgs("unknown engine".into()));
        }
        let id = NEXT_ENGINE.fetch_add(1, Ordering::Relaxed);
        let path = OwnedObjectPath::try_from(format!("/org/freedesktop/IBus/Engine/{id}")).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let engine = Engine {
            owner: Owner { conn: CONN, ctx: id },
            server: server.clone(),
            path: path.clone(),
            window_open: false,
            window_vertical: true,
            content_type: (0, 0),
            gate: Gate::default(),
            english: false,
            composing: false,
            full_width: false,
            registered_fw: None,
            registered_simplified: None,
            simplified_hotkey_held: false,
            shift: ShiftKeys::default(),
            last_char_kind: LastCharKind::Unknown,
            round: Round::default(),
            last_preedit: None,
            marks: Marks::default(),
            hint_shown: Cow::Borrowed(""),
            table_shown: false,
            shown: t::Shown::default(),
            row_note: None,
            passive_shown: false,
            hold_until: None,
            pending: false,
            timer_on: false,
            acked: 0,
            destroyed: false,
            notready_buf: NotReadyBuf::with_ttl(notready_ttl()),
        };
        // Never `server.at`: with `spawn = false` on `Engine`, zbus's own `Properties` would let keys pass a `ContentType` write.
        serve_ordered(server, &path, engine).await?;
        server.at(&path, Service { owner: Owner { conn: CONN, ctx: id } }).await?;
        let ms = u64::try_from(since_joined().as_millis()).unwrap_or(u64::MAX);
        t::note_first_created_ms(&CREATED_MS, ms);
        Ok(path)
    }
}

/// `org.freedesktop.IBus.Service`: ibus-daemon calls `Destroy` when the input context goes away. In turn with the calls to `Engine`.
struct Service {
    owner: Owner,
}

#[interface(name = "org.freedesktop.IBus.Service", spawn = false)]
impl Service {
    async fn destroy(&self, #[zbus(object_server)] server: &ObjectServer, #[zbus(header)] hdr: zbus::message::Header<'_>) {
        let _busy = Busy::enter();
        if let Some(path) = hdr.path().map(|p| p.to_owned()) {
            // SEC-02: mark `Engine.destroyed` and clear `notready_buf` under `Engine`'s lock BEFORE
            // unregistering, releasing core state, and removing from `ObjectServer`.
            if let Ok(r) = server.interface::<_, Engine>(ObjectPath::from(&path)).await {
                let mut g = r.get_mut().await;
                g.destroyed = true;
                g.notready_buf.clear();
                g.pending = false;
                g.hold_until = None;
                g.timer_on = false;
            }
            let owned = OwnedObjectPath::from(path.clone());
            replay_unregister(&owned);
            engine::release(self.owner);
            let _ = server.remove::<Engine, _>(&path).await;
            let _ = server.remove::<Service, _>(&path).await;
        } else {
            engine::release(self.owner);
        }
    }
}

struct Engine {
    owner: Owner,
    /// For the timer thread: it finds this object again by path (it is not running on the bus connection's executor).
    server: ObjectServer,
    path: OwnedObjectPath,
    /// The candidate window is open (`candidate_selected >= 0` in the last `Out`): Page Up/Down are the core's then.
    window_open: bool,
    /// Orientation of the currently open candidate window (`candidate_vertical != 0`): vertical scrolls with Up/Down, horizontal with Left/Right.
    window_vertical: bool,
    /// `ContentType` (purpose, hints) as last written.
    content_type: (u32, u32),
    /// The privacy gate: the level of `content_type` (and of the program name), and the composition's sticky privacy.
    gate: Gate,
    /// Chinese/English, one per input context, Chinese at `Enable` (docs/spec/keys-and-composition.md §9.2). The truth lives here: the core
    /// drops its ASCII state when the composition ends.
    english: bool,
    /// A composition is open: the core's last answered preedit was not empty and it has not been dropped since (kept by `absorb`, so
    /// the timer's snapshots and a switch's answer count too; cleared by `clear_view`). The privacy gate and the English path read it.
    composing: bool,
    /// The full-width state of this input context (LINUX-C8, WIN-S1-FW-CAPSHIFT-1): `engine::key_with_full_width` hands it to the core with each key and reads it back (`Shift+Space` toggles it).
    full_width: bool,
    /// Which full-width property layout (`full_width_allowed()`) was last registered on this object; re-registered on mismatch after hot-reload.
    registered_fw: Option<bool>,
    /// Which `SimplifiedOutput` state was last announced on this object; synced via `UpdateProperty` on mismatch after external hot-reload.
    registered_simplified: Option<bool>,
    /// Suppresses key-repeat while `Ctrl+Alt+G` stays held (cleared on release, other press, `clear_view`, or `PasswordOrPin`; `SEC-05`).
    simplified_hotkey_held: bool,
    /// Which Shift keys are down, for the single-Shift tap.
    shift: ShiftKeys,
    /// Memory-only previous-character category for `CjkSpacing` (R2: zero characters stored).
    last_char_kind: LastCharKind,
    /// What the running call will send: `absorb` and rule 21 put it in, `flush` sends it at the call's exit. Empty whenever a call begins.
    round: Round,
    /// The last preedit sent (text, cursor, active span, whether that is marked): an unchanged one is not sent again, so a prediction snapshot does not redraw it.
    last_preedit: Option<(Vec<u16>, u32, u32, u32, bool)>,
    /// The hint while a word is marked and added, and the Enter that is held after it.
    marks: Marks,
    /// What is on screen as the auxiliary text, the hint of `marks` or `row_note`; empty: none. R2: fixed texts and numbers, never what was typed.
    hint_shown: Cow<'static, str>,
    /// A lookup table is on screen; only then is a `HideLookupTable` sent after a key.
    table_shown: bool,
    /// Which of the core's candidates that table has: a click counts from the first one of them.
    shown: t::Shown,
    /// Which row of an expanded window that table is.
    row_note: Option<String>,
    /// What is on screen is the passive prediction row (a candidate-less `Out` with `pred_pending` keeps it, up to `INERTIA`).
    passive_shown: bool,
    hold_until: Option<Instant>,
    /// The last answer said a rerank or a prediction is pending.
    pending: bool,
    /// A timer thread is running for this object.
    timer_on: bool,
    /// The last snapshot number applied (`engine::poll`'s ack).
    acked: u64,
    /// Set under `Engine`'s lock in `Service::destroy` before `engine::release` and `server.remove` (`SEC-02`).
    destroyed: bool,
    /// Per-object inline composing-key buffer for keys arriving while `!engine::ready()` (`SEC-01`, `SEC-04`).
    notready_buf: NotReadyBuf,
}

impl Engine {
    /// Lifecycle clear: wipes any buffered `NotReady` keys, resets `abandoned`, and unregisters from `REPLAY_REG`.
    fn clear_notready(&mut self) {
        self.notready_buf.clear();
        replay_unregister(&self.path);
    }

    /// Non-allowlisted key during `NotReady`: wipes pending keys (preserving `abandoned`) and unregisters from `REPLAY_REG`.
    fn drop_notready_pending(&mut self) {
        self.notready_buf.drop_pending();
        replay_unregister(&self.path);
    }

    /// Replays buffered `NotReady` keys FIFO once `engine::ready()` is true, bounded by `REPLAY_BUDGET` (`SEC-02`, `SEC-06`). The answers go into
    /// `round`, whatever ends the loop: the caller sends them with `flush`.
    async fn replay_notready(&mut self, em: &SignalEmitter<'_>, now: Instant) {
        if self.destroyed || !engine::ready() || self.gate.passthrough() || self.english {
            self.clear_notready();
            return;
        }
        let Some(batch) = self.notready_buf.take_for_replay(now) else {
            self.notready_buf.reset_ready();
            return;
        };
        const REPLAY_BUDGET: Duration = Duration::from_secs(3);
        const BUSY_BACKOFF: Duration = Duration::from_millis(5);
        let started = Instant::now();
        let full_width_before = self.full_width;
        'keys: for k in batch.as_slice() {
            loop {
                if self.destroyed || !engine::ready() || self.gate.passthrough() || self.english || started.elapsed() >= REPLAY_BUDGET {
                    break 'keys;
                }
                let Some((a, _)) = self.send_key(|| Some(*k)) else {
                    break 'keys;
                };
                match a {
                    Answer::Out(o) => {
                        let _ = self.absorb(o);
                        break;
                    }
                    Answer::Busy => {
                        // Transient `SHARED.try_lock()` contention (e.g. concurrent `ClearLearning` on `ibus.sock`):
                        // retry the same key within `REPLAY_BUDGET` without dropping or duplicating applied keys.
                        let Some(rem) = REPLAY_BUDGET.checked_sub(started.elapsed()) else {
                            self.last_char_kind = LastCharKind::Unknown;
                            break 'keys;
                        };
                        if rem.is_zero() {
                            self.last_char_kind = LastCharKind::Unknown;
                            break 'keys;
                        }
                        std::thread::sleep(BUSY_BACKOFF.min(rem));
                    }
                    Answer::NotReady => {
                        self.last_char_kind = LastCharKind::Unknown;
                        break 'keys;
                    }
                }
            }
        }
        if self.full_width != full_width_before {
            self.update_full_width(em).await;
        }
    }

    /// Samples `(spacing_on, blocked)` for `CjkSpacing` before `gate.composition_ended()`.
    fn cjk_spacing_state(&self) -> (bool, bool) {
        let spacing_on = engine::ready() && engine::client_config().cjk_spacing;
        let blocked = self.gate.blocks_cjk_spacing() || cjk_spacing::is_terminal_purpose(self.content_type.0);
        (spacing_on, blocked)
    }

    /// Takes in one answer of the core, each in its turn: the state that the next key of the same call reads. Sends nothing (`flush`), so what
    /// says what is on screen (`last_preedit`, `table_shown`, `shown`, `row_note`, `passive_shown`, `hold_until`, `hint_shown`) does not change here.
    /// Returns `(spacing_on, blocked)` as sampled for this answer.
    fn absorb(&mut self, o: Out) -> (bool, bool) {
        self.marks.answer(&o);
        // Before `composition_ended`: the last text of a private composition is still a private one.
        let (spacing_on, blocked_before_end) = self.cjk_spacing_state();
        self.composing = !o.preedit.is_empty();
        if o.preedit.is_empty() {
            // The core's answer says nothing is composed (committed, cancelled, a switch with nothing composed, a snapshot): the next one starts clean.
            self.gate.composition_ended();
        }
        self.pending = o.pending || o.pred_pending;
        self.window_open = o.candidate_selected >= 0 && !o.candidates.is_empty();
        self.window_vertical = o.candidate_vertical != 0;
        self.round.absorb(o, spacing_on, blocked_before_end, &mut self.last_char_kind);
        (spacing_on, blocked_before_end)
    }

    /// Sends what the call gathered in `round`: at most one `CommitText`, then the last screen. Once, at the exit of every D-Bus call that may
    /// bring an answer, of a tick and of a replay in the background, before the call is answered (docs/spec/linux.md §4). With an empty round only
    /// the hint is looked at: a result goes with the next key, whether or not the core was asked.
    async fn flush(&mut self, em: &SignalEmitter<'_>) {
        let (commit, last) = self.round.take();
        if !commit.is_empty() {
            let _ = Engine::commit_text(em, t::text(&commit, false)).await;
        }
        if let Some(o) = last {
            let shown = (o.preedit.clone(), o.cursor_utf16, o.active_span_utf16_start, o.active_span_utf16_len, o.user_word_marking);
            if !commit.is_empty() || self.last_preedit.as_ref() != Some(&shown) {
                if o.preedit.is_empty() {
                    let _ = Engine::update_preedit_text(em, t::text("", false), 0, false, t::PREEDIT_COMMIT).await;
                } else {
                    let cursor = t::cursor_chars(&o.preedit, o.cursor_utf16);
                    let text = t::preedit_text(&o.preedit, (o.active_span_utf16_start, o.active_span_utf16_len), type_hint(), o.user_word_marking);
                    let _ = Engine::update_preedit_text(em, text, cursor, true, t::PREEDIT_COMMIT).await;
                }
                self.last_preedit = Some(shown);
            }
            if !o.candidates.is_empty() {
                let (table, shown) = t::table_of(&o);
                let _ = Engine::update_lookup_table(em, table, true).await;
                self.table_shown = true;
                self.shown = shown;
                self.row_note = t::row_note(&o, shown);
                self.passive_shown = !self.window_open;
                self.hold_until = None;
            } else if o.pred_pending && self.passive_shown {
                // The row is being replaced: keep what is shown, but only for `INERTIA`.
                self.hold_until = Some(Instant::now() + INERTIA);
            } else {
                self.hide_table(em).await;
            }
        }
        self.show_hint(em).await;
        self.ensure_timer();
    }

    /// Sends the hint of `marks`, or else the note of the row that is on screen, when it is not what the auxiliary text says.
    async fn show_hint(&mut self, em: &SignalEmitter<'_>) {
        let hint = t::aux_text(self.marks.hint(), self.row_note.as_deref());
        if hint == self.hint_shown {
            return;
        }
        let _ = if hint.is_empty() { Engine::hide_auxiliary_text(em).await } else { Engine::update_auxiliary_text(em, t::text(&hint, false), true).await };
        self.hint_shown = hint;
    }

    /// Hide the table if one is shown and forget the passive row.
    async fn hide_table(&mut self, em: &SignalEmitter<'_>) {
        self.passive_shown = false;
        self.hold_until = None;
        self.shown = t::Shown::default();
        self.row_note = None;
        if self.table_shown {
            self.table_shown = false;
            let _ = Engine::hide_lookup_table(em).await;
        }
    }

    /// The learning authority for one call into the core, sampled from the gate now (never cached).
    fn auth(&mut self) -> LearnAuth {
        let (write, read) = self.gate.sample();
        LearnAuth { write, read }
    }

    /// Focus left, `Reset` or `Disable`: nothing of the composition stays on screen or in the entry. The shown preedit is left to
    /// IBus (`PREEDIT_COMMIT` on focus out).
    async fn clear_view(&mut self, em: &SignalEmitter<'_>) {
        debug_assert!(self.round.is_empty(), "text gathered in this call would go out after the view is cleared");
        self.clear_notready();
        self.window_open = false;
        self.composing = false;
        self.pending = false;
        self.last_preedit = None;
        self.simplified_hotkey_held = false;
        self.shift.reset();
        self.last_char_kind = LastCharKind::Unknown;
        self.passive_shown = false;
        self.hold_until = None;
        self.table_shown = false;
        self.shown = t::Shown::default();
        self.row_note = None;
        // Unconditional: the daemon may hold a table this object lost track of.
        let _ = Engine::hide_lookup_table(em).await;
        self.marks.left();
        self.show_hint(em).await;
    }

    /// Drops the composition without committing it (into `PasswordOrPin`, or `Reset`): releases the core's state, hides the
    /// candidate window and clears the shown preedit.
    async fn drop_composition(&mut self, em: &SignalEmitter<'_>) {
        engine::release(self.owner);
        self.gate.composition_ended();
        self.clear_view(em).await;
        let _ = Engine::update_preedit_text(em, t::text("", false), 0, false, t::PREEDIT_COMMIT).await;
    }

    /// One key into `engine::key_with_full_width`, past the password/PIN gate and `key` (`None`: not for the core), with
    /// its learning authority sampled at the call (LINUX-C2S) and the full-width state riding along (LINUX-C8); noted for the
    /// restart diagnostics (`restartlog::send_key`). `None`: the key goes to the app and the core was not called.
    fn send_key(&mut self, key: impl FnOnce() -> Option<Key>) -> Option<(Answer, bool)> {
        spawn_idle_trim_thread();
        let owner = self.owner;
        let passthrough = self.gate.passthrough();
        let full_width = self.full_width;
        let composing_before = self.composing;
        let (a, fw) = rl::send_key(
            &DIAG,
            owner.ctx,
            since_joined(),
            passthrough,
            key,
            |k| {
                let (core_key, commit_only) = keys::shift_enter_prepare(
                    k,
                    composing_before,
                    engine::client_config().layout,
                    shift_enter_commit_only(),
                );
                let auth = self.auth();
                let (mut a, fw) = bopomola_engine::keys::retry_busy(KEY_BUSY_BUDGET, KEY_BUSY_BACKOFF, |a| matches!(a, Answer::Busy), || {
                    engine::key_with_full_width(owner, core_key, policy(), &[], auth, full_width)
                });
                if let Answer::Out(ref mut o) = a {
                    keys::shift_enter_apply(o, commit_only);
                }
                (a, fw)
            },
            |(a, _)| answered(a),
            record,
        )?;
        let fw = if full_width_allowed() { fw } else { false };
        let toggled = fw != self.full_width;
        self.full_width = fw;
        Some((a, toggled))
    }

    /// Registers `[InputMode, FullWidth, SimplifiedOutput]` under `key_scheme ∈ {1, 2} && layout <= 1`, or `[InputMode, SimplifiedOutput]` otherwise, in one `PropList`.
    async fn register_engine_properties(&mut self, em: &SignalEmitter<'_>) {
        let fw_ok = full_width_allowed();
        let simp = simplified();
        if !fw_ok {
            self.full_width = false;
        }
        self.registered_fw = Some(fw_ok);
        self.registered_simplified = Some(simp);
        let props = t::engine_properties(self.english, fw_ok.then_some(self.full_width), simp);
        let _ = Engine::register_properties(em, props).await;
    }

    /// Re-registers properties if a hot reload moved `(KeyScheme, Layout)` into or out of full-width support, or pushes `UpdateProperty` if
    /// `SimplifiedOutput` changed externally since this object last announced it.
    async fn sync_engine_properties(&mut self, em: &SignalEmitter<'_>) {
        let fw_ok = full_width_allowed();
        let simp = simplified();
        if self.registered_fw != Some(fw_ok) {
            self.register_engine_properties(em).await;
        } else if self.registered_simplified != Some(simp) {
            self.registered_simplified = Some(simp);
            let _ = Engine::update_property(em, t::simplified_output_property(simp)).await;
        }
    }

    /// Sends `UpdateProperty` for `FullWidth` (`key_scheme ∈ {1, 2} && layout <= 1` only).
    async fn update_full_width(&self, em: &SignalEmitter<'_>) {
        if full_width_allowed() {
            let _ = Engine::update_property(em, t::full_width_property(self.full_width)).await;
        }
    }

    /// Takes in whatever the core said; whether the key was the input method's.
    fn answer(&mut self, a: Answer) -> bool {
        match a {
            Answer::Out(o) => {
                let handled = o.handled;
                let _ = self.absorb(o);
                handled
            }
            // Not loaded yet, or the engine lock is busy: the key goes to the app.
            Answer::NotReady | Answer::Busy => {
                self.last_char_kind = LastCharKind::Unknown;
                false
            }
        }
    }

    /// Chinese <-> English: flip the flag, tell the core (also with nothing composed, so it drops a prediction row and its ASCII state),
    /// take in what it returns, and tell the daemon (docs/spec/linux.md §2.4). Not the owner: the core only answers `took_over` and is
    /// untouched. The core call takes its `LearnAuth` from the gate now, like a key; at `PasswordOrPin` nothing runs at all.
    async fn toggle(&mut self, em: &SignalEmitter<'_>) {
        self.clear_notready();
        if self.gate.passthrough() {
            return;
        }
        self.english = !self.english;
        // The timer stops by itself: the core's answer says nothing is pending any more.
        self.hold_until = None;
        let auth = self.auth();
        match engine::set_ascii_with_auth(self.owner, self.english, auth) {
            Answer::Out(o) => {
                // SEC-04 / PV-01: idle/non-owner `set_ascii_with_auth` sets both `took_over` and `core_error`,
                // so record static ASCII toggle on `o.took_over || !o.core_error` (never on active-owner core error).
                if o.took_over || !o.core_error {
                    crate::diag::record_ascii(if self.english { "ascii_on" } else { "ascii_off" });
                }
                if !o.took_over {
                    let _ = self.absorb(o);
                } else if self.gate.blocks_cjk_spacing() || cjk_spacing::is_terminal_purpose(self.content_type.0) {
                    self.last_char_kind = LastCharKind::Unknown;
                }
            }
            Answer::NotReady | Answer::Busy => {
                self.last_char_kind = LastCharKind::Unknown;
            }
        }
        if !self.composing {
            self.gate.composition_ended();
        }
        let _ = Engine::update_property(em, t::input_mode(self.english)).await;
    }

    /// One timer tick (after a finished job or 15 ms, under the object's lock, so a key never interleaves): ask the shared engine for a finished job, show it, end
    /// a passive row's hold when it ran out. Returns whether to go on.
    async fn tick(&mut self, em: &SignalEmitter<'_>) -> bool {
        if self.destroyed {
            self.clear_notready();
            self.pending = false;
            self.hold_until = None;
            self.timer_on = false;
            return false;
        }
        // PasswordOrPin: the composition was dropped on entering it; nothing is polled or shown.
        if self.gate.passthrough() {
            self.clear_notready();
            self.pending = false;
            self.hold_until = None;
            self.timer_on = false;
            return false;
        }
        let p = engine::poll(self.owner, self.acked);
        if let PollResult::Snapshot { snap, out } = p.what {
            self.acked = snap;
            if !out.took_over {
                let _ = self.absorb(out);
                self.flush(em).await;
            }
        }
        if self.hold_until.is_some_and(|t| Instant::now() >= t) {
            self.hide_table(em).await;
        }
        self.pending = p.pending || p.pred_pending;
        self.timer_on = self.pending || self.hold_until.is_some();
        self.timer_on
    }

    /// Start the timer thread when a job is pending (or a passive row is on hold) and none runs. It ends when `tick` says so, or when the
    /// object is gone. It runs on its own thread: the bus connection's executor has no timer to sleep on.
    fn ensure_timer(&mut self) {
        if self.timer_on || !(self.pending || self.hold_until.is_some()) {
            return;
        }
        self.timer_on = true;
        let (server, path) = (self.server.clone(), self.path.clone());
        if std::thread::Builder::new()
            .spawn(move || {
                done::drive(&JOBS_DONE, TICK, || {
                    zbus::block_on(async {
                        let Ok(r) = server.interface::<_, Engine>(ObjectPath::from(&path)).await else { return false };
                        let mut g = r.get_mut().await;
                        let _busy = Busy::enter();
                        g.tick(r.signal_emitter()).await
                    })
                })
            })
            .is_err()
        {
            self.timer_on = false;
        }
    }

    /// A key past the gate and the Enter that is held on a mark. Whether it is the input method's. Every way out leaves the text and the screen in
    /// `round` for the caller's `flush`.
    async fn key_event(&mut self, keyval: u32, keycode: u32, state: u32, em: &SignalEmitter<'_>) -> bool {
        self.sync_engine_properties(em).await;
        if engine::ready() {
            if !self.notready_buf.is_empty() {
                self.replay_notready(em, replay_now()).await;
            } else if self.notready_buf.is_abandoned() {
                self.notready_buf.reset_ready();
            }
        }
        // Ctrl+Alt+G Simplified Chinese toggle hotkey (SEC-01, SEC-05): works in Chinese/English, composing or idle,
        // preserves active composition and `last_char_kind`, suppresses repeats via `simplified_hotkey_held`.
        if state & keys::IBUS_RELEASE_MASK != 0 {
            if keys::is_simplified_hotkey_release_key(keyval) {
                self.simplified_hotkey_held = false;
            }
        } else if keys::is_simplified_hotkey(keyval, state) {
            self.shift.reset();
            if !engine::ready() {
                self.drop_notready_pending();
                return false;
            }
            if !self.simplified_hotkey_held {
                let Some(writer) = SIMPLIFIED_WRITER.get() else {
                    return false;
                };
                self.simplified_hotkey_held = true;
                writer.enqueue_toggle(simplified, Some((self.server.clone(), self.path.clone())));
            }
            return true;
        } else {
            self.simplified_hotkey_held = false;
        }
        // Single Shift (default off): only once the models and settings are installed (before `engine::ready()`,
        // `client_config()` returns Windows' default with `shift_toggle: true`). The app always gets the Shift key too.
        if engine::ready() {
            let cfg = engine::client_config();
            if cfg.shift_toggle {
                match self.shift.on_event(keyval, state, now_ms()) {
                    Seen::Tap(side) => {
                        if side_allowed(cfg.shift_side, side) {
                            self.toggle(em).await;
                        }
                        return false;
                    }
                    Seen::Shift => return false,
                    Seen::Other => {}
                }
            }
        }
        // Key releases (e.g. `Return` release after a Chinese commit), bare `Shift_L`/`Shift_R` (when `ShiftToggle=0`),
        // and bare `Control_L/R` / `Alt_L/R` (leading into `Ctrl+Alt+G`; strictly AFTER `ShiftToggle`, PV-02) pass
        // straight through without wiping `last_char_kind`. During `!engine::ready()`, releases and bare Shift do not
        // clear `notready_buf`, whereas bare `Control_L/R` or `Alt_L/R` clears pending buffered keys (`SEC-05`).
        let extra_mods = keys::IBUS_MOD4_MASK
            | keys::IBUS_MOD5_MASK
            | keys::IBUS_SUPER_MASK
            | keys::IBUS_HYPER_MASK
            | keys::IBUS_META_MASK;
        if state & keys::IBUS_RELEASE_MASK != 0
            || (cjk_spacing::is_shift_keysym(keyval) && !cjk_spacing::has_non_shift_mod(state))
        {
            return false;
        }
        if keys::is_ctrl_or_alt_keysym(keyval) && (state & extra_mods) == 0 {
            if !engine::ready() {
                self.drop_notready_pending();
            }
            return false;
        }
        if !engine::ready() {
            if self.english {
                self.clear_notready();
                self.last_char_kind = LastCharKind::Unknown;
                return false;
            }
            let Some(k) = notready_buf::allow_key(keyval, keycode, state, self.notready_buf.is_empty(), layout()) else {
                self.drop_notready_pending();
                self.last_char_kind = LastCharKind::Unknown;
                return false;
            };
            match self.notready_buf.push(k, Instant::now()) {
                PushOutcome::Buffered => match replay_register(self.server.clone(), self.path.clone()) {
                    RegisterOutcome::Registered => return true,
                    RegisterOutcome::AlreadyReady => {
                        self.replay_notready(em, replay_now()).await;
                        return true;
                    }
                    RegisterOutcome::Full => {
                        self.notready_buf.abandon();
                    }
                },
                PushOutcome::OverflowOrExpired | PushOutcome::Abandoned => {
                    replay_unregister(&self.path);
                }
            }
            // Overflow / TTL expiry / abandoned / registry Full: fall through to `send_key` (`Answer::NotReady`)
            // so `restartlog` honestly records `keys notready=1+` (`SEC-09`) and returns `false`.
            let Some((a, toggled)) = self.send_key(|| Some(k)) else {
                self.last_char_kind = LastCharKind::Unknown;
                return false;
            };
            let handled = self.answer(a);
            if toggled {
                self.update_full_width(em).await;
            }
            return handled;
        }
        // Close the race where `engine::ready()` became true after the top check above: replay FIFO before the new key.
        if !self.notready_buf.is_empty() {
            self.replay_notready(em, replay_now()).await;
        } else if self.notready_buf.is_abandoned() {
            self.notready_buf.reset_ready();
        }
        let (english, composing, window_open) = (self.english, self.composing, self.window_open);
        if english && !composing {
            // English with nothing composed: the app gets every key except when `CjkSpacing` inserts a space
            // before a strict ASCII alnum right after `Han` (docs/spec/english-mixed.md §9).
            let (spacing_on, blocked) = self.cjk_spacing_state();
            if !spacing_on || blocked {
                self.last_char_kind = LastCharKind::Unknown;
                return false;
            }
            if self.last_char_kind == LastCharKind::Han {
                if let Some(ch) = cjk_spacing::strict_ascii_alnum(keyval, state) {
                    self.round.push(&Zeroed::new(cjk_spacing::spaced_ascii_str(ch, false, &mut self.last_char_kind)));
                    return true;
                }
            }
            self.last_char_kind = cjk_spacing::passthrough_next_kind(keyval, state);
            return false;
        }
        let Some((a, toggled)) = self.send_key(|| {
            if english {
                keys::map_key_english(keyval, keycode, state, window_open)
            } else {
                keys::map_key(keyval, keycode, state, window_open)
            }
        }) else {
            self.last_char_kind = LastCharKind::Unknown;
            return false;
        };
        let handled = match a {
            Answer::Out(o) => {
                let (handled, core_error) = (o.handled, o.core_error);
                let still_open = !o.preedit.is_empty() || o.candidate_selected >= 0;
                let (spacing_on, blocked_before_end) = self.absorb(o);
                if handled {
                    true
                } else if !spacing_on || blocked_before_end || core_error || still_open {
                    self.last_char_kind = LastCharKind::Unknown;
                    false
                } else if self.last_char_kind == LastCharKind::Han {
                    if let Some(ch) = cjk_spacing::strict_ascii_alnum(keyval, state) {
                        // Rule 21: in the same `CommitText` as the composition the key sent.
                        self.round.push(&Zeroed::new(cjk_spacing::spaced_ascii_str(ch, false, &mut self.last_char_kind)));
                        true
                    } else {
                        self.last_char_kind = cjk_spacing::passthrough_next_kind(keyval, state);
                        false
                    }
                } else {
                    self.last_char_kind = cjk_spacing::passthrough_next_kind(keyval, state);
                    false
                }
            }
            Answer::NotReady | Answer::Busy => {
                self.last_char_kind = LastCharKind::Unknown;
                false
            }
        };
        if toggled {
            self.update_full_width(em).await;
        }
        handled
    }
}

// `spawn = false`: calls run one after another in the order they arrive, inside zbus's dispatch loop, and property writes with them, but only
// because `serve_ordered` serves the object; the two go together (docs/spec/linux.md §2). A call that waits holds up the calls to every
// object, so nothing here may call the bus and wait for its answer.
#[interface(name = "org.freedesktop.IBus.Engine", spawn = false)]
impl Engine {
    async fn process_key_event(&mut self, keyval: u32, keycode: u32, state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) -> bool {
        let _busy = Busy::enter();
        if self.destroyed {
            self.clear_notready();
            self.timer_on = false;
            return false;
        }
        // PasswordOrPin: every key goes to the app untouched; the core never sees it (nor NotReadyBuf, nor the Shift tracker,
        // nor the switch, nor the restart diagnostics). Nor do keys dropped by English-empty passthrough or map_key / map_key_english.
        if self.gate.passthrough() {
            self.clear_notready();
            self.simplified_hotkey_held = false;
            return false;
        }
        // IBus does not say when a key went up or down.
        let at = || When { told: 0, seen: now_ms() };
        let up = state & keys::IBUS_RELEASE_MASK != 0;
        if !up && self.marks.press(keyval, state, false, at()) {
            // Enter was pressed on a mark and is still down: its repeats are not to send the text. It still ends a Shift tap.
            self.shift.on_event(keyval, state, now_ms());
            return true;
        }
        let handled = self.key_event(keyval, keycode, state, &em).await;
        if up {
            // An app that waits for the answer sends nothing before it: what this took is not time the key was up.
            self.marks.release(keyval, at());
        }
        self.flush(&em).await;
        handled
    }

    async fn candidate_clicked(&mut self, index: u32, _button: u32, _state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        self.clear_notready();
        if self.gate.passthrough() {
            return;
        }
        if !t::takes_clicks(self.hold_until) {
            return;
        }
        let Some(index) = t::clicked(index, self.shown) else {
            return;
        };
        let auth = self.auth();
        let a = engine::pick_with_auth(self.owner, index, auth);
        // Not a key: no first=key line; only NotReady and Busy are counted.
        let noted = match &a {
            Answer::NotReady | Answer::Busy => answered(&a),
            Answer::Out(_) => Answered::Handled,
        };
        rl::lock(&DIAG).answered(noted, since_joined());
        let _ = self.answer(a);
        self.flush(&em).await;
    }

    async fn focus_in(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        FOCUSED.store(true, Ordering::Release);
        self.clear_notready();
        note_first(self.owner.ctx, First::FocusIn);
        self.last_char_kind = LastCharKind::Unknown;
        // A panel that started after `Enable` has not seen the properties: a focus in is the point engines announce them again.
        self.register_engine_properties(&em).await;
    }
    async fn focus_out(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        // IBus commits the shown preedit itself (PREEDIT_COMMIT); the engine only clears its state. Chinese/English stays.
        engine::release(self.owner);
        self.gate.composition_ended();
        self.clear_view(&em).await;
    }
    /// Called instead of `FocusIn` only when `FocusId` is true (never in this slice). `client` is not read. Counts as `FocusIn`
    /// for the restart diagnostics.
    async fn focus_in_id(&mut self, _object_path: &str, _client: &str, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        self.focus_in(em).await;
    }
    async fn focus_out_id(&mut self, _object_path: &str, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        self.focus_out(em).await;
    }
    async fn reset(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        // Clear any shown preedit immediately (PREEDIT_COMMIT only covers focus_out, not Reset).
        self.drop_composition(&em).await;
    }
    async fn enable(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        self.clear_notready();
        note_first(self.owner.ctx, First::Enable);
        self.english = false;
        self.last_char_kind = LastCharKind::Unknown;
        self.register_engine_properties(&em).await;
    }
    async fn disable(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        self.focus_out(em).await;
    }
    async fn set_capabilities(&mut self, _caps: u32) {}
    async fn set_cursor_location(&mut self, _x: i32, _y: i32, _w: i32, _h: i32) {}
    async fn set_cursor_location_relative(&mut self, _x: i32, _y: i32, _w: i32, _h: i32) {}
    async fn set_surrounding_text(&mut self, _text: Value<'_>, _cursor_pos: u32, _anchor_pos: u32) {}
    async fn page_up(&mut self) {}
    async fn page_down(&mut self) {}
    async fn cursor_up(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        // Only with the candidate window open, and never under PasswordOrPin (`send_key`).
        let kind = if self.window_vertical { keys::KIND_UP } else { keys::KIND_LEFT };
        let open = self.window_open;
        if let Some((a, _)) = self.send_key(|| open.then_some(Key { kind, ch: 0, modifiers: 0 })) {
            let _ = self.answer(a);
        }
        self.flush(&em).await;
    }
    async fn cursor_down(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        let kind = if self.window_vertical { keys::KIND_DOWN } else { keys::KIND_RIGHT };
        let open = self.window_open;
        if let Some((a, _)) = self.send_key(|| open.then_some(Key { kind, ch: 0, modifiers: 0 })) {
            let _ = self.answer(a);
        }
        self.flush(&em).await;
    }
    /// A click on `InputMode` (toggle Chinese/English), `FullWidth` (key scheme 2 only), or `SimplifiedOutput` (non-blocking reloader persistence).
    async fn property_activate(&mut self, name: &str, state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        self.clear_notready();
        if self.gate.passthrough() {
            return;
        }
        self.sync_engine_properties(&em).await;
        match t::property_activate(name, state, full_width_allowed()) {
            Some(t::PropertyActivate::InputMode) => self.toggle(&em).await,
            Some(t::PropertyActivate::FullWidth(fw)) => {
                self.full_width = fw;
                if self.marks.marking() {
                    // The core hears of it with the next key, before that key does anything, and it ends the mark: an Enter would not add the word that the screen
                    // says it adds. It is told now, and what it shows then has no mark.
                    let owner = self.owner;
                    let (a, ()) = bopomola_engine::keys::retry_busy(KEY_BUSY_BUDGET, KEY_BUSY_BACKOFF, |a| matches!(a, Answer::Busy), || {
                        (engine::set_full_width(owner, fw, true), ())
                    });
                    let _ = self.answer(a);
                }
                self.update_full_width(&em).await;
            }
            Some(t::PropertyActivate::SimplifiedOutput(next)) => {
                // SEC-01: never block D-Bus under `Busy`; snap back without writing if engine not ready or reloader unavailable.
                let Some(writer) = SIMPLIFIED_WRITER.get().filter(|_| engine::ready()) else {
                    let cur = simplified();
                    self.registered_simplified = Some(cur);
                    let _ = Engine::update_property(&em, t::simplified_output_property(cur)).await;
                    return;
                };
                writer.enqueue((next, Some((self.server.clone(), self.path.clone()))));
            }
            None => {}
        }
        self.flush(&em).await;
    }
    async fn property_show(&mut self, _name: &str) {}
    async fn property_hide(&mut self, _name: &str) {}

    #[zbus(property)]
    fn content_type(&self) -> (u32, u32) {
        self.content_type
    }
    /// Reclassifies (LINUX-C2S §2.1). Entering `PasswordOrPin` mid-composition drops the composition without committing it, so
    /// no Chinese reaches a password field.
    #[zbus(property)]
    async fn set_content_type(&mut self, v: (u32, u32), #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.destroyed {
            return;
        }
        self.clear_notready();
        self.content_type = v;
        if self.gate.set_content_type(v.0, v.1, self.composing) {
            self.drop_composition(&em).await;
        } else if self.gate.blocks_cjk_spacing() || cjk_spacing::is_terminal_purpose(self.content_type.0) {
            self.last_char_kind = LastCharKind::Unknown;
        }
    }
    /// False: ibus-daemon uses FocusIn/FocusOut and one engine object per input context (`FOCUS_ID`).
    #[zbus(property)]
    fn focus_id(&self) -> bool {
        FOCUS_ID
    }
    #[zbus(property)]
    fn active_surrounding_text(&self) -> bool {
        false
    }

    #[zbus(signal)]
    async fn commit_text(em: &SignalEmitter<'_>, text: Value<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn update_preedit_text(em: &SignalEmitter<'_>, text: Value<'_>, cursor_pos: u32, visible: bool, mode: u32) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn update_lookup_table(em: &SignalEmitter<'_>, table: Value<'_>, visible: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn hide_lookup_table(em: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn update_auxiliary_text(em: &SignalEmitter<'_>, text: Value<'_>, visible: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn hide_auxiliary_text(em: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn register_properties(em: &SignalEmitter<'_>, props: Value<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn update_property(em: &SignalEmitter<'_>, prop: Value<'_>) -> zbus::Result<()>;
}
