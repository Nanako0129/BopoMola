//! Settings (LINUX-C2S §2.3; docs/spec/linux.md §4.1): the file, its path, its line rule and its hardened reader are the shared
//! `bopomola-settings-file` crate's (one implementation for the engine and the settings program, LINUX-C7 §2.3 item 1). Here
//! only the engine's run-time override and startup loading. Startup and every hot reload (`reload`) read the file through
//! the same reader ([`read_hardened`]); a missing, refused or empty file gives the Linux defaults at startup and keeps the
//! current settings on a reload.

#[cfg(unix)]
pub use bopomola_settings_file::read_hardened;
pub use bopomola_settings_file::{path, Refused, FILE_MAX, LINE_MAX};
use shanjie_win_proto::settings::Settings;

/// Settings from the file's text (`bopomola_settings_file::parse`), with the engine's override on top.
pub fn parse(text: &str) -> Settings {
    let mut s = bopomola_settings_file::parse(text);
    // ponytail: the prediction row (Tab, LINUX-C2) has no UI yet; with prediction on, Tab would enter a row nobody sees and
    // Down would list its items first. Forced off until that slice, whatever the file says.
    s.prediction = false;
    s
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
        assert_eq!((s.key_scheme, s.punct_layout, s.prediction), (0, 1, false));
        assert!(s.rerank && s.candidate_vertical);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let s = parse("# comment\nKeyScheme = 1\nPunctLayout=0\nRerank=0\nCandidateVertical=0\nRerankLevel=2\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.rerank, s.candidate_vertical, s.rerank_level), (1, 0, false, false, 2));
        // Out of range falls back to the Linux default for the two Linux-specific values, to the shared default for the rest.
        let s = parse("KeyScheme=7\nPunctLayout=9\nRerankLevel=9\nRerank=5\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.rerank_level, s.rerank), (0, 1, 1, true));
    }

    #[test]
    fn junk_lines_are_ignored_and_prediction_stays_off() {
        let s = parse("garbage\nKeyScheme=x\n=1\nUnknown=1\nPrediction=1\n");
        assert_eq!((s.key_scheme, s.prediction), (0, false));
    }

    #[test]
    fn parse_rules_of_c2s() {
        // A line over 256 bytes is skipped, even when it would parse.
        let long = format!("KeyScheme=1{}\n", " ".repeat(LINE_MAX));
        assert_eq!(parse(&long).key_scheme, 0);
        let exact = format!("KeyScheme=1{}\n", " ".repeat(LINE_MAX - "KeyScheme=1".len()));
        assert_eq!(parse(&exact).key_scheme, 1);
        // Last of a repeated name wins; a trailing comment skips the whole line; +1 is 1; CRLF works.
        assert_eq!(parse("KeyScheme=1\nKeyScheme=0\n").key_scheme, 0);
        assert_eq!(parse("KeyScheme=1 # Windows rules\n").key_scheme, 0);
        assert_eq!(parse("KeyScheme=+1\n").key_scheme, 1);
        assert_eq!(parse("KeyScheme=1\r\nCandidateVertical=0\r\n").key_scheme, 1);
        assert!(!parse("KeyScheme=1\r\nCandidateVertical=0\r\n").candidate_vertical);
    }
}
