善解的辨類模型 **SJ-WC-7-512C**（詞類表，檔案 `classes.sjc`，`SJCL0001` 格式；模型命名見 `docs/releases/README.md`），接替 [sj-wc-6-512c](https://github.com/Nanako0129/BopoMola/releases/tag/sj-wc-6-512c)。**要和 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m) 的 `bigram.sjlm` 一起用**，放在同一個資料夾。CI 與發布版從這裡下載。**這不是輸入法的發行版，也不含語言模型本身。**

- 檔案：`classes.sjc`，8,626,526 bytes（比 `sj-wc-6-512c` 的 6,091,126 bytes 多 2,535,400 bytes，反映詞彙自 396,927 擴大至 650,467）
- SHA-256：`94f421fc602c836d9d24a44eeebde73b36bc4651d0063288734634f23418647f`
- 綁定的模型：`sj-lm-8-18m`（`bigram.sjlm`，SHA-256 `9b7d6f95…9943606b`）。檔案裡記了模型的 SHA-256，配到別的模型會載入失敗。
- 內容（讀檔頭）：512 個詞類，詞類項權重 μ = **0.65**（上一版為 0.2），詞彙 650,467；每個詞的類別、發射機率和類別接續機率都依 `sj-lm-8-18m` 同一批計數重算。
- 產生：以 `sj-lm-8-18m` 同一批 67 組來源計數重做詞類分群，並將檔頭 `μ` 權重設為 0.65（配對統一連文表與 `WORD_PEN = -0.1`、`EOS_SCALE = 1.75`）。
- 量測：未單獨拆出量測，整組之公開集與跨版本基準結果將於 `v1.4.0` 發版說明與評測紀錄發佈。
- 授權：**CC BY-SA 4.0**（https://creativecommons.org/licenses/by-sa/4.0/ ），和 `sj-lm-8-18m` 相同：由同一批 67 組公開語料的詞頻計數而來（完整來源與署名見 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m)）。
- 不含任何私人對話資料。

下載（一整組，5 個檔）：

```sh
gh release download sj-lm-8-18m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm
gh release download sj-wc-7-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm
gh release download sj-kn-3-650k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm
gh release download sj-cx-4-11m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm
gh release download sj-sr-11-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm
```
