//! `Engine::set_layout` against an engine built with the new layout (docs/spec/c-abi.md §4.2): an engine that was used in one layout and switched
//! gives the same output, jobs and learned records, key for key, as a new engine of the other layout with the same settings and a copy of the same
//! learning file. Real lexicon, models and packs (data/); fails loudly without them, never skips. The key sequences are random with fixed seeds.
use super::*;
use crate::flypy::ShuangpinScheme;
use crate::learn::Record;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

const LAYOUTS: [Layout; 4] = [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin];
/// The day every engine here lives in.
const TODAY: i64 = 20_000;

fn name(l: Layout) -> &'static str {
    ["standard", "eten", "double-pinyin", "pinyin"][l as usize]
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

/// splitmix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

// ---- engines ----

fn from_files(layout: Layout, mask: u32, mode: AssetMode) -> Engine {
    let lm = root().join("data/lm");
    let mut e = Engine::new_with_mode(&root().join("data/lexicon"), layout, Some((&root().join("data/packs"), mask)), mode).unwrap();
    e.load_lm(&lm.join("bigram.sjlm")).unwrap();
    e.load_tinylm(&lm.join("tinylm.sjtl")).unwrap();
    e.load_colloquial(&lm.join("colloquial.sjlm")).unwrap();
    e
}

/// Loaded parts to build engines from quickly, one set per mode. The small model counts the jobs in flight and keeps the prediction row's prefix, so
/// engines that are compared never have a set in common (a difference between them would not show), and no two tests do (one's jobs would hold the
/// other's rows back).
#[derive(Default)]
struct Parts([OnceLock<Shared>; 2]);

impl Parts {
    fn build(&self, layout: Layout, mask: u32, mode: AssetMode) -> Engine {
        let shared = self.0[mode as usize].get_or_init(|| from_files(Layout::Standard, 0, mode).share().unwrap());
        Engine::new_shared(shared, layout, Some((&root().join("data/packs"), mask))).unwrap()
    }
    /// The engine the tests of one mode and one pack mask use.
    fn usual(&self, layout: Layout) -> Engine {
        self.build(layout, 29, AssetMode::MemoryFirst)
    }
}

/// A folder of its own under the temporary folder, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("shanjie-layout-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn copy(&self) -> Dir {
        let to = Dir::new();
        for f in std::fs::read_dir(&self.0).unwrap().map(|f| f.unwrap().path()).filter(|f| f.is_file()) {
            std::fs::copy(&f, to.0.join(f.file_name().unwrap())).unwrap();
        }
        to
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---- settings ----

/// A Double Pinyin scheme of the user's own: the Microsoft one with the second keys `j`, `k` and `l` going round.
fn custom_scheme() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| {
        let ms = ShuangpinScheme::builtin_microsoft();
        let initials: Vec<String> = ms.iter_initials().map(|(k, b)| format!("\"{k}\":\"{b}\"")).collect();
        let zero: Vec<String> = ms.iter_zero_starts().map(|k| format!("\"{k}\"")).collect();
        let pairs: Vec<String> = ms
            .iter_pairs()
            .map(|((a, b), bodies)| {
                let b = match b {
                    'j' => 'k',
                    'k' => 'l',
                    'l' => 'j',
                    b => b,
                };
                let bodies: Vec<String> = bodies.iter().map(|b| format!("\"{b}\"")).collect();
                format!("\"{a}{b}\":[{}]", bodies.join(","))
            })
            .collect();
        format!(r#"{{"format":"shanjie.shuangpin.v1","initials":{{{}}},"zero_starts":[{}],"pairs":{{{}}}}}"#, initials.join(","), zero.join(","), pairs.join(","))
    })
}

fn scheme_of(value: u32) -> Arc<ShuangpinScheme> {
    match value {
        2 => Arc::new(ShuangpinScheme::from_bytes(custom_scheme().as_bytes()).unwrap()),
        id => ShuangpinScheme::builtin(id).unwrap(),
    }
}

/// Every setting a shell can send, with the value it usually has, the others, and the call.
const SETTINGS: &[(&str, u32, &[u32], fn(&mut Engine, u32))] = &[
    ("profile", 0, &[1], |e, v| drop(e.set_profile(if v == 0 { Profile::Chat } else { Profile::Formal }).unwrap())),
    ("rerank", 1, &[0], |e, v| drop(e.set_rerank(v == 1).unwrap())),
    ("rerank_level", 1, &[0, 2], |e, v| drop(e.set_rerank_level(RerankLevel::from_code(v).unwrap()).unwrap())),
    ("prediction", 1, &[0], |e, v| drop(e.set_prediction(v == 1).unwrap())),
    ("candidate_vertical", 0, &[1], |e, v| drop(e.set_candidate_vertical(v == 1).unwrap())),
    ("candidate_forward", 0, &[1], |e, v| drop(e.set_candidate_forward(v == 1).unwrap())),
    ("ctrl_punct", 0, &[1], |e, v| drop(e.set_ctrl_punct(v == 1).unwrap())),
    ("symbol_menu", 0, &[1], |e, v| drop(e.set_symbol_menu_enabled(v == 1).unwrap())),
    ("key_scheme", 0, &[1, 2], |e, v| drop(e.set_key_scheme(v).unwrap().unwrap())),
    ("vertical_expand", 0, &[1], |e, v| drop(e.set_vertical_expand(v == 1).unwrap())),
    ("punct_layout", 0, &[1, 2, 3], |e, v| drop(e.set_punct_layout(v).unwrap().unwrap())),
    ("full_width", 0, &[1], |e, v| drop(e.set_full_width(v == 1).unwrap())),
    ("half_punct", 0, &[HALF_PUNCT_ALL_MASK, 0x155_5555], |e, v| drop(e.set_half_punct(v).unwrap().unwrap())),
    ("abbreviation", 0, &[1], |e, v| drop(e.set_abbreviation(v == 1).unwrap())),
    ("candidate_length_cap", 0, &[1], |e, v| drop(e.set_candidate_length_cap(v == 1).unwrap())),
    ("english", 1, &[0], |e, v| drop(e.set_english(v == 1).unwrap())),
    ("english_auto", 1, &[0], |e, v| drop(e.set_english_auto(v == 1).unwrap())),
    ("english_raw_preedit", 0, &[1], |e, v| drop(e.set_english_raw_preedit(v == 1).unwrap())),
    ("english_overwrite", 1, &[0], |e, v| drop(e.set_english_overwrite(v == 1).unwrap())),
    ("english_key_order", 1, &[0], |e, v| drop(e.set_english_key_order(v == 1).unwrap())),
    ("english_reversal_guard", 1, &[0], |e, v| drop(e.set_english_reversal_guard(v == 1).unwrap())),
    ("digit_reorder_zhuyin_first", 0, &[1], |e, v| drop(e.set_digit_reorder_zhuyin_first(v == 1).unwrap())),
    ("fuzzy", 0, &[0x0f, 0x10, 0x20, 0x3f], |e, v| drop(e.set_fuzzy(v).unwrap())),
    ("tone3", 1, &[0], |e, v| drop(e.set_tone3(v == 1).unwrap())),
    ("demote", 1, &[0], |e, v| drop(e.set_demote(v == 1).unwrap())),
    ("space_behavior", 0, &[1, 2], |e, v| drop(e.set_space_behavior(v).unwrap().unwrap())),
    ("shuangpin", 0, &[1, 2], |e, v| match v {
        2 => drop(e.set_shuangpin_custom(custom_scheme().as_bytes()).unwrap()),
        id => drop(e.set_shuangpin_scheme(id).unwrap()),
    }),
    ("punctuation", 0, &[1], |e, v| assert!(e.set_punctuation(["，\t、\t；\n。\t．\n", "，\t；\n「\t『\t【\n"][v as usize]))),
    ("learning", 1, &[0], |e, v| e.set_learning(v == 1)),
    ("learning_read", 1, &[0], |e, v| e.set_learning_read(v == 1)),
    ("pred_async", 1, &[0], |e, v| e.set_pred_async(v == 1)),
    ("pred_model", 0, &[1], |e, v| e.set_pred_model(v == 1)),
    ("ascii", 0, &[1], |e, v| drop(e.set_ascii(v == 1).unwrap())),
];

#[derive(Clone)]
struct Settings(Vec<u32>);

fn setting(which: &str) -> usize {
    SETTINGS.iter().position(|s| s.0 == which).unwrap()
}

impl Settings {
    /// Each setting off its usual value one time in four.
    fn draw(rng: &mut Rng) -> Settings {
        Settings(SETTINGS.iter().map(|s| if rng.chance(25) { *rng.pick(s.2) } else { s.1 }).collect())
    }
    fn get(&self, which: &str) -> u32 {
        self.0[setting(which)]
    }
    fn send(&self, e: &mut Engine) {
        for (s, &v) in SETTINGS.iter().zip(&self.0) {
            s.3(e, v);
        }
    }
    /// The settings as `e` has them: the two states kept in the engine are read back, as the shells do (a key can change the first).
    fn read_back(&mut self, e: &Engine) {
        self.0[setting("full_width")] = e.full_width().into();
        self.0[setting("ascii")] = e.ascii.into();
    }
}

// ---- what is typed ----

enum Act {
    Key(Key),
    Pick(usize),
    Page(i32),
    Symbol(&'static str),
    Reset(ResetMode),
    Left(String),
    Set(usize, u32),
    /// Runs the rerank job of the last key and applies it, as the shells do between two keys.
    Rerank,
    /// The same for the prediction row's job.
    Predict,
    Trim,
}

impl Act {
    fn label(&self) -> String {
        match self {
            Act::Key(k) => format!("key {} {:?} mod {}", k.kind as u32, k.ch, k.modifiers),
            Act::Pick(i) => format!("pick {i}"),
            Act::Page(d) => format!("page {d}"),
            Act::Symbol(s) => format!("symbol {s}"),
            Act::Reset(m) => format!("reset {}", *m as u32),
            Act::Left(_) => "left text".into(),
            Act::Set(i, v) => format!("{} = {v}", SETTINGS[*i].0),
            Act::Rerank => "rerank".into(),
            Act::Predict => "predict".into(),
            Act::Trim => "trim".into(),
        }
    }
}

/// Sentences and pack words as Zhuyin syllables, with the text before them.
fn sentences() -> &'static [(String, Vec<String>)] {
    static S: OnceLock<Vec<(String, Vec<String>)>> = OnceLock::new();
    S.get_or_init(|| {
        let mut all = Vec::new();
        for f in ["user-typing.txt", "user-reported.txt"] {
            for l in std::fs::read_to_string(root().join("eval/dev").join(f)).unwrap().lines() {
                let p: Vec<&str> = l.split('|').collect();
                if p.len() == 3 {
                    all.push((p[0].to_string(), p[2].split_whitespace().map(String::from).collect()));
                }
            }
        }
        assert!(all.len() > 200, "the dev sentences are there");
        // Words only a pack has, so that a table made from the wrong lexicon shows.
        for (_, f) in PACK_FILES {
            let rows = std::fs::read_to_string(root().join("data/packs").join(f)).unwrap();
            let rows: Vec<&str> = rows.lines().collect();
            for l in rows.iter().step_by(rows.len() / 8 + 1) {
                all.push((String::new(), l.split('\t').next().unwrap().split('-').map(String::from).collect()));
            }
        }
        all
    })
}

/// The keys of a syllable (Zhuyin with its tone mark) in `layout`; none when the layout or the scheme cannot spell it.
fn spell(layout: Layout, scheme: u32, syl: &str) -> Vec<Key> {
    static PINYIN: OnceLock<HashMap<String, String>> = OnceLock::new();
    static PAIRS: [OnceLock<HashMap<&'static str, (char, char)>>; 3] = [const { OnceLock::new() }; 3];
    let body = crate::flypy::strip_tone(syl);
    match layout {
        Layout::Standard | Layout::Eten => {
            let mut keys: Vec<Key> = syl.chars().filter_map(|c| layout.key_of_tone(c).or_else(|| layout.key_of_symbol(c))).map(|c| Key::ch(c, 0)).collect();
            if body == syl {
                keys.push(Key::new(KeyKind::Space));
            }
            keys
        }
        Layout::Flypy => {
            let pairs = PAIRS[scheme as usize].get_or_init(|| scheme_of(scheme).iter_pairs().flat_map(|(k, b)| b.iter().map(move |b| (*b, k)).collect::<Vec<_>>()).collect());
            pairs.get(body).map_or(Vec::new(), |&(a, b)| vec![Key::ch(a, 0), Key::ch(b, 0)])
        }
        Layout::Pinyin => {
            let table = PINYIN.get_or_init(|| crate::pinyin::zhuyin::syllables().into_iter().filter_map(|py| Some((crate::pinyin::zhuyin::to_zhuyin(&py)?, py))).collect());
            table.get(body).map_or(Vec::new(), |py| py.chars().map(|c| Key::ch(c, 0)).collect())
        }
    }
}

const KEYCAPS: &[u8] = b"1234567890-=qwertyuiop[]\\asdfghjkl;'zxcvbnm,./`";

/// Any key: a keycap, the keypad or a function key, mostly without modifiers.
fn noise(rng: &mut Rng) -> Key {
    use KeyKind::*;
    match rng.below(10) {
        0..=3 => {
            let mods = [0, 0, 0, MOD_SHIFT, MOD_SHIFT, MOD_CONTROL, MOD_CONTROL | MOD_SHIFT, MOD_OPTION, MOD_COMMAND, MOD_CAPSLOCK];
            Key::ch(*rng.pick(KEYCAPS) as char, *rng.pick(&mods))
        }
        4 => Key::keypad(*rng.pick(&['1', '5', '0', '.', '+', '/']), 0),
        _ => {
            let kind = *rng.pick(&[Space, Enter, Backspace, Backspace, Delete, Esc, Left, Right, Up, Up, Down, Down, Home, End, Tab, Tab, PageUp, PageDown]);
            Key { kind, ch: '\0', modifiers: *rng.pick(&[0, 0, 0, 0, 0, 0, MOD_SHIFT, MOD_SHIFT, MOD_COMMAND, MOD_CONTROL]) }
        }
    }
}

/// `n` or a few more acts of somebody typing in `layout`: about half the keys spell sentences, the rest are anything. `now` follows the settings.
fn typing(rng: &mut Rng, layout: Layout, now: &mut Settings, n: usize) -> Vec<Act> {
    fn key(acts: &mut Vec<Act>, rng: &mut Rng, k: Key) {
        acts.push(Act::Key(k));
        if rng.chance(60) {
            acts.push(Act::Rerank);
        }
        if rng.chance(60) {
            acts.push(Act::Predict);
        }
    }
    let mut acts = Vec::new();
    while acts.len() < n {
        match rng.below(20) {
            0..=8 => {
                let (left, syls) = rng.pick(sentences());
                if rng.chance(50) {
                    acts.push(Act::Left(left.clone()));
                }
                let take = 1 + rng.below(syls.len().min(7));
                for s in &syls[..take] {
                    let mut keys = spell(layout, now.get("shuangpin"), s);
                    if rng.chance(8) {
                        keys.pop();
                    }
                    if rng.chance(8) {
                        keys.reverse();
                    }
                    for k in keys {
                        key(&mut acts, rng, k);
                    }
                }
                // How it ends: sent, corrected from the window or the row (which teaches), or left as it is.
                match rng.below(5) {
                    0 | 1 => key(&mut acts, rng, Key::new(KeyKind::Enter)),
                    2 | 3 => {
                        let open = *rng.pick(&[KeyKind::Down, KeyKind::Tab]);
                        key(&mut acts, rng, Key::new(open));
                        acts.push(Act::Pick(1 + rng.below(4)));
                        key(&mut acts, rng, Key::new(KeyKind::Enter));
                    }
                    _ => {}
                }
            }
            9..=11 => {
                for _ in 0..1 + rng.below(5) {
                    let k = noise(rng);
                    key(&mut acts, rng, k);
                }
            }
            // Digits and English words, on the same keys.
            12 | 13 => {
                let word = *rng.pick(&["2025", "123", "ok", "hello ", "Mac ", "wifi ", "3.14", "8 "]);
                for c in word.chars() {
                    let k = match c {
                        ' ' => Key::new(KeyKind::Space),
                        c if c.is_ascii_uppercase() => Key::ch(c.to_ascii_lowercase(), MOD_SHIFT),
                        c => Key::ch(c, 0),
                    };
                    key(&mut acts, rng, k);
                }
            }
            14 => acts.push(Act::Pick(rng.below(9))),
            15 => acts.push(Act::Page(if rng.chance(50) { 1 } else { -1 })),
            16 => acts.push(Act::Symbol(*rng.pick(&["「", "→", "℃", "@"]))),
            17 => acts.push(Act::Reset(*rng.pick(&[ResetMode::Commit, ResetMode::Discard, ResetMode::CommitFinished]))),
            18 => {
                let i = rng.below(SETTINGS.len());
                now.0[i] = if now.0[i] != SETTINGS[i].1 { SETTINGS[i].1 } else { *rng.pick(SETTINGS[i].2) };
                acts.push(Act::Set(i, now.0[i]));
            }
            _ if rng.chance(20) => acts.push(Act::Trim),
            _ => {}
        }
    }
    acts
}

/// A composition left open, with the jobs of its last key not taken: some syllables, then nothing, a window, half a syllable, digits, English or any
/// other keys.
fn unfinished(rng: &mut Rng, layout: Layout, now: &Settings) -> Vec<Act> {
    let (left, syls) = rng.pick(sentences());
    let take = 1 + rng.below(syls.len().min(5));
    let mut keys: Vec<Key> = syls[..take].iter().flat_map(|s| spell(layout, now.get("shuangpin"), s)).collect();
    match rng.below(7) {
        0 => {}
        1 => keys.push(Key::new(*rng.pick(&[KeyKind::Down, KeyKind::Tab, KeyKind::Up]))),
        2 | 3 => keys.extend(syls.get(take).and_then(|s| spell(layout, now.get("shuangpin"), s).first().copied())),
        4 => keys.extend("20".chars().map(|c| Key::ch(c, 0))),
        5 => keys.extend([Key::ch('m', MOD_SHIFT), Key::ch('a', 0)]),
        _ => keys.extend((0..2).map(|_| noise(rng))),
    }
    [Act::Reset(ResetMode::Discard), Act::Left(left.clone())].into_iter().chain(keys.into_iter().map(Act::Key)).collect()
}

// ---- what comes out ----

/// Everything a caller can see after an act.
#[derive(Clone, PartialEq)]
struct Seen {
    /// What the act gave back.
    out: Option<Output>,
    /// The snapshot after it.
    view: Output,
    pred_pending: bool,
    /// Whether a rerank job and a row job wait to be taken.
    jobs: (bool, bool),
    /// What the rerank chose, when the act ran one.
    picks: Vec<usize>,
    skips: (usize, usize, SinitStats),
    english: (Option<Revert>, bool, Option<(u32, u32, u32)>, Option<AutoEvent>),
    digits: (usize, usize, Vec<String>, String),
    syllables: (Vec<String>, Vec<String>),
    full_width: bool,
    recur_pairs: usize,
    left_full_chars: usize,
    learned: Vec<Record>,
    learning_status: u32,
}

impl Seen {
    fn of(e: &Engine, out: Option<Output>, picks: Vec<usize>) -> Seen {
        Seen {
            out,
            view: e.view(true, String::new()),
            pred_pending: e.pred_pending(),
            jobs: (e.rerank_job.is_some(), e.pred_job.is_some()),
            picks,
            skips: (e.guard_skips(), e.fuzzy_skips(), e.sinit_stats()),
            english: (e.english_reverted(), e.english_split(), e.english_auto_point(), e.english_auto_event().cloned()),
            digits: (e.digits_shown(), e.digits_emitted(), e.digits_syls(), e.late_keys()),
            syllables: (e.syllables().to_vec(), e.pending_units()),
            full_width: e.full_width(),
            recur_pairs: e.recur_pairs(),
            left_full_chars: e.left_full_chars(),
            learned: e.learner().records().to_vec(),
            learning_status: e.learning_status(),
        }
    }
    /// The first part that differs, for the message of a failure.
    fn differs(&self, o: &Seen) -> Option<String> {
        if self == o {
            return None;
        }
        let parts = [
            ("the output", self.out == o.out),
            ("the snapshot", self.view == o.view),
            ("whether a prediction row is owed", self.pred_pending == o.pred_pending),
            ("the jobs", self.jobs == o.jobs),
            ("the rerank's choices", self.picks == o.picks),
            ("the skip counts", self.skips == o.skips),
            ("the English hooks", self.english == o.english),
            ("the digit hooks", self.digits == o.digits),
            ("the syllables", self.syllables == o.syllables),
            ("the learned records", self.learned == o.learned),
        ];
        let part = parts.iter().find(|p| !p.1).map_or("a state read back", |p| p.0);
        Some(format!("{part} (preedit {:?} / {:?})", self.view.preedit, o.view.preedit))
    }
}

fn act(e: &mut Engine, a: &Act) -> Seen {
    let mut picks = Vec::new();
    let out = match a {
        Act::Key(k) => Some(e.key(*k).unwrap()),
        Act::Pick(i) => e.pick(*i).unwrap(),
        Act::Page(d) => e.page(*d).unwrap(),
        Act::Symbol(s) => e.insert_symbol(s).unwrap(),
        Act::Reset(m) => Some(e.reset(*m)),
        Act::Left(t) => {
            e.set_left_context(t);
            None
        }
        Act::Set(i, v) => {
            SETTINGS[*i].3(e, *v);
            None
        }
        Act::Rerank => e.take_rerank_job().and_then(|j| {
            let r = j.run();
            drop(j);
            picks = r.picks();
            e.apply_rerank(r).unwrap()
        }),
        Act::Predict => e.take_pred_job().and_then(|j| e.apply_pred_job(j.run()).unwrap()),
        Act::Trim => {
            e.trim_memory();
            None
        }
    };
    Seen::of(e, out, picks)
}

/// What a switch must have done whatever is typed after it: the old jobs and the old row are void, and no table but the new layout's is left.
fn assert_switched(e: &Engine, before: (u64, u64), what: &str) {
    assert!(e.generation != before.0 && e.pred_gen != before.1, "{what}: the jobs in flight are void");
    assert_eq!(e.pred_live.load(Ordering::Relaxed), e.pred_gen, "{what}: a row job still out sees that it is stale");
    assert!(!e.pred_pending(), "{what}: no row is owed");
    assert!(e.layout == Layout::Flypy || (e.lex.toneless_cell().get().is_none() && e.shuangpin_fkb.is_none()), "{what}: the Double Pinyin tables are given up");
    assert!(e.layout == Layout::Pinyin || e.pattern_index.is_none(), "{what}: the Hanyu Pinyin table is given up");
}

// ---- the comparison ----

/// An engine in use, with the settings it was sent and the folder it learns in.
struct Used {
    e: Engine,
    settings: Settings,
    dir: Dir,
}

impl Used {
    fn new(mut e: Engine, settings: Settings, dir: Dir) -> Used {
        e.set_today(Some(TODAY));
        settings.send(&mut e);
        e.learning_open(&dir.0).unwrap();
        Used { e, settings, dir }
    }
    /// Types `n` acts, on its own, and mostly stops in the middle of something.
    fn work(&mut self, rng: &mut Rng, n: usize) {
        let mut acts = typing(rng, self.e.layout, &mut self.settings, n);
        if rng.chance(80) {
            acts.extend(unfinished(rng, self.e.layout, &self.settings));
        }
        for a in acts {
            act(&mut self.e, &a);
        }
    }
    /// The new engine it must equal once it is switched: `e` with the same settings and a copy of what was learned.
    fn twin(&mut self, e: Engine) -> Used {
        self.settings.read_back(&self.e);
        // Opening the file prunes the faded records; an engine that only appended today still holds them. The same prune on this side makes the premise
        // (equal records) one that can be checked.
        self.e.learner.prune(TODAY);
        let t = Used::new(e, self.settings.clone(), self.dir.copy());
        assert!(t.e.learner().records() == self.e.learner().records(), "premise: the file holds what the engine learned");
        t
    }
}

/// Counts of what the scenarios met, so that a comparison of nothing does not pass.
#[derive(Default)]
struct Met {
    switches: usize,
    composing: usize,
    reranks: usize,
    rows: usize,
    learned: usize,
}

/// Switches `used` to `fresh`'s layout and types the same into both.
fn switch_and_compare(rng: &mut Rng, used: &mut Used, fresh: &mut Used, n: usize, met: &mut Met, what: &str) {
    met.switches += 1;
    met.composing += usize::from(!used.e.composition_empty());
    met.learned += usize::from(!used.e.learner().is_empty());
    // The jobs out at the switch run to the end first (the small model plans no row while an older rerank runs) and are handed in after it.
    let rerank = used.e.take_rerank_job().map(|j| j.run());
    let row = used.e.take_pred_job().map(|j| j.run());
    met.reranks += usize::from(rerank.is_some());
    met.rows += usize::from(row.is_some());
    let before = (used.e.generation, used.e.pred_gen);
    let out = used.e.set_layout(fresh.e.layout);
    assert_switched(&used.e, before, what);
    assert!(out == fresh.e.view(true, String::new()), "{what}: the snapshot the switch gives is a new engine's");
    assert!(rerank.is_none_or(|r| used.e.apply_rerank(r).unwrap().is_none()), "{what}: a rerank from before the switch changes nothing");
    assert!(row.is_none_or(|r| used.e.apply_pred_job(r).unwrap().is_none()), "{what}: a row from before the switch changes nothing");
    if let Some(d) = Seen::of(&used.e, None, Vec::new()).differs(&Seen::of(&fresh.e, None, Vec::new())) {
        panic!("{what}: right after the switch: {d}");
    }
    let mut settings = used.settings.clone();
    for (i, a) in typing(rng, fresh.e.layout, &mut settings, n).iter().enumerate() {
        if let Some(d) = act(&mut used.e, a).differs(&act(&mut fresh.e, a)) {
            panic!("{what}: act {i} ({}): {d}", a.label());
        }
    }
    used.settings = settings;
}

const MASKS: [u32; 4] = [0, 29, 31, 16];

/// `from` to each other layout, once per seed.
fn random_pairs(from: Layout, seeds: std::ops::Range<u64>) {
    let (old, new) = (Parts::default(), Parts::default());
    let mut met = Met::default();
    for to in LAYOUTS.into_iter().filter(|&to| to != from) {
        for seed in seeds.clone() {
            let what = format!("{} to {}, seed {seed}", name(from), name(to));
            let mut rng = Rng(seed * 16 + from as u64 * 4 + to as u64);
            let mode = if rng.chance(50) { AssetMode::MemoryFirst } else { AssetMode::SpeedFirst };
            let mask = *rng.pick(&MASKS);
            let settings = Settings::draw(&mut rng);
            let mut used = Used::new(old.build(from, mask, mode), settings, Dir::new());
            let n = 40 + rng.below(120);
            used.work(&mut rng, n);
            let mut fresh = used.twin(new.build(to, mask, mode));
            switch_and_compare(&mut rng, &mut used, &mut fresh, 150, &mut met, &what);
        }
    }
    let Met { switches, composing, reranks, rows, learned } = met;
    println!("from {}: {switches} switches, {composing} while composing, {reranks} with a rerank out, {rows} with a row out, {learned} with something learned", name(from));
    if cfg!(windows) {
        return; // too few to ask for
    }
    assert!(composing * 3 > switches && learned * 5 > switches && reranks > 0, "the scenarios reach what a switch has to reset");
    assert!(rows > 0 || matches!(from, Layout::Flypy | Layout::Pinyin), "only Zhuyin plans rows for another thread");
}

/// Fewer on Windows, whose job runs every test in one go.
const SEEDS: std::ops::Range<u64> = if cfg!(windows) { 0..2 } else { 0..6 };

#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn a_switch_from_standard_equals_a_new_engine() {
    random_pairs(Layout::Standard, SEEDS);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn a_switch_from_eten_equals_a_new_engine() {
    random_pairs(Layout::Eten, SEEDS);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn a_switch_from_double_pinyin_equals_a_new_engine() {
    random_pairs(Layout::Flypy, SEEDS);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn a_switch_from_pinyin_equals_a_new_engine() {
    random_pairs(Layout::Pinyin, SEEDS);
}

/// One engine through all twelve ordered pairs, against an engine built from the files at each stop: what a switch leaves behind would add up.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn one_engine_through_every_pair_equals_engines_built_from_the_files() {
    use Layout::*;
    let mut rng = Rng(0x12_9a175);
    let settings = Settings::draw(&mut rng);
    let mut used = Used::new(from_files(Standard, 29, AssetMode::MemoryFirst), settings, Dir::new());
    let mut met = Met::default();
    for (i, to) in [Eten, Standard, Flypy, Standard, Pinyin, Eten, Flypy, Eten, Pinyin, Flypy, Pinyin, Standard].into_iter().enumerate() {
        used.work(&mut rng, 60);
        let what = format!("stop {i}, {} to {}", name(used.e.layout), name(to));
        let mut fresh = used.twin(from_files(to, 29, AssetMode::MemoryFirst));
        switch_and_compare(&mut rng, &mut used, &mut fresh, 120, &mut met, &what);
    }
}

/// `random_pairs` builds its engines from shared parts to save time (`Parts`): in every layout that is the engine built from the files.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn a_shared_build_equals_the_files_in_every_layout() {
    let parts = Parts::default();
    for (i, layout) in LAYOUTS.into_iter().enumerate() {
        let mut rng = Rng(0x5a_0000 + i as u64);
        let mut settings = Settings::draw(&mut rng);
        let mut files = Used::new(from_files(layout, 31, AssetMode::MemoryFirst), settings.clone(), Dir::new());
        let mut shared = Used::new(parts.build(layout, 31, AssetMode::MemoryFirst), settings.clone(), Dir::new());
        for (n, a) in typing(&mut rng, layout, &mut settings, 300).iter().enumerate() {
            if let Some(d) = act(&mut shared.e, a).differs(&act(&mut files.e, a)) {
                panic!("{}, act {n} ({}): {d}", name(layout), a.label());
            }
        }
    }
}

/// The layout an engine already has: nothing changes, in the middle of a composition and with jobs waiting.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn the_same_layout_changes_nothing() {
    let (asked, left_alone) = (Parts::default(), Parts::default());
    for (i, layout) in LAYOUTS.into_iter().enumerate() {
        let mut rng = Rng(0x5a3e + i as u64);
        let mut settings = Settings::draw(&mut rng);
        let mut a = Used::new(asked.usual(layout), settings.clone(), Dir::new());
        let mut b = Used::new(left_alone.usual(layout), settings.clone(), Dir::new());
        for (n, one) in typing(&mut rng, layout, &mut settings, 200).iter().enumerate() {
            let before = (a.e.generation, a.e.pred_gen, a.e.lex.table_builds.load(Ordering::Relaxed));
            assert!(a.e.set_layout(layout) == a.e.view(true, String::new()), "the current snapshot");
            assert_eq!(before, (a.e.generation, a.e.pred_gen, a.e.lex.table_builds.load(Ordering::Relaxed)));
            if let Some(d) = act(&mut a.e, one).differs(&act(&mut b.e, one)) {
                panic!("{}, act {n} ({}): {d}", name(layout), one.label());
            }
        }
    }
}

// ---- the table of the new layout ----

fn builds(e: &Engine) -> usize {
    e.lex.table_builds.load(Ordering::Relaxed)
}

/// Whether the engine holds the finished table of `layout`.
fn has_table(e: &Engine, layout: Layout) -> bool {
    match layout {
        Layout::Flypy => e.lex.toneless_cell().get().is_some(),
        _ => e.pattern_index.as_ref().is_some_and(|(_, cell)| cell.get().is_some()),
    }
}

/// A sentence with pack words in it, key by key.
fn sentence(e: &mut Engine) -> Vec<Output> {
    let keys = ["ㄨㄛˇ", "ㄇㄣ˙", "ㄇㄧㄥˊ", "ㄊㄧㄢ", "ㄑㄩˋ", "ㄔ", "ㄈㄢˋ"].iter().flat_map(|s| spell(e.layout, 0, s)).chain([Key::new(KeyKind::Down), Key::new(KeyKind::Enter)]);
    let keys: Vec<Key> = keys.collect();
    keys.into_iter().map(|k| e.key(k).unwrap()).collect()
}

/// The table is built once, by the thread or by the first key, and the keys are read the same whoever built it.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn the_table_is_built_once_whoever_comes_first() {
    let parts = Parts::default();
    for to in [Layout::Flypy, Layout::Pinyin] {
        let what = name(to);
        let expected = sentence(&mut parts.usual(to));
        let start = || {
            let e = parts.usual(Layout::Standard);
            assert_eq!(builds(&e), 0, "Zhuyin needs no table");
            e
        };

        // Typed at once: the thread and the key meet at the cell.
        let mut e = start();
        e.set_layout(to);
        assert!(sentence(&mut e) == expected, "{what}: typed at once");
        e.table_thread.take().expect("a thread was started").join().unwrap();
        assert_eq!(builds(&e), 1, "{what}: typed at once");

        // Typed after the thread is done: the keys build nothing.
        let mut e = start();
        e.set_layout(to);
        e.table_thread.take().unwrap().join().unwrap();
        assert!(has_table(&e, to) && builds(&e) == 1, "{what}: the thread built it");
        assert!(sentence(&mut e) == expected, "{what}: typed later");
        assert_eq!(builds(&e), 1, "{what}: typed later");

        // No thread to be had: the first key builds it.
        let mut e = start();
        e.set_layout_with(to, |_| None);
        assert!(!has_table(&e, to));
        assert!(sentence(&mut e) == expected, "{what}: without a thread");
        assert_eq!(builds(&e), 1, "{what}: without a thread");

        // The thread gets its turn only after the keys: it finds the table there.
        let mut e = start();
        let mut held = None;
        e.set_layout_with(to, |b| {
            held = Some(b);
            None
        });
        assert!(sentence(&mut e) == expected, "{what}: before the thread");
        held.take().unwrap()();
        assert_eq!(builds(&e), 1, "{what}: before the thread");

        // Switched away, or freed, before the thread is done: it finishes on its own and what it built goes with it.
        let mut e = start();
        e.set_layout_with(to, |b| {
            held = Some(b);
            None
        });
        let cell: Box<dyn Fn() -> bool> = match to {
            Layout::Flypy => {
                let w = Arc::downgrade(&e.lex.toneless_cell());
                Box::new(move || w.upgrade().is_some())
            }
            _ => {
                let w = Arc::downgrade(&e.pattern_index.as_ref().unwrap().1);
                Box::new(move || w.upgrade().is_some())
            }
        };
        e.set_layout(Layout::Eten);
        assert!(cell(), "{what}: the thread still holds the cell");
        held.take().unwrap()();
        assert!(!cell() && !has_table(&e, to) && builds(&e) == 1, "{what}: given up while it was being built");
        assert!(sentence(&mut e) == sentence(&mut parts.usual(Layout::Eten)));
        e.set_layout_with(to, |b| {
            held = Some(b);
            None
        });
        drop(e);
        held.take().unwrap()();
    }
}

/// Two switches in a row while the first thread is still at work: no second thread, and the first key builds the second table itself.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn one_thread_at_a_time() {
    let parts = Parts::default();
    for (first, second) in [(Layout::Flypy, Layout::Pinyin), (Layout::Pinyin, Layout::Flypy)] {
        let mut e = parts.usual(Layout::Standard);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        e.set_layout_with(first, |build| {
            Some(std::thread::spawn(move || {
                wait.recv().unwrap();
                build();
            }))
        });
        e.set_layout_with(second, |_| panic!("a second thread"));
        assert!(sentence(&mut e) == sentence(&mut parts.usual(second)), "{} then {}", name(first), name(second));
        go.send(()).unwrap();
        e.table_thread.take().unwrap().join().unwrap();
        assert!(has_table(&e, second) && !has_table(&e, first) && builds(&e) == 2);
        // The thread is done: the next switch starts another.
        e.set_layout(first);
        e.table_thread.take().unwrap().join().unwrap();
        assert!(has_table(&e, first) && !has_table(&e, second) && builds(&e) == 3);
    }
}

/// Times of what a switch leaves to the thread, and of the call itself. In an idle machine:
/// `cargo test --release --locked -p core --lib layout_switch::tests::times -- --ignored --nocapture --exact`.
#[test]
#[ignore = "a measurement: prints, asserts nothing"]
fn times() {
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let mut e = from_files(Layout::Standard, 29, AssetMode::MemoryFirst);
    let base = e.lm.as_ref().unwrap().capped.base().clone();
    for round in 0..7 {
        let t = Instant::now();
        let tl = crate::flypy::TonelessIndex::build(&base);
        let toneless = ms(t);
        let t = Instant::now();
        let fkb = crate::flypy::FirstKeyBodies::build(&tl, &e.shuangpin_scheme);
        let first_keys = ms(t);
        let t = Instant::now();
        let idx = PatternIndex::new(&base);
        let pattern = ms(t);
        let t = Instant::now();
        let front = crate::pinyin::decode::Frontend::new(&idx, PINYIN_K, false);
        let frontend = ms(t);
        println!("round {round}: toneless {toneless:.1} ms, first keys {first_keys:.3} ms, pattern {pattern:.1} ms, front end {frontend:.3} ms");
        drop((fkb, front));
    }
    use Layout::*;
    for to in [Eten, Flypy, Standard, Pinyin, Flypy, Pinyin, Standard] {
        let from = e.layout;
        for k in ["ㄘㄜˋ", "ㄕˋ"].iter().flat_map(|s| spell(from, 0, s)) {
            e.key(k).unwrap();
        }
        let t = Instant::now();
        e.set_layout(to);
        println!("to {}: the call {:.3} ms", name(to), ms(t));
        if let Some(t) = e.table_thread.take() {
            t.join().unwrap();
        }
    }
    let s = e.share().unwrap();
    for l in LAYOUTS {
        let t = Instant::now();
        drop(Engine::new_shared(&s, l, None).unwrap());
        println!("a new engine from shared parts, {}: {:.0} ms", name(l), ms(t));
    }
}
