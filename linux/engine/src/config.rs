//! Settings (LINUX-C2S §2.3; docs/spec/linux.md §4.1): the file, its path, its line rule, its hardened reader and the Linux
//! defaults (`KeyScheme` 0..=2 default 2 per LINUX-C8, `PunctLayout` 0..=3 default 2, `ShiftToggle` default false) are the shared
//! `bopomola-settings-file` crate's (one implementation for the engine and the settings program, LINUX-C7 §2.3 item 1).
//! Startup and every hot reload (`reload`) read the file through the same reader ([`read_hardened`]) and [`parse`]; a missing,
//! refused or empty file gives the Linux defaults at startup and keeps the current settings on a reload.

#[cfg(unix)]
pub use bopomola_settings_file::read_hardened;
pub use bopomola_settings_file::{parse, parse_all, path, LinuxExtras, Refused, FILE_MAX, LINE_MAX, VAL_SHIFT_ENTER_COMMIT_ONLY};
#[cfg(unix)]
use shanjie_win_proto::settings::Settings;

/// The settings and Linux-only extras for this run and the stamp of the file that gave them (`None`: the defaults, nothing read). Startup only.
#[cfg(unix)]
pub fn load() -> (Settings, LinuxExtras, Option<crate::reload::Stamp>) {
    match path().map(|p| read_hardened(&p)) {
        Some(Ok((text, stamp))) => {
            let (s, extras) = parse_all(&text);
            (s, extras, Some(stamp))
        }
        _ => {
            let (s, extras) = parse_all("");
            (s, extras, None)
        }
    }
}

/// Reads `shuangpin-custom.dat` only when `s.shuangpin_scheme == 2` (LINUX-W2-PARITY §3.3).
/// Returns `None` without touching disk for built-in schemes (`0`/`1`), and fails closed (`None`) on any read error.
#[cfg(unix)]
pub fn load_shuangpin_custom(s: &Settings) -> Option<Vec<u8>> {
    load_shuangpin_custom_with(s, || bopomola_settings_file::shuangpin::read_custom_scheme().ok().flatten())
}

#[cfg(unix)]
fn load_shuangpin_custom_with(s: &Settings, read: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if s.shuangpin_scheme != 2 {
        return None;
    }
    read()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_gives_the_linux_defaults() {
        let s = parse("");
        assert_eq!(
            (s.key_scheme, s.punct_layout, s.prediction, s.shift_toggle, s.candidate_forward, s.ctrl_punct, s.symbol_menu, s.space_behavior, s.simplified_output),
            (2, 2, true, false, false, false, true, 0, false)
        );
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
        // CandidateForward defaults to false; 1 enables, 0 and out-of-range (2, 7) clamp to false.
        assert!(!parse("").candidate_forward);
        assert!(parse("CandidateForward=1\n").candidate_forward);
        assert!(!parse("CandidateForward=0\n").candidate_forward);
        assert!(!parse("CandidateForward=2\n").candidate_forward);
        assert!(!parse("CandidateForward=7\n").candidate_forward);
        // SelectionKeys defaults to 0 (the digits); 1 adds the letters, out of range falls back to 0.
        assert_eq!(["", "SelectionKeys=0\n", "SelectionKeys=1\n", "SelectionKeys=2\n"].map(|t| parse(t).selection_keys), [0, 0, 1, 0]);
        // EnglishLowerFirst defaults to false; 1 enables, out-of-range clamps to false.
        assert!(!parse("").english_lower_first && !parse("EnglishLowerFirst=0\n").english_lower_first);
        assert!(parse("EnglishLowerFirst=1\n").english_lower_first && !parse("EnglishLowerFirst=2\n").english_lower_first);
        // CtrlPunct defaults to false; 1 enables, 0 and out-of-range (2, 7) clamp to false.
        assert!(!parse("").ctrl_punct);
        assert!(!parse("CtrlPunct=0\n").ctrl_punct);
        assert!(parse("CtrlPunct=1\n").ctrl_punct);
        assert!(!parse("CtrlPunct=2\n").ctrl_punct);
        assert!(!parse("CtrlPunct=7\n").ctrl_punct);
        // SymbolMenu defaults to KeyScheme == 2; explicit 0/1 override; out-of-range falls back to KeyScheme == 2.
        assert!(parse("").symbol_menu);
        assert!(!parse("SymbolMenu=0\n").symbol_menu);
        assert!(parse("KeyScheme=0\nSymbolMenu=1\n").symbol_menu);
        assert!(!parse("KeyScheme=0\nSymbolMenu=2\n").symbol_menu);
        assert!(parse("KeyScheme=2\nSymbolMenu=2\n").symbol_menu);
        // SpaceBehavior defaults to 0; 0..=2 taken as written, out-of-range (3, 9) clamp to 0.
        assert_eq!(parse("").space_behavior, 0);
        assert_eq!(parse("SpaceBehavior=0\n").space_behavior, 0);
        assert_eq!(parse("SpaceBehavior=1\n").space_behavior, 1);
        assert_eq!(parse("SpaceBehavior=2\n").space_behavior, 2);
        assert_eq!(parse("SpaceBehavior=3\n").space_behavior, 0);
        assert_eq!(parse("SpaceBehavior=9\n").space_behavior, 0);
        // SimplifiedOutput defaults to false; 1 enables, 0 and out-of-range (2, 7) clamp to false.
        assert!(!parse("").simplified_output);
        assert!(!parse("SimplifiedOutput=0\n").simplified_output);
        assert!(parse("SimplifiedOutput=1\n").simplified_output);
        assert!(!parse("SimplifiedOutput=2\n").simplified_output);
        assert!(!parse("SimplifiedOutput=7\n").simplified_output);
        // ShiftEnterCommitOnly defaults to false; 1 enables, 0 and out-of-range (2, 7) clamp to false; repeated last-wins.
        assert!(!parse_all("").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=0\n").1.shift_enter_commit_only);
        assert!(parse_all("ShiftEnterCommitOnly=1\n").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=2\n").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=7\n").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=1\nShiftEnterCommitOnly=0\n").1.shift_enter_commit_only);
        assert!(parse_all("ShiftEnterCommitOnly=0\nShiftEnterCommitOnly=1\n").1.shift_enter_commit_only);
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

    #[cfg(unix)]
    #[test]
    fn load_shuangpin_custom_skips_disk_unless_scheme_is_custom_and_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        // Built-in schemes 0 and 1 must never invoke the disk reader.
        for scheme in [0u8, 1] {
            let s = Settings { shuangpin_scheme: scheme, ..Settings::default() };
            assert_eq!(load_shuangpin_custom_with(&s, || panic!("disk read for scheme {scheme}")), None);
        }
        // Scheme 2 reads from the verified directory and fails closed on missing/symlink/unsafe files.
        let s2 = Settings { shuangpin_scheme: 2, ..Settings::default() };
        let d = std::env::temp_dir().join(format!("bopomola-cfg-sp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let b = d.join("bopomola");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o700)).unwrap();
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let read_in = || bopomola_settings_file::shuangpin::read_custom_scheme_with(Some(d.as_os_str()), None, uid).ok().flatten();
        // Missing file -> None (fail-closed).
        assert_eq!(load_shuangpin_custom_with(&s2, read_in), None);
        // Valid file -> Some(bytes).
        let dat = b.join(bopomola_settings_file::shuangpin::CUSTOM_FILE_NAME);
        let payload = b"{\"format\":\"shanjie.shuangpin.v1\"}";
        std::fs::write(&dat, payload).unwrap();
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(load_shuangpin_custom_with(&s2, read_in).as_deref(), Some(payload.as_slice()));
        // Group-writable file -> None (fail-closed).
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert_eq!(load_shuangpin_custom_with(&s2, read_in), None);
        // Symlink -> None (fail-closed).
        let target = d.join("real.dat");
        std::fs::write(&target, payload).unwrap();
        std::fs::remove_file(&dat).unwrap();
        std::os::unix::fs::symlink(&target, &dat).unwrap();
        assert_eq!(load_shuangpin_custom_with(&s2, read_in), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
