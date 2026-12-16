//! Portable MSI External UI progress state machine, `FilesInUse` self-filter, and R2-safe error formatter (WIN-W11 S6).
//!
//! Every arithmetic operation is overflow-safe and guards against `MSI_NULL_INTEGER` (`i32::MIN`),
//! zero totals, negative ticks, and malformed records so an External UI callback can never panic.

/// Windows Installer sentinel for an absent integer record field (`0x80000000` = `i32::MIN`).
pub const MSI_NULL_INTEGER: i32 = i32::MIN;

/// High-level operation being driven by the installer or maintenance executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    Install,
    Upgrade,
    Repair,
    Uninstall,
}

impl OperationKind {
    pub const fn progress_heading(self) -> &'static str {
        match self {
            Self::Install => "正在安裝",
            Self::Upgrade => "正在更新",
            Self::Repair => "正在修復",
            Self::Uninstall => "正在解除安裝",
        }
    }

    /// Middle label of the step indicator (aligned with `progress_heading`).
    pub const fn step_label(self) -> &'static str {
        match self {
            Self::Install => "安裝",
            Self::Upgrade => "更新",
            Self::Repair => "修復",
            Self::Uninstall => "解除安裝",
        }
    }

    pub const fn progress_status(self, is_rollback: bool) -> &'static str {
        if is_rollback {
            return "正在還原…";
        }
        match self {
            Self::Install => "正在安裝檔案與登錄輸入法…",
            Self::Upgrade => "正在更新檔案與輸入法…",
            Self::Repair => "正在修復檔案與登錄項目…",
            Self::Uninstall => "正在移除檔案與登錄項目…",
        }
    }

    pub const fn finish_heading(self) -> &'static str {
        match self {
            Self::Install | Self::Upgrade => "✓ 已經裝好了",
            Self::Repair => "✓ 已完成修復",
            Self::Uninstall => "✓ 已解除安裝",
        }
    }

    pub const fn finish_body(self) -> &'static str {
        match self {
            Self::Install => {
                "已經開著的程式切一次輸入法（Win + 空白鍵）就能開始用。\r\n\r\n如果輸入法清單裡沒有看到善解輸入法：到「設定 → 時間與語言 → 語言與地區 → 中文（繁體，台灣）→ 語言選項 → 新增鍵盤」加入「善解輸入法」。"
            }
            Self::Upgrade => {
                "新開啟的程式可直接切換善解輸入法（Win + 空白鍵）使用。升級前已經開著的程式（含檔案總管）請重新開啟，或直接登出再登入／重新開機讓所有程式切到新版。\r\n\r\n如果輸入法清單裡沒有看到善解輸入法：到「設定 → 時間與語言 → 語言與地區 → 中文（繁體，台灣）→ 語言選項 → 新增鍵盤」加入「善解輸入法」。"
            }
            Self::Repair => {
                "善解輸入法的檔案與登錄項目已修復完成。若修復前已有程式正在使用善解輸入法，請重新開啟該程式，或登出再登入／重新開機。"
            }
            Self::Uninstall => {
                "已從這台電腦移除善解輸入法。若有程式剛才仍在使用輸入法，待該程式重新開啟後即完全清除。"
            }
        }
    }

    /// Finish-page body when the MSI returns `3010` (`ERROR_SUCCESS_REBOOT_REQUIRED`): a locked
    /// `shanjie-settings.exe` or an injected `shanjie_tip.dll` is only replaced after a true
    /// restart (Issue #439). Explicitly warns against "Shut down" followed by power-on because
    /// Windows Fast Startup (`Hiberboot`) skips `PendingFileRenameOperations`. `Install` keeps its
    /// own wording and the keyboard-list guidance, because a fresh install can also come back
    /// `3010` when a leftover file is still locked.
    pub const fn finish_body_reboot(self) -> &'static str {
        match self {
            Self::Install => {
                "安裝已經完成，但有些正在被使用的檔案要等重新啟動電腦才會換成新版。\r\n\r\n請點選「重新啟動」（而非「關機」後再開機），完整套用這次安裝；重新啟動後再開啟的程式就會使用新版。\r\n\r\n如果輸入法清單裡沒有看到善解輸入法：到「設定 → 時間與語言 → 語言與地區 → 中文（繁體，台灣）→ 語言選項 → 新增鍵盤」加入「善解輸入法」。"
            }
            Self::Upgrade => {
                "更新已經完成，但有些正在被使用的檔案要等重新啟動電腦才會換成新版。\r\n\r\n請點選「重新啟動」（而非「關機」後再開機），完整套用這次更新；重新啟動後再開啟的程式就會使用新版。\r\n\r\n如果輸入法清單裡沒有看到善解輸入法：到「設定 → 時間與語言 → 語言與地區 → 中文（繁體，台灣）→ 語言選項 → 新增鍵盤」加入「善解輸入法」。"
            }
            Self::Repair => {
                "修復已經完成，但有些正在被使用的檔案要等重新啟動電腦才會換成新版。請點選「重新啟動」（而非「關機」後再開機），完整套用這次修復。"
            }
            Self::Uninstall => {
                "已從這台電腦移除善解輸入法，部分檔案會在重新啟動電腦後清除（請點選「重新啟動」，而非「關機」後再開機）。"
            }
        }
    }

    pub const fn error_heading(self) -> &'static str {
        match self {
            Self::Install | Self::Upgrade => "沒有裝好",
            Self::Repair | Self::Uninstall => "操作未完成",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Install => "安裝",
            Self::Upgrade => "更新",
            Self::Repair => "修復",
            Self::Uninstall => "解除安裝",
        }
    }
}

/// Safe progress state for `INSTALLMESSAGE_PROGRESS` records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgressState {
    pub total: u64,
    pub completed: u64,
    pub forward: bool,
    pub action_data_enabled: bool,
    pub action_data_step: u64,
    pub determinate: bool,
}

impl ProgressState {
    pub const fn new() -> Self {
        Self {
            total: 0,
            completed: 0,
            forward: true,
            action_data_enabled: false,
            action_data_step: 0,
            determinate: false,
        }
    }

    /// Processes a 4-field `INSTALLMESSAGE_PROGRESS` record (`field1..=field4`).
    ///
    /// - `field1 == 0`: Reset progress bar (`field2 = total`, `field3 = 0 forward / 1 backward`, `field4 = 0 execution / 1 script`).
    /// - `field1 == 1`: ActionInfo (`field2 = ticks per ActionData`, `field3 = 1 enable / 0 disable`).
    /// - `field1 == 2`: ProgressReport (`field2 = increment ticks`).
    /// - `field1 == 3`: Extend total (`field2 = additional ticks`).
    pub fn on_progress_record(&mut self, f1: i32, f2: i32, f3: i32, f4: i32) {
        if f1 == MSI_NULL_INTEGER {
            return;
        }
        match f1 {
            0 => {
                // Reset progress bar.
                let total = positive_ticks(f2);
                self.total = total;
                self.forward = f3 != 1;
                self.completed = if self.forward { 0 } else { total };
                self.action_data_enabled = false;
                self.action_data_step = 0;
                // f4 == 0: execution phase; f4 == 1: script generation phase.
                // Both can report determinate progress when total > 0.
                let _ = f4;
                self.determinate = total > 0;
            }
            1 => {
                // ActionInfo: enable/disable per-ActionData increments.
                if f3 == 1 {
                    let step = positive_ticks(f2);
                    self.action_data_step = step;
                    self.action_data_enabled = step > 0;
                } else {
                    self.action_data_enabled = false;
                    self.action_data_step = 0;
                }
            }
            2 => {
                // ProgressReport: advance ticks.
                let delta = positive_ticks(f2);
                self.advance(delta);
            }
            3 => {
                // Extend progress bar total.
                let extra = positive_ticks(f2);
                self.total = self.total.saturating_add(extra);
                if self.total > 0 {
                    self.determinate = true;
                }
            }
            _ => {}
        }
    }

    /// Processes `INSTALLMESSAGE_ACTIONDATA` when per-action-data progress is enabled.
    pub fn on_action_data(&mut self) {
        if self.action_data_enabled && self.action_data_step > 0 {
            self.advance(self.action_data_step);
        }
    }

    /// Processes `INSTALLMESSAGE_ACTIONSTART` (resets per-action-data step unless re-enabled).
    pub fn on_action_start(&mut self) {
        self.action_data_enabled = false;
        self.action_data_step = 0;
    }

    fn advance(&mut self, delta: u64) {
        if delta == 0 || self.total == 0 {
            return;
        }
        if self.forward {
            self.completed = self.completed.saturating_add(delta).min(self.total);
        } else {
            self.completed = self.completed.saturating_sub(delta);
        }
    }

    /// Returns `Some(0..=100)` when determinate, or `None` for marquee/indeterminate mode.
    pub fn percent(&self) -> Option<u8> {
        if !self.determinate || self.total == 0 {
            return None;
        }
        // Use u128 to guarantee zero overflow even if total is near u64::MAX.
        let pct = (u128::from(self.completed).saturating_mul(100)) / u128::from(self.total);
        Some(pct.min(100) as u8)
    }

    pub fn is_rollback(&self) -> bool {
        self.determinate && !self.forward
    }
}

fn positive_ticks(v: i32) -> u64 {
    if v == MSI_NULL_INTEGER || v <= 0 {
        0
    } else {
        v as u64
    }
}

/// Executables that belong to 善解 itself (Issue #439): an in-place upgrade replaces them, and the
/// injected TIP DLL needs a restart anyway, so they must never be shown as applications the user
/// has to close. Matched case-insensitively on the basename.
pub const OWN_PROCESS_NAMES: &[&str] = &["shanjie-settings.exe", "shanjie-host.exe", "shanjie-maintain.exe"];

/// Case-insensitive basename test for our own executables. The MSI's built-in `FilesInUse`
/// sometimes reports a bare process stem (`shanjie-settings`) instead of the image name, so the
/// `.exe` suffix is optional on both sides (Issue #439 review).
fn is_own_process_name(name_lower: &str) -> bool {
    let stem = name_lower.strip_suffix(".exe").unwrap_or(name_lower);
    OWN_PROCESS_NAMES
        .iter()
        .any(|n| n.strip_suffix(".exe").unwrap_or(n) == stem)
}

/// Filters `INSTALLMESSAGE_FILESINUSE` pairs `(proc_id_or_name, display_title)` to remove the
/// current process itself and every other 善解 executable (WIN-W11 S6, Issue #439).
///
/// Windows Installer populates `INSTALLMESSAGE_FILESINUSE` with `(field 2k+1, field 2k+2)` pairs
/// (odd field = PID or executable name, even field = window title or process description).
/// Because `shanjie-maintain.exe` lives inside `InstallDir` and has a visible window, we filter
/// out any entry matching `self_pid`, `self_exe_name` (case-insensitive, stripping any path),
/// or `self_window_title`. Remaining entries have any path prefixes stripped to avoid leaking
/// file system paths into the UI.
pub fn filter_files_in_use(
    pairs: &[(String, String)],
    self_pid: u32,
    self_exe_name: &str,
    self_window_title: &str,
    own_pids: &[u32],
) -> Vec<String> {
    let self_pid_str = self_pid.to_string();
    let self_exe_lower = basename(self_exe_name).to_ascii_lowercase();
    let own_pid_strs: Vec<String> = own_pids.iter().map(u32::to_string).collect();
    let mut out = Vec::new();
    for (first, second) in pairs {
        let f1 = first.trim();
        let f2 = second.trim();
        if f1.is_empty() && f2.is_empty() {
            continue;
        }
        let f1_base = basename(f1).to_ascii_lowercase();
        let f2_base = basename(f2).to_ascii_lowercase();
        if f1 == self_pid_str
            || f2 == self_pid_str
            || (!self_exe_lower.is_empty() && (f1_base == self_exe_lower || f2_base == self_exe_lower))
            || (!self_window_title.is_empty() && (f1 == self_window_title || f2 == self_window_title))
            || is_own_process_name(f1_base.as_str())
            || is_own_process_name(f2_base.as_str())
            || own_pid_strs.iter().any(|p| p == f1 || p == f2)
        {
            continue;
        }
        // Prefer the user-facing window title (`f2`), falling back to sanitized basename of `f1`.
        let label = if !f2.is_empty() {
            sanitize_display_name(f2)
        } else {
            sanitize_display_name(f1)
        };
        if !label.is_empty() && !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

/// Per-operation latch for `INSTALLMESSAGE_FILESINUSE` (Issue #414 / `WIN-MSI-FILESINUSE`).
///
/// During a `MajorUpgrade` (`Schedule="afterInstallInitialize"`), Windows Installer emits
/// `INSTALLMESSAGE_FILESINUSE` twice: once from the outer new MSI's `InstallValidate` and once
/// from the nested old MSI's `InstallValidate` inside `RemoveExistingProducts`. Once the user
/// explicitly chooses "繼續" (`id_ignore`) on a real non-empty prompt during this operation,
/// subsequent callbacks in the same operation auto-return `id_ignore` without re-prompting.
/// Self-only callbacks (`others.is_empty()`), `quiet` calls, `IDRETRY`, and `IDCANCEL` never
/// set the latch so a later non-self prompt or retry still reaches the user.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FilesInUseLatch {
    ignored: bool,
}

impl FilesInUseLatch {
    pub const fn new() -> Self {
        Self { ignored: false }
    }

    pub fn handle(
        &mut self,
        quiet: bool,
        others: &[String],
        id_ignore: i32,
        prompt: impl FnOnce(&[String]) -> i32,
    ) -> i32 {
        if quiet || others.is_empty() {
            return id_ignore;
        }
        if self.ignored {
            return id_ignore;
        }
        let resp = prompt(others);
        if resp == id_ignore {
            self.ignored = true;
        }
        resp
    }
}

fn basename(s: &str) -> &str {
    s.rsplit(['\\', '/']).next().unwrap_or(s)
}

fn sanitize_display_name(s: &str) -> String {
    let base = if s.contains('\\') || s.contains('/') { basename(s) } else { s };
    let cleaned: String = base.chars().filter(|c| !c.is_control()).take(80).collect();
    cleaned.trim().to_owned()
}

/// R2-safe error display strings: ONLY fixed Chinese text and numeric Win32/MSI error codes (S6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorDisplay {
    pub heading: &'static str,
    pub summary: &'static str,
    pub detail_code_only: String,
}

/// Win32 / Windows Installer error codes with dedicated user-facing Chinese guidance.
pub const ERROR_SUCCESS_CODE: u32 = 0;
pub const ERROR_CANCELLED_CODE: u32 = 1223;
pub const ERROR_INSTALL_USEREXIT_CODE: u32 = 1602;
pub const ERROR_INSTALL_FAILURE_CODE: u32 = 1603;
pub const ERROR_UNKNOWN_PRODUCT_CODE: u32 = 1605;
pub const ERROR_INSTALL_SOURCE_ABSENT_CODE: u32 = 1612;
pub const ERROR_INSTALL_ALREADY_RUNNING_CODE: u32 = 1618;
pub const ERROR_PRODUCT_VERSION_CODE: u32 = 1638;
pub const ERROR_SUCCESS_REBOOT_REQUIRED_CODE: u32 = 3010;

/// Internal error codes for setup-side failures (distinct from Win32/MSI codes).
pub const ERR_EXTRACT_RESOURCE_MISSING: u32 = 0xE001;
pub const ERR_EXTRACT_TEMP_FAILED: u32 = 0xE002;
pub const ERR_EXTRACT_HASH_MISMATCH: u32 = 0xE003;
pub const ERR_MSI_DLL_UNAVAILABLE: u32 = 0xE004;
pub const ERR_PRODUCT_CODE_INVALID: u32 = 0xE005;

/// Returns `true` for MSI return codes representing a successful completion (`0` or `3010`).
pub const fn is_msi_success(code: u32) -> bool {
    code == ERROR_SUCCESS_CODE || code == ERROR_SUCCESS_REBOOT_REQUIRED_CODE
}

/// Formats an R2-safe error display strictly from `op` and numeric `code` (zero paths, zero usernames, zero MSI dumps).
pub fn format_error(op: OperationKind, code: u32) -> ErrorDisplay {
    let summary = match code {
        ERROR_CANCELLED_CODE => "已取消使用者帳戶控制（UAC）授權，沒有變更任何檔案。",
        ERROR_INSTALL_USEREXIT_CODE => "操作已取消，系統已自動還原先前的狀態。",
        ERROR_UNKNOWN_PRODUCT_CODE => "這台電腦目前沒有安裝善解輸入法。",
        ERROR_INSTALL_SOURCE_ABSENT_CODE => "找不到安裝來源檔，請重新執行善解輸入法安裝程式進行修復。",
        ERROR_INSTALL_ALREADY_RUNNING_CODE => "目前已有另一個安裝程式正在執行，請稍候完成後再試一次。",
        ERROR_PRODUCT_VERSION_CODE => "這台電腦已經安裝了相同或較新版本的善解輸入法。",
        ERROR_INSTALL_FAILURE_CODE => "安裝過程發生錯誤，系統已自動還原先前的狀態。",
        ERR_EXTRACT_RESOURCE_MISSING => "安裝程式內部封裝資料遺失或損毀，請重新下載安裝程式。",
        ERR_EXTRACT_TEMP_FAILED => "無法建立受保護的暫存安裝目錄，請確認磁碟空間與權限。",
        ERR_EXTRACT_HASH_MISMATCH => "內嵌安裝封裝完整性驗證失敗，已中止安裝。請重新下載安裝程式。",
        ERR_MSI_DLL_UNAVAILABLE => "無法載入系統 Windows Installer 元件（msi.dll）。",
        ERR_PRODUCT_CODE_INVALID => "無法驗證已安裝之產品識別碼。",
        _ => "執行過程發生未預期的錯誤，系統未完成本次操作。",
    };
    let detail_code_only = format!(
        "操作：{}\r\n錯誤代碼：{} (0x{:08X})\r\n說明：{}",
        op.label(),
        code,
        code,
        summary
    );
    ErrorDisplay {
        heading: op.error_heading(),
        summary,
        detail_code_only,
    }
}

/// Which page is showing, without any Win32 or payload types, so the page-to-label and keyboard rules
/// below are testable on every host (`ui::Page::kind` maps the real page onto this).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    WelcomeInstall,
    WelcomeUpgrade,
    WelcomeMaintain,
    NewerInstalled,
    NotInstalled,
    UninstallConfirm,
    Progress(OperationKind),
    Finish(OperationKind),
    Error(OperationKind),
}

/// A control by role; `ui.rs` maps each role to its control id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Primary,
    Secondary,
    Tertiary,
    Disclosure,
    CopyError,
    KeepSettings,
    KeepMemory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscAction {
    Click(Role),
    CloseWindow,
    Nothing,
}

impl PageKind {
    /// Middle label of the step indicator; the operation actually being done (aligned with the page headings).
    pub const fn step_label(self) -> &'static str {
        match self {
            Self::WelcomeInstall | Self::NewerInstalled => OperationKind::Install.step_label(),
            Self::WelcomeUpgrade => OperationKind::Upgrade.step_label(),
            Self::WelcomeMaintain | Self::NotInstalled => "管理",
            Self::UninstallConfirm => OperationKind::Uninstall.step_label(),
            Self::Progress(op) | Self::Finish(op) | Self::Error(op) => op.step_label(),
        }
    }

    /// Where keyboard focus lands on a page change. Windows wizard convention is the default (primary) button.
    /// The uninstall confirmation instead starts on the first checkbox: the destructive action is then not the
    /// first thing a keyboard user lands on, and the choices above it are read first. The progress page has no
    /// control to focus.
    pub const fn initial_focus(self) -> Option<Role> {
        match self {
            Self::UninstallConfirm => Some(Role::KeepSettings),
            Self::Progress(_) => None,
            _ => Some(Role::Primary),
        }
    }

    /// Esc: the page's cancel (or back) button; a single-button page (finish / close) presses that one button
    /// (its primary); the progress page takes the close path (which asks for confirmation mid-operation).
    pub const fn esc_action(self) -> EscAction {
        match self {
            Self::WelcomeInstall | Self::WelcomeUpgrade | Self::UninstallConfirm => EscAction::Click(Role::Secondary),
            Self::WelcomeMaintain => EscAction::Click(Role::Tertiary),
            Self::Progress(_) => EscAction::CloseWindow,
            Self::NewerInstalled | Self::NotInstalled | Self::Finish(_) | Self::Error(_) => EscAction::Click(Role::Primary),
        }
    }

    /// Enter: a focused push button presses itself; anywhere else (checkbox, nothing) presses the primary button.
    pub const fn enter_target(self, focused: Option<Role>) -> Option<Role> {
        match (self, focused) {
            (Self::Progress(_), _) => None,
            (_, Some(r @ (Role::Primary | Role::Secondary | Role::Tertiary | Role::Disclosure | Role::CopyError))) => Some(r),
            _ => Some(Role::Primary),
        }
    }
}

/// Which control gets keyboard focus when the main window becomes active again (after being switched away from,
/// or after a modal `MessageBoxW` it owns closes). Same rule as a dialog: the control that had focus when the window
/// was deactivated, if it still exists and is visible and enabled; otherwise the page's initial focus. Generic over
/// the control identity so `ui.rs` can use control ids (the error-code box has no `Role`).
pub fn activation_focus<T>(saved: Option<T>, saved_usable: bool, initial: Option<T>) -> Option<T> {
    match saved {
        Some(s) if saved_usable => Some(s),
        _ => initial,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_to_step_label() {
        use OperationKind::*;
        for (k, want) in [
            (PageKind::UninstallConfirm, "解除安裝"),
            (PageKind::WelcomeMaintain, "管理"),
            (PageKind::NotInstalled, "管理"),
            (PageKind::WelcomeUpgrade, "更新"),
            (PageKind::WelcomeInstall, "安裝"),
            (PageKind::NewerInstalled, "安裝"),
            (PageKind::Progress(Uninstall), "解除安裝"),
            (PageKind::Finish(Uninstall), "解除安裝"),
            (PageKind::Error(Uninstall), "解除安裝"),
            (PageKind::Progress(Repair), "修復"),
            (PageKind::Finish(Repair), "修復"),
            (PageKind::Error(Install), "安裝"),
            (PageKind::Progress(Upgrade), "更新"),
        ] {
            assert_eq!(k.step_label(), want, "{k:?}");
        }
    }

    #[test]
    fn initial_focus_per_page() {
        assert_eq!(PageKind::UninstallConfirm.initial_focus(), Some(Role::KeepSettings));
        assert_eq!(PageKind::Progress(OperationKind::Install).initial_focus(), None);
        assert_eq!(PageKind::WelcomeInstall.initial_focus(), Some(Role::Primary));
        assert_eq!(PageKind::Finish(OperationKind::Repair).initial_focus(), Some(Role::Primary));
    }

    #[test]
    fn esc_and_enter_rules() {
        assert_eq!(PageKind::WelcomeInstall.esc_action(), EscAction::Click(Role::Secondary));
        assert_eq!(PageKind::WelcomeMaintain.esc_action(), EscAction::Click(Role::Tertiary));
        assert_eq!(PageKind::UninstallConfirm.esc_action(), EscAction::Click(Role::Secondary));
        assert_eq!(PageKind::Progress(OperationKind::Install).esc_action(), EscAction::CloseWindow);
        assert_eq!(PageKind::Finish(OperationKind::Install).esc_action(), EscAction::Click(Role::Primary));
        let u = PageKind::UninstallConfirm;
        assert_eq!(u.enter_target(Some(Role::KeepMemory)), Some(Role::Primary));
        assert_eq!(u.enter_target(Some(Role::Secondary)), Some(Role::Secondary));
        assert_eq!(u.enter_target(None), Some(Role::Primary));
        assert_eq!(PageKind::WelcomeInstall.enter_target(Some(Role::Disclosure)), Some(Role::Disclosure));
        assert_eq!(PageKind::Progress(OperationKind::Repair).enter_target(None), None);
    }

    #[test]
    fn esc_per_page_is_pinned_individually() {
        use OperationKind::*;
        // Pages with a cancel / back button: Esc presses it, never the primary (action) button.
        assert_eq!(PageKind::WelcomeInstall.esc_action(), EscAction::Click(Role::Secondary));
        assert_eq!(PageKind::WelcomeUpgrade.esc_action(), EscAction::Click(Role::Secondary));
        assert_ne!(PageKind::WelcomeUpgrade.esc_action(), EscAction::Click(Role::Primary));
        assert_eq!(PageKind::WelcomeMaintain.esc_action(), EscAction::Click(Role::Tertiary));
        assert_eq!(PageKind::UninstallConfirm.esc_action(), EscAction::Click(Role::Secondary));
        // Single-button pages: Esc presses that one button (close / finish).
        assert_eq!(PageKind::NewerInstalled.esc_action(), EscAction::Click(Role::Primary));
        assert_eq!(PageKind::NotInstalled.esc_action(), EscAction::Click(Role::Primary));
        for op in [Install, Upgrade, Repair, Uninstall] {
            assert_eq!(PageKind::Finish(op).esc_action(), EscAction::Click(Role::Primary), "{op:?}");
            assert_eq!(PageKind::Error(op).esc_action(), EscAction::Click(Role::Primary), "{op:?}");
            assert_eq!(PageKind::Progress(op).esc_action(), EscAction::CloseWindow, "{op:?}");
        }
    }

    #[test]
    fn activation_restores_saved_focus_only_when_usable() {
        // Saved control still there: back to it, not to the page default.
        assert_eq!(activation_focus(Some(107), true, Some(106)), Some(107));
        // Saved control destroyed / hidden / disabled: page default.
        assert_eq!(activation_focus(Some(107), false, Some(106)), Some(106));
        // Nothing saved (first activation, focus was outside our controls): page default.
        assert_eq!(activation_focus(None, false, Some(101)), Some(101));
        // Progress page has no default: nothing to focus.
        assert_eq!(activation_focus::<usize>(None, false, None), None);
        assert_eq!(activation_focus(Some(1), false, None), None);
    }

    #[test]
    fn step_label_per_operation() {
        assert_eq!(OperationKind::Install.step_label(), "安裝");
        assert_eq!(OperationKind::Upgrade.step_label(), "更新");
        assert_eq!(OperationKind::Repair.step_label(), "修復");
        assert_eq!(OperationKind::Uninstall.step_label(), "解除安裝");
    }

    #[test]
    fn progress_handles_msi_null_integer_zero_total_negative_and_overflow() {
        let mut p = ProgressState::new();
        assert_eq!(p.percent(), None);

        // MSI_NULL_INTEGER everywhere must not panic.
        p.on_progress_record(MSI_NULL_INTEGER, MSI_NULL_INTEGER, MSI_NULL_INTEGER, MSI_NULL_INTEGER);
        p.on_progress_record(0, MSI_NULL_INTEGER, MSI_NULL_INTEGER, MSI_NULL_INTEGER);
        assert_eq!(p.percent(), None);
        p.on_progress_record(2, MSI_NULL_INTEGER, 0, 0);
        p.on_progress_record(3, MSI_NULL_INTEGER, 0, 0);
        assert_eq!(p.percent(), None);

        // Zero total and negative ticks must not divide by zero or panic.
        p.on_progress_record(0, 0, 0, 0);
        p.on_progress_record(2, -50, 0, 0);
        p.on_progress_record(2, 100, 0, 0);
        assert_eq!(p.percent(), None);

        // Normal forward progress + overflow saturation.
        p.on_progress_record(0, 1000, 0, 0);
        assert_eq!(p.percent(), Some(0));
        assert!(!p.is_rollback());
        p.on_progress_record(2, 250, 0, 0);
        assert_eq!(p.percent(), Some(25));
        p.on_progress_record(1, 50, 1, 0);
        p.on_action_data();
        assert_eq!(p.percent(), Some(30));
        p.on_action_start();
        p.on_action_data();
        assert_eq!(p.percent(), Some(30));
        p.on_progress_record(2, i32::MAX, 0, 0);
        assert_eq!(p.percent(), Some(100));

        // Extend total beyond i32::MAX safely.
        p.on_progress_record(3, i32::MAX, 0, 0);
        assert!(p.percent().unwrap() <= 100);

        // Rollback direction (f3 == 1).
        p.on_progress_record(0, 100, 1, 0);
        assert!(p.is_rollback());
        assert_eq!(p.percent(), Some(100));
        p.on_progress_record(2, 40, 0, 0);
        assert_eq!(p.percent(), Some(60));
        p.on_progress_record(2, 999, 0, 0);
        assert_eq!(p.percent(), Some(0));
    }

    #[test]
    fn files_in_use_filters_self_and_sanitizes_other_apps() {
        // Self-only entries yield empty list -> silent IDIGNORE.
        let only_self = vec![
            ("4321".to_owned(), "管理善解輸入法".to_owned()),
            (r"C:\Apps\Shanjie\SHANJIE-MAINTAIN.EXE".to_owned(), "善解".to_owned()),
            ("9999".to_owned(), "管理善解輸入法".to_owned()),
        ];
        assert!(filter_files_in_use(&only_self, 4321, "shanjie-maintain.exe", "管理善解輸入法", &[]).is_empty());

        // Mixed self + Notepad yields only Notepad, with paths stripped.
        let mixed = vec![
            ("4321".to_owned(), "管理善解輸入法".to_owned()),
            ("8888".to_owned(), "未命名 - 記事本".to_owned()),
            (r"C:\Apps\Demo\editor.exe".to_owned(), "".to_owned()),
        ];
        let got = filter_files_in_use(&mixed, 4321, "shanjie-maintain.exe", "管理善解輸入法", &[]);
        assert_eq!(got, vec!["未命名 - 記事本".to_owned(), "editor.exe".to_owned()]);
    }

    #[test]
    fn files_in_use_latch_suppresses_second_prompt_only_after_explicit_ignore() {
        const IDIGNORE: i32 = 5;
        const IDRETRY: i32 = 4;
        const IDCANCEL: i32 = 2;
        let apps = vec!["未命名 - 記事本".to_owned()];

        // Self-only (empty) returns IDIGNORE without latching; next non-empty still prompts once.
        let mut latch = FilesInUseLatch::new();
        let mut calls = 0u32;
        assert_eq!(latch.handle(false, &[], IDIGNORE, |_| { calls += 1; IDIGNORE }), IDIGNORE);
        assert_eq!(calls, 0);
        // Retry does not latch.
        assert_eq!(latch.handle(false, &apps, IDIGNORE, |_| { calls += 1; IDRETRY }), IDRETRY);
        assert_eq!(calls, 1);
        // Cancel does not latch.
        assert_eq!(latch.handle(false, &apps, IDIGNORE, |_| { calls += 1; IDCANCEL }), IDCANCEL);
        assert_eq!(calls, 2);
        // Explicit Ignore latches: subsequent callback auto-returns IDIGNORE with 0 extra prompts.
        assert_eq!(latch.handle(false, &apps, IDIGNORE, |_| { calls += 1; IDIGNORE }), IDIGNORE);
        assert_eq!(calls, 3);
        assert_eq!(latch.handle(false, &apps, IDIGNORE, |_| { calls += 1; IDCANCEL }), IDIGNORE);
        assert_eq!(calls, 3);

        // Quiet mode never calls prompt and never latches.
        let mut quiet_latch = FilesInUseLatch::new();
        let mut qcalls = 0u32;
        assert_eq!(quiet_latch.handle(true, &apps, IDIGNORE, |_| { qcalls += 1; IDCANCEL }), IDIGNORE);
        assert_eq!(qcalls, 0);
        assert_eq!(quiet_latch.handle(false, &apps, IDIGNORE, |_| { qcalls += 1; IDRETRY }), IDRETRY);
        assert_eq!(qcalls, 1);
    }

    #[test]
    fn error_formatting_is_r2_safe_and_handles_1612() {
        let e1612 = format_error(OperationKind::Repair, ERROR_INSTALL_SOURCE_ABSENT_CODE);
        assert_eq!(e1612.heading, "操作未完成");
        assert!(e1612.summary.contains("找不到安裝來源檔"));
        assert!(e1612.detail_code_only.contains("1612"));
        assert!(e1612.detail_code_only.contains("0x0000064C"));
        assert!(!e1612.detail_code_only.contains('\\'));
        assert!(!e1612.detail_code_only.contains(":/"));

        for code in [
            ERROR_CANCELLED_CODE,
            ERROR_INSTALL_USEREXIT_CODE,
            ERROR_INSTALL_FAILURE_CODE,
            ERROR_UNKNOWN_PRODUCT_CODE,
            ERROR_INSTALL_ALREADY_RUNNING_CODE,
            ERROR_PRODUCT_VERSION_CODE,
            ERR_EXTRACT_HASH_MISMATCH,
            99999,
        ] {
            let e = format_error(OperationKind::Install, code);
            assert!(e.detail_code_only.contains(&code.to_string()));
            assert!(!e.detail_code_only.contains('\\'), "must not contain Windows paths");
            assert!(!e.detail_code_only.contains('/'), "must not contain POSIX paths");
        }
    }

    #[test]
    fn finish_body_distinguishes_upgrade_and_repair_from_fresh_install() {
        let install = OperationKind::Install.finish_body();
        let upgrade = OperationKind::Upgrade.finish_body();
        let repair = OperationKind::Repair.finish_body();
        let uninstall = OperationKind::Uninstall.finish_body();

        assert!(install.contains("已經開著的程式切一次輸入法"));
        assert!(upgrade.contains("重新開啟") && upgrade.contains("登出再登入") && !upgrade.contains("已經開著的程式切一次輸入法"));
        assert!(repair.contains("重新開啟") && repair.contains("登出再登入") && !repair.contains("切一次輸入法"));
        assert!(uninstall.contains("重新開啟"));
    }

    #[test]
    fn files_in_use_never_prompts_for_our_own_processes() {
        // Issue #439: settings and host are ours; their entries must be dropped, not shown.
        let own = vec![
            (r"C:\Program Files\Shanjie\shanjie-settings.exe".to_owned(), "善解輸入法設定".to_owned()),
            ("1234".to_owned(), "SHANJIE-HOST.EXE".to_owned()),
        ];
        assert!(filter_files_in_use(&own, 4321, "shanjie-maintain.exe", "管理善解輸入法", &[]).is_empty());

        // A third-party app next to our own process still surfaces.
        let mixed = vec![
            (r"C:\Program Files\Shanjie\shanjie-settings.exe".to_owned(), "善解輸入法設定".to_owned()),
            ("8888".to_owned(), "未命名 - 記事本".to_owned()),
        ];
        assert_eq!(
            filter_files_in_use(&mixed, 4321, "shanjie-maintain.exe", "管理善解輸入法", &[]),
            vec!["未命名 - 記事本".to_owned()]
        );

        // PID-only records (the common MSI shape) are dropped through the enumerated own PIDs.
        let pid_only = vec![
            ("1234".to_owned(), "善解輸入法設定".to_owned()),
            ("5678".to_owned(), "未命名 - 記事本".to_owned()),
        ];
        assert_eq!(
            filter_files_in_use(&pid_only, 4321, "shanjie-maintain.exe", "管理善解輸入法", &[1234]),
            vec!["未命名 - 記事本".to_owned()]
        );

        // The built-in FilesInUse may report the bare process stem without `.exe`.
        let stem_only = vec![
            ("shanjie-settings".to_owned(), "善解輸入法設定".to_owned()),
            ("8888".to_owned(), "未命名 - 記事本".to_owned()),
        ];
        assert_eq!(
            filter_files_in_use(&stem_only, 4321, "shanjie-maintain.exe", "管理善解輸入法", &[]),
            vec!["未命名 - 記事本".to_owned()]
        );
    }

    #[test]
    fn finish_body_reboot_mentions_restart_for_every_operation() {
        for op in [
            OperationKind::Install,
            OperationKind::Upgrade,
            OperationKind::Repair,
            OperationKind::Uninstall,
        ] {
            let body = op.finish_body_reboot();
            assert!(body.contains("重新啟動"), "{op:?}: {body}");
            assert!(body.contains("而非「關機」後再開機"), "{op:?}: {body}");
        }
    }

    #[test]
    fn finish_body_reboot_keeps_install_and_upgrade_distinct() {
        let install = OperationKind::Install.finish_body_reboot();
        let upgrade = OperationKind::Upgrade.finish_body_reboot();

        assert!(install.contains("安裝已經完成"), "{install}");
        assert!(!install.contains("更新"), "fresh install must not say 更新: {install}");
        assert!(upgrade.contains("更新已經完成"), "{upgrade}");

        // Both keep the keyboard-list guidance that the finish page's language button explains.
        assert!(install.contains("新增鍵盤") && upgrade.contains("新增鍵盤"));
    }
}
