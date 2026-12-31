//! `bopomola-settings`, the Linux settings program (docs/spec/linux.md §10; LINUX-C7 §2.1, §2.2, §2.5 item 1): one libadwaita
//! window with the pages of the macOS settings window (macos/Sources/Shanjie/SettingsWindow.swift). Every change is written at
//! once through `bopomola-settings-file` (no 套用 button); the engine reloads the file within about 2 s.
//!
//! Only APIs libadwaita 1.1 / GTK 4.6 already have (Ubuntu 22.04). This is enforced by the build, not by a list here:
//! Cargo.toml enables only the `v1_1` feature of the libadwaita crate and `v4_6` of gtk4, and those crates compile an API
//! newer than the enabled version only behind a newer feature, so using one fails to build; their system-deps metadata
//! requires libadwaita >= 1.1 and GTK >= 4.6 at link time. Row titles and subtitles are parsed as Pango markup (there is no
//! way to turn that off in 1.1), so every one is escaped ([`esc`]).
//!
//! Inputs: after refusing root/set-uid, only 0 arguments (starts the GUI with `run_with_args(&["bopomola-settings"])`; no
//! `HANDLES_OPEN`) or a single literal `--version` (prints the build version and exits 0) are accepted; any other argument
//! prints usage and exits 2. No application action is exported, and no environment variable is read directly here
//! (`XDG_CONFIG_HOME` / `HOME` for settings and `XDG_RUNTIME_DIR` / `XDG_DATA_HOME` for clearing learned memory and for the words the user
//! added are read by `bopomola-settings-file`). Never as root or set-uid. It writes no core file: the list of those words is in its memory while it is open.

use adw::prelude::*;
use bopomola_settings_file as sf;
use gtk::{gio, glib};
use shanjie_win_proto::settings::{self as ws, Settings};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::path::Path;
use std::rc::Rc;

mod inspect;
mod reading_keys;
mod user_words;

const APP_ID: &str = "dev.bopomola.Settings";
/// Wide enough for the six pages in the title bar instead of below the page (measured: from about 900 on with libadwaita 1.5), and still inside a 1024 × 768
/// desktop with a dock.
const WINDOW_SIZE: (i32, i32) = (920, 640);
/// Of the field to try typing in: a sentence, and the button that clears it.
const TRY_WIDTH_CHARS: i32 = 28;
/// Labels for `Layout` 0..=3 (index is the stored `Layout` ID; layout 2 is Shuangpin).
const LAYOUT_LABELS: &[&str] = &["標準", "倚天", "雙拼", "漢語拼音"];
/// Built-in Double Pinyin schemes (`0` Microsoft, `1` GB/T 34947-2017).
const SHUANGPIN_BUILTIN_LABELS: &[&str] = &["微軟雙拼", "國標雙拼"];
/// All Double Pinyin choices when a valid custom scheme is installed (`2` custom).
const SHUANGPIN_ALL_LABELS: &[&str] = &["微軟雙拼", "國標雙拼", "自訂"];
/// Format-neutral note for custom Double Pinyin import (LINUX-W2-PARITY §3.4).
const SHUANGPIN_NOTE: &str = "可匯入雙拼 JSON、INI、YAML 或善解 JSON 方案檔（64 KB 以內）。切回內建方案時保留匯入的檔案；按「恢復預設」才刪除並改回微軟雙拼。";
/// Note for `EnglishLowerFirst` (docs/spec/english-mixed.md §4.8): macOS `SettingsModel.englishLowerFirstNote`, and what key scheme 1 does instead.
const ENGLISH_LOWER_FIRST_NOTE: &str = "按 Shift＋字母開始打英文時，第一個字母顯示並送出小寫（例如 bug）。同一段英文裡還有別的大寫就不變（例如 API）；GitHub、macOS 這類寫法和 K書、T恤 也不受影響。組字區有字時按 Shift＋字母，如果是插入一個大寫字母（微軟注音按鍵習慣，或「組字中按 Shift＋字母」這樣選），就不受這個設定影響。";
/// Note for `EnglishRawPreedit`, matching macOS `SettingsModel.englishRawPreeditNote`.
const ENGLISH_RAW_PREEDIT_NOTE: &str = "先顯示英文字母，聲調鍵與空白鍵仍照原規則判斷中英文；不改變選字；Backspace 一次刪一個畫面上的按鍵。Enter 或離開輸入欄位時送出畫面上的文字。";
/// Note for `CandidateForward` (docs/spec/keys-and-composition.md §6.1).
const CANDIDATE_FORWARD_NOTE: &str = "按空白鍵或 ↓ 選字時，從游標右邊的字開始列候選（同微軟注音按鍵習慣的 ↓）；游標在句尾時選最後一個字。例如「你｜好」會選「好」。僅適用於標準／倚天注音排列的 Mac 或新酷音按鍵習慣。";
/// Subtitle when `CandidateForward` is disabled because `Layout >= 2` (Shuangpin / Hanyu Pinyin).
const CANDIDATE_FORWARD_DISABLED_LAYOUT: &str = "雙拼與漢語拼音不使用此設定";
/// Subtitle when `CandidateForward` is disabled because `KeyScheme == 1` (Microsoft Zhuyin).
const CANDIDATE_FORWARD_DISABLED_MS: &str = "微軟注音按鍵習慣的 ↓ 已固定從游標右側選字";
/// Labels for `SelectionKeys` 0..=1 (index is the stored value).
const SELECTION_KEYS_LABELS: &[&str] = &["1 2 3 4 5 6 7 8 9", "A S D F G H J K L"];
/// Note for `SelectionKeys` (docs/spec/keys-and-composition.md §4.1.6; docs/spec/linux.md §10.2).
const SELECTION_KEYS_NOTE: &str = "候選窗開著，或按 Tab 進入預測列後，也可以用 A S D F G H J K L 選第 1 到 9 個。數字鍵照樣能選。候選窗開著時，這九個鍵不能直接接著打注音，要先選完或按 Esc。雙拼與漢語拼音不使用此設定。";
/// Subtitle when `SelectionKeys` is disabled because `Layout >= 2` (Shuangpin / Hanyu Pinyin).
const SELECTION_KEYS_DISABLED_LAYOUT: &str = "雙拼與漢語拼音不使用此設定";
/// Fixed zh-TW status/error messages (R2: never include paths, file names, byte counts, or OS errno).
const ERR_IMPORT_READ: &str = "無法讀取這個檔案。";
const ERR_IMPORT_SIZE: &str = "檔案必須在 64 KB 以內，而且不能是空的。";
const ERR_IMPORT_INVALID: &str = "這個檔案不是可用的雙拼方案。";
const ERR_IMPORT_STORE: &str = "無法存取方案檔，請再試一次。";
const ERR_RESET_PARTIAL: &str = "已改回微軟雙拼，但自訂方案檔沒有全部刪除。";
/// What is asked before the learned memory is cleared.
const CLEAR_LEARNING_BODY: &str = "這會刪除你在善解裡改選過的字詞、預測列選取與學到的新詞。自訂詞會留著。";
const MSG_CLEAR_OK: &str = "已清除選字記憶。";
const MSG_CLEAR_BUSY: &str = "輸入法正在使用中，請稍後再試。";
const MSG_CLEAR_FAIL: &str = "有檔案沒有刪掉，請再試一次。";
const MSG_DIAG_EMPTY: &str = "目前沒有可複製的診斷紀錄。";
const MSG_DIAG_NO_ENGINE: &str = "找不到執行中的善解輸入法引擎。";
const MSG_DIAG_READ_FAIL: &str = "無法讀取診斷紀錄，請再試一次。";
const MSG_DIAG_COPIED: &str = "已複製診斷紀錄。";
const MSG_DIAG_CHANGED: &str = "診斷紀錄已變更，未複製。";
const MSG_DIAG_VERIFY_FAIL: &str = "無法確認診斷紀錄狀態，未複製。";
const MSG_DIAG_CLIPBOARD_FAIL: &str = "無法存取剪貼簿，未複製。";
/// Note for `ProfileMode`: only the fcitx5 entry knows the app (docs/spec/linux.md §7.6, `linux/engine/src/chat_apps.rs`).
const PROFILE_NOTE: &str = "「依 App 自動」在 fcitx5 下，常見的聊天 App（例如 Discord、Telegram、LINE）用聊天設定，其他 App 用書面設定。IBus 認不出 App，一律用書面設定。";
/// Note for `CjkSpacing` (docs/spec/english-mixed.md §9, §11; docs/spec/linux.md §10.2).
const CJK_SPACING_NOTE: &str = "在漢字和半形英文、數字之間自動加一個空格（俗稱「盤古之白」）。只改善解送出的文字；不讀取前文，終端機與隱私欄位不自動補空格（fcitx5 另自動排除常見程式碼編輯器）。";
/// Note for `SimplifiedOutput` (docs/spec/linux.md §10.2).
const SIMPLIFIED_OUTPUT_NOTE: &str = "送出文字時以 OpenCC 詞組表轉成簡體中文；組字、候選字與選字記憶維持繁體。也可用 Ctrl+Alt+G 隨時切換。";
/// Note for `BrowserFirstSyllable` (docs/spec/prediction.md §9; docs/spec/linux.md §10.2).
const BROWSER_FIRST_SYLLABLE_NOTE: &str = "在 Chromium／Firefox 等瀏覽器裡，第一個字不顯示預測列（避免部分版本把預測列擺到視窗左上角）。Linux 僅在 fcitx5 生效（IBus 認不出 App）；開啟「可省略韻母」時不作用。";
/// Subtitle when `BrowserFirstSyllable` is disabled because `Layout >= 2`.
const BROWSER_FIRST_SYLLABLE_DISABLED_LAYOUT: &str = "雙拼與漢語拼音不使用此設定";
/// Subtitle when `BrowserFirstSyllable` is disabled because `Prediction == false`.
const BROWSER_FIRST_SYLLABLE_DISABLED_PREDICTION: &str = "「即時預測」關閉時不使用此設定";
/// Note for `Abbreviation` (docs/spec/prediction.md; docs/spec/linux.md §10.2).
const ABBREVIATION_NOTE: &str = "只打聲母、不打聲調也能從預測列選詞，例如：\nㄇ ㄊ → 明天\nㄇ ㄅ ㄈ → 沒辦法\nㄗㄨㄟ ㄐㄧㄣ → 最近\n開著時中英混打不作用。";
/// Note for learning memory status row (docs/spec/linux.md §10.2).
const LEARNING_STATUS_NOTE: &str = "密碼與隱私欄位會自動暫停學習；若另有工作階段持有鎖檔或資料夾不可用，將自動退回本次工作階段暫存。";
/// Note for `DiagLog` (docs/spec/linux.md §10.2).
const DIAG_LOG_NOTE: &str = "只存在本機記憶體中，不會寫入磁碟或自動送出。僅記錄設定重載與中英切換等狀態事件，不記你打的字、候選字、路徑或 App 名稱。切換開關時會立刻清空紀錄。";
/// Labels for `PunctLayout` 0..=3 (index is the stored `PunctLayout` ID).
const PUNCT_LAYOUT_LABELS: &[&str] = &["macOS 注音", "小麥注音", "新酷音", "拼音／雙拼"];
/// The key-habit details (docs/spec/keys-and-composition.md §4.1.5; docs/spec/linux.md §10.2). Each list's item index is the stored value; 0 follows the habit,
/// and the row's subtitle says what that is now.
const FOLLOW_LABEL: &str = "跟隨按鍵習慣";
const ALL_FOLLOW_LABEL: &str = "全部跟隨按鍵習慣";
const SHIFT_PUNCT_LABELS: &[&str] = &[FOLLOW_LABEL, "全形"];
const CTRL_PUNCT_LABELS: &[&str] = &[FOLLOW_LABEL, "開啟", "關閉"];
const BACKTICK_LABELS: &[&str] = &[FOLLOW_LABEL, "輸入間隔號「·」", "下一個鍵打全形", "開啟特殊符號表"];
const SHIFT_LETTER_LABELS: &[&str] = &[FOLLOW_LABEL, "插入大寫字母", "開始打英文"];
const SHIFT_PUNCT_NOTE: &str = "微軟注音按鍵習慣下，Shift＋符號鍵打出半形。選「全形」就打出全形，例如 Shift+, 是「，」、Shift+/ 是「？」；標點照「標點排列」的 macOS 注音或小麥注音（選別的時照 macOS 注音），那個排列沒有的鍵仍是半形。";
const SHIFT_PUNCT_DISABLED_SCHEME: &str = "這個按鍵習慣本來就打全形；要半形請用「部分符號使用半形」";
const CTRL_PUNCT_NOTE: &str = "Ctrl 加 , . ; ' [ ] 打出「，。；、【】」，Ctrl+Shift 加 1 / ; [ ] 打出「！？：｛｝」。開啟時，中文狀態下這些組合鍵不再交給 App；fcitx5 組字區空時單按 Ctrl+; 仍保留給剪貼簿。";
const BACKTICK_NOTE: &str = "只在中文狀態有作用。「輸入間隔號」：「部分符號使用半形」開著並勾了 ` 時，打出的是半形 `。「下一個鍵打全形」：先按 `，再按數字或符號鍵，例如 ` 1 是「１」、` ' 是「、」。「開啟特殊符號表」：用方向鍵、數字鍵或滑鼠選分類和符號，按 Esc 或 Backspace 關閉；新酷音習慣另可用 Ctrl+0、Ctrl+1 開啟，選別的作法時這兩個鍵也一起停用。";
const SHIFT_LETTER_NOTE: &str = "組字區有字時按 Shift＋字母：「插入大寫字母」只插入那一個字母，「開始打英文」從那個字母開始打一段英文。中英混打關著、可省略韻母開著，或用倚天排列時，不能在組字中打英文：微軟注音按鍵習慣插入大寫字母，其他按鍵習慣送出組字區的字、字母交給 App。組字區空白時不受這個設定影響。";
/// Subtitle of the details Double Pinyin and Hanyu Pinyin have their own rules for.
const DETAIL_DISABLED_LAYOUT: &str = "雙拼與漢語拼音不使用此設定";
/// Shown when a choice would leave the everyday marks without a key, and when a new key habit does.
const MARKS_REFUSED: &str = "微軟注音按鍵習慣下，「用 Ctrl 打全形標點」和「按 ` 時」的「下一個鍵打全形」至少要留一個，不然有些常用標點會沒有對應的按鍵。";
const MARKS_RESET: &str = "這樣搭配會讓有些常用標點沒有對應的按鍵，已把「按 ` 時」改回跟隨按鍵習慣。";
/// Labels for `SpaceBehavior` 0..=2 (index is the stored `SpaceBehavior` ID).
const SPACE_BEHAVIOR_LABELS: &[&str] = &["選字（原有規則）", "句尾送出並加空格", "插入空格"];
/// Note for `SpaceBehavior` (docs/spec/keys-and-composition.md §4.1.4; docs/spec/linux.md §10.2).
const SPACE_BEHAVIOR_NOTE: &str = "「句尾送出並加空格」在句尾把整句送出再加空格，句中則插入空格；「插入空格」留在組字區可再編輯（兩者皆改用 ↓ 選字，注音一聲與候選窗照舊）。";
/// Subtitle when `SpaceBehavior` is disabled because `Layout >= 2` (Shuangpin / Hanyu Pinyin).
const SPACE_BEHAVIOR_DISABLED_LAYOUT: &str = "雙拼與漢語拼音以空白鍵選字，不使用此設定";
/// Note for `ShiftEnterCommitOnly` on Zhuyin & Shuangpin layouts (macos/Sources/Shanjie/SettingsWindow.swift:489).
const SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT: &str = "關閉時，確認組字後，App 仍可能換行。開啟後，善解會攔下這次按鍵，讓你留在同一行繼續輸入。組字區空白時，按鍵照常交給 App。";
/// Note for `ShiftEnterCommitOnly` on Hanyu Pinyin layout (macos/Sources/Shanjie/SettingsWindow.swift:488).
const SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN: &str = "關閉時，按下會保留組字。開啟後，會把已選字和還沒轉換的拼音字母輸入到 App。組字區空白時，按鍵照常交給 App。";

/// Note for `UserWordMarking` (docs/spec/keys-and-composition.md §4.1.7; docs/spec/linux.md §10.2).
const USER_WORD_MARKING_NOTE: &str = "組字時按住 Shift 用 ← → 圈選 2 到 8 個字，再按 Enter 加進自訂詞。適用標準與倚天排列。IBus 認不出 App，在密碼管理器裡也能加入。";

fn shift_enter_commit_only_note(layout: u8) -> &'static str {
    if layout == 3 {
        SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN
    } else {
        SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT
    }
}
/// docs/spec/linux.md §10: the installed path in the IBus component's `<setup>` and both desktop files (final path: packaging,
/// LINUX-C9a2). The test below keeps the three equal.
#[cfg(test)]
const SETUP_PATH: &str = "/usr/libexec/bopomola/bopomola-settings";
/// The model list the build ships (docs/spec/models.md §1.3), read at build time: `file  sha256  name  code` per line.
const MODELS_TSV: &str = include_str!("../../../data/models.tsv");

/// The package version printed by `--version` (LINUX-C9a2 §3.4): `BOPOMOLA_VERSION` when built by packaging, else `0~dev`.
const CLI_VERSION: &str = match option_env!("BOPOMOLA_VERSION") {
    Some(v) => v,
    None => "0~dev",
};
const WEBSITE: &str = "https://bopomola.dev";
const LICENSE: &str = "Apache-2.0";
const CLI_USAGE: &str = "usage: bopomola-settings [--version]";

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    RunGui,
    PrintVersion,
    InvalidUsage,
}

/// Strictly accepts either 0 arguments (GUI) or a single literal `--version`; any other argument fails with usage (exit 2).
fn parse_cli_args<I, S>(args: I) -> CliAction
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut it = args.into_iter();
    match (it.next(), it.next()) {
        (None, _) => CliAction::RunGui,
        (Some(arg), None) if arg.as_ref() == "--version" => CliAction::PrintVersion,
        _ => CliAction::InvalidUsage,
    }
}

fn main() -> glib::ExitCode {
    if sf::running_as_root() {
        eprintln!("bopomola-settings: refusing to run as root or set-uid");
        return glib::ExitCode::FAILURE;
    }
    match parse_cli_args(std::env::args_os().skip(1)) {
        CliAction::RunGui => {
            sf::user_words::no_core_file();
            let app = adw::Application::builder().application_id(APP_ID).build();
            app.connect_activate(|app| match app.active_window() {
                Some(w) => w.present(),
                None => build(app),
            });
            app.run_with_args(&["bopomola-settings"])
        }
        CliAction::PrintVersion => {
            println!("{CLI_VERSION}");
            glib::ExitCode::SUCCESS
        }
        CliAction::InvalidUsage => {
            eprintln!("{CLI_USAGE}");
            glib::ExitCode::from(2)
        }
    }
}

/// Row titles and subtitles are markup in libadwaita 1.1.
fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

#[derive(Clone)]
struct LoadedSettings {
    base: Settings,
    extras: sf::LinuxExtras,
}

impl Deref for LoadedSettings {
    type Target = Settings;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

/// What the file says now (the engine's reader); the Linux defaults when there is no file, `None` when it is refused.
fn current() -> Option<LoadedSettings> {
    sf::file_state(sf::path().as_deref()).settings().map(|(base, extras)| LoadedSettings { base, extras })
}

/// What a change is made to: what the file says, or the defaults when it is refused, as the writer then starts a new file.
fn to_change() -> LoadedSettings {
    current().unwrap_or_else(|| {
        let (base, extras) = sf::parse_all("");
        LoadedSettings { base, extras }
    })
}

/// What 全部跟隨按鍵習慣 stores.
fn all_follow_writes(key_scheme: u8) -> Vec<(&'static str, u32)> {
    let mut v = vec![(ws::VAL_SHIFT_PUNCT, 0), (ws::VAL_SHIFT_LETTER, 0)];
    v.extend(Settings::ctrl_punct_writes(0));
    v.extend(Settings::backtick_writes(0, key_scheme));
    v
}

/// How many of the four key-habit details do not follow the key habit. Those that have no effect now count too: their rows show the stored choice, and
/// 全部跟隨按鍵習慣 resets them.
fn details_set(s: &Settings) -> usize {
    [s.shift_punct, s.ctrl_punct_choice(), s.backtick_choice(), s.shift_letter].into_iter().filter(|&choice| choice != 0).count()
}

fn details_subtitle(set: usize) -> String {
    match set {
        0 => ALL_FOLLOW_LABEL.into(),
        n => format!("已自訂 {n} 項"),
    }
}

/// What a switch stores. `UserWordMarking` has a value of its own for off: 0 follows the key habit, on Windows.
fn switch_value(name: &str, on: bool) -> u32 {
    match on {
        false if name == ws::VAL_USER_WORD_MARKING => 2,
        _ => u32::from(on),
    }
}

fn with_bit(mask: u32, bit: u32, on: bool) -> u32 {
    if on {
        mask | 1 << bit
    } else {
        mask & !(1 << bit)
    }
}

fn has_bit(mask: u32, bit: u32) -> bool {
    mask >> bit & 1 == 1
}

/// `(name, code)` of each model row; rows without four fields are skipped.
fn models(tsv: &str) -> Vec<(&str, &str)> {
    tsv.lines().filter_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        (f.len() >= 4).then(|| (f[2], f[3]))
    }).collect()
}

/// Validates raw Double Pinyin scheme bytes via the shared core validator (`1..=65536` bytes).
fn validate_shuangpin_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > sf::shuangpin::MAX_SCHEME_BYTES {
        return false;
    }
    // SAFETY: `bytes` is a live slice of `1..=MAX_SCHEME_BYTES` readable bytes for the duration of the call.
    unsafe { shanjie_core::ffi::shanjie_shuangpin_validate(bytes.as_ptr(), bytes.len()) == 0 }
}

/// Checks whether a valid custom Double Pinyin scheme is currently installed, matching the engine's fail-closed check.
/// Returns `(has_valid_custom, display_name)`.
fn custom_scheme_installed() -> (bool, Option<String>) {
    match sf::shuangpin::read_custom_scheme() {
        Ok(Some(bytes)) if validate_shuangpin_bytes(&bytes) => (true, sf::shuangpin::read_custom_name()),
        _ => (false, None),
    }
}

/// Maps `Settings.shuangpin_scheme` to the `ComboRow` item index; folds `2` back to `0` when no valid custom file exists.
fn shuangpin_selected_index(scheme: u8, has_custom: bool) -> u32 {
    match scheme {
        1 => 1,
        2 if has_custom => 2,
        _ => 0,
    }
}

/// Maps a `ComboRow` selection back to a valid `ShuangpinScheme` value, rejecting `INVALID_LIST_POSITION` and out-of-range indices.
fn shuangpin_value_from_selection(selected: u32, has_custom: bool) -> Option<u32> {
    if selected == gtk::INVALID_LIST_POSITION {
        return None;
    }
    let max = if has_custom { 2 } else { 1 };
    (selected <= max).then_some(selected)
}

/// Sensitivity and disabled-reason subtitle for `CandidateForward` (docs/spec/linux.md §10.2).
/// Enabled iff `key_scheme != 1 && layout <= 1`; `layout >= 2` takes precedence over `key_scheme == 1`.
fn candidate_forward_state(key_scheme: u8, layout: u8) -> (bool, Option<&'static str>) {
    if layout >= 2 {
        (false, Some(CANDIDATE_FORWARD_DISABLED_LAYOUT))
    } else if key_scheme == 1 {
        (false, Some(CANDIDATE_FORWARD_DISABLED_MS))
    } else {
        (true, None)
    }
}

/// What the switch of `CandidateForward` shows: the stored value, but on where the key habit always picks from the right of the cursor
/// (`CANDIDATE_FORWARD_DISABLED_MS`). Only shown: the row is insensitive there and nothing is written.
fn candidate_forward_shown(s: &Settings) -> bool {
    s.candidate_forward || candidate_forward_state(s.key_scheme, s.layout).1 == Some(CANDIDATE_FORWARD_DISABLED_MS)
}

/// Converts a GTK `ComboRow` selection index to `u8`, rejecting `gtk::INVALID_LIST_POSITION` and values `> u8::MAX`.
fn combo_selected_u8(selected: u32) -> Option<u8> {
    if selected == gtk::INVALID_LIST_POSITION {
        return None;
    }
    u8::try_from(selected).ok()
}

fn selected_u8(row: &adw::ComboRow) -> Option<u8> {
    combo_selected_u8(row.selected())
}

fn apply_candidate_forward_state(row: &adw::ActionRow, key_scheme: u8, layout: u8) {
    let (sensitive, subtitle) = candidate_forward_state(key_scheme, layout);
    row.set_sensitive(sensitive);
    row.set_subtitle(&esc(subtitle.unwrap_or("")));
}

/// Sensitivity and subtitle of the four key-habit details (docs/spec/keys-and-composition.md §4.1.5): where one has no effect, why; elsewhere, what following
/// the key habit is now.
fn shift_punct_state(key_scheme: u8, layout: u8) -> (bool, String) {
    if layout >= 2 {
        (false, DETAIL_DISABLED_LAYOUT.into())
    } else if key_scheme != 1 {
        (false, SHIFT_PUNCT_DISABLED_SCHEME.into())
    } else {
        (true, follows("半形"))
    }
}

fn ctrl_punct_state(key_scheme: u8) -> (bool, String) {
    (true, follows(CTRL_PUNCT_LABELS[if key_scheme == 1 { 1 } else { 2 }]))
}

fn backtick_state(key_scheme: u8, layout: u8) -> (bool, String) {
    if layout >= 2 {
        return (false, DETAIL_DISABLED_LAYOUT.into());
    }
    let item = match key_scheme {
        1 => 2,
        2 => 3,
        _ => 1,
    };
    (true, follows(BACKTICK_LABELS[item]))
}

/// ETen has no English run inside a composition, so there `開始打英文` is what following is. One short line: the choice beside it is cut off when this
/// needs the width, and the exceptions are in `SHIFT_LETTER_NOTE`.
fn shift_letter_state(key_scheme: u8, layout: u8) -> (bool, String) {
    match (key_scheme, layout) {
        (_, 2..) => (false, DETAIL_DISABLED_LAYOUT.into()),
        (1, _) => (true, follows(SHIFT_LETTER_LABELS[1])),
        (_, 1) => (true, follows("先送出組字區的字")),
        _ => (true, follows(SHIFT_LETTER_LABELS[2])),
    }
}

fn follows(what: &str) -> String {
    format!("{FOLLOW_LABEL}時：{what}")
}

/// Sensitivity and disabled-reason subtitle for `SpaceBehavior` (docs/spec/linux.md §10.2).
/// Enabled iff `layout <= 1` (Standard / ETen Zhuyin; disabled on Shuangpin `2` and Hanyu Pinyin `3`).
fn space_behavior_state(layout: u8) -> (bool, Option<&'static str>) {
    if layout >= 2 {
        (false, Some(SPACE_BEHAVIOR_DISABLED_LAYOUT))
    } else {
        (true, None)
    }
}

fn apply_space_behavior_state(row: &adw::ComboRow, layout: u8) {
    let (sensitive, subtitle) = space_behavior_state(layout);
    row.set_sensitive(sensitive);
    row.set_subtitle(&esc(subtitle.unwrap_or("")));
}

/// Sensitivity and disabled-reason subtitle for `SelectionKeys` (docs/spec/linux.md §10.2). Every key scheme uses it.
fn selection_keys_state(layout: u8) -> (bool, Option<&'static str>) {
    if layout >= 2 {
        (false, Some(SELECTION_KEYS_DISABLED_LAYOUT))
    } else {
        (true, None)
    }
}

/// The same for `UserWordMarking`: Double Pinyin and Hanyu Pinyin have no cursor in the composition.
fn user_word_marking_state(layout: u8) -> (bool, Option<&'static str>) {
    if layout >= 2 {
        (false, Some(DETAIL_DISABLED_LAYOUT))
    } else {
        (true, None)
    }
}

fn apply_selection_keys_state(row: &adw::ComboRow, layout: u8) {
    let (sensitive, subtitle) = selection_keys_state(layout);
    row.set_sensitive(sensitive);
    row.set_subtitle(&esc(subtitle.unwrap_or("")));
}

/// Sensitivity and disabled-reason subtitle for `BrowserFirstSyllable` (docs/spec/linux.md §10.2).
/// Enabled iff `layout <= 1 && prediction`; `layout >= 2` takes precedence over `!prediction`.
fn browser_first_syllable_state(layout: u8, prediction: bool) -> (bool, Option<&'static str>) {
    if layout >= 2 {
        (false, Some(BROWSER_FIRST_SYLLABLE_DISABLED_LAYOUT))
    } else if !prediction {
        (false, Some(BROWSER_FIRST_SYLLABLE_DISABLED_PREDICTION))
    } else {
        (true, None)
    }
}

fn apply_browser_first_syllable_state(row: &adw::ActionRow, layout: u8, prediction: bool) {
    let (sensitive, subtitle) = browser_first_syllable_state(layout, prediction);
    row.set_sensitive(sensitive);
    row.set_subtitle(&esc(subtitle.unwrap_or("")));
}

/// Fixed zh-TW status line for the learning memory status row (all 6 `LearningStatus` variants; R2).
fn learning_status_text(st: sf::status::LearningStatus) -> &'static str {
    match st {
        sf::status::LearningStatus::Ok => "運作正常",
        sf::status::LearningStatus::Unavailable => "本次工作階段暫存（無法持久化）",
        sf::status::LearningStatus::CannotSave => "上次儲存失敗，請檢查本機存取權限",
        sf::status::LearningStatus::NotReady => "輸入法引擎載入中",
        sf::status::LearningStatus::NotRunning => "尚未連線到執行中的善解輸入法引擎",
        sf::status::LearningStatus::UnsafeRuntime => "無法確認執行期狀態（權限或通訊異常）",
    }
}

fn sync_copy_btn(btn: &gtk::Button, diag_on: bool, busy: bool) {
    btn.set_sensitive(diag_on && !busy);
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ImportOutcome {
    /// Stored; `replaced`: `settings.conf` was started anew for it, without the other settings.
    Ok { replaced: bool },
    Read,
    Size,
    Invalid,
    /// Not stored; the line to show when `settings.conf` is why.
    Store(Option<&'static str>),
}

/// Blocking import pipeline executed off the GTK main thread (read -> validate -> atomic store).
fn run_import(path: &Path) -> ImportOutcome {
    let (bytes, clean_name) = match sf::shuangpin::read_import_source(path) {
        Ok(v) => v,
        Err(sf::shuangpin::ImportReadError::Unreadable) => return ImportOutcome::Read,
        Err(sf::shuangpin::ImportReadError::Size) => return ImportOutcome::Size,
    };
    if !validate_shuangpin_bytes(&bytes) {
        return ImportOutcome::Invalid;
    }
    match sf::shuangpin::store_custom_scheme(&bytes, clean_name.as_deref()) {
        Ok(replaced) => ImportOutcome::Ok { replaced },
        Err(e) => ImportOutcome::Store(e.settings_message()),
    }
}

type Refresh = Box<dyn Fn(&LoadedSettings)>;

struct Ctx {
    win: adw::PreferencesWindow,
    /// What the widgets were last set from; they stay on it while the file is refused.
    shown: RefCell<LoadedSettings>,
    /// The refused file has been reported; cleared when it reads again, so one refusal gives one toast.
    refusal_told: Cell<bool>,
    /// True while widgets are set from the file, so their handlers do not write it back.
    syncing: Cell<bool>,
    /// True while a Double Pinyin import dialog, background import, or reset is in progress.
    import_busy: Cell<bool>,
    /// True while the clear-learning confirmation dialog or background clear is in progress.
    clear_busy: Cell<bool>,
    /// True while fetching diagnostics or displaying the diagnostic preview window (`SEC-02`).
    diag_busy: Cell<bool>,
    /// Single-flight coalescing flag for background learning-status probes (`SEC-06`).
    status_probing: Cell<bool>,
    /// Set when another learning-status refresh is requested while a probe is in flight (`SEC-06`).
    status_dirty: Cell<bool>,
    /// Monotonic generation guarding against out-of-order learning-status updates (`SEC-06`).
    status_gen: Cell<u64>,
    /// Whether the Double Pinyin `ComboRow` currently offers the `"自訂"` item.
    shuangpin_has_custom: Cell<bool>,
    /// Whether a sanitized custom scheme display name is currently available to show.
    shuangpin_has_name: Cell<bool>,
    /// Strong reference to the active `FileChooserNative` until its response handler completes.
    #[allow(deprecated)]
    chooser: RefCell<Option<gtk::FileChooserNative>>,
    /// Strong reference to the active clear-learning `MessageDialog` until its response handler completes.
    #[allow(deprecated)]
    clear_dialog: RefCell<Option<gtk::MessageDialog>>,
    /// Strong reference to the active diagnostic preview window until closed (`SEC-02`).
    diag_dialog: RefCell<Option<gtk::Window>>,
    /// Top status row on the `選字記憶` page updated asynchronously by `refresh_learning_status`.
    status_row: RefCell<Option<adw::ActionRow>>,
    /// Shared subpage transition guard coordinating `自訂詞` and `詞彙排序查詢` on `win`.
    subpages: Rc<Subpages>,
    refresh: RefCell<Vec<Refresh>>,
    monitor: RefCell<Option<gio::FileMonitor>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubpageKind {
    UserWords,
    Inspect,
}

#[derive(Default)]
pub(crate) struct Subpages {
    slot: RefCell<sf::user_words::SubpageSlot<SubpageKind>>,
    openers: RefCell<Vec<(SubpageKind, Rc<dyn Fn()>)>>,
}

impl Subpages {
    pub(crate) fn register(&self, kind: SubpageKind, open: impl Fn() + 'static) {
        self.openers.borrow_mut().push((kind, Rc::new(open)));
    }

    pub(crate) fn try_open(&self, kind: SubpageKind) -> bool {
        self.slot.borrow_mut().open(kind)
    }

    pub(crate) fn close(&self, kind: SubpageKind) {
        self.slot.borrow_mut().close(kind);
    }

    pub(crate) fn left(self: &Rc<Self>, kind: SubpageKind) {
        if let Some(next) = self.slot.borrow_mut().left(kind) {
            let me = self.clone();
            glib::idle_add_local_once(move || me.dispatch(next));
        }
    }

    fn dispatch(&self, kind: SubpageKind) {
        let opener = self.openers.borrow().iter().find(|(k, _)| *k == kind).map(|(_, f)| f.clone());
        if let Some(f) = opener {
            f();
        }
    }
}

#[derive(Clone)]
struct ShuangpinUi {
    scheme_row: adw::ComboRow,
    name_row: adw::ActionRow,
    action_row: adw::ActionRow,
    import_btn: gtk::Button,
    reset_btn: gtk::Button,
}

impl ShuangpinUi {
    fn set_busy(&self, cx: &Ctx, busy: bool) {
        cx.import_busy.set(busy);
        self.scheme_row.set_sensitive(!busy);
        self.import_btn.set_sensitive(!busy);
        self.reset_btn.set_sensitive(!busy);
    }

    fn set_visible(&self, is_sp: bool, has_name: bool) {
        self.scheme_row.set_visible(is_sp);
        self.name_row.set_visible(is_sp && has_name);
        self.action_row.set_visible(is_sp);
    }
}

impl Ctx {
    /// Writes one changed name over what the file holds now (LINUX-C7 §2.3 item 5); on failure says why and shows the file.
    fn save(self: &Rc<Self>, name: &str, value: u32) {
        self.save_all(&[(name, value)]);
    }

    /// One write of the file with every change; whether it was written.
    fn save_all(self: &Rc<Self>, changes: &[(&str, u32)]) -> bool {
        if self.syncing.get() {
            return false;
        }
        // With content the reader refuses, the writer starts a new file that holds these changes alone. The widgets still show the old
        // settings then, so they are set again and the user is told.
        match sf::write_reporting(changes) {
            Ok(true) => {
                self.win.add_toast(adw::Toast::new(sf::REPLACED_MESSAGE));
                self.reload();
            }
            Ok(false) => {}
            Err(e) => {
                self.win.add_toast(adw::Toast::new(e.message()));
                self.reload();
                return false;
            }
        }
        true
    }

    /// Saves a choice of the Ctrl marks or of the backtick, or puts the row back and says why (docs/spec/keys-and-composition.md §4.1.5).
    fn save_if_marks_stay(self: &Rc<Self>, changes: &[(&str, u32)], marks_reachable: bool) {
        if marks_reachable {
            self.save_all(changes);
        } else {
            self.win.add_toast(adw::Toast::new(MARKS_REFUSED));
            self.reload();
        }
    }

    /// After a new key habit or layout: when it leaves the everyday marks without a key, the backtick goes back to following the habit.
    fn settle_details(self: &Rc<Self>) {
        let Some(s) = current() else { return self.reload() };
        if !ws::marks_reachable(s.key_scheme, s.layout, s.ctrl_punct_choice(), s.backtick_choice())
            && self.save_all(&Settings::backtick_writes(0, s.key_scheme))
        {
            self.win.add_toast(adw::Toast::new(MARKS_RESET));
        }
        self.reload();
    }

    /// Sets the widgets from the file. A refused file is reported and they go back to the last settings read (the engine keeps
    /// its own too).
    fn reload(self: &Rc<Self>) {
        match current() {
            Some(s) => {
                self.shown.replace(s);
                self.refusal_told.set(false);
            }
            None => {
                if !self.refusal_told.replace(true) {
                    self.win.add_toast(adw::Toast::new(sf::REFUSED_MESSAGE));
                }
            }
        }
        // A copy: a handler that runs while the widgets are set must not find `shown` borrowed.
        let s = self.shown.borrow().clone();
        self.syncing.set(true);
        for r in self.refresh.borrow().iter() {
            r(&s);
        }
        self.syncing.set(false);
        self.refresh_learning_status();
    }

    /// Single-flight coalesced + generation-guarded off-thread learning-status refresh (`SEC-06`).
    fn refresh_learning_status(self: &Rc<Self>) {
        let next_gen = self.status_gen.get().wrapping_add(1);
        self.status_gen.set(next_gen);
        if self.status_probing.get() {
            self.status_dirty.set(true);
            return;
        }
        self.status_probing.set(true);
        self.status_dirty.set(false);
        let me = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let mut cur_gen = next_gen;
            loop {
                let st = gio::spawn_blocking(sf::status::probe_learning_status)
                    .await
                    .unwrap_or(sf::status::LearningStatus::UnsafeRuntime);
                if me.status_gen.get() == cur_gen {
                    if let Some(row) = me.status_row.borrow().as_ref() {
                        row.set_subtitle(&esc(learning_status_text(st)));
                    }
                }
                if me.status_dirty.replace(false) {
                    cur_gen = me.status_gen.get();
                    continue;
                }
                me.status_probing.set(false);
                break;
            }
        });
    }

    fn on_refresh(&self, f: impl Fn(&LoadedSettings) + 'static) {
        self.refresh.borrow_mut().push(Box::new(f));
    }

    fn row(title: &str) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_title(&esc(title));
        row
    }

    fn switch_with_widget(
        self: &Rc<Self>,
        group: &adw::PreferencesGroup,
        title: &str,
        name: &'static str,
        get: fn(&LoadedSettings) -> bool,
    ) -> (adw::ActionRow, gtk::Switch) {
        let row = Self::row(title);
        let sw = gtk::Switch::new();
        sw.set_valign(gtk::Align::Center);
        row.add_suffix(&sw);
        row.set_activatable_widget(Some(&sw));
        let me = self.clone();
        sw.connect_active_notify(move |sw| me.save(name, switch_value(name, sw.is_active())));
        let sw_r = sw.clone();
        self.on_refresh(move |s| sw_r.set_active(get(s)));
        group.add(&row);
        (row, sw)
    }

    fn switch(self: &Rc<Self>, group: &adw::PreferencesGroup, title: &str, name: &'static str, get: fn(&LoadedSettings) -> bool) -> adw::ActionRow {
        self.switch_with_widget(group, title, name, get).0
    }

    /// A choice whose item index is the stored value.
    fn combo(self: &Rc<Self>, group: &adw::PreferencesGroup, title: &str, items: &[&str], name: &'static str, get: fn(&LoadedSettings) -> u8) -> adw::ComboRow {
        let row = adw::ComboRow::new();
        row.set_title(&esc(title));
        row.set_model(Some(&gtk::StringList::new(items)));
        let me = self.clone();
        row.connect_selected_notify(move |r| {
            let sel = r.selected();
            if sel != gtk::INVALID_LIST_POSITION {
                me.save(name, sel);
            }
        });
        let r = row.clone();
        self.on_refresh(move |s| r.set_selected(u32::from(get(s))));
        group.add(&row);
        row
    }

    /// A key-habit detail: a choice with its note and a subtitle that follows the key habit and the layout. `on_choice` gives it its action.
    fn detail(
        self: &Rc<Self>,
        group: &adw::PreferencesGroup,
        title: &str,
        items: &[&str],
        note: &str,
        get: fn(&LoadedSettings) -> u8,
        state: fn(&LoadedSettings) -> (bool, String),
    ) -> adw::ComboRow {
        let row = adw::ComboRow::new();
        row.set_title(&esc(title));
        row.set_model(Some(&gtk::StringList::new(items)));
        info(&row, note);
        let r = row.clone();
        self.on_refresh(move |s| {
            r.set_selected(u32::from(get(s)));
            let (sensitive, subtitle) = state(s);
            r.set_sensitive(sensitive);
            r.set_subtitle(&esc(&subtitle));
        });
        group.add(&row);
        row
    }

    /// `f` with the item the user chose in the detail `row`; not while the page itself sets it. Then the page is set again, for the row that counts the
    /// details.
    fn on_choice(self: &Rc<Self>, row: &adw::ComboRow, f: impl Fn(&Rc<Self>, u32) + 'static) {
        let me = self.clone();
        row.connect_selected_notify(move |r| {
            let sel = r.selected();
            if !me.syncing.get() && sel != gtk::INVALID_LIST_POSITION {
                f(&me, sel);
                me.reload();
            }
        });
    }

    /// One bit of a mask setting, as a box to tick in a long list.
    fn bit(self: &Rc<Self>, title: &str, name: &'static str, bit: u32, get: fn(&LoadedSettings) -> u32) -> adw::ActionRow {
        let row = Self::row(title);
        let cb = gtk::CheckButton::new();
        cb.set_valign(gtk::Align::Center);
        row.add_prefix(&cb);
        row.set_activatable_widget(Some(&cb));
        let me = self.clone();
        cb.connect_toggled(move |cb| me.save_bit(name, bit, get, cb.is_active()));
        self.on_refresh(move |s| cb.set_active(has_bit(get(s), bit)));
        row
    }

    /// One bit of a mask setting, as a switch that looks like those of `switch`.
    fn bit_switch(self: &Rc<Self>, group: &adw::PreferencesGroup, title: &str, name: &'static str, bit: u32, get: fn(&LoadedSettings) -> u32) -> adw::ActionRow {
        let row = Self::row(title);
        let sw = gtk::Switch::new();
        sw.set_valign(gtk::Align::Center);
        row.add_suffix(&sw);
        row.set_activatable_widget(Some(&sw));
        let me = self.clone();
        sw.connect_active_notify(move |sw| me.save_bit(name, bit, get, sw.is_active()));
        self.on_refresh(move |s| sw.set_active(has_bit(get(s), bit)));
        group.add(&row);
        row
    }

    /// The mask is re-read from the file at the click, so only this bit changes. With a refused file there is no mask to change: nothing is written and the
    /// widget goes back.
    fn save_bit(self: &Rc<Self>, name: &str, bit: u32, get: fn(&LoadedSettings) -> u32, on: bool) {
        if self.syncing.get() {
            return;
        }
        match current() {
            Some(s) => self.save(name, with_bit(get(&s), bit, on)),
            None => {
                self.win.add_toast(adw::Toast::new(sf::REFUSED_NOT_SAVED_MESSAGE));
                self.refusal_told.set(true);
                self.reload();
            }
        }
    }
}

/// The second level (ⓘ): a flat button opening a popover with the note, and the label of the note. `title` is what the note is about, as markup like the
/// title of a row; a screen reader and the tooltip say 「…的說明」. The name goes through a builder, as in `user_words::icon_button`.
fn info_button(title: &str, note: &str) -> (gtk::MenuButton, gtk::Label) {
    let label = gtk::Label::new(Some(note));
    label.set_wrap(true);
    label.set_max_width_chars(40);
    label.set_margin_top(6);
    label.set_margin_bottom(6);
    label.set_margin_start(6);
    label.set_margin_end(6);
    let pop = gtk::Popover::new();
    pop.set_child(Some(&label));
    let b: gtk::MenuButton = gtk::Builder::from_string(&info_button_ui(title)).object("b").expect("the button of the text above");
    b.set_valign(gtk::Align::Center);
    b.add_css_class("flat");
    b.set_popover(Some(&pop));
    (b, label)
}

/// The markup of a title is also right as the text of this XML.
fn info_button_ui(title: &str) -> String {
    format!(
        r#"<interface><object class="GtkMenuButton" id="b"><property name="icon-name">dialog-information-symbolic</property><property name="tooltip-text">{title}的說明</property><accessibility><property name="label">{title}的說明</property></accessibility></object></interface>"#
    )
}

/// `info_button` at the end of a row that has its title, returning its label for dynamic text updates.
fn info_label(row: &impl IsA<adw::ActionRow>, note: &str) -> gtk::Label {
    let (b, label) = info_button(&row.upcast_ref::<adw::ActionRow>().title(), note);
    row.add_suffix(&b);
    label
}

/// `info_button` with a fixed note.
fn info(row: &impl IsA<adw::ActionRow>, note: &str) {
    let _ = info_label(row, note);
}

/// Asks before something is deleted for good: `yes` or 取消, which is the default. The caller connects the response, keeps the dialog and presents it.
#[allow(deprecated)]
fn deletion_dialog(win: &adw::PreferencesWindow, title: &str, body: &str, yes: &str) -> gtk::MessageDialog {
    let dlg = gtk::MessageDialog::new(
        Some(win),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        title,
    );
    dlg.set_modal(true);
    dlg.set_secondary_text(Some(body));
    dlg.add_button("取消", gtk::ResponseType::Cancel);
    dlg.add_button(yes, gtk::ResponseType::Accept).add_css_class("destructive-action");
    dlg.set_default_response(gtk::ResponseType::Cancel);
    dlg
}

fn page(win: &adw::PreferencesWindow, title: &str, icon: &str) -> adw::PreferencesPage {
    let p = adw::PreferencesPage::new();
    p.set_title(title);
    p.set_icon_name(Some(icon));
    win.add(&p);
    p
}

fn group(page: &adw::PreferencesPage, title: &str) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    g.set_title(title);
    page.add(&g);
    g
}

fn build(app: &adw::Application) {
    let win = adw::PreferencesWindow::new();
    win.set_application(Some(app));
    win.set_title(Some("善解設定"));
    win.set_search_enabled(false);
    win.set_default_size(WINDOW_SIZE.0, WINDOW_SIZE.1);
    let (base, extras) = sf::parse_all("");
    let cx = Rc::new(Ctx {
        win: win.clone(),
        shown: RefCell::new(LoadedSettings { base, extras }),
        refusal_told: Cell::new(false),
        syncing: Cell::new(false),
        import_busy: Cell::new(false),
        clear_busy: Cell::new(false),
        diag_busy: Cell::new(false),
        status_probing: Cell::new(false),
        status_dirty: Cell::new(false),
        status_gen: Cell::new(0),
        shuangpin_has_custom: Cell::new(false),
        shuangpin_has_name: Cell::new(false),
        chooser: RefCell::new(None),
        clear_dialog: RefCell::new(None),
        diag_dialog: RefCell::new(None),
        status_row: RefCell::new(None),
        subpages: Rc::default(),
        refresh: RefCell::new(Vec::new()),
        monitor: RefCell::new(None),
    });

    // 一般
    let p = page(&win, "一般", "input-keyboard-symbolic");
    let g = group(&p, "鍵盤");
    let key_scheme_row = cx.combo(&g, "按鍵習慣", &["Mac", "微軟注音", "新酷音"], ws::VAL_KEY_SCHEME, |s| s.key_scheme);
    let layout_row = cx.combo(&g, "鍵盤排列", LAYOUT_LABELS, ws::VAL_LAYOUT, |s| s.layout);

    // 雙拼方案列（僅在 Layout == 2 時顯示；切換 Layout 時立即更新可見性）
    let sp_scheme_row = adw::ComboRow::new();
    sp_scheme_row.set_title(&esc("雙拼方案"));
    sp_scheme_row.set_model(Some(&gtk::StringList::new(SHUANGPIN_BUILTIN_LABELS)));
    g.add(&sp_scheme_row);

    let sp_name_row = Ctx::row("");
    sp_name_row.set_visible(false);
    g.add(&sp_name_row);

    let sp_action_row = Ctx::row("自訂雙拼方案");
    let sp_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sp_buttons.set_valign(gtk::Align::Center);
    let sp_import_btn = gtk::Button::with_label("匯入自訂方案…");
    let sp_reset_btn = gtk::Button::with_label("恢復預設");
    sp_buttons.append(&sp_import_btn);
    sp_buttons.append(&sp_reset_btn);
    sp_action_row.add_suffix(&sp_buttons);
    info(&sp_action_row, SHUANGPIN_NOTE);
    g.add(&sp_action_row);

    let sp_ui = ShuangpinUi {
        scheme_row: sp_scheme_row,
        name_row: sp_name_row,
        action_row: sp_action_row,
        import_btn: sp_import_btn,
        reset_btn: sp_reset_btn,
    };

    {
        let me = cx.clone();
        let ui = sp_ui.clone();
        layout_row.connect_selected_notify(move |r| {
            if me.syncing.get() {
                return;
            }
            ui.set_visible(r.selected() == 2, me.shuangpin_has_name.get());
        });
    }
    {
        let me = cx.clone();
        sp_ui.scheme_row.connect_selected_notify(move |r| {
            if me.syncing.get() || me.import_busy.get() {
                return;
            }
            if let Some(val) = shuangpin_value_from_selection(r.selected(), me.shuangpin_has_custom.get()) {
                me.save(ws::VAL_SHUANGPIN_SCHEME, val);
            }
        });
    }
    {
        let me = cx.clone();
        let ui = sp_ui.clone();
        let last_model_custom = Cell::new(Some(false));
        cx.on_refresh(move |s| {
            let (has_custom, custom_name) = custom_scheme_installed();
            me.shuangpin_has_custom.set(has_custom);
            me.shuangpin_has_name.set(custom_name.is_some());
            if last_model_custom.get() != Some(has_custom) {
                let labels = if has_custom { SHUANGPIN_ALL_LABELS } else { SHUANGPIN_BUILTIN_LABELS };
                ui.scheme_row.set_model(Some(&gtk::StringList::new(labels)));
                last_model_custom.set(Some(has_custom));
            }
            ui.scheme_row.set_selected(shuangpin_selected_index(s.shuangpin_scheme, has_custom));
            if let Some(name) = custom_name.as_deref() {
                ui.name_row.set_title(&esc(&format!("自訂方案：{name}")));
            }
            ui.set_visible(s.layout == 2, custom_name.is_some());
        });
    }
    {
        let me = cx.clone();
        let ui = sp_ui.clone();
        sp_ui.import_btn.connect_clicked(move |_| {
            if me.import_busy.get() {
                return;
            }
            ui.set_busy(&me, true);
            #[allow(deprecated)]
            let chooser = gtk::FileChooserNative::new(
                Some("選擇雙拼方案檔"),
                Some(&me.win),
                gtk::FileChooserAction::Open,
                Some("匯入"),
                Some("取消"),
            );
            chooser.set_modal(true);
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("雙拼方案（*.json, *.ini, *.yaml, *.yml）"));
            for pat in ["*.json", "*.ini", "*.yaml", "*.yml"] {
                filter.add_pattern(pat);
            }
            #[allow(deprecated)]
            chooser.add_filter(&filter);
            let all_filter = gtk::FileFilter::new();
            all_filter.set_name(Some("所有檔案"));
            all_filter.add_pattern("*");
            #[allow(deprecated)]
            chooser.add_filter(&all_filter);
            me.chooser.replace(Some(chooser.clone()));
            let me_resp = me.clone();
            let ui_resp = ui.clone();
            chooser.connect_response(move |dlg, resp| {
                #[allow(deprecated)]
                let picked = if resp == gtk::ResponseType::Accept {
                    dlg.file().and_then(|f| f.path())
                } else {
                    None
                };
                me_resp.chooser.replace(None);
                #[allow(deprecated)]
                dlg.destroy();
                if resp != gtk::ResponseType::Accept {
                    ui_resp.set_busy(&me_resp, false);
                    me_resp.reload();
                    return;
                }
                let Some(path) = picked else {
                    ui_resp.set_busy(&me_resp, false);
                    me_resp.reload();
                    me_resp.win.add_toast(adw::Toast::new(ERR_IMPORT_READ));
                    return;
                };
                let me_bg = me_resp.clone();
                let ui_bg = ui_resp.clone();
                glib::MainContext::default().spawn_local(async move {
                    let outcome = gio::spawn_blocking(move || run_import(&path))
                        .await
                        .unwrap_or(ImportOutcome::Store(None));
                    ui_bg.set_busy(&me_bg, false);
                    me_bg.reload();
                    match outcome {
                        ImportOutcome::Ok { replaced: false } => {}
                        ImportOutcome::Ok { replaced: true } => me_bg.win.add_toast(adw::Toast::new(sf::REPLACED_MESSAGE)),
                        ImportOutcome::Read => me_bg.win.add_toast(adw::Toast::new(ERR_IMPORT_READ)),
                        ImportOutcome::Size => me_bg.win.add_toast(adw::Toast::new(ERR_IMPORT_SIZE)),
                        ImportOutcome::Invalid => me_bg.win.add_toast(adw::Toast::new(ERR_IMPORT_INVALID)),
                        ImportOutcome::Store(why) => me_bg.win.add_toast(adw::Toast::new(why.unwrap_or(ERR_IMPORT_STORE))),
                    }
                });
            });
            chooser.show();
        });
    }
    {
        let me = cx.clone();
        let ui = sp_ui.clone();
        sp_ui.reset_btn.connect_clicked(move |_| {
            if me.import_busy.get() {
                return;
            }
            ui.set_busy(&me, true);
            let me_bg = me.clone();
            let ui_bg = ui.clone();
            glib::MainContext::default().spawn_local(async move {
                let res = gio::spawn_blocking(sf::shuangpin::reset_custom_scheme).await;
                if matches!(res, Ok(Ok((_, true)))) {
                    me_bg.win.add_toast(adw::Toast::new(sf::REPLACED_MESSAGE));
                }
                ui_bg.set_busy(&me_bg, false);
                match res {
                    Ok(Ok((sf::shuangpin::ResetOutcome::Clean, _))) => me_bg.reload(),
                    Ok(Ok((sf::shuangpin::ResetOutcome::SettingsResetFilesKept, _))) => {
                        me_bg.reload();
                        me_bg.win.add_toast(adw::Toast::new(ERR_RESET_PARTIAL));
                    }
                    Ok(Err(sf::shuangpin::ResetError::Settings(e))) => {
                        me_bg.win.add_toast(adw::Toast::new(e.message()));
                        me_bg.reload();
                    }
                    Ok(Err(sf::shuangpin::ResetError::Root)) => {
                        me_bg.win.add_toast(adw::Toast::new(sf::WriteError::Root.message()));
                        me_bg.reload();
                    }
                    Ok(Err(sf::shuangpin::ResetError::NoFolder)) => {
                        me_bg.win.add_toast(adw::Toast::new(sf::WriteError::NoFolder.message()));
                        me_bg.reload();
                    }
                    Ok(Err(sf::shuangpin::ResetError::UnsafeFolder)) => {
                        me_bg.win.add_toast(adw::Toast::new(sf::WriteError::UnsafeFolder.message()));
                        me_bg.reload();
                    }
                    _ => {
                        me_bg.win.add_toast(adw::Toast::new(ERR_IMPORT_STORE));
                        me_bg.reload();
                    }
                }
            });
        });
    }

    let r = cx.combo(&g, "標點排列", PUNCT_LAYOUT_LABELS, ws::VAL_PUNCT_LAYOUT, |s| s.punct_layout);
    info(&r, "拼音／雙拼僅於雙拼與漢語拼音生效（微軟注音習慣除外）；注音排列下依按鍵習慣自動套用 macOS 注音或新酷音標點。");
    let shift_punct_row = cx.detail(&g, "Shift＋符號", SHIFT_PUNCT_LABELS, SHIFT_PUNCT_NOTE, |s| s.shift_punct, |s| shift_punct_state(s.key_scheme, s.layout));
    cx.on_choice(&shift_punct_row, |me, choice| me.save(ws::VAL_SHIFT_PUNCT, choice));
    let ctrl_punct_row = cx.detail(&g, "用 Ctrl 打全形標點", CTRL_PUNCT_LABELS, CTRL_PUNCT_NOTE, |s| s.ctrl_punct_choice(), |s| ctrl_punct_state(s.key_scheme));
    cx.on_choice(&ctrl_punct_row, |me, choice| {
        let s = to_change();
        me.save_if_marks_stay(&Settings::ctrl_punct_writes(choice as u8), ws::marks_reachable(s.key_scheme, s.layout, choice as u8, s.backtick_choice()));
    });
    let backtick_row = cx.detail(&g, "按 ` 時", BACKTICK_LABELS, BACKTICK_NOTE, |s| s.backtick_choice(), |s| backtick_state(s.key_scheme, s.layout));
    cx.on_choice(&backtick_row, |me, choice| {
        let s = to_change();
        me.save_if_marks_stay(&Settings::backtick_writes(choice as u8, s.key_scheme), ws::marks_reachable(s.key_scheme, s.layout, s.ctrl_punct_choice(), choice as u8));
    });
    let shift_letter_row = cx.detail(&g, "組字中按 Shift＋字母", SHIFT_LETTER_LABELS, SHIFT_LETTER_NOTE, |s| s.shift_letter, |s| shift_letter_state(s.key_scheme, s.layout));
    cx.on_choice(&shift_letter_row, |me, choice| me.save(ws::VAL_SHIFT_LETTER, choice));
    {
        let row = Ctx::row("自訂按鍵行為");
        let b = gtk::Button::with_label(ALL_FOLLOW_LABEL);
        b.set_valign(gtk::Align::Center);
        row.add_suffix(&b);
        g.add(&row);
        let btn = b.clone();
        cx.on_refresh(move |s| {
            let set = details_set(s);
            row.set_subtitle(&esc(&details_subtitle(set)));
            btn.set_sensitive(set > 0);
        });
        let me = cx.clone();
        b.connect_clicked(move |_| {
            me.save_all(&all_follow_writes(to_change().key_scheme));
            me.reload();
        });
    }
    // Both rows save first (`Ctx::combo`): what the details show, and whether the marks can still be typed, is read from the file after that.
    for r in [&key_scheme_row, &layout_row] {
        let me = cx.clone();
        r.connect_selected_notify(move |_| {
            if !me.syncing.get() {
                me.settle_details();
            }
        });
    }
    let space_behavior_row = cx.combo(&g, "空白鍵", SPACE_BEHAVIOR_LABELS, ws::VAL_SPACE_BEHAVIOR, |s| s.space_behavior);
    info(&space_behavior_row, SPACE_BEHAVIOR_NOTE);
    {
        let r = space_behavior_row.clone();
        cx.on_refresh(move |s| apply_space_behavior_state(&r, s.layout));
    }
    {
        let me = cx.clone();
        let sb_row = space_behavior_row.clone();
        layout_row.connect_selected_notify(move |r| {
            if me.syncing.get() {
                return;
            }
            if let Some(ly) = selected_u8(r) {
                apply_space_behavior_state(&sb_row, ly);
            }
        });
    }
    let shift_enter_row = cx.switch(
        &g,
        "Shift + Enter 只確認組字",
        sf::VAL_SHIFT_ENTER_COMMIT_ONLY,
        |s| s.extras.shift_enter_commit_only,
    );
    let shift_enter_note_label = info_label(&shift_enter_row, SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT);
    {
        let lbl = shift_enter_note_label.clone();
        cx.on_refresh(move |s| lbl.set_text(shift_enter_commit_only_note(s.layout)));
    }
    {
        let me = cx.clone();
        let lbl = shift_enter_note_label.clone();
        layout_row.connect_selected_notify(move |r| {
            if me.syncing.get() {
                return;
            }
            if let Some(ly) = selected_u8(r) {
                lbl.set_text(shift_enter_commit_only_note(ly));
            }
        });
    }
    let marking_row = cx.switch(&g, "圈選加詞", ws::VAL_USER_WORD_MARKING, |s| s.user_word_marking_on());
    info(&marking_row, USER_WORD_MARKING_NOTE);
    cx.on_refresh(move |s| {
        let (sensitive, subtitle) = user_word_marking_state(s.layout);
        marking_row.set_sensitive(sensitive);
        marking_row.set_subtitle(&esc(subtitle.unwrap_or("")));
    });
    let r = cx.switch(&g, "部分符號使用半形", ws::VAL_HALF_PUNCT, |s| s.half_punct);
    info(&r, "開啟後，下方勾選的符號鍵一律直接送出半形（中英混打關著也有效）；原本的全形仍可按 ↓ 選取。");
    let exp = adw::ExpanderRow::new();
    exp.set_title(&esc("自訂半形符號"));
    for &(bit, label) in ws::HALF_PUNCT_ITEMS.iter() {
        exp.add_row(&cx.bit(label, ws::VAL_HALF_PUNCT_MASK, u32::from(bit), |s| s.half_punct_mask));
    }
    let reset = Ctx::row("倚天排列下 '、= 為注音鍵，維持注音。");
    let b = gtk::Button::with_label("回復預設勾選");
    b.set_valign(gtk::Align::Center);
    reset.add_suffix(&b);
    let me = cx.clone();
    b.connect_clicked(move |_| {
        me.save(ws::VAL_HALF_PUNCT_MASK, ws::HALF_PUNCT_DEFAULT_MASK);
        me.reload();
    });
    exp.add_row(&reset);
    g.add(&exp);
    let g = group(&p, "聊天／書面");
    let r = cx.combo(&g, "切換方式", &["依 App 自動", "一律聊天", "一律書面"], ws::VAL_PROFILE_MODE, |s| s.profile_mode);
    info(&r, PROFILE_NOTE);

    // 選字
    let p = page(&win, "選字", "view-list-symbolic");
    let g = group(&p, "選字");
    let cand_fwd_row = cx.switch(&g, "從游標右側選字", ws::VAL_CANDIDATE_FORWARD, |s| candidate_forward_shown(s));
    info(&cand_fwd_row, CANDIDATE_FORWARD_NOTE);
    {
        let r = cand_fwd_row.clone();
        cx.on_refresh(move |s| apply_candidate_forward_state(&r, s.key_scheme, s.layout));
    }
    {
        let me = cx.clone();
        let ks_row = key_scheme_row.clone();
        let lay_row = layout_row.clone();
        let cf_row = cand_fwd_row.clone();
        key_scheme_row.connect_selected_notify(move |_| {
            if me.syncing.get() {
                return;
            }
            if let (Some(ks), Some(ly)) = (selected_u8(&ks_row), selected_u8(&lay_row)) {
                apply_candidate_forward_state(&cf_row, ks, ly);
            }
        });
    }
    {
        let me = cx.clone();
        let ks_row = key_scheme_row.clone();
        let lay_row = layout_row.clone();
        let cf_row = cand_fwd_row.clone();
        layout_row.connect_selected_notify(move |_| {
            if me.syncing.get() {
                return;
            }
            if let (Some(ks), Some(ly)) = (selected_u8(&ks_row), selected_u8(&lay_row)) {
                apply_candidate_forward_state(&cf_row, ks, ly);
            }
        });
    }
    let sel_keys_row = cx.combo(&g, "選字鍵", SELECTION_KEYS_LABELS, ws::VAL_SELECTION_KEYS, |s| s.selection_keys);
    info(&sel_keys_row, SELECTION_KEYS_NOTE);
    {
        let r = sel_keys_row.clone();
        cx.on_refresh(move |s| apply_selection_keys_state(&r, s.layout));
    }
    {
        let me = cx.clone();
        let sk_row = sel_keys_row.clone();
        layout_row.connect_selected_notify(move |r| {
            if me.syncing.get() {
                return;
            }
            if let Some(ly) = selected_u8(r) {
                apply_selection_keys_state(&sk_row, ly);
            }
        });
    }
    let (_pred_row, pred_sw) = cx.switch_with_widget(&g, "即時預測", ws::VAL_PREDICTION, |s| s.prediction);
    let browser_first_row = cx.switch(
        &g,
        "在瀏覽器裡，第一個字不顯示預測",
        ws::VAL_BROWSER_FIRST_SYLLABLE,
        |s| s.browser_first_syllable,
    );
    info(&browser_first_row, BROWSER_FIRST_SYLLABLE_NOTE);
    {
        let r = browser_first_row.clone();
        cx.on_refresh(move |s| apply_browser_first_syllable_state(&r, s.layout, s.prediction));
    }
    {
        let me = cx.clone();
        let lay_row = layout_row.clone();
        let p_sw = pred_sw.clone();
        let bf_row = browser_first_row.clone();
        layout_row.connect_selected_notify(move |_| {
            if me.syncing.get() {
                return;
            }
            if let Some(ly) = selected_u8(&lay_row) {
                apply_browser_first_syllable_state(&bf_row, ly, p_sw.is_active());
            }
        });
    }
    {
        let me = cx.clone();
        let lay_row = layout_row.clone();
        let bf_row = browser_first_row.clone();
        pred_sw.connect_active_notify(move |sw| {
            if me.syncing.get() {
                return;
            }
            if let Some(ly) = selected_u8(&lay_row) {
                apply_browser_first_syllable_state(&bf_row, ly, sw.is_active());
            }
        });
    }
    let abbr_row = cx.switch(&g, "可省略韻母", ws::VAL_ABBREVIATION, |s| s.abbreviation);
    info(&abbr_row, ABBREVIATION_NOTE);
    let try_row = Ctx::row("試打");
    let try_entry = gtk::Entry::new();
    try_entry.set_placeholder_text(Some("在這裡試打"));
    try_entry.set_valign(gtk::Align::Center);
    try_entry.set_width_chars(TRY_WIDTH_CHARS);
    try_entry.set_icon_from_icon_name(gtk::EntryIconPosition::Secondary, Some("edit-clear-symbolic"));
    try_entry.set_icon_tooltip_text(gtk::EntryIconPosition::Secondary, Some("清除"));
    try_entry.connect_icon_release(|e, icon| {
        if icon == gtk::EntryIconPosition::Secondary {
            e.set_text("");
            e.grab_focus();
        }
    });
    try_row.add_suffix(&try_entry);
    try_row.set_activatable_widget(Some(&try_entry));
    g.add(&try_row);
    let r = cx.switch(&g, "中英混打（實驗）", ws::VAL_ENGLISH, |s| s.english);
    info(&r, "打英文不用切換輸入法：打的字不可能是注音時直接變成英文，留在組字區；按空白才發現音節不存在（例如 or）也一樣，那一種要用 Backspace 修，不能按 Esc 變回注音；數字列的鍵也會打出數字（例如 2026年、3.14）。");
    let r = cx.switch(&g, "未完成音節顯示原始按鍵", ws::VAL_ENGLISH_RAW_PREEDIT, |s| s.english_raw_preedit);
    info(&r, ENGLISH_RAW_PREEDIT_NOTE);
    let r = cx.switch(&g, "Shift＋字母開始的英文，首字母用小寫", ws::VAL_ENGLISH_LOWER_FIRST, |s| s.english_lower_first);
    info(&r, ENGLISH_LOWER_FIRST_NOTE);
    let r = cx.switch(&g, "快打時鍵序顛倒不當英文", ws::VAL_ENGLISH_REVERSAL_GUARD, |s| s.english_reversal_guard);
    info(&r, "快打時，同一個字的注音鍵先後顛倒（例如 ㄍㄜˋ 打成 ㄜㄍˋ）照注音處理，不會變成英文。關掉而且「依按鍵順序判斷英文」開著時，ls、mv 這類字不用按 Shift，但快打容易誤觸。");
    let r = cx.switch(&g, "依按鍵順序判斷英文", ws::VAL_ENGLISH_KEY_ORDER, |s| s.english_key_order);
    info(&r, "打了聲調鍵才發現音節不存在時，整段變成英文（馬上按 Esc 變回注音）；「快打時鍵序顛倒不當英文」關著時，注音鍵沒照順序也會變成英文。");
    let r = cx.switch(&g, "重複打同一個位置算英文", ws::VAL_ENGLISH_OVERWRITE, |s| s.english_overwrite);
    info(&r, "ok、rust、gta6 這類字要靠它。開了之後，用重打同一個位置來改錯的注音也會變成英文（馬上按 Esc 變回注音）。");
    let r = cx.switch(&g, "單按 Shift 切換中英", ws::VAL_SHIFT_TOGGLE, |s| s.shift_toggle);
    info(&r, "fcitx5 只認右邊的 Shift；GNOME 上中英提示顯示在頂列。");
    let r = cx.combo(&g, "用哪一側的 Shift", &["左右都可", "只有右邊", "只有左邊"], ws::VAL_SHIFT_SIDE, |s| s.shift_side);
    info(&r, "fcitx5 只認右邊的 Shift，選「只有左邊」在 fcitx5 下不會觸發切換。");
    let r = cx.switch(&g, "中英文之間自動加空格", ws::VAL_CJK_SPACING, |s| s.cjk_spacing);
    info(&r, CJK_SPACING_NOTE);
    let r = cx.switch(&g, "簡體中文輸出", ws::VAL_SIMPLIFIED_OUTPUT, |s| s.simplified_output);
    info(&r, SIMPLIFIED_OUTPUT_NOTE);
    cx.switch(&g, "避免把敏感字詞排在前面", ws::VAL_DEMOTE_SENSITIVE, |s| s.demote_sensitive);
    cx.switch(&g, "語意校正", ws::VAL_RERANK, |s| s.rerank);
    cx.combo(&g, "強度", &["保守", "標準", "積極"], ws::VAL_RERANK_LEVEL, |s| s.rerank_level);
    let g = group(&p, "詞包");
    cx.switch(&g, "動漫與遊戲詞", ws::VAL_PACK_ACG, |s| s.pack_acg);
    cx.switch(&g, "經典台詞", ws::VAL_PACK_QUOTES, |s| s.pack_quotes);
    cx.switch(&g, "資訊與 AI 詞", ws::VAL_PACK_IT, |s| s.pack_it);
    cx.switch(&g, "美妝與保養詞", ws::VAL_PACK_BEAUTY, |s| s.pack_beauty);
    cx.switch(&g, "迷因與實況用語", ws::VAL_PACK_MEME, |s| s.pack_meme);
    cx.switch(&g, "醫學與藥品詞", ws::VAL_PACK_MEDICAL, |s| s.pack_medical);
    cx.switch(&g, "法律與法規詞", ws::VAL_PACK_LEGAL, |s| s.pack_legal);
    cx.switch(&g, "命理與占星詞", ws::VAL_PACK_ASTRO, |s| s.pack_astro);
    cx.switch(&g, "動畫迷因台詞", ws::VAL_PACK_ACGMEME, |s| s.pack_acgmeme);
    let g = group(&p, "模糊輸入");
    for (bit, title) in ["ㄣ／ㄥ", "ㄓ／ㄗ", "ㄔ／ㄘ", "ㄕ／ㄙ"].into_iter().enumerate() {
        cx.bit_switch(&g, title, ws::VAL_FUZZY_FLAGS, bit as u32, |s| s.fuzzy_flags);
    }
    let r = cx.bit_switch(&g, "鄰鍵打錯", ws::VAL_FUZZY_FLAGS, 4, |s| s.fuzzy_flags);
    info(&r, "鄰鍵打錯：打出詞庫沒有的讀音時，改用鍵盤上左右或上下排相鄰的鍵來猜；只適用標準鍵盤排列。開著時 go、so、cup 這類字會被收成中文，不會變英文；要英文就按住 Shift 打，或把這個關掉。");
    let r = cx.bit_switch(&g, "單一注音打錯", ws::VAL_FUZZY_FLAGS, 5, |s| s.fuzzy_flags);
    info(&r, "單一注音打錯：打出詞庫沒有的讀音時，把聲母、介音或韻母換一個符號來猜（標準與倚天排列皆適用）。單獨開著時，多鍵小寫英文（如 line、steam）維持英文，部分簡短小寫英文（如 go、cp、cpu）會收成中文；同時開啟「鄰鍵打錯」時由鄰鍵規則優先；要英文可按住 Shift 打，或關閉此項。");
    let r = cx.switch(&g, "變調與口語讀音", ws::VAL_TONE3_SANDHI, |s| s.tone3_sandhi);
    info(&r, "變調與口語讀音：照實際讀音打的變調（眨眼打 ㄓㄚˊ ㄧㄢˇ、小姐打 ㄒㄧㄠˊ ˙ㄐㄧㄝ）與口語讀音（厲害打 ㄌㄧˋ ˙ㄏㄞ、熱騰騰打 ㄖㄜˋ ㄊㄥ ㄊㄥ）也解得出來。");

    // 外觀
    let p = page(&win, "外觀", "preferences-desktop-appearance-symbolic");
    let g = group(&p, "外觀");
    cx.combo(&g, "候選窗方向", &["橫排", "直排"], ws::VAL_CANDIDATE_VERTICAL, |s| u8::from(s.candidate_vertical));

    // 選字記憶: read-only status probe (`status`) + online IPC / hardened offline clear (`clear`).
    let p = page(&win, "選字記憶", "document-open-recent-symbolic");
    let g = group(&p, "選字記憶");
    let status_row = Ctx::row("狀態");
    status_row.set_subtitle(&esc("檢查中…"));
    info(&status_row, LEARNING_STATUS_NOTE);
    g.add(&status_row);
    cx.status_row.replace(Some(status_row));
    let r = Ctx::row("清除選字記憶");
    let b = gtk::Button::with_label("清除…");
    b.set_valign(gtk::Align::Center);
    r.add_suffix(&b);
    {
        let me = cx.clone();
        let clear_btn = b.clone();
        b.connect_clicked(move |_| {
            if me.clear_busy.get() {
                return;
            }
            me.clear_busy.set(true);
            clear_btn.set_sensitive(false);
            let dlg = deletion_dialog(&me.win, "要清除選字記憶嗎？", CLEAR_LEARNING_BODY, "清除");
            me.clear_dialog.replace(Some(dlg.clone()));
            let me_resp = me.clone();
            let btn_resp = clear_btn.clone();
            #[allow(deprecated)]
            dlg.connect_response(move |d, resp| {
                me_resp.clear_dialog.replace(None);
                d.destroy();
                if resp != gtk::ResponseType::Accept {
                    me_resp.clear_busy.set(false);
                    btn_resp.set_sensitive(true);
                    return;
                }
                let me_bg = me_resp.clone();
                let btn_bg = btn_resp.clone();
                glib::MainContext::default().spawn_local(async move {
                    let res = gio::spawn_blocking(sf::clear::clear_learning).await;
                    me_bg.clear_busy.set(false);
                    btn_bg.set_sensitive(true);
                    let msg = match res {
                        Ok(Ok(())) => MSG_CLEAR_OK,
                        Ok(Err(sf::clear::ClearError::Busy)) => MSG_CLEAR_BUSY,
                        _ => MSG_CLEAR_FAIL,
                    };
                    me_bg.win.add_toast(adw::Toast::new(msg));
                    me_bg.refresh_learning_status();
                });
            });
            dlg.present();
        });
    }
    g.add(&r);
    // 自訂詞: how many there are, and the list behind the button (docs/spec/user-words.md §6).
    g.add(&user_words::row(&cx));
    // 詞彙排序查詢: read-only homophone ranking inspector (docs/spec/linux.md §10.2).
    g.add(&inspect::row(&cx));

    // 診斷: toggle + modal diagnostic preview and `clear_gen`-verified clipboard copy (`SEC-02`, `SEC-03`).
    let p = page(&win, "診斷", "utilities-terminal-symbolic");
    let g = group(&p, "診斷");
    let (diag_row, diag_sw) = cx.switch_with_widget(&g, "記錄偶發問題的診斷資料", ws::VAL_DIAG_LOG, |s| s.diag_log);
    info(&diag_row, DIAG_LOG_NOTE);
    let copy_row = Ctx::row("診斷紀錄");
    let copy_btn = gtk::Button::with_label("預覽並複製…");
    copy_btn.set_valign(gtk::Align::Center);
    copy_row.add_suffix(&copy_btn);
    g.add(&copy_row);
    {
        let me = cx.clone();
        let btn = copy_btn.clone();
        cx.on_refresh(move |s| sync_copy_btn(&btn, s.diag_log, me.diag_busy.get()));
    }
    {
        let me = cx.clone();
        let btn = copy_btn.clone();
        diag_sw.connect_active_notify(move |sw| sync_copy_btn(&btn, sw.is_active(), me.diag_busy.get()));
    }
    {
        let me = cx.clone();
        let btn = copy_btn.clone();
        let d_sw = diag_sw.clone();
        copy_btn.connect_clicked(move |_| {
            if me.diag_busy.get() || !d_sw.is_active() {
                return;
            }
            me.diag_busy.set(true);
            sync_copy_btn(&btn, d_sw.is_active(), true);
            let me_bg = me.clone();
            let btn_bg = btn.clone();
            let d_sw_bg = d_sw.clone();
            glib::MainContext::default().spawn_local(async move {
                let res = gio::spawn_blocking(sf::diag::fetch_diag).await;
                let snapshot = match res {
                    Ok(Ok(s)) => s,
                    Ok(Err(sf::diag::DiagError::Empty)) => {
                        me_bg.diag_busy.set(false);
                        sync_copy_btn(&btn_bg, d_sw_bg.is_active(), false);
                        me_bg.win.add_toast(adw::Toast::new(MSG_DIAG_EMPTY));
                        return;
                    }
                    Ok(Err(sf::diag::DiagError::NoLiveEngine)) => {
                        me_bg.diag_busy.set(false);
                        sync_copy_btn(&btn_bg, d_sw_bg.is_active(), false);
                        me_bg.win.add_toast(adw::Toast::new(MSG_DIAG_NO_ENGINE));
                        return;
                    }
                    _ => {
                        me_bg.diag_busy.set(false);
                        sync_copy_btn(&btn_bg, d_sw_bg.is_active(), false);
                        me_bg.win.add_toast(adw::Toast::new(MSG_DIAG_READ_FAIL));
                        return;
                    }
                };

                let dlg = gtk::Window::builder()
                    .transient_for(&me_bg.win)
                    .modal(true)
                    .destroy_with_parent(true)
                    .title("診斷紀錄預覽")
                    .default_width(520)
                    .default_height(360)
                    .build();
                let vbox = gtk::Box::new(gtk::Orientation::Vertical, 12);
                vbox.set_margin_top(12);
                vbox.set_margin_bottom(12);
                vbox.set_margin_start(12);
                vbox.set_margin_end(12);

                let scroller = gtk::ScrolledWindow::new();
                scroller.set_vexpand(true);
                scroller.set_hexpand(true);
                scroller.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);

                let label = gtk::Label::new(None);
                label.set_use_markup(false);
                label.set_text(&snapshot.text);
                label.set_selectable(false);
                label.set_wrap(false);
                label.set_xalign(0.0);
                label.set_yalign(0.0);
                label.add_css_class("monospace");
                label.set_margin_top(6);
                label.set_margin_bottom(6);
                label.set_margin_start(6);
                label.set_margin_end(6);
                scroller.set_child(Some(&label));
                vbox.append(&scroller);

                let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                actions.set_halign(gtk::Align::End);
                let cancel_btn = gtk::Button::with_label("取消");
                let confirm_copy_btn = gtk::Button::with_label("複製");
                confirm_copy_btn.add_css_class("suggested-action");
                actions.append(&cancel_btn);
                actions.append(&confirm_copy_btn);
                vbox.append(&actions);
                dlg.set_child(Some(&vbox));

                let cancelled = Rc::new(Cell::new(false));
                let copying = Rc::new(Cell::new(false));

                let key_ctl = gtk::EventControllerKey::new();
                {
                    let dlg_esc = dlg.clone();
                    key_ctl.connect_key_pressed(move |_, key, _, _| {
                        if key == gtk::gdk::Key::Escape {
                            dlg_esc.close();
                            glib::Propagation::Stop
                        } else {
                            glib::Propagation::Proceed
                        }
                    });
                }
                dlg.add_controller(key_ctl);

                {
                    let me_close = me_bg.clone();
                    let btn_close = btn_bg.clone();
                    let sw_close = d_sw_bg.clone();
                    let cancelled_close = cancelled.clone();
                    dlg.connect_close_request(move |_| {
                        cancelled_close.set(true);
                        me_close.diag_dialog.replace(None);
                        me_close.diag_busy.set(false);
                        sync_copy_btn(&btn_close, sw_close.is_active(), false);
                        glib::Propagation::Proceed
                    });
                }

                {
                    let dlg_cancel = dlg.clone();
                    cancel_btn.connect_clicked(move |_| dlg_cancel.close());
                }

                {
                    let me_copy = me_bg.clone();
                    let dlg_copy = dlg.clone();
                    let cancelled_copy = cancelled.clone();
                    let copying_copy = copying.clone();
                    let expected_tokens = snapshot.tokens;
                    let preview_text = Rc::new(snapshot.text);
                    confirm_copy_btn.connect_clicked(move |b| {
                        if copying_copy.replace(true) {
                            return;
                        }
                        b.set_sensitive(false);
                        let me_v = me_copy.clone();
                        let dlg_v = dlg_copy.clone();
                        let cancelled_v = cancelled_copy.clone();
                        let text_v = preview_text.clone();
                        glib::MainContext::default().spawn_local(async move {
                            let res = gio::spawn_blocking(move || sf::diag::verify_diag_unchanged(&expected_tokens)).await;
                            if cancelled_v.get() {
                                return;
                            }
                            let msg = match res {
                                Ok(Ok(true)) => {
                                    if let Some(display) = gtk::gdk::Display::default() {
                                        display.clipboard().set_text(&text_v);
                                        MSG_DIAG_COPIED
                                    } else {
                                        MSG_DIAG_CLIPBOARD_FAIL
                                    }
                                }
                                Ok(Ok(false)) => MSG_DIAG_CHANGED,
                                _ => MSG_DIAG_VERIFY_FAIL,
                            };
                            dlg_v.close();
                            me_v.win.add_toast(adw::Toast::new(msg));
                        });
                    });
                }

                me_bg.diag_dialog.replace(Some(dlg.clone()));
                dlg.present();
            });
        });
    }

    // 關於: no update check (the package manager updates Linux).
    let p = page(&win, "關於", "help-about-symbolic");
    let g = group(&p, "善解輸入法");
    let r = Ctx::row("版本");
    r.set_subtitle(&esc(option_env!("BOPOMOLA_VERSION").unwrap_or("開發版")));
    g.add(&r);
    // Text only: this program starts no other one (docs/spec/linux.md §10.1).
    for (title, text) in [("官網", WEBSITE), ("授權", LICENSE)] {
        let r = Ctx::row(title);
        r.set_subtitle(&esc(text));
        g.add(&r);
    }
    let g = group(&p, "模型");
    for (name, code) in models(MODELS_TSV) {
        let r = Ctx::row(name);
        r.set_subtitle(&esc(code));
        g.add(&r);
    }

    // Follow the file: another window, the editor, or a failed write puts the widgets back to what the file says.
    if let Some(path) = sf::path() {
        if let Ok(m) = gio::File::for_path(&path).monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            let me = cx.clone();
            m.connect_changed(move |_, _, _, _| {
                if !me.import_busy.get() {
                    me.reload();
                }
            });
            cx.monitor.replace(Some(m));
        }
    }
    cx.reload();
    win.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_and_models() {
        assert_eq!(with_bit(0b100, 0, true), 0b101);
        assert_eq!(with_bit(0b101, 2, false), 0b001);
        assert_eq!([0, 1, 2].map(|bit| has_bit(0b101, bit)), [true, false, true]);
        let m = models(MODELS_TSV);
        assert!(!m.is_empty() && m.iter().all(|(n, c)| !n.is_empty() && c.starts_with("SJ-")));
        assert_eq!(models("a\tb\n\nx\ty\tz\tw\n"), vec![("z", "w")]);
    }

    #[test]
    fn every_choice_is_a_valid_value() {
        // The item index is the stored value: the last item is the largest value the writer takes.
        for (name, n) in [
            (ws::VAL_KEY_SCHEME, 3),
            (ws::VAL_LAYOUT, LAYOUT_LABELS.len() as u32),
            (ws::VAL_SHUANGPIN_SCHEME, SHUANGPIN_ALL_LABELS.len() as u32),
            (ws::VAL_PUNCT_LAYOUT, PUNCT_LAYOUT_LABELS.len() as u32),
            (ws::VAL_CTRL_PUNCT, 2),
            (ws::VAL_SYMBOL_MENU, 2),
            (ws::VAL_SHIFT_PUNCT, SHIFT_PUNCT_LABELS.len() as u32),
            (ws::VAL_CTRL_PUNCT_MODE, CTRL_PUNCT_LABELS.len() as u32),
            (ws::VAL_BACKTICK_KEY, BACKTICK_LABELS.len() as u32),
            (ws::VAL_SHIFT_LETTER, SHIFT_LETTER_LABELS.len() as u32),
            (ws::VAL_SPACE_BEHAVIOR, u32::from(ws::SPACE_BEHAVIOR_MAX) + 1),
            (sf::VAL_SHIFT_ENTER_COMMIT_ONLY, 2),
            (ws::VAL_USER_WORD_MARKING, 3),
            (ws::VAL_PROFILE_MODE, 3),
            (ws::VAL_SHIFT_SIDE, 3),
            (ws::VAL_RERANK_LEVEL, 3),
            (ws::VAL_CANDIDATE_VERTICAL, 2),
            (ws::VAL_CANDIDATE_FORWARD, 2),
            (ws::VAL_SELECTION_KEYS, SELECTION_KEYS_LABELS.len() as u32),
            (ws::VAL_BROWSER_FIRST_SYLLABLE, 2),
            (ws::VAL_ENGLISH_RAW_PREEDIT, 2),
            (ws::VAL_ENGLISH_LOWER_FIRST, 2),
            (ws::VAL_CJK_SPACING, 2),
            (ws::VAL_SIMPLIFIED_OUTPUT, 2),
            (ws::VAL_PACK_MEDICAL, 2),
            (ws::VAL_PACK_LEGAL, 2),
            (ws::VAL_PACK_ASTRO, 2),
            (ws::VAL_PACK_ACGMEME, 2),
        ] {
            assert!(sf::valid(name, n - 1) && !sf::valid(name, n), "{name}");
        }
        assert!(!CJK_SPACING_NOTE.is_empty());
        assert!(!SIMPLIFIED_OUTPUT_NOTE.is_empty());
        assert!(SIMPLIFIED_OUTPUT_NOTE.contains("Ctrl+Alt+G"));
        assert!(!BROWSER_FIRST_SYLLABLE_NOTE.is_empty());
        assert!(!BROWSER_FIRST_SYLLABLE_DISABLED_LAYOUT.is_empty());
        assert!(!BROWSER_FIRST_SYLLABLE_DISABLED_PREDICTION.is_empty());
        assert!(!ABBREVIATION_NOTE.is_empty());
        assert!(!LEARNING_STATUS_NOTE.is_empty());
        assert!(!DIAG_LOG_NOTE.is_empty());
        let notes = [
            BROWSER_FIRST_SYLLABLE_NOTE,
            ABBREVIATION_NOTE,
            LEARNING_STATUS_NOTE,
            DIAG_LOG_NOTE,
            SIMPLIFIED_OUTPUT_NOTE,
        ];
        for i in 0..notes.len() {
            for j in (i + 1)..notes.len() {
                assert_ne!(notes[i], notes[j], "notes {i} and {j} must be distinct");
            }
        }
        assert!(
            sf::valid(ws::VAL_BROWSER_FIRST_SYLLABLE, 0)
                && sf::valid(ws::VAL_BROWSER_FIRST_SYLLABLE, 1)
                && !sf::valid(ws::VAL_BROWSER_FIRST_SYLLABLE, 2)
        );
        assert!(!SPACE_BEHAVIOR_NOTE.is_empty());
        assert!(!SPACE_BEHAVIOR_DISABLED_LAYOUT.is_empty());
        assert!(sf::valid(sf::VAL_SHIFT_ENTER_COMMIT_ONLY, 0) && sf::valid(sf::VAL_SHIFT_ENTER_COMMIT_ONLY, 1) && !sf::valid(sf::VAL_SHIFT_ENTER_COMMIT_ONLY, 2));
        assert!(!SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT.is_empty());
        assert!(!SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN.is_empty());
        assert_ne!(SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT, SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN);
        assert_eq!(SPACE_BEHAVIOR_LABELS.len(), usize::from(ws::SPACE_BEHAVIOR_MAX) + 1);
        assert_eq!(SPACE_BEHAVIOR_LABELS, &["選字（原有規則）", "句尾送出並加空格", "插入空格"]);
        assert!(sf::valid(ws::VAL_SHUANGPIN_CUSTOM_GEN, 0) && sf::valid(ws::VAL_SHUANGPIN_CUSTOM_GEN, u32::MAX));
        assert_eq!(LAYOUT_LABELS[2], "雙拼");
        assert_eq!(SHUANGPIN_BUILTIN_LABELS, &["微軟雙拼", "國標雙拼"]);
        assert_eq!(SHUANGPIN_ALL_LABELS, &["微軟雙拼", "國標雙拼", "自訂"]);
        assert_eq!(PUNCT_LAYOUT_LABELS[3], "拼音／雙拼");
        for (bit, _) in ws::HALF_PUNCT_ITEMS {
            assert!(sf::valid(ws::VAL_HALF_PUNCT_MASK, 1 << bit));
        }
        assert!(sf::valid(ws::VAL_FUZZY_FLAGS, 1 << 5));
        assert!(sf::valid(ws::VAL_HALF_PUNCT_MASK, ws::HALF_PUNCT_DEFAULT_MASK));
    }

    #[test]
    fn shuangpin_selection_mapping_and_bounds() {
        // Without a valid custom file, stored scheme 2 folds back to 0 (Microsoft).
        assert_eq!(shuangpin_selected_index(0, false), 0);
        assert_eq!(shuangpin_selected_index(1, false), 1);
        assert_eq!(shuangpin_selected_index(2, false), 0);
        assert_eq!(shuangpin_selected_index(99, false), 0);
        // With a valid custom file, 2 stays selected.
        assert_eq!(shuangpin_selected_index(0, true), 0);
        assert_eq!(shuangpin_selected_index(1, true), 1);
        assert_eq!(shuangpin_selected_index(2, true), 2);
        assert_eq!(shuangpin_selected_index(99, true), 0);
        // ComboRow selection -> stored value rejects INVALID_LIST_POSITION and out-of-range indices.
        assert_eq!(shuangpin_value_from_selection(gtk::INVALID_LIST_POSITION, false), None);
        assert_eq!(shuangpin_value_from_selection(gtk::INVALID_LIST_POSITION, true), None);
        assert_eq!(shuangpin_value_from_selection(0, false), Some(0));
        assert_eq!(shuangpin_value_from_selection(1, false), Some(1));
        assert_eq!(shuangpin_value_from_selection(2, false), None);
        assert_eq!(shuangpin_value_from_selection(2, true), Some(2));
        assert_eq!(shuangpin_value_from_selection(3, true), None);
    }

    #[test]
    fn candidate_forward_sensitivity_matrix() {
        for v in 0u8..=u8::MAX {
            assert_eq!(combo_selected_u8(u32::from(v)), Some(v));
        }
        assert_eq!(combo_selected_u8(256), None);
        assert_eq!(combo_selected_u8(u32::MAX - 1), None);
        assert_eq!(combo_selected_u8(gtk::INVALID_LIST_POSITION), None);

        assert!(!CANDIDATE_FORWARD_NOTE.is_empty());
        assert!(!CANDIDATE_FORWARD_DISABLED_LAYOUT.is_empty());
        assert!(!CANDIDATE_FORWARD_DISABLED_MS.is_empty());
        assert_ne!(CANDIDATE_FORWARD_NOTE, CANDIDATE_FORWARD_DISABLED_LAYOUT);
        assert_ne!(CANDIDATE_FORWARD_NOTE, CANDIDATE_FORWARD_DISABLED_MS);
        assert_ne!(CANDIDATE_FORWARD_DISABLED_LAYOUT, CANDIDATE_FORWARD_DISABLED_MS);

        for ks in [0u8, 1, 2, 3, u8::MAX] {
            for ly in [0u8, 1, 2, 3, 4, u8::MAX] {
                let expected = if ly >= 2 {
                    (false, Some(CANDIDATE_FORWARD_DISABLED_LAYOUT))
                } else if ks == 1 {
                    (false, Some(CANDIDATE_FORWARD_DISABLED_MS))
                } else {
                    (true, None)
                };
                assert_eq!(candidate_forward_state(ks, ly), expected, "ks={ks} ly={ly}");
            }
        }
    }

    /// Under the Microsoft key habit the row says that picking is from the right of the cursor, so its switch is on; the stored value stays.
    #[test]
    fn the_candidate_forward_switch_agrees_with_its_subtitle() {
        for stored in [false, true] {
            for ks in 0..3u8 {
                for ly in 0..4u8 {
                    let s = sf::parse(&format!("KeyScheme={ks}\nLayout={ly}\nCandidateForward={}\n", u8::from(stored)));
                    assert_eq!((s.key_scheme, s.layout, s.candidate_forward), (ks, ly, stored));
                    assert_eq!(candidate_forward_shown(&s), stored || (ks == 1 && ly <= 1), "stored={stored} ks={ks} ly={ly}");
                }
            }
        }
    }

    #[test]
    fn the_reset_row_counts_the_details_that_do_not_follow() {
        for ks in 0..3u8 {
            let base = format!("KeyScheme={ks}\n");
            assert_eq!(details_set(&sf::parse(&base)), 0);
            let one = [vec![(ws::VAL_SHIFT_PUNCT, 1)], Settings::ctrl_punct_writes(1).to_vec(), Settings::backtick_writes(1, ks).to_vec(), vec![(ws::VAL_SHIFT_LETTER, 1)]];
            let mut text = base;
            for (i, writes) in one.iter().enumerate() {
                assert_eq!(details_set(&sf::parse(&sf::apply("", &[&[(ws::VAL_KEY_SCHEME, u32::from(ks))], &writes[..]].concat()))), 1, "ks={ks} detail {i}");
                text = sf::apply(&text, writes);
                assert_eq!(details_set(&sf::parse(&text)), i + 1, "ks={ks}");
            }
            assert_eq!(details_set(&sf::parse(&sf::apply(&text, &all_follow_writes(ks)))), 0);
        }
        assert_eq!([0, 1, 4].map(details_subtitle), ["全部跟隨按鍵習慣", "已自訂 1 項", "已自訂 4 項"]);
    }

    /// A row gives its title as markup; the XML of the button takes it as it is.
    #[test]
    fn a_help_button_is_named_after_its_row() {
        let ui = info_button_ui(&esc("甲 & <乙>"));
        assert_eq!(ui.matches(">甲 &amp; &lt;乙&gt;的說明</property>").count(), 2, "{ui}");
    }

    #[test]
    fn selection_keys_sensitivity_matrix() {
        assert!(!SELECTION_KEYS_NOTE.is_empty() && !SELECTION_KEYS_DISABLED_LAYOUT.is_empty());
        assert_ne!(SELECTION_KEYS_NOTE, SELECTION_KEYS_DISABLED_LAYOUT);
        for ly in 0u8..=u8::MAX {
            let expected = if ly >= 2 { (false, Some(SELECTION_KEYS_DISABLED_LAYOUT)) } else { (true, None) };
            assert_eq!(selection_keys_state(ly), expected, "ly={ly}");
        }
    }

    #[test]
    fn marking_a_word_is_a_switch_that_never_stores_the_value_for_following() {
        let read = |v: u32| sf::parse(&format!("KeyScheme=1\n{}={v}\n", ws::VAL_USER_WORD_MARKING)).user_word_marking_on();
        assert!(read(switch_value(ws::VAL_USER_WORD_MARKING, true)) && !read(switch_value(ws::VAL_USER_WORD_MARKING, false)));
        assert_eq!([false, true].map(|on| switch_value(ws::VAL_USER_WORD_MARKING, on)), [2, 1]);
        assert_eq!([false, true].map(|on| switch_value(ws::VAL_HALF_PUNCT, on)), [0, 1]);
        for layout in 0..=u8::MAX {
            let want = if layout <= 1 { (true, None) } else { (false, Some("雙拼與漢語拼音不使用此設定")) };
            assert_eq!(user_word_marking_state(layout), want, "layout {layout}");
        }
        assert!(USER_WORD_MARKING_NOTE.ends_with("IBus 認不出 App，在密碼管理器裡也能加入。"));
    }

    #[test]
    fn space_behavior_sensitivity_matrix() {
        assert_eq!(combo_selected_u8(gtk::INVALID_LIST_POSITION), None);
        assert!(!SPACE_BEHAVIOR_NOTE.is_empty());
        assert!(!SPACE_BEHAVIOR_DISABLED_LAYOUT.is_empty());
        assert_ne!(SPACE_BEHAVIOR_NOTE, SPACE_BEHAVIOR_DISABLED_LAYOUT);
        assert!(!SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT.is_empty());
        assert!(!SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN.is_empty());
        assert_ne!(SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT, SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN);

        for ly in 0u8..=u8::MAX {
            let expected = if ly >= 2 { (false, Some(SPACE_BEHAVIOR_DISABLED_LAYOUT)) } else { (true, None) };
            assert_eq!(space_behavior_state(ly), expected, "ly={ly}");
        }
        for ly in 0u8..=u8::MAX {
            let expected = if ly == 3 { SHIFT_ENTER_COMMIT_ONLY_NOTE_PINYIN } else { SHIFT_ENTER_COMMIT_ONLY_NOTE_DEFAULT };
            assert_eq!(shift_enter_commit_only_note(ly), expected, "ly={ly}");
        }
    }

    /// The subtitle says what following the habit is: it names the item that does the same (docs/spec/keys-and-composition.md §4.1.5), and nothing else.
    #[test]
    fn the_key_habit_details_say_what_following_is() {
        let follow = |what: &str| format!("跟隨按鍵習慣時：{what}");
        for (ks, ctrl, backtick, letter) in [(0u8, "關閉", "輸入間隔號「·」", "開始打英文"), (1, "開啟", "下一個鍵打全形", "插入大寫字母"), (2, "關閉", "開啟特殊符號表", "開始打英文")] {
            assert_eq!(ctrl_punct_state(ks), (true, follow(ctrl)));
            assert_eq!(backtick_state(ks, 0), (true, follow(backtick)));
            assert_eq!(backtick_state(ks, 1), (true, follow(backtick)));
            assert_eq!(shift_letter_state(ks, 0), (true, follow(letter)));
            assert_eq!(shift_letter_state(ks, 1), (true, follow(if ks == 1 { letter } else { "先送出組字區的字" })));
            for ly in [0, 1] {
                assert_eq!(shift_punct_state(ks, ly), if ks == 1 { (true, follow("半形")) } else { (false, SHIFT_PUNCT_DISABLED_SCHEME.to_owned()) });
            }
            for ly in [2, 3] {
                for s in [shift_punct_state(ks, ly), backtick_state(ks, ly), shift_letter_state(ks, ly)] {
                    assert_eq!(s, (false, DETAIL_DISABLED_LAYOUT.to_owned()), "ks={ks} ly={ly}");
                }
            }
        }
        // 全部跟隨按鍵習慣: whatever was stored, every detail follows, also after another key habit is chosen.
        for ks in 0..3u8 {
            let text = format!("KeyScheme={ks}\nShiftPunct=1\nCtrlPunctMode=2\nCtrlPunct=1\nBacktickKey=1\nSymbolMenu=0\nShiftLetter=2\n");
            for later in 0..3u32 {
                let s = sf::parse(&sf::apply(&sf::apply(&text, &all_follow_writes(ks)), &[(ws::VAL_KEY_SCHEME, later)]));
                assert_eq!((s.shift_punct, s.ctrl_punct_choice(), s.backtick_choice(), s.shift_letter), (0, 0, 0, 0));
            }
        }
        // A switch of the key habit writes nothing else, so the older `SymbolMenu` keeps its meaning for the next one.
        let after = sf::apply("KeyScheme=2\n", &[(ws::VAL_KEY_SCHEME, 1)]);
        assert_eq!(after, "KeyScheme=1\n");
        assert_eq!(sf::parse(&after).backtick_choice(), 0);
    }

    #[test]
    fn browser_first_syllable_sensitivity_matrix_and_learning_status_texts() {
        for ly in 0u8..=u8::MAX {
            for pred in [false, true] {
                let expected = if ly >= 2 {
                    (false, Some(BROWSER_FIRST_SYLLABLE_DISABLED_LAYOUT))
                } else if !pred {
                    (false, Some(BROWSER_FIRST_SYLLABLE_DISABLED_PREDICTION))
                } else {
                    (true, None)
                };
                assert_eq!(browser_first_syllable_state(ly, pred), expected, "ly={ly} pred={pred}");
            }
        }

        let statuses = [
            sf::status::LearningStatus::Ok,
            sf::status::LearningStatus::Unavailable,
            sf::status::LearningStatus::CannotSave,
            sf::status::LearningStatus::NotReady,
            sf::status::LearningStatus::NotRunning,
            sf::status::LearningStatus::UnsafeRuntime,
        ];
        let texts: Vec<&str> = statuses.iter().map(|&s| learning_status_text(s)).collect();
        for (i, t) in texts.iter().enumerate() {
            assert!(!t.is_empty(), "status {i} text must not be empty");
            for j in (i + 1)..texts.len() {
                assert_ne!(texts[i], texts[j], "status {i} and {j} texts must be distinct");
            }
        }
    }

    /// Clearing what was learned says what stays (docs/spec/user-words.md §3.3).
    #[test]
    fn clearing_learned_memory_says_that_the_added_words_stay() {
        assert!(CLEAR_LEARNING_BODY.ends_with("。自訂詞會留著。"));
    }

    #[test]
    fn esc_escapes_pango_markup() {
        let escaped = esc("<script>&\"'a");
        assert!(!escaped.contains('<') && !escaped.contains('>'));
        assert!(escaped.contains("&lt;") && escaped.contains("&gt;") && escaped.contains("&amp;") && escaped.contains("&quot;"));
    }

    #[test]
    fn validate_shuangpin_bytes_accepts_valid_and_rejects_bad() {
        let valid = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ","h":"ㄏ","q":"ㄅ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"],"hk":["ㄏㄠ"],"q;":["ㄅㄧㄥ"]}}"#;
        assert!(validate_shuangpin_bytes(valid.as_bytes()));
        assert!(!validate_shuangpin_bytes(b""));
        assert!(!validate_shuangpin_bytes(b"{}"));
        assert!(!validate_shuangpin_bytes(&vec![b' '; sf::shuangpin::MAX_SCHEME_BYTES + 1]));
    }

    #[test]
    fn parse_cli_args_is_strict() {
        use std::ffi::OsStr;
        #[cfg(unix)]
        use std::os::unix::ffi::OsStrExt;

        assert_eq!(parse_cli_args::<[&str; 0], _>([]), CliAction::RunGui);
        assert_eq!(parse_cli_args(["--version"]), CliAction::PrintVersion);
        assert_eq!(parse_cli_args(["--unknown"]), CliAction::InvalidUsage);
        assert_eq!(parse_cli_args(["-v"]), CliAction::InvalidUsage);
        assert_eq!(parse_cli_args(["-V"]), CliAction::InvalidUsage);
        assert_eq!(parse_cli_args(["--version", "extra"]), CliAction::InvalidUsage);
        assert_eq!(parse_cli_args(["extra", "--version"]), CliAction::InvalidUsage);
        assert_eq!(parse_cli_args(["--version=1"]), CliAction::InvalidUsage);
        assert_eq!(parse_cli_args([""]), CliAction::InvalidUsage);
        #[cfg(unix)]
        assert_eq!(parse_cli_args([OsStr::from_bytes(b"\xff")]), CliAction::InvalidUsage);
        assert!(!CLI_VERSION.is_empty());
    }

    #[test]
    fn entry_points_name_one_absolute_path() {
        // LINUX-C7 §2.5 item 1: no arguments, no field codes, no D-Bus activation.
        for desktop in [include_str!("../data/dev.bopomola.Settings.desktop"), include_str!("../data/ibus-setup-bopomola.desktop")] {
            let execs: Vec<&str> = desktop.lines().filter_map(|l| l.strip_prefix("Exec=")).collect();
            assert_eq!(execs, vec![SETUP_PATH]);
            assert!(!desktop.contains("DBusActivatable") && !desktop.contains('%'));
        }
        assert!(include_str!("../data/ibus-setup-bopomola.desktop").contains("\nNoDisplay=true\n"));
        let component = include_str!("../../engine/data/bopomola.xml.in");
        assert!(component.contains("<setup>@SETTINGS@</setup>"));
        assert!(!SETUP_PATH.contains(' ') && SETUP_PATH.starts_with('/'));
    }
}
