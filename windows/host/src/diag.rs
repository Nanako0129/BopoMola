//! In-memory bounded diagnostic ring buffers for `shanjie-host.exe` (WIN-W1 §1.3, W1-02).
//!
//! Zero disk I/O. Never records typed characters, composition text, commits, candidates or
//! client-supplied `app_id`. Process names come strictly from the host querying the verified
//! client PID via `QueryFullProcessImageNameW` and filtering the basename to `[A-Za-z0-9._-]`.
//!
//! R2: no struct holding diagnostic text derives `Debug`.

use shanjie_win_proto as proto;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

pub const ASCII_CAP: usize = 200;
pub const OTHER_CAP: usize = 800;
const BASENAME_MAX: usize = 128;
const TITLE: &str = "shanjie-host diag";
/// The line under the title of an export that did not fit.
const LEFT_OUT: &str = "(older lines left out)";
/// What the ASCII-mode lines are sure of in an export that does not fit: all `ASCII_CAP` of them as `record_ascii` writes them (about 40 units each).
const ASCII_ROOM: usize = proto::DIAG_MAX_UTF16 / 2;

/// The UTF-16 units of `line` in an export: one for each character (`export` writes `?` for what is not ASCII), and the line feed.
fn units(line: &str) -> usize {
    line.chars().count() + 1
}

fn units_of(lines: &VecDeque<String>) -> usize {
    lines.iter().map(|l| units(l)).sum()
}

/// The newest `lines` that fit in `room` units without a gap: the index of the first one, and the units they take.
fn newest(lines: &VecDeque<String>, room: usize) -> (usize, usize) {
    let (mut first, mut used) = (lines.len(), 0);
    while first > 0 && used + units(&lines[first - 1]) <= room {
        first -= 1;
        used += units(&lines[first]);
    }
    (first, used)
}

struct DiagState {
    enabled: bool,
    clear_gen: u64,
    startup_prio: Option<String>,
    ascii: VecDeque<String>,
    other: VecDeque<String>,
}

impl DiagState {
    const fn new() -> Self {
        Self { enabled: true, clear_gen: 0, startup_prio: None, ascii: VecDeque::new(), other: VecDeque::new() }
    }

    fn set_enabled(&mut self, on: bool) {
        if self.enabled != on {
            self.enabled = on;
            self.ascii.clear();
            self.other.clear();
            self.clear_gen = self.clear_gen.wrapping_add(1);
        }
    }

    fn push_other(&mut self, line: String) {
        if !self.enabled {
            return;
        }
        if self.other.len() >= OTHER_CAP {
            self.other.pop_front();
        }
        self.other.push_back(line);
    }

    fn push_ascii(&mut self, line: String) {
        if !self.enabled {
            return;
        }
        if self.ascii.len() >= ASCII_CAP {
            self.ascii.pop_front();
        }
        self.ascii.push_back(line);
    }

    fn export(&self) -> (u64, bool, Vec<u16>) {
        if !self.enabled || (self.startup_prio.is_none() && self.ascii.is_empty() && self.other.is_empty()) {
            return (self.clear_gen, true, Vec::new());
        }
        // Whole lines only. What does not fit is left out from the oldest on, and the export says so.
        let mut head = vec![TITLE];
        let room = proto::DIAG_MAX_UTF16 - units(TITLE) - self.startup_prio.as_deref().map_or(0, units);
        let (mut other_from, mut ascii_from) = (0, 0);
        let other_units = units_of(&self.other);
        if other_units + units_of(&self.ascii) > room {
            head.push(LEFT_OUT);
            let room = room - units(LEFT_OUT);
            let (from, used) = newest(&self.ascii, ASCII_ROOM.max(room.saturating_sub(other_units)));
            ascii_from = from;
            other_from = newest(&self.other, room - used).0;
        }
        head.extend(self.startup_prio.as_deref());
        let lines = head.into_iter().chain(self.other.range(other_from..).map(String::as_str)).chain(self.ascii.range(ascii_from..).map(String::as_str));
        let mut utf16: Vec<u16> = Vec::with_capacity(proto::DIAG_MAX_UTF16);
        for line in lines {
            utf16.extend(line.chars().map(|c| if matches!(c, '\n' | ' '..='~') { c as u16 } else { u16::from(b'?') }));
            utf16.push(u16::from(b'\n'));
        }
        (self.clear_gen, false, utf16)
    }
}

static DIAG: Mutex<DiagState> = Mutex::new(DiagState::new());

fn lock() -> std::sync::MutexGuard<'static, DiagState> {
    DIAG.lock().unwrap_or_else(PoisonError::into_inner)
}

fn uptime_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Initializes diagnostic logging state at host startup (clears buffers without bumping `clear_gen`).
pub fn init(enabled: bool) {
    let mut g = lock();
    g.enabled = enabled;
    g.ascii.clear();
    g.other.clear();
}

/// Toggles diagnostic logging. Any change in either direction immediately clears both ring buffers
/// and increments `clear_gen` (WIN-W1 §1.3, W1-02).
pub fn set_enabled(enabled: bool) {
    lock().set_enabled(enabled);
}

/// Extracts and sanitizes an executable basename to ASCII `[A-Za-z0-9._-]` (1..=128 chars; others `?`; empty `-`).
pub fn sanitize_basename(raw: &str) -> String {
    let leaf = raw.rsplit(['\\', '/']).next().unwrap_or("");
    if leaf.is_empty() {
        return "-".to_string();
    }
    let mut out = String::with_capacity(leaf.len().min(BASENAME_MAX));
    for ch in leaf.chars().take(BASENAME_MAX) {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('?');
        }
    }
    if out.is_empty() {
        "-".to_string()
    } else {
        out
    }
}

/// Queries the executable basename of a verified non-zero PID from the OS (`"-"` on failure).
#[cfg(windows)]
pub fn process_basename(pid: Option<u32>) -> String {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

    let Some(pid) = pid.filter(|&p| p != 0) else {
        return "-".to_string();
    };
    // SAFETY: query-only process handle, closed below.
    let Ok(proc_h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return "-".to_string();
    };
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 code units.
    let ok = unsafe { QueryFullProcessImageNameW(proc_h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
    // SAFETY: handle opened above.
    unsafe {
        let _ = CloseHandle(proc_h);
    }
    if !ok || len == 0 {
        return "-".to_string();
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    sanitize_basename(&path)
}

/// Records an app/connection switch using the host-verified sanitized process basename.
pub fn record_app_switch(basename: &str) {
    let clean = sanitize_basename(basename);
    let ms = uptime_ms();
    lock().push_other(format!("t={ms} event=app_switch app={clean}"));
}

/// Records a settings hot-reload event (numeric fields only, never user text).
pub fn record_settings_reload(config_gen: u64, key_scheme: u8, rerank: bool, w1_packs: u32, rebuild_ok: bool) {
    let ms = uptime_ms();
    lock().push_other(format!("t={ms} event=settings_reload gen={config_gen} scheme={key_scheme} rerank={} packs={w1_packs} rebuild_ok={}", u8::from(rerank), u8::from(rebuild_ok)));
}

fn format_opencc_load_failed(ms: u64) -> String {
    format!("t={ms} event=opencc_load ok=0")
}

/// Records an OpenCC table load failure (static ASCII + timestamp only, never paths or filenames, R2-safe).
pub fn record_opencc_load_failed() {
    let ms = uptime_ms();
    lock().push_other(format_opencc_load_failed(ms));
}

/// Records an answer a connection of protocol `proto` could not take, which ended the connection (`conn::send`): the version and how many there were since
/// the host started, nothing of the answer (R2-safe).
pub fn record_unsendable(proto: u16) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let ms = uptime_ms();
    lock().push_other(format!("t={ms} event=answer_not_sent proto={proto} count={n}"));
}

/// Records a host-observed `T_SET_ASCII` toggle event (never records `interrupted` or typed text).
pub fn record_ascii(tag: &str) {
    let clean = sanitize_basename(tag);
    let ms = uptime_ms();
    lock().push_ascii(format!("t={ms} event=ascii tag={clean}"));
}

fn format_startup_priority(prio_class: u32, mem_prio: u32, mem_ok: bool, eco_ctrl: u32, eco_state: u32, eco_err: u32) -> String {
    let mem = if mem_ok { mem_prio.to_string() } else { "err".to_string() };
    let eco = if eco_err == 0 { format!("{eco_ctrl}:{eco_state}") } else { format!("e{eco_err}") };
    format!("prio pc=0x{prio_class:X} mem={mem} eco={eco}")
}

/// Records normalized startup CPU/memory/EcoQoS priority readback (static ASCII + numbers only, R2-safe).
pub fn set_startup_priority(prio_class: u32, mem_prio: u32, mem_ok: bool, eco_ctrl: u32, eco_state: u32, eco_err: u32) {
    let line = format_startup_priority(prio_class, mem_prio, mem_ok, eco_ctrl, eco_state, eco_err);
    lock().startup_prio = Some(line);
}

/// Exports the current diagnostic snapshot (`(clear_gen, empty, text_utf16)`).
pub fn export() -> (u64, bool, Vec<u16>) {
    lock().export()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn sanitize_basename_enforces_whitelist_and_bounds() {
        assert_eq!(sanitize_basename(r"C:\Windows\System32\notepad.exe"), "notepad.exe");
        assert_eq!(sanitize_basename("/usr/bin/my_app-1.2"), "my_app-1.2");
        assert_eq!(sanitize_basename("C:\\Apps\\My App (中文)\\evil\nname.exe"), "evil?name.exe");
        assert_eq!(sanitize_basename("C:\\Apps\\bad name 中文\\t\t.exe"), "t?.exe");
        assert_eq!(sanitize_basename(r"C:\Apps\space name 中文.exe"), "space?name???.exe");
        assert_eq!(sanitize_basename(""), "-");
        assert_eq!(sanitize_basename(r"C:\trailing\"), "-");
        let long = "a".repeat(200);
        assert_eq!(sanitize_basename(&long).len(), BASENAME_MAX);
    }

    #[test]
    fn toggle_clears_buffers_and_bumps_clear_gen_both_directions() {
        let mut s = DiagState::new();
        assert_eq!(s.clear_gen, 0);
        s.push_other("t=1 event=app_switch app=notepad.exe".into());
        s.push_ascii("t=2 event=ascii tag=ascii_on".into());
        let (g0, empty0, text0) = s.export();
        assert_eq!(g0, 0);
        assert!(!empty0);
        assert!(proto::diag_text_ok(&text0));

        // Same state is a no-op.
        s.set_enabled(true);
        assert_eq!(s.clear_gen, 0);
        assert!(!s.other.is_empty());

        // true -> false clears and increments clear_gen.
        s.set_enabled(false);
        assert_eq!(s.clear_gen, 1);
        assert!(s.other.is_empty() && s.ascii.is_empty());
        let (g1, empty1, text1) = s.export();
        assert_eq!(g1, 1);
        assert!(empty1 && text1.is_empty());
        // Pushing while disabled drops events.
        s.push_other("ignored".into());
        assert!(s.other.is_empty());

        // false -> true ALSO clears and increments clear_gen.
        s.set_enabled(true);
        assert_eq!(s.clear_gen, 2);
        let (g2, empty2, text2) = s.export();
        assert_eq!(g2, 2);
        assert!(empty2 && text2.is_empty());
    }

    #[test]
    fn ring_buffers_are_bounded() {
        let mut s = DiagState::new();
        for i in 0..(OTHER_CAP + 50) {
            s.push_other(format!("other-{i}"));
        }
        for i in 0..(ASCII_CAP + 50) {
            s.push_ascii(format!("ascii-{i}"));
        }
        assert_eq!(s.other.len(), OTHER_CAP);
        assert_eq!(s.ascii.len(), ASCII_CAP);
        assert_eq!(s.other.front().unwrap(), "other-50");
        assert_eq!(s.ascii.front().unwrap(), "ascii-50");
        let (_, empty, text) = s.export();
        assert!(!empty && text.len() <= proto::DIAG_MAX_UTF16 && proto::diag_text_ok(&text));
    }

    #[test]
    fn startup_prio_passes_diag_text_ok_and_respects_enabled() {
        let mut s = DiagState::new();
        s.startup_prio = Some(format_startup_priority(0x20, 5, true, 1, 0, 0));
        s.push_other("t=1 event=app_switch app=notepad.exe".into());
        let (g0, empty0, text0) = s.export();
        assert_eq!(g0, 0);
        assert!(!empty0);
        assert!(proto::diag_text_ok(&text0));
        let rendered = String::from_utf16_lossy(&text0);
        assert!(rendered.starts_with("shanjie-host diag\nprio pc=0x20 mem=5 eco=1:0\nt=1 event=app_switch app=notepad.exe\n"));

        // Disabled state hides startup_prio too without clearing it.
        s.set_enabled(false);
        let (g1, empty1, text1) = s.export();
        assert_eq!(g1, 1);
        assert!(empty1 && text1.is_empty());

        // Re-enabling preserves startup_prio even though ring buffers were cleared.
        s.set_enabled(true);
        let (g2, empty2, text2) = s.export();
        assert_eq!(g2, 2);
        assert!(!empty2);
        assert!(proto::diag_text_ok(&text2));
        let rendered2 = String::from_utf16_lossy(&text2);
        assert_eq!(rendered2, "shanjie-host diag\nprio pc=0x20 mem=5 eco=1:0\n");

        // Win10 readback error formatting is also valid diag text.
        s.startup_prio = Some(format_startup_priority(0x20, 0, false, 0, 0, 87));
        let (_, empty3, text3) = s.export();
        assert!(!empty3 && proto::diag_text_ok(&text3));
        assert_eq!(String::from_utf16_lossy(&text3), "shanjie-host diag\nprio pc=0x20 mem=err eco=e87\n");
    }

    #[test]
    fn opencc_load_failed_passes_diag_text_ok_and_respects_enabled() {
        let mut s = DiagState::new();
        s.push_other(format_opencc_load_failed(42));
        let (_, empty0, text0) = s.export();
        assert!(!empty0 && proto::diag_text_ok(&text0));
        assert_eq!(String::from_utf16_lossy(&text0), "shanjie-host diag\nt=42 event=opencc_load ok=0\n");

        s.set_enabled(false);
        s.push_other(format_opencc_load_failed(99));
        let (_, empty1, text1) = s.export();
        assert!(empty1 && text1.is_empty());
    }

    fn exported(s: &DiagState) -> String {
        let (_, empty, text) = s.export();
        assert!(!empty && text.len() <= proto::DIAG_MAX_UTF16 && proto::diag_text_ok(&text));
        String::from_utf16(&text).expect("valid UTF-16")
    }

    /// Full buffers do not fit in one export: the lines left out are the oldest, whole, and the export says so.
    #[test]
    fn an_export_that_does_not_fit_keeps_the_newest_whole_lines() {
        let mut s = DiagState::new();
        s.startup_prio = Some(format_startup_priority(0x20, 5, true, 1, 0, 0));
        for i in 0..OTHER_CAP {
            s.push_other(format!("t={i} event=app_switch app=notepad.exe"));
        }
        for i in 0..ASCII_CAP {
            s.push_ascii(format!("t={i} event=ascii tag=ascii_on"));
        }
        let text = exported(&s);
        assert!(text.ends_with("t=199 event=ascii tag=ascii_on\n"), "the last switch of the mode is there");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[..3], ["shanjie-host diag", "(older lines left out)", "prio pc=0x20 mem=5 eco=1:0"]);
        // The 200 lines of the mode fit whole; the rest of the room goes to the newest of the others, in their order.
        let (other, ascii) = lines[3..].split_at(lines.len() - 3 - ASCII_CAP);
        assert!(ascii.iter().enumerate().all(|(i, l)| *l == format!("t={i} event=ascii tag=ascii_on")));
        let first = OTHER_CAP - other.len();
        assert!(first > 0 && other.iter().zip(first..).all(|(l, i)| *l == format!("t={i} event=app_switch app=notepad.exe")));
        // Not one more line would have fit.
        assert!(text.len() + format!("t={} event=app_switch app=notepad.exe\n", first - 1).len() > proto::DIAG_MAX_UTF16);
    }

    /// Up to the limit nothing is left out and nothing is added.
    #[test]
    fn an_export_that_fits_exactly_is_whole() {
        let mut s = DiagState::new();
        s.push_ascii("last".into());
        let fixed = "shanjie-host diag\n\nlast\n".len();
        s.push_other("x".repeat(proto::DIAG_MAX_UTF16 - fixed));
        let text = exported(&s);
        assert_eq!(text.len(), proto::DIAG_MAX_UTF16);
        assert!(text.starts_with("shanjie-host diag\nxxx") && text.ends_with("x\nlast\n"));
        s.push_other("y".into());
        assert_eq!(exported(&s), "shanjie-host diag\n(older lines left out)\ny\nlast\n");
    }

    /// Long mode lines do not push the others out: past their share only the newest of them stay.
    #[test]
    fn neither_buffer_pushes_the_other_out() {
        let mut s = DiagState::new();
        for i in 0..100 {
            s.push_ascii(format!("ascii-{i} {}", "a".repeat(300)));
            s.push_other(format!("other-{i} {}", "o".repeat(300)));
        }
        let text = exported(&s);
        let count = |p: &str| text.lines().filter(|l| l.starts_with(p)).count();
        assert!(text.contains("other-99 ") && text.contains("ascii-99 ") && count("other-") > 20 && count("ascii-") > 20);
        assert!(!text.contains("other-0 ") && !text.contains("ascii-0 "));
    }

    #[test]
    fn what_is_not_printable_ascii_is_exported_as_question_marks() {
        let mut s = DiagState::new();
        s.push_other("a\té中\u{1F600}\u{202E}\u{7F}~".into());
        assert_eq!(exported(&s), "shanjie-host diag\na??????~\n");
    }

    /// Fixed-seed xorshift64* for the random tests of this crate; a test that fails names its seed and round.
    pub(crate) struct Rng {
        state: u64,
        seed: u64,
        pub(crate) round: u32,
    }

    impl Rng {
        pub(crate) fn new(seed: u64) -> Self {
            Self { state: seed, seed, round: 0 }
        }
        pub(crate) fn next(&mut self) -> u64 {
            self.state ^= self.state >> 12;
            self.state ^= self.state << 25;
            self.state ^= self.state >> 27;
            self.state.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        pub(crate) fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    impl Drop for Rng {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("seed {:#x}, round {}", self.seed, self.round);
            }
        }
    }

    /// Whatever is recorded, the client takes the export, and the newest line of each buffer is in it.
    #[test]
    fn any_recorded_text_exports_as_a_message_the_client_takes() {
        const PIECES: [&str; 10] = ["t=1 ", "event=ascii ", "é", "中", "\u{1F600}", "\0", "\r", "\u{202E}", "\u{85}", "~"];
        let mut r = Rng::new(0x2BA7_E155_1F2C_9A6D);
        let (mut cut, mut whole, mut empty_ones) = (0, 0, 0);
        for i in 0..600 {
            r.round = i;
            let mut s = DiagState::new();
            if r.below(2) == 0 {
                s.startup_prio = Some(format_startup_priority(r.next() as u32, r.next() as u32, r.below(2) == 0, r.next() as u32, 0, r.below(2) as u32));
            }
            let most = [1, 20, 60][r.below(3)];
            let (others, asciis) = (r.below(300), r.below(ASCII_CAP + 20));
            let mut line = |tag: &str, n: usize| format!("{tag}{n} {}", (0..r.below(most)).map(|_| PIECES[r.below(PIECES.len())]).collect::<String>());
            (0..others).for_each(|n| s.push_other(line("o", n)));
            (0..asciis).for_each(|n| s.push_ascii(line("a", n)));
            if r.below(20) == 0 {
                s.set_enabled(false);
            }
            let (clear_gen, empty, text) = s.export();
            assert!(text.len() <= proto::DIAG_MAX_UTF16 && proto::diag_text_ok(&text));
            assert_eq!(empty, text.is_empty());
            let f = proto::encode_server(1, &proto::ServerMsg::Diag { clear_gen, empty, text: text.clone() }).expect("an export fits");
            assert!(proto::decode_server(&f).is_some(), "the client takes it");
            if empty {
                empty_ones += 1;
                continue;
            }
            let text = String::from_utf16(&text).unwrap();
            assert!(text.ends_with('\n'));
            for (tag, n) in [("o", others), ("a", asciis)] {
                assert!(n == 0 || text.contains(&format!("\n{tag}{} ", n - 1)), "the newest line");
            }
            *if text.contains("\n(older lines left out)\n") { &mut cut } else { &mut whole } += 1;
        }
        assert!(cut > 50 && whole > 50 && empty_ones > 5, "{cut} cut, {whole} whole, {empty_ones} empty");
    }
}
