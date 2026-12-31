//! `userwords.tsv`, the file of the words the user added by hand (`user_words` has its format), in the directory of the learning file.
//!
//! The learning file (`learn_store`) may start over empty when something is wrong with it: what it held is learned again. These words are
//! not, so the rules differ, and of that module only the low-level parts are used here:
//! - Something at the file's name that is not a plain file of ours (a link, a FIFO, a file of another account or with a second name) is
//!   never "nothing, start empty": the next write would replace what the user put there. Nothing is written until it is gone.
//! - A broken file is set aside, but only when it is opened and nothing was set aside before. One that breaks while it is in use is left
//!   where it is, and the words in memory stay: starting over empty there would let the next change write them out of existence.
//! - Every change is a whole new file. It goes in place only when it is known to be complete, and it is made from the file as it is now, so
//!   an edit from outside stays, up to the moment of the rename (`Dir::replace`, and `UserStore::load` for a broken one).
//!
//! The caller holds the lock that keeps a second process out, as for the learning file. No path and no word leaves this module except as data.

use crate::learn_store::StoreError;
use crate::user_words::{check, parse_import_bytes, ImportSummary, Unreadable, UserWords, MAX_BYTES, MAX_WORDS};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use unix::{Dir, FileId};
#[cfg(windows)]
use win::{Dir, FileId};

pub const FILE: &str = "userwords.tsv";
pub const TMP: &str = "userwords.tsv.tmp";
pub const CORRUPT: &str = "userwords.tsv.corrupt";

/// Why the file is neither read nor written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Not a plain file, or a file with a second name.
    Link,
    /// The file or the directory belongs to another account.
    Owner,
    /// Written by a later version.
    Newer,
    /// Broken when it was opened, and an earlier broken file is still there.
    CorruptKept,
    /// Broken since it was opened, or broken and still changing when it was.
    Broken,
    Io,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    New,
    /// It was there before; the file is not touched.
    Already,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Unavailable,
    /// Nothing may be learned from this text (`Engine::user_word_add`).
    Gate,
    /// Not a word or not its reading (`user_words::check`).
    Invalid,
    /// `MAX_WORDS` words, or `MAX_BYTES` with this one.
    Full,
    /// The file is not the one the caller was shown.
    Stale,
    /// The change is not on disk. What was there before still is, except for what `clear` could delete.
    Failed,
}

/// Why the file was not replaced.
enum Stop {
    Refused(Refused),
    /// Another file stands there than the one the change was made from.
    Raced,
}

impl From<Refused> for Stop {
    fn from(r: Refused) -> Stop {
        Stop::Refused(r)
    }
}

impl From<StoreError> for Stop {
    fn from(_: StoreError) -> Stop {
        Stop::Refused(Refused::Failed)
    }
}

impl From<std::io::Error> for Stop {
    fn from(_: std::io::Error) -> Stop {
        Stop::Refused(Refused::Failed)
    }
}

/// What to do with something found at the file's name that is not to be read, `None` for a plain file of ours.
fn refusal(plain: bool, names: u64, ours: bool) -> Option<Why> {
    if !plain || names != 1 {
        Some(Why::Link)
    } else if !ours {
        Some(Why::Owner)
    } else {
        None
    }
}

pub struct UserStore {
    path: PathBuf,
    /// `None` when the directory could not be used, the last time it was tried.
    dir: Option<Dir>,
    /// Not empty while `why` is set when the file went bad after it was read.
    words: UserWords,
    /// The file `words` is the content of, `None` when there is none.
    seen: Option<FileId>,
    why: Option<Why>,
}

struct WipedBytes(Vec<u8>);

impl WipedBytes {
    fn with_capacity(cap: usize) -> Self {
        Self(Vec::with_capacity(cap))
    }

    fn extend_wiped(&mut self, src: &[u8]) {
        let need = self.0.len() + src.len();
        if need > self.0.capacity() {
            let new_cap = need.max(self.0.capacity().saturating_mul(2)).max(64);
            let mut next = Vec::with_capacity(new_cap);
            next.extend_from_slice(&self.0);
            crate::user_words::wipe_bytes(&mut self.0);
            self.0 = next;
        }
        self.0.extend_from_slice(src);
    }
}

impl std::ops::Deref for WipedBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for WipedBytes {
    fn drop(&mut self) {
        crate::user_words::wipe_bytes(&mut self.0);
    }
}

struct WipedChunk([u8; 8192]);

impl WipedChunk {
    fn new() -> Self {
        Self([0u8; 8192])
    }
}

impl Drop for WipedChunk {
    fn drop(&mut self) {
        crate::user_words::zero_bytes(&mut self.0);
    }
}

impl UserStore {
    /// Creates the directory if needed. The file itself is made by the first word.
    pub fn open(dir: &Path) -> UserStore {
        let mut s = UserStore { path: dir.to_path_buf(), dir: None, words: UserWords::default(), seen: None, why: None };
        s.open_dir();
        s
    }

    /// For `open`, and again for whatever the user does with the list as long as the directory could not be used: once it is put right, trying again
    /// is enough. Not for reading the words, which every key does.
    fn open_dir(&mut self) {
        match Dir::open(&self.path) {
            Ok(dir) => self.dir = Some(dir),
            Err(why) => self.why = Some(why),
        }
        self.load();
        if let (Some(dir), None) = (&self.dir, self.why) {
            // Left by a process that ended in the middle of a write. It can hold a word that was removed since, and the next write may be far off.
            let _ = dir.remove_temporary();
        }
    }

    fn load(&mut self) {
        let Some(dir) = &self.dir else { return };
        for again in [true, false] {
            (self.words, self.seen, self.why) = (UserWords::default(), None, None);
            match dir.read() {
                Ok(None) => {}
                Ok(Some(found)) => match UserWords::parse(&found.bytes) {
                    Ok(words) => (self.words, self.seen) = (words, Some(found.id)),
                    Err(Unreadable::Newer) => self.why = Some(Why::Newer),
                    Err(Unreadable::Bad) => {
                        #[cfg(test)]
                        fault::at(fault::Step::SetAside);
                        // As in `Dir::replace`: another program can have saved a good one since, which is not to go with the broken one.
                        if dir.look() == Ok(Some(found.id)) {
                            self.why = dir.set_aside(found).err();
                        } else if again {
                            continue;
                        } else {
                            self.why = Some(Why::Broken); // it stays, and every change reads it again
                        }
                    }
                },
                Err(why) => self.why = Some(why),
            }
            return;
        }
    }

    /// Before every change: reads the file again if it is not the one `words` came from. A restored backup or an edit by hand must not be
    /// overwritten with what this process remembers. No file means the user took it away. Anything else that is not a file to read leaves
    /// `words` and the disk as they are, whatever `load` would do with it.
    fn refresh(&mut self) -> Result<(), Refused> {
        #[cfg(test)]
        fault::at(fault::Step::Refresh);
        if self.dir.is_none() {
            self.open_dir();
            return if self.why.is_none() { Ok(()) } else { Err(Refused::Unavailable) };
        }
        let dir = self.dir.as_ref().ok_or(Refused::Unavailable)?;
        if self.why.is_none() && dir.look() == Ok(self.seen) {
            return Ok(());
        }
        let why = match dir.read() {
            Ok(None) => {
                (self.words, self.seen, self.why) = (UserWords::default(), None, None);
                return Ok(());
            }
            Ok(Some(found)) => match UserWords::parse(&found.bytes) {
                Ok(mut words) => {
                    words.keep_suspended(&self.words);
                    (self.words, self.seen, self.why) = (words, Some(found.id), None);
                    return Ok(());
                }
                Err(Unreadable::Newer) => Why::Newer,
                Err(Unreadable::Bad) if self.why == Some(Why::CorruptKept) => Why::CorruptKept,
                Err(Unreadable::Bad) => Why::Broken,
            },
            Err(why) => why,
        };
        self.why = Some(why);
        Err(Refused::Unavailable)
    }

    /// `None`: words can be added.
    pub fn unavailable(&self) -> Option<Why> {
        self.why
    }

    pub fn words(&self) -> &UserWords {
        &self.words
    }

    /// Whether a broken file was set aside and is still there.
    pub fn has_corrupt(&self) -> bool {
        self.dir.as_ref().is_some_and(Dir::has_corrupt)
    }

    /// Adds `word` read as `reading` (its syllables separated by one space); `known` says whether the lexicon has a syllable.
    pub fn add(&mut self, reading: &str, word: &str, known: impl Fn(&str) -> bool) -> Result<Added, Refused> {
        self.change(|s| {
            s.refresh()?;
            let (reading, word) = check(reading, word, &known).ok_or(Refused::Invalid)?;
            if s.words.is_suspended(&reading, &word) {
                // The user wants it after all. Its line is still there.
                s.words.suspend(&reading, &word, false);
                return Ok(Added::New);
            }
            if s.words.has(&reading, &word) {
                return Ok(Added::Already);
            }
            if s.words.len() >= MAX_WORDS {
                return Err(Refused::Full.into());
            }
            s.write(s.words.with(&reading, &word), false)?;
            Ok(Added::New)
        })
    }

    /// Atomically applies a CSV/TSV batch import via `UserStore::change`.
    /// Fails closed with `Refused::Full` if `len() + net_new_lines > MAX_WORDS`, serialized bytes
    /// exceed `MAX_BYTES`, or re-parsed `kept_lines()` differs from the current file.
    /// Existing `suspended` entries matched by the batch are kept in-place (zero duplicate lines)
    /// and un-suspended strictly after `Dir::replace()` succeeds.
    /// Returns `(summary, imported_entries)` (newly added plus re-activated entries) so the caller can clear matching `barred` entries.
    pub fn import_words(
        &mut self,
        bytes: &[u8],
        format: u32,
        col_order: u32,
        known: impl Fn(&str) -> bool,
    ) -> Result<(ImportSummary, Vec<(Vec<String>, String)>), Refused> {
        struct ZeroBytesGuard(Vec<u8>);
        impl Drop for ZeroBytesGuard {
            fn drop(&mut self) {
                crate::user_words::wipe_bytes(&mut self.0);
            }
        }

        self.change(|s| {
            s.refresh()?;
            let mut parsed = parse_import_bytes(bytes, format, col_order, &s.words, &known).map_err(|()| Refused::Invalid)?;
            if parsed.summary.valid_new == 0 {
                let summary = ImportSummary {
                    valid_new: 0,
                    duplicate: parsed.summary.duplicate,
                    invalid: parsed.summary.invalid,
                    over_cap: parsed.summary.over_cap,
                    applied: false,
                    errors: std::mem::take(&mut parsed.summary.errors),
                };
                return Ok((summary, Vec::new()));
            }
            if s.words.len().saturating_add(parsed.net_new_lines) > MAX_WORDS {
                return Err(Refused::Full.into());
            }
            let next_bytes = ZeroBytesGuard(s.words.with_batch(&parsed.to_add));
            if next_bytes.0.len() as u64 > MAX_BYTES {
                return Err(Refused::Full.into());
            }
            let mut next_words = UserWords::parse(&next_bytes.0).map_err(|_| Refused::Full)?;
            if next_words.kept_lines() != s.words.kept_lines() {
                return Err(Refused::Full.into());
            }
            next_words.keep_suspended(&s.words);
            let dir = s.dir.as_ref().ok_or(Refused::Unavailable)?;
            s.seen = dir.replace(&next_bytes.0, false, s.seen)?;
            // Strictly post-rename: un-suspend re-activated entries and commit `next_words` only after Dir::replace() succeeded.
            // `UserWords::drop` automatically wipes the superseded `s.words` (and `next_words` on any error path).
            let reactivated = std::mem::take(&mut parsed.reactivate);
            for (r, w) in &reactivated {
                next_words.suspend(r, w, false);
            }
            let mut imported = std::mem::take(&mut parsed.to_add);
            imported.extend(reactivated);
            s.words = next_words;
            let summary = ImportSummary {
                valid_new: parsed.summary.valid_new,
                duplicate: parsed.summary.duplicate,
                invalid: parsed.summary.invalid,
                over_cap: parsed.summary.over_cap,
                applied: true,
                errors: std::mem::take(&mut parsed.summary.errors),
            };
            Ok((summary, imported))
        })
    }

    /// The first half of a removal: the word is out of use from here on, and stays in the list and in the file until `remove`. Returns its
    /// entry; no error when there is no such word.
    pub fn suspend(&mut self, reading: &str, word: &str) -> Result<(Vec<String>, String), Refused> {
        self.refresh()?;
        let (reading, word) = check(reading, word, |_| true).ok_or(Refused::Invalid)?;
        self.words.suspend(&reading, &word, true);
        Ok((reading, word))
    }

    /// Whether the word was there.
    pub fn remove(&mut self, reading: &[String], word: &str) -> Result<bool, Refused> {
        self.change(|s| {
            s.refresh()?;
            if !s.words.has(reading, word) {
                return Ok(false);
            }
            s.write(s.words.without(reading, word), true)?;
            Ok(true)
        })
    }

    /// Removes for good what cannot be read: with `kept` the lines that are not used, with `corrupt` the broken file that was set aside.
    /// `version` is the `UserWords::gen` the caller was shown. It is compared after the file was read again, so lines that came in since
    /// are never removed unseen.
    pub fn discard(&mut self, version: u64, kept: bool, corrupt: bool) -> Result<(), Refused> {
        self.change(|s| {
            let ready = s.refresh();
            // Two broken files: the older one can go, there are no lines to talk about.
            let two_broken = s.why == Some(Why::CorruptKept) && !kept;
            if !two_broken {
                ready?;
            }
            if version != s.words.gen() {
                return Err(Refused::Stale.into());
            }
            if kept && s.words.kept_lines() > 0 {
                s.write(s.words.without_kept(), true)?;
            }
            if corrupt {
                let dir = s.dir.as_ref().ok_or(Refused::Unavailable)?;
                dir.delete(CORRUPT).map_err(|_| Refused::Failed)?;
                dir.sync();
                if two_broken {
                    // Nothing in memory to lose, and the place for the other one is free now.
                    s.load();
                }
            }
            Ok(())
        })
    }

    /// Deletes everything, a file that is `unavailable` included: that is what was asked for. Of a link only the link goes; what is no file
    /// or belongs to another account stays and makes this fail. When the file itself stays, so does the list: the user must see that the words
    /// are still there.
    pub fn clear(&mut self) -> Result<(), Refused> {
        if self.dir.is_none() {
            self.open_dir();
        }
        let dir = self.dir.as_ref().ok_or(Refused::Unavailable)?;
        // Every name is tried even after a failure.
        let gone = [FILE, TMP, CORRUPT].map(|n| dir.delete(n).is_ok());
        dir.sync();
        // The file that is still there, or none. What cannot be read is not listed either; `why` says so.
        if self.refresh().is_err() {
            (self.words, self.seen) = (UserWords::default(), None);
        }
        if gone.contains(&false) { Err(Refused::Failed) } else { Ok(()) }
    }

    /// Makes `change`, which begins with `refresh`, and once more when the file became another one meanwhile: then from that one.
    fn change<T>(&mut self, change: impl Fn(&mut UserStore) -> Result<T, Stop>) -> Result<T, Refused> {
        let done = match change(self) {
            Err(Stop::Raced) => change(self),
            done => done,
        };
        done.map_err(|stop| match stop {
            Stop::Refused(r) => r,
            Stop::Raced => Refused::Failed,
        })
    }

    /// Puts `bytes`, made from `words`, in place of the file. `removing`: see `Dir::replace`.
    fn write(&mut self, bytes: Vec<u8>, removing: bool) -> Result<(), Stop> {
        let dir = self.dir.as_ref().ok_or(Refused::Unavailable)?;
        // Memory is what the next `open` would read. The header is ours, so the only thing that can be wrong is the size.
        let mut words = UserWords::parse(&bytes).map_err(|_| Refused::Full)?;
        words.keep_suspended(&self.words);
        self.seen = dir.replace(&bytes, removing, self.seen)?;
        self.words = words;
        Ok(())
    }
}

#[cfg(unix)]
mod unix {
    use super::{refusal, Stop, Why, CORRUPT, FILE, TMP};
    use crate::learn_store::{geteuid, open_dir, remove, StoreError, ELOOP, O_NOFOLLOW, O_NONBLOCK};
    use crate::user_words::MAX_BYTES;
    use std::fs::{self, File, Metadata, OpenOptions, Permissions};
    use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    /// Tells a file from the one that stood at the same name before, and from itself before an edit.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct FileId {
        file: (u64, u64),
        len: u64,
        modified: (i64, i64),
        changed: (i64, i64),
    }

    impl FileId {
        fn of(md: &Metadata) -> FileId {
            FileId { file: (md.dev(), md.ino()), len: md.len(), modified: (md.mtime(), md.mtime_nsec()), changed: (md.ctime(), md.ctime_nsec()) }
        }
    }

    pub struct Found {
        pub bytes: super::WipedBytes,
        pub id: FileId,
        file: File,
    }

    pub struct Dir(PathBuf);

    fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { geteuid() }
    }

    fn read_wiped(f: &mut File, cap: usize, hint: usize) -> Result<super::WipedBytes, Why> {
        let mut bytes = super::WipedBytes::with_capacity(hint.min(cap));
        let mut chunk = super::WipedChunk::new();
        while bytes.len() < cap {
            let want = (cap - bytes.len()).min(chunk.0.len());
            match f.read(&mut chunk.0[..want]) {
                Ok(0) => break,
                Ok(n) => bytes.extend_wiped(&chunk.0[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(Why::Io),
            }
        }
        Ok(bytes)
    }

    fn reads_back(f: &mut File, bytes: &[u8]) -> bool {
        f.seek(SeekFrom::Start(0)).is_ok() && read_wiped(f, (MAX_BYTES + 1) as usize, bytes.len()).is_ok_and(|back| &*back == bytes)
    }

    impl Dir {
        pub fn open(dir: &Path) -> Result<Dir, Why> {
            match open_dir(dir) {
                Ok(()) => Ok(Dir(dir.to_path_buf())),
                Err(StoreError::Ownership) => Err(Why::Owner),
                Err(StoreError::Io) => Err(Why::Io),
            }
        }

        fn file(&self) -> Result<Option<(File, FileId)>, Why> {
            // O_NONBLOCK: a FIFO opens at once instead of waiting for a writer.
            let f = match OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | O_NONBLOCK).open(self.0.join(FILE)) {
                Ok(f) => f,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(e) if e.raw_os_error() == Some(ELOOP) => return Err(Why::Link),
                Err(_) => return Err(Why::Io),
            };
            let md = f.metadata().map_err(|_| Why::Io)?;
            match refusal(md.is_file(), md.nlink(), md.uid() == euid()) {
                Some(why) => Err(why),
                None => Ok(Some((f, FileId::of(&md)))),
            }
        }

        pub fn look(&self) -> Result<Option<FileId>, Why> {
            Ok(self.file()?.map(|(_, id)| id))
        }

        /// At most one byte more than a file may have, which is enough to see that it has too many.
        pub fn read(&self) -> Result<Option<Found>, Why> {
            let Some((mut file, id)) = self.file()? else { return Ok(None) };
            let cap = (MAX_BYTES + 1) as usize;
            let hint = usize::try_from(id.len.min(MAX_BYTES + 1)).unwrap_or(cap);
            let bytes = read_wiped(&mut file, cap, hint)?;
            Ok(Some(Found { bytes, id, file }))
        }

        pub fn has_corrupt(&self) -> bool {
            fs::symlink_metadata(self.0.join(CORRUPT)).is_ok()
        }

        pub fn set_aside(&self, found: Found) -> Result<(), Why> {
            if self.has_corrupt() {
                return Err(Why::CorruptKept);
            }
            fs::rename(self.0.join(FILE), self.0.join(CORRUPT)).map_err(|_| Why::Io)?;
            // Through the descriptor, so never on anything a path points to by now.
            let _ = found.file.set_permissions(Permissions::from_mode(0o600));
            self.sync();
            Ok(())
        }

        /// A change of names is on disk only once the directory is. Whether that worked changes nothing for the caller: the names have
        /// changed already.
        pub fn sync(&self) -> bool {
            File::open(&self.0).and_then(|d| d.sync_all()).is_ok()
        }

        pub fn remove_temporary(&self) -> Result<(), StoreError> {
            remove(&self.0.join(TMP))
        }

        pub fn delete(&self, name: &str) -> Result<(), StoreError> {
            let p = self.0.join(name);
            match fs::symlink_metadata(&p) {
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Ok(md) if md.is_symlink() || (md.is_file() && md.uid() == euid()) => remove(&p),
                _ => Err(StoreError::Io),
            }
        }

        /// Writes `bytes` to a new file and gives it the file's name; an error means the old file is still there. Returns the new file, `None`
        /// when it cannot be told (it is read again before the next change then).
        ///
        /// When the drive does not confirm the data, an added word is not worth the words that are there, so nothing is replaced. For a word
        /// being removed (`removing`) the other choice is that it stays on disk, so it is enough that the new file reads back whole.
        ///
        /// `seen` is the file the bytes were made from. Writing takes long enough for another program to save the file, so it is looked at again
        /// right before the rename. What comes in after that look is lost: there is no rename that depends on what it replaces.
        pub fn replace(&self, bytes: &[u8], removing: bool, seen: Option<FileId>) -> Result<Option<FileId>, Stop> {
            let tmp = self.0.join(TMP);
            remove(&tmp)?;
            let written = (|| {
                #[cfg(test)]
                if super::fault::at(super::fault::Step::Create) {
                    return Err(StoreError::Io.into());
                }
                let mut f = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).custom_flags(O_NOFOLLOW).open(&tmp)?;
                #[cfg(test)]
                if super::fault::armed(super::fault::Step::Write) {
                    f.write_all(&bytes[..bytes.len() / 2])?;
                    super::fault::at(super::fault::Step::Write);
                    return Err(StoreError::Io.into());
                }
                f.write_all(bytes)?;
                // `sync_all` is F_FULLFSYNC on macOS: slow, and only for changes the user asks for one at a time.
                let synced = f.sync_all().is_ok();
                #[cfg(test)]
                let synced = synced && !super::fault::at(super::fault::Step::Sync);
                if !synced {
                    #[cfg(test)]
                    let removing = removing && !super::fault::at(super::fault::Step::ReadBack);
                    if !(removing && reads_back(&mut f, bytes)) {
                        return Err(StoreError::Io.into());
                    }
                }
                #[cfg(test)]
                if super::fault::at(super::fault::Step::Rename) {
                    return Err(StoreError::Io.into());
                }
                if self.look() != Ok(seen) {
                    return Err(Stop::Raced);
                }
                fs::rename(&tmp, self.0.join(FILE))?;
                Ok(f)
            })();
            let f = written.inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })?;
            #[cfg(test)]
            super::fault::at(super::fault::Step::Renamed);
            self.sync();
            Ok(f.metadata().ok().map(|md| FileId::of(&md)))
        }
    }
}

#[cfg(windows)]
mod win {
    use super::{refusal, Stop, Why, CORRUPT, FILE, TMP};
    use crate::learn_store::win::{
        create_private, delete_file_safe, discard, file_info, is_handle_owned_by_us, open_dir, open_handle_raw, rename_by_handle, set_aside,
        write_all_handle, OwnedHandle, TokenIdentity,
    };
    use crate::learn_store::StoreError;
    use crate::user_words::MAX_BYTES;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, GetFileType, ReadFile, SetFilePointerEx, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE,
    };

    /// Tells a file from the one that stood at the same name before, and from itself before an edit.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct FileId {
        file: (u32, u32, u32),
        len: (u32, u32),
        modified: (u32, u32),
    }

    impl FileId {
        fn of(i: &BY_HANDLE_FILE_INFORMATION) -> FileId {
            FileId {
                file: (i.dwVolumeSerialNumber, i.nFileIndexHigh, i.nFileIndexLow),
                len: (i.nFileSizeHigh, i.nFileSizeLow),
                modified: (i.ftLastWriteTime.dwHighDateTime, i.ftLastWriteTime.dwLowDateTime),
            }
        }
    }

    pub struct Found {
        pub bytes: super::WipedBytes,
        pub id: FileId,
        file: OwnedHandle,
        info: BY_HANDLE_FILE_INFORMATION,
    }

    pub struct Dir {
        path: PathBuf,
        /// Keeps the directory from being renamed or deleted under the paths made from `path`.
        _pin: OwnedHandle,
    }

    fn read_wiped(h: HANDLE, cap: usize, hint: usize) -> Result<super::WipedBytes, StoreError> {
        let mut out = super::WipedBytes::with_capacity(hint.min(cap));
        let mut chunk = super::WipedChunk::new();
        while out.len() < cap {
            let want = (cap - out.len()).min(chunk.0.len()) as u32;
            let mut got: u32 = 0;
            // SAFETY: `h` has `FILE_READ_DATA`; `chunk.0` is writable for `want` bytes.
            if unsafe { ReadFile(h, chunk.0.as_mut_ptr(), want, &mut got, ptr::null_mut()) } == 0 {
                return Err(StoreError::Io);
            }
            if got == 0 {
                break;
            }
            out.extend_wiped(&chunk.0[..got as usize]);
        }
        Ok(out)
    }

    fn reads_back(h: &OwnedHandle, bytes: &[u8]) -> bool {
        // SAFETY: `h` is an open file handle; a null result pointer is allowed.
        let at_start = unsafe { SetFilePointerEx(h.raw(), 0, ptr::null_mut(), FILE_BEGIN) } != 0;
        at_start && read_wiped(h.raw(), (MAX_BYTES + 1) as usize, bytes.len()).is_ok_and(|b| &*b == bytes)
    }

    impl Dir {
        pub fn open(dir: &Path) -> Result<Dir, Why> {
            match TokenIdentity::current().and_then(|tok| open_dir(dir, &tok)) {
                Ok((path, pin)) => Ok(Dir { path, _pin: pin }),
                Err(StoreError::Ownership) => Err(Why::Owner),
                Err(StoreError::Io) => Err(Why::Io),
            }
        }

        fn file(&self) -> Result<Option<(OwnedHandle, BY_HANDLE_FILE_INFORMATION)>, Why> {
            let h = match open_handle_raw(
                &self.path.join(FILE),
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                None,
            ) {
                Ok(h) => h,
                Err(ERROR_FILE_NOT_FOUND) => return Ok(None),
                Err(_) => return Err(Why::Io),
            };
            // SAFETY: `h` is a valid open handle.
            let disk = unsafe { GetFileType(h.raw()) } == FILE_TYPE_DISK;
            let info = file_info(h.raw()).map_err(|_| Why::Io)?;
            let plain = disk && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0;
            let ours = TokenIdentity::current().and_then(|tok| is_handle_owned_by_us(h.raw(), &tok)).map_err(|_| Why::Io)?;
            match refusal(plain, info.nNumberOfLinks.into(), ours) {
                Some(why) => Err(why),
                None => Ok(Some((h, info))),
            }
        }

        pub fn look(&self) -> Result<Option<FileId>, Why> {
            Ok(self.file()?.map(|(_, info)| FileId::of(&info)))
        }

        /// At most one byte more than a file may have, which is enough to see that it has too many.
        pub fn read(&self) -> Result<Option<Found>, Why> {
            let Some((file, info)) = self.file()? else { return Ok(None) };
            let cap = (MAX_BYTES + 1) as usize;
            let file_len = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
            let hint = usize::try_from(file_len.min(MAX_BYTES + 1)).unwrap_or(cap);
            let bytes = read_wiped(file.raw(), cap, hint).map_err(|_| Why::Io)?;
            Ok(Some(Found { bytes, id: FileId::of(&info), file, info }))
        }

        pub fn has_corrupt(&self) -> bool {
            std::fs::symlink_metadata(self.path.join(CORRUPT)).is_ok()
        }

        pub fn set_aside(&self, found: Found) -> Result<(), Why> {
            if self.has_corrupt() {
                return Err(Why::CorruptKept);
            }
            TokenIdentity::current()
                .and_then(|tok| set_aside(&self.path.join(FILE), &self.path.join(CORRUPT), found.file, &found.info, &tok, false))
                .map_err(|_| Why::Io)
        }

        /// Windows has no call that puts a directory's names on disk; the new file itself is flushed before it gets its name.
        pub fn sync(&self) -> bool {
            true
        }

        pub fn remove_temporary(&self) -> Result<(), StoreError> {
            delete_file_safe(&self.path.join(TMP))
        }

        pub fn delete(&self, name: &str) -> Result<(), StoreError> {
            let p = self.path.join(name);
            match open_handle_raw(
                &p,
                FILE_READ_ATTRIBUTES | READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                None,
            ) {
                Ok(h) => {
                    let link = file_info(h.raw())?.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                    if !link && !is_handle_owned_by_us(h.raw(), &TokenIdentity::current()?)? {
                        return Err(StoreError::Io);
                    }
                }
                Err(ERROR_FILE_NOT_FOUND) => return Ok(()),
                Err(_) => return Err(StoreError::Io),
            }
            delete_file_safe(&p)
        }

        /// As the Unix one: an error means the old file is still there, and only for a word being removed is it enough that a file the drive
        /// did not confirm reads back whole. `seen` and what it cannot see are the same too.
        pub fn replace(&self, bytes: &[u8], removing: bool, seen: Option<FileId>) -> Result<Option<FileId>, Stop> {
            let tmp = self.path.join(TMP);
            #[cfg(test)]
            if super::fault::at(super::fault::Step::Create) {
                return Err(StoreError::Io.into());
            }
            let h = create_private(&tmp, FILE_READ_DATA, &TokenIdentity::current()?)?;
            let written = (|| {
                #[cfg(test)]
                if super::fault::armed(super::fault::Step::Write) {
                    write_all_handle(h.raw(), &bytes[..bytes.len() / 2])?;
                    super::fault::at(super::fault::Step::Write);
                    return Err(StoreError::Io.into());
                }
                write_all_handle(h.raw(), bytes)?;
                // SAFETY: `h` is a valid open handle with write access.
                let synced = unsafe { FlushFileBuffers(h.raw()) } != 0;
                #[cfg(test)]
                let synced = synced && !super::fault::at(super::fault::Step::Sync);
                if !synced {
                    #[cfg(test)]
                    let removing = removing && !super::fault::at(super::fault::Step::ReadBack);
                    if !(removing && reads_back(&h, bytes)) {
                        return Err(StoreError::Io.into());
                    }
                }
                #[cfg(test)]
                if super::fault::at(super::fault::Step::Rename) {
                    return Err(StoreError::Io.into());
                }
                if self.look() != Ok(seen) {
                    return Err(Stop::Raced);
                }
                Ok(rename_by_handle(h.raw(), &self.path.join(FILE), true)?)
            })();
            if let Err(stop) = written {
                discard(h, &tmp);
                return Err(stop);
            }
            #[cfg(test)]
            super::fault::at(super::fault::Step::Renamed);
            let id = file_info(h.raw()).ok().map(|i| FileId::of(&i));
            drop(h);
            // The time of the last write can still change when the handle closes, so it is read again then; not when another file is there.
            let now = self.look().ok().flatten();
            Ok(if now.map(|n| (n.file, n.len)) == id.map(|i| (i.file, i.len)) { now } else { id })
        }
    }
}

/// Makes a step of `Dir::replace` fail, or end the process there as far as the files can tell; or does something else at a step, as another
/// program would.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::{Cell, RefCell};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Step {
        /// The look at the file every change begins with.
        Refresh,
        /// Between reading a broken file and moving it.
        SetAside,
        Create,
        /// After half of the bytes: a full disk.
        Write,
        Sync,
        ReadBack,
        Rename,
        /// Between the rename and what follows it.
        Renamed,
    }

    thread_local! {
        static STEPS: RefCell<Vec<Step>> = const { RefCell::new(Vec::new()) };
        static END: Cell<bool> = const { Cell::new(false) };
        static MEANWHILE: RefCell<Vec<(Step, Box<dyn FnOnce()>)>> = const { RefCell::new(Vec::new()) };
    }

    /// `what` happens the next time the step is reached; of several for one step one happens each time.
    pub fn meanwhile(step: Step, what: impl FnOnce() + 'static) {
        MEANWHILE.with_borrow_mut(|m| m.push((step, Box::new(what))));
    }

    pub fn arm(steps: &[Step], end: bool) {
        STEPS.set(steps.to_vec());
        END.set(end);
    }

    pub fn disarm() {
        STEPS.take();
        END.set(false);
    }

    pub fn armed(step: Step) -> bool {
        STEPS.with_borrow(|s| s.contains(&step))
    }

    /// Whether the step fails. Does not return when the process is to end there: no clean-up of `replace` runs.
    pub fn at(step: Step) -> bool {
        let next = MEANWHILE.with_borrow_mut(|m| m.iter().position(|x| x.0 == step).map(|i| m.remove(i).1));
        if let Some(what) = next {
            what();
        }
        if armed(step) && END.get() {
            std::panic::resume_unwind(Box::new(()));
        }
        armed(step)
    }
}

#[cfg(test)]
mod tests {
    use super::fault::{arm, disarm, meanwhile, Step};
    use super::*;
    use std::fs;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const START: &str = "#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\nㄩㄝˋ ㄒㄧㄣ\t悅心\nunused\n";

    fn holding(text: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("shanjie-user-fault-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE), text).unwrap();
        dir
    }

    fn reading() -> Vec<String> {
        vec!["ㄩㄝˋ".into(), "ㄒㄧㄣ".into()]
    }

    type Op = fn(&mut UserStore) -> Result<(), Refused>;
    /// (name, whether something is removed, the change, the file after it)
    fn ops() -> [(&'static str, bool, Op, String); 3] {
        [
            ("add", false, |s| s.add("ㄩㄝˋ ㄒㄧㄣ", "月心", |_| true).map(|_| ()), START.replace("unused", "ㄩㄝˋ ㄒㄧㄣ\t月心\nunused")),
            ("remove", true, |s| s.remove(&reading(), "閱心").map(|_| ()), START.replace("ㄩㄝˋ ㄒㄧㄣ\t閱心\n", "")),
            ("discard", true, |s| s.discard(s.words().gen(), true, false), START.replace("unused\n", "")),
        ]
    }

    /// Nothing holds the directory or a file in it any more, as after the end of a process. Windows moves no directory that is in use; a scanner
    /// can be in it for a moment, which passes.
    fn all_closed(dir: &Path) -> bool {
        let moved = |from: &Path, to: &Path| {
            (0..100).any(|i| {
                std::thread::sleep(std::time::Duration::from_millis(if i == 0 { 0 } else { 20 }));
                fs::rename(from, to).is_ok()
            })
        };
        let aside = dir.with_extension("aside");
        moved(dir, &aside) && moved(&aside, dir)
    }

    fn same(a: &UserWords, b: &UserWords) -> bool {
        a.iter().eq(b.iter()) && a.kept_lines() == b.kept_lines()
    }

    #[test]
    fn every_fault_leaves_old_or_new() {
        for (name, removing, op, new) in ops() {
            for step in [Step::Create, Step::Write, Step::Sync, Step::Rename, Step::Renamed] {
                for end in [false, true] {
                    let what = format!("{name}, {step:?}, {}", if end { "ends" } else { "fails" });
                    let dir = holding(START);
                    let mut s = UserStore::open(&dir);
                    arm(&[step], end);
                    let result = catch_unwind(AssertUnwindSafe(|| op(&mut s)));
                    disarm();
                    assert_eq!(result.is_err(), end, "{what}: the step was reached");

                    let disk = fs::read_to_string(dir.join(FILE)).unwrap();
                    let replaced = step == Step::Renamed || (step == Step::Sync && removing && !end);
                    assert!(disk == if replaced { new.as_str() } else { START }, "{what}: the file");
                    if let Ok(result) = result {
                        assert_eq!(result, if replaced { Ok(()) } else { Err(Refused::Failed) }, "{what}");
                        assert!(same(s.words(), &UserWords::parse(disk.as_bytes()).ok().unwrap()), "{what}: memory is not what the disk has");
                        assert!(!dir.join(TMP).exists(), "{what}: temporary left");
                        // The same change again, now that nothing is in the way.
                        assert_eq!(op(&mut s), Ok(()), "{what}: again");
                    }
                    drop(s);
                    assert!(all_closed(&dir), "{what}: still in use");
                    let mut s = UserStore::open(&dir);
                    assert!(!dir.join(TMP).exists(), "{what}: temporary left after opening");
                    assert_eq!(op(&mut s), Ok(()), "{what}: after opening again");
                    assert!(fs::read_to_string(dir.join(FILE)).unwrap() == new, "{what}: the file in the end");
                    drop(s);
                    fs::remove_dir_all(&dir).unwrap();
                }
            }
        }
    }

    /// An addition the drive did not confirm must not take the place of the words that are there.
    #[test]
    fn an_unconfirmed_addition_never_replaces_the_file() {
        let dir = holding(START);
        let mut s = UserStore::open(&dir);
        arm(&[Step::Sync], false);
        let r = s.add("ㄩㄝˋ ㄒㄧㄣ", "月心", |_| true);
        disarm();
        assert_eq!(r, Err(Refused::Failed));
        assert!(fs::read_to_string(dir.join(FILE)).unwrap() == START);
        assert!(!s.words().has(&reading(), "月心"));
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A removal goes ahead without the drive's word for it, but not when the new file is not whole: that would cost every other word.
    #[test]
    fn an_unconfirmed_removal_needs_a_whole_file() {
        let dir = holding(START);
        let mut s = UserStore::open(&dir);
        arm(&[Step::Sync, Step::ReadBack], false);
        let r = s.remove(&reading(), "閱心");
        disarm();
        assert_eq!(r, Err(Refused::Failed));
        assert!(fs::read_to_string(dir.join(FILE)).unwrap() == START);
        assert!(s.words().has(&reading(), "閱心"), "still there, so it can be removed again");
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// What another program saves while the new file is written, `n` telling one save from another.
    fn saved(n: usize) -> String {
        format!("{START}ㄩㄝˋ ㄒㄧㄣ\t越新\n").replace("unused", &"unused ".repeat(n))
    }

    /// The change is made again, from what is there now. Lines to be deleted for good are not the ones that were shown any more.
    #[test]
    fn an_edit_during_a_change_is_not_lost() {
        for (name, _, op, _) in ops() {
            let dir = holding(START);
            let mut s = UserStore::open(&dir);
            let file = dir.join(FILE);
            meanwhile(Step::Rename, move || fs::write(file, saved(1)).unwrap());
            let r = op(&mut s);
            let disk = fs::read_to_string(dir.join(FILE)).unwrap();
            let (result, want) = match name {
                "add" => (Ok(()), saved(1) + "ㄩㄝˋ ㄒㄧㄣ\t月心\n"),
                "remove" => (Ok(()), saved(1).replace("ㄩㄝˋ ㄒㄧㄣ\t閱心\n", "")),
                _ => (Err(Refused::Stale), saved(1)),
            };
            assert_eq!(r, result, "{name}");
            let words = |text: &str| UserWords::parse(text.as_bytes()).ok().unwrap();
            assert!(same(&words(&disk), &words(&want)), "{name}: {disk}");
            assert!(same(s.words(), &words(&disk)), "{name}: memory is not what the disk has");
            assert!(!dir.join(TMP).exists(), "{name}");
            drop(s);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// Not tried for ever. What the others wrote stays, and the change can be made later.
    #[test]
    fn a_file_that_keeps_changing_wins() {
        for (name, _, op, _) in ops().into_iter().filter(|o| o.0 != "discard") {
            let dir = holding(START);
            let mut s = UserStore::open(&dir);
            for n in 1..=2 {
                let file = dir.join(FILE);
                meanwhile(Step::Rename, move || fs::write(file, saved(n)).unwrap());
            }
            assert_eq!(op(&mut s), Err(Refused::Failed), "{name}");
            assert!(fs::read_to_string(dir.join(FILE)).unwrap() == saved(2), "{name}");
            assert!(!dir.join(TMP).exists(), "{name}");
            assert_eq!(op(&mut s), Ok(()), "{name}: later");
            assert!(fs::read_to_string(dir.join(FILE)).unwrap().contains("越新"), "{name}");
            drop(s);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// A later version that wrote its file in between, one that broke, a link, or a file that was taken away.
    #[test]
    fn what_came_in_during_a_change_is_never_replaced() {
        for (what, text) in [("newer", "#shanjie-userwords v2\nㄩㄝˋ ㄒㄧㄣ\t閱心\n"), ("broken", "no header\n")] {
            for (name, _, op, _) in ops() {
                let dir = holding(START);
                let mut s = UserStore::open(&dir);
                let file = dir.join(FILE);
                meanwhile(Step::Rename, move || fs::write(file, text).unwrap());
                assert_eq!(op(&mut s), Err(Refused::Unavailable), "{name}, {what}");
                assert!(fs::read_to_string(dir.join(FILE)).unwrap() == text, "{name}, {what}");
                assert!(!dir.join(TMP).exists() && !dir.join(CORRUPT).exists(), "{name}, {what}");
                assert!(s.words().has(&reading(), "閱心"), "{name}, {what}: the list stays");
                drop(s);
                fs::remove_dir_all(&dir).unwrap();
            }
        }
        for (name, _, op, _) in ops() {
            let dir = holding(START);
            let mut s = UserStore::open(&dir);
            let file = dir.join(FILE);
            meanwhile(Step::Rename, move || fs::remove_file(file).unwrap());
            let r = op(&mut s);
            assert_eq!(r, if name == "discard" { Err(Refused::Stale) } else { Ok(()) }, "{name}");
            let left = fs::read_to_string(dir.join(FILE)).unwrap_or_default();
            assert!(!left.contains("閱心") && left.contains("月心") == (name == "add"), "{name}: the old words do not come back");
            drop(s);
            fs::remove_dir_all(&dir).unwrap();
        }
        // The first word of all, when another program made the file.
        let dir = holding(START);
        fs::remove_file(dir.join(FILE)).unwrap();
        let mut s = UserStore::open(&dir);
        let file = dir.join(FILE);
        meanwhile(Step::Rename, move || fs::write(file, START).unwrap());
        assert_eq!(s.add("ㄩㄝˋ ㄒㄧㄣ", "月心", |_| true), Ok(Added::New));
        assert_eq!(s.words().len(), 3);
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Another program saves the file after it was found broken and before it is moved away: what it saved is read, and not moved unread. One that
    /// goes on changing stays where it is, out of use until the next change reads it again.
    #[test]
    fn a_file_saved_before_the_broken_one_is_moved_stays() {
        let at_move = |dir: &Path, text: &'static str| {
            let file = dir.join(FILE);
            meanwhile(Step::SetAside, move || fs::write(file, text).unwrap());
        };
        let on_disk = |dir: &Path, name: &str| fs::read_to_string(dir.join(name)).ok();
        // A good one, a link to one, none at all, another broken one.
        for what in ["good", "replaced", "none", "broken"] {
            let dir = holding("no header\n");
            match what {
                "good" => at_move(&dir, START),
                "broken" => at_move(&dir, "nor here\n"),
                _ => {
                    let (file, other) = (dir.join(FILE), dir.join("other"));
                    let saved = what == "replaced";
                    meanwhile(Step::SetAside, move || {
                        fs::remove_file(&file).unwrap();
                        if saved {
                            fs::write(&other, START).unwrap();
                            fs::rename(&other, &file).unwrap();
                        }
                    });
                }
            }
            let mut s = UserStore::open(&dir);
            let good = ["good", "replaced"].contains(&what);
            assert_eq!((s.unavailable(), s.words().len()), (None, if good { 2 } else { 0 }), "{what}");
            assert_eq!(on_disk(&dir, FILE).as_deref(), good.then_some(START), "{what}");
            assert_eq!(on_disk(&dir, CORRUPT).as_deref(), (what == "broken").then_some("nor here\n"), "{what}");
            assert_eq!(s.add("ㄩㄝˋ ㄒㄧㄣ", "月心", |_| true), Ok(Added::New), "{what}");
            assert!(on_disk(&dir, FILE).unwrap().contains("閱心") == good, "{what}");
            drop(s);
            fs::remove_dir_all(&dir).unwrap();
        }
        // It changes again after that.
        for (last, usable) in [("still no header\n", false), (START, true)] {
            let dir = holding("no header\n");
            at_move(&dir, "nor here\n");
            at_move(&dir, last);
            let mut s = UserStore::open(&dir);
            assert_eq!((s.unavailable(), s.words().len()), (Some(Why::Broken), 0));
            assert!(on_disk(&dir, FILE).as_deref() == Some(last) && on_disk(&dir, CORRUPT).is_none(), "nothing is moved");
            let added = s.add("ㄩㄝˋ ㄒㄧㄣ", "月心", |_| true);
            assert_eq!(added, if usable { Ok(Added::New) } else { Err(Refused::Unavailable) });
            assert_eq!((s.unavailable().is_none(), s.words().len()), (usable, if usable { 3 } else { 0 }));
            drop(s);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// Only a file of this account can be made here, so the owner check is tested where it is decided.
    #[test]
    fn what_is_not_a_plain_file_of_ours_is_refused() {
        assert_eq!(refusal(true, 1, true), None);
        assert_eq!(refusal(true, 1, false), Some(Why::Owner));
        assert_eq!(refusal(true, 2, true), Some(Why::Link));
        assert_eq!(refusal(false, 1, true), Some(Why::Link));
    }

    /// `sync` is ignored where it is called, so a directory that can never be synced would go unnoticed.
    #[test]
    fn the_directory_can_be_synced() {
        let dir = holding(START);
        assert!(UserStore::open(&dir).dir.unwrap().sync());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_fault_injection_is_all_or_nothing_and_preserves_suspended() {
        // 1. Create / Write / Sync / Rename fault injection during import_words leaves disk & memory untouched.
        for step in [Step::Create, Step::Write, Step::Sync, Step::Rename] {
            let dir = holding(START);
            let mut s = UserStore::open(&dir);
            let before_disk = fs::read_to_string(dir.join(FILE)).unwrap();
            let before_words = s.words().len();
            // Also suspend an existing entry so we prove suspended stays set on Rename failure.
            let susp = s.suspend("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
            assert!(s.words().is_suspended(&susp.0, &susp.1));
            arm(&[step], false);
            let batch = "ㄩㄝˋ ㄒㄧㄣ\t閱心\nㄩㄝˋ ㄒㄧㄣ\t月心\n";
            let res = s.import_words(batch.as_bytes(), 1, 1, |_| true);
            disarm();
            assert_eq!(res.err(), Some(Refused::Failed), "step={step:?}");
            assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), before_disk, "step={step:?}");
            assert_eq!(s.words().len(), before_words, "step={step:?}");
            assert!(s.words().is_suspended(&susp.0, &susp.1), "suspended must stay on {step:?} failure");
            drop(s);
            fs::remove_dir_all(&dir).unwrap();
        }

        // 2. Concurrent edit (Refresh/Raced) triggers one retry and succeeds cleanly against fresh state.
        let dir = holding(START);
        let mut s = UserStore::open(&dir);
        let ext = format!("{START}ㄩㄝˋ ㄒㄧㄣ\t外詞\n");
        let file = dir.join(FILE);
        meanwhile(Step::Rename, move || fs::write(file, ext).unwrap());
        let batch = "ㄩㄝˋ ㄒㄧㄣ\t月心\n";
        let (summary, _) = s.import_words(batch.as_bytes(), 1, 1, |_| true).unwrap();
        assert!(summary.applied && summary.valid_new == 1);
        assert!(s.words().has(&reading(), "外詞") && s.words().has(&reading(), "月心"));
        drop(s);
        fs::remove_dir_all(&dir).unwrap();

        // 3. Re-activating a suspended word keeps zero duplicate lines and unchanged kept_lines.
        let dir = holding(START);
        let mut s = UserStore::open(&dir);
        let kept_before = s.words().kept_lines();
        let len_before = s.words().len();
        s.suspend("ㄩㄝˋ ㄒㄧㄣ", "閱心").unwrap();
        let batch = "ㄩㄝˋ ㄒㄧㄣ\t閱心\n";
        let (summary, reactivated) = s.import_words(batch.as_bytes(), 1, 1, |_| true).unwrap();
        assert!(summary.applied && summary.valid_new == 1 && summary.duplicate == 0);
        assert_eq!(reactivated.len(), 1);
        assert!(!s.words().is_suspended(&reading(), "閱心"));
        assert_eq!(s.words().len(), len_before);
        assert_eq!(s.words().kept_lines(), kept_before);
        let disk = fs::read_to_string(dir.join(FILE)).unwrap();
        assert_eq!(disk.matches("ㄩㄝˋ ㄒㄧㄣ\t閱心").count(), 1);
        drop(s);
        fs::remove_dir_all(&dir).unwrap();

        // 4. 4,999 active + 1 suspended + 1 new word -> fail closed Refused::Full with unchanged disk & kept_lines.
        let mut full_text = String::from("#shanjie-userwords v1\n");
        for i in 0..MAX_WORDS {
            let c1 = char::from_u32(0x4E00 + (i / 100) as u32).unwrap();
            let c2 = char::from_u32(0x4F00 + (i % 100) as u32).unwrap();
            full_text.push_str(&format!("ㄩㄝˋ ㄒㄧㄣ\t{c1}{c2}\n"));
        }
        full_text.push_str("leftover_kept\n");
        let dir = holding(&full_text);
        let mut s = UserStore::open(&dir);
        assert_eq!(s.words().len(), MAX_WORDS);
        assert_eq!(s.words().kept_lines(), 1);
        let first_word = format!("{}{}", char::from_u32(0x4E00).unwrap(), char::from_u32(0x4F00).unwrap());
        s.suspend("ㄩㄝˋ ㄒㄧㄣ", &first_word).unwrap();
        let res = s.import_words("ㄩㄝˋ ㄒㄧㄣ\t新詞\n".as_bytes(), 1, 1, |_| true);
        assert_eq!(res.err(), Some(Refused::Full));
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), full_text);
        assert_eq!(s.words().kept_lines(), 1);
        assert!(s.words().is_suspended(&reading(), &first_word));
        // Re-activating the suspended entry at capacity succeeds with zero net_new_lines.
        let (sum2, react2) = s.import_words(format!("ㄩㄝˋ ㄒㄧㄣ\t{first_word}\n").as_bytes(), 1, 1, |_| true).unwrap();
        assert!(sum2.applied && sum2.valid_new == 1 && sum2.over_cap == 0 && react2.len() == 1);
        assert_eq!(s.words().len(), MAX_WORDS);
        assert_eq!(s.words().kept_lines(), 1);
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
    }
}
