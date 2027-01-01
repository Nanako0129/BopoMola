//! One connection of the resident host (docs/spec/windows-tip.md §5.4 and §5.5): from the first message to the last, on whatever carries it (`Port`: the
//! named pipe of `server`, or a pair of channels in the tests, which run on every platform).
//!
//! A connection is pinned to the protocol of its first `Hello`, this build's or one of `compat::OLD_WIRES` (WIN-PROTO-COMPAT). The version decides how
//! messages are read and written, what an old DLL can draw and the few things listed there; the checks of the client, the limits and the learning rights
//! are the same code for all of them. Every answer leaves through `send`, which writes it for the version of the connection.
//!
//! R2: whatever holds typed text here is zeroed on every way out, a panic included (`wipe::Zeroed`).

use crate::bell;
use crate::diag;
use crate::engine::{self, Answer, LearnAuth, Owner, OwnerDll};
use crate::guard;
use crate::profile::{self, AppIdentity, ClientPolicy};
use crate::startup;
use crate::timing;
use shanjie_win_proto::compat::{to_wire, OldWire, WireVer, OLD_WIRES};
use shanjie_win_proto::settings;
use shanjie_win_proto::wipe::Zeroed;
use shanjie_win_proto::{self as proto, Accept, ClientMsg, HostSession, MenuAction, PollResult, Polled, ServerMsg};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const MENU_LAUNCH_MIN_GAP: Duration = Duration::from_secs(2);
const MENU_WRITE_MIN_GAP: Duration = Duration::from_millis(150);
static MENU_LAUNCH_LAST: Mutex<Option<Instant>> = Mutex::new(None);
static MENU_WRITE_LAST: Mutex<Option<Instant>> = Mutex::new(None);

const PER_CLIENT: u32 = 4;
const HELLO: Duration = Duration::from_secs(1);
/// Connections of one process at a time from the moment they are made: without a `Hello`, welcomed, and waiting for the client to close after a refusal.
/// Above `PER_CLIENT`, so that a client over that limit is still told so.
const PER_PROCESS: u32 = 2 * PER_CLIENT;
/// Connections of all sandboxed processes together; what is left of the pipe's instances is for the desktop apps.
pub const SANDBOXED: u32 = 48;

/// What a connection needs from the system around it.
pub trait Port {
    /// One whole message, waited for at most `within` (for ever without it). `None`: the connection is over. Only with `allow_import` may it be longer than
    /// `proto::MAX_LEN`, and then only an `ImportUserWords` (`proto::read_frame_allowing_import`).
    fn read_frame(&mut self, within: Option<Duration>, allow_import: bool) -> Option<Vec<u8>>;
    /// Writes one message; `false` ends the connection.
    fn write(&mut self, frame: &[u8]) -> bool;
    /// Gives the client a moment to read the last answer before the connection closes.
    fn linger(&mut self);
    /// The verified token facts of the client; `None` refuses it.
    fn check_client(&mut self) -> Option<Client>;
    /// Whether the client is the settings app installed beside this host.
    fn is_settings_app(&self, client: &Client) -> bool;
    /// The sanitized file name of the client's program, for the diagnostic record.
    fn process_name(&self, client: &Client) -> String;
    /// Starts the settings app.
    fn open_settings(&mut self, arg: Option<&'static str>);
    /// Stores one setting of the user; `false` when it was not stored.
    fn write_setting(&mut self, name: &str, value: u32) -> bool;
    /// Switches the client's app between chat and formal; the stored list when it changed.
    fn toggle_app_profile(&mut self, client: &Client) -> Option<BTreeMap<String, u8>>;
}

/// One connection from its first message to its end; the engine then keeps nothing of it, whatever ended it.
pub fn run(port: &mut impl Port, conn: u64) {
    run_accepting(port, conn, &OLD_WIRES);
}

/// `run` with the old protocols `old`.
pub fn run_accepting(port: &mut impl Port, conn: u64, old: &'static [OldWire]) {
    guard::run((), || serve(port, conn, old));
    engine::drop_connection(conn);
}

/// Writes `m` for a connection of `ver`; `false` ends the connection. An answer that version cannot take is not sent and nothing is sent in its place: a
/// made-up one could insert or delete text the user did not type. It is counted, without its text.
fn send(port: &mut impl Port, ver: WireVer, seq: u64, m: &ServerMsg) -> bool {
    match to_wire(ver, seq, m).map(Zeroed::new) {
        Some(f) => port.write(&f),
        None => {
            diag::record_unsendable(ver.proto());
            false
        }
    }
}

fn last_word(port: &mut impl Port, ver: WireVer, seq: u64, m: &ServerMsg) {
    if send(port, ver, seq, m) {
        port.linger();
    }
}

/// The answer of the engine as a message.
fn reply(a: Answer) -> Zeroed<ServerMsg> {
    Zeroed::new(match a {
        Answer::Out(o) => ServerMsg::Out(o),
        Answer::Busy => ServerMsg::Busy,
        Answer::NotReady => ServerMsg::NotReady,
    })
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Who {
    AppContainer(Vec<u8>),
    Pid(u32),
}

static PER: Mutex<BTreeMap<Who, u32>> = Mutex::new(BTreeMap::new());

struct Slot(Who);

impl Slot {
    fn take(who: Who) -> Option<Slot> {
        let mut m = PER.lock().unwrap_or_else(PoisonError::into_inner);
        let n = m.entry(who.clone()).or_insert(0);
        if *n >= PER_CLIENT {
            return None;
        }
        *n += 1;
        Some(Slot(who))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut m = PER.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = m.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.0);
            }
        }
    }
}

/// Counts the connections there are, before a word is read from them (docs/spec/windows-tip.md §5.4).
pub struct Door(Mutex<Inside>);

#[derive(Default)]
struct Inside {
    per_process: BTreeMap<u32, u32>,
    sandboxed: u32,
}

/// A connection counted by a `Door`, until dropped.
pub struct Entered<'a> {
    door: &'a Door,
    pid: u32,
    sandboxed: bool,
}

impl Door {
    pub const fn new() -> Door {
        Door(Mutex::new(Inside { per_process: BTreeMap::new(), sandboxed: 0 }))
    }

    fn inside(&self) -> std::sync::MutexGuard<'_, Inside> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None`: too many already. `sandboxed` is asked only for a process that is below its own limit; a process that could not be told apart
    /// (`pid` `None`, all of them counted as one) should answer yes.
    pub fn enter(&self, pid: Option<u32>, sandboxed: impl FnOnce() -> bool) -> Option<Entered<'_>> {
        let pid = pid.unwrap_or(0);
        if self.inside().per_process.get(&pid).is_some_and(|&n| n >= PER_PROCESS) {
            return None;
        }
        // Not under the lock: it asks the system.
        let sandboxed = sandboxed();
        let mut m = self.inside();
        let n = m.per_process.get(&pid).copied().unwrap_or(0);
        if n >= PER_PROCESS || (sandboxed && m.sandboxed >= SANDBOXED) {
            return None;
        }
        m.per_process.insert(pid, n + 1);
        m.sandboxed += u32::from(sandboxed);
        drop(m);
        Some(Entered { door: self, pid, sandboxed })
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        let mut m = self.door.inside();
        m.sandboxed -= u32::from(self.sandboxed);
        if let Some(n) = m.per_process.get_mut(&self.pid) {
            *n -= 1;
            if *n == 0 {
                m.per_process.remove(&self.pid);
            }
        }
    }
}

/// Verified client token facts and OS-verified PID, kept on the connection (WIN-W1 §1.3, W1-02; WIN-W12 S3).
pub struct Client {
    pub who: Who,
    pub app_container: bool,
    pub restricted: bool,
    pub integrity: u32,
    pub elevated: bool,
    /// Non-zero PID from `GetNamedPipeClientProcessId`; `None` on failure or 0 (never falls back to 0).
    pub pid: Option<u32>,
    /// Per-boot hashed OS-verified exe identity ONLY when `may_toggle_app_chat` passed and exe is non-blocked (WIN-W12 S3 / W5 F8).
    /// `None` for AppContainer, Low, Restricted, Elevated, password managers, `shanjie-settings.exe`, `shanjie-host.exe`, or unresolved PID.
    pub verified_app_chat: Option<AppIdentity>,
}

/// Returns global `ClientConfig` with this connection's OS-verified `app_chat_state` overlaid from `CONFIG_CACHE` (never locks `SHARED`; WIN-W12 §1.3, S3).
fn client_config_for(client: &Client) -> proto::ClientConfig {
    engine::client_config_for(client.verified_app_chat)
}

/// What a toggle of the taskbar menu turns a setting that is `on` into. An old DLL shows Prediction, English and Abbreviation as off whatever they are
/// (WIN-PROTO-COMPAT §4.3a), so a click there means on.
const fn toggled(on: bool, old_dll: bool) -> bool {
    old_dll || !on
}

/// Handles an authorized `ClientMsg::MenuAction` (WIN-W12 S1, S3, S4, S5, S7, S8).
/// Connection threads NEVER touch `SharedHandle`; all HKCU writes are serialized and rate-limited (`>= 150 ms`),
/// and UI launches are globally rate-limited (`>= 2 s`).
fn handle_menu_action(port: &mut impl Port, client: &Client, old_dll: bool, action: MenuAction) {
    let live_cfg = engine::client_config();
    let may_toggle_chat = startup::may_toggle_app_chat(client.app_container, client.restricted, client.elevated, client.integrity);
    if !startup::menu_action_precondition_ok(
        action,
        &live_cfg,
        may_toggle_chat,
        cfg!(feature = "release-ids"),
        cfg!(feature = "timing"),
        proto::APP_VERSION.tuple(),
    ) {
        return;
    }

    match action {
        MenuAction::OpenSettings | MenuAction::OpenClearLearning | MenuAction::OpenUpdatePage => {
            {
                let mut last = MENU_LAUNCH_LAST.lock().unwrap_or_else(PoisonError::into_inner);
                if !startup::rate_limit_allow(&mut last, Instant::now(), MENU_LAUNCH_MIN_GAP) {
                    return;
                }
            }
            let arg = match action {
                MenuAction::OpenSettings => None,
                MenuAction::OpenClearLearning => Some("--clear-learning"),
                MenuAction::OpenUpdatePage => Some("--open-update"),
                _ => return,
            };
            port.open_settings(arg);
        }
        MenuAction::SetLayoutStandard
        | MenuAction::SetLayoutEten
        | MenuAction::SetLayoutFlypy
        | MenuAction::SetLayoutPinyin
        | MenuAction::ToggleSimplifiedOutput
        | MenuAction::ToggleDemoteSensitive
        | MenuAction::TogglePrediction
        | MenuAction::ToggleAbbreviation
        | MenuAction::ToggleEnglish
        | MenuAction::ToggleRerank
        | MenuAction::ToggleThisAppChat => {
            // Single mutex serializes ALL HKCU toggle writes and enforces >= 150 ms global monotonic rate limit (S7).
            let mut last = MENU_WRITE_LAST.lock().unwrap_or_else(PoisonError::into_inner);
            if !startup::rate_limit_allow(&mut last, Instant::now(), MENU_WRITE_MIN_GAP) {
                return;
            }
            // Re-read authoritative `live_cfg` inside the write mutex so back-to-back toggles never race.
            let cfg = engine::client_config();
            if !startup::menu_action_precondition_ok(
                action,
                &cfg,
                may_toggle_chat,
                cfg!(feature = "release-ids"),
                cfg!(feature = "timing"),
                proto::APP_VERSION.tuple(),
            ) {
                return;
            }
            match action {
                MenuAction::SetLayoutStandard => {
                    // Layout rebuild is performed exclusively by the single `settings_reg` watcher thread (S7).
                    let _ = port.write_setting(settings::VAL_LAYOUT, 0);
                }
                MenuAction::SetLayoutEten => {
                    let _ = port.write_setting(settings::VAL_LAYOUT, 1);
                }
                MenuAction::SetLayoutFlypy => {
                    let _ = port.write_setting(settings::VAL_LAYOUT, 2);
                }
                MenuAction::SetLayoutPinyin => {
                    let _ = port.write_setting(settings::VAL_LAYOUT, 3);
                }
                MenuAction::ToggleSimplifiedOutput => {
                    let next = !cfg.simplified_output;
                    if port.write_setting(settings::VAL_SIMPLIFIED_OUTPUT, u32::from(next)) {
                        engine::update_in_place_field(|s| s.simplified_output = next);
                    }
                }
                MenuAction::ToggleDemoteSensitive => {
                    let next = !cfg.demote_sensitive;
                    if port.write_setting(settings::VAL_DEMOTE_SENSITIVE, u32::from(next)) {
                        engine::update_in_place_field(|s| s.demote_sensitive = next);
                    }
                }
                MenuAction::TogglePrediction => {
                    let next = toggled(cfg.prediction, old_dll);
                    if next != cfg.prediction && port.write_setting(settings::VAL_PREDICTION, u32::from(next)) {
                        engine::update_in_place_field(|s| s.prediction = next);
                    }
                }
                MenuAction::ToggleAbbreviation => {
                    let next = toggled(cfg.abbreviation, old_dll);
                    if next != cfg.abbreviation && port.write_setting(settings::VAL_ABBREVIATION, u32::from(next)) {
                        engine::update_in_place_field(|s| s.abbreviation = next);
                    }
                }
                MenuAction::ToggleEnglish => {
                    let next = toggled(cfg.english, old_dll);
                    if next != cfg.english && port.write_setting(settings::VAL_ENGLISH, u32::from(next)) {
                        engine::update_in_place_field(|s| s.english = next);
                    }
                }
                MenuAction::ToggleRerank => {
                    let next = !cfg.rerank;
                    if port.write_setting(settings::VAL_RERANK, u32::from(next)) {
                        engine::update_in_place_field(|s| s.rerank = next);
                    }
                }
                MenuAction::ToggleThisAppChat => {
                    // S3: OS-verified client PID image basename ONLY; NEVER fall back to `Hello.app_id`.
                    if let Some(updated_map) = port.toggle_app_profile(client) {
                        engine::update_app_profiles(updated_map);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Per-connection cap on tracked `ctx` full-width entries (`WIN-S1-FW-CAPSHIFT-1`, SEC-03).
const FULL_WIDTH_MAX: usize = 4096;

/// Clears per-connection `full_width` when `out_gen` advances past `fw_cfg_gen`, and returns
/// whether the live configuration allows full-width (`key_scheme ∈ {1, 2} && layout <= 1`).
fn sync_full_width_gen(full_width: &mut HashSet<u64>, fw_cfg_gen: &mut u64, out_gen: u64) -> bool {
    if out_gen != 0 && out_gen != *fw_cfg_gen {
        full_width.clear();
        *fw_cfg_gen = out_gen;
    }
    engine::full_width_allowed()
}

/// Stamps authoritative `Out.full_width` for `ctx` on any `Out`-bearing reply (`SEC-06`).
fn stamp_out_full_width(full_width: &mut HashSet<u64>, fw_cfg_gen: &mut u64, ctx: u64, out: &mut proto::Out) {
    let allowed = sync_full_width_gen(full_width, fw_cfg_gen, out.config_gen);
    if !allowed {
        full_width.remove(&ctx);
    }
    out.full_width = allowed && full_width.contains(&ctx);
}

/// Updates per-connection `full_width` after `engine::key_with_full_width` returns `(ans, fw)`
/// and returns the authoritative post-key full-width flag for `ctx`.
#[allow(clippy::too_many_arguments)]
fn apply_post_key_full_width(
    full_width: &mut HashSet<u64>,
    fw_cfg_gen: &mut u64,
    ctx: u64,
    fw_in: bool,
    fw: bool,
    layout_ok: bool,
    out_config_gen: Option<u64>,
    post_layout_ok: impl FnOnce() -> bool,
) -> bool {
    let mut post_fw_ok = layout_ok;
    let mut post_fw = fw;
    if let Some(out_gen) = out_config_gen {
        if out_gen != 0 && out_gen != *fw_cfg_gen {
            full_width.clear();
            *fw_cfg_gen = out_gen;
            post_fw_ok = post_layout_ok();
            post_fw = fw != fw_in;
        }
    }
    if post_fw_ok && post_fw {
        if full_width.len() >= FULL_WIDTH_MAX && !full_width.contains(&ctx) {
            full_width.clear();
        }
        full_width.insert(ctx);
        true
    } else {
        full_width.remove(&ctx);
        false
    }
}

fn serve(port: &mut impl Port, conn: u64, old: &'static [OldWire]) {
    let Some(first) = port.read_frame(Some(HELLO), false).map(Zeroed::new) else { return };
    let mut session = HostSession::accepting(old);
    let accepted = session.accept(&first);
    drop(first);
    // The version of the first `Hello` is the connection's: every answer below is written in it.
    let ver = session.version();
    let (seq, hello) = match accepted {
        Accept::Msg(seq, m) => (seq, Zeroed::new(m)),
        // `ver` is this build's own here: the DLLs read a `Refuse` whatever its version.
        Accept::VersionMismatch(seq) => return last_word(port, ver, seq, &ServerMsg::Refuse { reason: proto::REFUSE_PROTO }),
        Accept::Drop => return,
    };
    let ClientMsg::Hello { app_id, build_hash, tid, .. } = &*hello else { return };
    let tid = *tid;
    // The DLL draws less when the builds differ, whatever the protocol: `engine::core_settings` keeps the core to that.
    let dll = OwnerDll { ver, same_build: *build_hash == proto::BUILD_HASH };
    // F8: hash `Hello.app_id` immediately using per-boot random key and discard plaintext before storing connection state.
    let identity = AppIdentity::from_hello_app_id(app_id);
    drop(hello);
    let Some(client) = port.check_client() else { return last_word(port, ver, seq, &ServerMsg::Refuse { reason: proto::REFUSE_CLIENT }) };
    if !engine::ready() {
        return last_word(port, ver, seq, &ServerMsg::NotReady);
    }
    let Some(_slot) = Slot::take(client.who.clone()) else { return last_word(port, ver, seq, &ServerMsg::Refuse { reason: proto::REFUSE_LIMIT }) };
    // For the doorbell, until this function is left in any way: before `drop_connection`, so a finished job of a connection that has ended rings nowhere.
    let _bell = bell::open(conn, client.pid, tid);
    if client.app_container {
        timing::record(timing::EV_HOST_APPCONTAINER, 1, 1);
    }
    let policy = ClientPolicy {
        allow_left_context: profile::token_allows_left_context(client.elevated, client.integrity, client.app_container, client.restricted),
        is_app_container: client.app_container,
        identity,
    };
    // W1-02: host derives sanitized process basename strictly from verified `client.pid`, never `Hello.app_id`.
    // Skip recording `shanjie-settings.exe` itself so opening/focusing/polling settings never fabricates diag entries.
    if !port.is_settings_app(&client) {
        diag::record_app_switch(&port.process_name(&client));
    }
    if !send(port, ver, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: client_config_for(&client) }) {
        return;
    }
    // F2/F3/F6/F7: derive per-connection base learning read/write authority strictly from verified client token;
    // `ClientMsg::Key.allow_learning`, `Pick.allow_learning`, `SetAscii.allow_learning` (and `g.ctx_allow_learning` for `Pick`/`Page`)
    // may only narrow write authority, never widen it.
    // The version's row in the list of old DLLs is one condition more, taken in here and nowhere else (§4.4).
    let may_learn_write = session.learn_write() && startup::may_learn_write(client.app_container, client.restricted, client.elevated, client.integrity);
    let may_learn_read = startup::may_learn_read(client.app_container, client.restricted, client.integrity);
    // docs/spec/windows-tip.md §5.5: the settings app alone, as `GetDiag`, may send a file of words, the one message that may be long, and ask how a reading
    // is ranked. Known before its first message is read: from anyone else nothing longer than `MAX_LEN` is.
    let allow_import = startup::may_get_diag(client.app_container, client.restricted, client.elevated, client.integrity, port.is_settings_app(&client));
    // The full-width state is kept only for a DLL that is told of it: for an older one every key starts half-width (§4.3b).
    let full_width_allowed = || ver.knows_full_width() && engine::full_width_allowed();
    let mut full_width: HashSet<u64> = HashSet::new();
    let mut fw_cfg_gen: u64 = engine::config_gen();
    loop {
        let Some(f) = port.read_frame(None, allow_import).map(Zeroed::new) else { return };
        let t0 = timing::now_us();
        let Accept::Msg(seq, msg) = session.accept(&f) else { return };
        drop(f);
        let msg = Zeroed::new(msg);
        match &*msg {
            &ClientMsg::Key { ctx, key, allow_learning, ref left_context } => {
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let sanitized = proto::Key { modifiers: startup::sanitize_modifiers(key.modifiers), ..key };
                let cur_gen = engine::config_gen();
                if cur_gen != fw_cfg_gen {
                    full_width.clear();
                    fw_cfg_gen = cur_gen;
                }
                let fw_ok = full_width_allowed();
                let fw_in = fw_ok && full_width.contains(&ctx);
                let (ans, fw_out) = engine::key_from_dll(dll, Owner { conn, ctx }, sanitized, policy, left_context, auth, fw_in);
                let mut m = reply(ans);
                if let ServerMsg::Out(o) = &mut *m {
                    let eff = apply_post_key_full_width(
                        &mut full_width,
                        &mut fw_cfg_gen,
                        ctx,
                        fw_in,
                        fw_out,
                        fw_ok,
                        Some(o.config_gen),
                        full_width_allowed,
                    );
                    o.full_width = eff;
                }
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::Poll { ctx, snap } => {
                let mut m = Zeroed::new(ServerMsg::Polled(engine::poll(Owner { conn, ctx }, snap)));
                if let ServerMsg::Polled(Polled { what: PollResult::Snapshot { out, .. }, .. }) = &mut *m {
                    stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, out);
                    timing::record(timing::EV_ASKED_RESULT, t0, t0);
                } else {
                    timing::record(timing::EV_ASKED_NONE, t0, t0);
                }
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::GetConfig => {
                if !send(port, ver, seq, &ServerMsg::Config(client_config_for(&client))) {
                    return;
                }
            }
            &ClientMsg::Pick { ctx, index, allow_learning } => {
                // PROTO 10: the client's flag only narrows the token's gate (the text service sends `true`).
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let mut m = reply(engine::pick_with_auth(Owner { conn, ctx }, index, auth));
                if let ServerMsg::Out(o) = &mut *m {
                    stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, o);
                }
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::Page { ctx, delta } => {
                let auth = LearnAuth { write: may_learn_write, read: may_learn_read };
                let mut m = reply(engine::page_with_auth(Owner { conn, ctx }, delta, auth));
                if let ServerMsg::Out(o) = &mut *m {
                    stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, o);
                }
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::SetAscii { ctx, on, allow_learning } => {
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let mut m = reply(engine::set_ascii_with_auth(Owner { conn, ctx }, on, auth));
                if let ServerMsg::Out(o) = &mut *m {
                    if !o.core_error && !o.took_over {
                        diag::record_ascii(if on { "ascii_on" } else { "ascii_off" });
                    }
                    stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, o);
                }
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::SetFullWidth { ctx, on } => {
                // SEC-03: per-context volatile input state; zero learning/disk/diag writes; allowed for all authenticated clients.
                let mut m = reply(engine::set_full_width(Owner { conn, ctx }, on, false));
                if let ServerMsg::Out(o) = &mut *m {
                    let allowed = sync_full_width_gen(&mut full_width, &mut fw_cfg_gen, o.config_gen);
                    let eff = allowed && !o.core_error && o.full_width;
                    if eff {
                        if full_width.len() >= FULL_WIDTH_MAX && !full_width.contains(&ctx) {
                            full_width.clear();
                        }
                        full_width.insert(ctx);
                    } else {
                        full_width.remove(&ctx);
                    }
                    o.full_width = eff;
                }
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::InsertSymbol { ctx, ref symbol_utf16, allow_learning } => {
                // WIN-PUNCT-KEYPAD-1 (`[F2]`, `[F8]`): narrow learning write by token gate, stamp Out.full_width,
                // and zero `symbol_utf16` on every exit path (`msg`).
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let mut m = reply(engine::insert_symbol_with_auth(Owner { conn, ctx }, symbol_utf16, auth));
                if let ServerMsg::Out(o) = &mut *m {
                    stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, o);
                }
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::GetDiag => {
                // W1-02: strictly medium, non-AC, non-restricted, non-elevated, verified PID == `<install_dir>\shanjie-settings.exe`.
                let image_ok = port.is_settings_app(&client);
                if !startup::may_get_diag(client.app_container, client.restricted, client.elevated, client.integrity, image_ok) {
                    return;
                }
                let (clear_gen, empty, text) = diag::export();
                if !send(port, ver, seq, &ServerMsg::Diag { clear_gen, empty, text }) {
                    return;
                }
            }
            &ClientMsg::ClearLearning => {
                // Self-contained authorization gate (WIN-W1 §1.2, WIN-W4 §1.2, F3):
                // only !app_container && !restricted && integrity >= MEDIUM_RID.
                if !startup::may_clear_learning(client.app_container, client.restricted, client.integrity) {
                    return;
                }
                let ok = engine::clear_learning();
                if !send(port, ver, seq, &ServerMsg::Cleared { ok }) {
                    return;
                }
            }
            ClientMsg::ListUserWords { .. } | ClientMsg::RemoveUserWord { .. } | ClientMsg::DiscardUnreadable { .. } | ClientMsg::ClearUserWords => {
                // docs/spec/user-words.md §6.2: the settings app alone, as `GetDiag`; clearing too, where `ClearLearning` lets more in.
                let image_ok = port.is_settings_app(&client);
                if !startup::may_get_diag(client.app_container, client.restricted, client.elevated, client.integrity, image_ok) {
                    return;
                }
                let Some(m) = engine::user_words(&msg) else { return };
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            ClientMsg::ImportUserWords { .. } | ClientMsg::InspectReading { .. } => {
                // Without a word to anyone else, like the messages above.
                if !allow_import {
                    return;
                }
                let Some(m) = engine::user_words(&msg) else { return };
                if !send(port, ver, seq, &m) {
                    return;
                }
            }
            &ClientMsg::MenuAction { action } => {
                // WIN-W12 S2: unauthorized clients silently disconnect with zero reply and zero side effect.
                if !startup::may_menu_action(client.app_container, client.restricted, client.integrity) {
                    return;
                }
                let Some(act) = MenuAction::from_u8(action) else {
                    return;
                };
                handle_menu_action(port, &client, ver.is_old(), act);
                if !send(port, ver, seq, &ServerMsg::Config(client_config_for(&client))) {
                    return;
                }
            }
            &ClientMsg::Release { ctx } => engine::release(Owner { conn, ctx }),
            ClientMsg::Reset { .. } => {
                full_width.clear();
                engine::drop_connection(conn);
            }
            ClientMsg::Hello { .. } | ClientMsg::SetApp { .. } => return,
        }
    }
}
