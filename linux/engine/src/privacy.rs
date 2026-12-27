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

    /// Whether `CjkSpacing` must be suppressed for this field or composition (`PrivateOnly`, `PasswordOrPin`, or sticky
    /// `private_seen`). Leaves `classify(PURPOSE_TERMINAL, 0) == Level::Normal` unchanged; terminal exclusion is checked
    /// separately.
    pub fn blocks_cjk_spacing(&self) -> bool {
        self.content != Level::Normal || self.private_seen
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

/// The password manager list of docs/spec/linux.md §5 (program names and Flatpak app IDs, lowercase ASCII), shared by the
/// program-name gates (the fcitx5 addon, LINUX-C5 §2.2 item 5; X11 on IBus, LINUX-C2S2). It only blocks more, never less.
pub const PASSWORD_MANAGERS: [&str; 10] = [
    "keepassxc",
    "org.keepassxc.keepassxc",
    "bitwarden",
    "com.bitwarden.desktop",
    "1password",
    "com.onepassword.onepassword",
    "enpass",
    "proton-pass",
    "protonpass",
    "me.proton.pass",
];

/// `name` (one name of a [`Program`], any case) is on [`PASSWORD_MANAGERS`].
pub fn is_password_manager(name: &str) -> bool {
    PASSWORD_MANAGERS.iter().any(|p| name.eq_ignore_ascii_case(p))
}

/// A program name as an app reports it (`argv[0]`, a path, a Wayland app ID, a desktop entry name), reduced to the names the
/// program lists are compared with: the password managers, the `CjkSpacing` exclusions and the browsers. The chat list
/// (`chat_apps`), which only picks a profile, compares the name as it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Program<'a> {
    /// The app gave no name.
    Empty,
    /// Not UTF-8, a control character or U+2028 / U+2029, or nothing left after the path or before `.desktop`: it cannot be
    /// told which app this is. The password manager gate learns nothing then, and `CjkSpacing` leaves the text alone.
    Malformed,
    /// `leaf`: what follows the last `/` or `\\`. `stem`: `leaf` without a final `.desktop` (any case), when it has one. Both
    /// count, because an app ID may itself end in `.desktop` (`com.bitwarden.desktop`).
    Named { leaf: &'a str, stem: Option<&'a str> },
}

impl<'a> Program<'a> {
    pub fn parse(program: &'a [u8]) -> Self {
        const SUFFIX: &str = ".desktop";
        let Ok(s) = std::str::from_utf8(program) else { return Program::Malformed };
        if s.is_empty() {
            return Program::Empty;
        }
        if s.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
            return Program::Malformed;
        }
        let leaf = s.rsplit(['/', '\\']).next().unwrap_or("");
        // `get` is `None` off a character boundary, so a multi-byte name never panics here.
        let cut = leaf.len().checked_sub(SUFFIX.len());
        let stem = cut.filter(|&i| leaf.get(i..).is_some_and(|t| t.eq_ignore_ascii_case(SUFFIX))).map(|i| &leaf[..i]);
        if leaf.is_empty() || stem == Some("") {
            return Program::Malformed;
        }
        Program::Named { leaf, stem }
    }

    /// `listed` holds for one of the names; false for `Empty` and `Malformed`.
    pub fn any(self, listed: impl Fn(&str) -> bool) -> bool {
        matches!(self, Program::Named { leaf, stem } if listed(leaf) || stem.is_some_and(&listed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_managers_match_any_case_only_whole() {
        assert!(is_password_manager("KeePassXC") && is_password_manager("org.keepassxc.KeePassXC") && is_password_manager("1password"));
        assert!(!is_password_manager("keepass") && !is_password_manager("kate") && !is_password_manager(""));
    }

    #[test]
    fn program_names_are_reduced_to_leaf_and_stem() {
        let named = |leaf, stem| Program::Named { leaf, stem };
        for (raw, want) in [
            ("kate", named("kate", None)),
            ("/usr/bin/keepassxc", named("keepassxc", None)),
            ("C:\\Apps\\KeePassXC", named("KeePassXC", None)),
            ("1password.desktop", named("1password.desktop", Some("1password"))),
            ("/usr/share/applications/A.b.C.DESKTOP", named("A.b.C.DESKTOP", Some("A.b.C"))),
            ("com.bitwarden.desktop.desktop", named("com.bitwarden.desktop.desktop", Some("com.bitwarden.desktop"))),
            ("desktop", named("desktop", None)),
            ("文字編輯器測試", named("文字編輯器測試", None)),
            ("文字編輯器.desktop", named("文字編輯器.desktop", Some("文字編輯器"))),
            ("", Program::Empty),
            ("/usr/bin/", Program::Malformed),
            ("\\", Program::Malformed),
            (".desktop", Program::Malformed),
            ("/x/.DESKTOP", Program::Malformed),
            ("keepassxc\n", Program::Malformed),
            ("keepassxc\0", Program::Malformed),
            ("kate\u{2028}", Program::Malformed),
            ("kate\u{2029}", Program::Malformed),
        ] {
            assert_eq!(Program::parse(raw.as_bytes()), want, "{raw:?}");
        }
        assert_eq!(Program::parse(b"keepassxc\xff"), Program::Malformed);
        assert!(!Program::Empty.any(|_| true) && !Program::Malformed.any(|_| true));
    }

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

    #[test]
    fn blocks_cjk_spacing_covers_private_password_and_sticky_private_but_not_terminal() {
        let mut g = Gate::default();
        assert!(!g.blocks_cjk_spacing());

        // PURPOSE_TERMINAL (10) remains Level::Normal; terminal exclusion is checked separately.
        assert_eq!(classify(10, 0), Level::Normal);
        assert!(!g.set_content_type(10, 0, false));
        assert!(!g.blocks_cjk_spacing());

        // PrivateOnly blocks CjkSpacing.
        assert!(!g.set_content_type(0, HINT_PRIVATE, false));
        assert!(g.blocks_cjk_spacing());

        // Returning to Normal with no composition open clears the block.
        assert!(!g.set_content_type(0, 0, false));
        assert!(!g.blocks_cjk_spacing());

        // PasswordOrPin (PASSWORD, PIN, HIDDEN_TEXT) blocks CjkSpacing.
        for (purpose, hints) in [(PURPOSE_PASSWORD, 0), (PURPOSE_PIN, 0), (0, HINT_HIDDEN_TEXT)] {
            let mut gp = Gate::default();
            assert!(gp.set_content_type(purpose, hints, false));
            assert!(gp.blocks_cjk_spacing(), "({purpose}, {hints})");
        }

        // Sticky private_seen while composing keeps blocking even after returning to Normal until composition_ended().
        let mut gs = Gate::default();
        assert!(!gs.set_content_type(0, HINT_PRIVATE, true));
        assert!(gs.blocks_cjk_spacing());
        assert!(!gs.set_content_type(0, 0, true));
        assert!(gs.blocks_cjk_spacing(), "sticky private must keep blocking CjkSpacing until composition_ended()");
        gs.composition_ended();
        assert!(!gs.blocks_cjk_spacing());
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::*;

    /// SplitMix64: the same numbers on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn random_field_changes_never_let_a_private_composition_learn() {
        const SEED: u64 = 0x6A7E;
        let mut rng = Rng(SEED);
        let mut g = Gate::default();
        // The caller's side: the field now, whether a composition is open, and whether it was ever private.
        let (mut level, mut composing, mut was_private) = (Level::Normal, false, false);
        let (mut learned, mut held_back, mut dropped) = (0, 0, 0);
        for round in 0..50_000 {
            match rng.below(5) {
                0 | 1 => {
                    let purpose = [0, 0, 0, PURPOSE_PASSWORD, PURPOSE_PIN, 10, rng.next() as u32][rng.below(7)];
                    let hints = [0, 0, HINT_PRIVATE, HINT_HIDDEN_TEXT, rng.next() as u32][rng.below(5)];
                    let entered = g.set_content_type(purpose, hints, composing);
                    let before = std::mem::replace(&mut level, classify(purpose, hints));
                    assert_eq!(entered, before != Level::PasswordOrPin && level == Level::PasswordOrPin, "seed {SEED:#x} round {round}");
                    if entered {
                        dropped += usize::from(composing);
                        (composing, was_private) = (false, false);
                    } else if composing && level != Level::Normal {
                        was_private = true;
                    }
                }
                2 | 3 if !g.passthrough() => {
                    let (write, read) = g.sample();
                    composing = true;
                    was_private |= level != Level::Normal;
                    assert_eq!((write, read), (!was_private, true), "seed {SEED:#x} round {round}");
                    learned += usize::from(write);
                    held_back += usize::from(!write && level == Level::Normal);
                }
                // The callers send no key to the core here, so nothing is sampled; if one did, it would learn nothing.
                2 | 3 => assert_eq!({ g }.sample(), (false, false), "seed {SEED:#x} round {round}"),
                _ => {
                    g.composition_ended();
                    (composing, was_private) = (false, false);
                }
            }
        }
        assert!(learned > 2_000 && held_back > 200 && dropped > 500, "{learned} {held_back} {dropped}");
    }
}
