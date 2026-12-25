//! What the released DLL v1.3.2 (168b645e92a1) does with a key and with a host of another build, cut verbatim for the tests (WIN-PROTO-COMPAT §6.1):
//! `windows/tip/src/keys.rs`, then `sanitize_mismatched_config`, `poll_snapshot_allowed` and `sanitize_mismatched_out` of `client.rs`, then
//! `passthrough_commit_char` of `tip.rs`. Only the paths to other modules changed (the types are those of `super::v19`).
//! Never edited: a released DLL does not change.
#![allow(dead_code)]

pub const KIND_CHAR: u32 = 1;
pub const KIND_SPACE: u32 = 2;
pub const KIND_KEYPAD: u32 = 16;

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_CAPS: u32 = 16;

/// The `ShanjieKey` the host gets (docs/spec/windows-tip.md §5.3).
pub use super::v19::Key;
use super::v19::settings::HALF_PUNCT_ALL_MASK;
use super::v19::{self as shanjie_win_proto, snapshot_ok, ClientConfig, Out};

/// Modifier state read by the sink with `GetKeyState`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub win: bool,
    pub caps: bool,
}

/// `VK_PRIOR` and `VK_NEXT` are absent on purpose: `map_key` adds them only while the candidate window is open (docs/spec/windows-tip.md §3.6).
const SPECIAL: [(u32, u32); 12] = [
    (0x20, 2),  // VK_SPACE
    (0x0D, 3),  // VK_RETURN
    (0x08, 4),  // VK_BACK
    (0x2E, 5),  // VK_DELETE
    (0x1B, 6),  // VK_ESCAPE
    (0x25, 7),  // VK_LEFT
    (0x27, 8),  // VK_RIGHT
    (0x26, 9),  // VK_UP
    (0x28, 10), // VK_DOWN
    (0x24, 11), // VK_HOME
    (0x23, 12), // VK_END
    (0x09, 13), // VK_TAB
];

/// The keycap on a US keyboard without Shift: the standard zhuyin layout is physical, so a fixed table, never `ToUnicode`.
const OEM: [(u32, char); 11] = [
    (0xBA, ';'),  // VK_OEM_1
    (0xBF, '/'),  // VK_OEM_2
    (0xC0, '`'),  // VK_OEM_3
    (0xDB, '['),  // VK_OEM_4
    (0xDC, '\\'), // VK_OEM_5
    (0xDD, ']'),  // VK_OEM_6
    (0xDE, '\''), // VK_OEM_7
    (0xBB, '='),  // VK_OEM_PLUS
    (0xBD, '-'),  // VK_OEM_MINUS
    (0xBC, ','),  // VK_OEM_COMMA
    (0xBE, '.'),  // VK_OEM_PERIOD
];

/// Right-hand numeric keypad character keys (`VK_NUMPAD0..9`, `*`, `+`, `-`, `.`, `/`; `NUMPAD-1`).
const KEYPAD: [(u32, char); 15] = [
    (0x60, '0'), // VK_NUMPAD0
    (0x61, '1'), // VK_NUMPAD1
    (0x62, '2'), // VK_NUMPAD2
    (0x63, '3'), // VK_NUMPAD3
    (0x64, '4'), // VK_NUMPAD4
    (0x65, '5'), // VK_NUMPAD5
    (0x66, '6'), // VK_NUMPAD6
    (0x67, '7'), // VK_NUMPAD7
    (0x68, '8'), // VK_NUMPAD8
    (0x69, '9'), // VK_NUMPAD9
    (0x6A, '*'), // VK_MULTIPLY
    (0x6B, '+'), // VK_ADD
    (0x6D, '-'), // VK_SUBTRACT
    (0x6E, '.'), // VK_DECIMAL
    (0x6F, '/'), // VK_DIVIDE
];

const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
/// `VK_G` (`0x47`), used by the unified `Ctrl+Alt+G` Simplified Chinese output toggle hotkey.
pub const VK_G: u32 = 0x47;
/// `VK_OEM_COMMA` (`0xBC`), used by the Windows `Ctrl+Alt+,` floating punctuation keypad hotkey.
pub const VK_OEM_COMMA: u32 = 0xBC;
/// `PAGE_UP` and `PAGE_DOWN` of shanjie.h.
const KIND_PAGE_UP: u32 = 14;
const KIND_PAGE_DOWN: u32 = 15;

/// True iff `(vk, mods)` is the unified Windows/Linux `Ctrl+Alt+G` shortcut for toggling
/// Simplified Chinese output (`Shift` and `Win` must be clear; `Caps Lock` is ignored).
pub const fn is_simplified_hotkey(vk: u32, mods: Mods) -> bool {
    vk == VK_G && mods.ctrl && mods.alt && !mods.shift && !mods.win
}

/// True iff `(vk, mods)` is the Windows `Ctrl+Alt+,` floating punctuation keypad shortcut
/// (`Shift` and `Win` must be clear; `Caps Lock` is ignored, `WIN-PUNCT-KEYPAD-1` §2.2).
pub const fn is_keypad_hotkey(vk: u32, mods: Mods) -> bool {
    vk == VK_OEM_COMMA && mods.ctrl && mods.alt && !mods.shift && !mods.win
}

/// Local keyboard navigation action while the floating punctuation keypad is open (`WIN-PUNCT-KEYPAD-1` §2.4, `[F3]`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeypadNavKey {
    Left,
    Right,
    Up,
    Down,
    PrevCategory,
    NextCategory,
    Enter,
    Escape,
}

/// Matches keyboard navigation keys while the floating punctuation keypad is open (`WIN-PUNCT-KEYPAD-1` §2.4, `[F3]`):
/// strictly requires `!mods.ctrl && !mods.alt && !mods.win`, and allows `mods.shift` ONLY on `Tab`
/// (`Shift+Tab` = previous category). Never matches `Alt+Tab`, `Ctrl+Tab`, `Ctrl+Enter`, `Win+Left`, `Shift+Enter`, etc.
pub const fn keypad_nav_key(vk: u32, mods: Mods) -> Option<KeypadNavKey> {
    if mods.ctrl || mods.alt || mods.win {
        return None;
    }
    match vk {
        0x09 => Some(if mods.shift { KeypadNavKey::PrevCategory } else { KeypadNavKey::NextCategory }),
        0x1B if !mods.shift => Some(KeypadNavKey::Escape),
        0x0D if !mods.shift => Some(KeypadNavKey::Enter),
        0x25 if !mods.shift => Some(KeypadNavKey::Left),
        0x27 if !mods.shift => Some(KeypadNavKey::Right),
        0x26 if !mods.shift => Some(KeypadNavKey::Up),
        0x28 if !mods.shift => Some(KeypadNavKey::Down),
        0x21 if !mods.shift => Some(KeypadNavKey::PrevCategory),
        0x22 if !mods.shift => Some(KeypadNavKey::NextCategory),
        _ => None,
    }
}

/// True iff `(vk, mods)` is `Ctrl+A` (select all: `Shift`, `Alt`, and `Win` must be clear;
/// `Caps Lock` is ignored so `Caps+Ctrl+A` still triggers select-all).
pub const fn is_ctrl_a(vk: u32, mods: Mods) -> bool {
    vk == 0x41 && mods.ctrl && !mods.shift && !mods.alt && !mods.win
}

/// True iff `vk` is a bare `Ctrl` or `Alt` virtual key (`VK_CONTROL`, `VK_LCONTROL`, `VK_RCONTROL`,
/// `VK_MENU`, `VK_LMENU`, `VK_RMENU`).
pub const fn is_ctrl_or_alt_vk(vk: u32) -> bool {
    matches!(vk, 0x11 | 0xA2 | 0xA3 | 0x12 | 0xA4 | 0xA5)
}

/// `None` for a key the core never sees (Alt or Win held, or a key outside the table): the key goes to the app.
/// `page_keys_open`: `out.candidate_vertical == 1 && out.candidate_selected >= 0` (vertical candidate window open).
/// Page Up and Page Down map ONLY then and only with no modifier held: on an entered vertical prediction row
/// (`candidate_vertical == 2`) or a passive prediction row (`candidate_selected == -1`), `page_keys_open` is false so
/// `OnTestKeyDown` returns FALSE and never swallows `VK_PRIOR`/`VK_NEXT` into `VK_PROCESSKEY` (WIN-W2 §1.3).
pub fn map_key(vk: u32, m: Mods, page_keys_open: bool) -> Option<Key> {
    if m.alt || m.win {
        return None;
    }
    let modifiers = (m.shift as u32 * MOD_SHIFT) | (m.ctrl as u32 * MOD_CONTROL) | (m.caps as u32 * MOD_CAPS);
    let (kind, ch) = if let Some(&(_, kind)) = SPECIAL.iter().find(|(v, _)| *v == vk) {
        (kind, 0)
    } else if (vk == VK_PRIOR || vk == VK_NEXT) && page_keys_open && modifiers == 0 {
        (if vk == VK_PRIOR { KIND_PAGE_UP } else { KIND_PAGE_DOWN }, 0)
    } else if let Some(&(_, c)) = KEYPAD.iter().find(|(v, _)| *v == vk) {
        (KIND_KEYPAD, c as u32)
    } else if let Some(&(_, c)) = OEM.iter().find(|(v, _)| *v == vk) {
        (KIND_CHAR, c as u32)
    } else if (0x30..=0x39).contains(&vk) {
        (KIND_CHAR, vk) // '0'..'9' have the VK of their character
    } else if (0x41..=0x5A).contains(&vk) {
        (KIND_CHAR, vk + 0x20) // 'A'..'Z' to 'a'..'z'
    } else {
        return None;
    };
    Some(Key { kind, ch, modifiers })
}

/// True iff Page Up / Page Down should be claimed (`candidate_vertical == 1 && candidate_selected >= 0`).
pub fn page_keys_open(out: &shanjie_win_proto::Out) -> bool {
    out.candidate_vertical == 1 && out.candidate_selected >= 0
}

/// The keycaps whose Shift form is a punctuation key of docs/spec/keys-and-composition.md §8.1 (Shift+, gives ，, Shift+1 gives ！, …).
const SHIFT_PUNCT: [char; 13] = [',', '.', '/', '1', ';', '\\', '=', '[', ']', '9', '0', '`', '\''];

/// Key scheme 1 (Win11 Microsoft Bopomofo): the 6 active `Ctrl+<symbol>` keys, 5 active `Ctrl+Shift+<symbol>` keys,
/// and 5 plain symbol keys (`'`, `=` are Zhuyin on ETen; plain `` ` `` enters rule 2b backtick leader so it is eaten).
const MS_CTRL_PUNCT: [char; 6] = [',', '.', ';', '\'', '[', ']'];
const MS_CTRL_SHIFT_PUNCT: [char; 5] = ['1', '/', ';', '[', ']'];
const MS_PLAIN_PUNCT: [char; 5] = ['[', ']', '\\', '\'', '='];

/// Bit positions in `ClientConfig.half_punct_mask` for `MOD_SHIFT` character keys (bits 0..=20 in `shanjie.h` / `core/src/engine.rs`).
const HALF_PUNCT_SHIFT: [(char, u8); 21] = [
    ('`', 0),
    ('1', 1),
    ('2', 2),
    ('3', 3),
    ('4', 4),
    ('5', 5),
    ('6', 6),
    ('7', 7),
    ('8', 8),
    ('9', 9),
    ('0', 10),
    ('-', 11),
    ('=', 12),
    ('[', 13),
    (']', 14),
    ('\\', 15),
    (';', 16),
    ('\'', 17),
    (',', 18),
    ('.', 19),
    ('/', 20),
];

/// Mode-aware wrapper over [`may_eat`] for `OnTestKeyDown`: in ASCII composing mode (`ascii_mode == true`),
/// the core never enables `ms_caps_shift_letter`, so any key carrying `MOD_CAPS` passes through under Rule 1.
pub fn may_eat_in_mode(cfg: &ClientConfig, composing: bool, window: bool, full_width: bool, ascii_mode: bool, k: Key) -> bool {
    if ascii_mode && k.modifiers & MOD_CAPS != 0 {
        return false;
    }
    may_eat(cfg, composing, window, full_width, k)
}

/// `OnTestKeyDown` does not advance the engine, so it can only say "may eat" (Chinese mode, `ascii_mode == false`;
/// call [`may_eat_in_mode`] when `ascii_mode` may be true). Any key with `MOD_CAPS` is refused EXCEPT
/// `key_scheme == 1 && layout <= 1 && (composing || window) && Caps+Shift+letter` (which routes to core rule 2n / full-width
/// Shift+letter to emit lower-case); any `KIND_KEYPAD` key with `MOD_CONTROL` is ALWAYS refused. Otherwise, with a composition
/// or a candidate window open every mapped key may be eaten, whatever the config.
/// Without one, exactly the keys the core handles with an empty composition under `(cfg, full_width)`:
/// - `Shift+Space`: eaten iff `cfg.key_scheme == 1 && cfg.layout <= 1` (toggles full-width);
/// - plain `Space`: eaten iff `cfg.key_scheme == 1 && cfg.layout <= 1 && full_width` (commits U+3000);
/// - plain (`modifiers == 0`) character keys:
///   - `layout ∈ {2, 3}` (Flypy / Pinyin): `'a'..='z'`, `, . ; /`, and `` ` ``, plus (`key_scheme == 0` only) `[` `]` `\` `'`;
///   - `key_scheme == 0` (Mac, Zhuyin): every mapped key on Standard (`layout == 0`), and every mapped key EXCEPT `'5'` and `'6'` on ETen (`layout == 1`);
///   - `key_scheme == 1` (MS, Zhuyin): passes through `MS_PLAIN_PUNCT` (`[ ] \ ' =`) when not Zhuyin/tone on the layout and `!full_width`
///     (in `full_width`, Rule 2m commits them as full-width; ETen `'5'` and `'6'` ALWAYS pass through even in `full_width`);
/// - `MOD_SHIFT`:
///   - `Shift+A..Z` when `shift_en_run_on` (`cfg.english && cfg.ascii_on()`) or (`cfg.key_scheme == 1 && cfg.layout <= 1 && full_width`);
///   - `key_scheme == 1`: all 21 `HALF_PUNCT_SHIFT` keys are eaten iff `cfg.layout <= 1 && full_width` (otherwise pass through);
///   - `key_scheme == 0`: `half_punct_mask`, `SHIFT_PUNCT`, McBopomofo `'2'..='8'`, or Flypy/Pinyin `punct_layout == 3`;
/// - `MOD_CONTROL`: `\` in scheme 0 (plus 6 `MS_CTRL_PUNCT` when `cfg.ctrl_punct`); 6 `MS_CTRL_PUNCT` in scheme 1;
/// - `MOD_CONTROL | MOD_SHIFT`: 5 `MS_CTRL_SHIFT_PUNCT` in scheme 1 (or scheme 0 with `cfg.ctrl_punct`).
pub fn may_eat(cfg: &ClientConfig, composing: bool, window: bool, full_width: bool, k: Key) -> bool {
    let ms_zhuyin = cfg.key_scheme == 1 && cfg.layout <= 1;
    if k.modifiers & MOD_CAPS != 0 {
        return ms_zhuyin
            && (composing || window)
            && k.kind == KIND_CHAR
            && k.modifiers == (MOD_SHIFT | MOD_CAPS)
            && char::from_u32(k.ch).is_some_and(|c| c.is_ascii_alphabetic());
    }
    if k.kind == KIND_KEYPAD && k.modifiers & MOD_CONTROL != 0 {
        return false;
    }
    if composing || window {
        return true;
    }
    if k.kind == KIND_SPACE {
        return match k.modifiers {
            MOD_SHIFT => ms_zhuyin,
            0 => ms_zhuyin && full_width,
            _ => false,
        };
    }
    if k.kind != KIND_CHAR {
        return false;
    }
    let Some(ch) = char::from_u32(k.ch) else {
        return false;
    };
    let ms = cfg.key_scheme == 1;
    let eten = cfg.layout == 1;
    let flypy_or_pinyin = matches!(cfg.layout, 2 | 3);
    let shift_en_run_on = cfg.english && cfg.ascii_on();
    match k.modifiers {
        0 => {
            if flypy_or_pinyin {
                return ch.is_ascii_lowercase()
                    || matches!(ch, ',' | '.' | ';' | '/' | '`')
                    || (!ms && matches!(ch, '[' | ']' | '\\' | '\''));
            }
            if eten && (ch == '5' || ch == '6') {
                return false;
            }
            if ms && MS_PLAIN_PUNCT.contains(&ch) {
                return (ms_zhuyin && full_width) || (eten && (ch == '\'' || ch == '='));
            }
            true
        }
        MOD_SHIFT => {
            if shift_en_run_on && ch.is_ascii_lowercase() {
                return true;
            }
            if ms {
                return ms_zhuyin
                    && full_width
                    && (ch.is_ascii_lowercase() || HALF_PUNCT_SHIFT.iter().any(|(c, _)| *c == ch));
            }
            if let Some(&(_, bit)) = HALF_PUNCT_SHIFT.iter().find(|(c, _)| *c == ch) {
                if (cfg.half_punct_mask >> u32::from(bit)) & 1 == 1
                    || (flypy_or_pinyin && cfg.punct_layout == 3)
                {
                    return true;
                }
            }
            SHIFT_PUNCT.contains(&ch) || (cfg.punct_layout == 1 && ('2'..='8').contains(&ch))
        }
        MOD_CONTROL => {
            if ms {
                MS_CTRL_PUNCT.contains(&ch)
            } else {
                ch == '\\' || (cfg.ctrl_punct && MS_CTRL_PUNCT.contains(&ch))
            }
        }
        m if m == (MOD_CONTROL | MOD_SHIFT) => (ms || cfg.ctrl_punct) && MS_CTRL_SHIFT_PUNCT.contains(&ch),
        _ => false,
    }
}

const fn max_eat_cfg(key_scheme: u8) -> ClientConfig {
    ClientConfig {
        config_gen: 0,
        key_scheme,
        layout: 0,
        punct_layout: 1,
        half_punct_mask: HALF_PUNCT_ALL_MASK,
        english: true,
        shift_toggle: false,
        shift_side: 0,
        cjk_spacing: false,
        prediction: false,
        browser_first_syllable: false,
        abbreviation: false,
        candidate_vertical: true,
        profile_mode: 0,
        diag_log: true,
        rerank_levels_mask: 0,
        learning_status_flags: 0,
        demote_sensitive: true,
        rerank: true,
        loaded_packs_mask: 0,
        app_chat_state: 0,
        update_avail: (0, 0, 0),
        candidate_size: 0,
        ctrl_punct: true,
        space_behavior: 0,
        simplified_output: false,
    }
}

/// `may_eat` with an empty composition and `full_width == false` for a thread that has no connection yet, so no `Welcome` and no config:
/// only a key that NO valid half-width `(key_scheme, layout, punct_layout, half_punct_mask, english, abbreviation, ctrl_punct)` eats is
/// refused without connecting (admits `Shift+Space` and `Shift+A..Z`, refuses plain `Space`).
pub fn may_eat_either(k: Key) -> bool {
    const MAX_0: ClientConfig = max_eat_cfg(0);
    const MAX_1: ClientConfig = max_eat_cfg(1);
    may_eat(&MAX_0, false, false, false, k) || may_eat(&MAX_1, false, false, false, k)
}

/// Pure Unicode full-width form of a printable ASCII character (`core::engine::full_ascii_s1`):
/// Space -> U+3000, `'!'..='~'` -> U+FF01..=U+FF5E.
fn full_ascii_s1(c: char) -> char {
    match c {
        ' ' => '\u{3000}',
        '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

/// Maps a US physical key + raw modifiers in idle English (`!open` or `ascii_mode && !composing`)
/// full-width mode to `(full_width_char, half_width_char)`. Returns `None` for `Ctrl`/`Alt`/`Win`,
/// `Shift+Space`, numeric keypad keys, navigation/function/modifier keys, and unmapped VKs.
/// Returning both characters lets the `SYNC_WRITE` privacy gate downgrade to `half_ch` in password fields (`SEC-01`).
pub fn idle_english_full_width_char(vk: u32, raw_mods: Mods) -> Option<(char, char)> {
    if raw_mods.ctrl || raw_mods.alt || raw_mods.win {
        return None;
    }
    let half = if vk == 0x20 {
        if raw_mods.shift {
            return None;
        }
        ' '
    } else if (0x41..=0x5A).contains(&vk) {
        let ch = if raw_mods.shift ^ raw_mods.caps { vk } else { vk + 0x20 };
        char::from_u32(ch)?
    } else if (0x30..=0x39).contains(&vk) {
        let base = char::from_u32(vk)?;
        if raw_mods.shift { shift_ascii_char(base)? } else { base }
    } else if let Some(&(_, base)) = OEM.iter().find(|(v, _)| *v == vk) {
        if raw_mods.shift { shift_ascii_char(base)? } else { base }
    } else {
        return None;
    };
    Some((full_ascii_s1(half), half))
}

/// Maps an unshifted US keycap character to its Shift character (`0x21..=0x7E`).
fn shift_ascii_char(c: char) -> Option<char> {
    Some(match c {
        'a'..='z' => c.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        ';' => ':',
        '/' => '?',
        '`' => '~',
        '[' => '{',
        '\\' => '|',
        ']' => '}',
        '\'' => '"',
        '=' => '+',
        '-' => '_',
        ',' => '<',
        '.' => '>',
        _ => return None,
    })
}

/// Translates a printable ASCII key (without Ctrl/Alt/Win/Caps) when `ascii_mode && composing && ((layout == 0 && !abbreviation) || layout == 2)`
/// into `Key { kind: KIND_CHAR, ch: shifted_ascii, modifiers: 0 }` (matching `core/src/engine.rs:4989` and `shanjie.h:411`).
/// Non-char keys and keys with Ctrl or Caps Lock pass through untouched.
pub fn translate_ascii_composing(k: Key) -> Key {
    if k.kind != KIND_CHAR {
        return k;
    }
    if k.modifiers == 0 && (0x21..=0x7E).contains(&k.ch) {
        return k;
    }
    if k.modifiers == MOD_SHIFT {
        if let Some(shifted) = char::from_u32(k.ch).and_then(shift_ascii_char) {
            return Key { kind: KIND_CHAR, ch: u32::from(shifted), modifiers: 0 };
        }
    }
    k
}

/// Maps a US physical key + modifiers to the printable ASCII character it produces when
/// passed through to an app (Rule 21 / `composing_before && !out.handled` while `OnTestKeyDown`
/// already claimed the key, docs/spec/windows-tip.md §3.6/§3.7).
pub fn passthrough_ascii(vk: u32, m: Mods) -> Option<char> {
    if m.ctrl || m.alt || m.win {
        return None;
    }
    if (0x41..=0x5A).contains(&vk) {
        let ch = if m.shift ^ m.caps { vk } else { vk + 0x20 };
        return char::from_u32(ch);
    }
    if (0x30..=0x39).contains(&vk) {
        let base = char::from_u32(vk)?;
        return if m.shift { shift_ascii_char(base) } else { Some(base) };
    }
    if let Some(&(_, base)) = OEM.iter().find(|(v, _)| *v == vk) {
        return if m.shift { shift_ascii_char(base) } else { Some(base) };
    }
    if let Some(&(_, c)) = KEYPAD.iter().find(|(v, _)| *v == vk) {
        return if m.shift { None } else { Some(c) };
    }
    if vk == 0x20 {
        return Some(' ');
    }
    None
}

/// Caps Lock on, key scheme 1 (the Windows default), Chinese mode (`!effective_ascii`), without Ctrl: clears `caps` so
/// plain Zhuyin keys compose and un-claimed keys (such as `Shift+` symbols and `Space`) pass through to Windows as with
/// Caps off. Every other case (scheme 0/2 or `None`, English mode, or Ctrl) returns `raw` untouched so `may_eat` keeps
/// refusing `MOD_CAPS` (rule 1).
/// `Shift+` a letter (`vk` 0x41..=0x5A) ALWAYS keeps `caps = true` (both idle and composing, across all layouts):
/// - idle: `may_eat` returns `false`, so rule 1 passes it through and Windows types the lowercase letter;
/// - composing under `scheme == 1 && layout <= 1`: `may_eat` returns `true` and core rule 2n / full-width Shift+letter emits lowercase;
/// - composing under `scheme == 1 && layout ∈ {2, 3}` (or `scheme == 0`): `may_eat` returns `false` (`PassKeepKind`).
pub fn route_caps(vk: u32, raw: Mods, scheme: Option<u8>, effective_ascii: bool, _idle: bool) -> Mods {
    let shift_letter = raw.shift && (0x41..=0x5A).contains(&vk);
    if raw.caps && scheme == Some(1) && !effective_ascii && !raw.ctrl && !shift_letter {
        Mods { caps: false, ..raw }
    } else {
        raw
    }
}

/// Returns `true` for typing keys (printable ASCII letters/digits/symbols without Ctrl/Alt/Win/Caps,
/// or Space without Ctrl/Alt/Win) used by `IdleModeHintTracker` (docs/spec/keys-and-composition.md §9.4).
pub fn is_typing_key(vk: u32, m: Mods) -> bool {
    if m.ctrl || m.alt || m.win {
        return false;
    }
    if vk == 0x20 {
        return true;
    }
    !m.caps && passthrough_ascii(vk, m).is_some()
}

/// `cand.rs`.
const MAX_VISIBLE_ROWS: usize = 9;

/// Clamps UI feature flags to safe single-column defaults when `Welcome.build_hash != proto::BUILD_HASH`,
/// preserving `key_scheme`, `layout`, and `config_gen` so basic composition continues cleanly.
pub(crate) fn sanitize_mismatched_config(mut cfg: ClientConfig) -> ClientConfig {
    cfg.candidate_vertical = true;
    cfg.prediction = false;
    cfg.english = false;
    cfg.shift_toggle = false;
    cfg.shift_side = 0;
    cfg.browser_first_syllable = false;
    cfg.abbreviation = false;
    cfg.cjk_spacing = false;
    // PROTO 6 fields degraded safely on build_hash mismatch (WIN-W12).
    cfg.loaded_packs_mask = 0;
    cfg.app_chat_state = shanjie_win_proto::APP_CHAT_HIDDEN;
    cfg.update_avail = (0, 0, 0);
    // PROTO 11 field degraded safely to standard size (WIN-CAND-SIZE).
    cfg.candidate_size = 0;
    // PROTO 15 fields degraded safely on build_hash mismatch (WIN-PARITY-1).
    cfg.ctrl_punct = false;
    cfg.space_behavior = 0;
    // PROTO 16 field degraded safely on build_hash mismatch (WIN-PARITY-2).
    cfg.simplified_output = false;
    cfg
}

/// Returns whether a polled `Out` snapshot is valid for `layout`:
/// `proto::snapshot_ok(out)` must hold, and an open top-of-page candidate bar
/// (`candidate_selected >= 0`) is allowed only for Flypy (`layout == 2`) and Pinyin (`layout == 3`).
pub(crate) fn poll_snapshot_allowed(layout: u8, out: &Out) -> bool {
    snapshot_ok(out) && (out.candidate_selected < 0 || matches!(layout, 2 | 3))
}

/// Degrades an `Out` from a mismatched host build into safe single-column vertical form
/// satisfying `proto::out_ok`: clears closed/empty/passive-prediction candidate states
/// uniformly, caps open candidate windows at `MAX_VISIBLE_ROWS` (9) single-column
/// vertical rows (`candidate_vertical = 1`, `candidate_columns = 0`), clamps
/// `candidate_selected` into `0..(candidates.len() as i32)`, keeps `candidate_first` /
/// `candidate_total` consistent with `proto::out_ok`, and clears newer UI metadata
/// (`pred_pending`, `english_run_utf16_*`, `active_span_utf16_*`, `unfinished_span_utf16_*`),
/// while intentionally preserving `out.full_width` (`SEC-05`).
pub(crate) fn sanitize_mismatched_out(out: &mut Out) {
    out.pred_pending = false;
    out.english_run_utf16_start = 0;
    out.english_run_utf16_len = 0;
    out.active_span_utf16_start = 0;
    out.active_span_utf16_len = 0;
    out.unfinished_span_utf16_start = 0;
    out.unfinished_span_utf16_len = 0;
    if out.candidate_selected < 0 || out.candidates.is_empty() || out.preedit.is_empty() {
        out.candidates.clear();
        out.candidate_selected = -1;
        out.candidate_first = 0;
        out.candidate_total = 0;
        out.candidate_vertical = 0;
        out.candidate_columns = 0;
    } else {
        out.candidate_vertical = 1;
        out.candidate_columns = 0;
        out.candidates.truncate(MAX_VISIBLE_ROWS);
        let max_sel = (out.candidates.len() - 1) as i32;
        out.candidate_selected = out.candidate_selected.clamp(0, max_sel);
        let len = out.candidates.len() as u32;
        out.candidate_first = out.candidate_first.min(u32::MAX - len);
        out.candidate_total = out.candidate_total.max(out.candidate_first + len);
    }
}

/// Returns the printable ASCII character to insert directly when `OnTestKeyDown` already claimed
/// the key (`composing_before == true`) and the core returned without handling the key itself
/// (`!out.handled && out.preedit.is_empty() && out.candidate_selected < 0`, e.g. Rule 21), so
/// IMM32/CUAS hosts do not swallow `VK_PROCESSKEY`.
pub(crate) fn passthrough_commit_char(composing_before: bool, out: &Out, vk: u32, mods: Mods) -> Option<char> {
    if composing_before && !out.core_error && !out.handled && out.preedit.is_empty() && out.candidate_selected < 0 {
        passthrough_ascii(vk, mods)
    } else {
        None
    }
}
