# C ABI 的版本、回傳碼與相容規則

這份寫的是現在的行為。

範圍：核心（`core`）對殼的 C 介面怎麼演進、怎麼回報錯誤、記憶體歸誰、哪些呼叫順序與預設值是約定。宣告和每個函式的語意以 `core/include/shanjie.h` 為準（標頭註解就是函式參考），實作在 `core/src/ffi.rs`；這份不重抄函式清單，只寫版本、回傳碼、所有權與相容規則。按鍵規則見 `docs/spec/keys-and-composition.md`，隱私規則 R2 的全文見 `docs/spec/privacy.md`，殼怎麼呼叫見 `docs/spec/macos-shell.md`，Windows 的使用方式見 `docs/spec/windows-tip.md`。

## 1. 來源與優先順序

- 標頭 `core/include/shanjie.h` 與 `ffi.rs` 的 `#[repr(C)]` 型別、`extern "C"` 簽名、回傳碼必須逐項一致（欄位順序、型別、碼）。兩者不一致時以 `ffi.rs` 的實際行為為準，並在同一個改動裡把標頭改對。
- 標頭註解與這份規格不一致時，以標頭為準；這份只在版本、碼、所有權與相容規則上有發言權。
- 每個匯出函式的語意、預設值與例外寫在標頭裡它自己的註解，不在這裡重複。

## 2. 版本與相容

### 2.1 沒有版本號

- ABI 沒有版本號、版本查詢函式或功能探測；`core` crate 的版本固定是 `0.0.0`（`core/Cargo.toml`），不代表 ABI 版本。
- 相容靠「標頭與靜態庫來自同一個 commit 的同一次建置」。混用不同次建置的標頭與 `libcore.a` 是未定義行為。

### 2.2 一起建置

- `make rust` 先建 `libcore.a`（`cargo build --release --locked -p core`），Swift 套件才連結它（`make test-swift`、`make build`、`make bundle` 都依賴 `rust`）。
- 殼從原處匯入標頭：`macos/Sources/CShanjie/module.modulemap` 直接指到 `core/include/shanjie.h`，沒有複本可以漂移。
- Makefile 有兩道後備，避免 SwiftPM 沒有重編：`libcore.a` 比 Swift 產物新就刪掉產物重連結；標頭比產物新就刪掉 Clang 模組快取與相關產物（標頭預編譯模組有快取，只改標頭會拿舊宣告編譯）。
- App 把核心靜態連結進輸入法程式，所以執行期不會有版本錯配，只有建置期的錯配要防。

### 2.3 怎麼擴充

目前的做法，改 ABI 時照辦：

- **新增函式**：加在標頭與 `ffi.rs`，不改既有函式的簽名與意義。
- **輸出結構新增欄位**：只加在 `ShanjieOutput` 的尾端（`candidate_vertical`、`english_run_utf16_start`、`english_run_utf16_len` 就是這樣加的）；既有欄位的位置、型別、意義不改。輸出由核心配置、殼只讀，尾端新欄位不會破壞只讀前面欄位的程式，但殼仍要用新標頭重編，不混用。
- **擴大設定的值域**：舊值的行為不變，新值只在殼明確送出時才有（`set_key_scheme` 從 0–1 擴到 0–2、`set_punct_layout` 從 0–1 擴到 0–3：2／3 回 0 與快照，4 起回 2；按鍵習慣 2 與標點排列 2／3 的規則見 `docs/spec/keys-and-composition.md` §4.1.2、§8.1）。新增的函式 `shanjie_engine_set_full_width`（回快照，0 或 1）與 `shanjie_engine_full_width`（只讀，寫入 0 或 1，回 1 表示指標是 NULL；回 4 不重設任何東西）依「新增函式」辦理。
- **新設定**：預設值要讓引擎和沒有這個功能時逐位元相同（例如 `set_fuzzy` 的 0 什麼都不改）；例外是 `set_tone3`（三聲變調與口語變調共用），預設開（`docs/spec/decoder.md` §6.6），0 才和沒有這兩個功能時相同。殼在每次建引擎後把所有設定重送一遍，因為重建的引擎一律從核心預設值開始（§6）。
- **位元遮罩**：未定義的位元回 2 且狀態不變（`new_packs` 的 `packs`、`set_fuzzy` 的 `flags`）；新增位元就是延伸可接受的遮罩（`set_fuzzy` 可接受 0–63，位元 0–3 四對模糊音、位元 4 鄰鍵打錯、位元 5 單一注音打錯；64 起回 2）。
- **移除或改簽名**：核心與殼在同一個改動裡改（舊的 `set_english_inline` 就是被 `set_english_overwrite` 取代後刪除，單字表的載入函式也是）。
- **改按鍵行為**：`docs/spec/keys-and-composition.md` 的規則表與 `shanjie.h` 在同一個改動裡一起改。
- 標頭是 C11，CI 用 `-std=c11 -Wall -Wextra -Werror` 編譯（§9），所以宣告不能有警告。

### 2.4 兩種使用方式

- **macOS**：Swift 經 `CShanjie` 模組匯入標頭，連結 `libcore.a`（`core` 的 crate-type 含 `staticlib`）。
- **Windows**：TSF DLL（`windows/tip`）把核心當 Rust 依賴（crate-type 含 `rlib`），直接呼叫 `core::ffi` 裡同名的 `extern "C"` 函式，不經過標頭；回傳碼、所有權與執行緒規則相同。核心在 Windows 上實作完整的 `LearnStore`（`docs/spec/windows-tip.md` §2.5），`learning_open` 與 `learning_clear` 正常存取 `learning.tsv`。

## 3. 型別約定

### 3.1 `ShanjieKey`

- `kind`：1 CHAR、2 SPACE、3 ENTER、4 BACKSPACE、5 DELETE、6 ESC、7 LEFT、8 RIGHT、9 UP、10 DOWN、11 HOME、12 END、13 TAB、14 PAGE_UP、15 PAGE_DOWN、16 KEYPAD。不在 1–16（即 `0` 或 `≥ 17`）回 2 並設 `*out = NULL`。14、15 只有殼在直排候選窗開著且沒有修飾鍵時才送（規則見 `docs/spec/keys-and-composition.md`）；16 為右方數字鍵盤字元鍵（規則見 `docs/spec/keys-and-composition.md` §4.1.3）。
- `ch`：`kind` 是 CHAR 時為 Unicode scalar（不按 Shift 的鍵帽字元；單按 Shift 的英數狀態下是鍵盤配置產生的字元），不是合法 scalar（代理碼位或超過 U+10FFFF）回 2 並設 `*out = NULL`；`kind` 是 KEYPAD（16）時必須是 `'0'`–`'9'`、`'.'`、`'+'`、`'-'`、`'*'`、`'/'`、`'='` 之一，其餘任何值（含 `0`、`'\0'`、英文字母、代理碼位或超過 `U+10FFFF`）回 2 並設 `*out = NULL`；其他 `kind`（`2`–`15`）時忽略。
- `modifiers`：bit0 Shift、bit1 Control、bit2 Option、bit3 Command、bit4 Caps Lock。bit5 以上的未定義位元不擋，照原樣交給引擎。
- `BACKSPACE` 只帶 Option 時，在按鍵習慣 0 下，由引擎消耗按鍵並編輯非空的組字區，`commit` 為空。組字區空，或候選窗仍鎖存按鍵習慣 1 時，按鍵直通。見 `docs/spec/keys-and-composition.md` §4.1 規則 1w。

### 3.2 `ShanjieOutput`

- `handled`：1 = 引擎處理了，殼不再把按鍵交給 App；0 = 直通：先插入 `commit`，再放行按鍵。
- `commit`、`preedit`：UTF-8，永遠不是 NULL，可以是空字串。`commit` 是要立刻插入的文字；`preedit` 是組字區顯示（未完成音節的注音或原始按鍵顯示插在游標處；見 `english-mixed.md`）。任何一個字串含 NUL 而建不出 C 字串時，整次呼叫回 4。
- `cursor_utf16`：游標在 `preedit` 裡的位置，單位是 UTF-16 code unit（給 `NSRange` 用），在未完成音節之後。
- `candidate_count`／`candidates`：這次輸出的候選數與陣列（收合時是目前這一頁 0–9 個，展開時是可見的排，直排時是可見的列，預測列最多 9 個）；數量為 0 時 `candidates` 是 NULL。
- `candidate_selected`：在這次輸出的 `candidates` 裡的位置；沒開候選時為 −1。−1 而 `candidate_count` > 0 是未進入的預測列（不顯示選取）。
- `candidate_columns`：0 = 收合的一列或直排；展開時橫排網格為 9、直排三欄展開為 3。`candidate_first`、`candidate_total`：`candidates[0]` 在整份清單的位置與清單長度；沒開候選時為 0。
- `candidate_vertical`：0 橫排或沒有候選；1 直排候選窗；2 直排預測列。
- `english_run_utf16_start`、`english_run_utf16_len`：英文段開著時，段在 `preedit` 裡的起點與長度（UTF-16 單位）；沒有英文段時兩個都是 0。
- `active_span_utf16_start`、`active_span_utf16_len`：組字區目前作用詞段在 `preedit` 裡的起點與長度（UTF-16 單位；組字區為空時兩個都是 0；未開窗且已解碼時，在 `key_scheme == 1` 或 `candidate_forward == 1` 下對齊 `min(cursor, N − 1)` 所在已解碼詞段，句尾保留末字所在詞段，其餘對齊 `cursor == 0 ? 0 : min(cursor − 1, N − 1)`，詳見 `docs/spec/keys-and-composition.md` §4.3、§6.1）。
- `candidate_keys`：有編號的格子用哪一組鍵選，給殼畫編號用：0 是數字 1–9（沒有編號的格子時也是 0），1 是 `a s d f g h j k l`（`docs/spec/keys-and-composition.md` §4.1.6）。
- `user_word_marking`：組字區有一段圈選時是 1，這時 `active_span_utf16_*` 就是那一段，而且沒有開著的窗；否則 0（`docs/spec/keys-and-composition.md` §4.1.7）。
- `user_word_result`：圈選中按 Enter 的那一次輸出帶結果 1–7（`SHANJIE_WORD_*`，意思見 `docs/spec/keys-and-composition.md` §4.1.7），其他輸出都是 0。帶結果的輸出 `user_word_marking` 一定是 0。
- 輸出是快照：不論這次呼叫是按鍵、選取、重設或設定函式，欄位意義相同。

## 4. 回傳碼

### 4.1 碼的意義

| 碼 | 名稱 | 意義 |
|---|---|---|
| 0 | `SHANJIE_OK` | 成功 |
| 1 | `SHANJIE_ERR_NULL` | 必要的指標是 NULL（引擎、輸出指標、路徑、工作等） |
| 2 | `SHANJIE_ERR_INVALID` | 輸入不合法：字串不是 UTF-8、`ch` 不是合法 scalar 或不在 `KEYPAD` 允許集合（`'0'`–`'9'`、`.`、`+`、`'-'`、`'*'`、`'/'`、`'='`）、`kind`（`1..=16`）／layout（`0..=3`）／mode／profile／語意校正強度超出範圍、遮罩或旗標有未定義的位元、設定值不是 0 或 1（`set_fuzzy` 例外：任一位元）、標點表格式不合法或超過上限、`insert_symbol` 符號超出長度（`1..=8` 純量值、`1..=16` UTF-16、`1..=32` UTF-8）或含控制字元／行段落分隔／雙向控制字元、`pick` 的 `index` 超出這次輸出或沒有候選窗也沒有預測列 |
| 3 | `SHANJIE_ERR_LOAD` | 資料載入失敗：資料檔或模型讀不到、格式錯、與模型不配對；`set_profile` 惰性載入目標設定的連文表失敗（保留原設定與組字、不重設引擎）；`learning_open` 的 I/O 失敗或資料夾不歸目前帳號所有；自訂詞的檔寫不進去或刪不掉（`user_word_add`、`user_word_remove`、`user_words_discard`、`user_words_clear`）；加詞或刪詞寫檔時一直被別的程式改；`user_word_remove` 做到一半的任何失敗，包括最後才發現檔案不能用 |
| 4 | `SHANJIE_ERR_INTERNAL` | 內部錯誤：攔下的 panic、解碼錯誤，或輸出字串含 NUL |
| 5 | `SHANJIE_NO_CHANGE` | 沒有改變。只有 `shanjie_engine_rerank_apply`、`shanjie_engine_pred_apply`、`shanjie_engine_user_word_add`（現在不能學，所以沒有加）與 `shanjie_engine_user_words_import`（`dry_run = 0/1` 於隱私閘門關閉時）會回 |
| 6 | `SHANJIE_FULL` | 自訂詞已滿或拒絕寫入：超過 5,000 個、檔案會超過 1 MiB，或 `user_words_import`（`dry_run = 0`）重解析後的 `kept_lines()` 與原本檔案不同。只有 `user_word_add` 與 `user_words_import`（`dry_run = 0`）會回 |
| 7 | `SHANJIE_UNAVAILABLE` | 自訂詞的檔沒有開，或現在不能用（原因看 `user_words_list`）。磁碟上的檔沒有動；這次要做的事也什麼都沒做，但 `user_words_open` 例外：它回 7 時，之前開好的清單已經換掉、不再使用。只有自訂詞的函式會回 |
| 8 | `SHANJIE_STALE` | 清單在使用者看到之後變過（別的呼叫改的，或 `userwords.tsv` 被改過）。只看清單的版本：不保證 `.corrupt` 還是同一個檔；`userwords.tsv` 變成不能讀時回 7。只有 `user_words_discard` 會回 |

- 回傳非 0 時，輸出指標（`*out`、`*job`）一律設成 NULL，而且不配置任何記憶體；`out` 本身是 NULL 時什麼都不寫（回 1）。
- 碼 5：沒有結果（還沒 run，或 run 回 4）、結果過期、組字裡已不是工作記下的詞、候選窗開著（雙拼 `layout = 2` 與漢語拼音 `layout = 3` 例外：未展開、頁首且游標仍在第 0 項 `candidate_selected == 0 && candidate_first == 0 && candidate_columns == 0` 時允許套用）、預測列已進入、每段都選第一名、同一個工作已經套用過（前幾項是 `rerank_apply`；`pred_apply` 的碼 5 見 §5.5）。
- 載入函式失敗時引擎維持原狀（沒有就沒有，有舊的就用舊的）：`load_lm`、`load_tinylm`、`load_colloquial`、`set_punctuation`，以及惰性載入連文表失敗（碼 3）時的 `set_profile`（保留原設定與組字）。

### 4.2 各族函式怎麼用碼

- **按鍵、選取與直接插入符號**（`shanjie_engine_key`、`shanjie_engine_pick`、`shanjie_engine_insert_symbol`）：非 0 時殼當作「不處理」直通，而且不記錄這個按鍵。`pick` 回 2 時狀態不變。`shanjie_engine_insert_symbol(engine, utf8, len, out)` 供浮動符號小鍵盤直接插入符號：嚴格依序執行 `clear_out(out)` → `engine` 或 `utf8` 為 NULL 回 1 → `len == 0 || len > 32` 早於切片建立回 2 → UTF-8 與安全字元驗證（`1..=8` 純量值、`1..=16` UTF-16、拒收 `is_control()` 含 C0／DEL／C1、`U+2028`/`U+2029` 及 BiDi 控制字元）不通過回 2 且狀態不變 → `guard` 內執行 `Engine::insert_symbol`（回 4 時呼叫 `discard(engine)`）；在 `Layout::Standard | Layout::Eten` 下會先清除預測列／標點與符號彈窗／半截注音並結算進行中的英文段或可見數字段（重設 `pred_dirty = false`），空組字區直接送出並 `clear_left()`，組字中以 `_punct_<sym>` 寫入游標處並前置溢位文字；在 `Layout::Flypy | Layout::Pinyin` 下以 `[現有組字] + sym` 原子送出並清空。
- **重排的三個函式**（`rerank_take`、`rerank_run`、`rerank_apply`）：它們沒有對應的按鍵，非 0 **不代表**按鍵直通。`rerank_run` 沒有引擎，碼 4 不重設任何東西。
- **預測列的三個函式**（`pred_take`、`pred_run`、`pred_apply`，§5.5）：同上，沒有對應的按鍵，非 0 不代表直通；`pred_run` 沒有引擎，碼 4 不重設任何東西。`set_pred_async` 只回碼（0、1、2），沒有快照；`pred_pending`、`pred_catch_ups` 是只讀的查詢，碼 1 或 4，4 也不重設。
- **共用部分的三個函式**（`engine_share`、`engine_new_shared`、`shared_free`，§5.4）：`share` 回 1（NULL）或 3（引擎沒有載入 n-gram 模型，沒有東西可共用）；`new_shared` 的碼同 `new_packs`（1：`shared` 或 `out` 為 NULL、遮罩非 0 而 `packs_dir` 為 NULL；2：排列或遮罩超出範圍、`packs_dir` 不是 UTF-8；3：讀不了或解析不了某個檔；4：內部錯誤）。非 0 時 `*out` 一律是 NULL。
- **雙拼方案驗證與切換的三個函式**（`shanjie_shuangpin_validate`、`shanjie_engine_set_shuangpin_scheme`、`shanjie_engine_set_shuangpin_custom`）：
  - `shanjie_shuangpin_validate(const uint8_t *data, size_t len)`：無狀態自動偵測並驗證四種雙拼方案格式（vChewing Dualpin Config JSON、善解自有 JSON `shanjie.shuangpin.v1`、Fcitx5 `libime` INI、Rime `double_pinyin_*.schema.yaml` 受限子集＋Thompson NFA／PikeVM），無需引擎 handle、可於任何執行緒呼叫。`data == NULL` 先回 1；`len == 0`、`len > 65536`（早於 `slice::from_raw_parts` 檢查）或違反任一語法／衛生／不變量回 2；合法回 0；捕獲內部 panic 回 4（無引擎可重設）。
  - `shanjie_engine_set_shuangpin_scheme(engine, scheme_id, out)`：切換內建雙拼方案（`0` 微軟雙拼預設、`1` 國標雙拼 GB/T 34947-2017）。先 `clear_out(out)` 再檢 NULL（回 1）；`scheme_id > 1` 回 2 且原方案與組字不變、`*out = NULL`；成功時呼叫 `setting_changed()`＋`clear_all()`（清空組字、`flypy_cache` 並作廢 pending `RerankJob`／`PredJob`）、原子換上 `Arc<ShuangpinScheme>` 並回傳清空快照（只有目前為雙拼排列 `layout = 2` 或已有首鍵表時才立即重建 per-engine `FirstKeyBodies`（含 `';'` 第 27 鍵）；新建 `layout = 0` 等非雙拼引擎一樣回 0，並延後至首次雙拼查詢才建立首鍵表）；回 4 時必呼叫 `discard(engine)`。
  - `shanjie_engine_set_shuangpin_custom(engine, data, len, out)`：先 `clear_out(out)` 再檢 NULL（回 1）與 `len == 0 || len > 65536`（早於 `slice::from_raw_parts` 回 2）；驗證通過後同上原子切換、清空狀態與依同條件立即或延後重建 `FirstKeyBodies`；驗證失敗回 2 且原方案與組字不變、`*out = NULL`；回 4 時必呼叫 `discard(engine)`。核心絕不接受檔案路徑，也不保留任何外部中繼／標題字串（R2）。
- **保留照打寫法的英文字**（`shanjie_engine_set_english_keep_lower(engine, utf8_words, len, out)`，`docs/spec/english-mixed.md` §4.9）：取代整份清單。檢查順序固定：`clear_out(out)` → `engine` 或 `out` 為 NULL 回 1 → `len == 0` 是空清單，不看 `utf8_words`（NULL 或任何值都可以）→ `utf8_words` 為 NULL 回 1 → `len > 16384` 回 2（早於 `slice::from_raw_parts`）→ 內容不是清單回 2。回 2 時原本的清單與組字不變。核心不留著傳進來的位元組；清單的字不進任何輸出、訊息與 `ShanjieShared`，換掉與釋放時先清零（`docs/spec/privacy.md` §6.3），呼叫端也要清掉自己的那一份。
- **原地換排列**（`shanjie_engine_set_layout(engine, layout, out)`）：排列的值同 `new`。先 `clear_out(out)` 再檢 NULL（回 1）；`layout > 3` 回 2，狀態不變、`*out = NULL`。
  - 和現在的排列相同：回 0，什麼都不變（組字與前文也留著，等著的預測列工作照樣能跑小模型），`*out` 是現在的快照。
  - 不同：回 0，組字**丟棄**而不送出（要送出就先 `reset`），候選窗與預測列關掉，前文與會意模型替預測列留的字首清空（`docs/spec/privacy.md` §5.2），已經取走的重排與預測工作作廢（之後 `apply` 回 5），`*out` 是空的快照（`handled` 1、`commit` 空）。設定（含雙拼方案、英數與全形狀態）、模型、詞包、選字記憶、學習開關與自訂詞都留著，殼只要重送前文。之後的輸出和「用新排列建立、載入相同模型、送相同設定、開同樣的選字記憶檔與自訂詞檔」的引擎逐鍵相同（§9）。例外有兩個：還沒寫進檔案的自訂詞刪除（`docs/spec/user-words.md` §3.2），換排列的引擎照舊停用那個詞，重建的引擎會再讀到它；跌破修剪下限的選字記憶，重建的引擎載入時就刪掉，換排列的引擎留到下一次完整重寫，所以淡掉的新詞還會列在候選窗裡（`docs/spec/learning.md` §5.6）。
  - 不讀檔，也不等新排列的查詢表（§5.2）。
  - 回 4 時照其他設定函式 `discard(engine)`，但這時是哪一種排列不保證：殼要重建引擎。
- **回傳快照的設定函式**：碼 1、2、4（`set_profile` 另可回 3，表惰性載入目標設定連文表失敗，此時 `*out` 為 NULL、原設定與組字保留且不重設引擎），成功回 0 與快照（`handled` 1、`commit` 空，除非這次設定結束了一個英文段而讓組字區到達第 128 個單位，那時 `commit` 是送出的整串）。
- **自訂詞的函式**（`user_words_open`、`user_words_list`、`user_word_add`、`user_word_remove`、`user_words_discard`、`user_words_clear`、`user_words_import`，`docs/spec/user-words.md`）：只有碼（`user_words_import` 另回傳 `*out` 計數與純數值錯誤），沒有快照，也不改目前的畫面；改變在下一個鍵才看得到。
  - `shanjie_engine_user_words_import(engine, data, len, format, col_order, dry_run, out)`：先執行 `clear_out(out)`、NULL 檢查（1）、長度 `1..=1 MiB` 與列舉範圍檢查（2）、單一 BOM 去除與 UTF-8／無內嵌 `\0` 檢查（2），通過後才執行隱私閘門（`(!composition_empty() && (!learning || paused)) || !learning_read` 時對 `dry_run = 0/1` 皆回 5）。`dry_run = 1` 僅讀記憶體中 `UserWords`（零磁碟 I/O；`state != 1` 時回 7；永不回 6，以 `over_cap` 預覽）。`dry_run = 0` 經 `UserStore::change` 原子寫入；超過 `MAX_WORDS`、`MAX_BYTES` 或 `kept_lines()` 變動時回 6（全有或全無）；`valid_new == 0` 時不寫檔且 `applied = 0`；錯誤僅含 `(line_no, reason_code)` 最多 64 筆；回 4 不重設引擎。釋放用 `shanjie_user_words_import_free(NULL)`（no-op）。
- **同音候選排名檢視**（`shanjie_engine_inspect_reading(engine, query, query_len, left_ctx, left_len, out)`，`const ShanjieEngine*` 唯讀）：先檢查指標（1）、長度（`query` `1..=128 B`、`left_ctx` `0..=64 B`）、UTF-8 與無內嵌 `\0`（2），未載入語言模型回 3。漢字查詢以 O(1) `Lexicon::by_word` 取主勝出讀音（多音字的次要詞庫讀音改以注音直接查詢），並在 `learning_read == true` 時補上 `UserWords`（不含 `suspended`）與 `Learner`（不含 `EN_PREFIX` 與 `< PRUNE_FLOOR`）讀音，上限 16 組、每組 512 筆。`learning_read == false` 時對 `UserWords` 與 `Learner` 全面短路。只回傳 `SHANJIE_CTX_*` 列舉（`0..=4`），絕不回傳原始 `Record::context`；字串打包於單一扁平緩衝區，由 `shanjie_inspect_free` 清零釋放（`NULL` 為 no-op）；回 4 不重設引擎。
  - 先檢查指標（1）與 UTF-8（2），再做事。`user_word_add` 的順序固定：現在能不能學（5）→ 檔案能不能用（7）→ 內容合不合格（2）→ 已經有了（0，檔案不動）→ 滿了（6）→ 寫檔（3）。5 在最前面，所以答案不會透露清單裡有什麼。
  - `user_words_list` 的詞只讀記憶體，磁碟只查 `userwords.tsv.corrupt` 在不在；任何狀態都回 0；`limit` 是 1–256，其他值回 2；`offset` 超過結尾時回 0 個。同一個 `version` 的幾頁屬於同一份清單。
  - 開檔時資料夾不能用的，`user_word_add`、`user_word_remove`、`user_words_discard`、`user_words_clear` 每次都先再開一次，按鍵與 `user_words_list` 不會（`docs/spec/user-words.md` §2.3）。只想重試時用 `version` 0、`what` 1 呼叫 `user_words_discard`：8 是可以用了，7 是還不能。
  - 結構 `ShanjieUserWords` 的 `state`：0 沒開檔、1 可以加詞、2 不能用；`reason`（`state` 是 2 時，否則 0）：1 連結或不是一般檔、2 擁有者不符、3 較新版本寫的、4 檔案壞了而且上一個壞檔還留著、5 讀寫失敗、6 使用中壞掉（`total` 仍是記憶體裡的詞數，還在用），或開檔時是壞的而且還一直在變。
- **不回輸出的函式**（`set_punctuation`、`set_left_context`、`set_learning`、`set_learning_read`、`learning_*`、`rerank_levels`、`set_rerank_threads`、`rerank_threads`、`trim_memory`）：只有碼，沒有快照。`set_left_context` 收到不是 UTF-8 的字串回 2 並清掉前文；NULL 或空字串表示沒有前文。核心拿前文做三件事：結尾 ≤ 2 個漢字當 n-gram 的歷史詞與學習的鍵；最後 64 個字元裡兩個都是漢字的相鄰字元對集合給解碼的前文重現項（`docs/spec/decoder.md` §4.6，不保存原文）；會意模型宣告的前文長度，或結尾的英文詞，給重排與英文表。這些都不經 C ABI 回傳。`shanjie_engine_trim_memory(engine)` 在系統記憶體吃緊或閒置逾時釋放可重建快取與推論暫存（釋放會意 `Scratch`／`pred_scratch` 與 `WeightScratchSlot` 權重串流緩衝、釋放惰性快取（英文補全的索引、沒在用的排列的索引），並於組字區為空時清空行程內 `BlockCache`、釋放解碼快取、對空緩衝區 `shrink_to_fit`；組字開著時，三種排列都留著兩樣東西：這段組字的解碼快取，組字結束時丟，否則下一個收尾鍵要整段重新解碼，組字越長越久；以及行程內 `BlockCache`（上限 8 MiB，內容是隨附詞庫與模型檔的區塊），到組字結束後的下一次呼叫才清空，否則那一鍵要重新讀檔。注音組字前面各段算過的語意分數（`docs/spec/semantic-rerank.md` §6.3）不論組字開著與否都清，下一次重排重算；數字列的表（`DigitCache`：合法尾巴、詞表、總和、數字後的列要的詞序與位置）與英文後接詞表的詞（`EnWords`，有 `english-next.tsv` 時）留著，因為重建要走完整份預測索引，會落在回收後的第一個鍵上，換模型或換詞包時才重建），絕不更動組字中內容、前文、候選窗、預測列或選字記憶；取走而還沒套用的重排與預測列工作照樣能跑、能套用，只有一處不同：呼叫之前規劃、小模型還沒開始算最後一個起點的預測列工作不再跑小模型（§4.3）；`engine` 為 NULL 回 1、成功回 0、攔下 panic 回 4 且不重設引擎。

### 4.3 碼 4 之後

- 解碼、載入、設定、重排工作與按鍵這一類呼叫回 4 時，引擎自動 `reset`（丟棄模式）：組字區、固定詞與前文清空，語言模型、設定與 ASCII 狀態保留，之後的輸出和新建、載入相同模型、使用相同設定的引擎相同。`set_profile` 回 4 時新的設定保留，只丟棄組字（設定是殼的意圖，組字才可能只改一半）。`set_layout` 回 4 也丟棄組字，但之後是哪一種排列不保證，要重建引擎（§4.2）。
- 不重設的例外：`shanjie_rerank_run`、`shanjie_pred_run`（沒有引擎）；沒有改任何狀態的函式（`share`、`full_width`、`unfinished_span`、`rerank_levels`、`rerank_threads`、`learning_status`、`pred_pending`、`pred_catch_ups`、`shanjie_engine_inspect_reading`）；不改解碼與輸出的 `set_rerank_threads`（它的 4 是常駐池的執行緒開不起來，引擎維持 1）；`shanjie_engine_trim_memory`（只釋放可重建快取與推論暫存，絕不清除組字或呼叫 `discard`；呼叫之前規劃的預測列工作，若小模型還沒開始算它的最後一個起點，就不再跑，那一列維持沒有模型時的順序，項目不變，`docs/spec/prediction.md` §3.3 第 8 步；已經在算最後一個起點或算完的，照模型的順序套用，算的時候留下的前綴在歸還時就忘掉）；`set_punctuation`、`set_left_context`、`set_learning`、`set_learning_read`、`learning_open`、`learning_clear` 與全部自訂詞的函式（含 `shanjie_engine_user_words_import`，沒有組字狀態在半路上）。其中 `set_left_context`、`learning_open`、`learning_clear` 會先補算欠著的預測列（`docs/spec/prediction.md` §12.4），補算讀檔失敗就回 4：這一次沒有做事（前文、學習記憶與檔案都是舊的），組字不變，欠著的那一列已經放棄，所以再呼叫一次就會做（`a_failed_catch_up_keeps_the_composition_and_the_call_can_be_repeated`）。
- panic 一律變成碼 4，不會穿過 C 邊界。

## 5. 所有權與執行緒

### 5.1 輸出

- 非 NULL 的 `ShanjieOutput*` 由呼叫端用 `shanjie_output_free` 釋放，恰好一次。輸出自己擁有字串與候選陣列的副本，有效期到釋放為止，不受之後的 `key`、`reset`、`set_*`、`load_lm`、`engine_free` 影響。
- `shanjie_engine_free(NULL)`、`shanjie_output_free(NULL)`、`shanjie_rerank_free(NULL)`、`shanjie_pred_free(NULL)`、`shanjie_shared_free(NULL)`、`shanjie_user_words_free(NULL)`、`shanjie_user_words_import_free(NULL)`、`shanjie_inspect_free(NULL)` 什麼都不做。重複釋放、或釋放不是核心配置的指標，是未定義行為。
- `shanjie_engine_user_words_list` 給的 `ShanjieUserWords*` 同樣由呼叫端用 `shanjie_user_words_free` 釋放，恰好一次；它是副本，釋放時先把字串清零。
- 殼收到輸出後，在同一個呼叫裡複製成 Swift `String` 並立刻釋放，不保留輸出指標。

### 5.2 引擎

- 引擎 handle 不是 thread-safe：同一時間只能有一條執行緒在用它（殼裡是 IMK 主執行緒）。
- 建立（`shanjie_engine_new*`、`shanjie_engine_new_shared`）與 `load_*` 可以在另一條執行緒做完，再把整個 handle 交給之後使用它的執行緒；交接之後原本的執行緒不再碰它。
- `shanjie_engine_free` 可以在任何一條執行緒呼叫，只要沒有別的呼叫同時在用這個 handle；之後不得再用這個 handle。
- 核心自己會開執行緒的地方有兩個：重排的常駐池（§5.3），和 `set_layout` 的查詢表。雙拼（無調讀音表 `TonelessIndex`）與漢語拼音（模式索引 `PatternIndex`）各有一張由詞庫算出的表，只在用那種排列時留在記憶體裡：
  - 用那種排列建立的引擎在 `load_lm`／`new_shared` 裡當場建表。
  - `set_layout` 換到那種排列時開一條執行緒（`shanjie-layout-table`）去建，呼叫立刻返回；離開那種排列時表與解碼快取一起釋放。
  - 表放在只會填一次的格子裡，執行緒和按鍵用同一個格子：建好了直接用，正在建的話那一鍵等它做完，沒有人建就由那一鍵當場建。所以按鍵不會讀到別種排列的表，也不會讀到一半的表；差別只在換完立刻打的第一鍵要等多久。
  - 一個引擎同時最多一條這種執行緒：前一條還沒做完又換排列時不再開，表由第一鍵建。執行緒開不出來也是這樣，不算錯誤。
  - 執行緒只持有詞庫與格子的參照，不碰引擎 handle：它在跑的時候，引擎可以照常使用、再換排列或釋放。它不 join；沒有人要的表做完就釋放。詞庫是二進位檔（`lexicon-core.sjlx`）時，這份參照也讓檔案開著，直到表做完為止，可能在 `shanjie_engine_free` 返回之後。
- 不帶引擎的呼叫可以在任何執行緒：`shanjie_rerank_run`、`shanjie_rerank_free`（§5.3）、`shanjie_pred_run`、`shanjie_pred_free`（§5.5）、`shanjie_engine_new_shared`、`shanjie_shared_free`（§5.4）、`shanjie_user_words_free`，以及 `shanjie_set_asset_mode`、`shanjie_asset_mode`（§5.6）。
- 依據：`Engine` 是 `Send`（`ffi.rs` 與 `core/tests/engine_share.rs` 的編譯期斷言）；`core/tests/engine_share.rs` 與 `ffi.rs` 的 `share_and_new_shared_through_the_c_abi` 都在另一條執行緒建引擎、交回原本的執行緒打字。

### 5.3 重排工作

- `rerank_take` 交出上一次改變留下的工作（只交一次；沒有工作時回 0 且 `*job` 為 NULL）。交出的每個工作由殼恰好 `rerank_free` 一次。
- 工作只放擁有的資料（字串、分數、範圍、世代號、設定、模型），不借用引擎，所以引擎釋放之後工作仍可 `run` 或 `free`。
- `rerank_run` 可在任何執行緒呼叫，不能取消；之後的改變只會讓結果作廢。每次 `run` 開頭先清掉前一次的結果，所以 `run` 回 4 時不留任何結果（連之前那次 run 的也沒有）。
- `rerank_apply` 在引擎的執行緒、`run` 回傳之後呼叫；不釋放工作；同一個工作再 apply 一律回 5。
- 未定義行為：同一個工作 `free` 兩次、`free` 之後再 `run` 或 `apply`、`free` 不是 `rerank_take` 交出的指標、同一個工作同時在兩個執行緒使用（`run` 進行中同時 `apply` 或 `free`）。
- 過期：只有會重新解碼的改變讓結果作廢（完成音節、刪除、選字、預測列選字、標點、⌘⌫ 遺忘、改變解碼的設定、換模型、選字記憶的開檔與清除、切換 `set_learning_read`）；不重新解碼的鍵（游標移動、未完成的注音符號、進入預測列、直通鍵）、`set_learning` 與未改變值的 `set_learning_read` 不讓結果作廢。送出時還沒套用的工作作廢。細節見 `docs/spec/semantic-rerank.md`。
- 工作與結果內含候選文字：不寫進任何紀錄（含指標），`load_tinylm` 的路徑也不寫。
- 重排的執行緒數（`docs/spec/semantic-rerank.md` §2.4，LINUX-MT-2）：`set_rerank_threads(e, n)` 只收 1（建立時的預設）與 4，其他值回 2、狀態不變，`e` 為 NULL 回 1。4 表示這個引擎之後交出的工作，在可攜路徑上把會意的不轉置 int8 乘法分列給程序裡唯一一個常駐池（3 條工作執行緒加上跑 `rerank_run` 的那一條）算，結果和 1 逐位元相同；設成 4 的當下就建池，開不出執行緒時回 4、引擎維持 1（之後也不再試）。已經交出的工作維持它被建立時的值。`rerank_threads(e, &n)` 讀回現在生效的值（1 或 4），`e` 或 `n` 為 NULL 回 1。兩者都不改解碼與輸出，回 4 也不重設引擎。只有要它的殼才呼叫（Linux 的殼，4 個以上的 CPU，`docs/spec/linux.md` §2）；Apple 平台的乘法走 Accelerate，池子建了也閒著。池子的執行緒不 join；池子建立之後 `fork` 出來的子程序沒有它們，在那裡算會永遠等。

### 5.4 共用部分的 handle

- 用途：切換詞包時建新引擎不再重讀模型檔，也不再重建常開的詞庫。`shanjie_engine_share` 在引擎自己的執行緒取出可共用的部分（只複製參照，不讀檔，微秒級）；`shanjie_engine_new_shared` 在任何執行緒用它建新引擎；`shanjie_shared_free` 釋放。做法和重排工作相同：取出在引擎的執行緒、使用在任何執行緒、handle 不借用引擎。
- 內容（`engine::Shared`）：n-gram 模型（內含的通語 `.sjlm`、選用索引 `.sjli`、辨類 `classes.sjc`、承接 `kn.sjkn` 與兩張連文表 `trigram*.sjt3` 皆為 `BlockFile`，記憶體優先時共用 O(1) 個已開 fd 並經行程內 4 KiB `BlockCache` 隨需讀取，速度優先時是驗證用的那份映射常駐，§5.6）、會意的小模型（記憶體優先時其 `tinylm.sjtl` 經載入期 `TempMapped` 驗證後解除映射並轉為 `BlockFile` 直接定位讀取，繞過 `BlockCache`，不留持久 mmap VMA；速度優先時是驗證用的那份映射常駐，§5.6）、常談的表（其 `.sjlm` 為 `BlockFile`，讀法同 n-gram 模型）、數字表、英文後接詞表（後四樣來源引擎有載入才有），讀音表，已經檢查過的 `load-derived.sjld` 內容（有這個檔才有，載入時整份讀進記憶體，`docs/spec/load-derived-binary.md`），常開的詞庫（主詞庫：基底、疊加層、變調層、名單層，不含詞包列與重排保護詞；預編譯檔 `lexicon-core.sjlx` 記憶體優先時經載入期 `TempMapped` 驗證後解除映射並改為 `BlockFile`＋`BlockCache` 隨需讀取，不留持久映射，速度優先時是驗證用的那份映射常駐，§5.6）、它封頂後的結果（連同預測索引 `predidx-core.sjpi` 之 `BlockFile`（讀法同 n-gram 模型）與數字合法表的主詞庫部分，建好之後才有），以及資料目錄的路徑。模型權重與各表皆建好後不變，來源引擎釋放之後仍可使用；`ShanjieShared` 的 `Send + Sync` 來自欄位的型別，未對 `ShanjieShared` 新增 `unsafe impl`：其底層包含 `core/src/mmap.rs` 的僅限 Unix（`#[cfg(unix)]`）獨佔匿名映射切片 `mmap::AnonBuf<T>`（以 `MAP_PRIVATE | MAP_ANON` 配置、卸載時 `munmap`，所有權語意等同 `Box<[T]>`，用於 `TinyLm::Scratch`、`TinyLm::WeightScratchSlot`、`BlockCache` 分片緩衝與 `PagedF64`／`PagedU32`；非 Unix／Windows 平台使用純安全自有型別 `Box<[T]>`／`Vec<T>`）；記憶體優先時全部隨附二進位資產皆以安全 `Arc<File>` 共享 O(1) 個 fd 的 `BlockFile`（無任何持久 `mmap::Mapped` 檔映射 VMA；速度優先時 §5.6 那十個大型隨附檔都是 `mmap::Mapped`（其中八個包在 `BlockFile` 裡），其 `Send + Sync` 是 `mmap.rs` 既有的 `unsafe impl`，§5.6）；會意在全平台持有跨呼叫重用的推論工作記憶體 `Mutex<Option<Scratch>>`（`scratch` 與 `pred_scratch`）及僅存靜態權重切片的 `WeightScratchSlot`（皆不實作 `Debug`，並由 `shanjie_engine_trim_memory` 非阻塞回收；共用的預測索引裡各詞集的核心詞表不在回收之列，詳見 `docs/spec/semantic-rerank.md` §2.4 與 `docs/spec/privacy.md` §5.2），`Send + Sync` 皆來自欄位型別。這些模型與索引檔在 handle 與用它建的引擎活著的期間不可原地改寫或截斷（`docs/spec/models.md` §2.2）。
- 讀音表只在來源引擎與新引擎的詞包都不會改到它時沿用：沒有單音節讀音的列，詞包的詞裡也沒有主詞庫已有的單字（`docs/spec/decoder.md` §5；鍵是音節編號，詞包的音節編號接在基底之後）；否則照 `load_lm` 從詞庫與檔案重建。出貨的詞包兩種列都沒有（`core/tests/engine_share.rs` 斷言）。
- `new_shared` 的結果等同 `new_packs`（資料目錄是來源引擎的）之後接 `load_lm`、`load_tinylm`、`load_colloquial`，輸出逐鍵相同（`core/tests/engine_share.rs`）。它建的只有詞包那一層（`docs/spec/lexicon-and-packs.md` §1.5）：詞包層、層的封頂、預測索引與數字合法表的層部分、數字後接詞裡被層改掉的詞；常談的 k 直接讀引擎自己帶層的詞庫；中英混合詞表、降權表與重排保護詞對疊好的詞庫重做。例外是單音節詞條先算好的讀音項與模型編號（`docs/spec/decoder.md` §5）：這張表涵蓋主詞庫與詞包層，每次整張重建，不在共用部分裡。
  - 讀的檔：啟用的詞包檔（以 64 KiB `BufReader` 逐行串流讀入 `LayerBuilder`，不將各詞包檔整檔讀進暫時文字；層記著封頂與常談 k 要的資料，不留詞包文字）、`demote.tsv`、`variant-order.tsv`、`rerank-protect.tsv`、`mixed-words.tsv`、`word-boost.tsv`（選用，`docs/spec/decoder.md` §4.8：每次都重讀；位元組和來源引擎讀到的相同時沿用它檢查過的表，不同時重新檢查格式並逐行讀 `bopomola-data.txt`、`overlay-add.tsv`、`names-add.tsv` 重新檢查（來源引擎有 `load-derived.sjld` 而且它記著這份位元組時不讀這三個檔；詞包加分表同此，`docs/spec/load-derived-binary.md`）；檔案不見就沒有這一項，有一列不成立回 3）、遮罩內而且詞包檔在的每個詞包的加分表 `<詞包>-boost.tsv`（選用，同一節：每次呼叫都依這次的遮罩重讀，逐行讀 `bopomola-data.txt` 與 `overlay-add.tsv` 檢查（例外同上），和 `word-boost.tsv` 的表合成一張；遮罩外的詞包與缺了 `-add.tsv` 的詞包不讀；缺檔就沒有這一張，有一列不成立、層不是 `base` 或和另一張表重複回 3；共用部分只存 `word-boost.tsv` 的表，所以來源引擎開著醫學、新引擎沒開時，新引擎沒有醫學的加分列）、遮罩內而且詞包檔在的每個詞包的保護表 `<詞包>-protect.tsv`（選用，`docs/spec/lexicon-and-packs.md` §2.12：缺檔就是這個詞包不保護任何詞，有一列不成立回 3）與 `std-exempt.tsv`（讀音表沿用時也讀一次並解析）。
  - 不讀的檔：模型與表（上面列的），以及常開詞庫與封頂用的四個檔 `bopomola-data.txt`、`overlay-add.tsv`、`sandhi-add.tsv`、`names-add.tsv`。所以取出共用部分之後這四個檔壞掉或不見，`new_shared` 不會發現（例外：`word-boost.tsv` 換了位元組時的檢查會讀其中的 `bopomola-data.txt`、`overlay-add.tsv`、`names-add.tsv`；詞包加分表每次呼叫都讀 `bopomola-data.txt` 與 `overlay-add.tsv` 檢查，除非來源引擎的 `load-derived.sjld` 記著它；見上一條）（從檔案建的 `new_packs`，與 `load_lm` 重新封頂時，照舊逐行讀 `overlay-add.tsv`、`names-add.tsv`）。
  - 例外：讀音表不能沿用而要重建時（上一條），重建照 `load_lm` 的做法：新引擎的詞包不會改到這張表、來源引擎又有 `load-derived.sjld` 而且 `std-exempt.tsv` 沒換過時，用那個檔的表；否則逐行讀 `bopomola-data.txt`，讀不了回 3。出貨的詞包不會走到這裡。
  - 詞包檔不得有 `colloq` 列（第三聲常談列）：層的建構遇到就失敗，回 3（`docs/spec/lexicon-and-packs.md` §1.5）。
- 全有或全無：每一步都成功才回 0；任何一步失敗回非 0、`*out` 是 NULL，已建好的部分全部丟掉，不會交出「有詞庫、沒有模型」的引擎。這一點和從檔案建不同（那條路的 `load_lm`、`load_tinylm`、`load_colloquial` 各自失敗時引擎仍留著）。所以回 0 時，handle 裡有的每一樣在新引擎上都算載入成功。
- 新引擎的狀態和 `new_packs` ＋ 三個 `load_*` 都成功之後相同：設定都是核心預設值，選字記憶沒有開檔；殼照現在把每一個設定重送一遍。輸出（解碼、候選、預測）和同一個遮罩從檔案建的引擎逐鍵相同（`core/tests/engine_share.rs`）。
- 所有權：`share` 交出的每個 handle 由呼叫端恰好 `shanjie_shared_free` 一次。同一個 handle 可以給好幾次 `new_shared` 用，一次一個呼叫。`shared_free` 只能在用它的每一個 `new_shared` 都返回之後呼叫。
- 未定義行為（不做執行期檢查，和 §5.3 同一種寫法）：`new_shared` 還在進行時釋放它用的 handle、同一個 handle 釋放兩次、釋放之後再拿去 `new_shared`、釋放不是 `shanjie_engine_share` 交出的指標。
- 除了會意模型的推論緩衝區，裡面沒有使用者原文、前文、組字、選字記憶或候選文字；只有模型、表與資料目錄的路徑。`Arc<TinyLm>` 持有兩份可重用的推論緩衝區 `scratch` 與 `pred_scratch`，除了 `f32` 中間值，還跨鍵留著前文與候選的 token ID（`pred_scratch` 的前綴快取；非 Apple 平台 `scratch` 的字首樹），照原文等級對待，清除時機與殘留見 `docs/spec/privacy.md` §5.2；`weight_scratch` 只存靜態模型權重。路徑不寫進任何紀錄。
- Rust API 同名：`Engine::share()`、`Engine::new_shared()`。評測 CLI 與重播不用它們。

### 5.5 預測列工作

預測列的背景算法（`docs/spec/prediction.md` §12）。所有權、執行緒與碼照 §5.3 的重排工作；差別只在下面幾條。

- 函式：`shanjie_engine_set_pred_async(engine, on)`（碼 0／1／2，沒有快照；`on` 只能是 0 或 1，預設 0）、`shanjie_engine_set_pred_model(engine, on)`（同上的碼與值，預設 0；1 時交給工作的列可由小模型排序，`docs/spec/prediction.md` §3.3 第 8 步）、`shanjie_engine_pred_take(engine, **job)`、`shanjie_pred_run(job)`、`shanjie_engine_pred_apply(engine, job, **out)`、`shanjie_pred_free(job)`、`shanjie_engine_pred_pending(engine, *pending)`、`shanjie_engine_pred_catch_ups(engine, *count)`。型別 `ShanjiePredJob` 對 C 不透明。
- `set_pred_async` 關著（預設）時，這一組函式都用不到，`key`、`pick`、`rerank_apply` 的輸出和之前逐位元組相同。打開時，這三個呼叫不在呼叫裡算預測列，輸出的預測列是空的（`candidate_count` 0）；輸出結構沒有加欄位。
- `pred_take` 交出上一次規劃留下的工作，只交一次；沒有工作時（沒規劃過、這一列不需要查詢、已經取走、或之後列被清空、補算或重新規劃）回 0 且 `*job` 為 NULL。
- 工作只放擁有的資料與 `Arc`（查詢說明、模型狀態、數字與英文的表與快取；開了 `set_pred_model` 的計畫另含各起點的前文 `before`、學習權重複本 `weights` 與小模型的 `Arc`），不借用引擎，所以引擎釋放之後仍可 `run` 或 `free`。`run` 不碰引擎，可在任何執行緒、不能取消；每次 `run` 開頭先清掉前一次的結果，回 4 時不留結果。
- `pred_apply` 在引擎的執行緒、`run` 回傳之後呼叫，不釋放工作。回 0 時附快照（`handled` 1、`commit` 空，含這一列）。回 5（`*out` 為 NULL、什麼都不改）：沒有結果、這份工作已經不是「還欠著」的那一份（它讀的東西變了、列已被按鍵或設定同步補算、列被清空或重新規劃）、同一個工作已經套用過。回 5 時殼什麼都不畫：畫面由讓它過期的那個呼叫的輸出決定。
- `pred_pending`：`*pending` 為 1 表示預測列還欠著（規劃過，之後沒被套用、補算或清空），否則 0。殼在一個呼叫沒取到新工作時用它分辨「等的那一列還會來」和「不會有列」。
- `pred_catch_ups`：`*count` 是引擎建立以來，按鍵、`pick` 或設定自己補算還欠著的列的次數（診斷用，殼的計時紀錄讀它）。
- 補算（`docs/spec/prediction.md` §12.4）：過了「進入列的按鍵」之後的每一個鍵、窗關著的 `pick`，以及改了列讀的東西卻保留列的設定，遇到還欠著的列時先用呼叫前的狀態同步算完，這份工作之後套用回 5。直通鍵與被核心吃掉的鍵（規則 1o）不補算，列仍欠著。清空列的呼叫（`set_prediction`、`set_profile`、提交…）直接結束欠著。
- 工作與結果內含打出來的文字：不寫進任何紀錄（含指標）。

### 5.6 載入模式

- 用途：選十二份大型隨附檔的讀法：`lexicon-core.sjlx`（主詞庫）、`english-auto.sjea`（英文自動表，若存在）、`tinylm.sjtl`（會意），以及經 `BlockFile` 讀的九份 `bigram.sjlm`、`bigram.sjli`、`classes.sjc`、`kn.sjkn`、`trigram.sjt3`、`trigram-chat.sjt3`、`colloquial.sjlm`、`predidx-core.sjpi`、`packs-default.sjpk`（只有預設詞包的引擎）。記憶體優先（`SHANJIE_ASSET_MEMORY_FIRST`，0）隨需讀進小的可重用緩衝區（主詞庫、英文自動表與那九份經行程內 4 KiB `BlockCache`），不留持久映射；速度優先（`SHANJIE_ASSET_SPEED_FIRST`，1）每份只開一次，在整份唯讀映射上做和記憶體優先相同的檢查，封存後在引擎存活期間常駐，讀取直接從映射取，不經 `BlockCache`（`BlockFile` 的映射底層：讀取 API、越界檢查與錯誤訊息和檔案底層相同）。五個載入入口都照引擎的模式：`new*`（`english-auto.sjea`）、`load_lm`（模型、索引、辨類、承接、當下設定檔的連文表）、`load_lm` 裡的 `predidx-core.sjpi`、`packs-default.sjpk`（詞庫部分在 `new*`，模型部分在 `load_lm`）、`load_colloquial`，以及另一個設定檔的連文表：它在切換設定檔時才開（`Lm::ensure_tri`），照載入模型時存下的同一個模式。出貨模型在兩種模式的分數逐位元組相同；Apple 上會切成欄塊、而且各塊和整個矩陣的乘積不同的形狀（例如 M1 上的 `d = 768` 合成模型），以及 `PurgeableSlab` 的 Mach 呼叫失敗、那一次乘法改走可攜核心時，兩種模式的分數可以差在最後幾位（`docs/spec/semantic-rerank.md` §2.4）。其他隨附檔（`english.tsv` 文字後備、數字表的文字來源、詞包等）在兩種模式都照 §5.4 列的讀法。選字結果在兩種模式逐位元組相同（`shanjie-replay` 與評測 CLI 的 `--pred-row-dump` 都接受 `--asset-mode memory|speed`，供逐位元組比對）。
- 函式：`shanjie_set_asset_mode(mode)`（任何執行緒；0 成功，`mode` 不是 0 或 1 回 2、值不變；iOS 上傳 1 也回 2，鍵盤延伸固定記憶體優先）、`shanjie_asset_mode()`（任何執行緒；讀上面那個值）、`shanjie_engine_asset_mode(engine)`（引擎建立時取得的模式，`engine` 為 NULL 回 0；執行緒規則同其他引擎呼叫，§5.2）。三個函式都在和其他入口相同的 panic 攔截裡。
- 程序層級的值每個程序開始時是 0（記憶體優先），和殼的產品預設分開：殼要用別的預設就在建第一個引擎前自己設。產品預設也是記憶體優先：macOS、Windows 的設定沒有值時用 0；Linux 沒有開關，一律 0（設定檔裡留下的 `AssetMode` 也讀成 0，`docs/spec/linux.md` §4.1）；iOS 鍵盤延伸固定記憶體優先、不給開關。
- 模式屬於引擎：`shanjie_engine_new`、`shanjie_engine_new_packs` 在建立的那一刻讀一次程序層級的值、存到引擎，之後這個引擎的 `load_*` 都用它；之後改程序層級的值不影響已經存在的引擎。`shanjie_engine_new_shared` 沿用來源引擎的模式（`ShanjieShared` 帶著它），所以換模式一定要整個重建。`shanjie_set_asset_mode` 與建引擎讀值之間沒有共用的鎖：程序層級的值只有一份，兩條執行緒各自「設值、建引擎」時，一條建出的引擎可能拿到另一條設的值。呼叫端要嘛把「設值、建引擎」包在同一把自己的鎖裡（Windows 常駐程序就是這樣），要嘛建好之後用 `shanjie_engine_asset_mode` 讀回引擎實際的模式、不同就重建（macOS 的背景建置照這樣比對）。
- 殼的規則（三個平台的重建程式一致，看狀態、不看事件；Linux 的設定值一律是 0，所以 Linux 實際上不會換模式）：每個要決定「重建還是 `new_shared`」的地方（換詞包、換設定、組字結束時檢查擱著的工作），先比 `shanjie_engine_asset_mode(現在的引擎)` 和設定值；不同就 `shanjie_set_asset_mode(設定值)` 後走 `new_packs` 加三個 `load_*` 的完整重建，不走 `new_shared`。所以組字中改模式、接著又換詞包、最後組字結束，也會在組字結束後重建成新模式。重建完成前舊引擎照常服務；組字中不換引擎。
- Rust API：`engine::AssetMode`、`Engine::new_with_mode`、`Engine::asset_mode`；`Engine::new`、`Engine::new_with_packs` 是記憶體優先。核心測試要用哪個模式就明確傳參數；會改程序層級值的測試只放在 `core/tests/asset_mode_global.rs`（獨立的測試程序）。

## 6. 呼叫順序與預設值

### 6.1 順序約定

- `load_lm` 在啟動時載一次，此時組字區是空的；它不重算目前的顯示，下一次組字改變才用新模型解碼。成功的 `load_lm` 會丟掉小模型與依賴舊模型的快取，所以 `load_tinylm` 要在它之後呼叫。
- `load_colloquial`（常談表）與 `load_lm`、`load_tinylm` 的先後無關；它會讓進行中的重排工作作廢。
- 語意校正強度（`set_rerank_level`）在沒有小模型時也記下；`load_lm`、`load_tinylm` 保留它。殼在每次建引擎、`load_tinylm` 之後送一次存起來的強度。
- 設定函式在每次建立引擎之後都要呼叫一遍（重建的引擎一律從核心預設值開始）；`set_left_context` 在可能開始組字的鍵之前呼叫（沒有修飾鍵或只有 Shift 的字元鍵而且不在組字中；不是每個鍵），核心在送出、重設、會重設引擎的碼 4（§4.3）、規則 22 直通之後自己清掉前文，任何回傳輸出的呼叫結束時組字區是空的也清（Backspace 刪到空、只有未完成符號時按 Esc；上一個鍵之後才設的前文、空組字區上開著候選窗時除外）；沒有先呼叫就在空組字區開始組字時（例如 Ctrl+\），核心在這個鍵進來時再清一次，舊前文不會用在新的組字上；`set_learning` 由殼在每個按鍵之前取樣隱私閘門後呼叫。
- 換排列用 `set_layout`（§4.2），不必建另一個引擎；也可以照舊用新的排列另建一個，兩種做法之後的輸出相同。換詞包（建立時的參數）要建另一個引擎：詞包的詞在建立時疊在常開的詞庫上（`docs/spec/lexicon-and-packs.md` §1.5），開關在引擎生命期內固定。換詞包時可以先在引擎的執行緒 `share`，在另一條執行緒 `new_shared`（§5.4），新引擎建好後再釋放舊的；`new_shared` 回 0 的引擎已經載入了模型、小模型與常談表（handle 裡有的），不必再呼叫 `load_*`，設定照樣要重送。
- `set_profile` 在載入語言模型之前設定也會被記住，載入後生效。

### 6.2 建立時的預設值

| 設定 | 預設 |
|---|---|
| profile | 0（聊天） |
| `set_demote` | 1 |
| `set_prediction` | 1 |
| `set_candidate_vertical` | 0（橫排） |
| `set_candidate_forward` | 0（空白鍵與 ↓ 列游標左邊的詞；1 是規則 `15d` 的範圍，`docs/spec/keys-and-composition.md` §6.1） |
| `set_ctrl_punct` | 0（按鍵習慣 0 的 `Ctrl` 組合鍵照規則 1 直通，`Ctrl+\` 除外；1 是規則 `1m` 的 11 鍵打全形標點，`docs/spec/keys-and-composition.md` §4.1.1；2 是任何按鍵習慣都直通，§4.1.5） |
| `set_shift_punct`、`set_backtick_key`、`set_shift_letter` | 0（跟隨按鍵習慣；其他值見 `docs/spec/keys-and-composition.md` §4.1.5） |
| `set_selection_keys` | 0（候選窗的編號鍵是 1–9；1 是再加上 `a s d f g h j k l`，`docs/spec/keys-and-composition.md` §4.1.6） |
| `set_user_word_marking` | 0（Shift 加方向鍵、Home、End 只移動游標；1 是圈選加詞，只在標準與倚天排列，`docs/spec/keys-and-composition.md` §4.1.7。呼叫本身會取消圈選） |
| `set_space_behavior` | 0（空白鍵照原有規則；1 句尾送出並加空格，2 插入空格，三種按鍵習慣都適用，`docs/spec/keys-and-composition.md` §4.1.4） |
| `set_key_scheme` | 0（現行規則；1 是微軟注音的按鍵習慣，只有 Windows 版的文字服務呼叫） |
| `set_vertical_expand` | 0（關閉；1 允許 `key_scheme` 1 的直排候選窗在 `candidate_total > 9` 時以 `Tab` / `Shift+Tab` / `→` 展開為三欄 3×9，最多 27 項） |
| `set_full_width_keys` | 1（按鍵習慣 1 有全形狀態的兩個鍵：`Shift+Space` 切換、組字中 `Caps+Shift+字母` 打小寫；0 給顯示不了這個狀態的殼，`Shift+Space` 當空白、帶 Caps Lock 的鍵直通，`docs/spec/keys-and-composition.md` §4.1.1） |
| `set_punct_layout` | 0（蘋果注音的標點鍵；1 是小麥注音、2 是新酷音、3 是拼音／雙拼，4 起回 2，`docs/spec/keys-and-composition.md` §8.1；macOS／Windows／Linux 殼依各自支援範圍呼叫） |
| `set_half_punct` | `0`（`uint32_t` 27 位元遮罩；`SHANJIE_HALF_PUNCT_DEFAULT_MASK = 0x006099FFu`、`SHANJIE_HALF_PUNCT_ALL_MASK = 0x07FFFFFFu`；未定義位元回 2 且狀態不變；回傳快照 `handled = 1`、`commit = ""`；只有 macOS 的殼呼叫，`docs/spec/keys-and-composition.md` §8.1） |
| `set_abbreviation` | 0 |
| `set_candidate_length_cap` | 0 |
| `set_english` | 0 |
| `set_english_raw_preedit` | 0（未完成音節顯示原始按鍵；不改判定） |
| `set_english_lower_first` | 0（1 是 Shift＋字母開英文段的那個字母用小寫，`docs/spec/english-mixed.md` §4.8） |
| `set_english_official_case` | 1（表裡的英文字用正式寫法；0 照打的留著，`docs/spec/english-mixed.md` §4.9） |
| `set_english_keep_lower` | 空清單（總開關是 1 時仍照打留著的字；`new_shared` 建的引擎也從空的開始） |
| `set_english_overwrite` | 1 |
| `set_english_key_order` | 1 |
| `set_english_reversal_guard` | 1 |
| `set_digit_reorder_zhuyin_first` | 0（與 `set_english_reversal_guard` 同碼；開時整串 `d = 0` 顛倒數字列音節收尾不扣 ρ；後面的鍵確定是數字、組字區也有空間時照樣復原成數字） |
| `set_english_auto` | 1（沒有 `english.tsv` 時不生效） |
| `set_fuzzy` | 0 |
| `set_tone3` | 1（三聲變調與口語變調，一個開關；`docs/spec/decoder.md` §6.6、§8.7） |
| `set_ascii` | 0 |
| `set_rerank` | 0 |
| `set_rerank_level` | 1（標準） |
| `set_pred_async` | 0（預測列在呼叫裡算；只有殼打開，`docs/spec/prediction.md` §12.2） |
| `set_pred_model` | 0（交給工作的列不用小模型排序；只有 macOS 殼在診斷偏好鍵 `predictionModel` 為真時打開，`docs/spec/prediction.md` §3.3 第 8 步） |
| `set_learning` | 0（失敗時關閉：沒有明確開就不學） |
| `set_learning_read` | 1（允許解碼、候選窗、預測列與重排讀取記憶體中的學習資料；0 遮蔽所有讀取路徑而不清除記憶體） |
| 標點候選表 | 核心內建的預設表（`set_punctuation` 成功後才換） |

殼不依賴這些預設值：它把自己持有的值每次都送出。

## 7. 隱私與錯誤處理

- 每個匯出函式包在 `guard`（`catch_unwind` 加靜音的 panic hook）裡；`ffi.rs` 有 `#[cfg(panic = "abort")] compile_error!`，把 release 設定改成 abort 時建置失敗。
- 靜音 hook 用 `std::sync::Once` 在第一次呼叫匯出函式時安裝（`|_| {}`），不在 `Engine::new` 裡裝，所以引擎單元測試仍保有 panic 訊息。hook 是行程全域的，會取代宿主行程原有的 hook；輸入法行程只有這個函式庫，所以沒有影響，呼叫匯出函式的測試都在子行程裡跑，免得影響同一個測試執行檔裡別的測試。
- 錯誤只有碼，沒有文字。錯誤訊息與 stderr 不得含任何輸入或資料內容（讀音、組字、候選）。引擎與 FFI 不用 byte 位移切 `str`（用 `char_indices` 或已知邊界）；建 `CString` 失敗走碼 4、不 `unwrap`；裝著輸入文字的型別（`ShanjieKey`、`Key`、`Output`、`Engine`、重排工作）不 `derive(Debug)`；`expect`、`assert`、`unreachable` 只用靜態字串。
- 給殼的規則（寫在標頭開頭）：輸出的內容是輸入，不得傳給 `NSLog`、`print`、`debugPrint`、`dump`、`os_log` 或任何紀錄；`fatalError`、`precondition` 的訊息不得內插輸入文字；語言模型與小模型的路徑、重排工作與它的指標也不寫進紀錄。

## 8. 資料目錄

`shanjie_engine_new`／`_new_packs` 的 `data_dir` 與 `load_lm` 的模型旁邊必須有的檔，缺一個或格式錯都回 3（細節在 `docs/spec/lexicon-and-packs.md`、`docs/spec/models.md`、`docs/spec/decoder.md`）：

- 建立時：`bopomola-data.txt`、`overlay-add.tsv`、`sandhi-add.tsv`、`names-add.tsv`、`variant-order.tsv`、`demote.tsv`、`rerank-protect.tsv`。疊加層依 `overlay-add.tsv`、`sandhi-add.tsv`、`names-add.tsv`、啟用的詞包這個固定順序接起來（前一份沒有結尾換行就補一個）。
- `load_lm`：再讀一次 `overlay-add.tsv`、`names-add.tsv`（這兩個逐行串流；資料目錄裡有 `predidx-core.sjpi` 時封頂後的分數與預測索引主詞庫部分改從該檔經暫時映射驗證後轉 `BlockFile`＋`BlockCache` 隨需讀、不重算封頂分數，但 `load_capped_core` 仍會逐行串流讀這兩個檔建立防拆詞遮罩，移走任一檔仍回 3）、`demote.tsv`、`variant-order.tsv`（建構之後被移走也是 3）、`std-exempt.tsv`（`rerank-protect.tsv` 只在建立時讀，`load_lm` 不再讀）；模型檔旁必須有 `classes.sjc`；有選用的 `kn.sjkn` 時壞了或不配對回 3；選用的連文表採惰性單設定載入（v1.4.0 起出貨統一單表 `trigram.sjt3`；書面永遠讀 `trigram.sjt3`，聊天優先讀歷史相容的 `trigram-chat.sjt3`，不存在時自動共用 `trigram.sjt3`；`load_lm` 只以暫時映射驗證當前設定那張並轉為 `BlockFile`＋`BlockCache`，壞了回 3；另一設定的表延後至首次 `set_profile` 切過去時才驗證或共用已載入的統一表，壞了 `set_profile` 回 3 且保留原狀；缺哪張只關哪個設定的那一層）；舊版 `SJLM0001` 模型旁有選用的索引檔（副檔名 `sjli`，`docs/spec/models.md` §2.4）時以暫時映射逐筆和模型比對、驗證後解除映射改以 `BlockFile`＋`BlockCache` 讀取，任何一條不成立回 3，不退回在記憶體裡建（`SJLM0002` 已內嵌索引於磁碟，不讀 `.sjli`）。函式與參數不變。
- 選用：`lexicon-core.sjlx`（主詞庫的預編譯檔，`docs/spec/lexicon-binary.md`：不存在就從上面四份文字建主詞庫；存在就於載入期以 `TempMapped` 驗證後解除映射並改以 `BlockFile`＋`BlockCache` 隨需讀取當主詞庫（記憶體優先，不留持久 `mmap` VMA；速度優先時驗證用的映射封存後常駐，§5.6），任何一條檢查不成立、檔頭記的來源檔大小和資料目錄的不同、建檔設定不同都回 3，不退回文字。四份文字照舊必須在：建立時要比它們的大小、檢查指定詞加分表時要讀，讀音表要讀 `bopomola-data.txt`（這兩件有 `load-derived.sjld` 時不必），`load_lm` 仍需讀 `overlay-add.tsv` 與 `names-add.tsv`（沒有 `predidx-core.sjpi` 時用於封頂，有 `predidx-core.sjpi` 時仍串流建立防拆詞遮罩）。使用期間（引擎，或還沒釋放、可以活得比引擎久的 `ShanjieShared`、`ShanjiePredJob`，以及帶常談項的 `ShanjieRerankJob` 仍持有 `BlockFile` 時）檔案不可原地改寫或截斷；在支援活躍檔案改名取代的平台（macOS／Linux）換檔一律整個改名換上，在 Windows 則因 `BlockFile` 以 `FILE_SHARE_READ` 持有控制代碼，須先釋放所有持有者（例如安裝程式升級前先停常駐程序，見 `docs/spec/windows-tip.md` §2.2）再換檔。函式與參數不變）、`predidx-core.sjpi`（預測索引主詞庫部分與主詞庫封頂後分數的預編譯檔，`docs/spec/prediction-index-binary.md`：不存在就照舊在 `load_lm` 時讀 `overlay-add.tsv`、`names-add.tsv` 封頂並建表；存在就在 `load_lm` 時經 `TempMapped` 驗證後解除映射並改以 `BlockFile`＋`BlockCache` 隨需讀取（記憶體優先；速度優先時驗證用的映射封存後常駐，§5.6），不重算封頂分數，但 `load_capped_core` 仍串流讀那兩個檔建立防拆詞遮罩；任何一條檢查不成立、格式版本不同、綁定的 `lexicon-core.sjlx`、模型或模型旁的 `kn.sjkn`、`classes.sjc` 不同（一邊有、一邊沒有也算），或主詞庫不是由 `.sjlx` 載入，`load_lm` 回 3，不退回封頂與建表。使用期間不可原地改寫或截斷與換檔規則（含 Windows 先釋放 `BlockFile` 控制代碼，見 `docs/spec/windows-tip.md` §2.2）同 `lexicon-core.sjlx`。函式與參數不變）、`packs-default.sjpk`（預設四包的詞包層，`docs/spec/pack-layer-binary.md`：只有詞包遮罩等於 `SHANJIE_PACK_DEFAULT`、主詞庫由 `.sjlx` 載入的引擎會看。不存在或任何一條檢查不成立都從詞包的 TSV 自建，不影響回傳碼；例外是建立引擎之後、`load_lm` 之前檔案被改寫，`load_lm` 回 3，呼叫端要重建引擎。使用中的引擎多持有一個檔案描述元；換檔規則同 `lexicon-core.sjlx`。函式與參數不變）、`load-derived.sjld`（讀音表與加分表檢查的預編譯檔，`docs/spec/load-derived-binary.md`：不存在就照舊讀 `bopomola-data.txt` 算；存在而任何一條檢查不成立，或主詞庫不是由 `.sjlx` 載入，引擎建得起來、`load_lm` 回 3，不退回文字；只有加分表或 `std-exempt.tsv` 換過時，那一部分照舊從文字算。建立引擎時整份讀進記憶體後就關閉，之後換檔不影響使用中的引擎。函式與參數不變）、`digits.tsv`（資料目錄裡沒有 `lexicon-core.sjlx` 時：缺或壞時數字層靜靜關閉。有 `lexicon-core.sjlx` 時數字表從那個檔的 `BlockFile` 隨需讀取，`digits.tsv` 是它的選用來源：建檔時在的話載入時也要在、大小相同，建檔時不在的話載入時也不能在，否則回 3，不靜靜關閉；大小相同但內容改過的 `digits.tsv` 這裡不偵測，照常用檔裡的數字表（評測 CLI 的 `--lexicon-bin` 另比 SHA-256），`docs/spec/lexicon-binary.md` §5）、`mixed-words.tsv`（缺或壞時沒有中英混合詞：候選清單的那一項、解碼器裡的混合詞、Shift＋字母的切分與預測列都沒有，`docs/spec/english-mixed.md` §5.7）、`english.tsv`（資料目錄裡沒有 `english-auto.sjea` 時：缺或壞時完成鍵上不比較英文或注音；有 `english-auto.sjea`（含斷裂符號連結）時必須通過驗證且 `english.tsv` 存在並符合標頭 `src_size`，否則回 3 不退回文字，`docs/spec/english-mixed.md` §1.2、§16.5）、`english-next.tsv`（不存在就關閉；存在卻讀不了或解析失敗回 3，免得出貨錯誤讓功能無聲消失）、`word-boost.tsv`（指定詞加分表，`docs/spec/decoder.md` §4.8：不存在就關閉；存在卻讀不了、或有一列不成立（格式、重複、層欄、不在它寫的那一層）回 3。只在建立時讀，`load_lm` 不再讀；檢查層的時候逐行讀 `bopomola-data.txt`、`overlay-add.tsv`、`names-add.tsv` 裡用得到的檔）。
- 詞包：`new_packs` 的 `packs` 是位元遮罩（1 動漫與遊戲、2 經典台詞、4 資訊與 AI、8 迷因與實況用語、16 美妝與保養、32 醫學與藥品、64 法律與法規、128 命理與占星、256 動畫迷因台詞；檔案 `acg-add.tsv`、`quotes-add.tsv`、`it-add.tsv`、`meme-add.tsv`、`beauty-add.tsv`、`medical-add.tsv`、`legal-add.tsv`、`astro-add.tsv`、`acgmeme-add.tsv` 依這個順序讀；遮罩內的詞包若有加分表 `<詞包>-boost.tsv` 也一併讀，只在那個詞包的 `-add.tsv` 在時才讀，`docs/spec/decoder.md` §4.8；選用的保護表 `<詞包>-protect.tsv` 同樣隨詞包讀，只在那個詞包的 `-add.tsv` 在時才讀，`docs/spec/lexicon-and-packs.md` §2.12，壞掉的讓 `new_packs` 回 3）。`layout` 為 `0` 標準注音、`1` 倚天注音、`2` 雙拼（預設微軟雙拼）、`3` 漢語拼音（≥ 4 回 2）；遮罩有未定義的位元（512 以上）、layout 超出範圍、路徑不是 UTF-8 回 2；`packs` 非 0 而 `packs_dir` 為 NULL 回 1；檔案存在卻讀不了或解析失敗回 3；檔案不存在就什麼都不加（引擎和沒有詞包時逐位元相同）。詞包的詞怎麼計分見 `docs/spec/lexicon-and-packs.md`。

## 9. 驗證

- **`core/src/ffi.rs` 的單元測試**：
  - R2 panic：用子行程跑（`std::process::Command` 執行 `current_exe()`，以環境變數指定子測試，並加 `--nocapture --exact`，否則 libtest 會攔下輸出，測試變成空包彈）。子行程經 `shanjie_engine_key` 輸入一段標記字串，觸發 `#[cfg(test)]` 的注入點，panic payload 含該標記。斷言：回傳碼 4、`*out` 為 NULL、子行程真正的 stdout 與 stderr 都不含標記、下一鍵回傳 0 且組字區為空。
  - 正向對照：同一個子行程改用預設 hook 時 stderr 必須看得到標記；看不到就代表測試沒測到東西。
  - 經 C ABI 的重播：子行程裡經 C ABI 跑完前 20 列（`c_abi_replay_20_rows_prints_only_harness_lines`），結果與按鍵重播測試相同；子行程的 stdout、stderr 除了 libtest 自己的 harness 行之外沒有其他內容，也不含任何一列的句子或讀音。
  - 兩個 free 函式傳 NULL 不崩潰；各種錯誤碼的情境回傳正確的碼且 `*out` 為 NULL。
  - 自訂詞：`user_words_through_the_c_abi`（子行程；每個函式的每個碼、NULL 與不是 UTF-8、分頁與 `limit` 的界限、釋放前字串已清零）。
  - 原地換排列（§4.2、§5.2）：`set_layout_through_the_c_abi`（子行程；每一個碼、相同排列保留組字、換過之後各排列打得出字、執行緒還在跑就釋放引擎）。換過的引擎和用新排列建的引擎的對照在 `core/src/engine/layout_switch/tests.rs`（真的詞庫、模型與詞包，固定種子的隨機打字）：十二個有序的組合，換之前隨機打字、改設定、學字，換的時候可能正在組字，之後兩邊的每一個輸出、背景工作與學習紀錄都相同。同一個檔案還有一張表，列出換排列必須重設的每個 `Engine` 欄位：逐一讓它不被重設，表上寫明對照會不會發現，不會發現的寫明理由；新加的欄位不先歸類就編譯不過。
  - 共用部分（§5.4）：`share_and_new_shared_through_the_c_abi`（子行程；`share` 的碼 1、3，`new_shared` 的碼 1、2、3（壞的詞包檔）且 `*out` 為 NULL；資料目錄的複本上移走 `std-exempt.tsv` 之後遮罩 0 與 29 都回 3、沒有引擎，放回去之後同一個 handle 回 0 而且打得出字；來源引擎釋放之後仍建得出；另一條執行緒 `new_shared` 的同時來源引擎在原本的執行緒打字）。輸出和從檔案建的引擎逐鍵相同、哪幾樣共用、讀音表何時重建，見 `core/tests/engine_share.rs`。
  - 各族的碼：`child_lm`（`load_lm` 的碼 1、2、3，失敗時保留原本的模型，`reset` 保留模型與設定）、`rerank_codes_through_the_c_abi`（`load_tinylm`、`set_rerank`、take／run／apply 的所有 NULL 組合、沒有工作時 NULL、還沒 run 就 apply 回 5、同一個工作再 apply 回 5、apply 注入 panic 回 4、引擎釋放後工作仍可 run 與 free）、`r2_rerank_run_panic_is_silent`（第二次 run 在注入點 panic 回 4，不留結果，apply 回 5）、`pred_codes_through_the_c_abi`（`set_pred_async` 的碼、`pred_take`／`pred_run`／`pred_apply`／`pred_free` 的 NULL 組合、預設關時沒有工作、打開後輸出沒有列而套用後的列等於同步模式、Tab 補算後工作過期回 5 且補算次數加一、重新規劃後舊工作過期、`pred_run` 與 `pred_apply` 注入 panic 回 4、引擎釋放後工作仍可 run 與 free）、`rerank_level_through_the_c_abi`（強度的碼與遮罩）、`english_codes_through_the_c_abi`（含 `set_ascii`）、`fuzzy_codes_through_the_c_abi`、`candidate_vertical_through_the_c_abi`（含 `kind = 16` 非法 `ch = 0` 與 `kind = 17` 回 2 且 `*out == NULL`）、`digits_through_the_c_abi`、`expand_and_pick_through_the_c_abi`、`half_punct_through_the_c_abi`、`flypy_through_the_c_abi`（`layout = 2` 經 C ABI 組字、空白送出、`Enter` 原字送出與切換內建方案 `1`）、`shuangpin_r2_zero_leak_through_c_abi`（`shanjie_shuangpin_validate`／`set_shuangpin_scheme`／`set_shuangpin_custom` 之 NULL／`SIZE_MAX` 邊界與四格式 `R2MARKER` 零洩漏）、`error_codes_and_null_frees`（含無效 `layout = 4` 回 2，以及 `kind = 17` 與 `kind = 16` 搭配 `0`／`'a'`／`0xD800`／`0x110000` 回 2 且 `*out == NULL`、合法 `KEYPAD` 空組字直通）。
- **C 標頭冒煙測試**（`core/tests/c/abi_smoke.c`）：`cargo test` 只從 Rust 呼叫匯出函式，看不到標頭與 Rust 結構是否一致，所以要用 C 編譯器實際編譯、連結一次。驅動程式只 include `shanjie.h`，參數是資料目錄（第二個參數是語言模型路徑，第三個是學習資料夾）：
  - 四種排列（0 標準、1 倚天、2 雙拼、3 漢語拼音，見編號 7041–7047 與 `new_shared` 編號 12101–12106，`layout = 4` 回 2）：標準與倚天依排列送出「你好」的按鍵（標準 `s u 3 c l 3`、倚天 `n e 3 h z 3`），每鍵都 `shanjie_output_free`；Enter 之後 `handled == 1`、`commit` 是「你好」、`preedit` 是空字串、`cursor_utf16 == 0`、`candidate_count == 0`、`candidates == NULL`、`candidate_selected == -1`；再送 `ㄋㄧˇ` 和空白鍵，候選已開（`candidate_count` 在 1–9、`candidates[0]` 不是 NULL、`candidate_selected == 0`）；`shanjie_engine_reset(e, 1, &o)` 之後 `commit`、`preedit` 都是空字串；`shanjie_engine_free(e)`，最後對 `shanjie_engine_free(NULL)`、`shanjie_output_free(NULL)` 各呼叫一次。雙拼檢查 `shanjie_engine_new_packs(dir, 2u, 0, 0u, &e) == 0`、`shanjie_engine_new_shared(..., 2u, ...)`（編號 12101–12103）與 `run_shuangpin_scheme`（編號 1401–1422：`shanjie_shuangpin_validate`、`set_shuangpin_scheme`、`set_shuangpin_custom`、微軟 `nihk`／國標 `nihc`／自訂 `b;`）。
  - 有語言模型的檢查（編號 301–317：`load_lm`、`set_profile`、`reset` 保留模型；820–826、870–877：`set_abbreviation` 與 `set_candidate_length_cap` 的回傳碼及預測列重算；860–867、890：`set_punct_layout` 0、1、3／4→2 與 `reset` 模式 2、3；855–859、868、869、878：`set_full_width` 與 `full_width` 的 NULL、無效值與讀回；880–884：`set_ctrl_punct` 的 NULL、無效值與快照；885–889：`set_space_behavior` 的 NULL、無效值與快照）、選字記憶（501–526，含 `set_learning_read` 的 NULL／無效值／0／1，518–521 要第三個參數）、重排（901–918：沒有 n-gram 時 `load_tinylm` 回 3、NULL 回 1、不存在的檔案回 3；`rerank_free(NULL)`）、預測列工作（919–929：`pred_take`、`pred_run`、`pred_apply` 的 NULL 組合與沒有工作時 NULL、`set_pred_async` 與 `set_pred_model` 的 0／1／2、`pred_pending` 與 `pred_catch_ups` 的值與 NULL、`pred_free(NULL)`）、強度（951–960）、常談表（961–963）、模糊輸入（1101–1107：位元超出回 2 且 `*out` 為 NULL）、共用部分（1201–1215：沒有模型時 `share` 回 3、NULL 回 1、`new_shared` 的碼 1 與 2 且 `*out` 為 NULL、來源引擎釋放後建出的引擎打得出「你好」、詞包檔不存在時照樣建成、`shared_free(NULL)`）、部分符號使用半形（1216–1226，`run_half_punct`：`SHANJIE_HALF_PUNCT_*` 常數、`shanjie_engine_set_half_punct` 的 NULL 與無效位元回傳碼、`` Shift+` `` 出 `~` 與恢復 `0` 後出 `～`）。
  - 全部通過時 exit 0；任何一項不符時只印項目編號（不印任何字串內容）並 exit 1。
  - 新增欄位與介面驗證（`run_w8_core`，編號 1301–1342）：`active_span_utf16_start`／`active_span_utf16_len`、`shanjie_engine_set_vertical_expand` 與 `shanjie_engine_page`。
  - 自訂詞（`run_user_words`，編號 1901–1930，要給學習資料夾）：從 C 看到的結構欄位、加入、列出、刪除、丟棄、清除；有語言模型時打得出加入的詞。
  - 英文正式寫法（`run_english`，編號 2700–2720）：`set_english_official_case` 與 `set_english_keep_lower` 的 NULL、無效值、長度界限（含 `(NULL, 0)`、`(任意指標, 0)`、`(NULL, 1)`、16,384／16,385 與 `SIZE_MAX`），以及設定之後送出的字。
  - 原地換排列（`run_set_layout`，編號 1801–1841）：每一個碼、相同排列保留組字，一個引擎換七次、每次用新排列打出「你好」，組字到一半換掉之後釋放。
  - 數字鍵盤 ABI 檢查（`run_keypad`，編號 1501–1512）：`kind = 17` 與無效 `KEYPAD` `ch`（`0`、`'a'`、`0xD800`、`0x110000`）皆回 `2` 且 `*out == NULL`；空組字 `KEYPAD` `'1'` 直通（`handled == 0`）；組字「你好」後按 `KEYPAD` `'1'` `'.'` `'5'` 留在組字底線內並在 Enter 時依序送出「你好1.5」。
  - 指令（repo 根目錄，`$T` 是暫存目錄；CI 在 macOS runner 上做同樣的事，另加 `--locked`，並先檢查擷取的連結參數不是空的，因為 macOS 的 `cc` 不帶這些旗標也能連結）：

    ```sh
    cargo build --release --locked -p core
    cc -std=c11 -Wall -Wextra -Werror -Icore/include core/tests/c/abi_smoke.c target/release/libcore.a \
      $(cargo rustc --color never --release -p core --crate-type staticlib -- --print native-static-libs 2>&1 | sed -n 's/.*native-static-libs: //p') \
      -o "$T/abi_smoke"
    "$T/abi_smoke" data/lexicon data/lm/bigram.sjlm
    "$T/abi_smoke" data/lexicon data/lm/bigram.sjlm "$T/learn"
    ```

    連結參數以 `--print native-static-libs` 實際印出的為準（macOS 上印出 `-lSystem -lc -lm`，連結器會警告重複的 `-lSystem`，無害）；`--color never` 是因為 CI 設了 `CARGO_TERM_COLOR=always`，不關掉的話最後一個旗標會接上色碼而連結失敗。
  - 反向檢查：把 `shanjie.h` 裡 `ShanjieOutput` 的 `commit` 和 `preedit` 兩個欄位對調後重新編譯，驅動程式必須失敗；檢查完把標頭還原。
  - 這個測試不在 `cargo test` 裡；CI 的「C header smoke test」步驟跑它。
- **按鍵到輸出的行為**：`core/tests/engine*.rs`，見 `docs/spec/keys-and-composition.md`。

## 10. 已知限制

- 沒有 ABI 版本號與功能探測；相容只靠同一次建置。
- panic hook 是行程全域的；把核心嵌進別的宿主行程時會取代宿主的 hook。
- 引擎 handle 不是 thread-safe，由呼叫端保證同一時間只有一條執行緒在用；重排工作（§5.3）與共用部分 handle（§5.4）的未定義行為不做執行期檢查。
- 標頭是人讀的註解，沒有機器可讀的 ABI 描述；一致性靠 `ffi.rs` 的測試、C 冒煙測試與審查。
