//! Xiaohe Shuangpin (小鶴雙拼 / Flypy) phonology mapping, greedy 2-key segmentation,
//! and lazy toneless Bopomofo lexicon index.
//! R2 (docs/spec/privacy.md): `FlySeg` holds user keystrokes and never derives `Debug`
//! or formats keys into errors/logs.

use std::collections::{BTreeMap, HashMap};

use crate::{Lexicon, fuzzy};

/// Mandarin Bopomofo tone marks stripped to obtain a toneless syllable body.
const TONE_MARKS: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];

/// Strips Mandarin tone marks from a lexicon syllable (e.g. `"ㄏㄠˇ"` -> `"ㄏㄠ"`).
#[inline]
pub fn strip_tone(syl: &str) -> &str {
    syl.trim_matches(TONE_MARKS)
}

/// Maps a single consonant key in Xiaohe Shuangpin to its Bopomofo initial glyph.
/// Returns `None` for zero-initial vowel/carrier keys (`a`, `e`, `o`, `y`, `w`).
#[inline]
pub fn initial_bopo(c: char) -> Option<&'static str> {
    match c.to_ascii_lowercase() {
        'b' => Some("ㄅ"),
        'p' => Some("ㄆ"),
        'm' => Some("ㄇ"),
        'f' => Some("ㄈ"),
        'd' => Some("ㄉ"),
        't' => Some("ㄊ"),
        'n' => Some("ㄋ"),
        'l' => Some("ㄌ"),
        'g' => Some("ㄍ"),
        'k' => Some("ㄎ"),
        'h' => Some("ㄏ"),
        'j' => Some("ㄐ"),
        'q' => Some("ㄑ"),
        'x' => Some("ㄒ"),
        'v' => Some("ㄓ"),
        'i' => Some("ㄔ"),
        'u' => Some("ㄕ"),
        'r' => Some("ㄖ"),
        'z' => Some("ㄗ"),
        'c' => Some("ㄘ"),
        's' => Some("ㄙ"),
        _ => None,
    }
}

/// Maps a 2-key Xiaohe Shuangpin pair `(first, second)` to its toneless Bopomofo body(ies).
/// Verified against every Mandarin spoken syllable in `data/lexicon` (412 canonical pairs
/// plus 6 non-colliding zero-initial compatibility aliases: `ac`/`ad`/`aj`/`ef`/`ew`/`oz`).
pub fn parse_syllable(first: char, second: char) -> Option<&'static [&'static str]> {
    match (first.to_ascii_lowercase(), second.to_ascii_lowercase()) {
        ('a', 'a') => Some(&["ㄚ"]),
        ('a', 'c') => Some(&["ㄠ"]),
        ('a', 'd') => Some(&["ㄞ"]),
        ('a', 'h') => Some(&["ㄤ"]),
        ('a', 'i') => Some(&["ㄞ"]),
        ('a', 'j') => Some(&["ㄢ"]),
        ('a', 'n') => Some(&["ㄢ"]),
        ('a', 'o') => Some(&["ㄠ"]),
        ('b', 'a') => Some(&["ㄅㄚ"]),
        ('b', 'b') => Some(&["ㄅㄧㄣ"]),
        ('b', 'c') => Some(&["ㄅㄠ"]),
        ('b', 'd') => Some(&["ㄅㄞ"]),
        ('b', 'f') => Some(&["ㄅㄣ"]),
        ('b', 'g') => Some(&["ㄅㄥ"]),
        ('b', 'h') => Some(&["ㄅㄤ"]),
        ('b', 'i') => Some(&["ㄅㄧ"]),
        ('b', 'j') => Some(&["ㄅㄢ"]),
        ('b', 'k') => Some(&["ㄅㄧㄥ"]),
        ('b', 'l') => Some(&["ㄅㄧㄤ"]),
        ('b', 'm') => Some(&["ㄅㄧㄢ"]),
        ('b', 'n') => Some(&["ㄅㄧㄠ"]),
        ('b', 'o') => Some(&["ㄅㄛ"]),
        ('b', 'p') => Some(&["ㄅㄧㄝ"]),
        ('b', 'u') => Some(&["ㄅㄨ"]),
        ('b', 'w') => Some(&["ㄅㄟ"]),
        ('c', 'a') => Some(&["ㄘㄚ"]),
        ('c', 'c') => Some(&["ㄘㄠ"]),
        ('c', 'd') => Some(&["ㄘㄞ"]),
        ('c', 'e') => Some(&["ㄘㄜ"]),
        ('c', 'f') => Some(&["ㄘㄣ"]),
        ('c', 'g') => Some(&["ㄘㄥ"]),
        ('c', 'h') => Some(&["ㄘㄤ"]),
        ('c', 'i') => Some(&["ㄘ"]),
        ('c', 'j') => Some(&["ㄘㄢ"]),
        ('c', 'o') => Some(&["ㄘㄨㄛ"]),
        ('c', 'r') => Some(&["ㄘㄨㄢ"]),
        ('c', 's') => Some(&["ㄘㄨㄥ"]),
        ('c', 'u') => Some(&["ㄘㄨ"]),
        ('c', 'v') => Some(&["ㄘㄨㄟ"]),
        ('c', 'y') => Some(&["ㄘㄨㄣ"]),
        ('c', 'z') => Some(&["ㄘㄡ"]),
        ('d', 'a') => Some(&["ㄉㄚ"]),
        ('d', 'c') => Some(&["ㄉㄠ"]),
        ('d', 'd') => Some(&["ㄉㄞ"]),
        ('d', 'e') => Some(&["ㄉㄜ"]),
        ('d', 'g') => Some(&["ㄉㄥ"]),
        ('d', 'h') => Some(&["ㄉㄤ"]),
        ('d', 'i') => Some(&["ㄉㄧ"]),
        ('d', 'j') => Some(&["ㄉㄢ"]),
        ('d', 'k') => Some(&["ㄉㄧㄥ"]),
        ('d', 'm') => Some(&["ㄉㄧㄢ"]),
        ('d', 'n') => Some(&["ㄉㄧㄠ"]),
        ('d', 'o') => Some(&["ㄉㄨㄛ"]),
        ('d', 'p') => Some(&["ㄉㄧㄝ"]),
        ('d', 'q') => Some(&["ㄉㄧㄡ"]),
        ('d', 'r') => Some(&["ㄉㄨㄢ"]),
        ('d', 's') => Some(&["ㄉㄨㄥ"]),
        ('d', 'u') => Some(&["ㄉㄨ"]),
        ('d', 'v') => Some(&["ㄉㄨㄟ"]),
        ('d', 'w') => Some(&["ㄉㄟ"]),
        ('d', 'x') => Some(&["ㄉㄧㄚ"]),
        ('d', 'y') => Some(&["ㄉㄨㄣ"]),
        ('d', 'z') => Some(&["ㄉㄡ"]),
        ('e', 'e') => Some(&["ㄜ", "ㄝ"]),
        ('e', 'f') => Some(&["ㄣ"]),
        ('e', 'g') => Some(&["ㄥ"]),
        ('e', 'i') => Some(&["ㄟ"]),
        ('e', 'n') => Some(&["ㄣ"]),
        ('e', 'r') => Some(&["ㄦ"]),
        ('e', 'w') => Some(&["ㄟ"]),
        ('f', 'a') => Some(&["ㄈㄚ"]),
        ('f', 'f') => Some(&["ㄈㄣ"]),
        ('f', 'g') => Some(&["ㄈㄥ"]),
        ('f', 'h') => Some(&["ㄈㄤ"]),
        ('f', 'j') => Some(&["ㄈㄢ"]),
        ('f', 'n') => Some(&["ㄈㄧㄠ"]),
        ('f', 'o') => Some(&["ㄈㄛ"]),
        ('f', 'u') => Some(&["ㄈㄨ"]),
        ('f', 'w') => Some(&["ㄈㄟ"]),
        ('f', 'z') => Some(&["ㄈㄡ"]),
        ('g', 'a') => Some(&["ㄍㄚ"]),
        ('g', 'c') => Some(&["ㄍㄠ"]),
        ('g', 'd') => Some(&["ㄍㄞ"]),
        ('g', 'e') => Some(&["ㄍㄜ"]),
        ('g', 'f') => Some(&["ㄍㄣ"]),
        ('g', 'g') => Some(&["ㄍㄥ"]),
        ('g', 'h') => Some(&["ㄍㄤ"]),
        ('g', 'j') => Some(&["ㄍㄢ"]),
        ('g', 'k') => Some(&["ㄍㄨㄞ"]),
        ('g', 'l') => Some(&["ㄍㄨㄤ"]),
        ('g', 'o') => Some(&["ㄍㄨㄛ"]),
        ('g', 'r') => Some(&["ㄍㄨㄢ"]),
        ('g', 's') => Some(&["ㄍㄨㄥ"]),
        ('g', 'u') => Some(&["ㄍㄨ"]),
        ('g', 'v') => Some(&["ㄍㄨㄟ"]),
        ('g', 'w') => Some(&["ㄍㄟ"]),
        ('g', 'x') => Some(&["ㄍㄨㄚ"]),
        ('g', 'y') => Some(&["ㄍㄨㄣ"]),
        ('g', 'z') => Some(&["ㄍㄡ"]),
        ('h', 'a') => Some(&["ㄏㄚ"]),
        ('h', 'c') => Some(&["ㄏㄠ"]),
        ('h', 'd') => Some(&["ㄏㄞ"]),
        ('h', 'e') => Some(&["ㄏㄜ"]),
        ('h', 'f') => Some(&["ㄏㄣ"]),
        ('h', 'g') => Some(&["ㄏㄥ"]),
        ('h', 'h') => Some(&["ㄏㄤ"]),
        ('h', 'j') => Some(&["ㄏㄢ"]),
        ('h', 'k') => Some(&["ㄏㄨㄞ"]),
        ('h', 'l') => Some(&["ㄏㄨㄤ"]),
        ('h', 'o') => Some(&["ㄏㄨㄛ"]),
        ('h', 'r') => Some(&["ㄏㄨㄢ"]),
        ('h', 's') => Some(&["ㄏㄨㄥ"]),
        ('h', 'u') => Some(&["ㄏㄨ"]),
        ('h', 'v') => Some(&["ㄏㄨㄟ"]),
        ('h', 'w') => Some(&["ㄏㄟ"]),
        ('h', 'x') => Some(&["ㄏㄨㄚ"]),
        ('h', 'y') => Some(&["ㄏㄨㄣ"]),
        ('h', 'z') => Some(&["ㄏㄡ"]),
        ('i', 'a') => Some(&["ㄔㄚ"]),
        ('i', 'c') => Some(&["ㄔㄠ"]),
        ('i', 'd') => Some(&["ㄔㄞ"]),
        ('i', 'e') => Some(&["ㄔㄜ"]),
        ('i', 'f') => Some(&["ㄔㄣ"]),
        ('i', 'g') => Some(&["ㄔㄥ"]),
        ('i', 'h') => Some(&["ㄔㄤ"]),
        ('i', 'i') => Some(&["ㄔ"]),
        ('i', 'j') => Some(&["ㄔㄢ"]),
        ('i', 'k') => Some(&["ㄔㄨㄞ"]),
        ('i', 'l') => Some(&["ㄔㄨㄤ"]),
        ('i', 'o') => Some(&["ㄔㄨㄛ"]),
        ('i', 'r') => Some(&["ㄔㄨㄢ"]),
        ('i', 's') => Some(&["ㄔㄨㄥ"]),
        ('i', 'u') => Some(&["ㄔㄨ"]),
        ('i', 'v') => Some(&["ㄔㄨㄟ"]),
        ('i', 'x') => Some(&["ㄔㄨㄚ"]),
        ('i', 'y') => Some(&["ㄔㄨㄣ"]),
        ('i', 'z') => Some(&["ㄔㄡ"]),
        ('j', 'b') => Some(&["ㄐㄧㄣ"]),
        ('j', 'i') => Some(&["ㄐㄧ"]),
        ('j', 'k') => Some(&["ㄐㄧㄥ"]),
        ('j', 'l') => Some(&["ㄐㄧㄤ"]),
        ('j', 'm') => Some(&["ㄐㄧㄢ"]),
        ('j', 'n') => Some(&["ㄐㄧㄠ"]),
        ('j', 'p') => Some(&["ㄐㄧㄝ"]),
        ('j', 'q') => Some(&["ㄐㄧㄡ"]),
        ('j', 'r') => Some(&["ㄐㄩㄢ"]),
        ('j', 's') => Some(&["ㄐㄩㄥ"]),
        ('j', 't') => Some(&["ㄐㄩㄝ"]),
        ('j', 'u') => Some(&["ㄐㄩ"]),
        ('j', 'x') => Some(&["ㄐㄧㄚ"]),
        ('j', 'y') => Some(&["ㄐㄩㄣ"]),
        ('k', 'a') => Some(&["ㄎㄚ"]),
        ('k', 'c') => Some(&["ㄎㄠ"]),
        ('k', 'd') => Some(&["ㄎㄞ"]),
        ('k', 'e') => Some(&["ㄎㄜ"]),
        ('k', 'f') => Some(&["ㄎㄣ"]),
        ('k', 'g') => Some(&["ㄎㄥ"]),
        ('k', 'h') => Some(&["ㄎㄤ"]),
        ('k', 'j') => Some(&["ㄎㄢ"]),
        ('k', 'k') => Some(&["ㄎㄨㄞ"]),
        ('k', 'l') => Some(&["ㄎㄨㄤ"]),
        ('k', 'o') => Some(&["ㄎㄨㄛ"]),
        ('k', 'r') => Some(&["ㄎㄨㄢ"]),
        ('k', 's') => Some(&["ㄎㄨㄥ"]),
        ('k', 'u') => Some(&["ㄎㄨ"]),
        ('k', 'v') => Some(&["ㄎㄨㄟ"]),
        ('k', 'x') => Some(&["ㄎㄨㄚ"]),
        ('k', 'y') => Some(&["ㄎㄨㄣ"]),
        ('k', 'z') => Some(&["ㄎㄡ"]),
        ('l', 'a') => Some(&["ㄌㄚ"]),
        ('l', 'b') => Some(&["ㄌㄧㄣ"]),
        ('l', 'c') => Some(&["ㄌㄠ"]),
        ('l', 'd') => Some(&["ㄌㄞ"]),
        ('l', 'e') => Some(&["ㄌㄜ"]),
        ('l', 'g') => Some(&["ㄌㄥ"]),
        ('l', 'h') => Some(&["ㄌㄤ"]),
        ('l', 'i') => Some(&["ㄌㄧ"]),
        ('l', 'j') => Some(&["ㄌㄢ"]),
        ('l', 'k') => Some(&["ㄌㄧㄥ"]),
        ('l', 'l') => Some(&["ㄌㄧㄤ"]),
        ('l', 'm') => Some(&["ㄌㄧㄢ"]),
        ('l', 'n') => Some(&["ㄌㄧㄠ"]),
        ('l', 'o') => Some(&["ㄌㄨㄛ"]),
        ('l', 'p') => Some(&["ㄌㄧㄝ"]),
        ('l', 'q') => Some(&["ㄌㄧㄡ"]),
        ('l', 'r') => Some(&["ㄌㄨㄢ", "ㄌㄩㄢ"]),
        ('l', 's') => Some(&["ㄌㄨㄥ"]),
        ('l', 't') => Some(&["ㄌㄩㄝ"]),
        ('l', 'u') => Some(&["ㄌㄨ"]),
        ('l', 'v') => Some(&["ㄌㄩ"]),
        ('l', 'w') => Some(&["ㄌㄟ"]),
        ('l', 'x') => Some(&["ㄌㄧㄚ"]),
        ('l', 'y') => Some(&["ㄌㄨㄣ"]),
        ('l', 'z') => Some(&["ㄌㄡ"]),
        ('m', 'a') => Some(&["ㄇㄚ"]),
        ('m', 'b') => Some(&["ㄇㄧㄣ"]),
        ('m', 'c') => Some(&["ㄇㄠ"]),
        ('m', 'd') => Some(&["ㄇㄞ"]),
        ('m', 'e') => Some(&["ㄇㄜ"]),
        ('m', 'f') => Some(&["ㄇㄣ"]),
        ('m', 'g') => Some(&["ㄇㄥ"]),
        ('m', 'h') => Some(&["ㄇㄤ"]),
        ('m', 'i') => Some(&["ㄇㄧ"]),
        ('m', 'j') => Some(&["ㄇㄢ"]),
        ('m', 'k') => Some(&["ㄇㄧㄥ"]),
        ('m', 'm') => Some(&["ㄇㄧㄢ"]),
        ('m', 'n') => Some(&["ㄇㄧㄠ"]),
        ('m', 'o') => Some(&["ㄇㄛ"]),
        ('m', 'p') => Some(&["ㄇㄧㄝ"]),
        ('m', 'q') => Some(&["ㄇㄧㄡ"]),
        ('m', 'u') => Some(&["ㄇㄨ"]),
        ('m', 'w') => Some(&["ㄇㄟ"]),
        ('m', 'z') => Some(&["ㄇㄡ"]),
        ('n', 'a') => Some(&["ㄋㄚ"]),
        ('n', 'b') => Some(&["ㄋㄧㄣ"]),
        ('n', 'c') => Some(&["ㄋㄠ"]),
        ('n', 'd') => Some(&["ㄋㄞ"]),
        ('n', 'e') => Some(&["ㄋㄜ"]),
        ('n', 'f') => Some(&["ㄋㄣ"]),
        ('n', 'g') => Some(&["ㄋㄥ"]),
        ('n', 'h') => Some(&["ㄋㄤ"]),
        ('n', 'i') => Some(&["ㄋㄧ"]),
        ('n', 'j') => Some(&["ㄋㄢ"]),
        ('n', 'k') => Some(&["ㄋㄧㄥ"]),
        ('n', 'l') => Some(&["ㄋㄧㄤ"]),
        ('n', 'm') => Some(&["ㄋㄧㄢ"]),
        ('n', 'n') => Some(&["ㄋㄧㄠ"]),
        ('n', 'o') => Some(&["ㄋㄨㄛ"]),
        ('n', 'p') => Some(&["ㄋㄧㄝ"]),
        ('n', 'q') => Some(&["ㄋㄧㄡ"]),
        ('n', 'r') => Some(&["ㄋㄨㄢ"]),
        ('n', 's') => Some(&["ㄋㄨㄥ"]),
        ('n', 't') => Some(&["ㄋㄩㄝ"]),
        ('n', 'u') => Some(&["ㄋㄨ"]),
        ('n', 'v') => Some(&["ㄋㄩ"]),
        ('n', 'w') => Some(&["ㄋㄟ"]),
        ('n', 'y') => Some(&["ㄋㄨㄣ"]),
        ('n', 'z') => Some(&["ㄋㄡ"]),
        ('o', 'o') => Some(&["ㄛ"]),
        ('o', 'u') => Some(&["ㄡ"]),
        ('o', 'z') => Some(&["ㄡ"]),
        ('p', 'a') => Some(&["ㄆㄚ"]),
        ('p', 'b') => Some(&["ㄆㄧㄣ"]),
        ('p', 'c') => Some(&["ㄆㄠ"]),
        ('p', 'd') => Some(&["ㄆㄞ"]),
        ('p', 'f') => Some(&["ㄆㄣ"]),
        ('p', 'g') => Some(&["ㄆㄥ"]),
        ('p', 'h') => Some(&["ㄆㄤ"]),
        ('p', 'i') => Some(&["ㄆㄧ"]),
        ('p', 'j') => Some(&["ㄆㄢ"]),
        ('p', 'k') => Some(&["ㄆㄧㄥ"]),
        ('p', 'm') => Some(&["ㄆㄧㄢ"]),
        ('p', 'n') => Some(&["ㄆㄧㄠ"]),
        ('p', 'o') => Some(&["ㄆㄛ"]),
        ('p', 'p') => Some(&["ㄆㄧㄝ"]),
        ('p', 'u') => Some(&["ㄆㄨ"]),
        ('p', 'w') => Some(&["ㄆㄟ"]),
        ('p', 'x') => Some(&["ㄆㄧㄚ"]),
        ('p', 'z') => Some(&["ㄆㄡ"]),
        ('q', 'b') => Some(&["ㄑㄧㄣ"]),
        ('q', 'i') => Some(&["ㄑㄧ"]),
        ('q', 'k') => Some(&["ㄑㄧㄥ"]),
        ('q', 'l') => Some(&["ㄑㄧㄤ"]),
        ('q', 'm') => Some(&["ㄑㄧㄢ"]),
        ('q', 'n') => Some(&["ㄑㄧㄠ"]),
        ('q', 'p') => Some(&["ㄑㄧㄝ"]),
        ('q', 'q') => Some(&["ㄑㄧㄡ"]),
        ('q', 'r') => Some(&["ㄑㄩㄢ"]),
        ('q', 's') => Some(&["ㄑㄩㄥ"]),
        ('q', 't') => Some(&["ㄑㄩㄝ"]),
        ('q', 'u') => Some(&["ㄑㄩ"]),
        ('q', 'x') => Some(&["ㄑㄧㄚ"]),
        ('q', 'y') => Some(&["ㄑㄩㄣ"]),
        ('r', 'c') => Some(&["ㄖㄠ"]),
        ('r', 'e') => Some(&["ㄖㄜ"]),
        ('r', 'f') => Some(&["ㄖㄣ"]),
        ('r', 'g') => Some(&["ㄖㄥ"]),
        ('r', 'h') => Some(&["ㄖㄤ"]),
        ('r', 'i') => Some(&["ㄖ"]),
        ('r', 'j') => Some(&["ㄖㄢ"]),
        ('r', 'o') => Some(&["ㄖㄨㄛ"]),
        ('r', 'r') => Some(&["ㄖㄨㄢ"]),
        ('r', 's') => Some(&["ㄖㄨㄥ"]),
        ('r', 'u') => Some(&["ㄖㄨ"]),
        ('r', 'v') => Some(&["ㄖㄨㄟ"]),
        ('r', 'y') => Some(&["ㄖㄨㄣ"]),
        ('r', 'z') => Some(&["ㄖㄡ"]),
        ('s', 'a') => Some(&["ㄙㄚ"]),
        ('s', 'c') => Some(&["ㄙㄠ"]),
        ('s', 'd') => Some(&["ㄙㄞ"]),
        ('s', 'e') => Some(&["ㄙㄜ"]),
        ('s', 'f') => Some(&["ㄙㄣ"]),
        ('s', 'g') => Some(&["ㄙㄥ"]),
        ('s', 'h') => Some(&["ㄙㄤ"]),
        ('s', 'i') => Some(&["ㄙ"]),
        ('s', 'j') => Some(&["ㄙㄢ"]),
        ('s', 'o') => Some(&["ㄙㄨㄛ"]),
        ('s', 'r') => Some(&["ㄙㄨㄢ"]),
        ('s', 's') => Some(&["ㄙㄨㄥ"]),
        ('s', 'u') => Some(&["ㄙㄨ"]),
        ('s', 'v') => Some(&["ㄙㄨㄟ"]),
        ('s', 'w') => Some(&["ㄙㄟ"]),
        ('s', 'y') => Some(&["ㄙㄨㄣ"]),
        ('s', 'z') => Some(&["ㄙㄡ"]),
        ('t', 'a') => Some(&["ㄊㄚ"]),
        ('t', 'c') => Some(&["ㄊㄠ"]),
        ('t', 'd') => Some(&["ㄊㄞ"]),
        ('t', 'e') => Some(&["ㄊㄜ"]),
        ('t', 'g') => Some(&["ㄊㄥ"]),
        ('t', 'h') => Some(&["ㄊㄤ"]),
        ('t', 'i') => Some(&["ㄊㄧ"]),
        ('t', 'j') => Some(&["ㄊㄢ"]),
        ('t', 'k') => Some(&["ㄊㄧㄥ"]),
        ('t', 'm') => Some(&["ㄊㄧㄢ"]),
        ('t', 'n') => Some(&["ㄊㄧㄠ"]),
        ('t', 'o') => Some(&["ㄊㄨㄛ"]),
        ('t', 'p') => Some(&["ㄊㄧㄝ"]),
        ('t', 'r') => Some(&["ㄊㄨㄢ"]),
        ('t', 's') => Some(&["ㄊㄨㄥ"]),
        ('t', 'u') => Some(&["ㄊㄨ"]),
        ('t', 'v') => Some(&["ㄊㄨㄟ"]),
        ('t', 'y') => Some(&["ㄊㄨㄣ"]),
        ('t', 'z') => Some(&["ㄊㄡ"]),
        ('u', 'a') => Some(&["ㄕㄚ"]),
        ('u', 'c') => Some(&["ㄕㄠ"]),
        ('u', 'd') => Some(&["ㄕㄞ"]),
        ('u', 'e') => Some(&["ㄕㄜ"]),
        ('u', 'f') => Some(&["ㄕㄣ"]),
        ('u', 'g') => Some(&["ㄕㄥ"]),
        ('u', 'h') => Some(&["ㄕㄤ"]),
        ('u', 'i') => Some(&["ㄕ"]),
        ('u', 'j') => Some(&["ㄕㄢ"]),
        ('u', 'k') => Some(&["ㄕㄨㄞ"]),
        ('u', 'l') => Some(&["ㄕㄨㄤ"]),
        ('u', 'o') => Some(&["ㄕㄨㄛ"]),
        ('u', 'r') => Some(&["ㄕㄨㄢ"]),
        ('u', 'u') => Some(&["ㄕㄨ"]),
        ('u', 'v') => Some(&["ㄕㄨㄟ"]),
        ('u', 'w') => Some(&["ㄕㄟ"]),
        ('u', 'x') => Some(&["ㄕㄨㄚ"]),
        ('u', 'y') => Some(&["ㄕㄨㄣ"]),
        ('u', 'z') => Some(&["ㄕㄡ"]),
        ('v', 'a') => Some(&["ㄓㄚ"]),
        ('v', 'c') => Some(&["ㄓㄠ"]),
        ('v', 'd') => Some(&["ㄓㄞ"]),
        ('v', 'e') => Some(&["ㄓㄜ"]),
        ('v', 'f') => Some(&["ㄓㄣ"]),
        ('v', 'g') => Some(&["ㄓㄥ"]),
        ('v', 'h') => Some(&["ㄓㄤ"]),
        ('v', 'i') => Some(&["ㄓ"]),
        ('v', 'j') => Some(&["ㄓㄢ"]),
        ('v', 'k') => Some(&["ㄓㄨㄞ"]),
        ('v', 'l') => Some(&["ㄓㄨㄤ"]),
        ('v', 'o') => Some(&["ㄓㄨㄛ"]),
        ('v', 'r') => Some(&["ㄓㄨㄢ"]),
        ('v', 's') => Some(&["ㄓㄨㄥ"]),
        ('v', 'u') => Some(&["ㄓㄨ"]),
        ('v', 'v') => Some(&["ㄓㄨㄟ"]),
        ('v', 'w') => Some(&["ㄓㄟ"]),
        ('v', 'x') => Some(&["ㄓㄨㄚ"]),
        ('v', 'y') => Some(&["ㄓㄨㄣ"]),
        ('v', 'z') => Some(&["ㄓㄡ"]),
        ('w', 'a') => Some(&["ㄨㄚ"]),
        ('w', 'd') => Some(&["ㄨㄞ"]),
        ('w', 'f') => Some(&["ㄨㄣ"]),
        ('w', 'g') => Some(&["ㄨㄥ"]),
        ('w', 'h') => Some(&["ㄨㄤ"]),
        ('w', 'j') => Some(&["ㄨㄢ"]),
        ('w', 'o') => Some(&["ㄨㄛ"]),
        ('w', 'u') => Some(&["ㄨ"]),
        ('w', 'w') => Some(&["ㄨㄟ"]),
        ('x', 'b') => Some(&["ㄒㄧㄣ"]),
        ('x', 'i') => Some(&["ㄒㄧ"]),
        ('x', 'k') => Some(&["ㄒㄧㄥ"]),
        ('x', 'l') => Some(&["ㄒㄧㄤ"]),
        ('x', 'm') => Some(&["ㄒㄧㄢ"]),
        ('x', 'n') => Some(&["ㄒㄧㄠ"]),
        ('x', 'p') => Some(&["ㄒㄧㄝ"]),
        ('x', 'q') => Some(&["ㄒㄧㄡ"]),
        ('x', 'r') => Some(&["ㄒㄩㄢ"]),
        ('x', 's') => Some(&["ㄒㄩㄥ"]),
        ('x', 't') => Some(&["ㄒㄩㄝ"]),
        ('x', 'u') => Some(&["ㄒㄩ"]),
        ('x', 'x') => Some(&["ㄒㄧㄚ"]),
        ('x', 'y') => Some(&["ㄒㄩㄣ"]),
        ('y', 'a') => Some(&["ㄧㄚ"]),
        ('y', 'b') => Some(&["ㄧㄣ"]),
        ('y', 'c') => Some(&["ㄧㄠ"]),
        ('y', 'd') => Some(&["ㄧㄞ"]),
        ('y', 'e') => Some(&["ㄧㄝ"]),
        ('y', 'h') => Some(&["ㄧㄤ"]),
        ('y', 'i') => Some(&["ㄧ"]),
        ('y', 'j') => Some(&["ㄧㄢ"]),
        ('y', 'k') => Some(&["ㄧㄥ"]),
        ('y', 'o') => Some(&["ㄧㄛ"]),
        ('y', 'r') => Some(&["ㄩㄢ"]),
        ('y', 's') => Some(&["ㄩㄥ"]),
        ('y', 't') => Some(&["ㄩㄝ"]),
        ('y', 'u') => Some(&["ㄩ"]),
        ('y', 'y') => Some(&["ㄩㄣ"]),
        ('y', 'z') => Some(&["ㄧㄡ"]),
        ('z', 'a') => Some(&["ㄗㄚ"]),
        ('z', 'c') => Some(&["ㄗㄠ"]),
        ('z', 'd') => Some(&["ㄗㄞ"]),
        ('z', 'e') => Some(&["ㄗㄜ"]),
        ('z', 'f') => Some(&["ㄗㄣ"]),
        ('z', 'g') => Some(&["ㄗㄥ"]),
        ('z', 'h') => Some(&["ㄗㄤ"]),
        ('z', 'i') => Some(&["ㄗ"]),
        ('z', 'j') => Some(&["ㄗㄢ"]),
        ('z', 'o') => Some(&["ㄗㄨㄛ"]),
        ('z', 'r') => Some(&["ㄗㄨㄢ"]),
        ('z', 's') => Some(&["ㄗㄨㄥ"]),
        ('z', 'u') => Some(&["ㄗㄨ"]),
        ('z', 'v') => Some(&["ㄗㄨㄟ"]),
        ('z', 'w') => Some(&["ㄗㄟ"]),
        ('z', 'y') => Some(&["ㄗㄨㄣ"]),
        ('z', 'z') => Some(&["ㄗㄡ"]),
        _ => None,
    }
}

/// One parsed element of an unconfirmed Xiaohe Shuangpin buffer.
#[derive(Clone, PartialEq, Eq)]
pub enum FlySeg {
    /// Complete 2-key Shuangpin syllable, e.g. `ni` -> `&["ㄋㄧ"]` or `ee` -> `&["ㄜ", "ㄝ"]`.
    Full { first: char, second: char, bodies: &'static [&'static str] },
    /// Trailing single consonant key waiting for its final (`n` -> `"ㄋ"`).
    Initial { key: char, initial: &'static str },
    /// Trailing single zero-initial key (`a`, `e`, `o`, `y`, `w`) waiting for its second key.
    ZeroStart { key: char },
    /// Invalid pair or trailing key that does not form a Xiaohe Shuangpin syllable.
    Raw { first: char, second: Option<char> },
}

impl FlySeg {
    /// Number of ASCII keys consumed by this segment (1 or 2).
    #[inline]
    pub fn len_keys(&self) -> usize {
        match self {
            Self::Full { .. } | Self::Raw { second: Some(_), .. } => 2,
            Self::Initial { .. } | Self::ZeroStart { .. } | Self::Raw { second: None, .. } => 1,
        }
    }
    #[inline]
    pub fn first_key(&self) -> char {
        match *self {
            Self::Full { first, .. } | Self::Raw { first, .. } => first,
            Self::Initial { key, .. } | Self::ZeroStart { key } => key,
        }
    }
    #[inline]
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full { .. })
    }
    #[inline]
    pub fn bodies(&self) -> &'static [&'static str] {
        match *self {
            Self::Full { bodies, .. } => bodies,
            _ => &[],
        }
    }
    pub fn push_raw_to(&self, out: &mut String) {
        match *self {
            Self::Full { first, second, .. } => {
                out.push(first);
                out.push(second);
            }
            Self::Initial { key, .. } | Self::ZeroStart { key } => out.push(key),
            Self::Raw { first, second } => {
                out.push(first);
                if let Some(s) = second {
                    out.push(s);
                }
            }
        }
    }
}

/// Greedy left-to-right 2-key Xiaohe Shuangpin segmentation of an ASCII buffer.
pub fn segment(buf: &str) -> Vec<FlySeg> {
    let chars: Vec<char> = buf.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut out = Vec::with_capacity(chars.len().div_ceil(2));
    let mut i = 0;
    while i < chars.len() {
        let a = chars[i];
        if i + 1 < chars.len() {
            let b = chars[i + 1];
            if let Some(bodies) = parse_syllable(a, b) {
                out.push(FlySeg::Full { first: a, second: b, bodies });
            } else {
                out.push(FlySeg::Raw { first: a, second: Some(b) });
            }
            i += 2;
        } else {
            if let Some(initial) = initial_bopo(a) {
                out.push(FlySeg::Initial { key: a, initial });
            } else if matches!(a, 'a' | 'e' | 'o' | 'y' | 'w') {
                out.push(FlySeg::ZeroStart { key: a });
            } else {
                out.push(FlySeg::Raw { first: a, second: None });
            }
            i += 1;
        }
    }
    out
}

/// Leading count of complete 2-key syllables before any incomplete or invalid segment.
pub fn valid_prefix_len(segs: &[FlySeg]) -> usize {
    segs.iter().take_while(|s| s.is_full()).count()
}

/// Compact reading reference inside `TonelessIndex`: bit 31 separates colloquial readings
/// from standard core/layer readings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TonelessSourceId(u32);

const COLLOQ_FLAG: u32 = 1 << 31;

impl TonelessSourceId {
    #[inline]
    pub fn new(id: usize, colloq: bool) -> Self {
        debug_assert!(id < COLLOQ_FLAG as usize);
        Self((id as u32) | if colloq { COLLOQ_FLAG } else { 0 })
    }
    #[inline]
    pub fn id(self) -> usize {
        (self.0 & !COLLOQ_FLAG) as usize
    }
    #[inline]
    pub fn is_colloq(self) -> bool {
        (self.0 & COLLOQ_FLAG) != 0
    }
}

#[derive(Clone, Copy)]
struct Bucket {
    key_off: u32,
    key_len: u32,
    reading_off: u32,
    reading_len: u16,
}

/// Lazy CSR index mapping toneless Bopomofo body sequences to every matching toned
/// `Lexicon` reading (plus fuzzy-sound body equivalents and single-key body candidates).
pub struct TonelessIndex {
    body_names: Vec<String>,
    body_map: HashMap<String, u16>,
    syl_to_body: Vec<u16>,
    key_pool: Vec<u16>,
    buckets: Vec<Bucket>,
    readings: Vec<TonelessSourceId>,
    /// Per fuzzy-sound mask `1..16`, lists the other lexicon `body_id`s equivalent under `FUZZY_PAIRS`.
    fuzzy_alts: [HashMap<u16, Vec<u16>>; 16],
    /// For `'a'..='z'`, the sorted list of lexicon `body_id`s reachable from `parse_syllable(key, _)`.
    first_key_bodies: [Vec<u16>; 26],
}

fn fuzzy_canonical(body: &str, mask: u32) -> String {
    let mut out = String::with_capacity(body.len());
    for c in body.chars() {
        let mapped = (0..4)
            .find(|&bit| mask & (1 << bit) != 0 && fuzzy::FUZZY_PAIRS[bit].1 == c)
            .map_or(c, |bit| fuzzy::FUZZY_PAIRS[bit].0);
        out.push(mapped);
    }
    out
}

impl TonelessIndex {
    /// Builds the toneless index from `lex`. Called once lazily on first Flypy lookup.
    pub fn build(lex: &Lexicon) -> Self {
        let mut body_names: Vec<String> = Vec::new();
        let mut body_map: HashMap<String, u16> = HashMap::new();
        let mut intern_body = |b: &str| -> u16 {
            if let Some(&id) = body_map.get(b) {
                return id;
            }
            let id = u16::try_from(body_names.len()).expect("toneless body count fits u16");
            body_names.push(b.to_string());
            body_map.insert(b.to_string(), id);
            id
        };

        let syl_names = lex.syl_names();
        let mut syl_to_body = Vec::with_capacity(syl_names.len());
        for s in syl_names {
            syl_to_body.push(intern_body(strip_tone(s)));
        }
        // Colloquial syllables can include distinct IDs; ensure every stripped body is interned too.
        let n_colloq = lex.n_colloq();
        let mut colloq_keys: Vec<(Vec<u16>, TonelessSourceId)> = Vec::with_capacity(n_colloq);
        for c in 0..n_colloq {
            let (syls, _) = lex.colloq_entry(c);
            let mut body_ids = Vec::with_capacity(syls.len());
            for s in &syls {
                body_ids.push(intern_body(strip_tone(s)));
            }
            colloq_keys.push((body_ids, TonelessSourceId::new(c, true)));
        }

        let n_readings = lex.n_readings();
        let mut grouped: BTreeMap<Vec<u16>, Vec<TonelessSourceId>> = BTreeMap::new();
        for r in 0..n_readings {
            let mut body_ids = Vec::with_capacity(lex.key_of(r).len());
            for sid in lex.key_of(r).iter() {
                body_ids.push(syl_to_body[sid as usize]);
            }
            grouped.entry(body_ids).or_default().push(TonelessSourceId::new(r, false));
        }
        for (body_ids, sid) in colloq_keys {
            grouped.entry(body_ids).or_default().push(sid);
        }

        let mut key_pool = Vec::new();
        let mut buckets = Vec::with_capacity(grouped.len());
        let mut readings = Vec::new();
        for (k, rids) in grouped {
            let key_off = u32::try_from(key_pool.len()).expect("toneless key pool fits u32");
            let key_len = u32::try_from(k.len()).expect("reading length fits u32");
            key_pool.extend_from_slice(&k);
            let reading_off = u32::try_from(readings.len()).expect("toneless reading list fits u32");
            let reading_len = u16::try_from(rids.len()).expect("toneless bucket count fits u16");
            readings.extend_from_slice(&rids);
            buckets.push(Bucket { key_off, key_len, reading_off, reading_len });
        }

        let mut fuzzy_alts: [HashMap<u16, Vec<u16>>; 16] = std::array::from_fn(|_| HashMap::new());
        for (mask_idx, table) in fuzzy_alts.iter_mut().enumerate().skip(1) {
            let mask = mask_idx as u32;
            let mut classes: HashMap<String, Vec<u16>> = HashMap::new();
            for (id, name) in body_names.iter().enumerate() {
                classes.entry(fuzzy_canonical(name, mask)).or_default().push(id as u16);
            }
            for members in classes.into_values() {
                if members.len() < 2 {
                    continue;
                }
                for &id in &members {
                    let alts: Vec<u16> = members.iter().copied().filter(|&m| m != id).collect();
                    table.insert(id, alts);
                }
            }
        }

        let first_key_bodies = std::array::from_fn(|idx| {
            let first = (b'a' + idx as u8) as char;
            let mut ids = Vec::new();
            for second in 'a'..='z' {
                if let Some(bodies) = parse_syllable(first, second) {
                    for &b in bodies {
                        if let Some(&id) = body_map.get(b) {
                            ids.push(id);
                        }
                    }
                }
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        });

        TonelessIndex {
            body_names,
            body_map,
            syl_to_body,
            key_pool,
            buckets,
            readings,
            fuzzy_alts,
            first_key_bodies,
        }
    }

    #[inline]
    pub fn body_id(&self, body: &str) -> Option<u16> {
        self.body_map.get(body).copied()
    }

    #[inline]
    pub fn body_name(&self, id: u16) -> &str {
        &self.body_names[id as usize]
    }

    #[inline]
    pub fn syl_body(&self, syl_id: usize) -> Option<u16> {
        self.syl_to_body.get(syl_id).copied()
    }

    #[inline]
    pub fn first_key_bodies(&self, key: char) -> &[u16] {
        let lower = key.to_ascii_lowercase();
        if !lower.is_ascii_lowercase() {
            return &[];
        }
        &self.first_key_bodies[(lower as u8 - b'a') as usize]
    }

    #[inline]
    fn bucket_key(&self, b: &Bucket) -> &[u16] {
        let s = b.key_off as usize;
        &self.key_pool[s..s + b.key_len as usize]
    }

    /// Iterates every indexed bucket whose key begins with `prefix`, in sorted key order.
    pub fn find_prefix_buckets<'a>(&'a self, prefix: &'a [u16]) -> impl Iterator<Item = (&'a [u16], &'a [TonelessSourceId])> {
        let i = if prefix.is_empty() {
            0
        } else {
            self.buckets.partition_point(|b| self.bucket_key(b) < prefix)
        };
        self.buckets[i..].iter().map_while(move |b| {
            let key = self.bucket_key(b);
            key.starts_with(prefix).then(|| {
                let s = b.reading_off as usize;
                (key, &self.readings[s..s + b.reading_len as usize])
            })
        })
    }

    /// Returns whether any indexed bucket key begins with `prefix`.
    pub fn has_prefix(&self, prefix: &[u16]) -> bool {
        if prefix.is_empty() {
            return !self.buckets.is_empty();
        }
        let i = self.buckets.partition_point(|b| self.bucket_key(b) < prefix);
        self.buckets.get(i).is_some_and(|b| self.bucket_key(b).starts_with(prefix))
    }

    /// Returns every lexicon reading matching the toneless `body_ids` sequence.
    pub fn find_exact(&self, body_ids: &[u16]) -> &[TonelessSourceId] {
        let Ok(i) = self.buckets.binary_search_by(|b| self.bucket_key(b).cmp(body_ids)) else {
            return &[];
        };
        let b = &self.buckets[i];
        let s = b.reading_off as usize;
        &self.readings[s..s + b.reading_len as usize]
    }

    /// Fuzzy-sound body alternatives of `body_id` under bits 0..3 (`fuzzy::FUZZY_SOUND`).
    #[inline]
    pub fn fuzzy_body_alts(&self, body_id: u16, sound_mask: u32) -> &[u16] {
        let idx = (sound_mask & fuzzy::FUZZY_SOUND) as usize;
        if idx == 0 {
            return &[];
        }
        self.fuzzy_alts[idx].get(&body_id).map_or(&[], Vec::as_slice)
    }

    fn span_combos_with(&self, segs: &[FlySeg], exact_last: bool) -> Vec<Vec<u16>> {
        if segs.is_empty() || u32::try_from(segs.len()).is_err() {
            return Vec::new();
        }
        let mut per_seg: Vec<Vec<u16>> = Vec::with_capacity(segs.len());
        for seg in segs {
            let bodies = seg.bodies();
            let mut ids = Vec::with_capacity(bodies.len());
            for &b in bodies {
                if let Some(id) = self.body_id(b) {
                    ids.push(id);
                }
            }
            if ids.is_empty() {
                return Vec::new();
            }
            per_seg.push(ids);
        }
        if per_seg.iter().all(|v| v.len() == 1) {
            let single: Vec<u16> = per_seg.into_iter().map(|v| v[0]).collect();
            let keep = if exact_last { !self.find_exact(&single).is_empty() } else { self.has_prefix(&single) };
            return if keep { vec![single] } else { Vec::new() };
        }
        let last = per_seg.len() - 1;
        let mut combos: Vec<Vec<u16>> = vec![Vec::with_capacity(segs.len())];
        for (step, ids) in per_seg.into_iter().enumerate() {
            let mut next = Vec::new();
            for base in &combos {
                for &id in &ids {
                    let mut v = Vec::with_capacity(base.len() + 1);
                    v.extend_from_slice(base);
                    v.push(id);
                    let keep = if exact_last && step == last { !self.find_exact(&v).is_empty() } else { self.has_prefix(&v) };
                    if keep {
                        next.push(v);
                    }
                }
            }
            if next.is_empty() {
                return Vec::new();
            }
            combos = next;
        }
        combos
    }

    /// Converts a sequence of `Full` Flypy segments into every indexed lexicon `body_id` combination,
    /// pruning prefixes absent from the index before expanding later segments.
    pub fn span_body_combos(&self, segs: &[FlySeg]) -> Vec<Vec<u16>> {
        self.span_combos_with(segs, true)
    }

    /// Converts a sequence of `Full` Flypy segments into every `body_id` prefix present in the index
    /// (allowing prefixes that only exist inside longer multi-syllable words).
    pub fn span_prefix_combos(&self, segs: &[FlySeg]) -> Vec<Vec<u16>> {
        self.span_combos_with(segs, false)
    }

    fn span_trailing_combos_with(&self, segs: &[FlySeg], tail_key: char, exact_last: bool) -> Vec<Vec<u16>> {
        let tail_bodies = self.first_key_bodies(tail_key);
        if tail_bodies.is_empty() {
            return Vec::new();
        }
        let bases = if segs.is_empty() {
            vec![Vec::new()]
        } else {
            let b = self.span_prefix_combos(segs);
            if b.is_empty() {
                return Vec::new();
            }
            b
        };
        let mut out = Vec::new();
        for base in bases {
            for &bid in tail_bodies {
                let mut v = Vec::with_capacity(base.len() + 1);
                v.extend_from_slice(&base);
                v.push(bid);
                let keep = if exact_last { !self.find_exact(&v).is_empty() } else { self.has_prefix(&v) };
                if keep {
                    out.push(v);
                }
            }
        }
        out
    }

    /// Returns indexed exact `(segs.len() + 1)`-syllable `body_id` sequences ending in a syllable reachable from `tail_key`.
    pub fn span_trailing_exact_combos(&self, segs: &[FlySeg], tail_key: char) -> Vec<Vec<u16>> {
        self.span_trailing_combos_with(segs, tail_key, true)
    }

    /// Returns indexed prefix `body_id` sequences matching `segs` followed by a syllable reachable from `tail_key`.
    pub fn span_trailing_prefix_combos(&self, segs: &[FlySeg], tail_key: char) -> Vec<Vec<u16>> {
        self.span_trailing_combos_with(segs, tail_key, false)
    }

    /// Returns whether `reading` has exact length `segs.len() + 1`, matches `segs`, and its final syllable is reachable from `tail_key`.
    pub fn reading_matches_segs_and_tail(&self, reading: &[String], segs: &[FlySeg], tail_key: char) -> bool {
        reading.len() == segs.len() + 1
            && reading_matches_segs(&reading[..segs.len()], segs)
            && self
                .body_id(strip_tone(&reading[segs.len()]))
                .is_some_and(|b| self.first_key_bodies(tail_key).binary_search(&b).is_ok())
    }

    /// Returns whether `reading` is strictly longer than `segs` (plus optional `tail_key`) and shares that prefix.
    pub fn reading_has_prefix_segs(&self, reading: &[String], segs: &[FlySeg], tail_key: Option<char>) -> bool {
        let min_len = segs.len() + usize::from(tail_key.is_some());
        if reading.len() <= min_len || !reading_matches_segs(&reading[..segs.len()], segs) {
            return false;
        }
        match tail_key {
            Some(k) => self
                .body_id(strip_tone(&reading[segs.len()]))
                .is_some_and(|b| self.first_key_bodies(k).binary_search(&b).is_ok()),
            None => true,
        }
    }

    /// One-syllable-at-a-time fuzzy-sound variants of `segs` present in the index, pruning
    /// unindexed prefixes at each step without requiring the exact un-fuzzied combination to exist.
    pub fn span_fuzzy_indexed(&self, segs: &[FlySeg], sound_mask: u32) -> Vec<Vec<u16>> {
        let mask = sound_mask & fuzzy::FUZZY_SOUND;
        if mask == 0 || segs.is_empty() || u32::try_from(segs.len()).is_err() {
            return Vec::new();
        }
        let mut per_seg: Vec<(Vec<u16>, Vec<u16>)> = Vec::with_capacity(segs.len());
        for seg in segs {
            let mut exact_ids = Vec::with_capacity(seg.bodies().len());
            for &b in seg.bodies() {
                if let Some(id) = self.body_id(b) {
                    exact_ids.push(id);
                }
            }
            if exact_ids.is_empty() {
                return Vec::new();
            }
            let mut fuzzy_ids = Vec::new();
            for &eid in &exact_ids {
                for &alt in self.fuzzy_body_alts(eid, mask) {
                    if !exact_ids.contains(&alt) {
                        fuzzy_ids.push(alt);
                    }
                }
            }
            fuzzy_ids.sort_unstable();
            fuzzy_ids.dedup();
            per_seg.push((exact_ids, fuzzy_ids));
        }
        let Some(last_fuzzy_pos) = per_seg.iter().rposition(|(_, f)| !f.is_empty()) else {
            return Vec::new();
        };
        let last = per_seg.len() - 1;
        let mut states: Vec<(Vec<u16>, bool)> = vec![(Vec::with_capacity(segs.len()), false)];
        for (step, (exact_ids, fuzzy_ids)) in per_seg.into_iter().enumerate() {
            let mut next: Vec<(Vec<u16>, bool)> = Vec::new();
            for (base, used) in &states {
                if *used || step < last_fuzzy_pos {
                    for &eid in &exact_ids {
                        let mut v = Vec::with_capacity(base.len() + 1);
                        v.extend_from_slice(base);
                        v.push(eid);
                        let keep = if step == last { !self.find_exact(&v).is_empty() } else { self.has_prefix(&v) };
                        if keep {
                            next.push((v, *used));
                        }
                    }
                }
                if !*used {
                    for &fid in &fuzzy_ids {
                        let mut v = Vec::with_capacity(base.len() + 1);
                        v.extend_from_slice(base);
                        v.push(fid);
                        let keep = if step == last { !self.find_exact(&v).is_empty() } else { self.has_prefix(&v) };
                        if keep {
                            next.push((v, true));
                        }
                    }
                }
            }
            if next.is_empty() {
                return Vec::new();
            }
            next.sort_unstable();
            next.dedup();
            states = next;
        }
        states.into_iter().map(|(v, _)| v).collect()
    }

    /// One-syllable-at-a-time fuzzy-sound variants of `exact_combo`.
    pub fn span_fuzzy_combos(&self, exact_combo: &[u16], sound_mask: u32) -> Vec<Vec<u16>> {
        let mask = sound_mask & fuzzy::FUZZY_SOUND;
        if mask == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for pos in 0..exact_combo.len() {
            for &alt in self.fuzzy_body_alts(exact_combo[pos], mask) {
                let mut v = exact_combo.to_vec();
                v[pos] = alt;
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        out
    }

    /// Converts a toned reading (`&[String]`) to toneless `body_id`s if every syllable is indexed.
    pub fn reading_bodies(&self, reading: &[String]) -> Option<Vec<u16>> {
        reading.iter().map(|s| self.body_id(strip_tone(s))).collect()
    }
}

/// Returns whether a toned reading matches every segment in `segs` (ignoring tone).
pub fn reading_matches_segs(reading: &[String], segs: &[FlySeg]) -> bool {
    reading.len() == segs.len() && reading.iter().zip(segs).all(|(syl, seg)| seg.bodies().contains(&strip_tone(syl)))
}

/// One candidate item surfaced by Flypy candidate list builders (`Lexicon` or `CappedLexicon`).
#[derive(Clone, PartialEq)]
pub struct TonelessCand {
    pub word: String,
    pub span_len: usize,
    pub reading: Vec<String>,
    pub score: f64,
    pub learned_new: bool,
}

/// Borrowed view of a decoded Flypy word passed to candidate completion builders.
/// R2: holds user candidate surfaces/readings, so never derives `Debug`.
pub struct FlypyDecodedSlice<'a> {
    pub word: &'a str,
    pub span_len: usize,
    pub reading: &'a [String],
    pub lp: f64,
    pub delta: f64,
}

/// One trailing-key or phrase-prefix completion candidate for Flypy (`Layout::Flypy`).
/// R2: holds user candidate surfaces/readings, so never derives `Debug`.
#[derive(Clone)]
pub struct FlypyCompletion {
    pub word: String,
    pub span_len: usize,
    pub reading: Vec<String>,
    pub score: f64,
    pub learned_weight: f64,
    pub learned_new: bool,
    pub exact_trailing: bool,
    pub is_lexicon_word: bool,
}

impl FlypyCompletion {
    /// Display priority: learned entries first (by weight), then descending score, shorter span, and byte order.
    pub fn cmp_rank(&self, other: &Self) -> std::cmp::Ordering {
        (other.learned_weight > 0.0)
            .cmp(&(self.learned_weight > 0.0))
            .then_with(|| other.learned_weight.total_cmp(&self.learned_weight))
            .then_with(|| other.score.total_cmp(&self.score))
            .then_with(|| self.span_len.cmp(&other.span_len))
            .then_with(|| self.word.cmp(&other.word))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lexicon;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    fn repo_lexicon() -> Option<std::sync::Arc<Lexicon>> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
        if !dir.join("mcbpmf-data.txt").exists() {
            return None;
        }
        Some(crate::engine::load_lexicon(&dir).expect("data/lexicon should load when mcbpmf-data.txt exists"))
    }

    #[test]
    fn strip_tone_handles_all_marks() {
        assert_eq!(strip_tone("ㄋㄧˇ"), "ㄋㄧ");
        assert_eq!(strip_tone("ㄏㄠˇ"), "ㄏㄠ");
        assert_eq!(strip_tone("ㄇㄚ˙"), "ㄇㄚ");
        assert_eq!(strip_tone("˙ㄇㄚ"), "ㄇㄚ");
        assert_eq!(strip_tone("ㄓ"), "ㄓ");
        assert_eq!(strip_tone("ㄌㄞˊ"), "ㄌㄞ");
        assert_eq!(strip_tone("ㄨㄛˋ"), "ㄨㄛ");
    }

    #[test]
    fn segment_basic_sentences_and_edge_cases() {
        let segs = segment("nihc");
        assert_eq!(segs.len(), 2);
        assert!(matches!(segs[0], FlySeg::Full { first: 'n', second: 'i', bodies: &["ㄋㄧ"] }));
        assert!(matches!(segs[1], FlySeg::Full { first: 'h', second: 'c', bodies: &["ㄏㄠ"] }));

        let partial = segment("jbT");
        assert_eq!(partial.len(), 2);
        assert!(matches!(partial[0], FlySeg::Full { first: 'j', second: 'b', bodies: &["ㄐㄧㄣ"] }));
        assert!(matches!(partial[1], FlySeg::Initial { key: 't', initial: "ㄊ" }));

        let zero = segment("a");
        assert_eq!(zero.len(), 1);
        assert!(matches!(zero[0], FlySeg::ZeroStart { key: 'a' }));

        let invalid = segment("fq");
        assert_eq!(invalid.len(), 1);
        assert!(matches!(invalid[0], FlySeg::Raw { first: 'f', second: Some('q') }));
        assert_eq!(valid_prefix_len(&invalid), 0);

        let mixed = segment("nifq");
        assert_eq!(valid_prefix_len(&mixed), 1);

        // Dual readings: ee -> [ㄜ, ㄝ], lr -> [ㄌㄨㄢ, ㄌㄩㄢ]
        let dual = segment("eelr");
        assert!(matches!(dual[0], FlySeg::Full { bodies: &["ㄜ", "ㄝ"], .. }));
        assert!(matches!(dual[1], FlySeg::Full { bodies: &["ㄌㄨㄢ", "ㄌㄩㄢ"], .. }));
    }

    #[test]
    fn small_lexicon_toneless_index_and_fuzzy_sound() {
        let text = "\
ㄋㄧˇ 你 -1.5
ㄋㄧˋ 逆 -3.0
ㄋㄧˇ-ㄏㄠˇ 你好 -2.0
ㄋㄧˋ-ㄏㄠˋ 匿號 -5.5
ㄓㄨㄥ 中 -1.0
ㄗㄨㄥ 宗 -2.0
ㄈㄣ 分 -1.8
ㄈㄥ 風 -1.9
";
        let lex = Lexicon::parse(text).unwrap();
        let idx = TonelessIndex::build(&lex);

        let ni = idx.body_id("ㄋㄧ").unwrap();
        let hc = idx.body_id("ㄏㄠ").unwrap();
        let r_nihc = idx.find_exact(&[ni, hc]);
        assert_eq!(r_nihc.len(), 2);

        let combos = idx.span_body_combos(&segment("nihc"));
        assert_eq!(combos, vec![vec![ni, hc]]);

        // Fuzzy pairs: bit 0 = ㄣ/ㄥ, bit 1 = ㄓ/ㄗ
        let fen = idx.body_id("ㄈㄣ").unwrap();
        let feng = idx.body_id("ㄈㄥ").unwrap();
        assert_eq!(idx.fuzzy_body_alts(fen, 1 << 0), &[feng]);
        assert_eq!(idx.fuzzy_body_alts(fen, 1 << 1), &[] as &[u16]);

        let zhong = idx.body_id("ㄓㄨㄥ").unwrap();
        let zong = idx.body_id("ㄗㄨㄥ").unwrap();
        assert_eq!(idx.fuzzy_body_alts(zhong, 1 << 1), &[zong]);

        assert!(idx.first_key_bodies('n').contains(&ni));
    }

    #[test]
    fn table_covers_data_lexicon_mandarin_syllables() {
        let Some(lex) = repo_lexicon() else {
            return;
        };
        let mut table_bodies = BTreeSet::new();
        for a in 'a'..='z' {
            for b in 'a'..='z' {
                if let Some(bodies) = parse_syllable(a, b) {
                    for &body in bodies {
                        table_bodies.insert(body);
                    }
                }
            }
        }
        let lex_bodies: BTreeSet<&str> = lex.syl_names().iter().map(|s| strip_tone(s)).collect();
        let uncovered: Vec<&str> = lex_bodies.difference(&table_bodies).copied().collect();
        let bare_zhuyin: BTreeSet<&str> = ["", "ㄅ", "ㄆ", "ㄇ", "ㄈ", "ㄉ", "ㄊ", "ㄋ", "ㄌ", "ㄍ", "ㄎ", "ㄏ", "ㄐ", "ㄑ", "ㄒ", "ㄧㄜ"]
            .into_iter()
            .collect();
        for b in uncovered {
            assert!(bare_zhuyin.contains(b), "unexpected uncovered lexicon syllable body: {b}");
        }

        let idx = TonelessIndex::build(&lex);
        // Every single consonant/zero-initial key 'b' excludes bare zhuyin consonant glyphs.
        let b_bodies = idx.first_key_bodies('b');
        assert!(!b_bodies.is_empty());
        assert!(b_bodies.iter().all(|&id| idx.body_name(id) != "ㄅ"));
        // Common multi-syllable test: jbtmtmqihfhc
        let segs = segment("jbtmtmqihfhc");
        assert_eq!(segs.len(), 6);
        assert!(segs.iter().all(|s| s.is_full()));
    }

    #[test]
    fn span_body_combos_and_fuzzy_prune_unindexed_prefixes() {
        let long_reading = vec!["ㄚ"; 25].join("-");
        let long_word = "測".repeat(25);
        let text = format!(
            "\
ㄜˋ 餓 -1.0
ㄝ 耶 -2.0
{long_reading} {long_word} -5.0
ㄓㄨㄥ-ㄍㄨㄛˇ 中國 -1.2
ㄗㄨㄥ 宗 -1.5
ㄍㄨㄛˇ 果 -1.4
"
        );
        let lex = Lexicon::parse(&text).unwrap();
        assert_eq!(lex.max_len, 25);
        let idx = TonelessIndex::build(&lex);

        let e25 = segment(&"ee".repeat(25));
        assert!(idx.span_body_combos(&e25).is_empty());
        assert!(idx.span_fuzzy_indexed(&e25, fuzzy::FUZZY_SOUND).is_empty());

        let zhong = idx.body_id("ㄓㄨㄥ").unwrap();
        let guo = idx.body_id("ㄍㄨㄛ").unwrap();
        let zsgo = segment("zsgo");
        assert!(idx.span_body_combos(&zsgo).is_empty());
        assert_eq!(idx.span_fuzzy_indexed(&zsgo, 1 << 1), vec![vec![zhong, guo]]);
    }

    #[test]
    fn zero_initial_compat_aliases_match_canonical_pairs() {
        let cases = [
            (('a', 'c'), ('a', 'o'), "ㄠ"),
            (('a', 'd'), ('a', 'i'), "ㄞ"),
            (('a', 'j'), ('a', 'n'), "ㄢ"),
            (('e', 'f'), ('e', 'n'), "ㄣ"),
            (('e', 'w'), ('e', 'i'), "ㄟ"),
            (('o', 'z'), ('o', 'u'), "ㄡ"),
        ];
        for ((a1, a2), (c1, c2), expected) in cases {
            assert_eq!(parse_syllable(a1, a2), Some([expected].as_slice()));
            assert_eq!(parse_syllable(a1.to_ascii_uppercase(), a2.to_ascii_uppercase()), Some([expected].as_slice()));
            assert_eq!(parse_syllable(a1, a2), parse_syllable(c1, c2));
        }

        let mut total_pairs = 0usize;
        for a in 'a'..='z' {
            for b in 'a'..='z' {
                if parse_syllable(a, b).is_some() {
                    total_pairs += 1;
                }
            }
        }
        assert_eq!(total_pairs, 418);

        let segs = segment("acadajefewoz");
        assert_eq!(segs.len(), 6);
        let expected_bodies = ["ㄠ", "ㄞ", "ㄢ", "ㄣ", "ㄟ", "ㄡ"];
        let mut raw = String::new();
        for (seg, body) in segs.iter().zip(expected_bodies) {
            assert!(seg.is_full());
            assert_eq!(seg.bodies(), &[body]);
            seg.push_raw_to(&mut raw);
        }
        assert_eq!(raw, "acadajefewoz");

        let text = "\
ㄠˋ 奧 -1.0
ㄞˋ 愛 -1.0
ㄢ 安 -1.0
ㄣ 恩 -1.0
ㄟ 欸 -1.0
ㄡ 歐 -1.0
";
        let lex = Lexicon::parse(text).unwrap();
        let idx = TonelessIndex::build(&lex);
        for key in ['a', 'e', 'o'] {
            let bodies = idx.first_key_bodies(key);
            let mut deduped = bodies.to_vec();
            deduped.sort_unstable();
            deduped.dedup();
            assert_eq!(bodies, deduped.as_slice());
        }
        assert_eq!(idx.first_key_bodies('a').len(), 3);
        assert_eq!(idx.first_key_bodies('e').len(), 2);
        assert_eq!(idx.first_key_bodies('o').len(), 1);
    }

    #[test]
    fn toneless_index_handles_reading_longer_than_255_syllables() {
        let long_reading = vec!["ㄚ"; 256].join("-");
        let long_word = "測".repeat(256);
        let text = format!("ㄋㄧˇ 你 -1.5\n{long_reading} {long_word} -5.0\n");
        let lex = Lexicon::parse(&text).unwrap();
        assert_eq!(lex.max_len, 256);
        let idx = TonelessIndex::build(&lex);
        let ni = idx.body_id("ㄋㄧ").unwrap();
        let a = idx.body_id("ㄚ").unwrap();
        assert_eq!(idx.span_body_combos(&segment("ni")), vec![vec![ni]]);
        assert_eq!(idx.span_body_combos(&segment(&"aa".repeat(256))), vec![vec![a; 256]]);
    }

    #[test]
    fn prefix_and_trailing_index_helpers_cover_unindexed_prefixes_and_tails() {
        let text = "\
ㄋㄧˇ 你 -1.5
ㄋㄧˇ-ㄏㄠˇ 你好 -2.0
ㄋㄧˇ-ㄏㄠˇ-ㄇㄚ 你好嗎 -3.0
ㄇㄟˊ 沒 -1.5
ㄇㄟˊ-ㄍㄨㄢ-ㄒㄧˋ 沒關係 -2.5
ㄨㄛˇ 我 -1.4
ㄨㄛˇ-ㄧㄠˋ 我要 -2.2
ㄨㄛˇ-ㄞˋ 我愛 -2.4
";
        let lex = Lexicon::parse(text).unwrap();
        let idx = TonelessIndex::build(&lex);

        // `mwgr` ("ㄇㄟ-ㄍㄨㄢ") has no exact 2-syllable entry, so span_body_combos is empty
        // while span_prefix_combos finds ["ㄇㄟ", "ㄍㄨㄢ"] for "沒關係".
        let mwgr = segment("mwgr");
        assert!(idx.span_body_combos(&mwgr).is_empty());
        let pcombos = idx.span_prefix_combos(&mwgr);
        assert_eq!(pcombos.len(), 1);
        let prefix_hits: Vec<Vec<u16>> = idx.find_prefix_buckets(&pcombos[0]).map(|(k, _)| k.to_vec()).collect();
        assert_eq!(prefix_hits.len(), 1);

        // Trailing exact & prefix combos for Initial ('h') and ZeroStart ('y', 'a').
        let ni = segment("ni");
        let nih_exact = idx.span_trailing_exact_combos(&ni, 'h');
        assert_eq!(nih_exact.len(), 1);
        assert_eq!(idx.find_exact(&nih_exact[0]).len(), 1);
        let nih_pref = idx.span_trailing_prefix_combos(&ni, 'h');
        assert_eq!(nih_pref.len(), 1);
        assert_eq!(idx.find_prefix_buckets(&nih_pref[0]).count(), 2); // 你好, 你好嗎

        let wo = segment("wo");
        assert_eq!(idx.span_trailing_exact_combos(&wo, 'y').len(), 1);
        assert_eq!(idx.span_trailing_exact_combos(&wo, 'a').len(), 1);

        // Reading matchers.
        let r_nihc = vec!["ㄋㄧˇ".into(), "ㄏㄠˇ".into()];
        let r_nihcma = vec!["ㄋㄧˇ".into(), "ㄏㄠˇ".into(), "ㄇㄚ".into()];
        assert!(idx.reading_matches_segs_and_tail(&r_nihc, &ni, 'h'));
        assert!(!idx.reading_matches_segs_and_tail(&r_nihcma, &ni, 'h'));
        assert!(!idx.reading_matches_segs_and_tail(&r_nihc, &ni, 't'));
        assert!(idx.reading_has_prefix_segs(&r_nihcma, &ni, Some('h')));
        assert!(!idx.reading_has_prefix_segs(&r_nihc, &ni, Some('h')));
        assert!(idx.reading_has_prefix_segs(&r_nihc, &ni, None));
        assert!(idx.reading_has_prefix_segs(&r_nihcma, &ni, None));
    }
}
