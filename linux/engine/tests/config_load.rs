//! The settings at startup when the file is one the reader refuses. One test in its own binary: it changes the environment.
#![cfg(unix)]

use bopomola_engine::config;

#[test]
fn a_refused_file_starts_with_the_defaults() {
    let d = std::env::temp_dir().join(format!("bopomola-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("bopomola")).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", &d);
    let f = d.join("bopomola/settings.conf");
    let text = "KeyScheme=0\nShiftEnterCommitOnly=1\n";

    std::fs::write(&f, text).unwrap();
    let (s, extras, stamp) = config::load();
    assert!(s.key_scheme == 0 && extras.shift_enter_commit_only && stamp.is_some());

    let target = d.join("target");
    std::fs::write(&target, text).unwrap();
    for how in ["symlink", "hard link", "fifo", "too large"] {
        std::fs::remove_file(&f).unwrap();
        match how {
            "symlink" => std::os::unix::fs::symlink(&target, &f).unwrap(),
            "hard link" => std::fs::hard_link(&target, &f).unwrap(),
            "fifo" => {
                let c = std::ffi::CString::new(f.to_str().unwrap()).unwrap();
                // SAFETY: valid NUL-terminated path.
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            }
            _ => std::fs::write(&f, text.repeat(3_000)).unwrap(),
        }
        let (s, extras, stamp) = config::load();
        assert!((s, extras) == config::parse_all(""), "{how}");
        assert!(stamp.is_none(), "{how}");
    }
    std::fs::remove_dir_all(&d).unwrap();
}
