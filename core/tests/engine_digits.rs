//! Digits in the Zhuyin composition (docs/spec/english-mixed.md §13.1): the engine on the real lexicon, model and count table
//! (`data/lexicon/digits.tsv`), standard layout, `set_english(true)`. Rows are named after the table in docs/spec/english-mixed.md §13.1 (#n).
//! Key script, whitespace separated: a single character is that keycap, `_` Space, `Enter`, `Esc`, `BS`, `Left`, `Right`, `Down`, `Tab`,
//! `S-x` with Shift. A script's last output is what a row asserts unless it says otherwise.
use core::digits::DigitTable;
use core::engine::*;
use core::learn::context_key;
use core::lm::{history, CappedLexicon, Lm};
use core::predict::{predict_digits, units_of};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The checkout; or `SHANJIE_TEST_ROOT` (scripts/test-predidx-mapped.sh): a mirror of it whose data/lexicon also holds `lexicon-core.sjlx` and
/// `predidx-core.sjpi` and whose data/lm also holds `bigram.sjli`, so every engine of this file maps the lexicon (the digit table with it), the
/// core part of the prediction index and the model's index (docs/spec/prediction-index-binary.md §7).
fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}

/// With `SHANJIE_TEST_ROOT` (the mapped run) the engines of this file read the mapped files: a run that built its tables would prove nothing.
/// All five sources, for the engine `Engine::new` + `load_lm` make and for the one the tests share (`eng`, whose digit table and model are
/// loaded the engine's way in `shared`): a mirror without `bigram.sjli`, or with a lexicon file that holds no digit table, fails here.
#[test]
fn the_mapped_run_maps_the_prediction_index() {
    if std::env::var_os("SHANJIE_TEST_ROOT").is_none() {
        return;
    }
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    assert_eq!((e.lexicon_source(), e.predidx_source(), e.capped_source(), e.digits_source(), e.lmidx_source()), ("mmap", "mmap", "mmap", "mmap", "mmap"));
    assert_eq!((eng().predidx_source(), eng().capped_source(), eng().digits_source(), eng().lmidx_source()), ("mmap", "mmap", "mmap", "mmap"));
    // Unified trigram.sjt3 (v1.4.0): load_lm eagerly maps the shared table for both profiles (no separate trigram-chat.sjt3).
    assert!(e.tri_loaded(core::lm::Profile::Chat) && !e.tri_deferred_pending(core::lm::Profile::Formal));
    e.set_profile(core::lm::Profile::Formal).unwrap();
    assert!(e.tri_loaded(core::lm::Profile::Formal) && e.lmidx_source() == "mmap");
}

struct Shared {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
    table: Arc<DigitTable>,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let lm_file = root().join("data/lm/bigram.sjlm");
        assert!(lm_file.exists(), "data/lm/bigram.sjlm is missing: gh release download model-v6 -R Nanako0129/shanjie -p bigram.sjlm -D data/lm");
        // As `Engine::load_lm` loads it: with `bigram.sjli` beside the model (the mapped run) the word offsets and back-off weights are read from it.
        let lm = Lm::load_indexed_for_profile(&lm_file, core::lm::LmIdxFrom::Beside, core::lm::Profile::Chat).unwrap();
        let dir = root().join("data/lexicon");
        let (lex, pack_text) = load_lexicon_packs(&dir, None).unwrap();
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
        // As `Engine::new` gets it: the mapped lexicon's own table in the mapped run, `digits.tsv` otherwise.
        let table = load_digit_table(&lex, &dir).expect("the digit table of data/lexicon");
        Shared { lex, lm: Arc::new(lm), capped, table }
    })
}

/// Standard layout, the model and the switch on, and the count table (`with_table`).
fn make(with_table: bool, english: bool) -> Engine {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), Layout::Standard);
    e.set_lm(s.lm.clone(), s.capped.clone());
    if with_table {
        e.set_digit_table(Some(s.table.clone()));
    }
    e.set_english(english).unwrap();
    e
}
fn eng() -> Engine {
    make(true, true)
}

#[path = "common/digits_scripts.rs"]
mod scripts;
use scripts::{key_of, line, rows, send};

/// Sends the script; every output.
fn run_all(e: &mut Engine, script: &str) -> Vec<Output> {
    script.split_whitespace().map(|t| send(e, t)).collect()
}
/// Sends the script (tokens as in `scripts`); the last output.
fn run(e: &mut Engine, script: &str) -> Output {
    run_all(e, script).pop().expect("a script")
}
/// A fresh engine, the script, and everything committed.
fn typed(script: &str) -> String {
    let mut e = eng();
    run_all(&mut e, script).iter().map(|o| o.commit.as_str()).collect()
}

// ---------- the golden of the scores (#49) ----------

struct GoldenKey {
    key: String,
    flush: usize,
    ctx: String,
    buf: String,
    splits: Vec<(usize, usize, f64)>,
    choice: Option<(usize, usize)>,
}

fn field<'a>(f: &'a [&str], name: &str) -> &'a str {
    f.iter().find_map(|x| x.strip_prefix(name)).unwrap_or_else(|| panic!("no {name}"))
}

/// (left, keys, rows of keys) of eval/golden/digits-score.txt.
fn golden_score() -> Vec<(String, Vec<String>, Vec<GoldenKey>)> {
    golden_rows("digits-score.txt")
}

/// The `##` rows and key lines of a golden file (`L` lines are `late_decision` rows, read by `golden_late`).
fn golden_rows(file: &str) -> Vec<(String, Vec<String>, Vec<GoldenKey>)> {
    let text = std::fs::read_to_string(root().join("eval/golden").join(file)).unwrap();
    let mut rows: Vec<(String, Vec<String>, Vec<GoldenKey>)> = Vec::new();
    for l in text.lines().filter(|l| !l.starts_with("# ") && !l.starts_with("L\t")) {
        let f: Vec<&str> = l.split('\t').collect();
        if f[0].starts_with("## ") {
            let keys = field(&f, "keys=").chars().map(String::from).collect();
            rows.push((field(&f, "left=").to_string(), keys, Vec::new()));
        } else {
            let splits = field(&f, "splits=")
                .split(';')
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let p: Vec<&str> = s.splitn(3, ',').collect();
                    (p[0].parse().unwrap(), p[1].parse().unwrap(), p[2].parse::<f64>().unwrap())
                })
                .collect();
            let choice = match field(&f, "choice=") {
                "-" => None,
                c => c.split_once(',').map(|(m, t)| (m.parse().unwrap(), t.parse().unwrap())),
            };
            rows.last_mut().unwrap().2.push(GoldenKey {
                key: f[1].to_string(),
                flush: field(&f, "flush=").parse().unwrap(),
                ctx: field(&f, "ctx=").to_string(),
                buf: field(&f, "buf=").to_string(),
                splits,
                choice,
            });
        }
    }
    rows
}

fn golden_key(k: &str) -> Key {
    match k {
        "␣" => Key::new(KeyKind::Space),
        "⏎" => Key::new(KeyKind::Enter),
        c => Key::ch(c.chars().next().unwrap(), 0),
    }
}

/// #49: every scoring call of the engine (the splits, their scores as `is_golden` has it, the pick, the buffer, the flushes, the context) is the
/// Python baseline's, key by key, on the 31 rows of eval/golden/digits-score.txt. Apple platforms only (Linux's libm differs in the last bit of
/// log10, as for the other f64 goldens): the Windows machine's WSL skips it, CI's macOS and the iOS simulator run it.
#[test]
fn row49_scores_match_the_python_golden() {
    if !cfg!(target_vendor = "apple") {
        return;
    }
    let rows = golden_score();
    assert_eq!(rows.len(), 31);
    compare_scores(&rows, 90);
}

/// Whether `a` is the golden's score `b`: the same bits, or, for a finished syllable (`done`), within 1e-9. Python adds its words up one by one; the engine
/// reads their sum from the prediction index and takes off what the context changes (contract pred-index-2 §6.1; `digits::points` has the comparisons).
fn is_golden(a: f64, b: f64, done: bool) -> bool {
    a.to_bits() == b.to_bits() || done && (a - b).abs() <= 1e-9
}

/// Every scoring call of the engine (`eng()`) on the rows, key by key, is the golden's: splits, scores (`is_golden`), pick, buffer, flushes, context. At least
/// `least` calls.
fn compare_scores(rows: &[(String, Vec<String>, Vec<GoldenKey>)], least: usize) {
    let mut compared = 0;
    let mut e = eng();
    e.set_digits_trace(true);
    for (n, (left, _, keys)) in rows.iter().enumerate() {
        e.reset(ResetMode::Discard);
        e.set_left_context(left);
        e.take_digits_trace();
        for (i, g) in keys.iter().enumerate() {
            e.key(golden_key(&g.key)).unwrap();
            let ev = e.take_digits_trace();
            let at = format!("row {} key {} ({})", n + 1, i, g.key);
            if g.splits.is_empty() {
                assert!(ev.is_empty(), "{at}: the engine scored a key the baseline did not");
                continue;
            }
            assert_eq!(ev.len(), 1, "{at}: one scoring call");
            let ev = &ev[0];
            assert_eq!((ev.buf.as_str(), ev.flush, ev.ctx.as_str()), (g.buf.as_str(), g.flush, g.ctx.as_str()), "{at}: buffer, flush, context");
            assert_eq!(ev.splits.len(), g.splits.len(), "{at}: number of splits");
            for (a, b) in ev.splits.iter().zip(&g.splits) {
                assert_eq!((a.0, a.1), (b.0, b.1), "{at}: split");
                // A tail ends with the key just pressed: at a tone key or Space it is a finished syllable.
                let done = a.1 > 0 && matches!(g.key.as_str(), "3" | "4" | "6" | "7" | "␣");
                assert!(is_golden(a.2, b.2, done), "{at}: score of split {},{}: {} vs {}", a.0, a.1, a.2, b.2);
            }
            assert_eq!(ev.choice, g.choice, "{at}: pick");
            compared += 1;
        }
    }
    let want = rows.iter().flat_map(|r| &r.2).filter(|g| !g.splits.is_empty()).count();
    assert!(want > least && compared == want, "compared {compared} of {want} scoring calls");
}


/// The script of row `n` of `scripts::rows`.
fn script(n: &str) -> String {
    rows().into_iter().find(|r| r.0 == n).unwrap().1
}
fn syls(e: &Engine) -> Vec<String> {
    e.digits_syls()
}
fn toks(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}
/// What a Zhuyin syllable such as `ㄒㄧㄚˋ` is typed with (standard layout), as script tokens; tone one ends with Space.
fn zh(syl: &str) -> String {
    let l = Layout::Standard;
    let mut v: Vec<String> = syl.chars().map(|c| l.key_of_tone(c).or_else(|| l.key_of_symbol(c)).unwrap().to_string()).collect();
    if !syl.chars().any(|c| l.key_of_tone(c).is_some()) {
        v.push("_".into());
    }
    v.join(" ")
}

/// The whole list of the open window, in order (walking the selection with Right, then back to the first item).
fn items(e: &mut Engine, o: &Output) -> Vec<String> {
    let total = o.total as usize;
    let mut all = o.candidates.clone();
    for _ in 1..total {
        let n = e.key(key_of("Right")).unwrap();
        let first = n.first as usize;
        if first + n.candidates.len() > all.len() {
            all.extend(n.candidates[all.len() - first..].iter().cloned());
        }
    }
    for _ in 1..total {
        e.key(key_of("Left")).unwrap();
    }
    assert_eq!(all.len(), total);
    all
}
/// Chooses item `i` of the open window (selection on the first item).
fn pick_item(e: &mut Engine, i: usize) -> Output {
    for _ in 0..i {
        e.key(key_of("Right")).unwrap();
    }
    e.key(key_of("Enter")).unwrap()
}

// ---------- structure rows: no score decides ----------

#[test]
fn row01_a_digit_before_a_boundary_mark_is_kept() {
    let mut e = eng();
    assert_eq!(run(&mut e, &script("r01")).preedit, "1、");
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_、"]));
}

#[test]
fn row02_marks_and_english_around_digits() {
    assert_eq!(typed(&script("r02")), "1、A，2、B");
}

#[test]
fn row03_digits_after_a_phrase_are_not_syllables() {
    assert_eq!(typed(&script("r03")), "測試123");
}

#[test]
fn row04_a_year() {
    assert_eq!(typed(&script("r04")), "2026年");
}

#[test]
fn row05_a_key_outside_the_alphabet_splits_the_buffer() {
    assert_eq!(typed(&script("r05")), "1月");
}

#[test]
fn row06_pi() {
    assert_eq!(typed(&script("r06")), "3.14");
}

#[test]
fn row07_shift_five_is_a_boundary_and_passes_on() {
    let mut e = eng();
    let o = run(&mut e, &script("r07"));
    assert!(!o.handled && o.commit == "100", "the digits go out and the key goes on (rule 21)");
}

#[test]
fn row08_a_date_with_slashes() {
    assert_eq!(typed(&script("r08")), "2026/10/15");
}

#[test]
fn row09_hyphen() {
    assert_eq!(typed(&script("r09")), "1-2");
}

#[test]
fn row14_another_year() {
    assert_eq!(typed(&script("r14")), "2004年");
}

#[test]
fn row17_three_points() {
    assert_eq!(typed(&script("r17")), "3點");
}

#[test]
fn row19_the_key_outside_the_alphabet_can_only_be_in_the_tail() {
    let mut e = eng();
    run(&mut e, &script("r19").replace(" Enter", ""));
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_0", "_punct_0", "ㄩㄢˊ"]));
}

#[test]
fn row20_to_row25_numbers_and_measure_words() {
    assert_eq!(typed(&script("r20")), "100個");
    assert_eq!(typed(&script("r21")), "28號");
    let mut e = eng();
    run(&mut e, &script("r22").replace(" Enter", ""));
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_.", "_punct_5", "ㄅㄟˋ"]), "錯字回報 112 列");
    assert_eq!(typed(&script("r23")), "2.5");
    let mut e = eng();
    run(&mut e, &script("r24"));
    assert_eq!(syls(&e), toks(&["ㄉㄡ"]), "都 (scored: the golden's choice of its row)");
    assert_eq!(typed(&script("r25")), "0.5");
}

#[test]
fn row26_english_then_a_syllable() {
    assert_eq!(typed(&script("r26")), "ATM轉");
}

/// #27: from docs/spec/english-mixed.md §4.2, §4.3, §4.5 an English run takes the Zhuyin keys that are not letters, so `1 2 5 8 9 0 ...` after `S-A` stay on the run
/// (the digit layer does not step in while a run is open) and the commit is the same `A1258901258`: the units of the composition stay at none
/// until the run ends. (Before, each digit key ended the run and the buffer flushed its oldest key as a token from the fifth key on.)
#[test]
fn row27_the_fifth_key_flushes_the_oldest() {
    let mut e = eng();
    let keys = "1 2 5 8 9 0 1 2 5 8";
    run(&mut e, "S-A");
    for (n, k) in keys.split(' ').enumerate() {
        let o = e.key(key_of(k)).unwrap();
        assert_eq!(syls(&e).len(), 0, "key {}: the run holds the keys, no token yet", n + 1);
        assert_eq!(o.english_run_utf16_len as usize, n + 2, "key {}: the run grows", n + 1);
    }
    assert_eq!(run(&mut e, "Enter").commit, "A1258901258");
}

#[test]
fn row28_one_letter_then_a_digit() {
    assert_eq!(typed("S-P 4 Enter"), "P4");
    assert_eq!(typed("S-O 7 Enter"), "O7");
}

#[test]
fn row29_enter_flushes_the_buffer() {
    assert_eq!(typed(&script("r29")), "2020");
}

#[test]
fn row31_a_syllable_that_is_only_a_letter_word_is_not_a_syllable() {
    let mut e = eng();
    run(&mut e, &script("r31"));
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_ "]));
}

#[test]
fn row33_a_late_medial_extends_the_preview_only_with_the_guard() {
    let mut e = eng();
    let preview = run(&mut e, &script("r33"));
    assert_eq!(preview.preedit, "ㄉㄧㄢ");
    assert!(syls(&e).is_empty(), "no digit tokens before the tone");
    assert_eq!(run(&mut e, "3").preedit, "點");
    e.reset(ResetMode::Discard);
    e.set_english_reversal_guard(false).unwrap();
    let o = run(&mut e, &script("r33"));
    assert_eq!(syls(&e), toks(&["_punct_2", "_punct_0"]));
    assert_eq!(o.preedit, "20ㄧ", "the unfinished syllable is ㄧ behind the two tokens");
}

#[test]
fn row34_escape_clears_the_buffer() {
    let mut e = eng();
    let o = run(&mut e, &script("r34"));
    assert!(o.preedit.is_empty() && syls(&e).is_empty());
}

#[test]
fn row35_a_digit_after_a_syllable() {
    assert_eq!(typed(&script("r35")), "你3");
}

#[test]
fn row36_marks_after_a_digit() {
    let mut e = eng();
    let o = run(&mut e, "1 S-,");
    assert_eq!(o.preedit, "1，");
    e.key(key_of("Esc")).unwrap();
    e.key(key_of("Esc")).unwrap();
    let mut e = eng();
    assert_eq!(run(&mut e, "1 S-1").preedit, "1！");
}

#[test]
fn row38_reset_commit_sends_the_digits() {
    let mut e = eng();
    run(&mut e, "2 0 2 6");
    assert_eq!(e.reset(ResetMode::Commit).commit, "2026");
}

// ---------- scored rows: the last `syls` and the display of the golden ----------

/// #10 (golden row 5): at the sentence start 8 is a digit, then 84 is the syllable ㄚˋ.
#[test]
fn row10_eight_four_is_a_syllable_at_the_start() {
    let mut e = eng();
    let os = run_all(&mut e, "8 4");
    assert_eq!(os[0].preedit, "8", "the first key shows as the digit (golden row 5)");
    assert_eq!(syls(&e), toks(&["ㄚˋ"]));
}

/// #11: Down lists the digits as the last item; choosing it puts the keys back as tokens.
#[test]
fn row11_the_digits_are_the_last_item_of_the_window() {
    let mut e = eng();
    let o = run(&mut e, &script("r11"));
    let list = items(&mut e, &o);
    assert_eq!(list.last().map(String::as_str), Some("84"));
    let o = pick_item(&mut e, list.len() - 1);
    assert_eq!(syls(&e), toks(&["_punct_8", "_punct_4"]));
    assert_eq!(o.preedit, "84");
}

#[test]
fn row12_a_mark_after_a_syllable_made_of_digit_keys() {
    let mut e = eng();
    run(&mut e, &script("r12"));
    assert_eq!(syls(&e), toks(&["ㄚˋ", "_punct_，"]));
}

/// #13: 1984 stays digits (golden row 8: the 8 does not fit after ㄅㄞ, and at the 4 the digits beat 19 + ㄚˋ).
#[test]
fn row13_nineteen_eighty_four() {
    assert_eq!(typed(&script("r13")), "1984");
}

/// #15 (golden row 7): 504 is the syllable ㄓㄢˋ; Down ends with the digits.
#[test]
fn row15_five_oh_four() {
    let mut e = eng();
    let o = run(&mut e, &script("r15"));
    assert_eq!(syls(&e), toks(&["ㄓㄢˋ"]));
    let list = items(&mut e, &o);
    assert_eq!(list.last().map(String::as_str), Some("504"));
}

/// #16: 10 then the tail ㄅㄟˋ (倍 is not the first word of that reading, so the row does not name the character).
#[test]
fn row16_a_hundred_and_one_is_ten_and_a_syllable() {
    let mut e = eng();
    let os = run_all(&mut e, &script("r16").replace(" Enter", ""));
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_0", "ㄅㄟˋ"]));
    assert_eq!(os[3].preedit, "10ㄅㄟ", "after the o: two digits, then the unfinished syllable");
}

/// #18 (golden row 14): 25 and Space: digits, and the Space a separator.
#[test]
fn row18_twenty_five_space() {
    let mut e = eng();
    run(&mut e, &script("r18"));
    assert_eq!(syls(&e), toks(&["_punct_2", "_punct_5", "_punct_ "]));
}

/// #30 (golden row 30): 2020 and Space.
#[test]
fn row30_year_and_space() {
    let mut e = eng();
    run(&mut e, &script("r30"));
    assert_eq!(syls(&e), toks(&["_punct_2", "_punct_0", "_punct_2", "_punct_0", "_punct_ "]));
}

/// #32: Backspace takes the last buffered key and scores again; the display equals a run that only had the first key.
#[test]
fn row32_backspace_in_the_buffer() {
    let mut e = eng();
    let os = run_all(&mut e, "1 2 BS BS");
    let first = run_all(&mut eng(), "1");
    assert_eq!(os[2].preedit, first[0].preedit, "after the first Backspace the buffer is the first key again");
    assert!(os[3].preedit.is_empty() && os[3].handled, "after the second the buffer is empty (and the key was ours)");
    assert!(syls(&e).is_empty());
}

/// #37: with 127 units, the fifth key of a run pushes the oldest key out as the 128th unit: the whole composition is sent, ending with that digit.
#[test]
fn row37_full_composition() {
    let mut e = eng();
    let os = run_all(&mut e, &script("r37"));
    let n = os.len();
    assert!(os[..n - 1].iter().all(|o| o.commit.is_empty()));
    let o = &os[n - 1];
    assert_eq!(o.commit.chars().count(), MAX_SYLLABLES);
    assert!(o.commit.ends_with('1') && o.commit.starts_with('，'));
    assert!(syls(&e).is_empty(), "the composition is empty: only the buffer is left");
    assert_eq!(o.preedit, "234ㄓ", "the buffer shows as the baseline scores 12345: 234, then the unfinished ㄓ");
}

/// #39: Down is a boundary; the window lists the row of the digit context, then the digit and its full-width form; choosing the latter fixes it.
#[test]
fn row39_down_after_digits() {
    let mut e = eng();
    let o = run(&mut e, &script("r39"));
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_0"]), "Down ended the run");
    let list = items(&mut e, &o);
    assert_eq!(&list[list.len() - 2..], ["0", "０"]);
    let row = &list[..list.len() - 2];
    assert!(!row.is_empty() && row.contains(&"年".to_string()), "the row of the digit context first: {row:?}");
    let o = pick_item(&mut e, list.len() - 1);
    assert_eq!(o.preedit, "1０");
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_0"]), "the reading stays");
}

/// docs/spec/english-mixed.md §7.7: after digits whose last keys could be a syllable, Down ends with that syllable's word that continues the text before; choosing it replaces the tokens.
#[test]
fn a36_the_syllable_of_the_last_digits() {
    let mut e = eng();
    let o = run(&mut e, "1 9 8 4 Down");
    let list = items(&mut e, &o);
    let n = list.len();
    assert_eq!(&list[n - 3..n - 1], ["4", "４"]);
    let word = list[n - 1].clone();
    assert!(word.chars().count() == 1 && word != "4", "the first word of ㄚˋ: {word}");
    let o = pick_item(&mut e, n - 1);
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_9", "ㄚˋ"]));
    assert_eq!(o.preedit, format!("19{word}"));
}

// ---------- switch, layout, learning ----------

/// #41: with the abbreviation composer on the digit keys are the keys of the slice before (a second unit opens).
#[test]
fn row41_abbreviation_excludes_digits() {
    let mut e = eng();
    e.set_abbreviation(true).unwrap();
    let o = run(&mut e, "1 2");
    assert_eq!(o.preedit, "ㄅㄉ");
    assert!(syls(&e).is_empty());
}

/// #42: the Eten engine behaves the same with the switch on and off (every output of the rows).
#[test]
fn row42_eten_ignores_the_switch() {
    let s = shared();
    let mk = |on: bool| {
        let mut e = Engine::with_lexicon(s.lex.clone(), Layout::Eten);
        e.set_lm(s.lm.clone(), s.capped.clone());
        e.set_digit_table(Some(s.table.clone()));
        e.set_english(on).unwrap();
        e
    };
    let (mut on, mut off) = (mk(true), mk(false));
    for (name, sc) in rows() {
        on.reset(ResetMode::Discard);
        off.reset(ResetMode::Discard);
        for t in sc.split_whitespace() {
            let (a, b) = (send(&mut on, t), send(&mut off, t));
            assert!(a == b, "{name} {t}: {} vs {}", line(&a), line(&b));
        }
    }
}

/// #43: a digit string after a re-picked word is the neighbour `^>_punct_num` in the learning key, whichever digit it is.
#[test]
fn row43_the_learning_key_of_a_digit_neighbour() {
    let mut found = false;
    for pick in 0..4 {
        let mut e = eng();
        e.set_learning(true);
        e.set_prediction(false).unwrap(); // no row items in front of the lexicon's words
        run(&mut e, &format!("{} {} Down", zh("ㄒㄧㄣ"), zh("ㄑㄧㄥˊ")));
        for _ in 0..pick {
            e.key(key_of("Right")).unwrap();
        }
        e.key(key_of("Enter")).unwrap();
        run(&mut e, "7 Enter");
        let ctxs: Vec<String> = e.learner().records().iter().map(|r| r.context.clone()).collect();
        assert!(ctxs.iter().all(|c| c != "^>_punct_7"), "the digit itself is never the key: {ctxs:?}");
        found |= ctxs.iter().any(|c| c == "^>_punct_num");
        if found {
            break;
        }
    }
    assert!(found, "a re-pick before a digit token is learned under ^>_punct_num");
}

// ---------- the prediction row after digits (docs/spec/english-mixed.md §7.6) ----------

/// (left, digits, symbols, [(word, score)]) of eval/golden/digits-pred.txt.
fn golden_pred() -> Vec<(String, String, String, Vec<(String, f64)>)> {
    let text = std::fs::read_to_string(root().join("eval/golden/digits-pred.txt")).unwrap();
    let mut out: Vec<(String, String, String, Vec<(String, f64)>)> = Vec::new();
    for l in text.lines().filter(|l| !l.starts_with("# ")) {
        let f: Vec<&str> = l.split('\t').collect();
        if f[0].starts_with("## ") {
            out.push((field(&f, "left=").into(), field(&f, "digits=").into(), field(&f, "syms=").into(), Vec::new()));
        } else {
            out.last_mut().unwrap().3.push((f[1].to_string(), f[2].parse().unwrap()));
        }
    }
    out
}

/// The keys of a prediction situation: the digits, then the key of the unfinished symbol (ㄩ: a key outside the alphabet).
fn pred_script(digits: &str, syms: &str) -> String {
    let mut v: Vec<String> = digits.chars().map(String::from).collect();
    v.extend(syms.chars().map(|c| Layout::Standard.key_of_symbol(c).unwrap().to_string()));
    v.join(" ")
}

/// The core function equals the Python `digit_row` on the 12 situations: words and score bits. Apple platforms only (as #49).
#[test]
fn predict_digits_matches_the_python_golden_bit_for_bit() {
    if !cfg!(target_vendor = "apple") {
        return;
    }
    let s = shared();
    let idx = s.capped.predict_index(&s.lm);
    let words = idx.digit_words(&s.table.all_words());
    let lam = core::lm::Profile::Chat.lambda();
    let g = golden_pred();
    assert_eq!(g.len(), 12);
    for (left, digits, syms, want) in &g {
        let key = context_key(left);
        let v = history(if key == "^" { "" } else { &key }, &s.lm);
        let units = if syms.is_empty() { Vec::new() } else { units_of(syms) };
        let got = predict_digits(idx, &s.lm, &s.table, &words, lam, v, &units, 9);
        let at = format!("{left}|{digits}|{syms}");
        assert_eq!(got.len(), want.len(), "{at}: length");
        for (i, (a, b)) in got.iter().zip(want).enumerate() {
            assert_eq!(a.0, b.0, "{at}: word {i}");
            assert_eq!(a.1.to_bits(), b.1.to_bits(), "{at}: score of {}", b.0);
        }
    }
}

/// #44, #45: the engine's prediction row after the digits equals the golden's words (it is the cursor start's row: no other start is queried).
#[test]
fn row44_row45_the_row_after_digits_is_the_golden_row() {
    let mut compared = 0;
    for (left, digits, syms, want) in golden_pred() {
        let mut e = eng();
        e.set_left_context(&left);
        let o = run(&mut e, &pred_script(&digits, &syms));
        let shown = format!("{digits}{}", if syms.is_empty() { String::new() } else { "ㄩ".into() });
        assert_eq!(o.preedit, shown, "{left}|{digits}|{syms}: the situation is digits (and the tail) on screen");
        let words: Vec<String> = want.iter().map(|w| w.0.clone()).collect();
        assert_eq!(o.candidates, words, "{left}|{digits}|{syms}");
        compared += 1;
    }
    assert_eq!(compared, 12);
    // #44's example: after 下午 and a 3 the row has 點.
    let mut e = eng();
    e.set_left_context("下午");
    assert!(run(&mut e, "3").candidates.contains(&"點".to_string()));
}

/// #45a: the digit situation with nothing shown as a digit: the row is today's, and choosing its first item leaves no digit token.
#[test]
fn row45a_choosing_a_row_item_with_only_a_tail_makes_no_digit_token() {
    let mut e = eng();
    let o = run(&mut e, "2");
    assert_eq!(o.preedit, "ㄉ");
    let first = o.candidates[0].clone();
    run(&mut e, "Tab");
    let o = run(&mut e, "Enter");
    assert!(syls(&e).iter().all(|s| !s.starts_with("_punct_")) && syls(&e).len() == first.chars().count(), "no digit token: {:?}", syls(&e));
    assert!(o.preedit.starts_with(&first));
}

/// #45b: digits shown and a tail: choosing the first item keeps the digits as tokens in front of the word.
#[test]
fn row45b_choosing_a_row_item_after_buffered_digits() {
    let mut e = eng();
    let o = run(&mut e, "1 0 m");
    assert_eq!(o.preedit, "10ㄩ");
    let first = o.candidates[0].clone();
    run(&mut e, "Tab");
    let o = run(&mut e, "Enter");
    let s = syls(&e);
    assert_eq!(&s[..2], ["_punct_1", "_punct_0"]);
    assert!(s.len() == 2 + first.chars().count() && s[2..].iter().all(|x| !x.starts_with("_punct_")), "{s:?}");
    assert_eq!(o.preedit, format!("10{first}"));
}

/// #45b, the tail made of buffered keys: 12345 shows 234 and the unfinished ㄓ (the 5 is still in the buffer); choosing the first item
/// makes tokens of the shown digits only, and the word replaces the ㄓ (no token for the 5).
#[test]
fn row45b_a_tail_that_is_still_in_the_buffer_is_consumed_not_flushed() {
    let mut e = eng();
    let o = run(&mut e, "1 2 3 4 5");
    assert_eq!(o.preedit, "1234ㄓ", "one token (the 1), 234 shown as digits, the 5 is the unfinished ㄓ");
    let first = o.candidates[0].clone();
    run(&mut e, "Tab");
    run(&mut e, "Enter");
    let s = syls(&e);
    assert_eq!(&s[..4], ["_punct_1", "_punct_2", "_punct_3", "_punct_4"], "{s:?}");
    assert!(s.len() == 4 + first.chars().count() && s[4..].iter().all(|x| !x.starts_with("_punct_")), "{s:?}");
}

/// #45c: digits in the buffer after two typed syllables: the row is the digit-context row only (no start at 下午).
#[test]
fn row45c_buffered_digits_count_as_tokens_for_the_long_starts() {
    let mut e = eng();
    run(&mut e, &format!("{} {}", zh("ㄒㄧㄚˋ"), zh("ㄨˇ")));
    let o = run(&mut e, "2");
    assert_eq!(o.preedit, "下午2");
    let g = golden_pred();
    let want: Vec<String> = g.iter().find(|r| r.0 == "下午" && r.1 == "2").unwrap().3.iter().map(|w| w.0.clone()).collect();
    assert_eq!(o.candidates, want);
}

/// #46 (golden rows 28 and 29): after 下午 the 2 and the 0 show as digits; the 3 makes the syllable ㄉㄢˇ (scored like the baseline).
#[test]
fn row46_digits_after_a_word() {
    let mut e = eng();
    e.set_left_context("下午");
    let os = run_all(&mut e, "2 0 3");
    assert_eq!((os[0].preedit.as_str(), os[1].preedit.as_str()), ("2", "20"));
    assert_eq!(syls(&e), toks(&["ㄉㄢˇ"]));
}

/// #47: turning the switch off with digits buffered makes them tokens (and the output says so); later keys are the old ones.
#[test]
fn row47_switch_off_with_a_buffer() {
    let mut e = eng();
    run(&mut e, "2 0 2 6");
    let o = e.set_english(false).unwrap();
    assert_eq!(o.preedit, "2026");
    assert_eq!(syls(&e).len(), 4);
    assert_eq!(run(&mut e, "1").preedit, "2026ㄅ", "a digit key is a Zhuyin key again");
    let mut e = eng();
    run(&mut e, "2 0 2 6");
    let o = e.set_abbreviation(true).unwrap();
    assert_eq!((o.preedit.as_str(), syls(&e).len()), ("2026", 4));
}

// ---------- the table is optional, the golden's header ----------

/// The golden files name the table and the models they were made with.
#[test]
fn goldens_name_the_files_they_were_made_with() {
    let table = std::fs::read(root().join("data/lexicon/digits.tsv")).unwrap();
    let sha = core::eval::sha256_hex(&table);
    for f in ["digits-score.txt", "digits-pred.txt"] {
        let text = std::fs::read_to_string(root().join("eval/golden").join(f)).unwrap();
        assert!(text.contains(&format!("digits.tsv sha256={sha}")), "{f}: the table changed; regenerate the golden on macOS");
    }
}

// ---------- regressions ----------

fn commas(n: usize) -> String {
    vec!["S-,"; n].join(" ")
}
fn all_commit(os: &[Output]) -> String {
    os.iter().map(|o| o.commit.as_str()).collect()
}
fn cmd_bs() -> Key {
    Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND }
}

/// the last unit (`MAX_SYLLABLES`) that a flushed digit sends does not take the previous key's unfinished tail along (the 5 still in `pend` as ㄓ).
#[test]
fn review_p2_1_the_last_unit_sends_no_stale_tail() {
    let mut e = eng();
    let os = run_all(&mut e, &format!("{} 1 2 3 4 5 8", commas(MAX_SYLLABLES - 2)));
    assert!(os[os.len() - 2].preedit.ends_with("234ㄓ"), "premise: the tail of the 5 is on screen before the 8");
    let o = os.last().unwrap();
    assert_eq!(o.commit, format!("{}12", "，".repeat(MAX_SYLLABLES - 2)), "{:?}", o.commit);
    assert!(!o.commit.contains('ㄓ') && !o.preedit.contains('ㄓ'));
    assert_eq!(o.preedit, "3458", "the rest of the buffer, shown as the baseline scores it");
    // Space then Enter behind 1 2 3 4 5: nothing but the keys typed (the ㄓ of the 5 is a digit key, not a syllable that was finished).
    let mut e = eng();
    let os = run_all(&mut e, &format!("{} 1 2 3 4 5 _ Enter", commas(MAX_SYLLABLES - 2)));
    let all = all_commit(&os);
    assert!(!all.contains('ㄓ'), "{all:?}");
    assert!(all.starts_with(&"，".repeat(MAX_SYLLABLES - 2)) && all.contains("12345"), "{all:?}");
    // docs/spec/english-mixed.md §7.5 (was: no ㄓ either): Enter sends what the screen shows, the ㄓ of the 5 included.
    let mut e = eng();
    let os = run_all(&mut e, &format!("{} 1 2 3 4 5 Enter", commas(MAX_SYLLABLES - 2)));
    let shown = &os[os.len() - 2].preedit;
    assert!(shown.ends_with("234ㄓ"), "premise: {shown:?}");
    assert_eq!(all_commit(&os), format!("{}{}", "，".repeat(MAX_SYLLABLES - 2), shown.trim_start_matches('，')), "{:?}", all_commit(&os));
}

/// Enter ends a run whose flush reaches `MAX_SYLLABLES` while more of the buffer is left: everything is sent, nothing stays behind.
#[test]
fn review_p2_2_enter_sends_the_rest_of_the_buffer_after_the_last_unit() {
    let mut e = eng();
    let os = run_all(&mut e, &format!("{} 1 2 3 4 Enter", commas(MAX_SYLLABLES - 2)));
    let o = os.last().unwrap();
    assert_eq!(all_commit(&os), format!("{}1234", "，".repeat(MAX_SYLLABLES - 2)));
    assert_eq!(o.preedit, "");
    assert!(syls(&e).is_empty());
}

/// ⌘⌫ on a row item of the window after `8 4 _` rebuilds the list; the digits (docs/spec/english-mixed.md §7.7) stay its last item, so the last lexicon item
/// is still a lexicon item.
#[test]
fn review_p3_1_forget_in_the_window_keeps_the_digits_item() {
    let mut e = eng();
    let o = run(&mut e, "8 4 _");
    let list = items(&mut e, &o);
    assert_eq!(list.last().map(String::as_str), Some("84"));
    assert!(list.len() > 5, "premise: row items before the lexicon's: {list:?}");
    // Select a multi-char row item (not a 1-char lexicon entry of ㄚˋ) so forgetting it removes one item from the window.
    if list.first().is_some_and(|w| w.chars().count() == 1) {
        e.key(Key::new(KeyKind::Right)).unwrap();
    }
    let o = e.key(cmd_bs()).unwrap();
    let after = items(&mut e, &o);
    assert_eq!(after.last().map(String::as_str), Some("84"), "{after:?}");
    assert_eq!(after.len() + 1, list.len(), "one row item gone: {after:?}");
    // Choosing the word before the digits item is the lexicon's candidate, not the other reading.
    let at = after.iter().rposition(|w| w.chars().count() == 1 && w != "84").expect("a single-character lexicon item");
    assert_eq!(at, after.len() - 2, "must pick the last lexicon item immediately before 84: {after:?}");
    let o = e.pick(at).unwrap().unwrap();
    assert_eq!(syls(&e), toks(&["ㄚˋ"]), "{:?}", o.preedit);
    assert_eq!(o.preedit, after[at]);
}

/// a mouse pick on the prediction row ends the "digits of the syllable that just closed" reading: the Space after it lists no `84`.
#[test]
fn review_p3_2_a_row_pick_clears_the_digits_of_the_last_syllable() {
    let mut e = eng();
    let o = run(&mut e, "8 4");
    assert_eq!(syls(&e), toks(&["ㄚˋ"]));
    assert!(!o.candidates.is_empty(), "premise: a prediction row");
    let word = o.candidates[0].clone();
    let o = e.pick(0).unwrap().unwrap();
    assert!(o.preedit.starts_with(&word));
    let o = run(&mut e, "_");
    assert!(!o.candidates.is_empty() && !o.candidates.contains(&"84".to_string()), "{:?}", o.candidates);
    assert_ne!(items(&mut e, &o).last().map(String::as_str), Some("84"));
}

/// a row item chosen after buffered digits is learned under the same key as after the digits became tokens (SENTINEL, the digits are
/// not Han), not under the word in front of them.
#[test]
fn review_p3_3_the_learning_key_of_an_item_after_buffered_digits() {
    let learned = |digits: &str| -> Vec<String> {
        let mut e = eng();
        e.set_learning(true);
        run(&mut e, &format!("{} {}", zh("ㄒㄧㄚˋ"), zh("ㄨˇ")));
        let o = run(&mut e, digits);
        assert!(!o.candidates.is_empty() && o.preedit.starts_with("下午"), "{:?}", o.preedit);
        run(&mut e, "Tab");
        run(&mut e, "Enter");
        run(&mut e, "Enter");
        e.learner().records().iter().map(|r| r.context.clone()).collect()
    };
    // The 2 is still in the buffer (shown as a digit): the item sits behind it.
    let buffered = learned("2");
    // Under the sentinel key a one-character item (the first item is one) teaches nothing, so the right answer here is no record at all.
    assert!(buffered.iter().all(|c| !c.starts_with("下午")), "the word before the digits is not the key: {buffered:?}");
}

/// A provisional digit score must not turn ㄅ into "10" while the user is still typing ㄅㄢ.
#[test]
fn a_complete_digit_row_reading_stays_phonetic_until_the_next_key() {
    let mut e = eng();
    e.set_prediction(true).unwrap();
    for scheme in 0..=2 {
        e.set_key_scheme(scheme).unwrap();
        for prefix in ["", "S-o S-k _", "s u 3 c l 3"] {
            e.reset(ResetMode::Discard);
            let before = if prefix.is_empty() { String::new() } else { run(&mut e, prefix).preedit };
            let o = run(&mut e, "1 0");
            assert_eq!(o.preedit, format!("{before}ㄅㄢ"), "scheme={scheme}");
            assert_eq!(e.pending_units(), ["ㄅㄢ"]);
            assert_eq!(e.unfinished_span(), (before.encode_utf16().count() as u32, 2));
            assert!(o.commit.is_empty() && o.english_run_utf16_len == 0);
            assert_eq!(e.digits_shown(), 0);
            assert_eq!(run(&mut e, "BS").preedit, format!("{before}ㄅ"));
            assert_eq!(run(&mut e, "0 _").preedit, format!("{before}班"));
        }
    }
    for (keys, reading) in [("1 0 3", "ㄅㄢˇ"), ("1 0 4", "ㄅㄢˋ")] {
        e.reset(ResetMode::Discard);
        run(&mut e, keys);
        assert_eq!(e.syllables(), [reading]);
    }
    e.reset(ResetMode::Discard);
    assert_eq!(run(&mut e, "1 0 0 BS").preedit, "ㄅㄢ");
}

#[test]
fn phonetic_preview_does_not_consume_numbers_or_force_a_tone() {
    let mut e = eng();
    for (keys, number) in [("1 0", "10"), ("1 0 0", "100"), ("1 0 . 5", "10.5"), ("1 0 / 2", "10/2"), ("2 0 2 6", "2026"), ("1 0 2 4", "1024")] {
        assert_eq!(run(&mut e, &format!("{keys} Enter")).commit, number);
    }
    e.set_left_context("第");
    assert_eq!(run(&mut e, "1 0").preedit, "10");
    assert_eq!(run(&mut e, "Enter").commit, "10");
    e.set_left_context("");
    e.set_english_raw_preedit(true).unwrap();
    assert_eq!(run(&mut e, "1 0").preedit, "10");
    assert_eq!(run(&mut e, "_").preedit, "班");
    e.reset(ResetMode::Discard);
    e.set_english_raw_preedit(false).unwrap();
    e.set_ascii(true).unwrap();
    assert_eq!(run(&mut e, "1 0 Enter").commit, "10");
}

/// ↑ is not in docs/spec/english-mixed.md §7.4's list of boundary keys; behind an unfinished syllable it changes nothing today, so it changes nothing in a run.
#[test]
fn review_p4_1_up_does_nothing_in_a_run() {
    let mut e = eng();
    let before = run(&mut e, "1 0");
    let o = run(&mut e, "Up");
    assert!(o.handled && o.commit.is_empty());
    assert_eq!((o.preedit.as_str(), o.cursor_utf16), (before.preedit.as_str(), before.cursor_utf16));
    assert!(syls(&e).is_empty(), "no token was made: {:?}", syls(&e));
    assert!(e.digits_typed().is_some(), "the run is still open");
    // The same key with the feature off, behind an unfinished syllable: handled, nothing changes.
    let mut off = make(true, false);
    let before = run(&mut off, "1 0");
    let o = run(&mut off, "Up");
    assert!(o.handled && o.commit.is_empty() && o.preedit == before.preedit);
}

/// the digits of a syllable that just closed do not survive turning the switch off and on (or the abbreviation composer on and off).
#[test]
fn review_p4_2_settings_clear_the_last_digits() {
    let list_after = |toggle: &dyn Fn(&mut Engine)| -> Vec<String> {
        let mut e = eng();
        run(&mut e, "8 4");
        toggle(&mut e);
        let o = run(&mut e, "_");
        items(&mut e, &o)
    };
    for (name, t) in [
        ("english off/on", Box::new(|e: &mut Engine| {
            e.set_english(false).unwrap();
            e.set_english(true).unwrap();
        }) as Box<dyn Fn(&mut Engine)>),
        ("abbreviation on/off", Box::new(|e: &mut Engine| {
            e.set_abbreviation(true).unwrap();
            e.set_abbreviation(false).unwrap();
            e.set_english(true).unwrap();
        })),
    ] {
        let l = list_after(&*t);
        assert!(!l.is_empty() && !l.contains(&"84".to_string()), "{name}: {l:?}");
    }
}

// ---------- docs/spec/english-mixed.md §7.5: Down, Enter and Shift+Enter end the run as the screen shows it ----------

/// docs/spec/english-mixed.md §7.5: `1` alone shows as ㄅ; Down opens the list of the unfinished ㄅ, the same one the engine without the feature opens.
#[test]
fn a12_down_on_a_lone_key_opens_the_list_of_the_unfinished_syllable() {
    let mut e = eng();
    let shown = run(&mut e, "1");
    assert_eq!(shown.preedit, "ㄅ", "premise: the screen shows the Zhuyin");
    let o = run(&mut e, "Down");
    let mut off = make(true, false);
    run(&mut off, "1");
    let want = run(&mut off, "Down");
    assert!(!want.candidates.is_empty(), "premise: the list of ㄅ");
    assert_eq!((o.candidates.clone(), o.total, o.selected, o.preedit.clone()), (want.candidates.clone(), want.total, want.selected, want.preedit.clone()));
    assert_eq!(items(&mut e, &o), items(&mut off, &want));
    assert!(syls(&e).is_empty(), "no digit token was made: {:?}", syls(&e));
}

/// docs/spec/english-mixed.md §7.5: `2` alone shows as ㄉ; Enter sends what the screen showed, not "2".
#[test]
fn a12_enter_on_a_lone_key_sends_what_the_screen_showed() {
    let mut e = eng();
    let shown = run(&mut e, "2");
    assert_eq!(shown.preedit, "ㄉ", "premise");
    let o = run(&mut e, "Enter");
    assert_eq!(o.commit, shown.preedit);
    assert_ne!(o.commit, "2");
    assert!(syls(&e).is_empty() && o.preedit.is_empty());
}

/// docs/spec/english-mixed.md §7.5: with t = 0 (all digits on the screen) nothing changes.
#[test]
fn a12_enter_on_digits_on_the_screen_sends_the_digits() {
    assert_eq!(typed("2 0 2 6 Enter"), "2026");
}

/// docs/spec/english-mixed.md §7.5: the screen shows digits and then a Zhuyin tail; Enter sends exactly that, Down turns the digits into tokens and lists the tail.
#[test]
fn a12_digits_then_a_tail_on_the_screen() {
    let mut e = eng();
    let shown = run(&mut e, "1 2 3 4 5");
    assert!(shown.preedit.starts_with("1234") && shown.preedit.ends_with('ㄓ'), "premise: digits then a tail: {:?}", shown.preedit);
    let o = run(&mut e, "Enter");
    assert_eq!(o.commit, shown.preedit);
    assert!(syls(&e).is_empty() && o.preedit.is_empty());

    let mut e = eng();
    let shown = run(&mut e, "1 2 3 4 5");
    let o = run(&mut e, "Down");
    assert_eq!(syls(&e), toks(&["_punct_1", "_punct_2", "_punct_3", "_punct_4"]), "the digit part became tokens");
    assert!(!o.candidates.is_empty(), "the list of the tail");
    assert!(o.preedit.starts_with("1234") && o.preedit.ends_with('ㄓ'), "{:?} (was {:?})", o.preedit, shown.preedit);
}

#[test]
fn option_backspace_removes_the_zhuyin_tail_before_the_open_digit_run() {
    let mut e = eng();
    let delete = Key { modifiers: MOD_OPTION, ..Key::new(KeyKind::Backspace) };
    assert_eq!(run(&mut e, "1 2 3 4 5").preedit, "1234ㄓ");
    let tail = e.key(delete).unwrap();
    assert!(tail.handled && tail.commit.is_empty());
    assert_eq!(tail.preedit, "1234");
    let digits = e.key(delete).unwrap();
    assert!(digits.handled && digits.commit.is_empty() && digits.preedit.is_empty());
    assert!(!e.key(delete).unwrap().handled);
    assert_eq!(run(&mut e, "2 Enter").commit, "ㄉ");
}

#[test]
fn raw_display_shows_raw_digits_without_losing_the_phonetic_tail() {
    for boundary in ["Enter", "S-Enter", "Down", "reset"] {
        let mut e = eng();
        e.set_english_raw_preedit(true).unwrap();
        let shown = run(&mut e, "1 2 3 4 5");
        assert_eq!(shown.preedit, "12345", "boundary={boundary}");
        assert_eq!(e.pending_units(), ["ㄓ"]);
        assert_eq!(e.unfinished_span(), (4, 1));
        let out = match boundary {
            "reset" => e.reset(ResetMode::Commit),
            "S-Enter" => e.key(Key { kind: KeyKind::Enter, ch: '\0', modifiers: MOD_SHIFT }).unwrap(),
            "Down" => {
                let out = run(&mut e, "Down");
                assert_eq!(out.preedit, shown.preedit);
                assert!(!out.candidates.is_empty());
                run(&mut e, "Esc Enter")
            }
            _ => run(&mut e, "Enter"),
        };
        assert_eq!(out.commit, shown.preedit, "boundary={boundary}");
        assert!(out.preedit.is_empty());
    }
}

#[test]
fn raw_digit_display_preserves_chinese_confirmation_candidates_and_resets() {
    let mut base = eng();
    let confirmed = run(&mut base, "5 0 4").preedit;
    assert_eq!(base.syllables(), ["ㄓㄢˋ"]);
    base.reset(ResetMode::Discard);
    let expected_row = run(&mut base, "1 2 3 4 5 Down");
    assert!(!expected_row.candidates.is_empty());
    let picked = base.pick(0).unwrap().unwrap().preedit;
    let mut e = eng();
    e.set_english_raw_preedit(true).unwrap();
    assert_eq!(run(&mut e, "5 0 4").preedit, confirmed, "a confirmed syllable still uses the same Chinese decoder");
    assert_eq!(e.syllables(), ["ㄓㄢˋ"]);
    e.reset(ResetMode::Discard);
    let row = run(&mut e, "1 2 3 4 5 Down");
    assert_eq!(row.preedit, "12345");
    assert_eq!(row.candidates, expected_row.candidates, "raw display must not change the numeric tail's candidates");
    assert_eq!(e.pick(0).unwrap().unwrap().preedit, picked);
    e.reset(ResetMode::Discard);
    run(&mut e, "1 2 3 4 5 Esc");
    assert_eq!(e.pending_units(), Vec::<String>::new());
    run(&mut e, "Enter");
    assert_eq!(run(&mut e, "s u 3").preedit, "你", "the numeric origin is cleared with the old tail");
}

/// docs/spec/english-mixed.md §7.5: Shift+Enter sends the shown string (rule 12b) and passes the key through.
#[test]
fn a12_shift_enter_sends_the_shown_string_and_passes_through() {
    let mut e = eng();
    let shown = run(&mut e, "1 2 3 4 5");
    let o = run(&mut e, "S-Enter");
    assert_eq!(o.commit, shown.preedit);
    assert!(!o.handled);
    assert!(syls(&e).is_empty());
}

/// The digits goldens are made on macOS by reference/proto/golden_digits.py, and their bit-for-bit checks run only on macOS (the Windows
/// machine's WSL skips them). Their headers record the SHA-256 of every input file (models, lexicon, digits.tsv): a file changed since the
/// golden was made fails here on every platform, with the command that remakes it (docs/spec/decoder.md §2.3: overlay-add.tsv gained 7 rows and only
/// the macOS CI noticed).
#[test]
fn digits_goldens_were_made_from_the_current_inputs() {
    let lexicon_files = ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv"];
    for g in ["digits-score.txt", "digits-pred.txt", "digits-reorder.txt"] {
        let text = std::fs::read_to_string(root().join("eval/golden").join(g)).unwrap();
        let mut seen = Vec::new();
        for line in text.lines().take_while(|l| l.starts_with('#')) {
            let toks: Vec<&str> = line.trim_start_matches('#').split_whitespace().collect();
            for w in toks.windows(2) {
                let Some(want) = w[1].strip_prefix("sha256=") else { continue };
                let dir = if line.starts_with("# models:") { "data/lm" } else { "data/lexicon" };
                let got = core::eval::sha256_hex(&std::fs::read(root().join(dir).join(w[0])).unwrap());
                assert_eq!(
                    got, want,
                    "eval/golden/{g} was made from another {dir}/{}: remake all three on macOS with `python3 reference/proto/golden_digits.py --table \
                     data/lexicon/digits.tsv --theta 3 --out eval/golden/digits-score.txt`, the same with `--pred --out eval/golden/digits-pred.txt` and with `--reorder --out eval/golden/digits-reorder.txt`",
                    w[0]
                );
                seen.push(w[0].to_string());
            }
        }
        for f in lexicon_files.iter().chain(&["digits.tsv", "bigram.sjlm", "classes.sjc", "kn.sjkn"]) {
            assert!(seen.iter().any(|s| s == f), "eval/golden/{g}: the header records no hash of {f}");
        }
    }
}

// ---------- reversal-digits (docs/spec/english-mixed.md §4.2, §7.3, §7.4): the engine as the App builds it ----------
//
// The tests above build `Engine::with_lexicon` (no packs, nothing the App adds); these use `Engine::new` + `load_lm` and the App's defaults for English
// mixing (mixing on, overwrite off, key order on, reversal guard on).

fn app() -> Engine {
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    e.set_english_overwrite(false).unwrap();
    e
}

/// What one key left on the screen: the preedit, then `｜`, then the composition's units (blank separated).
fn shot(e: &Engine, o: &Output) -> String {
    format!("{}｜{}", o.preedit, e.syllables().join(" "))
}

/// A fresh composition after `left` (the text before the cursor), the script's keys; the shot after each key.
fn shots(e: &mut Engine, left: &str, script: &str) -> Vec<String> {
    e.reset(ResetMode::Discard);
    e.set_left_context(left);
    let mut out = Vec::new();
    for t in script.split_whitespace() {
        let o = send(e, t);
        out.push(shot(e, &o));
    }
    out
}

/// The preedits only, and everything committed along the way.
fn screens(e: &mut Engine, left: &str, script: &str) -> (Vec<String>, String) {
    e.reset(ResetMode::Discard);
    e.set_left_context(left);
    let (mut pre, mut commit) = (Vec::new(), String::new());
    for t in script.split_whitespace() {
        let o = send(e, t);
        commit.push_str(&o.commit);
        pre.push(o.preedit);
    }
    (pre, commit)
}

#[test]
fn a_medial_typed_after_the_final_still_belongs_to_the_syllable() {
    let mut e = app();
    for scheme in 0..=2 {
        e.set_key_scheme(scheme).unwrap();
        for (keys, prefix, full, expected) in [
            ("2 . u _", "ㄉㄡ", "ㄉㄧㄡ", "丟"),
            ("1 / u _", "ㄅㄥ", "ㄅㄧㄥ", "冰"),
            ("2 / j _", "ㄉㄥ", "ㄉㄨㄥ", "東"),
            ("5 0 j _", "ㄓㄢ", "ㄓㄨㄢ", "專"),
        ] {
            let (pre, sent) = screens(&mut e, "", keys);
            assert_eq!(&pre[1..], &[prefix, full, expected], "{keys} scheme={scheme}");
            assert!(sent.is_empty());
        }
        for order in ["2 j 0", "2 0 j"] {
            for (tone, reading) in [("_", "ㄉㄨㄢ"), ("3", "ㄉㄨㄢˇ"), ("4", "ㄉㄨㄢˋ")] {
                let (pre, sent) = screens(&mut e, "", &format!("{order} {tone}"));
                assert_eq!(pre[2], "ㄉㄨㄢ", "{order} scheme={scheme}");
                assert_eq!(e.syllables(), [reading], "{order} {tone} scheme={scheme}");
                assert!(sent.is_empty());
                if tone == "_" {
                    assert_eq!(pre[3], "端");
                }
            }
        }
    }
    for (keys, reading) in [("1 0 u _", "ㄅㄧㄢ"), ("2 0 u 3", "ㄉㄧㄢˇ"), ("5 0 j _", "ㄓㄨㄢ")] {
        screens(&mut e, "", keys);
        assert_eq!(e.syllables(), [reading], "{keys}");
    }
    let (pre, _) = screens(&mut e, "", "2 0 j BS j _");
    assert_eq!(pre, ["ㄉ", "ㄉㄢ", "ㄉㄨㄢ", "ㄉㄢ", "ㄉㄨㄢ", "端"]);
    screens(&mut e, "", "s u 3 c l 3 2 0 j _");
    assert_eq!(e.syllables(), ["ㄋㄧˇ", "ㄏㄠˇ", "ㄉㄨㄢ"]);
    e.set_prediction(true).unwrap();
    e.reset(ResetMode::Discard);
    let ordered = run(&mut e, "2 j 0 Down");
    e.reset(ResetMode::Discard);
    let reordered = run(&mut e, "2 0 j Down");
    assert!(!ordered.candidates.is_empty());
    assert_eq!(reordered.candidates, ordered.candidates);
    assert_eq!(reordered.preedit, ordered.preedit);
}

#[test]
fn reordered_medials_leave_real_numbers_and_explicit_modes_alone() {
    let mut e = app();
    for (left, keys, expected) in [
        ("", "2 0 j i 3", "20我"), ("", "2 0 u 4", "20億"),
        ("", "2 0 2 6 s u 0 6", "2026年"), ("", "9 2 u 0 3", "9點"),
        ("", "2 0 0 j _", "200屋"), ("第", "2 0 j _", "20屋"),
        ("", "0 2 j _", "0督"), ("", "0 j 2 _", "0督"), ("", "1 2 0 j _", "120屋"),
        ("", "2 8 u 3", "28以"), ("", "2 0 j 0 4", "20萬"),
    ] {
        let (pre, _) = screens(&mut e, left, keys);
        assert_eq!(pre.last().unwrap(), expected, "{left} {keys}");
    }
    e.set_english_raw_preedit(true).unwrap();
    let (pre, _) = screens(&mut e, "", "2 0 j _");
    assert_eq!(pre[2], "20j");
    assert_eq!(pre[3], "端");
    e.set_english_raw_preedit(false).unwrap();
    e.set_english_reversal_guard(false).unwrap();
    assert_eq!(screens(&mut e, "", "2 0 j _").0[3], "20屋");
}

/// A hurried syllable (two keys swapped) that starts on a digit-alphabet key reads as the syllable the person meant, every key's screen included.
/// Pinned, not wished away: the three at the sentence start that stay numbers (the next test).
#[test]
fn hurried_syllables_are_read_as_typed_in_order() {
    let mut e = app();
    for (left, keys, want, units) in [
        ("", ". u 3", vec![".", ".ㄧ", "有"], "ㄧㄡˇ"),
        ("我", ". u 3", vec!["ㄡ", ".ㄧ", "有"], "ㄧㄡˇ"),
        ("", ". w 6", vec![".", ".ㄊ", "頭"], "ㄊㄡˊ"),
        ("", "8 w _", vec!["8", "8ㄊ", "他"], "ㄊㄚ"),
        ("", "5 / j _", vec!["ㄓ", "ㄓㄥ", "ㄓㄨㄥ", "中"], "ㄓㄨㄥ"),
        ("", "/ 5 4", vec!["/", "/5", "正"], "ㄓㄥˋ"),
        ("", "8 q 6", vec!["8", "8ㄆ", "爬"], "ㄆㄚˊ"),
        ("", "2 i j 6", vec!["ㄉ", "2ㄛ", "2ㄨㄛ", "奪"], "ㄉㄨㄛˊ"),
        ("", "q 6 8", vec!["ㄆ", "q6", "爬"], "ㄆㄚˊ"), // T: the tone key came a place early
    ] {
        let (pre, _) = screens(&mut e, left, keys);
        assert_eq!(pre, want, "{keys} after {left:?}");
        assert_eq!(e.syllables(), [units.to_string()], "{keys} after {left:?}");
        assert!(e.english_reverted().is_none(), "{keys}: the last key reverted");
    }
    // After a syllable of the same composition (the text before the run is the composition's own).
    let mut e = app();
    let (pre, _) = screens(&mut e, "", "j i 3 . u 3");
    assert_eq!(pre.last().unwrap(), "我有");
    assert_eq!(e.syllables(), ["ㄨㄛˇ", "ㄧㄡˇ"]);
}

/// Known and pinned (docs/spec/english-mixed.md §14): at the sentence start the context says digits, the price of the column order is too high.
#[test]
fn hurried_syllables_that_stay_numbers_at_the_sentence_start() {
    let mut e = app();
    for (keys, last, units) in [("9 y 4", "9自", "_punct_9 ㄗˋ"), ("2 0 u 4", "20億", "_punct_2 _punct_0 ㄧˋ"), ("0 1 4", "014", "")] {
        let (pre, _) = screens(&mut e, "", keys);
        assert_eq!(pre.last().unwrap(), last, "{keys}");
        assert_eq!(e.syllables().join(" "), units, "{keys}");
    }
}

/// A number and the Chinese after it stay a number and Chinese (what the column order must not eat).
#[test]
fn a_number_before_chinese_stays_a_number() {
    let mut e = app();
    for (keys, text) in [
        ("8 s u 0 6", "8年"), ("8 e k 7", "8個"), ("9 2 u 0 3", "9點"), ("2 0 2 6 s u 0 6", "2026年"), ("8 g 4", "8是"), ("9 h 4", "9次"), ("3 . 5", "3.5"),
        ("9 5 5 k 6", "95折"), (". . .", "..."), ("- -", "--"), ("1 / 2", "1/2"),
    ] {
        let (pre, _) = screens(&mut e, "", keys);
        assert_eq!(pre.last().unwrap(), text, "{keys}");
    }
    // The four keys of a year are still in the run's buffer; Enter sends them.
    let (_, commit) = screens(&mut e, "", "1 9 8 4 Enter");
    assert_eq!(commit, "1984");
}

/// A is the guard's: with `english_key_order` off and the guard on, `. u 3` and `8 w ␣` still read as the syllable; T needs the revert that the switch
/// turns off, so `q 6 8` does what it did before (the fixture below holds that line).
#[test]
fn the_rejoin_does_not_depend_on_the_key_order_switch() {
    let mut e = app();
    e.set_english_key_order(false).unwrap();
    for (keys, want) in [(". u 3", "有"), ("8 w _", "他")] {
        let (pre, _) = screens(&mut e, "", keys);
        assert_eq!(pre.last().unwrap(), want, "{keys} with the key-order switch off");
    }
}

/// The baseline's outputs (the engine before this change) for the scripts of this feature, per key: `preedit|units|commit|candidates|run length`
/// (`core/tests/fixtures/reversal-guard-off.tsv`, made at 98385de9 with the same `app()`). With the guard off every key is the baseline's, with the key order on
/// and off; with the guard on and the key order off the `q 6 8` family (T needs the key-order revert, which that switch turns off); with both on the five
/// lines T must not turn into Chinese (`q 6 g`, `q 6 m`, `S-A 3 o`, `c p ␣`, `q 6 z 8`).
#[test]
fn with_the_guard_off_every_key_is_the_baselines() {
    let text = std::fs::read_to_string(root().join("core/tests/fixtures/reversal-guard-off.tsv")).unwrap();
    let (mut lines, mut keys) = (0, 0);
    let mut e = app();
    // The baselines are the engine's before the one-letter rows of the mixed-word table: with them Shift+A alone shows the row of docs/spec/prediction.md §3.5
    // (`A咖`), which is the only difference from the fixture (the first key of the seven `S-A` lines). The table here is the shipped one without
    // the rows whose English part is one letter, so every key is compared as the fixture recorded it.
    let table = std::fs::read_to_string(root().join("data/lexicon/mixed-words.tsv")).unwrap();
    let old: String = table.lines().filter(|l| l.starts_with('#') || !l.split('\t').next().is_some_and(|e| e.len() == 1)).map(|l| format!("{l}\n")).collect();
    assert!(old.len() < table.len() && e.set_mixed_words(&old), "premise: the shipped table has one-letter rows, and loads without them");
    e.set_english_complete(false); // nor had it the English completions of that row
    // The baselines are the engine's before third-tone sandhi: with it on, `finish_syllable` accepts ㄨㄛˊ typed `i j 6` after the digit 2 (docs/spec/keys-and-composition.md §3.3).
    e.set_tone3(false).unwrap();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let (guard, key_order) = match f[0] {
            "guard_off_key_order_on" => (false, true),
            "guard_off_key_order_off" => (false, false),
            "guard_on_key_order_off" => (true, false),
            "guard_on_key_order_on_t_negatives" => (true, true),
            c => panic!("unknown configuration {c}"),
        };
        e.set_english_reversal_guard(guard).unwrap();
        e.set_english_key_order(key_order).unwrap();
        e.reset(ResetMode::Discard);
        e.set_left_context(f[1]);
        for (tok, want) in f[2].split_whitespace().zip(&f[3..]) {
            let o = send(&mut e, tok);
            let got = format!("{}|{}|{}|{}|{}", o.preedit, e.syllables().join(" "), o.commit, o.candidates.join(","), o.english_run_utf16_len);
            assert_eq!(&got, want, "{} {:?} key {tok} of {}", f[0], f[1], f[2]);
            keys += 1;
        }
        lines += 1;
    }
    assert!(lines > 50 && keys > 250, "{lines} lines, {keys} keys");
}

/// Rule 1 and rule 5q pass a key on without touching anything: the late tokens survive it, the syllable is read as if it had not been pressed.
#[test]
fn a_key_that_is_passed_on_keeps_the_late_tokens() {
    let mut e = app();
    let plain: Vec<Output> = {
        e.reset(ResetMode::Discard);
        ". u 3".split_whitespace().map(|t| send(&mut e, t)).collect()
    };
    let plain_last = line(plain.last().unwrap());
    for pass in ["Cmd-c", "PgDn"] {
        e.reset(ResetMode::Discard);
        let mut outs: Vec<(Output, String)> = Vec::new();
        for t in format!(". u {pass} 3").split_whitespace() {
            let o = send(&mut e, t);
            let s = shot(&e, &o);
            outs.push((o, s));
        }
        assert_eq!(outs[1].1, ".ㄧ｜_punct_.", "{pass}");
        let third = &outs[2];
        assert!(!third.0.handled && third.0.commit.is_empty(), "{pass} is passed on");
        assert_eq!(third.1, outs[1].1, "{pass}: the screen and the units are the second key's");
        assert_eq!(line(&outs[3].0).split('|').skip(1).collect::<Vec<_>>(), plain_last.split('|').skip(1).collect::<Vec<_>>(), "{pass}: the fourth key");
        assert_eq!(outs[3].1, "有｜ㄧㄡˇ", "{pass}");
    }
}

/// Every other key lets the late tokens go: after the third key `late` is empty and the tone key reads what is on the screen. Each row is the keys of
/// `. u X 3` and the screen and units after each (the baseline's, measured at 98385de9).
#[test]
fn any_other_key_makes_the_late_tokens_final() {
    let mut e = app();
    for (script, want) in [
        (". u BS 3", vec![".｜", ".ㄧ｜_punct_.", ".｜_punct_.", ".3｜_punct_. _punct_3"]),
        (". u Left Right 3", vec![".｜", ".ㄧ｜_punct_.", ".ㄧ｜_punct_.", ".ㄧ｜_punct_.", ".以｜_punct_. ㄧˇ"]),
        (". u Esc 3", vec![".｜", ".ㄧ｜_punct_.", ".｜_punct_.", ".3｜_punct_. _punct_3"]),
        (". u [ 3", vec![".｜", ".ㄧ｜_punct_.", ".「｜_punct_. _punct_「", ".「3｜_punct_. _punct_「 _punct_3"]),
        (". u S-1 3", vec![".｜", ".ㄧ｜_punct_.", ".！｜_punct_. _punct_！", ".！3｜_punct_. _punct_！ _punct_3"]),
        (". u S-A 3", vec![".｜", ".ㄧ｜_punct_.", ".uA｜_punct_.", ".uA3｜_punct_."]),
        (". u @commit 3", vec![".｜", ".ㄧ｜_punct_.", "｜", "3｜_punct_3"]),
    ] {
        let got = shots(&mut e, "", script);
        assert_eq!(got, want, "{script}");
        // `late` is empty after the third key (the one before the tone key; for the arrow keys the key after the pair).
        let mut f = app();
        f.reset(ResetMode::Discard);
        let toks: Vec<&str> = script.split_whitespace().collect();
        for t in &toks[..toks.len() - 1] {
            send(&mut f, t);
        }
        assert_eq!(f.late_keys(), "", "{script}: late tokens left");
    }
    // The run of an English letter keeps its length through the tone key (the engine's English run, not the digit layer).
    let mut e = app();
    e.reset(ResetMode::Discard);
    let lens: Vec<u32> = ". u S-A 3".split_whitespace().map(|t| send(&mut e, t).english_run_utf16_len).collect();
    assert_eq!(lens, [0, 0, 2, 3]);
}

/// Two late keys and the next key only hits the first one's column: `1 . u s ␣` (the baseline's last key gives `1.us`).
#[test]
fn two_late_keys_and_the_next_key_hits_one_column() {
    let mut e = app();
    let got = shots(&mut e, "", "1 . u s _");
    assert_eq!(
        got,
        ["ㄅ｜", "1.｜", "1.ㄧ｜_punct_1 _punct_.", "1.ㄋㄧ｜_punct_1 _punct_.", "1妞｜_punct_1 ㄋㄧㄡ"]
    );
    // `late` after the `s`: only the `.` is left (the `1` is a digit for good).
    e.reset(ResetMode::Discard);
    for t in ["1", ".", "u"] {
        send(&mut e, t);
    }
    assert_eq!(e.late_keys(), "1.");
    send(&mut e, "s");
    assert_eq!(e.late_keys(), ".");
}

/// 127 units in the composition and a late token that is the 128th unit: the key that makes it sends the whole composition, nothing is lost and the
/// syllable is not rejoined (the token is no longer in the composition). 126 units: the rejoin works.
#[test]
fn the_128th_unit_is_sent_and_not_taken_back() {
    let wo = |n: usize| vec!["j i 3"; n].join(" ");
    for (keys, base, tail_units, tail) in [(". u 3", ".", ["ㄧˇ"], "以"), ("8 w _", "8", ["ㄊ"], "ㄊ")] {
        let mut e = app();
        e.reset(ResetMode::Discard);
        let (mut sent, mut last) = (String::new(), String::new());
        for t in format!("{} {keys}", wo(127)).split_whitespace() {
            let o = send(&mut e, t);
            sent.push_str(&o.commit);
            last = o.preedit;
        }
        // Nothing lost: what was sent, then what is on the screen, is 127 times 我 and the keys as the syllable (not) rejoined.
        assert_eq!(format!("{sent}{last}"), format!("{}{base}{tail}", "我".repeat(127)), "{keys}");
        assert_eq!(e.syllables(), tail_units, "{keys}: the syllable is not rejoined");
    }
    // One unit fewer: the token is not the 128th and goes back into the syllable.
    for (keys, unit) in [(". u 3", "ㄧㄡˇ"), ("8 w _", "ㄊㄚ")] {
        let mut e = app();
        e.reset(ResetMode::Discard);
        for t in format!("{} {keys}", wo(126)).split_whitespace() {
            send(&mut e, t);
        }
        assert_eq!(e.syllables().last().map(String::as_str), Some(unit), "{keys} after 126 units");
        assert_eq!(e.syllables().len(), 127);
    }
}

/// The cursor is in the middle of the composition: the digit run opens at the cursor, the tokens sit next to it, and the syllable is rejoined there
/// (the right-hand `們` does not move). Screens and units are the measured ones; the baseline stops at `我.以們` and `我8ㄊ們`.
#[test]
fn the_cursor_in_the_middle() {
    let mut e = app();
    assert_eq!(
        shots(&mut e, "", "j i 3 a p 7 Left . u 3")[6..],
        ["我們｜ㄨㄛˇ ㄇㄣ˙", "我ㄡ們｜ㄨㄛˇ ㄇㄣ˙", "我.ㄧ們｜ㄨㄛˇ _punct_. ㄇㄣ˙", "我有們｜ㄨㄛˇ ㄧㄡˇ ㄇㄣ˙"]
    );
    assert_eq!(
        shots(&mut e, "", "j i 3 a p 7 Left 8 w _")[6..],
        ["我們｜ㄨㄛˇ ㄇㄣ˙", "我ㄚ們｜ㄨㄛˇ ㄇㄣ˙", "我8ㄊ們｜ㄨㄛˇ _punct_8 ㄇㄣ˙", "我他們｜ㄨㄛˇ ㄊㄚ ㄇㄣ˙"]
    );
}

/// docs/spec/english-mixed.md §13.1 again with the App's engine: no reversed key order of any lexicon syllable opens an English run or leaves an English
/// token, and the numbers that the scores still choose stay under the bound the constants give (410 at `RHO` 7, `RHO_SYM` 4: measured 372, plus 10% rounded up).
/// The sibling of `every_reversed_key_order_of_every_syllable_is_never_english` in `engine_english.rs`, which has no digit layer.
/// A pure reversal uses each column once and must not become English at confirmation.
#[test]
fn every_reversed_key_order_is_never_an_english_run_with_the_digit_layer_on() {
    let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
    let mut e = app();
    // Standalone-typeable syllables (multi-syllable-only readings such as `ㄏㄣ` or orphan neutral-tone syllables are not accepted standalone per docs/spec/keys-and-composition.md §3.3).
    let seen: std::collections::BTreeSet<&str> = (0..lex.reading_count()).flat_map(|r| lex.reading_syllables(r)).filter(|s| lex.has_single(s)).collect();
    let (mut typed, mut english, mut digits, mut auto) = (0usize, Vec::new(), 0usize, 0usize);
    for syl in &seen {
        let mut keys: Vec<String> = Vec::new();
        let mut tone = "_".to_string();
        for c in syl.chars() {
            match Layout::Standard.key_of_tone(c) {
                Some(t) => tone = t.to_string(),
                None => match Layout::Standard.key_of_symbol(c) {
                    Some(k) => keys.push(k.to_string()),
                    None => keys.clear(),
                },
            }
        }
        let perms: Vec<Vec<usize>> = match keys.len() {
            2 => vec![vec![1, 0]],
            3 => vec![vec![0, 2, 1], vec![1, 0, 2], vec![1, 2, 0], vec![2, 0, 1], vec![2, 1, 0]],
            _ => continue,
        };
        for p in perms {
            let script = p.iter().map(|&i| keys[i].as_str()).chain([tone.as_str()]).collect::<Vec<_>>().join(" ");
            e.reset(ResetMode::Discard);
            let (mut reverted, mut compared) = (false, false);
            // Any two symbols already displayed as Zhuyin must stay together
            // when the third column arrives, regardless of the physical keys.
            let mut phonetic_pair = false;
            for (i, t) in script.split_whitespace().enumerate() {
                let out = send(&mut e, t);
                if i == 1 && keys.len() == 3 {
                    phonetic_pair = out.preedit.chars().count() == 2 && out.preedit.chars().all(|c| ('ㄅ'..='ㄩ').contains(&c));
                } else if i == 2 && phonetic_pair {
                    assert_eq!(out.preedit, syl.chars().take(3).collect::<String>(), "{script}");
                    assert!(out.commit.is_empty(), "{script}");
                }
                compared |= e.english_reverted() == Some(Revert::Auto);
                reverted |= e.english_reverted().is_some_and(|r| r != Revert::Auto);
            }
            typed += 1;
            let units = e.syllables();
            if compared && !reverted {
                auto += 1;
            } else if reverted || units.iter().any(|u| u.starts_with("_punct_") && u.chars().count() > 8) {
                english.push(format!("{syl}: {script}"));
            } else if units != [syl.to_string()] {
                digits += 1;
            }
        }
    }
    println!("typed {typed} reversed orders; {} English, {digits} not the syllable (digits), {auto} English by the comparison", english.len());
    assert_eq!(auto, 0, "pure reversals must not turn into English");
    assert!(typed > 3000, "only {typed} reversed orders");
    assert!(english.is_empty(), "{} English, first {:?}", english.len(), &english[..english.len().min(8)]);
    assert!(digits <= 410, "{digits} reversed orders stay numbers: the constants lost ground");
}

#[test]
fn a_slash_in_a_date_stays_numeric_across_buffer_flushes() {
    let mut e = app();
    for date in ["2026/12/30", "2026/1/4", "2024/05/31", "2024/02/29", "12/30", "01/05", "2026-12-30", "2026.12.30"] {
        let script = date.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" ");
        let (pre, sent) = screens(&mut e, "", &format!("{script} Enter"));
        assert_eq!(pre[date.len() - 1], date);
        assert_eq!(sent, date);
        let (_, sent) = screens(&mut e, "", &format!("{script} BS {} Enter", date.chars().last().unwrap()));
        assert_eq!(sent, date);
    }
    assert_eq!(screens(&mut e, "", "2 / 3 Enter").1, "等");
    assert_eq!(screens(&mut e, "", "5 / j _ Enter").1, "中");
}

/// Compare the visible syllable with the confirmed reading across the lexicon.
/// A prefix that was already shown as a number belongs to the numeric scorer.
#[test]
fn confirming_a_visible_reading_preserves_every_column_in_chinese_contexts() {
    let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
    let mut e = app();
    e.set_prediction(false).unwrap();
    let seen: std::collections::BTreeSet<&str> = (0..lex.reading_count()).flat_map(|r| lex.reading_syllables(r)).filter(|s| lex.has_single(s)).collect();
    let (mut tested, mut checked) = (0, 0);
    for syl in seen {
        let mut keys = Vec::new();
        let mut tone = "_".to_string();
        let mut base = String::new();
        for c in syl.chars() {
            if let Some(t) = Layout::Standard.key_of_tone(c) {
                tone = t.to_string();
            } else if let Some(k) = Layout::Standard.key_of_symbol(c) {
                keys.push(k.to_string());
                base.push(c);
            } else {
                keys.clear();
                break;
            }
        }
        let orders: &[&[usize]] = match keys.len() {
            1 => &[&[0]],
            2 => &[&[0, 1], &[1, 0]],
            3 => &[&[0, 1, 2], &[0, 2, 1], &[1, 0, 2], &[1, 2, 0], &[2, 0, 1], &[2, 1, 0]],
            _ => continue,
        };
        for &order in orders {
            for left in ["", "選", "我", "今天", "第", "有"] {
                e.reset(ResetMode::Discard);
                e.set_left_context(left);
                tested += 1;
                let mut preview = String::new();
                for &i in order {
                    preview = send(&mut e, &keys[i]).preedit;
                }
                let out = send(&mut e, &tone);
                assert_ne!(e.english_reverted(), Some(Revert::Auto), "{left} {keys:?} {order:?} {syl}");
                if preview != base {
                    // Only the numeric layer may split the original keys.
                    assert!(preview.chars().any(|c| c.is_ascii() && !c.is_ascii_alphabetic()), "{left} {keys:?} {order:?} {preview}");
                    assert!(keys.iter().any(|k| !k.as_bytes()[0].is_ascii_alphabetic()));
                } else {
                    // Numeric runs can keep growing on a tone digit (e.g.
                    // 2.6); a literal separator can also close at Space.
                    if keys.iter().all(|k| !k.as_bytes()[0].is_ascii_alphabetic()) && out.preedit.is_ascii() {
                        continue;
                    }
                    checked += 1;
                    // Two numeric keys followed by ㄧˋ can still denote an amount.
                    let amount = order.len() == 3 && order[..2].iter().all(|&i| keys[i].as_bytes()[0].is_ascii_digit())
                        && keys[order[2]] == "u" && tone == "4";
                    if amount && out.preedit == format!("{}{}億", keys[order[0]], keys[order[1]]) {
                        continue;
                    }
                    assert_eq!(e.syllables(), [syl], "{left} {keys:?} {order:?}");
                    assert!(out.commit.is_empty());
                }
            }
        }
    }
    println!("{tested} inputs, {checked} visible readings");
    assert!(tested > 29000 && checked * 4 > tested * 3);
}

/// OS-REV-1 (docs/spec/english-mixed.md §16.3): the reversed ㄋㄟˇ and ㄋㄟˋ stay Zhuyin with the shipped table (the comparison reads the floor
/// value of 那／哪 clipped at AUTO_FLOOR_CAP), as does `l s` Space. The keys in order are untouched.
#[test]
fn the_reversed_nei_stays_zhuyin() {
    let mut e = app();
    for (script, want) in [("o s 3", "餒｜ㄋㄟˇ"), ("o s 4", "內｜ㄋㄟˋ"), ("s o 3", "餒｜ㄋㄟˇ"), ("s o 4", "內｜ㄋㄟˋ")] {
        let last = shots(&mut e, "", script).pop().unwrap();
        assert_eq!(last, want, "{script}");
        assert!(e.english_reverted().is_none(), "{script}: {:?}", e.english_reverted());
    }
    let last = shots(&mut e, "", "l s _").pop().unwrap();
    assert!(e.english_reverted().is_none() && e.syllables() == ["ㄋㄠ"], "l s: {last}");
}

/// The tool hook `set_reorder_penalty`: not called, or called with the constants, every key is the same.
#[test]
fn the_penalty_hook_with_the_constants_changes_nothing() {
    for script in [". u 3", "8 w _", "8 g 4", "0 1 4", "5 / j _", "2 0 2 6 8 w _"] {
        let (mut a, mut b) = (app(), app());
        b.set_reorder_penalty(core::digits::RHO, core::digits::RHO_SYM);
        assert_eq!(shots(&mut a, "", script), shots(&mut b, "", script), "{script}");
    }
}

// ---------- the golden of the column-order reading and of the rejoin test (eval/golden/digits-reorder.txt) ----------

struct LateRow {
    ctx: String,
    before: String,
    keys: String,
    pend: String,
    closing: char,
    rho: f64,
    rho_sym: f64,
    take: Option<usize>,
    merge: bool,
    s_z: Option<f64>,
    s_d: Option<f64>,
    left: Option<String>,
    script: Option<String>,
}

fn golden_late() -> Vec<LateRow> {
    let text = std::fs::read_to_string(root().join("eval/golden/digits-reorder.txt")).unwrap();
    let none = |s: &str| if s == "∅" { String::new() } else { s.to_string() };
    let opt = |s: &str| (s != "∅").then(|| s.to_string());
    text.lines()
        .filter(|l| l.starts_with("L\t"))
        .map(|l| {
            let f: Vec<&str> = l.split('\t').skip(1).collect();
            let get = |name: &str| f.iter().find_map(|x| x.strip_prefix(name)).unwrap_or_else(|| panic!("no {name} in {l}"));
            LateRow {
                ctx: get("ctx=").to_string(),
                before: none(get("before=")),
                keys: get("keys=").to_string(),
                pend: none(get("pend=")),
                closing: if get("closing=") == "␣" { ' ' } else { get("closing=").chars().next().unwrap() },
                rho: get("rho=").parse().unwrap(),
                rho_sym: get("rho_sym=").parse().unwrap(),
                take: opt(get("take=")).map(|t| t.parse().unwrap()),
                merge: get("merge=") == "1",
                s_z: opt(get("s_z=")).map(|t| t.parse().unwrap()),
                s_d: opt(get("s_d=")).map(|t| t.parse().unwrap()),
                left: f.iter().find_map(|x| x.strip_prefix("left=")).map(|x| none(x)),
                script: f.iter().find_map(|x| x.strip_prefix("script=")).map(String::from),
            }
        })
        .collect()
}

/// `is_golden` of a score of the rejoin test, all of finished syllables; both or neither may be missing.
fn late_is_golden(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => is_golden(a, b, true),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// The `decide` rows of the new golden (the reversal guard on: the column-order split) and the `late_decision` rows, both against Python's.
/// Apple platforms only, like the other f64 goldens.
#[test]
fn reorder_scores_match_the_python_golden() {
    if !cfg!(target_vendor = "apple") {
        return;
    }
    let rows = golden_rows("digits-reorder.txt");
    assert_eq!(rows.len(), 13);
    compare_scores(&rows, 20);
    let late = golden_late();
    assert!(late.len() >= 26, "{} late rows", late.len());
    let mut e = eng();
    for (n, r) in late.iter().enumerate() {
        let got = e.late_decision(&r.ctx, &r.before, &r.keys, &r.pend, r.closing, r.rho, r.rho_sym).expect("digit layer");
        let at = format!("late row {n}: keys {} pend {} closing {:?} before {}", r.keys, r.pend, r.closing, r.before);
        assert_eq!((got.0, got.1), (r.take, r.merge), "{at}: take, merge");
        assert!(late_is_golden(got.2, r.s_z), "{at}: s_z {:?} vs {:?}", got.2, r.s_z);
        assert!(late_is_golden(got.3, r.s_d), "{at}: s_d {:?} vs {:?}", got.3, r.s_d);
    }
}

/// What the engine hands to `late_decision` is what the golden's rows say, for each row with a `script`: the context, the digits before, the late keys,
/// the unfinished syllable in column order, the closing key and the two penalties; and what comes back. This is the test that stops a right function
/// from being fed the wrong things.
#[test]
fn late_inputs_in_the_engine_are_the_golden_rows() {
    let late = golden_late();
    let mut seen = 0;
    let mut early = 0;
    let mut e = app();
    e.set_late_trace(true);
    for (n, r) in late.iter().enumerate() {
        let (Some(left), Some(script)) = (&r.left, &r.script) else { continue };
        e.reset(ResetMode::Discard);
        e.take_late_trace();
        e.set_left_context(left);
        let steps = run_all(&mut e, &script.replace('␣', "_"));
        let ev = e.take_late_trace();
        let at = format!("late row {n} (script {script})");
        if let Some((pair, full, reading)) = match script.as_str() {
            "5 0 j 3" => Some(("ㄓㄢ", "ㄓㄨㄢ", "ㄓㄨㄢˇ")),
            "5 / j ␣" => Some(("ㄓㄥ", "ㄓㄨㄥ", "ㄓㄨㄥ")),
            _ => None,
        } {
            // The same merge now happens before the tone, so there is no
            // digit token to reclaim at 3. Still check the scorer's golden row.
            assert_eq!(steps[1].preedit, pair);
            assert_eq!(steps[2].preedit, full);
            assert_eq!(e.syllables(), [reading]);
            assert!(ev.is_empty(), "{at}: already joined before the tone");
            let got = e.late_decision(&r.ctx, &r.before, &r.keys, &r.pend, r.closing, r.rho, r.rho_sym).unwrap();
            assert_eq!((got.0, got.1), (r.take, r.merge), "{at}: take, merge");
            if cfg!(target_vendor = "apple") {
                assert!(late_is_golden(got.2, r.s_z) && late_is_golden(got.3, r.s_d), "{at}: scores");
            }
            early += 1;
            continue;
        }
        assert_eq!(ev.len(), 1, "{at}: one rejoin test");
        let ev = &ev[0];
        assert_eq!((ev.ctx.as_str(), ev.before.as_str(), ev.keys.as_str(), ev.pend.as_str(), ev.closing), (r.ctx.as_str(), r.before.as_str(), r.keys.as_str(), r.pend.as_str(), r.closing), "{at}: inputs");
        assert_eq!((ev.rho, ev.rho_sym), (r.rho, r.rho_sym), "{at}: penalties");
        assert_eq!((ev.result.0, ev.result.1), (r.take, r.merge), "{at}: take, merge");
        if cfg!(target_vendor = "apple") {
            assert!(late_is_golden(ev.result.2, r.s_z) && late_is_golden(ev.result.3, r.s_d), "{at}: scores {:?} vs {:?}", ev.result, (r.s_z, r.s_d));
        }
        seen += 1;
    }
    assert_eq!(early, 2);
    assert_eq!(seen + early, late.iter().filter(|r| r.script.is_some() && r.left.is_some()).count());
}

// ---------- the scores follow the model, the packs and the profile ----------

type Ev = (Vec<(usize, usize, u64)>, Option<(usize, usize)>);

/// The scoring calls since the last take: splits with the score bits, and the pick.
fn evs(e: &mut Engine) -> Vec<Ev> {
    e.take_digits_trace().into_iter().map(|v| (v.splits.iter().map(|s| (s.0, s.1, s.2.to_bits())).collect(), v.choice)).collect()
}

/// A run of `script` after the left context `left`, every scoring call.
fn calls(e: &mut Engine, left: &str, script: &str) -> Vec<Ev> {
    e.reset(ResetMode::Discard);
    e.set_left_context(left);
    let mut out = Vec::new();
    for t in script.split_whitespace() {
        send(e, t);
        out.extend(evs(e));
    }
    out
}

/// A model loaded again (another allocation of the same file) with its capped lexicon, and a capped lexicon with the four default packs over the shared model.
fn others() -> &'static (Arc<Lm>, Arc<CappedLexicon>, Arc<CappedLexicon>) {
    static O: OnceLock<(Arc<Lm>, Arc<CappedLexicon>, Arc<CappedLexicon>)> = OnceLock::new();
    O.get_or_init(|| {
        let s = shared();
        let dir = root().join("data/lexicon");
        let alt_lm = Arc::new(Lm::load(&root().join("data/lm/bigram.sjlm")).unwrap());
        let alt_capped = Arc::new(CappedLexicon::new(s.lex.clone(), &capping_overlay(&dir, &load_lexicon_packs(&dir, None).unwrap().1).unwrap(), &alt_lm, None).unwrap());
        let (packs, mask) = (root().join("data/packs"), 29u32);
        let (lex29, text29) = load_lexicon_packs(&dir, Some((packs.as_path(), mask))).unwrap();
        let oov = read_packs_detailed(&packs, mask & PACK_OOV).unwrap();
        let capped29 = Arc::new(CappedLexicon::with_packs(lex29, &capping_overlay(&dir, &text29).unwrap(), &oov, &s.lm, None).unwrap());
        (alt_lm, alt_capped, capped29)
    })
}

/// Contract sent-start-memo §3.3, §5.4: what the scores are read from (the sentence start's totals, the counts per unit) goes with the packs, the model and
/// the profile, and outlives `trim_memory`: after each change an engine that has typed before scores every key as one that has not, bit for bit, at a
/// sentence start and after words, for open units, finished syllables, a backspace and a second run.
#[test]
fn the_digit_scores_follow_the_model_the_packs_and_the_profile() {
    let s = shared();
    let (alt_lm, alt_capped, capped29) = others();
    type Change<'a> = Box<dyn Fn(&mut Engine) + 'a>;
    let changes: Vec<(&str, Change)> = vec![
        ("as loaded", Box::new(|_: &mut Engine| ())),
        ("trim_memory", Box::new(|e: &mut Engine| e.trim_memory())),
        ("packs switched", Box::new(|e: &mut Engine| e.set_lm(s.lm.clone(), capped29.clone()))),
        ("profile", Box::new(|e: &mut Engine| {
            e.set_profile(core::lm::Profile::Formal).unwrap();
        })),
        ("english off and on", Box::new(|e: &mut Engine| {
            e.set_english(false).unwrap();
            e.set_english(true).unwrap();
        })),
        ("model reload", Box::new(|e: &mut Engine| e.set_lm(alt_lm.clone(), alt_capped.clone()))),
    ];
    let mut used = eng();
    used.set_digits_trace(true);
    let mut seen: Vec<Vec<Ev>> = Vec::new();
    for (i, (name, change)) in changes.iter().enumerate() {
        // In the middle of a run, as a host may do it.
        calls(&mut used, "下午", "1");
        change(&mut used);
        for left in ["", "下午。", "\u{1}no-such-word", "下午", "我今天"] {
            for script in ["1 8 BS 0", "5 0", "2 9 4", "1 u 4 2 8 _", "1 8 BS BS 2 8", "2 0 2 6 1 8"] {
                let mut fresh = eng();
                fresh.set_digits_trace(true);
                changes[..=i].iter().for_each(|(_, c)| c(&mut fresh));
                let (a, b) = (calls(&mut used, left, script), calls(&mut fresh, left, script));
                assert!(!a.is_empty(), "{name} {left:?} {script}: scored");
                assert_eq!(a, b, "{name} {left:?} {script}: splits (score bits) and pick");
                if left.is_empty() && script == "5 0" {
                    seen.push(a);
                }
            }
        }
    }
    assert_eq!(seen[0], seen[1], "trim_memory changes nothing");
    assert_ne!(seen[1], seen[2], "premise: the packs change the scores");
    // Under v1.4.0 S1_UF, Chat and Formal share λ = 0.75, β = 1.0, and unified trigram.sjt3, so digit scores are identical across profiles.
    assert_eq!(seen[2], seen[3], "Chat and Formal share λ=0.75 and β=1.0 under S1_UF");
}

// ---------- DIGIT-REORDER-349-1: Issue #349 (A5 + A5-alt + B1) ----------

/// Exact Issue #349 replay (`5k4ke7532l4122u03014`): default settings keep the reversed digits `014` (A5 is off unless B1 is on) and
/// the Down list offers the column-reordered syllable's entry that continues the text before it (半 of 點半); B1 ON (with A5) gives `這個只到12點半`;
/// plus the guard check (`english_reversal_guard` OFF).
#[test]
fn issue_349_exact_replay_default_and_zhuyin_first() {
    let script = "5 k 4 k e 7 5 3 2 l 4 1 2 2 u 0 3 0 1 4";
    let want_syls = ["ㄓㄜˋ", "ㄍㄜ˙", "ㄓˇ", "ㄉㄠˋ", "_punct_1", "_punct_2", "ㄉㄧㄢˇ", "ㄅㄢˋ"];
    // Default (B1 OFF): `014` stays digits, `12` stays digits, `ke7` is `個`; Down offers 半 (點半), not ㄅㄢˋ's first entry.
    let mut e = app();
    let (pre, commit) = screens(&mut e, "", script);
    assert!(commit.is_empty());
    assert_eq!(pre.last().unwrap(), "這個只到12點014", "default B1 OFF keeps 014");
    let down = send(&mut e, "Down");
    assert_eq!(items(&mut e, &down).last().map(String::as_str), Some("半"), "Down offers the column-reordered reading that continues 點");

    // B1 ON (A5 and B1 together): the same keys give #349's 半.
    e.set_digit_reorder_zhuyin_first(true).unwrap();
    let (pre, commit) = screens(&mut e, "", script);
    assert!(commit.is_empty());
    assert_eq!(pre.last().unwrap(), "這個只到12點半", "B1 ON #349");
    assert_eq!(e.syllables(), want_syls);

    // With reversal guard OFF, neither A5 nor B1 reorders `014`.
    e.set_english_reversal_guard(false).unwrap();
    let (pre, _) = screens(&mut e, "這個只到12點", "0 1 4");
    assert_eq!(pre.last().unwrap(), "014", "guard OFF leaves 014 as digits");
}

/// A5 compound-word continuation is off by default: behind a word (typed or in the left context) the digit keys are scored without the compound.
/// Two digit keys and a tone key are a syllable where RHO_RUN says so (`老闆`, `車站` behind 火: DIGIT-RUN-REORDER-1), the others stay digits
/// (`車054` with nothing in front, `回826`, closed by the space bar, or behind a word that numbers follow). With B1 ON (A5 and B1 together)
/// the same keys decode as the compound (`老闆`, `上班`, `帳單`, `車站`, `土地版`, `回答`).
#[test]
fn a5_compound_continuation_and_negative_guards() {
    let mut e = app();
    for (left, script, want_default, want_syls_default) in [
        ("", "x l 3 0 1 3", "老闆", vec!["ㄌㄠˇ", "ㄅㄢˇ"]),
        ("", "g ; 4 0 1 _", "上01 ", vec!["ㄕㄤˋ", "_punct_0", "_punct_1", "_punct_ "]),
        ("", "5 ; 4 0 2 _", "帳02 ", vec!["ㄓㄤˋ", "_punct_0", "_punct_2", "_punct_ "]),
        ("", "t k _ 0 5 4", "車054", vec!["ㄔㄜ"]),
        ("", "w j 3 2 u 4 0 1 3", "土地013", vec!["ㄊㄨˇ", "ㄉㄧˋ"]),
        ("", "c j o 6 8 2 6", "回826", vec!["ㄏㄨㄟˊ"]),
        ("火", "t k _ 0 5 4", "車站", vec!["ㄔㄜ", "ㄓㄢˋ"]),
        ("12點", "0 1 4", "014", vec![]),
        ("地", "0 1 3", "013", vec![]),
        ("約", "0 2 4", "024", vec![]),
        ("帝", "0 1 3", "版", vec!["ㄅㄢˇ"]),
        ("弟", "0 1 3", "013", vec![]),
    ] {
        let (pre, _) = screens(&mut e, left, script);
        assert_eq!(pre.last().unwrap(), want_default, "default (A5 off) {left:?} {script}");
        assert_eq!(e.syllables(), want_syls_default, "default units {left:?} {script}");
    }

    e.set_digit_reorder_zhuyin_first(true).unwrap();
    for (left, script, want_text, want_syls) in [
        ("", "x l 3 0 1 3", "老闆", vec!["ㄌㄠˇ", "ㄅㄢˇ"]),
        ("", "g ; 4 0 1 _", "上班", vec!["ㄕㄤˋ", "ㄅㄢ"]),
        ("", "5 ; 4 0 2 _", "帳單", vec!["ㄓㄤˋ", "ㄉㄢ"]),
        ("", "t k _ 0 5 4", "車站", vec!["ㄔㄜ", "ㄓㄢˋ"]),
        ("", "w j 3 2 u 4 0 1 3", "土地版", vec!["ㄊㄨˇ", "ㄉㄧˋ", "ㄅㄢˇ"]),
        ("", "c j o 6 8 2 6", "回答", vec!["ㄏㄨㄟˊ", "ㄉㄚˊ"]),
        ("火", "t k _ 0 5 4", "車站", vec!["ㄔㄜ", "ㄓㄢˋ"]),
        // Left context only: the compound `12點半` needs the typed units, so the plain first reading comes out.
        ("12點", "0 1 4", "辦", vec!["ㄅㄢˋ"]),
    ] {
        let (pre, _) = screens(&mut e, left, script);
        assert_eq!(pre.last().unwrap(), want_text, "B1 ON {left:?} {script}");
        assert_eq!(e.syllables(), want_syls, "B1 ON units {left:?} {script}");
    }
}

/// A5-alt (`digit_syllable_alt`):
/// (a) B1 OFF, sentence-initial `014` outputs digits, then `↓` offers column-reordered Han candidate (`ㄅㄢˋ`);
/// (b) B1 ON, `014` outputs Han, then `↓` tail item offers `"014"`.
#[test]
fn a5_alt_down_round_trips() {
    let first_ban4 = shared().lex.entries(&["ㄅㄢˋ".to_string()])[0].0.to_string();

    // (a) B1 OFF: `0 1 4` stays digits, `Down` lists `first_ban4`, picking it replaces tokens with `ㄅㄢˋ`.
    let mut e = app();
    let mut outs = Vec::new();
    e.reset(ResetMode::Discard);
    for t in "0 1 4 Down".split_whitespace() {
        outs.push(send(&mut e, t));
    }
    let down_out = outs.last().unwrap().clone();
    let list = items(&mut e, &down_out);
    let ban4_words: Vec<String> = shared().lex.entries(&["ㄅㄢˋ".to_string()]).into_iter().map(|(w, _)| w.to_string()).collect();
    let alt = list.last().cloned().unwrap_or_default();
    assert_eq!(alt, "半", "sentence start, no text before: {list:?}");
    let picked = pick_item(&mut e, list.len() - 1);
    assert_eq!(picked.preedit, alt);
    assert_eq!(e.syllables(), ["ㄅㄢˋ"]);

    // #349: the item continues the text before the tokens: after `12點` it is 半, not ㄅㄢˋ's first entry.
    assert_ne!(first_ban4, "半", "the case must tell context from the first entry");
    let (pre, _) = screens(&mut e, "12點", "0 1 4");
    assert_eq!(pre.last().unwrap(), "014", "default keeps digits after 12點");
    let down_ctx = send(&mut e, "Down");
    let list_ctx = items(&mut e, &down_ctx);
    assert_eq!(list_ctx.last().map(String::as_str), Some("半"), "after 12點: {list_ctx:?}");
    assert_eq!(pick_item(&mut e, list_ctx.len() - 1).preedit, "半");
    assert_eq!(e.syllables(), ["ㄅㄢˋ"]);
    // Behind 老 the run is a syllable (RHO_RUN), its digits the last item; with that rule off it stays digits and the item is 闆.
    assert_eq!(screens(&mut e, "老", "0 1 3").0.last().unwrap(), "版");
    let down_lao = send(&mut e, "Down");
    assert_eq!(items(&mut e, &down_lao).last().map(String::as_str), Some("013"));
    e.set_digit_run_reorder(None);
    let (pre, _) = screens(&mut e, "老", "0 1 3");
    assert_eq!(pre.last().unwrap(), "013", "the rule off keeps digits after 老");
    let down_lao = send(&mut e, "Down");
    let list_lao = items(&mut e, &down_lao);
    assert_eq!(list_lao.last().map(String::as_str), Some("闆"), "after 老: {list_lao:?}");
    assert_eq!(pick_item(&mut e, list_lao.len() - 1).preedit, "闆");
    assert_eq!(e.syllables(), ["ㄅㄢˇ"]);

    // With reversal guard OFF, `0 1 4 Down` must NOT offer `ㄅㄢˋ`.
    e.set_english_reversal_guard(false).unwrap();
    e.reset(ResetMode::Discard);
    let mut down_off = None;
    for t in "0 1 4 Down".split_whitespace() {
        down_off = Some(send(&mut e, t));
    }
    let list_off = items(&mut e, &down_off.unwrap());
    assert!(!list_off.last().is_some_and(|w| ban4_words.contains(w)), "guard off offers no ㄅㄢˋ word: {list_off:?}");

    // (b) B1 ON: `0 1 4` outputs `ㄅㄢˋ`, `Down` ends with `"014"`, picking it restores `_punct_0 _punct_1 _punct_4`.
    let mut e = app();
    e.set_digit_reorder_zhuyin_first(true).unwrap();
    e.reset(ResetMode::Discard);
    let mut down_b1 = None;
    for t in "0 1 4 Down".split_whitespace() {
        down_b1 = Some(send(&mut e, t));
    }
    let list_b1 = items(&mut e, &down_b1.unwrap());
    assert_eq!(list_b1.last().map(String::as_str), Some("014"));
    let picked_b1 = pick_item(&mut e, list_b1.len() - 1);
    assert_eq!(picked_b1.preedit, "014");
    assert_eq!(e.syllables(), ["_punct_0", "_punct_1", "_punct_4"]);
}

/// B1 ON: exhaustive recovery across all 34 pure-digit two-symbol syllables + 17 `. /` digit-alphabet syllables,
/// plus explicit regression lock on `的是+054` and `空軍的+054` (must decode as `ㄓㄢˋ`, NEVER `0至`).
#[test]
fn b1_exhaustive_digit_row_reversals_and_partial_split_lock() {
    let lex = &shared().lex;
    // Standalone-typeable syllables (multi-syllable-only readings such as `ㄏㄣ` or orphan neutral-tone syllables are not accepted standalone per docs/spec/keys-and-composition.md §3.3).
    let seen: std::collections::BTreeSet<&str> = (0..lex.reading_count()).flat_map(|r| lex.reading_syllables(r)).filter(|s| lex.has_single(s)).collect();
    let mut pure = Vec::new();
    let mut sym = Vec::new();
    for syl in seen {
        let mut keys = Vec::new();
        let mut tone = '_';
        let mut ok = true;
        for c in syl.chars() {
            if let Some(t) = Layout::Standard.key_of_tone(c) {
                tone = t;
            } else if let Some(k) = Layout::Standard.key_of_symbol(c) {
                if core::digits::is_alphabet(k) {
                    keys.push(k);
                } else {
                    ok = false;
                }
            } else {
                ok = false;
            }
        }
        if !ok || keys.len() < 2 {
            continue;
        }
        if keys.iter().all(|k| k.is_ascii_digit()) {
            pure.push((syl.to_string(), keys, tone));
        } else {
            sym.push((syl.to_string(), keys, tone));
        }
    }
    assert_eq!(pure.len(), 34, "expected 34 pure-digit two-symbol syllables");
    assert_eq!(sym.len(), 18, "expected 18 ./- digit-alphabet syllables");

    let mut e = app();
    e.set_digit_reorder_zhuyin_first(true).unwrap();
    let mut fwd_engine = app();
    for (syl, keys, tone) in pure.iter().chain(&sym) {
        assert_eq!(keys.len(), 2);
        let rev_script = format!("{} {} {tone}", keys[1], keys[0]);
        let fwd_script = format!("{} {} {tone}", keys[0], keys[1]);
        for ctx in ["", "的"] {
            let (fwd_pre, _) = screens(&mut fwd_engine, ctx, &fwd_script);
            let fwd_syls = fwd_engine.syllables().to_vec();
            let (rev_pre, _) = screens(&mut e, ctx, &rev_script);
            let rev_syls = e.syllables().to_vec();
            // B1 ON (`penalty = 0.0`) gives every reversed digit-row syllable the exact same outcome as forward typing
            // (ultra-rare neutral-tone-only readings like `ㄉㄚ˙` stay digits even when typed forward).
            assert_eq!(rev_syls, fwd_syls, "B1 ON mismatch vs forward for {syl} ({rev_script} vs {fwd_script}) under ctx {ctx:?}, rev_pre={:?}, fwd_pre={:?}", rev_pre.last(), fwd_pre.last());
        }
    }

    // Explicit `5` (`ㄓ`) partial-split regression lock (`的是+054` and `空軍的+054`, NOT `0至`).
    for (ctx, script, want) in [
        ("的是", "0 5 4", vec!["ㄓㄢˋ"]),
        ("", "2 k 7 g 4 0 5 4", vec!["ㄉㄜ˙", "ㄕˋ", "ㄓㄢˋ"]),
        ("空軍的", "0 5 4", vec!["ㄓㄢˋ"]),
        ("", "d j / _ r m p _ 2 k 7 0 5 4", vec!["ㄎㄨㄥ", "ㄐㄩㄣ", "ㄉㄜ˙", "ㄓㄢˋ"]),
    ] {
        screens(&mut e, ctx, script);
        assert_eq!(e.syllables(), want, "B1 ON 054 partial-split lock failed for ctx={ctx:?} script={script}");
    }
}

/// B1 ON `d >= 1` guard & mutation-killer tests: decimals, dates, numbers, and flushed prefixes MUST remain digits.
#[test]
fn b1_d_ge_1_guard_and_mutation_killers() {
    let mut e = app();
    e.set_digit_reorder_zhuyin_first(true).unwrap();
    for (script, want_preedit, want_syls) in [
        ("3 . 1 4", "3.14", vec!["_punct_3"]),
        ("3 . 2 4", "3.24", vec!["_punct_3"]),
        ("3 / 2 4", "3/24", vec!["_punct_3"]),
        ("1 / 5 4", "1/54", vec![]),
        ("1 2 . 5 _", "12.5 ", vec!["_punct_1", "_punct_2", "_punct_.", "_punct_5", "_punct_ "]),
        ("2 0 2 6", "2026", vec![]),
        ("8 s u 0 6", "8年", vec!["_punct_8", "ㄋㄧㄢˊ"]),
        ("1 2 3 0 1 4", "123014", vec!["_punct_1", "_punct_2"]),
    ] {
        let (pre, _) = screens(&mut e, "", script);
        assert_eq!(pre.last().unwrap(), want_preedit, "B1 ON d >= 1 guard failed on {script}");
        assert_eq!(e.syllables(), want_syls, "B1 ON d >= 1 units failed on {script}");
    }
    let (_, commit) = screens(&mut e, "", "2 0 2 6 Enter");
    assert_eq!(commit, "2026");
}

/// Issue #382 (docs/spec/english-mixed.md §7.4): rapid same-syllable typing where a single stray duplicate digit-row
/// final key lands before the next identical syllable (e.g. `哈` + `[8] c 8 _`, `來` + `[9] x 9 6`, `看` + `[0] d 0 4`)
/// absorbs the stray digit when the reversal guard is on and `late_dup_decision` beats `RHO_DUP`.
#[test]
fn same_syllable_duplicate_late_digit_absorbed_issue_382() {
    let mut e = app();
    for (script, want) in [
        ("c 8 _ 8 c 8 _", "哈哈"),
        ("c 8 _ c 8 _ c 8 _ 8 c 8 _", "哈哈哈哈"),
        ("c 8 _ 8 c 8 _ c 8 _ 8 c 8 _ c 8 _ 8 c 8 _ c 8 _", "哈哈哈哈哈哈哈"),
        ("x 9 6 9 x 9 6", "來來"),
        ("d 0 4 0 d 0 4", "看看"),
        ("a 9 3 9 a 9 3", "買買"),
        ("c 9 _ 9 c 9 _", "嗨嗨"),
    ] {
        let (pre, _) = screens(&mut e, "", script);
        assert_eq!(pre.last().unwrap(), want, "same-syllable dup failed on {script}");
    }
}

/// Issue #382 non-regression guards: different preceding syllable, multi-digit prefix, measure-word same-syllable
/// digits below `RHO_DUP`, overwritten final column, and reversal guard OFF must all keep their digit tokens.
#[test]
fn same_syllable_duplicate_late_digit_guards() {
    let mut e = app();
    for (script, want) in [
        // Different preceding syllable (including same final `ㄚ` / `ㄞ` / `ㄢ`)
        ("w 8 _ 8 r u 8 _", "他8家"),
        ("2 8 3 8 v u 8 4", "打8下"),
        ("2 u 4 8 c 8 _", "第8哈"),
        ("8 r u 8 _", "8家"),
        ("8 v u 8 4", "8下"),
        ("8 s u 0 6", "8年"),
        // Multi-digit prefix (`before` non-empty)
        ("c 8 _ 2 8 c 8 _", "哈28哈"),
        // Same-syllable measure words whose margin stays below RHO_DUP (10.5) or RHO_DUP_REPEAT (9.5)
        ("z 8 _ 8 z 8 _", "發8發"),
        ("r u 8 _ 8 r u 8 _", "家8家"),
        ("z 8 _ z 8 _ 8 z 8 _", "發發8發"),
        ("r u 8 _ r u 8 _ 8 r u 8 _", "家家8家"),
        ("w 9 6 9 w 9 6", "台9台"),
        ("s u 0 6 0 s u 0 6", "年0年"),
        // Column overwritten by a different key after the duplicate key (`8` -> `0`) clears `dup`
        ("c 8 _ 8 c 8 0 3", "哈8喊"),
    ] {
        let (pre, _) = screens(&mut e, "", script);
        assert_eq!(pre.last().unwrap(), want, "dup guard failed on {script}");
    }

    // Reversal guard OFF must preserve the digit even on `哈` + `[8] c 8 _`
    e.set_english_reversal_guard(false).unwrap();
    let (pre, _) = screens(&mut e, "", "c 8 _ 8 c 8 _");
    assert_eq!(pre.last().unwrap(), "哈8哈");
}

// ---------- DIGIT-RUN-REORDER-1: a whole run typed out of order, and the way back to digits (docs/spec/english-mixed.md §7.3, §7.4 "復原") ----------

/// The engine without the rule: such a run costs `RHO` and nothing is turned back.
fn app_without_run_reorder() -> Engine {
    let mut e = app();
    e.set_digit_run_reorder(None);
    e
}

/// Issue #448: two digit-row keys swapped behind a word are the syllable; the numbers beside it stay numbers. Both profiles.
#[test]
fn a_hurried_digit_row_syllable_and_the_numbers_beside_it() {
    use core::lm::Profile;
    for profile in [Profile::Chat, Profile::Formal] {
        let mut e = app();
        e.set_profile(profile).unwrap();
        for (left, script, want) in [
            ("", "1 j 4 c l 3 j 0 6 8 1 7", "不好玩吧"),
            ("", "c l 3 8 1 7", "好吧"),
            ("我們走", "8 1 7", "吧"),
            ("電話", "8 1 4 3 4 5 6 7", "81434567"),
            ("高鐵", "0 1 3 4", "0134"),
            ("高鐵", "8 1 3 4", "8134"),
            ("分機", "0 1 3 4", "0134"),
            ("路", "8 1 4 c l 4", "814號"),
            // Not this rule's: closed by the space bar, a digit in front, no context.
            ("我們走", "2 8 1 7", "2817"),
            ("", "8 1 7", "817"),
            ("12點", "0 1 4", "014"),
            ("約", "0 2 4", "024"),
        ] {
            let (pre, commit) = screens(&mut e, left, script);
            assert_eq!((pre.last().unwrap().as_str(), commit.as_str()), (want, ""), "{profile:?} {left:?} {script}");
        }
    }
}

/// Every place that turns the syllable back, the screen before and at that key; from there on the composition is the one of the engine without the rule.
#[test]
fn the_digits_behind_a_reread_syllable_turn_it_back() {
    for (what, script, before, after) in [
        ("P1 a tone key right behind", "8 1 7 3", "吧", "8173"),
        ("P2 the fifth key flushes the oldest", "8 1 7 1 2 5 8 9", "", "81712589"),
        ("P2 with a tone key as the fifth", "8 1 7 1 2 5 8 3", "", "81712583"),
        ("P3 a tone key that closes nothing", "8 1 7 1 2 3", "", "817123"),
        ("P3 Space", "8 1 7 5 2 _", "", "81752 "),
        ("P3 an arrow", "8 1 7 5 2 Left", "", "81752"),
        ("P3 a mark", "8 1 7 5 2 S-,", "", "81752，"),
        ("P3 Shift and a letter", "8 1 7 5 2 S-a", "", "81752A"),
        ("P3 a decimal", "8 1 7 . 5 Left", "", "817.5"),
        ("P4 a key outside the alphabet", "8 1 7 5 s", "", "8175ㄋ"),
        ("P5 the duplicate key", "8 1 7 8 5 j 8 _", "吧8ㄓㄨㄚ", "8178抓"),
        ("P5 late keys that do not rejoin", "8 1 7 8 r u 8 _", "吧8ㄐㄧㄚ", "8178家"),
    ] {
        let (mut e, mut off) = (app(), app_without_run_reorder());
        let got = shots(&mut e, "我們走", script);
        let pre = |s: &String| s.split('｜').next().unwrap().to_string();
        assert_eq!(pre(&got[2]), "吧", "{what}");
        if !before.is_empty() {
            assert_eq!(pre(&got[got.len() - 2]), before, "{what}");
        }
        assert_eq!(pre(got.last().unwrap()), after, "{what}");
        assert_eq!(after, pre(shots(&mut off, "我們走", script).last().unwrap()), "{what}: not the engine without the rule");
        // What follows is the same too (the units are not compared: there the last four digits may still be in the buffer).
        for more in ["5", "8", "3", "Enter"] {
            let (a, b) = (send(&mut e, more), send(&mut off, more));
            assert_eq!((a.preedit, a.commit), (b.preedit, b.commit), "{what} then {more}");
        }
    }
}

/// The keys that settle nothing or end the question leave the syllable: Han behind it, a mark alone, what Enter and the App's commit send, editing.
#[test]
fn what_does_not_turn_a_reread_syllable_back() {
    for (what, script, want) in [
        ("the late key rejoins", "8 1 7 8 w _", "吧他"),
        ("another digit-row syllable", "8 1 7 1 0 4", "吧辦"),
        ("marks alone", "8 1 7 . . . x", "吧...ㄌ"),
        ("a syllable without digits, then a number", "8 1 7 w 8 _ 2 0 2 6 Left", "吧他2026"),
        ("Backspace in the run", "8 1 7 5 2 BS BS 3", "吧3"),
        ("Esc in the run", "8 1 7 5 2 Esc 3", "吧3"),
        ("an arrow, then digits", "8 1 7 Left Right 3 4 5 Left", "吧345"),
        ("Down shows the list", "8 1 7 Down Esc 3", "吧3"),
    ] {
        let mut e = app();
        let (pre, commit) = screens(&mut e, "我們走", script);
        assert_eq!((pre.last().unwrap().as_str(), commit.as_str()), (want, ""), "{what}");
    }
    // Enter and a focus change send the syllable the screen showed.
    let mut e = app();
    let shown = screens(&mut e, "我們走", "8 1 7 5 2").0.pop().unwrap();
    assert!(shown.starts_with('吧'), "{shown}");
    assert_eq!(send(&mut e, "Enter").commit, shown);
    screens(&mut e, "我們走", "8 1 7 5 2");
    assert_eq!(e.reset(ResetMode::Commit).commit, "吧52");
    // Turning the digits off ends the question.
    screens(&mut e, "我們走", "8 1 7 5 2");
    e.set_english(false).unwrap();
    e.set_english(true).unwrap();
    assert_eq!(run(&mut e, "3").preedit, "吧523");
    // A key the engine passes on changes nothing, so the question stays open.
    screens(&mut e, "我們走", "8 1 7");
    assert!(!e.key(Key::ch('c', MOD_COMMAND)).unwrap().handled);
    assert_eq!(run(&mut e, "3 4").preedit, "81734");
}

/// The key that turns the syllable back is scored as a key of the whole number, and late keys still open get the number's front and context.
#[test]
fn the_scores_after_a_turn_back_are_those_of_the_number() {
    let mut e = app();
    e.set_digits_trace(true);
    e.set_late_trace(true);
    let front = |e: &mut Engine, script: &str| {
        shots(e, "我們走", "8 1 7");
        let ctx = e.take_digits_trace().pop().unwrap().ctx;
        e.take_late_trace();
        script.split_whitespace().for_each(|t| drop(send(e, t)));
        ctx
    };
    let ctx = front(&mut e, "1 2 5 8 3");
    let ev = e.take_digits_trace().pop().unwrap();
    assert_eq!((ev.ctx, ev.buf.as_str(), ev.flush), (ctx, "2583", 1), "the fifth key");
    let ctx = front(&mut e, "1 1 . u 3");
    let ev = e.take_late_trace().pop().expect("a rejoin test");
    assert_eq!((ev.ctx, ev.before.as_str(), ev.keys.as_str()), (ctx, "8171", "1."), "late keys behind the number");
}

/// `digits_emitted` counts the three keys that come back, and no key behind them twice.
#[test]
fn a_turn_back_counts_its_digits_once() {
    for (script, want) in [("8 1 7 3", vec![0, 0, 0, 4]), ("8 1 7 1 2 5 8 9", vec![0, 0, 0, 0, 0, 0, 0, 4]), ("8 1 7 5 2 _", vec![0, 0, 0, 0, 0, 5])] {
        let mut e = app();
        e.set_left_context("我們走");
        let got: Vec<usize> = script.split_whitespace().map(|t| (send(&mut e, t), e.digits_emitted()).1).collect();
        assert_eq!(got, want, "{script}");
    }
}

/// `insert_symbol` clears a pending reread so a later digit or syllable cannot turn the syllable before it back into digits.
#[test]
fn insert_symbol_clears_a_pending_reread() {
    // Control: without `insert_symbol`, a trailing digit still turns the reread syllable back.
    let mut ctrl = app();
    ctrl.set_left_context("我們走");
    assert_eq!(run(&mut ctrl, "8 1 7").preedit, "吧");
    assert_eq!(run(&mut ctrl, "3").preedit, "8173");

    // Refuted path 1: `insert_symbol("-")` then digit key `'3'` must keep `吧-3`.
    let mut e1 = app();
    e1.set_left_context("我們走");
    assert_eq!(run(&mut e1, "8 1 7").preedit, "吧");
    assert_eq!(e1.insert_symbol("-").unwrap().unwrap().preedit, "吧-");
    assert_eq!(run(&mut e1, "3").preedit, "吧-3");

    // Refuted path 2: `insert_symbol("3")` then syllable `ㄨ` (`j _`) must keep `吧3屋` (not `8173屋`).
    let mut e2 = app();
    e2.set_left_context("我們走");
    assert_eq!(run(&mut e2, "8 1 7").preedit, "吧");
    assert_eq!(e2.insert_symbol("3").unwrap().unwrap().preedit, "吧3");
    assert_eq!(run(&mut e2, "j _").preedit, "吧3屋");
}

/// Around the turn-back: Backspace, a cursor in the middle with a picked word on its right, and what is learned.
#[test]
fn a_turn_back_in_the_middle_of_a_composition() {
    // 走 and a character of ㄏㄠˇ picked by hand (not the first), as two units.
    let start = |mut e: Engine| {
        e.set_learning(true);
        let down = run(&mut e, "y . 3 c l 3 Down");
        let list = items(&mut e, &down);
        let i = list.iter().position(|w| w.chars().count() == 1 && w != "好").expect("another character");
        pick_item(&mut e, i);
        assert_eq!(e.syllables(), ["ㄗㄡˇ", "ㄏㄠˇ"]);
        (e, list[i].clone())
    };
    let (mut e, last) = start(app());
    assert_eq!(run(&mut e, "Left 8 1 7").preedit, format!("走吧{last}"));
    let o = run(&mut e, "3 4");
    assert_eq!((o.preedit, o.cursor_utf16), (format!("走81734{last}"), 6));
    assert_eq!(run(&mut e, "BS BS").preedit, format!("走817{last}"));
    // The learner ends as it does without the rule.
    let learned = |e: Engine| {
        let (mut e, _) = start(e);
        let sent = run(&mut e, "Left 8 1 7 3 4 5 _ Right w 8 _ Enter").commit;
        (sent, e.learner().records().iter().map(|r| (r.context.clone(), r.reading.clone(), r.word.clone())).collect::<Vec<_>>())
    };
    let got = learned(app());
    assert!(got.0.contains("817345") && !got.1.is_empty(), "{got:?}");
    assert_eq!(got, learned(app_without_run_reorder()));
}

/// Pending learns dropped between the syllable and the digits behind it (learning paused, everything cleared) do not come back with the digits.
#[test]
fn a_turn_back_brings_no_dropped_learn_back() {
    // 小朋友 picked over the word shown.
    let learned = |mut e: Engine, between: &dyn Fn(&mut Engine)| {
        e.set_learning(true);
        run(&mut e, "s 0 6 e j i 6 v u l 3 Down Right Enter 8 1 7");
        between(&mut e);
        let sent = run(&mut e, "3 4 Right Enter").commit;
        (sent, e.learner().records().iter().map(|r| r.word.clone()).collect::<Vec<_>>())
    };
    let (sent, words) = learned(app(), &|_| {});
    assert!(sent.ends_with("國小學童81734") && words == ["國小學童"], "{sent} {words:?}");
    let pause = |e: &mut Engine| {
        e.set_learning(false);
        e.set_learning(true);
    };
    // An error without a store; the pending learns go either way.
    let clear = |e: &mut Engine| {
        let _ = e.learning_clear();
    };
    for between in [&pause as &dyn Fn(&mut Engine), &clear] {
        assert_eq!(learned(app(), between).1, Vec::<String>::new());
        assert_eq!(learned(app_without_run_reorder(), between).1, Vec::<String>::new());
    }
    assert_eq!(learned(app(), &pause), learned(app_without_run_reorder(), &pause));
    // The settings remove it as a word of the user.
    let dir = std::env::temp_dir().join(format!("shanjie-digits-user-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let reading = {
        let mut e = app();
        run(&mut e, "s 0 6 e j i 6 v u l 3 Down Right Enter");
        let syls = e.syllables();
        syls[syls.len() - words[0].chars().count()..].join(" ")
    };
    for remove in [false, true] {
        let user_word = |e: &mut Engine| {
            assert_eq!(e.user_words_open(&dir), None);
            e.user_word_add(&reading, &words[0]).unwrap();
            if remove {
                assert_eq!(e.user_word_remove(&reading, &words[0]), Ok(()));
            }
        };
        assert_eq!(learned(app(), &user_word), (sent.clone(), if remove { Vec::new() } else { words.clone() }));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Near the unit cap (the same in every key scheme) a run without room to turn back is not read as a syllable, so the number is what it is without the rule,
/// and no key of it sends more than it does there.
#[test]
fn a_turn_back_never_reaches_the_unit_cap() {
    let (mut e, mut off) = (app(), app_without_run_reorder());
    for scheme in [0, 1, 2] {
        e.set_key_scheme(scheme).unwrap();
        off.set_key_scheme(scheme).unwrap();
        for n in [113usize, 114, 122, 126] {
            e.reset(ResetMode::Discard);
            off.reset(ResetMode::Discard);
            let before = format!("{} y . 3", "a 8 _ ".repeat(n));
            for e in [&mut e, &mut off] {
                run(e, &before);
            }
            let read = run(&mut e, "8 1 7");
            let off_read = run(&mut off, "8 1 7");
            assert_eq!(read.preedit.ends_with('吧'), n <= 113, "scheme {scheme}, {n}: {}", read.preedit);
            assert_eq!(read.commit, off_read.commit, "scheme {scheme}, {n}");
            for k in ["3", "4", "5", "6"] {
                let (a, b) = (run(&mut e, k), run(&mut off, k));
                assert_eq!((a.commit, a.preedit), (b.commit, b.preedit), "scheme {scheme}, {n}, {k}");
            }
        }
    }
}

/// The syllable made a word with the character before or behind it: turned back, that character is what it was, and typing on frees nothing more than it does
/// without the rule. The penalty is set here, below `RHO_RUN`, so that every row is read as a syllable first.
#[test]
fn a_turn_back_leaves_the_words_around_it() {
    let mut on = app();
    on.set_digit_run_reorder(Some(5.0));
    for (left, script) in [
        ("", "j i 3 2 k 7 2 u 0 4 c j 8 4 g 4 9 2 4 2 3 6 4 5 g 4"),
        ("", "c l 4 a 8 3 g 4 9 2 4 2 3 6 4 g 4"),
        ("電話", "g 4 9 2 4 2 3 6 4 5 8 g 4"),
        ("", "r u l _ 9 2 4 3 g 4"),
        // The cursor in front of 表 and of 世: the syllable goes in between two words.
        ("", "g 4 1 u l 3 Left 9 2 4 2 3 6 4 5 g 4"),
        ("", "r u l _ g 4 Left 9 2 4 3 4 5 g 4"),
        // A Backspace left a fixed piece in front of it.
        ("", "r u l _ g 4 BS 9 2 4 3 4 5 g 4"),
        // The words around it only show whether they are still fixed when nothing but digits is typed on: a piece of a Backspace, and a word a pick fixed.
        ("", "s 0 6 u . 3 BS 0 5 4 4 5 7 BS Right"),
        ("他說", "v u . _ u 4 Left Down Right Enter 0 5 4 6 1 4 BS Right"),
    ] {
        let (a, sent_a) = screens(&mut on, left, script);
        let (b, sent_b) = screens(&mut app_without_run_reorder(), left, script);
        assert_eq!(sent_a, sent_b, "{left} {script}");
        assert_ne!(a, b, "{left} {script}: nothing was read as a syllable");
        assert_eq!(a.last(), b.last(), "{left} {script}");
        let same_from = a.iter().zip(&b).rposition(|(x, y)| x != y).unwrap() + 1;
        assert!(a.len() - same_from >= 3, "{left} {script}: {a:?} {b:?}");
    }
}

/// With B1 on the same way back holds, and the syllable alone is B1's.
#[test]
fn zhuyin_first_turns_back_too() {
    let mut e = app();
    e.set_digit_reorder_zhuyin_first(true).unwrap();
    for (left, script, want) in [("電話", "8 1 4 3 4 5 6 7", "81434567"), ("高鐵", "0 1 3 4 h _", "0134"), ("", "8 1 7", "吧")] {
        let (pre, _) = screens(&mut e, left, script);
        assert!(pre.last().unwrap().starts_with(want), "{left} {script}: {}", pre.last().unwrap());
    }
}

/// The tool hook: off, the runs of this rule are digits as before; the constant is what an engine nothing has set uses.
#[test]
fn the_run_reorder_hook() {
    let (mut a, mut off) = (app(), app_without_run_reorder());
    let mut same = app();
    same.set_digit_run_reorder(Some(core::digits::RHO_RUN));
    for script in ["8 1 7", "8 1 7 3 4", "0 1 4", "8 2 6 2 u 0 3", ". u 3"] {
        assert_eq!(shots(&mut a, "我們走", script), shots(&mut same, "我們走", script), "{script}");
    }
    assert_eq!(screens(&mut off, "我們走", "8 1 7").0.pop().unwrap(), "817");
    // Monotonicity check: lowering `rho_run` from default 5.5 to 5.0 must NEVER be stricter on `我們走 + 817`.
    let mut looser = app();
    looser.set_digit_run_reorder(Some(5.0));
    assert_eq!(screens(&mut a, "我們走", "8 1 7").0.pop().unwrap(), "吧", "default rho_run=5.5 converts 我們走+817");
    assert_eq!(screens(&mut looser, "我們走", "8 1 7").0.pop().unwrap(), "吧", "looser rho_run=5.0 must also convert 我們走+817");
}

/// Decision 2 product guards:
/// (a) Orphan neutral-tone syllables in complete multi-syllable words (`拜拜`, `明白`, `腦袋`) and middle-position
///     words (`前半天`, `早半天`) decode as Chinese in context while standalone `197` and `前107名` stay digits.
/// (b) Deleting or toggling `tone3` off after orphan-neutral insertion never causes `NoPath`.
/// (c) Decimals and dates (`2.6` vs `ㄉㄡˊ 艔`, `2.7`, `5.7`, `1/7`, `2/7`, `5/7`) stay digits.
#[test]
fn orphan_neutral_contextual_continuation_and_decimal_date_guards() {
    let mut e = app();
    // Complete multi-syllable words ending with a digit-alphabet orphan neutral syllable.
    for (script, want) in [
        ("1 9 4 1 9 7", "拜拜"),
        ("a u / 6 1 9 7", "明白"),
        ("s l 3 2 9 7", "腦袋"),
    ] {
        let (pre, _) = screens(&mut e, "", script);
        assert_eq!(pre.last().unwrap(), want, "orphan end-position word failed: {script}");
        // Deleting the preceding syllable or toggling tone3 off must never return NoPath.
        e.key(Key::new(KeyKind::Left)).unwrap();
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        e.set_tone3(false).unwrap();
        e.set_tone3(true).unwrap();
    }
    // Middle-position orphan neutral recovery (`前半天`, `早半天`) vs negative guards (`前107名`, `前107 天`, standalone `197`,
    // plus explicit keypad digits and `insert_symbol` digits which MUST NOT be promoted into Chinese).
    for (script, want) in [
        ("f u 0 6 1 0 7 w u 0 _", "前半天"),
        ("y l 3 1 0 7 w u 0 _", "早半天"),
        ("f u 0 6 1 0 7 a u / 6", "前107名"),
        ("f u 0 6 1 0 7 _ w u 0 _", "前107 天"),
        ("1 9 7", "197"),
        ("1 0 7", "107"),
    ] {
        let (pre, _) = screens(&mut e, "", script);
        assert_eq!(pre.last().unwrap(), want, "orphan middle-position / negative guard failed: {script}");
    }
    // Negative regression: explicit keypad digits `前` + Keypad(1,0,7) + `天` MUST stay `前107天`.
    {
        let mut kp = app();
        kp.set_tone3(true).unwrap();
        for ch in ['f', 'u', '0', '6'] {
            kp.key(Key::ch(ch, 0)).unwrap();
        }
        for d in ['1', '0', '7'] {
            kp.key(Key { kind: KeyKind::Keypad, ch: d, modifiers: 0 }).unwrap();
        }
        for ch in ['w', 'u', '0'] {
            kp.key(Key::ch(ch, 0)).unwrap();
        }
        let last = kp.key(Key::new(KeyKind::Space)).unwrap().preedit;
        assert_eq!(last, "前107天", "keypad digits must never be promoted by try_promote_orphan_digits");
    }
    // Negative regression: explicit `insert_symbol` digits `前` + insert_symbol("1","0","7") + `天` MUST stay `前107天`.
    {
        let mut sym = app();
        sym.set_tone3(true).unwrap();
        for ch in ['f', 'u', '0', '6'] {
            sym.key(Key::ch(ch, 0)).unwrap();
        }
        for d in ["1", "0", "7"] {
            sym.insert_symbol(d).unwrap();
        }
        for ch in ['w', 'u', '0'] {
            sym.key(Key::ch(ch, 0)).unwrap();
        }
        let last = sym.key(Key::new(KeyKind::Space)).unwrap().preedit;
        assert_eq!(last, "前107天", "insert_symbol digits must never be promoted by try_promote_orphan_digits");
    }
    // Explicit decimal and date guards (`2.6` = `ㄉㄡˊ 艔`, plus neutral-tone digit-alphabet decimals/dates).
    for b1 in [false, true] {
        let mut d = app();
        d.set_digit_reorder_zhuyin_first(b1).unwrap();
        for (script, want) in [
            ("2 . 6", "2.6"),
            ("2 . 7", "2.7"),
            ("5 . 7", "5.7"),
            ("1 / 7", "1/7"),
            ("2 / 7", "2/7"),
            ("5 / 7", "5/7"),
        ] {
            let (pre, _) = screens(&mut d, "", script);
            assert_eq!(pre.last().unwrap(), want, "decimal/date guard failed (b1={b1}): {script}");
        }
    }
}
