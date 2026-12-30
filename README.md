<p align="center"><b>繁體中文</b> · <a href="README.en.md">English</a></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/banner-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/banner-light.png">
    <img src="docs/images/banner-light.png" alt="善解輸入法（BopoMola）— 打完一整句，不用回頭改同音字" width="840">
  </picture>
</p>

<h1 align="center">善解輸入法（BopoMola）</h1>

<p align="center">
  <strong>以「選字正確」為第一優先的開源繁體中文輸入法（注音、雙拼、漢語拼音）：每按一鍵在本機整句解碼，停頓時以小模型重排前 8 名。</strong>
</p>

<p align="center">
  <a href="https://github.com/Nanako0129/BopoMola/releases/latest"><img src="https://img.shields.io/github/v/release/Nanako0129/BopoMola?style=flat-square&color=B83B28" alt="GitHub Release"></a>
  <img src="https://img.shields.io/badge/macOS-14%2B%20Apple%20Silicon-111111?style=flat-square&logo=apple" alt="macOS 14+ Apple Silicon">
  <img src="https://img.shields.io/badge/Windows-10%2022H2%20%2F%2011%20x64%20%26%20ARM64-0078D4?style=flat-square" alt="Windows 10/11 x64 & ARM64">
  <img src="https://img.shields.io/badge/Linux-Ubuntu%20%2F%20Debian%20%2F%20Fedora%20%2F%20Arch-FCC624?style=flat-square&logo=linux&logoColor=black" alt="Linux Ubuntu / Debian / Fedora / Arch">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-blue?style=flat-square" alt="License Apache-2.0"></a>
  <a href="#安裝"><img src="https://img.shields.io/badge/%E5%85%AC%E8%AD%89%E8%88%87%E7%B0%BD%E7%AB%A0-macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-2E7D32?style=flat-square" alt="公證與簽章：macOS Apple 公證 · Windows Authenticode · Linux GPG"></a>
  <a href="https://bopomola.dev/try"><img src="https://img.shields.io/badge/線上試打-bopomola.dev%2Ftry-2E6F95?style=flat-square" alt="線上試打 bopomola.dev/try"></a>
</p>

<p align="center">
  <a href="#實機打字對照">實機打字對照</a> ·
  <a href="#本機選字流程">本機選字流程</a> ·
  <a href="#功能一覽">功能一覽</a> ·
  <a href="#安裝">安裝</a> ·
  <a href="#受益於善解的開源專案">開源專案</a> ·
  <a href="#給唯音輸入法使用者">唯音辭典</a> ·
  <a href="#文件與授權">文件與授權</a> ·
  <a href="#star-趨勢">Star 趨勢</a> ·
  <a href="#贊助">贊助</a>
</p>

**善解輸入法（BopoMola）**（原名 `shanjie`）支援 macOS 14（Sonoma）以上（Apple 晶片）、Windows 10 22H2／Windows 11（x64 與 ARM64，皆支援 32 位元程式）與 Linux（Ubuntu 22.04／24.04／26.04、Debian 12／13、Fedora 44／45、Arch Linux，x86_64 與 ARM64，支援 IBus 與 fcitx5），內建標準注音、倚天鍵盤、雙拼與無聲調連續漢語拼音四種鍵盤排列，所有解碼、預測與選字記憶都在本機完成，除了檢查更新之外不連網。v1.4.0 在 macOS 打字中，輸入法程序的整個 RSS 尖峰約 `91 MiB`（活動監視器 `phys_footprint` 約 `28 MiB`），停手 100 秒後 RSS 約 `78 MiB`（`phys_footprint` 約 `12`–`19 MiB`；預設記憶體優先，在 Apple 晶片的 macOS 虛擬機量真 App）；連續打約 5.3 小時時，`phys_footprint` 的峰值為 `60.6 MiB`（v1.4.0，條件不同，另外量）；Windows（v1.4.0 實測）的背景程式打完字當下工作集約 `20 MiB`（私有提交約 `23 MiB`），停手後私有提交約 `12 MiB`；Linux（v1.4.0 實測）的引擎程序打字中 RSS 中位數約 `29 MiB`、停手後約 `18 MiB`（都在 x64 虛擬機量）；開發集 `dev302` 整句正確率為聊天 `97.4%`／書面 `97.4%`；在 Apple M6 上只算引擎，每鍵到組字更新的 p95 為 `0.62 ms`、到畫面不再變為 `1.03 ms`（v1.4.0，開發集，聊天設定）；詳細方法與完整數據見 https://bopomola.dev/how#memory 與 https://bopomola.dev/benchmark 。

> **三平台皆具官方簽章與公證**：**macOS** 應用程式與安裝程式皆經 Apple Developer ID 數位簽章、通過 Apple 公證並附帶公證票據（Notarized & stapled），內建更新驗證 EdDSA 簽章；**Windows**（v1.3.0 起）所有安裝程式、MSI 與程式檔皆具 Authenticode 數位簽章（發行者 `Open Source Developer Tsung-Han Tsai`），更新檢查清單亦附 EdDSA 簽章；**Linux** 官方 APT／DNF／pacman 套件庫與手動下載校驗檔以離線 Ed25519 GPG 主金鑰認證的簽章子金鑰簽章。詳細驗證方式見下方[安裝](#安裝)。

---

## 實機打字對照

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/images/demo-github.gif" alt="macOS 實機錄影對照：蘋果內建注音與善解輸入法輸入「我 push 到 GitHub 了」" width="400"><br><sub><b>中英混打與大小寫</b> — 「我 push 到 GitHub 了」</sub></td>
    <td align="center" width="50%"><img src="docs/images/demo-pr.gif" alt="macOS 實機錄影對照：蘋果內建注音與善解輸入法輸入「幫我 review 這個 PR」" width="400"><br><sub><b>工作對話英文穿插</b> — 「幫我 review 這個 PR」</sub></td>
  </tr>
  <tr>
    <td align="center" width="50%"><img src="docs/images/demo-bug.gif" alt="macOS 實機錄影對照：蘋果內建注音與善解輸入法輸入「這個 bug 明天再修」" width="400"><br><sub><b>同音辨義與英文銜接</b> — 「這個 bug 明天再修」</sub></td>
    <td align="center" width="50%"><img src="docs/images/demo-anime.gif" alt="macOS 實機錄影對照：蘋果內建注音與善解輸入法輸入「三角初華好溫柔」" width="400"><br><sub><b>動漫與遊戲詞包</b> — 「三角初華好溫柔」</sub></td>
  </tr>
</table>

以上四段為無剪輯的 macOS 虛擬機實機錄影（錄製版本：善解 v0.9.1），將完全相同的按鍵序列同時送進蘋果內建注音與善解輸入法進行對照。

### Windows 11 實機輸入畫面

<p align="center">
  <img src="docs/images/demo-win11.gif" alt="Windows 11 記事本中以善解輸入法進行原生 TSF 組字與候選選字的實機畫面" width="720">
</p>

Windows 版與 Mac 版共用同一套核心引擎、語言模型與詞包，在記事本等原生程式中使用 Windows TSF 組字列與直排／橫排候選窗。

---

## 本機選字流程

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/architecture-flow-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/architecture-flow-light.png">
    <img src="docs/images/architecture-flow-light.png" alt="善解輸入法本機選字流程：按鍵進入核心整句解碼、停頓時由會意小模型重排前 8 名，改選記憶與自訂詞僅存於本機沙盒" width="840">
  </picture>
</p>

每一次按鍵都會依詞庫、詞頻搭配與讀音機率在本機重算整句候選；打完略作停頓或送出前，約 3,057 萬參數的小型字元模型「會意」（`SJ-SR-11-31M`）在背景讀取游標前最多 62 個字元，從既有的前 8 名候選中重排更通順的一句。你在候選窗改選的字只依前文記在本機沙盒資料夾，密碼欄與安全輸入時自動停讀前文與停學。

### 記憶體組成（v1.4.0）

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/memory-breakdown-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/memory-breakdown-light.png">
    <img src="docs/images/memory-breakdown-light.png" alt="善解輸入法記憶體組成圖：macOS 核心引擎與平台外殼於剛打完字與停手 100 秒後的分布，以及 Windows 與 Linux 實測記憶體" width="840">
  </picture>
</p>

v1.4.0 預設「記憶體優先」：模型與詞庫檔用到哪一段才讀那一段，不整份留在記憶體裡。善解用的記憶體分成兩塊：**核心引擎**把注音變成字，三個平台共用同一份 Rust 程式；**介面與平台外殼**接收按鍵、畫候選窗，每個平台各寫一份。下表是 macOS 預設設定下，輸入法程序的 `phys_footprint`（活動監視器的「記憶體」欄）。

| 區塊 | 包含項目 | 剛打完字（MiB） | 停手 100 秒後（MiB） |
|---|---|---:|---:|
| **核心引擎** | 詞庫與詞包、語言模型與預測索引、會意重排的工作緩衝區 | `16.5` | `4.1` |
| **介面與平台外殼** | AppKit 與輸入法框架、字型快取、Swift 執行環境；量的時候候選窗已經收起 | `11.3` | `11.0` |
| **整個輸入法程序** | 兩塊合計 | **`27.8`** | **`15.1`** |

設定視窗是另一支程式，打開設定時才執行，三個平台都一樣，所以不算在輸入法程序裡。介面的位置各平台不同，Windows 背景程式與 Linux 引擎程序的數字都不含候選窗：

| 平台 | 核心引擎在哪裡 | 候選窗由誰畫 |
|---|---|---|
| macOS | 輸入法程序 | 同一個輸入法程序（AppKit） |
| Windows | 背景程式 `shanjie-host.exe`，每個登入的使用者一支 | 文字服務（TSF）在正在打字的 App 裡用 Direct2D 畫，記憶體算在那個 App |
| Linux | 引擎程序 | 桌面的 IBus 面板或 fcitx5 |

#### 核心引擎的組成

依載入順序量 `phys_footprint` 的增量，合計 `16.5 MiB`；同條件下 v1.3.2 為 `21.3 MiB`。設定裡的「速度優先」（macOS 與 Windows）會讓檔案一直留在記憶體裡，用量較多。圖表與量測條件見 https://bopomola.dev/how#memory 。

| 階段 | 包含項目 | 增加（MiB） | 佔比 |
|---|---|---:|---:|
| 程序基線 | 建引擎之前 | `1.5` | `9.1%` |
| 建引擎與詞包 | 建立引擎並載入預設 4 詞包 | `1.0` | `6.1%` |
| 語言模型 | 載入二元與三元語言模型、詞類與平滑表、預測索引，並建立讀音表 | `1.3` | `7.9%` |
| 會意 | 載入會意小模型並套用設定（權重在推論時才讀） | `0.4` | `2.4%` |
| 打字之後 | 打 5 句聊天句（含會意重排）之後多出來的記憶體 | `12.3` | `74.5%` |
| **合計** | 剛打完字 | **`16.5`** | `100%` |

### 效能實測比較

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/perf-aa-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/perf-aa-light.png">
    <img src="docs/images/perf-aa-light.png" alt="善解輸入法效能與記憶體實測對照圖：含 5.3 小時連打 Project Key fair-eval 峰值記憶體與三條件選字表現、Apple M6 引擎延遲 p95" width="840">
  </picture>
</p>

完整評測條件、各版本對照與載入時間變化見 https://bopomola.dev/benchmark 與 https://bopomola.dev/how#memory 。

---

## 功能一覽

| 項目 | 說明 |
|---|---|
| 整句解碼與語意重排 | 內附 5 個本機模型：每鍵依詞庫與 4 張統計模型表即時解碼，停頓時由「會意」看前文重排前 8 名；macOS 與 Windows（Mac 按鍵習慣）皆可開「從游標右側選字」（預設關，空白鍵與 ↓ 從游標右邊的字開始列候選，同 Windows 版微軟注音按鍵習慣的 ↓，詳見 [按鍵規格](docs/spec/keys-and-composition.md#61-候選範圍與排序)） |
| 中英數混打與自動補空格 | 組字區內直接混打英文與數字並一起送出；macOS、Linux（預設關）與 Windows（v1.1.0 起，v1.2.0 起預設開）皆支援單按 Shift（可選左／右／雙側）切換中英，並可開啟中英文自動補空格；可讓 Shift＋字母開始的英文首字母用小寫（預設關）；三個平台都可開「未完成音節顯示原始按鍵」（預設關，標準排列混打且未開可省略韻母時生效，詳見 [混打規格](docs/spec/english-mixed.md#17-未完成音節顯示原始按鍵)） |
| 英文直接接注音 | 標準排列開啟中英混打時，常見英文後面可直接打注音，例如 `hellosu3cl3` →「hello你好」。句首打 `10` 先顯示「ㄅㄢ」，按空白出「班」，接 `4` 出「辦」，按 Enter 送出數字 `10`。詳見[混打規格](docs/spec/english-mixed.md#431-英文單字直接接注音)。 |
| 介音晚按 | 標準排列開啟「快打時鍵序顛倒不當英文」時，若 `20` 已顯示「ㄉㄢ」，補按 `j` 會顯示「ㄉㄨㄢ」。和 `2j0` 一樣，按空白出「端」，按 `3` 出「短」，按 `4` 出「段」。已顯示的數字沿用原判斷。 |
| 台灣詞庫與主題詞包 | 內建台灣常用詞庫與 8,861 個常見專有名詞（車站、醫院、公司、商場、餐飲品牌、地名等），並附動漫與遊戲、資訊與 AI、經典台詞、美妝與保養、迷因與實況用語、醫學與藥品、法律與法規、命理與占星、動畫迷因台詞等主題詞包 |
| 容錯與省略韻母 | 支援三聲變調、口語讀音與輕聲容錯；可開啟四組模糊音、標準排列鄰鍵打錯、單一注音打錯，以及僅打聲母或無聲調的預測列「可省略韻母」 |
| 簡體中文輸出 | macOS 可用輸入選單、善解設定或 `⌃⌘G` 切換；Windows 與 Linux 按 `Ctrl+Alt+G` 或在設定切換（預設關，Windows 工作列圖示在簡體時顯示「簡」）。組字與候選仍顯示繁體，送出時才轉成簡體 |
| 預測列 | 依前文即時列出接下來可能打的詞；選了預測列的詞之後接著預測下一個詞，可以一路按 `Tab` 選下去（標準與倚天排列） |
| 自訂詞與選字鍵 | 組字時按住 Shift 用 ← → 圈選 2 到 8 個字，再按 Enter 加進自訂詞（v1.4.0 起；Windows 微軟注音按鍵習慣預設開，macOS 與 Linux 預設關；標準與倚天排列），設定裡可搜尋、移除與清除（詳見 [自訂詞規格](docs/spec/user-words.md)）；選字鍵可改用 `A S D F G H J K L`，數字鍵照樣能用 |
| 送出與記憶體設定 | 三個平台都可設「Shift + Enter 只確認組字」（預設關，只送出不多一個換行）與「空白鍵」行為（選字／句尾送出並加空格／插入空格）；macOS 與 Windows 另有「速度優先」（預設關：詞庫和模型檔用到才讀取、平常佔的記憶體較少；開啟時常駐記憶體，兩種模式選字結果相同） |
| 鍵盤排列與標點符號 | 支援標準注音、倚天鍵盤、雙拼（內建微軟雙拼、國標雙拼，可匯入自訂方案，例如 Rime 公開的[小鶴雙拼方案檔](https://raw.githubusercontent.com/rime/rime-double-pinyin/master/double_pinyin_flypy.schema.yaml)）與無聲調連續漢語拼音（簡拼、容錯與撇號分隔）；提供「macOS 注音」與「小麥注音」標點排列，並可自訂常用符號直接輸出半形並留在組字區；注音排列的 `` ` `` 可選「輸入間隔號」「下一個鍵打全形」或「開啟特殊符號表」（設定 → 一般 →「按 `` ` `` 時」，詳見 [按鍵規格](docs/spec/keys-and-composition.md#412-按鍵習慣-2新酷音key_scheme--2)）；Windows 中文模式可按 `Ctrl+Alt+,` 開啟浮動標點符號小鍵盤，按對應的鍵直接輸入；Windows 與 Linux 可把四組按鍵從按鍵習慣拆開設定（[按鍵規格](docs/spec/keys-and-composition.md#415-按鍵習慣的細項)）；macOS 可開「用 Ctrl 打全形標點」（預設關，`Ctrl` 加 `,` `.` `;` `'` `[` `]` 與 `Ctrl+Shift` 加 `1` `/` `;` `[` `]` 打出全形標點，同 Windows 版微軟注音按鍵習慣，詳見 [按鍵規格](docs/spec/keys-and-composition.md#411-按鍵習慣-1-的-m-規則)）；標準與倚天排列的「空白鍵」可改成「句尾送出並加空格」或「插入空格」，改用 ↓ 選字（預設照原有規則選字，[按鍵規格](docs/spec/keys-and-composition.md#414-空白鍵set_space_behavior三種按鍵習慣共用)） |
| macOS 組字編輯 | 標準注音、倚天、雙拼與漢語拼音組字時，`Option+Delete` 刪除未完成的尾段或前一個詞。組字區空時由 App 處理。 |
| 本機隱私、簽章與跨平台架構 | 解碼、預測與選字記憶皆在本機完成，密碼欄不學不讀；macOS 經 Apple Developer ID 簽章與公證，Windows 具 Authenticode 數位簽章，Linux 套件庫採離線 Ed25519 GPG 簽章；三平台共用同一核心引擎 |

---

## 安裝

### macOS

Mac 版需要 macOS 14（Sonoma）以上、Apple 晶片，下面三種方式擇一，不要混用；完整步驟、更新、換安裝方式與解除安裝見 https://bopomola.dev/install 。

> **簽章與公證：** `善解輸入法.app` 與 `安裝善解輸入法.app` 皆經 Apple Developer ID Application 數位簽章、啟用 Hardened Runtime，並通過 Apple 公證且附帶公證票據（Notarized & stapled），通過 macOS Gatekeeper 驗證；內建 Sparkle 更新於安裝前驗證 EdDSA 簽章。

**安裝程式**（推薦）：從 [Releases 的 Latest](https://github.com/Nanako0129/BopoMola/releases/latest) 下載 `bopomola-<版本>-macos-installer.zip`（v1.0.0 為 `bopomola-installer-<版本>.zip`，v0.9.1 及以前為 `shanjie-installer-<版本>.zip`），解壓後點兩下「安裝善解輸入法」。歡迎頁可選「這台 Mac」（每個帳號都能用，有程式開著安全輸入時照常能用，安裝與更新各要一次管理員密碼）或「只有我的帳號」（不需要密碼）。

**Homebrew**（只裝在你的帳號）：

```bash
brew install --cask nanako0129/tap/bopomola
"$HOME/Library/Input Methods/善解輸入法.app/Contents/Helpers/善解輸入法"
```

第二行登記並啟用善解：macOS 問要不要允許「善解輸入法」啟用時按「允許」。結束碼是 3、輸入選單裡也還沒有善解時，到「系統設定 → 鍵盤 → 輸入方式」按「+」，選「繁體中文」裡的「善解輸入法」，按「加入」。

**手動安裝**（只裝在你的帳號）：從 Releases 下載 `bopomola-<版本>-macos.zip`（v1.0.0 為 `bopomola-<版本>.zip`，v0.9.1 及以前為 `shanjie-<版本>.zip`），用 Finder 解壓，在這個 repo 的根目錄執行 `scripts/install-ime.sh <解壓出來的 善解輸入法.app 路徑>`。

裝好後在選單列的輸入法選單選「善解輸入法」；選單裡的「善解設定…」打開設定視窗。v0.4.7 起可以在設定的「關於」頁直接檢查並更新。

### Windows

支援 Windows 10 22H2 與 Windows 11（64 位元，x64 與 ARM64；x64 與 ARM64 安裝檔都一併支援 64 位元 Windows 上執行的 32 位元應用程式，不支援 32 位元 Windows 作業系統）。

> **數位簽章：** v1.3.0 起安裝檔、MSI 與程式檔都有 Authenticode 數位簽章，UAC 視窗顯示「已驗證的發行者: Open Source Developer Tsung-Han Tsai」；安裝要系統管理員授權，關掉 UAC 的電腦不能用。

**x64**：從 [Releases 的 Latest](https://github.com/Nanako0129/BopoMola/releases/latest) 下載 `bopomola-<版本>-x64-setup.exe`（單機安裝與升級建議用 `setup.exe`；大量部署用同頁的 `bopomola-<版本>-x64.msi`，以系統管理員執行 `msiexec /i … /qn`；若直接雙擊 `.msi` 覆蓋升級遇「檔案使用中」視窗，兩次都按「忽略」即可完成）。

**ARM64**：從同一頁下載 `bopomola-<版本>-arm64-setup.exe`（大量部署用同頁的 `bopomola-<版本>-arm64.msi`，以系統管理員執行 `msiexec /i … /qn`）。ARM64 的電腦請用 `arm64` 的檔；x64 的安裝程式在 ARM64 上會提示改用 `arm64` 的並結束。

下載後可核對同頁的 `.sha256`；裝好後按 `Win`＋空白鍵選「善解輸入法」，工作列會顯示「解／英」圖示可切換中英或按右鍵開啟設定。完整步驟見 https://bopomola.dev/install#windows 。

### Linux

支援 Ubuntu 22.04／24.04／26.04、Debian 12／13、Fedora 44／45、Arch Linux（`x86_64` 與 `arm64`／`aarch64`），支援 IBus（GNOME）與 fcitx5（KDE Plasma 等）。官方套件庫為 https://pkg.bopomola.dev ，設定前請核對離線 Ed25519 主金鑰指紋 `4B8BB98026FF13EF7843713890B6CBC9051F9E24`；完整步驟見 https://bopomola.dev/install#linux 。

**Ubuntu／Debian（官方 APT 套件庫）**：

```bash
# 1. 下載公鑰至暫存檔，核對主指紋（4B8BB98026FF13EF7843713890B6CBC9051F9E24）通過後再安裝
tmp="$(mktemp)"
curl -fsSL https://pkg.bopomola.dev/gpg.asc -o "$tmp" &&
  gpg --show-keys --with-fingerprint "$tmp" &&
  keys="$(gpg --batch --show-keys --with-colons --with-fingerprint "$tmp")" &&
  printf '%s\n' "$keys" | awk -F: '$1=="sec"||$1=="ssb"{bad=1} $1=="pub"{p++; want=1} $1=="fpr"&&want{f=$10; want=0} END{exit !(p==1 && !bad && f=="4B8BB98026FF13EF7843713890B6CBC9051F9E24")}' &&
  sudo install -D -m 0644 "$tmp" /usr/share/keyrings/bopomola.asc
rm -f "$tmp"

# 2. 建立 deb822 來源設定
cat <<EOF | sudo tee /etc/apt/sources.list.d/bopomola.sources >/dev/null
Types: deb
URIs: https://pkg.bopomola.dev/apt
Suites: $(. /etc/os-release && echo "$VERSION_CODENAME")
Components: main
By-Hash: force
Signed-By: /usr/share/keyrings/bopomola.asc
EOF

# 3. 安裝（使用 fcitx5 請另裝 bopomola-fcitx5）
sudo apt update && sudo apt install bopomola-engine bopomola-settings
# sudo apt install bopomola-fcitx5
```

更新：`sudo apt update && sudo apt upgrade`。解除安裝（移除套件、套件庫與本機使用者資料；僅採用絕對路徑的 XDG 變數，未設或相對路徑時清預設的 `~/.config`、`~/.local/share`、`~/.cache`）：

```bash
sudo apt purge 'bopomola-*'
sudo rm -f /etc/apt/sources.list.d/bopomola.sources /usr/share/keyrings/bopomola.asc
case "${XDG_CONFIG_HOME:-}" in /*) c="$XDG_CONFIG_HOME" ;; *) c="$HOME/.config" ;; esac
case "${XDG_DATA_HOME:-}" in /*) d="$XDG_DATA_HOME" ;; *) d="$HOME/.local/share" ;; esac
case "${XDG_CACHE_HOME:-}" in /*) k="$XDG_CACHE_HOME" ;; *) k="$HOME/.cache" ;; esac
for p in "$c" "$d" "$k"; do case "$p" in /*) rm -rf "$p/bopomola" ;; esac; done
```

**Fedora 44／45（官方 DNF 套件庫）**：

```bash
# 1. 下載公鑰至暫存檔，核對主指紋（4B8BB98026FF13EF7843713890B6CBC9051F9E24）通過後再安裝
tmp="$(mktemp)"
curl -fsSL https://pkg.bopomola.dev/gpg.asc -o "$tmp" &&
  gpg --show-keys --with-fingerprint "$tmp" &&
  keys="$(gpg --batch --show-keys --with-colons --with-fingerprint "$tmp")" &&
  printf '%s\n' "$keys" | awk -F: '$1=="sec"||$1=="ssb"{bad=1} $1=="pub"{p++; want=1} $1=="fpr"&&want{f=$10; want=0} END{exit !(p==1 && !bad && f=="4B8BB98026FF13EF7843713890B6CBC9051F9E24")}' &&
  sudo install -D -m 0644 "$tmp" /etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
rm -f "$tmp"

# 2. 建立本機金鑰套件庫設定（同時啟用套件與中繼資料簽章驗證）
sudo tee /etc/yum.repos.d/bopomola.repo >/dev/null <<'EOF'
[bopomola]
name=BopoMola
baseurl=https://pkg.bopomola.dev/rpm/fedora/$releasever/$basearch/
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
EOF

# 3. 安裝（使用 fcitx5 請另裝 bopomola-fcitx5）
sudo dnf install bopomola-engine bopomola-settings
# sudo dnf install bopomola-fcitx5
```

更新：`sudo dnf upgrade`。解除安裝（移除套件、套件庫與本機使用者資料；僅採用絕對路徑的 XDG 變數，未設或相對路徑時清預設的 `~/.config`、`~/.local/share`、`~/.cache`）：

```bash
sudo dnf remove 'bopomola-*'
sudo rm -f /etc/yum.repos.d/bopomola.repo /etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
case "${XDG_CONFIG_HOME:-}" in /*) c="$XDG_CONFIG_HOME" ;; *) c="$HOME/.config" ;; esac
case "${XDG_DATA_HOME:-}" in /*) d="$XDG_DATA_HOME" ;; *) d="$HOME/.local/share" ;; esac
case "${XDG_CACHE_HOME:-}" in /*) k="$XDG_CACHE_HOME" ;; *) k="$HOME/.cache" ;; esac
for p in "$c" "$d" "$k"; do case "$p" in /*) rm -rf "$p/bopomola" ;; esac; done
```

**Arch Linux（官方 pacman 套件庫）**：

```bash
# 1. 下載公鑰至暫存檔，核對主指紋（4B8BB98026FF13EF7843713890B6CBC9051F9E24）通過後再本機信任
tmp="$(mktemp)"
curl -fsSL https://pkg.bopomola.dev/gpg.asc -o "$tmp" &&
  gpg --show-keys --with-fingerprint "$tmp" &&
  keys="$(gpg --batch --show-keys --with-colons --with-fingerprint "$tmp")" &&
  printf '%s\n' "$keys" | awk -F: '$1=="sec"||$1=="ssb"{bad=1} $1=="pub"{p++; want=1} $1=="fpr"&&want{f=$10; want=0} END{exit !(p==1 && !bad && f=="4B8BB98026FF13EF7843713890B6CBC9051F9E24")}' &&
  sudo pacman-key --add "$tmp" &&
  sudo pacman-key --lsign-key 4B8BB98026FF13EF7843713890B6CBC9051F9E24
rm -f "$tmp"

# 2. 加入官方套件庫設定（同時啟用套件與資料庫簽章驗證）
sudo tee -a /etc/pacman.conf >/dev/null <<'EOF'

[bopomola]
SigLevel = Required DatabaseRequired
Server = https://pkg.bopomola.dev/arch/$arch
EOF

# 3. 安裝（使用 fcitx5 請另裝 bopomola-fcitx5）
sudo pacman -Syu bopomola-engine bopomola-settings
# sudo pacman -S bopomola-fcitx5
```

官方 AUR 四拆套件 `bopomola-bin` 的建置與驗簽管線亦已備妥，因 AUR 目前暫停新帳號註冊而暫緩上架，現階段請直接使用上方官方簽章 `[bopomola]` pacman 套件庫。

**手動下載（GitHub Releases）**：亦可從 [Releases 的 Latest](https://github.com/Nanako0129/BopoMola/releases/latest) 下載對應發行版與架構的 `bopomola-<版本>-linux-<發行版>-<架構>.tar.gz`、共用 `bopomola-data` 套件與 `bopomola-linux-<版本>-SHA256SUMS{,.asc}`，並以上述同一把公鑰驗證後安裝。裝好後重新登入桌面（或執行 `ibus restart`），在 GNOME「設定 → 鍵盤 → 輸入來源」或 fcitx5 設定工具加入善解輸入法，從應用程式啟動器開啟「善解設定」（Ubuntu／Debian／Fedora 為 `/usr/libexec/bopomola/bopomola-settings`，Arch Linux 為 `/usr/lib/bopomola/bopomola-settings`）。

**官方版本只從這裡發佈**：這個 repo 的 Releases、官方 Linux 套件庫 https://pkg.bopomola.dev 、Homebrew 的 `nanako0129/tap/bopomola` 與 https://bopomola.dev 。

---

## 常見問題（FAQ）

| 問題 | 解法 |
|---|---|
| 在 Chrome／Edge 開 Threads、Facebook、Messenger 或 Instagram，組字中按 `Tab` 進預測列焦點卻跳走？ | Chromium 在組字中仍會把 `Tab`（`keyCode 229`、`isComposing: true`）交給網頁，Meta 站群的焦點陷阱會把焦點移走並送出組字（Safari 不受影響）。安裝開源使用者腳本即可解決（Tampermonkey／Violentmonkey）：[Greasy Fork 安裝頁](https://greasyfork.org/scripts/604618) 或 [Nanako0129/shanjie-userscripts](https://github.com/Nanako0129/shanjie-userscripts)。新版 Chrome 須在 `chrome://extensions` → Tampermonkey「詳細資料」開啟「允許使用者腳本」。 |
| 選單裡找不到善解，或更新後某個 App 打不出字？ | **macOS**：到「系統設定 → 鍵盤 → 輸入方式」按「+」加入「善解輸入法」（首次裝給「這台 Mac」需先登出再登入）；單一 App 打不出字請 `⌘Q` 完全結束再重開。**Windows**：按 `Win`＋空白鍵切換，必要時到語言選項「新增鍵盤」加入，勿移除微軟注音。 |
| 為什麼有時善解會反灰、只剩 ABC（macOS）？ | 有程式開啟「安全輸入」（密碼欄、密碼管理器、終端機加密輸入）時，macOS 會暫停個人帳號下的輸入法；重裝並選「這台 Mac」即可在安全輸入時照常使用。 |
| 改選過一次某個字，之後會一直被搶走嗎？ | 不會。選字記憶依前文分開記錄；macOS 候選窗可按 `⌘⌫` 忘記單詞，macOS／Windows 皆可在選單或設定中全部清除。 |

完整疑難排解（含 Caps Lock、Google 文件位置與回報格式）見官網 [常見問題](https://bopomola.dev/faq)。

---

## 受益於善解的開源專案

善解希望讓開源注音輸入法的選字更正確，詞庫、模型與公開的規格歡迎其他專案採用。下面這些開源專案用了善解的詞庫與模型、可以載入它們，或參考了善解公開的模型設計與規格、在語料與評測方法上交流技術，各自由原作者維護：

| 專案 | 說明 |
|---|---|
| [輕羽注音](https://github.com/tavricccc/featherkey) | Windows 注音輸入法，輸入核心、詞庫與模型來自善解；使用上的問題請回報到該專案 |
| [唯音輸入法（vChewing）](https://github.com/vChewing/vChewing-macOS) | 該輸入法並不同捆善解資料，但可載入以其原廠辭典建置格式專門建置的善解詞庫（詳見下一節）。 |
| [Project Key](https://github.com/KoukeNeko/Project-Key) | 開源注音輸入法，模型、詞庫與程式獨立於善解訓練與實作；神經重排模型的架構與尺寸、二進位檔頭的命名方式、簡繁防護測試例句等設計參考善解公開的規格，技術對照見 [bopomola.dev/project-key](https://bopomola.dev/project-key) |
| [pinyin-ime-tw](https://github.com/alstonhsiao/pinyin-ime-tw) | 社群參考分支（已封存）：基於善解加入繁體漢語拼音與簡體輸出模式原型；善解 v1.2.0 已內建繁體漢語拼音，原作者已封存並引導使用者改用官方版本 |
| [千秋輸入法（ChiaKey）](https://github.com/chiakich/ChiaKey) | 開源注音輸入法，核心、詞庫與統計模型皆獨立實作；2.0 版的語料治理與評測方法曾與善解交流技術 |

---

## 給唯音輸入法使用者

唯音輸入法（vChewing）可以用一份從善解的詞庫與模型轉出來的辭典：[`vchewing-dict-2`](https://github.com/Nanako0129/BopoMola/releases/tag/vchewing-dict-2)，依唯音 5.1.0 的第三方建置規範建出（繁體欄照善解詞庫本身的用字，沒有依唯音的 `ChtOrthographySpec.md` 再整理，見 Release 說明），繁體、簡體模式都能用，給唯音 5.1.2 到 5.1.4 用，建議 5.1.3（5.1.1 只建議 Apple Silicon 的 Mac，見 Release 說明；第一版 `vchewing-dict-1` 只有繁體欄，已撤下）。比 5.1.4 新的版本，建議用 5.2.3 以上，搭配它的內建辭典：在五份評測集裡，`vchewing-dict-2` 在 5.1.4 上都比內建辭典準，到了 5.2.3 有四份是內建辭典比較準（數字見[基準測試](https://bopomola.dev/benchmark#ime-acc)）。兩個專案合作的經過與唯音那邊的載入方式見 [issue #143](https://github.com/Nanako0129/BopoMola/issues/143)。

---

## 文件與授權

| 項目 | 說明與位置 |
|---|---|
| 官方網站與線上試打 | https://bopomola.dev （介紹、安裝、使用說明、常見問題）與 https://bopomola.dev/try |
| 選字原理與實測數字 | https://bopomola.dev/how 與 https://bopomola.dev/benchmark |
| 版本變化與發佈說明 | https://bopomola.dev/updates （每版變化、已合併改動與已知問題）與 [`docs/releases/`](docs/releases/) |
| 行為規格與開發參與 | [`docs/spec/`](docs/spec/) 與 [`CONTRIBUTING.md`](CONTRIBUTING.md)（參與開發、回報選錯的字） |
| 程式與資料授權 | 程式碼為 Apache-2.0（[`LICENSE`](LICENSE)）；App 內含的 Sparkle 為 MIT（[`LICENSES/Sparkle-MIT.txt`](LICENSES/Sparkle-MIT.txt)，含它附帶的第三方授權）；資料見 [`LICENSES/data.md`](LICENSES/data.md) 與 https://bopomola.dev/licenses |
| 社群詞包致謝 | **動畫迷因台詞詞包（預設關）**：MyGO!!!!!／Ave Mujica 熱門台詞候選線索參考 [@miyago9267](https://github.com/miyago9267) 維護的 [miyago9267/mygo-searcher](https://github.com/miyago9267/mygo-searcher) （僅作非複製候選線索，不複製上游資料檔，各 2–10 漢字短分句均獨立核對公開台詞）；海綿寶寶台詞感謝社群朋友投稿整理 |
| 運算資源致謝 | 模型訓練、評測與跨平台建置測試亦受惠於 AWS、Google Cloud 與 Nirvana Labs 提供的免費雲端抵用金方案 |

---

## Star 趨勢

<a href="https://www.star-history.com/?repos=nanako0129%2Fbopomola&type=date&legend=top-left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=nanako0129%2Fbopomola&type=date&theme=dark&legend=top-left">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=nanako0129%2Fbopomola&type=date&legend=top-left">
    <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=nanako0129%2Fbopomola&type=date&legend=top-left">
  </picture>
</a>

Nanako0129/BopoMola 隨時間推移的 GitHub Star 成長趨勢。

---

## 運算資源致謝

善解的語言模型訓練、多平台建置與自動化評測，特別感謝以下雲端服務提供免費雲端抵用金方案支持：

- **Amazon Web Services（AWS）**
- **Google Cloud**
- **Nirvana Labs**

---

## 贊助

善解是一個人利用空閒時間開發、免費開源的專案。贊助會用在模型訓練的雲端運算、測試與發版的基礎設施，以及持續改進選字的時間。如果善解對你有幫助，可以在 Patreon 支持它的開發。

[![在 Patreon 支持善解](https://img.shields.io/badge/Support_on_Patreon-FF424D?style=for-the-badge&logo=patreon&logoColor=white)](https://www.patreon.com/cw/Nanako0129/membership)
