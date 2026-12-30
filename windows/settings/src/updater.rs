//! Signed update manifest verifier, hardened WinHTTP manifest & in-app signed installer downloader,
//! triple-gate Authenticode/SHA-256 verifier, WinRT Toast + COM `INotificationActivationCallback` activator,
//! and native `Shell_NotifyIconW` fallback notifier (WIN-W9, S8a-WIN-UPDATER `S8-SEC-01`..`S8-SEC-13`).
//!
//! Security invariants:
//! - Manifest (`windows-update.txt`) is pure ASCII <= 16 KiB, LF-only, ending with `ed25519=<88-char canonical Base64>\n`.
//! - Ed25519 signature over all raw bytes before the final `ed25519=` line is verified BEFORE parsing body fields.
//! - Body line 1 MUST be `format=shanjie-windows-update-v1` (domain separation from macOS Sparkle key reuse, W9-ED-05).
//! - Feed URL and Ed25519 public key are compile-time constants (overridable ONLY at compile time when the non-shipping
//!   `update-test` feature is enabled, which also exports `SjMarkUpdateTest` forbidden by `check-msi.ps1`).
//! - NEVER stores any URL in HKCU; browser fallback opens only the hardcoded release-tag URL template
//!   `https://github.com/Nanako0129/BopoMola/releases/tag/v{M}.{m}.{p}`, and in-app download uses only the hardcoded
//!   GitHub release asset URL template with per-hop allowlisted HTTPS:443 redirects (`<= 3` hops, 4096-byte `Location` cap).
//! - Triple-gate verification before launch:
//!   - Gate 1 (unconditional, even under `update-test`): streaming + locked-file SHA-256 (`ct_eq_32`) matches signed manifest.
//!   - Gate 2: `WinVerifyTrust` on the locked handle (rewound via `SetFilePointerEx(0)`), `WTD_REVOKE_WHOLECHAIN` +
//!     `WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4`, RAII `WTD_STATEACTION_CLOSE`.
//!   - Gate 3: leaf cert DER SHA-256 in `ALLOWED_SIGNER_CERT_SHA256` (`ct_eq_32`) + mandatory Code Signing EKU `1.3.6.1.5.5.7.3.3`.
//! - Launch `asInvoker` `setup.exe` via `CreateProcessW` (pinned `final_dos_path`, clean `CreateEnvironmentBlock(hToken, false)`,
//!   `bInheritHandles = false`, System32 CWD), NOT `ShellExecuteExW`, then release `locked_handle` immediately (`S8-SEC-01`, `S8-SEC-12`).

use crate::ed25519;
use shanjie_win_proto::settings::UPDATE_CHECK_INTERVAL_DEFAULT_SECS;
use shanjie_win_proto::sha256;
use shanjie_win_proto::winres::parse_version;

/// Production signed manifest URL (compile-time constant; never read from HKCU or runtime env).
pub const PROD_FEED_URL: &str = "https://raw.githubusercontent.com/Nanako0129/BopoMola/main/windows-update.txt";
/// Production Ed25519 public key (shared with macOS `SUPublicEDKey`; domain-separated via `format=shanjie-windows-update-v1`).
pub const PROD_PUBKEY_B64: &str = "cM3S7qQf78Hi2yH5gwD+nZm5T/6Vw05tD9ZWET3Rcew=";
/// Hardcoded official release download page URL prefix (browser fallback).
pub const DOWNLOAD_URL_PREFIX: &str = "https://github.com/Nanako0129/BopoMola/releases/tag/v";
/// Hardcoded official GitHub Release asset download URL prefix (in-app updater).
pub const INSTALLER_DOWNLOAD_PREFIX: &str = "https://github.com/Nanako0129/BopoMola/releases/download/v";
/// Hard upper bound on `windows-update.txt` response size (bytes).
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
/// Hard upper bound on downloaded installer size (`256 MiB`, `S8-SEC-06`).
pub const MAX_INSTALLER_BYTES: u64 = 268_435_456;
/// Hard upper bound on a redirect `Location` header (`4096` bytes, `S8-SEC-06`).
pub const MAX_LOCATION_BYTES: usize = 4096;
/// Maximum HTTP redirect hops allowed when downloading the installer (`S8-SEC-06`).
pub const MAX_REDIRECT_HOPS: usize = 3;
/// Total wall-clock deadline for an installer download (`600` seconds, `S8-SEC-06`).
pub const DOWNLOAD_DEADLINE_SECS: u64 = 600;
/// Anti-spam cooldown for repeating a notification for the same version (`24` hours, `S8-SEC-08`).
pub const NOTIFY_COOLDOWN_SECS: u64 = 86_400;
/// Required domain-separation first line of `windows-update.txt` (W9-ED-05).
pub const EXPECTED_FORMAT_LINE: &str = "format=shanjie-windows-update-v1";

/// Verified public Authenticode leaf code-signing certificate SHA-256 allowlist (`S8-SEC-05`).
/// Subject: `C=TW, L=New Taipei City, O=Open Source Developer, CN=Open Source Developer Tsung-Han Tsai`
/// Issuer:  `C=PL, O=Asseco Data Systems S.A., CN=Certum Code Signing 2021 CA`
/// EKU:     Code Signing (`1.3.6.1.5.5.7.3.3`)
/// SHA-256: `3b52bb5bc1643076f8e7ea4fe2db3a5b0aeb43ebb028fdb590decf2f9626bb95`
pub const ALLOWED_SIGNER_CERT_SHA256: &[[u8; 32]] = &[[
    0x3b, 0x52, 0xbb, 0x5b, 0xc1, 0x64, 0x30, 0x76, 0xf8, 0xe7, 0xea, 0x4f, 0xe2, 0xdb, 0x3a, 0x5b,
    0x0a, 0xeb, 0x43, 0xeb, 0xb0, 0x28, 0xfd, 0xb5, 0x90, 0xde, 0xcf, 0x2f, 0x96, 0x26, 0xbb, 0x95,
]];

/// WinHTTP TLS 1.2 and TLS 1.3 protocol flag constants (duplicated for portable unit tests).
pub const PROTO_TLS1_2: u32 = 0x0000_0800; // WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2
pub const PROTO_TLS1_3: u32 = 0x0000_2000; // WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3
pub const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;

/// Active feed URL for this build (`update-test` compile-time override only when that non-shipping feature is enabled).
pub fn feed_url() -> &'static str {
    #[cfg(feature = "update-test")]
    {
        if let Some(u) = option_env!("SHANJIE_TEST_UPDATE_URL") {
            if !u.is_empty() {
                return u;
            }
        }
    }
    PROD_FEED_URL
}

/// Active Ed25519 public key Base64 for this build (`update-test` compile-time override only when enabled).
pub fn pubkey_b64() -> &'static str {
    #[cfg(feature = "update-test")]
    {
        if let Some(k) = option_env!("SHANJIE_TEST_UPDATE_PUBKEY") {
            if !k.is_empty() {
                return k;
            }
        }
    }
    PROD_PUBKEY_B64
}

/// Compile-time-only test override for Gate 2/3 Authenticode verification (`S8-SEC-11`).
/// Gate 1 (Ed25519 manifest + streaming/locked SHA-256 `ct_eq_32`) remains unconditionally mandatory.
/// NEVER reads any runtime environment variable.
pub const fn allow_unsigned_installer_for_test() -> bool {
    #[cfg(feature = "update-test")]
    {
        match option_env!("SHANJIE_TEST_UPDATE_ALLOW_UNSIGNED") {
            Some(s) => matches!(s.as_bytes(), b"1"),
            None => false,
        }
    }
    #[cfg(not(feature = "update-test"))]
    {
        false
    }
}

/// Compile-time target architecture for selecting the matching installer asset and manifest digest (`S8-SEC-10`).
#[cfg(target_arch = "x86_64")]
pub const fn current_arch() -> WinArch {
    WinArch::X64
}
#[cfg(target_arch = "aarch64")]
pub const fn current_arch() -> WinArch {
    WinArch::Arm64
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("shanjie-settings updater supports only x86_64 and aarch64 targets");

/// Constructs the official release-tag browser fallback URL strictly from validated numeric `(major, minor, patch)` (W9-02).
pub fn download_url_for(ver: (u16, u16, u16)) -> String {
    format!("{DOWNLOAD_URL_PREFIX}{}.{}.{}", ver.0, ver.1, ver.2)
}

/// Constructs the official GitHub Release `setup.exe` download URL strictly from `(arch, version)` (`S8-SEC-06`).
pub fn installer_download_url_for(arch: WinArch, ver: (u16, u16, u16)) -> String {
    let asset = release_asset_name(arch, WinInstallerKind::SetupExe, ver);
    format!("{INSTALLER_DOWNLOAD_PREFIX}{}.{}.{}/{asset}", ver.0, ver.1, ver.2)
}

/// Selects the expected SHA-256 hex digest from a verified manifest for `arch`.
pub fn expected_sha256_for_arch(manifest: &UpdateManifest, arch: WinArch) -> Option<&str> {
    match arch {
        WinArch::X64 => Some(manifest.sha256_x64.as_str()),
        WinArch::Arm64 => manifest.sha256_arm64.as_deref(),
    }
}

/// Decodes a 64-character lowercase hex digest into 32 raw bytes.
pub fn decode_lower_hex_32(hex: &str) -> Option<[u8; 32]> {
    if !is_lower_hex64(hex) {
        return None;
    }
    let b = hex.as_bytes();
    let mut out = [0u8; 32];
    let nibble = |c: u8| -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => unreachable!(),
        }
    };
    for i in 0..32 {
        out[i] = (nibble(b[i * 2]) << 4) | nibble(b[i * 2 + 1]);
    }
    Some(out)
}

/// Constant-time Gate 3 check: verifies that a DER-encoded leaf certificate's SHA-256 digest is in `ALLOWED_SIGNER_CERT_SHA256` (`S8-SEC-05`).
pub fn is_allowed_signer_cert_der(cert_der: &[u8]) -> bool {
    if cert_der.is_empty() {
        return false;
    }
    let got = sha256::digest(cert_der);
    ALLOWED_SIGNER_CERT_SHA256.iter().any(|allowed| sha256::ct_eq_32(&got, allowed))
}

/// Parses a `Content-Length` header string strictly as `u64` in `1..=MAX_INSTALLER_BYTES` (`S8-SEC-06`).
/// Avoids 32-bit `WINHTTP_QUERY_FLAG_NUMBER` truncation on `>= 4 GiB` values.
pub fn parse_content_length_u64(raw: &str) -> Option<u64> {
    let trimmed = raw.trim_matches(|c| c == ' ' || c == '\t');
    if trimmed.is_empty() || trimmed.len() > 20 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if trimmed.len() > 1 && trimmed.starts_with('0') {
        return None;
    }
    let n: u64 = trimmed.parse().ok()?;
    (n > 0 && n <= MAX_INSTALLER_BYTES).then_some(n)
}

/// Closed host allowlist for installer redirect targets (`S8-SEC-06`).
pub fn is_allowed_download_host(host_lower: &str) -> bool {
    matches!(
        host_lower,
        "github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "github-releases.githubusercontent.com"
    )
}

/// Strictly validates and normalizes a redirect `Location` URL for in-app installer download (`S8-SEC-06`):
/// - `<= 4096` bytes, pure printable ASCII `0x21..=0x7E`
/// - `https://` scheme only, explicit `/` path, zero `#` fragment, zero `@` userinfo, zero `\`
/// - port MUST be `443` (implicit or explicit `:443`)
/// - no trailing dot, no leading dot, no consecutive dots, no IPv6 brackets
/// - lowercased host MUST be in `is_allowed_download_host`
pub fn normalize_redirect_url(location: &str) -> Option<ParsedHttpsUrl> {
    if location.is_empty() || location.len() > MAX_LOCATION_BYTES || !location.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return None;
    }
    let rest = location.strip_prefix("https://")?;
    if rest.contains('#') || rest.contains('\\') {
        return None;
    }
    let idx = rest.find('/')?;
    let authority = &rest[..idx];
    let path = &rest[idx..];
    if authority.is_empty() || authority.contains('@') || authority.contains('?') || authority.contains('[') || authority.contains(']') || !path.starts_with('/') {
        return None;
    }
    let (raw_host, port) = if let Some((h, ps)) = authority.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return None;
        }
        let p = parse_port(ps)?;
        if p != 443 {
            return None;
        }
        (h, p)
    } else {
        (authority, 443u16)
    };
    if raw_host.is_empty() || raw_host.starts_with('.') || raw_host.ends_with('.') || raw_host.contains("..") {
        return None;
    }
    let host_lower = raw_host.to_ascii_lowercase();
    if !is_allowed_download_host(&host_lower) {
        return None;
    }
    Some(ParsedHttpsUrl {
        host: host_lower,
        port,
        path: path.to_owned(),
    })
}

/// Converts a `GetFinalPathNameByHandleW` DOS path (`\\?\X:\...`) to `X:\...`, rejecting UNC,
/// volume GUIDs, device paths, relative paths, and embedded NULs (`S8-SEC-04`).
pub fn local_drive_path(final_path: &str) -> Option<String> {
    let rest = final_path.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' || rest.contains('\0') {
        return None;
    }
    Some(rest.trim_end_matches('\\').to_owned())
}

/// Non-blocking 24-hour per-version notification anti-spam predicate (`S8-SEC-08`):
/// suppresses ONLY when `last_version == Some(ver) && now_unix >= last_at_unix && (now_unix - last_at_unix) < 86_400`.
/// A future `last_at_unix` (clock jump or tampered QWORD) NEVER blocks notifications.
pub const fn should_notify_update(
    ver: (u16, u16, u16),
    last_version: Option<(u16, u16, u16)>,
    last_at_unix: u64,
    now_unix: u64,
) -> bool {
    match last_version {
        Some(prev) if prev.0 == ver.0 && prev.1 == ver.1 && prev.2 == ver.2 => {
            if now_unix >= last_at_unix && (now_unix - last_at_unix) < NOTIFY_COOLDOWN_SECS {
                return false;
            }
            true
        }
        _ => true,
    }
}

/// Builds the static WinRT Toast XML for `ver` interpolating ONLY numeric `(major, minor, patch)` (`S8-SEC-07`).
pub fn toast_xml_for(ver: (u16, u16, u16)) -> String {
    format!(
        r#"<toast launch="action=update"><visual><binding template="ToastGeneric"><text>善解輸入法有新版本</text><text>已推出善解輸入法 {}.{}.{}，按一下即可更新。</text></binding></visual><actions><action content="立即更新" arguments="action=update" activationType="foreground"/><action content="稍後" arguments="dismiss" activationType="system"/></actions><audio src="ms-winsoundevent:Notification.Default"/></toast>"#,
        ver.0, ver.1, ver.2
    )
}

/// Closed guard for COM `INotificationActivationCallback::Activate` (`S8-SEC-07`).
pub fn toast_activation_allowed(
    release_ids: bool,
    timing: bool,
    update_test: bool,
    aumid: &str,
    expected_aumid: &str,
    invoked_args: &str,
) -> bool {
    in_app_update_allowed(release_ids, timing, update_test) && aumid == expected_aumid && invoked_args == "action=update"
}

/// Build-profile gate for in-app update download/install (`S8-SEC-10`).
pub const fn in_app_update_allowed(release_ids: bool, timing: bool, update_test: bool) -> bool {
    (release_ids && !timing) || update_test
}

/// Static zh-TW R2 error enum for in-app update failures (never contains paths, URLs, or Win32 codes; `S8-SEC-10`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InAppUpdateError {
    NotAllowed,
    ManifestFailed,
    NoUpdateAvailable,
    MissingArchDigest,
    DownloadFailed,
    StagingFailed,
    HashMismatch,
    SignatureInvalid,
    LaunchFailed,
}

impl InAppUpdateError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::NotAllowed => "目前的版本或執行環境不支援程式內更新，請改用瀏覽器下載。",
            Self::ManifestFailed => "無法驗證更新資訊，請稍後再試或改用瀏覽器下載。",
            Self::NoUpdateAvailable => "目前已是最新版本，無須更新。",
            Self::MissingArchDigest => "更新資訊缺少此架構的驗證碼，請改用瀏覽器下載。",
            Self::DownloadFailed => "下載安裝程式失敗，請檢查網路連線或改用瀏覽器下載。",
            Self::StagingFailed => "無法建立安全暫存檔案，請改用瀏覽器下載。",
            Self::HashMismatch => "安裝程式完整性驗證失敗，已中止更新。請稍後再試或改用瀏覽器下載。",
            Self::SignatureInvalid => "安裝程式數位簽章驗證失敗，已中止更新。請改用瀏覽器下載。",
            Self::LaunchFailed => "無法啟動安裝程式，請改用瀏覽器下載。",
        }
    }
}

/// Phase of the single mutex-guarded in-app update state machine (`S8-SEC-10`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InAppUpdatePhase {
    Idle,
    Checking,
    Downloading,
    Verifying,
    Launching,
    Launched,
    Cancelled,
    Error,
}

impl InAppUpdatePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Launching => "launching",
            Self::Launched => "launched",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::Checking | Self::Downloading | Self::Verifying | Self::Launching)
    }
}

/// Snapshot returned by `poll_in_app_update()` and serialized by `ffi.rs`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InAppUpdateSnapshot {
    pub phase: InAppUpdatePhase,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub version: Option<(u16, u16, u16)>,
    pub error: Option<InAppUpdateError>,
}

impl Default for InAppUpdateSnapshot {
    fn default() -> Self {
        Self {
            phase: InAppUpdatePhase::Idle,
            bytes_done: 0,
            bytes_total: 0,
            version: None,
            error: None,
        }
    }
}

/// Target CPU architecture for canonical Windows GitHub Release installer assets.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WinArch {
    X64,
    Arm64,
}

#[allow(dead_code)]
impl WinArch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        }
    }
}

/// Canonical Windows GitHub Release installer package kind.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WinInstallerKind {
    Msi,
    SetupExe,
}

/// Canonical GitHub Release asset filename for a Windows installer (zero spaces; matches `.github/workflows/release.yml`).
#[allow(dead_code)]
pub fn release_asset_name(arch: WinArch, kind: WinInstallerKind, ver: (u16, u16, u16)) -> String {
    let arch_s = arch.as_str();
    match kind {
        WinInstallerKind::Msi => format!("bopomola-{}.{}.{}-{arch_s}.msi", ver.0, ver.1, ver.2),
        WinInstallerKind::SetupExe => format!("bopomola-{}.{}.{}-{arch_s}-setup.exe", ver.0, ver.1, ver.2),
    }
}

/// Canonical `.sha256` sidecar filename for a Windows GitHub Release installer asset.
#[allow(dead_code)]
pub fn release_checksum_asset_name(arch: WinArch, kind: WinInstallerKind, ver: (u16, u16, u16)) -> String {
    format!("{}.sha256", release_asset_name(arch, kind, ver))
}

/// Errors returned when parsing a `shasum -a 256` release `.sha256` sidecar file.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sha256FileError {
    InvalidAscii,
    MissingTrailingNewline,
    MultipleLines,
    InvalidFormat,
    InvalidDigest,
    FilenameMismatch,
}

/// Strictly parses a `shasum -a 256` release sidecar (`<64-char lowercase hex>  <expected_filename>\n`).
///
/// Rejects UTF-8 BOM or any non-ASCII byte, CR/CRLF, missing trailing LF, extra lines, single-space
/// or binary-mode separators, uppercase hex, wrong digest length, and filename mismatches.
#[allow(dead_code)]
pub fn parse_sha256_file(raw: &[u8], expected_filename: &str) -> Result<String, Sha256FileError> {
    if expected_filename.is_empty() || !expected_filename.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(Sha256FileError::FilenameMismatch);
    }
    if !raw.iter().all(|&b| b == b'\n' || (0x20..=0x7E).contains(&b)) {
        return Err(Sha256FileError::InvalidAscii);
    }
    let Some(line_bytes) = raw.strip_suffix(b"\n") else {
        return Err(Sha256FileError::MissingTrailingNewline);
    };
    if line_bytes.contains(&b'\n') {
        return Err(Sha256FileError::MultipleLines);
    }
    let line = std::str::from_utf8(line_bytes).map_err(|_| Sha256FileError::InvalidAscii)?;
    let (digest, filename) = line.split_once("  ").ok_or(Sha256FileError::InvalidFormat)?;
    if !is_lower_hex64(digest) {
        return Err(Sha256FileError::InvalidDigest);
    }
    if filename != expected_filename {
        return Err(Sha256FileError::FilenameMismatch);
    }
    Ok(digest.to_owned())
}

/// Persisted status code stored in `HKCU\<IDS.settings_key>\Update\UpdateStatus`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum UpdateStatus {
    Never = 0,
    UpToDate = 1,
    Available = 2,
    Error = 3,
}

impl UpdateStatus {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::UpToDate,
            2 => Self::Available,
            3 => Self::Error,
            _ => Self::Never,
        }
    }
}

/// Verified update state read from / written to `HKCU\<IDS.settings_key>\Update` (never contains a URL).
#[derive(Clone, PartialEq, Eq)]
pub struct UpdateState {
    pub auto_check: bool,
    pub notify: bool,
    pub check_interval_secs: u32,
    pub last_check_unix: u64,
    pub last_notified_version: Option<(u16, u16, u16)>,
    pub last_notified_unix: u64,
    pub status: UpdateStatus,
    pub available_version: Option<(u16, u16, u16)>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            auto_check: true,
            notify: true,
            check_interval_secs: UPDATE_CHECK_INTERVAL_DEFAULT_SECS,
            last_check_unix: 0,
            last_notified_version: None,
            last_notified_unix: 0,
            status: UpdateStatus::Never,
            available_version: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UpdateManifest {
    pub version: (u16, u16, u16),
    pub sha256_x64: String,
    pub sha256_arm64: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ManifestError {
    SizeOutOfRange,
    InvalidAscii,
    MissingTrailingNewline,
    MissingSignatureLine,
    InvalidSignatureEncoding,
    InvalidPublicKeyEncoding,
    BadSignature,
    MissingFormatHeader,
    InvalidLine,
    DuplicateKey,
    UnknownKey,
    InvalidVersion,
    InvalidSha256,
    MissingRequiredField,
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strict canonical Base64 decoder for exact byte length `N` (W9-ED-04).
///
/// Rejects whitespace, non-standard alphabets, wrong length, wrong padding count, misplaced `=`,
/// and any non-zero trailing padding bits.
pub fn decode_base64_exact<const N: usize>(s: &str) -> Option<[u8; N]> {
    let expected_len = N.div_ceil(3) * 4;
    let bytes = s.as_bytes();
    if bytes.len() != expected_len {
        return None;
    }
    let rem = N % 3;
    let pad = (3 - rem) % 3;
    if pad == 1 && bytes[expected_len - 1] != b'=' {
        return None;
    }
    if pad == 2 && (bytes[expected_len - 2] != b'=' || bytes[expected_len - 1] != b'=') {
        return None;
    }
    let mut out = [0u8; N];
    let mut oi = 0usize;
    let groups = expected_len / 4;
    for g in 0..groups {
        let base = g * 4;
        let last_group = g + 1 == groups;
        if last_group && pad == 1 {
            let v0 = b64_val(bytes[base])?;
            let v1 = b64_val(bytes[base + 1])?;
            let v2 = b64_val(bytes[base + 2])?;
            // Last 2 bits of v2 MUST be zero (canonical encoding).
            if (v2 & 0x03) != 0 {
                return None;
            }
            out[oi] = (v0 << 2) | (v1 >> 4);
            out[oi + 1] = (v1 << 4) | (v2 >> 2);
            oi += 2;
        } else if last_group && pad == 2 {
            let v0 = b64_val(bytes[base])?;
            let v1 = b64_val(bytes[base + 1])?;
            // Last 4 bits of v1 MUST be zero (canonical encoding).
            if (v1 & 0x0F) != 0 {
                return None;
            }
            out[oi] = (v0 << 2) | (v1 >> 4);
            oi += 1;
        } else {
            let v0 = b64_val(bytes[base])?;
            let v1 = b64_val(bytes[base + 1])?;
            let v2 = b64_val(bytes[base + 2])?;
            let v3 = b64_val(bytes[base + 3])?;
            out[oi] = (v0 << 2) | (v1 >> 4);
            out[oi + 1] = (v1 << 4) | (v2 >> 2);
            out[oi + 2] = (v2 << 6) | v3;
            oi += 3;
        }
    }
    if oi != N {
        return None;
    }
    Some(out)
}

fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Strictly verifies and parses `windows-update.txt` (W9-01, W9-ED-04, W9-ED-05).
///
/// The Ed25519 signature over the exact raw bytes before the final `ed25519=` line is verified
/// BEFORE any body field is parsed.
pub fn parse_and_verify_manifest(raw: &[u8], pubkey_b64: &str) -> Result<UpdateManifest, ManifestError> {
    if raw.is_empty() || raw.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::SizeOutOfRange);
    }
    // Pure printable ASCII + LF only (rejects \r, \0, \t, C0/C1 controls, and all non-ASCII bytes).
    if !raw.iter().all(|&b| b == b'\n' || (0x20..=0x7E).contains(&b)) {
        return Err(ManifestError::InvalidAscii);
    }
    if *raw.last().unwrap() != b'\n' {
        return Err(ManifestError::MissingTrailingNewline);
    }

    let without_final_nl = &raw[..raw.len() - 1];
    let last_nl = without_final_nl.iter().rposition(|&b| b == b'\n').ok_or(ManifestError::MissingSignatureLine)?;
    let signed_bytes = &raw[..=last_nl];
    let sig_line = std::str::from_utf8(&without_final_nl[last_nl + 1..]).map_err(|_| ManifestError::InvalidAscii)?;
    let sig_b64 = sig_line.strip_prefix("ed25519=").ok_or(ManifestError::MissingSignatureLine)?;
    let sig: [u8; 64] = decode_base64_exact(sig_b64).ok_or(ManifestError::InvalidSignatureEncoding)?;
    let pk: [u8; 32] = decode_base64_exact(pubkey_b64).ok_or(ManifestError::InvalidPublicKeyEncoding)?;

    // Verify cryptographic signature BEFORE parsing any body field.
    if !ed25519::verify(&pk, signed_bytes, &sig) {
        return Err(ManifestError::BadSignature);
    }

    // Safe: `signed_bytes` was already validated as pure ASCII ending in '\n'.
    let body = std::str::from_utf8(&signed_bytes[..signed_bytes.len() - 1]).map_err(|_| ManifestError::InvalidAscii)?;
    let mut lines = body.split('\n');
    let first = lines.next().ok_or(ManifestError::MissingFormatHeader)?;
    if first != EXPECTED_FORMAT_LINE {
        return Err(ManifestError::MissingFormatHeader);
    }

    let mut version: Option<(u16, u16, u16)> = None;
    let mut sha256_x64: Option<String> = None;
    let mut sha256_arm64: Option<String> = None;

    for line in lines {
        if line.is_empty() || line.bytes().any(|b| b == b' ') {
            return Err(ManifestError::InvalidLine);
        }
        let (key, val) = line.split_once('=').ok_or(ManifestError::InvalidLine)?;
        if key.is_empty() || val.is_empty() {
            return Err(ManifestError::InvalidLine);
        }
        match key {
            "version" => {
                if version.is_some() {
                    return Err(ManifestError::DuplicateKey);
                }
                version = Some(parse_version(val).map_err(|_| ManifestError::InvalidVersion)?);
            }
            "sha256_x64" => {
                if sha256_x64.is_some() {
                    return Err(ManifestError::DuplicateKey);
                }
                if !is_lower_hex64(val) {
                    return Err(ManifestError::InvalidSha256);
                }
                sha256_x64 = Some(val.to_owned());
            }
            "sha256_arm64" => {
                if sha256_arm64.is_some() {
                    return Err(ManifestError::DuplicateKey);
                }
                if !is_lower_hex64(val) {
                    return Err(ManifestError::InvalidSha256);
                }
                sha256_arm64 = Some(val.to_owned());
            }
            "format" | "ed25519" => return Err(ManifestError::DuplicateKey),
            _ => return Err(ManifestError::UnknownKey),
        }
    }

    Ok(UpdateManifest {
        version: version.ok_or(ManifestError::MissingRequiredField)?,
        sha256_x64: sha256_x64.ok_or(ManifestError::MissingRequiredField)?,
        sha256_arm64,
    })
}

/// Parsed strictly-HTTPS URL components for WinHTTP.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ParsedHttpsUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// A port as it is normally written: one to five ASCII digits, no leading zero (and so no `0`), at most 65535. `u16::from_str` alone also takes `+443`.
fn parse_port(s: &str) -> Option<u16> {
    if !(1..=5).contains(&s.len()) || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Parses an HTTPS URL strictly: rejects non-HTTPS, userinfo (`@`), fragments (`#`), whitespace/controls,
/// empty host, and ports not written as plain numbers from 1 to 65535.
pub fn parse_https_url(url: &str) -> Option<ParsedHttpsUrl> {
    if url.len() > 2048 || !url.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    if rest.contains('#') {
        return None;
    }
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => return None, // Require explicit path starting with '/'
    };
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') || !path.starts_with('/') {
        return None;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        // IPv6 literal, e.g. [::1]:8443
        let close = after_open.find(']')?;
        let h = &after_open[..close];
        if h.is_empty() {
            return None;
        }
        let tail = &after_open[close + 1..];
        let p = if tail.is_empty() {
            443u16
        } else {
            parse_port(tail.strip_prefix(':')?)?
        };
        (h.to_owned(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return None;
        }
        (h.to_owned(), parse_port(ps)?)
    } else {
        (authority.to_owned(), 443u16)
    };
    if host.is_empty() || host.contains('?') {
        return None;
    }
    Some(ParsedHttpsUrl {
        host,
        port,
        path: path.to_owned(),
    })
}

/// Applies WinHTTP TLS protocol policy: attempts TLS 1.2 + TLS 1.3 first, and on Win10 22H2 (build 19045)
/// `ERROR_INVALID_PARAMETER` explicitly falls back to TLS 1.2 ONLY (never TLS 1.0/1.1, W9-03).
pub fn choose_tls_protocol<F>(mut set_proto: F) -> Result<u32, u32>
where
    F: FnMut(u32) -> Result<(), u32>,
{
    let both = PROTO_TLS1_2 | PROTO_TLS1_3;
    match set_proto(both) {
        Ok(()) => Ok(both),
        Err(code) if code == WIN32_ERROR_INVALID_PARAMETER => {
            set_proto(PROTO_TLS1_2)?;
            Ok(PROTO_TLS1_2)
        }
        Err(code) => Err(code),
    }
}

/// One background check, in this order: the switch, the connection, the anti-spam gate, the notification,
/// and recording the posted notification strictly on actual posting (`S8-SEC-08`).
fn background_check(
    auto_check: bool,
    now_unix: u64,
    check: impl FnOnce() -> UpdateState,
    notify: impl FnOnce((u16, u16, u16)) -> bool,
    record_notified: impl FnOnce((u16, u16, u16), u64),
) {
    if !auto_check {
        return;
    }
    let st = check();
    if st.auto_check && st.notify && st.status == UpdateStatus::Available {
        if let Some(ver) = st.available_version {
            if should_notify_update(ver, st.last_notified_version, st.last_notified_unix, now_unix) && notify(ver) {
                record_notified(ver, now_unix);
            }
        }
    }
}

/// Validates that a version tuple represents a strictly newer version than `current`.
pub fn is_newer(candidate: (u16, u16, u16), current: (u16, u16, u16)) -> bool {
    candidate > current
}

/// Authoritative S5 gate for `shanjie-settings.exe --open-update` (WIN-W12 S5):
/// permits opening ONLY when `release_ids && !timing`, `state.status == UpdateStatus::Available`,
/// and `state.available_version` is strictly newer than `current`.
pub fn validated_open_update_version(release_ids: bool, timing: bool, current: (u16, u16, u16), state: &UpdateState) -> Option<(u16, u16, u16)> {
    if !release_ids || timing || state.status != UpdateStatus::Available {
        return None;
    }
    let avail = state.available_version?;
    is_newer(avail, current).then_some(avail)
}

/// Formats fixed local zh-TW notification strings interpolating ONLY numeric `(major, minor, patch)` (W9-05).
pub fn notification_text(ver: (u16, u16, u16)) -> (&'static str, String) {
    (
        "善解輸入法有新版本",
        format!("已推出善解輸入法 {}.{}.{}，按一下前往下載頁面。", ver.0, ver.1, ver.2),
    )
}

/// Accepts ONLY HTTP 200 OK; any 3xx redirect (e.g. 302) or 4xx/5xx fails without reading a body (W9-03).
pub fn validate_http_status(status: u32) -> Result<(), u32> {
    if status == 200 {
        Ok(())
    } else {
        Err(status)
    }
}

/// Streams chunked/arbitrary response bytes with a hard `MAX_MANIFEST_BYTES` (16 KiB) cap and total deadline (W9-03).
pub fn read_bounded_body<F>(deadline: std::time::Instant, mut next_chunk: F) -> Result<Vec<u8>, u32>
where
    F: FnMut(&mut [u8]) -> Result<usize, u32>,
{
    let mut body = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if std::time::Instant::now() > deadline {
            return Err(12002); // ERROR_WINHTTP_TIMEOUT
        }
        let remaining = MAX_MANIFEST_BYTES.saturating_sub(body.len());
        let cap = buf.len().min(remaining + 1);
        let got = next_chunk(&mut buf[..cap])?;
        if got == 0 {
            break;
        }
        if body.len().saturating_add(got) > MAX_MANIFEST_BYTES {
            return Err(WIN32_ERROR_INVALID_PARAMETER);
        }
        body.extend_from_slice(&buf[..got]);
    }
    Ok(body)
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use crate::clear_offline::{self, handle_file_info, handle_owner_sid, local_app_data, mark_delete, CallerSids, OwnedHandle, OwnedSd};
    use crate::guard;
    use crate::helpers;
    use crate::pipeio;
    use crate::reg;
    use crate::token;
    use shanjie_win_proto::ids::IDS;
    use shanjie_win_proto::sha256::Sha256;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, Once, OnceLock};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use windows::core::{w, BOOL, GUID, HSTRING, PCWSTR, PWSTR};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, CLASS_E_NOAGGREGATION, ERROR_ALREADY_EXISTS, ERROR_SHARING_VIOLATION, E_FAIL, E_POINTER, GENERIC_READ, GENERIC_WRITE, HANDLE, HINSTANCE, HWND,
        INVALID_HANDLE_VALUE, LPARAM, LRESULT, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM,
    };
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
        WINHTTP_ENABLE_SSL_REVOCATION, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_ENABLE_FEATURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    };
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, CertGetEnhancedKeyUsage, BCRYPT_USE_SYSTEM_PREFERRED_RNG, CTL_USAGE};
    use windows::Win32::Security::WinTrust::{
        WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
        WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
        WTD_UICONTEXT_EXECUTE, WTD_UI_NONE,
    };
    use windows::Win32::Security::{
        SetKernelObjectSecurity, DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, FindClose, FindFirstFileW, FindNextFileW, FlushFileBuffers, GetFinalPathNameByHandleW, ReadFile, SetFilePointerEx, WriteFile,
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN, FILE_GENERIC_READ, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_NONE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_DOS, WIN32_FIND_DATAW, WRITE_DAC, WRITE_OWNER,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoUninitialize, IClassFactory, IClassFactory_Impl, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, REGCLS_MULTIPLEUSE,
    };
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, OpenProcessToken, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::Notifications::{INotificationActivationCallback, INotificationActivationCallback_Impl, NOTIFICATION_USER_INPUT_DATA};
    use windows::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK,
        NOTIFYICONDATAW, NOTIFYICONDATAW_0, NOTIFYICON_VERSION_4,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, LoadIconW, PostQuitMessage, RegisterClassExW, SetTimer, TranslateMessage, IDI_INFORMATION,
        MSG, SW_SHOWNORMAL, WM_APP, WM_LBUTTONUP, WM_NCDESTROY, WM_TIMER, WNDCLASSEXW, WS_POPUP,
    };
    use windows_core::{implement, Error, IUnknown, Interface, Ref};

    const TOTAL_HTTP_BUDGET: Duration = Duration::from_secs(25);
    const NOTIFY_TIMEOUT_MS: u32 = 25_000;
    const NOTIFY_CALLBACK_MSG: u32 = WM_APP + 1;
    const NOTIFY_TIMER_ID: usize = 1;
    const NOTIFY_ICON_ID: u32 = 1;
    const STAGING_SUBDIR: &str = "UpdateStaging";
    const LABEL_SDDL: &str = "S:(ML;;NRNW;;;ME)";
    const TOAST_ACTIVATOR_WAIT_MS: u64 = 15_000;
    const TOAST_ACTIVATOR_DRAIN_MS: u64 = 1_500;
    const CANCEL_JOIN_WAIT_MS: u64 = 250;

    struct WinHttpHandle(*mut c_void);

    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle returned by WinHTTP API, closed once.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn win32_err(e: &windows::core::Error) -> u32 {
        let hr = e.code().0 as u32;
        if (hr & 0xFFFF_0000) == 0x8007_0000 {
            hr & 0xFFFF
        } else {
            // SAFETY: fallback to thread last error.
            unsafe { GetLastError().0 }
        }
    }

    fn set_option_u32(handle: *mut c_void, opt: u32, val: u32) -> Result<(), u32> {
        let bytes = val.to_ne_bytes();
        // SAFETY: live WinHTTP handle and 4-byte DWORD slice.
        unsafe { WinHttpSetOption(Some(handle.cast_const()), opt, Some(&bytes)) }.map_err(|e| win32_err(&e))
    }

    /// Hardened WinHTTP GET returning raw body bytes up to `MAX_MANIFEST_BYTES` (W9-03).
    pub fn fetch_https_manifest(url: &str) -> Result<Vec<u8>, u32> {
        fetch_https_manifest_with_timeouts(url, 5000, 5000, 5000, 10_000, TOTAL_HTTP_BUDGET)
    }

    pub(crate) fn fetch_https_manifest_with_timeouts(
        url: &str,
        resolve_ms: i32,
        connect_ms: i32,
        send_ms: i32,
        receive_ms: i32,
        total_budget: Duration,
    ) -> Result<Vec<u8>, u32> {
        let parsed = parse_https_url(url).ok_or(WIN32_ERROR_INVALID_PARAMETER)?;
        let deadline = Instant::now() + total_budget;

        // SAFETY: static agent string, AUTOMATIC_PROXY, no proxy bypass, synchronous mode.
        let session = unsafe { WinHttpOpen(w!("Shanjie-Updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0) };
        if session.is_null() {
            return Err(unsafe { GetLastError().0 });
        }
        let session = WinHttpHandle(session);

        // Hard timeouts: resolve 5s, connect 5s, send 5s, receive 10s (overridable in tests).
        // SAFETY: live session handle.
        unsafe { WinHttpSetTimeouts(session.0, resolve_ms, connect_ms, send_ms, receive_ms) }.map_err(|e| win32_err(&e))?;

        // TLS 1.2 + TLS 1.3, with explicit Win10 22H2 ERROR_INVALID_PARAMETER fallback to TLS 1.2 only.
        choose_tls_protocol(|flags| set_option_u32(session.0, WINHTTP_OPTION_SECURE_PROTOCOLS, flags))?;

        // Disable all redirects at session level.
        set_option_u32(session.0, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)?;

        let host_w = wide_nul(&parsed.host);
        // SAFETY: live session handle and NUL-terminated host string.
        let connect = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), parsed.port, 0) };
        if connect.is_null() {
            return Err(unsafe { GetLastError().0 });
        }
        let connect = WinHttpHandle(connect);

        let path_w = wide_nul(&parsed.path);
        // SAFETY: live connect handle, GET method, WINHTTP_FLAG_SECURE (TLS mandatory, zero IGNORE flags).
        let req = unsafe { WinHttpOpenRequest(connect.0, w!("GET"), PCWSTR(path_w.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE) };
        if req.is_null() {
            return Err(unsafe { GetLastError().0 });
        }
        let req = WinHttpHandle(req);

        // Request-level hardening (W9-03): revocation on, redirects off, cookies off, autologon high, ZERO SECURITY_FLAG_IGNORE_*.
        set_option_u32(req.0, WINHTTP_OPTION_ENABLE_FEATURE, WINHTTP_ENABLE_SSL_REVOCATION)?;
        set_option_u32(req.0, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)?;
        set_option_u32(req.0, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS)?;
        set_option_u32(req.0, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH)?;

        // SAFETY: live request handle; no extra headers or request body.
        unsafe { WinHttpSendRequest(req.0, None, None, 0, 0, 0) }.map_err(|e| win32_err(&e))?;
        // SAFETY: live request handle after successful SendRequest.
        unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }.map_err(|e| win32_err(&e))?;

        // Only HTTP 200 OK is accepted; any 3xx/4xx/5xx fails without reading body.
        let mut status: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        let mut idx: u32 = 0;
        // SAFETY: `status` is 4 bytes matching `WINHTTP_QUERY_FLAG_NUMBER`.
        unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status as *mut u32).cast()),
                &mut status_len,
                &mut idx,
            )
        }
        .map_err(|e| win32_err(&e))?;
        validate_http_status(status)?;

        // Fast-reject declared Content-Length > MAX_MANIFEST_BYTES.
        let mut clen: u32 = 0;
        let mut clen_sz: u32 = std::mem::size_of::<u32>() as u32;
        let mut cidx: u32 = 0;
        // SAFETY: optional header query into 4-byte u32.
        if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut clen as *mut u32).cast()),
                &mut clen_sz,
                &mut cidx,
            )
        }
        .is_ok()
            && (clen as usize) > MAX_MANIFEST_BYTES
        {
            return Err(WIN32_ERROR_INVALID_PARAMETER);
        }

        read_bounded_body(deadline, |dst| {
            let mut avail: u32 = 0;
            // SAFETY: live request handle.
            unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) }.map_err(|e| win32_err(&e))?;
            if avail == 0 {
                return Ok(0);
            }
            let want = (avail as usize).min(dst.len()) as u32;
            let mut got: u32 = 0;
            // SAFETY: `dst` holds at least `want` bytes.
            unsafe { WinHttpReadData(req.0, dst.as_mut_ptr().cast(), want, &mut got) }.map_err(|e| win32_err(&e))?;
            Ok(got as usize)
        })
    }

    pub fn now_unix() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    /// Executes one signed update check, persists result to `HKCU\...\Update` (never storing a URL),
    /// and returns the resulting `UpdateState`.
    pub fn check_now() -> UpdateState {
        let mut st = reg::read_update_state();
        let current = shanjie_win_proto::APP_VERSION.tuple();
        let now = now_unix();
        st.last_check_unix = now;

        match fetch_https_manifest(feed_url()).ok().and_then(|raw| parse_and_verify_manifest(&raw, pubkey_b64()).ok()) {
            Some(manifest) => {
                if is_newer(manifest.version, current) {
                    st.status = UpdateStatus::Available;
                    st.available_version = Some(manifest.version);
                } else {
                    st.status = UpdateStatus::UpToDate;
                    st.available_version = None;
                }
            }
            None => {
                st.status = UpdateStatus::Error;
                st.available_version = None;
            }
        }
        let _ = reg::write_update_result(st.last_check_unix, st.status, st.available_version);
        st
    }

    /// Opens the official GitHub release page for `ver` in the user's browser (W9-02).
    pub(crate) fn open_download_page_checked(hwnd: Option<HWND>, ver: (u16, u16, u16)) -> bool {
        let url = download_url_for(ver);
        let url_w = wide_nul(&url);
        // SAFETY: hardcoded official HTTPS release-tag URL template with strictly numeric version components.
        let h = unsafe { ShellExecuteW(hwnd, w!("open"), PCWSTR(url_w.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
        (h.0 as isize) > 32
    }

    /// Opens the official GitHub release page for `ver` in the user's browser (W9-02).
    #[allow(dead_code)]
    pub fn open_download_page(hwnd: Option<HWND>, ver: (u16, u16, u16)) {
        let _ = open_download_page_checked(hwnd, ver);
    }

    /// Re-reads and re-validates `HKCU\<IDS.settings_key>\Update` (anti-link) and launches Settings into
    /// the in-app updater (`--update-now`) when every S5 precondition holds; falls back to browser download
    /// only if spawning Settings fails; otherwise does nothing (WIN-W12 S5, S8a-WIN-UPDATER).
    pub fn run_open_update() {
        let st = reg::read_update_state();
        if let Some(ver) = validated_open_update_version(cfg!(feature = "release-ids"), cfg!(feature = "timing"), shanjie_win_proto::APP_VERSION.tuple(), &st) {
            if !helpers::spawn_self_update_now() {
                open_download_page(None, ver);
            }
        }
    }

    // ---- 3-layer pinned staging, hardened per-hop WinHTTP download, triple-gate verify & CreateProcessW launch (S8-SEC-01..06, S8-SEC-10..13) ----

    fn sddl_to_sd(sddl: &str) -> Option<OwnedSd> {
        let w = wide_nul(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: NUL-terminated SDDL; returned descriptor freed by `OwnedSd`.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.ok()?;
        (!sd.0.is_null()).then_some(OwnedSd(sd))
    }

    fn final_dos_path(h: HANDLE) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: live file/dir handle and bounded buffer.
            let n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0)) } as usize;
            if n == 0 || n > 32_768 {
                return None;
            }
            if n < buf.len() {
                let raw = String::from_utf16(&buf[..n]).ok()?;
                return local_drive_path(&raw);
            }
            buf.resize(n + 1, 0);
        }
    }

    fn dir_handle_ok(h: HANDLE, sids: Option<&CallerSids>) -> bool {
        let Some(info) = handle_file_info(h) else {
            return false;
        };
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
            && (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
            && sids.is_none_or(|s| handle_owner_sid(h).as_deref().is_some_and(|o| s.owns(o)))
    }

    type FileId = (u32, u32, u32);

    fn file_id(info: &BY_HANDLE_FILE_INFORMATION) -> FileId {
        (info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow)
    }

    pub(super) struct PinnedStaging {
        _l1: OwnedHandle,
        _l2: OwnedHandle,
        _l3: OwnedHandle,
        dir: PathBuf,
        pub(super) dir_final_dos: String,
        sids: CallerSids,
        user_sid_str: String,
    }

    /// 3-layer pinned staging directory (`S8-SEC-04`):
    /// Layer 1: `<LocalAppData>` (real local drive directory, no reparse point)
    /// Layer 2: `<LocalAppData>\<timing_dir>` (pinned without `FILE_SHARE_DELETE`, protected DACL, caller-owned)
    /// Layer 3: `<Layer 2>\UpdateStaging` (pinned without `FILE_SHARE_DELETE`, protected DACL + `S:(ML;;NRNW;;;ME)`, caller-owned)
    pub(super) fn pin_staging_under(base_dir: &Path, timing_dir_name: &str) -> Result<PinnedStaging, InAppUpdateError> {
        if timing_dir_name.is_empty() || timing_dir_name.contains(['\\', '/', ':']) || timing_dir_name == "." || timing_dir_name == ".." {
            return Err(InAppUpdateError::StagingFailed);
        }
        let sids = CallerSids::current().ok_or(InAppUpdateError::StagingFailed)?;
        let facts = token::process_facts().ok_or(InAppUpdateError::StagingFailed)?;
        let user_sid_str = token::sid_string(&facts.user).ok_or(InAppUpdateError::StagingFailed)?;
        if !user_sid_str.starts_with("S-1-") || !user_sid_str.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(InAppUpdateError::StagingFailed);
        }

        // Layer 1: pin <LocalAppData> with FILE_FLAG_OPEN_REPARSE_POINT and verify local drive final path.
        let l1_w = clear_offline::wide_nul(base_dir).ok_or(InAppUpdateError::StagingFailed)?;
        // SAFETY: NUL-terminated path; handle closed by `OwnedHandle`.
        let l1 = unsafe {
            CreateFileW(
                PCWSTR(l1_w.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map(OwnedHandle)
        .map_err(|_| InAppUpdateError::StagingFailed)?;
        if !dir_handle_ok(l1.0, None) {
            return Err(InAppUpdateError::StagingFailed);
        }
        let l1_dos = final_dos_path(l1.0).ok_or(InAppUpdateError::StagingFailed)?;

        let dir_sd = sddl_to_sd(&format!("D:P(A;OICI;FA;;;{user_sid_str})(A;OICI;FA;;;SY)S:(ML;;NRNW;;;ME)")).ok_or(InAppUpdateError::StagingFailed)?;
        let label_sd = sddl_to_sd(LABEL_SDDL).ok_or(InAppUpdateError::StagingFailed)?;
        let dir_sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: dir_sd.0 .0,
            bInheritHandle: false.into(),
        };

        // Layer 2: <LocalAppData>\<timing_dir>, pinned WITHOUT FILE_SHARE_DELETE.
        let l2_expected = format!("{l1_dos}\\{timing_dir_name}");
        let l2_path = PathBuf::from(&l2_expected);
        let l2_w = clear_offline::wide_nul(&l2_path).ok_or(InAppUpdateError::StagingFailed)?;
        // SAFETY: NUL-terminated path and live SECURITY_ATTRIBUTES.
        if let Err(e) = unsafe { CreateDirectoryW(PCWSTR(l2_w.as_ptr()), Some(&dir_sa)) } {
            if pipeio::win32(&e) != ERROR_ALREADY_EXISTS.0 {
                return Err(InAppUpdateError::StagingFailed);
            }
        }
        // SAFETY: pinned directory open without FILE_SHARE_DELETE.
        let l2 = unsafe {
            CreateFileW(
                PCWSTR(l2_w.as_ptr()),
                FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map(OwnedHandle)
        .map_err(|_| InAppUpdateError::StagingFailed)?;
        if !dir_handle_ok(l2.0, Some(&sids)) {
            return Err(InAppUpdateError::StagingFailed);
        }
        let l2_dos = final_dos_path(l2.0).ok_or(InAppUpdateError::StagingFailed)?;
        if !l2_dos.eq_ignore_ascii_case(&l2_expected) {
            return Err(InAppUpdateError::StagingFailed);
        }

        // Layer 3: <Layer 2>\UpdateStaging, pinned WITHOUT FILE_SHARE_DELETE + protected DACL + Medium label.
        let l3_expected = format!("{l2_dos}\\{STAGING_SUBDIR}");
        let l3_path = PathBuf::from(&l3_expected);
        let l3_w = clear_offline::wide_nul(&l3_path).ok_or(InAppUpdateError::StagingFailed)?;
        // SAFETY: NUL-terminated path and live SECURITY_ATTRIBUTES.
        if let Err(e) = unsafe { CreateDirectoryW(PCWSTR(l3_w.as_ptr()), Some(&dir_sa)) } {
            if pipeio::win32(&e) != ERROR_ALREADY_EXISTS.0 {
                return Err(InAppUpdateError::StagingFailed);
            }
        }
        // SAFETY: pinned directory open without FILE_SHARE_DELETE, with WRITE_DAC + WRITE_OWNER to enforce
        // protected DACL (`D:P(...)`) and Medium label even if `UpdateStaging` already existed.
        let l3 = unsafe {
            CreateFileW(
                PCWSTR(l3_w.as_ptr()),
                FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map(OwnedHandle)
        .map_err(|_| InAppUpdateError::StagingFailed)?;
        if !dir_handle_ok(l3.0, Some(&sids)) {
            return Err(InAppUpdateError::StagingFailed);
        }
        let l3_dos = final_dos_path(l3.0).ok_or(InAppUpdateError::StagingFailed)?;
        if !l3_dos.eq_ignore_ascii_case(&l3_expected) {
            return Err(InAppUpdateError::StagingFailed);
        }
        // SAFETY: `l3` has WRITE_DAC + WRITE_OWNER and is verified non-reparse caller-owned; `dir_sd` (with `SE_DACL_PROTECTED`
        // from `D:P(...)`) and `label_sd` are live.
        unsafe { SetKernelObjectSecurity(l3.0, DACL_SECURITY_INFORMATION, dir_sd.0) }.map_err(|_| InAppUpdateError::StagingFailed)?;
        unsafe { SetKernelObjectSecurity(l3.0, LABEL_SECURITY_INFORMATION, label_sd.0) }.map_err(|_| InAppUpdateError::StagingFailed)?;

        Ok(PinnedStaging {
            _l1: l1,
            _l2: l2,
            _l3: l3,
            dir: PathBuf::from(&l3_dos),
            dir_final_dos: l3_dos,
            sids,
            user_sid_str,
        })
    }

    struct FindHandle(HANDLE);
    impl Drop for FindHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: handle returned by `FindFirstFileW`.
                unsafe {
                    let _ = FindClose(self.0);
                }
            }
        }
    }

    /// Best-effort handle-based `mark_delete` sweep of stale `bopomola-*.exe` files inside the pinned staging dir (`S8-SEC-04`).
    fn sweep_stale_staged_files(staging: &PinnedStaging) {
        let pattern = wide_nul(&format!("{}\\bopomola-*.exe", staging.dir_final_dos));
        let mut fd = WIN32_FIND_DATAW::default();
        // SAFETY: NUL-terminated pattern inside verified pinned directory.
        let Ok(fh) = (unsafe { FindFirstFileW(PCWSTR(pattern.as_ptr()), &mut fd) }) else {
            return;
        };
        let _fg = FindHandle(fh);
        for _ in 0..256 {
            let nul = fd.cFileName.iter().position(|&u| u == 0).unwrap_or(fd.cFileName.len());
            if let Ok(name) = String::from_utf16(&fd.cFileName[..nul]) {
                if name.starts_with("bopomola-") && name.ends_with(".exe") && !name.contains(['\\', '/', ':']) {
                    let candidate = staging.dir.join(&name);
                    if let Some(cw) = clear_offline::wide_nul(&candidate) {
                        // SAFETY: open without following reparse points and exclusive share; delete ONLY via handle if verified.
                        if let Ok(h) = unsafe {
                            CreateFileW(
                                PCWSTR(cw.as_ptr()),
                                DELETE.0 | FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0,
                                FILE_SHARE_NONE,
                                None,
                                OPEN_EXISTING,
                                FILE_FLAG_OPEN_REPARSE_POINT,
                                None,
                            )
                        } {
                            let h = OwnedHandle(h);
                            if let Some(info) = handle_file_info(h.0) {
                                let is_regular = (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0)) == 0
                                    && info.nNumberOfLinks == 1
                                    && handle_owner_sid(h.0).as_deref().is_some_and(|o| staging.sids.owns(o));
                                if is_regular {
                                    let _ = mark_delete(h.0);
                                }
                            }
                        }
                    }
                }
            }
            // SAFETY: live find handle.
            if unsafe { FindNextFileW(fh, &mut fd) }.is_err() {
                break;
            }
        }
    }

    /// RAII guard for a staged installer file handle: calls handle-based `mark_delete` on drop unless `keep_on_drop` is set.
    struct StagedFileGuard {
        handle: Option<OwnedHandle>,
        keep_on_drop: bool,
    }

    impl StagedFileGuard {
        fn new(h: OwnedHandle) -> Self {
            Self { handle: Some(h), keep_on_drop: false }
        }
        fn raw(&self) -> HANDLE {
            self.handle.as_ref().map_or(INVALID_HANDLE_VALUE, |h| h.0)
        }
        fn take_without_delete(&mut self) -> Option<OwnedHandle> {
            self.keep_on_drop = true;
            self.handle.take()
        }
    }

    impl Drop for StagedFileGuard {
        fn drop(&mut self) {
            if !self.keep_on_drop {
                if let Some(ref h) = self.handle {
                    let _ = mark_delete(h.0);
                }
            }
        }
    }

    fn create_staged_write_file(staging: &PinnedStaging, ver: (u16, u16, u16), arch: WinArch) -> Result<(StagedFileGuard, String), InAppUpdateError> {
        let mut nonce = [0u8; 16];
        // SAFETY: OS CSPRNG via `BCryptGenRandom` with `BCRYPT_USE_SYSTEM_PREFERRED_RNG` (`S8-SEC-04`).
        let status = unsafe { BCryptGenRandom(None, &mut nonce, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if !status.is_ok() {
            return Err(InAppUpdateError::StagingFailed);
        }
        let file_name = format!("bopomola-{}.{}.{}-{}-{}.exe", ver.0, ver.1, ver.2, arch.as_str(), sha256::to_hex(&nonce));
        let file_path = format!("{}\\{file_name}", staging.dir_final_dos);
        let file_w = wide_nul(&file_path);

        let file_sd = sddl_to_sd(&format!("D:P(A;;FA;;;{})(A;;FA;;;SY)S:(ML;;NRNW;;;ME)", staging.user_sid_str)).ok_or(InAppUpdateError::StagingFailed)?;
        let label_sd = sddl_to_sd(LABEL_SDDL).ok_or(InAppUpdateError::StagingFailed)?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: file_sd.0 .0,
            bInheritHandle: false.into(),
        };
        let access = GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0 | SYNCHRONIZE.0;
        // SAFETY: CREATE_NEW with FILE_SHARE_NONE and FILE_FLAG_OPEN_REPARSE_POINT inside pinned staging dir.
        let h = unsafe {
            CreateFileW(
                PCWSTR(file_w.as_ptr()),
                access,
                FILE_SHARE_NONE,
                Some(&sa),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map(OwnedHandle)
        .map_err(|_| InAppUpdateError::StagingFailed)?;
        let guard = StagedFileGuard::new(h);
        // SAFETY: `guard.raw()` has WRITE_OWNER; enforce Medium integrity label on handle.
        unsafe { SetKernelObjectSecurity(guard.raw(), LABEL_SECURITY_INFORMATION, label_sd.0) }.map_err(|_| InAppUpdateError::StagingFailed)?;
        let resolved = final_dos_path(guard.raw()).ok_or(InAppUpdateError::StagingFailed)?;
        if !resolved.eq_ignore_ascii_case(&file_path) {
            return Err(InAppUpdateError::StagingFailed);
        }
        Ok((guard, resolved))
    }

    fn write_all_handle(h: HANDLE, mut data: &[u8]) -> Result<(), InAppUpdateError> {
        while !data.is_empty() {
            let mut written = 0u32;
            // SAFETY: live write handle and readable slice.
            unsafe { WriteFile(h, Some(data), Some(&mut written), None) }.map_err(|_| InAppUpdateError::StagingFailed)?;
            if written == 0 {
                return Err(InAppUpdateError::StagingFailed);
            }
            data = &data[written as usize..];
        }
        Ok(())
    }

    fn query_header_string(req: *mut c_void, info_level: u32, max_chars: usize) -> Option<String> {
        let mut byte_len: u32 = ((max_chars + 1) * 2) as u32;
        let mut buf = vec![0u16; max_chars + 1];
        let mut idx: u32 = 0;
        // SAFETY: `buf` has `byte_len` bytes capacity; rejects headers exceeding `max_chars`.
        unsafe {
            WinHttpQueryHeaders(
                req,
                info_level,
                PCWSTR::null(),
                Some(buf.as_mut_ptr().cast()),
                &mut byte_len,
                &mut idx,
            )
        }
        .ok()?;
        if byte_len == 0 || (byte_len as usize) % 2 != 0 {
            return None;
        }
        let units = (byte_len as usize) / 2;
        let slice = buf.get(..units)?;
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        if trimmed.contains(&0) || trimmed.len() > max_chars {
            return None;
        }
        String::from_utf16(trimmed).ok()
    }

    enum DownloadErr {
        Cancelled,
        Error(InAppUpdateError),
    }

    /// Hardened per-hop WinHTTP downloader (`S8-SEC-06`):
    /// - Fresh hardened `WinHttpConnect` + `WinHttpOpenRequest` per hop (`<= 3` redirects)
    /// - Strict `normalize_redirect_url` (4096B cap, HTTPS:443, closed host allowlist)
    /// - String-parsed `u64` `Content-Length` (`0 < n <= 256 MiB`) + exact streamed byte parity
    /// - Shared 600s deadline, 64 KiB chunks polling `cancel` on every chunk, streaming SHA-256
    fn download_installer_to_handle(
        initial_url: &str,
        file_handle: HANDLE,
        cancel: &AtomicBool,
        on_progress: impl Fn(u64, u64),
    ) -> Result<(u64, [u8; 32]), DownloadErr> {
        let mut current = normalize_redirect_url(initial_url).ok_or(DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
        let deadline = Instant::now() + Duration::from_secs(DOWNLOAD_DEADLINE_SECS);

        // SAFETY: static agent string, AUTOMATIC_PROXY, synchronous mode.
        let session = unsafe { WinHttpOpen(w!("Shanjie-Updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0) };
        if session.is_null() {
            return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
        }
        let session = WinHttpHandle(session);
        // SAFETY: bounded per-operation timeouts (receive 5s so cancel responds promptly even on stalled links).
        unsafe { WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 5_000) }.map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
        choose_tls_protocol(|flags| set_option_u32(session.0, WINHTTP_OPTION_SECURE_PROTOCOLS, flags))
            .map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
        set_option_u32(session.0, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)
            .map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;

        for hop in 0..=MAX_REDIRECT_HOPS {
            if cancel.load(Ordering::Acquire) {
                return Err(DownloadErr::Cancelled);
            }
            if Instant::now() > deadline {
                return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
            }
            let host_w = wide_nul(&current.host);
            // SAFETY: fresh connect handle per hop.
            let connect = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), current.port, 0) };
            if connect.is_null() {
                return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
            }
            let connect = WinHttpHandle(connect);

            let path_w = wide_nul(&current.path);
            // SAFETY: fresh GET request with WINHTTP_FLAG_SECURE and zero SECURITY_FLAG_IGNORE_*.
            let req = unsafe { WinHttpOpenRequest(connect.0, w!("GET"), PCWSTR(path_w.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE) };
            if req.is_null() {
                return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
            }
            let req = WinHttpHandle(req);

            set_option_u32(req.0, WINHTTP_OPTION_ENABLE_FEATURE, WINHTTP_ENABLE_SSL_REVOCATION).map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
            set_option_u32(req.0, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER).map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
            set_option_u32(req.0, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS).map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
            set_option_u32(req.0, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH).map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;

            // SAFETY: live request handle.
            unsafe { WinHttpSendRequest(req.0, None, None, 0, 0, 0) }.map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
            // SAFETY: live request handle after SendRequest.
            unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }.map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;

            let mut status: u32 = 0;
            let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
            let mut idx: u32 = 0;
            // SAFETY: 4-byte status code query.
            unsafe {
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    PCWSTR::null(),
                    Some((&mut status as *mut u32).cast()),
                    &mut status_len,
                    &mut idx,
                )
            }
            .map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;

            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECT_HOPS {
                    return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
                }
                let loc = query_header_string(req.0, WINHTTP_QUERY_LOCATION, MAX_LOCATION_BYTES).ok_or(DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
                current = normalize_redirect_url(&loc).ok_or(DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
                continue;
            }
            if status != 200 {
                return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
            }

            let cl_raw = query_header_string(req.0, WINHTTP_QUERY_CONTENT_LENGTH, 32).ok_or(DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
            let content_len = parse_content_length_u64(&cl_raw).ok_or(DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
            on_progress(0, content_len);

            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 65_536];
            let mut downloaded: u64 = 0;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(DownloadErr::Cancelled);
                }
                if Instant::now() > deadline {
                    return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
                }
                let mut avail: u32 = 0;
                // SAFETY: live request handle.
                unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) }.map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
                if avail == 0 {
                    break;
                }
                let mut remaining_avail = avail as usize;
                while remaining_avail > 0 {
                    if cancel.load(Ordering::Acquire) {
                        return Err(DownloadErr::Cancelled);
                    }
                    if Instant::now() > deadline {
                        return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
                    }
                    let want = remaining_avail.min(buf.len()) as u32;
                    let mut got: u32 = 0;
                    // SAFETY: `buf` holds at least `want` bytes.
                    unsafe { WinHttpReadData(req.0, buf.as_mut_ptr().cast(), want, &mut got) }.map_err(|_| DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
                    if got == 0 {
                        break;
                    }
                    let chunk = &buf[..got as usize];
                    let next_total = downloaded.checked_add(got as u64).ok_or(DownloadErr::Error(InAppUpdateError::DownloadFailed))?;
                    if next_total > content_len || next_total > MAX_INSTALLER_BYTES {
                        return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
                    }
                    write_all_handle(file_handle, chunk).map_err(DownloadErr::Error)?;
                    hasher.update(chunk);
                    downloaded = next_total;
                    remaining_avail -= got as usize;
                    on_progress(downloaded, content_len);
                }
            }

            if downloaded != content_len {
                return Err(DownloadErr::Error(InAppUpdateError::DownloadFailed));
            }
            return Ok((downloaded, hasher.finalize()));
        }
        Err(DownloadErr::Error(InAppUpdateError::DownloadFailed))
    }

    fn open_locked_for_verify(file_dos_path: &str) -> Result<StagedFileGuard, InAppUpdateError> {
        let w = wide_nul(file_dos_path);
        for attempt in 0..40 {
            // SAFETY: open read-only + DELETE with FILE_SHARE_READ only (blocks concurrent writes/deletes/renames
            // while still permitting WinVerifyTrust and CreateProcessW to read/map the executable).
            match unsafe {
                CreateFileW(
                    PCWSTR(w.as_ptr()),
                    FILE_GENERIC_READ.0 | DELETE.0,
                    FILE_SHARE_READ,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN,
                    None,
                )
            } {
                Ok(h) => return Ok(StagedFileGuard::new(OwnedHandle(h))),
                Err(e) if pipeio::win32(&e) == ERROR_SHARING_VIOLATION.0 && attempt < 39 => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
        Err(InAppUpdateError::StagingFailed)
    }

    /// Re-verifies locked handle identity, single-link, ownership, final path, size, and full on-disk SHA-256 (Gate 1),
    /// then rewinds the file pointer to offset 0 via `SetFilePointerEx` (`S8-SEC-04`).
    pub(super) fn verify_locked_hash_and_rewind(
        h: HANDLE,
        written_id: FileId,
        expected_len: u64,
        expected_dos_path: &str,
        expected_sha256: &[u8; 32],
        sids: &CallerSids,
    ) -> Result<(), InAppUpdateError> {
        let info = handle_file_info(h).ok_or(InAppUpdateError::StagingFailed)?;
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        if (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0)) != 0
            || info.nNumberOfLinks != 1
            || file_id(&info) != written_id
            || size != expected_len
            || !handle_owner_sid(h).as_deref().is_some_and(|o| sids.owns(o))
            || !final_dos_path(h).as_deref().is_some_and(|p| p.eq_ignore_ascii_case(expected_dos_path))
        {
            return Err(InAppUpdateError::StagingFailed);
        }
        // SAFETY: rewind to beginning before reading full file.
        unsafe { SetFilePointerEx(h, 0, None, FILE_BEGIN) }.map_err(|_| InAppUpdateError::StagingFailed)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 262_144];
        let mut total: u64 = 0;
        loop {
            let mut got = 0u32;
            // SAFETY: live handle and mutable slice.
            unsafe { ReadFile(h, Some(&mut buf), Some(&mut got), None) }.map_err(|_| InAppUpdateError::StagingFailed)?;
            if got == 0 {
                break;
            }
            total = total.checked_add(got as u64).ok_or(InAppUpdateError::HashMismatch)?;
            hasher.update(&buf[..got as usize]);
        }
        if total != expected_len || !sha256::ct_eq_32(&hasher.finalize(), expected_sha256) {
            return Err(InAppUpdateError::HashMismatch);
        }
        // Mandatory rewind to offset 0 before passing `h` to `WinVerifyTrust` (`S8-SEC-04`).
        // SAFETY: live disk handle.
        unsafe { SetFilePointerEx(h, 0, None, FILE_BEGIN) }.map_err(|_| InAppUpdateError::StagingFailed)?;
        Ok(())
    }

    struct WinTrustStateGuard {
        wtd: WINTRUST_DATA,
        action: GUID,
    }

    impl Drop for WinTrustStateGuard {
        fn drop(&mut self) {
            self.wtd.dwStateAction = WTD_STATEACTION_CLOSE;
            // SAFETY: always releases WinVerifyTrust state data on every exit path (`S8-SEC-04`).
            unsafe {
                let _ = WinVerifyTrust(HWND(INVALID_HANDLE_VALUE.0), &mut self.action, (&mut self.wtd as *mut WINTRUST_DATA).cast());
            }
        }
    }

    /// Gate 2 (`WinVerifyTrust`) + Gate 3 (leaf cert DER SHA-256 allowlist + mandatory Code Signing EKU `1.3.6.1.5.5.7.3.3`) (`S8-SEC-04`, `S8-SEC-05`).
    pub(super) fn verify_authenticode_and_leaf_cert(locked_handle: HANDLE, final_dos_path: &str) -> Result<(), InAppUpdateError> {
        let path_w = wide_nul(final_dos_path);
        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(path_w.as_ptr()),
            hFile: locked_handle,
            pgKnownSubject: std::ptr::null_mut(),
        };
        let mut guard = WinTrustStateGuard {
            wtd: WINTRUST_DATA {
                cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
                dwUIChoice: WTD_UI_NONE,
                fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
                dwUnionChoice: WTD_CHOICE_FILE,
                Anonymous: WINTRUST_DATA_0 { pFile: &mut file_info },
                dwStateAction: WTD_STATEACTION_VERIFY,
                dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4,
                dwUIContext: WTD_UICONTEXT_EXECUTE,
                ..Default::default()
            },
            action: WINTRUST_ACTION_GENERIC_VERIFY_V2,
        };
        // SAFETY: `file_info` and `path_w` outlive `guard` (which drops at end of function before `file_info`/`path_w`).
        let status = unsafe { WinVerifyTrust(HWND(INVALID_HANDLE_VALUE.0), &mut guard.action, (&mut guard.wtd as *mut WINTRUST_DATA).cast()) };
        if status != 0 {
            return Err(InAppUpdateError::SignatureInvalid);
        }

        // Gate 3: inspect verified signer leaf certificate from WVT state data before `guard` closes it.
        // SAFETY: `guard.wtd.hWVTStateData` is valid while `guard` is alive after successful `WTD_STATEACTION_VERIFY`.
        unsafe {
            let prov_data = WTHelperProvDataFromStateData(guard.wtd.hWVTStateData);
            if prov_data.is_null() {
                return Err(InAppUpdateError::SignatureInvalid);
            }
            let signer = WTHelperGetProvSignerFromChain(prov_data, 0, false, 0);
            if signer.is_null() {
                return Err(InAppUpdateError::SignatureInvalid);
            }
            let prov_cert = WTHelperGetProvCertFromChain(signer, 0);
            if prov_cert.is_null() {
                return Err(InAppUpdateError::SignatureInvalid);
            }
            let cert_ctx = (*prov_cert).pCert;
            if cert_ctx.is_null() || (*cert_ctx).pbCertEncoded.is_null() || (*cert_ctx).cbCertEncoded == 0 || (*cert_ctx).cbCertEncoded > 65_536 {
                return Err(InAppUpdateError::SignatureInvalid);
            }
            let der = std::slice::from_raw_parts((*cert_ctx).pbCertEncoded, (*cert_ctx).cbCertEncoded as usize);
            if !is_allowed_signer_cert_der(der) {
                return Err(InAppUpdateError::SignatureInvalid);
            }

            // Mandatory Code Signing EKU (1.3.6.1.5.5.7.3.3).
            let mut cb_usage = 0u32;
            CertGetEnhancedKeyUsage(cert_ctx, 0, None, &mut cb_usage).map_err(|_| InAppUpdateError::SignatureInvalid)?;
            if (cb_usage as usize) < std::mem::size_of::<CTL_USAGE>() || cb_usage > 65_536 {
                return Err(InAppUpdateError::SignatureInvalid);
            }
            let mut buf = vec![0u64; (cb_usage as usize).div_ceil(8)];
            let usage_ptr = buf.as_mut_ptr().cast::<CTL_USAGE>();
            CertGetEnhancedKeyUsage(cert_ctx, 0, Some(usage_ptr), &mut cb_usage).map_err(|_| InAppUpdateError::SignatureInvalid)?;
            let usage = &*usage_ptr;
            if usage.cUsageIdentifier == 0 || usage.rgpszUsageIdentifier.is_null() {
                return Err(InAppUpdateError::SignatureInvalid);
            }
            let oids = std::slice::from_raw_parts(usage.rgpszUsageIdentifier, usage.cUsageIdentifier as usize);
            let has_code_signing = oids
                .iter()
                .any(|&p| !p.0.is_null() && std::ffi::CStr::from_ptr(p.0.cast()).to_bytes() == b"1.3.6.1.5.5.7.3.3");
            if !has_code_signing {
                return Err(InAppUpdateError::SignatureInvalid);
            }
        }
        drop(guard);
        Ok(())
    }

    struct EnvBlockGuard(*mut c_void);
    impl Drop for EnvBlockGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by `CreateEnvironmentBlock`.
                unsafe {
                    let _ = DestroyEnvironmentBlock(self.0);
                }
            }
        }
    }

    /// Launches verified `asInvoker` `setup.exe` via `CreateProcessW` (`S8-SEC-01`, NOT `ShellExecuteExW`):
    /// pinned `final_dos_path`, clean `CreateEnvironmentBlock(hToken, false)`, `bInheritHandles = false`, System32 CWD.
    fn launch_staged_setup(final_dos_path: &str) -> Result<(), InAppUpdateError> {
        let sys32_w = helpers::system32_dir_wide().ok_or(InAppUpdateError::LaunchFailed)?;
        let app_w = wide_nul(final_dos_path);
        let mut cmd_w = wide_nul(&format!("\"{final_dos_path}\""));

        let mut htok = HANDLE::default();
        // SAFETY: current process pseudo-handle; closed by `OwnedHandle`.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut htok) }.map_err(|_| InAppUpdateError::LaunchFailed)?;
        let _tok_guard = OwnedHandle(htok);

        let mut env_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: clean user environment block without inheriting caller env; freed by `EnvBlockGuard`.
        unsafe { CreateEnvironmentBlock(&mut env_ptr, Some(htok), false) }.map_err(|_| InAppUpdateError::LaunchFailed)?;
        if env_ptr.is_null() {
            return Err(InAppUpdateError::LaunchFailed);
        }
        let env_guard = EnvBlockGuard(env_ptr);

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: pinned DOS path, writable NUL-terminated command line, `bInheritHandles = false`, clean env, System32 CWD.
        unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_UNICODE_ENVIRONMENT,
                Some(env_guard.0),
                PCWSTR(sys32_w.as_ptr()),
                &si,
                &mut pi,
            )
        }
        .map_err(|_| InAppUpdateError::LaunchFailed)?;
        // SAFETY: close handles returned by `CreateProcessW`.
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        Ok(())
    }

    // ---- Single mutex-guarded in-app update state machine (S8-SEC-10, S8-SEC-12, S8-SEC-13) ----

    struct InAppController {
        state: Mutex<InAppStateInner>,
        done_cv: Condvar,
    }

    struct InAppStateInner {
        snapshot: InAppUpdateSnapshot,
        cancel: Arc<AtomicBool>,
        running: bool,
    }

    fn controller() -> &'static InAppController {
        static CTRL: OnceLock<InAppController> = OnceLock::new();
        CTRL.get_or_init(|| InAppController {
            state: Mutex::new(InAppStateInner {
                snapshot: InAppUpdateSnapshot::default(),
                cancel: Arc::new(AtomicBool::new(false)),
                running: false,
            }),
            done_cv: Condvar::new(),
        })
    }

    fn update_snapshot(f: impl FnOnce(&mut InAppUpdateSnapshot)) {
        let ctrl = controller();
        if let Ok(mut g) = ctrl.state.lock() {
            f(&mut g.snapshot);
        }
    }

    fn finish_worker(phase: InAppUpdatePhase, version: Option<(u16, u16, u16)>, error: Option<InAppUpdateError>) {
        let ctrl = controller();
        if let Ok(mut g) = ctrl.state.lock() {
            g.snapshot.phase = phase;
            if let Some(v) = version {
                g.snapshot.version = Some(v);
            }
            g.snapshot.error = error;
            g.running = false;
            ctrl.done_cv.notify_all();
        }
    }

    pub fn poll_in_app_update() -> InAppUpdateSnapshot {
        controller()
            .state
            .lock()
            .map(|g| g.snapshot.clone())
            .unwrap_or_default()
    }

    pub fn cancel_in_app_update() {
        let ctrl = controller();
        let Ok(mut g) = ctrl.state.lock() else {
            return;
        };
        g.cancel.store(true, Ordering::Release);
        if g.running {
            let deadline = Instant::now() + Duration::from_millis(CANCEL_JOIN_WAIT_MS);
            while g.running {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match ctrl.done_cv.wait_timeout(g, rem) {
                    Ok((guard, _)) => g = guard,
                    Err(_) => break,
                }
            }
        }
    }

    pub fn start_in_app_update() -> bool {
        if !in_app_update_allowed(cfg!(feature = "release-ids"), cfg!(feature = "timing"), cfg!(feature = "update-test")) {
            update_snapshot(|s| {
                s.phase = InAppUpdatePhase::Error;
                s.error = Some(InAppUpdateError::NotAllowed);
            });
            return false;
        }
        let ctrl = controller();
        let cancel = {
            let Ok(mut g) = ctrl.state.lock() else {
                return false;
            };
            if g.running || g.snapshot.phase.is_active() {
                return false;
            }
            let c = Arc::new(AtomicBool::new(false));
            g.cancel = Arc::clone(&c);
            g.running = true;
            g.snapshot = InAppUpdateSnapshot {
                phase: InAppUpdatePhase::Checking,
                bytes_done: 0,
                bytes_total: 0,
                version: None,
                error: None,
            };
            c
        };
        let spawned = std::thread::Builder::new().spawn(move || {
            let res = guard::run(Err(DownloadErr::Error(InAppUpdateError::DownloadFailed)), || {
                run_in_app_update_worker(&cancel)
            });
            match res {
                Ok(ver) => finish_worker(InAppUpdatePhase::Launched, Some(ver), None),
                Err(DownloadErr::Cancelled) => finish_worker(InAppUpdatePhase::Cancelled, None, None),
                Err(DownloadErr::Error(e)) => finish_worker(InAppUpdatePhase::Error, None, Some(e)),
            }
        });
        if spawned.is_err() {
            finish_worker(InAppUpdatePhase::Error, None, Some(InAppUpdateError::DownloadFailed));
            return false;
        }
        true
    }

    fn run_in_app_update_worker(cancel: &AtomicBool) -> Result<(u16, u16, u16), DownloadErr> {
        if cancel.load(Ordering::Acquire) {
            return Err(DownloadErr::Cancelled);
        }
        // 1. Fetch and Ed25519-verify the signed manifest.
        let raw_manifest = fetch_https_manifest(feed_url()).map_err(|_| DownloadErr::Error(InAppUpdateError::ManifestFailed))?;
        let manifest = parse_and_verify_manifest(&raw_manifest, pubkey_b64()).map_err(|_| DownloadErr::Error(InAppUpdateError::ManifestFailed))?;
        let current = shanjie_win_proto::APP_VERSION.tuple();
        if !is_newer(manifest.version, current) {
            let _ = reg::write_update_result(now_unix(), UpdateStatus::UpToDate, None);
            return Err(DownloadErr::Error(InAppUpdateError::NoUpdateAvailable));
        }
        let _ = reg::write_update_result(now_unix(), UpdateStatus::Available, Some(manifest.version));

        let arch = current_arch();
        let expected_hex = expected_sha256_for_arch(&manifest, arch).ok_or(DownloadErr::Error(InAppUpdateError::MissingArchDigest))?;
        let expected_sha256 = decode_lower_hex_32(expected_hex).ok_or(DownloadErr::Error(InAppUpdateError::ManifestFailed))?;
        if cancel.load(Ordering::Acquire) {
            return Err(DownloadErr::Cancelled);
        }

        // 2. Pin 3-layer staging directory, sweep stale files via handle mark_delete, create unique staged file.
        let base = local_app_data().ok_or(DownloadErr::Error(InAppUpdateError::StagingFailed))?;
        let staging = pin_staging_under(&base, IDS.timing_dir).map_err(DownloadErr::Error)?;
        sweep_stale_staged_files(&staging);
        let (mut write_guard, final_dos) = create_staged_write_file(&staging, manifest.version, arch).map_err(DownloadErr::Error)?;

        update_snapshot(|s| {
            s.phase = InAppUpdatePhase::Downloading;
            s.version = Some(manifest.version);
            s.bytes_done = 0;
            s.bytes_total = 0;
        });

        // 3. Hardened per-hop download while streaming SHA-256.
        let dl_url = installer_download_url_for(arch, manifest.version);
        let (downloaded_len, streamed_hash) = download_installer_to_handle(&dl_url, write_guard.raw(), cancel, |done, total| {
            update_snapshot(|s| {
                s.bytes_done = done;
                s.bytes_total = total;
            });
        })?;

        if cancel.load(Ordering::Acquire) {
            return Err(DownloadErr::Cancelled);
        }
        // SAFETY: flush before closing write handle.
        unsafe { FlushFileBuffers(write_guard.raw()) }.map_err(|_| DownloadErr::Error(InAppUpdateError::StagingFailed))?;
        let written_info = handle_file_info(write_guard.raw()).ok_or(DownloadErr::Error(InAppUpdateError::StagingFailed))?;
        let written_id = file_id(&written_info);

        // Gate 1 (streaming): fail closed and mark_delete immediately on mismatch.
        if !sha256::ct_eq_32(&streamed_hash, &expected_sha256) {
            return Err(DownloadErr::Error(InAppUpdateError::HashMismatch));
        }

        // Close write handle without deleting so we can re-open read-only + FILE_SHARE_READ lock for WinVerifyTrust & CreateProcessW.
        drop(write_guard.take_without_delete());

        update_snapshot(|s| s.phase = InAppUpdatePhase::Verifying);

        // 4. Open read-only locked handle, verify FileId/size/owner/final path + Gate 1 on-disk SHA-256 + SetFilePointerEx(0).
        let mut locked_guard = open_locked_for_verify(&final_dos).map_err(DownloadErr::Error)?;
        if cancel.load(Ordering::Acquire) {
            return Err(DownloadErr::Cancelled);
        }
        verify_locked_hash_and_rewind(locked_guard.raw(), written_id, downloaded_len, &final_dos, &expected_sha256, &staging.sids).map_err(DownloadErr::Error)?;

        // 5. Gate 2 (WinVerifyTrust) + Gate 3 (leaf cert SHA-256 allowlist & Code Signing EKU), unless compile-time update-test override.
        if !allow_unsigned_installer_for_test() {
            verify_authenticode_and_leaf_cert(locked_guard.raw(), &final_dos).map_err(DownloadErr::Error)?;
        }

        if cancel.load(Ordering::Acquire) {
            return Err(DownloadErr::Cancelled);
        }

        // 6. Launch verified setup.exe via CreateProcessW while `locked_guard` is held, then release handle immediately (`S8-SEC-01`, `S8-SEC-12`).
        update_snapshot(|s| s.phase = InAppUpdatePhase::Launching);
        launch_staged_setup(&final_dos).map_err(DownloadErr::Error)?;
        // Keep the launched setup.exe on disk (next run sweeps stale files) and immediately close locked & dir handles (`S8-SEC-12`).
        drop(locked_guard.take_without_delete());
        drop(staging);
        Ok(manifest.version)
    }

    // ---- WinRT Toast + COM INotificationActivationCallback + Shell_NotifyIconW fallback (S8-SEC-07, S8-SEC-08) ----

    struct ComInitGuard(bool);
    impl ComInitGuard {
        fn init_mta() -> Option<Self> {
            // SAFETY: thread-local COM MTA initialization; paired with `CoUninitialize` iff S_OK/S_FALSE.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Some(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Some(Self(false))
            } else {
                None
            }
        }
    }
    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: balances successful `CoInitializeEx`.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn show_toast_notification(ver: (u16, u16, u16)) -> bool {
        let Some(_com) = ComInitGuard::init_mta() else {
            return false;
        };
        let Ok(xml) = XmlDocument::new() else {
            return false;
        };
        if xml.LoadXml(&HSTRING::from(toast_xml_for(ver))).is_err() {
            return false;
        }
        let Ok(toast) = ToastNotification::CreateToastNotification(&xml) else {
            return false;
        };
        let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(IDS.aumid)) else {
            return false;
        };
        notifier.Show(&toast).is_ok()
    }

    unsafe fn pcwstr_bounded(p: PCWSTR, max_units: usize) -> Option<String> {
        if p.0.is_null() {
            return None;
        }
        let mut len = 0usize;
        // SAFETY: caller contract; bounded scan prevents unbounded reads on malformed COM strings.
        while len <= max_units && unsafe { *p.0.add(len) } != 0 {
            len += 1;
        }
        if len > max_units {
            return None;
        }
        // SAFETY: `len` UTF-16 code units scanned above.
        let slice = unsafe { std::slice::from_raw_parts(p.0, len) };
        String::from_utf16(slice).ok()
    }

    struct ToastActivateState {
        activated: bool,
        spawned: bool,
        active_instances: usize,
    }

    struct ToastActivatorCoord {
        lock: Mutex<ToastActivateState>,
        cv: Condvar,
    }

    impl ToastActivatorCoord {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                lock: Mutex::new(ToastActivateState {
                    activated: false,
                    spawned: false,
                    active_instances: 0,
                }),
                cv: Condvar::new(),
            })
        }
    }

    #[implement(INotificationActivationCallback)]
    struct ToastActivator {
        coord: Arc<ToastActivatorCoord>,
    }

    impl Drop for ToastActivator {
        fn drop(&mut self) {
            if let Ok(mut st) = self.coord.lock.lock() {
                st.active_instances = st.active_instances.saturating_sub(1);
                self.coord.cv.notify_all();
            }
        }
    }

    impl INotificationActivationCallback_Impl for ToastActivator_Impl {
        fn Activate(
            &self,
            appusermodelid: &PCWSTR,
            invokedargs: &PCWSTR,
            _data: *const NOTIFICATION_USER_INPUT_DATA,
            _count: u32,
        ) -> windows_core::Result<()> {
            guard::run(Err(Error::from_hresult(E_FAIL)), || {
                // Intentionally ignore `_data` and `_count` (`S8-SEC-07`).
                // SAFETY: COM-provided NUL-terminated UTF-16 strings bounded to 256 code units.
                let aumid = unsafe { pcwstr_bounded(*appusermodelid, 256) }.unwrap_or_default();
                // SAFETY: COM-provided NUL-terminated UTF-16 strings bounded to 256 code units.
                let args = unsafe { pcwstr_bounded(*invokedargs, 256) }.unwrap_or_default();
                let allowed = toast_activation_allowed(
                    cfg!(feature = "release-ids"),
                    cfg!(feature = "timing"),
                    cfg!(feature = "update-test"),
                    &aumid,
                    IDS.aumid,
                    &args,
                );
                let should_spawn = if allowed {
                    if let Ok(mut st) = self.coord.lock.lock() {
                        if !st.spawned {
                            st.spawned = true;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if should_spawn {
                    let _ = helpers::spawn_self_update_now();
                }
                if let Ok(mut st) = self.coord.lock.lock() {
                    st.activated = true;
                    self.coord.cv.notify_all();
                }
                Ok(())
            })
        }
    }

    #[implement(IClassFactory)]
    struct ToastActivatorFactory {
        coord: Arc<ToastActivatorCoord>,
    }

    impl IClassFactory_Impl for ToastActivatorFactory_Impl {
        fn CreateInstance(&self, punkouter: Ref<'_, IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> windows_core::Result<()> {
            guard::run(Err(Error::from_hresult(E_FAIL)), || {
                if ppvobject.is_null() || riid.is_null() {
                    return Err(Error::from_hresult(E_POINTER));
                }
                // SAFETY: checked non-null.
                unsafe { *ppvobject = std::ptr::null_mut() };
                if !punkouter.is_null() {
                    return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
                }
                if let Ok(mut st) = self.coord.lock.lock() {
                    st.active_instances = st.active_instances.saturating_add(1);
                }
                let obj: IUnknown = ToastActivator {
                    coord: Arc::clone(&self.coord),
                }
                .into();
                // SAFETY: checked non-null `riid` and `ppvobject`.
                unsafe { obj.query(riid, ppvobject) }.ok()
            })
        }

        fn LockServer(&self, _flock: BOOL) -> windows_core::Result<()> {
            Ok(())
        }
    }

    struct ClassObjectGuard(u32);
    impl Drop for ClassObjectGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: revokes class object registered by `CoRegisterClassObject` (`S8-SEC-07`).
                unsafe {
                    let _ = CoRevokeClassObject(self.0);
                }
            }
        }
    }

    /// Headless COM LocalServer32 entrypoint for `--toast-activated` / `--toast-activated -Embedding` (`S8-SEC-07`).
    /// Uses `Arc<ToastActivatorCoord>` (zero raw OS handles across COM MTA threads) and drains active COM instances
    /// briefly after revocation so Action Center receives `S_OK` before `CoUninitialize` / exit.
    pub fn run_toast_activated() {
        if !in_app_update_allowed(cfg!(feature = "release-ids"), cfg!(feature = "timing"), cfg!(feature = "update-test")) {
            return;
        }
        let Some(_com) = ComInitGuard::init_mta() else {
            return;
        };
        let coord = ToastActivatorCoord::new();
        let factory: IUnknown = ToastActivatorFactory {
            coord: Arc::clone(&coord),
        }
        .into();
        let clsid = GUID::from_u128(IDS.toast_activator_clsid);
        // SAFETY: registers COM class factory for `IDS.toast_activator_clsid`; revoked by `_reg_guard` below.
        let Ok(cookie) = (unsafe { CoRegisterClassObject(&clsid, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE) }) else {
            return;
        };
        let _reg_guard = ClassObjectGuard(cookie);

        // Wait up to TOAST_ACTIVATOR_WAIT_MS for Action Center to invoke `Activate`.
        let wait_deadline = Instant::now() + Duration::from_millis(TOAST_ACTIVATOR_WAIT_MS);
        if let Ok(mut st) = coord.lock.lock() {
            while !st.activated {
                let Some(rem) = wait_deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match coord.cv.wait_timeout(st, rem) {
                    Ok((next, _)) => st = next,
                    Err(_) => break,
                }
            }
        }

        // Revoke class object so no new COM clients attach, then wait briefly for active instances to release cleanly.
        drop(_reg_guard);
        drop(factory);

        let drain_deadline = Instant::now() + Duration::from_millis(TOAST_ACTIVATOR_DRAIN_MS);
        if let Ok(mut st) = coord.lock.lock() {
            while st.active_instances > 0 {
                let Some(rem) = drain_deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match coord.cv.wait_timeout(st, rem) {
                    Ok((next, _)) => st = next,
                    Err(_) => break,
                }
            }
        };
    }

    // ---- Native Shell_NotifyIconW (NIF_INFO) fallback notification (W9-05) ----

    struct NotifyState {
        hwnd: HWND,
        version: (u16, u16, u16),
        clicked: bool,
    }

    thread_local! {
        static NOTIFY: RefCell<Option<NotifyState>> = const { RefCell::new(None) };
    }

    fn copy_wide_trunc(dst: &mut [u16], s: &str) {
        dst.fill(0);
        if dst.is_empty() {
            return;
        }
        let max = dst.len() - 1;
        for (i, u) in s.encode_utf16().take(max).enumerate() {
            dst[i] = u;
        }
    }

    fn notify_class_name() -> PCWSTR {
        if cfg!(feature = "release-ids") {
            w!("ShanjieUpdateNotifyWnd")
        } else {
            w!("ShanjieDevUpdateNotifyWnd")
        }
    }

    fn register_notify_class(hinst: HINSTANCE) {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            // SAFETY: plain hidden notification window class registration.
            unsafe {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(notify_wnd_proc),
                    hInstance: hinst,
                    lpszClassName: notify_class_name(),
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
            }
        });
    }

    unsafe extern "system" fn notify_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        guard::run(LRESULT(0), || {
            let ours = NOTIFY.with(|c| c.borrow().as_ref().is_some_and(|s| s.hwnd == hwnd));
            if !ours {
                // SAFETY: non-matching window falls through.
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            match msg {
                NOTIFY_CALLBACK_MSG => {
                    let ev = (lparam.0 & 0xFFFF) as u32;
                    if ev == NIN_BALLOONUSERCLICK || ev == WM_LBUTTONUP {
                        let ver = NOTIFY.with(|c| {
                            let mut g = c.borrow_mut();
                            let st = g.as_mut().filter(|s| s.hwnd == hwnd)?;
                            if st.clicked {
                                return None;
                            }
                            st.clicked = true;
                            Some(st.version)
                        });
                        if let Some(v) = ver {
                            // Zero TLS borrow held across child launch / ShellExecuteW and PostQuitMessage.
                            if !helpers::spawn_self_update_now() {
                                open_download_page(Some(hwnd), v);
                            }
                            // SAFETY: exits notification message loop cleanly.
                            unsafe {
                                PostQuitMessage(0);
                            }
                        }
                        return LRESULT(0);
                    }
                    if ev == NIN_BALLOONTIMEOUT || ev == NIN_BALLOONHIDE {
                        // SAFETY: exits notification message loop cleanly.
                        unsafe {
                            PostQuitMessage(0);
                        }
                        return LRESULT(0);
                    }
                    LRESULT(0)
                }
                WM_TIMER => {
                    if wparam.0 == NOTIFY_TIMER_ID {
                        // SAFETY: 25s safety cap elapsed; exit loop cleanly.
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                    LRESULT(0)
                }
                WM_NCDESTROY => {
                    NOTIFY.with(|c| {
                        if let Some(st) = c.borrow_mut().as_mut().filter(|s| s.hwnd == hwnd) {
                            st.hwnd = HWND::default();
                        }
                    });
                    LRESULT(0)
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        })
    }

    struct TrayIconGuard(NOTIFYICONDATAW);

    impl Drop for TrayIconGuard {
        fn drop(&mut self) {
            // SAFETY: always removes the tray icon before exit (W9-05).
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.0);
            }
        }
    }

    fn show_balloon_notification(ver: (u16, u16, u16)) -> bool {
        // SAFETY: standard Win32 hidden popup window + Shell_NotifyIconW lifecycle; RAII guard ensures NIM_DELETE.
        unsafe {
            let Ok(hmod) = GetModuleHandleW(None) else { return false };
            let hinst = HINSTANCE(hmod.0);
            register_notify_class(hinst);
            let Ok(hwnd) = CreateWindowExW(Default::default(), notify_class_name(), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst), None) else {
                return false;
            };

            NOTIFY.with(|c| {
                *c.borrow_mut() = Some(NotifyState {
                    hwnd,
                    version: ver,
                    clicked: false,
                });
            });

            let (title, body) = notification_text(ver);
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: NOTIFY_ICON_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO,
                uCallbackMessage: NOTIFY_CALLBACK_MSG,
                hIcon: LoadIconW(None, IDI_INFORMATION).unwrap_or_default(),
                dwInfoFlags: NIIF_INFO,
                Anonymous: NOTIFYICONDATAW_0 { uVersion: NOTIFYICON_VERSION_4 },
                ..Default::default()
            };
            copy_wide_trunc(&mut nid.szTip, "善解輸入法");
            copy_wide_trunc(&mut nid.szInfoTitle, title);
            copy_wide_trunc(&mut nid.szInfo, &body);

            let posted = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
            if posted {
                let _guard = TrayIconGuard(nid);
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
                let _ = SetTimer(Some(hwnd), NOTIFY_TIMER_ID, NOTIFY_TIMEOUT_MS, None);
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = KillTimer(Some(hwnd), NOTIFY_TIMER_ID);
            }

            let _ = DestroyWindow(hwnd);
            NOTIFY.with(|c| {
                *c.borrow_mut() = None;
            });
            posted
        }
    }

    /// Shows a prominent WinRT Toast notification (persisting in Notification Center with sound and
    /// 「立即更新／稍後」actions), cleanly falling back to `Shell_NotifyIconW` if Toast APIs are unavailable.
    /// Returns `true` strictly iff a notification was actually posted (`S8-SEC-08`).
    pub fn show_update_notification(ver: (u16, u16, u16)) -> bool {
        if show_toast_notification(ver) {
            return true;
        }
        show_balloon_notification(ver)
    }

    /// Background `--check-update` entrypoint: reads the switch (it may have been turned off since the host started this process),
    /// verifies feed, updates HKCU, enforces non-blocking 24h anti-spam, and records `UpdateLastNotified*` strictly on actual posting (`S8-SEC-08`).
    pub fn run_background_check() {
        background_check(
            reg::read_update_state().auto_check,
            now_unix(),
            check_now,
            show_update_notification,
            |ver, ts| {
                let _ = reg::write_update_last_notified(ver, ts);
            },
        );
    }
}

#[cfg(windows)]
pub(crate) use win_impl::{cancel_in_app_update, open_download_page_checked, poll_in_app_update, start_in_app_update};
#[cfg(windows)]
pub use win_impl::{check_now, run_background_check, run_open_update, run_toast_activated};
#[cfg(all(windows, test))]
use win_impl::fetch_https_manifest;

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PUBKEY_B64: &str = "fjuYpRHh1M3tlF9pTaEL0DEyB6/BnkZ640Fw7W3o7qY=";
    const M1_BODY: &str = "format=shanjie-windows-update-v1\nversion=1.2.3\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const M1_SIG: &str = "C9y8viHHxke2lpT9mL8uu91hE5B4jn8ihGfwr4GmYkfCY6qvup3K3et97ynQ/VXYLfVwHgMngDl9FffoMw5fDQ==";
    const M2_BODY: &str = "format=shanjie-windows-update-v1\nversion=2.0.1\nsha256_x64=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nsha256_arm64=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
    const M2_SIG: &str = "zGb99d59jQqE94m5vq4Tnjmy8qfVHMlS/q4XOZFXiqoqlVFmqAbBFgFOokx6nK64B7L2Zm2yWt1krluRe8yuDA==";
    const M3_NO_FMT_BODY: &str = "version=1.2.3\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const M3_NO_FMT_SIG: &str = "SmjsIQZ69+uTq8To6ytVoRqUaczbtNnauNbpEeo7jMKNiJdB7nBRsvrekXUsE4yt2s2J4Dpjh1juFfQVRRiuAg==";
    const M4_DUP_BODY: &str = "format=shanjie-windows-update-v1\nversion=1.2.3\nversion=1.2.4\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const M4_DUP_SIG: &str = "ydlqcltTsevhlG/AOgNn6rPL8Dl0lOxQWWEreljzBATGn31QrKGXU8UIh7ngW6AB1WyOMHW3mR5KP3lDZwbeDA==";
    const M5_UNK_BODY: &str = "format=shanjie-windows-update-v1\nversion=1.2.3\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\nurl=https://evil.example/\n";
    const M5_UNK_SIG: &str = "nr6aRcx8L+dxYVfgYiy1JHqLOFu0Tvyv08Uph+1ooFj7w1oPcUQLuMoVo/uEfqWWx+NkwtoAsBqtlYdhW2mBAQ==";
    const M6_LZ_BODY: &str = "format=shanjie-windows-update-v1\nversion=01.2.3\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const M6_LZ_SIG: &str = "EurqT1bqMWx9p5/CASM59/h3Nh+1a5svx5f/lCHEmkDxt65bo0m2S63tlDv/tRAzJm/NvWCd+bKDbZ+fFweuAQ==";
    const M7_EMPTY_BODY: &str = "format=shanjie-windows-update-v1\n\nversion=1.2.3\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const M7_EMPTY_SIG: &str = "EGdls1XC0ItEIIUwwCDubMC3Mx1MsMo4KtiGPB7dO7bvWKW3AxPx3nfHklkiBYVZXnd2nkNfu3mGjo6vOHVtCA==";
    const M8_ED_BODY: &str = "format=shanjie-windows-update-v1\nversion=1.2.3\ned25519=foo\nsha256_x64=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    const M8_ED_SIG: &str = "JXRJRgimRYaGKOtdUZKtzheGfZOyrkAQFnn5ShxUzF32HKetWJRLb6Nh6efw9722ETHt4sDGCDOoM0c1XosFAw==";

    fn signed(body: &str, sig: &str) -> Vec<u8> {
        format!("{body}ed25519={sig}\n").into_bytes()
    }

    #[test]
    fn prod_pubkey_matches_build_app_sh_and_release_yml() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let build_app = std::fs::read_to_string(root.join("scripts/build-app.sh")).expect("read build-app.sh");
        let release_yml = std::fs::read_to_string(root.join(".github/workflows/release.yml")).expect("read release.yml");
        assert!(build_app.contains(PROD_PUBKEY_B64), "PROD_PUBKEY_B64 must match scripts/build-app.sh");
        assert!(release_yml.contains(PROD_PUBKEY_B64), "PROD_PUBKEY_B64 must match .github/workflows/release.yml");
        assert!(decode_base64_exact::<32>(PROD_PUBKEY_B64).is_some(), "PROD_PUBKEY_B64 must be canonical 32-byte Base64");
    }

    #[test]
    fn strict_base64_rejects_nonzero_padding_bits_and_whitespace() {
        // Valid 32-byte pubkey (44 chars, ends with '='; index 42 char 'w' = 48 = 0b110000 -> low 2 bits 0).
        assert!(decode_base64_exact::<32>(PROD_PUBKEY_B64).is_some());
        // Change index 42 from 'w' (48) to 'x' (49, low bit 1) -> MUST reject!
        let bad_pk = format!("{}x=", &PROD_PUBKEY_B64[..42]);
        assert!(decode_base64_exact::<32>(&bad_pk).is_none(), "non-zero 2-bit Base64 padding must fail");

        // Valid 64-byte sig (88 chars, ends with '=='; index 85 char 'Q' = 16 = 0b010000 -> low 4 bits 0).
        assert!(decode_base64_exact::<64>(M1_SIG).is_some());
        // Change index 85 from 'Q' (16) to 'R' (17, low bit 1) -> MUST reject!
        let bad_sig = format!("{}R==", &M1_SIG[..85]);
        assert!(decode_base64_exact::<64>(&bad_sig).is_none(), "non-zero 4-bit Base64 padding must fail");
        // Whitespace rejected.
        assert!(decode_base64_exact::<64>(&format!(" {M1_SIG}")).is_none());
        assert!(decode_base64_exact::<64>(&format!("{M1_SIG}\n")).is_none());
    }

    #[test]
    fn valid_manifests_verify_and_parse_including_optional_arm64() {
        let m1 = parse_and_verify_manifest(&signed(M1_BODY, M1_SIG), TEST_PUBKEY_B64).expect("M1 valid");
        assert_eq!(m1.version, (1, 2, 3));
        assert_eq!(m1.sha256_x64, "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
        assert_eq!(m1.sha256_arm64, None);

        let m2 = parse_and_verify_manifest(&signed(M2_BODY, M2_SIG), TEST_PUBKEY_B64).expect("M2 valid");
        assert_eq!(m2.version, (2, 0, 1));
        assert_eq!(m2.sha256_arm64.as_deref(), Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
    }

    #[test]
    fn manifest_rejects_domain_mismatch_bad_sig_crlf_duplicates_unknown_and_size() {
        // Missing format header rejected EVEN WITH valid Ed25519 signature (W9-ED-05).
        assert_eq!(parse_and_verify_manifest(&signed(M3_NO_FMT_BODY, M3_NO_FMT_SIG), TEST_PUBKEY_B64), Err(ManifestError::MissingFormatHeader));
        // Duplicate key rejected even with valid signature.
        assert_eq!(parse_and_verify_manifest(&signed(M4_DUP_BODY, M4_DUP_SIG), TEST_PUBKEY_B64), Err(ManifestError::DuplicateKey));
        // Unknown key (`url=...`) rejected even with valid signature.
        assert_eq!(parse_and_verify_manifest(&signed(M5_UNK_BODY, M5_UNK_SIG), TEST_PUBKEY_B64), Err(ManifestError::UnknownKey));
        // Leading-zero version rejected even with valid signature.
        assert_eq!(parse_and_verify_manifest(&signed(M6_LZ_BODY, M6_LZ_SIG), TEST_PUBKEY_B64), Err(ManifestError::InvalidVersion));
        // Empty line rejected even with valid signature.
        assert_eq!(parse_and_verify_manifest(&signed(M7_EMPTY_BODY, M7_EMPTY_SIG), TEST_PUBKEY_B64), Err(ManifestError::InvalidLine));
        // Body `ed25519=` rejected even with valid signature.
        assert_eq!(parse_and_verify_manifest(&signed(M8_ED_BODY, M8_ED_SIG), TEST_PUBKEY_B64), Err(ManifestError::DuplicateKey));

        // Tampered body fails signature check.
        let mut tampered = signed(M1_BODY, M1_SIG);
        tampered[40] ^= 1;
        assert_eq!(parse_and_verify_manifest(&tampered, TEST_PUBKEY_B64), Err(ManifestError::BadSignature));

        // CRLF rejected.
        let crlf = format!("{M1_BODY}ed25519={M1_SIG}\r\n");
        assert_eq!(parse_and_verify_manifest(crlf.as_bytes(), TEST_PUBKEY_B64), Err(ManifestError::InvalidAscii));

        // Missing trailing newline rejected.
        let no_nl = format!("{M1_BODY}ed25519={M1_SIG}");
        assert_eq!(parse_and_verify_manifest(no_nl.as_bytes(), TEST_PUBKEY_B64), Err(ManifestError::MissingTrailingNewline));

        // Over 16 KiB rejected.
        let big = vec![b'a'; MAX_MANIFEST_BYTES + 1];
        assert_eq!(parse_and_verify_manifest(&big, TEST_PUBKEY_B64), Err(ManifestError::SizeOutOfRange));
        assert_eq!(parse_and_verify_manifest(b"", TEST_PUBKEY_B64), Err(ManifestError::SizeOutOfRange));
    }

    /// Fixed test-only seed (WIN-UPDFEED acceptance 2); never a release key.
    const FEED_TEST_SEED: [u8; 32] = *b"shanjie-win-update-feed-test-key";
    const FEED_SHA: &str = "5115555dfdc9f6a5c4a81d16379d5481da2fa877e0d2bfbcfea74a26bb2c9241";

    fn b64(bytes: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                out.push(if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
            }
        }
        out
    }

    /// `(public key Base64, signed_part + "ed25519=<sig>\n")`, the signature taken over `signed_part` exactly.
    fn feed_sign(signed_part: &str) -> (String, Vec<u8>) {
        let (pk, sig) = ed25519::test_sign(&FEED_TEST_SEED, signed_part.as_bytes());
        (b64(&pk), format!("{signed_part}ed25519={}\n", b64(&sig)).into_bytes())
    }

    /// The exact body release.yml's `feed_body` writes (WIN-UPDFEED §1.1).
    fn feed_body(ver: &str) -> String {
        format!("{EXPECTED_FORMAT_LINE}\nversion={ver}\nsha256_x64={FEED_SHA}\n")
    }

    #[test]
    fn feed_test_signer_round_trips_through_strict_base64() {
        let (pk, raw) = feed_sign(&feed_body("1.0.0"));
        assert!(decode_base64_exact::<32>(&pk).is_some());
        let line = std::str::from_utf8(&raw).unwrap().lines().last().unwrap().strip_prefix("ed25519=").unwrap().to_owned();
        assert_eq!(line.len(), 88);
        assert!(decode_base64_exact::<64>(&line).is_some());
    }

    #[test]
    fn generator_shaped_manifests_verify_for_release_and_dry_run_versions() {
        for (ver, tuple) in [("1.0.0", (1, 0, 0)), ("0.0.0", (0, 0, 0)), ("12.34.56", (12, 34, 56))] {
            let (pk, raw) = feed_sign(&feed_body(ver));
            let m = parse_and_verify_manifest(&raw, &pk).expect("generator-shaped manifest verifies");
            assert_eq!(m.version, tuple);
            assert_eq!(m.sha256_x64, FEED_SHA);
            assert_eq!(m.sha256_arm64, None);
        }
        // The dry run's 0.0.0 never reads as an update for any installed version (WIN-UPDFEED §1.5).
        assert!(!is_newer((0, 0, 0), (0, 0, 0)));
        assert!(!is_newer((0, 0, 0), (1, 0, 0)));
    }

    /// WIN-UPDFEED acceptance 2: every mutation is validly signed by the test key where a signature applies, so the
    /// rejection comes from the structural check named by the expected `ManifestError` variant.
    #[test]
    fn feed_mutations_are_rejected_with_their_manifest_error() {
        let f = EXPECTED_FORMAT_LINE;
        let v = "version=1.0.0";
        let s = format!("sha256_x64={FEED_SHA}");
        let (pk, good) = feed_sign(&feed_body("1.0.0"));
        let good_s = String::from_utf8(good.clone()).unwrap();
        let sig_line = good_s.lines().last().unwrap().to_owned();
        let check = |raw: &[u8], want: ManifestError, what: &str| {
            assert_eq!(parse_and_verify_manifest(raw, &pk), Err(want), "{what}");
        };
        let signed_check = |signed_part: String, want: ManifestError, what: &str| {
            let (pk2, raw) = feed_sign(&signed_part);
            assert_eq!(pk2, pk);
            check(&raw, want, what);
        };

        // `format=` not on the first line (moved, or absent).
        signed_check(format!("{v}\n{f}\n{s}\n"), ManifestError::MissingFormatHeader, "format= on line 2");
        signed_check(format!("{v}\n{s}\n{f}\n"), ManifestError::MissingFormatHeader, "format= on the last body line");
        signed_check(format!("{v}\n{s}\n"), ManifestError::MissingFormatHeader, "format= absent");
        signed_check(format!("{f}x\n{v}\n{s}\n"), ManifestError::MissingFormatHeader, "format= with a suffix");

        // `ed25519=` not on the last line, or followed by anything.
        check(format!("{good_s}{v}\n").as_bytes(), ManifestError::MissingSignatureLine, "a line after ed25519=");
        check(format!("{good_s}\n").as_bytes(), ManifestError::MissingSignatureLine, "an empty line after ed25519=");
        check(format!("{}{sig_line} \n", feed_body("1.0.0")).as_bytes(), ManifestError::InvalidSignatureEncoding, "a space after the signature");
        check(format!("{}{sig_line}x\n", feed_body("1.0.0")).as_bytes(), ManifestError::InvalidSignatureEncoding, "a byte after the signature");
        signed_check(format!("{f}\n{v}\n{sig_line}\n{s}\n"), ManifestError::DuplicateKey, "ed25519= inside the signed body");

        // Empty lines.
        signed_check(format!("{f}\n\n{v}\n{s}\n"), ManifestError::InvalidLine, "an empty line in the body");
        signed_check(format!("{f}\n{v}\n{s}\n\n"), ManifestError::InvalidLine, "an empty line before ed25519=");

        // `format` or `ed25519` repeated.
        signed_check(format!("{f}\n{v}\n{f}\n{s}\n"), ManifestError::DuplicateKey, "format= twice");
        signed_check(format!("{f}\n{v}\n{s}\ned25519=AAAA\n"), ManifestError::DuplicateKey, "ed25519= twice");

        // Unknown keys and repeated keys.
        signed_check(format!("{f}\n{v}\n{s}\nurl=https://evil.example/\n"), ManifestError::UnknownKey, "unknown key url=");
        signed_check(format!("{f}\nVersion=1.0.0\n{s}\n"), ManifestError::UnknownKey, "key with different case");
        signed_check(format!("{f}\n{v}\n{v}\n{s}\n"), ManifestError::DuplicateKey, "version= twice");
        signed_check(format!("{f}\n{v}\n{s}\n{s}\n"), ManifestError::DuplicateKey, "sha256_x64= twice");

        // CRLF, signed or only on the signature line.
        let (_, crlf_signed) = feed_sign(&format!("{f}\r\n{v}\r\n{s}\r\n"));
        check(&crlf_signed, ManifestError::InvalidAscii, "CRLF body");
        check(format!("{}{sig_line}\r\n", feed_body("1.0.0")).as_bytes(), ManifestError::InvalidAscii, "CRLF after ed25519=");

        // No final LF.
        check(&good[..good.len() - 1], ManifestError::MissingTrailingNewline, "missing final LF");

        // Any single byte changed: always rejected; inside the signed body, as BadSignature whenever the changed byte
        // stays printable ASCII (a byte turned into a control is refused earlier as InvalidAscii).
        assert!(parse_and_verify_manifest(&good, &pk).is_ok(), "the unmutated manifest verifies");
        let body_len = feed_body("1.0.0").len();
        for i in 0..good.len() {
            for flip in [0x01u8, 0x20] {
                let mut t = good.clone();
                t[i] ^= flip;
                let got = parse_and_verify_manifest(&t, &pk);
                assert!(got.is_err(), "byte {i} ^ {flip:#04x} accepted");
                if i < body_len && good[i] != b'\n' && (0x20..=0x7E).contains(&t[i]) && t[i] != b'\n' {
                    assert_eq!(got, Err(ManifestError::BadSignature), "byte {i} ^ {flip:#04x}");
                }
            }
        }
    }

    /// WIN-UPDFEED §1.3 & S8-SEC-02: release.yml's `verify-windows-feed` runs this against the 4-line-body
    /// (5-line signed) manifest `sign-windows-feed` produced, with the production key. Ignored in ordinary
    /// runs; with `--ignored` a missing variable fails it, never skips it.
    #[test]
    #[ignore = "release.yml verify-windows-feed only (SHANJIE_FEED_MANIFEST, SHANJIE_FEED_VERSION, SHANJIE_FEED_SHA256_X64, SHANJIE_FEED_SHA256_ARM64)"]
    fn release_feed_manifest_verifies_with_the_production_key() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
        let raw = std::fs::read(var("SHANJIE_FEED_MANIFEST")).expect("read the manifest");
        let want_ver = var("SHANJIE_FEED_VERSION");
        let want_x64 = var("SHANJIE_FEED_SHA256_X64");
        let want_arm64 = var("SHANJIE_FEED_SHA256_ARM64");
        let m = parse_and_verify_manifest(&raw, PROD_PUBKEY_B64).expect("the manifest verifies with PROD_PUBKEY_B64");
        assert_eq!(m.version, parse_version(&want_ver).expect("SHANJIE_FEED_VERSION is M.m.p"));
        assert_eq!(m.sha256_x64, want_x64);
        assert_eq!(m.sha256_arm64.as_deref(), Some(want_arm64.as_str()));
        // Exactly the generator's four body lines, in order (WIN-UPDFEED §1.1, S8-SEC-02).
        let body = format!("{EXPECTED_FORMAT_LINE}\nversion={want_ver}\nsha256_x64={want_x64}\nsha256_arm64={want_arm64}\n");
        assert!(raw.starts_with(body.as_bytes()), "the body is not exactly format, version, sha256_x64, sha256_arm64");
        assert_eq!(raw[body.len()..].iter().filter(|&&b| b == b'\n').count(), 1, "more than one line after the body");
    }

    #[test]
    fn tls_fallback_falls_back_only_on_invalid_parameter_to_tls12() {
        // Win11: TLS 1.2 | TLS 1.3 succeeds directly.
        let mut seen = Vec::new();
        let got = choose_tls_protocol(|p| {
            seen.push(p);
            Ok(())
        });
        assert_eq!(got, Ok(PROTO_TLS1_2 | PROTO_TLS1_3));
        assert_eq!(seen, vec![PROTO_TLS1_2 | PROTO_TLS1_3]);

        // Win10 22H2 build 19045: TLS 1.2 | TLS 1.3 returns ERROR_INVALID_PARAMETER (87) -> retries TLS 1.2 ONLY.
        let mut seen = Vec::new();
        let got = choose_tls_protocol(|p| {
            seen.push(p);
            if p == (PROTO_TLS1_2 | PROTO_TLS1_3) {
                Err(WIN32_ERROR_INVALID_PARAMETER)
            } else {
                Ok(())
            }
        });
        assert_eq!(got, Ok(PROTO_TLS1_2));
        assert_eq!(seen, vec![PROTO_TLS1_2 | PROTO_TLS1_3, PROTO_TLS1_2]);

        // Any other Win32 error fails closed without retry.
        let mut seen = Vec::new();
        let got = choose_tls_protocol(|p| {
            seen.push(p);
            Err(5)
        });
        assert_eq!(got, Err(5));
        assert_eq!(seen, vec![PROTO_TLS1_2 | PROTO_TLS1_3]);
    }

    #[test]
    fn https_url_parser_and_download_url_block_injection() {
        let p = parse_https_url(PROD_FEED_URL).expect("prod URL valid");
        assert_eq!(p.host, "raw.githubusercontent.com");
        assert_eq!(p.port, 443);
        assert_eq!(p.path, "/Nanako0129/BopoMola/main/windows-update.txt");

        let p2 = parse_https_url("https://127.0.0.1:8443/windows-update.txt").expect("localhost port valid");
        assert_eq!(p2.host, "127.0.0.1");
        assert_eq!(p2.port, 8443);
        assert_eq!(p2.path, "/windows-update.txt");

        for bad in [
            "http://raw.githubusercontent.com/a",
            "file:///C:/Windows/calc.exe",
            "javascript:alert(1)",
            "https://user:pass@evil.example/x",
            "https://evil.example/x#frag",
            "https://evil.example/x\r\nHost: other",
            "https://evil.example/x y",
            "https://evil.example",
            "https://evil.example:0/x",
            "https://evil.example:99999/x",
            "https://evil.example\\foo/x",
        ] {
            assert!(parse_https_url(bad).is_none(), "expected URL rejection for {bad:?}");
        }

        assert_eq!(download_url_for((1, 2, 3)), "https://github.com/Nanako0129/BopoMola/releases/tag/v1.2.3");
        assert!(is_newer((1, 2, 4), (1, 2, 3)));
        assert!(!is_newer((1, 2, 3), (1, 2, 3)));
        assert!(!is_newer((1, 2, 2), (1, 2, 3)));

        // WIN-W12 S5: validated_open_update_version enforces release_ids && !timing, Available, and strictly newer.
        let avail_st = UpdateState { status: UpdateStatus::Available, available_version: Some((2, 0, 0)), ..UpdateState::default() };
        assert_eq!(validated_open_update_version(true, false, (1, 0, 0), &avail_st), Some((2, 0, 0)));
        assert_eq!(validated_open_update_version(false, false, (1, 0, 0), &avail_st), None, "dev build rejected");
        assert_eq!(validated_open_update_version(true, true, (1, 0, 0), &avail_st), None, "timing build rejected");
        assert_eq!(validated_open_update_version(true, false, (2, 0, 0), &avail_st), None, "equal version rejected");
        assert_eq!(validated_open_update_version(true, false, (2, 1, 0), &avail_st), None, "older version rejected");
        let never_st = UpdateState { status: UpdateStatus::Never, available_version: Some((2, 0, 0)), ..UpdateState::default() };
        assert_eq!(validated_open_update_version(true, false, (1, 0, 0), &never_st), None, "non-Available status rejected");
        let poisoned_st = UpdateState { status: UpdateStatus::Available, available_version: None, ..UpdateState::default() };
        assert_eq!(validated_open_update_version(true, false, (1, 0, 0), &poisoned_st), None, "poisoned/missing version never triggers ShellExecuteW");
    }

    #[test]
    fn http_status_rejects_302_and_non_200_and_chunked_reader_enforces_16kib_and_deadline() {
        // W9-03: HTTP 200 accepted; 302 redirect and any non-200 status rejected without reading body.
        assert!(validate_http_status(200).is_ok());
        for bad in [204, 301, 302, 303, 307, 308, 400, 403, 404, 500, 502] {
            assert_eq!(validate_http_status(bad), Err(bad), "status {bad} must be rejected");
        }

        // Exact 16 KiB across chunked reads succeeds.
        let future = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut chunks_ok = vec![vec![b'a'; 4096]; 4].into_iter();
        let got = read_bounded_body(future, |dst| match chunks_ok.next() {
            Some(c) => {
                let n = c.len().min(dst.len());
                dst[..n].copy_from_slice(&c[..n]);
                Ok(n)
            }
            None => Ok(0),
        })
        .expect("exact 16 KiB chunked body succeeds");
        assert_eq!(got.len(), MAX_MANIFEST_BYTES);

        // 16 KiB + 1 byte chunked stream MUST abort immediately with INVALID_PARAMETER.
        let mut chunks_over = vec![vec![b'a'; 4096], vec![b'b'; 4096], vec![b'c'; 4096], vec![b'd'; 4096], vec![b'e'; 1]].into_iter();
        let err = read_bounded_body(future, |dst| match chunks_over.next() {
            Some(c) => {
                let n = c.len().min(dst.len());
                dst[..n].copy_from_slice(&c[..n]);
                Ok(n)
            }
            None => Ok(0),
        });
        assert_eq!(err, Err(WIN32_ERROR_INVALID_PARAMETER), "chunked body > 16 KiB must abort");

        // Expired deadline returns ERROR_WINHTTP_TIMEOUT (12002) without looping.
        let past = std::time::Instant::now() - std::time::Duration::from_millis(1);
        assert_eq!(read_bounded_body(past, |_| Ok(1)), Err(12002));
    }

    #[test]
    fn release_asset_names_match_release_yml_and_have_no_spaces() {
        let ver = (1, 0, 0);
        let x64_msi = release_asset_name(WinArch::X64, WinInstallerKind::Msi, ver);
        let x64_setup = release_asset_name(WinArch::X64, WinInstallerKind::SetupExe, ver);

        assert_eq!(x64_msi, "bopomola-1.0.0-x64.msi");
        assert_eq!(x64_setup, "bopomola-1.0.0-x64-setup.exe");

        assert_eq!(
            release_checksum_asset_name(WinArch::X64, WinInstallerKind::Msi, ver),
            "bopomola-1.0.0-x64.msi.sha256"
        );
        assert_eq!(
            release_checksum_asset_name(WinArch::X64, WinInstallerKind::SetupExe, ver),
            "bopomola-1.0.0-x64-setup.exe.sha256"
        );

        // ARM64 ships the MSI and the self-made setup.exe too (windows-tip.md §8).
        let arm64_msi = release_asset_name(WinArch::Arm64, WinInstallerKind::Msi, ver);
        let arm64_setup = release_asset_name(WinArch::Arm64, WinInstallerKind::SetupExe, ver);
        assert_eq!(arm64_msi, "bopomola-1.0.0-arm64.msi");
        assert_eq!(arm64_setup, "bopomola-1.0.0-arm64-setup.exe");

        for name in [&x64_msi, &x64_setup, &arm64_msi, &arm64_setup] {
            assert!(!name.contains(' '), "asset name must not contain spaces: {name}");
            assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')));
        }
        assert_eq!(
            download_url_for(ver),
            "https://github.com/Nanako0129/BopoMola/releases/tag/v1.0.0"
        );

        // `publish` only runs on a tag push and the dry run never reaches it, so this is where a Windows asset missing from the
        // release is caught before the merge. Each job is cut out of release.yml first: the x64 name templates also appear in
        // `sign-windows-feed` and `verify-windows-feed`, and a `contains` over the whole file would be satisfied by those.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let release_yml = std::fs::read_to_string(root.join(".github/workflows/release.yml")).expect("read release.yml");

        let publish = workflow_job(&release_yml, "publish");
        for line in [
            "      WIN_X64_MSI: bopomola-${{ needs.build.outputs.version }}-x64.msi",
            "      WIN_X64_SETUP: bopomola-${{ needs.build.outputs.version }}-x64-setup.exe",
            "      WIN_ARM64_MSI: bopomola-${{ needs.build.outputs.version }}-arm64.msi",
            "      WIN_ARM64_SETUP: bopomola-${{ needs.build.outputs.version }}-arm64-setup.exe",
        ] {
            assert!(publish.lines().any(|l| l == line), "job publish must have the env line `{}`", line.trim());
        }
        assert!(
            publish.lines().any(|l| l.trim() == r#"WIN_ASSETS=("$WIN_X64_MSI" "$WIN_X64_SETUP" "$WIN_ARM64_MSI" "$WIN_ARM64_SETUP")"#),
            "job publish must list all four Windows installers in WIN_ASSETS"
        );
        // The upload and the rerun comparison use ASSETS: it must be derived from the two lists, never written by hand again.
        let assets_lines: Vec<&str> = publish.lines().map(str::trim).filter(|l| l.starts_with("ASSETS=(")).collect();
        assert_eq!(
            assets_lines,
            [r#"ASSETS=("${MAC_ASSETS[@]}" "${WIN_ASSETS[@]}")"#],
            "job publish must derive ASSETS from MAC_ASSETS and WIN_ASSETS"
        );

        let build_windows = workflow_job(&release_yml, "build-windows");
        assert!(
            !build_windows.contains("name: windows-release"),
            "job build-windows must not upload windows-release (sign-windows owns signed release assembly)"
        );

        let sign_windows = workflow_job(&release_yml, "sign-windows");
        let want_line = sign_windows
            .lines()
            .find(|l| l.trim_start().starts_with(r#"$wantReleaseFiles = @(""#))
            .expect("job sign-windows must list the release files in a literal $wantReleaseFiles");
        for name in ["x64.msi", "x64-setup.exe", "arm64.msi", "arm64-setup.exe"] {
            for suffix in ["", ".sha256"] {
                let item = format!(r#""bopomola-$v-{name}{suffix}""#);
                assert!(want_line.contains(&item), "$wantReleaseFiles must list {item}");
            }
        }
        assert_eq!(want_line.matches(r#""bopomola-$v-"#).count(), 8, "$wantReleaseFiles must list exactly 8 names");
        assert!(
            sign_windows.contains("$actualReleaseFiles.Count -ne 8"),
            "job sign-windows must require exactly 8 release files"
        );
        assert!(
            sign_windows.contains("check-setup.ps1 -Arch arm64"),
            "job sign-windows must check the ARM64 setup.exe"
        );
    }

    /// The text of one top-level job of a workflow file: from its `  <job>:` line up to the next job key.
    fn workflow_job<'a>(yml: &'a str, job: &str) -> &'a str {
        let is_job_key = |l: &str| {
            let t = l.trim_end();
            t.starts_with("  ") && !t.starts_with("   ") && !t.starts_with("  #") && t.ends_with(':') && !t[2..].contains(' ')
        };
        let mut start = None;
        let mut offset = 0;
        for line in yml.split_inclusive('\n') {
            if start.is_none() {
                if line.trim_end() == format!("  {job}:") {
                    start = Some(offset);
                }
            } else if is_job_key(line) {
                return &yml[start.unwrap()..offset];
            }
            offset += line.len();
        }
        &yml[start.unwrap_or_else(|| panic!("release.yml has no job {job}"))..]
    }

    #[test]
    fn release_sha256_sidecars_feed_ed25519_signed_manifest_and_reject_malformed() {
        // Test-only Ed25519 keypair + signed v1.0.0 x64-only manifest vector (zero private key material in crate).
        const V100_PUBKEY_B64: &str = "lsKol8Y+PWZ1qCmwEtNjy2FZfuibIbBRWmu6LCwXXfc=";
        const V100_X64_MSI_SHA: &str = "c23c5d35a44c0cb25d4240dd36a1597b0938b94fcc2701766d2988a6a5471f07";
        const V100_X64_SETUP_SHA: &str = "5115555dfdc9f6a5c4a81d16379d5481da2fa877e0d2bfbcfea74a26bb2c9241";
        const V100_SIG_B64: &str = "d006sHAaabNvEsF82RslL7aHmCfd2zGHXwDq92gt4ur68vjYEFvH8hCmmZXJ8glcCtLDYQWQsy8S66WZtcx2CA==";

        let ver = (1, 0, 0);
        let x64_msi = release_asset_name(WinArch::X64, WinInstallerKind::Msi, ver);
        let x64_setup = release_asset_name(WinArch::X64, WinInstallerKind::SetupExe, ver);

        // Exact `shasum -a 256` format: `<64-char lowercase hex>  <filename>\n` (ASCII, no BOM, LF-only).
        let x64_msi_file = format!("{V100_X64_MSI_SHA}  {x64_msi}\n");
        let x64_setup_file = format!("{V100_X64_SETUP_SHA}  {x64_setup}\n");

        let parsed_x64_msi = parse_sha256_file(x64_msi_file.as_bytes(), &x64_msi).expect("x64 msi .sha256 valid");
        let parsed_x64_setup = parse_sha256_file(x64_setup_file.as_bytes(), &x64_setup).expect("x64 setup .sha256 valid");
        assert_eq!(parsed_x64_msi, V100_X64_MSI_SHA);
        assert_eq!(parsed_x64_setup, V100_X64_SETUP_SHA);

        // Feed parsed x64 sidecar digest verbatim into signed `windows-update.txt` (x64-only: `sha256_arm64: None`)
        // and verify with strict Ed25519.
        let body = format!("{EXPECTED_FORMAT_LINE}\nversion=1.0.0\nsha256_x64={parsed_x64_msi}\n");
        let manifest = parse_and_verify_manifest(&signed(&body, V100_SIG_B64), V100_PUBKEY_B64)
            .expect("v1.0.0 x64-only manifest signed over parsed .sha256 digest must verify");
        assert_eq!(manifest.version, (1, 0, 0));
        assert_eq!(manifest.sha256_x64, V100_X64_MSI_SHA);
        assert_eq!(manifest.sha256_arm64, None);
        assert_eq!(
            download_url_for(manifest.version),
            "https://github.com/Nanako0129/BopoMola/releases/tag/v1.0.0"
        );

        // Malformed `.sha256` sidecars MUST fail closed.
        let upper_hex = format!("{}  {x64_msi}\n", V100_X64_MSI_SHA.to_ascii_uppercase());
        assert_eq!(parse_sha256_file(upper_hex.as_bytes(), &x64_msi), Err(Sha256FileError::InvalidDigest));

        let crlf = format!("{V100_X64_MSI_SHA}  {x64_msi}\r\n");
        assert_eq!(parse_sha256_file(crlf.as_bytes(), &x64_msi), Err(Sha256FileError::InvalidAscii));

        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(x64_msi_file.as_bytes());
        assert_eq!(parse_sha256_file(&with_bom, &x64_msi), Err(Sha256FileError::InvalidAscii));

        assert_eq!(
            parse_sha256_file(x64_setup_file.as_bytes(), &x64_msi),
            Err(Sha256FileError::FilenameMismatch)
        );

        let single_space = format!("{V100_X64_MSI_SHA} {x64_msi}\n");
        assert_eq!(parse_sha256_file(single_space.as_bytes(), &x64_msi), Err(Sha256FileError::InvalidFormat));

        let binary_marker = format!("{V100_X64_MSI_SHA} *{x64_msi}\n");
        assert_eq!(parse_sha256_file(binary_marker.as_bytes(), &x64_msi), Err(Sha256FileError::InvalidFormat));

        let extra_line = format!("{x64_msi_file}{x64_setup_file}");
        assert_eq!(parse_sha256_file(extra_line.as_bytes(), &x64_msi), Err(Sha256FileError::MultipleLines));

        let trailing_blank = format!("{x64_msi_file}\n");
        assert_eq!(parse_sha256_file(trailing_blank.as_bytes(), &x64_msi), Err(Sha256FileError::MultipleLines));

        let no_nl = format!("{V100_X64_MSI_SHA}  {x64_msi}");
        assert_eq!(parse_sha256_file(no_nl.as_bytes(), &x64_msi), Err(Sha256FileError::MissingTrailingNewline));

        let short_hex = format!("{}  {x64_msi}\n", &V100_X64_MSI_SHA[..63]);
        assert_eq!(parse_sha256_file(short_hex.as_bytes(), &x64_msi), Err(Sha256FileError::InvalidDigest));

        let trailing_space = format!("{V100_X64_MSI_SHA}  {x64_msi} \n");
        assert_eq!(parse_sha256_file(trailing_space.as_bytes(), &x64_msi), Err(Sha256FileError::FilenameMismatch));

        assert_eq!(parse_sha256_file(b"", &x64_msi), Err(Sha256FileError::MissingTrailingNewline));
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_rejects_untrusted_tls_enforces_timeout_and_non_https() {
        // Non-HTTPS is rejected before WinHTTP is even opened.
        assert!(fetch_https_manifest("http://127.0.0.1:1/windows-update.txt").is_err());

        // 1. Local TCP listener speaking plain HTTP 302 on an HTTPS request MUST fail TLS handshake (never follows 302).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind localhost");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                use std::io::Write;
                let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://example.com/\r\nContent-Length: 0\r\n\r\n");
            }
        });
        assert!(fetch_https_manifest(&format!("https://127.0.0.1:{port}/windows-update.txt")).is_err());
        let _ = handle.join();

        // 2. Silent TCP peer MUST fail promptly via WinHttpSetTimeouts (never hangs indefinitely).
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind silent localhost");
        let silent_port = silent.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let silent_thread = std::thread::spawn(move || {
            if let Ok((_conn, _)) = silent.accept() {
                // Hold the connection strictly longer than the test's 10 s ceiling so the test
                // proves WinHttpSetTimeouts aborted the handshake rather than a peer socket close.
                let _ = rx.recv_timeout(std::time::Duration::from_secs(15));
            }
        });
        let t0 = std::time::Instant::now();
        let res = win_impl::fetch_https_manifest_with_timeouts(
            &format!("https://127.0.0.1:{silent_port}/windows-update.txt"),
            300,
            300,
            300,
            400,
            std::time::Duration::from_millis(1000),
        );
        let elapsed = t0.elapsed();
        let peer_still_open = tx.send(()).is_ok();
        let _ = silent_thread.join();
        assert!(res.is_err(), "silent peer must fail with timeout");
        assert!(peer_still_open, "peer must still be holding the socket open when WinHTTP times out (elapsed {elapsed:?})");
        assert!(elapsed < std::time::Duration::from_secs(10), "timeout must fire promptly, got {elapsed:?}");
    }

    #[test]
    fn https_ports_are_plain_decimal_numbers() {
        for (port, n) in [("1", 1), ("443", 443), ("65535", 65535)] {
            assert_eq!(parse_https_url(&format!("https://h:{port}/x")).map(|u| u.port), Some(n));
            assert_eq!(parse_https_url(&format!("https://[::1]:{port}/x")).map(|u| u.port), Some(n));
        }
        for bad in ["+443", "0443", "", "0", "00", "65536", "000443", "99999999999", "-1", "4x", "0x50"] {
            assert_eq!(parse_https_url(&format!("https://h:{bad}/x")), None, "port {bad:?}");
            assert_eq!(parse_https_url(&format!("https://[::1]:{bad}/x")), None, "port {bad:?} after an IPv6 address");
        }
    }

    #[test]
    fn https_hosts_and_lengths_at_the_edges() {
        let v6 = parse_https_url("https://[::1]:8443/x").unwrap();
        assert_eq!((v6.host.as_str(), v6.port, v6.path.as_str()), ("::1", 8443, "/x"));
        assert_eq!(parse_https_url("https://[::1]/x").map(|u| u.port), Some(443));
        for bad in ["https://[::1/x", "https://[]/x", "https://[::1]x/x", "https://::1/x", "https://:443/x", "https:///x", "HTTPS://h/x", "https://h?q/x"] {
            assert_eq!(parse_https_url(bad), None, "{bad}");
        }
        let of_len = |n: usize| format!("https://h/{}", "a".repeat(n - "https://h/".len()));
        assert!(parse_https_url(&of_len(2048)).is_some());
        assert!(parse_https_url(&of_len(2049)).is_none());
    }

    #[test]
    fn any_ascii_url_that_parses_has_a_host_a_port_and_a_path() {
        let mut r = crate::test_rng::Rng::new(0x8E79_DCB0_603A_180E);
        const PIECES: [&str; 18] = ["h", "a.b", ":", "443", "0", "+", "/", "/", "[", "]", "::1", "@", "#", "?", "\\", " ", "%2f", "65536"];
        let (mut parsed, mut refused) = (0, 0);
        for i in 0..100_000 {
            r.round = i;
            let mut url = if r.below(20) == 0 { String::new() } else { "https://".to_owned() };
            url.push_str(r.pick(&["", "h", "h:8443", "h/", "h:8443/", "[::1]", "[::1]/", "[::1]:8443/"]));
            url.extend((0..r.below(6)).map(|_| if r.below(20) == 0 { char::from(r.below(128) as u8).to_string() } else { (*r.pick(&PIECES)).to_owned() }));
            match parse_https_url(&url) {
                Some(u) => {
                    assert!(u.port != 0 && !u.host.is_empty() && !u.host.contains(['@', '/', '#', '?']) && u.path.starts_with('/') && !u.path.contains('#'));
                    parsed += 1;
                }
                None => refused += 1,
            }
        }
        assert!(parsed > 10_000 && refused > 10_000, "{parsed} parsed, {refused} refused");
    }

    #[test]
    fn signed_manifests_with_bad_fields_are_refused_by_name() {
        use ManifestError::*;
        let f = EXPECTED_FORMAT_LINE;
        let (v, x) = ("version=1.0.0", format!("sha256_x64={FEED_SHA}"));
        let arm = format!("sha256_arm64={FEED_SHA}");
        for (body, want) in [
            (format!("{f}\n{v}\nsha256_x64={}\n", &FEED_SHA[1..]), InvalidSha256),
            (format!("{f}\n{v}\nsha256_x64={}\n", FEED_SHA.to_uppercase()), InvalidSha256),
            (format!("{f}\n{x}\n"), MissingRequiredField),
            (format!("{f}\n{v}\n"), MissingRequiredField),
            (format!("{f}\n"), MissingRequiredField),
            (format!("{f}\nversion=\n{x}\n"), InvalidLine),
            (format!("{f}\n{v}\nnothing\n{x}\n"), InvalidLine),
            (format!("{f}\n{v}\n{x}\n{arm}\n{arm}\n"), DuplicateKey),
            (format!("{f}\n{v}\n{x}\nsha256_arm64=00\n"), InvalidSha256),
            (format!("{f}\nversion=256.0.0\n{x}\n"), InvalidVersion),
        ] {
            let (pk, raw) = feed_sign(&body);
            assert_eq!(parse_and_verify_manifest(&raw, &pk), Err(want), "{body:?}");
        }
    }

    #[test]
    fn a_manifest_without_a_signed_part_or_with_a_short_key_is_refused() {
        let (pk, good) = feed_sign(&feed_body("1.0.0"));
        let sig_line = good.split_inclusive(|&b| b == b'\n').next_back().unwrap();
        let mut full = vec![b'a'; MAX_MANIFEST_BYTES - 1];
        full.push(b'\n');
        for raw in [&b"\n"[..], sig_line, &full] {
            assert_eq!(parse_and_verify_manifest(raw, &pk), Err(ManifestError::MissingSignatureLine));
        }
        assert_eq!(parse_and_verify_manifest(&good, &pk[..43]), Err(ManifestError::InvalidPublicKeyEncoding));
    }

    #[test]
    fn base64_without_padding_takes_only_its_alphabet() {
        let bytes: [u8; 48] = std::array::from_fn(|i| (i * 5) as u8);
        let good = b64(&bytes);
        assert_eq!(decode_base64_exact::<48>(&good), Some(bytes));
        for (at, c) in [(10, "="), (63, "="), (10, "-"), (10, "_"), (10, " "), (10, "é"), (62, "é")] {
            let bad = format!("{}{c}{}", &good[..at], &good[at + c.len()..]);
            assert_eq!(bad.len(), good.len());
            assert_eq!(decode_base64_exact::<48>(&bad), None, "{c:?} at {at}");
        }
    }

    /// Every text has one meaning: what `b64` writes comes back, and any other character in it is refused or gives other bytes.
    #[test]
    fn random_base64_has_one_spelling() {
        fn check<const N: usize>(r: &mut crate::test_rng::Rng) -> bool {
            let bytes: [u8; N] = std::array::from_fn(|_| r.next() as u8);
            let mut text = b64(&bytes).into_bytes();
            assert_eq!(decode_base64_exact::<N>(std::str::from_utf8(&text).unwrap()), Some(bytes));
            let at = r.below(text.len());
            let old = text[at];
            while text[at] == old {
                text[at] = if r.below(2) == 0 { *r.pick(b"ABCDwxyz0189+/=-_") } else { r.below(128) as u8 };
            }
            let got = decode_base64_exact::<N>(std::str::from_utf8(&text).unwrap());
            assert_ne!(got, Some(bytes));
            got.is_some()
        }
        let mut r = crate::test_rng::Rng::new(0x6C9E_0E8B_B01E_8A3E);
        let mut other = 0;
        for i in 0..20_000 {
            r.round = i;
            other += u32::from(check::<32>(&mut r)) + u32::from(check::<48>(&mut r)) + u32::from(check::<64>(&mut r));
        }
        assert!(other > 10_000, "{other} other bytes");
    }

    /// Bodies put together at random and validly signed, so that every one reaches the parser of the fields.
    #[test]
    fn random_signed_bodies_parse_strictly_or_not_at_all() {
        let mut r = crate::test_rng::Rng::new(0xD715_77C1_BD31_4B27);
        let mut names = std::collections::BTreeSet::new();
        let mut ok = 0;
        for i in 0..400 {
            r.round = i;
            let (x, arm) = (format!("sha256_x64={FEED_SHA}"), format!("sha256_arm64={FEED_SHA}"));
            let version = format!("version={}.{}.{}", r.below(300), r.below(300), r.below(70_000));
            let mut lines = vec![EXPECTED_FORMAT_LINE.to_owned(), version, x.clone()];
            for _ in 0..r.below(3) {
                let line = match r.below(8) {
                    0 => String::new(),
                    1 => "url=https://h/".to_owned(),
                    2 => "sha256_x64=0".to_owned(),
                    3 => "a b=c".to_owned(),
                    4 => x.clone(),
                    5 => (0..r.below(12)).map(|_| char::from(0x20 + r.below(0x5F) as u8)).collect(),
                    _ => arm.clone(),
                };
                let at = 1 + r.below(lines.len());
                lines.insert(at, line);
            }
            if r.below(6) == 0 {
                lines.remove(r.below(lines.len()));
            }
            let (pk, raw) = feed_sign(&(lines.join("\n") + "\n"));
            match parse_and_verify_manifest(&raw, &pk) {
                Ok(m) => {
                    let (a, b, c) = m.version;
                    assert!(lines.contains(&format!("version={a}.{b}.{c}")), "the version as it is written");
                    assert!(is_lower_hex64(&m.sha256_x64) && m.sha256_arm64.as_deref().is_none_or(is_lower_hex64));
                    ok += 1;
                }
                Err(e) => {
                    assert!(!matches!(e, ManifestError::BadSignature | ManifestError::MissingSignatureLine), "the body is what is refused");
                    names.insert(format!("{e:?}"));
                }
            }
        }
        assert!(ok > 50 && names.len() >= 5, "{ok} parsed, refused for {names:?}");
    }

    /// With the switch off a background check ends before it connects; what it found is shown only with both switches on,
    /// respects non-blocking 24h anti-spam, and records `last_notified` strictly when posting actually succeeds (`S8-SEC-08`).
    #[test]
    fn a_background_check_looks_at_the_switch_before_it_connects() {
        let found = UpdateState { status: UpdateStatus::Available, available_version: Some((2, 0, 0)), ..UpdateState::default() };
        let run = |auto_check: bool, now: u64, st: UpdateState, post_ok: bool| {
            let (mut connected, mut shown, mut recorded) = (false, None, None);
            background_check(
                auto_check,
                now,
                || {
                    connected = true;
                    st
                },
                |v| {
                    shown = Some(v);
                    post_ok
                },
                |v, ts| recorded = Some((v, ts)),
            );
            (connected, shown, recorded)
        };
        assert_eq!(run(false, 1_700_000_000, found.clone(), true), (false, None, None), "switched off: no connection");
        assert_eq!(run(true, 1_700_000_000, found.clone(), true), (true, Some((2, 0, 0)), Some(((2, 0, 0), 1_700_000_000))));
        assert_eq!(run(true, 1_700_000_000, found.clone(), false), (true, Some((2, 0, 0)), None), "failed post must not record");
        assert_eq!(run(true, 1_700_000_000, UpdateState { notify: false, ..found.clone() }, true), (true, None, None));
        assert_eq!(run(true, 1_700_000_000, UpdateState { auto_check: false, ..found.clone() }, true), (true, None, None));
        assert_eq!(run(true, 1_700_000_000, UpdateState { status: UpdateStatus::UpToDate, available_version: None, ..found.clone() }, true), (true, None, None));

        // Within 24h for the same version -> suppressed; after 24h or for a newer version or future timestamp -> allowed.
        let recent = UpdateState { last_notified_version: Some((2, 0, 0)), last_notified_unix: 1_700_000_000, ..found.clone() };
        assert_eq!(run(true, 1_700_086_399, recent.clone(), true), (true, None, None), "suppressed within 24h");
        assert_eq!(run(true, 1_700_086_400, recent.clone(), true), (true, Some((2, 0, 0)), Some(((2, 0, 0), 1_700_086_400))), "allowed at 24h");
        assert_eq!(run(true, 1_699_999_999, recent, true), (true, Some((2, 0, 0)), Some(((2, 0, 0), 1_699_999_999))), "future last_notified_unix must never permanently block");
        let newer = UpdateState { available_version: Some((2, 0, 1)), last_notified_version: Some((2, 0, 0)), last_notified_unix: 1_700_000_000, ..found };
        assert_eq!(run(true, 1_700_000_100, newer, true), (true, Some((2, 0, 1)), Some(((2, 0, 1), 1_700_000_100))), "newer version notifies immediately");
    }

    #[test]
    fn normalize_redirect_url_enforces_allowlist_https_443_and_4096_cap() {
        let ok1 = normalize_redirect_url("https://github.com/Nanako0129/BopoMola/releases/download/v1.4.1/bopomola-1.4.1-x64-setup.exe").unwrap();
        assert_eq!((ok1.host.as_str(), ok1.port), ("github.com", 443));
        let ok2 = normalize_redirect_url("https://OBJECTS.GITHUBUSERCONTENT.COM:443/github-production-release-asset/foo?sig=abc").unwrap();
        assert_eq!((ok2.host.as_str(), ok2.port), ("objects.githubusercontent.com", 443));
        assert!(normalize_redirect_url("https://release-assets.githubusercontent.com/file.exe?token=123").is_some());
        assert!(normalize_redirect_url("https://github-releases.githubusercontent.com/file.exe?token=123").is_some());

        // Exact 4096-byte Location accepted; 4097 bytes rejected.
        let prefix = "https://objects.githubusercontent.com/";
        assert!(normalize_redirect_url(&format!("{prefix}{}", "a".repeat(MAX_LOCATION_BYTES - prefix.len()))).is_some());
        assert!(normalize_redirect_url(&format!("{prefix}{}", "a".repeat(MAX_LOCATION_BYTES + 1 - prefix.len()))).is_none());

        for bad in [
            "",
            "http://github.com/a",
            "https://github.com:8443/a",
            "https://github.com:0/a",
            "https://github.com:+443/a",
            "https://github.com:0443/a",
            "https://github.com./a",
            "https://.github.com/a",
            "https://raw.githubusercontent.com/Nanako0129/BopoMola/main/x",
            "https://evil.github.com/a",
            "https://github.com.evil.example/a",
            "https://user@github.com/a",
            "https://github.com/a#frag",
            "https://github.com/a\\b",
            "https://github.com",
            "https://[::1]:443/a",
            "/relative/path",
            "https://github.com/a\r\nX: y",
        ] {
            assert_eq!(normalize_redirect_url(bad), None, "must reject redirect {bad:?}");
        }
    }

    #[test]
    fn parse_content_length_u64_rejects_zero_oversize_and_4gib_truncation() {
        assert_eq!(parse_content_length_u64("1"), Some(1));
        assert_eq!(parse_content_length_u64(" 12345678\t"), Some(12_345_678));
        assert_eq!(parse_content_length_u64("268435456"), Some(MAX_INSTALLER_BYTES));
        for bad in [
            "",
            "0",
            "01",
            "-1",
            "+100",
            "268435457",
            "4294967296", // 4 GiB: would wrap to 0 under 32-bit u32!
            "4294967297", // 4 GiB + 1: would wrap to 1 under 32-bit u32!
            "18446744073709551616",
            "123abc",
            "12 34",
        ] {
            assert_eq!(parse_content_length_u64(bad), None, "must reject Content-Length {bad:?}");
        }
    }

    #[test]
    fn allowed_signer_cert_sha256_matches_pinned_hex_and_rejects_others() {
        assert_eq!(ALLOWED_SIGNER_CERT_SHA256.len(), 1);
        assert_eq!(
            sha256::to_hex(&ALLOWED_SIGNER_CERT_SHA256[0]),
            "3b52bb5bc1643076f8e7ea4fe2db3a5b0aeb43ebb028fdb590decf2f9626bb95"
        );
        assert!(!is_allowed_signer_cert_der(b""));
        assert!(!is_allowed_signer_cert_der(b"untrusted-cert-der"));
        // Runtime env var NEVER toggles unsigned bypass (`S8-SEC-11`).
        #[cfg(not(feature = "update-test"))]
        {
            std::env::set_var("SHANJIE_TEST_UPDATE_ALLOW_UNSIGNED", "1");
            assert!(!allow_unsigned_installer_for_test());
            std::env::remove_var("SHANJIE_TEST_UPDATE_ALLOW_UNSIGNED");
        }
        #[cfg(feature = "update-test")]
        {
            let expected = option_env!("SHANJIE_TEST_UPDATE_ALLOW_UNSIGNED") == Some("1");
            std::env::set_var("SHANJIE_TEST_UPDATE_ALLOW_UNSIGNED", if expected { "0" } else { "1" });
            assert_eq!(allow_unsigned_installer_for_test(), expected);
            std::env::remove_var("SHANJIE_TEST_UPDATE_ALLOW_UNSIGNED");
        }
    }

    #[test]
    fn toast_xml_activation_guard_and_arch_helpers_enforce_invariants() {
        let xml = toast_xml_for((1, 4, 1));
        assert!(xml.contains(r#"launch="action=update""#));
        assert!(xml.contains("1.4.1"));
        assert!(xml.contains(r#"content="立即更新" arguments="action=update" activationType="foreground""#));
        assert!(xml.contains(r#"content="稍後" arguments="dismiss" activationType="system""#));
        assert!(xml.contains(r#"ms-winsoundevent:Notification.Default"#));

        assert!(toast_activation_allowed(true, false, false, "com.nyanako.inputmethod.shanjie", "com.nyanako.inputmethod.shanjie", "action=update"));
        assert!(!toast_activation_allowed(false, false, false, "com.nyanako.inputmethod.shanjie", "com.nyanako.inputmethod.shanjie", "action=update"), "dev rejected");
        assert!(!toast_activation_allowed(true, true, false, "com.nyanako.inputmethod.shanjie", "com.nyanako.inputmethod.shanjie", "action=update"), "timing rejected");
        assert!(!toast_activation_allowed(true, false, false, "com.evil.app", "com.nyanako.inputmethod.shanjie", "action=update"), "wrong AUMID rejected");
        assert!(!toast_activation_allowed(true, false, false, "com.nyanako.inputmethod.shanjie", "com.nyanako.inputmethod.shanjie", "action=other"), "wrong args rejected");
        assert!(!toast_activation_allowed(true, false, false, "com.nyanako.inputmethod.shanjie", "com.nyanako.inputmethod.shanjie", ""), "empty args rejected");

        assert_eq!(
            installer_download_url_for(WinArch::X64, (1, 4, 1)),
            "https://github.com/Nanako0129/BopoMola/releases/download/v1.4.1/bopomola-1.4.1-x64-setup.exe"
        );
        assert_eq!(
            installer_download_url_for(WinArch::Arm64, (1, 4, 1)),
            "https://github.com/Nanako0129/BopoMola/releases/download/v1.4.1/bopomola-1.4.1-arm64-setup.exe"
        );
        assert_eq!(
            local_drive_path(r"\\?\C:\ShanjieTest\AppData\Local\Shanjie\UpdateStaging").as_deref(),
            Some(r"C:\ShanjieTest\AppData\Local\Shanjie\UpdateStaging")
        );
        assert_eq!(local_drive_path(r"\\?\UNC\server\share\x"), None);
        assert_eq!(local_drive_path(r"C:\no-prefix"), None);
        assert!(decode_lower_hex_32(FEED_SHA).is_some());
        assert!(decode_lower_hex_32(&FEED_SHA.to_uppercase()).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn staging_rejects_unsigned_pe_and_handles_rewind_and_tampered_sha256() {
        let base = std::env::temp_dir().join(format!("shanjie-upd-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test base");
        let staging = win_impl::pin_staging_under(&base, "ShanjieTest").expect("pin 3-layer staging");

        // Write a dummy unsigned file, lock it, verify Gate 1 passes + rewind, and Gate 2 fails closed.
        let payload = b"MZdummy-unsigned-installer-bytes";
        let good_hash = sha256::digest(payload);
        let file_path = format!("{}\\bopomola-9.9.9-x64-test.exe", staging.dir_final_dos);
        std::fs::write(&file_path, payload).expect("write dummy");

        let w: Vec<u16> = file_path.encode_utf16().chain([0]).collect();
        let h = unsafe {
            windows::Win32::Storage::FileSystem::CreateFileW(
                windows::core::PCWSTR(w.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_GENERIC_READ.0 | windows::Win32::Storage::FileSystem::DELETE.0,
                windows::Win32::Storage::FileSystem::FILE_SHARE_READ,
                None,
                windows::Win32::Storage::FileSystem::OPEN_EXISTING,
                windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .expect("open dummy");
        let owned = crate::clear_offline::OwnedHandle(h);
        let info = crate::clear_offline::handle_file_info(owned.0).expect("file info");
        let fid = (info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow);
        let sids = crate::clear_offline::CallerSids::current().expect("sids");

        // Wrong hash fails Gate 1 with HashMismatch.
        let mut bad_hash = good_hash;
        bad_hash[0] ^= 1;
        assert_eq!(
            win_impl::verify_locked_hash_and_rewind(owned.0, fid, payload.len() as u64, &file_path, &bad_hash, &sids),
            Err(InAppUpdateError::HashMismatch)
        );
        // Right hash passes Gate 1 and rewinds to 0.
        assert_eq!(
            win_impl::verify_locked_hash_and_rewind(owned.0, fid, payload.len() as u64, &file_path, &good_hash, &sids),
            Ok(())
        );
        // Unsigned file fails Gate 2 with SignatureInvalid.
        assert_eq!(
            win_impl::verify_authenticode_and_leaf_cert(owned.0, &file_path),
            Err(InAppUpdateError::SignatureInvalid)
        );

        let _ = crate::clear_offline::mark_delete(owned.0);
        drop(owned);
        drop(staging);
        // Re-pinning an existing `UpdateStaging` directory must re-apply DACL + Medium IL cleanly.
        let staging2 = win_impl::pin_staging_under(&base, "ShanjieTest").expect("re-pin existing 3-layer staging");
        drop(staging2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn staging_rejects_junction_at_layer2_and_layer3() {
        struct CleanupGuard {
            junctions: Vec<std::path::PathBuf>,
            base: std::path::PathBuf,
        }
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                for j in &self.junctions {
                    let _ = std::fs::remove_dir(j);
                }
                let _ = std::fs::remove_dir_all(&self.base);
            }
        }

        let base = std::env::temp_dir().join(format!("shanjie-upd-junc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test base");
        let mut cleanup = CleanupGuard {
            junctions: Vec::new(),
            base: base.clone(),
        };

        // Case (a): Layer 2 (<timing_dir>) is a junction/reparse point.
        let target_l2 = base.join("real-target-l2");
        std::fs::create_dir_all(&target_l2).expect("create target_l2");
        let junc_l2 = base.join("ShanjieJuncL2");
        let st1 = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &junc_l2.to_string_lossy(), &target_l2.to_string_lossy()])
            .status()
            .expect("mklink /J layer 2");
        assert!(st1.success(), "mklink /J layer 2 failed");
        cleanup.junctions.push(junc_l2);
        assert!(
            matches!(win_impl::pin_staging_under(&base, "ShanjieJuncL2"), Err(InAppUpdateError::StagingFailed)),
            "Layer 2 junction must be rejected with StagingFailed"
        );

        // Case (b): Layer 3 (UpdateStaging) is a junction/reparse point inside a real Layer 2 dir.
        let target_l3 = base.join("real-target-l3");
        std::fs::create_dir_all(&target_l3).expect("create target_l3");
        let timing_l3 = base.join("ShanjieJuncL3");
        std::fs::create_dir_all(&timing_l3).expect("create timing_l3");
        let junc_l3 = timing_l3.join("UpdateStaging");
        let st2 = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &junc_l3.to_string_lossy(), &target_l3.to_string_lossy()])
            .status()
            .expect("mklink /J layer 3");
        assert!(st2.success(), "mklink /J layer 3 failed");
        cleanup.junctions.push(junc_l3);
        assert!(
            matches!(win_impl::pin_staging_under(&base, "ShanjieJuncL3"), Err(InAppUpdateError::StagingFailed)),
            "Layer 3 junction must be rejected with StagingFailed"
        );
    }

    #[cfg(windows)]
    #[test]
    fn staging_rejects_hard_linked_file() {
        let base = std::env::temp_dir().join(format!("shanjie-upd-hl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test base");
        let staging = win_impl::pin_staging_under(&base, "ShanjieHardLink").expect("pin 3-layer staging");

        let payload = b"MZhard-linked-installer-payload";
        let good_hash = sha256::digest(payload);
        let file_path = format!("{}\\bopomola-9.9.9-x64-hl.exe", staging.dir_final_dos);
        std::fs::write(&file_path, payload).expect("write staged file");
        let second_link = base.join("second-hard-link.exe");
        std::fs::hard_link(&file_path, &second_link).expect("create second hard link");

        let w: Vec<u16> = file_path.encode_utf16().chain([0]).collect();
        let h = unsafe {
            windows::Win32::Storage::FileSystem::CreateFileW(
                windows::core::PCWSTR(w.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_GENERIC_READ.0 | windows::Win32::Storage::FileSystem::DELETE.0,
                windows::Win32::Storage::FileSystem::FILE_SHARE_READ,
                None,
                windows::Win32::Storage::FileSystem::OPEN_EXISTING,
                windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .expect("open staged file");
        let owned = crate::clear_offline::OwnedHandle(h);
        let info = crate::clear_offline::handle_file_info(owned.0).expect("file info");
        assert_eq!(info.nNumberOfLinks, 2, "expected nNumberOfLinks == 2");
        let fid = (info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow);
        let sids = crate::clear_offline::CallerSids::current().expect("sids");

        assert_eq!(
            win_impl::verify_locked_hash_and_rewind(owned.0, fid, payload.len() as u64, &file_path, &good_hash, &sids),
            Err(InAppUpdateError::StagingFailed),
            "hard-linked staged file (nNumberOfLinks == 2) must fail with StagingFailed"
        );

        let _ = crate::clear_offline::mark_delete(owned.0);
        drop(owned);
        drop(staging);
        let _ = std::fs::remove_dir_all(&base);
    }
}
