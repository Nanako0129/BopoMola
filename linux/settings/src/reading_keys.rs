//! GTK 4.6 direct Bopomofo physical-key capture for reading fields (docs/spec/linux.md §10.2).
//!
//! Attaches a `gtk::EventControllerKey` with `PropagationPhase::Capture` to a `gtk::Entry` so mapped
//! physical ANSI keycodes (Standard / Eten layouts only; inactive on Shuangpin / Hanyu Pinyin) are translated
//! and inserted BEFORE `GtkIMContext` (IBus / fcitx5) ever sees them.
//!
//! R2: never logs keystrokes or text; temporary UTF-8 insertion buffer is wiped on stack before return.

use adw::prelude::*;
use bopomola_settings_file::reading_fill::{self, KeyMods};
use gtk::{gdk, glib};
use shanjie_win_proto::reading_keys::Press;

/// Attaches a Capture-phase `gtk::EventControllerKey` to `entry`.
/// `active()` returns `Some(layout)` when direct Bopomofo typing is active right now, or `None` to pass everything through.
pub fn attach_direct_bopomofo(entry: &gtk::Entry, active: impl Fn() -> Option<u8> + 'static) {
    let ctl = gtk::EventControllerKey::new();
    ctl.set_propagation_phase(gtk::PropagationPhase::Capture);
    let target = entry.downgrade();
    ctl.connect_key_pressed(move |ctl, _keyval, keycode, state| {
        let Some(target) = target.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let Some(layout) = active() else {
            return glib::Propagation::Proceed;
        };
        // AltGr / ISO_Level3_Shift (and higher XKB shift levels) does not set ALT_MASK on GTK 4 / Wayland;
        // check `GdkKeyEvent::level() >= 2` (available since GTK 4.0) so AltGr chords pass through untouched.
        let altgr = ctl
            .current_event()
            .and_then(|ev| ev.downcast::<gdk::KeyEvent>().ok())
            .is_some_and(|ke| ke.level() >= 2);
        let mods = KeyMods {
            shift: state.contains(gdk::ModifierType::SHIFT_MASK),
            other: altgr
                || state.intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK
                        | gdk::ModifierType::HYPER_MASK
                        | gdk::ModifierType::META_MASK,
                ),
        };
        let current = target.text();
        let start = match target.selection_bounds() {
            Some((a, b)) => a.min(b).max(0) as usize,
            None => target.position().max(0) as usize,
        };
        let before = start.checked_sub(1).and_then(|i| current.chars().nth(i));
        match reading_fill::reading_key(layout, keycode, mods, before) {
            Press::Pass => glib::Propagation::Proceed,
            Press::Nothing => glib::Propagation::Stop,
            Press::Insert { space, symbol } => {
                let mut buf = [0u8; 8];
                let mut len = 0usize;
                if space {
                    buf[0] = b' ';
                    len = 1;
                }
                len += symbol.encode_utf8(&mut buf[len..]).len();
                if let Ok(ins) = std::str::from_utf8(&buf[..len]) {
                    target.delete_selection();
                    let mut pos = target.position();
                    target.insert_text(ins, &mut pos);
                    target.set_position(pos);
                }
                buf.fill(0);
                std::hint::black_box(&buf);
                glib::Propagation::Stop
            }
        }
    });
    entry.add_controller(ctl);
}
