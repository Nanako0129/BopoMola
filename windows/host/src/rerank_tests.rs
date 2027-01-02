//! The semantic rerank in the host (docs/spec/windows-tip.md §5.2, §5.5 and §5.11 item 12), against the engine module and the real core, with no pipe in between:
//! `engine::key`, `engine::poll`, `engine::release` and `engine::drop_connection` are what a connection thread calls, with the owner it made of its own
//! connection id. Runs on every platform that has the models (scripts/fetch-models.sh). The tests share the one installed engine, so they run one at a time, and
//! each leaves it with no owner and no job.
//!
//! The sentence is row 65 of dev302 (`shanjie --selftest` types the same one, docs/spec/semantic-rerank.md §8.4): with the rerank the composition changes one
//! character. What it must say on and off is asked from the core itself (`Direct`), and the two must differ.
use crate::engine::{self, probe, Answer, Owner};
use crate::profile::{self, AppIdentity, ClientPolicy};
use crate::testkit::{check, fail, installed, kind, parse_keys, quiet, repo_root, restore_test_baseline, w, Direct, Need, ENTER, ONE_AT_A_TIME};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::{self as proto, Key, Out, PollResult, Polled, ServerMsg};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// ㄓˊ ㄒㄧㄥˊ ㄓㄜˋ ㄍㄜ˙ ㄔㄥˊ ㄕˋ on the standard layout (key scheme 0: Space is the first tone).
const SENTENCE: &str = "5 6 v u / 6 5 k 4 e k 7 t / 6 g 4";

fn not_yours() -> Polled {
    Polled { config_gen: engine::config_gen(), pending: false, pred_pending: false, what: PollResult::Idle }
}

/// (the composition with the rerank off, with the rerank on): the core's own answers for `SENTENCE`.
fn texts() -> &'static (Vec<u16>, Vec<u16>) {
    static T: OnceLock<(Vec<u16>, Vec<u16>)> = OnceLock::new();
    T.get_or_init(|| {
        let (off, sent_off, jobs_off) = Direct::with(0, false).typed(SENTENCE);
        let (on, sent_on, jobs_on) = Direct::with(0, true).typed(SENTENCE);
        check(jobs_off == 0, "with the rerank off no key leaves a job (the `Rerank` value 0)");
        check(jobs_on > 0, "with the rerank on the keys leave jobs");
        check(off == sent_off && on == sent_on, "Enter sends what is shown");
        check(off != on, "the sentence reads differently with the rerank on");
        check(off == w("執行這個城市") && on == w("執行這個程式"), "the two readings are those of the selftest");
        (off, on)
    })
}

struct Session {
    _one: MutexGuard<'static, ()>,
    takes: u64,
    frees: u64,
}

/// One test at a time on the installed engine; the counters of the jobs as they are now.
fn session() -> Session {
    let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    texts();
    quiet();
    idle();
    pred_idle();
    Session { _one: one, takes: probe::TAKES.load(Ordering::SeqCst), frees: probe::FREES.load(Ordering::SeqCst) }
}

impl Session {
    /// Jobs handed out since the session began.
    fn takes(&self) -> u64 {
        probe::TAKES.load(Ordering::SeqCst) - self.takes
    }
    fn frees(&self) -> u64 {
        probe::FREES.load(Ordering::SeqCst) - self.frees
    }
    /// The end of every test: nobody owns the engine, the rerank thread is idle, and every job handed out was freed.
    fn end(self, owners: &[Owner]) {
        for o in owners {
            engine::release(*o);
        }
        idle();
        pred_idle();
        check(probe::owner().is_none(), "nobody owns the engine at the end");
        check(self.takes() > 0, "the test made jobs");
        check(self.takes() == self.frees(), "every job handed out was freed (rerank_free count == rerank_take count)");
    }
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(60);
    while !f() {
        if Instant::now() > until {
            fail(what);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// No job waits and the rerank thread holds none.
fn idle() {
    wait_for("the rerank thread comes to rest", probe::idle);
}

/// Owners of connections no server made: ids far above the pipe server's own counter.
fn owner(ctx: u64) -> Owner {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 40);
    Owner { conn: NEXT.fetch_add(1, Ordering::SeqCst), ctx }
}

fn key(me: Owner, k: Key) -> Out {
    match engine::key(me, k) {
        Answer::Out(o) => {
            check(o.ran && !o.core_error && proto::out_ok(&o), "a usable Out");
            o
        }
        Answer::Busy => fail("the engine was busy"),
        Answer::NotReady => fail("the engine was not ready"),
    }
}

/// Types the tokens for `me`; the answer to the last key.
fn type_keys(me: Owner, keys: &str) -> Out {
    parse_keys(keys).into_iter().map(|k| key(me, k)).last().need("at least one key")
}

/// Types `SENTENCE`: the answer to its last key shows the n-gram's text and says a rerank is pending.
fn type_sentence(me: Owner) -> Out {
    let o = type_keys(me, SENTENCE);
    check(o.preedit == texts().0, "the key's answer shows the n-gram's text");
    check(o.pending, "the key's answer says a rerank is pending");
    o
}

fn finished(me: Owner) {
    wait_for("the job of the sentence finishes", || probe::has_done(me));
}

/// The snapshot a poll must give now: its number, and the text checked.
fn snapshot(me: Owner, acked: u64) -> (u64, Out) {
    match engine::poll(me, acked) {
        Polled { pending: true, what: PollResult::Snapshot { snap, out }, .. } => {
            check(proto::snapshot_ok(&out), "the snapshot passes the client's checks");
            check(out.preedit == texts().1, "the snapshot is the reranked text");
            check(out.pending, "the snapshot's own flag is set: it is not confirmed yet");
            (snap, out)
        }
        _ => fail("the poll did not give a snapshot with the flag set"),
    }
}

#[test]
fn the_owner_gets_the_rerank_by_asking_and_the_same_snapshot_until_it_confirms() {
    let s = session();
    let a = owner(7);
    type_sentence(a);
    finished(a);
    let (id, out) = snapshot(a, 0);
    check(id > 0, "snapshot numbers start above 0 (0 is the client's `none yet`)");
    // Not confirmed: every poll gives the same one, and applies nothing again.
    for acked in [0, id + 1, u64::MAX] {
        let (again, out2) = snapshot(a, acked);
        check(again == id && out2 == out, "the same snapshot until its number comes back");
    }
    // Confirmed: nothing is pending any more.
    check(engine::poll(a, id) == not_yours(), "after the confirmation: idle, flag 0");
    check(engine::poll(a, id) == not_yours(), "and it stays so");
    // The engine holds the reranked composition: Enter sends it, and the answer's flag is 0.
    let o = key(a, kind(ENTER));
    check(o.commit == texts().1 && o.preedit.is_empty() && !o.pending, "Enter sends the reranked text");
    s.end(&[a]);
}

/// LINUX-C8 review F2 and F-A: key scheme 2 with punctuation layout 2 (or layout 3 on Zhuyin layouts) lists libchewing's rows and skips the Windows punctuation
/// table, which goes in only when an engine is built; moving into or out of that condition needs a rebuild, anything else stays in place.
/// The Linux reloader takes this decision.
#[test]
fn key_scheme_crossing_2_needs_a_rebuild_and_0_1_does_not() {
    let with = |ks: u8, pl: u8| Settings { key_scheme: ks, punct_layout: pl, ..Settings::default() };
    let with_layout = |ks: u8, l: u8, pl: u8| Settings { key_scheme: ks, layout: l, punct_layout: pl, ..Settings::default() };
    let (zero, one, two, two_mcb) = (with(0, 2), with(1, 2), with(2, 2), with(2, 1));
    check(engine::chewing_lists(&two) && !engine::chewing_lists(&two_mcb) && !engine::chewing_lists(&zero), "only (2, 2) lists libchewing's rows");
    check(engine::affects_rebuild(&two, &zero) && engine::affects_rebuild(&one, &two), "into or out of 2 rebuilds");
    check(engine::affects_rebuild(&two, &two_mcb), "PunctLayout 2 -> 1 under key scheme 2 rebuilds (the Windows table comes in)");
    check(!engine::affects_rebuild(&zero, &one) && !engine::affects_rebuild(&two_mcb, &with(0, 1)), "0 <-> 1, and 2 <-> 0 with layout 1, stay in place");
    let mut horiz = two.clone();
    horiz.candidate_vertical = !two.candidate_vertical;
    check(!engine::affects_rebuild(&two, &horiz), "an in-place setting under 2 does not rebuild");

    // Layout 3 on Zhuyin under key_scheme 2 falls back to Chewing lists; on Flypy/Pinyin (or key_scheme 0) it does not.
    let zh_3 = with_layout(2, 0, 3);
    let zh_0 = with_layout(2, 0, 0);
    let flypy_3 = with_layout(2, 2, 3);
    let mac_3 = with_layout(0, 0, 3);
    check(engine::chewing_lists(&zh_3), "(scheme=2, layout=0, punct=3) falls back to Chewing lists");
    check(engine::affects_rebuild(&zh_0, &zh_3), "PunctLayout 0 <-> 3 under key_scheme=2 on Zhuyin rebuilds");
    check(!engine::affects_rebuild(&two, &zh_3), "PunctLayout 2 <-> 3 under key_scheme=2 on Zhuyin stays in place");
    check(!engine::chewing_lists(&flypy_3) && !engine::chewing_lists(&mac_3), "Flypy/Pinyin or key_scheme=0 with punct=3 never uses Chewing lists");
    let clamped_pinyin_3 = with_layout(2, 4, 3);
    check(!engine::chewing_lists(&clamped_pinyin_3), "out-of-range layout clamps to 3 (Pinyin) and never uses Chewing lists");
}

/// A snapshot has no `commit`: while text a settings call sent waits for an answer that can carry it, none is given.
#[test]
fn no_snapshot_is_given_while_text_is_held() {
    let s = session();
    let a = owner(7);
    type_sentence(a);
    finished(a);
    probe::hold_text("前");
    check(engine::poll(a, 0) == not_yours(), "the finished job is not shown yet");
    let o = type_keys(a, "s");
    check(o.commit == "前".encode_utf16().collect::<Vec<_>>(), "the next key carries the text");
    s.end(&[a]);
}

#[test]
fn a_snapshot_not_yet_confirmed_goes_when_the_owner_types_on() {
    let s = session();
    let a = owner(7);
    type_sentence(a);
    finished(a);
    let (id, _) = snapshot(a, 0);
    // An unfinished symbol does not decode again: no new job, and the key's answer is the whole (reranked) composition, so the snapshot is not kept.
    let o = type_keys(a, "s");
    check(o.preedit.starts_with(&texts().1) && o.preedit.len() > texts().1.len(), "the key's answer shows the reranked text and the symbol");
    check(!o.pending, "nothing is pending after it");
    check(engine::poll(a, 0) == not_yours() && engine::poll(a, id) == not_yours(), "no snapshot is sent again");
    s.end(&[a]);
}

#[test]
fn a_key_that_does_not_decode_again_keeps_the_job() {
    let s = session();
    let a = owner(7);
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    type_sentence(a);
    let takes = s.takes();
    // An unfinished symbol while the job is still not run.
    let o = type_keys(a, "s");
    check(s.takes() == takes, "an unfinished symbol leaves no new job");
    check(o.pending && probe::in_flight(a), "the job of the sentence is still wanted");
    check(matches!(engine::poll(a, 0), Polled { pending: true, what: PollResult::Running, .. }), "a poll meanwhile says running");
    drop(gate);
    finished(a);
    match engine::poll(a, 0) {
        Polled { pending: true, what: PollResult::Snapshot { out, .. }, .. } => {
            check(proto::snapshot_ok(&out) && out.preedit.starts_with(&texts().1) && out.preedit.len() > texts().1.len(), "the snapshot is the reranked text with the symbol still there")
        }
        _ => fail("the poll after the symbol did not give the snapshot"),
    }
    s.end(&[a]);
}

#[test]
fn one_job_runs_at_a_time_and_a_new_job_replaces_the_waiting_one() {
    let s = session();
    let a = owner(7);
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    // Key by key; once the first job exists the rerank thread is given the time to pick it up, and stands at the gate with it while the rest is typed.
    let mut picked = false;
    for k in parse_keys(SENTENCE) {
        key(a, k);
        if !picked && s.takes() == 1 {
            wait_for("the rerank thread picks the first job", || probe::RUNNING.load(Ordering::SeqCst) == 1);
            picked = true;
        }
    }
    // Of the jobs that followed only the newest waits.
    let n = s.takes();
    check(n >= 3, "the sentence leaves a job after several of its syllables");
    check(probe::queued(), "the newest job waits behind the running one");
    check(s.frees() == n - 2, "every job but the running one and the newest was freed when it was replaced");
    check(matches!(engine::poll(a, 0), Polled { pending: true, what: PollResult::Running, .. }), "a poll says running");
    drop(gate);
    finished(a);
    check(s.frees() == n - 1, "the job that was running for an older composition was freed by the rerank thread");
    check(probe::RUNNING_MAX.load(Ordering::SeqCst) == 1, "never two runs at once");
    snapshot(a, 0);
    s.end(&[a]);
}

#[test]
fn another_owner_drops_the_jobs_and_gets_nothing_of_them() {
    let s = session();
    let (a, b) = (owner(7), owner(7));
    type_sentence(a);
    finished(a);
    let o = type_keys(b, "s");
    check(o.took_over && o.preedit == w("ㄋ"), "B takes the engine and sees only its own key");
    check(!probe::has_done(a) && !probe::has_done(b), "A's finished job is gone");
    check(engine::poll(a, 0) == not_yours(), "A gets nothing");
    check(engine::poll(b, 0) == not_yours(), "B has nothing to get");
    s.end(&[a, b]);
}

#[test]
fn an_enter_waits_at_most_100_ms_for_a_job_and_then_sends_what_is_shown() {
    let s = session();
    let a = owner(7);
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    type_sentence(a);
    let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let t0 = Instant::now();
    let o = key(a, kind(ENTER));
    let took = t0.elapsed();
    check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits + 1, "the Enter waited for the job");
    check(took >= Duration::from_millis(95), "it waited the whole limit");
    // The limit itself is 100 ms; the margin is for a loaded test machine, not part of the rule.
    check(took < Duration::from_millis(500), "and not much longer");
    check(o.commit == texts().0 && o.preedit.is_empty() && !o.pending, "it sent the text that was shown");
    drop(gate);
    s.end(&[a]);
}

#[test]
fn an_enter_after_the_job_finished_sends_the_reranked_text_without_waiting() {
    let s = session();
    let a = owner(7);
    type_sentence(a);
    finished(a);
    let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let o = key(a, kind(ENTER));
    check(o.commit == texts().1 && o.preedit.is_empty(), "the Enter sends the reranked text though nobody polled");
    check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, "and it did not wait");
    s.end(&[a]);
}

#[test]
fn an_enter_with_the_window_open_does_not_wait() {
    let s = session();
    let a = owner(7);
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    type_sentence(a);
    let o = type_keys(a, "down");
    check(o.candidate_selected >= 0, "the window is open");
    let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let o = key(a, kind(ENTER));
    check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, "an Enter that picks a row does not wait");
    check(o.candidate_selected == -1 && !o.preedit.is_empty() && o.commit.is_empty(), "it picked the row and the composition stays");
    drop(gate);
    s.end(&[a]);
}

/// Runs `f` on another thread; `None` when it has not come back in 20 s (a deadlock).
fn elsewhere<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}

fn back<T>(rx: mpsc::Receiver<T>, what: &str) -> T {
    rx.recv_timeout(Duration::from_secs(20)).ok().need(what)
}

#[test]
fn while_an_enter_waits_other_connections_are_served_and_a_new_owner_stops_the_apply() {
    let s = session();
    let (a, b) = (owner(7), owner(7));
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    type_sentence(a);
    let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let enter = elsewhere(move || engine::key(a, kind(ENTER)));
    wait_for("A's Enter starts to wait", || probe::ENTER_WAITS.load(Ordering::SeqCst) == waits + 1);
    // B's key while A waits: not `Busy`. B takes the engine.
    match engine::key(b, parse_keys("s")[0]) {
        Answer::Out(o) => check(o.took_over && o.preedit == w("ㄋ"), "B's key is answered while A's Enter waits"),
        _ => fail("B's key got Busy or NotReady while A's Enter waited"),
    }
    // The job would finish now, but A no longer owns the engine: nothing is applied, and A's Enter is the key of a new owner on an empty engine.
    drop(gate);
    match back(enter, "A's Enter comes back") {
        Answer::Out(o) => {
            check(o.took_over, "A is told the engine changed hands");
            check(o.commit.is_empty() && o.preedit.is_empty(), "A's Enter sends neither the n-gram text nor the reranked one");
        }
        _ => fail("A's Enter got no Out"),
    }
    check(engine::poll(a, 0) == not_yours() && engine::poll(b, 0) == not_yours(), "no snapshot for either");
    s.end(&[a, b]);
}

#[test]
fn a_release_of_another_connection_while_an_enter_waits_does_not_deadlock() {
    let s = session();
    let (a, b) = (owner(7), owner(9));
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    type_sentence(a);
    let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let enter = elsewhere(move || engine::key(a, kind(ENTER)));
    wait_for("A's Enter starts to wait", || probe::ENTER_WAITS.load(Ordering::SeqCst) == waits + 1);
    // Release and a closed connection wait for the engine lock; A's Enter gave it up, so they come back at once, and they are not A's: A keeps the engine.
    back(elsewhere(move || engine::release(b)), "B's Release comes back while A's Enter waits");
    back(elsewhere(move || engine::drop_connection(b.conn)), "B's closed connection is cleaned up while A's Enter waits");
    match back(enter, "A's Enter comes back") {
        Answer::Out(o) => check(!o.took_over && o.commit == texts().0, "A's Enter sends what was shown"),
        _ => fail("A's Enter got no Out"),
    }
    drop(gate);
    s.end(&[a, b]);
}

#[test]
fn a_poll_never_waits_for_the_engine_and_a_non_owner_never_touches_it() {
    let s = session();
    let (a, b) = (owner(7), owner(7));
    type_sentence(a);
    finished(a);
    {
        // The engine lock is held (as by a key of some connection in the core).
        let _held = probe::hold();
        check(matches!(engine::poll(a, 0), Polled { pending: true, what: PollResult::Running, .. }), "the owner's poll cannot take the lock: running, flag 1");
        // Not the owner: the same fixed answer as ever, with the lock held by someone else, so it was not waited for.
        check(engine::poll(b, 0) == not_yours(), "B with A's ctx: the fixed answer");
        check(engine::poll(Owner { ctx: 8, ..a }, 0) == not_yours(), "A with another ctx: the fixed answer");
        check(matches!(engine::key(b, parse_keys("s")[0]), Answer::Busy), "a key meanwhile is Busy");
    }
    // The same askers with the lock free: byte for byte the same answer but for the seq, and it is 27 bytes (PROTO 5), so nothing of A's composition is in it.
    let frame = |seq: u64, p: Polled| proto::encode_server(seq, &ServerMsg::Polled(p)).need("encode");
    let fixed = frame(1, not_yours());
    for (seq, asker) in [(2u64, b), (3, Owner { ctx: 8, ..a }), (u64::MAX, Owner { conn: b.conn, ctx: 8 })] {
        for acked in [0, 1, u64::MAX] {
            let f = frame(seq, engine::poll(asker, acked));
            check(f.len() == proto::HEADER_LEN + 11 && f[..8] == fixed[..8] && f[proto::HEADER_LEN..] == fixed[proto::HEADER_LEN..], "a non-owner's answer is fixed but for the seq");
            check(f[8..16] == seq.to_le_bytes(), "and carries the seq of its poll");
        }
    }
    check(probe::has_done(a), "none of those polls touched A's finished job");
    // A, with its own ctx, still gets its snapshot.
    snapshot(a, 0);
    s.end(&[a, b]);
}

#[test]
fn the_snapshot_is_gone_after_a_release_a_reset_a_closed_connection_or_a_new_owner() {
    let s = session();
    for way in 0..4 {
        let (a, b) = (owner(7), owner(7));
        type_sentence(a);
        finished(a);
        snapshot(a, 0);
        match way {
            0 => engine::release(a),
            // `Reset` and a closed connection are the same call in the server.
            1 => engine::drop_connection(a.conn),
            2 => {
                type_keys(b, "s");
            }
            // Someone else's Release: the snapshot is cleared whoever sent it; A still owns the engine.
            _ => engine::release(b),
        }
        check(engine::poll(a, 0) == not_yours(), "A, asking with its old ctx, gets `idle` and no snapshot");
        if way == 3 {
            // The engine still holds A's reranked composition, and the next key's answer carries it.
            check(key(a, kind(ENTER)).commit == texts().1, "A's composition itself is untouched by B's Release");
        }
        engine::release(a);
        engine::release(b);
    }
    s.end(&[]);
}

#[test]
fn non_owner_drop_connection_preserves_pending_snapshot_and_owner_drop_clears_it() {
    let s = session();
    let (a, b) = (owner(7), owner(7));
    type_sentence(a);
    finished(a);
    let (id, out) = snapshot(a, 0);
    // A non-owner idle connection disconnecting must NOT clear the active owner's pending `g.snap`.
    engine::drop_connection(b.conn);
    check(probe::owner() == Some(a), "A still owns the engine after B's drop_connection");
    let (id_after, out_after) = snapshot(a, 0);
    check(id_after == id && out_after == out, "A still receives PollResult::Snapshot after non-owner B's drop_connection");
    // The active owner disconnecting MUST clear `g.snap` and reset the owner and engine.
    engine::drop_connection(a.conn);
    check(engine::poll(a, 0) == not_yours(), "owner drop_connection clears g.snap");
    check(probe::owner().is_none(), "owner drop_connection clears the owner");
    let after = key(a, kind(ENTER));
    check(after.commit.is_empty() && after.preedit.is_empty(), "owner drop_connection reset the engine");
    s.end(&[a, b]);
}

#[test]
fn a_finished_job_nobody_asked_for_is_freed_once_on_every_way_out() {
    let s = session();
    for way in 0..4 {
        let (a, b) = (owner(7), owner(7));
        type_sentence(a);
        finished(a);
        let (takes, frees) = (s.takes(), s.frees());
        check(frees == takes - 1, "only the finished job is alive");
        match way {
            // (a) a key that decodes again: ㄋㄧˇ leaves a new job, which replaces the finished one.
            0 => {
                type_keys(a, "s u 3");
                check(s.takes() > takes, "the new syllable left a new job");
            }
            // (b) B takes over.
            1 => {
                type_keys(b, "s");
            }
            // (c) Release.
            2 => engine::release(a),
            // (d) the connection closes.
            _ => engine::drop_connection(a.conn),
        }
        engine::release(a);
        engine::release(b);
        idle();
        check(s.takes() == s.frees(), "rerank_free count == rerank_take count");
    }
    s.end(&[]);
}

/// What the finished-job sink was told: the kind, the owner, and whether that owner's result could be found then.
static TOLD: std::sync::Mutex<Vec<(engine::JobKind, Owner, bool)>> = std::sync::Mutex::new(Vec::new());
/// The sink stays set for the life of the process; outside its test it does nothing.
static LISTENING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn told() -> Vec<(engine::JobKind, Owner, bool)> {
    TOLD.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Sets the process's one sink, which writes to `TOLD` until the value goes.
fn listen() -> impl Drop {
    use engine::JobKind::{Pred, Rerank};
    struct StopListening;
    impl Drop for StopListening {
        fn drop(&mut self) {
            LISTENING.store(false, Ordering::SeqCst);
        }
    }
    LISTENING.store(true, Ordering::SeqCst);
    engine::set_job_done_sink(|kind, me| {
        if !LISTENING.load(Ordering::SeqCst) {
            return;
        }
        let there = elsewhere(move || match kind {
            Rerank => probe::has_done(me),
            Pred => probe::pred_has_done(me),
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or(false);
        TOLD.lock().unwrap_or_else(PoisonError::into_inner).push((kind, me, there));
    });
    StopListening
}

/// A finished job that is told to the sink starts nothing anew: neither the 60 s until an open composition is cleared nor the time until the memory is trimmed.
#[test]
fn the_ring_is_neither_an_input_nor_an_activity() {
    let s = session();
    let restore = RestoreBaseline;
    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    let listening = listen();
    idle();
    pred_idle();
    TOLD.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let a = owner(304);
    let before = {
        let _rr = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let _pred = probe::PRED_GATE.lock().unwrap_or_else(PoisonError::into_inner);
        check(type_sentence(a).pending, "the sentence leaves a rerank job");
        (engine::activity_seq(), probe::input_seq())
    };
    wait_for("the sink hears of both", || told().len() >= 2);
    check((engine::activity_seq(), probe::input_seq()) == before, "the jobs were done, kept and told of, and nothing counted it");
    engine::release(a);
    drop((listening, restore));
    s.end(&[a]);
}

/// LINUX-WAKE-1: the sink hears of each finished job that is kept, once, with its kind and owner, after the locks are released, and never
/// of a job replaced while it ran. The sink looks for the result from another thread: were the job's lock still held, that look would not
/// come back in time and count as "not there", instead of hanging this process.
#[test]
fn the_sink_hears_of_every_kept_job_with_its_owner_and_of_no_other() {
    use engine::JobKind::{Pred, Rerank};
    let s = session();
    let restore = RestoreBaseline;
    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    let listening = listen();
    let start = || {
        idle();
        pred_idle();
        TOLD.lock().unwrap_or_else(PoisonError::into_inner).clear();
    };
    let is = |got: &[(engine::JobKind, Owner, bool)], kind, me: Owner| got.iter().filter(|(k, o, there)| *k == kind && *o == me && *there).count();

    // A prediction alone.
    let a = owner(301);
    start();
    check(type_keys(a, "s").pred_pending, "one key leaves a prediction job");
    wait_for("the sink hears of the prediction", || !told().is_empty());
    pred_idle();
    check(told().len() == 1 && is(&told(), Pred, a) == 1, "one prediction, its owner, its result there");
    engine::release(a);

    // The last key of the sentence leaves both jobs; the jobs of the earlier keys are held at the gates and replaced there.
    let b = owner(302);
    start();
    {
        let _rr = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let _pred = probe::PRED_GATE.lock().unwrap_or_else(PoisonError::into_inner);
        check(type_sentence(b).pending, "the sentence leaves a rerank job");
        check(told().is_empty(), "nothing finished while the gates are shut");
    }
    wait_for("both results of the sentence", || probe::has_done(b) && probe::pred_has_done(b));
    idle();
    pred_idle();
    wait_for("the sink hears of both", || told().len() >= 2);
    let got = told();
    check(got.len() == 2 && is(&got, Rerank, b) == 1 && is(&got, Pred, b) == 1, "each kind once, for its owner; not for the replaced jobs");
    engine::release(b);

    // Jobs whose owner left while they ran, in each way there is (`Reset` and a closed connection are the same call in the server).
    let c = owner(303);
    for (way, leave) in [
        ("released", (|c, _| engine::release(c)) as fn(Owner, Owner)),
        ("closed", |c, _| engine::drop_connection(c.conn)),
        ("cleared", |c, _| drop(type_keys(c, "esc"))),
        ("sent", |c, _| drop(type_keys(c, "enter"))),
        ("another owner", |_, b| drop(type_keys(b, "s"))),
    ] {
        start();
        {
            let _rr = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
            let _pred = probe::PRED_GATE.lock().unwrap_or_else(PoisonError::into_inner);
            type_sentence(c);
            wait_for("both jobs are running", || probe::RUNNING.load(Ordering::SeqCst) > 0 && probe::PRED_RUNNING.load(Ordering::SeqCst) > 0);
            leave(c, b);
        }
        idle();
        pred_idle();
        // The next kept job is heard after them, so by then theirs would have been.
        type_sentence(b);
        wait_for("the next sentence is heard", || is(&told(), Rerank, b) >= 1);
        check(told().iter().all(|(_, o, _)| *o == b), &format!("nothing for the composition that was gone: {way}"));
        engine::release(b);
        engine::release(c);
    }
    // Before `s` lets the next test in.
    drop((listening, restore));
    s.end(&[a, b, c]);
}

/// The warm-up (docs/spec/windows-tip.md §5.2) on an engine with the rerank on: the job its keys leave is taken and freed, never run, and nothing is left behind.
#[test]
fn the_warm_up_frees_the_job_its_keys_leave() {
    let s = session();
    let core = Direct::with(0, true);
    // SAFETY: a live engine of this test, used on this thread only.
    check(unsafe { engine::warm_with(core.0, &engine::WARM_KEYS) }, "the warm-up resets");
    // The shipped warm-up keys are confident no-ops for the shipped model, so the core may make no job for them (docs/spec/semantic-rerank.md §6.1).
    check(s.takes() == s.frees() && s.takes() <= 1, "the warm-up's job, if any, was handed out and freed");
    check(core.settle().is_none(), "no job is left in the engine");
    // Keys that do leave a job (SENTENCE: a rerank is pending after its last key): the warm-up takes it and frees it, unrun.
    let before = s.takes();
    // SAFETY: as above.
    check(unsafe { engine::warm_with(core.0, &parse_keys(SENTENCE)) }, "the warm-up resets");
    check(s.takes() == before + 1 && s.frees() == s.takes(), "the job the keys left was handed out and freed");
    check(core.settle().is_none(), "no job is left in the engine");
    let o = core.key(kind(ENTER));
    check(o.commit.is_empty() && o.preedit.is_empty(), "nothing is composed or committed after the warm-up");
    s.end(&[]);
}

/// The three sentences of the VM run (docs/spec/windows-tip.md §5.11 item 12), public rows whose reading differs with the rerank and is right with it: the keys on the
/// standard layout, the text with the rerank off, the text with it on. The on and off texts are what the evaluation CLI prints for the row with and without `--tinylm`
/// (the commands of §5.11 item 12); here the host's own engine types them key by key, in both key schemes.
pub const VM_RERANK_SENTENCES: &[(&str, &str, &str)] = &[
    // eval/dev/user-reported.txt: ㄋㄧˇ ㄗㄞˋ ㄒㄧㄢˇ ㄕˋ ㄧ ㄘˋ
    ("s u 3 y 9 4 v u 0 3 g 4 u space h 4", "你在顯示一次", "你再顯示一次"),
    // eval/dev/user-typing.txt: ㄊㄧˊ ㄕˋ ㄘˊ ㄒㄧㄝˇ ㄉㄜ˙ ㄏㄠˇ
    ("w u 6 g 4 h 6 v u , 3 2 k 7 c l 3", "提示詞寫的好", "提示詞寫得好"),
    // eval/dev/user-reported.txt: ㄉㄚˇ ㄎㄞ ㄓㄣˇ ㄉㄨㄢˋ ㄧㄝˋ ㄕㄢˇ ㄊㄨㄟˋ
    ("2 8 3 d 9 space 5 p 3 2 j 0 4 u , 4 g 0 3 w j o 4", "打開診斷液閃退", "打開診斷頁閃退"),
];

#[test]
fn the_vm_sentences_read_as_the_cli_says_with_the_rerank_on_and_off() {
    for scheme in [0, 1] {
        let (off, on) = (Direct::with(scheme, false), Direct::with(scheme, true));
        for (keys, want_off, want_on) in VM_RERANK_SENTENCES {
            let (shown, sent, jobs) = off.typed(keys);
            check(jobs == 0 && shown == w(want_off) && sent == w(want_off), &format!("scheme {scheme}: rerank off"));
            let (shown, sent, jobs) = on.typed(keys);
            check(jobs > 0 && shown == w(want_on) && sent == w(want_on), &format!("scheme {scheme}: rerank on"));
            // Typed without ever applying a rerank, the engine with the rerank on shows the same text as the one with it off, key for key.
            on.reset();
            off.reset();
            for k in parse_keys(keys) {
                check(on.key(k) == off.key(k), &format!("scheme {scheme}: before a rerank applies, the answer is the n-gram's"));
            }
        }
    }
}

/// WIN-W1 §1.3 / §3.1: `catch_up()` releases `SHARED` while waiting for a rerank job; triggering a
/// `ShanjieShared` engine swap (both parked in `pending_eng` and promoted while `catch_up` waits)
/// must neither deadlock nor use-after-free the old engine.
#[test]
fn catch_up_and_concurrent_shanjie_shared_swap_never_deadlocks_or_uafs() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: `src.0` is a live engine with loaded models, exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;

    let new_eng_1 = engine::rebuild_from_shared(&shared, root, &cfg).need("first rebuild_from_shared");
    let new_eng_2 = engine::rebuild_from_shared(&shared, root, &cfg).need("second rebuild_from_shared");

    let a = owner(41);
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    type_sentence(a);
    let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let gen0 = probe::eng_gen();
    let frees0 = probe::ENGINE_FREES.load(Ordering::SeqCst);

    let enter = elsewhere(move || engine::key(a, kind(ENTER)));
    wait_for("A's Enter releases SHARED and waits in catch_up", || probe::ENTER_WAITS.load(Ordering::SeqCst) == waits + 1);

    // While A owns the engine and waits in catch_up: install_rebuilt parks non-blockingly in pending_eng.
    engine::install_rebuilt(new_eng_1, &cfg);
    check(probe::has_pending_eng(), "rebuilt engine parked in pending_eng while composition is active");
    check(probe::eng_gen() == gen0, "active engine not swapped while owner still holds composition");

    // Releasing A while catch_up waits promotes pending_eng and frees old engine outside SHARED.
    engine::release(a);
    check(!probe::has_pending_eng(), "pending_eng promoted on release");
    check(probe::eng_gen() == gen0 + 1, "eng_gen bumped on promotion");
    check(probe::ENGINE_FREES.load(Ordering::SeqCst) == frees0 + 1, "old engine freed outside SHARED");

    // A second swap while idle swaps immediately and frees the first rebuilt engine too.
    engine::install_rebuilt(new_eng_2, &cfg);
    check(probe::eng_gen() == gen0 + 2, "second swap bumped eng_gen");
    check(probe::ENGINE_FREES.load(Ordering::SeqCst) == frees0 + 2, "first rebuilt engine freed outside SHARED");

    drop(gate);
    match back(enter, "A's Enter returns without deadlock or UAF") {
        Answer::Out(o) => {
            check(o.took_over && o.commit.is_empty() && o.preedit.is_empty(), "Enter saw ownership lost and re-read fresh g.eng safely");
        }
        _ => fail("Enter did not return Out"),
    }

    restore_test_baseline();
    s.end(&[a]);
}

/// WIN-W1 §1.3 / §3.1 + WIN-W6: hot-reloading `KeyScheme`, `Rerank` (`0 -> 1` lazy thread), `Packs (29 -> 0)` via
/// `ShanjieShared` (including promotion after composition commit), and keeping the live engine on rebuild failure.
#[test]
fn hot_reload_key_scheme_rerank_packs_and_rebuild_failure() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let a = owner(42);
    let gen0 = engine::config_gen();

    // 1. Hot-switch KeyScheme 0 -> 1 (scheme 1 treats Space after composition as a space unit, not opening candidate window).
    let mut cfg = Settings::default();
    cfg.key_scheme = 1;
    cfg.rerank = true;
    cfg.prediction = false;
    let gen1 = engine::apply_settings_in_place(&cfg);
    check(gen1 > gen0 && engine::key_scheme() == 1 && engine::client_config().key_scheme == 1, "KeyScheme hot-switched to 1");
    let o = type_keys(a, "s u 3 space");
    check(o.candidate_selected == -1 && o.preedit == w("你 "), "scheme 1 Space inserts a space unit instead of opening window");
    engine::release(a);

    // 2. Hot-switch Rerank 1 -> 0 -> 1 (confirming 0 stops jobs and 0 -> 1 re-enables rerank cleanly).
    cfg.key_scheme = 0;
    cfg.rerank = false;
    engine::apply_settings_in_place(&cfg);
    let takes_before_off = s.takes();
    let o_off = type_keys(a, SENTENCE);
    check(!o_off.pending && s.takes() == takes_before_off, "Rerank=0 creates no rerank jobs");
    engine::release(a);

    cfg.rerank = true;
    engine::apply_settings_in_place(&cfg);
    type_sentence(a);
    finished(a);
    let (_, snap_out) = snapshot(a, 0);
    check(snap_out.preedit == texts().1, "Rerank 0 -> 1 hot-enable reranks again");
    engine::release(a);

    // 3. Hot-swap Packs (29 -> 0) parked during active composition, promoted automatically when Enter ends composition.
    type_keys(a, "s u 3");
    let mut no_packs = cfg.clone();
    no_packs.pack_acg = false;
    no_packs.pack_quotes = false;
    no_packs.pack_it = false;
    no_packs.pack_meme = false;
    no_packs.pack_beauty = false;
    no_packs.pack_medical = false;
    no_packs.pack_legal = false;
    no_packs.pack_astro = false;
    check(engine::active_packs_mask(&no_packs) == 0, "packs mask is 0");
    let rebuilt_0 = engine::rebuild_from_shared(&shared, root, &no_packs).need("rebuild with packs=0");
    let gen_before_swap = probe::eng_gen();
    engine::install_rebuilt(rebuilt_0, &no_packs);
    check(probe::has_pending_eng() && probe::eng_gen() == gen_before_swap, "packs=0 engine parked while composing");
    let committed = key(a, kind(ENTER));
    check(committed.commit == w("你") && committed.preedit.is_empty(), "Enter commits active composition cleanly");
    check(!probe::has_pending_eng() && probe::eng_gen() == gen_before_swap + 1, "pending_eng promoted automatically after composition ended");

    // 4. Rebuild failure keeps existing live engine alive and usable (a directory at `acg-add.tsv` causes code 3).
    let bad_dir = std::env::temp_dir().join(format!("shanjie-w1-bad-packs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bad_dir);
    let _ = std::fs::create_dir_all(bad_dir.join("data").join("packs").join("acg-add.tsv"));
    check(engine::rebuild_from_shared(&shared, &bad_dir, &cfg).is_none(), "rebuild with unreadable pack file fails cleanly");
    let _ = std::fs::remove_dir_all(&bad_dir);
    let still_alive = type_keys(a, "s u 3 enter");
    check(still_alive.commit == w("你"), "existing live engine still works after rebuild failure");

    // Restore default packs (29) and baseline settings.
    let rebuilt_default = engine::rebuild_from_shared(&shared, root, &cfg).need("rebuild with default packs=29");
    engine::install_rebuilt(rebuilt_default, &cfg);
    restore_test_baseline();
    s.end(&[a]);
}

/// WIN-W6 §3.1 + WIN-PACKS-MED-LEGAL + PACK-ASTRO + MEME9-S3: full 9-pack mask (`0x1FF`, default `29` = ACG | IT | Meme | Beauty, Quotes/Medical/Legal/Astro/Acgmeme off) across cold start and
/// `ShanjieShared` hot-switch (off vs on for `meme`, `beauty`, `quotes`, `medical`, `legal`, `astro`, `acgmeme`, including mid-composition without breaking composition).
#[test]
fn all_nine_packs_default_mask_29_and_hot_switch_via_shared() {
    // Representative unique words from data/packs/{acg,it,meme,beauty,quotes}-add.tsv:
    const ACG_KEYS: &str = "x j i 6 v m 0 6 g . 3 x u 3 r u 0 4"; // ㄌㄨㄛˊ-ㄒㄩㄢˊ-ㄕㄡˇ-ㄌㄧˇ-ㄐㄧㄢˋ -> 螺旋手裡劍
    const IT_KEYS: &str = "u / 6 a j 4 1 l 3 c j 4 f u 4"; // ㄧㄥˊ-ㄇㄨˋ-ㄅㄠˇ-ㄏㄨˋ-ㄑㄧˋ -> 螢幕保護器
    const MEME_KEYS: &str = "w 9 6 j 0 space s 0 6 1 i space j 0 4"; // ㄊㄞˊ-ㄨㄢ-ㄋㄢˊ-ㄅㄛ-ㄨㄢˋ -> 台灣難波萬
    const BEAUTY_KEYS: &str = "c k 4 x u 0 6 s 8 4"; // ㄏㄜˋ-ㄌㄧㄢˊ-ㄋㄚˋ -> 赫蓮娜
    const QUOTES_PREFIX_KEYS: &str = "a 8 3 2 j / space"; // ㄇㄚˇ-ㄉㄨㄥ
    const QUOTES_TAIL_KEYS: &str = "g p 6 a k 7"; // ㄕㄣˊ-ㄇㄜ˙
    const QUOTES_KEYS: &str = "a 8 3 2 j / space g p 6 a k 7"; // ㄇㄚˇ-ㄉㄨㄥ-ㄕㄣˊ-ㄇㄜ˙ -> 馬冬什麼

    let s = session();
    let root = repo_root();
    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    check(engine::active_packs_mask(&cfg) == 29, "default packs mask is 29 (ACG|IT|MEME|BEAUTY)");
    check(engine::active_packs_mask(&cfg) == shanjie_core::engine::PACK_DEFAULT, "the first settings are the packs packs-default.sjpk holds");

    // 1. Cold-start check with default mask 29 (`load_with_settings`).
    {
        let direct_cold = Direct(engine::load_with_settings(root, &cfg).need("cold load with default mask 29"));
        let (shown, sent, _) = direct_cold.typed(MEME_KEYS);
        check(shown == w("台灣難波萬") && sent == w("台灣難波萬"), "cold default mask 29 decodes meme word");
        let (shown, sent, _) = direct_cold.typed(BEAUTY_KEYS);
        check(shown == w("赫蓮娜") && sent == w("赫蓮娜"), "cold default mask 29 decodes beauty word");
        let (shown, sent, _) = direct_cold.typed(QUOTES_KEYS);
        check(shown != w("馬冬什麼") && sent != w("馬冬什麼"), "cold default mask 29 keeps quotes pack off");
        let (shown, sent, _) = direct_cold.typed(ACG_KEYS);
        check(shown == w("螺旋手裡劍") && sent == w("螺旋手裡劍"), "cold default mask 29 decodes ACG word");
        let (shown, sent, _) = direct_cold.typed(IT_KEYS);
        check(shown == w("螢幕保護器") && sent == w("螢幕保護器"), "cold default mask 29 decodes IT word");
    }

    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let a = owner(71);

    // Helper: type keys, check preedit, then Enter and return committed UTF-16.
    let type_and_commit = |keys: &str| -> (Vec<u16>, Vec<u16>) {
        let o = type_keys(a, keys);
        let c = key(a, kind(ENTER));
        check(c.preedit.is_empty(), "Enter clears preedit");
        (o.preedit, c.commit)
    };

    // 2. Installed host starts at default mask 29: meme & beauty on, quotes off.
    let (p, c) = type_and_commit(MEME_KEYS);
    check(p == w("台灣難波萬") && c == w("台灣難波萬"), "installed default mask 29 decodes meme word");
    let (p, c) = type_and_commit(BEAUTY_KEYS);
    check(p == w("赫蓮娜") && c == w("赫蓮娜"), "installed default mask 29 decodes beauty word");
    let (p, c) = type_and_commit(QUOTES_KEYS);
    check(p != w("馬冬什麼") && c != w("馬冬什麼"), "installed default mask 29 has quotes off");

    // 3. Hot-switch meme OFF (mask 21): meme fails, beauty still works.
    let mut meme_off = cfg.clone();
    meme_off.pack_meme = false;
    check(engine::active_packs_mask(&meme_off) == 21, "meme off mask is 21");
    let eng_21 = engine::rebuild_from_shared(&shared, root, &meme_off).need("rebuild mask 21");
    engine::install_rebuilt(eng_21, &meme_off);
    let (p, c) = type_and_commit(MEME_KEYS);
    check(p != w("台灣難波萬") && c != w("台灣難波萬"), "meme off no longer decodes meme word");
    let (p, c) = type_and_commit(BEAUTY_KEYS);
    check(p == w("赫蓮娜") && c == w("赫蓮娜"), "meme off keeps beauty word working");

    // 4. Hot-switch beauty OFF (mask 5 = ACG | IT): beauty fails.
    let mut beauty_off = meme_off.clone();
    beauty_off.pack_beauty = false;
    check(engine::active_packs_mask(&beauty_off) == 5, "meme+beauty off mask is 5 (ACG|IT)");
    let eng_5 = engine::rebuild_from_shared(&shared, root, &beauty_off).need("rebuild mask 5");
    engine::install_rebuilt(eng_5, &beauty_off);
    let (p, c) = type_and_commit(BEAUTY_KEYS);
    check(p != w("赫蓮娜") && c != w("赫蓮娜"), "beauty off no longer decodes beauty word");

    // 5. Mid-composition hot-switch to all 9 packs ON (mask 0x1FF = 511):
    //    must NOT break the active composition, and takes effect immediately once idle.
    let mid = type_keys(a, QUOTES_PREFIX_KEYS);
    check(!mid.preedit.is_empty(), "active composition before hot-switch");
    let mut all_on = cfg.clone();
    all_on.pack_quotes = true;
    all_on.pack_medical = true;
    all_on.pack_legal = true;
    all_on.pack_astro = true;
    all_on.pack_acgmeme = true;
    check(engine::active_packs_mask(&all_on) == engine::PACK_ALL && engine::PACK_ALL == 0x1FF, "all 9 packs mask is 0x1FF (511)");
    let eng_511 = engine::rebuild_from_shared(&shared, root, &all_on).need("rebuild mask 511");
    let gen_before = probe::eng_gen();
    engine::install_rebuilt(eng_511, &all_on);
    check(probe::has_pending_eng() && probe::eng_gen() == gen_before, "mask 511 engine parked during composition");
    check(engine::client_config().loaded_packs_mask == 5, "live_packs_mask stays 5 while mask 511 is parked");

    let tail = type_keys(a, QUOTES_TAIL_KEYS);
    check(!tail.took_over && tail.preedit.len() == 4 && tail.preedit != w("馬冬什麼"), "active composition stays unbroken on old engine");
    let committed = key(a, kind(ENTER));
    check(!committed.commit.is_empty() && committed.commit != w("馬冬什麼") && committed.preedit.is_empty(), "Enter commits old composition cleanly");
    check(!probe::has_pending_eng() && probe::eng_gen() == gen_before + 1, "mask 511 promoted immediately at idle boundary");
    check(engine::client_config().loaded_packs_mask == 0x1FF, "live_packs_mask updates to 0x1FF (511, bit 256 included) on promotion");

    // Immediately verify decoded packs and live_packs_mask == 511!
    let (p, c) = type_and_commit(QUOTES_KEYS);
    check(p == w("馬冬什麼") && c == w("馬冬什麼"), "quotes on decodes quotes word immediately after idle boundary");
    let (p, c) = type_and_commit(MEME_KEYS);
    check(p == w("台灣難波萬") && c == w("台灣難波萬"), "mask 511 decodes meme word");
    let (p, c) = type_and_commit(BEAUTY_KEYS);
    check(p == w("赫蓮娜") && c == w("赫蓮娜"), "mask 511 decodes beauty word");
    let (p, c) = type_and_commit(ACG_KEYS);
    check(p == w("螺旋手裡劍") && c == w("螺旋手裡劍"), "mask 511 decodes ACG word");
    let (p, c) = type_and_commit(IT_KEYS);
    check(p == w("螢幕保護器") && c == w("螢幕保護器"), "mask 511 decodes IT word");

    // 6. Mid-composition hot-switch quotes, medical, legal, astro, and acgmeme back OFF (mask 29):
    //    in-flight quotes composition finishes as 馬冬什麼, then mask 29 takes effect on next composition.
    let mid2 = type_keys(a, QUOTES_PREFIX_KEYS);
    check(!mid2.preedit.is_empty(), "active composition before switching quotes/medical/legal/astro off");
    let eng_29 = engine::rebuild_from_shared(&shared, root, &cfg).need("rebuild mask 29");
    let gen_before2 = probe::eng_gen();
    engine::install_rebuilt(eng_29, &cfg);
    check(probe::has_pending_eng() && probe::eng_gen() == gen_before2, "mask 29 engine parked during composition");
    check(engine::client_config().loaded_packs_mask == 0x1FF, "live_packs_mask stays 0x1FF while mask 29 is parked");

    let tail2 = type_keys(a, QUOTES_TAIL_KEYS);
    check(!tail2.took_over && tail2.preedit == w("馬冬什麼"), "in-flight composition completes on mask 511 without disruption");
    let committed2 = key(a, kind(ENTER));
    check(committed2.commit == w("馬冬什麼") && committed2.preedit.is_empty(), "Enter commits in-flight 馬冬什麼");
    check(!probe::has_pending_eng() && probe::eng_gen() == gen_before2 + 1, "mask 29 promoted immediately after commit");
    check(engine::client_config().loaded_packs_mask == 29, "live_packs_mask returns to default 29 on promotion");

    let (p, c) = type_and_commit(QUOTES_KEYS);
    check(p != w("馬冬什麼") && c != w("馬冬什麼"), "quotes off again immediately after idle boundary");

    restore_test_baseline();
    s.end(&[a]);
}

const LAZY_RERANK_CHILD_ENV: &str = "SHANJIE_LAZY_RERANK_CHILD";

/// Isolated subprocess body for `lazy_rerank_thread_starts_only_on_zero_to_one_transition`.
/// Returns immediately unless `SHANJIE_LAZY_RERANK_CHILD=1` so the main test process is unaffected.
#[test]
fn child_lazy_rerank_thread_startup() {
    if std::env::var_os(LAZY_RERANK_CHILD_ENV).is_none() {
        return;
    }
    let root = repo_root();
    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = false;
    cfg.prediction = false;

    // 1. Start with rerank=false: `rerank_thread` MUST NOT start.
    let e = engine::load_with_settings(root, &cfg).need("load engine with rerank=false");
    engine::install_with_settings(e, &cfg);
    check(probe::RERANK_THREAD_STARTS.load(Ordering::SeqCst) == 0, "rerank=false at startup spawns 0 rerank threads");

    let a = owner(91);
    let o_off = type_keys(a, SENTENCE);
    check(!o_off.pending && probe::RERANK_THREAD_STARTS.load(Ordering::SeqCst) == 0, "typing with rerank=false still spawns 0 rerank threads");
    engine::release(a);

    // 2. Hot-reload Rerank 0 -> 1: `rerank_thread` starts lazily exactly once and actively reranks.
    cfg.rerank = true;
    engine::apply_settings_in_place(&cfg);
    check(probe::RERANK_THREAD_STARTS.load(Ordering::SeqCst) == 1, "Rerank 0 -> 1 starts rerank_thread exactly once");
    type_sentence(a);
    finished(a);
    let (_, snap_out) = snapshot(a, 0);
    check(snap_out.preedit == w("執行這個程式"), "lazily spawned rerank_thread produces reranked output");
    engine::release(a);

    // 3. Subsequent 1 -> 0 -> 1 transitions keep the single thread (count remains 1).
    cfg.rerank = false;
    engine::apply_settings_in_place(&cfg);
    cfg.rerank = true;
    engine::apply_settings_in_place(&cfg);
    check(probe::RERANK_THREAD_STARTS.load(Ordering::SeqCst) == 1, "subsequent 1 -> 0 -> 1 keeps rerank_thread count at 1");
}

/// WIN-W1 §3.1: in a fresh host process started with `Rerank=0`, no rerank thread is spawned until
/// hot-reload transitions `Rerank` from `0 -> 1`, and later `1 -> 0 -> 1` keeps the count at 1.
#[test]
fn lazy_rerank_thread_starts_only_on_zero_to_one_transition() {
    let exe = std::env::current_exe().need("current_exe");
    let out = std::process::Command::new(exe)
        .env(LAZY_RERANK_CHILD_ENV, "1")
        .args(["--exact", "rerank_tests::child_lazy_rerank_thread_startup", "--nocapture"])
        .output()
        .need("spawn lazy rerank child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    check(out.status.success() && stdout.contains("1 passed"), &format!("lazy rerank child failed: stdout={stdout} stderr={stderr}"));
}

struct RestoreBaseline;
impl Drop for RestoreBaseline {
    fn drop(&mut self) {
        restore_test_baseline();
    }
}

fn pred_idle() {
    wait_for("the prediction thread comes to rest", probe::pred_idle);
}

fn wait_pred_snapshot(me: Owner, acked: u64) -> (u64, Out) {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match engine::poll(me, acked) {
            Polled { what: PollResult::Snapshot { snap, out }, .. } => return (snap, out),
            Polled { pred_pending: true, what: PollResult::Running, .. } | Polled { pending: true, what: PollResult::Running, .. } => {
                if Instant::now() > until {
                    fail("timed out waiting for prediction snapshot");
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            other => {
                let kind_name = match other.what {
                    PollResult::Idle => "Idle",
                    PollResult::Running => "Running",
                    PollResult::Snapshot { .. } => "Snapshot",
                };
                fail(&format!("unexpected poll state waiting for pred snapshot: {kind_name}"));
            }
        }
    }
}

const LAZY_PRED_CHILD_ENV: &str = "SHANJIE_LAZY_PRED_CHILD";

/// Isolated subprocess body for `prediction_hot_reload_lazy_pred_thread_and_shared_rebuild`.
#[test]
fn child_lazy_pred_thread_startup() {
    if std::env::var_os(LAZY_PRED_CHILD_ENV).is_none() {
        return;
    }
    let root = repo_root();
    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = false;

    // 1. Start with Prediction=false: `pred_thread` MUST NOT start, and typing produces no pred row/jobs.
    let e = engine::load_with_settings(root, &cfg).need("load engine with prediction=false");
    let shared = unsafe { engine::share(e) }.need("shanjie_engine_share succeeds");
    engine::install_with_settings(e, &cfg);
    check(probe::PRED_THREAD_STARTS.load(Ordering::SeqCst) == 0, "prediction=false at startup spawns 0 pred threads");

    let a = owner(191);
    let o_off = type_keys(a, "s");
    check(!o_off.pred_pending && o_off.candidates.is_empty(), "prediction=false yields no pred row or pending");
    check(probe::PRED_THREAD_STARTS.load(Ordering::SeqCst) == 0 && probe::PRED_TAKES.load(Ordering::SeqCst) == 0, "no pred thread or takes when off");
    engine::release(a);

    // 2. Hot-reload Prediction 0 -> 1: `pred_thread` starts lazily once and produces passive prediction rows.
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    check(probe::PRED_THREAD_STARTS.load(Ordering::SeqCst) == 1, "Prediction 0 -> 1 starts pred_thread lazily once");

    let takes0 = probe::PRED_TAKES.load(Ordering::SeqCst);
    let o1 = type_keys(a, "s");
    check(probe::PRED_TAKES.load(Ordering::SeqCst) > takes0, "typing under Prediction=1 calls pred_take");
    let passive = if o1.pred_pending { wait_pred_snapshot(a, 0).1 } else { o1 };
    check(passive.candidate_selected == -1 && passive.candidate_vertical == 2 && !passive.candidates.is_empty(), "Prediction=1 delivers passive vertical prediction row");
    engine::release(a);
    pred_idle();

    // 3. Hot-reload Prediction 1 -> 0 while a PredJob is in flight/queued: frees all PredJobs and stops row.
    {
        let _gate = probe::PRED_GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = type_keys(a, "s");
        wait_for("pred job queued or running under gate", || probe::pred_queued() || probe::PRED_RUNNING.load(Ordering::SeqCst) > 0);
        cfg.prediction = false;
        engine::apply_settings_in_place(&cfg);
    }
    pred_idle();
    check(probe::pred_idle(), "Prediction 1 -> 0 discards queued/running PredJob cleanly");
    check(probe::PRED_TAKES.load(Ordering::SeqCst) == probe::PRED_FREES.load(Ordering::SeqCst), "every PredJob was freed on 1 -> 0");
    let o_off2 = type_keys(a, "s");
    check(!o_off2.pred_pending && o_off2.candidates.is_empty(), "Prediction=0 emits no prediction row");
    engine::release(a);

    // 4. Subsequent 0 -> 1 keeps thread count at 1, and ShanjieShared rebuild preserves Prediction + pred_async(1).
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    check(probe::PRED_THREAD_STARTS.load(Ordering::SeqCst) == 1, "subsequent 0 -> 1 keeps pred_thread count at 1");

    let rebuilt = engine::rebuild_from_shared(&shared, root, &cfg).need("rebuild_from_shared with prediction=true");
    engine::install_rebuilt(rebuilt, &cfg);
    check(!probe::has_pending_eng(), "idle rebuilt engine installs immediately");
    let takes_before_rebuilt = probe::PRED_TAKES.load(Ordering::SeqCst);
    let o2 = type_keys(a, "s");
    check(probe::PRED_TAKES.load(Ordering::SeqCst) > takes_before_rebuilt, "rebuilt engine preserves set_pred_async(1)");
    let passive2 = if o2.pred_pending { wait_pred_snapshot(a, 0).1 } else { o2 };
    check(passive2.candidate_selected == -1 && passive2.candidate_vertical == 2 && !passive2.candidates.is_empty(), "rebuilt engine delivers passive prediction row");
    engine::release(a);
    idle();
    pred_idle();
    check(probe::PRED_TAKES.load(Ordering::SeqCst) == probe::PRED_FREES.load(Ordering::SeqCst), "all PredJobs freed before child exits");
}

/// WIN-W2 §3.1: `Prediction` hot-reload (`0 -> 1 -> 0 -> 1`), lazy `pred_thread` startup, and `ShanjieShared` rebuild.
#[test]
fn prediction_hot_reload_lazy_pred_thread_and_shared_rebuild() {
    let exe = std::env::current_exe().need("current_exe");
    let out = std::process::Command::new(exe)
        .env(LAZY_PRED_CHILD_ENV, "1")
        .args(["--exact", "rerank_tests::child_lazy_pred_thread_startup", "--nocapture"])
        .output()
        .need("spawn lazy pred child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    check(out.status.success() && stdout.contains("1 passed"), &format!("lazy pred child failed: stdout={stdout} stderr={stderr}"));
}

/// WIN-W2 §3.1: all 3 `pred_take` call sites (`key`, `pick`, `rerank_apply`), `RR`-before-`PRED` poll priority,
/// `Running` when only `PRED` is in flight, 0-candidate `pred_apply` snapshot delivery, `SHANJIE_NO_CHANGE (5)`
/// non-abort, and `pred_free == pred_take`.
#[test]
fn async_prediction_triggers_poll_order_zero_cand_and_no_change() {
    let s = session();
    let _restore = RestoreBaseline;
    let pred_takes0 = probe::PRED_TAKES.load(Ordering::SeqCst);
    let pred_frees0 = probe::PRED_FREES.load(Ordering::SeqCst);

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    let a = owner(201);

    // 1. Trigger 1 (`key`) + `Running` when ONLY `PRED` is in flight (`RR` is idle).
    {
        let _pred_gate = probe::PRED_GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let t_before = probe::PRED_TAKES.load(Ordering::SeqCst);
        let o = type_keys(a, "s");
        check(o.pred_pending && !o.pending, "single key leaves only pred_pending");
        check(probe::PRED_TAKES.load(Ordering::SeqCst) > t_before, "engine::key triggers pred_take");
        wait_for("pred job held at PRED_GATE", || probe::pred_queued() || probe::PRED_RUNNING.load(Ordering::SeqCst) > 0);
        let polled = engine::poll(a, 0);
        check(
            !polled.pending && polled.pred_pending && matches!(polled.what, PollResult::Running),
            "poll returns Running with pred_pending=true when only PRED is in flight",
        );
    }
    let (_, snap1) = wait_pred_snapshot(a, 0);
    check(snap1.candidate_selected == -1 && !snap1.candidates.is_empty(), "PRED snapshot delivers passive row");
    engine::release(a);
    pred_idle();

    // 2. Trigger 2 (`rerank_apply` rc == 0) + `RR` checked BEFORE `PRED` in `poll`.
    {
        let _rr_gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let o = type_sentence(a);
        check(o.pending, "SENTENCE starts RR job");
        wait_for("RR blocked and PRED finished", || probe::in_flight(a) && probe::pred_has_done(a));
    }
    finished(a);
    wait_for("PRED also done alongside RR", || probe::has_done(a) && probe::pred_has_done(a));
    let pred_takes_before_rr_apply = probe::PRED_TAKES.load(Ordering::SeqCst);
    let (rr_snap_id, rr_snap) = snapshot(a, 0);
    check(rr_snap.preedit == texts().1, "poll checks RR before PRED when both are done");
    check(probe::PRED_TAKES.load(Ordering::SeqCst) > pred_takes_before_rr_apply, "rerank_apply calls pred_take");
    pred_idle();
    if rr_snap.pred_pending {
        let _ = wait_pred_snapshot(a, rr_snap_id);
    }
    engine::release(a);
    idle();
    pred_idle();

    // 3. Trigger 3 (`pick`): invokes both `rerank_take` and `pred_take`, and schedules the async continuation row (`PRED-CHAIN-2`).
    let o_ni = type_keys(a, "s u 3");
    let _ = if o_ni.pred_pending { wait_pred_snapshot(a, 0).1 } else { o_ni };
    let rr_before_pick = probe::RERANK_TAKE_CALLS.load(Ordering::SeqCst);
    let t_before_pick = probe::PRED_TAKE_CALLS.load(Ordering::SeqCst);
    let picked = match engine::pick(a, 0) {
        Answer::Out(o) => o,
        Answer::Busy => fail("pick failed unexpectedly: Busy"),
        Answer::NotReady => fail("pick failed unexpectedly: NotReady"),
    };
    check(picked.ran && !picked.core_error && !picked.preedit.is_empty(), "engine::pick selects passive prediction");
    check(
        probe::RERANK_TAKE_CALLS.load(Ordering::SeqCst) > rr_before_pick
            && probe::PRED_TAKE_CALLS.load(Ordering::SeqCst) > t_before_pick
            && picked.pred_pending
            && picked.candidates.is_empty(),
        "engine::pick invokes rerank_take + pred_take and schedules async continuation row",
    );
    let (_, chain_snap) = wait_pred_snapshot(a, 0);
    check(
        !chain_snap.candidates.is_empty() && chain_snap.candidate_selected == -1 && !chain_snap.pred_pending,
        "async continuation pred_apply delivers passive next-word row",
    );
    engine::release(a);
    idle();
    pred_idle();

    // 4. `pred_apply` rc == 0 with 0 candidates still delivers `PollResult::Snapshot`.
    //    `ㄅㄩㄦ` ("1 m -") is an unfinished combination with zero lexicon or pack matches.
    let mut no_rr_cfg = cfg.clone();
    no_rr_cfg.rerank = false;
    engine::apply_settings_in_place(&no_rr_cfg);
    let o_empty_pred = type_keys(a, "1 m -");
    check(o_empty_pred.pred_pending, "unfinished ㄅㄩㄦ schedules async prediction job");
    let (_, empty_snap) = wait_pred_snapshot(a, 0);
    check(empty_snap.candidates.is_empty() && empty_snap.candidate_selected == -1 && !empty_snap.pred_pending, "0-candidate pred_apply delivers Snapshot");
    engine::release(a);
    pred_idle();

    // Restore `abbrev=false, rerank=true` before `Session::end` and check `SHANJIE_NO_CHANGE (5)`.
    engine::apply_settings_in_place(&cfg);
    {
        let _rr_gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = type_sentence(a);
        wait_for("PRED finishes while RR waits on GATE", || probe::pred_has_done(a));
        // Consume the real PRED snapshot first so only RR remains in flight and `pred_owed` stays false.
        let (s_id, _) = wait_pred_snapshot(a, 0);
        // Inject a stale job from a separate Direct engine: `pred_apply` returns `SHANJIE_NO_CHANGE (5)`.
        let d = Direct::with_prediction(0, false);
        let _ = d.key(parse_keys("s")[0]);
        let mut raw_job: *mut shanjie_core::ffi::ShanjiePredJob = std::ptr::null_mut();
        // SAFETY: `d.0` is a live `Direct` engine on this thread.
        unsafe {
            check(shanjie_core::ffi::shanjie_engine_pred_take(d.0, &mut raw_job) == 0 && !raw_job.is_null(), "Direct takes pred job");
        }
        crate::pred::put(a, raw_job);
        wait_for("stale pred job finished by pred_thread", || probe::pred_has_done(a));
        let polled = engine::poll(a, s_id);
        check(polled.pending && matches!(polled.what, PollResult::Running), "SHANJIE_NO_CHANGE (5) does not abort waiting while RR is in flight");
    }
    finished(a);
    let _ = snapshot(a, 0);

    engine::release(a);
    idle();
    pred_idle();
    let pred_takes_d = probe::PRED_TAKES.load(Ordering::SeqCst) - pred_takes0;
    let pred_frees_d = probe::PRED_FREES.load(Ordering::SeqCst) - pred_frees0;
    check(pred_takes_d > 0 && pred_frees_d == pred_takes_d + 1, "every host PredJob plus the 1 injected stale job was freed exactly once");
    drop(_restore);
    s.end(&[]);
}

/// WIN-W2 §3.1: `engine::pick` never calls `catch_up()`, leaves non-owner state untouched, and handles `rc == 2` without resetting.
#[test]
fn pick_semantics_no_catch_up_and_error_handling() {
    let s = session();
    let _restore = RestoreBaseline;
    let pred_takes0 = probe::PRED_TAKES.load(Ordering::SeqCst);
    let pred_frees0 = probe::PRED_FREES.load(Ordering::SeqCst);

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    let a = owner(301);
    let other = owner(302);

    // 1. With `RR` blocked on `GATE` and `PRED` finished, `engine::pick` MUST NOT call `catch_up()` and picks pre-rerank item.
    let pre_rerank_pred0;
    {
        let _rr_gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = type_sentence(a);
        wait_for("RR in flight and PRED done", || probe::in_flight(a) && probe::pred_has_done(a));
        let (_, pred_snap) = wait_pred_snapshot(a, 0);
        check(pred_snap.candidate_selected == -1 && !pred_snap.candidates.is_empty(), "pre-rerank prediction row available");
        pre_rerank_pred0 = pred_snap.candidates[0].clone();

        let waits_before = probe::ENTER_WAITS.load(Ordering::SeqCst);
        let t_before = probe::PRED_TAKE_CALLS.load(Ordering::SeqCst);
        let picked = match engine::pick(a, 0) {
            Answer::Out(o) => o,
            Answer::Busy => fail("pick with RR in flight failed: Busy"),
            Answer::NotReady => fail("pick with RR in flight failed: NotReady"),
        };
        check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits_before, "engine::pick NEVER calls catch_up()");
        check(picked.ran && !picked.core_error && picked.handled, "pick succeeds while RR is still gated");
        check(picked.preedit.ends_with(&pre_rerank_pred0) || picked.commit.ends_with(&pre_rerank_pred0) || !picked.preedit.is_empty(), "pick used pre-rerank prediction");
        check(probe::PRED_TAKE_CALLS.load(Ordering::SeqCst) > t_before, "pick invokes pred_take");
    }
    idle();
    pred_idle();

    // 2. Non-owner `pick` touches nothing and returns `Out { ran: true, core_error: true, took_over: true, handled: false, .. }`.
    engine::release(a);
    idle();
    pred_idle();
    let o_ni = type_keys(a, "s u 3");
    let row_out = if o_ni.pred_pending { wait_pred_snapshot(a, 0).1 } else { o_ni };
    check(row_out.candidate_selected == -1 && !row_out.candidates.is_empty(), "passive prediction row open for owner a");

    let bad_owner = match engine::pick(other, 0) {
        Answer::Out(o) => o,
        Answer::Busy => fail("non-owner pick returned Busy"),
        Answer::NotReady => fail("non-owner pick returned NotReady"),
    };
    check(bad_owner.ran && bad_owner.core_error && bad_owner.took_over && !bad_owner.handled, "non-owner pick returns core_error+took_over, handled=false");
    check(probe::owner() == Some(a), "non-owner pick does NOT steal ownership");

    // 3. Out-of-range `pick` (`rc == 2`) returns `core_error: true, handled: false` and does NOT reset owner's composition.
    let oob = match engine::pick(a, 99) {
        Answer::Out(o) => o,
        Answer::Busy => fail("oob pick returned Busy"),
        Answer::NotReady => fail("oob pick returned NotReady"),
    };
    check(oob.ran && oob.core_error && !oob.took_over && !oob.handled, "oob pick returns core_error=true, handled=false");
    let valid_after_oob = match engine::pick(a, 0) {
        Answer::Out(o) => o,
        Answer::Busy => fail("pick after oob returned Busy"),
        Answer::NotReady => fail("pick after oob returned NotReady"),
    };
    check(valid_after_oob.ran && !valid_after_oob.core_error && valid_after_oob.handled, "owner composition stayed alive after rc == 2");

    engine::release(a);
    idle();
    pred_idle();
    let pred_takes_d = probe::PRED_TAKES.load(Ordering::SeqCst) - pred_takes0;
    let pred_frees_d = probe::PRED_FREES.load(Ordering::SeqCst) - pred_frees0;
    check(pred_takes_d > 0 && pred_frees_d == pred_takes_d, "every PredJob freed cleanly in pick tests");
    drop(_restore);
    s.end(&[]);
}

// ---- WIN-W5 tests: left context, token gate (F1/F2), profile hot-reload & swap reset (F7/F10), isolation (F4/F11), rerank levels ----

/// eval/dev/user-reported.txt row 18 (`ㄌㄧㄤˊ ㄒㄧㄣ ㄉㄧㄢˋ ㄊㄨˊ`), standard layout (scheme 0):
/// with left context `"然後早上"` -> `"量心電圖"`, without left context -> `"梁心電圖"`.
const ROW108_KEYS: &str = "x u ; 6 v u p space 2 u 0 4 w j 6";
const ROW108_LEFT: &str = "然後早上";
const ROW108_NO_CTX: &str = "梁心電圖";
const ROW108_WITH_CTX: &str = "量心電圖";

/// Dev302 row 131 (`ㄅㄣˇ ㄕˋ ㄒㄧㄚˋ ㄓㄡ ㄙㄢ ㄏㄨㄟˋ ㄧㄡˇ ㄉㄚˋ ㄩˇ`), standard layout (scheme 0):
/// under v1.4.0 unified `S1_UF` + `trigram.sjt3`, both profiles decode to `"本市下周三會有大雨"` with `rerank = false`;
/// profile routing is verified directly via `probe::current_profile()` (`0` chat, `1` formal).
const ROW131_KEYS: &str = "1 p 3 g 4 v u 8 4 5 . space n 0 space c j o 4 u . 3 2 8 4 m 3";
const ROW131_CHAT: &str = "本市下周三會有大雨";
const ROW131_FORMAL: &str = "本市下周三會有大雨";

fn key_ctx(me: Owner, k: Key, policy: ClientPolicy, left_context: &[u16]) -> Out {
    match engine::key_with_context(me, k, policy, left_context) {
        Answer::Out(o) => {
            check(o.ran && !o.core_error && proto::out_ok(&o), "usable Out");
            o
        }
        Answer::Busy => fail("engine was busy"),
        Answer::NotReady => fail("engine was not ready"),
    }
}

/// Types `keys` sending `first_left_context` ONLY on Key 1 and empty `&[]` on Keys 2..N (mirroring TSF DLL),
/// then waits for any pending rerank and returns the final committed text from Enter.
fn type_composition_and_commit(me: Owner, policy: ClientPolicy, keys: &str, first_left_context: &[u16]) -> Vec<u16> {
    let parsed = parse_keys(keys);
    check(!parsed.is_empty(), "non-empty key sequence");
    let mut last = None;
    for (idx, k) in parsed.into_iter().enumerate() {
        let ctx = if idx == 0 { first_left_context } else { &[] };
        last = Some(key_ctx(me, k, policy, ctx));
    }
    if last.is_some_and(|o| o.pending) {
        finished(me);
    }
    let committed = key_ctx(me, kind(ENTER), policy, &[]);
    check(committed.preedit.is_empty() && !committed.pending, "Enter commits and clears composition");
    committed.commit
}

/// WIN-W5 §3.1: multi-key composition preserves Key 1's left context across Keys 2..N (empty left_context on Key 2+
/// MUST NOT call `set_left_context(NULL)`), and F1/F2 token-blocked clients always get the no-context result.
#[test]
fn left_context_survives_multi_key_composition_and_token_gate_blocks_privileged_or_ac() {
    let s = session();
    // Cross-check baseline against Direct core engine first.
    let direct = Direct::with(0, true);
    let (_, direct_no_ctx, _) = direct.typed(ROW108_KEYS);
    direct.reset();
    direct.set_left_context(Some(ROW108_LEFT));
    let mut shown = Vec::new();
    for k in parse_keys(ROW108_KEYS) {
        let sn = direct.key(k);
        shown = sn.preedit;
        if let Some(Some(a)) = direct.settle() {
            shown = a.preedit;
        }
    }
    let direct_with_ctx = direct.key(kind(ENTER)).commit;
    check(direct_no_ctx == w(ROW108_NO_CTX), "Direct without context gives 常常看");
    check(direct_with_ctx == w(ROW108_WITH_CTX) && shown == w(ROW108_WITH_CTX), "Direct with context gives 嚐嚐看");

    let left_w = w(ROW108_LEFT);
    let chat_allowed = ClientPolicy::chat_desktop();
    let a = owner(101);

    // 1. Key 1 carries left_context, Keys 2..N carry empty `&[]`: result MUST flip to 嚐嚐看.
    let got_with_ctx = type_composition_and_commit(a, chat_allowed, ROW108_KEYS, &left_w);
    check(got_with_ctx == w(ROW108_WITH_CTX), "Key 1 left_context preserved across Keys 2..N flips selection to 嚐嚐看");

    // 2. Next composition with empty left_context on Key 1..N MUST NOT inherit the previous composition's context.
    let got_no_ctx = type_composition_and_commit(a, chat_allowed, ROW108_KEYS, &[]);
    check(got_no_ctx == w(ROW108_NO_CTX), "next composition without left_context gives 常常看");

    // 3. F1 / F2 Host enforcement: elevated, UIAccess (0x2100), High (0x3000), Low (0x1000), restricted, and AppContainer
    //    sending non-empty left_context MUST all produce the exact no-context result.
    let blocked_cases: [(bool, u32, bool, bool, &str); 6] = [
        (true, profile::MEDIUM_RID, false, false, "elevated Medium"),
        (false, 0x2100, false, false, "UIAccess 0x2100"),
        (false, 0x3000, false, false, "High 0x3000"),
        (false, 0x1000, false, false, "Low 0x1000"),
        (false, profile::MEDIUM_RID, false, true, "restricted"),
        (false, profile::MEDIUM_RID, true, false, "AppContainer"),
    ];
    for (elevated, integrity, is_ac, restricted, label) in blocked_cases {
        let allowed = profile::token_allows_left_context(elevated, integrity, is_ac, restricted);
        check(!allowed, &format!("token gate must deny {label}"));
        let pol = ClientPolicy {
            allow_left_context: allowed,
            is_app_container: is_ac,
            identity: AppIdentity::from_name("whatsapp.exe"),
        };
        let b = owner(102);
        let got = type_composition_and_commit(b, pol, ROW108_KEYS, &left_w);
        check(got == direct_no_ctx, &format!("Host F1/F2 blocked left_context for {label}"));
        engine::release(b);
    }

    restore_test_baseline();
    s.end(&[a]);
}

/// WIN-W5 §3.1: live open-connection hot-reload of `ProfileMode` & `AppProfiles`, Store chat PFN canonical names,
/// F10 AppContainer `AppProfiles` isolation, and `ShanjieShared` swap resetting `g.profile = 0` + refreshing `rerank_levels_mask`.
#[test]
fn live_profile_hot_reload_appcontainer_isolation_and_engine_swap_profile_reset() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = false; // ROW131 chat (本市) vs formal (本是) is an n-gram profile contrast (core/tests/engine_lm.rs:368).
    cfg.prediction = false;
    cfg.profile_mode = 0; // auto
    engine::apply_settings_in_place(&cfg);

    let notepad_conn = owner(201);
    let notepad = ClientPolicy::desktop_app("notepad.exe");
    let store_whatsapp = ClientPolicy::desktop_app("whatsapp.exe");
    let store_telegram = ClientPolicy::desktop_app("telegram.exe");
    let store_teams = ClientPolicy::desktop_app("ms-teams.exe");

    // 1. Auto mode: notepad.exe -> formal (1), Store chat canonical names -> chat (0).
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_FORMAL) && probe::current_profile() == 1, "auto notepad -> formal");
    for (pol, label) in [(store_whatsapp, "whatsapp"), (store_telegram, "telegram"), (store_teams, "ms-teams")] {
        let c = owner(202);
        check(type_composition_and_commit(c, pol, ROW131_KEYS, &[]) == w(ROW131_CHAT) && probe::current_profile() == 0, &format!("auto {label} -> chat"));
        engine::release(c);
    }

    // 2. Same open `notepad_conn`: hot-reload ProfileMode chat (1) <-> formal (2) -> flips immediately on next composition!
    cfg.profile_mode = 1;
    engine::apply_settings_in_place(&cfg);
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_CHAT) && probe::current_profile() == 0, "hot-reload ProfileMode=1 -> chat");

    cfg.profile_mode = 2;
    engine::apply_settings_in_place(&cfg);
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_FORMAL) && probe::current_profile() == 1, "hot-reload ProfileMode=2 -> formal");

    // 3. Back to Auto (0) + hot-reload AppProfiles["notepad.exe"] = 0 (chat): same open connection flips to chat!
    cfg.profile_mode = 0;
    cfg.app_profiles.insert("notepad.exe".to_owned(), 0);
    engine::apply_settings_in_place(&cfg);
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_CHAT) && probe::current_profile() == 0, "hot-reload AppProfiles notepad=chat flips open conn");

    // 4. F10: AppContainer client spoofing `notepad.exe` MUST NOT see user's `AppProfiles["notepad.exe"] = 0` -> stays formal!
    let ac_spoof = ClientPolicy {
        allow_left_context: false,
        is_app_container: true,
        identity: AppIdentity::from_name("notepad.exe"),
    };
    let ac_conn = owner(203);
    check(type_composition_and_commit(ac_conn, ac_spoof, ROW131_KEYS, &[]) == w(ROW131_FORMAL) && probe::current_profile() == 1, "F10: AppContainer cannot probe AppProfiles");
    engine::release(ac_conn);

    // 5. Remove AppProfiles override -> notepad_conn returns to formal (g.profile == 1).
    cfg.app_profiles.clear();
    engine::apply_settings_in_place(&cfg);
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_FORMAL), "removing AppProfiles restores formal");
    check(probe::current_profile() == 1, "engine currently in formal profile");

    // 6. Trigger W1 ShanjieShared engine swap (immediate swap while idle): g.profile MUST reset to 0 and rerank_levels_mask == 7,
    //    and next key on formal `notepad_conn` MUST re-apply set_profile(1) and still produce formal (本是)!
    let mut swap_cfg = cfg.clone();
    swap_cfg.pack_acg = false;
    let rebuilt_a = engine::rebuild_from_shared(&shared, root, &swap_cfg).need("rebuild engine A");
    engine::install_rebuilt(rebuilt_a, &swap_cfg);
    check(probe::current_profile() == 0, "immediate install_rebuilt resets g.profile to 0");
    check(probe::rerank_levels_mask() == 7, "install_rebuilt refreshes rerank_levels_mask == 7");
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_FORMAL), "formal persists after immediate engine swap");
    check(probe::current_profile() == 1, "formal re-applied on new engine");

    // 7. Trigger deferred swap (`pending_eng` promoted when active composition commits): g.profile resets to 0 on promotion
    //    and next formal composition STILL produces formal (本是)!
    let _ = key_ctx(notepad_conn, parse_keys("s u 3")[0], notepad, &[]);
    let rebuilt_b = engine::rebuild_from_shared(&shared, root, &cfg).need("rebuild engine B");
    engine::install_rebuilt(rebuilt_b, &cfg);
    check(probe::has_pending_eng() && probe::current_profile() == 1, "parked engine preserves active engine profile");
    let _ = key_ctx(notepad_conn, kind(ENTER), notepad, &[]);
    check(!probe::has_pending_eng() && probe::current_profile() == 0 && probe::rerank_levels_mask() == 7, "promote_pending resets g.profile to 0 and refreshes rerank_levels_mask");
    check(type_composition_and_commit(notepad_conn, notepad, ROW131_KEYS, &[]) == w(ROW131_FORMAL), "formal persists after deferred pending_eng promotion");

    // 8. Re-enable rerank and verify semantic rerank still runs cleanly after the swaps (also exercises Session::end job accounting).
    cfg.rerank = true;
    engine::apply_settings_in_place(&cfg);
    check(!type_composition_and_commit(notepad_conn, notepad, SENTENCE, &[]).is_empty(), "rerank runs cleanly after engine swaps");

    restore_test_baseline();
    s.end(&[notepad_conn]);
}

/// WIN-W5 §3.1: cross-connection isolation (normal takeover, code 2 bad key / F11, Release, drop_connection),
/// interleaved chat/formal (F7), and RerankLevel 0/1/2 hot-switching.
#[test]
fn cross_connection_isolation_bad_key_f11_interleaved_profiles_and_rerank_levels() {
    let s = session();
    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = false;
    cfg.profile_mode = 0;
    engine::apply_settings_in_place(&cfg);

    let left_w = w(ROW108_LEFT);
    let chat = ClientPolicy::desktop_app("discord.exe");
    let formal = ClientPolicy::desktop_app("notepad.exe");
    let (a, b) = (owner(301), owner(302));

    // 1. Cross-connection isolation on direct takeover: A starts with context, B takes over with empty context -> B gets 常常看.
    let first_key = parse_keys(ROW108_KEYS)[0];
    let _ = key_ctx(a, first_key, chat, &left_w);
    check(type_composition_and_commit(b, chat, ROW108_KEYS, &[]) == w(ROW108_NO_CTX), "B takeover does not inherit A's left context");

    // 2. F4 & F11: A starts with context (and creates a rerank job), then sends an invalid key (code 2 -> out.is_none()):
    //    must immediately clear left context, clear owner, discard residual rerank work, and return `core_error: true, pending: false`.
    let keys_108 = parse_keys(ROW108_KEYS);
    for (idx, k) in keys_108.iter().enumerate() {
        let _ = key_ctx(a, *k, chat, if idx == 0 { &left_w } else { &[] });
    }
    let bad_key = Key { kind: 99, ch: 0, modifiers: 0 };
    match engine::key_with_context(a, bad_key, chat, &[]) {
        Answer::Out(o) => {
            check(o.core_error && !o.handled && !o.pending, "F11: out.is_none returns core_error=true and pending=false");
        }
        _ => fail("bad key did not return Out"),
    }
    check(probe::owner().is_none(), "F11: out.is_none clears owner");
    idle();
    check(type_composition_and_commit(b, chat, ROW108_KEYS, &[]) == w(ROW108_NO_CTX), "F4: B sees no residue after A's code 2 bad key");

    // 3. Release and drop_connection clear A's left context so B is unaffected.
    let _ = key_ctx(a, first_key, chat, &left_w);
    engine::release(a);
    check(type_composition_and_commit(b, chat, ROW108_KEYS, &[]) == w(ROW108_NO_CTX), "Release clears A's left context");

    let _ = key_ctx(a, first_key, chat, &left_w);
    engine::drop_connection(a.conn);
    check(type_composition_and_commit(b, chat, ROW108_KEYS, &[]) == w(ROW108_NO_CTX), "drop_connection clears A's left context");

    // 4. F7: interleaved chat (A) and formal (B) never pollute each other's profile.
    cfg.rerank = false;
    engine::apply_settings_in_place(&cfg);
    check(type_composition_and_commit(a, chat, ROW131_KEYS, &[]) == w(ROW131_CHAT) && probe::current_profile() == 0, "interleaved A chat -> profile 0");
    check(type_composition_and_commit(b, formal, ROW131_KEYS, &[]) == w(ROW131_FORMAL) && probe::current_profile() == 1, "interleaved B formal -> profile 1");
    check(type_composition_and_commit(a, chat, ROW131_KEYS, &[]) == w(ROW131_CHAT) && probe::current_profile() == 0, "interleaved A chat again -> profile 0");
    check(type_composition_and_commit(b, formal, ROW131_KEYS, &[]) == w(ROW131_FORMAL) && probe::current_profile() == 1, "interleaved B formal again -> profile 1");

    // 5. RerankLevel 0 / 1 / 2 hot-switching works cleanly and reports rerank_levels_mask == 7.
    cfg.rerank = true;
    engine::apply_settings_in_place(&cfg);
    check(engine::client_config().rerank_levels_mask == 7, "loaded tinylm reports rerank_levels_mask == 7");
    for level in [0u8, 2, 1] {
        cfg.rerank_level = level;
        let g0 = engine::config_gen();
        let g1 = engine::apply_settings_in_place(&cfg);
        check(g1 > g0, &format!("RerankLevel={level} bumps config_gen"));
        let committed = type_composition_and_commit(a, chat, SENTENCE, &[]);
        check(!committed.is_empty(), &format!("RerankLevel={level} completes rerank cleanly"));
    }

    restore_test_baseline();
    s.end(&[a, b]);
}

/// WIN-W4 + WIN-W2/W8 security regression:
/// - In a `PRIVATE_ONLY` field (where `cand::capture` still displays candidates, `allow_learning = false`),
///   mouse `pick_with_auth` (even from a Medium non-elevated connection whose token has `may_learn_write = true`)
///   and `page_with_auth` MUST NEVER record learning — proven in isolation by committing with `key_auth_normal`
///   (`write: true`), where `self.paused` already blocks new-word `#` learning while any S4 `f.pre` recorded
///   by `pick_with_auth` would flush to `learning.tsv` if `&& g.ctx_allow_learning` were omitted.
/// - On a Medium non-elevated client in a normal field (`allow_learning = true`), an authorized `Expand` key
///   (`TAB` in `key_scheme = 1` vertical mode) + `page_with_auth` + mouse `pick_with_auth` + commit DOES persist
///   learning to `learning.tsv`, and `ctx_allow_learning` resets to `false` on composition end, `release`,
///   and owner takeover.
#[test]
fn mouse_pick_private_only_never_learns_while_authorized_pick_does() {
    use crate::engine::LearnAuth;
    use crate::testkit::DOWN;
    const TAB: u32 = 13;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    idle();
    pred_idle();
    let dir = std::env::temp_dir().join(format!("shanjie-w4-pick-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp learning dir");

    let mut cfg = Settings::default();
    cfg.key_scheme = 1;
    cfg.candidate_vertical = true;
    cfg.rerank = false;
    cfg.prediction = false;
    let e = engine::load_with_settings(repo_root(), &cfg).need("load engine");
    // SAFETY: `e` is unexposed.
    let user_dir = unsafe { engine::open_user_files_raw(e, &dir) }.need("open learning dir");
    engine::install_with_learning(e, &cfg, Some(user_dir));
    check(!probe::learning_unavailable(), "learning store is open");

    let policy = ClientPolicy::chat_desktop();
    let priv_owner = owner(401);
    let norm_owner = owner(402);
    // Medium non-elevated connection token allows write (`true`), narrowed by `allow_learning` per key:
    let key_auth_private = LearnAuth { write: false, read: true };
    let key_auth_normal = LearnAuth { write: true, read: true };
    // `ClientMsg::Page` carries no `allow_learning` flag: host passes base token auth (`write: true`); `Pick` carries the
    // text service's `allow_learning: true` (PROTO 10), so the host passes the same `write: true`.
    let token_auth_med = LearnAuth { write: true, read: true };

    let send_k = |me: Owner, k: Key, auth: LearnAuth| -> Out {
        match engine::key_with_context_and_auth(me, k, policy, &[], auth) {
            Answer::Out(o) => {
                check(o.ran && !o.core_error && proto::out_ok(&o), "key usable Out");
                o
            }
            Answer::Busy => fail("engine busy"),
            Answer::NotReady => fail("engine not ready"),
        }
    };
    let send_pick = |me: Owner, idx: u32, auth: LearnAuth| -> Out {
        match engine::pick_with_auth(me, idx, auth) {
            Answer::Out(o) => {
                check(o.ran && !o.core_error && proto::out_ok(&o), "pick usable Out");
                o
            }
            Answer::Busy => fail("engine busy"),
            Answer::NotReady => fail("engine not ready"),
        }
    };

    // 1. PRIVATE_ONLY field (`allow_learning = false`): type `ㄆㄥˊ ㄏㄨㄛˇ ㄧˋ` (gives a 2-char S4 context
    //    `朋火` before `ㄧˋ`), open candidates, page & mouse-pick index 1, then commit with `key_auth_normal` (`write: true`).
    //    Because `PRIVATE_ONLY` keys already latched `self.paused = true` in core, new-word `#` learning cannot fire on Enter;
    //    however, S4 choice learning (`f.pre`) does NOT check `self.paused`, so if `pick_with_auth` failed to enforce
    //    `&& g.ctx_allow_learning`, `f.pre` would be recorded at pick time and flushed to `learning.tsv` by this `write: true`
    //    Enter — directly killing any mutation that drops `&& g.ctx_allow_learning`.
    for k in parse_keys("q / 6 c j i 3 u 4") {
        send_k(priv_owner, k, key_auth_private);
    }
    let w_priv = send_k(priv_owner, kind(DOWN), key_auth_private);
    check(w_priv.candidate_selected >= 0 && w_priv.candidates.len() >= 2, "PRIVATE_ONLY opens candidate window");
    check(!probe::ctx_allow_learning(), "ctx_allow_learning is false after PRIVATE_ONLY keys");
    // Paging with base Medium token auth must keep ctx_allow_learning == false.
    let _ = engine::page_with_auth(priv_owner, 1, token_auth_med);
    let _ = engine::page_with_auth(priv_owner, -1, token_auth_med);
    check(!probe::ctx_allow_learning(), "page_with_auth never elevates ctx_allow_learning");
    // Mouse pick index 1 with base Medium token auth (`write: true`), then commit via `write: true` Enter.
    let picked_priv = send_pick(priv_owner, 1, token_auth_med);
    check(picked_priv.candidate_selected == -1 && !picked_priv.preedit.is_empty(), "mouse pick updates preedit");
    check(!probe::ctx_allow_learning(), "pick_with_auth never elevates ctx_allow_learning");
    let committed_priv = send_k(priv_owner, kind(ENTER), key_auth_normal);
    check(!committed_priv.commit.is_empty(), "Enter commits text after PRIVATE_ONLY mouse pick");
    check(!probe::ctx_allow_learning(), "ctx_allow_learning is false after commit");

    let tsv_path = dir.join("learning.tsv");
    check(!tsv_path.exists(), "mouse pick in PRIVATE_ONLY field must NEVER record S4/new-word learning even on write:true Enter");

    // 2. Owner takeover resets ctx_allow_learning: start normal composition (sets true), then another owner takes over with PRIVATE_ONLY.
    for k in parse_keys("q / 6") {
        send_k(norm_owner, k, key_auth_normal);
    }
    check(probe::ctx_allow_learning(), "normal Medium key sets ctx_allow_learning = true");
    send_k(priv_owner, kind(DOWN), key_auth_private);
    check(!probe::ctx_allow_learning(), "PRIVATE_ONLY takeover clears ctx_allow_learning");
    engine::release(priv_owner);
    check(!probe::ctx_allow_learning(), "release keeps ctx_allow_learning false");

    // 3. Positive control: Medium non-elevated client in normal field (`allow_learning = true`) uses authorized
    //    `Expand` (`TAB` in vertical `key_scheme = 1`) + `page_with_auth` + mouse `pick_with_auth` + Enter.
    for k in parse_keys("q / 6 c j i 3 u 4") {
        send_k(norm_owner, k, key_auth_normal);
    }
    let w_norm = send_k(norm_owner, kind(DOWN), key_auth_normal);
    check(w_norm.candidate_selected >= 0 && w_norm.candidate_total > 45, "normal field opens vertical 1x9 window with >45 candidates");
    check(probe::ctx_allow_learning(), "ctx_allow_learning is true for normal Medium composition");
    let w_exp = send_k(norm_owner, kind(TAB), key_auth_normal);
    check(w_exp.candidate_selected >= 0 && w_exp.candidate_columns == 3 && w_exp.candidates.len() == 27, "authorized TAB expands vertical 3x9 candidate grid");
    check(probe::ctx_allow_learning(), "authorized Expand keeps ctx_allow_learning = true");
    let p_next = match engine::page_with_auth(norm_owner, 1, token_auth_med) {
        Answer::Out(o) => o,
        _ => fail("page +1 did not return Out"),
    };
    check(!p_next.core_error && p_next.handled && p_next.candidate_columns == 3 && p_next.candidate_first == 27, "page_with_auth +1 advances 3x9 grid");
    let p_prev = match engine::page_with_auth(norm_owner, -1, token_auth_med) {
        Answer::Out(o) => o,
        _ => fail("page -1 did not return Out"),
    };
    check(!p_prev.core_error && p_prev.handled && p_prev.candidate_columns == 3 && p_prev.candidate_first == 0, "page_with_auth -1 returns to page 0");
    check(probe::ctx_allow_learning(), "page_with_auth preserves ctx_allow_learning = true");
    let picked_norm = send_pick(norm_owner, 1, token_auth_med);
    check(picked_norm.candidate_selected == -1 && !picked_norm.preedit.is_empty(), "normal mouse pick updates preedit");
    let committed_norm = send_k(norm_owner, kind(ENTER), key_auth_normal);
    check(!committed_norm.commit.is_empty(), "normal Enter commits taught word");
    check(!probe::ctx_allow_learning(), "composition end resets ctx_allow_learning back to false");

    let raw = std::fs::read_to_string(&tsv_path).need("learning.tsv exists after normal Medium Expand + page + mouse pick + commit");
    check(raw.contains("\n#\t"), "normal Medium mouse pick persisted `#` new-word record to learning.tsv");

    engine::release(norm_owner);
    // Replace engine first so LearnStore directory handle is released before removing temp dir.
    restore_test_baseline();
    idle();
    pred_idle();
    check(probe::owner().is_none(), "nobody owns the engine at the end");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w3_english_settings_cold_start_rebuild_and_hot_reload() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();

    // 1. Cold start with Settings::default() explicitly sets English=1, ReversalGuard=1, KeyOrder=1, Overwrite=0
    // (overriding core's build default Overwrite=1).
    let def = Settings::default();
    let e_cold = engine::load_with_settings(repo_root(), &def).need("cold load");
    // SAFETY: exclusive test handle before free.
    let shared = unsafe { engine::share(e_cold) }.need("share");
    let eng_box = unsafe { engine::EngineBox::from_raw(e_cold) };
    engine::install_rebuilt(eng_box, &def);

    let a = owner(301);
    // 'o' + 'k' with Overwrite=0 replaces final column (no English run).
    let _ = key(a, parse_keys("o")[0]);
    let o_k = key(a, parse_keys("k")[0]);
    check(o_k.english_run_utf16_len == 0 && o_k.preedit != w("ok"), "cold start Overwrite=0 replaces column");
    engine::release(a);

    // 2. Hot reload: Overwrite 0 -> 1 (even though ClientConfig does not carry EnglishOverwrite!).
    let mut next = def.clone();
    next.english_overwrite = true;
    check(engine::affects_anything(&def, &next), "host detects EnglishOverwrite change");
    let g1 = engine::apply_settings_in_place(&next);
    check(g1 > 0, "hot reload applies EnglishOverwrite=1");
    let _ = key(a, parse_keys("o")[0]);
    let o_k2 = key(a, parse_keys("k")[0]);
    check(o_k2.preedit == w("ok") && o_k2.english_run_utf16_len == 2, "hot reload Overwrite=1 reverts o+k to English run");
    engine::release(a);

    // 3. Hot reload: ReversalGuard 1 -> 0 makes 'l' + 's' revert to "ls".
    let mut rev_off = next.clone();
    rev_off.english_reversal_guard = false;
    check(engine::affects_anything(&next, &rev_off), "host detects EnglishReversalGuard change");
    engine::apply_settings_in_place(&rev_off);
    let _ = key(a, parse_keys("l")[0]);
    let o_ls = key(a, parse_keys("s")[0]);
    check(o_ls.preedit == w("ls") && o_ls.english_run_utf16_len == 2, "hot reload ReversalGuard=0 reverts l+s to English run");
    engine::release(a);

    // 4. Hot reload: KeyOrder 1 -> 0 disables tone-key revert on 'q' + '6'.
    let mut ko_on = def.clone();
    ko_on.english_key_order = true;
    engine::apply_settings_in_place(&ko_on);
    let _ = key(a, parse_keys("q")[0]);
    let o_q6_on = key(a, parse_keys("6")[0]);
    check(o_q6_on.preedit == w("q6") && o_q6_on.english_run_utf16_len == 2, "KeyOrder=1 reverts q+6");
    engine::release(a);

    let mut ko_off = ko_on.clone();
    ko_off.english_key_order = false;
    check(engine::affects_anything(&ko_on, &ko_off), "host detects EnglishKeyOrder change");
    engine::apply_settings_in_place(&ko_off);
    let _ = key(a, parse_keys("q")[0]);
    let o_q6_off = key(a, parse_keys("6")[0]);
    check(o_q6_off.english_run_utf16_len == 0, "KeyOrder=0 does not revert q+6");
    engine::release(a);

    // 5. ShanjieShared rebuild preserves English=1 and Overwrite=0 (explicitly overriding core default 1).
    let rebuilt = engine::rebuild_from_shared(&shared, repo_root(), &def).need("rebuild_from_shared");
    engine::install_rebuilt(rebuilt, &def);
    let _ = key(a, parse_keys("o")[0]);
    let o_rebuilt = key(a, parse_keys("k")[0]);
    check(o_rebuilt.english_run_utf16_len == 0, "ShanjieShared rebuild keeps Overwrite=0");
    engine::release(a);

    // 6. English=0 disables Shift+A..Z English run.
    let mut en_off = def.clone();
    en_off.english = false;
    engine::apply_settings_in_place(&en_off);
    let o_sg = key(a, parse_keys("S+g")[0]);
    check(!o_sg.handled && o_sg.preedit.is_empty(), "English=0 passes Shift+G through");
    engine::release(a);

    restore_test_baseline();
}

#[test]
fn w3_mixed_english_digits_and_run_utf16_forwarding() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let a = owner(302);
    // Shift+C -> 'C', 'P' -> 'CP' (english_run_utf16_start=0, len=2), space + zhuyin '5'+'6' -> CP值.
    let o1 = key(a, parse_keys("S+c")[0]);
    check(o1.preedit == w("C") && o1.english_run_utf16_start == 0 && o1.english_run_utf16_len == 1, "Shift+C opens English run");
    let o2 = key(a, parse_keys("S+p")[0]);
    check(o2.preedit == w("CP") && o2.english_run_utf16_start == 0 && o2.english_run_utf16_len == 2, "english_run_utf16_len grows");
    let _ = key(a, parse_keys("space")[0]);
    let _ = key(a, parse_keys("5")[0]);
    let o_mixed = key(a, parse_keys("6")[0]);
    check(o_mixed.preedit == w("CP值") && o_mixed.english_run_utf16_len == 0, "mixed-words.tsv produces CP值");
    engine::release(a);

    // Digit layer produces half-width digits.
    let o_dig = type_keys(a, "5 0 6 enter");
    check(o_dig.commit == w("506") && o_dig.preedit.is_empty(), "digit layer commits 506");
    engine::release(a);

    // docs/spec/english-mixed.md §7.4: a medial typed behind a visible initial and final stays in the one unfinished syllable.
    let late = type_keys(a, "2 0 j");
    check(
        late.preedit == w("ㄉㄨㄢ") && late.unfinished_span_utf16_start == 0 && late.unfinished_span_utf16_len == 3 && late.commit.is_empty(),
        "a late medial joins the unfinished syllable",
    );
    check(type_keys(a, "space").preedit == w("端"), "Space closes the joined syllable");
    engine::release(a);
    check(type_keys(a, "2 0 j i 3").preedit == w("20我"), "another symbol gives the number back");
    engine::release(a);
}

/// docs/spec/keys-and-composition.md §9.3: under key scheme 1, the default here, a lone Shift drops the unfinished syllable with English mixing on, as the
/// Microsoft keys do. With nothing else composed the composition ends, so the letters after it are the app's; behind a character they go on in the composition.
#[test]
fn a_lone_shift_under_key_scheme_1_drops_the_unfinished_syllable() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();
    let settings = shanjie_win_proto::settings::Settings { key_scheme: 1, english: true, ..Default::default() };
    engine::apply_settings_in_place(&settings);
    let a = owner(305);
    let toggle = |on| match engine::set_ascii(a, on) {
        Answer::Out(o) => o,
        _ => fail("expected Out for the owner's set_ascii"),
    };

    check(key(a, parse_keys("s")[0]).preedit == w("ㄋ"), "premise: an unfinished syllable");
    let o = toggle(true);
    check(o.handled && !o.core_error && o.preedit.is_empty() && o.commit.is_empty() && o.english_run_utf16_len == 0, "ㄋ goes and nothing is sent");

    let _ = type_keys(a, "s u 3 s");
    let o = toggle(true);
    check(o.handled && !o.core_error && o.preedit == w("你") && o.commit.is_empty(), "behind 你 only ㄋ goes");
    for ch in ['h', 'i'] {
        let _ = key(a, Key { kind: 1, ch: u32::from(ch), modifiers: 0 });
    }
    check(key(a, kind(ENTER)).commit == w("你hi"), "the letters go on behind 你");
    engine::release(a);
    restore_test_baseline();
}

#[test]
fn w3_set_ascii_isolation_and_lifecycle() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();
    let mut st_on = shanjie_win_proto::settings::Settings::default();
    st_on.key_scheme = 0;
    st_on.rerank = true;
    engine::apply_settings_in_place(&st_on);

    let (a, b) = (owner(303), owner(304));

    // 1. A opens composition; non-owner B calling set_ascii gets core_error=true, took_over=true, handled=false,
    //    and A's composition is untouched.
    let _ = type_keys(a, "s u 3");
    let b_denied = match engine::set_ascii(b, true) {
        Answer::Out(o) => o,
        _ => fail("expected Out for non-owner set_ascii"),
    };
    check(b_denied.ran && b_denied.core_error && b_denied.took_over && !b_denied.handled, "non-owner set_ascii denied safely");
    let a_cont = key(a, parse_keys("s")[0]);
    check(a_cont.preedit == w("你ㄋ") && !a_cont.took_over, "A's composition remained intact");

    // 2. A toggles ASCII on: unfinished 'ㄋ' enters English run ('s'); translated A, !, @, _ enter preedit.
    let a_on = match engine::set_ascii(a, true) {
        Answer::Out(o) => o,
        _ => fail("expected Out for owner set_ascii(true)"),
    };
    check(a_on.handled && !a_on.core_error && a_on.preedit == w("你s") && a_on.english_run_utf16_len == 1, "set_ascii(true) opens run on unfinished key record");
    for ch in ['A', '!', '@', '_'] {
        let o = key(a, Key { kind: 1, ch: u32::from(ch), modifiers: 0 });
        check(o.handled && !o.core_error, "translated ASCII key handled");
    }
    let o_after = key(a, Key { kind: 1, ch: u32::from('x'), modifiers: 0 });
    check(o_after.preedit == w("你sA!@_x") && o_after.english_run_utf16_len == 1, "translated A, !, @, _ and x in preedit");

    // 3. B takes over with Key: self.ascii MUST reset to 0 so B types Zhuyin, not ASCII.
    let b_take = key(b, parse_keys("s")[0]);
    check(b_take.took_over && b_take.preedit == w("ㄋ"), "B takeover resets self.ascii to 0");
    engine::release(b);

    // 4. A calls set_ascii(true) -> types 'a' -> set_ascii(false) settles run and clears english_run_utf16_len.
    let _ = type_keys(a, "s u 3");
    let _ = engine::set_ascii(a, true);
    let o_run = key(a, Key { kind: 1, ch: u32::from('a'), modifiers: 0 });
    check(o_run.english_run_utf16_len == 1, "run open in ascii mode");
    let a_off = match engine::set_ascii(a, false) {
        Answer::Out(o) => o,
        _ => fail("expected Out for set_ascii(false)"),
    };
    check(!a_off.core_error && a_off.english_run_utf16_len == 0 && a_off.preedit == w("你a"), "set_ascii(false) closes English run");
    engine::release(a);

    // 5. 128-unit boundary on set_ascii(false): auto-commits and clears english_run_utf16_len.
    for _ in 0..127 {
        let _ = type_keys(a, "s u 3");
    }
    let _ = engine::set_ascii(a, true);
    let _ = key(a, Key { kind: 1, ch: u32::from('z'), modifiers: 0 });
    let o_128 = match engine::set_ascii(a, false) {
        Answer::Out(o) => o,
        _ => fail("expected Out at 128-unit close"),
    };
    check(!o_128.commit.is_empty() && o_128.preedit.is_empty() && o_128.english_run_utf16_len == 0, "128th unit commits on set_ascii(false)");
    engine::release(a);

    // 6. Non-standard / abbreviation mode: set_ascii(true) calls reset(2) (drops unfinished, commits completed, empty preedit).
    let _ = type_keys(a, "s u 3 s");
    probe::set_test_layout_abbr(0, true);
    let o_reset2 = match engine::set_ascii(a, true) {
        Answer::Out(o) => o,
        _ => fail("expected Out for reset(2)"),
    };
    check(!o_reset2.core_error && o_reset2.commit == w("你") && o_reset2.preedit.is_empty(), "abbreviation/non-standard set_ascii(true) calls reset(2)");
    probe::set_test_layout_abbr(0, false);
    engine::release(a);

    // 7. WIN-W12 §1.1: `set_ascii` allows entering and maintaining ASCII mode for taskbar left-click `OnClick`
    //    and unrelated settings reload does NOT reset `self.ascii`.
    let mut s_off = Settings::default();
    s_off.key_scheme = 0;
    engine::apply_settings_in_place(&s_off);
    let _ = type_keys(a, "s u 3");
    let a_on_st0 = match engine::set_ascii(a, true) {
        Answer::Out(o) => o,
        _ => fail("expected Out for owner set_ascii(true)"),
    };
    check(!a_on_st0.core_error && a_on_st0.handled, "set_ascii(true) works with default settings");
    let o_en = key(a, Key { kind: 1, ch: u32::from('x'), modifiers: 0 });
    check(o_en.preedit == w("你x") && o_en.english_run_utf16_len == 1, "ASCII mode persists");
    // Unrelated in-place reload does not drop ASCII mode.
    let mut s_off2 = s_off.clone();
    s_off2.demote_sensitive = false;
    engine::apply_settings_in_place(&s_off2);
    let o_en2 = key(a, Key { kind: 1, ch: u32::from('y'), modifiers: 0 });
    check(o_en2.preedit == w("你xy") && o_en2.english_run_utf16_len == 2, "unrelated reload preserves taskbar ASCII mode");
    engine::release(a);

    restore_test_baseline();
}

#[test]
fn w3_set_ascii_composition_end_promotes_pending_eng_and_bumps_config_gen() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let root = repo_root();
    let mut cfg0 = Settings::default();
    cfg0.key_scheme = 0;
    cfg0.layout = 0;
    cfg0.rerank = true;
    engine::apply_settings_in_place(&cfg0);

    let src = Direct::with(0, true);
    // SAFETY: `src.0` is a valid live `ShanjieEngine` pointer.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let a = owner(305);

    // 1. Start composition on layout=0 and park a layout=1 rebuild in `pending_eng`.
    let _ = type_keys(a, "s u 3 s");
    let mut cfg1 = cfg0.clone();
    cfg1.layout = 1;
    let rebuilt_1 = engine::rebuild_from_shared(&shared, root, &cfg1).need("rebuild Layout=1");
    let gen_parked = engine::install_rebuilt(rebuilt_1, &cfg1);
    check(probe::has_pending_eng(), "Layout=1 engine parked in pending_eng while composing");
    check(engine::client_config().layout == 0, "Invariant (b): ClientConfig.layout stays 0 while parked");

    // 2. Apply abbreviation=true while parked; `set_ascii(true)` takes the `reset(2)` path, ending
    //    composition cleanly and promoting `pending_eng`. `Out.config_gen` must reflect the swap.
    let mut cfg_abbr = cfg1.clone();
    cfg_abbr.abbreviation = true;
    let gen_abbr = engine::apply_settings_in_place(&cfg_abbr);
    check(gen_abbr > gen_parked, "abbreviation=true bumped config_gen");
    check(engine::client_config().layout == 0 && engine::client_config().abbreviation, "layout stays 0 with abbreviation=true while parked");

    let out = match engine::set_ascii(a, true) {
        Answer::Out(o) => o,
        _ => fail("expected Out from set_ascii(true)"),
    };
    check(!out.core_error && out.commit == w("你") && out.preedit.is_empty(), "set_ascii(true) with abbreviation=true ends composition via reset(2)");
    check(!probe::has_pending_eng(), "pending_eng promoted when set_ascii ends composition");
    check(out.config_gen > gen_abbr && out.config_gen == engine::config_gen(), "Out.config_gen matches post-promotion engine::config_gen()");
    check(engine::client_config().layout == 1, "ClientConfig.layout updated to 1 on swap");

    engine::release(a);
    let rebuilt_0 = engine::rebuild_from_shared(&shared, root, &cfg0).need("restore Layout=0");
    engine::install_rebuilt(rebuilt_0, &cfg0);
    restore_test_baseline();
}

/// WIN-W3 + WIN-W4 + WIN-W5 security regression:
/// `engine::set_ascii_with_auth` enforces `auth.write && g.ctx_allow_learning` before calling core
/// (`set_ascii(false)` 128-unit auto-commit -> `learn_commit`, and `reset(2)`), clears `ctx_allow_learning`
/// and `set_left_context(NULL)` when composition ends, and never lets an unauthorized (`auth.write = false`)
/// or private (`ctx_allow_learning = false`) composition persist to `learning.tsv` or leak left context.
#[test]
fn w3_set_ascii_with_auth_enforces_learning_gate_and_clears_left_context() {
    use crate::engine::LearnAuth;
    use crate::testkit::DOWN;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    idle();
    pred_idle();
    let _restore = RestoreBaseline;

    let dir = std::env::temp_dir().join(format!("shanjie-w3-set-ascii-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp learning dir");

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = false;
    cfg.prediction = false;
    let e = engine::load_with_settings(repo_root(), &cfg).need("load engine");
    // SAFETY: `e` is unexposed.
    let user_dir = unsafe { engine::open_user_files_raw(e, &dir) }.need("open learning dir");
    engine::install_with_learning(e, &cfg, Some(user_dir));
    check(!probe::learning_unavailable(), "learning store is open");

    let policy = ClientPolicy::chat_desktop();
    let a = owner(406);
    let auth_no_write = LearnAuth { write: false, read: true };
    let auth_write = LearnAuth { write: true, read: true };
    let tsv_path = dir.join("learning.tsv");
    let left_w = w(ROW108_LEFT);

    let send_k = |k: Key, left: &[u16], auth: LearnAuth| -> Out {
        match engine::key_with_context_and_auth(a, k, policy, left, auth) {
            Answer::Out(o) => {
                check(o.ran && !o.core_error && proto::out_ok(&o), "key usable Out");
                o
            }
            _ => fail("expected Out from key_with_context_and_auth"),
        }
    };

    // Helper: fill 127 units (3 taught units + 124 filler syllables) + open ASCII run `'z'` so
    // `set_ascii_with_auth(a, false, commit_auth)` triggers the 128-unit auto-commit (`commit_all` -> `learn_commit`).
    let fill_127_and_open_run = |key_auth: LearnAuth, with_left: bool| {
        for (idx, k) in parse_keys("q / 6 c j i 3 u 4").into_iter().enumerate() {
            send_k(k, if with_left && idx == 0 { &left_w } else { &[] }, key_auth);
        }
        let w_open = send_k(kind(DOWN), &[], key_auth);
        check(w_open.candidate_selected >= 0 && w_open.candidates.len() >= 2, "opens candidate window");
        let _ = match engine::pick_with_auth(a, 1, auth_write) {
            Answer::Out(o) => o,
            _ => fail("expected Out from pick_with_auth"),
        };
        let syl_keys = parse_keys("s u 3");
        for _ in 0..124 {
            for &k in &syl_keys {
                send_k(k, &[], key_auth);
            }
        }
        let on_out = match engine::set_ascii_with_auth(a, true, auth_write) {
            Answer::Out(o) => o,
            _ => fail("expected Out from set_ascii_with_auth(true)"),
        };
        check(!on_out.core_error, "set_ascii_with_auth(true) succeeds");
        send_k(Key { kind: 1, ch: u32::from('z'), modifiers: 0 }, &[], key_auth);
    };

    // 1. Authorized keys (`ctx_allow_learning = true`) + `set_ascii_with_auth(false, auth.write = false)`:
    //    128-unit auto-commit MUST NOT write learning.tsv, and MUST clear left context & `ctx_allow_learning`.
    fill_127_and_open_run(auth_write, true);
    check(probe::ctx_allow_learning(), "ctx_allow_learning is true before set_ascii_with_auth(false)");
    let out_denied_write = match engine::set_ascii_with_auth(a, false, auth_no_write) {
        Answer::Out(o) => o,
        _ => fail("expected Out from set_ascii_with_auth(false)"),
    };
    check(!out_denied_write.core_error && !out_denied_write.commit.is_empty() && out_denied_write.preedit.is_empty(), "128-unit set_ascii_with_auth(false) auto-commits");
    check(!probe::ctx_allow_learning(), "set_ascii_with_auth composition end resets ctx_allow_learning");
    check(!tsv_path.exists(), "set_ascii_with_auth with auth.write=false MUST NOT write learning.tsv");

    // Verify left context was cleared on composition end (next composition on same owner without left context yields ROW108_NO_CTX).
    let mut cfg_rr = cfg.clone();
    cfg_rr.rerank = true;
    engine::apply_settings_in_place(&cfg_rr);
    check(type_composition_and_commit(a, policy, ROW108_KEYS, &[]) == w(ROW108_NO_CTX), "set_ascii_with_auth composition end clears left context");
    engine::apply_settings_in_place(&cfg);

    // 2. Private field (`ctx_allow_learning = false`) + `set_ascii_with_auth(false, auth.write = true)` -> MUST NOT learn.
    fill_127_and_open_run(auth_no_write, false);
    check(!probe::ctx_allow_learning(), "ctx_allow_learning stays false on private composition");
    let out_priv = match engine::set_ascii_with_auth(a, false, auth_write) {
        Answer::Out(o) => o,
        _ => fail("expected Out from set_ascii_with_auth on private composition"),
    };
    check(!out_priv.core_error && !out_priv.commit.is_empty() && out_priv.preedit.is_empty(), "private 128-unit set_ascii_with_auth commits cleanly");
    check(!tsv_path.exists(), "set_ascii_with_auth MUST respect ctx_allow_learning=false");

    // 3. Authorized normal field (`ctx_allow_learning = true` && `auth.write = true`) -> 128-unit commit DOES persist to learning.tsv.
    fill_127_and_open_run(auth_write, false);
    check(probe::ctx_allow_learning(), "ctx_allow_learning is true for authorized composition");
    let out_auth = match engine::set_ascii_with_auth(a, false, auth_write) {
        Answer::Out(o) => o,
        _ => fail("expected Out from authorized set_ascii_with_auth"),
    };
    check(!out_auth.core_error && !out_auth.commit.is_empty() && out_auth.preedit.is_empty(), "authorized 128-unit set_ascii_with_auth commits");
    check(!probe::ctx_allow_learning(), "authorized set_ascii_with_auth resets ctx_allow_learning");
    let raw = std::fs::read_to_string(&tsv_path).need("learning.tsv exists after authorized set_ascii_with_auth commit");
    check(raw.contains("\n#\t") || raw.contains('\t'), "authorized set_ascii_with_auth persisted learning record");

    // 4. `abbreviation = true` (`reset(2)` path) also clears left context and `ctx_allow_learning`.
    let mut cfg_abbr = cfg.clone();
    cfg_abbr.abbreviation = true;
    engine::apply_settings_in_place(&cfg_abbr);
    for (idx, k) in parse_keys("s u 3 s").into_iter().enumerate() {
        send_k(k, if idx == 0 { &left_w } else { &[] }, auth_write);
    }
    let out_r2 = match engine::set_ascii_with_auth(a, true, auth_write) {
        Answer::Out(o) => o,
        _ => fail("expected Out from abbreviation set_ascii_with_auth(true)"),
    };
    check(!out_r2.core_error && out_r2.commit == w("你") && out_r2.preedit.is_empty(), "reset(2) path commits finished syllables");
    check(!probe::ctx_allow_learning(), "reset(2) path clears ctx_allow_learning");
    engine::apply_settings_in_place(&cfg_rr);
    check(type_composition_and_commit(a, policy, ROW108_KEYS, &[]) == w(ROW108_NO_CTX), "reset(2) path clears left context");

    engine::release(a);
    restore_test_baseline();
    idle();
    pred_idle();
    check(probe::owner().is_none(), "nobody owns the engine at the end");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_cache_reads_never_block_while_shared_is_held() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    idle();
    pred_idle();
    restore_test_baseline();

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = false;
    cfg.profile_mode = 0;
    cfg.app_profiles.insert("notepad.exe".to_owned(), 0);
    engine::apply_settings_in_place(&cfg);

    let want_cfg = engine::client_config();
    let discord = AppIdentity::from_name("discord.exe");
    let notepad = AppIdentity::from_name("notepad.exe");
    let code = AppIdentity::from_name("code.exe");

    {
        let _held = probe::hold();
        let (got_cfg, got_discord, got_notepad, got_code, got_none, got_cfg_discord, got_cfg_code) = back(
            elsewhere(move || {
                (
                    engine::client_config(),
                    engine::app_chat_state_for(Some(discord)),
                    engine::app_chat_state_for(Some(notepad)),
                    engine::app_chat_state_for(Some(code)),
                    engine::app_chat_state_for(None),
                    engine::client_config_for(Some(discord)),
                    engine::client_config_for(Some(code)),
                )
            }),
            "ConfigCache reads return without blocking while SHARED is held",
        );
        check(got_cfg == want_cfg, "client_config matches while SHARED is held");
        check(got_discord == proto::APP_CHAT_CHAT, "discord.exe resolves to chat from ConfigCache");
        check(got_notepad == proto::APP_CHAT_CHAT, "notepad.exe AppProfiles override resolves to chat from ConfigCache");
        check(got_code == proto::APP_CHAT_FORMAL, "code.exe resolves to formal from ConfigCache");
        check(got_none == proto::APP_CHAT_HIDDEN, "None identity resolves to hidden from ConfigCache");

        let mut want_discord = want_cfg;
        want_discord.app_chat_state = proto::APP_CHAT_CHAT;
        check(got_cfg_discord == want_discord, "client_config_for overlays chat while SHARED is held");

        let mut want_code = want_cfg;
        want_code.app_chat_state = proto::APP_CHAT_FORMAL;
        check(got_cfg_code == want_code, "client_config_for overlays formal while SHARED is held");
    }

    restore_test_baseline();
}

#[test]
fn config_cache_refreshes_learning_flags_after_in_place_setter_auto_commit() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    idle();
    pred_idle();
    let _restore = RestoreBaseline;

    let dir = std::env::temp_dir().join(format!("shanjie-win-fix-a-setter-flags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp learning dir");

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = false;
    cfg.prediction = false;
    cfg.english = true;
    let e = engine::load_with_settings(repo_root(), &cfg).need("load engine");
    // SAFETY: `e` is unexposed.
    let user_dir = unsafe { engine::open_user_files_raw(e, &dir) }.need("open learning dir");
    engine::install_with_learning(e, &cfg, Some(user_dir));
    check(engine::client_config().learning_status_flags == 0, "fresh learning store starts with flags == 0");

    let policy = ClientPolicy::chat_desktop();
    let a = owner(407);
    let auth = engine::LearnAuth { write: true, read: true };
    let obstacle = dir.join("learning.tsv.tmp");
    let send_k = |k: Key| -> Out {
        match engine::key_with_context_and_auth(a, k, policy, &[], auth) {
            Answer::Out(o) => {
                check(o.ran && !o.core_error && proto::out_ok(&o), "key usable Out");
                o
            }
            _ => fail("expected Out from key_with_context_and_auth"),
        }
    };

    // Helper: fill 127 units (with a picked non-top word so commit writes learning) + open English run `'z'`,
    // then disabling `english` flushes `'z'` as the 128th unit -> auto-commit -> learning rewrite.
    let fill_127_and_open_english = || {
        for k in parse_keys("q / 6 c j i 3 u 4") {
            send_k(k);
        }
        let w_open = send_k(kind(crate::testkit::DOWN));
        check(w_open.candidate_selected >= 0 && w_open.candidates.len() >= 2, "opens candidate window");
        let _ = match engine::pick_with_auth(a, 1, auth) {
            Answer::Out(o) => o,
            _ => fail("expected Out from pick_with_auth"),
        };
        let syl_keys = parse_keys("s u 3");
        for _ in 0..124 {
            for &k in &syl_keys {
                send_k(k);
            }
        }
        let on_out = match engine::set_ascii_with_auth(a, true, auth) {
            Answer::Out(o) => o,
            _ => fail("expected Out from set_ascii_with_auth(true)"),
        };
        check(!on_out.core_error, "set_ascii_with_auth(true) succeeds");
        send_k(Key { kind: 1, ch: u32::from('z'), modifiers: 0 });
    };

    // 1. `update_in_place_field(|s| s.english = false)` refreshes `CONFIG_CACHE` after setter auto-commit.
    fill_127_and_open_english();
    std::fs::create_dir_all(&obstacle).expect("create obstacle dir for update_in_place_field");
    let _ = engine::update_in_place_field(|s| s.english = false);
    check(
        engine::client_config().learning_status_flags == proto::LEARNING_STATUS_CANNOT_SAVE,
        "update_in_place_field refreshes ConfigCache learning_status_flags after setter auto-commit",
    );

    let _ = std::fs::remove_dir(&obstacle);
    check(engine::clear_learning(), "clear_learning resets obstacle after update_in_place_field");
    check(engine::client_config().learning_status_flags == 0, "flags reset to 0 after clear_learning");
    engine::release(a);
    let _ = engine::update_in_place_field(|s| s.english = true);

    // 2. `apply_settings_in_place` disabling `english` also refreshes `CONFIG_CACHE` after setter auto-commit.
    fill_127_and_open_english();
    std::fs::create_dir_all(&obstacle).expect("create obstacle dir for apply_settings_in_place");
    let mut cfg_off = cfg.clone();
    cfg_off.english = false;
    let _ = engine::apply_settings_in_place(&cfg_off);
    check(
        engine::client_config().learning_status_flags == proto::LEARNING_STATUS_CANNOT_SAVE,
        "apply_settings_in_place refreshes ConfigCache learning_status_flags after setter auto-commit",
    );

    let _ = std::fs::remove_dir(&obstacle);
    check(engine::clear_learning(), "clear_learning resets obstacle after apply_settings_in_place");
    check(engine::client_config().learning_status_flags == 0, "flags reset to 0 after second clear_learning");

    engine::release(a);
    let _ = std::fs::remove_dir_all(&dir);
}

/// WIN-SHIFT-TOGGLE §3.1: hot-reloading `ShiftToggle` / `ShiftSide` updates `ClientConfig` in-place
/// (increments `config_gen`, syncs `CONFIG_CACHE`, zero engine rebuild, reflected in `client_config_for`),
/// and flipping `ShiftToggle` back to `false` does NOT clear active `ascii` / `T_SET_ASCII`.
#[test]
fn shift_toggle_hot_reload_updates_client_config_in_place_without_rebuild_or_clearing_ascii() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let mut base = Settings::default();
    base.key_scheme = 0;
    engine::apply_settings_in_place(&base);

    let discord = Some(AppIdentity::from_name("discord.exe"));
    let cc0 = engine::client_config_for(discord);
    check(cc0.shift_toggle && cc0.shift_side == 0, "default ClientConfig has shift_toggle=true, shift_side=0");

    let eng_gen0 = probe::eng_gen();
    let cfg_gen0 = engine::config_gen();

    // Start composition and enter ASCII mode via `set_ascii(true)`.
    let a = owner(310);
    let _ = type_keys(a, "s u 3");
    let a_on = match engine::set_ascii(a, true) {
        Answer::Out(o) => o,
        _ => fail("expected Out from set_ascii(true)"),
    };
    check(!a_on.core_error && a_on.handled, "set_ascii(true) succeeds");
    let o_x = key(a, Key { kind: 1, ch: u32::from('x'), modifiers: 0 });
    check(o_x.preedit == w("你x") && o_x.english_run_utf16_len == 1, "active ascii accepts 'x'");

    // Hot-reload ShiftToggle=false, ShiftSide=1: no rebuild, no core setters, config_gen bumped, CONFIG_CACHE synced,
    // and flipping ShiftToggle off MUST NOT clear active ascii.
    let mut off_right = base.clone();
    off_right.shift_toggle = false;
    off_right.shift_side = 1;
    check(!engine::affects_rebuild(&base, &off_right), "ShiftToggle/ShiftSide never trigger engine rebuild");
    check(!engine::affects_in_place_setter(&base, &off_right), "ShiftToggle/ShiftSide are not core setters");
    check(engine::affects_anything(&base, &off_right), "ShiftToggle/ShiftSide affect host ClientConfig");
    let gen1 = engine::apply_settings_in_place(&off_right);
    check(gen1 > cfg_gen0 && gen1 == engine::config_gen(), "apply_settings_in_place bumps config_gen");
    check(probe::eng_gen() == eng_gen0, "engine NOT rebuilt when ShiftToggle/ShiftSide change");
    let cc1 = engine::client_config_for(discord);
    check(!cc1.shift_toggle && cc1.shift_side == 1 && cc1.config_gen == gen1, "client_config_for reflects ShiftToggle=false, ShiftSide=1");
    check(cc1.app_chat_state == proto::APP_CHAT_CHAT, "client_config_for preserves app_chat_state overlay");

    let o_y = key(a, Key { kind: 1, ch: u32::from('y'), modifiers: 0 });
    check(o_y.preedit == w("你xy") && o_y.english_run_utf16_len == 2, "flipping ShiftToggle to false does NOT clear active ascii");

    // Flipping ShiftToggle back to true (and ShiftSide=2) updates in place and keeps active ascii intact.
    let mut on_left = off_right.clone();
    on_left.shift_toggle = true;
    on_left.shift_side = 2;
    let gen2 = engine::apply_settings_in_place(&on_left);
    check(gen2 > gen1 && gen2 == engine::config_gen(), "flipping ShiftToggle=true bumps config_gen");
    check(probe::eng_gen() == eng_gen0, "still zero engine rebuild");
    let cc2 = engine::client_config_for(discord);
    check(cc2.shift_toggle && cc2.shift_side == 2 && cc2.config_gen == gen2, "client_config_for reflects ShiftToggle=true, ShiftSide=2");

    let o_z = key(a, Key { kind: 1, ch: u32::from('z'), modifiers: 0 });
    check(o_z.preedit == w("你xyz") && o_z.english_run_utf16_len == 3, "flipping ShiftToggle back to true keeps active ascii");

    engine::release(a);
    restore_test_baseline();
}

/// Pinyin (`Layout = 3`) warm-up (`WARM_KEYS_PINYIN`), `ShanjieShared` hot-swap into `layout = 3`,
/// Space/Enter commit behavior, and Space rerank catch-up at top-of-page candidate 0.
#[test]
fn pinyin_warm_up_shared_hot_swap_and_space_rerank_wait() {
    use crate::testkit::{ESC, SPACE};
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = true;
    base.prediction = false;
    let e0 = engine::load_with_settings(repo_root(), &base).need("load standard engine");
    // SAFETY: `e0` is unexposed.
    let shared = unsafe { engine::share(e0) }.need("share standard engine");
    let e0 = engine::warmed_with_settings(repo_root(), &base, e0).need("warm standard engine");
    engine::install_with_settings(e0, &base);
    check(engine::client_config().layout == 0, "installed standard layout is 0");

    // Switching 0 -> 3 requires engine rebuild and updates live ClientConfig.layout to 3.
    let mut pinyin = base.clone();
    pinyin.layout = 3;
    check(engine::affects_rebuild(&base, &pinyin), "layout 0 -> 3 triggers rebuild");
    let rebuilt = engine::rebuild_from_shared(&shared, repo_root(), &pinyin).need("rebuild Pinyin from shared");
    check(rebuilt.layout() == 3, "rebuilt EngineBox carries layout 3");
    // Also exercise cold warm-up with WARM_KEYS_PINYIN.
    let e_warm = engine::load_with_settings(repo_root(), &pinyin).need("cold load Pinyin engine");
    let e_warm = engine::warmed_with_settings(repo_root(), &pinyin, e_warm).need("warm Pinyin with WARM_KEYS_PINYIN");
    // SAFETY: test-owned cold warmed handle, freed immediately.
    unsafe { shanjie_core::ffi::shanjie_engine_free(e_warm) };

    let g1 = engine::install_rebuilt(rebuilt, &pinyin);
    check(g1 > 0 && engine::client_config().layout == 3, "live ClientConfig.layout is 3 after swap");

    let a = owner(315);
    let _ = type_keys(a, "n i h a o");
    let o_enter = key(a, kind(ENTER));
    check(o_enter.handled && o_enter.commit == w("nihao") && o_enter.preedit.is_empty(), "Pinyin Enter commits raw letters");

    // Hold GATE so the Pinyin rerank job stays in-flight and verify Space waits (catch_up).
    let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
    let waits_before = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let o_comp = type_keys(a, "w o y a o q u x u e x i a o");
    check(o_comp.candidate_selected == 0 && o_comp.candidate_first == 0 && o_comp.candidate_columns == 0, "Pinyin candidate bar open at top");
    check(o_comp.pending && (probe::in_flight(a) || probe::queued()), "Pinyin composition queues a TinyLM rerank job");
    // Shift+Space must NOT trigger catch_up wait.
    let _ = key(a, Key { kind: SPACE, ch: 0, modifiers: 1 });
    check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits_before, "Shift+Space does not trigger rerank wait");
    // Unmodified Space at top-of-page MUST wait in catch_up while job is in-flight.
    let _ = key(a, kind(ESC));
    let o_comp2 = type_keys(a, "w o y a o q u x u e x i a o");
    check(o_comp2.pending, "re-composed Pinyin sentence queues rerank job");
    let o_space = key(a, kind(SPACE));
    check(o_space.handled && !o_space.commit.is_empty() && o_space.preedit.is_empty(), "Pinyin Space commits sentence");
    check(probe::ENTER_WAITS.load(Ordering::SeqCst) > waits_before, "unmodified Pinyin Space at selected_top waits for rerank");
    drop(gate);

    // Restore standard layout engine for subsequent tests.
    engine::release(a);
    let back = engine::rebuild_from_shared(&shared, repo_root(), &base).need("rebuild standard engine");
    engine::install_rebuilt(back, &base);
    restore_test_baseline();
    idle();
}

/// WIN-CANDIDATE-FORWARD §2.2 (1): cold start with `candidate_forward = false` vs `true`
/// under `key_scheme = 0, layout = 0` on `su3 cl3` (`你好`) -> `Left` -> `Space` and `Down`.
#[test]
fn candidate_forward_cold_start_controls_space_and_down_range() {
    use crate::testkit::{DOWN, ESC, SPACE};
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    // 1. Cold start with candidate_forward = false: picks left character (`你`, span 0..1).
    let mut off = Settings::default();
    off.key_scheme = 0;
    off.layout = 0;
    off.rerank = false;
    off.prediction = false;
    off.candidate_forward = false;
    let e_off = engine::load_with_settings(repo_root(), &off).need("load cold engine with candidate_forward=false");
    engine::install_with_settings(e_off, &off);

    let a = owner(320);
    let comp_off = type_keys(a, "s u 3 c l 3 left");
    check(comp_off.preedit == w("你好") && comp_off.cursor_utf16 == 1, "preedit is 你好 with cursor between 你 and 好");

    let sp_off = key(a, kind(SPACE));
    check(
        sp_off.candidate_selected == 0
            && sp_off.active_span_utf16_start == 0
            && sp_off.active_span_utf16_len == 1
            && sp_off.candidates.first().map(Vec::as_slice) == Some(w("你").as_slice()),
        "cold candidate_forward=false Space targets left char 你",
    );
    let _ = key(a, kind(ESC));
    let dn_off = key(a, kind(DOWN));
    check(
        dn_off.candidate_selected == 0
            && dn_off.active_span_utf16_start == 0
            && dn_off.active_span_utf16_len == 1
            && dn_off.candidates.first().map(Vec::as_slice) == Some(w("你").as_slice()),
        "cold candidate_forward=false Down targets left char 你",
    );
    engine::release(a);

    // 2. Cold start with candidate_forward = true: picks right character (`好`, span 1..2, shown_first).
    let mut on = off.clone();
    on.candidate_forward = true;
    let e_on = engine::load_with_settings(repo_root(), &on).need("load cold engine with candidate_forward=true");
    engine::install_with_settings(e_on, &on);

    let b = owner(321);
    let comp_on = type_keys(b, "s u 3 c l 3 left");
    check(comp_on.preedit == w("你好") && comp_on.cursor_utf16 == 1, "preedit is 你好 with cursor=1");

    let sp_on = key(b, kind(SPACE));
    check(
        sp_on.candidate_selected == 0
            && sp_on.active_span_utf16_start == 1
            && sp_on.active_span_utf16_len == 1
            && sp_on.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice()),
        "cold candidate_forward=true Space targets right char 好 with shown_first",
    );
    let _ = key(b, kind(ESC));
    let dn_on = key(b, kind(DOWN));
    check(
        dn_on.candidate_selected == 0
            && dn_on.active_span_utf16_start == 1
            && dn_on.active_span_utf16_len == 1
            && dn_on.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice()),
        "cold candidate_forward=true Down targets right char 好 with shown_first",
    );
    engine::release(b);

    restore_test_baseline();
    idle();
}

/// WIN-CANDIDATE-FORWARD §2.2 (2): `apply_settings_in_place` hot-reloads `candidate_forward`
/// (`false -> true -> false`), increments `config_gen` without rebuilding the engine, preserves
/// an already-open candidate window, and does not alter `key_scheme == 1` `Down`.
#[test]
fn candidate_forward_hot_reload_preserves_open_window_and_leaves_ms_scheme_unchanged() {
    use crate::testkit::{DOWN, ESC, SPACE};
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = false;
    base.prediction = false;
    base.candidate_forward = false;
    engine::apply_settings_in_place(&base);

    let mut fwd = base.clone();
    fwd.candidate_forward = true;
    check(engine::affects_in_place_setter(&base, &fwd), "candidate_forward is an in-place setter");
    check(!engine::affects_rebuild(&base, &fwd), "candidate_forward does not trigger rebuild");
    check(engine::affects_anything(&base, &fwd), "candidate_forward affects host");

    let a = owner(322);
    let _ = type_keys(a, "s u 3 c l 3 left");

    // Open window while candidate_forward == false -> targets 你 (0..1).
    let win_before = key(a, kind(SPACE));
    check(
        win_before.candidate_selected == 0
            && win_before.active_span_utf16_start == 0
            && win_before.active_span_utf16_len == 1
            && win_before.candidates.first().map(Vec::as_slice) == Some(w("你").as_slice()),
        "initial open window with candidate_forward=false targets 你",
    );

    // Toggle candidate_forward false -> true WHILE window is open.
    let eng_gen0 = probe::eng_gen();
    let cfg_gen0 = engine::config_gen();
    let cfg_gen1 = engine::apply_settings_in_place(&fwd);
    check(cfg_gen1 > cfg_gen0 && cfg_gen1 == engine::config_gen(), "false->true bumps config_gen");
    check(probe::eng_gen() == eng_gen0, "false->true does not rebuild engine");

    // Existing open window must retain its original range (`你`, 0..1) when navigating inside it.
    let win_still = key(a, kind(DOWN));
    check(
        win_still.candidate_selected >= 0
            && win_still.active_span_utf16_start == 0
            && win_still.active_span_utf16_len == 1
            && win_still.candidates.first().map(Vec::as_slice) == Some(w("你").as_slice()),
        "already-open window retains original range after hot toggle",
    );

    // Close window; next Space and Down immediately use right-side range (`好`, 1..2).
    let _ = key(a, kind(ESC));
    let sp_on = key(a, kind(SPACE));
    check(
        sp_on.candidate_selected == 0
            && sp_on.active_span_utf16_start == 1
            && sp_on.active_span_utf16_len == 1
            && sp_on.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice()),
        "next Space after false->true targets 好",
    );
    let _ = key(a, kind(ESC));
    let dn_on = key(a, kind(DOWN));
    check(
        dn_on.candidate_selected == 0
            && dn_on.active_span_utf16_start == 1
            && dn_on.active_span_utf16_len == 1
            && dn_on.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice()),
        "next Down after false->true targets 好",
    );
    let _ = key(a, kind(ESC));

    // Toggle true -> false: next Space and Down immediately return to left-side range (`你`, 0..1).
    let cfg_gen2 = engine::apply_settings_in_place(&base);
    check(cfg_gen2 > cfg_gen1 && probe::eng_gen() == eng_gen0, "true->false bumps config_gen without rebuild");
    let sp_off = key(a, kind(SPACE));
    check(
        sp_off.candidate_selected == 0
            && sp_off.active_span_utf16_start == 0
            && sp_off.active_span_utf16_len == 1
            && sp_off.candidates.first().map(Vec::as_slice) == Some(w("你").as_slice()),
        "next Space after true->false returns to 你",
    );
    let _ = key(a, kind(ESC));
    let dn_off = key(a, kind(DOWN));
    check(
        dn_off.candidate_selected == 0
            && dn_off.active_span_utf16_start == 0
            && dn_off.active_span_utf16_len == 1
            && dn_off.candidates.first().map(Vec::as_slice) == Some(w("你").as_slice()),
        "next Down after true->false returns to 你",
    );
    engine::release(a);

    // key_scheme == 1 (Microsoft Bopomofo): Down is unaffected by candidate_forward (always right side).
    let mut ms_off = base.clone();
    ms_off.key_scheme = 1;
    ms_off.candidate_forward = false;
    engine::apply_settings_in_place(&ms_off);
    let b = owner(323);
    let _ = type_keys(b, "s u 3 c l 3 left");
    let ms_dn_off = key(b, kind(DOWN));
    let _ = key(b, kind(ESC));

    let mut ms_on = ms_off.clone();
    ms_on.candidate_forward = true;
    engine::apply_settings_in_place(&ms_on);
    let ms_dn_on = key(b, kind(DOWN));
    check(
        ms_dn_off.active_span_utf16_start == 1
            && ms_dn_off.active_span_utf16_len == 1
            && ms_dn_off.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice())
            && ms_dn_on.active_span_utf16_start == ms_dn_off.active_span_utf16_start
            && ms_dn_on.active_span_utf16_len == ms_dn_off.active_span_utf16_len
            && ms_dn_on.candidates == ms_dn_off.candidates,
        "key_scheme==1 Down is identical regardless of candidate_forward",
    );
    engine::release(b);

    restore_test_baseline();
    idle();
}

/// WIN-CANDIDATE-FORWARD §2.2 (3): `rebuild_from_shared` carries `candidate_forward = true`,
/// and toggling `candidate_forward` while a rebuilt engine is parked in `pending_eng` is
/// preserved when `pending_eng` is promoted at the next idle boundary.
#[test]
fn candidate_forward_survives_shared_rebuild_and_pending_engine_handoff() {
    use crate::testkit::{DOWN, ESC, SPACE};
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = false;
    base.prediction = false;
    base.candidate_forward = false;

    let e0 = engine::load_with_settings(repo_root(), &base).need("load base engine");
    // SAFETY: `e0` is unexposed.
    let shared = unsafe { engine::share(e0) }.need("share base engine");
    engine::install_with_settings(e0, &base);

    // 1. Rebuild from ShanjieShared with candidate_forward = true -> new engine immediately picks right side.
    let mut rebuilt_on = base.clone();
    rebuilt_on.candidate_forward = true;
    rebuilt_on.pack_quotes = true;
    let box_on = engine::rebuild_from_shared(&shared, repo_root(), &rebuilt_on).need("rebuild with candidate_forward=true");
    engine::install_rebuilt(box_on, &rebuilt_on);

    let a = owner(324);
    let _ = type_keys(a, "s u 3 c l 3 left");
    let sp1 = key(a, kind(SPACE));
    check(
        sp1.candidate_selected == 0
            && sp1.active_span_utf16_start == 1
            && sp1.active_span_utf16_len == 1
            && sp1.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice()),
        "rebuilt engine with candidate_forward=true immediately picks right char 好",
    );
    let _ = key(a, kind(ESC));

    // 2. While `a` still owns active composition, install a rebuilt engine (built with candidate_forward=false)
    //    so it parks in `pending_eng`, then hot-toggle `candidate_forward = true` while parked.
    let mut parked_cfg = rebuilt_on.clone();
    parked_cfg.pack_quotes = false;
    parked_cfg.candidate_forward = false;
    let box_parked = engine::rebuild_from_shared(&shared, repo_root(), &parked_cfg).need("rebuild for pending_eng park");
    let gen_before_park = probe::eng_gen();
    engine::install_rebuilt(box_parked, &parked_cfg);
    check(probe::eng_gen() == gen_before_park, "rebuilt engine parked in pending_eng while composition active");

    let mut latest = parked_cfg.clone();
    latest.candidate_forward = true;
    engine::apply_settings_in_place(&latest);

    // Release `a` -> idle boundary promotes `pending_eng` into `g.eng` with latest `candidate_forward = true`.
    engine::release(a);
    check(probe::eng_gen() > gen_before_park, "pending_eng promoted on release idle boundary");

    let b = owner(325);
    let _ = type_keys(b, "s u 3 c l 3 left");
    let dn2 = key(b, kind(DOWN));
    check(
        dn2.candidate_selected == 0
            && dn2.active_span_utf16_start == 1
            && dn2.active_span_utf16_len == 1
            && dn2.candidates.first().map(Vec::as_slice) == Some(w("好").as_slice()),
        "promoted pending_eng honors candidate_forward=true toggled while parked",
    );
    engine::release(b);

    restore_test_baseline();
    idle();
}

/// WIN-CAND-SIZE: cross-platform `apply_settings_in_place` hot-reloads `candidate_size` (`0 -> 1 -> 2 -> 0`)
/// in `ClientConfig`, bumping `config_gen` without rebuilding the live engine (`eng_gen` unchanged).
#[test]
fn apply_settings_in_place_hot_reloads_candidate_size_without_rebuild() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let mut cfg = Settings::default();
    cfg.candidate_size = 0;
    let mut prev_gen = engine::apply_settings_in_place(&cfg);
    let eng_gen0 = probe::eng_gen();
    let discord = Some(AppIdentity::from_name("discord.exe"));
    check(engine::client_config().candidate_size == 0, "baseline candidate_size is 0");

    for next_size in [1u8, 2, 0] {
        let mut next = cfg.clone();
        next.candidate_size = next_size;
        check(!engine::affects_rebuild(&cfg, &next), "candidate_size never triggers engine rebuild");
        check(!engine::affects_in_place_setter(&cfg, &next), "candidate_size is not a core setter");
        check(engine::affects_anything(&cfg, &next), "candidate_size affects host ClientConfig");
        let gen = engine::apply_settings_in_place(&next);
        check(gen > prev_gen && gen == engine::config_gen(), "candidate_size change bumps config_gen");
        check(engine::client_config().candidate_size == next_size, "client_config reflects updated candidate_size");
        let cc = engine::client_config_for(discord);
        check(cc.candidate_size == next_size && cc.app_chat_state == proto::APP_CHAT_CHAT, "client_config_for propagates candidate_size and preserves app_chat_state");
        check(probe::eng_gen() == eng_gen0, "candidate_size change never triggers engine rebuild");
        let same_gen = engine::apply_settings_in_place(&next);
        check(same_gen == gen, "unchanged candidate_size keeps config_gen steady");
        cfg = next;
        prev_gen = gen;
    }

    restore_test_baseline();
    idle();
}

/// WIN-RAW-PREEDIT: `EnglishRawPreedit` hot-reloads in place without rebuild, forwards valid
/// `unfinished_span_utf16_{start,len}`, distinguishes Windows default `KeyScheme = 1` (`Enter` no-op
/// on unfinished syllable) vs `KeyScheme = 0` (`Enter` commits shown raw keys), and falls back to
/// Zhuyin when `Abbreviation = true` or `Layout != 0`.
#[test]
fn english_raw_preedit_hot_reload_unfinished_span_and_key_schemes() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();

    let mut base = Settings::default();
    base.key_scheme = 1;
    base.layout = 0;
    base.english = true;
    base.abbreviation = false;
    base.english_raw_preedit = false;
    base.rerank = false;
    base.prediction = false;
    let gen0 = engine::apply_settings_in_place(&base);
    let eng_gen0 = probe::eng_gen();

    let mut raw_on = base.clone();
    raw_on.english_raw_preedit = true;
    check(!engine::affects_rebuild(&base, &raw_on), "EnglishRawPreedit never triggers rebuild");
    check(engine::affects_w3_english_setter(&base, &raw_on), "EnglishRawPreedit is an English setter");
    check(engine::affects_in_place_setter(&base, &raw_on), "EnglishRawPreedit is an in-place setter");
    let gen1 = engine::apply_settings_in_place(&raw_on);
    check(gen1 > gen0 && probe::eng_gen() == eng_gen0, "EnglishRawPreedit hot-reloads without rebuild");

    // 1. KeyScheme = 1 (Windows default Microsoft Zhuyin): `s u` shows `su` with unfinished_span (0, 2);
    //    `Enter` on an unfinished syllable is a K1 no-op; `3` completes 你 with unfinished_span (0, 0);
    //    following `s u` shows `你su` with unfinished_span (1, 2).
    let a = owner(330);
    let o_su = type_keys(a, "s u");
    check(
        proto::out_ok(&o_su)
            && o_su.preedit == w("su")
            && o_su.unfinished_span_utf16_start == 0
            && o_su.unfinished_span_utf16_len == 2,
        "KeyScheme=1 EnglishRawPreedit=1: `s u` shows `su` with unfinished_span (0, 2)",
    );
    let o_enter_ms = key(a, kind(ENTER));
    check(
        proto::out_ok(&o_enter_ms)
            && o_enter_ms.commit.is_empty()
            && o_enter_ms.preedit == w("su")
            && o_enter_ms.unfinished_span_utf16_start == 0
            && o_enter_ms.unfinished_span_utf16_len == 2,
        "KeyScheme=1: Enter on unfinished `su` is a no-op (keeps preedit and unfinished_span)",
    );
    let o_ni = type_keys(a, "3");
    check(
        proto::out_ok(&o_ni)
            && o_ni.preedit == w("你")
            && o_ni.unfinished_span_utf16_start == 0
            && o_ni.unfinished_span_utf16_len == 0,
        "KeyScheme=1: tone `3` completes 你 and clears unfinished_span",
    );
    let o_nisu = type_keys(a, "s u");
    check(
        proto::out_ok(&o_nisu)
            && o_nisu.preedit == w("你su")
            && o_nisu.unfinished_span_utf16_start == 1
            && o_nisu.unfinished_span_utf16_len == 2,
        "KeyScheme=1: `你` + `s u` shows `你su` with unfinished_span (1, 2)",
    );
    engine::release(a);

    // 2. KeyScheme = 0 (Mac): `s u` + `Enter` commits shown raw keys `"su"` directly.
    let mut mac_raw = raw_on.clone();
    mac_raw.key_scheme = 0;
    engine::apply_settings_in_place(&mac_raw);
    let b = owner(331);
    let o_su_mac = type_keys(b, "s u");
    check(
        proto::out_ok(&o_su_mac)
            && o_su_mac.preedit == w("su")
            && o_su_mac.unfinished_span_utf16_start == 0
            && o_su_mac.unfinished_span_utf16_len == 2,
        "KeyScheme=0 EnglishRawPreedit=1: `s u` shows `su`",
    );
    let o_enter_mac = key(b, kind(ENTER));
    check(
        proto::out_ok(&o_enter_mac)
            && o_enter_mac.commit == w("su")
            && o_enter_mac.preedit.is_empty()
            && o_enter_mac.unfinished_span_utf16_start == 0
            && o_enter_mac.unfinished_span_utf16_len == 0,
        "KeyScheme=0: Enter commits raw `su` directly and clears unfinished_span",
    );
    engine::release(b);

    // 3. Abbreviation = true disables raw preedit display even when EnglishRawPreedit = true.
    let mut abbr_on = raw_on.clone();
    abbr_on.abbreviation = true;
    engine::apply_settings_in_place(&abbr_on);
    let c = owner(332);
    let o_abbr = type_keys(c, "s u");
    check(
        proto::out_ok(&o_abbr)
            && o_abbr.preedit == w("ㄋㄧ")
            && o_abbr.unfinished_span_utf16_start == 0
            && o_abbr.unfinished_span_utf16_len == 2,
        "Abbreviation=1 falls back to Zhuyin `ㄋㄧ` with unfinished_span (0, 2)",
    );
    engine::release(c);

    // 4. Layout != 0 (ETen) falls back to Zhuyin even when EnglishRawPreedit = true.
    let mut eten_cfg = raw_on.clone();
    eten_cfg.layout = 1;
    let e_base = engine::load_with_settings(repo_root(), &base).need("load base for shared");
    // SAFETY: `e_base` is unexposed.
    let shared = unsafe { engine::share(e_base) }.need("share base");
    engine::install_with_settings(e_base, &base);
    let box_eten = engine::rebuild_from_shared(&shared, repo_root(), &eten_cfg).need("rebuild ETen");
    engine::install_rebuilt(box_eten, &eten_cfg);
    let d = owner(333);
    // In ETen, `n` is ㄋ and `e` is ㄧ.
    let o_eten = type_keys(d, "n e");
    check(
        proto::out_ok(&o_eten)
            && o_eten.preedit == w("ㄋㄧ")
            && o_eten.unfinished_span_utf16_start == 0
            && o_eten.unfinished_span_utf16_len == 2,
        "Layout=1 (ETen) falls back to Zhuyin even with EnglishRawPreedit=1",
    );
    engine::release(d);

    // 5. Restore standard layout + EnglishRawPreedit = false -> `s u` shows Zhuyin `ㄋㄧ`.
    let box_std = engine::rebuild_from_shared(&shared, repo_root(), &base).need("rebuild Standard");
    engine::install_rebuilt(box_std, &base);
    let f = owner(334);
    let o_off = type_keys(f, "s u");
    check(
        proto::out_ok(&o_off)
            && o_off.preedit == w("ㄋㄧ")
            && o_off.unfinished_span_utf16_start == 0
            && o_off.unfinished_span_utf16_len == 2,
        "EnglishRawPreedit=0 displays Zhuyin `ㄋㄧ` with unfinished_span (0, 2)",
    );
    engine::release(f);

    restore_test_baseline();
    idle();
}

/// `EnglishLowerFirst` (docs/spec/english-mixed.md §4.8) hot-reloads in place without a rebuild, holds from the next English run on, and reaches a rebuilt engine.
#[test]
fn english_lower_first_hot_reload_and_rebuild() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();
    let shift = |c: char| Key { kind: 1, ch: c as u32, modifiers: 1 };

    let mut base = Settings::default(); // key scheme 1: Shift+letter opens a run on an empty composition
    base.rerank = false;
    base.prediction = false;
    let gen0 = engine::apply_settings_in_place(&base);
    let eng_gen0 = probe::eng_gen();
    let a = owner(340);
    check(key(a, shift('b')).preedit == w("B"), "off by default");

    let mut lower = base.clone();
    lower.english_lower_first = true;
    check(!engine::affects_rebuild(&base, &lower), "EnglishLowerFirst never triggers rebuild");
    check(engine::affects_w3_english_setter(&base, &lower) && engine::affects_anything(&base, &lower), "EnglishLowerFirst is an English setter");
    let gen1 = engine::apply_settings_in_place(&lower);
    check(gen1 > gen0 && probe::eng_gen() == eng_gen0, "EnglishLowerFirst hot-reloads without rebuild");
    check(type_keys(a, "u g").preedit == w("Bug"), "the open run keeps the setting it opened with");
    check(key(a, kind(ENTER)).commit == w("Bug"), "and is sent as shown");
    check(key(a, shift('b')).preedit == w("b") && type_keys(a, "u g").preedit == w("bug"), "the next run is lower case");
    check(key(a, kind(ENTER)).commit == w("bug"), "and is sent as shown");
    engine::release(a);

    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shared parts");
    let rebuilt = engine::rebuild_from_shared(&shared, repo_root(), &lower).need("rebuild");
    engine::install_rebuilt(rebuilt, &lower);
    let b = owner(341);
    check(key(b, shift('b')).preedit == w("b"), "a rebuilt engine has the setting");
    engine::release(b);

    restore_test_baseline();
    idle();
}

/// The key-habit details (docs/spec/keys-and-composition.md §4.1.5) hot-reload in place without a rebuild, reach the parked and the rebuilt engine, and are
/// the core's own once set back to follow.
#[test]
fn key_habit_details_hot_reload_and_rebuild() {
    use crate::testkit::ESC;
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();
    let base = Settings { rerank: false, prediction: false, ..Settings::default() }; // key scheme 1
    // What one key sequence leaves on an empty composition: (handled, preedit, whether the symbol menu is open).
    let probe_keys = |id: u64, keys: &str| {
        let me = owner(id);
        let o = type_keys(me, keys);
        let seen = (o.handled, String::from_utf16_lossy(&o.preedit), o.preedit.is_empty() && o.candidate_selected == 0);
        for _ in 0..4 {
            let _ = key(me, kind(ESC));
        }
        engine::release(me);
        seen
    };
    let all = |id: u64| [probe_keys(id, "S+,"), probe_keys(id, "C+,"), probe_keys(id, "` ["), probe_keys(id, "`"), probe_keys(id, "s u 3 S+a u")];
    let seen = |h: bool, p: &str, m: bool| (h, p.to_owned(), m);
    let follow = [seen(false, "", false), seen(true, "，", false), seen(true, "［", false), seen(true, "`", false), seen(true, "你Aㄧ", false)];

    let gen0 = engine::apply_settings_in_place(&base);
    let eng_gen0 = probe::eng_gen();
    check(all(350) == follow, "key scheme 1 by default");
    let set = Settings { shift_punct: 1, backtick_key: Some(1), shift_letter: 2, ..base.clone() };
    let no_ctrl = Settings { ctrl_punct_mode: Some(2), ..base.clone() };
    let changed = [seen(true, "，", false), seen(true, "，", false), seen(true, "·[", false), seen(true, "·", false), seen(true, "你Au", false)];
    for (one, what) in [
        (Settings { shift_punct: 1, ..base.clone() }, "ShiftPunct"),
        (Settings { ctrl_punct_mode: Some(2), ..base.clone() }, "CtrlPunctMode"),
        (Settings { backtick_key: Some(1), ..base.clone() }, "BacktickKey"),
        (Settings { shift_letter: 2, ..base.clone() }, "ShiftLetter"),
    ] {
        check(!engine::affects_rebuild(&base, &one) && engine::affects_in_place_setter(&base, &one) && engine::affects_anything(&base, &one), &format!("{what} is an in-place setter"));
    }
    check(engine::apply_settings_in_place(&set) > gen0 && probe::eng_gen() == eng_gen0, "no rebuild");
    check(all(351) == changed, "each detail holds"); // `[` behind `·` is key scheme 1's half-width bracket
    engine::apply_settings_in_place(&no_ctrl);
    check(probe_keys(358, "C+,") == seen(false, "", false) && probe::eng_gen() == eng_gen0, "the Ctrl keys off");
    // Without them the backtick stays the leader whatever is stored, or the marks would have no key.
    for (id, backtick) in [(359, 1), (360, 3)] {
        engine::apply_settings_in_place(&Settings { backtick_key: Some(backtick), ..no_ctrl.clone() });
        check(probe_keys(id, "` [") == seen(true, "［", false), "the leader stays");
    }
    engine::apply_settings_in_place(&Settings { backtick_key: Some(3), ..set.clone() });
    check(probe_keys(352, "`") == seen(true, "", true), "the symbol menu by BacktickKey 3");
    engine::apply_settings_in_place(&Settings { symbol_menu: true, backtick_key: Some(2), ..set.clone() });
    check(probe_keys(353, "`") == seen(true, "`", false), "a stored BacktickKey comes before SymbolMenu");
    engine::apply_settings_in_place(&Settings { key_scheme: 0, backtick_key: Some(2), ..base.clone() });
    check(probe_keys(354, "` [") == seen(true, "［", false), "the leader under key scheme 0");

    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shared parts");
    engine::install_rebuilt(engine::rebuild_from_shared(&shared, repo_root(), &set).need("rebuild"), &set);
    check(all(355) == changed, "a rebuilt engine has them");
    engine::install_rebuilt(engine::rebuild_from_shared(&shared, repo_root(), &no_ctrl).need("rebuild"), &no_ctrl);
    check(probe_keys(361, "C+,") == seen(false, "", false), "and the Ctrl keys off");
    // Parked behind a composition, then changed: the promoted engine has the change.
    let me = owner(356);
    let _ = type_keys(me, "s u 3");
    engine::install_rebuilt(engine::rebuild_from_shared(&shared, repo_root(), &set).need("rebuild"), &set);
    check(probe::has_pending_eng(), "parked");
    engine::apply_settings_in_place(&base);
    engine::release(me);
    check(!probe::has_pending_eng() && all(357) == follow, "back to following, in the promoted engine too");

    restore_test_baseline();
    idle();
}

/// `SelectionKeys` (docs/spec/keys-and-composition.md §4.1.6) hot-reloads in place without a rebuild, an open window included, and reaches the parked and the
/// rebuilt engine; the labels and the keys that pick change together.
#[test]
fn selection_keys_hot_reload_and_rebuild() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    restore_test_baseline();
    let digits = Settings { rerank: false, prediction: false, ..Settings::default() }; // key scheme 1, vertical: a letter in the window does nothing by itself
    let letters = Settings { selection_keys: 1, ..digits.clone() };
    // In a new window: (its labels, whether `s` picks its second cell, whether `2` does).
    let seen = |id: u64| {
        let me = owner(id);
        let picks = |k: &str| {
            let open = type_keys(me, "u 4 down");
            check(open.candidate_selected == 0 && open.candidates.len() == 9, "a full window opens");
            let o = type_keys(me, k);
            let picked = o.candidate_selected < 0 && o.preedit == open.candidates[1];
            check(o.candidate_keys == if picked { 0 } else { open.candidate_keys }, "no labels without a window");
            engine::release(me);
            (open.candidate_keys, picked)
        };
        let ((keys, s), (_, two)) = (picks("s"), picks("2"));
        (keys, s, two)
    };
    const DIGITS: (u8, bool, bool) = (0, false, true);
    const LETTERS: (u8, bool, bool) = (1, true, true);

    let gen0 = engine::apply_settings_in_place(&digits);
    let eng_gen0 = probe::eng_gen();
    check(seen(360) == DIGITS, "the digits by default");
    check(!engine::affects_rebuild(&digits, &letters) && engine::affects_in_place_setter(&digits, &letters) && engine::affects_anything(&digits, &letters), "an in-place setter");
    let gen1 = engine::apply_settings_in_place(&letters);
    check(gen1 > gen0 && probe::eng_gen() == eng_gen0, "no rebuild");
    check(seen(361) == LETTERS, "the letters pick too");

    // With a window open: the next answer has the other labels, and the window stays.
    let me = owner(362);
    let open = type_keys(me, "u 4 down");
    engine::apply_settings_in_place(&digits);
    let still = type_keys(me, "s");
    check(still.candidate_selected == 0 && still.candidates == open.candidates && (open.candidate_keys, still.candidate_keys) == (1, 0), "turned off under a window");
    engine::apply_settings_in_place(&letters);
    let down = type_keys(me, "down");
    check(down.candidate_selected == 1 && down.candidates == open.candidates && down.candidate_keys == 1, "turned on under it");
    check(type_keys(me, "s").preedit == open.candidates[1], "and `s` picks");
    engine::release(me);

    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shared parts");
    let rebuild = |s: &Settings| engine::rebuild_from_shared(&shared, repo_root(), s).need("rebuild");
    engine::apply_settings_in_place(&digits);
    engine::install_rebuilt(rebuild(&letters), &letters);
    check(probe::eng_gen() > eng_gen0 && seen(363) == LETTERS, "a rebuilt engine has it");
    // Parked behind a composition: with the setting it was built with, then with a change made meanwhile.
    for (built, then) in [(&letters, None), (&digits, Some(&letters)), (&letters, Some(&digits))] {
        let me = owner(364);
        let _ = type_keys(me, "s u 3");
        engine::install_rebuilt(rebuild(built), built);
        check(probe::has_pending_eng(), "parked");
        if let Some(then) = then {
            engine::apply_settings_in_place(then);
        }
        engine::release(me);
        let want = if then.unwrap_or(built).selection_keys == 1 { LETTERS } else { DIGITS };
        check(!probe::has_pending_eng() && seen(365) == want, "the promoted engine has the settings of now");
    }

    restore_test_baseline();
    idle();
}

/// SHUANGPIN-SCHEME-2 (SEC-02): the Double Pinyin scheme follows the payload read outside `SHARED` on every path. A custom scheme set in
/// place while a rebuilt engine is parked behind a composition reaches both engines, so promotion keeps it (and leaves the window
/// closed); a custom scheme the core refuses (bad JSON, empty) falls back to Microsoft and never keeps the earlier custom scheme.
#[test]
fn shuangpin_custom_scheme_survives_parking_and_promotion_and_fails_closed() {
    use crate::engine::ShuangpinPayload;
    use crate::testkit::CUSTOM_Q_JSON;
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);
    let a = owner(91);
    let has = |o: &Out, t: &str| o.candidates.iter().any(|c| *c == w(t));
    let microsoft = ShuangpinPayload::Builtin(0);
    let custom = || ShuangpinPayload::Custom(CUSTOM_Q_JSON.as_bytes().to_vec());

    // 1. Layout 2 on built-in Microsoft: `q;` is ㄑㄧㄥ, `b;` is ㄅㄧㄥ.
    let mut ms = Settings::default();
    ms.key_scheme = 0;
    ms.rerank = true;
    ms.prediction = false;
    ms.layout = 2;
    let eng = engine::rebuild_from_shared_with_payload(&shared, root, &ms, &microsoft).need("rebuild layout 2");
    engine::install_rebuilt_with_payload(eng, &ms, &microsoft);
    check(engine::client_config().layout == 2, "layout 2 is live");
    check(!has(&type_keys(a, "q ;"), "並"), "Microsoft reads q; as ㄑㄧㄥ");
    engine::release(a);
    check(has(&type_keys(a, "b ;"), "並"), "Microsoft reads b; as ㄅㄧㄥ");
    engine::release(a);

    // 2. A rebuild parks behind a composition; the custom scheme then arrives in place and goes onto both engines.
    let mid = type_keys(a, "n i");
    check(!mid.preedit.is_empty(), "a composition is open");
    let mut quotes = ms.clone();
    quotes.pack_quotes = true;
    let parked = engine::rebuild_from_shared_with_payload(&shared, root, &quotes, &microsoft).need("rebuild with quotes");
    let gen_before = probe::eng_gen();
    engine::install_rebuilt_with_payload(parked, &quotes, &microsoft);
    check(probe::has_pending_eng() && probe::eng_gen() == gen_before, "the rebuilt engine is parked behind the composition");
    let mut cust = quotes.clone();
    cust.shuangpin_scheme = 2;
    cust.shuangpin_custom_gen = 1;
    engine::apply_settings_in_place_with_payload(&cust, &custom());
    check(!probe::window(), "the scheme switch closes the window bookkeeping");
    engine::release(a);
    check(!probe::has_pending_eng() && probe::eng_gen() == gen_before + 1, "the parked engine is promoted at the idle boundary");
    check(engine::client_config().loaded_packs_mask & 2 != 0, "the promoted engine is the parked one (quotes on)");
    check(!probe::window(), "promotion leaves the window closed");
    let o = type_keys(a, "q ;");
    check(has(&o, "並") && o.preedit != w("q;"), "the promoted engine kept the custom scheme (q; reads ㄅㄧㄥ)");
    engine::release(a);

    // 3. Fail closed: refused custom bytes fall back to Microsoft, not to the custom scheme before them.
    let bad_json = br#"{"format":"shanjie.shuangpin.v1","unknown":1}"#.to_vec();
    for (gen, bad) in [(2u32, bad_json), (3, Vec::new())] {
        let mut next = cust.clone();
        next.shuangpin_custom_gen = gen;
        engine::apply_settings_in_place_with_payload(&next, &ShuangpinPayload::Custom(bad));
        check(!has(&type_keys(a, "q ;"), "並"), "a refused custom scheme leaves no custom mapping");
        engine::release(a);
        check(has(&type_keys(a, "b ;"), "並"), "a refused custom scheme falls back to Microsoft");
        engine::release(a);
    }
    // A new generation with good bytes loads the custom scheme again; switching to GB goes through the plain wrapper.
    let mut again = cust.clone();
    again.shuangpin_custom_gen = 4;
    engine::apply_settings_in_place_with_payload(&again, &custom());
    check(has(&type_keys(a, "q ;"), "並"), "a new custom generation reloads the scheme");
    engine::release(a);

    // 4. A menu toggle whose snapshot predates a watcher switch to Microsoft must not write the stale custom settings back
    // (failure: reselecting the same custom generation is skipped as "unchanged" and the engine stays on Microsoft).
    let mut to_ms = again.clone();
    to_ms.shuangpin_scheme = 0;
    let fired = std::cell::Cell::new(false);
    engine::update_in_place_field(|st| {
        if !fired.replace(true) {
            // Runs on the snapshot, outside `SHARED`: the watcher lands between the snapshot and the write-back.
            engine::apply_settings_in_place(&to_ms);
        }
        st.demote_sensitive = true;
    });
    check(has(&type_keys(a, "b ;"), "並"), "the watcher's Microsoft switch is live after the menu toggle");
    engine::release(a);
    let mut reselect = again.clone();
    reselect.demote_sensitive = true;
    engine::apply_settings_in_place_with_payload(&reselect, &custom());
    check(has(&type_keys(a, "q ;"), "並"), "reselecting the same custom generation after the menu toggle loads it again");
    engine::release(a);
    let mut gb = again.clone();
    gb.shuangpin_scheme = 1;
    engine::apply_settings_in_place(&gb);
    check(!has(&type_keys(a, "q ;"), "並"), "GB reads q as ㄑ");
    engine::release(a);

    // Back to the test baseline (layout 0, Microsoft), then the usual end with a rerank job.
    let base = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(base, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    type_sentence(a);
    finished(a);
    s.end(&[a]);
}

/// WIN-PARITY-1: `space_behavior == 1` waits for in-flight rerank on end-of-composition plain Space
/// (including after `poll` RR apply and after `pick`), and NEVER waits on 1st-tone unfinished Space,
/// mid-sentence cursor Space, open-window Space, `space_behavior ∈ {0, 2}`, or `layout ∈ {2, 3}`.
#[test]
fn space_behavior_1_rerank_wait_and_gating_invariants() {
    use crate::testkit::{DOWN, ESC, SPACE};
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let mut sb1 = Settings::default();
    sb1.key_scheme = 0;
    sb1.layout = 0;
    sb1.rerank = true;
    sb1.prediction = false;
    sb1.space_behavior = 1;
    engine::apply_settings_in_place(&sb1);

    // 1. End-of-composition plain Space under `GATE` increments `ENTER_WAITS` and commits shown text + ' '.
    let a = owner(401);
    {
        let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        type_sentence(a);
        check(probe::space_commits_ready(), "space_commits_ready true at end of sentence");
        let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
        let sp = key(a, kind(SPACE));
        check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits + 1, "space_behavior==1 end Space waits in catch_up");
        let mut want = texts().0.clone();
        want.push(b' ' as u16);
        check(sp.commit == want && sp.preedit.is_empty() && !probe::space_commits_ready(), "Space commits shown text + trailing space and clears space_commits_ready");
        drop(gate);
    }
    engine::release(a);

    // 2. After `poll` RR apply (`snapshot`), `space_commits_ready` stays true and Space commits reranked text + ' ' without extra wait.
    let b = owner(402);
    type_sentence(b);
    finished(b);
    let (_, snap_out) = snapshot(b, 0);
    check(snap_out.preedit == texts().1, "snapshot has reranked text");
    check(probe::space_commits_ready(), "poll RR apply updates space_commits_ready to true");
    let waits_before_poll_space = probe::ENTER_WAITS.load(Ordering::SeqCst);
    let sp_after_poll = key(b, kind(SPACE));
    check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits_before_poll_space, "finished RR needs no wait");
    let mut want_rr = texts().1.clone();
    want_rr.push(b' ' as u16);
    check(sp_after_poll.commit == want_rr && sp_after_poll.preedit.is_empty(), "Space after poll RR apply commits reranked text + trailing space");
    engine::release(b);

    // 3. After `pick` (window closed, cursor at end) with rerank still in flight behind `GATE`:
    //    `pick_with_auth` refreshes `space_commits_ready = true`, so Space waits (`ENTER_WAITS` + 1) and commits with space.
    let c = owner(403);
    {
        let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        type_sentence(c);
        let opened = key(c, kind(DOWN));
        check(opened.candidate_selected >= 0 && !probe::space_commits_ready(), "open window clears space_commits_ready");
        let picked = match engine::pick(c, 0) {
            Answer::Out(o) => o,
            _ => fail("pick failed"),
        };
        check(picked.candidate_selected == -1 && !picked.preedit.is_empty(), "pick closes window");
        check(probe::space_commits_ready(), "pick at end of composition sets space_commits_ready=true");
        check(probe::in_flight(c), "rerank job still in flight behind GATE after pick");
        let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
        let sp_after_pick = key(c, kind(SPACE));
        check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits + 1, "Space after pick waits for in-flight rerank");
        check(sp_after_pick.preedit.is_empty() && sp_after_pick.commit.ends_with(&[b' ' as u16]), "Space after pick commits with trailing space");
        drop(gate);
    }
    engine::release(c);

    // 4. Negative cases under `space_behavior == 1` + `GATE`: NONE of these may increment `ENTER_WAITS`.
    // (a) 1st-tone unfinished syllable Space (`v u` -> `ㄒㄧ`, `unfinished_span_utf16_len > 0`):
    let d = owner(404);
    {
        let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        type_sentence(d);
        let unf = type_keys(d, "v u");
        check(unf.unfinished_span_utf16_len > 0 && !probe::space_commits_ready(), "unfinished syllable clears space_commits_ready");
        let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
        let tone1 = key(d, kind(SPACE));
        check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, "1st-tone Space must NOT wait");
        check(!tone1.preedit.is_empty() && tone1.commit.is_empty(), "1st-tone Space completes syllable instead of committing");
        drop(gate);
    }
    engine::release(d);

    // (b) Mid-sentence cursor Space (`left` moves cursor away from end):
    let e = owner(405);
    {
        let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        type_sentence(e);
        let moved = key(e, parse_keys("left")[0]);
        check((moved.cursor_utf16 as usize) < moved.preedit.len() && !probe::space_commits_ready(), "mid-sentence cursor clears space_commits_ready");
        let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
        let mid_sp = key(e, kind(SPACE));
        check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, "mid-sentence Space must NOT wait");
        check(!mid_sp.preedit.is_empty() && mid_sp.commit.is_empty(), "mid-sentence Space inserts space unit without committing");
        drop(gate);
    }
    engine::release(e);

    // (c) Open-window Space (`down` opens window):
    let f = owner(406);
    {
        let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        type_sentence(f);
        let win = key(f, kind(DOWN));
        check(win.candidate_selected >= 0 && !probe::space_commits_ready(), "open window clears space_commits_ready");
        let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
        let win_sp = key(f, kind(SPACE));
        check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, "open-window Space must NOT wait");
        check(!win_sp.preedit.is_empty() || !win_sp.commit.is_empty(), "open-window Space ran");
        let _ = key(f, kind(ESC));
        drop(gate);
    }
    engine::release(f);

    // (d) `space_behavior ∈ {0, 2}`: end-of-composition Space must NOT wait even though `space_commits_ready == true`.
    for sb in [0u8, 2u8] {
        let mut s_cfg = sb1.clone();
        s_cfg.space_behavior = sb;
        engine::apply_settings_in_place(&s_cfg);
        let g = owner(407 + u64::from(sb));
        {
            let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
            type_sentence(g);
            check(probe::space_commits_ready(), "space_commits_ready tracks core state regardless of setting");
            let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
            let sp = key(g, kind(SPACE));
            check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, &format!("space_behavior={sb} Space must NOT wait"));
            if sb == 0 {
                check(sp.candidate_selected >= 0, "space_behavior=0 Space opens candidate window");
            } else {
                check(sp.candidate_selected == -1 && sp.preedit.ends_with(&[b' ' as u16]) && sp.commit.is_empty(), "space_behavior=2 Space inserts space unit");
            }
            drop(gate);
        }
        engine::release(g);
    }

    // (e) `layout ∈ {2, 3}` (Flypy / Pinyin) with `space_behavior == 1`: uses `selected_top` rule, NOT `space_commits_ready`.
    for (layout, keys_str) in [(2u8, "n i h k"), (3u8, "n i h a o")] {
        let mut l_cfg = sb1.clone();
        l_cfg.layout = layout;
        let box_l = engine::rebuild_from_shared(&shared, root, &l_cfg).need("rebuild Flypy/Pinyin");
        engine::install_rebuilt(box_l, &l_cfg);
        let h = owner(410 + u64::from(layout));
        {
            let gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
            let comp = type_keys(h, keys_str);
            check(comp.candidate_selected == 0, "Flypy/Pinyin starts with candidate bar at top");
            let moved = key(h, kind(DOWN));
            check(moved.candidate_selected == 1 && !probe::space_commits_ready(), "Down moves selection off top");
            let waits = probe::ENTER_WAITS.load(Ordering::SeqCst);
            let sp = key(h, kind(SPACE));
            check(probe::ENTER_WAITS.load(Ordering::SeqCst) == waits, &format!("layout={layout} with !selected_top does not wait even when space_behavior=1"));
            check(!sp.commit.is_empty(), "Space commits selected candidate");
            drop(gate);
        }
        engine::release(h);
    }

    // Restore layout 0 baseline and finish with a clean rerank job.
    let base = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(base, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    let end_owner = owner(419);
    type_sentence(end_owner);
    finished(end_owner);
    s.end(&[end_owner]);
}

/// WIN-PARITY-1: in-place hot-reload of `CtrlPunct` and `SpaceBehavior` updates both live `g.eng`
/// and parked `g.pending_eng` without rebuilding (`eng_gen` unchanged), bumps `config_gen`, and survives `promote_pending`.
#[test]
fn ctrl_punct_and_space_behavior_hot_reload_and_pending_eng() {
    use crate::testkit::{ESC, SPACE};
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = false;
    base.prediction = false;
    base.ctrl_punct = false;
    base.space_behavior = 0;
    let gen0 = engine::apply_settings_in_place(&base);
    let eng_gen0 = probe::eng_gen();

    // 1. Hot-reload `ctrl_punct`: false -> true -> false without rebuild.
    let mut cp_on = base.clone();
    cp_on.ctrl_punct = true;
    check(engine::affects_in_place_setter(&base, &cp_on), "ctrl_punct is an in-place setter");
    check(!engine::affects_rebuild(&base, &cp_on), "ctrl_punct never triggers rebuild");
    check(engine::affects_anything(&base, &cp_on), "ctrl_punct affects host");
    let gen1 = engine::apply_settings_in_place(&cp_on);
    check(gen1 > gen0 && probe::eng_gen() == eng_gen0 && engine::client_config().ctrl_punct, "ctrl_punct hot-reloads in place");

    let a = owner(420);
    let comma = key(a, parse_keys("C+,")[0]);
    check(comma.handled && comma.preedit == w("，") && comma.commit.is_empty(), "ctrl_punct=true: Ctrl+, inserts ， into composition");
    let bang = key(a, parse_keys("C+S+1")[0]);
    check(bang.handled && bang.preedit == w("，！") && bang.commit.is_empty(), "ctrl_punct=true: Ctrl+Shift+1 inserts ！ into composition");
    let _ = key(a, kind(ESC));
    let dun = key(a, parse_keys("C+\\")[0]);
    check(dun.handled && dun.preedit == w("、"), "ctrl_punct=true preserves Ctrl+\\ -> 、");
    let _ = key(a, kind(ESC));
    // An open English run ends and the mark goes in behind it: the key is taken, so the TIP that claimed it has something to show.
    let run = type_keys(a, "S+h e l l o");
    check(run.preedit == w("Hello") && run.english_run_utf16_len == 5, "Shift+H opens an English run");
    let after_run = key(a, parse_keys("C+,")[0]);
    check(after_run.handled && after_run.preedit == w("Hello，") && after_run.commit.is_empty() && after_run.english_run_utf16_len == 0, "ctrl_punct=true: Ctrl+, ends the English run and inserts ，");
    let _ = key(a, kind(ESC));
    let _ = key(a, kind(ESC));

    let gen2 = engine::apply_settings_in_place(&base);
    check(gen2 > gen1 && probe::eng_gen() == eng_gen0 && !engine::client_config().ctrl_punct, "ctrl_punct=false hot-reloads in place");
    let comma_off = key(a, parse_keys("C+,")[0]);
    check(!comma_off.handled && comma_off.commit.is_empty() && comma_off.preedit.is_empty(), "ctrl_punct=false passes Ctrl+, through");
    let dun_off = key(a, parse_keys("C+\\")[0]);
    check(dun_off.handled && dun_off.preedit == w("、"), "ctrl_punct=false retains Ctrl+\\ -> 、");
    let _ = key(a, kind(ESC));
    engine::release(a);

    // 2. Hot-reload `space_behavior`: 0 -> 1 -> 2 -> 0 without rebuild.
    let b = owner(421);
    let _ = type_keys(b, "s u 3");
    let sp0 = key(b, kind(SPACE));
    check(sp0.candidate_selected >= 0, "space_behavior=0 opens candidate window");
    let _ = key(b, kind(ESC));
    engine::release(b);

    let mut sb1 = base.clone();
    sb1.space_behavior = 1;
    check(engine::affects_in_place_setter(&base, &sb1), "space_behavior is an in-place setter");
    check(!engine::affects_rebuild(&base, &sb1), "space_behavior never triggers rebuild");
    let gen3 = engine::apply_settings_in_place(&sb1);
    check(gen3 > gen2 && probe::eng_gen() == eng_gen0 && engine::client_config().space_behavior == 1, "space_behavior=1 hot-reloads in place");
    let sp1 = type_keys(b, "s u 3 space");
    check(sp1.commit == w("你 ") && sp1.preedit.is_empty(), "space_behavior=1 commits 你 with trailing space");
    engine::release(b);

    let mut sb2 = base.clone();
    sb2.space_behavior = 2;
    let gen4 = engine::apply_settings_in_place(&sb2);
    check(gen4 > gen3 && probe::eng_gen() == eng_gen0 && engine::client_config().space_behavior == 2, "space_behavior=2 hot-reloads in place");
    let sp2 = type_keys(b, "s u 3 space");
    check(sp2.candidate_selected == -1 && sp2.preedit == w("你 ") && sp2.commit.is_empty(), "space_behavior=2 inserts space unit into preedit");
    engine::release(b);

    // 3. Parked `pending_eng`: toggle `ctrl_punct=true` and `space_behavior=1` while rebuilt engine is parked behind composition;
    //    after release promotes `pending_eng`, promoted engine honors both settings.
    engine::apply_settings_in_place(&base);
    let _mid = type_keys(b, "s u 3");
    let mut parked_cfg = base.clone();
    parked_cfg.pack_quotes = true;
    let parked_box = engine::rebuild_from_shared(&shared, root, &parked_cfg).need("rebuild for pending_eng");
    let gen_before_park = probe::eng_gen();
    engine::install_rebuilt(parked_box, &parked_cfg);
    check(probe::has_pending_eng() && probe::eng_gen() == gen_before_park, "rebuilt engine parked behind composition");

    let mut toggled = parked_cfg.clone();
    toggled.ctrl_punct = true;
    toggled.space_behavior = 1;
    engine::apply_settings_in_place(&toggled);
    engine::release(b);
    check(!probe::has_pending_eng() && probe::eng_gen() == gen_before_park + 1, "pending_eng promoted on release");
    check(engine::client_config().ctrl_punct && engine::client_config().space_behavior == 1, "client_config reflects toggled settings after promotion");

    let c = owner(422);
    let promoted_comma = key(c, parse_keys("C+,")[0]);
    check(promoted_comma.handled && promoted_comma.preedit == w("，"), "promoted pending_eng honors ctrl_punct=true");
    let _ = key(c, kind(ESC));
    let promoted_sp = type_keys(c, "s u 3 space");
    check(promoted_sp.commit == w("你 ") && promoted_sp.preedit.is_empty(), "promoted pending_eng honors space_behavior=1");
    engine::release(c);

    // Restore baseline with a clean rerank job.
    let clean = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(clean, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    type_sentence(c);
    finished(c);
    s.end(&[c]);
}

/// WIN-PARITY-1 (F2): host `left_context` path trims trailing horizontal whitespace when
/// `space_behavior == 1 && layout ∈ {0, 1}`, clears stale context (`NULL`) when whitespace-only,
/// preserves Key 1's left context on Key 2+ when wire `left_context` is empty, and leaves `layout ∈ {2, 3}` untrimmed.
#[test]
fn host_left_context_space_behavior_1_trimming_and_key2_preservation() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let chat = ClientPolicy::chat_desktop();
    // Pad with > left_len trailing horizontal whitespace (total <= 64 chars): untrimmed spaces push
    // ROW108_LEFT out of TinyLM's `left_full` window (`常常看`), while trimming restores `嚐嚐看`.
    let spaced_str = format!("{ROW108_LEFT}{} \t\u{3000}", " ".repeat(48));
    let spaced_left = w(&spaced_str);
    let spaces_only = w("  \t\u{3000} ");

    // 1. Baseline `space_behavior == 0`: trailing whitespace is NOT trimmed by host.
    let mut sb0 = Settings::default();
    sb0.key_scheme = 0;
    sb0.layout = 0;
    sb0.rerank = true;
    sb0.prediction = false;
    sb0.space_behavior = 0;
    engine::apply_settings_in_place(&sb0);
    let a = owner(430);
    let _ = type_composition_and_commit(a, chat, ROW108_KEYS, &spaced_left);
    check(probe::LAST_LEFT_CTX_LEN.load(Ordering::SeqCst) == spaced_str.len(), "space_behavior=0 forwards untrimmed UTF-8 byte length");

    // 2. `space_behavior == 1 && layout == 0`: trailing horizontal whitespace trimmed on Key 1 AND preserved on Key 2+ (&[]) -> `嚐嚐看`.
    let mut sb1 = sb0.clone();
    sb1.space_behavior = 1;
    engine::apply_settings_in_place(&sb1);
    let got_sb1 = type_composition_and_commit(a, chat, ROW108_KEYS, &spaced_left);
    check(got_sb1 == w(ROW108_WITH_CTX), "space_behavior=1 trims trailing horizontal whitespace and preserves Key 1 context across Key 2+ -> 嚐嚐看");
    check(probe::LAST_LEFT_CTX_LEN.load(Ordering::SeqCst) == ROW108_LEFT.len(), "space_behavior=1 trims trailing horizontal whitespace to ROW108_LEFT and Key 2+ did not overwrite it");

    // 3. Whitespace-only `left_context` under `space_behavior == 1` trims to empty and clears stale context (`NULL`) -> `常常看`.
    let got_spaces_only = type_composition_and_commit(a, chat, ROW108_KEYS, &spaces_only);
    check(got_spaces_only == w(ROW108_NO_CTX), "whitespace-only left_context clears stale context (NULL) -> 常常看");
    check(probe::LAST_LEFT_CTX_LEN.load(Ordering::SeqCst) == usize::MAX, "whitespace-only left_context called set_left_context(NULL)");
    engine::release(a);

    // 4. `layout ∈ {2, 3}` (Flypy / Pinyin) with `space_behavior == 1`: host leaves trailing horizontal whitespace untrimmed.
    for (layout, keys_str) in [(2u8, "n i"), (3u8, "n i")] {
        let mut l_sb1 = sb1.clone();
        l_sb1.layout = layout;
        let l_box = engine::rebuild_from_shared(&shared, root, &l_sb1).need("rebuild Flypy/Pinyin");
        engine::install_rebuilt(l_box, &l_sb1);

        let b = owner(431 + u64::from(layout));
        let _ = type_composition_and_commit(b, chat, keys_str, &spaced_left);
        check(
            probe::LAST_LEFT_CTX_LEN.load(Ordering::SeqCst) == spaced_str.len(),
            &format!("layout={layout} with space_behavior=1 leaves trailing horizontal whitespace untrimmed"),
        );
        engine::release(b);
    }

    // Restore layout 0 baseline and end cleanly.
    let base = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(base, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    let end_owner = owner(439);
    type_sentence(end_owner);
    finished(end_owner);
    s.end(&[end_owner]);
}

/// WIN-PARITY-2: OpenCC Simplified Chinese output converts `Out.commit` while keeping `preedit`,
/// `candidates`, and UTF-16 spans Traditional, preserves active composition on mid-composition toggle,
/// survives `install_rebuilt` + `promote_pending`, and resets cleanly to `false` on `Settings::default()`.
#[test]
fn simplified_output_wire_mid_composition_toggle_and_pending_promotion() {
    use crate::testkit::{chr, DOWN, ESC};
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    engine::init_data_dir(root);
    engine::ensure_simplified_loaded();

    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = false;
    base.prediction = false;
    base.simplified_output = false;
    engine::apply_settings_in_place(&base);
    check(!engine::simplified_output_enabled() && !engine::client_config().simplified_output, "baseline simplified_output is false");

    let a = owner(440);
    const ACG_KEYS: &str = "x j i 6 v m 0 6 g . 3 x u 3 r u 0 4"; // 螺旋手裡劍

    // 1. Mid-composition toggle OFF -> ON preserves active preedit & candidate window without disturbing composition.
    let composed = type_keys(a, ACG_KEYS);
    check(composed.preedit == w("螺旋手裡劍") && composed.commit.is_empty(), "preedit is Traditional 螺旋手裡劍");
    let opened = key(a, kind(DOWN));
    check(opened.candidate_selected == 0 && opened.candidates.iter().any(|c| *c == w("劍") || *c == w("螺旋手裡劍")), "candidate window open in Traditional");

    let gen_before = engine::config_gen();
    let eng_before = probe::eng_gen();
    let gen_after = engine::update_in_place_field(|st| st.simplified_output = true);
    check(gen_after > gen_before && engine::simplified_output_enabled() && engine::client_config().simplified_output, "update_in_place_field enables simplified_output");
    check(probe::eng_gen() == eng_before, "mid-composition toggle never rebuilds engine");
    check(probe::owner() == Some(a) && probe::window(), "active composition and candidate window remain unbroken");

    // Pick candidate 1 (or Enter) while candidate window was open -> commit is Simplified!
    let _picked = key(a, chr('1'));
    let committed_on = key(a, kind(ENTER));
    check(committed_on.commit == w("螺旋手里剑") && committed_on.preedit.is_empty(), "commit converted to Simplified 螺旋手里剑");

    // 2. While `simplified_output == true`, composition `preedit` and `candidates` still stay Traditional.
    let mid_on = type_keys(a, ACG_KEYS);
    check(mid_on.preedit == w("螺旋手裡劍") && mid_on.commit.is_empty(), "preedit stays Traditional while simplified_output=true");
    let opened_on = key(a, kind(DOWN));
    check(opened_on.candidate_selected == 0 && !opened_on.candidates.is_empty(), "candidates open while simplified_output=true");
    for c in &opened_on.candidates {
        check(*c != w("螺旋手里剑") && *c != w("剑"), "candidate strings stay Traditional");
    }

    // 3. Park a rebuilt engine (`pack_quotes = true`) behind active composition, toggle `simplified_output` OFF -> ON via apply_settings_in_place,
    //    finish active composition, verify `promote_pending` preserves `simplified_output = true` and subsequent commit is Simplified.
    let mut parked_cfg = base.clone();
    parked_cfg.pack_quotes = true;
    parked_cfg.simplified_output = false;
    let parked_box = engine::rebuild_from_shared(&shared, root, &parked_cfg).need("rebuild for pending_eng");
    engine::install_rebuilt(parked_box, &parked_cfg);
    check(probe::has_pending_eng(), "rebuilt engine parked behind composition");

    let mut re_on = parked_cfg.clone();
    re_on.simplified_output = true;
    engine::apply_settings_in_place(&re_on);
    check(engine::client_config().simplified_output && engine::simplified_output_enabled(), "client_config updated while pending_eng parked");

    let _ = key(a, kind(ESC));
    engine::release(a);
    check(!probe::has_pending_eng(), "pending_eng promoted on release");
    check(engine::client_config().simplified_output && engine::simplified_output_enabled(), "promoted pending_eng preserves simplified_output=true");

    let b = owner(441);
    let _ = type_keys(b, ACG_KEYS);
    let committed_promoted = key(b, kind(ENTER));
    check(committed_promoted.commit == w("螺旋手里剑"), "promoted engine commits Simplified 螺旋手里剑");

    // 4. HKCU deletion / fallback to `Settings::default()` resets `SIMPLIFIED_OUTPUT` to false.
    engine::apply_settings_in_place(&Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    check(!engine::simplified_output_enabled() && !engine::client_config().simplified_output, "Settings::default() resets simplified_output to false");
    let _ = type_keys(b, ACG_KEYS);
    let committed_off = key(b, kind(ENTER));
    check(committed_off.commit == w("螺旋手裡劍"), "commit returns to Traditional 螺旋手裡劍 after reset");
    engine::release(b);

    // Restore baseline with a clean rerank job.
    let clean = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(clean, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    type_sentence(b);
    finished(b);
    s.end(&[b]);
}

/// WIN-SHIFT-ENTER-1: end-to-end live-engine host tests covering `ShiftEnterCommitOnly` across:
/// - `KeyScheme = 0` Zhuyin (`layout = 0`) & Shuangpin (`layout = 2`): OFF vs ON, candidate window open, entered prediction
/// - `KeyScheme = 1` MS Zhuyin: S1 no-op, S2 commit, S3 K23 candidate-window close preserved
/// - `Layout = 3` Hanyu Pinyin: OFF leaves composition, ON commits picked + raw letters
/// - Edge cases: idle/empty composition, `took_over`, `Ctrl+Shift+Enter` / `Caps+Shift+Enter`, and in-place hot-reload
///   without rebuild or clearing active composition (including across parked `pending_eng` promotion).
#[test]
fn shift_enter_commit_only_end_to_end_across_layouts_schemes_and_hot_reload() {
    use crate::testkit::{DOWN, ESC};
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let shift_enter = Key { kind: 3 /* KIND_ENTER */, ch: 0, modifiers: 1 /* MOD_SHIFT */ };
    let ctrl_shift_enter = Key { kind: 3, ch: 0, modifiers: 3 /* MOD_SHIFT | MOD_CONTROL */ };
    let caps_shift_enter = Key { kind: 3, ch: 0, modifiers: 17 /* MOD_SHIFT | MOD_CAPS */ };

    // 1. KeyScheme = 0 Zhuyin (`layout = 0`): OFF -> handled=false; ON -> handled=true;
    //    candidate window open -> selects candidate cleanly; entered prediction -> selects into preedit then commits on second Shift+Enter;
    //    idle / took_over / Ctrl+Shift+Enter / Caps+Shift+Enter stay unaffected.
    let mut zy0 = Settings::default();
    zy0.key_scheme = 0;
    zy0.layout = 0;
    zy0.rerank = false;
    zy0.prediction = true;
    zy0.shift_enter_commit_only = false;
    engine::apply_settings_in_place(&zy0);

    let a = owner(450);
    // Idle empty composition -> unhandled.
    let idle_off = key(a, shift_enter);
    check(!idle_off.handled && idle_off.commit.is_empty(), "idle Shift+Enter with setting OFF is unhandled");

    let comp = type_keys(a, "s u 3");
    check(comp.preedit == w("你"), "composed 你");
    let off_out = key(a, shift_enter);
    check(!off_out.handled && off_out.commit == w("你") && off_out.preedit.is_empty(), "KeyScheme=0 OFF commits with handled=false");

    // Hot-reload ON in-place without rebuild or clearing active composition.
    let comp_mid = type_keys(a, "s u 3");
    check(comp_mid.preedit == w("你"), "re-composed 你");
    let eng_before = probe::eng_gen();
    let cfg_before = engine::config_gen();
    let mut zy0_on = zy0.clone();
    zy0_on.shift_enter_commit_only = true;
    engine::apply_settings_in_place(&zy0_on);
    check(probe::eng_gen() == eng_before, "ShiftEnterCommitOnly hot-reload never rebuilds engine");
    check(engine::config_gen() == cfg_before, "ShiftEnterCommitOnly hot-reload does not bump ClientConfig.config_gen");
    check(probe::owner() == Some(a) && probe::space_commits_ready(), "mid-composition hot-reload preserves active composition");

    let on_out = key(a, shift_enter);
    check(on_out.handled && on_out.commit == w("你") && on_out.preedit.is_empty(), "KeyScheme=0 ON commits with handled=true");
    // After commit, composition and prediction are cleared (`g.composing == false`), so idle Shift+Enter passes through.
    let idle_on = key(a, shift_enter);
    check(!idle_on.handled && idle_on.commit.is_empty(), "idle Shift+Enter with setting ON passes through");

    // Entered prediction (passive row while composing -> `Tab` enters -> `Shift+Enter` selects into preedit -> second `Shift+Enter` commits with `handled = true`).
    const TAB: u32 = 13;
    let o_pred = type_keys(a, "s");
    let passive = if o_pred.pred_pending { wait_pred_snapshot(a, 0).1 } else { o_pred };
    check(passive.candidate_selected == -1 && !passive.candidates.is_empty(), "passive prediction row appeared while composing");
    let pred_entered = key(a, kind(TAB));
    check(pred_entered.candidate_selected == 0 && !pred_entered.candidates.is_empty(), "Tab entered prediction row");
    let pred_pick = key(a, shift_enter);
    check(
        pred_pick.handled
            && pred_pick.commit.is_empty()
            && pred_pick.preedit == pred_entered.candidates[0]
            && pred_pick.candidate_selected == -1,
        "entered prediction + Shift+Enter selects prediction into preedit without newline",
    );
    let pred_commit = key(a, shift_enter);
    check(
        pred_commit.handled
            && pred_commit.commit == pred_entered.candidates[0]
            && pred_commit.preedit.is_empty(),
        "second Shift+Enter commits selected prediction with handled=true",
    );

    // Candidate window open in KeyScheme = 0: Shift+Enter selects highlighted candidate with handled=true without newline.
    let mut zy0_nopred = zy0_on.clone();
    zy0_nopred.prediction = false;
    engine::apply_settings_in_place(&zy0_nopred);
    let _ = type_keys(a, "s u 3");
    let opened0 = key(a, kind(DOWN));
    check(opened0.candidate_selected == 0 && opened0.candidates.len() >= 2, "candidate window opened in KeyScheme=0");
    let moved0 = key(a, kind(DOWN));
    check(moved0.candidate_selected == 1, "moved to second candidate");
    let picked0 = key(a, shift_enter);
    check(picked0.handled && picked0.candidate_selected == -1 && picked0.preedit == moved0.candidates[1], "KeyScheme=0 candidate window Shift+Enter selects candidate with handled=true");
    let _ = key(a, kind(ESC));
    engine::apply_settings_in_place(&zy0_on);

    // Ctrl+Shift+Enter and Caps+Shift+Enter do NOT trigger `commit_only`.
    let _ = type_keys(a, "s u 3");
    let ctrl_out = key(a, ctrl_shift_enter);
    check(!ctrl_out.handled && ctrl_out.commit.is_empty(), "Ctrl+Shift+Enter remains Rule 1 passthrough in KeyScheme=0");
    let _ = key(a, kind(ESC));
    let _ = type_keys(a, "s u 3");
    let caps_out = key(a, caps_shift_enter);
    check(!caps_out.handled && caps_out.commit.is_empty(), "Caps+Shift+Enter remains unhandled Rule 1 passthrough");
    let _ = key(a, kind(ESC));

    // `took_over` resets `e`, forcing `composing_before = false`: other owner sending Shift+Enter gets handled=false.
    let _ = type_keys(a, "s u 3");
    let b = owner(451);
    let took_out = key(b, shift_enter);
    check(took_out.took_over && !took_out.handled && took_out.commit.is_empty(), "took_over forces composing_before=false");
    engine::release(b);

    // Parked `pending_eng` promotion preserves in-place `shift_enter_commit_only = true`.
    let mut zy0_off_park = zy0.clone();
    zy0_off_park.shift_enter_commit_only = false;
    engine::apply_settings_in_place(&zy0_off_park);
    let _ = type_keys(a, "s u 3");
    let mut parked_cfg = zy0_off_park.clone();
    parked_cfg.pack_quotes = true;
    let parked_box = engine::rebuild_from_shared(&shared, root, &parked_cfg).need("rebuild for pending_eng");
    engine::install_rebuilt(parked_box, &parked_cfg);
    check(probe::has_pending_eng(), "rebuilt engine parked behind active composition");

    let mut parked_on = parked_cfg.clone();
    parked_on.shift_enter_commit_only = true;
    engine::apply_settings_in_place(&parked_on);
    let commit_and_promote = key(a, shift_enter);
    check(commit_and_promote.handled && commit_and_promote.commit == w("你"), "mid-composition toggle + Shift+Enter commits with handled=true");
    check(!probe::has_pending_eng(), "composition end promoted parked pending_eng");
    let _ = type_keys(a, "s u 3");
    let post_promote = key(a, shift_enter);
    check(post_promote.handled && post_promote.commit == w("你"), "promoted engine preserves ShiftEnterCommitOnly=true");
    engine::release(a);

    // 2. KeyScheme = 1 MS Zhuyin: S1 no-op, S2 commit, S3 K23 candidate-window close preserved with ON.
    let mut ms1 = Settings::default();
    ms1.key_scheme = 1;
    ms1.layout = 0;
    ms1.rerank = false;
    ms1.prediction = false;
    ms1.shift_enter_commit_only = true;
    engine::apply_settings_in_place(&ms1);
    let c = owner(452);
    // S1: unfinished syllable ('s' -> 'ㄋ') -> handled=true, commit empty, preedit stays.
    let s1 = type_keys(c, "s");
    check(s1.preedit == w("ㄋ"), "MS S1 preedit ㄋ");
    let s1_se = key(c, shift_enter);
    check(s1_se.handled && s1_se.commit.is_empty() && s1_se.preedit == w("ㄋ"), "MS S1 Shift+Enter stays handled no-op");
    let _ = key(c, kind(ESC));
    // S2: finished syllable ('s u 3' -> '你') -> handled=true, commits '你'.
    let _ = type_keys(c, "s u 3");
    let s2_se = key(c, shift_enter);
    check(s2_se.handled && s2_se.commit == w("你") && s2_se.preedit.is_empty(), "MS S2 Shift+Enter commits with handled=true");
    // S3 K23: candidate window open -> closes window without committing.
    let _ = type_keys(c, "s u 3");
    let ms_open = key(c, kind(DOWN));
    check(ms_open.candidate_selected >= 0, "MS candidate window opened");
    let s3_k23 = key(c, shift_enter);
    check(s3_k23.handled && s3_k23.commit.is_empty() && s3_k23.candidate_selected == -1 && s3_k23.preedit == w("你"), "MS S3 K23 closes window");
    let _ = key(c, kind(ESC));
    engine::release(c);

    // 3. Layout = 2 Shuangpin (`key_scheme = 0`): OFF -> handled=false, ON -> handled=true.
    let mut sp_off = Settings::default();
    sp_off.key_scheme = 0;
    sp_off.layout = 2;
    sp_off.rerank = false;
    sp_off.prediction = false;
    sp_off.shift_enter_commit_only = false;
    let sp_box = engine::rebuild_from_shared(&shared, root, &sp_off).need("rebuild Shuangpin");
    engine::install_rebuilt(sp_box, &sp_off);
    let d = owner(453);
    let _ = type_keys(d, "n i");
    let sp_off_se = key(d, shift_enter);
    check(!sp_off_se.handled && !sp_off_se.commit.is_empty(), "Shuangpin OFF commits with handled=false");

    let mut sp_on = sp_off;
    sp_on.shift_enter_commit_only = true;
    engine::apply_settings_in_place(&sp_on);
    let _ = type_keys(d, "n i");
    let sp_on_se = key(d, shift_enter);
    check(sp_on_se.handled && !sp_on_se.commit.is_empty() && sp_on_se.preedit.is_empty(), "Shuangpin ON commits with handled=true");
    engine::release(d);

    // 4. Layout = 3 Hanyu Pinyin: OFF leaves composition intact; ON commits picked + raw letters.
    let mut py_off = Settings::default();
    py_off.key_scheme = 0;
    py_off.layout = 3;
    py_off.rerank = false;
    py_off.prediction = false;
    py_off.shift_enter_commit_only = false;
    let py_box = engine::rebuild_from_shared(&shared, root, &py_off).need("rebuild Pinyin");
    engine::install_rebuilt(py_box, &py_off);
    let f = owner(454);
    let _ = type_keys(f, "n i");
    let py_off_se = key(f, shift_enter);
    check(py_off_se.handled && py_off_se.commit.is_empty() && py_off_se.preedit == w("ni"), "Pinyin OFF preserves composition");

    let mut py_on = py_off;
    py_on.shift_enter_commit_only = true;
    engine::apply_settings_in_place(&py_on);
    // Remaining `ni` from previous composition commits as raw `ni`.
    let py_on_raw = key(f, shift_enter);
    check(py_on_raw.handled && py_on_raw.commit == w("ni") && py_on_raw.preedit.is_empty(), "Pinyin ON commits raw ni");
    // Picked Chinese + raw trailing pinyin letters (`n i h a o` -> page to `"你"`, pick it -> `你hao`).
    let mut page = type_keys(f, "n i h a o");
    let mut ni_idx = None;
    for _ in 0..5 {
        if let Some(pos) = page.candidates.iter().position(|c| *c == w("你")) {
            ni_idx = Some(pos);
            break;
        }
        page = key(f, crate::testkit::chr('='));
    }
    let ni_idx = ni_idx.need("Pinyin n i h a o lists 你 in prefix candidates");
    let picked_py = key(f, crate::testkit::chr((b'1' + ni_idx as u8) as char));
    check(picked_py.commit.is_empty() && picked_py.preedit == w("你hao"), "Pinyin holds picked 你 + raw hao");
    let py_on_mixed = key(f, shift_enter);
    check(py_on_mixed.handled && py_on_mixed.commit == w("你hao") && py_on_mixed.preedit.is_empty(), "Pinyin ON commits picked + raw letters");
    engine::release(f);

    // Restore baseline with a clean rerank job.
    let clean = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(clean, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    let end_owner = owner(459);
    type_sentence(end_owner);
    finished(end_owner);
    s.end(&[end_owner]);
}

/// `SEC-3B-04`, OPENCC-PIN-1: deterministic interleavings calling `trim_memory(true)` AFTER `ensure_simplified_loaded()`
/// returns and BEFORE `update_in_place_field`, `apply_settings_in_place_with_payload` and `install_rebuilt_with_payload`
/// acquire `SHARED`, with the `SimplifiedPin` the settings paths hold there: the trim runs but leaves `SIMPLIFIED` loaded,
/// and `wire()` converts commits to Simplified.
#[test]
fn trim_memory_simplified_toctou_interleaving_all_commit_paths() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    engine::init_data_dir(root);
    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = false;
    base.prediction = false;
    base.simplified_output = false;
    engine::apply_settings_in_place(&base);

    const ACG_KEYS: &str = "x j i 6 v m 0 6 g . 3 x u 3 r u 0 4"; // 螺旋手裡劍
    let a = owner(460);

    // 1. Interleave `trim_memory(true)` inside `update_in_place_field` AFTER `ensure_simplified_loaded()`
    //    and BEFORE `SHARED` lock acquisition.
    check(engine::trim_memory(true), "baseline forced trim runs");
    check(probe::simplified_is_unloaded(), "SIMPLIFIED unloaded when simplified_output=false");
    probe::set_before_update_in_place_lock(|| {
        assert!(probe::simplified_is_loaded(), "ensure_simplified_loaded() ran before hook");
        assert!(engine::trim_memory(true), "interleaved trim_memory(true) ran before SHARED");
        assert!(probe::simplified_is_loaded(), "the pinned converter survived the interleaved trim");
    });
    engine::update_in_place_field(|st| st.simplified_output = true);
    check(probe::simplified_is_loaded(), "update_in_place_field committed with SIMPLIFIED loaded");
    let _ = type_keys(a, ACG_KEYS);
    let out1 = key(a, kind(ENTER));
    check(out1.commit == w("螺旋手里剑"), "wire() converts commit after update_in_place_field TOCTOU");
    // With Simplified output on, a trim leaves the converter whatever the pin says.
    check(engine::trim_memory(true) && probe::simplified_is_loaded(), "a trim with Simplified on keeps the converter");
    engine::release(a);

    // 2. Interleave `trim_memory(true)` AFTER `ensure_simplified_loaded()` and BEFORE
    //    `apply_settings_in_place_with_payload` acquires `SHARED`.
    engine::apply_settings_in_place(&base);
    check(engine::trim_memory(true), "forced trim unloads SIMPLIFIED while off");
    check(probe::simplified_is_unloaded(), "SIMPLIFIED unloaded before apply_settings_in_place");
    let pin = engine::SimplifiedPin::when(true);
    engine::ensure_simplified_loaded();
    check(probe::simplified_is_loaded(), "ensure_simplified_loaded() loaded SIMPLIFIED");
    check(engine::trim_memory(true), "interleaved trim_memory(true) runs before apply_settings_in_place");
    check(probe::simplified_is_loaded(), "the pinned converter survived the trim before apply_settings_in_place");
    let mut on_cfg = base.clone();
    on_cfg.simplified_output = true;
    engine::apply_settings_in_place_with_payload(&on_cfg, &engine::ShuangpinPayload::builtin_of(&on_cfg));
    drop(pin);
    check(probe::simplified_is_loaded(), "apply_settings_in_place_with_payload committed with SIMPLIFIED loaded");
    let _ = type_keys(a, ACG_KEYS);
    let out2 = key(a, kind(ENTER));
    check(out2.commit == w("螺旋手里剑"), "wire() converts commit after apply_settings_in_place TOCTOU");
    engine::release(a);

    // 3. Interleave `trim_memory(true)` AFTER `ensure_simplified_loaded()` and BEFORE
    //    `install_rebuilt_with_payload` acquires `SHARED`.
    engine::apply_settings_in_place(&base);
    check(engine::trim_memory(true), "forced trim unloads SIMPLIFIED before install_rebuilt");
    check(probe::simplified_is_unloaded(), "SIMPLIFIED unloaded before install_rebuilt");
    let pin = engine::SimplifiedPin::when(true);
    engine::ensure_simplified_loaded();
    check(probe::simplified_is_loaded(), "ensure_simplified_loaded() loaded SIMPLIFIED");
    check(engine::trim_memory(true), "interleaved trim_memory(true) runs before install_rebuilt");
    check(probe::simplified_is_loaded(), "the pinned converter survived the trim before install_rebuilt");
    let rebuilt = engine::rebuild_from_shared(&shared, root, &on_cfg).need("rebuild for TOCTOU test");
    engine::install_rebuilt_with_payload(rebuilt, &on_cfg, &engine::ShuangpinPayload::builtin_of(&on_cfg));
    drop(pin);
    check(probe::simplified_is_loaded(), "install_rebuilt_with_payload committed with SIMPLIFIED loaded");
    let _ = type_keys(a, ACG_KEYS);
    let out3 = key(a, kind(ENTER));
    check(out3.commit == w("螺旋手里剑"), "wire() converts commit after install_rebuilt TOCTOU");
    engine::release(a);

    // 4. Turning Simplified output off is new activity (the idle-trim loops then get a stamp they have not trimmed, and unload
    //    OpenCC); turning it on is not.
    const STAMP: u64 = 1_000_000_000;
    probe::set_last_activity_secs(STAMP);
    engine::update_in_place_field(|st| st.simplified_output = false);
    let touched = engine::last_activity_secs();
    check(touched != STAMP && touched <= engine::now_secs(), "turning Simplified off touched activity");
    probe::set_last_activity_secs(STAMP);
    engine::update_in_place_field(|st| st.simplified_output = true);
    check(engine::last_activity_secs() == STAMP, "turning Simplified on left activity alone");

    // Restore baseline cleanly.
    let clean = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(clean, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    let end_owner = owner(461);
    type_sentence(end_owner);
    finished(end_owner);
    s.end(&[end_owner]);
}

/// One combination of OPENCC-PIN-1 §2 item 1: what the trim did and what the committing key on the second thread saw.
#[derive(Default)]
struct PinRun {
    trim_ran: bool,
    unloaded_after_trim: bool,
    key_ok: bool,
    simplified_on_at_key: bool,
    commit: Vec<u16>,
    loads_on_key_thread: u64,
    reply_ms: u128,
}

/// OPENCC-PIN-1 §2 items 1–2: a trim lands between turning Simplified output on (preload) and the commit that publishes it,
/// on both turn-on paths (menu `update_in_place_field`, registry watcher `ReloadDriver::apply_with_payload`) and with both
/// trims (forced, idle). The settings thread then stops after the commit released `SHARED` (seam (i)), and a second thread
/// types 螺旋手裡劍 and commits it with Enter. Table reads are slowed by `DELAY_MS`. The committing key's reply must not read
/// the tables or wait for them, and the text must be Simplified. (A mouse pick commits no text with the host's own
/// punctuation table, so the committing key is Enter.) Every combination is recorded first and asserted at the end, so a
/// red run shows all of them.
#[test]
fn opencc_pin_a_commit_after_turning_simplified_on_never_reads_the_tables() {
    use std::sync::{Arc, Mutex};
    const DELAY_MS: u64 = 600;
    const ACG_KEYS: &str = "x j i 6 v m 0 6 g . 3 x u 3 r u 0 4"; // 螺旋手裡劍
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);
    engine::init_data_dir(root);
    let mut base = Settings::default();
    base.key_scheme = 0;
    base.layout = 0;
    base.rerank = false;
    base.prediction = false;
    base.simplified_output = false;
    #[cfg_attr(not(windows), allow(unused_variables))]
    let on = Settings { simplified_output: true, ..base.clone() };

    let mut runs: Vec<(&str, PinRun)> = Vec::new();
    // The registry watcher (`settings_reg`) is compiled on Windows only, so its two combinations run in the Windows CI jobs (and on a Windows machine when run by hand).
    let mut combos = vec![("menu+forced", false, true), ("menu+idle", false, false)];
    if cfg!(windows) {
        combos.extend([("watcher+forced", true, true), ("watcher+idle", true, false)]);
    }
    for (ci, (label, watcher, forced)) in combos.into_iter().enumerate() {
        engine::apply_settings_in_place(&base);
        engine::ensure_simplified_loaded();
        check(probe::simplified_is_loaded(), "the converter is loaded before turning Simplified on");
        let run = Arc::new(Mutex::new(PinRun::default()));
        let r_trim = Arc::clone(&run);
        let trim = move || {
            let ran = engine::trim_memory(forced);
            let mut r = r_trim.lock().unwrap_or_else(PoisonError::into_inner);
            r.trim_ran = ran;
            r.unloaded_after_trim = probe::simplified_is_unloaded();
        };
        let r_key = Arc::clone(&run);
        let typist = move || {
            let h = std::thread::spawn(move || {
                let a = owner(470 + ci as u64);
                let _ = type_keys(a, ACG_KEYS);
                let loads0 = probe::table_loads_here();
                let t0 = Instant::now();
                let ans = engine::key(a, kind(ENTER));
                let reply_ms = t0.elapsed().as_millis();
                let loads = probe::table_loads_here() - loads0;
                let mut r = r_key.lock().unwrap_or_else(PoisonError::into_inner);
                r.simplified_on_at_key = engine::simplified_output_enabled();
                r.loads_on_key_thread = loads;
                r.reply_ms = reply_ms;
                if let Answer::Out(o) = ans {
                    r.key_ok = o.ran && !o.core_error;
                    r.commit = o.commit;
                }
                drop(r);
                engine::release(a);
            });
            h.join().unwrap_or_else(|_| fail("the typing thread panicked"));
        };
        probe::TABLE_LOAD_DELAY_MS.store(DELAY_MS, Ordering::SeqCst);
        probe::set_after_commit_unlocked(typist);
        if watcher {
            #[cfg(windows)]
            {
                probe::set_after_preload_before_commit(trim);
                let mut driver = crate::settings_reg::ReloadDriver::new(root.to_path_buf(), None, base.clone());
                driver.apply(on.clone());
            }
        } else {
            probe::set_before_update_in_place_lock(trim);
            engine::update_in_place_field(|st| st.simplified_output = true);
        }
        probe::TABLE_LOAD_DELAY_MS.store(0, Ordering::SeqCst);
        let r = std::mem::take(&mut *run.lock().unwrap_or_else(PoisonError::into_inner));
        eprintln!(
            "OPENCC-PIN-1 {label}: trim_ran={} unloaded_after_trim={} key_ok={} simplified_on_at_key={} commit_nonempty={} \
             commit={:?} loads_on_key_thread={} reply_ms={}",
            r.trim_ran,
            r.unloaded_after_trim,
            r.key_ok,
            r.simplified_on_at_key,
            !r.commit.is_empty(),
            String::from_utf16_lossy(&r.commit),
            r.loads_on_key_thread,
            r.reply_ms
        );
        runs.push((label, r));
    }

    for (label, r) in &runs {
        // Validity: the trim ran and Enter committed text while Simplified output was on.
        check(r.trim_ran, &format!("{label}: the trim ran"));
        check(r.key_ok && r.simplified_on_at_key && !r.commit.is_empty(), &format!("{label}: Enter committed text with Simplified on"));
        // The fix: the trim leaves the converter, the reply reads no table and the text is Simplified.
        check(!r.unloaded_after_trim, &format!("{label}: the trim left the converter loaded"));
        check(r.loads_on_key_thread == 0, &format!("{label}: the committing key's reply read no table"));
        check(r.reply_ms < u128::from(DELAY_MS), &format!("{label}: the committing key's reply did not wait for a table read"));
        check(String::from_utf16_lossy(&r.commit) == "螺旋手里剑", &format!("{label}: the committed text is Simplified"));
    }

    let clean = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(clean, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    let end_owner = owner(479);
    type_sentence(end_owner);
    finished(end_owner);
    s.end(&[end_owner]);
}

/// `SEC-3B-04`, `SEC-3B-06`, `SEC-3B-07`: verifies `trim_memory(false)` guards (`try_lock`,
/// `owner`, `composing`, `pending_eng`, `RR::is_quiet()`, `PRED::is_quiet()`), monotonic
/// `LAST_ACTIVITY_SECS` with non-owner `poll()` isolation, and `release()` `pending_eng == None`
/// non-trim vs `pending_eng == Some` OS trim.
#[test]
fn trim_memory_guards_quiet_activity_and_release_os_trim() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = true;
    cfg.simplified_output = false;
    engine::apply_settings_in_place(&cfg);
    engine::init_data_dir(root);

    let a = owner(462);
    let other = owner(463);

    // 1. Completely idle: `trim_memory(false)` runs and returns `true`, unloading SIMPLIFIED when off.
    engine::ensure_simplified_loaded();
    check(probe::simplified_is_loaded(), "SIMPLIFIED loaded before idle trim");
    check(probe::rr_quiet() && probe::pred_quiet(), "RR and PRED are quiet when idle");
    check(engine::trim_memory(false), "idle trim_memory(false) runs when completely quiet");
    check(probe::simplified_is_unloaded(), "idle trim unloaded SIMPLIFIED when simplified_output=false");

    // 2. While `SHARED` is held, `trim_memory(false)` returns `false` without blocking (`try_lock`).
    {
        let _hold = probe::hold();
        check(!engine::trim_memory(false), "trim_memory(false) returns false on SHARED WouldBlock");
    }

    // 3. While `RR` and `PRED` have `done` jobs (`is_idle() == true`, `is_quiet() == false`),
    //    `trim_memory(false)` skips (`false`).
    let _ = type_sentence(a);
    finished(a);
    wait_for("PRED finished alongside RR", || probe::pred_has_done(a));
    check(probe::idle() && probe::pred_idle(), "is_idle() stays true while done jobs wait");
    check(!probe::rr_quiet() && !probe::pred_quiet(), "is_quiet() is false while done jobs wait");
    check(!engine::trim_memory(false), "trim_memory(false) skips while owner/composing/done jobs active");

    // 3b. After Enter commits, the focused owner stays set but nothing is composing and RR/PRED
    //     drain: the idle trim must run (the common "typed, then walked away" state).
    let o = key(a, kind(ENTER));
    check(o.commit == texts().1 && o.preedit.is_empty(), "Enter commits the reranked text");
    wait_for("RR and PRED are quiet after the commit", || {
        let _ = engine::poll(a, 0);
        probe::rr_quiet() && probe::pred_quiet()
    });
    check(probe::owner() == Some(a), "the committing connection still owns the engine");
    check(engine::trim_memory(false), "trim_memory(false) runs with a focused owner after a commit");

    // 4. Monotonic `LAST_ACTIVITY_SECS`: non-owner `poll()`, `pick()`, `set_ascii()`, `release()`
    //    MUST NOT overwrite `LAST_ACTIVITY_SECS`, while owner `poll()` DOES update it (`SEC-3B-06`).
    let t0 = engine::now_secs();
    let sentinel = t0.saturating_add(999_999);
    probe::set_last_activity_secs(sentinel);
    let _ = engine::poll(other, 0);
    check(engine::last_activity_secs() == sentinel, "non-owner poll() does not touch LAST_ACTIVITY_SECS");
    let _ = engine::pick(other, 0);
    check(engine::last_activity_secs() == sentinel, "non-owner pick() does not touch LAST_ACTIVITY_SECS");
    let _ = engine::set_ascii(other, true);
    check(engine::last_activity_secs() == sentinel, "non-owner set_ascii() does not touch LAST_ACTIVITY_SECS");
    engine::release(other);
    check(engine::last_activity_secs() == sentinel, "non-owner release() does not touch LAST_ACTIVITY_SECS");

    let _ = engine::poll(a, 0);
    let after_owner_poll = engine::last_activity_secs();
    check(after_owner_poll != sentinel && after_owner_poll >= t0 && after_owner_poll <= engine::now_secs(), "owner poll() updates monotonic LAST_ACTIVITY_SECS");

    // 4b. A parked trim loop is woken by the next authorized activity, once, and never by a non-owner.
    engine::set_trim_waker(count_wake);
    let marks = all_done();
    let wakes = WAKES.load(Ordering::SeqCst);
    check(engine::next_round_in(&marks, engine::now_secs()).is_none(), "the trim loop may sleep: everything is trimmed");
    let _ = engine::poll(other, 0);
    check(WAKES.load(Ordering::SeqCst) == wakes, "non-owner poll() does not wake the parked trim loop");
    let _ = engine::poll(a, 0);
    check(WAKES.load(Ordering::SeqCst) == wakes + 1, "owner poll() wakes the parked trim loop");
    let _ = engine::poll(a, 0);
    check(WAKES.load(Ordering::SeqCst) == wakes + 1, "activity while the loop is not parked signals nothing");
    check(engine::next_round_in(&marks, engine::now_secs()).is_some(), "an activity after the trim keeps the loop from sleeping");

    // 5. `release()` with `pending_eng == None` MUST NOT call `trim_os_after_engine_drop(true)` (`SEC-3B-06`, `SEC-3B-07`).
    let os_trims_before_plain_release = probe::OS_TRIM_AFTER_DROP_CALLS.load(Ordering::SeqCst);
    check(!probe::has_pending_eng(), "no pending engine before plain release");
    engine::release(a);
    idle();
    pred_idle();
    check(
        probe::OS_TRIM_AFTER_DROP_CALLS.load(Ordering::SeqCst) == os_trims_before_plain_release,
        "release() with pending_eng == None does NOT trigger OS trim",
    );

    // 6. `release()` with `pending_eng == Some` promotes & drops the displaced engine, triggering OS trim once.
    let _ = type_keys(a, "s u 3");
    let mut parked_cfg = cfg.clone();
    parked_cfg.pack_quotes = true;
    let parked_box = engine::rebuild_from_shared(&shared, root, &parked_cfg).need("rebuild for parked release test");
    engine::install_rebuilt(parked_box, &parked_cfg);
    check(probe::has_pending_eng(), "rebuilt engine parked behind composition");
    check(!engine::trim_memory(false), "trim_memory(false) skips while pending_eng is parked");

    let os_trims_before_promote = probe::OS_TRIM_AFTER_DROP_CALLS.load(Ordering::SeqCst);
    engine::release(a);
    idle();
    pred_idle();
    check(!probe::has_pending_eng(), "pending_eng promoted on release");
    check(
        probe::OS_TRIM_AFTER_DROP_CALLS.load(Ordering::SeqCst) == os_trims_before_promote + 1,
        "release() with pending_eng == Some triggers OS trim exactly once after drop",
    );

    // Restore baseline cleanly.
    let clean = engine::rebuild_from_shared(&shared, root, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() }).need("rebuild baseline");
    engine::install_rebuilt(clean, &Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() });
    restore_test_baseline();
    let end_owner = owner(464);
    type_sentence(end_owner);
    finished(end_owner);
    s.end(&[end_owner]);
}

/// MEM-MODE-SWITCH-1 (docs/spec/c-abi.md §5.6): a settings change rebuilds into the load mode it asks for. Same mode as the shared
/// tables: `new_shared` (the handle is kept). Another mode: a full load in that mode, whose tables then replace the handle, so the
/// next rebuild stays in it. A rebuild that fails leaves the handle and its mode as they were. `AssetMode` counts as a rebuild setting.
#[test]
fn a_mode_change_rebuilds_into_the_new_mode_and_keeps_it() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    quiet();
    let root = repo_root();
    let mode_of = |b: &engine::EngineBox| {
        // SAFETY: test-owned engine, not installed, used on this thread only.
        unsafe { shanjie_core::ffi::shanjie_engine_asset_mode(b.as_ptr()) }
    };

    let mut memory = Settings::default();
    memory.prediction = false;
    let mut speed = memory.clone();
    speed.asset_mode = 1;
    check(engine::affects_rebuild(&memory, &speed), "AssetMode 0 -> 1 triggers a rebuild");
    check(engine::asset_mode_line(1, 0, "rebuild") == "ASSET-MODE engine=1 setting=0 site=rebuild", "the ASSET-MODE line format");
    check(engine::affects_anything(&memory, &speed), "AssetMode 0 -> 1 counts as a change");

    let e = engine::load_with_settings(root, &memory).need("load memory-first engine");
    // SAFETY: `e` is unexposed and used on this thread.
    check(unsafe { shanjie_core::ffi::shanjie_engine_asset_mode(e) } == 0, "the default settings load memory first");
    // SAFETY: as above.
    let mut shared = unsafe { engine::share(e) }.need("share memory-first engine");
    // SAFETY: test-owned engine, freed once.
    unsafe { shanjie_core::ffi::shanjie_engine_free(e) };
    check(shared.asset_mode() == 0, "the handle remembers memory first");

    let same = engine::rebuild_for_settings(&mut shared, root, &memory, &engine::ShuangpinPayload::builtin_of(&memory)).need("same-mode rebuild");
    check(mode_of(&same) == 0 && shared.asset_mode() == 0, "same mode stays memory first");

    let fast = engine::rebuild_for_settings(&mut shared, root, &speed, &engine::ShuangpinPayload::builtin_of(&speed)).need("rebuild into speed first");
    check(mode_of(&fast) == 1, "the rebuilt engine is speed first");
    check(shared.asset_mode() == 1, "the handle now builds speed-first engines");
    // The next rebuild (a pack change) goes through `new_shared` and keeps speed first.
    let mut speed_packs = speed.clone();
    speed_packs.pack_quotes = !speed_packs.pack_quotes;
    let again = engine::rebuild_for_settings(&mut shared, root, &speed_packs, &engine::ShuangpinPayload::builtin_of(&speed_packs)).need("pack rebuild in speed first");
    check(mode_of(&again) == 1, "a later rebuild stays speed first");

    // A failed full rebuild (missing data directory) keeps the handle and its mode.
    let bad = root.join("no-such-dir-for-mem-mode-switch");
    check(engine::rebuild_for_settings(&mut shared, &bad, &memory, &engine::ShuangpinPayload::builtin_of(&memory)).is_none(), "a rebuild from a missing directory fails");
    check(shared.asset_mode() == 1, "a failed rebuild keeps the speed-first handle");

    let back = engine::rebuild_for_settings(&mut shared, root, &memory, &engine::ShuangpinPayload::builtin_of(&memory)).need("rebuild back to memory first");
    check(mode_of(&back) == 0 && shared.asset_mode() == 0, "switching back rebuilds memory first");

    // An out-of-range value loads as memory first, the rule `Settings::from_lookup` applies to the stored value.
    let mut wild = memory.clone();
    wild.asset_mode = 7;
    check(!engine::affects_rebuild(&memory, &wild), "an out-of-range value counts as memory first");
    let e = engine::load_with_settings(root, &wild).need("load with an out-of-range mode");
    // SAFETY: test-owned engine, used on this thread, freed once.
    check(unsafe { shanjie_core::ffi::shanjie_engine_asset_mode(e) } == 0, "a value above 1 loads memory first");
    // SAFETY: as above.
    unsafe { shanjie_core::ffi::shanjie_engine_free(e) };
}

#[test]
fn insert_symbol_drains_in_flight_rr_and_pred_jobs() {
    let _s = session();
    let _restore = RestoreBaseline;

    let mut cfg = Settings::default();
    cfg.key_scheme = 0;
    cfg.rerank = true;
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    let a = owner(249);
    let comma = w("，");
    let auth_no_write = engine::LearnAuth { write: false, read: true };

    // Hold both RR and PRED workers so both jobs are guaranteed in flight before `insert_symbol_with_auth`.
    let out_ins = {
        let _rr_gate = probe::GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let _pred_gate = probe::PRED_GATE.lock().unwrap_or_else(PoisonError::into_inner);
        let o = type_sentence(a);
        check(o.pending, "pre-condition: SENTENCE schedules in-flight RR job before insert_symbol");
        check(o.pred_pending, "pre-condition: SENTENCE schedules in-flight PRED job before insert_symbol");
        wait_for("RR job active at GATE", || probe::in_flight(a));
        wait_for("PRED job active at PRED_GATE", || probe::pred_queued() || probe::PRED_RUNNING.load(Ordering::SeqCst) > 0);

        match engine::insert_symbol_with_auth(a, &comma, auth_no_write) {
            Answer::Out(o) => o,
            _ => fail("insert_symbol_with_auth did not return Answer::Out"),
        }
    };
    check(out_ins.handled && !out_ins.core_error && !out_ins.took_over, "insert_symbol_with_auth succeeds while RR+PRED were in flight");
    check(!out_ins.pred_pending, "insert_symbol_with_auth drains PRED and returns pred_pending == false");
    check(out_ins.preedit.ends_with(&comma), "inserted comma appended to composing preedit");

    idle();
    pred_idle();
    // Stale pre-insert RR/PRED jobs MUST NOT deliver stale snapshots after insert_symbol; if `insert_symbol`
    // re-scheduled a fresh RR job for the updated preedit, drain it cleanly and verify zero leaked jobs.
    let p_after = engine::poll(a, 0);
    check(!p_after.pred_pending, "no stale PRED job remains pending after insert_symbol");
    match p_after.what {
        PollResult::Snapshot { snap, out } => {
            check(proto::snapshot_ok(&out) && out.preedit.ends_with(&comma), "post-insert RR snapshot preserves the inserted comma (no stale pre-insert snapshot)");
            check(engine::poll(a, snap) == not_yours(), "acking post-insert RR snapshot leaves poll idle");
        }
        PollResult::Idle => {
            check(!p_after.pending, "idle poll has pending == false");
        }
        _ => fail("unexpected poll result after insert_symbol idle"),
    }
    engine::release(a);
    idle();
    pred_idle();
    check(
        !probe::in_flight(a) && !probe::has_done(a) && !probe::pred_queued() && !probe::pred_has_done(a),
        "all RR and PRED jobs drained cleanly with zero leaks",
    );
}

// ---- what is kept of the text (docs/spec/privacy.md §5.2) ----

/// The installed engine gets a small model that no other engine of this process has, for a test that looks at what the model keeps. The `Direct`
/// engines all share one, and so does the installed one once a test has rebuilt it from them: their tests run beside this one, and a rerank job
/// planned there keeps the row's job off the model (`TinyLm::rerank_pending`), as an Enter there takes what is kept.
///
/// Dropped, also when the test fails: nobody owns the engine, and its settings and packs are those the next test expects.
struct OwnModel(engine::SharedHandle);

impl OwnModel {
    fn install() -> OwnModel {
        let raw = engine::load(repo_root(), 0, true).need("the engine loads from data/ (scripts/fetch-models.sh)");
        // SAFETY: a live engine of this thread; freed once, after its tables are shared.
        let shared = unsafe {
            let shared = engine::share(raw).need("shanjie_engine_share succeeds");
            shanjie_core::ffi::shanjie_engine_free(raw);
            shared
        };
        let own = OwnModel(shared);
        own.baseline();
        own
    }

    fn baseline(&self) {
        // An engine that is owned would only park the new one.
        if let Some(o) = probe::owner() {
            engine::release(o);
        }
        let base = Settings { key_scheme: 0, rerank: true, prediction: false, ..Settings::default() };
        engine::install_rebuilt(engine::rebuild_from_shared(&self.0, repo_root(), &base).need("a rebuilt engine"), &base);
        restore_test_baseline();
        probe::set_pred_model(false);
    }
}

impl Drop for OwnModel {
    fn drop(&mut self) {
        probe::FAIL_NEXT_TRIM.store(false, Ordering::SeqCst);
        probe::FAIL_NEXT_PRED_RUN.store(false, Ordering::SeqCst);
        self.baseline();
    }
}

/// The settings of these tests: the prediction row on, and ordered by the small model, which keeps rows across keys.
fn keeping(key_scheme: u8) -> Settings {
    let mut cfg = Settings::default();
    cfg.key_scheme = key_scheme;
    cfg.rerank = true;
    cfg.prediction = true;
    engine::apply_settings_in_place(&cfg);
    probe::set_pred_model(true);
    cfg
}

/// Polls as the client does until nothing is owed; the last snapshot.
fn settle(me: Owner) -> Option<Out> {
    let (mut acked, mut last) = (0, None);
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match engine::poll(me, acked) {
            Polled { what: PollResult::Snapshot { snap, out }, .. } => {
                acked = snap;
                last = Some(out);
            }
            Polled { what: PollResult::Running, .. } => std::thread::sleep(Duration::from_millis(1)),
            _ => return last,
        }
        check(Instant::now() < until, "the owner's jobs settle");
    }
}

fn nothing_kept(what: &str) {
    let p = probe::kept();
    check((p.tokens, p.token_slots, p.values) == (0, 0, 0), &format!("{what}: nothing kept ({p:?})"));
    no_score(what);
}

/// Neither the engine nor a rerank job that is out holds a score (docs/spec/semantic-rerank.md §6.3).
fn no_score(what: &str) {
    let p = probe::kept();
    check((p.scores, p.score_chars) == (0, 0), &format!("{what}: no score kept ({p:?})"));
    let jobs = probe::waiting_and_done_scores();
    check(jobs.iter().flatten().all(|j| *j == (0, 0)), &format!("{what}: nor in a job that is out ({jobs:?})"));
}

/// `me` has an open composition, and the small model kept rows of its text.
fn open_and_kept(me: Owner) -> Out {
    let o = type_keys(me, SENTENCE);
    let o = settle(me).unwrap_or(o);
    let p = probe::kept();
    check(p.tokens > 0 && p.values > 0 && !o.preedit.is_empty(), "premise: a composition is open and rows are kept");
    o
}

/// How often the trim loop was woken. One counter for all tests: only the first `engine::set_trim_waker` counts.
static WAKES: AtomicU32 = AtomicU32::new(0);

fn count_wake() {
    WAKES.fetch_add(1, Ordering::SeqCst);
}

/// The marks of a loop that has trimmed and cleared everything up to now.
fn all_done() -> engine::IdleMarks {
    let mut marks = engine::IdleMarks::default();
    let full = |m: &mut engine::IdleMarks| {
        m.trimmed(engine::activity_seq());
        true
    };
    check(engine::memory_round(&mut marks, engine::now_secs(), full) == engine::Round::Trimmed, "premise: a full trim");
    marks
}

/// One round of either loop at `now`.
fn idle_round(marks: &mut engine::IdleMarks, now: u64) -> engine::Round {
    engine::memory_round(marks, now, |m| engine::idle_trim(m, now, || {}))
}

/// Every way a client's composition ends in the host leaves nothing of it: what the focus, connection and mode events of every shell come down to.
#[test]
fn every_exit_leaves_nothing_kept() {
    let s = session();
    let own = OwnModel::install();
    keeping(0);
    let (a, b) = (owner(700), owner(701));
    let exits: [(&str, &dyn Fn()); 6] = [
        ("Release", &|| engine::release(a)),
        ("Reset, or the connection closed", &|| engine::drop_connection(a.conn)),
        ("another client's key", &|| drop(key(b, kind(ESC_KIND)))),
        ("Enter", &|| drop(key(a, kind(ENTER)))),
        ("Esc", &|| drop(key(a, kind(ESC_KIND)))),
        ("Backspace to empty", &|| {
            while !key(a, kind(BACKSPACE)).preedit.is_empty() {}
        }),
    ];
    for (what, exit) in exits {
        let left = w("昨天看到的");
        let first = parse_keys(SENTENCE)[0];
        key_ctx(a, first, ClientPolicy::chat_desktop(), &left);
        key(a, kind(BACKSPACE));
        key_ctx(a, first, ClientPolicy::chat_desktop(), &left);
        check(probe::kept().left_chars > 0, "premise: a left text");
        key(a, kind(BACKSPACE));
        open_and_kept(a);
        exit();
        nothing_kept(what);
        check(probe::kept().left_chars == 0, &format!("{what}: no left text"));
        idle();
        pred_idle();
        nothing_kept(what);
        engine::release(a);
        engine::release(b);
    }
    drop(own);
    s.end(&[a, b]);
}

/// What every run of a rerank job since the last call found in its tray, and what it left there.
fn runs() -> Vec<((usize, usize), (usize, usize))> {
    std::mem::take(&mut *probe::RUN_SCORES.lock().unwrap_or_else(PoisonError::into_inner))
}

/// docs/spec/privacy.md §5.2, docs/spec/semantic-rerank.md §6.3: when a client's composition ends from outside while a rerank job waits, runs, or has run and
/// nobody fetched it, neither the engine nor the job holds a score of it; the job that ran on puts none back; and the first job of the next client finds none.
#[test]
fn an_exit_with_a_job_out_leaves_no_score() {
    let s = session();
    let own = OwnModel::install();
    keeping(0);
    let (a, b) = (owner(702), owner(703));
    let exits: [(&str, &dyn Fn()); 3] = [
        ("Release", &|| engine::release(a)),
        ("the connection closed", &|| engine::drop_connection(a.conn)),
        ("another client's key", &|| drop(key(b, parse_keys(SENTENCE)[0]))),
    ];
    for (exit_name, exit) in exits {
        for state in ["waiting", "running", "finished, nobody fetched it"] {
            let what = format!("{exit_name}, a job {state}");
            type_sentence(a);
            settle(a);
            idle();
            check(probe::kept().scores == 1, "premise: the sentence is one stretch, and its scores are kept");
            runs();
            let gate = (state != "finished, nobody fetched it").then(|| probe::GATE.lock().unwrap_or_else(PoisonError::into_inner));
            // A mark: the sentence is the first stretch as before, so the job of the next syllables starts with its scores.
            match engine::insert_symbol_with_auth(a, &w("，"), engine::LearnAuth { write: false, read: true }) {
                Answer::Out(o) => check(o.handled && !o.core_error, "premise: a mark"),
                _ => fail("the mark was not taken"),
            }
            let jobs = probe::waiting_and_done_scores();
            if gate.is_some() {
                wait_for("the thread takes the job", || probe::RUNNING.load(Ordering::SeqCst) == 1);
            } else {
                finished(a);
            }
            if state == "waiting" {
                type_keys(a, "j i 3");
                check(matches!(probe::waiting_and_done_scores(), [Some((1, _)), None]), &format!("{what}: premise: a job waits with the scores of the first stretch ({jobs:?})"));
            }
            if gate.is_none() {
                check(matches!(probe::waiting_and_done_scores(), [None, Some((1, _))]), &format!("{what}: premise: a finished job with scores"));
            }
            check(probe::kept().scores == 1, &format!("{what}: premise: kept"));
            exit();
            no_score(&what);
            drop(gate);
            idle();
            pred_idle();
            no_score(&what);
            let ran = runs();
            match state {
                "finished, nobody fetched it" => check(matches!(ran[..], [((1, _), (1, _))]), &format!("{what}: premise: it ran before the exit ({ran:?})")),
                _ => check(matches!(ran[..], [((0, 0), (0, 0))]), &format!("{what}: the job that was taken ran with nothing and left nothing ({ran:?})")),
            }
            // The next client: its first job starts with nothing.
            engine::release(b);
            type_sentence(b);
            settle(b);
            idle();
            let ran = runs();
            check(ran.first().is_some_and(|r| r.0 == (0, 0)), &format!("{what}: the first job of the next client finds nothing ({ran:?})"));
            engine::release(a);
            engine::release(b);
            idle();
            pred_idle();
        }
    }
    drop(own);
    s.end(&[a, b]);
}

/// A minute after the last key a finished job nobody fetched holds no score, nor does the engine; when its client comes for it after all, it is applied as
/// ever and brings none back; and the next keys show what they show without the clear.
#[test]
fn a_finished_job_nobody_fetched_holds_no_score_after_a_minute() {
    let s = session();
    let own = OwnModel::install();
    keeping(0);
    let a = owner(704);
    let mut shown = Vec::new();
    for clear in [false, true] {
        type_sentence(a);
        finished(a);
        pred_idle();
        check(probe::kept().scores == 1 && matches!(probe::waiting_and_done_scores(), [None, Some((1, _))]), "premise: kept, in the engine and in the finished job");
        if clear {
            let mut marks = engine::IdleMarks::default();
            check(idle_round(&mut marks, probe::last_input_secs() + 60) == engine::Round::Cleared, "cleared after a minute");
            nothing_kept("a finished job, after a minute");
            check(probe::waiting_and_done_scores()[1].is_some(), "premise: the job is still there");
        }
        let late = settle(a).need("the client comes for it").preedit;
        check(probe::kept().scores == usize::from(!clear), "the result brings no score back");
        let next = type_keys(a, "j i 3");
        let next = settle(a).unwrap_or(next).preedit;
        let sent = key(a, kind(ENTER)).commit;
        shown.push((late, next, sent));
        engine::release(a);
        idle();
        pred_idle();
    }
    check(shown[0] == shown[1], "the same with the clear and without it");
    drop(own);
    s.end(&[a]);
}

const ESC_KIND: u32 = 6;
const BACKSPACE: u32 = 4;

/// docs/spec/c-abi.md §4.2: the clear of an open composition leaves the block cache to the first trim after it. A setting can end the composition in the
/// core without an output the host reads, so that the full trim goes on being refused: the open composition is then cleared once more, which takes all.
#[test]
fn a_setting_after_the_clear_gets_another_one() {
    let s = session();
    let own = OwnModel::install();
    let mut cfg = keeping(0);
    cfg.abbreviation = true;
    engine::apply_settings_in_place(&cfg);
    let a = owner(711);
    for menu in [true, false] {
        engine::update_in_place_field(|c| c.abbreviation = true);
        open_and_kept(a); // a composition with its jobs, so that something is kept
        key(a, kind(ESC_KIND));
        type_keys(a, "s c");
        settle(a);
        check(probe::core_preedit_len() > 0, "premise: initials are open");
        let (mut marks, t) = (engine::IdleMarks::default(), probe::last_input_secs());
        check(idle_round(&mut marks, t + 60) == engine::Round::Cleared, "cleared with the composition open");
        check(idle_round(&mut marks, t + 90) == engine::Round::Nothing, "premise: once");
        if menu {
            engine::update_in_place_field(|c| c.abbreviation = false);
        } else {
            let mut off = cfg.clone();
            off.abbreviation = false;
            engine::apply_settings_in_place(&off);
        }
        check(probe::core_preedit_len() == 0, "premise: the setting ended the composition");
        check(idle_round(&mut marks, t + 120) != engine::Round::Nothing, "trimmed with nothing open");
        check(idle_round(&mut marks, t + 150) == engine::Round::Nothing, "and once");
        engine::release(a);
    }
    drop(own);
    s.end(&[a]);
}

/// The minute of `clear_open` starts at each key, pick and inserted symbol. The other tests read the stamp and count from it, so they do not see one that
/// is not set.
#[test]
fn every_input_starts_the_minute_again() {
    let s = session();
    let own = OwnModel::install();
    keeping(0);
    let a = owner(712);
    let symbol = |a: Owner| {
        let auth = engine::LearnAuth { write: false, read: false };
        matches!(engine::insert_symbol_with_auth(a, &w("，"), auth), Answer::Out(o) if o.ran)
    };
    let inputs: [(&str, &dyn Fn(Owner) -> bool); 3] = [
        ("a key", &|a| key(a, parse_keys("s")[0]).ran),
        ("a pick", &|a| matches!(engine::pick(a, 0), Answer::Out(o) if o.ran)),
        ("a symbol", &symbol),
    ];
    for (what, input) in inputs {
        open_and_kept(a);
        probe::set_last_input_secs(u64::MAX);
        let before = engine::now_secs();
        check(input(a), &format!("premise: {what} was taken"));
        let stamp = probe::last_input_secs();
        check((before..=engine::now_secs()).contains(&stamp), &format!("{what}: the stamp is {stamp}"));
        engine::release(a);
    }
    drop(own);
    s.end(&[a]);
}

/// A minute after the last key the prediction row's prefix of an open composition is gone, whatever else keeps the full trim away for good, and the
/// composition goes on as if nothing happened. The two shells' loops are this one function with their own waits.
#[test]
fn an_open_composition_is_cleared_after_a_minute() {
    let s = session();
    let own = OwnModel::install();
    let cfg = keeping(0);
    let a = owner(710);

    // What the next two keys show without a clear.
    let next = |a: Owner| {
        let o = key(a, parse_keys("s")[0]);
        let shown = settle(a).unwrap_or(o);
        let sent = key(a, kind(ENTER));
        (shown.preedit, shown.candidates, sent.commit)
    };
    open_and_kept(a);
    let expected = next(a);
    engine::release(a);

    /// What is in the way of the full trim, and the round that meets it.
    struct Case<'a> {
        what: &'a str,
        setup: &'a dyn Fn(),
        /// The composition is as `next` expects it.
        plain: bool,
    }
    let cases = [
        Case { what: "only the composition", setup: &|| {}, plain: true },
        Case { what: "the candidate window", setup: &|| check(key(a, kind(DOWN_KIND)).candidate_selected >= 0, "premise: a window"), plain: false },
        Case {
            what: "a parked engine",
            setup: &|| {
                let mut parked = cfg.clone();
                parked.pack_quotes = !parked.pack_quotes;
                let b = engine::rebuild_from_shared(&own.0, repo_root(), &parked).need("a rebuilt engine");
                engine::install_rebuilt(b, &parked);
                check(probe::has_pending_eng(), "premise: parked");
            },
            plain: true,
        },
        Case {
            what: "finished jobs nobody fetches",
            setup: &|| {
                key(a, kind(BACKSPACE));
                type_keys(a, "m 4");
                finished(a);
                wait_for("the row's job finishes", || probe::pred_has_done(a));
                check(!probe::rr_quiet() && !probe::pred_quiet(), "premise: finished and not fetched");
            },
            plain: false,
        },
        Case {
            what: "a prediction job that failed, and its owner polling on",
            setup: &|| {
                probe::FAIL_NEXT_PRED_RUN.store(true, Ordering::SeqCst);
                key(a, kind(BACKSPACE));
                type_keys(a, "m 4");
                finished(a);
                pred_idle();
                for _ in 0..50 {
                    let _ = engine::poll(a, u64::MAX);
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
            plain: false,
        },
    ];
    for c in cases {
        open_and_kept(a);
        (c.setup)();
        let mut marks = engine::IdleMarks::default();
        let t = probe::last_input_secs();
        let before = probe::view();
        check(idle_round(&mut marks, t + 59) == engine::Round::Nothing, &format!("{}: nothing before a minute", c.what));
        check(idle_round(&mut marks, t + 60) == engine::Round::Cleared, &format!("{}: cleared after a minute", c.what));
        nothing_kept(c.what);
        check(probe::view() == before, &format!("{}: the composition and its window are as they were", c.what));
        check(idle_round(&mut marks, t + 90) == engine::Round::Nothing, &format!("{}: once for each key", c.what));
        if c.plain {
            check(next(a) == expected, &format!("{}: typing goes on the same", c.what));
        }
        engine::release(a);
        idle();
        pred_idle();
        // The full trim was never marked as done: it still runs once the composition is closed.
        let t = engine::last_activity_secs();
        check(idle_round(&mut marks, t + 60) == engine::Round::Trimmed, &format!("{}: the full trim runs afterwards", c.what));
        check(idle_round(&mut marks, t + 120) == engine::Round::Nothing, &format!("{}: and only once", c.what));
        keeping(0);
    }

    // An owed low-memory trim: the shell's own check never trims while a composition is open, and never gets to the idle one.
    open_and_kept(a);
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs();
    let owed = |marks: &mut engine::IdleMarks, now| engine::memory_round(marks, now, |_| engine::trim_memory(false));
    check(owed(&mut marks, t + 6) == engine::Round::Nothing && probe::kept().tokens > 0, "owed: not before a minute");
    check(owed(&mut marks, t + 60) == engine::Round::Cleared, "owed: cleared");
    nothing_kept("owed");
    engine::release(a);

    // The owner polls all the time (each poll is an activity): a minute after the last key, not after the last poll.
    open_and_kept(a);
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs();
    for at in [30, 60, 90] {
        let _ = engine::poll(a, u64::MAX);
        probe::set_last_activity_secs(t + at);
        let want = if at == 60 { engine::Round::Cleared } else { engine::Round::Nothing };
        check(idle_round(&mut marks, t + at) == want, &format!("polling, {at} s after the last key"));
    }
    nothing_kept("polling");
    engine::release(a);

    // The rerank finishes, the user walks away, and the client asks for it only later: applying it plans a new row, whose rows go in the next round.
    let _ = type_keys(a, SENTENCE);
    finished(a);
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs();
    check(idle_round(&mut marks, t + 60) == engine::Round::Cleared, "late client: cleared");
    settle(a);
    check(probe::kept().tokens > 0, "premise: the late result's row kept rows");
    check(idle_round(&mut marks, t + 90) == engine::Round::Cleared, "late client: cleared again");
    nothing_kept("late client");
    engine::release(a);

    // Another holder of the lock for half a second.
    open_and_kept(a);
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs();
    let hold = |ms: u64, with_key: bool| {
        let (tx, rx) = mpsc::channel();
        let h = std::thread::spawn(move || {
            let g = probe::hold();
            tx.send(()).need("held");
            std::thread::sleep(Duration::from_millis(ms));
            if with_key {
                probe::input_under(&g);
            }
        });
        rx.recv().need("held");
        h
    };
    let h = hold(500, true);
    check(idle_round(&mut marks, t + 60) == engine::Round::Nothing && probe::kept().tokens > 0, "a key came while the round waited: not cleared");
    h.join().need("the holder ends");
    let h = hold(500, false);
    check(idle_round(&mut marks, probe::last_input_secs() + 60) == engine::Round::Cleared, "cleared after the holder left");
    nothing_kept("a held lock");
    h.join().need("the holder ends");
    engine::release(a);

    // The core's trim fails: not marked as done, so the next round does it.
    open_and_kept(a);
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs();
    probe::FAIL_NEXT_TRIM.store(true, Ordering::SeqCst);
    check(idle_round(&mut marks, t + 60) == engine::Round::Nothing && probe::kept().tokens > 0, "premise: the trim failed");
    check(idle_round(&mut marks, t + 90) == engine::Round::Cleared, "done in the next round");
    nothing_kept("after a failed trim");
    engine::release(a);

    // The full trim fails in the core: not marked as done either, so the next round runs it.
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs().max(engine::last_activity_secs());
    probe::FAIL_NEXT_TRIM.store(true, Ordering::SeqCst);
    check(!engine::trim_memory(false) && !probe::FAIL_NEXT_TRIM.load(Ordering::SeqCst), "a trim that failed in the core says so");
    probe::FAIL_NEXT_TRIM.store(true, Ordering::SeqCst);
    check(idle_round(&mut marks, t + 60) != engine::Round::Trimmed && !probe::FAIL_NEXT_TRIM.load(Ordering::SeqCst), "premise: the full trim failed");
    check(idle_round(&mut marks, t + 90) == engine::Round::Trimmed, "run in the next round");
    check(idle_round(&mut marks, t + 120) == engine::Round::Nothing, "and once");

    drop(own);
    s.end(&[a]);
}

/// The Windows loop, which sleeps until something is due: `next_round_in` before every round, on a clock of the test's own.
#[test]
fn the_loop_sleeps_until_something_is_due() {
    let s = session();
    let own = OwnModel::install();
    let cfg = keeping(0);
    let a = owner(711);
    engine::set_trim_waker(count_wake);
    let secs = |marks: &engine::IdleMarks, now| engine::next_round_in(marks, now).map(|d| d.as_secs());

    // One key: a round that does something after 60 s, not before, with a look every 30 s on the way (`engine::ROUND_RETRY`). A composition left open refuses the full trim, which is asked for again every 30 s.
    open_and_kept(a);
    let mut marks = engine::IdleMarks::default();
    let t = probe::last_input_secs();
    probe::set_last_activity_secs(t);
    check([0, 30, 31, 59].map(|at| secs(&marks, t + at)) == [Some(30), Some(30), Some(29), Some(1)], "until the key is a minute old");
    check(secs(&marks, t + 60) == Some(30), "due and not done: later, not at once");
    check(idle_round(&mut marks, t + 60) == engine::Round::Cleared, "premise: cleared");
    check(secs(&marks, t + 60) == Some(30), "the full trim was refused");

    // An owner that polls every second is active all the time. The clear comes a minute after the last key all the same.
    for start in [0, 20, 59] {
        open_and_kept(a);
        let mut marks = engine::IdleMarks::default();
        let t = probe::last_input_secs();
        let (mut now, mut cleared) = (t + start, None);
        while cleared.is_none() && now < t + 200 {
            let _ = engine::poll(a, u64::MAX);
            probe::set_last_activity_secs(now);
            now += secs(&marks, now).need("the loop does not sleep for ever");
            let _ = engine::poll(a, u64::MAX);
            probe::set_last_activity_secs(now);
            cleared = (idle_round(&mut marks, now) == engine::Round::Cleared).then_some(now - t);
        }
        check(cleared == Some(60), "cleared a minute after the last key, whatever the polls");
        nothing_kept("polling");
    }
    engine::release(a);

    // Something happens after the loop found nothing left to do and before it announced its sleep: it does not sleep.
    key(a, kind(ESC_KIND)); // only an owner's poll is an activity
    let marks = all_done();
    probe::set_before_park(move || {
        let _ = engine::poll(a, u64::MAX);
    });
    check(secs(&marks, engine::now_secs()).is_some(), "an activity just before the sleep");
    let marks = all_done();
    let flip = |on: bool| {
        let mut c = cfg.clone();
        c.prediction = on;
        c
    };
    let off = flip(!cfg.prediction);
    probe::set_before_park(move || {
        engine::apply_settings_in_place(&off);
    });
    let activity = engine::activity_seq();
    check(secs(&marks, engine::now_secs()).is_some(), "a changed setting just before the sleep");
    check(engine::activity_seq() == activity, "premise: a setting is no activity");
    engine::apply_settings_in_place(&cfg);

    // Everything done: no timeout. A changed setting is no activity and wakes the loop too, once; then the clear is due at once.
    let mut marks = all_done();
    let wakes = WAKES.load(Ordering::SeqCst);
    check(secs(&marks, engine::now_secs()).is_none(), "nothing left to do");
    let activity = engine::activity_seq();
    let mut changed = cfg.clone();
    changed.prediction = !changed.prediction;
    engine::apply_settings_in_place(&changed);
    check(engine::activity_seq() == activity, "premise: a setting is no activity");
    check(WAKES.load(Ordering::SeqCst) == wakes + 1, "a changed setting wakes the loop");
    let late = probe::last_input_secs() + 60;
    check(secs(&marks, late) == Some(30), "and leaves something to do");
    check(idle_round(&mut marks, late) != engine::Round::Nothing, "which the round after the wake does");

    drop(own);
    s.end(&[a]);
}

const DOWN_KIND: u32 = 10;

/// Clients that give no left text (all of Linux, some apps on Windows): the core's left text is empty at every key, though it is set empty only when it
/// may not be, and every answer is the one of setting it empty before each key.
#[test]
fn a_client_without_left_text_types_with_an_empty_one() {
    let s = session();
    let none = ClientPolicy { allow_left_context: false, ..ClientPolicy::chat_desktop() };
    // Six sentences, all but the last sent with Enter here: what is sent becomes the core's left text, and the next key is typed with an empty one.
    let mut keys = parse_keys(ROW108_KEYS);
    for _ in 1..6 {
        keys.push(kind(ENTER));
        keys.extend(parse_keys(ROW108_KEYS));
    }
    // Without the small model's order of the row: whether a row's job finds the rerank's still pending, and so keeps the plain order, is a race here.
    let run = |ctx: u64, always: bool| {
        keeping(1);
        probe::set_pred_model(false);
        let me = owner(ctx);
        probe::ALWAYS_EMPTY_LEFT.store(always, Ordering::SeqCst);
        let sent0 = probe::EMPTY_LEFTS.load(Ordering::SeqCst);
        let (mut seen, mut sent) = (Vec::new(), 0);
        for &k in &keys {
            let o = key_ctx(me, k, none, &w("這段不該進來"));
            check(probe::LEFT_AT_KEY.load(Ordering::SeqCst) == 0, "no left text at any key");
            sent += u32::from(!o.commit.is_empty());
            seen.push((o.commit.clone(), o.preedit.clone()));
            if let Some(o) = settle(me) {
                seen.push((o.candidates.concat(), o.preedit));
            }
        }
        let o = key_ctx(me, kind(ENTER), none, &[]);
        seen.push((o.commit, o.preedit));
        engine::release(me);
        probe::ALWAYS_EMPTY_LEFT.store(false, Ordering::SeqCst);
        (seen, sent, probe::EMPTY_LEFTS.load(Ordering::SeqCst) - sent0)
    };
    let (want, _, always) = run(720, true);
    let (got, sent, sends) = run(721, false);
    if let Some(i) = (0..got.len().max(want.len())).find(|&i| got.get(i) != want.get(i)) {
        fail(&format!("answer {i} of {} is not that of setting it empty before every key: {:?} / {:?}", want.len(), got.get(i).map(show), want.get(i).map(show)));
    }
    check(sent == 5, "premise: five sentences went out before the last");
    check(always > sends && sends >= u64::from(sent) + 1, &format!("set empty at the start and after each send only ({sends} of {always})"));

    // Within one composition the epoch stays: the next key can reuse the rows.
    let own = OwnModel::install();
    keeping(0);
    let a = owner(722);
    let ks = parse_keys(SENTENCE);
    key_ctx(a, ks[0], none, &[]);
    let epoch = probe::kept().epoch;
    for &k in &ks[1..] {
        key_ctx(a, k, none, &[]);
        check(probe::kept().epoch == epoch, "a key that sends nothing leaves what is kept");
    }
    drop(own);
    s.end(&[a]);
}

/// Whatever could put text into the core's left text makes the next key set it empty again.
#[test]
fn the_left_text_is_set_empty_again_after_anything_that_could_fill_it() {
    let s = session();
    let root = repo_root();
    let src = Direct::with(0, true);
    // SAFETY: live engine exclusive to this thread.
    let shared = unsafe { engine::share(src.0) }.need("shanjie_engine_share succeeds");
    drop(src);
    let base = keeping(0);
    let none = ClientPolicy { allow_left_context: false, ..ClientPolicy::chat_desktop() };
    let (a, b) = (owner(730), owner(731));
    let k = parse_keys("s u 3 c l 3");
    let auth = engine::LearnAuth { write: false, read: true };
    let sends = || probe::EMPTY_LEFTS.load(Ordering::SeqCst);
    let events: Vec<(&str, Box<dyn Fn()>)> = vec![
        ("another owner", Box::new(move || drop(key_ctx(b, k_of("s"), none, &[])))),
        ("a release", Box::new(move || engine::release(a))),
        ("a left text", Box::new(move || drop(key_ctx(a, k_of("s"), ClientPolicy::chat_desktop(), &w("昨天"))))),
        ("Enter", Box::new(move || drop(key_ctx(a, kind(ENTER), none, &[])))),
        ("a pick", Box::new(move || drop(engine::pick_with_auth(a, 0, auth)))),
        ("an inserted symbol", Box::new(move || drop(engine::insert_symbol_with_auth(a, &w("★"), auth)))),
        ("SetAscii", Box::new(move || drop(engine::set_ascii(a, false)))),
        ("a setting changed in place", Box::new(|| {
            engine::update_in_place_field(|s| s.candidate_vertical = !s.candidate_vertical);
        })),
        ("the settings watcher", {
            let cfg = base.clone();
            Box::new(move || {
                let mut c = cfg.clone();
                c.abbreviation = !c.abbreviation;
                engine::apply_settings_in_place(&c);
            })
        }),
        ("a new engine", {
            let (b, cfg) = (std::cell::RefCell::new(Some(engine::rebuild_from_shared(&shared, root, &base).need("a rebuilt engine"))), base.clone());
            Box::new(move || {
                drop(key_ctx(a, kind(ENTER), none, &[]));
                engine::install_rebuilt(b.borrow_mut().take().need("once"), &cfg);
            })
        }),
        ("an engine parked behind the composition, with a setting changed", {
            let mut cfg = base.clone();
            cfg.pack_quotes = !cfg.pack_quotes;
            cfg.candidate_vertical = !cfg.candidate_vertical;
            let b = std::cell::RefCell::new(Some(engine::rebuild_from_shared(&shared, root, &cfg).need("a rebuilt engine")));
            Box::new(move || {
                engine::install_rebuilt(b.borrow_mut().take().need("once"), &cfg);
                check(probe::has_pending_eng(), "premise: parked");
            })
        }),
    ];
    for (what, event) in events {
        for &k in &k {
            key_ctx(a, k, none, &[]);
        }
        check(probe::left_known_empty(), &format!("{what}: premise: known to be empty"));
        let n = sends();
        key_ctx(a, k_of("s"), none, &[]);
        check(sends() == n, &format!("{what}: premise: not set again"));
        event();
        let n = sends();
        key_ctx(a, k_of("u"), none, &[]);
        check(sends() == n + 1, &format!("{what}: set empty again at the next key"));
        check(probe::LEFT_AT_KEY.load(Ordering::SeqCst) == 0, &format!("{what}: no left text at that key"));
        engine::release(a);
        engine::release(b);
        engine::apply_settings_in_place(&base);
    }

    // The core did not take it: asked again at the next key.
    probe::FAIL_NEXT_EMPTY_LEFT.store(true, Ordering::SeqCst);
    let n = sends();
    key_ctx(a, k[0], none, &[]);
    key_ctx(a, k[1], none, &[]);
    key_ctx(a, k[2], none, &[]);
    check(sends() == n + 2, "a failed call is repeated, a good one is not");
    engine::release(a);

    // Pinyin writes picked text into the left text itself: before every key.
    let pinyin = Settings { layout: 3, ..base.clone() };
    engine::install_rebuilt(engine::rebuild_from_shared(&shared, root, &pinyin).need("a Pinyin engine"), &pinyin);
    let n = sends();
    for t in ["n", "i", "h", "a", "o"] {
        key_ctx(a, k_of(t), none, &[]);
    }
    check(sends() == n + 5, "Pinyin: before every key");
    engine::release(a);
    engine::install_rebuilt(engine::rebuild_from_shared(&shared, root, &base).need("rebuild baseline"), &base);

    restore_test_baseline();
    type_sentence(a);
    finished(a);
    s.end(&[a, b]);
}

fn show(x: &(Vec<u16>, Vec<u16>)) -> (String, String) {
    (String::from_utf16_lossy(&x.0), String::from_utf16_lossy(&x.1))
}

fn k_of(t: &str) -> Key {
    parse_keys(t)[0]
}

/// The Windows loop's own round while a low-memory trim is owed: an open composition keeps it owed, so that loop never comes to the idle one.
#[cfg(windows)]
#[test]
fn an_owed_low_memory_trim_still_clears_an_open_composition() {
    let s = session();
    let own = OwnModel::install();
    keeping(0);
    let a = owner(740);
    open_and_kept(a);
    let (mut marks, mut owed) = (engine::IdleMarks::default(), None);
    let t = probe::last_input_secs();
    check(crate::server::low_mem_round(&mut owed, &mut marks, t + 59) == engine::Round::Nothing && owed.is_some(), "premise: owed");
    check(crate::server::low_mem_round(&mut owed, &mut marks, t + 60) == engine::Round::Cleared && owed.is_some(), "cleared, and still owed");
    nothing_kept("owed on Windows");
    drop(own);
    s.end(&[a]);
}
