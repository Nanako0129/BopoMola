//! IBus key event to `ShanjieKey` (LINUX-C1 §2.2 item 3; docs/spec/linux.md §3).
//! The zhuyin layout is physical, so the character comes from the evdev key code (the keycap on a US keyboard without Shift), never
//! from the keysym, which follows the user's XKB layout and Shift. Special keys come from the keysym. Pure functions, tested on every
//! platform. `Key` holds a typed character, so nothing here derives `Debug` (R2).

pub use shanjie_win_proto::Key;

pub const KIND_CHAR: u32 = 1;
pub const KIND_LEFT: u32 = 7;
pub const KIND_RIGHT: u32 = 8;
pub const KIND_UP: u32 = 9;
pub const KIND_DOWN: u32 = 10;
pub const MOD_SHIFT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_CAPS: u32 = 16;

/// IBus modifier bits (`IBusModifierType`).
pub const IBUS_SHIFT_MASK: u32 = 1 << 0;
pub const IBUS_LOCK_MASK: u32 = 1 << 1;
pub const IBUS_CONTROL_MASK: u32 = 1 << 2;
pub const IBUS_MOD1_MASK: u32 = 1 << 3; // Alt
/// AltGr (ISO_Level3_Shift) on XKB layouts that have it: AltGr+key types that layout's third-level character, as on Windows.
pub const IBUS_MOD5_MASK: u32 = 1 << 7;
/// Super on the usual XKB maps. GNOME Shell sends Super+Space with only this bit (state 0x40, IBus bus capture on GNOME 51),
/// not `IBUS_SUPER_MASK`, so without it Super+Space reached the core as Space.
pub const IBUS_MOD4_MASK: u32 = 1 << 6;
pub const IBUS_SUPER_MASK: u32 = 1 << 26;
pub const IBUS_HYPER_MASK: u32 = 1 << 27;
pub const IBUS_META_MASK: u32 = 1 << 28;
pub const IBUS_RELEASE_MASK: u32 = 1 << 30;

/// Keysym -> core kind (shanjie.h: 2 SPACE .. 15 PAGE_DOWN). Page Up/Down are mapped only while the candidate window is open.
const SPECIAL: [(u32, u32); 14] = [
    (0x0020, 2),  // space
    (0xff0d, 3),  // Return
    (0xff8d, 3),  // KP_Enter
    (0xff08, 4),  // BackSpace
    (0xffff, 5),  // Delete
    (0xff1b, 6),  // Escape
    (0xff51, 7),  // Left
    (0xff53, 8),  // Right
    (0xff52, 9),  // Up
    (0xff54, 10), // Down
    (0xff50, 11), // Home
    (0xff57, 12), // End
    (0xff09, 13), // Tab
    (0xfe20, 13), // ISO_Left_Tab (Shift+Tab)
];
const XK_PAGE_UP: u32 = 0xff55;
const XK_PAGE_DOWN: u32 = 0xff56;
const KIND_PAGE_UP: u32 = 14;
const KIND_PAGE_DOWN: u32 = 15;

/// evdev key code -> US keycap without Shift (linux/input-event-codes.h). Space is a special key, not here.
fn keycap(code: u32) -> Option<char> {
    const ROW1: &str = "1234567890-="; // KEY_1 (2) .. KEY_EQUAL (13)
    const ROW2: &str = "qwertyuiop[]"; // KEY_Q (16) .. KEY_RIGHTBRACE (27)
    const ROW3: &str = "asdfghjkl;'`"; // KEY_A (30) .. KEY_GRAVE (41)
    const ROW4: &str = "zxcvbnm,./"; // KEY_Z (44) .. KEY_SLASH (53)
    let pick = |row: &str, first: u32| row.chars().nth((code - first) as usize);
    match code {
        2..=13 => pick(ROW1, 2),
        16..=27 => pick(ROW2, 16),
        30..=41 => pick(ROW3, 30),
        43 => Some('\\'), // KEY_BACKSLASH
        44..=53 => pick(ROW4, 44),
        _ => None,
    }
}

/// `None`: the key goes to the app untouched (a release, Alt/AltGr/Super/Hyper/Meta held, or a key outside the tables).
/// `window_open`: the candidate window is open (`candidate_selected >= 0`); only then are Page Up and Page Down the core's.
pub fn map_key(keyval: u32, keycode: u32, state: u32, window_open: bool) -> Option<Key> {
    let passthrough =
        IBUS_RELEASE_MASK | IBUS_MOD1_MASK | IBUS_MOD4_MASK | IBUS_MOD5_MASK | IBUS_SUPER_MASK | IBUS_HYPER_MASK | IBUS_META_MASK;
    if state & passthrough != 0 {
        return None;
    }
    let mut modifiers = 0;
    if state & IBUS_SHIFT_MASK != 0 {
        modifiers |= MOD_SHIFT;
    }
    if state & IBUS_CONTROL_MASK != 0 {
        modifiers |= MOD_CONTROL;
    }
    if state & IBUS_LOCK_MASK != 0 {
        modifiers |= MOD_CAPS;
    }
    if let Some(&(_, kind)) = SPECIAL.iter().find(|&&(k, _)| k == keyval) {
        return Some(Key { kind, ch: 0, modifiers });
    }
    if window_open && (keyval == XK_PAGE_UP || keyval == XK_PAGE_DOWN) && modifiers == 0 {
        let kind = if keyval == XK_PAGE_UP { KIND_PAGE_UP } else { KIND_PAGE_DOWN };
        return Some(Key { kind, ch: 0, modifiers });
    }
    let c = keycap(keycode)?;
    Some(Key { kind: KIND_CHAR, ch: u32::from(c), modifiers })
}

/// The key while the entry's flag is English and a composition exists (docs/keys-and-composition.md §9.2): a printable key without
/// Control, Alt, AltGr, Super, Hyper, Meta or Caps Lock is the character the layout made of it (`Shift+1` is `!`, a Dvorak `d` is
/// `d`), sent as a plain char key without `MOD_SHIFT`; every other key maps as in Chinese mode.
pub fn map_key_english(keyval: u32, keycode: u32, state: u32, window_open: bool) -> Option<Key> {
    let not_plain = IBUS_RELEASE_MASK | IBUS_CONTROL_MASK | IBUS_LOCK_MASK | IBUS_MOD1_MASK | IBUS_MOD4_MASK | IBUS_MOD5_MASK | IBUS_SUPER_MASK | IBUS_HYPER_MASK | IBUS_META_MASK;
    if state & not_plain == 0 && (0x21..=0x7e).contains(&keyval) {
        return Some(Key { kind: KIND_CHAR, ch: keyval, modifiers: 0 });
    }
    map_key(keyval, keycode, state, window_open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_mid_composition_sends_the_layouts_character_without_shift() {
        let e = |keyval, code, state| map_key_english(keyval, code, state, false).map(|k| (k.kind, char::from_u32(k.ch).unwrap_or('?'), k.modifiers));
        // Shift+1 on a US layout: keysym '!' on the 1 key (code 2): '!' and no MOD_SHIFT (Chinese mode would send keycap '1' with Shift).
        assert_eq!(e(u32::from('!'), 2, IBUS_SHIFT_MASK), Some((KIND_CHAR, '!', 0)));
        assert_eq!(e(u32::from('H'), 35, IBUS_SHIFT_MASK), Some((KIND_CHAR, 'H', 0)));
        assert_eq!(e(u32::from('h'), 35, 0), Some((KIND_CHAR, 'h', 0)));
        // A Dvorak user pressing the physical h key types 'd', not the zhuyin key.
        assert_eq!(e(u32::from('d'), 35, 0), Some((KIND_CHAR, 'd', 0)));
        assert_eq!(e(0x7e, 41, IBUS_SHIFT_MASK), Some((KIND_CHAR, '~', 0)));
        assert_eq!(e(0x21, 2, IBUS_SHIFT_MASK | IBUS_MOD1_MASK), None); // Alt held: the app's
    }

    #[test]
    fn english_mid_composition_leaves_other_keys_to_the_chinese_mapping() {
        let k = |keyval, code, state| map_key_english(keyval, code, state, false).map(|k| (k.kind, k.modifiers));
        assert_eq!(k(0x20, 57, 0), Some((2, 0))); // space is the composition's key
        assert_eq!(k(0xff0d, 28, 0), Some((3, 0))); // Enter
        assert_eq!(k(0xff08, 14, 0), Some((4, 0))); // BackSpace
        assert_eq!(k(u32::from('h'), 35, IBUS_CONTROL_MASK), Some((KIND_CHAR, MOD_CONTROL))); // Control+h keeps the keycap and the bit
        assert_eq!(k(u32::from('h'), 35, IBUS_LOCK_MASK), Some((KIND_CHAR, MOD_CAPS))); // Caps Lock: the core's rule 1, not an English char
        assert_eq!(k(u32::from('h'), 35, IBUS_RELEASE_MASK), None);
        assert_eq!(k(u32::from('h'), 35, IBUS_SUPER_MASK), None);
        assert!(map_key_english(u32::from('l'), 38, IBUS_MOD4_MASK, false).is_none());
        assert!(map_key_english(u32::from('L'), 38, IBUS_SHIFT_MASK | IBUS_MOD4_MASK, false).is_none());
        assert_eq!(k(0x40, 16, IBUS_MOD5_MASK), None); // AltGr
        assert_eq!(map_key_english(0xff56, 109, 0, true).map(|k| k.kind), Some(KIND_PAGE_DOWN));
    }

    fn ch(keyval: u32, code: u32, state: u32) -> Option<(u32, char, u32)> {
        map_key(keyval, code, state, false).map(|k| (k.kind, char::from_u32(k.ch).unwrap_or('?'), k.modifiers))
    }

    #[test]
    fn letters_come_from_the_key_code_not_the_layout() {
        // hk4g4 (ㄘㄜˋ ㄕˋ): keycodes h 35, k 37, 4 5, g 34.
        assert!(ch(u32::from('h'), 35, 0) == Some((KIND_CHAR, 'h', 0)));
        assert!(ch(u32::from('k'), 37, 0) == Some((KIND_CHAR, 'k', 0)));
        assert!(ch(u32::from('4'), 5, 0) == Some((KIND_CHAR, '4', 0)));
        // A Dvorak user pressing the physical h key gets keysym 'd' but the keycap stays 'h'.
        assert!(ch(u32::from('d'), 35, 0) == Some((KIND_CHAR, 'h', 0)));
    }

    #[test]
    fn shifted_symbols_keep_the_unshifted_keycap_and_the_shift_bit() {
        // Shift+, (keysym '<') is the comma key with MOD_SHIFT: the core turns it into ，.
        assert!(ch(u32::from('<'), 51, IBUS_SHIFT_MASK) == Some((KIND_CHAR, ',', MOD_SHIFT)));
        assert!(ch(u32::from('?'), 53, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '/', MOD_SHIFT)));
        assert!(ch(u32::from('{'), 26, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '[', MOD_SHIFT)));
        assert!(ch(u32::from('"'), 40, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '\'', MOD_SHIFT)));
        assert!(ch(u32::from('|'), 43, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '\\', MOD_SHIFT)));
        assert!(ch(u32::from('~'), 41, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '`', MOD_SHIFT)));
        assert!(ch(u32::from('!'), 2, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '1', MOD_SHIFT)));
        assert!(ch(u32::from('('), 10, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '9', MOD_SHIFT)));
        assert!(ch(u32::from(')'), 11, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '0', MOD_SHIFT)));
        assert!(ch(u32::from(':'), 39, IBUS_SHIFT_MASK) == Some((KIND_CHAR, ';', MOD_SHIFT)));
        assert!(ch(u32::from('>'), 52, IBUS_SHIFT_MASK) == Some((KIND_CHAR, '.', MOD_SHIFT)));
    }

    #[test]
    fn every_keycap_of_the_four_rows_maps() {
        let all: String = (0..=60).filter_map(keycap).collect();
        assert_eq!(all, "1234567890-=qwertyuiop[]asdfghjkl;'`\\zxcvbnm,./");
    }

    #[test]
    fn special_keys_and_modifiers() {
        let k = map_key(0xff0d, 28, 0, false).map(|k| (k.kind, k.modifiers));
        assert!(k == Some((3, 0)));
        let k = map_key(0x20, 57, IBUS_SHIFT_MASK, false).map(|k| (k.kind, k.modifiers));
        assert!(k == Some((2, MOD_SHIFT)));
        let k = map_key(0xff54, 108, 0, false).map(|k| k.kind);
        assert!(k == Some(10));
        let k = map_key(u32::from('a'), 30, IBUS_CONTROL_MASK | IBUS_LOCK_MASK, false).map(|k| k.modifiers);
        assert!(k == Some(MOD_CONTROL | MOD_CAPS));
    }

    #[test]
    fn releases_alt_super_and_unknown_keys_go_to_the_app() {
        assert!(map_key(u32::from('h'), 35, IBUS_RELEASE_MASK, false).is_none());
        assert!(map_key(u32::from('h'), 35, IBUS_MOD1_MASK, false).is_none());
        assert!(map_key(u32::from('h'), 35, IBUS_SUPER_MASK, false).is_none());
        // Super+Space as GNOME Shell sends it (Mod4 only): the switch shortcut, not a Space for the core.
        assert!(map_key(0x20, 57, IBUS_MOD4_MASK, false).is_none());
        // AltGr+q on a German layout is '@' (keysym 0x40) with Mod5: the app gets it, not ㄆ.
        assert!(map_key(0x40, 16, IBUS_MOD5_MASK, false).is_none());
        assert!(map_key(0xffbe, 59, 0, false).is_none()); // F1
    }

    #[test]
    fn page_keys_only_while_the_window_is_open() {
        assert!(map_key(XK_PAGE_DOWN, 109, 0, false).is_none());
        assert!(map_key(XK_PAGE_DOWN, 109, 0, true).map(|k| k.kind) == Some(KIND_PAGE_DOWN));
        assert!(map_key(XK_PAGE_UP, 104, IBUS_SHIFT_MASK, true).is_none());
    }
}
