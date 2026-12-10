# Linux 版：常駐引擎與 IBus 入口

範圍：Linux 版的組成、按鍵與輸出的資料流、檔案位置、隱私與已知限制。現在的內容是 LINUX-C1 與 LINUX-C2S：一支常駐引擎，本身是 IBus 引擎，能在 GNOME 打字、開候選、選字、送出；IBus 的隱私閘門、學習檔獨占鎖與學習、設定檔熱重載、引擎當掉後自動重啟。fcitx5 入口、預測列、中英提示、設定程式與打包是之後的片，這份規格跟著補。

## 1. 組成

- `linux/engine`（套件與執行檔 `bopomola-engine`）：每個使用者工作階段一支，是唯一載入模型的程序。
- 狀態機沿用 Windows 常駐程序（`windows/host/src` 的 `engine.rs`、`rerank.rs`、`pred.rs`、`profile.rs`、`diag.rs`、`guard.rs`、`startup.rs`，以及 `windows/tip/src/timing.rs`），用 `#[path]` 共用同一份原始碼，不複製、不改 Windows 的行為；線上格式與設定型別沿用 `windows/proto`。重排、預測、擁有者切換的規則與 `docs/spec/windows-tip.md` §5.2 相同。
- 函式庫的部分不用匯流排就能測（Linux 的 CI 與 macOS 本機）：`keys`、`config`、`privacy`、`restart` 各平台都編；`ibus_types`、`reload`、`watchdog` 只在 Unix；`learnlock`、`supervisor` 只在 Linux（`flock`、`prctl`、pidfd、`/proc`）。執行檔只在 Unix 有內容，其他平台編成空程式。
- 依賴：核心（`core`）、`windows/proto`、`zbus`（純 Rust 的 D-Bus）、`libc`（後兩者只在 Unix）。
- cargo feature `dev`（開發建置，套件不開）：監督程序改執行 `/proc/self/exe`、引擎檔可以是使用者自己的、`BOPOMOLA_DATA` 才有效。CI 的 E2E 用它。

## 2. IBus 入口

- **啟動**：IBus 的 component（`linux/engine/data/bopomola.xml.in`，安裝時把 `@ENGINE@` 換成引擎路徑）的 `<exec>` 是 `bopomola-engine --ibus`。ibus-daemon 在使用者選到善解時啟動它；它是監督程序，見 §2.1。真正的引擎是它啟動的工作程序 `bopomola-engine --ibus-worker`：連上 IBus 的匯流排（只看環境變數 `IBUS_ADDRESS`，沒有就以結束碼 3 結束，不再執行 `ibus address`），取得名稱 `org.freedesktop.IBus.Bopomola`，在 `/org/freedesktop/IBus/Factory` 提供 `org.freedesktop.IBus.Factory`。匯流排連線一斷（ibus-daemon 結束或重啟），工作程序以 0 結束、監督程序跟著結束；重啟的 daemon 會照 `<exec>` 再啟動一支。
- **不留傾印**：兩個程序在 `main` 一開始先裝靜音的 panic hook（`guard::install_hook()`；不裝任何 log／tracing），再 `prctl(PR_SET_DUMPABLE, 0)`、`setrlimit(RLIMIT_CORE, 0)`：當掉時的 core dump 會帶出組字、送出字串與記憶體裡的學習資料（R2），自動重啟讓當掉變成常態。同一個帳號的其他程序讀不到這兩個程序的 `/proc/<pid>/environ`（E2E 實測；可傾印的 daemon 同一項讀得到，當對照）。
- **模型**：在匯流排之外的執行緒載入（`/usr/share/bopomola/data/`；開發建置先看 `BOPOMOLA_DATA` 指的資料夾底下的 `data/`）。載入完成前所有按鍵直通給 App。
- **引擎物件**：每次 `CreateEngine("bopomola")` 新增一個 `/org/freedesktop/IBus/Engine/<n>`，提供 `org.freedesktop.IBus.Engine` 與 `org.freedesktop.IBus.Service`（`Destroy` 時放掉這個輸入情境並移除物件）。每個引擎物件是一個擁有者（`Owner { conn: 1, ctx: n }`），同一時間只有一個擁有組字。
- **識別字**：component、引擎名、匯流排名稱都用 `bopomola`，不用 `shanjie`。
- **只用 IBus 1.5.26 就有的介面**（Ubuntu 22.04 是最舊的支援版本）：組字只送底線屬性，不送 1.5.33 才有的 `TYPE_HINT`；`FocusId` 與 `ActiveSurroundingText` 屬性回 false（§5.1）。

### 2.1 監督程序與自動重啟

- `bopomola-engine --ibus` 不載入模型、不連匯流排。啟動時先取得 IBus 的位址：有 `IBUS_ADDRESS`（非空）就用它，否則執行絕對路徑 `/usr/bin/ibus address`（不經 `PATH`），去掉前後空白後必須以 `unix:` 開頭；都不成立就以結束碼 3 結束（ibus-daemon 以 `<exec>` 啟動的程序環境裡沒有 `IBUS_ADDRESS`，探針 P1 在 IBus 1.5.29 量到）。位址以 `IBUS_ADDRESS` 交給工作程序。再核對工作程序的執行檔，不合格就以 6 結束。
- **執行檔**：與監督程序同一個檔，是建置時寫死的常數（component 的 `@ENGINE@`；建置時的環境變數 `BOPOMOLA_ENGINE_PATH`，沒設是 `/usr/libexec/bopomola-engine`），不經 `PATH`、不讀執行期的環境變數。啟動前核對：一般檔、擁有者是 root、沒有群組與其他人的寫入位元（打包的健全檢查）。正式建置不執行 `/proc/self/exe`（套件升級後它指向舊 inode，舊程式配新資料可能一直當掉）；開發建置（`dev`）改用 `/proc/self/exe`，擁有者也可以是有效 uid。
- **傳給工作程序的環境**只有 `IBUS_ADDRESS`（上面取得的位址）、`HOME`、`LANG`、`XDG_*`、`LC_*`（開發建置另加 `BOPOMOLA_DATA`），其餘清掉（`PATH`、`LD_*`、`RUST_LOG` 等不會進去）。參數是 `--ibus-worker`，重啟後的那幾支另加 `--restarted`。
- **父程序消失**：工作程序在 exec 前設 `PR_SET_PDEATHSIG(SIGTERM)`，接著核對 `getppid()` 仍是監督程序，不是就不 exec（設定之前監督程序已經死掉的情況）；這個設定跨 exec 保留，所以監督程序被 KILL 時不會留下拿著匯流排名稱與學習鎖的孤兒。
- **重啟策略**：工作程序以 0 結束（匯流排斷線）時監督程序也以 0 結束。非 0 結束、被訊號結束或啟動失敗都算非正常結束（結束碼 3、4、5 也是永久性失敗，同樣只在退避上限內重試）：重啟前等 0.5、1、2、4 秒；60 秒內第 5 次非正常結束時不再重啟，監督程序以 7 結束，之後沒有引擎（各桌面的行為見 §7）；工作程序跑滿 60 秒就把計數與退避歸零。stderr 每次一行固定英文。
- **訊號**：監督程序用 signalfd 收 TERM／HUP，以 `pidfd_open`＋`pidfd_send_signal` 轉送給工作程序（Linux ≥ 5.3；沒有 pidfd 時以 6 結束），最多等 3 秒，未結束就對同一個 pidfd 送 KILL，回收後才結束。監督程序只對自己的子程序送訊號。
- **卡住**：工作程序的每個 D-Bus 方法執行期間登記開始時間，一條看門狗執行緒每秒檢查，超過 5 秒沒完成就 `abort()`（不留傾印），交給監督程序重啟（例如學習檔在網路檔案系統上寫入卡住時，整個 zbus 執行器與所有輸入情境會等到 D-Bus 逾時）。
- **重啟後重建引擎物件**：新的工作程序取得匯流排名稱後，ibus-daemon 不會自己替已有焦點的輸入情境或新視窗再呼叫 `CreateEngine`，而且引擎程序死掉後 IBus 的 `GlobalEngine` 變成未設定（探針 P1）。所以重啟後的工作程序（`--restarted`；第一次啟動不做）在另一條執行緒（不擋 Factory 的服務）重新選取引擎：Factory 收到第一個 `CreateEngine` 時記下；加入匯流排後 0、0.25、0.5、1、2、3、4、5 秒（以實際經過的時間計，過了 5 秒就不再開始新的一輪）各檢查一次，已收到 `CreateEngine` 就停；否則讀 `GlobalEngine`，**只在未設定**（`Get` 回「No global engine」錯誤）時呼叫 `SetGlobalEngine("bopomola")`；讀到 `bopomola`（Factory 還沒收到 `CreateEngine` 時只可能是舊引擎還沒被拿掉，新的引擎一定經過我們的 Factory）或讀不到，這一輪跳過；讀到別的名稱（使用者切到別的輸入來源）就永久停止，不再呼叫，免得按鍵用善解組字、GNOME 頂列卻顯示別的來源。`Get` 與 `SetGlobalEngine` 各最多等 1 秒。5 秒後仍沒有 `CreateEngine` 就放棄（之後的鍵見 §7）。只在未設定時呼叫，是因為 `SetGlobalEngine` 會取消同一個輸入情境上其他未完成的換引擎請求（含 GNOME Shell 的）。每一輪記一行固定英文，例如 `bopomola-engine: reselect round 3 global=unset call=ok created=false`（`global` 是 `unset`／`ours`／`other`／`unknown`，因已收到 `CreateEngine` 而沒讀時是 `none`；`call` 是 `none`、`ok`、daemon 回的 D-Bus 錯誤名稱，或本機的 `timeout`／`failed`；`created` 是 `true`／`false`），不含任何引擎名稱、路徑或打過的字；這一行寫到 stderr，並以 systemd journal 的原生協定（一個 datagram，`SYSLOG_IDENTIFIER=bopomola-engine`、`PRIORITY=6`）送到寫死的 `/run/systemd/journal/socket`，socket 不存在或送不出就略過（不重試、不影響重選），可用 `journalctl -t bopomola-engine` 讀。開關是 `ibus.rs` 的 `SET_GLOBAL_ENGINE_ON_RESTART`（開）。重試的原因：IBus 1.5.29（Ubuntu 24.04）上呼叫一次就成功；IBus 1.5.35（Fedora 45）上沒有掛匯流排監聽時，呼叫一次會漏（新的工作程序 300 ms 內出現，3 秒後打字沒有出字，手動 `SetGlobalEngine` 立刻恢復），掛著監聽時都成功。〔推論〕漏掉的順序：新程序搶在 daemon 處理完舊連線斷線之前讀 `GlobalEngine`，讀到的還是舊的 `bopomola`，呼叫落在舊的狀態上，之後舊引擎被拿掉、`GlobalEngine` 變成未設定，就沒有人再呼叫。IBus 1.5.26–1.5.28 還沒量，那些版本上重啟後不保證重建。
- **stderr 看不到**：ibus-daemon（不帶 `--verbose`）啟動 component 時把它的 stdout、stderr 接到 `/dev/null`，所以監督程序與工作程序的 stderr 只在引擎不經 ibus-daemon 啟動時看得到；重選的每一輪另外送進 journal（識別字 `bopomola-engine`）。
- **組字中當掉**：IBus 照 `PREEDIT_COMMIT` 把畫面上的組字送出，這一片不改。

## 3. 按鍵

- `ProcessKeyEvent(keyval, keycode, state)` 照 `keys::map_key` 轉成核心的按鍵（`kind`、`ch`、`modifiers`）：
  - 注音排列是實體鍵位：字元鍵取 **evdev 鍵碼**對應的美式鍵帽（不按 Shift 的字元），不看 keysym，所以 XKB 用 Dvorak 或其他排列時注音鍵位不變。
  - 特殊鍵（空白、Enter、數字鍵盤 Enter、Backspace、Delete、Esc、方向鍵、Home、End、Tab、Shift+Tab）看 keysym；Page Up／Page Down 只在候選窗開著時給核心。
  - 修飾鍵：Shift → `MOD_SHIFT`、Control → `MOD_CONTROL`、Caps Lock → `MOD_CAPS`；Alt、AltGr（Mod5）、Super（`SUPER_MASK` 或 Mod4；GNOME Shell 送 Super+Space 只帶 Mod4）、Hyper、Meta 按著時、放開事件、表外的鍵一律直通給 App。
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
- 滑鼠點候選（`CandidateClicked`）→ 核心的 `pick`；候選窗開著時滑鼠捲動（`CursorUp`／`CursorDown`）→ 核心的方向鍵選取（直排送 ↑／↓，橫排送 ←／→）。兩者都照 §5.1 的閘門取學習權限；`PasswordOrPin` 下不呼叫核心。

### 4.1 設定檔

- 位置：`$XDG_CONFIG_HOME/bopomola/settings.conf`（沒設或不是絕對路徑時用 `~/.config/bopomola/settings.conf`）。
- **讀取**（啟動與每次重載同一個函式）：`open(O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)`，對檔案描述元 `fstat`：一般檔、擁有者是有效 uid、連結數 1、不超過 64 KiB（超過整份不用，不截斷）；讀完再 `fstat` 一次，變了就算讀不到；不是 UTF-8 或含 NUL 整份不用；開頭的 UTF-8 BOM 去掉。符號連結、FIFO、別人的檔、硬連結都不讀。
- 格式：一行一個 `名稱=數字`，名稱與值域和 Windows 的設定值相同（`KeyScheme`、`PunctLayout`、`Rerank`、`RerankLevel`、`CandidateVertical`、詞包 `PackAcg` 等，`windows/proto/src/settings.rs`）；`#` 開頭的行是註解；不認得的名稱、沒有 `=` 的行、不是數字的值都略過；超出範圍的值改用預設。另外：一行超過 256 位元組略過；同名重複時取最後一次；值後面接 `# 註解` 的那一行整行略過（值不是數字）；`+1` 照 Rust 的 `u32` 解析接受；CRLF 行尾照常處理。
- 啟動時沒有檔、讀不到或被拒用預設：與 Windows 相同，只有 `KeyScheme` 預設 0、`PunctLayout` 預設 1。
- **熱重載**：一條背景執行緒每 1 秒以 `fstatat(AT_SYMLINK_NOFOLLOW)` 看設定檔的（裝置、inode、大小、mtime 奈秒、ctime 奈秒）；某次輪詢發現變了、下一次輪詢仍是同一組值才讀（最壞約 2 秒加讀取與套用），讀到的描述元那組值和兩次輪詢不同就下一輪再讀；檔案消失也要連續兩次才回預設；只有 `NotFound` 算消失，其他 stat 錯誤（例如上層資料夾失去搜尋權限的 `EACCES`）保留目前設定，並把消失的計數歸零（之後的消失要再連續兩次）。重載時被拒（上面的讀取規則）保留目前設定、不套用，到檔案再變才重讀。套用的判斷與 Windows 常駐程序相同（`windows/host/src/settings_reg.rs` 的 `ReloadDriver::apply`）：沒有任何影響就不動；詞包或排列變了就從共用的 `ShanjieShared` 重建（重建之間至少隔 500 ms；重建失敗保留現有引擎與詞包、排列，其餘照套）；其他就地套用。
- 預測（`Prediction`）在這一片一律關：預測列（Tab）還沒有畫面，開著時 Tab 會進入看不見的一列、↓ 的候選窗會先列預測項目。

## 5. 隱私（R2）與學習

- 組字、送出字串、候選、按鍵不進任何 log、journal、檔案或錯誤訊息；stderr 只有固定的英文狀態句（不含路徑）。
- 不讀前文、不辨識 App（`ClientPolicy` 沒有 App 身分）。

### 5.1 隱私閘門（IBus `ContentType`）

- 每個引擎物件各自一份等級，`ContentType` 屬性被寫入時重算。只看 `(purpose, hints)` 的原始位元，不看 daemon 的版本（較新的客戶端在舊 daemon 上也可能送 `HIDDEN_TEXT`）；purpose 是列舉（用 `==` 比），hints 是位元欄（用 `&` 測）。數值取自 IBus 的 `src/ibustypes.h`，E2E 每次對照安裝的 IBus：

  | 等級 | 條件 | 行為 |
  |---|---|---|
  | `PasswordOrPin` | purpose 是 `PASSWORD`（8）或 `PIN`（9），或 hints 有 `HIDDEN_TEXT`（`1 << 12`，IBus 1.5.34 起） | 每個按鍵直通給 App（`ProcessKeyEvent` 回 false、不送進核心）；`CandidateClicked`、`CursorUp`／`CursorDown`、`PageUp`／`PageDown` 不呼叫核心；不開候選窗；不讀不寫學習 |
  | `PrivateOnly` | hints 有 `PRIVATE`（`1 << 11`，IBus 1.5.26 起），且不是上一級 | 照常組字與選字；學習不寫、照常讀（同 Windows `PRIVATE_ONLY`） |
  | `Normal` | 其他，含從未收到 `ContentType`（`(0, 0)` 是 `FREE_FORM`）；不認得的 purpose 值與 hints 位元不改等級 | 學習可寫可讀（只在 §5.2 的 store 開著時才真的寫） |

- **取樣**：每次呼叫共用 `engine.rs` 裡可能學習或讀學習的函式之前（`ProcessKeyEvent`、`CandidateClicked`、`CursorUp`／`CursorDown`，以及之後新增的入口），用這個引擎物件當下的等級算 `LearnAuth`，不快取。
- **組字的隱私是黏著的**：引擎物件記「這段組字是否曾在 `PrivateOnly` 或更嚴的等級下」（按鍵送進核心時取樣，組字中 `ContentType` 改成 `PrivateOnly` 或更嚴時也記，即使中間沒有按鍵；沒有組字時改 `ContentType` 不記，焦點經過隱私欄位不影響下一段組字），核心回覆的組字區為空（送出、取消）或組字被放掉時才清掉；`LearnAuth.write = (等級 == Normal) && !曾隱私`（共用 `engine.rs` 送出時用最近一鍵的寫入權）。所以在隱私欄位打到一半、欄位改回一般再按 Enter，也不學。
- **組字中轉入 `PasswordOrPin`**：放掉組字狀態（`engine::release`）、隱藏候選窗、送空白的 `UpdatePreeditText` 清掉畫面上的組字，不送出（不把中文送進密碼欄）。
- **程式名閘門不在這一片**：`FocusId` 固定回 false（`ibus.rs` 的 `FOCUS_ID`），不比對程式名。探針 P2：GNOME on Xorg 的 GTK App 在 `FocusInId` 的 `client` 帶程式名（`gtk3-im:<prgname>`、`gtk4-im:<prgname>`）；GNOME Wayland 下 GTK3、GTK4、Firefox、Chromium 一律是 `gnome-shell`，Qt5／Qt6 是 `QIBusInputContext`，都沒有程式名。`FocusId` 為 true 時 daemon 以同一個引擎物件服務所有輸入情境，每個引擎物件一份的等級與黏著狀態會變成共用，所以 X11 的程式名閘門要先改成依輸入情境記狀態，排在之後的片（LINUX-C2S2）。
- **密碼管理器名單**（資料，給 LINUX-C2S2 的 X11 程式名閘門與 fcitx5 的閘門用；Linux 的程式名與 Flatpak App ID，小寫 ASCII）：`keepassxc`、`org.keepassxc.keepassxc`（KeePassXC），`bitwarden`、`com.bitwarden.desktop`（Bitwarden），`1password`、`com.onepassword.onepassword`（1Password），`enpass`（Enpass），`proton-pass`、`protonpass`、`me.proton.pass`（Proton Pass）。名單的字串還沒有逐一在實機上核對。

### 5.2 學習檔與獨占鎖

- **基底資料夾**：`$XDG_DATA_HOME/bopomola`（`XDG_DATA_HOME` 沒設或不是絕對路徑時用 `$HOME/.local/share/bopomola`；兩者都不能用就不開學習）。學習資料夾是基底底下的 `learning/`，鎖檔是基底底下的 `engine.lock`。
- **建立與檢查**（任一步失敗就不開學習，只在記憶體學）：有設 `XDG_DATA_HOME` 時只建最後一層（0700），上層不存在就不開學習；用預設值時從擁有者是有效 uid 的 `$HOME` 目錄描述元往下以 `mkdirat(0700)`＋`openat(O_NOFOLLOW)` 補建 `.local`、`share`、`bopomola`。基底以 `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` 開，對描述元 `fstat`：資料夾、擁有者是有效 uid；群組或其他人有寫入位元就不修、不開學習（別的帳號可能已經放了檔）；只有讀、執行位元就 `fchmod` 回 0700。之後都在這個描述元底下操作。
- **鎖**：`openat(基底, "engine.lock", O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600)`，核對一般檔、擁有者是有效 uid、連結數 1，`flock(LOCK_EX | LOCK_NB)`；`EWOULDBLOCK`（同帳號另一個工作階段已持有，或前一支工作程序還在結束）每 200 ms 重試、最多 10 次，仍拿不到就只在記憶體學；其他錯誤（含網路檔案系統上的 `ENOLCK`）同樣。stderr 印一行固定英文、不含路徑。鎖檔與基底的描述元存進程序層級的 `OnceLock`，整個程序期間不關。
- **交給核心**：學習資料夾一律是 `/proc/self/fd/<基底描述元>/learning`（核心以路徑建資料夾、每次存檔都重新經過路徑；經 `/proc` 的形式每次都解析到釘住的基底 inode）；這個路徑開不到或不是基底的 inode（`/proc` 沒掛載等）就不開學習，不退回一般路徑。核心照 `docs/spec/learning.md` §10 建 `learning/`（0700）與 `learning.tsv`（0600）。
- **開學習**：模型載入、暖機後，安裝前先 `engine::share` 取得熱重載重建用的 `ShanjieShared`，持有鎖時 `engine::open_learning_raw`，結果交給 `engine::install_with_learning`（失敗就是沒有 store）。學習預設開，設定沒有學習開關（與 Windows 相同）；清除學習的介面在之後的片。

## 6. 驗證

- `cargo test -p bopomola-engine`：鍵碼與鍵帽、Shift 標點保留不按 Shift 的鍵帽、特殊鍵與修飾鍵（含 AltGr 直通）、設定檔解析與夾限（預測保持關閉、256 位元組、重複、註解、`+1`、CRLF）、設定檔讀取的拒用條件（過大、NUL、非 UTF-8、符號連結、硬連結、資料夾、FIFO）、熱重載的兩次輪詢與消失回預設、隱私分級的原始位元與黏著、重啟後重選的每一輪決定（先收到 `CreateEngine` 不呼叫、`bopomola` 跳過到未設定才呼叫、讀不到跳過、別的名稱永久停、5 秒內都沒未設定就不呼叫）與時間表、每輪那一行只含固定字詞、Firefox 一般文字區的焦點序列結束時不留私密旗標、重啟退避與 60 秒視窗、環境清單、看門狗、IBus 物件的 D-Bus 型別、UTF-16 游標換算。Linux 上另跑 `tests/learn_lock.rs`：兩個程序搶鎖（第二個進記憶體模式）、載入執行緒結束後鎖仍在、基底是符號連結／0750（改回 0700）／0770（拒用）、`XDG_DATA_HOME` 不存在或是相對路徑、鎖檔是符號連結或 FIFO、在 `PR_SET_DUMPABLE=0` 下經 `/proc/self/fd` 路徑寫學習（暫存檔 rename、隔離）並核對 0600／0700。
- `linux/engine/e2e/e2e.sh <開發建置的引擎執行檔>`：在私有的 D-Bus 工作階段與兩個私有 ibus-daemon（暫存資料夾裡的 socket、`IBUS_COMPONENT_PATH` 指到暫存的 component、共用一個 `XDG_DATA_HOME`）用 PyGObject 客戶端送鍵：`hk4g4` 加 Enter 送出「測試」；§3 的 19 個標點逐一送出相符；隱私數值與安裝的 IBus 相符；一般欄位選第 2 項後 `learning.tsv`（0600）、`learning/`（0700）、`engine.lock`（0600）出現；`PASSWORD`、`PIN`、`HIDDEN_TEXT`（daemon ≥ 1.5.34，否則印跳過與版本）下 `hk4g4` 每鍵直通；組字到一半改成 `PASSWORD` 時組字清掉、沒有送出；`PRIVATE` 照常選第 2 項、學習檔位元組與修改時間不變；`PRIVATE` 打一半改回一般再 Enter 學習檔不變；第二個 daemon 上的第二支引擎不建立、不改任何檔；同一個帳號讀不到監督程序與工作程序的 `/proc/<pid>/environ`、讀得到 daemon 的（對照）；改設定檔的 `KeyScheme` 與 `CandidateVertical` 後 4 秒內 `Shift+,` 與候選窗方向照新設定（`KeyScheme=1` 時組字區空的 `Shift+,` 直通）；把注音排列切到倚天再切回（只有重建會改排列，各以 `hk4g4` 加 Enter 送出的字確認）後，選一個和組字區不同的候選，學習仍寫同一個 `learning.tsv`；`kill -KILL` 工作程序（PID 取自監督程序的子程序）後 3 秒內新的工作程序出現、15 秒內打得出字、再打 `hk4g4` 加 Enter 送出「測試」；60 秒內第 5 次殺掉後監督程序結束、沒有工作程序；兩個 daemon 的 stderr 沒有 `CRITICAL`、沒有打過的字。CI 的 `linux-engine` job（ubuntu-24.04）每次跑。
- 實機：GNOME（Ubuntu 24.04 的 GNOME 46、Fedora 45 的 GNOME 51）在 GNOME 文字編輯器與 Firefox 打 `hk4g4` 加 Enter、↓ 開候選、按 2 選字；Ubuntu 24.04 另外在 Firefox 逐一打 §3 的 19 個標點。

## 7. 已知限制（這一片）

- 學習檔的基底在 `~/.local/share` 底下時，`~/.local` 或 `~/.local/share` 是符號連結（例如 dotfile 工具建的）就不寫學習檔：路徑逐層以 `O_NOFOLLOW` 開，遇到連結判為不安全，學習只留在記憶體，stderr 印一行固定的英文說明。設 `XDG_DATA_HOME` 指到實際資料夾可避開。
- 預測列（預測在這一片關著）、中英提示、單按 Shift、設定程式、清除學習、fcitx5 入口都還沒有。
- 沒有程式名閘門：隱私只靠 App 送來的 purpose 與 hints，看不出 App 是不是密碼管理器。GNOME Wayland 與 Qt App 本來就沒有程式名；GNOME on Xorg 的 GTK App 有，閘門在 LINUX-C2S2。
- 各 App 送的 `ContentType`（探針 P3，GNOME 46 Wayland）：GTK4 `GtkPasswordEntry`、Firefox 與 Chromium 的密碼欄送 `PASSWORD`＋`PRIVATE`（直通）；`ContentType` 都在第一個按鍵之前到。Firefox 的一般文字區取得焦點時會短暫送 `PASSWORD`＋`PRIVATE` → `PASSWORD` → 一般，那時沒有組字，不影響。偵測不到的：GTK3 的隱藏輸入欄（`visibility=FALSE`）沒設 input purpose 時不送 `ContentType`，按鍵照樣進引擎、學習可能寫入；Firefox 無痕視窗不帶 `PRIVATE`，照一般欄位學習。Qt 的密碼欄不送 `ContentType`，但 Qt 本身不把它的按鍵交給輸入法。X11（GNOME on Xorg）：GTK3 的隱藏輸入欄與 Chromium 的密碼欄完全不把按鍵交給輸入法；X11 從不送 `PRIVATE`。
- GNOME Wayland 上，GTK4 欄位只設 `GTK_INPUT_HINT_PRIVATE`（用途不是密碼或 PIN）時，`PRIVATE` 送不到引擎：GTK 預設的 Wayland 輸入法模組不把這個提示轉成 text-input-v3 的 `sensitive_data`（gtk 4.24.2 的 `translate_hints` 只在密碼與 PIN 用途時加 `sensitive_data`；mutter 與 GNOME Shell 收到 `sensitive_data` 都會轉成 IBus 的 `PRIVATE`）。引擎收到的是 `(0, 0)`、`(0, 4)`，照一般欄位學習，任何 IBus 引擎都一樣。同一支 App 以 `GTK_IM_MODULE=ibus` 執行時，IBus 的 GTK 模組原樣送出 `ContentType (0, 2048)`，引擎判 `PrivateOnly`：照常組字與選字，學習檔逐位元組不變（GNOME 51、gtk 4.24.2、IBus 1.5.35 實機量到）。
- 家目錄在網路檔案系統上時，`flock` 可能只在本機有效，不另外偵測。
- 沙盒 App（Flatpak、Snap）能不能讀學習檔取決於它的沙盒授權（例如 `--filesystem=home`），這裡不另加防護。
- 語意校正的結果只在 Enter 時套用（Enter 前等重排，同 Windows），打字中途不會更新畫面上的組字。
- 展開的候選網格（Tab）在 IBus 是一長串清單；原生面板沒有網格。
- GNOME 50 以前的 GNOME Shell 不轉送組字屬性，GNOME Wayland 的 App 只看得到整段底線。
- 工作程序當掉或被殺時由監督程序重啟，重啟後以 `SetGlobalEngine` 讓 daemon 重建引擎物件（§2.1）；使用者當掉前已切到別的輸入來源時不重新選取。重選最多重試 5 秒，5 秒後仍沒有重建就放棄，之後的按鍵照下面各桌面的行為。60 秒內第 5 次當掉後不再重啟；IBus 1.5.26–1.5.28 上重啟後不保證重建。引擎不在（重建之前、放棄重啟之後、或沒重建）時的按鍵依桌面而不同：GNOME 46 把鍵直接以英文字母送進 App（同 LINUX-C1），GNOME 51 吞掉按鍵、什麼都不送進 App，直到使用者重新選取輸入來源。組字區打到一半的注音由 IBus 原樣送進 App（`PREEDIT_COMMIT`）。
- 重啟後偶爾打出英文字母（追蹤 #348）：GNOME 51、IBus 1.5.35 上曾有一趟驗收，工作程序被 `SIGKILL` 重啟後，同一個編輯器視窗裡打 `hk4g4` 加 Enter 送進的是英文字母，不是「測試」；同一趟的 `SIGABRT` 重啟正常，重選每一輪的紀錄和正常的趟次相同（第 1 輪 `call=ok created=true`）。之後同一台機器上 58 次重啟（其中 24 次在 8 趟全程錄 IBus 匯流排的完整驗收裡）都沒有再出現，原因未查明。遇到時重新選取輸入來源（GNOME 的 Super+Space 切走再切回）就恢復。
- 重選和使用者自己的切換撞在一起時：使用者切換輸入來源的請求在 ibus-daemon 裡還沒完成時（切換做完之前 `GlobalEngine` 照樣讀到未設定），重啟後的工作程序讀到未設定、送出的那一次 `SetGlobalEngine` 一到 daemon，就會取消使用者的那個切換。工作程序的 1 秒逾時只限制它自己等多久，不限制 daemon 什麼時候處理。
- GNOME Wayland 上，Firefox 的頁面一載入就自動聚焦 `<input type=password>` 時，GNOME Shell 對輸入情境只送 `ContentType (0, 0)`、從不送 `PASSWORD`，所以引擎在那個欄位照常組字，任何 IBus 引擎都一樣；用 Tab 或滑鼠移進那個欄位時會送 `PASSWORD`，按鍵直通（GNOME 51 以匯流排監聽量到；GNOME 46 的這個情境沒量）。

## 8. 打包（LINUX-C9a，只建、不發佈）

- **套件**：`bopomola-engine`（引擎 `/usr/libexec/bopomola/bopomola-engine` 與 IBus component `/usr/share/ibus/component/bopomola.xml`）與 `bopomola-data`（`/usr/share/bopomola/data/{lexicon,packs,lm}`，`Architecture: all`／`noarch`，自己的版本號）。發行版：Ubuntu 22.04／24.04／26.04、Debian 12／13、Fedora 44／45，各 x86_64 與 aarch64。配方是各發行版的原生配方，在 `packaging/linux/`：`debian/`（只有引擎）、`debian-data/`（只有資料）、`bopomola.spec`、`bopomola-data.spec`；流程在 `packaging/linux/build.sh`，工作流程是 `.github/workflows/linux-packages.yml`。產物（套件與 `SHA256SUMS`）只上傳成 CI artifact、保留 14 天，不發佈到任何地方。
- **原始碼**：一律 `git archive HEAD -- . ':!eval' ':!macos' ':!site'`，不打包工作樹；`eval/`（含保留集）不進任何 tarball 或套件。建置不呼叫 repo 的 Makefile、不跑 `cargo test`（測試在 `ci.yml`），只跑 `cargo build --release --locked --offline -p <crate>`。
- **兩段建置**：第一段（可連網）在發行版的官方容器（`packaging/linux/distros.json`，以多架構 index 的 digest 釘住）裝建置相依、裝 rustup 與 toolchain、`cargo vendor`；容器存成本機映像後，第二段（套件建置、檢查、lint）以 `--network=none` 執行。同一個 `/dev/tcp` 探測在第一段必須連上、在第二段必須以連線錯誤失敗，`getent hosts github.com` 在第二段必須失敗。建置相依取當下發行版庫裡的版本，只保證同一趟執行內一致，不另做鏡像。
- **工具鏈**：`rustup-init` 從版本化網址取得，兩個架構的 SHA-256 寫在 `packaging/linux/rustup-init.sha256`；Rust 版本只有一個來源，即 `ci.yml` 的 `toolchain:` 常數（出現不只一個值就失敗）。toolchain 本身的完整性靠 TLS 加 rustup 的 manifest 雜湊，與 `ci.yml` 用的 `dtolnay/rust-toolchain` 同一個信任等級。cargo 相依：vendor 後 `Cargo.lock` 不得改變；每個鎖定的套件都是 crates.io registry 且帶 checksum（沒有 git 相依）；vendor 的來源替換用 `cargo --config`，不改 repo 的 `.cargo/config.toml`。
- **GitHub Actions**：第三方 action 以 commit SHA 釘住；`permissions: contents: read`；不用 `pull_request_target`；`actions/checkout` 用 `persist-credentials: false`；token 只給 runner 上下載模型的那一步，不進任何容器；不用 `actions/cache`／`rust-cache`。
- **版本**：`v*` tag 的建置用 tag 去掉 `v`；其他建置用 `0~git<commit 日期 YYYYMMDD>.<7 位 sha>`（排在任何正式版之前）。這個字串以建置時的 `BOPOMOLA_VERSION` 編進引擎（沒設時 `0~dev`），`bopomola-engine --version` 印它、component 的 `<version>` 與套件版本都是它。
- **資料**：資料樹只在 x86_64 Debian 12 那一格產一次（`shanjie-eval` 產 `lexicon-core.sjlx`、`predidx-core.sjpi`），同一格建資料 `.deb`，x86_64 Fedora 45 那一格用同一棵樹建 noarch `.rpm`。詞庫、詞包與授權檔的清單是 `scripts/bundled-data.txt`，模型清單是 `data/models.tsv`（每個檔核對 `data/*.sha256`），macOS App 與 Linux 套件讀同一份。`packaging/linux/data-tree.sha256` 是資料樹每個檔的 SHA-256 與相對路徑（`LC_ALL=C` 排序），整份的雜湊是資料樹的總雜湊：CI 斷言算出的總雜湊等於存的值，且這份清單相對 merge base 改了時 `packaging/linux/data-version`（日期版）也要改（`packaging/linux/data-tree.sh self-test` 測三種情況）。
- **資料 ABI**：`packaging/linux/data-abi` 第一欄是整數 N，任何資料格式或綁定檢查（詞庫標頭與來源雜湊、會意記錄的 bigram 與 kn 雜湊、預測索引綁 bigram 雜湊）改了就加一。資料套件 `Provides: bopomola-data-abi-N`（rpm `bopomola-data-abi = N`），引擎 `Depends: bopomola-data-abi-N`（rpm `Requires: bopomola-data-abi = N`）。N＝1 時資料套件沒有對引擎的 `Breaks`／`Conflicts`；N≥2 時第二欄寫引擎下界 `X~`，資料套件加 `Breaks: bopomola-engine (<< X~)`（rpm `Conflicts: bopomola-engine < X~`）：帶 `~`，讓同一版的 `X~git…` 預發建置也落在下界之上。
- **可重現**：`SOURCE_DATE_EPOCH` 取 commit 時間；`RUSTFLAGS` 加 `--remap-path-prefix=<建置目錄>=/build`；rpm 設固定的 `%_buildhost`、`%use_source_date_epoch_as_buildtime`、`%clamp_mtime_to_source_date_epoch`、單執行緒的 payload 壓縮。x86_64 的 Debian 12（`.deb`）與 Fedora 45（`.rpm`）各建兩次（第二次換建置路徑、umask 077）比對位元組相同；ELF 裡不得有 `/home/`、`/__w/`、`/root/.cargo`。
- **debuginfo**：不產生。`.deb` 以 `dh_strip --no-automatic-dbgsym` 剝除且不建 `-dbgsym`；`.rpm` 設 `debug_package` 為空（`brp-strip` 照樣剝除），`_build_id_links none`（不放 `/usr/lib/.build-id/`）。
- **套件內容與權限**：每個套件的檔案清單和 `packaging/linux/expected/{deb,rpm}/<套件>.txt` 逐行相同（`bopomola-data` 的資料與授權檔由上面兩份清單產生）；擁有者 root，資料夾與執行檔 0755、其他 0644，沒有 setuid／setgid、連結或世界可寫的項目。ELF 檔的集合等於清單標成 `elf` 的項目（引擎），每一個要有 `GNU_RELRO`、`BIND_NOW`、不可執行的 `GNU_STACK`、`DYN` 加 `PIE` 旗標，沒有 `TEXTREL`、`RPATH`／`RUNPATH`、`.symtab`。
- **維護腳本**：沒有任何 postinst／prerm 或觸發器（`.deb` 的控制檔只有 `control`、`md5sums`，`.rpm` 的 scriptlet 與觸發器為空，兩者都以白名單比對）。component 的 `<engines>` 是靜態清單，不用 `<engines exec=…>`。不在安裝時執行 `ibus write-cache`：安裝測試以發行版預設快取（不加 `--cache=none`）啟動 ibus-daemon，它必須讀到新裝的 component 並打出「測試」；各發行版的 ibus 套件有沒有對 `/usr/share/ibus/component` 的觸發器，安裝測試的記錄行 `TRIGGER ibus:` 照實印出。套件不放 `/etc` 設定，不設 `GTK_IM_MODULE`、不裝 systemd unit、不自我更新；家目錄裡的設定與學習，移除與 purge 都不碰。
- **授權**：資料套件帶 `scripts/bundled-data.txt` 的授權檔（與 App 的 `LICENSES/` 相同，Sparkle 除外）和 `LICENSES/CC-BY-SA-4.0-attribution.txt`，後者由 `scripts/attribution.sh` 從唯一的正本 `scripts/cc-by-sa-4.0-attribution.txt.in` 產生（App 與 Windows 安裝程式讀同一份）。引擎套件帶 `vendored-crates.txt`：連結進引擎的 crate 與各自的授權（`cargo tree`）。
- **安裝測試**（每個發行版 × 架構，乾淨的同發行版容器、沒有 repo checkout）：只裝引擎必須被拒；兩個套件裝好後核對檔案清單與權限；之後的執行以一般使用者 `tester` 跑：讀遍 `/usr/share/bopomola` 的每個檔；`--version`、套件版本、component `<version>` 三者相同；`linux/engine/e2e/e2e-installed.sh`（不設 `IBUS_COMPONENT_PATH`、預設快取、`BOPOMOLA_DATA=/nonexistent`、`<exec>` 剛好是安裝的引擎）打出「測試」；拿掉 `bigram.sjlm` 後同一個測試必須失敗；purge 後 `find /usr /etc /var/lib -xdev` 和安裝前相同（只排除套件資料庫 `/var/lib/{dpkg,apt,rpm,dnf}`，以及 Fedora 上它們實際所在的 `/usr/lib/sysimage/rpm` 與 dnf5 的 `/usr/lib/sysimage/libdnf5`）。lint：`lintian --fail-on error` 與 `rpmlint` 沒有 error。
- **給發佈（LINUX-C9b）的約束**：只發佈 `v*` tag 建出的產物，從不發佈 PR 的產物；`SHA256SUMS` 只是清單，完整性由 C9b 的簽章或 attestation 負責。
- **已知限制**：dpkg 解包期間新舊資料檔並存時，剛啟動的引擎可能因綁定檢查不符而拒絕載入、按鍵直通，解包完成後重新啟動即恢復。
