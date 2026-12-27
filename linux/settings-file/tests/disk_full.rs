//! A disk that fills up while the settings files are written. The file size limit of this process stands in for the full disk
//! (`RLIMIT_FSIZE` with `SIGXFSZ` ignored: a write past it fails), so these tests have their own binary and run one at a time.
#![cfg(unix)]

use bopomola_settings_file::{shuangpin, write_with, WriteError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn euid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::geteuid() }
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bopomola-sf-full-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("bopomola")).unwrap();
    d
}

/// Files may not grow past `bytes` until this is dropped.
struct FileLimit(libc::rlimit);

impl FileLimit {
    fn new(bytes: u64) -> FileLimit {
        // SAFETY: an all-zero rlimit is valid; plain signal and getrlimit/setrlimit calls on this process.
        unsafe {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let mut old: libc::rlimit = std::mem::zeroed();
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut old), 0);
            let new = libc::rlimit { rlim_cur: bytes as libc::rlim_t, rlim_max: old.rlim_max };
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &new), 0);
            FileLimit(old)
        }
    }
}

impl Drop for FileLimit {
    fn drop(&mut self) {
        // SAFETY: restores the soft limit read above.
        unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &self.0) };
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

#[test]
fn a_full_disk_leaves_the_settings_file_as_it_was() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (tag, old) in [("valid", Some(b"KeyScheme=0\n".as_slice())), ("none", None), ("refused", Some(b"KeyScheme=0\n\0"))] {
        let x = scratch(tag);
        let f = x.join("bopomola/settings.conf");
        if let Some(b) = old {
            std::fs::write(&f, b).unwrap();
        }
        let before = names(&x.join("bopomola"));
        let limit = FileLimit::new(0);
        let got = write_with(Some(x.as_os_str()), None, euid(), &[("KeyScheme", 1)]);
        drop(limit);
        assert_eq!(got, Err(WriteError::Io), "{tag}");
        assert_eq!(names(&x.join("bopomola")), before, "{tag}: no file gone, moved or left behind");
        assert_eq!(std::fs::read(&f).ok().as_deref(), old, "{tag}");
        std::fs::remove_dir_all(&x).unwrap();
    }
}

#[test]
#[ignore = "known gap: the scheme file is already replaced when writing settings.conf fails"]
fn a_full_disk_during_an_import_keeps_the_old_scheme() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let x = scratch("import");
    let (old, new) = ([b'a'; 100], [b'b'; 100]);
    shuangpin::store_custom_scheme_with(Some(x.as_os_str()), None, euid(), &old, None).unwrap();
    let f = x.join("bopomola/settings.conf");
    std::fs::write(&f, format!("{}\nShuangpinScheme=2\nShuangpinCustomGen=1\n", "#".repeat(200))).unwrap();
    let limit = FileLimit::new(200);
    let got = shuangpin::store_custom_scheme_with(Some(x.as_os_str()), None, euid(), &new, None);
    drop(limit);
    assert!(got.is_err());
    assert_eq!(shuangpin::read_custom_scheme_with(Some(x.as_os_str()), None, euid()).unwrap().as_deref(), Some(old.as_slice()));
    std::fs::remove_dir_all(&x).unwrap();
}
