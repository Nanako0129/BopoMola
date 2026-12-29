# 核心與常駐程序的 `unsafe` 白名單

## 目錄

- [文件目的](#文件目的)
- [1. C ABI 邊界與檔案映射／匿名緩衝原語](#1-c-abi-邊界與檔案映射匿名緩衝原語)
- [2. 本機學習檔、自訂詞檔與本地日期系統呼叫](#2-本機學習檔自訂詞檔與本地日期系統呼叫)
- [3. 會意模型加速核心、硬體雜湊與列切分執行緒池](#3-會意模型加速核心硬體雜湊與列切分執行緒池)
- [4. 常駐程序跨平台記憶體回收](#4-常駐程序跨平台記憶體回收)
- [5. 測試專用記憶體殘留檢查、單元測試與 C ABI 驗證](#5-測試專用記憶體殘留檢查單元測試與-c-abi-驗證)

---

## 文件目的

這份規格是善解 Rust 核心（`core/src/**`）的窮舉式 `unsafe` 白名單，列出核心正式程式碼與核心測試允許使用 `unsafe` 的全部位置、目標平台條件與安全不變量，並於第 4 節一併記錄跨平台常駐程序（`windows/host` 與 `linux/engine`）配合核心記憶體回收的系統呼叫。`core/src/**` 的程式碼審查（含 `.coderabbit.yaml`）以此清單為準：核心內任何不在第 1–3 節與第 5 節清單內的 `unsafe` 區塊，或新增 `unsafe` 卻未同步補齊本規格與程式碼內 `SAFETY` 註解者，一律視為違規。Windows 與 Linux 常駐程序其餘作業系統介面（Win32 IPC／ACL／登錄檔、POSIX socket／鎖定與呼叫 `core` C ABI 之客戶端封裝）則依 [windows-tip.md](windows-tip.md)、[linux.md](linux.md) 與 [c-abi.md](c-abi.md) 各自規範。錯誤與 panic 零使用者文字外流的隱私規則見 [privacy.md](privacy.md) §4 與 [c-abi.md](c-abi.md) §7。

> **注意：** 所有唯讀檔案映射（`TempMapped`、`StagedMapped`、`Mapped`）與 Apple 可清除記憶體（`PurgeableSlab`）僅存放隨附的靜態唯讀模型與詞庫權重，絕不存放推論激發值、logits 或任何使用者衍生資料。`core/src/block_cache.rs` 與數字表隨需讀取路徑含 **0 處 `unsafe`**（僅用標準函式庫同步定位 I/O `FileExt::read_at`／`seek_read`）。

---

## 1. C ABI 邊界與檔案映射／匿名緩衝原語

| 檔案／模組 | 目標平台 | 允許的 `unsafe` 項目 | 安全前提與不變量 |
|---|---|---|---|
| `core/src/ffi.rs` | 全平台 | `extern "C"` 匯出函式的原始指標解參考、切片建立、`CString`／輸出緩衝所有權交接 | 每個匯出函式皆包在 `guard`（`catch_unwind`＋靜音 panic hook）內；先驗指標非 NULL 與枚舉／長度合法性，panic 一律轉為回傳碼 `4`（`SHANJIE_ERR_INTERNAL`），見 [c-abi.md](c-abi.md) §4、§5、§7 |
| `core/src/ffi.rs`（`kept_probe`、`kept_job_probe`） | 只在 `#[cfg(any(test, feature = "kept-probe"))]`，出貨組建沒有 | 從引擎或重排工作的控制代碼建立共享參考，只讀出留著幾項、幾個字 | 引擎由呼叫的執行緒持有；重排工作要還沒釋放，可以同時在另一條執行緒上跑：只建立共享參考，讀到的內容由盤子自己的鎖保護（[semantic-rerank.md](semantic-rerank.md) §6.3） |
| `core/src/mmap.rs`（`open_regular_file`） | Windows | `GetFileType` | 驗證開啟之控制代碼為磁碟一般檔案；沿用既有開檔旗標、不加 `O_NOFOLLOW` 以維持開發測試符號連結 |
| `core/src/mmap.rs`（`TempMapped`）及各載入器呼叫點 | Unix／Windows | `TempMapped::from_open_file`、`TempMapped::from_block_file`、`TempMapped::deref`（`slice::from_raw_parts`）與 `Drop`（Unix `mmap`／`munmap`；Windows `CreateFileMappingW`／`MapViewOfFile`／立即 `CloseHandle`／`UnmapViewOfFile`）；呼叫點限 `tinylm.rs`、`lexbin.rs`、`english_auto.rs`、`trigram.rs`、`lm.rs`、`lmidx.rs`、`predidx.rs`、`packimg.rs`（`open_layer`；含 `StagedBytes::open_staged`／`open_staged_mode`）與 `mmap::tests` | 非 `Send`、非 `Sync`、不可封存；置於載入／建表內層詞法作用域，切片生命期嚴格綁定 `&TempMapped`，任何路徑皆早於 `File` 解除映射並轉為 `BlockFile`（記憶體優先時 0 持久 `mmap` VMA）。若 `BlockFile` 為速度優先之映射底層，借用該 `Mapped` 並持有其 `Arc`，`Drop` 不解除映射。檢視存活期間檔案不得原地改寫或截斷（[models.md](models.md) §2.2） |
| `core/src/mmap.rs`（`StagedMapped`、`Mapped`）及速度優先載入器 | Unix／Windows | Unix `mmap`／`munmap`、Linux `madvise(MADV_DONTNEED = 4)`；Windows `CreateFileMappingW`／`MapViewOfFile`／`UnmapViewOfFile` 與 RAII `OwnedSection::drop` 之 `CloseHandle`（另保留驗過之 `File`）；`StagedMapped::seal()` 經 `ManuallyDrop` 先映射新視圖再解除舊視圖；`Mapped` 之 `deref`、`Drop` 與 `unsafe impl Send`/`Sync`；呼叫點為速度優先（[c-abi.md](c-abi.md) §5.6）下 `StagedMapped::open_bounded`、`StagedBytes::open_staged_mode`、`predidx::open_mode`、`packimg::open_layer` 與 `fullmap_tests.rs` | 記憶體優先時出貨資產無持久 `mmap` VMA；速度優先時僅映射驗證通過之隨附唯讀二進位資產，存活期間檔案不可原地改寫或截斷 |
| `core/src/mmap.rs`（`AnonBuf<T: Zeroable>`） | Unix（`#[cfg(unix)]`） | `mmap(MAP_PRIVATE \| MAP_ANON)`、`as_slice`／`as_mut_slice`（`slice::from_raw_parts`／`from_raw_parts_mut`）、`Drop`（`munmap`）與 `unsafe impl Send`/`Sync` | 檢查對齊 `<= 4096`、非 ZST、`byte_len <= isize::MAX`，由核心按需填零，切片生命期綁定 `&self`／`&mut self`，所有權語意等同 `Box<[T]>`（非 Unix／Windows 為純安全 `Box<[T]>`／`Vec<T>`）。供 `TinyLm::Scratch`、`TinyLm::WeightScratchSlot`、`BlockCache` 分片緩衝、`PagedF64`／`PagedU32` 與載入期暫時表 `reading::MultiRows` 使用 |
| `core/src/mmap.rs`（`test_util`） | macOS／Windows 測試（`#[cfg(test)]`） | macOS `getpid`、`proc_pid_rusage(RUSAGE_INFO_V4)`；Windows `GetCurrentProcess`、`GetSystemInfo`、`K32QueryWorkingSetEx` | macOS 傳入 8 位元組對齊之 512 位元組 `[u64; 64]` 緩衝；Windows 逐頁查詢虛擬位址工作集有效位元，僅供單元測試量測常駐頁數 |

---

## 2. 本機學習檔、自訂詞檔與本地日期系統呼叫

| 檔案／模組 | 目標平台 | 允許的 `unsafe` 項目 | 安全前提與不變量 |
|---|---|---|---|
| `core/src/learn_store.rs` | Unix／Windows | Unix `fcntl`（`F_BARRIERFSYNC`／`F_FULLFSYNC`）、`geteuid`；Windows（`#[cfg(windows)]`）RAII `OwnedHandle`（`unsafe impl Send`、`CloseHandle`）、`LocalFree`、程序權杖與擁有者 SID 查驗（`OpenProcessToken`、`GetTokenInformation`、`EqualSid`、`IsWellKnownSid`、`ConvertSidToStringSidW`、`slice::from_raw_parts`）、DACL／安全描述元設定與核對（`ConvertStringSecurityDescriptorToSecurityDescriptorW`、`SetKernelObjectSecurity`、`GetSecurityInfo`、`GetSecurityDescriptorControl`、`GetAclInformation`、`GetAce`），以及不跟隨重解析點之開檔、建目錄、控制代碼屬性核對與同步寫入（`CreateFileW`、`CreateDirectoryW`、`ReadFile`、`WriteFile`、`GetFileType`、`FlushFileBuffers`、`GetFileInformationByHandle`、`SetFileInformationByHandle`、`GetLastError`） | Unix 僅對自有描述元同步寫入並以 `geteuid` 核對擁有者；Windows 全程以 RAII 封裝控制代碼與 `LocalFree` 緩衝，拒絕符號連結／reparse point，強制驗證目錄與檔案擁有者及僅本人／SYSTEM／Administrators 可存取之 DACL 後才讀寫或原子替換（[learning.md](learning.md) §10） |
| `core/src/user_store.rs` | Unix／Windows | Unix `geteuid`；Windows `GetFileType`、`FlushFileBuffers`、`SetFilePointerEx` | 核對檔案為目前帳號擁有之磁碟一般檔案；新檔同步寫入磁碟，同步失敗時以 `SetFilePointerEx` 回到檔頭讀回比對（[user-words.md](user-words.md) §2） |
| `core/src/learn.rs` | Unix／Windows | Unix `time`、`localtime_r`；Windows `GetLocalTime` | 以執行緒安全之堆疊結構讀取本地曆日計算學習衰減，不依賴全域可變狀態 |

---

## 3. 會意模型加速核心、硬體雜湊與列切分執行緒池

| 檔案／模組 | 目標平台 | 允許的 `unsafe` 項目 | 安全前提與不變量 |
|---|---|---|---|
| `core/src/tinylm.rs`（`purgeable` 模組與 `tinylm-force-route-a` 特徵） | Apple／測試特徵 | Apple（`#[cfg(target_vendor = "apple")]`）`<mach/vm_map.h>` 之 `vm_allocate`、`vm_deallocate`、`vm_purgable_control`，讀取 `mach_task_self_`、`vm_page_size`，以及 `PurgeableSlab` 內 `slice::from_raw_parts_mut`／`slice::from_raw_parts`；`#[cfg(feature = "tinylm-force-route-a")]` 下 `ptr::read_volatile(&SHANJIE_FORCE_ROUTE_A)` | `PurgeableSlab` 於記憶體優先時不用，僅於速度優先（[c-abi.md](c-abi.md) §5.6）與 SME panel 位元測試存放唯讀隨附模型權重；`from_raw_parts_mut` 僅在持有互斥鎖、`pins == 0` 且區域已切為非揮發（non-volatile）之重建期間獨佔建立，`from_raw_parts` 僅在 `pins >= 1` 非揮發且無寫入者時建立並將生命期綁定 `PinGuard`；`read_volatile` 僅於非預設基準特徵讀取靜態布林常數避免死碼消除 |
| `core/src/tinylm.rs`（Accelerate 與訊號／執行緒守衛） | Apple | `cblas_sgemm`、`vvtanhf`、`vvexpf`；`pthread_sigmask`（`with_signals_blocked`：`SIG_BLOCK`／`SIG_SETMASK`）；`dlsym(RTLD_DEFAULT, …)` 動態查找 `<vecLib/thread_api.h>` 之 `BLASGetThreading`／`BLASSetThreading` 並將非空位址 `transmute` 為 `unsafe extern "C" fn() -> u32` 與 `unsafe extern "C" fn(u32) -> i32` | 進入前以 release 亦生效之 `assert!` 驗妥矩陣與切片長度；以 `pthread_sigmask` 包住 SME／Accelerate／vForce 呼叫，並逐執行緒強制 `cblas_sgemm` 單執行緒後還原；`dlsym` 查無符號（macOS 14）時安全略過切換、非空時始依 `<vecLib/thread_api.h>` 對應 C 簽章轉型快取，不拉高最低系統版本（[semantic-rerank.md](semantic-rerank.md) §2.4） |
| `core/src/tinylm_sme.rs` | macOS `aarch64`（具 ARM SME／SME2） | `global_asm!` logits 核心（`_shanjie_sme_rdsvl`、`_shanjie_sme_q8_m1`、`_shanjie_sme_q8_small_m`、`_shanjie_sme_panel_fmopa`）、`transpose_16x16`（NEON `vld1q_u8`／`vst1q_u8`／`vtrn1q_u*`／`vtrn2q_u*` 16×16 位元組轉置與指標位移）、`sysctlbyname` CPU 功能探針、`slab_as_bytes`（`slice::from_raw_parts`） | 先經 `sysctlbyname` 快取確認 SME／SME2 與 `SVL = 64`，轉交原始指標與進入 `transpose_16x16` 前先以 release 亦生效之 `assert!` 驗妥 `PANEL_COLS` 對齊及 `rows`／`panel` 切片邊界；`slab_as_bytes` 唯讀視圖生命期嚴格綁定 `PinGuard` |
| `core/src/tinylm.rs`（`neon` 模組） | `aarch64`（Windows 除外，目標含 NEON） | `#[target_feature(enable = "neon")]` 分派呼叫點，以及 `[f32; 4]` 參數之 `vld1q_f32`／`vst1q_f32` | 區塊由安全切片 `as_chunks` 取得，長度由型別保證，尾段走純量 |
| `core/src/tinylm.rs`（x86-64 SIMD） | `x86_64` | `is_x86_feature_detected!` 守門後之 `#[target_feature(enable = "avx2")]`／`"avx512f"` 分派呼叫點，以及切片區塊上未對齊載入與儲存（`_mm256_loadu_ps`／`_mm256_storeu_ps`、`_mm512_loadu_ps`／`_mm512_storeu_ps`） | 進入前以 release `assert!` 檢查維度與切片長度，僅在執行期確認 CPU 支援對應指令集後呼叫 |
| `core/src/sha256_hw.rs` | macOS `aarch64`、Linux `aarch64`、Windows／Linux `x86_64` | 各平台分派呼叫點（`is_x86_feature_detected!` 驗 `sha`＋`ssse3`＋`sse4.1`；Linux `is_aarch64_feature_detected!("sha2")`；macOS `aarch64` 編譯期基線 `sha2`），以及型別化 `&[u32; 4]`、`&mut [u32; 4]`、`&[u8; 16]` 之 `vld1q_u32`／`vst1q_u32`／`vld1q_u8`、`_mm_loadu_si128`／`_mm_storeu_si128`（指標僅做 `.cast()`） | 長度由陣列型別保證；其餘目標（含 iOS 與 `aarch64` Windows）走純量，三份壓縮結果逐位元一致 |
| `core/src/tinylm.rs`（`rowpool`） | 全平台（僅 Linux 殼啟用 4 執行緒） | 單處 `transmute` 將借用切片參考生命期延長至 `'static` 放入共用工作佇列 | `c` 由 `split_at_mut` 切為互不重疊區段；等待守衛先建立，呼叫端在 3 個工作全數結束前絕不返回亦不 unwind（放工作或回報時若 unwind 立即中止程序）；`Send` 來自欄位型別，無 `unsafe impl`（[semantic-rerank.md](semantic-rerank.md) §2.4） |

---

## 4. 常駐程序跨平台記憶體回收

常駐程序其餘作業系統 IPC、檔案鎖定與 C ABI 客戶端呼叫見 [windows-tip.md](windows-tip.md)、[linux.md](linux.md) 與 [c-abi.md](c-abi.md)；此處僅列與核心記憶體回收直接連動之平台呼叫：

| 檔案／模組 | 目標平台 | 允許的 `unsafe` 項目 | 安全前提與不變量 |
|---|---|---|---|
| `windows/host/src/{engine,server}.rs` | Windows | `CreateMemoryResourceNotification(LowMemoryResourceNotification)`、`CreateEventW`、`OwnedHandle::from_raw_handle`、`SetEvent`、`WaitForMultipleObjects`、`SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, SETPROCESSWORKINGSETSIZEEX_FLAGS(0))`、`shanjie_engine_trim_memory` | 通知控制代碼以 RAII `OwnedHandle` 封裝（建立失敗就只等喚醒事件）；喚醒事件由 `OwnedHandle` 接手，存在行程期的靜態變數（建立失敗就每 30 秒看一次）；`SetProcessWorkingSetSizeEx` 嚴格在 `SHARED` 鎖外且僅於啟動完成、低記憶體／閒置回收或實際置換舊引擎後呼叫（[windows-tip.md](windows-tip.md) §5.2） |
| `linux/engine/src/{main,ibus}.rs` 與共用 `windows/host/src/engine.rs` | Linux glibc（`#[cfg(all(target_os = "linux", target_env = "gnu"))]`） | `libc::mallopt(libc::M_ARENA_MAX, 2)`、`libc::malloc_trim(0)` | `mallopt` 僅於單執行緒啟動期（`fork` 與建立工作執行緒之前）呼叫一次；`malloc_trim(0)` 僅於啟動載入完成、閒置回收與實際置換舊引擎後呼叫（[linux.md](linux.md) §2） |

---

## 5. 測試專用記憶體殘留檢查、單元測試與 C ABI 驗證

以下項目僅編譯於 `#[cfg(test)]` 單元測試、整合測試（`core/tests/**`）或量測範例（`core/examples/**`），不出現在任何正式發行二進位中：

| 檔案／模組 | 目標平台 | 允許的 `unsafe` 項目 | 安全前提與不變量 |
|---|---|---|---|
| `core/tests/common/bytes.rs`（`bytes_at`） | 測試目標（支援 `std::arch::asm!` 之架構） | `ptr::copy_nonoverlapping` 複製為 `MaybeUninit<u8>`、空行內組語 `asm!("/* {0} */", in(reg) to.as_mut_ptr(), options(nostack, preserves_flags))` 與 `slice::from_raw_parts` | 呼叫端保證來源為單一存活配置且期間無並行寫入；先以 `MaybeUninit<u8>` 拷貝並經組語黑盒使編譯器視副本為任意已寫入數值，避免直接將未初始化 padding 或未使用 enum payload 當作 `u8` 讀取而觸發 UB |
| `core/tests/ended_composition.rs` | 整合測試獨立行程 | 自訂全域配置器 `Listed`（`unsafe impl GlobalAlloc`、`System.alloc_zeroed`／`dealloc`、雙向串列標頭 `Head` 指標維護）、呼叫 `bytes::bytes_at` 掃描存活區塊，以及呼叫 `core::ffi::shanjie_engine_*` C ABI 匯出函式 | 僅於此單一整合測試二進位生效；串列讀寫全程受自旋鎖 `LOCK` 保護，新區塊先填零避免前手殘留干擾，掃描經 `bytes_at` 讀取副本驗證組字結束後存活配置零殘留（[privacy.md](privacy.md) §5.2） |
| `core/src/engine/kept_clear_tests.rs` | `core` 單元測試（`#[cfg(test)]`） | 呼叫 `bytes::bytes_at` 檢查 `Vec`／`String` 容量清零、`transmute::<Option<char>, u32>(None)` 取得空白槽位元型樣，以及在獨立子行程內呼叫 `core::ffi::shanjie_engine_*`／`shanjie_output_*` 驗證 C ABI 清除路徑 | `Option<char>` 與 `u32` 同大小且 `None` 表示固定；共用小模型測試先取得互斥鎖避免跨執行緒干擾，C ABI 斷言皆跑在專屬子行程（[c-abi.md](c-abi.md) §7） |
| `core/src/engine/stretch_scores_tests.rs` | `core` 單元測試（`#[cfg(test)]`） | 在獨立子行程內呼叫 `core::ffi::shanjie_*` 與 `kept_probe`、`kept_job_probe`，驗證分數經 C ABI 留給下一個工作 | 引擎、工作與輸出都在同一條執行緒建立、使用並各釋放一次；跑在專屬子行程（[c-abi.md](c-abi.md) §7） |
| `core/src/{fullmap_tests,tinylm,tinylm_sme}.rs`（`#[cfg(test)]`） | `core` 單元測試 | `StagedMapped::open_bounded` 載入測試；Apple／Unix 訊號遮罩與 BLAS 執行緒設定測試（`sigaction`、`pthread_sigmask`、`pthread_self`、`pthread_kill`、`sigpending`，以及直接 `extern "C"` 呼叫 Accelerate `BLASGetThreading`／`BLASSetThreading`）；訊號處理器 SIMD 測試（`sigusr1_simd_fp_handler`：`aarch64` NEON `vld1q_f32`、`x86_64` SSE2 `_mm_loadu_ps`）；macOS `aarch64` SME 暫存器保存組語測試（`shanjie_sme_test_set_tpidr2`、`call_checking_d8_d15`） | 程序共用之 `sigaction` 訊號處理器裝卸受 `SIGNAL_TEST_LOCK` 互斥鎖序列化並於守衛釋放時還原，訊號遮罩與 BLAS 執行緒設定則僅作用於測試執行緒局部並於離開前還原；`sigusr1_simd_fp_handler` 僅於堆疊局部陣列執行非同步訊號安全之向量讀取；SME 組語測試先經 `sme_available()` 守門確認硬體支援後才執行 |
| `core/tests/*.rs` 與 `core/examples/*.rs` | 整合測試與本機量測探針 | 呼叫 `core::ffi::shanjie_*` 驗證 C ABI 契約；作業系統常駐記憶體、虛擬記憶區、配置器、訊號與計時探針（macOS `proc_pid_rusage`、`mach_vm_region`、`proc_regionfilename`、`mstats`、`malloc_zone_pressure_relief`、`csops`；Windows `GetProcessMemoryInfo`；Unix `getrusage`、`getloadavg`、`clock`、`geteuid`、訊號與 pipe 系統呼叫、子行程 `_exit` 等）；C 的 `atexit`，登記程序結束時刪除測試資料夾（`packimg_arms.rs`）；Windows 學習檔／自訂詞檔測試之 Win32 DACL／SID／控制代碼夾具（`learn_store_win.rs`、`user_store_win.rs`） | 僅供整合測試與本機效能／訊號探針二進位使用，不連結進任何輸入法發行產物 |
