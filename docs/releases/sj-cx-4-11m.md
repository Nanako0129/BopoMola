善解的連文模型 **SJ-CX-4-11M**（統一 trigram 表，檔案 `trigram.sjt3`，`SJT30002` 無損緊湊格式；模型命名見 `docs/releases/README.md`），接替 [sj-cx-3-7.7m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-3-7.7m) 與 [sj-cx-3-950k](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-3-950k)。**自本版起聊天與書面共用這張統一連文表，原聊天專用表 `trigram-chat.sjt3` 正式退役。要和 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m) 的 `bigram.sjlm` 一起用**，放在同一個資料夾，核心會自動載入。CI 與發布版從這裡下載。**這不是輸入法的發行版，也不含語言模型本身。**

- 檔案：`trigram.sjt3`，71,963,778 bytes（68.63 MiB；相較上一版兩張表合計 51,750,792 + 9,112,172 = 60,862,964 bytes〔58.04 MiB〕增加 11,100,814 bytes〔10.59 MiB〕，同時大幅提升聊天與書面三元覆蓋率）
- SHA-256：`f4407990cd682597df2f943463134900c1d057d757a92b75b7a50bd64e2a0146`
- 綁定的模型：`sj-lm-8-18m`（`bigram.sjlm`，SHA-256 `9b7d6f95…9943606b`）。檔頭位移 `20..52` 記著模型的 SHA-256，與詞彙數一同驗證，配到別的模型會載入失敗。
- 內容（讀檔頭與建置紀錄）：詞彙 650,467、4,397,138 個兩詞前文、**11,000,000** 條三元組合（句首 `BOS` 1,800,000 條、句尾 `EOS` 1,200,000 條、句內 8,000,000 條）；插值絕對折扣 D 固定 0.75；最低計數門檻 `min_cnt = 4`，採對稱 KL 剪枝搭配同音混淆加權（`hom_alpha = 0.35`、`max_3slot`）。
- 產生：由與 `sj-lm-8-18m` 同一批 67 組公開來源計數經對稱 KL 剪枝並以 `SJT30002` 無損緊湊格式寫出。
- 量測：整組之公開集與跨版本基準結果將於 `v1.4.0` 發版說明與評測紀錄發佈。
- 授權：**CC BY-SA 4.0**（https://creativecommons.org/licenses/by-sa/4.0/ ），和 `sj-lm-8-18m` 相同：由同一批 67 組公開語料的詞頻計數而來（完整來源與署名見 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m)），完全不含原文與任何私人對話資料。

下載（一整組，5 個檔）：

```sh
gh release download sj-lm-8-18m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm
gh release download sj-wc-7-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm
gh release download sj-kn-3-650k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm
gh release download sj-cx-4-11m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm
gh release download sj-sr-11-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm
```
