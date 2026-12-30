//! V3 engine tests (docs/spec/prediction.md §10): the prediction row, its keys, selection, clearing, the
//! C-facing fields. Real lexicon and model (data/lm/bigram.sjlm); fails loudly without them, never skips.
#[path = "common/key_budget.rs"]
mod key_budget;

use core::engine::*;
use core::learn::context_key;
use core::lm::{decode_segment, history, CappedLexicon, End, Lm, Profile};
use core::predict::{predict, reading_matches_in, units_of, Mode, Unit};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The checkout; or `SHANJIE_TEST_ROOT` (scripts/test-predidx-mapped.sh): a mirror of it whose data/lexicon also holds `lexicon-core.sjlx` and
/// `predidx-core.sjpi` and whose data/lm also holds `bigram.sjli`, so every engine of this file maps the lexicon (the digit table with it), the
/// core part of the prediction index and the model's index (docs/spec/prediction-index-binary.md §7).
fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}

/// With `SHANJIE_TEST_ROOT` (the mapped run) the engines of this file read the mapped files: a run that built its tables would prove nothing.
/// All five sources, for the engine `Engine::new` + `load_lm` make and for the one the tests share (`engine`): a mirror without `bigram.sjli`, or
/// with a lexicon file that holds no digit table, fails here.
#[test]
fn the_mapped_run_maps_the_prediction_index() {
    if std::env::var_os("SHANJIE_TEST_ROOT").is_none() {
        return;
    }
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    assert_eq!((e.lexicon_source(), e.predidx_source(), e.capped_source(), e.digits_source(), e.lmidx_source()), ("mmap", "mmap", "mmap", "mmap", "mmap"));
    assert_eq!((engine().predidx_source(), engine().capped_source(), engine().lmidx_source(), digit_table().source()), ("mmap", "mmap", "mmap", "mmap"));
}
fn lm_path() -> PathBuf {
    let p = root().join("data/lm/bigram.sjlm");
    assert!(root().join("data/lm/classes.sjc").exists(), "data/lm/classes.sjc is missing: download it with `gh release download classes-v5 -R Nanako0129/shanjie -p classes.sjc -D data/lm` (or build it with tools/build_classes.py)");
    assert!(p.exists(), "data/lm/bigram.sjlm is missing: gh release download model-v6 -R Nanako0129/shanjie -p bigram.sjlm -D data/lm");
    p
}

struct Shared {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
}
fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        // As `Engine::load_lm` loads it: with `bigram.sjli` beside the model (the mapped run) the word offsets and back-off weights are read from it.
        let lm = Lm::load_indexed_for_profile(&lm_path(), core::lm::LmIdxFrom::Beside, Profile::Chat).unwrap();
        let dir = root().join("data/lexicon");
        // `ACG_PACK` (only for `measure_start_range_acg`) is the word pack's acg-add.tsv; its directory is the packs dir.
        let pack = std::env::var("ACG_PACK").ok().map(PathBuf::from);
        let packs = pack.as_deref().map(|f| (f.parent().unwrap(), PACK_ACG));
        // `PACKS=acg,it,meme,beauty` (docs/spec/lexicon-and-packs.md §4.1; `PACKS_DIR` defaults to data/packs): the shipping mask for the latency run.
        let packs = packs.or_else(|| packs_from_env().map(|(d, m)| (&*Box::leak(d.into_boxed_path()), m)));
        let (lex, pack_text) = load_lexicon_packs(&dir, packs).unwrap();
        let overlay = capping_overlay(&dir, &pack_text).unwrap();
        // The mapped run (`root`): the capped core `load_lm` gets (`load_capped_core`), which with predidx-core.sjpi in the folder is the
        // file's (its capped entries and its index mapped, the overlay files not read to cap it).
        let capped = if dir.join(PREDIDX_BIN_FILE).exists() {
            let core = load_capped_core(&lex.core_view(), &dir, &lm, None).unwrap();
            assert_eq!((core.source(), core.index_source()), ("mmap", "mmap"));
            Arc::new(CappedLexicon::layered(lex.clone(), Arc::new(core), &lm, None).unwrap())
        } else {
            Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap())
        };
        Shared { lex, lm: Arc::new(lm), capped }
    })
}
/// The `PACKS` environment variable (any comma list of `acg`, `quotes`, `it`, `meme`, `beauty`, `medical`, `legal`, `astro`, `acgmeme`, the pack files' names without `-add.tsv`) as a directory and a mask; `None` when unset.
fn packs_from_env() -> Option<(PathBuf, u32)> {
    let v = std::env::var("PACKS").ok()?;
    let mask = v.split(',').fold(0, |m, n| {
        m | PACK_FILES.iter().find(|(_, f)| f.strip_suffix("-add.tsv") == Some(n)).unwrap_or_else(|| panic!("PACKS takes acg, quotes, it, meme, beauty, medical, legal, astro, acgmeme or a comma list of them, not {n:?}")).0
    });
    Some((std::env::var("PACKS_DIR").map_or_else(|_| root().join("data/packs"), PathBuf::from), mask))
}
/// The distinct readings of the base lexicon, the three always-on overlay files and the enabled pack files, counted from the files, not from the
/// engine's loader: with `PACKS` set the latency run asserts the loaded lexicon has exactly this many, so a pack that did not load cannot pass.
/// The colloquial rows (tag `tone3::COLLOQ_TAG`, sandhi-add.tsv) are left out: the loader keeps them in a table of their own that
/// `Lexicon::reading_count` does not count (docs/spec/decoder.md §8.7).
fn expected_readings(packs: Option<(PathBuf, u32)>) -> usize {
    let dir = root().join("data/lexicon");
    let mut seen = std::collections::HashSet::new();
    for line in std::fs::read_to_string(dir.join("bopomola-data.txt")).unwrap().lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if !line.starts_with(['#', '_']) && f.len() == 3 && f[1].chars().count() == f[0].split('-').count() {
            seen.insert(f[0].to_string());
        }
    }
    let mut overlays: Vec<PathBuf> = ["overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv"].iter().map(|f| dir.join(f)).collect();
    if let Some((pdir, mask)) = packs {
        // Optional packs not yet in the tree: left out only while the file is absent.
        overlays.extend(PACK_FILES.iter().filter(|(b, _)| mask & b != 0).map(|(_, f)| pdir.join(f)).filter(|p| p.exists() || !p.ends_with("medical-add.tsv") && !p.ends_with("legal-add.tsv") && !p.ends_with("astro-add.tsv") && !p.ends_with("acgmeme-add.tsv")));
    }
    for f in overlays {
        seen.extend(std::fs::read_to_string(f).unwrap().lines().filter(|l| l.split('\t').nth(3) != Some(core::tone3::COLLOQ_TAG)).map(|l| l.split('\t').next().unwrap().to_string()));
    }
    seen.len()
}
fn digit_table() -> Arc<core::digits::DigitTable> {
    static T: OnceLock<Arc<core::digits::DigitTable>> = OnceLock::new();
    // As `Engine::new` gets it: the mapped lexicon's own table in the mapped run, `digits.tsv` otherwise.
    T.get_or_init(|| load_digit_table(&shared().lex, &root().join("data/lexicon")).expect("the digit table of data/lexicon")).clone()
}
/// `SHANJIE_TIMING_OUT`: when set, the timing tests below append their raw per-key times to that file, one line `test<TAB>pass<TAB>row<TAB>key<TAB>microseconds`
/// (names and numbers only, no key content); the reversal-digits measurement (the contract's §3.2 and §6.3.f) takes its p95 from these.
fn timing_out(test: &str, times: &[(usize, usize, usize, Duration)]) {
    let Some(path) = std::env::var_os("SHANJIE_TIMING_OUT") else { return };
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    let mut buf = String::new();
    for (pass, row, key, d) in times {
        buf.push_str(&format!("{test}\t{pass}\t{row}\t{key}\t{}\n", d.as_micros()));
    }
    f.write_all(buf.as_bytes()).unwrap();
}
const L: Layout = Layout::Standard;
const DAY: i64 = 20_000;

fn engine() -> Engine {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), L);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_today(Some(DAY));
    e
}

// ---------- key helpers ----------

fn is_tone(c: char) -> bool {
    "ˊˇˋ˙".contains(c)
}
/// Key presses of a syllable text such as `ㄋㄧˇ`, `ㄏㄠˇ`, `ㄨㄛˇ` or `˙ㄅㄚ`; tone one ends with the space bar.
fn syl_keys(syl: &str) -> Vec<Key> {
    let mut v = Vec::new();
    let mut toned = false;
    for c in syl.chars() {
        match L.key_of_tone(c) {
            Some(tk) if is_tone(c) => {
                v.push(Key::ch(tk, 0));
                toned = true;
            }
            _ => v.push(Key::ch(L.key_of_symbol(c).expect("symbol has a key"), 0)),
        }
    }
    if !toned {
        v.push(Key::new(KeyKind::Space));
    }
    v
}
/// Presses without the closing tone key: a pending unit.
fn pend_keys(chars: &str) -> Vec<Key> {
    chars.chars().map(|c| Key::ch(L.key_of_symbol(c).unwrap(), 0)).collect()
}
fn send(e: &mut Engine, keys: Vec<Key>) -> Output {
    let mut last = None;
    for k in keys {
        last = Some(e.key(k).unwrap());
    }
    last.unwrap()
}
/// Types the syllables (each closed) and then the pending characters.
fn typ(e: &mut Engine, syls: &[&str], pending: &str) -> Output {
    let mut keys: Vec<Key> = syls.iter().flat_map(|s| syl_keys(s)).collect();
    keys.extend(pend_keys(pending));
    send(e, keys)
}
fn kind(k: KeyKind) -> Key {
    Key::new(k)
}
fn digit(n: usize) -> Key {
    Key::ch(char::from_digit(n as u32, 10).unwrap(), 0)
}
fn shift_tab() -> Key {
    Key { kind: KeyKind::Tab, ch: '\0', modifiers: MOD_SHIFT }
}
fn cmd_bs() -> Key {
    Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }
}
fn comma() -> Key {
    Key::ch(',', MOD_SHIFT) // ，
}

/// The row an output shows (the passive row has `selected == None`).
fn row(o: &Output) -> Vec<String> {
    o.candidates.clone()
}
/// Output fields of a state with a passive prediction row.
fn assert_passive(o: &Output) {
    assert!(!o.candidates.is_empty() && o.candidates.len() <= 9);
    assert_eq!((o.selected, o.columns, o.first, o.total as usize), (None, 0, 0, o.candidates.len()));
}
fn assert_no_row(o: &Output) {
    assert_eq!((o.candidates.len(), o.selected, o.columns, o.first, o.total), (0, None, 0, 0, 0));
}

// ---------- the independent oracle (docs/spec/prediction.md §3.1) ----------

#[derive(Clone)]
enum Tok {
    Syl(&'static str),
    Punct(&'static str),
}
use Tok::*;

struct Oracle {
    /// Final row: (word, reading, start).
    items: Vec<(String, Vec<String>, usize)>,
    /// Start positions in the order they were queried (long starts far to near, then the cursor start, then with `mid`
    /// 3 the positions inside words), and those skipped for punctuation.
    queried: Vec<usize>,
    skipped: Vec<usize>,
    /// Long-start items after step 2 (before the cap), and items that the filter of step 1 removed.
    long_total: usize,
    filtered: Vec<String>,
    /// L (docs/spec/prediction.md §3.3 step 4: the long starts' items far to near, duplicates removed) and the cursor start's.
    long: Vec<(String, Vec<String>, usize)>,
    cursor: Vec<(String, Vec<String>, usize)>,
    /// docs/spec/prediction.md §3.1: the decoded words' starts used as long starts, and the positions inside words.
    word_starts: Vec<usize>,
    mid_starts: Vec<usize>,
}

/// Syllable keys for `predict`'s `units_of`: neutral tone goes last.
fn units_keys(syl: &str) -> String {
    let body: String = syl.chars().filter(|&c| c != '˙').collect();
    if syl.contains('˙') {
        format!("{body}˙")
    } else if syl.chars().any(is_tone) {
        body
    } else {
        format!("{body} ")
    }
}

/// Decode the tokens the way the engine's best path is made (no fixed words): each stretch between punctuation is a
/// sentence, the first starts from the left context's history word. Returns (word, syllable count, is punctuation).
fn ref_path(left: &str, toks: &[Tok]) -> Vec<(String, usize, bool)> {
    let s = shared();
    let lam = s.lm.scoring(Profile::Chat);
    let lkey = context_key(left);
    let first_prev = history(if lkey == "^" { "" } else { &lkey }, &s.lm).to_string();
    let mut path = Vec::new();
    let mut seg: Vec<String> = Vec::new();
    let mut prev = first_prev;
    let flush = |seg: &mut Vec<String>, prev: &str, path: &mut Vec<(String, usize, bool)>| {
        if !seg.is_empty() {
            let best = decode_segment(&s.capped, seg, &s.lm, lam, prev, End::Eos, 64).unwrap();
            for (w, _, _, l, ..) in &best[0].1 {
                path.push((w.to_string(), *l, false));
            }
            seg.clear();
        }
    };
    for t in toks {
        match t {
            Syl(y) => seg.push(y.to_string()),
            Punct(p) => {
                flush(&mut seg, &prev, &mut path);
                path.push((p.to_string(), 1, true));
                prev = "<s>".to_string();
            }
        }
    }
    flush(&mut seg, &prev, &mut path);
    path
}

fn oracle(left: &str, toks: &[Tok], pending: &str) -> Oracle {
    oracle_with(left, toks, pending, PREDICT_BACK, 3)
}

/// `back`: the start of every decoded word that begins at most that many tokens before the cursor is a long start
/// too (the last two words always are). `mid`: positions inside words within `back`; 0 none, 1 merged with the word
/// starts far to near, 2 after all word starts (far to near), 3 after everything (far to near; docs/spec/prediction.md §3.1, what
/// `oracle` and the engine use). No fixed words: the oracle decodes free text only.
fn oracle_with(left: &str, toks: &[Tok], pending: &str, back: usize, mid: u8) -> Oracle {
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let lam = s.lm.scoring(Profile::Chat);
    let n = toks.len();
    let path = ref_path(left, toks);
    // Token text: syllables show as one char, a punctuation mark as itself.
    let shown: Vec<String> = path.iter().flat_map(|(w, c, p)| if *p { vec![w.clone()] } else { w.chars().map(String::from).take(*c).collect() }).collect();
    assert_eq!(shown.len(), n);
    let is_punct = |i: usize| matches!(toks[i], Punct(_));
    let mut long_starts = Vec::new();
    let mut pos = n;
    for (i, (_, c, _)) in path.iter().rev().enumerate() {
        pos -= c;
        if i < 2 || pos + back >= n {
            long_starts.push(pos);
        }
    }
    long_starts.reverse();
    let extra: Vec<usize> = (n.saturating_sub(back)..n).filter(|p| !long_starts.contains(p)).collect();
    let (word_starts, mid_starts) = (long_starts.clone(), extra.clone());
    match mid {
        1 => {
            long_starts.extend(extra.iter().copied());
            long_starts.sort_unstable();
        }
        2 => long_starts.extend(extra.iter().copied()),
        _ => {}
    }
    let (mut skipped, mut queried, mut filtered) = (Vec::new(), Vec::new(), Vec::new());
    let mut query = |st: usize, skipped: &mut Vec<usize>, queried: &mut Vec<usize>| -> Vec<(String, Vec<String>, usize)> {
        if (st..n).any(is_punct) {
            skipped.push(st);
            return Vec::new();
        }
        queried.push(st);
        let mut keys: String = toks[st..n].iter().map(|t| if let Syl(y) = t { units_keys(y) } else { unreachable!() }).collect();
        keys.push_str(pending);
        let before: String = shown[..st].concat();
        let ck = context_key(&format!("{}{before}", context_key(left).replace('^', "")));
        let v = history(if ck == "^" { "" } else { &ck }, &s.lm);
        let here: String = shown[st..].concat();
        let units = units_of(&keys);
        predict(idx, &s.lm, lam, v, &units, Mode::P, 9)
            .into_iter()
            .filter_map(|(w, _, _, r)| {
                if w == here {
                    filtered.push(w);
                    None
                } else {
                    Some((w, r, st))
                }
            })
            .collect()
    };
    let mut long: Vec<(String, Vec<String>, usize)> = Vec::new();
    let mut seen_pos = Vec::new();
    for st in long_starts {
        if !seen_pos.contains(&st) {
            seen_pos.push(st);
            long.extend(query(st, &mut skipped, &mut queried));
        }
    }
    let mut seen = std::collections::HashSet::new();
    long.retain(|x| seen.insert(x.0.clone()));
    let long_total = long.len();
    let cursor_items = if pending.is_empty() { Vec::new() } else { query(n, &mut skipped, &mut queried) };
    let cursor = cursor_items.clone();
    let mut merged: Vec<_> = long.iter().take(3).cloned().collect();
    merged.extend(cursor_items);
    merged.extend(long.iter().skip(3).cloned());
    if mid == 3 {
        for st in extra {
            merged.extend(query(st, &mut skipped, &mut queried));
        }
    }
    let mut seen = std::collections::HashSet::new();
    merged.retain(|x| seen.insert(x.0.clone()));
    merged.truncate(9);
    Oracle { items: merged, queried, skipped, long_total, filtered, long, cursor, word_starts, mid_starts }
}

fn words(o: &Oracle) -> Vec<String> {
    o.items.iter().map(|i| i.0.clone()).collect()
}

/// Replays `toks` into a fresh engine (left context set), returns the engine and the last output.
fn build(left: &str, toks: &[Tok], pending: &str) -> (Engine, Output) {
    build_in(engine(), left, toks, pending)
}
fn build_in(mut e: Engine, left: &str, toks: &[Tok], pending: &str) -> (Engine, Output) {
    e.set_left_context(left);
    let mut keys = Vec::new();
    for t in toks {
        match t {
            Syl(y) => keys.extend(syl_keys(y)),
            Punct(_) => keys.push(comma()),
        }
    }
    keys.extend(pend_keys(pending));
    let o = send(&mut e, keys);
    (e, o)
}

// States (a)-(e) of docs/spec/prediction.md §10.
const A: (&str, &[Tok], &str) = ("我想喝一杯", &[], "ㄋ");
const B: (&str, &[Tok], &str) = ("我想", &[Syl("ㄏㄜ"), Syl("ㄧ"), Syl("ㄅㄟ")], "ㄋ");
const C: (&str, &[Tok], &str) = ("", &[Syl("ㄋㄧˇ"), Syl("ㄏㄠˇ"), Punct("，"), Syl("ㄨㄛˇ")], "ㄒ");
const D: (&str, &[Tok], &str) = ("我想喝一杯", &[Syl("ㄋㄞˇ"), Syl("ㄔㄚˊ")], "");
const E: (&str, &[Tok], &str) = ("", &[Syl("ㄇㄧㄥˊ"), Syl("ㄊㄧㄢ"), Syl("ㄗㄠˇ")], "ㄕ");
/// Two long starts and a history word from the left context on the first of them.
const F: (&str, &[Tok], &str) = ("明天早上我要先去銀行辦事", &[Syl("ㄏㄨㄟˊ"), Syl("ㄌㄞˊ"), Syl("ㄗㄞˋ")], "ㄕ");

fn check_state(name: &str, st: (&str, &[Tok], &str)) -> Oracle {
    let (left, toks, pending) = st;
    let want = oracle(left, toks, pending);
    let (_, o) = build(left, toks, pending);
    assert!(!want.items.is_empty(), "{name}: the oracle row is empty, the state proves nothing");
    assert_eq!(row(&o), words(&want), "{name}: the row differs from the independent computation");
    assert_passive(&o);
    want
}

#[test]
fn row_equals_the_independent_computation_in_states_a_to_e() {
    // (a) empty composition: only the cursor start, history from the left context.
    let a = check_state("a", A);
    assert_eq!(a.queried, vec![0]);
    // (b) words decoded before the cursor: long starts above 0, history from the display text.
    let b = check_state("b", B);
    assert!(b.queried.iter().any(|&s| s > 0 && s < 3), "b: a long start in the middle of the composition was queried: {:?}", b.queried);
    // (c) punctuation inside a long start's range: that start is skipped, the others are not.
    let c = check_state("c", C);
    assert!(!c.skipped.is_empty() && !c.queried.is_empty(), "c: skipped {:?} queried {:?}", c.skipped, c.queried);
    // (d) no pending unit, the decoded word is itself an item: it is filtered out.
    let d = check_state("d", D);
    assert!(d.filtered.iter().any(|w| w == "奶茶"), "d: the filter removed nothing: {:?}", d.filtered);
    assert!(!words(&d).contains(&"奶茶".to_string()));
    // (e) two word starts plus the cursor start with more than three long items: the cap works. docs/spec/prediction.md §3.1: the
    // position inside the first word is queried too.
    for (name, st) in [("e", E), ("f", F)] {
        let o = check_state(name, st);
        assert!(o.long_total > 3 && o.word_starts.len() == 2, "{name}: long items {} word starts {:?}", o.long_total, o.word_starts);
        assert!(!o.mid_starts.is_empty() && o.mid_starts.iter().all(|s| o.queried.contains(s)), "{name}: {:?} {:?}", o.mid_starts, o.queried);
    }
}

#[test]
fn enter_commits_with_a_passive_row_and_selects_with_an_entered_one() {
    // docs/spec/keys-and-composition.md §7.1: with the row passive, Enter is rule 12a (commit what is shown); entered, rule 1d.
    let (mut e, o) = build(A.0, A.1, A.2);
    assert_passive(&o);
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert!(o.handled && o.commit == "ㄋ" && o.preedit.is_empty(), "{}", o.commit);
    assert_no_row(&o);
    let (mut e, o) = build(A.0, A.1, A.2);
    let first = row(&o)[0].clone();
    e.key(kind(KeyKind::Tab)).unwrap();
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert!(o.commit.is_empty() && o.preedit == first, "{} {}", o.preedit, first);
}

#[test]
fn after_a_cup_the_row_has_milk_tea() {
    let (_, o) = build("我想喝一杯", &[], "ㄋ");
    assert!(row(&o).contains(&"奶茶".to_string()), "{:?}", row(&o));
    assert_passive(&o);
}

#[test]
fn no_compatible_candidate_means_no_row() {
    let mut e = engine();
    let o = typ(&mut e, &[], "ㄩㄛ");
    assert_no_row(&o);
    assert_eq!(o.preedit, "ㄩㄛ");
}

#[test]
fn no_model_no_row() {
    let mut e = Engine::with_lexicon(shared().lex.clone(), L);
    let o = typ(&mut e, &[], "ㄋ");
    assert_no_row(&o);
    let o = send(&mut e, vec![kind(KeyKind::Tab)]);
    assert!(o.handled, "Tab with a pending unit and no row is eaten (rule 13), not entered");
    assert_no_row(&o);
}

// ---------- entering and leaving ----------

#[test]
fn tab_enters_and_shift_tab_leaves() {
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    assert!(r.len() >= 3);
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    assert!(o.handled);
    assert_eq!((row(&o), o.selected, o.columns, o.first), (r.clone(), Some(0), 0, 0));
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    assert_eq!(o.selected, Some(1));
    let o = e.key(Key::new(KeyKind::Right)).unwrap();
    assert_eq!(o.selected, Some(2));
    let o = e.key(Key::new(KeyKind::Left)).unwrap();
    assert_eq!(o.selected, Some(1));
    let o = e.key(shift_tab()).unwrap();
    assert!(o.handled);
    assert_eq!((row(&o), o.selected), (r.clone(), None), "Shift+Tab leaves, the row stays");
    // Tab again re-enters at the first item.
    assert_eq!(e.key(kind(KeyKind::Tab)).unwrap().selected, Some(0));
    // Left at the first item stays; Tab stops at the last.
    assert_eq!(e.key(kind(KeyKind::Left)).unwrap().selected, Some(0));
    let mut last = None;
    for _ in 0..20 {
        last = e.key(kind(KeyKind::Tab)).unwrap().selected;
    }
    assert_eq!(last, Some(r.len() - 1));
    // Esc leaves too, the row stays, nothing is committed.
    let o = e.key(kind(KeyKind::Esc)).unwrap();
    assert_eq!((row(&o), o.selected, o.commit.as_str()), (r, None, ""));
}

#[test]
fn another_key_leaves_and_is_handled_as_usual() {
    let (mut e, _) = build(A.0, A.1, A.2);
    e.key(kind(KeyKind::Tab)).unwrap();
    // A zhuyin key: leaves, then replaces the pending initial (rule 9) and recomputes.
    let o = e.key(Key::ch('v', 0)).unwrap(); // standard layout: ㄒ
    assert_eq!(o.selected, None);
    assert_eq!(o.preedit, "ㄒ");
    let want = oracle(A.0, &[], "ㄒ");
    assert_eq!(row(&o), words(&want));
    // Shift is punctuation: leaves, then the mark enters the composition and the row is gone.
    e.key(kind(KeyKind::Tab)).unwrap();
    let o = e.key(comma()).unwrap();
    assert_eq!((o.preedit.as_str(), o.selected), ("，", None));
    assert_no_row(&o);
}

#[test]
fn digits_select_and_out_of_range_digits_are_swallowed() {
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    assert_eq!(r.len(), 9, "the state has a full row");
    e.key(kind(KeyKind::Tab)).unwrap();
    let o = e.key(digit(2)).unwrap();
    assert_eq!(o.preedit, r[1], "digit 2 picks the second item");
    assert_passive(&o);
    // A short row: digit 9 is beyond it and does nothing (still entered, same row).
    let (mut e, o) = build(A.0, A.1, "ㄌㄧㄚ");
    let r = row(&o);
    assert!((1..9).contains(&r.len()));
    e.key(kind(KeyKind::Tab)).unwrap();
    let o = e.key(digit(9)).unwrap();
    assert!(o.handled);
    assert_eq!((row(&o), o.selected, o.preedit.as_str()), (r, Some(0), "ㄌㄧㄚ"));
}

#[test]
fn enter_selects_the_highlighted_item() {
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    send(&mut e, vec![kind(KeyKind::Tab), kind(KeyKind::Right)]);
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!((o.preedit, o.commit.as_str()), (r[1].clone(), ""));
}

#[test]
fn backspace_with_a_pending_unit_leaves_deletes_the_symbol_and_recomputes() {
    // ㄋ then ㄧ pending: Tab, Backspace removes ㄧ, the row is the one for ㄋ again.
    let (mut e, _) = build(A.0, A.1, "ㄋㄧ");
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    assert_eq!(o.selected, Some(0));
    let o = e.key(kind(KeyKind::Backspace)).unwrap();
    assert_eq!((o.preedit.as_str(), o.selected), ("ㄋ", None));
    assert_eq!(row(&o), words(&oracle(A.0, &[], "ㄋ")));
    assert_passive(&o);
}

#[test]
fn backspace_with_only_whole_syllables_leaves_deletes_the_syllable_and_clears_the_row() {
    let mut e = engine();
    e.set_left_context("我想");
    let o = typ(&mut e, &["ㄋㄧˇ"], "");
    assert_passive(&o);
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    assert_eq!(o.selected, Some(0));
    let o = e.key(kind(KeyKind::Backspace)).unwrap();
    assert_eq!(o.preedit, "");
    assert_no_row(&o);
}

#[test]
fn cmd_backspace_is_swallowed_while_entered_and_cmd_c_passes_through() {
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    e.key(kind(KeyKind::Tab)).unwrap();
    e.key(kind(KeyKind::Right)).unwrap();
    let o = e.key(cmd_bs()).unwrap();
    assert!(o.handled);
    assert_eq!((row(&o), o.selected, o.preedit.as_str()), (r.clone(), Some(1), "ㄋ"));
    let o = e.key(Key::ch('c', MOD_COMMAND)).unwrap();
    assert!(!o.handled);
    assert_eq!((row(&o), o.selected, o.preedit.as_str()), (r, Some(1), "ㄋ"));
}

// ---------- selection ----------

#[test]
fn selection_replaces_the_readings_moves_the_cursor_and_fixes_the_word() {
    // Pending-only start: ㄋ -> 奶茶 (two syllables): the pending unit is dropped, the reading goes in.
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    let i = r.iter().position(|w| w == "奶茶").unwrap();
    let o = e.pick(i).unwrap().unwrap();
    assert_eq!((o.preedit.as_str(), o.cursor_utf16), ("奶茶", 2));
    assert_passive(&o);
    // The cursor is behind the word: one more syllable goes to its right.
    let o = send(&mut e, syl_keys("ㄅㄚ"));
    assert!(o.preedit.starts_with("奶茶"), "the fixed word stays: {}", o.preedit);
    assert_eq!(o.cursor_utf16, 3);

    // Long start: fix a one-character word over ㄗㄠˇ through the candidate window, type ㄕ, then pick 早上, which starts at
    // that syllable: the fixed word is overlapped and removed, the reading ㄗㄠˇ ㄕㄤˋ replaces the syllable and the pending unit.
    let mut e = engine();
    typ(&mut e, &["ㄇㄧㄥˊ", "ㄊㄧㄢ", "ㄗㄠˇ"], "");
    let mut o = e.key(kind(KeyKind::Space)).unwrap();
    for _ in 0..30 {
        if o.candidates[o.selected.unwrap()].chars().count() == 1 {
            break;
        }
        o = e.key(kind(KeyKind::Right)).unwrap();
    }
    let fixed = o.candidates[o.selected.unwrap()].clone();
    assert_eq!(fixed.chars().count(), 1);
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.preedit, format!("明天{fixed}"));
    let o = typ(&mut e, &[], "ㄘ");
    let i = row(&o).iter().position(|w| w == "早餐").expect("早餐 in the row");
    let o = e.pick(i).unwrap().unwrap();
    assert_eq!((o.preedit.as_str(), o.cursor_utf16), ("明天早餐", 4));
    assert_passive(&o);
    // The word is fixed: a further syllable does not change it.
    let o = send(&mut e, syl_keys("ㄗㄞˋ"));
    assert!(o.preedit.starts_with("明天早餐"), "{}", o.preedit);
}

#[test]
fn a_prediction_pick_is_learned_like_a_repick() {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), L);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.set_left_context("我想喝一杯");
    let o = typ(&mut e, &[], "ㄋ");
    let i = row(&o).iter().position(|w| w == "奶茶").unwrap();
    send(&mut e, vec![kind(KeyKind::Tab)]);
    for _ in 0..i {
        e.key(kind(KeyKind::Right)).unwrap();
    }
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.preedit, "奶茶");
    assert!(e.learner().records().is_empty(), "nothing is learned before the commit");
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, "奶茶");
    let r = e.learner().records();
    assert_eq!(r.len(), 1, "a prediction pick is recorded");
    assert_eq!((r[0].context.as_str(), r[0].reading.join("-"), r[0].word.as_str(), r[0].weight), ("一杯", "ㄋㄞˇ-ㄔㄚˊ".to_string(), "奶茶", 1.0));

    // Re-picking the same span in the candidate window is learned as before. The subject is the lexicon list, which now has the
    // row's items in front (docs/spec/prediction.md §5): the row is off.
    e.set_prediction(false).unwrap();
    e.set_left_context("我想喝一杯");
    typ(&mut e, &["ㄋㄞˇ", "ㄔㄚˊ"], "");
    send(&mut e, vec![kind(KeyKind::Space)]);
    let o = e.key(kind(KeyKind::Right)).unwrap();
    let second = o.candidates[o.selected.unwrap()].clone();
    e.key(kind(KeyKind::Enter)).unwrap();
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_ne!(o.commit, "", "something was committed ({second})");
    assert!(e.learner().records().iter().any(|r| r.word == second), "a candidate-window re-pick is learned");
}

#[test]
fn pick_selects_from_the_passive_row_and_fails_without_any_row() {
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    assert!(e.pick(r.len()).unwrap().is_none(), "outside the row");
    let o = e.pick(1).unwrap().expect("click on the not-entered row selects at once");
    assert_eq!(o.preedit, r[1]);
    assert_passive(&o);
    let r2 = row(&o);
    let o2 = e.pick(0).unwrap().expect("click on the passive continuation row selects the next word");
    assert_eq!(o2.preedit, format!("{}{}", r[1], r2[0]));
    e.key(kind(KeyKind::Esc)).unwrap();
    assert!(e.pick(0).unwrap().is_none(), "no row and no candidate window");
    // Entered row: same.
    let (mut e, o) = build(A.0, A.1, A.2);
    let r = row(&o);
    e.key(kind(KeyKind::Tab)).unwrap();
    assert_eq!(e.pick(2).unwrap().unwrap().preedit, r[2]);
}

// ---------- clearing ----------

/// "我想" before the cursor, ㄋㄧˇ typed, ㄏ pending: a state with a row.
fn with_row() -> Engine {
    let (e, o) = build("我想", &[Syl("ㄋㄧˇ")], "ㄏ");
    assert_passive(&o);
    e
}

#[test]
fn the_row_is_cleared_by_other_state_changes() {
    // cursor move (rule 17; with a pending unit Left does nothing and the row stays)
    let (mut e, o) = build("我想", &[Syl("ㄋㄧˇ"), Syl("ㄏㄠˇ")], "");
    assert_passive(&o);
    assert_no_row(&e.key(kind(KeyKind::Left)).unwrap());
    // punctuation
    assert_no_row(&with_row().key(comma()).unwrap());
    // Esc drops the pending unit (rule 12)
    assert_no_row(&with_row().key(kind(KeyKind::Esc)).unwrap());
    // the candidate window: the row is gone while it is open and does not come back after it closes
    let mut e = with_row();
    send(&mut e, vec![kind(KeyKind::Esc), kind(KeyKind::Space)]); // Esc: no row; Space opens the window
    let o = e.key(kind(KeyKind::Esc)).unwrap();
    assert_no_row(&o);
    // Space with the pending unit is not a tone key of a known syllable... use a state with a row and open the window
    let (mut e, o) = build("我想", &[Syl("ㄋㄧˇ"), Syl("ㄏㄠˇ")], "");
    assert_passive(&o);
    let o = e.key(kind(KeyKind::Space)).unwrap();
    assert!(o.selected == Some(0) && o.candidates.len() > 1, "the candidate window is open: the row's items first, then the lexicon's");
    let o = e.key(kind(KeyKind::Esc)).unwrap();
    assert_no_row(&o);
    // Enter commits
    let (mut e, _) = build("我想", &[Syl("ㄋㄧˇ"), Syl("ㄏㄠˇ")], "");
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, "你好");
    assert_no_row(&o);
    // delete a syllable (rule 18)
    let (mut e, _) = build("我想", &[Syl("ㄋㄧˇ"), Syl("ㄏㄠˇ")], "");
    assert_no_row(&e.key(kind(KeyKind::Backspace)).unwrap());
    // reset
    let mut e = with_row();
    assert_no_row(&e.reset(ResetMode::Discard));
    // set_profile and set_demote snapshots
    assert_no_row(&with_row().set_profile(Profile::Formal).unwrap());
    assert_no_row(&with_row().set_demote(false).unwrap());
    // 128 syllables auto-commit
    let mut e = engine();
    let mut last = None;
    for _ in 0..MAX_SYLLABLES {
        last = Some(typ(&mut e, &["ㄋㄧˇ"], ""));
    }
    let o = last.unwrap();
    assert!(!o.commit.is_empty(), "128 syllables commit");
    assert_no_row(&o);
}

#[test]
fn keys_that_do_nothing_keep_the_row() {
    let mut e = with_row();
    let r = row(&e.key(kind(KeyKind::Up)).unwrap());
    assert!(!r.is_empty());
    // a rule 1 pass-through keeps it as well
    let o = e.key(Key::ch('c', MOD_COMMAND)).unwrap();
    assert!(!o.handled);
    assert_eq!(row(&o), r);
}

#[test]
fn a_syllable_the_lexicon_lacks_leaves_the_row_alone() {
    let mut e = engine();
    e.set_left_context("我想");
    let o = typ(&mut e, &[], "ㄋ");
    let r = row(&o);
    // tone key after ㄋ alone: "ㄋˇ" is not a syllable; rule 10 returns early and the row stays
    let o = e.key(Key::ch('3', 0)).unwrap();
    assert_eq!((o.preedit.as_str(), row(&o)), ("ㄋ", r));
}

#[test]
fn the_row_is_empty_when_the_cursor_is_not_at_the_end() {
    // ㄋㄧˇ ㄏㄠˇ, cursor between them, then a new initial: the cursor start is not the end of the composition.
    let mut e = engine();
    e.set_left_context("我想");
    typ(&mut e, &["ㄋㄧˇ", "ㄏㄠˇ"], "");
    e.key(kind(KeyKind::Left)).unwrap();
    let o = e.key(Key::ch('s', 0)).unwrap(); // ㄋ
    assert_eq!(o.preedit, "你ㄋ好");
    assert_no_row(&o);
}

#[test]
fn right_and_end_at_the_end_keep_the_row() {
    let (mut e, o) = build("我想", &[Syl("ㄋㄧˇ")], "");
    let r = row(&o);
    assert_passive(&o);
    for k in [KeyKind::Right, KeyKind::End] {
        let o = e.key(kind(k)).unwrap();
        assert!(o.handled);
        assert_eq!((row(&o), o.selected), (r.clone(), None), "{}: nothing moved, the row stays", k as u32);
    }
    // Left does move the cursor and clears it.
    assert_no_row(&e.key(kind(KeyKind::Left)).unwrap());
}

/// The production path: `Engine::new` (demotion table loaded) and `load_lm` (index built eagerly).
#[test]
fn production_path_shows_milk_tea_and_equals_the_oracle() {
    let mut e = Engine::new(&root().join("data/lexicon"), L).unwrap();
    e.load_lm(&lm_path()).unwrap();
    e.set_left_context(A.0);
    let o = typ(&mut e, &[], "ㄋ");
    assert!(row(&o).contains(&"奶茶".to_string()), "{:?}", row(&o));
    assert_passive(&o);
    assert_eq!(row(&o), words(&oracle(A.0, A.1, A.2)));
    // and a state with long starts, through the same engine
    e.reset(ResetMode::Discard);
    e.set_left_context(F.0);
    let o = typ(&mut e, &["ㄏㄨㄟˊ", "ㄌㄞˊ", "ㄗㄞˋ"], "ㄕ");
    assert_eq!(row(&o), words(&oracle(F.0, F.1, F.2)));
}

// ---------- timing (docs/spec/prediction.md §10; `cargo test --release -- --ignored --nocapture timing`) ----------

fn rss_kb() -> u64 {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().parse().unwrap()
}

/// Every key of every typing76 sample (chat profile, with its left context), through `Engine::key`. `PACKS=acg` or a comma list such as `PACKS=acg,it,meme,beauty`
/// (`PACKS_DIR`, default data/packs) loads the word packs first and asserts the lexicon size (docs/spec/lexicon-and-packs.md §4.1):
/// `PACKS=acg,it,meme,beauty cargo test --release -p core --test engine_predict timing_typing76_keys -- --ignored --nocapture --exact`.
#[test]
#[ignore]
fn timing_typing76_keys() {
    time_typing76(None);
}

/// docs/spec/keys-and-composition.md §5.4: a 128-syllable sentence without punctuation (typing76 readings, one after the other, the last
/// cut to fit),
/// typed key by key into the shipping engine (n-gram, small model, colloquial table, chat), the way `shanjie-replay --rerank each` does:
/// the job of each syllable is run and applied before the next. Five rounds; per round the p95 of the key path with rerank on, the p95 of
/// `RerankJob::run`, and the p95 of the key path with rerank off (the head is frozen with rerank off too, so a key decodes
/// at most a stretch of W characters), and the slowest single key of each setting. Printed,
/// and asserted at the spec's limits (16 ms, 300 ms, 16 ms) on the median of the five rounds. Run it at low load:
/// `cargo test --release -p core --test engine_predict timing_composition_cap -- --ignored --nocapture`.
#[test]
#[ignore]
fn timing_composition_cap_128_syllables() {
    let text = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let mut syls: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let reading: Vec<&str> = line.split('|').nth(2).unwrap().split(' ').collect();
        let room = MAX_SYLLABLES - syls.len();
        syls.extend(reading.iter().take(room).map(|s| s.to_string()));
    }
    assert_eq!(syls.len(), MAX_SYLLABLES, "the typing76 readings (the last one cut short) fill the composition exactly");
    let data = |f: &str| root().join("data/lm").join(f);
    let build = |rerank: bool| {
        let mut e = Engine::new(&root().join("data/lexicon"), L).unwrap();
        e.load_lm(&data("bigram.sjlm")).unwrap();
        e.load_tinylm(&data("tinylm.sjtl")).unwrap();
        e.set_rerank(rerank).unwrap();
        e
    };
    let p95 = |mut v: Vec<Duration>| {
        v.sort();
        v[v.len() * 95 / 100]
    };
    let median = |mut v: Vec<Duration>| {
        v.sort();
        v[v.len() / 2]
    };
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let (mut on_keys, mut on_jobs, mut off_keys) = (Vec::new(), Vec::new(), Vec::new());
    // The slowest single key of every round: (milliseconds, the syllable it finished), rerank on and rerank off.
    let (mut on_max, mut off_max) = (Vec::new(), Vec::new());
    for round in 0..5 {
        for rerank in [true, false] {
            let mut e = build(rerank);
            let (mut keys, mut jobs, mut max) = (Vec::new(), Vec::new(), (Duration::ZERO, 0));
            for (n, s) in syls.iter().enumerate() {
                for k in syl_keys(s) {
                    let t = Instant::now();
                    e.key(k).unwrap();
                    let d = t.elapsed();
                    keys.push(d);
                    if d > max.0 {
                        max = (d, n + 1);
                    }
                }
                if let Some(job) = e.take_rerank_job() {
                    let t = Instant::now();
                    let r = job.run();
                    jobs.push(t.elapsed());
                    e.apply_rerank(r).unwrap();
                }
            }
            if rerank {
                on_keys.push(p95(keys));
                on_jobs.push(p95(jobs));
                on_max.push(max);
            } else {
                off_keys.push(p95(keys));
                off_max.push(max);
            }
        }
        println!(
            "round {round}: rerank on key p95 {:.3} ms (max {:.3} ms at syllable {}), RerankJob::run p95 {:.3} ms; rerank off key p95 {:.3} ms (max {:.3} ms at syllable {})",
            ms(on_keys[round]), ms(on_max[round].0), on_max[round].1, ms(on_jobs[round]), ms(off_keys[round]), ms(off_max[round].0), off_max[round].1
        );
    }
    let (k_on, j_on, k_off) = (median(on_keys), median(on_jobs), median(off_keys));
    println!("median of 5: rerank on key p95 {:.3} ms, RerankJob::run p95 {:.3} ms; rerank off key p95 {:.3} ms", ms(k_on), ms(j_on), ms(k_off));
    // docs/spec/keys-and-composition.md §5.4: the slowest single key per setting (a key over 50 ms has to be explained).
    let worst = |v: &[(Duration, usize)]| *v.iter().max().unwrap();
    let (w_on, w_off) = (worst(&on_max), worst(&off_max));
    println!("slowest single key over the 5 rounds: rerank on {:.3} ms (syllable {}), rerank off {:.3} ms (syllable {})", ms(w_on.0), w_on.1, ms(w_off.0), w_off.1);
    assert!(k_on < key_budget::key_budget(), "rerank on: key path p95 over the key budget");
    assert!(j_on < Duration::from_millis(300), "RerankJob::run p95 over 300 ms");
    assert!(k_off < key_budget::key_budget(), "rerank off: key path p95 over the key budget");
}

/// The same with the abbreviation composer on (docs/spec/prediction.md §6).
#[test]
#[ignore]
fn timing_typing76_keys_abbreviation() {
    time_typing76_in(None, true);
}

/// Real picks from the typing76 rows: for each sample, two short sessions (after the first key of the first
/// syllable, and after the first key of the second) pick the row's second item, then commit, so the store holds
/// records that match the situations the timed pass visits and the promotion and sorting run on them.
fn teach_typing76_picks(dir: &Path) -> usize {
    let text = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let mut e = engine();
    e.set_learning(true);
    e.learning_open(dir).unwrap();
    let mut checks: Vec<(String, String, String)> = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split('|').collect();
        let syls: Vec<&str> = f[2].split(' ').collect();
        for upto in 0..syls.len().min(2) {
            e.set_left_context(f[0]);
            let mut keys: Vec<Key> = syls[..upto].iter().flat_map(|y| syl_keys(y)).collect();
            keys.extend(syl_keys(syls[upto]).into_iter().take(1));
            let o = send(&mut e, keys);
            if o.candidates.len() > 1 {
                e.key(kind(KeyKind::Tab)).unwrap();
                e.key(kind(KeyKind::Right)).unwrap();
                e.key(kind(KeyKind::Enter)).unwrap();
                e.key(kind(KeyKind::Enter)).unwrap();
                // Not every pick is read back (a later pick under the same key can outrank it); one is checked below.
                if upto == 0 && checks.len() < 5 {
                    checks.push((f[0].to_string(), syls[0].to_string(), o.candidates[1].clone()));
                }
            } else {
                e.reset(ResetMode::Discard);
            }
        }
    }
    // The store is read back: in the situation of the first keys of several samples the taught item is now first.
    let mut first = 0;
    for (left, syl, word) in &checks {
        e.set_left_context(left);
        let o = send(&mut e, syl_keys(syl).into_iter().take(1).collect());
        first += (o.candidates.first() == Some(word)) as usize;
        e.reset(ResetMode::Discard);
    }
    println!("read back: {first} of {} checked picks are first", checks.len());
    assert!(first > 0, "the taught picks must show up in the rows the timed pass visits");
    e.learner().records().len()
}

/// Taught picks only (the store the timed rows really hit).
#[test]
#[ignore]
fn timing_typing76_keys_with_taught_picks() {
    let dir = tmp_dir("timing-taught");
    println!("taught records: {}", teach_typing76_picks(&dir));
    time_typing76(Some(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Taught picks plus synthetic records up to the capacity: matching records are in long buckets.
#[test]
#[ignore]
fn timing_typing76_keys_with_taught_picks_and_50k() {
    let dir = tmp_dir("timing-taught50k");
    let taught = teach_typing76_picks(&dir);
    let (store, mut records, _) = LearnStore::open(&dir).unwrap();
    records.extend(synthetic_records(core::learn::CAPACITY - taught));
    store.save(&records).unwrap();
    drop(store);
    println!("taught records: {taught}, total {}", records.len());
    time_typing76(Some(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Taught picks plus synthetic records up to the capacity, with the abbreviation composer on.
#[test]
#[ignore]
fn timing_typing76_keys_with_taught_picks_and_50k_abbreviation() {
    let dir = tmp_dir("timing-taught50k-abbr");
    let taught = teach_typing76_picks(&dir);
    let (store, mut records, _) = LearnStore::open(&dir).unwrap();
    records.extend(synthetic_records(core::learn::CAPACITY - taught));
    store.save(&records).unwrap();
    drop(store);
    println!("taught records: {taught}, total {}", records.len());
    time_typing76_in(Some(&dir), true);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The two 50k passes above in the macOS shell's mode with the small model's order (its `predictionModel` preference on; `time_typing76_with`'s `model`): the plan copies the learner's
/// weights for the job (docs/spec/prediction.md §3.3 step 8), which the key path pays for.
#[test]
#[ignore]
fn timing_typing76_keys_with_taught_picks_and_50k_model_order() {
    timing_50k_model_order(false);
}

#[test]
#[ignore]
fn timing_typing76_keys_with_taught_picks_and_50k_model_order_abbreviation() {
    timing_50k_model_order(true);
}

fn timing_50k_model_order(abbr: bool) {
    let dir = tmp_dir(if abbr { "timing-taught50k-model-abbr" } else { "timing-taught50k-model" });
    let taught = teach_typing76_picks(&dir);
    let (store, mut records, _) = LearnStore::open(&dir).unwrap();
    records.extend(synthetic_records(core::learn::CAPACITY - taught));
    store.save(&records).unwrap();
    drop(store);
    println!("taught records: {taught}, total {}", records.len());
    time_typing76_with(Some(&dir), abbr, false, true);
    let _ = std::fs::remove_dir_all(&dir);
}

fn synthetic_records(count: usize) -> Vec<Record> {
    let text = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let mut readings: Vec<Vec<String>> = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let syls: Vec<String> = line.split('|').nth(2).unwrap().split(' ').map(String::from).collect();
        for n in 1..=syls.len().min(4) {
            for st in 0..=(syls.len() - n) {
                if !readings.contains(&syls[st..st + n].to_vec()) {
                    readings.push(syls[st..st + n].to_vec());
                }
            }
        }
    }
    let keys: Vec<String> = "我你他想要去吃喝一杯這那有是不了的們".chars().flat_map(|a| "我你他想要去吃喝一杯這那".chars().map(move |b| format!("{a}{b}"))).collect();
    println!("synthetic: {count} records on {} readings, {} keys", readings.len(), keys.len());
    (0..count).map(|i| rec(&keys[i % keys.len()], &readings[i % readings.len()], &format!("測{i}"))).collect()
}

/// A learning file of 50,000 synthetic records (the capacity) on the readings the samples type: prefixes of the
/// samples' syllables under varied two-character keys, so every lookup scans a long bucket and none matches an item.
#[test]
#[ignore]
fn timing_typing76_keys_with_50k_records() {
    let dir = tmp_dir("timing");
    seed(&dir, &synthetic_records(core::learn::CAPACITY));
    time_typing76(Some(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

fn time_typing76(dir: Option<&Path>) {
    time_typing76_in(dir, false);
}

/// docs/spec/prediction.md §6: the keys of the abbreviation variant, fully determined. The reading is cut into groups of two
/// syllables (the last group one when the count is odd); each group's target is the sentence's characters at those
/// positions. Per group: the first zhuyin key of each syllable, then, if the target is in the row, Tab and its digit,
/// else Esc and the group's full syllables. The sentence ends with Enter.
fn abbreviation_keys(e: &mut Engine, sent: &str, reading: &str, mut each: impl FnMut(&mut Engine, Key) -> Output) {
    let syls: Vec<&str> = reading.split(' ').collect();
    let chars: Vec<char> = sent.chars().collect();
    assert_eq!(chars.len(), syls.len());
    for (g, group) in syls.chunks(2).enumerate() {
        let target: String = chars[g * 2..g * 2 + group.len()].iter().collect();
        let mut o = None;
        for y in group {
            // The first zhuyin key; a neutral tone written in front (`˙ㄅㄚ`) is a tone key, not a symbol.
            let k = syl_keys(y).into_iter().find(|k| L.symbol_of(k.ch).is_some()).unwrap();
            o = Some(each(e, k));
        }
        let row = o.unwrap().candidates;
        match row.iter().position(|w| *w == target) {
            Some(i) => {
                each(e, kind(KeyKind::Tab));
                each(e, digit(i + 1));
            }
            None => {
                each(e, kind(KeyKind::Esc));
                group.iter().flat_map(|y| syl_keys(y)).for_each(|k| drop(each(e, k)));
            }
        }
    }
    each(e, kind(KeyKind::Enter));
}

fn time_typing76_in(dir: Option<&Path>, abbr: bool) {
    time_typing76_with(dir, abbr, false, false);
}

/// The same pass with the English-mixing switch on and the digit table loaded (docs/spec/english-mixed.md §13.1): the keys of
/// Chinese typed right, every key through the digit layer's scoring.
#[test]
#[ignore]
fn timing_typing76_keys_digits() {
    time_typing76_with(None, false, true, false);
}

#[test]
#[ignore]
fn timing_typing76_keys_with_taught_picks_and_50k_digits() {
    let dir = tmp_dir("timing-taught50k-digits");
    let taught = teach_typing76_picks(&dir);
    let (store, mut records, _) = LearnStore::open(&dir).unwrap();
    records.extend(synthetic_records(core::learn::CAPACITY - taught));
    store.save(&records).unwrap();
    drop(store);
    println!("taught records: {taught}, total {}", records.len());
    time_typing76_with(Some(&dir), false, true, false);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the digit table adds to building an engine: `Engine::new` + `load_lm` without and with `data/lexicon/digits.tsv` (the legal tails of
/// the lexicon and the best entry of every word the table names are built in `load_lm`). Printed, not asserted.
#[test]
#[ignore]
fn digits_engine_load_cost() {
    let dir = root().join("data/lexicon");
    let tmp = std::env::temp_dir().join(format!("shanjie-digits-load-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    for f in std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()) {
        // Without the mapped files too (the mapped run's folder has them): a lexicon file built with digits.tsv is stale in a folder without it, and
        // load-derived.sjld is refused by an engine whose lexicon came from the texts.
        if f != "digits.tsv" && f != LEXICON_BIN_FILE && f != PREDIDX_BIN_FILE && f != LOAD_DERIVED_BIN_FILE {
            #[cfg(unix)]
            std::os::unix::fs::symlink(dir.join(&f), tmp.join(&f)).unwrap();
            #[cfg(windows)]
            std::fs::copy(dir.join(&f), tmp.join(&f)).unwrap();
        }
    }
    for round in 0..2 {
        for (name, d) in [("without digits.tsv", &tmp), ("with digits.tsv", &dir)] {
            let t = Instant::now();
            let mut e = Engine::new(d, L).unwrap();
            let t_new = t.elapsed();
            let t = Instant::now();
            e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
            println!("round {round} {name}: Engine::new {:?}, load_lm {:?}", t_new, t.elapsed());
        }
    }
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// The keys of digit strings (the work the digit layer adds: scoring five splits per key): 200 passes over a few strings with Zhuyin
/// after them, per key. Printed; the assertion is the spec's p95 < 16 ms.
#[test]
#[ignore]
fn timing_digit_keys() {
    let mut e = engine();
    e.set_digit_table(Some(digit_table()));
    e.set_english(true).unwrap();
    e.key(Key::ch('2', 0)).unwrap();
    e.reset(ResetMode::Discard);
    let scripts = ["2026su06", "2026/10/15", "1984", "3.14", "101o4", "100m06", "1258901258", "84", "504"];
    let mut times = Vec::new();
    let mut raw = Vec::new();
    for pass in 0..200 {
        for (row, sc) in scripts.iter().enumerate() {
            e.set_left_context("下午");
            for (ki, c) in sc.chars().chain(['\n']).enumerate() {
                let k = if c == '\n' { kind(KeyKind::Enter) } else { Key::ch(c, 0) };
                let t = Instant::now();
                e.key(k).unwrap();
                times.push(t.elapsed());
                raw.push((pass, row, ki, *times.last().unwrap()));
            }
        }
    }
    timing_out("timing_digit_keys", &raw);
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!("digit keys: {} keys p50 {:.3} ms p95 {:.3} ms max {:.3} ms", times.len(), ms(times[times.len() / 2]), ms(times[times.len() * 95 / 100]), ms(times[times.len() - 1]));
    assert!(times[times.len() * 95 / 100] < key_budget::key_budget(), "p95 over the key budget (common/key_budget.rs)");
}

/// Keycaps of the reversal-digits probe (cli `english-sim --keys`): `_` Space, `<` Backspace, an upper-case letter Shift+letter.
fn cap_key(c: char) -> Key {
    match c {
        '_' => Key::new(KeyKind::Space),
        '<' => Key::new(KeyKind::Backspace),
        c if c.is_ascii_uppercase() => Key::ch(c.to_ascii_lowercase(), MOD_SHIFT),
        c => Key::ch(c, 0),
    }
}

/// The keys of reversed syllables (the first 500 `perm-adj` lines of the reversal-digits set `z_rows.tsv`, `SHANJIE_TIMING_ROWS`): 200 passes, per key
/// of the `keys` column (the `prefix` is typed first, untimed). The engine is the one of `timing_digit_keys`. Printed; the assertion is the spec's p95 < 16 ms.
/// The variable unset: a NOTE and nothing else.
#[test]
#[ignore]
fn timing_reversed_keys() {
    let Some(path) = std::env::var_os("SHANJIE_TIMING_ROWS") else {
        println!("NOTE: SHANJIE_TIMING_ROWS is not set (the reversal-digits `z_rows.tsv`); timing_reversed_keys skipped");
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let rows: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect::<Vec<_>>()).filter(|f| f.len() == 4 && f[0].split('|').nth(2) == Some("perm-adj")).take(500).collect();
    assert_eq!(rows.len(), 500, "fewer than 500 perm-adj lines");
    let mut e = engine();
    e.set_digit_table(Some(digit_table()));
    e.set_english(true).unwrap();
    e.key(Key::ch('2', 0)).unwrap();
    e.reset(ResetMode::Discard);
    let (mut times, mut raw) = (Vec::new(), Vec::new());
    for pass in 0..200 {
        for (row, f) in rows.iter().enumerate() {
            e.reset(ResetMode::Discard);
            e.set_left_context(f[1]);
            f[2].chars().for_each(|c| drop(e.key(cap_key(c)).unwrap()));
            for (ki, c) in f[3].chars().enumerate() {
                let t = Instant::now();
                e.key(cap_key(c)).unwrap();
                let d = t.elapsed();
                times.push(d);
                raw.push((pass, row, ki, d));
            }
        }
    }
    timing_out("timing_reversed_keys", &raw);
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!("reversed keys: {} keys p50 {:.3} ms p95 {:.3} ms max {:.3} ms", times.len(), ms(times[times.len() / 2]), ms(times[times.len() * 95 / 100]), ms(times[times.len() - 1]));
    assert!(times[times.len() * 95 / 100] < key_budget::key_budget(), "p95 over the key budget (common/key_budget.rs)");
}

/// `model`: the macOS shell's background mode with the small model's order, as with its `predictionModel` preference on (`set_pred_async`, `set_pred_model`, the correction on): each key's jobs are
/// taken and dropped untimed, as the shell hands them to its runners, so only the key path is timed (docs/spec/prediction.md §3.3 step 8).
fn time_typing76_with(dir: Option<&Path>, abbr: bool, digits: bool, model: bool) {
    let s = shared();
    // `PACKS` (docs/spec/lexicon-and-packs.md §4.1): the lexicon must hold the base plus the named packs, not fall back to the pack-less one.
    if let Some(p) = packs_from_env() {
        assert_eq!(s.lex.reading_count(), expected_readings(Some(p)), "the loaded lexicon is not base + the packs named by PACKS");
    }
    let rss0 = rss_kb();
    let t = Instant::now();
    s.capped.predict_index(&s.lm);
    println!("index build {:?}; rss {} -> {} KiB", t.elapsed(), rss0, rss_kb());
    let text = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    let mut times: Vec<Duration> = Vec::new();
    let mut slow: Vec<(Duration, usize, usize, KeyKind)> = Vec::new();
    let mut raw: Vec<(usize, usize, usize, Duration)> = Vec::new();
    let mut rows = 0;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split('|').collect();
        let (left, reading) = (f[0], f[2]);
        let mut e = if model { model_engine(true, true) } else { engine() };
        if digits {
            e.set_digit_table(Some(digit_table()));
            e.set_english(true).unwrap();
            // The shell builds what the digit layer needs once, in `load_lm`; this engine got its model by `set_lm`, so it is built by the
            // first digit key. That key is pressed here, untimed, and the composition dropped (see `digits_engine_load_cost` for its time).
            e.key(Key::ch('2', 0)).unwrap();
            e.reset(ResetMode::Discard);
        }
        if let Some(d) = dir {
            e.set_learning(true);
            e.learning_open(d).unwrap();
        }
        e.set_left_context(left);
        let mut ki = 0;
        let mut timed = |e: &mut Engine, k: Key| {
            let t = Instant::now();
            let o = e.key(k).unwrap();
            let d = t.elapsed();
            if model {
                drop(e.take_pred_job());
                drop(e.take_rerank_job());
            }
            times.push(d);
            slow.push((d, rows, ki, k.kind));
            raw.push((0, rows, ki, d));
            ki += 1;
            o
        };
        if abbr {
            e.set_abbreviation(true).unwrap();
            abbreviation_keys(&mut e, f[1], reading, &mut timed);
        } else {
            let mut keys: Vec<Key> = reading.split(' ').flat_map(syl_keys).collect();
            keys.push(kind(KeyKind::Enter));
            keys.into_iter().for_each(|k| drop(timed(&mut e, k)));
        }
        rows += 1;
    }
    if digits && dir.is_none() && !abbr {
        timing_out("timing_typing76_keys_digits", &raw);
    }
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    slow.sort_by_key(|x| x.0);
    for (d, r, k, kd) in slow.iter().rev().take(3) {
        println!("slowest: {:.3} ms at row {r} key {k}{}", ms(*d), if *kd == KeyKind::Enter { " (Enter: commit, learning write)" } else { "" });
    }
    println!("keys over 16 ms: {}", times.iter().filter(|d| **d > Duration::from_millis(16)).count());
    println!(
        "typing76{}{}{}{}: rows {rows} keys {} p50 {:.3} ms p95 {:.3} ms max {:.3} ms",
        if model { " + model order" } else { "" },
        if dir.is_some() { " + store" } else { "" },
        if abbr { " + abbreviation" } else { "" },
        if digits { " + digits" } else { "" },
        times.len(),
        ms(times[times.len() / 2]),
        ms(times[times.len() * 95 / 100]),
        ms(times[times.len() - 1])
    );
    println!("rss after: {} KiB", rss_kb());
    assert!(times[times.len() * 95 / 100] < key_budget::key_budget(), "p95 over the key budget (common/key_budget.rs)");
}

// ---------- docs/spec/prediction.md §3.3: learning from prediction picks, reordering, switch ----------

use core::learn::Record;
use core::learn_store::LearnStore;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("shanjie-predict-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}
fn rec(context: &str, reading: &[String], word: &str) -> Record {
    Record { context: context.to_string(), reading: reading.to_vec(), word: word.to_string(), weight: 1.0, day: DAY }
}
/// Writes a learning file holding `records` (a temporary directory only).
fn seed(dir: &Path, records: &[Record]) {
    let (store, _, _) = LearnStore::open(dir).unwrap();
    store.save(records).unwrap();
}
/// A learning engine; with `dir` it reads that directory's file and writes into it.
fn learner_engine(profile: Profile, dir: Option<&Path>) -> Engine {
    let mut e = engine();
    e.set_profile(profile).unwrap();
    e.set_learning(true);
    if let Some(d) = dir {
        e.learning_open(d).unwrap();
    }
    e
}
/// Enters the row and moves the selection to `word`.
fn enter_on(e: &mut Engine, word: &str) {
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    let i = row(&o).iter().position(|w| w == word).unwrap_or_else(|| panic!("{word} is not in {:?}", row(&o)));
    for _ in 0..i {
        e.key(kind(KeyKind::Right)).unwrap();
    }
}
/// Tab to the item, Enter: selects `word` from the row.
fn pick_word(e: &mut Engine, word: &str) -> Output {
    enter_on(e, word);
    e.key(kind(KeyKind::Enter)).unwrap()
}
/// The row for `left` + `pending` in a fresh engine with an empty learner.
fn fresh_row(profile: Profile, left: &str, pending: &str) -> Vec<String> {
    let mut e = engine();
    e.set_profile(profile).unwrap();
    e.set_left_context(left);
    row(&typ(&mut e, &[], pending))
}
fn milk_reading() -> Vec<String> {
    vec!["ㄋㄧㄡˊ".to_string(), "ㄋㄞˇ".to_string()]
}
/// Pick `word` from the row for `left` + `pending` and commit it.
fn teach(e: &mut Engine, left: &str, pending: &str, word: &str) {
    e.set_left_context(left);
    typ(e, &[], pending);
    pick_word(e, word);
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, word);
}

#[test]
fn t1_the_written_milk_case() {
    let mut e = learner_engine(Profile::Formal, None);
    e.set_left_context("我想喝一杯");
    let base = row(&typ(&mut e, &[], "ㄋ"));
    // Under v1.4.0 S13 + SJ-LM-8-18M, 牛奶 is already index 0; test on 奶茶 (also in the row after index 0).
    let target = "奶茶";
    let reading = vec!["ㄋㄞˇ".to_string(), "ㄔㄚˊ".to_string()];
    assert_ne!(base[0], target, "precondition: {base:?}");
    assert!(base.iter().skip(1).any(|w| w == target), "precondition: {target} in the row after the first item {base:?}");
    enter_on(&mut e, target);
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.preedit, target);
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, target);
    let r = e.learner().records();
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].context.as_str(), r[0].reading.clone(), r[0].word.as_str(), r[0].weight), ("一杯", reading, target, 1.0));

    e.set_left_context("我想喝一杯");
    let again = row(&typ(&mut e, &[], "ㄋ"));
    let mut want = vec![target.to_string()];
    want.extend(base.iter().filter(|w| *w != target).cloned());
    assert_eq!(again, want, "the learned item first, the rest in the model order");
    assert!(again.len() <= 9);
    assert_eq!(again.iter().collect::<std::collections::HashSet<_>>().len(), again.len(), "no duplicates");
}

#[test]
fn t2_gates_record_nothing() {
    let sets = |e: &mut Engine| {
        e.set_left_context("我想喝一杯");
        typ(e, &[], "ㄋ");
    };
    // learning off when picked, on again at the commit
    let mut e = learner_engine(Profile::Formal, None);
    e.set_learning(false);
    sets(&mut e);
    pick_word(&mut e, "牛奶");
    e.set_learning(true);
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "牛奶");
    assert_eq!(e.learner().records().len(), 0, "off at the pick");
    // on at the pick, off at the commit
    let mut e = learner_engine(Profile::Formal, None);
    sets(&mut e);
    pick_word(&mut e, "牛奶");
    e.set_learning(false);
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "牛奶");
    assert_eq!(e.learner().records().len(), 0, "off at the commit");
    // Esc
    let mut e = learner_engine(Profile::Formal, None);
    sets(&mut e);
    pick_word(&mut e, "牛奶");
    let o = e.key(kind(KeyKind::Esc)).unwrap();
    assert_eq!(o.commit, "");
    assert_eq!(e.learner().records().len(), 0, "Esc");
    // reset, both modes
    for mode in [ResetMode::Commit, ResetMode::Discard] {
        let mut e = learner_engine(Profile::Formal, None);
        sets(&mut e);
        pick_word(&mut e, "牛奶");
        e.reset(mode);
        assert_eq!(e.learner().records().len(), 0, "reset");
    }
    // the control: the same steps with the gates open record one
    let mut e = learner_engine(Profile::Formal, None);
    sets(&mut e);
    pick_word(&mut e, "牛奶");
    e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(e.learner().records().len(), 1);
}

#[test]
fn t3_a_single_character_needs_a_han_context() {
    // No Han character before: the key is "^", a single character is not recorded.
    let empty = fresh_row(Profile::Chat, "", "ㄋ");
    assert!(empty.iter().any(|w| w == "你"), "{empty:?}");
    let mut e = learner_engine(Profile::Chat, None);
    teach(&mut e, "", "ㄋ", "你");
    assert_eq!(e.learner().records().len(), 0);
    // After 我想 it is: a single character behind index 0 comes first there, and not after 他想 (the last-character level is barred for one character).
    let base = fresh_row(Profile::Chat, "我想", "ㄋ");
    let single = base.iter().skip(1).find(|w| w.chars().count() == 1).expect("a single character behind index 0").clone();
    let other = fresh_row(Profile::Chat, "他想", "ㄋ");
    let mut e = learner_engine(Profile::Chat, None);
    teach(&mut e, "我想", "ㄋ", &single);
    assert_eq!(e.learner().records().len(), 1);
    e.set_left_context("我想");
    assert_eq!(row(&typ(&mut e, &[], "ㄋ"))[0], single);
    e.reset(ResetMode::Discard);
    e.set_left_context("他想");
    assert_eq!(row(&typ(&mut e, &[], "ㄋ")), other, "another key is untouched");
}

/// docs/spec/learning.md §5.3, the sentence-start key, on the prediction row: with no Han text before, the pick is stored under the synthetic key
/// `^>` + the next syllable (`^>$` when it ends the composition), and the row looks the same key up (`^>$`: a
/// predicted word ends at the cursor), so the record reorders the row in the same situation.
#[test]
fn t3b_a_sentence_start_pick_is_stored_under_the_next_syllable_and_reorders_the_row() {
    let base = fresh_row(Profile::Chat, "", "ㄋ");
    let word = base.iter().skip(1).find(|w| w.chars().count() > 1).expect("a two-character item below the first").clone();
    let mut e = learner_engine(Profile::Chat, None);
    teach(&mut e, "", "ㄋ", &word);
    let r = e.learner().records();
    assert_eq!(r.iter().map(|x| (x.context.as_str(), x.word.as_str())).collect::<Vec<_>>(), [("^>$", word.as_str())]);
    assert_eq!(row(&typ(&mut e, &[], "ㄋ"))[0], word, "the learned item first (lookup key ^>$)");
}

/// Point 3: a sentence-start prediction pick is stored under `^>$` whatever is typed after it, the key the row looks up.
#[test]
fn t3c_a_sentence_start_pick_followed_by_more_typing_is_still_stored_under_the_end_key() {
    let base = fresh_row(Profile::Chat, "", "ㄋ");
    let word = base.iter().skip(1).find(|w| w.chars().count() > 1).expect("a two-character item below the first").clone();
    let mut e = learner_engine(Profile::Chat, None);
    typ(&mut e, &[], "ㄋ");
    pick_word(&mut e, &word);
    typ(&mut e, &["ㄏㄠˇ"], "");
    e.key(kind(KeyKind::Enter)).unwrap();
    let r = e.learner().records();
    assert_eq!(r.iter().map(|x| (x.context.as_str(), x.word.as_str())).collect::<Vec<_>>(), [("^>$", word.as_str())]);
    e.reset(ResetMode::Discard);
    assert_eq!(row(&typ(&mut e, &[], "ㄋ"))[0], word, "the row in the same situation reflects the record");
}

/// Index of `word` in `predict(..., 27)` for the situation "after `left`, `pending` typed", chat profile.
fn reach(left: &str, pending: &str, word: &str) -> Option<usize> {
    let s = shared();
    let key = context_key(left);
    predict(s.capped.predict_index(&s.lm), &s.lm, Profile::Chat.lambda(), history(if key == "^" { "" } else { &key }, &s.lm), &units_of(pending), Mode::P, 27)
        .iter()
        .position(|x| x.0 == word)
}

#[test]
fn t4_another_context_is_untouched() {
    // A 2+ char word taught after 喝熱. After 麵包配 neither character matches (no exact, no last-character level), yet the word is
    // reachable there (index 9..27), so a lookup that ignored the key would move it.
    let all = raw_at_cursor("麵包配", &[], "ㄋ", 27);
    let (word, rd) = all.iter().skip(9).find(|(w, _)| w.chars().count() >= 2).expect("reachable 2+ char word").clone();
    let i = reach("麵包配", "ㄋ", &word).expect("reachable");
    assert!(i >= 9, "precondition: {word} is outside the first slice's nine at index {i}");
    let other = fresh_row(Profile::Chat, "麵包配", "ㄋ");
    let (mut e, dir) = seeded("t4", &[rec("喝熱", &rd, &word)]);
    e.set_left_context("麵包配");
    assert_eq!(row(&typ(&mut e, &[], "ㄋ")), other);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t4b_a_context_sharing_the_last_character_is_promoted() {
    // 喝熱 taught; after 一杯熱 only the last character matches (the last-character level of docs/spec/learning.md §2.1, §6.1).
    let all = raw_at_cursor("一杯熱", &[], "ㄋ", 27);
    let (word, rd) = all.iter().skip(9).find(|(w, _)| w.chars().count() >= 2).expect("reachable 2+ char word").clone();
    let i = reach("一杯熱", "ㄋ", &word).expect("reachable");
    assert!(i >= 9, "precondition: {word} is outside the first slice's nine at index {i}");
    let base = fresh_row(Profile::Chat, "一杯熱", "ㄋ");
    let (mut e, dir) = seeded("t4b", &[rec("喝熱", &rd, &word)]);
    e.set_left_context("一杯熱");
    let got = row(&typ(&mut e, &[], "ㄋ"));
    assert_eq!(got[0], word);
    assert_eq!(without(&got, &word), base[..8].to_vec());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t5_a_global_record_does_not_move_the_row() {
    // 能夠 is in the row after 你們, 大家 and 朋友 (這杯, 學校 and 請問你 on model-v6, whose rows lack it now), a third key with no last character in common.
    let third = fresh_row(Profile::Chat, "朋友", "ㄋ");
    assert!(third.iter().any(|w| w == "能夠"), "precondition: {third:?}");
    let mut e = learner_engine(Profile::Chat, None);
    teach(&mut e, "你們", "ㄋ", "能夠");
    teach(&mut e, "大家", "ㄋ", "能夠");
    assert!(e.learner().records().iter().any(|r| r.context == "" && r.word == "能夠"), "precondition: the two keys made a global record");
    e.set_left_context("朋友");
    assert_eq!(row(&typ(&mut e, &[], "ㄋ")), third);
}

#[test]
fn t6_the_order_survives_a_restart() {
    let dir = tmp_dir("t6");
    let mut e = learner_engine(Profile::Formal, Some(&dir));
    teach(&mut e, "我想喝一杯", "ㄋ", "牛奶");
    drop(e);
    let mut e2 = learner_engine(Profile::Formal, Some(&dir));
    assert_eq!(e2.learner().records().len(), 1);
    e2.set_left_context("我想喝一杯");
    assert_eq!(row(&typ(&mut e2, &[], "ㄋ"))[0], "牛奶");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t7_cmd_backspace_on_the_entered_row_forgets_the_item() {
    let dir = tmp_dir("t7");
    let base = fresh_row(Profile::Formal, "我想喝一杯", "ㄋ");
    let mut e = learner_engine(Profile::Formal, Some(&dir));
    teach(&mut e, "我想喝一杯", "ㄋ", "牛奶");
    assert_eq!(e.learner().records().len(), 1);
    e.set_learning(false); // forgetting works while learning is paused
    e.set_left_context("我想喝一杯");
    let o = typ(&mut e, &[], "ㄋ");
    assert_eq!(row(&o)[0], "牛奶");
    e.key(kind(KeyKind::Tab)).unwrap();
    let o = e.key(cmd_bs()).unwrap();
    assert!(o.handled);
    assert_eq!(e.learner().records().len(), 0);
    assert_eq!(row(&o), base, "the row is back in its original order");
    assert_eq!(o.selected, Some(base.iter().position(|w| w == "牛奶").unwrap()), "still entered, on the same word");
    drop(e);
    let e2 = learner_engine(Profile::Formal, Some(&dir));
    assert_eq!(e2.learner().records().len(), 0, "the file was rewritten");
    let _ = std::fs::remove_dir_all(&dir);

    // A pending learn of the same word and reading is dropped: pick 牛奶, type a comma and ㄋㄧㄡ (a sentence start,
    // where 牛奶 is in the row again), forget it there; the commit then records nothing.
    let mut e = learner_engine(Profile::Formal, None);
    e.set_left_context("我想喝一杯");
    typ(&mut e, &[], "ㄋ");
    pick_word(&mut e, "牛奶");
    send(&mut e, vec![comma()]);
    let o = send(&mut e, pend_keys("ㄋㄧㄡ"));
    assert!(row(&o).iter().any(|w| w == "牛奶"), "precondition: {:?}", row(&o));
    enter_on(&mut e, "牛奶");
    let o = e.key(cmd_bs()).unwrap();
    assert!(o.handled && o.selected.is_some());
    e.key(kind(KeyKind::Esc)).unwrap(); // leave the row
    e.key(kind(KeyKind::Esc)).unwrap(); // drop the pending ㄋㄧㄡ
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(o.commit, "牛奶，");
    assert_eq!(e.learner().records().len(), 0, "the pending learn of 牛奶 was dropped");
}

#[test]
fn t8_the_switch() {
    let mut e = engine();
    e.set_left_context(A.0);
    let o = e.set_prediction(false).unwrap();
    assert!(o.handled && o.commit.is_empty());
    // rules 14, 9, 10, 14 and 11 leave no row
    assert_no_row(&send(&mut e, pend_keys("ㄋ"))); // 14
    assert_no_row(&send(&mut e, pend_keys("ㄧ"))); // 9
    assert_no_row(&send(&mut e, vec![Key::ch(L.key_of_tone('ˇ').unwrap(), 0)])); // 10: ㄋㄧˇ
    let o = send(&mut e, pend_keys("ㄏ")); // 14
    assert_no_row(&o);
    let shown = o.preedit.clone();
    let o = send(&mut e, pend_keys("ㄠ")); // 9
    assert_no_row(&o);
    assert_no_row(&send(&mut e, vec![kind(KeyKind::Backspace)])); // 11
    // Tab with a pending unit and no row is eaten (rule 13), nothing entered
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    assert!(o.handled);
    assert_eq!((o.selected, o.preedit.as_str()), (None, shown.as_str()));
    // on again with a pending unit: the snapshot carries the row, equal to the independent computation
    let o = e.set_prediction(true).unwrap();
    assert!(o.handled && o.commit.is_empty());
    assert_passive(&o);
    assert_eq!(row(&o), words(&oracle(A.0, &[Syl("ㄋㄧˇ")], "ㄏ")));
    // entered, then off: the selection goes with the row, and Tab is rule 13 again
    assert_eq!(e.key(kind(KeyKind::Tab)).unwrap().selected, Some(0));
    let o = e.set_prediction(false).unwrap();
    assert_no_row(&o);
    let o = e.key(kind(KeyKind::Tab)).unwrap();
    assert!(o.handled && o.selected.is_none() && o.preedit == shown);
}

// ---------- reordering by what was learned (docs/spec/prediction.md §3.3), with records seeded through a file ----------

/// Context key of the word start `st` of `toks`: the left context plus the decoded text before it.
fn start_key(left: &str, toks: &[Tok], st: usize) -> String {
    let before: String = ref_path(left, toks).iter().flat_map(|(w, c, p)| if *p { vec![w.clone()] } else { w.chars().map(String::from).take(*c).collect() }).take(st).collect::<Vec<_>>().concat();
    context_key(&format!("{}{before}", context_key(left).replace('^', "")))
}
/// `predict` at the cursor start (all syllables of `toks` before the cursor are not part of it): the pending unit only.
fn raw_at_cursor(left: &str, toks: &[Tok], pending: &str, limit: usize) -> Vec<(String, Vec<String>)> {
    let s = shared();
    let key = start_key(left, toks, toks.len());
    let v = history(if key == "^" { "" } else { &key }, &s.lm);
    predict(s.capped.predict_index(&s.lm), &s.lm, Profile::Chat.lambda(), v, &units_of(pending), Mode::P, limit)
        .into_iter()
        .map(|(w, _, _, r)| (w, r))
        .collect()
}
/// The first-slice row for the state (an empty learner).
fn slice_one(st: (&str, &[Tok], &str)) -> Vec<String> {
    words(&oracle(st.0, st.1, st.2))
}
/// A chat engine reading `records` from a fresh directory; returns the engine and the directory to remove.
fn seeded(tag: &str, records: &[Record]) -> (Engine, PathBuf) {
    let dir = tmp_dir(tag);
    seed(&dir, records);
    (learner_engine(Profile::Chat, Some(&dir)), dir)
}
fn row_of(e: Engine, st: (&str, &[Tok], &str)) -> Vec<String> {
    row(&build_in(e, st.0, st.1, st.2).1)
}
fn without(r: &[String], w: &str) -> Vec<String> {
    r.iter().filter(|x| *x != w).cloned().collect()
}

#[test]
fn t9_slice_one_states_hold_with_unrelated_records() {
    // Records that match nothing in these rows leave every state as the first slice had it.
    let unrelated = rec("我想", &["ㄇㄧㄥˊ".to_string(), "ㄊㄧㄢ".to_string()], "明天");
    for (name, st) in [("a", A), ("b", B), ("c", C), ("d", D), ("e", E), ("f", F)] {
        let (e, dir) = seeded(&format!("t9{name}"), &[unrelated.clone()]);
        assert_eq!(row_of(e, st), slice_one(st), "state {name}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn t10_a_learned_item_beats_the_long_start_cap_and_the_cursor_start() {
    let want = oracle(F.0, F.1, F.2);
    let base = words(&want);
    assert!(want.long.len() > 5 && want.cursor.len() > 5, "precondition: long {} cursor {}", want.long.len(), want.cursor.len());
    let long_words: Vec<&String> = want.long.iter().map(|x| &x.0).collect();
    // a cursor-start item that is not also a long-start item
    let c = want.cursor.iter().skip(4).find(|x| !long_words.contains(&&x.0)).expect("a cursor item outside L").clone();
    let (e, dir) = seeded("t10c", &[rec(&start_key(F.0, F.1, c.2), &c.1, &c.0)]);
    let got = row_of(e, F);
    assert_eq!(got[0], c.0, "{got:?}");
    assert_eq!(without(&got, &c.0), without(&base, &c.0)[..got.len() - 1].to_vec(), "the rest keeps the first-slice order");
    assert_eq!(got.iter().collect::<std::collections::HashSet<_>>().len(), got.len(), "no duplicates");
    let _ = std::fs::remove_dir_all(&dir);
    // a long-start item at position 4 of L, beyond the cap of 3
    let x = want.long[4].clone();
    let (e, dir) = seeded("t10l", &[rec(&start_key(F.0, F.1, x.2), &x.1, &x.0)]);
    let got = row_of(e, F);
    assert_eq!(got[0], x.0, "{got:?}");
    assert_eq!(got.iter().collect::<std::collections::HashSet<_>>().len(), got.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t11_a_word_ranked_10_to_27_comes_first_once_taught() {
    let all = raw_at_cursor(A.0, A.1, "ㄋ", 27);
    let base = slice_one(A);
    let (word, reading) = all[11].clone();
    assert!(all.len() > 11 && !base.contains(&word), "precondition: rank 12 of {} is outside the slice-one row", all.len());
    let (e, dir) = seeded("t11", &[rec(&start_key(A.0, A.1, 0), &reading, &word)]);
    let got = row_of(e, A);
    let mut want = vec![word.clone()];
    want.extend(base.iter().take(8).cloned());
    assert_eq!(got, want);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t12_records_that_match_nothing_leave_a_short_row_short() {
    // 我想 + ㄋㄧˇ typed: 你 is the decoded word and is filtered out, so the first slice shows fewer than 9.
    let st: (&str, &[Tok], &str) = ("我想", &[Syl("ㄋㄧˇ")], "");
    let base = slice_one(st);
    let s = shared();
    let key = context_key("我想");
    let at_start = predict(s.capped.predict_index(&s.lm), &s.lm, Profile::Chat.lambda(), history(&key, &s.lm), &units_of(&units_keys("ㄋㄧˇ")), Mode::P, 27);
    assert!(base.len() < 9 && at_start.len() > 9, "precondition: row {} and predict(27) {}", base.len(), at_start.len());
    // The record's reading is compatible with the typed ㄋㄧˇ (so the start asks 27), its word is none of the items.
    let (e, dir) = seeded("t12", &[rec("我想", &["ㄋㄧˇ".to_string(), "ㄇㄣˊ".to_string()], "你門")]);
    assert_eq!(row_of(e, st), base);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t13_a_learned_item_deep_in_the_merge_still_comes_first() {
    let want = oracle(F.0, F.1, F.2);
    let all = raw_at_cursor(F.0, F.1, F.2, 27);
    let long_words: Vec<&String> = want.long.iter().map(|x| &x.0).collect();
    let k = (9..all.len()).find(|&k| !long_words.contains(&&all[k].0)).expect("a cursor item of raw index >= 9");
    let (word, reading) = all[k].clone();
    // The position after step 5: L[0..3], then the cursor start's kept items (index < 9, or the taught word).
    let mut step5: Vec<String> = want.long.iter().take(3).map(|x| x.0.clone()).collect();
    for (i, (w, _)) in all.iter().enumerate() {
        if (i < 9 || *w == word) && !step5.contains(w) {
            step5.push(w.clone());
        }
    }
    let pos = step5.iter().position(|w| *w == word).unwrap();
    assert!(pos >= 9, "precondition: the word is at position {pos} of the merge");
    let (e, dir) = seeded("t13", &[rec(&start_key(F.0, F.1, F.1.len()), &reading, &word)]);
    let got = row_of(e, F);
    assert_eq!(got[0], word, "{got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t14_a_learned_item_among_the_first_three_keeps_the_others_in_place() {
    let want = oracle(F.0, F.1, F.2);
    let base = words(&want);
    assert!(want.long.len() >= 4 && !want.cursor.is_empty() && base.len() == 9, "precondition");
    let x = want.long[1].clone();
    assert!(base.contains(&x.0));
    let (e, dir) = seeded("t14", &[rec(&start_key(F.0, F.1, x.2), &x.1, &x.0)]);
    let got = row_of(e, F);
    assert_eq!(got[0], x.0);
    assert_eq!(without(&got, &x.0), without(&base, &x.0), "without the learned item the row is the first slice's");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t15_a_word_found_from_two_starts_is_listed_once() {
    // ㄨㄛˇ ㄏㄚ typed, ㄏ pending: 哈哈哈 comes from the long start (ㄏㄚ + ㄏ) and from the cursor start (ㄏ) alike.
    // Taught under the cursor start's key it is first, and the long start's copy (weight 0, in L[0..3]) must not be listed again.
    let st: (&str, &[Tok], &str) = ("", &[Syl("ㄨㄛˇ"), Syl("ㄏㄚ")], "ㄏ");
    let want = oracle(st.0, st.1, st.2);
    assert!(want.long.iter().take(3).any(|x| x.0 == "哈哈哈") && want.cursor.iter().any(|x| x.0 == "哈哈哈"), "precondition");
    let (_, reading) = raw_at_cursor(st.0, st.1, st.2, 27).into_iter().find(|x| x.0 == "哈哈哈").unwrap();
    let (e, dir) = seeded("t15", &[rec(&start_key(st.0, st.1, st.1.len()), &reading, "哈哈哈")]);
    let got = row_of(e, st);
    assert_eq!(got[0], "哈哈哈");
    assert_eq!(got.iter().filter(|w| *w == "哈哈哈").count(), 1, "{got:?}");
    assert_eq!(got.iter().collect::<std::collections::HashSet<_>>().len(), got.len(), "{got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t16_a_prediction_pick_is_recorded_under_the_key_of_the_pick() {
    // ㄧˇ ㄅㄟˋ decode to 已被; picking 多 for the pending ㄉ keeps 已被 (docs/spec/keys-and-composition.md §6.3).
    // The record carries the key the row was built with (已被), which is now also the text at the commit.
    let mut e = learner_engine(Profile::Chat, None);
    typ(&mut e, &["ㄧˇ", "ㄅㄟˋ"], "ㄉ");
    let o = pick_word(&mut e, "多");
    assert_eq!(o.preedit, "已被多", "the words left of the pick stay as shown");
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "已被多");
    let r = e.learner().records();
    assert_eq!((r.len(), r[0].context.as_str(), r[0].word.as_str()), (1, "已被", "多"));
    let o = typ(&mut e, &["ㄧˇ", "ㄅㄟˋ"], "ㄉ");
    assert_eq!(row(&o)[0], "多", "the taught item is first in the same situation: {:?}", row(&o));
}

#[test]
fn t16b_the_users_own_edit_before_the_pick_moves_the_record_to_the_commit_key() {
    // As in T16 the row is built under 椅背. The user then changes the character before 多 in the candidate window
    // (倍 for ㄅㄟˋ): the text before 多 is the user's own choice now, so the record goes under the key at the commit.
    let mut e = learner_engine(Profile::Chat, None);
    typ(&mut e, &["ㄧˇ", "ㄅㄟˋ"], "ㄉ");
    pick_word(&mut e, "多");
    e.key(kind(KeyKind::Left)).unwrap();
    let mut o = e.key(kind(KeyKind::Space)).unwrap();
    for _ in 0..60 {
        if o.candidates[o.selected.unwrap()] == "倍" {
            break;
        }
        o = e.key(kind(KeyKind::Right)).unwrap();
    }
    assert_eq!(o.candidates[o.selected.unwrap()], "倍", "precondition: 倍 is in the window");
    e.key(kind(KeyKind::Enter)).unwrap();
    e.key(kind(KeyKind::End)).unwrap();
    let commit = e.key(kind(KeyKind::Enter)).unwrap().commit;
    assert!(commit.ends_with("倍多"), "{commit}");
    let before: String = commit.chars().rev().skip(1).take(2).collect::<Vec<_>>().into_iter().rev().collect();
    assert_ne!(before, "椅背", "precondition: the user's edit changed the text before 多");
    let r = e.learner().records();
    let pred = r.iter().find(|x| x.word == "多").expect("the prediction pick is learned");
    assert_eq!(pred.context, before, "records: {:?}", r.iter().map(|x| (&x.context, &x.word)).collect::<Vec<_>>());
}

/// The two characters before the last character of `commit` (the context a record for that last word must carry).
fn key_before_last(commit: &str) -> String {
    let c: Vec<char> = commit.chars().collect();
    c[c.len().saturating_sub(3)..c.len() - 1].iter().collect()
}

#[test]
fn t16c_inserting_or_removing_a_syllable_before_the_pick_moves_the_record_to_the_commit_key() {
    for insert in [true, false] {
        let mut e = learner_engine(Profile::Chat, None);
        typ(&mut e, &["ㄧˇ", "ㄅㄟˋ"], "ㄉ");
        pick_word(&mut e, "多");
        e.key(kind(KeyKind::Left)).unwrap();
        if insert {
            typ(&mut e, &["ㄉㄚˋ"], ""); // a syllable typed just before 多
        } else {
            e.key(kind(KeyKind::Backspace)).unwrap(); // the syllable just before 多 removed
        }
        e.key(kind(KeyKind::End)).unwrap();
        let commit = e.key(kind(KeyKind::Enter)).unwrap().commit;
        assert!(commit.ends_with('多'), "{commit}");
        let before = key_before_last(&commit);
        assert_ne!(before, "椅背", "precondition: the edit changed the text before 多 ({commit})");
        let r = e.learner().records();
        if !insert {
            // The commit is two characters, so 多 is under a one-Han key: after the two-character-context and sentence-start key rules a one-character context
            // no longer learns a single character (docs/spec/learning.md §5.3).
            assert!(r.iter().all(|x| x.word != "多"), "the one-character key learns nothing: {:?}", r.iter().map(|x| (&x.context, &x.word)).collect::<Vec<_>>());
            continue;
        }
        let pred = r.iter().find(|x| x.word == "多").expect("the prediction pick is learned");
        assert_eq!(pred.context, before, "insert={insert}: records {:?}", r.iter().map(|x| (&x.context, &x.word)).collect::<Vec<_>>());
    }
}

#[test]
fn t17_choosing_the_same_word_again_in_the_window_keeps_the_prediction_learn() {
    let mut e = learner_engine(Profile::Formal, None);
    e.set_left_context("我想喝一杯");
    typ(&mut e, &[], "ㄋ");
    let o = pick_word(&mut e, "牛奶");
    assert_eq!(o.preedit, "牛奶");
    let mut o = e.key(kind(KeyKind::Space)).unwrap();
    for _ in 0..30 {
        if o.candidates[o.selected.unwrap()] == "牛奶" {
            break;
        }
        o = e.key(kind(KeyKind::Right)).unwrap();
    }
    assert_eq!(o.candidates[o.selected.unwrap()], "牛奶", "牛奶 is in the window");
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().preedit, "牛奶");
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "牛奶");
    let r = e.learner().records();
    assert_eq!((r.len(), r[0].context.as_str(), r[0].word.as_str()), (1, "一杯", "牛奶"));
}

#[test]
fn t18_cmd_backspace_on_the_row_re_decodes_the_composition() {
    // 她們 taught after 他們: the free syllables ㄊㄚ ㄇㄣ˙ decode to 她們 only because of the record. The row (cursor
    // start ㄊㄚ) lists 她們 first; forgetting it must show 他們 at once.
    let reading = vec!["ㄊㄚ".to_string(), "ㄇㄣ˙".to_string()];
    let (mut e, dir) = seeded("t18", &[rec("他們", &reading, "她們")]);
    // The left text 他們 is itself a pair of the context recurrence set (docs/spec/decoder.md §4.6); this test is about the record, so the term is off.
    e.set_recur(false);
    e.set_left_context("他們");
    let o = typ(&mut e, &["ㄊㄚ", "ㄇㄣ˙", "ㄊㄚ"], "");
    assert!(o.preedit.starts_with("她們"), "precondition: the record decides the display: {}", o.preedit);
    assert_eq!(row(&o)[0], "她們", "{:?}", row(&o));
    e.key(kind(KeyKind::Tab)).unwrap();
    let o = e.key(cmd_bs()).unwrap();
    assert_eq!(e.learner().records().len(), 0);
    assert!(o.preedit.starts_with("他們"), "the display is decoded again: {}", o.preedit);
    assert!(o.selected.is_some(), "still entered");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t19_a_word_in_two_long_starts_keeps_the_largest_weight() {
    // Two fixed 爸 (picked in the window) make two long starts: 0 (ㄅㄚˋ ㄅㄚˋ ㄅ) and 1 (ㄅㄚˋ ㄅ). 爸爸爸 is the far
    // start's only item (weight 0) and the near start has it taught twice; 爸比 is taught once at the near start. The
    // deduped 爸爸爸 keeps its first position and the weight 2, so it beats 爸比.
    let r3: Vec<String> = vec!["ㄅㄚˋ".to_string(); 3];
    let r2 = vec!["ㄅㄚˋ".to_string(), "ㄅㄧˇ".to_string()];
    let mut learned = rec("想爸", &r3, "爸爸爸");
    learned.weight = 2.0;
    let state = |mut e: Engine| {
        e.set_left_context("我想");
        e.set_prediction(false).unwrap(); // docs/spec/prediction.md §5: picking in the lexicon window; the row is on again for the state below
        for _ in 0..2 {
            typ(&mut e, &["ㄅㄚˋ"], "");
            let mut o = e.key(kind(KeyKind::Space)).unwrap();
            while o.candidates[o.selected.unwrap()].chars().count() != 1 {
                o = e.key(kind(KeyKind::Right)).unwrap();
            }
            e.key(kind(KeyKind::Enter)).unwrap();
        }
        e.set_prediction(true).unwrap();
        let o = send(&mut e, pend_keys("ㄅ"));
        assert_eq!(o.preedit, "爸爸ㄅ", "precondition: two fixed words");
        row(&o)
    };
    let base = state(learner_engine(Profile::Chat, None));
    assert_eq!(base[0], "爸爸爸");
    let s = shared();
    let near = predict(s.capped.predict_index(&s.lm), &s.lm, Profile::Chat.lambda(), history("想爸", &s.lm), &units_of(&format!("{}ㄅ", units_keys("ㄅㄚˋ"))), Mode::P, 27);
    assert!(near.iter().any(|x| x.0 == "爸比") && near.iter().any(|x| x.0 == "爸爸爸"), "precondition: both are items of the near start");
    let (e, dir) = seeded("t19", &[learned, rec("想爸", &r2, "爸比")]);
    let got = state(e);
    assert_eq!(&got[..2], &["爸爸爸", "爸比"], "{got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t20_the_scan_gate_changes_nothing_but_time() {
    // Same rows with the gate and without it (every start asks 27 once there is any record), over states whose records
    // match the start, match only another start, or match nothing.
    let milk = |ctx: &str| rec(ctx, &milk_reading(), "牛奶");
    let tian = rec("我想", &["ㄇㄧㄥˊ".to_string(), "ㄊㄧㄢ".to_string()], "明天");
    let cases: Vec<(&str, (&str, &[Tok], &str), Vec<Record>)> = vec![
        ("a milk", A, vec![milk("一杯")]),
        ("a unrelated", A, vec![tian.clone()]),
        ("b", B, vec![milk("想喝"), tian.clone()]),
        ("d", D, vec![tian.clone()]),
        ("f", F, vec![tian.clone(), milk("來再")]),
    ];
    for (name, st, recs) in cases {
        let dir = tmp_dir(&format!("t20{}", name.replace(' ', "")));
        seed(&dir, &recs);
        let (on, mut off) = (learner_engine(Profile::Chat, Some(&dir)), learner_engine(Profile::Chat, Some(&dir)));
        off.set_scan_gate(false);
        assert_eq!(row_of(on, st), row_of(off, st), "state {name}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------- docs/spec/prediction.md §3.1: starts up to five syllables back ----------

/// A long word decoded as three words: its start is the third word back.
const G: (&str, &[Tok], &str) = ("", &[Syl("ㄅㄨˋ"), Syl("ㄩㄝ"), Syl("ㄦˊ")], "ㄊ");
/// Five syllables before the cursor, the fourth word back.
const H: (&str, &[Tok], &str) = ("", &[Syl("ㄅㄚ"), Syl("ㄅㄧㄣ"), Syl("ㄙ"), Syl("ㄐㄧ"), Syl("ㄈㄢˇ")], "ㄕ");
/// 「我們他們現在」: 在 sits inside the last decoded word 現在.
const I: (&str, &[Tok], &str) = ("", &[Syl("ㄨㄛˇ"), Syl("ㄇㄣ˙"), Syl("ㄊㄚ"), Syl("ㄇㄣ˙"), Syl("ㄒㄧㄢˋ"), Syl("ㄗㄞˋ")], "");
/// 「快樂」 then ㄧ: a position inside 快樂 (樂) has items, and merging far to near drops a cursor-start item.
const J: (&str, &[Tok], &str) = ("", &[Syl("ㄎㄨㄞˋ"), Syl("ㄌㄜˋ")], "ㄧ");

fn has(o: &Oracle, w: &str) -> bool {
    words(o).iter().any(|x| x == w)
}

#[test]
fn a_word_start_three_words_back_is_a_long_start() {
    let path: Vec<String> = ref_path(G.0, G.1).into_iter().map(|x| x.0).collect();
    assert_eq!(path, ["不", "約", "而"], "precondition: three decoded words");
    let g = check_state("g", G);
    assert!(has(&g, "不約而同"), "{:?}", words(&g));
    assert!(!has(&oracle_with(G.0, G.1, G.2, 0, 0), "不約而同"), "docs/spec/prediction.md §3.1 alone already finds it: the state proves nothing");
}

#[test]
fn a_word_start_exactly_five_syllables_back_is_a_long_start() {
    let path = ref_path(H.0, H.1);
    assert!(path.len() >= 4, "precondition: the start at 0 is the fourth word back or further: {path:?}");
    let h = check_state("h", H);
    assert!(has(&h, "巴賓斯基反射"), "{:?}", words(&h));
    let h4 = oracle_with(H.0, H.1, H.2, 4, 3);
    assert!(!has(&h4, "巴賓斯基反射") && words(&h4) != words(&h), "four back: {:?}", words(&h4));
}

#[test]
fn a_position_inside_a_word_adds_its_items_after_the_others() {
    let path = ref_path(I.0, I.1);
    let (w, c, _) = path.last().unwrap();
    assert!(6 - c == 4 && *c >= 2, "precondition: the last word {w} starts at 4 and covers 5: {path:?}");
    let i = check_state("i", I);
    assert!(i.mid_starts.contains(&5) && has(&i, "在網路上"), "{:?} {:?}", i.mid_starts, words(&i));
    assert!(!has(&oracle_with(I.0, I.1, I.2, PREDICT_BACK, 0), "在網路上"), "without the positions inside words");
}

#[test]
fn positions_inside_words_come_last_so_the_cursor_start_keeps_its_items() {
    let j = check_state("j", J);
    let merged = oracle_with(J.0, J.1, J.2, PREDICT_BACK, 1);
    assert!(words(&merged) != words(&j), "j={:?} merged={:?}", words(&j), words(&merged));
    let dropped: Vec<String> = words(&j).into_iter().filter(|w| !has(&merged, w)).collect();
    assert!(!dropped.is_empty(), "j={:?} merged={:?}", words(&j), words(&merged));
}

#[test]
fn a_learned_item_of_a_position_inside_a_word_comes_first() {
    let reading = vec!["ㄗㄞˋ".to_string(), "ㄨㄤˇ".to_string(), "ㄌㄨˋ".to_string(), "ㄕㄤˋ".to_string()];
    // (b) untaught, 在網路上 is in the row but not first.
    let plain = row_of(engine(), I);
    let at = plain.iter().position(|w| w == "在網路上").expect("在網路上 is in the untaught row");
    assert!(at > 0, "{plain:?}");
    let (e, dir) = seeded("s11-mid", &[rec("們現", &reading, "在網路上")]);
    let (mut e, o) = build_in(e, I.0, I.1, I.2);
    // (a) in this decode the position of 在 (5) is not a word start, so not a long start; no pending unit, so no cursor
    // start either.
    assert!(!e.path_starts().contains(&5), "{:?}", e.path_starts());
    assert_eq!(row(&o).first().map(String::as_str), Some("在網路上"), "{:?}", row(&o));
    // The item is that position's: picking it ends the composition at 5 + 4.
    let picked = pick_word(&mut e, "在網路上");
    assert_eq!(picked.cursor_utf16, 9, "{}", picked.preedit);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positions_inside_a_word_the_user_fixed_are_not_starts() {
    // 我們中午, then ㄎ and Backspace: a recompute with no pending unit. Free, 中午 is a decoded word and the position
    // of 午 (3) inside it is a start (docs/spec/prediction.md §3.1). Fixed through the candidate window, 中午 is the user's choice: no item
    // starts inside it (an item from the fixed word's own start replaces it whole, as before docs/spec/prediction.md §3.1).
    let syls = ["ㄨㄛˇ", "ㄇㄣ˙", "ㄓㄨㄥ", "ㄨˇ"];
    let state = |fix: bool| {
        let mut e = engine();
        typ(&mut e, &syls, "");
        if fix {
            let mut o = e.key(kind(KeyKind::Space)).unwrap();
            while o.candidates[o.selected.unwrap()] != "中午" {
                o = e.key(kind(KeyKind::Right)).unwrap();
            }
            e.key(kind(KeyKind::Enter)).unwrap();
        }
        typ(&mut e, &[], "ㄎ");
        let o = e.key(kind(KeyKind::Backspace)).unwrap();
        assert_eq!(o.preedit, "我們中午");
        (e, row(&o))
    };
    // Each item's start: picking it leaves the cursor at start + length.
    let starts = |fix: bool| -> Vec<(String, usize)> {
        let (_, items) = state(fix);
        assert!(!items.is_empty(), "fixed {fix}: no row");
        (0..items.len())
            .map(|i| {
                let (mut e, _) = state(fix);
                let p = e.pick(i).unwrap().unwrap();
                (items[i].clone(), p.cursor_utf16 as usize - items[i].chars().count())
            })
            .collect()
    };
    let free = starts(false);
    assert!(free.iter().any(|x| x.1 == 3), "precondition: free, an item starts at 3: {free:?}");
    let fixed = starts(true);
    assert!(fixed.iter().all(|x| x.1 != 3), "an item starts inside the fixed 中午: {fixed:?}");
}

#[test]
fn reading_matches_compares_the_first_syllable_as_before() {
    // docs/spec/prediction.md §3.1: the char comparison against the old `starts_with` on a collected String, with expected values.
    let old = |units: &[core::predict::Unit], reading: &[String]| {
        let head: String = units[0].chars.iter().collect();
        reading.len() >= units.len() && reading[0].trim_start_matches('˙').starts_with(&head)
    };
    let r = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    // (keys, reading, expected): the same syllable, a prefix, a shorter first syllable, the neutral tone in front,
    // the last character differing, a different initial, too few syllables.
    let cases = [
        ("ㄋㄧㄡˊ", "ㄋㄧㄡˊ ㄋㄞˇ", true),
        ("ㄋ", "ㄋㄧㄡˊ ㄋㄞˇ", true),
        ("ㄋㄧㄡ", "ㄋㄧ", false),
        ("ㄉㄜ", "˙ㄉㄜ", true),
        ("ㄋㄧㄡ", "ㄋㄧㄠˇ", false),
        ("ㄇ", "ㄋㄧ", false),
        ("ㄋㄧㄡˊㄋ", "ㄋㄧㄡˊ", false),
    ];
    for (keys, reading, want) in cases {
        let u = units_of(keys);
        assert_eq!(reading_matches_in(&u, &r(reading), Mode::P), want, "{keys} {reading}");
        assert_eq!(old(&u, &r(reading)), want, "the old first-syllable test: {keys} {reading}");
    }
}

// ---------- research: how far back a word start is guessed (docs/spec/prediction.md §3.1) ----------

/// (name, back, mid) for `oracle_with`; "now" is the plain start rule, "w5m3" is docs/spec/prediction.md §3.1 (the shipping rule).
const RULES: [(&str, usize, u8); 7] =
    [("now", 0, 0), ("w5", 5, 0), ("w4m3", 4, 3), ("w5m3", 5, 3), ("w6m3", 6, 3), ("w5m2", 5, 2), ("w5m1", 5, 1)];
const SHIPPING: usize = 3;

/// hit@9 of every word of two or more characters (the answer segmented by `segment_words`), at the first key and at
/// the end of each of its syllables but the last. Chat profile, the row's own left context, the whole sentence in one
/// composition. `SHOW_CHANGES=1` prints every state where the shipping rule and "now" differ.
/// `cargo test --release -p core --test engine_predict -- --ignored --nocapture --exact measure_start_range`
#[test]
#[ignore]
fn measure_start_range() {
    assert!(RULES[SHIPPING].1 == PREDICT_BACK && RULES[SHIPPING].2 == 3);
    assert!(std::env::var("ACG_PACK").is_err(), "ACG_PACK puts the word pack into every test of this binary: unset it");
    for set in ["user-typing", "user-reported"] {
        let text = std::fs::read_to_string(root().join(format!("eval/dev/{set}.txt"))).unwrap();
        let mut table = Table::default();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('|').collect();
            let (left, sent) = (f[0], f[1]);
            let syls = leak_syls(f[2].split(' '));
            let seg = shared().lex.segment_words(sent).filter(|_| sent.chars().count() == syls.len()).expect("every row segments");
            let mut a = 0;
            for (w, _) in seg {
                let m = w.chars().count();
                if m >= 2 {
                    table.word(&format!("{set} {left}|{sent}"), left, &w, &syls[..a + m], a, 0);
                }
                a += m;
            }
        }
        table.print(set);
    }
}

/// The word pack's names of three or more characters (every 20th), typed alone and after `我最喜歡`, from the second
/// syllable on. `ACG_PACK` is a pack file named `acg-add.tsv` (its directory is the packs dir `load_lexicon_packs`
/// reads), e.g. the shipped one:
/// `ACG_PACK=$PWD/data/packs/acg-add.tsv cargo test --release -p core --test engine_predict -- --ignored --nocapture --exact measure_start_range_acg`
#[test]
#[ignore]
fn measure_start_range_acg() {
    let pack = std::env::var("ACG_PACK").expect("set ACG_PACK to the word pack's acg-add.tsv");
    let text = std::fs::read_to_string(pack).unwrap();
    let names: Vec<(String, Vec<&'static str>)> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let syls = leak_syls(f[0].split('-'));
            (f[1].chars().count() >= 3 && f[1].chars().count() == syls.len()).then(|| (f[1].to_string(), syls))
        })
        .step_by(20)
        .collect();
    let lead = leak_syls(["ㄨㄛˇ", "ㄗㄨㄟˋ", "ㄒㄧˇ", "ㄏㄨㄢ"].into_iter());
    for (label, pre) in [("alone", Vec::new()), ("after 我最喜歡", lead)] {
        let mut table = Table::default();
        for (w, syls) in &names {
            let all: Vec<&'static str> = pre.iter().chain(syls.iter()).copied().collect();
            table.word(&format!("{label} {w}"), "", w, &all, pre.len(), 1);
        }
        table.print(&format!("acg names ({}) {label}", names.len()));
    }
}

fn leak_syls<'a>(it: impl Iterator<Item = &'a str>) -> Vec<&'static str> {
    it.map(|x| &*Box::leak(x.to_string().into_boxed_str())).collect()
}

#[derive(Default)]
struct Table {
    /// stage -> per state, hit under each rule
    hits: std::collections::BTreeMap<String, Vec<Vec<bool>>>,
    queries: [usize; RULES.len()],
    changed: [usize; RULES.len()],
    /// States whose row is empty under "now" and not under the rule (Tab then enters the row instead of rule 13/21).
    filled: [usize; RULES.len()],
    states: usize,
}

impl Table {
    /// The word `w` over `syls[a..]` (all of `syls` is typed in one composition after `left`): its states from syllable
    /// `from` on.
    fn word(&mut self, label: &str, left: &str, w: &str, syls: &[&'static str], a: usize, from: usize) {
        let m = syls.len() - a;
        for k in from..m {
            for done in [false, true] {
                if done && k == m - 1 {
                    continue;
                }
                let (upto, pending) = if done {
                    (a + k + 1, String::new())
                } else {
                    (a + k, syls[a + k].chars().find(|c| !is_tone(*c)).unwrap().to_string())
                };
                let toks: Vec<Tok> = syls[..upto].iter().map(|y| Syl(y)).collect();
                let rows: Vec<Oracle> = RULES.iter().map(|&(_, b, md)| oracle_with(left, &toks, &pending, b, md)).collect();
                let hv: Vec<bool> = rows.iter().map(|o| words(o).iter().any(|x| x == w)).collect();
                for (i, o) in rows.iter().enumerate() {
                    self.queries[i] += o.queried.len();
                    self.changed[i] += (words(o) != words(&rows[0])) as usize;
                    self.filled[i] += (words(&rows[0]).is_empty() && !words(o).is_empty()) as usize;
                }
                if std::env::var("SHOW_CHANGES").is_ok() && hv[0] != hv[SHIPPING] {
                    let tag = if hv[SHIPPING] { "GAIN" } else { "LOSS" };
                    println!("{tag} {label} {w} upto {upto} pending {pending}\n  now  {:?}\n  ship {:?}", words(&rows[0]), words(&rows[SHIPPING]));
                }
                let stage = format!("s{}{}", (k + 1).min(5), if done { " done" } else { " key1" });
                self.hits.entry(stage).or_default().push(hv);
                self.states += 1;
            }
        }
    }

    fn print(&self, name: &str) {
        let per = |v: &[usize]| RULES.iter().zip(v).map(|(r, x)| format!("{} {:.2}", r.0, *x as f64 / self.states as f64)).collect::<Vec<_>>();
        println!("\n## {name}: states {}", self.states);
        println!("predict calls per state: {:?}", per(&self.queries));
        println!("rows that differ from now: {:?}", RULES.iter().zip(&self.changed).map(|(r, c)| format!("{} {c}", r.0)).collect::<Vec<_>>());
        println!("rows empty under now, not empty under the rule: {:?}", RULES.iter().zip(&self.filled).map(|(r, c)| format!("{} {c}", r.0)).collect::<Vec<_>>());
        println!("stage\tn\t{}", RULES.iter().map(|r| format!("{} (+/-)", r.0)).collect::<Vec<_>>().join("\t"));
        let mut all = Vec::new();
        for (stage, v) in &self.hits {
            println!("{stage}\t{}", cells(v));
            all.extend(v.iter().cloned());
        }
        println!("all\t{}", cells(&all));
    }
}

/// n, then hit% (gained/lost against "now") for each rule.
fn cells(v: &[Vec<bool>]) -> String {
    let c: Vec<String> = (0..RULES.len())
        .map(|i| {
            let hit = v.iter().filter(|h| h[i]).count();
            let (gain, loss) = (v.iter().filter(|h| h[i] && !h[0]).count(), v.iter().filter(|h| !h[i] && h[0]).count());
            format!("{:.1} (+{gain}/-{loss})", 100.0 * hit as f64 / v.len() as f64)
        })
        .collect();
    format!("{}\t{}", v.len(), c.join("\t"))
}

// ---------- the abbreviation composer (docs/spec/prediction.md §6) ----------

/// A chat engine with the abbreviation setting on and `left` before the insertion point.
fn abbr_engine(left: &str) -> Engine {
    let mut e = engine();
    e.set_abbreviation(true).unwrap();
    e.set_left_context(left);
    e
}
/// `predict` in `PA` mode for these unfinished units, as the row of an empty composition (no long starts), first nine.
fn abbr_oracle(left: &str, units: &[&str]) -> Vec<(String, Vec<String>)> {
    let s = shared();
    let key = context_key(left);
    let v = history(if key == "^" { "" } else { &key }, &s.lm);
    let u: Vec<Unit> = units.iter().map(|c| Unit { chars: c.chars().collect(), done: false, tone: None }).collect();
    predict(s.capped.predict_index(&s.lm), &s.lm, Profile::Chat.lambda(), v, &u, Mode::PA, 9).into_iter().map(|x| (x.0, x.3)).collect()
}
fn milk_tea_reading() -> Vec<String> {
    vec!["ㄋㄞˇ".to_string(), "ㄔㄚˊ".to_string()]
}

#[test]
fn abbreviation_two_units_show_and_select_milk_tea() {
    let mut e = abbr_engine(A.0);
    e.set_learning(true);
    let o = typ(&mut e, &[], "ㄋㄔ");
    assert_eq!(o.preedit, "ㄋㄔ", "two units show in order");
    assert_passive(&o);
    let want = abbr_oracle(A.0, &["ㄋ", "ㄔ"]);
    assert_eq!(row(&o), want.iter().map(|x| x.0.clone()).collect::<Vec<_>>(), "the row is predict in PA mode");
    assert!(row(&o).contains(&"奶茶".to_string()), "{:?}", row(&o));
    let o = pick_word(&mut e, "奶茶");
    assert_eq!((o.preedit.as_str(), o.cursor_utf16), ("奶茶", 2));
    assert_passive(&o);
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "奶茶");
    let r = e.learner().records();
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].reading.clone(), r[0].word.as_str()), (milk_tea_reading(), "奶茶"), "the syllables are the word's reading");
    assert_eq!(want.iter().find(|x| x.0 == "奶茶").unwrap().1, milk_tea_reading());
}

#[test]
fn abbreviation_needs_the_setting_the_row_and_the_end_of_the_composition() {
    // setting off: the second key replaces the first
    let mut e = engine();
    e.set_left_context(A.0);
    assert_eq!(typ(&mut e, &[], "ㄋㄔ").preedit, "ㄔ");
    // setting on, row off
    let mut e = abbr_engine(A.0);
    e.set_prediction(false).unwrap();
    assert_eq!(typ(&mut e, &[], "ㄋㄔ").preedit, "ㄔ");
    // setting on, cursor not at the end
    let mut e = abbr_engine("");
    typ(&mut e, &["ㄋㄧˇ", "ㄏㄠˇ"], "");
    e.key(kind(KeyKind::Left)).unwrap();
    let o = send(&mut e, pend_keys("ㄋㄔ"));
    assert!(o.preedit.contains('ㄔ') && !o.preedit.contains('ㄋ'), "{}", o.preedit);
}

#[test]
fn abbreviation_needs_a_model_and_stops_at_the_unit_cap() {
    // No model, so no row to resolve units with: the second key replaces the first although the setting and the row are on.
    let mut e = Engine::with_lexicon(shared().lex.clone(), L);
    e.set_abbreviation(true).unwrap();
    assert_eq!(typ(&mut e, &[], "ㄋㄔ").preedit, "ㄔ");
    // §1.1: ten units hit ABBR_MAX_UNITS; same-column and backward keys are eaten with composition and row unchanged,
    // while a forward symbol into an empty column still joins the tenth unit.
    let mut e = abbr_engine("");
    let ten = send(&mut e, (0..ABBR_MAX_UNITS).map(|_| Key::ch('u', 0)).collect()); // ten ㄧ (medial, col 1)
    assert_eq!(ten.preedit, "ㄧ".repeat(ABBR_MAX_UNITS));
    assert_eq!(e.pending_units(), vec!["ㄧ".to_string(); ABBR_MAX_UNITS]);
    for c in ['u', 'e'] {
        // 'u' (ㄧ, same col 1) and 'e' (ㄍ, backward col 0) would open an 11th unit -> eaten, unchanged.
        let after = e.key(Key::ch(c, 0)).unwrap();
        assert!(after == ten, "{c} eaten at ABBR_MAX_UNITS");
        assert_eq!(e.pending_units(), vec!["ㄧ".to_string(); ABBR_MAX_UNITS]);
    }
    let joined = e.key(Key::ch('0', 0)).unwrap(); // '0' (ㄢ, col 2 > col 1): joins the 10th unit
    assert_eq!(joined.preedit, format!("{}ㄧㄢ", "ㄧ".repeat(ABBR_MAX_UNITS - 1)));
    let mut want = vec!["ㄧ".to_string(); ABBR_MAX_UNITS - 1];
    want.push("ㄧㄢ".to_string());
    assert_eq!(e.pending_units(), want);
    // Backward key after ㄧㄢ at 10 units is also eaten.
    let after_back = e.key(Key::ch('e', 0)).unwrap();
    assert!(after_back == joined);
    assert_eq!(e.pending_units(), want);

    // MAX_SYLLABLES (128) cap: 126 completed syllables + 2 unfinished units == 128 -> backward key eaten;
    // 127 completed syllables + 1 unfinished unit == 128 -> single unit follows ordinary replacement rule.
    let mut e = abbr_engine("");
    let prefix = vec!["ㄋㄧˇ"; MAX_SYLLABLES - 2];
    let at_128 = typ(&mut e, &prefix, "ㄧㄍ");
    assert_eq!(e.pending_units(), vec!["ㄧ", "ㄍ"]);
    let eaten = e.key(Key::ch('s', 0)).unwrap(); // 's' (ㄋ, col 0 == col 0): eaten
    assert!(eaten == at_128);
    assert_eq!(e.pending_units(), vec!["ㄧ", "ㄍ"]);
    let mut e = abbr_engine("");
    let prefix_127 = vec!["ㄋㄧˇ"; MAX_SYLLABLES - 1];
    typ(&mut e, &prefix_127, "ㄋ");
    assert_eq!(e.pending_units(), vec!["ㄋ"]);
    typ(&mut e, &[], "ㄔ"); // only 1 unit at 128: ordinary replacement
    assert_eq!(e.pending_units(), vec!["ㄔ"]);
}

#[test]
fn abbreviation_keys_with_two_units() {
    let mut e = abbr_engine(A.0);
    let before = typ(&mut e, &[], "ㄋㄔ");
    for k in [Key::ch('3', 0), kind(KeyKind::Space)] {
        assert!(e.key(k).unwrap() == before, "tone and space do nothing");
    }
    assert_eq!(e.key(kind(KeyKind::Backspace)).unwrap().preedit, "ㄋ", "one Backspace leaves one unit");
    // Enter and Shift+Enter send the shown symbols
    let mut e = abbr_engine(A.0);
    typ(&mut e, &[], "ㄋㄔ");
    let o = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!((o.commit.as_str(), o.handled), ("ㄋㄔ", true));
    typ(&mut e, &[], "ㄋㄔ");
    let o = e.key(Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }).unwrap();
    assert_eq!((o.commit.as_str(), o.handled), ("ㄋㄔ", false));
    // punctuation drops the units, then inserts the mark (rule 2)
    typ(&mut e, &[], "ㄋㄔ");
    assert_eq!(e.key(comma()).unwrap().preedit, "，");
    // the known gap: a syllable without an initial joins the unit before it
    e.reset(ResetMode::Discard);
    let o = typ(&mut e, &[], "ㄋㄢ");
    assert_eq!(o.preedit, "ㄋㄢ");
    let o = e.key(Key::ch('6', 0)).unwrap(); // ˊ: one unit, so the tone completes ㄋㄢˊ
    assert!(!o.preedit.contains('ㄋ') && !o.preedit.is_empty(), "{}", o.preedit);
}

#[test]
fn abbreviation_esc_drops_only_the_units() {
    let mut e = abbr_engine(A.0);
    e.set_learning(true);
    typ(&mut e, &[], "ㄋ");
    let o = pick_word(&mut e, "奶茶");
    assert_eq!(o.preedit, "奶茶");
    let o = send(&mut e, pend_keys("ㄋㄔ"));
    assert_eq!(o.preedit, "奶茶ㄋㄔ");
    let o = e.key(kind(KeyKind::Esc)).unwrap();
    assert_eq!((o.preedit.as_str(), o.cursor_utf16), ("奶茶", 2), "the word and the cursor stay");
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "奶茶");
    assert_eq!(e.learner().records().len(), 1, "the fixed word is still there to be learned");
}

#[test]
fn abbreviation_off_or_row_off_drops_two_units_only() {
    for row_off in [false, true] {
        let mut e = abbr_engine(A.0);
        let two = typ(&mut e, &[], "ㄋㄔ");
        assert_eq!(two.preedit, "ㄋㄔ");
        let o = if row_off { e.set_prediction(false) } else { e.set_abbreviation(false) }.unwrap();
        assert_eq!(o.preedit, "", "row_off {row_off}");
        assert_no_row(&o);
    }
    let mut e = abbr_engine(A.0);
    let one = typ(&mut e, &[], "ㄋ");
    assert!(e.set_abbreviation(false).unwrap() == one, "one unit: nothing changes");
    let mut e = abbr_engine(A.0);
    let one = typ(&mut e, &[], "ㄋ");
    assert!(e.set_prediction(false).unwrap().preedit == one.preedit);
    // switching it on changes nothing
    let mut e = engine();
    e.set_left_context(A.0);
    let one = typ(&mut e, &[], "ㄋ");
    assert!(e.set_abbreviation(true).unwrap() == one);
}

#[test]
fn abbreviation_picks_are_learned_like_prefix_picks_and_come_first_next_time() {
    // the same record as the prefix completion
    let mut e = learner_engine(Profile::Chat, None);
    e.set_abbreviation(true).unwrap();
    teach(&mut e, A.0, "ㄋㄔ", "奶茶");
    let abbr_rec = e.learner().records().to_vec();
    let mut p = learner_engine(Profile::Chat, None);
    teach(&mut p, A.0, "ㄋ", "奶茶");
    assert_eq!(abbr_rec.len(), 1);
    assert_eq!(abbr_rec[0].context, p.learner().records()[0].context);
    assert_eq!(abbr_rec[0].reading, p.learner().records()[0].reading);
    assert_eq!(abbr_rec[0].word, p.learner().records()[0].word);
    // an item that was not first comes first after it was chosen
    let mut e = learner_engine(Profile::Chat, None);
    e.set_abbreviation(true).unwrap();
    e.set_left_context(A.0);
    let base = row(&typ(&mut e, &[], "ㄋㄔ"));
    assert!(base.len() > 2, "{base:?}");
    let word = base[2].clone();
    pick_word(&mut e, &word);
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, word);
    e.set_left_context(A.0);
    let again = row(&typ(&mut e, &[], "ㄋㄔ"));
    assert_eq!(again[0], word, "{base:?} -> {again:?}");
}

#[test]
fn abbreviation_cuts_follow_r3_and_match_64_cap() {
    use core::predict::{abbr_column, abbr_cuts, ABBR_MAX_CUTS};
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let cuts = |sym: &str, completed: usize| {
        let chars: Vec<char> = sym.chars().collect();
        abbr_cuts(&chars, completed, ABBR_MAX_UNITS, MAX_SYLLABLES, |c| idx.has_toneless_syllable(c))
    };
    let u = |t: &str| t.split(' ').map(String::from).collect::<Vec<_>>();

    // §2.2: exact R3 cut lists and order for 西安 C, 得意 A, 一個 A, 腳 C.
    assert_eq!(cuts("ㄒㄧㄢ", 0), (vec![u("ㄒㄧㄢ"), u("ㄒ ㄧ ㄢ")], false));
    assert_eq!(cuts("ㄉㄧ", 0), (vec![u("ㄉㄧ"), u("ㄉ ㄧ")], false));
    assert_eq!(cuts("ㄧㄍ", 0), (vec![u("ㄧ ㄍ")], false));
    assert_eq!(cuts("ㄐㄧㄠ", 0), (vec![u("ㄐㄧㄠ"), u("ㄐ ㄧ ㄠ")], false));

    // A forward 3-symbol run that is NOT a toneless syllable in Index::syls (ㄅㄩㄢ, ㄈㄩㄢ) keeps all 4 cuts.
    for non_syl in ["ㄅㄩㄢ", "ㄈㄩㄢ"] {
        let chars: Vec<char> = non_syl.chars().collect();
        assert!(!idx.has_toneless_syllable(&chars), "{non_syl}");
    }
    assert_eq!(cuts("ㄅㄩㄢ", 0), (vec![u("ㄅㄩㄢ"), u("ㄅㄩ ㄢ"), u("ㄅ ㄩㄢ"), u("ㄅ ㄩ ㄢ")], false));

    // Independent R3 reference (by unit end positions, as cli/src/main.rs does).
    // This closure is a copy of `abbr_cuts` in cli/src/main.rs (the offline measurement's cuts): change both together.
    let ref_r3_cuts = |symbols: &[char]| -> (Vec<Vec<String>>, bool) {
        let free = |i: usize| abbr_column(symbols[i]) > abbr_column(symbols[i - 1]);
        let mut segs: Vec<(usize, usize)> = Vec::new();
        let mut st = 0;
        for i in 1..=symbols.len() {
            if i == symbols.len() || !free(i) {
                if i - st >= 3 && idx.has_toneless_syllable(&symbols[st..i]) {
                    segs.push((st, i - st));
                }
                st = i;
            }
        }
        let opt: Vec<usize> = (1..symbols.len()).rev().filter(|&i| free(i)).collect();
        let forced = symbols.len() - 1 - opt.len();
        let mut out: Vec<Vec<String>> = Vec::new();
        for j in 0..=opt.len() {
            if forced + 1 + j > ABBR_MAX_UNITS {
                break;
            }
            let mut pick: Vec<usize> = (0..j).collect();
            loop {
                let mut cut: Vec<String> = Vec::new();
                for (i, &c) in symbols.iter().enumerate() {
                    if i == 0 || !free(i) || pick.iter().any(|&p| opt[p] == i) {
                        cut.push(String::new());
                    }
                    cut.last_mut().unwrap().push(c);
                }
                let mut ends = Vec::with_capacity(cut.len());
                let mut pos = 0;
                for unit in &cut {
                    pos += unit.chars().count();
                    ends.push(pos);
                }
                let ok = segs.iter().all(|&(a, len)| {
                    let n = ends.iter().filter(|&&p| a < p && p <= a + len).count();
                    n == 1 || n == len
                });
                if ok {
                    if out.len() == ABBR_MAX_CUTS {
                        return (out, true);
                    }
                    out.push(cut);
                }
                let Some(t) = (0..j).rev().find(|&t| pick[t] != t + opt.len() - j) else { break };
                pick[t] += 1;
                for k in t + 1..j {
                    pick[k] = pick[k - 1] + 1;
                }
            }
        }
        (out, false)
    };

    // Synthetic capped inputs: "ㄅㄩㄢ" x 4 and every line of eval/golden/abbr-time-keys-capped.txt hit 64 cuts with capped == true.
    let capped_file = std::fs::read_to_string(root().join("eval/golden/abbr-time-keys-capped.txt")).unwrap();
    let mut lines_checked = 0usize;
    for line in std::iter::once("|ㄅㄩㄢㄅㄩㄢㄅㄩㄢㄅㄩㄢ").chain(capped_file.lines().filter(|l| !l.is_empty())) {
        let sym = line.split_once('|').unwrap().1;
        let (got, capped) = cuts(sym, 0);
        let (want, want_capped) = ref_r3_cuts(&sym.chars().collect::<Vec<_>>());
        assert!(capped && want_capped && got.len() == ABBR_MAX_CUTS, "{sym}");
        assert_eq!(got, want, "{sym}");
        lines_checked += 1;
    }
    assert!(lines_checked >= 2);

    // R3 filters before the 64-cut cap: "ㄒㄧㄢ" x 4 has only 1 + 4 + 6 + 4 = 15 cuts within ABBR_MAX_UNITS = 10, not capped.
    let four_xian = "ㄒㄧㄢ".repeat(4);
    let (got_xian, cap_xian) = cuts(&four_xian, 0);
    assert!(!cap_xian && got_xian.len() == 15);
    assert_eq!((got_xian, cap_xian), ref_r3_cuts(&four_xian.chars().collect::<Vec<_>>()));

    // MAX_SYLLABLES upper bound also filters before truncating: 2 slots left keeps ["ㄒㄧㄢ"] (1 unit) and drops ["ㄒ", "ㄧ", "ㄢ"] (3 units).
    assert_eq!(cuts("ㄒㄧㄢ", MAX_SYLLABLES - 2), (vec![u("ㄒㄧㄢ")], false));
}

#[test]
fn abbreviation_learned_pick_from_another_cut_keeps_its_weight() {
    // Type ㄉ ㄧ: composer keeps a single unit ["ㄉㄧ"], while R3 also keeps the second cut ["ㄉ", "ㄧ"].
    // "得意" (ㄉㄜˊ-ㄧˋ) cannot match ["ㄉㄧ"] in Mode::P and comes only from ["ㄉ", "ㄧ"] in Mode::PA.
    let left = "覺得";
    let mut e = learner_engine(Profile::Chat, None);
    e.set_abbreviation(true).unwrap();
    e.set_left_context(left);
    let initial = row(&typ(&mut e, &[], "ㄉㄧ"));
    assert_eq!(e.pending_units(), vec!["ㄉㄧ"]);
    assert_ne!(initial.first().map(String::as_str), Some("得意"), "precondition: {initial:?}");
    e.reset(ResetMode::Discard);
    teach(&mut e, left, "ㄉㄜㄧ", "得意");
    assert_eq!(e.learner().records().len(), 1);
    assert_eq!(e.learner().records()[0].reading, vec!["ㄉㄜˊ", "ㄧˋ"]);
    e.set_left_context(left);
    let again = row(&typ(&mut e, &[], "ㄉㄧ"));
    assert_eq!(e.pending_units(), vec!["ㄉㄧ"]);
    assert_eq!(again[0], "得意", "{initial:?} -> {again:?}");
    // Turning abbreviation off leaves only cut ["ㄉㄧ"], where "得意" cannot appear even with the record.
    e.reset(ResetMode::Discard);
    e.set_abbreviation(false).unwrap();
    e.set_left_context(left);
    let plain = row(&typ(&mut e, &[], "ㄉㄧ"));
    assert!(!plain.contains(&"得意".to_string()), "{plain:?}");
}

#[test]
fn abbreviation_single_cut_matches_plain_prediction_entry_for_entry() {
    // §2.2: with abbreviation on, candidate length cap off, and only one cut, the prediction row equals the non-abbreviated row item for item:
    // (1) typing a single symbol; (2) with completed syllables before cursor; (3) with learned records.
    for with_learn in [false, true] {
        let make = |abbr: bool| {
            let mut e = if with_learn { learner_engine(Profile::Chat, None) } else { engine() };
            if with_learn {
                teach(&mut e, A.0, "ㄋ", "奶茶");
                teach(&mut e, "我要", "ㄒ", "先");
                e.reset(ResetMode::Discard);
            }
            e.set_abbreviation(abbr).unwrap();
            e
        };
        for sym in ["ㄋ", "ㄒ", "ㄧ"] {
            let (mut on, mut off) = (make(true), make(false));
            on.set_left_context(A.0);
            off.set_left_context(A.0);
            assert_eq!(row(&typ(&mut on, &[], sym)), row(&typ(&mut off, &[], sym)), "sym={sym} learn={with_learn}");
        }
        for pend in ["ㄋ", "ㄒ"] {
            let (mut on, mut off) = (make(true), make(false));
            on.set_left_context(A.0);
            off.set_left_context(A.0);
            let r_on = row(&typ(&mut on, &["ㄋㄧˇ", "ㄏㄠˇ"], pend));
            let r_off = row(&typ(&mut off, &["ㄋㄧˇ", "ㄏㄠˇ"], pend));
            assert_eq!(r_on, r_off, "completed syls pend={pend} learn={with_learn}");
        }
    }
}

#[test]
fn candidate_length_cap_covers_all_composition_branches_and_exemptions() {
    use core::english_next::EnglishTable;

    // 1. Abbr off, toneless ㄒㄧㄢ (1 unfinished unit -> cap 1): no >=2-char words.
    let mut off = engine();
    let r_off = row(&typ(&mut off, &[], "ㄒㄧㄢ"));
    assert!(r_off.iter().any(|w| w.chars().count() >= 2), "precondition: cap off has multi-char completions: {r_off:?}");
    let mut on = engine();
    on.set_candidate_length_cap(true).unwrap();
    let r_on = row(&typ(&mut on, &[], "ㄒㄧㄢ"));
    assert!(!r_on.is_empty() && r_on.iter().all(|w| w.chars().count() <= 1), "{r_on:?}");

    // 2. Abbr on, toneless ㄒㄧㄢ: R3 cuts are ㄒㄧㄢ (cap 1) and ㄒ/ㄧ/ㄢ (cap 3). No 2-char word ("西安" absent); any 3-char word comes from ㄒ/ㄧ/ㄢ.
    let mut a_on = abbr_engine("");
    a_on.set_candidate_length_cap(true).unwrap();
    let r_xian = row(&typ(&mut a_on, &[], "ㄒㄧㄢ"));
    assert!(!r_xian.is_empty(), "{r_xian:?}");
    assert!(!r_xian.contains(&"西安".to_string()), "{r_xian:?}");
    assert!(r_xian.iter().all(|w| w.chars().count() == 1 || w.chars().count() == 3), "only 1-char or 3-char words allowed: {r_xian:?}");
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let v_bos = core::lm::history("", &s.lm);
    let cut3_units: Vec<Unit> = ['ㄒ', 'ㄧ', 'ㄢ'].into_iter().map(|c| Unit { chars: vec![c], done: false, tone: None }).collect();
    let cut3_words: Vec<String> =
        predict(idx, &s.lm, s.lm.scoring(Profile::Chat), v_bos, &cut3_units, Mode::PA, usize::MAX).into_iter().filter(|x| x.0.chars().count() <= 3).map(|x| x.0).collect();
    for w in r_xian.iter().filter(|w| w.chars().count() == 3) {
        assert!(cut3_words.contains(w), "3-char word {w} must come from ㄒ/ㄧ/ㄢ");
    }

    // 3. Completed syllables only (abbr off): after ㄋㄧˇ -> all <= 1 char; after ㄋㄧˇ ㄏㄠˇ -> start 0 <= 2 chars, start 1 <= 1 char; cap off == baseline.
    let mut e_cap = engine();
    e_cap.set_candidate_length_cap(true).unwrap();
    let r_ni = row(&typ(&mut e_cap, &["ㄋㄧˇ"], ""));
    assert!(!r_ni.is_empty() && r_ni.iter().all(|w| w.chars().count() <= 1), "{r_ni:?}");
    let mut e_nocap = engine();
    let r_ni_off = row(&typ(&mut e_nocap, &["ㄋㄧˇ"], ""));
    assert!(r_ni_off.iter().any(|w| w.chars().count() >= 2), "precondition: {r_ni_off:?}");

    e_cap.reset(ResetMode::Discard);
    let r_nihao = row(&typ(&mut e_cap, &["ㄋㄧˇ", "ㄏㄠˇ"], ""));
    assert!(!r_nihao.is_empty(), "{r_nihao:?}");
    for (idx_cand, w) in r_nihao.iter().enumerate() {
        let mut probe = engine();
        probe.set_candidate_length_cap(true).unwrap();
        let before = typ(&mut probe, &["ㄋㄧˇ", "ㄏㄠˇ"], "").preedit;
        assert_eq!(before.chars().count(), 2);
        probe.key(kind(KeyKind::Tab)).unwrap();
        for _ in 0..idx_cand {
            probe.key(kind(KeyKind::Right)).unwrap();
        }
        let picked = probe.key(kind(KeyKind::Enter)).unwrap().preedit;
        let start = picked.chars().count() - w.chars().count();
        assert!(start <= 1, "unexpected start {start} for {w}");
        assert!(w.chars().count() <= 2 - start, "start={start} word={w} exceeds {}", 2 - start);
    }
    let mut toggled_off = engine();
    toggled_off.set_candidate_length_cap(true).unwrap();
    toggled_off.set_candidate_length_cap(false).unwrap();
    assert_eq!(row(&typ(&mut toggled_off, &["ㄋㄧˇ", "ㄏㄠˇ"], "")), slice_one(("", &[Syl("ㄋㄧˇ"), Syl("ㄏㄠˇ")], "")));

    // 4. Multiple starts (abbr off): 2 completed syllables + 1 unfinished unit -> start 0 <= 3, start 1 <= 2, cursor (start 2) <= 1.
    let mut seen_starts = std::collections::BTreeSet::new();
    for (syls, pend) in [(&["ㄋㄧˇ", "ㄏㄠˇ"][..], "ㄇ"), (&["ㄨㄛˇ", "ㄏㄠˇ"][..], "ㄒ")] {
        let mut m = engine();
        m.set_candidate_length_cap(true).unwrap();
        let r_multi = row(&typ(&mut m, syls, pend));
        assert!(!r_multi.is_empty(), "{syls:?} {pend}");
        for (idx_cand, w) in r_multi.iter().enumerate() {
            let mut probe = engine();
            probe.set_candidate_length_cap(true).unwrap();
            typ(&mut probe, syls, pend);
            probe.key(kind(KeyKind::Tab)).unwrap();
            for _ in 0..idx_cand {
                probe.key(kind(KeyKind::Right)).unwrap();
            }
            let picked = probe.key(kind(KeyKind::Enter)).unwrap().preedit;
            let start = picked.chars().count() - w.chars().count();
            assert!(start <= 2, "unexpected start {start} for {w}");
            let cap_here = (2 - start) + 1;
            assert!(w.chars().count() <= cap_here, "start={start} word={w} exceeds {cap_here}");
            seen_starts.insert(start);
        }
    }
    assert_eq!(seen_starts.into_iter().collect::<Vec<_>>(), vec![0, 1, 2], "all three starts 0, 1, 2 exercised");

    // 5. Cut whose top-9 has multiple over-cap words still fills to 9 and equals the R3+lencap mix.
    let u_xi = vec![Unit { chars: vec!['ㄒ', 'ㄧ'], done: false, tone: None }];
    let raw_xi = predict(idx, &s.lm, s.lm.scoring(Profile::Chat), v_bos, &u_xi, Mode::P, 9);
    assert!(raw_xi.iter().filter(|x| x.0.chars().count() > 1).count() >= 2, "precondition: >=2 over-cap words in top 9 of ㄒㄧ: {raw_xi:?}");
    let mut e_fill = abbr_engine("");
    e_fill.set_candidate_length_cap(true).unwrap();
    let got_fill = row(&typ(&mut e_fill, &[], "ㄒㄧ"));
    assert_eq!(got_fill.len(), 9, "still fills to 9 items: {got_fill:?}");
    // Compute R3 + lencap mix directly from unlimited `predict` lists: cuts ["ㄒㄧ"] (cap 1) and ["ㄒ", "ㄧ"] (cap 2).
    let cut_a: Vec<_> = predict(idx, &s.lm, s.lm.scoring(Profile::Chat), v_bos, &u_xi, Mode::P, usize::MAX)
        .into_iter()
        .filter(|x| x.0.chars().count() <= 1)
        .collect();
    let u_x_i = vec![Unit { chars: vec!['ㄒ'], done: false, tone: None }, Unit { chars: vec!['ㄧ'], done: false, tone: None }];
    let cut_b: Vec<_> = predict(idx, &s.lm, s.lm.scoring(Profile::Chat), v_bos, &u_x_i, Mode::PA, usize::MAX)
        .into_iter()
        .filter(|x| x.0.chars().count() <= 2)
        .collect();
    let mut best: std::collections::HashMap<String, (f64, bool, Vec<String>)> = std::collections::HashMap::new();
    for list in [&cut_a, &cut_b] {
        for (w, sc, succ, rd) in list {
            let better = |o: &(f64, bool, Vec<String>)| (*succ && !o.1) || (*succ == o.1 && *sc > o.0);
            if best.get(w).is_none_or(better) {
                best.insert(w.clone(), (*sc, *succ, rd.clone()));
            }
        }
    }
    let mut mixed: Vec<_> = best.into_iter().collect();
    mixed.sort_by(|a, b| {
        b.1.1
            .cmp(&a.1.1)
            .then(b.1.0.partial_cmp(&a.1.0).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.chars().count().cmp(&b.0.chars().count()))
            .then_with(|| a.1.2.join("-").cmp(&b.1.2.join("-")))
            .then_with(|| a.0.cmp(&b.0))
    });
    let want_fill: Vec<String> = mixed.into_iter().take(9).map(|(w, _)| w).collect();
    assert_eq!(got_fill, want_fill);

    // 6 & 7. Digits context: no unit -> identical to cap off; 1 unfinished unit ("3" + ㄍ) -> no >=2-char words.
    let make_digit = |cap: bool| {
        let mut e = engine();
        e.set_digit_table(Some(digit_table()));
        e.set_english(true).unwrap();
        e.set_candidate_length_cap(cap).unwrap();
        e
    };
    let (mut d_off, mut d_on) = (make_digit(false), make_digit(true));
    let r_d_off = row(&d_off.key(Key::ch('3', 0)).unwrap());
    let r_d_on = row(&d_on.key(Key::ch('3', 0)).unwrap());
    assert!(!r_d_on.is_empty() && r_d_on == r_d_off, "digits with 0 units exempt from cap");
    let g_key = Key::ch(L.key_of_symbol('ㄍ').unwrap(), 0);
    let r_dg_on = row(&d_on.key(g_key).unwrap());
    assert!(!r_dg_on.is_empty() && r_dg_on.iter().all(|w| w.chars().count() <= 1), "{r_dg_on:?}");

    // 8. English word context: no unit -> identical to cap off (keeps 2-char "說明"); 1 unfinished unit (ㄕ) -> no >=2-char words.
    let etable = Arc::new(EnglishTable::parse("E\tjoe\t200\nW\tjoe\t說明\t80\nW\tjoe\t說\t20\n").unwrap());
    let make_en = |cap: bool| {
        let mut e = engine();
        e.set_english_next(Some(etable.clone()));
        e.set_english(true).unwrap();
        e.set_candidate_length_cap(cap).unwrap();
        for ch in ['j', 'o', 'e'] {
            e.key(Key::ch(ch, MOD_SHIFT)).unwrap();
        }
        e.key(kind(KeyKind::Space)).unwrap()
    };
    let (o_en_off, o_en_on) = (make_en(false), make_en(true));
    assert!(row(&o_en_on).contains(&"說明".to_string()) && row(&o_en_on) == row(&o_en_off), "0-unit English follower row exempt");
    let mut e_en_off = engine();
    e_en_off.set_english_next(Some(etable.clone()));
    e_en_off.set_english(true).unwrap();
    for ch in ['j', 'o', 'e'] {
        e_en_off.key(Key::ch(ch, MOD_SHIFT)).unwrap();
    }
    e_en_off.key(kind(KeyKind::Space)).unwrap();
    let mut e_en_on = engine();
    e_en_on.set_english_next(Some(etable));
    e_en_on.set_english(true).unwrap();
    e_en_on.set_candidate_length_cap(true).unwrap();
    for ch in ['j', 'o', 'e'] {
        e_en_on.key(Key::ch(ch, MOD_SHIFT)).unwrap();
    }
    e_en_on.key(kind(KeyKind::Space)).unwrap();
    let sh_key = Key::ch(L.key_of_symbol('ㄕ').unwrap(), 0);
    let r_esh_off = row(&e_en_off.key(sh_key).unwrap());
    let r_esh_on = row(&e_en_on.key(sh_key).unwrap());
    assert!(r_esh_off.contains(&"說明".to_string()));
    assert!(!r_esh_on.is_empty() && r_esh_on.contains(&"說".to_string()) && r_esh_on.iter().all(|w| w.chars().count() <= 1), "{r_esh_on:?}");

    // 9. Empty composition (after Enter commit): cap on == cap off.
    let (mut c_off, mut c_on) = (engine(), engine());
    c_on.set_candidate_length_cap(true).unwrap();
    typ(&mut c_off, &["ㄋㄧˇ", "ㄏㄠˇ"], "");
    typ(&mut c_on, &["ㄋㄧˇ", "ㄏㄠˇ"], "");
    let after_off = c_off.key(kind(KeyKind::Enter)).unwrap();
    let after_on = c_on.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(row(&after_on), row(&after_off));
}

#[test]
fn set_candidate_length_cap_recomputes_when_composing_and_remembers_otherwise() {
    let mut e = engine();
    // Empty composition: remembers setting, returns empty snapshot.
    let snap_empty = e.set_candidate_length_cap(true).unwrap();
    assert!(snap_empty.preedit.is_empty() && row(&snap_empty).is_empty());
    let o_capped = typ(&mut e, &[], "ㄒㄧㄢ");
    assert!(row(&o_capped).iter().all(|w| w.chars().count() <= 1));
    // Non-empty composition with prediction on: toggling recomputes immediately in the returned snapshot.
    let o_uncapped = e.set_candidate_length_cap(false).unwrap();
    assert!(row(&o_uncapped).iter().any(|w| w.chars().count() >= 2));
    let o_recapped = e.set_candidate_length_cap(true).unwrap();
    assert_eq!(row(&o_recapped), row(&o_capped));

    // With prediction off: remembers without recomputing; turning prediction back on uses the remembered cap.
    let mut e2 = engine();
    typ(&mut e2, &[], "ㄒㄧㄢ");
    e2.set_prediction(false).unwrap();
    let snap_off = e2.set_candidate_length_cap(true).unwrap();
    assert!(row(&snap_off).is_empty());
    let snap_back = e2.set_prediction(true).unwrap();
    assert!(!row(&snap_back).is_empty() && row(&snap_back).iter().all(|w| w.chars().count() <= 1));
}

#[test]
fn reading_matches_follows_the_query_mode() {
    let r = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    let u = |ch: &[&str]| -> Vec<Unit> { ch.iter().map(|c| Unit { chars: c.chars().collect(), done: false, tone: None }).collect() };
    // (units, reading, in P, in PA)
    let cases = [
        (u(&["ㄋ", "ㄔ"]), "ㄋㄞˇ ㄔㄚˊ", false, true),
        (u(&["ㄋ", "ㄔ"]), "ㄋㄞˇ ㄔㄚˊ ㄗ", false, false), // an abbreviation is as long as its word
        (u(&["ㄋ", "ㄔ"]), "ㄋㄞˇ ㄇㄚ", false, false),
        (u(&["ㄋ"]), "ㄋㄞˇ ㄔㄚˊ", true, true),
        (u(&["ㄋ", "ㄔ", "ㄗ"]), "˙ㄋㄜ ㄔㄚˊ ㄗㄨㄛˋ", false, true),
    ];
    for (units, reading, p, pa) in cases {
        assert_eq!(reading_matches_in(&units, &r(reading), Mode::P), p, "P {reading}");
        assert_eq!(reading_matches_in(&units, &r(reading), Mode::PA), pa, "PA {reading}");
    }
    // done + undone: only the prefix reading
    let mixed = units_of("ㄋㄧˇㄏ");
    assert_eq!(reading_matches_in(&mixed, &r("ㄋㄧˇ ㄏㄠˇ"), Mode::PA), true);
    assert_eq!(reading_matches_in(&mixed, &r("ㄋㄧㄡˊ ㄏㄠˇ"), Mode::PA), false);
    // never false for a reading predict returns, in either mode
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let sep = |keys: &str| -> Vec<Unit> { keys.chars().map(|c| u(&[&c.to_string()])).flatten().collect() };
    for (units, abbr_only) in [(sep("ㄋ"), false), (sep("ㄋㄔ"), true), (sep("ㄅㄐㄙ"), true), (units_of("ㄇㄧㄥˊㄊ"), false), (units_of("ㄉㄜ"), false)] {
        let mut returned = 0;
        for mode in [Mode::P, Mode::PA] {
            let got = predict(idx, &s.lm, Profile::Chat.lambda(), "", &units, mode, 200);
            returned += got.len();
            assert!(mode == Mode::PA || !abbr_only || got.is_empty());
            for (w, _, _, reading) in got {
                assert!(reading_matches_in(&units, &reading, mode), "{w} {reading:?}");
            }
        }
        assert!(returned > 0);
    }
}

#[test]
fn toned_abbreviation_mode_takes_one_syllable_per_unit_and_its_tone() {
    let r = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    // (initial, finished, tone): finished with `None` is the first tone (the space bar); unfinished filters no tone (AT0).
    let u = |ch: &[(&str, bool, Option<char>)]| -> Vec<Unit> { ch.iter().map(|&(c, done, tone)| Unit { chars: c.chars().collect(), done, tone }).collect() };
    let cases = [
        (u(&[("ㄋ", true, Some('ˇ')), ("ㄏ", true, Some('ˇ'))]), "ㄋㄧˇ ㄏㄠˇ", true),
        (u(&[("ㄋ", true, Some('ˇ')), ("ㄏ", true, Some('ˋ'))]), "ㄋㄧˇ ㄏㄠˇ", false),
        (u(&[("ㄋ", true, Some('ˇ'))]), "ㄋㄧˇ ㄏㄠˇ", false), // no prefix reading
        (u(&[("ㄅ", true, None), ("ㄒ", true, Some('ˇ'))]), "ㄅㄧㄥ ㄒㄧㄤˇ", true),
        (u(&[("ㄅ", true, None), ("ㄒ", true, Some('ˇ'))]), "ㄅㄧㄥˇ ㄒㄧㄤˇ", false),
        (u(&[("ㄅ", false, None), ("ㄒ", true, Some('ˇ'))]), "ㄅㄧㄥˇ ㄒㄧㄤˇ", true),
    ];
    for (units, reading, pt) in cases {
        assert_eq!(reading_matches_in(&units, &r(reading), Mode::PT), pt, "PT {reading}");
    }
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let units = u(&[("ㄋ", true, Some('ˇ')), ("ㄏ", true, Some('ˇ'))]);
    let got = predict(idx, &s.lm, Profile::Chat.lambda(), "", &units, Mode::PT, 200);
    assert!(got.iter().any(|x| x.0 == "你好"));
    for (w, _, _, reading) in got {
        assert!(reading_matches_in(&units, &reading, Mode::PT), "{w} {reading:?}");
    }
}

// ---------- docs/spec/macos-shell.md §8.6.4: the prediction row follows the setting ----------

#[test]
fn the_prediction_row_carries_two_when_vertical_and_zero_when_horizontal() {
    for (vertical, want) in [(false, 0), (true, 2)] {
        let mut e = engine();
        e.set_candidate_vertical(vertical).unwrap();
        let (mut e, o) = build_in(e, A.0, A.1, A.2);
        assert_passive(&o);
        assert_eq!(o.vertical, want, "passive row, vertical {vertical}");
        let entered = e.key(kind(KeyKind::Tab)).unwrap();
        assert_eq!((entered.selected, entered.columns, entered.first), (Some(0), 0, 0));
        assert_eq!(entered.vertical, want, "entered row, vertical {vertical}");
        // No row, no mark: leaving to an empty composition.
        assert_eq!(e.reset(ResetMode::Discard).vertical, 0);
    }
}

#[test]
fn the_setter_snapshot_re_renders_a_shown_row_in_the_new_orientation() {
    let (mut e, o) = build(A.0, A.1, A.2);
    assert_eq!(o.vertical, 0);
    let v = e.set_candidate_vertical(true).unwrap();
    assert_passive(&v);
    assert_eq!((row(&v), v.vertical), (row(&o), 2), "same row, now vertical");
    let h = e.set_candidate_vertical(false).unwrap();
    assert!(h == o, "back to the horizontal output of before");
    // Entered: the selection survives the switch.
    e.key(kind(KeyKind::Tab)).unwrap();
    e.key(kind(KeyKind::Right)).unwrap();
    let v = e.set_candidate_vertical(true).unwrap();
    assert_eq!((v.vertical, v.selected), (2, Some(1)));
    // No row on screen: nothing to re-render.
    e.reset(ResetMode::Discard);
    assert_eq!(e.set_candidate_vertical(false).unwrap().vertical, 0);
    assert_eq!(e.set_candidate_vertical(true).unwrap().vertical, 0);
}

#[test]
fn the_entered_vertical_row_moves_with_up_and_down_and_stops_at_both_ends() {
    let mut e = engine();
    e.set_candidate_vertical(true).unwrap();
    let (mut e, o) = build_in(e, A.0, A.1, A.2);
    let r = row(&o);
    assert!(r.len() >= 3);
    assert_eq!(e.key(kind(KeyKind::Tab)).unwrap().selected, Some(0));
    // Up at the first item stays.
    let o = e.key(kind(KeyKind::Up)).unwrap();
    assert!(o.handled && o.commit.is_empty());
    assert_eq!((row(&o), o.selected, o.vertical), (r.clone(), Some(0), 2));
    for i in 1..r.len() {
        let o = e.key(kind(KeyKind::Down)).unwrap();
        assert!(o.handled);
        assert_eq!((row(&o), o.selected, o.vertical), (r.clone(), Some(i), 2), "Down {i}");
    }
    let last = r.len() - 1;
    assert_eq!(e.key(kind(KeyKind::Down)).unwrap().selected, Some(last), "Down at the last item stays");
    assert_eq!(e.key(kind(KeyKind::Up)).unwrap().selected, Some(last - 1));
    // Tab, Left, Right and Shift+Tab keep their rules next to it.
    assert_eq!(e.key(kind(KeyKind::Left)).unwrap().selected, Some(last - 2));
    assert_eq!(e.key(kind(KeyKind::Right)).unwrap().selected, Some(last - 1));
    let o = e.key(shift_tab()).unwrap();
    assert_eq!((row(&o), o.selected), (r, None), "Shift+Tab still leaves, the row stays");
    // Page Down / Up are not handled and change nothing.
    e.key(kind(KeyKind::Tab)).unwrap();
    let entered = e.key(kind(KeyKind::Down)).unwrap();
    for k in [KeyKind::PageDown, KeyKind::PageUp] {
        let o = e.key(Key::new(k)).unwrap();
        assert!(!o.handled && o.commit.is_empty());
        assert!(o == Output { handled: false, ..entered.clone() });
    }
}

#[test]
fn the_passive_vertical_row_keeps_down_as_open_and_up_as_ignore() {
    let mut e = engine();
    e.set_candidate_vertical(true).unwrap();
    let (mut e, o) = build_in(e, D.0, D.1, D.2);
    assert_passive(&o);
    assert_eq!(o.vertical, 2);
    // Up (rule 16): handled, ignored, the row stays as it was.
    let u = e.key(kind(KeyKind::Up)).unwrap();
    assert!(u.handled);
    assert!(u == o);
    // Down (rule 15): opens the candidate window, vertical (1), the row is gone.
    let d = e.key(kind(KeyKind::Down)).unwrap();
    assert!(d.handled);
    assert_eq!((d.vertical, d.columns, d.selected, d.first), (1, 0, Some(0), 0));
    assert!(d.total as usize > 0 && d.candidates.len() == (d.total as usize).min(9));
}

#[test]
fn the_horizontal_prediction_row_keeps_its_keys_and_output() {
    // Entered horizontal row: Up / Down are not row keys; they leave it and run from rule 2, as before this slice.
    let (mut e, o) = build(D.0, D.1, D.2);
    let r = row(&o);
    assert_eq!(o.vertical, 0);
    e.key(kind(KeyKind::Tab)).unwrap();
    let d = e.key(kind(KeyKind::Down)).unwrap();
    assert_eq!((d.vertical, d.columns, d.selected), (0, 0, Some(0)));
    // docs/spec/prediction.md §5 (expectation change): the window now opens with the row's items in front, so the first page
    // can equal the row; what shows it is the window is the lexicon candidates after the row (total above the row's length).
    assert_eq!(d.candidates[..r.len()], r[..], "the window starts with the row's items");
    assert!(d.total as usize > r.len(), "Down left the row and opened the candidate window: the lexicon candidates follow the row");
    let (mut e, _) = build(D.0, D.1, D.2);
    e.key(kind(KeyKind::Tab)).unwrap();
    let u = e.key(kind(KeyKind::Up)).unwrap();
    assert!(u.handled);
    assert_eq!((u.selected, u.vertical), (None, 0), "Up left the row (rule 16 then ignored): not entered any more");
}

// ---------- predict-down (docs/spec/prediction.md §5): the window carries the row ----------

/// The whole list of the open horizontal window: the highlighted word at each position, moving Right from the first.
fn whole_window(e: &mut Engine, mut o: Output) -> Vec<String> {
    let mut v = Vec::new();
    for _ in 0..o.total {
        v.push(o.candidates[o.selected.unwrap()].clone());
        o = e.key(kind(KeyKind::Right)).unwrap();
    }
    v
}
/// docs/spec/keys-and-composition.md §6 without the row, computed from `Lexicon::entries` alone: the entries of the last L of `syls` for L from
/// the longest down, one per word string.
fn lexicon_list(syls: &[&str]) -> Vec<String> {
    let lex = &shared().lex;
    let mut seen = std::collections::HashSet::new();
    let mut v = Vec::new();
    for l in (1..=lex.max_len.min(syls.len())).rev() {
        let key: Vec<String> = syls[syls.len() - l..].iter().map(|y| y.to_string()).collect();
        for (w, _) in lex.entries(&key) {
            if seen.insert(w.to_string()) {
                v.push(w.to_string());
            }
        }
    }
    v
}
/// `row` followed by the lexicon list without the words the row has.
fn row_then_lexicon(row: &[String], syls: &[&str]) -> Vec<String> {
    let mut v = row.to_vec();
    v.extend(lexicon_list(syls).into_iter().filter(|w| !row.contains(w)));
    v
}
/// The value of an engine call that must succeed, as an assertion (a choice that leaves the engine in error is a failed
/// assertion here, not a bare unwrap panic).
fn must<T>(r: Result<T, EngineError>) -> T {
    assert!(r.is_ok(), "the engine call failed: {:?}", r.as_ref().err());
    r.unwrap()
}
fn down(e: &mut Engine) -> Output {
    e.key(kind(KeyKind::Down)).unwrap()
}
/// "我想" before the cursor, ㄋㄧˇ typed, nothing pending: a state with a row that the window opens from.
fn completed_row() -> (Engine, Output) {
    build("我想", &[Syl("ㄋㄧˇ")], "")
}

#[test]
fn down_opens_the_window_with_the_row_in_front() {
    let (mut e, o) = completed_row();
    let r = row(&o);
    assert!(!r.is_empty(), "precondition: a row");
    assert_passive(&o);
    let d = e.key(kind(KeyKind::Down)).unwrap();
    assert_eq!(d.candidates[..r.len()], r[..], "the row's items first, in the row's order");
    assert_eq!(d.selected, Some(0));
    assert!(r.iter().any(|w| lexicon_list(&["ㄋㄧˇ"]).contains(w)), "precondition: the row and the lexicon share a word, so dropping the dedup shows");
    let want = row_then_lexicon(&r, &["ㄋㄧˇ"]);
    assert!(want.len() > r.len(), "precondition: the lexicon adds items");
    assert_eq!(d.total as usize, want.len(), "row + the lexicon list without the row's words");
    assert_eq!(whole_window(&mut e, d), want);
}

#[test]
fn space_opens_the_same_window_as_down() {
    let (mut a, _) = completed_row();
    let (mut b, _) = completed_row();
    let (da, sb) = (a.key(kind(KeyKind::Down)).unwrap(), b.key(kind(KeyKind::Space)).unwrap());
    assert!(da.selected == Some(0) && da.total > 1);
    assert!(da == sb);
}

#[test]
fn down_with_a_pending_syllable_lists_only_the_row() {
    let (mut e, o) = build(B.0, B.1, B.2);
    let r = row(&o);
    assert!(!r.is_empty(), "precondition: a row");
    assert!(o.preedit.ends_with('ㄋ'));
    let d = e.key(kind(KeyKind::Down)).unwrap();
    assert!(d.handled);
    assert_eq!((d.candidates.clone(), d.selected, d.total as usize), (r.clone(), Some(0), r.len()), "the row and nothing else");
    assert_eq!(d.preedit, o.preedit, "the unfinished syllable is still there");
    // Esc closes the window, the row stays gone, and the unfinished syllable is still pending.
    let x = e.key(kind(KeyKind::Esc)).unwrap();
    assert_no_row(&x);
    assert_eq!(x.preedit, o.preedit);
}

#[test]
fn down_with_a_pending_syllable_and_no_row_is_ignored() {
    let mut e = engine();
    e.set_prediction(false).unwrap();
    let (mut e, o) = build_in(e, B.0, B.1, B.2);
    assert_no_row(&o);
    assert!(o.preedit.ends_with('ㄋ'));
    let d = e.key(kind(KeyKind::Down)).unwrap();
    assert!(d.handled);
    assert!(d == o, "rule 13: Down changes nothing");
}

#[test]
fn a_row_item_chosen_with_a_pending_syllable_equals_tab_then_the_digit() {
    let (mut a, o) = build(B.0, B.1, B.2);
    let (mut b, _) = build(B.0, B.1, B.2);
    assert!(row(&o).len() >= 2);
    down(&mut a);
    b.key(kind(KeyKind::Tab)).unwrap();
    let (oa, ob) = (must(a.key(digit(2))), must(b.key(digit(2))));
    assert_eq!(oa.preedit, ob.preedit);
    assert_ne!(oa.preedit, o.preedit, "something was chosen");
    // Option 1 (docs/spec/prediction.md §3.4 / §5): candidate-window pick closes cleanly, while direct row pick chains; all other Output fields match.
    assert_no_row(&oa);
    assert_passive(&ob);
    assert!(oa == Output { candidates: Vec::new(), total: 0, ..ob.clone() });
}

#[test]
fn a_row_item_chosen_from_the_window_equals_tab_then_the_digit() {
    let mk = || build_in(learner_engine(Profile::Chat, None), "我想", &[Syl("ㄋㄧˇ")], "");
    let (mut a, o) = mk();
    let (mut b, _) = mk();
    assert!(row(&o).len() >= 2);
    down(&mut a);
    let oa = must(a.key(digit(2)));
    b.key(kind(KeyKind::Tab)).unwrap();
    let ob = must(b.key(digit(2)));
    assert_eq!(oa.preedit, row(&o)[1], "the second item of the row was chosen");
    assert_no_row(&oa);
    assert_passive(&ob);
    assert!(oa == Output { candidates: Vec::new(), total: 0, ..ob.clone() });
    let (ca, cb) = (a.key(kind(KeyKind::Enter)).unwrap(), b.key(kind(KeyKind::Enter)).unwrap());
    assert_eq!(ca.commit, row(&o)[1]);
    assert!(ca == cb);
    assert_eq!(a.learner().records().len(), 1, "the choice is learned");
    assert!(a.learner().records() == b.learner().records(), "and learned the same");
}

#[test]
fn a_lexicon_item_chosen_from_the_window_is_a_repick() {
    let mk = |predict: bool| {
        let mut e = learner_engine(Profile::Chat, None);
        e.set_prediction(predict).unwrap();
        build_in(e, "我想", &[Syl("ㄋㄧˇ")], "")
    };
    let (mut a, o) = mk(true);
    let r = row(&o);
    assert!(r.len() < 9, "precondition: the first lexicon item is on the first page");
    down(&mut a);
    let oa = a.pick(r.len()).unwrap().expect("a click on the first lexicon item");
    // The same item chosen in the window of an engine without the row (a repick of the span): same display and same learning.
    let want = lexicon_list(&["ㄋㄧˇ"]).into_iter().find(|w| !r.contains(w)).unwrap();
    let (mut b, _) = mk(false);
    let mut ob = down(&mut b);
    while ob.candidates[ob.selected.unwrap()] != want {
        ob = b.key(kind(KeyKind::Right)).unwrap();
    }
    ob = b.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(oa.preedit, want);
    assert!(oa == ob);
    let (ca, cb) = (a.key(kind(KeyKind::Enter)).unwrap(), b.key(kind(KeyKind::Enter)).unwrap());
    assert!(ca == cb);
    assert!(a.learner().records() == b.learner().records(), "a repick is learned as before, with the displaced word");
}

#[test]
fn pick_on_a_row_item_in_the_window_equals_the_digit() {
    let (mut a, o) = completed_row();
    let (mut b, _) = completed_row();
    down(&mut a);
    down(&mut b);
    let (oa, ob) = (must(a.pick(0)).unwrap(), must(b.key(digit(1))));
    assert_eq!(oa.preedit, row(&o)[0]);
    assert!(oa == ob);
}

#[test]
fn the_window_after_punctuation_has_no_row_items() {
    let mut e = engine();
    e.set_prediction(false).unwrap();
    let (mut off, _) = build_in(e, "我想", &[Syl("ㄋㄧˇ"), Punct("，")], "");
    let (mut on, _) = build("我想", &[Syl("ㄋㄧˇ"), Punct("，")], "");
    let (a, b) = (on.key(kind(KeyKind::Down)).unwrap(), off.key(kind(KeyKind::Down)).unwrap());
    assert_eq!(a.candidates.first().map(String::as_str), Some("，"));
    assert!(a == b, "the list is the punctuation window, as without the row");
}

#[test]
fn esc_closes_the_window_and_the_row_stays_gone() {
    let (mut e, o) = completed_row();
    assert!(!row(&o).is_empty());
    assert!(down(&mut e).total > 1);
    let x = e.key(kind(KeyKind::Esc)).unwrap();
    assert_no_row(&x);
}

#[test]
fn cmd_backspace_on_a_row_item_in_the_window_forgets_it() {
    let dir = tmp_dir("pdown-forget");
    let mut e = learner_engine(Profile::Formal, Some(&dir));
    teach(&mut e, "我想喝一杯", "ㄋ", "牛奶");
    e.set_left_context("我想喝一杯");
    let o = typ(&mut e, &["ㄋㄧㄡˊ"], "");
    let r = row(&o);
    assert_eq!(r[0], "牛奶", "precondition: the taught word leads the row {r:?}");
    let learned = |e: &Engine| e.learner().records().iter().filter(|x| x.reading == milk_reading() && x.word == "牛奶").count();
    assert_eq!(learned(&e), 1);
    down(&mut e);
    let d = e.key(cmd_bs()).unwrap();
    assert!(d.handled);
    assert_eq!(learned(&e), 0, "forgotten");
    assert_eq!(d.selected, Some(0), "the window is still open, on the first item");
    let want = row_then_lexicon(&r[1..], &["ㄋㄧㄡˊ"]);
    assert_eq!(d.total as usize, want.len());
    assert_eq!(whole_window(&mut e, d), want, "the row without the word, then the lexicon's");
    drop(e);
    assert_eq!(learner_engine(Profile::Formal, Some(&dir)).learner().records().len(), 0, "the file was rewritten");
    let _ = std::fs::remove_dir_all(&dir);
}

/// docs/spec/prediction.md §5, ⌘⌫: a forgotten row word that is also a lexicon entry of the span moves to its place in the lexicon part, and the
/// selection follows it there.
#[test]
fn cmd_backspace_on_a_row_word_the_lexicon_also_has_selects_it_in_the_lexicon_part() {
    let (mut e, o) = completed_row();
    let r = row(&o);
    let lexl = lexicon_list(&["ㄋㄧˇ"]);
    let (i, w) = r.iter().enumerate().find(|(_, w)| lexl.contains(w)).map(|(i, w)| (i, w.clone())).expect("precondition: a row word in the lexicon");
    let mut d = down(&mut e);
    for _ in 0..i {
        d = e.key(kind(KeyKind::Right)).unwrap();
    }
    assert_eq!(d.candidates[d.selected.unwrap()], w);
    let x = e.key(cmd_bs()).unwrap();
    let rest: Vec<String> = r.iter().filter(|x| **x != w).cloned().collect();
    let want = row_then_lexicon(&rest, &["ㄋㄧˇ"]);
    let at = want.iter().position(|x| *x == w).unwrap();
    assert!(at >= rest.len(), "the word is in the lexicon part now");
    assert_eq!(x.total as usize, want.len());
    assert_eq!((x.first as usize + x.selected.unwrap(), x.candidates[x.selected.unwrap()].clone()), (at, w), "selected on the word's new place");
}

/// docs/spec/prediction.md §5: prediction off or another profile closes a window that carries row items (as Esc); a lexicon-only window stays.
#[test]
fn prediction_off_or_a_profile_change_closes_a_window_with_row_items() {
    let (mut a, _) = completed_row();
    assert!(down(&mut a).total > 1);
    let x = a.set_prediction(false).unwrap();
    assert!(x.candidates.is_empty() && x.selected.is_none(), "prediction off closes the window");
    let (mut b, _) = completed_row();
    down(&mut b);
    let y = b.set_profile(Profile::Formal).unwrap();
    assert!(y.selected.is_none(), "a profile change closes the window");
    let mut e = engine();
    e.set_prediction(false).unwrap();
    let (mut c, _) = build_in(e, "我想", &[Syl("ㄋㄧˇ")], "");
    let d = down(&mut c);
    assert_eq!(c.set_profile(Profile::Formal).unwrap().total, d.total, "a lexicon-only window stays open");
}

#[test]
fn cmd_backspace_on_the_only_row_item_closes_the_window() {
    // A lexicon with the one entry ㄒㄧㄣ 鑫: the row for an unfinished ㄒ is [鑫] alone.
    let s = shared();
    let lex = Arc::new(Lexicon::parse("ㄒㄧㄣ 鑫 -1.0\n").unwrap());
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &s.lm, None).unwrap());
    let mk = || {
        let mut e = Engine::with_lexicon(lex.clone(), L);
        e.set_lm(s.lm.clone(), capped.clone());
        e.set_today(Some(DAY));
        e.set_learning(true);
        e
    };
    let mut e = mk();
    e.set_left_context("他們");
    typ(&mut e, &[], "ㄒ");
    pick_word(&mut e, "鑫");
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, "鑫");
    assert_eq!(e.learner().records().len(), 1, "precondition: 鑫 is taught");
    e.set_left_context("他們");
    let o = typ(&mut e, &[], "ㄒ");
    assert_eq!(row(&o), ["鑫"], "precondition: a row of one item");
    let d = down(&mut e);
    assert_eq!((d.candidates.clone(), d.selected), (vec!["鑫".to_string()], Some(0)));
    let x = e.key(cmd_bs()).unwrap();
    assert!(x.handled);
    assert_no_row(&x);
    assert!(x.preedit.ends_with('ㄒ'), "the unfinished syllable stays: {}", x.preedit);
    assert_eq!(e.learner().records().len(), 0, "forgotten");
}

/// docs/spec/prediction.md §5: a row item over exactly the typed syllables is the lexicon's candidate for that span, so
/// choosing it in the window is a re-pick: the commit halves the learned word it displaced (docs/spec/learning.md §5.5), which a row
/// pick (nothing displaced) does not. Taught first: the window's first lexicon item over ㄋㄧˇ after 我想.
#[test]
fn an_exact_row_item_chosen_from_the_window_is_a_repick() {
    let (mut e, o) = build_in(learner_engine(Profile::Chat, None), "我想", &[Syl("ㄋㄧˇ")], "");
    let r = row(&o);
    let taught = lexicon_list(&["ㄋㄧˇ"]).into_iter().find(|w| !r.contains(w) && *w != o.preedit).unwrap();
    let mut d = down(&mut e);
    while d.candidates[d.selected.unwrap()] != taught {
        d = e.key(kind(KeyKind::Right)).unwrap();
    }
    must(e.key(kind(KeyKind::Enter)));
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, taught);
    let weight = |e: &Engine, w: &str| e.learner().records().iter().find(|x| x.word == w).map(|x| x.weight);
    assert_eq!(weight(&e, &taught), Some(1.0));
    // The same situation again: the taught word is shown, and the row offers another word over the same syllable.
    let (mut e, o) = build_in(e, "我想", &[Syl("ㄋㄧˇ")], "");
    assert_eq!(o.preedit, taught, "precondition: the taught word is shown");
    let other = row(&o).into_iter().next().expect("precondition: a row");
    let d = down(&mut e);
    assert_eq!(d.candidates[0], other, "the row's first item is first in the window");
    assert_eq!(must(e.key(kind(KeyKind::Enter))).preedit, other);
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, other);
    assert_eq!(weight(&e, &taught), Some(0.5), "the re-pick halved the displaced word");
}

// ---------- variant order (docs/spec/decoder.md §2.3) ----------

/// The shipped lexicon as it was before the variant-order table: the same files, parsed without it.
fn lexicon_without_variant_order() -> Arc<Lexicon> {
    let dir = root().join("data/lexicon");
    let rd = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    let overlay = rd("overlay-add.tsv") + &rd("sandhi-add.tsv") + &rd("names-add.tsv");
    Arc::new(Lexicon::parse_with(&rd("bopomola-data.txt"), Some(&overlay)).unwrap())
}
/// The prediction-on engine over `lex` (the shared model, capped with `lex`), the engine of the App.
fn engine_over(lex: &Arc<Lexicon>) -> Engine {
    let s = shared();
    let overlay = capping_overlay(&root().join("data/lexicon"), "").unwrap();
    let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &s.lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex.clone(), L);
    e.set_lm(s.lm.clone(), capped);
    e.set_today(Some(DAY));
    e
}
fn variant_row(more: &str) -> core::VariantRow {
    shared().lex.variant_rows().find(|v| v.more == more).unwrap_or_else(|| panic!("{more} is not in variant-order.tsv")).clone()
}
/// Types the syllables of the row's reading and opens the window (Down).
fn open_variant_window(e: &mut Engine, v: &core::VariantRow) -> Output {
    let syls: Vec<&str> = v.reading.iter().map(String::as_str).collect();
    typ(e, &syls, "");
    let d = down(e);
    assert!(d.total > 1, "{} has a window", v.more);
    d
}
/// The whole list of the window the typed reading opens.
fn variant_window(e: &mut Engine, v: &core::VariantRow) -> Vec<String> {
    let d = open_variant_window(e, v);
    whole_window(e, d)
}
/// Opens the window and moves the highlight (Right) onto `word`; the output with it highlighted.
fn select_variant_word(e: &mut Engine, v: &core::VariantRow, word: &str) -> Output {
    let mut o = open_variant_window(e, v);
    for _ in 0..o.total {
        if o.candidates[o.selected.unwrap()] == word {
            return o;
        }
        o = e.key(kind(KeyKind::Right)).unwrap();
    }
    panic!("{word} is not in the window");
}
fn at(list: &[String], w: &str) -> usize {
    list.iter().position(|x| x == w).unwrap_or_else(|| panic!("{w} is not in the window"))
}

/// docs/spec/decoder.md §2.3: the capped scores the decoder reads keep the common spelling above the one people type less, on the three words whose common
/// spelling is an overlay word (the cap alone put 長姐 7.42 below 長姊 at -6.43; the second application after capping is what fixes it).
#[test]
fn variant_order_holds_after_capping() {
    let s = shared();
    for more in ["堂姐", "加濕器", "長姐"] {
        let v = variant_row(more);
        let (hi, lo) = (s.capped.best_lp(&v.reading, &v.more).unwrap(), s.capped.best_lp(&v.reading, &v.less).unwrap());
        assert!(hi >= lo + core::VARIANT_GAP - 1e-9, "{more}: capped {hi} vs {} {lo}", v.less);
    }
}

/// docs/spec/decoder.md §2.3, the lexicon layer (no prediction row): the entries (docs/spec/keys-and-composition.md §6.1) list the common spelling first for 保濕, 堂姐 and the tie 很濕.
/// Before the table the lexicon had the other spelling first (measured 2026-11-06: 保溼 -6.13 over 保濕 -7.47, 堂姊 -6.47 over 堂姐 -7.17,
/// and 很溼 ahead of 很濕 on the tie by file order).
#[test]
fn variant_order_in_the_lexicon_layer_and_the_window_without_a_row() {
    let old = lexicon_without_variant_order();
    for more in ["比濕", "精濕"] {
        let v = variant_row(more);
        let pos = |lex: &Lexicon, w: &str| lex.entries(&v.reading).iter().position(|(x, _)| *x == w).unwrap();
        assert!(pos(&old, &v.less) < pos(&old, &v.more), "{more}: premise, the lexicon without the table has the other spelling first");
        assert!(pos(&shared().lex, &v.more) < pos(&shared().lex, &v.less), "{more}: the common spelling is first in the lexicon now");
        let mut e = engine();
        e.set_prediction(false).unwrap();
        let w = variant_window(&mut e, &v);
        assert!(at(&w, &v.more) < at(&w, &v.less), "{more}: window without a row {w:?}");
    }
}

/// docs/spec/decoder.md §2.3 with the prediction row on (the App's default). The row is ordered by `predict`, not by the lexicon score, so a table that
/// only changed the lexicon would not move it: measured on the lexicon without the table, typing 保濕 gives the window `保溼 保濕 ...` (both
/// are row items, the less-typed one first) and typing 姐夫 gives `姊夫` at 0 (a row item over exactly the typed syllables) with `姐夫`
/// behind the whole row at 9. The window step moves 保溼 behind 保濕 inside the row, and takes 姊夫 out of the row to just behind 姐夫.
#[test]
fn variant_order_in_the_window_with_the_prediction_row() {
    let old = lexicon_without_variant_order();
    for more in ["比濕", "精濕"] {
        let v = variant_row(more);
        let w_old = variant_window(&mut engine_over(&old), &v);
        assert!(at(&w_old, &v.less) < at(&w_old, &v.more), "{more}: premise, the row puts the less-typed spelling first without the table: {w_old:?}");
        let w = variant_window(&mut engine(), &v);
        assert!(at(&w, &v.more) < at(&w, &v.less), "{more}: {w:?}");
        assert_eq!(w.len(), w_old.len(), "{more}: the move drops nothing");
    }
}

/// After the move the positions still mean what they say (`Cands.rows` follows the list): picking the position of the common spelling commits
/// it, picking the position of the other one commits that one, for a pair that moved inside the row (保濕) and one taken out of it (姐夫,
/// whose row has completions, so a row that kept its old length would hand `choose` the wrong item).
#[test]
fn variant_order_positions_pick_what_they_show() {
    for more in ["保濕", "姐夫"] {
        let v = variant_row(more);
        for word in [&v.more, &v.less] {
            let mut e = engine();
            let at_word = select_variant_word(&mut e, &v, word);
            let o = must(e.pick(at_word.selected.unwrap())).unwrap();
            assert_eq!(&o.preedit, word, "{more}: picked the position of {word}");
        }
    }
}

/// ⌘⌫ on the moved item forgets that word's record and no other (the same two pairs).
#[test]
fn variant_order_cmd_backspace_forgets_only_the_highlighted_word() {
    for (i, more) in ["保濕", "姐夫"].into_iter().enumerate() {
        let v = variant_row(more);
        let dir = tmp_dir(&format!("variant-forget-{i}"));   // ASCII: no path in a temp folder needs the word
        let mut e = learner_engine(Profile::Chat, Some(&dir));
        for word in [&v.more, &v.less] {
            let o = select_variant_word(&mut e, &v, word);
            must(e.pick(o.selected.unwrap()));
            assert_eq!(&e.key(kind(KeyKind::Enter)).unwrap().commit, word);
        }
        let learned = |e: &Engine, w: &str| e.learner().records().iter().filter(|x| x.reading == v.reading && x.word == w).count();
        // (Picking the word the display already shows teaches nothing, so only the other word's record is required.)
        let (n_less, n_all) = (learned(&e, &v.less), e.learner().records().len());
        assert!(n_less > 0, "{more}: the pick of the less-typed spelling was learned");
        let o = select_variant_word(&mut e, &v, &v.less);
        assert_eq!(o.candidates[o.selected.unwrap()], v.less);
        assert!(e.key(cmd_bs()).unwrap().handled);
        assert_eq!(learned(&e, &v.less), 0, "{more}: the highlighted word's record is gone");
        assert_eq!(e.learner().records().len(), n_all - n_less, "{more}: no other record went with it");
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------- the abbreviation mix (docs/spec/prediction.md §6) ----------

/// The mixed list of every R3 cut of the unfinished `symbols` after `left` (docs/spec/prediction.md §6, cli/src/main.rs `abbr_mix`), computed from the
/// engine's own index, model and scoring: one unlimited `predict` per cut, the best entry of a word (a successor beats a non-successor, then the
/// higher score; the earlier cut keeps a tie), then the order of `tiered`. `successors_first` false drops the successor tier from the final order,
/// which is what the mutation of the engine's sort key would do.
fn abbr_mix_oracle(e: &Engine, left: &str, symbols: &str, successors_first: bool) -> Vec<String> {
    use core::predict::abbr_cuts;
    let chars: Vec<char> = symbols.chars().collect();
    e.with_predict_parts(|idx, lm, cfg| {
        let (cuts, _) = abbr_cuts(&chars, 0, ABBR_MAX_UNITS, MAX_SYLLABLES, |c| idx.has_toneless_syllable(c));
        let key = context_key(left);
        let v = history(if key == "^" { "" } else { &key }, lm);
        let mut best: Vec<(String, f64, bool, Vec<String>)> = Vec::new();
        for cut in &cuts {
            let units: Vec<Unit> = cut.iter().map(|c| Unit { chars: c.chars().collect(), done: false, tone: None }).collect();
            let mode = if units.len() > 1 { Mode::PA } else { Mode::P };
            for c in predict(idx, lm, cfg, v, &units, mode, usize::MAX) {
                match best.iter_mut().find(|b| b.0 == c.0) {
                    Some(b) if (c.2 && !b.2) || (c.2 == b.2 && c.1 > b.1) => *b = c,
                    Some(_) => {}
                    None => best.push(c),
                }
            }
        }
        best.sort_by(|a, b| {
            (if successors_first { b.2.cmp(&a.2) } else { std::cmp::Ordering::Equal })
                .then(b.1.partial_cmp(&a.1).unwrap())
                .then_with(|| a.0.chars().count().cmp(&b.0.chars().count()))
                .then_with(|| a.3.join("-").cmp(&b.3.join("-")))
                .then_with(|| a.0.cmp(&b.0))
        });
        best.into_iter().map(|b| b.0).take(9).collect()
    })
    .expect("the engine has a model")
}

/// How many R3 cuts the unfinished `symbols` have (a mix needs two or more; with one the engine takes the plain start query).
fn abbr_cut_count(e: &Engine, symbols: &str) -> usize {
    let chars: Vec<char> = symbols.chars().collect();
    e.with_predict_parts(|idx, _, _| core::predict::abbr_cuts(&chars, 0, ABBR_MAX_UNITS, MAX_SYLLABLES, |c| idx.has_toneless_syllable(c)).0.len()).unwrap()
}

/// docs/spec/prediction.md §6: in the mixed row a successor of the word before the cursor comes before a non-successor with a higher score.
/// Each input is one where the row differs when the tier is dropped, in the unlimited lists (asserted below) and in the row the engine builds from nine
/// words per cut (measured with the sort key of `recompute_pred` replaced by `Equal`: both inputs then fail the last assertion).
#[test]
fn abbreviation_mix_puts_successors_before_higher_scored_words() {
    for (left, symbols) in [("覺得", "ㄇㄣ"), ("應該", "ㄇㄣ")] {
        let mut e = abbr_engine(left);
        let got = row(&typ(&mut e, &[], symbols));
        assert!(abbr_cut_count(&e, symbols) >= 2, "{left}|{symbols}: needs the mix");
        let (with, without) = (abbr_mix_oracle(&e, left, symbols, true), abbr_mix_oracle(&e, left, symbols, false));
        assert_ne!(with, without, "{left}|{symbols}: the successor tier must change this row");
        assert_eq!(got, with, "{left}|{symbols}: successors first (without the tier: {without:?})");
    }
}

/// docs/spec/english-mixed.md §8 with the abbreviation composer on: behind an English word (the text before the composition ends with one) the row
/// is the table's followers of that word (`predict_english`), not the mix of the cuts. 書/輸 are the table's, and the mix has 說 first.
#[test]
fn abbreviation_behind_an_english_word_gives_the_english_follower_row() {
    use core::english_next::EnglishTable;
    let table = Arc::new(EnglishTable::parse("E\tjoe\t400\nW\tjoe\t輸\t90\nW\tjoe\t書\t60\nW\tjoe\t輸入\t50\nW\tjoe\t什麼\t5\n").unwrap());
    let make = |left: &str| {
        let mut e = abbr_engine("");
        e.set_english_next(Some(table.clone()));
        e.set_left_context(left);
        e
    };
    for (left, symbols, units) in [("我說Joe", "ㄕㄨ", &["ㄕㄨ"][..]), ("Joe", "ㄕㄨ", &["ㄕㄨ"]), ("我說joe ", "ㄕㄨㄖ", &["ㄕㄨ", "ㄖ"])] {
        let mut e = make(left);
        let got = row(&typ(&mut e, &[], symbols));
        assert!(abbr_cut_count(&e, symbols) >= 2, "{left}|{symbols}: needs the mix");
        let english: Vec<String> = e
            .with_predict_parts(|idx, lm, cfg| {
                let words = idx.digit_words(&table.all_words());
                let key = context_key(left);
                let v = history(if key == "^" { "" } else { &key }, lm);
                let u: Vec<Unit> = units.iter().map(|c| Unit { chars: c.chars().collect(), done: false, tone: None }).collect();
                let mode = if u.len() > 1 { Mode::PA } else { Mode::P };
                core::predict::predict_english(idx, lm, table.get("joe").unwrap(), &words, cfg, v, &u, mode, 9).into_iter().map(|x| x.0).collect()
            })
            .unwrap();
        let mix = abbr_mix_oracle(&e, left, symbols, true);
        assert_ne!(english, mix, "{left}|{symbols}: the English row must differ from the mix");
        assert_eq!(got, english, "{left}|{symbols}: the English follower row (the mix is {mix:?})");
    }
    // The same engine without an English word before the composition mixes the cuts as usual.
    let mut e = make("我說");
    let got = row(&typ(&mut e, &[], "ㄕㄨ"));
    assert_eq!(got, abbr_mix_oracle(&e, "我說", "ㄕㄨ", true));
}

/// Raw-key display: the active span of an unfinished syllable covers the raw keys shown, also with the row listed in the window (Down).
#[test]
fn review_regression_raw_preedit_active_span_covers_the_raw_keys() {
    let mut e = engine();
    e.set_english(true).unwrap();
    e.set_english_overwrite(false).unwrap();
    e.set_english_raw_preedit(true).unwrap();
    let o = send(&mut e, "eke".chars().map(|c| Key::ch(c, 0)).collect());
    assert!(o.preedit == "eke" && o.cursor_utf16 == 3);
    assert!((o.active_span_utf16_start, o.active_span_utf16_len) == (0, 3), "{:?}", (o.active_span_utf16_start, o.active_span_utf16_len));
    let o = e.key(kind(KeyKind::Down)).unwrap();
    assert!(o.preedit == "eke" && o.selected.is_some(), "premise: Down lists the row over the raw keys");
    assert!((o.active_span_utf16_start, o.active_span_utf16_len) == (0, 3), "{:?}", (o.active_span_utf16_start, o.active_span_utf16_len));
}

// ---------- the small model's order (docs/spec/prediction.md §3.3 step 8) ----------

/// The test engine with the shipped small model loaded, the semantic correction `rerank` (on in the App by default) and the background mode `async_on`
/// with the model's order (`set_pred_model`; both on in the macOS shell when its `predictionModel` preference is, §12.2).
fn model_engine(rerank: bool, async_on: bool) -> Engine {
    let mut e = engine();
    e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
    e.set_rerank(rerank).unwrap();
    e.set_pred_async(async_on);
    e.set_pred_model(async_on);
    e
}

/// The output once the key's job (if any) is taken, run and applied, its row put in as `Engine::key` puts one (§12.1).
fn settle(e: &mut Engine, mut o: Output) -> Output {
    if let Some(job) = e.take_pred_job() {
        if let Some(done) = e.apply_pred_job(job.run()).unwrap() {
            (o.candidates, o.selected, o.total, o.vertical) = (done.candidates, done.selected, done.total, done.vertical);
        }
    }
    o
}

#[test]
fn the_small_model_orders_the_row_in_the_background_mode_with_the_correction_on() {
    let (_, plain) = build("我想喝一杯", &[], "ㄋ");
    let plain = row(&plain);
    let (_, sync_on) = build_in(model_engine(true, false), "我想喝一杯", &[], "ㄋ");
    assert_eq!(row(&sync_on), plain, "the synchronous mode never runs the model on the row");
    let (mut e, o) = build_in(model_engine(false, true), "我想喝一杯", &[], "ㄋ");
    assert_eq!(row(&settle(&mut e, o)), plain, "correction off: the row of step 7");
    let mut model_off = model_engine(true, true);
    model_off.set_pred_model(false);
    let (mut e, o) = build_in(model_off, "我想喝一杯", &[], "ㄋ");
    assert_eq!(row(&settle(&mut e, o)), plain, "the background mode without set_pred_model (the Windows and Linux hosts): the row of step 7");
    let mut demote_off = model_engine(true, true);
    demote_off.set_demote(false).unwrap();
    let (mut e, o) = build_in(demote_off, "我想喝一杯", &[], "ㄋ");
    assert_eq!(row(&settle(&mut e, o)), plain, "set_demote(false) stops the rerank jobs, and the model's order with them: the row of step 7");
    let (mut e, o) = build_in(model_engine(true, true), "我想喝一杯", &[], "ㄋ");
    let on = row(&settle(&mut e, o));
    let sorted = |v: &[String]| {
        let mut v = v.to_vec();
        v.sort();
        v
    };
    assert_eq!(sorted(&on), sorted(&plain), "the same items; only the order changes");
    assert_ne!(on, plain, "the model reorders this row: {plain:?}");
    // On the 通語 SJ-LM-7-9.7M files step 7 gives [你, 那, 拿, 牛奶, 奶茶, ...]; after 一杯 the model puts the drinks in front of the function words.
    let at = |w: &str| on.iter().position(|x| x == w).unwrap_or_else(|| panic!("{w} not in {on:?}"));
    for drink in ["牛奶", "奶茶"] {
        for other in ["你", "能", "呢"] {
            assert!(at(drink) < at(other), "{drink} before {other}: {on:?}");
        }
    }
    // A key that reads an owed row computes it itself (§12.4) on the thread that handles keys, so without the model: the row of step 7.
    let (mut e, _) = build_in(model_engine(true, true), "我想喝一杯", &[], "ㄋ");
    drop(e.take_pred_job());
    let before = e.pred_catch_ups();
    let entered = e.key(kind(KeyKind::Tab)).unwrap();
    assert_eq!(e.pred_catch_ups(), before + 1, "premise: Tab computed the owed row itself");
    assert_eq!(row(&entered), plain, "the caught-up row is step 7's: the model never runs on the key path");
}

/// §3.3 step 8 reads the left text the rerank jobs read (`left_full` for a model declaring a left length), not the 2 characters of `left`: the row is
/// ordered by the model's log10 P per character under `key_for_pred` of the whole left text.
#[test]
fn the_small_model_reads_the_whole_left_text() {
    let left = "我想喝一杯";
    let (_, plain) = build(left, &[], "ㄋ");
    let plain = row(&plain);
    let (mut e, o) = build_in(model_engine(true, true), left, &[], "ㄋ");
    let on = row(&settle(&mut e, o));
    let tl = core::tinylm::TinyLm::load(&root().join("data/lm/tinylm.sjtl")).unwrap();
    assert!(tl.left_len().is_some(), "premise: the shipped model declares a left length");
    let n = plain.iter().map(|w| w.chars().count()).max().unwrap();
    let words: Vec<&str> = plain.iter().map(String::as_str).collect();
    let ll = tl.ll_pred(&words, &tl.key_for_pred(left, n)).expect("the row scratch is free").unwrap();
    let mut want: Vec<(f64, &String)> = ll.iter().zip(&plain).map(|(v, w)| (v / w.chars().count() as f64, w)).collect();
    want.sort_by(|a, b| b.0.total_cmp(&a.0));
    assert_eq!(on, want.into_iter().map(|(_, w)| w.clone()).collect::<Vec<_>>());
}

/// docs/spec/english-mixed.md §7.6: the row behind a digit is the digit context's, which the model has no Han context for. The job leaves the row as
/// step 7 made it (a digit-context query never runs the model, whatever the text before the start holds).
#[test]
fn the_small_model_leaves_the_row_behind_a_digit_alone() {
    // English mixing on with the digit table: the digit keys open a digit run (as core/tests/engine_digits.rs types them).
    let digits_on = |async_on: bool| {
        let mut e = model_engine(true, async_on);
        e.set_digit_table(Some(digit_table()));
        e.set_english(true).unwrap();
        e.set_left_context("下午");
        e
    };
    let mut s = digits_on(false);
    let so = s.key(digit(3)).unwrap();
    assert!(row(&so).len() >= 2 && row(&so).contains(&"點".to_string()), "premise: the digit row: {:?}", row(&so));
    let mut a = digits_on(true);
    let o = a.key(digit(3)).unwrap();
    let r = a.take_pred_job().expect("premise: a job is planned").run();
    assert!(!r.model_scored(), "no model behind a digit");
    let done = a.apply_pred_job(r).unwrap().expect("the job's row");
    assert_eq!(row(&done), row(&so), "the row of step 7: {:?}", row(&o));
}

/// §12.3: a job the engine has planned a newer row since skips the model (its result would be dropped anyway).
#[test]
fn a_stale_job_skips_the_small_model() {
    let mut e = model_engine(true, true);
    e.set_left_context("我想喝一杯");
    typ(&mut e, &[], "ㄋ");
    let old = e.take_pred_job().expect("premise: a job");
    typ(&mut e, &[], "ㄞ");
    let new = e.take_pred_job().expect("premise: a newer job");
    assert!(!old.run().model_scored(), "the stale job skips the model");
    assert!(new.run().model_scored(), "the live job runs it");
}

#[test]
fn a_learned_item_stays_in_front_of_the_model_order() {
    let mut e = model_engine(true, true);
    e.set_learning(true);
    e.set_left_context("我想喝一杯");
    let o = typ(&mut e, &[], "ㄋ");
    let base = row(&settle(&mut e, o));
    let pick = base.last().unwrap().clone();
    assert_ne!(base[0], pick, "precondition: {base:?}");
    enter_on(&mut e, &pick);
    e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, pick);
    e.set_left_context("我想喝一杯");
    let o = typ(&mut e, &[], "ㄋ");
    let again = row(&settle(&mut e, o));
    let mut want = vec![pick.clone()];
    want.extend(base.iter().filter(|w| **w != pick).cloned());
    assert_eq!(again, want, "the learned item first, the others in the model's order");
    // The job above ran steps 2 to 7 itself with the plan's weights and scored only the row's unlearned items; without the record scan it has no
    // weights and scores every item it was offered: the same row.
    let _ = e.set_scan_gate(false);
    e.set_left_context("我想喝一杯");
    let o = typ(&mut e, &[], "ㄋ");
    assert_eq!(row(&settle(&mut e, o)), want, "no weights in the job (scan_gate off): the same row");
}

// ---------- PRED-CHAIN-2: zero-key continuation prediction after apply_pred_at (docs/spec/prediction.md §3.4) ----------

fn layout_engine(layout: Layout) -> Engine {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), layout);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_today(Some(DAY));
    e
}

fn layout_pend_keys(layout: Layout, chars: &str) -> Vec<Key> {
    chars.chars().map(|c| Key::ch(layout.key_of_symbol(c).expect("symbol has a key"), 0)).collect()
}

#[test]
fn pred_chain_multistep_keyboard_and_mouse_standard_and_eten() {
    for layout in [Layout::Standard, Layout::Eten] {
        // Keyboard multi-step: Tab -> Enter, Tab -> Enter, Tab -> digit 2.
        let mut ek = layout_engine(layout);
        ek.set_left_context("我想");
        let o0 = send(&mut ek, layout_pend_keys(layout, "ㄇㄧㄥ"));
        assert_passive(&o0);
        let idx_ming = row(&o0).iter().position(|w| w == "明天").expect("明天 in initial row");
        ek.key(kind(KeyKind::Tab)).unwrap();
        let o1 = ek.key(digit(idx_ming + 1)).unwrap();
        assert_eq!(o1.preedit, "明天");
        assert_passive(&o1);
        let r1 = row(&o1);
        assert!(r1.len() >= 2, "chain row after 明天: {r1:?}");

        ek.key(kind(KeyKind::Tab)).unwrap();
        let o2 = ek.key(kind(KeyKind::Enter)).unwrap();
        assert_eq!(o2.preedit, format!("明天{}", r1[0]));
        assert_passive(&o2);
        let r2 = row(&o2);
        assert!(r2.len() >= 2, "2nd chain row: {r2:?}");

        ek.key(kind(KeyKind::Tab)).unwrap();
        let o3 = ek.key(digit(2)).unwrap();
        assert_eq!(o3.preedit, format!("明天{}{}", r1[0], r2[1]));
        assert_passive(&o3);

        // Mouse pick multi-step must be bit-for-bit equivalent to keyboard.
        let mut em = layout_engine(layout);
        em.set_left_context("我想");
        send(&mut em, layout_pend_keys(layout, "ㄇㄧㄥ"));
        let m1 = em.pick(idx_ming).unwrap().unwrap();
        assert_eq!((m1.preedit.as_str(), row(&m1), m1.selected), (o1.preedit.as_str(), r1.clone(), None));
        let m2 = em.pick(0).unwrap().unwrap();
        assert_eq!((m2.preedit.as_str(), row(&m2), m2.selected), (o2.preedit.as_str(), r2.clone(), None));
        let m3 = em.pick(1).unwrap().unwrap();
        assert_eq!((m3.preedit.as_str(), row(&m3), m3.selected), (o3.preedit.as_str(), row(&o3), None));
    }

    // Non-interference: Enter commits, Zhuyin key clears chain & starts syllable, Backspace clears chain & deletes syllable, Esc clears all.
    let start_chain = || {
        let mut e = engine();
        e.set_left_context("我想");
        typ(&mut e, &[], "ㄇㄧㄥ");
        let o = pick_word(&mut e, "明天");
        assert_passive(&o);
        e
    };
    let mut e = start_chain();
    let oc = e.key(kind(KeyKind::Enter)).unwrap();
    assert_eq!(oc.commit, "明天");
    assert!(oc.preedit.is_empty());
    assert_no_row(&oc);

    let mut e = start_chain();
    let oz = send(&mut e, pend_keys("ㄗ"));
    assert_eq!(oz.preedit, "明天ㄗ");
    assert_eq!(oz.selected, None);
    let expected_zy = {
        let mut e2 = engine();
        e2.set_left_context("我想");
        typ(&mut e2, &["ㄇㄧㄥˊ", "ㄊㄧㄢ"], "ㄗ");
        e2.key(kind(KeyKind::Tab)).unwrap().candidates
    };
    assert_eq!(row(&oz), expected_zy, "typing Zhuyin after chain must exit chain mode and query normal prediction");

    let mut e = start_chain();
    let ob = e.key(kind(KeyKind::Backspace)).unwrap();
    assert_eq!(ob.preedit, "明");
    assert_no_row(&ob);

    let mut e = start_chain();
    let oe = e.key(kind(KeyKind::Esc)).unwrap();
    assert_eq!(oe.preedit, "");
    assert_no_row(&oe);
    assert!(e.pick(0).unwrap().is_none());
}

#[test]
fn pred_chain_slot_structure_demote_and_low_tot_guard() {
    // 1. Verify hybrid_next_first slot structure on "明天":
    //    Next items come first (at least 6 when available), trailing Long extensions from prev_start (start < cursor) at tail <= 3, total <= 9, all unique.
    let mut e = engine();
    typ(&mut e, &[], "ㄇㄧㄥ");
    let o = pick_word(&mut e, "明天");
    assert_passive(&o);
    let r = row(&o);
    assert!(r.len() <= PREDICT_MAX && !r.is_empty());
    let uniq: std::collections::HashSet<&str> = r.iter().map(String::as_str).collect();
    assert_eq!(uniq.len(), r.len(), "no duplicates in chain row: {r:?}");
    let ext_count = r.iter().filter(|w| w.starts_with("明天") && w.as_str() != "明天").count();
    assert!(ext_count <= 3, "at most 3 trailing Long extensions: {r:?}");
    if ext_count > 0 {
        // Extensions appear at the tail after at least 6 Next items (or all Next items if fewer).
        let first_ext = r.iter().position(|w| w.starts_with("明天") && w.as_str() != "明天").unwrap();
        assert!(first_ext >= 6 || r.len() < PREDICT_MAX, "Next items occupy first 6 slots before tail extensions: {r:?}");
        assert!(r[first_ext..].iter().all(|w| w.starts_with("明天")), "tail extensions stay grouped at the tail: {r:?}");
    }

    // 2. When there are no Long extensions, Next fills all 9 slots.
    let s = shared();
    let probe_word = ["沒辦法", "怎麼辦", "差不多", "不好意思", "為什麼", "不知道", "不可能", "沒有人", "謝謝你", "對不起", "輸入法", "電腦"]
        .into_iter()
        .find(|w| {
            let Some((syls, _)) = s.lex.word_info(w) else { return false };
            if s.lm.successor_ids(w).len() < 9 {
                return false;
            }
            let mut probe_e = engine();
            let refs: Vec<&str> = syls[..syls.len() - 1].iter().map(String::as_str).collect();
            let o = typ(&mut probe_e, &refs, &syls.last().unwrap().chars().take(1).collect::<String>());
            if !row(&o).iter().any(|x| x == *w) {
                return false;
            }
            let o_after = pick_word(&mut probe_e, w);
            let r = row(&o_after);
            r.len() == 9 && r.iter().all(|x| !x.starts_with(*w))
        })
        .expect("at least one probe word with 0 Long extensions, >= 9 Next successors, and reachable in row");
    let mut e = engine();
    let (syls, _) = s.lex.word_info(probe_word).unwrap();
    let refs: Vec<&str> = syls[..syls.len() - 1].iter().map(String::as_str).collect();
    typ(&mut e, &refs, &syls.last().unwrap().chars().take(1).collect::<String>());
    let o = pick_word(&mut e, probe_word);
    let r = row(&o);
    assert_eq!(r.len(), 9, "without Long extensions, Next must fill all 9 slots for {probe_word}: {r:?}");
    assert!(r.iter().all(|x| !x.starts_with(probe_word)), "all 9 items are Next successors: {r:?}");

    // 3. Low-count context (PlainCtx.tot < 10.0) returns no Next noise,
    //    and 4. Demote penalty subtracts full delta when demote=true and 0.0 when demote=false.
    let lex_tiny = Arc::new(Lexicon::parse("ㄧˇ 乙 -1.0\nㄅㄧㄥˇ 丙 -1.2\nㄐㄧㄚˇ 甲 -1.0\n").unwrap());
    let mut lm_bytes = b"SJLM0001".to_vec();
    // Tiny LM: vocab <s> (0), </s> (1), 丙 (2), 乙 (3), 甲 (4) in UTF-8 order; tot(甲)=2 < 10.0
    lm_bytes.extend(5u32.to_le_bytes()); // V
    lm_bytes.extend(20u64.to_le_bytes()); // N
    lm_bytes.extend(4u64.to_le_bytes()); // eos_cnt
    lm_bytes.extend(0.75f64.to_le_bytes()); // d
    for w in ["<s>", "</s>", "丙", "乙", "甲"] {
        lm_bytes.extend((w.len() as u16).to_le_bytes());
        lm_bytes.extend(w.as_bytes());
    }
    for u in [0u64, 0, 4, 4, 6] {
        lm_bytes.extend(u.to_le_bytes());
    }
    lm_bytes.extend(2u32.to_le_bytes()); // C
    for c in [0u32, 4] {
        lm_bytes.extend(c.to_le_bytes());
    }
    for t in [5u64, 2] {
        lm_bytes.extend(t.to_le_bytes());
    }
    for o in [0u32, 1, 2] {
        lm_bytes.extend(o.to_le_bytes());
    }
    lm_bytes.extend(2u32.to_le_bytes()); // E
    for n in [4u32, 3] {
        lm_bytes.extend(n.to_le_bytes());
    }
    for c in [2u32, 2] {
        lm_bytes.extend(c.to_le_bytes());
    }
    let lm_tiny = Arc::new(Lm::parse(&lm_bytes).unwrap());
    let capped_tiny = Arc::new(CappedLexicon::new(lex_tiny.clone(), "", &lm_tiny, None).unwrap());
    let mut e_tiny = Engine::with_lexicon(lex_tiny.clone(), Layout::Standard);
    e_tiny.set_lm(lm_tiny, capped_tiny);
    let o_tiny = typ(&mut e_tiny, &[], "ㄐ");
    assert!(row(&o_tiny).contains(&"甲".to_string()));
    let o_after = pick_word(&mut e_tiny, "甲");
    assert_no_row(&o_after);

    // Same tiny vocab with tot(甲) = 20 >= 10.0 and Demote on 乙 (delta = 3.0):
    // demote=true ranks 丙 before 乙; demote=false ranks 乙 before 丙.
    let mut lm_dem = b"SJLM0001".to_vec();
    lm_dem.extend(5u32.to_le_bytes()); // V
    lm_dem.extend(40u64.to_le_bytes()); // N
    lm_dem.extend(4u64.to_le_bytes()); // eos_cnt
    lm_dem.extend(0.75f64.to_le_bytes()); // d
    for w in ["<s>", "</s>", "丙", "乙", "甲"] {
        lm_dem.extend((w.len() as u16).to_le_bytes());
        lm_dem.extend(w.as_bytes());
    }
    for u in [0u64, 0, 10, 10, 20] {
        lm_dem.extend(u.to_le_bytes());
    }
    lm_dem.extend(2u32.to_le_bytes()); // C
    for c in [0u32, 4] {
        lm_dem.extend(c.to_le_bytes());
    }
    for t in [5u64, 20] {
        lm_dem.extend(t.to_le_bytes());
    }
    for o in [0u32, 1, 3] {
        lm_dem.extend(o.to_le_bytes());
    }
    lm_dem.extend(3u32.to_le_bytes()); // E
    for n in [4u32, 2, 3] {
        lm_dem.extend(n.to_le_bytes());
    }
    for c in [2u32, 10, 10] {
        lm_dem.extend(c.to_le_bytes());
    }
    let lm_dem = Arc::new(Lm::parse(&lm_dem).unwrap());
    let dem = core::lm::Demote::parse("*\t乙\t3.0\treading\ttest\n").unwrap();
    let capped_dem = Arc::new(CappedLexicon::new(lex_tiny.clone(), "", &lm_dem, Some(&dem)).unwrap());
    let mut e_on = Engine::with_lexicon(lex_tiny.clone(), Layout::Standard);
    e_on.set_lm(lm_dem.clone(), capped_dem.clone());
    e_on.set_demote(true).unwrap();
    typ(&mut e_on, &[], "ㄐ");
    let r_on = row(&pick_word(&mut e_on, "甲"));
    assert_eq!(r_on, vec!["丙", "乙"], "demote=true subtracts delta=3.0 from 乙: {r_on:?}");

    let mut e_off = Engine::with_lexicon(lex_tiny, Layout::Standard);
    e_off.set_lm(lm_dem, capped_dem);
    e_off.set_demote(false).unwrap();
    typ(&mut e_off, &[], "ㄐ");
    let r_off = row(&pick_word(&mut e_off, "甲"));
    assert_eq!(r_off, vec!["乙", "丙"], "demote=false subtracts 0.0 from 乙: {r_off:?}");
}

#[test]
fn pred_chain_down_and_space_open_clean_homophone_window() {
    // Test across key_scheme 0, 1, 2 and candidate_forward false/true.
    for (scheme, cand_fwd, open_keys) in [
        (0u32, false, vec![KeyKind::Down, KeyKind::Space]),
        (0u32, true, vec![KeyKind::Down, KeyKind::Space]),
        (1u32, false, vec![KeyKind::Down]),
        (2u32, false, vec![KeyKind::Down, KeyKind::Space]),
        (2u32, true, vec![KeyKind::Down, KeyKind::Space]),
    ] {
        for open_key in open_keys {
            // 1. Passive chain row -> Down/Space opens homophone window for 明天 (NO p.start == cursor Next items, NO tail Long extension jumping to slot 0).
            let mut e = engine();
            e.set_key_scheme(scheme).unwrap();
            e.set_candidate_forward(cand_fwd).unwrap();
            typ(&mut e, &[], "ㄇㄧㄥ");
            let o = pick_word(&mut e, "明天");
            assert_passive(&o);
            let chain_items = row(&o);
            assert!(chain_items.iter().any(|w| w.starts_with("明天") && w != "明天"), "premise: chain row has tail Long extension: {chain_items:?}");

            let w = e.key(kind(open_key)).unwrap();
            assert!(w.selected.is_some(), "scheme {scheme} fwd {cand_fwd}: window must open");
            assert!(!w.candidates.is_empty());
            // None of the Next items (like 早上/有空/etc., which are not homophones of ㄇㄧㄥˊ ㄊㄧㄢ) may leak into the window,
            // and the first item must be a 2-char homophone of 明天 (not a 3+ char tail extension!).
            let next_only: Vec<&String> = chain_items.iter().filter(|x| !x.starts_with("明天")).collect();
            for nw in &next_only {
                assert!(!w.candidates.contains(nw), "scheme {scheme}: zero-key Next item {nw:?} leaked into homophone window: {:?}", w.candidates);
            }
            let expected_len = if scheme == 1 || cand_fwd { 1 } else { 2 };
            assert_eq!(w.candidates[0].chars().count(), expected_len, "slot 0 must be homophone of 明天 (not tail extension): {:?}", w.candidates);
            assert!(!w.candidates[0].starts_with("明天") || w.candidates[0] == "明天", "slot 0 must not be a tail extension: {:?}", w.candidates);

            // Selecting slot 0 or 1 replaces 明天 (or 天 under forward/ms anchor) with a homophone, never inserting a next word.
            let picked_hom = w.candidates[0].clone();
            let after_enter = e.key(kind(KeyKind::Enter)).unwrap();
            let want_preedit = if scheme == 1 || cand_fwd { format!("明{picked_hom}") } else { picked_hom };
            assert_eq!(after_enter.preedit, want_preedit);

            // 2. Entered horizontal chain row (Tab) -> Down/Space exits and opens the exact same clean homophone window.
            let mut e2 = engine();
            e2.set_key_scheme(scheme).unwrap();
            e2.set_candidate_forward(cand_fwd).unwrap();
            typ(&mut e2, &[], "ㄇㄧㄥ");
            pick_word(&mut e2, "明天");
            if scheme != 1 {
                let tab_o = e2.key(kind(KeyKind::Tab)).unwrap();
                assert_eq!(tab_o.selected, Some(0));
                let w2 = e2.key(kind(open_key)).unwrap();
                assert_eq!(w2.candidates, w.candidates, "entered chain row Down/Space must match passive Down/Space");
            }
        }
    }

    // Confirm S1 unfinished syllable Down window and English CORE-ISSUE445 Down window are unaffected.
    let mut e_s1 = engine();
    let o_s1 = typ(&mut e_s1, &[], "ㄋ");
    assert_passive(&o_s1);
    let w_s1 = e_s1.key(kind(KeyKind::Down)).unwrap();
    assert_eq!(w_s1.candidates, o_s1.candidates, "S1 unfinished syllable Down window must still list prediction row");

    let mut e_en = engine();
    e_en.set_english(true).unwrap();
    let o_en = send(&mut e_en, "Api".chars().map(|c| Key::ch(c, if c.is_ascii_uppercase() { MOD_SHIFT } else { 0 })).collect());
    assert!(o_en.english_run_utf16_len > 0);
    let w_en = e_en.key(kind(KeyKind::Down)).unwrap();
    assert!(w_en.selected.is_some() && !w_en.candidates.is_empty(), "English run Down window unaffected");

    // Confirm PCall::Digits Down window is unaffected.
    let mut e_dig = engine();
    e_dig.set_digit_table(Some(digit_table()));
    e_dig.set_english(true).unwrap();
    e_dig.set_left_context("下午");
    e_dig.key(digit(3)).unwrap();
    let w_dig = e_dig.key(kind(KeyKind::Down)).unwrap();
    assert!(w_dig.selected.is_some() && w_dig.candidates.contains(&"點".to_string()), "Digits Down window unaffected: {:?}", w_dig.candidates);
}

#[test]
fn pred_chain_clear_and_noop_boundaries() {
    let setup_chain = || {
        let mut e = engine();
        e.set_left_context("我想");
        typ(&mut e, &[], "ㄇㄧㄥ");
        let o = pick_word(&mut e, "明天");
        assert_passive(&o);
        (e, o)
    };

    // 1. Clearing entry points must clear pred_chain so set_candidate_length_cap / set_prediction(true) cannot resurrect chain row.
    // Option+Backspace (Rule 1w)
    let (mut e, _) = setup_chain();
    e.key(Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_OPTION }).unwrap();
    assert_no_row(&e.set_candidate_length_cap(true).unwrap());

    // Option+, (Rule 1o)
    let (mut e, _) = setup_chain();
    let o = e.key(Key::ch(',', MOD_OPTION)).unwrap();
    assert_eq!(o.preedit, "明天，");
    assert_no_row(&e.set_candidate_length_cap(true).unwrap());

    // Ctrl+, (key_scheme 1 Rule 1m)
    let (mut e, _) = setup_chain();
    e.set_key_scheme(1).unwrap();
    let o = e.key(Key::ch(',', MOD_CONTROL)).unwrap();
    assert_eq!(o.preedit, "明天，");
    assert_no_row(&e.set_candidate_length_cap(true).unwrap());

    // set_demote(false): clears row and pred_chain; subsequent set_candidate_length_cap recomputes normal Long row (only 明天* extensions, NO Next items).
    let (mut e, _) = setup_chain();
    assert_no_row(&e.set_demote(false).unwrap());
    let o_cap = e.set_candidate_length_cap(true).unwrap();
    assert!(o_cap.candidates.iter().all(|w| w.starts_with("明天")), "set_demote cleared pred_chain (no Next items): {:?}", o_cap.candidates);

    // set_rerank(true): clears row and pred_chain; subsequent set_candidate_length_cap has NO Next items.
    let (mut e, _) = setup_chain();
    assert_no_row(&e.set_rerank(true).unwrap());
    let o_cap = e.set_candidate_length_cap(true).unwrap();
    assert!(o_cap.candidates.iter().all(|w| w.starts_with("明天")), "set_rerank cleared pred_chain (no Next items): {:?}", o_cap.candidates);

    // set_prediction(false) -> set_prediction(true) must NOT resurrect chain Next items.
    let (mut e, _) = setup_chain();
    assert_no_row(&e.set_prediction(false).unwrap());
    let o_on = e.set_prediction(true).unwrap();
    assert!(o_on.candidates.iter().all(|w| w.starts_with("明天")), "set_prediction(false) cleared pred_chain (no Next items): {:?}", o_on.candidates);

    // 2. No-op / passthrough keys preserve pred_chain and keep Down/Space homophone protection working.
    let (mut e, o0) = setup_chain();
    let r0 = row(&o0);
    for noop_key in [
        kind(KeyKind::Right),
        kind(KeyKind::End),
        kind(KeyKind::Up),
        Key::ch('c', MOD_COMMAND),
    ] {
        let o = e.key(noop_key).unwrap();
        assert_eq!(row(&o), r0, "no-op key must preserve chain row");
    }
    let w = e.key(kind(KeyKind::Down)).unwrap();
    assert_eq!(w.candidates[0].chars().count(), 2, "after no-op keys, Down must still open clean homophone window: {:?}", w.candidates);
}

#[test]
fn pred_chain_50k_last_char_from_next_and_cmd_backspace() {
    // 1. 50k learner + Level::LastChar injection of a word outside bigram Top-64 (sync & background model mode).
    let dir = tmp_dir("pred-chain-50k");
    let mut records = synthetic_records(core::learn::CAPACITY - 1);
    // Pick a rare multi-char word from the lexicon that is NOT in Top-64 after "把" (e.g. a 3-4 char word).
    let s = shared();
    let target_word = "一塌糊塗";
    let (target_rd, _) = s.lex.word_info(target_word).expect("一塌糊塗 in lexicon");
    let mut e_base = engine();
    e_base.set_left_context("肯");
    typ(&mut e_base, &[], "ㄅㄚ");
    let o_base = pick_word(&mut e_base, "把");
    assert!(!row(&o_base).contains(&target_word.to_string()), "premise: {target_word} not in unlearned chain row after 把");
    records.push(rec("管把", &target_rd, target_word));
    seed(&dir, &records);
    assert_eq!(records.len(), core::learn::CAPACITY);

    for use_model in [false, true] {
        let mut e = engine();
        e.learning_open(&dir).unwrap();
        e.set_learning(true);
        if use_model {
            e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
            e.set_rerank(true).unwrap();
            e.set_pred_async(true);
            e.set_pred_model(true);
        }
        e.set_left_context("肯");
        let o_init = typ(&mut e, &[], "ㄅㄚ");
        let o_init = if use_model { settle(&mut e, o_init) } else { o_init };
        let ba_idx = row(&o_init).iter().position(|w| w == "把").expect("把 in row");
        let o_chain = e.pick(ba_idx).unwrap().unwrap();
        let o_chain = if use_model { settle(&mut e, o_chain) } else { o_chain };
        assert_eq!(row(&o_chain).first().map(String::as_str), Some(target_word), "use_model={use_model}: Level::LastChar injected {target_word} to slot 0");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // 2. from_next multi-reading protection (bidirectional):
    // Reverse: Zhuyin prefix ㄔ -> Tab -> Enter picks multi-reading 長 (under 2-char Han context 非常) -> learned normally.
    let mut e_rev = engine();
    e_rev.set_learning(true);
    e_rev.set_left_context("非常");
    let o_rev = typ(&mut e_rev, &[], "ㄔ");
    assert!(row(&o_rev).contains(&"長".to_string()), "長 in ㄔ row: {:?}", row(&o_rev));
    pick_word(&mut e_rev, "長");
    e_rev.key(kind(KeyKind::Enter)).unwrap();
    assert!(e_rev.learner().records().iter().any(|r| r.word == "長"), "Zhuyin-prefix pick of multi-reading 長 must still be learned");

    // Forward: zero-key continuation pick of a multi-reading word suppresses learning, while single-reading continuation learns normally.
    let known_multi = ["長", "好", "會", "都", "要", "為", "看", "行", "中", "和", "著", "得", "過", "當", "還", "發", "只", "了"];
    let known_single = ["就", "是", "在", "他", "高"];
    let (mut multi_ctx, mut multi_pick) = (None, None);
    let (mut single_ctx, mut single_pick) = (None, None);
    for (left_ctx, syl_p, w_first) in [("我", "ㄇㄧㄥ", "明天"), ("我", "ㄈ", "非常"), ("他", "ㄒㄧ", "喜歡"), ("很", "ㄓ", "重要"), ("去", "ㄇ", "買"), ("我", "ㄧ", "一直"), ("我", "ㄐㄧㄣ", "今天")] {
        let mut e = engine();
        e.set_left_context(left_ctx);
        let o = typ(&mut e, &[], syl_p);
        if !row(&o).contains(&w_first.to_string()) {
            continue;
        }
        let oc = pick_word(&mut e, w_first);
        for w in row(&oc) {
            if w.starts_with(w_first) {
                continue; // only check PGroup::Next items (from_next == true)
            }
            if known_multi.contains(&w.as_str()) && multi_ctx.is_none() {
                multi_ctx = Some((left_ctx, syl_p, w_first));
                multi_pick = Some(w);
            } else if known_single.contains(&w.as_str()) && single_ctx.is_none() {
                single_ctx = Some((left_ctx, syl_p, w_first));
                single_pick = Some(w);
            }
        }
    }
    let (mc, mp) = (multi_ctx.expect("found multi-reading Next item"), multi_pick.unwrap());
    let mut e_fwd_m = engine();
    e_fwd_m.set_learning(true);
    e_fwd_m.set_left_context(mc.0);
    typ(&mut e_fwd_m, &[], mc.1);
    pick_word(&mut e_fwd_m, mc.2);
    pick_word(&mut e_fwd_m, &mp);
    e_fwd_m.key(kind(KeyKind::Enter)).unwrap();
    assert!(!e_fwd_m.learner().records().iter().any(|r| r.word == mp), "zero-key from_next pick of multi-reading {mp} must NOT be learned");

    let (sc, sp) = (single_ctx.expect("found single-reading Next item"), single_pick.unwrap());
    let mut e_fwd_s = engine();
    e_fwd_s.set_learning(true);
    e_fwd_s.set_left_context(sc.0);
    typ(&mut e_fwd_s, &[], sc.1);
    pick_word(&mut e_fwd_s, sc.2);
    pick_word(&mut e_fwd_s, &sp);
    e_fwd_s.key(kind(KeyKind::Enter)).unwrap();
    assert!(e_fwd_s.learner().records().iter().any(|r| r.word == sp), "zero-key from_next pick of single-reading {sp} MUST be learned");

    // 3. Sentence-start first pick + chained second pick keeps ^>$ for the first word and Han context for the second word.
    let mut e_sent = engine();
    e_sent.set_learning(true);
    typ(&mut e_sent, &[], sc.1);
    pick_word(&mut e_sent, sc.2);
    pick_word(&mut e_sent, &sp);
    e_sent.key(kind(KeyKind::Enter)).unwrap();
    let recs = e_sent.learner().records();
    assert!(recs.iter().any(|r| r.context == "^>$" && r.word == sc.2), "sentence-start word {} must stay ^>$: {:?}", sc.2, recs.iter().map(|r| (&r.context, &r.word)).collect::<Vec<_>>());
    assert!(recs.iter().any(|r| r.context == sc.2 && r.word == sp), "chained second word {sp} must record under {}", sc.2);

    // 4. Cmd+Backspace forget: passive passthrough vs entered forgets & recomputes chain row.
    let mut e_fg = engine();
    e_fg.set_learning(true);
    e_fg.set_left_context(sc.0);
    typ(&mut e_fg, &[], sc.1);
    pick_word(&mut e_fg, sc.2);
    pick_word(&mut e_fg, &sp);
    e_fg.key(kind(KeyKind::Enter)).unwrap();
    assert!(e_fg.learner().records().iter().any(|r| r.word == sp));

    e_fg.set_left_context(sc.0);
    typ(&mut e_fg, &[], sc.1);
    let oc = pick_word(&mut e_fg, sc.2);
    assert_eq!(row(&oc)[0], sp, "learned {sp} at slot 0");
    // Passive Cmd+Backspace passes through without forgetting.
    let op = e_fg.key(cmd_bs()).unwrap();
    assert!(!op.handled);
    assert!(e_fg.learner().records().iter().any(|r| r.word == sp));
    // Entered Cmd+Backspace forgets and recomputes chain row while staying entered.
    e_fg.key(kind(KeyKind::Tab)).unwrap();
    let of = e_fg.key(cmd_bs()).unwrap();
    assert!(of.handled && of.selected.is_some());
    assert!(!e_fg.learner().records().iter().any(|r| r.word == sp), "entered Cmd+Backspace must forget {sp}");
    assert!(!of.candidates.is_empty(), "recomputed chain row remains non-empty");
}

#[test]
fn pred_chain_limits_settings_and_non_goals() {
    // 1. MAX_SYLLABLES (128, every scheme) auto-commits and leaves NO chain row.
    for scheme in 0u32..3 {
        let mut e = engine();
        e.set_key_scheme(scheme).unwrap();
        let pad = vec!["ㄅㄚ"; 127];
        typ(&mut e, &pad, "");
        let o = typ(&mut e, &[], "ㄇㄧㄥ");
        let idx = row(&o).iter().position(|w| w.chars().count() == 1).expect("1-char word in row");
        let o_pick = e.pick(idx).unwrap().unwrap();
        assert!(!o_pick.commit.is_empty(), "scheme {scheme}: reaching 128 auto-commits");
        assert!(o_pick.preedit.is_empty());
        assert_no_row(&o_pick);
        assert!(e.pick(0).unwrap().is_none());
        assert!(!e.key(kind(KeyKind::Tab)).unwrap().handled);
    }

    // 2. A pick that goes past 31 units under scheme 1 sends nothing and has its chain row.
    let mut e = engine();
    e.set_key_scheme(1).unwrap();
    let pad = vec!["ㄅㄚ"; 31];
    typ(&mut e, &pad, "");
    let o = typ(&mut e, &[], "ㄇㄧㄥ");
    let idx = row(&o).iter().position(|w| w.chars().count() == 1).expect("1-char word in row");
    let o_pick = e.pick(idx).unwrap().unwrap();
    assert!(o_pick.commit.is_empty(), "scheme 1: nothing is sent at 32 units");
    assert_eq!(o_pick.preedit.chars().count(), 32);
    assert_passive(&o_pick);

    // 3. set_candidate_length_cap(true) must NOT wipe out PGroup::Next (units.len() == 0), while capping Long extensions.
    let mut e = engine();
    e.set_candidate_length_cap(true).unwrap();
    typ(&mut e, &["ㄇㄧㄥˊ"], "ㄊ");
    let o_cap = pick_word(&mut e, "明天");
    assert_passive(&o_cap);
    assert!(row(&o_cap).iter().any(|w| !w.starts_with("明天")), "Next items not wiped out by cand_len_cap: {:?}", row(&o_cap));
    assert!(row(&o_cap).iter().filter(|w| w.starts_with("明天") && w.as_str() != "明天").all(|w| w.chars().count() <= 2), "Long extensions capped at 2 chars");

    // 4. set_learning_read(false) hides learned items without deleting records.
    let mut e = engine();
    e.set_learning(true);
    e.set_left_context("我想");
    typ(&mut e, &[], "ㄇㄧㄥ");
    let o_base = pick_word(&mut e, "明天");
    let base_row = row(&o_base);
    let known_single = ["就", "是", "在", "你", "也", "來", "吃", "到", "看", "做", "買", "給", "找", "問", "早上", "下午", "晚上", "開會", "上班", "休息", "回家", "出門"];
    let pick_tail = base_row
        .iter()
        .rev()
        .find(|w| !w.starts_with("明天") && known_single.contains(&w.as_str()))
        .expect("single-reading Next candidate behind 明天")
        .clone();
    pick_word(&mut e, &pick_tail);
    e.key(kind(KeyKind::Enter)).unwrap();
    assert!(e.learner().records().iter().any(|r| r.word == pick_tail), "premise: single-reading {pick_tail} was learned");
    e.set_learning_read(false);
    e.set_left_context("我想");
    typ(&mut e, &[], "ㄇㄧㄥ");
    let o_hidden = pick_word(&mut e, "明天");
    assert_eq!(row(&o_hidden), base_row, "learning_read(false) hides learned boost in chain row");
    assert!(!e.learner().records().is_empty());

    // 5. apply_word_pred & apply_mixed_pred do NOT enter chain mode (both tested unconditionally).
    let mut e_en = engine();
    e_en.set_english(true).unwrap();
    assert!(e_en.set_mixed_words(&std::fs::read_to_string(root().join("data/lexicon/mixed-words.tsv")).unwrap()));
    // (a) apply_word_pred (English completion via built-in english-extra.txt: Chatg -> ChatGPT)
    let o_word = send(&mut e_en, "Chatg".chars().map(|c| Key::ch(c, if c.is_ascii_uppercase() { MOD_SHIFT } else { 0 })).collect());
    assert!(o_word.candidates.iter().any(|w| w == "ChatGPT"), "premise: Chatg has ChatGPT completion: {:?}", o_word.candidates);
    let o_picked_word = e_en.pick(0).unwrap().unwrap();
    assert_no_row(&o_picked_word);
    e_en.reset(ResetMode::Discard);
    // (b) apply_mixed_pred (English-Han mixed word)
    let o_mix = send(&mut e_en, vec![Key::ch('C', MOD_SHIFT), Key::ch('P', MOD_SHIFT)]);
    let cp_idx = o_mix.candidates.iter().position(|w| w == "CP值").expect("premise: CP has CP值 in run row");
    let o_picked_mix = e_en.pick(cp_idx).unwrap().unwrap();
    assert_no_row(&o_picked_mix);

    // 6. Layout::Flypy & Layout::Pinyin remain unaffected.
    let mut e_fl = layout_engine(Layout::Flypy);
    let ofl = send(&mut e_fl, "ming".chars().map(|c| Key::ch(c, 0)).collect());
    assert!(!ofl.candidates.is_empty(), "premise: Flypy has candidates for ming");
    let ofl_pick = e_fl.pick(0).unwrap().unwrap();
    assert!(
        ofl_pick.candidates.is_empty() || ofl_pick.selected.is_some(),
        "Flypy pick does not trigger Zhuyin passive chain row: candidates={:?} selected={:?}",
        ofl_pick.candidates,
        ofl_pick.selected
    );

    let mut e_py = layout_engine(Layout::Pinyin);
    e_py.key(Key::ch('n', 0)).unwrap();
    let opy = e_py.key(Key::ch('i', 0)).unwrap();
    assert_ne!(opy.selected, None, "Pinyin layout unaffected");

    // 7. Picking a carried extended prediction item from INSIDE the candidate window (`choose`) closes the window with NO chain row.
    let mut e_win = engine();
    typ(&mut e_win, &["ㄋㄧˇ"], "");
    let o_open = e_win.key(kind(KeyKind::Space)).unwrap();
    assert_eq!(o_open.selected, Some(0), "Space opens candidate window");
    let ext_idx = o_open
        .candidates
        .iter()
        .position(|w| w.chars().count() > 1)
        .expect("premise: candidate window over ㄋㄧˇ carries a multi-char prediction item");
    assert!(ext_idx < 9, "carried item within digit range 1..=9: {ext_idx}");
    let ext_word = o_open.candidates[ext_idx].clone();
    let o_win_key = e_win.key(digit(ext_idx + 1)).unwrap();
    assert_eq!(o_win_key.preedit, ext_word);
    assert_no_row(&o_win_key);

    let mut e_win_mouse = engine();
    typ(&mut e_win_mouse, &["ㄋㄧˇ"], "");
    let o_open_m = e_win_mouse.key(kind(KeyKind::Down)).unwrap();
    let ext_idx_m = o_open_m
        .candidates
        .iter()
        .position(|w| w.chars().count() > 1)
        .expect("premise: Down candidate window carries a multi-char prediction item");
    let ext_word_m = o_open_m.candidates[ext_idx_m].clone();
    let o_win_pick = e_win_mouse.pick(ext_idx_m).unwrap().unwrap();
    assert_eq!(o_win_pick.preedit, ext_word_m);
    assert_no_row(&o_win_pick);
}

#[test]
#[ignore]
fn pred_chain_latency_bench_typing76_empty_50k_and_model() {
    // Public dev set ONLY (eval/dev/user-typing.txt, never eval/holdout/).
    let text = std::fs::read_to_string(root().join("eval/dev/user-typing.txt")).unwrap();
    struct Trigger {
        left: String,
        keys: Vec<Key>,
        pick_idx: usize,
    }
    let mut triggers = Vec::new();
    let mut probe = engine();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split('|').collect();
        if f.len() != 3 {
            continue;
        }
        let syls: Vec<&str> = f[2].split(' ').collect();
        for upto in 0..syls.len().min(2) {
            probe.reset(ResetMode::Discard);
            probe.set_left_context(f[0]);
            let mut keys: Vec<Key> = syls[..upto].iter().flat_map(|y| syl_keys(y)).collect();
            keys.extend(syl_keys(syls[upto]).into_iter().take(1));
            let o = send(&mut probe, keys.clone());
            if !o.candidates.is_empty() {
                triggers.push(Trigger { left: f[0].to_string(), keys, pick_idx: 0 });
            }
        }
    }
    assert!(triggers.len() >= 50, "enough real typing76 apply_pred_at trigger points: {}", triggers.len());

    let pct_ms = |v: &mut Vec<Duration>, q: f64| -> f64 {
        v.sort();
        let idx = ((v.len() - 1) as f64 * q).round() as usize;
        v[idx].as_secs_f64() * 1000.0
    };

    // 1. Sync empty learner.
    let mut e_empty = engine();
    // Warmup
    for t in triggers.iter().take(10) {
        e_empty.reset(ResetMode::Discard);
        e_empty.set_left_context(&t.left);
        send(&mut e_empty, t.keys.clone());
        let _ = e_empty.pick(t.pick_idx).unwrap();
    }
    let mut times_empty = Vec::with_capacity(triggers.len() * 5);
    for _ in 0..5 {
        for t in &triggers {
            e_empty.reset(ResetMode::Discard);
            e_empty.set_left_context(&t.left);
            send(&mut e_empty, t.keys.clone());
            let start = Instant::now();
            let _ = e_empty.pick(t.pick_idx).unwrap();
            times_empty.push(start.elapsed());
        }
    }
    let empty_p50 = pct_ms(&mut times_empty, 0.50);
    let empty_p95 = pct_ms(&mut times_empty, 0.95);

    // 2. Sync 50k learner.
    let dir = tmp_dir("pred-chain-bench-50k");
    let taught = teach_typing76_picks(&dir);
    let (store, mut records, _) = LearnStore::open(&dir).unwrap();
    records.extend(synthetic_records(core::learn::CAPACITY - taught));
    store.save(&records).unwrap();
    drop(store);
    let mut e_50k = engine();
    e_50k.learning_open(&dir).unwrap();
    for t in triggers.iter().take(10) {
        e_50k.reset(ResetMode::Discard);
        e_50k.set_left_context(&t.left);
        send(&mut e_50k, t.keys.clone());
        let _ = e_50k.pick(t.pick_idx).unwrap();
    }
    let mut times_50k = Vec::with_capacity(triggers.len() * 5);
    for _ in 0..5 {
        for t in &triggers {
            e_50k.reset(ResetMode::Discard);
            e_50k.set_left_context(&t.left);
            send(&mut e_50k, t.keys.clone());
            let start = Instant::now();
            let _ = e_50k.pick(t.pick_idx).unwrap();
            times_50k.push(start.elapsed());
        }
    }
    let k50_p50 = pct_ms(&mut times_50k, 0.50);
    let k50_p95 = pct_ms(&mut times_50k, 0.95);
    let _ = std::fs::remove_dir_all(&dir);

    // 3. Background TinyLM PredJob::run (single ll_pred call) + main-thread pick+plan latency (with rerank=true as shipped).
    let mut e_model = model_engine(true, true);
    for t in triggers.iter().take(20) {
        e_model.reset(ResetMode::Discard);
        e_model.set_left_context(&t.left);
        send(&mut e_model, t.keys.clone());
        drop(e_model.take_pred_job());
        drop(e_model.take_rerank_job());
        let _ = e_model.pick(t.pick_idx).unwrap();
        if let Some(j) = e_model.take_pred_job() {
            let _ = j.run();
        }
    }
    let mut times_plan = Vec::with_capacity(triggers.len() * 3);
    let mut times_job = Vec::with_capacity(triggers.len());
    let mut scored_jobs = 0usize;
    for round in 0..3 {
        for t in &triggers {
            e_model.reset(ResetMode::Discard);
            e_model.set_left_context(&t.left);
            send(&mut e_model, t.keys.clone());
            drop(e_model.take_pred_job());
            drop(e_model.take_rerank_job());
            let start = Instant::now();
            let _ = e_model.pick(t.pick_idx).unwrap();
            times_plan.push(start.elapsed());
            if let Some(j) = e_model.take_pred_job() {
                if round == 0 {
                    let jstart = Instant::now();
                    let res = j.run();
                    let jd = jstart.elapsed();
                    if res.model_scored() {
                        scored_jobs += 1;
                        times_job.push(jd);
                    }
                } else {
                    drop(j);
                }
            }
        }
    }
    assert!(scored_jobs > 0, "at least one background chain job ran TinyLM");
    let plan_p50 = pct_ms(&mut times_plan, 0.50);
    let plan_p95 = pct_ms(&mut times_plan, 0.95);
    let job_p50 = pct_ms(&mut times_job, 0.50);
    let job_p95 = pct_ms(&mut times_job, 0.95);

    println!(
        "PRED-CHAIN-2 latency (n_triggers={}, scored_jobs={scored_jobs}):\n  sync_empty: p50={empty_p50:.3} ms  p95={empty_p95:.3} ms\n  sync_50k:   p50={k50_p50:.3} ms  p95={k50_p95:.3} ms\n  bg_plan:    p50={plan_p50:.3} ms  p95={plan_p95:.3} ms\n  bg_job:     p50={job_p50:.3} ms  p95={job_p95:.3} ms",
        triggers.len()
    );
    assert!(empty_p50 < 1.0 && empty_p95 < 2.0, "sync empty latency budget exceeded: p50={empty_p50:.3} p95={empty_p95:.3}");
    assert!(k50_p95 < 2.5, "sync 50k latency budget exceeded: p95={k50_p95:.3}");
    assert!(plan_p50 < 1.5, "bg pick+plan median latency budget exceeded: p50={plan_p50:.3}");
}

/// D8 (docs/spec/prediction.md §2.6) on the shipped data, through the capped core the engine gets (the mapped one in the mapped run, so the
/// exclusions read by the mapped load are the ones checked): for every `refill` row of overlay-add.tsv and names-add.tsv, the zhuyin
/// prediction list of that exact reading never lists the word under it, while the lexicon (the decoder and the homophone window) still has it.
#[test]
fn refill_readings_stay_in_the_lexicon_and_out_of_the_prediction_list() {
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let v = history("", &s.lm);
    let mut rows = 0;
    for file in ["overlay-add.tsv", "names-add.tsv"] {
        let text = std::fs::read_to_string(root().join("data/lexicon").join(file)).unwrap();
        for line in text.lines().filter(|l| l.split('\t').nth(3) == Some("refill")) {
            let c: Vec<&str> = line.split('\t').collect();
            let syls: Vec<String> = c[0].split('-').map(String::from).collect();
            assert!(s.lex.words_of(&syls).iter().any(|(w, _)| w.as_str() == c[1]), "{line}: the lexicon lost the reading");
            let pending: String = syls.iter().map(|x| units_keys(x)).collect();
            for (mode, units) in [(Mode::P, units_of(&pending))] {
                let got = predict(idx, &s.lm, Profile::Chat.lambda(), v, &units, mode, 200);
                assert!(!got.iter().any(|(w, _, _, r)| w == c[1] && r.join("-") == c[0]), "{line}: predicted under the left-out reading");
            }
            rows += 1;
        }
    }
    assert!(rows > 0, "the shipped data has refill rows");
}

/// What `肯` + ㄅㄚ, `把` picked from the row, leaves: an engine that learned `records`, and its continuation row.
fn after_ba(tag: &str, records: &[Record]) -> (Engine, Output) {
    let dir = tmp_dir(tag);
    seed(&dir, records);
    let mut e = learner_engine(Profile::Chat, Some(&dir));
    let _ = std::fs::remove_dir_all(&dir);
    e.set_left_context("肯");
    typ(&mut e, &[], "ㄅㄚ");
    let o = pick_word(&mut e, "把");
    (e, o)
}

/// docs/spec/prediction.md §3.4: a learned word that neither the lexicon nor its characters can give (a damaged file) is not offered as a
/// continuation: picking it would show another word.
#[test]
fn a_learned_word_that_cannot_be_typed_is_no_continuation() {
    let syl = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let (one, two, three) = (syl(&["ㄏㄠˇ"]), syl(&["ㄏㄠˇ", "ㄧㄝˊ"]), syl(&["ㄏㄠˇ", "ㄧㄝˊ", "ㄅㄚˇ"]));
    // In the last three each character has its syllable as far as both go, and one of them is longer.
    for (reading, word) in [(syl(&["ㄅㄚˇ", "ㄅㄚˇ"]), "犇犇"), (syl(&["ㄅㄚˇ"]), "犇"), (syl(&["ㄅㄚˇ", "ㄅㄚˇ"]), "把犇"), (one, "好耶"), (two, "好耶把"), (three, "好耶")] {
        assert!(!shared().lex.has_with(&reading, word, true), "premise: {word} is not in the lexicon under {reading:?}");
        let (_, o) = after_ba("chain-gone", &[rec("肯把", &reading, word)]);
        assert!(!row(&o).iter().any(|w| w == word), "{word} is offered: {:?}", row(&o));
        assert_eq!(row(&o), row(&after_ba("chain-none", &[]).1), "{word}: the row is the one without the record");
    }
}

/// docs/spec/prediction.md §3.4: a learned word whose pack is off is still offered when each character has its syllable, and a pick types
/// exactly that word, whatever the decoder would make of the syllables. Fixed character by character, it teaches nothing.
#[test]
fn a_learned_word_of_a_pack_that_is_off_is_typed_by_its_characters() {
    let syl = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    // 好耶 is what the decoder gives for its syllables anyway; it gives something else for the other two.
    for (reading, word) in [(syl(&["ㄏㄠˇ", "ㄧㄝˊ"]), "好耶"), (syl(&["ㄏㄠˇ", "ㄧㄝˊ"]), "郝爺"), (syl(&["ㄕˋ", "ㄕˊ", "ㄕˋ"]), "柿石試")] {
        assert!(!shared().lex.has_with(&reading, word, true), "premise: {word} is not in the lexicon");
        let (mut e, o) = after_ba("chain-chars", &[rec("肯把", &reading, word)]);
        let i = row(&o).iter().position(|w| w == word).unwrap_or_else(|| panic!("{word} is not offered: {:?}", row(&o)));
        let before = e.learner().records().len();
        assert_eq!(e.pick(i).unwrap().unwrap().preedit, format!("把{word}"));
        assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, format!("把{word}"));
        let taught: Vec<_> = e.learner().records().iter().filter(|r| r.reading.len() == 1 && word.contains(r.word.as_str())).map(|r| r.word.clone()).collect();
        assert!(taught.is_empty() && e.learner().records().len() <= before + 1, "{word}: taught {taught:?}");
    }
}

/// Re-picks, in the candidate window, the character that has `right` syllables after it; `to`: the character wanted. Returns the composition.
fn repick(e: &mut Engine, right: usize, to: &str) -> String {
    e.key(kind(KeyKind::End)).unwrap();
    for _ in 0..right {
        e.key(kind(KeyKind::Left)).unwrap();
    }
    let mut o = e.key(kind(KeyKind::Space)).unwrap();
    for _ in 0..500 {
        if o.candidates[o.selected.unwrap()] == to {
            return e.key(kind(KeyKind::Enter)).unwrap().preedit;
        }
        o = e.key(kind(KeyKind::Right)).unwrap();
    }
    panic!("{to} is not in the window");
}

/// docs/spec/learning.md §8.2 item 1: such a word joins no new word when only a character beside it is re-picked. Re-picking one of its own
/// characters is a correction like any other: the corrected word is learned.
#[test]
fn a_word_typed_by_its_characters_is_new_only_when_corrected() {
    let syl = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let (hao, agu, gloria) = (syl(&["ㄏㄠˇ", "ㄧㄝˊ"]), syl(&["ㄧㄚˇ", "ㄍㄨˇ", "ㄕㄡˋ"]), syl(&["ㄍㄜˇ", "ㄌㄨㄛˋ", "ㄌㄧˋ", "ㄧㄚˇ"]));
    // (reading, word, re-picks as (syllables to the right, character), the composition, the longest new word)
    type Case<'a> = (&'a [String], &'a str, &'a [(usize, &'a str)], &'a str, Option<&'a str>);
    let cases: [Case; 5] = [
        (&hao, "郝爺", &[(2, "靶")], "靶郝爺", None),
        (&agu, "亞古獸", &[(2, "雅")], "把雅古獸", Some("雅古獸")),
        (&agu, "亞古獸", &[(0, "受")], "把亞古受", Some("亞古受")),
        // One run of five characters, as with the pack on: nothing, and no `靶哿` either.
        (&gloria, "葛洛麗亞", &[(4, "靶"), (3, "哿")], "靶哿洛麗亞", None),
        (&gloria, "葛洛麗亞", &[(4, "靶")], "靶葛洛麗亞", None),
    ];
    for (reading, word, picks, shown, want) in cases {
        assert!(!shared().lex.has_with(reading, word, true), "premise: {word} is not in the lexicon");
        let (mut e, o) = after_ba("chain-newword", &[rec("肯把", reading, word)]);
        let i = row(&o).iter().position(|w| w == word).unwrap_or_else(|| panic!("{word} is not offered: {:?}", row(&o)));
        assert_eq!(e.pick(i).unwrap().unwrap().preedit, format!("把{word}"));
        for &(right, to) in picks {
            repick(&mut e, right, to);
        }
        e.key(kind(KeyKind::End)).unwrap();
        assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, shown);
        let new: Vec<_> = e.learner().records().iter().filter(|r| r.context == core::learn::NEWWORD).map(|r| r.word.clone()).collect();
        assert_eq!(new.iter().max_by_key(|w| w.chars().count()).map(String::as_str), want, "{shown}: learned as new words: {new:?}");
    }
}

/// docs/spec/learning.md §8.2 item 1, for such a word at the very start of the composition, and for what is left of one beside a whole one.
#[test]
fn a_word_typed_by_its_characters_is_whole_or_not_at_the_commit() {
    let syl = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let pick = |e: &mut Engine, o: &Output, word: &str| {
        let i = row(o).iter().position(|w| w == word).unwrap_or_else(|| panic!("{word} is not offered: {:?}", row(o)));
        e.pick(i).unwrap().unwrap()
    };
    let new = |mut e: Engine, shown: &str| {
        e.key(kind(KeyKind::End)).unwrap();
        assert_eq!(e.key(kind(KeyKind::Enter)).unwrap().commit, shown);
        let mut w: Vec<_> = e.learner().records().iter().filter(|r| r.context == core::learn::NEWWORD).map(|r| r.word.clone()).collect();
        w.sort();
        w
    };
    // Deletes the character that has `right` syllables after it.
    let delete = |e: &mut Engine, right: usize| {
        e.key(kind(KeyKind::End)).unwrap();
        for _ in 0..right {
            e.key(kind(KeyKind::Left)).unwrap();
        }
        e.key(kind(KeyKind::Backspace)).unwrap();
    };

    let agu = syl(&["ㄧㄚˇ", "ㄍㄨˇ", "ㄕㄡˋ"]);
    let (mut e, o) = after_ba("chain-front", &[rec("肯把", &agu, "亞古獸")]);
    pick(&mut e, &o, "亞古獸");
    typ(&mut e, &["ㄇㄚˇ"], "");
    delete(&mut e, 4);
    repick(&mut e, 0, "螞");
    assert!(new(e, "亞古獸螞").is_empty(), "the word is whole at the start");

    // `克` deleted: `齊` is a character like any other, and `波麗` beside it is still whole.
    let (qi, bo) = (syl(&["ㄑㄧˊ", "ㄎㄜˋ"]), syl(&["ㄆㄛ", "ㄌㄧˋ"]));
    let (mut e, o) = after_ba("chain-two", &[rec("肯把", &qi, "齊克"), rec("齊克", &bo, "波麗")]);
    let o = pick(&mut e, &o, "齊克");
    pick(&mut e, &o, "波麗");
    delete(&mut e, 2);
    repick(&mut e, 3, "靶");
    assert_eq!(new(e, "靶齊波麗"), ["靶齊"]);
}

/// A new word counts only while the learned records are read, in the row and in the pick alike.
#[test]
fn a_new_word_is_typed_by_its_characters_once_learning_is_not_read() {
    let reading = vec!["ㄏㄠˇ".to_string(), "ㄧㄝˊ".to_string()];
    let (mut e, o) = after_ba("chain-unread", &[rec("肯把", &reading, "郝爺"), rec(core::learn::NEWWORD, &reading, "郝爺")]);
    let i = row(&o).iter().position(|w| w == "郝爺").expect("郝爺 is offered");
    e.set_learning_read(false);
    assert_eq!(e.pick(i).unwrap().unwrap().preedit, "把郝爺");
}

/// Of two readings of one word with the same weight the first in order counts, and one that cannot be typed gives way to one that can.
#[test]
fn the_reading_of_a_continuation_is_one_that_can_be_typed() {
    let (good, bad) = (vec!["ㄅㄚˇ".to_string(), "ㄨㄛˋ".to_string()], vec!["ㄅㄚˇ".to_string(), "ㄅㄚˇ".to_string()]);
    assert!(shared().lex.has_with(&good, "把握", true) && !shared().lex.has_with(&bad, "把握", true), "premise");
    let stronger = Record { weight: 5.0, ..rec("肯把", &bad, "把握") };
    let (mut e, o) = after_ba("chain-reading", &[stronger, rec("肯把", &good, "把握")]);
    let i = row(&o).iter().position(|w| w == "把握").expect("把握 is offered");
    assert_eq!(e.pick(i).unwrap().unwrap().preedit, "把把握");
    assert_eq!(e.syllables(), ["ㄅㄚˇ", "ㄅㄚˇ", "ㄨㄛˋ"]);
}

/// A new word the user taught is in no lexicon either, but its own record keeps it: it is still offered, and picked as it is shown.
#[test]
fn a_new_word_with_its_record_is_a_continuation() {
    let reading = vec!["ㄅㄚˇ".to_string(), "ㄅㄚˇ".to_string()];
    let dir = tmp_dir("chain-new");
    seed(&dir, &[rec("肯把", &reading, "犇犇"), rec(core::learn::NEWWORD, &reading, "犇犇")]);
    let mut e = learner_engine(Profile::Chat, Some(&dir));
    e.set_left_context("肯");
    typ(&mut e, &[], "ㄅㄚ");
    let o = pick_word(&mut e, "把");
    let i = row(&o).iter().position(|w| w == "犇犇").expect("the new word is offered");
    assert_eq!(e.pick(i).unwrap().unwrap().preedit, "把犇犇");
    let _ = std::fs::remove_dir_all(&dir);
}
