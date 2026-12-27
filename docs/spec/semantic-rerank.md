# 語意校正（會意、常談、前文）

這份寫的是現在的行為。

語意校正是 n-gram 解碼器之後的一道重排：解碼器對每一段自由輸入給出 n-best，小型字元模型會意（SJ-SR）在前 8 名之間重新選一次；聊天設定下再加一項常談（SJ-CL）的口語分數。它只能在解碼器給的候選之間選，不會產生新的文字。解碼器、詞庫與學習記憶見 `docs/spec/decoder.md`、`docs/spec/lexicon-and-packs.md`、`docs/spec/learning.md`；C ABI 的總則見 `docs/spec/c-abi.md`；輸入法殼見 `docs/spec/macos-shell.md`；模型檔的清單與版本見 `docs/spec/models.md`；評測方法見 `docs/spec/evaluation.md`。

## 1. 總覽

### 1.1 資料流

1. 每次組字區重新解碼（`Engine::refresh`），對每一段自由段（兩個固定詞或標點之間）取 n-gram 的 n-best，從中挑出前 `TOPK`（8）條沒有模糊音詞的路徑當候選池。
2. 引擎把候選的文字、n-gram 分數、前文、設定打包成一個重排工作（`RerankJob`，只含自己擁有的資料，不借用引擎），組字區先顯示 n-gram 的第一名。
3. 殼用 `take` 取走工作，在背景執行緒 `run`（算會意的對數似然，聊天設定再加常談項，用 `pick` 選一個），回主執行緒 `apply`；若期間組字有重新解碼，結果作廢，否則把選中的路徑換進組字區，字可能換一次。
4. 評測用的命令列工具（`shanjie-eval`）與重播工具（`shanjie-replay`）呼叫同一組函式（`TinyLm::rerank`、`TinyLm::rerank_colloquial`、`colloquial::applies`、`rerank_pool`、`manual_mask`、`lm::pool_order`），所以引擎與評測的選字相同。例外是評測 CLI 的 `--tinylm-paired`（4.6）：它把 `colloquial::applies` 的模型雜湊條件當成成立，只用在量測換會意模型時常談項照出貨方式作用的情形。

層次：n-gram 分數（`ng`）由 Rust 核心的解碼器算好再傳進來，重排不重算（它就是解碼器的路徑分數，所以含解碼器加在路徑上的每一項：讀音項、前文重現項，以及路徑用到指定詞加分表的詞時的 `WORD_BOOST`，`docs/spec/decoder.md` §4.8；把握閘門 τ 比的是含這些項的分差）；會意的對數似然 `ll` 在重排時算；常談項、學習項與手動詞遮罩是同一次 `pick` 裡的修正，不在解碼器裡；前文重現的加重（3.1.1）在建工作時算好（每條的加分與重排索引），重排時照它排列候選與 `ng`。

### 1.2 預設值與開關

- 預測列也用會意：背景模式下語意校正生效、而且殼打開了 `set_pred_model` 時，預測列裡未學過的項目依會意的每字對數機率排序，分數在預測列的背景工作裡算（`docs/spec/prediction.md` §3.3 第 8 步）。macOS 殼預設不打開 `set_pred_model`：只有診斷偏好鍵 `predictionModel` 為真（設定視窗不顯示，`docs/spec/macos-shell.md` §14.1）而且在背景模式時才打開，打開之後使用者看到的開關就是這一節的語意校正開關。核心的 `set_pred_model`（`Engine::set_pred_model`，C ABI `shanjie_engine_set_pred_model`）預設關，沒有呼叫它的整合（Windows、Linux 的殼）預測列維持第 7 步的順序。重排優先：每個重排工作從規劃起到跑完（或沒跑就被丟棄）都計入模型的 `rerank_pending`，同一個工作再跑一次時那次執行期間也計入，這段期間預測列不用模型；預測列用自己的暫存（`pred_scratch`），從不和重排工作搶 `scratch`，所以重排工作不會因為預測列拿到 `WouldBlock` 而臨時配置；預測列的打分也不進重排的執行緒池（`docs/spec/prediction.md` §3.3 第 8 步）。兩者仍可能短暫同時跑：預測列開始打一個起點之後才規劃的重排工作，要等那個起點打完，預測列才在下一個起點前停手。

- 核心：重排預設關（`set_rerank` 才開）；強度預設標準；載入模型（`load_tinylm`）不改這兩個值。`set_demote(false)`（降權表關）時不產生工作（會意的 α、τ 只對降權表開著的分數成立）。
- App：「語意校正」預設開，強度預設標準；存下的選擇照用。每次建引擎後殼把自己的開關與強度送給引擎，所以重建引擎（例如換詞包）不會把關掉的重新打開；`shanjie_engine_set_layout` 換排列時兩個值都留在引擎裡。
- 評測 CLI：不給 `--tinylm` 就沒有重排，輸出與沒有這個功能時逐位元組相同。

## 2. 會意模型檔（SJTL）

只由 `tools/lib/export_sjtl.py` 寫、`core/src/tinylm.rs` 讀。壞檔是錯誤，不會變成半個模型；錯誤只帶種類，不帶文字（不含路徑、不含檔案內容）。

### 2.1 版本與檔頭

全部小端序。版本由 magic 與版本欄一起選，檔頭長度只由這一個選擇定出，字表起點、張量起點與總長計算都用同一個長度；檔案長度必須恰好等於計算值，檔頭不完整的檔（任何前綴長度）一律 `Format`。

| 版本 | magic | 檔頭長度 | 內容 |
|---|---|---|---|
| 1 | `SJTL0001` | 100 | 偏移 0 magic、8 u32 版本、12 u32 權重型別（0 f32、1 int8）、16 n_layer、20 n_head、24 d、28 ctx、32 V（皆 u32）；36 聊天 α、44 聊天 τ、52 書面 α、60 書面 τ（f64）；68 起 32 bytes：調 α、τ 時用的 n-gram 模型（`bigram.sjlm`）的 SHA-256。δ 當 0 |
| 2 | `SJTL0002` | 116 | 前 100 bytes 同版本 1（magic、版本欄不同），偏移 100 聊天 δ、108 書面 δ（f64） |
| 3 | `SJTL0003` | 212 | 同版本 2，之後四組 f64 (α, τ, δ)：116 聊天保守、140 聊天積極、164 書面保守、188 書面積極；標準組是偏移 36–60 與 100、108 |
| 4 | `SJTL0004` | 244 | 同版本 3，偏移 212 起 32 bytes：調參時用的 Kneser–Ney 側檔（`kn.sjkn`）的 SHA-256；全 0 表示調參時沒開 KN |
| 5 | `SJTL0005` | 248 | 同版本 4，偏移 244 一個 u32：宣告的前文長度 L（字元數，1 ≤ L ≤ ctx − 2，越界拒絕載入）。版本 1 到 4 沒有宣告 |
| 6 | `SJTL0006` | 256 | 同版本 5，偏移 248 一個 u32：格式旗標（bit 0＝邊界格式，其他位元必須是 0，否則拒絕載入）；偏移 252 一個 u32：政策鍵的門檻 K（漢字數；bit 0 為 1 時 1 ≤ K ≤ ctx − 2，bit 0 為 0 時必須是 0；越界拒絕載入）。bit 0 為 1 時字表只有 V − 4 個碼位，id V − 1 是 `[SEP]`（不在碼位清單裡）；bit 0 為 0 時字表同版本 5 |
| 7 | `SJTL0007` | 256 | 同版本 6 256 位元組版面（magic `SJTL0007`、版本 7），偏移 248 格式旗標**必須為 3**（bit 0 `[SEP]` ＋ bit 1 `[EOS]`，其他任何值一律拒絕載入），偏移 252 政策鍵門檻 K（1 ≤ K ≤ ctx − 2，越界拒絕載入）。字表有 V − 5 個碼位（要求 V ≥ 5），id V − 2 是 `[SEP]`、id V − 1 是 `[EOS]`（兩者皆不在碼位清單裡）；`[EOS]` 權重固定為 1.0（標準生成式對數似然） |

檔頭之後：字表 (V − 3) 個 u32 Unicode 碼位（id 3 起；id 0、1、2 是 PAD、UNK、BOS；版本 6 的邊界格式是 V − 4 個，id V − 1 是 `[SEP]`；版本 7 是 V − 5 個，id V − 2 是 `[SEP]`、id V − 1 是 `[EOS]`）；再來是張量，順序固定：`emb`(V, d)、`pos`(ctx, d)、`lnf_w`(d)、`lnf_b`(d)，然後每層依序 `ln1_w`、`ln1_b`、`qkv_w`(d, 3d)、`qkv_b`、`proj_w`(d, d)、`proj_b`、`ln2_w`、`ln2_b`、`fc1_w`(d, 4d)、`fc1_b`、`fc2_w`(4d, d)、`fc2_b`。二維矩陣：f32 型別照原樣，int8 型別是每列 int8 加一個 f32 縮放（每列對稱量化，縮放 = max(|列|, 1e-12) / 127，還原為 `q as f32 * scale`）；一維向量一律 f32。

融合參數三組依 `RerankLevel`（0 保守、1 標準、2 積極）取用：版本 3 以上各有自己的值；版本 1、2 三個等級都用標準組。每一組都過同一個檢查（`valid_params`）：α 有限、τ 不是 NaN（可以是 +∞，等於沒有門檻）、δ ∈ [0, 1000]（`MAX_DELTA`；−0.0 視同 0）；任何一組不合法整個檔拒絕。取參數的方法：`TinyLm::params(profile, level)`；`alpha_tau_delta(profile)` 是標準組。

出貨的會意 SJ-SR-10-31M 是版本 6：8 層、寬 512、8 頭、ctx 64、字表 10,378 個 id（含 `[SEP]`）、int8，30,927,424 bytes；邊界格式（旗標 bit 0 為 1），宣告的前文長度 L 是 62、政策鍵的門檻 K 是 4（見 5.2）。上一版 SJ-SR-8-15M 是版本 4（6 層、寬 384、6 頭、字表 10,351 個 id，14,886,880 bytes），沒有宣告前文長度。

### 2.2 讀檔檢查

- `TinyLm::load` 與 `load_paired` 只接受一般檔案，採載入期暫時映射驗證後即轉為 `BlockFile` 的 0-VMA 路線（`core/src/mmap.rs::open_regular_file`＋`TempMapped::from_open_file`，與所有其他隨附二進位資產一致，見 `docs/spec/models.md` §2.2）：開檔一次（Unix 用 `O_NONBLOCK`，所以 FIFO 不會卡住；沿用既有開檔旗標、不加 `O_NOFOLLOW`，開發 checkout 的模型檔是連結），再檢查同一個 handle（一般檔案；Windows 另要 `FILE_TYPE_DISK`），長度先以 64 位元判斷：0 byte、超過 `MAX_FILE`（64 MiB）或超過 `isize::MAX` 都拒絕（32 位元平台不會把長度截斷），Windows 照檢查過的長度建立暫時映射。不是一般檔案或映射失敗回 `Io`，空檔與超過上限回 `Format`。檔頭、詞表、權重與縮放檢查（及 `load_paired` 的 `file_sha` 計算）全在內層詞法作用域的 `&TempMapped` 上完成後立刻解除映射（確保 `TempMapped` 於任何正常或錯誤路徑上皆嚴格早於 `File` 釋放，回傳時殘留 0 個持久 `mmap` VMA），再以同一已開 `File` handle 封裝成 `SjtlBytes::File(BlockFile)`（記憶體優先）。速度優先（`docs/spec/c-abi.md` §5.6）時改走 `TinyLm::load_paired_mode`：以 `StagedMapped::open_bounded` 映射，同一組檢查與 `file_sha` 在這份映射上做完後 `seal()` 成 `Mapped` 存為 `SjtlBytes::Map`，模型存活期間常駐、不再依路徑重開；int8 矩陣直接從映射讀（Apple 上每個矩陣一塊 `PurgeableSlab`，用時還原並釘住、用完標成可清除；其他平台直接對映射的 int8 運算），不建 `WeightScratchSlot`，出貨模型的分數和記憶體優先逐位元相同（例外見下面 Apple 那一條）。記憶體優先時，推論時 int8 權重經 `BlockFile::read_direct_exact_at` 直接定位串流讀取（繞過 `BlockCache`，不沖掉熱詞庫／n-gram／預測頁）；檔案在載入與使用期間不可原地改寫或截斷（載入期暫時映射會觸發 SIGBUS，轉為 `BlockFile` 後遭外部截斷會以無路徑訊息 `IO_PANIC_MSG` fail closed 並由 C ABI 攔截回傳碼 4，見 `docs/spec/models.md` §2.2；安裝與更新都是整包換名或先停常駐程序）。`TinyLm::parse(&[u8])` 複製一份位元組給模型（`SjtlBytes::Mem` 越界同樣以 `IO_PANIC_MSG` fail closed）。
- 檔頭上限（讓前向計算的配置有上界）：V ≤ 65,536、ctx ≤ 1,024、d ≤ 2,048、n_layer ≤ 64；另要求權重型別 ≤ 1、n_layer 與 n_head 不為 0、d 能被 n_head 整除、ctx ≥ 2、V ≥ 3。檔案應有的長度以 64 位元、每一步檢查溢位地算，再和檔長比（32 位元平台上不會繞回一個小數字而讓短檔通過）。
- 字表碼位必須是合法 Unicode 純量值且不重複；f32 權重必須是有限值；int8 矩陣每列的縮放必須有限且乘上 128 仍有限（int8 最小值是 -128；只看 127 時，接近 `f32::MAX / 127` 的縮放會把 -128 還原成 -inf），所以任何 int8 值還原後都有限。一維向量、位置嵌入與所有縮放都以 `from_le_bytes` 複製到堆積（約 0.5 MiB），不把檔案位元組轉型成 `&[f32]`（不必對齊）。
- 每一個矩陣乘法前，三個矩陣的長度前提用 `assert!` 檢查（release 也檢查；用 `checked_mul`，乘積溢位也擋）：Accelerate 的呼叫用原始指標，可攜路徑的向量版用未對齊的載入與儲存，都靠這個前提。int8 的 `b` 另外檢查縮放的個數（每個存放的列一個：轉置時 n、否則 k）。

### 2.3 配對

`TinyLm::load_paired(path, lm)` 是引擎與評測 CLI 唯一的載入入口：

- 檔頭記的 n-gram SHA-256 必須等於載入的 `bigram.sjlm`（`OtherNgram`）。
- Kneser–Ney 側檔：檔頭記的雜湊必須等於 `lm` 載入的側檔的完整 32 bytes；檔頭全 0（或版本 1 到 3）時 `lm` 不可有側檔。三種不合各有自己的錯誤（`KnPairing::TunedWithout`、`OtherSideFile`、`TunedWith`），因為各需要不同的處理。「載入」指模型旁的側檔，與書面設定實際用不用它無關。
- 這只是配對檢查，不是對 `.sjtl` 本身的完整性檢查。`file_sha256()` 是 `load_paired` 剛解析的那一份位元組的 SHA-256：在內部 `load_file_with_backend(path, true, …)` 裡對載入期暫時映射 `&TempMapped` 於解除映射之前原地算完（開檔一次，雜湊的就是解析的那個檔；不另複製整個檔，解除映射後同一個 handle 轉成 `BlockFile`，不留持久映射），字串留在 `TinyLm`；用 `parse` 或 `load` 得到的模型此欄為空。
- 載入雜湊的取捨：載入時算一次雜湊，是因為常談的配對（4.3）要認出「量這些格時用的那一份檔」；代價是每次建引擎多讀一遍整個檔；雜湊的運算在有 SHA-256 指令的 CPU 上用那組指令（`core/src/sha256_hw.rs`，`docs/spec/unsafe.md`）。

換 n-gram 模型（`load_lm`、`set_lm` 成功）時引擎丟掉小模型（它記的是前一個 n-gram 的雜湊）；常談表不丟。

### 2.4 模型與前向

模型是 `tools/lib/tinylm.py` 的 `NumpyLM`：pre-LN 解碼器、輸入與輸出共用嵌入、學得的位置嵌入、GELU（tanh 形式，常數 0.7978845608028654 與 0.044715）、因果遮罩、LayerNorm eps 1e-5，f32 計算。

- Apple 平台（macOS；iOS 在 CI 只檢查編譯，測試只在本機模擬器跑）的矩陣乘法走 Accelerate（`cblas_sgemm`；tanh、exp 用 vForce；條件是 `target_vendor = "apple"`，核心單元測試斷言這些平台的預設後端是 Accelerate），其他平台走可攜路徑（`Backend::Plain`，純 Rust）；兩者的 LL 差小於 1e-5（核心單元測試用隨機權重斷言）。核心除了 Windows 上的 `windows-sys` 沒有外部 crate 相依。`macos/Package.swift` 的 `ShanjieKit` 因此連結 Accelerate framework（Rust 的 `#[link(kind = "framework")]` 不會帶進靜態庫）。
  - Apple 平台上 logits 有兩條路徑（模型載入時以 `sysctlbyname` 檢查 `FEAT_SME`、`FEAT_SME2` 與 `SVL = 64` 位元組並快取於 `OnceLock`；跨平台方法 `TinyLm::logits_backend()` 回傳 `LogitsBackend::Sme`、`RouteA` 或 `Plain`，不進 C ABI）：在具 ARM SME／SME2 的 macOS aarch64 機器（M4 起）上走自寫固定順序（`p = 0..K-1` 順序融合乘加、`core::arch::global_asm!`）SME kernel，其餘 Apple 機器（M1–M3、iOS 等）走路線 A（`gemm(Backend::Accelerate, ...)` 在 `m = 1` 時補一列零湊成 2 列呼叫 `cblas_sgemm` 再取第一列）。改寫的原因是 Accelerate 的 `cblas_sgemm` 在輸出有一維是 1 時會改走 `cblas_sgemv` 而改變累加順序；SME kernel 與現行 Accelerate 在 `m ≥ 2` 的輸出逐位元組相同為實測結果、由常駐單元測試守門。`qkv`、`proj`、`fc1`、`fc2` 在所有 Apple 機器上都一律走 Accelerate（經路線 A 的 `m = 1` 補列）。
  - 非 SME Apple 目標的分列不變量（`NON_SME_MAX_M = 16`，#401）：在無 SME 的 Apple 目標（macOS aarch64 上 `!tinylm_sme::sme_available()` 的 M1–M3，以及 iOS、macOS x86-64）執行 `gemm(Backend::Accelerate, ...)` 時，若 `m > 16`，會沿列方向把 `a` 與 `c` 切成每塊最多 16 列（`chunk_m = min(m − row, 16)`）的子切片逐塊呼叫 `cblas_sgemm`（涵蓋 `qkv`、`proj`、`fc1`、`fc2` 與路線 A `emb`）；凡單列塊（含 `m = 1` 以及分塊後 `m mod 16 = 1` 的尾塊，如 `m = 17、33、65`），都在進入訊號遮罩與單執行緒臨界區之前配置 2 列暫存緩衝區、補一列零湊成 `m = 2` 呼叫後回寫（無單列塊時零配置）。藉此保證非 SME 路徑每次呼叫 `cblas_sgemm` 的列數嚴格落在 `2..=16`，避開 macOS 27 上 M1／M1 Pro 對 `d = 512` `fc1`（`K = 512、N = 2048、trans_b = false`）在 `m ≤ 16` 與 `m ≥ 17` 之間切換浮點累加順序的差異。整次 `gemm` 只在最外層進入一次 `with_signals_blocked` 與 `with_blas_single_threaded`，不因分塊重複切換。具 SME 的 macOS aarch64 機器（M4–M6）完全不經分塊，`m ≥ 2` 維持單次未分塊 `cblas_sgemm` 呼叫（零額外開銷、0 ULP 變化）。由常駐測試 `item_e_probe_accelerate_is_row_count_independent`（含 `m = 1、65`、尾列位置 `lo = 16、m − 1` 與 `emb`）與 `issue_401_non_sme_row_tiling_matches_untiled_bit_for_bit`（以執行緒區域守衛 `ForceNonSmeTileGuard` 在 SME 機器核對與未分塊結果 0 ULP 相等，並在所有 Apple 目標核對列數無關性及單次遮罩／單執行緒還原）守門。
  - Apple 平台每次呼叫自寫 SME kernel、Accelerate `cblas_sgemm` 與 vForce `vvtanhf`／`vvexpf` 前後，皆以 `pthread_sigmask`（`SIG_BLOCK` 取舊遮罩、`SIG_SETMASK` 還原）遮蔽可捕捉的非同步訊號（排除同步逐執行緒訊號），避免 XNU 在訊號返回時截斷 SME 的 Z 暫存器高位；`cblas_sgemm` 呼叫點並於同一閉包內以 `BLASGetThreading`／`BLASSetThreading(BLAS_THREADING_SINGLE_THREADED)`（`<vecLib/thread_api.h>`）強制逐執行緒單執行緒並於離開時還原（避免 Accelerate 分出未受呼叫端訊號遮罩涵蓋的 GCD workqueue 輔助執行緒）。這兩個函式是 macOS 15／iOS 18 才有的，以 `dlsym(RTLD_DEFAULT, …)` 在第一次用到時查找、快取在 `OnceLock`，不強連結，所以不拉高 Apple 目標的載入下限；查不到（macOS 14）就略過切換，`cblas_sgemm` 照 Accelerate 自己的執行緒安排，大矩陣可能落到遮罩之外的輔助執行緒上。macOS 上這不會讓 SME 狀態失去遮蔽：有 SME 的 Mac 出廠就是 macOS 15 以上，不能裝更舊的系統（推論，未實測）。
- **可攜路徑的矩陣乘法**（`tinylm.rs` 的 `gemm_kernel`）在每一種 CPU、每一個平台算出逐位元相同的結果：
  - 不轉置的乘法（各層的線性層）：`c[i][j]` 依 `p = 0, 1, …` 的順序各加一次 `a[i][p] * b[p][j]`，乘與加分開做。
  - 轉置的乘法（logits：每個位置對整張嵌入表做內積；向量化之前是單一累加，所以可攜路徑的 LL 和那之前的版本差在 10⁻⁵ 以內、不逐位元相同，同一份 200 列上三種機器量到最大 8.0～9.7×10⁻⁶，選字相同）：內積用 16 個部分和（第 `q` 個元素加進第 `q mod 16` 個），整塊 16 個之後依 16 → 8 → 4 → 2 → 1 合併（第 `l + 一半` 個加進第 `l` 個），不滿 16 個的尾段依序另外加總、最後加上去。
  - 核心函式四份：純量參考實作（沒有 AVX2 的 x86-64、aarch64 的 Windows、32 位元的 x86、不帶 NEON 的 aarch64 建置；由編譯器用基線指令集向量化）、AVX2、AVX-512F、NEON。x86-64 上每次呼叫用標準函式庫的執行期偵測選一份（有 AVX-512F 用它，否則有 AVX2 用它，否則純量）。NEON 那一份的條件在編譯期：`target_arch = "aarch64"`、建置的目標指令集含 `neon`、而且不是 Windows；條件成立的建置一律用它，不做執行期偵測（NEON 在這些目標是基線，條件不成立的建置裡沒有這一份）。aarch64 的 Windows 留在純量：這個目標在 CI 只有建置、沒有執行測試，沒執行過的手寫核心不給它用。路徑只在這裡選，沒有公開的選擇、不讀環境變數。向量版只改一個指令處理幾個元素，不改任何一個元素上運算的順序。向量版另外照快取分塊：不轉置的乘法把 `b` 每 4 列一塊、整批 `c` 的列輪流取同一塊（列是從頭讀到尾）；轉置的乘法把 `b` 每 32 列一塊、每一列 `a` 輪流對這一塊做內積。分塊也只改讀取的順序。在一台 i5-12600K（AVX2）上，評測 CLI 單一程序解 200 列（聊天設定、開著重排）從 40.8 秒降到 11.3 秒，重排 p50 從 187 ms 降到 45 ms；用 FMA 的試作沒有量到差別。在一台 Apple M6 上的 aarch64 Linux 虛擬機（4 執行緒）裡，NEON 那一份讓 236 次重排的 p95 從 231 ms 降到 133 ms、p50 從 175 ms 降到 101 ms（新舊交錯量 3 輪，同一份各輪的 p95 相差 3 ms 以內），每鍵 p95 不變（約 2.5 ms），送出的文字相同。
  - 不用 FMA：它把乘與加合成一次捨入，結果和分開做不同，沒有 FMA 的 CPU 算不出同一個值。換來的是每台電腦的分數與選字相同，CI 的 Linux 對 Windows 逐位元組比對也不隨 runner 的 CPU 變。
  - 向量版是安全的 `#[target_feature]` 函式（用到沒有啟用的指令集編不過；NEON 的指令即使是基線也要這個標記才能呼叫）；`unsafe` 只有分派處的呼叫，以及對長度剛好的切片區塊做的未對齊載入與儲存；尾段用純量。NEON 那一份的載入與儲存只經兩個以 `[f32; 4]` 為參數的函式（`vld1q_f32`、`vst1q_f32`），區塊由 `as_chunks` 取；乘與加用 `vmulq_f32`、`vaddq_f32`，內積的 16 個部分和放在四個暫存器裡、照定義的順序合併，不用跨通道的歸約指令。
  - 驗證：`tinylm::tests::kernels_agree_bit_for_bit`（這台 CPU 有的每一份核心函式對純量參考實作逐位元相同；不轉置的乘法另對向量化之前的寫法逐位元相同；矩陣放在較大緩衝區的中段，兩側放 NaN 與固定的位元型樣，抓越界的讀寫；印出跑了哪幾份）、`an_empty_dot_adds_positive_zero`、四個長度不符的 `should_panic`。測的尺寸含除以 4 的每一種餘數與除以 16 餘 4、12 的長度（NEON 的寬度與內積的區塊）。NEON 那一份在 macOS 的 aarch64（本機與 CI）會實際執行；Linux 的 aarch64 在 CI 沒有 runner，合併前在本機的虛擬機跑過同一組測試。i686 與 aarch64 的 Windows 在 CI 只有建置、沒有跑測試，走的是純量參考實作。
- **int8 權重 0-VMA 統一定位串流（模式 A，`SjtlBytes::File(BlockFile)`＋`WeightScratchSlot`）**（出貨模型的 34 個矩陣存成 int8 加每列一個縮放；記憶體優先（預設）時全平台不持有 29.5 MiB 持久 `tinylm.sjtl` `mmap` VMA 及 Apple 33 塊逐矩陣 `PurgeableSlab`；速度優先時改回兩者，見 `docs/spec/c-abi.md` §5.6）。還原的值永遠是 `(q as i8 as f32) * scale`，每個元素算一次、不併進別的乘法，所以和展開後的 f32 矩陣逐位元相同。
  - **0-VMA 檔讀取**：`tinylm.sjtl` 載入期以 `open_regular_file`＋內層作用域 `TempMapped::from_open_file` 完成 SHA-256 與標頭／縮放驗證後立刻解除映射，將同一已開 `File` 存為 `SjtlBytes::File(BlockFile)`；推論時一律經 `read_direct_exact_at` 直接定位 I/O 讀取（繞過行程內 4 KiB `BlockCache`，不沖掉熱 n-gram／詞庫／預測頁；遇外部截斷或 `SjtlBytes::Mem` 越界皆以固定無路徑 `IO_PANIC_MSG` fail closed 並由 C ABI 攔為碼 4）。
  - **代價：每次重排多了讀權重的時間**。權重不再常駐映射，每趟前向都要把用到的 int8 切片讀進 `WeightScratchSlot`。在 Apple M6 MacBook Pro 上與改動前（權重常駐映射）三輪新舊交錯、單執行緒量（每格跑前 1 分鐘負載 1.6–2.9、跑後 ≤ 3.4，熱節流無警示；取三輪中位數）：dev302 聊天（每輪 236 次重排）p50 8.8 → 13.6 ms、p95 11.1 → 16.6 ms；64 字前文集（每輪 2,402 次）p50 17.0 → 21.1 ms、p95 22.0 → 26.6 ms，每次重排約多 4–5 ms；兩邊選字結果逐位元組相同。正式數字待 EC2 mac2 新舊交錯量。重排是非同步工作，不在按鍵路徑上（每鍵延遲不受影響），變慢的是語意校正換上結果的時間。
  - **可重用權重串流槽 `WeightScratchSlot`**（與 `ScratchSlot` 同架構：`Mutex<Option<WeightScratch>>`＋`drop_on_return: AtomicBool`，不實作 `Debug`，非阻塞 `try_lock`，鎖中毒重設 `*g = None`＋`clear_poison()`，由 `TinyLm::trim_memory()` 以 `drop_or_arm()` 立即回收）：包含 `q_buf`（Unix 採 `AnonBuf<u8>` 以於 `trim_memory()` 時立即 `munmap` 避開 macOS `xzone_malloc` Deferred Reclaim，非 Unix 採 `Vec<u8>`）與 Apple 專用的 `w_f32`（`AnonBuf<f32>`／`Vec<f32>`）。容量依 `ensure_len(need)`＋`checked_mul` 動態擴充（支援任意合法 `.sjtl` 至 `MAX_D = 2_048`，出貨 `d = 512` 峰值為 1.00 MiB Q8＋1.00 MiB f32 on Apple、1.00 MiB Q8 on Windows／Linux；Apple 的 `w_f32` 一次只還原一塊、至多 `W_F32_BLOCK_BYTES`＝1 MiB，切不出整除的塊寬時整個矩陣一次還原，見下一條），**僅存放靜態唯讀模型權重切片**，絕不存放使用者推導激發值或 logits（`docs/spec/privacy.md` §5.2）。嵌入查表（`emb_row`）只以定位 I/O 讀該列 `d` 位元組（`d ≤ 512` 走堆疊 `[0u8; 512]` 快路徑）。
  - 可攜路徑（`Backend::Plain`，Windows／Linux）：不轉置乘法將矩陣讀入 `ws.q_buf` 後交由原封不動的 `gemm_q8`／`rowpool::gemm_q8`（逐位元相同）；轉置 logits 乘法以 `per` 列對齊分塊（`chunk_rows = ((512 << 10) / k.max(1)).clamp(per, 1024)` 向下對齊至 `per = (32_768 / k.max(1)).clamp(1, 32)` 倍數）串流讀入 `ws.q_buf`，每 `per` 列還原一次並直接對 `c[i * n + r0..r1]` 跑 `gemm_kernel`（0 `c_chunk` 配置、逐位元相同）。
  - Apple（`Backend::Accelerate` — 記憶體優先時 macOS 與 iOS 統一串流，不用原 B1 33 塊逐矩陣 `PurgeableSlab`；速度優先時各矩陣整個還原進自己的 `PurgeableSlab`，每個乘法整個矩陣一次乘。出貨模型的各塊和整個矩陣逐位元相同（下面的 `column_blocks_match_the_whole_matrix_bit_for_bit`），所以兩種模式對出貨模型的分數相同；會分塊而且塊和整個矩陣不同的形狀（例如 `d = 768` 合成模型在 M1 上），兩種模式的分數可以不同；slab 的 Mach 呼叫失敗（`purgeable_stats().fallbacks`）時，那一次乘法改走可攜核心直接讀映射的 int8，分數也可以差在最後幾位。直接從 slab 讀欄塊（`ldb` = 整列寬）在 M1 的 CI runner 上和記憶體優先的連續塊捨入不同，複製成連續塊又每次多一份複製，所以速度優先不分塊）：各線性層（`qkv`、`proj`、`fc1`、`fc2`）將 Q8 整個矩陣讀入 `ws.q_buf`，再由 `mul_cols`（int8 經 `mul_q8_cols`）按欄分塊還原進 `ws.w_f32`（`col_block`：整列寬放得進 1 MiB f32 就一塊；否則取放得進 1 MiB、能整除 `n`、是 16 的倍數且至少 64 欄的最寬塊，所以每塊同寬、沒有窄尾塊；找不到就整個矩陣一次還原。出貨模型 `qkv`、`fc1` 每塊 512 欄、`proj` 一塊、`fc2` 每塊 128 欄），每塊以 `ldb` = 塊寬、`ldc` = 整列寬直接寫進輸出的那幾欄，呼叫同一個 `cblas_sgemm`（含非 SME 的 16 列分塊與單列補列；`sgemm_accelerate`）。f32 矩陣（`Weights::F32`，例如合成測試的反量化模型）在 Apple 也走同一條 `mul_cols`、用同樣的塊寬（要分塊時逐欄複製進 `ws.w_f32`；不分塊時直接拿常駐的列呼叫同一個 `cblas_sgemm`，和不分塊的 int8 一樣），所以同一個模型的 int8 與 f32 兩種存法在每種晶片上都做同樣的 `cblas_sgemm` 呼叫、分數逐位元相同。分塊和整個矩陣一次乘不是同一個 `cblas_sgemm` 呼叫，Accelerate 不保證兩者的捨入相同：M1 的 CI runner 上（沒有 SME），`d = 768` 合成模型的 int8（按 288、256、64 欄分塊）與 f32 雙胞胎（整個矩陣一次乘）路線 A 分數不同，而兩者都整個矩陣一次乘的 main 在同一個測試通過；差在分塊是由此推論，那幾種寬度的乘積本身沒有直接比過。出貨模型 `d = 512` 的各塊在那台 runner 與 SME 機器上都和整個矩陣逐位元相同（0 ULP），由單元測試 `column_blocks_match_the_whole_matrix_bit_for_bit` 核對（讀當時出貨的模型，首末兩層的四種形狀、`m` = 1–130、預設路徑與強制非 SME 分塊），所以換模型時這個測試要在 M1 的 CI 上過。整個矩陣一次還原時 `fc1` 要 4 MiB f32，打字期間一直留著，所以改成分塊；SME 機器上 logits 呼叫 `tinylm_sme::gemm_q8_direct_stream` 以 `PANEL_COLS` 對齊分塊（至多 1 MiB）經 `ws.q_buf` 直接餵給原封不動的 `shanjie_sme_panel_fmopa`（0 ULP 逐位元相同）；路線 A（M1–M3／Intel／iOS）與 SME 執行期退回（`TPIDR2_EL0 != 0` 或 `rdsvl != 64`）共用 `mul_logits_route_a_stream`，每次以 `chunk_n = ((1 << 20) / (k.max(1) * 4)).clamp(1, 512)` 欄串流讀入 `ws.q_buf`→`ws.w_f32`（f32 的 `emb` 用同樣的塊直接切），並以嚴格局部（不進 `WeightScratchSlot`、函式返回前釋放）的 `c_chunk` 做複製進出保存 `c += a · b^T`（`beta = 1.0`）語意（避免退回時配置 20.3 MiB 整表緩衝）。路線 A 與 Plain 的 0 ULP 相等只量到最後一塊夠寬的情形：出貨模型（`d = 512`、`V = 10378`）每塊 512 欄、最後一塊 138 欄，`mode_a_mul_logits_zero_ulp_parity_zero_and_nonzero_c` 以 `V = 2186`（同樣 138 欄的尾塊，SME 也讀到第二塊）核對；最後一塊只有幾欄時結果會差（M6 上 `V = 2051`、尾塊 3 欄差 2–5 ULP；原因沒有查明），換模型時要重量。`TinyLm::purgeable_stats()` 保留 logits 分派計數（`logits_sme`、`logits_sme_fallback`、`logits_route_a`），舊 B1 逐矩陣 slab 欄位於模式 A 固定為 0。匿名記憶體、不寫檔：隱私規格的「沒有其他快取」不變。
  - 記憶體優先時的 logits（轉置的 `emb` 乘法）在 SME 機器（`LogitsBackend::Sme`）上照 1 MiB 為上限的列塊串流讀 int8，每塊每 64 欄（一個 panel）：先以 NEON 16×16 位元組轉置把 64 列 int8 排成 `p` 主序的 int8 panel（`k × 64` 位元組，不足 16 的邊緣用純量；NEON 只在 streaming 模式之外執行），再交給 SME kernel：kernel 自己以 `scvtf` 把 int8 轉成 f32、乘上該欄的縮放（`whilelo` 對 `n` 遮罩，超出的欄不讀縮放），之後照同樣的 `p = 0..K-1` 順序融合乘加。每個值的還原仍是一次 `(q as f32) * scale` 的單次捨入，累加順序不變，所以分數和原本先在 Rust 裡還原成 f32 panel 再乘的做法逐位元相同（`memfirst_q8_panel_stream_matches_f32_panel_stream_bit_for_bit` 對舊做法逐位元比對，m、k、n 涵蓋 1、奇數、非 16 與非 64 的倍數與多塊）。`m = 1`（預測）走另一支只算一列的 SME kernel（不打包 `a`、每個 panel 只算該 panel 的 `n` 欄）。每個 panel 不再先清零；m ≥ 2 仍有一個 `k × 64` 的 f32 暫存，由 kernel 在 streaming 模式裡寫入還原值，m = 1 沒有這個暫存。速度優先在 slab 拿不到時退回的 `gemm_q8_direct` 也委派給同一個串流函式，所以同樣走這條；非 SME 機器不經過這裡。
  - 沒有要計分的位置（每個候選都是空字串）時直接回全 0，不跑模型、不讀權重。
- **不轉置的 int8 乘法分列給 4 條執行緒算**（LINUX-MT-2；只有 Linux 的殼打開）：
  - 做法：可攜路徑 `gemm_q8` 的不轉置乘法把 `a`、`c` 的列切成 4 段，前 3 段各 `m / 4` 列交給常駐池的 3 條工作執行緒，最後一段拿剩下的、由呼叫的執行緒自己算；`m < 16`（或有一段會是空的）時不切。每一段跑的是原封不動的單執行緒 `gemm_q8`（各自的還原暫存）。轉置的乘法（logits）不切；f32 矩陣與 Apple 的 Accelerate 路徑不經過這裡。
  - 逐位元相同的理由：不轉置的乘法裡 `c[i][j]` 只依賴 `a` 的第 i 列與整個 `b`，列與列之間沒有共用的累加，所以怎麼切、誰先算都不影響任何一個元素。守門的是 `tinylm::rowpool_tests` 的逐位元測試（m 取 1、15、16、17、31、72、263、264、1,003，出貨模型不轉置乘法的四種形狀，矩陣放在較大緩衝區的中段、兩側放 NaN 與固定位元型樣）與評測 CLI 的 `cli/tests/rerank_threads.rs`（4 條與 1 條的輸出與 rowstats 逐位元組相同）。
  - 常駐池：整個程序一份，3 條工作執行緒（堆疊 512 KiB、閒置時停在條件變數上、不 join、不設優先順序），在「設成 4」的那一刻建立：引擎經 `shanjie_engine_set_rerank_threads(e, 4)`（`docs/spec/c-abi.md` §5.3），評測 CLI 經 `--rerank-threads 4`。開不出執行緒時引擎維持 1 並回 4、之後也不再試；CLI 印錯誤並以結束碼 2 結束（不默默改成單執行緒）。
  - 預設關：核心預設 1，不讀環境變數、不看機器猜。值存在引擎上（不放在共用的模型上：`shanjie_engine_share` 出來的其他引擎不受影響），建重排工作時複製進工作，`shanjie_rerank_run` 在執行的那條執行緒上把它設成執行緒區域值、離開時還原；評測 CLI 在每條解碼執行緒的本體外面設一次。工作執行緒的值永遠是「沒有」，所以不會巢狀進池子。Apple 平台的乘法走 Accelerate，池子建了也閒著。Linux 的殼在 4 個以上的 CPU 上開（`docs/spec/linux.md` §2）；Windows 常駐程序、macOS、iOS 不開。
  - 失敗：任何一段 panic（工作執行緒的或呼叫端自己那一段），呼叫端都等所有段結束才以 panic 傳回（工作段的 panic 換成固定訊息，不帶內容），`shanjie_rerank_run` 照樣回 4、不留結果，算到一半的 `c` 不會被採用；panic 之後工作執行緒照常可用。單執行緒路徑原本只有 `debug_assert!` 的「選到的核心函式沒有跑」三處改成 `assert!`，release 也檢查（走到就是 panic、回 4，不讓只有 bias 的 `c` 被當成結果）。
  - 唯一的 `unsafe`：把一次乘法的 3 個工作放進共用佇列時，把它們的參考的生命週期延長成 `'static`。依賴的不變條件寫在 `rowpool` 那一處的 SAFETY 註解：呼叫端在 3 個工作都結束之前不返回、也不 unwind（等待的守衛先建好，放工作那一段與工作執行緒回報那一段若 unwind 就中止程序）；各段的 `c` 由 `split_at_mut` 切出、互不重疊；每個工作恰好回報一次。這個專案只有 stable 工具鏈，沒有 Miri 與 ThreadSanitizer，正確性靠這些不變條件、審查與測試（逐位元、壓力、延遲注入下「返回時工作都已停手」與晚寫哨兵、交錯、連續 panic、只影響自己的呼叫、建池失敗），不是工具證明。
  - 限制（寫在程式註解，不偵測）：池子建立之後 `fork` 出來的子程序沒有工作執行緒，在那裡算會永遠等（Linux 殼唯一的 `fork` 在建池之前、而且立刻 exec）；核心靜態連結，做成可卸載的動態函式庫又開了 4 的情況不支援。
  - 量到的數字（`linux-mt-1` 的試作，C0-2：dev302 聊天、開會意、236 次重排）：重排 p95 在 i5-12600K 的 WSL 從 109.8 降到 62.7 ms、在 Apple M6 上的 aarch64 Linux 虛擬機（4 執行緒）從 136.7 降到 75.4 ms，rowstats 逐位元組相同。重排進行中按下的鍵（LINUX-MT-2 第 3.1 步，同兩台、鍵距 0 與 20 ms 四格）：每鍵 p95 4 條減 1 條介於 −2.07 與 +0.19 ms；同一類鍵的最大值 4 條高 0.36–0.75 ms。
- **推論工作記憶體重複使用與低記憶體回收**（TLM-SCRATCH-1、`TinyLm::trim_memory`）：每個 `TinyLm` 留有兩份可重用的推論緩衝區，各是一個 `ScratchSlot`（`Mutex<Option<Scratch>>` 加上自己的 `drop_on_return` 旗標；不實作 `Debug`）：重排用的 `scratch`，與預測列專用的 `pred_scratch`（`docs/spec/prediction.md` §3.3 第 8 步，只有 `TinyLm::ll_pred_at` 借，搶不到鎖就不打分、從不建臨時 `Scratch`）。每份放六個 `ScratchBuf`：`x`、`ln`、`proj`、`rows`（`ll_batch` 與 prefix-KV 的 logits 輸入列）、`big`、`kv`（prefix-KV 前綴趟每層的 K、V），`pred_scratch` 另有預測列的跨鍵前綴快取 `PredCache`（`Option`，只有 `ll_pred_at` 建立；重排的 `scratch` 與臨時 `Scratch` 沒有 `PredCache`，但非 Apple 平台的重排 `scratch` 另有跨鍵字首樹 `tree` 與 `tree_epoch`，見下文「跨鍵留用」）：三個 `ScratchBuf`，`toks`（上一次呼叫留下的前綴 token，`f32::from_bits`，上限 `ctx`）、`kv`（它每層的 K、V，上限 `層數 × 2 × ctx × d`，每層固定步進 `ctx × d`）、`x`（它每列最後一層之後的殘差，上限 `ctx × d`），與長度 `len`、世代 `epoch`。預測列的呼叫讀留著的列而不複製，`kv` 只放這次算出來的列（每層 `2 × r_new × d`）；`pred_scratch` 的鎖中毒時取回照用，但留著的前綴不沿用（長度設為 0），所以「中毒不影響結果」照舊成立。預測列的借用（`ScratchLoan::Locked` 帶 `pred_epoch`）歸還時比照 `drop_on_return`：歸還前世代變了（或正在 panic 展開）就忘掉快取，解鎖後以 `SeqCst` 再檢查一次（`docs/spec/privacy.md` §5.2）。忘掉快取（`PredCache::forget`）是把長度設為 0，並把每個寫過的 token 格，以及上次忘掉之後寫過的 K／V 與殘差列立刻填 0；快取釋放前（`PredCache` 的 `Drop`：回收、模型釋放、panic 展開）也做同樣的事。重排與預測列計算用的工作緩衝區不填 0，留到被覆寫或回收。清除快取（`forget_pred_in`）握著鎖時遇到 `trim_memory()`，解鎖後檢查 `drop_on_return` 並補做回收；只有清除時暫存留著。在 Unix（macOS／iOS／Linux）上以 `mmap::AnonBuf<f32>`（獨佔 `MAP_PRIVATE | MAP_ANON` 按需填零匿名映射，配置失敗才退回 `Vec<f32>`）支撐，使 `Scratch` 釋放時立即 `munmap` 歸還 100% `phys_footprint`（不受 Apple `xzone_malloc` Deferred Reclaim 留存）；在非 Unix（Windows）上使用純安全 `Vec<f32>`，省略啟動期的上限 `try_reserve`（避免 Windows 將未觸碰的最壞情境容量計入 `PrivateUsage`），於 `len < need` 時按實際觸及高水位惰性 `resize(need, 0.0)` 成長。首次有實際計分位置的前向呼叫（在 `sequence()` 驗證與 SEC-11 空候選短路之後）才建立，全空候選不建立；每次呼叫 `try_lock` 一次；重排的 `scratch` 鎖已被其他執行緒持有時（例如兩個 `RerankJob` 同時跑）當次建立一份臨時 `Scratch` 用完釋放，`pred_scratch` 搶不到鎖時預測列這次不打分、不建臨時 `Scratch`；鎖中毒時取回並 `clear_poison()` 照用（所有區段使用前皆完整覆寫，中毒不影響結果）；模型丟棄時一併釋放。當系統記憶體吃緊或閒置逾時呼叫 `TinyLm::trim_memory()`（由 `Engine::trim_memory`／`shanjie_engine_trim_memory` 觸發）時，對 `scratch`、`pred_scratch` 與 `weight_scratch` 各做一次同樣的回收（`drop_or_arm`）：先以 `SeqCst` 設下該份的 `drop_on_return` 再做非阻塞 `try_lock()`：搶到鎖（含中毒回收＋`clear_poison()`）就直接設為 `None` 並清旗標，若正被推論借用中則由對應 `Loan::drop` 於歸還前及解鎖後以 `SeqCst` 重檢並釋放（`Drop` 內無任何 `unwrap`/`expect`，確保 unwind 安全）。建立時對所有容量乘法做 `checked_mul`：Unix 以可失敗配置 `AnonBuf::try_new_zeroed` 預留上限（失敗則回退 `Vec::new()` 按需成長，避免極端合法 `.sjtl` 標頭在 32 位元目標觸發 `handle_alloc_error` abort），非 Unix（Windows）則以空 `Vec::new()` 起步、按需成長：列數上限 `BATCH × ctx`，打分列數上限 `BATCH × (ctx − 1)`，`x`／`ln`／`proj` 上限 `列數上限 × d`，`rows` 上限 `打分列數上限 × d`，`big` 上限 `max(12 × 列數上限 × d, 打分列數上限 × V)`，`kv` 上限 `層數 × 2 × 列數上限 × d`。每次呼叫依當次實際列數 `rows`／`r_pre` 緊密切片（`big` 於前向階段切為 `[qkv 3rd + att rd │ fc1 4rd │ tanh 4rd]`，GELU 的 `u` 重用第一段；logits 階段整段作 `logits`；`kv` 依 `li × 2 × r_pre × d` 緊密排列，不按上限步進），透過 `ensure_len` 單調推進高水位（Unix 靠核心按需填零、非 Unix 只在 `len < need` 時 `resize(need, 0.0)`），讓高水位以外的實體頁永不觸碰、不計入 footprint；超過上限的呼叫會自動長大並照常完成。各緩衝區使用前逐一覆寫（`bias_rows_into`、`layer_norm_into`、`att`/`logits` 填 0、`rows` 以顯式位移游標寫入並斷言寫滿），運算與順序不變，與每次重配逐位元相同；殘留與隱私邊界見 `docs/spec/privacy.md` §5.2。 速度優先（`docs/spec/c-abi.md` §5.6）的 `trim_memory` 一樣丟 `scratch` 與 `pred_scratch`，另把每塊沒被借用的權重 slab 標成 `VM_PURGABLE_EMPTY`（Apple，頁立刻還給系統，下次用到再還原），不解除映射（進行中的重排與預測持有映射的切片）；這個模式不建 `WeightScratchSlot`。
- **批次與重排前向**（`ll_batch` 與 `rerank_ll`）：
  - `ll_many`／`ll_many_with` 對外語意不變，每批最多 `BATCH`（8）個候選，右側補 PAD；因果遮罩讓 PAD 不影響前面的位置（`ll_batch`）。
  - Apple 的 `rerank_ll` 呼叫 `rerank_ll_with`。這條路徑依 `sequence(k, c)` 截斷後的實際前文鍵 `k_eff`（`[BOS] + k_eff`）分組；若所有組都只有單一候選、在 Apple `Backend::Accelerate`（SME 與路線 A 兩條路徑的 `qkv`、`proj`、`fc1`、`fc2` 皆使用 Accelerate `cblas_sgemm`）下 `d < APPLE_PREFIX_KV_MIN_D`（512），或滿足短前文條件 `saved < MIN_SAVED_PREFIX_ROWS`（32；所有後端皆適用，三者為「或」關係，任一成立就走 `ll_batch`）時，整次呼叫直接走現行 `ll_batch`，不做前綴／後綴與共用首字 logits 拆分（候選不超過 `ONE_PASS_MAX`＝9 個時一趟 `ll_batch`，更多時照 `BATCH`＝8 分批；9 是預測列一個起點最多的詞數，避免為第 9 個多讀一趟權重）。存在共用前文組且前述條件皆不成立（含無維度限制但仍受短前文條件約束的 `Backend::Plain`）時，將所有組的前綴緊密拼接成一趟前向並把本次呼叫每層每個前綴位置的 K、V 寫入 `Scratch.kv`（這條重排路徑的 K、V **數值**不跨呼叫快取，每次呼叫皆重新計算覆寫當次 `[0..need]`，僅底層緩衝區（Unix 為 `AnonBuf<f32>`、非 Unix 為 `Vec<f32>`）由 `Scratch` 留用；算完的整段分數則會留給下一個工作，見 6.3），再將所有非空候選的後綴除最後一個 token 外（每個候選 `suf_len − 1` 列：最後一個 token 的列只進它自己的 attention，第三趟的 logits 不讀它，所以不算；所有候選的後綴都只有一個 token——例如版本 1–6 或預測列的單字候選；版本 7 重排的單字候選含 `[EOS]`、`suf_len = 2` 會產出 1 列——時 `r_suf == 0`，整段後綴趟跳過）緊密拼接成一趟前向，於 attention 中依 `tj = 0..=ti` 由小到大先讀前綴 K、V 再讀自身後綴 K、V。
  - 同一組預測第一個候選字的位置（`p = st - 1`，前綴最後一列）與各候選剩餘後綴位置合併進單一次 logits 乘法，其中前綴最後一列的 `max`、`exp` 與 f64 加總每組只算一次，各候選各自取第一個字的 logit。
  - 每層每個線性矩陣在一次 `rerank_ll_with` 呼叫中至多讀兩趟（前綴與後綴各一趟；Apple 上每趟依上面的塊寬分成幾次 `cblas_sgemm`），嵌入表 logits 1 次，皆共用單一 `WeightScratchSlot`（無巢狀鎖）。
  - **跨鍵留用**（`Backend::Plain`，`core/src/tinylm/rerank_tree.rs`）：非 Apple 平台的 `rerank_ll` 在整段分數未命中時（§6.3）走 `rerank_ll_kept`，將 `sequence(k, c)` 的 token 從 `[BOS]` 到倒數第二個排成字首樹。每個節點保留各層 K、V、最後一層 LayerNorm 的輸出列與查過的下一個 token 的對數機率。只為缺的節點做前向，缺一個或多個目標的節點各算一列 logits。版本 7 的非空候選用末字那一列預測 `[EOS]`，計入其對數機率。`[EOS]` 自己不需要一列。前文截長改變時只沿用從根開始仍相同的部分。
  - 樹位於重排的 `Scratch::tree`，節點保留最近 4 次樹打分用過的列。新舊節點合計超過 128 個時，計算前只留本次使用的節點。單次超過時算完再截到前 128 個（出貨模型每列 K、V 與輸出共約 34 KiB）。節點查過的下一個 token 隨節點保留。搶不到鎖時使用臨時緩衝區，這次的樹隨之釋放。清除時機見 `docs/spec/privacy.md` §5.2。
  - 逐位元組依據：可攜路徑（`Backend::Plain`）與 Apple（`d ≥ 512` 含出貨模型時，`qkv`、`proj`、`fc1`、`fc2` 經路線 A 補列、非 SME Apple 目標另經 `NON_SME_MAX_M = 16` 分列與單列尾塊補列、vForce `vvtanhf`／`vvexpf`、logits 經 SME kernel 或路線 A）每一列的輸出皆與批次列數無關，且 LayerNorm、attention 加總順序、GELU 與殘差順序不變，故與逐候選路徑逐位元組相同；對 `d ≥ 512` 的模型（含出貨模型），Apple 上同一個 `(k, c)` 不論批次組成皆給出相同分數，而小於 512 的模型在 Accelerate 上仍有小矩陣累加順序切換（M6 上 `d ≤ 96`、M1 上 `d = 256` 的 `fc1`），不在保證範圍（與共用前文實作之前相同；`ll_many`／`ll_many_with` 語意不變）。
  - 以下兩個門檻只用於 `shared_prefix_ll`。非 Apple 平台重排走字首樹，不經這兩個門檻。預測列有前綴快取時只受 Apple 小模型條件限制。
  - Apple 小模型條件（`APPLE_PREFIX_KV_MIN_D = 512`）：僅限 Apple `Backend::Accelerate`（含 SME 與路線 A），`d < 512` 一律退回 `ll_batch`；`Backend::Plain`（非 Apple 及 Apple 上強制 Plain 的測試）不受此限，所有 `d` 皆走共用前文路徑（仍受短前文條件約束）。實測依據（M6、macOS 27.0，多執行緒與 `BLASSetThreading` 單執行緒結果相同）：Accelerate `cblas_sgemm` 對小矩陣（`d = 16` 於 `m < 16`、`d = 32` 於 `m ≤ 11`、`d = 64` 於 `m·k·n ≤ 24,576`、`d = 96` `proj` 於 `m = 2`）會切換至累加順序不同的微核心（誤差可達 4,235 ULP），使前綴趟僅 2–4 列時與現行批次路徑不同；較大模型實測範圍：`d = 128` 各形狀（`proj`／`qkv`／`fc1`／`fc2` 與 `V = 120`、`256` 之 `logits`）實測 `m = 2–128` 為單一等價類（0 ULP）；`d = 256`、`d = 384` 實測 `proj` 於 `m = 2–600` 為單一等價類（0 ULP）；`d = 512`（出貨模型）全形狀實測（線性層 `m = 2–1024`、`logits` `m = 2–128`）皆為單一等價類（0 ULP）。GitHub macOS runner（Apple M1、路線 A，多執行緒與單執行緒相同）上，`d = 256` 的 `fc1`（`K = 256`、`N = 1024`、`trans_b = false`）於 `m = 2–16` 與較大 `m` 的 16 列尾塊改走另一個微核心（59／1024 個元素不同、最多 50 ULP）；`d = 128`、`384`、`512` 量過的形狀與 `d = 256` 其他形狀在 M1 上皆為同一類；`d = 512` 全部五個形狀在 M1 與 M6 兩代晶片皆實測單一等價類、列位置不變，出貨模型在 M1 跑 `dev302` 全部 236 列 0 差異；小於 512 的維度至少有一代晶片未完整實測，故門檻取 `512`，出貨模型（`d = 512`）照常走共用路徑。
  - 短前文條件（`MIN_SAVED_PREFIX_ROWS = 32`）：共用路徑省下的前綴列數 `saved = Σ_組 (組內候選數 − 1) × 該組前綴長度`（前綴長度含 `[BOS]`、採截斷後的 `k_eff`）；當 `saved < 32` 時整次呼叫走 `ll_batch`，不做 3.2／3.3 拆分；所有後端（Apple SME、路線 A、`Backend::Plain`）皆適用，與 Apple 小模型條件為「或」關係（任一成立就走 `ll_batch`）。實測依據：前綴趟重讀四個線性層權重有固定成本；`dev302` 有 177／236 列共用前文只有 `[BOS]` 一個位置（8 個候選時 `saved = 7`），M1 runner 上前綴趟 p50 約 5.6 ms、僅省約 1.7 ms，使 `dev302` 重排 p50 退化 +16–25% 並增加約 6 MiB 配置器髒頁；M1 runner 上掃描 0、8、16、32、64、96，取 32 時 `dev302` 有 59 列走共用路徑、p50 比 commit 1 快 0.83 ms、p95 快 3.8–5.7 ms、RSS 增量 +1.7 MiB 且選字結果逐位元組相同（8、16、32 在 `dev302` 分出同一組列，取 32 留餘裕）；`Backend::Plain` 與批次列數無關，套用此條件不改變任何分數。

### 2.5 匯出工具與小模型 golden

- `tools/lib/export_sjtl.py`：`--chat ALPHA TAU [DELTA]`、`--formal ALPHA TAU [DELTA]`，兩個 DELTA 都給才寫版本 2 以上，只給一個報錯；`--levels` 四組（聊天保守、聊天積極、書面保守、書面積極，各 α τ δ，共 12 個數）寫版本 4，並需要 `--kn-side`（側檔必須是記著 `--ngram-model` 雜湊的 `SJKN0002` 檔，寫入前檢查）或不給（全 0）；`--kn-side` 沒有 `--levels` 是用法錯誤。每一組值寫檔前過與讀檔相同的檢查，壞值丟 `ValueError`、不寫檔。命令列不寫版本 3（只有 `export` 帶 `levels` 且無 KN 雜湊時寫，給 golden 用）。
- 版本 5、6 與 7：`--left-len L`（要 `--levels`，版本 4 的欄位都要有；`--kn-side` 照版本 4 的規則可給可不給）寫版本 5；再加 `--boundary K`（必須同時給 `--left-len`）寫版本 6，旗標 bit 0 為 1；再加 `--eos`（必須同時給 `--boundary` 與 `--left-len`）寫版本 7（`SJTL0007`），旗標為 3（`[SEP] | [EOS]`）。`--boundary`（無 `--eos`）要求 npz 的 `extra_tokens` 恰好是 `['[SEP]']`、V ＝ 字數 + 4；加 `--eos` 要求 `extra_tokens` 恰好是 `['[SEP]', '[EOS]']`、V ＝ 字數 + 5，否則 `ValueError`、不寫檔；沒有 `--boundary` 的 npz 帶 `extra_tokens` 也是 `ValueError`。L、K 寫檔前過與讀檔相同的範圍檢查；缺 `--levels` 或 `--eos` 缺 `--boundary` 是用法錯誤。`read_sjtl` 讀得了版本 1 到 7（`head['left_len']`、`head['flags']`、`head['boundary_k']`、`head['eos']`）。核心的測試仍有用測試程式把版本 1 的檔改寫成版本 5、6 的做法（`core/src/ffi.rs` 的 `as_v5`、`core/tests/common/toy.rs` 的 `upgraded`、`upgraded_boundary`）。
- `tools/lib/tinylm.py` 的 numpy 參考讀得了帶 `[SEP]` 或 `[SEP]`＋`[EOS]` 的 npz（`extra_tokens`）：`NumpyLM.vocab.sep_id`（v6 為 V − 1、v7 為 V − 2）、`NumpyLM.vocab.eos_id`（v7 為 V − 1）、`ll_many(..., sep_keys=True, append_eos=...)`（鍵裡的 NUL 是 `[SEP]`，候選永遠不是；`append_eos=True` 時非空候選尾端加 `[EOS]` 一併計分，空候選不加且為 0）、`key_b(before, n, L, K, is_han, ctx=CTX, eos=False)`（5.2 的邊界格式鍵）、`ll_key_b`。研究端的 `keys.py` 是另一份實作，兩者由 `eval/golden/sep-keys/` 互相核對（下一項）。
- `tools/gen_tinylm_tiny.py` 產生 `eval/golden/tinylm-tiny/`：固定種子的隨機小模型（`tiny-f32.sjtl`、`tiny-int8.sjtl`、`tiny-int8-v2.sjtl`、`tiny-int8-v3.sjtl`、`tiny-int8-v4.sjtl`）、`items.tsv`（numpy float64 在同一份還原後權重上算的 LL）、`pick.tsv`（`fusegrid.pick` 在固定種子隨機資料與融合差剛好是 0.25、2 的手寫例子上的選擇）。另有 `tiny-int8-v6.sjtl`（固定種子、字表 VOC6 加 `[SEP]`、L 62、K 4）與 `items-v6.tsv`（`前文、n、候選、鍵（邊界寫 |）、LL`），以及 `tiny-int8-v7.sjtl`（固定種子、字表 VOC6 加 `[SEP]` 與 `[EOS]`、flags 3、L 62、K 4）與 `items-v7.tsv`（`前文、n、候選、鍵（邊界寫 |）、LL_rerank（含 [EOS]）、LL_pred（不含 [EOS]）`）。權重事後放大，讓 attention 與 GELU 的非線性真的被用到。

- `tools/gen_sep_keys.py` 產生 `eval/golden/sep-keys/keys.tsv`：一份固定的前文清單（ensemble-distill-3 §3.1 的五個例子、各種邊界、漢字區段的邊緣、64 token 的長度、政策鍵在 K − 1、K、K + 1、前文超過 L 且窗內有非漢字段、候選含非漢字）的 `備註、L、K、n、前文、候選（碼位十六進位）→ 鍵（邊界寫 |）、送進模型的 id 序列`。`core/tests/tinylm_tiny.rs` 的 `the_sep_key_golden` 把 `tiny-int8-v6.sjtl` 檔頭的 L、K 逐列改成該列的值，核對 `key_for_len` 與 `TinyLm::sequence`；`make test-python` 重產並和檔案逐位元組比對；研究 repo 的 `experiments/cand-loss-2/test_sep_golden.py` 用它自己的 `keys.py`、`formats.py` 對同一份檔核對（記公開 repo 的 commit 與檔的雜湊）。

## 3. 打分與選字

### 3.1 候選池

- 引擎與 CLI 的候選池都是 `lm::rerank_pool(best, TOPK)`：n-best 的前 `TOPK` 條**沒有模糊音詞**的路徑，保持 n-best 順序；n-gram 第一名本身有模糊音詞時回 `None`（這段不重排，顯示 n-gram 的結果）。沒有模糊音位元時就是前 8 條。池少於 2 條的段不產生工作。
- **自訂詞**（使用者手動加的詞，`userwords.tsv`）：n-gram 第一條路徑上有自訂詞時，引擎的池改用 `lm::rerank_pool_among`，只收把其中每一個都留在同一個位置的路徑（從段的第幾個音節開始、哪個詞；雙拼的按鍵不分聲調，讀音也要相同），仍是前 `TOPK` 條。所以校正會改自訂詞旁邊的字，不會改自訂詞本身。同樣的字出現在別的位置，或由兩個詞拼成，都不算留著。只剩第一條時沒有東西可選，不產生工作。沒有自訂詞時和 `rerank_pool` 相同。
- 重排時 `n = min(候選數, ng 長度, TOPK)`。

#### 3.1.1 前文重現的加重

- 作用：前文裡出現過的字對（`docs/spec/decoder.md` §4.6 的 G），在語意校正的候選池裡再加一次重，重排後再照 3.3 選字。只在語意校正執行時生效；語意校正沒有執行的情形（關閉、沒有小模型、池少於 2 條、n-gram 第一名是模糊音路徑、候選太長、學習守門跳過）與沒有這一項時逐位元組相同。
- 常數（`lm.rs`）：`POOL_RECUR_GAMMA` = 2.0（log10，和 n-gram 分數同一個尺度；和解碼器的 `RECUR_BETA` 2 合起來，每個字對在池裡是 4）、`POOL_RECUR_MIN_CHARS` = 32。兩個值是探索片 recur-rerank（研究 repo）在兩份長前文開發集量到的：γ = 2 時兩份都有方向，門檻 32 時錯字回報逐列相同。三檔（保守、標準、積極）共用同一個 γ 與門檻，各檔照自己的 (α, τ, δ)；聊天與書面相同。沒有使用者開關。
- 次數：一條候選的次數＝它的顯示文字（那一段的各詞接起來）裡相鄰兩個字元落在 G 的位置數，算法同解碼器（`RecurGrams::pool_bonus`）；一段的第一個詞和它前面的文字之間不算邊界。一次組字有幾段時，每一段各自用同一個 G 數自己候選的次數。
- 生效條件：這一段有候選池（至少 2 條）、解碼器拿得到 G（`set_recur` 沒有關掉）、G 不是空的、而且建 G 的那段前文截到 64 之後有 ≥ 32 個純量值（`RecurGrams` 和 G 一起記這個數）。任何一條不成立，池與分數原樣。
- 生效時：池裡第 i 條的分數 `ng'_i = ng_i + POOL_RECUR_GAMMA × 次數_i`，池照 `ng'` 由大到小重排，同分保持 n-best 順序（`lm::pool_order`：`f64::total_cmp` 再比原索引，是全序）。重排後的第一名當成這一段的「n-gram 第一名」：把握閘門 `ng'[0] − ng'[1] ≥ τ`、常談的 `col_i − col_0` 與閘門 g_i、融合分數與 δ、學習項 b 與「被教過」的判斷，都照重排後的順序做。選中的候選對回原本的 n-best 索引。沒有選到別的候選時（`sure` 或沒有候選贏過 δ），結果是重排後的第一名，它可以不是解碼器的第一名；組字區在重排工作回來之前顯示的仍是解碼器的第一名。
- 手動詞與重排保護詞（3.4、`docs/spec/decoder.md` §7）：遮罩照舊對解碼器的第一名算（候選照解碼器順序），算一次，重排時跟著候選一起換位置；重排後的第一名是會被遮罩的候選時，這一段不重排。所以前文的加分不會推翻使用者設定的保護。
- 異常輸入不重排：任何一個 `ng + 加分` 不是有限值、或分數與加分的個數不同時，`pool_order` 回 `None`，這一段不重排（照解碼器的順序），不 panic。小模型回錯誤（含 `TooLong`）時結果是解碼器的第一名（`paths[0]`）。
- 引擎與評測 CLI 只呼叫同一個 `lm::pool_order`；評測開關 `Engine::set_pool_recur(false)`、`--no-pool-recur` 只關這一項，`set_recur(false)`、`--no-recur` 也讓它不生效（9、`docs/spec/evaluation.md`）。
- 取捨：這一項不照「分級只管語意校正、其他改進放底層」的原則，只在語意校正執行時生效。放在解碼器（底層）時語意校正關的聊天調參集少對 5 列；放在池上時語意校正關逐列不變，開的時候進步相近。

### 3.2 對數似然

`ll_many(k, c)`：版本 1 到 6 的序列是 `[BOS] + k + c`，對 c 的每個字元加總 log10 P；版本 7（`SJTL0007`，`flags = 3`）對**非空**候選在尾端加一個 `[EOS]`（id V − 1），序列為 `[BOS] + k + c + [EOS]`，對 c 的每個字元與尾端 `[EOS]` 一併加總 log10 P（權重固定 1.0）。字表外的字算 UNK；整條序列超過 ctx 時從 k 最舊的字開始丟（版本 1–6 模型實際看到 k 的最後 min(|k|, ctx − 1 − |c|) 個字元；版本 7 看到 min(|k|, ctx − 2 − |c|) 個字元）；c 本身超過上限（版本 1–6 為 ctx − 1，版本 7 為 ctx − 2）是 `TooLong`；空的 c 永遠不加 `[EOS]`、回 0（SEC-11 短路）。預測列計分（`ll_pred_at`）排字的是下詞前綴而非完整句尾，因此即使在版本 7 也**不加 `[EOS]`**（維持 `|c| ≤ ctx − 1` 與 `[SEP] = V − 2`）。引擎遇到 `TooLong` 或其他錯誤時這一段保留 n-gram 第一名；CLI 計數並保留第一名。少於 2 個候選時模型不跑。

k（前文鍵）怎麼來見 5.2。k 對版本 1 到 4 的模型：`SENTINEL`（"^"，沒有漢字結尾）當成空字串，因為 "^" 當前文送進字元模型會變成 UNK；對宣告 L 的模型照原文送，"^" 也照原文。

### 3.3 pick

`pick_masked_penalized(ng, ll, α, τ, δ, masked, learn, broken)`（`pick_masked` 為 `broken = &[]` 的特例；`pick` 是沒有遮罩與學習項的特例，與 `tools/lib/fusegrid.py` 的 `pick` 逐條相同）：

1. 少於 2 個候選回 0。`sure` = `ng[0] − ng[1] ≥ τ`（把握跳過條件 `skip_confident` 與 `sure` 不受 `broken` 影響）。
2. `learn[i] > learn[0]` 的候選叫被教過；`masked[i]` 為真的候選不可選。`sure` 且沒有可選的被教過候選：回 0。
3. s_i = ng_i + α·ll_i + (learn_i − learn_0) − `GAMMA_SPLIT`·`broken_i`（被教過項見 3.4，精選詞防拆軟門檻見 3.4.1）；從 i = 1 起找 s 最大的可選候選（`sure` 時只看被教過的），同分取 n-gram 名次較前者（嚴格大於才取代）。
4. 只有最高分比第 0 名的分數高出 δ 以上（`s[j] − s[0] ≥ δ`，含等號）才回傳 j，否則回 0。δ = 0 是原本的 S7a 規則。

第 0 名永遠不被遮罩、`broken[0]` 恆為 0，所以一定有候選可選。τ 與全部分數用的是整張候選表，不因遮罩或防拆懲罰而變。

`TinyLm::rerank(ng, cands, key, params, masked, learn)`（與帶 `broken` 的 `rerank_with_broken`／`rerank_with_ll_broken`）：先過 2.1 的 `params` 檢查（不合回 `Format`），取前 `TOPK` 個候選；少於 2 個候選回 `Ok((0, None))`，任一候選超過 `max_rerank_cand_len()`（版本 1–6 為 `ctx − 1`、版本 7 為 `ctx − 2`）字元回 `Err(TooLong)`。接著檢查 `ng[0] − ng[1] ≥ τ` 且 `learn.b[..n]` 全為 `0.0`：條件成立時略過 `rerank_ll` 前向計算並直接回 `Ok((0, None))`；否則算 `ll` 再做 `pick_masked_penalized`，回傳選中的索引與 `Some(ll)`。`TinyLm::rerank_with_ll`／`rerank_with_ll_broken` 在把握段照樣算 `ll`（供 `--tinylm-scores` 使用）。`masked` 是呼叫端算好的遮罩（3.4，和候選同順序；空的代表沒有遮罩）。`rerank_colloquial`／`rerank_colloquial_with_broken` 收同一個 `masked`（及 `broken`）。

### 3.4 遮罩與學習項

- **手動詞遮罩**（`manual_mask`，詞庫的 `manual` 詞加上重排保護詞，見 `docs/spec/lexicon-and-packs.md`）：n-gram 第一名在某些音節上用了手動詞（或 `data/lexicon/rerank-protect.tsv` 的重排保護詞，`docs/spec/lexicon-and-packs.md` §2.12）時，這些詞受保護；沒有把每個受保護詞留在同一位置的候選不可選。手動詞在別的音節上、或第一名沒用它，就不保護任何東西；沒有受保護的詞就沒有遮罩。書面與聊天、一般與常談兩條路都套用。判斷用的是第一名實際使用的讀音（相鄰鍵誤觸時是詞所經過的詞庫音節）。遮罩不在重排函式裡算：引擎建重排工作時、評測 CLI 建池時，照解碼器的順序、以解碼器的第一名為基準呼叫一次 `manual_mask`，有前文重現的加重時照 `order` 排列後交給 `rerank`／`rerank_colloquial`（3.1.1）。 引擎另有一個只對這一次工作的來源：n-gram 第一名經由中英混合詞的邊解出的漢字部分（`docs/spec/decoder.md` §4.7、§7），建工作時併進同一份遮罩（沒在段落開頭保有它的候選不可選）；它不進保護集合，第一名沒走那條邊就不存在，評測 CLI 沒有。
- **學習項**（句首單字的紀錄，見 `docs/spec/learning.md`）：`Learning::term(ll)` 給每個候選一個相對第一名的加分：細鍵層 `EPS_SINIT_FINE·(b_i − b_0)`（兩個方向）；中鍵、粗鍵層 `EPS_SINIT_MID`、`EPS_SINIT_COARSE` 乘 `max(b_i − b_0, 0)`，且只在 `ll_i > ll_0` 時；`b` 是紀錄權重 w / (w + 1)。三層只用命中的最長一層，不相加。三檔強度共用同一組常數（學習不屬於強度）。
- **學習守門**：某段 n-gram 第一條路徑有任何一個詞被學習加分（lp 高於該詞在該讀音下不加分時的最佳 lp）時，這段不放進工作，使用者教過的選擇不被重排改掉。句首單字紀錄（SINIT）不算加分；相鄰鍵誤觸的詞不算被教過；詞庫沒有的學到的新詞算被教過。自訂詞不看有沒有高過詞庫的列，看有沒有高過它自己的分數（詞庫的列較高時看那一列）：在這個前文改選過才算被教過，整段不送；其他時候照 3.1 送。只給評測用的 `set_learn_guard(false)`（`shanjie-replay --learn-guard off`）關閉，App 不呼叫。

#### 3.4.1 精選詞防拆軟門檻（`GAMMA_SPLIT`）

- **常數**：`tinylm::GAMMA_SPLIT = 3.0`（log10 尺度，聊天與書面、一般與常談含非有限 `col` 退回路徑、三檔強度皆相同；`skip_confident`、`manual_mask` 與 `taught(i)` 判斷皆不動）。
- **精選詞集合**（`CappedLexicon::is_curated(word)`）：四個來源的聯集——(1) `names-add.tsv` 全收（CLI `--no-names` 時略過）；(2) `overlay-add.tsv` 第 4 欄為 `"slang"` 的詞（不含 `wikt`、`zhwiki`、`萌典補詞`、`manual` 等其他標籤）；(3) 已啟用詞包的詞（`Lexicon::is_pack_word`，只看 `ROW_PACK`、不含 `--extra-overlay`）；(4) 啟用中的指定詞加分表（`word-boost.tsv` 與已啟用詞包的 `<pack>-boost.tsv`，當 `boost_on` 且 `boost_value != 0.0`）。文字模式與映射模式（`load_capped_core` 透過 `stream_curated_word_bits` 讀入記憶體位元向量）一致，且不更動任何二進位格式或 `cap_bits_sha256`；`Engine::new_shared` 換詞包時，詞包詞與詞包加分表依新引擎自己的層與表更新。
- **跨度計算**（`tinylm::broken_curated_counts(words, is_curated)`）：取重排錨點 `words[0]` 中 Unicode 純量值字數 `b − a ≥ 2` 且 `is_curated(w)` 的詞跨度 `[a, b)`；對每個非錨點候選 `i ≥ 1` 計算其斷詞跨度 `[c, d)` 與純量值字元陣列，統計 `words[0]` 有幾個上述精選跨度既沒有被候選 `i` 的任何單一詞跨度完全覆蓋（`c ≤ a && d ≥ b`）、且在 `[a, b)` 區間的字面文字也與錨點不同（同字面僅改斷詞不計）。同跨度同音異體替換、更長合併覆蓋或同字面重切分皆不計（`broken_i = 0`）；改變字面的雙字／多字拆詞或錯位切分（或候選總長不足 `b`）各計 1，每個被拆精選跨度從 `s_i` 扣 `GAMMA_SPLIT`（3.0），所以小模型只有在地道語意對數似然足以克服 `3.0` 門檻（加 `δ`）時才會拆開精選詞。
- **錨點順序與呼叫點**：有 `pool_order`（3.1.1）時以重排後的順序（`view[0]` 為錨點）計算 `broken_curated_counts`（引擎透過 `stretch_broken_curated` 在建工作時依 `view` 計算並存回解碼器順序的 `Stretch::broken_curated`，使 `broken_curated[view[0]] == 0`）。涵蓋注音（標準／倚天）、雙拼、漢語拼音三種互動排列、同步 `Engine::rerank_pattern`（依 `lex.segment_words` 斷詞）、`shanjie-replay` 與 `shanjie-eval`。

### 3.5 融合參數與強度

三個等級只換這一組 (α, τ, δ)，不換模型：

| 設定 | 保守 | 標準 | 積極 |
|---|---|---|---|
| 聊天，常談生效（4.4，核心常數） | 1.2、2、1 | 1.4、2、0 | 1.4、2、0 |
| 書面（`.sjtl` 檔頭，會意 SJ-SR-10-31M） | 1.4、1、1.5 | 1.8、2、0 | 1.8、2、0 |

- 聊天檔頭的標準組是 (0.3, 2, 0.25)；聊天檔頭只在常談不生效時（別的會意檔、沒有常談表）與常談分數不是有限值時當退路。檔頭其餘聊天值此處不列。
- 積極等於標準是選定的值，不是漏寫。
- 這些格在私人的聊天集合與公開集合上選出，量測方式見 `docs/spec/evaluation.md`；格是跟著會意檔與通語底層量的，換了其中一個要重量。
- 取捨：保守檔用 δ 把「小模型要贏過 n-gram 一個固定分差才換」做成門檻，是因為改壞的代價高。會意 SJ-SR-10-31M 的保守格在調參層照「改壞不超過標準格的一半、改對多於改壞、取改對 − 4×改壞最大」選出（改對 F、改壞 B 都對 n-gram 第一名算）：聊天 (1.2, 2, 1)，兩份聊天調參集合計 F 295、B 20（標準格 F 422、B 78）；書面 (1.4, 1, 1.5)，兩份書面調參集合計 F 246、B 20（標準格 F 376、B 86）。上一版 SJ-SR-8-15M 是書面 δ 1.5、聊天 δ 1。

## 4. 常談

常談（SJ-CL）是一張普通的二元詞頻表（`colloquial.sjlm`，SJLM 格式，不用詞類、不用 KN、不用三元表），拿來給聊天設定的重排多加一項「這個斷詞的說法在口語裡常不常見」。定義逐字對應 `reference/proto/colloquial_ref.py`，實作在 `core/src/colloquial.rs`。

### 4.1 分數

對一個候選的斷詞 `words`（詞列）：

- `lc(words)`：從 `<s>` 起，對每個詞 w_i 加 log10 P(w_i | w_{i−1})，最後加 log10 P(`</s>` | w_k)。P 用表自己的二元機率，退到 (c(w) + 1) / (N + V + 1)（N 為總數、V 含 `<s>` 與 `</s>`；表外的詞 c = 0）；結尾項退到表的句末率（`Lm::eos`，λ = 1）。
- `k(words)`：詞在疊加層集合、不在基本詞表的詞數（重複算）。疊加層 = `overlay-add.tsv` 加上引擎建立時讀進來的詞包列；不含 `names-add.tsv`、`sandhi-add.tsv`、評測專用的 `--extra-overlay` 檔。引擎與評測 CLI 的詞集直接取自已建好的詞庫：`Lexicon` 建置時（`Builder::finish`）依每個詞字串的來源記一個位元（疊加層或詞包有列、基本詞表任何讀音下都沒有該詞；標籤 `colloq` 的列照它所在層的規則算，詞庫丟掉的列記在 `overlay_extra`），查詢是 `Lexicon::is_overlay_only`，不另讀 `mcbpmf-data.txt`、`overlay-add.tsv`，也不留兩個完整的字串集合。基本詞表的列是 `mcbpmf-data.txt` 裡三欄、第一字元不是 `#`、`_`、每個音節一個字（`-` 分隔的音節數等於詞的字數）的列（分數欄不是數字是載入失敗，見 `docs/spec/lexicon-and-packs.md` §1.2）；疊加層與詞包列是恰好四欄的 tab 分隔列，詞在第二欄。沒有詞庫的測試與工具走 `Colloquial::load_from_dir`／`with_table`（`OverlayMask::Set`）：從檔案讀同樣的兩個詞集、只留「疊加層有、基本詞表沒有」的詞，分數欄不是數字回 `ColloquialError::Lexicon`；`core/tests/colloquial_overlay_bits.rs` 的 `bits_equal_the_file_sets_for_every_word` 逐詞比對兩條路徑（正式資料，無詞包與全詞包），`core/src/tests.rs` 的 `overlay_only_follows_the_layers`、`overlay_only_of_colloquial_rows` 用合成輸入鎖住各層的算法。
- `col(words) = lc − GAMMA_PER_MU·k`，`GAMMA_PER_MU = 0.5`。

### 4.2 融合

對一段的前 `TOPK` 個候選，ll 為 3.2、col_i 為 4.1，錨點是第 0 名：

- 閘門 g_i = sigmoid((ll_i − ll_0) / `GATE_T`)（不溢位的寫法），`GATE_T = 1.0`。
- ll_eff_i = ll_i + g_i·(`MU` / α)·(col_i − col_0)，`MU = 0.5`，α 是那一檔的 α。於是融合分數 ng + α·ll_eff = ng + α·ll + g_i·MU·(col_i − col_0)：常談項的權重與 α 無關。
- 之後做 `pick_masked_penalized`（3.3、3.4.1），用那一檔的 (α, τ, δ)，帶手動詞遮罩、學習項與 `broken` 防拆罰分（`colloquial::fused_pick_penalized`）。
- 第 0 名的項為 0（相對錨點），所以每個 col 加同一個常數不改變結果；閘門只讀 ll_0，不單看 ll_i。
- 任何一個 col 不是有限值（`inf`、NaN）時，這一次呼叫整個不加常談項，用同一檔的檔頭 (α, τ, δ) 做原本的 `pick_masked_penalized`（`colloquial::guarded_pick_penalized`），不讓無限大或 NaN 左右選字；遮罩、學習項與 `broken` 防拆罰分在退路上照樣套用。
- 取捨：常談項只放在重排裡、n-gram 第一名固定當錨點，因為量過 n-gram 分差 ≥ τ 的列不會少任何改對，不必動解碼器。

`TinyLm::rerank_colloquial`（與帶 `broken` 的 `rerank_colloquial_with_broken`／`rerank_colloquial_with_ll_broken`）是引擎與 CLI 共用的唯一入口（`masked`、`broken` 由呼叫端算好，3.4、3.4.1），回傳選中的索引與原始的 `ll`：先截到前 `TOPK` 個候選，少於 2 個回 `Ok((0, None))`，任一候選超過 `max_rerank_cand_len()`（版本 1–6 為 `ctx − 1`、版本 7 為 `ctx − 2`）字元回 `Err(TooLong)`；再計算一次 `col`，當所有 `col` 都是有限值時有效門檻 `eff_tau` 取該檔常談格 `cell.τ`，否則取同檔聊天檔頭的 `plain.τ`；若 `ng[0] − ng[1] ≥ eff_tau` 且 `learn.b[..n]` 全為 `0.0`，略過前向計算直接回 `Ok((0, None))`，否則呼叫 `rerank_ll` 並把同一份 `&col` 與 `broken` 交給 `colloquial::guarded_pick_penalized`（不重複查表）。`TinyLm::rerank_colloquial_with_ll`／`rerank_colloquial_with_ll_broken` 不跳過把握段，強制計算 `ll`（供 `--tinylm-scores` 使用）。

### 4.3 生效條件

一次重排用不用常談項，由 `colloquial::applies(profile, model)` 加「已載入常談表」判斷，三個條件同時成立：

1. 聊天設定（書面不用）。
2. 載入的 `.sjtl` 的 SHA-256 等於 `PAIRED_TINYLM_SHA256`（`ee109fb284cbd5fea8db825752fec5b8a08deb6541d772dc682091e2c99c70d4`，會意 SJ-SR-10-31M；`data/tinylm.sjtl.sha256` 記的同一個值）。換了會意檔常談就靜靜地不生效，所以 selftest 要抓它（8.4）。
3. 引擎載入了常談表。

強度不是條件：保守、標準、積極都生效，各用自己的格（4.4）。不成立時行為與沒有常談的引擎逐位元組相同。引擎在建工作時判斷（記在工作裡），所以換會意檔、換設定、換強度，下一次解碼就生效。

### 4.4 三檔的格

`colloquial::cell(level)` 取具名常數，不讀 `.sjtl` 檔頭：`STANDARD` (1.4, 2.0, 0.0)、`CONSERVATIVE` (1.2, 2.0, 1.0)、`AGGRESSIVE` (1.4, 2.0, 0.0)（積極等於標準）。`MU`、`GATE_T`、`GAMMA_PER_MU` 與 `PAIRED_TINYLM_SHA256` 是同檔的具名常數。工作建立時記下當時的強度（`RerankJob` 的 `level`），融合、退路的檔頭三元組都用那一檔；之後改強度只讓舊工作作廢，不影響它。

### 4.5 句首單字估計

`Colloquial::unseen_start_unigram`：第一個詞在表的句首上下文（`<s>`）裡沒有二元組時，第一個詞的項用表自己的單字估計 (c(w) + 1) / (N + V + 1)，不用句首退回值；見過的句首詞仍用 P(w | `<s>`)。`Engine::load_colloquial` 載入後就打開它（出貨行為）；`Colloquial::load` 本身預設關。另有研究用的 `first_unigram`（每個第一個詞都用單字估計），引擎不開，只有 CLI 的 `--colloquial-first-unigram` 能開。CLI 的 `--colloquial-core` 預設也開溫和版，`--colloquial-no-unseen-start-unigram` 關掉它。

### 4.6 載入、打包、CLI 與重播

- `Engine::load_colloquial(path)`：k 的詞集直接取自引擎自己的 `Lexicon`（`Colloquial::with_table_lexicon`，`Lexicon::is_overlay_only`；引擎建立時的 `mcbpmf-data.txt`、`overlay-add.tsv` 與詞包層都在那份詞庫裡），不再重讀這兩個檔，引擎也不留詞包文字；可在 `load_lm`、`load_tinylm` 之前或之後呼叫。失敗（沒有詞庫資料夾，或 `colloquial.sjlm` 讀不到或格式錯）回 `LoadFailed`，原本的表（或沒有）保持不變，並作廢進行中的工作。載入常談表的額外尖峰記憶體見 `docs/spec/lexicon-and-packs.md` §1.3 的量測。
- 表與詞集分開：讀進來的表（`ColloquialTable`，建好後不變）可以由多個引擎共用（`Arc`）；k 的詞集是詞庫上的位元，不另外配置集合：主詞庫的 `overlay_bits`（以主詞庫的 `by_word` 為索引，建好後不變）由所有引擎共用；詞包層有自己的位元（以層的 `by_word` 為索引，每個引擎一份）。`is_overlay_only` 在帶層的詞庫上先查層、再查主詞庫（`docs/spec/lexicon-and-packs.md` §1.5），所以詞包的詞算不算 k 與整份文字建的詞庫逐詞相同（`core/tests/pack_layer.rs` 對 32 種遮罩比過每個詞）。`Colloquial::with_table`（`OverlayMask::Set`）保留給沒有 `Lexicon` 的測試與工具。從另一個引擎的共用部分建引擎（`Engine::new_shared`，`docs/spec/c-abi.md` §5.4）時沿用來源引擎的表、詞集取自新引擎自己帶層的 `Lexicon`，和 `load_colloquial` 是同一段程式（`Engine::colloquial_on`）。
- FFI `shanjie_engine_load_colloquial(engine, path)`：回傳碼同 `load_tinylm`（見 7）；子程序輸出不帶路徑。
- App：殼的 `build()` 在 `load_tinylm` **成功之後**才載入 `Resources/colloquial.sjlm`；失敗只記一行（靜態字串加回傳碼），照沒有常談表重排。沒有獨立的設定開關：跟著語意校正開關與強度走。
- selftest（8.4）要求常談在效：載入回 0，且在聊天、標準強度、前文「這間店的蛋糕很好吃」下打 dev302 第 108 列的讀音，第一次顯示是「你要不要嚐嚐看」（n-gram 與不帶常談的重排都是「你要不要常常看」）。
- 評測 CLI `--colloquial-core FILE`：在 `load_with_packs` 之後用 `Colloquial::load_with_lexicon` 載入，詞集取自同一個 `Arc<Lexicon>`（所以是 `--packs` 的詞包列；`--extra-overlay` 的列不計入 k），每列依 4.3 的條件用 `rerank_colloquial` 或 `rerank`，不拒絕任何設定（書面、沒有 `--tinylm` 就照條件不加常談項）；檔案不存在在開始前就報錯。`--tinylm-paired`（沒有值）把這次 `--tinylm` 載入的模型當成配對模型：模型雜湊的條件當成成立，聊天設定與載入常談表兩個條件照舊；要同時有 `--tinylm` 與 `--colloquial-core`，否則是用法錯誤；核心的 `colloquial::applies`、引擎、App 與重播都不受影響。摘要行設定標記 `+colloq:<表 SHA-256 前 8 碼>`，溫和版開著（出貨預設）不加尾碼，關掉加 `+us0`，`--colloquial-first-unigram` 加 `+fu`；給了 `--tinylm-paired` 時接著加 `+pair:<會意檔 SHA-256 前 8 碼>`（模型本來就是配對檔時選字不變，標記照樣加）。聊天設定載入了常談表、常談項卻沒有作用時（沒有 `--tinylm`，或會意檔不是配對檔又沒給 `--tinylm-paired`），標記寫成 `-colloq:<表 SHA-256 前 8 碼>`（尾碼照上），整行不含 `+colloq:`，stderr 印一行說明原因與 `--tinylm-paired`；書面設定照舊 `+colloq:`（書面本來就不套常談項）。`--tinylm-scores` 在常談實際跑過的列（聊天、配對檔或 `--tinylm-paired`、有 `ll`）最後多一個 `"col": [...]`，每個候選一項，不是有限值的是 `null`（這一列的 `c` 是退路的 plain pick）。
- 重播 `shanjie-replay`：像 App 一樣，小模型開著且 `data/lm/colloquial.sjlm` 存在時預設在 `load_tinylm` 之後載入常談表（詞包照重播的 `build_engine`）；`--colloquial FILE` 改載另一份、`--no-colloquial` 不載（兩者並用是錯誤）；摘要行標記同 CLI。
- `tools/bench.py` 與 `tools/kpi.py` 依 `data/colloquial.sjlm.sha256` 有沒有，判斷這一版的設定是否帶常談標記。

### 4.7 資料檔與署名

- 常談表隨 App 打包成 `Resources/colloquial.sjlm`；現行為常談 SJ-CL-2-69K（詞彙 69,457，剪枝 2、折扣 0.75，不綁 `bigram.sjlm` 的雜湊），檔案清單與雜湊見 `docs/spec/models.md`。雜湊記在 `data/colloquial.sjlm.sha256`；`scripts/fetch-models.sh` 與 CI 下載同一個 Release 的兩個附件（表與署名檔）後核對。
- 署名檔 `colloquial-attribution.tsv`（欄位 source、unit_id、author、url、licence、sentences）由 `tools/build_attribution.py` 從口語池的來源欄產生，每個來源單位一列，不含任何語料文字。池裡四個來源的授權都只要求署名，以此署名。一個單位是 unit id 第一個冒號之前的部分；各來源的句數加總必須等於程式裡的 `EXPECTED`（合計 143,895 句，數字在版控裡，不是腳本自己算的）；池裡有列沒有單位 id、影片來源缺網址、句子來源缺作者、或同一個（來源, 單位）在對照檔出現兩次，一律以結束碼 1 失敗（結束碼 2 是用法錯誤）。輸出每次相同。
- `scripts/build-app.sh` 要求表與署名檔存在且雜湊與 `data/*.sha256` 相同才打包，署名檔放進 `Resources/LICENSES/`；`scripts/check-app.sh` 檢查 bundle 裡的署名檔雜湊等於 `data/colloquial-attribution.tsv.sha256` 記的值，然後執行 selftest；表本身的雜湊由 `scripts/check-models.sh` 對 `data/models.tsv` 與 `data/*.sha256` 核對。

## 5. 前文

### 5.1 殼讀什麼

殼在每個組字開始前讀一次插入點左邊的文字，傳給核心當前文：

- 條件：該次按鍵是沒有（Shift 以外）修飾鍵的字元鍵且目前不在組字；學習閘門（安全輸入、黑名單 App、取不到 bundle ID）擋住時不讀、傳 NULL；有標記文字（組字中）時不讀；選取範圍不可讀時不讀。
- 範圍：插入點之前最多 `LeftContext.maxUTF16`（256）個 UTF-16 單位。App 回傳比要求長時只取最後 256 個單位並當作被截過。
- 處理（`LeftContext.raw`）：被截過時先去掉開頭可能被切斷的第一個 grapheme；從最後一個換行（Swift `Character.isNewline`：`\n`、`\r\n`、U+2028、U+2029、VT、FF、NEL）或 NUL 之後開始（NUL 當換行，不刪除，刪除會把 `中\0文` 接成「中文」）；以 grapheme 計數，留最後 `maxGraphemes`（64）個；不濾標點、空白、英文、emoji（例外：空白鍵設成「句尾送出並加空格」時先去掉結尾空白，`docs/spec/learning.md` §2.2）。
- **終端機類 App**（bundle ID 在 `LeftContext.terminals`：Terminal、iTerm2、Warp、kitty、WezTerm、Alacritty、Hyper、Ghostty、Orca）只傳結尾 ≤ 2 個漢字（`LeftContext.han`），因為終端機的一行裝著指令與輸出。Orca（Electron＋xterm.js，`com.stablyai.orca`）交給輸入法的是 xterm.js 隱藏輸入框累積的舊字、不是終端機那一行（虛擬機實測），照終端機處理後只剩結尾的漢字：殘留的漢字仍可能被當成前文，英文字母不會。編輯器內建的終端機面板與編輯區是同一個 bundle ID，分不出來，不在其內。
- 只在記憶體：不寫檔、不寫偏好、不記 log。`cjk-spacing` 用的前一個字元從同一次讀取取。

### 5.2 核心保存與會意的前文鍵

`set_left_context(text)`（NULL 或空字串＝沒有；不是 UTF-8 回 2 並清空）：

- `left` = `context_key(text)`：結尾連續的漢字最多 2 個（`MAX_CONTEXT`），沒有則空。n-gram 解碼的歷史詞、選字記憶的鍵、預測列、數字層都只看它，所以前文變長不改變這些。
- `recur`（前文重現項的集合 G，`docs/spec/decoder.md` §4.6）：`text` 最後 64 個 Unicode 純量值裡兩個都是漢字的相鄰字元對的集合（至多 63 個，沒有原文）。每次 `set_left_context` 都從 `text` 重建（覆寫，不累加）；NULL、空字串、不是 UTF-8 時是空的。它和一個數（`text` 截到 64 之後的純量值個數，3.1.1 的門檻用）一起建、一起清。它是 `Engine` 自己的欄位，以參數傳給解碼，不放進 `Lm`、詞庫等引擎之間共用的結構；解碼 n-best 與重排的候選池因此含它的加分。字對集合本身不進重排工作；工作帶每條候選的加分與重排索引（3.1.1、6.1），是建工作時從它算出來的數字。
- `left_full` 只留用得到的長度（資料最小化）：載入的會意模型宣告了 L 時，`text` 的最後 L 個 Unicode 純量值（用 `chars()`，不切位元組）；否則，`text` 去掉最多一個結尾半形空白後，結尾是 2 至 32 個 ASCII 字母、且前一個字元不是 ASCII 數字（`english_tail`），就只留那個英文詞和它後面的一個空白；都不是則空。`left_cut` 記 `left_full` 是否截自更長的文字。
- 清除：`left`、`left_full`、`left_cut` 與 `recur` 共用一個清除函式（`clear_left`）。`clear_all`（送出、Esc、`reset`、會重設引擎的回傳碼 4、自動送出、達 `MAX_SYLLABLES` 的候選列選字送出都經過它）呼叫它；空組字區上沒處理的字元鍵（規則 22 的直通）與另外三個直通點也呼叫它。按鍵、點選、插入符號、重設與回傳畫面的設定函式結束時由 `close_call` 檢查（翻頁、套用重排或預測列的結果、換成同一種排列不會結束組字，不檢查）：組字區是空的就呼叫它，所以不經 `clear_all` 的 Backspace 刪到空、只有未完成符號時按 Esc 也當場清；例外是上一個鍵之後殼已經設好前文（`left_fresh`），以及空組字區上開著候選窗。換會意模型（`set_tinylm`）只清 `left_full` 與 `left_cut`（它們是照模型宣告的 L 截的）；`left` 與 `recur` 和模型無關，不清，所以組字中換模型不會讓前文重現項中途消失。
- 組字本身留下的東西：`clear_all` 清掉組字的全部欄位，也呼叫 `drop_leftovers`，丟掉只有組字中或處理按鍵時才會讀的那些（連按 ↑ 的紀錄、這一鍵看到的前一個英文短詞／自動判定的詞／數字、最近一次自動判定、按鍵前的路徑、數字列的後繼清單）；漢語拼音前端記住的字母片段（`Frontend::unit_cache`，拼起來就是打過的字母）跟著解碼快取清。`close_call` 發現組字區是空的，以及 `trim_memory` 在沒有組字時，也各做一次。下一個按鍵本來就會重設它們，但不一定有下一個按鍵。
- **沒有先設前文就開始組字的路**：殼只在「沒有修飾鍵或只有 Shift 的字元鍵」開始組字前重讀前文，Ctrl+\ 等鍵也會在空組字區開始組字；前一次組字的前文在它結束時已經清了，空組字區上開著候選窗時則還留著。所以 `key()` 進來時組字區是空的（沒有音節、沒有進行中的英文、沒有未完成符號，也沒有開著的數字緩衝：就是殼判斷「不在組字」的條件），而且上一個鍵之後沒有呼叫過 `set_left_context`（`key()` 結束時重置的旗標 `left_fresh`），就先清除 `left`、`left_full`、`left_cut` 與 `recur`：舊的前文（可能是另一個 App 的）不會用在新的組字上。組字中（有音節、英文、未完成符號或數字緩衝）從不清。
- 不外流：`left_full` 與 `recur` 不經 C ABI 回傳、不進 `ShanjieOutput`、不寫學習檔、不寫 log、不跨程序、不給網路功能；重排工作只帶最後 L 個字元（沒有宣告 L 時帶 `left`），不帶 `recur`（也不帶它的指標或那個數），只帶從它算出來的每條候選的加分與重排索引。已經排進佇列的工作複本活到那次執行結束，Rust `String` 與 Swift 字串、工作複本裡的加分與索引釋放時不清零。
- `set_left_context` 不作廢進行中的工作（殼在可能開始組字的鍵之前呼叫它，那時組字區是空的、沒有進行中的工作）。

**會意的前文鍵**（`TinyLm::key_for_len(before, n)`，引擎與 CLI 共用；n 是這一段重排的候選裡最長的候選字數（前 `TOPK` 個）；版本 1 到 5 與旗標 bit 0 為 0 的版本 6 忽略 n，等於 `key_for(before)`，`key_for` 保留、行為不變）：`before` 是組字區這一段之前的全部文字（前文，加上前面各段選定後的字與中間的固定詞、標點）。宣告 L 的模型（版本 5）：`before` 的最後 L 個字元，原文，不經 `context_key`；版本 1 到 4：`context_key(before)`（結尾 ≤ 2 個漢字，沒有則 `SENTINEL`，在 3.2 變空字串）。`RerankJob::run` 依序處理各段，後一段的前文用前面各段**選定後**的字重算（不用 n-gram 第一名）。出貨的會意 SJ-SR-10-31M 是版本 6 的邊界格式（L 62、K 4），走下面「邊界格式的鍵」：長鍵含 ≥ 4 個漢字時讀長鍵，否則是結尾 ≤ 2 個漢字；模型是否讀長前文取決於檔頭，不取決於殼傳了多少。

**邊界格式的鍵**（版本 6 旗標 bit 0 為 1，以及版本 7 旗標為 3；等於研究端的 `keys.policy_key_b(before[-L:], n, K)`，逐 token 相同）：
1. 原料：`before` 的最後 L 個字元（`chars()`）。核心只看得到這 L 個字元，研究端的前文可以更長，所以窗內有長度 ≥ 2 的非漢字段（英文詞、數字、「……」）時，邊界化之後鍵比 62 短，研究端能往窗外多取更舊的字、核心不行：兩邊的鍵在這些列上不同（殼的讀取範圍與 L 都不改；這些列的數量由研究端量，照報）。
2. 邊界化：每一段連續的非漢字（換行、空白、標點、英文、數字、emoji、NUL 與任何其他符號；漢字是 `is_han`，同研究端 `_HAN`）變成一個邊界，開頭的邊界拿掉；沒有漢字時是空字串。鍵字串裡邊界是 U+0000（NUL），只會由這一步產生。
3. 截長：重排路徑（`key_for_len`）於版本 6 取最後 `ctx − 1 − n`（63 − n）個 token、版本 7 取最後 `ctx − 2 − n`（62 − n）個 token（預留 1 格給尾端 `[EOS]`），截完開頭是邊界再丟一個；無剩餘空間時是空字串。同一段的所有候選共用一把鍵、按最長的候選截，所以整條序列不超過 ctx。預測列（`key_for_pred` 與詞鏈查詢 `key_for_pred_chain`）不附 `[EOS]`，版本 7 仍維持 `ctx − 1 − n` 預算以保住 `PredCache` 前綴快取不提早位移。
4. 政策鍵：第 3 步的長鍵含 ≥ K 個漢字時用它；否則用出貨的鍵（`context_key` 作用在 L 個字元上，`SENTINEL` 當空，同樣照 n 截）。
5. 送進模型的序列：`[BOS]`、鍵的每個 token、候選（版本 7 重排且候選非空時尾端另加 `[EOS]`）。鍵的位置裡漢字查字表（字表外是 UNK），NUL 在版本 6 是 id V − 1、在版本 7 是 id V − 2（`[SEP]`）；版本 7 的 `[EOS]` 是 id V − 1；候選的每個字元一律查字表，字表外（含 NUL）是 UNK，永遠不會變成 `[SEP]` 或 `[EOS]`。LL 算候選的 token（版本 7 重排含尾端 `[EOS]`）。

不支援 `ctxbs`（見評測 CLI 一節）。殼讀什麼、核心保留什麼（`left_full` 只留 L 個字元）、清除與不外流的規則都不變，版本 6 的重排工作也只帶最後 L 個字元。

### 5.3 英文前文

英文前文表（見 `docs/spec/english-mixed.md`）在新組字區的游標起點也生效：`english_before(0)` 看 `left_full` 是不是上述的英文詞結尾，是就取小寫的詞；`left_full` 被截過（`left_cut`）且英文詞從第 0 個字元開始時不算（可能是半個詞）；`"Joe "` 生效，`"Joe  "`、`"Joe1"`、`"J"` 不生效。組字區有單位時看單位，不看前文。英文前文不改變解碼、重排輸入與學習。

## 6. 引擎的重排工作

### 6.1 產生

`refresh_lm` 的尾端，在小模型已載入、重排開、降權表開（`jobs_on`）時，對每一段自由段：

1. n-best 至少 2 條，且候選池（3.1，有自訂詞時只收留著它們的路徑）至少 2 條；
2. 通過學習守門（3.4）；
3. 句首單字紀錄（SINIT）：有紀錄的段，候選池、n-gram 分數、第一條與守門看的路徑都用不看句首單字紀錄的解碼；另一次抬升的解碼只用來找含學到的字的路徑，那條路徑以不抬升的 lp 與分數換進池（取代池的最後一條，不取代第一條）。第一條有自訂詞時，只找同樣留著它們的路徑（3.1）。偏好由融合分數的學習項帶出（3.4）。

一個工作含：世代號、`Arc<TinyLm>`、該檔的 (α, τ, δ)（`model.params(profile, level)`）、常談表（`applies` 成立才帶）、強度、學習項的倍率（出貨為 1）、前文（宣告 L 的模型：`left_full`；否則 `left`）、各段（在 `path` 裡的起點、候選路徑 `(詞, lp, 降權 δ, 音節數, 是否 SINIT 標記, 是否混合詞標記)`、n-gram 分數、`b`、層、手動詞遮罩 `masked`、精選詞防拆計數 `broken_curated`、前文重現的加分 `bonus`、重排索引 `order`、這一段與前一段之間的顯示文字 `gap`）。各段的每一欄都照解碼器的順序存（池在 `sinit_swap` 之後的順序；`paths[0]` 是顯示中的那條，`ng` 是解碼器的分數、不含加分）：`masked` 是建工作時對 `paths[0]` 與它實際用的讀音算的 `manual_mask`，`broken_curated` 是建工作時依 `view` 順序（有 `order` 時以 `view[0]` 為錨點，否則以解碼器順序）算好的 `broken_curated_counts` 並存回解碼器順序，`bonus` 是每條的 `RecurGrams::pool_bonus`（這一項不生效時全 0），`order` 是 `lm::pool_order` 給的重排後第 k 名在 `paths` 裡的索引（不重排時是空的）。字對集合、它的指標與那個數都不進工作（3.1.1、5.2）。注音排列的工作在這次呼叫收尾時另外拿到一個盤子，放著前面的工作已經算過、這一次還用得上的分數（6.3）。沒有任何一段可重排時不產生工作。**每一段都是確定的空工作時也不產生工作**（注音的 `refresh_lm` 與拼音的 `pinyin_refresh`；雙拼不在此列）：一段算確定的空工作，要 `order` 是空的，且 `TinyLm::stretch_skips_confident` 成立，也就是 3.3 的 `rerank`（或 4 的 `rerank_colloquial`）必定不跑前向就回 `Ok((0, None))`：取同樣的 n，n < 2；或 `params` 合法、前 n 個候選都不超過 `max_rerank_cand_len()`（版本 1–6 為 `ctx − 1`、版本 7 為 `ctx − 2`）字元、`b[..n]` 全為 `0.0`、`ng[0] − ng[1] ≥ τ_eff`（帶常談時前 n 條的 `col` 都有限才用該檔的格 τ，否則用聊天表頭的 τ；不帶常談時用工作的 τ）。比較式就是那兩個函式自己的 `ng[0] − ng[1] ≥ τ_eff`：差值是 NaN、或任一 `b` 非零或是 NaN，都不算確定；τ = +∞ 時只有差值也是 +∞ 才算（和 `rerank` 相同）。這樣的鍵不留 `RerankPending`，同一時間的預測列工作照樣用會意排序（`docs/spec/prediction.md` §3.3 第 8 步）。只要有一段不是確定的空工作，整個工作照舊含全部各段（前面各段選定的字仍接進後面各段的 `before`）。只有最新一次的工作留著；`take_rerank_job` 交出一次。

### 6.2 世代與作廢

每個工作帶產生時的世代號（整個程序共用的 `AtomicU64` 取號，重建的引擎不會重用號碼）。以下會換新號、作廢待處理與進行中的工作：每次重新解碼（`refresh`）、`clear_all`、`load_lm`、`set_lm`、`load_tinylm`、`load_colloquial`、`set_rerank`、`set_rerank_level`、`set_profile`、`set_demote`、學習開檔與清除、自訂詞開檔與每一次增刪清除（包括沒有做完的刪除）、開始圈選（`docs/spec/keys-and-composition.md` §4.1.7；之後擴大、縮小或取消圈選都不換）、`set_learning_read` 換值、評測用的 `set_learn_guard`、`set_reading_decode`、`set_recur` 與 `set_pool_recur`。

不作廢：`set_learning`（不改解碼，只管選字要不要記下來）、`set_left_context`、游標移動（開始圈選的那一次除外）、未完成的注音符號、進入預測列、直通鍵。這些之後算完的結果照樣套用，所以「打得快」時 Enter 送出的是重排後的字而不是 n-gram 的字。

### 6.3 執行

`RerankJob::run` 只用工作裡的資料，不碰引擎，可在任何執行緒；`RerankJob`、`RerankResult` 是 `Send`（編譯期斷言，沒有 `unsafe impl`）。依序處理各段：`before` = 前文 + `gap` + 前面各段選定的字；`key = model.key_for_len(before, 這一段送去重排的候選（前 TOPK 個）裡最長的字數)`；聊天且 `applies`（工作建立時已判斷）用 `rerank_colloquial`，否則用 `rerank`；錯誤（含 `TooLong`）選 0（`paths[0]`）。`order` 不是空的時，候選、詞、`ng'`（`ng + bonus`）、`b` 與 `masked` 照 `order` 組一次再交給重排函式，選中的位置 p 先檢查 `p < order.len()`（超出就當成沒有選到別的候選，也就是重排後的第一名）再對回 `paths` 的索引；`overturned` 與 `sinit_diag` 在重排後的陣列上算（錨點是重排後的第一名）。`order` 是空的時和沒有這一項的時候相同。每段記下起點、預期的詞列（n-gram 第一條）、選中的索引（一律是 `paths` 的索引，0＝不換）、選中路徑、用的 key。測試介面 `candidates()`、`ng_scores()`、`sinit_weights()` 回解碼器順序，`pool_order()`、`pool_bonus()` 回 `order` 與 `bonus`（都只有 Rust API，不在 `shanjie.h`）。工作與結果含候選文字，沒有 `Debug`、不寫進任何紀錄。

**前面各段的分數留給下一鍵**（只有注音排列；`core/src/engine/stretch_scores.rs`）。標點把一段組字切成幾段，多打一個音節通常只改變最後一段；前面各段的前文鍵與候選都和上一個工作相同，就不再問小模型。

- 一個工作一個盤子（`ScoreTray`），引擎另外指著最新工作的那一個。第 i 格放第 i 段：前文鍵、實際送進 `rerank_ll` 的候選（照 `order` 排過、取前 `TOPK` 個，順序也算）、各候選的分數，與這一段選定的候選。工作每算完一段就放進自己的盤子，不論結果之後有沒有套用。最多 `MAX_SYLLABLES / 2` 格，之後的段每次照算。
- 收尾：每次 C 介面呼叫的最後（`Engine::close_call`），這次呼叫重新解碼過才做一次；一鍵可能解碼好幾次，只看最後一次。先關掉舊盤子，再從第一段起一格對一段比：候選逐字相同，而且前文鍵等於用現在的前文、`gap` 與前面各格選定的候選重新算出來的鍵，才留。第一個不同的連同它後面全部丟掉：前面的字一變，後面每一段的鍵都變了，留著的鍵裡還會有已經不在的字。留下的放進新工作的盤子；沒有工作就全部丟掉。
- 執行：第 i 段的前文鍵與候選和第 i 格逐字相同、那一格又有分數，就用它代替那一次 `rerank_ll`（`TinyLm::rerank_known`、`rerank_colloquial_known`）。τ、常談、學習項、遮罩、防拆與 δ 都在分數之後，照樣重算。同一個模型、同一批輸入算出的分數逐位元相同，所以選字、分數與輸出都和重算相同。
- 格子裡沒有分數、下一次照算的：不必問小模型的段；算的時候有乘法離開平常的路徑（速度優先時 slab 拿不到、SME 執行期失敗，見 2.4），末幾位可能不同，那次的分數只用在那一次。
- 清除（`Engine::forget_scores`）：清掉解碼快取的每一處（前文換了或清了、清除選字記憶、自訂詞開檔或有增刪、組字結束）、送出了字或組字空了的每一次收尾、換小模型、`trim_memory`（組字開著也清）、引擎釋放。清除是關掉盤子：在等的、在跑的、跑完沒有人來拿的工作指的是同一個，都不能再放東西進去；正在跑的那一次手上的一份，跑完就放掉。內容放掉前先填 0（`docs/spec/privacy.md` §5.2）。
- 雙拼與漢語拼音的組字只有一段、每鍵都變，工作不帶盤子。

### 6.4 套用

`Engine::apply_rerank(result)` 回傳 `None`（不改變）的情形：世代號不同；候選窗開著（雙拼 `layout = 2` 與漢語拼音 `layout = 3` 例外：頁首第 0 項且未展開 `candidate_selected == 0 && candidate_first == 0 && candidate_columns == 0` 時允許套用，移動選取、翻頁或展開後則不套用）；預測列已進入（`pred_sel` 有值，不踢掉使用者在列裡的選取）；任一段的 `path` 已不是工作建立時的詞列（核對起點起的每個詞）；每一段都選 0。否則從右到左把選中路徑換進 `path`，重建 `display`，預測列只在套用當下非空時才重算（被按鍵規則清掉的列不會因套用而再出現），回傳新的輸出。注音排列下音節、游標、固定詞與候選窗不動；雙拼下則一併無條件重建頁首未展開候選清單使第 0 項與畫面重排結果一致且不重複（保持 `candidate_selected == 0 && candidate_first == 0 && candidate_columns == 0`），確保空白鍵（`flypy_choose(0)`）一律送出畫面上的重排文字。之後選字時記下的前文（`pre`）用重排後的文字。

送出（Enter、自動送出、`reset`）一律送畫面上的內容；還沒套用的工作因世代號改變而作廢。

### 6.5 組字區上限

組字區一次最多 `MAX_SYLLABLES`（128）個單位。自由段的長度窗 W = 會意的 ctx − 3（沒有模型時 61）：一個鍵或選字會讓自由段超過 W 時，先把它的開頭凍結到 W − 16 個字元（凍結成固定詞），再解碼；所以工作看到的每一段都放得進模型的視窗，不會落到 `TooLong`。重排開或關、有沒有小模型都照此。細節見 `docs/spec/keys-and-composition.md`。

## 7. C ABI

宣告在 `core/include/shanjie.h`，實作在 `core/src/ffi.rs`；總則（碼 4 的處理、輸出所有權、不寫 log）見 `docs/spec/c-abi.md`。每個匯出都包 `guard`（攔 panic）。

| 函式 | 行為與回傳碼 |
|---|---|
| `shanjie_engine_load_tinylm(engine, path)` | 0 成功；1 engine 或 path 為 NULL；2 路徑不是 UTF-8；3 讀檔失敗、格式錯、沒有載入 n-gram、配對不符（2.3）；4 內部錯誤（引擎重設）。失敗時引擎維持原本的小模型（或沒有），n-gram 照常用。不改 `set_rerank`，不改目前顯示 |
| `shanjie_engine_load_colloquial(engine, path)` | 回傳碼同上；失敗時保留原本的表；作廢進行中的工作 |
| `shanjie_engine_set_rerank(engine, enabled, out)` | `enabled` 0 或 1（其他回 2，狀態不變）；回傳組字快照，關掉時畫面立刻回到 n-gram 的結果 |
| `shanjie_engine_set_rerank_level(engine, level, out)` | 0 保守、1 標準、2 積極；大於 2 回 2（狀態與世代不變）；沒有小模型或模型是版本 1、2 時只記下等級（回 0，實際用標準組）；`load_tinylm`、`load_lm` 保留記下的等級；回傳快照 |
| `shanjie_engine_rerank_levels(engine, *levels)` | 位元遮罩（bit0 保守、bit1 標準、bit2 積極）：沒有小模型 0、版本 1 或 2 為 2、版本 3 以上為 7（不管值是否與標準相同、也不管設定）；engine 或 levels 為 NULL 回 1；不改任何狀態，所以回 4 也不重設 |
| `shanjie_engine_rerank_take(engine, *job)` | 交出最新的工作一次；沒有工作回 0 且 `*job` 為 NULL；`job` 非 NULL 時一律先設 NULL；engine 或 job 為 NULL 回 1；4 時引擎重設且 `*job` 為 NULL。交出的每個工作都要由呼叫端 `free` 恰好一次 |
| `shanjie_rerank_run(job)` | 0 成功；1 job 為 NULL；4 攔下的 panic（沒有碰任何引擎，組字不變，不留結果，連同一個工作更早一次的結果也清掉）。不需要引擎，可在任何執行緒，引擎已釋放後仍可 run 或 free；不可取消，新按鍵只能讓結果作廢 |
| `shanjie_engine_rerank_apply(engine, job, out)` | 取走工作裡的結果：有改變回 0 與快照（handled 1，commit ""）；沒有結果（還沒 run、run 回 4、已套用過）、過期、組字已不是工作建立時的、候選窗開著（雙拼 `layout = 2` 與漢語拼音 `layout = 3` 頁首第 0 項且未展開時除外）、預測列已進入、每段都選 0，回 `SHANJIE_NO_CHANGE`（5）且 `*out` 為 NULL；NULL 參數回 1；4 時引擎重設。不釋放工作；同一個工作第二次 apply 一律回 5 |
| `shanjie_rerank_free(job)` | `NULL` 不做事；run 回傳之後可在任何執行緒呼叫 |

`take`、`run`、`apply` 的非 0 碼不代表按鍵直通（它們沒有對應的按鍵）。結果放在 `Mutex<Option<RerankResult>>`，`apply` 用 `take()` 取走，所以即使殼違規讓 run 與 apply 同時發生也不會有資料競爭。未定義行為：同一個工作 free 兩次、free 之後再 run 或 apply、free 一個不是 `take` 交出的指標、run 進行中同時 apply 或 free、同一個工作同時在兩個執行緒使用。工作內有候選文字與前文：不記 log，`load_tinylm` 的路徑也不記。

`shanjie_engine_set_left_context(engine, utf8)`：見 5.2。

## 8. 殼（macOS，與 Windows 的常駐程序）

### 8.1 佇列

- `Shell` 必填一個 `RerankRunner`：App 傳 `QueueRerankRunner`，在 label 固定的 `DispatchQueue`（QoS `.userInitiated`：使用者在組字區等這個結果；`.utility` 在每個核心都忙時，一個工作的排隊加計算從約 50 ms 拉長到 2 秒以上）上跑 `shanjie_rerank_run`，跑完回主執行緒；測試傳自己完成的 runner。
- 每次把引擎輸出套到組字區之後呼叫 `take`；一次只跑一個：已有在跑的，新工作留著（只留最新一個，被取代的立刻 free），跑完再接著跑。`take` 回非 0 與 `apply` 回 4 一樣處理（清組字區與候選窗，只記回傳碼）。
- 完成時在主執行緒：用 weak 參照以 `===` 確認 session 仍擁有組字、引擎仍是目前的那個（不用位址比較，不強參照舊引擎），開關仍開，才 `apply`；0 套用輸出、5 不做事、4 照處理碼 4。核心的世代號是第二道防線。無論結果為何，完成處理一進來就用 `defer` 清掉「執行中」並接著跑留著的工作，不會卡住。
- 工作由 Swift 包裝類別持有：原始指標私有，只提供 `run()`（nonisolated）與 `apply(on:)`（主執行緒）；`deinit` 呼叫可注入的 free 函式，所以每條路徑（被取代、引擎重建、開關關掉、過期、碼 4、正常套用）都恰好 free 一次；runner 的 closure 持有包裝物件而不是指標。`@unchecked Sendable` 的三個不變條件：一次只跑一個；apply 只在 run 回傳之後；free 只在 deinit。
- 主執行緒不無限期等背景。唯一的等候依排列分開：標準／倚天排列在按 `Enter` 時等候（候選窗沒開時），雙拼 `layout = 2` 與漢語拼音 `layout = 3` 僅在無修飾鍵的空白鍵且候選列位於頁首第 0 項未展開（`candidateSelected == 0 && candidateFirst == 0 && candidateColumns == 0`）時等候（按 `Enter` 直接送出原始字母，不等候）。只要這個 session 有重排工作在跑或排隊時，主執行緒最多等 `ENTER_RERANK_WAIT_MS`（100 ms，整次按鍵一個期限），用每個工作各自的信號量（`run()` 回傳後才發訊號），等到就套用，等不到就送出畫面上的字。
- 殼不寫任何與工作有關的 log：run 非 0 時只記碼。

### 8.2 開關與強度

- 「語意校正」：選單項目與設定視窗開關；存在使用者偏好 `rerank`，沒設過＝開；關掉時丟掉等待中的工作並立刻回到 n-gram 的結果。降權表關閉，或小模型沒載入（`rerankAvailable` 為假）時，開關反灰（打勾仍顯示存著的選擇），因為核心此時不產生工作。
- 強度：設定視窗在開關下面的三段選擇（保守／標準／積極，標籤「強度」），存為偏好 `rerankLevel` 的字串（`conservative`、`standard`、`aggressive`；沒設或不認得的值＝標準）。永遠顯示三個選項；語意校正關閉、開關反灰，或載入的模型沒有保守與積極兩組（遮罩缺 bit0 或 bit2）時整個控制反灰。改了立刻送給引擎並套用回傳的快照；選單沒有強度項目。
- 每次 `build()` 建引擎：`set_rerank(rerankOn)`、再 `set_rerank_level(儲存的等級)`（在 `load_tinylm` 之後、`engine = e` 之前），然後讀 `rerank_levels` 給設定視窗用。

### 8.3 載入與打包

- `build()` 在 `load_lm` 成功後載入 `Resources/tinylm.sjtl`（檔名是 `Shell.tinyLMFile` 常數，路徑只從 bundle 的 Resources 接，沒有 init 參數、偏好鍵或環境變數能指到別處，也不下載），成功再載入 `Resources/colloquial.sjlm`（4.6）。檔案不在或載入失敗：照常用 n-gram（不重排）、不中斷建引擎，只記一行靜態字串加碼。
- `scripts/build-app.sh` 要求 `data/lm/tinylm.sjtl` 存在且雜湊等於 `data/tinylm.sjtl.sha256` 才打包；`scripts/check-app.sh` 檢查 bundle 裡的檔與記的雜湊（不是與 `data/lm/` 的檔互比，那只證明複製正確），並執行 selftest。CI 的 `shell` job 與發版 workflow 下載同一組模型後核對。換會意檔的時候 `.sjtl` 綁的 n-gram 與 KN 雜湊要一起對，否則語意校正會靜靜地沒載入——selftest 會抓到。

### 8.4 selftest

`shanjie --selftest`（`Selftest.swift`）在重排相關處要求：

1. 載入小模型回 0；聊天設定、標準強度、無前文、載入 ACG 與 IT 詞包的引擎，打 dev302 第 65 列（`ㄨㄛˇ ㄉㄥˇ ㄧ ㄒㄧㄚˋ ㄗㄞˋ ㄍㄨㄛˋ ㄑㄩˋ`）：重排開時是「我等一下再過去」，關時是「我等一下在過去」（逐鍵「取 → 算 → 套用」同步驅動）。
2. 載入常談表回 0，重排開、前文「這間店的蛋糕很好吃」，打第 108 列：「你要不要嚐嚐看」。

沒載入模型、模型配不上、常談沒作用時 selftest 失敗，所以語意校正與常談不會靜靜地沒作用地出貨。selftest 不寫檔、不碰偏好。

### 8.5 Windows 的常駐程序

Windows 版的殼分成兩半：引擎在常駐程序 `shanjie-host.exe`，每個 App 裡的文字服務 DLL 是它的客戶端（`docs/spec/windows-tip.md` §5）。重排工作的四個呼叫都在常駐程序（`windows/host/src/engine.rs`、`rerank.rs`），和 8.1 的佇列對應如下：

- 引擎建好後 `set_rerank(1)`（登錄值 `Rerank` 是 0 時 0），強度是核心預設的標準；不傳前文（`set_left_context` 不呼叫），所以會意只看組字區裡的字。
- **取**：每處理完一個按鍵，握著引擎鎖時 `take`。一次只跑一個：整個程序一條重排執行緒（低於一般的優先順序），只呼叫 `run` 與 `free`，不碰引擎、不拿引擎鎖。新工作取代排隊中的舊工作，也取代已跑完還沒套用的舊工作；正在跑的那一個標成不要，跑完由重排執行緒釋放。
- **套用是拉取，不是完成時回主執行緒**：跑完的工作等擁有者 `(連線, ctx)` 的客戶端來問（`Poll`），那時才在引擎鎖裡 `apply`：0 把整個組字當快照回給客戶端（客戶端確認寫入之前，常駐程序留著同一份），5 回「沒有變化」。客戶端在帶旗標的按鍵回應之後每 30 ms 問一次、最多 600 ms，在非同步 edit session 裡問與寫（`docs/spec/windows-tip.md` §5.4）。非擁有者的問只得到固定的回應。
- **Enter（非雙拼）及雙拼空白鍵**：同 8.1 的等候，由常駐程序做：標準／倚天排列在擁有者按 `Enter` 且候選窗沒開時，或雙拼 `layout = 2`／漢語拼音 `layout = 3` 在頁首第 0 項且未展開（`candidate_selected == 0 && candidate_first == 0 && candidate_columns == 0`）時按無修飾鍵空白鍵（按 `Enter` 直接送出原始字母，不等候），已跑完的工作直接套用；排隊中或正在跑的最多等 100 ms（等的時候放掉引擎鎖），等不到就送出畫面上的字。背景輪詢端 `Poller` 在一般排列接受未開候選窗（`candidate_selected == -1`）之重排快照，於 `config.layout == 2 || config.layout == 3` 時照常輪詢重排結果，客戶端除未開窗（`candidate_selected == -1`）外另放行頁首第 0 項且未展開（`candidate_selected == 0 && candidate_first == 0 && candidate_columns == 0`）之快照。
- **釋放**：工作由一個在 `Drop` 裡 `free` 的型別持有，同時只在一個地方（排隊格、重排執行緒手上、跑完格），所以每條路徑恰好 free 一次：正在跑的只由重排執行緒 free（跑完時在重排鎖裡核對擁有者與工作的號碼，不要就自己 free）；其餘由連線執行緒在重排鎖裡 free（被新的 `take` 取代、換擁有者、`Release`／`Reset`、斷線、組字結束、套用之後）。
- 鎖的順序固定是引擎鎖 → 重排鎖。`take` 或 `apply` 回 4 時引擎已自己重設：擁有者清掉，客戶端下一個鍵照換擁有者處理。常駐程序不寫任何與工作有關的 log。
- 驗證：`windows/host/src/rerank.rs` 的單元測試與 `rerank_tests.rs`（對真的核心），`windows/tip/src/poll.rs` 的單元測試（`docs/spec/windows-tip.md` §5.11 第 12 點）。

### 8.6 計時建置（macOS，只用來量測，不出貨）

- 這個旗標另外帶進預測列的計時紀錄（`docs/spec/macos-shell.md` §14.4），它預設關、要用偏好鍵打開；本節以下只講語意校正的計時。語意校正的計時一啟動就記每個鍵的時刻，安全輸入期間也不停：計時建置只裝在量測用的機器上，不在那裡打密碼。
- 編譯旗標 `SHANJIE_TIMING`：計時的程式碼全部在 `#if SHANJIE_TIMING … #endif` 裡（`Timing.swift` 與殼裡各個既有程式點旁邊的幾行），拿掉這些區塊後原始碼和沒有計時時逐字相同；不改任何分支、順序、佇列或優先順序。出貨的 App 不帶這個旗標：`scripts/build-app.sh` 只在 `SHANJIE_TIMING=1` 時加 `-Xswiftc -DSHANJIE_TIMING`，並拒絕和 `SHANJIE_RELEASE_BUILD` 同時設。測試是 `make test-swift-timing`（CI 的 `swift` job 多跑一次帶旗標的測試，testcase 數要比不帶旗標的多）。
- 寫入：事件是幾個整數，存進預先配置的固定緩衝（65,536 筆）；主執行緒與重排佇列只用 `os_unfair_lock_trylock`，拿不到鎖或緩衝滿了就不寫、把略過計數加一（計數有自己的 `OSAllocatedUnfairLock`，只包一次加法）。另一條 `.background` 序列佇列每 2 秒取走緩衝（持鎖時只交換指標），每筆用 `Logger`（subsystem `com.nyanako.inputmethod.shanjie.timing`、category `t`）的 `.notice` 寫一行。不寫檔。
- 每行只有數字與 tab：`<事件>\t<uptime 微秒>\t<欄位…>`，沒有任何文字、讀音、候選或前文。

| 事件 | 時刻 | 欄位 |
|---|---|---|
| 1 | 按鍵進 `Session.send` | 按鍵序號（每次 `send` 加一） |
| 2 | `send` 回來 | 按鍵序號、這一鍵有沒有呼叫 `setMarkedText`（1／0） |
| 3 | 取出重排工作 | 工作序號、正在處理的按鍵序號（不在 `send` 裡是 0） |
| 4 | 工作在重排佇列開始跑 | 工作序號 |
| 5 | `run()` 回來 | 工作序號、回傳碼 |
| 6 | 工作的終點（每個工作剛好一筆） | 工作序號、原因碼 |
| 7 | Enter 的有界等待（每次 Enter 一筆，沒有東西可等時三欄都是 0） | 等了幾微秒、等到幾個工作、是否逾時（1／0） |
| 8 | 每次寫出的最後一行 | 到目前為止略過幾筆、到目前為止寫出幾行事件 |
| 9 | `Shell.trimMemory()` 開始（LOWMEM-DEFER-1） | 花了幾微秒、原因（1 記憶體壓力，2 其他，例如 60 秒閒置） |
| 10 | 打字中收到、延後的記憶體壓力事件（LOWMEM-DEFER-1） | 到它的修剪開始隔了幾微秒；緊接著就是那次修剪的 kind 9 |

- 事件 6 的原因碼：0 套用而組字區有改變（時刻是那次 `setMarkedText` 呼叫回來的時刻，不是客戶端畫完）、1 套用但沒有改變（碼 5）、2 套用回其他碼、3 等著的時候被新工作取代、4 引擎重建、在原來的引擎上換排列或雙拼方案，或 session 不符而丟掉（原地換的時候只有等著的工作記 4；正在跑的工作因為引擎沒有換掉，跑完回來 apply 是過期，記 1）、5 語意校正關掉而丟掉、6 `run()` 的回傳碼不是 0。殼結束時還在跑或等著的工作沒有終點。
- 驗證：`TimingTests`（只在旗標下編譯）：寫出的行只有數字與 tab、各事件的欄位數；寫入不等鎖（另一條執行緒持鎖時 `record` 直接回來、略過計數加一）；七種原因碼各造一次，每個事件 3 剛好一個事件 6、每個事件 1 都有事件 2；Enter 一次一筆；App 的佇列 runner 上同一個工作的 3、4、5、6 依時間排列；`start()` 建的定時器在背景佇列觸發 flush，handler 不帶主執行緒隔離（`testTheTimerFlushesOffTheMainThread`，handler 寫成主執行緒的閉包時測試程序會中斷）。

## 9. 評測 CLI 與重播

- `--tinylm FILE.sjtl`：用 `load_paired` 載入；n-gram 雜湊不符、KN 側檔不符、`--no-classes`、`--no-demote` 都是錯誤（α、τ 只對辨類與降權表開著的分數成立）。每列取候選池（3.1）的前 8 名重排，top1、`--rowstats`、摘要行都用重排後的第一名；前文鍵用 `tl.key_for_len(ctx, 那一列候選池裡最長的候選字數)`（`--context` 時；不加 `--context` 時為空；版本 1 到 5 忽略第二個參數，等於 `key_for(ctx)`）。摘要行設定標記加 `+tl:<檔 SHA-256 前 8 碼>`，版本 6 的邊界格式加 `+sep:<K>`，版本 7（`SJTL0007`）再加 `+eos`（即 `+sep:<K>+eos`）。CLI 不實作研究端的 `ctxbs`（在 cdev、ctune 這類前文欄是一段連續漢字、沒有標點的集合上，研究端對政策鍵的長鍵補一個非漢字再取；產品裡殼傳的是原文、含標點，不需要）：版本 6／7 在這兩份集合上的 CLI 讀數和研究讀數不同。
- `--rerank-level conservative|standard|aggressive`（預設 standard）：需要 `--tinylm`（沒有 `--tinylm` 時任何值都是用法錯誤）；用在版本 1、2 的檔且不是 standard 時結束碼 2 並說明；不是 standard 時摘要行在 `+tl:…` 後加 `+rl:conservative` 或 `+rl:aggressive`。`tools/bench.py` 與不在本 repo 的研究工具因此把它當作不是出貨設定。
- `--tinylm-scores OUT`：每列一行 JSON，只有數字沒有文字：`i`、`n`、`ng`、`ok`、`ed`、`glen`、`c`（選中的索引，沒重排為 0）、`ll`（n ≥ 2 的列）、`masked`（手動詞遮罩擋掉的索引，空也寫）；有 `--colloquial-core` 且常談實際跑過的列最後多 `col`（4.6）。此旗標（含 `--tinylm-scores-topk`）一律呼叫 `TinyLm::rerank_with_ll`／`TinyLm::rerank_colloquial_with_ll`，不略過把握段，讓每列 n ≥ 2（且未超長）的候選都保留完整 `ll`（與常談 `col`）。有模糊音位元時 `n`、`ng`、`ok`、`ed`、`ll`、`masked` 列的是候選池，`c` 仍是 n-best 的索引。前文重現的加重（3.1.1）重排過的列：各欄照重排後的順序，`ng` 寫加分後的 `ng'`，`idx` 是各項對應的 n-best 索引（紀錄裡只有一個 `idx`），`c` 仍是 n-best 索引，`masked` 是對解碼器第一名算、照重排排列的遮罩；沒有重排的列和以前相同。`--tinylm-scores-topk N`（研究用，N ≥ 8）把 `ll` 延伸到前 N 個候選，不改其他欄位；需要 `--tinylm-scores`，不能與 `--fuzzy` 並用。`--tinylm-scores` 與 `--set holdout` 不能並用（逐候選記錄是調 α、τ 的資料）。
- `--tinylm-paired`：見 4.6；常談項對 `--tinylm` 給的模型照出貨方式作用，`col` 欄也在這種列出現。
- 前文重現的加重（3.1.1）：有 `--context` 與 `--tinylm` 時預設生效，摘要行標記是 `+recur+pr`；`--no-pool-recur`（評測專用）只關這一項（標記 `+recur`），`--no-recur` 兩者都關（沒有 `+recur`）；沒有 `--tinylm` 時沒有候選池，這一項不存在、輸出和 `--no-pool-recur` 逐位元組相同。`--pool-mask-diff FILE`（評測專用，需要 `--context` 與 `--tinylm`；和 `--no-recur`、`--no-pool-recur` 並用時檔案一定是空的，所以拒絕；檔案是逐列的輸出，和 `--set holdout` 並用也拒絕）：把「遮罩不同的列」的列號寫進檔（只有數字），摘要行的字典最後多 `'pool_mask_diff': <列數>`（沒有這個旗標時不出現）。遮罩不同的列：這一列有重排，而且探索片的算法（以重排後第一名為保護基準、讀音取它的路徑）算出的遮罩和這一片的遮罩（對解碼器第一名算、照 `order` 排列）在任何位置不同；或這一列因為重排後第一名被遮罩而沒有重排。
- `--picks FILE`（有沒有 `--tinylm` 都可用）：每列一行 `列號\t名次\t句子`，行數等於 rowstats，照列號順序（`--threads` 時也是）。名次是送出的那一句在這一列 n-best 的索引（0 是 n-gram 第一名，和 `--tinylm-scores` 的 `c` 同一個索引）；句子是這一列算對錯用的那一句（`top1_sha256` 用的同一份）。`--fuzzy` 時沒有任何讀音覆蓋的列寫 `列號\t-\t`。檔裡有列的內容，所以和 `--dump` 一樣在 `--set holdout` 時拒絕（讀任何檔之前）；rowstats 不變。
- 候選比模型上限長（版本 1–6 為 ctx − 1，版本 7 為 ctx − 2）的列保留第一名並在 stderr 計數；既有的 `tinylm: rerank n=... p50=... p95=...` 延遲行（格式逐字不變，含載入時間與前後記憶體）只統計實際跑過前向計算的列：把握段跳過的列不計入 n、p50、p95，所以和略過把握段之前的版本比，量的是不同的一群列；沒有任何列跑過前向計算時不印這一行。只要載入 `--tinylm`，在 `tinylm: rerank` 行之後（與是否為 0 列無關）另於 stderr 印出獨立一行 `tinylm: backend=<sme|route-a|plain>` 記錄實際選用的 logits 路徑；另有測試專用（不出貨、不在預設 features 內）的 cargo feature `tinylm-force-route-a` 可在有 SME 的機器上強制 CLI 走路線 A，啟用時 core 會匯出 `SHANJIE_FORCE_ROUTE_A` 符號（`scripts/check-app.sh` 看到即拒絕）並在編譯期斷言 `SHANJIE_RELEASE_BUILD` 未設定。未帶 `--tinylm-scores` 時另印獨立一行 `tinylm: rerank skipped=<N>`（只計入 `n ≥ 2`、未超長且 `ll` 為 `None` 的把握跳過列，全部列都跳過時仍照印）；帶 `--tinylm-scores` 時不跳過，不印這一行。
- `shanjie-replay` 的重排選項：`--rerank each|final`、`--no-tinylm`、`--learn-guard on|off`、`--rerank-level`、`--colloquial`、`--no-colloquial`、`--no-pool-recur`（`Engine::set_pool_recur(false)`；標記規則同 CLI：有小模型時 `+recur+pr`）；引擎照 App 建（降權開、重排開、標準強度、載入常談表），所以重播的選字與 CLI 在同條件下相同。詳見 `docs/spec/evaluation.md`。

## 10. 驗證

- **核心**（`make test-rust`）
  - `core/tests/tinylm_tiny.rs`：LL 對 numpy（`ll_matches_numpy_on_both_files`，|ΔLL| < 1e-4）、批次不改 LL、前文長度規則、各版本檔頭讀值與壞檔（任何前綴長度、magic 與版本交叉、壞值、長度差 1 byte）都是 `Format` 不 panic、`pick` 的手算案例與 δ 邊界（含等號）、`pick` 對 `pick.tsv` 逐列相同、`rerank` 把檔頭的 δ 傳給 `pick`、版本 2 到 4 除檔頭外與前一版相同、KN 配對（`load_paired_binds_the_kn_side_file`）、版本 5 的前文長度與 key（`v5_declares_the_left_context_length`、`v5_keys_with_the_raw_last_l_characters`、`a_long_candidate_sees_only_the_tail_of_a_declared_key`）、版本 6（`v6_declares_the_boundary_format_and_k`：旗標、K、字表長度與壞檔；`v6_matches_numpy_on_the_boundary_format`：LL 對 `items-v6.tsv`；`only_a_boundary_models_key_reads_nul_as_sep`；`the_sep_key_golden`；`key_for_len_is_key_for_without_the_boundary_flag`：版本 1 到 5 逐位元組不變）、版本 7（`v7_declares_boundary_and_eos`：flags=3 嚴格拒載矩陣、V=4/5、`ctx=2` 不 panic、v6↔v7 交叉 relabel；`v7_matches_numpy_on_rerank_and_pred`：對 `items-v7.tsv` 核對重排含 `[EOS]` 與預測列不含 `[EOS]`；`v7_nul_is_sep_at_v_minus_2_and_eos_at_v_minus_1`）；`core/src/tinylm.rs` 的 `v7_prefix_kv_and_rerank_and_pred_bar_invariants`、`v7_v10379_logits_and_vforce_zero_ulp_parity` 與 `mode_a_mul_logits_zero_ulp_parity_zero_and_nonzero_c`（含 `V=2187` 尾塊 139）；`core/tests/engine_rerank.rs` 的 `a_boundary_model_keys_each_stretch_with_key_for_len`；`cli/tests/tinylm.rs` 的 `a_boundary_model_keys_cli_rows_with_key_for_len` 與 `a_v7_eos_model_keys_and_scores_cli_rows`。
  - `core/src/colloquial.rs` 單元測試：sigmoid 不溢位、融合相對錨點且閘門讀 ll_0、`fused_pick_uses_the_registered_cell`、`each_level_picks_with_its_own_cell`、`the_term_weighs_the_same_at_every_alpha`（權重與 α 無關）、非有限 col 退回 plain pick 與遮罩在退路上也有效、學習項在每條路徑上都在。
  - `core/tests/colloquial.rs`：`lc`、`k`、`col` 在合成表上的手算值、疊加層與基本詞表都有的詞不算 k、詞包列只在給定時算、`rerank_colloquial_fuses_with_the_levels_cell`、`a_non_finite_col_falls_back_to_the_levels_header_triple`。
  - `core/tests/engine_colloquial.rs`：`the_term_applies_only_under_its_conditions`、`applies_is_chat_and_the_paired_model`、`each_level_uses_its_own_cell`、`load_order_does_not_matter`、`load_colloquial_turns_the_first_word_estimate_on`、`a_failed_load_changes_nothing_but_the_job`、`k_counts_the_pack_words_the_engine_was_built_with`、`the_colloquial_term_stands_alone`。
  - `core/src/tinylm.rs` 與 `core/src/colloquial.rs` 的精選詞防拆測試（3.4.1）：`broken_curated_counts` 覆蓋空路徑／單路徑、單字忽略、同跨度同音替換（0）、超集覆蓋（0）、同字面重切分（0）、改變字面之雙／多段拆詞（1）、改變字面之錯位切分（1）、候選總長短於跨度（計數且不越界）、多跨度累加（2）與 Unicode 純量值長度；`pick_masked_penalized`、`fused_pick_penalized`、`guarded_pick_penalized` 驗 `GAMMA_SPLIT = 3.0` 門檻（含非有限 `col` 退路、`taught(i)`、`manual_mask`）。
  - `core/tests/curated_antisplit.rs`：`CappedLexicon::is_curated` 在空 `curated_bits`（`CappedLexicon::new`、`with_packs_ceil(..., None)`）下安全回 `false`；涵蓋四個精選來源（`names-add.tsv`、`overlay-add.tsv` `slang` vs 非 `slang`、`ROW_PACK` 詞包詞 vs `--extra-overlay`、啟用中 `word-boost` vs 停用／`0.0`）與 `--no-names`；映射模式 `Engine`（`capped_source() == "mmap"`）與文字模式 `is_curated` 一致；`Engine::new_shared` 切換詞包時更新 `is_curated` 不殘留；實測真實出貨詞庫＋詞包＋會意下 `GAMMA_SPLIT = 3.0` 保護精選詞（含注音 `Engine` 與 `rerank_pattern`）及 `pool_order` 以 `view[0]` 為錨點。
  - `core/tests/engine_rerank.rs`：沒有模型或開關關掉時沒有工作且按鍵不變、套用顯示模型的選擇、過期丟棄、不重新解碼的鍵保留工作、`set_learning` 不作廢、後一段用前一段選定的字當前文、宣告的前文長度、英文前文不改解碼與重排輸入、換模型丟前文、兩個引擎不共用世代、工作套用一次且比引擎活得久、自動送出與英文 token 讓工作作廢、`demote_off_makes_no_job`、`new_ngram_model_drops_the_small_model`、預測列進入時 apply 無效、學習守門與 `learn_guard_off_reranks_the_learned_stretch`、`rerank_is_off_until_set_rerank`、`kneser_ney_side_file_refuses_the_model`、手動詞在最終檔上不被重排改掉、`replay_dev302_parity_and_measurements`（需要環境變數指到真的 `.sjtl`，沒給就略過：dev302 每列逐鍵打、每鍵後同步取算套用，送出的句子與 CLI 的第一名逐字相同）。
  - `core/tests/engine_user_words_decode.rs` 與 `core/tests/engine_user_words_flypy.rs`：自訂詞（3.1、3.4）。公開開發集的列接上一個或兩個自訂詞，每個候選與套用後的文字都留著它們；同樣的字在別的位置不算；只剩一條時沒有工作；在這個前文改選過就整段不送；句首學到的字換進來的路徑也留著它們；在背景跑和當場跑的候選與結果相同。前一個檔另驗：工作交出之後清單變了（從設定或用 ⌘⌫ 刪除、刪除沒有做完、清除、關掉讀取、再加一個、重新開檔）結果就不套用。
  - `core/tests/engine_english_next.rs`：英文前文與英文詞結尾的規則、左文隨組字清除、只留英文詞、長前文的學習只以漢字尾段（學習的鍵與學習檔不變；解碼相同的那一半在前文重現項關掉時斷言，開著時解碼本來就會因前文的字元對不同）。
  - `core/tests/engine_recur.rs`（前文重現項，`docs/spec/decoder.md` §4.6）：前文空或只有一個字元時與關掉它逐列相同；同音詞跟著前文走（語意校正關與開各一次）；G 只含兩個都是漢字的字元對、至多 63 個、只看最後 64 個字元；每次設前文都覆寫；每一個清除點（送出、Esc、兩種 `reset`、回傳碼 4、自動送出、達 `MAX_SYLLABLES` 的候選列選字送出、四個直通點）同時清空 `left_full` 與 G，換會意模型只清 `left_full`、G 不變；沒有先設前文就開始組字的路（Backspace 刪到空、只有未完成符號時按 Esc、Ctrl+\ 之後）舊前文不再生效；組字中（進行中的英文、未完成符號、數字緩衝）不清；引擎與評測 CLI 解碼相同；兩個共用模型的引擎各有自己的 G；終端機類的結尾兩個漢字是一個字元對。`core/tests/engine_newword.rs` 的 `r2_marker_characters_on_disk_with_a_recurring_left_text`：用會翻轉選字的 64 字前文做逐字改選，前文裡沒送出的漢字不在學習檔裡。
  - `core/src/lm.rs` 與 `core/src/ffi.rs` 的單元測試：字元對集合與加分的算法（詞內與跨詞邊界、第一個詞沒有邊界、`None` 等於舊解碼）、C ABI 的 NULL、空字串、不是 UTF-8 都清空 G。
  - 前文重現的加重（3.1.1）：`core/src/lm.rs` 的 `pool_bonus_needs_32_scalar_values_and_counts_positions`（31 回 0、32 回 γ × 次數、G 空回 0、純量值不是字形）、`pool_order_sorts_stably_and_refuses_what_it_cannot_order`（穩定排序、全 0、NaN、正負無限大、個數不同、重排後第一名被遮罩都回 `None`）；`core/src/engine.rs` 的 `pool_recur_tests`（手做的分數與 golden 小模型：重排後第一名不是 `paths[0]` 時 sure 選它、另一個候選贏過 δ 選那一個並對回索引、遮罩與學習項照重排後的順序、換進池的學到路徑排到第一時的選字與 `overturned`、`sinit_diag`、`TooLong` 選 `paths[0]`、手動詞擋住重排、遮罩的基準是解碼器的第一名、兩段的工作裡前一段重排後的選字是後一段的前文鍵且套用時照 `paths` 的索引換字，以及 `a_job_holds_no_recurrence_set`：`RerankJob` 與 `Stretch` 的欄位逐一列在解構裡，多加欄位就編譯不過）；`core/tests/engine_pool_recur.rs`（真模型：四種不生效的情形等於合併基準記下的選字常數、門檻數的是純量值、覆寫、每個清除點與沒有新前文的組字、組字中換模型照舊生效、工作的欄位照解碼器順序）；`core/src/ffi.rs` 的 `null_empty_and_non_utf8_left_texts_turn_the_pool_weight_off` 與 `pool_weight_after_code_4`。
  - 前面各段的分數留給下一鍵（6.3）：`core/src/engine/stretch_scores_tests.rs`（出貨的詞庫與模型）：`kept_scores_change_nothing`（一個留分數、一個每次全算的兩個引擎打同一串亂數鍵：每次呼叫與每次套用的輸出相同，每段的選擇、鍵與分數和全算的舊做法逐位元相同，留著的每一格都屬於目前的那一段）、`only_the_changed_stretch_is_asked_again`、`a_deleted_character_leaves_no_key`、`equal_stretches_keep_their_own_item`、`the_same_candidates_under_another_key_are_asked_again`、`the_head_freeze_keeps_the_stretches_before_it`、`scores_of_a_fallback_are_not_used_again`；清除：`every_exit_takes_the_scores`、`a_job_after_a_clear_puts_nothing_back`（每一種清除乘上工作在等、在跑、跑完、沒有人來拿、再跑一次；每一格都放掉而且填過 0）、`what_a_send_leaves_open_starts_with_nothing_kept`、`a_poisoned_tray_still_clears`；常駐程序的是 `windows/host/src/rerank_tests.rs` 的 `an_exit_with_a_job_out_leaves_no_score` 與 `a_finished_job_nobody_fetched_holds_no_score_after_a_minute`。
  - 權重不展開（2.2、2.4）：`core/src/tinylm.rs` 的 `q8_matches_dequantized_f32_bit_for_bit`（int8 模型對「f32 存放還原值」的同一模型，可攜路徑與預設路徑都逐位元相同）、`kernels_agree_bit_for_bit` 另比 `gemm_q8` 對展開後的乘法（每份核心、兩個方向，`b` 與縮放偏移 0 到 15 個元素、兩側放 -128 與 NaN）、`parse_rejects_32bit_want_overflow`、`parse_rejects_i8_min_scale_overflow`、`parse_accepts_unaligned_slice_and_odd_dims`、`gemm_q8_rejects_short_scale_and_overflow`、`plain_q8_fits_512kib_worker_stack`、`ll_many_empty_candidates_short_circuits`、`load_paired_preserves_colloquial_pairing`；`core/src/mmap.rs` 的 `mapped_open_bounded_validates_u64_and_isize_max_bounds`、`mapped_layout_holds_no_fd_or_handle`、`staged_mapped_seal_byte_parity`、`staged_mapped_same_inode_after_unlink_and_replace`、`staged_mapped_no_fd_or_handle_leak_on_drop_and_seal`、`staged_mapped_remap_failure_keeps_old_mapping`、`mapped_arc_concurrent_reads_after_seal`、`staged_mapped_seal_drops_resident_pages` 與 `core/tests/mmap_rss.rs`。範例 `core/examples/tinylm_plain_bench.rs`（可攜路徑的速度，200 對固定樣本）與 `core/examples/tinylm_b1_probe.rs`（在帶正式三鍵 entitlements 與 Hardened Runtime 的拋棄式 bundle 裡確認模式 A 串流：模型由檔案定位讀取、0 塊逐矩陣 slab、logits 走 SME 或路線 A 且沒有退回，並在 `trim_memory` 之後量 phys_footprint）CI 只建置不執行。
  - 會意 logits 批次無關與共用前文 KV（2.4）：`core/src/tinylm.rs` 的 `item_e_probe_accelerate_is_row_count_independent`、`item_e_sme_matches_scalar_fma_and_sentinels_and_branch_coverage`、`item_e_sme_matches_accelerate_on_shipped_model`、`item_e_route_a_m1_matches_batch`、`item_e_ll_many_single_matches_batch_both_paths`、`item_e_sme_dispatch_svl_tpidr2_and_pin_fallbacks`、`item_e_sme_multithread_contention`、`item_e_sigmask_deterministic`、`item_e_sigmask_covers_all_call_sites`、`item_e_sigmask_random_sme`、`item_e_sigmask_random_accelerate_gemm`、`item_e_sigmask_random_vforce`、`item_e_sigmask_vforce_unmasked_baseline`、`item_e_blas_single_threaded_gemm_hook`，以及共用前文 KV 與共用首字 logits 的 `item_e_prefix_kv_grouping`、`item_e_prefix_kv_matches_per_candidate_bit_for_bit`、`item_e_saved_prefix_rows_formula`、`item_e_short_prefix_gate`、跨鍵留用的 `core/src/tinylm/rerank_tree.rs`（`typing_deleting_and_changing_context_score_as_a_fresh_call`、`kept_rows_stay_bounded`、`the_tree_goes_with_the_left_text_and_with_trimmed_memory`、`overlapping_clears_forget_rows_written_after_the_first_epoch_change`）與 `core/src/tinylm.rs` 的 `rerank_tree_v7_plain_scores_eos_and_reuses_growing_paths_bit_for_bit`、Apple 的 `prefix_kv_no_extra_restore`、`prefix_kv_survives_purge_between_passes`、`item_e_apple_small_model_prefix_kv_gate`（SME 實機測試在無 SME 機器上印 `SKIPPED: no SME`）；獨立探針 `core/examples/tinylm_sigmask_probe.rs`（非 macOS 編為空 `main`，於實機驗證 Accelerate 逐執行緒單執行緒設定與 vForce 不分出可收訊號的輔助執行緒）。
  - FFI 子程序測試（`core/src/ffi.rs`）：載入各錯誤碼且輸出不含路徑、沒有工作時 NULL、run → apply → free、apply 兩次、所有 NULL 組合、run 內 panic 回 4 且輸出不含內容、`load_tinylm` 不改重排開關；C 標頭冒煙測試 `core/tests/c/abi_smoke.c` 每個函式至少呼叫一次。
- **CLI**（`cli/tests/tinylm.rs`、`cli/tests/colloquial.rs`、`cli/tests/recur.rs`、`cli/tests/replay.rs`、`cli/tests/measure_flags.rs`）：`recur.rs` 驗 `--context` 的前文空或一個字元時印的與 `--no-recur` 相同、前文有同音詞時選字翻轉；`replay.rs` 的 `recurrence_replay_agrees_with_the_cli` 驗重播的引擎與 CLI 選字相同、`--no-recur`、`--key-times` 只有數字且列數對；`pool_weight_replay_agrees_with_the_cli` 驗前文重現的加重在手寫列上：CLI 預設與 `--no-pool-recur` 選字不同（前提）、重播兩者各等於 CLI，31 個純量值的列四者相同；`recur.rs` 的 `the_pool_weight_marks_and_records` 驗標記、沒有 `--tinylm` 時逐位元組相同、重排過的列的 `--tinylm-scores` 與 `--pool-mask-diff`（以及它在沒有 `--tinylm`、沒有 `--context`、`--no-recur`、`--no-pool-recur` 時被拒），`the_pool_mask_diff_is_refused_with_the_holdout` 驗它和 `--set holdout` 並用時在讀任何檔之前被拒；`--tinylm-paired` 與 `--picks` 的 `paired_flag_turns_the_term_on_for_another_model`、`paired_flag_changes_nothing_on_the_paired_model`、`picks_match_the_scores_the_dump_and_the_rowstats`、`picks_of_a_row_without_candidates`、`picks_threads_agree_on_the_whole_dev302`、`the_flags_are_refused_where_they_do_not_apply`；n-gram 不符被拒、壞檔與孤兒 `--tinylm-scores`、KN 側檔必須是記著的那一個、`sentinel_context_is_an_empty_k`、`rerank_level_uses_that_levels_set` 與 `rerank_level_refusals`、`summary_line_records_a_non_standard_level`、`a_declared_left_length_keys_cli_rows_like_the_engine`、`no_option_is_byte_identical_to_before`、`the_term_applies_at_every_strength`、`the_shipping_setting_applies_and_threads_agree`、`the_first_word_estimate_is_on_by_default_and_the_flag_turns_it_off`、`scores_carry_col_and_recompute_the_pick`、`colloquial_replay_agrees_with_the_cli`。
- **Python**（`make test-python`）：`tools/test_export_sjtl.py`（不給 δ 時輸出與 golden 逐位元組相同、各版本寫出與讀回、壞值報錯而且不留檔）、`tools/gen_tinylm_tiny.py` 的 golden 可重產、`tools/test_build_attribution.py`（各來源加總與停止條件，合成輸入）。
- **Swift**（`make test-swift`）：`macos/Tests/ShanjieKitTests/RerankTests.swift`（用真核心、真 n-gram、真小模型：按鍵後有工作交給 runner、完成且有改變才多一次 `setMarkedText`、過期不套用、free 的次數等於取到的工作數且沒有 free 兩次、開關預設、重建引擎仍送開關與等級、強度偏好與反灰）、`SelftestTests`、`LogTests`（前文放標記字串，含 64 字前文裡的 ASCII 標記與漢字對標記，驗證殼只記靜態文字與碼）、`LearningTests` 與 `LeftContextBenchTests`（前文讀取的邊界與延遲）。真佇列 runner 另有一個測試。
- **執行**：selftest 在 CI 的 `shell` job（`make selftest-bundled`）與 `scripts/check-app.sh` 跑。選字品質（出貨標準、判讀集、各檔的 α、τ、δ 怎麼選）見 `docs/spec/evaluation.md`。

## 11. 已知限制

- 重排非同步：組字區先顯示 n-gram 的結果，小模型算完可能換一次字；每個鍵都從 n-gram 重新解碼再重排，已顯示的重排結果可能在下一個鍵先變回 n-gram 的字、算完再換回來（不是已鎖定的字）。
- 重排只在前 8 名（沒有模糊音詞的）候選之間選；n-gram 前 8 名裡沒有正確字的句子，語意校正救不回來。
- 小模型的視窗是 ctx 64：宣告 L 的模型看到的前文是 min(L, ctx − 1 − 候選字數) 個字元（版本 7 重排預留 `[EOS]` 為 min(L, ctx − 2 − 候選字數)）；出貨的模型（邊界格式，L 62、K 4）看最後 62 個字元邊界化、照候選長度截短後的鍵，鍵裡不到 4 個漢字時只看結尾 ≤ 2 個漢字。
- 常談只在聊天設定、且只與會意 SJ-SR-10-31M 配對；書面設定與別的會意檔沒有常談項。
- 書面設定教過一次的字詞，有時還會被重排蓋回去（學習守門只擋 n-gram 第一條路徑上有被加分詞的段，細節見 `docs/spec/learning.md`）。
- 終端機類 App 之外的 App，殼傳 64 個 grapheme 的原文，出貨的會意模型讀它的最後 62 個字元（n-gram 解碼另外用它最後 64 個字元的漢字對，§5.2）；編輯器的內建終端機面板分不出來，照一般 App 處理。
- `left_full`、重排工作內的文字與 `recur` 在釋放時不清零（`recur` 沒有原文，但可以從它拼回前文裡大部分的漢字片段，所以照原文的等級對待）。
- 前文重現項（`docs/spec/decoder.md` §4.6）看字元的原樣：前文裡留著的錯字或另一種寫法會被延續（前文寫「馬克斯」，之後同音的詞偏向「馬克斯」）；使用者改對一次之後，同一行裡會跟著對。
- 錯字回報集的「權限加好了」書面標準與積極兩檔仍選錯（聊天對）。
- 版本 6 的核心只認一份會意模型；兩份模型的合議（pair-ship）不在這一版。
