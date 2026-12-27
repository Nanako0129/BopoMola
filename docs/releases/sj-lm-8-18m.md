善解的通語模型 **SJ-LM-8-18M**（bigram 語言模型，檔案 `bigram.sjlm`，`SJLM0002` 格式；模型命名見 `docs/releases/README.md`），接替 [sj-lm-7-9.7m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-lm-7-9.7m)（通語 SJ-LM-7-9.7M）。**要和同一組的另外四個檔一起用**（見最後的下載）：辨類、承接、連文、會意都記了這個檔的 SHA-256，配到別的版本會載入失敗；聊天專用連文表（`trigram-chat.sjt3`）與常談表（`colloquial.sjlm`）自這一版起退役。需要 v1.4.0 起支援 `SJLM0002`、`SJTL0007` 與統一連文表的核心。CI 與發布版從這裡下載。**這不是輸入法的發行版。**

- 檔案：`bigram.sjlm`，90,452,619 bytes（比 `sj-lm-7-9.7m` 的 88,467,490 bytes 多 1,985,129 bytes）
- SHA-256：`9b7d6f95b3f10b4faf43a621e9d532b56d2f1728536e3ddc42a4200b9943606b`
- 內容（讀檔頭與建置紀錄）：`SJLM0002` 緊湊格式；詞彙 650,467、二元組合 18,000,000 條、481,011 個前文、加權 unigram 總次數 617,862,688（EOS 總次數 140,636,149）；折扣 D = 0.75；保留質量比例 86.04%（`cutoff_X = 2.9364`）。
- 和 `sj-lm-7-9.7m` 的差別：
  - 詞彙表擴大至 650,467（自 396,927），採用自建詞頻基底與還原詞庫詞表，並保留常開詞庫與動漫、資訊、迷因、美妝詞包詞進計數。
  - 二元組合條數自 9,709,510 擴增至 18,000,000 條，透過 `SJLM0002` 緊湊格式把檔案大小控制在 90.45 MB（與上一版 88.47 MB 相近），且內嵌索引表、不再需要外部 `.sjli` 側檔。
  - 語料擴充為 67 組公開來源（涵蓋中文維基百科、口語核心池、g0v `#rand0m`、OpenSubtitles v2018 繁體字幕、台灣政府公開法規／公報／新聞稿，以及台灣公開論壇、部落格與新聞媒體文章）。
  - 配合統一單表連文模型（[sj-cx-4-11m](https://github.com/Nanako0129/BopoMola/releases/tag/sj-cx-4-11m)）與新解碼權重（`λ = 0.75`、`KN β = 1.0`、`WORD_PEN = -0.1`、`EOS_SCALE = 1.75`、`CLASS_MU = 0.65`），整組之公開集與跨版本基準結果將於 `v1.4.0` 發版說明與評測紀錄發佈。
- 授權：**CC BY-SA 4.0**（https://creativecommons.org/licenses/by-sa/4.0/ ）。模型由下列 67 組公開語料的詞頻計數而來（完全不含原文與任何私人對話資料）：
  - 中文維基百科（CC BY-SA 4.0，署名：Wikipedia contributors）
  - Mozilla Common Voice 繁體中文（台灣）句子（CC0）
  - Tatoeba 中文句子（CC BY 2.0 FR，署名：Tatoeba contributors）
  - 台灣口語合成句（gpt-oss-120b 模型輸出；模型權重本身為 Apache-2.0）
  - g0v Slack `#rand0m` 頻道公開訊息（CC0）
  - OPUS OpenSubtitles v2018 繁體字幕（僅用於詞頻計數，不含原文；引用：P. Lison and J. Tiedemann, 2016, OpenSubtitles2016: Extracting Large Parallel Corpora from Movie and TV Subtitles, LREC 2016；http://www.opensubtitles.org/ ）
  - 台灣政府公開法規、公報與官方資訊（立法院公報、法務部全國法規資料庫法律與命令資料檔、政府公開資料與新聞稿；依著作權法第 9 條與政府資料開放授權條款第 1 版 https://data.gov.tw/license ）
  - 台灣公開論壇、部落格與新聞媒體文章（僅用於詞頻計數，不含原文）
  - 斷詞用的詞庫與詞包詞：小麥注音 McBopomofo（MIT）、中文維基百科與維基詞典（CC BY-SA 4.0）、Wikidata（CC0）、教育部《重編國語辭典修訂本》與《國語辭典簡編本》（CC BY-ND 3.0 臺灣，僅用於讀音依據與既有名詞詞目）、國家教育研究院與政府開放資料（政府資料開放授權條款第 1 版）
- 不含任何私人對話資料。

下載（一整組，5 個檔）：

```sh
gh release download sj-lm-8-18m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm
gh release download sj-wc-7-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm
gh release download sj-kn-3-650k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm
gh release download sj-cx-4-11m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm
gh release download sj-sr-11-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm
```
