# Linux 版：常駐引擎、IBus 入口與 fcitx5 入口

範圍：Linux 版的組成、按鍵與輸出的資料流、檔案位置、隱私與已知限制。現在的內容是 LINUX-C1、LINUX-C2S、LINUX-C2、LINUX-C4＋C5、LINUX-C7 的第一部分、LINUX-C8 與 LINUX-C9a：一支常駐引擎，本身是 IBus 引擎，能在 GNOME 打字、開候選、選字、送出；IBus 的隱私閘門、學習檔獨占鎖與學習、設定檔熱重載、引擎當掉後自動重啟；預測列、背景結果推到畫面、中英提示、單按 Shift、組字屬性；fcitx5 入口（引擎的 Unix socket 模式加 fcitx5 程序裡的薄 addon，§7）；引擎與資料的 `.deb`／`.rpm` 建置（只建、不發佈，§9）；設定程式與它的 IBus 入口（§10）。清除學習與套件的發佈是之後的片，這份規格跟著補。

## 1. 組成

- `linux/engine`（套件與執行檔 `bopomola-engine`）：每個使用者工作階段一支，是唯一載入模型的程序。
- 狀態機沿用 Windows 常駐程序（`windows/host/src` 的 `engine.rs`、`rerank.rs`、`pred.rs`、`profile.rs`、`diag.rs`、`guard.rs`、`startup.rs`，以及 `windows/tip/src/timing.rs`），用 `#[path]` 共用同一份原始碼，不複製、不改 Windows 的行為；線上格式與設定型別沿用 `windows/proto`。重排、預測、擁有者切換的規則與 `docs/spec/windows-tip.md` §5.2 相同。
- 函式庫的部分不用匯流排就能測（Linux 的 CI 與 macOS 本機）：`keys`、`config`、`privacy`、`restart`、`chat_apps` 各平台都編；`ibus_types`、`shift_keys`、共用的 `windows/tip/src/shift_tap.rs`（Windows 文字服務的單按 Shift 狀態機，Win32 的部分只在 Windows 編）、`reload`、`watchdog`、`socket`（§7.3 的傳輸與檢查）只在 Unix；`learnlock`、`supervisor` 只在 Linux（`flock`、`prctl`、pidfd、`/proc`）。執行檔只在 Unix 有內容，其他平台編成空程式。
- `linux/fcitx5-client`（套件 `bopomola-fcitx5-client`，靜態函式庫）與 `linux/fcitx5`（C++、CMake，不在 cargo workspace）：fcitx5 入口的兩半，見 §7。
- `linux/settings-file`（套件 `bopomola-settings-file`）：設定檔的路徑、行的規則、讀取與寫入只有這一份實作，引擎與設定程式都用它（§4.1、§10.3）；不依賴 GTK，各平台都編，讀寫檔的部分只在 Unix。
- `linux/settings`（套件與執行檔 `bopomola-settings`）：設定程式（§10），不在 cargo workspace 裡（自己的 `Cargo.lock`），只在 Linux 編。
- 依賴：核心（`core`）、`windows/proto`、`linux/settings-file`、`zbus`（純 Rust 的 D-Bus）、`libc`（後兩者只在 Unix）。
- cargo feature `dev`（開發建置，套件不開）：監督程序改執行 `/proc/self/exe`、引擎檔可以是使用者自己的、`BOPOMOLA_DATA` 才有效。CI 的 E2E 用它。

## 2. IBus 入口

- **啟動**：IBus 的 component（`linux/engine/data/bopomola.xml.in`，安裝時把 `@ENGINE@` 換成引擎路徑）的 `<exec>` 是 `bopomola-engine --ibus`。ibus-daemon 在使用者選到善解時啟動它；它是監督程序，見 §2.1。真正的引擎是它啟動的工作程序 `bopomola-engine --ibus-worker`：連上 IBus 的匯流排（只看環境變數 `IBUS_ADDRESS`，沒有就以結束碼 3 結束，不再執行 `ibus address`），取得名稱 `org.freedesktop.IBus.Bopomola`，在 `/org/freedesktop/IBus/Factory` 提供 `org.freedesktop.IBus.Factory`。匯流排連線一斷（ibus-daemon 結束或重啟），工作程序以 0 結束、監督程序跟著結束；重啟的 daemon 會照 `<exec>` 再啟動一支。
- **不留傾印**：兩個程序在 `main` 一開始先裝靜音的 panic hook（`guard::install_hook()`；不裝任何 log／tracing），再 `prctl(PR_SET_DUMPABLE, 0)`、`setrlimit(RLIMIT_CORE, 0)`：當掉時的 core dump 會帶出組字、送出字串與記憶體裡的學習資料（R2），自動重啟讓當掉變成常態。同一個帳號的其他程序讀不到這兩個程序的 `/proc/<pid>/environ`（E2E 實測；可傾印的 daemon 同一項讀得到，當對照）。
- **模型**：在匯流排之外的執行緒載入（`/usr/share/bopomola/data/`；開發建置先看 `BOPOMOLA_DATA` 指的資料夾底下的 `data/`）。載入完成前所有按鍵直通給 App。
- **重排的執行緒數**（LINUX-MT-2，`docs/spec/semantic-rerank.md` §2.4）：`std::thread::available_parallelism()` 回報 4 個以上的 CPU 時，工作程序把裝上去的那個引擎設成 4 條（`shanjie_engine_set_rerank_threads`）：會意的不轉置乘法分列給常駐池算，結果和 1 條逐位元相同。設定的對象是暖機回傳的引擎（暖機不乾淨時會釋放引擎、重新載入一個），在交給 install 之前設；少於 4 個或讀不到時不設、維持 1。不論有沒有設，交給 install 之前都讀回一次（`shanjie_engine_rerank_threads`），在 stderr 印一行 `bopomola-engine: rerank threads <n> (parallelism <p>)`（讀不到 CPU 數時 p 是 0；只有數字）。順序寫在 `linux/engine` lib 的 `startup::prepare`（四步當參數傳入），lib 的測試用假的四步走過暖機乾淨與重新載入兩條路；E2E 從 ibus-daemon 的 stderr 斷言這一行（§6）。設定熱重載重建引擎時（§4.1），新引擎在安裝前設成同樣的條數（啟動時讀回 4 才設）。`--socket`（fcitx5 入口）共用同一個載入函式，同樣套用。
- **符號表**：新酷音習慣的符號選單（`docs/spec/keys-and-composition.md` §4.1.2）從詞庫資料夾讀 `chewing-symbols.dat`，即 `<資料根>/data/lexicon/chewing-symbols.dat`（安裝後是 `/usr/share/bopomola/data/lexicon/chewing-symbols.dat`）；缺檔時選單是空的，`` ` ``、`Ctrl+0`、`Ctrl+1` 被吃掉。檔案取自 libchewing-data（CC BY 4.0，出處與雜湊見 `LICENSES/data.md`），打包時隨資料一起裝。
- **全形屬性**：按鍵習慣 2 下，每個引擎物件（一個輸入情境）有一份全形狀態，IBus 的選單有一個切換屬性（key `FullWidth`，標籤「全形」，符號「全」／「半」）：聚焦、啟用或熱重載切換 `KeyScheme` 時與 `InputMode` 一起以同一份 `RegisterProperties` 註冊（不會互相蓋掉），`Shift+Space` 切換後 `UpdateProperty`，點選單項目（`PropertyActivate`）也能切（`PasswordOrPin` 下不切換）。GNOME 頂列只顯示 `InputMode` 的符號，這個屬性只在下拉選單裡。fcitx5 入口的 `--socket` 已依每個 `ctx` 隔離全形狀態，fcitx5 狀態列的顯示則留待之後的片補上。
- **引擎物件**：每次 `CreateEngine("bopomola")` 新增一個 `/org/freedesktop/IBus/Engine/<n>`，提供 `org.freedesktop.IBus.Engine` 與 `org.freedesktop.IBus.Service`（`Destroy` 時放掉這個輸入情境並移除物件）。每個引擎物件是一個擁有者（`Owner { conn: 1, ctx: n }`），同一時間只有一個擁有組字。
- **識別字**：component、引擎名、匯流排名稱都用 `bopomola`，不用 `shanjie`。
- **IBus 版本的差異**：最舊支援的版本是 1.5.26（Ubuntu 22.04）。`FocusId` 與 `ActiveSurroundingText` 屬性回 false（§5.1）。組字屬性 `IBUS_ATTR_TYPE_HINT` 是 1.5.33 起才有，舊版收到不認得的屬性類型會怎樣沒有量過，所以只在確定時才送（§2.3）：工作程序啟動時執行一次 `/usr/bin/ibus version`（絕對路徑，不經 `PATH`：監督程序啟動的工作程序沒有 `PATH`），輸出必須有 `N.N.N` 形式的版本字串且是 1.5.33 以上才送，執行不了、結束碼不是 0、輸出格式不符都當舊版（未知版本）、不送，也不會 panic。

### 2.1 監督程序與自動重啟

- `bopomola-engine --ibus` 不載入模型、不連匯流排。啟動時先取得 IBus 的位址：有 `IBUS_ADDRESS`（非空）就用它，否則執行絕對路徑 `/usr/bin/ibus address`（不經 `PATH`），去掉前後空白後必須以 `unix:` 開頭；都不成立就以結束碼 3 結束（ibus-daemon 以 `<exec>` 啟動的程序環境裡沒有 `IBUS_ADDRESS`，探針 P1 在 IBus 1.5.29 量到）。位址以 `IBUS_ADDRESS` 交給工作程序。再核對工作程序的執行檔，不合格就以 6 結束。
- **執行檔**：與監督程序同一個檔，是建置時寫死的常數（component 的 `@ENGINE@`；建置時的環境變數 `BOPOMOLA_ENGINE_PATH`，沒設是 `/usr/libexec/bopomola-engine`），不經 `PATH`、不讀執行期的環境變數。啟動前核對：一般檔、擁有者是 root、沒有群組與其他人的寫入位元（打包的健全檢查）。正式建置不執行 `/proc/self/exe`（套件升級後它指向舊 inode，舊程式配新資料可能一直當掉）；開發建置（`dev`）改用 `/proc/self/exe`，擁有者也可以是有效 uid。
- **傳給工作程序的環境**只有 `IBUS_ADDRESS`（上面取得的位址）、`HOME`、`LANG`、`XDG_*`、`LC_*`（開發建置另加 `BOPOMOLA_DATA`），其餘清掉（`PATH`、`LD_*`、`RUST_LOG` 等不會進去）。參數是 `--ibus-worker`，重啟後的那幾支另加 `--restarted`。
- **父程序消失**：工作程序在 exec 前設 `PR_SET_PDEATHSIG(SIGTERM)`，接著核對 `getppid()` 仍是監督程序，不是就不 exec（設定之前監督程序已經死掉的情況）；這個設定跨 exec 保留，所以監督程序被 KILL 時不會留下拿著匯流排名稱與學習鎖的孤兒。
- **重啟策略**：工作程序以 0 結束（匯流排斷線）時監督程序也以 0 結束。非 0 結束、被訊號結束或啟動失敗都算非正常結束（結束碼 3、4、5 也是永久性失敗，同樣只在退避上限內重試）：重啟前等 0.5、1、2、4 秒；60 秒內第 5 次非正常結束時不再重啟，監督程序以 7 結束，之後沒有引擎（各桌面的行為見 §8）；工作程序跑滿 60 秒就把計數與退避歸零。stderr 每次一行固定英文。
- **訊號**：監督程序用 signalfd 收 TERM／HUP，以 `pidfd_open`＋`pidfd_send_signal` 轉送給工作程序（Linux ≥ 5.3；沒有 pidfd 時以 6 結束），最多等 3 秒，未結束就對同一個 pidfd 送 KILL，回收後才結束。監督程序只對自己的子程序送訊號。
- **卡住**：工作程序的每個 D-Bus 方法執行期間登記開始時間，一條看門狗執行緒每秒檢查，超過 5 秒沒完成就 `abort()`（不留傾印），交給監督程序重啟（例如學習檔在網路檔案系統上寫入卡住時，整個 zbus 執行器與所有輸入情境會等到 D-Bus 逾時）。
- **重啟後重建引擎物件**：新的工作程序取得匯流排名稱後，ibus-daemon 不會自己替已有焦點的輸入情境或新視窗再呼叫 `CreateEngine`，而且引擎程序死掉後 IBus 的 `GlobalEngine` 變成未設定（探針 P1）。所以重啟後的工作程序（`--restarted`；第一次啟動不做）在另一條執行緒（不擋 Factory 的服務）重新選取引擎：Factory 收到第一個 `CreateEngine` 時記下；加入匯流排後 0、0.25、0.5、1、2、3、4、5 秒（以實際經過的時間計，過了 5 秒就不再開始新的一輪）各檢查一次，已收到 `CreateEngine` 就停；否則讀 `GlobalEngine`，**只在未設定**（`Get` 回「No global engine」錯誤）時呼叫 `SetGlobalEngine("bopomola")`；讀到 `bopomola`（Factory 還沒收到 `CreateEngine` 時只可能是舊引擎還沒被拿掉，新的引擎一定經過我們的 Factory）或讀不到，這一輪跳過；讀到別的名稱（使用者切到別的輸入來源）就永久停止，不再呼叫，免得按鍵用善解組字、GNOME 頂列卻顯示別的來源。`Get` 與 `SetGlobalEngine` 各最多等 1 秒。5 秒後仍沒有 `CreateEngine` 就放棄（之後的鍵見 §8）。只在未設定時呼叫，是因為 `SetGlobalEngine` 會取消同一個輸入情境上其他未完成的換引擎請求（含 GNOME Shell 的）。每一輪記一行固定英文，例如 `bopomola-engine: reselect round 3 global=unset call=ok created=false`（`global` 是 `unset`／`ours`／`other`／`unknown`，因已收到 `CreateEngine` 而沒讀時是 `none`；`call` 是 `none`、`ok`、daemon 回的 D-Bus 錯誤名稱，或本機的 `timeout`／`failed`；`created` 是 `true`／`false`），不含任何引擎名稱、路徑或打過的字；這一行寫到 stderr，並以 systemd journal 的原生協定（一個 datagram，`SYSLOG_IDENTIFIER=bopomola-engine`、`PRIORITY=6`）送到寫死的 `/run/systemd/journal/socket`，socket 不存在或送不出就略過（不重試、不影響重選），可用 `journalctl -t bopomola-engine` 讀。開關是 `ibus.rs` 的 `SET_GLOBAL_ENGINE_ON_RESTART`（開）。重試的原因：IBus 1.5.29（Ubuntu 24.04）上呼叫一次就成功；IBus 1.5.35（Fedora 45）上沒有掛匯流排監聽時，呼叫一次會漏（新的工作程序 300 ms 內出現，3 秒後打字沒有出字，手動 `SetGlobalEngine` 立刻恢復），掛著監聽時都成功。〔推論〕漏掉的順序：新程序搶在 daemon 處理完舊連線斷線之前讀 `GlobalEngine`，讀到的還是舊的 `bopomola`，呼叫落在舊的狀態上，之後舊引擎被拿掉、`GlobalEngine` 變成未設定，就沒有人再呼叫。IBus 1.5.26–1.5.28 還沒量，那些版本上重啟後不保證重建。
- **重啟診斷**（追蹤 #348，`restartlog.rs`）：分辨重啟後的按鍵是因為哪一種原因交給 App（模型還沒載完、引擎鎖被佔、核心不處理，或 daemon 根本沒把鍵轉給我們的引擎物件）。和重選那一行走同一條路（stderr，加上一個非阻塞、送不出就略過的 journal datagram），只有下面三種行，每一行只有固定英文與十進位數字。`<ms>` 是從工作程序加入匯流排起的毫秒數，`<obj>` 是引擎物件 `/org/freedesktop/IBus/Engine/<n>` 的 `n`：
  - `bopomola-engine: ready ms=<ms> restarted=<0|1>`：模型載入與暖機完成時一行，第一次啟動也記（`restarted=0`）；載完時還沒加入匯流排就記 `ms=0`。
  - `bopomola-engine: obj=<obj> first=<focus_in|enable|key> ms=<ms>`：只在重啟後的工作程序、加入匯流排後的前 30 秒內記，最多 8 個引擎物件，每個物件的 `FocusIn`（`FocusInId` 也算成 `focus_in`）、`Enable` 與第一個送進核心的按鍵各只記第一次。`first=key` 只在按鍵通過密碼、PIN 閘門、英數無組字直通、單按 Shift 判定與 `map_key`／`map_key_english` 之後、送進 `engine::key_with_full_width` 時才記，所以只在閘門擋下的欄位打字的物件沒有這一行。
  - `bopomola-engine: keys notready=<0|1+> busy=<0|1+> unhandled=<0|1+>`：只在重啟後的工作程序、加入匯流排滿 30 秒時記一行；第一次啟動的程序不記。只算前 30 秒內送進 `engine::key_with_full_width` 的呼叫（`ProcessKeyEvent`、`CursorUp`／`CursorDown`）的回答：`NotReady`、`Busy`、核心回 `handled=false`；`CandidateClicked` 回的 `NotReady`／`Busy` 也算進同一欄。閘門直通的鍵、英數無組字直通的鍵、單按 Shift 與 `map_key`／`map_key_english` 不收的鍵（含所有放開事件）一律不計。每欄只記有沒有（`0` 或 `1+`），不記次數。
  - 正常的重啟在編輯器裡打 `hk4g4` 加 Enter，三欄都是 `0`；哪一欄變成 `1+` 就是哪一種原因；打過字卻沒有任何物件出現 `first=key`、三欄也都是 `0`，表示鍵沒有送到我們的引擎物件（只在閘門擋下的欄位打字時也是這樣）。
- **stderr 看不到**：ibus-daemon（不帶 `--verbose`）啟動 component 時把它的 stdout、stderr 接到 `/dev/null`，所以監督程序與工作程序的 stderr 只在引擎不經 ibus-daemon 啟動時看得到；重選的每一輪與重啟診斷的各行另外送進 journal（識別字 `bopomola-engine`）。
- **組字中當掉**：IBus 照 `PREEDIT_COMMIT` 把畫面上的組字送出，這一片不改。

### 2.2 預測列與背景結果

- 設定 `Prediction` 照設定檔，預設開（與 Windows 相同）。核心的 `Out` 帶被動預測列（`candidate_selected < 0` 且候選非空）時送 `UpdateLookupTable`：第一格的 label 是 Tab 鍵符號 `⇥`（U+21E5）、其他格的 label 是空字串、游標不可見，方向照 `candidate_vertical`（2 是直排預測列）。沒有顯示數字，因為預測列未進入時數字鍵還是注音鍵（`docs/spec/prediction.md` §8）。Tab 進入之後照一般候選窗：label 1–9、游標可見。
- 按鍵、`Pick` 或切換的回覆帶 `pending`（語意校正）或 `pred_pending`（預測）時，入口在引擎物件上排一個每 15 ms 一次的計時器（一條執行緒，每次拿物件的鎖），呼叫共用 `engine.rs` 的 `poll`（只用 `try_lock`，不等鎖）；拿到快照就照一般的 `Out` 更新組字與候選（`PasswordOrPin` 下計時器不輪詢、不顯示，直接結束），所以語意校正的結果在打字中途就反映在組字上。回覆說沒有東西在算、而且沒有保留中的預測列時計時器自己結束；擁有者換了或組字結束時 `poll` 回固定的「不是你的」，計時器同樣結束。
- 被動預測列的顯示照 `docs/spec/windows-tip.md` §3.15 的三路規則：有候選就顯示或換掉；沒有候選而 `pred_pending` 為真時保留畫面上的被動列，最多 100 ms（同一個計時器數時間），到期仍沒有新結果才隱藏；沒有候選也不在 pending 時立即隱藏。畫面上沒有表時不送 `HideLookupTable`，所以預測在算的期間不會收到隱藏。內容沒有變的組字不重送 `UpdatePreeditText`（預測列的快照不動組字）。

### 2.3 組字屬性

組字照舊整段底線。daemon 是 1.5.33 以上時另外送 `IBUS_ATTR_TYPE_HINT`：核心的作用中詞段（`active_span_utf16_*`）是 `IBUS_ATTR_PREEDIT_SELECTION`，其餘是 `IBUS_ATTR_PREEDIT_WHOLE`（沒有作用中詞段時整段是 WHOLE）。偏移換算成字元數（IBus 數字元，不數 UTF-16 單位）。

### 2.4 中英狀態與 `InputMode`

- 中英狀態由入口保存，每個引擎物件（輸入情境）一份，`Enable` 時是中文；核心只替一次組字記著 ASCII 狀態（組字結束就清掉），所以入口的旗標才是真相。
- 組字區空、英數時 `ProcessKeyEvent` 直接回 false，不送進核心（照 `docs/spec/keys-and-composition.md` §9.2）。英數、有組字時：沒有按 Control、Alt、AltGr、Super、Hyper、Meta、Caps Lock 的可印字元鍵，轉成 `kind` 字元、`ch` 是目前排列產生的 ASCII 字元（`Shift+1` 是 `!`，Dvorak 的 `d` 就是 `d`，不是鍵帽）、`modifiers` 為 0；其他鍵照中文模式的對應。
- **每次切換**（單按 Shift 或點 property，不論有沒有組字）都呼叫共用 `engine.rs` 的 `set_ascii_with_auth`，把回傳的 `Out` 套用到畫面：組字中切換時組字保留、預測列清掉並隱藏、之後打的英文接在同一個組字區；組字區空時核心清掉任何殘留的候選或 ASCII 狀態，入口隱藏候選表並停掉計時器；不是擁有者時核心不動、只回 `took_over`，入口不套用。核心呼叫的學習權限照 §5.1 當下從閘門取樣（和按鍵一樣）；`PasswordOrPin` 下切換不執行（旗標不變、不呼叫核心、不送 `UpdateProperty`）。
- `Enable` 與每次 `FocusIn` 送 `RegisterProperties`：按鍵習慣 2 下為 `[InputMode, FullWidth]` 兩個 property，否則為 `[InputMode]` 一個；`InputMode` 的 symbol 是「中」或「英」（GNOME 頂列顯示它），label 是「中文」或「英文」；每次切換送 `UpdateProperty`。`PropertyActivate("InputMode")` 切換，規則同上；熱重載把 `KeyScheme` 切進或切出 2 後，下一次 `FocusIn`、`Enable`、按鍵或 `PropertyActivate` 會重新送 `RegisterProperties` 同步清單（離開習慣 2 時清掉全形狀態）。

### 2.5 單按 Shift

設定 `ShiftToggle`（預設關）開著時，入口自己記左右 Shift 的按下與放開（IBus 送得到放開事件 `IBUS_RELEASE_MASK`），用和 Windows 文字服務同一份判定狀態機（`windows/tip/src/shift_tap.rs`，`docs/spec/keys-and-composition.md` §9.1）：按住期間沒有其他按鍵、沒有 Control、Alt、Super 等修飾鍵、Caps Lock 沒亮、沒有按著滑鼠鍵（IBus 的 `state` 帶按鍵位元）、另一側 Shift 的狀態沒有變、按住不超過 500 ms，放開時才算單按；`ShiftSide`（0 兩側、1 只右、2 只左）選定的那一側才切換。Shift 的按下與放開一律回 false，App 照常收到 Shift。`ShiftToggle` 關著時入口不看 Shift，行為與 C1 相同；`PasswordOrPin` 下每個鍵（含 Shift）直通，不經狀態機。`ShiftToggle` 與 `ShiftSide` 隨設定檔熱重載（§4.1）。失焦與 `Reset` 時忘掉按著的 Shift。

## 3. 按鍵

- `ProcessKeyEvent(keyval, keycode, state)` 照 `keys::map_key` 轉成核心的按鍵（`kind`、`ch`、`modifiers`）：
  - 注音排列是實體鍵位：字元鍵取 **evdev 鍵碼**對應的美式鍵帽（不按 Shift 的字元），不看 keysym，所以 XKB 用 Dvorak 或其他排列時注音鍵位不變。
  - 特殊鍵（空白、Enter、數字鍵盤 Enter、Backspace、Delete、Esc、方向鍵、Home、End、Tab、Shift+Tab）看 keysym；Page Up／Page Down 只在候選窗開著時給核心。
  - 修飾鍵：Shift → `MOD_SHIFT`、Control → `MOD_CONTROL`、Caps Lock → `MOD_CAPS`；Alt、AltGr（Mod5）、Super（`SUPER_MASK` 或 Mod4；GNOME Shell 送 Super+Space 只帶 Mod4）、Hyper、Meta 按著時、放開事件、表外的鍵一律直通給 App。
- 按鍵習慣：預設 `key_scheme` 2（新酷音：以 Mac 規則為底，加符號選單、`Shift+Space` 全形與新酷音的標點鍵位，`docs/spec/keys-and-composition.md` §4.1.2）加標點排列 2（見 §4.1 的設定檔）；`PunctLayout=3`（拼音／雙拼）於 `Layout=2`（雙拼）與 `Layout=3`（漢語拼音）且非習慣 1 時生效，而注音排列（`0` 標準／`1` 倚天）在習慣 2 下若設為 `PunctLayout=3` 亦退回新酷音標點排列 2 與 `CHEWING_DOWN_ROWS`。只要引擎的 `chewing_lists` 成立（習慣 2 配標點排列 2，或注音排列配標點排列 3），標點候選即用核心內建的新酷音 55 列表，引擎不送 Windows 的表。設定檔寫 `KeyScheme=0` 是 Mac 規則、`1` 是微軟注音規則，`PunctLayout=0` 是蘋果注音的排列、`1` 是小麥注音的排列、`3` 是拼音／雙拼；在未構成 `chewing_lists` 的組合（例如習慣 2 下改設 `PunctLayout=1`，或雙拼／漢語拼音配 `PunctLayout=3`），標點候選表就是 Windows 的那一張（`windows/host/src/engine.rs` 的 `WINDOWS_PUNCT_TABLE`），所以 `—`、`…` 打得出來（`Shift+.` 打出 。 再 ↓ 選 …）。
- 19 個台灣日常全形標點在預設（習慣 2、標點排列 2）的打法（↓ 開的標點候選把打出的標點算第 1 項，`docs/spec/keys-and-composition.md` §8.3）：

  | 標點 | 打法 | 標點 | 打法 |
  |---|---|---|---|
  | ， | `Shift+,` | 『 | `Shift+[` |
  | 。 | `Shift+.` | 』 | `Shift+]` |
  | 、 | `'` | （ | `Shift+9` |
  | ； | `Shift+'` | ） | `Shift+0` |
  | ： | `Shift+;` | 【 | `[` 再 ↓ 選第 5 項 |
  | ？ | `Shift+/` | 】 | `]` 再 ↓ 選第 5 項 |
  | ！ | `Shift+1` | 《 | `[` 再 ↓ 選第 3 項 |
  | 「 | `[` | 》 | `]` 再 ↓ 選第 3 項 |
  | 」 | `]` | — | `Shift+-` |
  | … | `'` 再 ↓ 選第 4 項 | | |

  設成習慣 0 加標點排列 1 時的打法：【、】在 `[`、`]` 再 ↓ 選第 7 項，— 在 `'` 再 ↓ 選第 5 項，… 在 `Shift+.` 再 ↓ 選第 9 項，其餘相同。

## 4. 輸出

核心算組字、候選與送出的字串；入口只做格式轉換（`ibus_types`）：

- `commit` 非空 → `CommitText`。
- 組字（`preedit`）→ `UpdatePreeditText`，整段底線、游標換算成字元數、模式 `PREEDIT_COMMIT`：失焦（`focus_out`／`disable`）時由 IBus 把畫面上的組字送出一次，引擎只清狀態（`release`）與隱藏候選窗，所以打到一半的注音不會無聲消失；`reset` 則釋放狀態、隱藏候選窗並立即送出空白不可見的 `UpdatePreeditText` 清除殘留組字。
- 候選窗開著（`candidate_selected >= 0`）→ `UpdateLookupTable`：一次送可見的一頁，標籤 1–9，游標在選取的那一項，直排或橫排照 `candidate_vertical`；被動預測列與背景結果見 §2.2；表不在畫面上時不送 `HideLookupTable`。
- 滑鼠點候選（`CandidateClicked`）→ 核心的 `pick`；候選窗開著時滑鼠捲動（`CursorUp`／`CursorDown`）→ 核心的方向鍵選取（直排送 ↑／↓，橫排送 ←／→）。兩者都照 §5.1 的閘門取學習權限；`PasswordOrPin` 下不呼叫核心。

### 4.1 設定檔

- 位置：`$XDG_CONFIG_HOME/bopomola/settings.conf`（沒設或不是絕對路徑時用 `~/.config/bopomola/settings.conf`）。
- **讀取**（啟動與每次重載同一個函式，`bopomola-settings-file` 的 `read_hardened`；設定程式讀寫時也用同一組檢查）：`open(O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)`，對檔案描述元 `fstat`：一般檔、擁有者是有效 uid、連結數 1、不超過 64 KiB（超過整份不用，不截斷）；讀完再 `fstat` 一次，變了就算讀不到；不是 UTF-8 或含 NUL 整份不用；開頭的 UTF-8 BOM 去掉。符號連結、FIFO、別人的檔、硬連結都不讀。
- 格式：一行一個 `名稱=數字`，名稱與值域和 Windows 的設定值相同（`KeyScheme`、`PunctLayout`、`Rerank`、`RerankLevel`、`CandidateVertical`、詞包 `PackAcg` 等，`windows/proto/src/settings.rs`）；`#` 開頭的行是註解；不認得的名稱、沒有 `=` 的行、不是數字的值都略過；超出範圍的值改用預設。另外：一行超過 256 位元組略過；同名重複時取最後一次；值後面接 `# 註解` 的那一行整行略過（值不是數字）；`+1` 照 Rust 的 `u32` 解析接受；CRLF 行尾照常處理。
- 啟動時沒有檔、讀不到或被拒用預設：與 Windows 不同，`KeyScheme` 預設 2、`PunctLayout` 預設 2（新酷音）、`ShiftToggle` 預設 0；`KeyScheme` 在檔裡可寫 0 到 2、`PunctLayout` 可寫 0 到 3（3 為拼音／雙拼；超出範圍各自回到預設 2），`ShiftToggle` 僅 1 開啟（缺漏或超出範圍回到預設 0）。這三個值由 Linux 共用的設定解析（`linux/settings-file/src/lib.rs`，引擎的 `linux/engine/src/config.rs` 與設定程式都透過它呼叫）在共用的 `Settings::from_lookup` 之後自己處理，因為 Windows 登錄值對 `KeyScheme` 的上限仍是 1、`PunctLayout` 只收 `{0, 1, 3}`（拒絕 2）且 `ShiftToggle` 預設開（Windows 行為不變）。
- **熱重載**：一條背景執行緒每 1 秒以 `fstatat(AT_SYMLINK_NOFOLLOW)` 看設定檔的（裝置、inode、大小、mtime 奈秒、ctime 奈秒）；某次輪詢發現變了、下一次輪詢仍是同一組值才讀（最壞約 2 秒加讀取與套用），讀到的描述元那組值和兩次輪詢不同就下一輪再讀；檔案消失也要連續兩次才回預設；只有 `NotFound` 算消失，其他 stat 錯誤（例如上層資料夾失去搜尋權限的 `EACCES`）保留目前設定，並把消失的計數歸零（之後的消失要再連續兩次）。重載時被拒（上面的讀取規則）保留目前設定、不套用，到檔案再變才重讀。套用的判斷與 Windows 常駐程序相同（`windows/host/src/settings_reg.rs` 的 `ReloadDriver::apply`）：沒有任何影響就不動；詞包、排列變了，或 `chewing_lists`（`KeyScheme == 2` 配 `PunctLayout == 2`，或 `KeyScheme == 2` 下注音排列配 `PunctLayout == 3`）這個條件變了（Windows 的標點表只在建引擎時裝，這個組合不裝，切換要和用同一份設定啟動時相同），就從共用的 `ShanjieShared` 重建（重建之間至少隔 500 ms；重建失敗保留現有引擎與詞包、排列，這次重建若是因為 `chewing_lists` 改變而起，`KeyScheme`、`PunctLayout` 也留在原值，其餘照套）；其他就地套用。
- `Prediction` 預設開，照設定檔（`Prediction=0` 關；IBus 與 `--socket` 都畫得出被動預測列）；單按 Shift 的 `ShiftToggle`、`ShiftSide` 也在這個檔，預設關、兩側皆可；兩者都隨熱重載套用。

## 5. 隱私（R2）與學習

- 組字、送出字串、候選、按鍵不進任何 log、journal、檔案或錯誤訊息；stderr 只有固定的英文狀態句（不含路徑）。
- **journal 只收這幾種行，內容只有固定字詞與十進位數字（重選那一行的 `call` 另可能是 daemon 回的 D-Bus 錯誤名稱，§2.1）**：重選每一輪那一行，以及重啟診斷的 `ready`、`obj=… first=…`、`keys` 三種行（格式見 §2.1）。這些行不記鍵值、鍵碼、修飾鍵狀態、組字、候選、隱私等級、那個物件是不是密碼欄，也不記逐鍵的時間。剩下的訊號：重啟後 30 秒內，在閘門認不出的密碼欄（例如一載入就自動聚焦、只收到 `(0, 0)` 的欄位，§8；或不帶 `PASSWORD` 的終端機 `sudo` 提示）打字，可能讓某個物件出現 `first=key`、`keys` 那一行的某一欄變成 `1+`。讀得到系統 journal 的群組因此可以知道「重啟後 30 秒內，某個沒被閘門擋下的欄位有人打字」，看不到內容、長度或節奏（每欄只有 `0`／`1+`，`first=key` 每個物件只有一行）。閘門擋下的欄位裡打的鍵不計數，也不產生 `first=key`。
- 不讀前文。IBus 入口不辨識 App（`ClientPolicy` 沒有 App 身分）；fcitx5 入口的 App 身分只用來選語體（§7.6）。

### 5.1 隱私閘門（IBus `ContentType`）

- 每個引擎物件各自一份等級，`ContentType` 屬性被寫入時重算。只看 `(purpose, hints)` 的原始位元，不看 daemon 的版本（較新的客戶端在舊 daemon 上也可能送 `HIDDEN_TEXT`）；purpose 是列舉（用 `==` 比），hints 是位元欄（用 `&` 測）。數值取自 IBus 的 `src/ibustypes.h`，E2E 每次對照安裝的 IBus：

  | 等級 | 條件 | 行為 |
  |---|---|---|
  | `PasswordOrPin` | purpose 是 `PASSWORD`（8）或 `PIN`（9），或 hints 有 `HIDDEN_TEXT`（`1 << 12`，IBus 1.5.34 起） | 每個按鍵直通給 App（`ProcessKeyEvent` 回 false、不送進核心）；`CandidateClicked`、`CursorUp`／`CursorDown`、`PageUp`／`PageDown`、單按 Shift 與 `InputMode` 的切換、背景結果的計時器都不呼叫核心；不開候選窗；不讀不寫學習 |
  | `PrivateOnly` | hints 有 `PRIVATE`（`1 << 11`，IBus 1.5.26 起），且不是上一級 | 照常組字與選字；學習不寫、照常讀（同 Windows `PRIVATE_ONLY`） |
  | `Normal` | 其他，含從未收到 `ContentType`（`(0, 0)` 是 `FREE_FORM`）；不認得的 purpose 值與 hints 位元不改等級 | 學習可寫可讀（只在 §5.2 的 store 開著時才真的寫） |

- **取樣**：每次呼叫共用 `engine.rs` 裡可能學習或讀學習的函式之前（`ProcessKeyEvent`、`CandidateClicked`、`CursorUp`／`CursorDown`、中英切換的 `set_ascii_with_auth`，以及之後新增的入口），用這個引擎物件當下的等級算 `LearnAuth`，不快取。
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

- `cargo test -p bopomola-engine`：鍵碼與鍵帽、Shift 標點保留不按 Shift 的鍵帽、特殊鍵與修飾鍵（含 AltGr 與 GNOME Shell `Mod4` 直通）、設定檔解析與夾限（Linux 預設 `KeyScheme=2`／`PunctLayout=2`／`ShiftToggle=0`、預測預設開、`ShiftToggle`、`ShiftSide`、256 位元組、重複、註解、`+1`、CRLF）、熱重載的兩次輪詢與消失回預設、隱私分級的原始位元與黏著、重啟後重選的每一輪決定（先收到 `CreateEngine` 不呼叫、`bopomola` 跳過到未設定才呼叫、讀不到跳過、別的名稱永久停、5 秒內都沒未設定就不呼叫）與時間表、每輪那一行只含固定字詞、重啟診斷三種行各自符合整行的格式（`^bopomola-engine: ready ms=[0-9]+ restarted=[01]$`、`^bopomola-engine: obj=[0-9]+ first=(focus_in|enable|key) ms=[0-9]+$`、`^bopomola-engine: keys notready=(0|1\+) busy=(0|1\+) unhandled=(0|1\+)$`）、閘門直通與 `map_key` 不收的鍵不計數也不產生 `first=key`、`(0, 0)` 欄位打 20 個鍵每欄最多 `1+`、物件行最多 8 個物件各 3 行、30 秒外不記、第一次啟動的程序不記物件行與 `keys` 行、Firefox 一般文字區的焦點序列結束時不留私密旗標、重啟退避與 60 秒視窗、環境清單、看門狗、英數組字中的鍵對應（`Shift+1` 是 `!`、不帶 `MOD_SHIFT`、`Mod4` 直通）、單按 Shift 的事件序列（`shift_keys`，含 `Mod4` 不誤判與共用的 `shift_tap.rs` 自己的測試）、預測列與候選窗的 label、游標與方向、`InputMode` 與 `FullWidth` property 依按鍵習慣合併註冊（習慣 2 含兩者、習慣 0/1 只含 `InputMode`）與 `PropertyActivate` 分派、作用中詞段的屬性切分、IBus 版本字串的解析（1.5.26、1.5.29、1.5.33、1.5.35、壞字串）、IBus 物件的 D-Bus 型別、UTF-16 游標換算、引擎設定的順序（`startup::prepare`：暖機乾淨與重新載入兩條路，CPU 數 8、2、0）。Linux 上另跑 `tests/learn_lock.rs`：兩個程序搶鎖（第二個進記憶體模式）、載入執行緒結束後鎖仍在、基底是符號連結／0750（改回 0700）／0770（拒用）、`XDG_DATA_HOME` 不存在或是相對路徑、鎖檔是符號連結或 FIFO、在 `PR_SET_DUMPABLE=0` 下經 `/proc/self/fd` 路徑寫學習（暫存檔 rename、隔離）並核對 0600／0700。
- `cargo test -p bopomola-settings-file`（Linux CI 與 macOS）：行的規則與 `str::lines` 一致、Linux 預設與夾限（`KeyScheme` 0–2 預設 2、`PunctLayout` 0–3 預設 2、`ShiftToggle` 預設 0）、設定檔讀取的拒用條件（過大、NUL、非 UTF-8、符號連結、硬連結、資料夾、FIFO）、寫入端的全部規則（§10.3 的測試）。
- `linux/engine/e2e/e2e.sh <開發建置的引擎執行檔>`：在私有的 D-Bus 工作階段與兩個私有 ibus-daemon（暫存資料夾裡的 socket、`IBUS_COMPONENT_PATH` 指到暫存的 component、共用一個 `XDG_DATA_HOME`；第一個 daemon 帶 `--verbose`，否則它起的元件的 stdout、stderr 會導到 /dev/null）用 PyGObject 客戶端送鍵：`hk4g4` 加 Enter 送出「測試」；§3 的 19 個標點逐一送出相符（預設的新酷音習慣）；`` ` `` 開符號選單、選「常用符號」再選第一個符號、Enter 送出；`Shift+Space` 與 `PropertyActivate("FullWidth")` 切換全形空白與 `FullWidth` 屬性更新；隱私數值與安裝的 IBus 相符；一般欄位選一個與組字區不同的候選（預測列開著時，↓ 的清單先列預測列的項目，所以不固定選第 2 項）後 `learning.tsv`（0600）、`learning/`（0700）、`engine.lock`（0600）出現；`PASSWORD`、`PIN`、`HIDDEN_TEXT`（daemon ≥ 1.5.34，否則印跳過與版本）下 `hk4g4` 每鍵直通；組字到一半改成 `PASSWORD` 時組字清掉、沒有送出；`PRIVATE` 照常選一個候選、學習檔位元組與修改時間不變；`PRIVATE` 打一半改回一般再 Enter 學習檔不變；第二個 daemon 上的第二支引擎不建立、不改任何檔；同一個帳號讀不到監督程序與工作程序的 `/proc/<pid>/environ`、讀得到 daemon 的（對照）；預設下 `[` 再 ↓ 的清單是新酷音那一列（【在第 5 項）；改設定檔的 `CandidateVertical` 後 4 秒內候選窗方向照新設定；`KeyScheme` 改成 1 再改回預設（進出習慣 2 要重建）各在 15 秒內生效（`KeyScheme=1` 時組字區空的 `Shift+,` 直通且重新註冊只有 `InputMode`、改回 2 時重新註冊同時含 `InputMode` 與 `FullWidth`）；把注音排列切到倚天再切回（只有重建會改排列，各以 `hk4g4` 加 Enter 送出的字確認）後，選一個和組字區不同的候選，學習仍寫同一個 `learning.tsv`；這時 `KeyScheme=0`，`[` 再 ↓ 列的是 Windows 表那一列（【在第 7 項），改成 `KeyScheme=2` 後 15 秒內變回新酷音那一列；再只寫 `PunctLayout=1`（習慣仍是 2）後 15 秒內 `Shift+.` 再 ↓ 列的是 Windows 表的 。 列（含 …）；C2：`hk4g4` 之後不再按鍵就收到被動預測列（第一格 label `⇥`、其他格空、游標不可見）、等待期間沒有收到 `HideLookupTable`、Tab 之後 label 1–9 與游標可見、選第 1 項再 Enter 送出；不按 Enter，背景語意校正把「你在顯示一次」改成「你再顯示一次」（公開錯字回報列的句子）；`InputMode`（中）與 `FullWidth`（半）在 `Enable` 後一起註冊、`PropertyActivate` 切換後 `UpdateProperty` 帶「英」（測試在匯流排上直接訂閱這兩個訊號）；把 `ShiftToggle=1`、`ShiftSide=1` 寫進設定檔、等熱重載後，組字區空時單按右 Shift 後 `hk` 每鍵回 false、再按一次回中文；組字中（`hk4`）單按右 Shift 組字保留，`Shift+h`、`Shift+1` 在同一個組字區留下 `H!`；Shift+字母與左 Shift 不切；組出一個音節、看到被動預測列後單按右 Shift，下一鍵之前收到隱藏且不再收到候選表更新，Enter 送出後 `hk` 回 false 且不再收到候選表更新；`PASSWORD` 下單按 Shift 與 `PropertyActivate` 都不切換；daemon 1.5.33 以前組字屬性只有底線；`kill -KILL` 工作程序（PID 取自監督程序的子程序）後 3 秒內新的工作程序出現、15 秒內打得出字、再打 `hk4g4` 加 Enter 送出「測試」；60 秒內第 5 次殺掉後監督程序結束、沒有工作程序；兩個 daemon 的 stderr 沒有 `CRITICAL`、沒有打過的字；第一個 daemon 的 stderr 裡有引擎印的 `rerank threads` 那一行，而且 CPU 數 ≥ 4 時是 4、否則是 1（§2）。CI 的 `linux-engine` job（ubuntu-24.04）每次跑。
- 實機：GNOME（Ubuntu 24.04 的 GNOME 46、Fedora 45 的 GNOME 51）在 GNOME 文字編輯器與 Firefox 打 `hk4g4` 加 Enter、↓ 開候選、按 2 選字；Ubuntu 24.04 另外在 Firefox 逐一打 §3 的 19 個標點；打字時出現首格 `⇥` 的預測列、Tab 進入可選；頂列顯示「中」、切換後顯示「英」；`ShiftToggle` 開時單按 Shift 切換；Fedora 45（GNOME 51）上組字的作用中詞段看得出不同。

## 7. fcitx5 入口（LINUX-C4＋C5）

### 7.1 組成

- 一支常駐引擎、兩個入口：IBus 入口在引擎程序內（§2），fcitx5 入口是 fcitx5 程序裡的薄 addon，經 Unix socket 連到 `bopomola-engine --socket`。線上格式是 `windows/proto`（固定寬度、16 位元組標頭、`MAX_LEN` 64 KiB、解碼前先驗長度）。
- `bopomola-engine --socket`（`linux/engine/src/serve.rs`，傳輸與檢查在函式庫的 `socket.rs`）：只開 socket、不連 IBus；`--ibus` 不開 socket。訊息的處理是共用的 `engine.rs`（同 Windows 常駐程序與 IBus 入口）。開發建置在 macOS 也有 `--socket`（本機測試用；沒有沙盒檢查、不開學習）。
- `linux/fcitx5-client`（Rust，`staticlib`）：socket 連線、Hello、編碼與解碼（`windows/proto` 的 `encode_client`／`decode_server`、`out_ok`／`snapshot_ok`）、逾時、斷路器、Poll、啟動引擎、隱私閘門、按鍵對應。客戶端狀態機用 `#[path]` 共用 Windows 文字服務的 `client.rs`（`ConnState`、`ClientPort`、`key_attempt_conn`、`reap_pending_key_conn`、`poll_conn`）、`poll.rs`（`Late`、`Poller`）、`timing.rs`、`shift_tap.rs`，以及 IBus 入口的 `keys.rs`、`privacy.rs`；Linux 只寫 socket 版的 `ClientPort`（`addon.rs`）與系統呼叫（`sys.rs`）。為了共用，`client.rs` 的 `send`、`answer_counted`、`call_msg` 改成 `pub(crate)`，Poll 的本體抽成 `poll_conn`（Windows 的 `poll_on` 呼叫它），Windows 的行為不變。
- `linux/fcitx5`（C++，CMake）：fcitx5 的 `InputMethodEngineV2`，只做 fcitx5 API 與 C ABI（`linux/fcitx5-client/include/bopomola_client.h`）之間的轉換，不算組字與候選。設定檔：`data/bopomola-addon.conf`（`Library=libbopomola`）、`data/bopomola-im.conf`（輸入法 `bopomola`，標籤「解」）。
- **C ABI**：每個 `extern "C"` 函式的本體包在 `catch_unwind` 裡，panic 時回直通（並斷線），panic hook 靜音；這個 crate 不設 `panic = "abort"`。輸出 `BopomolaOut*`、`BopomolaClient*`、`BopomolaCtx*` 都由 Rust 擁有，只能用各自的 `_free` 釋放（接受 NULL），C++ 用 `unique_ptr` 加自訂刪除器；`Out` 借出的字串是（指標、長度）的 UTF-8、不以 NUL 結尾，在那個 `Out` 釋放前有效。Rust 不保存 C++ 傳進來的指標（程式名當場複製清理）。只能從建立客戶端的執行緒（fcitx5 主執行緒）呼叫，別的執行緒一律得到直通。addon 的 `.so` 以 `-Wl,--exclude-libs,ALL` 與版本腳本 `linux/fcitx5/exports.map`（`global` 只有工廠函式、其餘 `local: *`）連結，只匯出 fcitx5 的 `fcitx_addon_factory_instance`：CI 以 `nm -D --defined-only` 列出所有已定義的動態符號（不分類型），必須剛好是這一個，多出或缺少的名稱印出來後失敗；`_init`、`_fini` 這類工具鏈的符號也不例外。

### 7.2 資料流

- 每支 fcitx5 程序**一條**連線，服務所有輸入情境；`ctx` 是客戶端自己單調遞增的計數（不用指標值）。Hello 的 `app_id` 送空字串，每個情境的 App 以 `SetApp` 另報（§7.6）。
- 按鍵：fcitx5 的 `KeyEvent` → `bopomola_key`（keysym、X 鍵碼、fcitx5 的 `KeyStates`、放開與否、`capabilityFlags()`、`program()`）→ 隱私閘門（§7.5）→ `keys::map_key`（X 鍵碼減 8 成 evdev 鍵碼；fcitx5 的 Super／Super2→`SUPER`、Hyper／Hyper2→`HYPER`、Meta→`META`，其餘同 IBus 的位元）→ `Key` → 引擎的 `Out` → C++ 先送出 `commit`，再畫組字與候選。回傳的旗標：`EAT`（`filterAndAccept`）、`APPLY`（有 `Out`）、`CLEAR`（清掉組字、不送出）、`END`（組字結束、畫面上的字送出，同 Windows 的「組字結束、字留著」；不會和 `Out` 一起回，見 §7.4）、`POLL`（開 30 ms 的 Poll 計時器）、`MODE`（中英變了）、`REAP`（啟動了引擎、開回收計時器）。
- 放開事件只給單按 Shift 判定用；`Ctrl+;` 在組字區空時不攔（`filterAndAccept` 不呼叫），交給 fcitx5（剪貼簿）。
- 重排與預測：回覆帶 `pending`／`pred_pending` 時以 fcitx5 的計時事件每 30 ms 拉一次（`poll::Poller`、`poll_conn`），單次期限 40 ms（寫入加讀取），從最後一個帶 pending 的回覆起最多 600 ms；遲到的回覆依 seq 丟棄（`Late`）；拿到快照就更新畫面，不再 pending 就停。計時器每個情境一個，只在自己的回呼裡重新排程、不在回呼裡銷毀。
- 滑鼠點候選（`CandidateWord::select`）→ `Pick`（帶同一次呼叫裡取樣的 `allow_learning`，§7.5）；`deactivate`、`reset`、focus out → `Release{ctx}`（期限 40 ms，失敗不重送）並清畫面；情境取得焦點時，連線在就送 `SetApp`。

### 7.3 socket 與授權

- **程序設定**（`--socket` 一啟動、開任何執行緒之前）：`fork` 一次、父程序立刻 `_exit(0)`（addon 只收這一個子程序，引擎是孫程序）；`umask(077)`，不改回；`close_range(3, ~0U, 0)`，失敗就逐一關 `/proc/self/fd` 底下 ≥ 3 的描述元；`PR_SET_DUMPABLE` 0、`RLIMIT_CORE` 0；靜音 panic hook；`euid == 0` 或 `euid != uid` 時以 13 結束。
- **路徑**：`$XDG_RUNTIME_DIR/bopomola/engine.sock`，只用 pathname socket（路徑是絕對路徑，不會是 abstract）。`XDG_RUNTIME_DIR` 沒設、不是絕對路徑、不是擁有者為有效 uid 的 0700 資料夾，或完整路徑超過 107 位元組：不開 socket、以 11 結束；不退到 `/tmp`。
- **建立**：`bopomola` 以 `mkdirat(0700)` 建立、`O_DIRECTORY | O_NOFOLLOW` 開來核對擁有者與「沒有群組與其他人的位元」，不合就以 12 結束；`flock(LOCK_EX | LOCK_NB)` 同資料夾的 `engine.sock.lock`（0600、一般檔、連結數 1），拿到的那支才刪殘留的舊 socket 再 `bind`，拿不到（另一支引擎在服務）就以 0 結束；綁定後核對 socket 檔沒有群組與其他人的位元。bind、listen 與 accept 執行緒在**載入模型之前**啟動；`engine::ready()` 為假時 Hello 之後回 `NotReady` 並關閉。
- **每條連線**：`accept` 後立刻以 `SO_PEERCRED` 核對 `uid == geteuid()`，不符就關閉、不回任何訊息；接著拒絕沙盒裡的對端（同 Windows 擋 AppContainer）：先取對端的 pidfd（`SO_PEERPIDFD`，核心 6.5 起；沒有就 `pidfd_open(pid)`），看 `/proc/<pid>/root/.flatpak-info` 是否存在、`/proc/<pid>/cgroup` 是否含 `snap.` 或 `app-flatpak-`，最後確認 pidfd 那個程序還活著；是沙盒、讀不到、或程序已結束（判斷不出）一律關閉。pid 只用在這個檢查、不記錄。同時開著最多 16 條：名額在 accept 執行緒先佔，超過就直接關閉（讀 Hello 之前沒有 seq，不送 `Refuse`）；每條連線一支執行緒，Hello 的等待不在 accept 執行緒上。Hello 必須在 accept 後 1 秒內收齊；寫入逾時 1 秒；訊框之間不設期限，但一則訊框的第一個位元組到了之後整則要在 1 秒內收齊，否則斷線；讀取期間不持有任何引擎鎖。第一則必須是 Hello 且只有一則（`HostSession::accept`）；版本不同回 `Refuse{1}`。每條連線一個全域遞增的 `Owner.conn`；連線結束一律 `engine::drop_connection(conn)`；每條連線的處理包在 `guard::run` 裡。
- **只接受的訊息**：`Key`、`Release`、`Reset`、`Poll`、`GetConfig`、`Pick`、`Page`、`SetAscii`、`SetApp`；其他（含 `ClearLearning`、`MenuAction`、`GetDiag`、第二個 Hello、不認得的型別、任何解不開的訊框）一律靜默斷線。設定程式與引擎的通道在 LINUX-C7。
- **授權與學習權**：`SO_PEERCRED` 的同 uid 是唯一的授權。會寫學習的三種訊息都帶客戶端當下的閘門取樣：`Key`、`Pick`、`SetAscii` 的 `LearnAuth.write` 就是該訊息的 `allow_learning`，`read = true`；共用 `engine.rs` 再與組字的 `ctx_allow_learning` 取交集，只會收窄。`Page` 不寫學習、不帶旗標（`write = true`，同樣由 `ctx_allow_learning` 收窄）。`ClientPolicy.allow_left_context = false`；收到的 `left_context` 一律不用並清零（客戶端一律送空字串）。
- **學習與設定**：同 IBus 入口，拿 `engine.lock`、開學習（拿不到是記憶體模式；IBus 與 fcitx5 的引擎同時存在時由這把鎖決定誰寫學習），熱重載設定檔（§4.1）。
- **殘留的舊引擎**：每 30 秒核對 `engine.sock` 路徑的（裝置、inode）仍是綁定時的那一組，以及學習鎖檔的路徑仍指向持有中的 inode；任一項不符（例如登出時 `/run/user/<uid>` 被卸載）就正常結束。零連線滿 10 分鐘也結束（先刪掉自己的 socket 檔；下次連不上時 addon 重新啟動）。
- **R2**：伺服器的錯誤只印固定英文句，不含訊框、路徑、App 名稱或 pid。

### 7.4 直通、逾時與啟動引擎

- socket 以 `SOCK_NONBLOCK | SOCK_CLOEXEC` 建立後 `connect`；`EAGAIN`（backlog 滿）、`ENOENT`、`ECONNREFUSED` 都當成連不上、這一鍵直通，只有 `ENOENT`／`ECONNREFUSED` 觸發啟動引擎。連上後以 `SO_PEERCRED` 核對伺服器 uid 等於自己的 uid，不符就關閉、這一鍵直通。
- 連線、Hello、Welcome、Key 共用同一個 500 ms 期限；每次讀寫都以 `poll(2)` 依剩餘時間等，不論共用狀態機自己的期限多長，socket 那一層都不等過這一次呼叫的上限（按鍵與點選 500 ms；Poll、`Release`、`SetApp` 40 ms）。連續 2 次逾時開斷路器 10 秒；0 位元組逾時進入 Windows 的 `PendingKey`（保留連線 5 秒，計時器以不等待的方式收遲到的回覆並套用；這期間的下一鍵若回覆已到就先套用再送，否則直接吃掉、不等；先套用的回覆之後那一鍵讓組字結束時，回覆的組字接在它的 `commit` 後面送出、它畫的組字與候選窗都清掉，不送出回覆之前畫面上的組字）；`Refuse{1}` 永久直通到 fcitx5 重啟；`Refuse{3}` 冷卻 60 秒；`NotReady`、`Busy` 這一鍵直通（`Busy` 先在 500 ms 內退避重試）；組字中寫入失敗不重送，組字結束（`END`）。
- 寫 socket 一律 `send(fd, …, MSG_NOSIGNAL)`（macOS 的開發建置用 `SO_NOSIGPIPE`）；不呼叫 `signal`／`sigaction`、不裝 handler、不呼叫 `waitpid(-1)` 或 `wait()`。
- **啟動引擎**：`posix_spawn` 執行建置時寫死的引擎路徑（`BOPOMOLA_ENGINE_PATH`，沒設是 `/usr/libexec/bopomola-engine`；不讀執行期環境變數、不經 `PATH`、不用 `/proc/self/exe`）加 `--socket`。啟動前核對引擎檔：一般檔、擁有者 root、沒有群組與其他人的寫入位元（開發建置 `dev` 允許擁有者是有效 uid）。`POSIX_SPAWN_SETSIGMASK` 空遮罩、`POSIX_SPAWN_SETSIGDEF` 所有訊號回預設；環境只給 `HOME`、`XDG_RUNTIME_DIR`、`XDG_DATA_HOME`、`XDG_CONFIG_HOME`、`LANG`、`LC_*`（有設才給；開發建置另加 `BOPOMOLA_DATA`）；stdin、stdout 指到 `/dev/null`、stderr 沿用；`posix_spawn_file_actions_addclosefrom_np(3)`（glibc ≥ 2.34，支援的發行版都有）。這一鍵直通；10 秒內不重複啟動；不等它啟動完成。收屍：fcitx5 計時事件每 50 ms、最多 2 秒，對自己記下的那一個 pid 做 `waitpid(pid, WNOHANG)`，收到或 `ECHILD` 就停；孫程序（引擎本身）交給 init 或 subreaper；不對任何程序送訊號。

### 7.5 隱私

- 每鍵取樣 `capabilityFlags()`，不快取：`Password`（`1 << 3`）或 `program()` 在 §5.1 的密碼管理器名單上（`privacy::PASSWORD_MANAGERS`，與 IBus 的閘門共用一份，比對不分大小寫；名單只用來多擋）→ 整個情境直通、不送進引擎（同 `PasswordOrPin`）；`Sensitive`（`1ULL << 36`，5.0.14 的標頭沒有，Rust 端用原始位元）→ 照常組字、`allow_learning = false`（同 `PrivateOnly`）。分級與黏著共用 `privacy::Gate`（fcitx5 的旗標換成同義的 IBus 位元）：組字曾在隱私等級下（含引擎還沒回答的鍵、只有 `InputContextCapabilityChanged` 事件而沒有按鍵的時候），到組字結束前都不學。
- 點候選（`Pick`）與右 Shift 切換（`SetAscii`）也一樣：在同一次呼叫裡先用當下的 `capabilityFlags()` 更新閘門再取樣，結果放進訊息的 `allow_learning`；伺服器照用（§7.3）。所以組字中欄位轉成 `Sensitive`、沒有按鍵就點選或切換，也不學。
- **轉入 `Password` 時正在組字**（下一鍵，或 fcitx5 的 `InputContextCapabilityChanged` 事件當下）：送 `Release{ctx}`、清掉組字與候選、不送出、停掉 Poll。

### 7.6 App 身分與聊天 App 名單

- `windows/proto` 的 `PROTO = 10` 在 `Pick`、`SetAscii` 尾端各加一個 `allow_learning` 位元組（§7.3），並新增客戶端訊息 `SetApp { ctx, app_id }`（`T_SET_APP = 0x0D`，沒有回覆，同 `Release`；`app_id` 單行、最多 256 個 UTF-16 單位；空字串＝忘掉這個 `ctx`）。addon 在情境取得焦點、以及每一鍵之前，`program()` 與這條連線上次送的（`ctx`, App）不同時送一次；新的連線一律先收到 `SetApp` 才收到按鍵，同一鍵裡因為舊連線已斷而重連時也在重送那一鍵之前送（`SetApp` 寫入失敗照按鍵寫入失敗處理：組字中不重送）。`program()` 在 Rust 端清理：lossy UTF-8、去掉控制字元與 U+2028／U+2029、在字元邊界截到 256 個 UTF-16 單位。
- 伺服器收到就以每次開機隨機鍵雜湊、丟掉明文，存進「每條連線、每個 `ctx`」的表（每條連線最多 4096 個，滿了整張表重來），這個 `ctx` 之後的按鍵用它組 `ClientPolicy.identity`。只用來選語體，不用在任何授權。
- **Linux 聊天 App 名單**（`linux/engine/src/chat_apps.rs`；程式名或 Wayland／Flatpak App ID，比對不分大小寫）：`discord`、`com.discordapp.Discord`、`org.telegram.desktop`、`telegram-desktop`、`signal-desktop`、`org.signal.Signal`、`slack`、`com.slack.Slack`、`element`、`im.riot.Riot`、`line`。語體自動時，名單上的 App 用聊天、其他用書面；設定的 per-App 覆寫優先（共用 `profile::resolve_profile_opt`）。Windows 的名單（`.exe`）不變。

### 7.7 畫面、按鍵與 fcitx5 版本

- 組字：客戶端支援 preedit（`CapabilityFlag::Preedit`）時 `inputPanel().setClientPreedit`，否則 `setPreedit`；整段底線，游標換算成位元組位置。
- 候選：`CommonCandidateList`，直排或橫排照 `candidate_vertical`；開著的候選窗標籤 1–9、游標在選取的那一項；被動預測列首格標籤「⇥」、其餘無標籤、`cursorIndex = -1`（不反白）。「⇥」用 `setLabels` 放，不用 `CandidateWord::setCustomLabel`，5.0.14 到 5.1.x 都有同樣的 API。
- 中英：狀態區的 `subMode`／`subModeLabel` 是「中」／「英」。單按 Shift（`ShiftToggle`，預設關）只認右 Shift：fcitx5 的左 Shift 留給 fcitx5 自己；`ShiftSide` 設成「左」時在 fcitx5 不切換（設定頁要寫明）。英文模式且沒有組字時按鍵直通；正在組字時切換會送 `SetAscii`（帶 §7.5 的閘門取樣）。
- 支援範圍：Ubuntu 22.04（fcitx5 5.0.14）到 Fedora 45／Arch（5.1.x），同一份原始碼：舊的 `FCITX_ADDON_FACTORY` 巨集（`FCITX_ADDON_FACTORY_V2` 要 5.1.12）、自寫 CMake，每個發行版各編一份。CI 在 `ubuntu:22.04`（5.0.14）與 `debian:12`（5.0.21）容器裡只編目的檔（`bopomola_obj`）。

### 7.8 驗證

- `cargo test -p bopomola-engine`：socket 路徑規則（107 位元組、相對路徑、沒設）、cgroup 的沙盒標記、`bind` 拒絕不安全的執行期資料夾與群組位元的 `bopomola`、殘留 socket 被取代、第二支引擎拿不到鎖、綁定後路徑被換掉就不再是自己的、訊框的長度與 1 秒期限、對端關閉、`SO_PEERCRED` 讀到自己；Linux 上另驗已結束（已回收）的 pid 判為判斷不出。聊天 App 名單、密碼管理器名單、`SetApp` 的編解碼與上限、`Pick`／`SetAscii` 的 `allow_learning` 兩種值來回、少一個或多一個位元組與不是 0／1 的旗標被拒（`shanjie-win-proto`）。
- `cargo test -p bopomola-fcitx5-client`：共用的 Windows 狀態機測試（同一份原始碼在這個 crate 裡再跑一次）、`app_id` 清理、旗標到閘門的對應、fcitx5 修飾位元到 IBus 位元、伺服器 uid 核對（假的 uid）、引擎環境清單、UTF-16 游標換算、NULL handle 與別的執行緒得到直通；對假引擎的真 socket（`tests/socket.rs`）：正常一鍵前先送 `SetApp`、同一鍵裡重連時新連線先收到 `SetApp` 再收到按鍵、遲到的回覆之後那一鍵組字結束時不帶 `END`（回覆的組字接在 `commit` 後、不留候選）、`Sensitive` 的鍵 `allow_learning` 為假、`Release`；點候選與右 Shift 送出的旗標：一般組字為真、沒有事件就帶 `Sensitive` 點選或切換為假、`Sensitive` 事件後改回一般再點選或切換仍為假、送出後下一段為真；寫入時對端已關則這一鍵直通且組字結束；從不 accept 的引擎每鍵 450–650 ms、兩次後斷路器開、之後立即直通；沒回覆的鍵進 `PendingKey`、下一鍵不等、計時器收到遲到的回覆；`NotReady` 直通且不留連線；`Password` 與密碼管理器不連線、不啟動引擎；引擎不在時啟動假引擎、收屍後沒有殭屍、只帶允許的環境與 `--socket`。`tests/sigpipe.rs` 把 SIGPIPE 設回預設後對已關的引擎寫入，程序不死。`tests/engine.rs`（設 `BOPOMOLA_TEST_ENGINE` 與 `BOPOMOLA_DATA` 才跑）：引擎不在時第一鍵 500 ms 內直通並啟動真的引擎、收屍、模型載入後打 `hk4g4` 加 Enter 得「測試」。
- `linux/engine/e2e/socket_e2e.py <開發建置的引擎>`：載入前就有 socket（0700 資料夾、socket 沒有群組與其他人的位元）；`hk4g4` 加 Enter 送出「測試」；長度 < 16、> 64 KiB、短於實際、Hello 前的 Key、第一則是不認得的型別、第二個 Hello、不認得的型別、`ClearLearning`、`MenuAction`、`GetDiag`、超過 256 的左文都被靜默斷線且之後仍服務；開了頭沒收齊的訊框 1 秒左右被斷；沒有 Hello 1 秒左右被斷；第 17 條連線立刻被關；`SetApp(org.telegram.desktop)` 與 `SetApp(kate)` 打 dev302 第 287、131 列的讀音得到不同的字；`allow_learning` 假時選字不寫 `learning.tsv`、真時寫（0600，Linux）；按鍵都帶真、標準排列點選後 `SetAscii{allow_learning=false}` 再 Enter 不學（對照組帶真會學，Linux），雙拼（`Layout=2`）與漢語拼音（`Layout=3`）點選即送出的 `Pick{allow_learning=false}` 不寫 `learning.tsv`、下一次首選不變，組字中 `SetAscii{allow_learning=false}` 送出也不寫（對照組 `Pick` 帶真會寫，Linux；漢語拼音另驗學到的詞下一次排第一）；模型載入中（開發建置的 `BOPOMOLA_TEST_LOAD_DELAY_MS`）Hello 得到 `NotReady` 後被關；別的 uid（開發建置的 `BOPOMOLA_TEST_SOCKET_DIR` 把 socket 綁在 0777 的資料夾並開放權限，以 `sudo -n -u nobody` 連線）被 `SO_PEERCRED` 關掉，沒有免密碼 sudo 時跳過並印原因；沙盒：`bwrap` 把檔綁到 `/.flatpak-info` 的對端被關、沒有標記的 `bwrap` 對端照常服務，`systemd-run --user --scope` 的 `app-flatpak-…`、`snap.…` scope 被關（沒有 user systemd 時跳過並印原因）；對端連上就結束的情況從外面看不出差別，由上面 Linux 的單元測試驗；引擎的 stderr 沒有打過的字與 App 名稱。
- `linux/fcitx5/e2e/e2e.sh <libbopomola.so> <開發建置的引擎>`：私有 D-Bus 工作階段裡的私有 fcitx5（`--disable=all --enable=keyboard,dbus,dbusfrontend,bopomola`；fcitx5 的 dbus 模組相依於 keyboard，設定、資料、執行期資料夾都在暫存資料夾），經 `org.fcitx.Fcitx.InputMethod1` 建輸入情境（`program` 是 `kate`）、送鍵：引擎不在時第一鍵 500 ms 內直通並啟動引擎、fcitx5 底下沒有殭屍；`hk4g4` 加 Enter 送出「測試」；§3 的 19 個標點逐一送出；`Sensitive` 下 ↓ 選第 2 項、`learning.tsv` 不變；一般欄位 ↓ 選第 2 項並寫出 `learning.tsv`；`Password` 時 `hk4g4` 每鍵直通、組字中轉入 `Password` 時清掉不送出；殺掉引擎後下一鍵 500 ms 內直通、fcitx5 還活著、之後再打得出字；引擎被 SIGSTOP 時每鍵 500 ms 內回來、fcitx5 照常回應，SIGCONT 後再打得出字；fcitx5 的 stderr 沒有打過的字。CI 的 `linux-engine` job 每次跑上面全部。
- 實機（KDE Plasma 6，Fedora 45 KDE aarch64 VM）：Kate 與 Firefox 打 `hk4g4` 加 Enter、↓ 選第 2 項、被動預測列首格有「⇥」、`Ctrl+;` 在組字區空時開出 fcitx5 剪貼簿、Firefox 的密碼欄直通、殺掉引擎後下一鍵直通且 10 秒內恢復中文；打字後 journal 不含打出的字。

## 8. 已知限制（這一片）

- 學習檔的基底在 `~/.local/share` 底下時，`~/.local` 或 `~/.local/share` 是符號連結（例如 dotfile 工具建的）就不寫學習檔：路徑逐層以 `O_NOFOLLOW` 開，遇到連結判為不安全，學習只留在記憶體，stderr 印一行固定的英文說明。設 `XDG_DATA_HOME` 指到實際資料夾可避開。
- 清除學習還沒有；fcitx5 入口的單按 Shift 只認右 Shift。
- 游標旁的印章提示、Tab 展開的候選網格、候選窗內的設定鈕在 IBus 原生面板沒有對應：中英提示用頂列的 `InputMode`，預測列的第一格用 `⇥` label，展開網格是一長串清單。
- fcitx5 入口：同一帳號的各工作階段共用 `XDG_RUNTIME_DIR`（logind 每個帳號一個），所以共用一支 `--socket` 引擎與一把學習鎖。沙盒 App 預設看不到這個 socket（pathname socket 不在它的沙盒裡）；使用者自己給了 `--filesystem=xdg-run/bopomola` 或更寬的權限時，連線仍會被 §7.3 的沙盒檢查關掉。同一帳號、已能在沙盒外執行程式的程式不在防護範圍內。`program()` 是 App 自報的，只用來選語體與多擋密碼管理器。`PendingKey` 期間回覆還沒到時的下一鍵會被吃掉（不像 Windows 先等最多 500 ms），所以引擎卡住時可能少幾個鍵。前文一律不送。GNOME＋fcitx5 不支援。
- 沒有程式名閘門：隱私只靠 App 送來的 purpose 與 hints，看不出 App 是不是密碼管理器。GNOME Wayland 與 Qt App 本來就沒有程式名；GNOME on Xorg 的 GTK App 有，閘門在 LINUX-C2S2。
- 各 App 送的 `ContentType`（探針 P3，GNOME 46 Wayland）：GTK4 `GtkPasswordEntry`、Firefox 與 Chromium 的密碼欄送 `PASSWORD`＋`PRIVATE`（直通）；`ContentType` 都在第一個按鍵之前到。Firefox 的一般文字區取得焦點時會短暫送 `PASSWORD`＋`PRIVATE` → `PASSWORD` → 一般，那時沒有組字，不影響。偵測不到的：GTK3 的隱藏輸入欄（`visibility=FALSE`）沒設 input purpose 時不送 `ContentType`，按鍵照樣進引擎、學習可能寫入；Firefox 無痕視窗不帶 `PRIVATE`，照一般欄位學習。Qt 的密碼欄不送 `ContentType`，但 Qt 本身不把它的按鍵交給輸入法。X11（GNOME on Xorg）：GTK3 的隱藏輸入欄與 Chromium 的密碼欄完全不把按鍵交給輸入法；X11 從不送 `PRIVATE`。
- GNOME Wayland 上，GTK4 欄位只設 `GTK_INPUT_HINT_PRIVATE`（用途不是密碼或 PIN）時，`PRIVATE` 送不到引擎：GTK 預設的 Wayland 輸入法模組不把這個提示轉成 text-input-v3 的 `sensitive_data`（gtk 4.24.2 的 `translate_hints` 只在密碼與 PIN 用途時加 `sensitive_data`；mutter 與 GNOME Shell 收到 `sensitive_data` 都會轉成 IBus 的 `PRIVATE`）。引擎收到的是 `(0, 0)`、`(0, 4)`，照一般欄位學習，任何 IBus 引擎都一樣。同一支 App 以 `GTK_IM_MODULE=ibus` 執行時，IBus 的 GTK 模組原樣送出 `ContentType (0, 2048)`，引擎判 `PrivateOnly`：照常組字與選字，學習檔逐位元組不變（GNOME 51、gtk 4.24.2、IBus 1.5.35 實機量到）。
- 家目錄在網路檔案系統上時，`flock` 可能只在本機有效，不另外偵測。
- 沙盒 App（Flatpak、Snap）能不能讀學習檔取決於它的沙盒授權（例如 `--filesystem=home`），這裡不另加防護。
- 作用中詞段的標示（`IBUS_ATTR_TYPE_HINT`）要 IBus 1.5.33 以上、而且 GNOME Shell 51 起才轉送：GNOME 46 與更早、以及 IBus 1.5.26 到 1.5.32 只看得到整段底線。
- 沒有查過的行為：IBus 1.5.26 收到不認得的屬性類型會怎樣（所以不送）；GNOME Shell 候選窗對 `cursor_visible = false` 與空 label 的實際畫法（以實機為準）。
- 切換時核心忙碌（`Busy`）或模型還沒載入完成，入口的旗標仍然翻轉、核心的 ASCII 狀態沒有改；組字中發生這件事時，之後的英文字元會被核心當注音鍵處理〔推論，沒有量〕。
- 單按 Shift 的「按著滑鼠鍵」只看 IBus `state` 裡的按鍵位元。
- 工作程序當掉或被殺時由監督程序重啟，重啟後以 `SetGlobalEngine` 讓 daemon 重建引擎物件（§2.1）；使用者當掉前已切到別的輸入來源時不重新選取。重選最多重試 5 秒，5 秒後仍沒有重建就放棄，之後的按鍵照下面各桌面的行為。60 秒內第 5 次當掉後不再重啟；IBus 1.5.26–1.5.28 上重啟後不保證重建。引擎不在（重建之前、放棄重啟之後、或沒重建）時的按鍵依桌面而不同：GNOME 46 把鍵直接以英文字母送進 App（同 LINUX-C1），GNOME 51 吞掉按鍵、什麼都不送進 App，直到使用者重新選取輸入來源。組字區打到一半的注音由 IBus 原樣送進 App（`PREEDIT_COMMIT`）。
- 重啟後偶爾打出英文字母（追蹤 #348）：GNOME 51、IBus 1.5.35 上曾有一趟驗收，工作程序被 `SIGKILL` 重啟後，同一個編輯器視窗裡打 `hk4g4` 加 Enter 送進的是英文字母，不是「測試」；同一趟的 `SIGABRT` 重啟正常，重選每一輪的紀錄和正常的趟次相同（第 1 輪 `call=ok created=true`）。之後同一台機器上 58 次重啟（其中 24 次在 8 趟全程錄 IBus 匯流排的完整驗收裡）都沒有再出現，原因未查明；§2.1 的重啟診斷各行用來分辨是哪一種原因。遇到時重新選取輸入來源（GNOME 的 Super+Space 切走再切回）就恢復。
- 重選和使用者自己的切換撞在一起時：使用者切換輸入來源的請求在 ibus-daemon 裡還沒完成時（切換做完之前 `GlobalEngine` 照樣讀到未設定），重啟後的工作程序讀到未設定、送出的那一次 `SetGlobalEngine` 一到 daemon，就會取消使用者的那個切換。工作程序的 1 秒逾時只限制它自己等多久，不限制 daemon 什麼時候處理。
- GNOME Wayland 上，Firefox 的頁面一載入就自動聚焦 `<input type=password>` 時，GNOME Shell 對輸入情境只送 `ContentType (0, 0)`、從不送 `PASSWORD`，所以引擎在那個欄位照常組字，任何 IBus 引擎都一樣；用 Tab 或滑鼠移進那個欄位時會送 `PASSWORD`，按鍵直通（GNOME 51 以匯流排監聽量到；GNOME 46 的這個情境沒量）。

## 9. 打包（LINUX-C9a，只建、不發佈）

- **套件**：`bopomola-engine`（引擎 `/usr/libexec/bopomola/bopomola-engine` 與 IBus component `/usr/share/ibus/component/bopomola.xml`）與 `bopomola-data`（`/usr/share/bopomola/data/{lexicon,packs,lm}`，`Architecture: all`／`noarch`，自己的版本號）。發行版：Ubuntu 22.04／24.04／26.04、Debian 12／13、Fedora 44／45，各 x86_64 與 aarch64。配方是各發行版的原生配方，在 `packaging/linux/`：`debian/`（只有引擎）、`debian-data/`（只有資料）、`bopomola.spec`、`bopomola-data.spec`；流程在 `packaging/linux/build.sh`，工作流程是 `.github/workflows/linux-packages.yml`。產物（套件與 `SHA256SUMS`）只上傳成 CI artifact、保留 14 天，不發佈到任何地方。
- **原始碼**：一律 `git archive HEAD -- . ':!eval' ':!macos' ':!site'`，不打包工作樹；`eval/`（含保留集）不進任何 tarball 或套件。建置不呼叫 repo 的 Makefile、不跑 `cargo test`（測試在 `ci.yml`），只跑 `cargo build --release --locked --offline -p <crate>`。
- **兩段建置**：第一段（可連網）在發行版的官方容器（`packaging/linux/distros.json`，以多架構 index 的 digest 釘住）裝建置相依、裝 rustup 與 toolchain、`cargo vendor`；容器存成本機映像後，第二段（套件建置、檢查、lint）以 `--network=none` 執行。同一個 `/dev/tcp` 探測在第一段必須連上、在第二段必須以連線錯誤失敗，`getent hosts github.com` 在第二段必須失敗。建置相依取當下發行版庫裡的版本，只保證同一趟執行內一致，不另做鏡像。
- **工具鏈**：`rustup-init` 從版本化網址取得，兩個架構的 SHA-256 寫在 `packaging/linux/rustup-init.sha256`；Rust 版本只有一個來源，即 `ci.yml` 的 `toolchain:` 常數（出現不只一個值就失敗）。toolchain 本身的完整性靠 TLS 加 rustup 的 manifest 雜湊，與 `ci.yml` 用的 `dtolnay/rust-toolchain` 同一個信任等級。cargo 相依：vendor 後 `Cargo.lock` 不得改變；每個鎖定的套件都是 crates.io registry 且帶 checksum（沒有 git 相依）；vendor 的來源替換用 `cargo --config`，不改 repo 的 `.cargo/config.toml`。
- **GitHub Actions**：第三方 action 以 commit SHA 釘住；`permissions: contents: read`；不用 `pull_request_target`；`actions/checkout` 用 `persist-credentials: false`；token 只給 runner 上下載模型的那一步，不進任何容器；不用 `actions/cache`／`rust-cache`。
- **版本**：`v*` tag 的建置用 tag 去掉 `v`；其他建置在 `data-abi` 為 1 時用 `0~git<commit 日期 YYYYMMDD>.<7 位 sha>`（排在任何正式版之前），`data-abi` ≥ 2 時用 `<下界 X~>git<commit 日期 YYYYMMDD>.<7 位 sha>`（高於 `X~` 且低於正式版 `X`）。這個字串以建置時的 `BOPOMOLA_VERSION` 編進引擎（沒設時 `0~dev`），`bopomola-engine --version` 印它、component 的 `<version>` 與套件版本都是它。
- **資料**：資料樹只在 x86_64 Debian 12 那一格產一次（`shanjie-eval` 產 `lexicon-core.sjlx`、`predidx-core.sjpi`、`lm/bigram.sjli`），同一格建資料 `.deb`，x86_64 Fedora 45 那一格用同一棵樹建 noarch `.rpm`。詞庫、詞包與授權檔的清單是 `scripts/bundled-data.txt`，模型清單是 `data/models.tsv`（每個檔核對 `data/*.sha256`），macOS App 與 Linux 套件讀同一份。`packaging/linux/data-tree.sha256` 是資料樹每個檔的 SHA-256 與相對路徑（`LC_ALL=C` 排序），整份的雜湊是資料樹的總雜湊：CI 斷言算出的總雜湊等於存的值，且這份清單相對 merge base 改了時 `packaging/linux/data-version`（日期版）也要改（`packaging/linux/data-tree.sh self-test` 測五種情況）。
- **資料 ABI**：`packaging/linux/data-abi` 第一欄是整數 N，任何資料格式或綁定檢查（詞庫標頭與來源雜湊、會意記錄的 bigram 與 kn 雜湊、預測索引綁 bigram 雜湊）改了就加一。資料套件 `Provides: bopomola-data-abi-N`（rpm `bopomola-data-abi = N`），引擎 `Depends: bopomola-data-abi-N`（rpm `Requires: bopomola-data-abi = N`）。N＝1 時資料套件沒有對引擎的 `Breaks`／`Conflicts`；N≥2 時第二欄寫引擎下界 `X~`，資料套件加 `Breaks: bopomola-engine (<< X~)`（rpm `Conflicts: bopomola-engine < X~`）：帶 `~`，讓同一版的 `X~git…` 預發建置也落在下界之上。
- **可重現**：`SOURCE_DATE_EPOCH` 取 commit 時間；`RUSTFLAGS` 加 `--remap-path-prefix=<建置目錄>=/build`；rpm 設固定的 `%_buildhost`、`%use_source_date_epoch_as_buildtime`、`%clamp_mtime_to_source_date_epoch`、單執行緒的 payload 壓縮。雙重重建的位元組比對目前針對引擎套件（x86_64 的 Debian 12 `.deb` 與 Fedora 45 `.rpm` 的 `bopomola-engine`），各建兩次（第二次換建置路徑、umask 077）比對位元組相同；`bopomola-data` 由核對過雜湊的資料樹建一次。ELF 裡不得有 `/home/`、`/__w/`、`/root/.cargo`。
- **debuginfo**：不產生。引擎在連結時就剝除符號表（`.deb` 與 `.rpm` 的建置都設 `CARGO_PROFILE_RELEASE_STRIP=symbols`）：`.rpm` 的 `brp-strip` 只做 `strip -g`，會留下 `.symtab`。`.deb` 另以 `dh_strip --no-automatic-dbgsym` 剝除且不建 `-dbgsym`；`.rpm` 設 `debug_package` 為空，`_build_id_links none`（不放 `/usr/lib/.build-id/`）。
- **套件內容與權限**：每個套件的檔案清單和 `packaging/linux/expected/{deb,rpm}/<套件>.txt` 逐行相同（`bopomola-data` 的資料與授權檔由上面兩份清單產生）；擁有者 root，資料夾與執行檔 0755、其他 0644，沒有 setuid／setgid、連結或世界可寫的項目。ELF 檔的集合等於清單標成 `elf` 的項目（引擎），每一個要有 `GNU_RELRO`、`BIND_NOW`、不可執行的 `GNU_STACK`、`DYN` 加 `PIE` 旗標，沒有 `TEXTREL`、`RPATH`／`RUNPATH`、`.symtab`。
- **維護腳本**：沒有任何 postinst／prerm 或觸發器（`.deb` 的控制檔只有 `control`、`md5sums`，`.rpm` 的 scriptlet 與觸發器為空，兩者都以白名單比對）。component 的 `<engines>` 是靜態清單，不用 `<engines exec=…>`。不在安裝時執行 `ibus write-cache`：安裝測試以發行版預設快取（不加 `--cache=none`）啟動 ibus-daemon，它必須讀到新裝的 component 並打出「測試」；各發行版的 ibus 套件有沒有對 `/usr/share/ibus/component` 的觸發器，安裝測試的記錄行 `TRIGGER ibus:` 照實印出（實測 7 個目標發行版：Debian 12／13 與 Ubuntu 22.04／24.04／26.04 的 `ibus` 沒有對 `/usr/share/ibus/component` 的 dpkg 觸發器，Fedora 44／45 的 `ibus` 有 RPM 檔案觸發器會執行 `/usr/bin/ibus write-cache --system`；兩者都不需要本套件自帶維護腳本）。套件不放 `/etc` 設定，不設 `GTK_IM_MODULE`、不裝 systemd unit、不自我更新；家目錄裡的設定與學習，移除與 purge 都不碰。
- **授權**：資料套件帶 `scripts/bundled-data.txt` 的授權檔（與 App 的 `LICENSES/` 相同，Sparkle 除外）和 `LICENSES/CC-BY-SA-4.0-attribution.txt`，後者由 `scripts/attribution.sh` 從唯一的正本 `scripts/cc-by-sa-4.0-attribution.txt.in` 產生（App 與 Windows 安裝程式讀同一份）。引擎套件帶 `vendored-crates.txt`：連結進引擎的 crate 清單、授權運算式與各 vendored crate 的授權／著作權聲明全文（`packaging/linux/vendored-licenses.sh`）。
- **安裝測試**（每個發行版 × 架構，乾淨的同發行版容器、沒有 repo checkout）：只裝引擎必須被拒；兩個套件裝好後核對檔案清單與權限；之後的執行以一般使用者 `tester` 跑：讀遍 `/usr/share/bopomola` 的每個檔；`--version`、套件版本、component `<version>` 三者相同；`linux/engine/e2e/e2e-installed.sh`（不設 `IBUS_COMPONENT_PATH`、預設快取、`BOPOMOLA_DATA=/nonexistent`、`<exec>` 剛好是安裝的引擎；`ibus_e2e.py --installed` 只開一個 daemon）打出「測試」，引擎在載入時建的個人檔案只在 `tester` 的 `XDG_DATA_HOME` 底下（`bopomola/` 0700、`engine.lock` 0600，擁有者是 `tester`）；拿掉 `bigram.sjlm` 後同一個測試必須失敗；purge 後 `find /usr /etc /var/lib -xdev` 和安裝前相同（只排除套件資料庫 `/var/lib/{dpkg,apt,rpm,dnf}`，以及 Fedora 上它們實際所在的 `/usr/lib/sysimage/rpm` 與 dnf5 的 `/usr/lib/sysimage/libdnf5`）。lint：`lintian --fail-on error` 與 `rpmlint` 沒有 error。
- **給發佈（LINUX-C9b）的約束**：只發佈 `v*` tag 建出的產物，從不發佈 PR 的產物；`SHA256SUMS` 只是清單，完整性由 C9b 的簽章或 attestation 負責。
- **已知限制**：dpkg 解包期間新舊資料檔並存時，載入中的按鍵會直通；若剛啟動的工作程序因綁定檢查不符而載入失敗，工作程序會以結束碼 5 結束，重試上限用盡後的桌面按鍵行為與恢復方式同 §8（解包完成後重新選取輸入來源或重啟即恢復）。

## 10. 設定程式

### 10.1 程式與入口

- `bopomola-settings`：一支 `gtk4-rs`＋`libadwaita` 的程式（gtk4-rs 0.11、libadwaita-rs 0.9，特性只開 `v4_6`、`v1_1`；這兩版的 -sys 套件本身只要求 GTK ≥ 4.0、libadwaita ≥ 1.0、GLib ≥ 2.56），一份建置同時對上 Ubuntu 22.04（GTK 4.6、libadwaita 1.1）、Debian 12（libadwaita 1.2.2）與現行版本。應用程式 ID `dev.bopomola.Settings`；已開著時再啟動只把那個視窗叫到前面。
- **IBus**：component 的引擎描述加 `<setup>/usr/libexec/bopomola/bopomola-settings</setup>`（`linux/engine/data/bopomola.xml.in`）；`ibus-setup` 與 GNOME「設定 → 鍵盤 → 輸入來源」那一列的設定鈕（`ibus-setup-bopomola.desktop`）都執行它。另有一般的應用程式啟動項 `dev.bopomola.Settings.desktop`。兩個 desktop 檔在 `linux/settings/data/`。最後的安裝路徑由打包定（LINUX-C9a2），改時三處一起改（`linux/settings` 的測試核對三處相同）。
- **輸入**：desktop 檔的 `Exec` 是不含空白的絕對路徑、不帶參數、不用 `%` 欄位碼，不設 `DBusActivatable`；程式不解析命令列參數（只把程式名交給 `GApplication`，沒有 `HANDLES_OPEN`），不公開任何 `app.*` 動作，自己的程式碼只讀 `XDG_CONFIG_HOME`、`HOME`（設定檔的位置，§4.1），不讀 gnome-control-center 帶的 `IBUS_ENGINE_NAME`。外部程式一律不執行。
- **不以 root 執行**：`geteuid() == 0` 或 `geteuid() != getuid()` 時印一行固定英文並結束，不讀也不寫；寫入函式本身也同樣拒絕。

### 10.2 分頁

頁面與群組照 macOS 的設定視窗（`macos/Sources/Shanjie/SettingsWindow.swift`），選項文字沿用 macOS 的字串；macOS 寫在主畫面下的說明在這裡放在該列的 ⓘ（點開的說明框），Linux 才有的說明也放在 ⓘ。改了就寫檔，沒有「套用」鈕。

| 頁 | 群組與選項（設定值） |
|---|---|
| 一般 | 鍵盤：按鍵習慣（`KeyScheme`：Mac／微軟注音／新酷音）、鍵盤排列（`Layout`：標準／倚天／雙拼／漢語拼音）、標點排列（`PunctLayout`：「macOS 注音」／「小麥注音」／「新酷音」／「拼音／雙拼」；ⓘ：拼音／雙拼僅於雙拼與漢語拼音生效（微軟注音習慣除外），注音排列下依按鍵習慣自動套用 macOS 注音或新酷音標點）、部分符號使用半形（`HalfPunct`）與「自訂半形符號」的 27 個勾選（`HalfPunctMask`）及「回復預設勾選」；聊天／書面：切換方式（`ProfileMode`；ⓘ：Linux 認不出 App，「依 App 自動」一律用書面設定） |
| 選字 | 選字：即時預測（`Prediction`）、可省略韻母（`Abbreviation`）、中英混打與三個子選項（`English`、`EnglishReversalGuard`、`EnglishKeyOrder`、`EnglishOverwrite`）、單按 Shift 切換中英（`ShiftToggle`；ⓘ：fcitx5 只認右 Shift、GNOME 上中英提示在頂列）、用哪一側的 Shift（`ShiftSide`）、中英文之間自動加空格（`CjkSpacing`）、避免把敏感字詞排在前面（`DemoteSensitive`）、語意校正與強度（`Rerank`、`RerankLevel`）；詞包：五個（`PackAcg`、`PackQuotes`、`PackIt`、`PackBeauty`、`PackMeme`）；模糊輸入：六個勾選（`FuzzyFlags` 的 6 個位元）與變調與口語讀音（`Tone3Sandhi`） |
| 外觀 | 候選窗方向（`CandidateVertical`：橫排／直排） |
| 選字記憶 | 「清除選字記憶…」：這一版顯示為停用，旁邊寫「下一版提供」 |
| 診斷 | 記錄偶發問題的診斷資料（`DiagLog`）；沒有 Linux 的診斷畫面 |
| 關於 | 版本（建置時的 `BOPOMOLA_VERSION`，沒設時寫「開發版」）、模型列表與代號（建置時讀 `data/models.tsv`）；沒有更新檢查（Linux 由套件管理器更新） |

- **停用、寫「下一版提供」的列**（值照樣顯示、照樣保留在檔裡）：即時預測、可省略韻母（IBus 入口的預測列還沒有畫面並強制關閉預測，§4.1；fcitx5 入口已有被動預測列，§7.7）、單按 Shift 切換中英、用哪一側的 Shift、中英文之間自動加空格（IBus 入口還沒有單按 Shift；fcitx5 入口已支援右 Shift，§7.7；中英文之間自動加空格尚未實作；設定程式這一片先維持停用），以及清除選字記憶。
- **macOS 有、這裡沒有的**：醫學與藥品詞、未完成音節顯示原始按鍵（Windows 的設定值沒有這兩個名稱）、個別設定的 App（IBus 入口認不出 App；fcitx5 入口的 App 身分僅用於內建聊天名單，§7.6）、在瀏覽器裡第一個字不顯示預測、候選窗玻璃深淺、不要備份選字記憶、複製診斷紀錄、更新。
- **跟著檔案**：`GFileMonitor` 盯著設定檔，檔案一變（另一個視窗或編輯器寫入）就重讀並更新畫面，兩個視窗同時開時不顯示過期的狀態；從檔案更新畫面時不寫回。寫入失敗時在視窗底部顯示原因（§10.3 的固定句，不含路徑），畫面回到檔案的內容。
- **位元遮罩**（`HalfPunctMask`、`FuzzyFlags`）：點一個勾選時先重讀檔案裡現在的遮罩，只改那一個位元。

### 10.3 寫入設定檔

一份實作（`bopomola-settings-file` 的 `write`），規則：

- **只寫認得的值**：名稱必須是 `windows/proto/src/settings.rs` 的設定值名稱，值在它的範圍內（布林 0–1；`KeyScheme`、`ProfileMode`、`ShiftSide`、`RerankLevel` 0–2；`Layout`、`PunctLayout` 0–3；`HalfPunctMask` ≤ `0x07FFFFFF`；`FuzzyFlags` ≤ 63），否則不寫。
- **資料夾**：有設 `XDG_CONFIG_HOME`（絕對路徑）時只建最後一層 `bopomola`（0700），`XDG_CONFIG_HOME` 不存在就不寫；沒設時從擁有者是有效 uid 的 `$HOME` 目錄描述元往下以 `mkdirat(0700)` 補建 `.config`（使用者自己的 `.config` 是符號連結時照樣跟過去，引擎的讀取也一樣）與 `bopomola`。`bopomola` 以 `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` 開，對描述元 `fstat`：資料夾、擁有者是有效 uid、沒有群組與其他人的寫入位元，不符就不寫（不修權限）。之後的讀取、暫存檔、`renameat`、`fsync` 都對這個描述元做。
- **現有的檔**：以 `openat(O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` 開，經過和引擎讀取相同的檢查。符號連結、不是一般檔（FIFO、socket、資料夾）、別人擁有或連結數不是 1：不寫並提示，不換成一般檔。內容被讀取規則拒用（超過 64 KiB、不是 UTF-8、含 NUL）：以 `renameat` 改名成 `settings.conf.invalid`（只留一份，舊的被蓋掉）再寫一份新的。開頭的 BOM 去掉。
- **保留手寫的行**：用引擎同一個函式（`entry`）判斷每一行對引擎是否有效；改到的名稱，所有有效的同名行都改成新值（保留原本的行尾，CRLF 也是），其他行逐位元組保留；名稱還沒出現就加在最後（原檔最後沒有換行時先補一個）。寫出的結果超過 64 KiB 或有任何一行超過 256 位元組就不寫並提示。結果和原檔相同時不重寫。
- **多個寫入端**：不加鎖、後寫的贏；每次寫入前重讀，只把這次改的名稱套到剛讀到的內容上。
- **寫法**：暫存檔 `.settings.conf.<pid>.<隨機 64 位元>.tmp`（`getentropy`），`O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC`、0600；寫完 `fsync`、`renameat` 蓋過 `settings.conf`、`fsync` 資料夾；`rename` 之後不 `fchmod`；`rename` 之前任何一步失敗就 `unlinkat` 自己建的那個暫存檔名。別人留下的暫存檔不動，也不擋寫入。
- **提示**（固定的中文句，不含路徑）：以 root 執行、值無效、找不到設定資料夾、資料夾不安全、`settings.conf` 不是自己的一般檔、超過大小、寫入失敗。

### 10.4 驗證

- `bopomola-settings-file` 的測試（Linux CI 與 macOS）：資料夾是符號連結、別人擁有、權限 0770 或 0702、`bopomola` 是一般檔時拒寫；`XDG_CONFIG_HOME` 不存在時不建任何東西、相對路徑時改用 `HOME/.config`、`HOME` 別人擁有時拒寫；`settings.conf` 是符號連結（目標不變、連結還是連結）、FIFO、硬連結、資料夾、別人擁有時拒寫；同名重複時全部改掉、CRLF 保留、原檔最後沒有換行、BOM 去掉；結果超過 64 KiB 或有一行超過 256 位元組時拒寫且原檔不變；不合法的檔（NUL、非 UTF-8、過大）被改名成 `.invalid`、只留最後一份；留一個殘檔後仍寫得進去、殘檔不動、沒有留下自己的暫存檔；名稱或值無效時拒寫、什麼都不建；root 與 set-uid 的判斷。「別人擁有」用傳入不同的 uid 模擬（真的別人的資料夾要 root 才建得出來）。
- `linux/settings` 的測試（Linux CI）：每個下拉選單的最後一項正好是寫入端接受的最大值、每個半形勾選的位元都可寫；三個入口（component 的 `<setup>`、兩個 desktop 檔的 `Exec`）是同一個不含空白的絕對路徑、沒有 `%` 欄位碼與 `DBusActivatable`、`ibus-setup-bopomola.desktop` 有 `NoDisplay=true`；模型列表讀得出代號。
- CI：`linux-engine`（ubuntu-24.04）跑上面兩組測試；`linux-settings-old` 在 `ubuntu:22.04` 與 `debian:12` 容器只建置 `linux/settings`（`docs/spec/release-and-ci.md` §2）。
- 實機（M1，GNOME 46）：從「設定 → 鍵盤 → 輸入來源 → 善解 → 設定」開出這支程式；切「按鍵習慣」與「候選窗方向」後 4 秒內在 GNOME 文字編輯器打字就照新設定；「選字記憶」頁的清除鈕是停用狀態。

### 10.5 已知限制

- Ubuntu 22.04、Debian 12 只以容器編譯驗證，還沒有實機驗證（開得起來、畫面完整）。
- 清除學習（引擎在跑時經 socket、不在時離線清除）是下一版。
- fcitx5 的 `Configuration` 頁與「開啟善解設定」入口是下一版。
- 寫入在畫面的主執行緒上做（包含 `fsync`）。
