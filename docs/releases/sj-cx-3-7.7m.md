善解的連文模型 **SJ-CX-3-7.7M**（書面設定用的 trigram 表，檔案 `trigram.sjt3`，`SJT30002` 無損緊湊格式；模型命名見 `docs/releases/README.md`），接替 [sj-cx-2-7.7m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-2-7.7m)。**要和 [sj-lm-7-9.7m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-7-9.7m) 的 `bigram.sjlm` 一起用**，放在同一個資料夾，核心會自動載入；只有書面設定用它（同時開 KN，β 0.75），聊天設定用另一張表 [sj-cx-3-950k](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-3-950k)。要讀它需要支援 `SJT30002` 的核心（PR #343 之後；舊版 App 與歷史基準重播請續用保留的 `sj-cx-2-7.7m`）。CI 與發布版從這裡下載。**這不是輸入法的發行版，也不含語言模型本身。**

- 檔案：`trigram.sjt3`，51,750,792 bytes（49.353 MiB；`sj-cx-2-7.7m` 為 133,297,536 bytes／127.122 MiB，減少 61.2%）
- SHA-256：`eb42bc3cfae7b1fc8bafef8726f2927ac75ac9d81db5005f2972570d323d147d`
- 綁定的模型：sj-lm-7-9.7m（`bigram.sjlm`，SHA-256 `e3fb6056…6148eb5a`）。檔頭位移 `20..52` 記著模型的 SHA-256，與詞彙數一同驗證，配到別的模型會載入失敗。
- 內容（與 `sj-cx-2-7.7m` 100% 數學等價）：3,584,488 個兩詞前文、7,700,964 條「前兩個詞之後接哪個詞」、詞彙 396,927；每個前文剪枝前的總次數照記；插值絕對折扣 D 固定 0.75。
- 產生：由 `sj-cx-2-7.7m` 的 `trigram.sjt3` 以本 repo 的 `python3 tools/build_trigram.py --convert-v2` 確定性無損轉為 `SJT30002`（兩層 CSR ＋ 3-byte `u24` ＋ `u8`/溢位 ＋ `deg >= 16` 預存精確 `back: f64`），不改動任何三元計數、不剪枝、不量化。
- 驗證：與 `sj-cx-2-7.7m` 在公開開發集（`dev302`、`typing76`、`user-reported`、`wikitune-clean-tw0`、`cvtune-clean-tw0`）以 Rust `shanjie-eval` 與 Python `reference/proto/lm_eval.py` 逐句對照均為 0 差異（100% 無損）；`SJT30002` 搭配惰性單設定載入（PR #343）後，書面重播之 `trigram.sjt3` 映射量自 127.1 MiB 降至 49.4 MiB。
- 授權：**CC BY-SA 4.0**（https://creativecommons.org/licenses/by-sa/4.0/ ），和 `sj-cx-2-7.7m` 完全相同：由維基百科（CC BY-SA 4.0，署名：Wikipedia contributors）與口語語料（Mozilla Common Voice 繁體中文〔CC0〕、Tatoeba 中文句子〔CC BY 2.0 FR，署名：Tatoeba contributors〕、gpt-oss-120b 產生的台灣口語合成句〔模型權重本身為 Apache-2.0〕）的詞頻計數而來，不含 g0v 與論壇資料，亦不含任何私人對話資料。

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
