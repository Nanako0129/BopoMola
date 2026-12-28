//! docs/spec/lexicon-binary.md §8: the image checks, one bad case per check and invariant (the content hash recomputed, so each case reaches
//! the check it is about, and the exact error kind asserted), the round trip, random and structure-aware mutations with the whole query surface run
//! on every accepted image, the source and settings refusals, the atomic write, and the shipped data (text against mapped, field by field);
//! then the digit table of version 2: its checks, the optional source, and mutations of its sections with the digits layer's reads run on
//! every accepted table.

use super::*;
use crate::lm::{CapMask, CappedCore, CappedLexicon, Lm};
use crate::{Lexicon, OverlayLayer, VariantOrder};
use std::sync::Arc;

/// `super::open` in memory-first mode, the mode every test here is about unless it names the other (docs/spec/c-abi.md §5.6).
fn open(path: &Path, data_dir: &Path, names: bool, neutral_delta: f64, verify_hashes: bool) -> R<Core> {
    super::open(path, data_dir, names, neutral_delta, verify_hashes, crate::engine::AssetMode::MemoryFirst)
}

/// `super::check_image` with the search of every entry (`by_word_search`) as the reference: the whole answer of both. The search runs
/// where the check does, so where the step stands among the checks is for `by_word_cases`.
fn check_image(b: &[u8]) -> R<()> {
    let new = super::check_image(b);
    assert_eq!(by_word_search::on_search(|| super::check_image(b)), new, "the search of every entry (left) and the check (right)");
    new
}

const BASE: &str = "ㄅㄚ 八 -3\nㄅㄚ 巴 -3.5\nㄅㄚ 吧 -4\nㄇㄚ 媽 -3\nㄇㄚ 馬 -3.2\nㄅㄚ-ㄇㄚ 巴媽 -5\nㄅㄚ-ㄅㄚ 爸爸 -4\nㄆㄚ 怕 -3.3\nㄉㄚ 大 -2.9\nㄉㄚ 打 -3.1\nㄇㄚ˙ 嗎 -3\n";
const OVERLAY: &str = "ㄅㄚ\t叭\t-4.5\tmanual\nㄇㄚ\t八\t-6\twikt\nㄋㄧˇ-ㄏㄠˇ\t你好\t-4\tmanual\nㄋㄧˇ\t你\t-3\t0\nㄏㄠˇ\t好\t-3\t0\nㄗㄚ˙\t咋\t-5\tcolloq\nㄇㄚ\t嘛\t-5\tcolloq\nㄇㄚ\t麼\t-5.5\tcolloq\n";
/// Two rows, the second's reading before the first's: the rows stay in the table's order.
const VARIANTS: &str = "ㄉㄚ\t打\t大\tx\nㄅㄚ\t巴\t八\tx\n";

fn small() -> Lexicon {
    Lexicon::parse_layers(BASE, &[(OVERLAY, OverlayLayer::Overlay)], Some(&VariantOrder::parse(VARIANTS).unwrap())).unwrap()
}

fn image_of(l: &Lexicon) -> Vec<u8> {
    encode(l.core.to_parts(), &l.core.meta)
}

fn rehash(b: &mut [u8]) {
    let h = content_hash(b);
    b[HASH_AT..HASH_AT + 32].copy_from_slice(&h);
}

/// The image of `small()` changed by `f` at the byte level, its hash recomputed.
fn raw_case(f: impl FnOnce(&mut Vec<u8>)) -> Result<(), LexbinError> {
    let mut b = image_of(&small());
    f(&mut b);
    if b.len() >= HASH_AT + 32 {
        rehash(&mut b);
    }
    check_image(&b)
}

/// The tables of `small()` changed by `f`, encoded (the hash is the encoder's).
fn parts_case(f: impl FnOnce(&mut CoreParts)) -> Result<(), LexbinError> {
    let l = small();
    let mut p = l.core.to_parts();
    f(&mut p);
    check_image(&encode(p, &l.core.meta))
}

/// `parts_case`, `decode` only: what decoding alone refuses (the caps counted before anything is allocated past them), `validate` not run.
fn decode_case(f: impl FnOnce(&mut CoreParts)) -> Result<(), LexbinError> {
    let l = small();
    let mut p = l.core.to_parts();
    f(&mut p);
    decode(CoreBytes::Owned(encode(p, &l.core.meta).into_boxed_slice().into())).map(|_| ())
}

fn seg(b: &[u8], i: usize) -> (usize, usize) {
    container(b).unwrap()[i]
}

/// Section `i` of `small()`'s image (for the byte-level cases, which change a copy of it).
fn sg(i: usize) -> (usize, usize) {
    seg(&image_of(&small()), i)
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// The reading index of `key` in the parts.
fn ri(p: &CoreParts, key: &[&str]) -> usize {
    p.find(&p.ids(&key.iter().map(|s| s.to_string()).collect::<Vec<_>>())).unwrap()
}

#[test]
fn the_hash_with_a_zeroed_range_is_the_hash_of_a_zeroed_copy() {
    for len in [0usize, 1, 55, 56, 63, 64, 65, 119, 120, 128, 200, 544, 575, 576, 577, 688, 700, 719, 720, 721, 800] {
        let data: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
        for zero in [0..0, 0..len.min(10), len / 2..(len / 2 + 40).min(len), HASH_AT.min(len)..(HASH_AT + 32).min(len), len.saturating_sub(3)..len] {
            let mut copy = data.clone();
            copy[zero.clone()].fill(0);
            assert_eq!(crate::eval::sha256_zeroed(&data, zero.clone()), crate::eval::sha256(&copy), "length {len}, zeroed {zero:?}");
        }
    }
}

/// The image of a text-built core passes every check, reads back to the same tables, and encodes to the same bytes; the core built from the text
/// and the core decoded from its image answer every query the same.
#[test]
fn an_image_round_trips_and_the_text_core_passes_the_same_checks() {
    let l = small();
    l.core.validate().unwrap();
    let b = image_of(&l);
    assert_eq!(encode_unhashed(l.core.to_parts(), &l.core.meta), &*l.core.image(), "the text core's own image is the encoding of its tables");
    assert!(l.core.image()[HASH_AT..HASH_AT + 32].iter().all(|&c| c == 0) && b[HEADER_LEN..] == l.core.image()[HEADER_LEN..], "the in-memory image differs from the file's only in the hash");
    let core = parse(CoreBytes::Owned(b.clone().into_boxed_slice().into())).unwrap();
    assert_eq!(encode(core.to_parts(), &core.meta), b, "serialize(parse(f)) == f");
    let m = Lexicon::over(Arc::new(core));
    for r in 0..l.reading_count() {
        let k: Vec<String> = l.reading_syllables(r).iter().map(|s| s.to_string()).collect();
        for c in [false, true] {
            assert_eq!(l.entries_with(&k, c).iter().map(|(w, s)| (w.to_string(), s.to_bits())).collect::<Vec<_>>(), m.entries_with(&k, c).iter().map(|(w, s)| (w.to_string(), s.to_bits())).collect::<Vec<_>>());
        }
    }
    assert_eq!(l.colloq_rows(), m.colloq_rows());
    assert!(m.has_with(&["ㄗㄚ˙".to_string()], "咋", true) && !m.has_with(&["ㄗㄚ˙".to_string()], "咋", false));
    assert_eq!(m.variant_rows().map(|v| v.less.clone()).collect::<Vec<_>>(), ["打", "巴"], "the table's order");
    assert_eq!(m.word_info("八").map(|(k, s)| (k, s.to_bits())), Some((vec!["ㄅㄚ".to_string()], (-3.0f64).to_bits())));
    assert!(m.is_overlay_only("叭") && !m.is_overlay_only("八"));
    assert_eq!(*m.manual(), *l.manual());
}

// ---- A: the container (invariants 1-4) ----

#[test]
fn container_cases() {
    use LexbinError as E;
    assert_eq!(raw_case(|b| b.truncate(HEADER_LEN - 1)), Err(E::Size), "shorter than the header");
    assert_eq!(check_image(&vec![0u8; MAX_FILE as usize + 1]), Err(E::Size), "over the cap");
    assert_eq!(raw_case(|b| b[0] = b'X'), Err(E::Magic));
    assert_eq!(raw_case(|b| put32(b, 8, 1)), Err(E::Version), "a file of version 1");
    assert_eq!(raw_case(|b| put32(b, 8, 3)), Err(E::Version));
    // A version 1 file is `Version` however small it is (its header was 544 bytes): the version is read before the header's length is asked for.
    assert_eq!(raw_case(|b| { put32(b, 8, 1); b.truncate(544); }), Err(E::Version), "a version 1 file shorter than this version's header");
    assert_eq!(raw_case(|b| b.truncate(11)), Err(E::Size), "shorter than the magic and the version");
    assert_eq!(raw_case(|b| put32(b, 12, 65)), Err(E::Header), "tool string over 64 bytes");
    assert_eq!(raw_case(|b| b[TOOL_AT] = 0x80), Err(E::Header), "tool string not ASCII");
    assert_eq!(raw_case(|b| b[TOOL_AT + 63] = b'x'), Err(E::Header), "tool padding not zero");
    assert_eq!(raw_case(|b| put32(b, NAMES_AT, 2)), Err(E::Header), "names flag 2");
    assert_eq!(raw_case(|b| b[NAMES_AT + 4] = 1), Err(E::Header), "reserved after the names flag");
    assert_eq!(raw_case(|b| put64(b, DELTA_AT, f64::NAN.to_bits())), Err(E::Header), "neutral delta NaN");
    assert_eq!(raw_case(|b| put64(b, DELTA_AT, (-1.0f64).to_bits())), Err(E::Header), "neutral delta negative");
    assert_eq!(raw_case(|b| b[BASE_POOL_AT + 4] = 1), Err(E::Header), "reserved after base_pool");
    let at = |i: usize| SEGS_AT + i * 16;
    assert_eq!(raw_case(|b| put64(b, at(SEG_READINGS), sg(SEG_READINGS).0 as u64 + 8)), Err(E::Layout), "a section moved (a gap)");
    assert_eq!(raw_case(|b| put64(b, at(SEG_READINGS), sg(SEG_READINGS).0 as u64 - 8)), Err(E::Layout), "a section moved (an overlap)");
    assert_eq!(raw_case(|b| put64(b, at(SEG_READINGS) + 8, sg(SEG_READINGS).1 as u64 + 1)), Err(E::Layout), "a length that is no whole number of elements");
    assert_eq!(raw_case(|b| put64(b, at(SEG_WORDS) + 8, u64::MAX)), Err(E::Layout), "a length that overflows");
    assert_eq!(raw_case(|b| put64(b, at(SEG_OVERLAY_EXTRA), u64::MAX - 3)), Err(E::Layout), "an offset past the end");
    assert_eq!(raw_case(|b| b.extend_from_slice(&[0; 8])), Err(E::Layout), "bytes after the last section");
    // `main_ents` two values long, the sections after it moved by 8: every other part of the layout holds.
    let main_ents_16 = |b: &mut Vec<u8>| {
        let (o, l) = seg(b, SEG_MAIN_ENTS);
        b.splice(o + l..o + l, [0u8; 8]);
        put64(b, at(SEG_MAIN_ENTS) + 8, 16);
        for i in SEG_MAIN_ENTS + 1..NSEG {
            let off = le64(b, at(i));
            put64(b, at(i), off + 8);
        }
    };
    assert_eq!(raw_case(main_ents_16), Err(E::Layout), "a main_ents section of 16 bytes");
    let (off, len) = seg(&image_of(&small()), SEG_SYL_NAMES);
    assert!((off + len) % 8 != 0, "premise: the syllable names end off an 8-byte boundary");
    assert_eq!(raw_case(|b| b[off + len] = 1), Err(E::Layout), "a padding byte that is not zero");
    let mut b = image_of(&small());
    let words = seg(&b, SEG_WORDS).0;
    b[words] ^= 1;
    assert_eq!(check_image(&b), Err(E::Hash), "a changed byte, the hash not recomputed");
    // Also the hash field itself, and the last content byte (the zero bytes after it are padding, which the layout check refuses first).
    let good = image_of(&small());
    for at in [HASH_AT, good.iter().rposition(|&x| x != 0).unwrap()] {
        let mut b = good.clone();
        b[at] ^= 1;
        assert_eq!(check_image(&b), Err(E::Hash), "byte {at} changed, the hash not recomputed");
    }
}

// ---- B: syllables (5-7) ----

#[test]
fn syllable_cases() {
    use LexbinError as E;
    assert_eq!(parts_case(|p| p.syl_names[0] = String::new()), Err(E::SylNames), "empty");
    assert_eq!(parts_case(|p| p.syl_names[0] = "ㄅ-ㄚ".into()), Err(E::SylNames), "a '-'");
    assert_eq!(parts_case(|p| p.syl_names[0] = "ㄅ".repeat(11)), Err(E::SylNames), "33 bytes");
    assert_eq!(parts_case(|p| p.syl_names[0] = "ㄅ\u{1}".into()), Err(E::SylNames), "a control character");
    assert_eq!(parts_case(|p| p.syl_names[1] = p.syl_names[0].clone()), Err(E::SylNames), "a repeated name");
    assert_eq!(raw_case(|b| b[sg(SEG_SYL_NAMES).0 + 4] = 0xff), Err(E::SylNames), "not UTF-8");
    assert_eq!(raw_case(|b| put32(b, sg(SEG_SYL_NAMES).0, 1 << 30)), Err(E::SylNames), "a length past the section");
    assert_eq!(parts_case(|p| p.syl_names.clear()), Err(E::SylNames), "no syllable");
    let s = small().core.syl_names.len() as u32;
    assert_eq!(parts_case(|p| { p.colloq_syls.insert("ㄅㄚ".into(), s + 1); }), Err(E::ColloqSyls), "a colloquial name that is a syllable name");
    assert_eq!(parts_case(|p| { p.colloq_syls.insert("ㄗ-ㄚ".into(), s + 1); }), Err(E::ColloqSyls), "a colloquial name with a '-'");
    // Two equal colloquial names: the second name's bytes made the first's (both 8 bytes).
    let mut p = small().core.to_parts();
    p.colloq_syls.insert("ㄘㄚ˙".into(), s + 1);
    let mut b = encode(p, &small().core.meta);
    let off = seg(&b, SEG_COLLOQ_NAMES).0;
    let first = b[off + 4..off + 4 + "ㄗㄚ˙".len()].to_vec();
    assert_eq!(first.len(), "ㄘㄚ˙".len(), "premise: the two names are as long");
    b[off + 8 + first.len()..off + 8 + 2 * first.len()].copy_from_slice(&first);
    rehash(&mut b);
    assert_eq!(check_image(&b), Err(E::ColloqSyls), "a repeated colloquial name");
    // `MAX_SYLS` names in all, counted while decoding: one more is refused before the names past the cap are read or a map is built.
    let more = |p: &mut CoreParts, n: usize| p.syl_names.extend((0..n).map(|i| format!("x{i}")));
    let (s0, c0) = (small().core.syl_names.len(), small().core.colloq_syls.len());
    assert!(c0 > 0, "premise: the small lexicon has colloquial names");
    decode_case(|p| more(p, MAX_SYLS - s0 - c0)).unwrap();
    assert_eq!(decode_case(|p| more(p, MAX_SYLS - s0 + 1)), Err(E::SylNames), "one syllable name past the cap");
    assert_eq!(decode_case(|p| more(p, MAX_SYLS - s0 - c0 + 1)), Err(E::ColloqSyls), "the colloquial names past the cap");
    // Invariant 7 needs 4,294,967,295 names to break: `validate` compares S + C with u32::MAX in u64, so the sum cannot wrap.
}

// ---- C: keys and readings (8-14) ----

#[test]
fn key_and_reading_cases() {
    use LexbinError as E;
    let l = small();
    let (s, c) = (l.core.syl_names.len() as u32, l.core.colloq_syls.len() as u32);
    assert_eq!(parts_case(|p| { let i = p.readings.last().unwrap().key_off as usize; p.key_pool[i] = s; }), Err(E::KeyIds), "a main key id not under S");
    assert_eq!(parts_case(|p| { let i = p.colloq.last().unwrap().key_off as usize; p.key_pool[i] = s + c; }), Err(E::KeyIds), "a colloquial key id not under S + C");
    assert_eq!(parts_case(|p| p.readings[9].key_len = 0), Err(E::KeyLen), "an empty key");
    assert_eq!(parts_case(|p| p.readings[9].key_len = 65), Err(E::KeyLen), "a key of 65");
    assert_eq!(parts_case(|p| p.readings[1].key_off += 1), Err(E::KeyPool), "a key that does not follow the last");
    assert_eq!(parts_case(|p| p.key_pool.push(0)), Err(E::KeyPool), "keys that do not fill the pool");
    assert_eq!(
        parts_case(|p| {
            let (a, b) = (ri(p, &["ㄆㄚ"]), ri(p, &["ㄉㄚ"]));
            let (x, y) = (p.readings[a].key_off as usize, p.readings[b].key_off as usize);
            p.key_pool.swap(x, y);
        }),
        Err(E::KeyOrder),
        "two keys out of order"
    );
    assert_eq!(parts_case(|p| p.readings[0].start = 1), Err(E::Readings), "the first start not 0");
    assert_eq!(parts_case(|p| p.readings[2].start = p.readings[1].start), Err(E::Readings), "a start not after the last");
    assert_eq!(parts_case(|p| p.readings[9].start = p.main_ents as u32), Err(E::Readings), "the last start not under main_ents");
    assert_eq!(parts_case(|p| p.main_ents = p.ents.len() + 1), Err(E::Readings), "main_ents past the entries");
    assert_eq!(raw_case(|b| put64(b, sg(SEG_MAIN_ENTS).0, u64::MAX)), Err(E::Readings), "main_ents past the entries (u64)");
    assert_eq!(parts_case(|p| p.colloq[0].start -= 1), Err(E::Colloq), "the first colloquial start not main_ents");
    assert_eq!(parts_case(|p| p.colloq[1].start = p.ents.len() as u32), Err(E::Colloq), "the last colloquial start past the entries");
    assert_eq!(
        parts_case(|p| {
            let keep = p.colloq[0].key_off as usize;
            p.key_pool.truncate(keep);
            p.colloq.clear();
            p.colloq_syls.clear();
        }),
        Err(E::Colloq),
        "no colloquial reading, but entries after main_ents"
    );
}

/// docs/spec/lexicon-binary.md §4: keys compare by their decoded numbers, never by their little-endian bytes. Syllable 1 is before syllable 256
/// by number and after it by bytes (01 00 00 00 against 00 01 00 00): the numeric order is accepted and found, the byte order refused.
#[test]
fn keys_are_ordered_by_number_not_by_bytes() {
    let base: String = (0..300).map(|i| format!("s{i} 字 -{}\n", 1 + i % 7)).collect();
    let l = Lexicon::parse(&base).unwrap();
    let b = image_of(&l);
    let core = parse(CoreBytes::Owned(b.clone().into_boxed_slice().into())).unwrap();
    let m = Lexicon::over(Arc::new(core));
    for i in 0..300 {
        assert_eq!(m.entries(&[format!("s{i}")]).len(), 1, "s{i} found");
    }
    let mut p = l.core.to_parts();
    let (a, z) = (ri(&p, &["s1"]), ri(&p, &["s256"]));
    assert!(a < z && p.key_of(&p.readings[a]) == [1] && p.key_of(&p.readings[z]) == [256], "premise: by number s1 (id 1) is before s256 (id 256)");
    assert!(1u32.to_le_bytes() > 256u32.to_le_bytes(), "premise: by bytes 1 is after 256");
    // The byte order: the keys of s1 and s256 swapped, so the readings are sorted by bytes there and not by number.
    let (x, y) = (p.readings[a].key_off as usize, p.readings[z].key_off as usize);
    p.key_pool.swap(x, y);
    assert_eq!(check_image(&encode(p, &l.core.meta)), Err(LexbinError::KeyOrder));
}

// ---- D: entries and strings (15-19) ----

#[test]
fn entry_cases() {
    use LexbinError as E;
    assert_eq!(raw_case(|b| b[sg(SEG_WORDS).0] = 0xff), Err(E::PoolUtf8), "the pool is not UTF-8");
    assert_eq!(parts_case(|p| p.ents[1].len = 0), Err(E::Entry), "an empty entry");
    assert_eq!(parts_case(|p| p.ents[1].off = p.words.len() as u32), Err(E::Entry), "an entry past the pool");
    assert_eq!(parts_case(|p| p.ents[1].off = u32::MAX), Err(E::Entry), "an entry past the pool (u32 overflow)");
    assert_eq!(parts_case(|p| p.ents[0].off += 1), Err(E::Entry), "an entry off a character boundary");
    assert_eq!(parts_case(|p| p.ents[0].len -= 1), Err(E::Entry), "an entry ending off a character boundary");
    assert_eq!(parts_case(|p| p.ents[0].score = f64::NAN), Err(E::Entry), "a NaN score");
    assert_eq!(parts_case(|p| p.ents[0].score = f64::INFINITY), Err(E::Entry), "an infinite score");
    assert_eq!(parts_case(|p| p.ents[1].score = -1.0), Err(E::ScoreOrder), "scores rising inside a reading");
    assert_eq!(parts_case(|p| p.ents[p.colloq[0].start as usize + 1].score = 0.0), Err(E::ScoreOrder), "scores rising inside a colloquial reading");
    // Invariant 18: the colloquial 咋 made 你好 (two characters, one syllable), then the main entry 你 likewise.
    let at = |p: &CoreParts, w: &str| p.ents.iter().find(|e| &p.words[e.off as usize..(e.off + e.len) as usize] == w).copied().unwrap();
    assert_eq!(parts_case(|p| { let e = at(p, "你好"); let i = p.ents.len() - 1; p.ents[i] = crate::Ent { score: p.ents[i].score, ..e }; }), Err(E::WordLen), "a colloquial word of two characters on one syllable");
    assert_eq!(
        parts_case(|p| {
            let (e, i) = (at(p, "你好"), p.readings[ri(p, &["ㄋㄧˇ"])].start as usize);
            p.ents[i] = crate::Ent { score: p.ents[i].score, ..e };
        }),
        Err(E::WordLen),
        "a main word of two characters on one syllable"
    );
    assert_eq!(parts_case(|p| p.base_pool = p.words.len() as u32 + 1), Err(E::BasePool));
}

// ---- E: by_word (20-23) ----

#[test]
fn by_word_cases() {
    use LexbinError as E;
    assert_eq!(parts_case(|p| p.by_word[0] = p.main_ents as u32), Err(E::ByWordRange), "a colloquial entry");
    assert_eq!(parts_case(|p| p.by_word[3] = u32::MAX), Err(E::ByWordRange), "far past the entries");
    assert_eq!(parts_case(|p| p.by_word.swap(0, 1)), Err(E::ByWordOrder));
    assert_eq!(parts_case(|p| { let w = p.by_word[0]; p.by_word[1] = w; }), Err(E::ByWordOrder), "a repeated word");
    let missing = |p: &mut CoreParts| {
        p.by_word.remove(3);
        let w = p.by_word.len();
        p.overlay_bits.truncate(w / 64 + 1);
        p.overlay_bits[w / 64] &= (1u64 << (w % 64)) - 1;
    };
    assert_eq!(parts_case(missing), Err(E::ByWordMissing));
    // Where the step stands among the checks: the same file with an error of the step before it (21) or behind it (24) too. The reference search
    // runs at the same place as the check, so only the kind reported here tells.
    assert_eq!(parts_case(|p| { missing(p); p.by_word.swap(0, 1); }), Err(E::ByWordOrder), "behind the order");
    assert_eq!(parts_case(|p| { missing(p); p.overlay_bits[0] |= 1 << 40; }), Err(E::ByWordMissing), "before the bits past the words");
    let p = small().core.to_parts();
    let word = |q: u32| &p.words[p.ents[q as usize].off as usize..(p.ents[q as usize].off + p.ents[q as usize].len) as usize];
    let i = p.by_word.iter().position(|&q| word(q) == "八").unwrap();
    let low = (0..p.main_ents as u32).find(|&q| word(q) == "八" && q != p.by_word[i]).unwrap();
    assert!(p.ents[low as usize].score < p.ents[p.by_word[i] as usize].score, "premise: the other 八 scores lower");
    assert_eq!(parts_case(|p| p.by_word[i] = low), Err(E::ByWordWinner), "a by_word entry that is not the word's best");
}

/// 208 main entries of 18 words, so `by_word` names few of them (in `small()` it names all but one of 16, and little is searched for). Scores tie
/// across the readings. The colloquial words are in no main entry.
fn repeated() -> Lexicon {
    let one = ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十", "百", "千", "萬", "億"];
    let two = ["一二", "三四", "五六", "七八"];
    let mut base = String::new();
    for i in 0..48 {
        for j in 0..4 {
            base += &format!("s{i} {} {}\n", one[(i * 5 + j * 3) % 14], -3.0 - j as f64 * 0.5 - (i % 3) as f64 * 0.25);
        }
    }
    for i in 0..16 {
        base += &format!("s{i}-s{} {} {}\n", i + 1, two[i % 4], -4.0 - (i % 3) as f64 * 0.25);
    }
    let overlay = "s0\t咋\t-9\tcolloq\ns0\t嘛\t-9.5\tcolloq\ns1\t麼\t-9.2\tcolloq\n";
    Lexicon::parse_layers(&base, &[(overlay, OverlayLayer::Overlay)], None).unwrap()
}

/// What a mutation of the entries and of `by_word` needs of a good image.
struct Spots {
    ents: usize,
    by_word: usize,
    main_ents: usize,
    /// The main entries `by_word` does not name, each with the place of its word in `by_word`.
    others: Vec<(u32, u32)>,
    /// Per main entry: whether the next one is of the same reading.
    joined: Vec<bool>,
    /// Per length in characters: spans (offset, bytes) of the pool that are words of main entries, and that are no word of `by_word`.
    known: std::collections::HashMap<usize, Vec<(u32, u32)>>,
    strange: std::collections::HashMap<usize, Vec<(u32, u32)>>,
}

impl Spots {
    fn of(b: &[u8]) -> Spots {
        let core = parse(CoreBytes::Owned(b.to_vec().into_boxed_slice().into())).unwrap();
        let v = CoreView { core: &core, b };
        let place: std::collections::HashMap<&str, u32> = (0..core.by_word.n).map(|i| (v.word(v.by_word_at(i) as usize), i as u32)).collect();
        let others = (0..core.main_ents).map(|p| (p as u32, place[v.word(p)])).filter(|&(p, i)| v.by_word_at(i as usize) != p).collect();
        let mut joined = vec![true; core.main_ents];
        (0..core.readings.n).for_each(|r| joined[v.range(r).end - 1] = false);
        let (mut known, mut strange) = (std::collections::HashMap::<_, Vec<_>>::new(), std::collections::HashMap::<_, Vec<_>>::new());
        let pool = v.pool_str(0, core.words.n as u32);
        for p in 0..core.ents.n {
            let e = v.ent(p);
            let k = v.word(p).chars().count();
            // The word itself, and as many characters from its second one on: a span of the pool on character boundaries that is mostly no word.
            let next = e.off as usize + v.word(p).chars().next().unwrap().len_utf8();
            let shifted = pool[next..].char_indices().map(|(i, c)| i + c.len_utf8()).nth(k - 1).map(|len| (next as u32, len as u32));
            for (off, len) in std::iter::once((e.off, e.len)).chain(shifted) {
                let to = if place.contains_key(v.pool_str(off, len)) { &mut known } else { &mut strange };
                to.entry(k).or_default().push((off, len));
            }
        }
        Spots { ents: core.ents.off, by_word: core.by_word.off, main_ents: core.main_ents, others, joined, known, strange }
    }

    /// `by_word` names another entry of the word it named.
    fn rename(&self, b: &mut [u8], rng: &mut Rng) {
        let (p, i) = self.others[rng.below(self.others.len())];
        put32(b, self.by_word + i as usize * 4, p);
    }

    /// An entry `by_word` does not name reads another word as long, half the time one that is no word of `by_word`.
    fn reword(&self, b: &mut [u8], rng: &mut Rng) {
        let at = self.ents + self.others[rng.below(self.others.len())].0 as usize * 16;
        let k = std::str::from_utf8(self.word(b, at)).unwrap().chars().count();
        let from = self.strange.get(&k).filter(|_| rng.below(2) == 0).unwrap_or(&self.known[&k]);
        let (off, len) = from[rng.below(from.len())];
        put32(b, at, off);
        put32(b, at + 4, len);
    }

    /// An entry `by_word` does not name takes the score of the one before or after it in its reading.
    fn rescore(&self, b: &mut [u8], rng: &mut Rng) {
        let p = self.others[rng.below(self.others.len())].0 as usize;
        let from = if rng.below(2) == 0 && p > 0 && self.joined[p - 1] { p - 1 } else if self.joined[p] { p + 1 } else { p };
        let score = le64(b, self.ents + from * 16 + 8);
        put64(b, self.ents + p * 16 + 8, score);
    }

    /// The bytes of the word of the entry at byte `at`.
    fn word<'b>(&self, b: &'b [u8], at: usize) -> &'b [u8] {
        let words = seg(b, SEG_WORDS).0;
        &b[words + le32(b, at) as usize..][..le32(b, at + 4) as usize]
    }
}

/// The kinds of answer a run of mutants got, printed; fails when the two kinds the entries' check gives came up under `least` times each.
#[derive(Default)]
struct Answers(std::collections::BTreeMap<String, usize>);
impl Answers {
    fn add(&mut self, r: R<()>) {
        *self.0.entry(r.map_or_else(|e| format!("{e:?}"), |()| "accepted".into())).or_default() += 1;
    }
    fn enough(&self, what: &str, least: usize) {
        println!("lexbin {what}: {:?}", self.0);
        for kind in ["ByWordMissing", "ByWordWinner"] {
            assert!(self.0.get(kind).copied().unwrap_or(0) >= least, "{what}: {kind} under {least} times: {:?}", self.0);
        }
    }
}

/// The entries that are not searched for are the ones `by_word` names, and which of two bad entries is reported does not change.
#[test]
fn by_word_names_most_entries_and_the_first_bad_one_is_reported() {
    use LexbinError as E;
    let good = image_of(&repeated());
    let t = Spots::of(&good);
    let words = seg(&good, SEG_BY_WORD).1 / 4;
    assert!(t.main_ents > 128 && t.others.len() * 2 > t.main_ents, "premise: {} of {} entries are not named", t.others.len(), t.main_ents);
    let (r, searches) = by_word_search::counted(|| super::check_image(&good));
    assert_eq!((r, searches), (Ok(()), t.main_ents - words));
    let case = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        f(&mut b);
        rehash(&mut b);
        check_image(&b)
    };
    // An entry with a word `by_word` lacks, and a word whose `by_word` entry is not its best: the lower entry decides.
    let missing = |b: &mut Vec<u8>, p: usize| {
        let (off, len) = t.strange[&std::str::from_utf8(t.word(b, t.ents + p * 16)).unwrap().chars().count()][0];
        put32(b, t.ents + p * 16, off);
        put32(b, t.ents + p * 16 + 4, len);
    };
    let (score, off) = (|p: u32| f64::from_bits(le64(&good, t.ents + p as usize * 16 + 8)), |p: u32| le32(&good, t.ents + p as usize * 16));
    let best = |i: u32| le32(&good, t.by_word + i as usize * 4);
    let worse = |p: u32, i: u32| score(p) < score(best(i));
    // The entries of the word at place `i` that beat `p`: the first is where the winner's rule is broken once `by_word` names `p`.
    let broken_at = |p: u32, i: u32| t.others.iter().filter(|o| o.1 == i).map(|o| o.0).chain([best(i)]).filter(|&q| score(q) > score(p) || (score(q) == score(p) && off(q) < off(p))).min().unwrap();
    let mid = t.main_ents as u32 / 2;
    let &(p, i) = t.others.iter().find(|&&(p, i)| worse(p, i) && (8..mid).contains(&broken_at(p, i))).unwrap();
    let (at, spare) = (broken_at(p, i), |r: std::ops::Range<u32>| t.others.iter().find(|o| r.contains(&o.0) && o.1 != i).unwrap().0 as usize);
    let (before, after) = (spare(0..at), spare(at + 1..t.main_ents as u32));
    let rename = |b: &mut Vec<u8>| put32(b, t.by_word + i as usize * 4, p);
    assert_eq!(case(&|b| missing(b, before)), Err(E::ByWordMissing));
    assert_eq!(case(&rename), Err(E::ByWordWinner));
    assert_eq!(case(&|b| { rename(b); missing(b, before); }), Err(E::ByWordMissing), "the missing word is first");
    assert_eq!(case(&|b| { rename(b); missing(b, after); }), Err(E::ByWordWinner), "the wrong winner is first");
    // A tie goes to the smaller offset; two entries with one offset and one score are each the winner.
    let &(p, i) = t.others.iter().find(|&&(p, i)| score(p) == score(best(i))).expect("premise: a word with two best scores");
    assert!(off(best(i)) < off(p), "premise: the winner is the first in the file");
    assert_eq!(case(&|b| put32(b, t.by_word + i as usize * 4, p)), Err(E::ByWordWinner), "a tie that goes to the later row");
    case(&|b| { put32(b, t.by_word + i as usize * 4, p); let first = off(best(i)); for q in t.others.iter().filter(|o| o.1 == i && score(o.0) == score(p)) { put32(b, t.ents + q.0 as usize * 16, first); } }).unwrap();
}

/// Every word once: nothing is searched for. Then an entry count on each side of the bit table's word, the last entry the bad one.
#[test]
fn by_word_is_checked_to_the_last_entry() {
    use LexbinError as E;
    let once: String = (0..70).map(|i| format!("s{i} {} -3\n", char::from_u32(0x4e00 + i).unwrap())).collect();
    let b = image_of(&Lexicon::parse(&once).unwrap());
    assert_eq!(by_word_search::counted(|| super::check_image(&b)), (Ok(()), 0));
    check_image(&b).unwrap();
    for n in [63u32, 64, 65, 128] {
        // The last reading holds a word of its own and then, as the last entry, the first reading's word again with a lower score.
        let text: String = (0..n - 1).map(|i| format!("s{i} {} -3\n", char::from_u32(0x4e00 + i).unwrap())).chain([format!("s{} 一 -9\n", n - 2)]).collect();
        let l = Lexicon::parse(&text).unwrap();
        let (good, last) = (image_of(&l), n as usize - 1);
        let p = l.core.to_parts();
        assert_eq!((p.main_ents, p.ents.len(), p.by_word.len()), (n as usize, n as usize, last), "premise");
        assert_eq!(by_word_search::counted(|| super::check_image(&good)), (Ok(()), 1));
        check_image(&good).unwrap();
        let bad = |f: &dyn Fn(&mut CoreParts)| {
            let mut p = l.core.to_parts();
            f(&mut p);
            check_image(&encode(p, &l.core.meta))
        };
        // A character of the pool that is no word: the pool's bytes after the last word do not matter to any entry but this one.
        assert_eq!(bad(&|p| { p.ents[last].off = p.words.len() as u32; p.words.push('鬱'); }), Err(E::ByWordMissing), "{n} entries, the last word missing");
        let one = (0..last).find(|&q| p.ents[q].off == 0).unwrap();
        assert_eq!(bad(&|p| p.ents[one].score = -9.5), Err(E::ByWordWinner), "{n} entries, the last one the better");
    }
}

/// 2,000 images of `repeated()` with two changes each to what the entries' check reads: every answer is that of the search of every entry, and both of
/// its kinds come up often. Changing bits at random almost never gets that far.
#[test]
fn entry_and_by_word_mutations_get_the_answer_of_the_search() {
    let good = image_of(&repeated());
    let t = Spots::of(&good);
    let (main, first_colloq) = (seg(&good, SEG_MAIN_ENTS).0, seg(&good, SEG_COLLOQ).0 + 8);
    let mut rng = Rng(0x5eed_1e8b_0003);
    let mut answers = Answers::default();
    for _ in 0..2000 {
        let mut b = good.clone();
        for _ in 0..2 {
            match rng.below(4) {
                0 => t.rename(&mut b, &mut rng),
                1 => t.reword(&mut b, &mut rng),
                2 => t.rescore(&mut b, &mut rng),
                _ => {
                    // The last main entry becomes the first colloquial one, or the other way round.
                    let n = if rng.below(2) == 0 { le64(&b, main) + 1 } else { le64(&b, main) - 1 };
                    put64(&mut b, main, n);
                    put32(&mut b, first_colloq, n as u32);
                }
            }
        }
        rehash(&mut b);
        answers.add(check_image(&b));
    }
    answers.enough("entry mutations", 50);
}

// ---- F: bits, extra words, variant rows, manual rows (24-27) ----

#[test]
fn bit_extra_variant_and_manual_cases() {
    use LexbinError as E;
    assert_eq!(parts_case(|p| p.overlay_bits.push(0)), Err(E::OverlayBits), "one word too many");
    assert_eq!(parts_case(|p| p.overlay_bits[0] |= 1 << 40), Err(E::OverlayBits), "a bit past the words");
    assert_eq!(parts_case(|p| p.overlay_extra = vec!["".into()].into()), Err(E::OverlayExtra), "an empty word");
    assert_eq!(parts_case(|p| p.overlay_extra = vec!["b".into(), "a".into()].into()), Err(E::OverlayExtra), "out of order");
    assert_eq!(parts_case(|p| p.overlay_extra = vec!["八".into()].into()), Err(E::OverlayExtra), "a word of by_word");
    assert_eq!(parts_case(|p| p.overlay_extra = (0..=MAX_OVERLAY_EXTRA).map(|i| format!("x{i:05}").into()).collect()), Err(E::OverlayExtra), "too many");
    parts_case(|p| p.overlay_extra = vec!["丁".into(), "乙".into()].into()).unwrap();
    let row = |r: &str, less: &str, more: &str| VariantRow { reading: vec![r.to_string()], less: less.into(), more: more.into() };
    let n = small().core.readings.n;
    assert_eq!(parts_case(|p| p.variants.push((n, row("ㄅㄚ", "吧", "八")))), Err(E::Variants), "a reading index past the readings");
    assert_eq!(parts_case(|p| p.variants[0].1.reading = vec!["ㄇㄚ".into()]), Err(E::Variants), "a reading that is not the index's");
    assert_eq!(parts_case(|p| p.variants[0].1.more = p.variants[0].1.less.clone()), Err(E::Variants), "less = more");
    assert_eq!(parts_case(|p| p.variants[0].1.less = "怕".into()), Err(E::Variants), "a word not under the reading");
    assert_eq!(parts_case(|p| { let v = p.variants[0].clone(); p.variants.push(v); }), Err(E::Variants), "a repeated (reading, less)");
    assert_eq!(parts_case(|p| { let r = ri(p, &["ㄅㄚ"]); p.variants.push((r, row("ㄅㄚ", "吧", "巴"))); }), Err(E::Variants), "a chain (巴 is a row's less)");
    assert_eq!(parts_case(|p| { let v = p.variants[0].clone(); p.variants = vec![v; MAX_VARIANTS + 1]; }), Err(E::Variants), "too many");
    assert_eq!(raw_case(|b| { let (o, l) = sg(SEG_VARIANTS); b[o + l - 1] = 0xff; }), Err(E::Variants), "not UTF-8");
    let m = |w: &str, r: &[&str]| (w.chars().collect::<Vec<char>>(), r.iter().map(|s| s.to_string()).collect::<Vec<String>>());
    assert_eq!(parts_case(|p| p.manual.words.push(m("叭叭", &["ㄅㄚ"]))), Err(E::Manual), "characters and syllables differ");
    assert_eq!(parts_case(|p| p.manual.words.push(m("叭", &["ㄅㄨ"]))), Err(E::Manual), "an unknown syllable");
    assert_eq!(parts_case(|p| p.manual.words.push(m("怕", &["ㄅㄚ"]))), Err(E::Manual), "no such entry");
    assert_eq!(parts_case(|p| p.manual.words = vec![m("叭", &["ㄅㄚ"]); MAX_MANUAL + 1]), Err(E::Manual), "too many");
    assert_eq!(raw_case(|b| { let (o, _) = sg(SEG_MANUAL); put32(b, o, 1 << 30); }), Err(E::Manual), "a length past the section");
    // The string caps hold while decoding, before a reading is split into syllables or a word into characters: a 1 MiB reading of '-' would
    // otherwise be a million strings.
    let dashes = |n: usize| vec![String::new(); n + 1];
    assert_eq!(decode_case(|p| p.manual.words.push((vec!['叭'], dashes(1 << 20)))), Err(E::Manual), "a 1 MiB manual reading");
    assert_eq!(decode_case(|p| p.manual.words.push((vec!['叭'], dashes(MAX_KEY_LEN)))), Err(E::Manual), "a manual reading of 65 syllables (65 bytes)");
    assert_eq!(decode_case(|p| p.manual.words.push((vec!['a'; MAX_KEY_LEN + 1], vec!["ㄅㄚ".into()]))), Err(E::Manual), "a manual word of 65 characters");
    assert_eq!(decode_case(|p| p.manual.words.push((vec!['叭'; 100], vec!["ㄅㄚ".into()]))), Err(E::Manual), "a manual word of 300 bytes");
    assert_eq!(decode_case(|p| p.variants[0].1.reading = dashes(1 << 20)), Err(E::Variants), "a 1 MiB variant reading");
    assert_eq!(decode_case(|p| p.variants[0].1.reading = dashes(MAX_KEY_LEN)), Err(E::Variants), "a variant reading of 65 syllables");
    assert_eq!(decode_case(|p| p.variants[0].1.less = "a".repeat(MAX_WORD_BYTES + 1)), Err(E::Variants), "a variant word past the cap");
    decode_case(|p| {
        p.manual.words.push((vec!['叭'; MAX_KEY_LEN], vec!["x".repeat(MAX_SYL_BYTES); MAX_KEY_LEN]));
        p.variants[0].1.more = "a".repeat(MAX_WORD_BYTES);
    })
    .unwrap();
}

/// docs/spec/lexicon-binary.md §4.3: text past a cap of the image (`manual`, `variants`, `overlay_extra`, the syllable names) builds no core:
/// an error, never a panic.
#[test]
fn text_past_a_cap_is_an_error() {
    use crate::Error;
    let cjk = |i: usize| char::from_u32(0x4e00 + i as u32).unwrap();
    let n = 4200;
    let base: String = (0..n).map(|i| format!("ㄅㄚ {} -3\n", cjk(i))).collect::<String>() + "ㄅㄚ 龘 -2\n";
    let manual: String = (0..n).map(|i| format!("ㄇㄚ\t{}\t-5\tmanual\n", cjk(i))).collect();
    assert_eq!(Lexicon::parse_layers(&base, &[(&manual, OverlayLayer::Overlay)], None).err(), Some(Error::LexiconCap(LexbinError::Manual)), "4,200 manual rows");
    let variants: String = (0..n).map(|i| format!("ㄅㄚ\t{}\t龘\tx\n", cjk(i))).collect();
    assert_eq!(Lexicon::parse_layers(&base, &[], Some(&VariantOrder::parse(&variants).unwrap())).err(), Some(Error::LexiconCap(LexbinError::Variants)), "4,200 variant rows");
    let extra: String = (0..n).map(|i| format!("ㄇㄚ\t{0}{0}\t-5\tcolloq\n", cjk(i))).collect();
    assert_eq!(Lexicon::parse_layers(&base, &[(&extra, OverlayLayer::Overlay)], None).err(), Some(Error::LexiconCap(LexbinError::OverlayExtra)), "4,200 overlay_extra words");
    let syls: String = (0..MAX_SYLS).map(|i| format!("x{i} 八 -3\n")).collect();
    assert_eq!(Lexicon::parse_layers(&(syls + "ㄅㄚ 八 -3\n"), &[], None).err(), Some(Error::LexiconCap(LexbinError::SylNames)), "MAX_SYLS + 1 syllable names");
}

// ---- mutations: whatever is accepted is safe to read ----

/// xorshift64*: fixed seeds, the same mutations every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Every lookup of the lexicon over an accepted core: each reading's entries with the colloquial rows on and off, membership, each word's
/// by_word answers, the colloquial ranges, the syllables and the manual set.
fn sweep(l: &Lexicon) {
    let _ = (l.syllables().len(), l.manual().len(), l.colloq_rows().len(), l.variant_rows().count());
    for r in 0..l.reading_count() {
        let k: Vec<String> = l.reading_syllables(r).iter().map(|s| s.to_string()).collect();
        for c in [false, true] {
            for (w, _) in l.entries_with(&k, c) {
                let _ = (l.has_with(&k, &w, c), l.has_word(&w), l.word_info(&w), l.is_overlay_only(&w), l.best_word_score(&w));
            }
        }
        let _ = l.colloq_range(&k);
    }
}

/// `sweep`, then what the engine builds over the core: the capped core, the capped lexicon and its prediction index, and a pack layer over it.
fn surface(l: &Lexicon, lm: &Lm) {
    sweep(l);
    let core = Arc::new(CappedCore::with_word_masks(l, &CapMask::new(l), lm, None));
    if let Some(c) = CappedLexicon::layered(Arc::new(l.core_view()), core.clone(), lm, None) {
        let _ = c.predict_index(lm);
        let _ = c.readings(lm).count();
    }
    if let Ok(layered) = l.with_layer("ㄅㄚ\t叭叭\t-1\tacg\nㄆㄧㄚ\t啪\t-5\tacg\nㄅㄚ-ㄇㄚ\t八馬\t-2\tacg\n") {
        sweep(&layered);
        if let Some(c) = CappedLexicon::layered(Arc::new(layered), core, lm, None) {
            let _ = c.predict_index(lm);
        }
    }
}

fn lm() -> Lm {
    Lm::load(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lm/bigram.sjlm")).expect("data/lm/bigram.sjlm")
}

/// 2,000 images of `small()` with one to three random bits changed (the hash recomputed): each is refused or reads safely.
#[test]
fn random_byte_mutations_are_refused_or_safe() {
    let base = image_of(&small());
    let mut rng = Rng(0x5eed_1e8b_0001);
    let (mut accepted, mut changed) = (0, 0);
    for _ in 0..2000 {
        let mut b = base.clone();
        for _ in 0..1 + rng.below(3) {
            let i = rng.below(b.len());
            b[i] ^= 1 << rng.below(8);
        }
        rehash(&mut b);
        let _ = check_image(&b);
        if let Ok(core) = parse(CoreBytes::Owned(b.clone().into_boxed_slice().into())) {
            accepted += 1;
            changed += (b != base) as usize;
            assert_eq!(encode(core.to_parts(), &core.meta), b, "an accepted image round trips");
            sweep(&Lexicon::over(Arc::new(core)));
        }
    }
    println!("lexbin random mutations: 2000 tried, {accepted} accepted, {changed} of them changed");
}

/// Structure-aware mutations: a count, an offset, a reading start, a key length or a by_word entry set to a value near a boundary; every
/// accepted image round trips and the whole query surface runs over it (the capped core, the prediction index, a pack layer).
#[test]
fn structured_mutations_are_refused_or_safe() {
    let lm = lm();
    let base = image_of(&small());
    let mut rng = Rng(0x5eed_1e8b_0002);
    // The entries' third field is the low half of the score's bits.
    let fields: [(usize, usize, usize); 6] = [(SEG_READINGS, 12, 3), (SEG_COLLOQ, 12, 3), (SEG_ENTS, 16, 3), (SEG_BY_WORD, 4, 1), (SEG_KEY_POOL, 4, 1), (SEG_MAIN_ENTS, 8, 1)];
    let (mut accepted, mut changed) = (0, 0);
    for _ in 0..600 {
        let mut b = base.clone();
        let (s, size, nfield) = fields[rng.below(fields.len())];
        let (off, len) = seg(&b, s);
        let n = len / size;
        let at = off + rng.below(n) * size + rng.below(nfield) * 4;
        let cur = le32(&b, at);
        // Every mutant changes a byte: a value equal to the current one is drawn again.
        let mut v = cur;
        while v == cur {
            v = [0, 1, 2, cur.wrapping_sub(1), cur.wrapping_add(1), n as u32, n as u32 + 1, rng.below(64) as u32, u32::MAX][rng.below(9)];
        }
        put32(&mut b, at, v);
        rehash(&mut b);
        let _ = check_image(&b);
        if let Ok(core) = parse(CoreBytes::Owned(b.clone().into_boxed_slice().into())) {
            accepted += 1;
            changed += (b != base) as usize;
            assert_eq!(encode(core.to_parts(), &core.meta), b, "an accepted image round trips");
            surface(&Lexicon::over(Arc::new(core)), &lm);
        }
    }
    assert!(changed == accepted && accepted > 0, "every accepted mutant changed a byte, and some are accepted");
    println!("lexbin structured mutations: 600 tried, {accepted} accepted, {changed} of them changed");
}

// ---- files: the source and settings checks, the atomic write ----

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("shanjie-lexbin-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A data directory with the small lexicon's text files (and an empty rerank-protect list, which the loader reads).
fn small_dir(name: &str) -> std::path::PathBuf {
    let d = scratch(name);
    for (f, t) in [("bopomola-data.txt", BASE), ("overlay-add.tsv", OVERLAY), ("sandhi-add.tsv", "ㄅㄚ\t捌\t-6\t0\n"), ("names-add.tsv", "ㄉㄚ\t達\t-6\t0\n"), ("variant-order.tsv", VARIANTS), ("rerank-protect.tsv", "")] {
        std::fs::write(d.join(f), t).unwrap();
    }
    d
}

#[test]
fn a_stale_file_or_other_settings_are_refused() {
    let d = small_dir("stale");
    let image = build_image(&d).unwrap();
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    write_atomic(&bin, &image).unwrap();
    let delta = crate::tone3::neutral_delta();
    assert!(open(&bin, &d, true, delta, true).unwrap().is_mapped());
    assert_eq!(open(&bin, &d, false, delta, false).err(), Some(LexbinError::Settings), "--no-names");
    assert_eq!(open(&bin, &d, true, delta + 1.0, false).err(), Some(LexbinError::Settings), "another neutral delta");
    // The engine's loader maps the file in the data directory, and refuses it when a source file's size changed (never the text route instead).
    assert_eq!(crate::engine::load_lexicon_packs_detailed(&d, None).unwrap().0.core_source(), "mmap");
    std::fs::write(d.join("sandhi-add.tsv"), "ㄅㄚ\t捌\t-6\t0\nㄅㄚ\t扒\t-7\t0\n").unwrap();
    assert_eq!(open(&bin, &d, true, delta, false).err(), Some(LexbinError::Stale("sandhi-add.tsv")));
    assert!(crate::engine::load_lexicon_packs_detailed(&d, None).is_err(), "a stale file fails the load");
    // The same size, other bytes: only the evaluation CLI's hash check sees it.
    std::fs::write(d.join("sandhi-add.tsv"), "ㄅㄚ\t捌\t-7\t0\n").unwrap();
    assert!(open(&bin, &d, true, delta, false).is_ok(), "premise: the sizes match");
    assert_eq!(open(&bin, &d, true, delta, true).err(), Some(LexbinError::SourceHash("sandhi-add.tsv")));
    // Without the file the text route; a dangling link of that name is a file that cannot be opened, not a missing one.
    std::fs::remove_file(&bin).unwrap();
    assert_eq!(crate::engine::load_lexicon_packs_detailed(&d, None).unwrap().0.core_source(), "text");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(d.join("no-such.sjlx"), &bin).unwrap();
        assert!(crate::engine::load_lexicon_packs_detailed(&d, None).is_err(), "a dangling lexicon-core.sjlx link fails the load");
        std::fs::remove_file(&bin).unwrap();
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// `write_atomic` renames a new file over the target (a new inode), so a mapping of the old file keeps reading the old bytes.
#[cfg(unix)]
#[test]
fn the_build_replaces_the_file_by_rename() {
    use std::os::unix::fs::MetadataExt;
    let d = small_dir("atomic");
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    let image = build_image(&d).unwrap();
    write_atomic(&bin, &image).unwrap();
    let ino = std::fs::metadata(&bin).unwrap().ino();
    let old = open(&bin, &d, true, crate::tone3::neutral_delta(), false).unwrap();
    write_atomic(&bin, &image).unwrap();
    assert_ne!(std::fs::metadata(&bin).unwrap().ino(), ino, "a new inode");
    assert_eq!(old.image(), &image[..], "the old mapping still reads its bytes");
    assert_eq!(std::fs::read(&bin).unwrap(), image);
    assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".tmp")), "no temporary file left");
    // A file already at the temporary name is not this write's: the write fails and leaves it alone.
    let tmp = d.join(format!(".{}.tmp{}", crate::engine::LEXICON_BIN_FILE, std::process::id()));
    std::fs::write(&tmp, b"someone else's").unwrap();
    assert!(write_atomic(&bin, &image).is_err());
    assert_eq!(std::fs::read(&tmp).unwrap(), b"someone else's", "the other file is kept");
    std::fs::remove_file(&tmp).unwrap();
    // `write_atomic_checked`: a failing check leaves the pre-existing target's inode and bytes unchanged and leaves no `.tmp*` file behind.
    let old_bytes = b"preexisting-target-bytes".to_vec();
    std::fs::write(&bin, &old_bytes).unwrap();
    let old_ino = std::fs::metadata(&bin).unwrap().ino();
    let err = write_atomic_checked(&bin, &image, |_| Err("post-write check failed".into())).unwrap_err();
    assert_eq!(err, "post-write check failed");
    assert_eq!(std::fs::metadata(&bin).unwrap().ino(), old_ino, "existing target inode unchanged");
    assert_eq!(std::fs::read(&bin).unwrap(), old_bytes, "existing target bytes unchanged");
    assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".tmp")), "no temporary file left after failed check");
    // Item 12: `write_atomic` and `write_atomic_checked` errors never include parent directory paths.
    let parent_marker = "shanjie-parent-marker-atomic";
    let missing_dir = d.join(parent_marker).join("sub");
    let err_w = write_atomic(&missing_dir.join("out.sjlx"), &image).unwrap_err();
    assert!(err_w.contains("out.sjlx") && !err_w.contains(parent_marker) && !err_w.contains(std::path::MAIN_SEPARATOR), "{err_w}");
    std::fs::remove_dir_all(&d).unwrap();
}

// ---- the shipped data ----

fn shipped() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lexicon")
}

/// docs/spec/lexicon-binary.md §8: the shipped core built from the text and mapped from its image are the same, field by field (the scores bit
/// for bit); the image passes every check, round trips, and is built the same twice; the text core passes the same `validate`.
#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped lexicon three times: the release core job and make test-rust run it")]
fn the_shipped_core_mapped_equals_the_core_built_from_the_text() {
    let dir = shipped();
    let text = crate::engine::load_lexicon_core_text(&dir, true).unwrap();
    text.core.validate().unwrap();
    let image = build_image(&dir).unwrap();
    assert_eq!(image, build_image(&dir).unwrap(), "two builds, the same bytes");
    println!("lexbin: the shipped image is {} bytes", image.len());
    let names = ["syl_names", "colloq_syl_names", "key_pool", "readings", "ents", "words", "by_word", "manual", "variants", "colloq", "main_ents", "overlay_bits", "overlay_extra", "digit_meta", "digit_arena", "digit_d", "digit_w", "digit_q", "digit_p_outer", "digit_p_inner", "digit_c"];
    for (name, (off, len)) in names.iter().zip(container(&image).unwrap()) {
        println!("lexbin: section {name} at {off}, {len} bytes");
    }
    assert!((image.len() as u64) * 2 <= MAX_FILE, "the cap stays at least twice the shipped file");
    let d = scratch("shipped");
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    write_atomic(&bin, &image).unwrap();
    let mapped = Arc::new(open(&bin, &dir, true, crate::tone3::neutral_delta(), true).unwrap());
    assert!(mapped.is_mapped());
    assert_eq!(encode(mapped.to_parts(), &mapped.meta), image, "serialize(parse(f)) == f");
    let (a, b) = (text.core.to_parts(), mapped.to_parts());
    assert_eq!(a.syl_names, b.syl_names);
    assert_eq!(a.syl_ids, b.syl_ids);
    assert_eq!(a.colloq_syls, b.colloq_syls);
    assert_eq!(a.key_pool, b.key_pool);
    assert_eq!(a.readings, b.readings);
    assert_eq!(a.colloq, b.colloq);
    assert_eq!(a.ents.iter().map(|e| (e.off, e.len, e.score.to_bits())).collect::<Vec<_>>(), b.ents.iter().map(|e| (e.off, e.len, e.score.to_bits())).collect::<Vec<_>>());
    assert_eq!(a.words, b.words);
    assert_eq!(a.by_word, b.by_word);
    assert_eq!(a.manual, b.manual);
    assert_eq!(a.variants, b.variants);
    assert_eq!((a.main_ents, a.max_len, a.base_pool), (b.main_ents, b.max_len, b.base_pool));
    assert_eq!(a.overlay_bits, b.overlay_bits);
    assert_eq!(a.overlay_extra, b.overlay_extra);
    // The text core's own image holds no digit table (the engine reads digits.tsv itself on the text route): it ends where the file's digit sections start.
    let first_digit = container(&image).unwrap()[SEG_DIGITS].0;
    assert_eq!(text.core.image()[HEADER_LEN..], image[HEADER_LEN..first_digit], "the lexicon tables' bytes are the same");
    // The digit table: built from the text, written into the file and read back mapped, it is the same element by element (each key as the
    // string its span gives, each count by value, the sum of the C counts), and the same bytes section by section.
    let from_text = crate::digits::DigitTable::parse(&std::fs::read_to_string(dir.join(DIGITS_FILE)).unwrap()).unwrap();
    let from_file = crate::digits::DigitTable::of_core(mapped.clone()).unwrap();
    assert_eq!((from_text.source(), from_file.source()), ("text", "mmap"));
    from_text.same_as(&from_file).unwrap();
    assert_eq!(from_text.sections(), from_file.sections(), "the digit sections' bytes");
    assert_eq!((mapped.meta.src_present, mapped.meta.sources[5].0), (1, std::fs::metadata(dir.join(DIGITS_FILE)).unwrap().len()));
    println!("lexbin: the digit table is {} bytes in the file", from_file.sections().iter().map(|s| s.len()).sum::<usize>());
    // Speed first (docs/spec/c-abi.md §5.6): the same checks on the mapping it then keeps; the same image, tables and digit table.
    let kept = Arc::new(super::open(&bin, &dir, true, crate::tone3::neutral_delta(), true, crate::engine::AssetMode::SpeedFirst).unwrap());
    assert!(kept.is_mapped() && !kept.is_block_cached(), "speed first keeps the file mapped, not block-cached");
    assert!(mapped.is_block_cached(), "memory first reads through BlockFile");
    assert_eq!(encode(kept.to_parts(), &kept.meta), image, "speed first: serialize(parse(f)) == f");
    assert_eq!(&*kept.image(), &*mapped.image(), "the two modes read the same image");
    crate::digits::DigitTable::of_core(kept.clone()).unwrap().same_as(&from_file).unwrap();
    drop((from_file, mapped, kept));
    std::fs::remove_dir_all(&d).unwrap();
}

/// The image of the shipped data, built once for the tests that change or count over it.
fn shipped_image() -> &'static [u8] {
    static IMAGE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    IMAGE.get_or_init(|| build_image(&shipped()).unwrap())
}

/// Over the shipped data only the entries `by_word` does not name are searched for; the reference searches for every one.
#[test]
#[cfg_attr(debug_assertions, ignore = "builds the shipped lexicon: the release core job and make test-rust run it")]
fn the_shipped_entries_by_word_names_are_not_searched_for() {
    let b = shipped_image();
    let (main, words) = (le64(b, seg(b, SEG_MAIN_ENTS).0) as usize, seg(b, SEG_BY_WORD).1 / 4);
    let new = by_word_search::counted(|| super::check_image(b));
    let old = by_word_search::counted(|| by_word_search::on_search(|| super::check_image(b)));
    println!("lexbin: {main} main entries, {words} words, {} searched for", new.1);
    assert_eq!(new, (Ok(()), main - words));
    assert_eq!(old, (Ok(()), main));
}

/// 200 changes to the shipped data's entries of words with more than one: the answers of the search of every entry.
#[test]
#[cfg_attr(debug_assertions, ignore = "checks the shipped lexicon 400 times: the release core job and make test-rust run it")]
fn shipped_entry_mutations_get_the_answer_of_the_search() {
    let mut b = shipped_image().to_vec();
    let t = Spots::of(&b);
    let mut rng = Rng(0x5eed_1e8b_0004);
    let mut answers = Answers::default();
    for i in 0..200 {
        match i % 5 {
            0 => t.rename(&mut b, &mut rng),
            1 => t.rescore(&mut b, &mut rng),
            _ => t.reword(&mut b, &mut rng),
        }
        rehash(&mut b);
        answers.add(check_image(&b));
        b.copy_from_slice(shipped_image());
    }
    answers.enough("shipped entry mutations", 20);
}

// ---- G: the digit table (28-38) and the optional source ----

/// A small count table: two `D` rows, four `W` rows (one ASCII key), two `Q` rows, two `P` runs of two rows each, three `C` rows.
const DIGITS: &str = "T\t1000\nN\t100\nS\t5\nL\t1\t40\nL\t2\t30\nL\t10+\t5\nC\t0\t10\nC\t1\t20\nC\t.\t3\nD\t我\t3\t10\nD\t的\t1\t50\nW\tkg\t2\nW\t元\t8\nW\t個\t5\nW\t年\t7\nQ\t我\t9\nQ\t有\t4\nP\t我\t年\t2\nP\t我\t元\t1\nP\t有\t個\t3\nP\t有\t歲\t1\n";

/// The digit sections in the order of the file.
const D_META: usize = 0;
const D_ARENA: usize = 1;
const D_D: usize = 2;
const D_W: usize = 3;
const D_Q: usize = 4;
const D_P_OUTER: usize = 5;
const D_P_INNER: usize = 6;
const D_C: usize = 7;

/// A header for an image that holds `digits.tsv`'s table: the source marked present, with a size and a hash.
fn digit_meta() -> Meta {
    let mut meta = small().core.meta.clone();
    meta.src_present = 1;
    meta.sources[5] = (DIGITS.len() as u64, crate::eval::sha256(DIGITS.as_bytes()));
    meta
}

/// The image of `small()` with the table of `DIGITS` in it, the table's sections changed by `f` first (the hash is the encoder's).
fn digit_image(f: impl FnOnce(&mut [Vec<u8>; 8])) -> Vec<u8> {
    let mut p = small().core.to_parts();
    p.digits = crate::digits::DigitTable::parse(DIGITS).unwrap().sections().map(|s| s.into_owned());
    f(&mut p.digits);
    encode(p, &digit_meta())
}

fn digit_case(f: impl FnOnce(&mut [Vec<u8>; 8])) -> Result<(), LexbinError> {
    check_image(&digit_image(f))
}

/// The table an accepted image holds (`None`: no table).
fn digit_table_of(b: Vec<u8>) -> Option<crate::digits::DigitTable> {
    crate::digits::DigitTable::of_core(Arc::new(parse(CoreBytes::Owned(b.into_boxed_slice().into())).unwrap()))
}

fn swap_rows(s: &mut [u8], size: usize, a: usize, b: usize) {
    let (x, y) = (s[a * size..(a + 1) * size].to_vec(), s[b * size..(b + 1) * size].to_vec());
    s[a * size..(a + 1) * size].copy_from_slice(&y);
    s[b * size..(b + 1) * size].copy_from_slice(&x);
}

/// The digit sections round trip, and the table read from an image is the table of the text, element by element.
#[test]
fn a_digit_table_round_trips_through_the_image() {
    let b = digit_image(|_| {});
    let core = parse(CoreBytes::Owned(b.clone().into_boxed_slice().into())).unwrap();
    assert_eq!(encode(core.to_parts(), &core.meta), b, "serialize(parse(f)) == f");
    assert_eq!((core.meta.src_present, core.meta.sources[5].0), (1, DIGITS.len() as u64));
    let (text, image) = (crate::digits::DigitTable::parse(DIGITS).unwrap(), crate::digits::DigitTable::of_core(Arc::new(core)).unwrap());
    text.same_as(&image).unwrap();
    assert_eq!(text.sections(), image.sections(), "the sections' bytes");
    assert_eq!((text.source(), image.source()), ("text", "text"), "an image in memory is not a mapped file");
    // The image without a table: every digit section empty, the source marked absent, and no table read from it.
    let none = image_of(&small());
    assert!((SEG_DIGITS..NSEG).all(|i| seg(&none, i).1 == 0) && le64(&none, SRC_PRESENT_AT) == 0);
    assert!(digit_table_of(none).is_none());
}

#[test]
fn digit_table_cases() {
    use LexbinError as E;
    digit_case(|_| {}).unwrap();
    // 29: present or not.
    assert_eq!(digit_case(|d| d[D_META].clear()), Err(E::DigitPresence), "no meta, the other sections not empty");
    assert_eq!(digit_case(|d| d[D_META].truncate(5 * 8)), Err(E::DigitPresence), "a meta section of 5 values");
    assert_eq!(digit_case(|d| d[D_META].extend_from_slice(&[0; 8])), Err(E::DigitPresence), "a meta section of 14 values");
    // The table is there and the header says `digits.tsv` was not.
    let mut p = small().core.to_parts();
    p.digits = crate::digits::DigitTable::parse(DIGITS).unwrap().sections().map(|s| s.into_owned());
    assert_eq!(check_image(&encode(p, &small().core.meta)), Err(E::DigitPresence), "a table in a file whose digits.tsv is marked absent");
    // 30, 31: the arena and the keys' spans. Row 0 of `d` is 我 (3 bytes at offset 0).
    assert_eq!(digit_case(|d| d[D_ARENA][0] = 0xff), Err(E::DigitArena), "the arena is not UTF-8");
    assert_eq!(digit_case(|d| { let n = d[D_ARENA].len() as u32; put32(&mut d[D_D], 0, n); }), Err(E::DigitSpan), "a key past the arena");
    assert_eq!(digit_case(|d| put32(&mut d[D_D], 0, u32::MAX)), Err(E::DigitSpan), "a key past the arena (u32 overflow)");
    assert_eq!(digit_case(|d| put32(&mut d[D_D], 0, 1)), Err(E::DigitSpan), "a key that starts inside a character");
    assert_eq!(digit_case(|d| put32(&mut d[D_D], 4, 2)), Err(E::DigitSpan), "a key that ends inside a character");
    // 我 widened to 我的: inside the arena and on boundaries, but the keys now add up to 3 bytes more than the arena holds.
    assert_eq!(digit_case(|d| put32(&mut d[D_D], 4, 6)), Err(E::DigitSpan), "keys longer in total than the arena");
    assert_eq!(
        digit_case(|d| {
            let at = d[D_ARENA].len() as u32;
            d[D_ARENA].extend(std::iter::repeat_n(b'a', 70_000));
            put32(&mut d[D_D], 0, at);
            put32(&mut d[D_D], 4, u16::MAX as u32 + 1);
        }),
        Err(E::DigitSpan),
        "a key of 65,536 bytes"
    );
    // 32: a key or a `C` character the text cannot hold. `kg` is the first `W` key.
    let kg = |d: &[Vec<u8>; 8]| le32(&d[D_W], 0) as usize;
    assert_eq!(digit_case(|d| { let at = kg(d); d[D_ARENA][at] = b'\t'; }), Err(E::DigitKey), "a tab in a key");
    assert_eq!(digit_case(|d| { let at = kg(d); d[D_ARENA][at + 1] = b'\n'; }), Err(E::DigitKey), "a line feed in a key");
    assert_eq!(digit_case(|d| put32(&mut d[D_C], 0, '\t' as u32)), Err(E::DigitKey), "a tab as a C character");
    // 33: the keyed sections ascend strictly.
    assert_eq!(digit_case(|d| swap_rows(&mut d[D_D], 24, 0, 1)), Err(E::DigitOrder), "d out of order");
    assert_eq!(digit_case(|d| swap_rows(&mut d[D_W], 16, 1, 2)), Err(E::DigitOrder), "w out of order");
    assert_eq!(digit_case(|d| { let r = d[D_W][16..32].to_vec(); d[D_W][32..48].copy_from_slice(&r); }), Err(E::DigitOrder), "a w key twice");
    assert_eq!(digit_case(|d| swap_rows(&mut d[D_Q], 16, 0, 1)), Err(E::DigitOrder), "q out of order");
    assert_eq!(digit_case(|d| { let k = d[D_P_OUTER][..8].to_vec(); d[D_P_OUTER][16..24].copy_from_slice(&k); }), Err(E::DigitOrder), "a p_outer key twice");
    // 34: the runs tile p_inner (run 0 is rows 0..2, run 1 rows 2..4).
    assert_eq!(digit_case(|d| put32(&mut d[D_P_OUTER], 16 + 8, 1)), Err(E::DigitRuns), "two runs that overlap");
    assert_eq!(digit_case(|d| put32(&mut d[D_P_OUTER], 16 + 8, 3)), Err(E::DigitRuns), "a gap between two runs");
    assert_eq!(digit_case(|d| put32(&mut d[D_P_OUTER], 8, 1)), Err(E::DigitRuns), "the first run does not start at 0");
    assert_eq!(digit_case(|d| put32(&mut d[D_P_OUTER], 12, 0)), Err(E::DigitRuns), "an empty run");
    assert_eq!(digit_case(|d| put32(&mut d[D_P_OUTER], 16 + 12, u32::MAX)), Err(E::DigitRuns), "start + length past 32 bits");
    assert_eq!(digit_case(|d| put32(&mut d[D_P_OUTER], 16 + 12, 1)), Err(E::DigitRuns), "rows of p_inner in no run");
    assert_eq!(digit_case(|d| d[D_P_OUTER].clear()), Err(E::DigitRuns), "p_inner with no p_outer");
    // 35: a run ascends by w.
    assert_eq!(digit_case(|d| swap_rows(&mut d[D_P_INNER], 16, 2, 3)), Err(E::DigitRunOrder), "a run out of order");
    // 36: the C characters.
    assert_eq!(digit_case(|d| put32(&mut d[D_C], 2 * 12, 0xD800)), Err(E::DigitChar), "a surrogate");
    assert_eq!(digit_case(|d| put32(&mut d[D_C], 2 * 12, 0x11_0000)), Err(E::DigitChar), "past U+10FFFF");
    assert_eq!(digit_case(|d| swap_rows(&mut d[D_C], 12, 0, 1)), Err(E::DigitChar), "C out of order");
    // 37: the counts.
    assert_eq!(digit_case(|d| put64(&mut d[D_META], 0, 0)), Err(E::DigitCounts), "t is 0");
    assert_eq!(digit_case(|d| put64(&mut d[D_META], 8, 0)), Err(E::DigitCounts), "nd is 0");
    assert_eq!(digit_case(|d| put64(&mut d[D_META], 16, 1)), Err(E::DigitCounts), "an L count for a length of 0");
    assert_eq!(digit_case(|d| d[D_C].clear()), Err(E::DigitCounts), "no C row");
    assert_eq!(digit_case(|d| (0..3).for_each(|i| put64(&mut d[D_C], i * 12 + 4, 0))), Err(E::DigitCounts), "every C count 0");
    // 38: the sums that the lookups add.
    assert_eq!(digit_case(|d| put64(&mut d[D_W], 8, u64::MAX)), Err(E::DigitOverflow), "the W counts overflow");
    assert_eq!(digit_case(|d| put64(&mut d[D_META], 16 + 8, u64::MAX)), Err(E::DigitOverflow), "the L counts overflow");
    assert_eq!(digit_case(|d| put64(&mut d[D_C], 4, u64::MAX)), Err(E::DigitOverflow), "the C counts overflow");
    assert_eq!(digit_case(|d| put64(&mut d[D_P_INNER], 8, u64::MAX)), Err(E::DigitOverflow), "the P counts overflow");
    digit_case(|d| put64(&mut d[D_Q], 8, u64::MAX)).unwrap();
    // 28: the optional-source bits and an absent source's fields, in the header.
    let raw = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = image_of(&small());
        f(&mut b);
        rehash(&mut b);
        check_image(&b)
    };
    assert_eq!(raw(&|b| put64(b, SRC_PRESENT_AT, 2)), Err(E::SrcPresent), "a bit this version does not use");
    assert_eq!(raw(&|b| put64(b, SRC_PRESENT_AT, 1 << 63)), Err(E::SrcPresent), "the top bit");
    assert_eq!(raw(&|b| put64(b, SOURCES_AT + 5 * 40, 1)), Err(E::SrcPresent), "digits.tsv marked absent, with a size");
    assert_eq!(raw(&|b| b[SOURCES_AT + 5 * 40 + 39] = 1), Err(E::SrcPresent), "digits.tsv marked absent, with a hash");
    // Present with no table is what a digits.tsv that does not parse builds: accepted.
    raw(&|b| put64(b, SRC_PRESENT_AT, 1)).unwrap();
    // A length that is no whole number of elements is the container's (3).
    assert_eq!(digit_case(|d| d[D_C].push(0)), Err(E::Layout));
}

/// The fixed queries on an accepted table, with the digits layer's own reads of it: `p_len`, `DigitSums::build`, and a `decide` with a digit
/// already sent (the digit context: `Scorer::counts` over a `P` run, then `choose`).
fn digit_queries(t: &crate::digits::DigitTable, lm: &Lm, capped: &CappedLexicon) {
    use crate::digits::{DigitSums, Scorer};
    let ctxs = ["我", "有", "的", "", "kg", "\u{1}"];
    for m in 0..=12 {
        let _ = (t.p_len(m, false), t.p_len(m, true));
    }
    for c in ['0', '1', '.', '\t', '我'] {
        let _ = t.p_ch(c);
    }
    for v in ctxs {
        let _ = (t.p_d_given(v), t.successors(v).count());
        for w in ["年", "元", "個", "歲", "kg", ""] {
            let _ = (t.p_w_given_vd(w, v, 0.01), t.is_successor(v, w));
        }
    }
    let idx = capped.predict_index(lm);
    let (legal, words) = (capped.legal(), idx.digit_words_shared(&t.all_words()));
    let sums = DigitSums::build(t, idx, &words);
    let sc = Scorer { table: t, lm, idx, legal: &legal, sums: &sums, starts: None, cfg: lm.scoring(crate::lm::Profile::Chat), scratch: Default::default() };
    // `1` is the key of ㄅ and `8` of ㄚ: after a digit sent, the buffer reads as more digits or as the start of ㄅㄚ.
    for c in ctxs {
        for (buf, extra, closing) in [(&['1'][..], None, false), (&['1', '8'][..], None, false), (&['1', '8'][..], Some(' '), true), (&['1'][..], Some(' '), true)] {
            let d = sc.decide(c, &['2'], buf, extra, Some(1), closing, true, Some((crate::digits::RHO, crate::digits::RHO_SYM, crate::digits::RHO_RUN)), None, false);
            assert!(d.pick.is_some() || d.splits.is_empty());
        }
    }
}

/// 2,000 images with one to three random bits changed in the digit sections or the header fields about them (the hash recomputed): each is
/// refused, or holds a table the fixed queries run on. Every image is handled on another thread and this one waits at most 5 s for it: a loop
/// that does not end, or a panic, fails the test. (Debug builds run this with overflow checks on.)
#[test]
fn digit_mutations_are_refused_or_safe_within_the_time_limit() {
    let (tx, rx) = std::sync::mpsc::channel::<(bool, bool)>();
    let worker = std::thread::spawn(move || {
        let lm = lm();
        let l = small();
        let capped = CappedLexicon::layered(Arc::new(l.core_view()), Arc::new(CappedCore::with_word_masks(&l, &CapMask::new(&l), &lm, None)), &lm, None).unwrap();
        let base = digit_image(|_| {});
        let first = seg(&base, SEG_DIGITS).0;
        // Where a mutation lands: the digit sections' bytes, their entries of the section table, the optional-source bits, the sixth source.
        let spots: Vec<usize> = (first..base.len()).chain(SEGS_AT + SEG_DIGITS * 16..HASH_AT).chain(SRC_PRESENT_AT..SRC_PRESENT_AT + 8).chain(SOURCES_AT + 5 * 40..SOURCES_AT + 6 * 40).collect();
        let mut rng = Rng(0x5eed_d161_0003);
        for _ in 0..2000 {
            let mut b = base.clone();
            for _ in 0..1 + rng.below(3) {
                b[spots[rng.below(spots.len())]] ^= 1 << rng.below(8);
            }
            rehash(&mut b);
            let _ = check_image(&b);
            let changed = b != base;
            let accepted = match parse(CoreBytes::Owned(b.clone().into_boxed_slice().into())) {
                Ok(core) => {
                    assert_eq!(encode(core.to_parts(), &core.meta), b, "an accepted image round trips");
                    let has_digits = core.digits[0].1 > 0;
                    let table = crate::digits::DigitTable::of_core(Arc::new(core));
                    if has_digits {
                        let t = table.expect("accepted image with non-empty digit_meta must yield a DigitTable");
                        digit_queries(&t, &lm, &capped);
                    } else {
                        assert!(table.is_none());
                    }
                    true
                }
                Err(_) => false,
            };
            if tx.send((accepted, changed)).is_err() {
                return;
            }
        }
    });
    let (mut accepted, mut changed) = (0, 0);
    for i in 0..2000 {
        // The first answer also covers loading the model.
        let wait = std::time::Duration::from_secs(if i == 0 { 120 } else { 5 });
        let (a, c) = rx.recv_timeout(wait).unwrap_or_else(|e| panic!("mutation {i}: no answer within {wait:?} ({e:?}: a loop that does not end, or a panic)"));
        accepted += a as usize;
        changed += (a && c) as usize;
    }
    worker.join().unwrap();
    println!("lexbin digit mutations: 2000 tried, {accepted} accepted, {changed} of them changed");
    assert!(accepted > 0 && changed > 0 && accepted < 2000, "some mutants are accepted (a count, a key's bytes), most are refused");
}

/// A data folder for an engine: `small_dir` with an empty demotion table, and `digits.tsv` when `digits` is given.
fn engine_dir(name: &str, digits: Option<&str>) -> std::path::PathBuf {
    let d = small_dir(name);
    std::fs::write(d.join("demote.tsv"), "").unwrap();
    if let Some(t) = digits {
        std::fs::write(d.join(DIGITS_FILE), t).unwrap();
    }
    d
}

/// The optional source (docs/spec/lexicon-binary.md §5): a folder without `digits.tsv` builds a file without a table and the engine runs
/// with the digit feature off, as it does on the text route; a `digits.tsv` that appears or disappears after the build makes the file stale;
/// one that does not parse builds a file without a table; and with the table in the file the engine reads it from there.
#[test]
fn the_digit_table_is_an_optional_source() {
    use crate::engine::{Engine, Layout};
    let delta = crate::tone3::neutral_delta();
    let sources = |d: &std::path::Path| {
        let e = Engine::new(d, Layout::Standard).unwrap();
        (e.lexicon_source(), e.digits_source())
    };
    // No digits.tsv at build or at load.
    let d = engine_dir("opt-none", None);
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    assert_eq!(sources(&d), ("text", "none"), "the text route without the file");
    let image = build_image(&d).unwrap();
    assert_eq!(image, build_image(&d).unwrap(), "two builds, the same bytes");
    write_atomic(&bin, &image).unwrap();
    let core = open(&bin, &d, true, delta, true).unwrap();
    assert_eq!((core.meta.src_present, core.meta.sources[5]), (0, (0, [0; 32])));
    drop(core);
    assert_eq!(sources(&d), ("mmap", "none"), "the lexicon loads, the digit feature is off");
    // Absent at build, there at load: stale (never the text of the new file).
    std::fs::write(d.join(DIGITS_FILE), DIGITS).unwrap();
    assert_eq!(open(&bin, &d, true, delta, false).err(), Some(LexbinError::Stale(DIGITS_FILE)));
    assert!(Engine::new(&d, Layout::Standard).is_err(), "a stale file fails the load");
    // There at build: the table is the file's, digits.tsv is not read again.
    let image = build_image(&d).unwrap();
    assert_eq!(image, build_image(&d).unwrap(), "two builds, the same bytes");
    write_atomic(&bin, &image).unwrap();
    assert_eq!(sources(&d), ("mmap", "mmap"));
    let mapped = Arc::new(open(&bin, &d, true, delta, true).unwrap());
    assert_eq!((mapped.meta.src_present, mapped.meta.sources[5].0), (1, DIGITS.len() as u64));
    let table = crate::digits::DigitTable::of_core(mapped.clone()).unwrap();
    crate::digits::DigitTable::parse(DIGITS).unwrap().same_as(&table).unwrap();
    assert_eq!(table.source(), "mmap");
    drop((table, mapped));
    // The same size, other bytes: only the hash check sees it.
    let other = DIGITS.replace("W\t元\t8", "W\t元\t9");
    assert_eq!(other.len(), DIGITS.len());
    std::fs::write(d.join(DIGITS_FILE), &other).unwrap();
    assert!(open(&bin, &d, true, delta, false).is_ok(), "premise: the sizes match");
    assert_eq!(open(&bin, &d, true, delta, true).err(), Some(LexbinError::SourceHash(DIGITS_FILE)));
    // Another size: stale.
    std::fs::write(d.join(DIGITS_FILE), format!("{DIGITS}W\t月\t1\n")).unwrap();
    assert_eq!(open(&bin, &d, true, delta, false).err(), Some(LexbinError::Stale(DIGITS_FILE)));
    // There at build, gone at load: stale.
    std::fs::remove_file(d.join(DIGITS_FILE)).unwrap();
    assert_eq!(open(&bin, &d, true, delta, false).err(), Some(LexbinError::Stale(DIGITS_FILE)));
    assert!(Engine::new(&d, Layout::Standard).is_err());
    std::fs::remove_dir_all(&d).unwrap();
    // A digits.tsv that does not parse (and one that is not UTF-8): recorded as there, no table, the lexicon as ever, the feature off as on the text route.
    for (name, bad) in [("opt-bad", &b"T\t0\nnot a table\n"[..]), ("opt-utf8", &b"T\t1\nN\t1\nC\t\xff\t1\n"[..])] {
        let d = engine_dir(name, None);
        std::fs::write(d.join(DIGITS_FILE), bad).unwrap();
        assert_eq!(sources(&d), ("text", "none"));
        let bin = d.join(crate::engine::LEXICON_BIN_FILE);
        write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
        let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
        assert_eq!((core.meta.src_present, core.meta.sources[5].0), (1, bad.len() as u64));
        assert!(crate::digits::DigitTable::of_core(core).is_none());
        assert_eq!(sources(&d), ("mmap", "none"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn build_image_and_open_refuse_non_regular_sources_without_blocking() {
    let delta = crate::tone3::neutral_delta();
    for kind in ["fifo", "dir"] {
        for file in ["bopomola-data.txt", "variant-order.tsv", DIGITS_FILE] {
            // `build_image` must fail immediately before `load_lexicon_core_text` and name the source file.
            let d = small_dir(&format!("nonreg-build-{kind}-{file}"));
            let target = d.join(file);
            let _ = std::fs::remove_file(&target);
            match kind {
                "fifo" => assert!(std::process::Command::new("mkfifo").arg(&target).status().unwrap().success(), "mkfifo"),
                "dir" => std::fs::create_dir(&target).unwrap(),
                _ => unreachable!(),
            }
            let err = build_image(&d).expect_err("non-regular source must fail build_image");
            assert!(err.contains(file) && err.contains("not a regular file"), "{kind} {file}: {err}");
            std::fs::remove_dir_all(&d).unwrap();

            // `open` must refuse with `LexbinError::Stale(file)` for both `verify_hashes = false` and `true`,
            // including `digits.tsv` when absent in header and when present in header.
            for with_digits_in_header in [false, true] {
                if file != DIGITS_FILE && with_digits_in_header {
                    continue;
                }
                let d = small_dir(&format!("nonreg-open-{kind}-{file}-{with_digits_in_header}"));
                if with_digits_in_header {
                    std::fs::write(d.join(DIGITS_FILE), DIGITS).unwrap();
                }
                let bin = d.join(crate::engine::LEXICON_BIN_FILE);
                write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
                let target = d.join(file);
                let _ = std::fs::remove_file(&target);
                match kind {
                    "fifo" => assert!(std::process::Command::new("mkfifo").arg(&target).status().unwrap().success(), "mkfifo"),
                    "dir" => std::fs::create_dir(&target).unwrap(),
                    _ => unreachable!(),
                }
                for verify_hashes in [false, true] {
                    assert_eq!(
                        open(&bin, &d, true, delta, verify_hashes).err(),
                        Some(LexbinError::Stale(file)),
                        "{kind} {file} digits_in_header={with_digits_in_header} verify_hashes={verify_hashes}"
                    );
                }
                std::fs::remove_dir_all(&d).unwrap();
            }
        }
    }
}

/// SEC-3A-02: `CoreBytes::Cached(BlockFile)` holds an open `File` descriptor so unlinking and
/// atomically replacing `lexicon-core.sjlx` on disk leaves the already-open `Core` and its
/// `DigitTable` reading the original inode cleanly.
#[cfg(unix)]
#[test]
fn block_cached_core_survives_unlink_and_replace_via_inode() {
    let delta = crate::tone3::neutral_delta();
    let d = engine_dir("unlink-inode", Some(DIGITS));
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    let img = build_image(&d).unwrap();
    write_atomic(&bin, &img).unwrap();
    let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
    assert!(core.is_block_cached(), "lexbin::open must back Core with CoreBytes::Cached");
    let lex = Lexicon::over(Arc::clone(&core));
    let dt = crate::digits::DigitTable::of_core(Arc::clone(&core)).expect("digit table in image");
    let before_entries: Vec<(String, u64)> = lex.entries(&["ㄅㄚ".to_string()]).into_iter().map(|(w, s)| (w.into_string(), s.to_bits())).collect();
    let before_digits: Vec<String> = dt.all_words().into_iter().collect();

    // Unlink and replace the path with junk bytes (new inode).
    std::fs::remove_file(&bin).unwrap();
    std::fs::write(&bin, b"replaced-different-inode-garbage").unwrap();
    crate::block_cache::purge_all();

    // Old Core and DigitTable still read from the unlinked inode cleanly after cache purge.
    let after_entries: Vec<(String, u64)> = lex.entries(&["ㄅㄚ".to_string()]).into_iter().map(|(w, s)| (w.into_string(), s.to_bits())).collect();
    let mut after_digits: Vec<String> = dt.all_words().into_iter().collect();
    let mut before_digits = before_digits;
    before_digits.sort();
    after_digits.sort();
    assert_eq!(after_entries, before_entries);
    assert_eq!(after_digits, before_digits);
    assert_eq!(lex.word_info("八").map(|x| x.1), Some(-3.0));
    std::fs::remove_dir_all(&d).unwrap();
}

/// SEC-3A-02: Post-load truncation, corrupt UTF-8 in `words`, oversized `Ent::len > MAX_WORD_BYTES`,
/// and OOB `by_word` index on `CoreBytes::Cached` all fail closed with `block_cache::IO_PANIC_MSG`
/// (pathless R2).
#[cfg(unix)]
#[test]
fn block_cached_core_fail_closed_on_post_load_corruption_and_truncation() {
    use std::io::{Seek, SeekFrom, Write};
    let delta = crate::tone3::neutral_delta();
    fn assert_io_panic(label: &str, f: impl FnOnce() + std::panic::UnwindSafe) {
        let err = std::panic::catch_unwind(f).expect_err(&format!("{label}: must panic fail-closed"));
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert_eq!(msg, crate::block_cache::IO_PANIC_MSG, "{label}: panic must be exact pathless IO_PANIC_MSG");
    }

    // Case 1: Post-load truncation to 0 bytes.
    {
        let d = engine_dir("sec3a02-trunc", Some(DIGITS));
        let bin = d.join(crate::engine::LEXICON_BIN_FILE);
        write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
        let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
        let lex = Lexicon::over(Arc::clone(&core));
        std::fs::OpenOptions::new().write(true).open(&bin).unwrap().set_len(0).unwrap();
        crate::block_cache::purge_all();
        assert_io_panic("truncated core entries", || {
            let _ = lex.entries(&["ㄅㄚ".to_string()]);
        });
        std::fs::remove_dir_all(&d).unwrap();
    }

    // Case 2: Post-load corrupt UTF-8 in `words` section.
    {
        let d = engine_dir("sec3a02-utf8", None);
        let bin = d.join(crate::engine::LEXICON_BIN_FILE);
        let img = build_image(&d).unwrap();
        let (w_off, w_len) = seg(&img, SEG_WORDS);
        write_atomic(&bin, &img).unwrap();
        let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
        let lex = Lexicon::over(Arc::clone(&core));
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(&bin).unwrap();
            f.seek(SeekFrom::Start(w_off as u64)).unwrap();
            f.write_all(&vec![0xFFu8; w_len]).unwrap();
            f.sync_all().unwrap();
        }
        crate::block_cache::purge_all();
        assert_io_panic("corrupt utf8 words", || {
            let _ = lex.entries(&["ㄅㄚ".to_string()]);
        });
        std::fs::remove_dir_all(&d).unwrap();
    }

    // Case 3: Post-load oversized `Ent::len > MAX_WORD_BYTES` (257).
    {
        let d = engine_dir("sec3a02-entlen", None);
        let bin = d.join(crate::engine::LEXICON_BIN_FILE);
        let img = build_image(&d).unwrap();
        let (e_off, _) = seg(&img, SEG_ENTS);
        write_atomic(&bin, &img).unwrap();
        let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(&bin).unwrap();
            // Ent layout: [off: u32, len: u32, score: f64] -> overwrite len of entry 0 with MAX_WORD_BYTES + 1
            f.seek(SeekFrom::Start((e_off + 4) as u64)).unwrap();
            f.write_all(&((MAX_WORD_BYTES as u32) + 1).to_le_bytes()).unwrap();
            f.sync_all().unwrap();
        }
        crate::block_cache::purge_all();
        assert_io_panic("oversized Ent::len", || {
            let _ = core.word(0);
        });
        std::fs::remove_dir_all(&d).unwrap();
    }

    // Case 4: Post-load OOB `by_word` entry index (`u32::MAX`).
    {
        let d = engine_dir("sec3a02-byword", None);
        let bin = d.join(crate::engine::LEXICON_BIN_FILE);
        let img = build_image(&d).unwrap();
        let (bw_off, bw_len) = seg(&img, SEG_BY_WORD);
        write_atomic(&bin, &img).unwrap();
        let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
        let lex = Lexicon::over(Arc::clone(&core));
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(&bin).unwrap();
            f.seek(SeekFrom::Start(bw_off as u64)).unwrap();
            f.write_all(&vec![0xFFu8; bw_len]).unwrap();
            f.sync_all().unwrap();
        }
        crate::block_cache::purge_all();
        assert_io_panic("oob by_word", || {
            let _ = lex.word_info("八");
        });
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// SEC-3A-02: `WordBuf` and `KeyIds` cross-variant parity (`Eq`, `Ord`, `Hash`, `Deref`) across
/// boundary lengths 1, 16, 17, 64, 65, 256.
#[test]
fn word_buf_and_key_ids_cross_variant_parity_at_boundaries() {
    use crate::{KeyIds, WordBuf};
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    fn hash_of<T: Hash>(v: &T) -> u64 {
        let mut h = DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    }

    for len in [1usize, 16, 17, 64, 65, 256] {
        let s: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let borrowed = WordBuf::Borrowed(&s);
        let owned = WordBuf::Owned(s.clone().into_boxed_str());
        assert_eq!(borrowed, owned, "len {len}");
        assert_eq!(borrowed.cmp(&owned), std::cmp::Ordering::Equal, "len {len}");
        assert_eq!(hash_of(&borrowed), hash_of(&owned), "len {len}");
        assert_eq!(borrowed.as_str(), s.as_str());
        assert_eq!(&*owned, s.as_str());
        assert_eq!(borrowed, s.as_str());
        assert_eq!(owned, s);
        if len <= 64 {
            let mut buf = [0u8; 64];
            buf[..len].copy_from_slice(s.as_bytes());
            let inline = WordBuf::Inline { buf, len: len as u8 };
            assert_eq!(inline, borrowed, "inline len {len}");
            assert_eq!(inline, owned, "inline len {len}");
            assert_eq!(inline.cmp(&owned), std::cmp::Ordering::Equal, "inline cmp len {len}");
            assert_eq!(hash_of(&inline), hash_of(&borrowed), "inline hash len {len}");
            assert_eq!(inline.as_str(), s.as_str());
        }

        // KeyIds parity at numeric boundaries (including > 255 where little-endian byte order differs from u32 order).
        let ids: Vec<u32> = (0..len).map(|i| (i as u32) * 257 + 1).collect();
        let bytes: Vec<[u8; 4]> = ids.iter().map(|id| id.to_le_bytes()).collect();
        let slice_k = KeyIds::Slice(&bytes);
        let heap_k = KeyIds::Heap(ids.clone().into_boxed_slice());
        assert_eq!(slice_k, heap_k, "KeyIds len {len}");
        assert_eq!(slice_k.cmp(&heap_k), std::cmp::Ordering::Equal, "KeyIds cmp len {len}");
        assert_eq!(slice_k.len(), len);
        assert_eq!(heap_k.len(), len);
        assert_eq!(slice_k.first(), ids.first().copied());
        assert_eq!(heap_k.first(), ids.first().copied());
        assert_eq!(slice_k.cmp_ids(&ids), std::cmp::Ordering::Equal);
        assert_eq!(heap_k.cmp_ids(&ids), std::cmp::Ordering::Equal);
        if len <= 16 {
            let mut ibuf = [0u32; 16];
            ibuf[..len].copy_from_slice(&ids);
            let inline_k = KeyIds::Inline { buf: ibuf, len: len as u8 };
            assert_eq!(inline_k, slice_k, "KeyIds inline len {len}");
            assert_eq!(inline_k, heap_k, "KeyIds inline len {len}");
            assert_eq!(inline_k.cmp(&heap_k), std::cmp::Ordering::Equal, "KeyIds inline cmp len {len}");
            assert_eq!(inline_k.cmp_ids(&ids), std::cmp::Ordering::Equal);
        }
    }
}

/// SEC-3A-02: text-built `Core` (`CoreBytes::Owned`) returns `core_image_hash() == None` and
/// `predidx::open` rejects it with `PredidxError::LexiconNotMapped`.
#[test]
fn text_core_image_hash_is_none_and_predidx_rejects_with_lexicon_not_mapped() {
    let delta = crate::tone3::neutral_delta();
    let d = engine_dir("sec3a02-notmapped", None);
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
    let mapped_core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
    let mapped_lex = Arc::new(Lexicon::over(Arc::clone(&mapped_core)));
    assert!(mapped_lex.core_image_hash().is_some(), "CoreBytes::Cached must expose core_image_hash()");

    let lm_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lm/bigram.sjlm");
    let lm = Lm::load(&lm_path).unwrap();
    let pi_bytes = crate::predidx::build_image(&d, &lm_path).unwrap();
    let pi_path = d.join("predidx-core.sjpi");
    write_atomic(&pi_path, &pi_bytes).unwrap();

    // Text-built Core has core_image_hash() == None -> predidx::open rejects with LexiconNotMapped.
    let text_lex = Arc::new(small());
    assert!(text_lex.core_image_hash().is_none(), "CoreBytes::Owned must return core_image_hash() == None");
    let err = crate::predidx::open(&pi_path, text_lex, &lm, None).err();
    assert_eq!(err, Some(crate::predidx::PredidxError::LexiconNotMapped));
    // Release BlockFile handles (`FILE_SHARE_READ`) before removing the temp dir on Windows.
    drop(mapped_lex);
    drop(mapped_core);
    drop(lm);
    std::fs::remove_dir_all(&d).unwrap();
}

/// SEC-3A-08: bulk startup scans (`Core::to_parts`, `DigitTable::all_words_sharded`,
/// `DigitTable::sections`, `LayerBuilder::finish` hit scan) read via `read_direct_exact_at`
/// and leave `BlockCache` completely unpolluted (`resident_bytes() == 0`).
/// Runs in an isolated single-threaded child process so concurrent tests cannot race on the
/// global `BlockCache`.
#[cfg(unix)]
#[test]
fn bulk_startup_scans_do_not_pollute_block_cache() {
    const CHILD_ENV: &str = "SHANJIE_SEC3A08_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        let delta = crate::tone3::neutral_delta();
        let d = engine_dir("sec3a08-direct", Some(DIGITS));
        let bin = d.join(crate::engine::LEXICON_BIN_FILE);
        write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
        let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
        let lex = Lexicon::over(Arc::clone(&core));
        let dt = crate::digits::DigitTable::of_core(Arc::clone(&core)).expect("digit table");

        crate::block_cache::purge_all();
        assert_eq!(crate::block_cache::resident_bytes(), 0, "premise: cache starts empty");

        let _parts = core.to_parts();
        assert_eq!(crate::block_cache::resident_bytes(), 0, "Core::to_parts polluted BlockCache");

        let _secs = dt.sections();
        assert_eq!(crate::block_cache::resident_bytes(), 0, "DigitTable::sections polluted BlockCache");

        let _sharded = dt.all_words_sharded();
        assert_eq!(crate::block_cache::resident_bytes(), 0, "DigitTable::all_words_sharded polluted BlockCache");

        let _all = dt.all_words();
        assert_eq!(crate::block_cache::resident_bytes(), 0, "DigitTable::all_words polluted BlockCache");

        // Bulk main-reading scan used by LayerBuilder::finish (`hit` / `redo` scan) must stay direct.
        let mut hit = std::collections::HashSet::new();
        hit.insert("八");
        let mut matched_readings = 0usize;
        core.scan_main_readings_for_words(&hit, |_, _, _, _| matched_readings += 1);
        assert!(matched_readings > 0, "premise: hit scan found reading(s) containing 八");
        assert_eq!(crate::block_cache::resident_bytes(), 0, "Core::scan_main_readings_for_words polluted BlockCache");

        // LayerBuilder::finish itself still builds the exact layered lexicon cleanly.
        let layered = lex.with_layer("ㄆㄧㄚ\t八\t-5\tacg\n").unwrap();
        assert!(layered.has(&["ㄆㄧㄚ".to_string()], "八"));

        std::fs::remove_dir_all(&d).unwrap();
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "lexbin::tests::bulk_startup_scans_do_not_pollute_block_cache", "--nocapture"])
        .env(CHILD_ENV, "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "SEC-3A-08 child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Verify `first_syl_off`, `by_word_fence`, and single-read `Core::range` / `colloq_range_of`
/// produce bit-exact results on both `CoreBytes::Owned` and `CoreBytes::Cached` across all
/// edge cases: empty `ids`, unknown `syl_id >= syl_names.len()`, words `< 8`, `== 8`, `> 8` bytes,
/// > 512 distinct words spanning multiple `BY_WORD_STRIDE = 256` fences, shared 8-byte prefixes
/// crossing a fence boundary, before-first / after-last / NUL queries, and `r == n - 1` boundaries.
#[test]
fn lookup_dirs_and_single_read_range_exact_equivalence() {
    let mut base_txt = String::new();
    // Single-syllable and multi-syllable readings with matching char/syllable counts:
    // words < 8 bytes (1, 2, 3, 6 bytes), == 8 bytes (8 ASCII bytes, and 2 CJK + 2 ASCII = 8 bytes), and > 8 bytes (9, 12 bytes).
    let sample_rows = [
        ("ㄅㄚ", "a", -1.01),
        ("ㄅㄚ", "一", -1.02),
        ("ㄅㄚ-ㄇㄚ", "ab", -1.03),
        ("ㄅㄚ-ㄇㄚ", "十二", -1.04),
        ("ㄅㄚ-ㄇㄚ-ㄆㄚ", "abc", -1.05),
        ("ㄅㄚ-ㄇㄚ-ㄆㄚ", "測試詞", -1.06),
        ("ㄅㄚ-ㄇㄚ-ㄆㄚ-ㄈㄚ", "一二ab", -1.07), // 3 + 3 + 1 + 1 = 8 bytes exact
        ("ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ", "abcdefgh", -1.08), // 8 bytes exact
        ("ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ", "01234567", -1.09), // 8 bytes exact
    ];
    for (r, w, s) in sample_rows {
        assert_eq!(w.chars().count(), r.split('-').count());
        base_txt.push_str(&format!("{r} {w} {s}\n"));
    }
    // 320 4-char CJK words (12 bytes each) sharing the exact same first 8 UTF-8 bytes ("測試試" = 9 bytes)
    // -> guaranteed to cross a `BY_WORD_STRIDE = 256` fence boundary with identical BE64 prefix!
    for i in 0..320u32 {
        let ch = char::from_u32(0x4E00 + i).unwrap();
        let w = format!("測試試{ch}");
        let score = -2.0 - (i as f64) * 0.001;
        base_txt.push_str(&format!("ㄅㄚ-ㄇㄚ-ㄆㄚ-ㄈㄚ {w} {score}\n"));
    }
    // 320 more distinct 1-char and 2-char CJK words across 3 different first syllables -> > 640 total distinct words (3+ fences).
    for i in 0..320u32 {
        let c1 = char::from_u32(0x5000 + i).unwrap();
        let c2 = char::from_u32(0x5200 + i).unwrap();
        let score = -3.0 - (i as f64) * 0.001;
        let syl = if i % 3 == 0 { "ㄆㄚ" } else if i % 3 == 1 { "ㄇㄚ" } else { "ㄈㄚ" };
        base_txt.push_str(&format!("{syl} {c1} {score}\n"));
        base_txt.push_str(&format!("{syl}-ㄅㄚ {c1}{c2} {score}\n"));
    }
    // Colloquial readings (3 readings so we test both `i < n_colloq - 1` and `i == n_colloq - 1`).
    let overlay_txt = format!(
        "ㄅㄚ\t啊\t-5.0\t{}\nㄆㄚ\t吧\t-5.1\t{}\nㄇㄚ\t嗎\t-5.2\t{}\n",
        crate::tone3::COLLOQ_TAG,
        crate::tone3::COLLOQ_TAG,
        crate::tone3::COLLOQ_TAG
    );

    let d = small_dir("lookup-dirs-equiv");
    std::fs::write(d.join("bopomola-data.txt"), &base_txt).unwrap();
    std::fs::write(d.join("overlay-add.tsv"), &overlay_txt).unwrap();
    std::fs::write(d.join("sandhi-add.tsv"), "").unwrap();
    std::fs::write(d.join("names-add.tsv"), "").unwrap();
    std::fs::write(d.join("variant-order.tsv"), "").unwrap();

    let delta = crate::tone3::neutral_delta();
    let owned_lex = crate::Lexicon::parse_with(&base_txt, Some(&overlay_txt)).unwrap();
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
    let cached_core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
    assert!(cached_core.is_block_cached(), "opened image must be CoreBytes::Cached");
    let cached_lex = Lexicon::over(Arc::clone(&cached_core));

    // Reference unindexed sorted word table.
    let n_words = owned_lex.core_word_count();
    assert!(n_words > 600, "need > 512 distinct words to exercise multiple 256-stride fences, got {n_words}");
    let all_words: Vec<String> = (0..n_words as u32).map(|w| owned_lex.word_by_wix(w).to_string()).collect();
    assert!(all_words.windows(2).all(|w| w[0].as_bytes() < w[1].as_bytes()), "reference words strictly sorted");

    let check_core = |label: &str, lex: &Lexicon| {
        let core = &lex.core;
        let sv = core.startup_view();
        let lv = lex.startup_view();
        assert!(!core.first_syl_off.is_empty(), "{label}: first_syl_off must be populated");
        assert!(!core.by_word_fence.is_empty(), "{label}: by_word_fence must be populated");

        // 1. `Core::find` edge cases: empty ids, out-of-range syl_id, all present readings, absent readings.
        assert_eq!(core.find(&[]), None, "{label}: empty ids");
        assert_eq!(sv.find(&[]), None, "{label}: sv empty ids");
        let oob = core.syl_names.len() as u32;
        assert_eq!(core.find(&[oob]), None, "{label}: syl_id == syl_names.len()");
        assert_eq!(sv.find(&[oob]), None, "{label}: sv syl_id == syl_names.len()");
        assert_eq!(core.find(&[u32::MAX]), None, "{label}: syl_id == u32::MAX");
        assert_eq!(sv.find(&[u32::MAX]), None, "{label}: sv syl_id == u32::MAX");

        let nr = core.n_readings();
        let mut expected_singles = Vec::new();
        let mut prev_end = 0usize;
        for r in 0..nr {
            let k: Vec<u32> = core.key_of(&core.reading(r)).iter().collect();
            assert_eq!(core.find(&k), Some(r), "{label}: find(reading {r})");
            assert_eq!(sv.find(&k), Some(r), "{label}: sv.find(reading {r})");
            let rg = core.range(r);
            assert_eq!(rg, sv.range(r), "{label}: range({r}) parity");
            assert_eq!(rg.start, prev_end, "{label}: contiguous reading range {r}");
            assert!(!rg.is_empty(), "{label}: non-empty reading range {r}");
            prev_end = rg.end;
            if k.len() == 1 {
                expected_singles.push((k[0], rg));
            }
            // Absent multi-syllable key starting with an existing first syllable.
            let mut absent = k.clone();
            absent.push(oob);
            assert_eq!(core.find(&absent), None, "{label}: absent suffix on reading {r}");
            assert_eq!(sv.find(&absent), None, "{label}: sv absent suffix on reading {r}");
        }
        // Explicitly check last reading boundary `r == nr - 1`.
        assert!(nr >= 2);
        let last_rg = core.range(nr - 1);
        assert_eq!(last_rg, sv.range(nr - 1), "{label}: last reading range parity");
        // Colloquial ranges: both `i < n_colloq - 1` and `i == n_colloq - 1`.
        let nc = core.n_colloq();
        assert_eq!(nc, 3, "{label}: expected 3 colloquial readings");
        for i in 0..nc {
            let crg = core.colloq_range_of(i);
            assert_eq!(crg, sv.colloq_range_of(i), "{label}: colloq_range_of({i}) parity");
            assert_eq!(crg.start, prev_end, "{label}: contiguous colloq range {i}");
            prev_end = crg.end;
        }
        assert_eq!(prev_end, core.n_ents(), "{label}: ranges must tile all entries");
        assert_eq!(lv.single_readings(), expected_singles, "{label}: single_readings parity");

        // 2. `Core::word_index` exact `Result<usize, usize>` equivalence on every present word.
        for (i, w) in all_words.iter().enumerate() {
            assert_eq!(core.word_index(w), Ok(i), "{label}: word_index({w})");
            assert_eq!(sv.word_index(w), Ok(i), "{label}: sv.word_index({w})");
        }
        // Absent probes: before first, after last, fence boundaries, shared 8-byte prefix interior, NUL byte fallback.
        let mut probes: Vec<String> = vec![
            String::new(),
            "\x01".to_string(),
            "\0".to_string(),
            "0123456".to_string(),
            "01234568".to_string(),
            "a\0b".to_string(),
            "abcdefg".to_string(),
            "abcdefgh\0".to_string(),
            "abcdefgh0000a".to_string(),
            "abcdefgh0127a".to_string(),
            "abcdefgh0255a".to_string(),
            "abcdefgh0256a".to_string(),
            "abcdefgh0319a".to_string(),
            "abcdefgh9999".to_string(),
            "p000".to_string(),
            "p255_w0255a".to_string(),
            "p256_w0256a".to_string(),
            "~~~~~~".to_string(),
            "一二aa".to_string(),
            "一二ac".to_string(),
            "測試試".to_string(),
            "測試試\u{4DFF}".to_string(),
            "測試試\u{4E80}!".to_string(),
            "測試試\u{4EFF}!".to_string(),
            "測試試\u{4F00}!".to_string(),
            "測試試\u{9FFF}".to_string(),
            "龜".to_string(),
        ];
        // Add probes right around every 256-stride fence boundary.
        for stride in (256..n_words).step_by(256) {
            probes.push(format!("{}!", all_words[stride - 1]));
            probes.push(format!("{}!", all_words[stride]));
        }
        for q in &probes {
            let expected = all_words.binary_search_by(|w| w.as_bytes().cmp(q.as_bytes()));
            assert_eq!(core.word_index(q), expected, "{label}: word_index probe {q:?}");
            assert_eq!(sv.word_index(q), expected, "{label}: sv.word_index probe {q:?}");
        }
    };

    check_core("Owned", &owned_lex);
    check_core("Cached", &cached_lex);

    // Single-reading core edge case (`n_readings == 1`, so `r == n - 1 == 0`).
    let single_lex = crate::Lexicon::parse("ㄅㄚ 八 -1.0\n").unwrap();
    assert_eq!(single_lex.core.n_readings(), 1);
    assert_eq!(single_lex.core.range(0), 0..1);
    assert_eq!(single_lex.core.startup_view().range(0), 0..1);
    assert_eq!(single_lex.core.word_index("八"), Ok(0));
    assert_eq!(single_lex.core.word_index("七"), Err(0));
    assert_eq!(single_lex.core.word_index("十"), Err(1));

    // Release BlockFile handles (`FILE_SHARE_READ`) before removing the temp dir on Windows.
    drop(cached_lex);
    drop(cached_core);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Verify `Core::startup_view()` drops its transient `TempMapped` immediately (leaving 0 persistent
/// mmap VMA for this fixture's `(dev, ino)`), and that a zero-length pack word span on a cached core
/// returns `""` without panicking.
#[test]
fn startup_view_leaves_zero_persistent_vma() {
    let delta = crate::tone3::neutral_delta();
    let d = engine_dir("sv-zero-vma", Some(DIGITS));
    let bin = d.join(crate::engine::LEXICON_BIN_FILE);
    write_atomic(&bin, &build_image(&d).unwrap()).unwrap();
    let core = Arc::new(open(&bin, &d, true, delta, true).unwrap());
    assert!(core.is_block_cached(), "opened core must use BlockFile");
    let lex = Lexicon::over(Arc::clone(&core));

    {
        let sv = core.startup_view();
        assert_eq!(sv.range(0), core.range(0));
        let w = sv.word(0);
        assert_eq!(sv.word_index(&w), core.word_index(&w));
        assert!(!lex.startup_view().single_readings().is_empty());
    }
    // After `sv` drops, no persistent mapping may remain for this fixture's `(dev, ino)`.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(&bin).expect("stat fixture bin");
        let dev = meta.dev();
        let want_maj = (((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff)) as u32;
        let want_min = ((dev & 0xff) | ((dev >> 12) & !0xff)) as u32;
        let want_ino = meta.ino();
        let maps = std::fs::read_to_string("/proc/self/maps").expect("read /proc/self/maps");
        assert!(
            !maps.lines().any(|line| {
                let mut cols = line.split_whitespace();
                let dev_col = cols.nth(3);
                let ino_col = cols.next();
                let dev_match = dev_col.and_then(|s| s.split_once(':')).is_some_and(|(ma, mi)| {
                    u32::from_str_radix(ma, 16) == Ok(want_maj) && u32::from_str_radix(mi, 16) == Ok(want_min)
                });
                let ino_match = ino_col.and_then(|s| s.parse::<u64>().ok()) == Some(want_ino);
                dev_match && ino_match
            }),
            "persistent mmap VMA found for fixture dev={want_maj:x}:{want_min:x} ino={want_ino} after Core::startup_view() drop"
        );
    }
    assert!(core.is_block_cached());

    // Regression: an empty-word pack row after a non-empty pack word records `off > core.pool_len()`,
    // `len == 0` and must return `""` on both `Lexicon::str_at` and `LexStartupView::str_at`.
    let pack = "ㄅㄚ\t中\t-1.0\t\nㄅㄚ\t\t-2.0\t\n";
    let layered = lex.with_layer_parts(&[(pack, crate::OverlayLayer::PackOther)]).unwrap();
    let ents = layered.entries(&["ㄅㄚ".to_string()]);
    assert!(ents.iter().any(|(w, _)| w.as_str().is_empty()), "empty pack word must round-trip without panic");
    let lv = layered.startup_view();
    let r = layered.find(&layered.ids(&["ㄅㄚ".to_string()])).unwrap();
    assert!(lv.range(r).any(|p| lv.word(p).as_str().is_empty()), "startup_view must handle zero-len layer span");
    drop(lv);
    drop(layered);

    // Release BlockFile handles (`FILE_SHARE_READ`) before removing the temp dir on Windows.
    drop(lex);
    drop(core);
    std::fs::remove_dir_all(&d).unwrap();
}
