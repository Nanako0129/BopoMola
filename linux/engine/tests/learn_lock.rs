//! The learning folder and its lock (LINUX-C2S §2.2 item 6), on Linux: two processes, the lock outliving the loading thread,
//! the base and lock-file checks, and the core's store written through the `/proc/self/fd` path in a non-dumpable process.
//! The second process is this test binary run again with `BOPOMOLA_LOCK_CHILD` set (test `lock_child`).
#![cfg(target_os = "linux")]

use bopomola_engine::learnlock::{self, Fail};
use std::ffi::OsStr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const CHILD_ENV: &str = "BOPOMOLA_LOCK_CHILD";
const SWAP_ENV: &str = "BOPOMOLA_LOCK_SWAP_CHILD";

/// A fresh folder for one test (removed by the test at the end).
fn scratch(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!("bopomola-lock-{}-{}-{}", std::process::id(), tag, N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir(&d).unwrap();
    d
}

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().mode() & 0o777
}

/// Runs `lock_child` in a new process against the XDG folder `xdg`; returns what it printed.
fn child(xdg: &Path) -> String {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "lock_child", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, xdg)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Not a test of its own: the second process of the tests below (does nothing unless `BOPOMOLA_LOCK_CHILD` is set).
#[test]
fn lock_child() {
    let Some(xdg) = std::env::var_os(CHILD_ENV) else { return };
    let r = learnlock::open_base(Some(xdg.as_os_str()), None).and_then(|b| learnlock::lock_in(b, learnlock::RETRIES));
    match r {
        Ok(_) => println!("CHILD HELD"),
        Err(Fail::Busy) => println!("CHILD BUSY"),
        Err(_) => println!("CHILD FAILED"),
    }
}

/// The same for `still_held`: takes the process-wide lock in `SWAP_ENV`, then puts another file in its place.
#[test]
fn swap_child() {
    let Some(xdg) = std::env::var_os(SWAP_ENV) else { return };
    assert_eq!(learnlock::still_held(), None);
    learnlock::acquire(Some(xdg.as_os_str()), None).unwrap();
    assert_eq!(learnlock::still_held(), Some(true));
    let lock = Path::new(&xdg).join("bopomola/engine.lock");
    std::fs::rename(&lock, lock.with_extension("old")).unwrap();
    assert_eq!(learnlock::still_held(), Some(false), "gone");
    std::fs::write(&lock, b"").unwrap();
    assert_eq!(learnlock::still_held(), Some(false), "another file");
    println!("CHILD SWAPPED");
}

#[test]
fn a_replaced_lock_file_is_noticed() {
    let xdg = scratch("swap");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "swap_child", "--nocapture", "--test-threads=1"])
        .env(SWAP_ENV, &xdg)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("CHILD SWAPPED"));
    std::fs::remove_dir_all(&xdg).unwrap();
}

#[test]
fn more_odd_folders_and_lock_files() {
    // engine.lock is a second name of another file, or a folder.
    let xdg = scratch("lockhard");
    let lock = xdg.join("bopomola/engine.lock");
    std::fs::create_dir(xdg.join("bopomola")).unwrap();
    std::fs::write(xdg.join("target"), b"keep").unwrap();
    std::fs::hard_link(xdg.join("target"), &lock).unwrap();
    let open = || learnlock::open_base(Some(xdg.as_os_str()), None).unwrap();
    assert_eq!(learnlock::lock_in(open(), 0).err(), Some(Fail::Unsafe));
    assert_eq!(std::fs::read(xdg.join("target")).unwrap(), b"keep");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    assert_eq!(learnlock::lock_in(open(), 0).err(), Some(Fail::Unsafe));
    std::fs::remove_dir_all(&xdg).unwrap();

    // `.local`, then `share`, is a symlink: refused, and nothing is made behind it.
    for link in [".local", ".local/share"] {
        let home = scratch("homelink");
        let real = home.join("real");
        std::fs::create_dir(&real).unwrap();
        if link == ".local/share" {
            std::fs::create_dir(home.join(".local")).unwrap();
        }
        std::os::unix::fs::symlink(&real, home.join(link)).unwrap();
        assert_eq!(learnlock::open_base(None, Some(home.as_os_str())).err(), Some(Fail::Unsafe), "{link}");
        assert!(std::fs::read_dir(&real).unwrap().next().is_none(), "{link}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    // An empty XDG_DATA_HOME is unset; a set-group-ID bit on the base does not matter.
    let home = scratch("emptyxdg");
    drop(learnlock::open_base(Some(OsStr::new("")), Some(home.as_os_str())).unwrap());
    let base = home.join(".local/share/bopomola");
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o2700)).unwrap();
    assert!(learnlock::open_base(None, Some(home.as_os_str())).is_ok());
    std::fs::remove_dir_all(&home).unwrap();

    // A descriptor that is not open.
    assert_eq!(learnlock::learning_path(-1).err(), Some(Fail::NoProc));
}

#[test]
fn a_second_process_gets_memory_mode() {
    let xdg = scratch("two");
    let held = learnlock::lock_in(learnlock::open_base(Some(xdg.as_os_str()), None).unwrap(), 0).unwrap();
    assert!(child(&xdg).contains("CHILD BUSY"));
    drop(held);
    assert!(child(&xdg).contains("CHILD HELD"));
    std::fs::remove_dir_all(&xdg).unwrap();
}

#[test]
fn the_lock_outlives_the_loading_thread() {
    let xdg = scratch("thread");
    let x = xdg.clone();
    let path = std::thread::spawn(move || learnlock::acquire(Some(x.as_os_str()), None)).join().unwrap().unwrap();
    assert!(path.starts_with("/proc/self/fd/") && path.ends_with(learnlock::LEARNING_SUBDIR));
    // The loading thread is gone; the descriptors are not.
    assert!(child(&xdg).contains("CHILD BUSY"));
    let via = path.parent().unwrap();
    assert_eq!(std::fs::metadata(via).unwrap().ino(), std::fs::metadata(xdg.join(learnlock::BASE_NAME)).unwrap().ino());
    assert_eq!(learnlock::acquire(Some(xdg.as_os_str()), None).err(), Some(Fail::Unsafe), "once per process");
    // The descriptors stay pinned for the life of this test process; the folder can go (Linux unlinks under open descriptors).
    std::fs::remove_dir_all(&xdg).unwrap();
}

#[test]
fn base_folder_checks() {
    // A symlink in place of the base is refused.
    let xdg = scratch("symlink");
    let elsewhere = scratch("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, xdg.join("bopomola")).unwrap();
    assert_eq!(learnlock::open_base(Some(xdg.as_os_str()), None).err(), Some(Fail::Unsafe));
    std::fs::remove_dir_all(&xdg).unwrap();
    std::fs::remove_dir_all(&elsewhere).unwrap();

    // 0750, owned by us: reset to 0700 and used.
    let xdg = scratch("0750");
    let base = xdg.join("bopomola");
    std::fs::create_dir(&base).unwrap();
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert!(learnlock::open_base(Some(xdg.as_os_str()), None).is_ok());
    assert_eq!(mode(&base), 0o700);
    std::fs::remove_dir_all(&xdg).unwrap();

    // 0770: group could have written there; refused and left as it is.
    let xdg = scratch("0770");
    let base = xdg.join("bopomola");
    std::fs::create_dir(&base).unwrap();
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert_eq!(learnlock::open_base(Some(xdg.as_os_str()), None).err(), Some(Fail::Unsafe));
    assert_eq!(mode(&base), 0o770);
    std::fs::remove_dir_all(&xdg).unwrap();

    // XDG_DATA_HOME that does not exist: only the last level is ever created.
    let xdg = scratch("missing");
    assert_eq!(learnlock::open_base(Some(xdg.join("nope").as_os_str()), None).err(), Some(Fail::Unsafe));
    assert!(!xdg.join("nope").exists());
    std::fs::remove_dir_all(&xdg).unwrap();

    // A relative XDG_DATA_HOME falls back to $HOME/.local/share/bopomola, created 0700 level by level.
    let home = scratch("home");
    assert!(learnlock::open_base(Some(OsStr::new("relative/data")), Some(home.as_os_str())).is_ok());
    assert_eq!(mode(&home.join(".local/share/bopomola")), 0o700);
    assert!(!Path::new("relative").exists());
    std::fs::remove_dir_all(&home).unwrap();

    // Neither usable.
    assert_eq!(learnlock::open_base(Some(OsStr::new("rel")), Some(OsStr::new("also-rel"))).err(), Some(Fail::NoBase));
    assert_eq!(learnlock::open_base(None, None).err(), Some(Fail::NoBase));
}

#[test]
fn lock_file_checks() {
    // A symlink as engine.lock is not followed.
    let xdg = scratch("locklink");
    let base = xdg.join("bopomola");
    std::fs::create_dir(&base).unwrap();
    std::fs::write(xdg.join("target"), b"").unwrap();
    std::os::unix::fs::symlink(xdg.join("target"), base.join("engine.lock")).unwrap();
    let b = learnlock::open_base(Some(xdg.as_os_str()), None).unwrap();
    assert_eq!(learnlock::lock_in(b, 0).err(), Some(Fail::Unsafe));
    std::fs::remove_dir_all(&xdg).unwrap();

    // A FIFO as engine.lock is not a regular file.
    let xdg = scratch("lockfifo");
    let base = xdg.join("bopomola");
    std::fs::create_dir(&base).unwrap();
    let c = std::ffi::CString::new(base.join("engine.lock").to_str().unwrap()).unwrap();
    // SAFETY: valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let b = learnlock::open_base(Some(xdg.as_os_str()), None).unwrap();
    assert_eq!(learnlock::lock_in(b, 0).err(), Some(Fail::Unsafe));
    std::fs::remove_dir_all(&xdg).unwrap();

    // A fresh lock file is 0600.
    let xdg = scratch("lockmode");
    let held = learnlock::lock_in(learnlock::open_base(Some(xdg.as_os_str()), None).unwrap(), 0).unwrap();
    assert_eq!(mode(&xdg.join("bopomola/engine.lock")), 0o600);
    drop(held);
    std::fs::remove_dir_all(&xdg).unwrap();
}

#[test]
fn the_store_through_proc_in_a_non_dumpable_process() {
    use shanjie_core::learn_store::{LearnStore, Opened, CORRUPT, FILE, HEADER, TMP};
    use shanjie_core::user_store::{self, UserStore};
    // As the worker runs: not dumpable, so /proc/<pid> belongs to root; the process still reaches its own /proc/self/fd.
    // SAFETY: plain prctl call (affects this test process only).
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }, 0);
    let xdg = scratch("store");
    let held = learnlock::lock_in(learnlock::open_base(Some(xdg.as_os_str()), None).unwrap(), 0).unwrap();
    let path = learnlock::learning_path(held.base.as_raw_fd()).unwrap();
    let real = xdg.join("bopomola/learning");

    let (store, _, opened) = LearnStore::open(&path).unwrap();
    assert_eq!(opened, Opened::Fresh);
    store.save(&[]).unwrap(); // learning.tsv.tmp written, then renamed over learning.tsv
    assert_eq!(mode(&real), 0o700);
    assert_eq!(mode(&real.join(FILE)), 0o600);
    assert!(!real.join(TMP).exists());
    assert!(std::fs::read_to_string(real.join(FILE)).unwrap().starts_with(HEADER));

    // A damaged file is quarantined through the same path.
    std::fs::write(real.join(FILE), b"not a learning file\n").unwrap();
    let (_, _, opened) = LearnStore::open(&path).unwrap();
    assert_eq!(opened, Opened::Corrupt);
    assert_eq!(mode(&real.join(CORRUPT)), 0o600);
    assert!(!real.join(FILE).exists());

    // The words the user added, beside it.
    let mut words = UserStore::open(&path);
    assert!(words.unavailable().is_none() && words.add("ㄩㄝˋ ㄒㄧㄣ", "閱心", |_| true).is_ok());
    assert_eq!(mode(&real.join(user_store::FILE)), 0o600);
    assert!(!real.join(user_store::TMP).exists());
    assert_eq!(UserStore::open(&path).words().len(), 1);

    drop(held);
    std::fs::remove_dir_all(&xdg).unwrap();
}
