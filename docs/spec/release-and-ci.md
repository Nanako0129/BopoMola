# 發版與 CI

這份寫的是現在的行為。

範圍：`.github/workflows/ci.yml` 的 job 分工與略過判斷、`scripts/fetch-models.sh`、`scripts/ci-changes.sh`、`scripts/ci-shard.sh`、`scripts/ci-testset.py`、`scripts/check-ci-gate.sh`；`.github/workflows/release.yml` 的關卡、發版說明與 GitHub Release 的建立；`.github/workflows/latency-gate.yml`（在 macOS runner 上量延遲，§8）；`.github/workflows/latency-report.yml`（每個 PR 的逐鍵延遲報告，§9）。簽章、公證與 Sparkle 的細節見 `docs/spec/install-and-update.md`；模型的命名與檔案見 `docs/spec/models.md`；評測與基準測試的量法見 `docs/spec/evaluation.md`。

## 1. CI 的觸發與略過

### 1.1 觸發與並行

- `ci.yml` 在每個 pull request 與每次推到 `main` 時跑；不在 tag 上跑。
- 並行群組：PR 以 PR 編號為鍵，推到 `main` 全部共用一個鍵；兩者都是新的推送取消還沒跑完的舊 run，所以連續合併時只有最新的 `main` commit 會跑完。被取消的 commit 不會漏測：下一個 commit 的 `changes` 只有在前一個 run 的結論是 `success` 時才會略過或縮減（§1.2），前一個被取消就全部重跑。
  - 重跑舊的 `main` run 會進同一個群組。GitHub 的文件沒有說重跑會不會取消較新的 run，當作會：有較新的 run 在跑時不要重跑舊的。
- 預設權限 `contents: read`；只有 `changes` 多一個 `actions: read`（推到 main 時要查前一個 main run 的結論）。
- workflow 永遠會跑：test 類 job 被略過時整個 run 的結論仍是 `success`，所以最新的 main commit 會有一個已結束的 run；較舊的可能是 `cancelled`。GitHub 不保證同一群組裡的先後順序，萬一兩次推送幾乎同時、最新的那個反而被取消，結論也是 `cancelled`（不會是綠的），重跑它即可。

### 1.2 `changes` job：要不要跑測試

- 用 `git diff --no-renames --name-only` 列出變動的路徑，交給 `scripts/ci-changes.sh`，按固定順序輸出八個值：`run`（要不要跑測試）、`core`（PR 要不要跑五個 release `core-pr` job、`debug` 的核心／`cli`／rowstats 步驟、`debug-tests`、`windows` 的核心／rowstats 步驟、`windows-tests`、`rowstats`（與 `win` 同開時）及 `swift` 內的 `macOS-only core checks`）、`mac_app`（PR 要不要跑 macOS 的 `swift` 與 `shell`）、`win`（PR 要不要跑 `windows`、`windows-crates` 與 `debug` 內的八個 Windows crate 測試）、`win_msi`（PR 要不要跑 `windows-release-ids` 與 `windows-msi` 兩個架構打包 job）、`linux`（PR 要不要跑 `linux-engine` 與 `linux-settings-old`）、`linux_fcitx5_old`（PR 要不要跑 `linux-fcitx5-old` 兩個舊發行版容器 C++ 編譯檢查）、`python`（PR 要不要跑 `python`）。其餘 job 都 `needs: changes`；不論 PR 還是推到 `main`，`core-pr` 五片皆跑在 `ubuntu-24.04`，全套最多只佔 `swift` 與 `shell` 兩個 `macos-26` runner（並在 `swift` 補跑全部 macOS 專屬核心／CLI 測試）；推到 `main` 時，若只有純文件／網站（`run=false`）或純 `python`／`release.yml` 測試改動（`run=true`、`python=true` 且其餘六個分面旗標皆為 `false`），且前一個 `main` commit 的 `ci.yml` push run 為 `success`，則僅略過或只跑 `changes`＋`python`；其餘推到 `main` 一律將七個分面旗標強制設為 `true` 全跑（發版關卡只看 `main` 的 push run，§5.3）。
- `changes` 先跑 `scripts/test-ci-changes.sh`（`scripts/ci-changes.sh` 每條規則的案例，含路徑字首的陷阱與空輸入）與 `scripts/test-sparkle-notes.sh`（抽出 `release.yml` 內的 Sparkle 發版說明過濾器，逐一驗證所有 `docs/releases/v[0-9]*.md` 與邊界案例，使只改發版說明的 PR 也能在 `changes` 這一個 job 裡即時把關而不啟動平台建置），再跑 `tools/check_doc_facts.py`（README、網站與文件重複寫的版本、記憶體數字與平台，§6；只改文件的 PR 不跑別的 job，所以放在這裡），任一案例不對就整個 job 失敗；接著才算八個值。腳本沒印出的值當成 `true`（多跑不少跑）。
- 比較範圍：PR 拿 GitHub 做的合併結果（`GITHUB_SHA`）和它的第一個 parent 比，也就是當時實際併進去的 `main`，差異只會是 PR 自己的。不用事件裡的 `base.sha` 當基準：它可能是較舊的 `main`，中間合併的別的改動會被算成這支 PR 的，讓不相關的 job 也跑。只有 `GITHUB_SHA` 的第二個 parent 不是 PR 的 head 時，才退回跟 `base.sha` 的 merge base 比（三個點）。推到 main 用兩棵樹直接比（兩個點），所以 force push 掉的 commit 也算。`--no-renames` 是為了不去取檔案內容；改名時舊路徑與新路徑都列出，結果偏向保守（多跑）。
- checkout 用 `fetch-depth: 0` 加 `filter: blob:none`：要完整歷史，不要檔案內容。
- `scripts/ci-changes.sh` 的規則（多個檔案變動時各旗標取聯集）：
  - `LICENSES/*` 一律八個全開（`set_all`）：會打包進 macOS App（`scripts/build-app.sh`）與 Windows 安裝程式（`scripts/windows/build-msi.ps1`）；規則排在 `*.md` 前面，所以 `LICENSES/data.md` 也會全跑。
  - 只有下列路徑時 `run=false`（全部下游建置與平台測試略過，但 `changes` 本身仍會跑 `scripts/test-ci-changes.sh`、`scripts/test-sparkle-notes.sh` 與 `tools/check_doc_facts.py`）：`docs/*`（含 `docs/spec/*` 與 `docs/releases/*`）、`site/*`（含 `site/data/*`）、`scripts/deploy-site.sh`、`*.md`、`eval/bench/results/*`、`eval/bench/kpi/*`。這些沒有任何下游平台建置或測試會讀（`eval/bench/results/` 只有 `tools/bench.py` 讀、`eval/bench/kpi/` 只有 `tools/kpi.py` 讀，CI 不跑它們；`site/data/*` 只有網站頁讀）。
  - `macos/*`：`run=true`、`mac_app=true`。只跑 `swift` 與 `shell`，不跑 Linux、Windows、Python 與 `core` 分片。
  - `linux/fcitx5/*`、`linux/fcitx5-client/include/*`：`run=true`、`linux=true`、`linux_fcitx5_old=true`（`linux/fcitx5/src/bopomola.cpp` 直接 `#include` 該標頭檔）。
  - `linux/*`（不含前兩項與下面的 `linux/ci/*`）：`run=true`、`linux=true`。只跑 `linux-engine` 與 `linux-settings-old`（`linux-fcitx5-old` 只編 `linux/fcitx5/` C++ 目的檔與 `linux/fcitx5-client/include/` 標頭）。
  - `linux/ci/*`、`packaging/linux/distros.json`：`run=true`、`linux=true`、`linux_fcitx5_old=true`、`python=true`（舊發行版 job 的腳本與容器映像的 digest；`tools/test_ci_workflow.py` 在 `python` 裡核對它們）。
  - `packaging/linux/*`：`run=true`、`linux=true`、`python=true`（`linux-engine` 與 `linux-settings-old` 搭配 `python` 內的 `tools/test_linux_release_workflow.py`；不佔 macOS、Windows 與 `core` 分片；`packaging/linuxfoo/*` 等非精確字首仍走保守全跑）。
  - `windows/proto/*`、`windows/host/*`、`windows/tip/*`：`run=true`、`win=true`、`win_msi=true`、`linux=true`（`linux/engine` 與 `linux/fcitx5-client` 直接相依 `windows/proto` 並以 `#[path]` 編譯 `windows/host`、`windows/tip` 的共用模組）。
  - `scripts/windows/build-msi.ps1`（`tools/test_sign_windows_workflow.py` 拿它的打包清單比 `release.yml` 的）、`scripts/windows/sign-windows.ps1`、`scripts/windows/test-sign-windows.ps1`、`scripts/windows/JsignNameLauncher.java`、`windows/settings/check-feed-body.sh`：`run=true`、`win=true`、`win_msi=true`、`python=true`（同時跑 Windows 建置／測試與 `python` 內的 `tools/test_sign_windows_workflow.py` 及 `check-feed-body.sh`）。
  - 其餘 `windows/*`、`scripts/windows/*`：`run=true`、`win=true`、`win_msi=true`。只跑 `windows`（略過核心測試與 rowstats 步驟）、`windows-crates`、`windows-release-ids`、`windows-msi` 與 `debug` 內的八個 Windows crate 測試，不佔 macOS、Linux、Python 或 `windows-tests`。
  - `core/*`：`run=true`、`core=true`、`mac_app=true`、`win=true`、`linux=true`、`python=true`；PR 階段略過 `windows-release-ids`、`windows-msi`（因 `windows` 與 `windows-crates` 已編譯並測過 x64／i686／arm64 全部 Windows 二進位；`windows-release-ids` 與 `windows-msi` 留待 `main` push 全跑）與僅編 C++ 標頭的 `linux-fcitx5-old`。
  - `cli/*`：`run=true`、`core=true`、`mac_app=true`（`swift`／`shell` 會建 `shanjie-eval`）、`win=true`（rowstats）、`python=true`（`--lenient-dump`）；PR 階段略過 Linux、`windows-release-ids` 與 `windows-msi`。
  - `eval/golden/*`：`run=true`、`core=true`、`mac_app=true`（`swift` 跑 macOS 專屬 libm／Accelerate golden）、`win=true`、`python=true`；PR 階段略過 Linux、`windows-release-ids` 與 `windows-msi`。
  - `eval/*`（如 `eval/dev/user-reported.txt`，且不在 `eval/golden/*`、`eval/bench/{results,kpi}/*`）：`run=true`、`core=true`、`win=true`（rowstats）、`python=true`；PR 階段不佔 macOS runner，亦略過 Linux、`windows-release-ids` 與 `windows-msi`。
  - `.github/workflows/release.yml`、`scripts/test-sparkle-notes.sh`、`tools/test_linux_release_workflow.py`、`tools/test_sign_windows_workflow.py`、`tools/bench.py`、`tools/test_bench.py`、`tools/kpi.py`、`tools/test_kpi.py`：`run=true`、`python=true`（由 `changes` 跑 `test-sparkle-notes.sh` 與 `python` 跑 `test_linux_release_workflow.py`、`test_sign_windows_workflow.py`、`windows/settings/check-feed-body.sh`、`cargo test -p shanjie-settings --lib updater::` 及 `pwsh -NoProfile -File scripts/windows/test-sign-windows.ps1 -AstOnly` 完整涵蓋所有讀取 `release.yml` 的檢查，不佔 macOS、Windows、Linux 或 `core-pr`；推到 `main` 且前一個 `main` push run 為 `success` 時亦只跑 `changes`＋`python`）。
  - 其餘 `tools/*`：`run=true`、`core=true`（`cli/tests` 會呼叫 `tools/build_probe.py`）、`python=true`；PR 階段略過 macOS、Windows 與 Linux。
  - `data/*`：`run=true`、`core=true`、`mac_app=true`、`win=true`、`win_msi=true`、`linux=true`、`python=true`（僅略過純 C++ 的 `linux-fcitx5-old`）。
  - 其他路徑（含 `Cargo.toml`、`Cargo.lock`、`.github/workflows/ci.yml`、未列出的 `scripts/*` 與任何新目錄）一律八個全開（保守多跑）。
  - 只認整段資料夾名：`macosx/…`、`windowsfoo/…`、`linuxfoo/…`、`packaging/linuxfoo/…`、`corefoo/…`、`scripts/windowsx.sh` 都算「其他路徑」；`linux/fcitx5x/…` 落在 `linux/*` 而非 `linux/fcitx5/*`。
  - 沒有輸入（空的或讀不到的 diff）時八個全開：不讓壞掉的 diff 略過測試。
- 兩種情況直接八個全開：比較基準是全零（新分支），或基準 commit 不在歷史裡（force push）。
- **推到 main 時的額外條件**：算出 `run=false` 或純 `python`（`run=true`、`python=true` 且其餘六個分面旗標皆為 `false`）之後，還要同時滿足兩件事，否則退回八個旗標全開（`run=true` 與全部分面 `true`）：
  1. 前一個 main commit 的 `ci.yml` push run 結論是 `success`（`gh api …/actions/workflows/ci.yml/runs?head_sha=<前一個 commit>&event=push&branch=main`，取最後建立的那個；查不到記為 `none`）。理由：只改文件或只改 `release.yml`／Python 測試的 commit 如果接在紅的、被取消的或沒跑完的 run 後面就略過或縮減，整個 run 會是 `success`，發版關卡就會放行最後一次紅燈的程式。這個檢查看的是決策當下的前一個 run；之後重跑那個 commit 才變紅，不會回頭影響已略過或縮減的 commit。
  2. 若本次是同一個 run 的重跑（`GITHUB_RUN_ATTEMPT > 1`），查詢所有先前嘗試（`actions/runs/$GITHUB_RUN_ID/attempts/<k>/jobs`），在將被略過的範圍內（純文件為 `changes` 以外全部 job；純 `python` 為 `changes` 與 `python` 以外全部 job）不得有任何結論非 `success` 且非 `skipped` 的 job（API 查詢失敗時保守退回全開）。理由：避免先前因前次 push 未綠而全跑並出現平台失敗的 commit，在前次 push 後來轉綠後按下「Re-run all jobs」被縮限放行而未重驗失敗的平台工作。
- 逾時 5 分鐘。

### 1.3 驗證略過判斷

- 只改 `eval/bench/results/` 的 PR：`changes` 輸出 `run=false`，其餘 job 全是 skipped，run 結論 `success`。
- 只改一個 `.md` 的 PR 同樣。
- 只改 `site/data/*.json`、`eval/bench/kpi/*` 或 `docs/spec/*` 的 PR 同樣；同一個 PR 再加 `core/src/lib.rs` 之類的程式路徑就 `run=true`。
- 只改 `macos/` 的 PR：`changes` 印 `run=true mac_app=true`、其餘六個為 `false`，只跑 `swift`（略過 PR macOS 專屬核心檢查）與 `shell`，其餘 job 全略過。只改 `linux/engine/`、`linux/settings/` 或 `linux/settings-file/` 的 PR 只跑 `linux-engine` 與 `linux-settings-old`；只改 `packaging/linux/` 的 PR 只跑 `linux-engine`、`linux-settings-old` 與 `python`（改到 `distros.json` 時另加 `linux-fcitx5-old`）；只改 `windows/settings/` 或 `scripts/windows/` 的 PR 只跑 `windows`（略過核心測試與 rowstats）、`windows-crates`、`windows-release-ids`、`windows-msi` 與 `debug` 內的八個 Windows crate 測試（不佔任何 macOS runner）；改到與 Linux 共用的 `windows/{proto,host,tip}/` 時另加 `linux-engine` 與 `linux-settings-old`；只改 `core/` 的 PR 略過 `windows-release-ids`、`windows-msi` 與 `linux-fcitx5-old`。
- 規則的測試是 `scripts/test-ci-changes.sh`（`changes` job 每次都跑）；比較範圍的測試在 `tools/test_ci_workflow.py`（`python` job），直接執行 `ci.yml` 裡那一步。手動核對：`printf 'macos/a.swift\n' | scripts/ci-changes.sh` 印 `run=true`、`mac_app=true`、其餘六個為 `false`。

## 2. job 一覽

| job | runner | 內容 | 逾時 |
|---|---|---|---|
| `changes` | `ubuntu-24.04`（同倉庫走 `vars.LINUX_TRUSTED_RUNNER`，見下） | §1.2 | 5 分 |
| `core (cli)`、`core (share)`、`core (rest)` | 停用（`if: false`） | 保留矩陣定義以維持 `scripts/ci-shard.sh macos --check-matrix` 相容，不再於 `main` push 或 PR 啟用（改由 `core-pr` 五片在 `ubuntu-24.04` 與 `swift` 內的 `macOS-only core checks` 完整涵蓋，避免搶佔 5 台 macOS runner 與 `macos-15` Accelerate 1-ULP 差異） | — |
| `core-pr (cli)`、`core-pr (share)`、`core-pr (pack)`、`core-pr (extra)`、`core-pr (rest)` | `ubuntu-24.04`（設定 `vars.LINUX_TRUSTED_RUNNER` 且符合同倉庫信任條件時改用對應分片的自管暫存 runner；fork PR 或未設定一律回退 `ubuntu-24.04`） | 下載並核對模型；`core` 與 `cli` release 測試分五片（§3.1），拆出 `pack`（`pack_layer`＋`engine_cap`）與 `extra`（單獨跑最久的 `engine_share`）降低單片耗時；僅在 `core=true` 時跑（`main` push 除純文件或綠燈上的純 `python` 改動外一律全開，§1.2） | 各 45 分 |
| `debug` | `ubuntu-24.04`（支援 `vars.LINUX_TRUSTED_RUNNER`，見下） | 下載並核對模型；`core=true` 時跑 `core` examples/unit/doc、`cli` unit；`win=true` 時跑 `shanjie-win-proto` debug 與八個 Windows crate 的 release 測試；`core=true && win=true` 時建評測 CLI 並跑六份 rowstats（Windows 比對的 Linux 側）；PR 僅在 `core=true \|\| win=true` 時跑 | 45 分 |
| `debug-tests (1)`、`debug-tests (2)` | `ubuntu-24.04`（支援 `vars.LINUX_TRUSTED_RUNNER`，見下） | 下載並核對模型；`core/tests/*.rs`（debug）分兩片（§3.2）；PR 僅在 `core=true` 時跑 | 各 45 分 |
| `linux-engine` | ubuntu-24.04 | 下載並核對模型；裝 ibus、gir1.2-ibus-1.0、python3-gi、dbus-bin、dbus-daemon、fcitx5、fcitx5-modules、fcitx5 開發套件、cmake、g++、bubblewrap、pkg-config、libgtk-4-dev、libadwaita-1-dev；`cargo test --locked -p bopomola-engine`、`-p bopomola-settings-file` 與 `-p bopomola-fcitx5-client`；設定程式的建置與測試（`cargo test --locked --manifest-path linux/settings/Cargo.toml`，`docs/spec/linux.md` §10）；`bopomola-engine` 的 release 建置（`dev`）；不碰桌面的 IBus 按鍵 E2E（`linux/engine/e2e/e2e.sh`，`docs/spec/linux.md` §6）；socket 入口的 E2E（`linux/engine/e2e/socket_e2e.py`）；客戶端對真引擎的測試（`--test engine`）；以 CMake 建 fcitx5 addon 並核對 `.so` 只匯出 `fcitx_addon_factory_instance`；不碰桌面的 fcitx5 E2E（`linux/fcitx5/e2e/e2e.sh`，`docs/spec/linux.md` §7.8）；PR 僅在 `linux=true` 時跑 | 45 分 |
| `linux-fcitx5-old (ubuntu-22.04)`、`linux-fcitx5-old (debian-12)` | `ubuntu-24.04` 上的 Docker 容器（同倉庫 PR 走 `vars.LINUX_DOCKER_TRUSTED_RUNNER`，見下） | `linux/ci/old-distro.sh fcitx5`，映像用 `packaging/linux/distros.json` 釘死的 digest，腳本先核對 `/etc/os-release` 是那個發行版：容器裡裝 cmake、g++、fcitx5 開發套件，只編 fcitx5 addon 的目的檔（`bopomola_obj`，fcitx5 5.0.14 與 5.0.21；不連結、不跑 E2E，`docs/spec/linux.md` §7.7）；PR 僅在 `linux_fcitx5_old=true` 時跑 | 各 20 分 |
| `linux-settings-old (ubuntu-22.04)`、`linux-settings-old (debian-12)` | 同上 | `linux/ci/old-distro.sh settings`：只建置設定程式（`cargo build --locked --manifest-path linux/settings/Cargo.toml`），確認最舊的 GTK 4 與 libadwaita（Ubuntu 22.04 的 GTK 4.6／libadwaita 1.1、Debian 12 的 libadwaita 1.2.2）編得過；容器以 root 執行，寫入端在 root 下照設計拒絕，所以不跑測試；PR 僅在 `linux=true` 時跑 | 各 30 分 |
| `windows` | windows-2025 | 見 §3.3；`needs: changes`，PR 僅在 `win=true` 時跑（核心測試與 rowstats 步驟另要求 `core=true`） | 60 分 |
| `windows-crates` | windows-2025 | 下載並核對模型；七個 Windows crate 的 release 測試（`shanjie-host` 為主，與 `windows` 並行，§3.3）；PR 僅在 `win=true` 時跑 | 45 分 |
| `windows-tests (1)`、`windows-tests (2)` | windows-2025 | 下載並核對模型；`core/tests/*.rs`（release）分兩片，與 `windows` 並行（§3.3）；PR 僅在 `core=true && win=true` 時跑 | 各 45 分 |
| `windows-release-ids` | windows-2025 | 下載並核對模型；正式版身分測試（`x64` 與 `i686` WOW64 TIP）與 `shanjie-installer-ca` 測試，與 `windows-msi` 並行（§3.7）；僅在 `win_msi=true` 時跑（`main` push 除純文件或綠燈上的純 `python` 改動外一律全開，§1.2） | 45 分 |
| `windows-msi (x64)`、`windows-msi (arm64)` | windows-2025 | 分架構建 Windows 安裝程式（MSI 三份，另建 `bopomola-<版本>-<架構>-setup.exe`）並核對（含 `x64` 的 `shanjie-setup --features release-ids` 測試）；見 §3.7；僅在 `win_msi=true` 時跑（`main` push 除純文件或綠燈上的純 `python` 改動外一律全開，§1.2） | 各 90 分 |
| `rowstats` | `ubuntu-24.04`（支援 `vars.LINUX_TRUSTED_RUNNER`，見下） | Linux 與 Windows 的六份 rowstats 逐位元組比對（§3.3）；`needs: [changes, debug, windows]`，僅在 `core=true && win=true` 時跑 | 5 分 |
| `python` | `ubuntu-24.04`（支援 `vars.LINUX_TRUSTED_RUNNER`，見下；`sqv` 已預裝時略過 `sudo apt-get`） | 下載並核對模型；Python 工具、資料建置腳本、Linux／Windows 發版安全、`release.yml` 更新清單與 PowerShell 7 AST 檢查（§3.4）；僅在 `python=true` 時跑（§1.2） | 30 分 |
| `swift` | `macos-26`（`main` push 或同倉庫非 fork PR 且設定 `vars.MACOS_TRUSTED_RUNNER` 時改用該自管暫存 runner；fork PR 一律回退 `macos-26`） | 下載並核對模型；核心靜態庫；於 `core=true` 時加跑全部 macOS 專屬核心／CLI 檢查（Accelerate `tinylm::`、`sha256_hw::`、`mmap::`、`predidx` macOS 雜湊釘選、`mmap_rss`、`asset_mode_maps`、`learn_store`、macOS libm f64 golden、`engine_mixed::timing_english_completions`、`cli` `golden`/`colloquial`/`reading_decode`）；核心對兩個 iOS 目標平台的 `cargo check`；C 標頭冒煙測試；Swift 測試；僅在 `mac_app=true` 時跑（`main` push 除純文件或綠燈上的純 `python` 改動外一律全開，§1.2） | 90 分 |
| `shell` | `macos-26`（與 `swift` 條件相同、但看另一個變數 `vars.MACOS_SHELL_TRUSTED_RUNNER`，預設不設，見下；Step 3/6/7 啟動沙盒 App 需 Aqua GUI 工作階段，所以自管 runner 的虛擬機必須會自動圖形登入；與 `swift` 並行） | 沙盒組建、容器移轉、selftest、驗收檢查、安裝程式、Homebrew cask（不含 Swift 測試）；僅在 `mac_app=true` 時跑（§1.2） | 30 分 |

- 無論 `main` push 或 PR，核心 release 測試一律由 `core-pr` 五片跑在 `ubuntu-24.04`（無 macOS 排隊），全套最多只佔 **2 個** macOS runner（`swift`、`shell`，並於 `swift` 的 `macos-26` 補跑全部 macOS 專屬核心／CLI 檢查：Accelerate `tinylm::`、`sha256_hw::`、`mmap::`、`predidx` macOS 雜湊釘選、`mmap_rss`、`asset_mode_maps`、`learn_store`、`engine_digits` 4 項、`pack_oov`、`engine_auto_english`、`engine_mixed::timing_english_completions`、`cli/tests/golden::predict_matches_python_golden`、`cli/tests/colloquial::no_option_is_byte_identical_to_before`、`cli/tests/reading_decode::no_reading_decode_is_what_main_printed`），未觸及 `mac_app` 的 PR（如只改 Windows、Linux、`tools/` 或非 golden 的 `eval/`）一個都不佔（§1.2）。GitHub 免費與 Pro 方案整個帳號同時最多 5 個 macOS job，把單次 `main` push 與 PR 皆壓在最多 2 個 macOS runner，避免觸及帳號上限並大幅緩解排隊。
- **`shell` 的獨立開關（`vars.MACOS_SHELL_TRUSTED_RUNNER`）**：預設不設，`shell` 跑在 GitHub 託管的 `macos-26`。GitHub 缺 macOS 機器時手動設定，自管 runner 排隊較久時刪掉；`swift` 與發版要跑在哪裡只看 `vars.MACOS_TRUSTED_RUNNER`，不受這個變數影響；但自管端一次只開一台虛擬機，打開後 `shell` 會和它們排同一個隊。值必須和 `vars.MACOS_TRUSTED_RUNNER` 相同：同一輪的 `swift` 與 `shell` 用同一個標籤、同一組自管 runner，各自開一台用完即丟的虛擬機。設定前，自管端要先換成會自動圖形登入的映像，並允許 `shell` 這個 job；否則自管端遇到不允許的 job 會停止派工。已經在排隊的 job 不會改換機器，要取消那一輪再重跑。
- **Linux 信任自管暫存 runner 路由（`vars.LINUX_TRUSTED_RUNNER`、`vars.LINUX_DOCKER_TRUSTED_RUNNER`）**：
  - `ci.yml`（`vars.LINUX_TRUSTED_RUNNER`）：單一真相清單在 `tools/linux_ci_catalog.json`，僅納入 11 個不需特權容器／`bwrap`／機密的 Ubuntu job：`changes`（每輪的第一個 job，其他 job 都等它；它的 token 多一個 `actions: read`）、`core-pr`（5 片：`cli`、`share`、`pack`、`extra`、`rest`）、`debug`、`debug-tests`（2 片：`1`、`2`）、`rowstats` 與 `python`。每個 job／矩陣分片各自對應唯一的執行標籤（`format('{0}-{1}-{2}-<slug>', vars.LINUX_TRUSTED_RUNNER, github.run_id, github.run_attempt)`），避免同一 run 的不同分片互相搶領。信任邊界條件與 macOS `swift`（`vars.MACOS_TRUSTED_RUNNER`）一致：僅在 `github.repository == 'Nanako0129/BopoMola'` 且為 `push` 到 `refs/heads/main`，或同倉庫非 fork `pull_request`（同時要求 `head.repo.full_name == 'Nanako0129/BopoMola'` 與 `head.repo.fork == false`，已刪除的 fork 因 `head.repo` 為 `null` 而 fail-closed），且有設定 `vars.LINUX_TRUSTED_RUNNER` 時才派往自管 runner；其餘情況或移除該變數時立即回退 GitHub 託管 `ubuntu-24.04`，不需改 workflow。
  - `linux-packages.yml`（`vars.LINUX_DOCKER_TRUSTED_RUNNER`）：單一真相清單在 `tools/linux_docker_ci_catalog.json`，僅納入 21 個 `x86_64` job（`matrix`、`data`、`data-rpm`、`data-pkg`、`unsigned-manifest`，以及 `packaging/linux/distros.json` 全部 8 個發行版的 `engine (<distro>, x86_64)` 與 `install (<distro>, x86_64)`）。另有 `ci.yml` 的 4 個 job（`linux-fcitx5-old` 與 `linux-settings-old` 各兩個發行版，清單的 `other_workflows`）用同一組服務。信任邊界較 `ci.yml` 的其他 job 更嚴格，**僅限** `github.event_name == 'pull_request'` 且 `github.repository == 'Nanako0129/BopoMola'`、同倉庫非 fork（`head.repo.full_name == 'Nanako0129/BopoMola'` 與 `head.repo.fork == false`），且有設定 `vars.LINUX_DOCKER_TRUSTED_RUNNER` 時才派往無特權 rootless Docker 自管暫存 runner（標籤 `format('{0}-{1}-{2}-<slug>', vars.LINUX_DOCKER_TRUSTED_RUNNER, github.run_id, github.run_attempt)`）；任何 `push`（含 `main` 與 `v*` tag）、`workflow_dispatch`、fork／已刪除 fork PR 或未設定該變數時一律回退 GitHub 託管 `ubuntu-24.04`。被別的 workflow 呼叫（`workflow_call`）時，`github.event_name` 是呼叫端的事件：唯一的呼叫端 `release.yml` 只由 `v*` tag 與 `workflow_dispatch` 觸發，所以發版一律在 GitHub 託管 runner；`tools/test_ci_workflow.py` 會擋下第二個呼叫端，以及 `release.yml` 多出來的觸發事件。
  - **`linux-packages.yml` 跑哪些組合**（`matrix` job 決定；`tools/test_ci_workflow.py` 直接執行那個步驟來測）：全套是 8 個發行版 × 2 架構。同倉庫 PR 沒改到 `packaging/linux/**` 或 `linux-packages.yml` 時，`x86_64` 照跑 8 個，`aarch64` 只跑每種套件格式各一個（`debian-12`、`fedora-45`、`archlinux`），並略過需要全部套件的 `unsigned-manifest` 與 `repo-smoke`：GitHub 的 `aarch64` 機器排隊最久。每天 19:23 UTC（台北 03:23）在 `main` 上的排程、`v*` tag、手動觸發、`release.yml` 的呼叫與 fork PR 都跑全套；所以只在其他發行版的 `aarch64` 才會出的錯，要到合併後的那次排程才看得到。不在每次推到 `main` 時跑：合併的次數多，省下的 `aarch64` 工作幾乎會全部用回去。
  - **永久排除項目**：`ci.yml` 的 `linux-engine`（`socket_e2e.py` 的 `app-flatpak-` 與 `snap.` scope 兩項要有使用者層級的 systemd，容器裡沒有，會被略過）；`linux-packages.yml` 的所有非 PR 觸發（`push`、`schedule`、`v*` tag、`workflow_dispatch`，含 `release.yml` 的呼叫）、全部 16 個 `aarch64` 矩陣格（維持 `ubuntu-24.04-arm`）與 `repo-smoke`（維持 `ubuntu-24.04`）；以及 `release.yml`、`latency-report.yml` 與所有外部 fork PR，一律維持在 GitHub 託管 runner，不進自管 Linux runner。
  - **三方共存字首規則**：`vars.MACOS_TRUSTED_RUNNER`、`vars.LINUX_TRUSTED_RUNNER` 與 `vars.LINUX_DOCKER_TRUSTED_RUNNER` 三組標籤字首（及各自 runner 名稱字首；`vars.MACOS_SHELL_TRUSTED_RUNNER` 不是第四組，它的值就是 `vars.MACOS_TRUSTED_RUNNER` 的值）彼此兩兩不得互為字首，且不得與 GitHub 保留標籤（`self-hosted`、`linux`、`macos`、`windows`、`x64`、`arm64`、`ubuntu-24.04`、`ubuntu-24.04-arm`、`macos-26`）重疊。`python` job 內的 `tools/test_ci_workflow.py` 會在乾淨 checkout 下驗證 `ci.yml`／`tools/linux_ci_catalog.json` 與 `linux-packages.yml`／`tools/linux_docker_ci_catalog.json`／`packaging/linux/distros.json` 的完整一致性（含已刪除 fork 負向探針、三方字首互斥與排除清單斷言）。
- 上表是 `ci.yml` 的 job。改到 `core/`、`cli/`、`data/` 等路徑的 PR 另由 `latency-report.yml` 跑一個 `ubuntu-24.04` 的 job，比較 PR 與 merge-base 的逐鍵延遲；只報告、不擋合併（§9）。
- 分片的 job 用 `strategy.matrix`（鍵 `shard`），`fail-fast: false`：一片失敗，其他片照樣跑完。片名與每一片跑哪些檔見 §3.1 的「分片」。
- 所有 action 都用 commit SHA 釘住（註解寫版本）。
- 所有 checkout 都 `persist-credentials: false`。

### 2.1 工具鏈

- 每個跑 cargo 的 job（`core`、`core-pr`、`debug`、`debug-tests`、`windows`、`windows-crates`、`windows-tests`、`windows-release-ids`、`windows-msi`、`python`、`swift`、`shell`、`linux-engine`）都有同一個 `dtolnay/rust-toolchain` 步驟，`toolchain: 1.99.1`（`linux-settings-old` 在容器裡用釘死雜湊的 `rustup-init` 裝同一版）；action 本身釘在 master 的一個 commit（它的 `stable` 分支每次合併都重生）。`swift` 的這一步另外用 `targets` 輸入裝 `aarch64-apple-ios` 與 `aarch64-apple-ios-sim`（§3.5 的 iOS 檢查）。
- repo 沒有 `rust-toolchain` 檔，工具鏈只靠這一步固定。理由：評測分數要與 Python 參考實作的 golden 逐位元組相同，編譯器的程式碼生成變動曾讓一個分數差 1 ulp（`powf` 被降成 `exp10`）。
- `release.yml` 的 `build`、`build-windows` 與 `sign-windows` 都用同一個版本與同一個 action；改版本要兩個檔一起改。
- 工作區的 debug 測試用 `[profile.test] opt-level = 1`（`Cargo.toml`），保留 debug assertions 與整數溢位檢查；完全不最佳化時，逐鍵的預測掃描讓 dev302 重播超過 job 上限（當時 20 分鐘；重播現在在 `debug-tests`，每片 45 分鐘）。

### 2.2 模型下載：`scripts/fetch-models.sh`

- 所有 `ci.yml` job 下載與核對模型的唯一一份；`release.yml` 的 `build` 另有自己的一份（相同的資產與核對，見 §5.1）。
- 用 `gh release download <Release 代號> --repo $GITHUB_REPOSITORY -p <檔名> -D data/lm` 抓七個 Release 的資產：通語（`bigram.sjlm`）、辨類（`classes.sjc`）、承接（`kn.sjkn`）、會意（`tinylm.sjtl`）、連文書面與聊天（`trigram.sjt3`、`trigram-chat.sjt3`）、常談（`colloquial.sjlm` 與 `colloquial-attribution.tsv`）。現行 Release 代號與版本以 `data/models.tsv` 與 `docs/spec/models.md` 為準。
- 抓完立刻用進版控的 `data/*.sha256` 核對（`shasum -a 256 -c`；Windows runner 的 Git Bash 沒有 `shasum` 時改用 `sha256sum -c`，檔案格式相同）。核對放在建置之前，讓 job 在幾秒內帶著清楚的訊息失敗，不是建完才失敗。
- 需要 `gh` 與 `GH_TOKEN`（Actions 的 `github.token`）；repo 用 Actions 設好的 `$GITHUB_REPOSITORY`。
- 換模型時，雜湊檔、`cli/tests/golden.rs`（重複前兩個模型的雜湊）、`release.yml` 的下載要在同一個 PR 改；先把新雜湊合進 main 會讓 CI 拿舊檔對新雜湊而失敗。

## 3. 各 job 的內容

### 3.1 `core-pr`（`main` push 與 PR，五片 `ubuntu-24.04`；`core` 停用）

- 兩組各自合起來跑的都是 `cargo test --release --locked -p core -p cli` 的全部測試，每個測試恰好一次；都用 release、`--locked`。整個 workspace（`make test-rust` 的那一條）另外還有八個 Windows crate，它們的 release 測試在 Linux 的 `debug`（§3.2）與 Windows 的 `windows-crates`、`windows-release-ids`、`windows-msi`（§3.3、§3.7）跑，不在 macOS：
  - `cli`（`core (cli)`／`core-pr (cli)`）：`cargo test -p cli --release --locked`（`cli` 套件的全部目標與 doc-test）。
  - `share`（`core (share)`／`core-pr (share)`）：
    1. `cargo build -p core --release --locked --examples`，再 `test -f target/release/examples/pack_switch_bench`（那支 example 只編不跑；指定了測試目標的 `cargo test` 不會順便編它，而 `cargo test --examples` 會把它當成 0 個測試的執行檔來跑，所以另外編）；
    2. `cargo test -p core --release --locked --lib --bins`，加上這一片的 `--test` 清單（`macos` 與 `pr` 各自依 `scripts/ci-shards.tsv` 分配）；
    3. `cargo test -p core --release --locked --doc`。
  - `pack`（僅 `core-pr (pack)`）：`cargo test -p core --release --locked`，跑 `scripts/ci-shards.tsv` 分配給 `pr pack` 的較慢測試檔（`pack_layer`、`engine_cap`），讓 PR 階段 `ubuntu-24.04` 各片時間更均衡。
  - `extra`（僅 `core-pr (extra)`）：`cargo test -p core --release --locked`，單獨跑 `scripts/ci-shards.tsv` 分配給 `pr extra` 的最慢測試檔（`engine_share`），避免拖慢 `share` 片。
  - `rest`（`core (rest)`／`core-pr (rest)`）：`cargo test -p core --release --locked`，帶其餘每個 `core/tests/*.rs` 的 `--test`。
- **分片**（四個平台共用，`windows-tests` 與 `debug-tests` 見 §3.3、§3.2）：
  - `scripts/ci-shards.tsv`：三欄「平台（`macos`、`pr`、`windows`、`debug`）、片名、`core/<測試檔名>`」，只列離開最後一片的檔；同一平台裡沒列到的 `core/tests/*.rs` 都屬於該平台的最後一片（`macos`／`pr` 為 `rest`，Windows 與 Linux 為 `2`）。所以新增一個 `core/tests/*.rs` 不必改 CI 就會被跑到。只分 `core` 的整合測試；`cli/tests` 不進表，由 `cli` 片整包跑，新增 `cli/tests/*.rs` 同樣不必改 CI。
  - `scripts/ci-shard.sh <平台> <片名>` 印出那一片的 `--test <名稱>` 參數（一行；`macos` 與 `pr` 的 `cli` 什麼都不印），`ci.yml` 的四個分片 job（`core`、`core-pr`、`windows-tests`、`debug-tests`）照它組 `cargo test` 指令，自己不寫任何分片測試檔名。`--names` 印出該平台的片名，寫死在腳本裡：`macos` 是 `cli`、`share`、`rest`，`pr` 是 `cli`、`share`、`pack`、`extra`、`rest`，`windows` 與 `debug` 是 `1`、`2`。
  - 腳本每次執行都先檢查整張表，不合就非零結束、訊息寫出哪一列或哪個檔：每一列的片名是該平台有的（`cli` 不收 `core/tests` 的檔）；每個檔都存在；同一平台內沒有檔出現兩次；沒有空的片（空的片不帶 `--test`，會把全部的檔再跑一次）；每個平台各片合起來恰好是 `core/tests/*.rs`。
  - 每一片的第一步是 `scripts/ci-shard.sh <平台> --check-matrix`：讀 `ci.yml` 裡自己這個 job（`core`、`core-pr`、`windows-tests`、`debug-tests`）的 `shard: […]` 那一行，和 `--names` 比，數量或名稱不同就失敗。
  - 核心套件沒有 `[[test]]` 改名與 benches，所以檔名就是測試目標名。
  - 分配只為了讓各片時間相近（表裡的註解寫了依據的秒數）；怎麼分都不影響跑到哪些測試。
  - 帶好幾條 cargo 指令的步驟用 `set -x`，讓 log 印出每一條實際執行的指令：`scripts/ci-testset.py` 靠那一行判定測試執行檔屬於哪個套件（§6）。
  - 測試：`scripts/test-ci-shard.sh`（`shell` job 執行）用實際的 `ci.yml` 與表確認四個平台的 matrix 片名通過比對、每個平台各片合起來是 `core/tests/*.rs` 各一次；再用假的檔名樹確認正常輸出、新的 `core/tests` 檔落在最後一片、新的 `cli/tests` 檔什麼都不改，以及上面每一種拒絕。
- 必須在 release 跑、且 macOS 專屬測試必須在 `macos-26` 跑的原因（`main` push 與 PR 皆由 `ubuntu-24.04` 跑五片 `core-pr` release，全部 macOS 專屬檢查統一放在 `swift`（`macos-26`）的 `macOS-only core checks` 步驟，見 §3.5；避免 `macos-15` Accelerate／libm 1-ULP 差異與 5 台 macOS runner 排隊）：
  - 重播測試的逐鍵 p95 < 16 ms 斷言只有 release 才有意義。這個門檻寫在 `core/tests/common/key_budget.rs`，只有 `ci.yml` 的 `core-pr`（及停用的 `core`）設 `SHANJIE_KEY_BUDGET_MS=25`：共用的 GitHub 託管 runner 上，重播在 #218 之後量到 16.047、16.219 ms（CI run 46977491404 的 `keys 8336 … p95` 行），速度改以量測機的發版量測為準（`docs/spec/evaluation.md` §7），所以那裡只擋大幅退步。本機、量測機與延遲關卡（`latency-gate.yml`）照舊是 16 ms；
  - 數個 macOS 專屬 libm f64 golden（`core/tests/engine_digits.rs` 4 項、`core/tests/pack_oov.rs`、`core/tests/engine_auto_english.rs`、`cli/tests/golden.rs` 的 `predict_matches_python_golden`）與 `predidx` macOS 雜湊釘選在 Linux 的 libm 末位不同，只有 macOS 實際比對；
  - 小模型在 Apple 平台（macOS；iOS 在 CI 只檢查編譯（§3.5），測試只在本機模擬器跑）走 Accelerate，在 Linux 走可攜路徑（純 Rust，x86-64 上依執行期偵測用 AVX2 或 AVX-512F，aarch64 用 NEON；`docs/spec/semantic-rerank.md` §2.4）。

### 3.2 `debug`（Linux）

- 目的：debug 才有的檢查（整數溢位、標準函式庫的 debug 專屬檢查），放在 Linux runner 上跑，與 macOS 的 release 測試並行。`debug` 依 `changes` 輸出在 `core=true || win=true` 時跑，且內部步驟各自依旗標過濾（`core=true` 跑核心與 `cli` 步驟、`win=true` 跑 Windows crate 步驟、`core=true && win=true` 跑 rowstats 與上傳）；`main` push 除純文件或綠燈上的純 `python` 改動外，由 `changes` 一律將全部分面旗標設為 `true`（§1.2）。
- `scripts/check-kept-probe.sh`（`linux-engine` 也跑）：`core` 的 feature `kept-probe` 讓 Windows 常駐程序的測試讀得到引擎留著多少內容（只有數字），只由它的 dev-dependencies 打開。腳本用 `cargo tree` 查 workspace 的每個成員與不在 workspace 裡的 `linux/settings`，各平台，凡是連結到 `core` 的，有一個帶著它就失敗：`core` 自己用預設的 feature，其他的把自己的 feature 全部打開（含 `release-ids`；只有名字就叫 `kept-probe` 的不開：量測工具可以有，要在命令列寫出名字才會打開，由下面那一條擋）。已知會連結的六個（`core`、`cli`、`shanjie-host`、`shanjie-settings`、`bopomola-engine`、`bopomola-settings`）少查到一個也算失敗；先確認連 dev-dependencies 一起看時查得到，否則這個檢查什麼都沒證明。另外，腳本、workflow 與建置檔裡（註解除外）不得出現這個 feature 的名字，也不得用 `--all-features` 或 `--all-targets`（不寫名字也會打開它），免得從命令列打開。
- 跑 `core` 套件的全部測試、`cli` 套件的單元測試（`--lib --bins`），與 Windows 線上格式 `shanjie-win-proto` 的測試（debug）。另外在 `debug` 用 release 跑八個 Windows crate 的測試：`cargo test --release --locked -p shanjie-win-proto -p shanjie-tip -p shanjie-host -p shanjie-settings -p shanjie-installer-ca -p shanjie-setup-ui -p shanjie-maintain -p shanjie-setup`（`cfg(windows)` 以外的純 Rust；2026-12 以前在 macOS 的 `core (share)`，搬到這裡是為了只改 Windows 資料夾的 PR 不必用 macOS runner；`shanjie-tip`、`shanjie-win-proto`、`shanjie-settings`、`shanjie-setup-ui` 有 lib，會跑 doc-test，`shanjie-host`、`shanjie-maintain`、`shanjie-setup` 只有 `main.rs`，`shanjie-installer-ca` 的 lib 只是 cdylib）。CI 在 Linux 與 Windows 測這八個 crate。`core` 套件分在三個 job：
  - `debug`：`cargo test --locked -p core --lib --bins` 與 `--doc`；另外 `cargo build --locked -p core --examples`，再 `test -f target/debug/examples/pack_switch_bench`（理由同 §3.1）。
  - `debug-tests (1)`、`debug-tests (2)`（ubuntu-24.04，各逾時 45 分（第 2 片從 11-23 `engine_mixed` 變大以後平常 15–18 分、最慢一次約 21 分；兩次跑滿 25 分被取消，當時 `engine_mixed` 跑了 19 分以上、其他測試執行檔慢 1.16–1.56 倍，推論是慢的 runner，從 log 排除不了卡住），`needs: changes`，於 `core=true` 時跑，§1.2）：下載並核對模型，`cargo test --locked -p core` 帶 `scripts/ci-shard.sh debug <片名>` 印出的 `--test` 清單（§3.1 的「分片」）。
- 評測 CLI（`shanjie-eval`）用 release 建置，再由 `scripts/ci-rowstats.sh rowstats-linux` 跑六份 rowstats：dev302、打字測驗、錯字回報，各在聊天與書面設定下，用出貨的旗標（前文、`acg` 與 `it` 詞包、會意小模型；聊天另加常談表）。檔案以 artifact 上傳（保留 1 天）；比對在 `rowstats` job 做，對象是 `windows` 上傳的那六份。
- `scripts/ci-rowstats.sh` 是這六條指令的唯一一份；`--threads` 不改輸出的任何位元組。

### 3.3 `windows`

- `needs: changes`，和其他 job 同時開跑；於 `win=true` 時跑（其中步驟 2 與 3 的核心測試與 rowstats 另要求 `core=true`，§1.2）；所有步驟用 Git Bash，不用 PowerShell。
- 內容：
  1. 下載並核對模型（§2.2）；
  2. 核心套件的單元測試與 doc-test，release：`cargo test -p core --release --locked --lib --bins`，再另跑 `--doc`（`core/tests/*.rs` 在 `windows-tests`，見下）；
  3. 同樣的評測 CLI 與六份 rowstats，以 artifact `rowstats-windows` 上傳（保留 1 天）；
  4. 工作樹沒有 CRLF（`git ls-files --eol data eval scripts core/tests cli/tests`：不得有 `w/crlf`、`w/mixed`，每個 `i/lf` 都是 `w/lf`；理由：`digits.tsv` 帶 CRLF 會無聲地關掉數字層）；
  5. 核心也為 `i686-pc-windows-msvc`、`aarch64-pc-windows-msvc` 編譯（只建置，不跑測試）；
  6. `shanjie-tip`（Windows 文字服務 DLL）、`shanjie-host`（常駐程序）與 `shanjie-settings --lib`＋`windows/settings-ui/build-winui.ps1`（C++/WinRT WinUI 3 設定程式）以 release 建置，各帶與不帶 `timing` 功能一次；核對三者都沒有 C 執行階段的匯入與 delay-load、DLL 沒有 `shanjie_` 匯出也不相依核心、且匯入 `d2d1.dll` 與 `dwrite.dll`；七個 Windows crate（`shanjie-win-proto`、`shanjie-tip`、`shanjie-host`、`shanjie-settings`、`shanjie-setup-ui`、`shanjie-maintain`、`shanjie-setup`）的 release 測試另在並行 job `windows-crates`（`windows-2025`，逾時 45 分，與 `windows` 相同觸發條件）執行（`docs/spec/windows-tip.md` §5.10）；
  7. 預檢 runner 上 MSVC ARM64 `libcmt.lib` 並以 `aarch64-pc-windows-msvc` 編譯五個出貨產物（`shanjie-tip`、`shanjie-host`、`shanjie-settings --lib`＋`build-winui.ps1 -Arch arm64`、`shanjie-maintain`、`shanjie-installer-ca`），以 `dumpbin` 核對 `AA64` machine header、靜態 CRT、零 delay-load、DLL `d2d1`/`dwrite`、`shanjie-maintain.exe` 的 S1 6-DLL 靜態白名單與 ASLR/DEP 旗標，以及 `installer-ca.dll` 6-DLL 靜態白名單及四個匯出（`AskKeep`、`KillHost`、`DeleteSettings`、`DeleteMemory`）；
  8. 執行 `pwsh -NoProfile -File scripts/windows/test-sign-windows.ps1`（對 `scripts/windows/sign-windows.ps1`、`scripts/windows/test-sign-windows.ps1` 與 `.github/workflows/release.yml` 全部 `pwsh` 步驟做 PowerShell 7 AST 語法檢查，並跑正反行為測試：換行／NUL 拒收、遮罩、TSA URL 白名單、junction-safe 快取清理、JDK `@argfile` 與假 `signtool` 輸出解析）。
- 比對在另一個 job `rowstats`（ubuntu-24.04，逾時 5 分，不 checkout）：`needs: [changes, debug, windows]`，下載兩邊的 artifact，逐檔 `cmp`，兩邊都必須剛好 6 份。拆成自己的 job，是為了讓 `windows` 不必等 `debug` 跑完才開始（以前最長的一條是 `debug` 加 `windows`）。於 `core=true && win=true` 時跑（兩邊才都上傳 rowstats，§1.2）；`debug` 與 `windows` 都成功時它一定會跑；其中一個失敗時它被略過，但整個 run 照樣是 failure。
- `core/tests/*.rs` 在另一組 job `windows-tests (1)`、`windows-tests (2)`（windows-2025，各逾時 45 分（12-02 第 2 片跑完的 13 次介於 14.6–25.1 分，半數超過 22 分，同一天兩次 main push 跑滿 25 分被取消；第 2 片最久的是 `pack_layer.rs`（約 5 分）與 `engine_mixed.rs`（約 3–4 分），整片測試合計約 22 分、另加編譯約 2 分，是整片接近上限，不是哪一支卡住），`needs: changes`，於 `core=true && win=true` 時跑（§1.2），所有步驟用 Git Bash）用 release 跑，與 `windows` 並行：下載並核對模型，`cargo test -p core --release --locked` 帶 `scripts/ci-shard.sh windows <片名>` 印出的 `--test` 清單（§3.1 的「分片」）；每一片都略過七個逐鍵 p95 斷言的測試（4 vCPU 的 runner 量不準；它們的選字斷言在 Linux 與 macOS 的 job 照跑）。Windows 沒有 Accelerate，小模型的重排走可攜路徑；`core/tests/engine_cap.rs` 每個測試打 70–128 個音節、每一鍵都重排，是 Windows 核心測試裡最久的一個檔，runner 的快慢差也主要出在它。它沒有逐鍵 p95 的測試。
- **行程記憶體的上限**（第 2 片的 `core/tests/mmap_rss.rs`）：另開一個乾淨的子行程依序載入出貨的各個檔、打一句、重排一次，用 `GetProcessMemoryInfo` 讀私人提交（`PrivateUsage`）與工作集，兩行數字一律印在 log 裡（`e2e_private_usage_mib`、`e2e_working_set_mib`），測試通過時也有。斷言只看私人提交在各階段的增加量：整塊提交但還沒碰過的記憶體只有它看得到。

  | 階段 | 上限（MiB） | 實測最大 | 要抓的退步 |
  |---|---|---|---|
  | `Engine::new` | 10 | 見下 | `lexicon-core.sjlx`（28.1）整份進 heap；載入時填滿區塊快取 |
  | `load_lm` | 15 | 11.7 | `bigram.sjlm`（84.4）整份進 heap |
  | `load_tinylm` | 2.5 | 0.2 | `tinylm.sjtl`（29.5）整份進 heap |
  | 延後載入的 `trigram.sjt3` | 3 | 0.5 | 整份（49.4）進 heap |
  | 打第一句 | 12 | 見下 | `lexicon-core.sjlx`（28.1）這種大檔整份進 heap |
  | 第一次重排 | 8 | 5.7，含打第一句 | 工作記憶體一次整塊提交（至少 40.7） |
  | 從頭到第一次重排的總和 | 32.5 | 見下 | 一個階段省下的被另一個階段用掉 |

  上限＝兩台機器（一般桌上型電腦與 CI runner）各 10 次的最大值，加上 2 MiB 或四分之一（取大者），進位到 0.5，而且要小於要抓的退步的一半。三個例外：那 20 次量的時候，區塊快取（8）大部分在 `Engine::new` 就提交了，現在載入不經快取，改由打第一句時提交；所以 `Engine::new` 的上限照扣掉那部分的值算，「打第一句」的上限是快取的 8 加 4；總和是最大值加 2，一個階段變多不能靠另一個階段變少遮住。`colloquial.sjlm`（4.5）與 `trim_memory()` 沒有自己的上限（前者算在總和裡；總和若降到 28 以下，整份常談進 heap 也超不過 32.5，那時上限要跟著降）：前者的上限會超過檔案大小的一半；後者同時放掉約 9 MiB 別的東西，重排的工作記憶體沒還時看不出來。
- Windows 版本身的規格見 `docs/spec/windows-tip.md`。

### 3.4 `python`（Linux）

- 都是開發工具與資料建置腳本的測試，golden 在 Linux 上與 macOS 逐位元組相同（含 dev302 的 rowstats）。
- 環境變數 `SHANJIE_TW_CLEAN=off`：台灣用語轉換表不在 repo 裡，Python 測試用自己的表或不用表。
- 步驟（照 `ci.yml` 的順序）：
  1. 寬鬆比對一致性（Rust 與 Python 對同一份探針的輸出相同，變體表確實有套用）；
  2. 變調列（sandhi）、公開探針與 unigram overlay 的重建與比對；
  3. 在拋棄式 venv 裝 `numpy==2.5.4`（需要 numpy 的步驟用；其餘步驟用 runner 的 `python3`）；
  4. 評測統計（`tools.test_evalstats`），與 Python 版 dev302 rowstats 逐位元組等於 `eval/golden/s2-lm-dev302-{chat,formal}.rowstats`（書面那一份讀三元表，所以在 numpy venv 裡跑）；
  4a. 判準 v2（`reference/proto/test_judge_v2.py`、`tools/test_check_forms_extra.py`、不帶辭典的 `tools/check_forms_extra.py`），與 Python 版 dev302 的 v2 rowstats（有無測試用可接受答案檔）逐位元組等於 `eval/golden/s2-lm-dev302-{chat,formal}-jv2{,-accept}.rowstats`（同樣在 numpy venv 裡跑；`docs/spec/evaluation.md` §3.8）；
  5. 詞包與詞庫建置腳本的測試（動漫與遊戲詞包、資訊與 AI 詞包、迷因與實況用語詞包、美妝詞包、人名詞庫、變調建置、`pack-oov` golden 的 Python 一半）；
  6. 模型建置腳本（`tools/test_build_lm.py`、`tools/test_extra_lexicon.py`）、承接檔（`tools/test_kn_cont.py`）、基準測試工具（`tools/test_bench.py`）、讀音解碼豁免表、KPI 表工具、英文詞表建置、覆蓋詞與讀音、常談署名表、保留集守衛、三元表（`tools/test_build_trigram.py`，需要 numpy venv）、安裝介面宋體子集產生工具（`tools/test_build_setup_font.py`）、Windows 簽章發版管線靜態安全測試（`tools/test_sign_windows_workflow.py`）、Windows 更新清單與 `release.yml` 一致性檢查（`windows/settings/check-feed-body.sh .github/workflows/release.yml` 與 `cargo test --locked -p shanjie-settings --lib updater::`）、PowerShell 7 AST 語法檢查（`pwsh -NoProfile -File scripts/windows/test-sign-windows.ps1 -AstOnly`）、Linux 發版套件庫安全測試（`sqv`＋`tools/test_linux_release_workflow.py`）與動漫迷因詞包建置測試（`tools/test_build_acgmeme_pack.py`）。
- 如果出現只在 macOS 才成立的 golden，把那一步移回 macOS 的 job。
- workflow 參數長度檢查（`tools/test_check_workflow_argv.py`）也在這個 job，內容見 §6。
- 詞庫健檢工具自己的測試（`tools/test_check_lexicon.py`）也在這個 job；正式詞庫的健檢手動跑，內容見 `docs/spec/lexicon-and-packs.md` §1.6。

### 3.5 `swift`（macOS）

- 下載並核對模型；`cargo build --release --locked -p core`（產生 `macos/Package.swift` 連結的 `target/release/libcore.a`）；不需要 `make bundle`。
- **macOS 專屬核心檢查（於 `core=true` 時跑；`main` push 除純文件或綠燈上的純 `python` 改動外由 `changes` 強制設為 `true`，開啟 `set -x` 供 `ci-testset.py` 區分套件）**：因為 `main` push 與 PR 的 `core-pr` 五片皆跑在 `ubuntu-24.04`，此處在 `macos-26` 上執行全部 macOS 專屬核心與 CLI 測試：`core` 的 Accelerate `tinylm::`、`sha256_hw::`、`mmap::`、`predidx::tests::the_fixed_input_builds_the_pinned_image`、`mmap_rss`、`asset_mode_maps`、`learn_store`（Darwin symlink／FIFO 拒絕驗證）、`engine_digits`（4 個 macOS libm 測試）、`pack_oov`、`engine_auto_english`、`engine_mixed::timing_english_completions`，以及 `cli` 的 `golden::predict_matches_python_golden`、`colloquial::no_option_is_byte_identical_to_before` 與 `reading_decode::no_reading_decode_is_what_main_printed`。
- **iOS 檢查**：`cargo check --locked -p core --lib --tests --examples`，對 `aarch64-apple-ios`（實機）與 `aarch64-apple-ios-sim`（Apple 晶片 Mac 上的模擬器）各一次；任一個編不過，這個 job 就失敗。只檢查編譯，不連結、不跑測試：iOS 的測試在本機的模擬器跑（`xcrun simctl spawn`，一支接一支），CI 不開模擬器。放在 `swift` 而不另開 job：維持單次全跑只佔 2 個 macOS runner（`swift`＋`shell`，§2），避免多開一個 macOS job 排隊。
- **C 標頭冒煙測試**：先用 `cargo rustc … --print native-static-libs` 取得需要連結的系統函式庫並確認非空（macOS 的 `cc` 少了這些也能連結，空的擷取會無聲地通過），再用 `cc -std=c11 -Wall -Wextra -Werror` 編 `core/tests/c/abi_smoke.c`，執行兩次：一次只給詞庫與模型，一次再給一個全新的學習資料夾（跑學習的檢查）。
- **Swift 測試**：`swift test --package-path macos --force-resolved-versions --parallel --xunit-output <暫存檔>`，之後從 xUnit 檔印出 testcase 數。接著同一個指令加 `-Xswiftc -DSHANJIE_TIMING -Xswiftc -DSHANJIE_RELEASE_BUILD` 再跑一次（計時建置的區塊也編進去，`docs/spec/semantic-rerank.md` §8.6；測試連結到的程式裡只有善解更新的簽章規則看後一個旗標，所以出貨的規則也測到，`docs/spec/install-and-update.md` §4.3），testcase 數要比前一次多，否則這一步失敗。
  - `--parallel` 每個測試方法一個 xctest 程序。
  - 並行時 XCTest 不印 `Executed N tests` 總計，所以數量從 xUnit 數；SwiftPM 並行時 xUnit 不標 `XCTSkip`，所以沒有略過數，要確認某個被略過的測試仍在，就看 testcase 名稱清單。
  - 包含行為測試 `LogTests.testShellLogsNothingButStaticTextAndCodes`（`docs/spec/privacy.md`）：在具管理員群組的 runner（GitHub `macos-26` 與本機 `make test-swift`）一律完整執行 `/usr/bin/log stream` 與 stdout／stderr 洩漏檢查；在去權限的非管理員自管 VM 上，只有當 `/usr/bin/log stream` 明確以非 0 結束並回報 `Must be admin`（`com.apple.logd.admin`）時，仍會完整執行全部 stdout／stderr 洩漏檢查並只對 unified log 斷言 `XCTSkip`（逾時或其他錯誤一律失敗）。
- 不啟動任何沙盒組建：安裝程式測試自己建拋棄式的假 bundle，所以不受 §3.6 的順序限制。

### 3.6 `shell`（macOS）

依序做下列步驟（順序是規格：第 3 步之前不得啟動任何沙盒組建）：

0. 預設組建（開發版 ID `com.nyanako.inputmethod.shanjie.dev`、名稱「善解（開發版）」/ `BopoMola (Dev)`、沒有移轉清單），只建置並核對 Info.plist 與 `InfoPlist.strings`。
1. 正式 ID 組建（`BUNDLE_ID=com.nyanako.inputmethod.shanjie`），只建置；`container-migration.plist` 的 `Move` 恰為 `${ApplicationSupport}/shanjie`。
2. 沒有移轉清單的拋棄式組建（`…ci-nomanifest`），只建置。
3. `check-app.sh` 在 `CI` 未設定時拒絕執行正式 ID 的組建，且不得建立正式 container；`SKIP_RUN=1` 時通過第 2、3 項檢查。
4. 第一批沙盒啟動：容器移轉測試（`scripts/test-sandbox-migration.sh`，有沒有清單的兩種情況），逾時 10 分鐘（容器讀取若觸發系統隱私詢問會卡住）；並確認 CI 未設定、家目錄是暫存目錄、self-hosted 但沒有 `SHANJIE_EPHEMERAL_RUNNER=1`，或 self-hosted 但 `kern.hv_vmm_present` 不是 `1`（用假的 `sysctl` 回答 `0` 與不回答）時，這個測試拒絕執行且不寫入該目錄。
5. 發版關卡腳本對假 `gh` 的測試（`scripts/test-check-ci-gate.sh`，§5.3）；接著是分片腳本的測試（`scripts/test-ci-shard.sh`，§3.1）。
6. 關於頁模型清單的檢查（`scripts/test-check-models.sh`）。
7. 安裝腳本在暫存家目錄與假 App 下的檔案處理（`scripts/test-install-ime.sh`；不可能註冊任何東西）。
8. 內附 selftest（拋棄式 ID）：執行前該 ID 的 container 不存在、執行後存在（證明在沙盒裡執行）。
9. 正式 ID 組建的驗收檢查（`scripts/check-app.sh`）。另外核對 `Contents/Helpers` 的三項內容、啟用小指令的模式、簽章與 entitlements、設定程式 `善解設定.app` 的 ID、組建 ID、簽章與兩個 entitlements，並確認帶 `foo`、空字串或 `--help` 執行小指令時都以 2 結束；從不以零個參數執行它。
10. entitlements、Sparkle、啟用小指令與設定程式的 44 種變造（`scripts/test-sandbox-mutations.sh`，只檢查變造後的副本，不啟動）。
11. 安裝程式的檢查（`make installer`、`scripts/check-installer.sh`，只檢查不啟動）。
12. Homebrew cask：`scripts/test-render-cask.sh`，再把 `scripts/render-cask.sh` 產生的 cask 放進 `Casks/` 目錄跑 `brew style`（brew 只在 `Casks/` 目錄下套 cask 規則）。

### 3.7 `windows-release-ids` 與 `windows-msi`

- `windows-release-ids`（`windows-2025`，`needs: changes`，於 `win_msi=true` 時跑（§1.2），逾時 45 分，用 pwsh）：下載並核對模型（§2.2），安裝 `i686-pc-windows-msvc` target，以 `--features release-ids` 跑 `shanjie-win-proto`、`shanjie-host`、`shanjie-tip`、`shanjie-settings`、`shanjie-setup-ui`、`shanjie-maintain` 的測試與 `i686` WOW64 `shanjie-tip --lib` 測試，再跑 `shanjie-installer-ca` 的測試（與 `windows-msi` 並行）。
- `windows-msi`：`needs: changes`，於 `win_msi=true` 時跑（§1.2）；`strategy.matrix.arch: [x64, arm64]`、`fail-fast: false`；所有步驟用 pwsh（下載模型的步驟用 bash）；各分片 `timeout-minutes: 90`；跑 cargo 之前和其他 job 一樣先裝 §2.1 規定的 Rust，`arm64` 分片另預檢 MSVC ARM64 `libcmt.lib` 並安裝 `aarch64-pc-windows-msvc` 與 `arm64ec-pc-windows-msvc` target。同一個 runner 內所有 cargo 建置透過 `-CargoTargetDir build/msi/cargo`／`--target-dir build/msi/cargo` 共用外部 crate 編譯產物（不跨 run 快取，且 `build-msi.ps1` 於 `-Arch arm64` 每次呼叫都把兩份靜態庫快照至 `<out>\arm64x\` 避免互蓋；未傳 `-CargoTargetDir` 時沿用原預設目錄，`release.yml` 不受影響）。
- `windows-msi` 內容：
  1. 下載並核對模型（§2.2）；
  2. 建 A 與 C 的 DLL 與 exe（`scripts/windows/build-msi.ps1 binaries -Arch $env:ARCH -CargoTargetDir build/msi/cargo`，含 `shanjie-maintain.exe`；C 換另一個 `SHANJIE_BUILD_ID` 與版本）；
  3. 「簽章」步驟（空的、有名字，只印一行；憑證只放發版 workflow 的受保護環境，不進 `pull_request` 的 CI）；
  4. 建三份 MSI（`build-msi.ps1 msi -Arch $env:ARCH`）：A（出貨的一份，版號 `0.0.<run_number>`，檔名 `bopomola-<版號>-<arch>.msi`）、T（只給 VM 驗收用，A 加一個會失敗的自訂動作，檔名 `…-<arch>-test-fail.msi`）、C（只給 VM 驗收用，版號 `0.0.<run_number + 1>`，檔名 `…-<arch>-test-upgrade.msi`），並斷言 A、C 的 DLL 與 exe（含 `shanjie-maintain.exe`）位元組不同；
  5. 第二個「簽章」步驟（簽 MSI，同樣是空的）；
  6. `scripts/windows/check-msi.ps1 -Arch $env:ARCH` 核對 A（含 `PID_TEMPLATE` 與 PE machine header）；
  7. 同一個 job 裡以最多 4 個 `pwsh -NoProfile` 子程序（`_run-one.ps1`）並行核對三十份改壞的 A（含未授權 `ShortcutProperty` 與 `CToastActivator` 登錄竄改），再依架構核對錯架構與 ARM64X 負向複本（`wrong-arch-platform`，`arm64` 分片另測 `wrong-arch-binary`、`arm64-tip-not-arm64x` 與讀 `build/msi/a/arm64x/` 快照靜態庫的 `arm64-tip-missing-ec-export`）與 T，每一份都要失敗、失敗訊息要點到改壞的那一處（這一步在核對 A 失敗時也跑）；
  8. 帶 `timing` 的建置（共用 `build/msi/cargo`），確認 DLL 與 exe 有 `SjMarkTiming` 標記（所以 A 裡沒有它才有意義；`arm64` 分片另讀 `build/msi/a/arm64x/shanjie_tip_arm64.lib` 與 `build/msi/timing/arm64x/shanjie_tip_ec.lib` 測 `arm64-tip-ec-timing-leak`），並依架構建置 `shanjie-settings --lib --features release-ids,update-test`＋`build-winui.ps1 -ReleaseIds -UpdateTest` 執行 `update-test`（`SjMarkUpdateTest`）正負向檢查；
  9. 於 `x64` 分片執行 `windows-setup` 步驟：驗證 `shanjie-setup` fail-closed `build.rs`、建置並以 `scripts/windows/check-setup.ps1` 核對 `bopomola-0.0.<run_number>-x64-setup.exe`、跑 `shanjie-setup --features release-ids` 測試、跑 5 項 `check-setup.ps1` 負向變造測試與 2 項 `-Arch` 負向測試，並寫出 `.exe.sha256`；於 `arm64` 分片以 `build-msi.ps1 setup -Arch arm64 -CargoTargetDir build/msi/cargo` 建 `bopomola-0.0.<run_number>-arm64-setup.exe`，以 `check-setup.ps1 -Arch arm64` 核對並寫出 `.exe.sha256`（runner 是 x64，只建置與靜態核對，不跑 ARM64 setup 的測試）；
  10. 印出 A 的 SHA-256 並寫成檔；依架構上傳 artifact `windows-msi-x64`（三份 MSI、`bopomola-0.0.<run_number>-x64-setup.exe` 與各自 SHA-256，保留 7 天）／`windows-msi-arm64`（三份 MSI、`bopomola-0.0.<run_number>-arm64-setup.exe` 與各自 SHA-256，保留 7 天；T、C 的檔名帶 `test`）與 `windows-msi-check-x64`／`windows-msi-check-arm64`。
- 核對的內容、MSI 的規格與每個步驟的理由見 `docs/spec/windows-tip.md` §6.9。`ci.yml` 的 `windows-msi` 產物（`bopomola-0.0.<run>-<arch>.msi`、`bopomola-0.0.<run>-<arch>-setup.exe`）僅留作 CI artifact，絕不上傳至 GitHub Release；正式發佈不在 `ci.yml`，而是由 `release.yml` 於 `v*` tag 時經 `build-jsign`＋`build-windows` → `sign-windows` → `publish` 將簽章並驗簽通過的安裝檔（x64 的 `bopomola-<版本>-x64.msi` 與 `bopomola-<版本>-x64-setup.exe`、ARM64 的 `bopomola-<版本>-arm64.msi` 與 `bopomola-<版本>-arm64-setup.exe`，各附 `.sha256`，共 8 檔；自製 setup.exe 兩個架構都有，`docs/spec/windows-tip.md` §7、§8）附加至 GitHub Release。

## 4. 取捨與已知限制

- **為什麼拆成這些 job**：macOS runner 是 3 核、7 GiB；Rust 測試的執行檔一個接一個跑、每個執行檔內的測試同時跑，release 時平均同時約 2.4 個測試在跑，CPU 已接近滿載，同一個 job 裡再並行省不了多少，只能把工作分到別台機器或減少工作。所以：debug 與 Python 搬到 Linux，Swift 測試與 C 冒煙測試搬到 `swift`，release 測試再按測試執行檔分到三個 macOS job，Windows 與 Linux 的核心測試檔各分兩個 job。
- **分片前量到的時間**（2026-11-21～22 六趟 main 的 run）：整趟牆鐘 27.8–37.4 分，都由 macOS 的單一 `core` job 決定（1657–2231 秒：固定開銷約 30 秒、編譯 105–120 秒、62 個測試執行檔一個接一個跑 1505–2076 秒）；其次是 `windows`（1035–1388 秒）、`debug`（836–1297 秒）、`swift`（610–1035 秒）。其中一趟各執行檔的秒數加起來：macOS 上 `cli` 套件約 560 秒、`core` 套件約 970 秒；Windows 的核心測試檔約 1020 秒；Linux debug 的核心測試檔約 830 秒。`scripts/ci-shards.tsv` 的分配照那一趟的秒數把各平台的片分得相近。
- **不拆最長的測試**：`core/tests/engine_share.rs` 的 `the_shared_engine_equals_the_engine_built_from_the_files` 在 macOS 約 340 秒，一個測試就佔 `core (share)` 的大半；分片只按測試檔分，不改測試。
- **分片不用新工具**：每一片仍是 `cargo test`，執行檔內的並行方式不變；不用 cargo-nextest、不共用建置產物，每一片各自編譯。
- **`cli` 的整合測試不在 debug 跑**：Linux 沒有 Accelerate，小模型走可攜路徑，`cli` 的整合測試（重播、golden、常談、英文模擬、執行緒、小模型）在 Linux 上比 macOS 久。它們測的是評測工具（不出貨）與引擎在整份資料上的結果，只在 release 跑；引擎本身的 debug 檢查由 `core` 套件在 Linux 跑（含 dev302 重播）。`core/src` 與 `cli/src` 有三個 `debug_assert!`（`lm.rs` 兩個、`tinylm.rs` 一個）。
- **debug 看不到的兩塊**：只在 Apple 平台才編進去的分支（小模型的 Accelerate 呼叫、`learn_store.rs` 的 Apple 平台常數），以及上述兩個在 Linux 直接 `return` 的 f64 golden（在 Linux 的 debug 裡算通過但什麼都沒檢查）。它們在 macOS 的 release 測試照跑；Accelerate 呼叫前的長度檢查是 `assert!`，release 也檢查。
- **`--parallel` 的代價**：一個測試殘留給下一個測試的狀態，在同一個程序內才會被看到；並行時每個方法一個程序，抓不到這種問題，只有序列的 `make test-swift` 抓得到。
- **沒有 Rust 編譯快取**：沒有 `actions/cache` 步驟。編譯只佔各 job 的一小段，其餘是測試本身的執行時間：分片前 macOS 的 `core` job 編譯 105–120 秒、測試 1505–2076 秒（同上六趟）；`core`、`cli` 在 macOS 上沒有第三方相依，編的都是自己的 crate。快取命中時，每次合併幾乎都會改到的自己的 crate 照樣重編，省不到什麼，不值得承擔快取留下錯誤建置的風險。分片之後每一片各編一次，這段編譯時間每片都付。
- **`cli/tests/replay.rs` 同時最多兩個引擎**：每個引擎約 700 MB。以前一次一個，在當時單一的 `core` job 跑 175–209 秒，是最慢的測試檔。在 Mac 上用 3 個測試執行緒（模仿 3 核的 macOS runner）交錯量四次，加總測試程序與它所有子程序的 RSS：一次一個 108.9、108.9 秒，峰值 1166、1066 MiB；同時兩個 66.0、66.7 秒，峰值 1856、1643 MiB（runner 是 7 GiB）。
- **不拆最慢的 Swift 測試**：`VerticalShellTests.testPageKeysOutsideTheVerticalWindowTakeTheOffTablePath` 約 47 秒、照字母排在最後才開始跑，讓 Swift 測試多了約 40 秒的尾巴；`swift` 變成最慢的 job 時才拆。
- **引擎建立的成本**：Swift 測試與一部分 Rust 測試的主要成本是建立完整引擎（本機 release 約 0.85 秒：模型 0.26、預測索引 0.22、詞庫 0.14、常談 0.10、截頂詞庫 0.07、小模型 0.04），這也是輸入法啟動與切換設定時重建引擎的成本；CI 不處理它。
- runner 的快慢差可到將近兩倍，所以比較 CI 時間只下跨 run 都成立的結論。
- 不改 GitHub 的設定（保護規則、runner、secrets）。

## 5. 發版：`release.yml`

### 5.1 觸發與 job

- `push` 一個 `v*` tag：關卡、建置、簽章、發佈。
- `workflow_dispatch`（只能在 `main` 上）：乾跑（版本 `0.0.0`），做關卡、macOS 建置／簽章與驗證、以及 `build-jsign`＋`build-windows` → `sign-windows`（以 `release` Environment 簽章全部 12 支 PE、兩份 MSI 與兩支 `setup.exe`，並以 `signtool verify /all /pa /tw /v`、`check-msi.ps1` 與 `check-setup.ps1` 核對）與 `sign-windows-feed`／`verify-windows-feed`（用正式金鑰簽一份版本為字面值 `0.0.0` 的 `windows-update.txt` 並用用戶端的程式驗過），不簽 macOS 的 feed、不發佈；macOS 兩個簽好的 zip 留成一天的 artifact `signed`，Windows 已簽章安裝檔（x64 與 ARM64）與 `.sha256` 留成一天的 artifact `windows-release`，`0.0.0` 的清單留成一天的 artifact `windows-feed`（不寫 main），給虛擬機與實機驗收。
- 其他事件與 ref 一律拒絕（`gate`、`sign`、`sign-windows`、`sign-windows-feed`、`publish` 各自再檢查一次）。
- 頂層 `permissions: {}`，每個 job 自己寫權限。簽章材料、tap 金鑰、R2 與 AUR 金鑰只存在 `release` Environment 的 secret，不放 repo secret；**恰好 5 個 job** 進入這個 Environment（`sign`、`sign-windows`、`sign-windows-feed`、`sign-linux` 與合併後的 `publish`），且各自只於必要步驟引用互不相交的 secret（`sign-windows` 僅於 3 個簽章步驟引用 `WIN_SIGN_*`、`sign-windows-feed` 只引用 `SPARKLE_PRIVATE_KEY`、`sign-linux` 僅於 S1／S2 引用 `LINUX_GPG_*`、`publish` 採步驟級互不相交密鑰依序使用 `GH_TOKEN`、`HOMEBREW_TAP_DEPLOY_KEY`、`R2_*`、`AUR_SSH_KEY` 且零 `sudo apt-get`）；發佈後線上驗證抽離至無 `environment`、零密鑰的 `verify-live-publish` job。正式 tag（`v*`）下 `signed`、`windows-release`、`windows-feed`、`linux-repo-signed`、`linux-release-assets` 與 `aur-bopomola-bin` 皆保留 7 天，乾跑則保留 1 天。
- `gate`（ubuntu-latest，120 分）：§5.2、§5.3。
- `build`（macos-26，30 分，沒有 secret）：用同一個 `rust-toolchain` 1.99.1（與 `ci.yml` `shell` 相同映像，避開較窄的 `xcode-27` 池）；自己下載與核對七個模型資產（`release.yml` 內的一份，雜湊檔與 `scripts/fetch-models.sh` 相同）；`scripts/build-app.sh`（`SHANJIE_RELEASE_BUILD=1`、正式 bundle ID）與 `scripts/build-installer.sh build`，產物以 tar 傳給 `sign`（tar 保留模式與符號連結，upload-artifact 不保留）。
- `build`（`macos-26`，推 `v*` tag 或 `main` `workflow_dispatch` 且設定 `vars.MACOS_TRUSTED_RUNNER` 時改用該自管暫存 runner，30 分；無 Environment、只讀 token）、`sign`（`macos-15`，推 `v*` tag 或 `main` `workflow_dispatch` 且設定 `vars.MACOS_TRUSTED_RUNNER` 時改用該自管暫存 runner，150 分，不編譯 Swift，只跑簽章、公證、stapler、spctl 與 Sparkle，避開 GitHub macOS 排隊擁塞）、`publish`（`ubuntu-24.04`，`concurrency: publish-release`）：見 `docs/spec/install-and-update.md` 與 `docs/spec/linux.md` §9.1；本份只涵蓋發版說明與 Release 的建立（§5.4–§5.6）。
- Windows 發版建置與簽章：`build-jsign`（ubuntu-latest，20 分，`permissions: {}`，無 secret）自釘死 commit 建置可重現 `jsign` JAR 並核對硬編碼 64 碼 SHA-256 後上傳 `jsign-jar`；`build-windows`（windows-2025，60 分，無 secret、不進 `release` Environment）設定 `SHANJIE_VERSION` 與 `SHANJIE_BUILD_ID: v<版本>-<sha>` 後建置 x64 與 ARM64 的 `binaries`、跑拋棄式未簽章 MSI `check-msi.ps1` 與全部 12 支自建 PE 的簽前閘門（維持 `wintrust.dll` 全域禁用、僅對 `shanjie-settings.exe` 豁免 `winhttp.dll` 與 `wintrust.dll`）後，僅將 `x64/{bin,winui}`、`arm64/{bin,winui}` 與 `staging-sums.sha256` 上傳為 `windows-unsigned-staging`（不上傳 `windows-release`）；`sign-windows`（windows-2025，90 分，進 `release` Environment，單一序列化 `concurrency`）採分步密鑰隔離依序簽 12 支 PE → 建並簽 x64／ARM64 MSI → 離線建並簽內嵌已簽章 MSI 之 x64／ARM64 `setup.exe` → `if: always()` 清除 7 條快取路徑 → 跑 `check-msi.ps1`、解出 PE 與 WinUI／資料檔完整性比對、`check-setup.ps1`、`signtool verify /all /pa /tw /v` 與 Step V1 葉節點程式碼簽章憑證 SHA-256 白名單核對（確保兩支 `setup.exe` 命中 `windows/settings/src/updater.rs` 的 `ALLOWED_SIGNER_CERT_SHA256`），整理恰好 8 檔上傳 `windows-release` 並輸出 `version` 與 `sums-sha256` 交給下游。細節見 `docs/spec/windows-tip.md` §7、§8。
- Windows 的更新清單 `windows-update.txt`：`sign-windows-feed`（`ubuntu-24.04`，20 分，進 `release` Environment，`needs: [build, sign-windows]`，不 checkout、不跑 repo 的程式、不下載任何外部套件）先核對 `windows-release` 恰好 8 檔與 `needs.sign-windows.outputs.sums-sha256`，再以固定順序的四行正文（`format=shanjie-windows-update-v1`、`version`、`sha256_x64`、`sha256_arm64`）透過系統 OpenSSL 3 與匿名記憶體 `memfd` 驗公鑰並加 `ed25519=` 簽章行產生 5 行清單（無密鑰驗證步核對 `wc -l == 5` 並驗 `head -n 4`），`sha256_x64` 與 `sha256_arm64` 分別是同一次發版的已簽章 x64 與 ARM64 `setup.exe` 的雜湊，作為應用程式內簽章更新器 Gate 1 的強制完整性校驗；`verify-windows-feed`（`ubuntu-24.04`，30 分，沒有 secret，`needs: [build, sign-windows, sign-windows-feed]`）同樣核對 `version` 與 `sums-sha256`，再以 `windows/settings`（`--lib`）的 `parse_and_verify_manifest` 與 `PROD_PUBKEY_B64` 同時核對版本、`sha256_x64` 與 `sha256_arm64`，並對 workflow 裡 4 參數 `feed_body` 片段餵惡意值（`windows/settings/check-feed-body.sh`）；`publish`（`needs: [build, sign, sign-windows, sign-windows-feed, verify-windows-feed]`）在建 Release 之前預檢第 3 行 `sha256_x64` 與第 4 行 `sha256_arm64`，在 Release 與 `appcast.xml` 之後再次對照 Release 上兩支 `setup.exe` 的 `.sha256` 並帶 blob `sha=` 把它寫到 main 根目錄（只寫這一個路徑、版本只能往前）。格式、單向的網域分離、乾跑與重放的已接受風險見 `docs/spec/windows-tip.md` §7「清單的發佈端」；共用金鑰的輪換見 `docs/spec/install-and-update.md` §7.6。

### 5.2 關卡：發版說明必須在 repo 裡

- 在 `gate` 的「等 CI」之前執行，缺檔一秒內就失敗。
- 只在 `push` 事件檢查（乾跑不發佈，不檢查）。
- `docs/releases/$GITHUB_REF_NAME.md` 必須存在，且去掉空白後仍有內容（`grep -q '[^[:space:]]'`），否則以錯誤結束，訊息寫出缺哪個檔。
- `gate` 的 checkout 用 sparse 只取 `scripts` 與 `docs/releases`，且不帶任何 secret。

### 5.3 關卡：CI 必須是綠的

- CI 不在 tag 上跑，所以 `gate` 執行 `scripts/check-ci-gate.sh "$GITHUB_SHA"`：被 tag 的那個 commit 在 `main` 上最新一次 `ci.yml` 的 push run 必須已結束且結論是 `success`。它防的是失誤，不是安全邊界（tag 的 commit 自己帶著這支腳本）。
- **等 CI 綠了再推 tag 或開始試跑發版，等的時候不要再合併進 `main`**：之後的合併會取消還沒跑完的 run（§1.1），關卡看到 `cancelled` 就拒絕。已經跑完的 run 不受影響。真的被取消時，先等較新的 run 跑完，再重跑要發版的那個 commit 的 run，綠了之後重跑 Release run。
- 只看整個 run 的結論，不看個別 job 名稱，所以 job 怎麼拆都不影響關卡。
- 參數：`CI_GATE_INTERVAL`（輪詢間隔，預設 30 秒）、`CI_GATE_TIMEOUT`（run 還在跑時最多等 6600 秒）、`CI_GATE_GRACE`（run 還不存在時最多等 300 秒：tag 可能比 CI 先到）；`CI_GATE_GH` 可替換 `gh`（給測試用）。
- 等待上限 6600 秒（110 分）覆蓋 `ci.yml` 最長的路徑（changes 5 分接 windows-msi 90 分，共 95 分；swift 接 changes 也是 95 分；windows 接 rowstats 是 70 分；`core` 各片都是 changes 之後 45 分，§2）並保留 15 分給 runner 排隊緩衝；寬限與等待都從關卡開始時起算，最長等的是兩者較大的那個。`release.yml` 的 gate job 上限 120 分，蓋住等待加輪詢、API 重試與 checkout。CI 在各 job 上限內跑完、排隊不超過 15 分時，合併後馬上推 tag 不會讓關卡先逾時；超過時關卡逾時失敗，照失敗訊息在 CI 綠了之後重跑 Release run。CI 失敗照樣拒絕。
- 失敗的情形：run 的結論不是 `success`；等待逾時；連續三次讀不到 API；commit SHA 不是 40 個十六進位字元（結束碼 2）。失敗訊息附復原做法：`main` 上 CI 綠了之後重跑這個 Release run；tag 打在錯的 commit 要在合併 commit 上重打。
- **appcast 的 commit**：`publish` 會用 `GITHUB_TOKEN` 把 `appcast.xml` 寫回 main，這種 push 不觸發 `ci.yml`。關卡看到某個 commit 相對於它唯一的父 commit 只改了 `appcast.xml`，就改看父 commit 的 run，最多往回走 20 個；有兩個父 commit、或除了 `appcast.xml` 還改了別的檔，都不往回走。
- 測試：`scripts/test-check-ci-gate.sh`（對假 `gh`，無網路）涵蓋 appcast-only 的 commit 用父 commit 的 run 判斷，以及同時改了 `appcast.xml` 與其他檔的 commit 不被略過；`ci.yml` 的 `shell` job 執行它。

### 5.4 發版說明檔

- 每個 GitHub Release 的說明本文是 repo 裡的一個檔：`docs/releases/<tag>.md`，檔名就是 tag（`v0.6.1.md`、資料類 Release 則是 `sj-lm-7-9.7m.md` 這類）。繁體中文、手寫；標題不在檔內（App 版標題由 `release.yml` 給「善解 <版本>」，資料類 Release 建立時另給）。
- 不用 `--generate-notes`；repo 以此檔為準：在網頁上改了說明，要同步回這個檔。
- 推 `v*` tag 之前，說明檔先寫好、經 PR 合併到 `main`；跨版本基準測試與保留集也要先跑完、結果進 `main`（量法見 `docs/spec/evaluation.md`）。
- 說明檔同時是 Sparkle feed 的內嵌發版說明：`sign` 在推 tag 時會透過內嵌於 `release.yml` 的 Python 片段（`# sparkle_notes:begin` 至 `# sparkle_notes:end`，維持 `sign` 不執行 repo 程式的信任邊界）先濾除 GitHub Release 專用的「下載哪一個檔」區塊（從 `**下載哪一個檔**` 或標題至第一個頂層條列或標題之間，含下載表格與 Windows 未簽章 `[!WARNING]` 提示），並拒絕任何殘留的 Markdown 表格或 GitHub 提示框（`> [!NOTE]`／`[!WARNING]` 等）後，才以 markdown 嵌進新的 appcast 項目（Sparkle 2.11.1 的純文字視圖 `SUTextViewReleaseNotesView` 不支援 `NSTextTable`，會吃掉表格字元卻為每個儲存格補換行造成大片空白，亦會原字印出 `[!WARNING]`）。
- 草稿標記：說明檔在 Release 建好之前可以有「〔草稿…〕」一行；建 Release 前要先用 PR 拿掉。資料類 Release 的建立指令前先跑 `! grep -q '〔草稿' docs/releases/<tag>.md`，有標記就停。這一條只寫在 `docs/releases/README.md` 的流程裡，`release.yml` 不檢查。

### 5.5 `publish`：建立 Release 與 Latest

- `publish` 的 checkout 取 `scripts`、`packaging`、`docs/releases`。
- 先核對兩個 macOS zip（輸入法與安裝程式）的 `.sha256`，並於獨立目錄（`$RUNNER_TEMP/windows-release`）驗證 `sign-windows` 的 `WIN_VERSION == VERSION`、恰好 8 個一般非符號連結檔（`bopomola-<版本>-x64.msi`、`bopomola-<版本>-x64-setup.exe`、`bopomola-<版本>-arm64.msi`、`bopomola-<版本>-arm64-setup.exe` 與各自純 ASCII LF-only `.sha256`）、四份 `.sha256` 固定順序串接雜湊等於 `needs.sign-windows.outputs.sums-sha256`、`shasum -a 256 -c` 與零檔名衝突後再複製進暫存區。
- Release 已存在（重跑這個 job）：6 個 macOS／Windows 安裝檔與各自 `.sha256`（12 檔）及全部 21 份 Linux 產物（共 33 檔）都必須已是附件且每個 `.sha256` 與 21 份 Linux 產物雜湊逐一核對一致，否則失敗（cask、R2、AUR 與發版雜湊不得分歧）；通過就不重建，並比對 Release 本文與說明檔，不同時印 `::warning::`，不失敗。
- Release 不存在：`gh release create $GITHUB_REF_NAME <兩個 macOS zip、Windows 的 x64 與 ARM64 各一個 MSI 和一個 setup.exe 與各自 .sha256（12 檔），加上 21 份 Linux 產物（16 份發行版×架構 tarball、3 份 `bopomola-data`、`SHA256SUMS` 與 `.asc`），共 33 檔> --title "善解 $VERSION" --notes-file "$GITHUB_WORKSPACE/docs/releases/$GITHUB_REF_NAME.md" --latest=<true|false>`。建立後依序更新 `appcast.xml`、`windows-update.txt`、Homebrew cask（硬釘選 GitHub Ed25519 主機金鑰＋`StrictHostKeyChecking=yes`）、Cloudflare R2 `pkg.bopomola.dev`（APT／DNF／Arch pacman）與 AUR `bopomola-bin`（若 `release` Environment 未設 `AUR_SSH_KEY` 則印出 `::notice::` 並略過；有設時硬釘選 `aur.archlinux.org` Ed25519 主機金鑰、`refs/heads/master`、數值 SemVer 單調保護、禁 `--force`），最後由獨立零密鑰 `verify-live-publish` 驗證線上簽章與 Cloudflare `DYNAMIC|BYPASS` 快取標頭。
- **Latest**：只有版本號最大的 `v*` Release 標成 Latest。取 `gh release list --limit 200` 的 tag 加上本次的 tag，只留 `v` 後面接數字的 tag（`^v[0-9]`；排除其他非版本號的 `v` 開頭資料類 tag，`sort -V` 會把它們排在版本號之後），`sort -V | tail -n 1`，等於本次 tag 才 `--latest=true`，否則 `--latest=false`；替舊版本線補發的修正版不搶 Latest。tag 是單純的 `X.Y.Z`，沒有預發版。清單用單純賦值取得，讓列舉失敗時 `errexit` 讓步驟失敗（放在管線的命令替換裡不會，tag 就會被預設標成 Latest）。
- 版本字串必須符合 `^[0-9]+\.[0-9]+\.[0-9]+$`，否則 `build` 失敗；乾跑的版本是 `0.0.0`。

### 5.6 資料類 Release

- 模型與資料的 Release（`sj-…`，以及舊代號 `model-v…`、`classes-v…`、`tinylm-v…`）手動建立，說明檔同樣先進 `main`；一律 `--latest=false`，讓 Releases 頁的 Latest 永遠是輸入法的最新版。
- 上傳的是雜湊檔記的那個路徑（`data/lm/<檔名>`，附件名就是檔名）。上傳前用進版控的雜湊檔核對，上傳後重新下載、用同一個雜湊檔再核對一次，兩次都看結束碼。
  - 指令：`shasum -a 256 -c data/<檔名>.sha256`；`gh release create <tag> data/lm/<檔名> --notes-file docs/releases/<tag>.md --latest=false`；`gh release download <tag> -p <檔名> -D <暫存>/data/lm` 後在暫存資料夾裡再核對。
  - 換掉現有檔時，雜湊檔在切換的 PR 才改，建 Release 當下 repo 的雜湊檔與 `data/lm/` 都還是舊的：改在暫存資料夾放新檔，上傳前後都用說明檔裡寫的雜湊核對（`echo "<雜湊>  data/lm/<檔名>" | shasum -a 256 -c`）。
  - 第一次加的新檔沒有人讀，雜湊檔可以和說明檔一起先進 `main`。
- 常談（`sj-cl-…`）有三個附件：`colloquial.sjlm`、`colloquial-attribution.tsv`（雜湊檔 `data/colloquial-attribution.tsv.sha256`）與 NOTICE（`docs/releases/<tag>.NOTICE.txt`，列來源的授權；CC BY-SA 4.0 的檔案要附署名）；下載時用兩個 `-p`。建立指令寫在該 Release 的說明檔。
- 換模型的發版也要改 `data/models.tsv` 那一列（雜湊與對外名稱）；關於頁的模型列表跟著它走，建置與 `scripts/check-app.sh` 會核對雜湊。

## 6. 驗證

- 關卡腳本：`scripts/test-check-ci-gate.sh`（CI 的 `shell` job 跑）。
- Sparkle 內嵌發版說明過濾與 appcast 驗證：`scripts/test-sparkle-notes.sh`（CI 的 `changes` job 跑，每個 PR 與 `main` push 皆執行，含只改 `docs/releases/v*.md` 的發版 PR；抽出 `release.yml` 裡 `# sparkle_notes:begin` 至 `# sparkle_notes:end` 逐一驗證 repo 內所有 `docs/releases/v[0-9]*.md` 以及表格／提示框／邊界惡意輸入皆 fail-closed，並抽出 `# appcast_check:begin` 至 `# appcast_check:end` 驗證單一 `<channel>` 直接子節點 `<sparkle:bundleIdentifier>` 的正反案例）。
- 說明檔關卡：`release.yml` 的 shell 片段沒有單獨的測試；改它時抽出來在本機跑四種情況：檔案不存在（結束碼非 0、訊息含檔名）、只有空白（非 0）、有內容（0）、`workflow_dispatch`（0，不檢查）。
- `rg -- '--generate-notes' .github` 不得有輸出。
- 重複寫在很多地方的事實：`tools/check_doc_facts.py`（CI 的 `changes` job 在每個 PR 與 `main` push 都跑；它自己的測試 `tools/test_check_doc_facts.py` 在 `python` job 與 `make test-python`）。每件事只有一個來源，其他地方都和它比：
  - 目前的版本：`site/index.html` 的 `softwareVersion`，比對首頁、使用說明、五分鐘上手、隱私、授權、怎麼選字、試打頁，以及 `site/engine.js`、`site/home.js` 的提示。正確率那幾處比的是 `site/how.html` 正確率表的版本。
  - 首頁內文的成績：回報錯字的句數比 `site/data/bench.json` 第一版、上一版與最新一版，每百字選字次數與保留集口語比 `site/data/kpi.json` 最新一版，保留集新聞比 `site/how.html` 的保留集表。首頁各版本的圖與表自己讀 `/data/bench.json`，不另抄；排行榜、對決與矩陣表的跨輸入法成績寫在 `site/proof.js` 的 `IME`，逐格比 `/benchmark` 圖上的標示。
  - 記憶體：`site/how.html` 的四張實測表與「記憶體組成」表，比對 `README.md`、`README.en.md`、首頁、基準測試頁、`docs/windows/install.md`，以及 `site/how.html` 內文重複的數字、組成圖的文字與 `site/data.css` 的寬度。首頁程式 `site/proof.js` 只在 `MEMORY` 寫一次記憶體（三個平台、兩種設定、每一趟），頁面上其他數字由它算出來；工具逐格比這一份。試打頁的 WASM 用量以 `site/try.html` 為準，比對 `site/home.js`。「約 N MiB」是表中各趟的平均四捨五入。連續打 5,700 句的表另外核對：每格句數和百分比要相符，標題版本的 `phys_footprint` 峰值比對 `README.md` 與 `README.en.md`。首頁程式的 `PKV`、`PK`、`PKM` 也比對這張表（版本、不給前文與給前文的句數、兩個峰值），19 類的句數加起來要等於 `PK` 的真實 4 類、生成 15 類與總數。
  - 平台：`packaging/linux/distros.json` 與 `scripts/build-app.sh` 的 `LSMinimumSystemVersion`，比對 README（含徽章）、首頁、安裝頁、試打頁與 `docs/spec/linux.md`。
  - `site/updates.html`：行動版與寬螢幕的目錄項目相同、順序相同，而且每個版本條目都在裡面。
  - 找不到登記過的句子就失敗（改寫句子時一起改工具裡的樣式）；README、`docs/windows/install.md` 與網站的頁面、程式裡多出沒登記的目前版本或 MiB／MB 數字也失敗（新增的地方要登記）。「v1.3.2 起」「在 v1.3.2」「v1.3.1 → v1.3.2」這類歷史敘述與安裝檔大小不算。
  - 不看的：更新紀錄、路線圖、論文與 Project Key 頁（整頁都是歷史），以及 `docs/spec/linux.md` 以外的規格。
  - 可以留著舊版號或目前版號、不必跟著更新的：歷史寫法（「v1.3.2 起」）、評測頁量的版本（`MEASURED`）、錄影與示範標的版本（`RECORDED`，逐句列出）；安裝檔、下載與紀錄檔的大小不算記憶體數字。
  - 測試跑在固定的樣本 `tools/test_check_doc_facts.txt`（工具會看的那些句子，不跟著文件更新）：只改文件的 PR 不跑 `python` job，測試若靠現行文件，會在合併之後才紅。改工具的樣式時，樣本裡的句子一起改。
- 首頁字型：`site/assets/fonts/shanjie-home-*.woff` 是只含首頁用字的子集。黑體兩個字重都收整頁的用字（按鈕按下去會變粗），宋體只收用到它的標題、短文與導言。改了 `site/index.html` 或 `site/proof.js` 的文字就跑 `python3 tools/build_home_fonts.py --check`；缺字時補進 `tools/home-fonts.json`（新的標題與導言也要補進宋體，`--check` 只看黑體）重建，並把 `site/proof.css` 與 `site/index.html` 裡字型網址的 `?v=` 加一（字型檔快取一年）。缺的字會退回系統字型，不會變成空格。
- 推 tag 後核對：Release 本文等於說明檔、Latest 標在對的版本；`main` 的 `appcast.xml` 有這一版的項目；`main` 的 `windows-update.txt` 用用戶端的程式驗過、版本是這一版（步驟見 `docs/releases/README.md` 與 `docs/spec/install-and-update.md`）。
- 檔案內容不上命令列：Linux 的單一參數（與單一環境變數）上限是 128 KiB，`gh api -f content="$(base64 < 檔案)"` 會在檔案超過 96 KiB 的那次發版以 `Argument list too long` 失敗。`tools/test_check_workflow_argv.py`（CI 的 `python` job 與 `make test-python` 都跑）分兩半：
  - `tools/check_workflow_argv.py` 解析 `.github/workflows/` 每一個 `run:` 區塊（也可以單獨執行），從讀檔的地方（`cat`、`base64`、`$(< 檔案)`、`git show`、`curl`、行內 Python 的 `read()` 等）經變數、陣列、管線與函式追到外部程式的參數、環境變數與 `$GITHUB_ENV`，追得到就失敗，解析不了的區塊也算失敗。內容要走 stdin 或檔名：`--input -`、`--input 檔案`、`-F key=@檔案`、`--data @檔案`、`--rawfile`。雜湊、`wc`、`cut`、`sed -n 2p`、`jq -r .欄位` 這類短輸出不算。確定長不大的實例列進 `ALLOWED`（workflow、job、步驟名稱與理由），步驟改好後還留著那一列也會失敗。不追的（步驟呼叫的腳本、`${{ }}`、`$GITHUB_OUTPUT`、`eval` 等）列在檔頭；反過來，`$(cat VERSION)` 這種短檔也會報，改用 `head -n 1` 讀一行。
  - 抽出 `release.yml` 的「Publish the appcast to main」「Publish windows-update.txt to main」「Create the GitHub release」（新建與重跑兩條路），用超過 128 KiB 的檔案對假 `gh` 實際執行，核對送出的內容逐位元組相同。步驟用到的每個外部程式前面都有一層檢查參數長度的替身，所以在沒有單一參數上限的 macOS 上結果相同。
- `feed_body` 片段：`windows/settings/check-feed-body.sh .github/workflows/release.yml` 可在本機跑（`verify-windows-feed` 每次發版與乾跑都跑）。
- 改動 `ci.yml` 的 job 分工時：每一步都還在某個 job 裡、結束碼 0；每個跑 cargo 的 job 的 log 印出 `rustc 1.99.1`；`grep -rn 'core-debug'` 沒有結果；§2 的 job 表與 `ci.yml` 一致；`scripts/test-ci-shard.sh` 通過。
- 拆分或合併 job 前後，每個平台執行的測試集合必須相同（每個測試恰好一次、狀態相同）：用 `scripts/ci-testset.py` 比。
  - 做法：拆前與拆後各取該平台每個跑 `cargo test` 的 job 的 log（`gh run view --job <id> --log`），`scripts/ci-testset.py <log…>` 印出排序後的清單，兩份 `diff` 沒有輸出。清單每行是「套件/目標、測試名、`ok` 或 `ignored`」，每個測試執行檔另有一行 filtered out 數（`--skip` 濾掉的；Windows 的總數因此也要相同）；通過、略過、filtered out 的總數印在 stderr。
  - 測試執行檔是 cargo 的 `Running …` 行與 `Doc-tests <crate>` 段落，結果是 libtest 的 `running N tests` 到 `test result:` 那一段；兩者在 log 裡會交錯，所以照出現順序配對。測試自己再執行一次測試執行檔時（Windows 的 `shanjie-host`、`shanjie-tip`），子程序的那一段夾在裡面，只算一次。
  - 套件：那一步實際執行的 cargo 指令只有一個 `-p` 時就是它（步驟的 `Run cargo …` 行，或 `set -x` 印出的 `+ cargo …` 行）；沒有 `-p` 或有好幾個時照 cargo 的輸出順序判定（`unittests src/lib.rs` 開新套件；`src/main.rs`、`src/bin/*.rs` 只在執行檔名等於某個沒有 lib 的套件名時開新套件；哪些套件沒有 lib 由 `cargo metadata --no-deps` 決定）。所以 `core` 與 `cli` 同名的 `colloquial`、`reading_decode` 分開列。
  - 配對數不等、數量和 `test result:` 行對不上、有 `FAILED`、或同一個執行檔在給的 log 裡跑了兩次時，結束碼 1 並印出原因。`scripts/ci-testset.py --self-test` 用合成的 log 驗這些情形。
  - `swift` job 的 xUnit testcase 數照舊另外比，不得少於改動前。
  - 刻意把測試從一個平台搬到另一個時（例如五個 Windows crate 的 release 測試從 macOS 的 `core (share)` 搬到 Linux 的 `debug`，2026-12），兩邊的差異必須恰好是搬走的那些測試；同一個套件在同一個平台用 debug 與 release 各跑一次時（`debug` 的 `shanjie-win-proto`），`ci-testset.py` 的鍵不含 profile，會報 `ran twice`，那兩行是唯一允許的錯誤，release 那一段另外單獨比。

## 7. 本機關卡

所有指令都在 repo 根目錄執行，需要 `data/lm/` 的七個模型檔與兩個署名檔，雜湊以 `data/*.sha256` 為準（下載見 `docs/spec/models.md` §11）。各 script 的檢查內容見 `docs/spec/install-and-update.md` §10.2、§10.3。

| 指令 | 內容 |
|---|---|
| `make test` | `test-rust`、`test-python`、`test-swift` 三個目標依序跑；`make test-golden` 只跑 golden 比對。改動跑哪一塊：改 Rust 跑 `test-rust`，改任何 Python（含 `reference/proto/`、`tools/`）跑 `test-python`，改 Swift 跑 `test-swift`，跨語言就都跑 |
| `make test-rust` | `cargo test --release --locked` |
| `make test-python` | Python 單元測試（工具與評測，清單在 `Makefile`，逐檔列出、不自動搜尋，新增的測試檔要加進這份清單才會跑；需要 python3、numpy、YAML 解析器（PyYAML 或系統內建的 `ruby`，供 `tools/test_sign_windows_workflow.py`、`tools/test_check_workflow_argv.py` 檢查 workflow）、`gpg`／`gpgv`（Linux 另需 `sqv`，供 `tools/test_linux_release_workflow.py` 檢查 OpenPGP 簽章與金鑰策略）、真的模型與 cargo 建出來的評測 CLI）；詞包建置工具的兩個真 CLI 測試（`test_build_acg_pack`、`test_build_quote_pack`）需要環境變數 `SHANJIE_MOEDICT`（教育部辭典 JSON）與 `SHANJIE_HETERO`（破音字表），沒設時印 `NOTE: SHANJIE_MOEDICT and SHANJIE_HETERO are not both set …` 並跳過那兩個測試，所以「跳過」不等於「通過」 |
| `make test-swift` | 先編評測 CLI（測試的資源資料夾用它建 `lexicon-core.sjlx`、`predidx-core.sjpi`、`packs-default.sjpk` 與 `load-derived.sjld`），再跑 `macos/` 的 `swift test`（真核心＋真模型的殼測試、`log stream` 日誌測試、自測嚴格度） |
| `make test-swift-timing` | 同一套 Swift 測試加上 `-Xswiftc -DSHANJIE_TIMING -Xswiftc -DSHANJIE_RELEASE_BUILD`（計時建置，加上出貨的簽章規則，`docs/spec/semantic-rerank.md` §8.6；`TimingTests` 只在這個旗標下編譯） |
| `make selftest-bundled` | 用 release 設定、拋棄式 ID 組出 `build/selftest/善解（開發版）.app`（沙盒、沒有移轉清單），從 bundle 自己的 `Resources/` 跑 `--selftest`（含用 `Resources/packs` 打一個詞包詞） |
| `scripts/test-install-ime.sh` | 在暫存 HOME 用只會 `exit 1` 的假 app 跑 `install-ime.sh` 的檔案處理（`SHANJIE_INSTALL_FILES_ONLY=1`，不結束行程、不註冊）；`lsregister`、`pkill`、`pgrep` 換成只記錄呼叫的替身，每個情況都斷言沒被呼叫 |
| `make bundle` ＋ `scripts/check-app.sh` | 不帶參數時組出開發版 `build/善解（開發版）.app`；`make bundle BUNDLE_ID=com.nyanako.inputmethod.shanjie` 組出正式版 `build/善解輸入法.app`（多一份 `container-migration.plist`）。兩者都用 ad-hoc 簽章，輸入法本體帶 App 沙盒的四個 entitlements，`Contents/Helpers` 各帶 `善解更新.app` 與沒有 entitlements 的 `善解輸入法`。要檢查的 ID 由 `EXPECTED_BUNDLE_ID` 給（沒給時是正式 ID）；`SKIP_RUN=1` 只做 check 2、3、不執行 bundle；`CI` 以外遇到正式 ID 時 check 6 拒絕執行 |
| `scripts/check-entitlements.sh <app>` | entitlements 經 `plutil` 正規化後必須整份等於四個鍵：`app-sandbox`、`network.client`、`files.user-selected.read-only`、mach-register `[<ID>_Connection]`（也要等於 `InputMethodConnectionName`）；`Contents/Helpers/善解設定.app` 的必須整份等於 `app-sandbox`、`inherit` 兩個鍵。`check-app.sh` check 3 呼叫它；`release.yml` 的 `verify()` 有同一套比對的副本。只讀，不執行 bundle |
| `scripts/test-sandbox-mutations.sh [app]` | 正式 ID 組建的 44 份複本各改一處，各自要讓 `check-entitlements.sh` 或 `check-app.sh`（`SKIP_RUN=1`）照預期失敗或通過；複本放在暫存目錄，從不執行 |
| `scripts/test-sandbox-migration.sh`（只在 CI） | 沒有清單的組建不搬資料、正式 ID 的組建把學習資料與偏好設定搬進 container、只搬一次。`CI` 不是 `true`、self-hosted runner 不是一次性的虛擬機、`HOME` 不是帳號的家目錄、或資料已經存在時拒絕，什麼都不寫、不啟動。**不要在自己的機器上跑**：成功時學習資料就在正式版的 container 裡了 |
| `scripts/test-render-cask.sh` | `render-cask.sh`：正常參數只改 cask 範本的 `version`、`sha256` 兩行；參數格式不對、範本缺行或重複、範本不存在時一律 exit 1 且沒有輸出；用 Homebrew 的載入器確認 cask 的 `postflight_steps` 剛好有一個 `match: :full` 的 `terminate_process`，再用 `pgrep -f` 比對替身行程 |
| Homebrew cask 樣式 | 指令照 `ci.yml` 的「Homebrew cask」步驟：用佔位值產生 cask，放在某個 `Casks/` 資料夾下跑 `brew style`（`brew` 只在路徑含 `Casks/` 時套用 cask 規則） |
| `make installer` ＋ `scripts/check-installer.sh` | 只接受正式 ID 的組建。把 `build/善解輸入法.app` 壓成 `build/bopomola-<版本>-macos.zip`，組出 `build/安裝善解輸入法.app`，檢查結構、bundle ID、內附 zip 與 `install-ime.sh` 逐位元組相同、`Resources/` 沒有展開的 .app、App 圖示、沒有 entitlements、hardened runtime。安裝程式只檢查、不啟動 |
| C 標頭冒煙測試、寬鬆比對一致性 | 指令照 `ci.yml` 的「C header smoke test」與「Lenient comparison parity」步驟 |
| 詞包切換的量測程式 | `core/examples/pack_switch_bench.rs`（模式 `typing`、`build`、`memory`、`phases`，用法在檔頭）；`make test-rust` 的 `cargo test` 會順便編它；CI 只編不跑，由 `core (share)`（release）與 `debug`（debug）的 `cargo build … --examples` 編（§3.1、§3.2）。建詞庫改寫的計時是 `core/src/tests.rs` 的 `#[ignore]` 測試 `timing_variant_order_one_pass`（`cargo test --release --locked -p core --lib tests::timing_variant_order_one_pass -- --ignored --nocapture --exact`）。都在閒置窗跑 |

- 正式 ID 的組建（`make bundle BUNDLE_ID=com.nyanako.inputmethod.shanjie`）在本機永遠只建置、不執行；它的執行只在 CI（`scripts/test-sandbox-migration.sh` 與 `check-app.sh` check 6）。
- 更新實機測試用的測試版：`SHANJIE_UPDATE_TEST_FEED=<網址> SHANJIE_UPDATE_TEST_KEY=<測試公鑰> scripts/build-app.sh`，檢查時 `scripts/check-app.sh` 也要帶同樣兩個變數，不帶的話測試版會被擋下。測試 feed 要簽章，並宣告測試版自己的 bundle ID（`docs/spec/install-and-update.md` §2.2），否則每次檢查都是「檢查失敗」。本機建置的 Info.plist `ShanjieUpdateBuild` 是 `local`（更新服務不啟動）；`release.yml` 的建置帶 `SHANJIE_RELEASE_BUILD=1` 寫成 `release`，要在本機檢查這種建置就讓 `check-app.sh` 也帶 `SHANJIE_RELEASE_BUILD=1`。
- `make build` 只建置（debug），不跑測試。SwiftPM 不一定把 `target/release/libcore.a` 與 `core/include/shanjie.h` 當成相依，所以 Makefile 在建置前先檢查：靜態庫比執行檔新就刪掉執行檔重新連結；標頭比執行檔新就刪掉模組快取和匯入它的 target 產物。換工具鏈時這個檢查是保險；標頭內容變動的情況沒有在不改 `core/` 的前提下實測過。

### 7.1 bundled selftest 的 bundle ID

`make selftest-bundled` 只有 bundle ID 一個參數，一律是沒有移轉清單的拋棄式 ID：本機預設 `com.nyanako.inputmethod.shanjie.selftest`，CI 每次用 `…selftest-$GITHUB_RUN_ID`，並檢查那個 ID 的 container 執行前不存在、執行後存在（沙盒有套上）。正式 ID 的 selftest 只在 CI 跑：正式 ID 的沙盒組建第一次執行，會把真正的學習資料與偏好設定搬進它的 container，本機的 ad-hoc 組建不能先建立那個 container。自測本身不寫任何檔案或偏好設定，也不呼叫 TIS；第一次在沙盒裡執行時，系統會建立那個 ID 的 container。

### 7.2 `build/` 的 bundle

- `build/` 底下的 app **一律不啟動、不註冊**（不跑 `shanjie install`、不呼叫 TIS）。輸入法實際用的是 `~/Library/Input Methods/` 裡的那一份；真正的安裝只由使用者執行 `scripts/install-ime.sh`；自動化與 CI 只透過 `scripts/test-install-ime.sh`（暫存 HOME、假 app）執行它。
- 本機組建裝成「善解（開發版）」：`make bundle` 之後 `scripts/install-ime.sh "build/善解（開發版）.app"`，裝到 `~/Library/Input Methods/善解（開發版）.app`，第一次要在「系統設定 → 鍵盤 → 輸入方式」加入一次。它的 bundle ID、輸入模式、偏好設定與 container 都和正式版分開，學習資料也分開，不碰已裝好的正式版。
- `scripts/build-app.sh` 會在輸出目錄放 `.metadata_never_index`，讓 Spotlight 與 LaunchServices 不收錄本機建置，系統就不會用 bundle ID 找到並啟動 `build/` 裡的那一份。
- 清除：`make clean-bundle`（對 `build/` 與 `build/selftest/` 裡的 `善解輸入法.app`、`善解（開發版）.app` 與改名前的 `shanjie.app` 都執行 `lsregister -u`，再刪除）。之後以下指令都不應該列出任何東西。`build/` 有 `.metadata_never_index` 又從不登記，`mdfind` 與 `lsregister -dump` 本來就看不到那裡的 bundle，所以第一個 `find` 才是真正會抓到殘留的檢查：

  ```sh
  find build -name '*.app'
  mdfind -name 善解輸入法.app | grep -F "$PWD/build"; mdfind -name '善解（開發版）.app' | grep -F "$PWD/build"; mdfind -name shanjie.app | grep -F "$PWD/build"
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -dump | grep -E 'build/(selftest/)?(善解輸入法|善解（開發版）|shanjie)\.app'
  ```

## 8. 在 CI 上量延遲：`latency-gate.yml`

換會意的模型檔，或 PR 改到按鍵路徑、重排的速度時，用這個 workflow 在 macOS runner 上量。兩臂在同一台 runner 上交錯跑（舊、新、舊、新），兩邊看到的機器狀態相同。量什麼、怎麼判寫在 `scripts/ci/latency_gate.py` 的檔頭。

### 8.1 觸發與輸入

只有 `workflow_dispatch`（手動）；不在 push 或 PR 上自動跑。兩組量測各自可選，給哪一組的輸入就量哪一組，可以兩組都給：

- **(A) 換模型**（job `model`）：同一個 commit 建出的同一份執行檔，那個 commit 自己的會意模型（舊）對候選模型檔（新）。
- **(B) 換程式**（job `trees`）：base commit 對 head commit，各用自己的模型。

| 輸入 | 意思 | 格式 |
|---|---|---|
| `a_tree` | (A) 用哪個 commit 建執行檔；舊模型是它的 `data/tinylm.sjtl.sha256` 記的那一個 | 40 位小寫十六進位 |
| `a_release_id` | (A) 放候選模型檔的 Release 的數字 id。草稿 Release 沒有 tag，所以一律用 id；已發佈的 Release 也用 id | 數字 |
| `a_asset` | (A) 候選模型檔在那個 Release 裡的資產名 | 英數字與 `.`、`_`、`-`，不含 `/` |
| `a_sha256` | (A) 候選模型檔的 SHA-256；下載後核對，量測前再核對一次 | 64 位小寫十六進位 |
| `b_base`、`b_head` | (B) 兩個 commit | 各 40 位小寫十六進位，不能相同 |
| `rounds` | 每組量幾輪，每輪兩臂各跑一次；預設 2 | 2～9 |

- commit 要給完整的 SHA（不收分支名、tag、短 SHA），而且是這個 repo 裡拿得到的 commit。
- Release 的 id：`gh api repos/<擁有者>/<repo>/releases --jq '.[] | [.id, .draft, .tag_name, .name] | @tsv'`（草稿只有能寫入 repo 的帳號列得出來）。
- 第一個 job `inputs`（Linux）先跑 `latency_gate.py --self-test` 與 `--check-inputs`：格式不合、一組只給一部分、兩組都沒給、base 與 head 相同，都在這裡失敗，macOS 的 job 不會開始，不下載、不建置。沒給的那一組整個 job 略過，不 checkout、不下載、不建置它的樹。

```sh
# 只量 (B)：一個改到按鍵路徑的 PR
gh workflow run latency-gate.yml --ref main -f b_base=<base 的完整 SHA> -f b_head=<head 的完整 SHA>

# 只量 (A)：換會意模型，候選檔在草稿 Release 裡
gh workflow run latency-gate.yml --ref main -f a_tree=<完整 SHA> -f a_release_id=<Release id> \
  -f a_asset=<資產名> -f a_sha256=<候選檔的 SHA-256>

# 兩組都量，各 3 輪
gh workflow run latency-gate.yml --ref main -f a_tree=<完整 SHA> -f a_release_id=<Release id> \
  -f a_asset=<資產名> -f a_sha256=<候選檔的 SHA-256> -f b_base=<完整 SHA> -f b_head=<完整 SHA> -f rounds=3
```

- `--ref` 決定用哪個分支的 workflow 與 `scripts/ci/`（量測程式、長前文列檔的來源列），和被量的 commit 無關。
- 等結果：`gh run list --workflow latency-gate.yml` 取 run id，輪詢 `gh run view <id> --json status,conclusion,jobs`。

### 8.2 量什麼、關卡

| 組 | 項目 | 關卡 |
|---|---|---|
| A | 長前文重排：每列前文 64 個漢字（`scripts/ci/longctx_rows.py` 由進版控的公開列拼出，3,000 列）、最多 8 個候選，讀 CLI 的 `tinylm: rerank … p95` | 每輪新模型 p95 < 300 ms |
| A | `timing_composition_cap_128_syllables`（`docs/spec/keys-and-composition.md` §5.4）的結束碼 | 每輪新模型結束碼 0；**只在同一輪舊模型也是 0 時才判**（§8.4） |
| A | dev302 的尖峰 RSS、載入模型前後的 RSS、短前文的重排 p95、128 音節測試印出的各個 p95 | 只報 |
| B | `shanjie-replay` 在打字測驗與錯字回報的每鍵 p95（`--key-times` 的 `k` 行，最近名次法） | 每個集合每一輪：head − base ≤ 1 ms 且 head < 16 ms |
| B | `shanjie-eval` 在 dev302、`shanjie-replay` 在兩個集合的尖峰 RSS | 只報 |

- (A) 的每次 CLI 執行都核對摘要行的設定標記帶著那個模型的 `+tl:`、`+pair:` 雜湊與該有的 `+sep:`，stderr 有重排那一行；對不上就當成那一次沒有照預期跑。
- (B) 兩棵樹各用自己的旗標與模型，設定標記不預設；每一臂出現過的標記列在結果開頭的 `(B) summary tags`，判讀時先看兩邊是不是預期的設定。

### 8.3 讀結果

- 每個 job 的 summary 有一張表（項目、舊／base、新／head、差、關卡、PASS／FAIL／`-`），最後是 `ITEM A: PASS|FAIL`、`ITEM B: PASS|FAIL`；`-` 是只報的列。
- job 的結束碼就是 `latency_gate.py` 的結束碼：0＝關卡全過；1＝有關卡不過（新模型或 head 的某次執行失敗、逾時也算）；2＝舊模型或 base 的執行失敗，或前置核對不符，沒有結論（summary 只有 `No verdict` 一行，原因在 log）。
- artifact `latency-gate-a`、`latency-gate-b`：`result.txt`（同一張表）、`raw.tsv`（每次執行的每個值與前後的 1 分鐘負載）、每次執行的 stdout、stderr 與每鍵時間。內容只有數字與公開列的摘要行，不含模型檔。
- CI 過就算過；CI 不過時在閒置的 Mac 上照同樣的交錯量法再量一次，以 Mac 的結果為準。

### 8.4 runner 的限制

- runner 是共用硬體的虛擬機（量到的是 Apple M1 虛擬機、3 核），比出貨目標的 Mac 慢，各次執行之間的快慢也有差。所以 (B) 的關卡以同場交錯的差值為主。
- **128 音節測試在 runner 上判不了**：這個測試斷言的是絕對門檻（每鍵 p95 < 16 ms）。在 runner 上新舊模型的結束碼都是 101，連語意校正關的每鍵 p95 也量到 25～31 ms。舊模型自己都不過的那一輪，結束碼分不出新舊模型的差別，所以那一輪這一項不當關卡：表上的關卡欄寫 `NOT JUDGED`、判定欄是 `-`，結果最後多一行 `ITEM A, 128-syllable test: NOT JUDGED in round …`。看到這一行，這一項就要在閒置的 Mac 上跑 `docs/spec/keys-and-composition.md` §5.4 的指令（新模型放在 `data/lm/tinylm.sjtl`）才算量過；`ITEM A: PASS` 不包含它。
- 新模型的那一次沒有印出數字或逾時，不論舊模型結果如何，(A) 都算不過。
- 每個 macOS job 上限 120 分鐘、量測步驟 60 分鐘；輪數越多越久。兩組同時佔 2 個 macOS runner（帳號的名額見 §2）。
- (A) 的模型由觸發的那個分支的 `scripts/fetch-models.sh` 下載、複製進 `a_tree`，再用 `a_tree` 自己的 `data/*.sha256` 核對；`a_tree` 記的是另一組模型時在這一步失敗，改從 `fetch-models.sh` 記著那一組模型的分支觸發（`--ref`）。(B) 的兩棵樹各跑自己的 `fetch-models.sh`，所以只量得了模型都已發佈的 commit。

### 8.5 權限

- 預設 `contents: read`。只有 job `model` 是 `contents: write`：草稿 Release 只有能寫入內容的 token 才讀得到。
- 在 `model` 裡拿到 token 的只有兩步（下載現行模型、下載候選檔），兩步都只執行觸發分支自己的程式；被量的 commit 的程式（`cargo build`、測試執行檔、量測）在沒有 token 的步驟裡跑。所有 checkout 都 `persist-credentials: false`，所有 action 用 commit SHA 釘住。
- 輸入只經環境變數進到腳本，不直接寫進腳本文字；資產名在 `inputs` job 驗過字元集之後才用在查詢裡。

### 8.6 驗證

- `python3 scripts/ci/latency_gate.py --self-test`（`make test-python` 與 workflow 的 `inputs` job 都跑）：各個解析器、輸入檢查（合格的三種組合；長度不對、大寫、分支名、結尾換行、資產名含 `/`、空白或引號、一組只給一部分、base 等於 head、輪數超出範圍、兩組都沒給，各自被拒）、判定（新舊都不過 128 音節測試時不判並附註；舊的過而新的不過時 FAIL；長前文 p95 到 300 ms 時 FAIL；每鍵差超過 1 ms 時 FAIL；只給一組時表上只有那一組的列）。
- 改 workflow 後跑 `actionlint -shellcheck="" .github/workflows/ci.yml`（不得有訊息；預設帶 `shellcheck` 時有 3 條既有 `info` 提示）與 `actionlint .github/workflows/latency-gate.yml`（不認得 `xcode-27` 標籤，其餘不得有訊息）。

## 9. 每個 PR 的逐鍵延遲報告：`latency-report.yml`

改到 `core/`、`cli/`、`data/`、`Cargo.toml`、`Cargo.lock`、`scripts/ci/latency_pairs.py` 或這個 workflow 的 PR 自動跑，不占 macOS runner。它**只報告、不擋合併**：變慢時結束碼仍是 0；紅燈的意思是量不成。改到會意模型檔或要決定放不放行時，照舊用 §8 的 `latency-gate.yml`。

### 9.1 量什麼

- 兩棵樹：base 是 PR head 與目標分支的 merge-base，head 是 PR 自己的 commit（不是 GitHub 的合併 commit）。各自下載自己的 `scripts/fetch-models.sh` 記的模型、各自編譯。
- 讀檔路徑和出貨時相同：每棵樹用自己的 `shanjie-eval` 建 `lexicon-core.sjlx`、`predidx-core.sjpi`、`bigram.sjli`，重播時帶上；每次執行都核對五個來源是 `mmap`，不是就算量不成。有 `core/src/packimg.rs` 的樹另外建 `packs-default.sjpk` 並核對第六個來源；沒有的那一臂照它自己的做法從 TSV 建詞包層。有 `core/src/load_derived.rs` 的樹再建 `load-derived.sjld`，並核對讀音表與加分表的來源都是 `file`。
- 四格：`eval/dev/user-typing.txt`、`eval/dev/user-reported.txt` 各跑預測列關與開（`--pred`）。兩臂用同一份列（head 樹的）。
- 每格每臂 5 輪，兩臂交錯、順序每輪對調，一次只跑一個行程。每一鍵取該臂 5 輪裡最小的一次，再逐鍵比較兩臂。兩臂鍵數不同的列排除並列出來，標題也寫出排除幾列。
- 重播帶 `--rerank final`：重排不算在按鍵時間裡，每鍵都重排會占掉大部分的執行時間。

### 9.2 讀結果

- job 的 summary 有一張表：每格的鍵數、兩臂的 p50、p95、p99、最大值、p99 比值，以及「慢鍵」數（head 比 base 多 1 ms 以上、而且到 2 倍的鍵）；下面列出最慢的 10 鍵的列號與鍵序，不印句子。
- 任一格的 p99 比值或慢鍵數超過門檻時，標題是 `SLOWER`，並發一則警告。門檻是 `scripts/ci/latency_pairs.py` 的 `P99_RATIO` 與 `SLOW_KEYS`，由同一個 commit 對自己跑 8 次定出：p99 比值門檻是 1 加上「比值偏離 1 的最大值」的 2 倍，至少 1.15；慢鍵門檻是最大慢鍵數的 2 倍加 1。8 次裡 p99 比值最多偏離 4.7%、慢鍵都是 0，所以是 1.15 與 1。
- 結束碼 2：建置或執行失敗、逾時、來源不是 `mmap`、列數不同，或某一格沒有任何鍵能配對。summary 沒有表，原因在 log 的錯誤那一行。
- artifact `latency-report`：表、`result.json` 與每次執行的輸出和每鍵時間，只有數字與公開列的摘要行。

### 9.3 限制

- runner 是共用硬體的 x86-64 Linux 虛擬機，絕對值不代表任何使用者的機器，只看兩臂的比較。
- 不含會意重排、載入時間、英文混打與詞包。
- 每鍵取最小值，所以看不到偶發的慢，也看不到檔案第一次讀進來的慢。

### 9.4 權限與驗證

- `contents: read`；不用 `pull_request_target`，不用 repo secret。唯讀的 token 只給下載模型那一步；那一步會執行 PR 自己的 `scripts/fetch-models.sh`，編譯與量測的步驟都沒有 token。
- `python3 scripts/ci/latency_pairs.py --self-test`（`make test-python` 與 workflow 的第一步都跑）：解析、配對、鍵數不同的列、慢鍵的兩個條件、門檻、來源核對、失敗與逾時都算量不成。
