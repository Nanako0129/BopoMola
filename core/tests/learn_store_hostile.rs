//! docs/spec/learning.md §10, §13.1: a learning file somebody else wrote or damaged. The byte-level shapes of the header, the
//! numbers, the readings and the control characters, a file that is not a plain file of ours, and random damage.
//! Temporary directories and made-up records only; a failure names the case, never a record (R2).

use core::learn_store::{LearnStore, Opened, CORRUPT, FILE, HEADER};
use std::fs;
use std::path::PathBuf;

/// A store directory under the system temporary directory, removed when the test ends.
struct Temp {
    parent: PathBuf,
    dir: PathBuf,
}

impl Temp {
    fn new() -> Temp {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let parent =
            std::env::temp_dir().join(format!("shanjie-learn-hostile-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&parent);
        let dir = parent.join("shanjie");
        fs::create_dir_all(&dir).unwrap();
        Temp { parent, dir }
    }

    fn with_file(bytes: &[u8]) -> Temp {
        let t = Temp::new();
        fs::write(t.dir.join(FILE), bytes).unwrap();
        t
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.parent);
    }
}

const GOOD: &str = "中文\tㄅㄚˇ\t把\t1\t20000\n";

#[test]
fn a_byte_order_mark_or_a_crlf_header_is_quarantined_byte_for_byte() {
    for (name, bytes) in [
        ("byte order mark", format!("\u{feff}{HEADER}\n{GOOD}").into_bytes()),
        ("CRLF header", format!("{HEADER}\r\n{GOOD}").into_bytes()),
    ] {
        let t = Temp::with_file(&bytes);
        let (_, records, opened) = LearnStore::open(&t.dir).unwrap();
        assert_eq!(opened, Opened::Corrupt, "{name}");
        assert!(records.is_empty(), "{name}");
        assert!(!t.dir.join(FILE).exists(), "{name}");
        assert!(fs::read(t.dir.join(CORRUPT)).unwrap() == bytes, "{name}: the quarantined copy differs");
    }
}

/// Each number alone in a file: it is taken or skipped, and a taken one reads back as itself after a rewrite.
#[test]
fn numbers_at_the_edges_are_taken_or_skipped_and_round_trip() {
    let weights = [
        ("1e400", false),
        ("NaN", false),
        ("inf", false),
        ("-1e-300", false),
        (" 1", false),
        ("0x10", false),
        ("", false),
        ("-0", true),
        ("+1", true),
        ("1e308", true),
        ("5e-324", true),
    ];
    let days = [
        ("-1", false),
        ("2932897", false),
        ("99999999999999999999", false),
        ("1.0", false),
        ("", false),
        ("+20000", true),
        ("0", true),
        ("2932896", true),
    ];
    let lines = weights
        .iter()
        .map(|(w, ok)| (format!("中文\tㄅㄚˇ\t把\t{w}\t20000\n"), format!("weight {w:?}"), *ok))
        .chain(days.iter().map(|(d, ok)| (format!("中文\tㄅㄚˇ\t把\t1\t{d}\n"), format!("day {d:?}"), *ok)));
    for (line, name, ok) in lines {
        let t = Temp::with_file(format!("{HEADER}\n{line}").as_bytes());
        let (store, records, opened) = LearnStore::open(&t.dir).unwrap();
        assert_eq!(opened, Opened::Loaded { skipped: usize::from(!ok) }, "{name}");
        assert_eq!(records.len(), usize::from(ok), "{name}");
        store.save(&records).unwrap();
        let (_, again, opened) = LearnStore::open(&t.dir).unwrap();
        assert_eq!(opened, Opened::Loaded { skipped: 0 }, "{name} after a rewrite");
        assert!(again == records, "{name} did not read back as itself");
    }
}

#[test]
fn empty_syllables_and_control_characters_are_skipped() {
    let bad = [
        ("a trailing hyphen", "\tㄅㄚˇ-\t把手\t1\t20000\n"),
        ("a leading hyphen", "\t-ㄅㄚˇ\t把手\t1\t20000\n"),
        ("a doubled hyphen", "\tㄅㄚˇ--ㄅㄚˇ\t把手\t1\t20000\n"),
        ("no reading", "\t\t把手\t1\t20000\n"),
        ("no word", "\tㄅㄚˇ-ㄅㄚˇ\t\t1\t20000\n"),
        ("NUL in the word", "\tㄅㄚˇ-ㄅㄚˇ\t把\0手\t1\t20000\n"),
        ("U+0085 in the word", "\tㄅㄚˇ-ㄅㄚˇ\t把\u{85}手\t1\t20000\n"),
        ("CR in the word", "\tㄅㄚˇ-ㄅㄚˇ\t把手\r\t1\t20000\n"),
        ("CR in the reading", "\tㄅㄚˇ\r-ㄅㄚˇ\t把手\t1\t20000\n"),
        ("CR in the context", "中\r\tㄅㄚˇ-ㄅㄚˇ\t把手\t1\t20000\n"),
        ("CR after the weight", "\tㄅㄚˇ-ㄅㄚˇ\t把手\t1\r\t20000\n"),
        ("CR after the day", "\tㄅㄚˇ-ㄅㄚˇ\t把手\t1\t20000\r\n"),
    ];
    for (name, line) in bad {
        let t = Temp::with_file(format!("{HEADER}\n{line}{GOOD}").as_bytes());
        let (_, records, opened) = LearnStore::open(&t.dir).unwrap();
        assert_eq!(opened, Opened::Loaded { skipped: 1 }, "{name}");
        assert_eq!(records.len(), 1, "{name}: the good line after it");
    }
}

#[cfg(unix)]
mod files {
    use super::*;
    use core::learn::{Learner, Record, CAPACITY, HALF_LIFE_DAYS, NEWWORD, NEWWORD_CAP, PRUNE_FLOOR};
    use core::learn_store::StoreError;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_directory_in_place_of_the_file_is_corrupt_and_left_alone() {
        let t = Temp::new();
        let inside = t.dir.join(FILE).join("inside");
        fs::create_dir(t.dir.join(FILE)).unwrap();
        fs::write(&inside, b"kept").unwrap();
        let (_, records, opened) = LearnStore::open(&t.dir).unwrap();
        assert_eq!(opened, Opened::Corrupt);
        assert!(records.is_empty());
        assert_eq!(fs::read(&inside).unwrap(), b"kept");
        assert!(!t.dir.join(CORRUPT).exists());
    }

    #[test]
    fn an_unreadable_file_is_an_error_and_stays() {
        let bytes = format!("{HEADER}\n{GOOD}");
        let t = Temp::with_file(bytes.as_bytes());
        let file = t.dir.join(FILE);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&file).is_ok() {
            return; // root reads anything
        }
        assert_eq!(LearnStore::open(&t.dir).err(), Some(StoreError::Io));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(fs::read(&file).unwrap() == bytes.as_bytes(), "the file changed");
    }

    #[test]
    fn a_hard_link_is_never_written_through() {
        let bytes = format!("{HEADER}\n{GOOD}");
        let t = Temp::new();
        let elsewhere = t.parent.join("elsewhere");
        fs::write(&elsewhere, &bytes).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&elsewhere, t.dir.join(FILE)).unwrap();
        let (store, records, opened) = LearnStore::open(&t.dir).unwrap();
        assert_eq!((opened, records.len()), (Opened::Loaded { skipped: 0 }, 1));
        assert_eq!(store.append(&records), Err(StoreError::Io), "two links: append must refuse");
        assert!(fs::read(&elsewhere).unwrap() == bytes.as_bytes(), "append wrote through the link");
        store.save(&[]).unwrap();
        assert!(fs::read(&elsewhere).unwrap() == bytes.as_bytes(), "save wrote through the link");
        assert!(fs::read(t.dir.join(FILE)).unwrap() == format!("{HEADER}\n").as_bytes());
    }

    /// Forty made-up records over every kind of context key.
    fn base() -> Vec<u8> {
        let rows = [
            ("", "ㄅㄚˇ-ㄕㄡˇ", "把手"),
            ("中", "ㄅㄚˇ-ㄕㄡˇ", "把手"),
            ("中文", "ㄅㄚˇ", "把"),
            ("^>$", "ㄐㄧㄣ-ㄊㄧㄢ", "今天"),
            ("^>ㄕˋ", "ㄗㄞˋ", "再"),
            ("^>ㄐㄧㄢˋ\u{1f}ㄧˋ", "ㄓㄠˋ", "照"),
            ("^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}$", "ㄓㄠˋ", "照"),
            ("#", "ㄅㄚˇ-ㄕㄡˇ", "把首"),
            ("^en:k", "ㄕㄨ", "K書"),
            ("他們", "_punct_，", "，"),
        ];
        let mut out = format!("{HEADER}\n");
        for i in 0..40 {
            let (context, reading, word) = rows[i % rows.len()];
            // The first ten carry the key alone; the later ones are newer versions, as appends leave them.
            out.push_str(&format!("{context}\t{reading}\t{word}\t{}\t{}\n", 0.25 * (i + 1) as f64, 19_990 + i));
        }
        out.into_bytes()
    }

    fn pruned_as_the_rules_say(records: Vec<Record>, today: i64) -> bool {
        let mut learner = Learner::from_records(records);
        learner.prune(today);
        let left = learner.records();
        let new = left.iter().filter(|r| r.context == NEWWORD).count();
        new <= NEWWORD_CAP
            && left.len() - new <= CAPACITY
            && left.iter().all(|r| r.weight * 0.5f64.powf((today - r.day).max(0) as f64 / HALF_LIFE_DAYS) >= PRUNE_FLOOR)
    }

    #[test]
    fn random_damage_never_panics_and_what_loads_round_trips() {
        const SEED: u64 = 0x5EED_CFC0_0004_0001;
        const ROUNDS: usize = 5_000;
        const SPECIALS: &[u8] = b"\t\n\r-^>#:$0\x00\x1f\xff";
        let base = base();
        let mut state = SEED;
        let mut below = |n: usize| -> usize {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let t = Temp::new();
        let file = t.dir.join(FILE);
        let (mut loaded, mut damaged, mut corrupt) = (0, 0, 0);
        for round in 0..ROUNDS {
            let mut buf = base.clone();
            for _ in 0..=below(6) {
                let at = below(buf.len());
                match below(5) {
                    0 | 1 => buf[at] ^= 1 << below(8),
                    2 => buf.insert(at, SPECIALS[below(SPECIALS.len())]),
                    3 => {
                        buf.remove(at);
                    }
                    // A whole line of random bytes, at the start of a line.
                    _ => {
                        let at = buf[..at].iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
                        let junk: Vec<u8> = (0..below(60)).map(|_| below(256) as u8).chain([b'\n']).collect();
                        buf.splice(at..at, junk);
                    }
                }
            }
            fs::write(&file, &buf).unwrap();
            let (store, records, opened) = LearnStore::open(&t.dir).unwrap();
            match opened {
                Opened::Loaded { skipped } => {
                    loaded += 1;
                    damaged += usize::from(skipped > 0);
                }
                _ => {
                    corrupt += 1;
                    continue;
                }
            }
            store.save(&records).unwrap();
            let (_, again, opened) = LearnStore::open(&t.dir).unwrap();
            assert_eq!(opened, Opened::Loaded { skipped: 0 }, "seed {SEED:#x} round {round}");
            assert!(again == records, "seed {SEED:#x} round {round}: the rewrite read back differently");
            for today in [0, 20_000, 2_932_896] {
                assert!(pruned_as_the_rules_say(records.clone(), today), "seed {SEED:#x} round {round}: prune on day {today}");
            }
        }
        // The rounds reached both outcomes, and lines were really skipped.
        assert!(loaded >= ROUNDS / 2 && damaged >= ROUNDS / 4 && corrupt >= 50, "loaded {loaded}, damaged {damaged}, corrupt {corrupt}");
    }
}
