//! What the supervisor takes from an odd environment.
#![cfg(unix)]

use bopomola_engine::restart::{passes_env, resolve_ibus_address};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

#[test]
fn an_address_that_is_not_text_is_asked_for_again() {
    let bad = || Some(OsString::from_vec(b"unix:path=/x\xFF".to_vec()));
    assert_eq!(resolve_ibus_address(bad(), || Some(b"unix:path=/y\n".to_vec())).as_deref(), Some("unix:path=/y"));
    assert_eq!(resolve_ibus_address(bad(), || None), None);
    assert_eq!(resolve_ibus_address(None, || Some(b"unix:path=/a\nLD_PRELOAD=/b\n".to_vec())), None);
}

#[test]
fn odd_variable_names() {
    assert!(passes_env(b"XDG_\xFF", false));
    assert!(!passes_env(b"LD_PRELOAD\0", false) && !passes_env(b"HOME\0", false) && !passes_env(b"", false));
}
