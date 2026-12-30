//! docs/spec/load-derived-binary.md §6: the file against the table worked out from the text, bit for bit; one bad file per rule (the content hash computed
//! again, so each case reaches the rule it is about, and its kind asserted); every cut; random mutations under a time limit; the pinned image of a fixed
//! input. The lexicon is made here, so these do not move with the shipped data.

use super::*;
use crate::predidx::tests::{mapped_base, write_dir_of, Rng};
use std::path::PathBuf;
use std::sync::Arc;

const TOOL_FIXED: &str = "shanjie loadderived test";

/// Each step of the table has something to do: 甲 has a reading at `LEX_FLOOR` (`floor_mc`) that is alone under its syllable (`norm`), 丙 two readings of
/// one score that the two-character words tell apart (`mass`), 丁 a reading the exemption list frees, 一 a sandhi reading, and most characters no count.
const BASE: &str = "ㄅㄚ 甲 -1.0\nㄅㄞ 甲 -6.8\nㄉㄚ 乙 -2.0\nㄆㄚ 丙 -3.0\nㄇㄚ 丙 -3.0\nㄊㄚ 丁 -5.0\nㄊㄞ 丁 -1.0\nㄧ 一 -1.0\nㄧˊ 一 -5.0\n\
ㄋㄚ 子 -7.9\nㄋㄚ 丑 -7.9\nㄋㄞ 寅 -7.9\nㄌㄚ 卯 -7.9\nㄌㄞ 辰 -7.9\nㄌㄞ 卯 -4.0\n\
ㄅㄚ-ㄉㄚ 甲乙 -2.0\nㄅㄞ-ㄉㄚ 甲乙 -5.0\nㄆㄚ-ㄉㄚ 丙乙 -2.0\nㄇㄚ-ㄉㄚ 丙乙 -6.0\nㄌㄚ-ㄉㄚ 卯乙 -6.5\n";
const EXEMPT: &str = "ㄊㄚ\t丁\n";
const BOOST: &str = "甲乙\tㄅㄚ ㄉㄚ\tbase\ta note\n";
const MEDICAL: &str = "丙乙\tㄆㄚ ㄉㄚ\tbase\ta note\n";

struct Small {
    dir: PathBuf,
    packs: PathBuf,
    lex: Arc<Lexicon>,
    image: Vec<u8>,
}

impl Drop for Small {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn small(name: &str) -> Small {
    let dir = write_dir_of(&format!("loadderived-{name}"), BASE, "", "");
    std::fs::write(dir.join(crate::engine::READING_EXEMPT_FILE), EXEMPT).unwrap();
    std::fs::write(dir.join(crate::engine::WORD_BOOST_FILE), BOOST).unwrap();
    let packs = dir.join("packs");
    std::fs::create_dir(&packs).unwrap();
    std::fs::write(packs.join("medical-add.tsv"), "ㄅㄚ-ㄅㄚ\t甲甲\t-5\tmedical\n").unwrap();
    std::fs::write(packs.join("medical-boost.tsv"), MEDICAL).unwrap();
    let lex = mapped_base(&dir);
    let image = build_image_with(&dir, &packs, TOOL_FIXED).unwrap();
    Small { dir, packs, lex, image }
}

fn rehash(b: &mut [u8]) {
    if b.len() >= HEADER_LEN {
        let h = content_hash(b);
        b[HASH_AT..HASH_AT + 32].copy_from_slice(&h);
    }
}

impl Small {
    /// The image changed by `f`, its hash computed again: why it is refused.
    fn raw(&self, f: impl FnOnce(&mut Vec<u8>)) -> Option<LoadDerivedError> {
        let mut b = self.image.clone();
        f(&mut b);
        rehash(&mut b);
        LoadDerived::parse(b, &self.lex).err()
    }
    fn text(&self) -> ReadingDecode {
        crate::engine::load_reading_decode(&self.lex, &self.dir).unwrap()
    }
    fn parts(&self) -> Parts {
        self.text().parts()
    }
    /// The image of other parts under the same binding: why it is refused.
    fn with_parts(&self, f: impl FnOnce(&mut Parts)) -> Option<LoadDerivedError> {
        let mut p = self.parts();
        f(&mut p);
        let b = &self.image;
        let boost = std::array::from_fn(|i| Some(field(b, BOOST_AT + i * SLOT + 8)).filter(|h| *h != [0; 32]));
        LoadDerived::parse(encode(&p, &field(b, LEX_HASH_AT), &field(b, EXEMPT_HASH_AT), &boost, TOOL_FIXED).unwrap(), &self.lex).err()
    }
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

#[test]
fn a_small_file_round_trips_bit_for_bit() {
    let t = small("round");
    let p = t.parts();
    assert!(!p.floor_mc.is_empty() && !p.mass.is_empty() && !p.norm.is_empty() && p.no_count == Some(-7.9), "premise: every part holds something: {p:?}");
    let path = t.dir.join(FILE);
    crate::lexbin::write_atomic(&path, &t.image).unwrap();
    let d = LoadDerived::open(&path, &t.lex).unwrap();
    let rd = d.reading(EXEMPT).unwrap().unwrap();
    assert!(rd.same_bits(&t.text()));
    assert_eq!((rd.source(), t.text().source(), rd.tag()), ("file", "text", t.text().tag()));
    assert_eq!(rd.dump_table(&t.lex), t.text().dump_table(&t.lex));
    // Another list, a legal one included: this file has no table for it.
    assert!(d.reading("").is_none() && d.reading("# a note\nㄊㄚ\t丁\n").is_none());
    let sha = |s: &str| crate::eval::sha256(s.as_bytes());
    let medical = pack_slot(crate::engine::PACK_MEDICAL);
    assert!(d.proves_boost(WORD_BOOST_SLOT, &sha(BOOST)) && d.proves_boost(medical, &sha(MEDICAL)));
    assert!(!d.proves_boost(WORD_BOOST_SLOT, &sha(MEDICAL)) && !d.proves_boost(medical, &sha(BOOST)) && !d.proves_boost(medical + 1, &sha(MEDICAL)) && !d.proves_boost(WORD_BOOST_SLOT, &sha("")));
    assert_eq!(t.image, build_image_with(&t.dir, &t.packs, TOOL_FIXED).unwrap(), "two builds, the same bytes");
}

/// A file made by an engine with packs this one does not know: their slots are filled, and nothing else about the file is different.
#[test]
fn a_table_of_a_pack_this_engine_does_not_know_is_no_error() {
    let t = small("newer");
    assert_eq!(SLOTS, 33, "one for word-boost.tsv and one for every bit of a mask");
    let unknown = (0..32).map(|i| 1u32 << i).filter(|bit| crate::engine::PACK_ALL & bit == 0).collect::<Vec<_>>();
    assert!(!unknown.is_empty(), "premise");
    let mut b = t.image.clone();
    for &bit in &unknown {
        let at = BOOST_AT + pack_slot(bit) * SLOT;
        assert_eq!((le32(&b, at), le32(&b, at + 4)), (bit, 0), "its slot is there, empty");
        put32(&mut b, at + 4, 1);
        b[at + 8..at + 40].fill(7);
    }
    rehash(&mut b);
    let d = LoadDerived::parse(b, &t.lex).unwrap();
    assert!(d.reading(EXEMPT).unwrap().unwrap().same_bits(&t.text()));
    assert!(d.proves_boost(pack_slot(crate::engine::PACK_MEDICAL), &crate::eval::sha256(MEDICAL.as_bytes())));
}

#[test]
fn a_bad_file_for_every_check() {
    let t = small("bad");
    let segs = container(&t.image).unwrap();
    let n = segs.map(|s| s.1 / ELEM);
    let syls = t.lex.core_syl_count() as u32;
    assert_eq!(t.raw(|_| {}), None, "premise: the image itself is taken");
    // The container.
    assert_eq!(t.raw(|b| b.truncate(11)), Some(E::Size));
    assert_eq!(t.raw(|b| b[0] = b'X'), Some(E::Magic));
    assert_eq!(t.raw(|b| put32(b, 8, VERSION + 1)), Some(E::Version));
    assert_eq!(t.raw(|b| { put32(b, 8, VERSION + 1); b.truncate(12) }), Some(E::Version), "the version before the header's length");
    assert_eq!(t.raw(|b| b.truncate(HEADER_LEN - 1)), Some(E::Size));
    assert_eq!(t.raw(|b| b.resize(MAX_FILE as usize + 1, 0)), Some(E::Size));
    assert_eq!(t.raw(|b| put32(b, 12, 65)), Some(E::Header));
    assert_eq!(t.raw(|b| b[TOOL_AT] = 7), Some(E::Header));
    assert_eq!(t.raw(|b| b[TOOL_AT + TOOL_MAX - 1] = b'x'), Some(E::Header));
    assert_eq!(t.raw(|b| put32(b, FLAGS_AT, 3)), Some(E::Header));
    assert_eq!(t.raw(|b| put64(b, SEGS_AT, HEADER_LEN as u64 + 16)), Some(E::Layout));
    assert_eq!(t.raw(|b| put64(b, SEGS_AT + 8, segs[0].1 as u64 + 8)), Some(E::Layout));
    assert_eq!(t.raw(|b| put64(b, SEGS_AT + 8, u64::MAX - 15)), Some(E::Layout), "an end past 64 bits");
    assert_eq!(t.raw(|b| put64(b, SEGS_AT + 40, segs[2].1 as u64 + 16)), Some(E::Layout));
    assert_eq!(t.raw(|b| b.extend([0; 16])), Some(E::Layout), "bytes after the last section");
    let odd = |b: &mut Vec<u8>| {
        put64(b, SEGS_AT + 24, segs[1].1 as u64 + 8);
        put64(b, SEGS_AT + 32, segs[2].0 as u64 + 8);
        put64(b, SEGS_AT + 40, segs[2].1 as u64 - 8);
    };
    assert_eq!(t.raw(odd), Some(E::Layout), "sections that join up at no multiple of 16");
    let too_many = |i: usize, count: usize| {
        t.raw(|b| {
            b.truncate(HEADER_LEN);
            b.resize(HEADER_LEN + count * ELEM, 0);
            for k in 0..NSEG {
                put64(b, SEGS_AT + k * 16, (HEADER_LEN + if k > i { count * ELEM } else { 0 }) as u64);
                put64(b, SEGS_AT + k * 16 + 8, if k == i { (count * ELEM) as u64 } else { 0 });
            }
        })
    };
    assert_eq!([too_many(0, MAX_PAIRS + 1), too_many(1, MAX_PAIRS + 1), too_many(2, crate::lexbin::MAX_SYLS + 1)], [Some(E::Limits); 3]);
    assert_eq!([too_many(0, MAX_PAIRS), too_many(1, MAX_PAIRS), too_many(2, crate::lexbin::MAX_SYLS)].map(|e| e == Some(E::Limits)), [false; 3]);
    // The hash, computed again in every other case.
    let mut b = t.image.clone();
    *b.last_mut().unwrap() ^= 1;
    assert_eq!(LoadDerived::parse(b, &t.lex).err(), Some(E::Hash));
    // The binding.
    assert_eq!(t.raw(|b| put32(b, DERIVE_AT, DERIVE_VERSION + 1)), Some(E::DeriveVersion));
    for at in [LEX_HASH_AT, EXEMPT_HASH_AT] {
        assert_eq!(t.raw(|b| b[at..at + 32].fill(0)), Some(E::ZeroHash));
    }
    assert_eq!(t.raw(|b| b[LEX_HASH_AT] ^= 1), Some(E::LexHash));
    let from_text = Lexicon::parse_with(BASE, None).unwrap();
    assert_eq!(LoadDerived::parse(t.image.clone(), &from_text).err(), Some(E::LexiconNotMapped));
    // The slots: a wrong bit, a flag that is no flag, a hash without the flag and the other way round, two slots exchanged.
    let medical = BOOST_AT + SLOT * pack_slot(crate::engine::PACK_MEDICAL);
    let empty = BOOST_AT + SLOT * pack_slot(crate::engine::PACK_ACG);
    assert_eq!(t.raw(|b| put32(b, BOOST_AT, 1)), Some(E::BoostSlots));
    assert_eq!(t.raw(|b| put32(b, medical + 4, 2)), Some(E::BoostSlots));
    assert_eq!(t.raw(|b| put32(b, medical + 4, 0)), Some(E::BoostSlots));
    assert_eq!(t.raw(|b| b[medical + 8..medical + 40].fill(0)), Some(E::BoostSlots));
    assert_eq!(t.raw(|b| b[empty + 8] = 1), Some(E::BoostSlots));
    assert_eq!(t.raw(|b| (0..SLOT).for_each(|k| b.swap(empty + k, medical + k))), Some(E::BoostSlots));
    // The no-count score.
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(t.raw(|b| put64(b, NO_COUNT_AT, x.to_bits())), Some(E::NoCount));
    }
    assert_eq!(t.raw(|b| put32(b, FLAGS_AT, 0)), Some(E::NoCount), "a score without its flag");
    assert_eq!(t.raw(|b| { put32(b, FLAGS_AT, 0); put64(b, NO_COUNT_AT, 0) }), Some(E::NoCount), "elements without a score");
    let bare = |bits: u64| t.raw(|b| {
        b.truncate(HEADER_LEN);
        put32(b, FLAGS_AT, 0);
        put64(b, NO_COUNT_AT, bits);
        (0..NSEG).for_each(|k| { put64(b, SEGS_AT + k * 16, HEADER_LEN as u64); put64(b, SEGS_AT + k * 16 + 8, 0) });
    });
    assert_eq!((bare(0), bare((-0.0f64).to_bits())), (None, Some(E::NoCount)));
    // The elements: the last of each section, so the order stays.
    for i in 0..NSEG {
        let last = segs[i].0 + (n[i] - 1) * ELEM;
        assert_eq!(t.raw(|b| put32(b, last, syls)), Some(E::Range), "section {i}: a syllable past the last");
        let c = if i == 2 { 1 } else { 0xD800 };
        assert_eq!(t.raw(|b| put32(b, last + 4, c)), Some(E::Range), "section {i}: no character, or one where none belongs");
        for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.5] {
            assert_eq!(t.raw(|b| put64(b, last + 8, x.to_bits())), Some(E::Value), "section {i}: {x}");
        }
    }
    // The sandhi reading 一 ㄧˊ is syllable-wise anywhere; order is by (syllable, character), strictly.
    assert_eq!(t.with_parts(|p| p.floor_mc.push(*p.floor_mc.last().unwrap())), Some(E::Order), "a pair twice");
    assert_eq!(t.with_parts(|p| p.mass.insert(0, (syls - 1, '丙', -2.0))), Some(E::Order));
    assert_eq!(t.with_parts(|p| p.norm.insert(0, (syls - 1, -2.0))), Some(E::Order));
    // The ends of what the rules give.
    assert_eq!((t.with_parts(|p| p.floor_mc[0].2 = 0.0), t.with_parts(|p| p.mass[0].2 = -1.0)), (None, None));
    assert_eq!((t.with_parts(|p| p.mass[0].2 = -0.5), t.with_parts(|p| p.norm[0].1 = 0.0)), (Some(E::Value), Some(E::Value)));
    let mut p = t.parts();
    p.norm = vec![(0, -1.0); crate::lexbin::MAX_SYLS + 1];
    assert_eq!(encode(&p, &[1; 32], &[1; 32], &[None; SLOTS], TOOL_FIXED).err(), Some(E::Limits), "the builder does not cut it off");
}

#[test]
fn every_cut_and_one_more_byte_are_refused() {
    let t = small("cut");
    for len in 0..t.image.len() {
        let mut b = t.image[..len].to_vec();
        assert!(LoadDerived::parse(b.clone(), &t.lex).is_err(), "{len} bytes");
        rehash(&mut b);
        assert!(LoadDerived::parse(b, &t.lex).is_err(), "{len} bytes, hashed again");
    }
    assert_eq!(t.raw(|b| b.push(0)), Some(E::Layout));
}

/// 2,000 images with one to three random bits changed (the hash computed again): each is refused, or gives a table that answers for every pair of the
/// lexicon with a number the rules allow. On another thread, at most 5 s each: a loop that does not end, or a panic, fails the test.
#[test]
fn random_mutations_are_refused_or_safe() {
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let worker = std::thread::spawn(move || {
        let t = small("random");
        let mut rng = Rng(0x5eed_5a91_0003);
        for _ in 0..2000 {
            let mut b = t.image.clone();
            for _ in 0..1 + rng.below(3) {
                let at = rng.below(b.len());
                b[at] ^= 1 << rng.below(8);
            }
            rehash(&mut b);
            let taken = LoadDerived::parse(b, &t.lex).ok().map(|d| {
                let rd = ReadingDecode::from_parts(d.parts()).with_exempt(EXEMPT).unwrap();
                for (syl, range) in t.lex.single_readings() {
                    let syl: &str = &t.lex.syl_names()[syl as usize];
                    for p in range {
                        let term = rd.term(&t.lex, syl, &t.lex.entry(p).0);
                        assert!((-crate::reading::LAMBDA * crate::reading::CAP..=0.0).contains(&term), "{term}");
                    }
                }
            });
            if tx.send(taken.is_some()).is_err() {
                return;
            }
        }
    });
    let mut taken = 0;
    for i in 0..2000 {
        taken += usize::from(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|e| panic!("mutation {i}: no answer within 5 s ({e:?}: a loop that does not end, or a panic)")));
    }
    worker.join().unwrap();
    assert!((50..1900).contains(&taken), "premise: some are refused and some are not: {taken} taken");
}

#[cfg(unix)]
#[test]
fn a_folder_a_fifo_and_a_dangling_link_are_io() {
    let t = small("files");
    let open = |p: &Path| LoadDerived::open(p, &t.lex).err();
    assert_eq!(open(&t.dir), Some(E::Io), "a folder");
    assert_eq!(open(&t.dir.join("none.sjld")), Some(E::Io));
    let link = t.dir.join("link.sjld");
    std::os::unix::fs::symlink(t.dir.join("nowhere"), &link).unwrap();
    assert_eq!(open(&link), Some(E::Io), "a dangling link");
    let fifo = t.dir.join("fifo.sjld");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    assert_eq!(open(&fifo), Some(E::Io), "a FIFO, without waiting for a writer");
    std::fs::write(t.dir.join("empty.sjld"), "").unwrap();
    assert_eq!(open(&t.dir.join("empty.sjld")), Some(E::Size));
}

/// The derivation is pinned: the image of the fixed input is these bytes. A change to the format or to how the parts are made moves them; then `VERSION` or
/// `DERIVE_VERSION` goes up by one, and `packaging/linux/data-abi` with it. (They also hold the hash of the lexicon file: a change there moves them with no
/// change here.)
const PINNED: (u32, u32, &str) = (1, 1, "a5357e200cc97d884fc3aec2af24102e0fcfa6be263c0b89adb4aa4db5e5ea94");

#[test]
fn the_fixed_input_builds_the_pinned_image() {
    let got = crate::eval::sha256_hex(&small("pinned").image);
    // The values are log10 of sums of powers: pinned where the other float goldens are made (macOS); elsewhere the last bit is the platform's.
    if cfg!(target_os = "macos") {
        assert_eq!((VERSION, DERIVE_VERSION, got.as_str()), PINNED, "the file's bytes changed: add one to VERSION or DERIVE_VERSION and to packaging/linux/data-abi, then pin the new hash");
    }
}

/// Which rows of a layer change what the reading table reads (`Lexicon::reading_table_is_the_cores`).
#[test]
fn only_rows_that_touch_one_character_words_change_the_reading_table() {
    let core = Lexicon::parse_with(BASE, None).unwrap();
    assert!(core.reading_table_is_the_cores(), "no layer");
    for (rows, want, what) in [
        ("ㄅㄚ-ㄅㄚ\t甲甲\t-5\tmedical\n", true, "a word of two characters"),
        ("ㄅㄚ-ㄅㄚ\t甲乙\t-1\tmedical\n", true, "a word of two characters that the core has"),
        ("ㄉㄚ\t甲\t-5\tmedical\n", false, "a one-syllable reading"),
        ("ㄉㄚ\t己\t-5\tmedical\n", false, "a one-syllable reading of a character that only the layer has"),
        ("ㄅㄚ-ㄅㄚ\t甲\t0\tmedical\n", false, "a character of the core under a reading of two syllables"),
        ("ㄅㄚ-ㄅㄚ\t己\t0\tmedical\n", true, "a character that only the layer has"),
        ("ㄅㄚ-ㄅㄚ\t甲乙\t-1\tmedical\nㄅㄚ-ㄅㄚ\t甲\t0\tmedical\n", false, "a character of the core beside a word that changes nothing"),
    ] {
        let lex = core.with_layer(rows).unwrap();
        assert_eq!(lex.reading_table_is_the_cores(), want, "{what}");
        let of = |l: &Lexicon| ReadingDecode::new(l, BASE).with_exempt(EXEMPT).unwrap().with_mass(l, BASE).with_syllable_norm(l);
        assert!(!want || of(&lex).same_bits(&of(&core)), "{what}: the table is another one");
    }
}
