//! `Engine::set_layout` against an engine built with the new layout (docs/spec/c-abi.md §4.2): an engine that was used in one layout and switched
//! gives the same output, jobs and learned records, key for key, as a new engine of the other layout with the same settings and a copy of the same
//! learning file. Real lexicon, models and packs (data/); fails loudly without them, never skips. The key sequences are random with fixed seeds.
use super::*;
use crate::flypy::ShuangpinScheme;
use crate::learn::Record;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;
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
    /// A generator of its own for the row `name` of a table: what it gives depends on nothing but the two, so another row moves no draw of this one.
    fn named(seed: u64, name: &str) -> Rng {
        Rng(name.bytes().fold(seed, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)))
    }
}

// ---- engines ----

fn from_files(layout: Layout, mask: u32, mode: AssetMode) -> Engine {
    let lm = root().join("data/lm");
    let mut e = Engine::new_with_mode(&root().join("data/lexicon"), layout, Some((&root().join("data/packs"), mask)), mode).unwrap();
    e.load_lm(&lm.join("bigram.sjlm")).unwrap();
    e.load_tinylm(&lm.join("tinylm.sjtl")).unwrap();
    if lm.join("colloquial.sjlm").is_file() {
        e.load_colloquial(&lm.join("colloquial.sjlm")).unwrap();
    }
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
    ("ctrl_punct", 0, &[1, 2], |e, v| drop(e.set_ctrl_punct_mode(v).unwrap().unwrap())),
    ("shift_punct", 0, &[1], |e, v| drop(e.set_shift_punct(v).unwrap().unwrap())),
    ("backtick_key", 0, &[1, 2], |e, v| drop(e.set_backtick_key(v).unwrap().unwrap())),
    ("shift_letter", 0, &[1, 2], |e, v| drop(e.set_shift_letter(v).unwrap().unwrap())),
    ("symbol_menu", 0, &[1], |e, v| drop(e.set_symbol_menu_enabled(v == 1).unwrap())),
    ("key_scheme", 0, &[1, 2], |e, v| drop(e.set_key_scheme(v).unwrap().unwrap())),
    ("selection_keys", 0, &[1], |e, v| drop(e.set_letter_select(v == 1).unwrap())),
    ("vertical_expand", 0, &[1], |e, v| drop(e.set_vertical_expand(v == 1).unwrap())),
    ("full_width_keys", 1, &[0], |e, v| drop(e.set_full_width_keys(v == 1).unwrap())),
    ("punct_layout", 0, &[1, 2, 3], |e, v| drop(e.set_punct_layout(v).unwrap().unwrap())),
    ("full_width", 0, &[1], |e, v| drop(e.set_full_width(v == 1).unwrap())),
    ("half_punct", 0, &[HALF_PUNCT_ALL_MASK, 0x155_5555], |e, v| drop(e.set_half_punct(v).unwrap().unwrap())),
    ("abbreviation", 0, &[1], |e, v| drop(e.set_abbreviation(v == 1).unwrap())),
    ("candidate_length_cap", 0, &[1], |e, v| drop(e.set_candidate_length_cap(v == 1).unwrap())),
    ("english", 1, &[0], |e, v| drop(e.set_english(v == 1).unwrap())),
    ("english_auto", 1, &[0], |e, v| drop(e.set_english_auto(v == 1).unwrap())),
    ("english_raw_preedit", 0, &[1], |e, v| drop(e.set_english_raw_preedit(v == 1).unwrap())),
    ("english_overwrite", 0, &[1], |e, v| drop(e.set_english_overwrite(v == 1).unwrap())),
    ("english_key_order", 1, &[0], |e, v| drop(e.set_english_key_order(v == 1).unwrap())),
    ("english_reversal_guard", 1, &[0], |e, v| drop(e.set_english_reversal_guard(v == 1).unwrap())),
    ("english_lower_first", 0, &[1], |e, v| drop(e.set_english_lower_first(v == 1).unwrap())),
    ("english_official_case", 1, &[0], |e, v| drop(e.set_english_official_case(v == 1).unwrap())),
    ("english_keep_lower", 0, &[1, 2], |e, v| drop(e.set_english_keep_lower([&b""[..], b"github", b"chatgpt\nmacos"][v as usize]).unwrap().unwrap())),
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
    ("user_word_marking", 0, &[1], |e, v| drop(e.set_user_word_marking(v == 1))),
];

#[derive(Clone)]
struct Settings(Vec<u32>);

fn setting(which: &str) -> usize {
    SETTINGS.iter().position(|s| s.0 == which).unwrap()
}

impl Settings {
    /// Each setting off its usual value one time in four. One number of `rng` for all of them, and a generator per row: a new setting in the table
    /// leaves the values of the others and all that is drawn afterwards as they were, or the seeds in `EXPECT` would stand for other lives.
    fn draw(rng: &mut Rng) -> Settings {
        let seed = rng.next();
        let of = |s: &(&str, u32, &[u32], fn(&mut Engine, u32))| {
            let mut row = Rng::named(seed, s.0);
            if row.chance(25) { *row.pick(s.2) } else { s.1 }
        };
        Settings(SETTINGS.iter().map(of).collect())
    }
    /// Which setting changes in the middle of the typing, and a value for it off the usual one: the row with the highest number, again one draw of
    /// `rng`. A new row takes some of these changes over and moves nothing else.
    fn draw_one(rng: &mut Rng) -> (usize, u32) {
        let seed = rng.next();
        let (i, s) = SETTINGS.iter().enumerate().max_by_key(|(_, s)| Rng::named(seed, s.0).next()).unwrap();
        (i, *Rng::named(!seed, s.0).pick(s.2))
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
        let mut all: Vec<(String, Vec<String>)> = Vec::new();
        // Of each file the rows it had when the seeds were chosen: a typo reported later adds a row, which would give every seed another life.
        for (f, rows) in [("user-typing.txt", 76), ("user-reported.txt", 212)] {
            let text = std::fs::read_to_string(root().join("eval/dev").join(f)).unwrap();
            let before = all.len();
            all.extend(text.lines().map(|l| l.split('|').collect::<Vec<_>>()).filter(|p| p.len() == 3).take(rows).map(|p| (p[0].to_string(), p[2].split_whitespace().map(String::from).collect())));
            assert_eq!(all.len() - before, rows, "the rows of {f} are there");
        }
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

fn shift(kind: KeyKind) -> Key {
    Key { modifiers: MOD_SHIFT, ..Key::new(kind) }
}

/// The keys that mark a part of what stands before the cursor, or of all of it.
fn marks(own: &mut Rng) -> Vec<Key> {
    use KeyKind::*;
    let n = 2 + own.below(3);
    match own.below(5) {
        0..=2 => vec![shift(Left); n],
        // Back at the end, where the window lists the marked word.
        3 => [vec![Key::new(Left); n], vec![shift(Right); n]].concat(),
        _ => vec![shift(Home)],
    }
}

/// Whether the keys of `marks` mark something.
fn can_mark(layout: Layout, now: &Settings) -> bool {
    now.get("user_word_marking") == 1 && matches!(layout, Layout::Standard | Layout::Eten)
}

/// Marks something and mostly adds it, gives it up or deletes it. The numbers come from a generator beside `rng`, which does not move: with marking off
/// the acts are what they were without this.
fn marking(rng: &Rng, layout: Layout, now: &Settings) -> Vec<Key> {
    use KeyKind::*;
    let mut own = Rng::named(rng.0, "marking");
    if !can_mark(layout, now) || own.chance(20) {
        return Vec::new();
    }
    let mut keys = marks(&mut own);
    if own.chance(30) {
        keys.push(shift(*own.pick(&[Left, Right, Home, End])));
    }
    match own.below(10) {
        0..=6 => keys.push(Key::new(Enter)),
        7 => keys.push(Key::new(Esc)),
        8 => keys.push(Key::new(*own.pick(&[Backspace, Delete]))),
        _ => {} // the next act meets the mark
    }
    keys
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
                for k in marking(rng, layout, now) {
                    key(&mut acts, rng, k);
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
                let (i, off) = Settings::draw_one(rng);
                now.0[i] = if now.0[i] != SETTINGS[i].1 { SETTINGS[i].1 } else { off };
                acts.push(Act::Set(i, now.0[i]));
            }
            _ if rng.chance(20) => acts.push(Act::Trim),
            _ => {}
        }
    }
    acts
}

/// A composition left open, with the jobs of its last key not taken: some syllables, then nothing, a window, half a syllable, digits, English, any
/// other keys or a mark.
fn unfinished(rng: &mut Rng, layout: Layout, now: &Settings) -> Vec<Act> {
    let (left, syls) = rng.pick(sentences());
    let take = 1 + rng.below(syls.len().min(5));
    let mut keys: Vec<Key> = syls[..take].iter().flat_map(|s| spell(layout, now.get("shuangpin"), s)).collect();
    let (typed, mut own) = (keys.len(), Rng::named(rng.0, "marking"));
    match rng.below(7) {
        0 => {}
        1 => keys.push(Key::new(*rng.pick(&[KeyKind::Down, KeyKind::Tab, KeyKind::Up]))),
        2 | 3 => keys.extend(syls.get(take).and_then(|s| spell(layout, now.get("shuangpin"), s).first().copied())),
        4 => keys.extend("20".chars().map(|c| Key::ch(c, 0))),
        5 => keys.extend([Key::ch('m', MOD_SHIFT), Key::ch('a', 0)]),
        _ => keys.extend((0..2).map(|_| noise(rng))),
    }
    if can_mark(layout, now) && own.chance(60) {
        keys.truncate(typed);
        keys.extend(marks(&mut own));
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
    /// The unfinished syllable as its keys: the shadow and the record.
    raw: (String, String),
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
            raw: (e.english_shadow(), e.english_record().to_string()),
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
            ("the raw keys", self.raw == o.raw),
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
    assert!(e.tray.is_none(), "{what}: the scores of the old composition's stretches are gone");
    assert!(e.layout == Layout::Flypy || (e.lex.toneless_cell().get().is_none() && e.shuangpin_fkb.is_none()), "{what}: the Double Pinyin tables are given up");
    assert!(e.layout == Layout::Pinyin || e.pattern_index.is_none(), "{what}: the Hanyu Pinyin table is given up");
}

/// Nothing of what was typed is left, also where no later key would show it. Not a leftover: the new layout's tables, and a count that only grows.
fn assert_nothing_left(e: &Engine, what: &str) {
    let left: Vec<&str> = HOLDS.iter().filter(|(f, held)| !["shuangpin_fkb", "pattern_index", "recur_gen"].contains(f) && held(e)).map(|h| h.0).collect();
    assert!(left.is_empty(), "{what}: still held after the switch: {left:?}");
}

// ---- the comparison ----

/// An engine in use, with the settings it was sent and the folder it learns in.
struct Used {
    e: Engine,
    settings: Settings,
    dir: Dir,
}

/// Words for the user to have added: how some of the sentences and pack words begin, each syllable in its least used character. The file, and the words.
fn own_words() -> &'static (String, Vec<String>) {
    static S: OnceLock<(String, Vec<String>)> = OnceLock::new();
    S.get_or_init(|| {
        let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
        let (mut file, mut words) = (format!("{}\n", crate::user_words::HEADER), Vec::new());
        for (_, syls) in sentences().iter().step_by(2) {
            let reading = &syls[..syls.len().min(2 + words.len() % 2)];
            let word: Option<String> = reading.iter().map(|s| lex.entries(std::slice::from_ref(s)).last().map(|e| e.0.to_string())).collect();
            if let Some(word) = word.filter(|_| reading.len() > 1) {
                file.push_str(&format!("{}\t{word}\n", reading.join(" ")));
                words.push(word);
            }
        }
        (file, words)
    })
}

impl Used {
    /// A new directory gets the words of the user too.
    fn new(mut e: Engine, settings: Settings, dir: Dir) -> Used {
        e.set_today(Some(TODAY));
        settings.send(&mut e);
        e.learning_open(&dir.0).unwrap();
        let own = dir.0.join(crate::user_store::FILE);
        if !own.exists() {
            std::fs::write(own, &own_words().0).unwrap();
        }
        assert!(e.user_words_open(&dir.0).is_none());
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
        // An accepted difference, taken out here so that the records can be compared: opening a file drops the records that have faded below the floor,
        // and a switched engine keeps them until its next full rewrite, so its candidate window can still list a faded new word (docs/spec/learning.md §5.6).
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
    /// Snapshots after a switch that show a word the user added.
    own: usize,
    /// Switches with something marked, and words added by a mark after one.
    marked: usize,
    added: usize,
}

/// Switches `used` to `fresh`'s layout and types the same into both.
fn switch_and_compare(rng: &mut Rng, used: &mut Used, fresh: &mut Used, n: usize, met: &mut Met, what: &str) {
    met.switches += 1;
    met.composing += usize::from(!used.e.composition_empty());
    met.learned += usize::from(!used.e.learner().is_empty());
    met.marked += usize::from(used.e.mark.is_some());
    // The jobs out at the switch run to the end first (the small model plans no row while an older rerank runs) and are handed in after it.
    let rerank = used.e.take_rerank_job().map(|j| j.run());
    let row = used.e.take_pred_job().map(|j| j.run());
    met.reranks += usize::from(rerank.is_some());
    met.rows += usize::from(row.is_some());
    let before = (used.e.generation, used.e.pred_gen);
    let out = used.e.set_layout(fresh.e.layout);
    assert_switched(&used.e, before, what);
    assert_nothing_left(&used.e, what);
    assert!(out == fresh.e.view(true, String::new()), "{what}: the snapshot the switch gives is a new engine's");
    assert!(rerank.is_none_or(|r| used.e.apply_rerank(r).unwrap().is_none()), "{what}: a rerank from before the switch changes nothing");
    assert!(row.is_none_or(|r| used.e.apply_pred_job(r).unwrap().is_none()), "{what}: a row from before the switch changes nothing");
    if let Some(d) = Seen::of(&used.e, None, Vec::new()).differs(&Seen::of(&fresh.e, None, Vec::new())) {
        panic!("{what}: right after the switch: {d}");
    }
    let mut settings = used.settings.clone();
    for (i, a) in typing(rng, fresh.e.layout, &mut settings, n).iter().enumerate() {
        let seen = act(&mut used.e, a);
        if let Some(d) = seen.differs(&act(&mut fresh.e, a)) {
            panic!("{what}: act {i} ({}): {d}", a.label());
        }
        met.added += usize::from(seen.out.as_ref().is_some_and(|o| o.user_word_result == Some(MarkedWord::Added)));
        met.own += usize::from(own_words().1.iter().any(|w| seen.view.preedit.contains(w.as_str()) || seen.view.candidates.contains(w)));
    }
    assert_eq!(std::fs::read(used.dir.0.join(crate::user_store::FILE)).unwrap(), std::fs::read(fresh.dir.0.join(crate::user_store::FILE)).unwrap(), "{what}");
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
            let mut settings = Settings::draw(&mut rng);
            settings.0[setting("user_word_marking")] = 0; // these lives are to be typed as they were; marking has a test of its own below
            let mut used = Used::new(old.build(from, mask, mode), settings, Dir::new());
            let n = 40 + rng.below(120);
            used.work(&mut rng, n);
            let mut fresh = used.twin(new.build(to, mask, mode));
            switch_and_compare(&mut rng, &mut used, &mut fresh, 150, &mut met, &what);
        }
    }
    let Met { switches, composing, reranks, rows, learned, own, .. } = met;
    println!("from {}: {switches} switches, {composing} while composing, {reranks} with a rerank out, {rows} with a row out, {learned} with something learned, {own} snapshots with a word of the user", name(from));
    if cfg!(windows) {
        return; // too few to ask for
    }
    assert!(composing * 3 > switches && learned * 5 > switches && reranks > 0, "the scenarios reach what a switch has to reset");
    assert!(own > 0, "the words of the user are met after a switch");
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

/// The same with marking on, for the pairs with a layout that has it: before the switch, at it, and after it.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn a_switch_with_marking_on_equals_a_new_engine() {
    let (old, new) = (Parts::default(), Parts::default());
    let mut met = Met::default();
    for seed in 0..if cfg!(windows) { 1 } else { 3 } {
        for (from, to) in LAYOUTS.into_iter().flat_map(|from| LAYOUTS.map(|to| (from, to))) {
            if from == to || ![from, to].iter().any(|l| matches!(l, Layout::Standard | Layout::Eten)) {
                continue;
            }
            let mut rng = Rng(0x3a4c_0000 + seed * 16 + from as u64 * 4 + to as u64);
            let mut settings = Settings::draw(&mut rng);
            for (which, v) in [("user_word_marking", 1), ("learning", 1), ("ascii", 0)] {
                settings.0[setting(which)] = v;
            }
            let mut used = Used::new(old.usual(from), settings, Dir::new());
            used.work(&mut rng, 60);
            let mut fresh = used.twin(new.usual(to));
            switch_and_compare(&mut rng, &mut used, &mut fresh, 150, &mut met, &format!("{} to {}, seed {seed}", name(from), name(to)));
        }
    }
    let Met { switches, marked, added, learned, .. } = met;
    println!("{switches} switches, {marked} with a mark, {learned} with something learned; {added} words added by a mark after one");
    assert!(cfg!(windows) || (marked > 5 && added > 5 && learned > 5), "the scenarios reach the marks");
}

/// One engine through all twelve ordered pairs, against an engine built from the files at each stop: what a switch leaves behind would add up.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn one_engine_through_every_pair_equals_engines_built_from_the_files() {
    use Layout::*;
    let mut rng = Rng(0x12_9a175);
    let mut settings = Settings::draw(&mut rng);
    settings.0[setting("user_word_marking")] = 1;
    let mut used = Used::new(from_files(Standard, 29, AssetMode::MemoryFirst), settings, Dir::new());
    let mut met = Met::default();
    for (i, to) in [Eten, Standard, Flypy, Standard, Pinyin, Eten, Flypy, Eten, Pinyin, Flypy, Pinyin, Standard].into_iter().enumerate() {
        used.work(&mut rng, 60);
        let what = format!("stop {i}, {} to {}", name(used.e.layout), name(to));
        let mut fresh = used.twin(from_files(to, 29, AssetMode::MemoryFirst));
        switch_and_compare(&mut rng, &mut used, &mut fresh, 120, &mut met, &what);
    }
}

/// The words of the user stay as they are through every pair: one whose removal did not get to the file stays out of use (a new engine would read it
/// again). Without an LM loaded (`with_lexicon`), Hanyu Pinyin has no pattern index so it keeps them without showing candidates (with an LM, see
/// `engine_user_words_decode::pinyin_is_unchanged` and `pinyin_compose::pinyin_user_words_*`).
#[test]
fn the_words_of_the_user_stay_through_a_switch() {
    use Layout::*;
    let lex = Lexicon::parse("ㄩㄝˋ 月 -4.0\nㄒㄧㄣ 新 -4.0\nㄌㄤˊ 狼 -4.0\n").unwrap();
    let dir = Dir::new();
    let mut e = Engine::with_lexicon(Arc::new(lex), Standard);
    e.set_learning(true);
    assert!(e.user_words_open(&dir.0).is_none());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
    e.user_word_add("ㄌㄤˊ ㄒㄧㄣ", "郎心").unwrap();
    assert!(e.user.as_mut().unwrap().suspend("ㄌㄤˊ ㄒㄧㄣ", "郎心").is_ok());
    let gen = e.user.as_ref().unwrap().words().gen();
    let typed = |e: &mut Engine, syls: [&str; 2]| {
        e.reset(ResetMode::Discard);
        let keys: Vec<Key> = syls.iter().flat_map(|s| spell(e.layout, 0, s)).collect();
        assert!(!keys.is_empty());
        let mut out = keys.into_iter().map(|k| e.key(k).unwrap()).last().unwrap();
        if matches!(e.layout, Standard | Eten) {
            out = e.key(Key::new(KeyKind::Down)).unwrap();
        }
        (out.preedit.clone(), out.candidates.contains(&"閱心".to_string()) || out.candidates.contains(&"郎心".to_string()))
    };
    for to in [Eten, Standard, Flypy, Standard, Pinyin, Eten, Flypy, Eten, Pinyin, Flypy, Pinyin, Standard] {
        e.set_layout(to);
        let page = e.user_words_page(0, 9);
        assert!(page.why.is_none() && page.items.len() == 2 && e.user.as_ref().unwrap().words().gen() == gen, "{}", name(to));
        assert_eq!(page.items.iter().map(|i| (i.word.as_str(), i.unfinished)).collect::<Vec<_>>(), [("郎心", true), ("閱心", false)], "{}", name(to));
        let (shown, listed) = typed(&mut e, ["ㄩㄝˋ", "ㄒㄧㄣ"]);
        assert_eq!(shown == "閱心" || listed, to != Pinyin, "{}: {shown}", name(to));
        let (shown, listed) = typed(&mut e, ["ㄌㄤˊ", "ㄒㄧㄣ"]);
        assert!(shown != "郎心" && !listed, "{}: {shown}", name(to));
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

/// The fields `SETTINGS` sets, by name and value.
fn set_fields(e: &Engine) -> Vec<(&'static str, String)> {
    macro_rules! fields {
        ($($f:ident)*) => { vec![$((stringify!($f), format!("{:?}", e.$f))),*] };
    }
    let mut all = fields! {
        profile demote rerank_on rerank_level predict_on cand_vertical candidate_forward ctrl_punct shift_punct backtick_key shift_letter
        symbol_menu_override letter_select key_scheme vertical_expand full_width_keys
        punct_layout full_width half_punct_mask abbr cand_len_cap english auto_on english_raw_preedit english_overwrite english_key_order
        english_reversal_guard english_lower_first english_official_case digit_reorder_zhuyin_first fuzzy tone3 space_behavior learning learning_read pred_async pred_model ascii
        marking_on
    };
    all.push(("shuangpin_scheme", format!("{:p}", Arc::as_ptr(&e.shuangpin_scheme))));
    all.push(("punct", format!("{:?}", e.punct)));
    // No `Debug` (docs/spec/privacy.md §6.3).
    all.push(("english_keep_lower", ["github", "chatgpt", "macos"].map(|w| u8::from(e.english_keep_lower.contains(w)).to_string()).concat()));
    all
}

/// Each setting at each value it can have stays through a switch, whether or not the typing of the tests above would show it.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn every_setting_stays_through_a_switch() {
    let mut e = Parts::default().usual(Layout::Standard);
    let mut layouts = LAYOUTS.iter().cycle().skip(1);
    for &(which, usual, others, send) in SETTINGS {
        send(&mut e, usual);
        let plain = set_fields(&e);
        for &v in others {
            send(&mut e, v);
            let set = set_fields(&e);
            assert!(set != plain, "premise: {which} = {v} shows in one of the fields");
            let to = *layouts.next().unwrap();
            e.set_layout(to);
            assert_eq!(set_fields(&e), set, "{which} = {v}, after a switch to {}", name(to));
        }
        send(&mut e, usual);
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
        settings.0[setting("user_word_marking")] = 1;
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

/// The table of the layout left behind is freed by the call, whatever read it before: the front end, the caches, a composition.
#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn leaving_a_layout_frees_its_table() {
    let parts = Parts::default();
    for from in [Layout::Flypy, Layout::Pinyin] {
        for to in LAYOUTS.into_iter().filter(|&to| to != from) {
            let mut e = parts.usual(from);
            sentence(&mut e);
            e.key(Key::ch('n', 0)).unwrap();
            let held: Box<dyn Fn() -> bool> = match from {
                Layout::Flypy => {
                    let w = Arc::downgrade(&e.lex.toneless_cell());
                    Box::new(move || w.upgrade().is_some())
                }
                _ => {
                    let w = Arc::downgrade(&e.pattern_index().unwrap());
                    Box::new(move || w.upgrade().is_some())
                }
            };
            assert!(held(), "premise: the table is there");
            e.set_layout(to);
            assert!(!held(), "{} to {}: the table is freed", name(from), name(to));
        }
    }
    // The Zhuyin layouts have no table, but decode caches; their memory goes too, not only what is in them.
    for from in [Layout::Standard, Layout::Eten] {
        for to in LAYOUTS.into_iter().filter(|&to| to != from) {
            let mut e = parts.usual(from);
            for k in spell(from, 0, "ㄇㄧㄥˊ") {
                e.key(k).unwrap();
            }
            assert!(e.zhuyin_caches.capacity() > 0, "premise: there is a cache");
            e.lift_caches.push(Default::default()); // only a learned sentence-start character fills it
            e.set_layout(to);
            assert_eq!((e.zhuyin_caches.capacity(), e.lift_caches.capacity()), (0, 0), "{} to {}: the caches are freed", name(from), name(to));
        }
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

// ---- every field a switch has to reset, kept from being reset ----

/// What the comparison says when a field keeps its value through a switch.
#[derive(Clone, Copy)]
enum Expect {
    /// The life with this seed is different.
    Noticed(u64),
    /// Nothing is, in the lives with these seeds, where the field did hold something: the reason why not.
    Same(&'static [u64], &'static str),
    /// The field holds nothing at a switch: the reason.
    Empty(&'static str),
}

/// A life made for a field that random typing seldom fills: the layouts it is lived in, the settings that are not the usual ones, the left text and the
/// keys before the switch, and the first keys after it.
struct Made {
    route: &'static [Layout],
    set: &'static [(&'static str, u32)],
    left: &'static str,
    keys: &'static str,
    then: &'static str,
}

const AWAY: &[Layout] = &[Layout::Standard, Layout::Eten];
/// Away and back: what only the standard layout reads is read again.
const BACK: &[Layout] = &[Layout::Standard, Layout::Eten, Layout::Standard];

const fn made(route: &'static [Layout], set: &'static [(&'static str, u32)], left: &'static str, keys: &'static str, then: &'static str) -> Made {
    Made { route, set, left, keys, then }
}

/// Their seeds start at `MADE_FROM`.
const MADE: &[Made] = &[
    /* 0 a tone on a syllable that is not complete */ made(AWAY, &[("key_scheme", 1), ("english", 0)], "", "a3", ""),
    /* 1 the backtick that waits for its symbol */ made(AWAY, &[("key_scheme", 1)], "", "`", ""),
    /* 2 two unfinished units */ made(AWAY, &[("abbreviation", 1)], "", "sc", ""),
    /* 3 the punctuation popup */ made(&[Layout::Flypy, Layout::Pinyin], &[], "", "`", ""),
    /* 4 the prediction row, entered */ made(AWAY, &[("pred_async", 0)], "我們", "s\t", ""),
    /* 5 an item of the row taken */ made(BACK, &[("pred_async", 0)], "我們", "s\t\n", "su3"),
    /* 6 word spans without a model */ made(AWAY, &[(NO_MODEL, 1)], "", "su3cl3", ""),
    /* 7 a short word */ made(BACK, &[], "", "ai ", "↓"),
    /* 8 the key after it */ made(BACK, &[], "", "ai s", "↓"),
    /* 9 a key twice in one column */ made(BACK, &[], "", "spee", "ch "),
    /* 10 a key out of column order */ made(BACK, &[], "", "ls", "ji "),
    /* 11 a syllable closed at a decision point */ made(BACK, &[("english_auto", 0)], "", "speech ", "⎋"),
    /* 12 English at the closing key */ made(BACK, &[], "", "speech ", "⎋"),
    /* 13 the key after it */ made(BACK, &[], "", "speech s", "⎋"),
    /* 14 an English run a tone key opened */ made(BACK, &[], "", "cup3", "3"),
    /* 15 taken back as Zhuyin */ made(BACK, &[], "", "cup3⎋", "dek "),
    /* 16 a digit token the next syllable may take back */ made(BACK, &[], "", ".u", "3"),
    /* 17 one it did not take */ made(BACK, &[], "", ".u⌫", "3"),
    /* 18 a syllable out of digits in a row */ made(BACK, &[], "我們走", "817", "3"),
    /* 19 a syllable the digit keys closed */ made(BACK, &[], "", "84", "↓"),
    /* 20 the key after it */ made(BACK, &[], "", "84s", "↓"),
    /* 21 a mixed word split at the closing key */ made(BACK, &[], "", "Kek ", "⌫"),
    /* 22 Up pressed once */ made(BACK, &[("key_scheme", 1)], "", "su3↑", "↑"),
    /* 23 a word forgotten */ made(BACK, &[("prediction", 0)], "", "su3↓⊠", "su3"),
    /* 24 a left text not typed after */ made(BACK, &[], "我們", "", "su3"),
    /* 25 a left text longer than is kept */ made(BACK, &[], LONG, "su3", "su3"),
    /* 26 a taught word the rerank leaves alone */ made(BACK, &[], "", "gp jo6", ""),
    /* 27 a fuzzy word it leaves alone */ made(BACK, &[("fuzzy", 15)], "", "y 2l4", ""),
    /* 28 a taught first character */ made(BACK, &[], "", "5l4ru04u4", ""),
    /* 29 English typed in the ASCII state */ made(BACK, &[("ascii", 1)], "", "ab", "ⓐGithub "),
    /* 30 a run a revert opened, then a word that can be split */ made(BACK, &[], "", "cup3", "Kek "),
    /* 31 a run shown in lower case, then another */ made(BACK, &[("english_lower_first", 1)], "", "Git", "Git "),
    /* 32 a word of the user removed, then chosen where the lexicon has it */ made(BACK, &[(OWN_WORD, 1), ("prediction", 0)], "", "ej/ n ↓⊠", "ej/ n ↓2\n"),
    /* 33 something marked */ made(BACK, &[("user_word_marking", 1)], "", "su3cl3⇤", ""),
    /* 34 a pick that read a sound otherwise, then a word added by a mark */ made(BACK, &[(OWN_WORD, 1), ("user_word_marking", 1), ("fuzzy", 15), ("prediction", 0)], "", "vm,6n/ ↓4", "su3cl3⇤⇤\n\n"),
    /* 35 adjacent-key slips turned off over a syllable only the rows above and below read */ made(BACK, &[("fuzzy", 16)], "", "so ⓕ", "su3"),
    /* 36 a full key record continued as English */ made(BACK, &[], "", "sssssssssssssssssssssssssssssssr", "su3"),
];
/// What the learner knows in a made life: a word, and a character that starts a sentence before ㄐㄧㄢˋ.
const TAUGHT: &[(&str, &str, &str)] = &[("^>$", "ㄕㄣ-ㄨㄟˊ", "身為"), ("^>ㄐㄧㄢˋ", "ㄓㄠˋ", "照")];
/// 243 characters.
const LONG: &str = concat!(
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
    "我們今天一起去公園玩，天氣真的非常好呢，想吃什麼就說。",
);
const MADE_FROM: u64 = 10_000;
/// In place of a setting: an engine without a language model.
const NO_MODEL: &str = "no model";
/// In place of a setting: the user has added 公私, which the lexicon has behind 公司.
const OWN_WORD: &str = "own word";

/// A key script: keycaps, capitals for Shift, a few signs for the function keys, `ⓐ` for leaving the ASCII state and `ⓕ` for turning fuzzy input off.
fn script(keys: &str) -> Vec<Act> {
    let key = |c: char| match c {
        ' ' => Key::new(KeyKind::Space),
        '\n' => Key::new(KeyKind::Enter),
        '\t' => Key::new(KeyKind::Tab),
        '⌫' => Key::new(KeyKind::Backspace),
        '⎋' => Key::new(KeyKind::Esc),
        '↑' => Key::new(KeyKind::Up),
        '↓' => Key::new(KeyKind::Down),
        '⊠' => Key { modifiers: MOD_COMMAND, ..Key::new(KeyKind::Backspace) },
        '⇤' => shift(KeyKind::Left),
        c if c.is_ascii_uppercase() => Key::ch(c.to_ascii_lowercase(), MOD_SHIFT),
        c => Key::ch(c, 0),
    };
    keys.chars()
        .map(|c| match c {
            'ⓐ' => Act::Set(setting("ascii"), 0),
            'ⓕ' => Act::Set(setting("fuzzy"), 0),
            c => Act::Key(key(c)),
        })
        .collect()
}

/// One short life: typed in one layout, switched once or twice (then back where it was), typed on. `keep` keeps a field from being reset: its value is
/// moved into `spare` before the switches and back after them. `at_switch` sees the engine before them. What was seen afterwards, or what is wrong with
/// it against `expected`.
fn life(parts: &Parts, seed: u64, keep: Option<(usize, &mut Engine)>, at_switch: &mut dyn FnMut(&Engine), expected: Option<&[Seen]>) -> Result<Vec<Seen>, String> {
    use Layout::*;
    let mut rng = Rng(0x11fe_0000 + seed);
    let made = seed.checked_sub(MADE_FROM).map(|i| &MADE[i as usize]);
    let mut settings = if made.is_some() { Settings(SETTINGS.iter().map(|s| s.1).collect()) } else { Settings::draw(&mut rng) };
    let mut before = Vec::new();
    let route: Vec<Layout> = match made {
        Some(m) => {
            m.set.iter().filter(|s| ![NO_MODEL, OWN_WORD].contains(&s.0)).for_each(|&(k, v)| settings.0[setting(k)] = v);
            before.push(Act::Left(m.left.into()));
            before.extend(script(m.keys));
            m.route.to_vec()
        }
        None => {
            // Mostly from the standard layout, which has the most state of its own, and as often back to it as to another one.
            let from = [Standard, Eten, Standard, Flypy, Standard, Pinyin][seed as usize % 6];
            let other = *rng.pick(&LAYOUTS.into_iter().filter(|&l| l != from).collect::<Vec<_>>());
            if rng.chance(50) { vec![from, other, from] } else { vec![from, other] }
        }
    };
    let bare = made.is_some_and(|m| m.set.iter().any(|s| s.0 == NO_MODEL));
    // Before the engine, so that it goes after it: Windows deletes no folder that the engine still holds.
    let own = made.is_some_and(|m| m.set.iter().any(|s| s.0 == OWN_WORD)).then(Dir::new);
    let mut e = if bare { Engine::new(&root().join("data/lexicon"), route[0]).unwrap() } else { parts.usual(route[0]) };
    e.set_today(Some(TODAY));
    settings.send(&mut e);
    if made.is_some() {
        let record = |&(context, reading, word): &(&str, &str, &str)| Record { context: context.into(), reading: reading.split('-').map(String::from).collect(), word: word.into(), weight: 1.0, day: TODAY };
        e.learner = Learner::from_records(TAUGHT.iter().map(record).collect());
    } else {
        let n = 5 + rng.below(30);
        before = typing(&mut rng, route[0], &mut settings, n);
        if rng.chance(70) {
            before.extend(unfinished(&mut rng, route[0], &settings));
        }
    }
    if let Some(dir) = &own {
        assert!(e.user_words_open(&dir.0).is_none());
        e.user_word_add("ㄍㄨㄥ ㄙ", "公私").unwrap();
    }
    for a in before {
        act(&mut e, &a);
    }
    at_switch(&e);
    let ids = (e.generation, e.pred_gen);
    let switch = |e: &mut Engine| route[1..].iter().for_each(|&to| drop(e.set_layout(to)));
    match keep {
        None => {
            switch(&mut e);
            assert_nothing_left(&e, "the switch");
        }
        Some((f, spare)) => {
            spare.layout = route[0];
            RESET_FIELDS[f].1(&mut e, spare);
            switch(&mut e);
            RESET_FIELDS[f].1(&mut e, spare);
        }
    }
    assert_switched(&e, ids, "the switch");
    let mut acts = script(made.map_or_else(|| *rng.pick(&["", "", "⎋", "⌫", " ", "\n", "3", "↑", "↓", "\t"]), |m| m.then));
    acts.extend(typing(&mut rng, *route.last().unwrap(), &mut settings, 25));
    let mut seen = Vec::with_capacity(acts.len() + 1);
    for i in 0..=acts.len() {
        let s = if i == 0 { Seen::of(&e, None, Vec::new()) } else { act(&mut e, &acts[i - 1]) };
        if let Some(d) = expected.and_then(|x| s.differs(&x[i])) {
            return Err(format!("act {i}: {d}"));
        }
        seen.push(s);
    }
    Ok(seen)
}

/// Whether the life with this seed notices that field `f` was kept: a difference, a failed check or a panic.
fn notices(parts: &Parts, seed: u64, f: usize, spare: &mut Engine, expected: &[Seen]) -> Option<String> {
    match catch_unwind(AssertUnwindSafe(|| life(parts, seed, Some((f, spare)), &mut |_| {}, Some(expected)))) {
        Ok(r) => r.err(),
        Err(p) => Some(p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()),
    }
}

/// Runs `job` for 0..n on a few threads, each with loaded parts and a spare engine of its own.
fn on_threads(n: usize, job: impl Fn(&Parts, usize, &mut Engine) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                let parts = Parts::default();
                let mut spare = parts.usual(Layout::Standard);
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    job(&parts, i, &mut spare);
                }
            });
        }
    });
}

/// For the fields that are empty at most switches: whether the field holds something. The others hold something in every other life.
pub(in crate::engine) const HOLDS: &[(&str, fn(&Engine) -> bool)] = &[
    ("unigram_spans", |e| !e.unigram_spans.is_empty()),
    ("pend_tone", |e| e.pend_tone.is_some()),
    ("backtick_leader", |e| e.backtick_leader),
    ("punct_popup", |e| e.punct_popup.is_some()),
    ("pend_prev", |e| !e.pend_prev.is_empty()),
    ("as_typed", |e| !e.as_typed.is_empty()),
    ("mark", |e| e.mark.is_some()),
    ("cands", |e| e.cands.is_some()),
    ("pred_sel", |e| e.pred_sel.is_some()),
    ("pred_chain", |e| e.pred_chain),
    ("left", |e| !e.left.is_empty()),
    ("left_cut", |e| e.left_cut),
    ("recur_gen", |e| e.recur_gen > 0),
    ("paused", |e| e.paused),
    ("sinit", |e| e.sinit != SinitStats::default()),
    ("guard_skips", |e| e.guard_skips > 0),
    ("fuzzy_skips", |e| e.fuzzy_skips > 0),
    ("rerank_job", |e| e.rerank_job.is_some()),
    ("shadow_key", |e| e.shadow_key.iter().any(Option::is_some)),
    ("typed", |e| !e.typed.is_empty()),
    ("split_keys", |e| !e.split_keys.is_empty()),
    ("revert_point", |e| e.revert_point.is_some()),
    ("last_short", |e| e.last_short.is_some()),
    ("pend_dup", |e| e.pend_dup > 0),
    ("pend_rev", |e| e.pend_rev),
    ("pend_plain", |e| e.pend_plain),
    ("last_auto", |e| e.last_auto.is_some()),
    ("run", |e| !e.run.is_empty()),
    ("run_lower", |e| e.run_lower.is_some()),
    ("run_ascii", |e| e.run_ascii),
    ("run_rev", |e| e.run_rev),
    ("long_run_start", |e| e.long_run_start.is_some()),
    ("drun", |e| e.drun.is_some()),
    ("last_digits", |e| e.last_digits.is_some()),
    ("late", |e| e.late.is_some()),
    ("late_in", |e| e.late_in.is_some()),
    ("reread", |e| e.reread.is_some()),
    ("reread_in", |e| e.reread_in.is_some()),
    ("flypy", |e| !e.flypy.is_empty()),
    ("pinyin", |e| !e.pinyin.is_empty()),
    ("zhuyin_caches", |e| !e.zhuyin_caches.is_empty()),
    ("lift_caches", |e| e.lift_caches.iter().any(|c| !c.is_empty())),
    ("shuangpin_fkb", |e| e.shuangpin_fkb.is_some()),
    ("pattern_index", |e| e.pattern_index.is_some()),
    ("up_run", |e| e.up_run.is_some()),
    ("left_fresh", |e| e.left_fresh),
    ("commit_out", |e| e.commit_out.is_some()),
    ("ls_now", |e| e.ls_now.is_some()),
    ("la_now", |e| e.la_now.is_some()),
    ("ld_now", |e| e.ld_now.is_some()),
    ("forgot", |e| !e.forgot.is_empty()),
    ("cap", |e| e.cap.is_some()),
    ("free", |e| !e.free.is_empty()),
    ("held", |e| !e.held.is_empty()),
    ("scores_stale", |e| e.scores_stale),
    ("slips_held", |e| e.slips_held),
    ("flypy_cache", |e| !e.flypy_cache.is_empty()),
    ("barred", |e| !e.barred.is_empty()),
    ("tray", |e| e.tray.is_some()),
    ("pred_dirty", |e| e.pred_dirty),
    ("space_hold", |e| e.space_hold),
    ("space_english", |e| e.space_english),
    ("reverted", |e| e.reverted.is_some()),
    ("split", |e| e.split),
    ("auto_point", |e| e.auto_point.is_some()),
    ("auto_event", |e| e.auto_event.is_some()),
    ("noop", |e| e.noop),
    ("eaten", |e| e.eaten),
    ("depth", |e| e.depth != 0),
    ("d_shown", |e| e.d_shown != 0),
    ("d_emitted", |e| e.d_emitted != 0),
];

fn holds(field: &str) -> fn(&Engine) -> bool {
    HOLDS.iter().find(|h| h.0 == field).map_or(|_| true, |h| h.1)
}

/// Every field in the order of `RESET_FIELDS`, with what the comparison says when the switch does not reset it. A field nobody would notice is reset
/// all the same: one rule for all of them, and its reason may stop being true. `search_lives` finds the seeds.
const EXPECT: &[(&str, Expect)] = &[
    ("path", Expect::Noticed(10021)),
    ("unigram_spans", Expect::Same(&[10006], "read only with a composition, and the first decode of one writes it again")),
    ("syls", Expect::Noticed(10005)),
    ("slips_held", Expect::Same(&[10035], "the first syllable of the next composition clears it before anything reads it")),
    ("cursor", Expect::Noticed(10005)),
    ("pend", Expect::Noticed(10000)),
    ("pend_tone", Expect::Noticed(10000)),
    ("backtick_leader", Expect::Noticed(10001)),
    ("punct_popup", Expect::Noticed(10003)),
    ("pend_prev", Expect::Noticed(10002)),
    ("fixed", Expect::Noticed(10005)),
    ("as_typed", Expect::Noticed(10034)),
    ("mark", Expect::Noticed(10033)),
    ("display", Expect::Noticed(10005)),
    ("cands", Expect::Noticed(10023)),
    ("pred", Expect::Noticed(10004)),
    ("pred_sel", Expect::Noticed(10004)),
    ("pred_chain", Expect::Same(&[10005], "the next key takes it, and only an item of the row sets it again")),
    ("pred_gen", Expect::Noticed(10000)),
    ("pred_live", Expect::Noticed(10000)),
    ("pred_owed", Expect::Noticed(10002)),
    ("pred_job", Expect::Noticed(10002)),
    ("left", Expect::Same(&[10004, 10024], "the next key on an empty composition clears the left text again, `left_fresh` being reset by the same switch")),
    ("left_full", Expect::Noticed(10004)),
    ("left_cut", Expect::Same(&[10025], "goes with the left text, which the next key clears again")),
    ("recur", Expect::Noticed(10004)),
    ("recur_gen", Expect::Same(&[10004, 10024], "a version number in the tags of the decode caches, which the switch empties")),
    ("paused", Expect::Same(&[0, 3], "the next key on an empty composition clears it")),
    ("sinit", Expect::Noticed(10028)),
    ("guard_skips", Expect::Noticed(10026)),
    ("fuzzy_skips", Expect::Noticed(10027)),
    ("generation", Expect::Noticed(10000)),
    ("rerank_job", Expect::Noticed(10007)),
    ("shadow_key", Expect::Noticed(10004)),
    ("typed", Expect::Noticed(10004)),
    ("split_keys", Expect::Same(&[10009], "the first key of a new composition starts its own word")),
    ("revert_point", Expect::Same(&[10014, 10030], "read only with an English run, and the first key of a run drops it")),
    ("last_short", Expect::Same(&[10007, 10011], "names a unit of a composition that is gone, and the next key takes it")),
    ("pend_dup", Expect::Noticed(10009)),
    ("pend_rev", Expect::Noticed(10010)),
    ("pend_plain", Expect::Noticed(10015)),
    ("last_auto", Expect::Same(&[10012], "names a unit of a composition that is gone, and the next key takes it")),
    ("run", Expect::Noticed(10014)),
    ("run_lower", Expect::Same(&[10031], "a mark in the run, and whatever opens a run sets it again")),
    ("run_ascii", Expect::Noticed(10029)),
    ("run_rev", Expect::Noticed(10030)),
    ("long_run_start", Expect::Same(&[10036], "opening any run resets its continuation start")),
    ("drun", Expect::Noticed(24)),
    ("last_digits", Expect::Same(&[10018, 10019], "the next key takes or resets it before anything reads it")),
    ("late", Expect::Noticed(10016)),
    ("late_in", Expect::Same(&[10017], "the next key takes or resets it before anything reads it")),
    ("reread", Expect::Same(&[10018], "names a unit of a composition that is gone, and the next key takes it")),
    ("reread_in", Expect::Empty("the key that takes it gives it back or drops it before it returns")),
    ("flypy", Expect::Noticed(15)),
    ("pinyin", Expect::Noticed(5)),
    ("zhuyin_caches", Expect::Same(&[10007, 10018], "tagged with all it was worked out from, so a hit is right and a miss is thrown away; reset for the memory")),
    ("lift_caches", Expect::Same(&[10028], "tagged like `zhuyin_caches`")),
    ("flypy_cache", Expect::Same(&[15, 33], "tagged like `zhuyin_caches`")),
    ("barred", Expect::Same(&[10032], "the first key of the next composition empties it before anything reads it")),
    ("tray", Expect::Noticed(10007)),
    ("layout", Expect::Noticed(10000)),
    ("shuangpin_fkb", Expect::Noticed(10003)),
    ("pattern_index", Expect::Noticed(41)),
    ("up_run", Expect::Same(&[10022], "every other key drops it, and it names the units and the cursor it is about")),
    ("left_fresh", Expect::Same(&[10024], "the left text it speaks for is gone, so keeping it and clearing it come to the same")),
    ("commit_out", Expect::Empty("the key or pick that sets it takes it into its output")),
    ("ls_now", Expect::Same(&[10008], "the next key takes or resets it before anything reads it")),
    ("la_now", Expect::Same(&[10013], "the next key takes or resets it before anything reads it")),
    ("ld_now", Expect::Same(&[10020], "the next key takes or resets it before anything reads it")),
    ("forgot", Expect::Same(&[10023], "the next key takes or resets it before anything reads it")),
    ("cap", Expect::Empty("the key or pick that takes the snapshot uses it up")),
    ("free", Expect::Same(&[10007, 10018], "read only with a composition, and the first decode of one writes it again")),
    ("held", Expect::Empty("filled only by a word of a `whole` protect row, which only the medical pack has")),
    ("scores_stale", Expect::Same(&[10024], "only has the end of the next call look at the tray, which is gone, and every decode sets it again")),
    ("pred_dirty", Expect::Empty("the key or pick that sets it uses it up")),
    ("space_hold", Expect::Empty("set only around the inner handling of one Space")),
    ("space_english", Expect::Same(&[10012, 10021], "reset before the one place that reads it")),
    ("reverted", Expect::Noticed(10012)),
    ("split", Expect::Noticed(10021)),
    ("auto_point", Expect::Noticed(10011)),
    ("auto_event", Expect::Noticed(10012)),
    ("noop", Expect::Same(&[6, 37], "the next key takes or resets it before anything reads it")),
    ("eaten", Expect::Same(&[292], "the next key takes or resets it before anything reads it")),
    ("depth", Expect::Empty("back at 0 when a key returns")),
    ("d_shown", Expect::Noticed(10016)),
    ("d_emitted", Expect::Noticed(10016)),
];

#[test]
#[cfg_attr(debug_assertions, ignore = "real models and many decodes: release build only")]
fn each_field_kept_through_a_switch_is_noticed_or_has_a_reason() {
    assert!(EXPECT.iter().map(|e| e.0).eq(RESET_FIELDS.iter().map(|f| f.0)), "`EXPECT` names the fields of `RESET_FIELDS`, in the same order");
    let mut seeds: Vec<u64> = EXPECT.iter().flat_map(|(_, x)| match x {
        Expect::Noticed(seed) => vec![*seed],
        Expect::Same(seeds, _) => seeds.to_vec(),
        Expect::Empty(_) => Vec::new(),
    }).collect();
    seeds.sort_unstable();
    seeds.dedup();
    let lives: Vec<OnceLock<(Vec<bool>, Vec<Seen>)>> = seeds.iter().map(|_| OnceLock::new()).collect();
    on_threads(seeds.len(), |parts, i, _| {
        let mut held = Vec::new();
        let seen = life(parts, seeds[i], None, &mut |e| held = RESET_FIELDS.iter().map(|f| holds(f.0)(e)).collect(), None).unwrap();
        assert!(lives[i].set((held, seen)).is_ok());
    });
    let of = |seed: u64| lives[seeds.binary_search(&seed).unwrap()].get().unwrap();
    let wrong = Mutex::new(Vec::new());
    on_threads(EXPECT.len(), |parts, f, spare| {
        let (field, expect) = &EXPECT[f];
        let say = |what: String| wrong.lock().unwrap().push(format!("{field}: {what}"));
        match expect {
            Expect::Noticed(seed) => {
                if notices(parts, *seed, f, spare, &of(*seed).1).is_none() {
                    say(format!("life {seed} does not notice"));
                }
            }
            Expect::Same(seeds, why) => {
                for seed in *seeds {
                    if !of(*seed).0[f] {
                        say(format!("empty in life {seed}"));
                    } else if let Some(d) = notices(parts, *seed, f, spare, &of(*seed).1) {
                        say(format!("life {seed} notices, against \"{why}\": {d}"));
                    }
                }
            }
            Expect::Empty(why) => {
                if let Some(i) = lives.iter().position(|l| l.get().unwrap().0[f]) {
                    say(format!("not empty in life {}, against \"{why}\"", seeds[i]));
                }
            }
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Tool: for every field the lives where it holds something at the switch and the first one that notices it is kept, to fill `EXPECT` in with.
/// `SHANJIE_LIVES`: how many random lives (300), `SHANJIE_TRIES`: in how many of those that hold the field it is kept (12).
#[test]
#[ignore = "a tool: prints, asserts nothing"]
fn search_lives() {
    let number = |k: &str, d: usize| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (random, tries) = (number("SHANJIE_LIVES", 300), number("SHANJIE_TRIES", 12));
    let seed = |i: usize| if i < MADE.len() { MADE_FROM + i as u64 } else { (i - MADE.len()) as u64 };
    let n = random + MADE.len();
    let lives: Vec<OnceLock<(Vec<bool>, Vec<Seen>)>> = (0..n).map(|_| OnceLock::new()).collect();
    let t = Instant::now();
    on_threads(n, |parts, i, _| {
        let mut held = Vec::new();
        let seen = life(parts, seed(i), None, &mut |e| held = RESET_FIELDS.iter().map(|f| holds(f.0)(e)).collect(), None).unwrap();
        assert!(lives[i].set((held, seen)).is_ok());
    });
    println!("{n} lives as they are: {:.1} s", t.elapsed().as_secs_f64());
    on_threads(RESET_FIELDS.len(), |parts, f, spare| {
        let with: Vec<usize> = (0..n).filter(|&i| lives[i].get().unwrap().0[f]).collect();
        let hit = with.iter().take(tries).find_map(|&i| notices(parts, seed(i), f, spare, &lives[i].get().unwrap().1).map(|d| (seed(i), d)));
        let seeds: Vec<u64> = with.iter().take(6).map(|&i| seed(i)).collect();
        println!("field {}: held in {} {seeds:?}; {}", RESET_FIELDS[f].0, with.len(), hit.map_or("no difference".into(), |(s, d)| format!("noticed by {s}: {d}")));
    });
    println!("all: {:.1} s", t.elapsed().as_secs_f64());
}

/// Times of what a switch leaves to the thread, and of the call itself. In an idle machine:
/// `cargo test --release --locked -p core --lib engine::layout_switch::tests::times -- --ignored --nocapture --exact`.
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
