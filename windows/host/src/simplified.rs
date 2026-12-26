//! Pure-Rust Traditional-to-Simplified Chinese converter using bundled OpenCC tables
//! (`data/opencc/TSPhrases.txt` and `data/opencc/TSCharacters.txt`), matching macOS `SimplifiedConverter.swift`.
//!
//! Security invariants:
//! - F2: Multi-layer anti-reparse / anti-symlink bounded reader (`1..=1_048_576` bytes per table).
//! - F3: Strict parser rejecting UTF-8 BOM, control/line/BiDi characters, oversized scalars/entries.
//! - F4 (R2): Neither `SimplifiedConverter` nor `LoadError` derives `Debug` or holds paths/filenames/text.

use shanjie_win_proto::wipe::Zeroed;
use std::collections::HashMap;
use std::path::Path;

/// Maximum allowed size in bytes for each OpenCC table file (`1 MiB`).
pub const MAX_FILE_BYTES: usize = 1_048_576;
/// Maximum allowed number of entries per OpenCC table.
pub const MAX_ENTRIES: usize = 32_768;
/// Maximum Unicode scalar count for `TSPhrases.txt` keys and values.
pub const MAX_PHRASE_SCALARS: usize = 32;
/// Maximum Unicode scalar count for `TSCharacters.txt` values (keys must be exactly 1 scalar).
pub const MAX_CHAR_VALUE_SCALARS: usize = 4;

/// Failure while reading or parsing OpenCC tables.
/// Intentionally does not derive `Debug` and carries zero path, filename, or OS error payloads (R2).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoadError {
    Io,
    InvalidTable,
}

/// Traditional-to-Simplified converter using longest-match phrase priority followed by single-scalar fallback.
/// Intentionally does not derive `Debug` (R2).
pub struct SimplifiedConverter {
    phrases: HashMap<Vec<char>, String>,
    phrase_lengths: HashMap<char, Vec<usize>>,
    characters: HashMap<char, String>,
}

impl SimplifiedConverter {
    /// Loads OpenCC tables from `<install_dir>/data/opencc/{TSPhrases.txt,TSCharacters.txt}` using the
    /// multi-layer anti-reparse/anti-symlink bounded reader (F2).
    pub fn load_from_install_dir(install_dir: &Path) -> Result<Self, LoadError> {
        let (phrases, characters) = read_opencc_tables(install_dir)?;
        Self::from_tables(&phrases, &characters)
    }

    /// Parses in-memory `TSPhrases` and `TSCharacters` table strings with strict validation (F3).
    pub fn from_tables(phrases_str: &str, characters_str: &str) -> Result<Self, LoadError> {
        let phrases = parse_table(phrases_str, true)?;
        let mut by_first: HashMap<char, Vec<usize>> = HashMap::new();
        for key in phrases.keys() {
            by_first.entry(key[0]).or_default().push(key.len());
        }
        for lengths in by_first.values_mut() {
            lengths.sort_unstable_by(|a, b| b.cmp(a));
            lengths.dedup();
        }
        let raw_chars = parse_table(characters_str, false)?;
        let characters: HashMap<char, String> = raw_chars.into_iter().map(|(k, v)| (k[0], v)).collect();
        Ok(Self {
            phrases,
            phrase_lengths: by_first,
            characters,
        })
    }

    /// Converts `text` from Traditional to Simplified Chinese using longest-match phrase priority,
    /// falling back to single-scalar mapping or passthrough when unmapped.
    pub fn convert(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        // Counted first: a list that grows would leave its shorter copies behind.
        let mut scalars = Zeroed::new(Vec::with_capacity(text.chars().count()));
        scalars.extend(text.chars());
        let mut output = String::with_capacity(self.converted_len(&scalars));
        self.each_part(&scalars, |part| output.push_str(part));
        output
    }

    /// The bytes `convert` writes.
    fn converted_len(&self, scalars: &[char]) -> usize {
        let mut n = 0;
        self.each_part(scalars, |part| n += part.len());
        n
    }

    /// The converted text, piece by piece.
    fn each_part(&self, scalars: &[char], mut part: impl FnMut(&str)) {
        let mut pos = 0usize;
        while pos < scalars.len() {
            let scalar = scalars[pos];
            let mut matched = false;
            if let Some(lengths) = self.phrase_lengths.get(&scalar) {
                let avail = scalars.len() - pos;
                for &len in lengths {
                    if len <= avail {
                        if let Some(phrase) = self.phrases.get(&scalars[pos..pos + len]) {
                            part(phrase);
                            pos += len;
                            matched = true;
                            break;
                        }
                    }
                }
            }
            if !matched {
                if let Some(ch) = self.characters.get(&scalar) {
                    part(ch);
                } else {
                    part(scalar.encode_utf8(&mut [0; 4]));
                }
                pos += 1;
            }
        }
    }
}

fn is_forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

fn parse_table(table: &str, is_phrase: bool) -> Result<HashMap<Vec<char>, String>, LoadError> {
    if table.starts_with('\u{FEFF}') {
        return Err(LoadError::InvalidTable);
    }
    let mut entries: HashMap<Vec<char>, String> = HashMap::new();
    for raw in table.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, rhs)) = line.split_once('\t') else {
            return Err(LoadError::InvalidTable);
        };
        if key.is_empty() || key.chars().any(is_forbidden_char) || rhs.chars().any(is_forbidden_char) {
            return Err(LoadError::InvalidTable);
        }
        let Some(first) = rhs.split(' ').find(|s| !s.is_empty()) else {
            return Err(LoadError::InvalidTable);
        };
        let key_scalars: Vec<char> = key.chars().collect();
        let val_scalars = first.chars().count();
        if is_phrase {
            if key_scalars.is_empty()
                || key_scalars.len() > MAX_PHRASE_SCALARS
                || val_scalars == 0
                || val_scalars > MAX_PHRASE_SCALARS
            {
                return Err(LoadError::InvalidTable);
            }
        } else if key_scalars.len() != 1 || val_scalars == 0 || val_scalars > MAX_CHAR_VALUE_SCALARS {
            return Err(LoadError::InvalidTable);
        }
        if entries.len() >= MAX_ENTRIES && !entries.contains_key(&key_scalars) {
            return Err(LoadError::InvalidTable);
        }
        entries.insert(key_scalars, first.to_owned());
    }
    if entries.is_empty() {
        return Err(LoadError::InvalidTable);
    }
    Ok(entries)
}

#[cfg(windows)]
fn read_opencc_tables(install_dir: &Path) -> Result<(String, String), LoadError> {
    use crate::learn_lock::{handle_file_info, wide_nul, OwnedHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileSizeEx, ReadFile, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    fn open(path: &Path, access: u32, share: FILE_SHARE_MODE, dir: bool) -> Option<OwnedHandle> {
        let w = wide_nul(path)?;
        let flags = if dir {
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        } else {
            FILE_FLAG_OPEN_REPARSE_POINT
        };
        // SAFETY: NUL-terminated path; handle closed by `OwnedHandle`.
        unsafe { CreateFileW(PCWSTR(w.as_ptr()), access, share, None, OPEN_EXISTING, flags, None) }
            .ok()
            .map(OwnedHandle)
    }

    fn dir_ok(h: &OwnedHandle) -> bool {
        let Some(info) = handle_file_info(h.0) else {
            return false;
        };
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 && (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
    }

    let data_dir = install_dir.join("data");
    let data_h = open(&data_dir, FILE_READ_ATTRIBUTES.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, true).ok_or(LoadError::Io)?;
    if !dir_ok(&data_h) {
        return Err(LoadError::Io);
    }

    let opencc_dir = data_dir.join("opencc");
    // Pin `data\opencc` without `FILE_SHARE_DELETE` so it cannot be swapped for a junction while opening leaf files.
    let opencc_h = open(&opencc_dir, FILE_READ_ATTRIBUTES.0, FILE_SHARE_READ | FILE_SHARE_WRITE, true).ok_or(LoadError::Io)?;
    if !dir_ok(&opencc_h) {
        return Err(LoadError::Io);
    }

    let read_leaf = |name: &str| -> Result<String, LoadError> {
        let fh = open(&opencc_dir.join(name), GENERIC_READ.0, FILE_SHARE_READ, false).ok_or(LoadError::Io)?;
        let info = handle_file_info(fh.0).ok_or(LoadError::Io)?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(LoadError::Io);
        }
        let mut size = 0i64;
        // SAFETY: valid handle and out pointer.
        if unsafe { GetFileSizeEx(fh.0, &mut size) }.is_err() || !(1..=MAX_FILE_BYTES as i64).contains(&size) {
            return Err(LoadError::Io);
        }
        let mut buf = vec![0u8; MAX_FILE_BYTES + 1];
        let mut total = 0usize;
        while total < buf.len() {
            let mut n = 0u32;
            // SAFETY: valid synchronous handle; `buf[total..]` is writable and `n` is a valid out pointer.
            if unsafe { ReadFile(fh.0, Some(&mut buf[total..]), Some(&mut n), None) }.is_err() {
                return Err(LoadError::Io);
            }
            if n == 0 {
                break;
            }
            total += n as usize;
        }
        if total == 0 || total > MAX_FILE_BYTES {
            return Err(LoadError::Io);
        }
        buf.truncate(total);
        String::from_utf8(buf).map_err(|_| LoadError::InvalidTable)
    };

    let phrases = read_leaf("TSPhrases.txt")?;
    let characters = read_leaf("TSCharacters.txt")?;
    Ok((phrases, characters))
}

#[cfg(unix)]
fn read_opencc_tables(install_dir: &Path) -> Result<(String, String), LoadError> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    fn c_path(p: &std::ffi::OsStr) -> Result<CString, LoadError> {
        CString::new(p.as_bytes()).map_err(|_| LoadError::Io)
    }

    fn open_dir(dir_fd: Option<&OwnedFd>, name: &std::ffi::OsStr, nofollow: bool) -> Result<OwnedFd, LoadError> {
        let cname = c_path(name)?;
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if nofollow {
            flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: `cname` is NUL-terminated; `dir_fd` is a valid open directory fd when `Some`.
        let fd = unsafe {
            match dir_fd {
                Some(parent) => libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags),
                None => libc::open(cname.as_ptr(), flags),
            }
        };
        if fd < 0 {
            return Err(LoadError::Io);
        }
        // SAFETY: `fd` is a freshly opened owned file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn read_leaf(opencc_fd: &OwnedFd, name: &str) -> Result<String, LoadError> {
        let cname = c_path(std::ffi::OsStr::new(name))?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: `opencc_fd` is an open directory fd and `cname` is NUL-terminated.
        let fd = unsafe { libc::openat(opencc_fd.as_raw_fd(), cname.as_ptr(), flags) };
        if fd < 0 {
            return Err(LoadError::Io);
        }
        // SAFETY: `fd` is a freshly opened owned file descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: zero-initialized `libc::stat` filled by `fstat`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `owned` is a valid open fd and `st` is valid out storage.
        if unsafe { libc::fstat(owned.as_raw_fd(), &mut st) } != 0 {
            return Err(LoadError::Io);
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(LoadError::Io);
        }
        if !(1..=MAX_FILE_BYTES as i64).contains(&(st.st_size as i64)) {
            return Err(LoadError::Io);
        }
        let file = std::fs::File::from(owned);
        let mut buf = Vec::new();
        file.take((MAX_FILE_BYTES + 1) as u64).read_to_end(&mut buf).map_err(|_| LoadError::Io)?;
        if buf.is_empty() || buf.len() > MAX_FILE_BYTES {
            return Err(LoadError::Io);
        }
        String::from_utf8(buf).map_err(|_| LoadError::InvalidTable)
    }

    let install_fd = open_dir(None, install_dir.as_os_str(), false)?;
    let data_fd = open_dir(Some(&install_fd), std::ffi::OsStr::new("data"), true)?;
    let opencc_fd = open_dir(Some(&data_fd), std::ffi::OsStr::new("opencc"), true)?;
    let phrases = read_leaf(&opencc_fd, "TSPhrases.txt")?;
    let characters = read_leaf(&opencc_fd, "TSCharacters.txt")?;
    Ok((phrases, characters))
}

#[cfg(not(any(windows, unix)))]
fn read_opencc_tables(_install_dir: &Path) -> Result<(String, String), LoadError> {
    Err(LoadError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shanjie_win_proto as proto;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("shanjie-simplified-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("create temp dir");
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("repo root").to_path_buf()
    }

    fn write_valid_pair(install_dir: &Path) {
        let opencc = install_dir.join("data").join("opencc");
        std::fs::create_dir_all(&opencc).expect("create opencc dir");
        std::fs::write(opencc.join("TSPhrases.txt"), "乾隆\t乾隆\n回覆\t回复\n").expect("write phrases");
        std::fs::write(opencc.join("TSCharacters.txt"), "乾\t干\n電\t电\n腦\t脑\n").expect("write chars");
    }

    #[test]
    fn longest_phrase_wins_and_uses_first_candidate() {
        let conv = SimplifiedConverter::from_tables("著作\t著作 着作\n著作權\t著作权 着作权", "著\t着 著\n權\t权")
            .ok()
            .expect("valid tables");
        assert_eq!(conv.convert("著作著作權著"), "著作著作权着");
    }

    #[test]
    fn bundled_tables_prefer_phrases_and_audit_every_entry_for_wire_safety() {
        let conv = SimplifiedConverter::load_from_install_dir(&repo_root()).ok().expect("bundled OpenCC tables load");
        assert_eq!(conv.phrases.len(), 477, "bundled TSPhrases.txt entry count");
        assert_eq!(conv.characters.len(), 4148, "bundled TSCharacters.txt entry count");

        assert_eq!(conv.convert("乾隆乾燥"), "乾隆干燥");
        assert_eq!(conv.convert("這個"), "这个");
        assert_eq!(conv.convert("回覆"), "回复");
        assert_eq!(conv.convert("反覆"), "反复");
        assert_eq!(conv.convert("電腦"), "电脑");
        assert_eq!(conv.convert("Test 123，👩‍💻"), "Test 123，👩‍💻");

        for (k, v) in &conv.phrases {
            let k_u16: Vec<u16> = k.iter().copied().collect::<String>().encode_utf16().collect();
            let v_u16: Vec<u16> = v.encode_utf16().collect();
            assert!(proto::text_ok(&k_u16) && proto::text_ok(&v_u16), "phrase entry passes text_ok");
            let mut out = proto::Out {
                config_gen: 1,
                ran: true,
                core_error: false,
                took_over: true,
                handled: true,
                pending: false,
                pred_pending: false,
                full_width: false,
                commit: v_u16,
                preedit: vec![],
                cursor_utf16: 0,
                candidate_selected: -1,
                candidate_first: 0,
                candidate_total: 0,
                candidate_vertical: 0,
                candidate_columns: 0,
                english_run_utf16_start: 0,
                english_run_utf16_len: 0,
                active_span_utf16_start: 0,
                active_span_utf16_len: 0,
                unfinished_span_utf16_start: 0,
                unfinished_span_utf16_len: 0,
                candidate_keys: 0,
                user_word_marking: false,
                user_word_result: 0,
                candidates: vec![],
            };
            assert!(proto::out_ok(&out), "phrase entry passes out_ok as commit");
            out.commit.clear();
        }
        for (&k, v) in &conv.characters {
            let k_u16: Vec<u16> = k.encode_utf16(&mut [0; 2]).to_vec();
            let v_u16: Vec<u16> = v.encode_utf16().collect();
            assert!(proto::text_ok(&k_u16) && proto::text_ok(&v_u16), "character entry passes text_ok");
            let out = proto::Out {
                config_gen: 1,
                ran: true,
                core_error: false,
                took_over: true,
                handled: true,
                pending: false,
                pred_pending: false,
                full_width: false,
                commit: v_u16,
                preedit: vec![],
                cursor_utf16: 0,
                candidate_selected: -1,
                candidate_first: 0,
                candidate_total: 0,
                candidate_vertical: 0,
                candidate_columns: 0,
                english_run_utf16_start: 0,
                english_run_utf16_len: 0,
                active_span_utf16_start: 0,
                active_span_utf16_len: 0,
                unfinished_span_utf16_start: 0,
                unfinished_span_utf16_len: 0,
                candidate_keys: 0,
                user_word_marking: false,
                user_word_result: 0,
                candidates: vec![],
            };
            assert!(proto::out_ok(&out), "character entry passes out_ok as commit");
        }
    }

    #[test]
    fn unmapped_scalars_and_empty_string_pass_through() {
        let conv = SimplifiedConverter::from_tables("乾隆\t乾隆", "乾\t干").ok().expect("valid tables");
        let unmapped = "A123，e\u{301}！𩸽👩‍💻";
        assert_eq!(conv.convert(unmapped).as_bytes(), unmapped.as_bytes());
        assert_eq!(conv.convert("乾\u{E0100}"), "干\u{E0100}");
        assert_eq!(conv.convert(""), "");
    }

    #[test]
    fn invalid_or_missing_tables_and_f3_rejections() {
        assert!(matches!(SimplifiedConverter::load_from_install_dir(Path::new("/nonexistent/opencc")), Err(LoadError::Io)));
        assert!(matches!(SimplifiedConverter::from_tables("", "乾\t干"), Err(LoadError::InvalidTable)));
        assert!(matches!(SimplifiedConverter::from_tables("乾隆\t乾隆", "乾隆\t乾隆"), Err(LoadError::InvalidTable)));
        assert!(matches!(SimplifiedConverter::from_tables("no_tab_line", "乾\t干"), Err(LoadError::InvalidTable)));

        // CRLF and comments are accepted.
        let crlf = SimplifiedConverter::from_tables("# comment\r\n\r\n乾隆\t乾隆\r\n", "# char\r\n乾\t干\r\n")
            .ok()
            .expect("CRLF accepted");
        assert_eq!(crlf.convert("乾隆乾"), "乾隆干");

        // UTF-8 BOM rejected.
        assert!(matches!(SimplifiedConverter::from_tables("\u{FEFF}乾隆\t乾隆", "乾\t干"), Err(LoadError::InvalidTable)));
        assert!(matches!(SimplifiedConverter::from_tables("乾隆\t乾隆", "\u{FEFF}乾\t干"), Err(LoadError::InvalidTable)));

        // Control chars (NUL, embedded tab, bare CR, C0, DEL, C1) and line/BiDi controls rejected.
        for bad in [
            "乾\0\t乾",
            "乾\t乾\0",
            "乾\t乾\t干",
            "乾\t乾 \t干",
            "乾\x01\t乾",
            "乾\x7F\t乾",
            "乾\u{0085}\t乾",
            "乾\u{009F}\t乾",
            "乾\r\t乾",
            "乾\t乾\r干",
            "乾\u{2028}\t乾",
            "乾\t乾\u{2029}",
            "乾\t乾\u{202E}",
            "乾\t乾\u{202A}",
            "乾\t乾\u{2066}",
            "乾\t乾\u{2069}",
            "\t乾",
            "乾\t",
            "乾\t   ",
        ] {
            assert!(
                matches!(SimplifiedConverter::from_tables(bad, "乾\t干"), Err(LoadError::InvalidTable)),
                "phrases must reject {bad:?}"
            );
            assert!(
                matches!(SimplifiedConverter::from_tables("乾隆\t乾隆", bad), Err(LoadError::InvalidTable)),
                "characters must reject {bad:?}"
            );
        }

        // Scalar length bounds and 100 KiB value rejection.
        let key33 = "字".repeat(33);
        let val33 = "字".repeat(33);
        let val5 = "字".repeat(5);
        let huge = "字".repeat(35_000); // > 100 KiB UTF-8
        assert!(matches!(SimplifiedConverter::from_tables(&format!("{key33}\t字"), "乾\t干"), Err(LoadError::InvalidTable)));
        assert!(matches!(SimplifiedConverter::from_tables(&format!("字\t{val33}"), "乾\t干"), Err(LoadError::InvalidTable)));
        assert!(matches!(SimplifiedConverter::from_tables(&format!("字\t{huge}"), "乾\t干"), Err(LoadError::InvalidTable)));
        assert!(matches!(SimplifiedConverter::from_tables("乾隆\t乾隆", &format!("乾\t{val5}")), Err(LoadError::InvalidTable)));

        // Entry count > MAX_ENTRIES (32,768) rejected.
        let mut too_many = String::new();
        for i in 0..=MAX_ENTRIES {
            too_many.push_str(&format!("k{i}\tv\n"));
        }
        assert!(matches!(SimplifiedConverter::from_tables(&too_many, "乾\t干"), Err(LoadError::InvalidTable)));
    }

    #[test]
    fn f2_rejects_empty_and_oversized_files_and_accepts_max_size() {
        let dir = TempDir::new("sizes");
        write_valid_pair(&dir.0);
        assert!(SimplifiedConverter::load_from_install_dir(&dir.0).is_ok());

        let phrases_path = dir.0.join("data").join("opencc").join("TSPhrases.txt");
        // Empty file (0 bytes) rejected.
        std::fs::write(&phrases_path, b"").expect("write empty");
        assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));

        // 1 MiB + 1 bytes rejected.
        let mut over = vec![b'#'; MAX_FILE_BYTES + 1];
        over[1] = b'\n';
        std::fs::write(&phrases_path, &over).expect("write 1MiB+1");
        assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));

        // Exact 1 MiB valid table accepted.
        let line = "乾隆\t乾隆\n";
        let pad_len = MAX_FILE_BYTES - line.len();
        let mut exact = vec![b'#'; pad_len];
        exact[pad_len - 1] = b'\n';
        exact.extend_from_slice(line.as_bytes());
        assert_eq!(exact.len(), MAX_FILE_BYTES);
        std::fs::write(&phrases_path, &exact).expect("write 1MiB");
        assert!(SimplifiedConverter::load_from_install_dir(&dir.0).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn f2_unix_rejects_leaf_symlink_dir_symlink_and_fifo() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;

        // 1. Leaf symlink rejected.
        {
            let dir = TempDir::new("leaf-sym");
            write_valid_pair(&dir.0);
            let real_phrases = dir.0.join("real_phrases.txt");
            std::fs::write(&real_phrases, "乾隆\t乾隆\n").expect("write real");
            let leaf = dir.0.join("data").join("opencc").join("TSPhrases.txt");
            std::fs::remove_file(&leaf).expect("remove leaf");
            symlink(&real_phrases, &leaf).expect("symlink leaf");
            assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));
        }

        // 2. Directory symlink on `opencc` rejected.
        {
            let dir = TempDir::new("opencc-sym");
            let target = dir.0.join("real_opencc");
            std::fs::create_dir_all(&target).expect("create target");
            std::fs::write(target.join("TSPhrases.txt"), "乾隆\t乾隆\n").expect("write phrases");
            std::fs::write(target.join("TSCharacters.txt"), "乾\t干\n").expect("write chars");
            std::fs::create_dir_all(dir.0.join("data")).expect("create data");
            symlink(&target, dir.0.join("data").join("opencc")).expect("symlink opencc");
            assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));
        }

        // 3. Directory symlink on `data` rejected.
        {
            let dir = TempDir::new("data-sym");
            let target = dir.0.join("real_data");
            std::fs::create_dir_all(target.join("opencc")).expect("create target");
            std::fs::write(target.join("opencc").join("TSPhrases.txt"), "乾隆\t乾隆\n").expect("write phrases");
            std::fs::write(target.join("opencc").join("TSCharacters.txt"), "乾\t干\n").expect("write chars");
            symlink(&target, dir.0.join("data")).expect("symlink data");
            assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));
        }

        // 4. FIFO in place of leaf file rejected immediately without hanging (O_NONBLOCK + S_ISREG).
        {
            let dir = TempDir::new("fifo");
            write_valid_pair(&dir.0);
            let leaf = dir.0.join("data").join("opencc").join("TSPhrases.txt");
            std::fs::remove_file(&leaf).expect("remove leaf");
            let c_leaf = CString::new(leaf.as_os_str().as_bytes()).expect("cstring");
            // SAFETY: valid NUL-terminated path and mode 0600.
            let rc = unsafe { libc::mkfifo(c_leaf.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo succeeded");
            assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));
        }
    }

    #[cfg(windows)]
    #[test]
    fn f2_windows_rejects_junction_and_directory_leaf() {
        use std::process::Command;

        // 1. Directory junction on `data\opencc` rejected.
        {
            let dir = TempDir::new("win-junc");
            let target = dir.0.join("junc-target");
            std::fs::create_dir_all(&target).expect("create target");
            std::fs::write(target.join("TSPhrases.txt"), "乾隆\t乾隆\n").expect("write phrases");
            std::fs::write(target.join("TSCharacters.txt"), "乾\t干\n").expect("write chars");
            std::fs::create_dir_all(dir.0.join("data")).expect("create data");
            let junc = dir.0.join("data").join("opencc");
            let st = Command::new("cmd")
                .args(["/C", "mklink", "/J", &junc.to_string_lossy(), &target.to_string_lossy()])
                .status()
                .expect("mklink /J");
            assert!(st.success(), "mklink /J succeeded");
            let res = SimplifiedConverter::load_from_install_dir(&dir.0);
            let _ = std::fs::remove_dir(&junc);
            assert!(matches!(res, Err(LoadError::Io)));
        }

        // 2. Directory in place of leaf file rejected.
        {
            let dir = TempDir::new("win-dirleaf");
            write_valid_pair(&dir.0);
            let leaf = dir.0.join("data").join("opencc").join("TSPhrases.txt");
            std::fs::remove_file(&leaf).expect("remove leaf");
            std::fs::create_dir_all(&leaf).expect("create dir leaf");
            assert!(matches!(SimplifiedConverter::load_from_install_dir(&dir.0), Err(LoadError::Io)));
        }
    }

    /// OPENCC-PIN-1 §1.2: times `load_from_install_dir` on an installed copy, one line of microseconds per read. Run it by hand
    /// (release build, `--ignored --nocapture --test-threads 1`) with `SHANJIE_OPENCC_INSTALL_DIR` set to the install folder
    /// that holds `data\opencc`, and `SHANJIE_OPENCC_RUNS` reads (default 20).
    #[test]
    #[ignore = "measurement, run by hand on the target machine"]
    fn opencc_load_timing() {
        let dir = std::env::var_os("SHANJIE_OPENCC_INSTALL_DIR").map(PathBuf::from).unwrap_or_else(repo_root);
        let runs: usize = std::env::var("SHANJIE_OPENCC_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
        for i in 0..runs {
            let t0 = std::time::Instant::now();
            let ok = SimplifiedConverter::load_from_install_dir(&dir).is_ok();
            println!("opencc_load_us\t{i}\t{}\t{}", t0.elapsed().as_micros(), u8::from(ok));
        }
    }
}
