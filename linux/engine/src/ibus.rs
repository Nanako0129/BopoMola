//! The IBus entry (LINUX-C1 §2.2 items 3-4; docs/spec/linux.md §2): `bopomola-engine --ibus` is started by ibus-daemon from the
//! component's `<exec>`, connects to the IBus bus (`IBUS_ADDRESS`, else `ibus address`), owns `org.freedesktop.IBus.Bopomola` and
//! serves `org.freedesktop.IBus.Factory`; each `CreateEngine` adds one `org.freedesktop.IBus.Engine` object. Keys go to the shared
//! `engine.rs` (the Windows host's state machine) and its `Out` becomes preedit, lookup table and commit signals; the entry computes
//! nothing itself. Learning stays off in this slice (LINUX-C1 §2.2 item 8): every key carries `LearnAuth { write: false, read: false }`
//! and no learning folder is opened. R2: no typed text, candidate or key reaches stderr, a log or an error.

use crate::engine::{self, Answer, LearnAuth};
use crate::profile::{AppIdentity, ClientPolicy};
use crate::rerank::Owner;
use bopomola_engine::{config, ibus_types as t, keys};
use shanjie_win_proto::{Key, Out};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::{interface, ObjectServer};

pub const BUS_NAME: &str = "org.freedesktop.IBus.Bopomola";
const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";
const ENGINE_NAME: &str = "bopomola";
/// All IBus input contexts share one connection id; each engine object is one context (`Owner.ctx`).
const CONN: u64 = 1;
static NEXT_ENGINE: AtomicU64 = AtomicU64::new(1);

/// The folder holding `data/` (lexicon, packs, lm): `BOPOMOLA_DATA` for development, else the installed `/usr/share/bopomola`.
fn data_root() -> PathBuf {
    std::env::var_os("BOPOMOLA_DATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/usr/share/bopomola"))
}

fn ibus_address() -> Option<String> {
    if let Some(a) = std::env::var_os("IBUS_ADDRESS").and_then(|a| a.into_string().ok()).filter(|a| !a.is_empty()) {
        return Some(a);
    }
    let out = std::process::Command::new("ibus").arg("address").output().ok()?;
    let a = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !a.is_empty() && a != "(null)").then_some(a)
}

fn policy() -> ClientPolicy {
    // No app identity on IBus in this slice (docs/spec/linux.md §5); no left context is read.
    ClientPolicy { allow_left_context: false, is_app_container: false, identity: AppIdentity { is_builtin_chat: false, app_id_hash: None } }
}

const NO_LEARNING: LearnAuth = LearnAuth { write: false, read: false };

pub fn run() {
    let Some(addr) = ibus_address() else {
        eprintln!("bopomola-engine: no IBus address (IBUS_ADDRESS unset and `ibus address` failed)");
        std::process::exit(3);
    };
    // Models load off the bus thread: until `engine::ready()`, keys pass through to the app (the host's NotReady).
    std::thread::spawn(|| {
        // Read once (LINUX-C1 §2.2 item 5): Mac rules with the McBopomofo punctuation layout unless the file says otherwise;
        // `engine::load_with_settings` adds the Linux punctuation table (the Windows one).
        let s = config::load();
        let dir = data_root();
        let Some(e) = engine::load_with_settings(&dir, &s) else {
            eprintln!("bopomola-engine: model load failed");
            std::process::exit(5);
        };
        let Some(e) = engine::warmed_with_settings(&dir, &s, e) else {
            eprintln!("bopomola-engine: warm-up failed");
            std::process::exit(5);
        };
        engine::install_with_learning(e, &s, None);
    });
    let conn = zbus::blocking::connection::Builder::address(addr.as_str())
        .and_then(|b| b.serve_at(FACTORY_PATH, Factory))
        .and_then(|b| b.name(BUS_NAME))
        .and_then(|b| b.build());
    let conn = match conn {
        Ok(c) => c,
        Err(_) => {
            eprintln!("bopomola-engine: cannot join the IBus bus");
            std::process::exit(4);
        }
    };
    // The stream ends when the bus connection closes (ibus-daemon exited or restarted): the engine goes with it, and a restarted
    // daemon starts a new one from the component's <exec>.
    for _ in zbus::blocking::MessageIterator::from(&conn) {}
    std::process::exit(0);
}

struct Factory;

#[interface(name = "org.freedesktop.IBus.Factory")]
impl Factory {
    async fn create_engine(&self, name: &str, #[zbus(object_server)] server: &ObjectServer) -> zbus::fdo::Result<OwnedObjectPath> {
        if name != ENGINE_NAME {
            return Err(zbus::fdo::Error::InvalidArgs("unknown engine".into()));
        }
        let id = NEXT_ENGINE.fetch_add(1, Ordering::Relaxed);
        let path = OwnedObjectPath::try_from(format!("/org/freedesktop/IBus/Engine/{id}")).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        server.at(&path, Engine { owner: Owner { conn: CONN, ctx: id }, window_open: false, window_vertical: true, content_type: (0, 0) }).await?;
        server.at(&path, Service { owner: Owner { conn: CONN, ctx: id } }).await?;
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
    /// `ContentType` (purpose, hints): stored only; the privacy gate is LINUX-C2.
    content_type: (u32, u32),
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

    async fn answer(&mut self, em: &SignalEmitter<'_>, a: Answer) -> bool {
        match a {
            Answer::Out(o) => {
                self.apply(em, &o).await;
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
        let Some(k) = keys::map_key(keyval, keycode, state, self.window_open) else {
            return false;
        };
        let a = engine::key_with_context_and_auth(self.owner, k, policy(), &[], NO_LEARNING);
        self.answer(&em, a).await
    }

    async fn candidate_clicked(&mut self, index: u32, _button: u32, _state: u32, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        let a = engine::pick_with_auth(self.owner, index, NO_LEARNING);
        let _ = self.answer(&em, a).await;
    }

    async fn focus_in(&mut self) {}
    async fn focus_out(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        // IBus commits the shown preedit itself (PREEDIT_COMMIT); the engine only clears its state.
        engine::release(self.owner);
        self.window_open = false;
        let _ = Engine::hide_lookup_table(&em).await;
    }
    async fn focus_in_id(&mut self, _object_path: &str, _client: &str) {}
    async fn focus_out_id(&mut self, _object_path: &str, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        self.focus_out(em).await;
    }
    async fn reset(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        engine::release(self.owner);
        self.window_open = false;
        let _ = Engine::hide_lookup_table(&em).await;
        // Clear any shown preedit immediately (PREEDIT_COMMIT only covers focus_out, not Reset).
        let _ = Engine::update_preedit_text(&em, t::text("", false), 0, false, t::PREEDIT_COMMIT).await;
    }
    async fn enable(&mut self) {}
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
        if self.window_open {
            let kind = if self.window_vertical { keys::KIND_UP } else { keys::KIND_LEFT };
            let a = engine::key_with_context_and_auth(self.owner, Key { kind, ch: 0, modifiers: 0 }, policy(), &[], NO_LEARNING);
            let _ = self.answer(&em, a).await;
        }
    }
    async fn cursor_down(&mut self, #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        if self.window_open {
            let kind = if self.window_vertical { keys::KIND_DOWN } else { keys::KIND_RIGHT };
            let a = engine::key_with_context_and_auth(self.owner, Key { kind, ch: 0, modifiers: 0 }, policy(), &[], NO_LEARNING);
            let _ = self.answer(&em, a).await;
        }
    }
    async fn property_activate(&mut self, _name: &str, _state: u32) {}
    async fn property_show(&mut self, _name: &str) {}
    async fn property_hide(&mut self, _name: &str) {}

    #[zbus(property)]
    fn content_type(&self) -> (u32, u32) {
        self.content_type
    }
    #[zbus(property)]
    fn set_content_type(&mut self, v: (u32, u32)) {
        self.content_type = v;
    }
    /// False: ibus-daemon then uses FocusIn/FocusOut.
    #[zbus(property)]
    fn focus_id(&self) -> bool {
        false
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
}
