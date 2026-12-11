//! PACK-DUP (docs/spec/lexicon-and-packs.md §1.1): two enabled packs whose files share a (reading, word) build; the pack read first keeps its
//! row (`PACK_OOV` first, then `PACK_FILES` order) and the later row is dropped from the pack text before the layer is built.

use core::engine::{load_lexicon_packs_detailed, read_packs_detailed, read_packs_split, PACK_ACG, PACK_BEAUTY, PACK_FILES, PACK_IT, PACK_MEDICAL, PACK_MEME, PACK_OOV};
use core::{Error, Lexicon};
use std::path::{Path, PathBuf};

const BASE: &str = "ㄅㄚ 八 -3\nㄅㄚ 巴 -4\nㄅㄚ-ㄅㄚ 爸爸 -4\nㄇㄚ 媽 -3\nㄇㄚ 嗎 -5\n";
const OVERLAY: &str = "ㄅㄚ\t吧\t-4\twikt\n";

fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}

/// A fresh packs folder holding `files` (name, text); removed when dropped.
struct Packs(PathBuf);

impl Packs {
    fn new(tag: &str, files: &[(&str, &str)]) -> Packs {
        // The guard exists before anything is written, so a failed write is cleaned up too.
        let packs = Packs(std::env::temp_dir().join(format!("shanjie-pack-dup-{tag}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&packs.0);
        std::fs::create_dir_all(&packs.0).unwrap();
        for (name, text) in files {
            std::fs::write(packs.0.join(name), text).unwrap();
        }
        packs
    }
}

impl Drop for Packs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn core_lex() -> Lexicon {
    Lexicon::parse_with(BASE, Some(OVERLAY)).unwrap()
}

/// What `read_packs_split` returned before PACK-DUP: the enabled files joined in reading order, and the length of the `PACK_OOV` part.
fn plain_join(dir: &Path, mask: u32) -> (String, usize) {
    let (mut text, mut oov_len) = (String::new(), 0);
    for oov in [true, false] {
        for (bit, name) in PACK_FILES {
            if mask & bit == 0 || (bit & PACK_OOV != 0) != oov {
                continue;
            }
            if let Ok(t) = std::fs::read_to_string(dir.join(name)) {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&t);
            }
        }
        if oov {
            oov_len = text.len();
        }
    }
    (text, oov_len)
}

/// (a) The earlier pack's row stays whether the later row scores higher or lower; the layer builds and reads as the text with the earlier row only.
#[test]
fn the_pack_read_first_keeps_a_shared_row() {
    let key = ["ㄆㄧㄚ".to_string()];
    for later in ["-4", "-6"] {
        let p = Packs::new(&format!("a{later}"), &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", &format!("ㄆㄧㄚ\t啪\t{later}\tmeme\nㄆㄧㄚ-ㄆㄧㄚ\t啪啪\t-6\tmeme\n"))]);
        let mask = PACK_IT | PACK_MEME;
        let (plain, _) = plain_join(&p.0, mask);
        assert_eq!(core_lex().with_layer(&plain).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "premise: the plain join fails to build");
        let (text, oov_len) = read_packs_split(&p.0, mask).unwrap();
        assert_eq!((text.as_str(), oov_len), ("ㄆㄧㄚ\t啪\t-5\tit\nㄆㄧㄚ-ㄆㄧㄚ\t啪啪\t-6\tmeme\n", 0), "later row at {later}");
        let got = core_lex().with_layer(&text).unwrap();
        let want = core_lex().with_layer("ㄆㄧㄚ\t啪\t-5\tit\nㄆㄧㄚ-ㄆㄧㄚ\t啪啪\t-6\tmeme\n").unwrap();
        assert_eq!(got.entries(&key), want.entries(&key));
        assert_eq!(got.entries(&key), vec![("啪", -5.0)], "the earlier pack's score");
        assert_eq!(got.word_info("啪").map(|x| x.1), want.word_info("啪").map(|x| x.1));
    }
}

/// (b), text part: the anime pack (`PACK_OOV`) is read first, so its row stays and the prefix is the anime text alone.
#[test]
fn the_oov_pack_keeps_its_row_and_its_prefix() {
    let acg = "ㄆㄧㄚ\t啪\t-7\tacg-oov\nㄇㄚ-ㄌㄚ\t麻辣\t-6\tacg\n";
    let p = Packs::new("b", &[("acg-add.tsv", acg), ("medical-add.tsv", "ㄆㄧㄚ\t啪\t-3\tmedical\nㄊㄧㄥ\t聽\t-5\tmedical\n")]);
    let mask = PACK_ACG | PACK_MEDICAL;
    let (text, oov_len) = read_packs_split(&p.0, mask).unwrap();
    assert_eq!(text, format!("{acg}ㄊㄧㄥ\t聽\t-5\tmedical\n"));
    assert_eq!(&text[..oov_len], read_packs_detailed(&p.0, mask & PACK_OOV).unwrap(), "the prefix is what the anime pack alone reads");
    assert_eq!(&text[..oov_len], acg);
    let lex = core_lex().with_layer_exempt(&text, oov_len).unwrap();
    assert_eq!(lex.entries(&["ㄆㄧㄚ".to_string()]), vec![("啪", -7.0)]);
}

/// (d) Kept for the layer to refuse: a repeat inside the later file (even though the earlier file has the row too), a repeat of a core row, and a
/// colloquial row of the later file.
#[test]
fn repeats_inside_a_file_core_repeats_and_colloquial_rows_still_fail() {
    let p = Packs::new("d1", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmeme\nㄆㄧㄚ\t啪\t-6\tmeme\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "a repeat inside one file");
    let p = Packs::new("d2", &[("it-add.tsv", "ㄅㄚ\t八\t-9\tit\n"), ("meme-add.tsv", "ㄇㄚ-ㄌㄚ\t麻辣\t-1\tmeme\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "a repeat of a core row");
    let p = Packs::new("d3", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tcolloq\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::LayerColloqRow { row: 2 }), "a colloquial row is never dropped");
    let p = Packs::new("d4", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmanual\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "a manual row is never dropped");
    let p = Packs::new("d5", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\r\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tcolloq\r\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::LayerColloqRow { row: 2 }), "a colloquial row with CRLF is never dropped either");
    let p = Packs::new("d6", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tmanual\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmeme\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "an earlier manual row does not drop a later row");
    // A file's last line ending in a bare CR: `str::lines()` strips that `\r` only when the join inserts `\n` inside the same partition.
    let p = Packs::new("d7", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tmanual\r"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmeme\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "an earlier manual row joined with LF in the same partition");
    let p = Packs::new("d8", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmanual\r")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer(&text).unwrap().entries(&["ㄆㄧㄚ".to_string()]), vec![("啪", -5.0)], "last-file EOF bare manual\\r is an ordinary tag and drops");
    let p = Packs::new("d9", &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmanual\r"), ("beauty-add.tsv", "ㄇㄚ-ㄌㄚ\t麻辣\t-6\tbeauty\n")]);
    let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME | PACK_BEAUTY).unwrap();
    assert_eq!(core_lex().with_layer(&text).err(), Some(Error::OverlayDuplicate { word_len: 1 }), "middle-file EOF bare manual\\r joined with LF in the same partition is manual");
    let p = Packs::new("d10", &[("acg-add.tsv", "ㄆㄧㄚ\t啪\t-5\tmanual\r"), ("meme-add.tsv", "ㄆㄧㄚ\t啪\t-4\tmeme\n")]);
    let (text, oov_len) = read_packs_split(&p.0, PACK_ACG | PACK_MEME).unwrap();
    assert_eq!(core_lex().with_layer_exempt(&text, oov_len).unwrap().entries(&["ㄆㄧㄚ".to_string()]), vec![("啪", -5.0)], "PACK_OOV EOF bare manual\\r is not followed by LF inside PackOov, so it is an ordinary tag");
    for (id, tag) in [("d11", "colloq\r"), ("d12", "manual\r\r\n"), ("d13", "colloq\r\r\n")] {
        let p = Packs::new(id, &[("it-add.tsv", "ㄆㄧㄚ\t啪\t-5\tit\n"), ("meme-add.tsv", &format!("ㄆㄧㄚ\t啪\t-4\t{tag}"))]);
        let (text, _) = read_packs_split(&p.0, PACK_IT | PACK_MEME).unwrap();
        assert_eq!(core_lex().with_layer(&text).unwrap().entries(&["ㄆㄧㄚ".to_string()]), vec![("啪", -5.0)], "{id}: {tag:?} is an ordinary tag for str::lines and drops");
    }
}

/// (e) Dropped rows (before or after a colloquial row, with multi-row uncounted earlier files) never shift the site of an error.
#[test]
fn a_dropped_row_does_not_shift_the_site_of_a_later_error() {
    let p = Packs::new(
        "e",
        &[("it-add.tsv", "ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ\t鼽鼽鼽鼽\t-5\tit\n"), ("meme-add.tsv", "ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ\t鼽鼽鼽鼽\t-4\tmeme\nㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ\t鼽鼽鼽\t-5\tcolloq\n")],
    );
    let e = load_lexicon_packs_detailed(&root().join("data/lexicon"), Some((&p.0, PACK_IT | PACK_MEME))).err().expect("a colloquial pack row fails the load").to_string();
    assert!(e.contains("meme-add.tsv") && e.contains("(row 2 of this pack file)"), "{e}");
    // Colloquial row BEFORE a dropped row, after a 2-row uncounted first file: omitting uncounted's row count would map the drop below the
    // colloquial row and shift its reported line from row 1 to row 2.
    let p = Packs::new(
        "e2",
        &[
            ("it-add.tsv", "ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ\t鼽鼽鼽鼽\t-5\tit\nㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄅㄚ\t鼽鼽鼽八\t-5\tit\n"),
            ("meme-add.tsv", "ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ\t鼽鼽鼽\t-5\tcolloq\nㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ-ㄑㄧㄡˊ\t鼽鼽鼽鼽\t-4\tmeme\n"),
        ],
    );
    let e = load_lexicon_packs_detailed(&root().join("data/lexicon"), Some((&p.0, PACK_IT | PACK_MEME))).err().expect("a colloquial pack row fails the load").to_string();
    assert!(e.contains("meme-add.tsv") && e.contains("(row 1 of this pack file)"), "{e}");
}

/// (f) With one pack file on, the text is the file byte for byte (with or without a last line break).
#[test]
fn one_pack_reads_as_its_file() {
    for t in ["ㄆㄧㄚ\t啪\t-4\tmeme\nㄆㄧㄚ\t啪\t-6\tmeme\n", "ㄆㄧㄚ\t啪\t-4\tmeme\r\nㄇㄚ-ㄌㄚ\t麻辣\t-1\tmeme"] {
        let p = Packs::new("f", &[("meme-add.tsv", t)]);
        assert_eq!(read_packs_split(&p.0, PACK_MEME).unwrap(), (t.to_string(), 0));
    }
}

/// §3.1: the shipped packs share no (reading, word), so for every one of the 128 masks the text and the prefix are the plain join's, and the
/// prefix is what the `PACK_OOV` packs alone read.
#[test]
fn every_mask_of_the_shipped_packs_reads_as_the_plain_join() {
    let dir = root().join("data/packs");
    for mask in 0..128u32 {
        let (text, oov_len) = read_packs_split(&dir, mask).unwrap();
        assert!((text.clone(), oov_len) == plain_join(&dir, mask), "mask {mask}: the deduped text differs from the plain join");
        assert_eq!(&text[..oov_len], read_packs_detailed(&dir, mask & PACK_OOV).unwrap(), "mask {mask}: the prefix");
    }
}
