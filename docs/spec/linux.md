# Linux 版：常駐引擎與 IBus 入口

範圍：Linux 版的組成、按鍵與輸出的資料流、檔案位置、隱私與已知限制。現在的內容是第一片（LINUX-C1）：一支常駐引擎，本身是 IBus 引擎，能在 GNOME 打字、開候選、選字、送出。fcitx5 入口、預測列、中英提示、隱私閘門、學習、設定程式與打包是之後的片，這份規格跟著補。

## 1. 組成

- `linux/engine`（套件與執行檔 `bopomola-engine`）：每個使用者工作階段一支，是唯一載入模型的程序。
- 狀態機沿用 Windows 常駐程序（`windows/host/src` 的 `engine.rs`、`rerank.rs`、`pred.rs`、`profile.rs`、`diag.rs`、`guard.rs`、`startup.rs`，以及 `windows/tip/src/timing.rs`），用 `#[path]` 共用同一份原始碼，不複製、不改 Windows 的行為；線上格式與設定型別沿用 `windows/proto`。重排、預測、擁有者切換的規則與 `docs/spec/windows-tip.md` §5.2 相同。
- 函式庫的部分（`keys`、`config`，以及只在 Unix 編的 `ibus_types`）是純函式，不用匯流排就能測（Linux 的 CI 與 macOS 本機）；執行檔只在 Unix 有內容，其他平台編成空程式。
- 依賴：核心（`core`）、`windows/proto`、`zbus`（純 Rust 的 D-Bus，只在 Unix）。

## 2. IBus 入口

- **啟動**：IBus 的 component（`linux/engine/data/bopomola.xml.in`，安裝時把 `@ENGINE@` 換成引擎路徑）的 `<exec>` 是 `bopomola-engine --ibus`。ibus-daemon 在使用者選到善解時啟動它。引擎連上 IBus 的匯流排（環境變數 `IBUS_ADDRESS`，沒有時用 `ibus address` 的輸出），取得名稱 `org.freedesktop.IBus.Bopomola`，在 `/org/freedesktop/IBus/Factory` 提供 `org.freedesktop.IBus.Factory`。匯流排連線一斷（ibus-daemon 結束或重啟），引擎就結束；重啟的 daemon 會照 `<exec>` 再啟動一支。
- **模型**：在匯流排之外的執行緒載入（`BOPOMOLA_DATA` 指的資料夾底下的 `data/`，沒設時是 `/usr/share/bopomola/data/`）。載入完成前所有按鍵直通給 App。
- **引擎物件**：每次 `CreateEngine("bopomola")` 新增一個 `/org/freedesktop/IBus/Engine/<n>`，提供 `org.freedesktop.IBus.Engine` 與 `org.freedesktop.IBus.Service`（`Destroy` 時放掉這個輸入情境並移除物件）。每個引擎物件是一個擁有者（`Owner { conn: 1, ctx: n }`），同一時間只有一個擁有組字。
- **識別字**：component、引擎名、匯流排名稱都用 `bopomola`，不用 `shanjie`。
- **只用 IBus 1.5.26 就有的介面**（Ubuntu 22.04 是最舊的支援版本）：組字只送底線屬性，不送 1.5.33 才有的 `TYPE_HINT`；`FocusId` 與 `ActiveSurroundingText` 屬性回 false。

## 3. 按鍵

- `ProcessKeyEvent(keyval, keycode, state)` 照 `keys::map_key` 轉成核心的按鍵（`kind`、`ch`、`modifiers`）：
  - 注音排列是實體鍵位：字元鍵取 **evdev 鍵碼**對應的美式鍵帽（不按 Shift 的字元），不看 keysym，所以 XKB 用 Dvorak 或其他排列時注音鍵位不變。
  - 特殊鍵（空白、Enter、數字鍵盤 Enter、Backspace、Delete、Esc、方向鍵、Home、End、Tab、Shift+Tab）看 keysym；Page Up／Page Down 只在候選窗開著時給核心。
  - 修飾鍵：Shift → `MOD_SHIFT`、Control → `MOD_CONTROL`、Caps Lock → `MOD_CAPS`；Alt、AltGr（Mod5）、Super、Hyper、Meta 按著時、放開事件、表外的鍵一律直通給 App。
- 按鍵習慣：預設 `key_scheme` 0（Mac 規則）加標點排列 1（小麥，見 §4.1 的設定檔），標點候選表是 Windows 的那一張（`windows/host/src/engine.rs` 的 `WINDOWS_PUNCT_TABLE`），所以 `—`、`…` 打得出來。第三套「新酷音」習慣是之後的片。
- 19 個台灣日常全形標點在這個模式的打法（↓ 開的標點候選把打出的標點算第 1 項，`docs/spec/keys-and-composition.md` §8.3）：

  | 標點 | 打法 | 標點 | 打法 |
  |---|---|---|---|
  | ， | `Shift+,` | 『 | `Shift+[` |
  | 。 | `Shift+.` | 』 | `Shift+]` |
  | 、 | `'` | （ | `Shift+9` |
  | ； | `Shift+'` | ） | `Shift+0` |
  | ： | `Shift+;` | 【 | `[` 再 ↓ 選第 7 項 |
  | ？ | `Shift+/` | 】 | `]` 再 ↓ 選第 7 項 |
  | ！ | `Shift+1` | 《 | `[` 再 ↓ 選第 3 項 |
  | 「 | `[` | 》 | `]` 再 ↓ 選第 3 項 |
  | 」 | `]` | — | `'` 再 ↓ 選第 5 項 |
  | … | `Shift+.` 再 ↓ 選第 9 項 | | |

## 4. 輸出

核心算組字、候選與送出的字串；入口只做格式轉換（`ibus_types`）：

- `commit` 非空 → `CommitText`。
- 組字（`preedit`）→ `UpdatePreeditText`，整段底線、游標換算成字元數、模式 `PREEDIT_COMMIT`：失焦（`focus_out`／`disable`）時由 IBus 把畫面上的組字送出一次，引擎只清狀態（`release`）與隱藏候選窗，所以打到一半的注音不會無聲消失；`reset` 則釋放狀態、隱藏候選窗並立即送出空白不可見的 `UpdatePreeditText` 清除殘留組字。
- 候選窗開著（`candidate_selected >= 0`）→ `UpdateLookupTable`：一次送可見的一頁，標籤 1–9，游標在選取的那一項，直排或橫排照 `candidate_vertical`；關著 → `HideLookupTable`。
- 滑鼠點候選（`CandidateClicked`）→ 核心的 `pick`；候選窗開著時滑鼠捲動（`CursorUp`／`CursorDown`）→ 核心的方向鍵選取（直排送 ↑／↓，橫排送 ←／→，維持 `NO_LEARNING`）。

### 4.1 設定檔

- 引擎啟動時讀一次 `$XDG_CONFIG_HOME/bopomola/settings.conf`（沒設或不是絕對路徑時用 `~/.config/bopomola/settings.conf`），之後不再讀；改了要重新啟動引擎。熱重載是下一片。
- 格式：一行一個 `名稱=數字`，名稱與值域和 Windows 的設定值相同（`KeyScheme`、`PunctLayout`、`Rerank`、`RerankLevel`、`CandidateVertical`、詞包 `PackAcg` 等，`windows/proto/src/settings.rs`）；`#` 開頭的行是註解；不認得的名稱、沒有 `=` 的行、不是數字的值都略過；超出範圍的值改用預設。最多讀 64 KiB。
- 沒有檔或讀不到時用預設：與 Windows 相同，只有 `KeyScheme` 預設 0、`PunctLayout` 預設 1。
- 預測（`Prediction`）在這一片一律關：預測列（Tab）還沒有畫面，開著時 Tab 會進入看不見的一列、↓ 的候選窗會先列預測項目。

## 5. 隱私（R2）與學習

- 組字、送出字串、候選、按鍵不進任何 log、journal、檔案或錯誤訊息；stderr 只有固定的英文狀態句。
- 學習在這一片一律關著：每個按鍵帶 `LearnAuth { write: false, read: false }`，不開也不寫 `$XDG_DATA_HOME/bopomola/`。IBus 的 purpose／hints 隱私閘門、Linux 的學習檔獨占鎖（`flock`，拿不到就只在記憶體學）做好之後才開學習。
- 不讀前文、不辨識 App（`ClientPolicy` 沒有 App 身分）。

## 6. 驗證

- `cargo test -p bopomola-engine`：鍵碼與鍵帽、Shift 標點保留不按 Shift 的鍵帽、特殊鍵與修飾鍵（含 AltGr 直通）、設定檔讀取與夾限（預測保持關閉）、IBus 物件的 D-Bus 型別、UTF-16 游標換算。
- `linux/engine/e2e/e2e.sh <引擎執行檔>`：在私有的 D-Bus 工作階段與私有 ibus-daemon（暫存資料夾裡的 socket、`IBUS_COMPONENT_PATH` 指到暫存的 component）用 PyGObject 客戶端送鍵：`hk4g4` 加 Enter 送出「測試」；↓ 開候選、按 2、Enter 送出第二個候選；§3 的 19 個標點逐一送出相符；`$XDG_DATA_HOME/bopomola` 沒有被建立。CI 的 `linux-engine` job（ubuntu-24.04）每次跑。
- 實機：GNOME（Ubuntu 24.04 的 GNOME 46、Fedora 45 的 GNOME 51）在 GNOME 文字編輯器與 Firefox 打 `hk4g4` 加 Enter、↓ 開候選、按 2 選字；Ubuntu 24.04 另外在 Firefox 逐一打 §3 的 19 個標點。

## 7. 已知限制（這一片）

- 預測列（預測在這一片關著）、中英提示、單按 Shift、設定程式與熱重載、purpose／hints 隱私閘門、學習、fcitx5 入口都還沒有。
- 語意校正的結果只在 Enter 時套用（Enter 前等重排，同 Windows），打字中途不會更新畫面上的組字。
- 展開的候選網格（Tab）在 IBus 是一長串清單；原生面板沒有網格。
- GNOME 50 以前的 GNOME Shell 不轉送組字屬性，GNOME Wayland 的 App 只看得到整段底線。
- 引擎程序被結束（當掉或被殺）時，ibus-daemon 不會再啟動它：之後的鍵直接以英文字母送進 App，換到別的視窗也一樣；組字區打到一半的注音會原樣留在 App 裡。自動重啟是下一片的工作。
