# 預測索引主詞庫部分與主詞庫封頂後分數的預編譯檔（`predidx-core.sjpi`，魔術字 `SJPI0001`，格式第 2 版）

預測索引的主詞庫部分（`IndexCore`，`docs/spec/prediction.md` §3）有三張大表：`ents`、`rd_to_lex`、`by_prefix`。這個檔把它們預先建好，載入時以暫時唯讀映射（`TempMapped`）驗證後立即解除映射，執行期改由 `BlockFile`＋共用 4 KiB 固定容量 `BlockCache` 隨需讀取，不在 heap 建表。第 2 版另外放進主詞庫封頂後的分數表（`lm::CappedCore` 的 `ents`，每個主詞庫條目一筆）與它的疊加層詞位元：預編譯檔模式下 `load_lm` 不再為了封頂去讀 `overlay-add.tsv` 與 `names-add.tsv`，也不在 heap 建這張表。程式在 `core/src/predidx.rs`；讀音鍵 `key_pool` 的映射視圖寫在 §8，封頂後分數的大小與去處寫在 §9。

## 1. 誰建、誰讀

- **建**：評測 CLI 的 `shanjie-eval predidx build`（§5），用和引擎沒有這個檔時載入的同一段 Rust（`engine::capped_core_streamed` 封頂，再 `IndexCore::new`）。二進位檔不進版控。
- **讀**：引擎的 `load_lm`。主詞庫是映射來的（`lexicon_source()` 是 `mmap`），而且詞庫資料夾裡有 `predidx-core.sjpi`，才從這個檔載入（驗證完即解除 `TempMapped` 並轉為 `BlockFile`＋`BlockCache`，速度優先時映射常駐，§6；`predidx_source()` 與 `capped_source()` 維持回 `"mmap"` 以保既有 CLI／評測相容）。
  - 沒有這個檔：照舊在執行時讀 `overlay-add.tsv`、`names-add.tsv` 封頂、建表。「沒有」只指資料夾裡沒有這個名字（`symlink_metadata` 回 `NotFound`）；懸空的符號連結與其他開檔錯誤都是載入失敗（`Io`）。
  - 有這個檔、但主詞庫是文字建的：載入失敗（`LexiconNotMapped`），不靜默略過。
  - 有這個檔、任何一條檢查不成立：載入失敗（`load_lm` 回 `LoadFailed`），**不退回**執行時封頂與建表。App 的處理同 `docs/spec/lexicon-and-packs.md` §4.3。
  - 資料夾裡留著第 1 版的檔（例如開發者自己建的舊檔）：載入失敗（`Version`）。出貨的檔是建 App 或安裝程式時和核心一起建的，不會混用。
- 它依賴通語模型，所以和 `lexicon-core.sjlx` 分成兩個檔。封頂後的分數和預測索引依賴同一組輸入（`.sjlx`、通語模型、封頂詞），預測索引本來就是從封頂後的主詞庫建的，所以放同一個檔、一次驗證、同一份綁定，打包不必多帶一個檔。
- 不在檔裡的：詞包那一層（`IndexLayer`、封頂的 `CappedLayer`）、各前綴的機率總和（`lpz`）、執行時的詞快取、demote 的解析結果（`deltas`、`found`）。`lpz` 的值依賴承接與辨類兩個伴生表，載入時從映射的 `ents` 與這次載入的模型建；詞包層與數字列的表在載入和換詞包時從這個檔整批讀，走載入期的暫時映射、不經 `BlockCache`（`docs/spec/decoder.md` §3.5）；demote 是執行時的表與開關，載入時從映射的封頂條目解析。

## 2. 檔頭與綁定

全部小端。檔頭 328 位元組（第 1 版是 296；段表多兩段）：

| 位移 | 長度 | 內容 |
|---|---|---|
| 0 | 8 | 魔術字 `SJPI0001` |
| 8 | 4 | 格式版本（2） |
| 12 | 4 | 建檔工具字串的長度（≤ 64） |
| 16 | 64 | 建檔工具字串（可印的 ASCII，其餘補零；`shanjie predidx <版本>`，不含日期與主機，同一個 commit 建兩次逐位元組相同） |
| 80 | 4 | 建法版本 `DERIVE_VERSION` |
| 84 | 4 | 建檔時有沒有 unseen ceiling（0 或 1；建檔工具只寫 0） |
| 88 | 32 | 綁定：`lexicon-core.sjlx` 檔頭記的內容雜湊 |
| 120 | 32 | 綁定：通語模型 `bigram.sjlm` 的 SHA-256（`Lm::sha256()`，載入模型時已算好） |
| 152 | 32 | 封頂位元的 SHA-256（記錄用，載入時不比對，見下） |
| 184 | 112 | 七段各一組（位移 u64、長度 u64） |
| 296 | 32 | 內容雜湊：整份檔案的 SHA-256，算的時候這一欄填零，檔頭（含段表）也算在內 |

- **格式版本**：魔術字不變、版本升為 2。第 1 版的檔在這一版的程式回 `Version`（先比魔術字、再比版本，都在問檔頭長度之前，所以第 1 版的檔不論多短都是 `Version`）。
- **建法版本**：`DERIVE_VERSION` 是核心裡的常數（現在是 3：版本 3 起 `CapMask::feed_line` 不讓 `refill`、`refill-pred` 列設封頂位元，`docs/spec/lexicon-and-packs.md` §1.4）。注音預測列排除的補讀音（`docs/spec/prediction.md` §2.6）不進檔、也不改索引：檔照舊收全部項目，排除集合由載入時同一次 curated 掃描從兩個 TSV 收集，所以不必加版本。決定表內容的任何東西改了就加一：檔案格式、`IndexCore::new`（收哪些讀音、讀音編號、項目欄位、排序 `ent_order`、分桶）、`parse_syl`、`Lexicon::find_wix` 的編號，以及決定封頂後條目的程式與常數（`main_list` 算分數時讀的也是它們）：`cap_part`（封頂、每個讀音重排、接著在封頂後的分數上做異體排序再重排一次，與 `VARIANT_GAP`）、`capped_score`、`UNSEEN_OVERLAY_PENALTY`、`CappedCore::with_word_masks`，以及封頂詞的讀法（`engine::capped_core_streamed`、`engine::stream_capping_word_bits`、`CapMask::feed_line`）。測試 `the_fixed_input_builds_the_pinned_image` 對一份固定的小輸入建檔並比對雜湊（建檔工具字串與小詞庫檔的工具字串在測試裡固定，雜湊不跟著套件版本變；分數是計數的 `log10`，雜湊只在 macOS 比），建法改了而版本沒加就失敗。
- **`.sjlx` 的內容雜湊**：等於綁住主詞庫的五份來源、數字表（`.sjlx` 第 2 版的選用來源 `digits.tsv`）與建檔設定（名單層、neutral delta 都在 `.sjlx` 檔頭裡）。檔頭這一欄全零就拒絕（`ZeroLexHash`）；主詞庫是不是映射來的另外用明確的條件判斷（`LexiconNotMapped`），不靠雜湊對不上。
- **封頂詞的綁定鏈**：這個檔綁 `.sjlx` 的內容雜湊；`.sjlx` 的檔頭記著各份來源（含 `overlay-add.tsv`、`names-add.tsv`）的大小與 SHA-256；建檔工具開 `.sjlx` 時核對這些 SHA-256（§5；必備的五份，加上建 `.sjlx` 時在的 `digits.tsv`），所以建檔時讀來封頂的那兩個檔和 `.sjlx` 記的來源逐位元組相同。檔裡的封頂後分數因此綁在這兩個檔的內容上，執行時不必再讀它們來封頂。
- **封頂位元的雜湊**（位移 152）：檔裡那份 `overlay_bits`（`pack_bits`、`ceil_bits` 是空的）照「一位元組標籤（1、2、3）＋ u64 小端的字數 ＋ 每個 u64 小端」依序寫出再算 SHA-256（`lm::cap_bits_bytes`；測試 `the_capping_bits_hash_of_fixed_vectors` 釘住一組固定向量的位元組與雜湊）。記憶體裡的精選防拆位元 `CappedCore::curated_bits`／`curated_extra` 不進 `cap_bits_bytes` 與此雜湊（`DERIVE_VERSION` 與 `SJPI0001` 格式不變）。建檔時照寫，供檢視檔案用；載入時不比對：封頂位元本身就是檔裡的一段、在內容雜湊裡，而載入函式不收外面傳進來的封頂結果（§5），沒有第二份可以比。
- **unseen ceiling**：建檔工具只寫沒有 unseen ceiling 的封頂（`CappedCore::tables` 對有 ceiling 或有詞包列的封頂直接拒絕）；檔頭這一欄不是 0 就拒絕（`UnseenCeil`）。從檔組出來的封頂結果一律沒有 ceiling。
- **不綁 demote**：`main_list` 與 `cap_part` 不讀 `demote.tsv` 的值，它只在解碼時用，而且是執行時的開關；關掉它或換一份空的表，檔照樣載入。
- 承接 `kn.sjkn` 與辨類 `classes.sjc` 只進 `lpz`，`lpz` 不在檔裡，所以不綁。

## 3. 段（固定版面）

七段照下表的順序。每一段的位移等於上一段的結尾往上對齊到 8（第一段接在檔頭後），補齊的位元組是零，長度是元素大小的整數倍，最後一段剛好結束在檔尾。

| 段 | 元素 | 內容 |
|---|---|---|
| `ents` | 24 B | 索引的項目：`lp`（f64 的位元）、`wid`、`wix`、`rd`、`wlen`（各 u32）。照 (−`lp`、`wlen`、`rd`、`wix`) 排序 |
| `rd_to_lex` | u32 | 索引的讀音編號 → 主詞庫的讀音編號 |
| `key_chars` | u32 | 所有前綴鍵的字元（碼位），依鍵的順序一個接一個 |
| `key_tab` | 16 B | 每個前綴鍵一列：字元在 `key_chars` 的位移與個數、桶在 `buckets` 的位移與長度（各 u32）。依鍵排序 |
| `buckets` | u32 | 所有桶（`ents` 的位置），依鍵的順序一個接一個 |
| `capped_ents` | 16 B | 主詞庫封頂後的條目，每個主詞庫條目位置一筆：`off`、`len`（各 u32，指向主詞庫字串池的詞）、`score`（f64 的位元）。和 `.sjlx` 的 `ents` 同一種版面、同樣的位置編號；每個讀音的範圍內照封頂後的分數由高到低 |
| `capped_overlay_bits` | u64 | 每個主詞庫條目位置一個位元：那個位置的詞是不是封頂詞（`CappedCore` 的 `overlay_bits`）。長度是條目數除以 64 無條件進位 |

`CappedCore` 的 `pack_bits`、`ceil_bits`、`packs` 在引擎的路一律是空的（主詞庫沒有詞包列、沒有 unseen ceiling），不放進檔。

`by_prefix` 在建的路上也是這張依鍵排序的扁平表（`predict::Prefixes`），查詢是二分搜尋，不再用雜湊表；兩個池要被各鍵依序剛好鋪滿，所以同一份內容只有一種寫法。

## 4. 檢查與錯誤種類

每一次載入的順序：開檔與大小 → 檔頭邊界 → 內容雜湊 → 綁定 → `rd_to_lex` → `ents` → `by_prefix` → 封頂後的條目與位元，全部成立才組出封頂結果與索引。雜湊相符不讓結構檢查略過；後面的檢查用前面驗過的欄位。配置的大小只由「段長 ÷ 元素大小」或一個讀音的條目數算，不由檔裡讀到的計數決定；位移與長度用 u64 的 `checked_add`。錯誤只帶種類（`PredidxError`，訊息是 `bad predidx-core.sjpi (<種類>)`），不帶內容。

| 檢查 | 錯誤種類 |
|---|---|
| 開得了、是一般檔、映射成功 | `Io` |
| 長度不小於檔頭、不超過 `MAX_FILE`（64 MiB；出貨檔 29,639,784 位元組的 2.26 倍） | `Size` |
| 魔術字 | `Magic` |
| 格式版本（第 1 版的檔在這裡被拒；魔術字與版本在檔頭長度之前讀，只要求檔案至少 12 位元組） | `Version` |
| 工具字串長度 ≤ 64、是可印的 ASCII、其後補零；unseen ceiling 欄是 0 或 1 | `Header` |
| §3 的固定版面 | `Layout` |
| 內容雜湊 | `Hash` |
| `DERIVE_VERSION` 逐值相等 | `DeriveVersion` |
| 檔頭沒有 unseen ceiling | `UnseenCeil` |
| 檔頭的 `.sjlx` 雜湊不是全零 | `ZeroLexHash` |
| 這次的主詞庫是映射來的 | `LexiconNotMapped` |
| `.sjlx` 雜湊等於這次映射的那一份 | `LexHash` |
| 模型雜湊等於這次載入的 `bigram.sjlm` | `LmHash` |
| `rd_to_lex` 每項小於主詞庫的讀音數 | `RdRange` |
| 每個讀音的每個音節 `parse_syl` 都不是 None（含注音字元） | `RdSyllable` |
| 照讀音文字嚴格遞增（用建的路的同一個比較：音節依名稱的排名，不是音節編號） | `RdOrder` |
| 長度等於「每個音節都有注音字元的主詞庫讀音數」 | `RdCount` |
| 項目的 `rd` 小於 `rd_to_lex` 的長度 | `EntReading` |
| `wix` 小於主詞庫的詞數 | `EntWord` |
| `lp` 是有限的數 | `EntScore` |
| `wlen` ≥ 1 且等於那個讀音的音節數 | `EntWordLen` |
| 照 (−`lp`、`wlen`、`rd`、`wix`) 不嚴格遞增（基底的重複列可以同分） | `EntOrder` |
| `wid` 等於模型給那個詞的編號（`Lm::word_id`），模型沒有就是 `u32::MAX`。每個詞的編號先照詞的編號順序走一趟模型的詞表算好（`Lm::word_ids`：兩邊都照位元組遞增，一趟走完；和逐詞 `word_id` 是同一個函式，測試 `word_ids_are_word_id_of_each_word`），每個項目再查表 | `EntModelId` |
| 以 `rd` 分組（計數排序），每組項目的詞（`word_by_wix(wix)`）和主詞庫那個讀音底下每一列的詞是同一個多重集合（基底可以在同一個讀音底下重複列同一個詞）。直接比詞本身，不逐列 `find_wix`：`find_wix` 是 `word_by_wix` 的反函式，所以等於「每組的 `wix` 是每一列 `find_wix` 的多重集合」；筆數不同、或某一列的詞沒有編號，都不相等 | `EntWords` |
| 前綴鍵數少於 0x7FFF | `PrefixCount` |
| 各鍵的字元、各鍵的桶依序剛好鋪滿兩個池 | `PrefixLayout` |
| 每個鍵 1～32 個字元 | `PrefixKeyLen` |
| 每個字元是合法的 Unicode 純量值 | `PrefixKeyChar` |
| 鍵嚴格遞增（比碼位的數值） | `PrefixOrder` |
| 每個桶非空 | `BucketEmpty` |
| 桶裡的位置小於項目數 | `BucketRange` |
| 桶裡的位置嚴格遞增 | `BucketOrder` |
| 桶裡每一筆的第一個音節以那個鍵開頭 | `BucketMember` |
| 所有桶的長度加總等於每個項目第一個音節字元數的加總（u64） | `BucketTotal` |
| `capped_ents` 的筆數等於主詞庫的條目數 | `CappedLen` |
| `capped_overlay_bits` 的字數等於條目數除以 64 無條件進位 | `CapBitsLen` |
| 條目數不是 64 的倍數時，最後一個字裡超出條目數的位元都是零（剛好是 64 的倍數時沒有多餘位元，不檢查） | `CapBitsSpare` |
| 每一筆封頂後的分數是有限的數（`is_finite()`，和 `.sjlx` 的條目、這個檔的 `EntScore` 同一條標準） | `CappedScore` |
| 每個讀音的範圍內，分數不遞增（同分可以，比照 `.sjlx` 的 `ScoreOrder`，`docs/spec/lexicon-binary.md` §4.3 第 17 條） | `CappedOrder` |
| 每個讀音的範圍內，各筆的（`off`、`len`）和 `.sjlx` 那個範圍的各筆是同一個多重集合（封頂只在讀音內重排） | `CappedEntry` |

封頂那幾條走的範圍是主詞庫的每個主讀音與每個常談讀音（和封頂時走的同一組）。這些範圍鋪滿全部條目位置、彼此不重疊，是 `.sjlx` 自己的不變量（`docs/spec/lexicon-binary.md` §4.3 第 13、14 條），映射 `.sjlx` 時已驗過，這裡不重驗；主詞庫是映射來的這件事在綁定那一步已確定。`.sjlx` 對每一筆條目檢查過長度大於零、結尾不超過字串池、切在字元邊界上（同表第 16 條），所以通過 `CappedEntry` 的每一筆（`off`、`len`）都是一個驗過的字串，讀詞時不會越界。±∞ 的分數會讓解碼的路徑分數變成 NaN，再進非全序的排序；解碼器把每個讀音的範圍當成最好的在前（取前幾名、跳過前幾名）：`CappedScore` 與 `CappedOrder` 擋的是這兩件事。多數讀音封頂後順序沒變，逐筆相同就不必排序；被重排過的讀音才把兩邊各排序一次再比。

桶的最後兩條合起來：桶已經嚴格遞增、成員都對，總數又相等，所以每個項目在它第一個音節的每個前綴底下剛好出現一次，中間的前綴一個不缺。載入時建 `lpz` 的程式依賴這一點才不會越界；`EntWords` 讓每個詞的出現次數和建的路相同，建 `lpz` 的成本因此有界。

**位元組序**：小端位元組逐位元組比的順序不等於數值順序。排序檢查、二分搜尋與查詢都比解碼後的 u32，驗證和查詢用同一組存取函式（測試 `little_endian_views_compare_by_number`）。

## 5. 執行時、來源記錄與建檔

- **在哪裡驗、載入的順序**：`load_lm` 要這次的封頂主詞庫時（`engine::load_capped_core`）。有這個檔就：(1) 開檔、驗證整份檔（§4 的全部，含封頂兩段）；(2) 從 `capped_ents`、`capped_overlay_bits` 組出 `CappedCore`（`CappedCore::resolve_demote_le` 與 `CappedCore::from_mapped_resolved`）：模型身分是這次的模型，沒有 unseen ceiling，`packs`、`pack_bits`、`ceil_bits` 是空的，`deltas`、`found` 照這次的 demote 表從映射的條目解析，和執行時封頂出來的逐欄位相同；(3) 用同一份映射組出 `IndexCore`、放進這個 `CappedCore`。載入函式一次交出放好索引的 `CappedCore`，不收外面傳進來的封頂結果，所以檔裡的索引不可能接到另一份封頂上。延後初始化的地方不做會失敗的事。從共用部分建的引擎（`Engine::new_shared`，換詞包）沿用已經組好的封頂結果與索引，不重驗。
- **映射模式下封頂不讀哪些檔**：`load_lm` 封頂時不讀 `overlay-add.tsv`、`names-add.tsv`（不呼叫 `stream_capping_word_bits`，所有封頂條目與 `overlay_bits` 直接來自檔內）。為供語意校正的精選詞防拆軟門檻（`docs/spec/semantic-rerank.md` §3.4.1）查詢，`load_capped_core` 在映射打開之後另外呼叫 `stream_curated_word_bits` 掃描 `overlay-add.tsv`（僅 `slang` 列）與 `names-add.tsv` 填進記憶體的 `CappedCore::curated_bits`，不影響封頂分數與索引。這兩個檔在執行時的其他讀取點不變（`docs/spec/lexicon-and-packs.md` §1.1），所以它們照舊要在資料夾裡、大小要和 `.sjlx` 記的相同。
- **暫時驗證映射與區塊快取**：`open_regular_file(path, Some(MAX_FILE))` 搭配 `TempMapped::from_open_file(&file, len)`，新增的 `unsafe` 只有這個呼叫點（`docs/spec/privacy.md` §4）。標頭、內容雜湊、綁定、全部結構檢查、`overlay_bits` 擷取、`demote` 解析與 `LpzCore` 建表全在借用的 `&[u8]`（`&TempMapped`）上完成，之後立即 `drop(temp)` 徹底解除映射，並將同一已開 `File` handle 以 `Arc::new(Image::Cached(BlockFile::from_open_file(Arc::new(file), len)))` 包裝（記憶體優先；速度優先（`docs/spec/c-abi.md` §5.6）時 `predidx::open_mode` 改以 `StagedMapped::open_bounded` 映射、在同一份映射上做同一組檢查，再以 `BlockFile::from_mapped(staged.seal())` 包成映射底層常駐，讀取不經 `BlockCache`）再掛上只含位移的表視圖（`predict::Ents`、`U32s`、`Prefixes` 與封頂條目 `lm::CappedEnts`）。各表每次讀取經 `BlockFile`＋共用 4 KiB `BlockCache` 邊界檢查並以 `from_le_bytes` 解碼（順序掃描採釋放鎖的區塊拷貝迭代器），不轉型成結構指標、不重解讀切片；查詢路徑零 `unsafe`。`Index::digit_words_shared_with` 在掃描 `cpart.ents` 前先放開 `IndexCore::words` 鎖，掃描完畢再取鎖（含 `clear_poison()`）寫回，避免執行期 I/O panic 造成鎖中毒或跨 `BlockCache` 鎖巢狀。封頂條目的存取一律回值（`CappedLexicon::cent` 回一筆 `Ent`，不回參考）。使用期間檔案不可原地改寫或截斷（規則同 `docs/spec/lexicon-binary.md` §6）。記憶體優先（檔案底層）時，執行期若遇外部截斷一律 fail closed，例外是換詞包：它會再暫時映射檔案，那段期間原地截斷可能 SIGBUS、程序結束（`docs/spec/lexicon-binary.md` §6）；速度優先的映射底層截斷後讀到新檔尾以外的頁可能 SIGBUS、程序結束（`docs/spec/models.md` §2.2）。
- **每次載入的成本**：出貨資料上開檔加全部檢查的時間見 §9。
- **來源記錄**：`Engine::predidx_source()` 與 `Engine::capped_source()` 對檔案載入的 `Image::Cached(BlockFile)` 維持回傳 `mmap`（相容既有 CLI／評測／測試契約），否則回 `text`；`Engine::predidx_error()` 回最後一次 `load_lm` 拒絕這個檔的錯誤種類（C ABI 不帶這三項）。評測 CLI 的 `--pred-row-dump`、`shanjie-replay` 與 `pack_switch_bench` 在 stderr 印 `predidx: source=mmap|text` 與 `capped: source=mmap|text`；`pack_switch_bench` 每一列輸出的最後兩欄是 `capped=mmap|text|mixed|none` 與 `predidx=mmap|text|mixed|none`，載入失敗時印出原因、以 1 結束。同一批工具在 stderr 另有兩行來源：`digits: source=mmap|text|none`（數字表，`docs/spec/lexicon-binary.md` §5）與 `lmidx: source=mmap|text`（通語的詞表位移與退讓值，`docs/spec/models.md` §2.4）；量檔案載入那一臂時五行都要是 `mmap`。
- **建檔**：`shanjie-eval predidx build --lexicon <資料夾> --lm <bigram.sjlm> --out <檔>`。資料夾裡要有 `lexicon-core.sjlx`（照引擎的方式映射它；沒有就報 `no lexicon-core.sjlx in <資料夾>`），而且建檔工具開它時核對各份來源的 SHA-256（和評測 CLI 的 `--lexicon-bin` 相同；引擎平常只比大小）：資料夾裡的 `overlay-add.tsv` 或 `names-add.tsv` 不是建 `.sjlx` 的那一份（即使大小相同）就停下，訊息是 `lexicon-core.sjlx was not built from this <檔> (SHA-256 differs)`。封頂用 `capped_core_streamed`（這裡才讀那兩個檔），所以封頂後的分數和沒有這個檔的引擎載入時算的相同、和開了哪些詞包無關。寫出前先跑 §4 的全部檢查；寫法同 `lexbin build`（同資料夾的暫存檔、`sync`、改名）。同樣的輸入建兩次逐位元組相同。
  - 核對雜湊和串流讀封頂詞是兩次讀；兩次之間檔案被換掉只會發生在建檔的機器上，那是可信的環境。
  - 來源檔不存在時，`lexbin::open` 回的是 `Stale`，訊息寫「the size of <檔> differs」，實際是檔案不在。

```sh
cargo build --release --locked -p cli --bin shanjie-eval
D="$(mktemp -d)"; ln -s "$PWD"/data/lexicon/* "$D"/
target/release/shanjie-eval lexbin build --lexicon "$D" --out "$D/lexicon-core.sjlx"
target/release/shanjie-eval predidx build --lexicon "$D" --lm data/lm/bigram.sjlm --out "$D/predidx-core.sjpi"
```

不要把這兩個檔放進 `data/lexicon`：引擎看到就會映射。

**打包**：App 與 Windows 安裝程式都帶 `predidx-core.sjpi`，放在和 `lexicon-core.sjlx` 相同的詞庫資料夾（App 的 `Contents/Resources`，Windows 的 `data\lexicon\`）。這個檔綁定 `.sjlx` 與出貨的 `bigram.sjlm`，所以建檔一律在同一份 `.sjlx` 之後、用核對過 `data/bigram.sjlm.sha256` 的 `data/lm/bigram.sjlm`：
- `scripts/build-app.sh`：`lexbin build` 之後從 `Resources` 的複本與 `data/lm/bigram.sjlm`（腳本前面已核對雜湊）建 `Resources/predidx-core.sjpi`，署名檔第一段列出它。`scripts/check-app.sh` 要求它存在，核對 `data/lm/bigram.sjlm` 的雜湊，從 repo 的 `data/lexicon` 重建 `.sjlx` 再建 `.sjpi`，和 bundle 裡的逐位元組比對，不同就失敗。
- `scripts/windows/build-msi.ps1 binaries`：核對 `data\lm\bigram.sjlm`（缺檔或不符就停），把 `data\lexicon` 與剛建的 `.sjlx` 複製成暫存資料夾來建 `<dir>\bin\predidx-core.sjpi`；`windows/installer/shanjie.wxs` 的 `CLexPredidx` 裝它；`scripts/windows/check-msi.ps1` 要求它存在、重建比對、署名檔列出它。
- `macos/Tests/ShanjieKitTests/Support.swift`：測試的資源資料夾（`target/swift-tests/lexicon/`、`target/swift-tests/lm/`）只在缺檔或比輸入（評測 CLI、詞庫文字、模型）舊時重建（`swift test --parallel` 每個測試一個行程），建不出來時測試以 `lexiconBinProblem` 失敗，不略過。
- CI 與發版：每個建 App 或 MSI 的 job 都先跑 `scripts/fetch-models.sh`（`release.yml` 的 macOS `build` job 是自己的一份下載加 `shasum -c data/bigram.sjlm.sha256`），雜湊不符就在建檔前失敗。

## 6. 評測工具的入口

- `--predidx-bin <檔>`：把檔名交給引擎（`engine::set_predidx_bin`），由 `load_lm` 走 §5 的同一個驗證，索引與封頂後的分數都從這個檔來。一定要和 `--lexicon-bin` 一起用。收這個旗標的只有經過引擎載入模型的路：`shanjie-eval --pred-row-dump` 與 `shanjie-replay`。`shanjie-eval` 的解碼路與 `--predict` 不讀引擎的預測索引，給了就報錯。驗證失敗時印出錯誤種類（`load_lm failed: bad predidx-core.sjpi (<種類>)`）、以非零結束。
- `pack_switch_bench` 走資料夾的路：詞庫資料夾裡兩個檔都有才映射。
- **讓引擎測試走映射**：`scripts/test-predidx-mapped.sh`（`make test-rust-mapped`）建一個連到 checkout 的鏡像資料夾，裡面的 `data/lexicon` 多放 `lexicon-core.sjlx`（第 2 版，帶數字表）與 `predidx-core.sjpi`，`data/lm` 也是一個裝連結的資料夾、多放從 `bigram.sjlm` 建的 `bigram.sjli`（`docs/spec/models.md` §2.4；這三個檔都不寫進 checkout 的 `data/lexicon` 或 `data/lm`，換模型時不會留下過期的檔），再以環境變數 `SHANJIE_TEST_ROOT` 指過去跑 `core/tests/engine_predict.rs`、`pack_layer.rs`、`engine_digits.rs`、`engine_auto_english.rs`。這四個檔的 `root()` 讀這個變數；每個檔有一個測試在變數有設時斷言來源。`engine_predict.rs`、`engine_digits.rs`、`engine_auto_english.rs` 斷言五個來源都是 `mmap`（`lexicon_source()`、`predidx_source()`、`capped_source()`、`digits_source()`、`lmidx_source()`；前兩個檔連不經 `Engine::new` 的共用引擎也斷言）：鏡像裡少了 `bigram.sjli`，或 `.sjlx` 裡沒有數字表，這個測試就失敗。這兩個檔共用的模型用 `Lm::load_indexed`（和引擎的 `Lm::load_indexed_for_profile` 讀同一個索引檔、走同一個解析；差在它一次載入兩張連文表，引擎只載當前設定那張）、數字表用 `engine::load_digit_table`（引擎取數字表的方式）取得，所以數字層的 golden 比對在映射模式下讀的是映射的數字表與映射的詞表位移、退讓值。`pack_layer.rs` 只斷言主詞庫、預測索引與封頂後的分數三個來源：它刻意用 `Lm::load` 與文字的數字表組詞包層，不經 `Engine::load_lm`。其中三個檔（`engine_digits.rs`、`engine_predict.rs`、`pack_layer.rs`）不經引擎、自己組封頂主詞庫的地方，都呼叫引擎用的同一個入口 `engine::load_capped_core`：鏡像資料夾裡有這個檔，拿到的就是從檔映射、組出來的封頂結果（斷言 `source()` 是 `mmap`）；一般的測試資料夾沒有這個檔，照舊串流讀兩個檔封頂。`pack_layer.rs` 裡刻意用文字建主詞庫的那一組照舊直接呼叫 `capped_core_streamed`。

## 7. 測試

- `core/src/predidx/tests.rs`：
  - 小詞庫（測試裡自己做的模型）：建、寫、讀回逐欄位相同（索引 `IndexCore::same_as`；封頂結果 `CappedCore::same_as`：每一筆條目的三個欄位、`overlay_bits` 與它的雜湊、`deltas`、`found`、模型身分、`packs`、`pack_bits`、`ceil_bits`、unseen ceiling），`serialize(load(f)) == f`，從檔載入時索引的 `ents` 與封頂條目皆為 `Image::Cached(BlockFile)` 區塊快取視圖、長度等於段記的筆數。小詞庫刻意有：音節編號順序和名稱順序相反的兩個讀音、同一個讀音底下的基底重複列、多讀音詞、沒有注音字元的音節、模型見過與沒見過的封頂詞、一列異體排序。
  - §4 每一條各至少一個壞檔，除了「內容雜湊不符」那一例都重算雜湊，斷言回的是指定的錯誤種類（`container_hash_and_binding_cases`、`rd_to_lex_cases`、`entry_cases`、`prefix_and_bucket_cases`、`capped_section_cases`）。封頂兩段的壞檔：少一筆與多一筆（差 16 位元組）、位元段多一個字、多餘位元不是零、分數是 NaN、+∞、−∞、某個讀音分數遞增、一筆換成別的讀音的詞、一筆長度加一（切在字元中間或越界）、位移超出字串池、兩個讀音互換一筆、同一個詞放兩次；要通過的：同分、讀音內換順序而分數仍不遞增、最後一個條目自己的位元。另有條目數剛好 64 的固定小輸入（`a_core_of_64_entries_has_no_spare_overlay_bit`：沒有多餘位元、第 63 個位元是條目的）。第 1 版的檔（含只有第 1 版檔頭那麼長的）回 `Version`。
  - 綁定：別的詞庫檔、別的模型、文字建的主詞庫各一例。檔頭的封頂位元雜湊等於建檔那份封頂的雜湊；改掉它（重算內容雜湊）照樣載入、組出同一份封頂（不再有 `CapBits` 這個錯誤種類）。從檔組出來的封頂和「串流封頂」「從兩個檔的文字封頂」逐欄位相同；多一列疊加層或有 unseen ceiling 的封頂和它不同。帶 demote 表載入時，`deltas`、`found` 和執行時封頂的相同。
  - 隨機改 1～3 個位元 2,000 次（固定種子、每次重算雜湊）：不是被拒絕，就是交出通過全部檢查的封頂結果與索引，並跑完一組固定查詢（幾個讀音的封頂條目、每個讀音的清單、數字層的合法表、解碼、預測；含疊一層詞包）；整個過程在另一條執行緒，主執行緒每一次最多等 5 秒。被接受的檔裡可以有極端的有限分數，這和 `.sjlx` 本來就允許的自由度相同；斷言的是不 panic、在時限內結束。
  - 出貨資料（release）：建的與映射的索引逐欄位相同、串流封頂的與映射的封頂結果逐欄位相同（`the_shipped_index_mapped_equals_the_index_built`）、建兩次相同；所有項目填成同一個詞的壞檔在 5 秒內回 `EntWords`；引擎層：兩個檔都在時 `predidx_source()` 與 `capped_source()` 是 `mmap`（demote 關掉、`demote.tsv` 是空的也一樣，共用部分建的引擎也一樣），壞檔、懸空連結、文字建的主詞庫各自讓 `load_lm` 失敗並留下錯誤種類。
  - **封頂不讀那兩個檔**（`the_mapped_cap_does_not_read_the_overlay_files`，release）：見 §9。
- `cli/tests/predidx.rs`：`predidx build` 可重現；`--pred-row-dump` 帶 `--lexicon-bin --predidx-bin` 的輸出和不帶的逐位元組相同、stderr 是 `predidx: source=mmap` 與 `capped: source=mmap`；每一種拒絕（別的詞庫的檔、壞檔、第 1 版的檔、沒有 `--lexicon-bin`、解碼路、`--predict`、資料夾裡沒有 `.sjlx`、`overlay-add.tsv` 換成同大小不同內容而 `.sjlx` 沒重建）回非零、不是 panic、stderr 有原因。
- 映射模式的引擎測試：§6 最後一點。

## 8. 讀音鍵的映射視圖與量到的大小

- `lexbin::decode` 不再把 `key_pool` 複製到 heap。`Core::key_of`、`Lexicon::key_of`、`reading_syl_ids` 回 `KeyIds`：直接看影像（或層自己的小端位元組）的唯讀視圖，逐項解碼成 u32，比較一律比數值。`.sjlx` 的格式不變。
- 出貨資料、遮罩 29、release、打完 20 句（`engine.rs` 的測試 `core_size::the_index_core_fields_of_the_shipped_data`）：

| 欄位 | 大小 | 去處 |
|---|---|---|
| `ents` | 12.98 MiB（567,269 筆） | 檔內（`BlockFile`＋共用 4 KiB `BlockCache` 隨需讀） |
| `rd_to_lex` | 2.00 MiB（建的路的 `Vec` 容量；458,329 項，檔裡 1.75 MiB） | 檔內（`BlockFile`＋共用 4 KiB `BlockCache` 隨需讀） |
| `by_prefix` | 4.81 MiB（430 個鍵、桶內位置 1,258,212 個；改成扁平表之前含雜湊表估計是 4.83 MiB） | 檔內（`BlockFile`＋共用 4 KiB `BlockCache` 隨需讀） |
| `key_pool` | 5.08 MiB（1,331,053 項） | 看 `.sjlx` 的映射 |
| `syls` | 0.06 MiB | 載入時建 |
| `toneless` | 0.02 MiB | 載入時建 |
| `lpz` | 5.74 MiB | 載入時建（§1） |
| 詞快取 | 1.93 MiB | 執行時才有 |

主詞庫裡 (讀音, 詞) 重複的基底列多出 5 筆（在文字建的主詞庫上數）。這些是 heap 上各表的位元組加總，不是量到的 footprint。

## 9. 封頂後的分數：量到的大小、去處與「封頂不讀檔」

- **量法**：出貨資料、遮罩 29、release、打完 20 句（`engine.rs` 的測試 `core_size::the_capped_core_fields_of_the_shipped_data`）。`CapMask` 是封頂時暫時建的，測試另外建一份來量。規則同 §8：1 MiB 以上的欄位放進映射檔，以下的照舊在載入時建。

| 欄位 | 大小 | 去處 |
|---|---|---|
| `CappedCore.ents` | 8.66 MiB（567,296 筆 × 16 B） | 檔內 `capped_ents` 段（`Image::Cached(BlockFile)`，經共用 4 KiB `BlockCache` 隨需讀） |
| `overlay_bits` | 0.07 MiB（8,864 個 u64） | 檔裡有（`capped_overlay_bits` 段），載入時讀成 heap 上的 `Vec<u64>` |
| `deltas`、`found` | 16 B、1 B（出貨的 `demote.tsv` 一列） | 載入時於暫時映射上解析（依執行時的表） |
| `pack_bits`、`ceil_bits`、`packs` | 0 | 引擎的路是空的，不在檔裡 |
| `CapMask.bits`、`CapMask.extra` | 0.07 MiB、0（只在封頂當下） | 映射模式不建 |
| 數字層合法表的主詞庫部分（`digits::Legal` 的 `prefixes`、`han`，估計值） | 0.02 MiB、0.06 MiB | 留在 heap、第一次用到時建 |

- 封頂後的分數裡沒有 NaN 或 ±∞（567,296 筆全是有限值）。
- 數字層合法表不放進映射檔：兩個集合合計不到 0.1 MiB，而且是用字串查的雜湊集合，映射要另外設計一種可以二分搜尋的格式，省不到東西。
- **檔案大小**：第 2 版的出貨檔 29,639,784 位元組，其中 `capped_ents` 9,076,736、`capped_overlay_bits` 70,912、檔頭多 32；其餘五段和第 1 版相同（同一份資料的第 1 版是 20,492,104 位元組）。`MAX_FILE` 維持 64 MiB，是出貨檔的 2.26 倍。
- **每次載入的成本**：出貨資料上開檔加全部檢查，和第 1 版的程式與檔在同一台機器交錯各量 5 次（MacBook Pro，release；當時機器的 1 分鐘負載約 60，絕對值偏高）：最小值第 1 版 0.33 秒、第 2 版 0.37 秒。多出來的是多算 9.1 MB 的雜湊與封頂兩段的檢查；映射模式省下的串流讀兩個檔與封頂不在這個數字裡。
- **封頂不讀那兩個檔**（`core/tests/capped_no_read.rs`，release）：在暫存資料夾放出貨的詞庫檔，建好 `lexicon-core.sjlx` 與 `predidx-core.sjpi`，引擎直接在這個資料夾上建立、`load_lm`（不經 `--lexicon-bin`／`--predidx-bin` 的強制路，所以 `.sjlx` 的來源只比大小，和 App 一樣）。接著把 `overlay-add.tsv` 的一列 `ㄍㄨㄢ-ㄒㄧ 關係` 的詞換成位元組數相同的 `我們`（檔案大小不變；`關係` 在兩個封頂檔裡只有這一列，`我們` 是基底詞、兩個檔都沒有；詞加分表不含這兩個詞，測試先斷言這些前提），兩個二進位檔不重建。
  - 斷言：`關係`（ㄍㄨㄢ-ㄒㄧ、ㄍㄨㄢ-ㄒㄧˋ）與 `我們`（ㄨㄛˇ-ㄇㄣ˙、ㄨㄛˇ-ㄇㄣˊ）四筆從映射的封頂結果讀出的封頂後分數，換檔前後逐位元相同（−3.741592524221788 與 −2.57390298）；同一組按鍵（打字測驗前 30 列，加上這兩個詞的讀音 6 列）每一鍵之後引擎送出的字、組字區與候選（預測列開著），換檔前後逐項相同；每一次 `capped_source()` 都是 `mmap`。
  - 對照：同一個換過檔的資料夾、同一份映射的 `.sjlx`，改用串流讀檔的封頂（`capped_core_streamed`，也就是這個檔還沒帶封頂後分數時 `load_lm` 的做法），四筆的分數都變了（`關係` 回到檔案分數 −3.44047507，`我們` 被封到 −3.2121290203967563）。所以上面的斷言在讀檔的做法上會失敗，不是空測試。
  - 文字模式（沒有這兩個二進位檔）缺 `overlay-add.tsv` 或 `names-add.tsv` 時 `load_lm` 照舊失敗（`ffi.rs` 的測試不變）。
