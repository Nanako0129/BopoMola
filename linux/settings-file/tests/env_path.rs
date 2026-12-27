//! `path()` for odd values of `XDG_CONFIG_HOME` and `HOME`. One test in its own binary: it changes the process environment.
#![cfg(unix)]

use std::path::PathBuf;

#[test]
fn the_settings_path_needs_an_absolute_base() {
    let set = |k: &str, v: Option<&str>| match v {
        Some(v) => std::env::set_var(k, v),
        None => std::env::remove_var(k),
    };
    let home = Some("/h/.config/bopomola/settings.conf");
    for (xdg, h, want) in [
        (None, Some("/h"), home),
        (Some(""), Some("/h"), home),
        (Some("rel"), Some("/h"), home),
        (Some("../x"), Some("/h"), home),
        (Some("/a/../b"), Some("/h"), Some("/a/../b/bopomola/settings.conf")),
        (Some("/x"), None, Some("/x/bopomola/settings.conf")),
        (None, None, None),
        (Some(""), Some(""), None),
        (Some("rel"), Some("rel"), None),
    ] {
        set("XDG_CONFIG_HOME", xdg);
        set("HOME", h);
        assert_eq!(bopomola_settings_file::path(), want.map(PathBuf::from), "{xdg:?} {h:?}");
    }
}
