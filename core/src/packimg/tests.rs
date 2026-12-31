//! docs/spec/pack-layer-binary.md §7: the file against the layer built from the packs' files, field by field and through every look-up; one bad file
//! per rule (the content hash computed again, so each case reaches the rule it is about, and its kind asserted); truncations; random mutations through
//! both steps of a load and the build over a refused second step, under a time limit; a file that changes under the engine; the pinned image of a fixed
//! input. The small cases use a lexicon, packs and a model made here, so they do not move with the shipped data.

use super::*;
use crate::predict::{compat_words, predict, units_of, Mode};
use crate::predidx::tests::{toy_lm_plain, toy_lm_with, toy_of, Rng, Toy, BASE};
use std::path::PathBuf;

const TOOL_FIXED: &str = "shanjie packimg test";

/// The packs' files, in `PACK_FILES`'s order of the default ones: rows under a reading the core has, one of them with a word the core has elsewhere;
/// forced words; a syllable of its own; a reading the index does not list; a row another pack repeats; two rows of one word with one score; a pack
/// with a word the model knows.
const ACG: &str = "ㄅㄚ\t粑\t-4\tacg\nㄅㄚ-ㄉㄚ\t八大\t-5\tacg-oov\nㄉㄚ-ㄉㄚ\t大大\t-5.5\tacg-oov\nㄉㄚˊ\t打\t-2.5\tacg\nㄆㄚ-ㄇㄚ\t爬媽\t-4.5\tacg\nㄇㄚ-ˇ\t馬嗯\t-6\tacg\n";
const IT: &str = "ㄉㄚ-ㄅㄚ\t大巴\t-5\tit\nㄅㄚ\t粑\t-3\tit\nㄅㄚ-ㄇㄚ\t粑媽\t-5.25\tit\n";
const MEME: &str = "ㄇㄚ-ㄇㄚ\t媽媽\t-4\tmeme\nㄆㄚˊ\t的\t-3\tmeme\n";
const BEAUTY: &str = "ㄇㄚ-ㄅㄚ\t馬八\t-5\tbeauty\nㄅㄚ-ㄇㄚ-ㄅㄚ\t八馬八\t-5\tbeauty\nㄉㄚ-ㄇㄚ\t馬八\t-5\tbeauty\n";

/// Words that share their first eight bytes, more of them than one step of the fence, and a run of others.
fn many() -> String {
    let word = |i: u32| char::from_u32(0x4E00 + i).unwrap();
    let mut t = String::from(BEAUTY);
    (0..150).for_each(|i| t.push_str(&format!("ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ\t八八八{}\t-{}\tbeauty\n", word(i), 5 + i % 7)));
    (0..150).for_each(|i| t.push_str(&format!("ㄉㄚ-ㄅㄚ-ㄇㄚ\t{}大八\t-6.{}\tbeauty\n", word(i * 3), i % 9)));
    t
}

struct Packs {
    toy: Toy,
    dir: PathBuf,
    core: Lexicon,
    capped: Arc<CappedCore>,
    image: Vec<u8>,
}

fn no_demote() -> Demote {
    Demote::parse("").unwrap()
}

fn packs_of(name: &str, lm: Lm, beauty: &str) -> Packs {
    let toy = toy_of(&format!("packimg-{name}"), BASE, lm);
    lexbin::write_atomic(&toy.dir.join(crate::predidx::FILE), &toy.image).unwrap();
    let dir = toy.dir.join("packs");
    std::fs::create_dir(&dir).unwrap();
    for (f, t) in [("acg-add.tsv", ACG), ("it-add.tsv", IT), ("meme-add.tsv", MEME), ("beauty-add.tsv", beauty)] {
        std::fs::write(dir.join(f), t).unwrap();
    }
    let image = build_image_with(&toy.dir, &dir, &toy.lm, TOOL_FIXED).unwrap();
    let core = toy.base.core_view();
    let capped = Arc::new(toy.load(toy.image.clone()).unwrap());
    Packs { toy, dir, core, capped, image }
}

fn packs(name: &str) -> Packs {
    packs_of(name, toy_lm_with(2), BEAUTY)
}

impl Packs {
    fn sources(&self) -> impl Fn(&[PackSource]) -> R<()> + '_ {
        |want| if pack_sources(&self.dir, PACK_DEFAULT, Some(want))? == want { Ok(()) } else { Err(E::PackFile) }
    }
    /// The first step on an image in memory.
    fn layer(&self, image: &[u8]) -> R<Arc<Lexicon>> {
        Ok(Arc::new(check_lexicon_part(image, &self.core, PACK_DEFAULT, &self.sources())?.over(&self.core, Arc::new(Image::Owned(image.to_vec())))))
    }
    /// Both steps.
    fn load(&self, image: &[u8]) -> R<CappedLexicon> {
        load_model(&self.layer(image)?, &self.capped, &self.toy.lm, "", &no_demote())
    }
    /// The same tables made from the packs' files.
    fn built(&self) -> CappedLexicon {
        let lex = crate::engine::packs_over(&self.core, &self.dir, PACK_DEFAULT).unwrap();
        CappedLexicon::layered(Arc::new(lex), self.capped.clone(), &self.toy.lm, Some(&no_demote())).unwrap()
    }
    fn open(&self, image: &[u8], mode: AssetMode) -> R<Lexicon> {
        let p = self.toy.dir.join(FILE);
        lexbin::write_atomic(&p, image).unwrap();
        open_layer(&p, &self.core, &self.dir, PACK_DEFAULT, mode)
    }
}

fn rehash(b: &mut [u8]) {
    if b.len() >= HEADER_LEN {
        let h = content_hash(b);
        b[HASH_AT..HASH_AT + 32].copy_from_slice(&h);
    }
}

/// The sections of `image` changed by `f`, laid out again under the same header, the hash computed again.
fn with_sections(image: &[u8], f: impl FnOnce(&mut Vec<Vec<u8>>)) -> Vec<u8> {
    let segs = container(image).unwrap();
    let mut s: Vec<Vec<u8>> = segs.iter().map(|x| image[x.0..x.0 + x.1].to_vec()).collect();
    f(&mut s);
    let mut b = image[..HEADER_LEN].to_vec();
    for (i, x) in s.iter().enumerate() {
        b.resize(b.len().next_multiple_of(8), 0);
        let off = b.len() as u64;
        b[SEGS_AT + i * 16..SEGS_AT + i * 16 + 8].copy_from_slice(&off.to_le_bytes());
        b[SEGS_AT + i * 16 + 8..SEGS_AT + i * 16 + 16].copy_from_slice(&(x.len() as u64).to_le_bytes());
        b.extend_from_slice(x);
    }
    rehash(&mut b);
    b
}

fn with_bytes(image: &[u8], f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut b = image.to_vec();
    f(&mut b);
    rehash(&mut b);
    b
}

fn put32(b: &mut [u8], i: usize, v: u32) {
    b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], i: usize, v: u64) {
    b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
}
fn get32(b: &[u8], i: usize) -> u32 {
    le32(b, i * 4)
}
fn swap(b: &mut [u8], elem: usize, i: usize, j: usize) {
    (0..elem).for_each(|k| b.swap(i * elem + k, j * elem + k));
}

/// Every look-up of the lexicon and of the capped one: for the words and readings of `ask`, and for some that are nowhere.
fn assert_same_answers(a: &CappedLexicon, b: &CappedLexicon, ask: &Lexicon, what: &str) {
    let (la, lb) = (a.base(), b.base());
    let mut words: Vec<String> = (0..ask.core_ents() + ask.layer_stats().0).map(|p| ask.word(p).into_string()).collect();
    words.sort_unstable();
    words.dedup();
    let mut missing: Vec<String> = words.iter().flat_map(|w| [format!("{w}囧"), w.chars().skip(1).collect(), format!("{w}\0")]).collect();
    missing.push(String::new());
    for lv in [None, Some((la.startup_view(), lb.startup_view()))] {
        for w in words.iter().chain(&missing) {
            assert_eq!((la.is_overlay_only(w), la.is_pack_word(w), a.is_pack(w), a.is_curated(w)), (lb.is_overlay_only(w), lb.is_pack_word(w), b.is_pack(w), b.is_curated(w)), "{what}: {w}");
            let of = |l: &Lexicon, v: Option<&crate::LexStartupView<'_>>| v.map_or_else(|| (l.find_wix(w), l.winner(w)), |v| (v.find_wix(w), v.winner(w)));
            let (x, y) = (of(la, lv.as_ref().map(|v| &v.0)), of(lb, lv.as_ref().map(|v| &v.1)));
            assert_eq!(x, y, "{what}: {w}");
            if let Some(i) = x.0 {
                assert_eq!((la.word_by_wix(i).as_str(), lb.word_by_wix(i).as_str()), (w.as_str(), w.as_str()), "{what}");
            }
        }
    }
    assert_eq!(la.n_readings(), lb.n_readings(), "{what}");
    let (va, vb) = (la.startup_view(), lb.startup_view());
    for r in 0..la.n_readings() {
        let ids: Vec<u32> = la.key_of(r).iter().collect();
        assert!(la.key_of(r) == lb.key_of(r) && va.key_of(r) == vb.key_of(r), "{what}: reading {r}");
        assert_eq!((la.find(&ids), va.find(&ids), la.range(r), va.range(r)), (lb.find(&ids), vb.find(&ids), lb.range(r), vb.range(r)), "{what}: reading {r}");
        for miss in [[&ids[..], &[0]].concat(), ids[1..].to_vec(), [&ids[..], &[u32::MAX]].concat(), vec![u32::MAX]] {
            assert_eq!((la.find(&miss), va.find(&miss)), (lb.find(&miss), vb.find(&miss)), "{what}: {miss:?}");
        }
        for p in la.range(r) {
            let bits = |x: (crate::WordBuf<'_>, f64)| (x.0.into_string(), x.1.to_bits());
            assert_eq!((bits(la.entry(p)), bits(a.cent_entry(p))), (bits(lb.entry(p)), bits(b.cent_entry(p))), "{what}: entry {p}");
            assert_eq!(la.reading_of(p), lb.reading_of(p), "{what}: entry {p}");
        }
    }
}

/// What the engine reads of a loaded layer; the answers as text, so two arms can be compared.
fn queries(c: &CappedLexicon, lm: &Lm) -> String {
    let mut out = String::new();
    for syls in ["ㄇㄚ", "ㄅㄚ", "ㄅㄚ ㄇㄚ", "ㄉㄚ ㄇㄚ ㄅㄚ", "ㄅㄚ ㄉㄚ", "ㄉㄚˊ", "ㄆㄚ ㄇㄚ", "ㄇㄚ ˇ", "ㄓ"] {
        let syls: Vec<String> = syls.split(' ').map(String::from).collect();
        out += &format!("{:?}{:?}", c.entries(&syls), c.best_lp_delta(&syls, "打"));
        out += &format!("{:?}", crate::lm::decode(c, &syls, lm, crate::lm::Profile::Chat, 4));
    }
    out += &format!("{}", c.readings(lm).count());
    let _ = c.legal();
    let idx = c.predict_index(lm);
    for keys in ["ㄅ", "ㄅㄚ", "ㄇ", "ㄇㄚ", "ㄉㄚˊ", "ㄅㄚ ㄇ", "ㄅㄚ ㄉㄚ", "ㄉ", "ㄓ", "ㄆ", "ㄆㄚ ㄇ"] {
        let units = units_of(keys);
        for mode in [Mode::P, Mode::PA] {
            out += &format!("{:?}", predict(idx, lm, 0.5, "<s>", &units, mode, 10));
        }
        out += &format!("{:?}", compat_words(idx, &units).len());
    }
    out += &format!("{:?}", idx.digit_words_shared(&["八", "媽", "打", "大巴", "粑", "八大"].into_iter().collect()).rows());
    let _ = c.start_totals(lm);
    out
}

#[test]
fn the_file_reads_like_the_layer_built_from_the_packs() {
    for (name, lm, beauty) in [("arms", toy_lm_with(2), BEAUTY.to_string()), ("arms-plain", toy_lm_plain(), BEAUTY.to_string()), ("arms-many", toy_lm_with(2), many())] {
        let t = packs_of(name, lm, &beauty);
        let built = t.built();
        // The premises the packs are there for.
        let l = built.base().layer.as_ref().unwrap();
        assert!(!l.over.is_empty() && !l.hit.is_empty() && l.single && !l.syl_names.is_empty() && built.base().layer_stats().3 > 4, "{name}: premise");
        assert!(built.is_pack("八大") && built.is_pack("大大") && !built.is_pack("粑"), "{name}: premise: forced words");
        let owned = t.load(&t.image).unwrap();
        for mode in [None, Some(AssetMode::MemoryFirst), Some(AssetMode::SpeedFirst)] {
            let from_file = mode.map(|m| load_model(&Arc::new(t.open(&t.image, m).unwrap()), &t.capped, &t.toy.lm, "", &no_demote()).unwrap());
            let read = from_file.as_ref().unwrap_or(&owned);
            assert!(read.layer_is_mapped() && read.base().pack_image().is_some() && !built.layer_is_mapped(), "{name} {mode:?}: premise: the two arms");
            built.same_layer(read, &t.toy.lm).unwrap_or_else(|f| panic!("{name} {mode:?}: {f}"));
            assert_same_answers(&built, read, built.base(), &format!("{name} {mode:?}"));
            assert!(built.legal() == read.legal(), "{name} {mode:?}: legal");
            assert_eq!(queries(&built, &t.toy.lm), queries(read, &t.toy.lm), "{name} {mode:?}");
            // Of the reading order only the positions stay in the file: the second syllables, looked at for every entry an abbreviation passes, are on the heap.
            let order = |c: &CappedLexicon| c.predict_index(&t.toy.lm).order_bytes()[1][0];
            let positions = le64(&t.image, SEGS_AT + RX * 16 + 8) as usize;
            assert!(positions > 0 && order(read).0 == "layer order", "{name}: premise");
            assert_eq!(order(&built).1 - order(read).1, positions, "{name} {mode:?}: a table of the reading order is on the other side");
        }
    }
}

/// The fence's answer covers every word with the asked first eight bytes, also a run of them longer than one step and one that starts on a step.
#[test]
fn the_fence_covers_a_run_of_equal_prefixes() {
    let keys: Vec<u64> = (0..100u64).chain(std::iter::repeat_n(100, 200)).chain(101..130).collect();
    let fence: Vec<u64> = keys.iter().copied().step_by(FENCE).collect();
    for k in 0..140 {
        let (r, want) = (fenced(&fence, k, keys.len()), keys.partition_point(|&x| x < k)..keys.partition_point(|&x| x <= k));
        assert!(want.is_empty() || r.start <= want.start && want.end <= r.end, "{k}: {r:?} covers {want:?}");
        assert!(r.end <= keys.len());
    }
}

type Case = (&'static str, PackImgError, Box<dyn Fn(&[u8]) -> Vec<u8>>);

fn bytes(name: &'static str, kind: PackImgError, f: impl Fn(&mut Vec<u8>) + 'static) -> Case {
    (name, kind, Box::new(move |b| with_bytes(b, &f)))
}
fn sections(name: &'static str, kind: PackImgError, f: impl Fn(&mut Vec<Vec<u8>>) + 'static) -> Case {
    (name, kind, Box::new(move |b| with_sections(b, &f)))
}

/// Where in the layer's tables the cases find what they change.
struct At {
    /// The first pack row, and the first copied entry that is the last of its reading.
    row: usize,
    copy: usize,
    /// Two entries of one reading.
    pair: usize,
    /// A row of a word with another row, a place of `by_word` and another entry with that word.
    twin: usize,
    twin_word: (usize, u32),
    /// A row and a copy beside it in the same reading.
    beside: (usize, usize),
    /// The end of the core's pool.
    pool: u32,
    /// An entry of the core's whose word the layer's table does not have, and the place its word would take there.
    alone: (usize, u32),
}

fn search_place(v: crate::LayerView<'_>, word: impl Fn(usize) -> String, w: &str) -> Result<usize, usize> {
    crate::search(v.n_words(), |j| word(v.by_word(j) as usize).as_str().cmp(w))
}

impl At {
    fn of(t: &Packs) -> At {
        let lex = t.layer(&t.image).unwrap();
        let v = lex.lay().unwrap();
        let word = |q: usize| lex.word(lex.core_ents() + q).into_string();
        let is_row = |q: usize| v.src(q) == u32::MAX;
        let ranges: Vec<_> = lex.layer_readings().map(|r| lex.range(r).start - lex.core_ents()..lex.range(r).end - lex.core_ents()).collect();
        let twin = (0..v.n_ents()).find(|&q| is_row(q) && (0..q).any(|p| is_row(p) && word(p) == word(q))).expect("premise: a word with two rows");
        let j = v.word_place(&word(twin), |p| lex.word(p)).unwrap();
        let other = (0..v.n_ents()).find(|&q| word(q) == word(twin) && (lex.core_ents() + q) as u32 != v.by_word(j)).unwrap();
        let alone = (0..lex.core_ents())
            .find_map(|p| {
                let at = search_place(v, |p| lex.word(p).into_string(), &lex.word(p));
                at.err().map(|at| (at, p as u32))
            })
            .expect("premise: a word the packs leave alone");
        At {
            row: (0..v.n_ents()).find(|&q| is_row(q)).unwrap(),
            copy: ranges.iter().map(|r| r.end - 1).find(|&q| !is_row(q)).expect("premise: a reading that ends with a copy"),
            pair: ranges.iter().find(|r| r.len() > 1 && v.ent(r.start).score > v.ent(r.start + 1).score).unwrap().start,
            twin,
            twin_word: (j, (lex.core_ents() + other) as u32),
            beside: ranges
                .iter()
                .flat_map(|r| (r.start..r.end - 1).flat_map(|q| [(q, q + 1), (q + 1, q)]))
                .find(|&(q, c)| is_row(q) && !is_row(c))
                .expect("premise: a row beside a copy"),
            pool: lex.core.pool_len() as u32,
            alone,
        }
    }
}

/// One bad file per rule of the container, the binding and the layer's sections.
fn layer_cases(at: At) -> Vec<Case> {
    let At { row, copy, pair, twin, twin_word: (j, other), beside: (over, of), pool, alone } = at;
    let score = |q: usize| q * 2 + 1;
    let mut v = vec![
        bytes("magic", E::Magic, |b| b[0] ^= 1),
        bytes("version", E::Version, |b| b[8] ^= 1),
        bytes("tool length", E::Header, |b| b[12] = 65),
        bytes("tool bytes", E::Header, |b| b[TOOL_AT] = 7),
        bytes("after the tool", E::Header, |b| b[TOOL_AT + TOOL_MAX - 1] = b'x'),
        bytes("flags", E::Header, |b| b[FLAGS_AT] |= 2),
        bytes("reserved", E::Header, |b| b[ZERO_AT] = 1),
        bytes("section offset", E::Layout, |b| b[SEGS_AT] ^= 8),
        bytes("section length", E::Layout, |b| b[SEGS_AT + 8] ^= 1),
        bytes("huge length", E::Layout, |b| b[SEGS_AT + 8..SEGS_AT + 16].fill(0xF0)),
        bytes("trailing bytes", E::Layout, |b| b.extend_from_slice(&[0; 8])),
        bytes("padding", E::Layout, |b| {
            let segs = container(b).unwrap();
            let end = segs.iter().map(|s| s.0 + s.1).find(|e| e % 8 != 0).expect("premise: a padded section");
            b[end] = 1;
        }),
        bytes("derivation", E::DeriveVersion, |b| b[DERIVE_AT] ^= 1),
        bytes("the index's derivation", E::DeriveVersion, |b| b[PRED_DERIVE_AT] ^= 1),
        bytes("mask", E::Mask, |b| b[MASK_AT] ^= 1),
        bytes("lexicon hash", E::LexHash, |b| b[LEX_HASH_AT] ^= 1),
        bytes("pack bit", E::PackFile, |b| b[PACKS_AT] ^= 2),
        bytes("pack size", E::PackFile, |b| b[PACKS_AT + 4] ^= 1),
        bytes("pack hash", E::PackFile, |b| b[PACKS_AT + 8] ^= 1),
        bytes("a slot of a pack that is off", E::PackFile, |b| b[PACKS_AT + PACK_SLOT + 9] = 1),
        bytes("longest reading", E::Summary, |b| b[MAX_LEN_AT] += 1),
        bytes("one syllable", E::Summary, |b| b[FLAGS_AT] ^= 1),
        sections("too many syllables", E::Limits, |s| s[SYL_NAMES] = vec![b'\n'; 9000]),
        sections("no entries", E::Limits, |s| s[ENTS].clear()),
        sections("a syllable with a hyphen", E::SylNames, |s| s[SYL_NAMES].extend_from_slice("\na-b".as_bytes())),
        sections("a syllable of the core's", E::SylNames, |s| s[SYL_NAMES].extend_from_slice("\nㄅㄚ".as_bytes())),
        sections("a syllable twice", E::SylNames, |s| s[SYL_NAMES] = [&s[SYL_NAMES][..], b"\n", &s[SYL_NAMES][..]].concat()),
        sections("a syllable that is no text", E::SylNames, |s| s[SYL_NAMES][0] = 0xFF),
        sections("over: out of range", E::Over, |s| put32(&mut s[OVER], 0, u32::MAX)),
        sections("over: not ascending", E::Over, |s| swap(&mut s[OVER], 4, 0, 3)),
        sections("over: an empty one", E::Over, |s| put32(&mut s[OVER], 2, 0)),
        sections("over: a gap", E::Ranges, |s| put32(&mut s[OVER], 1, 1)),
        sections("over: too long", E::Ranges, |s| put32(&mut s[OVER], 2, u32::MAX)),
        sections("readings: a gap", E::Ranges, |s| { let x = get32(&s[READINGS], 2); put32(&mut s[READINGS], 2, x + 1) }),
        sections("readings: an empty one", E::Ranges, |s| { let x = get32(&s[READINGS], 2); put32(&mut s[READINGS], 5, x) }),
        sections("readings: past the entries", E::Ranges, |s| { let n = s[READINGS].len() / 4; put32(&mut s[READINGS], n - 1, 1 << 20) }),
        sections("readings: none", E::Ranges, |s| { s[READINGS].clear(); s[KEY_POOL].clear() }),
        sections("keys: no length", E::Keys, |s| put32(&mut s[READINGS], 1, 0)),
        sections("keys: not tiling", E::Keys, |s| put32(&mut s[READINGS], 0, 1)),
        sections("keys: past the pool", E::Keys, |s| put32(&mut s[READINGS], 1, u32::MAX)),
        sections("keys: a rest", E::Keys, |s| s[KEY_POOL].extend_from_slice(&[0; 4])),
        sections("keys: a syllable out of range", E::Keys, |s| { let n = s[KEY_POOL].len() / 4; put32(&mut s[KEY_POOL], n - 1, 9999) }),
        sections("keys: not ascending", E::Keys, |s| { let first = get32(&s[KEY_POOL], 0); let at = get32(&s[READINGS], 3) as usize; assert!(get32(&s[KEY_POOL], at) == first, "premise"); let less = get32(&s[KEY_POOL], 1); put32(&mut s[KEY_POOL], at + 1, less) }),
        sections("src: count", E::Src, |s| s[SRC].truncate(4)),
        sections("src: another entry", E::Src, move |s| { let x = get32(&s[SRC], copy); put32(&mut s[SRC], copy, x ^ 1) }),
        sections("src: a row that says it is a copy", E::Src, move |s| put32(&mut s[SRC], row, 0)),
        sections("src: a copy twice, in a row's place", E::Src, move |s| {
            s[ENTS].copy_within(16 * of..16 * of + 16, 16 * over);
            s[SRC].copy_within(4 * of..4 * of + 4, 4 * over);
            s[FLAGS][over] = 0;
        }),
        sections("src: another score", E::Src, move |s| { let x = le64(&s[ENTS], score(copy) * 8); put64(&mut s[ENTS], score(copy), x + 1) }),
        sections("flags: count", E::Flags, |s| s[FLAGS].truncate(1)),
        sections("flags: unknown", E::Flags, move |s| s[FLAGS][row] |= 8),
        sections("flags: none", E::Flags, move |s| s[FLAGS][row] = 0),
        sections("flags: of a copy", E::Flags, move |s| s[FLAGS][copy] = ROW_PACK),
        sections("flags: rows of one word", E::Flags, move |s| s[FLAGS][twin] ^= ROW_EXEMPT),
        sections("entry: in the core's pool", E::Entry, move |s| put32(&mut s[ENTS], row * 4, 0)),
        sections("entry: empty", E::Entry, move |s| put32(&mut s[ENTS], row * 4 + 1, 0)),
        sections("entry: past the pool", E::Entry, move |s| put32(&mut s[ENTS], row * 4 + 1, 200)),
        sections("entry: too long", E::Entry, move |s| put32(&mut s[ENTS], row * 4 + 1, u32::MAX)),
        sections("entry: inside a character", E::Entry, move |s| { let x = get32(&s[ENTS], row * 4); assert!(x >= pool); put32(&mut s[ENTS], row * 4, x + 1) }),
        sections("entry: no number", E::Entry, move |s| put64(&mut s[ENTS], score(row), f64::NAN.to_bits())),
        sections("entry: infinite", E::Entry, move |s| put64(&mut s[ENTS], score(row), f64::NEG_INFINITY.to_bits())),
        sections("entry: not best first", E::Entry, move |s| [(ENTS, 16), (SRC, 4), (FLAGS, 1)].iter().for_each(|&(i, n)| swap(&mut s[i], n, pair, pair + 1))),
        sections("entry: the pool is no text", E::Entry, |s| s[WORDS][0] = 0xFF),
        sections("by_word: out of range", E::ByWordRange, |s| put32(&mut s[BY_WORD], 0, u32::MAX)),
        sections("by_word: not ascending", E::ByWordOrder, |s| swap(&mut s[BY_WORD], 4, 0, 1)),
        sections("by_word: a word missing", E::ByWordMissing, move |s| { s[BY_WORD].drain(j * 4..j * 4 + 4); }),
// A word of the core's that no entry of the layer has, put where its bytes belong.
        sections("by_word: a word of the core's alone", E::ByWordMissing, move |s| {
            s[BY_WORD].splice(alone.0 * 4..alone.0 * 4, alone.1.to_le_bytes());
            (0..s[HIT].len() / 8).for_each(|i| { let x = get32(&s[HIT], i * 2); put32(&mut s[HIT], i * 2, x + (x as usize >= alone.0) as u32) });
        }),
        sections("by_word: another entry of the word", E::ByWordWinner, move |s| put32(&mut s[BY_WORD], j, other)),
        sections("overlay bits", E::WordBits, |s| s[WORD_OVERLAY_BITS][0] ^= 1),
        sections("overlay bits: spare", E::WordBits, |s| *s[WORD_OVERLAY_BITS].last_mut().unwrap() |= 0x80),
        sections("pack bits: length", E::WordBits, |s| s[WORD_PACK_BITS].extend_from_slice(&[0; 8])),
        sections("hit: none", E::Hit, |s| s[HIT].clear()),
        sections("hit: flags", E::Hit, |s| s[HIT][4] ^= 1),
        sections("hit: one more", E::Hit, |s| s[HIT].extend_from_slice(&[0xFF; 8])),
    ];
    for (name, f) in [("no lexicon hash", LEX_HASH_AT), ("no index hash", PRED_HASH_AT), ("no model hash", LM_HASH_AT), ("no demotion hash", DEMOTE_HASH_AT)] {
        v.push(bytes(name, E::ZeroHash, move |b| b[f..f + 32].fill(0)));
    }
    v
}

/// One bad file per rule of the model's sections.
fn model_cases() -> Vec<Case> {
    vec![
        bytes("index hash", E::PredidxHash, |b| b[PRED_HASH_AT] ^= 1),
        bytes("model hash", E::LmHash, |b| b[LM_HASH_AT] ^= 1),
        bytes("Kneser-Ney hash", E::KnHash, |b| b[KN_HASH_AT] ^= 1),
        bytes("class hash", E::ClassHash, |b| b[CLASS_HASH_AT] ^= 1),
        bytes("scoring", E::Params, |b| b[PARAMS_AT] ^= 1),
        bytes("demotion hash", E::DemoteHash, |b| b[DEMOTE_HASH_AT] ^= 1),
        sections("left-out readings", E::ExclHash, |s| s[EXCL_SHA][0] ^= 1),
        sections("left-out readings: length", E::ExclHash, |s| s[EXCL_SHA].clear()),
        sections("capped: count", E::CappedEnts, |s| s[CAPPED_ENTS].truncate(16)),
        sections("capped: another string", E::CappedEnts, |s| { let x = get32(&s[CAPPED_ENTS], 0); put32(&mut s[CAPPED_ENTS], 0, x + 3) }),
        sections("capped: no number", E::CappedEnts, |s| put64(&mut s[CAPPED_ENTS], 1, f64::NAN.to_bits())),
        sections("capped: not best first", E::CappedEnts, |s| put64(&mut s[CAPPED_ENTS], 1, (-900.0f64).to_bits())),
        sections("capped bits: spare", E::CappedBits, |s| *s[CAPPED_OVERLAY_BITS].last_mut().unwrap() |= 0x80),
        sections("capped bits: length", E::CappedBits, |s| s[CAPPED_PACK_BITS].extend_from_slice(&[0; 8])),
        sections("forced: one missing", E::Forced, |s| s[FORCED].truncate(8)),
        sections("forced: not ascending", E::Forced, |s| swap(&mut s[FORCED], 8, 0, 1)),
        sections("forced: another string", E::Forced, |s| put32(&mut s[FORCED], 1, 1)),
        sections("forced: past the pool", E::Forced, |s| put32(&mut s[FORCED], 0, u32::MAX)),
        sections("index readings: count", E::IndexReadings, |s| { let n = s[IDX_RD_TO_LEX].len(); s[IDX_RD_TO_LEX].truncate(n - 4); s[IDX_INS].truncate(n - 4) }),
        sections("index readings: lengths", E::IndexReadings, |s| s[IDX_INS].truncate(4)),
        sections("index readings: order", E::IndexReadings, |s| swap(&mut s[IDX_RD_TO_LEX], 4, 0, 1)),
        sections("index readings: out of range", E::IndexReadings, |s| put32(&mut s[IDX_RD_TO_LEX], 0, u32::MAX)),
        sections("index readings: a reading of the core's", E::IndexReadings, |s| { let taken: Vec<u32> = (0..s[IDX_RD_TO_LEX].len() / 4).map(|i| get32(&s[IDX_RD_TO_LEX], i)).collect(); let free = (0..).find(|r| !taken.contains(r)).unwrap(); put32(&mut s[IDX_RD_TO_LEX], 0, free) }),
        sections("index places: later", E::IndexReadings, |s| { let x = get32(&s[IDX_INS], 0); put32(&mut s[IDX_INS], 0, x + 1) }),
        sections("index places: out of range", E::IndexReadings, |s| put32(&mut s[IDX_INS], 1, u32::MAX)),
        sections("index entry: score", E::IndexEnts, |s| s[IDX_ENTS][..8].copy_from_slice(&f64::NAN.to_bits().to_le_bytes())),
        sections("index entry: order", E::IndexEnts, |s| { let n = s[IDX_ENTS].len() / 24; swap(&mut s[IDX_ENTS], 24, 0, n - 1) }),
        sections("index by word: order", E::IndexByWix, |s| swap(&mut s[IDX_BY_WIX], 8, 0, 1)),
        sections("index by word: position", E::IndexByWix, |s| put32(&mut s[IDX_BY_WIX], 1, u32::MAX)),
        sections("index by word: count", E::IndexByWix, |s| s[IDX_BY_WIX].truncate(8)),
        sections("rx: count", E::OrderLen, |s| s[RX].truncate(4)),
        sections("second: count", E::OrderLen, |s| s[SECOND].truncate(2)),
        sections("ub: count", E::OrderLen, |s| s[UB].extend_from_slice(&[0; 4])),
        sections("rx: order", E::ReadingOrder, |s| swap(&mut s[RX], 4, 0, 1)),
        sections("rx: twice", E::ReadingOrder, |s| { let x = get32(&s[RX], 0); put32(&mut s[RX], 1, x) }),
        sections("rx: out of range", E::ReadingOrder, |s| put32(&mut s[RX], 0, u32::MAX)),
        sections("second", E::SecondSyllable, |s| s[SECOND][0] ^= 1),
        sections("first characters: offsets", E::FirstChars, |s| s[FC_OFF].truncate(4)),
        sections("first characters", E::FirstChars, |s| s[FC_LIST][0] ^= 1),
        sections("touched", E::Touched, |s| s[TOUCHED].truncate(4)),
        sections("touched: another word", E::Touched, |s| put32(&mut s[TOUCHED], 0, 0)),
        sections("live entries: none", E::Touched, |s| s[OVER_OFF].clear()),
        sections("live entries: offsets", E::Touched, |s| { let x = get32(&s[OVER_OFF], 1); put32(&mut s[OVER_OFF], 1, x + 1) }),
        sections("live entries: past the end", E::Touched, |s| { let n = s[OVER_OFF].len() / 4; put32(&mut s[OVER_OFF], n - 1, u32::MAX) }),
        sections("live entries: place", E::Touched, |s| s[OVER_ENT][0] ^= 1),
        sections("live entries: left out", E::Touched, |s| s[OVER_ENT][3] ^= 0x40),
        sections("live entries: spare", E::Touched, |s| s[OVER_ENT][4] = 1),
        sections("live entries: score", E::Touched, |s| s[OVER_ENT][8] ^= 1),
        sections("live entries: a rest", E::Touched, |s| s[OVER_ENT].extend_from_slice(&[0; 16])),
        sections("sum units: order", E::SumUnits, |s| swap(&mut s[SUM_UNITS], 4, 0, 1)),
        sections("sum units: out of range", E::SumUnits, |s| { let n = s[SUM_UNITS].len() / 4; put32(&mut s[SUM_UNITS], n - 1, u32::MAX) }),
        sections("sum offsets: none", E::SumOffsets, |s| s[SUM_OFF].clear()),
        sections("sum offsets: first", E::SumOffsets, |s| put32(&mut s[SUM_OFF], 0, 1)),
        sections("sum offsets: past the end", E::SumOffsets, |s| { let n = s[SUM_OFF].len() / 4; put32(&mut s[SUM_OFF], n - 1, u32::MAX) }),
        sections("sums: count", E::SumOffsets, |s| s[SUM_DELTA].truncate(56)),
        sections("sums taken: count", E::SumOffsets, |s| s[SUM_GONE].extend_from_slice(&[0; 56])),
        sections("sums taken: classes", E::SumOffsets, |s| s[SUM_GONE_EMIT].extend_from_slice(&[0; 8])),
        sections("sum class: out of range", E::SumClass, |s| s[SUM_CLS][1] = 0xFF),
        sections("sum class: spare", E::SumClass, |s| s[SUM_CLS][2] = 1),
        sections("sum: words", E::SumValue, |s| put64(&mut s[SUM_DELTA], 0, i64::MIN as u64)),
        sections("sum: no number", E::SumValue, |s| put64(&mut s[SUM_DELTA], 1, f64::NAN.to_bits())),
        sections("sum taken: fewer than none", E::SumValue, |s| put64(&mut s[SUM_GONE], 0, u64::MAX)),
        sections("sum of a class: no number", E::SumValue, |s| put64(&mut s[SUM_CLS], 1, f64::INFINITY.to_bits())),
        sections("sum taken of a class: no number", E::SumValue, |s| put64(&mut s[SUM_GONE_EMIT], 0, f64::NAN.to_bits())),
    ]
}

#[test]
fn every_rule_refuses_its_bad_file_with_its_kind() {
    let t = packs("cases");
    assert_eq!(with_sections(&t.image, |_| {}), t.image, "premise: laid out again, the same bytes");
    t.load(&t.image).unwrap();
    let mut wrong = Vec::new();
    let mut check = |name: &str, kind: PackImgError, got: Option<PackImgError>| {
        if got != Some(kind) {
            wrong.push(format!("{name}: {got:?} for {kind:?}"));
        }
    };
    for (name, kind, f) in layer_cases(At::of(&t)) {
        check(name, kind, t.layer(&f(&t.image)).err());
    }
    // The model's rules are not the layer's: the first step takes the file.
    for (name, kind, f) in model_cases() {
        let lex = t.layer(&f(&t.image)).unwrap_or_else(|e| panic!("{name}: the first step refused it: {e:?}"));
        check(name, kind, load_model(&lex, &t.capped, &t.toy.lm, "", &no_demote()).err());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // The fields of an index entry, one by one: score, model id, word, reading, length.
    let words = t.built().base().core_word_count() + t.built().base().layer_words();
    for (field, bad) in [(2, vec![0x7FFF_FFFE]), (3, vec![0, words as u32, u32::MAX]), (4, vec![u32::MAX, 9999]), (5, vec![0, 9, u32::MAX])] {
        for x in bad {
            let image = with_sections(&t.image, |s| {
                let i = (0..s[IDX_ENTS].len() / 24).find(|i| get32(&s[IDX_ENTS], i * 6 + field) != x).unwrap();
                put32(&mut s[IDX_ENTS], i * 6 + field, x)
            });
            assert_eq!(t.load(&image).err(), Some(E::IndexEnts), "index entry: field {field} {x}");
        }
    }
    // A bit that is changed without the hash.
    let mut b = t.image.clone();
    *b.last_mut().unwrap() ^= 1;
    assert_eq!(t.layer(&b).err(), Some(E::Hash));
}

#[test]
fn what_a_run_has_loaded_decides_the_binding() {
    let t = packs("binding");
    let lm = &t.toy.lm;
    let layer = |core: &Lexicon, mask: u32| check_lexicon_part(&t.image, core, mask, &t.sources()).map(|_| ()).err();
    assert_eq!(layer(&t.core, PACK_DEFAULT), None);
    for mask in [0, PACK_DEFAULT & !1, PACK_DEFAULT | 2, crate::engine::PACK_ALL] {
        assert_eq!(layer(&t.core, mask), Some(E::Mask), "{mask}");
    }
    let text = crate::engine::load_lexicon_core_text(&t.toy.dir, true).unwrap();
    assert_eq!(layer(&text, PACK_DEFAULT), Some(E::LexiconNotMapped));

    let lex = t.layer(&t.image).unwrap();
    let load = |core: &Arc<CappedCore>, lm: &Lm, demote: &str, rows: &str| load_model(&lex, core, lm, demote, &Demote::parse(rows).unwrap()).err();
    assert_eq!(load(&t.capped, lm, "", ""), None);
    let built_core = Arc::new(crate::engine::capped_core_streamed(&t.core, &t.toy.dir, lm, Some(&no_demote())).unwrap());
    assert_eq!(load(&built_core, lm, "", ""), Some(E::PredidxNotMapped), "a capped core made here has no file");
    assert_eq!(load(&t.capped, lm, "# another table\n", ""), Some(E::DemoteHash));
    // A row that names no entry of either part: `CappedLexicon::layered` refuses it as well, and the load then fails.
    let row = "ㄓ\t知\t1.0\ta\tb\n";
    assert_eq!(load(&t.capped, lm, "", row), Some(E::Demote));
    assert!(CappedLexicon::layered(lex.clone(), t.capped.clone(), lm, Demote::parse(row).as_ref()).is_none());
    // An unseen ceiling: no file is ever made with one, so nothing but this rule stands between it and a run that has one.
    let mut ceiling = CappedCore::build(&t.core, "", "", lm, Some(&no_demote()), Some(0.5));
    ceiling.set_image_hash(t.capped.image_hash().unwrap());
    let excl = with_sections(&t.image, |s| s[EXCL_SHA] = ceiling.pred_excl().sha256().to_vec());
    assert_eq!(load_model(&t.layer(&excl).unwrap(), &Arc::new(ceiling), lm, "", &no_demote()).err(), Some(E::UnseenCeil));

    // The packs' files: one byte changed, one gone.
    let acg = t.dir.join("acg-add.tsv");
    std::fs::write(&acg, ACG.replace("-4\t", "-3\t")).unwrap();
    assert_eq!(layer(&t.core, PACK_DEFAULT), Some(E::PackFile));
    std::fs::remove_file(&acg).unwrap();
    assert_eq!(layer(&t.core, PACK_DEFAULT), Some(E::PackFile));
    assert!(build_image_with(&t.toy.dir, &t.dir, lm, TOOL_FIXED).unwrap_err().contains("missing"), "no file is made without a pack");
    // A manual row: the file has no place for it.
    std::fs::write(&acg, format!("{ACG}ㄅㄚ-ㄅㄚ\t八巴\t-5\tmanual\n")).unwrap();
    assert!(build_image_with(&t.toy.dir, &t.dir, lm, TOOL_FIXED).unwrap_err().contains("manual"));
}

/// Cut anywhere near the ends of its header and its sections, the file is refused at once.
#[test]
fn a_truncated_file_is_refused() {
    let t = packs("cut");
    let segs = container(&t.image).unwrap();
    let ends = segs.iter().flat_map(|s| [s.0, s.0 + s.1]).chain([0, 1, 8, 11, 12, SEGS_AT, HASH_AT, HEADER_LEN]);
    let mut cuts: Vec<usize> = ends.flat_map(|e| [e.saturating_sub(1), e, e + 1]).filter(|&n| n < t.image.len()).collect();
    cuts.sort_unstable();
    cuts.dedup();
    assert!(cuts.len() > 60, "premise");
    for n in cuts {
        let mut b = t.image[..n].to_vec();
        for _ in 0..2 {
            assert!(matches!(t.layer(&b), Err(E::Size | E::Layout | E::Magic | E::Version)), "{n} bytes");
            rehash(&mut b);
        }
    }
    for mode in [AssetMode::MemoryFirst, AssetMode::SpeedFirst] {
        assert_eq!(t.open(&t.image[..HEADER_LEN - 1], mode).err(), Some(E::Size), "{mode:?}");
        assert_eq!(t.open(&[], mode).err(), Some(E::Size), "{mode:?}");
    }
}

/// 2,000 files with one to three random bits changed (the hash computed again), through a load as the engine does it: refused by the first step; or by the
/// second, and the rest built over the layer that was taken; or taken whole. Whatever is loaded answers the queries. Each on another thread, 5 s at most.
#[test]
fn random_mutations_are_refused_or_safe_within_the_time_limit() {
    let (tx, rx) = std::sync::mpsc::channel::<usize>();
    let worker = std::thread::spawn(move || {
        let t = packs("random");
        let mut rng = Rng(0x5eed_5a91_0002);
        for i in 0..2000 {
            let mut b = t.image.clone();
            for _ in 0..1 + rng.below(3) {
                let at = rng.below(b.len());
                b[at] ^= 1 << rng.below(8);
            }
            rehash(&mut b);
            let got = match t.open(&b, if i % 2 == 0 { AssetMode::MemoryFirst } else { AssetMode::SpeedFirst }) {
                Err(_) => 0,
                Ok(lex) => {
                    let lex = Arc::new(lex);
                    let whole = load_model(&lex, &t.capped, &t.toy.lm, "", &no_demote());
                    let how = 1 + whole.is_ok() as usize;
                    let c = whole.unwrap_or_else(|_| CappedLexicon::layered(lex, t.capped.clone(), &t.toy.lm, None).unwrap());
                    let _ = queries(&c, &t.toy.lm);
                    how
                }
            };
            if tx.send(got).is_err() {
                return;
            }
        }
    });
    let mut n = [0; 3];
    for i in 0..2000 {
        n[rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|e| panic!("mutation {i}: no answer within 5 s ({e:?}: a loop that does not end, or a panic)"))] += 1;
    }
    worker.join().unwrap();
    println!("packimg random mutations: {} refused, {} the layer alone, {} whole", n[0], n[1], n[2]);
    assert!(n[0] > 1000 && n[1] > 10, "premise: both steps refuse some: {n:?}");
}

/// Memory first reads the file it opened: one rewritten in place or cut between the two steps is seen, and the layer in use is not gone on with.
#[test]
fn a_file_that_changes_between_the_two_steps_is_seen() {
    let t = packs("changed");
    let path = t.toy.dir.join(FILE);
    for (name, f) in [("a byte", (|b: &mut Vec<u8>| *b.last_mut().unwrap() ^= 1) as fn(&mut Vec<u8>)), ("cut", |b| b.truncate(4096)), ("rehashed", |b| { b[LM_HASH_AT] ^= 1; rehash(b) })] {
        let lex = Arc::new(t.open(&t.image, AssetMode::MemoryFirst).unwrap());
        let mut b = t.image.clone();
        f(&mut b);
        // In place: the open file is the same one. (Windows does not let another handle write a file opened so.)
        if std::fs::write(&path, &b).is_err() {
            assert!(cfg!(windows), "premise: the file can be rewritten in place");
            continue;
        }
        assert_eq!(load_model(&lex, &t.capped, &t.toy.lm, "", &no_demote()).err(), Some(E::Changed), "{name}");
    }
}

#[test]
fn a_missing_file_and_one_that_cannot_be_opened() {
    let t = packs("missing");
    let open = |p: &Path| open_layer(p, &t.core, &t.dir, PACK_DEFAULT, AssetMode::MemoryFirst).err();
    assert_eq!(open(&t.toy.dir.join("none.sjpk")), Some(E::Missing));
    assert_eq!(open(&t.dir), Some(E::Io), "a folder");
    #[cfg(unix)]
    {
        let link = t.toy.dir.join("link.sjpk");
        std::os::unix::fs::symlink(t.toy.dir.join("nowhere"), &link).unwrap();
        assert_eq!(open(&link), Some(E::Io), "a dangling link");
    }
}

/// The derivation is pinned: the image of the fixed input is these bytes. A change to how the tables are made or laid out moves them; then `DERIVE_VERSION`
/// goes up by one, so that no engine takes an older file for its own. The first has classes and `N'` in its sums and bounds, the second neither.
/// (They also hold the hashes of the lexicon file and the index they are bound to: a change there moves them with no change here.)
const PINNED: [&str; 2] = ["4aa519f8f9c14d9f943d84d11ac1c33218b0e6db1eb500a3b90f1951a23d140e", "07ab3d778145f202d5f36fb6c6f25a968ccf2dbaa87f31206e5e2a003da11331"];

#[test]
fn the_fixed_input_builds_the_pinned_image() {
    let images = [("pinned", toy_lm_with(2)), ("pinned-plain", toy_lm_plain())].map(|(name, lm)| {
        let t = packs_of(name, lm, BEAUTY);
        assert_eq!(t.image, build_image_with(&t.toy.dir, &t.dir, &t.toy.lm, TOOL_FIXED).unwrap(), "two builds, the same bytes");
        crate::eval::sha256_hex(&t.image)
    });
    // The scores are log10 of counts: pinned where the other float goldens are made (macOS); elsewhere the last bit is the platform's.
    if cfg!(target_os = "macos") {
        assert_eq!((DERIVE_VERSION, images.each_ref().map(String::as_str)), (1, PINNED), "the derivation changed: add one to DERIVE_VERSION and pin the new hashes");
    }
}
