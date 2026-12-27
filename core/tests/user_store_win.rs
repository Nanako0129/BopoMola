//! What only Windows has around `userwords.tsv`: reparse points, hard links, owners and security descriptors. The rest is in
//! core/tests/user_store.rs, which runs here too.
#![cfg(windows)]

use core::user_store::{Added, Refused, UserStore, Why, CORRUPT, FILE, TMP};
use core::user_words::HEADER;
use std::ffi::c_void;
use std::fs;
use std::mem::size_of_val;
use std::os::windows::fs::{symlink_file, MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW, ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::scratch;

const READING: &str = "ㄩㄝˋ ㄒㄧㄣ";

fn body() -> String {
    format!("{HEADER}\n{READING}\t閱心\n")
}

fn temp() -> (PathBuf, PathBuf) {
    let parent = scratch("user-store-win");
    let dir = parent.join("store");
    fs::create_dir_all(&dir).unwrap();
    (parent, dir)
}

fn junction(link: &Path, target: &Path) {
    let done = Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().unwrap();
    assert!(done.status.success(), "mklink /J");
}

fn add(s: &mut UserStore, word: &str) -> Result<Added, Refused> {
    s.add(READING, word, |_| true)
}

fn count(s: &UserStore) -> usize {
    s.words().len()
}

/// The DACL and the integrity label of `p` itself.
fn security(p: &Path) -> String {
    let f = fs::OpenOptions::new().access_mode(READ_CONTROL).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(p).unwrap();
    let what = DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `f` is open with READ_CONTROL; the parts not asked for may be null; `sd` is freed below.
    let rc = unsafe { GetSecurityInfo(f.as_raw_handle(), SE_FILE_OBJECT, what, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut sd) };
    assert_eq!(rc, ERROR_SUCCESS);
    let (mut text, mut len) = (ptr::null_mut::<u16>(), 0u32);
    // SAFETY: `sd` is the descriptor from above; `text` is allocated by the call and freed below.
    assert!(unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, what, &mut text, &mut len) } != 0);
    // SAFETY: `text` holds `len` units, the last ones NUL.
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len as usize) }).trim_end_matches('\0').to_string();
    // SAFETY: both were allocated with LocalAlloc by the calls above.
    unsafe {
        LocalFree(text.cast::<c_void>());
        LocalFree(sd);
    }
    out
}

fn sid_text(sid: PSID) -> String {
    let mut text = ptr::null_mut::<u16>();
    // SAFETY: `sid` is a valid SID; `text` is allocated by the call, ends with a NUL and is freed here.
    unsafe {
        assert!(ConvertSidToStringSidW(sid, &mut text) != 0);
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let out = String::from_utf16(std::slice::from_raw_parts(text, len)).unwrap();
        LocalFree(text.cast::<c_void>());
        out
    }
}

/// The account this runs as.
fn this_account() -> String {
    let mut token = ptr::null_mut();
    // One SID, at most 68 bytes, behind the pointer to it and its attributes; aligned for that pointer.
    let mut buf = [0u64; 16];
    // SAFETY: the pseudo handle of this process is always valid, `buf` is as long as said, and the token is closed once it was read.
    unsafe {
        assert!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0);
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, &mut 0);
        CloseHandle(token);
        assert!(ok != 0);
        sid_text((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// An account as a security descriptor names it, in full: the well-known ones have short names there, `SY`, or `LA` for the built-in administrator.
fn in_full(account: &str) -> String {
    let wide: Vec<u16> = account.encode_utf16().chain([0]).collect();
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: `wide` ends with a NUL; `sid` is allocated by the call and freed here.
    unsafe {
        assert!(ConvertStringSidToSidW(wide.as_ptr(), &mut sid) != 0, "{account}");
        let out = sid_text(sid);
        LocalFree(sid);
        out
    }
}

/// Protected, this account and SYSTEM only, out of reach of lower integrity levels, not indexed.
fn is_private(p: &Path) {
    let s = security(p);
    let (dacl, label) = s.split_once("S:").expect("a label");
    // type;flags;rights;object;inherited object;account
    let entries = |part: &str| -> Vec<Vec<String>> { part.split(['(', ')']).filter(|e| e.contains(';')).map(|e| e.split(';').map(String::from).collect()).collect() };
    let allowed = entries(dacl);
    assert!(dacl.starts_with("D:P") && allowed.iter().all(|e| e[..3] == ["A", "", "FA"]), "{s}");
    let mut who: Vec<String> = allowed.iter().map(|e| in_full(&e[5])).collect();
    let mut want = vec![this_account(), "S-1-5-18".to_string()];
    who.sort();
    want.sort();
    assert_eq!(who, want, "{s}");
    // Windows writes the rights of the label in an order of its own.
    let [label] = &entries(label)[..] else { panic!("{s}") };
    assert!(label[0] == "ML" && label[2].contains("NR") && label[2].contains("NW") && label[5] == "ME", "{s}");
    assert!(fs::metadata(p).unwrap().file_attributes() & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED != 0);
}

#[test]
fn a_new_file_is_private() {
    let (_p, dir) = temp();
    let mut s = UserStore::open(&dir);
    assert_eq!(add(&mut s, "閱心"), Ok(Added::New));
    is_private(&dir.join(FILE));
    assert!(!dir.join(TMP).exists());
    // Still so after the second write replaced it.
    assert_eq!(add(&mut s, "悅心"), Ok(Added::New));
    is_private(&dir.join(FILE));
    assert_eq!(count(&UserStore::open(&dir)), 2);
}

#[test]
fn links_and_junctions_are_never_written() {
    let (p, dir) = temp();
    let file = dir.join(FILE);
    let target = p.join("target.tsv");
    fs::write(&target, body()).unwrap();
    let before = security(&target);
    let refused = |what: &str| {
        let mut s = UserStore::open(&dir);
        assert_eq!((s.unavailable(), count(&s)), (Some(Why::Link), 0), "{what}");
        assert_eq!(add(&mut s, "悅心"), Err(Refused::Unavailable), "{what}");
        assert_eq!(s.remove(&["ㄩㄝˋ".into(), "ㄒㄧㄣ".into()], "閱心"), Err(Refused::Unavailable), "{what}");
        assert!(!dir.join(CORRUPT).exists() && !dir.join(TMP).exists(), "{what}");
    };

    symlink_file(&target, &file).unwrap();
    refused("symbolic link");
    assert!(fs::symlink_metadata(&file).unwrap().is_symlink());
    fs::remove_file(&file).unwrap();

    fs::hard_link(&target, &file).unwrap();
    // Also while something else has the other name open.
    let other = fs::File::open(&target).unwrap();
    refused("hard link");
    drop(other);
    fs::remove_file(&file).unwrap();

    fs::create_dir(&file).unwrap();
    refused("directory");
    fs::remove_dir(&file).unwrap();

    fs::create_dir(p.join("elsewhere")).unwrap();
    fs::write(p.join("elsewhere").join("keep"), b"keep").unwrap();
    junction(&file, &p.join("elsewhere"));
    refused("junction");
    assert_eq!(fs::read(p.join("elsewhere").join("keep")).unwrap(), b"keep");

    assert_eq!(fs::read_to_string(&target).unwrap(), body());
    assert_eq!(security(&target), before);
}

#[test]
fn a_directory_behind_a_junction_is_refused() {
    let (p, dir) = temp();
    junction(&p.join("link"), &dir);
    assert_eq!(UserStore::open(&p.join("link")).unavailable(), Some(Why::Io));
    assert_eq!(UserStore::open(&p.join("link").join("child")).unavailable(), Some(Why::Io));
    assert!(!dir.join("child").exists());
    // Once the directory is one, the next change opens it.
    let link = p.join("link");
    let mut s = UserStore::open(&link);
    assert_eq!((add(&mut s, "閱心"), s.unavailable()), (Err(Refused::Unavailable), Some(Why::Io)));
    fs::remove_dir(&link).unwrap();
    fs::create_dir(&link).unwrap();
    assert_eq!((add(&mut s, "閱心"), s.unavailable(), count(&s)), (Ok(Added::New), None, 1));
    is_private(&link.join(FILE));
    assert!(!dir.join(FILE).exists(), "nothing went through the junction");
}

#[test]
fn a_link_at_the_temporary_is_not_written_through() {
    let (p, dir) = temp();
    let mut s = UserStore::open(&dir);
    fs::write(p.join("victim"), b"keep").unwrap();
    symlink_file(p.join("victim"), dir.join(TMP)).unwrap();
    assert_eq!(add(&mut s, "閱心"), Ok(Added::New));
    assert_eq!(fs::read(p.join("victim")).unwrap(), b"keep");
    assert!(!fs::symlink_metadata(dir.join(FILE)).unwrap().is_symlink());
}

#[test]
fn a_broken_file_is_set_aside_as_a_private_one() {
    let (_p, dir) = temp();
    fs::write(dir.join(FILE), b"broken").unwrap();
    let s = UserStore::open(&dir);
    assert_eq!((s.unavailable(), s.has_corrupt(), dir.join(FILE).exists()), (None, true, false));
    is_private(&dir.join(CORRUPT));
    drop(s);
    // The place is taken now, and a rename that may not replace anything must not.
    fs::write(dir.join(FILE), b"broken again").unwrap();
    assert_eq!(UserStore::open(&dir).unavailable(), Some(Why::CorruptKept));
    assert_eq!(fs::read(dir.join(CORRUPT)).unwrap(), b"broken");
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), b"broken again");
}

/// A backup restored by an elevated tool can belong to another account. Giving a file away needs a privilege, so without it only the
/// decision is tested (`what_is_not_a_plain_file_of_ours_is_refused` in user_store.rs).
#[test]
fn a_file_of_another_account_is_never_written() {
    let (_p, dir) = temp();
    let file = dir.join(FILE);
    fs::write(&file, body()).unwrap();
    if !Command::new("icacls").arg(&file).args(["/setowner", "*S-1-5-18"]).output().unwrap().status.success() {
        eprintln!("not run: this account cannot give a file away");
        return;
    }
    let mut s = UserStore::open(&dir);
    assert_eq!(s.unavailable(), Some(Why::Owner));
    assert_eq!(add(&mut s, "悅心"), Err(Refused::Unavailable));
    assert_eq!(s.clear(), Err(Refused::Failed), "nor deleted");
    assert_eq!(fs::read_to_string(&file).unwrap(), body());
}

/// Changing the layout opens the files in a new engine while the old one is still there.
#[test]
fn a_second_store_opens_beside_the_first() {
    let (_p, dir) = temp();
    let mut old = UserStore::open(&dir);
    assert_eq!(add(&mut old, "閱心"), Ok(Added::New));
    let mut new = UserStore::open(&dir);
    assert_eq!((new.unavailable(), count(&new)), (None, 1));
    assert_eq!(add(&mut new, "悅心"), Ok(Added::New));
    drop(old);
    assert_eq!(count(&UserStore::open(&dir)), 2);
}

#[test]
fn clearing_takes_a_link_and_not_its_target() {
    let (p, dir) = temp();
    fs::write(p.join("target"), b"keep").unwrap();
    symlink_file(p.join("target"), dir.join(FILE)).unwrap();
    let mut s = UserStore::open(&dir);
    assert_eq!(s.clear(), Ok(()));
    assert!(fs::symlink_metadata(dir.join(FILE)).is_err());
    assert_eq!(fs::read(p.join("target")).unwrap(), b"keep");
    assert_eq!(add(&mut s, "閱心"), Ok(Added::New));
}
