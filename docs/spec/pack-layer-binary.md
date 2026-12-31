# 預設詞包層的預編譯檔（`packs-default.sjpk`，魔術字 `SJPK0001`，格式第 1 版）

詞包開著時，詞包的列在主詞庫上面另成一層（`docs/spec/lexicon-and-packs.md` §1.1）。這一層的大表有三組：詞庫的 `Layer`、它封頂後的分數（`CappedLayer`）、預測索引裡詞包的部分（`IndexLayer` 與 `run::LayerOrder`）。這個檔把**預設四包**（動漫、IT 與 AI、迷因、美妝；`engine::PACK_DEFAULT`）的這些表預先建好，執行時經 `BlockFile` 與共用的 `BlockCache` 隨需讀取，不在 heap 建表。

它只省記憶體，不改任何輸出：引擎讀這個檔和從詞包的 TSV 自建，每一張表逐位元相同（§6 建檔時比對，§7 測試）。程式在 `core/src/packimg.rs`；各張表的檢查和讀取分別在 `lib.rs`（`LayerView`）、`lm.rs`（`CappedLexicon::from_pack_image`）、`predict.rs`（`IndexLayer::from_image`）與 `predict/run.rs`（`LayerOrder::from_image`）。

## 1. 誰建、誰讀

- **建**：`shanjie-eval packimg build`（§6）。二進位檔不進版控。
- **讀**：引擎建立時，詞包遮罩剛好是 `PACK_DEFAULT`，就到詞庫資料夾找這個檔。其他遮罩、`--extra-overlay` 與評測 CLI 自己組詞包層的路不看它。
- **選用**：沒有這個檔、或任何一條檢查不成立，引擎改從詞包的 TSV 自建同一層，載入不失敗（§5）。這和 `predidx-core.sjpi` 不同：這個檔沒有別處沒有的資料，自建的結果逐位元相同，代價只有記憶體。
- **預設四包只寫在一個地方**：`engine::PACK_DEFAULT`。C ABI 標頭的 `SHANJIE_PACK_DEFAULT` 由測試核對是同一個值，評測工具的預設詞包也用它，打包腳本不寫遮罩。

## 2. 檔頭與綁定

全部小端。檔頭 1,288 位元組：

| 位移 | 長度 | 內容 |
|---|---|---|
| 0 | 8 | 魔術字 `SJPK0001` |
| 8 | 4 | 格式版本（1） |
| 12 | 4 | 建檔工具字串的長度（≤ 64） |
| 16 | 64 | 建檔工具字串（可印的 ASCII，其餘補零；`shanjie packimg <版本>`） |
| 80 | 4 | 建法版本 `packimg::DERIVE_VERSION` |
| 84 | 4 | 建檔時的 `predidx::DERIVE_VERSION`（封頂與總和用的算式屬於它） |
| 88 | 4 | 詞包遮罩 |
| 92 | 4 | 主詞庫與詞包合起來最長的讀音有幾個音節 |
| 96 | 4 | 有沒有單音節的詞包列（0 或 1） |
| 100 | 12 | 保留，零 |
| 112 | 32 | 綁定：`lexicon-core.sjlx` 的內容雜湊 |
| 144 | 32 | 綁定：`predidx-core.sjpi` 的內容雜湊 |
| 176 | 32 | 綁定：通語模型 `bigram.sjlm` 的 SHA-256 |
| 208 | 32 | 綁定：`kn.sjkn` 的 SHA-256；建檔時沒有就是全零 |
| 240 | 32 | 綁定：`classes.sjc` 的 SHA-256；同上 |
| 272 | 32 | 綁定：`demote.tsv` 的 SHA-256 |
| 304 | 32 | 綁定：`Lm::scoring_bits`，四個 f64 |
| 336 | 360 | 九個詞包各一格（`PACK_FILES` 的順序）：位元（u32）、檔案大小（u32）、SHA-256；不在遮罩裡的全零 |
| 696 | 560 | 三十五段各一組（位移 u64、長度 u64） |
| 1256 | 32 | 內容雜湊：整份檔案的 SHA-256，算的時候這一欄填零 |

- **建法版本**：決定表內容的東西改了就加一：檔案格式、詞包的讀檔順序與去重（`stream_packs_into_layer`、`PACK_FILES`、`PACK_OOV`）、`LayerBuilder`、`cap_layer`、`main_list_with_view`、`IndexLayer::new`、`LayerOrder::build`。釘住固定輸入雜湊的測試守著它（§7）。新引擎遇到舊檔只會自建，所以加一不必動 Linux 的 `data-abi`。
- 綁 `demote.tsv` 是保守的：表裡沒有它的結果，換一份只會讓模型部分改成自建。
- 上限：檔案 32 MiB、項目少於 2²⁴、音節不超過 `lexbin::MAX_SYLS`。位移與長度一律以 64 位元檢查溢位後才使用。

## 3. 段（固定順序）

每一段接在上一段之後、對齊到 8，補的位元組是零，長度是元素大小的整數倍，最後一段剛好結束在檔尾。「去處」：**檔**＝執行時隨需讀；**RAM**＝載入時讀進 heap。

| # | 段 | 元素 | 內容 | 去處 |
|---:|---|---:|---|---|
| 0 | `ents` | 16 | 詞包層的條目：`off`、`len`、分數。`off` 小於主詞庫字串池長度的指向主詞庫，其餘指向 `words` | 檔 |
| 1 | `src` | 4 | 這個條目抄自主詞庫哪個位置；詞包列是 `u32::MAX` | 檔 |
| 2 | `flags` | 1 | 詞包列的旗標（`ROW_EXEMPT`、`ROW_FORCED`、`ROW_PACK`） | 檔 |
| 3 | `words` | 1 | 詞包列的字串池 | 檔 |
| 4 | `key_pool` | 4 | 詞包獨有讀音的音節編號 | 檔 |
| 5 | `readings` | 12 | 詞包獨有的讀音：鍵的起點、長度、條目起點 | 檔 |
| 6 | `over` | 12 | 被換掉的主詞庫讀音：編號、條目起點、筆數 | RAM |
| 7 | `by_word` | 4 | 每個詞的勝出條目，照詞排序 | 檔 |
| 8、9 | `word_overlay_bits`、`word_pack_bits` | 8 | `by_word` 每個詞一個位元 | RAM |
| 10 | `syl_names` | 1 | 詞包獨有的音節，以換行分隔 | RAM |
| 11 | `hit` | 8 | 主詞庫也有的詞包詞：`by_word` 的位置、旗標 | RAM |
| 12 | `capped_ents` | 16 | 封頂後的條目 | 檔 |
| 13、14 | `capped_overlay_bits`、`capped_pack_bits` | 8 | 每個條目一個位元 | RAM |
| 15 | `forced` | 8 | 強制詞的 `off`、`len`，照字串排序 | RAM |
| 16 | `idx_ents` | 24 | 預測索引裡詞包的項目，照索引順序 | 檔 |
| 17、18 | `idx_rd_to_lex`、`idx_ins` | 4 | 各讀音的詞庫編號、排在主詞庫第幾個讀音之前 | 檔 |
| 19 | `idx_by_wix` | 8 | （詞編號、項目位置），遞增 | 檔 |
| 20 | `rx` | 4 | 讀音順序的位置 → 項目位置 | 檔 |
| 21 | `second` | 2 | 第二音節的編號加一 | RAM |
| 22 | `ub` | 4 | 分數上界的代碼，聊天與書面各一 | 檔 |
| 23、24 | `fc_off`、`fc_list` | 4、2 | 各前綴與音節底下有哪些第一個字 | RAM |
| 25 | `touched` | 4 | 主詞庫的紀錄不能代答的詞（模型編號，遞增） | RAM |
| 26、27 | `over_off`、`over_ent` | 4、16 | 那些詞的有效項目：位置（u32）、零（u32）、分數 | 檔 |
| 28–33 | `sum_units`、`sum_delta`、`sum_off`、`sum_cls`、`sum_gone`、`sum_gone_emit` | 4、56、4、16、56、8 | 詞包對各前綴、各音節總和的改變 | RAM |
| 34 | `excl_sha` | 32 | 預測列排除的讀音（`PredExcl`）的 SHA-256 | 只核對 |

第 0–11 段只靠主詞庫與詞包，以下稱**詞庫段**；第 12–34 段還要模型，稱**模型段**。

載入時另外建三張小表，讓查找少讀檔：詞的雜湊過濾器（大多數查的詞不在詞包裡，一次就擋掉）、每 64 個詞一個前八位元組的柵欄、照第一個音節分的讀音目錄。

## 4. 檢查與錯誤種類

內容雜湊相符也照樣做完所有結構檢查。對任何位元組都不 panic、不無限迴圈；值先比範圍，才拿來當索引；配置的大小只照段長。錯誤只帶種類（`PackImgError`），不帶路徑或內容。

**第一段（引擎建立時，`open_layer`）**，依序（主詞庫由文字建時不開檔，直接是 `LexiconNotMapped`；用 `--packimg-bin` 指定的檔除外）：

| 種類 | 檢查 |
|---|---|
| `Missing`、`Io`、`Size` | 資料夾裡沒有這個名字；開不了（含懸空連結）或不是一般檔；比檔頭短或超過上限 |
| `Magic`、`Version`、`Header`、`Layout`、`Hash` | 魔術字、版本、檔頭欄位、段的版面與補零、內容雜湊 |
| `DeriveVersion`、`Mask`、`ZeroHash` | 兩個建法版本；遮罩是 `PACK_DEFAULT` 而且這次要的也是；必備的雜湊欄不是全零 |
| `LexiconNotMapped`、`LexHash`、`PackFile` | 主詞庫是從 `lexicon-core.sjlx` 讀的，而且是同一份；各詞包檔在、大小與 SHA-256 相同 |
| `Limits`、`SylNames`、`Over`、`Keys`、`Ranges` | 數量；音節名稱合格、不重複、主詞庫沒有；`over` 遞增不空；鍵鋪滿 `key_pool`、嚴格遞增、主詞庫沒有；兩種讀音的範圍剛好鋪滿條目 |
| `Src`、`Flags`、`Entry` | 被換掉的讀音剛好含主詞庫那個讀音的全部條目，逐位元相同；旗標已知、同一個詞的列相同；字串在池內並切在字元邊界，分數有限，每個讀音由高到低 |
| `ByWordRange`、`ByWordOrder`、`ByWordMissing`、`ByWordWinner` | 在範圍內、照位元組嚴格遞增、該有的詞都在且沒有多的、每個詞指到它的勝出條目 |
| `WordBits`、`Hit`、`Summary` | 等於重算的結果；檔頭的兩個摘要欄位也是 |

**第二段（載入模型時，`load_model`）**：先確認檔案和第一段讀的是同一份（長度沒變，內容雜湊重算後相同），不同就是 `Changed`；再依序：

| 種類 | 檢查 |
|---|---|
| `PredidxNotMapped`、`PredidxHash`、`LmHash`、`KnHash`、`ClassHash`、`Params`、`DemoteHash`、`ExclHash`、`UnseenCeil` | 各項綁定；這次沒有 unseen ceiling |
| `CappedEnts`、`CappedBits`、`Forced`、`Demote` | 每個讀音和 `ents` 是同一組字串，分數有限、由高到低；位元表的長度與多餘位元；強制詞剛好是帶 `ROW_FORCED` 的那些；demote 的每一列都找得到條目 |
| `IndexReadings`、`IndexEnts`、`IndexByWix` | 剛好是可列的讀音，照文字排序，插入位置正確；項目的欄位、順序、模型編號，每個讀音的詞和詞庫相同；每個項目剛好一次 |
| `OrderLen`、`ReadingOrder`、`SecondSyllable`、`FirstChars`、`Touched` | 筆數；`rx` 是照讀音嚴格遞增的完整排列；其餘等於重算的結果 |
| `SumUnits`、`SumOffsets`、`SumClass`、`SumValue` | 總和的形狀；全部是有限的數 |

`ub`、總和、封頂分數、封頂的兩張位元表、`idx_ents` 的分數、詞包列的字串與分數，以及詞包列各自該有的旗標、有哪些詞包獨有的讀音，這些**值**只在建檔時比對，載入時靠內容雜湊與兩個建法版本。

## 5. 執行時

- **載入**：檔案只開一次。記憶體優先時，兩段檢查各在一份暫時的唯讀映射（`TempMapped`）上做，做完解除，之後從同一個開著的檔經 `BlockCache` 讀；速度優先時整檔映射，常駐（`docs/spec/c-abi.md` §5.6）。載入期的整批掃描走暫時映射，不佔 `BlockCache`。每個讀這個檔的引擎多一個檔案描述元，引擎釋放時還回去。
- **來源**：`Engine::packimg_source()` 回 `mmap`（全部從檔讀）、`mixed`（詞庫段從檔讀，模型段自建）或 `text`（全部自建，或不是預設詞包）；`Engine::packimg_error()` 回沒用這個檔的原因。C ABI 不帶這兩項。
- **不成立時**：

  | 情況 | 引擎 |
  |---|---|
  | 第一段任何拒絕，含沒有檔 | 從詞包的 TSV 自建（`text`） |
  | 第二段的拒絕，`Changed` 除外；或開不了第二份暫時映射 | 詞庫段照用，模型段自建（`mixed`） |
  | `Changed`：檔案在兩段之間被就地改寫或截斷 | `load_lm` 回 `LoadFailed`。使用中的詞庫段也不可信，呼叫端要丟掉這個引擎重建；重建時雜湊不符，會走自建。macOS 上速度優先量到 `load_lm` 仍成功、輸出正確。macOS 的殼從檔案建引擎時，`load_lm` 失敗就丟掉引擎重建一次（`docs/spec/macos-shell.md` §2.1）。安裝與更新都整檔改名換掉，不就地改寫 |
  | 載入後讀檔失敗或遇到截斷 | 固定訊息的 panic，C ABI 回 `4`，不給輸出 |

- 檔案在暫時映射期間、或速度優先下任何時候被就地截斷，可能是 SIGBUS。`lexicon-core.sjlx` 與 `predidx-core.sjpi` 相同：安裝與更新都整檔改名換掉，不就地改寫（`docs/spec/models.md` §2.2）。
- **打包**：App、Windows 安裝程式與 Linux 資料套件都帶這個檔，放在 `lexicon-core.sjlx` 旁邊。三個平台都用同一個評測 CLI 建，再對成品的資料夾跑 `packimg check`；macOS 與 Windows 另外重建一次逐位元組比對，Linux 由 `packaging/linux/data-tree.sha256` 釘住。

## 6. 工具

- `shanjie-eval packimg build --lexicon DIR --packs DIR --lm FILE --out FILE`：`DIR` 要有 `lexicon-core.sjlx`（核對來源的 SHA-256）與 `predidx-core.sjpi`；預設詞包缺一個檔就失敗；詞包有 `manual` 列也失敗，檔裡沒有它的位置。用引擎自己的程式建出各張表，編碼，再讀回來逐欄位比對，分數與總和比位元，全部相同才寫檔（寫新檔再改名）。`--out` 是任何一個輸入檔就拒絕，模型旁邊的伴生檔也算；輸出檔已經在、而某個輸入資料夾列不出來時也停止。訊息只有固定檔名與種類，不帶資料夾或 `--out` 的檔名。同樣的輸入建兩次，位元組相同。
- `shanjie-eval packimg check --lexicon DIR --packs DIR --lm FILE`：照引擎正常的路載入預設詞包，`packimg_source()` 不是 `mmap` 就以狀態 1 結束並印出種類。引擎自己遇到壞檔會安靜地自建，所以各平台的打包都用它確認成品真的會用到這個檔。
- `--packimg-bin FILE`（量測用；`shanjie-replay` 與 `shanjie-eval --pred-row-dump`，要和 `--lexicon-bin`、`--predidx-bin` 一起）：指定檔案。這時任何拒絕都是失敗，包括詞包不是預設四包。每次執行都在 stderr 印 `packimg: source=…`。
- 訊息只有固定的檔名、列號與種類。

**不同平台的位元組**：總和經過 `powf`、`log10`，不同平台可能差最後一個位元，和 `predidx-core.sjpi` 相同。所以「逐位元相同」是在建檔的那台機器上成立；Linux 的資料套件在 x86_64 建一次，aarch64 也用它，那裡不保證和當場自建的最後一個位元相同。

## 7. 測試

- `core/src/packimg/tests.rs`：小詞庫與小詞包。兩臂逐欄位、逐查詢相同（在記憶體、記憶體優先、速度優先，有與沒有伴生表，以及前八位元組相同的詞超過 64 個的情況）；§4 每一條規則至少一個壞檔並斷言種類；各段邊界附近的截斷；2,000 個隨機改位元的檔，走過第一段、第二段與 `mixed`，每個限 5 秒；兩段之間就地改寫；固定輸入的映像雜湊（在 macOS 釘住）。
- `core/tests/packimg_arms.rs`：真資料。兩個只差這個檔的資料夾各建一個引擎，逐鍵比整個輸出：注音、雙拼、拼音，會意開與關，兩種設定，預測列同步與非同步，省略韻母，數字列，詞包切換，兩種載入模式；再驗壞檔、換了 demote、改了或少了詞包時，來源如實回報而輸出不變。
- `cli/tests/packimg.rs`：建檔與檢查命令，含改過一個位元組的詞包與沒有檔的資料夾都要失敗。
- `core/tests/ended_composition.rs`：詞包的詞從檔裡讀出來是複本，組字結束後不留在記憶體（`docs/spec/privacy.md` §5.2）。
- `scripts/test-predidx-mapped.sh`：`engine_share.rs` 與 `pinyin_compose.rs` 在帶這個檔的鏡像資料夾上再跑一次。

## 8. 量測

`core/examples/packimg_gate.rs`，用法在檔案開頭。同一份執行檔、兩個只差這個檔的資料夾，三臂（A 沒有、B 有、A2 和 A 相同當對照）交錯，每個數字取 5 輪的中位數。過關線在第一次量之前就寫死在工具裡（`judge`）：

| 項目 | 過關線 |
|---|---|
| 還沒釋放的 heap：載入後、打字後、`trim_memory` 後 | 各少 5.5 MiB 以上 |
| `phys_footprint`：打字後、`trim_memory` 後 | 各少 5.0 MiB 以上 |
| 常駐記憶體：三個時點 | 不增加 |
| 每鍵延遲，十種設定；`trim_memory` 後的第一鍵 | p95 增加不超過 3% 或 20 微秒（取大者），p99 不超過 10% |
| 區塊快取未命中：總數與每鍵 p95 | 不超過 1.10 倍 |
| 載入、換詞包 | 中位數不比自建慢 |

**v1.4.0 已知超線**：省略韻母（預測列開、背景預測）與雙拼（會意開、預測列關）的每鍵延遲超過上表的線。省略韻母慢在詞包層的條目逐筆讀第二音節與位置，v1.4.1 改成第二音節留在 heap、位置等條目符合才讀。

A 與 A2 的 p95 差超過 2% 或 10 微秒（取大者），或 p99 差超過 5% 或 50 微秒（取大者），那一格作廢重量一次。
