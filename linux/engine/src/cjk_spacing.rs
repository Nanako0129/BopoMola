//! Memory-only CJK-ASCII automatic spacing (`CjkSpacing`, docs/spec/english-mixed.md §9; docs/spec/linux.md).
//!
//! Security & privacy invariants:
//! - STRICTLY ZERO surrounding-text reads (`active_surrounding_text == false` on IBus; zero `GetText` on fcitx5):
//!   tracks only the 4-state `LastCharKind` enum (R2: zero characters ever stored).
//! - Fail-closed program normalization for fcitx5 (`is_excluded_commit_program`, `is_excluded_ascii_program`):
//!   invalid UTF-8, control chars, U+2028/U+2029, empty leaf after `/` or `\`, and empty stem after `.desktop`
//!   all fail closed (`true` = excluded); empty `""` allows commit spacing and excludes ASCII passthrough.

use crate::keys;
use crate::privacy::Program;
use shanjie_win_proto::wipe::Wipe;

/// `IBUS_INPUT_PURPOSE_TERMINAL` (`src/ibustypes.h`).
pub const PURPOSE_TERMINAL: u32 = 10;

const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;

const XK_KP_0: u32 = 0xffb0;
const XK_KP_9: u32 = 0xffb9;
const XK_KP_MULTIPLY: u32 = 0xffaa;
const XK_KP_ADD: u32 = 0xffab;
const XK_KP_SEPARATOR: u32 = 0xffac;
const XK_KP_SUBTRACT: u32 = 0xffad;
const XK_KP_DECIMAL: u32 = 0xffae;
const XK_KP_DIVIDE: u32 = 0xffaf;
const XK_KP_EQUAL: u32 = 0xffbd;

/// Memory-only classification of the character immediately before the caret.
/// Holds no character values (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LastCharKind {
    #[default]
    Unknown,
    Han,
    Ascii,
    Other,
}

/// Returns `true` for CJK unified ideographs matching `core/src/learn.rs::is_han`,
/// `CJKSpacing.swift`, and `windows/tip/src/cjk_spacing.rs`.
pub fn is_han_scalar(c: char) -> bool {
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

fn is_variation_selector(c: char) -> bool {
    matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF)
}

fn char_kind(c: char) -> LastCharKind {
    if c.is_ascii() {
        if c.is_ascii_alphanumeric() {
            LastCharKind::Ascii
        } else {
            LastCharKind::Other
        }
    } else if is_han_scalar(c) {
        LastCharKind::Han
    } else {
        LastCharKind::Other
    }
}

fn needs_space(a: LastCharKind, b: LastCharKind) -> bool {
    (a == LastCharKind::Han && b == LastCharKind::Ascii) || (a == LastCharKind::Ascii && b == LastCharKind::Han)
}

/// Inserts spaces at both the leading boundary against `prev` and every internal `Han <-> Ascii` boundary in `text`,
/// returning `(spaced_text, trailing_kind)` without modifying empty strings or trailing non-boundary text.
pub fn apply_str(prev: LastCharKind, text: &str) -> (String, LastCharKind) {
    let mut out = String::with_capacity(text.len() * 2 + 1);
    let mut last = prev;
    for c in text.chars() {
        if is_variation_selector(c) {
            out.push(c);
            continue;
        }
        let k = char_kind(c);
        if needs_space(last, k) {
            out.push(' ');
        }
        out.push(c);
        last = k;
    }
    (out, last)
}

/// UTF-16 wrapper of [`apply_str`]. The copies made on the way are zeroed (R2).
pub fn apply_utf16(prev: LastCharKind, commit_utf16: &[u16]) -> (Vec<u16>, LastCharKind) {
    let mut text = String::with_capacity(commit_utf16.len() * 3);
    text.extend(char::decode_utf16(commit_utf16.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
    let (mut spaced, next) = apply_str(prev, &text);
    // Never fewer bytes than UTF-16 units, so it does not grow.
    let mut out = Vec::with_capacity(spaced.len());
    if spaced == text {
        out.extend_from_slice(commit_utf16);
    } else {
        out.extend(spaced.encode_utf16());
    }
    text.wipe();
    spaced.wipe();
    (out, next)
}

/// Gated commit-spacing helper for UTF-8 commit strings (IBus).
/// When `!spacing_on || blocked`, returns `text` verbatim and resets `last_kind` to `Unknown`.
pub fn apply_commit_str(text: &str, spacing_on: bool, blocked: bool, last_kind: &mut LastCharKind) -> String {
    if !spacing_on || blocked {
        *last_kind = LastCharKind::Unknown;
        return text.to_string();
    }
    if text.is_empty() {
        return String::new();
    }
    let (spaced, next) = apply_str(*last_kind, text);
    *last_kind = next;
    spaced
}

/// Gated commit-spacing helper for UTF-16 commit slices (fcitx5).
/// When `!spacing_on || blocked`, returns `commit_utf16` verbatim and resets `last_kind` to `Unknown`.
pub fn apply_commit_utf16(commit_utf16: &[u16], spacing_on: bool, blocked: bool, last_kind: &mut LastCharKind) -> Vec<u16> {
    if !spacing_on || blocked {
        *last_kind = LastCharKind::Unknown;
        return commit_utf16.to_vec();
    }
    if commit_utf16.is_empty() {
        return Vec::new();
    }
    let (spaced, next) = apply_utf16(*last_kind, commit_utf16);
    *last_kind = next;
    spaced
}

/// Returns `true` for `XK_Shift_L` (`0xffe1`) or `XK_Shift_R` (`0xffe2`).
pub fn is_shift_keysym(keyval: u32) -> bool {
    matches!(keyval, XK_SHIFT_L | XK_SHIFT_R)
}

/// Returns `true` when any non-Shift modifier (`Ctrl`, `Alt`, `AltGr`/`Mod5`, `Super`/`Mod4`, `Hyper`, `Meta`) is set.
pub fn has_non_shift_mod(ibus_state: u32) -> bool {
    ibus_state
        & (keys::IBUS_CONTROL_MASK
            | keys::IBUS_MOD1_MASK
            | keys::IBUS_MOD4_MASK
            | keys::IBUS_MOD5_MASK
            | keys::IBUS_SUPER_MASK
            | keys::IBUS_HYPER_MASK
            | keys::IBUS_META_MASK)
        != 0
}

/// Strict `A-Za-z0-9` single-key check for `english && !composing` and Rule 21 when `last_char_kind == Han`.
/// Accepts ASCII letters `A-Za-z`, unshifted digits `0-9`, and unshifted keypad `KP_0..=KP_9`.
/// Rejects `Release`, `Ctrl`, `Alt`, `AltGr`/`Mod5`, `Super`/`Mod4`, `Hyper`, `Meta`, `CapsLock`,
/// `Shift+digit`, `Shift+KP`, punctuation, space, and navigation keys.
pub fn strict_ascii_alnum(keyval: u32, ibus_state: u32) -> Option<char> {
    if ibus_state & (keys::IBUS_RELEASE_MASK | keys::IBUS_LOCK_MASK) != 0 || has_non_shift_mod(ibus_state) {
        return None;
    }
    if (0x41..=0x5A).contains(&keyval) || (0x61..=0x7A).contains(&keyval) {
        return char::from_u32(keyval);
    }
    let shift = ibus_state & keys::IBUS_SHIFT_MASK != 0;
    if (0x30..=0x39).contains(&keyval) {
        if shift {
            return None;
        }
        return char::from_u32(keyval);
    }
    if (XK_KP_0..=XK_KP_9).contains(&keyval) {
        if shift {
            return None;
        }
        return char::from_u32(keyval - XK_KP_0 + u32::from(b'0'));
    }
    None
}

fn is_ascii_punct_keysym(keyval: u32) -> bool {
    (0x21..=0x7E).contains(&keyval)
        && !(0x30..=0x39).contains(&keyval)
        && !(0x41..=0x5A).contains(&keyval)
        && !(0x61..=0x7A).contains(&keyval)
}

fn is_keypad_op_keysym(keyval: u32) -> bool {
    matches!(
        keyval,
        XK_KP_MULTIPLY
            | XK_KP_ADD
            | XK_KP_SEPARATOR
            | XK_KP_SUBTRACT
            | XK_KP_DECIMAL
            | XK_KP_DIVIDE
            | XK_KP_EQUAL
    )
}

/// Updates `LastCharKind` when a key passes directly through to the application (`!composing`).
/// - Strict `A-Za-z0-9` (main row or unshifted keypad `0-9`, no `Ctrl`/`Alt`/`AltGr`/`Super`/`Hyper`/`Meta`/`CapsLock`) -> `Ascii`
/// - Space, ASCII punctuation, or unshifted keypad operators (`* + , - . / =`, incl. `KP_Equal` `0xffbd` and `KP_Separator` `0xffac`) -> `Other`
/// - Releases, shortcuts, navigation, Enter, Tab, BackSpace, Delete, CapsLock letters, `Shift+KP`, and everything else -> `Unknown`
pub fn passthrough_next_kind(keyval: u32, ibus_state: u32) -> LastCharKind {
    if ibus_state & keys::IBUS_RELEASE_MASK != 0 || has_non_shift_mod(ibus_state) {
        return LastCharKind::Unknown;
    }
    if strict_ascii_alnum(keyval, ibus_state).is_some() {
        return LastCharKind::Ascii;
    }
    let shift = ibus_state & keys::IBUS_SHIFT_MASK != 0;
    if keyval == 0x20 || is_ascii_punct_keysym(keyval) || (is_keypad_op_keysym(keyval) && !shift) {
        return LastCharKind::Other;
    }
    LastCharKind::Unknown
}

/// Formats a single injected ASCII alphanumeric character (`" <ch>"` when `*last_kind == Han` and `!blocked`)
/// and updates `last_kind` accordingly. When `blocked`, resets `last_kind = Unknown` and returns `<ch>` verbatim.
pub fn spaced_ascii_str(ch: char, blocked: bool, last_kind: &mut LastCharKind) -> String {
    if blocked {
        *last_kind = LastCharKind::Unknown;
        return ch.to_string();
    }
    let mut out = String::with_capacity(1 + ch.len_utf8());
    if *last_kind == LastCharKind::Han && ch.is_ascii_alphanumeric() {
        out.push(' ');
    }
    out.push(ch);
    *last_kind = char_kind(ch);
    out
}

/// UTF-16 wrapper of [`spaced_ascii_str`] for fcitx5 synthetic commits.
pub fn spaced_ascii_utf16(ch: char, blocked: bool, last_kind: &mut LastCharKind) -> Vec<u16> {
    spaced_ascii_str(ch, blocked, last_kind).encode_utf16().collect()
}

/// Returns `true` when IBus `ContentType` purpose is `IBUS_INPUT_PURPOSE_TERMINAL` (`10`).
pub fn is_terminal_purpose(purpose: u32) -> bool {
    purpose == PURPOSE_TERMINAL
}

/// Terminals and code editors excluded from `CjkSpacing` on Linux (fcitx5 `program()`, lowercase ASCII).
/// Covers short binary names as well as Flatpak / Wayland reverse-DNS app IDs. `kate` is intentionally NOT excluded.
pub const LINUX_EXCLUDED_APPS: &[&str] = &[
    // Terminals
    "konsole",
    "org.kde.konsole",
    "gnome-terminal",
    "gnome-terminal-server",
    "org.gnome.terminal",
    "kgx",
    "org.gnome.console",
    "ptyxis",
    "app.devsuite.ptyxis",
    "xfce4-terminal",
    "mate-terminal",
    "lxterminal",
    "qterminal",
    "tilix",
    "terminator",
    "guake",
    "yakuake",
    "alacritty",
    "com.alacritty.alacritty",
    "kitty",
    "net.kovidgoyal.kitty",
    "wezterm",
    "wezterm-gui",
    "org.wezfurlong.wezterm",
    "foot",
    "footclient",
    "ghostty",
    "com.mitchellh.ghostty",
    "xterm",
    "uxterm",
    "urxvt",
    "rxvt",
    "st",
    "rio",
    "contour",
    "warp-terminal",
    "hyper",
    "tabby",
    // Code editors & IDEs
    "code",
    "code-oss",
    "code-insiders",
    "com.visualstudio.code",
    "com.visualstudio.code-insiders",
    "codium",
    "com.vscodium.codium",
    "cursor",
    "windsurf",
    "zed",
    "zed-editor",
    "dev.zed.zed",
    "sublime_text",
    "subl",
    "com.sublimetext.three",
    "com.sublimetext.four",
    "nvim",
    "neovim",
    "neovide",
    "vim",
    "gvim",
    "emacs",
    "gnuemacs",
    "helix",
    "hx",
    "obsidian",
    "md.obsidian.obsidian",
    "eclipse",
    "netbeans",
    "android-studio",
    "studio",
    "clion",
    "pycharm",
    "idea",
    "goland",
    "rustrover",
    "webstorm",
    "phpstorm",
    "rider",
    "datagrip",
    "rubymine",
];

fn matches_excluded_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    LINUX_EXCLUDED_APPS.contains(&lower.as_str())
        || lower.starts_with("jetbrains-")
        || lower.starts_with("com.jetbrains.")
        || crate::privacy::is_password_manager(&lower)
}

fn is_excluded_program_inner(program: &[u8], exclude_empty: bool) -> bool {
    match Program::parse(program) {
        Program::Empty => exclude_empty,
        Program::Malformed => true, // Fail-closed.
        named => named.any(matches_excluded_name),
    }
}

/// Returns `true` if commit-level `CjkSpacing` must be suppressed for fcitx5 `program`.
/// Empty `""` returns `false` (commit spacing still allowed when an app omits its name).
pub fn is_excluded_commit_program(program: &[u8]) -> bool {
    is_excluded_program_inner(program, false)
}

/// Returns `true` if English-mode / Rule-21 passthrough `CjkSpacing` must be suppressed for fcitx5 `program`.
/// Empty `""` returns `true` (fail-closed per docs/spec/english-mixed.md §9).
pub fn is_excluded_ascii_program(program: &[u8]) -> bool {
    is_excluded_program_inner(program, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_handles_internal_leading_and_variation_selector_boundaries() {
        assert_eq!(apply_str(LastCharKind::Unknown, "我用GPT寫"), ("我用 GPT 寫".to_string(), LastCharKind::Han));
        assert_eq!(apply_str(LastCharKind::Unknown, "2026年"), ("2026 年".to_string(), LastCharKind::Han));
        assert_eq!(apply_str(LastCharKind::Unknown, "2026下午3點"), ("2026 下午 3 點".to_string(), LastCharKind::Han));
        assert_eq!(apply_str(LastCharKind::Han, "GPT"), (" GPT".to_string(), LastCharKind::Ascii));
        assert_eq!(apply_str(LastCharKind::Ascii, "中文"), (" 中文".to_string(), LastCharKind::Han));
        assert_eq!(apply_str(LastCharKind::Other, "中文"), ("中文".to_string(), LastCharKind::Han));
        assert_eq!(apply_str(LastCharKind::Other, "GPT"), ("GPT".to_string(), LastCharKind::Ascii));
        assert_eq!(apply_str(LastCharKind::Han, " "), (" ".to_string(), LastCharKind::Other));
        assert_eq!(apply_str(LastCharKind::Ascii, "，"), ("，".to_string(), LastCharKind::Other));
        assert_eq!(apply_str(LastCharKind::Han, ""), (String::new(), LastCharKind::Han));

        // Han + variation selector keeps Han on both sides.
        assert_eq!(apply_str(LastCharKind::Unknown, "\u{845B}\u{E0100}a"), ("\u{845B}\u{E0100} a".to_string(), LastCharKind::Ascii));
        assert_eq!(apply_str(LastCharKind::Unknown, "a\u{845B}\u{E0100}"), ("a \u{845B}\u{E0100}".to_string(), LastCharKind::Han));
        assert_eq!(apply_str(LastCharKind::Unknown, "\u{3007}a"), ("\u{3007} a".to_string(), LastCharKind::Ascii));

        // UTF-16 wrapper parity.
        let utf16_in: Vec<u16> = "我用GPT寫".encode_utf16().collect();
        let (utf16_out, kind) = apply_utf16(LastCharKind::Unknown, &utf16_in);
        assert_eq!(String::from_utf16_lossy(&utf16_out), "我用 GPT 寫");
        assert_eq!(kind, LastCharKind::Han);
    }

    #[test]
    fn gated_commit_and_spaced_ascii_helpers_respect_flags_and_block() {
        let mut kind = LastCharKind::Han;
        assert_eq!(apply_commit_str("GPT", true, false, &mut kind), " GPT");
        assert_eq!(kind, LastCharKind::Ascii);

        // Disabled resets to Unknown and returns verbatim.
        assert_eq!(apply_commit_str("中文", false, false, &mut kind), "中文");
        assert_eq!(kind, LastCharKind::Unknown);

        // Blocked resets to Unknown and returns verbatim.
        kind = LastCharKind::Han;
        let u16_in: Vec<u16> = "GPT".encode_utf16().collect();
        assert_eq!(apply_commit_utf16(&u16_in, true, true, &mut kind), u16_in);
        assert_eq!(kind, LastCharKind::Unknown);

        // spaced_ascii_str / spaced_ascii_utf16
        kind = LastCharKind::Han;
        assert_eq!(spaced_ascii_str('a', false, &mut kind), " a");
        assert_eq!(kind, LastCharKind::Ascii);
        kind = LastCharKind::Han;
        assert_eq!(String::from_utf16(&spaced_ascii_utf16('A', false, &mut kind)).unwrap(), " A");
        assert_eq!(kind, LastCharKind::Ascii);
        kind = LastCharKind::Han;
        assert_eq!(spaced_ascii_str('a', true, &mut kind), "a");
        assert_eq!(kind, LastCharKind::Unknown);
    }

    #[test]
    fn shift_and_non_shift_modifier_helpers() {
        assert!(is_shift_keysym(XK_SHIFT_L));
        assert!(is_shift_keysym(XK_SHIFT_R));
        assert!(!is_shift_keysym(u32::from('a')));
        assert!(!has_non_shift_mod(0));
        assert!(!has_non_shift_mod(keys::IBUS_SHIFT_MASK));
        assert!(!has_non_shift_mod(keys::IBUS_LOCK_MASK));
        for m in [
            keys::IBUS_CONTROL_MASK,
            keys::IBUS_MOD1_MASK,
            keys::IBUS_MOD4_MASK,
            keys::IBUS_MOD5_MASK,
            keys::IBUS_SUPER_MASK,
            keys::IBUS_HYPER_MASK,
            keys::IBUS_META_MASK,
        ] {
            assert!(has_non_shift_mod(m), "mod {m:#x}");
        }
    }

    #[test]
    fn strict_ascii_alnum_accepts_letters_unshifted_digits_kp_and_rejects_mods() {
        assert_eq!(strict_ascii_alnum(u32::from('a'), 0), Some('a'));
        assert_eq!(strict_ascii_alnum(u32::from('Z'), keys::IBUS_SHIFT_MASK), Some('Z'));
        assert_eq!(strict_ascii_alnum(u32::from('5'), 0), Some('5'));
        assert_eq!(strict_ascii_alnum(u32::from('5'), keys::IBUS_SHIFT_MASK), None);
        assert_eq!(strict_ascii_alnum(u32::from('@'), keys::IBUS_SHIFT_MASK), None);
        assert_eq!(strict_ascii_alnum(0x20, 0), None);
        // NumLock (Mod2 = 1 << 4) does not block alnum.
        assert_eq!(strict_ascii_alnum(u32::from('a'), 1 << 4), Some('a'));

        for m in [
            keys::IBUS_RELEASE_MASK,
            keys::IBUS_LOCK_MASK,
            keys::IBUS_CONTROL_MASK,
            keys::IBUS_MOD1_MASK,
            keys::IBUS_MOD4_MASK,
            keys::IBUS_MOD5_MASK,
            keys::IBUS_SUPER_MASK,
            keys::IBUS_HYPER_MASK,
            keys::IBUS_META_MASK,
        ] {
            assert_eq!(strict_ascii_alnum(u32::from('a'), m), None, "mod {m:#x}");
            assert_eq!(strict_ascii_alnum(u32::from('5'), m), None, "digit mod {m:#x}");
        }

        // Keypad digits 0..=9
        for d in 0u32..=9 {
            let sym = XK_KP_0 + d;
            assert_eq!(strict_ascii_alnum(sym, 0), char::from_u32(u32::from(b'0') + d));
            assert_eq!(strict_ascii_alnum(sym, 1 << 4), char::from_u32(u32::from(b'0') + d));
            assert_eq!(strict_ascii_alnum(sym, keys::IBUS_SHIFT_MASK), None);
            assert_eq!(strict_ascii_alnum(sym, keys::IBUS_LOCK_MASK), None);
            assert_eq!(strict_ascii_alnum(sym, keys::IBUS_CONTROL_MASK), None);
        }
        // Keypad operators are never alnum.
        for sym in [
            XK_KP_MULTIPLY,
            XK_KP_ADD,
            XK_KP_SEPARATOR,
            XK_KP_SUBTRACT,
            XK_KP_DECIMAL,
            XK_KP_DIVIDE,
            XK_KP_EQUAL,
        ] {
            assert_eq!(strict_ascii_alnum(sym, 0), None, "kp op {sym:#x}");
        }
    }

    #[test]
    fn passthrough_next_kind_covers_alnum_punct_kp_ops_and_nav_invalidation() {
        assert_eq!(passthrough_next_kind(u32::from('a'), 0), LastCharKind::Ascii);
        assert_eq!(passthrough_next_kind(u32::from('A'), keys::IBUS_SHIFT_MASK), LastCharKind::Ascii);
        assert_eq!(passthrough_next_kind(u32::from('0'), 0), LastCharKind::Ascii);
        assert_eq!(passthrough_next_kind(XK_KP_0 + 7, 0), LastCharKind::Ascii);
        assert_eq!(passthrough_next_kind(XK_KP_0 + 7, keys::IBUS_SHIFT_MASK), LastCharKind::Unknown);

        // Space and ASCII punctuation -> Other (prevents double-spacing).
        assert_eq!(passthrough_next_kind(0x20, 0), LastCharKind::Other);
        assert_eq!(passthrough_next_kind(u32::from(','), 0), LastCharKind::Other);
        assert_eq!(passthrough_next_kind(u32::from('!'), keys::IBUS_SHIFT_MASK), LastCharKind::Other);
        assert_eq!(passthrough_next_kind(u32::from('@'), keys::IBUS_SHIFT_MASK), LastCharKind::Other);

        // SEC-6: Unshifted keypad operators including KP_Equal (0xffbd) and KP_Separator (0xffac) -> Other; shifted -> Unknown.
        for sym in [
            XK_KP_MULTIPLY,
            XK_KP_ADD,
            XK_KP_SEPARATOR,
            XK_KP_SUBTRACT,
            XK_KP_DECIMAL,
            XK_KP_DIVIDE,
            XK_KP_EQUAL,
        ] {
            assert_eq!(passthrough_next_kind(sym, 0), LastCharKind::Other, "unshifted kp op {sym:#x}");
            assert_eq!(passthrough_next_kind(sym, keys::IBUS_SHIFT_MASK), LastCharKind::Unknown, "shifted kp op {sym:#x}");
            assert_eq!(passthrough_next_kind(sym, keys::IBUS_CONTROL_MASK), LastCharKind::Unknown, "ctrl kp op {sym:#x}");
        }

        // CapsLock letters, releases, shortcuts, nav, Enter, Tab, BackSpace, Delete -> Unknown.
        assert_eq!(passthrough_next_kind(u32::from('a'), keys::IBUS_LOCK_MASK), LastCharKind::Unknown);
        assert_eq!(passthrough_next_kind(u32::from('A'), keys::IBUS_LOCK_MASK), LastCharKind::Unknown);
        assert_eq!(passthrough_next_kind(u32::from('a'), keys::IBUS_RELEASE_MASK), LastCharKind::Unknown);
        assert_eq!(passthrough_next_kind(u32::from('v'), keys::IBUS_CONTROL_MASK), LastCharKind::Unknown);
        assert_eq!(passthrough_next_kind(u32::from('a'), keys::IBUS_MOD1_MASK), LastCharKind::Unknown);
        assert_eq!(passthrough_next_kind(u32::from('a'), keys::IBUS_MOD5_MASK), LastCharKind::Unknown);
        for sym in [0xff0d, 0xff8d, 0xff08, 0xffff, 0xff1b, 0xff51, 0xff52, 0xff53, 0xff54, 0xff50, 0xff57, 0xff09, 0xfe20, 0xff55, 0xff56] {
            assert_eq!(passthrough_next_kind(sym, 0), LastCharKind::Unknown, "nav/ctrl {sym:#x}");
        }
    }

    #[test]
    fn terminal_purpose_and_sec5_program_exclusions_fail_closed() {
        assert!(is_terminal_purpose(10));
        assert!(!is_terminal_purpose(0));
        assert!(!is_terminal_purpose(8));

        // kate must NOT be excluded.
        assert!(!is_excluded_commit_program(b"kate"));
        assert!(!is_excluded_ascii_program(b"kate"));
        assert!(!is_excluded_commit_program(b"/usr/bin/kate"));
        assert!(!is_excluded_commit_program(b"org.kde.kate.desktop"));
        assert!(!is_excluded_ascii_program(b"firefox"));

        // Empty program: commit allowed, ASCII passthrough excluded.
        assert!(!is_excluded_commit_program(b""));
        assert!(is_excluded_ascii_program(b""));

        // All listed excluded apps (short + Flatpak/Wayland reverse-DNS) excluded with paths, uppercase, and .desktop suffix.
        for app in LINUX_EXCLUDED_APPS {
            assert!(is_excluded_commit_program(app.as_bytes()), "{app}");
            assert!(is_excluded_ascii_program(app.as_bytes()), "ascii {app}");
            let upper_desktop = format!("/usr/share/applications/{}.DESKTOP", app.to_ascii_uppercase());
            assert!(is_excluded_commit_program(upper_desktop.as_bytes()), "desktop {app}");
            let win_path = format!("C:\\Apps\\{app}");
            assert!(is_excluded_commit_program(win_path.as_bytes()), "backslash {app}");
        }
        assert!(is_excluded_commit_program(b"app.devsuite.ptyxis"));
        assert!(is_excluded_commit_program(b"org.kde.konsole.desktop"));
        assert!(is_excluded_commit_program(b"com.mitchellh.ghostty"));

        // JetBrains prefixes.
        assert!(is_excluded_commit_program(b"jetbrains-idea"));
        assert!(is_excluded_commit_program(b"JetBrains-RustRover.desktop"));
        assert!(is_excluded_commit_program(b"com.jetbrains.PyCharm-Professional"));
        assert!(is_excluded_ascii_program(b"/opt/bin/com.jetbrains.CLion.desktop"));

        // Password managers (including reverse-DNS IDs ending in `.desktop` such as `com.bitwarden.desktop`).
        for pm in crate::privacy::PASSWORD_MANAGERS {
            assert!(is_excluded_commit_program(pm.as_bytes()), "pm {pm}");
            let upper = format!("{}.desktop", pm.to_ascii_uppercase());
            assert!(is_excluded_commit_program(upper.as_bytes()), "pm upper {pm}");
        }
        assert!(is_excluded_commit_program(b"com.bitwarden.desktop"));
        assert!(is_excluded_commit_program(b"com.bitwarden.desktop.desktop"));
        assert!(!is_excluded_commit_program(b"org.telegram.desktop"));

        // SEC-5 fail-closed cases: invalid UTF-8, control chars, U+2028/U+2029, trailing slash, bare .desktop.
        assert!(is_excluded_commit_program(b"\xff\xfe"));
        assert!(is_excluded_ascii_program(b"\xff"));
        assert!(is_excluded_commit_program(b"kate\n"));
        assert!(is_excluded_commit_program(b"kate\x00"));
        assert!(is_excluded_commit_program(b"kate\t"));
        assert!(is_excluded_commit_program("kate\u{2028}".as_bytes()));
        assert!(is_excluded_commit_program("kate\u{2029}".as_bytes()));
        assert!(is_excluded_commit_program(b"/usr/bin/"));
        assert!(is_excluded_commit_program(b"\\"));
        assert!(is_excluded_commit_program(b".desktop"));
        assert!(is_excluded_commit_program(b"/usr/share/applications/.DESKTOP"));

        // Multi-byte UTF-8 names >= 8 bytes without .desktop must never panic on suffix slicing.
        assert!(!is_excluded_commit_program("文字編輯器測試".as_bytes()));
        assert!(!is_excluded_commit_program("文字編輯器.desktop".as_bytes()));
    }
}
