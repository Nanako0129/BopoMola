# 漢語拼音排列（`Layout::Pinyin = 3`，不打聲調、連續輸入）

這份寫的是現在的行為。

範圍：核心的拼音前端（`core/src/pinyin/`）與模式解碼（`core/src/pattern.rs`、`core/src/lm.rs` 的 `decode_segment_pattern` / `decode_segment_pattern_flagged`）怎麼把一串無聲調拼音字母轉成解碼器能讀的單位與候選，以及引擎的漢語拼音排列（`core/src/engine/pinyin_mode.rs`，透過 `Layout::Pinyin = 3` 啟用）怎麼處理按鍵、組字區、候選、翻頁、選字記憶與非同步語意重排。

詞庫、詞包與語言模型維持原本的注音讀音，拼音在輸入端轉成無聲調注音再解碼。注音模式的按鍵規則見 `docs/spec/keys-and-composition.md`，C 介面的通則見 `docs/spec/c-abi.md`，非同步語意重排見 `docs/spec/semantic-rerank.md`。

> 來源致謝：拼音前端與模式解碼設計改作自 Alston Hsiao 的 [alstonhsiao/BopoMola-pinyin](https://github.com/alstonhsiao/BopoMola-pinyin)（Apache-2.0），並整合進善解統一鍵盤排列（`Layout::Pinyin = 3`）、非同步 TinyLM 重排與 macOS／Windows 雙平台按鍵規則。

## 1. 啟用方式

- 透過既有 C ABI 的 `layout = 3` 建立引擎（`shanjie_engine_new`、`shanjie_engine_new_packs`、`shanjie_engine_new_shared`：`0` 標準注音、`1` 倚天注音、`2` 雙拼（預設微軟雙拼）、`3` 漢語拼音；`>= 4` 回 `SHANJIE_ERR_INVALID` = 2）。不另開 `set_pinyin` 介面。
- 切換到漢語拼音和其他排列走同一條路：核心的 `shanjie_engine_set_layout` 在原來的引擎上換（模式索引 `PatternIndex` 由另一條執行緒建，離開時釋放，`docs/spec/c-abi.md` §4.2、§5.2），或由殼用 `layout = 3` 重建引擎（Windows `MenuAction::SetLayoutPinyin`）。macOS 的入口是 `Shell.selectLayout`。

## 2. 前端：一串字母到候選

程式在 `core/src/pinyin/`：`segment`（切音節）、`zhuyin`（拼音轉無聲調注音）、`abbr`（簡拼）、`tolerant`（打錯字與未完成音節）、`decode`（`Frontend`）。

- 正規化：去頭尾空白、轉小寫、`ü` 當 `v`，只留 a–z、`'` 與空白；`'` 與空白是強制分界。
- 切法：每一段可以是完整音節、簡拼（只打聲母，`x`＝ㄒ；單打 `z`／`c`／`s` 也涵蓋 zh／ch／sh，`y` 是 ㄧ 或 ㄩ），或（只有最後一段）未完成音節。最長優先深度優先搜尋最多產生 2,000 種切法（`MAX_GENERATED`），先依音節數取前 64 種（`SEGMENTATIONS_RANKED`）交給前端依（音節數、簡拼數、未完成數）由小到大排；為了避免長句被多餘簡拼或母音拆音節（如 `ji+a`、`mi+an`）拖慢，過濾掉 `abbrs > best_abbrs` 與 `n > (best_n > 4 ? best_n : best_n + 1)` 的切法，長句（`n >= 7`）上限取前 2 種、短句取前 8 種（`SEGMENTATIONS`），並以 `BEAM`（32）執行純 n-gram 模式解碼。`PatternIndex` 採平鋪 CSR（`by_toneless` 精準無聲調索引＋`by_first` 壓縮首碼索引）並在載入 LM 時預熱，`PinyinState` 維護組字生命週期內的區段與前綴 DP 快取（`PatternDecodeCache`）與前綴詞快取；在 29 句冒煙句（590 鍵）release 建置實測每鍵平均約 `0.42 ms`、p95 約 `1.14 ms`、最大 `1.86 ms`（含第 1 鍵 `0.76 ms`；同批 29 句雙拼 404 鍵基準見 `core/tests/pinyin_compose.rs` 的 `timing_per_key_flypy`）。
- 每段的單位（`crate::pattern::Unit`）：
  - 完整音節：本身罰 0，加上內建容錯替代音（聲母 z/zh、c/ch、s/sh 罰 2.75，n/l、f/h 罰 2.0；韻母 in/ing、en/eng、an/ang 罰 1.5；聲母、韻母各最多一條，可疊加）。
  - 最後一段：不是完整音節的（如 `zhon`）讀成以它開頭的音節，罰 0.5；本身是完整音節的（如 `qi`）延長成更長的音節罰 2.5；缺介音（如 `ha` → `hua…`）再加 1.0。
  - 只保留詞庫有的無聲調音節；罰分為解碼器的 log10 單位。
- 候選（`Frontend`，`pinyin_mode` 一律以 `rerank: false` 純 n-gram 呼叫）：
  - 整句：每種切法以 `Engine::decode_pattern_paths`（`set_learning_read` 開著且有紀錄時讀 `Learner`）取前 `PINYIN_K`（16）條路徑，合併、同字串留最高分（同分由受學習加分的路徑勝出），依分數排，取前 `TOPK`（8）條存進 `PinyinState::rerank_pool`。
  - 開頭的詞：最佳切法的前 n 段（n 從 6 往下到 1，長詞先）由 `Engine::pattern_words_with_readings` 取得，最多 `PINYIN_WORDS`（45）個，記下覆蓋的字母位元組數與詞庫帶聲調注音讀音，存進 `PinyinState::prefix_words`。
  - 顯示候選（`PinyinState::rebuild_cands`）：先取 `rerank_pool` 前 `PINYIN_SENTENCES`（4）個不重複整句，再接不與整句重複的開頭詞。

## 3. 按鍵與標點（與 `Layout::Flypy` 及 Windows IMM32 `may_eat` 一致）

組字區由兩部分組成：已選的字（選開頭詞累積）與尚未轉換的原始字母（a–z 與 `'`）。

### 3.1 組字區是空的

| 按鍵 | 結果 |
|---|---|
| a–z（無修飾鍵） | 開始組字 |
| `key_scheme == 0`／`2`（Mac／新酷音）標點鍵 | 沿用 `flypy_punct` 與反引號前導方案 B：單按 `` ` `` 於 `half_punct` 位元 `21` **關閉**時開啟 `PunctPopup::Leader`（見 §3.2 後「反引號前導與標點候選（`PunctPopup`）」；位元 `21` 開啟時維持立即送出半形 `` ` ``）；其餘標點單按 `, . ; /` 出全形（`，。；／`），`[ ] \ '` 與 `Shift+符號` 先看 `half_punct_of`（命中半形遮罩則優先輸出單一 ASCII），未命中再依 `punct_layout` 輸出（`punct_layout = 3` 時全 21 個 `Shift+符號` 與 5 個單按非注音符號皆送出拼音／雙拼標點，含 `……` U+2026×2、`——` U+2014×2、`＂` U+FF02、`《`／`》`、`、`）；`Ctrl+\`、`Option`／`Option+Shift` 規則 1o 立即送出（ASCII 狀態下 `Ctrl+\` 直通）；單按 `=` 一律直通（與半形設定位元 22 反灰一致） |
| `key_scheme == 1`（微軟）標點鍵 | 單按 `` ` ``（`modifiers == 0`）開啟 `PunctPopup::Leader`（接 42 鍵 `ms_backtick_of` 開標點候選或送出；詳見下節）；單按 `, . ; /` 出全形；`Ctrl+符號`（`MS_CTRL_PUNCT`）與 `Ctrl+Shift+符號`（`MS_CTRL_SHIFT_PUNCT`）立即送出全形（`set_ctrl_punct` 開著時 `key_scheme == 0`／`2` 也一樣，`docs/spec/keys-and-composition.md` §4.1.1）；`Shift+符號` 與單按 `[ ] \ ' =` 直通 |
| 其他鍵（數字、空白、Enter、Backspace、方向鍵、Shift+字母、不支援修飾鍵等）與 ASCII 狀態 | 直通（`handled` 0） |

### 3.2 組字中

| 按鍵 | 結果 |
|---|---|
| a–z、`'`（無修飾鍵，**優先於標點表**，各 `key_scheme` 與 `punct_layout` 皆同） | 加到字母尾端重算候選，最多 48 字元（`PINYIN_MAX_LETTERS`），超過吃掉；`'` 為音節分隔符，不接在開頭或另一個 `'` 後（即使 `punct_layout = 3` 或 `half_punct` 位元 26 開啟，組字中按 `'` 仍作音節分隔符，例如打 `xi'an` 解出「西安」） |
| 1–9（無修飾鍵，優先於標點表，含小鍵盤 `1`–`9`） | 選目前頁／展開 5×9 格中反白那一列（`row * 9 + d`）的第 n 個（超出吃掉） |
| `-`、`=`（無修飾鍵，優先於標點表，兩種 `key_scheme` 皆同） | 收合時上一頁／下一頁（反白移到該頁第一個）；橫排 5×9 展開時上一格頁／下一格頁（每次 45 項，`cand_top` 增減 `5`、反白移到該格頁第一個） |
| `]`、`[`（無修飾鍵，橫排組字且非 ASCII、有候選時，優先於標點表） | 橫排收合時按 `]` 展開為 5×9 格（`columns = 9`、`cand_top = sel / 9`），按 `[` 吃掉不送出標點；橫排展開時按 `]` 翻下一格頁（尾頁保持展開不動），按 `[` 收合回單列並保留反白。直排（`cand_vertical == true`）、空組字區與無候選時維持原本標點規則 |
| `PageUp`、`PageDown`（無修飾鍵） | 僅在直排候選窗開著（`cand_vertical && !cands.is_empty()`）時翻頁（`handled` 1）；其餘直通（`handled` 0） |
| 空白鍵（無修飾鍵） | 有候選時選反白候選（若位於頁首第 0 項，macOS／Windows 殼會先等待執行中的語意重排最多 `ENTER_RERANK_WAIT_MS`）；沒有候選時，若只剩已選字（無原始字母）則送出已選字，否則吃掉（`handled` 1，不直通，避免 Windows IMM32 吃字） |
| Enter（無修飾鍵） | 送出已選字＋原始字母（`handled` 1） |
| Shift+Enter | 核心吃掉並保留組字。macOS／Linux／Windows 開啟「Shift + Enter 只確認組字」（`shiftEnterCommitOnly`／`ShiftEnterCommitOnly`）時，殼／常駐程序改送無修飾鍵的 Enter（見 `keys-and-composition.md` §7.1） |
| Backspace（無修飾鍵） | 刪最後一個字母並重算（重算時收合 5×9 格）；沒有字母時刪最後一個已選字並修剪待學段落；刪空時結束組字 |
| Option+Backspace（按鍵習慣 0，候選窗未鎖存習慣 1） | 字母段有未解碼的尾端時先刪尾端，其餘情況依首選解碼的最後一個詞刪除對應字母。沒有解碼結果時移除最後一段未轉換字母。沒有字母時刪最後一個已選詞並修剪待學段落。刪空時結束組字，不送出 |
| Esc | 橫排 5×9 格展開時先收合回單列並保留組字與反白；再按一次（或收合／直排狀態）丟掉整個組字，不送出 |
| ←／↑、→／↓（無修飾鍵） | 橫排收合、非 ASCII 狀態時按 `↓` 展開為 5×9 格（`cand_top = sel / 9`），`↑`／`←`、`→` 往前／往後一個；ASCII 狀態下 `↓` 僅逐項移到下一個候選、不展開格窗；橫排展開時 `←`／`→` 前後移動並捲動 `cand_top`，`↑` 於第 0 列收合回單列並保留反白、其餘往上移一列，`↓` 往下移一列（末列短列夾到最後一項、已在末列不動）。直排維持原本 `←`／`↑`、`→`／`↓` 逐項移動 |
| 其餘標點鍵 | 單按 `` ` ``（`modifiers == 0`、非 ASCII 狀態）於 `key_scheme == 1` 或（`key_scheme == 0`／`2` 且 `half_punct` 位元 `21` 關閉）下開啟 `PunctPopup::Leader`（不清空進行中已選字／字母／中文候選，詳見下節；`` ` `` + `]` 於展開期間仍走標點前導）；`key_scheme == 0`／`2` 其餘鍵走 `flypy_punct`（含 `punct_layout = 3` 與 `half_punct_of`；規則 1o 吃掉；`set_ctrl_punct` 開著時 `MS_CTRL_PUNCT`／`MS_CTRL_SHIFT_PUNCT` 照 `key_scheme == 1`）；`key_scheme == 1` 其餘鍵走 `MS_CTRL_PUNCT`／`MS_CTRL_SHIFT_PUNCT`、`, . ; /` 與 `ms_punct_of`（使 `Shift+符號` 與直排單按 `[ ] \` 以 `handled` 1 送出「已選字＋第一句＋標點」，與 `Layout::Flypy` 及 Windows IMM32 `may_eat` 一致） |
| ASCII 狀態下的可印字元（`0x21..=0x7E`，無修飾鍵） | 送出已選字＋原始字母，再直通（`handled` 0） |
| ASCII 狀態下的 `Ctrl+\` 與規則 1m 的 11 鍵 | 直通（`handled` 0），組字不變（規則 1） |
| 其他不支援修飾鍵（Command／Control／Option／Caps Lock） | 直通，組字不變 |

### 3.3 反引號前導與標點候選（`PunctPopup`）

- 透過 `Layout::Flypy` 與共用的 `PunctPopup` 狀態機（`docs/spec/keys-and-composition.md` §2.3、§8.3），雙拼與漢語拼音共用同一套方案 B（Scheme B）流程：`dispatch_pinyin` 先檢查 `self.punct_popup.is_some()` 並轉交 `dispatch_punct_popup`（早於 `with_pinyin` `mem::take`），維持進行中的 `picked`、`letters`、`cands` 與 `sel` 原封不動。
- **顯示與輸出**：`pinyin_view` 於 `preedit` 尾端附加 `` ` ``（`Leader`）或 `mark`（`Window`），並將 `active_span_utf16_*` 指向該尾碼；`Window` 時從 `cands_view(cands)` 輸出候選清單、選取索引、欄數（支援橫／直排展開）、首項與總數，並在 `apply_rerank` 中禁止於 `PunctPopup` 開啟期間改寫詞窗。
- **選取、取消與重設**：習慣 0/2 下按 `Ctrl+\` 於 `Leader` 與 `Window` 皆立即清除彈窗並送出 `pinyin_best_text + "、"`；其餘後續鍵依鎖存之 `ms` 查 `ms_backtick_of`（習慣 1，42 鍵）或 `flypy_punct_with_origin`（習慣 0/2），再依 `punct_candidates_for`（含 `DEFAULT_PUNCT`、`MS_DEFAULT_PUNCT`、`CHEWING_DOWN_ROWS`、`half_punct_full` 與 `set_punctuation`）決定清單長度 `> 1` 開 `PunctPopup::Window` 或 `<= 1` 直接以 `pinyin_best_text + mark`（學習＋送出）結束；`Leader` 下按 `Enter`／`Shift+Enter` 同樣送出 `pinyin_best_text + "`"`（與漢語拼音其餘標點送出前綴一致，不同於 `reset(Commit)` 依 `preedit` 原樣送出之 `raw + "`"`）；`Window` 內 `1`–`9`（含 `KEYPAD`）／`Space`／`Enter`／`Shift+Enter`（`!ms`）／`pick` 送出、`Esc`／`Backspace`／`Option+Backspace`（習慣 0）／`Shift+Enter`（`ms`）關窗還原原拼音組字與候選、其餘未處理的無修飾與 `Shift` 鍵（含字母、`0` 與其他標點）在各按鍵習慣下皆吃掉不動；`reset(Commit)` 送出原始 `raw + 尾碼`、`reset(CommitFinished)` 捨棄尾碼並按既有邏輯修剪未完成拼音、`reset(Discard)` 全清；`set_ascii(true)` 清 `punct_popup` 並收合橫排 5×9 格（保留進行中拼音組字與反白）；任何 `set_key_scheme` 切換皆清除 `PunctPopup::Leader`，而保留已鎖存 `ms` 之 `PunctPopup::Window`。

## 4. 輸出、生命週期與非同步語意重排

- `preedit`：已選字接原始字母；`cursor_utf16` 在尾端；`active_span_utf16_*` 為字母段（無字母時為整個組字區）；英文段欄位皆 0。
- **橫排 5×9 候選格**：`pinyin_view`、`pinyin_click`（`Engine::pick`）與 `pinyin_page`（`Engine::page`）共用 `pinyin_window` 並維持 `first <= sel < first + visible_len` 不變式。收合或直排時 `columns = 0`、每頁最多 9 項；橫排展開時 `columns = 9`、`first = cand_top * 9`、每格頁最多 45 項（`GRID_ROWS * PAGE_SIZE`）；滑鼠點擊索引以 `visible_len` 為界（超出回 `None`）。直排（`cand_vertical == true`）永不展開（`cand_expanded` 維持 `false`）。
- **未載入語言模型（純詞庫）**：`pattern_index()` 回傳 `None`，原始字母照常組字（無候選），`Space` 吃掉、`Enter` 送出原始字母。
- **非同步語意重排（`rerank_take`／`rerank_apply`）**：
  - `pinyin_refresh` 先呼叫 `invalidate()` 並清空 `self.path`，只跑純 n-gram 解碼（按鍵路徑不阻塞於 TinyLM），保存前 `<= TOPK`（8）條不重複整句於 `PinyinState::rerank_pool`、設定 `self.path`；當 `jobs_on()` 成立、`rerank_pool.len() >= 2` 且未被 `learn_guard` 攔下（攔下時遞增 `guard_skips`）時，建立標準單段 `RerankJob`（前文由 `base + picked` 依 `model.left_len()`／`context_key` 計算）。
  - `apply_rerank` 在 `Layout::Pinyin` 下於 `punct_popup.is_none() && sel == 0 && !cand_expanded && has_cands()`（未開反引號前導／標點窗、未展開橫排 5×9 格且於頁首第 0 項）放行，檢查 `generation` 與 `holds` 後將中選句（包含索引 `4..8`）旋轉至 `rerank_pool[0]`，保留其 `SentenceData` 供後續選字記憶比對，並重建去重後的候選清單 `cands`。
- **設定與生命週期保護**：
  - `Engine::composition_empty()` 包含 `self.pinyin.is_empty()` 與 `self.punct_popup.is_none()`，確保前導／標點候選期間保留 `left` 與 `paused`。
  - `Engine::plan_pred()` 對 `Layout::Pinyin` 直接提早返回（`take_pred_job()` 一律為 `None`），避免組字中開啟預測或長度上限時切片越界。
  - `Engine::refresh()` 轉發至 `pinyin_refresh_current()`，確保組字中切換 `set_rerank`、`set_rerank_level`、`set_demote`、`set_profile` 等設定立即重算並重建／撤銷重排工作。
  - `Engine::page(delta)` 保留 `delta != -1 && delta != 1` 驗證（C ABI 回 2）。
  - `effective_fuzzy_for(Layout::Pinyin, _)` 回傳 `0`（漢語拼音使用內建 `tolerant.rs` 容錯，不讀注音的 `fuzzyFlags`）。
- **選字記憶（`learning.tsv`）**：沿用既有的五欄格式與隱私閘門；寫入詞庫實際帶聲調注音讀音，透過 `Learner::by_first` 與 `matching_readings` 讓完整拼音、簡拼、容錯與注音共用紀錄。前文鍵為 `record_key(context_key(before), None)`，單字僅於滿 2 個漢字前文下學習。句首例外：因拼音輸入無後續帶調注音音節，句首一律以 `^>$` 讀寫，不會直接查到注音以 `^><下一音節>` 寫下的句首紀錄（全域化 `*`、句尾 `^>$` 與漢字前文紀錄皆互通）。
- **自訂詞（`userwords.tsv`）**：`Layout::Pinyin` 透過 `self.read_user()` 讀取自訂詞（`set_learning_read(0)` 時同步隱藏並使快取失效），即使 `Learner` 為空亦會解碼詞庫外（OOV）帶調讀音，每個模式區段上限 `DECODE_PER_READING = 32`。**長度界線**：`userwords.tsv` 允許 `WORD_MAX = 8` 字，但漢語拼音模式解碼上限為 `MAX_PATTERN_LEN = 6` 音節（7–8 字自訂詞不會出現在拼音候選中）。`PatternCacheTag` 包含 `user: (gen, score_bits)` 與 `learn_gen`，`PrefixCacheTag` 包含 `learn_gen`、`user_gen`、`user_score_bits`。語意重排以 `PinyinState::rerank_pool_idx` 透過 `own_words`/`keeps` 保護自訂詞（符合條件路徑 `< 2` 時不建 `RerankJob`），且未經學習的詞庫自訂詞不設 `Hyp::boosted` 以免誤觸 `learn_guard`。
