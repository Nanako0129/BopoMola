善解的承接模型 **SJ-KN-3-650K**（Kneser–Ney 側檔，檔案 `kn.sjkn`，`SJKN0002` 格式；模型命名見 `docs/releases/README.md`），接替 [sj-kn-2-397k](https://github.com/Nanako0129/BopoMola/releases/tag/sj-kn-2-397k)。**要和 [sj-lm-8-18m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-8-18m) 的 `bigram.sjlm` 一起用**，放在同一個資料夾，核心會自動載入。CI 與發布版從這裡下載。**這不是輸入法的發行版，也不含語言模型本身。**

- 檔案：`kn.sjkn`，2,601,932 bytes（比 `sj-kn-2-397k` 的 1,587,772 bytes 多 1,014,160 bytes）
- SHA-256：`35256dc82134403ed77d51421cc3872ab0664a44175d93ab7473e68c8391c49b`
- 綁定的模型：`sj-lm-8-18m`（`bigram.sjlm`，SHA-256 `9b7d6f95…9943606b`）。檔頭記了模型的 SHA-256，配到別的模型會載入失敗。
- 內容（讀檔頭）：詞彙 650,467 個；每個詞「前面接過幾種不同的詞」（接續次數，θ = 1）；β = **1.0**；異體類去重後的接續次數總和 ΣN′ = **89,585,403**（上一版 `sj-kn-2-397k` 為 46,087,912）。
- **聊天與書面統一使用 β = 1.0**：自本版起 `FORMAL_KN_BETA` 亦調整為 1.0（與聊天設定一致，見 `core/src/lm.rs`）。
- 產生：以 `sj-lm-8-18m` 同一批計數與最終模型由 `kn_cont.py --theta 1 --beta 1` 產生；格式見 `docs/spec/models.md` §3.3。
- 量測：整組之公開集與跨版本基準結果將於 `v1.4.0` 發版說明與評測紀錄發佈。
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
