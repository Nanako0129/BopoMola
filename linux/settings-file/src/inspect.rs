//! Read-only homophone ranking inspector state machine for `bopomola-settings` (docs/spec/linux.md §10.2, §10.3).
//!
//! `Inspector` owns UI-facing state on the main thread; blocking socket IPC runs off-thread via [`InspectJob::run`].
//! All ranking, scoring, and decay math execute strictly inside `core/` behind `ClientMsg::InspectReading`.
//!
//! R2: what is asked and returned is user text and habit. Nothing carrying query/candidate text derives `Debug`,
//! and every buffer holding user text or candidate details is wrapped in `Zeroed` and wiped on drop.

use crate::user_words::{tidy_str, Env};
use shanjie_win_proto::inspect::{
    context_label, source_label, InspectCandidate, InspectReadingResult, DONE, INVALID, LEFT_MAX, NO_MODEL, QUERY_MAX, RULE_LABELS,
};
use shanjie_win_proto::reading_keys::offered;
use shanjie_win_proto::wipe::Zeroed;
use std::fmt::{self, Write};

pub mod text {
    pub const TITLE: &str = "詞彙排序查詢";
    pub const ROW_TITLE: &str = "詞彙排序查詢";
    pub const OPEN_BTN: &str = "查詢…";
    pub const QUERY_PLACEHOLDER: &str = "查詢詞或注音";
    pub const QUERY_PLACEHOLDER_BOPOMOFO: &str = "直接以注音鍵輸入讀音（空白鍵一聲）";
    pub const LEFT_PLACEHOLDER: &str = "前文（選填，看最後 1–2 字）";
    pub const SEARCH_BTN: &str = "查詢";
    pub const READING_KEYS_LABEL: &str = "注音鍵";
    pub const READING_KEYS_TOOLTIP: &str = "開啟後直接在查詢欄以注音鍵盤輸入讀音（適用於標準與倚天排列）";
    pub const HELP_NOTE: &str = "唯讀查詢指定詞或注音的候選排序與計分來源，不會改變任何記憶。\n\n來源：詞庫、補充詞庫、詞包、自訂詞、學到的新詞。\n規則：自訂詞、照前文記得、選過就記得、記憶已變淡、常用詞加分、敏感詞排後面、異體字排後面。\n前文吻合：前文相同、前一個字相同、不分前文、新詞記錄。\n分數為套用記憶與規則後的有效分數（分數越高排越前，負數越接近 0 越高），記憶強度會隨未使用的天數自然衰減。\n\n標準與倚天排列可開啟「注音鍵」，直接輸入特定注音讀音（例如查詢破音字）而不經過輸入法選字。";
    pub const SCORE_HINT: &str = "同一讀音中，分數越高排越前（負數越接近 0 越高）。";

    pub const ASKING: &str = "查詢中…";
    pub const TYPE_SOMETHING: &str = "請輸入詞或注音。";
    pub const TOO_LONG: &str = "內容太長，請只查一個詞或它的注音。";
    pub const NOT_FOUND: &str = "查不到。輸入注音時，每個音節用空格分開，並標上聲調。";
    pub const NO_MODEL_LOADED: &str = "語言模型沒有載入，現在不能查詢。";
    pub const FAILED: &str = "查詢失敗，請再試一次。";
    pub const NOT_RUNNING: &str = "請先切換到善解輸入法，再回到這裡。";
    pub const NO_ANSWER: &str = "輸入法沒有回應，請再試一次。";
    pub const HIDDEN: &str = "現在讀不到選字記憶與自訂詞，下面只有詞庫的排序。";
    pub const NO_LEARNING_FILE: &str = "選字記憶的檔案現在不能用，下面沒有算進存好的記憶；自訂詞讀得到時照樣算進來。";
    pub const CUT: &str = "結果太多，每個讀音只列出排在前面的。";
}

/// Why an inspector IPC request did not obtain a result. Fieldless (R2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InspectMiss {
    NotRunning,
    NoAnswer,
}

/// One read-only `InspectReading` job to execute on a background thread.
pub struct InspectJob {
    number: u64,
    query: Zeroed<Vec<u8>>,
    left_ctx: Zeroed<Vec<u8>>,
}

/// Result of [`InspectJob::run`], returned to [`Inspector::take`].
pub struct InspectReply {
    number: u64,
    answer: Result<Zeroed<InspectReadingResult>, InspectMiss>,
}

impl InspectJob {
    pub fn id(&self) -> u64 {
        self.number
    }

    pub fn run(self, env: &Env) -> InspectReply {
        let answer = env.inspect(&self.query, &self.left_ctx);
        InspectReply { number: self.number, answer }
    }
}

impl InspectReply {
    /// For a background job whose thread ended without an answer.
    pub fn lost(number: u64) -> InspectReply {
        InspectReply { number, answer: Err(InspectMiss::NoAnswer) }
    }
}

enum Page {
    Empty,
    Said(&'static str),
    Found(Zeroed<InspectReadingResult>),
}

/// UI-thread state machine for `詞彙排序查詢`.
pub struct Inspector {
    page: Page,
    last_number: u64,
    out: Option<u64>,
    /// Lightweight `注音鍵` toggle (default OFF; visible/active only on Standard/Eten; resets on close).
    reading_keys: bool,
}

impl Default for Inspector {
    fn default() -> Self {
        Self::new()
    }
}

impl Inspector {
    pub fn new() -> Self {
        Self { page: Page::Empty, last_number: 0, out: None, reading_keys: false }
    }

    /// Starts a new query. Returns `Some(InspectJob)` if valid to run on a background thread,
    /// or `None` if validation failed locally (status message is set in [`Self::message`]).
    pub fn ask(&mut self, query: &str, left: &str) -> Option<InspectJob> {
        self.forget();
        match self.build_job(query, left) {
            Ok(job) => {
                self.out = Some(job.number);
                self.page = Page::Said(text::ASKING);
                Some(job)
            }
            Err(why) => {
                self.page = Page::Said(why);
                None
            }
        }
    }

    fn build_job(&mut self, query: &str, left: &str) -> Result<InspectJob, &'static str> {
        if query.len() > QUERY_MAX * 4 {
            return Err(text::TOO_LONG);
        }
        let q = tidy_str(query);
        if q.is_empty() {
            return Err(text::TYPE_SOMETHING);
        }
        if q.len() > QUERY_MAX {
            return Err(text::TOO_LONG);
        }
        let l = tidy_str(left);
        let tail = last_two_chars(&l);
        if tail.len() > LEFT_MAX {
            return Err(text::TYPE_SOMETHING);
        }
        let mut q_bytes = Zeroed::new(Vec::with_capacity(q.len()));
        q_bytes.extend_from_slice(q.as_bytes());
        let mut l_bytes = Zeroed::new(Vec::with_capacity(tail.len()));
        l_bytes.extend_from_slice(tail.as_bytes());
        self.last_number += 1;
        Ok(InspectJob { number: self.last_number, query: q_bytes, left_ctx: l_bytes })
    }

    /// Called when the inspector subpage/window closes: drops all cached results, cancels in-flight matching,
    /// and resets `注音鍵` to OFF.
    pub fn clear(&mut self) {
        self.forget();
        self.reading_keys = false;
    }

    fn forget(&mut self) {
        self.page = Page::Empty;
        self.out = None;
    }

    pub fn set_reading_keys(&mut self, on: bool) {
        self.reading_keys = on;
    }

    pub fn reading_keys(&self) -> bool {
        self.reading_keys
    }

    /// Whether direct Bopomofo key capture is active for the query entry right now.
    pub fn effective_reading_keys(&self, layout: u8) -> bool {
        self.reading_keys && offered(layout)
    }

    /// Accepts a completed reply. Returns `true` iff it matched the active query.
    pub fn take(&mut self, reply: InspectReply) -> bool {
        if self.out != Some(reply.number) {
            return false;
        }
        self.out = None;
        self.page = match reply.answer {
            Ok(a) => match a.code {
                DONE if a.groups.iter().all(|g| g.candidates.is_empty()) => Page::Said(text::NOT_FOUND),
                DONE => Page::Found(a),
                INVALID => Page::Said(text::NOT_FOUND),
                NO_MODEL => Page::Said(text::NO_MODEL_LOADED),
                _ => Page::Said(text::FAILED),
            },
            Err(InspectMiss::NotRunning) => Page::Said(text::NOT_RUNNING),
            Err(InspectMiss::NoAnswer) => Page::Said(text::NO_ANSWER),
        };
        true
    }

    pub fn is_asking(&self) -> bool {
        self.out.is_some()
    }

    pub fn message(&self) -> Option<&'static str> {
        match self.page {
            Page::Said(s) => Some(s),
            Page::Empty | Page::Found(_) => None,
        }
    }

    fn found(&self) -> Option<&InspectReadingResult> {
        match &self.page {
            Page::Found(r) => Some(r),
            Page::Empty | Page::Said(_) => None,
        }
    }

    pub fn notices(&self) -> Vec<&'static str> {
        let Some(r) = self.found() else { return Vec::new() };
        let mut out = Vec::new();
        if !r.learning_read {
            out.push(if r.learning_unavailable { text::NO_LEARNING_FILE } else { text::HIDDEN });
        }
        if r.truncated {
            out.push(text::CUT);
        }
        out
    }

    pub fn groups(&self) -> usize {
        self.found().map_or(0, |r| r.groups.len())
    }

    pub fn rows(&self, group: usize) -> usize {
        self.found().and_then(|r| r.groups.get(group)).map_or(0, |g| g.candidates.len())
    }

    pub fn reading(&self, group: usize) -> Option<Zeroed<String>> {
        let g = self.found()?.groups.get(group)?;
        Some(decode_utf16_zeroed(&g.reading))
    }

    fn row(&self, group: usize, row: usize) -> Option<&InspectCandidate> {
        self.found()?.groups.get(group)?.candidates.get(row)
    }

    pub fn word(&self, group: usize, row: usize) -> Option<Zeroed<String>> {
        Some(decode_utf16_zeroed(&self.row(group, row)?.word))
    }

    pub fn rank(&self, group: usize, row: usize) -> Option<u32> {
        Some(self.row(group, row)?.rank)
    }

    pub fn source(&self, group: usize, row: usize) -> Option<&'static str> {
        source_label(self.row(group, row)?.source)
    }

    /// Rule badges followed by context-match tier badge (if any).
    pub fn badges(&self, group: usize, row: usize) -> Vec<&'static str> {
        let Some(c) = self.row(group, row) else { return Vec::new() };
        let mut out: Vec<&'static str> = RULE_LABELS
            .iter()
            .filter(|(bit, _)| c.rule_flags & bit != 0)
            .map(|(_, label)| *label)
            .collect();
        if let Some(ctx) = context_label(c.context_match) {
            out.push(ctx);
        }
        out
    }

    pub fn detail(&self, group: usize, row: usize) -> Option<Zeroed<String>> {
        let c = self.row(group, row)?;
        let mut out = Zeroed::new(String::with_capacity(DETAIL_MAX));
        let _ = write!(out, "分數 {}　原始分數 {}", Score(c.effective_score), Score(c.base_score));
        if c.learned_weight > 0.0 {
            let _ = write!(out, "　記憶強度 {}", Score(c.learned_weight));
        }
        if let Some((y, m, d)) = date(c.last_used_day) {
            let _ = write!(out, "　上次使用 {y}-{m:02}-{d:02}");
        }
        Some(out)
    }
}

fn decode_utf16_zeroed(units: &[u16]) -> Zeroed<String> {
    let mut s = String::with_capacity(units.len() * 3);
    s.extend(char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
    Zeroed::new(s)
}

fn last_two_chars(s: &str) -> &str {
    match s.char_indices().rev().nth(1) {
        Some((idx, _)) => &s[idx..],
        None => s,
    }
}

const DETAIL_MAX: usize = 1_100;

struct Score(f64);

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2}", if self.0.abs() < 0.005 { 0.0 } else { self.0 })
    }
}

/// Howard Hinnant's `civil_from_days` for `last_used_day` (days since 1970-01-01).
/// `0` means unused (`None`); years outside `1..=9999` return `None`.
pub fn date(day: i64) -> Option<(i32, u8, u8)> {
    if day <= 0 {
        return None;
    }
    let z = day.checked_add(719_468)?;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    if !(1..=9_999).contains(&y) {
        return None;
    }
    Some((y as i32, m as u8, d as u8))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use shanjie_win_proto::inspect::{
        InspectGroup, CTX_EXACT, CTX_NONE, FAILED, RULE_CONTEXT_LEARN, RULE_DECAYED, RULE_USER_WORD, SRC_BASE, SRC_USER_WORD,
    };
    use shanjie_win_proto::{self as proto, ClientConfig, ClientMsg, ServerMsg, LEARNING_STATUS_UNAVAILABLE};
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = PathBuf::from("/tmp").join(format!("bpm-ins-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sub = d.join("bopomola");
        std::fs::create_dir(&sub).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn bind_sock(rt: &Path, name: &str) -> UnixListener {
        let p = rt.join("bopomola").join(name);
        let _ = std::fs::remove_file(&p);
        let l = UnixListener::bind(&p).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        l
    }

    fn read_wire(s: &mut UnixStream) -> Option<(u64, ClientMsg)> {
        let mut head = [0u8; 4];
        s.read_exact(&mut head).ok()?;
        let n = proto::frame_len(head)?;
        let mut buf = vec![0u8; n];
        buf[..4].copy_from_slice(&head);
        s.read_exact(&mut buf[4..]).ok()?;
        proto::decode_client(&buf)
    }

    fn send_wire(s: &mut UnixStream, seq: u64, m: &ServerMsg) {
        let f = proto::encode_server(seq, m).unwrap();
        s.write_all(&f).unwrap();
    }

    fn sample_result(word: &str, learning_read: bool, learning_unavailable: bool, truncated: bool) -> InspectReadingResult {
        InspectReadingResult {
            code: DONE,
            learning_read,
            learning_unavailable,
            truncated,
            groups: vec![InspectGroup {
                reading: "ㄩㄝˋ ㄒㄧㄣ".encode_utf16().collect(),
                candidates: vec![InspectCandidate {
                    word: word.encode_utf16().collect(),
                    rank: 1,
                    source: SRC_USER_WORD,
                    rule_flags: RULE_USER_WORD | RULE_CONTEXT_LEARN | RULE_DECAYED,
                    context_match: CTX_EXACT,
                    base_score: -5.25,
                    effective_score: -1.10,
                    learned_weight: 0.75,
                    last_used_day: 20_817,
                }],
            }],
        }
    }

    fn spawn_inspect_mock(
        listener: UnixListener,
        flags: u8,
        user_words_state: u8,
        word: &'static str,
        expect_query: bool,
    ) -> std::thread::JoinHandle<usize> {
        use shanjie_win_proto::user_words::{Status, UserWords};
        std::thread::spawn(move || {
            let mut queries = 0usize;
            // Connection 1: probe Hello -> Welcome, then ListUserWords(0, 0) -> UserWords(status).
            let (mut s, _) = listener.accept().unwrap();
            let (seq, m) = read_wire(&mut s).unwrap();
            assert!(matches!(m, ClientMsg::Hello { .. }));
            let cfg = ClientConfig { learning_status_flags: flags, ..ClientConfig::default() };
            send_wire(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
            let (seq_p, m_p) = read_wire(&mut s).unwrap();
            assert!(matches!(m_p, ClientMsg::ListUserWords { offset: 0, limit: 0 }));
            send_wire(
                &mut s,
                seq_p,
                &ServerMsg::UserWords(UserWords {
                    status: Status { state: user_words_state, ..Status::default() },
                    items: Vec::new(),
                }),
            );
            drop(s);
            if expect_query {
                let (mut s, _) = listener.accept().unwrap();
                let (seq1, m1) = read_wire(&mut s).unwrap();
                assert!(matches!(m1, ClientMsg::Hello { .. }));
                send_wire(&mut s, seq1, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
                let (seq2, m2) = read_wire(&mut s).unwrap();
                assert!(matches!(m2, ClientMsg::InspectReading { .. }));
                queries += 1;
                let learning_read = flags & LEARNING_STATUS_UNAVAILABLE == 0;
                let res = sample_result(word, learning_read, !learning_read, false);
                send_wire(&mut s, seq2, &ServerMsg::InspectReadingResult(res));
            }
            queries
        })
    }

    #[test]
    fn dual_socket_prefers_lock_holder_and_falls_back_when_none_holds_lock() {
        use shanjie_win_proto::user_words::{STATE_CLOSED, STATE_READY};
        // SAFETY: no preconditions.
        let uid = unsafe { libc::geteuid() };

        // Case 1: ibus.sock is STATE_CLOSED (no lock), engine.sock holds lock (STATE_READY) -> prefers engine.sock.
        let rt1 = scratch("holder");
        let l_ibus = bind_sock(&rt1, "ibus.sock");
        let l_eng = bind_sock(&rt1, "engine.sock");
        let t_ibus = spawn_inspect_mock(l_ibus, LEARNING_STATUS_UNAVAILABLE, STATE_CLOSED, "舊詞", false);
        let t_eng = spawn_inspect_mock(l_eng, 0, STATE_READY, "閱心", true);
        let env = Env::new(Some(rt1.as_os_str()), None, None, uid);
        let mut ins = Inspector::new();
        let job = ins.ask("ㄩㄝˋ ㄒㄧㄣ", "前文測試").unwrap();
        assert!(ins.is_asking());
        let reply = job.run(&env);
        assert!(ins.take(reply));
        assert_eq!(t_ibus.join().unwrap(), 0);
        assert_eq!(t_eng.join().unwrap(), 1);
        assert_eq!(&*ins.word(0, 0).unwrap(), "閱心");
        assert_eq!(ins.notices(), Vec::<&str>::new());
        assert_eq!(ins.source(0, 0), Some("自訂詞"));
        assert_eq!(ins.badges(0, 0), vec!["自訂詞", "照前文記得", "記憶已變淡", "前文相同"]);
        assert_eq!(&*ins.detail(0, 0).unwrap(), "分數 -1.10　原始分數 -5.25　記憶強度 0.75　上次使用 2026-12-30");
        std::fs::remove_dir_all(&rt1).unwrap();

        // Case 2: only ibus.sock runs and is memory-only (STATE_CLOSED) -> falls back to it and surfaces learning_unavailable notice.
        let rt2 = scratch("fallback");
        let l_ibus = bind_sock(&rt2, "ibus.sock");
        let t_ibus = spawn_inspect_mock(l_ibus, LEARNING_STATUS_UNAVAILABLE, STATE_CLOSED, "閱心", true);
        let env2 = Env::new(Some(rt2.as_os_str()), None, None, uid);
        let job2 = ins.ask("閱心", "").unwrap();
        assert!(ins.take(job2.run(&env2)));
        assert_eq!(t_ibus.join().unwrap(), 1);
        assert_eq!(ins.notices(), vec![text::NO_LEARNING_FILE]);
        std::fs::remove_dir_all(&rt2).unwrap();

        // Case 3: ibus.sock healthy, engine.sock is an unsafe symlink -> fail closed!
        let rt3 = scratch("unsafe");
        let l_ibus = bind_sock(&rt3, "ibus.sock");
        let t_ibus = spawn_inspect_mock(l_ibus, 0, STATE_READY, "閱心", false);
        std::os::unix::fs::symlink("/nonexistent", rt3.join("bopomola").join("engine.sock")).unwrap();
        let env3 = Env::new(Some(rt3.as_os_str()), None, None, uid);
        let job3 = ins.ask("閱心", "").unwrap();
        assert!(ins.take(job3.run(&env3)));
        assert_eq!(t_ibus.join().unwrap(), 0);
        assert_eq!(ins.message(), Some(text::NO_ANSWER));
        std::fs::remove_dir_all(&rt3).unwrap();

        // Case 4: no engine running -> NotRunning notice.
        let rt4 = scratch("empty");
        let env4 = Env::new(Some(rt4.as_os_str()), None, None, uid);
        let job4 = ins.ask("閱心", "").unwrap();
        assert!(ins.take(job4.run(&env4)));
        assert_eq!(ins.message(), Some(text::NOT_RUNNING));
        std::fs::remove_dir_all(&rt4).unwrap();
    }

    #[test]
    fn reading_keys_toggle_and_notices_and_stale_replies() {
        let mut ins = Inspector::new();
        assert!(!ins.reading_keys());
        assert!(!ins.effective_reading_keys(0));
        ins.set_reading_keys(true);
        assert!(ins.effective_reading_keys(0));
        assert!(ins.effective_reading_keys(1));
        assert!(!ins.effective_reading_keys(2));
        assert!(!ins.effective_reading_keys(3));
        ins.clear();
        assert!(!ins.reading_keys());

        // Validation errors.
        assert!(ins.ask("   ", "").is_none());
        assert_eq!(ins.message(), Some(text::TYPE_SOMETHING));
        assert!(ins.ask(&"a".repeat(QUERY_MAX + 1), "").is_none());
        assert_eq!(ins.message(), Some(text::TOO_LONG));

        // Stale reply ignored.
        let j1 = ins.ask("閱心", "我是前文").unwrap();
        assert_eq!(&*j1.left_ctx, "前文".as_bytes());
        let j2 = ins.ask("銀行", "").unwrap();
        let stale = InspectReply { number: j1.id(), answer: Ok(Zeroed::new(sample_result("閱心", true, false, false))) };
        assert!(!ins.take(stale));
        assert!(ins.is_asking());

        // learning_read == false (privacy) + truncated notice.
        let r2 = InspectReply { number: j2.id(), answer: Ok(Zeroed::new(sample_result("銀行", false, false, true))) };
        assert!(ins.take(r2));
        assert_eq!(ins.notices(), vec![text::HIDDEN, text::CUT]);

        // Error codes.
        for (code, want) in [(INVALID, text::NOT_FOUND), (NO_MODEL, text::NO_MODEL_LOADED), (FAILED, text::FAILED)] {
            let j = ins.ask("測試", "").unwrap();
            let r = InspectReply { number: j.id(), answer: Ok(Zeroed::new(InspectReadingResult::failed(code, true))) };
            assert!(ins.take(r));
            assert_eq!(ins.message(), Some(want));
        }

        // Zeroed memory check.
        let _w = Watch::new(&["善解排詞"]);
        let j = ins.ask("善解排詞", "前文善解排詞").unwrap();
        let mut r = sample_result("善解排詞", true, false, false);
        r.groups[0].candidates[0].context_match = CTX_NONE;
        r.groups[0].candidates[0].source = SRC_BASE;
        assert!(ins.take(InspectReply { number: j.id(), answer: Ok(Zeroed::new(r)) }));
        drop(j);
        let _ = ins.word(0, 0);
        let _ = ins.reading(0);
        let _ = ins.detail(0, 0);
        ins.clear();
        assert_eq!(freed::seen(), 0);
    }

    #[test]
    fn civil_date_conversion() {
        assert_eq!(date(0), None);
        assert_eq!(date(-1), None);
        assert_eq!(date(1), Some((1970, 1, 2)));
        assert_eq!(date(20_817), Some((2026, 12, 30)));
        assert_eq!(date(i64::MAX), None);
        let _ = Duration::from_secs(0);
    }
}
