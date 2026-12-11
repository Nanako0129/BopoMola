善解的連文模型 **SJ-CX-3-950K**（聊天設定用的 trigram 表，檔案 `trigram-chat.sjt3`，`SJT30002` 無損緊湊格式；模型命名見 `docs/releases/README.md`），接替 [sj-cx-2-950k](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-2-950k)。**要和 [sj-lm-7-9.7m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-7-9.7m) 的 `bigram.sjlm` 一起用**，放在同一個資料夾，核心會自動載入；只有聊天設定用它（同時開 KN，β 1），書面設定用另一張表 [sj-cx-3-7.7m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-3-7.7m)。要讀它需要支援 `SJT30002` 的核心（PR #343 之後；舊版 App 與歷史基準重播請續用保留的 `sj-cx-2-950k`）。CI 與發布版從這裡下載。**這不是輸入法的發行版，也不含語言模型本身。**

- 檔案：`trigram-chat.sjt3`，9,112,172 bytes（8.690 MiB；`sj-cx-2-950k` 為 15,114,784 bytes／14.415 MiB，減少 39.7%）
- SHA-256：`d7f992acad76adcc828043d8e5c7423503cc10954147e2c9b6fe014362137fd7`
- 綁定的模型：sj-lm-7-9.7m（`bigram.sjlm`，SHA-256 `e3fb6056…6148eb5a`）。檔頭位移 `20..52` 記著模型的 SHA-256，與詞彙數一同驗證，配到別的模型會載入失敗。
- 內容（與 `sj-cx-2-950k` 100% 數學等價）：375,736 個兩詞前文、950,000 條「前兩個詞之後接哪個詞」、詞彙 396,927；每個前文剪枝前的總次數照記；插值絕對折扣 D 固定 0.75。
- 產生：由 `sj-cx-2-950k` 的 `trigram-chat.sjt3` 以本 repo 的 `python3 tools/build_trigram.py --convert-v2` 確定性無損轉為 `SJT30002`（兩層 CSR ＋ 3-byte `u24` ＋ `u8`/溢位 ＋ `deg >= 16` 預存精確 `back: f64`），不改動任何三元計數、不剪枝、不量化。
- 驗證：與 `sj-cx-2-950k` 在公開開發集（`dev302`、`typing76`、`user-reported`、`wikitune-clean-tw0`、`cvtune-clean-tw0`）以 Rust `shanjie-eval` 與 Python `reference/proto/lm_eval.py` 逐句對照均為 0 差異（100% 無損）；搭配惰性單設定載入（PR #343）後，聊天模式只映射本表（約 8.7 MiB）而不映射書面表。
- 授權：**CC BY-SA 4.0**（https://creativecommons.org/licenses/by-sa/4.0/ ），和 `sj-cx-2-950k` 及 `sj-lm-7-9.7m` 相同：由同一批語料的詞頻計數而來，來源有維基百科 20 萬篇條目（CC BY-SA 4.0，署名：Wikipedia contributors）、Mozilla Common Voice 繁體中文（CC0）、Tatoeba 中文句子（CC BY 2.0 FR，署名：Tatoeba contributors）、台灣口語合成句（gpt-oss-120b 的模型輸出；權重本身為 Apache-2.0）、g0v Slack `#rand0m` 頻道的公開訊息（CC0）、台灣公開論壇公開看板的文章與推文（只用於詞頻計數，不含原文）。不含任何私人對話資料。

下載（一整組）：

```sh
gh release download sj-lm-7-9.7m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm
gh release download sj-wc-6-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm
gh release download sj-kn-2-397k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm
gh release download sj-cx-3-7.7m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm
gh release download sj-cx-3-950k -R Nanako0129/BopoMola -p trigram-chat.sjt3 -D data/lm
gh release download sj-sr-10-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm
gh release download sj-cl-2-69k -R Nanako0129/BopoMola -p colloquial.sjlm -p colloquial-attribution.tsv -D data/lm
```
