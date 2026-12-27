//! A settings change while the process has no free file descriptor. One test in its own binary: it lowers this process's limit
//! and uses the descriptors up.
#![cfg(unix)]

use bopomola_engine::reload::{poll_once, Poller, Stamp};

#[test]
fn a_change_met_without_a_free_descriptor_is_applied_later() {
    let d = std::env::temp_dir().join(format!("bopomola-reload-fds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir(&d).unwrap();
    let f = d.join("settings.conf");
    std::fs::write(&f, "KeyScheme=0\n").unwrap();
    let mut p = Poller::new(Stamp::at(&f).unwrap());
    std::fs::write(&f, "KeyScheme=1\nRerank=0\n").unwrap();

    // SAFETY: an all-zero rlimit is valid; plain getrlimit/setrlimit calls on this process.
    let old = unsafe {
        let mut old: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut old), 0);
        let new = libc::rlimit { rlim_cur: 64, rlim_max: old.rlim_max };
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &new), 0);
        old
    };
    let mut held = Vec::new();
    while let Ok(n) = std::fs::File::open("/dev/null") {
        held.push(n);
    }
    let starved: Vec<bool> = (0..3).map(|_| poll_once(&f, &mut p).is_none()).collect();
    drop(held);
    // SAFETY: restores the limit read above.
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &old) };
    assert_eq!(starved, [true; 3]);

    let got: Vec<u8> = (0..2).filter_map(|_| poll_once(&f, &mut p)).map(|(s, _)| s.key_scheme).collect();
    assert_eq!(got, [1], "applied once, as soon as a descriptor is free");
    std::fs::remove_dir_all(&d).unwrap();
}
