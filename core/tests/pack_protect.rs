//! A pack's own protect table (`<pack>-protect.tsv`, docs/spec/lexicon-and-packs.md §2.12, docs/spec/decoder.md §7; PACK-PROTECT): read by
//! `engine::load_lexicon_over` after `rerank-protect.tsv`, only for a pack whose bit is set and whose `-add.tsv` is in the packs directory; its words
//! join the manual mask and change no score. Fixture pack files in a scratch packs directory, the shipped lexicon directory.

use core::engine::*;
use core::lm::Profile;
use core::tinylm::{manual_mask, RerankLevel};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// 益斯得 (a drug name, not in the base or the overlay) as a medical pack row at the pack's three-character score, and its homophone 意思得.
const ROW: &str = "ㄧˋ-ㄙ-ㄉㄜˊ\t益斯得\t-4.04116568\tmedical\n";
const PROTECT: &str = "# fixture\n益斯得\tㄧˋ ㄙ ㄉㄜˊ\tpin\n";
const SYL: [&str; 3] = ["ㄧˋ", "ㄙ", "ㄉㄜˊ"];

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A packs directory with the shipped default packs (symlinked or copied) and the given medical files (name, text).
fn packs(tag: &str, medical: &[(&str, &[u8])]) -> Dir {
    let d = std::env::temp_dir().join(format!("shanjie-pack-protect-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (_, f) in PACK_FILES.iter().filter(|(b, _)| b & (PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME) == 0) {
        let from = root().join("data/packs").join(f);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&from, d.join(f)).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&from, d.join(f)).unwrap();
    }
    for (name, text) in medical {
        std::fs::write(d.join(name), text).unwrap();
    }
    Dir(d)
}

fn lexicon_dir() -> PathBuf {
    root().join("data/lexicon")
}

const DEFAULT: u32 = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;

fn protected(dir: &Path, mask: u32) -> Vec<bool> {
    let (lex, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((dir, mask))).unwrap();
    let syl: Vec<String> = SYL.iter().map(|s| s.to_string()).collect();
    manual_mask(&syl, &["益斯得", "意思得"], lex.manual())
}

#[test]
fn a_loaded_packs_table_protects_its_pack_word() {
    let d = packs("on", &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", PROTECT.as_bytes())]);
    assert_eq!(protected(&d.0, DEFAULT | PACK_MEDICAL), [false, true], "the candidate that drops 益斯得 is masked");
    let none = packs("none", &[("medical-add.tsv", ROW.as_bytes())]);
    assert_eq!(protected(&none.0, DEFAULT | PACK_MEDICAL), [false, false], "premise: no table, no protection");
}

/// Off means not read at all: with the bit clear, or the pack's -add.tsv missing, even a table of bad rows loads and protects nothing.
#[test]
fn a_pack_that_is_not_loaded_has_its_table_unread() {
    let bad: &[u8] = b"not a row\n";
    let d = packs("off", &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", bad)]);
    let (lex, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&d.0, DEFAULT))).expect("bit clear: the table is not read");
    let (base, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&packs("base", &[]).0, DEFAULT))).unwrap();
    assert_eq!(lex.manual().len(), base.manual().len(), "the same protect set as without any medical file");
    let noadd = packs("noadd", &[("medical-protect.tsv", bad)]);
    assert!(load_lexicon_packs_detailed(&lexicon_dir(), Some((&noadd.0, DEFAULT | PACK_MEDICAL))).is_ok(), "no -add.tsv: the pack is not loaded, its table not read");
}

#[test]
fn protection_changes_no_score_or_entry() {
    let with = packs("with", &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", PROTECT.as_bytes())]);
    let without = packs("without", &[("medical-add.tsv", ROW.as_bytes())]);
    let key: Vec<String> = SYL.iter().map(|s| s.to_string()).collect();
    let (a, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&with.0, DEFAULT | PACK_MEDICAL))).unwrap();
    let (b, _) = load_lexicon_packs_detailed(&lexicon_dir(), Some((&without.0, DEFAULT | PACK_MEDICAL))).unwrap();
    assert_eq!(a.entries(&key), b.entries(&key));
    assert_eq!(a.reading_count(), b.reading_count());
}

/// A table that is there must hold: each bad row (or bytes that are not UTF-8) fails the load naming the pack's table, a bad row with its line.
#[test]
fn bad_tables_fail_the_load_naming_the_file_and_line() {
    for (i, (text, line)) in [
        ("# c\n益斯得\tㄧˋ ㄙ ㄉㄜˊ\n".as_bytes(), Some(2)),                 // two fields
        ("意思德\tㄧˋ ㄙ ㄉㄜˊ\tn\n".as_bytes(), Some(1)),                 // in no layer under this reading
        ("益斯得\tㄧˋ ㄙ\tn\n".as_bytes(), Some(1)),                         // length differs from the syllables
        (&[0xff, 0xfe][..], None),                                           // not UTF-8
    ]
    .into_iter()
    .enumerate()
    {
        let d = packs(&format!("bad{i}"), &[("medical-add.tsv", ROW.as_bytes()), ("medical-protect.tsv", text)]);
        let err = load_lexicon_packs_detailed(&lexicon_dir(), Some((&d.0, DEFAULT | PACK_MEDICAL))).err().unwrap_or_else(|| panic!("case {i}: accepted"));
        let msg = format!("{err:?}");
        assert!(msg.contains("medical-protect.tsv"), "case {i}: {msg}");
        if let Some(n) = line {
            assert!(msg.contains(&format!("line {n}:")), "case {i}: {msg}");
            assert!(!msg.contains(d.0.to_str().unwrap()), "case {i}: a bad row names the file, not the pack folder: {msg}");
        }
        assert!(Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&d.0, DEFAULT | PACK_MEDICAL))).is_err(), "case {i}: the engine is not built");
    }
}

fn lm_file(f: &str) -> PathBuf {
    let p = root().join("data/lm").join(f);
    assert!(p.exists(), "data/lm/{f} is needed: see data/*.sha256 and docs/releases/README.md");
    p
}

fn shipping(e: &mut Engine, profile: Profile) {
    e.load_lm(&lm_file("bigram.sjlm")).unwrap();
    e.load_tinylm(&lm_file("tinylm.sjtl")).unwrap();
    e.set_profile(profile).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();
    e.set_prediction(false).unwrap();
}

/// (the n-gram's first path, what is shown once the small model's job is applied) for `syls` typed from an empty composition, rerank on.
fn typed_syls(e: &mut Engine, syls: &[&str]) -> (String, String) {
    e.reset(ResetMode::Discard);
    e.set_rerank(true).unwrap();
    let layout = Layout::Standard;
    let mut out = None;
    for &syl in syls {
        for c in syl.chars() {
            let k = match layout.key_of_tone(c) {
                Some(tk) => Key::ch(tk, 0),
                None => Key::ch(layout.key_of_symbol(c).expect("symbol has a key"), 0),
            };
            out = Some(e.key(k).unwrap());
        }
        if !syl.chars().any(|c| layout.key_of_tone(c).is_some()) {
            out = Some(e.key(Key::new(KeyKind::Space)).unwrap());
        }
    }
    let ngram = out.unwrap().preedit;
    let shown = match e.take_rerank_job() {
        Some(job) => e.apply_rerank(job.run()).unwrap().map_or(ngram.clone(), |o| o.preedit),
        None => ngram.clone(),
    };
    (ngram, shown)
}

/// A synthetic 2-char medical pack word competing against a same-span 2-char base word (`新鈔`, so `broken_curated == 0`
/// and `GAMMA_SPLIT` does not penalize the replacement — isolating `<pack>-protect.tsv` hard `manual_mask`).
const HOMOPHONE_ROW: &str = "ㄅㄧㄢˋ-ㄌㄧˋ-ㄉㄧㄢˋ\t弁利電\t-0.8\tmedical\n";
const HOMOPHONE_PROTECT: &str = "# fixture\n弁利電\tㄅㄧㄢˋ ㄌㄧˋ ㄉㄧㄢˋ\tpin\n";
const HOMOPHONE_SYL: [&str; 3] = ["ㄅㄧㄢˋ", "ㄌㄧˋ", "ㄉㄧㄢˋ"];

/// The engine, both profiles, standard strength (shipping flags plus the medical pack): the n-gram puts the pack word
/// 弁利電 first and the small model prefers the same-span homophone 便利店 (the premise, no protect table — `broken_curated == 0`
/// so `GAMMA_SPLIT` does not intervene); with the medical protect table loaded the shown word stays 弁利電. `new_shared`
/// reads the table of its own mask: shared from an engine without the medical bit and built with it, it protects;
/// shared from the protecting engine and built without the medical bit, the word is not there at all.
#[test]
fn the_engine_keeps_the_protected_pack_word_and_share_follows_its_own_mask() {
    let plain = packs("e-plain", &[("medical-add.tsv", HOMOPHONE_ROW.as_bytes())]);
    let prot = packs("e-prot", &[("medical-add.tsv", HOMOPHONE_ROW.as_bytes()), ("medical-protect.tsv", HOMOPHONE_PROTECT.as_bytes())]);
    for profile in [Profile::Chat, Profile::Formal] {
        let mut bare = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&plain.0, DEFAULT | PACK_MEDICAL))).unwrap();
        shipping(&mut bare, profile);
        assert_eq!(
            typed_syls(&mut bare, &HOMOPHONE_SYL),
            ("弁利電".to_string(), "便利店".to_string()),
            "{profile:?} premise: without the table the rerank takes 弁利電 out"
        );
        let mut e = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&prot.0, DEFAULT | PACK_MEDICAL))).unwrap();
        shipping(&mut e, profile);
        assert_eq!(typed_syls(&mut e, &HOMOPHONE_SYL), ("弁利電".to_string(), "弁利電".to_string()), "{profile:?}: the table keeps 弁利電");

        let mut off = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&prot.0, DEFAULT))).unwrap();
        shipping(&mut off, profile);
        let mut on = Engine::new_shared(&off.share().unwrap(), Layout::Standard, Some((&prot.0, DEFAULT | PACK_MEDICAL))).unwrap();
        on.set_profile(profile).unwrap();
        on.set_rerank_level(RerankLevel::Standard).unwrap();
        on.set_prediction(false).unwrap();
        assert_eq!(
            typed_syls(&mut on, &HOMOPHONE_SYL),
            ("弁利電".to_string(), "弁利電".to_string()),
            "{profile:?}: shared, built with the medical bit, protects"
        );
        let mut back = Engine::new_shared(&e.share().unwrap(), Layout::Standard, Some((&prot.0, DEFAULT))).unwrap();
        back.set_profile(profile).unwrap();
        back.set_rerank_level(RerankLevel::Standard).unwrap();
        back.set_prediction(false).unwrap();
        assert_eq!(
            typed_syls(&mut off, &HOMOPHONE_SYL).1,
            typed_syls(&mut back, &HOMOPHONE_SYL).1,
            "{profile:?}: shared, built without the medical bit, equals the engine without it"
        );
    }
}

/// docs/spec/lexicon-and-packs.md §2.12, §12: `PACK_ASTRO` loads `astro-protect.tsv` only while bit 7 is set
/// and `astro-add.tsv` is present, and protects both pack words and base/overlay words listed in it.
#[test]
fn the_astro_pack_protect_table_loads_only_with_pack_astro() {
    let d = packs("astro-on", &[("astro-add.tsv", HOMOPHONE_ROW.as_bytes()), ("astro-protect.tsv", HOMOPHONE_PROTECT.as_bytes())]);
    let (lex_on, _) = load_lexicon_packs(&lexicon_dir(), Some((&d.0, PACK_ASTRO))).unwrap();
    let (lex_off, _) = load_lexicon_packs(&lexicon_dir(), Some((&d.0, DEFAULT))).unwrap();
    let syl = vec!["ㄅㄧㄢˋ".to_string(), "ㄌㄧˋ".to_string(), "ㄉㄧㄢˋ".to_string()];
    assert_eq!(manual_mask(&syl, &["弁利電", "便利店"], lex_on.manual()), [false, true], "astro-protect.tsv masks with PACK_ASTRO");
    assert_eq!(manual_mask(&syl, &["弁利電", "便利店"], lex_off.manual()), [false, false], "astro-protect.tsv unread without PACK_ASTRO");
}

/// What is shown for the last job of `e`, else `ngram`.
fn settle(e: &mut Engine, ngram: String) -> String {
    match e.take_rerank_job() {
        Some(job) => e.apply_rerank(job.run()).unwrap().map_or(ngram.clone(), |o| o.preedit),
        None => ngram,
    }
}

fn type_on(e: &mut Engine, syls: &[&str]) -> String {
    let mut shown = String::new();
    for c in syls.iter().flat_map(|s| s.chars()) {
        let k = Layout::Standard.key_of_tone(c).unwrap_or_else(|| Layout::Standard.key_of_symbol(c).expect("symbol has a key"));
        shown = e.key(Key::ch(k, 0)).unwrap().preedit;
    }
    shown
}

fn choose(e: &mut Engine, word: &str) -> String {
    let mut o = e.key(Key::new(KeyKind::Space)).unwrap();
    for _ in 0..500 {
        if o.candidates[o.selected.unwrap()] == word {
            return e.key(Key::new(KeyKind::Enter)).unwrap().preedit;
        }
        o = e.key(Key::new(KeyKind::Right)).unwrap();
    }
    panic!("{word} is not a candidate");
}

/// docs/spec/decoder.md §7: with a `whole` row the engine keeps the pack word typed alone, also behind punctuation, and leaves it to the rerank as soon as
/// the stretch is part of a sentence: more syllables, a word picked in the window on either side, an English word (also across a space), an open English
/// run on either side, which frees the word already shown and gives it back when it goes. A plain row holds in all of them.
#[test]
fn a_whole_row_holds_alone_and_not_in_a_sentence() {
    const GO: &str = "ㄑㄩˋ";
    // From "comma behind" on: what is typed when the word alone has been settled.
    const CASES: [&str; 25] = [
        "alone", "comma", "sentence", "picked before", "picked behind", "english", "english, space", "digits in front",
        "syllables over a space in front",
        "comma behind", "run in front", "run behind", "run gone", "run over a space", "run over a space in front", "digits behind", "digits gone",
        "digits behind, then Home", "ASCII run behind", "ASCII mark behind", "ASCII run over a space",
        "syllables over a space", "ASCII mark, then letters", "digit gone", "digit half gone",
    ];
    let add: (&str, &[u8]) = ("medical-add.tsv", HOMOPHONE_ROW.as_bytes());
    let whole = HOMOPHONE_PROTECT.replace("\tpin\n", "\tpin\twhole\n");
    let dirs = [packs("w-none", &[add]), packs("w-whole", &[add, ("medical-protect.tsv", whole.as_bytes())]), packs("w-plain", &[add, ("medical-protect.tsv", HOMOPHONE_PROTECT.as_bytes())])];
    let shown: Vec<Vec<(&str, bool)>> = dirs
        .iter()
        .map(|d| {
            let mut e = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&d.0, DEFAULT | PACK_MEDICAL))).unwrap();
            shipping(&mut e, Profile::Chat);
            e.set_rerank(true).unwrap();
            e.set_english(true).unwrap();
            CASES
                .into_iter()
                .map(|case| {
                    e.reset(ResetMode::Discard);
                    match case {
                        "comma" => drop(e.key(Key::ch(',', MOD_SHIFT)).unwrap()),
                        "sentence" => drop(type_on(&mut e, &[GO])),
                        "picked before" | "picked behind" => {
                            type_on(&mut e, &[GO]);
                            choose(&mut e, "去");
                            if case == "picked behind" {
                                e.key(Key::new(KeyKind::Home)).unwrap();
                            }
                        }
                        "english" | "english, space" => {
                            let spaces = if case == "english" { " " } else { "  " };
                            for c in format!("rust{spaces}").chars() {
                                e.key(if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }).unwrap();
                            }
                        }
                        "syllables over a space in front" => {
                            e.set_space_behavior(2).unwrap();
                            let shown = type_on(&mut e, &["ㄏㄣˇ", "ㄏㄠˇ"]);
                            settle(&mut e, shown);
                            assert!(e.key(Key::new(KeyKind::Space)).unwrap().preedit.ends_with(' '), "premise: a space unit");
                        }
                        "digits in front" => {
                            for c in "15".chars() {
                                e.key(Key::ch(c, 0)).unwrap();
                            }
                        }
                        _ => {}
                    }
                    let mut ngram = type_on(&mut e, &HOMOPHONE_SYL);
                    assert!(ngram.contains("弁利電"), "{case} premise: the n-gram puts the pack word first: {ngram}");
                    // `_` is Space, `<` Home, `~` Backspace; the rest are keys. The job of every key is run, as in the App.
                    let ascii = case.starts_with("ASCII");
                    let more = match case {
                        "comma behind" => ",",
                        "run in front" => "<E",
                        "run behind" => "E",
                        "run gone" => "E~",
                        "run over a space" => "_E",
                        "run over a space in front" => "<_<E",
                        "digits behind" => "2026",
                        "digits gone" => "2026~~~~",
                        "digit gone" => "202~~~",
                        "digit half gone" => "202~", // the two keys left are an unfinished syllable again: the output of this very key has the word back
                        "digits behind, then Home" => "2026<",
                        "ASCII run behind" => "eps",
                        "ASCII mark behind" => "-",
                        "ASCII mark, then letters" => "-q3",
                        "syllables over a space" => "_cp3cl3",
                        "ASCII run over a space" => "_eps",
                        _ => "",
                    };
                    e.set_space_behavior(if more.contains('_') { 2 } else { 0 }).unwrap();
                    if !more.is_empty() {
                        ngram = settle(&mut e, ngram);
                    }
                    for c in more.chars() {
                        if ascii && c != '_' {
                            e.set_ascii(true).unwrap();
                        }
                        ngram = e
                            .key(match c {
                                '_' => Key::new(KeyKind::Space),
                                '<' => Key::new(KeyKind::Home),
                                '~' => Key::new(KeyKind::Backspace),
                                ',' => Key::ch(',', MOD_SHIFT),
                                'E' => Key::ch('e', MOD_SHIFT),
                                c => Key::ch(c, 0),
                            })
                            .unwrap()
                            .preedit;
                        ngram = settle(&mut e, ngram);
                    }
                    e.set_ascii(false).unwrap();
                    assert!(!more.contains('_') || ngram.contains(' '), "{case} premise: a space unit: {ngram}");
                    assert!(case != "english, space" || ngram.contains("rust "), "premise: a space unit stands between: {ngram}");
                    (case, settle(&mut e, ngram).contains("弁利電"))
                })
                .collect()
        })
        .collect();
    let want = |f: fn(&str) -> bool| CASES.map(|c| (c, f(c))).to_vec();
    assert_eq!(shown[0], want(|_| false), "premise: without a table the rerank takes it out everywhere");
    assert_eq!(shown[1], want(|c| matches!(c, "alone" | "comma" | "comma behind" | "run gone" | "digits gone" | "digit gone" | "digit half gone" | "ASCII mark behind" | "ASCII mark, then letters")), "a `whole` row");
    assert_eq!(shown[2], want(|_| true), "a plain row");
}

/// The same rule in the Shuangpin composition (Microsoft scheme: `bm li dm`), where the confirmed words stand before the stretch.
#[test]
fn a_whole_row_holds_alone_and_not_in_a_sentence_in_shuangpin() {
    let add: (&str, &[u8]) = ("medical-add.tsv", HOMOPHONE_ROW.as_bytes());
    let whole = HOMOPHONE_PROTECT.replace("\tpin\n", "\tpin\twhole\n");
    let dirs = [packs("f-none", &[add]), packs("f-whole", &[add, ("medical-protect.tsv", whole.as_bytes())]), packs("f-plain", &[add, ("medical-protect.tsv", HOMOPHONE_PROTECT.as_bytes())])];
    let shown: Vec<[bool; 4]> = dirs
        .iter()
        .map(|d| {
            let mut e = Engine::new_with_packs(&lexicon_dir(), Layout::Flypy, Some((&d.0, DEFAULT | PACK_MEDICAL))).unwrap();
            shipping(&mut e, Profile::Chat);
            e.set_rerank(true).unwrap();
            ["alone", "sentence", "picked before", "unfinished behind"].map(|case| {
                e.reset(ResetMode::Discard);
                let keys = match case {
                    "alone" => "bmlidm",
                    "unfinished behind" => "bmlidmq",
                    _ => "qubmlidm",
                };
                let mut o = keys.chars().map(|c| e.key(Key::ch(c, 0)).unwrap()).last().unwrap();
                if case == "picked before" {
                    let at = (0..40)
                        .find_map(|_| {
                            let at = o.candidates.iter().position(|w| w == "去");
                            if at.is_none() {
                                o = e.key(Key::ch('=', 0)).unwrap();
                            }
                            at
                        })
                        .expect("去 is a candidate");
                    o = e.pick(at).unwrap().unwrap();
                }
                assert!(o.preedit.contains("弁利電"), "{case} premise: the n-gram puts the pack word first: {}", o.preedit);
                settle(&mut e, o.preedit).contains("弁利電")
            })
        })
        .collect();
    assert_eq!(shown, [[false; 4], [true, false, false, false], [true; 4]], "without a table, with a `whole` row, with a plain row");
}

/// The word is decoded again only when it stops or starts standing alone: once for a run, whatever its length. A settings call that turns the
/// unfinished syllable into a run frees the word like a key does.
#[test]
fn a_whole_row_costs_one_decode_when_the_answer_changes() {
    let whole = HOMOPHONE_PROTECT.replace("\tpin\n", "\tpin\twhole\n");
    let d = packs("w-cost", &[("medical-add.tsv", HOMOPHONE_ROW.as_bytes()), ("medical-protect.tsv", whole.as_bytes())]);
    let mut e = Engine::new_with_packs(&lexicon_dir(), Layout::Standard, Some((&d.0, DEFAULT | PACK_MEDICAL))).unwrap();
    shipping(&mut e, Profile::Chat);
    e.set_rerank(true).unwrap();
    e.set_english(true).unwrap();
    let shown = type_on(&mut e, &HOMOPHONE_SYL);
    assert_eq!(settle(&mut e, shown), "弁利電", "premise: held alone");
    let before = e.decodes();
    let steps: Vec<u64> = "Epsom"
        .chars()
        .map(|c| {
            let shown = e.key(Key::ch(c.to_ascii_lowercase(), if c == 'E' { MOD_SHIFT } else { 0 })).unwrap().preedit;
            settle(&mut e, shown);
            e.decodes() - before
        })
        .collect();
    assert_eq!(steps, [1; 5], "the first letter decodes, the others do not");

    e.reset(ResetMode::Discard);
    type_on(&mut e, &HOMOPHONE_SYL);
    let shown = type_on(&mut e, &["ㄍㄟ"]);
    assert_eq!(settle(&mut e, shown), "弁利電ㄍㄟ", "premise: an unfinished syllable does not count");
    let shown = e.set_ascii(true).unwrap().preedit;
    assert!(!settle(&mut e, shown).contains("弁利電"), "its keys are an English run now");
}
