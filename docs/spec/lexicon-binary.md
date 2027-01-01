# 主詞庫預編譯檔（`lexicon-core.sjlx`，魔術字 `SJLX0001`，格式第 2 版）

主詞庫（基底 `bopomola-data.txt`、`overlay-add.tsv`、`sandhi-add.tsv`、`names-add.tsv`，套過 `variant-order.tsv`；`docs/spec/lexicon-and-packs.md` §1.1）可以預先編成一個二進位檔，執行時唯讀映射，不再從文字建。文字仍是唯一的來源：這個檔不進版控，建 App 與 Windows 安裝程式時用評測 CLI 從要出貨的那幾份文字建。程式在 `core/src/lexbin.rs`（格式、建檔、驗證）與 `core/src/lib.rs`（`Core` 的儲存）。

第 2 版起，數字列的次數表（`digits.tsv`，`docs/spec/english-mixed.md` §7.8）也在這個檔裡（多 8 段，§4.4）：主詞庫走映射時數字表就地從映射讀，不在 heap 建、載入時也不讀 `digits.tsv`。`digits.tsv` 是**選用**來源（§5「選用來源」）。程式在 `core/src/digits.rs`（`DigitTable`、`check`）。第 1 版的檔在第 2 版的程式回 `Version`；出貨的檔和程式一起建，不會混用。

## 1. 誰建、誰讀

- **建**：`shanjie-eval lexbin build --out <檔> [--lexicon <資料夾>]`（§7）。用和執行時同一段程式（`engine::load_lexicon_core_text`，名單層開、目前的 neutral delta）從文字建好主詞庫，數字表用文字模式的同一個 `DigitTable::parse` 從資料夾的 `digits.tsv` 建，再一起寫成檔。
- **讀**：引擎建主詞庫時（`engine::load_lexicon_core`）資料目錄裡有 `lexicon-core.sjlx` 就映射它（§5）；沒有就照舊從文字建。評測 CLI 與 `shanjie-replay` 的 `--lexicon-bin <檔>` 強制映射指定的檔。
- 從文字建的主詞庫也存成同一種影像（只在記憶體，`Core::from_parts`；檔頭的雜湊欄位留零，不花時間算），所以兩條路讀表的程式完全相同；差別只在位元組來自配置的記憶體還是映射的檔。這份記憶體裡的影像不含數字表（8 個數字段都是空的）：文字模式的引擎照舊自己讀 `digits.tsv`（`engine::load_digit_table`），建出來的 `DigitTable` 是同樣版面的 8 段（自己的一塊記憶體），和映射的那一份逐位元組相同、由同一段程式讀。影像一次配到最終長度，建置的表邊寫邊釋放（寫完一段就放掉那張表）。文字超過影像的上限（§4.3：音節名個數、`manual`／`variants`／`overlay_extra` 的列數、異體列 `less`／`more` 的字串長度、手動詞的字數、手動列與異體列讀音的音節數（讀音含 64 個以上的 `-` 就拒絕）；影像總長超過 `MAX_FILE`（128 MiB）時回 `Size`）時，文字建法回一般的載入錯誤（`Error::LexiconCap`，帶那一條的錯誤種類），不 panic：`Core::from_parts` 走 `lexbin::decode`，和讀檔共用同一段解碼與 `container` 的版面檢查。文字建法不跑 `validate`，所以只有 `validate` 查的不變量（例如主讀音表的讀音超過 64 個音節、音節名超過 32 位元組或含控制字元）不在文字建法裡擋，只在 `lexbin build` 與讀檔時查，那兩處會明確失敗。

## 2. 檔頭

小端序。檔頭固定 720 位元組（第 1 版是 544：來源表 80–279、`names` 280、neutral delta 288、`base_pool` 296、段表 304–511、雜湊 512；放不下第 6 個來源與新的段）：

| 位移 | 長度 | 內容 |
|---|---|---|
| 0 | 8 | 魔術字 `SJLX0001` |
| 8 | 4 | 格式版本，必須是 2 |
| 12 | 4 | 建檔工具版本字串的長度（≤ 64） |
| 16 | 64 | 建檔工具版本字串（ASCII 可見字元或空白，`shanjie lexbin <crate 版本>`），其後補零 |
| 80 | 240 | 六個來源檔（依序 `bopomola-data.txt`、`overlay-add.tsv`、`sandhi-add.tsv`、`names-add.tsv`、`variant-order.tsv`、`digits.tsv`）各 40 位元組：大小（u64）、SHA-256。前五個必備，第六個選用 |
| 320 | 8 | 選用來源在不在（`SRC_PRESENT`，u64 位元欄）：第 0 位＝建檔時資料夾裡有 `digits.tsv`；其他位元必須是 0。記「不在」的來源，它的大小與雜湊欄全是 0 |
| 328 | 4 | 含名單層：0 或 1 |
| 332 | 4 | 保留，0 |
| 336 | 8 | 第三聲常談列的 neutral delta（f64 的位元；有限且 ≥ 0） |
| 344 | 4 | `base_pool`（基底列之後的字串池長度） |
| 348 | 4 | 保留，0 |
| 352 | 336 | 21 段各 16 位元組：位移（u64）、長度（u64） |
| 688 | 32 | 內容雜湊（§3） |

程式用常數斷言綁住這幾個位移（來源表結尾＝320、段表結尾＝688、雜湊結尾＝720）。不寫時間戳，雜湊表的走訪順序不進檔：同樣的輸入建兩次逐位元組相同。

## 3. 內容雜湊

整份檔案的 SHA-256，算的時候檔頭的雜湊欄位（688–719）當成零，檔頭也算在內（`eval::sha256_zeroed`，不複製檔案）。雜湊只防意外損壞，不是安全控制：能寫檔的人就能重算雜湊，所以雜湊相符不讓任何結構檢查略過（§4）。

## 4. 段與驗證

### 4.1 段（固定版面）

段數與順序在一個格式版本裡固定。第一段從檔頭結尾（720，已是 8 的倍數）開始，每一段的位移等於上一段結尾往上對齊到 8，補齊的位元組是零，最後一段剛好結束在檔尾，每段長度是元素大小的整數倍：重疊、空隙、尾端多餘的位元組都不可能出現。字串清單的元素大小記為 1，內容是一個接一個的「u32 長度＋UTF-8 位元組」。

| # | 段 | 元素 | 來源（`CoreParts` 的欄位） | 出貨資料 |
|---|---|---|---|---|
| 0 | `syl_names` | 字串清單 | `syl_names`（音節名，編號是位置） | 1,417 個，17,581 B |
| 1 | 常談音節名 | 字串清單 | `colloq_syls` 的鍵依值排序（編號接在 `syl_names` 之後） | 2 個，24 B |
| 2 | `key_pool` | u32 | `key_pool`（主讀音的鍵在前、常談讀音的鍵在後） | 4,999,668 B |
| 3 | `readings` | 12 B（`key_off`、`key_len`、`start`） | `readings` | 5,227,452 B |
| 4 | `ents` | 16 B（`off`、`len`、分數 f64 的位元） | `ents` | 8,627,312 B |
| 5 | `words` | 位元組 | `words`（字串池） | 4,331,293 B |
| 6 | `by_word` | u32 | `by_word` | 2,073,516 B |
| 7 | `manual` | 字串清單，兩個一組 | `manual`（詞、以 `-` 接的讀音），照 `ManualSet` 的順序 | 38 組，1,882 B |
| 8 | `variants` | u32 讀音索引＋三個字串（讀音、`less`、`more`） | `variants`，照 `variant-order.tsv` 的列序 | 35 列，1,601 B |
| 9 | `colloq` | 12 B | `colloq`（常談讀音） | 132 B |
| 10 | `main_ents` | u64，剛好一個 | `main_ents` | 8 B |
| 11 | `overlay_bits` | u64 | `overlay_bits` | 64,800 B |
| 12 | `overlay_extra` | 字串清單 | `overlay_extra` | 空 |
| 13–20 | 數字表的 8 段（§4.4） | 見 §4.4 | `digits.tsv` 經 `DigitTable::parse` | 2,648,199 B |

第 1 版的出貨檔（建檔時的 `data/lexicon`）是 25,345,848 位元組；第 2 版加進數字表時量到整個檔 29,435,596 位元組（主詞庫 13 段到 26,787,392 為止，數字表 2,648,199 位元組；`lexbin/tests.rs` 的出貨資料測試印出每一段），是 `MAX_FILE`（128 MiB）的 0.22 倍。執行時由段重建的只有 `syl_ids`（由第 0 段）與 `colloq_syls`（由第 1 段，編號 S + 索引）兩個雜湊表；`max_len` 由主讀音的鍵長算出，不從檔裡讀。`Lexicon` 上的模糊輸入表照舊在第一次需要時才建。

### 4.2 檢查的順序

1. 檔頭的邊界（第 1 條）。
2. 內容雜湊（第 4 條）。
3. **每一次**都跑全部結構檢查：`Core::validate()`（第 1–3 條與第 28 條再查一次，然後第 5–27 條，最後數字表的第 29–38 條，§4.4）。

只有一個驗證函式 `Core::validate()`（映射載入路徑以 `Core::validate_on(&staged)` 直接在未封存映射上執行）：映射解碼後跑，`lexbin build` 寫出之前跑（建檔工具把剛建好的影像整個走一遍載入的檢查），測試裡也對從文字建的主詞庫跑（證明出貨資料過得了、驗證不比資料嚴）。從文字建的影像在記憶體裡、沒有算雜湊，所以第 4 條不在 `validate` 裡，而在執行時開檔（`lexbin::open`）與記憶體位元組解析（`lexbin::parse`）於解碼之前查。驗證的成本最多 O(N log N)；配置的大小只用「段長 ÷ 元素大小」算出的數，從不用檔頭讀到的計數直接配置。「不 panic」靠這些檢查做到，不靠 FFI 的 `catch_unwind`。

### 4.3 不變量與錯誤種類

每條不成立回 `LexbinError` 的一個種類（只帶種類，不帶內容；R2）。上限：檔案 128 MiB（`MAX_FILE`，出貨檔的 4.6 倍）；音節名 32 位元組；鍵長 64；音節名個數 8,192（`MAX_SYLS`，`syl_names` 與常談音節名合計；設定時出貨資料是 1,417 + 2）；`overlay_extra`、`variants`、`manual` 各 4,096 個（建檔時出貨資料是 0、35、38）；手動詞與異體列的讀音最多 64 個音節（`-` 少於 64 個；出貨資料最多 7 個；字串長度不另設上限，只受段長限制）、異體列 `less`／`more` 的字串 256 位元組（`MAX_WORD_BYTES`＝64 個 4 位元組的字；出貨資料最長 21），手動詞最多 64 個字（字串長度同樣只受段長限制）。

| # | 不變量 | 錯誤 |
|---|---|---|
| 1 | 檔案長度在 720 與 128 MiB 之間；魔術字；版本完全等於 2。魔術字與版本在問檔頭長度之前就讀（只要有 12 位元組）：第 1 版的檔（檔頭比較短）不論多短都回 `Version` | `Size`、`Magic`、`Version` |
| 2 | 工具字串 ≤ 64 位元組、可見 ASCII，其後補零；含名單旗標 0 或 1；neutral delta 有限且 ≥ 0；保留欄位是零（必備的五個來源檔的欄位固定在檔頭，值不檢查：載入時另和資料目錄比，§5） | `Header` |
| 3 | 固定版面（§4.1），所有算術用 u64 的 checked 運算再轉 `usize`；`main_ents` 段剛好 8 位元組 | `Layout` |
| 4 | 內容雜湊相符 | `Hash` |
| 5 | `syl_names`：至少一個；每個非空、≤ 32 位元組、合法 UTF-8、沒有 `-` 與控制字元；兩兩不同 | `SylNames` |
| 6 | 常談音節名：同樣的規則、兩兩不同、和 `syl_names` 不相交；編號 S + 索引 | `ColloqSyls` |
| 7 | S + C < `u32::MAX`（哨兵值） | `SylCount` |
| 8 | 主讀音鍵的每個編號 < S；常談讀音鍵的每個編號 < S + C | `KeyIds` |
| 9 | 鍵長 1–64 | `KeyLen` |
| 10 | 鍵剛好鋪滿 `key_pool`：主讀音在前、常談讀音在後，第一個位移是 0，每個位移是前一個加上它的長度，總和等於 pool 長度 | `KeyPool` |
| 11 | 主讀音的鍵嚴格遞增，常談讀音的鍵也嚴格遞增（解碼後的數值序） | `KeyOrder` |
| 12 | `max_len` 由最長的主讀音鍵算出 | — |
| 13 | `readings[0].start == 0`；起點嚴格遞增；最後一個起點 < `main_ents`；`main_ents` ≤ 詞條數（`main_ents` 段的值放不進 `usize` 也算） | `Readings` |
| 14 | 沒有常談讀音時 `main_ents` 等於詞條數；有的話第一個起點等於 `main_ents`、嚴格遞增、最後一個 < 詞條數 | `Colloq` |
| 15 | 整個字串池是合法 UTF-8 | `PoolUtf8` |
| 16 | 每個詞條：`len ≥ 1`；`off + len` ≤ 池長（u64）；兩端都在字元邊界；分數有限 | `Entry` |
| 17 | 每個讀音裡（主讀音與常談讀音）分數不遞增 | `ScoreOrder` |
| 18 | 詞的字數等於讀音的音節數：常談詞，以及主詞條（出貨資料的自檢顯示主詞條全部成立，所以一併檢查） | `WordLen` |
| 19 | `base_pool` ≤ 池長 | `BasePool` |
| 20 | `by_word` 每個元素 < `main_ents` | `ByWordRange` |
| 21 | `by_word` 的詞照位元組序嚴格遞增 | `ByWordOrder` |
| 22 | 完整：每個主詞條的詞都在 `by_word` 裡。`by_word` 指到的詞條就是自己，不必再找（第 20、21 條先成立）；其餘每筆一次二分搜尋 | `ByWordMissing` |
| 23 | 勝出規則：`by_word` 指到的是那個詞分數最高、同分取 `off` 最小（檔案裡最前面）的詞條；和第 22 條同一趟查 | `ByWordWinner` |
| 24 | `overlay_bits` 剛好 W/64 + 1 個字，第 W 位以上全是零 | `OverlayBits` |
| 25 | `overlay_extra`：非空、合法 UTF-8、嚴格遞增、都不在 `by_word`、≤ 4,096 個 | `OverlayExtra` |
| 26 | `variants`：照表檔列序（建檔與映射都不重排）；讀音索引 < R、列的音節等於那個讀音的鍵；`less ≠ more`，兩個詞都是那個讀音的詞條；(讀音, `less`) 不重複；沒有鏈（沒有一列的 `more` 等於任何一列的 `less`）；重複與鏈用排序過的暫存副本查；≤ 4,096 列 | `Variants` |
| 27 | `manual`：字數等於音節數、每個音節都是已知的名字、那個讀音下有這個詞條、≤ 4,096 組 | `Manual` |
| 28 | 選用來源：`SRC_PRESENT` 只用第 0 位；記「不在」的來源，大小與雜湊欄全是 0（和檔頭一起查，在內容雜湊之前） | `SrcPresent` |
| 29–38 | 數字表（§4.4） | 見 §4.4 |

字串清單的長度超出段、不是 UTF-8、手動詞的字串不是兩個一組，或數量超過音節名個數與第 25–27 條的上限，或手動詞超過 64 個字、手動詞與異體列的讀音含 64 個以上的 `-`、異體列的 `less`／`more` 超過 256 位元組，在解碼時就回那一段的錯誤種類（第 5、6、25、26、27 條）。這些上限在解碼時就數、在切音節或切字之前就查（讀音與詞的字串本身只受段長限制，段長已被 `MAX_FILE` 限住），超過的部分不配置，所以解碼配置的記憶體是段長的一個小常數倍，從不由檔裡讀到的計數決定；音節名個數的上限也限住由它建的雜湊表與第一次模糊查詢才建的容錯表。

### 4.4 數字表的段與檢查

數字表（`docs/spec/english-mixed.md` §7.2、§7.8）是接在主詞庫 13 段之後的 8 段，照同一個版面規則（位移＝上一段結尾對齊 8、補齊位元組是零、最後一段剛好到檔尾）。8 段全空＝這個檔沒有數字表。

| # | 段 | 元素 | 內容 | 出貨資料 |
|---|---|---|---|---|
| 13 | `digit_meta` | u64，剛好 13 個（或 0 個） | `t`（`T` 列）、`nd`（`N` 列）、`l[0..=10]`（`L` 列；第 10 個是 `10+`，第 0 個必須是 0）。`C` 次數的總和不存，載入時從 `digit_c` 重算 | 104 B |
| 14 | `digit_arena` | 位元組 | 所有鍵的字串，每個鍵一份 | 591,363 B |
| 15 | `digit_d` | 24 B：鍵（`off` u32、`len` u32，指進 arena）、兩個 u64 | `D` 列，依鍵排序 | 20,550 列 |
| 16 | `digit_w` | 16 B：鍵、一個 u64 | `W` 列，依鍵排序 | 9,515 列 |
| 17 | `digit_q` | 16 B：鍵、一個 u64 | `Q` 列，依鍵排序 | 17,972 列 |
| 18 | `digit_p_outer` | 16 B：鍵（`v`）、`start` u32、`len` u32 | `P` 列的每個 `v` 一列，依 `v` 排序，指到 `digit_p_inner` 的一段（run） | 10,745 列 |
| 19 | `digit_p_inner` | 16 B：鍵（`w`）、一個 u64 | `P` 列；**不是整段排序**，每個 run 內依 `w` 排序 | 59,479 列 |
| 20 | `digit_c` | 12 B：字元的 Unicode 純量值 u32、一個 u64 | `C` 列，依數值排序 | 13 列 |

鍵的排序是 UTF-8 位元組序；重複的鍵在建表時已照文字模式的規則合併（留最後一列）。檔裡鍵長是 u32，但必須放得進 u16（文字建法的上限）。

每一次載入都跑 `digits::check`（由 `Core::validate` 呼叫），文字模式的 `DigitTable::parse` 建好之後也跑同一個函式：兩種模式對同一份 `digits.tsv` 要嘛都有表、要嘛都沒有，映射格式不接受比文字格式多的表。O(段長)，不配置、不 panic。每條一個錯誤種類：

| # | 檢查 | 錯誤 |
|---|---|---|
| 29 | 有或沒有：`digit_meta` 只能是 0 或 13 個元素；0 個時其他 7 段也必須全空；`SRC_PRESENT` 第 0 位是 0 時不能有表 | `DigitPresence` |
| 30 | `digit_arena` 整段是合法 UTF-8 | `DigitArena` |
| 31 | 每個鍵（`d`、`w`、`q`、`p_outer`、`p_inner`）：結尾（u64 算）不超過 arena、兩端都在字元邊界、長度 ≤ 65,535；五段所有鍵的長度加起來不超過 arena（建檔時每列的鍵各寫一次，加起來剛好等於 arena；有了這條，掃鍵與比順序的總工作量才不會因為許多列指向同一段位元組而超過 O(arena)） | `DigitSpan` |
| 32 | 鍵與 `C` 的字元不含 `\t`、`\n`（文字格式用這兩個字元切欄、切行，寫不出含它們的鍵） | `DigitKey` |
| 33 | `d`、`w`、`q` 各依鍵嚴格遞增；`p_outer` 依 `v` 嚴格遞增 | `DigitOrder` |
| 34 | run 鋪滿 `p_inner`：第一個 `start` 是 0、下一個的 `start` 等於上一個的 `start + len`（u64 算；查詢時兩者相加）、每個 `len ≥ 1`、最後一個的結尾等於 `p_inner` 的列數（所以 `p_outer` 空的時候 `p_inner` 也必須是空的） | `DigitRuns` |
| 35 | 每個 run 內依 `w` 嚴格遞增 | `DigitRunOrder` |
| 36 | `C`：每筆是 Unicode 純量值（不是代理區、不超過 0x10FFFF），依數值嚴格遞增 | `DigitChar` |
| 37 | `t > 0`、`nd > 0`、`C` 次數總和 > 0（沒有 `C` 列或次數全 0 時字元機率是 0/0、分數變 NaN）；`l[0]` 是 0 | `DigitCounts` |
| 38 | `W`、`L`、`C`、`P` 的次數總和各自不超過 64 位元（`p_len`、數字層的 `DigitSums::build` 與 `Scorer::counts` 會把其中一部分加起來，不另外檢查溢位）。`D`、`Q` 的次數只逐筆讀，不設這條 | `DigitOverflow` |

段長不是元素大小的整數倍由第 3 條（`Layout`）擋。文字的 `DigitTable::parse` 因為跑同一個 `check`，第 38 條的四種溢位在文字模式也回「沒有表」（以前文字模式接受這種表、查詢時可能溢位；出貨資料不受影響）。

讀法：`DigitTable` 是「8 段位元組＋每段的位置」，經一個小端視圖（`digits::View`）就地讀，每個元素用 `from_le_bytes` 解碼，不轉型成結構指標、不重解讀切片，查詢路徑上沒有 `unsafe`。二分搜尋直接比鍵的位元組，查詢與檢查共用同一個比較（`<[u8]>::cmp`）；要把鍵當字串用時以 `str::from_utf8` 取（檢查過不會失敗；取不出時回空字串，不 `unwrap`）。位元組來自自己的一塊記憶體（文字建的）或主詞庫的影像（映射的；`DigitTable` 持有主詞庫的 `Arc`，映射跟著它活著）。

**位元組序**：小端位元組直接逐位元組比較的順序不等於數值順序（1 的位元組 `01 00 00 00` 排在 256 的 `00 01 00 00` 之後）。所有排序檢查、二分搜尋與層的 gallop 都先解碼再比（`lexbin/tests.rs` 的 `keys_are_ordered_by_number_not_by_bytes`）。

## 5. 執行時

- **載入與按需讀取（`BlockFile`＋`BlockCache`）**：`lexbin::open` 以 `mmap::open_regular_file(path, Some(MAX_FILE))` 開啟檔案一次，並於同一個 fd 上建立載入期暫時映射 `TempMapped::from_open_file(&file, len)`（與 `predidx-core.sjpi`、`bigram.sjli` 相同，見 `docs/spec/prediction-index-binary.md` §5、`docs/spec/models.md` §2.4）。在 `&TempMapped` 上完成標頭、內容雜湊（將 32 位元組 `image_hash` 存在 `Core` 內供 `predidx-core.sjpi` 綁定）、解碼、`validate_on` 與設定／來源檔核對後，立即解除映射（`drop(temp)`）並將同一個已開 `Arc<File>` 交給 `CoreBytes::Cached(BlockFile)`，進程不留任何持久 `mmap` VMA（記憶體優先）。速度優先（`docs/spec/c-abi.md` §5.6）時改以 `StagedMapped::open_bounded` 映射，同一組檢查（`lexbin::check_mapped`）在這份映射上做完後 `seal()` 成 `Mapped` 常駐為 `CoreBytes::Owned(OwnedBytes::Map)`：讀的位元組就是檢查過的位元組，不再依路徑重開、不做第二次映射；所有讀取照舊經有檢查的索引（`get`、`le32`／`le64`），查詢結果和記憶體優先逐位元組相同。記憶體優先時穩態查詢透過共用 4 KiB `BlockCache` 隨需讀取（速度優先時直接讀常駐映射）；一次性啟動／建構全表掃描（`LayerBuilder::finish`、`Core::to_parts`、讀音表／預測索引／封頂與數字合法表建構）透過 `Core::startup_view`／`Lexicon::startup_view` 經 `TempMapped::from_block_file`（封裝在 `mmap.rs` 的暫時映射，函式返回前立即 `drop` 解除映射，不留持久 VMA；映射失敗時自動退回 `BlockFile` 或分塊 `read_direct_exact_at` 直接讀取以避免污染 `BlockCache`）讀取，`DigitTable::sections`／`all_words_sharded`／`DigitSums::build` 則使用分塊 `read_direct_exact_at`。所有穩態 `BlockFile` 查詢皆為純安全 Rust（零 `unsafe`），每次索引均檢查段邊界、溢位（`checked_mul`／`checked_add`）、長度上限（詞長 `MAX_WORD_BYTES`＝256、讀音鍵長 `MAX_KEY_LEN`＝64、數字鍵長 `u16::MAX`）與 UTF-8（`std::str::from_utf8`）；遇到 I/O 失敗（含載入後截斷）、越界／長度溢位或非法 UTF-8 時，以不含路徑的固定訊息 `block_cache::IO_PANIC_MSG` fail-closed（C ABI 攔截為碼 4，維持 R2）。雜湊僅於載入期驗證，未觸發前述錯誤之其他載入後原地改寫仍由 §6「不得原地改寫」契約禁止，不保證一律回傳碼 4。
- **留在檔案裡的表**：`readings`、`ents`、`words`、`by_word`、`colloq`、`overlay_bits`、`key_pool` 與數字表 8 段。每次讀一個元素就地以 `from_le_bytes` 解碼（`Core::reading`、`ent`、`by_word_at`、`pool_str` 等），不轉型成結構指標、不重解讀切片；查詢回傳 `WordBuf<'_>`（借用記憶體切片、≤ 64 位元組堆疊內嵌或堆積擁有字串，皆由 `std::str::from_utf8` 驗證）。查詢路徑上沒有 `unsafe`。
- **讀音鍵**：`key_pool` 不複製到 heap。`Core::key_of`、`Lexicon::key_of`、`reading_syl_ids` 回 `KeyIds`（切片、≤ 16 音節堆疊內嵌或堆積陣列，邏輯比較一律以數值序，不比小端位元組序，`docs/spec/prediction-index-binary.md` §8）；詞包層自己的讀音鍵也存成小端位元組，用同一個型別。
- **解碼到 heap 的表**：`syl_names` 與兩個雜湊表、`manual`、`variants`、`overlay_extra`，以及兩張 L1 常駐導引目錄 `first_syl_off`（約 5.7 KiB，按首音節縮小 `readings` 二分搜尋範圍）與 `by_word_fence`（約 12–16 KiB，每 256 詞一個 8 位元組前綴柵欄縮小 `by_word` 二分搜尋範圍）。出貨資料上 `key_pool` 是 5.08 MiB（1,331,053 項），其餘解碼到 heap 的約 0.16 MiB；留在檔案的其他表 20.44 MiB（`engine.rs` 的測試 `core_size::the_core_fields_of_the_shipped_data` 逐欄位加總 `len × size_of`，雜湊表用 hashbrown 的配置估計）。
- **過期與設定**：每次載入（App 也一樣）由 `lexbin::open` 在載入期的映射上（記憶體優先是 `&TempMapped`，速度優先是 `StagedMapped`）直接執行容器檢查、內容雜湊、解碼與 `validate_on` 之後，先比對檔頭的建檔設定（含不含名單、neutral delta）和這次執行的設定，不同就是詞庫載入失敗（`Settings`），不退回文字建法；再比對檔頭記的來源檔大小和資料目錄裡的實際大小（每個來源一次 `stat`），不同也一樣（`Stale`）。評測 CLI 與重播用 `--lexicon-bin` 時另外重算來源檔（必備的五個，加上記「在」的選用來源）的 SHA-256 和檔頭比對（`SourceHash`，印出是哪一個檔）；`--lexicon-bin` 和 `--no-names` 一起用直接拒絕，和不同的 `--neutral-delta` 一起用由 `Settings` 拒絕。全部核對通過後，記憶體優先才解除暫時映射並轉為 `CoreBytes::Cached(BlockFile)`；速度優先把同一份映射 `seal()` 成 `Mapped`，存為 `CoreBytes::Owned(OwnedBytes::Map)`（`docs/spec/c-abi.md` §5.6）。
- **選用來源（`digits.tsv`）**：文字模式下 `digits.tsv` 缺檔或解析失敗＝數字功能關閉、什麼都不說；映射模式照同一個結果，缺檔不讓整個詞庫起不來。
  - 建檔：`digits.tsv` 存在就記「在」、記大小與 SHA-256，用 `DigitTable::parse` 建表；解析失敗（或不是 UTF-8）也記「在」，但檔裡沒有表（8 段全空），和文字模式「解析失敗＝關閉」相同。不存在（`NotFound`）就記「不在」、大小與雜湊全是 0、沒有表。其他讀取錯誤讓建檔失敗。
  - 載入：記「在」的必須存在而且大小相同（`--lexicon-bin` 的強制路另核對 SHA-256）；記「不在」的必須是 `NotFound`，否則 `Stale("digits.tsv")`。建檔之後才放進或拿走 `digits.tsv` 都是載入失敗，不退回文字。
  - 數字表：主詞庫是映射來的，引擎就從這個檔取數字表（`engine::load_digit_table` → `Lexicon::core_digit_table` → `DigitTable::of_core`），不讀 `digits.tsv` 的內容；檔裡沒有表時 `digit_table` 是 `None`（功能關閉）。主詞庫從文字建時照舊讀 `digits.tsv`。共用的引擎（`Shared`）照舊沿用已載入的表。測試與工具的 `set_digit_table`、`load_digits(path)` 照舊吃文字建的表；評測 CLI 的解碼路與 `tools/` 的 Python 工具照舊讀文字檔。
- **App 不重算文字的雜湊**：bundle 裡的 `.sjlx` 與文字由 `scripts/build-app.sh` 同時產生、`scripts/check-app.sh` 核對（§7），執行時只比大小。
- **來源記錄**：`Lexicon::core_source()`／`Engine::lexicon_source()` 回 `mmap` 或 `text`。評測 CLI、`shanjie-replay` 與 `pack_switch_bench` 在 stderr 印一行 `lexicon: source=mmap` 或 `lexicon: source=text`；數字表另有 `Engine::digits_source()`：`mmap`（從 `.sjlx` 的 `BlockFile` 就地讀）、`text`（從 `digits.tsv` 建的，含測試與工具設進去的表）或 `none`（沒有表）；`shanjie-replay`、評測 CLI 的 `--pred-row-dump` 與 `pack_switch_bench` 在 stderr 多印一行 `digits: source=…`（評測 CLI 的解碼路不建引擎、不讀數字表，不印）。摘要行、`--rowstats`、`--picks` 不變。App 不為此改程式，C ABI 不變：要確認 App 走預編譯檔，看輸入法行程有沒有以檔案描述子開啟 bundle 裡的 `lexicon-core.sjlx`（`lsof -p <PID>`；記憶體優先時進程不留持久 `mmap` VMA，速度優先時這個檔是常駐唯讀映射，`docs/spec/c-abi.md` §5.6）。
- **分段計時**：`phase-timing` 編譯時，`new_with_packs` 的分段多出 `lexbin_map`、`lexbin_hash`（含檔頭檢查）、`lexbin_decode`、`lexbin_validate`、`lexbin_sources`（來源檔的大小或雜湊）。`pack_switch_bench phases <放了 .sjlx 的資料夾> data/packs data/lm <遮罩> <輪數>` 在 stderr 的 `laps new_with_packs` 那行印出。
- **資料目錄裡的同名項目**：`lexicon-core.sjlx` 完全不存在才走文字建法；壞掉的符號連結（`symlink_metadata` 看得到、打不開）算載入失敗，不退回文字。
- **記憶體**（1 列 `shanjie-eval --lm data/lm/bigram.sjlm --profile formal --dev 302 --limit 1`，`/usr/bin/time -l` 的 peak memory footprint，Mac、交錯 3 輪、1 分鐘負載約 3.1，不是閒置窗）：映射 95.6–95.8 MB；文字建法 130.8–131.2 MB；這個格式之前的文字建法（`d3f450ea`）117.7–119.4 MB；影像改成一次配到最終長度、邊寫邊釋放表之前的文字建法（`9b21a6bf`，影像邊寫邊倍增、最後再縮成剛好大小）150.4–150.7 MB。文字建法仍比 `d3f450ea` 高約 12 MB，沒有再拆是哪一段造成的。
- 封頂後的主詞庫與預測索引的主詞庫部分不在這個檔裡：它們依賴模型（`load_lm` 之後才有），在另一個預編譯檔 `predidx-core.sjpi`（`docs/spec/prediction-index-binary.md`）。數字合法表的主詞庫部分也不在這個檔裡，但它只看這個檔的讀音與詞、不依賴模型，載入時建。沒有 `predidx-core.sjpi` 時 `load_lm` 為封頂遮罩（含精選防拆位元 `curated_bits`，由 `stream_capping_word_bits`／`stream_curated_word_bits` 在記憶體建置、不進 `.sjlx`）逐行讀 `overlay-add.tsv` 與 `names-add.tsv`。不論有沒有它，映射這個檔時要比各份來源的大小、建立引擎時檢查指定詞加分表要讀 `bopomola-data.txt`、`overlay-add.tsv`、`names-add.tsv`、讀音表要讀 `bopomola-data.txt`（後兩件有 `load-derived.sjld` 時，只對它涵蓋的部分不必讀：加分表的雜湊和檔裡記的相同；讀音表則要詞包不會改到它，而且 `std-exempt.tsv` 的雜湊和檔裡記的相同。見 `docs/spec/load-derived-binary.md`），所以四份文字照舊留在 bundle 與安裝資料夾裡；`digits.tsv` 也照舊留著（載入時比它的大小）。詞包的列也不在這個檔裡：預設四包的那一層有自己的預編譯檔 `packs-default.sjpk`（`docs/spec/pack-layer-binary.md`），其他組合從 TSV 自建。
- **量到的大小**（第 2 版加進數字表前，`core_size::the_digit_table_and_model_index_fields_of_the_shipped_data`，文字模式）：數字表在 heap 2.53 MiB（arena 591,363 B、`d` 493,200 B、`w` 152,240 B、`q` 287,552 B、`p_outer` 171,920 B、`p_inner` 951,664 B、`c` 208 B）；走映射後這些都在檔裡。同一支測試在 `ERow` 壓為 16 B 後量到英文自動表（`english.tsv`）文字常駐為 6.28 MiB（6,584,742 B：`arena` 1,944,166 B、`d` 1,219,344 B、`e` 3,200,000 B、`g3` 209,984 B、`g2` 11,248 B）；改由獨立排序二進位檔 `english-auto.sjea`（`SJEA0001`）走 `BlockFile` 後，記憶體優先時常駐 heap 只剩標量與每 4 KiB 群首表（約 13 KiB，`<= 50 KiB`），速度優先時改持封存常駐映射（不經 `BlockCache`）；iOS 的 bundle 不放 `english.tsv` 亦不放 `english-auto.sjea`（`docs/spec/english-mixed.md` §1.2、§16.5）。

## 6. 使用期間的檔案

使用期間檔案不能被原地改寫或截斷（與 `predidx-core.sjpi`、`bigram.sjlm` 等 `BlockFile` 資產相同）：載入完成後 `Core` 持有同一個已開啟檔案的 fd（`BlockFile`），因此在支援活躍檔案改名取代的平台（macOS／Linux）以原子改名換檔時，舊引擎仍讀到原本 inode 的完整位元組；Windows 則因 `FILE_SHARE_READ` 須先釋放持有控制代碼的物件再換檔（見 `docs/spec/windows-tip.md` §2.2）。若遭外部截斷、拔除外接碟或出現越界／非法 UTF-8 等可偵測錯誤，讀取端會以固定訊息 `block_cache::IO_PANIC_MSG` fail-closed（在 C ABI 邊界攔截為碼 4，不會 SIGBUS，也不洩漏路徑或輸入）；例外是換詞包與換排列：建表時會把檔再短暫映射一次（`docs/spec/decoder.md` §3.5），讀到已被截掉的頁時程序會因 SIGBUS 結束。這是記憶體優先的姿態；速度優先（`docs/spec/c-abi.md` §5.6）時這個檔與 `predidx-core.sjpi`、`bigram.sjlm` 等其他大型隨附檔都常駐映射，截斷之後讀到新檔尾之後的頁可能 SIGBUS（`docs/spec/models.md` §2.2）；「不得原地改寫或截斷」兩種模式都適用。因雜湊只在載入時驗證，未違反邊界與 UTF-8 規則的其他載入後原地改寫（例如同長合法 UTF-8 位元組置換）仍由「不得原地改寫」契約禁止，不保證一律回傳碼 4。App 更新是整個 bundle 以改名換掉；Windows 安裝程式先停常駐程序再換檔；`lexbin build` 一律先寫同資料夾的暫存檔再改名換上，從不開目標檔來寫。

## 7. 建檔與打包

- `shanjie-eval lexbin build --out <檔> [--lexicon <資料夾>]`（預設 `data/lexicon`）：建好影像、跑一次 §4.2 的全部檢查（含雜湊），再寫到 `<檔>` 旁邊的 `.<檔名>.tmp<PID>`（`create_new`）、`sync`、改名換上；建好暫存檔之後的任何失敗都刪掉它，暫存名已經有別的檔（`create_new` 拒絕）時不碰那個檔、直接失敗。六個建檔指令（`lexbin`、`predidx`、`lmidx`、`engauto`、`packimg`、`loadderived`）的 `--out` 都用同一支檢查，在建檔之前：`--out` 解析連結後是某個輸入資料夾裡的檔就拒絕，什麼都不寫；有模型的指令，模型所在的資料夾也算（`loadderived build` 不讀模型）；只看資料夾的第一層。同一種舊輸出不算輸入，照常換掉：檔名是那個指令的固定檔名（`lmidx` 是模型檔名把副檔名換成 `.sjli`；壞檔也算），或開頭八個位元組是它的魔術字（只讀一般檔案的開頭；具名管線之類的不打開，照輸入拒絕）。輸出檔已經在、而某個輸入資料夾列不出來時也停止。測試：`cli/tests/out_clobber.rs`。
- **macOS**：`scripts/build-app.sh` 先 `cargo build --release --locked -p cli --bin shanjie-eval`，把四份文字、`variant-order.tsv` 與 `digits.tsv` 複製進 `Contents/Resources` 之後（`digits.tsv` 要先就位：晚於建檔才複製，建出來的檔會記「`digits.tsv` 不在」、數字功能靜靜關掉，而且 bundle 裡有 `digits.tsv` 時載入是 `Stale`），從那幾份複本建 `Resources/lexicon-core.sjlx`，照現行規則簽章（bundle 的簽章封存它）。`scripts/check-app.sh` 要求這個檔存在，並用同一個評測 CLI 在新的 `mktemp -d` 資料夾從 repo 的 `data/lexicon` 重建一次，和 bundle 裡的逐位元組比對，不同就失敗。CC BY-SA 的署名檔列出它（它由 `overlay-add.tsv` 與 `names-add.tsv` 等建成）。同一個資料夾的 `predidx-core.sjpi` 照同樣的做法打包，見 `docs/spec/prediction-index-binary.md` §5。`packs-default.sjpk` 也是，見 `docs/spec/pack-layer-binary.md` §6。
- **Windows**：`scripts/windows/build-msi.ps1 binaries` 另外編 `shanjie-eval`（repo 自己的 target 資料夾）並從 repo 的 `data\lexicon`（`digits.tsv` 本來就在裡面）建 `<dir>\bin\lexicon-core.sjlx`（資料，不簽章）；`windows/installer/shanjie.wxs` 把它裝到 `data\lexicon\`；`scripts/windows/check-msi.ps1` 用同一個評測 CLI 從 repo 的 `data\lexicon` 重建並比對雜湊，署名檔的第一段也要列出它。
- `macos/Tests/ShanjieKitTests/Support.swift` 的資源資料夾也有這個檔（缺檔或比 `target/release/shanjie-eval` 或輸入檔舊才重建，比對輸入檔的實際目標修改時間，與 `docs/spec/prediction-index-binary.md` §5 相同），所以 Swift 測試的引擎和 App 一樣走映射；CI 的 Swift 工作與 `make test-swift`（及 `test-swift-timing`）因此先編評測 CLI（`cargo build --release --locked -p cli --bin shanjie-eval`），新的樹不缺、舊的不會被沿用。

## 8. 測試

- `core/src/lexbin/tests.rs`：
  - 每條檢查各至少一個壞檔案例（`container_cases`、`syllable_cases`、`key_and_reading_cases`、`entry_cases`、`by_word_cases`、`bit_extra_variant_and_manual_cases`）；`main_ents` 段 16 位元組（後面的段跟著移、版面其餘都對）回 `Layout`。解碼時就數的上限（音節名個數剛好 8,192 可以、多一個不行；1 MiB 的 `-` 讀音、65 個音節、65 個字、超過長度的詞）另外只跑 `decode`，斷言解碼本身就拒絕。
  - 文字超過上限（4,200 列手動詞、4,200 列異體、4,200 個 `overlay_extra` 詞、8,193 個音節名）回 `Error::LexiconCap`，不 panic（`text_past_a_cap_is_an_error`）。除了「內容雜湊不符」那一例，每個案例改完內容後重算雜湊（或從改過的表重新編碼），讓檔案通過雜湊、碰到後面的結構檢查，並斷言回的是上表指定的錯誤種類。第 7 條要四十億個音節名才能違反，只在程式裡以 u64 比較。
  - 第 22、23 條只搜尋 `by_word` 沒有指到的詞條。每個詞條都搜尋的舊做法留在 `core/src/lexbin/by_word_search.rs`（只給測試）：上面每個跑完整檢查的壞檔案例與下面每一次突變，都用兩種做法跑整個 `parse`，答案必須相同。另有：兩個錯誤同時在時先報詞條編號小的那個、同分與同位移（`by_word_names_most_entries_and_the_first_bad_one_is_reported`）；沒有重複的詞時搜尋 0 次、詞條數 63／64／65／128 時最後一筆是壞的（`by_word_is_checked_to_the_last_entry`）；重複詞很多的小詞庫 2,000 次、每次兩處，改 `by_word`、詞、分數、主詞條與常談的分界，兩種錯誤各至少 50 次（`entry_and_by_word_mutations_get_the_answer_of_the_search`）。
  - 往返與文字主詞庫的驗證（`an_image_round_trips_and_the_text_core_passes_the_same_checks`）、位元組序對數值序（`keys_are_ordered_by_number_not_by_bytes`）。
  - 模糊測試：固定種子，2,000 次隨機改 1–3 個位元（`random_byte_mutations_are_refused_or_safe`）與 600 次照結構改計數、位移、讀音起點、鍵長、`by_word`、詞條分數的低 32 位元（`structured_mutations_are_refused_or_safe`；每次都改到位元組，和原值相同就重抽），每次重算雜湊；被接受的檔都要往返成立，並跑完整個查詢面（每個讀音的詞條開關常談各一次、每個詞的 `by_word` 查詢、`colloq_range`、音節；結構突變另建封頂主詞庫、預測索引、疊一個詞包的層）不 panic。
  - 過期與設定、壞掉的符號連結（`a_stale_file_or_other_settings_are_refused`）、原子改名（`the_build_replaces_the_file_by_rename`：目標的 inode 改變，舊的映射照讀舊位元組；暫存名已有別的檔時寫入失敗、那個檔留著）。
  - 出貨資料（release）：從文字建的主詞庫與映射的主詞庫逐欄位相同（分數按位元）、表的位元組相同、建兩次相同、往返成立、文字主詞庫過 `validate`（`the_shipped_core_mapped_equals_the_core_built_from_the_text`）；第 22、23 條的搜尋次數等於主詞條數減詞數，舊做法等於主詞條數（`the_shipped_entries_by_word_names_are_not_searched_for`）；從重複詞的詞條改 200 次，兩種做法答案相同，兩種錯誤各至少 20 次（`shipped_entry_mutations_get_the_answer_of_the_search`）。
  - 數字表（第 2 版）：
    - `digit_table_cases`：§4.4 每條檢查至少一個壞檔，斷言指定的錯誤種類：鍵越界（含 u32 溢位）、切在字元中間（兩端各一）、鍵長 65,536、鍵的長度總和超過 arena、arena 不是 UTF-8；`d`／`w`／`q` 亂序、重複鍵、`p_outer` 重複鍵；run 重疊、留空洞、第一個不從 0 開始、空 run、`start + len` 超過 u32、`p_inner` 有列不在任何 run、`p_outer` 空而 `p_inner` 不空；run 內亂序；`C` 存代理區的值、超過 0x10FFFF、亂序；`t` 或 `nd` 是 0、`l[0]` 非零、沒有 `C` 列、`C` 次數全 0；`W`、`L`、`C`、`P` 次數總和各自溢位（`Q` 的大次數照樣接受）；`SRC_PRESENT` 用了別的位元、記「不在」但大小或雜湊非零、記「不在」但有表；`digit_meta` 是 5 個或 14 個元素、`digit_meta` 空而其他段不空；鍵或 `C` 字元含 `\t`、`\n`。
    - 往返與逐元素相同（`a_digit_table_round_trips_through_the_image`）；選用來源（`the_digit_table_is_an_optional_source`：缺檔建、缺檔載入時詞庫照常而數字功能關；建時缺載入時有、建時有載入時缺、大小不同都是 `Stale`；同大小不同內容只有強制路的 `SourceHash` 看得到；解析失敗或不是 UTF-8 的 `digits.tsv` 建出沒有表的檔、詞庫照常）。
    - 模糊測試（`digit_mutations_are_refused_or_safe_within_the_time_limit`）：固定種子，2,000 次在數字段、它們的段表項、`SRC_PRESENT` 與第六個來源欄裡改 1–3 個位元、重算雜湊；每一次不是被拒絕，就是往返成立並跑一組固定查詢（`p_len`、`p_ch`、`p_d_given`、`p_w_given_vd`、`successors`、數字層的 `DigitSums::build`、已有數字送出後的 `decide`（走到 `choose` 與數字前文的 `Scorer::counts`））不 panic；每一次在另一條執行緒、5 秒逾時。debug 版跑時 overflow checks 開著。
    - 出貨資料（release）：數字表用文字建一份、寫進檔、映射讀回，逐元素相同（鍵比字串、次數比數值、`C` 的總和相同），8 段的位元組也相同。
  - `core/src/digits.rs`：文字模式對四種溢位各回「沒有表」（`count_sums_past_64_bits_give_no_table`）；舊的雜湊表實作對新表的逐位元比對照舊（`digit_table_flat_equals_hashmap_oracle`）。
- `core/tests/pack_layer.rs`：41 種遮罩的結構比對另跑一份「主詞庫來自映射」（`every_pack_mask_reads_as_the_lexicon_parsed_from_one_text_over_the_mapped_core`），並以 `same_lexicon` 比映射的主詞庫與文字建的主詞庫；文字那一邊斷言來源是 `text`。
- `cli/tests/lexbin.rs`：`lexbin build` 的檔可重現、`--lexicon-bin` 對不帶的摘要行與 `--rowstats` 逐位元組相同且 stderr 是 `source=mmap`、`--no-names` 與不同的 `--neutral-delta` 被拒絕；壞掉的檔在評測 CLI 與 `shanjie-replay` 都印出是哪一條（`bad lexicon-core.sjlx (Hash)`）；用「`digits.tsv` 換成同大小、不同內容」的資料夾建出來的檔，`--lexicon-bin` 在兩個工具都因來源雜湊不符拒絕（`was not built from this digits.tsv`），回非零、不是 panic。`cli/tests/lmidx.rs` 的 `all_five_sources_are_mapped_together`：`--lexicon-bin --predidx-bin --lmidx-bin` 一起給時 stderr 五行來源（含 `digits`）都是 `mmap`，摘要行與 `--rowstats` 和都不給時逐位元組相同。
