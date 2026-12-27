//! docs/spec/semantic-rerank.md §6.3 and docs/spec/privacy.md §5.2, with the shipped lexicon and models: a run that uses kept scores gives, to the bit,
//! what a run that scores everything gives (`RerankJob::run_before`); what is kept after a call belongs to the composition as it is then; and every way
//! a composition ends, and every clear, empties the tray of the engine and of the jobs that are out.
use super::super::kept_clear_tests::{alone, exits, in_own_process, k, keys_of, press, root, symbol};
use super::super::*;
use super::{ScoreTray, StretchScore, MAX_STRETCHES};
use crate::ffi::*;
use crate::tinylm::ask_counter;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::AtomicUsize;
use std::sync::OnceLock;

/// What one engine's trays saw: the last pointer of an item may go on any thread, so these are not per thread.
#[derive(Default)]
pub(in crate::engine) struct Counts {
    made: AtomicUsize,
    dropped: AtomicUsize,
    /// Numbers and bytes that were not zero after an item was cleared.
    left_over: AtomicUsize,
    /// Items whose text was not where, or not as large as, it was made.
    moved: AtomicUsize,
    /// Characters of keys that are neither Han nor U+0000.
    odd: AtomicUsize,
}

impl Counts {
    pub(super) fn made(self: &Arc<Self>, item: &mut StretchScore) {
        item.counts = self.clone();
        self.made.fetch_add(1, Ordering::SeqCst);
        self.odd.fetch_add(key_of(item).chars().filter(|&c| c != '\0' && !is_han(c)).count(), Ordering::SeqCst);
    }

    pub(super) fn gone(&self, item: &StretchScore) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
        let left = item.text.iter().filter(|b| **b != 0).count() + item.ends.iter().filter(|e| **e != 0).count() + item.ll.iter().filter(|x| x.to_bits() != 0).count();
        self.left_over.fetch_add(left, Ordering::SeqCst);
        self.moved.fetch_add(usize::from((item.text.as_ptr() as usize, item.text.capacity()) != item.made), Ordering::SeqCst);
    }

    /// Items made so far, once every one of them is gone, cleared, from where it was made, and no key held anything but Han characters and boundaries.
    fn all_gone(&self, what: &str) -> usize {
        let n = |x: &AtomicUsize| x.load(Ordering::SeqCst);
        assert_eq!(n(&self.dropped), n(&self.made), "{what}: every item is gone");
        assert_eq!((n(&self.left_over), n(&self.moved), n(&self.odd)), (0, 0, 0), "{what}: (not cleared, moved, odd characters in keys)");
        n(&self.made)
    }
}

thread_local! {
    /// Run once, in the middle of a job: right before the answer about its `n`-th stretch is kept.
    static INSIDE: RefCell<Option<(usize, Box<dyn FnOnce()>)>> = const { RefCell::new(None) };
}

pub(super) fn keeping(n: usize) {
    let f = INSIDE.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_some_and(|x| x.0 == n) { h.take() } else { None }
    });
    if let Some((_, f)) = f {
        f();
    }
}

fn key_of(x: &StretchScore) -> String {
    String::from_utf8(x.part(0).expect("a key").to_vec()).expect("a key is text")
}

fn cands_of(x: &StretchScore) -> Vec<String> {
    (1..x.ends.len()).map(|i| String::from_utf8(x.part(i).expect("a part").to_vec()).expect("a candidate is text")).collect()
}

fn bits(ll: &[f64]) -> Vec<u64> {
    ll.iter().map(|x| x.to_bits()).collect()
}

/// What the small model is asked about `s`, by its definition: the candidates in the order the rerank sees them, the first `TOPK`.
fn asked_of(s: &Stretch) -> Vec<String> {
    let texts: Vec<String> = s.paths.iter().map(|p| p.iter().map(|w| w.0.as_str()).collect()).collect();
    let order: Vec<usize> = if s.order.is_empty() { (0..texts.len()).collect() } else { s.order.clone() };
    order.into_iter().take(TOPK).map(|i| texts[i].clone()).collect()
}

impl RerankJob {
    /// `run_scoped` as it was before any score was kept, with the scores of each stretch: every stretch asks the model.
    fn run_before(&self) -> (RerankResult, Vec<Option<Vec<f64>>>) {
        let mut lls = Vec::new();
        let mut before = self.left.clone();
        let choices = self
            .stretches
            .iter()
            .map(|s| {
                before.push_str(&s.gap);
                let surfaces: Vec<String> = s.paths.iter().map(|p| p.iter().map(|w| w.0.as_str()).collect()).collect();
                // The rerank's view: `paths` indices in the order the rerank sees them, and the lists in that order.
                let view: Vec<usize> = if s.order.is_empty() { (0..s.paths.len()).collect() } else { s.order.clone() };
                let ng: Vec<f64> = if s.order.is_empty() { s.ng.clone() } else { view.iter().map(|&i| s.ng[i] + s.bonus[i]).collect() };
                let b: Vec<f64> = view.iter().map(|&i| s.b.get(i).copied().unwrap_or(0.0)).collect();
                let masked: Vec<bool> = view.iter().map(|&i| s.masked.get(i).copied().unwrap_or(false)).collect();
                let broken: Vec<u16> = view.iter().map(|&i| s.broken_curated.get(i).copied().unwrap_or(0)).collect();
                let cands: Vec<&str> = view.iter().map(|&i| surfaces[i].as_str()).collect();
                // The key of a boundary-format model depends on the longest candidate the rerank scores (docs/spec/semantic-rerank.md §5.2).
                let key = self.model.key_for_len(&before, cands.iter().take(TOPK).map(|c| c.chars().count()).max().unwrap_or(0));
                let learn = Learning { layer: s.layer, b: b.clone(), scale: self.eps_sinit };
                let alpha = if self.colloquial.is_some() { colloquial::cell(self.level).0 } else { self.params.0 };
                let picked = match &self.colloquial {
                    Some(co) => {
                        let words: Vec<Vec<&str>> = view.iter().map(|&i| s.paths[i].iter().map(|w| w.0.as_str()).collect()).collect();
                        self.model.rerank_colloquial_with_broken(&ng, &cands, &words, &key, co, self.level, &masked, &learn, &broken)
                    }
                    None => self.model.rerank_with_broken(&ng, &cands, &key, self.params, &masked, &learn, &broken),
                };
                // (`paths` index, position in the view, the LLs); an error keeps the decoder's first and is no choice of the model.
                let (pick, at, ll) = match picked {
                    Ok((p, ll)) => match view.get(p) {
                        Some(&i) => (i, p, ll),
                        None => (view[0], 0, ll),
                    },
                    Err(_) => (0, 0, None),
                };
                let sinit_diag = ll.as_ref().and_then(|ll| {
                    let i = b.iter().position(|&b| b > 0.0)?;
                    Some((ng[0] - ng[i], alpha * (ll[0] - ll[i])))
                });
                lls.push(ll);
                let pick = if pick < s.paths.len() { pick } else { 0 };
                before.push_str(&surfaces[pick]);
                let words = if pick == 0 { Vec::new() } else { s.paths[pick].clone() };
                let expect = s.paths[0].iter().map(|w| w.0.clone()).collect();
                let overturned = b.first().is_some_and(|&b0| b0 > 0.0) && b[at] == 0.0;
                Choice { at: s.at, expect, pick, words, key, overturned, sinit_diag }
            })
            .collect();
        (RerankResult { generation: self.generation, choices }, lls)
    }

    fn held(&self) -> Vec<Arc<StretchScore>> {
        self.tray.as_ref().map_or_else(Vec::new, |t| t.items())
    }
}

/// The same choices, everything in them.
fn assert_same(a: &RerankResult, b: &RerankResult, what: &str) {
    assert_eq!(a.choices.len(), b.choices.len(), "{what}: the stretches");
    for (i, (a, b)) in a.choices.iter().zip(&b.choices).enumerate() {
        let diag = |c: &Choice| c.sinit_diag.map(|(x, y)| (x.to_bits(), y.to_bits()));
        assert!(
            (a.at, a.pick, &a.expect, &a.words, &a.key, a.overturned, diag(a)) == (b.at, b.pick, &b.expect, &b.words, &b.key, b.overturned, diag(b)),
            "{what}: stretch {i}: the choice and the key it was made with"
        );
    }
}

/// docs/spec/privacy.md §5.2: at most one item for a stretch; its key is made of the text in front of the stretch as it is now, and its candidates are the
/// stretch's.
fn assert_belongs(kept: &[Arc<StretchScore>], job: &RerankJob, what: &str) {
    assert!(kept.len() <= job.stretches.len().min(MAX_STRETCHES), "{what}: at most one item for a stretch");
    let mut before = job.left.clone();
    for (i, (x, s)) in kept.iter().zip(&job.stretches).enumerate() {
        before += &s.gap;
        let asked = asked_of(s);
        let key = job.model.key_for_len(&before, asked.iter().map(|c| c.chars().count()).max().unwrap());
        assert!((key_of(x), cands_of(x)) == (key, asked), "{what}: item {i} belongs to stretch {i} as it is now");
        before += x.chosen();
    }
}

/// Runs `job` and says how often it asked the model.
fn asks(job: &RerankJob) -> (RerankResult, usize) {
    let before = ask_counter::ASKS.with(Cell::get);
    let r = job.run();
    (r, ask_counter::ASKS.with(Cell::get) - before)
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
        if root().join("data/lm/colloquial.sjlm").is_file() {
            e.load_colloquial(&root().join("data/lm/colloquial.sjlm")).unwrap();
        }
        e.share().unwrap()
    })
}

/// The App's engine without the prediction row: chat, the colloquial term, the rerank at the standard strength.
fn engine_in(layout: Layout) -> Engine {
    let mut e = Engine::new_shared(shared(), layout, None).unwrap();
    e.set_english(true).unwrap();
    e.set_demote(true).unwrap();
    e.set_rerank(true).unwrap();
    e.set_prediction(false).unwrap();
    e.set_today(Some(20_000));
    e
}

fn engine() -> Engine {
    engine_in(Layout::Standard)
}

/// A call as the C interface makes it (`ffi::emit`): the function, then the end of the call. (`Engine::key` and `Engine::pick` end their own.)
fn call(e: &mut Engine, f: impl FnOnce(&mut Engine) -> Output) -> Output {
    let o = f(e);
    e.close_call(!o.commit.is_empty());
    o
}

fn comma(e: &mut Engine) -> Output {
    call(e, |e| e.insert_symbol("，").unwrap().unwrap())
}

/// Runs the waiting job, if there is one, and applies it: what it chose for each stretch.
fn rerank(e: &mut Engine) -> Option<Vec<usize>> {
    let r = e.take_rerank_job()?.run();
    let picks = r.picks();
    e.apply_rerank(r).unwrap();
    Some(picks)
}

/// Types the syllables, `，` for a comma, and runs the job of every call.
fn typed(e: &mut Engine, text: &str) {
    for s in text.split(' ') {
        match s {
            "，" => drop(comma(e)),
            s => drop(press(e, &keys_of(s))),
        }
        rerank(e);
    }
}

fn items(e: &Engine) -> Vec<Arc<StretchScore>> {
    e.tray.as_ref().map_or_else(Vec::new, |t| t.items())
}

fn scores(e: &Engine) -> usize {
    e.kept_probe().scores
}

/// 「今天和王小明吃飯，很好」
const WANG: &str = "ㄐㄧㄣ ㄊㄧㄢ ㄏㄢˋ ㄨㄤˊ ㄒㄧㄠˇ ㄇㄧㄥˊ ㄔ ㄈㄢˋ ， ㄏㄣˇ ㄏㄠˇ";

// ---------- the same results ----------

/// What the driver does with the job of a call.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    /// Runs and is applied.
    Apply,
    /// Runs; nobody comes for the result.
    Run,
    /// Is taken, and runs only after the next call.
    Late,
    /// Never runs: the next key came first.
    Skip,
}

/// Two engines typed in step: one keeps scores, one scores everything every time.
struct Two {
    on: Engine,
    off: Engine,
    late: Option<RerankJob>,
    calls: usize,
    jobs: usize,
    /// Stretches that took kept scores, and those of them whose candidates are not in the decoder's order.
    reused: usize,
    reused_reordered: usize,
    /// Jobs of a composition of more than 61 units.
    long: usize,
    sent_and_open: usize,
}

impl Two {
    fn new(set: impl Fn(&mut Engine)) -> Two {
        let [on, mut off] = [(); 2].map(|_| {
            let mut e = engine();
            set(&mut e);
            e
        });
        off.no_scores = true;
        Two { on, off, late: None, calls: 0, jobs: 0, reused: 0, reused_reordered: 0, long: 0, sent_and_open: 0 }
    }

    /// Both engines at once, for what gives no output: nothing may be kept behind it.
    fn quietly(&mut self, f: impl Fn(&mut Engine)) {
        f(&mut self.on);
        f(&mut self.off);
        assert!(self.on.tray.is_none(), "call {}: nothing kept", self.calls);
    }

    fn call(&mut self, what: Job, f: impl Fn(&mut Engine) -> Output) -> Output {
        self.calls += 1;
        let at = format!("call {}", self.calls);
        let was = self.on.generation;
        let (a, b) = (f(&mut self.on), f(&mut self.off));
        assert!(a == b, "{at}: the same output");
        self.sent_and_open += usize::from(!a.commit.is_empty() && !self.on.composition_empty());
        let decoded = self.on.generation != was;
        if let Some(j) = self.late.take() {
            // Taken before this call and running only now: what it finds out belongs to nobody any more, if the call decoded.
            let r = j.run();
            assert_same(&r, &j.run_before().0, &at);
            assert!(!decoded || j.kept_scores() == (0, 0), "{at}: a job of an earlier composition keeps nothing");
        }
        let (on, off) = (self.on.take_rerank_job(), self.off.take_rerank_job());
        assert_eq!(on.is_some(), off.is_some(), "{at}: a job");
        let (Some(on), Some(off)) = (on, off) else {
            assert!(!decoded || self.on.tray.is_none(), "{at}: no stretch to keep anything for");
            return a;
        };
        assert!(off.tray.is_none() && self.off.tray.is_none(), "premise: the other engine keeps nothing");
        assert!(matches!((&self.on.tray, &on.tray), (Some(x), Some(y)) if Arc::ptr_eq(x, y)), "{at}: one tray for the engine and its newest job");
        let kept = on.held();
        assert!(a.commit.is_empty() || kept.is_empty(), "{at}: nothing kept of a composition that sent text");
        assert_belongs(&kept, &off, &at);
        if what == Job::Skip {
            return a;
        }
        self.jobs += 1;
        self.long += usize::from(self.on.syls.len() > 61);
        if what == Job::Late {
            self.late = Some(on);
            return a;
        }
        let (want, lls) = off.run_before();
        let (r, asked) = asks(&on);
        assert_same(&r, &want, &at);
        let now = on.held();
        assert_eq!(now.len(), want.choices.len().min(MAX_STRETCHES), "{at}: an item for every stretch");
        for (i, x) in now.iter().enumerate() {
            assert!(key_of(x) == want.choices[i].key && cands_of(x) == asked_of(&off.stretches[i]), "{at}: item {i}: what was asked");
            assert_eq!(bits(&x.ll), bits(lls[i].as_deref().unwrap_or(&[])), "{at}: item {i}: the scores, to the bit");
        }
        let hits: Vec<bool> = kept.iter().zip(&now).map(|(x, y)| !y.ll.is_empty() && x.scores(&key_of(y), &cands_of(y).iter().map(String::as_str).collect::<Vec<_>>(), y.omit_eos).is_some()).collect();
        let hit = hits.iter().filter(|h| **h).count();
        assert_eq!(asked + hit, lls.iter().flatten().count(), "{at}: every stretch the model is needed for is asked or answered from the tray, not both");
        self.reused += hit;
        self.reused_reordered += hits.iter().zip(&off.stretches).filter(|(h, s)| **h && !s.order.is_empty()).count();
        if what == Job::Apply {
            assert!(self.on.apply_rerank(r).unwrap() == self.off.apply_rerank(want).unwrap(), "{at}: the same output of the rerank");
        }
        a
    }

    fn key(&mut self, what: Job, key: Key) -> Output {
        self.call(what, |e| e.key(key).unwrap())
    }

    /// Ends every composition and the engines; the items made.
    fn end(mut self) -> usize {
        self.late = None;
        let counts = self.on.score_counts.clone();
        drop(self);
        counts.all_gone("the end")
    }
}

struct Rnd(u64);
impl Rnd {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// (text, syllables) of the public sentences typed by hand (eval/dev/user-typing.txt).
fn sentences() -> &'static Vec<(String, Vec<String>)> {
    static S: OnceLock<Vec<(String, Vec<String>)>> = OnceLock::new();
    S.get_or_init(|| {
        let f = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
        let row = |l: &str| {
            let v: Vec<&str> = l.split('|').collect();
            (v[1].to_string(), v[2].split(' ').map(String::from).collect())
        };
        f.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(row).collect()
    })
}

/// A left text that holds the first two candidates of what `rows` are typed as: the pairs of both get the
/// weight of docs/spec/semantic-rerank.md §3.1.1, so the pool has an order of its own, and the first two stay close enough for the model to be asked.
fn rivals(rows: &[&(String, Vec<String>)]) -> String {
    let mut texts = Vec::new();
    for r in rows {
        let mut e = engine();
        let mut last = None;
        for syl in &r.1 {
            press(&mut e, &keys_of(syl));
            last = e.take_rerank_job().or(last);
        }
        texts.extend(last.iter().flat_map(|j| asked_of(&j.stretches[0]).into_iter().take(2)));
    }
    last_chars(&texts.join("，"), 64)
}

/// Types `rows` as one composition with a comma between them, and runs one job in `one_in`; between the syllables, one time in `edits`, something else:
/// deleting, moving, re-picks, other settings, a clear, another left text, Esc.
fn play(t: &mut Two, rows: &[&(String, Vec<String>)], rnd: &mut Rnd, one_in: u64, edits: u64, learning: bool) {
    let next = |rnd: &mut Rnd| if rnd.below(one_in) > 0 { Job::Skip } else { [Job::Apply, Job::Apply, Job::Apply, Job::Run, Job::Late, Job::Skip][rnd.below(6) as usize] };
    for (n, (_, syls)) in rows.iter().enumerate() {
        if n > 0 {
            let job = next(rnd);
            if rnd.below(2) == 0 {
                t.call(job, comma);
            } else {
                t.key(job, Key::ch(',', MOD_SHIFT));
            }
        }
        for syl in syls {
            let job = next(rnd);
            for key in keys_of(syl) {
                t.key(job, key);
            }
            if edits == 0 || rnd.below(edits) != 0 {
                continue;
            }
            let k = |t: &mut Two, kind, n| (0..n).for_each(|_| drop(t.key(job, Key::new(kind))));
            match rnd.below(16) {
                0..=2 => k(t, KeyKind::Backspace, 1 + rnd.below(3)),
                3 => k(t, KeyKind::Left, 1 + rnd.below(12)),
                4 | 5 => k(t, KeyKind::End, 1),
                6 => {
                    // Another candidate for the word at the cursor.
                    k(t, KeyKind::Down, 1 + rnd.below(4));
                    k(t, KeyKind::Enter, 1);
                }
                7 => {
                    k(t, KeyKind::Home, 1);
                    k(t, KeyKind::Right, rnd.below(8));
                }
                8 => k(t, KeyKind::Delete, 1),
                9 => {
                    let p = if rnd.below(2) == 0 { Profile::Chat } else { Profile::Formal };
                    t.call(job, |e| call(e, |e| e.set_profile(p).unwrap()));
                }
                10 => {
                    let l = [RerankLevel::Conservative, RerankLevel::Standard, RerankLevel::Aggressive][rnd.below(3) as usize];
                    t.call(job, |e| call(e, |e| e.set_rerank_level(l).unwrap()));
                }
                11 => t.quietly(Engine::trim_memory),
                12 => {
                    let left = ["", "昨天下午我們", "他說：我在公司，"][rnd.below(3) as usize];
                    t.quietly(|e| e.set_left_context(left));
                }
                13 if learning => {
                    let read = !t.on.learning_read;
                    t.quietly(|e| e.set_learning_read(read));
                }
                14 => {
                    k(t, KeyKind::Down, 1); // a window stays open while a job runs
                    k(t, KeyKind::Esc, 1);
                }
                15 => k(t, KeyKind::Esc, 1),
                _ => {}
            }
        }
    }
    for kind in [KeyKind::Enter, KeyKind::Enter, KeyKind::Esc, KeyKind::Esc, KeyKind::Esc] {
        if !t.on.composition_empty() {
            t.key(Job::Apply, Key::new(kind));
        }
    }
    assert!(t.on.composition_empty() && t.on.tray.is_none(), "the composition ended, nothing kept");
}

/// Random typing in step: every output, choice and score is the one of an engine that keeps nothing. `compositions` for each group; `short`: of short clauses.
fn change_nothing(short: bool, compositions: usize, seed: u64) {
    let tmp = std::env::temp_dir().join(format!("shanjie-stretch-scores-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let dirs = ["on", "off"].map(|d| tmp.join(d));
    let all = sentences();
    let rows: Vec<&(String, Vec<String>)> = all.iter().filter(|r| !short || r.1.len() <= 9).collect();
    let mut rnd = Rnd(seed);
    let (mut calls, mut jobs, mut reused, mut reordered, mut long, mut open) = (0, 0, 0, 0, 0, 0);
    // One group: key scheme, learning, a left text that holds candidates of what is typed (`rivals`), clauses of a composition, one in so many jobs runs, an
    // edit after one in so many syllables. The last goes past the freeze at 61 characters and to the limit.
    for (scheme, learns, itself, clauses, one_in, edits) in
        [(0, false, false, 4, 1, 5), (1, true, false, 4, 1, 5), (2, false, true, 3, 1, 0), (0, true, true, 3, 1, 9), (1, false, false, 24, if short { 4 } else { 1 }, 40)]
    {
        let mut t = Two::new(|e| {
            e.set_key_scheme(scheme).unwrap();
        });
        if learns {
            for (e, d) in [(&mut t.on, &dirs[0]), (&mut t.off, &dirs[1])] {
                std::fs::create_dir_all(d).unwrap();
                e.learning_open(d).unwrap();
                e.set_learning(true);
            }
        }
        for c in 0..if clauses > 4 { compositions.div_ceil(3) } else { compositions * (1 + usize::from(itself)) } {
            let at = rnd.below(rows.len() as u64) as usize;
            let some: Vec<_> = rows.iter().cycle().skip(at).take(clauses).copied().collect();
            let left = if itself {
                rivals(&some)
            } else {
                ["", "昨天下午我們", "我在公司，他說："][c % 3].to_string()
            };
            t.on.set_left_context(&left);
            t.off.set_left_context(&left);
            play(&mut t, &some, &mut rnd, one_in, edits, learns);
        }
        (calls, jobs, reused, reordered, long, open) =
            (calls + t.calls, jobs + t.jobs, reused + t.reused, reordered + t.reused_reordered, long + t.long, open + t.sent_and_open);
        assert!(t.end() > 0, "premise: something was kept");
    }
    println!("{calls} calls, {jobs} reranks, {reused} stretches took kept scores, {reordered} of them reordered; {long} reranks of more than 61 units; {open} calls sent text and left more open");
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(jobs >= 300 && reused >= 150 && reordered >= 50 && long >= 10, "premise: enough of each");
}

#[test]
fn kept_scores_change_nothing() {
    change_nothing(true, 3, 0x5eed);
}

/// The same at length, whole sentences: run by hand (`--ignored`).
#[test]
#[ignore]
fn kept_scores_change_nothing_at_length() {
    for seed in [11, 29] {
        change_nothing(false, 6, seed);
    }
}

// ---------- what is asked again ----------

/// `n` sentences from the one that is `first`: with these four the model is needed for every stretch, and it changes a word of the first.
fn from(first: &str, n: usize) -> &'static [(String, Vec<String>)] {
    let i = sentences().iter().position(|r| r.0 == first).expect("the sentence is in eval/dev/user-typing.txt");
    &sentences()[i..i + n]
}
const FOUR: &str = "提示詞寫得好";

/// Runs and applies the waiting job: how often it asked the model, how often it would have with nothing kept, and what it chose.
fn ask(e: &mut Engine) -> (usize, usize, Vec<usize>) {
    let j = e.take_rerank_job().expect("premise: a job");
    let (r, asked) = asks(&j);
    let full = j.run_before().1.iter().flatten().count();
    let picks = r.picks();
    e.apply_rerank(r).unwrap();
    (asked, full, picks)
}

/// A sentence with three commas asks the model at most once a key, for the stretch that is typed in; so do the keys that decode nothing in between, and a
/// word the model changed in front. In the middle of the text every stretch behind the cursor has another text in front of it after each key: all are asked.
#[test]
fn only_the_changed_stretch_is_asked_again() {
    let mut e = engine();
    e.set_left_context("昨天下午我們");
    let (mut most, mut changed_in_front) = (0, false);
    let mut one = |e: &mut Engine| {
        if e.rerank_job.is_none() {
            return;
        }
        let (asked, full, picks) = ask(e);
        assert!(asked <= 1, "{asked} of {full} stretches asked");
        most = most.max(full);
        changed_in_front |= picks.split_last().is_some_and(|(_, front)| front.iter().any(|&p| p > 0));
    };
    for (i, (_, syls)) in from(FOUR, 4).iter().enumerate() {
        if i > 0 {
            comma(&mut e);
            one(&mut e);
        }
        for syl in syls {
            let keys = keys_of(syl);
            let (last, symbols) = keys.split_last().unwrap();
            for &key in symbols {
                let had = scores(&e);
                press(&mut e, &[key]);
                assert!(e.rerank_job.is_none() && scores(&e) == had, "an unfinished symbol leaves what is kept");
            }
            press(&mut e, &[*last]);
            one(&mut e);
        }
    }
    assert!(most == 4 && changed_in_front, "premise: the model is needed for all four stretches, and changed a word in one that is not the last");
    // Into the first stretch: typing there, and deleting it again.
    press(&mut e, &[k(KeyKind::Home)]);
    assert_eq!(scores(&e), 4, "moving the cursor leaves what is kept");
    for _ in 0..2 {
        press(&mut e, &keys_of("ㄊㄚ"));
        let (asked, full, _) = ask(&mut e);
        assert!(asked == full && full == 4, "typed in front: {asked} of {full} asked");
    }
    for _ in 0..2 {
        press(&mut e, &[k(KeyKind::Backspace)]);
        let (asked, full, _) = ask(&mut e);
        assert!(asked == full && full == 4, "deleted in front: {asked} of {full} asked");
    }
    press(&mut e, &[k(KeyKind::End)]);
    for syl in ["ㄉㄜ˙", "ㄊㄚ"] {
        press(&mut e, &keys_of(syl));
        let (asked, full, _) = ask(&mut e);
        assert!(asked <= 1 && full >= 3, "at the end again: {asked} of {full} asked");
    }
    let counts = e.score_counts.clone();
    drop(e);
    counts.all_gone("the end");
}

/// A character that is deleted is in no item when the key returns, also not in the key of a stretch behind it whose own candidates are what they were.
#[test]
fn a_deleted_character_leaves_no_key() {
    for (gone, left) in [('和', 8), ('明', 5)] {
        let mut e = engine();
        e.set_left_context("");
        typed(&mut e, WANG);
        assert_eq!(e.display, "今天和王小明吃飯，很好", "premise");
        let kept = items(&e);
        assert!(kept.len() == 2 && kept.iter().any(|x| cands_of(x)[0].contains(gone)) && key_of(&kept[1]).contains(gone), "premise: {gone} is in the first stretch and in the key of the second");
        for _ in 0..left {
            press(&mut e, &[k(KeyKind::Left)]);
        }
        press(&mut e, &[k(KeyKind::Backspace)]);
        let j = e.take_rerank_job().expect("premise: a job");
        assert!(!e.display.contains(gone), "premise: {gone} is deleted");
        assert!(gone != '和' || asked_of(&j.stretches[1]) == cands_of(&kept[1]), "premise: the second stretch has the candidates it had");
        assert_eq!((scores(&e), j.kept_scores()), (0, (0, 0)), "nothing kept has {gone} in it");
    }
}

/// Two stretches with the same candidates: an item stays with the stretch it is about, whatever is deleted in front.
#[test]
fn equal_stretches_keep_their_own_item() {
    let mut e = engine();
    e.set_left_context("昨天下午我們，");
    typed(&mut e, "ㄊㄚ ， ㄊㄚ ，");
    let kept = items(&e);
    assert!(kept.len() == 2 && cands_of(&kept[0]) == cands_of(&kept[1]), "premise: two stretches with the same candidates");
    assert_eq!([key_of(&kept[0]), key_of(&kept[1])], ["昨天下午我們\0", "昨天下午我們\0他\0"], "premise: and two keys");
    drop(kept);
    press(&mut e, &[k(KeyKind::Home)]);
    for n in [1, 2] {
        press(&mut e, &[k(KeyKind::Delete)]);
        let j = e.take_rerank_job().expect("premise: a job");
        let (now, _) = j.run_before();
        assert_eq!(now.choices.len(), 1, "premise: one stretch is left");
        let kept = items(&e);
        assert!(kept.len() <= 1, "Delete {n}: at most one item for one stretch");
        assert!(kept.iter().all(|x| key_of(x) == now.choices[0].key), "Delete {n}: and its key is the stretch's");
    }
}

/// An item with the candidates of a stretch and another key, or with the same text cut in other places, is not that stretch's: the job asks the model, and
/// the next key drops it.
#[test]
fn the_same_candidates_under_another_key_are_asked_again() {
    let mut e = engine();
    e.set_left_context("昨天下午我們");
    for (i, (_, syls)) in from(FOUR, 3).iter().enumerate() {
        if i > 0 {
            typed(&mut e, "，");
        }
        typed(&mut e, &syls.join(" "));
    }
    let kept = items(&e);
    let (key, cands) = (key_of(&kept[1]), cands_of(&kept[1]));
    assert!(kept.len() == 3 && kept[1].ll.len() == cands.len(), "premise: three stretches, the second scored");
    // The first character of the first candidate behind the key instead.
    let cut = cands[0].chars().next().unwrap().len_utf8();
    let mut other_cut = cands.clone();
    other_cut[0].drain(..cut);
    let wrong = [("another key", "昨天下午他們".to_string(), cands.clone()), ("the same text, cut elsewhere", format!("{key}{}", &cands[0][..cut]), other_cut)];
    for (what, key, cands) in wrong {
        let cands: Vec<&str> = cands.iter().map(String::as_str).collect();
        // Scores that would make the last candidate win.
        let ll: Vec<f64> = (0..cands.len()).map(|i| i as f64 * 100.0).collect();
        // In the tray of a job that waits.
        press(&mut e, &keys_of("ㄊㄚ"));
        let j = e.take_rerank_job().expect("premise: a job");
        j.tray.as_ref().unwrap().keep(1, &key, &cands, Some(&ll), 0, false);
        let (r, asked) = asks(&j);
        let (want, lls) = j.run_before();
        assert_same(&r, &want, what);
        assert_eq!((asked, lls.iter().flatten().count()), (2, 3), "{what}: asked about the second stretch and the one typed in");
        // Behind a stretch that is as it was; the job of the next key does not run.
        e.tray.as_ref().unwrap().keep(1, &key, &cands, Some(&ll), 0, false);
        assert_eq!(scores(&e), 3, "premise: put in");
        press(&mut e, &keys_of("ㄊㄚ"));
        assert_eq!(scores(&e), 1, "{what}: dropped, and what is behind it with it");
        rerank(&mut e);
        assert_eq!(scores(&e), 3, "premise: and all three kept again");
    }
}

/// What a job scored is kept whether its result is applied or not: every stretch keeps its first candidate, a window is open, the cursor is in the
/// prediction row, or the next key has come already.
#[test]
fn scores_stay_without_an_apply() {
    let two = from("再請它照格式輸出", 2);
    for what in ["applied", "a window is open", "in the prediction row", "replaced by the next key"] {
        let mut e = engine();
        e.set_prediction(what.contains("row")).unwrap();
        e.set_left_context("昨天下午我們");
        typed(&mut e, &two[0].1.join(" "));
        comma(&mut e);
        drop(e.take_rerank_job()); // nothing of the first stretch as it is now
        e.forget_scores();
        press(&mut e, &keys_of(&two[1].1[0]));
        let j = e.take_rerank_job().expect("premise: a job");
        let (last, symbols) = (keys_of(&two[1].1[1]), 1);
        if what.contains("row") {
            press(&mut e, &last[..symbols]);
            press(&mut e, &[k(KeyKind::Tab)]);
            assert!(e.pred_sel.is_some(), "premise: {what}");
        } else if what.contains("window") {
            press(&mut e, &[k(KeyKind::Down)]);
            assert!(e.cands.is_some(), "premise: {what}");
        }
        assert_eq!(scores(&e), 0, "premise: nothing kept yet");
        let r = j.run();
        if what != "replaced by the next key" {
            let o = e.apply_rerank(r).unwrap();
            assert!(what == "applied" || o.is_none(), "premise: {what}: not applied");
        }
        if what.contains("window") || what.contains("row") {
            press(&mut e, &[k(KeyKind::Esc)]);
        }
        assert_eq!(e.syls.len(), two[0].1.len() + 2, "premise: the composition is as it was");
        press(&mut e, if what.contains("row") { &last[symbols..] } else { &last });
        let j = e.take_rerank_job().expect("premise: a job");
        let first = |j: &RerankJob| j.held().first().is_some_and(|x| !x.ll.is_empty());
        assert!(first(&j), "{what}: the first stretch is not asked about again");
        let (r, asked) = asks(&j);
        let (want, lls) = j.run_before();
        assert_same(&r, &want, what);
        assert!(lls[0].is_some() && asked < lls.iter().flatten().count().max(1) + usize::from(lls[1].is_none()), "{what}: {asked} asked");
    }
}

/// Other candidates for a word, from the window or from the prediction row, freeze every word outside it: nothing is a stretch any more, so nothing is kept.
/// New stretches are kept again.
#[test]
fn a_pick_drops_every_score() {
    for row in [false, true] {
        let what = if row { "a word from the prediction row" } else { "a candidate of the window" };
        let mut e = engine();
        e.set_prediction(row).unwrap();
        e.set_left_context("昨天下午我們");
        typed(&mut e, WANG);
        assert_eq!(scores(&e), 2, "premise: two stretches");
        let o = if row {
            press(&mut e, &[symbol('ㄇ'), symbol('ㄧ'), symbol('ㄥ')])
        } else {
            press(&mut e, &[k(KeyKind::Home), k(KeyKind::Down)])
        };
        assert!(o.total > 1 && scores(&e) == 2, "premise: {what}: something to pick");
        e.pick(1).unwrap().expect("premise: picked");
        assert_eq!(scores(&e), 0, "{what}: nothing kept");
        assert_eq!(e.rerank_job.as_ref().map_or((0, 0), RerankJob::kept_scores), (0, 0), "{what}: nor given to a job");
        press(&mut e, &[k(KeyKind::End)]);
        typed(&mut e, &format!("， {}", from(FOUR, 1)[0].1.join(" ")));
        assert!(scores(&e) > 0, "{what}: a new stretch is kept");
    }
}

/// docs/spec/keys-and-composition.md §5.3: when the last stretch gets longer than the model's window its first words freeze within the key. The stretches in
/// front of it are as they were: they are never asked again. A stretch behind the one typed in goes, as at every key there.
#[test]
fn the_head_freeze_keeps_the_stretches_before_it() {
    let long: Vec<String> = sentences().iter().skip(4).flat_map(|r| r.1.clone()).take(75).collect();
    for behind in [false, true] {
        let mut e = engine();
        e.set_left_context("昨天下午我們");
        let two = from("再請它照格式輸出", 2);
        typed(&mut e, &format!("{} ， {} ，", two[0].1.join(" "), two[1].1.join(" ")));
        assert!(items(&e).iter().filter(|x| !x.ll.is_empty()).count() == 2, "premise: two stretches, both scored");
        let mut to_type = long.iter();
        if behind {
            // 「A，B，C，D」 with the cursor behind C.
            typed(&mut e, "ㄊㄚ ， ㄊㄚ");
            press(&mut e, &[k(KeyKind::Left), k(KeyKind::Left)]);
        }
        let (mut froze, mut checked) = (0, 0);
        while let Some(syl) = to_type.next() {
            let fixed = e.fixed.len();
            press(&mut e, &keys_of(syl));
            let now_froze = e.fixed.len() > fixed;
            froze += usize::from(now_froze);
            let Some(j) = e.take_rerank_job() else { continue };
            let want = asked_of(&j.stretches[0]);
            let kept = j.held();
            assert_eq!(kept.len(), 2, "exactly the two stretches in front are kept (froze: {now_froze}, one behind: {behind})");
            assert!(cands_of(&kept[0]) == want && kept.iter().all(|x| !x.ll.is_empty()), "with their scores");
            drop(kept);
            // Most jobs only pass by: a run about 60 characters takes its time.
            if now_froze || e.syls.len() % 9 == 0 {
                let (r, asked) = asks(&j);
                assert!(asked <= if behind { 2 } else { 1 }, "{asked} asked (froze: {now_froze}, one behind: {behind})");
                assert_same(&r, &j.run_before().0, "past the freeze");
                checked += 1;
            }
        }
        assert!(froze > 0 && checked > froze && e.syls.len() > 90, "premise: {froze} freezes in {} units", e.syls.len());
    }
}

/// The most stretches a composition can have, each a single syllable: one item for each, up to the last key before the limit.
#[test]
fn at_most_one_item_for_a_stretch() {
    let mut e = engine();
    e.set_left_context("昨天下午我們");
    let mut last = None;
    loop {
        for key in keys_of("ㄗㄞˋ").into_iter().chain([Key::ch(',', MOD_SHIFT)]) {
            let o = press(&mut e, &[key]);
            if !o.commit.is_empty() {
                assert!(key.ch == ',' && scores(&e) == 0, "the comma that reaches the limit sends everything");
                // The last job but one had them all, and gives what a job without them gives.
                let j: RerankJob = last.take().expect("premise: a job");
                assert_eq!(j.stretches.len(), MAX_STRETCHES, "premise");
                assert_same(&j.run(), &j.run_before().0, "at the limit");
                return;
            }
            let Some(j) = e.take_rerank_job() else { continue };
            assert_belongs(&j.held(), &j, "typing");
            let (_, asked) = asks(&j);
            assert!(asked <= 1 && scores(&e) == j.stretches.len(), "{asked} asked, {} items for {} stretches", scores(&e), j.stretches.len());
            last = Some(j);
        }
    }
}

// ---------- every exit ----------

/// Something the open composition has kept, by hand: for a way out that is reached with nothing scored.
fn put_in(e: &mut Engine) {
    if e.tray.is_none() {
        let mut t = ScoreTray::new(Vec::new());
        t.counts = e.score_counts.clone();
        e.tray = Some(Arc::new(t));
    }
    let t = e.tray.as_ref().unwrap();
    t.keep(t.held().0, "昨天", &["今天", "金天"], Some(&[-1.0, -2.0]), 0, false);
}

/// Every way out of a composition, and a trim and another model with one open: the tray of the engine is gone, and the tray of the job that was out is empty.
#[test]
fn every_exit_takes_the_scores() {
    let _one = alone();
    // Reached with nothing to score: with no unit, with one word, or in a layout that keeps nothing.
    let by_hand = |x: &super::super::kept_clear_tests::Exit| {
        x.layout != Layout::Standard
            || ["empty composition", "set empty", "over the last", "unfinished symbols"].iter().any(|w| x.name.contains(w))
    };
    let mut natural = 0;
    for x in exits() {
        let mut e = Engine::new_shared(shared(), x.layout, None).unwrap();
        e.set_english(true).unwrap();
        e.set_demote(true).unwrap();
        e.set_rerank(true).unwrap();
        e.set_left_context("昨天看到的反映");
        (x.setup)(&mut e);
        if !by_hand(&x) && !x.name.contains("limit") {
            typed(&mut e, "， ㄊㄚ ， ㄊㄚ");
        }
        let mut job = e.take_rerank_job();
        if let Some(j) = &job {
            j.run();
        }
        if job.is_none() && !by_hand(&x) {
            // `typed` ran it: the tray is still the engine's.
            press(&mut e, &keys_of("ㄉㄜ˙"));
            job = e.take_rerank_job();
        }
        if by_hand(&x) {
            put_in(&mut e);
        } else {
            natural += 1;
            assert!(scores(&e) > 0 && job.as_ref().is_some_and(|j| j.kept_scores() == e.tray.as_ref().unwrap().held()), "{}: premise: kept, and a job that is out", x.name);
        }
        let (tray, counts) = (e.tray.clone().unwrap(), e.score_counts.clone());
        assert!(tray.held().0 > 0, "{}: premise: something is kept", x.name);
        let mut e = Some(e);
        (x.exit)(&mut e);
        assert_eq!(tray.held(), (0, 0), "{}: the tray is empty, whoever holds it", x.name);
        if let Some(e) = &e {
            let p = e.kept_probe();
            assert_eq!((p.scores, p.score_chars), (0, 0), "{}: the engine", x.name);
        }
        if let Some(j) = &job {
            j.run();
            assert_eq!(j.kept_scores(), (0, 0), "{}: the job that was out puts nothing back", x.name);
        }
        drop((e, job, tray));
        assert!(counts.all_gone(x.name) > 0, "{}: premise", x.name);
    }
    assert!(natural >= 8, "premise: {natural} of the ways out with scores that were typed");
}

/// A clear while a composition is open, or its end.
type Clear = (&'static str, fn(&mut Engine, &Path));
fn clears() -> Vec<Clear> {
    vec![
        ("a trim", |e, _| e.trim_memory()),
        ("a trim that fails in the model", |e, _| {
            ask_counter::TRIM_PANICS.with(|t| t.set(true));
            assert!(catch_unwind(AssertUnwindSafe(|| e.trim_memory())).is_err(), "premise: the trim failed");
        }),
        ("another left text", |e, _| e.set_left_context("他說")),
        ("an empty left text", |e, _| e.set_left_context("")),
        ("the learning file no longer read", |e, _| {
            assert!(e.learning_read, "premise");
            e.set_learning_read(false);
        }),
        ("the learning file opened", |e, dir| {
            e.learning_open(dir).unwrap();
        }),
        ("the learning file cleared", |e, _| e.learning_clear().unwrap()),
        // What the user added (docs/spec/user-words.md): the file opened, a word removed, all of them gone.
        ("the words of the user opened", |e, dir| assert!(e.user_words_open(dir).is_none())),
        ("a word of the user removed", |e, _| drop(e.user_word_remove("ㄊㄚ ㄊㄚ", "他踏"))),
        ("the words of the user cleared", |e, _| drop(e.user_words_clear())),
        ("the n-gram model loaded", |e, _| e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap()),
        ("another small model", |e, _| {
            let m = e.tinylm.clone();
            e.set_tinylm(m);
        }),
        // Every path that sends text clears it on its own too (`what_a_send_leaves_open_starts_with_nothing_kept`); the end of the call does not count on it.
        ("a call that sent text and left the composition open", |e, _| e.close_call(true)),
        ("Esc", |e, _| drop(press(e, &[k(KeyKind::Esc)]))),
        ("Enter", |e, _| drop(press(e, &[k(KeyKind::Enter)]))),
        ("reset", |e, _| drop(call(e, |e| e.reset(ResetMode::Discard)))),
        ("another layout", |e, _| drop(call(e, |e| e.set_layout(Layout::Flypy)))),
    ]
}

/// docs/spec/privacy.md §5.2: when a clear returns, neither the engine nor a job that waits or has run holds a score, whether or not somebody came for its
/// result; a job that is running at that moment lets go when it ends; and none of them, run once more, puts anything back.
#[test]
fn a_job_after_a_clear_puts_nothing_back() {
    let dir = std::env::temp_dir().join(format!("shanjie-score-clears-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, clear) in clears() {
        for state in ["waiting", "running", "done", "done, nobody comes", "run again"] {
            let what = format!("{name}, a job {state}");
            let mut e = engine();
            e.learning_open(&dir).unwrap();
            e.set_left_context("昨天下午我們，");
            typed(&mut e, "ㄊㄚ ， ㄊㄚ ，");
            press(&mut e, &keys_of("ㄊㄚ"));
            let j = Rc::new(e.take_rerank_job().expect("premise: a job"));
            let counts = e.score_counts.clone();
            assert!(scores(&e) == 2 && j.kept_scores().0 == 2, "{what}: premise: two stretches are kept, for the engine and the job");
            let e = Rc::new(RefCell::new(e));
            let mut result = None;
            match state {
                "waiting" => {}
                "running" => {
                    // In the middle of the run, with the first two answers kept.
                    let (inside, job, dir, at) = (e.clone(), j.clone(), dir.clone(), what.clone());
                    INSIDE.with(|h| {
                        *h.borrow_mut() = Some((2, Box::new(move || {
                            let mut e = inside.borrow_mut();
                            clear(&mut e, &dir);
                            assert_eq!((scores(&e), job.kept_scores()), (0, (0, 0)), "{at}: when the clear returns");
                        })));
                    });
                    result = Some(j.run());
                    assert!(INSIDE.with(|h| h.borrow().is_none()), "{what}: premise: cleared inside the job");
                }
                _ => {
                    result = Some(j.run());
                    assert_eq!(j.kept_scores().0, 3, "{what}: premise: all three kept");
                }
            }
            if state != "running" {
                clear(&mut e.borrow_mut(), &dir);
            }
            let kept = |when: &str| assert_eq!((scores(&e.borrow()), j.kept_scores()), (0, (0, 0)), "{what}: {when}");
            kept("after the clear");
            if state != "done, nobody comes" {
                if let Some(r) = result.take() {
                    e.borrow_mut().apply_rerank(r).unwrap();
                    kept("after the result was applied or refused");
                }
            }
            if matches!(state, "waiting" | "run again") {
                let r = j.run();
                assert_same(&r, &j.run_before().0, &what);
                kept("after the job ran");
            }
            drop((result, j));
            // Nothing is left to hold: every item that was made is gone and was cleared.
            let e = Rc::try_unwrap(e).ok().expect("the engine");
            assert!(e.into_inner().closed_and_dropped(), "{what}");
            assert!(counts.all_gone(&what) >= 2, "{what}: premise");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

impl Engine {
    /// Frees the engine; whether it kept no score at that moment.
    fn closed_and_dropped(self) -> bool {
        self.tray.is_none()
    }
}

/// A key that reaches the limit sends the composition while keys of a digit run still wait; within the call they start the next one. That one starts with
/// nothing kept, also when its first stretch asks what the first stretch of the sent one asked.
#[test]
fn what_a_send_leaves_open_starts_with_nothing_kept() {
    for scheme in [0, 1, 2] {
        let mut e = engine();
        e.set_key_scheme(scheme).unwrap();
        e.set_left_context("");
        let digits = |e: &mut Engine| "123456".chars().map(|c| press(e, &[Key::ch(c, 0)])).last().unwrap();
        digits(&mut e);
        typed(&mut e, "，");
        // Stretches of nine units; only the last job runs.
        while e.syls.len() < MAX_SYLLABLES - 2 {
            if e.syls.len() % 9 == 8 {
                comma(&mut e);
            } else {
                press(&mut e, &keys_of("ㄗㄞˋ"));
            }
            assert_eq!(e.composition_empty(), false, "premise: not sent yet");
        }
        e.take_rerank_job().expect("premise: a job").run();
        let kept = items(&e);
        assert!(kept.len() > 5, "premise: {} stretches are kept", kept.len());
        let o = digits(&mut e);
        assert!(!o.commit.is_empty() && !o.preedit.is_empty(), "premise: key scheme {scheme}: sent, and more is open: {}", e.syls.len());
        let j = e.take_rerank_job().expect("premise: a job");
        let now = j.run_before().0;
        assert!((key_of(&kept[0]), cands_of(&kept[0])) == (now.choices[0].key.clone(), asked_of(&j.stretches[0])), "premise: key scheme {scheme}: the same question as before");
        assert_eq!((scores(&e), j.kept_scores()), (0, (0, 0)), "key scheme {scheme}: nothing of what was sent is kept");
        j.run();
        assert!(j.tray.is_some() && scores(&e) == 1, "key scheme {scheme}: the new composition keeps its own");
    }
}

/// 「公園在很好」 with 公園 picked and 很好 frozen behind it, and one more syllable at the end: the decode lets the frozen word go, tries the syllables as one
/// stretch, and freezes it again, all within the key. 在 is a stretch before and after it, so its item stays.
#[test]
fn a_syllable_beside_a_frozen_word_keeps_the_stretch_before_it() {
    let mut e = engine();
    e.set_left_context("昨天下午我們");
    typed(&mut e, "ㄍㄨㄥ ㄩㄢˊ ㄏㄣˇ ㄏㄠˇ");
    press(&mut e, &[k(KeyKind::Home), k(KeyKind::Down), k(KeyKind::Down), k(KeyKind::Enter), k(KeyKind::Home), k(KeyKind::Right), k(KeyKind::Right)]);
    typed(&mut e, "ㄗㄞˋ");
    let fixed = |e: &Engine| e.fixed.iter().map(|f| (f.start, f.end)).collect::<Vec<_>>();
    assert!(scores(&e) == 1 && !items(&e)[0].ll.is_empty() && fixed(&e) == [(0, 2), (3, 5)], "premise: one free stretch between two words, scored");
    press(&mut e, &[k(KeyKind::End)]);
    let decodes = e.decodes;
    press(&mut e, &keys_of("ㄗㄡˇ"));
    assert!(e.decodes > decodes + 1 && fixed(&e) == [(0, 2), (3, 5)], "premise: decoded more than once, and frozen again");
    assert_eq!(scores(&e), 1, "the stretch in front keeps its item");
    let (asked, full, _) = ask(&mut e);
    assert!(asked < full.max(1), "and is not asked about again: {asked} of {full}");
}

/// A call that does not end as a C function does (Rust's own `insert_symbol`), and the layouts whose composition is one stretch: no job has a tray.
#[test]
fn a_job_with_no_tray_scores_everything() {
    let mut e = engine();
    e.set_left_context("昨天下午我們");
    typed(&mut e, &from(FOUR, 1)[0].1.join(" "));
    e.insert_symbol("，").unwrap().unwrap();
    let j = e.take_rerank_job().expect("premise: a job");
    assert!(j.tray.is_none(), "the call has not ended");
    let (r, asked) = asks(&j);
    assert_same(&r, &j.run_before().0, "no tray");
    assert_eq!(asked, 1, "asked");
    press(&mut e, &keys_of("ㄊㄚ"));
    assert!(e.take_rerank_job().is_some_and(|j| j.tray.is_some()), "the next key ends its call");
    for (layout, keys) in [(Layout::Flypy, "jntmtmqihf"), (Layout::Pinyin, "jintiantianqihen")] {
        let mut e = engine_in(layout);
        let mut jobs = 0;
        for c in keys.chars() {
            press(&mut e, &[Key::ch(c, 0)]);
            jobs += usize::from(e.take_rerank_job().is_some_and(|j| {
                j.run();
                assert!(j.tray.is_none(), "one stretch, another one after every key");
                true
            }));
            assert!(e.tray.is_none());
        }
        assert!(jobs > 0, "premise: jobs");
    }
}

/// docs/spec/semantic-rerank.md §2.4, §6.3: scores made with a product that left its usual path answer the question they were made for and are not used
/// again: the next job asks once more.
#[test]
fn scores_of_a_fallback_are_not_used_again() {
    let mut arms: Vec<(&str, Engine, bool, bool)> = Vec::new();
    let load = |mode| {
        let mut e = Engine::new_with_mode(&root().join("data/lexicon"), Layout::Standard, None, mode).unwrap();
        e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap(); // its own: the failures below are no other test's
        e.set_demote(true).unwrap();
        e.set_rerank(true).unwrap();
        e.set_prediction(false).unwrap();
        e
    };
    let memory = load(AssetMode::MemoryFirst);
    if memory.tinylm.as_ref().unwrap().logits_backend() == crate::tinylm::LogitsBackend::Sme {
        arms.push(("an SME product failed", memory, true, false));
        arms.push(("an SME product failed, speed first", load(AssetMode::SpeedFirst), true, false));
    }
    if cfg!(target_vendor = "apple") {
        arms.push(("a slab was refused", load(AssetMode::SpeedFirst), false, true));
    }
    if arms.is_empty() {
        println!("SKIPPED: no product falls back on this machine");
    }
    for (what, mut e, sme, slabs) in arms {
        let m = e.tinylm.clone().unwrap();
        e.set_left_context("昨天下午我們");
        let two = from("再請它照格式輸出", 2);
        typed(&mut e, &format!("{} ，", two[0].1.join(" ")));
        let (last, front) = two[1].1.split_last().unwrap();
        typed(&mut e, &front.join(" "));
        press(&mut e, &keys_of(last));
        let j = e.take_rerank_job().expect("premise: a job");
        m.fail_products(sme, slabs);
        let (r, asked) = asks(&j);
        let shown = j.run_before();
        m.fail_products(false, false);
        assert_same(&r, &shown.0, what);
        let kept: Vec<usize> = j.held().iter().map(|x| x.ll.len()).collect();
        assert!(asked == 1 && kept[0] > 0 && kept[1] == 0, "{what}: {asked} asked; scores kept: {kept:?}");
        e.apply_rerank(r).unwrap();
        // The same two stretches: only the second is asked about.
        comma(&mut e);
        let j = e.take_rerank_job().expect("premise: a job");
        assert_eq!(j.kept_scores().0, 2, "{what}: premise: both stretches are as they were");
        let (r, asked) = asks(&j);
        let (want, lls) = j.run_before();
        assert_same(&r, &want, what);
        assert_eq!(asked, 1, "{what}: asked once more");
        assert_eq!(bits(&j.held()[1].ll), bits(lls[1].as_ref().unwrap()), "{what}: the scores of the usual path");
    }
}

/// A panic while the tray was locked: it is as good as before for the keys, the jobs and the clear.
#[test]
fn a_poisoned_tray_still_clears() {
    let mut e = engine();
    e.set_left_context("昨天下午我們，");
    typed(&mut e, "ㄊㄚ ， ㄊㄚ ，");
    let poison = |t: &ScoreTray| {
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _held = t.items.lock();
            panic!("injected");
        }));
        assert!(r.is_err() && t.items.is_poisoned(), "premise: poisoned");
    };
    poison(e.tray.as_ref().unwrap());
    press(&mut e, &keys_of("ㄊㄚ"));
    let j = e.take_rerank_job().expect("premise: a job");
    assert_eq!(j.kept_scores().0, 2, "a key hands on what is kept");
    poison(j.tray.as_ref().unwrap());
    let (r, asked) = asks(&j);
    assert_same(&r, &j.run_before().0, "poisoned");
    assert!(asked <= 1 && j.kept_scores().0 == 3, "a job uses it and puts its answers in");
    let counts = e.score_counts.clone();
    e.trim_memory();
    assert_eq!((scores(&e), j.kept_scores()), (0, (0, 0)), "a clear clears it");
    drop((e, j));
    counts.all_gone("poisoned");
}

/// An item's text is made at its full size and never moves, and what `Drop` sees of it is zero.
#[test]
fn an_item_never_moves_and_is_cleared() {
    let e = engine();
    let mut t = ScoreTray::new(Vec::new());
    t.counts = e.score_counts.clone();
    let cands = ["明天早上我要先去銀行辦事", "明", "", "明天"];
    t.keep(0, "昨天下午我們\0", &cands, Some(&[-1.5, f64::MIN_POSITIVE, 0.0, -0.0]), 3, false);
    let x = t.items().remove(0);
    assert_eq!((x.text.as_ptr() as usize, x.text.capacity()), x.made, "where it was made");
    assert_eq!((key_of(&x).as_str(), cands_of(&x), x.chosen()), ("昨天下午我們\0", cands.map(String::from).to_vec(), "明天"));
    assert_eq!(x.scores("昨天下午我們\0", &cands, false).map(bits), Some(bits(&[-1.5, f64::MIN_POSITIVE, 0.0, -0.0])));
    assert!(x.scores("昨天下午我們\0", &cands, true).is_none(), "different omit_eos must miss");
    assert!(x.scores("昨天下午我們", &cands, false).is_none() && x.scores("昨天下午我們\0", &cands[..3], false).is_none());
    // Not behind a gap, and not past the last place.
    t.keep(2, "昨天", &["今天"], None, 0, false);
    assert_eq!(t.held().0, 1);
    for i in 1..MAX_STRETCHES + 3 {
        t.keep(i, "昨天", &["今天"], None, 0, false);
    }
    assert_eq!(t.held().0, MAX_STRETCHES);
    drop(x);
    t.close();
    t.keep(0, "昨天", &["今天"], None, 0, false);
    assert_eq!(t.held(), (0, 0), "closed for good");
    assert_eq!(e.score_counts.all_gone("a tray"), MAX_STRETCHES + 5);
}

/// Through the C functions: a punctuation mark, a setting and a key each end their call, so the job of each has what the ones before it scored.
#[test]
fn the_c_interface_hands_the_scores_on() {
    if !in_own_process!() {
        return;
    }
    type Out = *mut *mut ShanjieOutput;
    let e = from_engine(engine());
    // SAFETY: handles, jobs and outputs are made, used and freed once, here, on this thread.
    unsafe {
        // What a call kept for its job, and what the job holds after its run; `None` without a job.
        let after = |f: &dyn Fn(Out) -> i32| {
            let (mut o, mut j) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(f(&mut o), SHANJIE_OK);
            shanjie_output_free(o);
            assert_eq!(shanjie_engine_rerank_take(e, &mut j), SHANJIE_OK);
            if j.is_null() {
                return None;
            }
            let had = kept_job_probe(j).0;
            assert_eq!(shanjie_rerank_run(j), SHANJIE_OK);
            let has = kept_job_probe(j);
            let p = kept_probe(e);
            assert!((p.scores, p.score_chars) == has && has.1 > 0, "one tray");
            let mut o = std::ptr::null_mut();
            shanjie_engine_rerank_apply(e, j, &mut o);
            shanjie_output_free(o);
            shanjie_rerank_free(j);
            Some((had, has.0))
        };
        let key = |key: Key| after(&|o| shanjie_engine_key(e, ShanjieKey { kind: key.kind as u32, ch: key.ch as u32, modifiers: key.modifiers }, o));
        let two = from("再請它照格式輸出", 2);
        for syl in &two[0].1 {
            keys_of(syl).into_iter().for_each(|x| {
                key(x);
            });
        }
        let mark = "，";
        assert_eq!(after(&|o| shanjie_engine_insert_symbol(e, mark.as_ptr(), mark.len(), o)), Some((1, 1)), "a mark behind the first stretch");
        let last = keys_of(&two[1].1[0]).into_iter().map(key).last().unwrap();
        assert_eq!(last, Some((1, 2)), "a syllable of the second");
        assert_eq!(after(&|o| shanjie_engine_set_rerank_level(e, 2, o)), Some((2, 2)), "a setting that changes no candidate");
        assert_eq!(shanjie_engine_trim_memory(e), SHANJIE_OK);
        assert_eq!(kept_probe(e).scores, 0, "a trim");
        shanjie_engine_free(e);
    }
}

/// SJTL0007 (`[EOS]`) × `#638` kept-scores contract:
/// (1) memoized run matches fresh `run_before()` bit-for-bit on choices, keys (using V7 `ctx - 2 - n`
///     budget), and LLs while skipping already-scored stretches (`asked` drops);
/// (2) same key with reordered candidates does NOT reuse LLs;
/// (3) changing left context, switching models (`set_tinylm`), `trim_memory`, and `reset` drop and
///     zero all kept scores.
#[test]
fn v7_eos_kept_scores_match_fresh_and_respect_order_context_and_clear() {
    let v7_bytes = std::fs::read(root().join("eval/golden/tinylm-tiny/tiny-int8-v7.sjtl")).unwrap();
    let v7 = Arc::new(TinyLm::parse(&v7_bytes).unwrap());
    assert!(v7.use_eos(), "premise: SJTL0007 model");

    let mut e = engine();
    e.set_tinylm(Some(v7.clone()));
    e.set_left_context("昨天下午我們，");
    typed(&mut e, "ㄊㄚ ， ㄊㄚ ，");
    assert_eq!(scores(&e), 2, "premise: first two stretches kept under SJTL0007");

    // Typing a third stretch reuses the first two V7 stretches' kept scores bit-for-bit.
    press(&mut e, &keys_of("ㄊㄚ"));
    let j = e.take_rerank_job().expect("premise: a job");
    assert_eq!(j.kept_scores().0, 2, "two kept V7 stretches handed to next job");
    assert_belongs(&j.held(), &j, "v7 before run");
    let (r, asked) = asks(&j);
    let (want, lls) = j.run_before();
    assert_same(&r, &want, "v7 memo vs fresh");
    assert!(asked <= 1, "v7 memo must skip first two stretches, asked={asked}");
    let held = j.held();
    assert_eq!(held.len(), 3, "all three V7 stretches kept after run");
    for (i, item) in held.iter().enumerate() {
        if let Some(ref want_ll) = lls[i] {
            assert_eq!(bits(&item.ll), bits(want_ll), "v7 stretch {i} LL bit-for-bit");
        }
    }

    // Same key with reordered candidates must NOT reuse LLs.
    let item0 = &held[0];
    let key0 = key_of(item0);
    let cands0 = cands_of(item0);
    assert!(cands0.len() >= 2, "premise: at least 2 candidates");
    let refs0: Vec<&str> = cands0.iter().map(String::as_str).collect();
    assert!(item0.scores(&key0, &refs0, item0.omit_eos).is_some(), "exact key + order hits");
    assert!(item0.scores(&key0, &refs0, !item0.omit_eos).is_none(), "different omit_eos must miss");
    let mut rev_refs = refs0.clone();
    rev_refs.swap(0, 1);
    assert!(item0.scores(&key0, &rev_refs, item0.omit_eos).is_none(), "reordered candidates must miss");
    assert!(item0.scores(&format!("{key0}一"), &refs0, item0.omit_eos).is_none(), "changed key must miss");

    // Changing left context clears kept scores.
    let counts = e.score_counts.clone();
    drop((held, j));
    e.set_left_context("今天早上他們，");
    assert_eq!(scores(&e), 0, "changing left context clears kept V7 scores");

    // Re-populate, then verify model switch (`set_tinylm`) clears kept scores.
    typed(&mut e, "ㄊㄚ ，");
    assert!(scores(&e) >= 1, "premise: repopulated");
    e.set_tinylm(Some(v7.clone()));
    assert_eq!(scores(&e), 0, "model switch clears kept V7 scores");

    // Re-populate, then verify `trim_memory` and `reset` clear and zero all items.
    typed(&mut e, "ㄊㄚ ，");
    assert!(scores(&e) >= 1, "premise: repopulated before trim");
    e.trim_memory();
    assert_eq!(scores(&e), 0, "trim_memory clears kept V7 scores");
    typed(&mut e, "ㄊㄚ ，");
    assert!(scores(&e) >= 1, "premise: repopulated before reset");
    let _ = e.reset(ResetMode::Discard);
    assert_eq!(scores(&e), 0, "reset clears kept V7 scores");
    drop(e);
    counts.all_gone("v7 eos kept scores");
}

/// How many rows the model computes with and without kept scores, by the size of the composition: ten compositions of up to eight public sentences each. Run by
/// hand (`--ignored --nocapture`); nothing depends on the numbers.
#[test]
#[ignore]
fn count_the_rows() {
    let file = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let left: Vec<String> = file.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.split('|').next().unwrap().to_string()).collect();
    let mut t = Two::new(|e| {
        e.set_english(false).unwrap();
        e.set_abbreviation(false).unwrap();
        e.set_tone3(true).unwrap();
    });
    // (jobs, rows of a run that scores everything, rows of the run)
    let mut bins = [(0usize, 0usize, 0usize); 3];
    let rows_of = |f: &mut dyn FnMut()| {
        let before = ask_counter::ROWS.with(Cell::get);
        f();
        ask_counter::ROWS.with(Cell::get) - before
    };
    let mut calls = 0;
    let mut step = |e: &mut Engine, f: &dyn Fn(&mut Engine) -> Output| {
        calls += 1;
        f(e);
        let Some(j) = e.take_rerank_job() else { return };
        let bin = &mut bins[match e.syls.len() { 0..=31 => 0, 32..=61 => 1, _ => 2 }];
        let mut r = None;
        bin.0 += 1;
        bin.2 += rows_of(&mut || r = Some(j.run()));
        bin.1 += rows_of(&mut || drop(j.run_before()));
        e.apply_rerank(r.unwrap()).unwrap();
    };
    let e = &mut t.on;
    for (rows, left) in sentences().chunks(8).zip(left.iter().step_by(8)) {
        e.set_left_context(left);
        for (i, (_, syls)) in rows.iter().enumerate() {
            if i > 0 {
                step(e, &comma);
            }
            for key in syls.iter().flat_map(|s| keys_of(s)) {
                step(e, &|e| e.key(key).unwrap());
            }
        }
        step(e, &|e| e.key(k(KeyKind::Enter)).unwrap());
        assert!(e.composition_empty(), "premise: sent");
    }
    println!("{calls} calls");
    for (name, (jobs, all, some)) in ["at most 31 units", "32 to 61", "more than 61"].iter().zip(bins) {
        println!("{name}: {jobs} jobs, rows {all} -> {some} ({:.1}% fewer)", 100.0 * (1.0 - some as f64 / all.max(1) as f64));
    }
}
