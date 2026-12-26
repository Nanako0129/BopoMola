# 隱私

這份寫的是現在的行為。

輸入法看得到使用者按的每一個鍵與游標前的文字，所以這份把「什麼會被記、什麼會被送出去、什麼絕對不會」逐項寫成可以測的規則。學習檔的內容與演算法見 `docs/spec/learning.md`；前文如何影響選字見 `docs/spec/decoder.md`；沙盒、簽章與更新的機制見 `docs/spec/install-and-update.md`；C ABI 的回傳碼見 `docs/spec/c-abi.md`。

## 1. 範圍與總則

- 輸入法程序（`善解輸入法.app/Contents/MacOS/shanjie`）會碰到的使用者資料只有：組字與候選、游標前的文字、前景 App 的 bundle ID、學習檔、自訂詞檔、偏好設定。
- 目前的程式裡沒有任何雲端功能、帳號、遙測，也不讀剪貼簿、不發 Apple events、不建 XPC 連線、不用鑰匙圈。核心（Rust）沒有網路程式碼。
- 輸入法只啟動一個子程序：使用者開「善解設定…」時的設定程式 `善解設定.app`（`docs/spec/macos-shell.md` §9）。它繼承輸入法的沙盒（§2），只經兩條 pipe 和輸入法交換資料，不寫檔、不寫日誌；剪貼簿只在使用者於試打框或自訂詞的搜尋框自己拷貝、剪下、貼上時使用，診斷紀錄的複製一律由輸入法寫入（§11）。它收到的使用者資料是設定的快照：偏好設定的值、各 App 設定裡的 bundle ID、模型清單，診斷紀錄的全文（只在診斷預覽開著時傳送，§11），以及自訂詞的清單（只在它開著時傳送，§6.2）。視窗關上，設定程式就結束，這些資料也跟著它的記憶體消失。
- 唯一的對外連線是更新探測（§8）。
- 殼不需要任何權限，會讀兩個系統層級的數值：距離上一次滑鼠按下的時間（判斷 Shift 是不是單按，`Shell.mouseAgo`），以及修飾鍵事件的累計數（診斷紀錄 §11，只在記憶體裡和輸入法收到的數量比成「全部、部分、沒有」三個值）。兩者都不含按了哪個鍵、打了什麼字。
- 診斷紀錄（§11）存在輸入法程序的記憶體裡；預覽開著時，全文另有一份在設定程式的記憶體裡供顯示。只有使用者按「複製診斷紀錄…」、看過全文、按「複製」時，輸入法才把它寫進剪貼簿。
- 組字、候選、前文、送出的文字、路徑、bundle ID 不進任何日誌、錯誤訊息、當機報告（§3、§4）。診斷紀錄（§11）不是日誌：它在記憶體裡記 bundle ID，只經使用者的複製離開程序。
- 出貨的 App 沒有逐鍵的計時紀錄：量測預測列用的那一份只編進計時建置與測試，那裡也預設關、安全輸入期間一行都不寫（`docs/spec/macos-shell.md` §14.4）。
- 寫到磁碟的使用者內容只有學習檔（§6）、自訂詞檔（§6.2）、使用者匯入的雙拼方案檔（§6.1）與偏好設定（§7）；都只在使用者本機，不上傳。
- 輸入法在 App 沙盒裡執行，entitlements 只有四個鍵（§2）。對外不說「輸入內容無法外流」，因為沙盒擋不住把輸入內容送出去；對外的說法是：輸入法在 App 沙盒裡執行；更新由另一個不在沙盒裡、只會更新已安裝那一份善解的小程式完成。

## 2. 程序的權限

- 正式版輸入法的 entitlements 恰好四個鍵，建置與簽章時都逐鍵比對（`scripts/check-entitlements.sh`，以及 `release.yml` 的 `verify()`）：
  - `com.apple.security.app-sandbox = true`；
  - `com.apple.security.network.client = true`（只為了更新探測）；
  - `com.apple.security.files.user-selected.read-only = true`（只讀：「匯入自訂方案…」開啟面板選到的那一個檔；不給寫入、不存 security-scoped bookmark，授權在程序結束時失效）；
  - `com.apple.security.temporary-exception.mach-register.global-name = [<bundle ID>_Connection]`，必須逐字等於 Info.plist 的 `InputMethodConnectionName`，由 `BUNDLE_ID` 產生，不寫死。
- 設定程式 `善解設定.app` 的 entitlements 恰好兩個鍵，同樣逐鍵比對：`com.apple.security.app-sandbox = true` 與 `com.apple.security.inherit = true`。它因此繼承輸入法程序的沙盒與上面四項權限，自己不另外加任何權限。
- Sparkle 的程式碼位置與 `善解更新.app` 沒有 entitlements；安裝程式（`com.nyanako.shanjie.installer`）沒有 entitlements。
- 輸入法程序寫入的檔案只有學習資料夾 `~/Library/Application Support/shanjie`、雙拼方案資料夾 `~/Library/Application Support/shanjie-schemes`（兩者在沙盒版實際都在 container 裡）與 `UserDefaults.standard` 的偏好設定。container 外只讀使用者在開啟面板選的那一個檔（§6.1），從不寫。沒有其他快取、暫存檔或日誌檔。
- 讀取：模型、詞庫與詞包都來自 bundle 的 `Resources`；全部隨附二進位資產（主詞庫預編譯檔 `lexicon-core.sjlx`、會意模型 `tinylm.sjtl`、通語 `bigram.sjlm`、索引 `bigram.sjli`、常談 `colloquial.sjlm`、辨類 `classes.sjc`、承接 `kn.sjkn`、三元表 `trigram*.sjt3` 與預測索引主詞庫部分 `predidx-core.sjpi`）在記憶體優先（預設）時皆僅於載入期，以及換詞包、換排列建表時，建立暫時唯讀映射（`TempMapped`，位於內層作用域、保證早於 `File` 釋放）完成驗證，驗證後立即解除映射（0 個持久 `mmap` VMA）並保留同一已開 `File` handle 改由 `BlockFile` 讀取——其中 `tinylm.sjtl` 以直接定位 I/O 繞過 `BlockCache` 串流進可回收匿名 `WeightScratchSlot`（模式 A 已退役 Apple 33 塊逐矩陣 Mach 可清除記憶體 slab，`docs/spec/semantic-rerank.md` §2.4），其餘資產經行程內共用 4 KiB 固定容量 `BlockCache` 隨需讀取；速度優先時這些資產都改為持久唯讀映射、不經 `BlockCache`（`docs/spec/c-abi.md` §5.6）；系統標點表來自 `/System/Library/PrivateFrameworks/CoreChineseEngine.framework`，不寫任何檔。
- 沙盒版第一次啟動時，系統把舊版（沒有沙盒）的學習資料夾與偏好設定搬進 container；移轉清單 `container-migration.plist`（`Move = [${ApplicationSupport}/shanjie]`）只放在正式 bundle ID 的組建，開發版與拋棄式組建不帶，所以不會搬走真正的學習資料。偏好設定不在清單裡，系統自己搬。
- 本機組建預設用開發版 bundle ID（`com.nyanako.inputmethod.shanjie.dev`），不碰正式 ID 的資料；`scripts/check-app.sh` 在 `CI` 未設定時拒絕執行正式 ID 的組建。

## 3. 日誌

- **白名單**：輸入法的 Swift 程式只能用 `os.Logger`，訊息只能是靜態字串與 C ABI 回傳碼。不得內插任何其他值（keyCode、字元、游標位置、數量、路徑、bundle ID、組字、候選、送出內容都不行）；不得用 `.public`，也不得用 hash 遮罩；不得用 `print`、`NSLog`、`debugPrint`、`dump`。
- 日誌的 `Logger` 只有幾個：外殼 `Log.shell`（category `shell`）、設定程式的啟動器（`SettingsLauncher.swift`，category `settings`，只有 `docs/spec/macos-shell.md` §6.1 列的兩行固定訊息）、更新（`Updater.swift`，category `update`）、安裝程式、`善解更新`。設定程式本身不寫日誌。
- 例外兩處：
  - `善解更新` 的 `exitQuietly` 以 `.public` 記一個 `StaticString`（編譯期字面值，不可能帶使用者內容）；
  - Sparkle 自己的日誌（`SULog`）用 `%{public}` 並寫到磁碟，內容是路徑、網址與錯誤，沒有輸入內容；這不是善解的程式碼，無法改。
- 學習檔讀寫模組（`core/src/learn_store.rs`）不記日誌：路徑與紀錄只以資料的形式離開那個模組。
- 當機報告：`fatalError`、`precondition` 不得內插任何值；禁用 `try!`；裝著輸入文字的型別不得是 `Error`，也不得實作 `CustomStringConvertible`／`CustomDebugStringConvertible`。

## 4. 核心的錯誤與 panic

- C ABI 的每個匯出函式都包 `catch_unwind`，並安裝靜音的 panic hook（`core/src/ffi.rs` 的 `guard`、`quiet_panics`）；panic 變成回傳碼 4（`SHANJIE_ERR_INTERNAL`），不印 payload。
- `panic = "abort"` 時建置失敗（`compile_error!`）：靜音機制依賴 unwind。
- 核心的所有 `Err` 與 panic 訊息只帶錯誤種類與長度，不含輸入的讀音、文字或路徑。
- `unsafe` 只在這幾處：C ABI（`ffi.rs`）；唯讀檔映射與匿名緩衝原語（`mmap.rs`：(a) `open_regular_file` 於 Windows 呼叫 `GetFileType`（沿用既有開檔旗標、不加 `O_NOFOLLOW` 以維持開發測試符號連結）；(b) 非 `Send`/非 `Sync`/不可封存的暫時映射 `TempMapped::from_open_file`、`TempMapped::from_block_file`（供啟動／建表一次性掃描在已驗證 `BlockFile` 的同一個開啟 fd 上建立暫時唯讀檢視，置於內層詞法作用域以確保任何路徑皆早於 `File` 解除映射，檢視存活期間同受不得原地改寫或截斷檔案之前提約束；`BlockFile` 是速度優先的映射底層時不另映射，檢視借用那份 `Mapped` 並持有它的 `Arc`，`Drop` 不解除映射）、`TempMapped::deref`（`slice::from_raw_parts`，切片生命期嚴格綁定 `TempMapped` 本身）與其 `Drop`，Unix 用 `mmap`/`munmap`、Windows 用 `CreateFileMappingW`/`MapViewOfFile`/立即 `CloseHandle`/`UnmapViewOfFile`，供全部隨附二進位資產——主詞庫 `lexicon-core.sjlx`（第 2 版起含數字表）、英文混打自動表 `english-auto.sjea`、會意 `tinylm.sjtl`、通語／常談 `.sjlm`、索引 `bigram.sjli`、辨類 `classes.sjc`、承接 `kn.sjkn`、三元表 `trigram*.sjt3` 與 `predidx-core.sjpi`——於載入期驗證後即徹底解除映射並轉為 `BlockFile`（記憶體優先時 0 持久 `mmap` VMA；速度優先時這些資產都改走 (c) 的 `Mapped`）——`core/src/block_cache.rs` 含 **0 處 `unsafe`**，僅用標準函式庫同步定位 I/O `FileExt::read_at`/`seek_read`；(c) 消耗型型別狀態 `StagedMapped` 與封存後的持久 `Mapped`（記憶體優先時出貨資產無持久 `mmap` VMA；速度優先時用在上列全部隨附二進位資產，見本條「載入模式是速度優先」那一句）：Unix 的 `mmap`/`munmap` 與 Linux `madvise(MADV_DONTNEED = 4)`，Windows 的 `CreateFileMappingW`/`MapViewOfFile`/`UnmapViewOfFile` 與 RAII `OwnedSection::drop` 的 `CloseHandle`，以及 `StagedMapped::seal()` 透過 `ManuallyDrop` 執行的先映射新視圖再解除舊視圖；(d) Unix 專屬（`#[cfg(unix)]`）獨佔匿名可寫緩衝 `AnonBuf<T: Zeroable>`：`mmap(MAP_PRIVATE | MAP_ANON)`（對齊 ≤ 4096、非 ZST、`byte_len <= isize::MAX`、核心按需填零）、`as_slice`/`as_mut_slice`（`slice::from_raw_parts`/`from_raw_parts_mut` 嚴格綁定 `&self`/`&mut self`）、`Drop` 呼叫 `munmap`，以及所有權語意等同 `Box<[T]>` 的 `#[cfg(unix)] unsafe impl Send/Sync`（非 Unix／Windows 為純安全 `Box<[T]>`／`Vec<T>`），供 `TinyLm::Scratch`、`TinyLm::WeightScratchSlot`（`AnonBuf<u8>` 與 Apple `AnonBuf<f32>`）、`BlockCache` 分片緩衝、`PagedF64`/`PagedU32`，以及載入時建讀音表的暫時清單 `reading::MultiRows`（只放隨附詞庫的文字，建完就放掉）使用；(e) macOS 單元測試輔助 `mmap::test_util::macos_rusage_info_v4`（`#[cfg(all(test, target_os = "macos"))]`，對 8 位元組對齊之 512 位元組 `[u64; 64]` 緩衝呼叫 `proc_pid_rusage(RUSAGE_INFO_V4)` 供 `macos_resident_bytes`／`macos_phys_footprint_bytes` 共用讀取））以及上述各載入器與 `mmap::tests` 單元測試呼叫 `TempMapped::from_open_file`／`StagedBytes::open_staged`／`StagedBytes::open_staged_mode`／`StagedMapped::open_bounded`（`tinylm.rs`、`lexbin.rs`、`english_auto.rs`、`trigram.rs`、`lm.rs`、`lmidx.rs`、`predidx.rs`、`mmap::tests`；驗證期間與檢視存活期間檔案不得原地改寫或截斷）的呼叫點；數字表從 `lexicon-core.sjlx` 的 `BlockFile` 隨需讀，不另開映射、不加 `unsafe`（`docs/spec/lexicon-binary.md` §4.4）；會意在 Apple 平台的 33 塊逐矩陣 Mach 可清除記憶體（`PurgeableSlab`）記憶體優先時不用（模式 A 統一定位串流，`docs/spec/semantic-rerank.md` §2.4）；速度優先時出貨程式會用（見本條「載入模式是速度優先」那一句）：`tinylm.rs` 的 `purgeable` 模組（`#[cfg(target_vendor = "apple")]`，Apple 的 `cargo test` 另以它做 SME panel 位元測試）呼叫 `<mach/vm_map.h>` 的 `vm_allocate`／`vm_deallocate`／`vm_purgable_control` 與讀 `mach_task_self_`／`vm_page_size`；學習檔的 `fcntl`（`F_BARRIERFSYNC`／`F_FULLFSYNC`）與 `geteuid`（`learn_store.rs`）；自訂詞檔的四處（`user_store.rs`）：Unix 的 `geteuid`（檔案是不是目前帳號的）、Windows 的 `GetFileType`（開到的是不是磁碟上的檔案）、`FlushFileBuffers`（新檔同步到磁碟）與 `SetFilePointerEx`（同步失敗時回到檔頭讀回比對）；取本地日期的 `time`／`localtime_r`、Windows 的 `GetLocalTime`（`learn.rs`）；會意在 Apple 平台（macOS；iOS 在 CI 只檢查編譯，測試只在本機模擬器跑）走 Accelerate 的 `cblas_sgemm`、`vvtanhf`／`vvexpf`（`tinylm.rs`），以及 `tinylm.rs` 的 Apple `pthread_sigmask` FFI（`with_signals_blocked`，以 `SIG_BLOCK`／`SIG_SETMASK` 包住最底層的 SME／Accelerate `cblas_sgemm`／vForce 呼叫）與 `BLASGetThreading`／`BLASSetThreading` FFI（`tinylm.rs`，`<vecLib/thread_api.h>`，逐執行緒將 `cblas_sgemm` 設為單執行緒並於離開時還原；這兩個函式是 macOS 15／iOS 18 才有的，以 `dlsym(RTLD_DEFAULT, …)` 在執行時查找、不強連結，所以不拉高 core 的載入下限，查不到就略過切換）；會意在具 ARM SME／SME2 的 macOS aarch64（`tinylm_sme.rs`）：`global_asm!` logits 核心進入點（`_shanjie_sme_rdsvl`、`_shanjie_sme_q8_m1`、`_shanjie_sme_q8_small_m`、`_shanjie_sme_panel_fmopa`，透過 `gemm_q8_direct_stream` 吃 `PANEL_COLS` 對齊的 `q_buf` 切片）、`sysctlbyname` CPU 功能探針，以及速度優先的 SME logits 與測試共用的 `slab_as_bytes`：綁定 `PinGuard` 生命期、以 `slice::from_raw_parts` 建立的具名唯讀位元組視圖；會意在 aarch64（Windows 除外）的向量化矩陣乘法（`tinylm.rs` 的 `neon`）：`#[target_feature(enable = "neon")]` 的核心函式只編進目標指令集含 NEON 的建置，`unsafe` 只用在分派處的那一個呼叫，和兩個以 `[f32; 4]` 為參數的載入、儲存函式（`vld1q_f32`／`vst1q_f32`）；會意在 x86-64 的向量化矩陣乘法（`tinylm.rs`）：`#[target_feature(enable = "avx2")]`／`"avx512f"` 的核心函式只在 `is_x86_feature_detected!` 成立後呼叫，`unsafe` 只用在那個呼叫點和切片區塊上的未對齊載入與儲存（`_mm256_loadu_ps`／`_mm256_storeu_ps`、`_mm512_loadu_ps`／`_mm512_storeu_ps`），長度前提和 Accelerate 一樣在進入前用 `assert!`（release 也檢查）；載入檢查的 SHA-256 壓縮函式（`sha256_hw.rs`，三份結果相同：純量、aarch64 的 SHA2 指令、x86-64 的 SHA 指令）：x86-64 的 Windows 與 Linux 在 `is_x86_feature_detected!` 的 `sha`、`ssse3`、`sse4.1` 都成立時、aarch64 的 Linux 在 `is_aarch64_feature_detected!("sha2")` 成立時、macOS 的 aarch64 由編譯期條件（`sha2` 是目標的基線）用硬體那一份，其餘（含 iOS 與 aarch64 的 Windows，CI 在這兩處只編譯、不跑測試）用純量；`unsafe` 只用在每個平台分派處的那一個呼叫，和以 `&[u32; 4]`、`&mut [u32; 4]`、`&[u8; 16]` 為參數的載入、儲存函式（`vld1q_u32`／`vst1q_u32`／`vld1q_u8`、`_mm_loadu_si128`／`_mm_storeu_si128`，x86 的指標只做 `.cast()` 轉型），長度由型別保證；會意的列切分常駐池（`tinylm.rs` 的 `rowpool`，`docs/spec/semantic-rerank.md` §2.4）：一次乘法把 3 個工作放進共用佇列時，把它們借來的切片參考的生命週期延長成 `'static`（一處 `transmute`）；呼叫端在 3 個工作都結束之前不返回、也不 unwind，各段的 `c` 由 `split_at_mut` 切出、互不重疊，不變條件寫在那一處的 SAFETY 註解；`Send` 來自欄位型別，沒有 `unsafe impl`；跨平台記憶體回收（`SEC-3B-06`、`SEC-3B-07`、`SEC-3B-09`）：Windows 常駐程序（`windows/host/src/{engine,server}.rs`）的 `CreateMemoryResourceNotification(LowMemoryResourceNotification)`（以 RAII `OwnedHandle` 封裝，失敗回退 30 秒休眠）、`WaitForSingleObject`、`SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, SETPROCESSWORKINGSETSIZEEX_FLAGS(0))`（僅在 `SHARED` 鎖外且僅於啟動完成、低記憶體／閒置回收或實際置換舊引擎後呼叫）與 `shanjie_engine_trim_memory`；Linux 引擎（`linux/engine/src/{main,ibus}.rs` 與共用 `windows/host/src/engine.rs`，僅限 `#[cfg(all(target_os = "linux", target_env = "gnu"))]`）於單執行緒啟動期（`fork` 與建立工作執行緒之前）呼叫 `libc::mallopt(libc::M_ARENA_MAX, 2)`，以及於啟動載入完成、閒置回收與實際置換舊引擎後呼叫 `libc::malloc_trim(0)`。 載入模式是速度優先（`docs/spec/c-abi.md` §5.6）時另用到 main 已出貨過的三組，沒有新增 `unsafe` 型別：`mmap.rs` 的 `StagedMapped::open_bounded`（呼叫點在 `lexbin.rs`、`english_auto.rs`、`trigram.rs` 的 `StagedBytes::open_staged_mode`（通語、索引、辨類、承接、連文表與常談都經它）與 `predidx.rs` 的 `open_mode`）、`seal()` 與 `Mapped`（`deref`、`Drop`、`unsafe impl Send/Sync`；Windows 上另保留驗過的 `File`），`tinylm.rs` 的 `PurgeableSlab`（`vm_allocate`、`vm_purgable_control`、`vm_deallocate`），與 `tinylm_sme.rs` 的 SME 核心（原始指標前先查長度）。映射與 slab 只放唯讀的隨附模型權重，不放激發值、logits 或任何使用者衍生資料。
- 學習紀錄在送出之後的處理（`engine.rs` 中送出後學習的區塊）自己有 `catch_unwind`：學習失敗不影響已經送出的文字。

## 5. 隱私閘門（privacyGate）與前文

### 5.1 閘門

- 下列任一情形，學習停止、不讀前文：
  - 安全輸入開著（`IsSecureEventInputEnabled()`；密碼欄、終端機的 Secure Keyboard Entry）；
  - 前景 App 在學習拒絕清單內（密碼管理器：`com.1password.1password`、`com.agilebits.onepassword7`、`com.bitwarden.desktop`、`org.keepassxc.keepassxc`、`com.apple.Passwords`、`com.apple.keychainaccess`）；
  - 讀不到 bundle ID（空值也算）。判斷不了就擋。
- 拒絕清單只在殼裡查表，不傳給核心、不記日誌、不存檔；使用者的「這個 App 用聊天設定」選擇不影響它。清單裡的 bundle ID 是依公開資料整理，沒有逐一在本機核對。
- 閘門在每次可能學習的核心呼叫之前取樣，並且每次都傳給核心（重建後的引擎預設是停用）。安全輸入每次都現查；按鍵用的 bundle ID 是這次啟用或換擁有者時讀到的，讀不到就不記住、每個按鍵再讀。例外：同一次啟用裡已經讀到過之後，client 才答不出來或改報別的 App，按鍵仍照讀到過的那個 App 判斷，直到開選單、點選候選等現讀的時機發現不同（`docs/spec/macos-shell.md` §2.2）。選單在閘門生效時顯示一列不可點的「學習已暫停（安全輸入）」或「學習已暫停（此 App）」，固定字串，不含 App 名稱。
- 英數直通（Command、Control、Caps Lock 組合鍵與英文輸入）不暫存也不學，所以密碼與 `sudo` 不進任何狀態。帶 Option 的組合鍵也直通，例外是中文模式下 Option 或 Option+Shift 加主鍵區的鍵（`docs/spec/keys-and-composition.md` 規則 1o）：那個鍵的全形字元像標點一樣進組字區，Enter 才送出；它是標點單位，不學。英數模式下這些鍵出的是不帶 Option 的字元，組字區空時由殼直接送給 App，不經核心、不暫存。
- 終端機類 App 的學習照常開（使用者常在終端機打中文）；學習只收「注音模式下在候選窗改選、從預測列選取、或圈選加入的中文詞」與逐字改選處附近的連續漢字。

### 5.2 前文（游標前的文字）

- 殼在組字開始時讀一次，只在記憶體：不寫檔、不寫偏好、不記日誌、不經 C ABI 回傳。
- 不讀的情形：閘門生效；沒有插入點；組字區有 marked text（marked range 長度為 0 或 `NSNotFound` 才算沒有）。
- 一般 App：向 App 要最多 256 個 UTF-16 單位，回傳的字串更長時只取最後 256 個並視為被截過；被截過時先去掉開頭可能被切斷的第一個 grapheme；從最後一個換行（Swift `Character.isNewline`）或 NUL 之後開始（NUL 當換行，不刪除）；留最後 64 個 grapheme，標點、空白、英文、emoji 都保留（同一行、跨標點）。
- 終端機類 App（`com.apple.Terminal`、`com.googlecode.iterm2`、`dev.warp.Warp-Stable`、`net.kovidgoyal.kitty`、`com.github.wez.wezterm`、`org.alacritty`、`co.zeit.hyper`、`com.mitchellh.ghostty`、`com.stablyai.orca`）只傳結尾 ≤ 2 個漢字，因為終端機的一行裡有指令與輸出。內建終端機面板的編輯器與編輯區是同一個 bundle ID，不在清單內（已知限制）。核對過 Info.plist 的 `CFBundleIdentifier` 的有 `com.apple.Terminal`、`com.googlecode.iterm2` 與 `com.stablyai.orca`，其餘依公開資料整理。
- 核心只留用得到的長度：`self.left` 是結尾 ≤ 2 個漢字；`left_full` 是載入的會意模型宣告的前文長度 L 個字元，或（模型沒宣告 L 時）結尾 2–32 個 ASCII 字母的英文詞加一個空白，否則空。`left_full` 不經 C ABI 回傳、不寫學習檔、不跨程序、不給任何網路功能；會意工作只帶最後 L 個字元。
- 前文重現項（`docs/spec/decoder.md` §4.6）另外多保存一個集合：前文最後 64 個字元裡兩個都是漢字的相鄰字元對（至多 63 個）。它不是原文，但從它可以拼回前文裡大部分的漢字片段，所以照原文的等級對待；英數與標點的字元對不收，密碼、網址、指令這類內容不進集合。它是引擎自己的欄位，只在記憶體；每次設前文都從新的前文重建；不經 C ABI 回傳（沒有讀出內容的函式，只有個數給測試用）、不進 `ShanjieOutput`、不寫學習檔、不寫 log、不跨程序、不給任何網路功能，也不在引擎之間共用的結構裡。字對集合本身不進重排工作；工作帶每條候選的加分與重排索引（`docs/spec/semantic-rerank.md` §3.1.1），是建工作時從它算出來的數字。和集合一起多記一個數：前文截到 64 之後的純量值個數（0–64，決定候選池的加重要不要生效），和集合同時重建、同時清除，同樣沒有讀出它的函式。學習照舊：使用者接受的字可能被學習記下，鍵仍只有 ≤ 2 個漢字。
- 送出、Esc、重置、換成另一種鍵盤排列（`shanjie_engine_set_layout`）、會重設引擎的回傳碼 4（例外見 `docs/spec/c-abi.md` §4.3）、自動送出、規則 22 的直通都清掉前文（`left`、`left_full` 與漢字對集合一起清），例外：微軟注音鍵位的組字超過 31 個單位時，先自動送出前面一段，組字區還開著，送出的字接在前文後面留著，組字結束才清；換會意模型只清 `left_full`。組字區一空（例如 Backspace 刪到空、只有未完成符號時按 Esc）就當場清掉前文；例外是殼剛為下一個鍵設好的前文，以及空組字區上開著候選窗時，後者在下一鍵進來時清。所以不重讀前文的組字開始（Ctrl+\ 等在空組字區開始組字的鍵）不會用到舊前文。接受的殘留：已排進佇列的重排工作複本活到那次執行結束；Rust `String`、`HashSet` 與 Swift 字串釋放時不清零；工作複本裡的加分與重排索引釋放時也不清零；預測列工作（`PredJob`）裡各起點的前文 `before` 與學習權重複本 `weights`（`docs/spec/prediction.md` §3.3 第 8 步）活到工作釋放，釋放時不清零；會意模型 `TinyLm` 內部的兩份可重用推論緩衝區（重排用的 `scratch` 與預測列用的 `pred_scratch`，各是一個 `ScratchSlot`，都由 `trim_memory()` 回收；`docs/spec/semantic-rerank.md` §2.4）存放由先前前文與候選在隨附模型權重下算出的中間 `f32` 激發值、K／V 與 logits（雖非原文與 token ID，但在數學上由其推導；`pred_scratch` 另外保留預測列上一次呼叫的前綴快取：最多 `ctx`（64）個前綴 token ID（即起點前文 `key_for_pred` 的字，`f32::from_bits` 存放）與它的 K／V、殘差（`PredCache`，只配給 `pred_scratch`），供下一鍵比對重用，照原文等級對待，與其他緩衝區同樣在 `AnonBuf` 裡，由 `trim_memory()` 回收或隨 `TinyLm` 釋放時 `munmap`；引擎清前文時（送出、Esc、重置、換成另一種鍵盤排列、會重設引擎的回傳碼 4、自動送出、規則 22 的直通，`clear_left`）與前文被設為空時（`set_left_context("")`，例如密碼欄）一併忘掉（`TinyLm::forget_pred_prefix`：世代 `pred_epoch` 加一，不再重用，每個寫過的 token 格，以及上次忘掉之後寫過的 K／V 與殘差列，都立刻填 0；重排與預測列計算用的工作緩衝區不在此列，留到被覆寫或回收；預測列工作正占著時由它的借用在歸還前忘掉、解鎖後再檢查一次，panic 展開時也一樣；規劃在舊世代的預測列工作不打分、不把舊前文寫回快取）；引擎釋放時（`Engine` 的 `Drop`）也一樣忘掉，所以留在別的引擎或 `ShanjieShared` 手上的同一個模型不帶著它的前文；快取釋放前（`PredCache` 的 `Drop`：`trim_memory()`、歸還時回收、模型釋放、panic 展開）先把每個寫過的 token 格，以及上次忘掉之後寫過的 K／V 與殘差列填 0；不經 C ABI、日誌或檔案外流；含敏感情境無左文中文組字重排，與基準版未歸零的 32.5 MiB `Malloc Large (empty)` 屬同一本機行程記憶體邊界），各緩衝區保留至歷史高水位長度，後續呼叫只覆寫當次 `[0..need]`（走 `ll_batch` 時不觸碰 `kv`），超過 `need` 的尾段與未再覆寫的 `kv` 保留先前值直到被等長或更長的呼叫覆寫或隨 `TinyLm` 釋放，且不經 C ABI、日誌或檔案外流，每次使用前必完整覆寫（前綴快取例外：只在 token 逐一相同的開頭列重用，其值與重算逐位元相同），絕不影響後續輸出。行程內共用的 4 KiB `BlockCache`（`core/src/block_cache.rs`，`pub(crate)` 模組私有）與會意權重串流槽 `WeightScratchSlot`（`core/src/tinylm.rs`，由 `trim_memory()` 回收）僅存放靜態唯讀隨附模型與索引檔案位元組（`BlockCache` 硬上限 ≤ 8.00 MiB 桌面／≤ 4.00 MiB iOS；Route A logits 的 `c_chunk` 是函式自己持有的 `Vec<f32>`（元素在堆積上），於 `mul_logits` 返回前釋放（釋放不清零），絕不留存於 `WeightScratchSlot`），絕不存放任何使用者輸入文字、前文、激發值、logits、選字記憶或自訂方案。
- 組字結束後，引擎丟掉這段組字的文字，包括注音、選過的字、英文、數字與解碼的中間結果。例外是選字記憶與自訂詞（§6）、剛刪除還沒寫回檔案的詞，以及還在跑的背景工作，它們用完就釋放。實作細節與已知的少量殘留寫在 `Engine::drop_leftovers` 的註解。
- 組字開著就走開：距最後一次按鍵 60 秒（Windows 與 Linux 每 30 秒檢查一次，所以最晚 90 秒）時呼叫一次 `shanjie_engine_trim_memory`，忘掉會意模型替預測列的下一鍵留著的前文前綴（只有預測列由會意排序時才有，預設關），並放掉推論用的工作緩衝區。組字本身、它的前文與解碼快取都留到組字結束，因為下一鍵還要用：清掉前文的話，回來接著打會得到不同的字；清掉解碼快取的話，下一鍵要全部重算。
- Windows 與 Linux 的常駐程序：在工作列或設定程式改設定時，核心可能因此送出組字的前段，而當時沒有按鍵在等回應。這段文字留在常駐程序的記憶體（`Shared::held_commit`），跟著下一次回應交給 App，或在換到別的輸入框、連線關閉、換引擎時丟掉；丟掉或交出後填 0。

## 6. 學習檔

- 位置 `~/Library/Application Support/shanjie/learning.tsv`（路徑由 `FileManager` 算出）；核心建立資料夾，權限 0700 並檢查擁有者，不符時改正為 0700。
- 檔案：權限 0600；開啟用 `O_NOFOLLOW`；寫入用固定名稱的暫存檔 `learning.tsv.tmp`（先 unlink，`create_new`、`O_NOFOLLOW`、0600），寫完 `F_BARRIERFSYNC`（失敗改 `F_FULLFSYNC`）再 rename；附加寫入只對既有的、屬於自己的一般檔，沒有 group/other 權限位元、只有一個連結、至少有檔頭、上限 16 MB 之下。
- 載入：`O_NOFOLLOW|O_NONBLOCK`，fstat 必須是一般檔，上限 16 MB；檔頭錯或超過上限，改名為 `learning.tsv.corrupt`（0600，只留一份）。
- 內容只有：前文鍵（≤ 2 個漢字，或句首的 `^>` 加下一個音節的讀音，或新詞的 `#`，或空字串表示全域）、讀音、詞、權重、日期。寫不回原樣的紀錄（欄位含 tab、換行、控制字元，讀音含空音節，鍵、權重、日期不合法）不寫，載入時逐行略過。
- 什麼會被學：
  - 只有在候選窗改選、從預測列選取、或圈選加入自訂詞（`docs/spec/keys-and-composition.md` §4.1.7，目前 Windows 與 Linux 打得開），才學；沒有這些的送出不新增任何字，只更新既有新詞的權重與日期。
  - 逐字改選學到的新詞，是送出文字裡含改選字的一段 2–4 個連續漢字（遇標點、非漢字、功能字切開，其中最多 3 字沒被改選），所以每次逐字改選，檔案裡最多出現改選處附近連續 6 個漢字（改選的那一段 ≤ 4 字，加前面 ≤ 2 字的前文鍵）。
  - 學習檔不含沒被改選、沒從預測列選過、也沒圈選加入過的內容；不含前文的原文（`left_full` 與漢字對集合不落地）。
- **清除**：選單「清除選字記憶…」先跳 `NSAlert`（不在選單裡二次確認，也不阻塞輸入法）。確認後刪除記憶、尚未寫入的學習，以及 `learning.tsv`、`learning.tsv.tmp`、`learning.tsv.corrupt`、`learning.tsv.prev` 四個檔；資料夾與不備份旗標保留。刪除失敗時顯示「清除選字記憶失敗」，不假裝成功。提示窗文字說明：清除只刪本機檔案，已進 Time Machine 備份或本機快照的副本不受影響。沒有成功開過學習檔（沒有 store）時清除回報失敗。
- **上一代**：一次有很多紀錄衰減到該丟時（很久沒用，或系統日期往前跳），丟掉前的學習檔留成 `learning.tsv.prev`（`docs/spec/learning.md` §10.3），內容和學習檔同類，權限相同，只留一份。所以選過的詞可能在衰減之後還留在這份檔裡，到清除、或被下一代換掉為止；忘記一個詞時也從這份拿掉。輸入法不拿它來選字。
- **備份**：預設會被 Time Machine 備份；選單「不要備份選字記憶與自訂詞」在資料夾上設 `isExcludedFromBackup`（設在資料夾，不設在檔案，因為清除會刪檔）；失敗時旗標與勾選不變。
- 學習檔無法開啟或核心回報寫入失敗時，選單多一列不可點的「選字記憶無法存檔」。
- 加密：靠 FileVault，不另加密。

### 6.1 雙拼方案檔

- 來源：設定視窗「一般 → 鍵盤」在排列選雙拼時的「匯入自訂方案…」，由使用者在系統的開啟面板選一個檔（`docs/spec/macos-shell.md` §9.3）。輸入法只讀那一個檔：在背景佇列以 `O_RDONLY|O_NONBLOCK` 開（指向一般檔的連結照跟，FIFO、資料夾、裝置一律拒收），`fstat` 必須是一般檔、1–65,536 位元組，最多讀 65,537 位元組、超過就拒收；再交核心的無狀態檢查 `shanjie_shuangpin_validate`。路徑不進核心、不存、不記日誌。
- 位置 `~/Library/Application Support/shanjie-schemes/shuangpin-custom.scheme`（路徑由 `FileManager` 算出）。和學習資料夾是兄弟資料夾，所以「不要備份選字記憶與自訂詞」的旗標與「清除選字記憶…」都不碰它。
- 寫入：資料夾不在時建 0700（只建最末一層，不改 `Application Support`）；每次操作先以 `O_RDONLY|O_DIRECTORY|O_NOFOLLOW` 開資料夾、確認是本人擁有的資料夾，之後全部用 `*at` 系列在這個 descriptor 上做（資料夾被換成連結也不受影響）；權限有 group/other 位元時改正為 0700；先 unlink 固定名稱的暫存檔 `shuangpin-custom.scheme.tmp`，以 `O_CREAT|O_EXCL|O_NOFOLLOW`、0600 建立，寫完 `F_BARRIERFSYNC`（失敗改 `F_FULLFSYNC`）再 rename；任何一步失敗都刪暫存檔。
- 載入：`O_NOFOLLOW|O_NONBLOCK`，`fstat` 必須是本人擁有的一般檔、1–65,536 位元組；不符、讀不到或核心拒收都 fail closed：改用微軟雙拼（只改記憶體裡的選擇，並明確送給核心），設定視窗不再列「自訂」。
- 內容：使用者選的檔的原始位元組，不加任何東西。偏好設定只多兩個字串鍵：`shuangpinScheme`（`microsoft`／`gb`／`custom`）與 `shuangpinCustomName`（清理過的檔名，只取最後一段；去掉控制字元、雙向控制字元、行段分隔、零寬字元與其他不顯示的格式字元，前後空白修掉，最多 64 個 Unicode 純量值；從不存路徑）。兩個鍵都只以字串讀，其他型別當作沒有。
- 切回內建方案時檔案與檔名保留；「恢復預設」刪掉檔案與暫存檔、清掉兩個鍵。
- 日誌與錯誤訊息只有固定字串與 C ABI 回傳碼（§3）；設定視窗的錯誤訊息是固定的中文句子，不含檔名、路徑、大小或系統錯誤。

### 6.2 自訂詞檔

- 使用者手動加的詞（`docs/spec/user-words.md`），在學習檔的同一個資料夾：`userwords.tsv`、暫存檔 `userwords.tsv.tmp`、壞掉時移開的 `userwords.tsv.corrupt`。權限、不跟隨連結、擁有者檢查與學習檔相同；同步用 `F_FULLFSYNC`。
- 內容只有讀音與詞，沒有前文、日期、次數或 App。
- 隱私閘門（§5.1）暫停學習時不能加詞，而且回答永遠相同，不透露清單裡有什麼；「不使用學到的內容」時也不讀它。
- 加詞的入口是在組字區圈選後按 Enter（`docs/spec/keys-and-composition.md` §4.1.7），目前 Windows 與 Linux 打得開。圈選本身不寫任何東西；日誌與診斷紀錄不記圈選、結果與那個詞。圈選中與加完後的提示是固定的句子，不含那個詞；密碼欄與認不出是不是密碼欄的欄位不顯示（`docs/spec/windows-tip.md` §3.15）。
- Linux 的圈選加詞預設關。標了 `PRIVATE`（fcitx5 是 `Sensitive`）的欄位可以圈選，但不能加入，提示是「這裡不能加入自訂詞」；密碼欄的鍵不進核心，沒有圈選也沒有提示。IBus 入口認不出 App，密碼管理器裡沒有標記的欄位照樣能加入；fcitx5 入口把名單上的密碼管理器整個當密碼欄（`docs/spec/linux.md` §3.1、§8）。
- 「清除選字記憶」不動這個檔；清除自訂詞也不動學習檔。刪除一個自訂詞會一起忘記學習檔裡的那個詞，但學習檔的前文鍵可能還留著它或它的最後兩個字。
- 詞、讀音、清單與筆數不進任何日誌、錯誤訊息或診斷紀錄。交給殼的清單釋放時先清零。
- 輸入法可以把清單交給設定程式（`docs/spec/user-words.md` §6）。只在對方要的時候給，一次一頁；移除時對方只送清單的版本與位置，不送詞：
  - macOS 只給輸入法自己啟動的設定程式，經匿名 pipe。設定程式只在清單開著時留著它，不寫進設定、日誌或診斷紀錄；關掉後釋放，但 JSON 緩衝、Swift 字串與畫面元件裡的文字不補零。macOS 沒有把程式排除在當機報告之外的設定，當機報告會不會帶到清單的文字沒有驗過。
  - Windows 只給安裝資料夾裡、一般權限執行的設定程式，條件和診斷紀錄相同；其他程式、沙盒裡的、提升權限的都直接斷線。設定程式開視窗前先請 Windows 把自己排除在當機報告之外，做不到就不要清單，只顯示數量。它只在「自訂詞」頁開著時留著清單，離開、換掉或關視窗時補零後釋放，不寫進設定、日誌或診斷紀錄；畫面元件（WinUI）自己留的字串不補零。
  - Linux 只給同一個帳號、不在沙盒裡、和引擎看得到同樣檔案（同一個掛載命名空間）的程式。這樣的程式本來就能直接讀這個檔；Linux 認不出它是不是設定程式。設定程式只在清單開著時留著它，不寫進設定；收到的位元組與它自己的清單用完補零，GTK 元件裡的文字不補。它開視窗前關掉自己的核心檔（`docs/spec/linux.md` §10.1）。
  - Windows 與 Linux 的輸入法這一邊，那一頁、訊息與寫出的位元組用過就清零。

## 7. 偏好設定中的 App 識別

- 其他 App 的 bundle ID 預設不存、不傳給核心、不記日誌。例外：診斷紀錄（§11）預設開，把清理過的 bundle ID 留在記憶體裡（不寫檔），可關。
- 唯一的例外：使用者在選單或設定頁對某個 App 切換「聊天／書面」之後，該 bundle ID 與 `chat`／`formal` 存在輸入法自己的 `UserDefaults`（鍵 `appProfiles`）。新的值與內建判斷相同時，該項移除；空字典時整個鍵刪掉。
- 聊天／書面的自動判斷用內建清單查前景 App 的 bundle ID（`NSWorkspace.frontmostApplication`），結果以列舉傳給核心，bundle ID 本身不傳。
- 設定頁「App 設定」用 `NSWorkspace` 取 App 的名稱與圖示，只在視窗裡顯示。

## 8. 連網與更新

- 輸入法程序的連線只有 Sparkle 的更新探測：只查資訊、不開視窗；背景檢查在「自動檢查更新」開著（預設開，設定頁可關）時每天最多一次（上次檢查距今未滿一天則不查；時鐘被往回調時不被卡住）；第一次檢查在啟動一分鐘後，之後每小時看一次是否到期；使用者在設定按「立即檢查」不受開關與一天一次限制。
- 只有 release workflow 建的正式版與更新測試版（Info.plist `ShanjieUpdateBuild`）才啟動更新服務；本機建置不讀正式 feed。
- feed 網址釘在 Info.plist 的 `SUFeedURL`，不讀偏好設定裡的值；Sparkle 排程相關的偏好鍵與跳過版本鍵在每次檢查前清掉；委派只允許資訊探測。
- 探測不送使用者內容；`SUEnableSystemProfiling` 為 false；feed 要求簽章（`SURequireSignedFeed`）；更新只在使用者按下之後才安裝。
- 更新連線用 Sparkle 預設的 session，不是 ephemeral。
- 失敗只記靜態字串（「update check failed」、「the updater did not start」），不記版本、網址或錯誤內容。
- 沒有逐鍵或逐句的連線，沒有雲端。若將來加入任何會送出使用者內容的功能，必須：預設關、使用者主動開啟並看到送出內容的範例與服務商現行的資料保留條款；只在使用者明確送出時送，不逐鍵送；只接受回傳本機候選的索引，不接受自由文字；金鑰存鑰匙圈、不進網址與日誌；硬逾時 2 秒、失敗退回本機結果；終端機與密碼管理器預設不送；並重新過安全審查。目前沒有這類程式碼。

## 9. 模型與資料的來源與驗證

- 輸入法不在執行時下載任何模型：模型、詞庫與詞包都隨 App 打包，路徑寫死、不可設定。
- 模型檔是自訂格式、嚴格讀檔器載入（載入失敗時關閉對應功能，不讓程序當掉）；會意小模型只能在 n-gram 的前 8 名之間重排，以及重排預測列裡未學過的項目（`docs/spec/prediction.md` §3.3 第 8 步），不能產生任意文字。
- 每個模型檔的 SHA-256 進版控（`data/*.sha256`）：CI 的 `scripts/fetch-models.sh` 與 `release.yml` 的下載在建置前核對；`scripts/build-app.sh` 與 `scripts/check-app.sh` 核對打包進 App 的檔；關於頁的模型列表來自 `data/models.tsv`，`scripts/check-models.sh` 核對。細節見 `docs/spec/release-and-ci.md` 與 `docs/spec/models.md`。

## 10. 驗證

- 日誌：`macos/Tests/ShanjieKitTests/LogTests.swift` 的 `testShellLogsNothingButStaticTextAndCodes`。另起 `/usr/bin/log stream --level debug --style ndjson`，只依行程過濾，同時擷取該行程的 stdout／stderr；先確認起始標記看得到，再重播帶標記的字串、bundle ID、路徑與左文，走過打字、滑鼠選字、非 0 回傳碼、重排、清除、備份、App 設定切換、設定視窗與缺檔的錯誤路徑，最後確認擷取內容與 stdout／stderr 都找不到任何標記，也沒有 `<private>`；並確認外殼自己的錯誤日誌（固定字串加回傳碼）確實進了擷取（正向對照）。verifier 在套用路徑加一行 `.public` 或 `NSLog` 時這個測試必須失敗。zsh 的 `log` 是內建指令，要寫 `/usr/bin/log`。
- 前文的清除與不外流：`core/tests/engine_recur.rs`（集合只含兩個都是漢字的字元對且至多 63 個、每次設前文覆寫而非累加、NULL／空字串／不是 UTF-8 歸零、每一個清除點同時清空 `left_full` 與集合、換會意模型只清 `left_full`、Backspace 刪到空與 Esc 之後不留舊前文、組字中不清、兩個共用模型的引擎各有自己的集合），`core/src/ffi.rs` 的 C ABI 測試；候選池的加重在每個清除點、NULL／空字串／不是 UTF-8 與回傳碼 4 之後不生效（`core/tests/engine_pool_recur.rs`、`core/src/ffi.rs` 的 `null_empty_and_non_utf8_left_texts_turn_the_pool_weight_off`、`pool_weight_after_code_4`）；`LogTests` 另帶 64 字前文（含 ASCII 標記與漢字對標記）跑一輪，標記不出現在 log。
- 核心的靜音 hook：`core/src/ffi.rs` 內的測試，含用預設 hook 時看得到訊息的正向對照。
- 引擎間共用部分的 handle（`ShanjieShared`，`docs/spec/c-abi.md` §5.4）不含使用者原文、前文、組字、候選或選字記憶（例外：會意模型的推論緩衝區，包括引擎還在時預測列的前綴快取，引擎清前文或釋放時忘掉，見上面的殘留）：只有模型、表（含指定詞加分表：`word-boost.tsv` 的列與那個檔的雜湊；n-gram 各檔、會意 `tinylm.sjtl`、常談、`lexicon-core.sjlx` 與 `predidx-core.sjpi` 記憶體優先時皆透過 `Arc` 共用 `BlockFile` 之 O(1) 個已開 fd，0 持久 `mmap` VMA（速度優先時這些檔都是常駐唯讀映射、不經 `BlockCache`，`docs/spec/c-abi.md` §5.6），記憶體優先時其中除 `tinylm.sjtl` 繞過快取外其餘共用 `pub(crate)` 靜態唯讀 `BlockCache`）、常開的詞庫（從文字建的，或經載入期暫時映射驗證後由 `BlockFile`＋`BlockCache` 隨需讀取的 `lexicon-core.sjlx`，`docs/spec/lexicon-binary.md`）與它封頂後的結果（都是從資料目錄的檔建出來的）、來源引擎的載入模式（`AssetMode`，一個設定值，`docs/spec/c-abi.md` §5.6）與資料目錄的路徑；其中 `Arc<TinyLm>` 持有 §5.2 所列兩份可重用的 `f32` 推論緩衝區（`scratch` 與 `pred_scratch`，屬於本機行程記憶體邊界的接受殘留，不影響後續輸出亦不外流）及僅存靜態模型權重的 `weight_scratch`。`core/src/engine.rs` 的 `shared_holds_only_models_tables_and_the_data_folder` 逐一列出欄位與型別，新增欄位就編譯不過、要重看這一條。路徑不寫進任何紀錄：`ffi.rs` 的子行程測試（含 `truncated_block_file_r2_returns_internal_without_leak`）斷言子行程的 stderr 為空、輸出不含暫存資料夾的路徑、檔名或使用者內容；`core/tests/mmap_rss.rs` 的 `tinylm_file_backed_and_external_truncation_returns_ffi_code_4` 在同一行程內外部截斷 `tinylm.sjtl`，斷言 `shanjie_rerank_run` 回傳碼 4、之後的 `shanjie_engine_rerank_apply` 回非 0 且輸出指標維持 NULL（不送出任何結果）。
- 學習檔：`core/tests/engine_newword.rs` 的 `r2_marker_characters_on_disk`、`r2_marker_characters_on_disk_with_subspans`、`r2_marker_characters_on_disk_with_a_recurring_left_text`（逐字改選一個標記字串後，標記字元只出現在含改選字的 ≤ 4 字段與前面 ≤ 2 字；沒有改選的送出不新增含標記的列；游標前的英文標記詞不出現在檔案裡；最後一個測試用會翻轉選字的 64 字前文，前文裡沒送出的漢字不在檔案裡）；`core/tests/learn_store.rs`（讀寫、損壞檔、權限；斷言失敗時不印紀錄內容）；`core/tests/engine_learn.rs` 的 `learning_panic_keeps_the_commit`。
- 閘門與清除：`macos/Tests/ShanjieKitTests/LearningTests.swift` 的 `testGatePausesOnSecureInputDenylistAndUnknownApps`、`testResetPathsWithSecureInputStoreNothing`、`testClearAsksInAWindowFirst`、`testClearRemovesFilesKeepsDirectoryAndFlag`、`testCoreClearFailureIsShown`、`testBackupIsOnByDefaultAndTheExclusionSurvivesAClear`。
- 更新：`macos/Tests/ShanjieKitTests/UpdatesTests.swift` 的 `testShouldCheckDecision`；`macos/Tests/UpdateHostTests/UpdateHostTests.swift` 的 `testFeedURLFromInfoPlist`、`testWhichChecksMayRun`。
- entitlements：CI `shell` job 的 entitlements 與 Sparkle 變造測試（`scripts/test-sandbox-mutations.sh`）與 `scripts/check-app.sh`。
- 需要真人的部分：安全輸入的三處情境（Safari 密碼欄、Terminal 開 Secure Keyboard Entry、Terminal `sudo`）；活動監視器的「沙盒」欄位是「是」。
- 已知限制：裝在使用者帳號的 `~/Library/Input Methods` 時，安全輸入期間系統會把第三方輸入法反灰，選單打不開，所以那時看不到「學習已暫停（安全輸入）」那一列。

## 11. 診斷紀錄

規格在 `docs/spec/macos-shell.md` §13。隱私上的規則：
- 欄位只有列舉、布林與清理過的 bundle ID（1–255 個 `[A-Za-z0-9._-]`，其他記 `?`）；不記打的字、組字、候選、前文、按鍵字元或鍵碼、修飾鍵事件的次數。
- 只在記憶體：Shift 最多 200 筆、其他最多 800 筆；不寫檔、不用 `Logger`／`print`／檔案 I/O；程序結束就沒了。預覽開著時，全文經 pipe 送進設定程式顯示，預覽關上或連線結束就丟棄；寫剪貼簿的只有輸入法（`docs/spec/macos-shell.md` §13.3）。
- 安全輸入期間不記 Shift（逐次的 Shift 會透露密碼裡有幾個要按 Shift 的字、用哪一側）；切換中英、換 App 這類狀態照記，所以安全輸入時的單按 Shift 仍留下一筆 `toggle`。不在安全輸入時，有 Shift 按著時打過鍵（大寫），到兩個 Shift 都放開、或下一次乾淨的按放為止只記真的切換；乾淨的按放之後的紀錄和更早打的鍵無關（`ShiftTapTests` 窮舉長度 7 以內的按鍵序列；理由是乾淨的按放之後狀態整個歸零）。
- `flags` 事件（每個 App 的每段啟用期間，修飾鍵事件有沒有都送到輸入法）只記 `all`、`some`、`none` 三個值：不記次數、不記是哪個修飾鍵。每一段的兩個起點（系統的累計數與輸入法收到的數量當下的值）只以整數存在記憶體裡，區間結束、開關關掉或改變時捨棄；輸入法收到的累計數本身留在記憶體裡到程序結束。這些數字都不進日誌與匯出，也不參與三值以外的計算。「單按 Shift 切換中英」關著時不記。輸入法在那段期間的任何一個觀察點（任何 session 的每一次按鍵與修飾鍵事件、啟用、停用）看到安全輸入，那一段就不記。殘留的風險：安全輸入期間輸入法如果完全收不到事件，也沒有任何啟用或停用，就察覺不到那段安全輸入，那一段的修飾鍵活動仍會被比成三值之一（一段期間一個值，不含次數）。
- 時間是匯出前幾秒，加上第一行的匯出時刻就能換算成時刻；紀錄留到輸入法結束，可能涵蓋好幾天，說明文字照寫。
- 記錄不新增任何 IMK 讀取。
- 不自動送出：複製前先顯示全文（不能選取，免得 ⌘C 走一般的複製）；剪貼簿用 `.currentHostOnly`，一次寫入同時帶 `org.nspasteboard.TransientType` 的項目。預設開，設定→診斷可關，關掉、打開都清空；在設定以外改這個開關時，收到 UserDefaults 的變更通知就清空，預覽開著時被清空就不複製（收不到通知的情形見 `docs/spec/macos-shell.md` §13.3）。

驗證：`DiagLogTests` 與 `LogTests`（`docs/spec/macos-shell.md` §13.4）。
