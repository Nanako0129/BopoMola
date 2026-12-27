善解「語意校正」用的小型字元語言模型，會意（SJ-SR）第 11 版 **SJ-SR-11-31M**，接替 [sj-sr-10-31m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-sr-10-31m)。主要變更為升級至 **`SJTL0007` 結尾邊界格式**（重排序列尾端計入 `[EOS]` 對數似然，改善句尾／片語邊界選字）、以知識蒸餾與權重平均（soup）訓練並綁定新一組 n-gram 模型（[sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m) ＋ [sj-kn-3-650k](https://github.com/Nanako0129/BopoMola/releases/tag/sj-kn-3-650k)），以及簡化三檔融合參數。**原常談表 `colloquial.sjlm`（`sj-cl-2-69k`）自本版起正式退役，不與本模型配對。這不是輸入法的發行版。**

- 檔案：`tinylm.sjtl`，30,927,940 bytes（比上一版 `sj-sr-10-31m` 的 30,927,424 bytes 多 516 bytes，對應新增 1 列 `[EOS]` 嵌入與縮放）
- SHA-256：`b871e095a0a1aea99a9d8b86cc8a781c4539854173d5970dc0c304af3530c35b`
- 格式：**`SJTL0007`**（`docs/spec/semantic-rerank.md` §2.1），格式旗標 `flags = 3`（bit 0 `[SEP]` ＋ bit 1 `[EOS]`）、宣告前文長度 L = 62、政策鍵門檻 K = 4。內容（讀檔頭）：8 層、寬 512、8 頭、前文 64、字表 10,379 個 id（10,374 個字，加 PAD、UNK、BOS、`[SEP]` id 10,377 與 `[EOS]` id 10,378）；二維權重每列對稱 int8 加 float32 縮放，一維向量 float32。只在 n-gram 解碼出的前 8 名候選之間重排，不會產生新的文字。
- 參數數：**30,566,912**（較上一版 30,566,400 多 512，即 `[EOS]` 的 512 維共享嵌入列）：
  - 字元嵌入 10,379 × 512 = 5,314,048（輸入與輸出共用）
  - 位置嵌入 64 × 512 = 32,768
  - 每層 3,152,384 × 8 層 = 25,219,072
  - 最後的 LayerNorm 1,024
- **序列與預測列行為**：
  - 重排序列為 `[BOS] + key + candidate + [EOS]`（候選非空時），單候選上限 `ctx - 2`（62 字元），鍵截長為 `ctx - 2 - n`。
  - 預測列（`ll_pred_at`、`key_for_pred`、`key_for_pred_chain`）不附加 `[EOS]`，維持 `ctx - 1` 視窗預算以保住 `PredCache` 前綴快取穩定性。
- **綁定**：檔頭記了 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m) `bigram.sjlm`（`9b7d6f95…9943606b`）與 [sj-kn-3-650k](https://github.com/Nanako0129/BopoMola/releases/tag/sj-kn-3-650k) `kn.sjkn`（`35256dc8…8391c49b`）的 SHA-256，不符就拒絕載入。
- **融合參數（α、τ、δ）**：聊天與書面皆直接讀檔頭三組單調參數（不啟用常談表）：

| 設定 | 保守 | 標準 | 積極 |
|---|---|---|---|
| 聊天 | 1.2、2.0、0.5 | 1.4、3.0、0.0 | 1.6、3.5、0.0 |
| 書面 | 1.2、2.0、0.5 | 1.4、3.0、0.0 | 1.6、3.5、0.0 |

- **量測**：完整公開集與跨版本基準結果將於 `v1.4.0` 發版說明與評測紀錄發佈（含正式切換詞庫與五檔模型後之完整公開評估與保留集量測）。
- 授權：**CC BY-SA 4.0**（https://creativecommons.org/licenses/by-sa/4.0/ ）。訓練文字來源與 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m) 同類（中文維基百科、Mozilla Common Voice 繁中、Tatoeba 中文句子、gpt-oss-120b 台灣口語合成句、g0v Slack `#rand0m` 公開訊息、OPUS OpenSubtitles v2018 繁體字幕、台灣政府公開法規／公報與台灣公開論壇／部落格／新聞媒體文章），僅用於訓練，完全不含原文與私人對話資料。
  - OpenSubtitles 引用：P. Lison and J. Tiedemann, 2016, OpenSubtitles2016: Extracting Large Parallel Corpora from Movie and TV Subtitles, LREC 2016；http://www.opensubtitles.org/ 。
- 不含任何私人對話資料；檔案裡沒有任何訊息的文字。

下載（一整組，5 個檔）：

```sh
gh release download sj-lm-8-18m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm
gh release download sj-wc-7-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm
gh release download sj-kn-3-650k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm
gh release download sj-cx-4-11m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm
gh release download sj-sr-11-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm
```
