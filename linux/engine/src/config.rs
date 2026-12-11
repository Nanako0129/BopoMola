//! Settings (LINUX-C2S §2.3; docs/spec/linux.md §4.1): the file, its path, its line rule, its hardened reader and the Linux
//! defaults (`KeyScheme` / `PunctLayout` 0..=2 default 2 per LINUX-C8, `ShiftToggle` default false) are the shared
//! `bopomola-settings-file` crate's (one implementation for the engine and the settings program, LINUX-C7 §2.3 item 1). Here
//! only the engine's run-time `Prediction` override and startup loading. Startup and every hot reload (`reload`) read the file
//! through the same reader ([`read_hardened`]) and [`parse`]; a missing, refused or empty file gives the Linux defaults at
//! startup and keeps the current settings on a reload.

#[cfg(unix)]
pub use bopomola_settings_file::read_hardened;
pub use bopomola_settings_file::{path, Refused, FILE_MAX, LINE_MAX};
use shanjie_win_proto::settings::Settings;

fn parse_with_prediction_ui(text: &str, prediction_ui: bool) -> Settings {
    let mut s = bopomola_settings_file::parse(text);
    // ponytail: the prediction row (Tab, LINUX-C2) has no UI on IBus yet; with prediction on, Tab would enter a row nobody sees
    // and Down would list its items first. Forced off there, whatever the file says; the fcitx5 addon draws the row (LINUX-C5
    // §2.2 item 6), so `--socket` turns the file's value back on with `prediction_has_ui`.
    if !prediction_ui {
        s.prediction = false;
    }
    s
}

/// Settings from the file's text (`bopomola_settings_file::parse`), with the engine's override on top.
pub fn parse(text: &str) -> Settings {
    parse_with_prediction_ui(text, PREDICTION_UI.load(std::sync::atomic::Ordering::Relaxed))
}

static PREDICTION_UI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This process's entry draws the passive prediction row (`--socket`, the fcitx5 addon): `parse` keeps the file's `Prediction`.
/// Called once, before the first `load`.
pub fn prediction_has_ui() {
    PREDICTION_UI.store(true, std::sync::atomic::Ordering::Relaxed);
}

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
        assert_eq!((s.key_scheme, s.punct_layout, s.prediction, s.shift_toggle), (2, 2, false, false));
        assert!(s.rerank && s.candidate_vertical);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let s = parse("# comment\nKeyScheme = 1\nPunctLayout=0\nShiftToggle=1\nRerank=0\nCandidateVertical=0\nRerankLevel=2\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank, s.candidate_vertical, s.rerank_level), (1, 0, true, false, false, 2));
        // Out of range falls back to the Linux default for Linux-specific values, to the shared default for the rest.
        let s = parse("KeyScheme=7\nPunctLayout=9\nShiftToggle=5\nRerankLevel=9\nRerank=5\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank_level, s.rerank), (2, 2, false, 1, true));
        // 0 to 2 are taken as written (the shared clamp would turn 2 into the Windows default).
        let s = parse("KeyScheme=2\nPunctLayout=1\n");
        assert_eq!((s.key_scheme, s.punct_layout), (2, 1));
        let s = parse("KeyScheme=0\nPunctLayout=2\n");
        assert_eq!((s.key_scheme, s.punct_layout), (0, 2));
    }

    #[test]
    fn junk_lines_are_ignored_and_prediction_stays_off() {
        let s = parse("garbage\nKeyScheme=x\n=1\nUnknown=1\nPrediction=1\n");
        assert_eq!((s.key_scheme, s.prediction), (2, false));
    }

    #[test]
    fn prediction_ui_keeps_file_prediction_without_mutating_global() {
        // Mirrors `prediction_has_ui()` without toggling the process-wide atomic in parallel unit tests.
        assert!(!parse_with_prediction_ui("Prediction=1\n", false).prediction);
        assert!(parse_with_prediction_ui("Prediction=1\n", true).prediction);
        assert!(parse_with_prediction_ui("", true).prediction);
        assert!(!parse_with_prediction_ui("Prediction=0\n", true).prediction);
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
