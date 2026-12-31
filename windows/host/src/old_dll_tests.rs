//! A released DLL in front of the host, down to the text in the app: what `client.rs` and `tip.rs` of 1.2.1, 1.2.2, 1.3.0, 1.3.1 and 1.3.2 make of each answer,
//! and of none (WIN-PROTO-COMPAT §4.3, §6.1). The functions named below are the same in those five (1.2.0 has the source of 1.2.1); the key rules, the
//! decoders and the degraded mode are the frozen ones of each version. What 1.3.2 adds to them is for a candidate window without a composition, its symbol
//! menu, which a DLL in front of a host of another build never has (`the_dll_of_1_3_2_drops_a_menu_it_was_sent`). Runs on every platform.
use crate::compat_matrix::{Dll, Press, Release, State, RELEASES};
use crate::compat_tests::{old_owned, ver_of};
use crate::conn_tests::{plain, session, App, Got, Plan, Text, OLD};
use crate::core_watch as core_ffi;
use crate::engine::{self, probe};
use crate::frozen::dll_1_3_1;
use crate::testkit::{check, fail, parse_keys, w, Need};
use shanjie_win_proto::compat::WireVer;
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::{self as proto, ClientMsg};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const VK_TAB: u32 = 0x09;
const VK_ENTER: u32 = 0x0D;
const VK_DOWN: u32 = 0x28;

fn press(vk: u32) -> Press {
    Press { vk, shift: false, ctrl: false, caps: false }
}

/// `keys::passthrough_ascii`: the character the app types when it gets the key.
fn letter(p: Press) -> Option<u16> {
    let m = dll_1_3_1::Mods { shift: p.shift, ctrl: p.ctrl, caps: p.caps, ..dll_1_3_1::Mods::default() };
    dll_1_3_1::passthrough_ascii(p.vk, m).map(|c| c as u16)
}

/// An app with a released DLL in it, opened before the host was replaced.
struct OldApp {
    release: &'static Release,
    plan: Plan,
    link: Option<(App, Box<dyn Dll>)>,
    /// The document up to the composition, and the composition, which is where the caret is.
    text: Vec<u16>,
    comp: Option<Vec<u16>>,
    state: State,
    full_width: bool,
    /// `PendingKey`: the answer of the last key is still to come.
    pending: bool,
    /// `client.rs`: `PERMANENT`, `COOLDOWN_UNTIL`, `TIMEOUTS`, `BREAKER_UNTIL`.
    permanent: bool,
    cooldown: bool,
    timeouts: u32,
    breaker: bool,
    dials: u32,
}

impl OldApp {
    fn new(release: &'static Release, plan: Plan) -> OldApp {
        OldApp {
            release,
            plan,
            link: None,
            text: vec![],
            comp: None,
            state: State::default(),
            full_width: false,
            pending: false,
            permanent: false,
            cooldown: false,
            timeouts: 0,
            breaker: false,
            dials: 0,
        }
    }

    /// `client::blocked`.
    fn blocked(&self) -> bool {
        self.permanent || self.cooldown || self.breaker
    }

    /// `client::refused`.
    fn refused(&mut self, m: &Got) {
        self.timeouts = 0;
        match m {
            Got::Refuse(proto::REFUSE_PROTO) => self.permanent = true,
            Got::Refuse(proto::REFUSE_CLIENT) => self.cooldown = true,
            _ => {}
        }
    }

    /// `client::failed`, for a pipe that was closed (`ERROR_BROKEN_PIPE`): only a timeout counts towards the breaker.
    fn failed(&mut self) {
        self.timeouts = 0;
        self.link = None;
    }

    /// `client::ready` with `connect` and `handshake`.
    fn ready(&mut self) -> bool {
        if self.blocked() {
            return false;
        }
        if self.link.is_some() {
            return true;
        }
        self.dials += 1;
        let ver = OLD.into_iter().find(|v| v.proto() == self.release.proto).need("an old version");
        let mut a = App::dial(ver, self.plan.clone());
        let Some(f) = a.call_frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: w("notepad.exe") }) else {
            self.failed();
            return false;
        };
        // A `Refuse` is read whatever its version.
        if let Some((_, proto::ServerMsg::Refuse { reason })) = proto::decode_server(&f) {
            self.refused(&Got::Refuse(reason));
            return false;
        }
        match a.read(&f) {
            Got::Welcome(hash) => check(hash != 7, "the DLL sees a host of another build and runs degraded"),
            m => {
                self.refused(&m);
                return false;
            }
        }
        let config = a.call_frame(&ClientMsg::GetConfig).need("a Config");
        self.link = Some((a, (self.release.open)(&config, true)));
        true
    }

    /// `end_stale`: the composition ends and its text stays.
    fn end_stale(&mut self) {
        if let Some(c) = self.comp.take() {
            self.text.extend_from_slice(&c);
        }
        self.state = State::default();
    }

    /// The app gets the key.
    fn types(&mut self, p: Press) {
        let c = letter(p);
        check(c.is_none() || self.comp.is_none(), "no letter goes into an open composition");
        self.text.extend(c);
    }

    /// The whole document.
    fn document(&self) -> Vec<u16> {
        [&self.text[..], self.comp.as_deref().unwrap_or(&[])].concat()
    }

    /// `doc::apply`.
    fn apply(&mut self, t: &Text) {
        if !t.commit.is_empty() {
            self.comp = None;
            self.text.extend_from_slice(&t.commit);
        }
        self.comp = (!t.preedit.is_empty()).then(|| t.preedit.clone());
    }

    /// One key: `OnTestKeyDown`, `client::key`, and the edit session of `OnKeyDown`.
    fn key(&mut self, p: Press) {
        if self.pending {
            // `process_next_key_during_pending` with a pipe that broke meanwhile: `ReapResult::Failed`.
            self.pending = false;
            self.end_stale();
            self.failed();
            return;
        }
        if !self.ready() {
            return self.types(p);
        }
        let (a, dll) = self.link.as_mut().need("a connection");
        let Some(key) = dll.key(self.state, self.full_width, p) else { return self.types(p) };
        let before = self.state;
        let Some(f) = a.call_frame(&ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: vec![] }) else {
            // `key_attempt_conn`: the read failed. `Reply::Pass`.
            self.failed();
            return match self.comp {
                Some(_) => self.end_stale(),
                None => self.types(p),
            };
        };
        let t = match a.read(&f) {
            Got::Out(t) => t,
            m => {
                self.refused(&m);
                self.link = None;
                return match self.comp {
                    Some(_) => self.end_stale(),
                    None => self.types(p),
                };
            }
        };
        let (state, typed) = (dll.state(&f), dll.outcome(before, &f, p).code().eq_ignore_ascii_case(&'a'));
        // `apply_key_out_port`.
        if t.took_over {
            self.end_stale();
        }
        if t.core_error {
            return;
        }
        self.apply(&t);
        if typed {
            self.types(p);
        }
        self.state = state;
        self.full_width = t.full_width.unwrap_or(false);
    }

    fn keys(&mut self, vks: &[u32]) {
        for vk in vks {
            self.key(press(*vk));
        }
    }

    fn pick(&mut self, index: u32) {
        let (a, dll) = self.link.as_mut().need("a connection");
        match a.call_frame(&ClientMsg::Pick { ctx: 1, index, allow_learning: true }) {
            None => {
                self.failed();
                self.end_stale();
            }
            Some(f) => {
                let Got::Out(t) = a.read(&f) else { fail("an Out") };
                let state = dll.state(&f);
                self.apply(&t);
                self.state = state;
            }
        }
    }

    /// `poll_conn` until it brings a snapshot or the end; `false`: `Asked::Failed`, and the composition ends where it is.
    fn poll(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            check(Instant::now() < until, "the poll comes to something");
            let (a, _) = self.link.as_mut().need("a connection");
            match a.call(&ClientMsg::Poll { ctx: 1, snap: 0 }) {
                Some(Got::Snapshot(_, t)) => {
                    check(t.commit.is_empty() && !t.preedit.is_empty(), "a snapshot is this composition, changed");
                    self.comp = Some(t.preedit);
                    return true;
                }
                Some(_) => std::thread::sleep(Duration::from_millis(5)),
                None => {
                    // The breaker is for keys.
                    self.link = None;
                    self.end_stale();
                    return false;
                }
            }
        }
    }

    fn may_connect(&self) -> bool {
        !self.blocked() && self.timeouts == 0
    }
}

const YOU: [u32; 3] = [0x53, 0x55, 0x33];
const GOOD: [u32; 3] = [0x43, 0x4C, 0x33];

/// Any keys, on every released DLL: the document is what the core sent, plus the letters the app was given; the composition is the core's. Nothing is added,
/// nothing sent is lost, nothing shown goes away. The expected text comes from a core of its own that gets the same keys and no wire.
#[test]
fn any_keys_leave_the_text_the_core_sent() {
    const VKS: [u32; 60] = [
        0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x30, 0x31,
        0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE, 0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x27, 0x26, 0x28, 0x24,
        0x23, 0x09, 0x22,
    ];
    let mut seen = [0u32; 4];
    for (key_scheme, candidate_vertical, simple) in [(0, false, false), (1, false, true), (1, true, false)] {
        let s = Settings { key_scheme, candidate_vertical, symbol_menu: true, profile_mode: 1, ctrl_punct: true, english: simple, ..plain() };
        let _s = session(&s);
        for r in &RELEASES {
            let core = old_owned(&s, ver_of(r.proto));
            let mut app = OldApp::new(r, Plan::default());
            let mut text: Vec<u16> = Vec::new();
            let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ u64::from(r.proto);
            let mut keys = Vec::new();
            for n in 0..1500 {
                rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let pick = (rng >> 33) as usize;
                let mut p = press(VKS[pick % VKS.len()]);
                match (rng >> 24) & 31 {
                    0..=3 => p.shift = true,
                    4 => p.ctrl = true,
                    _ => {}
                }
                // Real syllables now and then, so that there is something to choose from.
                let run: Vec<Press> = if n % 6 == 0 { YOU.into_iter().chain(GOOD).map(press).collect() } else { vec![p] };
                for p in run {
                    keys.push(p.vk | u32::from(p.shift) << 16 | u32::from(p.ctrl) << 17);
                    let what = |m: &str| format!("{}, scheme {key_scheme}, vertical {candidate_vertical}, after {:x?}: {m}", r.tag, &keys[keys.len().saturating_sub(12)..]);
                    let before = app.state;
                    check(app.ready(), &what("the connection lives"));
                    match app.link.as_ref().need("a connection").1.key(before, app.full_width, p) {
                        None => text.extend(letter(p)),
                        Some(k) => {
                            if r.proto < 18 {
                                let mut o = std::ptr::null_mut();
                                // SAFETY: the live engine of `core`; the output is freed at once.
                                unsafe {
                                    check(core_ffi::shanjie_engine_set_full_width(core.0, 0, &mut o) == 0, "half-width");
                                    core_ffi::shanjie_output_free(o);
                                }
                            }
                            let o = core.key(k);
                            text.extend_from_slice(&o.commit);
                            if !o.handled && (before.composing || before.open) && o.preedit.is_empty() && o.selected < 0 {
                                text.extend(letter(p));
                                seen[2] += 1;
                            }
                            seen[0] += u32::from(!o.commit.is_empty());
                            seen[1] += u32::from(!o.preedit.is_empty());
                            seen[3] += u32::from(o.selected >= 0);
                            app.key(p);
                            check(app.comp.as_deref().unwrap_or(&[]) == o.preedit, &what("the composition is the core's"));
                            check(app.text == text, &what("the text is what was sent"));
                            continue;
                        }
                    }
                    app.key(p);
                    check(app.text == text, &what("the text with the app's own key"));
                }
            }
            check(app.dials == 1, "one connection for all of it");
        }
    }
    check(seen.iter().all(|n| *n > 30), &format!("the keys come by sent text, compositions, letters given back and windows: {seen:?}"));
}

/// An owner in between: the composition the old DLL left open ends with its text in place, and the key starts a new one.
#[test]
fn another_app_in_between_costs_no_text() {
    let _s = session(&plain());
    for r in &RELEASES {
        let mut app = OldApp::new(r, Plan::default());
        app.keys(&YOU);
        check(app.comp == Some(w("你")), "a composition");
        let mut new = App::new(WireVer::V21);
        check(new.keys("s u 3").preedit == w("你"), "a new app types");
        app.keys(&GOOD);
        check((app.text.clone(), app.comp.clone()) == (w("你"), Some(w("好"))), "both syllables are there");
        app.keys(&[VK_ENTER]);
        check(app.document() == w("你好"), "and sent");
    }
}

/// The last check of an answer fails and the connection ends: what the text becomes in each case of §4.3, and the next key connects again and types.
#[test]
fn an_answer_that_is_not_sent_costs_one_key_and_the_next_one_types() {
    let _s = session(&Settings { prediction: true, ..plain() });
    let spoil = || probe::SPOIL_ANSWER.store(true, Ordering::SeqCst);
    for r in &RELEASES {
        let recovers = |mut app: OldApp, text: &str| {
            check(!probe::SPOIL_ANSWER.load(Ordering::SeqCst), "the defect was met");
            check((app.text.clone(), app.comp.clone()) == (w(text), None), &format!("{}: {text}, not {}", r.tag, String::from_utf16_lossy(&app.document())));
            check(app.link.is_none() && app.may_connect(), "neither PERMANENT nor the breaker");
            app.keys(&[&YOU[..], &GOOD[..], &[VK_ENTER]].concat());
            check(app.dials == 2 && app.document() == w(&format!("{text}你好")), "the next key connects again and types");
        };
        // While composing: the composition ends with its text, and the key is eaten.
        let mut app = OldApp::new(r, Plan::default());
        app.keys(&YOU);
        spoil();
        app.keys(&GOOD[..1]);
        recovers(app, "你");
        // Without a composition: the app gets the key.
        let mut app = OldApp::new(r, Plan::default());
        check(app.ready(), "connected");
        spoil();
        app.keys(&YOU[..1]);
        recovers(app, "s");
        // While the DLL still waits for the answer: that key is eaten already, and the next one is as well.
        let mut app = OldApp::new(r, Plan::default());
        app.keys(&YOU);
        spoil();
        let (a, _) = app.link.as_mut().need("a connection");
        check(a.call(&ClientMsg::Key { ctx: 1, key: parse_keys("c")[0], allow_learning: false, left_context: vec![] }).is_none(), "ended");
        app.pending = true;
        app.keys(&GOOD[1..2]);
        recovers(app, "你");
        // A click in the window, and a poll.
        let mut app = OldApp::new(r, Plan::default());
        app.keys(&[&YOU[..], &[VK_DOWN]].concat());
        check(app.state.open, "the window is open");
        spoil();
        app.pick(1);
        recovers(app, "你");
        let mut app = OldApp::new(r, Plan::default());
        app.keys(&YOU);
        spoil();
        check(!app.poll(), "the poll fails");
        recovers(app, "你");
    }
}

/// The same doors when nothing is wrong: a click picks, a poll leaves the composition, Tab opens the prediction row.
#[test]
fn picks_and_polls_reach_an_old_dll() {
    let _s = session(&Settings { prediction: true, ..plain() });
    for r in &RELEASES {
        let mut app = OldApp::new(r, Plan::default());
        app.keys(&YOU);
        check(app.poll() && app.comp == Some(w("你")), "a snapshot with the same composition");
        app.keys(&[VK_DOWN]);
        app.pick(1);
        let picked = app.comp.clone().need("a composition");
        check(picked.len() == 1 && picked != w("你"), "the second candidate");
        app.keys(&[VK_ENTER]);
        check(app.document() == picked, "sent as picked");
        app.keys(&YOU);
        check(app.poll(), "the row is there");
        app.keys(&[VK_TAB]);
        check(app.state.open && app.comp == Some(w("你")), "Tab opens the prediction row");
    }
}

/// A core error is an answer like any other: the document stays as it is and the next key types on the same connection.
#[test]
fn a_core_error_leaves_the_document_alone() {
    let _s = session(&plain());
    for r in &RELEASES {
        let mut app = OldApp::new(r, Plan::default());
        app.text = w("前");
        check(app.ready(), "connected");
        probe::FAIL_OWNER_SETTINGS.store(true, Ordering::SeqCst);
        app.keys(&YOU[..1]);
        check(app.document() == w("前") && app.link.is_some(), "nothing typed, nothing lost");
        app.keys(&YOU);
        app.keys(&[VK_ENTER]);
        check(app.document() == w("前你") && app.dials == 1, "the next key types");
    }
}

/// 1.4.0 has the key habits of the user in its `Config` and takes its keys by them, so the core does the same for it. In front of a newer host the frozen
/// decoder reads them as they are set, and no key it takes is lost, nor one it passes on kept.
#[test]
fn the_dll_of_1_4_0_keeps_the_key_habits_of_the_user() {
    use crate::frozen::v20;
    let habits = Settings { key_scheme: 1, ctrl_punct_mode: Some(2), shift_punct: 1, selection_keys: 1, ..plain() };
    let _s = session(&habits);
    let mut a = App::new(WireVer::V20);
    let config = |f: Vec<u8>| match v20::decode_server(&f) {
        Some((_, v20::ServerMsg::Config(c))) => (c.key_scheme, c.ctrl_punct_mode, c.shift_punct),
        _ => fail("a Config 1.4.0 reads"),
    };
    check(config(a.call_frame(&ClientMsg::GetConfig).need("a Config")) == (1, 2, 1), "the habits are in its Config");
    let out = |a: &mut App, keys: &str| {
        let frames = parse_keys(keys).into_iter().map(|key| a.call_frame(&ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: vec![] }).need("an answer"));
        match v20::decode_server(&frames.last().need("a key")) {
            Some((_, v20::ServerMsg::Out(o))) => {
                check(v20::out_ok(&o), "1.4.0 takes the answer");
                o
            }
            _ => fail("an Out 1.4.0 reads"),
        }
    };
    let o = out(&mut a, "C+,");
    check(!o.handled && o.preedit.is_empty(), "the Ctrl marks are off: the app gets the key, as the DLL lets it");
    check(out(&mut a, "S+,").preedit == w("，"), "the Shift marks are on");
    out(&mut a, "esc esc");
    let open = out(&mut a, "u 4 down");
    check(open.candidate_keys == 1 && open.candidate_selected == 0, "the window is labelled with the letters");
    let picked = out(&mut a, "s");
    check(picked.candidate_selected < 0 && picked.preedit == open.candidates[1], "and the second one picks the second cell");
    out(&mut a, "esc esc");
    // Nothing is marked for it: with a host of another build it would not say that Enter adds a word.
    out(&mut a, "s u 3 c l 3");
    check(!out(&mut a, "S+left").user_word_marking, "no mark");
    out(&mut a, "esc esc");
}

/// What this replaces, and what taking the list out brings back (§6.4): a refused version is refused for good, and the app gets letters.
#[test]
fn a_refused_version_types_letters_for_good() {
    let _s = session(&plain());
    for r in &RELEASES {
        let mut app = OldApp::new(r, Plan { old: &[], ..Plan::default() });
        app.keys(&[&YOU[..], &GOOD[..]].concat());
        check(app.document() == w("su3cl3") && app.permanent && app.dials == 1, "letters, and no second try");
    }
    // A refused client tries again after the cooldown; a busy place, or a host that is not ready, with the next key.
    let mut app = OldApp::new(&RELEASES[0], Plan { token: None, ..Plan::default() });
    app.keys(&YOU[..1]);
    check(app.cooldown && !app.permanent, "Refuse 3");
    probe::set_ready(false);
    let mut app = OldApp::new(&RELEASES[0], Plan::default());
    app.keys(&YOU[..1]);
    check(app.may_connect(), "NotReady");
    probe::set_ready(true);
    app.keys(&YOU);
    check(app.document() == w("s你"), "the next key connects");
    engine::release(engine::probe::owner().need("an owner"));
}
