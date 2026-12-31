//! Reads the file of words the user picked in 匯入… (docs/spec/windows-tip.md §7, SEC-03). The path is checked, and the file opened, as for a Double Pinyin
//! file (`shuangpin_store`): a plain path on a local drive, looked at first without following anything, a regular file on a disk whose final path is
//! `\\?\X:\…`, and never more than one byte past the longest file there may be. What is in it only the core reads.
//!
//! R2: no path and nothing of the file reaches a log; the texts are fixed.
#[cfg(windows)]
use shanjie_win_proto::wipe::Zeroed;

/// Why there is nothing to look at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FileError {
    BadPath,
    Unreadable,
    Size,
}

impl FileError {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::BadPath => "只能匯入本機磁碟上的一般檔案。",
            Self::Unreadable => "無法讀取這個檔案。",
            Self::Size => "檔案是空的或超過 1 MiB。",
        }
    }
}

/// The whole file at `path` (no NUL).
#[cfg(windows)]
pub(crate) fn read(path: &[u16]) -> Result<Zeroed<Vec<u8>>, FileError> {
    use crate::shuangpin_store::{open_source, read_bounded, validate_source_path, ImportError};
    if !validate_source_path(path) {
        return Err(FileError::BadPath);
    }
    let bytes = open_source(path).and_then(|h| read_bounded(h.0, shanjie_win_proto::user_words::IMPORT_MAX_BYTES));
    bytes.map_err(|e| match e {
        ImportError::BadPath => FileError::BadPath,
        ImportError::Size => FileError::Size,
        _ => FileError::Unreadable,
    })
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use shanjie_win_proto::user_words::IMPORT_MAX_BYTES;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct Folder(PathBuf);

    impl Folder {
        fn new(tag: &str) -> Folder {
            let p = std::env::temp_dir().join(format!("shanjie-settings-words-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("a folder of its own");
            Folder(p)
        }

        fn file(&self, name: &str, bytes: &[u8]) -> Vec<u16> {
            std::fs::write(self.0.join(name), bytes).expect("a file");
            units(&self.0.join(name))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn units(p: &Path) -> Vec<u16> {
        p.as_os_str().to_string_lossy().encode_utf16().collect()
    }

    fn refused(path: &[u16]) -> FileError {
        read(path).err().expect("refused")
    }

    #[test]
    fn a_file_is_read_whole_within_its_limits() {
        let f = Folder::new("size");
        for n in [1, 65_536, 65_537, IMPORT_MAX_BYTES] {
            let bytes: Vec<u8> = (0..n).map(|i| i as u8).collect();
            assert!(read(&f.file("詞.tsv", &bytes)).is_ok_and(|got| *got == bytes), "{n} bytes");
        }
        assert_eq!(refused(&f.file("empty.tsv", b"")), FileError::Size);
        assert_eq!(refused(&f.file("long.tsv", &vec![b'a'; IMPORT_MAX_BYTES + 1])), FileError::Size);
    }

    #[test]
    fn only_a_regular_file_on_a_local_drive_is_read() {
        let f = Folder::new("paths");
        f.file("a.tsv", b"x");
        assert_eq!(refused(&units(&f.0.join("no.tsv"))), FileError::Unreadable);
        assert_eq!(refused(&units(&f.0)), FileError::BadPath, "a folder");
        let at = units(&f.0.join("a.tsv")).iter().map(|u| char::from_u32(u32::from(*u)).unwrap()).collect::<String>();
        let share = format!(r"\\localhost\{}${}", &at[..1], &at[2..]);
        for bad in [share.as_str(), &format!(r"\\?\{at}"), &format!("{at}:stream"), &at.replace('\\', "/"), r"C:\NUL", r"C:\x\..\a.tsv", "a.tsv", ""] {
            assert_eq!(refused(&bad.encode_utf16().collect::<Vec<_>>()), FileError::BadPath, "{bad}");
        }
        // A junction in the way is followed by the final path; one in place of the file is not a file. A symbolic link takes a right this test may not have.
        let junction = f.0.join("junction");
        let made = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&junction).arg(&f.0).output().is_ok_and(|o| o.status.success());
        assert!(made, "a junction");
        assert_eq!(refused(&units(&junction)), FileError::BadPath);
        let link = f.0.join("link.tsv");
        if std::os::windows::fs::symlink_file(f.0.join("a.tsv"), &link).is_ok() {
            assert_eq!(refused(&units(&link)), FileError::BadPath);
        }
        let _ = std::fs::remove_dir(&junction);
    }

    #[test]
    fn what_was_read_is_zeroed() {
        let f = Folder::new("wiped");
        let long = f.file("long.tsv", "閱心".repeat(IMPORT_MAX_BYTES / 6 + 1).as_bytes());
        let short = f.file("short.tsv", "閱心".repeat(100).as_bytes());
        let _w = Watch::new(&["閱心"]);
        drop(read(&short).ok().expect("read"));
        assert_eq!(refused(&long), FileError::Size);
        assert_eq!(freed::seen(), 0);
    }
}
