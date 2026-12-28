//! acg-pack engine tests (docs/spec/lexicon-and-packs.md §4.1, §4.2, §5.8; the quote pack bit: docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2, §7.3): the shipping toggle path (`Engine::new_with_packs`, the
//! same constructor `shanjie_engine_new_packs` calls) with a pack that changes the result. Real lexicon and model
//! (data/lm/bigram.sjlm); fails loudly without them, never skips. The pack is a fixture written here, so the test does not
//! depend on the generated data/packs/acg-add.tsv.
use core::engine::*;
use core::lm::{Profile, EOS_SCALE, WORD_PEN};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn lm_path() -> PathBuf {
    let p = root().join("data/lm/bigram.sjlm");
    assert!(root().join("data/lm/classes.sjc").exists(), "data/lm/classes.sjc is missing: gh release download classes-v5 -R Nanako0129/shanjie -p classes.sjc -D data/lm");
    assert!(p.exists(), "data/lm/bigram.sjlm is missing: gh release download model-v6 -R Nanako0129/shanjie -p bigram.sjlm -D data/lm");
    p
}

/// Two names the base lexicon lacks, with the scores build_acg_pack.py gives 3- and 5-character words.
const PACK: &str = "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-5.00000000\tacg\nㄧㄥˊ-ㄏㄨㄛˇ-ㄔㄨㄥˊ-ㄓ-ㄇㄨˋ\t螢火蟲之慕\t-5.00000000\tacg\n";

fn tempdir(name: &str, pack: Option<&str>) -> PathBuf {
    tempdir_files(name, &pack.map(|p| ("acg-add.tsv", p)).into_iter().collect::<Vec<_>>())
}

fn tempdir_files(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("shanjie-pack-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (f, text) in files {
        std::fs::write(d.join(f), text).unwrap();
    }
    d
}

fn is_tone(c: char) -> bool {
    "ˊˇˋ˙".contains(c)
}
const L: Layout = Layout::Standard;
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

/// Every output of the same key sequences, per profile: the decode (preedit), the candidate window (Down opens it) and
/// the V3 prediction row (pending ㄋ after a left context).
fn run(packs: Option<(&Path, u32)>) -> Vec<Output> {
    let mut e = Engine::new_with_packs(&root().join("data/lexicon"), L, packs).unwrap();
    e.load_lm(&lm_path()).unwrap();
    let mut outs = Vec::new();
    for profile in [Profile::Chat, Profile::Formal] {
        e.set_profile(profile).unwrap();
        for (left, syls, pending) in [
            ("", vec!["ㄉㄧㄥˋ", "ㄩㄢˊ", "ㄊㄤˊ"], ""),
            ("", vec!["ㄧㄥˊ", "ㄏㄨㄛˇ", "ㄔㄨㄥˊ", "ㄓ", "ㄇㄨˋ"], ""),
            ("", vec!["ㄋㄧˇ", "ㄏㄠˇ", "ㄕˋ", "ㄐㄧㄝˋ"], ""),
            ("我想喝一杯", vec![], "ㄋ"),
        ] {
            e.reset(ResetMode::Discard);
            // docs/spec/prediction.md §5: the window is the subject of the first three sequences, and it now lists a prediction
            // row first; only the last sequence (the row, with a pending syllable) keeps the row on.
            e.set_prediction(!pending.is_empty()).unwrap();
            e.set_left_context(left);
            let mut keys: Vec<Key> = syls.iter().flat_map(|s| syl_keys(s)).collect();
            keys.extend(pending.chars().map(|c| Key::ch(L.key_of_symbol(c).unwrap(), 0)));
            for k in keys {
                outs.push(e.key(k).unwrap());
            }
            outs.push(e.key(Key::new(KeyKind::Down)).unwrap());
        }
    }
    outs
}

/// The engine keeps no pack text (docs/spec/lexicon-and-packs.md §1): `load_lm` caps the packs' layer from what the layer knows of its rows, so a
/// second `load_lm` on the same engine gives the same outputs as the first, with the shipping packs on (the anime pack's forced and unseen words included).
#[test]
fn a_second_load_lm_on_an_engine_with_packs_gives_the_same_outputs() {
    let pdir = root().join("data/packs");
    let mut e = Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&pdir, PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY))).unwrap();
    let mut outs: Vec<Vec<Output>> = Vec::new();
    for _ in 0..2 {
        e.load_lm(&lm_path()).unwrap();
        let mut o = Vec::new();
        // 榊遊矢 (a pack word), 伏黑惠 and 五條悟 (names of the pack), a plain sentence.
        for syls in [vec!["ㄕㄣˊ", "ㄧㄡˊ", "ㄕˇ"], vec!["ㄈㄨˊ", "ㄏㄟ", "ㄏㄨㄟˋ"], vec!["ㄨˇ", "ㄊㄧㄠˊ", "ㄨˋ"], vec!["ㄋㄧˇ", "ㄏㄠˇ", "ㄕˋ", "ㄐㄧㄝˋ"]] {
            e.reset(ResetMode::Discard);
            for k in syls.iter().flat_map(|s| syl_keys(s)) {
                o.push(e.key(k).unwrap());
            }
            o.push(e.key(Key::new(KeyKind::Down)).unwrap());
        }
        outs.push(o);
    }
    assert!(outs[0].iter().any(|o| o.preedit == "榊遊矢"), "premise: the pack is on");
    assert!(outs[0] == outs[1], "the second load_lm changed an output");
}

#[test]
fn the_pack_switch_changes_the_result_and_off_is_identical_to_no_pack_file() {
    let (none, with) = (tempdir("none", None), tempdir("with", Some(PACK)));
    let plain = run(None); // Engine::new, as before the pack existed
    assert!(plain.iter().any(|o| !o.candidates.is_empty()), "the sequences must open a candidate window");
    assert!(plain.iter().any(|o| o.selected.is_none() && !o.candidates.is_empty()), "the sequences must show a prediction row");
    // Off: bit 0 clear with the file present, and bit 0 set with no file: both are the engine without the pack.
    assert!(run(Some((&with, 0))) == plain, "mask 0 with the pack file present differs from no pack");
    assert!(run(Some((&none, PACK_ACG))) == plain, "a missing pack file changes the engine");
    // On: the pack word is the window's first candidate, in both profiles. Without the pack the window's first
    // candidate is only the last word (元堂, 汁木; measured), also in formal, where the sentence decode alone
    // already spells both names (chat spells 定元堂 and 螢火蟲之目; measured with shanjie-eval --dump).
    let on = run(Some((&with, PACK_ACG)));
    assert!(on != plain);
    let firsts = |outs: &[Output], word: &str| outs.iter().filter(|o| o.selected == Some(0) && o.candidates.first().map(String::as_str) == Some(word)).count();
    for word in ["訂源堂", "螢火蟲之慕"] {
        assert_eq!(firsts(&on, word), 2, "{word} is not the first candidate in chat and formal with the pack");
        assert_eq!(firsts(&plain, word), 0, "{word} is already the first candidate without the pack");
    }
    for d in [none, with] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §4.1: the IT+AI pack is bit 2 (`PACK_IT`) and reads `it-add.tsv`, appended after the anime pack. Its own switch
/// through the shipping constructor, alone and with the anime pack; off (the bit clear, or no file) is the engine without it.
/// 圖像生成 is one of the hand-written words the shipping decoder does not already type right (chat and formal both spell 圖象生成; measured with the CLI)
/// and that the pack does win back in the sentence decode, at the 4-character length score before BONUS (the shipped row is 3 higher, which only widens the margin).
const IT_PACK: &str = "ㄊㄨˊ-ㄒㄧㄤˋ-ㄕㄥ-ㄔㄥˊ\t圖像生成\t-6.60980192\tit\n";

/// The first candidate of the window after typing `syls`, per profile.
fn window_first(packs: Option<(&Path, u32)>, syls: &[&str]) -> Vec<String> {
    let mut e = Engine::new_with_packs(&root().join("data/lexicon"), L, packs).unwrap();
    e.load_lm(&lm_path()).unwrap();
    [Profile::Chat, Profile::Formal]
        .iter()
        .map(|&p| {
            e.set_profile(p).unwrap();
            e.reset(ResetMode::Discard);
            e.set_prediction(false).unwrap();
            for k in syls.iter().flat_map(|s| syl_keys(s)) {
                e.key(k).unwrap();
            }
            e.key(Key::new(KeyKind::Down)).unwrap().candidates[0].clone()
        })
        .collect()
}

#[test]
fn the_it_pack_has_its_own_bit_and_file() {
    assert_eq!(PACK_IT, 4);
    assert_eq!(PACK_ALL, PACK_ACG | PACK_QUOTES | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME);
    let syls = ["ㄊㄨˊ", "ㄒㄧㄤˋ", "ㄕㄥ", "ㄔㄥˊ"];
    let (both, none) = (tempdir("it-both", Some(PACK)), tempdir("it-none", None));
    std::fs::write(both.join("it-add.tsv"), IT_PACK).unwrap();
    let plain = window_first(None, &syls);
    assert!(plain.iter().all(|w| w != "圖像生成"), "the word is already the first candidate without the pack: {plain:?}");
    // Bit clear with the file present, and the bit set with no file: both are the engine without the IT pack.
    assert_eq!(window_first(Some((&both, PACK_ACG)), &syls), plain, "it-add.tsv was read without the IT bit");
    assert_eq!(window_first(Some((&none, PACK_IT)), &syls), plain, "a missing it-add.tsv changes the engine");
    assert_eq!(window_first(Some((&both, PACK_IT)), &syls), vec!["圖像生成"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT)), &syls), vec!["圖像生成"; 2]);
    // The anime pack's word still works beside it.
    let acg = window_first(Some((&both, PACK_ACG | PACK_IT)), &["ㄉㄧㄥˋ", "ㄩㄢˊ", "ㄊㄤˊ"]);
    assert_eq!(acg, vec!["訂源堂"; 2]);
    for d in [both, none] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §4.1, §8.3: the beauty pack is bit 4 (`PACK_BEAUTY`, value 16) and reads `beauty-add.tsv`,
/// appended after the IT pack. Same checks as the IT pack: its own bit and file, off (bit clear, or no file) is the engine without it, and it sits beside the others.
/// The fixture row is a made-up word the base lexicon cannot spell (a fixture, so the test does not depend on the generated data/packs/beauty-add.tsv), scored like the IT row.
const BEAUTY_PACK: &str = "ㄅㄧˋ-ㄌㄧˇ-ㄐㄧㄥ-ㄏㄨㄚˊ\t碧莉菁華\t-6.60980192\tbeauty\n";

#[test]
fn the_beauty_pack_has_its_own_bit_and_file() {
    assert_eq!(PACK_BEAUTY, 16);
    assert_eq!(PACK_ALL, PACK_ACG | PACK_QUOTES | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME);
    let syls = ["ㄅㄧˋ", "ㄌㄧˇ", "ㄐㄧㄥ", "ㄏㄨㄚˊ"];
    let (both, none) = (tempdir("beauty-both", Some(PACK)), tempdir("beauty-none", None));
    std::fs::write(both.join("beauty-add.tsv"), BEAUTY_PACK).unwrap();
    std::fs::write(both.join("it-add.tsv"), IT_PACK).unwrap();
    let plain = window_first(None, &syls);
    assert!(plain.iter().all(|w| w != "碧莉菁華"), "the word is already the first candidate without the pack: {plain:?}");
    // Bit clear with the file present, and the bit set with no file: both are the engine without the beauty pack.
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT)), &syls), plain, "beauty-add.tsv was read without the beauty bit");
    assert_eq!(window_first(Some((&none, PACK_BEAUTY)), &syls), plain, "a missing beauty-add.tsv changes the engine");
    assert_eq!(window_first(Some((&both, PACK_BEAUTY)), &syls), vec!["碧莉菁華"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT | PACK_BEAUTY)), &syls), vec!["碧莉菁華"; 2]);
    // The other packs' words still work beside it.
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT | PACK_BEAUTY)), &["ㄉㄧㄥˋ", "ㄩㄢˊ", "ㄊㄤˊ"]), vec!["訂源堂"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT | PACK_BEAUTY)), &["ㄊㄨˊ", "ㄒㄧㄤˋ", "ㄕㄥ", "ㄔㄥˊ"]), vec!["圖像生成"; 2]);
    for d in [both, none] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §4.1: the medical pack is bit 5 (`PACK_MEDICAL`, 32) and the legal pack bit 6 (`PACK_LEGAL`, 64); they read `medical-add.tsv` and
/// `legal-add.tsv`, appended after the beauty pack in that order. Each has its own bit and file, off (bit clear, or no file) is the engine without it (every output
/// of `run`-style typing, both profiles), and each sits beside the others. The fixture rows are made-up words the base lexicon cannot spell (fixtures, so the test
/// does not depend on a shipped pack file), scored like the IT row.
const MEDICAL_PACK: &str = "ㄒㄧㄣ-ㄍㄨㄢˇ-ㄔㄠ-ㄕㄥ\t心管超聲\t-6.60980192\tmedical\n";
const LEGAL_PACK: &str = "ㄑㄩㄢˊ-ㄈㄚˇ-ㄩㄢˋ-ㄉㄧㄢˇ\t權法院典\t-6.60980192\tlegal\n";

#[test]
fn the_medical_and_legal_packs_have_their_own_bits_and_files() {
    assert_eq!((PACK_MEDICAL, PACK_LEGAL, PACK_ASTRO, PACK_ACGMEME), (32, 64, 128, 256));
    assert_eq!(PACK_FILES[5], (PACK_MEDICAL, "medical-add.tsv"));
    assert_eq!(PACK_FILES[6], (PACK_LEGAL, "legal-add.tsv"));
    assert_eq!(PACK_FILES[7], (PACK_ASTRO, "astro-add.tsv"));
    assert_eq!(PACK_FILES[8], (PACK_ACGMEME, "acgmeme-add.tsv"));
    assert_eq!(PACK_FILES.len(), 9);
    let m_syls = ["ㄒㄧㄣ", "ㄍㄨㄢˇ", "ㄔㄠ", "ㄕㄥ"];
    let l_syls = ["ㄑㄩㄢˊ", "ㄈㄚˇ", "ㄩㄢˋ", "ㄉㄧㄢˇ"];
    let (both, none) = (tempdir("ml-both", Some(PACK)), tempdir("ml-none", None));
    std::fs::write(both.join("medical-add.tsv"), MEDICAL_PACK).unwrap();
    std::fs::write(both.join("legal-add.tsv"), LEGAL_PACK).unwrap();
    std::fs::write(both.join("it-add.tsv"), IT_PACK).unwrap();
    let (m_plain, l_plain) = (window_first(None, &m_syls), window_first(None, &l_syls));
    assert!(m_plain.iter().all(|w| w != "心管超聲") && l_plain.iter().all(|w| w != "權法院典"), "a fixture word is already the first candidate without its pack: {m_plain:?} {l_plain:?}");
    // Bit clear with the files present, and the bit set with no file: both are the engine without the pack.
    let not_ml = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;
    assert_eq!(window_first(Some((&both, not_ml)), &m_syls), m_plain, "medical-add.tsv was read without the medical bit");
    assert_eq!(window_first(Some((&both, not_ml)), &l_syls), l_plain, "legal-add.tsv was read without the legal bit");
    assert_eq!(window_first(Some((&both, PACK_LEGAL)), &m_syls), m_plain, "medical-add.tsv was read with the legal bit");
    assert_eq!(window_first(Some((&both, PACK_MEDICAL)), &l_syls), l_plain, "legal-add.tsv was read with the medical bit");
    assert_eq!(window_first(Some((&none, PACK_MEDICAL)), &m_syls), m_plain, "a missing medical-add.tsv changes the engine");
    assert_eq!(window_first(Some((&none, PACK_LEGAL)), &l_syls), l_plain, "a missing legal-add.tsv changes the engine");
    // On: each bit gives its word (chat and formal), alone and with the other packs.
    assert_eq!(window_first(Some((&both, PACK_MEDICAL)), &m_syls), vec!["心管超聲"; 2]);
    assert_eq!(window_first(Some((&both, PACK_LEGAL)), &l_syls), vec!["權法院典"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &m_syls), vec!["心管超聲"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &l_syls), vec!["權法院典"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &["ㄊㄨˊ", "ㄒㄧㄤˋ", "ㄕㄥ", "ㄔㄥˊ"]), vec!["圖像生成"; 2], "the IT pack's word beside them");
    // Whole outputs (every key, the window, the prediction row, both profiles): a missing file with the bit set, or the bit clear, is the engine without the pack.
    let (plain, without) = (run(None), tempdir_files("ml-without", &[("acg-add.tsv", PACK), ("it-add.tsv", IT_PACK)]));
    assert!(run(Some((&none, PACK_MEDICAL | PACK_LEGAL))) == plain, "missing medical and legal files change the engine");
    assert!(run(Some((&both, not_ml))) == run(Some((&without, not_ml))), "medical-add.tsv or legal-add.tsv was read with their bits clear");
    for d in [both, none, without] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §4.1, §12: the astrology pack is bit 7 (`PACK_ASTRO`, 128) and reads `astro-add.tsv`,
/// appended after the legal pack. Fixture row is a made-up word the base lexicon cannot spell.
const ASTRO_PACK: &str = "ㄗˇ-ㄒㄧㄥ-ㄍㄨㄚˋ-ㄒㄧㄤˋ\t紫星卦象\t-6.60980192\tastro\n";

#[test]
fn the_astro_pack_has_its_own_bit_and_file() {
    assert_eq!(PACK_ASTRO, 128);
    assert_eq!(PACK_FILES[7], (PACK_ASTRO, "astro-add.tsv"));
    let syls = ["ㄗˇ", "ㄒㄧㄥ", "ㄍㄨㄚˋ", "ㄒㄧㄤˋ"];
    let (both, none) = (tempdir("astro-both", Some(PACK)), tempdir("astro-none", None));
    std::fs::write(both.join("astro-add.tsv"), ASTRO_PACK).unwrap();
    std::fs::write(both.join("legal-add.tsv"), LEGAL_PACK).unwrap();
    let plain = window_first(None, &syls);
    assert!(plain.iter().all(|w| w != "紫星卦象"), "fixture already first without pack: {plain:?}");
    let not_astro = PACK_ALL & !PACK_ASTRO;
    assert_eq!(window_first(Some((&both, not_astro)), &syls), plain, "astro-add.tsv was read without PACK_ASTRO");
    assert_eq!(window_first(Some((&none, PACK_ASTRO)), &syls), plain, "missing astro-add.tsv changes the engine");
    assert_eq!(window_first(Some((&both, PACK_ASTRO)), &syls), vec!["紫星卦象"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &syls), vec!["紫星卦象"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &["ㄑㄩㄢˊ", "ㄈㄚˇ", "ㄩㄢˋ", "ㄉㄧㄢˇ"]), vec!["權法院典"; 2]);
    assert!(run(Some((&none, PACK_ASTRO))) == run(None), "missing astro-add.tsv changes full output");
    for d in [both, none] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §4.1, §13: the anime meme quotes pack is bit 8 (`PACK_ACGMEME`, 256) and reads `acgmeme-add.tsv`,
/// appended after the astrology pack. Fixture row is a made-up word the base lexicon cannot spell.
const ACGMEME_PACK: &str = "ㄇㄧˊ-ㄧㄣ-ㄊㄞˊ-ㄘˊ\t迷因台詞\t-6.60980192\tacgmeme\n";

#[test]
fn the_acgmeme_pack_has_its_own_bit_and_file() {
    assert_eq!(PACK_ACGMEME, 256);
    assert_eq!(PACK_FILES[8], (PACK_ACGMEME, "acgmeme-add.tsv"));
    let syls = ["ㄇㄧˊ", "ㄧㄣ", "ㄊㄞˊ", "ㄘˊ"];
    let (both, none) = (tempdir("acgmeme-both", Some(PACK)), tempdir("acgmeme-none", None));
    std::fs::write(both.join("acgmeme-add.tsv"), ACGMEME_PACK).unwrap();
    std::fs::write(both.join("astro-add.tsv"), ASTRO_PACK).unwrap();
    let plain = window_first(None, &syls);
    assert!(plain.iter().all(|w| w != "迷因台詞"), "fixture already first without pack: {plain:?}");
    let not_acgmeme = PACK_ALL & !PACK_ACGMEME;
    assert_eq!(window_first(Some((&both, not_acgmeme)), &syls), plain, "acgmeme-add.tsv was read without PACK_ACGMEME");
    assert_eq!(window_first(Some((&none, PACK_ACGMEME)), &syls), plain, "missing acgmeme-add.tsv changes the engine");
    assert_eq!(window_first(Some((&both, PACK_ACGMEME)), &syls), vec!["迷因台詞"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &syls), vec!["迷因台詞"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ALL)), &["ㄗˇ", "ㄒㄧㄥ", "ㄍㄨㄚˋ", "ㄒㄧㄤˋ"]), vec!["紫星卦象"; 2]);
    assert!(run(Some((&none, PACK_ACGMEME))) == run(None), "missing acgmeme-add.tsv changes full output");
    for d in [both, none] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §4.1, §9.3: the meme pack is bit 3 (`PACK_MEME`, value 8) and reads `meme-add.tsv`, appended after the IT pack and before the beauty pack.
/// Same checks as the beauty pack: its own bit and file, off (bit clear, or no file) is the engine without it, and it sits beside the others.
/// The fixture row is a made-up word the base lexicon cannot spell (a fixture, so the test does not depend on the generated data/packs/meme-add.tsv), scored like the IT row.
const MEME_PACK: &str = "ㄇㄧˊ-ㄧㄣ-ㄍㄨㄥˇ-ㄕˋ\t迷因公式\t-6.60980192\tmeme\n";

#[test]
fn the_meme_pack_has_its_own_bit_and_file() {
    assert_eq!(PACK_MEME, 8);
    assert_eq!(PACK_ALL, PACK_ACG | PACK_QUOTES | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME);
    // read in bit order: the meme pack after the IT pack and before the beauty pack (docs/spec/lexicon-and-packs.md §4.1)
    assert_eq!(PACK_FILES[3], (PACK_MEME, "meme-add.tsv"));
    assert_eq!(PACK_FILES[4], (PACK_BEAUTY, "beauty-add.tsv"));
    let syls = ["ㄇㄧˊ", "ㄧㄣ", "ㄍㄨㄥˇ", "ㄕˋ"];
    let (both, none) = (tempdir("meme-both", Some(PACK)), tempdir("meme-none", None));
    std::fs::write(both.join("meme-add.tsv"), MEME_PACK).unwrap();
    std::fs::write(both.join("it-add.tsv"), IT_PACK).unwrap();
    std::fs::write(both.join("beauty-add.tsv"), BEAUTY_PACK).unwrap();
    let plain = window_first(None, &syls);
    assert!(plain.iter().all(|w| w != "迷因公式"), "the word is already the first candidate without the pack: {plain:?}");
    // Bit clear with the file present, and the bit set with no file: both are the engine without the meme pack (window_first reads chat and formal).
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT | PACK_BEAUTY)), &syls), plain, "meme-add.tsv was read without the meme bit");
    assert_eq!(window_first(Some((&none, PACK_MEME)), &syls), plain, "a missing meme-add.tsv changes the engine");
    assert_eq!(window_first(Some((&both, PACK_MEME)), &syls), vec!["迷因公式"; 2]);
    assert_eq!(window_first(Some((&both, PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY)), &syls), vec!["迷因公式"; 2]);
    // The other packs' words still work beside it, and with the meme bit on they are the same as without it.
    let on = Some((both.as_path(), PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY));
    let off = Some((both.as_path(), PACK_ACG | PACK_IT | PACK_BEAUTY));
    for other in [&["ㄉㄧㄥˋ", "ㄩㄢˊ", "ㄊㄤˊ"][..], &["ㄊㄨˊ", "ㄒㄧㄤˋ", "ㄕㄥ", "ㄔㄥˊ"], &["ㄅㄧˋ", "ㄌㄧˇ", "ㄐㄧㄥ", "ㄏㄨㄚˊ"]] {
        assert_eq!(window_first(on, other), window_first(off, other), "the meme bit changed {other:?}");
    }
    assert_eq!(window_first(on, &["ㄉㄧㄥˋ", "ㄩㄢˊ", "ㄊㄤˊ"]), vec!["訂源堂"; 2]);
    assert_eq!(window_first(on, &["ㄊㄨˊ", "ㄒㄧㄤˋ", "ㄕㄥ", "ㄔㄥˊ"]), vec!["圖像生成"; 2]);
    for d in [both, none] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/lexicon-and-packs.md §9.4: the meme pack's whole words reach the passive prediction row. This test reads the real data files (`data/packs`
/// and `eval/dev/meme/words-all.txt`), not fixtures. The first 30 words of three or more syllables of `words-all.txt` are typed up to their last syllable
/// (chat profile, no left context, prediction on); a word counts when the passive row (`selected` is `None`, candidates not empty) contains the whole word.
/// With the pack on the count is strictly higher than with it off, and not zero. Both counts and the words missing with the pack on are printed (`--nocapture`).
#[test]
fn the_meme_pack_offers_whole_words_in_the_prediction_row() {
    let words: Vec<(String, Vec<String>)> = std::fs::read_to_string(root().join("eval/dev/meme/words-all.txt"))
        .unwrap()
        .lines()
        .filter_map(|l| {
            let mut f = l.split('|').skip(1);
            let (w, r) = (f.next()?, f.next()?);
            let syls: Vec<String> = r.split(' ').map(String::from).collect();
            (syls.len() >= 3).then(|| (w.to_string(), syls))
        })
        .take(30)
        .collect();
    assert!(!words.is_empty(), "no word of three or more syllables in words-all.txt");
    let dir = root().join("data/packs");
    let count = |mask: u32| -> (usize, Vec<String>) {
        let mut e = Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&dir, mask))).unwrap();
        e.load_lm(&lm_path()).unwrap();
        e.set_profile(Profile::Chat).unwrap();
        e.set_prediction(true).unwrap();
        e.set_left_context("");
        let (mut hit, mut missing) = (0, Vec::new());
        for (w, syls) in &words {
            e.reset(ResetMode::Discard);
            let mut last = None;
            for k in syls[..syls.len() - 1].iter().flat_map(|s| syl_keys(s)) {
                last = Some(e.key(k).unwrap());
            }
            let o = last.unwrap();
            if o.selected.is_none() && o.candidates.iter().any(|c| c == w) {
                hit += 1;
            } else {
                missing.push(w.clone());
            }
        }
        (hit, missing)
    };
    let (off, _) = count(PACK_ACG | PACK_IT | PACK_BEAUTY);
    let (on, missing) = count(PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY);
    println!("meme prediction row: {} words, pack off {off}, pack on {on}; missing with the pack on: {missing:?}", words.len());
    assert!(on > 0, "no pack word reaches the prediction row with the pack on");
    assert!(on > off, "the pack does not add words to the prediction row: on {on}, off {off}");
}

#[test]
fn an_unknown_pack_bit_is_refused() {
    let d = tempdir("bit", None);
    // Bits 5, 6, 7 and 8 are the medical, legal, astro and acgmeme packs; the first bit outside the known ones is 512.
    assert!(matches!(Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&d, 512))), Err(EngineError::LoadFailed)));
    assert!(matches!(Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&d, PACK_ALL | 512))), Err(EngineError::LoadFailed)));
    assert!(matches!(Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&d, PACK_ALL << 1))), Err(EngineError::LoadFailed)));
    assert_eq!(PACK_ALL, PACK_ACG | PACK_QUOTES | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME);
    let _ = std::fs::remove_dir_all(d);
}

/// docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2, §7.3: `PACK_QUOTES` is its own bit and file. One word per file (the same two fixture rows, split), so
/// each bit shows which file it read. Off is the engine without the pack, whatever the other files hold; each bit reads only its
/// own file; both bits together give both words. The quote rows go through the same loader as the ACG rows
/// (`read_packs_detailed`); the fixture files have no trailing newline, and the second file still joins the first.
#[test]
fn the_quote_bit_reads_quotes_add_tsv_only() {
    let (acg_row, quote_row) = (PACK.lines().next().unwrap(), PACK.lines().nth(1).unwrap()); // 訂源堂 acg, 螢火蟲之慕 as the quote
    let quote_row = quote_row.replace("\tacg", "\tquotes"); // no trailing newline
    let d = tempdir_files("quotes", &[("acg-add.tsv", acg_row), ("quotes-add.tsv", &quote_row)]);
    let only_acg = tempdir_files("only-acg", &[("acg-add.tsv", acg_row)]);
    let only_quotes = tempdir_files("only-quotes", &[("quotes-add.tsv", &quote_row)]);
    let plain = run(None);
    let firsts = |outs: &[Output], word: &str| outs.iter().filter(|o| o.selected == Some(0) && o.candidates.first().map(String::as_str) == Some(word)).count();
    assert!(run(Some((&d, 0))) == plain, "mask 0 with both files present differs from no pack");
    assert!(run(Some((&only_acg, PACK_QUOTES))) == plain, "the quote bit with no quotes file changes the engine");
    assert!(run(Some((&only_quotes, PACK_ACG))) == plain, "the ACG bit read quotes-add.tsv");
    let acg = run(Some((&d, PACK_ACG)));
    assert_eq!((firsts(&acg, "訂源堂"), firsts(&acg, "螢火蟲之慕")), (2, 0), "the ACG bit must give its word only");
    let quotes = run(Some((&d, PACK_QUOTES)));
    assert_eq!((firsts(&quotes, "訂源堂"), firsts(&quotes, "螢火蟲之慕")), (0, 2), "the quote bit must give its word only");
    let both = run(Some((&d, PACK_ALL)));
    assert_eq!((firsts(&both, "訂源堂"), firsts(&both, "螢火蟲之慕")), (2, 2), "both bits must give both words");
    assert!(run(Some((&only_acg, PACK_ALL))) == acg, "a missing quotes file next to the ACG bit changes the engine");
    for d in [d, only_acg, only_quotes] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// docs/spec/models.md §3.5, §8.1: the always-on names layer reaches the engine's capping text, not only the CLI's. Through the
/// shipping path (`Engine::new_with_packs`, then `load_lm`) with a data directory whose names-add.tsv holds one synthetic word
/// the corpus never saw: its lexicon score is the file score minus 1.0 (UNSEEN_OVERLAY_PENALTY), checked through
/// `total_score` against the model's own arithmetic. Without names-add.tsv the engine is not created.
#[test]
fn the_names_layer_is_capped_on_the_engine_path() {
    let d = tempdir("names", None);
    for f in ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "demote.tsv", "std-exempt.tsv", "variant-order.tsv", "rerank-protect.tsv"] {
        #[cfg(unix)]
        std::os::unix::fs::symlink(root().join("data/lexicon").join(f), d.join(f)).unwrap();
        #[cfg(windows)]
        std::fs::copy(root().join("data/lexicon").join(f), d.join(f)).unwrap();
    }
    assert!(matches!(Engine::new_with_packs(&d, L, None), Err(EngineError::LoadFailed)), "a missing names-add.tsv must fail");
    std::fs::write(d.join("names-add.tsv"), "ㄒㄧㄣ-ㄅㄣ\t鑫犇\t-0.5\tnames\n").unwrap();
    let mut e = Engine::new_with_packs(&d, L, None).unwrap();
    e.load_lm(&lm_path()).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    let mut out = None;
    for k in ["ㄒㄧㄣ", "ㄅㄣ"].iter().flat_map(|s| syl_keys(s)) {
        out = Some(e.key(k).unwrap());
    }
    assert_eq!(out.unwrap().preedit, "鑫犇", "the synthetic name must be the decode");
    let lm = core::lm::Lm::load(&lm_path()).unwrap();
    assert_eq!(lm.count("鑫犇"), 0, "the fixture word must be one the corpus never saw");
    // The chat profile scores with its own trigram table since 通語 SJ-LM-7-9.7M: the first word starts from (<s>, <s>) and the floor of a context the table stores applies.
    let cfg = lm.scoring(Profile::Chat);
    let total = |lp: f64| lm.word3(cfg, Some("<s>"), "<s>", "鑫犇", lp) + WORD_PEN + lm.eos3(cfg, Some("<s>"), "鑫犇") * EOS_SCALE;
    let got = e.total_score().unwrap();
    assert!((got - total(-1.5)).abs() < 1e-12, "names row not capped: {got} vs {} (uncapped {})", total(-1.5), total(-0.5));
    let _ = std::fs::remove_dir_all(d);
}

/// docs/spec/decoder.md §2.5: on the shipping path (`Engine::new_with_packs`, then `load_lm`) an anime-pack word keeps its pack
/// score: no unseen penalty, unlike the names row above. A word the corpus never saw, at -0.5 in a fixture pack: `total_score`
/// uses -0.5, not -1.5, which also checks the engine hands the pack rows to the layer as exempt (`Lexicon::with_layer_parts`, `ROW_EXEMPT`).
#[test]
fn an_anime_pack_word_keeps_its_score_on_the_engine_path() {
    let d = tempdir("oov", Some("ㄒㄧㄣ-ㄅㄣ\t鑫犇\t-0.5\tacg\n"));
    let mut e = Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&d, PACK_ACG))).unwrap();
    e.load_lm(&lm_path()).unwrap();
    e.set_profile(Profile::Chat).unwrap();
    let mut out = None;
    for k in ["ㄒㄧㄣ", "ㄅㄣ"].iter().flat_map(|s| syl_keys(s)) {
        out = Some(e.key(k).unwrap());
    }
    assert_eq!(out.unwrap().preedit, "鑫犇", "the pack word must be the decode");
    let lm = core::lm::Lm::load(&lm_path()).unwrap();
    assert_eq!(lm.count("鑫犇"), 0, "the fixture word must be one the corpus never saw");
    // The chat profile scores with its own trigram table since 通語 SJ-LM-7-9.7M: the first word starts from (<s>, <s>) and the floor of a context the table stores applies.
    let cfg = lm.scoring(Profile::Chat);
    let total = |lp: f64| lm.word3(cfg, Some("<s>"), "<s>", "鑫犇", lp) + WORD_PEN + lm.eos3(cfg, Some("<s>"), "鑫犇") * EOS_SCALE;
    let got = e.total_score().unwrap();
    assert!((got - total(-0.5)).abs() < 1e-12, "pack row capped: {got} vs {} (capped {})", total(-0.5), total(-1.5));
    let _ = std::fs::remove_dir_all(d);
}

/// docs/spec/lexicon-and-packs.md §2.10, §9.1: political attacks/slurs, hate/discriminatory slurs,
/// self-harm phrases, and extreme profanity removed in v1.3.2 must neither remain in the always-on
/// lexicon / default meme pack nor appear in passive prediction rows (for example typing `智障`
/// must not predict `智障青鳥`, and typing `低能` must not predict `低能卡`).
#[test]
fn offensive_and_political_slurs_are_absent_from_default_lexicon_and_predictions() {
    const REMOVED: &[&str] = &[
        "不然你要投國民黨嗎", "中共同路人", "中出", "中出羊子", "中分龜頭", "中狗", "乳包", "二屄",
        "二逼", "五毛黨", "人多必有白癡", "人妖", "低能兒", "低能卡", "你他媽", "你媽死了",
        "供三小", "假屌", "假韓粉", "做婊", "傻屄", "傻屌", "傻逼", "內射",
        "共匪", "共狗", "再啦幹", "冥進黨", "半殘廢", "印度仔", "去死", "去死一死",
        "口交惡徒", "口內射精", "口淫", "台女", "台巴子", "台毒", "台狗", "台蛙",
        "吃洋腸", "呆灣", "哇幹", "哇操", "嘴綠", "噁男", "垃圾不分藍綠", "基進側翼",
        "塔綠班", "塔綠班之歌", "大爆射", "大黑屌", "妓者", "妖豔賤貨", "姦夫", "姦夫淫婦",
        "姦婦", "姦屍", "姦恁娘", "娼婦", "婊子", "婊子立牌坊", "婊子養的", "婊砸",
        "媽的智障", "小婊砸", "小畜生", "小粉紅", "尻射", "尻尻", "尻槍", "尼哥",
        "屌你", "屌你老母", "屌毛", "屌環", "屍姦", "屎忽", "屎忽鬼", "屎洞",
        "屎眼", "屙屎", "幹你娘", "幹你媽", "幹你老師", "幹幹叫", "幹您娘", "弱智",
        "弱智兒", "弱智化", "強姦民意", "心機婊", "愛支病", "懶叫", "懶叫比雞腿", "懶覺比雞腿",
        "懶趴", "我肏", "扁維拉", "指姦", "挖操", "挖糙", "操你妹", "操你娘",
        "操你媽", "操我", "操死", "操逼", "支八板", "支八版", "支那", "支那人",
        "支那共產黨", "支那狗", "支那語", "支那豚", "支那豬", "支那賤畜", "支黑", "攻殺小",
        "放屎", "救救菜英文", "日你媽", "智障兒", "智障者", "智障青鳥", "有用的白痴", "柯糞",
        "柯黑", "死媽", "死爸", "死阿陸", "死雜種", "殘廢人", "殺小啦", "母豬教",
        "泰國人妖", "洋五毛", "洋腸", "淫娃", "淫婦", "淫棍", "淫水", "淫液",
        "淫獸", "淫穴", "淫紋", "淫蕩女", "淫虐", "淫賊", "淫賤", "滯台中國人",
        "滯台支那人", "燒炭黨", "狗娘養的", "狗幹", "狗雜碎", "狗雜種", "猛幹", "獨裁者去死",
        "獸姦", "王八千", "玻璃睪丸", "生中出", "生番", "甲甲", "甲賽", "番仔",
        "白賊義", "白鬼", "瞎雞巴", "瞎雞巴亂", "破鞋", "破麻", "粉蛆", "精障",
        "精障者", "糞蛆", "綠共", "綠友友", "綠媒", "綠毒", "綠營側翼", "綠畜",
        "綠能你不能", "綠茶婊", "綠蛆", "綠衛兵", "美國去死", "習皇", "習皇帝", "習維尼",
        "老母豬", "老畜生", "老破麻", "聖母婊", "肉便器", "肏你媽", "肏你媽屄", "肏屄",
        "肏逼", "脆上灣姐", "膣屄", "自盡吧", "舔共", "舔共仔", "花蓮王", "英粉",
        "草你媽", "菜英文沒在怕", "菸粉", "萊爾校長", "蔡陰魂", "蕩婦", "藍甲", "藍白紅",
        "藍白草", "蝦雞巴", "蝦雞巴亂", "覺青", "覽趴", "賣國奴", "賣國賊", "賤婢",
        "賤畜", "賤貨", "賴功德", "賴皇", "賴祥德", "賴粉", "近平坐下", "迷姦水",
        "阿陸仔", "陰道內射精", "雞巴", "雞巴毛", "青鳥出征", "韓狗", "韓黑", "顏射",
        "餵屎", "香港黑警", "馬囧", "馬皇降臨", "騷貨", "體內射精", "高級外省人", "鬼島",
        "黑警", "黑警死全家", "黑鬼",
    ];
    let banned: std::collections::HashSet<&str> = REMOVED.iter().copied().collect();
    assert_eq!(banned.len(), 251);

    // 1. None of the 80 removed entries may appear in shipped always-on lexicon or default meme pack files.
    for (rel, word_col, by_ws) in [
        ("data/lexicon/bopomola-data.txt", 1usize, true),
        ("data/lexicon/slang-add.tsv", 0usize, false),
        ("data/lexicon/overlay-add.tsv", 1usize, false),
        ("data/lexicon/names-add.tsv", 1usize, false),
        ("data/packs/meme-add.tsv", 1usize, false),
        ("data/packs/meme-sources.tsv", 0usize, false),
    ] {
        let text = std::fs::read_to_string(root().join(rel)).unwrap();
        for (idx, line) in text.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') || (by_ws && line.starts_with('_')) {
                continue;
            }
            let word = if by_ws { line.split_whitespace().nth(word_col) } else { line.split('\t').nth(word_col) };
            if let Some(word) = word {
                assert!(!banned.contains(word), "{rel}:{} still contains removed word `{word}`", idx + 1);
            }
        }
    }

    // 2. Real engine with default shipping packs + prediction on:
    //    (a) typing `智障` must produce a non-empty passive prediction row without `智障青鳥`,
    //        and typing `低能` must produce a non-empty passive prediction row without `低能卡`;
    //    (b) left-context + pending initial (`智障` + `ㄑ`) must produce a non-empty passive
    //        prediction row in bucket `ㄑ` without `青鳥`;
    //    (c) selecting `智障` / `低能` from the prediction row (`pred_chain` NextWord + Long extensions)
    //        must produce a non-empty passive chain row without `青鳥`/`智障青鳥` or `低能卡`.
    let pdir = root().join("data/packs");
    let mut e = Engine::new_with_packs(&root().join("data/lexicon"), L, Some((&pdir, PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY))).unwrap();
    e.load_lm(&lm_path()).unwrap();
    e.set_prediction(true).unwrap();
    for profile in [Profile::Chat, Profile::Formal] {
        e.set_profile(profile).unwrap();
        for (syls, expected_preedit, forbidden, ctx_probe, forbidden_chain, chain_first_syl, chain_pend) in [
            (vec!["ㄓˋ", "ㄓㄤˋ"], "智障", "智障青鳥", Some(('ㄑ', &["青鳥"][..])), &["青鳥", "智障青鳥"][..], "ㄓˋ", "ㄓ"),
            (vec!["ㄉㄧ", "ㄋㄥˊ"], "低能", "低能卡", None, &["低能卡"][..], "ㄉㄧ", "ㄋ"),
        ] {
            // (a) Full-syllable preedit passive prediction row
            e.reset(ResetMode::Discard);
            e.set_left_context("");
            let mut last = None;
            for k in syls.iter().flat_map(|s| syl_keys(s)) {
                last = Some(e.key(k).unwrap());
            }
            let out = last.unwrap();
            assert_eq!(out.preedit, expected_preedit, "unexpected preedit in {profile:?}");
            assert!(
                out.selected.is_none() && !out.candidates.is_empty(),
                "precondition failed: passive prediction row must be non-empty for `{expected_preedit}` in {profile:?}: selected={:?} candidates={:?}",
                out.selected, out.candidates
            );
            assert!(
                !out.candidates.iter().any(|c| c == forbidden),
                "prediction row in {profile:?} offered forbidden `{forbidden}`: {:?}",
                out.candidates
            );

            // (b) Left-context + pending initial passive prediction row (checks only reachable bucket entries)
            if let Some((pending_initial, forbidden_in_bucket)) = ctx_probe {
                e.reset(ResetMode::Discard);
                e.set_left_context(expected_preedit);
                let pending_key = Key::ch(L.key_of_symbol(pending_initial).expect("symbol has a key"), 0);
                let ctx_out = e.key(pending_key).unwrap();
                assert!(
                    ctx_out.selected.is_none() && !ctx_out.candidates.is_empty(),
                    "precondition failed: left-context prediction row must be non-empty for `{expected_preedit}` + `{pending_initial}` in {profile:?}: selected={:?} candidates={:?}",
                    ctx_out.selected, ctx_out.candidates
                );
                assert!(
                    !ctx_out.candidates.iter().any(|c| forbidden_in_bucket.contains(&c.as_str())),
                    "left-context prediction row in {profile:?} offered forbidden completion for `{expected_preedit}` + `{pending_initial}`: {:?}",
                    ctx_out.candidates
                );
            }

            // (c) pred_chain (NextWord + trailing Long) via picking `expected_preedit` from prediction row
            e.reset(ResetMode::Discard);
            e.set_left_context("");
            let mut step = None;
            for k in syl_keys(chain_first_syl) {
                step = Some(e.key(k).unwrap());
            }
            for ch in chain_pend.chars() {
                step = Some(e.key(Key::ch(L.key_of_symbol(ch).expect("symbol has a key"), 0)).unwrap());
            }
            let pre_chain = step.unwrap();
            assert!(
                pre_chain.selected.is_none() && !pre_chain.candidates.is_empty(),
                "precondition failed: pre-chain prediction row must be non-empty for `{expected_preedit}` in {profile:?}: selected={:?} candidates={:?}",
                pre_chain.selected, pre_chain.candidates
            );
            let pos = pre_chain
                .candidates
                .iter()
                .position(|c| c == expected_preedit)
                .unwrap_or_else(|| panic!("precondition failed: `{expected_preedit}` not found in pre-chain row in {profile:?}: {:?}", pre_chain.candidates));
            e.key(Key::new(KeyKind::Tab)).unwrap();
            let digit_ch = char::from_digit((pos + 1) as u32, 10).expect("1-based candidate index in 1..=9");
            let chain_out = e.key(Key::ch(digit_ch, 0)).unwrap();
            assert_eq!(chain_out.preedit, expected_preedit, "chain pick did not select `{expected_preedit}` in {profile:?}");
            assert!(
                chain_out.selected.is_none() && !chain_out.candidates.is_empty(),
                "precondition failed: pred_chain NextWord row must be non-empty for `{expected_preedit}` in {profile:?}: selected={:?} candidates={:?}",
                chain_out.selected, chain_out.candidates
            );
            assert!(
                !chain_out.candidates.iter().any(|c| forbidden_chain.contains(&c.as_str())),
                "pred_chain row in {profile:?} offered forbidden completion for `{expected_preedit}`: {:?}",
                chain_out.candidates
            );
        }
    }
}
