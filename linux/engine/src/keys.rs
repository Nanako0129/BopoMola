//! IBus key event to `ShanjieKey` (LINUX-C1 §2.2 item 3; docs/spec/linux.md §3).
//! The zhuyin layout is physical, so the character comes from the evdev key code (the keycap on a US keyboard without Shift), never
//! from the keysym, which follows the user's XKB layout and Shift. Special keys come from the keysym. Pure functions, tested on every
//! platform. `Key` holds a typed character, so nothing here derives `Debug` (R2).

pub use shanjie_win_proto::Key;

pub const KIND_CHAR: u32 = 1;
pub const KIND_ENTER: u32 = 3;
pub const KIND_LEFT: u32 = 7;
pub const KIND_RIGHT: u32 = 8;
pub const KIND_UP: u32 = 9;
pub const KIND_DOWN: u32 = 10;
pub const KIND_KEYPAD: u32 = 16;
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

/// Right-hand numeric keypad keysyms -> ASCII character (`NUMPAD-1`; `KP_Enter` stays in `SPECIAL`).
const KEYPAD: [(u32, char); 16] = [
    (0xffb0, '0'), // KP_0
    (0xffb1, '1'), // KP_1
    (0xffb2, '2'), // KP_2
    (0xffb3, '3'), // KP_3
    (0xffb4, '4'), // KP_4
    (0xffb5, '5'), // KP_5
    (0xffb6, '6'), // KP_6
    (0xffb7, '7'), // KP_7
    (0xffb8, '8'), // KP_8
    (0xffb9, '9'), // KP_9
    (0xffae, '.'), // KP_Decimal
    (0xffab, '+'), // KP_Add
    (0xffad, '-'), // KP_Subtract
    (0xffaa, '*'), // KP_Multiply
    (0xffaf, '/'), // KP_Divide
    (0xffbd, '='), // KP_Equal
];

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
    if let Some(&(_, c)) = KEYPAD.iter().find(|&&(k, _)| k == keyval) {
        return Some(Key { kind: KIND_KEYPAD, ch: u32::from(c), modifiers });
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

/// Prepares a key for the core under `ShiftEnterCommitOnly` (docs/spec/keys-and-composition.md §7.1).
/// Returns `(core_key, commit_only)`:
/// - `commit_only` is true iff `enabled && composing_before && key.kind == KIND_ENTER && key.modifiers == MOD_SHIFT`.
/// - Only in Hanyu Pinyin (`layout == 3`) is `MOD_SHIFT` cleared to `0` so the core commits picked text + raw letters
///   instead of eating `Shift+Enter` without committing. Zhuyin (`0`/`1`) and Shuangpin (`2`) keep `MOD_SHIFT` intact
///   so candidate-window (`KeyScheme=1` K23) and symbol-menu (`KeyScheme=2`) rules are never altered.
pub fn shift_enter_prepare(key: Key, composing_before: bool, layout: u8, enabled: bool) -> (Key, bool) {
    let commit_only = enabled && composing_before && key.kind == KIND_ENTER && key.modifiers == MOD_SHIFT;
    let mut core_key = key;
    if commit_only && layout == 3 {
        core_key.modifiers = 0;
    }
    (core_key, commit_only)
}

/// Suppresses unhandled passthrough when `commit_only` produced a non-empty commit without a core error.
pub fn shift_enter_apply(o: &mut shanjie_win_proto::Out, commit_only: bool) {
    if commit_only && !o.commit.is_empty() && !o.core_error {
        o.handled = true;
    }
}

/// `Ctrl+Alt+G` Simplified Chinese toggle hotkey (docs/spec/linux.md §3, §4.1):
/// exact Control + Alt (`Mod1`) on `'g'`/`'G'` (`0x0067`/`0x0047`), ignoring CapsLock (`IBUS_LOCK_MASK`),
/// rejecting releases and Shift/AltGr/Super/Mod4/Hyper/Meta.
pub fn is_simplified_hotkey(keyval: u32, state: u32) -> bool {
    if state & IBUS_RELEASE_MASK != 0 {
        return false;
    }
    let relevant = IBUS_SHIFT_MASK
        | IBUS_CONTROL_MASK
        | IBUS_MOD1_MASK
        | IBUS_MOD4_MASK
        | IBUS_MOD5_MASK
        | IBUS_SUPER_MASK
        | IBUS_HYPER_MASK
        | IBUS_META_MASK;
    (state & relevant) == (IBUS_CONTROL_MASK | IBUS_MOD1_MASK)
        && matches!(keyval, 0x0067 | 0x0047)
}

/// Keysyms whose release clears the `Ctrl+Alt+G` key-repeat suppression latch
/// (`g`, `G`, `Control_L/R`, `Alt_L/R`, `Meta_L/R`; `SEC-05`).
pub fn is_simplified_hotkey_release_key(keyval: u32) -> bool {
    matches!(
        keyval,
        0x0067 | 0x0047 | 0xffe3 | 0xffe4 | 0xffe7 | 0xffe8 | 0xffe9 | 0xffea
    )
}

/// Pure `Control_L/R` or `Alt_L/R` modifier-key keysyms whose standalone key-down does not
/// move the caret or insert text, so `CjkSpacing` `last_char_kind` survives the physical
/// `Control_L -> Alt_L -> g` sequence (`SEC-05`; any subsequent non-hotkey `Ctrl+key`/`Alt+key`
/// still resets `last_char_kind = Unknown`).
pub fn is_ctrl_or_alt_keysym(keyval: u32) -> bool {
    matches!(keyval, 0xffe3 | 0xffe4 | 0xffe9 | 0xffea)
}

/// Updates `--socket` per-connection active composing context (`SEC-01`, `SEC-02`):
/// - `clear_other = true` (`ClientMsg::Key`): `ctx` is always the engine's sole owner on return, so empty preedit clears any owner.
/// - `clear_other = false` (`Pick`/`Page`/`SetAscii`/`Poll`): non-owner calls (`*composing_ctx != Some(ctx)`) return
///   `core_error: true, took_over: true, preedit: []` without touching the active owner and must never clear another `ctx`.
/// - `keep_on_core_error = true` (`Pick`/`Page`): state-preserving `rc == 2` errors return `core_error: true, took_over: false,
///   preedit: []` without resetting the active owner's composition, so `Some(ctx)` stays preserved.
pub fn update_composing_ctx(
    composing_ctx: &mut Option<u64>,
    ctx: u64,
    o: &shanjie_win_proto::Out,
    clear_other: bool,
    keep_on_core_error: bool,
) {
    if !o.preedit.is_empty() {
        *composing_ctx = Some(ctx);
    } else if clear_other {
        *composing_ctx = None;
    } else if *composing_ctx == Some(ctx) && (o.took_over || !keep_on_core_error || !o.core_error) {
        *composing_ctx = None;
    }
}

/// Calls `send` again while `busy` says its answer is the engine's `Busy` (the key was refused before it reached the core, so a
/// retry applies it once), sleeping `backoff` between tries, for at most `budget`; then returns the last answer (IBus `send_key`).
pub fn retry_busy<A, T>(
    budget: std::time::Duration,
    backoff: std::time::Duration,
    busy: impl Fn(&A) -> bool,
    mut send: impl FnMut() -> (A, T),
) -> (A, T) {
    let started = std::time::Instant::now();
    loop {
        let r = send();
        if !busy(&r.0) || started.elapsed() + backoff > budget {
            return r;
        }
        std::thread::sleep(backoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_busy_retries_until_a_real_answer_and_gives_up_at_the_budget() {
        use std::time::{Duration, Instant};
        let mut calls = 0;
        let (a, n) = retry_busy(Duration::from_millis(200), Duration::from_millis(1), |a: &&str| *a == "busy", || {
            calls += 1;
            (if calls < 3 { "busy" } else { "out" }, calls)
        });
        assert!(a == "out" && n == 3, "two Busy answers are retried, the third answer is returned");

        let started = Instant::now();
        let (a, _) = retry_busy(Duration::from_millis(30), Duration::from_millis(2), |a: &&str| *a == "busy", || ("busy", ()));
        let took = started.elapsed();
        assert_eq!(a, "busy", "a lasting Busy is returned as Busy");
        assert!(took >= Duration::from_millis(20) && took < Duration::from_millis(500), "gives up near the budget, took {took:?}");
    }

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

    #[test]
    fn keypad_keysyms_map_to_kind_keypad_in_chinese_and_english_modes() {
        for &(keysym, expected) in &KEYPAD {
            assert_eq!(ch(keysym, 82, 0), Some((KIND_KEYPAD, expected, 0)), "keysym {keysym:#x}");
            assert_eq!(
                map_key_english(keysym, 82, 0, false).map(|k| (k.kind, char::from_u32(k.ch).unwrap_or('?'), k.modifiers)),
                Some((KIND_KEYPAD, expected, 0)),
                "english keysym {keysym:#x}"
            );
            assert_eq!(ch(keysym, 82, IBUS_SHIFT_MASK), Some((KIND_KEYPAD, expected, MOD_SHIFT)));
            assert!(map_key(keysym, 82, IBUS_MOD1_MASK, false).is_none());
            assert!(map_key(keysym, 82, IBUS_RELEASE_MASK, false).is_none());
        }
        // KP_Enter stays KIND_ENTER (3), not KIND_KEYPAD.
        assert_eq!(map_key(0xff8d, 96, 0, false).map(|k| k.kind), Some(3));
    }

    #[test]
    fn ctrl_punct_eleven_keys_and_plain_space_map_cleanly() {
        // 6 Ctrl+<symbol> rule-1m keys: , . ; ' [ ] -> ， 。 ； 、 【 】
        let ctrl_six = [
            (u32::from(','), 51, ','),
            (u32::from('.'), 52, '.'),
            (u32::from(';'), 39, ';'),
            (u32::from('\''), 40, '\''),
            (u32::from('['), 26, '['),
            (u32::from(']'), 27, ']'),
        ];
        for (sym, code, cap) in ctrl_six {
            assert_eq!(ch(sym, code, IBUS_CONTROL_MASK), Some((KIND_CHAR, cap, MOD_CONTROL)), "Ctrl+{cap}");
        }
        // 5 Ctrl+Shift+<symbol> rule-1m keys: 1 / ; [ ] -> ！ ？ ： ｛ ｝
        let ctrl_shift_five = [
            (u32::from('!'), 2, '1'),
            (u32::from('?'), 53, '/'),
            (u32::from(':'), 39, ';'),
            (u32::from('{'), 26, '['),
            (u32::from('}'), 27, ']'),
        ];
        for (sym, code, cap) in ctrl_shift_five {
            assert_eq!(
                ch(sym, code, IBUS_CONTROL_MASK | IBUS_SHIFT_MASK),
                Some((KIND_CHAR, cap, MOD_CONTROL | MOD_SHIFT)),
                "Ctrl+Shift+{cap}"
            );
        }
        // Ctrl+\ stays its own rule-2 keycap with MOD_CONTROL.
        assert_eq!(ch(u32::from('\\'), 43, IBUS_CONTROL_MASK), Some((KIND_CHAR, '\\', MOD_CONTROL)));
        // Plain Space maps to KIND_SPACE (2) with ch == 0 and modifiers == 0.
        let sp = map_key(0x0020, 57, 0, false).expect("plain Space");
        assert_eq!((sp.kind, sp.ch, sp.modifiers), (2, 0, 0));
    }

    fn blank_out() -> shanjie_win_proto::Out {
        shanjie_win_proto::Out {
            config_gen: 0,
            ran: true,
            core_error: false,
            took_over: false,
            handled: false,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            preedit: vec![],
            cursor_utf16: 0,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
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
            candidates: vec![],
        }
    }

    #[test]
    fn shift_return_and_kp_enter_map_to_enter_with_shift() {
        for (sym, code) in [(0xff0d, 28), (0xff8d, 96)] {
            let zh = map_key(sym, code, IBUS_SHIFT_MASK, false).expect("zh Shift+Enter");
            assert_eq!((zh.kind, zh.ch, zh.modifiers), (KIND_ENTER, 0, MOD_SHIFT));
            let en = map_key_english(sym, code, IBUS_SHIFT_MASK, false).expect("en Shift+Enter");
            assert_eq!((en.kind, en.ch, en.modifiers), (KIND_ENTER, 0, MOD_SHIFT));
        }
    }

    #[test]
    fn shift_enter_prepare_matrix() {
        const KIND_SPACE: u32 = 2;
        for layout in 0u8..=3 {
            for enabled in [false, true] {
                for composing_before in [false, true] {
                    for mods in [0, MOD_SHIFT, MOD_SHIFT | MOD_CAPS, MOD_SHIFT | MOD_CONTROL] {
                        for (kind, ch) in [(KIND_ENTER, 0), (KIND_SPACE, 0), (KIND_CHAR, u32::from('a'))] {
                            let input = Key { kind, ch, modifiers: mods };
                            let (core_key, commit_only) = shift_enter_prepare(input, composing_before, layout, enabled);
                            let expected_commit_only =
                                enabled && composing_before && kind == KIND_ENTER && mods == MOD_SHIFT;
                            assert_eq!(commit_only, expected_commit_only);
                            assert_eq!(core_key.kind, input.kind);
                            assert_eq!(core_key.ch, input.ch);
                            let expected_mods = if expected_commit_only && layout == 3 { 0 } else { mods };
                            assert_eq!(core_key.modifiers, expected_mods);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn shift_enter_apply_rules() {
        // Flips handled false -> true iff commit_only && !commit.is_empty() && !core_error.
        let mut o = blank_out();
        o.commit = "測試".encode_utf16().collect();
        shift_enter_apply(&mut o, true);
        assert!(o.handled);

        // Empty commit stays unhandled.
        let mut o = blank_out();
        shift_enter_apply(&mut o, true);
        assert!(!o.handled);

        // Core error stays unhandled even with non-empty commit.
        let mut o = blank_out();
        o.commit = "測試".encode_utf16().collect();
        o.core_error = true;
        shift_enter_apply(&mut o, true);
        assert!(!o.handled);

        // commit_only == false leaves handled unchanged.
        let mut o = blank_out();
        o.commit = "測試".encode_utf16().collect();
        shift_enter_apply(&mut o, false);
        assert!(!o.handled);

        // Already handled stays handled.
        let mut o = blank_out();
        o.handled = true;
        shift_enter_apply(&mut o, true);
        assert!(o.handled);
    }

    #[test]
    fn update_composing_ctx_state_table() {
        let non_empty = || {
            let mut o = blank_out();
            o.preedit = "測".encode_utf16().collect();
            o
        };
        let empty = blank_out;

        // clear_other = true (Key): non-empty sets Some(ctx); empty clears Some(ctx) and Some(other).
        let mut active = None;
        update_composing_ctx(&mut active, 1, &non_empty(), true, false);
        assert_eq!(active, Some(1));
        update_composing_ctx(&mut active, 1, &empty(), true, false);
        assert_eq!(active, None);

        let mut active = Some(1);
        update_composing_ctx(&mut active, 2, &non_empty(), true, false);
        assert_eq!(active, Some(2));
        update_composing_ctx(&mut active, 1, &empty(), true, false);
        assert_eq!(active, None);

        // clear_other = false (Pick/Page/SetAscii/Poll): non-owner ctx=2 with core_error=true, took_over=true preserves Some(1) (SEC-01).
        for keep_on_core_error in [false, true] {
            let mut active = Some(1);
            let mut o = empty();
            o.core_error = true;
            o.took_over = true;
            update_composing_ctx(&mut active, 2, &o, false, keep_on_core_error);
            assert_eq!(active, Some(1));
        }

        // clear_other = false, keep_on_core_error = true (Pick/Page):
        // owner ctx=1 with core_error=true, took_over=false (rc == 2) preserves Some(1) (SEC-02).
        let mut active = Some(1);
        let mut o = empty();
        o.core_error = true;
        o.took_over = false;
        update_composing_ctx(&mut active, 1, &o, false, true);
        assert_eq!(active, Some(1));

        // owner ctx=1 with core_error=true, took_over=true clears Some(1).
        let mut active = Some(1);
        let mut o = empty();
        o.core_error = true;
        o.took_over = true;
        update_composing_ctx(&mut active, 1, &o, false, true);
        assert_eq!(active, None);

        // owner ctx=1 with core_error=false, preedit=[] (committed) clears Some(1).
        let mut active = Some(1);
        update_composing_ctx(&mut active, 1, &empty(), false, true);
        assert_eq!(active, None);

        // clear_other = false, keep_on_core_error = false (SetAscii/Poll):
        // owner ctx=1 with core_error=true, took_over=false clears Some(1).
        let mut active = Some(1);
        let mut o = empty();
        o.core_error = true;
        o.took_over = false;
        update_composing_ctx(&mut active, 1, &o, false, false);
        assert_eq!(active, None);
    }

    #[test]
    fn simplified_hotkey_matching_release_and_modifier_helpers() {
        let ca = IBUS_CONTROL_MASK | IBUS_MOD1_MASK;
        // Exact Ctrl+Alt+g / Ctrl+Alt+G (including with CapsLock or NumLock/Mod2).
        assert!(is_simplified_hotkey(0x0067, ca));
        assert!(is_simplified_hotkey(0x0047, ca));
        assert!(is_simplified_hotkey(0x0067, ca | IBUS_LOCK_MASK));
        assert!(is_simplified_hotkey(0x0047, ca | IBUS_LOCK_MASK));
        assert!(is_simplified_hotkey(0x0067, ca | (1 << 4))); // Mod2/NumLock ignored

        // Releases rejected.
        assert!(!is_simplified_hotkey(0x0067, ca | IBUS_RELEASE_MASK));
        assert!(!is_simplified_hotkey(0x0047, ca | IBUS_RELEASE_MASK));

        // Missing Ctrl or Alt rejected.
        assert!(!is_simplified_hotkey(0x0067, 0));
        assert!(!is_simplified_hotkey(0x0067, IBUS_CONTROL_MASK));
        assert!(!is_simplified_hotkey(0x0067, IBUS_MOD1_MASK));

        // Extra forbidden modifiers rejected.
        for extra in [
            IBUS_SHIFT_MASK,
            IBUS_MOD4_MASK,
            IBUS_MOD5_MASK,
            IBUS_SUPER_MASK,
            IBUS_HYPER_MASK,
            IBUS_META_MASK,
        ] {
            assert!(!is_simplified_hotkey(0x0067, ca | extra), "extra={extra:#x}");
            assert!(!is_simplified_hotkey(0x0047, ca | extra), "extra={extra:#x}");
        }

        // Other keysyms rejected.
        for sym in [u32::from('f'), u32::from('h'), u32::from('s'), 0x0020, 0xff0d, 0xffe3, 0xffe9] {
            assert!(!is_simplified_hotkey(sym, ca), "sym={sym:#x}");
        }

        // Release keys covering g, G, Control_L/R, Alt_L/R, Meta_L/R.
        for sym in [0x0067, 0x0047, 0xffe3, 0xffe4, 0xffe7, 0xffe8, 0xffe9, 0xffea] {
            assert!(is_simplified_hotkey_release_key(sym), "release sym={sym:#x}");
        }
        for sym in [u32::from('a'), 0xffe1, 0xffe2, 0xffeb, 0xff0d] {
            assert!(!is_simplified_hotkey_release_key(sym), "non-release sym={sym:#x}");
        }

        // Bare Control_L/R and Alt_L/R keysyms only.
        for sym in [0xffe3, 0xffe4, 0xffe9, 0xffea] {
            assert!(is_ctrl_or_alt_keysym(sym), "ctrl/alt sym={sym:#x}");
        }
        for sym in [0xffe1, 0xffe2, 0xffe7, 0xffe8, 0xffeb, 0x0067] {
            assert!(!is_ctrl_or_alt_keysym(sym), "non ctrl/alt sym={sym:#x}");
        }
    }
}
