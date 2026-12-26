//! Random walks of the addon's client against a model engine on a real Unix socket (STATE-FUZZ-1): keys, right Shift taps, clicks, the poll timer,
//! focus changes and pauses in any order, with an app that applies the answers as linux/fcitx5/src/bopomola.cpp does. The limits are the client's
//! own (500 ms a key), so the walks run in real time, many at once. Fixed seeds; `ADDON_FUZZ_SEED` and `ADDON_FUZZ_WALKS` run others by hand.
//!
//! - A slow engine (some keys take longer than the 500 ms): one connection serves the whole walk, and in the end the app has exactly what the
//!   engine sent and shows.
//! - A failing engine (closes, cuts a frame, answers another seq, `NotReady`, a limit): no text twice or out of order, and typing works again as
//!   soon as the engine does.
//! - Always: `END` never comes with an answer, every answer passes `out_ok`, and no call takes longer than its limit.

#![cfg(unix)]

use bopomola_fcitx5_client::addon::{self, Client, Ctx};
use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, Out, PollResult, Polled, ServerMsg};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const H: (u32, u32) = (b'h' as u32, 35 + 8);
const ENTER: (u32, u32) = (0xff0d, 28 + 8);
const SHIFT_R: (u32, u32) = (0xffe2, 54 + 8);
/// A key's 500 ms and the 40 ms of a settings question, with room for a busy machine.
const CALL_LIMIT: Duration = Duration::from_millis(1500);

struct Rng(u64);

impl Rng {
    /// splitmix64.
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// The text of one document: what was sent for good and the composition.
#[derive(Default, Clone, PartialEq, Debug)]
struct Doc {
    sent: Vec<u16>,
    shown: Vec<u16>,
}

#[derive(Default)]
struct Engine {
    docs: HashMap<u64, Doc>,
    /// Every key adds the next character, so a character is one key that reached the engine.
    keys: u16,
}

struct Shared {
    engine: Mutex<Engine>,
    connections: AtomicU32,
    /// Messages read and not answered yet.
    busy: AtomicU32,
    late: AtomicU32,
    fails: AtomicBool,
    stop: AtomicBool,
}

fn out(d: &Doc, commit: Vec<u16>, pending: bool) -> Out {
    Out {
        config_gen: ClientConfig::default().config_gen,
        ran: true,
        core_error: false,
        took_over: false,
        handled: true,
        pending,
        pred_pending: false,
        full_width: false,
        commit,
        cursor_utf16: d.shown.len() as u32,
        preedit: d.shown.clone(),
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

fn read_frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut h = [0u8; 4];
    s.read_exact(&mut h).ok()?;
    let mut f = vec![0u8; proto::frame_len(h)?];
    f[..4].copy_from_slice(&h);
    s.read_exact(&mut f[4..]).ok()?;
    Some(f)
}

/// One connection of the model engine. Returns when the client leaves, breaks a rule, or the engine "fails".
fn serve(mut s: UnixStream, sh: &Shared, mut r: Rng) {
    let mut mine: Vec<u64> = Vec::new();
    while let Some(f) = read_frame(&mut s) {
        sh.busy.fetch_add(1, Ordering::SeqCst);
        let (seq, m) = proto::decode_client(&f).expect("the client writes what the engine reads");
        let mut wait = 0;
        let answer = {
            let mut e = sh.engine.lock().unwrap();
            match m {
                ClientMsg::Hello { .. } if sh.fails.load(Ordering::SeqCst) && r.below(4) == 0 => Some(if r.below(2) == 0 { ServerMsg::NotReady } else { ServerMsg::Refuse { reason: proto::REFUSE_LIMIT } }),
                ClientMsg::Hello { .. } => {
                    let config = ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() };
                    Some(ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config })
                }
                ClientMsg::Key { ctx, key, .. } => {
                    mine.push(ctx);
                    if !sh.fails.load(Ordering::SeqCst) && r.below(11) == 0 {
                        sh.late.fetch_add(1, Ordering::SeqCst);
                        wait = 550 + r.below(500);
                    }
                    e.keys += 1;
                    let c = 0x4E00 + e.keys;
                    let d = e.docs.entry(ctx).or_default();
                    // Kind 3 is Enter: it sends the composition; any other key adds a character, and the sixth sends all.
                    if key.kind != 3 {
                        d.shown.push(c);
                    }
                    let commit = if key.kind == 3 || d.shown.len() > 5 { std::mem::take(&mut d.shown) } else { Vec::new() };
                    d.sent.extend(&commit);
                    Some(ServerMsg::Out(out(d, commit, r.below(3) == 0)))
                }
                ClientMsg::Pick { ctx, .. } => {
                    let d = e.docs.entry(ctx).or_default();
                    let commit = std::mem::take(&mut d.shown);
                    d.sent.extend(&commit);
                    Some(ServerMsg::Out(out(d, commit, false)))
                }
                ClientMsg::SetAscii { ctx, .. } => Some(ServerMsg::Out(out(e.docs.entry(ctx).or_default(), vec![], false))),
                ClientMsg::Poll { .. } => {
                    wait = if r.below(5) == 0 { 50 + r.below(60) } else { 0 };
                    let pending = r.below(2) == 0;
                    let what = if pending { PollResult::Running } else { PollResult::Idle };
                    Some(ServerMsg::Polled(Polled { config_gen: ClientConfig::default().config_gen, pending, pred_pending: false, what }))
                }
                ClientMsg::GetConfig => Some(ServerMsg::Config(ClientConfig { shift_toggle: true, shift_side: 0, ..ClientConfig::default() })),
                ClientMsg::Release { ctx } => {
                    // The app's side drops what it showed; what was sent stays.
                    if let Some(d) = e.docs.get_mut(&ctx) {
                        d.shown.clear();
                    }
                    None
                }
                _ => None,
            }
        };
        std::thread::sleep(Duration::from_millis(wait));
        let mut gone = false;
        if let Some(a) = answer {
            let mut f = proto::encode_server(seq, &a).unwrap();
            if sh.fails.load(Ordering::SeqCst) && r.below(12) == 0 {
                gone = true;
                match r.below(3) {
                    0 => f.clear(),
                    1 => f.truncate(9),
                    _ => f = proto::encode_server(seq + 7, &a).unwrap(),
                }
            }
            gone |= s.write_all(&f).is_err() || matches!(a, ServerMsg::NotReady | ServerMsg::Refuse { .. });
        }
        sh.busy.fetch_sub(1, Ordering::SeqCst);
        if gone {
            break;
        }
    }
    // The compositions of a connection go with it.
    let mut e = sh.engine.lock().unwrap();
    for ctx in mine {
        if let Some(d) = e.docs.get_mut(&ctx) {
            d.shown.clear();
        }
    }
}

struct App {
    c: Client,
    x: Ctx,
    doc: Doc,
    passed: u32,
    steps: Vec<String>,
}

impl App {
    /// `BopomolaEngine::apply` of bopomola.cpp, and what the call itself promises.
    fn apply(&mut self, t0: Instant, (flags, o): (u32, Option<Out>)) -> u32 {
        let took = t0.elapsed();
        self.need(took < CALL_LIMIT, &format!("a call took {took:?}"));
        self.need(flags & addon::END == 0 || o.is_none(), "END never comes with an answer");
        if flags & addon::END != 0 {
            let shown = std::mem::take(&mut self.doc.shown);
            self.doc.sent.extend(shown);
        } else if flags & addon::CLEAR != 0 {
            self.doc.shown.clear();
        }
        if let Some(o) = o {
            self.need(proto::out_ok(&o), "the answer is sound");
            self.doc.sent.extend(&o.commit);
            self.doc.shown = o.preedit;
        }
        flags
    }

    fn need(&self, ok: bool, what: &str) {
        assert!(ok, "{what}; the last steps: {}", self.steps[self.steps.len().saturating_sub(16)..].join(", "));
    }

    fn key(&mut self, k: (u32, u32), release: bool) -> u32 {
        let t0 = Instant::now();
        let r = self.c.key(&mut self.x, k.0, k.1, 0, release, 0, b"kate");
        self.apply(t0, r)
    }

    fn tick(&mut self) {
        let t0 = Instant::now();
        let r = self.c.tick(&mut self.x);
        self.apply(t0, r);
    }

    /// Lets the timer run until the engine has nothing left to answer and the last answer is in.
    fn settle(&mut self, sh: &Shared) {
        let until = Instant::now() + Duration::from_secs(4);
        let mut quiet = 0;
        while quiet < 4 {
            self.need(Instant::now() < until, "the engine comes to rest");
            quiet = if sh.busy.load(Ordering::SeqCst) == 0 { quiet + 1 } else { 0 };
            std::thread::sleep(Duration::from_millis(30));
            self.tick();
        }
    }
}

fn walk(seed: u64, fails: bool) -> (u32, u32, usize) {
    let mut r = Rng(seed);
    let d = std::env::temp_dir().join(format!("bpm-walk-{seed}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    let sock = d.join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    l.set_nonblocking(true).unwrap();
    let sh = Arc::new(Shared { engine: Mutex::default(), connections: AtomicU32::new(0), busy: AtomicU32::new(0), late: AtomicU32::new(0), fails: AtomicBool::new(fails), stop: AtomicBool::new(false) });
    let accept = {
        let sh = sh.clone();
        std::thread::spawn(move || {
            let mut serving = Vec::new();
            while !sh.stop.load(Ordering::SeqCst) {
                match l.accept() {
                    Ok((s, _)) => {
                        s.set_nonblocking(false).unwrap();
                        let n = sh.connections.fetch_add(1, Ordering::SeqCst);
                        let (sh, r) = (sh.clone(), Rng(seed ^ (u64::from(n) + 1) << 32));
                        serving.push(std::thread::spawn(move || serve(s, &sh, r)));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
            serving.into_iter().for_each(|t| t.join().unwrap());
        })
    };
    let mut c = Client::new_with_xdg(Some(sock), PathBuf::from("/nonexistent/bopomola-engine"), false, d.clone());
    let x = c.new_ctx();
    let mut a = App { c, x, doc: Doc::default(), passed: 0, steps: vec![format!("seed {seed} fails {fails}")] };
    for _ in 0..60 {
        match r.below(100) {
            0..=49 => {
                a.steps.push("key".into());
                // In English with nothing composed a key is the app's.
                let own = a.x.ascii() && !a.x.composing();
                let flags = a.key(H, false);
                if flags & addon::EAT == 0 && !own {
                    a.passed += 1;
                }
                // Owed: now and then the answer comes while the main loop is held up, and the next key finds it before the timer does.
                if flags & (addon::POLL | addon::APPLY) == addon::POLL && r.below(2) == 0 {
                    a.steps.push("held up, key".into());
                    std::thread::sleep(Duration::from_millis(600));
                    a.key(H, false);
                }
            }
            50..=55 => {
                a.steps.push("enter".into());
                a.key(ENTER, false);
            }
            56..=66 => {
                a.steps.push("shift".into());
                a.key(SHIFT_R, false);
                a.key(SHIFT_R, true);
            }
            // There is something to click only while a composition is shown.
            67..=71 if a.x.composing() => {
                a.steps.push("click".into());
                let t0 = Instant::now();
                let p = a.c.pick(&mut a.x, 0, 0, b"kate");
                a.apply(t0, p);
            }
            72..=89 => {
                a.steps.push("timer".into());
                std::thread::sleep(Duration::from_millis(30));
                a.tick();
            }
            90..=91 => {
                // `BopomolaEngine::drop`: the composition goes, on both sides.
                a.steps.push("focus out".into());
                a.c.release(&mut a.x);
                a.doc.shown.clear();
            }
            _ => {
                a.steps.push("settle".into());
                a.settle(&sh);
                if !fails {
                    same(&a, &sh);
                }
            }
        }
    }
    a.settle(&sh);
    if fails {
        // The engine works again: the next key connects, and the one after a refusal does.
        sh.fails.store(false, Ordering::SeqCst);
        if a.x.ascii() {
            a.key(SHIFT_R, false);
            a.key(SHIFT_R, true);
        }
        let first = a.key(H, false);
        let flags = if first & addon::EAT == 0 { a.key(H, false) } else { first };
        a.need(flags & addon::EAT != 0 && a.c.connected(), "typing works again");
        a.settle(&sh);
        let all: Vec<u16> = a.doc.sent.iter().chain(&a.doc.shown).copied().collect();
        a.need(all.windows(2).all(|w| w[0] < w[1]), "no text twice, none out of order");
    } else {
        same(&a, &sh);
        a.need(a.passed == 0, "a slow engine still gets every key that is not eaten");
        a.need(sh.connections.load(Ordering::SeqCst) == 1, "one connection for all of it");
    }
    let seen = (sh.late.load(Ordering::SeqCst), sh.connections.load(Ordering::SeqCst), a.doc.sent.len());
    drop(a);
    sh.stop.store(true, Ordering::SeqCst);
    accept.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
    seen
}

/// Nothing is on its way: the app has what the engine sent and shows. A focus change while a key was owed leaves that key's answer behind, so what
/// that answer sent is the engine's alone; everything else is in both, in the same order.
fn same(a: &App, sh: &Shared) {
    let e = sh.engine.lock().unwrap();
    let engine = e.docs.get(&a.x.id).cloned().unwrap_or_default();
    if a.steps.iter().any(|s| s == "focus out") {
        let mut it = engine.sent.iter();
        a.need(a.doc.sent.iter().all(|c| it.any(|e| e == c)), "the app has nothing the engine did not send, in its order");
        a.need(a.doc.shown == engine.shown, "the composition is the engine's");
    } else {
        a.need(a.doc == engine, &format!("the app has what the engine sent and shows: {:x?} / {engine:x?}", a.doc));
    }
}

#[test]
fn any_order_of_events_keeps_the_text_with_a_slow_or_failing_engine() {
    let env = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let first = env("ADDON_FUZZ_SEED", 1);
    let walks: Vec<_> = (first..first + env("ADDON_FUZZ_WALKS", 48)).map(|seed| (seed, std::thread::spawn(move || walk(seed, seed % 3 == 0)))).collect();
    let (mut late, mut connections, mut sent, mut failed) = (0, 0, 0, Vec::new());
    for (seed, t) in walks {
        match t.join() {
            Ok((l, c, s)) => (late, connections, sent) = (late + l, connections + c, sent + s),
            Err(e) => failed.push(format!("seed {seed}: {}", e.downcast_ref::<String>().cloned().unwrap_or_default())),
        }
    }
    println!("late keys {late}, connections {connections}, characters sent {sent}");
    assert!(failed.is_empty(), "{} walks failed:\n{}", failed.len(), failed.join("\n"));
    if first == 1 {
        assert!(late > 20 && connections > 60 && sent > 500, "the walks saw late answers, new connections and text: {late} {connections} {sent}");
    }
}
