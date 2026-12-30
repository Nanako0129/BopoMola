//! docs/spec/prediction-index-binary.md §7: the round trip (the mapped tables and the mapped capped core against the built ones, field by field), one bad file per check
//! (the content hash recomputed, so each case reaches the check it is about, and the exact error kind asserted), the binding refusals, random
//! mutations with queries run on every accepted image under a time limit, the file cases (mapped, dangling link, a lexicon built from the text),
//! the pinned image of a fixed input, and the shipped data. The small cases use a model made here, so they do not move with the shipped one.

use super::*;
use crate::lm::{CappedLexicon, Profile};
use crate::predict::{compat_words, predict, units_of, Mode};
use std::fmt::Write;
use std::path::PathBuf;

/// The first syllable met gets the lowest id: `ㄇㄚ` is id 0 and `ㄅㄚ` id 1, the reverse of their names' order (the lexicon file sorts readings
/// by id, the index numbers them by name). `ㄅㄚ 八` is listed twice (a base may repeat a row under one reading); `打` has two readings; `ˇ` is a
/// syllable without a zhuyin character, alone and inside a reading.
pub(crate) const BASE: &str = "ㄇㄚ 媽 -3\nㄇㄚ 馬 -3.2\nㄅㄚ 八 -3\nㄅㄚ 巴 -3.5\nㄅㄚ 八 -3.4\nㄅㄚ-ㄇㄚ 巴媽 -5\nㄉㄚ 大 -2.9\nㄉㄚ 打 -3.1\nㄉㄚˇ 打 -3.0\nˇ 嗯 -4\nㄅㄚ-ˇ 八嗯 -6\nㄇㄚ˙ 嗎 -3\n";
/// Capped words: `的` the model saw, `䶵` and `叭` it did not.
pub(super) const OVERLAY: &str = "ㄅㄚ\t叭\t-4.5\tmanual\nㄇㄚ\t的\t-2\twikt\nㄇㄚ\t䶵\t-4\twikt\n";
const VARIANTS: &str = "ㄉㄚ\t打\t大\tx\n";
const TOOL_FIXED: &str = "shanjie predidx test";

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("shanjie-predidx-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A model of six of the lexicon's words (ids in byte order after the two markers), without the side files.
fn toy_model(count_of_ba: u64) -> Vec<u8> {
    let mut words = vec!["八", "媽", "馬", "大", "打", "的"];
    words.sort_unstable();
    let all: Vec<&str> = ["<s>", "</s>"].into_iter().chain(words.iter().copied()).collect();
    let id = |w: &str| all.iter().position(|x| *x == w).unwrap() as u32;
    let uni: Vec<u64> = all.iter().map(|w| if *w == "八" { count_of_ba } else if w.starts_with('<') { 0 } else { 2 }).collect();
    let mut succ = vec![(id("八"), 2u32), (id("媽"), 1)];
    succ.sort_unstable();
    crate::lm::tests::lm_bytes(&all, &uni, &[(0, 3, &succ)])
}

pub(crate) fn toy_lm_plain() -> Lm {
    Lm::parse(&toy_model(2)).unwrap()
}

/// The same model with both side files: two classes in use, a word without one, and a different `N` for every word.
pub(crate) fn toy_lm_with(count_of_ba: u64) -> Lm {
    toy_lm_sides(count_of_ba, 0.65, 0.1)
}

/// `beta` of `kn.sjkn`, `pc` one of the class table's numbers.
fn toy_lm_sides(count_of_ba: u64, beta: f64, pc: f64) -> Lm {
    let model = toy_model(count_of_ba);
    let cls = [0xFFFF, 0xFFFF, 1, 2, 0xFFFF, 1, 2, 1];
    let emit: Vec<f64> = cls.iter().enumerate().map(|(i, &c)| if c == 0xFFFF { 0.0 } else { 0.07 + i as f64 / 50.0 }).collect();
    let mut table = vec![0.2; 25];
    (table[2 * 5 + 1], table[5 + 2]) = (0.45, pc);
    let mut lm = Lm::parse_with_classes(&model, &crate::lm::test_classes(&model, 2, 0.3, &cls, &emit, &table)).unwrap();
    lm.add_kn(&crate::lm::test_kn(&model, beta, &[0, 0, 4, 1, 9, 0, 2, 7])).unwrap();
    lm
}

/// A data folder of the small lexicon with its `lexicon-core.sjlx`, the lexicon mapped from it, and the engine's capped core and built index.
pub(crate) struct Toy {
    pub(crate) dir: PathBuf,
    pub(crate) base: Arc<Lexicon>,
    pub(crate) lm: Lm,
    pub(super) capped: CappedCore,
    pub(super) built: IndexCore,
    pub(crate) image: Vec<u8>,
}

impl Drop for Toy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write_dir(name: &str, base: &str) -> PathBuf {
    write_dir_of(name, base, OVERLAY, VARIANTS)
}

/// A data folder of these texts with its `lexicon-core.sjlx`.
pub(crate) fn write_dir_of(name: &str, base: &str, overlay: &str, variants: &str) -> PathBuf {
    let d = scratch(name);
    for (f, t) in [("bopomola-data.txt", base), ("overlay-add.tsv", overlay), ("sandhi-add.tsv", ""), ("names-add.tsv", "ㄉㄚ\t達\t-6\t0\n"), ("variant-order.tsv", variants), ("rerank-protect.tsv", ""), ("demote.tsv", "")] {
        std::fs::write(d.join(f), t).unwrap();
    }
    // `lexbin::build_image` with a fixed tool string: the lexicon file's hash, which the index binds to, then does not move with the crate's
    // version (and neither does the pinned image below).
    let lex = crate::engine::load_lexicon_core_text(&d, true).unwrap();
    let mut meta = crate::lexbin::Meta { tool: "shanjie lexbin test".into(), neutral_delta_bits: crate::tone3::neutral_delta().to_bits(), ..Default::default() };
    // The five sources the lexicon needs; no `digits.tsv` here, so the optional source stays marked absent.
    for (i, file) in crate::lexbin::SOURCES.iter().enumerate().take(crate::lexbin::REQUIRED_SOURCES) {
        let text = std::fs::read(d.join(file)).unwrap();
        meta.sources[i] = (text.len() as u64, crate::eval::sha256(&text));
    }
    crate::lexbin::write_atomic(&d.join(crate::engine::LEXICON_BIN_FILE), &crate::lexbin::encode(lex.core.to_parts(), &meta)).unwrap();
    d
}

pub(crate) fn mapped_base(dir: &Path) -> Arc<Lexicon> {
    let core = crate::lexbin::open(&dir.join(crate::engine::LEXICON_BIN_FILE), dir, true, crate::tone3::neutral_delta(), true, crate::engine::AssetMode::MemoryFirst).unwrap();
    Arc::new(Lexicon::over(Arc::new(core)))
}

fn no_demote() -> crate::lm::Demote {
    crate::lm::Demote::parse("").unwrap()
}

fn capped_of(base: &Lexicon, dir: &Path, lm: &Lm) -> CappedCore {
    crate::engine::capped_core_streamed(base, dir, lm, Some(&no_demote())).unwrap()
}

pub(super) fn toy(name: &str) -> Toy {
    toy_of(name, BASE, toy_lm_with(2))
}

pub(crate) fn toy_of(name: &str, text: &str, lm: Lm) -> Toy {
    let dir = write_dir(name, text);
    let base = mapped_base(&dir);
    assert_eq!(base.core_source(), "mmap");
    let capped = capped_of(&base, &dir, &lm);
    let built = capped.index_core(base.clone(), &lm);
    let image = encode(&capped, &built, &Bind::of(&base, &lm), TOOL_FIXED);
    Toy { dir, base, lm, capped, built, image }
}

impl Toy {
    /// The capped core of its index file over its lexicon with the layer `pack` (rows; empty: none).
    pub(crate) fn loaded(&self, pack: &str) -> CappedLexicon {
        let lex = if pack.is_empty() { self.base.clone() } else { Arc::new(self.base.with_layer(pack).unwrap()) };
        CappedLexicon::layered(lex, Arc::new(self.load(self.image.clone()).unwrap()), &self.lm, None).unwrap()
    }
    pub(crate) fn load(&self, image: Vec<u8>) -> R<CappedCore> {
        load(Arc::new(Image::Owned(image)), self.base.clone(), &self.lm, Some(&no_demote()))
    }
    /// The image changed by `f` at the byte level, its hash recomputed: the error loading it gives.
    pub(super) fn raw(&self, f: impl FnOnce(&mut Vec<u8>)) -> Option<PredidxError> {
        let mut b = self.image.clone();
        f(&mut b);
        rehash(&mut b);
        self.load(b).err()
    }
    /// The tables changed by `f`, written again with the same binding: the error loading them gives.
    fn case(&self, f: impl FnOnce(&mut Parts)) -> Option<PredidxError> {
        let mut p = Parts::of(&self.built, &self.capped);
        f(&mut p);
        self.load(p.image(&Bind::of(&self.base, &self.lm))).err()
    }
}

pub(super) fn rehash(b: &mut [u8]) {
    if b.len() >= HEADER_LEN {
        let h = content_hash(b);
        b[HASH_AT..HASH_AT + 32].copy_from_slice(&h);
    }
}

pub(super) fn seg(b: &[u8], i: usize) -> (usize, usize) {
    (le64(b, SEGS_AT + i * 16) as usize, le64(b, SEGS_AT + i * 16 + 8) as usize)
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// The tables on the heap; `capped` and `bits` are the capped core's entries and overlay bits.
pub(super) struct Parts {
    ents: Vec<Ent>,
    rd: Vec<u32>,
    capped: Vec<crate::Ent>,
    bits: Vec<u64>,
    pub(super) order: order::Sections,
}

impl Parts {
    pub(super) fn of(idx: &IndexCore, capped: &CappedCore) -> Parts {
        let (ents, rd) = idx.tables();
        let (capped, bits) = capped.tables();
        Parts { ents: ents.iter().collect(), rd: rd.all().iter().collect(), capped: capped.to_vec(0..capped.len()), bits: bits.to_vec(), order: idx.order().sections() }
    }
    pub(super) fn image(&self, bind: &Bind) -> Vec<u8> {
        encode_tables(&Ents::Built(self.ents.clone()), &U32s::Built(self.rd.clone()), &CappedEnts::Built(self.capped.clone()), &self.bits, &self.order, bind, TOOL_FIXED)
    }
}

/// What the engine reads of a loaded file (`capped`: the capped core with its index): the capped entries of several readings, every
/// reading's list as main caps it, the legal tails, decoding; both prediction modes and the compatible words for several typed prefixes, the
/// shared word lookup; without and with a pack layer over the core (the layer's tables are built from the core's).
fn queries(t: &Toy, capped: CappedCore) {
    let capped = Arc::new(capped);
    for layer in [None, Some("ㄅㄚ-ㄇㄚ\t八馬\t-2\tacg\nㄆㄧㄚ\t啪\t-5\tacg\nㄇㄚ\t碼\t-3\tacg\n")] {
        let lex = match layer {
            None => t.base.clone(),
            Some(text) => Arc::new(t.base.with_layer(text).unwrap()),
        };
        let cl = CappedLexicon::layered(lex, capped.clone(), &t.lm, None).unwrap();
        for syls in [vec!["ㄇㄚ"], vec!["ㄅㄚ"], vec!["ㄅㄚ", "ㄇㄚ"], vec!["ㄉㄚ", "ㄇㄚ", "ㄅㄚ"], vec!["ㄉㄚˇ"], vec!["ˇ"], vec!["ㄓ"]] {
            let syls: Vec<String> = syls.into_iter().map(String::from).collect();
            let _ = (cl.entries(&syls), cl.best_lp_with(&syls, "八", true), cl.best_lp_delta(&syls, "媽"));
            let _ = crate::lm::decode(&cl, &syls, &t.lm, crate::lm::Profile::Chat, 4);
        }
        let _ = (cl.readings(&t.lm).count(), cl.legal());
        let idx = cl.predict_index(&t.lm);
        for keys in ["ㄅ", "ㄅㄚ", "ㄇ", "ㄇㄚ", "ㄉㄚˇ", "ㄅㄚ ㄇ", "ㄉ", "ㄓ", "ㄆㄧ"] {
            let units = units_of(keys);
            for mode in [Mode::P, Mode::PA] {
                let _ = predict(idx, &t.lm, 0.5, "<s>", &units, mode, 10);
            }
            let _ = compat_words(idx, &units);
        }
        let _ = idx.digit_words_shared(&["八", "媽", "打", "啪"].into_iter().collect());
    }
}

#[test]
fn the_small_index_round_trips_and_a_mapped_file_reads_like_the_built_one() {
    let t = toy("roundtrip");
    let p = Parts::of(&t.built, &t.capped);
    // The premises the fixed input is there for.
    let names = |r: u32| t.base.reading_syllables(r as usize).join("-");
    let (ma, ba) = (t.base.find(&t.base.ids(&["ㄇㄚ".into()])).unwrap(), t.base.find(&t.base.ids(&["ㄅㄚ".into()])).unwrap());
    assert!(ma < ba, "premise: the lexicon orders readings by syllable id, ㄇㄚ (met first) before ㄅㄚ");
    let rd_of = |r: usize| p.rd.iter().position(|&x| x as usize == r).unwrap();
    assert!(rd_of(ba) < rd_of(ma), "premise: the index numbers them by name, ㄅㄚ first");
    assert_eq!(t.base.range(ba).filter(|&q| t.base.entry(q).0 == "八").count(), 2, "premise: 八 is listed twice under ㄅㄚ");
    assert_eq!(p.ents.iter().filter(|e| e.rd as usize == rd_of(ba) && t.base.word_by_wix(e.wix) == "八").count(), 2, "and has two entries");
    assert!(p.rd.iter().all(|&r| !names(r).contains('ˇ') || names(r) == "ㄉㄚˇ"), "the two readings with the bare tone are left out");
    assert_eq!(p.rd.len() + 2, t.base.reading_count());
    assert!(p.ents.iter().any(|e| e.wid == u32::MAX) && p.ents.iter().any(|e| e.wid != u32::MAX), "words the model has and words it lacks");
    let prefixes = &t.built.order().res.prefixes;
    assert!(prefixes.iter().any(|k| k.len() == 2) && prefixes.len() >= 5);

    // In memory: the image loads, reads like the built index and the capped core it was built from, and writes back the same bytes.
    let loaded = t.load(t.image.clone()).unwrap();
    assert_eq!((loaded.source(), loaded.index_source()), ("mmap", "mmap"));
    t.built.same_as(loaded.index().unwrap()).unwrap();
    t.capped.same_as(&loaded).unwrap();
    assert_eq!(encode(&loaded, loaded.index().unwrap(), &Bind::of(&t.base, &t.lm), TOOL_FIXED), t.image, "serialize(load(f)) == f");
    assert_eq!(p.image(&Bind::of(&t.base, &t.lm)), t.image, "the tables written from the heap are the same bytes");
    queries(&t, loaded);

    // From a file, through the engine's own entry: mapped, a view as long as the section.
    let path = t.dir.join(FILE);
    crate::lexbin::write_atomic(&path, &t.image).unwrap();
    let mapped = open(&path, t.base.clone(), &t.lm, None).unwrap();
    let Ents::Mapped { n, .. } = mapped.index().unwrap().tables().0 else { panic!("a mapped index reads its entries from the image") };
    assert_eq!(*n, seg(&t.image, SEG_ENTS).1 / ENT_BYTES);
    let CappedEnts::Mapped { n, .. } = mapped.tables().0 else { panic!("a mapped capped core reads its entries from the image") };
    assert_eq!((*n, *n), (seg(&t.image, SEG_CAPPED_ENTS).1 / CAPPED_ENT_BYTES, t.base.core_ents()));
    t.built.same_as(mapped.index().unwrap()).unwrap();
    crate::engine::capped_core_streamed(&t.base, &t.dir, &t.lm, None).unwrap().same_as(&mapped).unwrap();
    // The engine's own entry: with the file there the capped core is the file's.
    let load = |base: &Lexicon| crate::engine::load_capped_core(base, &t.dir, &t.lm, Some(&no_demote()));
    let capped = load(&t.base).unwrap();
    assert_eq!((capped.source(), capped.index_source()), ("mmap", "mmap"));
    t.capped.same_as(&capped).unwrap();

    // A lexicon built from the text with the file there: refused, not skipped.
    let text = Arc::new(crate::engine::load_lexicon_core_text(&t.dir, true).unwrap());
    assert_eq!(load(&text).err(), Some(Some(PredidxError::LexiconNotMapped)));

    // No file: capped from the two overlay files, the index built on first use; without one of them that is a failure of its own (no kind).
    // A dangling link of the file's name is a file that cannot be opened.
    drop((mapped, capped));
    std::fs::remove_file(&path).unwrap();
    let capped = load(&t.base).unwrap();
    assert!(capped.source() == "text" && capped.index().is_none());
    t.capped.same_as(&capped).unwrap();
    std::fs::rename(t.dir.join("names-add.tsv"), t.dir.join("names-add.bak")).unwrap();
    assert_eq!(load(&t.base).err(), Some(None), "no names-add.tsv to cap from");
    std::fs::rename(t.dir.join("names-add.bak"), t.dir.join("names-add.tsv")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(t.dir.join("no-such.sjpi"), &path).unwrap();
        assert_eq!(load(&t.base).err(), Some(Some(PredidxError::Io)), "a dangling link");
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::write(&path, b"").unwrap();
    assert_eq!(load(&t.base).err(), Some(Some(PredidxError::Size)), "an empty file");
}

#[test]
fn container_hash_and_binding_cases() {
    use PredidxError as E;
    let t = toy("container");
    assert_eq!(t.raw(|b| b.truncate(HEADER_LEN - 1)), Some(E::Size));
    assert_eq!(t.raw(|b| b[0] = b'X'), Some(E::Magic));
    assert_eq!(t.raw(|b| put32(b, 8, VERSION + 1)), Some(E::Version));
    // Files of the versions before are refused for their version whatever their length: the headers of 1 and 2 (296 and 328 bytes) are shorter than
    // this version's, those of 3 and 4 (680 and 632) are longer.
    assert_eq!(t.raw(|b| put32(b, 8, 4)), Some(E::Version), "version 4");
    assert_eq!(t.raw(|b| { put32(b, 8, 4); b.truncate(632) }), Some(E::Version), "version 4, as short as its header");
    assert_eq!(t.raw(|b| put32(b, 8, 3)), Some(E::Version), "version 3");
    assert_eq!(t.raw(|b| { put32(b, 8, 3); b.resize(680, 0) }), Some(E::Version), "version 3, as short as its header");
    assert_eq!(t.raw(|b| { put32(b, 8, 2); b.truncate(328) }), Some(E::Version), "version 2, as short as its header");
    assert_eq!(t.raw(|b| put32(b, 8, 1)), Some(E::Version), "version 1");
    assert_eq!(t.raw(|b| { put32(b, 8, 1); b.truncate(296) }), Some(E::Version), "version 1, as short as its header");
    assert_eq!(t.raw(|b| b.truncate(11)), Some(E::Size), "too short to say its version");
    assert_eq!(t.raw(|b| b[TOOL_AT] = 1), Some(E::Header), "a control character in the tool string");
    assert_eq!(t.raw(|b| b[TOOL_AT + TOOL_MAX - 1] = b'x'), Some(E::Header), "a byte after the tool string");
    assert_eq!(t.raw(|b| put32(b, 12, TOOL_MAX as u32 + 1)), Some(E::Header), "a tool string longer than its field");
    assert_eq!(t.raw(|b| put32(b, CEIL_AT, 2)), Some(E::Header), "an unseen-ceiling field that is neither 0 nor 1");
    // The layout: each section where the one before ends (rounded up to 8), zero padding, the last one ending the file.
    assert_eq!(t.raw(|b| { let v = seg(b, 1).0 as u64 + 8; put64(b, SEGS_AT + 16, v) }), Some(E::Layout), "a section not where the last one ends");
    assert_eq!(t.raw(|b| { let v = seg(b, 0).1 as u64 + 4; put64(b, SEGS_AT + 8, v) }), Some(E::Layout), "a length that is no whole number of entries");
    assert_eq!(t.raw(|b| put64(b, SEGS_AT + 4 * 16 + 8, u64::MAX - 3)), Some(E::Layout), "a length that overflows");
    let odd = (0..NSEG - 1).find(|&i| seg(&t.image, i).1 % 8 != 0).expect("premise: a section followed by padding");
    assert_eq!(t.raw(|b| { let at = seg(b, odd).0 + seg(b, odd).1; b[at] = 1 }), Some(E::Layout), "a nonzero padding byte");
    assert_eq!(t.raw(|b| b.extend([0; 8])), Some(E::Layout), "bytes after the last section");
    assert_eq!(t.raw(|b| b.truncate(b.len() - 4)), Some(E::Layout), "the last section cut short");
    // The hash guards the whole file, the header too.
    for at in [HEADER_LEN + 3, LM_HASH_AT, CAP_HASH_AT, seg(&t.image, SEG_CAPPED_ENTS).0 + 9, t.image.len() - 1] {
        let mut b = t.image.clone();
        b[at] ^= 0x10;
        assert_eq!(t.load(b).err(), Some(E::Hash), "byte {at} changed, the hash not recomputed");
    }
    // The binding, one kind per field (the hash recomputed).
    assert_eq!(t.raw(|b| put32(b, DERIVE_AT, DERIVE_VERSION + 1)), Some(E::DeriveVersion));
    assert_eq!(t.raw(|b| put32(b, CEIL_AT, 1)), Some(E::UnseenCeil), "built with an unseen ceiling");
    assert_eq!(t.raw(|b| b[LEX_HASH_AT..LEX_HASH_AT + 32].fill(0)), Some(E::ZeroLexHash));
    assert_eq!(t.raw(|b| b[LEX_HASH_AT] ^= 1), Some(E::LexHash));
    assert_eq!(t.raw(|b| b[LM_HASH_AT + 31] ^= 1), Some(E::LmHash));
    assert_eq!(t.raw(|b| b[KN_HASH_AT] ^= 1), Some(E::KnHash));
    assert_eq!(t.raw(|b| b[CLASS_HASH_AT + 31] ^= 1), Some(E::ClassHash));
    (0..4).for_each(|i| assert_eq!(t.raw(|b| b[PARAMS_AT + 8 * i] ^= 1), Some(E::Params), "number {i}"));
    for (i, bad) in [(0, f64::NAN), (1, 0.0), (1, -1.0), (2, f64::INFINITY), (3, f64::NAN)] {
        assert_eq!(t.raw(|b| put64(b, SCALE_AT + 8 * i, bad.to_bits())), Some(E::BoundScale), "{bad} at {i}");
    }
    // The header's hash of the capping bits is what the builder's capped core says, and nothing is held against it any more (version 1
    // compared it with the capped core the caller had built from this run's overlay files; now the capped core is the file's own, its bits
    // a section under the content hash): a file with another value there loads, to the same capped core.
    assert_eq!(t.image[CAP_HASH_AT..CAP_HASH_AT + 32], t.capped.cap_bits_sha256());
    let mut b = t.image.clone();
    b[CAP_HASH_AT + 7] ^= 1;
    rehash(&mut b);
    t.capped.same_as(&t.load(b).unwrap()).unwrap();
    // The same fields against what another run loaded.
    let image = || Arc::new(Image::Owned(t.image.clone()));
    let text = Arc::new(crate::engine::load_lexicon_core_text(&t.dir, true).unwrap());
    assert_eq!(load(image(), text.clone(), &t.lm, None).err(), Some(E::LexiconNotMapped), "a lexicon built from the text");
    let other_dir = write_dir("container-other", &format!("{BASE}ㄆㄚ 怕 -3\n"));
    let other = mapped_base(&other_dir);
    assert_eq!(load(image(), other.clone(), &t.lm, None).err(), Some(E::LexHash), "another lexicon file");
    // Release `BlockFile` handle (`FILE_SHARE_READ`) before removing the temp dir on Windows.
    drop(other);
    std::fs::remove_dir_all(&other_dir).unwrap();
    let lm2 = toy_lm_with(3);
    assert_eq!(load(image(), t.base.clone(), &lm2, None).err(), Some(E::LmHash), "another model");
    // The side files: another one, or none on either side.
    assert_eq!(load(image(), t.base.clone(), &toy_lm_sides(2, 0.65, 0.1), None).err(), None, "the same files");
    assert_eq!(load(image(), t.base.clone(), &toy_lm_sides(2, 0.66, 0.1), None).err(), Some(E::KnHash), "another kn.sjkn");
    assert_eq!(load(image(), t.base.clone(), &toy_lm_sides(2, 0.65, 0.11), None).err(), Some(E::ClassHash), "another classes.sjc");
    assert_eq!(load(image(), t.base.clone(), &toy_lm_plain(), None).err(), Some(E::KnHash), "a run without the side files");
    let plain = toy_of("container-plain", BASE, toy_lm_plain());
    assert_eq!(plain.load(plain.image.clone()).err(), None, "built and loaded without the side files");
    assert_eq!(plain.image[KN_HASH_AT..PARAMS_AT], [0; 64]);
    assert_eq!(load(Arc::new(Image::Owned(plain.image.clone())), plain.base.clone(), &t.lm, None).err(), Some(E::KnHash), "a file without them in a run that has them");
    // The capped core a file gives is the one the engine's streamed cap and the cap built from the files' text give, field by field; with
    // one more overlay word (what the evaluation CLI's --extra-overlay adds) or an unseen ceiling it is another, which no file is built from
    // (`CappedCore::tables`) and no loader can be handed.
    let demote = no_demote();
    let overlay = crate::engine::capping_overlay(&t.dir, "").unwrap();
    let loaded = t.load(t.image.clone()).unwrap();
    CappedCore::build(&t.base, &overlay, "", &t.lm, Some(&demote), None).same_as(&loaded).unwrap();
    let extra = CappedCore::build(&t.base, &format!("{overlay}ㄅㄚ\t巴\t-3\tx\n"), "", &t.lm, Some(&demote), None);
    assert!(extra.same_as(&loaded).is_err(), "an extra overlay word");
    let ceil = CappedCore::build(&t.base, &overlay, "", &t.lm, Some(&demote), Some(0.5));
    assert!(ceil.same_as(&loaded).is_err(), "an unseen ceiling");
    // The demote table is this run's, resolved on the mapped entries: a row that names an entry, and one that names none.
    let with_demote = crate::lm::Demote::parse("ㄇㄚ\t馬\t0.5\tx\ty\n*\t不在\t0.5\tx\ty\n").unwrap();
    let loaded = load(image(), t.base.clone(), &t.lm, Some(&with_demote)).unwrap();
    crate::engine::capped_core_streamed(&t.base, &t.dir, &t.lm, Some(&with_demote)).unwrap().same_as(&loaded).unwrap();
    assert!(loaded.same_as(&t.capped).is_err(), "premise: the table changes the capped core's demotions");
}

/// The serialization the capping bits are hashed in is fixed: tag, length, words, for the three vectors in order.
#[test]
fn the_capping_bits_hash_of_fixed_vectors() {
    let bytes = crate::lm::cap_bits_bytes(&[1, 0x8000_0000_0000_0000], &[], &[5]);
    let mut want = vec![1u8, 2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80];
    want.extend([2u8, 0, 0, 0, 0, 0, 0, 0, 0]);
    want.extend([3u8, 1, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(bytes, want);
    assert_eq!(crate::eval::sha256_hex(&bytes), "4f1ce07dcaa226e4ba86d977e1cefe33f7600c5d5f6c90563f986f5c98396460");
}

#[test]
fn rd_to_lex_cases() {
    use PredidxError as E;
    let t = toy("rd");
    let n = t.base.reading_count() as u32;
    let bare = (0..n).find(|&r| t.base.reading_syllables(r as usize) == ["ˇ"]).unwrap();
    assert_eq!(t.case(|p| p.rd[0] = n), Some(E::RdRange));
    assert_eq!(t.case(|p| p.rd[0] = bare), Some(E::RdSyllable), "a reading that is a bare tone");
    assert_eq!(t.case(|p| p.rd.swap(0, 1)), Some(E::RdOrder));
    assert_eq!(t.case(|p| p.rd[1] = p.rd[0]), Some(E::RdOrder), "a reading twice");
    assert_eq!(t.case(|p| { p.rd.pop(); }), Some(E::RdCount), "one reading short");
}

#[test]
fn entry_cases() {
    use PredidxError as E;
    let t = toy("ents");
    let p = Parts::of(&t.built, &t.capped);
    let (n_rd, n_words, last) = (p.rd.len() as u32, t.base.core_word_count() as u32, p.ents.len() - 1);
    assert_eq!(t.case(|p| p.ents[last].rd = n_rd), Some(E::EntReading));
    assert_eq!(t.case(|p| p.ents[last].wix = n_words), Some(E::EntWord));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(t.case(|p| p.ents[0].lp = bad), Some(E::EntScore));
    }
    assert_eq!(t.case(|p| p.ents[0].wlen = 0), Some(E::EntWordLen));
    assert_eq!(t.case(|p| p.ents[0].wlen += 1), Some(E::EntWordLen), "not the reading's syllable count");
    assert!(p.ents[0].lp > p.ents[last].lp, "premise: the first and the last entry differ in score");
    assert_eq!(t.case(|p| p.ents.swap(0, last)), Some(E::EntOrder));
    // A model id that is another word's, and one for a word the model lacks.
    let seen = p.ents.iter().position(|e| e.wid != u32::MAX).unwrap();
    let unseen = p.ents.iter().position(|e| e.wid == u32::MAX).unwrap();
    let other = p.ents.iter().map(|e| e.wid).find(|&w| w != u32::MAX && w != p.ents[seen].wid).unwrap();
    assert_eq!(t.case(|p| p.ents[seen].wid = other), Some(E::EntModelId), "another legal model id");
    assert_eq!(t.case(|p| p.ents[seen].wid = u32::MAX), Some(E::EntModelId));
    assert_eq!(t.case(|p| p.ents[unseen].wid = other), Some(E::EntModelId));
    // Another word under the reading (its model id given too, the order kept): not the words the lexicon lists there.
    let lone = (1..last).find(|&i| p.ents[i - 1].lp > p.ents[i].lp && p.ents[i].lp > p.ents[i + 1].lp).expect("premise: an entry that ties with neither neighbour");
    let word = (p.ents[lone].wix + 1) % n_words;
    let wid = t.lm.word_id(&t.base.word_by_wix(word)).unwrap_or(u32::MAX);
    assert_eq!(t.case(|p| (p.ents[lone].wix, p.ents[lone].wid) = (word, wid)), Some(E::EntWords));
    // The same in a reading with several entries (as many words as the lexicon lists, one of them another word).
    let multi = (1..last)
        .find(|&i| p.ents[i - 1].lp > p.ents[i].lp && p.ents[i].lp > p.ents[i + 1].lp && p.ents.iter().filter(|e| e.rd == p.ents[i].rd).count() > 1)
        .expect("premise: such an entry in a reading with several");
    let word = (0..n_words).find(|&w| p.ents.iter().all(|e| e.rd != p.ents[multi].rd || e.wix != w)).expect("premise: a word the reading lacks");
    let wid = t.lm.word_id(&t.base.word_by_wix(word)).unwrap_or(u32::MAX);
    assert_eq!(t.case(|p| (p.ents[multi].wix, p.ents[multi].wid) = (word, wid)), Some(E::EntWords));
    // Every entry the same word, everything else by the rules: refused by the same check (and at once: see the shipped data's test).
    let w0 = p.ents[0].wix;
    let wid0 = p.ents[0].wid;
    assert_eq!(t.case(|p| p.ents.iter_mut().for_each(|e| (e.wix, e.wid) = (w0, wid0))), Some(E::EntWords));
    // An entry of a repeated row dropped: the reading no longer lists the word twice.
    assert_eq!(t.case(|p| { p.ents.pop(); }), Some(E::EntWords), "an entry short");
}

/// The two sections of the capped core (docs/spec/prediction-index-binary.md §4): one bad file per check, the hash recomputed.
#[test]
fn capped_section_cases() {
    use PredidxError as E;
    let t = toy("capped");
    let p = Parts::of(&t.built, &t.capped);
    let n = t.base.core_ents();
    assert!(p.capped.len() == n && n % 64 != 0 && p.bits.len() == 1, "premise: {n} entry positions, one word of bits with spare ones");
    let range_of = |syl: &str| t.base.range(t.base.find(&t.base.ids(&[syl.into()])).unwrap());
    let (ma, ba) = (range_of("ㄇㄚ"), range_of("ㄅㄚ"));
    let word = |e: &crate::Ent| t.base.str_at(e.off, e.len).to_string();
    assert!(ma.len() >= 2 && ba.len() >= 2 && p.capped[ma.start].score > p.capped[ma.end - 1].score, "premise: two readings with several entries, ㄇㄚ's scores not all one");
    assert!(ba.clone().all(|q| word(&p.capped[q]) != word(&p.capped[ma.start])), "premise: ㄇㄚ's best word is no word of ㄅㄚ");
    // The sections' lengths.
    assert_eq!(t.case(|p| { p.capped.pop(); }), Some(E::CappedLen), "one entry (16 bytes) short");
    assert_eq!(t.case(|p| p.capped.push(p.capped[0])), Some(E::CappedLen), "one entry more");
    assert_eq!(t.case(|p| p.capped.clear()), Some(E::CappedLen));
    assert_eq!(t.case(|p| p.bits.push(0)), Some(E::CapBitsLen), "one word more");
    assert_eq!(t.case(|p| p.bits.clear()), Some(E::CapBitsLen));
    assert_eq!(t.case(|p| p.bits[0] |= 1 << 63), Some(E::CapBitsSpare), "a bit past the last entry position");
    assert_eq!(t.case(|p| p.bits[0] |= 1 << n), Some(E::CapBitsSpare), "the first spare bit");
    assert_eq!(t.case(|p| p.bits[0] ^= 1 << (n - 1)), None, "the last entry's own bit is any bit");
    // The scores.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(t.case(|p| p.capped[ma.start + 1].score = bad), Some(E::CappedScore), "{bad}");
    }
    assert_eq!(t.case(|p| p.capped.swap(ma.start, ma.end - 1)), Some(E::CappedOrder), "a reading whose scores ascend");
    assert_eq!(t.case(|p| p.capped[ma.end - 1].score = p.capped[ma.start].score + 1.0), Some(E::CappedOrder));
    assert_eq!(t.case(|p| p.capped[ma.start + 1].score = p.capped[ma.start].score), None, "equal scores are in order");
    // The strings: another reading's word, a length one more (the string then ends inside the next character or past the pool), two
    // readings that trade an entry, one word twice.
    let other = (p.capped[ba.start].off, p.capped[ba.start].len);
    assert_eq!(t.case(|p| (p.capped[ma.start].off, p.capped[ma.start].len) = other), Some(E::CappedEntry), "a word of another reading");
    assert_eq!(t.case(|p| p.capped[ma.start].len += 1), Some(E::CappedEntry), "a length one more");
    assert_eq!(t.case(|p| p.capped[n - 1].len += 1), Some(E::CappedEntry), "the last entry, a length one more");
    assert_eq!(t.case(|p| p.capped[0].off = u32::MAX), Some(E::CappedEntry), "an offset past the pool");
    let trade = |p: &mut Parts| {
        let (a, b) = ((p.capped[ma.start].off, p.capped[ma.start].len), (p.capped[ba.start].off, p.capped[ba.start].len));
        ((p.capped[ma.start].off, p.capped[ma.start].len), (p.capped[ba.start].off, p.capped[ba.start].len)) = (b, a);
    };
    assert_eq!(t.case(trade), Some(E::CappedEntry), "two readings trade an entry (the scores stay)");
    let twice = (p.capped[ma.start].off, p.capped[ma.start].len);
    assert_eq!(t.case(|p| (p.capped[ma.start + 1].off, p.capped[ma.start + 1].len) = twice), Some(E::CappedEntry), "one word twice, another missing");
    // A reading's entries in another order with their scores still descending is the cap's own freedom.
    let tie = |p: &mut Parts| {
        let s = p.capped[ma.start].score;
        p.capped[ma.clone()].iter_mut().for_each(|e| e.score = s);
        p.capped[ma.clone()].reverse();
    };
    assert_eq!(t.case(tie), None, "re-ordered within a reading");
    assert_eq!(t.case(|_| ()), None, "the unchanged tables load");
}

/// A lexicon core of exactly 64 entry positions: the last word of the overlay bits has no spare bit, and its top bit is an entry's.
#[test]
fn a_core_of_64_entries_has_no_spare_overlay_bit() {
    let more: String = (0..48u32).map(|i| format!("ㄆㄚ {} -{}\n", char::from_u32(0x4E00 + i).unwrap(), 5.0 + i as f64 / 100.0)).collect();
    let dir = write_dir("sixty-four", &format!("{BASE}{more}"));
    {
        let (base, lm) = (mapped_base(&dir), toy_lm_with(2));
        assert_eq!(base.core_ents(), 64, "premise");
        let capped = capped_of(&base, &dir, &lm);
        let built = capped.index_core(base.clone(), &lm);
        let load_parts = |p: &Parts| load(Arc::new(Image::Owned(p.image(&Bind::of(&base, &lm)))), base.clone(), &lm, None).err();
        let mut p = Parts::of(&built, &capped);
        assert_eq!((p.bits.len(), load_parts(&p)), (1, None));
        p.bits[0] ^= 1 << 63;
        assert_eq!(load_parts(&p), None, "bit 63 is the last entry's");
        p.bits.push(0);
        assert_eq!(load_parts(&p), Some(PredidxError::CapBitsLen));
        assert_eq!(build_image_with(&dir, &lm, TOOL_FIXED).unwrap(), encode(&capped, &built, &Bind::of(&base, &lm), TOOL_FIXED));
    }
    // `base`/`capped`/`built` dropped above so Windows `FILE_SHARE_READ` handle is closed before cleanup.
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `Lm::word_ids` is `Lm::word_id` word by word, whatever the order of the words: ascending (the lexicon's words by number, one walk),
/// descending, repeated, the markers, words the model lacks.
#[test]
fn word_ids_are_word_id_of_each_word() {
    let t = toy("wids");
    let by_wix: Vec<crate::WordBuf<'_>> = (0..t.base.core_word_count() as u32).map(|w| t.base.word_by_wix(w)).collect();
    assert!(by_wix.windows(2).all(|p| p[0].as_bytes() < p[1].as_bytes()), "premise: the lexicon's words ascend with their numbers");
    let by_wix_ref: Vec<&str> = by_wix.iter().map(|w| w.as_str()).collect();
    let mut rev = by_wix_ref.clone();
    rev.reverse();
    let mixed = ["馬", "", "<s>", "八", "八", "</s>", "的", "不在", "\u{10ffff}", "大", "<", "馬"];
    for words in [&by_wix_ref[..], &rev[..], &mixed[..], &[][..]] {
        let want: Vec<u32> = words.iter().map(|w| t.lm.word_id(w).unwrap_or(u32::MAX)).collect();
        assert_eq!(t.lm.word_ids(words.iter().copied()), want, "{words:?}");
        assert_eq!(t.lm.word_ids_iter(words.iter().copied()).collect::<Vec<_>>(), want, "iter {words:?}");
    }
    // Distinct `'s` vs `'a` lifetimes: `&'static str` and locally-owned `String` iterators both work.
    assert_eq!(t.lm.word_ids_iter(["<s>", "馬", "不在"].into_iter()).collect::<Vec<_>>(), t.lm.word_ids(["<s>", "馬", "不在"].into_iter()));
    let owned: Vec<String> = mixed.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(t.lm.word_ids_iter(owned.iter().map(String::as_str)).collect::<Vec<_>>(), t.lm.word_ids(owned.iter().map(String::as_str)));
    assert!(t.lm.word_ids(by_wix_ref.iter().copied()).iter().any(|&i| i != u32::MAX), "premise: the model has some of the words");
}

/// The values of a mapped table compare as numbers. 1 and 256 are `01 00 00 00` and `00 01 00 00` in the file: as bytes the second sorts
/// first. A reading key (`KeyIds`) orders them 1 before 256.
#[test]
fn little_endian_views_compare_by_number() {
    let bytes: Vec<u8> = [1u32, 256].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert!(bytes[..4] > bytes[4..], "premise: as bytes, 1 sorts after 256");
    let (one, big) = (crate::KeyIds::of(&bytes[..4]), crate::KeyIds::of(&bytes[4..]));
    assert!(one < big && one.cmp_ids(&[256]).is_lt() && big.cmp_ids(&[1]).is_gt() && one.cmp_ids(&[1]).is_eq());
    assert_eq!(crate::KeyIds::of(&bytes).iter().collect::<Vec<_>>(), [1, 256]);
}

/// xorshift64*: a fixed seed, the same mutations every run.
pub(crate) struct Rng(pub(crate) u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// 2,000 images with one to three random bits changed (the hash recomputed): each is refused, or loads into an index that answers the
/// queries. Every image (load, the tables built at load time, the queries) is handled on another thread and this one waits at most 5 s for it:
/// a loop that does not end, or a panic, fails the test.
#[test]
fn random_mutations_are_refused_or_safe_within_the_time_limit() {
    let (tx, rx) = std::sync::mpsc::channel::<(bool, bool)>();
    let worker = std::thread::spawn(move || {
        let t = toy("random");
        let mut rng = Rng(0x5eed_5a91_0001);
        for _ in 0..2000 {
            let mut b = t.image.clone();
            for _ in 0..1 + rng.below(3) {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            rehash(&mut b);
            let changed = b != t.image;
            let accepted = match t.load(b) {
                Ok(core) => {
                    queries(&t, core);
                    true
                }
                Err(_) => false,
            };
            if tx.send((accepted, changed)).is_err() {
                return;
            }
        }
    });
    // The first answer also covers building the small folder.
    let (mut accepted, mut changed) = (0, 0);
    for i in 0..2000 {
        let (a, c) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|e| panic!("mutation {i}: no answer within 5 s ({e:?}: a loop that does not end, or a panic)"));
        accepted += a as usize;
        changed += (a && c) as usize;
    }
    worker.join().unwrap();
    println!("predidx random mutations: 2000 tried, {accepted} accepted, {changed} of them changed");
    assert!(accepted < 2000, "most mutations are refused");
}

/// The derivation is pinned: the image of the fixed input (the small lexicon, the model made here, a fixed tool string) is these bytes. A
/// change to how the tables are derived or laid out moves this hash; then `DERIVE_VERSION` goes up by one with it (and files of the old
/// version are refused). Built twice, the same bytes. (Version 2 of the format, with the capped entries and the overlay bits in the file,
/// made the derivation version 2 and moved the hash from c296b646…. Version 2 of the lexicon file's format moved it again, from e457c744…,
/// with no change to the derivation: the image holds the hash of the lexicon file it is bound to, and that file's header changed. Version 3 of
/// the format, with the tables in reading order, made the derivation version 4; since then the model has both side files, and a second image
/// neither. Version 4 of the format, without the prefixes' buckets, made it 5, version 5, with the scores in the records, 6.)
const PINNED: [&str; 2] = ["664e221f652edc3a6b5e4bf203ebc4e84e4054877509f817106576111ee470c2", "e04f771bbd8849e6bc863168d516d6ffb4a780494b1ff8f02a4864ca2450e3eb"];

#[test]
fn the_fixed_input_builds_the_pinned_image() {
    // The model with both side files, and without either: only the first has classes and `N'` in its sums and bounds.
    let images = [("pinned", toy_lm_with(2)), ("pinned-plain", toy_lm_plain())].map(|(name, lm)| {
        let t = toy_of(name, BASE, lm);
        let image = build_image_with(&t.dir, &t.lm, TOOL_FIXED).unwrap();
        assert_eq!(image, build_image_with(&t.dir, &t.lm, TOOL_FIXED).unwrap(), "two builds, the same bytes");
        assert_eq!(image, t.image);
        crate::eval::sha256_hex(&image)
    });
    // The scores are log10 of counts: pinned where the other float goldens are made (macOS); elsewhere the last bit is the platform's.
    if cfg!(target_os = "macos") {
        assert_eq!((DERIVE_VERSION, images.each_ref().map(String::as_str)), (7, PINNED), "the derivation changed: add one to DERIVE_VERSION and pin the new hashes");
    }
    let t = toy("pinned-errors");
    // Without the lexicon file there is nothing to bind to: use a fresh dir with no open
    // `BlockFile` handle (`t.base` holds `FILE_SHARE_READ` on `t.dir/lexicon-core.sjlx` on Windows).
    let dir_nolx = write_dir("pinned-nolx", BASE);
    std::fs::remove_file(dir_nolx.join(crate::engine::LEXICON_BIN_FILE)).unwrap();
    assert!(build_image_with(&dir_nolx, &t.lm, TOOL_FIXED).unwrap_err().starts_with("no lexicon-core.sjlx in "));
    std::fs::remove_dir_all(&dir_nolx).unwrap();
}

// ---- the shipped data ----

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// A data folder of links to data/lexicon's files plus its `lexicon-core.sjlx` (the image never goes into data/lexicon itself).
#[cfg(unix)]
fn shipped_dir(name: &str) -> PathBuf {
    let (dir, d) = (root().join("data/lexicon"), scratch(name));
    for e in std::fs::read_dir(&dir).unwrap() {
        let e = e.unwrap();
        std::os::unix::fs::symlink(e.path(), d.join(e.file_name())).unwrap();
    }
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(d.join(FILE));
    crate::lexbin::write_atomic(&bin, &crate::lexbin::build_image(&dir).unwrap()).unwrap();
    d
}

/// docs/spec/prediction-index-binary.md §7: the shipped index built and mapped from its image are the same, field by field; the image is built
/// the same twice; the mapped entries are a view as long as the section; every entry given one word is refused within 5 s.
#[cfg(unix)]
#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped lexicon and index: the release core job and make test-rust run it")]
fn the_shipped_index_mapped_equals_the_index_built() {
    let d = shipped_dir("shipped");
    let lm_path = root().join("data/lm/bigram.sjlm");
    let lm = Lm::load(&lm_path).expect("data/lm/bigram.sjlm and classes.sjc are required");
    let base = mapped_base(&d);
    let demote = crate::lm::Demote::parse(&std::fs::read_to_string(d.join("demote.tsv")).unwrap()).unwrap();
    let capped = crate::engine::capped_core_streamed(&base, &d, &lm, Some(&demote)).unwrap();
    let built = capped.index_core(base.clone(), &lm);
    let by_wix = || (0..base.core_word_count() as u32).map(|w| base.word_by_wix(w));
    assert_eq!(lm.word_ids(by_wix()), by_wix().map(|w| lm.word_id(&w).unwrap_or(u32::MAX)).collect::<Vec<u32>>(), "the one walk gives every word its model id");
    let image = build_image(&d, &lm_path).unwrap();
    assert_eq!(image, encode(&capped, &built, &Bind::of(&base, &lm), TOOL), "two builds, the same bytes");
    println!("predidx: the shipped image is {} bytes", image.len());
    let names = ["ents", "rd_to_lex", "capped_ents", "cap_bits", "rec", "multi_off", "multi", "word_at", "rx", "ub", "s2", "sum_head", "sum_off", "sum_cls", "fc_off", "fc_list", "char_start"];
    assert_eq!(names.len(), NSEG);
    for (name, (off, len)) in names.iter().zip(container(&image).unwrap()) {
        println!("predidx: section {name} at {off}, {len} bytes");
    }
    assert!((image.len() as u64) * 2 <= MAX_FILE, "the cap stays at least twice the shipped file");
    let path = d.join(FILE);
    crate::lexbin::write_atomic(&path, &image).unwrap();
    let start = std::time::Instant::now();
    let mapped = open(&path, base.clone(), &lm, Some(&demote)).unwrap();
    println!("predidx: the shipped file opened and checked in {:?}", start.elapsed());
    let Ents::Mapped { n, .. } = mapped.index().unwrap().tables().0 else { panic!("a mapped index reads its entries from the image") };
    assert_eq!(*n, seg(&image, SEG_ENTS).1 / ENT_BYTES);
    let CappedEnts::Mapped { n, .. } = mapped.tables().0 else { panic!("a mapped capped core reads its entries from the image") };
    assert_eq!((*n, *n), (seg(&image, SEG_CAPPED_ENTS).1 / CAPPED_ENT_BYTES, base.core_ents()));
    assert_eq!((mapped.source(), mapped.index_source()), ("mmap", "mmap"));
    built.same_as(mapped.index().unwrap()).unwrap();
    // The capped core read from the file against the one capped here from the two overlay files: every entry (offset, length, the score's
    // bits), the overlay bits and their hash, the demotions resolved from the shipped table, and the fields the engine's cap leaves empty.
    capped.same_as(&mapped).unwrap();
    drop(mapped);
    order::tests::against_the_old_tables(&built, &lm);
    // Every entry one word (its model id with it; score, length, reading and so the order untouched), the hash recomputed: on another
    // thread, refused within 5 s.
    let mut p = Parts::of(&built, &capped);
    let (w0, wid0) = (p.ents[0].wix, p.ents[0].wid);
    p.ents.iter_mut().for_each(|e| (e.wix, e.wid) = (w0, wid0));
    let bad = p.image(&Bind::of(&base, &lm));
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = tx.send(load(Arc::new(Image::Owned(bad)), base, &lm, None).err());
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).expect("an answer within 5 s"), Some(PredidxError::EntWords));
    worker.join().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// On the shipped data, the index read from the file through the shared cache, and from the mapping of the whole file (speed first), predicts and lists
/// compatible words exactly as the same index held in memory, without and with a pack layer, in every mode, for single symbols, syllables, several
/// syllables and tones, with a lambda of its own and with the shipped profiles.
#[cfg(unix)]
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and index: the release core job and make test-rust run it")]
fn the_shipped_index_reads_the_same_from_every_backing() {
    use crate::predict::Unit;
    let d = shipped_dir("perkey");
    let lm_path = root().join("data/lm/bigram.sjlm");
    let lm = Lm::load(&lm_path).expect("data/lm/bigram.sjlm and classes.sjc are required");
    let base = mapped_base(&d);
    let demote = crate::lm::Demote::parse(&std::fs::read_to_string(d.join("demote.tsv")).unwrap()).unwrap();
    let image = build_image(&d, &lm_path).unwrap();
    let path = d.join(FILE);
    crate::lexbin::write_atomic(&path, &image).unwrap();
    let cached = Arc::new(open(&path, base.clone(), &lm, Some(&demote)).unwrap());
    let whole = Arc::new(open_mode(&path, base.clone(), &lm, Some(&demote), crate::engine::AssetMode::SpeedFirst).unwrap());
    let owned = Arc::new(load(Arc::new(Image::Owned(image)), base.clone(), &lm, Some(&demote)).unwrap());
    let keys = ["ㄅ", "ㄕ", "ㄓ", "ㄧ", "ㄕㄜ", "ㄉㄚ", "ㄉㄚˇ", "ㄕ ㄐ", "ㄓㄨㄥ ㄨㄣˊ", "ㄉㄚˋ ㄐㄧㄚ ㄏ", "ㄋㄧˇ ㄏㄠˇ", "ㄕˋ ㄑ", "ㄐ ㄊ", "ㄒㄧㄝˋ ㄒ", "ㄗ"];
    for layer in [None, Some("ㄅㄚ-ㄇㄚ\t八馬\t-2\tacg\nㄆㄧㄚ\t龥\t-5\tacg\nㄇㄚ\t碼\t-3\tacg\nㄕˋ-ㄐㄧㄝˋ\t試界\t-6\tacg\n")] {
        let lex = match layer {
            None => base.clone(),
            Some(text) => Arc::new(base.with_layer(text).unwrap()),
        };
        let layered = |core: &Arc<CappedCore>| CappedLexicon::layered(lex.clone(), core.clone(), &lm, None).unwrap();
        let (cl_c, cl_w, cl_o) = (layered(&cached), layered(&whole), layered(&owned));
        let (ic, iw, io) = (cl_c.predict_index(&lm), cl_w.predict_index(&lm), cl_o.predict_index(&lm));
        assert!(ic.test_core_cached() && !io.test_core_cached(), "premise: one index reads through the cache, another from memory");
        for (name, i) in [("cached", ic), ("mapped", iw)] {
            for k in keys {
                let units: Vec<Unit> = units_of(k);
                for cfg in [0.5.into(), lm.scoring(Profile::Chat), lm.scoring(Profile::Formal)] {
                    for (mode, v) in [(Mode::P, "<s>"), (Mode::P, "我們"), (Mode::PA, "的"), (Mode::PT, "的")] {
                        let (a, b) = (predict(i, &lm, cfg, v, &units, mode, 40), predict(io, &lm, cfg, v, &units, mode, 40));
                        assert_eq!(format!("{a:?}"), format!("{b:?}"), "{name}: predict {k} after {v} mode {} layer {}", mode as u8, layer.is_some());
                    }
                }
                let (a, b) = (compat_words(i, &units), compat_words(io, &units));
                assert_eq!(a.len(), b.len(), "{name}: compat_words {k}");
                for (x, y) in a.iter().zip(&b) {
                    assert_eq!((x.0.to_string(), x.1.to_bits(), x.2), (y.0.to_string(), y.1.to_bits(), y.2), "{name}: compat_words {k}");
                }
            }
        }
    }
    drop((cached, whole, owned, base));
    std::fs::remove_dir_all(&d).unwrap();
}

/// A lexicon may have a score of its own for every word: 70,000 of them, more than 16 bits number (format 4 had such a number, and no index could be made
/// of such a lexicon, with a file or without). The index made without a file, the one read from its file and the one that maps it are the same and give the
/// same rows, and the rows hold the words' own scores.
#[cfg(unix)]
#[test]
fn as_many_scores_as_words() {
    const N: u32 = 70_000;
    let tones = ["", "ˊ", "ˇ", "ˋ"];
    let score = |i: u32| -3.0 - f64::from(i * 7919 % N) / 16_384.0;
    let word = |i: u32| -> String { [0x4E00 + i / 300, 0x5E00 + i % 300].into_iter().filter_map(char::from_u32).collect() };
    let mut text = String::from(BASE);
    for i in 0..N {
        let (a, b) = (tones[i as usize % 4], tones[i as usize / 4 % 4]);
        writeln!(text, "ㄆㄚ{a}-ㄇㄚ{b} {} {}", word(i), score(i)).unwrap();
        // Some words have a second reading, with another score.
        if i % 50 == 0 {
            writeln!(text, "ㄈㄚ{a}-ㄇㄚ{b} {} {}", word(i), score(i) - 9.0).unwrap();
        }
    }
    let t = toy_of("many-scores", &text, toy_lm_with(2));
    let distinct: std::collections::HashSet<u64> = t.built.tables().0.iter().map(|e| e.lp.to_bits()).collect();
    assert!(distinct.len() > N as usize, "premise: {} different scores", distinct.len());
    t.built.check_derived(&t.lm).unwrap();
    let path = t.dir.join(FILE);
    crate::lexbin::write_atomic(&path, &t.image).unwrap();
    let open = |mode| Arc::new(open_mode(&path, t.base.clone(), &t.lm, Some(&no_demote()), mode).unwrap());
    let cores = [Arc::new(capped_of(&t.base, &t.dir, &t.lm)), open(crate::engine::AssetMode::MemoryFirst), open(crate::engine::AssetMode::SpeedFirst)];
    let mut rows = Vec::new();
    for (core, name) in cores.iter().zip(["no file", "read", "mapped"]) {
        let capped = CappedLexicon::layered(t.base.clone(), core.clone(), &t.lm, None).unwrap();
        let idx = capped.predict_index(&t.lm);
        t.built.same_as(core.index().unwrap()).unwrap();
        let row = ["ㄆㄚ", "ㄆ", "ㄈㄚˊ", "ㄆㄚˋ ㄇ", "ㄆㄚˇ ㄇㄚˊ", "ㄇ"].map(|k| {
            [Profile::Chat, Profile::Formal].map(|p| ["<s>", "媽"].map(|v| predict(idx, &t.lm, t.lm.scoring(p), v, &units_of(k), Mode::P, 40).into_iter().map(|x| (x.0, x.1.to_bits(), x.2, x.3)).collect::<Vec<_>>()))
        });
        assert!(row[0][0][0].len() == 40, "premise: {name}: a full row");
        rows.push(row);
    }
    assert!(rows[0] == rows[1] && rows[0] == rows[2], "the same rows with a file and without");
    // The words are not in the model: their order is that of their scores.
    let best = (0..N).max_by(|&a, &b| score(a).total_cmp(&score(b))).unwrap();
    assert_eq!(rows[0][1][0][0][0].0, word(best), "the word with the best score is first");
}

/// A read that fails in the middle of a query (the file cut short where each section starts, in turn) ends the query with the fixed message or does not touch
/// it; and the next queries with the same buffers, the file whole again, give the rows they gave before: nothing half read stays in the buffers.
#[cfg(unix)]
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and index: the release core job and make test-rust run it")]
fn a_read_that_fails_in_a_query_leaves_nothing_behind() {
    use crate::predict::{predict_capped_with_scratch, ScanScratch};
    use std::os::unix::fs::FileExt;
    let d = shipped_dir("cutshort");
    let lm_path = root().join("data/lm/bigram.sjlm");
    let lm = Lm::load(&lm_path).expect("data/lm/bigram.sjlm and classes.sjc are required");
    let base = mapped_base(&d);
    let image = build_image(&d, &lm_path).unwrap();
    let path = d.join(FILE);
    crate::lexbin::write_atomic(&path, &image).unwrap();
    let cached = Arc::new(open(&path, base.clone(), &lm, None).unwrap());
    let capped = CappedLexicon::layered(base.clone(), cached.clone(), &lm, None).unwrap();
    let idx = capped.predict_index(&lm);
    let open = |c: char| crate::predict::Unit { chars: vec![c], done: false, tone: None };
    let queries: Vec<(&str, Vec<crate::predict::Unit>, Mode)> = [("我們", "ㄕ", Mode::P), ("的", "ㄉㄚˋ", Mode::P), ("<s>", "ㄓㄨㄥ ㄨ", Mode::P), ("的", "ㄕㄐ", Mode::PA), ("的", "ㄐㄊ", Mode::PA)]
        .map(|(v, k, m)| (v, if matches!(m, Mode::PA) { k.chars().map(open).collect() } else { units_of(k) }, m))
        .into();
    let mut scratch = ScanScratch::default();
    let mut row = |(v, units, mode): &(&str, Vec<crate::predict::Unit>, Mode)| {
        scratch.plan(idx, std::iter::once((&units[..], *mode)));
        format!("{:?}", predict_capped_with_scratch(idx, &lm, lm.scoring(Profile::Chat), v, units, *mode, 9, None, &mut scratch))
    };
    let want: Vec<String> = queries.iter().map(&mut row).collect();
    assert!(want.iter().all(|r| r.len() > 100), "premise: every query has a row");
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let (mut failed, mut through) = ([0; NSEG], 0);
    for (i, (at, _)) in container(&image).unwrap().into_iter().enumerate() {
        file.set_len(at as u64).unwrap();
        for (q, want) in queries.iter().zip(&want) {
            crate::block_cache::purge_all();
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| row(q))) {
                Ok(r) => {
                    assert_eq!(&r, want, "cut at section {i}: a row from what is still there");
                    through += 1;
                }
                Err(e) => {
                    let said = e.downcast_ref::<String>().map(String::as_str).or(e.downcast_ref::<&str>().copied());
                    assert_eq!(said, Some(crate::block_cache::IO_PANIC_MSG));
                    failed[i] += 1;
                }
            }
        }
        file.write_all_at(&image[at..], at as u64).unwrap();
        crate::block_cache::purge_all();
        assert_eq!(queries.iter().map(&mut row).collect::<Vec<_>>(), want, "after a cut at section {i}");
    }
    println!("predidx: cut short at each section, queries that failed {failed:?}, answered {through}");
    // Everything gone, only the reading order gone, and only what no query reads gone.
    assert!(failed[0] == queries.len() && failed[SEG_ORDER + order::RX] > 0 && through > 0);
    drop((capped, cached, base));
    std::fs::remove_dir_all(&d).unwrap();
}

/// The same buffers over the files of six small lexicons in turn: every row is the row of new buffers, no block of the file before is read for it.
#[test]
fn buffers_that_held_another_file_are_not_read() {
    use crate::predict::{predict_capped_with_scratch, ScanScratch};
    let mut x = 7u64;
    let mut below = |n: usize| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (x >> 33) as usize % n
    };
    let toys: Vec<(CappedLexicon, Toy)> = (0..6)
        .map(|k| {
            // Other scores under the same readings, other lengths at the same places.
            let mut rows = std::collections::BTreeMap::from([(("ㄉㄚ", "大"), 3), (("ㄉㄚ", "打"), 5)]);
            for (r, w) in [("ㄅㄚ", "八"), ("ㄅㄚ", "巴"), ("ㄅㄚ", "媽"), ("ㄅㄚ-ㄇㄚ", "八媽"), ("ㄅㄚ-ㄇㄚ", "巴馬"), ("ㄅㄚˇ", "打"), ("ㄅㄚˇ-ㄇㄚ", "打馬"), ("ㄇㄚ", "媽"), ("ㄇㄚ", "馬"), ("ㄇㄚ-ㄅㄚ", "媽八"), ("ㄇㄚˇ", "馬")] {
                if below(3) != 0 {
                    rows.insert((r, w), 2 + below(12));
                }
            }
            let text: String = rows.iter().map(|((r, w), lp)| format!("{r} {w} -{lp}\n")).collect();
            let t = toy_of(&format!("other-file-{k}"), &text, toy_lm_with(2 + 9 * k));
            let path = t.dir.join(FILE);
            crate::lexbin::write_atomic(&path, &t.image).unwrap();
            let cached = Arc::new(open(&path, t.base.clone(), &t.lm, None).unwrap());
            (CappedLexicon::layered(t.base.clone(), cached, &t.lm, None).unwrap(), t)
        })
        .collect();
    let (mut kept, mut rows) = (ScanScratch::default(), std::collections::HashSet::new());
    for keys in ["ㄅ", "ㄇ", "ㄅㄚ", "ㄅㄚ ", "ㄇㄚˇ", "ㄅㄚ ㄇ"] {
        let units = units_of(keys);
        for (v, limit, most) in ["<s>", "的", "八"].into_iter().flat_map(|v| [1, 2, 9].into_iter().flat_map(move |k| [None, Some(1), Some(2)].map(|m| (v, k, m)))) {
            for profile in [Profile::Chat, Profile::Formal] {
                for (k, (capped, t)) in toys.iter().enumerate() {
                    let idx = capped.predict_index(&t.lm);
                    let row = |s: &mut ScanScratch| format!("{:?}", predict_capped_with_scratch(idx, &t.lm, t.lm.scoring(profile), v, &units, Mode::P, limit, most, s));
                    let want = row(&mut ScanScratch::default());
                    assert!(row(&mut kept) == want, "lexicon {k}: {} keys, K {limit} most {most:?}", keys.len());
                    rows.insert(want);
                }
            }
        }
    }
    assert!(rows.len() > 300, "premise: the lexicons' rows differ: {}", rows.len());
}

/// The engine over a data folder with both files: `load_lm` maps the index (`predidx_source`), with the demote switch off and with an empty
/// demote table too; an engine built from its shared parts reports the same source; a refused file fails `load_lm` with its kind kept
/// (`predidx_error`), and without the file the tables are built as before.
#[cfg(unix)]
#[test]
#[cfg_attr(debug_assertions, ignore = "loads the shipped lexicon and model several times: the release core job and make test-rust run it")]
fn the_engine_maps_the_file_of_its_data_folder_or_fails_the_load() {
    use crate::engine::{Engine, Layout};
    let d = shipped_dir("engine");
    let lm_path = root().join("data/lm/bigram.sjlm");
    let (path, lex_bin) = (d.join(FILE), d.join(crate::engine::LEXICON_BIN_FILE));
    let image = build_image(&d, &lm_path).unwrap();
    crate::lexbin::write_atomic(&path, &image).unwrap();
    let loaded = |demote: bool| {
        let mut e = Engine::new(&d, Layout::Standard).unwrap();
        e.set_demote(demote).unwrap();
        let r = e.load_lm(&lm_path);
        (r, e)
    };
    let (r, e) = loaded(true);
    r.unwrap();
    assert_eq!((e.lexicon_source(), e.predidx_source(), e.capped_source(), e.predidx_error()), ("mmap", "mmap", "mmap", None));
    let shared = Engine::new_shared(&e.share().unwrap(), Layout::Standard, Some((&root().join("data/packs"), 29))).unwrap();
    assert_eq!((shared.predidx_source(), shared.capped_source()), ("mmap", "mmap"), "an engine built from shared parts keeps the source");
    drop((shared, e));
    let (r, e) = loaded(false);
    r.unwrap();
    assert_eq!((e.predidx_source(), e.capped_source()), ("mmap", "mmap"), "the demote switch off");
    drop(e);
    // An empty demote table.
    std::fs::remove_file(d.join("demote.tsv")).unwrap();
    std::fs::write(d.join("demote.tsv"), "").unwrap();
    let (r, e) = loaded(true);
    r.unwrap();
    assert_eq!((e.predidx_source(), e.capped_source()), ("mmap", "mmap"), "an empty demote.tsv");
    drop(e);
    // A damaged file, a dangling link: the load fails and says why.
    let mut bad = image.clone();
    let at = bad.len() / 2;
    bad[at] ^= 1;
    crate::lexbin::write_atomic(&path, &bad).unwrap();
    let (r, e) = loaded(true);
    assert_eq!((r, e.predidx_error()), (Err(crate::engine::EngineError::LoadFailed), Some(PredidxError::Hash)));
    drop(e);
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(d.join("no-such.sjpi"), &path).unwrap();
    let (r, e) = loaded(true);
    assert_eq!((r, e.predidx_error()), (Err(crate::engine::EngineError::LoadFailed), Some(PredidxError::Io)));
    drop(e);
    std::fs::remove_file(&path).unwrap();
    // The lexicon built from the text with the file there: refused.
    crate::lexbin::write_atomic(&path, &image).unwrap();
    std::fs::remove_file(&lex_bin).unwrap();
    let (r, e) = loaded(true);
    assert_eq!((e.lexicon_source(), r, e.predidx_error()), ("text", Err(crate::engine::EngineError::LoadFailed), Some(PredidxError::LexiconNotMapped)));
    drop(e);
    // Neither file: built as before.
    std::fs::remove_file(&path).unwrap();
    let (r, e) = loaded(true);
    r.unwrap();
    assert_eq!((e.lexicon_source(), e.predidx_source(), e.capped_source(), e.predidx_error()), ("text", "text", "text", None));
    drop(e);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn build_image_errors_omit_parent_directories() {
    let base = scratch("err-parent");
    let marker = "shanjie-parent-marker-predidx";
    let nested = base.join(marker).join("lex");
    std::fs::create_dir_all(&nested).unwrap();
    let e1 = build_image(&nested, &base.join(marker).join("missing.sjlm")).unwrap_err();
    assert!(!e1.contains(marker) && !e1.contains(std::path::MAIN_SEPARATOR), "{e1}");
    let lm = crate::lm::Lm::load(&root().join("eval/golden/kn-tiny/bigram.sjlm")).unwrap();
    let e2 = build_image_with(&nested, &lm, TOOL).unwrap_err();
    assert!(e2.contains("lex") && !e2.contains(marker) && !e2.contains(std::path::MAIN_SEPARATOR), "{e2}");
    let e3 = build_image_with(&nested.join(".."), &lm, TOOL).unwrap_err();
    assert!(e3.contains("<dir>") && !e3.contains(marker) && !e3.contains(std::path::MAIN_SEPARATOR), "{e3}");
    std::fs::remove_dir_all(&base).unwrap();
}
