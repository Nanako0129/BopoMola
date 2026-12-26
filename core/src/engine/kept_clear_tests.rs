//! docs/spec/privacy.md §5.2: the prediction row's kept prefix belongs to one open composition. Every way a composition ends or sends text takes it, also
//! from a row job that is waiting or running at that moment; a key that does neither keeps it. The shipped lexicon and models, one engine at a time (the
//! engines share one model, as the App's do).
use super::*;
use crate::ffi::*;
use crate::tinylm::row_hook::{self, At};
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, OnceLock};

#[path = "../../tests/common/bytes.rs"]
mod bytes;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

/// Only with `alone`: the end of any engine with the shared model clears what that model keeps, also under the test next to it.
fn shared() -> &'static Shared {
    assert!(ALONE.get(), "take `alone` first");
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
        e.share().unwrap()
    })
}

thread_local!(static ALONE: Cell<bool> = const { Cell::new(false) });

struct Alone(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for Alone {
    fn drop(&mut self) {
        ALONE.set(false);
    }
}

/// The model and its epoch are shared: one test at a time, with no hook left over from a failed one.
fn alone() -> Alone {
    static L: Mutex<()> = Mutex::new(());
    let g = L.lock().unwrap_or_else(|e| e.into_inner());
    row_hook::clear();
    ALONE.set(true);
    Alone(g)
}

/// `in_own_process` for the test it stands in: a name given by hand could be another test's, which would then pass for this one.
macro_rules! in_own_process {
    () => {{
        fn here() {}
        // core::engine::kept_clear_tests::<test>::here
        in_own_process(std::any::type_name_of_val(&here).rsplit("::").nth(1).unwrap())
    }};
}

/// Whether this is the process of its own that the test `name` runs in; if not, runs it there. The C functions silence the panic messages of the whole
/// process (docs/spec/c-abi.md §7), also those of the other tests; here the message is what says what went wrong, so it is given back.
fn in_own_process(name: &str) -> bool {
    const OWN: &str = "SHANJIE_KEPT_CLEAR_TEST";
    if std::env::var(OWN).is_ok_and(|v| v == name) {
        // SAFETY: NULL is allowed. Any call silences the messages, and only the first one.
        unsafe { shanjie_engine_free(std::ptr::null_mut()) };
        drop(std::panic::take_hook());
        return true;
    }
    let test = format!("engine::kept_clear_tests::{name}");
    let o = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", &test, "--nocapture"]).env(OWN, name).output().unwrap();
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success() && out.contains("1 passed"), "{name} in a process of its own:\n{out}\n{err}");
    false
}

/// The row computed off the key path and ordered by the small model.
fn app_in(layout: Layout) -> Engine {
    let mut e = Engine::new_shared(shared(), layout, None).unwrap();
    e.set_english(true).unwrap();
    e.set_demote(true).unwrap();
    e.set_rerank(true).unwrap();
    e.set_prediction(true).unwrap();
    e.set_pred_async(true);
    e.set_pred_model(true);
    e
}

fn app() -> Engine {
    app_in(Layout::Standard)
}

fn model(e: &Engine) -> Arc<TinyLm> {
    e.tinylm.clone().expect("premise: the small model")
}

fn k(kind: KeyKind) -> Key {
    Key::new(kind)
}

fn symbol(c: char) -> Key {
    Key::ch(Layout::Standard.key_of_symbol(c).expect("symbol has a key"), 0)
}

fn keys_of(syl: &str) -> Vec<Key> {
    let mut v: Vec<Key> = Vec::new();
    let mut toned = false;
    for c in syl.chars() {
        match Layout::Standard.key_of_tone(c) {
            Some(t) => {
                v.push(Key::ch(t, 0));
                toned = true;
            }
            None => v.push(symbol(c)),
        }
    }
    if !toned {
        v.push(k(KeyKind::Space));
    }
    v
}

fn press(e: &mut Engine, keys: &[Key]) -> Output {
    let mut o = None;
    for &key in keys {
        o = Some(e.key(key).unwrap());
    }
    o.expect("at least one key")
}

/// 40 units of ordinary text.
fn long_text() -> Vec<String> {
    let text = "今天天氣很好我們一起去公園散步然後回家吃飯看電視睡覺明天還要上班所以早點休息不要熬夜";
    let syls = shared().lex_core.to_syllables(text).expect("premise: the lexicon reads the text");
    assert!(syls.len() >= 40, "premise: {} units", syls.len());
    syls.iter().map(|s| s.to_string()).collect()
}

/// Bytes set to 0 by `wipe` while `f` runs.
fn wiped(f: impl FnOnce()) -> usize {
    let before = WIPED.with(Cell::get);
    f();
    WIPED.with(Cell::get) - before
}

/// Fills the row's cache directly and checks that it holds something.
fn fill(m: &TinyLm) {
    m.ll_pred(&["天氣", "我們"], &m.key_for_pred("今天下午我們一起去", 2)).unwrap().unwrap();
    let (tokens, slots, values) = m.kept_counts();
    assert!(tokens > 0 && slots > 0 && values > 0, "premise: the row's cache holds a prefix");
}

fn assert_gone(m: &TinyLm, what: &str) {
    assert_eq!(m.kept_counts(), (0, 0, 0), "{what}: (kept tokens, token slots not zero, row numbers not zero)");
}

/// The row job of the last key, with the rerank job (which has the model first) out of the way.
fn row_job(e: &mut Engine) -> PredJob {
    drop(e.take_rerank_job());
    e.take_pred_job().expect("premise: a row job")
}

// ---------- every exit of the core ----------

struct Exit {
    name: &'static str,
    layout: Layout,
    setup: fn(&mut Engine),
    exit: fn(&mut Option<Engine>),
    /// The composition is still open afterwards.
    stays_open: bool,
}

fn typed(e: &mut Engine, syls: &[&str]) {
    for s in syls {
        press(e, &keys_of(s));
    }
}

fn exits() -> Vec<Exit> {
    fn one(name: &'static str, setup: fn(&mut Engine), exit: fn(&mut Option<Engine>)) -> Exit {
        Exit { name, layout: Layout::Standard, setup, exit, stays_open: false }
    }
    fn key(e: &mut Option<Engine>, kind: KeyKind) {
        e.as_mut().unwrap().key(k(kind)).unwrap();
    }
    fn two(e: &mut Engine) {
        typed(e, &["ㄇㄧㄥˊ", "ㄊㄧㄢ"]);
    }
    fn letters(e: &mut Engine) {
        press(e, &[Key::ch('n', 0), Key::ch('i', 0)]);
    }
    vec![
        one("Enter", two, |e| key(e, KeyKind::Enter)),
        one("the composition reaches its limit", |e| {
            for s in long_text().iter().cycle().take(MAX_SYLLABLES - 1) {
                press(e, &keys_of(s));
            }
        }, |e| {
            let o = press(e.as_mut().unwrap(), &keys_of("ㄇㄧㄥˊ"));
            assert!(!o.commit.is_empty(), "premise: sent");
        }),
        one("Esc on a composition", two, |e| key(e, KeyKind::Esc)),
        one("reset, discard", two, |e| drop(e.as_mut().unwrap().reset(ResetMode::Discard))),
        one("reset, commit", two, |e| drop(e.as_mut().unwrap().reset(ResetMode::Commit))),
        one("reset, commit what is finished", two, |e| drop(e.as_mut().unwrap().reset(ResetMode::CommitFinished))),
        one("a key passed on from an empty composition", |_| {}, |e| {
            assert!(!e.as_mut().unwrap().key(k(KeyKind::Space)).unwrap().handled, "premise: passed on");
        }),
        one("a symbol inserted into an empty composition", |_| {}, |e| {
            assert_eq!(e.as_mut().unwrap().insert_symbol("★").unwrap().unwrap().commit, "★");
        }),
        one("the left text set empty", |_| {}, |e| e.as_mut().unwrap().set_left_context("")),
        one("the engine is freed", two, |e| drop(e.take())),
        one("Backspace over the last symbol", |e| drop(press(e, &[symbol('ㄇ')])), |e| key(e, KeyKind::Backspace)),
        one("Backspace over the last unit", |e| typed(e, &["ㄇㄧㄥˊ"]), |e| key(e, KeyKind::Backspace)),
        one("Backspace over the last letter of an English run", |e| {
            press(e, &[Key::ch('a', MOD_SHIFT)]);
            assert!(!e.run.is_empty() && e.syls.is_empty(), "premise: an English run only");
        }, |e| key(e, KeyKind::Backspace)),
        one("Backspace over the last key of a digit run", |e| {
            press(e, &[Key::ch('1', 0), Key::ch('2', 0)]);
            press(e, &[k(KeyKind::Backspace)]);
            assert!(!e.composition_empty(), "premise: still open");
        }, |e| key(e, KeyKind::Backspace)),
        one("Esc on unfinished symbols alone", |e| drop(press(e, &[symbol('ㄇ'), symbol('ㄧ')])), |e| key(e, KeyKind::Esc)),
        Exit { name: "another small model", stays_open: true, ..one("", two, |e| {
            e.as_mut().unwrap().load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
        }) },
        Exit { name: "a trim", stays_open: true, ..one("", two, |e| e.as_mut().unwrap().trim_memory()) },
        Exit { name: "the front of a long composition is sent by a key", stays_open: true, ..one("", |e| {
            e.set_key_scheme(1).unwrap();
            for s in long_text().iter().take(MS_MAX_SYLLABLES) {
                assert!(press(e, &keys_of(s)).commit.is_empty(), "premise: not sent yet");
            }
        }, |e| {
            let o = press(e.as_mut().unwrap(), &keys_of("ㄇㄧㄥˊ"));
            assert!(!o.commit.is_empty() && !o.preedit.is_empty(), "premise: the front is sent, the rest stays");
        }) },
        Exit { layout: Layout::Flypy, ..one("Backspace over the last letter, double Pinyin", |e| drop(press(e, &[Key::ch('n', 0)])), |e| key(e, KeyKind::Backspace)) },
        Exit { layout: Layout::Flypy, ..one("Esc, double Pinyin", letters, |e| key(e, KeyKind::Esc)) },
        Exit { layout: Layout::Flypy, ..one("another double Pinyin scheme", letters, |e| drop(e.as_mut().unwrap().set_shuangpin_scheme(1).unwrap())) },
        Exit { layout: Layout::Pinyin, ..one("Backspace over the last letter, Pinyin", |e| drop(press(e, &[Key::ch('n', 0)])), |e| key(e, KeyKind::Backspace)) },
        Exit { layout: Layout::Pinyin, ..one("Esc, Pinyin", letters, |e| key(e, KeyKind::Esc)) },
        Exit { layout: Layout::Flypy, ..one("Enter, double Pinyin", |e| compose(e, 1), |e| key(e, KeyKind::Enter)) },
        Exit { layout: Layout::Flypy, ..one("reset, double Pinyin", |e| compose(e, 1), |e| drop(e.as_mut().unwrap().reset(ResetMode::Discard))) },
        Exit { layout: Layout::Pinyin, ..one("Enter, Pinyin", |e| compose(e, 2), |e| key(e, KeyKind::Enter)) },
        Exit { layout: Layout::Pinyin, ..one("reset, Pinyin", |e| compose(e, 2), |e| drop(e.as_mut().unwrap().reset(ResetMode::Discard))) },
        one("another layout, Standard", two, |e| drop(e.as_mut().unwrap().set_layout(Layout::Flypy))),
        Exit { layout: Layout::Flypy, ..one("another layout, double Pinyin", |e| compose(e, 1), |e| drop(e.as_mut().unwrap().set_layout(Layout::Pinyin))) },
        Exit { layout: Layout::Pinyin, ..one("another layout, Pinyin", |e| compose(e, 2), |e| drop(e.as_mut().unwrap().set_layout(Layout::Standard))) },
    ]
}

/// Every exit takes the kept rows, turns away a job planned before it, and, when the composition is closed, takes the left text and the decode caches, also
/// those a trim has left.
#[test]
fn every_exit_takes_the_kept_rows_and_turns_a_waiting_job_away() {
    let _one = alone();
    let mut families = [false; 3];
    for (x, trimmed) in exits().into_iter().chain(exits()).zip((0..).map(|i| i >= exits().len())) {
        let mut e = app_in(x.layout);
        let m = model(&e);
        e.set_left_context("昨天看到的反映");
        (x.setup)(&mut e);
        if trimmed {
            e.trim_memory();
        }
        let held = e.decode_caches();
        (0..3).for_each(|f| families[f] |= trimmed && !x.stays_open && held[f] > 0);
        assert!(x.name.contains("set empty") || x.name.contains("empty composition") || !e.composition_empty(), "{}: premise: composing", x.name);
        fill(&m);
        let planned = m.pred_epoch();
        let mut e = Some(e);
        (x.exit)(&mut e);
        assert_gone(&m, x.name);
        assert_ne!(m.pred_epoch(), planned, "{}: the epoch moved", x.name);
        assert!(m.ll_pred_at(&["天氣", "我們"], &m.key_for_pred("今天下午我們一起去", 2), planned).is_none(), "{}: a job planned before does not score", x.name);
        assert_gone(&m, x.name);
        if let Some(e) = &e {
            assert_eq!(!e.composition_empty(), x.stays_open, "{}: premise: whether the composition stays open", x.name);
            if !x.stays_open {
                assert_eq!((e.left.as_str(), e.left_full.as_str(), e.recur.len()), ("", "", 0), "{}: the left text is gone at once", x.name);
                assert_eq!(e.decode_caches(), [0; 3], "{}: the decode caches went with the composition (trimmed: {trimmed})", x.name);
            }
        }
    }
    assert_eq!(families, [true; 3], "premise: an exit after a trim that left caches, in each layout");
}

/// The fields that can hold something of what was typed, each with whether it does. `every_field_is_looked_at` compares the names with the list of fields a
/// layout switch resets, which the compiler keeps complete.
fn held(e: &Engine) -> Vec<&'static str> {
    // Those `layout_switch::tests::HOLDS` leaves out or looks at only by `is_empty`.
    let more: [(&str, bool); 13] = [
        ("path", !e.path.is_empty()),
        ("syls", !e.syls.is_empty()),
        ("pend", e.pend.iter().any(Option::is_some)),
        ("fixed", !e.fixed.is_empty()),
        ("display", !e.display.is_empty()),
        ("pred", !e.pred.is_empty()),
        ("pred_job", e.pred_job.is_some()),
        ("left_full", !e.left_full.is_empty()),
        ("recur", e.recur.len() > 0),
        ("flypy", e.flypy.holds_text()),
        ("pinyin", e.pinyin.holds_text()),
        ("zhuyin_caches", e.zhuyin_caches.iter().any(|c| c.held() > 0)),
        ("lift_caches", e.lift_caches.iter().any(|c| c.held() > 0)),
    ];
    let named = |f: &str| more.iter().any(|m| m.0 == f);
    let rest = layout_switch::tests::HOLDS.iter().filter(|h| !NO_TEXT.contains(&h.0) && !named(h.0)).map(|&(f, holds)| (f, holds(e)));
    more.into_iter().chain(rest).filter(|h| h.1).map(|h| h.0).collect()
}

/// The other fields a layout switch resets: the tables of the layout, positions, counts and versions, and marks without content.
const NO_TEXT: &[&str] = &[
    "layout", "shuangpin_fkb", "pattern_index", "cursor", "generation", "pred_gen", "pred_live", "pred_owed", "recur_gen", "guard_skips", "fuzzy_skips", "sinit",
    "noop", "eaten", "depth", "d_shown", "d_emitted", "reverted", "split", "auto_point", "paused", "space_english", "space_hold", "pred_dirty", "left_fresh",
];

#[test]
fn every_field_is_looked_at() {
    let _one = alone();
    let e = app();
    let more = ["path", "syls", "pend", "fixed", "display", "pred", "pred_job", "left_full", "recur", "lift_caches"];
    let looked_at = |f: &str| more.contains(&f) || NO_TEXT.contains(&f) || layout_switch::tests::HOLDS.iter().any(|h| h.0 == f);
    let missing: Vec<&str> = layout_switch::RESET_FIELDS.iter().map(|r| r.0).filter(|f| !looked_at(f)).collect();
    assert!(missing.is_empty(), "say in `held` or `NO_TEXT` whether these hold something of what was typed: {missing:?}");
    assert_eq!(held(&e), [""; 0], "premise: a new engine holds nothing");
}

fn chars(e: &mut Engine, s: &str) {
    for c in s.chars() {
        e.key(if c == ' ' { k(KeyKind::Space) } else { Key::ch(c, 0) }).unwrap();
    }
}

/// Ways to type, each with something the engine must hold then: a premise.
fn typing() -> Vec<(&'static str, Layout, fn(&mut Engine), fn(&Engine) -> bool)> {
    fn after(e: &mut Engine, keys: &str) {
        typed(e, &["ㄨㄛˇ"]);
        chars(e, keys);
    }
    fn long(e: &mut Engine, n: usize) {
        for s in long_text().iter().cycle().take(n) {
            press(e, &keys_of(s));
        }
    }
    vec![
        ("two units", Layout::Standard, |e| typed(e, &["ㄇㄧㄥˊ", "ㄊㄧㄢ"]), |e| e.path.len() + e.pred.len() > 0),
        ("unfinished symbols", Layout::Standard, |e| after(e, "au"), |e| e.pend.iter().any(Option::is_some)),
        ("a word picked from the window", Layout::Standard, |e| {
            typed(e, &["ㄐㄧㄣ", "ㄊㄧㄢ"]);
            e.key(k(KeyKind::Down)).unwrap();
            e.pick(1).unwrap();
        }, |e| !e.fixed.is_empty()),
        ("an open window", Layout::Standard, |e| {
            typed(e, &["ㄐㄧㄣ", "ㄊㄧㄢ"]);
            e.key(k(KeyKind::Down)).unwrap();
        }, |e| e.cands.is_some()),
        ("an Up press", Layout::Standard, |e| {
            e.set_key_scheme(1).unwrap();
            typed(e, &["ㄐㄧㄣ", "ㄊㄧㄢ", "ㄊㄧㄢ", "ㄑㄧˋ"]);
            e.key(k(KeyKind::Up)).unwrap();
        }, |e| e.up_run.is_some()),
        ("a pick that is not there, after 68 units", Layout::Standard, |e| {
            long(e, 68);
            e.pick(10_000).unwrap();
        }, |e| e.syls.len() == 68),
        ("an English run", Layout::Standard, |e| drop(press(e, &[Key::ch('H', MOD_SHIFT), Key::ch('i', 0)])), |e| !e.run.is_empty()),
        ("an English run shown in lower case", Layout::Standard, |e| {
            e.set_english_lower_first(true).unwrap();
            press(e, &[Key::ch('H', MOD_SHIFT), Key::ch('i', 0)]);
        }, |e| e.run_lower.is_some()),
        ("a short English word", Layout::Standard, |e| after(e, "ai "), |e| e.last_short.is_some()),
        ("an automatic English word", Layout::Standard, |e| after(e, "on "), |e| e.last_auto.is_some()),
        ("a digit run", Layout::Standard, |e| after(e, "12"), |e| e.d_reuse.max_kept > 0 && e.drun.is_some()),
        ("digits that could be a syllable", Layout::Standard, |e| after(e, "503"), |e| !e.composition_empty()),
        ("a telephone number as the composition reaches its limit", Layout::Standard, |e| {
            e.set_key_scheme(0).unwrap();
            long(e, 118);
            chars(e, "0912345678e");
        }, |e| e.late.is_some() && e.syls.len() < 10),
        ("Double Pinyin", Layout::Flypy, |e| compose(e, 1), |e| e.flypy.holds_text() && e.decode_caches()[1] > 0),
        ("Double Pinyin, an English run shown in lower case", Layout::Flypy, |e| {
            e.set_english_lower_first(true).unwrap();
            press(e, &[Key::ch('H', MOD_SHIFT), Key::ch('i', 0)]);
        }, |e| e.flypy.en_run_lower.is_some()),
        ("Hanyu Pinyin", Layout::Pinyin, |e| compose(e, 2), |e| e.decode_caches()[2] > 0),
        ("Hanyu Pinyin that is no word", Layout::Pinyin, |e| chars(e, "xqzwkv"), |e| e.decode_caches()[2] > 0),
    ]
}

/// The texts and symbol lists that keep their allocation from one composition to the next.
fn texts(e: &mut Engine) -> Vec<(&'static str, &mut String)> {
    let f = &mut e.flypy;
    let mut all = vec![
        ("display", &mut e.display),
        ("typed", &mut e.typed),
        ("run", &mut e.run),
        ("left", &mut e.left),
        ("left_full", &mut e.left_full),
        ("flypy.raw_buf", &mut f.raw_buf),
        ("flypy.trailing_raw", &mut f.trailing_raw),
        ("flypy.preedit_unconfirmed", &mut f.preedit_unconfirmed),
        ("flypy.en_run", &mut f.en_run),
    ];
    all.extend(e.pinyin.texts());
    all
}

/// Those of them with something other than blanks anywhere in the allocation, past the end of the text too: `is_empty` does not see what an emptied
/// string still has in memory.
fn written(e: &mut Engine) -> Vec<&'static str> {
    /// Whether every four bytes of the allocation are those of `blank`.
    fn blank<T>(v: &Vec<T>, blank: u32) -> bool {
        let n = v.capacity() * size_of::<T>();
        let mut copy = vec![std::mem::MaybeUninit::uninit(); n];
        // SAFETY: the vector's allocation has `n` bytes, and nothing writes them here.
        unsafe { bytes::bytes_at(v.as_ptr().cast(), n, &mut copy) }.chunks(4).all(|c| *c == blank.to_ne_bytes()[..c.len()])
    }
    /// The same for a text and zeros.
    fn zeros(s: &String) -> bool {
        let mut copy = vec![std::mem::MaybeUninit::uninit(); s.capacity()];
        // SAFETY: as above.
        unsafe { bytes::bytes_at(s.as_ptr(), s.capacity(), &mut copy) }.iter().all(|&b| b == 0)
    }
    // SAFETY: the two have the same size.
    let none: u32 = unsafe { std::mem::transmute::<Option<char>, u32>(None) };
    let mut found: Vec<&str> = texts(e).into_iter().filter(|(_, s)| !zeros(s)).map(|t| t.0).collect();
    if !blank(&e.pend_prev, none) {
        found.push("pend_prev");
    }
    let (q, kept) = e.d_reuse.lists_seen();
    if !blank(q, 0) {
        found.push("d_reuse.q");
    }
    if !blank(kept, 0) {
        found.push("d_reuse.kept");
    }
    found
}

/// Each of them with something put in and taken off the end again, as Backspace does: the end of the composition overwrites all of it, not only what the
/// text still had.
#[test]
fn an_ended_composition_leaves_no_letter_in_a_buffer() {
    let _one = alone();
    let ends: [(&str, fn(&mut Engine)); 3] = [
        ("reset", |e| drop(e.reset(ResetMode::Discard))),
        ("Esc", |e| while !e.composition_empty() { e.key(k(KeyKind::Esc)).unwrap(); }),
        ("another layout", |e| drop(e.set_layout(Layout::Eten))),
    ];
    for (end, finish) in ends {
        let mut e = app();
        typed(&mut e, &["ㄨㄛˇ"]);
        for (_, s) in texts(&mut e) {
            let keep = s.clone();
            s.push_str("昨天看到的反映");
            s.truncate(keep.len());
        }
        e.pend_prev = vec![[Some('ㄇ'), None, None]];
        e.pend_prev.pop();
        let (q, kept) = e.d_reuse.lists();
        q.push('ㄇ');
        kept.push((7, 7));
        q.pop();
        kept.pop();
        assert_eq!(written(&mut e).len(), 14, "premise: something is left in every buffer: {:?}", written(&mut e));
        finish(&mut e);
        assert_eq!(written(&mut e), [""; 0], "{end}");
    }
}

/// A new left text overwrites the one before it.
#[test]
fn a_new_left_text_overwrites_the_old_one() {
    let _one = alone();
    let mut e = app();
    e.set_left_context("昨天看到的反映");
    let old = (e.left.capacity(), e.left_full.capacity());
    assert!(old.0 > 0 && old.1 > 0, "premise: a left text in both");
    assert_eq!(wiped(|| e.set_left_context("我們")), old.0 + old.1, "both allocations, {old:?}");
}

/// However a composition ends, nothing of it is left in the engine, before any other key and without a trim.
#[test]
fn nothing_typed_is_left_when_a_composition_ends() {
    let _one = alone();
    let ends: [(&str, fn(&mut Engine)); 6] = [
        ("Enter", |e| while !e.composition_empty() { e.key(k(KeyKind::Enter)).unwrap(); }),
        ("Esc", |e| while !e.composition_empty() { e.key(k(KeyKind::Esc)).unwrap(); }),
        ("Backspace", |e| while !e.composition_empty() { e.key(k(KeyKind::Backspace)).unwrap(); }),
        ("reset, commit", |e| drop(e.reset(ResetMode::Commit))),
        ("reset, commit what is finished", |e| drop(e.reset(ResetMode::CommitFinished))),
        ("reset, discard", |e| drop(e.reset(ResetMode::Discard))),
    ];
    let mut found = Vec::new();
    for (what, layout, setup, premise) in typing() {
        for (end, finish) in ends {
            let mut e = app_in(layout);
            e.set_left_context("昨天看到的反映");
            setup(&mut e);
            assert!(premise(&e), "premise: {what}");
            finish(&mut e);
            assert!(e.composition_empty(), "premise: {what}, {end}: closed");
            let (left, letters) = (held(&e), written(&mut e));
            if left.len() + letters.len() > 0 {
                found.push(format!("{what}, {end}: {left:?}, in emptied buffers {letters:?}"));
            }
        }
    }
    assert!(found.is_empty(), "still held:\n{}", found.join("\n"));
}

/// For the fields that `typing` leaves empty when it stops, most of them because only the key at work fills them: a value, over a composition of one unit.
fn put() -> Vec<(&'static str, fn(&mut Engine))> {
    fn reread() -> digit_layer::Reread {
        digit_layer::Reread { keys: vec!['5', '0', '3'], ctx: "我".into(), syl: "ㄓㄢˇ".into(), at: 0, fixed: Vec::new() }
    }
    vec![
        ("unigram_spans", |e| e.unigram_spans = vec![(0, 1)]),
        ("pend_tone", |e| e.pend_tone = Some(2)),
        ("backtick_leader", |e| e.backtick_leader = true),
        ("punct_popup", |e| e.punct_popup = Some(PunctPopup::Leader { ms: false })),
        ("pend_prev", |e| e.pend_prev = vec![[Some('ㄇ'), None, None]]),
        ("pred_sel", |e| e.pred_sel = Some(0)),
        ("pred_chain", |e| e.pred_chain = true),
        ("left_cut", |e| e.left_cut = true),
        ("revert_point", |e| e.revert_point = Some(Box::new((Default::default(), Default::default(), "ai".into())))),
        ("pend_dup", |e| e.pend_dup = 1),
        ("pend_rev", |e| e.pend_rev = true),
        ("pend_plain", |e| e.pend_plain = true),
        ("run_ascii", |e| e.run_ascii = true),
        ("run_rev", |e| e.run_rev = true),
        ("late_in", |e| e.late_in = Some(digit_layer::Late { keys: vec!['8'], before: "0912".chars().collect(), ctx: "我".into(), dup: false })),
        ("reread", |e| e.reread = Some(reread())),
        ("reread_in", |e| e.reread_in = Some(reread())),
        ("lift_caches", |e| e.lift_caches = std::mem::take(&mut e.zhuyin_caches)),
        ("flypy", |e| e.flypy.promoted_mixed = Some(("ai".into(), 1))),
        ("pinyin", |e| e.pinyin.put_pick(true)),
        ("pinyin", |e| e.pinyin.put_pick(false)),
        ("ls_now", |e| e.ls_now = Some((0, "ai".into()))),
        ("la_now", |e| e.la_now = Some((0, "on".into(), "ㄟㄙ".into()))),
        ("ld_now", |e| e.ld_now = Some("503".into())),
        ("forgot", |e| e.forgot = vec![(0, 1)]),
        ("barred", |e| e.barred = vec![Forgotten { reading: vec!["ㄨㄛˇ".into()], word: "我".into(), reach: Reach::Inside, spared: Vec::new() }]),
        ("as_typed", |e| e.as_typed = vec![(0, "ㄨㄛˊ".into())]),
        ("mark", |e| e.mark = Some(0)),
    ]
}

/// The same field by field: whatever one of the ways to type puts into a field, a reset of another composition that holds it takes it away.
#[test]
fn a_reset_takes_every_field() {
    let _one = alone();
    let mut seen = HashSet::new();
    for (what, layout, setup, _) in typing() {
        let mut donor = app_in(layout);
        donor.set_left_context("昨天看到的反映");
        setup(&mut donor);
        for f in held(&donor) {
            let swap = layout_switch::RESET_FIELDS.iter().find(|r| r.0 == f).unwrap().1;
            let mut e = app_in(layout);
            typed(&mut e, if layout == Layout::Standard { &["ㄨㄛˇ"] } else { &[] });
            swap(&mut e, &mut donor);
            assert!(held(&e).contains(&f), "premise: {what}: {f} was put in");
            drop(e.reset(ResetMode::Discard));
            assert_eq!(held(&e), [""; 0], "{what}: {f}");
            swap(&mut app_in(layout), &mut donor);
            seen.insert(f);
        }
    }
    for (f, put) in put() {
        let mut e = app();
        typed(&mut e, &["ㄨㄛˇ"]);
        put(&mut e);
        assert!(held(&e).contains(&f), "premise: {f} was put in");
        drop(e.reset(ResetMode::Discard));
        assert_eq!(held(&e), [""; 0], "{f}");
        seen.insert(f);
    }
    // The commit a pick hands to its own caller, taken before the call returns.
    seen.insert("commit_out");
    let all: Vec<&str> = layout_switch::RESET_FIELDS.iter().map(|r| r.0).filter(|f| !NO_TEXT.contains(f)).collect();
    let unseen: Vec<&str> = all.into_iter().filter(|f| !seen.contains(f)).collect();
    assert_eq!(unseen, [""; 0], "no way to type puts something into these");
}

/// The three cache families: name and layout, a composition, and what is typed on after a trim.
const FAMILIES: [(&str, Layout, &str, &str); 3] = [
    ("Zhuyin", Layout::Standard, "ru0 wu0 wu0 fu4cp3", "cl3ru0 wu0 "),
    ("Double Pinyin", Layout::Flypy, "jntmtmqihf", "hkwoxd"),
    ("Hanyu Pinyin", Layout::Pinyin, "jintiantianqihen", "haowoxiang"),
];

fn compose(e: &mut Engine, family: usize) {
    FAMILIES[family].2.chars().for_each(|c| drop(e.key(if c == ' ' { k(KeyKind::Space) } else { Key::ch(c, 0) }).unwrap()));
}

/// A key and its jobs, run at once: every output it gives.
fn key_and_jobs(e: &mut Engine, key: Key) -> Vec<Output> {
    let mut out = vec![e.key(key).unwrap()];
    if let Some(j) = e.take_rerank_job() {
        out.extend(e.apply_rerank(j.run()).unwrap());
    }
    if let Some(j) = e.take_pred_job() {
        out.extend(e.apply_pred_job(j.run()).unwrap());
    }
    out
}

/// docs/spec/c-abi.md §4.2: a trim with a composition open leaves that composition's decode caches, whichever of the three layouts it is typed in, and
/// the block cache, and takes everything else. What is typed on gives the outputs of an engine that was not trimmed, and the end of the composition takes the caches.
#[test]
fn a_trim_of_an_open_composition_keeps_its_decode_caches_and_the_block_cache_and_nothing_else() {
    let _one = alone();
    for (f, (name, layout, _, more)) in FAMILIES.into_iter().enumerate() {
        let (mut e, mut plain) = (app_in(layout), app_in(layout));
        for e in [&mut e, &mut plain] {
            e.set_left_context("昨天看到的反映");
            compose(e, f);
            drop((e.take_rerank_job().map(|j| j.run()), e.take_pred_job().map(|j| j.run())));
        }
        let m = model(&e);
        fill(&m);
        let held = e.decode_caches();
        assert!(held[f] > 0 && held.iter().filter(|n| **n > 0).count() == 1, "{name}: premise: {held:?} entries, in this layout's caches only");
        let purges = crate::block_cache::PURGES.with(Cell::get);
        e.trim_memory();
        assert_eq!(e.decode_caches(), held, "{name}: exactly the caches of the open composition stay");
        assert_gone(&m, "a trim with a composition open");
        assert!(!m.has_scratch() && crate::block_cache::PURGES.with(Cell::get) == purges, "{name}: the model's buffers go, the block cache stays");
        let mut keys: Vec<Key> = more.chars().map(|c| if c == ' ' { k(KeyKind::Space) } else { Key::ch(c, 0) }).collect();
        keys.extend([k(KeyKind::Backspace), k(KeyKind::Left), k(KeyKind::Down), k(KeyKind::Esc)]);
        for (i, key) in keys.into_iter().chain([k(KeyKind::Enter)]).enumerate() {
            assert!(key_and_jobs(&mut e, key) == key_and_jobs(&mut plain, key), "{name}: key {i} after the trim gives what it gives without one");
        }
        assert!(e.composition_empty() && plain.composition_empty(), "{name}: premise: the composition ended");
        assert_eq!(e.decode_caches(), [0; 3], "{name}: they go with the composition");
        e.trim_memory();
        assert_eq!(crate::block_cache::PURGES.with(Cell::get), purges + 1, "{name}: the first trim after it empties the block cache");
    }
}

/// With nothing open, a trim keeps none of them. No exit leaves any behind, so they are put back by hand here.
#[test]
fn a_trim_with_nothing_open_keeps_no_decode_cache() {
    let _one = alone();
    for (f, (name, layout, _, _)) in FAMILIES.into_iter().enumerate() {
        let mut e = app_in(layout);
        compose(&mut e, f);
        let (zhuyin, flypy) = (std::mem::take(&mut e.zhuyin_caches), std::mem::take(&mut e.flypy_cache));
        let mut pinyin = pinyin_mode::PinyinState::default();
        e.pinyin.swap_caches(&mut pinyin);
        e.key(k(KeyKind::Enter)).unwrap();
        assert!(e.composition_empty() && e.decode_caches() == [0; 3], "{name}: premise: nothing open, nothing kept");
        (e.zhuyin_caches, e.flypy_cache) = (zhuyin, flypy);
        e.pinyin.swap_caches(&mut pinyin);
        assert!(e.decode_caches()[f] > 0, "{name}: premise: put back");
        e.trim_memory();
        assert_eq!(e.decode_caches(), [0; 3], "{name}");
    }
}

/// The same exits while a job holds the row's scratch, with the prefix computed and not kept yet: it keeps nothing when it is done.
#[test]
fn every_exit_takes_the_rows_of_a_running_job() {
    let _one = alone();
    for x in exits() {
        let mut e = app_in(x.layout);
        let m = model(&e);
        e.set_left_context("昨天看到的反映");
        (x.setup)(&mut e);
        fill(&m);
        // Held here as well, so that the engine is not freed inside the job by anything but the exit that frees it.
        let e = Rc::new(RefCell::new(Some(e)));
        let inside = e.clone();
        row_hook::set(At::PrefixComputed, move || (x.exit)(&mut inside.borrow_mut()));
        let r = m.ll_pred(&["天氣", "我們"], &m.key_for_pred("今天下午我們一起去公園散步", 2));
        assert!(!row_hook::is_set(At::PrefixComputed) && r.is_some_and(|r| r.is_ok()), "{}: premise: the exit ran inside the job", x.name);
        assert_gone(&m, x.name);
    }
}

/// A prefix that got shorter leaves the longer one's last rows behind it, and a job stopped by a panic has written rows of no kept length: both are
/// cleared to the last number.
#[test]
fn rows_past_the_kept_length_are_cleared_too() {
    let _one = alone();
    let e = app();
    let m = model(&e);
    let words = ["天氣", "我們"];
    let (long, short) = (m.key_for_pred("今天下午我們一起去公園散步", 2), m.key_for_pred("昨天", 2));
    m.forget_pred_prefix();
    m.ll_pred(&words, &short).unwrap().unwrap();
    let (short_tokens, _, short_values) = m.kept_counts();
    m.ll_pred(&words, &long).unwrap().unwrap();
    m.ll_pred(&words, &short).unwrap().unwrap();
    let (tokens, _, values) = m.kept_counts();
    assert!(tokens == short_tokens && values > short_values, "premise: the longer prefix's rows are still there ({values} against {short_values})");
    m.forget_pred_prefix();
    assert_gone(&m, "a shorter prefix over a longer one");

    row_hook::set(At::PrefixComputed, || panic!("stopped part way"));
    let stopped = catch_unwind(AssertUnwindSafe(|| m.ll_pred(&words, &long)));
    assert!(stopped.is_err(), "premise: the job stopped");
    assert_gone(&m, "a job stopped part way");
}

// ---------- real row jobs ----------

/// The states a real row job is planned in, each left by one call.
fn job_cases() -> Vec<(&'static str, fn(&mut Engine), fn(&mut Engine))> {
    vec![
        ("Backspace over the last symbol", |e| drop(press(e, &[symbol('ㄇ')])), |e| drop(press(e, &[k(KeyKind::Backspace)]))),
        ("Backspace over the last unit", |e| typed(e, &["ㄇㄧㄥˊ"]), |e| drop(press(e, &[k(KeyKind::Backspace)]))),
        ("Esc on unfinished symbols alone", |e| drop(press(e, &[symbol('ㄇ'), symbol('ㄧ')])), |e| drop(press(e, &[k(KeyKind::Esc)]))),
        ("Enter", |e| typed(e, &["ㄇㄧㄥˊ"]), |e| drop(press(e, &[k(KeyKind::Enter)]))),
        ("a trim", |e| typed(e, &["ㄇㄧㄥˊ"]), |e| e.trim_memory()),
    ]
}

#[test]
fn a_row_job_of_a_composition_that_ended_neither_scores_nor_keeps() {
    let _one = alone();
    for (name, setup, exit) in job_cases() {
        let m = model(&app());
        // Control: left alone, the job scores and keeps its prefix.
        let mut e = app();
        e.set_left_context("我想");
        setup(&mut e);
        assert!(row_job(&mut e).run().model_scored() && m.pred_kept_len() > 0, "{name}: premise: the job scores");
        drop(e);

        // Waiting.
        let mut e = app();
        e.set_left_context("我想");
        setup(&mut e);
        let job = row_job(&mut e);
        exit(&mut e);
        drop(e.take_rerank_job());
        assert!(!job.run().model_scored(), "{name}: a waiting job does not score");
        assert_gone(&m, name);

        // Running.
        let mut e = app();
        e.set_left_context("我想");
        setup(&mut e);
        let job = row_job(&mut e);
        let e = Rc::new(RefCell::new(e)); // held here as well: the engine is not freed inside the job
        let inside = e.clone();
        row_hook::set(At::PrefixComputed, move || exit(&mut inside.borrow_mut()));
        drop(job.run());
        assert!(!row_hook::is_set(At::PrefixComputed), "{name}: premise: ended while the job ran");
        assert_gone(&m, name);
    }
}

/// Microsoft Bopomofo keys: three times in a row the front of a long composition is sent while a job waits, and once while one runs. The next row, planned
/// by the same key, still has the model's order, and it is the row of an engine that was given the sent text as its left text.
#[test]
fn sending_the_front_of_a_long_composition_drops_the_rows_and_orders_the_next_one() {
    let _one = alone();
    for running in [false, true] {
        let mut e = app();
        let m = model(&e);
        e.set_key_scheme(1).unwrap();
        e.set_left_context("昨天");
        let (mut sent, mut compared, mut left) = (0, 0, String::from("昨天"));
        for syl in long_text() {
            let keys = keys_of(&syl);
            let (last, first) = keys.split_last().unwrap();
            // The kept rows come from the key before; the job of the last key before the send is held.
            drop(row_job_if_any(&mut e).map(|j| j.run()));
            press(&mut e, first);
            let job = row_job_if_any(&mut e);
            let (o, waiting);
            if running && job.is_some() {
                let cell = Rc::new((RefCell::new(None), RefCell::new(Some(e))));
                let (c, last) = (cell.clone(), *last);
                row_hook::set(At::PrefixComputed, move || {
                    let mut g = c.1.borrow_mut();
                    *c.0.borrow_mut() = Some(g.as_mut().unwrap().key(last).unwrap());
                });
                drop(job.unwrap().run());
                row_hook::clear();
                e = cell.1.borrow_mut().take().unwrap();
                let ran = cell.0.borrow_mut().take();
                o = match ran {
                    Some(o) => o,
                    None => e.key(last).unwrap(), // the job did not reach the model
                };
                waiting = None;
            } else {
                o = e.key(*last).unwrap();
                waiting = job;
            }
            if o.commit.is_empty() {
                continue;
            }
            sent += 1;
            left.push_str(&o.commit);
            assert!(!e.composition_empty(), "premise: the rest stays");
            assert_gone(&m, "the front was sent");
            let next = row_job(&mut e);
            if let Some(j) = waiting {
                assert!(!j.run().model_scored(), "a job planned before the send does not score");
                assert_gone(&m, "a job planned before the send");
            }
            let r = next.run();
            assert!(r.model_scored(), "send {sent}: the row planned by the sending key is ordered by the model");
            let row = e.apply_pred_job(r).unwrap().expect("the row").candidates;

            let mut other = app();
            other.set_key_scheme(1).unwrap();
            other.set_left_context(&left);
            for s in e.syls.clone() {
                press(&mut other, &keys_of(&s));
            }
            if other.display == e.display {
                let r = row_job(&mut other).run();
                assert!(r.model_scored());
                assert!(other.apply_pred_job(r).unwrap().expect("the row").candidates == row, "send {sent}: the same row as an engine that starts there");
                compared += 1;
            }
        }
        assert!(sent >= 3 && compared > 0, "premise: three sends and a comparison, got {sent} and {compared}");
    }
}

fn row_job_if_any(e: &mut Engine) -> Option<PredJob> {
    drop(e.take_rerank_job());
    e.take_pred_job()
}

/// A pick from the prediction row or from the candidate window can send the front too (`apply_pred_at`), and it closes its call before it plans the next
/// row.
#[test]
fn a_pick_that_sends_the_front_drops_the_rows_and_orders_the_next_one() {
    let _one = alone();
    for window in [false, true] {
        let from = if window { "the candidate window" } else { "the row" };
        let mut e = app();
        let m = model(&e);
        e.set_key_scheme(1).unwrap();
        for syl in long_text().iter().take(MS_MAX_SYLLABLES) {
            press(&mut e, &keys_of(syl));
        }
        press(&mut e, &[symbol('ㄇ'), symbol('ㄧ'), symbol('ㄥ')]);
        let o = if window {
            let o = press(&mut e, &[k(KeyKind::Down)]);
            assert!(e.cands.is_some(), "premise: the window is open");
            o
        } else {
            let r = row_job(&mut e).run();
            e.apply_pred_job(r).unwrap().expect("the row")
        };
        fill(&m);
        let epoch = m.pred_epoch();
        let word = if window { "明顯" } else { "明天" };
        let i = o.candidates.iter().position(|w| w == word).expect("premise: the word is in the list");
        let o = e.pick(i).unwrap().unwrap();
        assert!(!o.commit.is_empty() && !o.preedit.is_empty(), "premise: the front is sent, the rest stays");
        assert!(m.pred_epoch() > epoch, "a pick from {from} that sent the front: the epoch moved");
        assert_gone(&m, &format!("a pick from {from} that sent the front"));
        match row_job_if_any(&mut e) {
            Some(job) => assert!(!window && job.run().model_scored(), "the row planned by the pick from the row is ordered by the model"),
            None => assert!(window, "premise: only the pick from the window, whose word ends the typing, plans no row"),
        }
    }
}

// ---------- the chained next-word row ----------

/// An engine with the row's 明天 just picked, and the next words' job in the caller's hands.
fn chained() -> (Engine, PredJob) {
    let mut e = app();
    e.set_left_context("我想");
    press(&mut e, &[symbol('ㄇ'), symbol('ㄧ'), symbol('ㄥ')]);
    let r = row_job(&mut e).run();
    let o = e.apply_pred_job(r).unwrap().expect("the row");
    let i = o.candidates.iter().position(|w| w == "明天").expect("premise: the word is in the row");
    e.pick(i).unwrap().unwrap();
    let job = row_job(&mut e);
    assert!(e.pred_chain && job.plan.qs.iter().any(|q| q.group == PGroup::Next), "premise: a next-word job");
    (e, job)
}

#[test]
fn a_chained_row_left_alone_scores_and_keeps_its_prefix() {
    let _one = alone();
    let (e, job) = chained();
    let before = model(&e).pred_kept_len();
    assert!(job.run().model_scored() && model(&e).pred_kept_len() > before, "the longer text of the pick is kept");
}

#[test]
fn a_chained_row_planned_before_the_engine_is_freed_does_not_score() {
    let _one = alone();
    let other = app(); // keeps the model
    let (e, job) = chained();
    drop(e);
    assert!(!job.run().model_scored());
    assert_gone(&model(&other), "a next-word job after its engine");
}

#[test]
fn a_chained_row_planned_before_a_trim_does_not_score() {
    let _one = alone();
    let (mut e, job) = chained();
    e.trim_memory();
    assert!(!job.run().model_scored());
    assert_gone(&model(&e), "a next-word job after a trim");
}

#[test]
fn a_clear_between_the_live_check_and_the_epoch_check_stops_a_chained_row() {
    let _one = alone();
    let (e, job) = chained();
    let m = model(&e);
    let e = Rc::new(RefCell::new(e)); // held here as well: the engine is not freed inside the job
    let inside = e.clone();
    row_hook::set(At::LiveChecked, move || inside.borrow_mut().set_left_context(""));
    assert!(!job.run().model_scored());
    assert!(!row_hook::is_set(At::LiveChecked), "premise: cleared after the live check");
    assert_gone(&m, "a next-word job cleared part way");
}

// ---------- the left text of a closed composition ----------

/// A left text the shell has just set for the next key survives the settings it sends in between, and that key reads it.
#[test]
fn settings_between_the_left_text_and_the_first_key_do_not_take_it() {
    if !in_own_process!() {
        return;
    }
    let _one = alone();
    // ㄈㄢˇ ㄧㄥˋ is 反映 or 反應 by the left text (docs/spec/decoder.md §4.6).
    let first = |between: bool| {
        // SAFETY: a live handle made and freed here; every output is freed once.
        unsafe {
            let e = open(Layout::Standard);
            let left = std::ffi::CString::new("他沒有反映這件事，我會反映").unwrap();
            assert_eq!(shanjie_engine_set_left_context(e, left.as_ptr()), SHANJIE_OK);
            if between {
                let mut o = std::ptr::null_mut();
                assert_eq!(shanjie_engine_set_profile(e, 0, &mut o), SHANJIE_OK);
                shanjie_output_free(o);
                assert_eq!(shanjie_engine_set_full_width(e, 0, &mut o), SHANJIE_OK);
                shanjie_output_free(o);
            }
            let kept = kept_probe(e).left_chars;
            let mut seen = Vec::new();
            for key in ["ㄈㄢˇ", "ㄧㄥˋ"].iter().flat_map(|s| keys_of(s)) {
                seen.push(call_key(e, key).preedit);
            }
            shanjie_engine_free(e);
            (kept, seen)
        }
    };
    let (kept, seen) = first(true);
    assert!(kept > 0, "the left text is still there for the first key");
    assert!((kept, seen) == first(false), "the same count and texts without the settings");
}

/// A symbol window opened on an empty composition still reads the left text at the pick, as before.
#[test]
fn a_window_on_an_empty_composition_keeps_the_left_text() {
    let _one = alone();
    let mut e = app();
    e.set_key_scheme(2).unwrap();
    assert!(e.set_symbol_menu(&std::fs::read(root().join("data/lexicon/chewing-symbols.dat")).unwrap()));
    e.set_left_context("昨天看到的");
    let o = e.key(Key::ch('`', 0)).unwrap();
    assert!(o.selected.is_some() && e.composition_empty(), "premise: a window on an empty composition");
    assert!(e.kept_probe().left_chars > 0);
}

// ---------- the C functions ----------

/// What the tests read of one output. It holds text, so no `Debug` (R2).
struct Seen {
    commit: String,
    preedit: String,
    open: bool,
}

/// # Safety
/// `o` is an output of the engine not yet freed.
unsafe fn see(o: *mut ShanjieOutput) -> Seen {
    // SAFETY: forwarded caller contract.
    unsafe {
        let text = |p| std::ffi::CStr::from_ptr(p).to_str().unwrap().to_string();
        let s = Seen { commit: text((*o).commit), preedit: text((*o).preedit), open: *(*o).preedit != 0 || (*o).candidate_selected >= 0 };
        shanjie_output_free(o);
        s
    }
}

/// # Safety
/// `e` is a live handle.
unsafe fn call_key(e: *mut ShanjieEngine, key: Key) -> Seen {
    let mut o = std::ptr::null_mut();
    let key = ShanjieKey { kind: key.kind as u32, ch: key.ch as u32, modifiers: key.modifiers };
    // SAFETY: forwarded caller contract.
    unsafe {
        assert_eq!(shanjie_engine_key(e, key, &mut o), SHANJIE_OK);
        see(o)
    }
}

/// # Safety
/// The handle is freed by the caller.
unsafe fn open(layout: Layout) -> *mut ShanjieEngine {
    let mut o = std::ptr::null_mut();
    // SAFETY: a handle just made; the outputs are freed once.
    unsafe {
        let e = from_engine(app_in(layout));
        assert_eq!(shanjie_engine_set_ascii(e, 0, &mut o), SHANJIE_OK);
        shanjie_output_free(o);
        e
    }
}

type Call = unsafe fn(*mut ShanjieEngine, *mut *mut ShanjieOutput) -> i32;

/// Every C function that returns an output, with arguments it accepts.
fn calls() -> Vec<(&'static str, Call)> {
    macro_rules! calls {
        ($($name:ident($($a:expr),*)),* $(,)?) => {
            // SAFETY: the caller gives a live handle and a writable output pointer; the arguments are valid.
            vec![$((stringify!($name), (|e, o| unsafe { $name(e, $($a,)* o) }) as Call)),*]
        };
    }
    fn key(kind: KeyKind) -> ShanjieKey {
        ShanjieKey { kind: kind as u32, ch: 0, modifiers: 0 }
    }
    static SCHEME: &[u8] = include_bytes!("../../../data/lexicon/demote.tsv"); // not a scheme: refused, nothing changes
    calls![
        shanjie_engine_key(key(KeyKind::Backspace)),
        shanjie_engine_key(key(KeyKind::Esc)),
        shanjie_engine_key(key(KeyKind::Enter)),
        shanjie_engine_key(key(KeyKind::Left)),
        shanjie_engine_key(key(KeyKind::Space)),
        shanjie_engine_key(ShanjieKey { kind: KeyKind::Char as u32, ch: 'a' as u32, modifiers: 0 }),
        shanjie_engine_key(ShanjieKey { kind: KeyKind::Char as u32, ch: '6' as u32, modifiers: 0 }),
        shanjie_engine_key(ShanjieKey { kind: KeyKind::Char as u32, ch: '4' as u32, modifiers: 0 }),
        shanjie_engine_insert_symbol("★".as_ptr(), "★".len()),
        shanjie_engine_pick(0),
        shanjie_engine_reset(0),
        shanjie_engine_reset(1),
        shanjie_engine_reset(2),
        shanjie_engine_set_profile(1),
        shanjie_engine_set_demote(0),
        shanjie_engine_set_prediction(0),
        shanjie_engine_set_candidate_vertical(1),
        shanjie_engine_set_candidate_forward(1),
        shanjie_engine_set_selection_keys(1),
        shanjie_engine_set_user_word_marking(1),
        shanjie_engine_set_shuangpin_scheme(1),
        shanjie_engine_set_shuangpin_custom(SCHEME.as_ptr(), SCHEME.len()),
        shanjie_engine_set_layout(1),
        shanjie_engine_set_ctrl_punct(1),
        shanjie_engine_set_shift_punct(1),
        shanjie_engine_set_backtick_key(1),
        shanjie_engine_set_shift_letter(1),
        shanjie_engine_set_symbol_menu(1),
        shanjie_engine_set_space_behavior(1),
        shanjie_engine_set_key_scheme(0),
        shanjie_engine_set_key_scheme(1),
        shanjie_engine_set_vertical_expand(1),
        shanjie_engine_page(1),
        shanjie_engine_set_punct_layout(1),
        shanjie_engine_set_full_width(1),
        shanjie_engine_set_full_width_keys(0),
        shanjie_engine_set_half_punct(1),
        shanjie_engine_set_abbreviation(0),
        shanjie_engine_set_abbreviation(1),
        shanjie_engine_set_candidate_length_cap(1),
        shanjie_engine_set_english(0),
        shanjie_engine_set_english_overwrite(1),
        shanjie_engine_set_english_raw_preedit(1),
        shanjie_engine_set_english_lower_first(1),
        shanjie_engine_set_fuzzy(1),
        shanjie_engine_set_tone3(1),
        shanjie_engine_set_english_key_order(1),
        shanjie_engine_set_english_reversal_guard(1),
        shanjie_engine_set_digit_reorder_zhuyin_first(1),
        shanjie_engine_set_english_auto(0),
        shanjie_engine_set_ascii(1),
        shanjie_engine_set_rerank(0),
        shanjie_engine_set_rerank_level(0),
        shanjie_engine_rerank_apply(taken_rerank()),
        shanjie_engine_pred_apply(taken_row()),
    ]
}

thread_local! {
    static RERANK: Cell<*mut ShanjieRerankJob> = const { Cell::new(std::ptr::null_mut()) };
    static ROW: Cell<*mut ShanjiePredJob> = const { Cell::new(std::ptr::null_mut()) };
}

fn taken_rerank() -> *mut ShanjieRerankJob {
    RERANK.with(Cell::get)
}

fn taken_row() -> *mut ShanjiePredJob {
    ROW.with(Cell::get)
}

/// From every kind of open composition, every C function that returns an output: one that sent text or closed the composition took the kept rows and
/// moved the epoch; a key, a pick, a page or an applied job that did neither left them for the next key.
#[test]
fn every_c_function_closes_its_call() {
    if !in_own_process!() {
        return;
    }
    let _one = alone();
    // The table is complete: each function of the header with an output pointer is in it.
    let header = include_str!("../../include/shanjie.h");
    let names: HashSet<&str> = calls().iter().map(|c| c.0).collect();
    let declared = header.matches("ShanjieOutput **").count();
    assert_eq!(names.len(), declared, "functions with an output in shanjie.h");

    type Setup = unsafe fn(*mut ShanjieEngine);
    unsafe fn all(e: *mut ShanjieEngine, keys: &[Key]) {
        for &key in keys {
            // SAFETY: a live handle.
            let _ = unsafe { call_key(e, key) };
        }
    }
    unsafe fn set(e: *mut ShanjieEngine, f: unsafe extern "C" fn(*mut ShanjieEngine, u32, *mut *mut ShanjieOutput) -> i32, value: u32) {
        let mut o = std::ptr::null_mut();
        // SAFETY: a live handle; the output is freed once.
        unsafe {
            assert_eq!(f(e, value, &mut o), SHANJIE_OK);
            shanjie_output_free(o);
        }
    }
    let states: [(&str, Setup); 7] = [
        // SAFETY (all): a live handle.
        ("unfinished symbols", |e| unsafe { all(e, &[symbol('ㄇ'), symbol('ㄧ')]) }),
        ("one unit", |e| unsafe { all(e, &keys_of("ㄇㄧㄥˊ")) }),
        ("an English run", |e| unsafe { all(e, &[Key::ch('a', MOD_SHIFT)]) }),
        // Two states a setting ends: an abbreviation goes with the setting that reads it, a waiting backtick with the key scheme, the backtick key or
        // the ASCII state.
        ("two initials, abbreviations on", |e| unsafe {
            set(e, shanjie_engine_set_abbreviation, 1);
            all(e, &[symbol('ㄇ'), symbol('ㄊ')]);
        }),
        ("a waiting backtick", |e| unsafe {
            set(e, shanjie_engine_set_key_scheme, 1);
            all(e, &[Key::ch('`', 0)]);
        }),
        ("a digit run", |e| unsafe { all(e, &[Key::ch('1', 0), Key::ch('2', 0)]) }),
        ("31 units, Microsoft Bopomofo keys", |e| unsafe {
            let mut o = std::ptr::null_mut();
            assert_eq!(shanjie_engine_set_key_scheme(e, 1, &mut o), SHANJIE_OK);
            shanjie_output_free(o);
            for s in long_text().iter().take(MS_MAX_SYLLABLES) {
                all(e, &keys_of(s));
            }
            all(e, &[symbol('ㄇ'), symbol('ㄧ')]);
        }),
    ];
    let left = std::ffi::CString::new("昨天看到的").unwrap();
    let (mut closed, mut kept_open) = (HashSet::new(), HashSet::new());
    for (state, setup) in states {
        for (name, call) in calls() {
            if state.starts_with("31 units") && name.contains("_set_") {
                continue; // typing it takes most of this test's time, and no setting sends the front
            }
            // SAFETY: handles, jobs and outputs are made, used and freed once, here, on this thread.
            unsafe {
                let e = open(Layout::Standard);
                assert_eq!(shanjie_engine_set_left_context(e, left.as_ptr()), SHANJIE_OK);
                setup(e);
                let (mut rj, mut pj) = (std::ptr::null_mut(), std::ptr::null_mut());
                assert_eq!(shanjie_engine_rerank_take(e, &mut rj), SHANJIE_OK);
                assert_eq!(shanjie_engine_pred_take(e, &mut pj), SHANJIE_OK);
                if name == "shanjie_engine_rerank_apply" && !rj.is_null() {
                    assert_eq!(shanjie_rerank_run(rj), SHANJIE_OK);
                } else {
                    shanjie_rerank_free(rj);
                    rj = std::ptr::null_mut();
                }
                if !pj.is_null() {
                    assert_eq!(shanjie_pred_run(pj), SHANJIE_OK);
                }
                RERANK.with(|c| c.set(rj));
                ROW.with(|c| c.set(pj));
                let m = shared().tinylm.clone().unwrap();
                fill(&m);
                let before = kept_probe(e);
                let mut o = std::ptr::null_mut();
                let rc = call(e, &mut o);
                shanjie_rerank_free(rj);
                shanjie_pred_free(pj);
                let after = kept_probe(e);
                if rc == SHANJIE_OK && !o.is_null() {
                    let out = see(o);
                    let what = format!("{name} from {state}");
                    if !out.commit.is_empty() || !out.open {
                        assert_eq!((after.tokens, after.token_slots, after.values), (0, 0, 0), "{what}");
                        assert_ne!(after.epoch, before.epoch, "{what}");
                        assert!(out.open || after.left_chars == 0, "{what}: the left text went with the composition");
                        closed.insert(name);
                    } else if !name.contains("_set_") {
                        assert_eq!((after.epoch, after.tokens), (before.epoch, before.tokens), "{what}: kept for the next key");
                        kept_open.insert(name);
                    }
                }
                shanjie_engine_free(e);
            }
        }
    }
    let settings = ["abbreviation", "prediction", "key_scheme", "ascii", "backtick_key"].map(|s| format!("shanjie_engine_set_{s}"));
    for name in ["shanjie_engine_key", "shanjie_engine_insert_symbol", "shanjie_engine_reset"].into_iter().chain(settings.iter().map(String::as_str)) {
        assert!(closed.contains(name), "premise: {name} closed a composition");
    }
    for name in ["shanjie_engine_key", "shanjie_engine_pred_apply"] {
        assert!(kept_open.contains(name), "premise: {name} left one open");
    }
}

/// docs/spec/c-abi.md §4.2: the layout the engine has already changes nothing, so the kept rows, the epoch and the left text stay and a row job that is out
/// still scores, with a composition open or not. Another layout takes all of them.
#[test]
fn the_same_layout_closes_nothing_and_another_one_everything() {
    if !in_own_process!() {
        return;
    }
    let _one = alone();
    let left = std::ffi::CString::new("昨天看到的").unwrap();
    for composing in [false, true] {
        for (layout, same) in [(0, true), (1, false)] {
            let what = format!("layout {layout}, composing {composing}");
            // SAFETY: the handle and the output are made, used and freed once, here, on this thread.
            unsafe {
                let e = open(Layout::Standard);
                assert_eq!(shanjie_engine_set_left_context(e, left.as_ptr()), SHANJIE_OK);
                if composing {
                    for key in keys_of("ㄇㄧㄥˊ") {
                        call_key(e, key);
                    }
                }
                let m = shared().tinylm.clone().unwrap();
                fill(&m);
                let before = kept_probe(e);
                assert!(before.tokens > 0 && before.left_chars > 0, "premise: {what}: something is kept");
                let mut o = std::ptr::null_mut();
                assert_eq!(shanjie_engine_set_layout(e, layout, &mut o), SHANJIE_OK, "{what}");
                let out = see(o);
                let after = kept_probe(e);
                assert_eq!(out.open, composing && same, "{what}: the composition");
                if same {
                    assert_eq!((after.epoch, after.tokens, after.left_chars), (before.epoch, before.tokens, before.left_chars), "{what}: nothing changes");
                } else {
                    assert_eq!((after.tokens, after.token_slots, after.values, after.left_chars), (0, 0, 0, 0), "{what}: all of it goes");
                }
                let scored = m.ll_pred_at(&["天氣", "我們"], &m.key_for_pred("今天下午我們一起去", 2), before.epoch).is_some();
                assert_eq!(scored, same, "{what}: whether a job planned before still scores");
                shanjie_engine_free(e);
            }
        }
    }
}

/// A Pinyin composition has its own copies of the left text (`PinyinState::base`, `base_full`): overwritten when it ends and when the engine goes, open or
/// taken out of the engine by a key that panics.
#[test]
fn a_pinyin_composition_overwrites_its_copies_of_the_left_text() {
    let _g = alone();
    let open = || {
        let mut e = app_in(Layout::Pinyin);
        e.set_left_context("昨天看到的反映");
        press(&mut e, &[Key::ch('n', 0), Key::ch('i', 0)]);
        let (left, base) = (e.left.len() + e.left_full.len(), e.pinyin.left_bytes());
        assert!(left > 0 && base > 0, "premise: {left} bytes of left text, {base} in the composition");
        (e, left, base)
    };
    type End = fn(&mut Engine);
    let ends: [(&str, End); 5] = [
        ("Esc", |e| drop(press(e, &[k(KeyKind::Esc)]))),
        ("Backspace to empty", |e| drop(press(e, &[k(KeyKind::Backspace), k(KeyKind::Backspace)]))),
        ("Space", |e| assert!(!press(e, &[k(KeyKind::Space)]).commit.is_empty(), "premise: it sends")),
        ("reset", |e| drop(e.reset(ResetMode::Discard))),
        ("another layout", |e| drop(e.set_layout(Layout::Standard))),
    ];
    for (what, end) in ends {
        let (mut e, left, base) = open();
        let n = wiped(|| end(&mut e));
        assert!(e.composition_empty() && e.pinyin.left_bytes() == 0, "{what}: the composition ended with its copies");
        assert!(n >= left + base, "{what}: {n} bytes overwritten of {left} + {base}");
    }
    let (e, left, base) = open();
    let n = wiped(|| drop(e));
    assert!(n >= left + base, "engine freed: {n} bytes overwritten of {left} + {base}");
    let (mut e, _, base) = open();
    let st = std::mem::take(&mut e.pinyin);
    assert!(wiped(|| drop(st)) >= base, "a state taken out of its engine");
}

/// The front of a long composition goes after the left text: the text it replaces is overwritten each time.
#[test]
fn sending_the_front_overwrites_the_left_text_it_replaces() {
    let _g = alone();
    let mut e = app();
    e.set_key_scheme(1).unwrap();
    e.set_left_context("昨天看到的反映");
    let mut fronts = 0;
    for syl in long_text() {
        for key in keys_of(&syl) {
            let old = e.left.len() + e.left_full.len();
            let mut sent = false;
            let n = wiped(|| sent = !press(&mut e, &[key]).commit.is_empty());
            if sent {
                fronts += 1;
                assert!(old > 0 && n >= old, "front {fronts}: {n} bytes overwritten of {old}");
            } else {
                assert_eq!(n, 0, "a key that sends nothing overwrites nothing");
            }
        }
    }
    assert!(fronts > 1 && !e.composition_empty(), "premise: {fronts} fronts sent from an open composition");
}
