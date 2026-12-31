//! Direct Bopomofo physical-key mapping and debounced reading auto-fill for `bopomola-settings`
//! (docs/spec/linux.md §10.2).
//!
//! - [`reading_key`] maps Linux XKB hardware keycodes (`evdev + 8`) to US ANSI keycaps and delegates to the
//!   shared pure `shanjie_win_proto::reading_keys::press` (Standard/Eten only; inactive on Shuangpin/Pinyin).
//! - [`Fill`] tracks `readingEditedByUser` (`by_user`), debounces changes to `詞` (`DEBOUNCE_MS = 180`),
//!   queries read-only `InspectReading` (whole-word first, then deduplicated per-character fallback),
//!   discards stale generations, and fails silently when the engine is unreachable.
//!
//! R2: words and readings are user text; nothing here derives `Debug` on user text and every buffer is `Zeroed`.

use crate::user_words::{tidy_str, Env};
use shanjie_win_proto::inspect::{InspectReadingResult, DONE};
use shanjie_win_proto::reading_keys::{self, Press};
use shanjie_win_proto::wipe::Zeroed;
use std::time::Duration;

/// Debounce delay before querying the engine for a newly typed word.
pub const DEBOUNCE: Duration = Duration::from_millis(180);

/// Maps a Linux XKB hardware keycode (`evdev + 8`, standard on X11 and Wayland GTK4) to its unshifted US ANSI keycap.
/// Navigation, editing keys (Backspace, Delete, Enter, Tab, Esc, Insert), function keys, and numpad keys return `None`.
pub fn xkb_cap(keycode: u32) -> Option<char> {
    let evdev = keycode.checked_sub(8)?;
    const ROW1: &str = "1234567890-="; // KEY_1 (2) .. KEY_EQUAL (13)
    const ROW2: &str = "qwertyuiop[]"; // KEY_Q (16) .. KEY_RIGHTBRACE (27)
    const ROW3: &str = "asdfghjkl;'`"; // KEY_A (30) .. KEY_GRAVE (41)
    const ROW4: &str = "zxcvbnm,./"; // KEY_Z (44) .. KEY_SLASH (53)
    let pick = |row: &str, first: u32| row.chars().nth((evdev - first) as usize);
    match evdev {
        2..=13 => pick(ROW1, 2),
        16..=27 => pick(ROW2, 16),
        30..=41 => pick(ROW3, 30),
        43 | 86 => Some('\\'), // KEY_BACKSLASH / KEY_102ND
        44..=53 => pick(ROW4, 44),
        57 => Some(' '), // KEY_SPACE
        _ => None,
    }
}

/// Modifiers held during a key press in a reading field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KeyMods {
    pub shift: bool,
    /// Ctrl, Alt, AltGr, Super, Hyper, or Meta.
    pub other: bool,
}

/// Pure Linux key decision for a direct-Bopomofo reading field (`注音` entry, or inspector query entry with `注音鍵` ON).
/// - Shortcuts (`mods.other`) and non-character keys (`xkb_cap == None`, including arrows, Backspace, Delete, Enter, Tab, Esc, numpad) always `Pass`.
/// - On Shuangpin (`2`) and Hanyu Pinyin (`3`), always `Pass` (never hijacks keys).
/// - On Standard (`0`) and Eten (`1`), unshifted 41-key symbols/tones + Space follow `reading_keys::press`; unmapped ASCII keys and Shift+character keys return `Nothing` so IME never composes stray text.
pub fn reading_key(layout: u8, keycode: u32, mods: KeyMods, before: Option<char>) -> Press {
    if mods.other {
        return Press::Pass;
    }
    let Some(c) = xkb_cap(keycode) else {
        return Press::Pass;
    };
    match reading_keys::press(layout, c, before) {
        Press::Insert { .. } if mods.shift => Press::Nothing,
        p => p,
    }
}

// ---- auto-fill reading from 詞 ----

/// Matches `core::learn::is_han`.
pub fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2EBEF
            | 0x30000..=0x3134F
            | 0x2F800..=0x2FA1F
            | 0x3007
    )
}

/// Whether `word` is 2..=8 Han characters (eligible for reading auto-fill).
pub fn is_word(word: &str) -> bool {
    let mut n = 0usize;
    for c in word.chars() {
        if !is_han(c) {
            return false;
        }
        n += 1;
        if n > 8 {
            return false;
        }
    }
    (2..=8).contains(&n)
}

/// One read-only lookup job for auto-filling `注音` from `詞`.
pub struct FillJob {
    number: u64,
    word: Zeroed<String>,
}

/// Reply returned from [`FillJob::run`] to [`Fill::take`].
pub struct FillReply {
    number: u64,
    reading: Option<Zeroed<String>>,
}

impl FillJob {
    pub fn id(&self) -> u64 {
        self.number
    }

    pub fn run(self, env: &Env) -> FillReply {
        let reading = lookup_reading(&self.word, |q| env.inspect(q.as_bytes(), b"").ok());
        FillReply { number: self.number, reading }
    }
}

impl FillReply {
    /// For a background lookup whose thread ended without an answer.
    pub fn lost(number: u64) -> FillReply {
        FillReply { number, reading: None }
    }
}

/// Whole-word `InspectReading` first (handles heteronym compounds like `銀行` -> `ㄧㄣˊ ㄏㄤˊ`),
/// then deduplicated per-character fallback (handles new words like `閱心` or repeated chars like `天天`).
fn lookup_reading(word: &str, mut ask: impl FnMut(&str) -> Option<Zeroed<InspectReadingResult>>) -> Option<Zeroed<String>> {
    let char_count = word.chars().count();
    let whole_res = ask(word)?;
    if let Some(r) = first_reading(&whole_res, char_count) {
        return Some(r);
    }
    let mut found: Vec<(char, Zeroed<String>)> = Vec::new();
    let mut ch_buf = [0u8; 4];
    for ch in word.chars() {
        if !found.iter().any(|(known, _)| *known == ch) {
            let s = ch.encode_utf8(&mut ch_buf);
            let res = ask(s);
            ch_buf.fill(0);
            std::hint::black_box(&ch_buf);
            let res = res?;
            let r = first_reading(&res, 1)?;
            found.push((ch, r));
        }
    }
    let of = |ch: char| found.iter().find(|(k, _)| *k == ch).map(|(_, r)| r.as_str());
    let cap: usize = word.chars().filter_map(of).map(|r| r.len() + 1).sum();
    let mut out = Zeroed::new(String::with_capacity(cap));
    for r in word.chars().filter_map(of) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(r);
    }
    Some(out)
}

fn first_reading(r: &InspectReadingResult, syllables: usize) -> Option<Zeroed<String>> {
    if r.code != DONE {
        return None;
    }
    let count = |units: &[u16]| units.split(|&u| u == u16::from(b' ')).filter(|s| !s.is_empty()).count();
    let g = r.groups.iter().find(|g| count(&g.reading) == syllables)?;
    let mut out = String::with_capacity(g.reading.len() * 3);
    out.extend(char::decode_utf16(g.reading.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
    if out.is_empty() {
        return None;
    }
    Some(Zeroed::new(out))
}

/// Action the GTK UI should take after [`Fill::seen`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FillAction {
    /// Update the `注音` entry text to [`Fill::reading`] (clears stale auto-filled reading when `詞` changed).
    pub put: bool,
    /// Schedule (or reschedule) the debounce timer for [`Fill::ask`]; `false` cancels any pending timer.
    pub wait: bool,
}

/// Main-thread state machine for auto-filling `注音` from `詞`.
pub struct Fill {
    word: Zeroed<String>,
    reading: Zeroed<String>,
    /// True once the user manually edits `注音`; cleared when `注音` becomes empty or after a successful add.
    by_user: bool,
    due: bool,
    last_number: u64,
    out: Option<u64>,
}

impl Default for Fill {
    fn default() -> Self {
        Self::new()
    }
}

impl Fill {
    pub fn new() -> Self {
        Self {
            word: Zeroed::new(String::new()),
            reading: Zeroed::new(String::new()),
            by_user: false,
            due: false,
            last_number: 0,
            out: None,
        }
    }

    /// Observe current `(word, reading, composing)` from the two `gtk::Entry` widgets.
    pub fn seen(&mut self, word: &str, reading: &str, composing: bool) -> FillAction {
        if self.reading.as_str() != reading {
            let mut next = Zeroed::new(String::with_capacity(reading.len()));
            next.push_str(reading);
            self.reading = next;
            self.by_user = !reading.is_empty();
            self.due = false;
            self.out = None;
        }
        let clean_word = tidy_str(word);
        let mut put = false;
        if self.word.as_str() != clean_word.as_str() {
            self.word = clean_word;
            self.out = None;
            self.due = !self.by_user && is_word(&self.word);
            if !self.by_user && !self.reading.is_empty() {
                self.reading = Zeroed::new(String::new());
                put = true;
            }
        }
        FillAction { put, wait: self.due && !composing }
    }

    /// Called when the debounce timer fires; returns the background job if still due.
    pub fn ask(&mut self) -> Option<FillJob> {
        if !std::mem::take(&mut self.due) {
            return None;
        }
        self.last_number += 1;
        self.out = Some(self.last_number);
        let mut w = Zeroed::new(String::with_capacity(self.word.len()));
        w.push_str(&self.word);
        Some(FillJob { number: self.last_number, word: w })
    }

    /// Applies an async reply iff its generation matches and the user has not edited `注音`.
    pub fn take(&mut self, reply: FillReply) -> bool {
        if self.out != Some(reply.number) {
            return false;
        }
        self.out = None;
        if self.by_user {
            return false;
        }
        let Some(reading) = reply.reading else {
            return false;
        };
        self.reading = reading;
        true
    }

    pub fn reading(&self) -> &str {
        &self.reading
    }

    pub fn edited_by_user(&self) -> bool {
        self.by_user
    }

    /// Resets state after a word is successfully added or when leaving the `自訂詞` page.
    pub fn clear(&mut self) {
        let last_number = self.last_number;
        *self = Self { last_number, ..Self::new() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use shanjie_win_proto::inspect::{InspectCandidate, InspectGroup, FAILED};

    fn xkb_of_char(c: char) -> u32 {
        for kc in 8..200u32 {
            if xkb_cap(kc) == Some(c) {
                return kc;
            }
        }
        panic!("no xkb keycode for {c:?}");
    }

    fn type_seq(layout: u8, seq: &str) -> String {
        let mut text = String::new();
        let plain = KeyMods { shift: false, other: false };
        for ch in seq.chars() {
            let kc = xkb_of_char(ch);
            let before = text.chars().last();
            match reading_key(layout, kc, plain, before) {
                Press::Insert { space, symbol } => {
                    if space {
                        text.push(' ');
                    }
                    text.push(symbol);
                }
                Press::Nothing | Press::Pass => {}
            }
        }
        text
    }

    #[test]
    fn xkb_mapping_covers_all_41_keys_both_layouts_and_auto_spacing() {
        // Cross-check every key in core's Standard (0) and Eten (1) tables.
        let std_keys = "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-6347";
        let eten_keys = "bpmfdtnlvkhg7c,./j;'sexuaorwiqzy890-=2341";
        let plain = KeyMods { shift: false, other: false };
        for (layout, keys) in [(0u8, std_keys), (1u8, eten_keys)] {
            for k in keys.chars() {
                let kc = xkb_of_char(k);
                assert!(matches!(reading_key(layout, kc, plain, None), Press::Insert { space: false, .. }), "layout {layout} key {k}");
            }
        }
        // Muscle-memory auto-spacing & space dedupe.
        assert_eq!(type_seq(0, "m,4vup"), "ㄩㄝˋ ㄒㄧㄣ");
        assert_eq!(type_seq(0, "m,4 vup"), "ㄩㄝˋ ㄒㄧㄣ");
        assert_eq!(type_seq(0, "vup m,4"), "ㄒㄧㄣ ㄩㄝˋ");
        assert_eq!(type_seq(0, "a87"), "ㄇㄚ˙");
        assert_eq!(type_seq(1, "uw4ce9"), "ㄩㄝˋ ㄒㄧㄣ");
        assert_eq!(type_seq(1, "uw4 ce9"), "ㄩㄝˋ ㄒㄧㄣ");

        // Unmapped printable ASCII keys are consumed as Nothing on Standard/Eten.
        assert!(reading_key(0, xkb_of_char('['), plain, None) == Press::Nothing);
        assert!(reading_key(1, xkb_of_char('5'), plain, None) == Press::Nothing);

        // Shift+character is Nothing (prevents Shift-English leakage), while Ctrl/Alt/Super shortcuts Pass.
        let shift = KeyMods { shift: true, other: false };
        let ctrl = KeyMods { shift: false, other: true };
        assert!(reading_key(0, xkb_of_char('a'), shift, None) == Press::Nothing);
        assert!(reading_key(0, xkb_of_char('c'), ctrl, None) == Press::Pass);
        assert!(reading_key(0, xkb_of_char('v'), ctrl, None) == Press::Pass);

        // Navigation, editing, Escape, Enter, Tab, numpad always Pass (even with Shift).
        for evdev in [1u32, 14, 15, 28, 71, 79, 96, 102, 103, 105, 106, 107, 108, 110, 111] {
            let kc = evdev + 8;
            assert!(reading_key(0, kc, plain, None) == Press::Pass, "evdev {evdev}");
            assert!(reading_key(0, kc, shift, None) == Press::Pass, "shift+evdev {evdev}");
        }

        // Shuangpin (2) and Pinyin (3) never intercept any key.
        for layout in [2u8, 3] {
            for k in "m,4vup [".chars() {
                assert!(reading_key(layout, xkb_of_char(k), plain, Some('ˋ')) == Press::Pass);
            }
        }
    }

    fn mk_res(readings: &[&str]) -> Zeroed<InspectReadingResult> {
        Zeroed::new(InspectReadingResult {
            code: DONE,
            learning_read: true,
            learning_unavailable: false,
            truncated: false,
            groups: readings
                .iter()
                .map(|r| InspectGroup {
                    reading: r.encode_utf16().collect(),
                    candidates: vec![InspectCandidate {
                        word: "詞".encode_utf16().collect(),
                        rank: 1,
                        source: 0,
                        rule_flags: 0,
                        context_match: 0,
                        base_score: -1.0,
                        effective_score: -1.0,
                        learned_weight: 0.0,
                        last_used_day: 0,
                    }],
                })
                .collect(),
        })
    }

    #[test]
    fn lookup_prefers_whole_word_then_deduped_per_char_and_silent_fail() {
        // Whole-word hit (銀行 -> ㄧㄣˊ ㄏㄤˊ, only 1 call).
        let mut calls = Vec::new();
        let got = lookup_reading("銀行", |q| {
            calls.push(q.to_string());
            Some(mk_res(&["ㄧㄣˊ ㄏㄤˊ"]))
        });
        assert_eq!(got.as_deref().map(String::as_str), Some("ㄧㄣˊ ㄏㄤˊ"));
        assert_eq!(calls, vec!["銀行"]);

        // Per-char fallback with deduplication (天天 -> 1 whole-word miss + 1 char call).
        calls.clear();
        let got = lookup_reading("天天", |q| {
            calls.push(q.to_string());
            match q {
                "天天" => Some(mk_res(&[])),
                "天" => Some(mk_res(&["ㄊㄧㄢ"])),
                _ => None,
            }
        });
        assert_eq!(got.as_deref().map(String::as_str), Some("ㄊㄧㄢ ㄊㄧㄢ"));
        assert_eq!(calls, vec!["天天", "天"]);

        // Per-char fallback for 閱心 -> ㄩㄝˋ ㄒㄧㄣ.
        let got = lookup_reading("閱心", |q| match q {
            "閱心" => Some(mk_res(&[])),
            "閱" => Some(mk_res(&["ㄩㄝˋ"])),
            "心" => Some(mk_res(&["ㄒㄧㄣ"])),
            _ => None,
        });
        assert_eq!(got.as_deref().map(String::as_str), Some("ㄩㄝˋ ㄒㄧㄣ"));

        // Unreachable engine or failed response -> None silently.
        assert!(lookup_reading("閱心", |_| None).is_none());
        assert!(lookup_reading("閱心", |_| Some(Zeroed::new(InspectReadingResult::failed(FAILED, true)))).is_none());
    }

    #[test]
    fn fill_state_machine_respects_user_edit_composing_stale_and_zeroing() {
        let mut fill = Fill::new();
        // Non-Han or len < 2 / > 8 does not schedule.
        assert_eq!(fill.seen("閱", "", false), FillAction { put: false, wait: false });
        assert_eq!(fill.seen("abc", "", false), FillAction { put: false, wait: false });
        assert_eq!(fill.seen("一二三四五六七八九", "", false), FillAction { put: false, wait: false });
        assert!(fill.ask().is_none());

        // Composing defers debounce until preedit clears.
        assert_eq!(fill.seen("閱心", "", true), FillAction { put: false, wait: false });
        assert_eq!(fill.seen("閱心", "", false), FillAction { put: false, wait: true });
        let j1 = fill.ask().unwrap();
        assert!(fill.take(FillReply { number: j1.id(), reading: Some(Zeroed::new("ㄩㄝˋ ㄒㄧㄣ".into())) }));
        assert_eq!(fill.reading(), "ㄩㄝˋ ㄒㄧㄣ");
        assert!(!fill.edited_by_user());

        // Changing 詞 while !edited_by_user clears old auto-filled reading immediately.
        assert_eq!(fill.seen("銀行", "ㄩㄝˋ ㄒㄧㄣ", false), FillAction { put: true, wait: true });
        assert_eq!(fill.reading(), "");
        let j2 = fill.ask().unwrap();

        // Stale reply (j1) is discarded; fresh reply (j2) applies.
        assert!(!fill.take(FillReply { number: j1.id(), reading: Some(Zeroed::new("ㄩㄝˋ ㄒㄧㄣ".into())) }));
        assert!(fill.take(FillReply { number: j2.id(), reading: Some(Zeroed::new("ㄧㄣˊ ㄏㄤˊ".into())) }));
        assert_eq!(fill.reading(), "ㄧㄣˊ ㄏㄤˊ");

        // Manual edit to 注音 locks auto-fill.
        assert_eq!(fill.seen("銀行", "ㄧㄣˊ ㄒㄧㄥˊ", false), FillAction { put: false, wait: false });
        assert!(fill.edited_by_user());
        assert_eq!(fill.seen("閱心", "ㄧㄣˊ ㄒㄧㄥˊ", false), FillAction { put: false, wait: false });
        assert!(fill.ask().is_none());

        // Clearing 注音 unlocks auto-fill for subsequent 詞 edits (without immediately refilling).
        assert_eq!(fill.seen("閱心", "", false), FillAction { put: false, wait: false });
        assert!(!fill.edited_by_user());
        assert_eq!(fill.seen("天天", "", false), FillAction { put: false, wait: true });
        let j3 = fill.ask().unwrap();
        // clear() resets and invalidates in-flight j3.
        fill.clear();
        assert!(!fill.take(FillReply { number: j3.id(), reading: Some(Zeroed::new("ㄊㄧㄢ ㄊㄧㄢ".into())) }));

        // Zeroed heap hygiene check.
        let _w = Watch::new(&["閱心讀音"]);
        fill.seen("閱心", "", false);
        let j = fill.ask().unwrap();
        assert!(fill.take(FillReply { number: j.id(), reading: Some(Zeroed::new("閱心讀音".into())) }));
        drop(j);
        fill.clear();
        assert_eq!(freed::seen(), 0);
    }
}
