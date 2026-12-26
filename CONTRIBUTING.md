# 參與開發

歡迎三種貢獻：

- 回報選錯的字；
- 修正詞庫；
- 改 Rust 核心或各平台介面（macOS Swift、Windows TSF、Linux IBus／fcitx5）。

先看網站的「更新紀錄」與「路線圖」（https://bopomola.dev/updates 、https://bopomola.dev/roadmap ），知道現在做到哪裡；現在的行為與規格在 `docs/spec/`，評測方法在 `docs/spec/evaluation.md`，建置、CI 與本機關卡在 `docs/spec/release-and-ci.md`。

## 回報選錯的字

開一個 issue，用「選字錯誤」範本，附上下面幾項：

- **實際按的鍵**：例如 `su3cl3`（標準鍵盤）。我們要分辨「讀音對、但選錯字」和「讀音打錯」，這兩種要修的地方不同。
- **想打的句子**、**善解給的結果**。
- **前一句**（如果有）。整句轉換會看前文。
- **App 與鍵盤**：標準或倚天。

選過的詞下次沒有排上來時，先用 `tools/explain_pick.py` 查原因並產生摘要，見 [`docs/report-selection-memory.md`](docs/report-selection-memory.md)。

回報的句子會加進開發用的評測集 `eval/dev/user-reported.txt`，並以 CC0 釋出。只貼你願意公開的句子。

## 開 Issue 的基本要求

除了選字錯誤請直接依上一節與「選字錯誤」範本填寫外，一般問題回報與功能建議請選用「問題回報」或「功能建議」範本，並符合以下四條：

- **一篇只講一件事**：不要把多項不相關的現象、效能觀察與功能建議打包在同一篇 issue；不同問題各自開單，才能獨立驗證與關閉。
- **必附對應的環境資訊**：
  - **問題回報**必附作業系統與完整版本（macOS 請附 `sw_vers` 輸出；Windows 請附版本與組建號）、善解版本、安裝方式（macOS 是「這台 Mac」`/Library/Input Methods` 還是「只有我的帳號」`~/Library/Input Methods`／Homebrew；Windows 是 x64 還是 ARM64 安裝檔），以及受影響的 App 名稱與版本。
  - **功能建議**必附適用平台、目前使用的系統與善解版本（不須強求組建號與安裝方式，除非與提案直接相關）。
- **只回報實際遇到的問題，建議須有佐證**：
  - 回報 bug 必附重現步驟、預期結果與實際結果。macOS 新安裝或升級後異常，請先確認已**登出再登入 macOS**、沒有同時裝兩份，且沒有背景程式開著「安全輸入」（Secure Keyboard Entry）。
  - 不要把只看原始碼、log 或 release notes 湊出來的零碎觀察直接貼成問題或建議。若主張效能退步、IPC 瓶頸或架構問題，請附實際量測數據或使用者可感知的影響，並先看過 `docs/spec/`、既有 issue 與 [路線圖](https://bopomola.dev/roadmap) 確認是否為已知取捨或已有設計。
- **AI 輔助撰寫由提交者本人負責**：送出前請親自核對所有陳述、版本與重現步驟，確認確實是真實使用痛點而非湊題產出。

缺少必要環境資訊、把多個不相關議題混成一篇，或沒有實際重現／佐證的 issue，維護者會直接關閉或要求補齊後再開。

## 建置與測試

需要：

| 項目 | 版本 |
|---|---|
| macOS | 26 以上，Apple 晶片 |
| Xcode | 27（CI 用 `xcode-27`） |
| Rust | 1.99.1（和 CI 相同；評測的 golden 檔亦以此版本核對通過） |
| GitHub CLI（已 `gh auth login`）或 curl | 下載語言模型與詞類表 |
| GnuPG（`gpg`、`gpgv`） | 執行 `make test-python` 中的 Linux 發佈簽章測試 |

步驟：

```sh
# 語言模型、詞類表、Kneser–Ney 側檔、語意校正模型、trigram 表與口語表（常談）不在 repo 裡，從 Release 下載（CC BY-SA 4.0；都要，說明見 docs/spec/models.md）
# 建議直接跑共用的下載與 SHA-256 核對腳本（需已 gh auth login）：
GITHUB_REPOSITORY=Nanako0129/BopoMola bash scripts/fetch-models.sh
# 或手動逐檔下載：
gh release download sj-lm-7-9.7m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm
gh release download sj-wc-6-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm
gh release download sj-kn-2-397k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm
gh release download sj-sr-10-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm
gh release download sj-cx-3-7.7m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm
gh release download sj-cx-3-950k -R Nanako0129/BopoMola -p trigram-chat.sjt3 -D data/lm
gh release download sj-cl-2-69k -R Nanako0129/BopoMola -p colloquial.sjlm -p colloquial-attribution.tsv -D data/lm
# 沒有登入 gh 的話改用：
# curl -L --create-dirs -o data/lm/bigram.sjlm https://github.com/Nanako0129/BopoMola/releases/download/sj-lm-7-9.7m/bigram.sjlm
# curl -L --create-dirs -o data/lm/classes.sjc https://github.com/Nanako0129/BopoMola/releases/download/sj-wc-6-512c/classes.sjc
# curl -L --create-dirs -o data/lm/kn.sjkn https://github.com/Nanako0129/BopoMola/releases/download/sj-kn-2-397k/kn.sjkn
# curl -L --create-dirs -o data/lm/tinylm.sjtl https://github.com/Nanako0129/BopoMola/releases/download/sj-sr-10-31m/tinylm.sjtl
# curl -L --create-dirs -o data/lm/trigram.sjt3 https://github.com/Nanako0129/BopoMola/releases/download/sj-cx-3-7.7m/trigram.sjt3
# curl -L --create-dirs -o data/lm/trigram-chat.sjt3 https://github.com/Nanako0129/BopoMola/releases/download/sj-cx-3-950k/trigram-chat.sjt3
# curl -L --create-dirs -o data/lm/colloquial.sjlm https://github.com/Nanako0129/BopoMola/releases/download/sj-cl-2-69k/colloquial.sjlm
# curl -L --create-dirs -o data/lm/colloquial-attribution.tsv https://github.com/Nanako0129/BopoMola/releases/download/sj-cl-2-69k/colloquial-attribution.tsv
shasum -a 256 -c data/bigram.sjlm.sha256 data/classes.sjc.sha256 data/kn.sjkn.sha256 data/tinylm.sjtl.sha256 data/trigram.sjt3.sha256 data/trigram-chat.sjt3.sha256 data/colloquial.sjlm.sha256 data/colloquial-attribution.tsv.sha256

make test      # Rust 核心測試，再跑 Swift 殼的測試，以及詞包建置工具的 python3 單元測試（需要 python3、真的模型與 cargo 建出來的 CLI）
make bundle    # 組出 build/善解（開發版）.app（開發版 bundle ID）
```

需要模型的測試，找不到模型時會直接失敗並說明怎麼取得，不會跳過。

**想實際裝起來試**：

```sh
scripts/install-ime.sh "build/善解（開發版）.app"
```

- 本機組建裝成「善解（開發版）」：`~/Library/Input Methods/善解（開發版）.app`，上一版留在 `.shanjie-dev-previous`。第一次要在「系統設定 → 鍵盤 → 輸入方式」加入一次。
- 它的 bundle ID 是 `com.nyanako.inputmethod.shanjie.dev`，輸入模式、偏好設定與學習資料（App 沙盒的 container）都和正式版分開，不會覆蓋或搬走已裝好的「善解輸入法」（正式版或 Homebrew 版），所以不必先移除 Homebrew 版。
- 正式 bundle ID 的組建（`make bundle BUNDLE_ID=com.nyanako.inputmethod.shanjie`）只給 CI 與發版用；不要在自己的機器上執行或安裝：它第一次啟動就會把正式版的學習資料搬進它的 container（`docs/spec/install-and-update.md` §2.1）。

各項檢查的細節在 `docs/spec/release-and-ci.md` §7。

**主詞庫的預編譯檔**：App 與 Windows 安裝程式裡的 `lexicon-core.sjlx` 不在 repo 裡，`make bundle` 時從 `data/lexicon` 的文字建（格式與驗證見 `docs/spec/lexicon-binary.md`）。要自己建一份（例如量映射的記憶體與延遲）：

```sh
cargo build --release --locked -p cli --bin shanjie-eval
target/release/shanjie-eval lexbin build --out "$(mktemp -d)/lexicon-core.sjlx"     # 預設讀 data/lexicon；--lexicon <資料夾> 換來源
```

`shanjie-eval` 與 `shanjie-replay` 的 `--lexicon-bin <檔>` 改從這個檔映射主詞庫（stderr 印 `lexicon: source=mmap`），輸出不變。不要把它放進 `data/lexicon`：引擎看到資料目錄裡有它就會映射，測試與評測的文字那一邊就不再是文字建的。`make test-swift` 的資源資料夾會用 `target/release/shanjie-eval` 自己建一份（含下一段的 `predidx-core.sjpi`），所以它會先編評測 CLI。

**預測索引的預編譯檔**：`predidx-core.sjpi`（格式、驗證與建法見 `docs/spec/prediction-index-binary.md`）也不在 repo 裡，同樣不要放進 `data/lexicon`；App 與 Windows 安裝程式都帶它（`make bundle` 與 `build-msi.ps1 binaries` 用 `data/lm/bigram.sjlm` 建，`check-app.sh`、`check-msi.ps1` 重建比對）。改到預測索引、主詞庫的封頂、主詞庫讀音鍵或這個檔的讀寫時，除了 `make test-rust`，再跑一次 `make test-rust-mapped`：它把四個引擎測試檔在「主詞庫（含數字表）、預測索引、封頂後的分數與通語的索引檔都映射」的鏡像資料夾上重跑一遍。

**通語的索引檔**：`bigram.sjli`（通語的詞表位移與前文退讓值，格式、驗證與建法見 `docs/spec/models.md` §2.4）也不在 repo 裡，不是模型、不在 `data/models.tsv`；不要把它放進 `data/lm`：引擎載入 `bigram.sjlm` 時看到旁邊有它就會映射，換模型之後留下的舊檔會讓載入失敗。App 與 Windows 安裝程式都帶它（`make bundle` 與 `build-msi.ps1 binaries` 用 `shanjie-eval lmidx build` 建，`check-app.sh`、`check-msi.ps1` 重建比對）。改到通語的解析、這個檔的讀寫，或數字表與它在 `lexicon-core.sjlx` 裡的段時，也跑 `make test-rust-mapped`。

**量預測列的延遲（只給效能研究）**：core 有預設關的 cargo feature `pred-probe`。開著時，引擎在 `recompute_pred` 的 10 個呼叫點各記一筆（呼叫點、時間、查了幾個起點、每個起點的 `predict_*_capped` 時間與種類、有沒有走 `PREDICT_SCAN`、未完成單位的符號數）；不開時沒有任何行為或欄位改變。探針 `core/examples/pred_probe.rs`（`required-features`）照 App 的設定載入引擎，逐鍵打公開列（`eval/dev/user-typing.txt`、dev302）、開學習改選一輪、以及 `core/tests/data/pred_probe_keys.txt` 的合成按鍵序列，把每一鍵的紀錄與預測列全文寫進資料夾：

```sh
cargo build --release -p core --example pred_probe --features pred-probe
OUT=$(mktemp -d)
B=target/release/examples/pred_probe
# 第 1、2、3 臂，聊天與書面各一次，預測開與關交錯跑（一個程序一臂一種設定，單執行緒）
for a in 1 2 3; do for p in chat formal; do for s in on off; do $B run --arm $a --profile $p --pred $s --out $OUT; done; done; done
$B report $OUT      # 各類鍵的 p50／p95（開、關、差）、停下的數、各種起點的佔比、各呼叫點的時間、最慢 20 鍵
```

`report` 另印數字層的表（SLOWKEY-0，契約 `slowkey-0.md`）：音節中間鍵按「數字鍵開頭／字母鍵開頭 × 單位長」的 p50／p95／最慢（預測列開、關各一份）、數字鍵開頭鍵的拆分（預測列、`decide` 裡的 `lp_d`、`tail_units`、`lp_z` 兩支各自的「找看過的詞與查表」與「逐詞打分」、其他）與桶條目數、逐詞打分的詞數的中位數（單一未完成單位的尾段只對前文看過的詞逐詞打分，SLOWKEY-1）、最慢 20 鍵的拆分與尾段，最後是第 1 臂 4 個程序各一個的停止統計量（任何一個 > 0.5 或沒有符合的鍵就印 STOP）。

**探針的背景臂**（預測列在背景算，`docs/spec/prediction.md` §12）：`run` 加 `--pred-async now|drop`（要帶 `--pred on`）打開 `Engine::set_pred_async`，同一個程序、同一個按鍵序列。`now`：每個可能產生工作的呼叫（`key`、`pick`、`apply_rerank`）之後、記錄之前，取工作、算、套用，三段各自計時（紀錄裡的事件 `k` 只計 `Engine::key` 本身，`j` 是 `PredJob::run`，`u` 是 `apply_pred_job`），等於背景工作永遠來得及；`drop`：工作取走後丟掉，等於永遠來不及，只剩讀列的按鍵自己同步補算。背景臂寫 `arm<N>-<檔位>-now.*`、`arm<N>-<檔位>-drop.*`（`rows.tsv`、`pred.txt`、`sent.txt`），同步臂另寫 `arm<N>-<檔位>.sent.txt`（每次送出的字與位置）。引擎的探針紀錄在背景臂只含規劃那一段與補算（呼叫點 `catch_up`），`predict_*_capped` 的查詢在 `PredJob::run` 裡，所以背景臂不印覆蓋表。

```sh
# 驗收：同一個 commit 的三種模式，第 1、2、3 臂，聊天與書面各一次（預測列開著）
for a in 1 2 3; do for p in chat formal; do for m in now drop; do $B run --arm $a --profile $p --pred on --pred-async $m --out $OUT; done; done; done
for a in 1 2 3; do for p in chat formal; do
  cmp $OUT/arm$a-$p.pred.txt $OUT/arm$a-$p-now.pred.txt && cmp $OUT/arm$a-$p.sent.txt $OUT/arm$a-$p-now.sent.txt   # 來得及：逐位元組相同
  $B compare-drop $OUT arm$a-$p                                                                                       # 來不及：只比讀列事件之後的列，加上送出的字
done; done
$B report $OUT      # 背景臂（-now）對同一臂列關的 Engine::key、PredJob::run、apply_pred_job 的 p50／p95 與門檻判定
```

`compare-drop` 的篩法：`drop` 臂的 `pred.txt` 每行最後多一欄旗標（`core/src/engine/pred_probe.rs` 的 `reads_row`：這個事件過了補算點、結束時列沒有欠著），只比旗標為 1 的行，有任何差異、送出的字不同或一行都沒比到就以結束碼 4 結束；這段篩法的測試在 `cargo test --release -p core --features pred-probe --lib pred_probe`。核心的單元測試在 `core/tests/engine_pred_async.rs`（`make test-rust` 跑）。

`shanjie-replay --pred` 開預測列（設定標記 `+pred`），給延遲關卡一個帶預測列的基準；見 `docs/spec/evaluation.md` §4。量延遲時照量測規則：Mac 閒置、單執行緒、不同時跑別的評測。

## 程式結構

| 目錄 | 內容 |
|---|---|
| `core/` | Rust 核心：詞庫、候選、語言模型、按鍵引擎、選字記憶；C ABI 在 `core/include/shanjie.h` |
| `macos/` | Swift 殼：`ShanjieKit`（可測試的邏輯，一律接真的 C 核心）、`Shanjie`（InputMethodKit、候選窗、選單） |
| `cli/` | `shanjie-eval`：評測工具 |
| `data/` | 詞庫；授權見 `LICENSES/data.md` |
| `eval/` | 評測集，規則見 `eval/README.md` |
| `tools/`、`scripts/` | 詞庫與模型的建置工具、打包與安裝腳本 |
| `reference/` | Python 參考實作（`reference/proto/`，golden 檔的逐位元組對照） |
| `docs/` | 現況規格（`docs/spec/`）、Release 說明（`docs/releases/`）；跨版本基準與每版 KPI 的公開數字在 `site/data/*.json`，網站的 /benchmark 與 /kpi 頁畫成表 |
| `linux/` | Linux 常駐引擎 `bopomola-engine`（本身是 IBus 引擎；狀態機與 `windows/host` 共用原始碼），見 `docs/spec/linux.md`；`linux/engine/e2e/e2e.sh` 是不碰桌面的 IBus 按鍵 E2E |
| `windows/` | Windows TSF 輸入法：`tip`、`host`、`proto`、`installer`／`installer-ca`，見 `docs/spec/windows-tip.md` 與 `docs/windows/install.md` |
| `site/` | 官網 `bopomola.dev` 與 `/try` 試打頁，部署腳本 `scripts/deploy-site.sh` |
| `packaging/` | Homebrew cask 範本 `packaging/Casks/bopomola.rb` 與 Linux 發行版打包設定 `packaging/linux/`（DEB／RPM／Arch／AUR） |
| `LICENSES/` | 第三方與資料授權檔 |

## 怎麼提改動

**小改動**直接開 PR，例如錯字、詞庫的一行修正、明顯的 bug。

**改到行為的改動**先開 issue 討論，例如按鍵規則、候選排序、C ABI、隱私相關的資料流。

- 先寫清楚要做到什麼、怎麼看到它有效、哪些不做，再實作；改到的行為要同時改 `docs/spec/` 裡對應的規格。
- 大的改動我們會一起把這些寫出來。

PR 需要：

- **CI 全綠**：Rust 測試、Swift 測試、Python 工具測試（`ci.yml` 的 `python` job；僅涵蓋 `make test-python` 的一部分，改到 Python 仍須在本機跑 `make test-python`）、bundle 檢查與 Windows CI（`windows`、`windows-tests`、`rowstats`、`windows-msi`）；純文件與網站改動會經 `scripts/ci-changes.sh` 略過重型建置。
- **說明怎麼看到它有效**：測試名稱、評測數字，或實機操作的步驟。
- **改到選字結果的改動，附開發集的前後數字**：
  - 在改動前後各跑一次，聊天與書面兩種設定都跑：

    ```sh
    cargo run --release -q -p cli -- --lm data/lm/bigram.sjlm --profile chat --dev 302
    cargo run --release -q -p cli -- --lm data/lm/bigram.sjlm --profile formal --dev 302
    ```

    輸出只有一行摘要，`top1` 是 302 句裡整句對的句數（寬鬆比對：`eval/variants.tsv` 裡的異體寫法也算對）；
  - 要知道哪幾句變了，前後各加 `--dump before.tsv`／`--dump after.tsv`。每列是「句號、名次、候選、分數」，名次 1 是善解給的結果。只比句號和候選（分數幾乎每次都會變）：

    ```sh
    diff <(awk -F'\t' '$2==1{print $1"\t"$3}' before.tsv) <(awk -F'\t' '$2==1{print $1"\t"$3}' after.tsv)
    ```

  - `--dev 302` 是 `eval/dev/` 依檔名排序後的前 302 列，只涵蓋 `user-reported.txt` 的前幾句。修的是回報的錯字時，另外跑那個檔：

    ```sh
    cargo run --release -q -p cli -- --lm data/lm/bigram.sjlm --profile chat --rows eval/dev/user-reported.txt
    ```

  - 前後比較用逐列統計：基準與新版各加 `--rowstats "$TMPDIR/before.rowstats"`／`--rowstats "$TMPDIR/after.rowstats"`（`--dev 302` 與 `--rows` 檔都可以），再跑 `python3 tools/evalstats.py compare "$TMPDIR/before.rowstats" "$TMPDIR/after.rowstats" --label dev302-chat`，把那一行表格貼進 PR（改對／改壞、McNemar p、CER、95% 區間）；dev302、打字測驗（`eval/dev/user-typing.txt`）、錯字回報檔在聊天與書面各一行；
  - 判準：上面的 `top1` 與 rowstats 預設是判準 v1（寬鬆對照）。判讀與關卡用判準 v2，v1 並列報：同一組指令加 `--judge v2`（對 dev302、打字測驗、錯字回報再加 `--accept eval/accept/<集合>.tsv`，集合依序是 `dev302`、`user-typing`、`user-reported`），兩個一起貼進 PR；v2 的定義、旗標與檔案格式見 `docs/spec/evaluation.md` §3.5–§3.7，已經跑過的選字結果可以用 `--picks` 存下來、再用 `--rejudge` 重判；摘要行的 `+jv2:` 標記三段相同的 v2 數字才能互相比。
  - 解碼器有讀音項（`docs/spec/decoder.md` §5；評測 CLI 與重播預設都開，`--no-reading-decode` 關閉），而 Python 參考（`reference/proto/lm_eval.py`）沒有，所以 golden 有兩份：`eval/golden/s2h-lm-context.txt` 等 Python 逐位元組對照的檔，CLI 帶 `--no-reading-decode` 比對；`eval/golden/reading-decode-shipping.txt` 是只有 Rust 的出貨預設釘值（dev302、打字測驗、錯字回報，聊天與書面，各兩行：`--context` 的 n-gram，以及出貨旗標 `--context --packs acg,it,meme,beauty --tinylm data/lm/tinylm.sjtl`、聊天另加 `--colloquial-core data/lm/colloquial.sjlm`）。往 `eval/dev/user-reported.txt` 加列時兩份都要更新：`make test-golden` 會指出哪幾行不同；Python 那份用 `reference/proto/lm_eval.py` 重新產生，Rust 那份用 `cli/tests/golden.rs` 的 `shipping_default_matches_its_rust_only_pins` 裡的指令重跑，換上新的摘要行。
  - 只要求不退步：dev302 的聊天設定只報、不擋，書面照擋；聊天另由不在 repo 裡的調參集 cvtune-clean-tw0（正解不套 TWPhrases）守門，見 `docs/spec/evaluation.md` §6.1、§11.4；
  - 有進步的話寫出是哪幾句。
- **對應的文件一起更新**：`docs/spec/` 的規格、README。
- **commit 加上 DCO 簽署，不列 AI 工具共同作者**（見下一節）。

PR 以 merge commit 合併（不 squash，保留每個 commit 方便 `git bisect`）。合併後 GitHub 會自動刪掉本 repo 裡的 PR 分支，但不會刪你 fork 裡的分支；fork 的分支、本機的分支與 worktree 請自己清掉：

```sh
git push origin --delete <分支>   # 你 fork 裡的分支
git fetch --prune
git branch -d <分支>
git worktree remove <worktree 路徑>   # 有用 worktree 的話
```

### 保留集不要拿來調參數

`eval/holdout/` 是保留集，只在發版（推 `v*` tag）前，由沒參與實作的人跑一次，用來確認沒有對開發集過度調整（規則見 `eval/README.md`）。

- 請不要讀它的內容來找錯字或調參數；
- 也不要把它的句子加進其他地方。

你的 PR 只需要附開發集的數字（上面那張表）；保留集在發版前量。

## DCO 簽署

每個 commit 都要加 `Signed-off-by`，表示你同意 [Developer Certificate of Origin 1.1](https://developercertificate.org/) ：你有權以本專案的授權提交這段內容。

```sh
git commit -s
```

會在 commit 訊息最後加上一行：

```text
Signed-off-by: 你的名字 <你的 email>
```

忘了加的話，用 `git commit --amend -s`，或 `git rebase --signoff <你的分支開始的地方>`（例如 `upstream/main`）補上。

**不要加上 AI 工具的共同作者或自動署名行**：DCO 1.1 由自然人提交者承擔責任；即使開發過程有使用 AI 工具輔助，commit 訊息與作者欄位也請不要加入 AI 帳號的 `Co-Authored-By`（例如 Claude、Copilot 等）或工具產生的署名行，讓提交紀錄與專案貢獻者清單只保留真實參與的人類貢獻者。

## 授權

- 程式碼：Apache-2.0（`LICENSE`），你的貢獻也以此授權。
- 詞庫與資料：各自的授權見 `LICENSES/data.md`。新增資料來源時，要附來源與授權，而且必須可以合法再散布。
- 授權有疑慮的資料不要提交，例如字典網站的內容、別的輸入法的詞庫。

## 隱私

輸入法看得到使用者打的每一個字，以下規則沒有例外：

- 日誌只能記靜態字串與回傳碼，不能記組字、候選、按鍵或 App 名稱（`docs/spec/privacy.md` §3）。
- 不能新增連網，除非是預設關閉、使用者明確開啟的功能（`docs/spec/privacy.md` §8）。
- 診斷紀錄只能有列舉、布林與清理過的 bundle ID，只在記憶體、安全輸入時不記 Shift、不新增客戶端讀取（`docs/spec/privacy.md` §11）。
- 不申請「輸入監控」或「輔助使用」權限；InputMethodKit 不需要。
