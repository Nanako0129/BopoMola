//! The single-Shift tap, from IBus key events (docs/spec/keys-and-composition.md §9.1; docs/spec/linux.md §2.5). IBus delivers presses and
//! releases (`IBUS_RELEASE_MASK`) of Shift_L and Shift_R; this keeps which sides are down and feeds the shared tap state machine
//! (`windows/tip/src/shift_tap.rs`, the same rules as the Windows text service: no key or other modifier between press and release,
//! Caps Lock off, no mouse button, at most 500 ms). Pure: the caller gives the clock. Holds no typed text.

use crate::keys::{
    IBUS_CONTROL_MASK, IBUS_HYPER_MASK, IBUS_LOCK_MASK, IBUS_META_MASK, IBUS_MOD1_MASK, IBUS_MOD4_MASK, IBUS_MOD5_MASK, IBUS_RELEASE_MASK,
    IBUS_SUPER_MASK,
};
use crate::shift_tap::{ShiftEnv, ShiftSide, ShiftTap};

const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;
/// `IBUS_BUTTON1_MASK` .. `IBUS_BUTTON5_MASK`: a mouse button held.
const BUTTONS: u32 = 0x1f << 8;

/// What one key event was.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Not a Shift key; a press of it has cancelled any tap in progress.
    Other,
    /// A Shift press or a release that was not a lone tap.
    Shift,
    /// The release of a lone tap of this side.
    Tap(ShiftSide),
}

#[derive(Default)]
pub struct ShiftKeys {
    tap: ShiftTap,
    left: bool,
    right: bool,
}

impl ShiftKeys {
    pub fn on_event(&mut self, keyval: u32, state: u32, now_ms: u64) -> Seen {
        let side = match keyval {
            XK_SHIFT_L => ShiftSide::Left,
            XK_SHIFT_R => ShiftSide::Right,
            _ => {
                if state & IBUS_RELEASE_MASK == 0 {
                    self.tap.interrupt();
                }
                return Seen::Other;
            }
        };
        let was_down = if side == ShiftSide::Left { self.left } else { self.right };
        let down = state & IBUS_RELEASE_MASK == 0;
        match side {
            ShiftSide::Left => self.left = down,
            ShiftSide::Right => self.right = down,
        }
        let env = ShiftEnv {
            other_mods: state & (IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_MOD4_MASK | IBUS_MOD5_MASK | IBUS_SUPER_MASK | IBUS_HYPER_MASK | IBUS_META_MASK) != 0,
            caps_lock: state & IBUS_LOCK_MASK != 0,
            // Linux keeps rejecting every tap while Caps Lock is on (the Windows-only system setting is WIN-CAPS-SHIFT-1).
            shift_unlocks_caps: true,
            mouse_down: state & BUTTONS != 0,
            left_down: self.left,
            right_down: self.right,
        };
        if down {
            self.tap.on_shift_down(side, was_down, env, now_ms);
            Seen::Shift
        } else {
            self.tap.on_shift_up(side, env, now_ms).map_or(Seen::Shift, Seen::Tap)
        }
    }

    /// Focus left or the engine was reset: a Shift release may never arrive.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::IBUS_SHIFT_MASK;

    const H: u32 = 0x68;

    fn press(k: &mut ShiftKeys, sym: u32, state: u32, t: u64) -> Seen {
        k.on_event(sym, state, t)
    }
    fn release(k: &mut ShiftKeys, sym: u32, state: u32, t: u64) -> Seen {
        k.on_event(sym, state | IBUS_RELEASE_MASK, t)
    }

    #[test]
    fn a_lone_tap_of_either_side_is_reported_on_release() {
        let mut k = ShiftKeys::default();
        assert!(press(&mut k, XK_SHIFT_R, 0, 0) == Seen::Shift);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 80) == Seen::Tap(ShiftSide::Right));
        assert!(press(&mut k, XK_SHIFT_L, 0, 1000) == Seen::Shift);
        assert!(release(&mut k, XK_SHIFT_L, IBUS_SHIFT_MASK, 1090) == Seen::Tap(ShiftSide::Left));
    }

    #[test]
    fn a_key_between_press_and_release_is_not_a_tap() {
        // Shift+h: the letter's press cancels it (Shift+letter never switches).
        let mut k = ShiftKeys::default();
        press(&mut k, XK_SHIFT_R, 0, 0);
        assert!(press(&mut k, H, IBUS_SHIFT_MASK, 30) == Seen::Other);
        release(&mut k, H, IBUS_SHIFT_MASK, 60);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 90) == Seen::Shift);
        // The next clean tap works again.
        press(&mut k, XK_SHIFT_R, 0, 200);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 250) == Seen::Tap(ShiftSide::Right));
    }

    #[test]
    fn a_held_modifier_caps_lock_or_a_long_press_is_not_a_tap() {
        let mut k = ShiftKeys::default();
        press(&mut k, XK_SHIFT_R, IBUS_CONTROL_MASK, 0);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_CONTROL_MASK | IBUS_SHIFT_MASK, 50) == Seen::Shift);
        press(&mut k, XK_SHIFT_R, IBUS_MOD4_MASK, 60);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_MOD4_MASK | IBUS_SHIFT_MASK, 90) == Seen::Shift);
        press(&mut k, XK_SHIFT_R, IBUS_LOCK_MASK, 100);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_LOCK_MASK | IBUS_SHIFT_MASK, 150) == Seen::Shift);
        press(&mut k, XK_SHIFT_R, 1 << 8, 200); // a mouse button down
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 250) == Seen::Shift);
        press(&mut k, XK_SHIFT_R, 0, 300);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 300 + 501) == Seen::Shift);
    }

    #[test]
    fn auto_repeat_keeps_the_press_time_and_both_shifts_together_are_not_a_tap() {
        let mut k = ShiftKeys::default();
        press(&mut k, XK_SHIFT_R, 0, 0);
        press(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 400); // repeat
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 600) == Seen::Shift, "600 ms after the first press");
        press(&mut k, XK_SHIFT_L, 0, 1000);
        press(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 1010);
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 1040) == Seen::Shift);
        assert!(release(&mut k, XK_SHIFT_L, IBUS_SHIFT_MASK, 1050) == Seen::Shift);
    }

    #[test]
    fn reset_forgets_a_press_whose_release_never_came() {
        let mut k = ShiftKeys::default();
        press(&mut k, XK_SHIFT_R, 0, 0);
        k.reset();
        assert!(release(&mut k, XK_SHIFT_R, IBUS_SHIFT_MASK, 20) == Seen::Shift);
    }
}
