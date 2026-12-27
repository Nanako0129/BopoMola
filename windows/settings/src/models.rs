//! Reads and parses `data/models.tsv` for the Settings "關於" page (WIN-W9 §1.6).
//!
//! Pure parser runs on all platforms; Windows loader strictly resolves `<exe_dir>\data\models.tsv`
//! from `GetModuleFileNameW(None)` (never relative to the current working directory).

#[derive(Clone, PartialEq, Eq)]
pub struct ModelRow {
    pub file: String,
    pub sha256: String,
    pub role: String,
    pub code: String,
}

const MAX_MODELS_BYTES: usize = 64 * 1024;
const MAX_MODELS_ROWS: usize = 64;

fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Parses `data/models.tsv` (`file\tsha256\trole\tcode` per line).
pub fn parse_models_tsv(text: &str) -> Vec<ModelRow> {
    if text.len() > MAX_MODELS_BYTES {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(file), Some(sha256), Some(role), Some(code), None) = (cols.next(), cols.next(), cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if file.is_empty() || role.is_empty() || code.is_empty() || !is_lower_hex64(sha256) {
            continue;
        }
        rows.push(ModelRow {
            file: file.to_owned(),
            sha256: sha256.to_owned(),
            role: role.to_owned(),
            code: code.to_owned(),
        });
        if rows.len() >= MAX_MODELS_ROWS {
            break;
        }
    }
    rows
}

#[cfg(windows)]
pub fn load_installed_models() -> Vec<ModelRow> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;

    let mut cap = 512usize;
    let exe = loop {
        let mut buf = vec![0u16; cap];
        // SAFETY: `buf` holds `cap` UTF-16 code units.
        let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if n == 0 {
            return Vec::new();
        }
        if n < cap {
            break PathBuf::from(OsString::from_wide(&buf[..n]));
        }
        if cap >= 65536 {
            return Vec::new();
        }
        cap *= 2;
    };
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let path = dir.join("data").join("models.tsv");
    let Ok(meta) = std::fs::metadata(&path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_MODELS_BYTES as u64 {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_models_tsv(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repo_models_tsv_all_seven_rows() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/models.tsv");
        let text = std::fs::read_to_string(&path).expect("read data/models.tsv");
        let rows = parse_models_tsv(&text);
        assert_eq!(rows.len(), 7, "data/models.tsv must contain 7 model rows");
        assert_eq!(rows[0].file, "bigram.sjlm");
        assert_eq!(rows[0].role, "通語");
        assert_eq!(rows[6].file, "colloquial.sjlm");
        assert_eq!(rows[6].role, "常談");
    }

    #[test]
    fn rejects_malformed_lines_and_bad_sha256() {
        let sample = "# comment\n\nbadline\na.sjlm\tnothex\trole\tcode\nb.sjlm\t0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\t通語\tSJ-LM\tEXTRA\nc.sjlm\t0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\t通語\tSJ-LM\n";
        let rows = parse_models_tsv(sample);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].file, "c.sjlm");
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn rows_and_bytes_are_limited_and_line_ends_do_not_matter() {
        let row = format!("a.sjlm\t{SHA}\trole\tcode");
        assert_eq!(parse_models_tsv(&format!("{row}\n").repeat(MAX_MODELS_ROWS + 1)).len(), MAX_MODELS_ROWS);
        let padded = |len: usize| format!("{row}\n#{}", "x".repeat(len - row.len() - 2));
        assert_eq!(parse_models_tsv(&padded(MAX_MODELS_BYTES)).len(), 1);
        assert!(parse_models_tsv(&padded(MAX_MODELS_BYTES + 1)).is_empty());
        for text in [row.clone(), format!("{row}\r\n"), format!("\r\n{row}\r\n\r\n")] {
            let rows = parse_models_tsv(&text);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].code, "code", "no line end in the last column");
        }
        for bad in [format!("a\t{}\trole\tcode", SHA.to_uppercase()), format!("a\t{}\trole\tcode", &SHA[1..]), format!("a\t{SHA}\t\tcode"), format!("\t{SHA}\trole\tcode"), format!("a\t{SHA}\trole\t"), format!("a\t{SHA}\trole")] {
            assert!(parse_models_tsv(&bad).is_empty(), "{bad:?}");
        }
    }

    #[test]
    fn any_text_gives_at_most_64_whole_rows() {
        let mut r = crate::test_rng::Rng::new(0xC5D1_B023_2860_85F0);
        const PIECES: [&str; 9] = ["\t", "\n", "\r\n", "\r", "#", "x", "模型", SHA, "0123"];
        let (mut found, mut full) = (0, 0);
        for i in 0..5_000 {
            r.round = i;
            let text: String = if r.below(3) == 0 {
                (0..r.below(200)).map(|_| *r.pick(&PIECES)).collect()
            } else {
                (0..r.below(400)).map(|_| format!("{}\t{}\t{}\tc{}", r.pick(&["a", "模", "", "a b"]), r.pick(&[SHA, SHA, SHA, "0123"]), r.pick(&["r", "r", "\r"]), r.pick(&["\n", "\r\n", "\tx\n"]))).collect()
            };
            let rows = parse_models_tsv(&text);
            assert!(rows.len() <= MAX_MODELS_ROWS);
            for row in &rows {
                assert!(is_lower_hex64(&row.sha256));
                assert!([&row.file, &row.role, &row.code].iter().all(|c| !c.is_empty() && !c.contains(['\t', '\n'])));
            }
            found += rows.len();
            full += u32::from(rows.len() == MAX_MODELS_ROWS);
        }
        assert!(found > 20_000 && full > 10, "{found} rows, {full} full lists");
    }
}
