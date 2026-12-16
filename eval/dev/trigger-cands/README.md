# 觸發詞輔助候選檢查集（Issue #425／#316）

本目錄存放觸發詞輔助候選（表情符號、標點名稱、顏文字）的代表檢查案例（`cases.tsv`，CC0），不納入 `shanjie-eval --dev N` 開發集前 302 列。

- **整句零變動驗收**：以 `shanjie-replay` 對 `--dev 302`、`eval/dev/user-typing.txt`、`eval/dev/user-reported.txt`（聊天／書面 × 帶／不帶 `--no-tinylm`）比較 `--trigger-cands none` 與 `--trigger-cands emoji,punct,kaomoji`，`--rowstats` 輸出須逐位元組 0 差異。
- **定位、固定性與零學習驗收**：由 `core/tests/trigger_cands.rs` 驗證注音（習慣 0／1／2 含 `shown_first` 與預測列）、雙拼與漢語拼音皆將輔助項緊接插於 `idx(trigger_word) + 1`，多類同詞固定為 `PUNCT → EMOJI → KAOMOJI`，且不寫入 `LearnStore`／`learning.tsv`。
