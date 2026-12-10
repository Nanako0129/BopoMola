//! The IBus privacy gate (LINUX-C2S §2.1; docs/spec/linux.md §5): each engine object classifies the `ContentType` it was given
//! into a level, and every call into the shared `engine.rs` that may learn or read learning takes its `LearnAuth` from that level
//! at that moment. Pure functions on the raw `(purpose, hints)` bits, tested on every platform.
//!
//! The numbers are IBus's (`src/ibustypes.h`, `IBusInputPurpose` and `IBusInputHints`; `PRIVATE` since 1.5.26, `HIDDEN_TEXT`
//! since 1.5.34). The headless E2E (`e2e/ibus_e2e.py`) asserts them against the installed IBus typelib on every CI run.
//! The classification looks only at the bits, never at the daemon's version: a newer client on an older daemon may still send
//! `HIDDEN_TEXT`.

/// `IBUS_INPUT_PURPOSE_PASSWORD` (an enum value: compared with `==`).
pub const PURPOSE_PASSWORD: u32 = 8;
/// `IBUS_INPUT_PURPOSE_PIN`.
pub const PURPOSE_PIN: u32 = 9;
/// `IBUS_INPUT_HINT_PRIVATE` (a bit: tested with `&`), since IBus 1.5.26.
pub const HINT_PRIVATE: u32 = 1 << 11;
/// `IBUS_INPUT_HINT_HIDDEN_TEXT`, since IBus 1.5.34.
pub const HINT_HIDDEN_TEXT: u32 = 1 << 12;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    /// Learning may be written and read (written only when the store is open, §2.2).
    Normal,
    /// `HINT_PRIVATE`: composes and picks as usual; learning is read but never written; no left context.
    PrivateOnly,
    /// Password or PIN, or `HINT_HIDDEN_TEXT`: every key goes to the app untouched; the core is never called.
    PasswordOrPin,
}

/// The level of a `ContentType`. Unknown purposes and hint bits leave the level to the other conditions; `(0, 0)` (never set,
/// `FREE_FORM`) is `Normal`.
pub fn classify(purpose: u32, hints: u32) -> Level {
    if purpose == PURPOSE_PASSWORD || purpose == PURPOSE_PIN || hints & HINT_HIDDEN_TEXT != 0 {
        Level::PasswordOrPin
    } else if hints & HINT_PRIVATE != 0 {
        Level::PrivateOnly
    } else {
        Level::Normal
    }
}

/// One engine object's gate (one per input context while `FocusId` is false; with `FocusId` true ibus-daemon serves every
/// context with one engine object, so this state would be shared: probe P2): the `ContentType` level and the sticky privacy of
/// the composition.
#[derive(Clone, Copy, Debug)]
pub struct Gate {
    content: Level,
    /// The current composition was at some point at `PrivateOnly` or stricter; cleared when the composition ends.
    private_seen: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Gate { content: Level::Normal, private_seen: false }
    }
}

impl Gate {
    pub fn level(&self) -> Level {
        self.content
    }

    /// Every key goes to the app untouched and the core is not called.
    pub fn passthrough(&self) -> bool {
        self.level() == Level::PasswordOrPin
    }

    /// A new `ContentType`. `composing`: the caller has a composition open (the core's last preedit was not empty). A level
    /// above `Normal` while composing marks that composition private even if no key reaches the core before it turns `Normal`
    /// again; with no composition open nothing is marked (focus passing through a private field does not block the next one).
    /// Returns true when this moves the object into `PasswordOrPin` from a lower level: the caller then drops the composition
    /// without committing it (§2.1 item 3).
    pub fn set_content_type(&mut self, purpose: u32, hints: u32, composing: bool) -> bool {
        let before = self.level();
        self.content = classify(purpose, hints);
        if composing && self.content != Level::Normal {
            self.private_seen = true;
        }
        self.entered_passthrough(before)
    }

    fn entered_passthrough(&mut self, before: Level) -> bool {
        let entered = before != Level::PasswordOrPin && self.level() == Level::PasswordOrPin;
        if entered {
            // The composition is dropped by the caller; the next one starts clean.
            self.private_seen = false;
        }
        entered
    }

    /// The `(write, read)` learning authority for one call into the core, sampled now (never cached). Marks the composition
    /// private when the level is not `Normal`; `write` is `Normal` and never private during this composition.
    pub fn sample(&mut self) -> (bool, bool) {
        let level = self.level();
        if level != Level::Normal {
            self.private_seen = true;
        }
        (level == Level::Normal && !self.private_seen, level != Level::PasswordOrPin)
    }

    /// The core answered and the composition is empty now (committed, cancelled or released): the next one starts clean.
    pub fn composition_ended(&mut self) {
        self.private_seen = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ibus_numbers() {
        assert_eq!((PURPOSE_PASSWORD, PURPOSE_PIN, HINT_PRIVATE, HINT_HIDDEN_TEXT), (8, 9, 2048, 4096));
    }

    #[test]
    fn classification_on_raw_bits() {
        assert_eq!(classify(0, 0), Level::Normal);
        assert_eq!(classify(PURPOSE_PASSWORD, 0), Level::PasswordOrPin);
        assert_eq!(classify(PURPOSE_PIN, 0), Level::PasswordOrPin);
        assert_eq!(classify(0, HINT_HIDDEN_TEXT), Level::PasswordOrPin);
        assert_eq!(classify(0, HINT_PRIVATE), Level::PrivateOnly);
        assert_eq!(classify(PURPOSE_PASSWORD, HINT_PRIVATE), Level::PasswordOrPin);
        // Purpose is an enum, not bits: 8 | 1 = 9 is PIN, but 10 (TERMINAL) and 1 | 8 style mixes of unknown values are not.
        assert_eq!(classify(10, 0), Level::Normal);
        assert_eq!(classify(PURPOSE_PASSWORD | 0x100, 0), Level::Normal);
        // Unknown hint bits leave the level to the other conditions.
        assert_eq!(classify(0, 0xFFFF_FFFF & !(HINT_PRIVATE | HINT_HIDDEN_TEXT)), Level::Normal);
        assert_eq!(classify(0, (1 << 20) | HINT_PRIVATE), Level::PrivateOnly);
        assert_eq!(classify(u32::MAX, 0), Level::Normal);
    }

    #[test]
    fn learning_authority_per_level() {
        let mut g = Gate::default();
        assert_eq!(g.sample(), (true, true));
        g.set_content_type(0, HINT_PRIVATE, false);
        assert_eq!(g.sample(), (false, true));
        assert!(!g.passthrough());
        assert!(g.set_content_type(PURPOSE_PASSWORD, 0, false));
        assert!(g.passthrough());
        assert_eq!(g.sample(), (false, false));
    }

    #[test]
    fn privacy_sticks_to_the_composition() {
        let mut g = Gate::default();
        g.set_content_type(0, HINT_PRIVATE, false);
        assert_eq!(g.sample(), (false, true)); // typed half a word in a private field
        assert!(!g.set_content_type(0, 0, false)); // the field turns normal before Enter
        assert_eq!(g.sample(), (false, true), "Enter of the same composition must not learn");
        g.composition_ended();
        assert_eq!(g.sample(), (true, true), "the next composition learns");
    }

    #[test]
    fn private_content_type_without_a_key_still_sticks() {
        // A pick in a Normal field, then PRIVATE and back with no key in between, then Enter.
        let mut g = Gate::default();
        assert_eq!(g.sample(), (true, true));
        assert!(!g.set_content_type(0, HINT_PRIVATE, true));
        assert!(!g.set_content_type(0, 0, true));
        assert_eq!(g.sample(), (false, true), "Enter of the same composition must not learn");
        g.composition_ended();
        assert_eq!(g.sample(), (true, true), "the next composition learns");
    }

    #[test]
    fn private_content_type_with_no_composition_marks_nothing() {
        let mut g = Gate::default();
        assert!(!g.set_content_type(0, HINT_PRIVATE, false));
        assert!(!g.set_content_type(0, 0, false));
        assert_eq!(g.sample(), (true, true), "focus passing through a private field does not block the next composition");
    }

    #[test]
    fn firefox_focus_sequence_ends_normal_without_residue() {
        // Measured (probe P3, Firefox textarea on GNOME 46): (PASSWORD, PRIVATE) -> (PASSWORD, 0) -> (0, 0) before the first key.
        let mut g = Gate::default();
        assert!(g.set_content_type(PURPOSE_PASSWORD, HINT_PRIVATE, false));
        assert!(!g.set_content_type(PURPOSE_PASSWORD, 0, false));
        assert!(!g.set_content_type(0, 0, false));
        assert_eq!(g.level(), Level::Normal);
        assert_eq!(g.sample(), (true, true), "no sticky-private flag left over without a composition");
    }

    #[test]
    fn entering_passthrough_is_reported_once() {
        let mut g = Gate::default();
        assert!(!g.set_content_type(0, HINT_PRIVATE, false));
        assert!(g.set_content_type(PURPOSE_PIN, 0, false));
        assert!(!g.set_content_type(PURPOSE_PASSWORD, 0, false));
        assert!(!g.set_content_type(0, 0, false));
        assert!(!g.passthrough());
    }
}
