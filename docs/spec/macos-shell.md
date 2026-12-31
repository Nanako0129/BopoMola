# macOS 外殼（Swift 輸入法本體）

這份寫的是現在的行為。

範圍：Swift 寫的輸入法本體（`macos/`）把 macOS 的按鍵事件交給 Rust 核心、把核心的輸出畫到 App 上的部分，包括輸入法 bundle 的組成、組字擁有者、輸入選單、自建的玻璃候選窗（橫排、展開網格、直排）、設定視窗、關於頁的模型列表、App 圖示與選單列圖示。按鍵規則本身在核心，見 `docs/spec/keys-and-composition.md`；C ABI 見 `docs/spec/c-abi.md`；安裝程式、更新與註冊見 `docs/spec/install-and-update.md`；建置、簽章與發佈見 `docs/spec/release-and-ci.md`。

## 1. 程式結構與 bundle

### 1.1 SwiftPM 目標

Swift 程式放在 `macos/`（`Package.swift`，swift-tools 6.0，平台 macOS 14.0）。

| 目標 | 種類 | 內容 |
|---|---|---|
| `CShanjie` | systemLibrary | 只有 module map，直接引用 `core/include/shanjie.h`（不複製，免得和 `core/` 分岔） |
| `ShanjieSettingsKit` | library | 不連核心的共用部分：設定值的列舉、選單與更新的文字、候選格子與玻璃、範例候選列、設定視窗的 view model（`SettingsModel`、`UserWordsModel`、`InspectModel`）、主鍵區的鍵碼表（`KeyCaps`，`KeyMap` 也用它）與直接打注音（`BopomofoInput`），以及協定（`SettingsProtocol.swift`，§9.4）。輸入法與設定程式都連它；`ShanjieKit` 以 `@_exported import` 轉出，原本的型別名稱不變 |
| `ShanjieKit` | library | 按鍵翻譯、輸出套用、組字擁有者、設定判斷、候選資料、候選窗的純函式與格子、設定視窗的輸入法端（`SettingsHost`、`SettingsPipe`、`UserWordsImporter`）、自測。透過 `TextClient`、`CandidatePanel` 等協定和 IMK、AppKit 視窗隔開；測試一律經由真正的 C 核心，不注入假引擎 |
| `ShanjieSettings` | executable | 設定程式，打包成 `Contents/Helpers/善解設定.app`（§9.1）：設定視窗的 SwiftUI 畫面與它的 `NSPanel`，只依賴 `ShanjieSettingsKit`（不連核心、不連 Sparkle）。Swift 5 語言模式 |
| `Shanjie` | executable | `IMKInputController` 子類別、`main.swift`、`NSPanel` 候選窗、設定程式的啟動器（`SettingsLauncher`）、UserDefaults 版的各個 store、Sparkle 的接線；不載入 SwiftUI（英文預設值說明窗也是 AppKit）。Swift 5 語言模式（IMK 標頭沒有 actor 標註，`IMKInputController` 的 override 不能是 main actor isolated，每個回呼用 `MainActor.assumeIsolated` 在執行期檢查主執行緒） |
| `ShanjieObjC` | library（Objective-C） | `ClientAdapter` 對 IMK controller 與 client 的呼叫，各自包在 `@try` 裡（§2.4）。會帶進 InputMethodKit，所以只有 `Shanjie` 與測試連它，`ShanjieKit`、設定程式、安裝程式、啟用小指令與更新程式都不連 |
| `ShanjieInstall` | library | 輸入來源的註冊（連結 Carbon），給 `shanjie install` 與安裝程式共用；`ShanjieKit` 不碰 TIS |
| `ShanjieEnable` | executable | 啟用小指令，打包成 `Contents/Helpers/善解輸入法`，只依賴 `ShanjieInstall`（`docs/spec/install-and-update.md` §6.3） |
| `ShanjieInstaller`、`UpdateHost`、`ShanjieUpdater` | executable／library | 安裝程式與獨立更新程式，見 `docs/spec/install-and-update.md` |
| `ShanjieKitTests`、`ShanjieInstallTests`、`UpdateHostTests`、`ShanjieObjCTests` | test | XCTest。`ShanjieObjCFixtures`（`Tests/` 底下的 Objective-C library）是會丟例外的假 client，只給 `ShanjieObjCTests` 用 |

- 連結核心：`Package.swift` 以 `#filePath` 算出 repo 根目錄，把 `target/release/libcore.a` 的完整路徑交給連結器，不用 `-lcore` 加搜尋路徑，所以搜尋路徑上別的 `libcore` 不可能被誤連。另連結 Accelerate（核心的小模型宣告了它的符號，Rust 的 `#[link(kind = "framework")]` 不會跟著靜態庫走）。
- `ShanjieKit` 與測試用 Swift 6 嚴格模式，型別標 `@MainActor`；引擎 handle 的呼叫都在主執行緒。例外只有詞包切換的背景建置（§2.1）：建置佇列上呼叫 `shanjie_engine_new_shared`、`shanjie_shared_free`，從檔案建的那一串（`shanjie_engine_new`（遮罩 0）、`new_packs`、`load_lm`、`load_tinylm`、`load_colloquial`），退讓探測引擎與 `load_lm` 失敗後要重建的那個引擎（§2.1）的 `shanjie_engine_free`，以及建置器佇列釋放用不到的引擎（`PackBuilder.dispose`，§2.1）的 `shanjie_engine_free`；建好要用的引擎整個交回主執行緒，之後只有主執行緒碰它（`docs/spec/c-abi.md` §5.2、§5.4）。
- 唯一的外部相依是 Sparkle，釘死 2.11.1，`Package.resolved` 進版控，建置一律 `--force-resolved-versions`。Sparkle 只連進 `Shanjie` 與 `ShanjieUpdater`，`ShanjieKit` 與測試不碰它（更新的判斷放在 `ShanjieKit/Updates.swift`）。
- 本機 `make` 的過期防護：`target/release/libcore.a` 比 Swift 執行檔新就刪執行檔強迫重連；`core/include/shanjie.h` 比較新就刪 module cache 與匯入它的目標的產物（SwiftPM 不追蹤這兩樣）。

### 1.2 輸入法 bundle 的內容與 Info.plist

`scripts/build-app.sh` 組出 `<資料夾>.app`（資料夾與名稱見 §1.3），內容：

- `Contents/MacOS/shanjie`：執行檔。
- `Contents/Resources/`：詞庫與資料檔（`bopomola-data.txt`、`overlay-add.tsv`、`sandhi-add.tsv`、`names-add.tsv`、`lexicon-core.sjlx`、`predidx-core.sjpi`、`packs-default.sjpk`、`load-derived.sjld`、`demote.tsv`、`variant-order.tsv`、`std-exempt.tsv`、`rerank-protect.tsv`、`word-boost.tsv`、`digits.tsv`、`mixed-words.tsv`、`english.tsv`，見 `docs/spec/lexicon-and-packs.md`、`docs/spec/english-mixed.md` §16.5；`lexicon-core.sjlx` 是建 App 時從複製進來的四份文字與 `variant-order.tsv` 預編譯的主詞庫，輸入法以載入期暫時映射驗證後解除映射並改由 `BlockFile`＋`BlockCache` 隨需讀取，`scripts/check-app.sh` 從 repo 的文字重建一次逐位元組比對，見 `docs/spec/lexicon-binary.md` §7；`predidx-core.sjpi` 是那份主詞庫的預測索引，建 App 時從複本的 `.sjlx`、出貨的 `bigram.sjlm` 與它旁邊的 `kn.sjkn`、`classes.sjc` 建，輸入法以載入期暫時映射驗證後解除映射並改由 `BlockFile`＋`BlockCache` 隨需讀取，`scripts/check-app.sh` 同樣重建比對，見 `docs/spec/prediction-index-binary.md` §5；`packs-default.sjpk` 是預設四包的詞包層，從這兩個檔、`packs/` 與模型建，`scripts/check-app.sh` 重建比對，再用 `shanjie-eval packimg check` 確認引擎會用它，見 `docs/spec/pack-layer-binary.md`；`load-derived.sjld` 是讀音表與加分表檢查的預編譯檔，`scripts/build-app.sh` 建好就用 `shanjie-eval loadderived check --exact` 檢查，`scripts/check-app.sh` 重建比對並再檢查一次，見 `docs/spec/load-derived-binary.md`；`digits.tsv` 要在建 `lexicon-core.sjlx` 之前複製進來，因為第 2 版的 `.sjlx` 帶著數字表，見 `docs/spec/lexicon-binary.md` §7）、`packs/`（詞包）、`data/models.tsv` 列的每個模型檔加 `models.tsv`（見 `docs/spec/models.md`，§10）、通語的索引檔 `bigram.sjli`（建 App 時從複製進來的 `bigram.sjlm` 建，放在它旁邊，輸入法以載入期暫時映射逐筆驗證後解除映射並改由 `BlockFile`＋`BlockCache` 隨需讀取；不是模型、不在 `models.tsv`；`scripts/check-app.sh` 要求它存在並從 repo 的模型重建一次逐位元組比對，署名檔列出它，見 `docs/spec/models.md` §2.4）、`shanjie.tiff`（選單列圖示）、`Assets.car` 與 `AppIcon.icns`（App 圖示）、`zh-Hant.lproj` 與 `en.lproj` 的 `InfoPlist.strings`、`LICENSES/`。只有出貨的 bundle ID 另帶 `container-migration.plist`。
- `Contents/Frameworks/Updater/Sparkle.framework`（沒有 XPC 服務）與 `Contents/Helpers/善解更新.app`，見 `docs/spec/install-and-update.md`。
- `Contents/Helpers/善解設定.app`：設定程式（§9.1），自己的簽章只帶 `com.apple.security.app-sandbox` 與 `com.apple.security.inherit` 兩個 entitlements；兩份 Info.plist 都帶同一個 `ShanjieBuildID`（§9.4）。
- 輸入法本體的簽章帶四個 entitlements：App 沙盒、網路用戶端、使用者選取檔案的唯讀存取（雙拼的「匯入自訂方案…」與自訂詞的「匯入…」）、以 `<bundle ID>_Connection` 為名的 mach-register 例外；沒有 `get-task-allow` 與 `disable-library-validation`。細節與檢查見 `docs/spec/install-and-update.md`、`docs/spec/release-and-ci.md`。

`Info.plist`（由腳本產生）的鍵：

| 鍵 | 值 |
|---|---|
| `CFBundleIdentifier` | `$BUNDLE_ID` |
| `CFBundleExecutable` | `shanjie` |
| `CFBundleName`／`CFBundleDisplayName` | 英文名／中文名（§1.3） |
| `CFBundleDevelopmentRegion` | `en` |
| `CFBundleIconFile`、`CFBundleIconName` | 都是 `AppIcon` |
| `LSMinimumSystemVersion` | 14.0 |
| `LSUIElement`、`LSHasLocalizedDisplayName` | true |
| `LSEnvironment` | 僅主輸入法 bundle 設定 `MallocSpaceEfficient` = `"1"`（設定程式與更新程式不設） |
| `InputMethodConnectionName` | `${BUNDLE_ID}_Connection`（等於 mach-register 例外） |
| `InputMethodServerControllerClass`、`InputMethodServerDelegateClass` | `ShanjieInputController` |
| `TICapsLockLanguageSwitchCapable` | true |
| `TISInputSourceID`、`TISIntendedLanguage` | `$BUNDLE_ID`、`zh-Hant` |
| `ComponentInputModeDict` | 恰好一個輸入模式 `$BUNDLE_ID.zhuyin`（`TISIntendedLanguage` zh-Hant、`tsInputModeScriptKey` smTradChinese、選單與面板圖示 `shanjie.tiff` 且 `TISIconIsTemplate`），`tsVisibleInputModeOrderedArrayKey` 只有它 |
| `Sparkle` 與 `ShanjieUpdateBuild` 相關鍵 | 見 `docs/spec/install-and-update.md` |

- 輸入方式清單裡只有一個「善解輸入法」；鍵盤排列（標準／倚天／雙拼／漢語拼音，偏好值 `standard`／`eten`／`flypy`／`pinyin`）在輸入選單與設定視窗裡選，不靠輸入模式 ID。殼不覆寫 `setValue(_:forTag:client:)`，任何模式 ID（包括舊版還沒被停用的 `.standard`、`.eten`）都不會改變排列。
- 版本號來自 `SHANJIE_VERSION`，沒有就取最新的 git tag（去掉 `v`），再沒有就 `0.0.0`；必須是 `主.次.修`。

驗證：`scripts/check-app.sh` 檢查 bundle：`plutil -lint`、單一輸入模式、資料夾與名稱、`InfoPlist.strings`、資料檔與 repo 內相同、圖示檔與 Info.plist 的圖示鍵、模型（§10）、entitlements。`scripts/check-installer.sh` 對安裝程式做同樣的圖示檢查。

### 1.3 名稱與在地化

名稱只由 `BUNDLE_ID` 決定：

| bundle ID | 資料夾 | 中文名／英文名 |
|---|---|---|
| `com.nyanako.inputmethod.shanjie`（出貨） | `善解輸入法.app` | 善解輸入法／BopoMola |
| 其他（`build-app.sh` 與 `make bundle` 的預設是 `….shanjie.dev`） | `善解（開發版）.app` | 善解（開發版）／BopoMola (Dev) |

- Info.plist 的基礎 `CFBundleDisplayName` 等於資料夾名稱（Finder 只在兩者一致時套用在地化名稱）；`zh-Hant.lproj` 給中文名，`en.lproj` 與 `CFBundleName` 給英文名；`InfoPlist.strings` 另有輸入模式 ID 的名稱。非中文系統顯示英文名。
- 不變的 ASCII 名稱：執行檔 `Contents/MacOS/shanjie`、bundle ID、Release 附件 `bopomola-<版本>-macos.zip`（解壓後是中文名的 App；用 Finder 或 `ditto` 解壓，`unzip` 指令可能把中文檔名弄亂）。
- 輸入模式 ID、連線名稱、更新程式的 bundle ID（`<ID>.updater`）、偏好設定網域、沙盒 container 都跟著 bundle ID。
- `build-app.sh` 在建置輸出資料夾放 `.metadata_never_index`，並在建置前清掉兩種名稱的舊 bundle；`build/` 裡的 bundle 不得啟動或註冊，實際使用與驗收以 `~/Library/Input Methods` 裡安裝的那份為準；`make clean-bundle` 對兩種名稱逐一 `lsregister -u` 後刪除。

### 1.4 選單列圖示與 App 圖示

**選單列圖示**（`shanjie.tiff`）：`scripts/make-icon.swift` 用 CoreText 畫，單色 template，不下載字型或圖。16 pt 畫布、圓角方框（內縮 1 pt 的 14 × 14，圓角 3 pt，線寬 1.2）加上系統字型 10.5 pt（zh-Hant）的「解」，字形外框置中；輸出 16 px 與 32 px 兩個表示法的 TIFF（都是 16 pt 大小）。32 px 那張不可再加 scale：rep 的 size 是 16 pt 時 context 已經把點對到像素，多乘一次只會畫到右上四分之一。

**App 圖示**（輸入法 App 與安裝程式用同一個）：

- 朱紅 `#B83A2E`（`srgb:0.72157,0.22745,0.18039`）的 `automatic-gradient` 底，淺色與深色外觀相同；圓角框與「解」是兩層白色的玻璃圖層，系統畫出來是透著朱紅的乳白。
- 原始檔 `packaging/AppIcon.icon/`（`icon.json`、`Assets/frame.svg`、`Assets/glyph.svg`）。參數：字那一組 `glass`、`lighting individual`、陰影 `layer-color` 0.6、`specular`、透光 0.5；框那一組 `glass`、陰影 `neutral` 0.4、`specular`、透光 0.5。這些是挑樣稿選的值，不是 Icon Composer 的預設。
- 「解」是 Noto Serif CJK TC Black 的字形外框轉成的 SVG 路徑，App 與 CI 都不需要字型檔。`scripts/make-app-icon.swift <字型檔> <輸出資料夾>` 重新產生兩個 SVG，只接受 SHA-256 與字型名稱都符合的那個檔（上游改版不會讓字形悄悄改變）。幾何是具名常數：畫布 1024、框 696 pt 方形、圓角 120、線寬 22、字 560 pt，整體再放大 1.10。字型授權為 OFL，圖示用字形外框不受 OFL 約束，仍在 `LICENSES/data.md` 註明出處。
- 建置：`build-app.sh` 與 `build-installer.sh` 都呼叫 `scripts/compile-app-icon.sh <絕對路徑的 Resources>`：`xcrun actool … --app-icon AppIcon --platform macosx --minimum-deployment-target 14.0` 把 `.icon` 編成 `Assets.car` 與 `AppIcon.icns`。`--app-icon` 和 `.icon` 資料夾名不符時 actool 結束碼 0 卻什麼都不寫，所以編完會確認兩個檔存在且不是空的。每次編出的 `Assets.car` 位元組不同（`AppIcon.icns` 相同）。
- 檢查：`check-app.sh`、`check-installer.sh` 確認兩個檔存在，且 `CFBundleIconName`、`CFBundleIconFile` 都是 `AppIcon`。

## 2. 行程、引擎與組字擁有者

### 2.1 引擎的建立與重建

- `main.swift` 的 `runServer()` 先跑英文預設值的一次性重設（`docs/spec/english-mixed.md`），建 `NSApplication`、`IMKServer`（名稱取 `InputMethodConnectionName`），之後才建 `Shell`；`Shell` 持有行程唯一的引擎、候選窗與組字擁有者。接著建 `Updates`／`Updater`（`docs/spec/install-and-update.md`）與設定程式的啟動器（`SettingsLauncher`，§9.1；這時不啟動設定程式，點「善解設定…」才 spawn），設好 `onOpenSettings`、`onOpenUserWords`、`onOpenCandidateSettings` 與 `Updates.closeSettings`。
- **平常只有一個引擎**；切換詞包期間最多兩個：現行的，加上建置中或建好了還沒換上的。每個引擎的 footprint 量到 396 MiB，其中模型 256 MiB（2026-11-13，release 核心）；兩個引擎各載一份模型並存時 654–672 MiB，共用路徑不再有第二份模型（共用與各載一份兩條路徑並存時的數字由 `core/examples/pack_switch_bench.rs` 的 `memory` 模式量）。`Shell.init` 先讀鍵盤排列偏好，再呼叫唯一一次同步的 `build()`；先建再切會建兩次。
- **同步的 `build()`**（第一次建置；換鍵盤排列時沒有引擎可換、或原地換失敗；從檔案建）依序：釋放舊引擎；用目前的詞包遮罩建引擎（`shanjie_engine_new_packs`，沒有詞包用 `shanjie_engine_new`）；`load_lm(bigram.sjlm)`；成功才 `load_tinylm`，再成功才 `load_colloquial`（小模型與常談表載入失敗只記回傳碼，引擎照常，語意校正不啟用或不帶常談項）；然後把殼持有的每一個設定**每次重送一遍**（重建的引擎一律從核心預設值開始，背景詞包重建換上新引擎時亦同）：避免敏感字詞、即時預測、可省略韻母、中英混打與它的顯示、判定選項、ASCII 狀態、模糊輸入旗標、候選窗方向、標點排列（`set_punct_layout`，`docs/spec/keys-and-composition.md` §8.1）、部分符號使用半形（`set_half_punct(halfPunct ? halfPunctMask : 0)`，`docs/spec/keys-and-composition.md` §8.1）、從游標右側選字（`set_candidate_forward`）、選字鍵（`set_selection_keys`，`docs/spec/keys-and-composition.md` §4.1.6）、用 Ctrl 打全形標點（`set_ctrl_punct`，`docs/spec/keys-and-composition.md` §4.1.1）、圈選加詞（`set_user_word_marking`，`docs/spec/keys-and-composition.md` §4.1.7）、按 `` ` `` 時（`set_symbol_menu` 與 `set_backtick_key`，`docs/spec/keys-and-composition.md` §4.1.2、§4.1.5）、空白鍵（`set_space_behavior`，`docs/spec/keys-and-composition.md` §4.1.4）、語意校正與強度、聊天／書面、標點表、選字記憶資料夾（`learning_open` 之後不論結果都接著 `user_words_open`，各自只記回傳碼；自訂詞 `docs/spec/user-words.md`）；排列是雙拼時再送雙拼方案。
- 詞包載入失敗的退讓：合併建置失敗時，先建一個不帶詞包的引擎判斷是不是詞包的錯（只有一個啟用的詞包檔案在時沒有「少一個」可試，這個引擎成功就直接留下，`docs/spec/lexicon-and-packs.md` §4.3）；是，就對每個啟用中、檔案也在的詞包依設定順序各試「少這一個」，第一個成功的留下，其餘詞包照開；都不行就建不帶詞包的引擎。偏好值不動，也不顯示錯誤，下一次重建會再試。連不帶詞包的引擎都建不出來時記兩個回傳碼，結束。同步與背景兩條路徑用同一份退讓程式（`PackBuild.run`）。
- 載入 LM 失敗的重建：從檔案建的引擎真的載入了詞包、模型檔也在，而 `load_lm` 回非 0 時，先放掉這個引擎，再用建成它的那組參數（詞包遮罩是退讓之後的）建一次，再 `load_lm` 一次；一次建置最多重建一次。這是為了 `packs-default.sjpk` 在建引擎與載入模型之間被就地改寫的情形：那時引擎正在用的詞包層也不可信（`docs/spec/pack-layer-binary.md` §5）。C ABI 不說是哪一種失敗，所以每一種都重建。先放掉才建，存活的引擎仍最多兩個；重建時重新看一次哪些詞包檔在。帶詞包的建不出來就建不帶詞包的，連它也建不出來就沒有引擎，記回傳碼的方式同上一條。走共用路徑的詞包切換沒有這一步（`new_shared` 全有或全無，見下）。
- 引擎建不出來：同步建置之後沒有引擎，所有按鍵直通（`Session.handle` 回傳 `false`）；詞包切換的背景建置建不出來則留在現行引擎（見下）。載入 LM 失敗：有詞包時先照上一條重建一次；重建後仍失敗，或不符合重建的條件，就留下沒有 LM 的引擎，仍可打字，只記回傳碼。
- **切換詞包不卡**（`Shell.setAcgPack`、`setQuotePack`、`setItPack`、`setBeautyPack`、`setMemePack`）：值沒變什麼都不做；值變了就立刻改開關、寫入偏好、發 `didChangeSettings`，交給背景建置，馬上返回；不送出組字，現行引擎繼續處理按鍵。
  - **建置器**：`PackBuilder` 協定，做法比照 `RerankRunner`：App 傳 `QueuePackBuilder`（固定標籤 `com.nyanako.inputmethod.shanjie.packbuild` 的序列 `.utility` 佇列，結果經 `DispatchQueue.main.async` 回主執行緒），測試傳手動完成的 `HeldPackBuilder`，沒有測詞包切換的測試台用預設的 `ImmediatePackBuilder`（在呼叫的執行緒做完並馬上回報）。背景那一段的輸入只有 `PackBuildPlan`（路徑、排列、遮罩、共用部分的 handle），不讀不寫 `Shell` 的任何狀態；輸出 `PackBuildResult`（引擎 handle 或沒有、實際載入的遮罩、建置次數、各步的回傳碼）。
  - **兩條路徑**，在主執行緒決定：現行引擎存在，而且建它的時候模型、小模型、常談三個都載入成功，就在主執行緒呼叫 `shanjie_engine_share` 取出共用部分，背景用 `shanjie_engine_new_shared` 建（`new_shared` 全有或全無，回 0 的引擎三樣都已載入）；其他情形（沒有引擎、有一個沒載入成功、`share` 回非 0）背景照同步的順序從檔案建。共用路徑回非 0 時，退讓的每一次嘗試也用 `new_shared`（同一個共用部分 handle），不改走從檔案建；連不帶詞包的也失敗，這次建置沒有結果，留在現行引擎。
  - **換上**（主執行緒）：結果當初**被要求的**遮罩仍然等於現在想要的，而且組字區是空的（`composing` 為假，沒有開著的候選窗或已進入的預測列），才換；不成立就留著，等組字結束再換，不為了換引擎而送出打到一半的字。組字結束由 `composing` 變成假觸發，經 `DispatchQueue.main.async` 一跳再檢查，所以換上不會發生在處理那一鍵的呼叫裡面。步驟依序：隱藏沒有進入的預測列；釋放舊引擎；對新引擎重送殼持有的每一個設定（值取換上當下的）；開選字記憶與自訂詞的檔；建置期間換過排列就在這時原地換成現在的排列；設成現行引擎並記下它是為哪個遮罩要求的（`engineRequestedMask`），更新 `loadedPackMask`（實際載入的遮罩，只給選單的「已開啟的詞包」用）、`rerankAvailable`、`rerankLevels`；發 `didChangeSettings`。
  - **過期與再建一律比要求的遮罩**，不比 `loadedPackMask`，也不比排列（引擎能原地換）：詞包缺檔或壞檔時實際載入的比要求的少，比它會把每個結果都當成過期、或換上之後一直重建。同一時間最多一個建置在進行；建置期間再切換，只記下最新想要的。切換的當下有建好、還在組字而沒換上的結果，就算過期，當場交給建置器的佇列（下一次建置開始之前釋放），再看最新想要的和現行引擎被要求的是否相同，不同才建。建置完成時結果已過期：交給建置器的佇列釋放，同樣只在不同時再建一次。連續切換 N 次最多建兩次，任何時刻存活的引擎最多兩個。
  - **失敗**：建不出任何引擎（連不帶詞包的都不行）時不換，現行引擎繼續用，只記回傳碼，偏好值就是切換時存的新值，不復原；之後不自動重試，下一次切換再試。
- **載入模式（速度優先）**（`docs/spec/c-abi.md` §5.6，MEM-MODE-SWITCH-1）：偏好鍵 `assetMode`（`"memory"`／`"speed"`；沒有值或其他值＝記憶體優先，產品預設），`Shell.speedFirstOn` 是它。每一次建引擎之前（同步的 `build()` 與背景建置的 `reconcile()`）先 `shanjie_set_asset_mode(設定值)`。`reconcile()` 比的除了要求的遮罩，還有現行引擎自己的模式（`shanjie_engine_asset_mode`，在主執行緒讀）和設定值：不同就算要重建，而且不取共用部分，背景從檔案建（`new_shared` 會沿用舊引擎的模式）；建置完成時結果的模式（`PackBuildResult.assetMode`，背景執行緒在引擎還只屬於它時讀）和設定值不同也算過期。`setSpeedFirst` 值變了才動：存偏好、丟掉等著換上的結果、交給 `reconcile()`，馬上返回；換上照「換上」那一條，組字中不換，組字結束後換成新模式的引擎。所以「組字中改模式、接著又換詞包、最後組字結束」換上的是新模式加新遮罩的引擎。每個引擎設定完、裝上之前（`setUp`），殼的 log 寫一行 `ASSET-MODE engine=<0|1> setting=<0|1> site=<startup|rebuild>`（第一個引擎是 `startup`，之後都是 `rebuild`；`engine` 是在主執行緒讀的 `shanjie_engine_asset_mode`，`setting` 是 `assetModeCode`），格式和 Windows、Linux 相同；八種組合各寫成一個靜態字串，不內插（§6），給量測核對引擎實際用的模式。驗證：`AssetModeTests`（沒有值是記憶體優先、切換建出新模式的引擎且不走 `new_shared`、組字中改模式再換詞包最後是新模式）。
  - **所有權**：共用部分 handle 歸背景工作持有，在它最後一個 `new_shared` 返回之後釋放（`SharedParts.release`，建置結束時）；主執行緒作廢一次建置時只把結果標成過期，不碰它的 handle，也不等它。背景建出來的引擎 handle 裝在 `BuiltEngine` 裡交回主執行緒，被換上就由 `CoreEngine` 接手，過期或被取代就交給建置器佇列釋放（`PackBuilder.dispose`），`Shell` 已經不在就隨結果釋放，恰好一次。
- **換鍵盤排列不重建引擎**（`Shell.selectLayout`，`shanjie_engine_set_layout`，`docs/spec/c-abi.md` §4.2），整件事在同一個主執行緒呼叫裡做完：把組字送回擁有者（沒有擁有者就丟棄）；存偏好；新排列是雙拼時先送現在的雙拼方案（微軟也送，引擎可能還留著之前的方案），並看一次方案檔在不在，決定設定視窗有沒有「自訂」；對現行引擎呼叫 `set_layout`；丟掉還在等的重排與預測工作，畫面照核心回傳的空快照更新；沒有閒置計時器在跑就掛上（之後不一定有按鍵；核心建新排列的查詢表不經區塊快取，`docs/spec/decoder.md` §3.5，所以要還的不多）。設定、模型、選字記憶與自訂詞都留在引擎裡，不重送、不重讀檔案。正在跑的重排或預測工作回來時由核心判定過期（`apply` 回 5）。
  - 雙拼與漢語拼音的查詢表由核心在另一條執行緒建，換完馬上打字時，第一個需要它的按鍵會等它建好。
  - 沒有引擎，或 `set_layout` 回非 0（引擎的排列不明）：釋放引擎，用同步的 `build()` 建一個。
  - 詞包或載入模式正在背景建、或建好在等：不作廢，換上時才換排列（見「換上」）。那時 `set_layout` 回非 0 就不裝這個引擎，釋放它，用同步的 `build()` 建。
- 其餘設定（開關、強度、方向、聊天／書面）也都不重建，直接送給現有的引擎。
- 引擎 handle 的呼叫（按鍵、設定、重排、`share`）都在主執行緒；背景只呼叫 §1.1 列的那幾個，且在引擎交回主執行緒之前沒有別的執行緒碰它。
- 沒人要的建好引擎（過期的結果、切換時等著換上而被取代的）不在主執行緒釋放（`shanjie_engine_free` 約 4.5–18 ms，會讓切換的呼叫超過 5 ms）：`PackBuilder.dispose` 把它交給建置器佇列（序列佇列，所以在下一次建置開始之前就釋放，存活引擎仍最多兩個），呼叫端交出之後不再碰它；佇列上的工作直接釋放 handle（`BuiltEngine.release`），不靠最後一個參照在哪個執行緒消失，恰好釋放一次。被換下的舊引擎照契約在換上那一步於主執行緒釋放。
- **記憶體回收（系統壓力＋60 秒閒置計時器，`SEC-3B-02`、`SEC-3B-08`）**：
  - `main.swift` 的 `DispatchSource.makeMemoryPressureSource([.warning, .critical], queue: .main)` 與 `Shell` 的 60 秒閒置計時器（`idleTrimMS = 60_000`，以可注入的 `idleTrimSchedule` 與環繞世代號 `idleTrimGen &+= 1` 排程）皆觸發 `Shell.trimMemory()`。
  - 記憶體壓力不在打字中修剪（LOWMEM-DEFER-1）：壓力事件走 `Shell.memoryPressureTrim()`。組字中，或最後一個打字鍵（`lastTypingAt`，`idleClock`）在 5 秒內（`pressureTrimQuietSeconds`，和 Windows 常駐程序的 `LOW_MEM_QUIET_SECS` 同一個值），就記成欠一次（`pressureTrimOwed`），之後每 1 秒（`pressureTrimPollMS`，可注入的 `pressureTrimSchedule`）看一次，沒在組字而且安靜滿 5 秒才呼叫 `trimMemory()`；否則當場修剪。欠著期間再來的壓力事件不另外排；任何一次修剪（含閒置計時器的）都會清掉欠著的那一次，之後到期的檢查什麼都不做。計時組建在延後的那次修剪開始前記一筆 kind 10（時間是壓力事件來的時刻，欄位是到修剪開始隔了幾微秒），修剪本身照常記 kind 9、b＝1（`docs/spec/semantic-rerank.md` §8.6）。驗證：`TrimMemoryTests` 的 `testPressureTrimWaitsForTypingToStop`、`testPressureTrimRunsAtOnceWhenQuiet`、`testAnyTrimPaysAnOwedPressureTrim`，`TimingTests` 的 `testDeferredPressureTrimWritesKind10ThenKind9`。
  - 組字結束（`composing` 由 `true` 轉 `false`）或 `Session.deactivate()` 結束時 `!shell.composing` 皆掛上閒置計時器；簡體輸出由開轉關（`setSimplifiedOutput(false)`，設定視窗或快捷鍵）且沒有組字時也掛上（`ensureIdleTrimArmed()`），讓簡體開著時被保留的 OpenCC 轉換器不必等下次打字就卸掉；開始打字（`composing = true`）立即遞增 `idleTrimGen` 取消舊計時器。計時器到期時僅在 `idleTrimGen == gen && !composing && !hasActiveBackgroundWork`（無 `rerankRunning`、`rerankPending`、`predJobComing`、`predWaiting`、`buildInFlight` 或未安裝 `ready`）才呼叫 `trimMemory()`；組字中就不排（組字結束會再掛上），背景工作擋住時再掛一次 60 秒計時器（詞包建置安裝、重排或預測套用完成後都不會自己掛上，不再掛就會一直不回收）。核心的回收回傳不是 0 時也再掛一次；記憶體壓力觸發的那一次失敗，則由閒置計時器接手（`trimMemory()` 會先取消它，所以要掛回去）。
  - 組字開著就走開（`docs/spec/privacy.md` §5.2）：上面的計時器在組字中不排，所以另有一個（`openIdleMS = 60_000`，可注入的 `openIdleSchedule`）。`Session.apply` 套用按鍵或選字的輸出時記下時間（`Shell.noteOutput(input:)`，`idleClock`，睡眠中照走）；背景工作的結果、改設定與單按 Shift 切換中英也會套用輸出，但不重新起算。套用任何輸出時，組字區開著而沒有這個計時器在等，就掛上一個，等到最後一個按鍵滿 60 秒（已經滿了就等 1 秒，`openIdleLateMS`：晚到的結果可能又留下前綴）；到期時組字已經結束就不做事，距最後一個按鍵不滿 60 秒就再等剩下的時間，滿了才呼叫 `engine.trimMemory()`（回傳不是 0 就 60 秒後再試）。組字開著時核心留著這段組字的解碼快取，到組字結束才丟（`docs/spec/c-abi.md` §4.2）；清掉的是預測列替下一鍵留著的前綴、目前組字各段算過的語意分數（`docs/spec/semantic-rerank.md` §6.3）與模型的緩衝；區塊快取和解碼快取一樣留著，組字結束後的第一次回收才還。只有核心這一個呼叫，不是 `Shell.trimMemory()`：標記文字、候選窗、`lineCache` 這些快取、欠著的壓力修剪都不動，也不看 `hasActiveBackgroundWork`（建好的詞包要等組字結束才換上，看它就永遠不清）。清過之後，下一次套用輸出才再掛。計時器在睡眠中停著，醒來才到期，所以睡眠之前另外清（下一條）。驗證：`TrimMemoryTests` 的 `testAnOpenCompositionIsClearedAMinuteAfterItsLastKey`、`testABackgroundResultDoesNotPutOffTheClear`、`testAPickStartsTheMinuteAgain`、`testAFailedClearOfAnOpenCompositionIsTriedAgain`。
  - 睡眠、螢幕關閉、切換使用者之前（`PauseObserver`，由 `Shell` 建立並持有，聽 `NSWorkspace` 的 `willSleepNotification`、`screensDidSleepNotification`、`sessionDidResignActiveNotification`）：在通知的呼叫裡面、主執行緒上做 `Shell.clearKept()`，不延後，因為睡眠只等通知的處理函式返回。和上一條一樣只呼叫 `engine.trimMemory()`，組字開不開著都做；標記文字、候選窗、進行中的工作與各個計時器都不動，所以醒來時組字若還開著就能接著打。沒有引擎就不做事，回傳不是 0 只記碼。
    - 清不到的：還沒送出的字、它的前文與解碼快取（組字結束才丟）；正在跑或排隊的工作自己帶的文字與計算用緩衝區；清過之後到睡著之前又按的鍵、又到的重排結果留下的（等醒來後上一條的計時器清）；已經換到磁碟的頁。
    - 鎖定螢幕沒有公開的通知，不另外聽：在虛擬機試過，系統會先讓輸入法離開輸入框，組字隨之結束。睡眠與切換使用者沒有在實機驗證。
    - 驗證：`PauseObserverTests`。
  - `Shell.trimMemory()` 呼叫 `engine.trimMemory()`、在 `!composing` 時清空 `lineCache`／`lineAsks`／`levelCache`／`hintAnchor`、在 `!simplifiedOutputOn` 時將三態 OpenCC 轉換器 `SimplifiedConverterState` 由 `.loaded` 釋放回 `.unloaded`（缺檔或損毀的 `.failed` 維持單次失敗，不重試讀檔也不洗 log），最後呼叫 `onTrimMemory?()`（`main.swift` 的 `runServer()` 接線至 `CandidatePanelAdapter`、`ShiftHintAdapter`、`EnglishNoticeAdapter` 的 `trimIfHidden()`，由 `ShanjieKit/PanelTrimState.swift` 的 `BorderlessPanelTrimGuard` 與 `TitledNoticeTrimState` 把關：未顯示的 `0×0` 與已縮成 `1×1` 的視窗不動、顯示或動畫中的視窗不動、惰性建立的 `.titled` 說明窗在首次 `show()` 前不實體化、`hide()`／`trimIfHidden()` 具冪等性且 `windowWillClose` 期間不重入；設定視窗仍在獨立的設定程式裡，關窗時那個程式結束，記憶體隨它釋放，見 §9）。驗證：`TrimMemoryTests`（含 `HeldTimers` 60 秒觸發、重打取消、背景工作中略過、OpenCC 釋放／重載／單次失敗、`BorderlessPanelTrimGuard`、`TitledNoticeTrimState`）。

### 2.2 組字擁有者

IMK 對每個 client 各建一個 controller，但引擎只有一個。殼用 `weak var owner: Session?` 記住目前組字屬於誰；「仍有效」的定義是弱參照不是 nil。不用 `ObjectIdentifier`（被釋放的 controller 位址可能被新的重用）。

- `Session.claim()`（`handle`、`activate`、選單切換前呼叫）：已是擁有者就什麼都不做；組字區有字且擁有者不是自己時，擁有者還在就 `finish(mode: 0)` 把組字送回**它自己的** client，否則丟棄（`discardOrphan`）；若 `finish` 期間的同步 IPC 已讓第三個 controller 接手擁有權，`claim()` 不覆寫新擁有者並返回 `false`，呼叫端隨即中止；否則擁有者改成自己。**擁有者一改變就依新擁有者的 client 重新 `set_profile`**（§5）。
- `activate()` 的順序固定：`claim()`、讀 bundle ID 並套用聊天／書面、同步 ASCII 狀態（`docs/spec/english-mixed.md`）。
- **每個按鍵不重讀 bundle ID**（同步 IPC，#295）：`activate` 與換擁有者時讀一次，讀到非空的 ID 就由這個 `Session` 記住，之後的按鍵（`send`、英數狀態的自動加空格）直接用，到 `deactivate` 為止；`deactivate` 之後第一個要用到它的地方（按鍵、套用聊天／書面）再讀一次。讀到 nil 或空字串不記住，下一個按鍵再讀，在那之前學習照樣暫停（`docs/spec/learning.md` §3.1）；讀到過之後，同一次啟用裡 client 又答不出來時，按鍵沿用讀到過的那個 ID，直到本段後面說的現讀使它作廢。依據是 `IMKServer.h`：一個 controller 只收得到同一個輸入 session 的訊息；「所以它的 App 不會中途換掉」是由此推論，沒有量過。安全輸入不在此列，仍是每個按鍵都查。`finish()`（失焦等外部要求的送出與重設，以及組字中按到不由核心處理的鍵，例如 F5；Enter 送出不經過它）、點選候選、單按 Shift、開選單、`toggleAppChat` 與設定視窗重套聊天／書面照舊各讀一次；前四種現讀到的和按鍵用的不同時（包括讀到 nil），記住的 ID 就作廢，下一個用得到它的按鍵再讀，所以選單說的「學習已暫停」就是下一個按鍵的狀態。驗證：`BrowserFirstSyllableTests.testNoBundleReadPerKeyAfterActivate`、`ShiftToggleSessionTests` 的 `testEnglishKeysDoNotReadTheBundleID` 與 `testATapThatReadsAnotherAppMakesTheNextKeyAsk`、`LearningTests` 的 `testTheFirstKeyReadsTheBundleIDOnceAndTheNextNotAtAll`、`testAnUnknownAppIsAskedAgainOnEveryKeyUntilItAnswers`、`testTheBundleIDIsReadAgainAfterActivateAndDeactivate`、`testANilReadWithinOneActivationKeepsTheKnownApp`、`testAnOwnerChangeUsesTheNewClientsApp`、`testRegainingOwnershipReadsTheBundleIDAgain`、`testTheMenuAndTheNextKeyAgreeOnThePause`、`testAPickAndACommitReadTheBundleIDThemselves`。
- **`menu()` 照舊每次現讀 bundle ID**，選單的「學習已暫停」才不會過時，但「每個按鍵不重讀」因此只對按鍵處理本身成立：打字時系統自己也會呼叫 `menu()`（進入點是 `-[_IMKServerLegacy menusDictionaryWithClientAsync:reply:]`），不必打開選單。2026-12-31 在 macOS 26.6.2 的虛擬機實測（合成按鍵，macOS 27 沒測）：組字中的按鍵，TextEdit 每鍵 1 次、Safari 的網頁輸入框每鍵 2 次；沒有組字時的方向鍵（直通給 App）與單按 Shift 都是 0 次；切換一次焦點 2 次。呼叫由系統經 XPC 排到主執行緒，在按鍵處理之後才執行，所以不拖慢這個按鍵；整個 `menu()` 的耗時中位 0.1 毫秒、p95 0.2 毫秒、最大 1.1 毫秒（159 次），沒有拆出 bundle ID 那次 IPC 佔多少。
- `deactivate()`／`commitComposition()`：**只有呼叫者就是擁有者**才動作；不是擁有者時不碰共用的組字與候選窗（但若該 session 仍留有先前送出而未清掉的 `sentMarked`，會只清掉自己 client 的組字，不影響目前擁有者）。擁有者的 `deactivate` 把組字用 `reset(0)` 送回 client；安全輸入（`IsSecureEventInputEnabled()`，以閉包注入 `Shell`，測試用假閉包）生效時改 `reset(1)` 丟棄，免得把組字送進剛取得焦點的密碼欄；若送出或清除期間沒有被同步重入搶走擁有權，最後才隱藏候選窗。安全輸入只在 `deactivate` 檢查；它是全系統旗標，任何 App 開著時其他的送出都檢查，會讓打到一半的字悄悄消失。
- `isolated deinit`：此時弱參照已讀成 nil，若 `shell.owner == nil` 且 `composing`，就 `discardOrphan()`（`reset(1)`、隱藏候選窗）。
- 回傳碼非 0：記碼（只記碼）、`reset(1)` 讓核心也丟棄（核心只在碼 4 時自己丟棄）、清掉 client 的組字、隱藏候選窗、`composing = false`、回傳 `false`。

### 2.3 IMK 回呼

`ShanjieInputController`（`@objc(ShanjieInputController)`）每個 client 一個，持有一個 `Session`；`ClientAdapter` 把 `TextClient` 協定接到 `IMKTextInput`。

- `recognizedEvents` 回 `keyDown` 與 `flagsChanged`（後者給單按 Shift 切換中英，`Session.handle` 對它永遠回 `false`，App 看到的 Shift 和沒有輸入法時一樣）。
- `ClientAdapter.lineRect(cursor:)`：取組字區內的位置（不是整份文件的位置）；從游標前一個字開始往前找第一個能用的矩形，最多問 4 個索引，都沒有就回 `nil`（`LineRect`，§8.3）；沒有組字時回 `nil`。`caretRect()`：沒有組字時用索引 0，同樣要能用才回。
- `ClientAdapter.appearance`：候選窗跟著被輸入的 view 的淺色或深色。IMK 沒有公開呼叫；client 物件有私有的 `viewEffectiveAppearance`、`windowEffectiveAppearance`（型別編碼 `@16@0:8`）。只在方法還是這個形狀時才用，形狀不同或沒有就退回系統外觀。client 是轉發用的 tracer，要從 `type(of:)` 讀方法，不能用 `object_getClass`。
- 滑鼠點選候選見 §8.1。選單見 §7。

### 2.4 client 呼叫丟出的例外

對 controller 與 client 的呼叫是 IPC，可能丟出 Objective-C 例外（`NSRangeException`、`NSInvalidArgumentException`、`NSPortTimeoutException` 等）。Swift 接不住，例外會直接穿過 Swift 的堆疊，讓輸入法當掉或狀態錯亂。所以 `ClientAdapter` 不直接呼叫 `IMKInputController.client()` 與 `IMKTextInput` 的方法，一律經過 `ShanjieObjC` 的 10 個函式，每個函式只送一個訊息，`@try` 和那個訊息在同一個 Objective-C 函式裡，中間沒有 Swift。

| 函式 | 丟例外時回傳 |
|---|---|
| `SJControllerClient` | `nil`（等於沒有 client） |
| `SJBundleIdentifier`、`SJAttributedSubstring`、`SJPerformObject` | `nil` |
| `SJInsertText`、`SJSetMarkedText` | `NO` |
| `SJSelectedRange` | `{NSNotFound, 0}` |
| `SJMarkedRange` | `NO`，`range` 設為 `{NSNotFound, 0}`（`TextClient.markedRange()` 回 `nil`） |
| `SJLineHeightRect` | (0, 0, 16, 16)，和 client 沒有回答時相同，不管 client 丟例外前寫了什麼；`raised` 設為 `YES` |
| `SJWindowLevel` | `NO`，`level` 不變（`ClientAdapter.windowLevel` 回 `nil`） |

- **不提供「在 `@try` 裡執行一段 Swift closure」的函式**：例外穿過 closure 的 Swift 堆疊時不會執行 `defer`，也不會釋放它持有的物件。要呼叫新的 client 方法，就在 `ShanjieObjC` 加一個函式。
- **`insertText` 只送一次**：丟例外時不知道 App 是不是已經收下文字，重送可能變成兩份，所以不重送；App 沒收下的話，那段文字就沒了。殼對 `NO` 不做任何事，`setMarkedText` 也一樣。
- **`markedRange` 失敗不等於沒有 marked text**：沒有 marked text 的 client 也會回 `{NSNotFound, 0}`，所以失敗另外用 `NO`／`nil` 表示。讀前文時（`Session.leftContext`）遇到 `nil` 就當成沒有前文，不再呼叫 `attributedSubstring`（`docs/spec/learning.md` §2.2）；`ClientAdapter.lineRect` 遇到失敗照樣回 `nil`。
- **行矩形**：丟例外的索引當成沒有回答，`LineRect` 接著問下一個（§8.3），因為 client 可能只對超出範圍的那個索引丟例外，前一個字仍答得出來。次數上限不變，最多 4 個。
- `SJPerformObject` 只給 `ClientAdapter.appearance` 用：呼叫前照樣先核對方法的型別編碼（§2.3），它自己不檢查。核對時的 `responds(to:)` 仍由 Swift 直接問 client，不在這 10 個函式裡。
- 編譯加 `-fobjc-arc-exceptions`：ARC 預設不釋放例外穿過的 `@try` 區塊裡持有的物件。
- 每接到一個例外記一行日誌，只有例外名稱與函式名稱（§6.1）。`main.swift` 在建 `IMKServer` 之前用 `SJSetRaiseHandler` 接上。

驗證：`ShanjieObjCTests`（10 個函式各有正常與三種例外；`insertText` 只呼叫一次；回報的只有兩個名稱，`reason` 與 `userInfo` 連讀都不讀；例外之後物件都有釋放；索引 3 丟例外時用索引 2 的矩形）。`ClientAdapter` 在執行檔目標裡，沒有測試直接呼叫它；真的 App 丟例外時的樣子沒有在實機看過。

## 3. 按鍵翻譯

`KeyMap`（`ShanjieKit/KeyMap.swift`）只讀實體鍵碼（`keyCode`）與 `modifierFlags`，不讀 `event.characters`，所以鍵盤配置與死鍵不會改變核心收到的東西。

- `kind`：Return 36 與小鍵盤 Enter 76 → ENTER（`kind = 3`）；Space 49；Delete 51 → BACKSPACE；Forward Delete 117 → DELETE；Esc 53；←123 →124 ↑126 ↓125；Home 115；End 119；Tab 48。`KeyMap.keypadChars` 的 16 個右方數字鍵盤字元鍵（`82: '0'`、`83: '1'`、`84: '2'`、`85: '3'`、`86: '4'`、`87: '5'`、`88: '6'`、`89: '7'`、`91: '8'`、`92: '9'`、`65: '.'`、`67: '*'`、`69: '+'`、`75: '/'`、`78: '-'`、`81: '='`）→ `KEYPAD`（`kind = 16`、`KeyMap.keypad`），`ch` 為對應 ASCII 字元；小鍵盤 Enter（76）仍留在 `specials`，維持 `ENTER`（`kind = 3`）。PAGE_UP 14、PAGE_DOWN 15 見下。
- `CHAR` 的 `ch`：依鍵碼查 **ANSI 實體鍵位表**取不按 Shift 的 ASCII（a–z、0–9、`` ` ``、`-`、`=`、`[`、`]`、`\`、`;`、`'`、`,`、`.`、`/`）。
- `modifiers`：bit0 Shift、bit1 Control、bit2 Option、bit3 Command、bit4 Caps Lock。
- **表外的鍵**（功能鍵等，如 `kVK_F1`；不含 `KeyMap.keypadChars` 的右方數字鍵盤字元鍵）與 IMK 傳入的 `nil` 事件不送進核心：組字區有字時先 `finish(mode: 0)` 送出，再回傳「不處理」；組字區空時直接回傳「不處理」。
- **例外：Page Up／Down**。`KeyMap.pageKeys` 把 `kVK_PageUp`（116）、`kVK_PageDown`（121）對到 14／15，但 `KeyMap.translate` 不含它們；`Session.handle` 只在直排候選窗開著（最後套用的輸出 `candidate_vertical` 為 1）而且沒有任何修飾鍵（Shift、Control、Option、Command、Caps Lock）時才轉送，其餘情況（橫排候選、網格、組字中、未完成音節、預測列、組字區空、帶修飾鍵）都走上一條的表外鍵路徑，行為和沒有這個功能時完全相同。核心收到 14／15 而當下不是直排候選窗時不處理、不改狀態、不送出（`handled` 0）。
- 英文狀態（單按 Shift 切換）下組字區空時，按鍵直接交給 App，不經過核心（例外：「中英文之間自動加空格」開著時，漢字後面的第一個英數字由殼以 `insertText` 補空白送出，`docs/spec/english-mixed.md` §9「英數狀態」）；組字中且核心的 ASCII 狀態可用時（標準排列且可省略韻母關，或雙拼（`mode == .flypy`），不看中英混打；殼的 `asciiOn`），`Shell.swift` 先檢查 `KeyMap.keypadChars[event.keyCode] != nil` 並優先交給 `KeyMap.translate(keyCode:flags:)`，再對其餘按鍵走 `Self.asciiKey(event)`，讓右方數字鍵盤在中文與英文組字狀態下都一致以 `kind = 16` 送進核心並保留 `MOD_SHIFT`（`Self.asciiKey(event)` 本身維持不變，使 `asciiSpacing` 與 `isTypingKey` 仍能處理數字鍵盤事件）。其餘可印按鍵由 `Self.asciiKey(event)` 以 `event.characters` 產生字元鍵。例外是帶 Option 的字元鍵（規則 1o 的那些鍵）：字元用 `event.characters(byApplyingModifiers:)` 只套事件的 Shift 取（不用 `charactersIgnoringModifiers`，它在 Option 與 Shift 同時按著時不帶 Shift），組字區空時殼自己送出並吃掉這一鍵，組字中且 ASCII 狀態可用時當字元鍵送進核心，組字中而 ASCII 狀態不可用時吃掉。見 `docs/spec/keys-and-composition.md` §9.2 與 `docs/spec/english-mixed.md`。
- 中文狀態下帶 Option 的字元鍵照上面的表送進核心（`ch` 是鍵位不按 Shift 的字元，`modifiers` 帶 bit2，有 Shift 再帶 bit0），由核心的規則 1o 處理（`docs/spec/keys-and-composition.md` §4.1、§8.1）。
- 語意校正等候條件依排列分開：標準／倚天排列按 Enter（且候選窗沒開、沒有圈選）時等候；雙拼（`mode == .flypy`）與漢語拼音（`mode == .pinyin`）僅在按無修飾鍵空白鍵且 `candidateSelected == 0 && candidateFirst == 0 && candidateColumns == 0` 時等候（按 Enter 直接送出原始 ASCII，不等候）。送進核心前先讓畫面上的組字追上正在跑的語意校正（最多等 `ENTER_RERANK_WAIT_MS`），見 `docs/spec/semantic-rerank.md`。

驗證：`KeyMapTests`（`testEveryAnsiKeyIsItsUnshiftedCharacter`、`testSpecialKeys`、`testModifierBits`、`testOptionShiftKeepsTheKeycapAndBothBits`、`testKeysOutsideTheTablesAreNotTranslated`（已移除數字鍵盤字元鍵、改以功能鍵如 `kVK_F1` 測表外鍵）、`testKeypadCharactersTranslateToKindKeypad`（交叉核對 16 個 Carbon `kVK_ANSI_Keypad*` 鍵碼轉成 `KeyMap.keypad` 且 `kVK_ANSI_KeypadEnter` 維持 `KeyMap.enter`）、`testBothLayoutsThroughTheCore`；特殊鍵碼另對 Carbon 的 `kVK_*` 交叉核對）；`ShellTests`（`testKeyOutsideTheTableCommitsThenPasses` 改用 `kVK_F1`，另增 `testNumpadEmptyComposingCandidateAndUnfinished`）與 `VerticalShellTests`（`testPageKeysOutsideTheVerticalWindowTakeTheOffTablePath` 改以 `kVK_F1` 作基準）。

## 4. 輸出套用

核心的輸出在收到的同一個呼叫裡複製成 Swift 值，立刻 `shanjie_output_free`。`CoreOutput` 不是 `Error`，也不實作 `CustomStringConvertible`／`CustomDebugStringConvertible`，輸入文字因此不會經由當機報告或日誌的描述漏出。

`Session.apply` 的順序（與同步 client IPC 重入防護，#652）：

- 進入 `apply` 時遞增殼的單調世代號 `applyGeneration`（`fail`、`discardOrphan`、`claim` 換擁有者以及擁有者的 `deactivate()`／`commitComposition()` 同樣遞增），並在呼叫同步 client IPC（`insertText`、`setMarkedText`、清除組字）**之前**先更新 `shell.composing` 與 `sentMarked`。若 App 在同步 IPC 返回前即於主執行緒重入 IMK 回呼（例如 Apple Numbers 收到 `=` 的 `setMarkedText` 時當場開啟公式編輯器，依序呼叫舊 controller 的 `commitComposition()`、`deactivate()` 與新 controller 的 `activate()`），重入的 `commitComposition()`／`deactivate()`／`claim()` 會看到最新組字狀態而正確送出並清掉舊 client 的 marked text，新 controller 不會收到外洩的組字；外層 `apply` 返回後（包含取得候選窗位置／外觀／層級的同步查詢之後）發現 `applyGeneration` 已變或自己不再是擁有者即刻中止，不再寫入 `levelCache`／`lineCache`／`hintAnchor`、重送 `setMarkedText("")`、覆寫新狀態、動候選窗或送出過期背景工作。每個 `Session` 亦記錄單調的 `deactivateCount`，讓 `handle()` 結尾的英／中提示、英文預設值說明窗與圈選加詞結果提示在同步重入 `deactivate()`（即使沒有新 controller 接手擁有權）時不會於已失焦的 client 上彈出；圈選加詞的跨 session Return 重複事件攔截（`returnTaken`）則在呼叫 `apply` 前先記錄，避免重入搶手後重複 Return 漏進新欄位。驗證：`ShellTests` 的 `testReentrantFormulaEditorOnSetMarkedTextCommitsAndDoesNotLeakToNewController`、`testReentrantActivateWithoutPriorCommitPreservesNewOwnerAndPanel`、`testReentrantDeactivateDuringInsertTextDoesNotDoubleCommit`、`testReentrantDeactivateUnderSecureInputDiscardsComposition`、`testReentrantSoloDeactivateDuringInsertTextSkipsTrailingClearMarkedText`、`testReentrantDeactivateSuppressesDeferredModeHintAndEnglishNotice`、`testReentrantClaimSupersededByThirdControllerPreservesThirdOwner`、`testReentrantReturnTakenSurvivesPreemptedApply`。

1. `commit` 非空：先將 `sentMarked` 清為 `nil`（`insertText` 會取代 client 的 marked text），開啟「簡體中文輸出」時先轉換，再依「中英文之間自動加空格」設定套用 `CJKSpacing.apply`，最後以 `insertText` 送出（`replacementRange: NSRange(location: NSNotFound, length: 0)`）。英文狀態、組字區空時的補空白與 Option 字元也走同一個送出函式。這兩條路徑只送 ASCII 字元與空格，轉換表沒有這些鍵，所以補空白與轉換的順序對結果相同（`docs/spec/english-mixed.md` §9「英數狀態」）。
2. `preedit` 非空：`setMarkedText`，整段單線底線，中英混打的英文段與圈選的那一段（`user_word_marking` 為 1 時的 `active_span_utf16_*`）改粗底線（範圍夾在文字長度內，核心給錯範圍也不會丟例外）；選取範圍 `NSRange(location: cursor_utf16, length: 0)`。`preedit` 變成空而原本有組字時，用空字串清掉。組字字串、游標、英文段與圈選的起點與長度都和這個 session 上一次送出的相同、而且這次沒有 `commit` 時，不重送 `setMarkedText`（例如 Tab 進入或移動預測列）：Chromium 先把輸入法吃下的鍵交給網頁（keyCode 229、`key` 保留原鍵），再套用這次的組字；網頁在 Tab 上移走焦點時（對話框的焦點陷阱），遲到的組字會讓欄位拿回焦點、多出一份文字。用空字串清掉組字時一併忘記上一次送出的值，所以之後打出相同的組字照樣會送；有 `commit` 時一定重送，因為 `insertText` 已經換掉 client 的 marked text。
3. `handled = 0` 且 `commit` 為空是純直通（核心狀態沒變）：殼完全不碰 client，App 看到的和沒按過一樣。`handled = 0` 但有 `commit`：先套用再回傳 `false` 讓 App 處理這個鍵。例外是開啟「Shift + Enter 只確認組字」後，單獨以 Shift 修飾的 Enter 有送出文字時，殼改回傳 `true`（見 `keys-and-composition.md` §7.1）。
4. 候選：`candidates` 為空且沒有提示（英文段或圈選），或被「瀏覽器第一個字不顯示預測」隱藏（`docs/spec/prediction.md`）時，隱藏候選窗並清掉游標行快取；否則取游標所在行矩形（同一個 `preedit` 與游標的重複輸出重用上一次的答案，因為問 client 是同步 IPC；答案是 `nil` 時會再問，次數有上限，見 §8.3）交給候選窗。英文段開著時，候選窗的位置改以那一段的起點為準，並顯示一行提示（`docs/spec/english-mixed.md`）；圈選中也一樣，提示是「Return：加入自訂詞」。
5. 最後取出核心留下的語意校正工作交給執行器（`docs/spec/semantic-rerank.md`）。

**圈選加詞**（`docs/spec/keys-and-composition.md` §4.1.7；設定關著時沒有這一段的任何動作）：

- 選取範圍照舊送長度 0，不請 App 畫反白；圈到哪裡只看粗底線。取消圈選時文字與游標常常都沒變，所以第 2 步的比較含圈選的範圍，否則粗底線會留著。
- **結果的提示**：帶 `user_word_result` 的輸出套用之後，用英／中提示的同一個視窗（`ShiftHintPanel`，`docs/spec/keys-and-composition.md` §9.4）在這一行上方顯示結果，文字在 §4.1.7 的表（`MarkedWord.hint`），不含那個詞。時間也是 `SHIFT_HINT_SECONDS`，下一個按鍵提早收掉（放開 Shift 不算按鍵；之後換成「英」「中」的就不收）。客戶端給不出矩形時不顯示。
- **按住 Return 不放**：帶結果的輸出之後，Return 或小鍵盤 Enter 的重複事件（`NSEvent.isARepeat`）一律吃掉，不送核心也不給 App，到別的鍵或重新按下為止。只看按鍵、不看 session：按著時點到別的欄位，那裡也不會多出換行。
- **密碼欄**（安全輸入開著）：兩種提示都不顯示；核心本來就不加（`docs/spec/privacy.md` §5.1）。
- 「Shift + Enter 只確認組字」開著時，圈選中的 Shift＋Return 照樣是加入：殼照送給核心，輸出沒有 `commit`，組字留著。
- **圈選中改設定**：核心的設定幾乎都會取消圈選，包括只影響之後按鍵的那些（標點排列、半形符號、Ctrl 標點、空白鍵、選字鍵、候選窗方向、從游標右側選字）。平常這些設定的快照不套用，因為畫面沒有變；畫面上有圈選（`Shell.marking`）時一律套用（`Session.settle`），粗底線與提示跟著消失。不然看起來還圈著，下一次 Return 卻會送出。從不是擁有者的 session 按選單的開關時，圈選中也由擁有者顯示結果。
- 驗證：`UserWordMarkingShellTests`。`testEverySettingShowsWhatBecameOfTheMark` 對設定程式的每一個指令、`testNothingElseLeavesAMarkOnScreen` 對選單的每一項與其他外來的動作，比對畫面和核心的圈選是否一致；指令取自協定測試的清單，新增的設定會自己進來。`testNothingIsDifferentWithNothingMarked` 以固定的隨機按鍵比對開與關：沒有圈選時，送給客戶端、候選窗與提示的每一次呼叫都相同。

### 4.1 簡體中文輸出

`SimplifiedConverter` 從左至右比對 OpenCC `ver.1.4.2` 的 `TSPhrases.txt`，每個位置採最長相符詞組，找不到詞組時以 `TSCharacters.txt` 查單字。兩張表都取第一個候選，原樣內附，雜湊與授權見 `data/opencc/SHA256SUMS` 與 `LICENSES/data.md`。例如「乾隆乾燥」送出為「乾隆干燥」，「這個」送出為「这个」。未命中的字元原樣送出。

首次開啟時才載入兩張表。若啟動時偏好已開，首次送出時才載入。表留在行程記憶體，切換開關可重用。表讀取失敗時記固定錯誤訊息並照原文字送出。轉換只套在送出文字，組字、候選窗和預測列仍顯示繁體；核心、詞庫與前文讀取（`LeftContext`）不改動，因此開啟簡體輸出後送出至 App 的簡體文字若於下一句被讀回作前文，在繁體語言模型內不會命中對應繁體詞，屬刻意取捨。

驗證：`SimplifiedConverterTests`（`testLongestPhraseWinsAndUsesFirstCandidate`、`testBundledTablesPreferPhrasesAndConvertSingleCharacters`、`testUnmappedScalarsAndEmptyStringPassThrough`、`testInvalidOrMissingTablesThrow`）、`ShellTests.testSimplifiedOutputConvertsCommitsAfterTraditionalCandidates`、`ShellTests.testSimplifiedOutputFallsBackToOriginalWhenTablesMissing`。打包由 `scripts/bundled-data-macos.txt` 列出兩份表與授權檔，`scripts/check-app.sh` 核對 bundle 內的 SHA-256 與授權檔內容。

## 5. 聊天／書面的判斷

### 5.1 判斷函式

`Shell.profile(bundle:mode:overrides:)` 是決定聊天或書面設定的**唯一**地方：

- 模式 `chat` → 聊天，`formal` → 書面。
- 模式 `auto`：bundle ID 是 nil 或空字串 → 書面；`overrides` 有這個 bundle → 用它；否則在內建聊天 App 清單（`Shell.chatApps`）就是聊天，其餘書面。
- 內建聊天 App：`com.hnc.Discord`、`jp.naver.line.mac`、`com.apple.MobileSMS`、`com.tinyspeck.slackmacgap`、`ru.keepcoder.Telegram`、`com.tdesktop.Telegram`、`net.whatsapp.WhatsApp`、`com.facebook.archon`。
- 結果以**列舉**（聊天 0、書面 1）傳給核心（`shanjie_engine_set_profile`）；bundle ID 不傳給核心、不寫日誌。

呼叫時機：`activate`、組字擁有者改變（`handle` 的 `claim()` 成功時）、選單切換之後（§5.3）、設定視窗改切換方式或移除 App 之後。

### 5.2 儲存

- `ProfileModeStore.profileMode: String?`，UserDefaults 鍵 `profileMode`，值 `auto`／`chat`／`formal`；沒設過或不是這三個值都當 `auto`。
- `AppProfileStore`：讀出**原始值**（`object(forKey: "appProfiles")`），寫入收 `[String: String]`（空的就刪鍵）。鍵 `appProfiles`，值是 bundle ID → `chat`／`formal`；整份是一個頂層鍵，不用 key path（bundle ID 有點）。
- `AppProfiles.parse(_:)` **逐項**過濾：根不是 dictionary → 空；只留鍵是 1–255 位元組（UTF-8）的字串、值是字串 `chat` 或 `formal` 的項目（長度上限和 §9.4 `removeAppProfile` 是同一個常數：更長的項目列得出來卻移不掉），其他略過且不影響有效的項目（不能整份 `as? [String: String]`：一個壞值會讓整份變 nil，下一次寫入把有效設定也蓋掉）。筆數不設上限：讀的時候少收一個，下一次寫入就永久消失（設定視窗列幾個見 §9.4）。略過的項目在下一次寫入時消失。這條路徑沒有 `as!` 或強制解包。
- `Shell.init` 兩個 store 都必填、沒有預設值；值在 init 時讀進快取，之後只經過 `Shell` 的 setter。輸入法執行中用 `defaults` 手動改的值不會被讀到，下一次切換會蓋掉。
- `appProfiles` 只存和內建判斷不同的 App：`Shell.setAppProfile` 在新值等於內建判斷時移除該項，所以同一個 App 按兩次回到沒有個別設定。

### 5.3 選單與設定視窗的切換

- 選單項目「這個 App 用聊天設定」（固定字串，不含 App 名稱）：勾選＝這個 client 目前的結果是聊天；client 的 bundle ID 是 nil 或空字串時不顯示；模式不是 `auto` 時顯示成反灰（勾選照強制的設定）。按下去存的是目前結果的相反，然後走 `claim()` 再 `applyProfile()`（`set_profile` 重算組字並回傳快照），最後發 `didChangeSettings`。必須先 `claim()`：`applyProfile()` 沒有擁有者檢查，只呼叫它會把別的 App 的組字重算後送進這個 client。
- 設定視窗改「切換方式」或移除一個 App（設定程式送 `set(profileMode)`／`removeAppProfile`，輸入法的 `SettingsHost` 呼叫和選單相同的 setter，§9.4）：`Shell` 存下、發 `didChangeSettings`，並對目前的組字擁有者（有的話）重設 profile；擁有者本來就擁有組字，不需要 `claim()`。
- 「個別設定的 App」清單的畫面見 §9.3。

### 5.4 隱私

- 只有使用者在選單上切換過的 App，其 bundle ID 才存在 App 自己的 UserDefaults（`appProfiles`，值只有 `chat`／`formal`）；其他 App 的 bundle ID 不存。照舊不傳給核心、不寫日誌。
- 「清除選字記憶…」不清這份清單（它是設定，不是學習資料）；它和其他偏好一樣會被 Time Machine 備份（「不要備份選字記憶與自訂詞」只管學習資料夾）。
- `appProfiles` 不影響學習的暫停條件：`learningPause` 只看安全輸入、寫死的密碼管理器清單與取不到 bundle ID（`docs/spec/learning.md`），不讀這份清單（密碼管理器被設成聊天，照樣暫停學習）。
- `didChangeSettings` 是程序內的 `NotificationCenter` 通知，沒有 `userInfo`。

### 5.5 驗證

`ProfileChoiceTests`：`testProfileTable`（三種模式 ×（內建聊天 App、其他 App、nil、空字串、其他 App 設成聊天、內建聊天 App 設成書面））、`testMenuSwitchChangesTextEditToChatAndDiscordToFormal`、`testForcedModes`、`testSwitchMidCompositionRecomputesAtOnce`、`testMenuItemPositionCheckAndAvailability`、`testPressingTwiceLeavesNoEntry`、`testUnsetOrUnknownProfileModeIsAuto`、`testParseFiltersEntryByEntry`、`testStoredProfileModeAppliesFromTheStart`、`testStoredAppProfilesApplyFromTheStartAndSurviveTheNextWrite`（init 必須讀 store；壞項目共存時有效項目留下；下一次寫入不把存檔蓋掉）、`testSwitchInAnotherSessionCommitsTheOwnersCompositionToItsOwnClient`、`testWindowChangesReapplyToTheComposingOwner`、`testPickerWritesTheStoreAndPosts`、`testListFollowsTheMenuAndRemoveDropsOne`。

## 6. 日誌規則、自測與命令列

### 6.1 日誌規則（R2）

- 日誌只用 `os.Logger`（subsystem `com.nyanako.inputmethod.shanjie`，category `shell`），訊息**只能是靜態字串與 C ABI 回傳碼**；不得內插任何其他值（含 keyCode、`ch`、游標位置、數量、路徑、bundle ID、組字、候選、送出內容）；不得用 `.public`，也不得用雜湊遮罩。不用 `print`、`NSLog`、`debugPrint`、`dump`。實際只用 `.error`（失敗碼）、`.notice`（標點表不可用；載入模式的 `ASSET-MODE` 行，八種組合各是一個靜態字串，§2.1）與 `.debug`（「input mode switched」）。回傳碼用預設隱私內插（整數預設公開）。
- 例外一處：client 呼叫丟出例外時（§2.4），`main.swift` 的 `ClientExceptionLog` 以 `.error` 記一行 `client call raised: <函式名稱> <例外名稱>`，兩個值都用 `.public`。函式名稱是 `ShanjieObjC` 裡的編譯期字串。例外的 `reason`、`userInfo` 與 `description` 可能帶著文字、路徑或 bundle ID，`ShanjieObjC` 不讀也不傳出來。
- 當機報告：`fatalError`、`precondition` 不內插任何值；禁用 `try!`；裝著輸入文字的型別不是 `Error`，也不實作 `CustomStringConvertible`／`CustomDebugStringConvertible`。
- 命令列模式的錯誤訊息用 `StaticString` 加數字寫到 stderr，型別上就不能內插輸入。候選窗、設定視窗（設定程式整個程序）與兩個程序之間的 pipe 都不記任何日誌；輸入法只在設定程式異常結束、或送來解不開的內容時各記一行固定文字（§9.4）。
- 系統框架在輸入法程序裡自己記的 Debug 訊息（例如 LaunchServices 的前景 App 通知）不在這條規則內；規則管的是善解自己的 subsystem 與程式。

驗證：`LogTests.testShellLogsNothingButStaticTextAndCodes`。

- 另起 `/usr/bin/log stream --level debug --style ndjson`，predicate 只依測試行程的 PID 過濾；同時擷取測試行程自己的 stdout／stderr（有 stderr 的行程裡，`NSLog` 與 `print` 只寫到 stderr／stdout，不進 unified log）。
- 起始標記：殼同一個 Logger、同一個 subsystem、以 `.public` 記一個標記，輪詢到它才開始負向動作；10 秒沒看到就判失敗（擷取沒接上）。結束標記同理，不同的標記，兩者都出現測試才有效。
- 負向動作（各帶一個隨機 nonce）：打字送出標記句、回傳碼非 0 的路徑、資料目錄路徑含標記時建引擎失敗、假 client 的 bundle ID 含標記時切換設定、`deactivate`、用帶標記的 bundle ID 按兩次 `toggleAppChat`、再用 `SettingsModel` 改模式並移除該 App。
- 斷言：擷取結果不含任何負向標記（送出的漢字、注音 preedit、按鍵字元序列、bundle ID、路徑），殼的 subsystem 輸出裡沒有 `<private>`；正向對照：殼自己的錯誤訊息必須出現。擷取期間 XCTest 的 issue 先扣住，擷取結束才記錄，免得失敗訊息把句子帶進擷取內容。

### 6.2 命令列參數

可執行檔只接受：沒有參數（以輸入法身分執行）、剛好 `install`、剛好 `--selftest`。其他參數一律印 `usage: shanjie [install | --selftest]` 並以 64 結束，沒有任何副作用。輸出都是固定文字，不含路徑、bundle ID 或輸入。

`install` 透過 `ShanjieInstall` 註冊輸入來源，行為與結束碼見 `docs/spec/install-and-update.md`。

### 6.3 自測

`shanjie --selftest`（`ShanjieKit/Selftest.swift`）：從 `Resources/` 建引擎並檢查，全部通過才 exit 0。不呼叫 TIS、不寫檔案或 UserDefaults、不建 `NSApplication` 或 IMK server；只往 stderr 寫固定訊息與回傳碼。檢查依序：

1. 不帶詞包的引擎，標準排列載入 LM；在聊天與書面設定下打 dev302 第 31 列（`ㄅㄧㄢ ㄐㄧㄥˋ ㄉㄜ˙ ㄓㄢˋ ㄕˋ ㄩㄝˋ ㄌㄞˊ ㄩㄝˋ ㄐㄧㄣˇ ㄓㄤ`），皆得到 `邊境的戰事越來越緊張`（有統一 `trigram.sjt3` 才是「戰事」，無表時為「戰士」，擋得到缺表）。
2. 帶詞包（動漫與遊戲、資訊與 AI、迷因與實況用語、美妝與保養，和殼出貨時一樣）的引擎重做 1，再要求 `ㄏㄨㄣˋ ㄉㄨㄣˋ ㄓ ㄓˋ` 得到 `混沌之治`、`ㄧㄥˊ ㄇㄨˋ ㄅㄠˇ ㄏㄨˋ ㄑㄧˋ` 得到 `螢幕保護器`、`ㄧㄢˇ ㄒㄧㄢˋ ㄧˋ ㄅㄧˇ` 得到 `眼線液筆`、`ㄊㄞˊ ㄨㄢ ㄋㄢˊ ㄅㄛ ㄨㄢˋ` 得到 `台灣難波萬`；詞包缺檔、壞檔或沒生效都失敗。
3. 載入小模型：homophones 第 10 列（`ㄓㄥˋ ㄈㄨˇ ㄐㄩㄝˊ ㄉㄧㄥˋ ㄈㄟˋ ㄓˇ ㄓㄜˋ ㄒㄧㄤˋ ㄐㄧㄡˋ ㄍㄨㄟ ㄉㄧㄥˋ`）語意校正開時得到 `政府決定廢止這項舊規定`、關時得到 `政府決定廢止這項就規定`。（`colloquial.sjlm` 自 v1.4.0 起退役，自測不再載入常談表。）
4. 開中英混打，打 `rust` 加空白，組字區剛好是一個英文 token `rust`（無候選、沒有開著的英文段）。

選擇這幾列的原則：每一列要在「該載入的檔」有或沒有時給出不同的答案，所以缺檔、壞檔不會悄悄通過；模型或解碼改變導致答案變化時，換另一列（常數 `row31Standard`、`rerankRowStandard` 附有量測方式）。按鍵字串用空白代表第一聲，測試另從注音獨立推出同一串並斷言相同。

沙盒：bundle 在沙盒裡，第一次執行 `--selftest` 時系統會建立那個 bundle ID 的 container；出貨 ID 的第一次執行還會把學習資料搬進去。所以本機只對拋棄式 ID 的 bundle 跑（`make selftest-bundled`，bundle 在 `build/selftest/善解（開發版）.app`），出貨 ID 的 selftest 只在 CI 跑。

驗證：`SelftestTests`（`testPassesWithTheFullResources`，以及缺詞包、缺 IT 詞包、缺美妝詞包、缺迷因詞包、壞詞包、壞美妝詞包、壞迷因詞包、缺小模型、壞小模型、缺模型、缺 `classes.sjc`、缺 `trigram.sjt3`、壞 `trigram.sjt3`、缺詞庫、非模型檔各一個失敗案例；`lastFailure` 讓測試分辨是哪一項失敗，載入被拒不等於句子錯）；`make selftest-bundled` 與 `scripts/check-app.sh` 在 CI 執行；把 bundle 裡的 `bigram.sjlm` 改名後 selftest 必須 exit 非 0。

## 7. 輸入選單

`IMKInputController.menu()` 每次呼叫都重建 `NSMenu`；項目由 `Session.menu`（`ShanjieKit`，`MenuEntry` 陣列）產生，App 只把它轉成 `NSMenuItem`：一般項目是 `NSMenuItem(title:action:keyEquivalent:)`，小標題是 `NSMenuItem.sectionHeader(title:)`，分隔線是 `NSMenuItem.separator()`（都是系統原生元件；`sectionHeader` 從 macOS 14 起有，App 最低 macOS 14）。每個動作有**獨立的 selector**（IMK 呼叫時 `sender` 不一定是 `NSMenuItem`，也不看 `sender`）；沒有動作或 `enabled == false` 的項目不設 action，所以選單把它畫成反灰，勾選狀態照顯示。

項目依序（括號是出現條件）：

| 項目 | 動作 | 說明 |
|---|---|---|
| 學習已暫停（安全輸入）或（此 App） | 無 | 學習被暫停時才有，見 `docs/spec/learning.md` |
| 目前：中文 或 目前：英文 | 無 | 單按 Shift 切換中英開著時才有；這個 client 的下一個按鍵會遇到的中英狀態（`Session.englishState`）：它是組字擁有者時就是 `engineAscii`，不是時取它的 App 的狀態（讀不到 bundle ID 時用 `knownBundle`，`docs/spec/keys-and-composition.md` §9.2）。只看單按 Shift 的狀態，不反映 Caps Lock。只顯示、不能點；驗證是 `ShiftToggleSessionTests` 的 `testTheMenuShowsTheStateOfThisApp`、`testTheMenuFollowsTheEngineAfterAnActivationWithoutABundleID` |
| 標準鍵盤、倚天鍵盤、雙拼、漢語拼音 | `layout` | 互斥打勾；`selectLayout` 原地換引擎的排列（§2.1）並存偏好（`"standard"`／`"eten"`／`"flypy"`／`"pinyin"`）；選目前的排列不動引擎與組字，仍寫一次偏好 |
| 簡體中文輸出 | `toggleSimplifiedOutput` | 預設關，鍵 `simplifiedOutput`；選單、善解設定「選字」頁與 ⌃⌘G 共用同一偏好，各排列都可切換 |
| 避免把敏感字詞排在前面 | `toggleDemote` | 預設開，鍵 `demoteSensitive` |
| 即時預測 | `togglePrediction` | 預設開，鍵 `prediction` |
| 可省略韻母 | `toggleAbbreviation` | App 傳 `Shell.shipsAbbreviation`（true），顯示、預設關；預測關閉、雙拼或漢語拼音排列時反灰（仍顯示勾選狀態） |
| 中英混打（實驗） | `toggleEnglish` | 預設開，鍵 `english`；倚天與漢語拼音排列時反灰（標準與雙拼排列可用） |
| 語意校正 | `toggleRerank` | 預設開，鍵 `rerank`；敏感字詞降權關閉或小模型沒載入時反灰 |
| 分隔線、小標題「已開啟的詞包」、每個詞包一行、分隔線 | 無 | 引擎實際載入的詞包，每個一行、不能點；小標題把它下面到分隔線為止的項目歸成一組，所以前後各一條分隔線（選單其他地方沒有分隔線）；都沒載入就整段（含分隔線）不出現；詞包的開關只在設定視窗 |
| 這個 App 用聊天設定 | `toggleAppChat` | §5.3 |
| 有新版本 X，按此更新… | `installUpdate` | 只在已知有新版本時出現，檢查中反灰；見 `docs/spec/install-and-update.md` |
| 善解設定… | `openSettings` | 開設定視窗（§9） |
| 自訂詞… | `openUserWords` | 開設定視窗的「選字記憶」頁並直接打開自訂詞的清單（§9.3）；設定視窗已經開著時也一樣 |
| 清除選字記憶… | `clear` | 走確認視窗（下） |
| 不要備份選字記憶與自訂詞 | `excludeBackup(Bool)` | 對學習資料夾設 `isExcludedFromBackup`（兩個檔都在裡面）；要設的值在建選單時決定，兩個值各有自己的 selector |
| 選字記憶無法存檔 | 無 | 只在核心回報寫入失敗或資料夾開不了時出現 |

- 影響核心選字的開關在擁有者組字中切換：核心重算並回傳快照，擁有組字的 session 立刻顯示（例如「搞完這波」與「睪丸這波」之間馬上變）；不是擁有者的 session 按選單不改別人的組字（圈選中例外，§4）。
- 簡體中文輸出從下一次送出起使用目前設定（§4.1）。組字中切換時，組字和選字位置照舊。引擎就緒後，⌃⌘G 在送進核心前以 ANSI 實體鍵碼 5 且修飾鍵集合（取 Control／Command／Option／Shift 交集，忽略 Caps Lock）恰為 Control＋Command 辨識並吃下，長按重複事件也吃下，每次按下只切換一次。有游標位置時顯示「簡體中文輸出：開」或「簡體中文輸出：關」。
- 項目標題都是固定字串（不含 App 名稱、路徑或數量）。
- **清除選字記憶…**的視窗是 `NSAlert`，不用 `runModal`（會讓輸入法在視窗開著時停止服務其他 App），按鈕的 target／action 回呼。「取消」排第一個、是預設鈕（Return），「清除」標為破壞性。輸入法是 agent app（`LSUIElement`）：開窗時記下前景 App，`NSApp.activate()`，視窗層級 `.modalPanel`，置中；按下按鈕後把焦點還給記下的 App（後續的失敗視窗開著時不還）。清除失敗另開一個「清除選字記憶失敗」視窗，不假裝完成。同時只開一個。

驗證：`ShellTests` 的選單與偏好案例（`testMenuSelectionCommitsSwitchesAndStores`、`testStoredEtenLayoutAppliesFromTheStart`、`testMissingOrInvalidLayoutIsStandard`、各開關的 `…MenuItemTogglesStoresAndSurvivesRestart`）、`FlypyShellTests`（`testMenuAndSettingsModelExposeFlypyAndDisableZhuyinOnlyToggles`、`testFlypyTypingSpaceCommitAndEnterRawAscii`、`testFlypyRerankWaitRules`、`testFlypyTrailingCompletionPhrasePrefixAndBrowserSwitchInShell`、`testFlypyEnglishMixedRunSetAsciiMixedWordsAndRawCandidatesInShell`）、`PinyinShellTests`（`testMenuAndSettingsModelExposePinyinAndDisableUnsupportedTogglesPreservingValues`、`testPinyinTypingSpaceCommitAndEnterRawAscii`、`testPinyinRerankWaitRules`）、`SettingsTests.testMenuHasTheSettingsItemBeforeClear`；詞包那一段：`ShellTests` 的 `testPackLineNamesTheLoadedPacks`、`testPackLineNamesTheBeautyPackInSettingsOrder`（含位置緊接「語意校正」），都經過檢查整段形狀的 `packLines`（一個小標題、前後各一條分隔線、詞包行不能點也不打勾；沒有詞包時選單裡沒有分隔線）。不合法的排列偏好（不存在、空字串、大小寫不同、`zhuyin`、完整模式 ID）一律當標準。

「簡體中文輸出」驗證：`ShellTests.testSimplifiedOutputMenuItemTogglesStoresAndSurvivesRestart`、`ShellTests.testSimplifiedOutputHotkeyIsConsumedWithoutChangingComposition`。

## 8. 候選窗

候選窗是自建的：IMK 的 `IMKCandidates` 用自己的字級畫整格文字、字型被忽略（名稱無法比標點小）、公開 API 沒有展開成網格，私有的 `IMKCandidate` 在實機上只畫出空框。改用 `NSGlassEffectView`（macOS 26 起公開），在一個不搶焦點的 `NSPanel` 裡畫 Liquid Glass。macOS 26 以前沒有它，`makeGlass()` 改交 `FallbackGlass`：`NSVisualEffectView`，材質與設定視窗的背景相同（`SettingsWindowStyle.backgroundMaterial`，在 `ShanjieSettingsKit`，兩個程序共用；`.behindWindow`、`.active`），圓角用可伸縮的遮罩圖，色調是內容後面的一層色塊；它和 `NSGlassEffectView` 都照協定 `GlassSurface`（`contentView`、`cornerRadius`、`tintColor`），面板只透過這三個屬性用玻璃。

### 8.1 視窗與資料流

- `CandidatePanelAdapter`（App target）實作 `ShanjieKit` 的 `CandidatePanel` 協定；`Shell` 只持有協定，測試用 `FakePanel`。它只顯示、不收按鍵：按鍵一律由 `handle` 送進核心。
- `NSPanel`：樣式 `[.borderless, .nonactivatingPanel]`、`isOpaque = false`、背景透明、有陰影、層級見下一項、`canBecomeKey`／`canBecomeMain` 都是 false、`hidesOnDeactivate = false`（輸入法是 agent app，從不是 active app）、`isReleasedWhenClosed = false`。內容是 `NSGlassEffectView`，其下**一個翻轉座標的內容 view 在整個生命週期不換**；換內容、改視窗大小或重排視窗順序會讓玻璃的光暈閃爍，所以選取移動只更新既有的格子、捲動只換進出的那一排。
- **層級**：`PanelLevel.above(client:)`＝`max(popUpMenu + 1, client 視窗層級 + 1)`，上限 `maximumWindow`。client 層級來自 `IMKTextInput.windowLevel()`（`TextClient.windowLevel`），答不出來就用 `popUpMenu + 1`（McBopomofo 的值）。這樣把搜尋框放在 `.screenSaver`（1000）之類高層級的啟動器、浮動視窗，不會蓋住候選窗；`IMKCandidates` 與 macSKK 也是放在 client 層級 + 1。這個值是同步 IPC，面板開著時只問一次（`Shell.levelCache`，跟 `lineCache` 一起在面板隱藏時清掉；另一個 session 取得擁有權時也清掉，留著的預測列不會把上一個 client 的層級帶過去）；每次 `show` 都帶上，面板只在值變了才寫 `window.level`（寫入會重排視窗順序，玻璃光暈會閃）。英/中提示（keys-and-composition.md §9.4）用同一個算法，每次顯示各問一次。
- 深淺色跟著 client 的外觀（§2.3），沒有就跟系統；強調色用 `NSColor.controlAccentColor`。
- `CandidatePanel.show(candidates, notes, selected, columns, first, total, vertical, keys, lineRect, appearance, glassTint, level)`：`notes[i]` 是候選旁的小字名稱（目前只有標點有）；`columns` 為 0 是收合的一列、大於 0 是展開網格的欄數；`first`、`total` 是 `candidates[0]` 在整份清單的位置與清單長度（捲動指示用）；`vertical` 是核心輸出的 `candidate_vertical`（0 橫排、1 直排候選窗、2 直排預測列）；`keys` 是核心輸出的 `candidate_keys`（0 編號畫 1–9、1 畫 A S D F G H J K L）；`glassTint` 每次顯示都套用，0 也套用；`level` 是上一項算出的層級。面板只畫被告知的東西，不讀任何設定。
- 輸出到面板的流程：`Session.apply` → `Shell.showCandidates`（記下 `shownVertical`、`candidateSelected`，名稱由標點名稱表查，只有完整等於一個標點才有名稱）→ `panel.show`。`hide()` 時一併結束進行中的動畫並清空內容。晚到的行矩形走 `panel.move(lineRect:)`，只改位置（§8.3）。
- **滑鼠點選**：格子回報它在最後一次輸出裡的位置 `i` → `Shell` 的 `panel.onSelect` → `Session.candidateSelected(at:)`：只在這個 session 是擁有者、引擎存在、畫面上不是提示（英文段或圈選）時動作；先取樣選字記憶的閘門（和按鍵一樣），再呼叫 `shanjie_engine_pick(i)`，核心走和 Enter、數字鍵同一個 `choose()`（學習與固定詞的語意完全相同）並檢查範圍；回傳碼 2（候選沒開或超出）只記碼、不改狀態，其他非 0 走 §2.2 的失敗路徑。預測列也能點（不論有沒有進入）。點選不得直接 `insertText`。
- 不變的行為：候選窗不收按鍵；擁有者、`deactivate`、安全輸入的規則照 §2.2。

### 8.2 橫排候選列的版面

數值取自蘋果注音同比例截圖（1x 螢幕，1 px = 1 pt）的量測；沒有量到的是第一版估值，名稱註明。

| 項目 | 值 |
|---|---|
| 候選列高度 `barHeight` | 28 pt；圓角 = 高的一半。蘋果的列量到 30 pt（上緣到下緣）；view 高 28 時我們量到 30（view 外上下各多約 1 pt，原因沒量），30 時量到 32 |
| 反白膠囊高 `capsuleHeight` | 24 pt，圓角 = 高的一半，在列中垂直置中；蘋果單字格寬 37 pt、標點格寬 84 pt |
| 膠囊左緣距列左緣 `barInset` | 3 pt |
| 格距 `cellSpacing` | 2 pt（蘋果單字格每格 41 pt 對 37 pt 的膠囊；我們的格子量到比蘋果寬 2 pt，所以扣 2） |
| 格內：號碼左緣 `numberLeading` | 4 pt（蘋果量到號碼墨跡距膠囊左緣 5 pt） |
| 號碼 → 候選字 | 6 pt |
| 候選字 → 名稱 | 6 pt |
| 最後一個字串 → 膠囊右緣 `trailing` | 7 pt |
| 字級 | 候選 16 pt、號碼 9 pt、名稱 12 pt，都是系統字型。漢字墨跡約 0.88 em，所以 16 pt 得到蘋果的 14 pt 墨跡；名稱 11 pt 時「全形逗號」只有 42 pt 墨跡（蘋果 46），12 pt 才對 |
| 顏色 | 號碼與名稱 `secondaryLabelColor`，候選 `labelColor`；選取的格子是強調色膠囊、裡面的字全為白色 |
| 展開記號 | 列尾一條 1 pt 寬、18 pt 高的 `separatorColor` 細線（距記號區左緣 2 pt）加 SF Symbol `chevron.down`（11 pt、medium、`tertiaryLabelColor`，距記號區左緣 3 pt）；記號區寬 `chevronArea` 28 pt。只是顯示，點它不會展開（展開靠 ↓）。英文段提示和網格沒有這個記號 |

- 格子（`CandidateCell`，`ShanjieKit/CandidateCells.swift`）一格一個 view，號碼、候選、名稱用 `NSAttributedString` 量寬並在 `draw(_:)` 自己畫；沒有名稱的格子不留名稱的空間。量出的寬度向上進位到裝置像素，用**所有螢幕中最高的**縮放倍率（AppKit 的文字欄位也是這樣進位）。
- 數字顯示：橫排的格子全部顯示號碼 1–9；網格只在選取所在那一排顯示（其他排保留號碼的空間但不畫，所以上下對齊）；預測列未進入時沒有選取，第一格的號碼位置畫 Tab 鍵符號 `⇥`（U+21E5），表示 Tab 進入預測列，進入後它變成選那一格的鍵（「1」或「A」）。橫排第一格的號碼至少留「1」與 `⇥` 兩者較寬的空間，所以進入與離開預測列時第一格不變寬。編號照核心輸出的 `candidate_keys`（`docs/spec/keys-and-composition.md` §4.1.6）畫 1–9 或大寫的 A S D F G H J K L（`CellMetrics.label`；小寫的 g、j 有下伸，9 pt 時不好認），下文的「號碼」包含這兩組；未進入的預測列一律是 0。橫排每一格的寬度照自己的號碼，所以編號是數字時，進入與離開預測列時候選字都不會移動；編號是字母時，進入後字母和原本留給數字的寬度不同，整列重新排一次，右邊的格子會移動幾 pt（九格時最多 3 pt，2x 螢幕，由量到的字寬算出）。
- 無障礙：每格是 `button` 角色，label 是候選本身、有名稱時加上名稱，選取的格子設為已選取。選取的候選由報讀念出來；未進入的預測列與提示不在無障礙樹裡（§8.8）。
- 英文段提示（一行小字「空白：英文斷開」）與圈選中的提示（「Return：加入自訂詞」）用同一個面板、預測列的方向（橫排 0、直排 2），沒有號碼的空間、沒有展開記號、沒有反白；點它不選任何東西。見 `docs/spec/english-mixed.md` 與 `docs/spec/keys-and-composition.md` §4.1.7。

### 8.3 位置

**哪些行矩形能用**（`LineRect.usable(_:screens:)`，純函式）：不能用的當成 client 沒有回答。四個條件都要成立：

- 原點與寬高都是有限數。NaN 或無限大的座標會讓 AppKit 在設定視窗位置時丟例外；`NSRect.null` 也在這裡擋掉。`NSRect.infinite` 的四個值都是有限數，另外用 `isInfinite` 擋。
- 原點不是 (0, 0)：client 沒有答案時，傳進去的矩形原封不動。只有 x 或只有 y 是 0 可以用。
- 高度至少 1 pt、寬度不是負的。寬度 0 是正常的插入點。
- 原點在某個螢幕的 frame 往外 64 pt 之內（含邊界，所以右緣的游標可以用；另一個螢幕的負座標也可以）。沒有任何螢幕時不看這一條。

**問哪些索引**（`LineRect.indexes(cursor:length:)`）：游標前一個字、再往前兩個字，最後是索引 0（組字區開頭），重複的不問，所以最多 4 個（`LineRect.maxIndexes`）；問到能用的就停。每問一個索引都是一次同步 IPC，不能隨組字長度增加。

**沒有答案時再問**：有些 client 可能在處理按鍵的當下還沒排好版。拿到 `nil` 時照樣先顯示（位置見下面的 `nil` 規則），再補問：

- 同一個組字、同一個位置（候選窗是游標，提示是英文段或圈選的起點）總共最多問 3 次（`Shell.lineAsks`、`Shell.lineAsksMax`）：輸出當下一次，這個事件處理完一次，再 50 毫秒後一次。候選窗與提示問的是同一個位置時，共用次數與答案。組字或位置改變才重新算次數。
- 期間有新的輸出（例如選字移動）就作廢排好的補問，次數沒滿時由新的輸出當場問。拿到答案之後，選字移動不再問；次數用完後也不再問。
- 補問觸發時、以及同步 IPC 回來之後，各核對一次：`applyGeneration` 沒變、自己還是擁有者、那份沒有答案的紀錄還在（候選窗隱藏時會清掉）。有一項不符就放棄。
- 補問到的位置只用 `CandidatePanel.move(lineRect:)` 移動面板，不重新呼叫 `showCandidates`，因為後者會提早結束預測列的等待（§14.3）。展開或收合的動畫進行中時，直接結束在新位置。
- 英文段與圈選的提示（`Shell.hintAnchor`）用同一套規則；問到之後，起點不變就一直沿用（`docs/spec/english-mixed.md` §4.6）。
- 沒有組字的符號選單用 `caretRect()`，不補問。

64 pt、4 個索引、3 次與 50 毫秒都是推估，沒有量測依據；哪些 App 真的會晚一點才答得出來也沒有量過。

`PanelPlacement.topLeft(line:last:size:sideHeight:alignOffset:screens:main:)` 是純函式（座標為 AppKit 的左下原點）：

- 左上角放在行矩形下方 `gap` = 6 pt（和蘋果同比例對照：我們的列在同一個組字行下比蘋果高 2 pt，6 才對齊；上方放置用同一個值，蘋果在那裡的值沒量）；水平往左偏 `alignOffset`，讓第一個候選字和組字區的字左緣對齊（橫排 `alignOffset` = `barInset` + 第一格的 `candidateMinX`；直排 = `sideInset` + 第一格的 `candidateMinX`）。
- 下方放不下（`top - sideHeight < visibleFrame.minY`）就改放到行的上方；右邊超出就往左移，左邊超出就貼齊左緣；上緣夾回 `visibleFrame`。
- 用哪個螢幕：frame 包含行矩形原點的那個，找不到用主螢幕。上下的判斷用 `sideHeight`（沒給就是面板自己的高度）；高度隨輸出變的面板（直排預測列）傳它最高的高度，才會停在行的同一側，左上角仍依實際高度算。
- 行矩形是 `nil`：用上一次收到的行矩形，依這一次的面板大小重算（記的是行位置、不是面板左上角，因為左上角隨面板大小而變）；記住的行矩形原點不在任何螢幕的 frame 裡（螢幕拔掉了）時這次不用它（記住的值保留）；兩者都沒有時放在主螢幕 `visibleFrame` 的左下角，不記住。
- 第一個候選是多字詞（例如游標在句尾時的「你好」）時，對齊的是游標前一個字，所以詞的第一個字落在組字區最後一個字底下。

驗證：`PanelPlacementTests`（`testBelowTheLineAlignedToTheText`、`testNoRoomBelowGoesAbove`、`testRightEdgeMovesLeft`、`testLeftEdgeSticks`、`testUsesTheScreenThatHoldsTheLine`、`testNoLineUsesTheLastLine`、`testLastLineOnNoScreenIsDropped`、`testNoLineAndNoLastGoesBottomLeftOfMain`）、`LineRectTests`（矩形案例表、索引與次數上限）、`LineAskTests`（補問、作廢與提示）。`CandidatePanelAdapter.move` 在真視窗上的效果只能實機看。

### 8.4 展開成網格

核心在候選開著時按 ↓ 展開（`candidate_columns` 一律 9，一排就是收合時的一頁；展開時收合的那一頁固定在最上面；可見 5 排，更多的捲動；往上捲到第 0 排再按 ↑ 才收回）；按鍵規則見 `docs/spec/keys-and-composition.md`。面板的處理：

- **欄寬**（`GridLayout.layout`，純函式）：每個格子保有自己的內容寬度；一欄的寬度是它在可見各排裡最寬的格子，展開當下算出，之後**只增不減**（收回、關閉或隱藏後重算），所以捲動不會讓整片左右跳。格子 x 與網格總寬只能來自這個函式。總寬 = 各欄寬 + 欄距（`cellSpacing`）+ 左內距 `barInset` + 右邊 `barInset` + 捲動軌道 `scrollGutter`（9 pt）。第一排和收合時同一頁、同位置，除非下面某一排在某一欄的格子比第一排寬，那一欄才變寬，第一排在它右邊的格子往右移。
- 網格幾何：列距 `gridRowPitch` 28 pt、上下內距 `gridInset` 5 pt、圓角 16 pt；高 = 5 + 排數 × 28 + 5。這些是第一版估值，沒有對蘋果截圖量過。
- 捲動指示：右緣的 5 pt 寬圓角細條（`scrollThumbWidth`），最短 12 pt，色 `tertiaryLabelColor`，位置與長度依可見排數佔全部排數的比例；`total` 大於可見候選數才有。
- **動畫**（`NSAnimationContext` 改視窗框與格子原點，系統預設時間曲線，不自訂彈性）：收合 → 展開 0.3 秒（第一排的格子從候選列的位置滑到網格欄位，視窗同時往下長出其餘各排）；展開 → 收回（第一排按 ↑）0.25 秒（視窗往上縮，回到候選列的字從網格位置飛回，其餘的字留在原位、被縮小的視窗裁掉，動畫結束才移除，期間不收滑鼠）；網格開著時某一欄變寬 0.2 秒；關閉（Esc）沒有動畫。動畫跑著時又來一次 `show` 或 `hide`，用時間 0 的動畫群組把視窗與每個格子放到最終位置來取代進行中的動畫（這個取代的行為是依 AppKit 的 `animator()` 語意寫的，沒有用錄影驗證）；動畫跑著而只有選取移動時，不打斷它。
- 只有選取移動、其他都不變（候選、名稱、`first`、`total`、欄數、編號是哪一組）時（`CandidateCells.Update.inPlace`：每一格都留下、沒有新建也沒有移除），只更新既有格子的選取與號碼，不重建視窗。

### 8.5 格子的重用

`CandidateCells`（`ShanjieKit`）決定下一次輸出時哪些舊格子留下、哪些新建、哪些移除，並照決定套用；面板只把回報的 view 加上或移除並放到位置，自己不建格子、不記點選位置：

- 同一模式（欄數相同、直排規則相同、有無號碼相同、號碼是同一組）下，新輸出裡「整份清單的位置、文字、名稱、號碼」都相同的格子留下並更新選取、號碼是否顯示與位置；所以網格捲動一排時，留在畫面上的格子重用，只新建進來的那一排、移除離開的那一排（可見 5 排共 45 格時留下 36 格）。
- 直排（`renumber`）改成「候選與名稱相同就留下」，並換上新號碼（一次捲動一列時九格留八格）；直排的號碼佔固定寬度 `numberSlot`（1–9 與 `⇥` 在號碼字型下最寬者，2x 螢幕上量到 9 pt；字母最寬的「G」是 6.89 pt，放得進去，所以兩組編號共用這個寬度），否則系統字型的數字是比例寬度（9 pt 下「1」4.34 pt、「8」5.92 pt），候選字會隨列移動。
- 模式不同的格子不互相重用；格子點選回報的是「最新輸出裡的位置」。
- 橫排列尾的展開記號（`BarMark`：細線與箭頭）整個面板只建一次，之後只移動位置；`DecorSet.replace` 讓新舊兩組都有的 view 留在畫面上，不拿掉再放回。不能每次重畫都新建：AppKit 對每個在看得見的視窗裡顯示過的 `NSImageView` 會留下 4 筆 `NSKeyValueDependency`（約 0.6 KB），view 釋放後也不收回（macOS 26.6.2 與 27.2.1 都是），橫排幾乎每按一鍵就重畫（只移動選取時不重畫），行程會一直長大。`DecorSetTests.testLayingOutTheBarLeavesNoHeapBlocksBehind` 數 2,000 次重畫後還在用的 heap 區塊。

這種畫法的原因（量測）：離屏建 45 個格子、每格三個 `NSTextField` 並 `sizeToFit`，200 輪的 p50 約 10–15 ms、p95 約 18–84 ms（系統負載 17–20），網格每按一鍵都重建會超出每鍵多 2 ms 的預算；改成每格一個 view 自己畫字後 p50 2.2 ms、p95 4.3 ms。

驗證：`CandidateCellTests`（`testScrollingOneRowReusesThirtySixCells`、`testSelectionMoveInsideVisibleRowsReusesEveryCell`、`testChangingModeRebuildsEverything`、`testClickAfterScrollReportsPositionInTheNewOutputAndOneSelection`、`testIgnoredMouseTakesNoClick`、`testPassiveRowShowsTheTabGlyphOnTheFirstCell`、`testNumberSlotCoversTheTabGlyph`、`testEnteringTheRowReusesTheFirstCell`、`testTheCellsAreLabelledByTheKeysThatPickThem`、`testTheLettersNeedNoRoomOfTheirOwn`、`testInPlaceOnlyWhenNoCellMoved`、`testEnteringTheVerticalRowDoesNotMoveTheCandidates`、`testCellWidths`、`testWidthsAndInkMatchTheOldCells`）；`GridLayoutTests`（第一排最寬時第一排位置不變、下面一排較寬時那一欄變寬且右邊往右移、內容變窄時欄寬不變、只增不減、短的第一排不為空欄留位）；`DecorSetTests`；`ShellTests` 的網格與點選案例（`testExpandedGridReachesThePanelAndAClickPicksTheCell`、`testClickAfterScrollingCountsFromFirst`、`testClickByNonOwnerOrOutOfPageDoesNothing`、`testMouseClickPicksThroughTheCoreAndNeverInsertsDirectly`）。效能量測 `CandidateCellTests.testBenchmark` 只在 `SHANJIE_BENCH=1 swift test -c release --package-path macos --filter testBenchmark` 時執行。

### 8.6 直排

設定「候選窗方向」選直排時，候選窗與即時預測列都畫成一欄的直排；預設橫排。

#### 8.6.1 設定與方向的決定

- 偏好：`CandidateOrientationStore`（`ShanjieKit`，記憶體版供測試），UserDefaults 鍵 `candidateVertical`（Bool，沒設過是 false＝橫排）；`Shell` 持有並快取。
- 設定視窗「外觀」頁的分段控制「橫排／直排」，放在玻璃深淺之前；選單不加。核心 setter `shanjie_engine_set_candidate_vertical(engine, enabled, out)`（0 或 1，其他值回 2；回傳快照）在**每次建引擎**與設定改變時呼叫。
- **候選窗的方向在開窗時固定**：setter 只影響下一次開啟的候選窗（含標點候選），開著的窗（含展開的網格）照它開啟時的方向繼續，setter 回傳的快照和呼叫前相同。預測列沒有「開窗」的時間點（每按一鍵重算），每個輸出都照引擎當下的方向，正在顯示的預測列會換成新方向；但設定只能在設定視窗改，而設定視窗是另一個程序的面板，它成為 key window 時鍵盤焦點離開原本的 App、那個輸入 session 結束、組字被送出、面板收起（這一段是推論，沒量過），所以這條「換方向」路徑只有 API 與測試走得到。
- 輸出帶方向標記：`ShanjieOutput` 尾端的 `candidate_vertical`：0 橫排（或沒有候選）、1 直排候選窗、2 直排預測列（進入或未進入）。`CoreOutput.vertical` 與 `CandidatePanel.show` 都帶這個 0／1／2 的值；殼的 Page 鍵只看值是 1。

#### 8.6.2 核心的按鍵規則

直排候選窗的狀態是「整份清單、可見範圍的第一個 `first`、選取 `sel`」，可見範圍固定 9 個（不足就是全部）；輸出的 `candidates` 是可見範圍、`candidate_selected` 是在可見範圍裡的位置、`candidate_columns` 一律 0。開啟時 `first` 從 0 開始、選取 0。

- 1–9：選可見範圍的第 n 個（超出則忽略），關閉候選。
- ↓、→、空白鍵：下一個；選取在可見範圍最後一個時，可見範圍往下捲一個；已是整份清單最後一個時不動。
- ↑、←：上一個；選取在可見範圍第一個時，可見範圍往上捲一個；已在最前時不動。
- Page Down：可見範圍往後移 9 個（不超過讓最後一個候選出現在第九列的位置），選取到新的第一個，**但選取不往回**（被夾住時新的第一個可能在原選取之前，這時選取不動）；已在最後時不動。Page Up：往前移 9 個（最小 0），選取到第一個；已在最前時不動。
- Enter、Esc、Backspace、⌘⌫、其他鍵：和橫排相同。
- 蘋果直排實測（§8.6.5）空白鍵也是「下一個」，不是翻頁。選取改變時蘋果的組字區即時換成選取的字，善解不這樣做（橫排直排都一樣）。


#### 8.6.3 面板版面

幾何在 `VerticalLayout`（`ShanjieKit`，純函式，座標是翻轉的內容 view，y 向下）：

| 項目 | 值 | 出處 |
|---|---|---|
| 可見列數 `visibleRows` | 9 | 核心的 `PAGE_SIZE`；蘋果可見 9 列、第 10 列露出上半 |
| 列距 `rowPitch` | 28 pt | 蘋果的選取框下緣依序在 109、137、165、193 |
| 最小寬度 `minWidth` | 226 pt | 蘋果選取膠囊約 226 pt 寬；這裡用在面板寬度，所以膠囊比蘋果的窄幾個 pt（差距沒量） |
| 上下內距 `inset` | 5 pt | 橫排網格的值，估值 |
| 左右內距 `sideInset` | 3 pt | 橫排列的 `barInset`，估值 |
| 玻璃圓角 | 16 pt | 橫排網格的值，估值 |
| 捲動軌道 `scrollGutter`／細條寬 `thumbWidth`／最短 `thumbMinHeight` | 9／5／12 pt | 橫排網格的值，估值 |
| 列分隔線 | 1 個裝置像素（傳入 1 / backingScaleFactor）、顏色 `separatorColor`；落在兩列之間，y = 該列膠囊上緣 + 25，左右各縮 6 pt（量到 x 17…231 對膠囊 11…237）；第一列上方與最後一列下方沒有；碰到選取列的上下兩條隱藏，沒有選取（未進入的預測列）時全部顯示 | 蘋果 1x 暗色量測；2x 的粗細是推論，亮色沒量 |

- 高度 = `inset × 2 + 列數 × rowPitch`。寬度 = max(`minWidth`、目前寬度、最寬格子的內容寬度 + 兩側內距 + 軌道)，進位成整數 pt；目前寬度只增不減。
- 每個格子是一整列寬的膠囊（x = `sideInset`、寬 = 面板寬 − 兩側內距 − 軌道、高 24 pt），左邊號碼、右邊字（含名稱註記）；選取是整列寬的強調色膠囊；滑鼠點一列等於選那一個。
- **尺寸與重設**（`VerticalLayout.plan`，輸入前一次的計畫、這次的值 0／1／2、個數、總數、各格內容寬度）：
  - 值改變（0↔1↔2 任兩者，含 1→2、2→1）一律先重設內容，不沿用前一個計畫的列數與寬度（開在寬的預測列上的候選窗從最小寬度開始）。
  - 值 1（候選窗）：高度在開窗時固定為 min(個數, 9) 列，寬度只放寬；只有候選窗在清單比可見列數長時才預留軌道（寬度不隨它變），並畫捲動細條。
  - 值 2（預測列）：每次輸出的高度依個數（1–9 列），連續輸出都是 2 時寬度只放寬；沒有捲動。
  - 值 0 由橫排版面自己算。
- 位置：照 §8.3，只是窗的大小換成直排面板的大小；預測列的 `sideHeight` 是九列的高度（`VerticalLayout.sideHeight(kind:)`）。
- 不做動畫：直排從不展開或收回，換寬很少見（較寬的名稱捲進來時才有）；一律一次 `setFrame`，以左上角為準，高度改變時不分兩步。
- 號碼：候選窗依可見列重排成 1–9（或 A S D F G H J K L，§8.2；連按 ↓ 捲一列後，第一列的號碼是 1、字是原本第二個）；預測列未進入時第一列的號碼位置是 `⇥`，其他列沒有號碼，進入後才有編號與選取膠囊。兩組編號都放在同一個 `numberSlot` 裡，進入時候選字不左右移動。
- 不做：「常用」標籤、底下的「詞頻／部首／表情／拆字」分頁、字級設定。

驗證：`VerticalLayoutTests`（量測值斷言為數字、列 y、高度、號碼隨可見列、寬度規則、`plan` 各種前後值組合、分隔線、細條、位置與預測列停在行的同一側）；`VerticalShellTests`（`testNeverSetIsHorizontal`、`testBuildPathSendsTheStoredOrientationToEveryEngine`、`testSettingChangeIsStoredSentToTheCoreAndAppliesToTheNextWindow`、`testStoredChoiceSurvivesARestart`、`testPanelReceivesTheCoreVerticalFlag`、`testPredictionRowFollowsTheSettingAndTheWindowOverItIsOne`、`testSettingChangeReRendersAShownPredictionRow`、`testSettingChangeAppliesNothingWhenNoPredictionRowTurns`、`testPageKeysTurnPagesInsideTheVerticalWindow`、`testDigitPicksTheVisibleRowAfterAPageTurn`、`testPageKeysAreKeysOutsideTheTablesOnceTheWindowIsClosed`、`testPageKeysOutsideTheVerticalWindowTakeTheOffTablePath`）；核心側 `core/tests/engine_vertical.rs`。

#### 8.6.4 即時預測列的直排

預測列在直排設定下畫成一欄、列數＝預測個數（1–9），沒有捲動，輸出值 2（`candidate_selected` 未進入時 -1、`candidate_columns` 0、`candidate_first` 0、`candidate_total` ＝個數）。未進入時和橫排一樣沒有選取，第一列的號碼位置是 `⇥`，其他列沒有號碼；進入後有編號與選取膠囊。方向跟著引擎當下的設定（§8.6.1）；尺寸與重設的規則是 §8.6.3 的 `VerticalLayout.plan`（值 2：每次輸出的高度依個數，連續輸出都是 2 時寬度只增不減；與值 1 之間互換一律重設）。

按鍵只改進入後的直排預測列（橫排與未進入的預測列完全不變）：↓ 下一個、↑ 上一個，兩端停住（Shift+Tab 仍是退回未進入）；←→、Tab、1–9、Enter、Esc、⌘⌫、其他鍵照橫排。未進入的直排預測列：↓ 開啟候選（候選窗以直排開），↑ 忽略。Page Up／Down 不轉送（殼只轉送值為 1 的候選窗），走表外鍵路徑。

預測列會不會閃爍、貼近螢幕下緣時是否停在行的同一側，只能實機看；位置用九列高度決定上下是為了避免隨個數翻邊。

#### 8.6.5 蘋果直排的量測依據

直排的外觀與按鍵取自蘋果注音直排候選窗的實測（蘋果說明寫直排時空白鍵翻頁，實測不是）：一欄、9 列可見、左邊編號 1–9、右邊字、最上面的候選右邊有灰字「常用」；選取是整列寬的膠囊、右側有捲軸；最下面有四個分頁。↓ 與 → 都是下一個，↑ 與 ← 都是上一個，空白鍵也是下一個；選取在第九列再按 ↓，清單往下捲一列、選取留在第九列、編號重排；Page Down 往後 9 個、選取到第一列，Page Up 反向。沒量到的：整份清單最後一個再按 ↓、第一頁按 Page Up、最後一頁按 Page Down、數字鍵 1–9 與 Enter、Esc 以外的鍵，這些照橫排一致的做法。

### 8.7 玻璃深淺

- 滑桿值 0…1 → 疊在玻璃上的色調：深色外觀疊黑、淺色外觀疊白，不透明度 = 值 × `GLASS_TINT_MAX`（0.5）；值 0（含 NaN、負數夾成 0）不設色調（`nil`），這時外觀和預設逐位元相同。材質不變，只調玻璃的色調。0.5 是看實機挑的口味值，沒有對蘋果截圖量過。
- `GlassTint.tint(value:dark:)` 回 `Tint?`；`GlassTint.Applier` 記住上一次的色調，只在變了的時候交出 `.set(Tint)` 或 `.clear`（從大於 0 改回 0 要清除，把 `GlassSurface.tintColor` 設成 nil），沒變就不賦值（避免玻璃閃爍），所以從沒上過色的面板在 0 時完全不動。候選窗、英文段提示窗、設定視窗的範例列都用同一個 `GlassTint.isDark`。
- 儲存：`GlassTintStore`，UserDefaults 鍵 `glassTint`（Double，沒設過或不是有限值都當 0）；`Shell` 在 init 快取，`setGlassTint` 存、通知面板立即更新正在顯示的窗（`panel.setGlassTint`）、發 `didChangeSettings`。改值後下一次出現的候選窗用新的值；拖滑桿時候選窗通常看不到（設定視窗是 key window 時原 App 沒有輸入 session，推論）。
- 預覽：設定視窗滑桿下方有一列範例候選列（「1 善　2 解　3 輸入法」，第一個被選取），是 `SampleCandidateBar`（一個 `NSView`，唯一的子 view 是 `makeGlass()` 的玻璃：macOS 26 以前玻璃不能當父類別），用和真的候選窗相同的 `CandidateCells`、`Metrics` 的列高與間距與圓角、`GlassTint.Applier`；差別是沒有展開記號。外觀跟著它自己的 effective appearance；玻璃深淺本身的視覺要實機看。範例列後面墊一塊可切換的背景（`TintPreview`，`macos/Sources/ShanjieSettings/TintPreview.swift`），下方的分段控制選「文字」（預設）、「色塊」或「格線」：設定頁的底是不透明的單色，直接放在上面看不出透光與深淺。背景全用系統顏色畫、跟著深淺色，是裝飾，VoiceOver 不讀；分段控制的標籤是「預覽背景」。選了哪個只留在畫面上，不是設定，不存也不送給輸入法，離開這一頁就回到「文字」。「文字」是五行例句（`MenuText.tintPreviewLines`），左右各留 10 pt，每一行都在預覽裡結束，不會有字被邊緣切開，又長到兩側都超出範例列（`SettingsTextTests` 量畫出來的寬度）。macOS 26 以前的替代玻璃（`FallbackGlass`）在候選窗取樣視窗後面的畫面（`.behindWindow`），範例列要看的是視窗裡的背景，所以改用 `.withinWindow`。

驗證：`SettingsTests`（`testGlassTintDefaultsToZeroAndIsHandedToEveryShow`、`testTintConversion`、`testIsDarkFollowsTheAppearance`、`testSliderReachesAVisiblePanelAtOnce`、`testApplierSetsClearsAndSkipsUnchanged`、`testGlassTintIsCachedFromTheStoreAtStart`）。

### 8.8 VoiceOver

面板不搶焦點，VoiceOver 不會跟著反白走，所以選取的候選由輸入法用系統的報讀通知念出來（`NSAccessibility.Notification.announcementRequested`，優先順序高）。要不要念、念什麼由 `SelectionAnnouncer` 決定，等待與取消由 `SelectionAnnouncements` 做（都在 `ShanjieKit/SelectionAnnouncer.swift`）；`CandidatePanelAdapter` 只接上系統的狀態與發送。

- **念什麼**：「編號 候選」，有名稱時再加名稱，中間都是一個空格，例如「1 你」「A 你」「1 ， 全形逗號」。編號就是那一格畫的（`CellMetrics.label`），網格從那一排的開頭算起：第二排第二格念「2」，不是「11」。
- **等 150 毫秒才念**（`SelectionAnnouncer.delay`）：在 macOS 虛擬機實測，按鍵當下就發的報讀，約 50 毫秒後會被 VoiceOver 自己對游標位置的報讀蓋掉；晚 80 至 150 毫秒發，會排在它後面，不被蓋掉。
- **不念**：VoiceOver 沒開、安全輸入開著、畫面上是提示、預測列還沒進入（沒有選取）、選取的位置超出清單，或面板開著的期間已經念過同一個（在整份清單的位置、編號、候選、名稱都相同）。`CandidatePanelAdapter` 的 `isSecureInput` 沒有接上時一律當成安全輸入開著，所以不念；App 由 `main.swift` 接上 `IsSecureEventInputEnabled()`。
- **取消**：等待中有新的輸出或提示、面板隱藏，就取消；同一個候選在等待中重畫，從重畫那時起重新等 150 毫秒，不會因此漏念。時間到時再查一次：不是最新的一次（每次顯示與隱藏都加一的編號）、面板已不在畫面上、VoiceOver 關了或安全輸入開了，都不念。
- **重新開始**：面板隱藏，或輸出屬於上面不念的情形（重複除外），就忘掉念過的那一個；再打開候選窗或再進入預測列時，同一個候選會再念一次。
- **未進入的預測列與提示不在無障礙樹裡**：同一次實測中，預測列一出現，VoiceOver 的游標就跳進面板念「應用程式，年，按鈕」，打斷打字，而當時完全沒有發報讀。所以 `render` 在視窗出現之前就把 `PanelWindow.accessible` 關掉（視窗不是無障礙元素、沒有子元素），格子也都不是無障礙元素（`CandidateCells.update` 的 `accessible`，新的與沿用的格子都設）；只關視窗不夠，依螢幕位置查詢時問的是 view。候選窗打開或進入預測列後恢復。展開記號（分隔線與 `chevron.down`）只是裝飾，任何時候都不在無障礙樹裡；網格收合時留在原位等著被切掉的格子也先移出。`accessible` 預設為開，設定視窗的範例候選列（§8.7）不變。英/中提示是另一個面板，不在此列。
- **隱私**：念的文字只交給 macOS 的輔助使用，不進日誌；安全輸入開著時不念（`docs/spec/privacy.md` §1）。

驗證：`SelectionAnnouncerTests`（念的文字與格子畫的編號相同、各種不念的情形、快速移動只念最後一個、取消太晚的計時器也不念、等待中重畫不漏念、隱藏後再開會再念、等待中安全輸入打開或 VoiceOver 關掉、格子進出無障礙樹、展開記號不在無障礙樹裡、範例候選列不變）。面板視窗本身的開關與實際念出來的效果要在實機或虛擬機開著 VoiceOver 看，這一版還沒有看過。

## 9. 設定視窗

### 9.1 視窗

設定視窗在另一個程序：`Contents/Helpers/善解設定.app`（`ShanjieSettings` target，bundle ID `<ID>.settings`，`LSUIElement`，activation policy `.accessory`，不在 Dock 多一個圖示），內容是 SwiftUI；輸入法本體不載入 SwiftUI（`check-app.sh` 以 `otool -L` 斷言）。標題「善解設定」。從輸入選單的「善解設定…」開（`MenuEntry.Action.openSettings`）；SwiftUI 的 `Settings` scene 從 macOS 14 起無法從輸入選單打開，第三方輸入法也沒有公開的方法把設定放進「系統設定」，所以走自己的視窗。設定程式不擁有任何設定：它不讀也不寫偏好與容器裡的檔，每個值從輸入法送來的快照來，每個控制項變成一個指令送回輸入法（§9.4）。

- **啟動**：輸入法的 `SettingsLauncher` 以 `posix_spawn` 啟動設定程式（`POSIX_SPAWN_CLOEXEC_DEFAULT`，只交出 fd 0 與 fd 1 兩條 pipe，fd 2 接 `/dev/null`，環境變數是空的；設 CLOEXEC、file actions 或 spawn 屬性的任何一步失敗就不啟動）；正式版在 spawn 前用 `SecStaticCodeCheckValidity` 核對它的 Developer ID 簽章（要求字串在 `SettingsLauncher.requirementText`，`docs/spec/install-and-update.md` §2.2）。設定程式以 `com.apple.security.inherit` 繼承輸入法的沙盒。
- 同時只有一個設定程式：再點選單就送 `show`（「自訂詞…」是 `showUserWords`）把已開的帶到前面；上一個還沒結束（或正顯示握手失敗的那一行）時不再開第二個。
- **視窗**：non-activating 的 `NSPanel`（`SettingsPanel`），樣式 `[.titled, .closable, .fullSizeContentView, .nonactivatingPanel]`，`titlebarAppearsTransparent`，`isOpaque = false`、背景透明；層級 `.floating`、`isFloatingPanel`；`canBecomeKey`、`canBecomeMain` 回 true，`becomesKeyOnlyIfNeeded = false`，`hidesOnDeactivate = false`；`collectionBehavior` 為 `[.moveToActiveSpace, .fullScreenAuxiliary]`（前景 App 全螢幕時出現在那個空間）；`isRestorable = false`，並註冊 `NSQuitAlwaysKeepsWindows = false`，AppKit 不替它寫任何東西。
- **背景**：左欄是毛玻璃，右邊的內容區不透明（和「系統設定」一樣；低密度螢幕上，整片玻璃會透出後面的字，內容不好讀）。`SettingsBackdrop`（`ShanjieSettingsKit`）放在內容**後面**，填滿整個視窗並延伸到標題列底下：底層是 `NSVisualEffectView`（材質 `.popover`、`.behindWindow`、`state .active`），上面從 `sidebarWidth` 到右緣蓋一塊填 `windowBackgroundColor` 的 `NSBox`（隨淺色、深色外觀變），所以內容區上方的標題列也是同一個不透明的顏色；SwiftUI 的內容從標題列下面開始（上緣約束取 `NSWindow.frameRect(forContentRect:styleMask:)` 算出的標題列高，一般 32 pt；`host.safeAreaRegions = []`），`Form` 與左欄的 `List` 都 `.scrollContentBackground(.hidden)`，各自露出後面的那一層。玻璃不包住內容，否則內容會套 vibrancy、文字變淡。材質 `.popover` 是看系統清單挑的，沒有量測；不用 Liquid Glass 是因為在設定視窗太透。驗證：`SettingsBackdropTests`（不透明區的位置；兩種外觀畫出來的像素不透明度都是 1）；實際觀感在 VM 看。
- **帶到前面**：`makeKeyAndOrderFront`、`orderFrontRegardless()`、`makeKey()`，不呼叫 `NSApp.activate()`。non-activating 面板不經使用者點擊就是 key window：點「善解設定…」之後直接可以打字，前景 App 與選單列不變，設定程式沒有自己的選單列。（舊做法是輸入法程序裡的一般 `NSWindow`：點輸入選單時前景 App 不變、輸入法本身不是 active，沒有 activation 可以讓出，視窗在最上層但要再點一下才是 key；VM 實測。）關窗後按鍵回到原本的 App，不必還焦點。
- **結束**：設定程式只在三種情況結束：視窗關閉（`windowWillClose`；`applicationShouldTerminateAfterLastWindowClosed` 回 false，免得視窗出現前就結束）、fd 0 讀到 EOF 或讀取錯誤（輸入法已離開）、寫 fd 1 得到 `EPIPE`。
- 視窗裡有六個文字欄位，輸入法照常替它們組字：「選字」頁可省略韻母開關下方的試打框（`docs/spec/prediction.md` §6），用來在設定頁直接試打；自訂詞清單的搜尋框，與加詞用的詞、注音兩欄（§9.3）；詞彙排序查詢的「注音或詞」與「前文」（§9.3）。其餘都是選擇器、開關、滑桿與按鈕。六個都屬於 bundle ID `<ID>.settings` 的 App：學習照一般 App 的規則（不在 `Shell.learningDenylist`，非安全輸入時照常學，`docs/spec/learning.md` §3.1）；聊天／書面在「依 App 自動」下照沒設定過的 App 處理，也能從選單把這個 App 設成聊天或書面（會列進「個別設定的 App」）；診斷紀錄記這個 bundle ID。以前它是輸入法自己的 bundle ID，規則相同、只是 ID 不同。
- **鍵盤**：設定程式沒有主選單，key equivalent 由面板的 `performKeyEquivalent(with:)` 接：⌘W（`isCloseWindowShortcut`：只認只有 Command 的 ⌘W，⌘⇧W、⌘⌥W、⌃⌘W 不算；照字元比對）與 ⌘Q 都關窗，等同按關閉鈕，結束的是設定程式，不是輸入法（照一般 App 的慣例，⌘Q 結束眼前這個程式）。文字框要用的編輯鍵 ⌘A、⌘C、⌘V、⌘X、⌘Z、⇧⌘Z 以 `NSApp.sendAction` 送給第一回應者（全選、複製、貼上、剪下、還原、重做）。sheet 是另一個視窗，按鍵不經過這個面板，所以編輯鍵另由程式內的 `NSEvent` 監看接（`SettingsPanel.edit`，同一份對應）。驗證：`SettingsTests.testOnlyCommandWClosesTheSettingsWindow`（判斷函式）；每個鍵在 VM 實按。
- 安全輸入期間輸入選單反灰（系統行為），開不了設定視窗。

### 9.2 版面與尺寸

- **左側清單**：左欄是固定寬度 `sidebarWidth` = 160 pt 的 `List(selection:)`（`.sidebar` 樣式），每項是系統的 `Label`（文字加 SF Symbol）；右邊是選到那一頁的 `.grouped` `Form`，寬度 `formWidth` = 480 pt；視窗寬 640 pt（兩個寬度在 `SettingsLayout`，`ShanjieSettingsKit`）。不用 `NavigationSplitView`：它的左欄可以收合，而這個視窗沒有工具列或「顯示方式」選單能把它叫回來。選取不會變成空的（點左欄空白處或 ⌘點不取消選取），換頁時右邊從最上面開始（`.id(page)`）。
- **左欄頁尾**：左欄 `List` 的 `.safeAreaInset(edge: .bottom, spacing: 0)` 掛一塊固定的頁尾（不是 `List` 外的 `VStack`：放在外面會讀成不同的材質；頁尾不加自己的背景，頁數變多或視窗被夾矮時清單在頁尾上方捲動、頁尾不動）。版面照 Syrtis 設定視窗的 `sidebarFooter`（`SidebarFooter`，數值是具名常數）。第一行：App 圖示 26×26 pt、名稱（`.caption` 加 `.medium`；輸入法讀自己的 `Bundle.main.localizedInfoDictionary["CFBundleDisplayName"]`，讀不到退回 `infoDictionary` 的同一個鍵，再退回「善解」，不用 `CFBundleName`，放進快照的 `displayName`；設定程式的 `Bundle.main` 是它自己，所以不在那邊讀）；圖示由設定程式唯讀讀宿主 bundle（往上三層）的 `Contents/Resources/AppIcon.icns`與版本（`.caption2` 等寬數字、次要色；`Updates.versionText`，與關於頁共用 `model.updates?.versionText`）。第二行：三個只有圖示的連結（`SidebarLinks.all`，在 `ShanjieSettingsKit`）：網站 `globe` `https://bopomola.dev`、GitHub `chevron.left.forwardslash.chevron.right` `https://github.com/Nanako0129/BopoMola`、贊助 `heart` `https://www.patreon.com/cw/Nanako0129/membership`。每個是 SwiftUI `Link`（`.buttonStyle(.plain)`），平常次要色，滑過變主色並出現圓角 5、`primary.opacity(0.09)` 的底（`onHover`；`Link` 沒有滑過回饋），游標用 `.pointerStyle(.link)`；`.help` 與 `accessibilityLabel` 是中文名稱。關於頁的網站連結（`ShanjieSettings/SettingsViews.swift`）亦已指向 `https://bopomola.dev/`。驗證：`SidebarLinksTests`（網址與符號）；外觀與點擊開瀏覽器在 VM 看。
- 六頁依序：一般（`gearshape`）、選字（`character.cursor.ibeam`）、外觀（`paintpalette`）、選字記憶（`brain`）、診斷（`stethoscope`）、關於（`info.circle`）。預設選「一般」；同一次執行裡再開，停在上次的頁（不存到 UserDefaults）。`show` 可指定頁（英文預設值說明窗的「到設定看」開「選字」頁）；`showUserWords` 開「選字記憶」頁與自訂詞的清單。
- **固定大小**：視窗的 frame 高度（內容加標題列）＝ min(`SettingsLayout.preferredHeight`, 螢幕 `visibleFrame` 的高度)，`preferredHeight` 是具名常數 620 pt，不隨內容長高，切換頁時大小不變；內容比視窗高的頁在視窗裡捲動（`Form` 不加 fixedSize；hosting view 不限制內容尺寸，`sizingOptions = []`）。620 是起點，不是對照某個參考量出來的；一台內建螢幕可見高度 1074.5 pt、外接 1409 pt 都留有上下空間。可見高度不到 620 的螢幕上視窗縮成可見高度，不超出上下緣。計算是 `SettingsLayout.frameHeight(visibleHeight:)`（純函式，`ShanjieKit`）。不再量內容高度（沒有隱藏的 `NSHostingView` 量測，也不因「個別設定的 App」清單列數改變而重算）。
- **位置**：`show()` 設好大小之後置中在滑鼠所在螢幕的 `visibleFrame`（輸入法程序沒有 key window，`NSScreen.main` 不可用；使用者剛在滑鼠所在的螢幕點選單）。螢幕參數改變（解析度、Dock、文字大小、拔掉螢幕）時重算高度，並以 `settingsFrame(_:clampedInto:)` 把 frame 夾回視窗所在螢幕的 `visibleFrame`（超出下緣往上移、超出上緣往下移；高度已被夾住，所以兩者不會同時發生）。

驗證：`SettingsTests.testSettingsHeightIsThePreferredOneClampedIntoTheScreen`（可見高度 `preferredHeight + 280`、`preferredHeight - 120`、剛好 `preferredHeight`；數值用常數表示，調常數不必改測試）、`testFrameIsClampedIntoTheUsableArea`。視窗是否整個在螢幕內、上緣在選單列下、下緣在 Dock 上，以及更大的系統文字下仍可捲到最後一項，要實機看。

### 9.3 頁面內容與 view model

每一項設定和輸入選單改的是同一份設定（同一個 store 與 `Shell` setter），任一邊改了另一邊馬上看到。每個控制項都是系統元件。

「簡體中文輸出」在「選字」頁的「中英文之間自動加空格」下方，與選單和 ⌃⌘G 同步（§7）。

「速度優先」在「一般」頁最後一行（自己一個區塊），一級畫面只有那一個開關；右邊的 ⓘ 按鈕開系統 popover，說明它做什麼（開啟後詞庫與模型檔在輸入法執行期間留在記憶體裡、關閉時用到才讀取、切換後輸入法會重新載入）；兩種模式量到的記憶體與延遲等量測完成再依機型補進 popover。標題與說明和 Windows 相同（Linux 沒有這個開關，一律記憶體優先）。

| 頁 | 區塊與項目 |
|---|---|
| 一般 | 「鍵盤」：鍵盤排列（標準／倚天／雙拼／漢語拼音；雙拼的偏好值仍是 `flypy`）、雙拼方案（只在排列是雙拼時顯示，見下方「雙拼方案」）、標點排列（「macOS 注音」／「小麥注音」／「拼音／雙拼」，原生 `Picker`，偏好鍵 `punctLayout`：`apple` 0／`mcbopomofo` 1／`pinyin` 3；僅於雙拼與漢語拼音顯示「拼音／雙拼」選項，切到標準或倚天注音時隱藏該選項、畫面暫顯「macOS 注音」並顯示灰字說明「已保留拼音／雙拼標點設定，切回雙拼或漢語拼音時自動恢復。」而不覆寫儲存值，`docs/spec/keys-and-composition.md` §8.1；改了下一個鍵就生效）、部分符號使用半形（`Toggle("部分符號使用半形")`，偏好鍵 `halfPunct` Bool 預設 `false`；下方灰色說明；預設收合的 `DisclosureGroup("自訂半形符號")`，`halfPunct` 關著時反灰但保留勾選狀態，內含「程式與指令」「括號與引號」「中文句讀鍵位」三組原生 `.checkbox` 勾選框與 `Button("回復預設勾選")`，`HalfPunctCatalog` 的 `"`／`<`／`>` 標籤已含排列 3 的 `＂`／`《`／`》`；偏好鍵 `halfPunctMask` `Int`/`UInt32` 預設 `0x006099FF`，讀取時與 `0x07FFFFFF` 做位元 AND 過濾；倚天排列時 `=` 與 `'` 兩格反灰、雙拼與漢語拼音排列時 `=` 一格反灰並附說明；總開關或任一勾選框改變時立即寫入偏好並呼叫 `set_half_punct(halfPunct ? halfPunctMask : 0)`，下一個鍵生效且重啟後保留；`docs/spec/keys-and-composition.md` §8.1）、用 Ctrl 打全形標點（`Toggle`，下方灰色說明寫明開著時中文狀態下這些組合鍵不再交給 App；偏好鍵 `ctrlPunct` Bool，預設關，未存值不寫偏好；改了下一個鍵就生效，同步與背景重建引擎都重送；四種排列都不反灰；`docs/spec/keys-and-composition.md` §4.1.1）、按 `` ` `` 時（原生 `Picker`：輸入間隔號「·」／下一個鍵打全形／開啟特殊符號表，下方灰色說明；偏好鍵 `backtickKey` 字串 `dot`／`leader`／`symbols`，未存值不寫偏好；沒有值或不認得的值時看舊的開關 `symbolMenu` Bool：`true` 是 `symbols`，其餘是 `dot`；改設定時兩個鍵都寫，`symbolMenu` 給舊版讀；送給核心的是 `set_symbol_menu` 與 `set_backtick_key`，同步與背景重建引擎都重送，`docs/spec/keys-and-composition.md` §4.1.5；於標準／倚天注音排列啟用，雙拼與漢語拼音排列反灰並維持既有 `` ` `` `PunctPopup::Leader`；改了立即生效，開著的特殊符號表或前導鍵若不屬於新的選擇就立刻關閉；特殊符號表在空組字區開啟時以 `client.caretRect()` 定位且不讀左文 `attributedSubstring`、不彈「中」模式提示，於失焦／`commitComposition`／`claim`／切換排列／未對映鍵／`deinit`／切換英數含倚天與可省略韻母皆重置收窗，滑鼠點擊若 `isSecureInput()` 為真立即 `finish(mode: 1)` 攔截；`docs/spec/keys-and-composition.md` §4.1.2）、空白鍵（原生 `Picker`：選字（原有規則）／句尾送出並加空格／插入空格，下方灰色說明；偏好鍵 `spaceBehavior` 字串 `original`／`commit`／`compose`，未存值或不認得的值是 `original`，未存值不寫偏好；改了下一個鍵就生效，同步與背景重建引擎都重送；雙拼與漢語拼音排列時反灰，值保留；`docs/spec/keys-and-composition.md` §4.1.4）、Shift + Enter 只確認組字（`Toggle`，下方灰色說明依鍵盤排列顯示，漢語拼音另外說明已選字與原始拼音字母的處理；`UserDefaults` 鍵 `shiftEnterCommitOnly`，預設關閉，未修改前不寫入，四種排列皆可切換；`docs/spec/keys-and-composition.md` §7.1）。「聊天／書面」：切換方式（依 App 自動／一律聊天／一律書面）、灰色說明、「個別設定的 App」清單 |
| 選字 | 「選字」：從游標右側選字（附說明；偏好鍵 `candidateForward`，預設關，未存值不寫偏好，同步與背景重建引擎都重送；開著的候選窗不受切換影響；雙拼與漢語拼音排列時反灰，值保留，`docs/spec/keys-and-composition.md` §6.1）、選字鍵（原生 `Picker`：1 2 3 4 5 6 7 8 9／A S D F G H J K L，下方灰色說明寫明數字鍵照樣能選、代價，以及雙拼與漢語拼音不使用；偏好鍵 `selectionKeys` 字串 `digits`／`asdf`，未存值或不認得的值是 `digits`，未存值不寫偏好；改了下一個鍵就生效，開著的候選窗不關，編號立刻換成新的一組；同步與背景重建引擎都重送；雙拼與漢語拼音排列時反灰，值保留；`docs/spec/keys-and-composition.md` §4.1.6）、即時預測、在瀏覽器裡第一個字不顯示預測（預測關、雙拼或漢語拼音排列時反灰）、可省略韻母（預測關閉、雙拼或漢語拼音排列時反灰；下方一行說明、三行固定示範與一個有外框的試打框（標籤「在這裡試打」在左邊），`docs/spec/prediction.md` §6）、中英混打（實驗）與其說明（標準與雙拼排列可用，倚天與漢語拼音排列反灰）、未完成音節顯示原始按鍵、依按鍵順序判斷英文、快打時鍵序顛倒不當英文、重複打同一個位置算英文（各附說明；此四項注音專用子選項在非標準排列包括雙拼反灰，並隨母開關反灰，「未完成音節顯示原始按鍵」另在可省略韻母開著時反灰（偏好鍵 `englishRawPreedit`，預設關；未存值不寫偏好，同步與背景重建引擎都重送，`docs/spec/english-mixed.md` §17）；另有「Shift＋字母開始的英文，首字母用小寫」（偏好鍵 `englishLowerFirst`，預設關，Shift＋字母會開英文段的地方才可用，含雙拼，`docs/spec/english-mixed.md` §4.8），下面是「自動套用英文正式寫法」（附說明；偏好鍵 `englishOfficialCase` Bool，預設開，未存值不寫偏好；反灰條件和上一項相同）與預設收合的「保留小寫清單」（右邊只寫幾個字；展開是說明、一個文字欄加「新增」、每個字一列附移除鈕、「全部清除」（先確認）；填的不是 1–32 個英文字母、已經有了、清單滿了時，欄位下方各是一句固定的話，不含那個字；隨上面那個開關反灰，字保留；偏好鍵 `englishKeepLower`，見表後），兩者改了立刻送給核心，同步與背景重建引擎都重送（`docs/spec/english-mixed.md` §4.9），「快打時鍵序顛倒不當英文」另在「依按鍵順序判斷英文」關閉時反灰，設定值仍顯示）、單按 Shift 切換中英、用哪一側的 Shift（左右都可／只有右邊／只有左邊，原生 `Picker`，偏好鍵 `shiftSide`，總開關關著時反灰，`docs/spec/keys-and-composition.md` §9.1）、中英文之間自動加空格、避免把敏感字詞排在前面、語意校正與「強度」（保守／標準／積極的分段控制，隨語意校正與載入的模型反灰）。「詞包」：動漫與遊戲詞（下一行灰字「資料更新至 YYYY-MM-DD（維基百科）」）、經典台詞、資訊與 AI 詞、美妝與保養詞、迷因與實況用語、醫學與藥品詞、法律與法規詞、命理與占星詞、動畫迷因台詞（預設關，同經典台詞）；所有詞包的開關只在這裡。「模糊輸入」：四個音對（ㄣ／ㄥ、ㄓ／ㄗ、ㄔ／ㄘ、ㄕ／ㄙ；漢語拼音排列時反灰，值保留，因拼音前端內建容錯）、「鄰鍵打錯」（非標準排列時反灰，值保留）與「單一注音打錯」（預設關，標準與倚天排列可勾，雙拼與漢語拼音排列時反灰；原生 `Toggle`，綁 `fuzzyFlags` 的位元 5），以及一段說明（說明寫：詞庫沒有的讀音時，把聲母、介音或韻母換一個符號來猜；單獨開著時多鍵小寫英文如 line、steam 維持英文，簡短小寫英文如 go、cp、cpu 會收成中文；同時開著鄰鍵打錯時由鄰鍵規則優先；要英文可按住 Shift 打或關閉此項） |
| 外觀 | 候選窗方向（橫排／直排的分段控制）、候選窗玻璃深淺（滑桿，兩端是裝飾用的圖示 `rectangle.on.rectangle`（中空）與 `rectangle.fill.on.rectangle.fill`（實心），放在滑桿兩旁的 `HStack`，VoiceOver 不讀，滑桿本身帶標籤；放在 `Slider` 自己的兩端標籤時兩個在分組的 `Form` 裡都變實心）、範例候選列預覽（後面的背景可切換，§8.7） |
| 選字記憶 | 狀態列（學習已暫停（安全輸入）、選字記憶無法存檔）、不要備份選字記憶與自訂詞、清除選字記憶…（走和選單相同的確認視窗）、詞彙排序查詢…（見下方「詞彙排序查詢」）；自己一個區塊的「自訂詞」：數量與「管理…」，下面是「圈選加詞」開關（見下方「自訂詞」） |
| 診斷 | 「記錄偶發問題的診斷資料」開關與說明、「複製診斷紀錄…」（見 §13.3） |
| 關於 | 見 §10 與 `docs/spec/install-and-update.md` |

- **開關與它的灰字說明是同一列**（`NotedToggle`：系統 `Toggle` 的兩行標籤，標題在上、說明在下），中間沒有分隔線；開關反灰時只有開關變淡，標題與說明照常可讀。VoiceOver 把標題讀成名稱、說明讀成提示；提示可以在 VoiceOver 裡關掉，所以說明另外放進「更多內容」（`accessibilityCustomContent`），關掉提示時仍讀得到。「可省略韻母」的三行示範接在同一段說明裡；「單按 Shift 切換中英」的說明在開關下面、「用哪一側的 Shift」之前。選擇器的說明，以及一段說明管好幾個開關的（「模糊輸入」），仍是自己一列；選擇器的說明同時掛在選擇器上（提示與「更多內容」，`accessibilityNote`，和 `NotedToggle` 同一個做法），VoiceOver 停在選擇器時就讀得到。
- **ⓘ 的名稱**：每顆 ⓘ 的輔助使用名稱是「（主題）的說明」（`MenuText.infoLabel`），例如「加入自訂詞的說明」「詞彙排序查詢的說明」，同一頁有好幾顆時分得出來。
- 開關類項目的文字、灰字說明與預設值各屬於所講功能的規格（`docs/spec/english-mixed.md`、`docs/spec/prediction.md`、`docs/spec/semantic-rerank.md`、`docs/spec/lexicon-and-packs.md`、`docs/spec/keys-and-composition.md`）；這裡只定它們放在哪一頁。
- **保留小寫清單的儲存**：偏好鍵 `englishKeepLower` 是字串陣列（小寫、不重複、照字母排序），清單空了就刪鍵。讀出**原始值**（`object(forKey:)`），由 `EnglishKeepLower.parse` 逐項過濾：根不是陣列 → 空；只看前 500 項；只留 1–32 個英文字母的字串（先看長度再複製），轉小寫、去掉重複，其他略過且不影響有效的項目。值在 `Shell.init` 讀一次，略過的項目在下一次寫入時消失。整份連同字與字之間的換行最多 16,384 位元組（核心一次收的上限）：30 個字母的字放得下 500 個，32 個字母的只放得下 496 個；讀的時候放不下的略過，新增時回「清單已滿」。視窗與輸入法用同一個 `EnglishKeepLower` 檢查，輸入法收到指令時再查一次；結果和原來相同（重複、放不下、本來就沒有）時不寫偏好也不叫核心。
- **「個別設定的 App」清單**：每列是 App 圖示（16 pt）、名稱、右邊「聊天」或「書面」、一個移除按鈕（圖示按鈕，VoiceOver 讀「移除 <App 名稱>」，清單中有同名 App 時附帶 bundle ID）。名稱與圖示用 `NSWorkspace.urlForApplication(withBundleIdentifier:)` 找，找不到（App 已刪除）時名稱顯示 bundle ID、用一般 App 圖示；畫面依名稱排序（`localizedStandardCompare`，同名再依 bundle ID），`SettingsModel` 依 bundle ID 排序（供測試固定順序，也不碰 `NSWorkspace`）。清單是空的時顯示灰字「在 App 裡打開善解選單，勾選「這個 App 用聊天設定」，就會列在這裡。」切換方式不是「依 App 自動」時清單照常顯示、聊天／書面文字轉淡（設定保留，切回自動時生效），**移除按鈕仍可按**。名稱與圖示依 bundle ID 快取（`AppLabels`），只在清單內容改變時查一次，不在每次重繪時查（拖玻璃滑桿也會重繪）。
- **雙拼方案**（「一般 → 鍵盤」，只在排列是雙拼時顯示，其他排列隱藏；選單不放）：原生 `Picker("雙拼方案")` 列「微軟雙拼」（預設，`SHANJIE_SHUANGPIN_MICROSOFT`）、「國標雙拼」（`SHANJIE_SHUANGPIN_GB`），存了可載入的自訂方案檔時再多一個「自訂」，下面一行灰字「自訂方案：<檔名>」（清理過的檔名，只取最後一段，`docs/spec/privacy.md` §6.1）；「匯入自訂方案…」與「恢復預設」兩個按鈕；一行灰字說明（`MenuText.shuangpinNote`，只寫檔案格式，不寫其他軟體的名稱）；失敗時一行固定的錯誤句子。偏好鍵 `shuangpinScheme`（字串 `microsoft`／`gb`／`custom`，沒有或其他值當 `microsoft`）與 `shuangpinCustomName`（字串）；兩個都以 `object(forKey:) as? String` 讀，設 `nil` 時 `removeObject`。改了立刻生效：現行引擎是雙拼時呼叫 `shanjie_engine_set_shuangpin_scheme`／`set_shuangpin_custom`，核心清空組字並讓排隊中的工作過期；殼丟掉排隊的重排與預測工作、把清空後的快照交給組字擁有者（沒有擁有者就收起候選窗），正在跑的工作回來時核心回 5（不套用）；回 2（拒收、狀態不變）不重置組字，回 4 照一般失敗處理。別的排列不送，等切回雙拼建引擎時由 `setUp` 送：內建方案在 `setUp` 不讀磁碟（微軟雙拼是新引擎的預設，不送），只有自訂方案讀檔；讀不到或核心拒收就 fail closed 改用微軟雙拼（明確送出，只改記憶體裡的選擇）並由呼叫者發 `didChangeSettings`。「自訂」列不列看檔案本身（同步建引擎時讀一次），不看偏好設定。
  - **匯入**：設定程式只送 `importShuangpin` 指令，`NSOpenPanel` 由輸入法開（選檔的授權 `files.user-selected.read-only` 在輸入法身上，設定程式不碰檔案）：獨立的面板，以非模態的 `begin(completionHandler:)` 開（輸入法的主執行緒不跑模態迴圈，所以不阻塞其他 App 也不擋打字），層級 `.floating` + 1，在設定視窗之上；樣式加 `.nonactivatingPanel` 並在開啟後 `makeKeyAndOrderFront`，和設定視窗一樣不管前景是哪個 App 都直接拿到鍵盤（只呼叫 `NSApp.activate()` 不夠：使用者剛點的是別的程式，系統不讓輸入法到前景，面板開著但鍵盤還在設定視窗，第一下點擊只喚醒面板；VM 實測）；面板開著與讀檔中，快照的 `importBusy` 為真，設定程式據此鎖住設定視窗的控制項；只能選一個檔、不能選資料夾、不能建資料夾、套件不展開，不限副檔名（格式由核心判斷）。同一時間只有一個匯入：面板開著或讀檔中再按無效。選到的檔在序列背景佇列上以 `startAccessingSecurityScopedResource` 包住並用 `O_RDONLY|O_NONBLOCK` 開啟（跟隨指向一般檔的連結，拒收 FIFO、資料夾與裝置；`fstat` 必須是一般檔且 1–65,536 位元組，最多讀 65,537 位元組、超過即拒收；隱私邊界見 `docs/spec/privacy.md` §6.1），再交核心無狀態檢查 `shanjie_shuangpin_validate`；回主執行緒後若沒被取消，依序：原子寫入 `~/Library/Application Support/shanjie-schemes/shuangpin-custom.scheme`（`ShuangpinStore`：資料夾不在時只建最末一層 `0700`，每次先以 `O_RDONLY|O_DIRECTORY|O_NOFOLLOW` 開資料夾並驗本人擁有、若有 group/other 權限位元則改回 `0700`，後續全用 `*at` 系列在該描述元上操作；先 unlink 固定暫存檔 `shuangpin-custom.scheme.tmp`，以 `O_CREAT|O_EXCL|O_NOFOLLOW`、`0600` 建立，寫完 `F_BARRIERFSYNC`（失敗改 `F_FULLFSYNC`）再 rename，任一步失敗即刪暫存檔；載入時同樣以 `O_NOFOLLOW|O_NONBLOCK` 驗本人擁有之 1–65,536 位元組一般檔）→ 送給現行的雙拼引擎 → 存 `shuangpinCustomName`（清理後純檔名，最多 64 個純量值）與 `shuangpinScheme = custom`。設定程式結束或連線關閉時，輸入法結束自己開的面板、丟掉還在讀的結果。失敗時存著的方案不動。
  - **切回與恢復**：選微軟或國標時方案檔與檔名都保留，再選「自訂」不必重匯；「恢復預設」刪掉方案檔（與暫存檔）、清掉兩個偏好鍵、改回微軟雙拼。
- **自訂詞**（「選字記憶」頁；文字、每種狀態顯示什麼、哪個按鈕能按，以 `docs/spec/user-words.md` 為準）：
  - **頁面上只有一列**：名稱、數量、「管理…」。數量從 `status` 來，不帶任何詞；還沒收到第一份 `status` 時是「讀取中…」，不能用的時候不顯示「0 個」（`SettingsModel.userWordsSummary`）。
  - **清單在 sheet**（`UserWordsSheet`），由上到下：需要處理的提示（沒有就不佔位置）、加詞的一列（詞、注音、「加入」與 ⓘ）、上一個動作的結果（沒有就不佔位置；沒做成或不確定的用紅字，`UserWordsModel.mustBeRead`）、搜尋框、`List`、左下「匯入…」「清除自訂詞…」與移除的 ⓘ、右下「完成」。Return 平常是「完成」，游標在詞或注音欄時是「加入」；sheet 打開時游標在搜尋框。每列是詞、注音與「移除」圖示鈕，輔助使用名稱含那個詞。清除與刪除的確認是 sheet 上的 `.alert`，「取消」是預設鈕。清單是空的時候寫怎麼加詞，照現在的排列與「圈選加詞」的開關變（`UserWordsModel.marking`，每份快照更新）：標準與倚天、開關開著時同 `docs/spec/user-words.md` §6.3（將 Enter 改為 Return）；開關關著時是「還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。」，換行再接「打開「圈選加詞」後，組字時也能圈選加入。」；雙拼與漢語拼音只有前一句。後兩種的格式與 `docs/spec/user-words.md` §6.3 的表略有不同（換行或省略括號附註）。
  - **加一個詞**：設定程式把兩欄頭尾的空格去掉後送 `addUserWord`，輸入法組成一列 TSV（讀音、詞）交給 `shanjie_engine_user_words_import`（`dry_run = 0`），和匯入檔案同一套規則；是不是詞由核心判斷，Swift 不重做。設定程式只先擋連線帶不了的內容（`SettingsCommand.acceptsWord`：讀音 1–128、詞 1–64 位元組，沒有 Tab、CR、LF、NUL）並在原地說明，不送出：輸入法收到解不開的指令會關閉連線，貼上一段怪文字就會讓整個視窗消失。核心回 0 而新增、重複、無效都是 0（像註解或標題列的一列）當作無效。加入或已經在清單裡時清空兩欄，但送出之後又改過的那一欄留著；其他結果兩欄都留著給人改。只有清單可用（state 1）時能按。
    - **自動帶出注音**（四種排列都有）：「詞」去掉頭尾空格後是 2–8 個漢字（Unicode 的 Ideographic），而且停 0.18 秒沒再改、輸入法也沒有正在組那個詞，就用唯讀的 `inspectReading`（前文空白）查。先查整詞，用音節數等於字數的第一個讀音（銀行是 ㄧㄣˊ ㄏㄤˊ）；沒有就逐字查，重複的字只查一次，各取第一個讀音拼起來（閱心是 ㄩㄝˋ ㄒㄧㄣ）。有一個字查不到、核心回錯誤碼或沒有回應時什麼都不顯示，欄位留給使用者填。
    - 使用者自己改過注音（`readingEditedByUser`）就不再查也不蓋掉，清空注音欄或加入成功之後才恢復。詞一改，先前帶出的注音立刻清掉，免得配到別的詞；還在路上的查詢用遞增的編號（`autoFillGeneration`）認，過期的回應不收。查詢不擋「加入」與「匯入…」。這些查詢和「詞彙排序查詢」共用一組請求編號（`RequestIDs`），一張 sheet 關掉後才到的回應不會被另一張收走。
    - **注音欄直接打注音**（`BopomofoInput`）：標準與倚天排列時，游標在注音欄，主鍵區的 41 個注音鍵與空白鍵由設定程式自己的按鍵監聽（`NSEvent.addLocalMonitorForEvents`，sheet 開著時才裝）先收下，直接改欄位，輸入法收不到。經過輸入法就打不出讀音：按聲調鍵會變成字。只看實體鍵碼；有 Cmd、Ctrl、Option、Shift 的鍵、數字鍵盤、Return、Esc、Tab、Delete 與方向鍵照常。前一個字元是聲調時，下一個注音符號前面自動補一格空白（`m,4vup` 與 `m,4 vup` 都是 ㄩㄝˋ ㄒㄧㄣ）；欄位開頭或已經有空白時，空白鍵不作用；主鍵區其他的字元鍵收下但不打出東西。雙拼與漢語拼音排列時不攔，注音用自動帶出的或貼上。
  - **匯入檔案**：
    - 設定程式只送 `pickUserWordsImport`，**檔案的路徑與內容都不經過 pipe**。`NSOpenPanel` 由輸入法開（層級、非模態、直接拿到鍵盤與把前景還回去的做法同雙拼方案的匯入，見上），副檔名 `.tsv`、`.csv`、`.txt`，`resolvesAliases = false`。兩種匯入共用一個面板的位置，同時只開一個；已經有面板或在讀檔時回 `busy`。選檔沒有時限（`UserWordsModel` 不為它開計時器），面板開著時清單照常更新，但到預覽結束為止不能移除、清除或加詞；設定視窗這時可以按「取消」。
    - 選到的檔由 `UserWordsImporter` 在自己的序列背景佇列讀：`startAccessingSecurityScopedResource` 包住，`O_RDONLY|O_NOFOLLOW|O_NONBLOCK|O_CLOEXEC` 開啟（連結與替身不跟、FIFO 不等），`fstat` 必須是一般檔且 1–1,048,576 位元組，最多讀 1,048,577 位元組，遇 `EINTR` 重試。0 位元組、連結、資料夾、讀不到回 `unreadableFile`，超過回 `tooLarge`。內容放在 `UserWordsImportBuffer`，放掉時以 `memset_s` 清零。
    - 讀完回主執行緒用 `dry_run = 1` 預覽（分隔方式與欄位順序都自動），輸入法留著內容並發一個隨機的 token。預覽的 sheet 顯示新增、重複、無效、超出上限的數量與「第 N 行：原因」（最多 64 行，只有行號與原因，不帶檔案的文字），可以改分隔方式（自動／TSV／CSV）與欄位順序（自動／讀音在前／詞在前）重新預覽。每次預覽換一個新 token，舊的失效；「確認匯入」送的是畫面上那次預覽的 token，輸入法照那次的讀法寫入，全有或全無。沒有新詞或超出上限時不能按。打開時鍵盤焦點在「確認匯入」，不能按時在「取消」，不落在標題旁的 ⓘ。
    - **放棄就清掉**：確認（不論成敗）、取消、換另一個檔、sheet 或視窗關閉、連線中斷時，輸入法關掉自己的面板並把留著的內容清零。還在讀的檔用遞增的編號（`userWordsImportGeneration`）認：回來時編號已經換掉就清零、不留也不回應。
    - 核心回 5（正在不學習的地方組字）、6（放不下）、7（檔案不能用）與其他碼各有一句固定文字（`UserWordsText`）；碼 4 不重設引擎。
  - **「圈選加詞」**（`docs/spec/keys-and-composition.md` §4.1.7）：開關右邊有 ⓘ，和「速度優先」同一種排法，說明在 popover；偏好鍵 `userWordMarking`（Bool），預設關，未存值不寫偏好；改了立刻生效並取消正在圈選的一段，同步與背景重建引擎都重送。雙拼與漢語拼音排列時反灰、值保留，標題下面一行灰字「雙拼與漢語拼音不使用此設定。」，ⓘ 仍能按。
  - **選單的「自訂詞…」**直接打開清單：設定程式先收掉診斷預覽（一個視窗同時只有一個 sheet）、換到這一頁、把視窗帶到前面，再打開清單；清單已經開著就維持原樣，按過「完成」、正在等移除的回應時也留著。
  - **邏輯在 `UserWordsModel`**，畫面只綁定它；每種狀態的文字、提示與按鈕是 `UserWordsDisplay(info)` 一個函式，和 Windows、Linux 共用的那份各自對規格的表。
  - **一次只有一個請求在外面**。清單一頁一頁取（每頁 256 筆、最多 20 頁），全部到齊才換上；頁與頁之間版本變了就從頭再取，連續 3 次就顯示「讀不到自訂詞。」。每個請求 5 秒沒有回應就當沒收到（`UserWordsModel.replyTimeout`；換引擎會佔住輸入法的主執行緒，最久多久沒有量過）。
  - **任何改動之後都整份重取**，不論有沒有收到回應，不在這裡推算新的清單。移除送的是「清單版本＋整份清單裡的第幾筆」（不是搜尋後的列號）；連按幾列時排隊，隊伍記的是詞與讀音，輪到時才在當下的清單裡找位置，找不到就跳過。回「清單變過」時，詞還在就自動再送一次；刪除行與舊檔案不自動重送，因為使用者同意的是當時的行數。確認視窗記住打開當下的版本與行數，背後的清單重取不影響它。
  - **沒有收到清單時放棄的移除**（第一筆與它後面的清單都逾時，或還沒送就讀不到清單）不再送；下一份清單到的時候，還在裡面的就說「沒有移除，請再試一次。」。
  - **沒有收到回應的移除，只有可用的清單（state 1）裡沒有那個詞才算移除了**；沒開檔或不能用的清單本來就可能是空的，這時說「沒有移除，自訂詞的檔案現在不能用。」，按過「完成」也留著。
  - **「完成」等手上的事做完才關**：還沒送的移除，以及還沒有結果的移除、清除、刪除。做成的不擋，直接關；沒做成的（含清單讀不到）留著給人看，再按一次才關。sheet 關掉之後，還在畫面上的按鈕都不做事。
  - **比對用位元組**：Swift 的 `==` 把同一個字的兩種編碼當成相同，所以找詞用 `utf8`、搜尋用 `.literal`。列的識別（`Row.id`）是讀音與詞的位元組，不是位置：按住「移除」時清單換掉，那顆按鈕仍屬於按下時的那個詞。
  - **連點與按住不放只算一次**（`isRepeatedPress`）：移除一列之後，下一列會補到同一個位置，所以連點的第二下（`clickCount` 大於 1）與按住空白鍵的重複（`isARepeat`）不算另一次移除。`NSApp.currentEvent` 是最後一個事件，VoiceOver 觸發時可能是很久以前的，所以超過 1 秒的事件不看。
  - **sheet 關掉就丟掉清單**，還在路上的回應不收。鍵盤與 VoiceOver 的焦點在移除後移到下一列（沒有就上一列，再沒有就搜尋框），等回應時使用者已經走到別列的「移除」或搜尋框就不動；「讀取中…」與結果用系統的 announcement 報讀。
- **詞彙排序查詢**（「選字記憶」頁的「詞彙排序查詢…」，`InspectModel` 與 `InspectSheet`）：只供查看，不改任何設定與紀錄。填注音（音節之間空一格）或詞，前文可不填；按「查詢」去掉頭尾空格後送 `inspectReading`，輸入法呼叫唯讀的 `shanjie_engine_inspect_reading`，排序、衰減與分數都是核心算的。
  - **「注音鍵」**：查詢欄右邊的核取方塊（checkbox），只在標準與倚天排列出現。打開時，查詢欄和自訂詞的注音欄一樣直接打注音（`BopomofoInput`，見上），游標也回到查詢欄；關著時照常用輸入法打詞。以核取方塊呈現而不使用實心強調色按鈕，畫面上的主按鈕只有「查詢」。每次打開 sheet 都是關的（`InspectModel.bopomofoKeys`），前文欄不受影響。
  - 有結果時清單上方有一行灰字提示「同一讀音中，分數越高排越前（負數越接近 0 越高）。」。每個讀音一組，一列是名次、詞、來源（詞庫、補充詞庫、詞包、自訂詞、學到的新詞）、有沒有選字記憶與排序分數；展開才看到原始分數、調整（自訂詞、照前文記得、選過就記得、記憶已變淡、常用詞加分、敏感詞排後面、異體字排後面）、選字記憶是依哪一種前文（沒有、前文相同、前一個字相同、不分前文、新詞記錄）、記憶強度與上次使用的日期。名詞的說明在 ⓘ，也寫明分數通常是負的、越接近 0 排越前面。前文比對只有種類，不顯示記憶裡的前文。
  - 輸入法送出前把結果縮到最多 16 個讀音、合計 512 個候選（`SettingsHost.fitted`）：各讀音平均分，都留排在前面的，文字特別長而放不進一行時再減；有截掉、或到了核心自己的上限時 `truncated` 為真，畫面多一行說明。沒有候選的讀音不送。有任何分數不是有限值或欄位超出範圍時整份改回碼 4。
  - 問句超出連線帶得了的範圍（`SettingsCommand.acceptsQuery`：問句 1–128、前文 0–64 位元組，沒有 NUL）時在原地說明，不送出。5 秒沒有回應就放棄。sheet 關掉、視窗關閉或選單打開自訂詞的清單時，問句與結果都丟掉。
- 狀態列只有「學習已暫停（安全輸入）」與「選字記憶無法存檔」；「學習已暫停（此 App）」取自某一個輸入 session 的 client，設定視窗不屬於任何 session，所以只留在選單。

**view model 與同步**：`SettingsModel`（`ShanjieSettingsKit/SettingsModel.swift`，`ObservableObject`）是 view model，SwiftUI 畫面只綁定它；它依賴協定 `SettingsBackend`，自己不碰 `Shell`。它顯示的值全部來自最後一份快照，每個 setter 送一個指令。兩個實作：設定程式的 `RemoteBackend` 走 §9.4 的 pipe；`LocalSettingsBackend`（`ShanjieKit/Settings.swift`）在同一個程序裡直接呼叫 `SettingsHost`，只給 `ShanjieKitTests` 經由真正的 C 核心測。輸入法端的 `SettingsHost` 把每個指令交給和選單相同的 `Shell` setter；`Shell` 在任何設定改變時發程序內通知 `didChangeSettings`，`SettingsHost` 收到就送一份新快照（每次通知都送，拖滑桿也是，所以快照不讀外部狀態）。外部狀態（安全輸入、核心的寫入狀態、更新的通知權限）沒有通知，只在設定程式送 `refreshExternal`（視窗成為 key window 時；sheet 是另一個視窗，成為 key 時也送）與連線剛建立時讀，結果放在 `status`；視窗改診斷紀錄開關、清除或改了自訂詞之後也立刻重送 `status`。備份旗標不當場讀（`docs/spec/learning.md` §11.1）：`status` 帶記住的值，`refreshExternal` 另外在背景問一次，答案不同、或改旗標有了結果（成功或失敗）時由 `Shell.onBackupExcluded` 再送一次 `status`。自訂詞的 sheet 開著時，`status` 裡的 `userWords` 和手上清單的任何一項不同（不只版本：檔案不能用的原因可以在版本不變時換掉），就整份重取；有動作還沒收到回應時不取，反正回應之後會取。

驗證（`SettingsTests`）：每個控制項改的是和選單同一個 store 與 setter（`testPredictionFromTheWindowReachesStoreAndMenu`、`testAbbreviationFromTheWindowReachesStoreAndMenuAndFollowsPrediction`、`testEnglishFromTheWindowReachesStoreAndMenu`、`testEnglishIsGreyedInTheEtenLayout`、英文三個選項的案例、`testRerankFromTheWindowReachesMenuAndFollowsDemote`、`testDemoteFromTheWindowReachesStoreAndMenu`、`testLayoutPickerCallsSelectLayout`、詞包案例、`testBackupSwitchAndClear`）、`testStatusRows`、`testExternalStateIsReadOnRequest`；選單改了 model 跟著變。自訂詞：`UserWordsModelTests`（輸入法那一端由測試扮演：文字與狀態表逐字比對、分頁、版本變動、交錯或晚到的頁與結果、逾時、回到前景、排隊與放棄的移除、列的識別、連點與按住、確認視窗的版本、「完成」等什麼、每一種結果的文字；帶出注音的整詞、逐字、使用者改過、過期與沒有回應）、`UserWordsSettingsTests`（真的核心與暫存資料夾：每個指令、舊版本不動檔案、每個顯示出來的按鈕都有用；加一個詞後標準與漢語拼音都打得出來；四種排列帶出的注音；檔案的預覽、換讀法、確認、過期的 token、超出上限；取消與斷線時面板關閉、讀到一半與留著的內容都清零；同時只有一個面板；FIFO、連結、資料夾、0 與 1 MiB＋1 位元組拒收）、`InspectModelTests`（問句與每一種回應的文字、關掉就清空、平均分配與放進一行、超出範圍的回應、真的核心的答案、「注音鍵」的開關）、`BopomofoInputTests`（兩種排列的 41 鍵對規格的表也對真的核心，自動空格、從中間改、復原、放行與收下的鍵）。畫面本身（在設定程式的 target，沒有測試）只能實機看。

### 9.4 輸入法與設定程式之間的協定

- **傳輸**：兩條匿名 pipe，設定程式的 fd 0 是輸入法送來的事件、fd 1 是它送出的指令。每行一個 JSON 物件（UTF-8，以 `\n` 結尾）。行長上限：設定程式→輸入法 4 KiB（指令只有幾十位元組），輸入法→設定程式 256 KiB（診斷預覽最多 1000 行；自訂詞一頁 256 筆，最大約 44 KB；詞彙排序查詢最多 512 個候選，詞與讀音都是自訂詞能有的最長時約 119 KB）；超過就當協定錯誤（`LineSplitter`）。輸入法送出前先檢查：編不成 JSON（數字不是有限值）或超過行長上限的事件不送、連線不斷、記一行固定文字（`SettingsPipe.send`）。快照不會因為個別 App 設定太多而送不出去：超過上限時只帶放得下的前幾列（`SettingsHost.fitted`，一般約 5,600 列；保留小寫清單一律整份帶著，滿的時候約 17 KB，App 少約 400 列），視窗照常開；沒列出的設定照常生效，移除一列後會補上下一列。
- **握手**：兩邊一開始各送一次 `hello`，帶協定版本 `SettingsWire.protocolVersion`（訊息格式一改就加 1，現在是 5）與組建 ID。組建 ID 是 `scripts/build-app.sh` 每次組建產生的一個 UUID，同時寫進輸入法與設定程式的 Info.plist（鍵 `ShanjieBuildID`）；輸入法讀自己啟動時那份 bundle 的值，設定程式讀磁碟上的自己，所以更新後還在跑的舊輸入法開到新版的設定程式會被擋下（沒有這個鍵的組建，例如 `swift run` 與測試，兩邊都是 `dev`）。握手前只收 `hello`；輸入法在雙方核對成功之前不送任何快照或事件。對不上時設定程式停止讀取、顯示一行「請重新開啟輸入法」，按下後結束；輸入法關閉 pipe、不送 SIGTERM（讓那一行留得住），不採用它的任何指令，程序結束後回收。輸入法開始讀取後 10 秒內（`SettingsPipe.handshakeLimit`）沒收到 `hello`，就放棄這個設定程式（關閉兩條 pipe、送 SIGTERM，照下面的生命週期收尾）。**握手不是認證**：唯一的認證是持有這兩個 fd（只有輸入法 spawn 出來的那個子程序拿得到）；組建 ID 只防版本錯配，不可拿來當安全機制。
- **不阻塞**（`SettingsPipe`）：輸入法的寫端是 `O_NONBLOCK`；快照只留最新一份，其他事件照順序排隊（最多 64 個，再多就當對方卡住）；遇到 `EAGAIN` 就把沒寫完的那一段留著、等 write-ready 的 dispatch source。主佇列上的計時器在 `PIPE_STALL_LIMIT`（暫定 2 秒）內沒有任何位元組寫出去時放棄連線，由計時器而不是下一個訊息決定（只來快照、或什麼都沒來時照樣會放棄）。放棄＝關閉兩條 pipe，對還沒回收的子程序送 SIGTERM。讀端也有上限：每次可讀事件只 `read` 一次、最多 `SettingsPipe.readChunk`（16 KiB），處理完就回到主佇列，還有資料時 dispatch source 會再觸發；讀到 EOF 前已解出的指令照樣套用。輸入法的主執行緒從不在 pipe 上等待。fd 在 dispatch source 的取消處理裡才關閉：寫端等它上面每一個 write source 都跑完取消處理才關（`WriteEndCloser`）。寫端的 `F_SETNOSIGPIPE`、兩端的 `O_NONBLOCK` 與 `FD_CLOEXEC` 任一設定失敗，連線一開始就關閉。
- **SIGPIPE**：兩邊的寫端都 `fcntl(fd, F_SETNOSIGPIPE, 1)`，不設全程序的 `SIG_IGN`。`EPIPE` 一律當成對方已離開：輸入法關閉並回收，設定程式自行結束。設定程式那邊的寫入是阻塞的（輸入法一定在讀）。
- **失敗一律關閉**：握手後收到過長的行、格式錯的 JSON、不認得的訊息種類、不認得或缺少的 key、型別錯或超出範圍的值、第二個 `hello`，輸入法就關閉連線並回收，不走「半信任繼續」；設定程式收到格式錯的事件就結束。
- **輸入法→設定程式**：`hello`；`snapshot`（`SettingsModel` 讀的全部設定值，加上 `importBusy`、`models.tsv` 的模型列表、位置列舉（使用者安裝／系統安裝，不送路徑）與顯示名稱）；`status`（備份排除、安全輸入、學習不可用、診斷紀錄開關與是否為空、`userWords`：自訂詞清單的版本、狀態、原因、詞數、沒使用的行數、有沒有舊檔案，不含任何詞）；`updates`（關於頁的更新狀態，含 `checkInterval`；啟動時讀回的上次檢查時間不是有限值、或較新的版本不是 1–32 個以數字開頭的英數字與 `.`、`-`、`+` 時，當作沒有，後者連「有新版」的結果一起丟掉）；`show(page)`；`showUserWords`（同 `show`，並打開自訂詞的清單）；`close`；`diagPreview(id, text)`（只回應明確的請求）；`userWords(id, offset, page)`（一頁自訂詞，附和 `status` 相同的那幾項）；`userWordsDone(id, code)`（0 完成、3 失敗、7 無法使用、8 清單變過；核心的其他回傳碼一律當 3）；`userWordsImportResult(id, 結果)`（加詞的四個指令共用：核心的碼 0、2–7，或輸入法自己的 101 取消、102 忙、103 太大、104 讀不了、105 token 過期；碼 0 時有新增、重複、無效、超出上限的數量、有沒有寫入、最多 64 筆行號與原因，預覽另帶 token）；`inspectResult(id, 結果)`（核心的碼 0、2、3、4，`truncated`，最多 16 個讀音、合計 512 個候選）。圖示不經 pipe：設定程式唯讀讀宿主 bundle（往上三層）的 `AppIcon.icns`。
- **設定程式→輸入法**：`hello`；`set(key, value)`，key 是封閉列舉（各 `Bool` 開關、鍵盤排列、強度、Shift 側、標點排列、雙拼方案、空白鍵、聊天／書面、模糊音位元 0..<6、半形符號位元 0..<27、玻璃深淺 0…1 的有限值）；動作 `clearLearning`（只開輸入法現有的確認框）、`setBackupExcluded`、`removeAppProfile(bundle)`（只接受現有的 key、長度有上限）、`setDiagLog`、`diagPreview`、`copyDiag(id)`、`closeDiagPreview`、`checkNow`、`setAutoCheck`、`setUpdateCheckInterval`（嚴格只收 `UpdateCheckInterval` 六組封閉秒數預設，其餘丟 `SettingsWireError.badField` 並斷線）、`setNotify`、`install`（只在有可用更新時接受）、`openNotificationSettings`、`importShuangpin`、`cancelShuangpinImport`、`resetShuangpinScheme`、`resetHalfPunctMask`、`addEnglishKeepLower(word)`、`removeEnglishKeepLower(word)`、`clearEnglishKeepLower`、`refreshExternal`、`listUserWords(id, offset)`、`removeUserWord(id, version, index)`、`discardUnreadable(id, version, what)`（`what` 1 是沒使用的行、2 是舊檔案；`version` 0 不是任何清單的版本，核心只會重讀檔案，「重試」用它）、`clearUserWords(id)`、`addUserWord(id, reading, word)`、`pickUserWordsImport(id)`、`previewUserWordsImport(id, token, format, columns)`、`commitUserWordsImport(id, token)`、`cancelUserWordsImport`、`inspectReading(id, query, left)`。每個都不帶網址、路徑或檔案內容；只有 `addUserWord`、`inspectReading`、`addEnglishKeepLower` 與 `removeEnglishKeepLower` 帶使用者打的字，長度與字元有上限（§9.3；後兩個是 1–32 個英文字母，不合就關閉連線），移除自訂詞只送第幾筆；保留小寫清單一次只送一個字，因為整份可以比這個方向的行長上限（4 KiB）長；外部連結（網站、GitHub、贊助）由設定程式自己以 `NSWorkspace` 開編譯期常數。
- **自訂詞與查詢的指令一定有回應**（`cancelUserWordsImport` 除外，它不用回）：沒有引擎或沒有開檔時，清單回「沒有開檔」的空頁、改動與加詞回 7、查詢回 3，不靜靜丟掉；節流（`SettingsThrottle`）也不管它們，裡面的文字不會變成節流的鍵。`pickUserWordsImport` 等使用者選完才回，取消選檔回 101；選檔中送來的 `cancelUserWordsImport` 會讓那一次沒有回應，因為設定程式已經不等了。`id` 由設定程式給，從 1 遞增，事件帶回同一個；設定程式只收正在等的那個 `id` 與那個 `offset`。清單的版本是 64 位元亂數，JSON 的數字放不下，用 16 個小寫十六進位字元傳，別的寫法不收。輸入法不留送出去的那一頁：移除時向核心再取那一筆、比對版本，不合就回 8，什麼都不動。這些事件在設定程式端要和這個組建自己會寫出的位元組完全相同才收（多出的鍵也不收）；加詞與查詢的回應另外檢查範圍（`isValid`）。token 和清單版本同一種寫法。
- **驗證**：每行在輸入法端先解碼成封閉的 Swift 型別（`SettingsCommand.decode`），轉不了就關閉連線；線上值永遠不會走到 `precondition`。雙拼方案選「自訂」而沒有可載入的方案檔時，`Shell.applyShuangpinScheme` 自己退回微軟雙拼（快照的 `hasCustomShuangpin` 可能比檔案舊）。同一次讀取裡同一個設定只留最新的值（`SettingsPipe.coalesced`，拖滑桿一次送幾十個）；鍵盤排列和其他設定一樣每次都立刻套用；`refreshExternal` 與 `checkNow` 間隔不到 1 秒的丟掉；會在主執行緒做同步工作的指令（雙拼方案、匯入、恢復預設、診斷預覽、安裝更新、開通知設定、清除選字記憶）同一種間隔不到 0.5 秒的丟掉（`SettingsThrottle.heavyInterval`）。連線一關閉，同一次讀取裡剩下的指令不再套用。診斷預覽的 id 是隨機數（1…2⁵³），下一個連線猜不到上一個的 id；預覽超過 256 KiB 的行長上限時，從最舊的紀錄丟起（第一行標頭保留），預覽與複製的是同一份文字。
- **生命週期**：`close`（`Updates.closeSettings`，開「善解更新」與通知設定之前）送出後以主佇列計時器等，不阻塞：設定程式結束並回收後，或 1 秒到了還沒結束（此時送 SIGTERM），才接著開「善解更新」或通知設定（`SettingsLauncher.close(then:)`）。連線關閉後還沒結束的設定程式在 2 秒後收到 SIGKILL，送出後立刻再走一次回收；握手對不上而留著「請重新開啟輸入法」的那一個給 60 秒（暫定值，`SettingsLauncher.closeGrace`、`killGrace`、`mismatchGrace`）。握手完成前就要關時（視窗還沒出現，`close` 送不出去），直接關閉連線、送 SIGTERM，不讓晚到的 `hello` 再把視窗開出來。回收用程序的 dispatch source 加 `waitpid(WNOHANG)`，還不能回收時每 50 ms 再試，最多 40 次，不在主執行緒阻塞。回收後先把設定程式結束前寫進 pipe、還沒讀的指令讀完並套用（最多 8 次讀取，不再回送任何事件），再關閉連線：程序的結束事件可能比讀取事件先到，關窗前最後一個改動不會遺失。連線關閉時輸入法丟掉診斷預覽與上一次的匯入錯誤、取消兩種匯入（自訂詞的檔案內容清零）並關掉自己開的匯入面板；開匯入面板時送出的快照若發現設定程式已離開，就不開面板，面板關掉時連線已關閉也不讀檔；節流與停滯的計時都用單調時鐘（`systemUptime`），調系統時間不影響；匯入面板開時把輸入法叫到前面，面板關掉後把原本在前面的 App 叫回來。
- **spawn**：兩條 pipe 一建立就設 close-on-exec；子程序的訊號遮罩清空，SIGTERM、SIGPIPE、SIGHUP、SIGINT 回到預設處理（`POSIX_SPAWN_SETSIGMASK`、`POSIX_SPAWN_SETSIGDEF`）。正式版 spawn 前的簽章核對用 `kSecCSStrictValidate`、`kSecCSCheckAllArchitectures`、`kSecCSCheckNestedCode`。
- 兩個程序都照 §6.1 的日誌規則。設定程式不記任何東西；輸入法這一層只記三種固定文字：設定程式異常結束（不是結束碼 0，也不是輸入法送的 SIGTERM／SIGKILL）、設定程式送來解不開的內容而關閉連線，以及有事件送不出去（編不成 JSON 或超過行長上限）。

驗證：`SettingsProtocolTests`（每個指令與事件的編解碼往返；滿一頁最長的自訂詞與最大的查詢結果放得進行長上限；每個 key 的超範圍、型別錯、NaN、未知值、過長的行、未知 key、多出的 key 都拋錯不 trap；隨機改壞的指令不是被拒就是在範圍內；編不成 JSON 的事件回報失敗）、`SettingsPipeTests`（設定程式結束前寫進的指令在回收時讀完並套用、讀端完全不讀時在上限後放棄、持續讀一點就不放棄、放棄時兩端都關閉且測試自己啟動的子程序收到 SIGTERM、大量指令分多次讀取且一則不少、診斷預覽不超過行長上限且保留標頭與最新紀錄、握手前只收相符的 `hello`、握手前除了 `hello` 不送任何事件、期限內沒有 `hello` 就關閉、同一次讀取的合併、送不出去的事件略過而連線不斷）、`LogTests`（帶標記的指令、送不出去的事件、診斷預覽、自訂詞與查詢的每個指令、帶標記的匯入檔與格式錯的行走過真的 pipe，日誌裡沒有任何標記；帶文字的指令不進節流）、`SelectionKeysShellTests`（選字鍵：未存值與不認得的值、字母與數字選到同一格、編號那一組送到面板、第一個引擎、原地換排列之後與背景重建後的引擎、未進入與進入的預測列、開著的窗換編號、雙拼與漢語拼音反灰且值保留）、`UserWordMarkingShellTests`（圈選加詞：預設值、三次建引擎、反灰、選單的項目）。

## 10. 關於頁的模型列表

設定「關於」頁的「模型」一節列出這一版內附的每個模型，每列顯示中文名與對外名稱（`LabeledContent(中文名, value: 對外名稱)`）。資料來自輸入法 bundle 的 `Resources/models.tsv`（格式、建置檢查與雙向核對見 `docs/spec/models.md`），由輸入法讀、放進快照送給設定程式（§9.4），目前七列，依序是通語、辨類、承接、連文（書面）、連文（聊天）、會意、常談。

- `ModelList.parse(_:)`（`ShanjieSettingsKit`）：列的順序照檔案；檔案必須以換行結尾、沒有 CR、每行剛好四個非空欄位，任何一項不符整份視為不可讀，回 `[]`，這時整個「模型」一節不顯示。它不重複 shell 檢查的 SHA-256 與重複檔名規則。`ModelList.load(from:)` 在檔案不在或讀不了（開發環境、測試）時回 `[]`。
- 位置：「善解輸入法」（版本，`0.0.0` 顯示「開發版」）之後、「更新」之前；沒有說明文字，維持關於頁的簡潔。其餘各節（更新、網站連結、授權說明）見 `docs/spec/install-and-update.md`。

驗證：`ModelListTests`（`testRowsInFileOrder`、`testEmptyFileHasNoRows`、`testRowWithTheWrongFieldCountMakesTheFileUnreadable`、`testMissingFileHasNoRows`、`testShapesTheBuildRefusesAreUnreadable`、`testTheRepoListHasTheSevenModels`）。名稱與 `docs/releases/README.md` 的命名表是否一致由審查核對（建置不檢查名稱）。

## 11. 驗證

- `make test-swift`（`swift test --package-path macos`）：`ShanjieKitTests` 的測試資料由 `Support.swift` 的 `TestData.files` 列出（`data/lexicon/*` 與 `data/lm/*` 的符號連結拼成和 App 的 `Resources` 相同的資料夾）；缺檔就失敗並說明怎麼取得，不跳過（唯一的選用項目是 `testBenchmark`）。測試一律經過真正的 C 核心。
- 殼層測試用 `FakeClient`（模擬文字框，`insertText` 會取代組字）與 `FakePanel`，`Controller` 是 `Session` 加 `FakeClient`，把它設成 `nil` 等於 IMK 釋放 controller。涵蓋：打字送出、候選顯示與數字選字、帶 Caps Lock 的鍵不處理、組字中按表外鍵先送出、`commitComposition`、回傳碼非 0 的路徑（之後核心的組字也是空的）、聊天與書面設定可觀察的差異、組字擁有者三種情形（A 組字中對 B 按鍵、擁有者被釋放後 B 按鍵、B 組字中 A 的 `deactivate` 晚到）、擁有者改變時重設設定、安全輸入時擁有者的 `deactivate` 丟棄組字、非擁有者的 `deactivate` 不碰共用候選窗；拿掉擁有者檢查或把 `shanjie_engine_key` 改成固定回傳非 0 時至少一個測試要失敗。
- 換鍵盤排列（`LayoutSwitchTests`，真的 `Resources`、真的核心）：同一個殼依序走完 12 種換法，每次都從組字到一半換，之後逐鍵和一開始就是該排列的殼比對（組字、候選窗、送出的字、選單、設定快照），引擎是同一個物件、沒有建置；選同一個排列時組字留著；掛上閒置計時器；雙拼方案（國標留著、離開期間改回微軟、自訂檔不見退回微軟）；詞包或載入模式在背景建置中與建好在等時換排列，只建一次、三樣都對；`set_layout` 失敗（現行引擎、背景建好的引擎）與沒有引擎時同步建一個，每個引擎恰好釋放一次；學過的字還在，寫檔失敗的「忘記」不會因換排列而復原。
- 詞包切換（`PackSwitchTests`，真的 `Resources`、真的核心、手動完成的 `HeldPackBuilder`；檢查用的詞是 ㄏㄨㄣˋ ㄉㄨㄣˋ ㄓ ㄓˋ，有動漫詞包是「混沌之治」）：切換返回時現行引擎不變、仍打得出詞包的字；完成後換上並移除（或加回）詞包、收到 `didChangeSettings`；組字中（注音、未完成符號、數字緩衝、英文）不換、不送出，組字結束才換；連續切換最多建兩次、存活引擎 ≤ 2、共用部分 handle 在 `new_shared` 完成之後才釋放；切回原值不再建；建置失敗（缺必要的詞庫檔，或後段才失敗的 `std-exempt.tsv`）留在現行引擎、`engineBuilds` 多 2、補回檔案後下一次切換換得上；壞詞包與缺檔的詞包照 `docs/spec/lexicon-and-packs.md` §4.3 退讓、`loadedPackMask` 與 `packMask` 不同照樣換上、之後不再建；換上時重送設定；建置中換排列不作廢；每個引擎與共用部分 handle 恰好釋放一次（含 `Shell` 在建置中被釋放）；沒人要的引擎交給建置器佇列釋放、不在切換的呼叫裡釋放；有小模型（及可選常談表）才走共用路徑；等著換上的結果在下一次切換的當下交給建置器（交出計數加 1、flush 後釋放恰好一次）；`QueuePackBuilder` 真的在另一條執行緒建、主執行緒換上、之後打得出字。突變（逐一做、每個都要以斷言失敗）：`setAcgPack` 仍同步重建、換上時不檢查組字、不檢查過期、失敗時清掉現行引擎、換上時不重送設定、過期比 `loadedPackMask`、切換時不釋放等著換上的結果。
- 詞包切換的主執行緒時間（`PackSwitchBenchTests.testBenchmarkPackSwitch`，沒有 `SHANJIE_BENCH=1` 就 `XCTSkip`）：用 App 的佇列建置器、真的 `Resources` 與 release 核心、測試自己產生的合成選字記憶檔（50,000 筆一般加 2,000 筆新詞），動漫詞包關開交替切 10 次，各量 `setAcgPack` 呼叫、換上那一步與切換到換上，印三行 `pack-switch bench:`，斷言呼叫最長 ≤ 5 ms、換上最長 ≤ 50 ms。指令：`make rust` 之後 `SHANJIE_BENCH=1 swift test -c release --package-path macos --filter testBenchmarkPackSwitch`（在閒置窗跑）。
- 載入 LM 失敗的重建（`RebuildAfterLMTests`，真的 `Resources`、真的核心，直接呼叫 `PackBuild.run`；`load_lm` 的回傳碼可由測試代答）：重建一次就好、第一個引擎在建第二個之前釋放恰好一次；兩次都失敗時留下沒有模型的引擎、不再試；模型檔不在、沒有要詞包、留下的引擎沒有詞包時不重建；重建用退讓後的遮罩；重建時詞包檔壞了、不見了，或必要的詞庫檔不見了；記憶體優先下就地改 `packs-default.sjpk`（測試自己的複本）一個位元組，核心真的回 3，重建後有模型、打得出詞包的字；背景切換從檔案建時換上的是第二個引擎。
- 從檔案建引擎的時間（`PackSwitchBenchTests.testBenchmarkFileBuild` 與 `RebuildAfterLMBenchTests.testBenchmarkRebuildAfterLM`，沒有 `SHANJIE_BENCH=1` 就 `XCTSkip`，指令同上，換掉 `--filter`）：前者量從建 `Shell` 到引擎可用的時間與那時的 `phys_footprint`，每個行程一個樣本；後者量重建一次多花的時間。兩者只印數字，不設上限。
- 雙拼方案（`ShuangpinTests`，真的核心）：三套方案各有不同的按鍵（微軟 `nihk`／`kl`、國標 `nihc`／`kk`、小鶴格式的自訂方案 `nihc`／`kd` 都打出「你好」與 ㄎㄞ）；切到國標立即生效、重建引擎與背景換詞包後仍在；INI、Rime YAML、vChewing JSON 三種格式的匯入立即生效、顯示清理過的檔名、切回內建再切回自訂不必重匯、「恢復預設」刪檔清名；組字中切換清掉組字區、丟掉排隊的工作、正在跑的工作回來不套用；啟動或換詞包時方案檔不見或損壞、偏好設定被竄改（沒有檔卻選自訂、檔名是數字）都 fail closed 到微軟雙拼並同步設定視窗；匯入一次只能一個、取消的結果丟掉；方案檔資料夾或檔案是連結、暫存檔是連結、FIFO、0 與 65,537 位元組都拒收（65,536 收），權限 0700／0600；選單與設定只寫「雙拼」、其他排列不顯示方案。日誌（`LogTests`）另跑一輪帶標記的路徑、檔名與方案內容（成功、失敗、找不到檔、切換、竄改、恢復預設），都不出現在日誌與標準輸出入。
- `scripts/check-app.sh`（對建出來的 bundle）、`scripts/check-installer.sh`、`make selftest-bundled`：§1.2、§6.3。
- 實機才看得到的：候選窗的玻璃樣子、深淺色、位置與動畫順不順、閃爍、直排預測列貼近螢幕下緣的行為、設定視窗的置中與夾回、VoiceOver。

## 12. 已知限制與設計取捨

- 換到雙拼或漢語拼音後馬上打字，第一個需要查詢表的按鍵要等核心把表建好（§2.1）；剛換到雙拼就在設定視窗換雙拼方案也要等同一張表。切換詞包不阻塞（§2.1）；切換之後要等背景建好新的詞包層才生效（只重建詞包這一層，常開的詞庫不重建；在組字中則要等組字結束），期間打出來的字還是舊詞包的結果。建置期間新舊兩個引擎並存，但共用常開的詞庫與模型，多出來的只有新的一層與一張單音節詞條的小表（`docs/spec/decoder.md` §5）。生效時間與並存記憶體的數字在閒置窗量測之後填入研究紀錄，這裡不寫未量的數字。
- 安全輸入只在擁有者的 `deactivate` 檢查，其他送出路徑不檢查：`IsSecureEventInputEnabled()` 是全系統旗標，任何 App 開著時，點別處、切換排列或換擁有者都會悄悄丟掉打到一半的字。
- 選取移動時，組字區不會像蘋果那樣即時換成選取的候選。
- 橫排網格的第一個候選是多字詞時，候選窗對齊的是游標前一個字（§8.3）。
- 從來沒給過行位置的 App（`lineRect` 一直回 `nil`），候選窗放在主螢幕可見範圍的左下角；有行位置的 App 不受影響。
- 直排預測列的「換方向」只有 API 與測試走得到（§8.6.1）；`NSGlassEffectView.tintColor` 在 macOS 26 上的效果、動畫被取代時的行為（§8.4）都沒有用錄影驗證；macOS 26 以前的 `FallbackGlass` 只在 macOS 14.7.5 實機看過能用，沒有和 macOS 26 的玻璃並排比過。
- 自訂詞的檔案壞了，要等到有人改清單才看得出來：列出只讀記憶體（`docs/spec/user-words.md`）。
- 自訂詞清單、正在加的詞與詞彙排序查詢的文字在設定程式與 pipe 兩端的記憶體裡（JSON 緩衝、Swift 字串、SwiftUI 畫面元件），用完後釋放，但不補零；匯入的檔案內容不在此列，輸入法放掉時清零。
- 範例候選列與真的候選窗的玻璃深度（一個在設定視窗的背景上、一個在 App 上）是否一致沒有比較過。
- 不做：直排的「常用」標籤與底下的分頁、字級設定、表情候選、展開網格底部的「詞頻／部首／表情／拆字」分頁。

## 13. 診斷紀錄

偶發問題（例如單按 Shift 偶爾卡在英文、偶爾完全沒反應）在測試裡重現不了，所以殼在記憶體裡記一份切換、換 App 與修飾鍵事件有沒有送到輸入法的紀錄，由使用者自己複製、自己貼給開發者。善解不自動送出，也不新增任何連線。程式在 `ShanjieKit/DiagLog.swift`。

### 13.1 記什麼

兩個環狀緩衝，各自滿了丟掉最舊的：`shift` 最多 200 筆（`DiagLog.shiftLimit`），其他事件最多 800 筆（`otherLimit`）；Shift 很常按（大寫字母），分開才不會把切換與換 App 的紀錄擠掉。每筆是單調時鐘的秒數（`CLOCK_MONOTONIC`，睡眠時照樣計時；`systemUptime` 不算睡眠，會把睡前的事件顯示得比實際近）、事件與下列欄位，沒有其他欄位。

| 事件 | 何時記 | 欄位 |
|---|---|---|
| `shift` | `ShiftTap` 在 Shift **放開**時判斷之後；按下不記；按下到放開之間有 `keyDown`（打大寫字母或符號）的那一次不記；有 Shift 按著（或按鍵的旗標帶 Shift）時打過鍵，就只記 `toggled`，直到兩個 Shift 都放開、或有一次乾淨的按放（放開的那一鍵有按下紀錄、按下之後沒有按鍵；這一次本身照清掉之前的標記判斷，不是 `toggled` 就不記）為止（兩個 Shift 交疊時被打斷的那一側的紀錄會被另一側取代，它的放開不能拿來分辨大寫；乾淨的按放是在最後一個鍵之後才按下的，每次放開都清掉按下紀錄，所以之後的紀錄只看之後的事件；只等兩個 Shift 都放開的話，另一側的位元殘留時會一直少記）；`isSecureInput()` 為真時不記；「單按 Shift 切換中英」關著時不處理 `flagsChanged`，也不記 | 左或右、結果（`ShiftTap.Outcome`） |
| `toggle` | `toggleAscii` 之後 | bundle ID（`toggleAscii` 已讀的那一次）、切換後的中英、提示有沒有畫出來（`showShiftHint` 的回傳，沿用它那一次的位置讀取） |
| `activate`、`deactivate` | `activate` 讀過 bundle 之後；`deactivate` 每一次，不是擁有者的也記 | bundle ID（`activate` 讀的那一次；`deactivate` 不讀，用 session 記住的 `bundle`）、這個 session 是不是擁有者、當下的 `engineAscii` |
| `owner` | `claim()` 回 true、呼叫處讀完 bundle 之後（`activate`、`handle`、`toggleAscii`、`toggleAppChat`） | 新擁有者的 bundle ID（呼叫處讀的那一次） |
| `ascii` | `pushAscii` 真的改了狀態；`applyShiftToggle` 關掉開關、沒有擁有者時直接改 `engineAscii` 的那一支 | bundle ID（session 的 `knownBundle`；沒有擁有者時 `-`）、新狀態 |
| `flags` | 緊接在同一次 `deactivate` 那一行之後、同一個時刻；只在這個 session 有一段沒作廢的區間、系統的修飾鍵事件數有增加時記（見下面「`flags`」） | bundle ID（同 `deactivate` 那一行：session 記住的 `bundle`）、`all`／`some`／`none` |

`ShiftTap.Outcome`：`toggled`，或不算的原因，每條退出路徑一個值。放開時依序判斷，幾個同時成立時取第一個：(1) 沒看到按下（`noPress`）；(2) 放開的是另一側的鍵（`otherKeyReleased`）；(3) 按下時記下的原因：其他修飾鍵（`modifierAtPress`）先於 Caps Lock（`capsLockAtPress`）；(4) 按下之後另一個修飾鍵動了（`modifierBetween`，只在按下時沒有原因時記）；(5) 另一側 Shift 的狀態和按下時不同（`otherSideChanged`）；(6) Control／Option／Command／Fn 按著（`modifierAtRelease`）；(7) Caps Lock 開著（`capsLockAtRelease`）；(8) 超過 `SHIFT_TAP_MAX`（`tooLong`）；(9) 之間有滑鼠按鍵（`mouse`）；(10) 以上都不成立、原本會切換，但放開的不是「用哪一側的 Shift」選定的那一側（`wrongSide`，取代 `toggled`）。沒看到按下是 `ShiftTap` 被重設，或啟用時 Shift 已按著；兩個 Shift 先後按下時第二次按下取代第一次的紀錄，結果是 `otherKeyReleased` 再 `noPress`。被 `keyDown` 打斷優先於任何原因：打斷了就不記。剛完成的那一對按放原樣再送一次時（`docs/spec/keys-and-composition.md` §9.1），重送的那一對不記。切換與否和加紀錄之前完全相同（「打過鍵」的標記只決定記不記，不影響切換）。

**`flags`：修飾鍵事件有沒有送到輸入法。** 單按 Shift 完全沒反應時，上面的事件一筆都沒有，分不出是輸入法沒收到那次 Shift，還是收到了卻走了不留紀錄的路徑；`flags` 把系統的 `flagsChanged` 累計數和輸入法收到的數量比成三個值。

- **兩個計數**：系統的累計數經注入的 `Shell.flagsCounter` 讀（App 傳 `CGEventSource.counterForEventType(.combinedSessionState, eventType: .flagsChanged)`，不需要權限（虛擬機實測：沒有任何隱私權限的一般程序與沙盒裡的輸入法程序都讀得到，單按 Shift 三次後用 `open -a` 換 App 記成 `all`）；`Shell.init` 的預設值永遠回 0，所以測試建的殼不記 `flags`）。收到的數量是 `Shell.flagsSeen`：任何 session 的 `handle` 收到 `flagsChanged` 就加一，在 `handle` 的第一行，早於「引擎還沒建好」與「單按 Shift 切換中英」開關的判斷。兩個都是 `UInt32`，會繞回，增量用無號減法。
- **區間**：每個 session 從 `activate` 到它自己的 `deactivate` 是一段。`activate` 時這個 session 沒有區間才記下起點（兩個計數當下的值）；已經有（沒有 `deactivate` 就再 `activate`）就保留原本的起點。`deactivate` 時有區間才結算，然後捨棄起點；沒有區間的 `deactivate`（重複的、程序啟動前就啟用的）什麼都不記。不是擁有者的 session 照樣結算自己的區間。程序剛啟動沒有特別處理：第一個 `activate` 就是第一段的起點。兩個 session 之間沒有 session 啟用的空窗不記。
- **增量是整個程序的**：兩個 session 的區間可以重疊（IMK 可能先送下一個 App 的 `activate` 才送上一個的 `deactivate`），重疊那段的事件兩段都算進去。所以這一行的意思是「這個 App 的這段期間，整個輸入法程序收到的修飾鍵事件和系統的比較」，不是「送給這個 session 的」。
- **三個值**：系統增量是 0 時不記；收到的增量 ≥ 系統增量記 `all`（重複送達會讓收到的比系統多，也算 `all`）；收到的增量是 0 記 `none`；其餘記 `some`（`DiagLog.delivery`）。
- **不記的情形**：
  - 診斷開關關著：不記，也不保留起點；開關關掉、打開或 `storeChanged()`（緩衝清空，`DiagLog.onClear`）時，所有 session 的起點都捨棄，那一段不記。
  - 「單按 Shift 切換中英」在這段的 `activate` 或 `deactivate` 時是關的：不記。
  - 安全輸入：區間中任何一個觀察點 `isSecureInput()` 為真，這一段就作廢、不記。觀察點是任何 session 的 `handle`（每一次按鍵與修飾鍵事件）、`activate` 與 `deactivate`，作廢記在當時每一段開著的區間上；沒有區間開著時不問 `isSecureInput()`。殘留的風險：安全輸入期間輸入法如果完全收不到事件，也沒有任何 session `activate` 或 `deactivate`，就觀察不到那段安全輸入（`docs/spec/privacy.md` §11）。
- **原始計數不離開記憶體**：起點只以 `UInt32` 存在 `Shell` 裡，區間結束、開關改變時捨棄；`flagsSeen` 是累計數，留在記憶體裡到程序結束。兩者都不進 `Logger`、`print` 與匯出，也不參與三值以外的任何計算。
- **判讀**：
  - `none`：這個 App 的這段期間，系統有修飾鍵事件，輸入法一個都沒收到。這是「沒送到」最強的訊號。
  - `some`：有一部分沒收到。常見而無害的來源：用 ⌘Tab 換 App 時 Cmd 的放開落在區間外（虛擬機實測：單按 Shift 三次後用 ⌘Tab 換 App 記成 `some`）；Caps Lock、Fn；其他軟體合成的修飾鍵事件（自動化工具、改鍵工具的虛擬鍵盤）；剛按完就換 App 時事件還沒送到〔推論〕。所以單看一筆 `some` 不能斷定 Shift 沒送到，要看分布：同一個 App 大多是 `some` 或 `none`、其他 App 大多是 `all`，才指向那個 App。
  - `all`：這段期間的修飾鍵事件都送到了。那段期間如果有一次 Shift 沒反應，原因就在輸入法收到之後，例如不留紀錄的判斷路徑。
- `flags` 放在「其他事件」的緩衝，每次換 App 最多多一行〔推論：換 App 的紀錄能涵蓋的時間約縮短兩成〕。切換、組字、選字的行為和加這個事件之前完全相同。

- **不新增客戶端讀取**：bundle ID 只用呼叫處已經讀到的值或 session 記住的值（`flags` 沿用 `deactivate` 那一行的），提示的位置只讀一次。
- **bundle ID 先清理**（`DiagLog.clean`）：1–255 個 `[A-Za-z0-9._-]` 照記；其他的記 `?`；nil 或空字串記 `-`。這是唯一的字串欄位，其他都是列舉或布林。
- **永遠不記**：打的字、組字、候選、預測列、前文、學習內容、按鍵的字元或鍵碼（Shift 的左右除外）、修飾鍵事件的次數（`flags` 只記三個值，不記是哪個修飾鍵）、視窗標題、網址、文件內容。
- **只在記憶體**：不寫檔、不用 `Logger`、`print` 或檔案 I/O，不進學習檔；輸入法程序結束就沒了。

### 13.2 匯出格式

第一行 `shanjie <版本> macOS <x.y.z> exported <匯出時刻，ISO 8601 UTC>`；之後一行一筆、舊的在前，時間寫成匯出前幾秒（`-12.345`），不寫時刻：

```
-12.345 shift left toggled
-12.345 ascii com.apple.TextEdit en
-12.345 toggle com.apple.TextEdit en hint
-3.000 deactivate com.apple.TextEdit owner en
-3.000 flags com.apple.TextEdit all
-2.900 owner com.apple.Safari
-2.900 activate com.apple.Safari owner zh
```

每一行都在一個封閉的文法裡：事件名稱、固定的列舉值（`left`／`right`、`Outcome` 的值、`en`／`zh`、`hint`／`nohint`、`owner`／`notowner`、`all`／`some`／`none`）與清理過的 bundle ID。`flags` 那一行是 `flags <bundle> all|some|none`，沒有數字欄位。

### 13.3 設定與複製

- 設定視窗的「診斷」頁（§9.2）：開關「記錄偶發問題的診斷資料」，預設開，UserDefaults 鍵 `diagLog`（沒存過算開）；灰字說明「只存在這台 Mac 的記憶體裡，不會自動送出。會記下放開 Shift 時算不算單按（按著 Shift 打字時不記）、切換中英、換 App 的時間與 App 的識別碼（例如 com.apple.TextEdit），以及每段期間 Shift 等修飾鍵是否都送到了輸入法（和系統的總次數比對，只記全部、部分或沒有，不記次數與哪個鍵），不記你打的字。紀錄留到輸入法結束，可能涵蓋好幾天；安全輸入時不記 Shift；輸入法察覺到安全輸入的那一段，這一項也不記；切換中英照記。」關掉時兩個緩衝都清空、之後不再記；打開時也清空，從空的開始。在設定視窗以外改這個鍵（`defaults write` 寫容器的偏好檔）時，殼經 KVO 收到 UserDefaults 的變更通知（`DefaultsDiagLogStore`），不看新值、一律清空兩個緩衝（`DiagLog.storeChanged()`；關了又馬上打開，兩次寫入可能都在處理通知之前落地）；通知處理之前，關著就算空的（不匯出、按鈕反灰）。預覽開著時緩衝被清空過（`DiagLog.clears` 和開預覽時不同），按「複製」不寫剪貼簿、直接關掉。收不到通知的情形，舊紀錄會留到下一次清空：系統把「關再開」合併成沒有變更、直接改偏好檔而不經 `cfprefsd`、`defaults write <bundle id>` 寫到容器以外的一般網域（輸入法讀不到）。
- 按鈕「複製診斷紀錄…」：設定程式送 `diagPreview`，輸入法匯出全文、記下這份預覽的 id 與當下的 `DiagLog.clears`，以 `diagPreview(id, text)` 送回；設定程式用 sheet 顯示要複製的全文（唯讀、不能選取的文字：選取後按 ⌘C 會走一般的複製、繞過下面兩項保護；加「取消」「複製」），按「複製」才送 `copyDiag(id)`（不帶文字），由輸入法把它記著的**同一份文字**寫進剪貼簿：id 不是它最後匯出的那份、或 `DiagLog.clears` 已經變了，就不寫；不論寫不寫，那份預覽都作廢（「取消」送 `closeDiagPreview`）。診斷紀錄的文字只由輸入法寫進剪貼簿；設定程式只在使用者於試打框自己拷貝、剪下、貼上時用到剪貼簿。緩衝是空的時按鈕反灰（緩衝沒有變更通知，空不空在開窗、視窗成為 key window 與切換開關時讀）。
- 寫剪貼簿：`prepareForNewContents(with: .currentHostOnly)`（不經通用剪貼板同步到其他裝置），再用一次 `writeObjects` 寫一個同時帶純文字與 `org.nspasteboard.TransientType`（剪貼簿管理程式的慣例：不記進歷史）的項目，讀剪貼簿的程式不會先看到沒有標記的文字。之後由剪貼簿處理；系統自己的剪貼簿歷史（macOS 26 Spotlight）是否理會這個標記沒有文件，也沒有量過。
- 介面都是系統元件（`Toggle`、`Button`、`sheet`、`NSPasteboard`）。不用存檔面板：那要多一個沙盒權限（`docs/spec/privacy.md` §2），剪貼簿不用。

### 13.4 驗證

`DiagLogTests`：
- `testRecordingAddsNoClientRead`：`activate`、`deactivate`、`commitComposition`、Shift 切換、`toggleAppChat` 與按鍵各一步，在 Shift 切換開與關兩種設定下，bundle ID、文字讀取（`selectedRange`、`markedRange`、`attributedSubstring`）、游標位置與行位置的讀取次數等於加紀錄之前量到的常數（之後的改動都記在測試的註解裡，其中 #295：送按鍵的步驟各少一次 bundle ID 讀取，§2.2）。
- 緩衝上限、每種事件的格式、幾個原因同時成立時取第一個、預覽之後的事件不在複製的內容裡、開關（含重建 Shell 仍是關、只改 store 關掉時算空的、經設定或 `storeChanged()` 再打開仍是空的、預覽之後被清空就不複製）、兩個 Shift 交疊或 Shift 早已按著時打字不記 `shift`、另一側位元殘留時乾淨的單按之後照記、一次單按記 `shift` 與 `toggle`（提示畫不出來記 `nohint`）、每一個不算的原因各一個序列、安全輸入時不記 `shift` 但 `toggle` 照記、被按鍵打斷的不記、bundle 清理、剪貼簿的呼叫、預覽與複製逐位元組相同與空緩衝反灰。
- 打字不進紀錄：標記字串在中文組字送出、英文狀態的 `asciiKey` 路徑、`commitComposition` 三條路徑各打一次，匯出不含標記的任何 4 個以上字母的片段、不含注音符號，每一行都符合 §13.2 的文法，打字不新增事件。
- `flags`（系統計數、`isSecureInput` 與開關都經注入或設定控制）：系統 +6 時收到 6、0、2 各記 `all`、`none`、`some`；系統 +0 不記；收到比系統多記 `all`；計數繞回（起點 `UInt32.max - 1`、終點 4）算成 6；`flags` 緊接在 `deactivate` 之後、同一個時刻；B 的 `activate` 先於 A 的 `deactivate` 時 A、B 各一行、增量是整個程序的；連續兩次 `activate` 用第一次的起點；沒有 `activate` 的 `deactivate` 與重複的 `deactivate` 不記；殼剛建好的第一段照記；區間開頭、結尾、中途的 `handle`、中途另一個 session 的 `activate` 是安全輸入時不記；診斷開關關著、中途關掉再打開（經設定與經 `storeChanged()`）、「單按 Shift 切換中英」關著時不記；引擎沒建好與 Shift 切換關著時收到的 `flagsChanged` 照算進 `flagsSeen`；每一行都符合 §13.2 的文法。
- `LogTests.testShellLogsNothingButStaticTextAndCodes`（§6.1）：用標記 bundle ID 啟用、單按 Shift 切換、經假剪貼簿複製，標記不出現在整個程序的日誌與 stdout／stderr，紀錄的事件行不出現在殼的 subsystem。

實機（要真人或虛擬機）：設定頁、預覽 sheet、剪貼簿內容，終端機開著「加密的鍵盤輸入」時單按 Shift 只多 `toggle`、沒有 `shift`，以及 `flags`：沙盒裡的輸入法讀得到系統計數（單按 Shift 幾次後用 `open -a` 換 App，匯出有那個 App 的 `flags … all`）、在密碼欄打字的那一段沒有 `flags` 行。

## 14. 預測列在背景算

核心可以把預測列留給背景執行緒算（`docs/spec/prediction.md` §12）：按鍵當下只回傳組字結果，列等工作算完再補上。只有 macOS 殼打開它。

### 14.1 開關與核心設定

- 診斷偏好鍵 `predictionAsync`（Bool，UserDefaults，沒有這個鍵算開）。**每次建引擎時讀**（`Shell.setUp`，換詞包或載入模式建新引擎時也讀；換鍵盤排列不建引擎，不讀），開就送 `shanjie_engine_set_pred_async(1)`，關就留在核心的同步模式；改了鍵要等下一次建引擎（輸入法重新啟動）才生效。設定視窗不顯示這個鍵，只給量測與回滾用（`defaults write … predictionAsync -bool false`）。
- 診斷偏好鍵 `predictionModel`（Bool，UserDefaults，沒有這個鍵算關），同樣每次建引擎時讀：背景模式開著而且這個鍵為真時才另外送 `shanjie_engine_set_pred_model(1)`（背景的列由會意排序，`docs/spec/prediction.md` §3.3 第 8 步，`predictionModelOn` 記它回 0）；鍵不存在、為假或同步模式時不送，列維持第 7 步的順序。設定視窗不顯示這個鍵，只給量測用（`defaults write … predictionModel -bool true`）。
- 沒有預測列（`prediction` 關）時這個設定沒有效果：核心不規劃工作。`Shell` 的建構參數 `predictionAsyncStore` 預設是「關」的記憶體版（其他測試要的同步行為，`predictionModel` 也沒有）；App 傳 `DefaultsPredictionAsyncStore`（`predictionAsync` 沒有鍵算開，`predictionModel` 沒有鍵算關）。
- 背景模式關著時，殼不取預測列的工作，輸出、畫面與之前逐位元組相同。

### 14.2 工作、佇列、套用

- 每次 `Session.apply(_:)` 在決定候選窗之前取預測列的工作（`takePred`，`shanjie_engine_pred_take`）；非 0 碼照 `takeRerank` 處理（清組字區與面板、只記碼）。取到的工作交給 `Shell.enqueuePred`。
- **佇列**：`QueuePredRunner`，序列佇列 `com.nyanako.inputmethod.shanjie.prediction`，QoS `.userInteractive`（不和語意校正共用佇列，免得預測列排在重排後面）。執行中的工作保留，排隊的只留最新一份，做完用 `DispatchQueue.main.async` 回主執行緒（`PredJob.run` 之後才 `apply`，同 `RerankJob` 的不變式 2）。測試傳 `PredRunner` 的替身，由測試手動完成。
- **套用**：`Shell.predFinished` 在主執行緒檢查 session 仍是 owner、引擎仍是同一個（弱引用用 `===` 比），再 `shanjie_engine_pred_apply`：回 0 就 `apply(o)` 重畫（組字區與列照一般輸出的規則，列屬於這份工作取走時的那一鍵）；回 5 什麼都不做，也不結束等待（畫面由讓它過期的那個呼叫的輸出決定）；其他碼照 `fail` 處理。
- 換引擎（`build`、`installIfReady`）時丟掉排隊的工作並結束等待；執行中的工作回來時引擎已經不同，不套用。
- **重排進行中先留著（`predDeferred`）**：會意排序開著（`set_pred_model` 回 0，`predictionModelOn`）而且語意校正開著時，`Session.apply(_:)` 先取重排工作（只取、計入 `rerankTaken`，面板決定後才交給重排佇列），再取預測列的工作；同一個 session 與引擎有重排工作剛取到、執行中或排隊中時，預測列的工作不交給佇列，先留在殼裡（只留最新一份，舊的直接釋放不執行；排在執行中工作後面的那份也作廢）。重排做完（`rerankFinished`，含錯誤碼與開關已關）時，若沒有下一份重排要跑、session 仍是 owner、引擎沒換，就交給佇列；重排套用回 0 改了組字區時，那次輸出取到的新工作取代舊的，舊的從不執行。等待中的舊列照 §14.3 留著；之後只畫一次列。留著的工作在這些時候丟掉：沒有取到新工作而且核心已不欠列的輸出（例如 Esc）、`fail`、語意校正關掉（核心會清列重算）、換引擎、owner 已不在的 `discardOrphan`。會意排序沒開或語意校正關著時照舊立刻交給佇列。

### 14.3 等待中的舊列

「等待」從一次 `apply(_:)` 取到新工作開始（每取到一份新工作就重新開始，計時從頭）。

- 等待中，殼不把上一份預測列收起來，照舊畫著，但**不接受點選**：`candidateSelected(at:)` 直接回傳，不送 `pick`（那份列不是引擎現在的列）。進入等待時面板上沒有預測列（沒有列、是候選窗或提示）就照一般輸出畫，等待照樣開始（只為了計時紀錄）。
- 結束等待的方式：
  1. **工作套用回 0**：畫上新列。
  2. **下一次 `apply(o)` 的輸出決定面板**：輸出有列、候選窗或英文段提示時，照輸出重畫；沒有取到新工作而且核心已經不欠列（`shanjie_engine_pred_pending` 為 0，例如清掉列的 Esc）時，照輸出收起。取到新工作時重新進入等待，列照舊留著。
  3. **100 ms 內前兩者都沒發生**：計時器（`Shell.predSchedule`，測試手動觸發）收起列，並記一次「逾時收起」。之後同一份工作才套用回 0、列又畫上，仍只算那一次逾時收起。
- **沒有取到新工作、但 `pred_pending` 仍是 1** 的 `apply(o)`（核心吃掉的鍵，例如在未完成音節後的 Option+字母；`set_candidate_vertical` 這類只改外觀的設定）：不重畫列也不收起，組字區照 `o` 畫，繼續等待。手上的工作仍有效，套用後畫上。`pred_pending` 讀失敗（碼 4）時當作沒有欠著。
- 回 5 不結束等待，也不收列。
- 面板被任何其他呼叫畫上或收起（`showCandidates`、`showHint`、`hideCandidates`）時等待結束；過期的計時器（等待已結束或已被新工作重新開始）觸發時什麼都不做。
- 這樣快速打字時列不會在每一鍵之間閃一下消失。

### 14.4 計時紀錄的設定

- **出貨的 App 沒有這份紀錄**：寫紀錄、開檔與讀兩個偏好鍵的程式只在 `DEBUG`（測試）或 `SHANJIE_TIMING`（計時建置，`docs/spec/semantic-rerank.md` §8.6）時編進去（`PredTimingLog.compiledIn`）。`scripts/build-app.sh` 拒絕 `SHANJIE_TIMING` 與 `SHANJIE_RELEASE_BUILD` 並用，編完後再直接看執行檔：沒設 `SHANJIE_TIMING=1` 卻帶著紀錄的錯誤文字，或設了卻沒有，都停止打包。一般的本機組建也沒有，要量測就用 `SHANJIE_TIMING=1` 建。計時建置另外帶著語意校正的計時，它一啟動就記、安全輸入期間也不停，所以計時建置只裝在量測用的機器上，不在那裡打密碼。
- 有紀錄的組建裡，診斷偏好鍵 `predictionTimingLog`（Bool，沒有算關）打開紀錄；`predictionTimingLogFile`（字串）是附加寫入的檔案路徑，沒有就只存在記憶體（`Shell.predLog.lines`，測試讀它）。兩個鍵都不在設定視窗，只用 `defaults write`；每次建引擎時重讀。只讀輸入法自己的網域，不看 `NSGlobalDomain`：任何程式都能在那裡寫一個所有 App 都讀得到的值。
- **安全輸入期間一行都不寫**（`isSecureInput()` 在每一行寫入之前問）：按鍵的時刻就足以透露密碼的長短與節奏。之後的紀錄也看不出中間打了幾鍵：編號只算有記下的鍵，那段期間的鍵之後才到的事件不寫，補算次數扣掉那些鍵的部分。仍看得出有沒有打過鍵（少一行 `delivered`）。
- 檔案以 `O_NOFOLLOW`、`O_APPEND` 開啟，新檔的權限是 0600，舊檔寬於 0600 就先收緊。最後一層是符號連結、不是一般檔案、不屬於這個使用者或有第二個硬連結，都不寫，記一行靜態錯誤，紀錄只留在記憶體，下次建引擎再試。
- 上限：記憶體 20,000 行，滿了丟掉較舊的一半，`Shell.trimMemory()` 時全部清掉；檔案 16 MiB，到了就不再寫。
- 計數 `timeoutHides` 與 `flickers` 不論開關、在任何組建都累計（只有記憶體裡的兩個數字）。

### 14.5 計時紀錄的格式與事件

一行一筆，欄位用 tab 隔開，時間是單調時鐘（`CLOCK_MONOTONIC`）的微秒；欄位只有數字和封閉的幾個字，**不記**打的字、候選、預測列的內容、bundle ID：

| 行 | 意義 |
|---|---|
| `mode background\|sync\|off` | 每建一個引擎記一行：背景、同步、預測列關 |
| `key <n> <t>` | 紀錄裡的第 n 個鍵到達核心（不算安全輸入期間與紀錄關著時的鍵） |
| `marked <n> <t>` | 組字區畫上（鍵的輸出，或工作套用後的輸出） |
| `row <n> <t> drawn\|hidden` | 第 n 鍵的預測列畫上，或收起 |
| `delivered <n> <0\|1>` | 下一鍵到達時寫：第 n 鍵有沒有在它之前畫上自己的列 |
| `timeout <n> <t>` | 逾時收起 |
| `flicker <n> <t>` | 閃 |
| `catchups <n> <c>` | 第 n 鍵處理完之後，核心累計的同步補算次數（`shanjie_engine_pred_catch_ups`），扣掉沒記下的鍵的部分 |

事件定義（對應 `docs/spec/prediction.md` §12 背景計算與本節 §14.3–§14.5）：
- **逾時收起**：等待中 100 ms 到了，殼收起列。之後同一份工作套用回 0、列又畫上，也算在這一類，不算閃。
- **閃**：一鍵的區間內（這一鍵的 `apply(o)` 到下一鍵的 `apply(o)` 之間），列因為「等待中的 `apply(o)` 沒取到新工作」而被收起，之後由工作套用回 0 又畫上。實作上：等待中、沒有新工作的 `apply(o)` 收起了畫著的列、而這時還有工作在跑或排隊，就記下；那份工作套用後列又畫上時記一次。照 §14.3（`pred_pending` 仍是 1 就繼續等待），這種事件不會發生，驗收要求次數是 0。

### 14.6 驗證

`PredictionAsyncTests`（真核心、真模型，在聊天 App；佇列與計時器由測試手動完成）：
- `testThePreferenceIsReadWhenTheEngineIsBuiltAndAbsentMeansOn`：沒有鍵算開、存了 false 是關，關著時沒有工作、按鍵輸出自己帶列。
- `testTheKeyDrawsTheCompositionAtOnceAndTheJobDrawsTheRow`、`testWhileWaitingThePreviousRowStaysDrawnAndTheClickIsInert`：列留著、不收起、點選不送 `pick`，新列畫上後點選照常。
- `testTimeoutThenLateApplyIsOneTimeoutHide`：逾時後才套用 → 一次逾時收起、零閃。
- `testAnEatenKeyWhileWaitingDoesNotHideTheRow`：等待中核心吃掉的鍵、之後工作套用 → 面板沒有收起過、零逾時收起、零閃。
- `testTheWaitEndsByARowByTheJobAndNotByACodeFive`、`testAnOutputWithNothingOwedEndsTheWaitAndHidesTheRow`、`testAStaleTimerDoesNothing`：結束等待的方式與過期的計時器。
- `testTheTimingLogRecordsKeysRowsAndCatchUps`：紀錄的行、封閉的文法、補算次數、預設關。
- `testTheTimingLogStopsForSecureInput`：安全輸入期間鍵照樣到核心、紀錄不變，`trimMemory()` 清掉紀錄。

`PredTimingLogTests`：安全輸入期間與之後都看不出有幾鍵、安全輸入在寫一個鍵的途中打開也不跳號、關著不寫、檔案 0600 與附加、連結／管線／目錄不寫也不改、兩個上限、不看 `NSGlobalDomain`、打包檢查找的文字與程式裡的相同。

實機（VM）：三種設定（背景、同步、預測列關）交錯的延遲與零閃驗收，讀 §14.5 的紀錄。

