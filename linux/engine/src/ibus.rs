//! The IBus entry (LINUX-C1 §2.2 items 3-4, LINUX-C2S; docs/spec/linux.md §2): the worker `bopomola-engine --ibus-worker`, run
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

use crate::engine::{self, Answer, LearnAuth};
use crate::profile::{AppIdentity, ClientPolicy};
use crate::rerank::Owner;
use bopomola_engine::privacy::Gate;
use bopomola_engine::restartlog::{self as rl, Answered, Diag, First};
use bopomola_engine::watchdog::{self, Busy};
use bopomola_engine::startup::{self, Prepared};
use bopomola_engine::{config, ibus_types as t, keys};
use shanjie_core::ffi as core_ffi;
use shanjie_win_proto::{Key, Out};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::{interface, ObjectServer};

pub const BUS_NAME: &str = "org.freedesktop.IBus.Bopomola";
const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";
const ENGINE_NAME: &str = "bopomola";
/// All IBus input contexts share one connection id; each engine object is one context (`Owner.ctx`).
const CONN: u64 = 1;
static NEXT_ENGINE: AtomicU64 = AtomicU64::new(1);
/// Key scheme 2 is in force (read from the settings file before any engine object exists): only then is the full-width property registered.
static SCHEME2: AtomicBool = AtomicBool::new(false);
/// The `Shift+Space` full-width state, one property in the IBus menu (GNOME's top bar shows only `InputMode`'s symbol; this one is in the drop-down).
const PROP_FULL_WIDTH: &str = "FullWidth";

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
/// Set by the Factory's first successful `CreateEngine`: the daemon has a live engine object of this worker.
static CREATED: AtomicBool = AtomicBool::new(false);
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

/// Loads, sets the rerank threads, opens learning under the lock, installs, and starts the settings watcher (LINUX-C2S §2.2 item 5,
/// §2.3; LINUX-MT-2). Also the `--socket` entry's loading thread (LINUX-C4 §2.1 item 1). `s` and `stamp` come from `config::load()`
/// read by the caller: on IBus, `run` reads them before any engine object can exist (LINUX-C8: `SCHEME2` is set from them first).
/// On IBus (`Some(restarted)`) it then writes the `ready` line (LINUX-C2S-HEAL step 0), on the first start too; the `--socket` entry
/// passes `None` and writes none (that line times the IBus worker's bus join, which the socket entry does not have).
pub(crate) fn load_and_install(
    s: shanjie_win_proto::settings::Settings,
    stamp: Option<bopomola_engine::reload::Stamp>,
    restarted: Option<bool>,
) {
    let dir = data_root();
    // LINUX-MT-2 (docs/spec/linux.md §2): on 4 or more CPUs the engine that gets installed (the one warm-up returns, which may be a
    // reloaded one) runs its small-model products on 4 threads; the value is read back and printed, which the E2E checks. A rebuild
    // on a settings reload gets the same count (the Reloader below).
    let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    let prepared = startup::prepare(
        cpus,
        || engine::load_with_settings(&dir, &s),
        |e| engine::warmed_with_settings(&dir, &s, e),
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
            eprintln!("bopomola-engine: model load failed");
            std::process::exit(5);
        }
        Prepared::WarmFailed => {
            eprintln!("bopomola-engine: warm-up failed");
            std::process::exit(5);
        }
        Prepared::Ready { engine, threads } => (engine, threads),
    };
    eprintln!("bopomola-engine: rerank threads {threads} (parallelism {cpus})");
    // The process's sole `ShanjieShared`, for rebuilds on hot reload (held by the watcher thread), taken before install.
    // SAFETY: `e` is live and not yet shared with any other thread.
    let shared = unsafe { engine::share(e) };
    let learning = open_learning(e);
    engine::install_with_learning(e, &s, learning);
    // Keys stop being NotReady here. 0 ms when the models were ready before the worker joined the bus.
    if let Some(restarted) = restarted {
        record(rl::ready_line(JOINED.get().map_or(0, |j| j.elapsed().as_millis()), restarted));
    }
    if let Some(path) = config::path() {
        let _ = std::thread::Builder::new().spawn(move || {
            crate::guard::run((), || {
                let mut r = crate::reloader::Reloader::new(dir, shared, s, threads);
                bopomola_engine::reload::watch(&path, stamp, |next| {
                    // LINUX-C8: the full-width property follows the key scheme the engine runs with after the reload (shown from the
                    // next FocusIn/Enable on; a failed rebuild keeps the old scheme).
                    r.apply(next);
                    SCHEME2.store(r.key_scheme() == 2, Ordering::Relaxed);
                })
            })
        });
    }
}

/// The learning folder opened on the not-yet-installed engine, or `None` (no store: learning in memory only).
#[cfg(target_os = "linux")]
fn open_learning(e: *mut shanjie_core::ffi::ShanjieEngine) -> Option<std::ffi::CString> {
    use bopomola_engine::learnlock;
    let xdg = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    match learnlock::acquire(xdg.as_deref(), home.as_deref()) {
        // SAFETY: `e` is warmed and not yet exposed to any client thread.
        Ok(dir) => unsafe { engine::open_learning_raw(e, &dir) },
        Err(f) => {
            eprintln!("{}", learnlock::message(&f));
            None
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn open_learning(_e: *mut shanjie_core::ffi::ShanjieEngine) -> Option<std::ffi::CString> {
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
    eprintln!("{line}");
    #[cfg(target_os = "linux")]
    if let Ok(s) = std::os::unix::net::UnixDatagram::unbound() {
        if s.set_nonblocking(true).is_ok() {
            let _ = s.send_to(t::journal_datagram(&line).as_bytes(), JOURNAL_SOCKET);
        }
    }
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
    t::reselect_rounds(
        |at| match t::reselect_wait(at, joined.elapsed()) {
            Some(d) => {
                std::thread::sleep(d);
                true
            }
            None => false,
        },
        || CREATED.load(Ordering::Acquire),
        || read_global_engine(conn),
        || set_global_engine(conn),
        record,
    );
}

/// The worker's whole life; `restarted`: started again by the supervisor after an abnormal exit.
pub fn run(restarted: bool) -> i32 {
    let Some(addr) = ibus_address() else {
        eprintln!("bopomola-engine: no IBUS_ADDRESS");
        return 3;
    };
    watchdog::spawn();
    *rl::lock(&DIAG) = Diag::new(restarted);
    // LINUX-C8: libchewing's habits (key scheme 2, punctuation layout 2) unless the file says otherwise; `engine::load_with_settings`
    // adds the Linux punctuation table (the Windows one) for the other habits. Read here, before the bus is joined, so `SCHEME2`
    // is set before any engine object exists.
    let (s, stamp) = config::load();
    SCHEME2.store(s.key_scheme == 2, Ordering::Relaxed);
    // Models load off the bus thread: until `engine::ready()`, keys pass through to the app (the host's NotReady).
    std::thread::spawn(move || load_and_install(s, stamp, Some(restarted)));
    let conn = zbus::blocking::connection::Builder::address(addr.as_str())
        .and_then(|b| b.serve_at(FACTORY_PATH, Factory))
        .and_then(|b| b.name(BUS_NAME))
        .and_then(|b| b.build());
    let conn = match conn {
        Ok(c) => c,
        Err(_) => {
            eprintln!("bopomola-engine: cannot join the IBus bus");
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
        server
            .at(
                &path,
                Engine { owner: Owner { conn: CONN, ctx: id }, window_open: false, window_vertical: true, content_type: (0, 0), gate: Gate::default(), composing: false, full_width: false },
            )
            .await?;
        server.at(&path, Service { owner: Owner { conn: CONN, ctx: id } }).await?;
        CREATED.store(true, Ordering::Release);
        Ok(path)
    }
}

/// `org.freedesktop.IBus.Service`: ibus-daemon calls `Destroy` when the input context goes away.
struct Service {
    owner: Owner,
}

#[interface(name = "org.freedesktop.IBus.Service")]
impl Service {
    async fn destroy(&self, #[zbus(object_server)] server: &ObjectServer, #[zbus(header)] hdr: zbus::message::Header<'_>) {
        let _busy = Busy::enter();
        engine::release(self.owner);
        if let Some(path) = hdr.path().map(|p| p.to_owned()) {
            let _ = server.remove::<Engine, _>(&path).await;
            let _ = server.remove::<Service, _>(&path).await;
        }
    }
}

struct Engine {
    owner: Owner,
    /// The candidate window is open (`candidate_selected >= 0` in the last `Out`): Page Up/Down are the core's then.
    window_open: bool,
    /// Orientation of the currently open candidate window (`candidate_vertical != 0`): vertical scrolls with Up/Down, horizontal with Left/Right.
    window_vertical: bool,
    /// `ContentType` (purpose, hints) as last written.
    content_type: (u32, u32),
    /// The privacy gate: the level of `content_type` (and of the program name), and the composition's sticky privacy.
    gate: Gate,
    /// A composition is open: the core's last answered preedit was not empty and it has not been dropped since.
    composing: bool,
    /// The full-width state of this input context (LINUX-C8): `engine::key_with_full_width` hands it to the core with each key and reads it back (`Shift+Space` toggles it).
    full_width: bool,
}

impl Engine {
    async fn apply(&mut self, em: &SignalEmitter<'_>, o: &Out) {
        if !o.commit.is_empty() {
            let _ = Engine::commit_text(em, t::text(&t::utf16(&o.commit), false)).await;
        }
        if o.preedit.is_empty() {
            let _ = Engine::update_preedit_text(em, t::text("", false), 0, false, t::PREEDIT_COMMIT).await;
        } else {
            let cursor = t::cursor_chars(&o.preedit, o.cursor_utf16);
            let _ = Engine::update_preedit_text(em, t::text(&t::utf16(&o.preedit), true), cursor, true, t::PREEDIT_COMMIT).await;
        }
        // Only an open candidate window is shown in this slice; the passive prediction row is LINUX-C2.
        self.window_open = o.candidate_selected >= 0 && !o.candidates.is_empty();
        self.window_vertical = o.candidate_vertical != 0;
        if self.window_open {
            let cands: Vec<String> = o.candidates.iter().map(|c| t::utf16(c)).collect();
            let table = t::lookup_table(&cands, u32::try_from(o.candidate_selected).ok(), self.window_vertical);
            let _ = Engine::update_lookup_table(em, table, true).await;
        } else {
            let _ = Engine::hide_lookup_table(em).await;
        }
    }

    /// The learning authority for one call into the core, sampled from the gate now (never cached).
    fn auth(&mut self) -> LearnAuth {
        let (write, read) = self.gate.sample();
        LearnAuth { write, read }
    }

    /// Drops the composition without committing it (into `PasswordOrPin`, or `Reset`): releases the core's state, hides the
    /// candidate window and clears the shown preedit.
    async fn drop_composition(&mut self, em: &SignalEmitter<'_>) {
        engine::release(self.owner);
        self.gate.composition_ended();
        self.composing = false;
        self.window_open = false;
        let _ = Engine::hide_lookup_table(em).await;
        let _ = Engine::update_preedit_text(em, t::text("", false), 0, false, t::PREEDIT_COMMIT).await;
    }

    /// One key into `engine::key_with_full_width`, past the password/PIN gate and `key` (`None`: not for the core), with
    /// its learning authority sampled at the call (LINUX-C2S) and the full-width state riding along (LINUX-C8); noted for the
    /// restart diagnostics (`restartlog::send_key`). `None`: the key goes to the app and the core was not called.
    fn send_key(&mut self, key: impl FnOnce() -> Option<Key>) -> Option<(Answer, bool)> {
        let owner = self.owner;
        let passthrough = self.gate.passthrough();
        let full_width = self.full_width;
        let (a, fw) = rl::send_key(
            &DIAG,
            owner.ctx,
            since_joined(),
            passthrough,
            key,
            |k| {
                let auth = self.auth();
                engine::key_with_full_width(owner, k, policy(), &[], auth, full_width)
            },
            |(a, _)| answered(a),
            record,
        )?;
        let toggled = fw != self.full_width;
        self.full_width = fw;
        Some((a, toggled))
    }

    /// The `FullWidth` property as it stands now (key scheme 2 only).
    async fn show_full_width(&self, em: &SignalEmitter<'_>, register: bool) {
        if !SCHEME2.load(Ordering::Relaxed) {
            return;
        }
        let p = t::toggle_property(PROP_FULL_WIDTH, "全形", "切換全形與半形（Shift+空白）", if self.full_width { "全" } else { "半" }, self.full_width);
        if register {
            let _ = Engine::register_properties(em, t::prop_list(vec![p])).await;
        } else {
            let _ = Engine::update_property(em, p).await;
        }
    }

    async fn answer(&mut self, em: &SignalEmitter<'_>, a: Answer) -> bool {
        match a {
            Answer::Out(o) => {
                self.apply(em, &o).await;
                self.composing = !o.preedit.is_empty();
                if o.preedit.is_empty() {
                    self.gate.composition_ended();
                }
                o.handled
            }
            // Not loaded yet, or the engine lock is busy: the key goes to the app.
            Answer::NotReady | Answer::Busy => false,
        }
    }
}

#[interface(name = "org.freedesktop.IBus.Engine")]
impl Engine {
    async fn process_key_event(&mut self, keyval: u32, keycode: u32, state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) -> bool {
        let _busy = Busy::enter();
        // PasswordOrPin: every key goes to the app untouched; the core never sees it, and neither do the diagnostics. Nor do
        // keys map_key drops (releases, Alt, keys off the table).
        let window_open = self.window_open;
        let Some((a, toggled)) = self.send_key(|| keys::map_key(keyval, keycode, state, window_open)) else {
            return false;
        };
        let handled = self.answer(&em, a).await;
        if toggled {
            self.show_full_width(&em, false).await;
        }
        handled
    }

    async fn candidate_clicked(&mut self, index: u32, _button: u32, _state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        if self.gate.passthrough() {
            return;
        }
        let auth = self.auth();
        let a = engine::pick_with_auth(self.owner, index, auth);
        // Not a key: no first=key line; only NotReady and Busy are counted.
        let noted = match &a {
            Answer::NotReady | Answer::Busy => answered(&a),
            Answer::Out(_) => Answered::Handled,
        };
        rl::lock(&DIAG).answered(noted, since_joined());
        let _ = self.answer(&em, a).await;
    }

    async fn focus_in(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        note_first(self.owner.ctx, First::FocusIn);
        self.show_full_width(&em, true).await;
    }
    async fn focus_out(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        // IBus commits the shown preedit itself (PREEDIT_COMMIT); the engine only clears its state.
        engine::release(self.owner);
        self.gate.composition_ended();
        self.composing = false;
        self.window_open = false;
        let _ = Engine::hide_lookup_table(&em).await;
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
        // Clear any shown preedit immediately (PREEDIT_COMMIT only covers focus_out, not Reset).
        self.drop_composition(&em).await;
    }
    async fn enable(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        note_first(self.owner.ctx, First::Enable);
        self.show_full_width(&em, true).await;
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
        // Only with the candidate window open, and never under PasswordOrPin (`send_key`).
        let kind = if self.window_vertical { keys::KIND_UP } else { keys::KIND_LEFT };
        let open = self.window_open;
        if let Some((a, _)) = self.send_key(|| open.then_some(Key { kind, ch: 0, modifiers: 0 })) {
            let _ = self.answer(&em, a).await;
        }
    }
    async fn cursor_down(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let _busy = Busy::enter();
        let kind = if self.window_vertical { keys::KIND_DOWN } else { keys::KIND_RIGHT };
        let open = self.window_open;
        if let Some((a, _)) = self.send_key(|| open.then_some(Key { kind, ch: 0, modifiers: 0 })) {
            let _ = self.answer(&em, a).await;
        }
    }
    /// A click on the `FullWidth` toggle in the IBus menu: the state goes into the core with the next key.
    async fn property_activate(&mut self, name: &str, state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        if name == PROP_FULL_WIDTH && SCHEME2.load(Ordering::Relaxed) {
            self.full_width = state == t::PROP_STATE_CHECKED;
            self.show_full_width(&em, false).await;
        }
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
        self.content_type = v;
        if self.gate.set_content_type(v.0, v.1, self.composing) {
            self.drop_composition(&em).await;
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
    async fn register_properties(em: &SignalEmitter<'_>, props: Value<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn update_property(em: &SignalEmitter<'_>, prop: Value<'_>) -> zbus::Result<()>;
}
