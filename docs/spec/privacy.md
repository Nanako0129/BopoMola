# 隱私

這份寫的是現在的行為。

輸入法看得到使用者按的每一個鍵與游標前的文字，所以這份把「什麼會被記、什麼會被送出去、什麼絕對不會」逐項寫成可以測的規則。學習檔演算法見 `docs/spec/learning.md`；前文如何影響選字與重排見 `docs/spec/decoder.md` 與 `docs/spec/semantic-rerank.md`；沙盒、簽章與更新機制見 `docs/spec/install-and-update.md`；C ABI 回傳碼見 `docs/spec/c-abi.md`；核心與常駐程序的 `unsafe` 白名單見 `docs/spec/unsafe.md`。

## 1. 範圍與總則

- 輸入法程序（`善解輸入法.app/Contents/MacOS/shanjie`）會碰到的使用者資料只有：組字與候選、游標前的文字、前景 App 的 bundle ID、學習檔、自訂詞檔、偏好設定。
- 目前的程式裡沒有任何雲端功能、帳號、遙測，也不讀剪貼簿、不發 Apple events、不建 XPC 連線、不用鑰匙圈。核心（Rust）沒有網路程式碼。
- 輸入法只啟動一個子程序：使用者開「善解設定…」時的 `善解設定.app`（`docs/spec/macos-shell.md` §9）。它繼承輸入法的沙盒（§2），不寫檔、不寫日誌；剪貼簿只在使用者於試打框或自訂詞的搜尋框自己拷貝、剪下、貼上時使用，診斷紀錄的複製一律由輸入法寫入（§11）。它只經匿名 pipe 收到設定快照（偏好設定值、個別 App 設定的 bundle ID、模型清單、診斷預覽開著時的診斷紀錄全文，以及自訂詞清單開著時的清單，§6.2）；視窗關上程序即結束，資料隨記憶體釋放。
- 唯一的對外連線是更新探測（§8）。
- 殼不需要任何系統隱私權限，只讀兩個不含按鍵字元或輸入內容的系統層級數值：距離上一次滑鼠按下的時間（判斷單按 Shift），以及修飾鍵事件的累計數（診斷紀錄 §11，只在記憶體裡比成「全部、部分、沒有」三值）。
- 診斷紀錄（§11）只在記憶體中保存清理過的 bundle ID 與狀態列舉，不進系統日誌；只有使用者打開全文預覽並按「複製」時，輸入法才將它寫進剪貼簿。
- 組字、候選、前文、送出的文字、路徑、bundle ID 不進任何日誌、錯誤訊息、當機報告（§3、§4）。
- macOS 的 VoiceOver 開著時，選取的候選（編號、候選、標點名稱）會交給系統的輔助使用念出來；VoiceOver 沒開或安全輸入開著時不交，念的內容不記日誌（`docs/spec/macos-shell.md` §8.8）。
- 出貨的 App 沒有逐鍵計時紀錄（量測建置預設關，安全輸入期間一行都不寫，見 `docs/spec/macos-shell.md` §14.4）。
- 寫到磁碟的使用者內容只有學習檔（§6）、自訂詞檔（§6.2）、使用者匯入的雙拼方案檔（§6.1）與偏好設定（§7）；都只在使用者本機，不上傳。
- 輸入法在 App 沙盒裡執行，entitlements 只有四個鍵（§2）。對外不宣稱「沙盒使輸入內容無法外流」（沙盒本身不阻止有網路權限的程序送出資料）；對外只陳述事實：輸入法在 App 沙盒裡執行，更新由另一個不在沙盒裡、只會更新已安裝善解的小程式完成。

## 2. 程序的權限

- 正式版輸入法的 entitlements 恰好四個鍵，建置與簽章時都逐鍵比對（`scripts/check-entitlements.sh` 與 `release.yml` 的 `verify()`）：
  - `com.apple.security.app-sandbox = true`；
  - `com.apple.security.network.client = true`（只為了更新探測）；
  - `com.apple.security.files.user-selected.read-only = true`（只讀「匯入自訂方案…」開啟面板選到的那一個檔；不給寫入、不存 security-scoped bookmark，授權在程序結束時失效）；
  - `com.apple.security.temporary-exception.mach-register.global-name = [<bundle ID>_Connection]`，逐字等於 Info.plist 的 `InputMethodConnectionName`，由 `BUNDLE_ID` 產生。
- 設定程式 `善解設定.app` 的 entitlements 恰好兩個鍵（同樣逐鍵比對）：`com.apple.security.app-sandbox = true` 與 `com.apple.security.inherit = true`，繼承輸入法沙盒，不另加權限。
- Sparkle 的程式碼位置、`善解更新.app` 與安裝程式（`com.nyanako.shanjie.installer`）皆無 entitlements。
- 寫入範圍：只有 container 內的學習資料夾 `~/Library/Application Support/shanjie`、雙拼方案資料夾 `~/Library/Application Support/shanjie-schemes` 與 `UserDefaults.standard`。container 外只唯讀使用者在開啟面板選的那一個雙拼方案檔（§6.1），沒有其他快取、暫存檔或日誌檔。
- 讀取範圍：模型、詞庫與詞包皆只讀 bundle 隨附的 `Resources`（檔案載入與區塊快取機制見 `docs/spec/models.md` §2.2 與 `docs/spec/decoder.md` §3.5），系統標點表只讀 `/System/Library/PrivateFrameworks/CoreChineseEngine.framework`，不讀其他本機檔案。
- 沙盒移轉清單 `container-migration.plist`（`Move = [${ApplicationSupport}/shanjie]`）只放在正式 bundle ID 組建；本機開發預設用 `com.nyanako.inputmethod.shanjie.dev`，不碰正式版資料，`scripts/check-app.sh` 在 `CI` 未設定時拒絕執行正式 ID 組建。

## 3. 日誌

- **白名單**：輸入法的 Swift 程式只能用 `os.Logger`，訊息只能是靜態字串與 C ABI 回傳碼。不得內插任何其他值（keyCode、字元、游標位置、數量、路徑、bundle ID、組字、候選、送出內容都不行）；不得用 `.public`，也不得用 hash 遮罩；不得用 `print`、`NSLog`、`debugPrint`、`dump`。
- 日誌的 `Logger` 只有外殼 `Log.shell`（`shell`）、`main.swift` 的 `ClientExceptionLog`（同樣是 `shell`，只記下面第一項例外）、設定啟動器（`settings`，僅固定字串，`docs/spec/macos-shell.md` §6.1）、更新（`update`）、安裝程式與 `善解更新`；設定程式本身不寫日誌。
- 例外三處：
  - client 呼叫丟出 Objective-C 例外時，輸入法以 `.public` 記函式名稱（編譯期字串）與例外名稱，不讀例外的 `reason`、`userInfo` 與 `description`（`docs/spec/macos-shell.md` §2.4、§6.1）；
  - `善解更新` 的 `exitQuietly` 以 `.public` 記一個編譯期 `StaticString`，不可能帶使用者內容；
  - Sparkle 自身的 `SULog` 會寫路徑、網址與更新錯誤到磁碟，不含任何輸入內容。
- 學習檔與自訂詞讀寫模組（`core/src/learn_store.rs`、`core/src/user_store.rs`）不記日誌：路徑與紀錄只以資料形式離開模組。
- 當機報告：`fatalError`、`precondition` 不得內插任何值；禁用 `try!`；裝著輸入文字的型別不得實作 `Error`、`CustomStringConvertible` 或 `CustomDebugStringConvertible`。

## 4. 核心的錯誤與 panic

- C ABI 的每個匯出函式都包 `catch_unwind` 並安裝靜音 panic hook（`core/src/ffi.rs`）；panic 轉為回傳碼 4（`SHANJIE_ERR_INTERNAL`），不印 payload。
- `panic = "abort"` 時編譯失敗（`compile_error!`），確保靜音 unwind 機制有效。
- 核心的所有 `Err` 與 panic 訊息只帶錯誤種類與長度，不含輸入讀音、文字或呼叫端路徑；送出後的學習紀錄處理另有獨立 `catch_unwind`，失敗不影響已送出的文字。
- `unsafe` 僅限 `docs/spec/unsafe.md` 列出的白名單位置；唯讀檔案映射與權重緩衝只放隨附的靜態模型權重，不放使用者文字、激發值或 logits。

## 5. 隱私閘門（privacyGate）與前文

### 5.1 閘門

- 下列任一情形，學習停止、不讀前文（Windows 與 Linux 的對應閘門見 `docs/spec/windows-tip.md` §3.12、§5.5 與 `docs/spec/linux.md`）：
  - 安全輸入開著（`IsSecureEventInputEnabled()`；密碼欄、終端機 Secure Keyboard Entry）；
  - 前景 App 在學習拒絕清單內（密碼管理器：`com.1password.1password`、`com.agilebits.onepassword7`、`com.bitwarden.desktop`、`org.keepassxc.keepassxc`、`com.apple.Passwords`、`com.apple.keychainaccess`）；
  - 讀不到 bundle ID（空值也算，判斷不了就擋）。
- 拒絕清單只在殼裡查表，不傳給核心、不記日誌、不存檔，不受使用者「這個 App 用聊天設定」影響。
- 閘門在每次可能學習的核心呼叫前取樣並傳給核心（新引擎預設停用；取樣時機見 `docs/spec/macos-shell.md` §2.2）。選單在閘門生效時只顯示固定字串「學習已暫停（安全輸入）」或「學習已暫停（此 App）」，不含 App 名稱。
- 英數直通（Command、Control、Caps Lock 組合鍵與英數模式按鍵）不暫存也不學，密碼與 `sudo` 不進核心狀態；中文模式下 Option／Option+Shift 全形符號（`docs/spec/keys-and-composition.md` 規則 1o）進組字區但屬標點單位，不學。
- 終端機類 App 學習照常開，但只學候選窗改選、預測列選取、圈選加入與逐字改選處附近的連續漢字（§6）。

### 5.2 前文與組字狀態的保存與清除

- **讀取時機與範圍**：殼只在組字開始時讀一次游標前文字，只留記憶體，不寫檔、不寫偏好、不記日誌、不經 C ABI 回傳；閘門生效、無插入點或組字區已有 marked text 時不讀。
  - 一般 App：取同一行（最後一個換行或 NUL 之後）結尾最多 64 個 grapheme（向 App 最多要 256 個 UTF-16 單位，截斷時先去掉開頭可能切半的 grapheme）。
  - 終端機類 App（`com.apple.Terminal`、`com.googlecode.iterm2`、`dev.warp.Warp-Stable`、`net.kovidgoyal.kitty`、`com.github.wez.wezterm`、`org.alacritty`、`co.zeit.hyper`、`com.mitchellh.ghostty`、`com.stablyai.orca`）：只傳結尾 ≤ 2 個漢字，避免讀入同一行的指令與輸出（內建終端機面板的編輯器共用同一 bundle ID，屬已知限制）。
- **核心在記憶體保存的三項前文資料**：
  - `left`：結尾 ≤ 2 個漢字；
  - `left_full`：會意模型宣告的前文長度 L 個字元，或無模型／模型未宣告 L 時結尾 2–32 個 ASCII 字母加一個空白；
  - 前文重現集合（`docs/spec/decoder.md` §4.6）：前文最後 64 字元內的相鄰雙漢字對（至多 63 對，連同 0–64 的長度計數）。因可拼回漢字片段，照原文等級保護；英數與標點不進集合（密碼、網址、指令不收）。三項皆只在引擎私有記憶體，每次設前文覆寫重建，不經 C ABI 回傳、不寫檔、不寫日誌、不進共用 `ShanjieShared`；重排工作只帶最後 L 字元與由集合算出的數值加分／索引，不帶集合本身（`docs/spec/semantic-rerank.md` §5.2）。
- **前文清除**：送出、Esc、重置、換成另一種鍵盤排列、會重設引擎的回傳碼 4（例外見 `docs/spec/c-abi.md` §4.3）、自動送出、直通，以及組字區一變空（如 Backspace 刪到空、未完成符號按 Esc；例外是殼剛為下一鍵設好的前文，以及空組字區上開著候選窗時於下一鍵進來才清）時，立即一併清掉前文與會意預測列留著的前綴快取；前文被設為空時（`set_left_context("")`，例如密碼欄）與引擎釋放時也一併忘掉該前綴快取（`PredCache` 已寫入的 token 格、K／V 與殘差列填 0，規劃在舊世代的預測列工作不打分亦不寫回快取；換會意模型清 `left_full` 並同步清除舊模型的預測列前綴快取與重排字首樹）。不重讀前文的空組字起點（如 Ctrl+\）若上一鍵後未重設前文，核心也先清掉舊前文。
- **重排字首樹**：非 Apple 平台的 `Arc<TinyLm>` 在重排緩衝區 `scratch` 內跨鍵保留 `RerankTree`（`docs/spec/semantic-rerank.md` §2.4）。前文與候選的 token ID、每層 K／V、最後一層的輸出列、查過的下一個 token 與對數機率都照原文等級保護。節點釋放前整批填 0，下一個 token 的清單擴容時也先清零舊副本。
  - 引擎清前文、設空前文、換模型或釋放時，`forget_pred_prefix` 也讓字首樹的世代往前移，正在使用的緩衝區在歸還前不寫回已過期的列並於歸還時清除。舊世代的重排工作仍能執行，但推論時直接以工作的規劃世代判定過期而不寫回共用緩衝區（每次執行結束仍由 `RerankPending::ran` 再清一次樹）。計算中途 panic 時直接釋放正在修改的樹。
- **組字結束清除**：組字結束後，引擎丟掉這段組字的文字，包括注音、選過的字、英文、數字與解碼的中間結果。例外是選字記憶與自訂詞（§6）、剛刪除還沒寫回檔案的詞，以及還在跑的背景工作，它們用完就釋放。實作細節與已知的少量殘留寫在 `Engine::drop_leftovers` 的註解。
- **組字開著閒置與常駐程序暫留**：
  - 組字開著走開滿 60 秒（Windows 與 Linux 最晚約 90 秒）時呼叫 `shanjie_engine_trim_memory`，忘掉預測列前綴快取、重排字首樹與各段的語意分數（`docs/spec/semantic-rerank.md` §6.3），並釋放會意推論工作緩衝區；組字本身、前文與解碼快取留到組字結束。
  - Windows 與 Linux 常駐程序在打字中改設定而送出組字的文字、當下無按鍵等待回應時，該段文字暫留常駐程序記憶體（`Shared::held_commit`），於下次回應交給 App，或於換輸入框、斷線、換引擎時丟掉，交出或丟掉後皆填 0。
- **本機行程記憶體邊界**：一般字串與背景工作複本釋放時不另清零；會意推論緩衝區（`scratch`、`pred_scratch`）的中間 `f32` 值留至下次覆寫或 `trim_memory()`／模型釋放回收；共用的 `BlockCache` 與 `WeightScratchSlot` 只放隨附的靜態唯讀模型與索引位元組，絕不放任何使用者資料（緩衝區機制見 `docs/spec/semantic-rerank.md` §2.4 與 `docs/spec/decoder.md` §3.5）。從 `packs-default.sjpk` 讀出來的詞是釋放時不清零的一般字串複本，跟著持有它的組字狀態一起丟掉；組字結束後不留在 heap（`core/tests/ended_composition.rs` 以只在這個檔裡的詞檢查）。

## 6. 學習檔

- 位置與權限：`~/Library/Application Support/shanjie/learning.tsv`（Windows／Linux 路徑與單一執行個體鎖見 `docs/spec/learning.md` §10.1）；資料夾權限 `0700`、檔案（含 `.tmp`、`.corrupt`、`.prev`）權限 `0600`，檢查本人擁有、拒絕符號連結、上限 16 MB（原子寫入與損壞隔離細節見 `docs/spec/learning.md` §10）。
- 記錄內容：只有前文鍵（≤ 2 個漢字、句首 `^>` 加後續音節讀音、新詞 `#` 或空字串）、讀音、詞、權重、日期。
  - 只有在候選窗改選、從預測列選取，或圈選加入自訂詞（`docs/spec/keys-and-composition.md` §4.1.7）才學；沒有這些的送出不新增任何字（僅更新既有新詞權重與日期）。
  - 逐字改選學到的新詞為含改選字的 2–4 個連續漢字，因此單次改選寫入檔案的漢字最多為改選處附近連續 6 字（新詞 ≤ 4 字＋前文鍵 ≤ 2 字）；沒被選過、也沒圈選加入過的句子與長前文（`left_full`、漢字對集合）絕不落地。
- **清除與上一代**：選單或設定「清除選字記憶…」經確認後清空記憶體並刪除 `learning.tsv`、`.tmp`、`.corrupt`、`.prev` 四檔（保留資料夾與備份排除旗標；失敗明確提示，並提醒已進 Time Machine 或快照的副本不受影響）。大量紀錄衰減時留存的一份 `learning.tsv.prev` 權限同主檔，忘記單詞或清除時一併移除（`docs/spec/learning.md` §9、§10.3）。
- **備份與加密**：預設允許 Time Machine 備份，可在選單勾選「不要備份選字記憶與自訂詞」（於資料夾設 `isExcludedFromBackup`）；磁碟加密依賴系統 FileVault。

### 6.1 雙拼方案檔

- 來源與存放：使用者於「匯入自訂方案…」開啟面板選取單一一般檔（1–65,536 位元組），驗證通過後原樣存為 `~/Library/Application Support/shanjie-schemes/shuangpin-custom.scheme`（與學習資料夾分開，權限 `0700`／`0600`、拒絕符號連結；讀寫系統呼叫與回退細節見 `docs/spec/macos-shell.md` §9.3）。「不要備份選字記憶與自訂詞」與「清除選字記憶…」都不碰它。
- 不留路徑：原始檔案路徑不進核心、不存偏好設定、不記日誌。偏好設定只存 `shuangpinScheme`（`microsoft`／`gb`／`custom`）與清理後的純檔名 `shuangpinCustomName`（去路徑、去控制與不可見格式字元、最多 64 個純量值）；「恢復預設」刪除方案檔與兩個偏好鍵。
- 錯誤訊息：日誌只記固定字串與回傳碼（§3）；設定視窗只顯示固定中文錯誤句子，不含檔名、路徑、大小或系統錯誤。

### 6.2 自訂詞檔

- 位置與權限：與學習檔同資料夾下的 `userwords.tsv`（含 `.tmp`、`.corrupt`），權限 `0600`、擁有者與不跟隨符號連結檢查同學習檔（`docs/spec/user-words.md` §2）。
- 內容最小化：只存讀音與詞，不存前文、日期、次數或 App。
- 閘門與隔離：隱私閘門（§5.1）生效時拒絕加詞且回傳一致結果（不透露清單內容）；「不使用學到的內容」時不讀此檔。「清除選字記憶」與「清除自訂詞」互不影響；刪除自訂詞會一併忘記學習檔裡的該詞（學習檔前文鍵欄可能仍留有最多兩個字）。
- 不外流：詞、讀音、清單與筆數不進任何日誌、錯誤訊息或診斷紀錄；C ABI 交給殼的清單釋放時先清零。
- 加詞的入口只有一個：在組字區圈選後按 Enter（`docs/spec/keys-and-composition.md` §4.1.7）。Windows 的微軟注音按鍵習慣預設打開，macOS 與 Linux 預設關。圈選本身不寫任何東西；日誌與診斷紀錄不記圈選的次數、範圍、結果與那個詞。圈選中與加完後的提示是固定的句子，不含那個詞。
  - 走同一個閘門（§5.1）：生效時按 Enter 不加、不寫檔。
  - macOS 安全輸入開著時，提示都不顯示。Windows 的密碼欄與認不出是不是密碼欄的欄位也不顯示（`docs/spec/windows-tip.md` §3.15）。
  - Linux 標了 `PRIVATE`（fcitx5 是 `Sensitive`）的欄位可以圈選，但不能加入，提示是「這裡不能加入自訂詞」；密碼欄的鍵不進核心，沒有圈選也沒有提示。IBus 入口認不出 App，密碼管理器裡沒有標記的欄位照樣能加入；fcitx5 入口把名單上的密碼管理器整個當密碼欄（`docs/spec/linux.md` §3.1、§8）。
- 給設定程式的清單（`docs/spec/user-words.md` §6）：只在對方要的時候給，一次一頁；移除時對方只送清單的版本與位置，不送詞。設定程式只在清單開著時留著它，不寫進設定、日誌或診斷紀錄。
  - macOS 只給輸入法自己啟動的設定程式，經匿名 pipe。清單關掉後釋放，但 JSON 緩衝、Swift 字串與畫面元件裡的文字不補零。macOS 沒有把程式排除在當機報告之外的設定，當機報告會不會帶到清單的文字沒有驗過。
  - Windows 只給安裝資料夾裡、一般權限執行的設定程式，條件和診斷紀錄相同；其他程式、沙盒裡的、提升權限的都直接斷線。設定程式開視窗前先請 Windows 把自己排除在當機報告之外，做不到就不要清單，只顯示數量。清單用完補零後釋放；畫面元件（WinUI）自己留的字串不補零。
  - Linux 只給同一個帳號、不在沙盒裡、和引擎看得到同樣檔案（同一個掛載命名空間）的程式。這樣的程式本來就能直接讀這個檔；Linux 認不出它是不是設定程式。收到的位元組與設定程式自己的清單用完補零，GTK 元件裡的文字不補。它開視窗前讓系統不要替自己留核心檔（`docs/spec/linux.md` §10.1）。
  - Windows 與 Linux 的輸入法這一邊，那一頁、訊息與寫出的位元組用過就清零。
- **批次匯入與單筆設定頁新增（`shanjie_engine_user_words_import`）**：隱私閘門為 fail-closed——當 `(!composition_empty() && (!learning || paused)) || !learning_read` 時，`dry_run = 1` 與 `dry_run = 0` 皆一律回 `SHANJIE_NO_CHANGE (5)` 且不觸碰 `UserWords`。`dry_run = 1` 零磁碟 I/O（要求 `unavailable().is_none()`）；錯誤回傳僅含純數值 `(line_no, reason_code)`（最多 64 筆），絕不含原始輸入文字；暫存解析清單與錯誤路徑皆清零；回 4 不重設組字。
- **同音候選排名檢視（`shanjie_engine_inspect_reading`）**：唯讀（`*const ShanjieEngine`），不改動 `left`、`left_full`、`RecurGrams`、`PredCache`、`Learner`、`UserWords` 或組字狀態；`learning_read == false` 時對讀音解析與候選組裝全面短路 `UserWords` 與 `Learner`；僅輸出 `SHANJIE_CTX_*` 列舉（`0..=4`），絕不輸出原始 `Record::context`；排除 `EN_PREFIX`、`UserWords::suspended` 與低於 `PRUNE_FLOOR` 之紀錄；字串集中於單一扁平緩衝區並在 `shanjie_inspect_free` 時以 `wipe_text` 清零。

### 6.3 保留照打寫法的英文字

- 內容：使用者自己列的英文字（`docs/spec/english-mixed.md` §4.9），每個最多 32 個英文字母、最多 500 個。可能含公司、產品或人名，照自訂詞的等級保護。核心不寫檔。macOS 存在輸入法自己的偏好設定（下面）；Windows 與 Linux 的設定與存檔還沒接，目前不存。
- 核心只在引擎自己的記憶體留一份：不進 `ShanjieShared`、重排與預測列工作、學習檔與任何輸出。型別不實作 `Debug`；錯誤只有種類，不帶內容、行號或長度。
- 換掉清單、讀到一半發現不合格、釋放引擎時，每個字的整塊記憶體先填 0 再釋放（`core/tests/keep_lower_freed.rs` 在釋放的當下檢查每一塊）。解析與產生檔案內容的函式交出去的字與位元組由呼叫端用 `wipe_words`、`wipe_bytes` 清零。
- 「不使用學到的內容」（`set_learning_read(0)`）與隱私閘門（§5.1）不影響它：它是打字偏好，不是學到的東西，而且只會讓核心少換一種寫法，不會讓清單裡的字出現在畫面上。
- **macOS**：
  - 位置：輸入法自己的 `UserDefaults.standard`，鍵 `englishKeepLower`（字串陣列；清單空了就刪鍵）與 `englishOfficialCase`（總開關，不含任何字）。只存小寫的字，不存時間、次數或 App。
  - 備份：和 `appProfiles`（§7）一樣是偏好設定，會進 Time Machine；「不要備份選字記憶與自訂詞」只管學習資料夾，不管它。「清除選字記憶…」與「清除自訂詞」也不碰它，要用設定裡的「全部清除」；已經進備份或快照的副本不受影響。
  - 傳給設定程式：只給輸入法自己啟動的那一個，經匿名 pipe。清單在每一份快照裡，所以設定視窗開著時設定程式都留著它，不只在清單展開時；設定程式不寫檔。增減一次只送一個字。
  - 記憶體：交給核心的位元組用完以 `memset_s` 清零。輸入法與設定程式裡的 Swift 字串、JSON 緩衝、偏好設定系統自己的快取和畫面元件裡的文字不補零（同 §6.2），當機報告會不會帶到這些文字沒有驗過。
  - 不進任何日誌、錯誤訊息與診斷紀錄：呼叫核心失敗時只記函式名稱與碼；畫面上的提示是固定的句子。

## 7. 偏好設定中的 App 識別

- 前景 App 的 bundle ID 預設不存檔、不傳給核心、不記日誌（診斷紀錄 §11 只在記憶體留清理過的 bundle ID，可關）。
- 唯一寫入偏好設定的例外：使用者主動對某 App 切換「聊天／書面」且與內建自動判斷不同時，該 bundle ID 與 `chat`／`formal` 存入輸入法自己的 `UserDefaults`（鍵 `appProfiles`；改回與內建相同時移除，空字典時刪鍵）。
- 自動判斷只把結果列舉傳給核心，不傳 bundle ID；設定頁「個別設定的 App」只用 `NSWorkspace` 在視窗內顯示名稱與圖示。

## 8. 連網與更新

- 輸入法程序唯一的網路連線是 Sparkle 更新探測（機制見 `docs/spec/install-and-update.md`）：「自動檢查更新」開著時背景依設定的檢查頻率探測（預設每天一次，可於設定調整為每小時至每月一次），只取版本資訊、不送任何使用者內容，`SUEnableSystemProfiling = false`，`SUFeedURL` 釘死於 Info.plist 並要求簽章（`SURequireSignedFeed`），更新只在使用者按下後才安裝；本機開發組建不啟動更新服務。
- 更新連線使用 Sparkle 預設 session（非 ephemeral）；檢查失敗只記靜態字串，不記版本、網址或錯誤內容。
- 沒有逐鍵或逐句連線，也沒有雲端功能。若將來加入任何會送出使用者內容的功能，必須滿足：預設關、開啟前顯示送出範例與服務商現行資料保留條款、只在使用者明確觸發時送出（不逐鍵送）、只接受本機候選索引回傳（不接受自由文字）、金鑰存鑰匙圈且不進網址與日誌、硬逾時 2 秒失敗退回本機、終端機與密碼管理器預設不送，並重新通過安全審查。

## 9. 模型與資料的來源與驗證

- 輸入法不在執行時下載任何模型：模型、詞庫與詞包皆隨安裝包打包，路徑固定不可設定。
- 會意小模型只能在 n-gram 前 8 名候選之間重排，以及重排預測列未學過的候選（`docs/spec/prediction.md` §3.3），不能生成任意文字。
- 所有隨附模型檔的 SHA-256 皆進版控（`data/*.sha256` 與 `data/models.tsv`），於下載、建置與打包檢查時逐一核對（`docs/spec/release-and-ci.md`、`docs/spec/models.md`）。

## 10. 驗證

- **日誌零外流**：`macos/Tests/ShanjieKitTests/LogTests.swift`（`testShellLogsNothingButStaticTextAndCodes`）以 `/usr/bin/log stream --level debug --style ndjson` 與 stdout／stderr 同步擷取，重播帶標記的組字、64 字前文、bundle ID、雙拼匯入路徑、保留小寫清單的字與各錯誤路徑，斷言無任何標記與 `<private>`，且正向對照看得到固定錯誤字串。
- **前文與組字結束清除**：`core/tests/engine_recur.rs`、`core/tests/engine_pool_recur.rs`（字對集合只收雙漢字、至多 63 對、各清除點與回傳碼 4 後完整歸零且不跨引擎共用）；`core/tests/ended_composition.rs` 與 `a_reset_takes_every_field`（組字結束後逐欄清除與堆積掃描）；`core/src/tinylm.rs` 單元測試（清前文、設空前文、引擎與快取釋放時 `PredCache` 填 0 忘卻）。
- **核心靜音與零路徑外流**：`core/src/ffi.rs` 靜音 panic hook 測試（含預設 hook 正向對照）與子行程測試（含 `truncated_block_file_r2_returns_internal_without_leak`）、`core/tests/mmap_rss.rs`（外部截斷 `tinylm.sjtl` 回碼 4 且不送出結果、stderr 為空不含路徑或內容）。
- **共用 handle 的欄位與推論緩衝區**：`core/src/engine.rs` 的 `shared_holds_only_models_tables_and_the_data_folder` 逐欄列出 `ShanjieShared` 型別（`docs/spec/c-abi.md` §5.4），新增任何欄位都會編譯失敗並強制重審。共用模型的推論緩衝區可暫留 §5.2 所列的資料。`core/src/tinylm/rerank_tree.rs` 測試節點清零、清前文、舊工作重跑與記憶體回收。
- **學習檔與自訂詞邊界**：`core/tests/engine_newword.rs`（`r2_marker_characters_on_disk*`，斷言未改選文字、英文前文與 64 字前文中未送出的漢字均不落地）、`core/tests/learn_store.rs`（失敗不印紀錄內容）、`core/tests/engine_learn.rs`（`learning_panic_keeps_the_commit`）、`core/tests/engine_user_words.rs` 與 `core/src/ffi.rs`（閘門阻擋與清單釋放清零）。
- **閘門、更新與沙盒權限**：`LearningTests.swift`、`UpdatesTests.swift`、`UpdateHostTests.swift`，以及 CI `shell` job 的 `scripts/test-sandbox-mutations.sh` 與 `scripts/check-app.sh`。
- **實機人工檢查與已知限制**：Safari 密碼欄、Terminal Secure Keyboard Entry、`sudo` 三處安全輸入與活動監視器「沙盒：是」。已知限制：裝在 `~/Library/Input Methods` 時，安全輸入期間系統會將第三方輸入法選單反灰，無法點開看到「學習已暫停（安全輸入）」列。

## 11. 診斷紀錄

完整事件格式與狀態機見 `docs/spec/macos-shell.md` §13。隱私邊界如下：
- **欄位限制**：只有固定列舉、布林、相對秒數與清理過的 bundle ID（1–255 個 `[A-Za-z0-9._-]`，其餘記 `?`）；絕不記打過的字、組字、候選、前文、按鍵字元、鍵碼或修飾鍵次數，也不新增任何 IMK 客戶端讀取。
- **只在記憶體**：Shift 最多 200 筆、其他事件最多 800 筆，不寫檔、不進 `Logger`／`print`，程序結束即消失；開關關閉或重新開啟時立即清空。
- **安全輸入保護**：安全輸入期間不記 `shift` 事件（避免透露密碼中按 Shift 的次數與左右側；單按切換仍留一筆 `toggle`），且區間內任一觀察點看到安全輸入就不記該段 `flags`（`all`／`some`／`none` 三值）。已知殘留風險：若整段安全輸入期間輸入法未收到任何事件也無啟用／停用切換，該段修飾鍵活動仍可能被比成三值之一（不含次數）。
- **不自動外送**：只有使用者打開全文預覽（不可局部選取）並按「複製」時，才由輸入法以 `.currentHostOnly` 與 `org.nspasteboard.TransientType` 寫入本機剪貼簿（不經通用剪貼板同步，並提示剪貼簿管理工具略過歷史）。驗證見 `DiagLogTests` 與 `LogTests`（`docs/spec/macos-shell.md` §13.4）。
