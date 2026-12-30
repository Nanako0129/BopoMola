//! docs/spec/english-mixed.md §4.9: the words the user keeps as typed although the table of official writings (§4.4) has them. This file is the one
//! place that knows the two forms of the list: the text the C ABI takes (`parse_keep_lower_bulk`) and the file the hosts keep
//! (`parse_keep_lower_file`). Privacy (docs/spec/privacy.md §6.3): the words are the user's own, so nothing here prints one, no type that holds them has
//! `Debug`, an error is a kind only, and a list that goes is overwritten first.

use crate::engine::{wipe, wipe_list};
use std::collections::HashSet;

/// The most bytes either form may have.
pub const MAX_KEEP_LOWER_BYTES: usize = 16_384;
/// The most different words a list may have.
pub const MAX_KEEP_LOWER_WORDS: usize = 500;
/// The longest word, in letters: as long as an English run gets.
pub const KEEP_LOWER_TOKEN_MAX: usize = 32;
/// The first line of the file.
pub const KEEP_LOWER_HEADER_V1: &str = "#shanjie-english-keep-lower v1";

const HEADER_ANY: &[u8] = b"#shanjie-english-keep-lower v";
const BOM: &[u8] = b"\xEF\xBB\xBF";

/// The text for the engine is not a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepLowerError {
    Invalid,
}

/// Why a file is not read. Either way it is not to be overwritten without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepLowerFileError {
    /// Not such a file, or damaged.
    Corrupt,
    /// Written by a later version.
    Newer,
}

/// The words, in lower case. No `Debug`.
#[derive(Default, PartialEq, Eq)]
pub struct KeepLowerSet(HashSet<String>);

impl KeepLowerSet {
    /// Whether the word whose lower case is `lower` stays as typed.
    pub fn contains(&self, lower: &str) -> bool {
        self.0.contains(lower)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds `token` (`is_token`) in lower case; false when the list is full.
    fn add(&mut self, token: &[u8]) -> bool {
        let mut word: String = token.iter().map(|b| char::from(b.to_ascii_lowercase())).collect();
        if self.0.contains(&word) {
            wipe(&mut word);
            return true;
        }
        if self.0.len() == MAX_KEEP_LOWER_WORDS {
            wipe(&mut word);
            return false;
        }
        self.0.insert(word)
    }

    fn into_sorted(mut self) -> Vec<String> {
        let mut words: Vec<String> = self.0.drain().collect();
        words.sort_unstable();
        words
    }
}

impl Drop for KeepLowerSet {
    fn drop(&mut self) {
        self.0.drain().for_each(|mut w| wipe(&mut w));
    }
}

/// Overwrites and drops a list `parse_keep_lower_file` gave.
pub fn wipe_words(words: &mut Vec<String>) {
    words.iter_mut().for_each(wipe);
    words.clear();
}

/// Overwrites and empties the bytes of either form.
pub fn wipe_bytes(bytes: &mut Vec<u8>) {
    wipe_list(bytes, 0);
}

fn is_token(b: &[u8]) -> bool {
    (1..=KEEP_LOWER_TOKEN_MAX).contains(&b.len()) && b.iter().all(u8::is_ascii_alphabetic)
}

/// Printable ASCII, tabs and line ends (`\n` or `\r\n`), nothing else anywhere. That it is UTF-8 follows.
fn is_plain(bytes: &[u8]) -> bool {
    bytes.iter().enumerate().all(|(i, b)| match b {
        b'\t' | b'\n' | 0x20..=0x7E => true,
        b'\r' => bytes.get(i + 1) == Some(&b'\n'),
        _ => false,
    })
}

/// The words of `shanjie_engine_set_english_keep_lower`: letters only, apart by line ends, commas, semicolons, spaces or tabs. There are no comments: a `#`
/// is refused like any other character. Refused whole, never in part.
pub fn parse_keep_lower_bulk(bytes: &[u8]) -> Result<KeepLowerSet, KeepLowerError> {
    if bytes.len() > MAX_KEEP_LOWER_BYTES || !is_plain(bytes) {
        return Err(KeepLowerError::Invalid);
    }
    let mut set = KeepLowerSet::default();
    for token in bytes.split(|b| matches!(b, b'\r' | b'\n' | b',' | b';' | b' ' | b'\t')).filter(|t| !t.is_empty()) {
        if !is_token(token) || !set.add(token) {
            return Err(KeepLowerError::Invalid);
        }
    }
    Ok(set)
}

/// The words of the file, sorted, in lower case: the first line is `KEEP_LOWER_HEADER_V1`, every other line one word or empty. One BOM in front is let
/// through. The caller overwrites the list when it is done (`wipe_words`).
pub fn parse_keep_lower_file(bytes: &[u8]) -> Result<Vec<String>, KeepLowerFileError> {
    let text = bytes.strip_prefix(BOM).unwrap_or(bytes);
    let (header, rest) = match text.iter().position(|&b| b == b'\n') {
        Some(nl) => (text[..nl].strip_suffix(b"\r").unwrap_or(&text[..nl]), &text[nl + 1..]),
        None => (text, &[][..]),
    };
    if header != KEEP_LOWER_HEADER_V1.as_bytes() {
        return Err(if is_other_version(header) { KeepLowerFileError::Newer } else { KeepLowerFileError::Corrupt });
    }
    if bytes.len() > MAX_KEEP_LOWER_BYTES || !is_plain(rest) {
        return Err(KeepLowerFileError::Corrupt);
    }
    let mut set = KeepLowerSet::default();
    for line in rest.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).filter(|l| !l.is_empty()) {
        if !is_token(line) || !set.add(line) {
            return Err(KeepLowerFileError::Corrupt);
        }
    }
    Ok(set.into_sorted())
}

/// A header with a version number that is not 1 (`v01` is neither: no version wrote it).
fn is_other_version(header: &[u8]) -> bool {
    let Some(digits) = header.strip_prefix(HEADER_ANY).filter(|d| !d.is_empty() && d.iter().all(u8::is_ascii_digit)) else { return false };
    let from = digits.iter().position(|&d| d != b'0').unwrap_or(digits.len());
    &digits[from..] != b"1"
}

/// The file with these words: the header, then one word a line, sorted, in lower case, none twice. No words: the header alone. A word that is no
/// `[A-Za-z]{1,32}` is left out, since one such line would make the whole file unreadable. The caller checks the result before it writes it: more than
/// `MAX_KEEP_LOWER_WORDS` words, or more than `MAX_KEEP_LOWER_BYTES` bytes (from 496 words of 32 letters), would be refused when read.
pub fn format_keep_lower_file(words: &[String]) -> Vec<u8> {
    let words = in_order(words);
    let mut out = Vec::with_capacity(KEEP_LOWER_HEADER_V1.len() + 1 + words.iter().map(|w| w.len() + 1).sum::<usize>());
    out.extend_from_slice(KEEP_LOWER_HEADER_V1.as_bytes());
    out.push(b'\n');
    for w in words {
        out.extend(w.bytes().map(|b| b.to_ascii_lowercase()));
        out.push(b'\n');
    }
    out
}

/// The same words as `shanjie_engine_set_english_keep_lower` takes them: no header, a line end between two words. No words: nothing. What
/// `parse_keep_lower_file` read always fits.
pub fn format_keep_lower_bulk(words: &[String]) -> Vec<u8> {
    let words = in_order(words);
    let mut out = Vec::with_capacity(words.iter().map(|w| w.len() + 1).sum());
    for (i, w) in words.into_iter().enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        out.extend(w.bytes().map(|b| b.to_ascii_lowercase()));
    }
    out
}

/// The words of the list in the order of their lower case, each once. Borrowed: no copy to overwrite.
fn in_order(words: &[String]) -> Vec<&str> {
    fn lower(w: &str) -> impl Iterator<Item = u8> + '_ {
        w.bytes().map(|b| b.to_ascii_lowercase())
    }
    let mut list: Vec<&str> = words.iter().map(String::as_str).filter(|w| is_token(w.as_bytes())).collect();
    list.sort_by(|a, b| lower(a).cmp(lower(b)));
    list.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(text: &[u8]) -> Option<Vec<String>> {
        parse_keep_lower_bulk(text).ok().map(KeepLowerSet::into_sorted)
    }
    /// The file with `rest` behind the header line.
    fn file(rest: &str) -> Vec<u8> {
        format!("{KEEP_LOWER_HEADER_V1}\n{rest}").into_bytes()
    }
    /// The `i`th of many different words of `n` letters.
    fn word(i: usize, n: usize) -> String {
        let tail: String = [i / 676, i / 26 % 26, i % 26].iter().map(|&d| (b'a' + d as u8) as char).collect();
        "x".repeat(n - 3) + &tail
    }
    fn words(count: usize, n: usize) -> Vec<String> {
        (0..count).map(|i| word(i, n)).collect()
    }

    /// Bytes neither form may have anywhere, also between two good words.
    const NEVER: [&[u8]; 9] = [b"\0", b"\r", b"\x1b", b"\x7f", b"\x0b", b"\xff", "é".as_bytes(), "\u{202e}".as_bytes(), "\u{ff41}".as_bytes()];

    #[test]
    fn the_text_for_the_engine() {
        for (text, want) in [
            ("", &[][..]),
            (" \n\r\n\t,;", &[]),
            ("macos", &["macos"]),
            ("macOS,git;Python rust\tnpm\r\ngo\n\nGIT", &["git", "go", "macos", "npm", "python", "rust"]),
        ] {
            assert_eq!(bulk(text.as_bytes()).unwrap(), want, "{text:?}");
        }
        for bad in ["#git", "git # x", KEEP_LOWER_HEADER_V1, "gta6", "wi-fi", "a.b", "a_b", "'a'", "a\\b"] {
            assert!(bulk(bad.as_bytes()).is_none(), "{bad:?}");
        }
        assert!(bulk(&file("git")).is_none(), "the file is not this text");
        assert!(bulk(b"\xEF\xBB\xBFgit").is_none(), "no BOM");
        for b in NEVER {
            assert!(bulk(&[b"git ", b, b" npm"].concat()).is_none(), "{b:?}");
            assert!(bulk(&[b"git", b].concat()).is_none(), "{b:?} at the end");
        }
    }

    #[test]
    fn the_file() {
        for (rest, want) in [("", &[][..]), ("macOS\n", &["macos"]), ("npm\r\n\r\nGit\n\ngit", &["git", "npm"])] {
            assert_eq!(parse_keep_lower_file(&file(rest)).unwrap(), want, "{rest:?}");
            assert_eq!(parse_keep_lower_file(&[BOM, &file(rest)].concat()).unwrap(), want, "{rest:?} behind a BOM");
        }
        assert_eq!(parse_keep_lower_file(KEEP_LOWER_HEADER_V1.as_bytes()).unwrap(), [""; 0], "no line end");
        assert_eq!(parse_keep_lower_file(format!("{KEEP_LOWER_HEADER_V1}\r\ngit\r\n").as_bytes()).unwrap(), ["git"]);
        for bad in ["# a comment\n", "git npm\n", "git,npm\n", " git\n", "git \n", "\t\n", "gta6\n", KEEP_LOWER_HEADER_V1] {
            assert_eq!(parse_keep_lower_file(&file(bad)), Err(KeepLowerFileError::Corrupt), "{bad:?}");
        }
        for bad in ["", "\n", "git\n", " #shanjie-english-keep-lower v1\n", "\n#shanjie-english-keep-lower v1\n", "#shanjie-english-keep-lower v1 \n", "#shanjie-english-keep-lower\n",
            "#shanjie-english-keep-lower v\n", "#shanjie-english-keep-lower v1x\n", "#shanjie-english-keep-lower v01\n", "#shanjie-english-keep-lower V2\n", "\u{feff}\u{feff}#shanjie-english-keep-lower v1\n", "\u{feff}"]
        {
            assert_eq!(parse_keep_lower_file(bad.as_bytes()), Err(KeepLowerFileError::Corrupt), "{bad:?}");
        }
        for newer in ["2", "10", "11", "0", "99999999999999999999999999"] {
            let text = format!("#shanjie-english-keep-lower v{newer}\nwhat = \"ever\"\n");
            assert_eq!(parse_keep_lower_file(text.as_bytes()), Err(KeepLowerFileError::Newer), "{newer}");
        }
        // Version recognition runs before v1 byte-limit and ASCII checks so future UTF-8 or larger files still classify as Newer.
        assert_eq!(parse_keep_lower_file("#shanjie-english-keep-lower v2\n字\n".as_bytes()), Err(KeepLowerFileError::Newer));
        assert_eq!(parse_keep_lower_file("#shanjie-english-keep-lower v2\r\n字\r\n".as_bytes()), Err(KeepLowerFileError::Newer));
        assert_eq!(parse_keep_lower_file(&[BOM, "#shanjie-english-keep-lower v2\n字\n".as_bytes()].concat()), Err(KeepLowerFileError::Newer));
        assert_eq!(parse_keep_lower_file(b"#shanjie-english-keep-lower v2\r"), Err(KeepLowerFileError::Corrupt));
        let mut big_v2 = b"#shanjie-english-keep-lower v2\n".to_vec();
        big_v2.resize(MAX_KEEP_LOWER_BYTES + 128, b'a');
        assert_eq!(parse_keep_lower_file(&big_v2), Err(KeepLowerFileError::Newer));
        for b in NEVER {
            assert_eq!(parse_keep_lower_file(&[&file("git\n")[..], b, b"npm\n"].concat()), Err(KeepLowerFileError::Corrupt), "{b:?}");
        }
    }

    #[test]
    fn the_limits() {
        assert_eq!(bulk(word(0, 32).as_bytes()).unwrap().len(), 1);
        assert!(bulk(word(0, 33).as_bytes()).is_none());
        let (most, over) = (words(500, 8), words(501, 8));
        assert_eq!(bulk(most.join(" ").as_bytes()).unwrap(), most);
        assert!(bulk(over.join(" ").as_bytes()).is_none());
        assert_eq!(bulk([most.join(" "), most.join(" ").to_uppercase()].join("\n").as_bytes()).unwrap(), most, "the same words again do not count");
        assert_eq!(parse_keep_lower_file(&file(&most.join("\n"))).unwrap(), most);
        assert_eq!(parse_keep_lower_file(&file(&over.join("\n"))), Err(KeepLowerFileError::Corrupt));
        // Bytes, with nothing else wrong.
        let padded = |text: &[u8], n: usize| [text, &vec![b'\n'; n - text.len()]].concat();
        assert!(bulk(&padded(b"git", MAX_KEEP_LOWER_BYTES)).is_some() && bulk(&padded(b"git", MAX_KEEP_LOWER_BYTES + 1)).is_none());
        assert!(parse_keep_lower_file(&padded(&file("git"), MAX_KEEP_LOWER_BYTES)).is_ok());
        assert_eq!(parse_keep_lower_file(&padded(&file("git"), MAX_KEEP_LOWER_BYTES + 1)), Err(KeepLowerFileError::Corrupt));
    }

    #[test]
    fn what_is_written_is_read_back() {
        let list = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(format_keep_lower_file(&[]), file(""));
        assert_eq!(format_keep_lower_bulk(&[]), b"");
        // Sorted, in lower case, once each; what is no word is left out.
        let some = list(&["macOS", "git", "Git", "gta6", "", "a b", "Zsh", "ansi"]);
        assert_eq!(format_keep_lower_file(&some), file("ansi\ngit\nmacos\nzsh\n"));
        assert_eq!(format_keep_lower_bulk(&some), b"ansi\ngit\nmacos\nzsh");
        for w in [Vec::new(), list(&["git"]), words(500, 8), words(495, 32)] {
            let written = format_keep_lower_file(&w);
            let read = parse_keep_lower_file(&written).unwrap();
            assert_eq!(read, w);
            assert_eq!(format_keep_lower_file(&read), written);
            assert_eq!(bulk(&format_keep_lower_bulk(&read)).unwrap(), w, "and on to the engine");
        }
        // The two limits do not meet: the longest words fill the bytes first, and the reader says so.
        assert_eq!(parse_keep_lower_file(&format_keep_lower_file(&words(496, 32))), Err(KeepLowerFileError::Corrupt));
    }

    /// Random bytes and random damage to a good text: an answer, and never a word that is none.
    #[test]
    fn any_bytes_get_an_answer() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let alphabet = b"aZ# \t\r\n,;v12\0\xEF\xBB\xBF\x7f";
        let (mut read, mut refused) = (0, 0);
        for round in 0..200_000 {
            let mut text = if round % 2 == 0 { file("git\nmacos\r\n") } else { Vec::new() };
            for _ in 0..next(6) {
                let at = next(text.len() + 1);
                match next(3) {
                    0 if at < text.len() => drop(text.remove(at)),
                    1 => text.truncate(at),
                    _ => text.insert(at, alphabet[next(alphabet.len())]),
                }
            }
            for words in [parse_keep_lower_file(&text).ok(), bulk(&text)] {
                match words {
                    Some(w) => {
                        read += 1;
                        assert!(w.iter().all(|w| is_token(w.as_bytes()) && w.bytes().all(|b| b.is_ascii_lowercase())) && w.is_sorted());
                    }
                    None => refused += 1,
                }
            }
        }
        assert!(read > 1000 && refused > 1000, "premise: {read} read, {refused} refused");
    }

    #[test]
    fn what_goes_is_overwritten() {
        let mut w = vec!["secretword".to_string()];
        wipe_words(&mut w);
        let mut b = b"secretword".to_vec();
        wipe_bytes(&mut b);
        assert!(w.is_empty() && b.is_empty());
    }
}
