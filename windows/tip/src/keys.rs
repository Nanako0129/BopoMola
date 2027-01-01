//! Virtual key to `ShanjieKey` and the `OnTestKeyDown` predicate (docs/spec/windows-tip.md §3.6).
//! Pure functions: no TSF, so the unit tests need no host (and the module is built on every platform). `Key` holds a typed character, so no `Debug` (R2).
#![cfg_attr(not(windows), allow(dead_code))]

pub const KIND_CHAR: u32 = 1;
pub const KIND_SPACE: u32 = 2;
pub const KIND_BACKSPACE: u32 = 4;
pub const KIND_ESC: u32 = 6;
pub const KIND_KEYPAD: u32 = 16;

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_CAPS: u32 = 16;

/// The `ShanjieKey` the host gets (docs/spec/windows-tip.md §5.3).
pub use shanjie_win_proto::Key;
use shanjie_win_proto::settings::HALF_PUNCT_ALL_MASK;
use shanjie_win_proto::ClientConfig;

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
    (0x08, KIND_BACKSPACE), // VK_BACK
    (0x2E, 5),  // VK_DELETE
    (0x1B, KIND_ESC), // VK_ESCAPE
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

/// A `Ctrl` chord that must not overtake the keys in flight (docs/spec/windows-tip.md §3.6): on every key with a function of its own, also those `map_key` has
/// no name for, whatever Caps Lock says. Not the modifiers themselves, not `Ctrl+Alt` (AltGr), not the system's `Ctrl+Space`.
pub fn waits_as_ctrl_chord(vk: u32, mods: Mods) -> bool {
    // Clear, Page Up and Page Down, Insert, the menu key, the numeric keypad, F1 to F24, and the two OEM keys of other keyboards.
    let unnamed = matches!(vk, 0x0C | 0x21 | 0x22 | 0x2D | 0x5D | 0x60..=0x6F | 0x70..=0x87 | 0xDF | 0xE2);
    mods.ctrl && !mods.alt && !mods.win && !is_ctrl_space(vk, mods) && (unnamed || map_key(vk, mods, false).is_some())
}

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
    PrevPage,
    NextPage,
    /// `` ` ``: keep the keypad open after a symbol typed with a key, or stop doing so.
    Pin,
    /// A character key: the slot of the page it types (`shanjie_win_proto::symbols::KEYPAD_ROWS`).
    Slot(usize),
    Enter,
    Escape,
}

/// The virtual keys of `shanjie_win_proto::symbols::KEYPAD_ROWS`, in its order (US key caps, the ones the shipped layouts name).
const KEYPAD_SLOT_VKS: [u32; shanjie_win_proto::symbols::KEYPAD_SLOTS] = [
    0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x30, 0xBD, 0xBB, // 1-0 - =
    0x51, 0x57, 0x45, 0x52, 0x54, 0x59, 0x55, 0x49, 0x4F, 0x50, 0xDB, 0xDD, 0xDC, // Q-P [ ] \
    0x41, 0x53, 0x44, 0x46, 0x47, 0x48, 0x4A, 0x4B, 0x4C, 0xBA, 0xDE, // A-L ; '
    0x5A, 0x58, 0x43, 0x56, 0x42, 0x4E, 0x4D, VK_OEM_COMMA, 0xBE, 0xBF, // Z-M , . /
];
/// `VK_OEM_3`: the `` ` `` key.
const VK_BACKQUOTE: u32 = 0xC0;

const fn keypad_slot(vk: u32) -> Option<usize> {
    let mut i = 0;
    while i < KEYPAD_SLOT_VKS.len() {
        if KEYPAD_SLOT_VKS[i] == vk {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Matches the keys the open floating punctuation keypad takes (`WIN-PUNCT-KEYPAD-1` §2.4, `[F3]`):
/// strictly requires `!mods.ctrl && !mods.alt && !mods.win`, and allows `mods.shift` ONLY on `Tab`
/// (`Shift+Tab` = previous category) and on the character keys, which type the same symbol with and without it.
/// `Shift+Space` is the full-width shortcut and is not the keypad's. Never matches `Alt+Tab`, `Ctrl+Tab`, `Ctrl+Enter`, `Win+Left`, `Shift+Enter`, etc.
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
        0x21 if !mods.shift => Some(KeypadNavKey::PrevPage),
        0x22 | 0x20 if !mods.shift => Some(KeypadNavKey::NextPage),
        VK_BACKQUOTE => Some(KeypadNavKey::Pin),
        _ => match keypad_slot(vk) {
            Some(i) => Some(KeypadNavKey::Slot(i)),
            None => None,
        },
    }
}

/// True iff `(vk, mods)` is `Ctrl+A` (select all: `Shift`, `Alt`, and `Win` must be clear;
/// `Caps Lock` is ignored so `Caps+Ctrl+A` still triggers select-all).
pub const fn is_ctrl_a(vk: u32, mods: Mods) -> bool {
    vk == 0x41 && mods.ctrl && !mods.shift && !mods.alt && !mods.win
}

/// A `Ctrl` chord that `OnTestKeyDown` settles the composition for instead of sending it to the core (docs/spec/windows-tip.md §3.6, §3.8).
/// The core lets every one of them through (rule 1), and an app that acts on one while our composition is still open puts the result in the wrong place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditChord {
    /// `Ctrl+A`.
    SelectAll,
    /// `Ctrl+C`, `Ctrl+X`, `Ctrl+V`: the text goes in first, then the app gets the key.
    Clipboard,
    /// `Ctrl+Z`: the composition is cleared and the app does not get the key, as Microsoft Bopomofo does it.
    Undo,
}

/// The `EditChord` of `(vk, mods)`: `Shift`, `Alt` and `Win` must be clear, `Caps Lock` is ignored.
pub const fn edit_chord(vk: u32, mods: Mods) -> Option<EditChord> {
    if !mods.ctrl || mods.shift || mods.alt || mods.win {
        return None;
    }
    match vk {
        0x41 => Some(EditChord::SelectAll),
        0x43 | 0x56 | 0x58 => Some(EditChord::Clipboard),
        0x5A => Some(EditChord::Undo),
        _ => None,
    }
}

/// True iff `(vk, mods)` is the system's `Ctrl+Space` keyboard switch (`Shift`, `Alt` and `Win` clear).
pub const fn is_ctrl_space(vk: u32, mods: Mods) -> bool {
    vk == 0x20 && mods.ctrl && !mods.shift && !mods.alt && !mods.win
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

/// Virtual keys corresponding to `MS_CTRL_PUNCT` (`!shift`) and `MS_CTRL_SHIFT_PUNCT` (`shift`) under US physical mapping.
const fn is_ms_ctrl_punct_vk(vk: u32, shift: bool) -> bool {
    if shift {
        // 1, /, ;, [, ] -> `！`, `？`, `：`, `｛`, `｝`
        matches!(vk, 0x31 | 0xBF | 0xBA | 0xDB | 0xDD)
    } else {
        // ,, ., ;, ', [, ] -> `，`, `。`, `；`, `、`, `【`, `】`
        matches!(vk, 0xBC | 0xBE | 0xBA | 0xDE | 0xDB | 0xDD)
    }
}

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
/// the core never enables `ms_caps_shift_letter`, so any key carrying `MOD_CAPS` passes through under Rule 1, and the `Ctrl` marks (rule 1m) are off.
pub fn may_eat_in_mode(cfg: &ClientConfig, composing: bool, window: bool, full_width: bool, ascii_mode: bool, k: Key) -> bool {
    if ascii_mode && k.modifiers & MOD_CAPS != 0 {
        return false;
    }
    if ascii_mode && composing && k.kind != KIND_KEYPAD && k.modifiers & MOD_CONTROL != 0 {
        return ctrl_key_eaten(cfg, true, k);
    }
    may_eat(cfg, composing, window, full_width, k)
}

/// Which key scheme the core goes by in the candidate window on the screen. It keeps a window to the one it was opened under, whatever the settings say
/// meanwhile (`Cands::ms`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowScheme {
    /// `scheme`, as the settings with the number `config_gen` had it.
    Known { scheme: u8, config_gen: u64 },
    /// The answers do not tell.
    Unknown,
}

/// The `WindowScheme` after one more answer (`out`), with the settings `cfg` that are known by then. `latched`: what this said after the answer before; to be
/// dropped as well when the window goes without an answer. None: no window, or the upright prediction row, which goes by the settings of now.
///
/// `cfg` may be older than the answer: the settings are not asked for while keys are in flight. Then the scheme that the window was opened under is not known.
/// An upright window of the Zhuyin layouts keeps what it has until it closes. The others may have been made anew under any settings there were since: in double
/// and Hanyu Pinyin that happens with every key that changes the text, and a prediction row that lies flat looks like a window.
pub fn window_scheme(latched: Option<WindowScheme>, out: &shanjie_win_proto::Out, cfg: Option<ClientConfig>) -> Option<WindowScheme> {
    if out.candidate_selected < 0 || out.candidate_vertical == 2 {
        return None;
    }
    let now = match cfg {
        Some(c) if c.config_gen == out.config_gen => WindowScheme::Known { scheme: c.key_scheme, config_gen: c.config_gen },
        _ => WindowScheme::Unknown,
    };
    let keeps = out.candidate_vertical == 1 && cfg.is_some_and(|c| c.layout <= 1);
    Some(match latched {
        Some(before) if !keeps && before != now => WindowScheme::Unknown,
        Some(before) => before,
        None => now,
    })
}

/// [`may_eat_in_mode`] with a candidate window open that was opened under `window_scheme`. Where that is not known, a key counts that the core takes under
/// either scheme, because one that is let go although the core wants it is lost in every app, and one that is claimed for nothing only in an IMM32 app. (Key
/// scheme 2, which the Windows settings do not have, takes no Ctrl key that neither 0 nor 1 takes.)
///
/// Without a composition the window is the symbol menu or the entered row behind a commit, and the core goes by the settings of now. The symbol menu does that for
/// Caps+Shift+letter inside a composition too, where a candidate window goes by its own scheme, and the two look the same: both count for a key without Ctrl.
#[allow(clippy::too_many_arguments)]
pub fn may_eat_under_window(cfg: &ClientConfig, window_scheme: Option<WindowScheme>, page_keys_open: bool, composing: bool, window: bool, full_width: bool, ascii_mode: bool, k: Key) -> bool {
    let under = |key_scheme| may_eat_in_mode(&ClientConfig { key_scheme, ..*cfg }, composing, window, full_width, ascii_mode, k);
    match window_scheme.filter(|_| window && composing) {
        None => under(cfg.key_scheme),
        // `page_keys_open`: an upright window.
        Some(WindowScheme::Known { scheme, config_gen }) if config_gen == cfg.config_gen || (page_keys_open && cfg.layout <= 1) => {
            under(scheme) || (k.modifiers & MOD_CONTROL == 0 && under(cfg.key_scheme))
        }
        Some(_) => under(0) || under(1),
    }
}

/// Which keys with `MOD_CONTROL` (without `MOD_CAPS`, not of the numeric keypad) the core takes: its exceptions to rule 1. None in English. They follow the settings,
/// and apart from them every such key is the app's, composing or not. The symbol menu is not looked at here (`may_eat`).
fn ctrl_key_eaten(cfg: &ClientConfig, ascii_mode: bool, k: Key) -> bool {
    let (KIND_CHAR, Some(ch)) = (k.kind, char::from_u32(k.ch)) else {
        return false;
    };
    let ms = cfg.key_scheme == 1;
    let marks = !ascii_mode && (cfg.ctrl_punct_mode == 1 || (ms && cfg.ctrl_punct_mode == 0));
    match k.modifiers {
        MOD_CONTROL => (!ms && !ascii_mode && ch == '\\') || (marks && MS_CTRL_PUNCT.contains(&ch)),
        m if m == (MOD_CONTROL | MOD_SHIFT) => marks && MS_CTRL_SHIFT_PUNCT.contains(&ch),
        _ => false,
    }
}

/// `OnTestKeyDown` does not advance the engine, so it can only say "may eat" (Chinese mode, `ascii_mode == false`;
/// call [`may_eat_in_mode`] when `ascii_mode` may be true). Any key with `MOD_CAPS` is refused EXCEPT
/// `key_scheme == 1 && layout <= 1 && (composing || window) && Caps+Shift+letter` (which routes to core rule 2n / full-width
/// Shift+letter to emit lower-case); any `KIND_KEYPAD` key with `MOD_CONTROL` is ALWAYS refused. Otherwise, with a composition
/// or a candidate window open every mapped key without `MOD_CONTROL` may be eaten, whatever the config; one with `MOD_CONTROL` only when the core takes it
/// (`ctrl_key_eaten`), because an IMM32 host loses a key that is claimed here and let go in `OnKeyDown`. A window without a composition is the symbol menu,
/// which takes them all. The same menu opened inside a composition cannot be told from a candidate window here: there such a key goes to the app, and
/// the menu stays.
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
///   - `key_scheme == 1`: all 21 `HALF_PUNCT_SHIFT` keys are eaten iff `cfg.layout <= 1 && full_width` (otherwise pass through); with
///     `cfg.shift_punct == 1` on the Zhuyin layouts and `!full_width` the keys with a mark in the `key_scheme == 0` row below are (docs/spec/keys-and-composition.md §4.1.5);
///   - `key_scheme == 0`: `half_punct_mask`, `SHIFT_PUNCT`, McBopomofo `'2'..='8'`, or Flypy/Pinyin `punct_layout == 3`;
/// - `MOD_CONTROL`: `\` in scheme 0, and 6 `MS_CTRL_PUNCT` when the Ctrl marks are on: `cfg.ctrl_punct_mode` 1, or 0 in scheme 1 (`cfg.ctrl_punct`
///   is for older DLLs only);
/// - `MOD_CONTROL | MOD_SHIFT`: 5 `MS_CTRL_SHIFT_PUNCT` when they are on.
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
        return k.modifiers & MOD_CONTROL == 0 || !composing || ctrl_key_eaten(cfg, false, k);
    }
    if k.modifiers & MOD_CONTROL != 0 {
        return ctrl_key_eaten(cfg, false, k);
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
            if ms && (full_width || !ms_zhuyin || cfg.shift_punct == 0) {
                return ms_zhuyin
                    && full_width
                    && (ch.is_ascii_lowercase() || HALF_PUNCT_SHIFT.iter().any(|(c, _)| *c == ch));
            }
            // Under key scheme 1 the half-width set only changes the width of a mark the layout has: a key without one stays that scheme's own, not taken here.
            if let Some(&(_, bit)) = HALF_PUNCT_SHIFT.iter().find(|(c, _)| *c == ch && !ms) {
                if (cfg.half_punct_mask >> u32::from(bit)) & 1 == 1
                    || (flypy_or_pinyin && cfg.punct_layout == 3)
                {
                    return true;
                }
            }
            SHIFT_PUNCT.contains(&ch) || (cfg.punct_layout == 1 && ('2'..='8').contains(&ch))
        }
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
        shift_punct: 1,
        ctrl_punct_mode: 1,
    }
}

/// `may_eat` with an empty composition and `full_width == false` for a thread that has no connection yet, so no `Welcome` and no config:
/// only a key that NO valid half-width `(key_scheme, layout, punct_layout, half_punct_mask, english, abbreviation, shift_punct, ctrl_punct_mode)` eats is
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

/// Caps Lock on, key scheme 1 (the Windows default), Chinese mode (`!effective_ascii`):
/// - without Ctrl (except `Shift+` letter): clears `caps` so plain Zhuyin keys compose and un-claimed keys
///   (such as `Shift+` symbols and `Space`) pass through to Windows as with Caps off;
/// - with Ctrl (without Alt/Win) on the 11 Microsoft Bopomofo Ctrl/Ctrl+Shift punctuation VKs (`is_ms_ctrl_punct_vk`):
///   clears `caps` so `Ctrl+,`, `Ctrl+.`, `Ctrl+Shift+1`, etc. output full-width Chinese punctuation as on Win11
///   Microsoft Bopomofo (issue #677), while still obeying `ctrl_punct_mode` downstream in `may_eat` and core.
/// Every other case (scheme 0/2 or `None`, English mode, or non-punctuation Ctrl shortcuts such as `Ctrl+C/V/A/Z`)
/// returns `raw` untouched so `may_eat` keeps refusing `MOD_CAPS` (rule 1).
/// `Shift+` a letter (`vk` 0x41..=0x5A) ALWAYS keeps `caps = true` (both idle and composing, across all layouts):
/// - idle: `may_eat` returns `false`, so rule 1 passes it through and Windows types the lowercase letter;
/// - composing under `scheme == 1 && layout <= 1`: `may_eat` returns `true` and core rule 2n / full-width Shift+letter emits lowercase;
/// - composing under `scheme == 1 && layout ∈ {2, 3}` (or `scheme == 0`): `may_eat` returns `false` (`PassKeepKind`).
///
/// English mode with a composition open (`effective_ascii && !idle`), every scheme: the letter that Caps Lock makes goes into the composition like any other,
/// so Caps is turned into the Shift state of that letter and cleared. Left to the app it would be typed in front of the text that is still composed.
pub fn route_caps(vk: u32, raw: Mods, scheme: Option<u8>, effective_ascii: bool, idle: bool) -> Mods {
    if raw.caps && effective_ascii && !idle && !raw.ctrl && !raw.alt && !raw.win {
        return Mods { caps: false, shift: raw.shift ^ (0x41..=0x5A).contains(&vk), ..raw };
    }
    let shift_letter = raw.shift && (0x41..=0x5A).contains(&vk);
    let ctrl_punct = raw.ctrl && !raw.alt && !raw.win && is_ms_ctrl_punct_vk(vk, raw.shift);
    if raw.caps && scheme == Some(1) && !effective_ascii && ((!raw.ctrl && !shift_letter) || ctrl_punct) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> Mods {
        Mods::default()
    }
    fn key(vk: u32, m: Mods) -> Key {
        map_key(vk, m, false).expect("mapped")
    }

    #[test]
    fn special_keys_map_to_their_kind() {
        let want = [(0x20, 2), (0x0D, 3), (0x08, 4), (0x2E, 5), (0x1B, 6), (0x25, 7), (0x27, 8), (0x26, 9), (0x28, 10), (0x24, 11), (0x23, 12), (0x09, 13)];
        for (vk, kind) in want {
            let k = key(vk, plain());
            assert!(k.kind == kind && k.ch == 0 && k.modifiers == 0, "vk {vk:#x}");
        }
    }

    #[test]
    fn unlisted_keys_are_not_sent() {
        for window in [false, true] {
            for vk in [0x10, 0x11, 0x12, 0x14, 0x70, 0x71, 0x90, 0xE5, 0x00] {
                assert!(map_key(vk, plain(), window).is_none(), "vk {vk:#x}");
            }
        }
    }

    #[test]
    fn keypad_keys_map_to_kind_keypad_and_pass_through_when_empty() {
        let cfg = ClientConfig::default();
        for &(vk, expected) in &KEYPAD {
            let k = map_key(vk, plain(), false).expect("keypad mapped");
            assert!(k.kind == KIND_KEYPAD && k.ch == expected as u32 && k.modifiers == 0, "vk {vk:#x}");
            assert!(!may_eat(&cfg, false, false, false, k), "empty keypad passes through: vk {vk:#x}");
            assert!(may_eat(&cfg, true, false, false, k), "composing keypad may be eaten: vk {vk:#x}");
            assert!(may_eat(&cfg, false, true, false, k), "window keypad may be eaten: vk {vk:#x}");
            let shifted = map_key(vk, Mods { shift: true, ..plain() }, false).expect("shifted keypad");
            assert!(shifted.kind == KIND_KEYPAD && shifted.modifiers == MOD_SHIFT);
            assert!(!may_eat(&cfg, false, false, false, shifted), "empty shifted keypad passes through: vk {vk:#x}");
            assert!(may_eat(&cfg, true, false, false, shifted), "composing shifted keypad may be eaten: vk {vk:#x}");
            assert!(may_eat(&cfg, false, true, false, shifted), "window shifted keypad may be eaten: vk {vk:#x}");
            for m in [Mods { ctrl: true, ..plain() }, Mods { ctrl: true, shift: true, ..plain() }] {
                let ctrl_k = map_key(vk, m, false).expect("ctrl keypad mapped");
                assert!(ctrl_k.kind == KIND_KEYPAD && ctrl_k.modifiers & MOD_CONTROL != 0);
                assert!(!may_eat(&cfg, false, false, false, ctrl_k), "empty ctrl keypad passes through: vk {vk:#x}");
                assert!(!may_eat(&cfg, true, false, false, ctrl_k), "composing ctrl keypad passes through: vk {vk:#x}");
                assert!(!may_eat(&cfg, false, true, false, ctrl_k), "window ctrl keypad passes through: vk {vk:#x}");
            }
            assert!(map_key(vk, Mods { alt: true, ..plain() }, false).is_none());
            assert!(map_key(vk, Mods { win: true, ..plain() }, false).is_none());
        }
    }

    #[test]
    fn page_keys_map_only_with_a_window_open_and_no_modifier() {
        // Window closed: not mapped, so OnTestKeyDown answers FALSE for them even with a composition open.
        for vk in [0x21, 0x22] {
            assert!(map_key(vk, plain(), false).is_none(), "vk {vk:#x} without a window");
        }
        // Window open: kinds 14 and 15, no character.
        let up = map_key(0x21, plain(), true).expect("Page Up");
        let down = map_key(0x22, plain(), true).expect("Page Down");
        assert!(up.kind == 14 && up.ch == 0 && up.modifiers == 0);
        assert!(down.kind == 15 && down.ch == 0 && down.modifiers == 0);
        // Any modifier: not sent (the core would not handle it, shanjie.h), including Caps Lock.
        for vk in [0x21, 0x22] {
            for m in [Mods { shift: true, ..plain() }, Mods { ctrl: true, ..plain() }, Mods { caps: true, ..plain() }, Mods { alt: true, ..plain() }, Mods { win: true, ..plain() }] {
                assert!(map_key(vk, m, true).is_none(), "vk {vk:#x} with a modifier");
            }
        }
        // The window changes nothing else.
        for vk in [0x20, 0x0D, 0x28, 0x31, 0x41] {
            assert!(map_key(vk, plain(), true) == map_key(vk, plain(), false), "vk {vk:#x}");
        }
    }

    #[test]
    fn character_keys_carry_the_unshifted_keycap() {
        for (i, c) in ('0'..='9').enumerate() {
            let k = key(0x30 + i as u32, plain());
            assert!(k.kind == KIND_CHAR && k.ch == c as u32, "digit {c}");
        }
        for (i, c) in ('a'..='z').enumerate() {
            let k = key(0x41 + i as u32, plain());
            assert!(k.kind == KIND_CHAR && k.ch == c as u32, "letter {c}");
        }
        let oem = [(0xBA, ';'), (0xBB, '='), (0xBC, ','), (0xBD, '-'), (0xBE, '.'), (0xBF, '/'), (0xC0, '`'), (0xDB, '['), (0xDC, '\\'), (0xDD, ']'), (0xDE, '\'')];
        for (vk, c) in oem {
            let k = key(vk, plain());
            assert!(k.kind == KIND_CHAR && k.ch == c as u32, "oem {c}");
        }
        // Shift does not change the character, only bit0.
        let k = key(0xBA, Mods { shift: true, ..plain() });
        assert!(k.ch == ';' as u32 && k.modifiers == MOD_SHIFT);
    }

    #[test]
    fn modifier_bits() {
        let k = key(0x41, Mods { shift: true, ctrl: true, caps: true, ..plain() });
        assert!(k.modifiers == MOD_SHIFT | MOD_CONTROL | MOD_CAPS);
        assert!(key(0x41, Mods { ctrl: true, ..plain() }).modifiers == 2);
        assert!(key(0x41, Mods { caps: true, ..plain() }).modifiers == 16);
    }

    #[test]
    fn alt_and_win_keys_are_not_converted() {
        for vk in [0x41, 0x20, 0x0D, 0x30, 0xBA] {
            assert!(map_key(vk, Mods { alt: true, ..plain() }, false).is_none());
            assert!(map_key(vk, Mods { win: true, ..plain() }, false).is_none());
            assert!(map_key(vk, Mods { alt: true, ctrl: true, ..plain() }, false).is_none(), "AltGr");
        }
    }

    fn cfg(key_scheme: u8) -> ClientConfig {
        ClientConfig { key_scheme, ..ClientConfig::default() }
    }

    #[test]
    fn on_test_key_down_with_an_empty_composition() {
        let c0 = ClientConfig { english: false, ..cfg(0) };
        let c1 = ClientConfig { english: false, ..cfg(1) };
        let c0_en = cfg(0);
        let c1_en = cfg(1);
        // Plain character keys (Zhuyin, tone, punctuation) and the §8.1 Shift punctuation may be eaten.
        assert!(may_eat(&c0, false, false, false, key(0x41, plain())));
        assert!(may_eat(&c0, false, false, false, key(0x31, plain())));
        assert!(may_eat(&c0, false, false, false, key(0xBC, plain())));
        for vk in [0xBC, 0xBE, 0xBF, 0x31, 0xBA, 0xDC, 0xBB, 0xDB, 0xDD, 0x39, 0x30, 0xC0, 0xDE] {
            assert!(may_eat(&c0, false, false, false, key(vk, Mods { shift: true, ..plain() })), "Shift+vk {vk:#x}");
        }
        // What the core passes with an empty composition when english_shadow is off goes to the app:
        // Space, Shift+letter, Shift+2..8, Shift+-, and any key with Caps Lock on.
        assert!(!may_eat(&c0, false, false, false, key(0x20, plain())));
        assert!(!may_eat(&c0, false, false, false, key(0x41, Mods { shift: true, ..plain() })));
        assert!(!may_eat(&c0, false, false, false, key(0x32, Mods { shift: true, ..plain() })));
        assert!(!may_eat(&c0, false, false, false, key(0xBD, Mods { shift: true, ..plain() })));
        assert!(!may_eat(&c0, false, false, false, key(0x41, Mods { caps: true, ..plain() })));
        assert!(!may_eat(&c0, false, false, false, key(0x31, Mods { caps: true, ..plain() })));
        // When shift_en_run_on is enabled (English=1 with (Layout=0, Abbreviation=0) or Layout=2), Shift+A..Z is eaten in S0/S1.
        let c_abbr = ClientConfig { abbreviation: true, ..c0_en };
        let c_eten = ClientConfig { layout: 1, ..c0_en };
        let c0_flypy = ClientConfig { layout: 2, ..c0_en };
        let c1_flypy = ClientConfig { key_scheme: 1, layout: 2, abbreviation: true, ..c0_en };
        let c_flypy_off = ClientConfig { english: false, ..c0_flypy };
        let c_pinyin = ClientConfig { layout: 3, ..c0_en };
        for vk in 0x41..=0x5A {
            let k = key(vk, Mods { shift: true, ..plain() });
            assert!(may_eat(&c0_en, false, false, false, k), "S0 Shift+vk {vk:#x}");
            assert!(may_eat(&c1_en, false, false, false, k), "S1 Shift+vk {vk:#x}");
            assert!(may_eat(&c0_flypy, false, false, false, k), "Flypy S0 Shift+vk {vk:#x}");
            assert!(may_eat(&c1_flypy, false, false, false, k), "Flypy S1 Shift+vk {vk:#x}");
            assert!(!may_eat(&c0, false, false, false, k), "shadow off S0 Shift+vk {vk:#x}");
            assert!(!may_eat(&c1, false, false, false, k), "shadow off S1 Shift+vk {vk:#x}");
            assert!(!may_eat(&c_flypy_off, false, false, false, k), "Flypy english off Shift+vk {vk:#x}");
            assert!(!may_eat(&c_abbr, false, false, false, k), "abbr on Shift+vk {vk:#x}");
            assert!(!may_eat(&c_eten, false, false, false, k), "eten on Shift+vk {vk:#x}");
            assert!(!may_eat(&c_pinyin, false, false, false, k), "pinyin on Shift+vk {vk:#x}");
        }
        // Everything else goes to the app.
        for vk in [0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x27, 0x26, 0x28, 0x24, 0x23, 0x09] {
            assert!(!may_eat(&c0, false, false, false, key(vk, plain())), "vk {vk:#x}");
        }
        // Ctrl+letter goes to the app; Ctrl+\ may be eaten; Ctrl+Shift+\ may not.
        assert!(!may_eat(&c0, false, false, false, key(0x41, Mods { ctrl: true, ..plain() })));
        assert!(!may_eat(&c0, false, false, false, key(0x20, Mods { ctrl: true, ..plain() })));
        assert!(may_eat(&c0, false, false, false, key(0xDC, Mods { ctrl: true, ..plain() })));
        assert!(!may_eat(&c0, false, false, false, key(0xDC, Mods { ctrl: true, shift: true, ..plain() })));
    }

    #[test]
    fn on_test_key_down_with_a_composition() {
        let c0 = cfg(0);
        for vk in [0x41, 0x31, 0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x27, 0x26, 0x28, 0x24, 0x23, 0x09, 0xBC] {
            assert!(may_eat(&c0, true, false, false, key(vk, plain())), "vk {vk:#x}");
        }
        // Ctrl chords are the app's here too, as the core has it (rule 1), but for its own marks. (`ctrl_chords_with_something_composed_match_the_core` in the host has them all.)
        for (composing, window) in [(true, false), (true, true)] {
            for vk in [0x41, 0x56, 0x5A, 0x31, 0x0D, 0x08, 0x25, 0x20] {
                assert!(!may_eat(&c0, composing, window, false, key(vk, Mods { ctrl: true, ..plain() })), "Ctrl+vk {vk:#x}");
            }
            assert!(may_eat(&c0, composing, window, false, key(0xDC, Mods { ctrl: true, ..plain() })), "Ctrl+\\");
        }
        assert!(may_eat(&c0, false, true, false, key(0x41, Mods { ctrl: true, ..plain() })), "the symbol menu takes them");
    }

    #[test]
    fn edit_chords_are_ctrl_alone() {
        let ctrl = Mods { ctrl: true, ..plain() };
        for caps in [false, true] {
            let m = Mods { caps, ..ctrl };
            assert_eq!(edit_chord(0x41, m), Some(EditChord::SelectAll));
            for vk in [0x43, 0x56, 0x58] {
                assert_eq!(edit_chord(vk, m), Some(EditChord::Clipboard), "vk {vk:#x}");
            }
            assert_eq!(edit_chord(0x5A, m), Some(EditChord::Undo));
            assert_eq!(edit_chord(0x59, m), None);
        }
        for vk in [0x41, 0x43, 0x56, 0x58, 0x5A] {
            for m in [plain(), Mods { shift: true, ..ctrl }, Mods { alt: true, ..ctrl }, Mods { win: true, ..ctrl }] {
                assert_eq!(edit_chord(vk, m), None, "vk {vk:#x}");
            }
        }
        assert!(is_ctrl_space(0x20, ctrl) && !is_ctrl_space(0x20, Mods { shift: true, ..ctrl }) && !is_ctrl_space(0x20, plain()));
    }

    /// English inside a composition: what Caps Lock makes of a key goes into the text, and only what has Ctrl, Alt or Win is left alone.
    #[test]
    fn caps_lock_types_into_an_english_composition() {
        for scheme in [None, Some(0), Some(1), Some(2)] {
            for shift in [false, true] {
                let raw = Mods { caps: true, shift, ..plain() };
                for vk in (0x41..=0x5A).chain(0x30..=0x39).chain([0x20, 0xBC, 0xBF, 0x0D, 0x08]) {
                    let m = route_caps(vk, raw, scheme, true, false);
                    assert!(!m.caps, "vk {vk:#x}");
                    assert_eq!(passthrough_ascii(vk, m), passthrough_ascii(vk, raw), "vk {vk:#x} shift {shift}: the character the app would type");
                }
                for held in [Mods { ctrl: true, ..raw }, Mods { alt: true, ..raw }, Mods { win: true, ..raw }] {
                    assert!(route_caps(0x41, held, scheme, true, false) == held);
                }
                assert!(route_caps(0x41, raw, scheme, true, true) == raw, "idle: the app types it");
            }
        }
    }

    #[test]
    fn on_test_key_down_with_a_window_open() {
        let c0 = cfg(0);
        // The keys of rules 3v-8, with a window open.
        for vk in [0x31, 0x39, 0x28, 0x26, 0x25, 0x27, 0x20, 0x0D, 0x1B, 0x08] {
            assert!(may_eat(&c0, false, true, false, map_key(vk, plain(), true).unwrap()), "vk {vk:#x}");
        }
        for vk in [0x21, 0x22] {
            assert!(may_eat(&c0, false, true, false, map_key(vk, plain(), true).unwrap()), "page key {vk:#x}");
        }
    }

    #[test]
    fn on_test_key_down_in_scheme_1_with_an_empty_composition() {
        let c0 = cfg(0);
        let c1 = cfg(1);
        let c1_no_en = ClientConfig { english: false, ..c1 };
        let shift = Mods { shift: true, ..plain() };
        let ctrl = Mods { ctrl: true, ..plain() };
        // In scheme 1, ALL 21 Shift+<symbol> keys pass through in S0 (even with punct_layout=1 or half_punct_mask=ALL);
        // in scheme 0, the 13 SHIFT_PUNCT keys are still eaten.
        let shift_13 = [0xBC, 0xBE, 0xBF, 0x31, 0xBA, 0xDC, 0xBB, 0xDB, 0xDD, 0x39, 0x30, 0xC0, 0xDE];
        for vk in shift_13 {
            assert!(may_eat(&c0, false, false, false, key(vk, shift)), "scheme 0, Shift+vk {vk:#x}");
            assert!(!may_eat(&c1, false, false, false, key(vk, shift)), "scheme 1, Shift+vk {vk:#x}");
        }
        for vk in (0x32..=0x38).chain([0xBD]) {
            assert!(!may_eat(&c0, false, false, false, key(vk, shift)), "scheme 0 baseline, Shift+vk {vk:#x}");
            assert!(!may_eat(&c1, false, false, false, key(vk, shift)), "scheme 1, Shift+vk {vk:#x}");
        }
        // In scheme 1, the 5 plain non-Zhuyin/non-tone symbol keys ([ ] \ ' =) pass through in S0 on Standard;
        // plain backtick (` = 0xC0) enters the rule 2b backtick leader so it is eaten in BOTH schemes.
        // Plain Zhuyin keys (such as a, 1, ,) remain eaten in both.
        for vk in [0xDB, 0xDD, 0xDC, 0xDE, 0xBB] {
            assert!(may_eat(&c0, false, false, false, key(vk, plain())), "scheme 0 plain vk {vk:#x} eaten");
            assert!(!may_eat(&c1, false, false, false, key(vk, plain())), "scheme 1 plain vk {vk:#x} passed through");
        }
        assert!(may_eat(&c0, false, false, false, key(0xC0, plain())), "scheme 0 plain backtick eaten");
        assert!(may_eat(&c1, false, false, false, key(0xC0, plain())), "scheme 1 plain backtick eaten (rule 2b leader)");
        let c1_eten = ClientConfig { layout: 1, ..c1 };
        assert!(may_eat(&c1_eten, false, false, false, key(0xC0, plain())), "scheme 1 ETen plain backtick eaten (rule 2b leader)");
        for vk in [0x41, 0x31, 0xBC, 0xBE, 0xBF, 0xBA, 0xBD] {
            assert!(may_eat(&c1, false, false, false, key(vk, plain())), "scheme 1 Zhuyin/tone vk {vk:#x} eaten");
        }
        // Ctrl+<symbol>: 6 active MS keys (, . ; ' [ ]) eaten in scheme 1, passed in scheme 0;
        // Ctrl+\ eaten in scheme 0, passed in scheme 1; all other 14 Ctrl keys passed in both.
        for vk in [0xBC, 0xBE, 0xBA, 0xDE, 0xDB, 0xDD] {
            assert!(!may_eat(&c0, false, false, false, key(vk, ctrl)), "scheme 0 Ctrl+vk {vk:#x} passed");
            assert!(may_eat(&c1, false, false, false, key(vk, ctrl)), "scheme 1 Ctrl+vk {vk:#x} eaten");
            let want_cs = matches!(vk, 0xBA | 0xDB | 0xDD);
            assert_eq!(may_eat(&c1, false, false, false, key(vk, Mods { ctrl: true, shift: true, ..plain() })), want_cs, "Ctrl+Shift+vk {vk:#x}");
            assert!(!may_eat(&c1, false, false, false, key(vk, Mods { ctrl: true, caps: true, ..plain() })), "Ctrl+Caps+vk {vk:#x}");
        }
        assert!(may_eat(&c0, false, false, false, key(0xDC, ctrl)) && !may_eat(&c1, false, false, false, key(0xDC, ctrl)), "Ctrl+\\ eaten only in scheme 0");
        for vk in (0x30..=0x39).chain([0xBF, 0xC0, 0xBD, 0xBB, 0x41, 0x20]) {
            assert!(!may_eat(&c0, false, false, false, key(vk, ctrl)), "scheme 0 inactive Ctrl+vk {vk:#x}");
            assert!(!may_eat(&c1, false, false, false, key(vk, ctrl)), "scheme 1 inactive Ctrl+vk {vk:#x}");
        }
        // Space, Shift+letter (without shadow), Enter and the like passed on.
        assert!(!may_eat(&c1_no_en, false, false, false, key(0x20, plain())) && !may_eat(&c1_no_en, false, false, false, key(0x41, shift)) && !may_eat(&c1_no_en, false, false, false, key(0x0D, plain())));
        // A scheme the host never sends is read as 0.
        let c2 = cfg(2);
        assert!(may_eat(&c2, false, false, false, key(0xBC, shift)) && !may_eat(&c2, false, false, false, key(0xBC, ctrl)));
    }

    #[test]
    fn a_composition_or_a_window_eats_every_mapped_key_in_both_schemes() {
        for scheme in [0u8, 1] {
            let c = cfg(scheme);
            for vk in [0x41, 0x31, 0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x27, 0x26, 0x28, 0x24, 0x23, 0x09, 0xBC] {
                assert!(may_eat(&c, true, false, false, key(vk, plain())) && may_eat(&c, false, true, false, key(vk, plain())), "scheme {scheme} vk {vk:#x}");
            }
            assert!(may_eat(&c, true, false, false, key(0x41, Mods { shift: true, ..plain() })));
            assert!(may_eat(&c, false, true, false, key(0xBC, Mods { ctrl: true, ..plain() })));
        }
    }

    #[test]
    fn without_a_connection_only_a_key_no_config_eats_is_refused() {
        let shift = Mods { shift: true, ..plain() };
        let ctrl = Mods { ctrl: true, ..plain() };
        assert!(may_eat_either(key(0x41, plain())));
        assert!(may_eat_either(key(0x35, plain())), "5 eaten on Standard");
        assert!(may_eat_either(key(0x41, shift)), "Shift+A..Z admitted so uncached thread connects to read cfg.english");
        assert!(may_eat_either(key(0xBC, shift)), "eaten in scheme 0 / half_punct");
        for vk in [0xBC, 0xBE, 0xBA, 0xDE, 0xDB, 0xDD] {
            assert!(may_eat_either(key(vk, ctrl)), "Ctrl+vk {vk:#x} eaten in scheme 1");
        }
        assert!(may_eat_either(key(0xDC, ctrl)), "Ctrl+\\ eaten in scheme 0");
        assert!(may_eat_either(key(0xBD, shift)), "Shift+- eaten when half_punct bit 11 set");
        assert!(may_eat_either(key(0x32, shift)), "Shift+2 eaten on McBopomofo / half_punct");
        assert!(may_eat_either(key(0x20, shift)), "Shift+Space admitted so uncached thread connects to check scheme/layout");
        for k in [
            key(0x20, plain()),
            key(0x0D, plain()),
            key(0x41, ctrl),
            key(0xBF, ctrl),
            key(0xC0, ctrl),
            key(0xBD, ctrl),
            key(0xBB, ctrl),
            key(0x31, ctrl),
            key(0x41, Mods { caps: true, ..plain() }),
        ] {
            assert!(!may_eat_either(k));
        }
    }

    #[test]
    fn eten_punct_layout_and_half_punct_rules() {
        let shift = Mods { shift: true, ..plain() };
        // ETen layout in S0 with no modifiers:
        // - scheme 0: 5 and 6 MUST return false; all other mapped chars (including [ ] \ ' = `) return true.
        // - scheme 1: 5, 6, and non-Zhuyin plain symbols [ ] \ return false; ' (ㄘ), = (ㄦ), and plain ` (rule 2b leader) return true.
        let eten0 = ClientConfig { layout: 1, ..cfg(0) };
        let eten1 = ClientConfig { layout: 1, ..cfg(1) };
        assert!(!may_eat(&eten0, false, false, false, key(0x35, plain())) && !may_eat(&eten0, false, false, false, key(0x36, plain())));
        assert!(!may_eat(&eten1, false, false, false, key(0x35, plain())) && !may_eat(&eten1, false, false, false, key(0x36, plain())));
        for vk in [0xDB, 0xDD, 0xDC] {
            assert!(may_eat(&eten0, false, false, false, key(vk, plain())), "ETen scheme 0 plain vk {vk:#x} eaten");
            assert!(!may_eat(&eten1, false, false, false, key(vk, plain())), "ETen scheme 1 plain vk {vk:#x} passed through");
        }
        for vk in [0xDE, 0xBB, 0xC0] {
            assert!(may_eat(&eten0, false, false, false, key(vk, plain())), "ETen scheme 0 vk {vk:#x} eaten");
            assert!(may_eat(&eten1, false, false, false, key(vk, plain())), "ETen scheme 1 vk {vk:#x} eaten");
        }
        for vk in (0x30..=0x39).filter(|&v| v != 0x35 && v != 0x36).chain(0x41..=0x5A).chain([0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xDE]) {
            assert!(may_eat(&eten1, false, false, false, key(vk, plain())), "ETen scheme 1 S0 vk {vk:#x} eaten");
        }
        // Under key_scheme == 0 (Mac): McBopomofo punct_layout == 1 adds Shift+2..8; half_punct_mask eats masked keys.
        let mcb0 = ClientConfig { punct_layout: 1, ..cfg(0) };
        for vk in 0x32..=0x38 {
            assert!(!may_eat(&cfg(0), false, false, false, key(vk, shift)), "Mac Apple Shift+{vk:#x} passed");
            assert!(may_eat(&mcb0, false, false, false, key(vk, shift)), "Mac McBopomofo Shift+{vk:#x} eaten");
        }
        let hp_def0 = ClientConfig { half_punct_mask: shanjie_win_proto::settings::HALF_PUNCT_DEFAULT_MASK, ..cfg(0) };
        for vk in 0x32..=0x38 {
            assert!(may_eat(&hp_def0, false, false, false, key(vk, shift)), "Mac half_punct default Shift+{vk:#x}");
        }
        assert!(may_eat(&hp_def0, false, false, false, key(0xBD, shift)), "Mac half_punct default Shift+-");
        // Under key_scheme == 1 (MS): punct_layout and half_punct_mask do NOT apply in S0 (all Shift+<symbol> pass through).
        let ms_all = ClientConfig { punct_layout: 1, half_punct_mask: HALF_PUNCT_ALL_MASK, ..cfg(1) };
        for vk in (0x30..=0x39).chain([0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE]) {
            assert!(!may_eat(&ms_all, false, false, false, key(vk, shift)), "scheme 1 ignores punct_layout/half_punct for Shift+{vk:#x}");
        }

        // Under key_scheme == 0 + punct_layout == 3:
        // - Flypy (2) / Pinyin (3): all 21 Shift+symbol keys eaten, Shift+A..Z follows english on Flypy (passes on Pinyin or when english=false), plain ,.;/`[]\' eaten, -/= /digits passed.
        // - Standard (0) / ETen (1): falls back to layout 0 (Shift+2..8 and Shift+- pass through when half_punct_mask == 0).
        // - key_scheme == 1 + layout 2/3 + punct_layout == 3: all 21 Shift+symbol keys pass through.
        let sym_vks = [0x30u32, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE];
        for layout in [2u8, 3] {
            let p3 = ClientConfig { layout, punct_layout: 3, ..cfg(0) };
            for &vk in &sym_vks {
                assert!(may_eat(&p3, false, false, false, key(vk, shift)), "layout {layout} punct_layout=3 Shift+{vk:#x} eaten");
            }
            for vk in 0x41..=0x5A {
                assert_eq!(
                    may_eat(&p3, false, false, false, key(vk, shift)),
                    layout == 2,
                    "layout {layout} punct_layout=3 Shift+{vk:#x} follows english"
                );
            }
            let p3_no_en = ClientConfig { layout, punct_layout: 3, english: false, ..cfg(0) };
            for vk in 0x41..=0x5A {
                assert!(
                    !may_eat(&p3_no_en, false, false, false, key(vk, shift)),
                    "layout {layout} punct_layout=3 english=false Shift+{vk:#x} passes through"
                );
            }
            for vk in [0xBC, 0xBE, 0xBA, 0xBF, 0xC0, 0xDB, 0xDD, 0xDC, 0xDE] {
                assert!(may_eat(&p3, false, false, false, key(vk, plain())), "layout {layout} punct_layout=3 plain {vk:#x} eaten");
            }
            for vk in [0xBDu32, 0xBB].into_iter().chain(0x30..=0x39) {
                assert!(!may_eat(&p3, false, false, false, key(vk, plain())), "layout {layout} punct_layout=3 plain {vk:#x} passes through");
            }
            let ms_p3 = ClientConfig { layout, punct_layout: 3, half_punct_mask: HALF_PUNCT_ALL_MASK, ..cfg(1) };
            for &vk in &sym_vks {
                assert!(!may_eat(&ms_p3, false, false, false, key(vk, shift)), "scheme 1 ignores punct_layout=3 for Shift+{vk:#x}");
            }
        }
        for layout in [0u8, 1] {
            let zhuyin_p3 = ClientConfig { layout, punct_layout: 3, half_punct_mask: 0, ..cfg(0) };
            for vk in (0x32u32..=0x38).chain([0xBD]) {
                assert!(!may_eat(&zhuyin_p3, false, false, false, key(vk, shift)), "Zhuyin layout {layout} punct_layout=3 falls back to layout 0 for Shift+{vk:#x}");
            }
        }
    }

    #[test]
    fn entered_and_passive_prediction_rows_do_not_claim_page_keys() {
        let base = shanjie_win_proto::Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            preedit: vec![0x4F60],
            cursor_utf16: 1,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 2,
            candidate_vertical: 2,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: vec![vec![0x597D], vec![0x5011]],
        };
        // Passive vertical/horizontal prediction rows: page_keys_open is false.
        assert!(!page_keys_open(&base));
        assert!(map_key(0x21, plain(), page_keys_open(&base)).is_none());
        assert!(map_key(0x22, plain(), page_keys_open(&base)).is_none());

        // Entered vertical prediction row (candidate_vertical == 2, candidate_selected == 0): STILL false!
        let entered_v = shanjie_win_proto::Out { candidate_selected: 0, ..base.clone() };
        assert!(!page_keys_open(&entered_v));
        assert!(map_key(0x21, plain(), page_keys_open(&entered_v)).is_none());
        assert!(map_key(0x22, plain(), page_keys_open(&entered_v)).is_none());
        // Entered prediction row still maps and eats arrow/digit/enter keys.
        assert!(may_eat(&cfg(1), true, true, false, map_key(0x28, plain(), page_keys_open(&entered_v)).unwrap()));

        // Normal vertical candidate window (candidate_vertical == 1, candidate_selected == 0): true!
        let win = shanjie_win_proto::Out { candidate_vertical: 1, candidate_selected: 0, ..base.clone() };
        assert!(page_keys_open(&win));
        assert!(map_key(0x21, plain(), page_keys_open(&win)).is_some());
        assert!(map_key(0x22, plain(), page_keys_open(&win)).is_some());

        // Vertical 3x9 expanded candidate window (candidate_vertical == 1, candidate_columns == 3): true!
        let win_v3 = shanjie_win_proto::Out { candidate_vertical: 1, candidate_columns: 3, candidate_selected: 0, ..base.clone() };
        assert!(page_keys_open(&win_v3));
        assert!(map_key(0x21, plain(), page_keys_open(&win_v3)).is_some());
        assert!(map_key(0x22, plain(), page_keys_open(&win_v3)).is_some());

        // Horizontal 1x9 and 5x9 candidate windows (candidate_vertical == 0): MUST be false so PageUp/PageDown pass through!
        for cols in [0u8, 9] {
            let horiz = shanjie_win_proto::Out { candidate_vertical: 0, candidate_columns: cols, candidate_selected: 0, ..base.clone() };
            assert!(!page_keys_open(&horiz), "horizontal candidate window (cols={cols}) must not claim page keys");
            assert!(map_key(0x21, plain(), page_keys_open(&horiz)).is_none(), "VK_PRIOR passes through on horizontal cols={cols}");
            assert!(map_key(0x22, plain(), page_keys_open(&horiz)).is_none(), "VK_NEXT passes through on horizontal cols={cols}");
        }
    }

    #[test]
    fn ascii_mode_composing_translates_shifted_printable_ascii_and_preserves_modifiers() {
        let shift = Mods { shift: true, ..plain() };
        assert!(translate_ascii_composing(key(0x41, shift)) == Key { kind: KIND_CHAR, ch: b'A' as u32, modifiers: 0 });
        assert!(translate_ascii_composing(key(0x31, shift)) == Key { kind: KIND_CHAR, ch: b'!' as u32, modifiers: 0 });
        assert!(translate_ascii_composing(key(0x32, shift)) == Key { kind: KIND_CHAR, ch: b'@' as u32, modifiers: 0 });
        assert!(translate_ascii_composing(key(0xBD, shift)) == Key { kind: KIND_CHAR, ch: b'_' as u32, modifiers: 0 });
        assert!(translate_ascii_composing(key(0xBA, shift)) == Key { kind: KIND_CHAR, ch: b':' as u32, modifiers: 0 });
        assert!(translate_ascii_composing(key(0x41, plain())) == Key { kind: KIND_CHAR, ch: b'a' as u32, modifiers: 0 });
        // Ctrl / Caps Lock / non-char keys keep their original modifiers and kind.
        let ctrl_a = key(0x41, Mods { ctrl: true, ..plain() });
        assert_eq!(translate_ascii_composing(ctrl_a).modifiers, MOD_CONTROL);
        let caps_a = key(0x41, Mods { caps: true, ..plain() });
        assert_eq!(translate_ascii_composing(caps_a).modifiers, MOD_CAPS);
        let space = key(0x20, plain());
        assert_eq!(translate_ascii_composing(space).kind, 2);
    }

    #[test]
    fn on_test_key_down_refuses_capslock_except_s1_zhuyin_composing_caps_shift_letter() {
        let caps = Mods { caps: true, ..plain() };
        let caps_shift = Mods { caps: true, shift: true, ..plain() };
        for scheme in [0u8, 1] {
            for layout in [0u8, 1, 2, 3] {
                let c = ClientConfig { layout, ..cfg(scheme) };
                for (composing, window) in [(false, false), (true, false), (true, true), (false, true)] {
                    for vk in [0x41u32, 0x5A, 0x32, 0xBD, 0xBA, 0x20, 0x0D] {
                        assert!(!may_eat(&c, composing, window, false, key(vk, caps)), "scheme={scheme} layout={layout} comp={composing} win={window} Caps+vk {vk:#x}");
                        let want_caps_shift = scheme == 1 && layout <= 1 && (composing || window) && (0x41..=0x5A).contains(&vk);
                        assert_eq!(
                            may_eat(&c, composing, window, false, key(vk, caps_shift)),
                            want_caps_shift,
                            "scheme={scheme} layout={layout} comp={composing} win={window} Caps+Shift+vk {vk:#x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn passthrough_ascii_maps_us_physical_keys_and_rejects_non_printable_or_system_mods() {
        let shift = Mods { shift: true, ..plain() };
        let caps = Mods { caps: true, ..plain() };
        let caps_shift = Mods { caps: true, shift: true, ..plain() };

        // Letters A..Z: Shift ^ Caps controls case.
        for vk in 0x41..=0x5A {
            let upper = char::from_u32(vk).unwrap();
            let lower = char::from_u32(vk + 0x20).unwrap();
            assert_eq!(passthrough_ascii(vk, plain()), Some(lower), "plain {vk:#x}");
            assert_eq!(passthrough_ascii(vk, shift), Some(upper), "Shift {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps), Some(upper), "CapsLock {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps_shift), Some(lower), "CapsLock+Shift {vk:#x}");
        }

        // Digits 0..9: Shift maps to US symbols; CapsLock does NOT shift digits.
        let shifted_digits = [
            (0x30, '0', ')'),
            (0x31, '1', '!'),
            (0x32, '2', '@'),
            (0x33, '3', '#'),
            (0x34, '4', '$'),
            (0x35, '5', '%'),
            (0x36, '6', '^'),
            (0x37, '7', '&'),
            (0x38, '8', '*'),
            (0x39, '9', '('),
        ];
        for (vk, base, shifted) in shifted_digits {
            assert_eq!(passthrough_ascii(vk, plain()), Some(base), "plain digit {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps), Some(base), "CapsLock digit {vk:#x}");
            assert_eq!(passthrough_ascii(vk, shift), Some(shifted), "Shift digit {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps_shift), Some(shifted), "CapsLock+Shift digit {vk:#x}");
        }

        // All 11 US OEM keys: Shift maps to US shifted symbol; CapsLock does NOT shift OEM.
        let oem_cases = [
            (0xBA, ';', ':'),
            (0xBF, '/', '?'),
            (0xC0, '`', '~'),
            (0xDB, '[', '{'),
            (0xDC, '\\', '|'),
            (0xDD, ']', '}'),
            (0xDE, '\'', '"'),
            (0xBB, '=', '+'),
            (0xBD, '-', '_'),
            (0xBC, ',', '<'),
            (0xBE, '.', '>'),
        ];
        for (vk, base, shifted) in oem_cases {
            assert_eq!(passthrough_ascii(vk, plain()), Some(base), "plain OEM {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps), Some(base), "CapsLock OEM {vk:#x}");
            assert_eq!(passthrough_ascii(vk, shift), Some(shifted), "Shift OEM {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps_shift), Some(shifted), "CapsLock+Shift OEM {vk:#x}");
        }

        // Space (including CapsLock+Space and Shift+Space).
        for m in [plain(), shift, caps, caps_shift] {
            assert_eq!(passthrough_ascii(0x20, m), Some(' '));
        }

        // Ctrl, Alt, Win combinations must always return None.
        for vk in [0x41, 0x32, 0xBD, 0xBA, 0x20] {
            for m in [
                Mods { ctrl: true, ..plain() },
                Mods { ctrl: true, shift: true, ..plain() },
                Mods { alt: true, ..plain() },
                Mods { win: true, ..plain() },
                Mods { ctrl: true, alt: true, ..plain() },
            ] {
                assert_eq!(passthrough_ascii(vk, m), None, "sys mod vk {vk:#x}");
            }
        }

        // Keypad keys (unmodified only; Shift+Numpad acts as navigation on Windows).
        for &(vk, expected) in &KEYPAD {
            assert_eq!(passthrough_ascii(vk, plain()), Some(expected), "plain keypad {vk:#x}");
            assert_eq!(passthrough_ascii(vk, caps), Some(expected), "CapsLock keypad {vk:#x}");
            assert_eq!(passthrough_ascii(vk, shift), None, "Shift keypad {vk:#x}");
            assert_eq!(passthrough_ascii(vk, Mods { ctrl: true, ..plain() }), None, "Ctrl keypad {vk:#x}");
        }

        // Non-printable special, navigation, modifier, and function keys must return None.
        let non_printable = [
            0x0D, // VK_RETURN
            0x1B, // VK_ESCAPE
            0x09, // VK_TAB
            0x08, // VK_BACK
            0x2E, // VK_DELETE
            0x25, 0x26, 0x27, 0x28, // arrows
            0x24, 0x23, // Home, End
            0x21, 0x22, // PageUp, PageDown
            0x10, 0x11, 0x12, 0x14, // Shift, Ctrl, Alt, CapsLock
            0x70, 0x7B, // F1, F12
            0x90, // VK_NUMLOCK
            0xE5, 0x00, // VK_PROCESSKEY, 0
        ];
        for vk in non_printable {
            for m in [plain(), shift, caps] {
                assert_eq!(passthrough_ascii(vk, m), None, "non-printable vk {vk:#x}");
            }
        }
    }

    #[test]
    fn is_typing_key_matches_printable_and_space_and_rejects_shortcuts_and_nav() {
        let plain = plain();
        let shift = Mods { shift: true, ..plain };
        let caps = Mods { caps: true, ..plain };
        let ctrl = Mods { ctrl: true, ..plain };
        let alt = Mods { alt: true, ..plain };
        let win = Mods { win: true, ..plain };

        assert!(is_typing_key(0x41, plain));
        assert!(is_typing_key(0x41, shift));
        assert!(is_typing_key(0x31, plain));
        assert!(is_typing_key(0xBA, plain));
        assert!(is_typing_key(0x20, plain));
        assert!(is_typing_key(0x20, caps));

        assert!(!is_typing_key(0x41, caps));
        assert!(!is_typing_key(0x41, ctrl));
        assert!(!is_typing_key(0x41, alt));
        assert!(!is_typing_key(0x41, win));
        assert!(!is_typing_key(0x20, ctrl));
        assert!(!is_typing_key(0x0D, plain));
        assert!(!is_typing_key(0x1B, plain));
        assert!(!is_typing_key(0x08, plain));
        assert!(!is_typing_key(0x25, plain));
        assert!(!is_typing_key(0x70, plain));
    }

    #[test]
    fn may_eat_ctrl_shift_punct_matches_both_schemes_and_layouts() {
        let cs = Mods { ctrl: true, shift: true, ..plain() };
        let active_vks = [
            0x31u32, // '1' -> ！
            0xBF,    // '/' -> ？
            0xBA,    // ';' -> ：
            0xDB,    // '[' -> ｛
            0xDD,    // ']' -> ｝
        ];
        let inactive_vks = [
            0x30u32, 0x32, 0x39, 0x41, // '0', '2', '9', 'a'
            0xBC, 0xBE, 0xDE, 0xDC, 0xBD, 0xBB, 0xC0, // ',', '.', '\'', '\\', '-', '=', '`'
        ];
        for layout in [0u8, 1, 2, 3] {
            let ms_cfg = ClientConfig { key_scheme: 1, layout, ..ClientConfig::default() };
            let mac_cfg = ClientConfig { key_scheme: 0, layout, ..ClientConfig::default() };
            let mac_cp_cfg = ClientConfig { key_scheme: 0, layout, ctrl_punct_mode: 1, ..ClientConfig::default() };
            for vk in active_vks {
                let k = map_key(vk, cs, false).expect("active Ctrl+Shift key maps");
                assert!(may_eat(&ms_cfg, false, false, false, k), "scheme 1 layout {layout} vk {vk:#x}");
                assert!(!may_eat(&mac_cfg, false, false, false, k), "scheme 0 layout {layout} vk {vk:#x}");
                assert!(may_eat(&mac_cp_cfg, false, false, false, k), "scheme 0 ctrl_punct_mode=1 layout {layout} vk {vk:#x}");
                assert!(may_eat_either(k), "may_eat_either vk {vk:#x}");
            }
            for vk in inactive_vks {
                let k = map_key(vk, cs, false).expect("inactive Ctrl+Shift key maps");
                assert!(!may_eat(&ms_cfg, false, false, false, k), "scheme 1 layout {layout} inactive vk {vk:#x}");
                assert!(!may_eat(&mac_cfg, false, false, false, k), "scheme 0 layout {layout} inactive vk {vk:#x}");
                assert!(!may_eat(&mac_cp_cfg, false, false, false, k), "scheme 0 ctrl_punct_mode=1 layout {layout} inactive vk {vk:#x}");
                assert!(!may_eat_either(k), "may_eat_either inactive vk {vk:#x}");
            }
        }
    }

    #[test]
    fn may_eat_ctrl_punct_matches_both_schemes_and_layouts() {
        let ctrl = Mods { ctrl: true, ..plain() };
        let ctrl_punct_vks = [
            0xBCu32, // ',' -> ，
            0xBE,    // '.' -> 。
            0xBA,    // ';' -> ；
            0xDE,    // '\'' -> 、
            0xDB,    // '[' -> 【
            0xDD,    // ']' -> 】
        ];
        let backslash_vk = 0xDCu32; // '\\' -> 、 (scheme 0 rule 2)
        let inactive_vks = [0x31u32, 0x41, 0xBF, 0xBD, 0xBB, 0xC0];
        for layout in [0u8, 1, 2, 3] {
            let ms_cfg = ClientConfig { key_scheme: 1, layout, ..ClientConfig::default() };
            let mac_off = ClientConfig { key_scheme: 0, layout, ..ClientConfig::default() };
            let mac_on = ClientConfig { key_scheme: 0, layout, ctrl_punct_mode: 1, ..ClientConfig::default() };
            for vk in ctrl_punct_vks {
                let k = map_key(vk, ctrl, false).expect("Ctrl+punct key maps");
                assert!(may_eat(&ms_cfg, false, false, false, k), "scheme 1 layout {layout} vk {vk:#x}");
                assert!(!may_eat(&mac_off, false, false, false, k), "scheme 0 off layout {layout} vk {vk:#x}");
                assert!(may_eat(&mac_on, false, false, false, k), "scheme 0 on layout {layout} vk {vk:#x}");
                assert!(may_eat_either(k), "may_eat_either vk {vk:#x}");
            }
            let k_bs = map_key(backslash_vk, ctrl, false).expect("Ctrl+\\ maps");
            assert!(!may_eat(&ms_cfg, false, false, false, k_bs), "scheme 1 refuses Ctrl+\\");
            assert!(may_eat(&mac_off, false, false, false, k_bs), "scheme 0 off keeps Ctrl+\\");
            assert!(may_eat(&mac_on, false, false, false, k_bs), "scheme 0 on keeps Ctrl+\\");
            assert!(may_eat_either(k_bs), "may_eat_either keeps Ctrl+\\");
            for vk in inactive_vks {
                let k = map_key(vk, ctrl, false).expect("inactive Ctrl key maps");
                assert!(!may_eat(&ms_cfg, false, false, false, k));
                assert!(!may_eat(&mac_off, false, false, false, k));
                assert!(!may_eat(&mac_on, false, false, false, k));
                assert!(!may_eat_either(k));
            }
        }
    }

    #[test]
    fn may_eat_backtick_leader_in_flypy_and_pinyin() {
        let p = plain();
        let bt = map_key(0xC0, p, false).expect("plain backtick maps");
        for layout in [2u8, 3] {
            for key_scheme in [0u8, 1] {
                let cfg = ClientConfig { key_scheme, layout, ..ClientConfig::default() };
                assert!(may_eat(&cfg, false, false, false, bt), "layout {layout} scheme {key_scheme} must eat empty plain `");
            }
            let ms_cfg = ClientConfig { key_scheme: 1, layout, ..ClientConfig::default() };
            let mac_cfg = ClientConfig { key_scheme: 0, layout, ..ClientConfig::default() };
            for vk in [0xDBu32, 0xDD, 0xDC, 0xDE] {
                let k = map_key(vk, p, false).expect("plain symbol maps");
                assert!(!may_eat(&ms_cfg, false, false, false, k), "layout {layout} scheme 1 refuses empty vk {vk:#x}");
                assert!(may_eat(&mac_cfg, false, false, false, k), "layout {layout} scheme 0 eats empty vk {vk:#x}");
            }
        }
    }

    #[test]
    fn simplified_hotkey_matches_ctrl_alt_g_and_ignores_caps() {
        let p = plain();
        assert_eq!(VK_G, 0x47);
        assert!(is_simplified_hotkey(VK_G, Mods { ctrl: true, alt: true, ..p }));
        assert!(is_simplified_hotkey(VK_G, Mods { ctrl: true, alt: true, caps: true, ..p }));

        // Extra Shift or Win must NOT match.
        assert!(!is_simplified_hotkey(VK_G, Mods { ctrl: true, alt: true, shift: true, ..p }));
        assert!(!is_simplified_hotkey(VK_G, Mods { ctrl: true, alt: true, win: true, ..p }));
        assert!(!is_simplified_hotkey(VK_G, Mods { ctrl: true, alt: true, shift: true, win: true, ..p }));

        // Missing Ctrl or Alt must NOT match.
        assert!(!is_simplified_hotkey(VK_G, p));
        assert!(!is_simplified_hotkey(VK_G, Mods { ctrl: true, ..p }));
        assert!(!is_simplified_hotkey(VK_G, Mods { alt: true, ..p }));
        assert!(!is_simplified_hotkey(VK_G, Mods { shift: true, ..p }));
        assert!(!is_simplified_hotkey(VK_G, Mods { win: true, ..p }));
        assert!(!is_simplified_hotkey(VK_G, Mods { caps: true, ..p }));

        // Non-G keys with Ctrl+Alt must NOT match.
        let ctrl_alt = Mods { ctrl: true, alt: true, ..p };
        for vk in [0x00u32, 0x20, 0x41, 0x46, 0x48, 0x5A, 0x31, 0xBA] {
            assert!(!is_simplified_hotkey(vk, ctrl_alt), "non-G vk {vk:#x}");
        }
    }

    #[test]
    fn is_ctrl_or_alt_vk_matches_exactly_six_modifier_vks() {
        for vk in [0x11u32, 0xA2, 0xA3, 0x12, 0xA4, 0xA5] {
            assert!(is_ctrl_or_alt_vk(vk), "expected Ctrl/Alt vk {vk:#x}");
        }
        for vk in [0x00u32, 0x10, 0xA0, 0xA1, 0x14, 0x20, 0x47, 0x5B, 0x5C, 0x70] {
            assert!(!is_ctrl_or_alt_vk(vk), "unexpected non-Ctrl/Alt vk {vk:#x}");
        }
    }

    #[test]
    fn route_caps_clears_caps_in_scheme_1_chinese_mode_except_non_punct_ctrl() {
        let caps = Mods { caps: true, ..plain() };
        let caps_shift = Mods { shift: true, ..caps };
        let cleared = |m: Mods| Mods { caps: false, ..m };
        // Scheme 1, Chinese mode, no Ctrl: Caps cleared for a Zhuyin key, Space and Shift+ a digit or symbol (incl. Alt, Win).
        for (vk, m) in [
            (0x41u32, caps),
            (0x20, caps),
            (0x31, caps_shift),
            (0xBC, caps_shift),
            (0x20, caps_shift),
            (0xBC, Mods { alt: true, ..caps_shift }),
            (0xBC, Mods { win: true, ..caps_shift }),
        ] {
            assert!(route_caps(vk, m, Some(1), false, true) == cleared(m), "vk {vk:#x}");
        }
        // Scheme 0, scheme 2, no config yet, English mode, non-punct Ctrl: untouched (rule 1 keeps refusing `MOD_CAPS`).
        for (vk, scheme, ascii, m) in [
            (0xBCu32, Some(0), false, caps_shift),
            (0xBC, Some(2), false, caps_shift),
            (0xBC, None, false, caps_shift),
            (0xBC, Some(1), true, caps_shift),
            (0xBC, Some(1), false, Mods { ctrl: true, ..caps_shift }), // Ctrl+Shift+, is not in MS_CTRL_SHIFT_PUNCT
            (0x43, Some(1), false, Mods { ctrl: true, ..caps }),       // Ctrl+C must stay untouched
            (0xBC, Some(1), true, Mods { ctrl: true, ..caps }),        // English mode Ctrl+, stays untouched
            (0xBC, Some(0), false, Mods { ctrl: true, ..caps }),       // Scheme 0 Ctrl+, stays untouched
        ] {
            assert!(route_caps(vk, m, scheme, ascii, true) == m, "vk {vk:#x} scheme {scheme:?} ascii {ascii}");
        }
        // Caps off: untouched whatever the scheme.
        assert!(route_caps(0x41, Mods { shift: true, ..plain() }, Some(1), false, true) == Mods { shift: true, ..plain() });
    }

    #[test]
    fn caps_ctrl_punct_routes_only_ms_punct_keys_in_scheme_1_chinese_mode() {
        let caps_ctrl = Mods { ctrl: true, caps: true, ..plain() };
        let caps_ctrl_shift = Mods { ctrl: true, shift: true, caps: true, ..plain() };

        // Exhaustive parity between `is_ms_ctrl_punct_vk` and `MS_CTRL_PUNCT` / `MS_CTRL_SHIFT_PUNCT` via `map_key`.
        for shift in [false, true] {
            let m = Mods { ctrl: true, shift, ..plain() };
            for vk in 0u32..=255 {
                let want = map_key(vk, m, false).is_some_and(|k| {
                    k.kind == KIND_CHAR
                        && char::from_u32(k.ch).is_some_and(|c| {
                            if shift { MS_CTRL_SHIFT_PUNCT.contains(&c) } else { MS_CTRL_PUNCT.contains(&c) }
                        })
                });
                assert_eq!(is_ms_ctrl_punct_vk(vk, shift), want, "vk {vk:#x} shift {shift}");
            }
        }

        let ctrl_vks = [0xBCu32, 0xBE, 0xBA, 0xDE, 0xDB, 0xDD];
        let ctrl_shift_vks = [0x31u32, 0xBF, 0xBA, 0xDB, 0xDD];
        for layout in [0u8, 1, 2, 3] {
            let s1_default = ClientConfig { key_scheme: 1, layout, ctrl_punct_mode: 0, ..ClientConfig::default() };
            let s1_on = ClientConfig { key_scheme: 1, layout, ctrl_punct_mode: 1, ..ClientConfig::default() };
            let s1_off = ClientConfig { key_scheme: 1, layout, ctrl_punct_mode: 2, ..ClientConfig::default() };
            let s0_on = ClientConfig { key_scheme: 0, layout, ctrl_punct_mode: 1, ..ClientConfig::default() };
            for (vks, raw) in [(&ctrl_vks[..], caps_ctrl), (&ctrl_shift_vks[..], caps_ctrl_shift)] {
                for &vk in vks {
                    for idle in [true, false] {
                        let routed = route_caps(vk, raw, Some(1), false, idle);
                        assert!(routed == Mods { caps: false, ..raw }, "s1 layout {layout} vk {vk:#x} idle {idle}");
                        let k = map_key(vk, routed, false).expect("mapped");
                        assert!(may_eat(&s1_default, !idle, false, false, k), "s1 default eats vk {vk:#x}");
                        assert!(may_eat(&s1_on, !idle, false, false, k), "s1 on eats vk {vk:#x}");
                        if idle {
                            assert!(!may_eat(&s1_off, false, false, false, k), "s1 ctrl_punct_mode=2 refuses idle vk {vk:#x}");
                        }
                    }
                    // English mode, scheme 0/2/None, and Ctrl+Alt / Ctrl+Win keep `caps = true`.
                    assert!(route_caps(vk, raw, Some(1), true, true) == raw, "English mode keeps caps vk {vk:#x}");
                    for scheme in [Some(0u8), Some(2), None] {
                        assert!(route_caps(vk, raw, scheme, false, true) == raw, "scheme {scheme:?} keeps caps vk {vk:#x}");
                    }
                    assert!(route_caps(vk, Mods { alt: true, ..raw }, Some(1), false, true).caps, "Ctrl+Alt keeps caps vk {vk:#x}");
                    assert!(route_caps(vk, Mods { win: true, ..raw }, Some(1), false, true).caps, "Ctrl+Win keeps caps vk {vk:#x}");
                    let s0_routed = route_caps(vk, raw, Some(0), false, true);
                    assert!(!may_eat(&s0_on, false, false, false, key(vk, s0_routed)), "scheme 0 Caps refuses vk {vk:#x}");
                }
            }
        }

        // Non-punctuation Ctrl / Ctrl+Shift shortcuts keep `caps = true` and pass through.
        let s1 = ClientConfig { key_scheme: 1, ..ClientConfig::default() };
        for (vk, raw) in [
            (0x41u32, caps_ctrl), // Ctrl+A
            (0x43, caps_ctrl),    // Ctrl+C
            (0x56, caps_ctrl),    // Ctrl+V
            (0x58, caps_ctrl),    // Ctrl+X
            (0x5A, caps_ctrl),    // Ctrl+Z
            (0xDC, caps_ctrl),    // Ctrl+\
            (0x31, caps_ctrl),    // Ctrl+1 (only Ctrl+Shift+1 is MS punct)
            (0xBF, caps_ctrl),    // Ctrl+/ (only Ctrl+Shift+/ is MS punct)
            (0xBC, caps_ctrl_shift), // Ctrl+Shift+,
            (0xBE, caps_ctrl_shift), // Ctrl+Shift+.
            (0xDE, caps_ctrl_shift), // Ctrl+Shift+'
        ] {
            assert!(route_caps(vk, raw, Some(1), false, true) == raw, "non-punct vk {vk:#x} shift {}", raw.shift);
            assert!(!may_eat(&s1, false, false, false, key(vk, raw)), "non-punct refused vk {vk:#x}");
        }
    }

    #[test]
    fn caps_shift_letter_keeps_caps_and_passes_through_in_scheme_1() {
        // WIN-CAPS-SHIFT-1 A1: Caps on + Shift+ a letter with an empty composition is refused (rule 1), so Windows types the
        // lowercase letter as Microsoft Bopomofo and v1.2.2 do, with mixed English on or off; it never opens an English run.
        let caps_shift = Mods { shift: true, caps: true, ..plain() };
        for english in [true, false] {
            let c1 = ClientConfig { key_scheme: 1, english, ..ClientConfig::default() };
            for vk in [0x41u32, 0x4D, 0x5A] {
                let routed = route_caps(vk, caps_shift, Some(1), false, true);
                assert!(routed == caps_shift, "vk {vk:#x}");
                assert!(!may_eat(&c1, false, false, false, key(vk, routed)), "vk {vk:#x} english {english}");
            }
        }
        // While composing (not idle), Caps+Shift+letter ALSO keeps `caps = true` so `may_eat` and core
        // route scheme 1 layout <= 1 to lowercase rule 2n while scheme 1 layout 2/3 & scheme 0 stay Rule 1 passthrough.
        assert!(route_caps(0x41, caps_shift, Some(1), false, false).caps);
        assert!(!route_caps(0x41, Mods { caps: true, ..plain() }, Some(1), false, false).caps);
        // The keys around the letter range still clear Caps when idle or composing.
        for vk in [0x40u32, 0x5B] {
            assert!(!route_caps(vk, caps_shift, Some(1), false, true).caps, "idle vk {vk:#x}");
            assert!(!route_caps(vk, caps_shift, Some(1), false, false).caps, "composing vk {vk:#x}");
        }
    }

    #[test]
    fn full_width_may_eat_and_idle_english_full_width_char() {
        let shift = Mods { shift: true, ..plain() };
        let caps = Mods { caps: true, ..plain() };
        let caps_shift = Mods { caps: true, shift: true, ..plain() };

        // Shift+Space: eaten iff scheme == 1 && layout <= 1; plain Space in full_width: eaten iff scheme == 1 && layout <= 1 && full_width.
        for scheme in [0u8, 1] {
            for layout in [0u8, 1, 2, 3] {
                let c = ClientConfig { key_scheme: scheme, layout, english: false, ..ClientConfig::default() };
                let allowed = scheme == 1 && layout <= 1;
                assert_eq!(may_eat(&c, false, false, false, key(0x20, shift)), allowed, "Shift+Space hw s={scheme} l={layout}");
                assert_eq!(may_eat(&c, false, false, true, key(0x20, shift)), allowed, "Shift+Space fw s={scheme} l={layout}");
                assert!(!may_eat(&c, false, false, false, key(0x20, plain())), "plain Space hw s={scheme} l={layout}");
                assert_eq!(may_eat(&c, false, false, true, key(0x20, plain())), allowed, "plain Space fw s={scheme} l={layout}");
                // Shift+A and Shift+1 in S0 full-width: eaten iff scheme == 1 && layout <= 1 (or scheme 0 Shift+1).
                if scheme == 1 {
                    assert_eq!(may_eat(&c, false, false, true, key(0x41, shift)), allowed, "S1 fw Shift+A l={layout}");
                    assert_eq!(may_eat(&c, false, false, true, key(0x31, shift)), allowed, "S1 fw Shift+1 l={layout}");
                    assert_eq!(may_eat(&c, false, false, true, key(0xDB, plain())), allowed, "S1 fw plain '[' l={layout}");
                }
            }
        }
        // ETen S0 plain '5' / '6' still pass through even when full_width == true.
        let eten1 = ClientConfig { key_scheme: 1, layout: 1, ..ClientConfig::default() };
        assert!(!may_eat(&eten1, false, false, true, key(0x35, plain())));
        assert!(!may_eat(&eten1, false, false, true, key(0x36, plain())));

        // idle_english_full_width_char: letters, digits, OEM, plain/Caps Space; excludes Shift+Space, keypad, Ctrl/Alt/Win, nav.
        assert_eq!(idle_english_full_width_char(0x20, plain()), Some(('\u{3000}', ' ')));
        assert_eq!(idle_english_full_width_char(0x20, caps), Some(('\u{3000}', ' ')));
        assert_eq!(idle_english_full_width_char(0x20, shift), None);
        assert_eq!(idle_english_full_width_char(0x41, plain()), Some(('ａ', 'a')));
        assert_eq!(idle_english_full_width_char(0x41, shift), Some(('Ａ', 'A')));
        assert_eq!(idle_english_full_width_char(0x41, caps), Some(('Ａ', 'A')));
        assert_eq!(idle_english_full_width_char(0x41, caps_shift), Some(('ａ', 'a')));
        assert_eq!(idle_english_full_width_char(0x31, plain()), Some(('１', '1')));
        assert_eq!(idle_english_full_width_char(0x31, shift), Some(('！', '!')));
        assert_eq!(idle_english_full_width_char(0x31, caps_shift), Some(('！', '!')));
        assert_eq!(idle_english_full_width_char(0xDE, plain()), Some(('＇', '\'')));
        assert_eq!(idle_english_full_width_char(0xDE, shift), Some(('＂', '"')));
        assert_eq!(idle_english_full_width_char(0xDB, plain()), Some(('［', '[')));
        assert_eq!(idle_english_full_width_char(0x60, plain()), None); // keypad excluded
        assert_eq!(idle_english_full_width_char(0x41, Mods { ctrl: true, ..plain() }), None);
        assert_eq!(idle_english_full_width_char(0x41, Mods { alt: true, ..plain() }), None);
        assert_eq!(idle_english_full_width_char(0x41, Mods { win: true, ..plain() }), None);
        assert_eq!(idle_english_full_width_char(0x0D, plain()), None);
    }

    #[test]
    fn scheme_0_caps_keys_stay_refused() {
        // WIN-CAPS-SHIFT-1 §3: scheme 0 keeps rule 1 (passthrough).
        let c0 = ClientConfig { key_scheme: 0, ..ClientConfig::default() };
        let caps = Mods { caps: true, ..plain() };
        for (vk, m) in [(0x41, Mods { shift: true, ..caps }), (0xBC, Mods { shift: true, ..caps }), (0x20, caps)] {
            let routed = route_caps(vk, m, Some(0), false, true);
            assert!(!may_eat(&c0, false, false, false, key(vk, routed)), "vk {vk:#x}");
        }
    }

    #[test]
    fn is_ctrl_a_matrix() {
        let p = plain();
        assert!(is_ctrl_a(0x41, Mods { ctrl: true, ..p }));
        assert!(is_ctrl_a(0x41, Mods { ctrl: true, caps: true, ..p }));

        assert!(!is_ctrl_a(0x41, Mods { ctrl: true, shift: true, ..p }));
        assert!(!is_ctrl_a(0x41, Mods { ctrl: true, alt: true, ..p }));
        assert!(!is_ctrl_a(0x41, Mods { ctrl: true, win: true, ..p }));
        assert!(!is_ctrl_a(0x41, p));
        assert!(!is_ctrl_a(0x41, Mods { caps: true, ..p }));
        assert!(!is_ctrl_a(0x43, Mods { ctrl: true, ..p })); // Ctrl+C
    }

    #[test]
    fn may_eat_refuses_caps_ctrl_a_invariant() {
        let caps_ctrl = Mods { ctrl: true, caps: true, ..plain() };
        let k = key(0x41, caps_ctrl);
        assert_eq!(k.modifiers, MOD_CONTROL | MOD_CAPS);
        for scheme in [0u8, 1] {
            let c = cfg(scheme);
            for full_width in [false, true] {
                for (composing, window) in [(false, false), (true, false), (false, true), (true, true)] {
                    assert!(
                        !may_eat(&c, composing, window, full_width, k),
                        "scheme={scheme} fw={full_width} comp={composing} win={window}"
                    );
                }
            }
        }
    }

    #[test]
    fn keypad_hotkey_and_nav_keys_strict_modifier_gating() {
        let p = plain();
        // Ctrl+Alt+, matches with or without CapsLock, never with Shift or Win, never other VKs.
        assert!(is_keypad_hotkey(VK_OEM_COMMA, Mods { ctrl: true, alt: true, ..p }));
        assert!(is_keypad_hotkey(VK_OEM_COMMA, Mods { ctrl: true, alt: true, caps: true, ..p }));
        assert!(!is_keypad_hotkey(VK_OEM_COMMA, Mods { ctrl: true, alt: true, shift: true, ..p }));
        assert!(!is_keypad_hotkey(VK_OEM_COMMA, Mods { ctrl: true, alt: true, win: true, ..p }));
        assert!(!is_keypad_hotkey(VK_OEM_COMMA, Mods { ctrl: true, ..p }));
        assert!(!is_keypad_hotkey(VK_OEM_COMMA, Mods { alt: true, ..p }));
        assert!(!is_keypad_hotkey(VK_G, Mods { ctrl: true, alt: true, ..p }));

        // Nav keys match unmodified (and Shift+Tab only), and NEVER eat Alt+Tab / Ctrl+Tab / Ctrl+Enter / Win+Left / Shift+Enter.
        assert!(matches!(keypad_nav_key(0x25, p), Some(KeypadNavKey::Left)));
        assert!(matches!(keypad_nav_key(0x27, p), Some(KeypadNavKey::Right)));
        assert!(matches!(keypad_nav_key(0x26, p), Some(KeypadNavKey::Up)));
        assert!(matches!(keypad_nav_key(0x28, p), Some(KeypadNavKey::Down)));
        assert!(matches!(keypad_nav_key(0x09, p), Some(KeypadNavKey::NextCategory)));
        assert!(matches!(keypad_nav_key(0x09, Mods { shift: true, ..p }), Some(KeypadNavKey::PrevCategory)));
        assert!(matches!(keypad_nav_key(0x21, p), Some(KeypadNavKey::PrevPage)));
        assert!(matches!(keypad_nav_key(0x22, p), Some(KeypadNavKey::NextPage)));
        assert!(matches!(keypad_nav_key(0x20, p), Some(KeypadNavKey::NextPage)));
        assert!(keypad_nav_key(0x20, Mods { shift: true, ..p }).is_none(), "Shift+Space is the full-width shortcut");
        assert!(matches!(keypad_nav_key(0xC0, p), Some(KeypadNavKey::Pin)));
        // Every character key has a slot of its own, the one `map_key` names the same character for; Shift and Caps Lock change nothing.
        for (i, cap) in shanjie_win_proto::symbols::KEYPAD_ROWS.concat().chars().enumerate() {
            let vk = (0u32..256)
                .find(|&v| map_key(v, p, false).is_some_and(|k| k.kind == KIND_CHAR && k.ch == cap.to_ascii_lowercase() as u32))
                .expect("a key types it");
            for m in [p, Mods { shift: true, ..p }, Mods { caps: true, ..p }] {
                assert!(matches!(keypad_nav_key(vk, m), Some(KeypadNavKey::Slot(s)) if s == i), "{cap}");
            }
            for m in [Mods { ctrl: true, ..p }, Mods { alt: true, ..p }, Mods { win: true, ..p }] {
                assert!(keypad_nav_key(vk, m).is_none(), "a shortcut with {cap} is the app's");
            }
        }
        for vk in [0x08, 0x2E, 0x24, 0x23, 0x60, 0x6E, 0x70] {
            assert!(keypad_nav_key(vk, p).is_none(), "Backspace, Delete, Home, End, the numeric keypad and F1 are not the keypad's: {vk:#x}");
        }
        assert!(matches!(keypad_nav_key(0x0D, p), Some(KeypadNavKey::Enter)));
        assert!(matches!(keypad_nav_key(0x1B, p), Some(KeypadNavKey::Escape)));
        // CapsLock does not block keypad navigation.
        assert!(matches!(keypad_nav_key(0x0D, Mods { caps: true, ..p }), Some(KeypadNavKey::Enter)));

        // Forbidden system/app chords MUST return None (`[F3]`).
        assert!(keypad_nav_key(0x09, Mods { alt: true, ..p }).is_none(), "Alt+Tab must pass");
        assert!(keypad_nav_key(0x09, Mods { ctrl: true, ..p }).is_none(), "Ctrl+Tab must pass");
        assert!(keypad_nav_key(0x09, Mods { ctrl: true, shift: true, ..p }).is_none(), "Ctrl+Shift+Tab must pass");
        assert!(keypad_nav_key(0x0D, Mods { ctrl: true, ..p }).is_none(), "Ctrl+Enter must pass");
        assert!(keypad_nav_key(0x0D, Mods { shift: true, ..p }).is_none(), "Shift+Enter must pass");
        assert!(keypad_nav_key(0x25, Mods { win: true, ..p }).is_none(), "Win+Left must pass");
        assert!(keypad_nav_key(0x27, Mods { alt: true, ..p }).is_none(), "Alt+Right must pass");
        assert!(keypad_nav_key(0x1B, Mods { shift: true, ..p }).is_none(), "Shift+Esc must pass");
        assert!(keypad_nav_key(0x1B, Mods { ctrl: true, ..p }).is_none(), "Ctrl+Esc must pass");
    }
}
