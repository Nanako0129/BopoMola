//! docs/spec/load-derived-binary.md §6 on the shipped data: an engine that reads `load-derived.sjld` against the one that works the same things out from the
//! text. Every folder here has the lexicon file and the index file, as the App's has. Release only: the debug job would need minutes for it.
#![cfg(not(debug_assertions))]

use core::engine::*;
use core::load_derived::LoadDerivedError;
use core::lm::Profile;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}
fn packs() -> PathBuf {
    root().join("data/packs")
}
fn lm() -> PathBuf {
    root().join("data/lm/bigram.sjlm")
}

/// A folder with a copy of every lexicon file (not a link: the tests change them) and the three files built from them.
struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl std::ops::Deref for Folder {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

fn empty(name: &str) -> Folder {
    let d = std::env::temp_dir().join(format!("shanjie-load-derived-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Folder(d)
}

fn copy_into(from: &Path, to: &Path) {
    for f in std::fs::read_dir(from).unwrap() {
        let f = f.unwrap();
        if f.path().is_file() {
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    }
}

/// The files of the App's folder but the layer of the default packs, made once.
fn made() -> &'static (Vec<u8>, Vec<u8>, Vec<u8>) {
    static MADE: OnceLock<(Vec<u8>, Vec<u8>, Vec<u8>)> = OnceLock::new();
    MADE.get_or_init(|| {
        let d = empty("made");
        copy_into(&root().join("data/lexicon"), &d);
        let lex = core::lexbin::build_image(&d).unwrap();
        std::fs::write(d.join(LEXICON_BIN_FILE), &lex).unwrap();
        let idx = core::predidx::build_image(&d, &lm()).unwrap();
        let der = core::load_derived::build_image(&d, &packs()).unwrap();
        (lex, idx, der)
    })
}

fn folder(name: &str) -> Folder {
    let d = empty(name);
    copy_into(&root().join("data/lexicon"), &d);
    let (lex, idx, der) = made();
    for (f, b) in [(LEXICON_BIN_FILE, lex), (PREDIDX_BIN_FILE, idx), (LOAD_DERIVED_BIN_FILE, der)] {
        std::fs::write(d.join(f), b).unwrap();
    }
    let _ = std::fs::remove_file(d.join(PACKIMG_BIN_FILE));
    d
}

fn without(d: &Path) {
    std::fs::remove_file(d.join(LOAD_DERIVED_BIN_FILE)).unwrap();
}

fn engine(d: &Path, packs: &Path, mask: u32) -> Engine {
    let mut e = Engine::new_with_packs(d, Layout::Standard, Some((packs, mask))).unwrap_or_else(|_| panic!("mask {mask}: no engine"));
    e.load_lm(&lm()).unwrap_or_else(|_| panic!("mask {mask}: load_lm failed: {:?} {:?}", e.load_derived_error(), e.predidx_error()));
    e
}

fn sources(e: &Engine) -> (&'static str, &'static str) {
    (e.reading_source(), e.word_boost_source())
}

/// The content hash of an image worked out again after a change.
fn rehash(b: &mut [u8]) {
    const HASH: std::ops::Range<usize> = 1528..1560;
    b[HASH].fill(0);
    let hash = core::eval::sha256(b);
    b[HASH].copy_from_slice(&hash);
}

/// The image `b` made to vouch for the boost table `new` in the place of `old`.
fn vouching(mut b: Vec<u8>, old: &str, new: &str) -> Vec<u8> {
    let was = core::eval::sha256(old.as_bytes());
    let at = b.windows(32).position(|w| w == was).expect("the file has the table's hash");
    b[at..at + 32].copy_from_slice(&core::eval::sha256(new.as_bytes()));
    rehash(&mut b);
    b
}

/// The keys of a few rows on a layout: what an engine answers to them, every key.
fn rows(layout: Layout) -> &'static [&'static str] {
    match layout {
        Layout::Pinyin => &["wo", "nihao", "jintiantianqi", "pinyin", "shasha"],
        Layout::Flypy => &["wo", "nihk", "jnjn", "uauau", "dadada"],
        _ => &["ji3g4", "su3cl3", "5j/ jp6", "rup wu0 fu06", "y94bj4", "g4x96n03"],
    }
}

fn typed(e: &mut Engine, profile: Profile) -> Vec<String> {
    typed_on(e, Layout::Standard, profile)
}

fn typed_on(e: &mut Engine, layout: Layout, profile: Profile) -> Vec<String> {
    e.set_profile(profile).unwrap();
    let mut out = Vec::new();
    for row in rows(layout) {
        for ch in row.chars() {
            let o = e.key(if ch == ' ' { Key::new(KeyKind::Space) } else { Key::ch(ch, 0) }).unwrap();
            out.push(format!("{}|{}|{:?}", o.commit, o.preedit, o.candidates));
        }
        e.reset(ResetMode::Discard);
    }
    out
}

const MASKS: [u32; 12] = [0, 1, 2, 4, 8, 16, 32, 64, 128, 256, PACK_DEFAULT, PACK_ALL];

#[test]
fn the_file_gives_the_table_of_the_text_for_every_pack_and_for_all() {
    let (with, bare) = (folder("table-file"), folder("table-text"));
    without(&bare);
    for mask in MASKS {
        let (a, b) = (engine(&with, &packs(), mask), engine(&bare, &packs(), mask));
        assert_eq!((sources(&a), sources(&b)), (("file", "file"), ("text", "text")), "mask {mask}");
        let (a, b) = (a.share().unwrap(), b.share().unwrap());
        assert!(a.reading_table().unwrap().same_bits(b.reading_table().unwrap()), "mask {mask}: another table");
    }
    core::load_derived::check_folder(&with, &packs(), &lm(), true).unwrap();
    assert!(core::load_derived::check_folder(&bare, &packs(), &lm(), false).unwrap_err().contains("source=text"), "the check sees an engine that has no file");
}

#[test]
fn every_key_is_the_same_with_and_without_the_file() {
    let (with, bare) = (folder("keys-file"), folder("keys-text"));
    without(&bare);
    for mask in [0, PACK_DEFAULT, PACK_ALL] {
        let (mut a, mut b) = (engine(&with, &packs(), mask), engine(&bare, &packs(), mask));
        for (name, layout) in [("standard", Layout::Standard), ("shuangpin", Layout::Flypy), ("pinyin", Layout::Pinyin)] {
            for e in [&mut a, &mut b] {
                e.set_layout(layout);
            }
            for profile in [Profile::Chat, Profile::Formal] {
                let (x, y) = (typed_on(&mut a, layout, profile), typed_on(&mut b, layout, profile));
                assert!(x.iter().any(|s| s.contains('我') || s.contains('你')), "premise: the rows give text on {name}: {x:?}");
                assert!(x == y, "mask {mask}, {name}: the answers differ");
            }
        }
    }
}

/// Chains of switches in both load modes: after each one the switched engine with the file, the one without it and the one built from the files have one
/// reading table and give the same answers. The own packs folder has a pack that changes the table (a character under a reading of two syllables).
#[test]
fn every_switch_in_both_load_modes_is_the_engine_without_the_file() {
    let (with, bare, own) = (folder("chain-file"), folder("chain-text"), empty("chain-packs"));
    without(&bare);
    copy_into(&packs(), &own);
    std::fs::write(own.join("acg-add.tsv"), "ㄏㄨㄞˋ-ㄏㄨㄞˋ\t坏\t0\tacg\n").unwrap();
    let built = |d: &Path, mask: u32, mode: AssetMode| {
        let mut e = Engine::new_with_mode(d, Layout::Standard, Some((&own, mask)), mode).unwrap_or_else(|_| panic!("mask {mask}: no engine"));
        e.load_lm(&lm()).unwrap_or_else(|_| panic!("mask {mask}: load_lm failed"));
        e
    };
    for mode in [AssetMode::MemoryFirst, AssetMode::SpeedFirst] {
        let (mut a, mut b) = (built(&with, 0, mode), built(&bare, 0, mode));
        assert_eq!((sources(&a), sources(&b)), (("file", "file"), ("text", "text")));
        for mask in [PACK_ACG, PACK_ACG, 0, PACK_MEDICAL, PACK_ACG | PACK_MEDICAL, PACK_DEFAULT & !PACK_ACG, PACK_ALL] {
            let to = |e: &Engine| Engine::new_shared(&e.share().unwrap(), Layout::Standard, Some((&own, mask))).unwrap_or_else(|_| panic!("switch to {mask}"));
            (a, b) = (to(&a), to(&b));
            let mut c = built(&bare, mask, mode);
            assert_eq!(sources(&a).0, if mask & PACK_ACG == 0 { "file" } else { "text" }, "{mask}");
            let of = |e: &Engine| e.share().unwrap();
            let (x, y, z) = (of(&a), of(&b), of(&c));
            let (x, y, z) = (x.reading_table().unwrap(), y.reading_table().unwrap(), z.reading_table().unwrap());
            assert!(x.same_bits(z) && y.same_bits(z), "{mask}: another reading table");
            let want = typed(&mut c, Profile::Chat);
            assert!(typed(&mut a, Profile::Chat) == want && typed(&mut b, Profile::Chat) == want, "{mask}: the answers differ");
        }
    }
}

/// The content of `bopomola-data.txt` is not used: with as many bytes that are not even UTF-8 every engine loads and answers as before. The control: without
/// the file the same folder does not load.
#[test]
fn the_base_text_is_not_read() {
    let d = folder("base");
    let want = typed(&mut engine(&d, &packs(), PACK_ALL), Profile::Chat);
    let base = d.join("bopomola-data.txt");
    let len = std::fs::metadata(&base).unwrap().len() as usize;
    std::fs::write(&base, vec![0xFF; len]).unwrap();
    let mut e = engine(&d, &packs(), PACK_ALL);
    assert_eq!(sources(&e), ("file", "file"));
    assert!(typed(&mut e, Profile::Chat) == want);
    let why = core::load_derived::check_folder(&d, &packs(), &lm(), false).unwrap_err();
    assert!(why.contains("bopomola-data.txt"), "the check does read it: {why}");
    without(&d);
    assert!(Engine::new_with_packs(&d, Layout::Standard, Some((&packs(), PACK_ALL))).is_err());
}

/// A pack that changes what the reading table reads: the table is worked out from the text and is the one an engine without the file has.
#[test]
fn a_pack_that_changes_the_table_is_worked_out_from_the_text() {
    let (with, bare, own) = (folder("changed-file"), folder("changed-text"), empty("changed-packs"));
    without(&bare);
    for row in ["ㄌㄧˇ\t妳\t-6.8\tacg\n", "ㄏㄨㄞˋ-ㄏㄨㄞˋ\t坏\t0\tacg\n"] {
        std::fs::write(own.join("acg-add.tsv"), row).unwrap();
        let (a, b) = (engine(&with, &own, PACK_ACG), engine(&bare, &own, PACK_ACG));
        assert_eq!(sources(&a), ("text", "file"), "{row}");
        let (a, b, core) = (a.share().unwrap(), b.share().unwrap(), engine(&with, &own, 0).share().unwrap());
        assert!(a.reading_table().unwrap().same_bits(b.reading_table().unwrap()), "{row}: another table");
        assert!(!a.reading_table().unwrap().same_bits(core.reading_table().unwrap()), "premise: {row} changes the table");
    }
}

/// The packaging's check works the table out again: a file that every load takes, but that says something else than the text, is refused.
#[test]
fn the_packaging_check_compares_what_the_file_says() {
    const NO_COUNT: usize = 88;
    const SEGS: usize = 1480;
    const FIRST: usize = 1560;
    let d = folder("check");
    let good = made().2.clone();
    let value = |b: &[u8], at: usize| f64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let len = |b: &[u8], i: usize| u64::from_le_bytes(b[SEGS + i * 16 + 8..SEGS + i * 16 + 16].try_into().unwrap()) as usize;
    let says = |change: &dyn Fn(&mut Vec<u8>), exact: bool| {
        let mut b = good.clone();
        change(&mut b);
        rehash(&mut b);
        std::fs::write(d.join(LOAD_DERIVED_BIN_FILE), &b).unwrap();
        engine(&d, &packs(), 0);
        core::load_derived::check_folder(&d, &packs(), &lm(), exact).err().unwrap_or_default()
    };
    assert_eq!((says(&|_| (), true), says(&|_| (), false)), (String::new(), String::new()));
    let pairs = len(&good, 0) / 16;
    let one_bit = |b: &mut Vec<u8>| {
        let at = (0..pairs).map(|k| FIRST + k * 16 + 8).find(|&at| value(b, at) < -0.1).unwrap();
        b[at] ^= 1;
    };
    assert!(says(&one_bit, true).contains("not the text's, bit for bit"), "one bit, on the machine that made the file");
    assert_eq!(says(&one_bit, false), "", "one bit, on another platform");
    let half = |b: &mut Vec<u8>| {
        for at in (0..pairs).map(|k| FIRST + k * 16 + 8) {
            let v = value(b, at) - 0.5;
            b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
    };
    assert!(says(&half, false).contains("terms differ"), "values of another table");
    let one_less = |b: &mut Vec<u8>| {
        let end = FIRST + len(b, 0);
        b.drain(end - 16..end);
        for (at, by) in [(SEGS + 8, 16), (SEGS + 16, 16), (SEGS + 32, 16)] {
            let v = u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) - by;
            b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
    };
    let no_count = |b: &mut Vec<u8>| {
        let v = value(b, NO_COUNT) - 0.5;
        b[NO_COUNT..NO_COUNT + 8].copy_from_slice(&v.to_le_bytes());
    };
    for (change, what) in [(&one_less as &dyn Fn(&mut Vec<u8>), "a pair less"), (&no_count, "another score for no count")] {
        assert!(says(change, false).contains("other keys than the text's"), "{what}");
    }
}

/// A file that fails a check: the engine is made, every `load_lm` of it fails with the same kind, and it still answers keys, as after any failed load.
#[test]
fn a_file_that_does_not_fit_fails_the_load() {
    let d = folder("refused");
    let path = d.join(LOAD_DERIVED_BIN_FILE);
    let good = made().2.clone();
    let refused = |want: LoadDerivedError, what: &str| {
        let mut e = Engine::new_with_packs(&d, Layout::Standard, Some((&packs(), PACK_ALL))).unwrap_or_else(|_| panic!("{what}: no engine"));
        assert_eq!(e.load_derived_error(), Some(want), "{what}");
        for _ in 0..2 {
            assert!(e.load_lm(&lm()).is_err(), "{what}: loaded");
            assert_eq!(e.load_derived_error(), Some(want), "{what}: the second time");
        }
        assert_eq!(sources(&e).0, "none");
        let o = e.key(Key::ch('a', 0)).unwrap();
        assert!(!o.preedit.is_empty(), "{what}: the engine without a model still answers");
    };
    let mut b = good.clone();
    *b.last_mut().unwrap() ^= 1;
    std::fs::write(&path, &b).unwrap();
    refused(LoadDerivedError::Hash, "a damaged file");
    std::fs::write(&path, &good[..good.len() - 1]).unwrap();
    refused(LoadDerivedError::Layout, "a file cut short");
    std::fs::write(&path, &good).unwrap();
    engine(&d, &packs(), PACK_ALL);
    // Another lexicon: one row less, its lexicon file built again.
    let overlay = d.join("overlay-add.tsv");
    let text = std::fs::read_to_string(&overlay).unwrap();
    std::fs::write(&overlay, text.trim_end().rsplit_once('\n').unwrap().0.to_string() + "\n").unwrap();
    let keep = std::fs::read(d.join(LEXICON_BIN_FILE)).unwrap();
    std::fs::remove_file(d.join(LEXICON_BIN_FILE)).unwrap();
    refused(LoadDerivedError::LexiconNotMapped, "a lexicon built from the text");
    std::fs::write(d.join(LEXICON_BIN_FILE), core::lexbin::build_image(&d).unwrap()).unwrap();
    refused(LoadDerivedError::LexHash, "the file of another lexicon");
    std::fs::write(d.join(LEXICON_BIN_FILE), keep).unwrap();
    std::fs::write(&overlay, text).unwrap();
    #[cfg(unix)]
    {
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(d.join("nowhere"), &path).unwrap();
        refused(LoadDerivedError::Io, "a dangling link");
    }
}

/// An exemption list that is not the one the file was made with is no broken file: the table is worked out from the text.
#[test]
fn an_exempt_list_that_changed_is_worked_out_from_the_text() {
    let (with, bare) = (folder("exempt-file"), folder("exempt-text"));
    without(&bare);
    for d in [&with, &bare] {
        std::fs::write(d.join(READING_EXEMPT_FILE), "ㄅㄛ\t波\n").unwrap();
    }
    let (a, b) = (engine(&with, &packs(), PACK_DEFAULT), engine(&bare, &packs(), PACK_DEFAULT));
    assert_eq!(sources(&a), ("text", "file"));
    assert!(a.share().unwrap().reading_table().unwrap().same_bits(b.share().unwrap().reading_table().unwrap()));
    std::fs::write(with.join(READING_EXEMPT_FILE), "no row\n").unwrap();
    assert!(Engine::new_with_packs(&with, Layout::Standard, None).unwrap().load_lm(&lm()).is_err(), "a list that is no list fails, as without the file");
}

/// So with the boost tables: one that changed is checked from the text, and a row that is in no lexicon file still fails.
#[test]
fn a_boost_table_that_changed_is_checked_from_the_text() {
    let (d, own) = (folder("boost"), empty("boost-packs"));
    copy_into(&packs(), &own);
    let build = |mask: u32| Engine::new_with_packs(&d, Layout::Standard, Some((&own, mask))).ok();
    let (word, medical) = (d.join(WORD_BOOST_FILE), own.join("medical-boost.tsv"));
    let texts = [&word, &medical].map(|p| std::fs::read_to_string(p).unwrap());
    std::fs::write(&medical, format!("{}# a note\n", texts[1])).unwrap();
    assert_eq!(build(PACK_MEDICAL).unwrap().word_boost_source(), "mixed");
    assert_eq!(build(PACK_DEFAULT).unwrap().word_boost_source(), "file", "the table of a pack that is off is not read");
    std::fs::write(&word, format!("{}# a note\n", texts[0])).unwrap();
    assert_eq!((build(PACK_MEDICAL).unwrap().word_boost_source(), build(0).unwrap().word_boost_source()), ("text", "text"));
    assert_eq!(engine(&d, &own, PACK_MEDICAL).reading_source(), "file", "the reading table is no matter of these files");
    for (p, text) in [(&word, &texts[0]), (&medical, &texts[1])] {
        std::fs::write(p, format!("{text}龘龘\tㄅㄚ ㄅㄚ\tbase\ta word of no file\n")).unwrap();
        assert!(build(PACK_MEDICAL).is_none(), "a row that is in no lexicon file");
        std::fs::write(p, text).unwrap();
    }
    assert_eq!(build(PACK_MEDICAL).unwrap().word_boost_source(), "file");
    // A source engine that checked another word-boost.tsv from the text: the engines made from it reuse that table and say so.
    std::fs::write(&word, format!("{}# a note\n", texts[0])).unwrap();
    let source = engine(&d, &own, 0).share().unwrap();
    let to = |mask: u32| Engine::new_shared(&source, Layout::Standard, Some((&own, mask))).unwrap_or_else(|_| panic!("mask {mask}")).word_boost_source();
    assert_eq!((to(0), to(PACK_MEDICAL)), ("text", "mixed"));
    std::fs::write(&word, &texts[0]).unwrap();
    // The file spares the look-up of the rows and no other rule of a pack's table.
    for (row, what) in [("醫大\tㄧ ㄉㄚˋ\tbase\tagain\n", "a row of word-boost.tsv"), ("龘龘\tㄅㄚ ㄅㄚ\tschool-list\tno\n", "a row of the names layer")] {
        let bad = format!("{}{row}", texts[1]);
        std::fs::write(&medical, &bad).unwrap();
        std::fs::write(d.join(LOAD_DERIVED_BIN_FILE), vouching(made().2.clone(), &texts[1], &bad)).unwrap();
        assert!(build(0).is_some_and(|e| e.load_derived_error().is_none()), "premise: the file is taken");
        assert!(build(PACK_MEDICAL).is_none(), "{what}");
    }
}

/// A file that vouches for a table with a row of no lexicon file (nobody's builder makes one): the engine takes the row and nothing panics. The row lifts
/// a word that does not exist, so every answer is the one without it.
#[test]
fn a_boost_row_that_does_not_exist_only_changes_the_order() {
    let d = folder("vouched");
    let want = typed(&mut engine(&d, &packs(), 0), Profile::Chat);
    let (word, path) = (d.join(WORD_BOOST_FILE), d.join(LOAD_DERIVED_BIN_FILE));
    let text = std::fs::read_to_string(&word).unwrap();
    let bad = format!("{text}龘龘\tㄅㄚ ㄅㄚ\tbase\ta word of no file\n");
    std::fs::write(&word, &bad).unwrap();
    assert!(Engine::new_with_packs(&d, Layout::Standard, None).is_err(), "premise: without the file's word for it the row is refused");
    std::fs::write(&path, vouching(std::fs::read(&path).unwrap(), &text, &bad)).unwrap();
    let mut e = engine(&d, &packs(), 0);
    assert_eq!(sources(&e), ("file", "file"));
    assert!(typed(&mut e, Profile::Chat) == want);
    let o = "18181818".chars().map(|c| e.key(Key::ch(c, 0)).unwrap().preedit).last().unwrap();
    assert!(!o.is_empty(), "the reading of the row itself is typed");
}

/// The packs are switched while the folder is being replaced (a package upgraded under a running engine): the new engine uses what its source checked.
#[test]
fn a_switch_after_the_folder_was_replaced_still_works() {
    let (d, own) = (folder("switch"), empty("switch-packs"));
    copy_into(&packs(), &own);
    std::fs::write(own.join("acg-add.tsv"), "ㄌㄧˇ\t妳\t-6.8\tacg\n").unwrap();
    let plain = engine(&d, &own, 0).share().unwrap();
    let changed = engine(&d, &own, PACK_ACG).share().unwrap();
    let to = |s: &Shared, mask: u32| Engine::new_shared(s, Layout::Standard, Some((&own, mask))).ok();
    std::fs::write(d.join(LOAD_DERIVED_BIN_FILE), "another version's").unwrap();
    let mut e = to(&plain, PACK_MEDICAL).unwrap();
    assert_eq!((sources(&e), e.load_derived_error()), (("file", "file"), None));
    assert!(e.load_lm(&lm()).is_ok() && sources(&e) == ("file", "file"), "a second load of the switched engine");
    std::fs::remove_file(d.join(LOAD_DERIVED_BIN_FILE)).unwrap();
    assert_eq!(sources(&to(&plain, PACK_ALL).unwrap()), ("text", "file"), "the pack with a one-syllable row");
    assert_eq!(sources(&to(&changed, PACK_MEDICAL).unwrap()), ("file", "file"), "back: the source's table is not the core's, the file's is");
    // The upgrade brought another exemption list and another boost table, both good: worked out and checked from the text.
    std::fs::write(d.join(READING_EXEMPT_FILE), "ㄅㄛ\t波\n").unwrap();
    let medical = own.join("medical-boost.tsv");
    let text = std::fs::read_to_string(&medical).unwrap();
    std::fs::write(&medical, format!("{text}# a note\n")).unwrap();
    assert_eq!(sources(&to(&changed, PACK_MEDICAL).unwrap()), ("text", "mixed"));
    assert_eq!(sources(&to(&plain, PACK_MEDICAL).unwrap()), ("file", "mixed"), "the source's table is kept, as before there was a file");
    std::fs::write(&medical, format!("{text}龘龘\tㄅㄚ ㄅㄚ\tbase\ta word of no file\n")).unwrap();
    assert!(to(&plain, PACK_MEDICAL).is_none(), "a row that is in no lexicon file");
}
