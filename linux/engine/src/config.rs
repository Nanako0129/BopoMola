//! Settings (LINUX-C2S §2.3; docs/spec/linux.md §4.1): the file, its path, its line rule, its hardened reader and the Linux
//! defaults (`KeyScheme` 0..=2 default 2 per LINUX-C8, `PunctLayout` 0..=3 default 2, `ShiftToggle` default false) are the shared
//! `bopomola-settings-file` crate's (one implementation for the engine and the settings program, LINUX-C7 §2.3 item 1).
//! Startup and every hot reload (`reload`) read the file through the same reader ([`read_hardened`]) and [`parse`]; a missing,
//! refused or empty file gives the Linux defaults at startup and keeps the current settings on a reload.

#[cfg(unix)]
pub use bopomola_settings_file::read_hardened;
pub use bopomola_settings_file::{parse, path, Refused, FILE_MAX, LINE_MAX};
#[cfg(unix)]
use shanjie_win_proto::settings::Settings;

/// The settings for this run and the stamp of the file that gave them (`None`: the defaults, nothing read). Startup only.
#[cfg(unix)]
pub fn load() -> (Settings, Option<crate::reload::Stamp>) {
    match path().map(|p| read_hardened(&p)) {
        Some(Ok((text, stamp))) => (parse(&text), Some(stamp)),
        _ => (parse(""), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_gives_the_linux_defaults() {
        let s = parse("");
        assert_eq!((s.key_scheme, s.punct_layout, s.prediction, s.shift_toggle), (2, 2, true, false));
        assert!(s.rerank && s.candidate_vertical);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let s = parse("# comment\nKeyScheme = 1\nPunctLayout=0\nShiftToggle=1\nRerank=0\nCandidateVertical=0\nRerankLevel=2\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank, s.candidate_vertical, s.rerank_level), (1, 0, true, false, false, 2));
        // Out of range falls back to the Linux default for Linux-specific values, to the shared default for the rest.
        let s = parse("KeyScheme=7\nPunctLayout=9\nShiftToggle=5\nRerankLevel=9\nRerank=5\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank_level, s.rerank), (2, 2, false, 1, true));
        // 0 to 2 (KeyScheme) and 0 to 3 (PunctLayout) are taken as written (the shared clamp rejects 2).
        let s = parse("KeyScheme=2\nPunctLayout=1\n");
        assert_eq!((s.key_scheme, s.punct_layout), (2, 1));
        let s = parse("KeyScheme=0\nPunctLayout=2\n");
        assert_eq!((s.key_scheme, s.punct_layout), (0, 2));
        let s = parse("KeyScheme=2\nPunctLayout=3\n");
        assert_eq!((s.key_scheme, s.punct_layout), (2, 3));
        assert_eq!(parse("PunctLayout=4\n").punct_layout, 2);
    }

    #[test]
    fn junk_lines_are_ignored_and_prediction_follows_the_file() {
        let s = parse("garbage\nKeyScheme=x\n=1\nUnknown=1\nPrediction=1\n");
        assert_eq!((s.key_scheme, s.prediction), (2, true));
        assert!(!parse("Prediction=0\n").prediction);
        assert!(parse("Prediction=7\n").prediction, "out of range falls back to the default (on)");
        assert!(parse("ShiftToggle=1\nShiftSide=1\n").shift_toggle);
        assert_eq!(parse("ShiftToggle=1\nShiftSide=1\n").shift_side, 1);
    }

    #[test]
    fn parse_rules_of_c2s() {
        // A line over 256 bytes is skipped, even when it would parse.
        let long = format!("KeyScheme=1{}\n", " ".repeat(LINE_MAX));
        assert_eq!(parse(&long).key_scheme, parse("").key_scheme); // the Linux default (2, LINUX-C8)
        let exact = format!("KeyScheme=1{}\n", " ".repeat(LINE_MAX - "KeyScheme=1".len()));
        assert_eq!(parse(&exact).key_scheme, 1);
        // Last of a repeated name wins; a trailing comment skips the whole line; +1 is 1; CRLF works.
        assert_eq!(parse("KeyScheme=1\nKeyScheme=0\n").key_scheme, 0);
        assert_eq!(parse("KeyScheme=1 # Windows rules\n").key_scheme, parse("").key_scheme);
        assert_eq!(parse("KeyScheme=+1\n").key_scheme, 1);
        assert_eq!(parse("KeyScheme=1\r\nCandidateVertical=0\r\n").key_scheme, 1);
        assert!(!parse("KeyScheme=1\r\nCandidateVertical=0\r\n").candidate_vertical);
    }
}
