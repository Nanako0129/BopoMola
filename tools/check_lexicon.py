#!/usr/bin/env python3
"""Health check of the shipped lexicon and packs (docs/spec/lexicon-and-packs.md §1.6).

    python3 tools/check_lexicon.py [checkout]             print the report (default: the repository this file is in), exit 0
    python3 tools/check_lexicon.py --check [checkout]     the same, exit 1 when there is an error
    python3 tools/check_lexicon.py --strict [checkout]    the same, exit 1 when there is an error or a warning
    --full                                                list every warning and note, not the first few of each kind

It reads the base, the three core layers and every data/packs/*-add.tsv, and changes nothing.

Errors (the row is wrong, or a common word became hard to type):
  format       wrong number of fields, an empty reading, word or tag, a `colloq` row in a pack, or a missing file
  score        not a finite plain ASCII number (rejects underscores, full-width digits and surrounding spaces like Rust `f64`)
  syllable     not a Bopomofo syllable
  length       a word of Chinese characters with another number of syllables than characters
  duplicate    the same (reading, word) twice in a file, in two core layers, in a pack and a core layer, or in two packs when either row is
               tagged `manual`. Two packs may share an ordinary row: the engine keeps the first. Core `colloq` rows are kept apart by the
               engine and are not compared.
  orphan       a syllable with a tone that no single character of the core lexicon has: nobody types it for the characters of this word
  common-char  a character of COMMON_CHARS is not on the first page (PAGE_SIZE) of its main reading
  common-word  a word of COMMON_WORDS is not in the base, or scores below its two characters one by one
Warnings (a person has to look: the word may be wrong, or the character may lack a reading):
  reading      a character is read here in a way none of its single-character entries has. Neutral tones, the tone sandhi of 一 and 不 and
               the `colloq` rows are left out.
Notes (expected, counted to see them move):
  neutral      a neutral-tone syllable that no single character has; most neutral tones exist only inside words
  no-entry     a character without any single-character entry (Japanese forms in names)
  symbol       an emoji or symbol whose length is not its number of syllables; the engine skips these rows
The last table counts the two-character entries of each file and tag by score.
"""

from __future__ import annotations

import argparse
import collections
import gc
import math
import pathlib
import re
import sys
from typing import NamedTuple

BASE = "data/lexicon/bopomola-data.txt"
LAYERS = ("data/lexicon/overlay-add.tsv", "data/lexicon/sandhi-add.tsv", "data/lexicon/names-add.tsv")  # in the order the engine loads them
PACKS = "data/packs/*-add.tsv"
PAGE_SIZE = 9  # candidates on a page (docs/spec/keys-and-composition.md)
BANDS = (-5.0, -6.0, -7.0, -8.0, -9.0)  # the lower edges of the score bands of the last table
SHOWN = 10  # findings of a kind that are listed without --full
ERROR, WARNING, NOTE = "error", "warning", "note"

# A syllable: an initial with the finals it takes, and a tone mark at the end (none for the first tone). ㄧㄜ is in no dictionary; it is how
# 玩意兒 is said. ㄅㄧㄤ, ㄈㄧㄠ and the like are allowed: which syllables are in use is the business of `orphan`.
SYLLABLE = re.compile(
    "(?:[ㄓㄔㄕㄖㄗㄘㄙㄝㄦ]"
    "|[ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄓㄔㄕㄖㄗㄘㄙ]?[ㄚㄛㄜㄞㄟㄠㄡㄢㄣㄤㄥ]"
    "|[ㄅㄆㄇㄈㄉㄊㄋㄌㄐㄑㄒ]?ㄧ[ㄚㄛㄜㄝㄞㄠㄡㄢㄣㄤㄥ]?"
    "|[ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄓㄔㄕㄖㄗㄘㄙ]?ㄨ[ㄚㄛㄞㄟㄢㄣㄤㄥ]?"
    "|[ㄋㄌㄐㄑㄒ]?ㄩ[ㄝㄢㄣㄥ]?)[ˊˇˋ˙]?")
BOPOMOFO_SYMBOL = re.compile("[ㄅ-ㄩˊˇˋ˙]")
NEUTRAL = "˙"
SANDHI = {"一": ("ㄧ", "ㄧˊ", "ㄧˋ"), "不": ("ㄅㄨˋ", "ㄅㄨˊ")}

# The 500 characters with the highest scores in the base of January 2027, under the reading that has the score (了 and 意: put right by hand), and
# its 500 highest two-character words. They are written down and not worked out from the file: a character that lost its score would otherwise
# leave the list with it.
COMMON_CHARS = """
    ㄅㄚ=吧八 ㄅㄚˇ=把 ㄅㄞˊ=白 ㄅㄟˋ=被 ㄅㄠ=包 ㄅㄠˇ=寶 ㄅㄠˋ=報 ㄅㄢ=班 ㄅㄢˇ=版 ㄅㄢˋ=辦半 ㄅㄣˇ=本 ㄅㄤ=幫 ㄅㄤˋ=棒 ㄅㄧˇ=比筆 ㄅㄧˋ=必
    ㄅㄧㄝˊ=別 ㄅㄧㄠˇ=表 ㄅㄧㄢ=邊 ㄅㄧㄢˋ=變便 ㄅㄧㄥˋ=並病 ㄅㄨˇ=補 ㄅㄨˋ=不部 ㄆㄚˋ=怕 ㄆㄞ=拍 ㄆㄞˊ=排 ㄆㄞˋ=派 ㄆㄟˋ=配 ㄆㄠˇ=跑 ㄆㄧㄠˋ=票
    ㄆㄧㄢ=篇 ㄆㄧㄢˋ=片 ㄇㄚ=媽 ㄇㄚˇ=馬 ㄇㄚˊ=嘛 ㄇㄚ˙=嗎 ㄇㄞˇ=買 ㄇㄞˋ=賣 ㄇㄟˇ=每美 ㄇㄟˊ=沒 ㄇㄠ=貓 ㄇㄡˇ=某 ㄇㄢˇ=滿 ㄇㄢˊ=蠻 ㄇㄢˋ=慢
    ㄇㄣˊ=們門 ㄇㄤˊ=忙 ㄇㄥˋ=夢 ㄇㄧˇ=米 ㄇㄧㄠˇ=秒 ㄇㄧㄢˇ=免 ㄇㄧㄢˋ=面 ㄇㄧㄥˊ=名明 ㄇㄧㄥˋ=命 ㄈㄚ=發 ㄈㄚˇ=法 ㄈㄟ=非飛 ㄈㄟˋ=費 ㄈㄣ=分
    ㄈㄤ=方 ㄈㄤˋ=放 ㄈㄥ=風 ㄈㄨˋ=付 ㄉㄚˇ=打 ㄉㄚˊ=達 ㄉㄚˋ=大 ㄉㄜˊ=得德 ㄉㄜ˙=的 ㄉㄞˋ=帶待代戴 ㄉㄠˇ=島 ㄉㄠˋ=到道 ㄉㄡ=都 ㄉㄢ=單 ㄉㄢˋ=但
    ㄉㄤ=當 ㄉㄥˇ=等 ㄉㄧ=低 ㄉㄧˋ=第地 ㄉㄧㄠˋ=掉 ㄉㄧㄢˇ=點 ㄉㄧㄢˋ=店電 ㄉㄧㄥˋ=訂 ㄉㄨˊ=讀 ㄉㄨˋ=度 ㄉㄨㄛ=多 ㄉㄨㄟˋ=對隊 ㄉㄨㄢˋ=段 ㄉㄨㄥ=東
    ㄉㄨㄥˇ=懂 ㄉㄨㄥˋ=動 ㄊㄚ=他她它牠 ㄊㄚˇ=塔 ㄊㄜˋ=特 ㄊㄞˊ=台 ㄊㄞˋ=太 ㄊㄡ=偷 ㄊㄡˊ=頭投 ㄊㄢˊ=談 ㄊㄧˊ=提 ㄊㄧˋ=替 ㄊㄧㄠ=挑 ㄊㄧㄠˊ=條
    ㄊㄧㄠˋ=跳 ㄊㄧㄢ=天 ㄊㄧㄥ=聽 ㄊㄧㄥˇ=挺 ㄊㄧㄥˊ=停 ㄊㄨˊ=圖 ㄊㄨㄟ=推 ㄊㄨㄢˊ=團 ㄊㄨㄥˊ=同 ㄊㄨㄥˋ=痛 ㄋㄚˇ=哪 ㄋㄚˊ=拿 ㄋㄚˋ=那 ㄋㄜ˙=呢
    ㄋㄟˋ=內 ㄋㄢˊ=男難南 ㄋㄥˊ=能 ㄋㄧˇ=你妳 ㄋㄧㄢˊ=年 ㄋㄧㄣˊ=您 ㄋㄩˇ=女 ㄌㄚ=啦拉 ㄌㄜ˙=了 ㄌㄞˊ=來 ㄌㄟˋ=類 ㄌㄠˇ=老 ㄌㄡˊ=樓 ㄌㄢˋ=爛
    ㄌㄥˇ=冷 ㄌㄧˇ=裡李里 ㄌㄧˊ=離 ㄌㄧˋ=力 ㄌㄧㄝˋ=列 ㄌㄧㄠˊ=聊 ㄌㄧㄡˊ=留 ㄌㄧㄡˋ=六 ㄌㄧㄢˇ=臉 ㄌㄧㄢˊ=連 ㄌㄧㄢˋ=練 ㄌㄧㄣˊ=林 ㄌㄧㄤˇ=兩
    ㄌㄧㄥˇ=領 ㄌㄧㄥˋ=另令 ㄌㄨˋ=路 ㄌㄨㄛ=囉 ㄌㄨㄛˊ=羅 ㄌㄨㄥˊ=龍 ㄍㄜ=哥歌 ㄍㄜˊ=格 ㄍㄜˋ=個各 ㄍㄞ=該 ㄍㄞˇ=改 ㄍㄟˇ=給 ㄍㄠ=高 ㄍㄠˇ=搞
    ㄍㄡˇ=狗 ㄍㄡˋ=夠 ㄍㄢˇ=感 ㄍㄢˋ=幹 ㄍㄣ=跟 ㄍㄤ=剛 ㄍㄥˋ=更 ㄍㄨㄛˊ=國 ㄍㄨㄛˋ=過 ㄍㄨㄞˋ=怪 ㄍㄨㄟˋ=貴 ㄍㄨㄢ=關 ㄍㄨㄢˇ=管 ㄍㄨㄤ=光
    ㄍㄨㄥˋ=共 ㄎㄚˇ=卡 ㄎㄜ=科 ㄎㄜˇ=可 ㄎㄜˋ=課克 ㄎㄞ=開 ㄎㄠˇ=考 ㄎㄠˋ=靠 ㄎㄡˇ=口 ㄎㄢˋ=看 ㄎㄨ=哭 ㄎㄨㄞˋ=快 ㄎㄨㄢˇ=款 ㄏㄜ=喝 ㄏㄜˊ=和
    ㄏㄞ=嗨 ㄏㄞˇ=海 ㄏㄟ=嘿黑 ㄏㄠˇ=好 ㄏㄠˋ=號 ㄏㄡ=齁 ㄏㄡˋ=後 ㄏㄣˇ=很 ㄏㄨㄚ=花 ㄏㄨㄚˋ=話畫 ㄏㄨㄛˊ=活 ㄏㄨㄛˋ=或獲 ㄏㄨㄟˊ=回 ㄏㄨㄟˋ=會
    ㄏㄨㄢˊ=還 ㄏㄨㄢˋ=換 ㄏㄨㄤˊ=黃 ㄏㄨㄥˊ=紅 ㄐㄧ=機 ㄐㄧˇ=幾 ㄐㄧˊ=及即集級 ㄐㄧˋ=季暨 ㄐㄧㄚ=家加 ㄐㄧㄚˇ=假 ㄐㄧㄝ=皆接 ㄐㄧㄝˋ=借屆 ㄐㄧㄠ=交
    ㄐㄧㄠˇ=腳 ㄐㄧㄠˋ=叫較教 ㄐㄧㄡˇ=酒 ㄐㄧㄡˋ=就舊救 ㄐㄧㄢ=間 ㄐㄧㄢˋ=件見 ㄐㄧㄣ=今金 ㄐㄧㄣˇ=僅 ㄐㄧㄣˋ=近進 ㄐㄧㄤ=將 ㄐㄧㄤˇ=講獎 ㄐㄧㄥ=經
    ㄐㄧㄥˋ=竟 ㄐㄩˊ=局 ㄐㄩˋ=具據 ㄐㄩㄣ=均 ㄑㄧ=七 ㄑㄧˇ=起 ㄑㄧˊ=其期 ㄑㄧㄝˇ=且 ㄑㄧㄡˊ=球求 ㄑㄧㄢˊ=前錢 ㄑㄧㄤ=槍 ㄑㄧㄤˊ=強 ㄑㄧㄥˇ=請
    ㄑㄩ=區 ㄑㄩˋ=去 ㄑㄩㄝˋ=卻 ㄑㄩㄢˊ=全 ㄒㄧ=西 ㄒㄧㄚˋ=下 ㄒㄧㄝ=些 ㄒㄧㄝˇ=寫 ㄒㄧㄝˋ=謝 ㄒㄧㄠˇ=小 ㄒㄧㄠˋ=笑 ㄒㄧㄡ=修 ㄒㄧㄢ=先
    ㄒㄧㄢˋ=線縣現 ㄒㄧㄣ=新心 ㄒㄧㄣˋ=信 ㄒㄧㄤˇ=想 ㄒㄧㄤˋ=像向項 ㄒㄧㄥˊ=型行 ㄒㄧㄥˋ=性 ㄒㄩ=需須 ㄒㄩㄝˊ=學 ㄒㄩㄢˇ=選 ㄒㄩㄣˋ=訊 ㄓ=之支
    ㄓˇ=只指 ㄓˊ=值 ㄓˋ=至 ㄓㄜˇ=者 ㄓㄜˋ=這 ㄓㄜ˙=著 ㄓㄠˇ=找 ㄓㄠˋ=照 ㄓㄡ=周 ㄓㄢˋ=站戰 ㄓㄣ=真 ㄓㄤ=張 ㄓㄥˇ=整 ㄓㄥˋ=正 ㄓㄨˇ=主
    ㄓㄨˋ=住 ㄓㄨㄚ=抓 ㄓㄨㄟ=追 ㄓㄨㄢˇ=轉 ㄓㄨㄤ=裝 ㄓㄨㄥ=中 ㄓㄨㄥˇ=種 ㄔ=吃 ㄔㄚ=差 ㄔㄚˊ=查 ㄔㄜ=車 ㄔㄠ=超 ㄔㄡ=抽 ㄔㄣˊ=陳 ㄔㄤˇ=場廠
    ㄔㄤˊ=長常 ㄔㄤˋ=唱 ㄔㄥ=稱 ㄔㄥˊ=成城 ㄔㄨ=出 ㄔㄨˊ=除 ㄔㄨˋ=處 ㄔㄨㄢ=穿 ㄔㄨㄢˊ=傳船 ㄕˇ=使 ㄕˊ=時十 ㄕˋ=是事式 ㄕㄚ=殺 ㄕㄜˋ=設 ㄕㄟˊ=誰
    ㄕㄠˇ=少 ㄕㄡ=收 ㄕㄡˇ=手首 ㄕㄡˋ=受 ㄕㄢ=山 ㄕㄣ=深 ㄕㄣˊ=神 ㄕㄤˋ=上 ㄕㄥ=生聲 ㄕㄥˇ=省 ㄕㄨ=書 ㄕㄨˇ=屬 ㄕㄨˋ=數 ㄕㄨㄚ=刷 ㄕㄨㄛ=說
    ㄕㄨㄟˇ=水 ㄕㄨㄟˋ=睡 ㄕㄨㄤ=雙 ㄖˋ=日 ㄖㄜˋ=熱 ㄖㄣˊ=人 ㄖㄣˋ=任 ㄖㄤˋ=讓 ㄖㄥˊ=仍 ㄖㄨˊ=如 ㄖㄨㄛˋ=若 ㄗˇ=子 ㄗˋ=自字 ㄗㄜˊ=則
    ㄗㄞˋ=在再 ㄗㄠ=遭 ㄗㄠˇ=早 ㄗㄡˇ=走 ㄗㄨˇ=組 ㄗㄨㄛˋ=做作坐座 ㄗㄨㄟˋ=最 ㄗㄨㄥˇ=總 ㄘˇ=此 ㄘˋ=次 ㄘㄞˇ=採 ㄘㄞˊ=才 ㄘㄨㄛˋ=錯 ㄘㄨㄣ=村
    ㄘㄨㄥˊ=從 ㄙ=斯 ㄙˇ=死 ㄙˋ=四 ㄙㄢ=三 ㄙㄨㄛˇ=所 ㄙㄨㄟ=雖 ㄙㄨㄟˋ=歲 ㄙㄨㄢˋ=算 ㄙㄨㄥˋ=送 ㄚ=啊阿 ㄛ=喔 ㄜˊ=哦 ㄞˇ=欸 ㄞˋ=愛 ㄢ=安
    ㄢˋ=案按 ㄣ˙=嗯 ㄦˇ=爾 ㄦˊ=而 ㄦˋ=二 ㄧ=一依 ㄧˇ=以已 ㄧˋ=亦億 ㄧㄚ=呀 ㄧㄝˇ=也 ㄧㄝˊ=耶 ㄧㄠˋ=要藥 ㄧㄡˇ=有 ㄧㄡˊ=由油 ㄧㄡˋ=又 ㄧㄣ=因
    ㄧㄥ=應 ㄧㄥˊ=贏 ㄨˇ=五 ㄨˊ=無吳 ㄨㄛˇ=我 ㄨㄞˋ=外 ㄨㄟˊ=為 ㄨㄟˋ=未位喂 ㄨㄢˇ=晚 ㄨㄢˊ=玩完 ㄨㄢˋ=萬 ㄨㄣˊ=文 ㄨㄣˋ=問 ㄨㄤˇ=往網
    ㄨㄤˊ=王 ㄩˇ=與噢 ㄩˊ=於魚逾 ㄩㄝ=約 ㄩㄝˋ=月越 ㄩㄢˇ=遠 ㄩㄢˊ=元原 ㄩㄣˊ=雲 ㄩㄥˋ=用
"""
COMMON_WORDS = """
    一下 一些 一個 一切 一定 一樣 一次 一直 一般 一起 一點 上的 不到 不同 不是 不會 不用 不能 不要 不過 世界 並且 中國
    中心 中的 主要 之一 之前 之外 之後 之間 也是 也會 也有 也許 了解 事件 事情 事項 人員 人類 什麼 今天 今年 今晚 他們
    他是 他的 代表 以上 以下 以前 以及 以後 任何 任務 企業 但是 位於 位置 作品 作業 作為 你們 你想 你是 你會 你的 你要
    使用 來了 來自 來說 例如 保護 個人 健康 像是 價格 先生 內容 全球 全部 公司 公開 其中 其他 其實 出來 出現 分享 分析
    分鐘 別人 利用 到了 到底 則是 剛剛 功能 加上 加入 加班 努力 包含 包括 午餐 協助 卡住 即使 原因 去年 參加 參與 取得
    受到 另外 只是 只有 只能 只要 可以 可是 可能 台北 台灣 各種 合作 同意 同時 咖啡 品牌 哪裡 商品 問題 喜歡 單位 回來
    回家 因此 因為 國家 國際 團隊 地區 地方 執行 報告 報導 增加 壓力 外送 多少 大家 天氣 太多 女人 她的 好了 好像 好吧
    好的 如何 如果 如此 委員 媽媽 孩子 學校 學生 學習 安全 完全 完成 家人 家庭 寵物 專業 對於 導致 小孩 小時 就像 就是
    就會 就能 屬於 工作 工具 已經 市場 希望 幫助 幫忙 平台 廣告 建立 建議 強調 影片 影響 很多 後來 得到 心情 必須 快點
    怎樣 怎麼 情況 想要 意見 感情 感覺 感謝 應該 成功 成為 成立 成長 我也 我們 我在 我就 我想 我是 我會 我的 我要 或是
    或者 或許 所以 所有 手機 才能 找到 技術 投資 持續 指出 挑戰 捷運 接受 推出 推動 推薦 提供 提出 提升 提醒 搬家 搭配
    擁有 支持 改善 改變 政府 政策 故事 效果 教育 整個 文化 文章 新聞 方便 方式 方法 方面 日本 明天 昨天 是否 是在 是我
    時候 時間 晚餐 更多 最後 最近 會議 有些 有人 有關 有點 朋友 服務 期待 期間 未來 東西 根據 根本 業務 業者 模式 機會
    檢查 歡迎 正在 正式 此外 歷史 每天 每次 比較 民眾 決定 沒有 活動 減少 測試 湯姆 準備 為了 無法 然後 然而 照片 父親
    爸爸 特別 狀況 獲得 玩家 現在 現場 環境 甚至 生活 產品 產業 產生 由於 申請 當時 當然 疫情 發展 發現 發生 的事 的話
    目前 目標 直接 相信 相當 相關 看到 看看 真是 真的 知道 研究 社會 科技 空間 突然 第一 第二 等等 管理 系列 系統 終於
    結束 結果 給你 給我 經濟 經過 經驗 網站 網路 總是 繼續 美元 美國 老師 而且 而已 而是 聲音 聽說 肯定 能力 能夠 自己
    至少 至於 萬元 處理 行動 行為 表現 表示 裡的 裡面 要是 要求 規劃 規定 覺得 角色 解決 計劃 計畫 訊息 討論 訓練 記得
    記者 設定 設計 許多 認為 說明 課程 調整 調查 請假 請問 謝謝 變成 讓人 讓你 讓我 負責 資料 資訊 起來 超過 身體 辦法
    辦理 透過 這些 這個 這是 這樣 這次 這種 這裡 這麼 通過 造成 進入 進行 遇到 遊戲 運動 過去 過程 適合 選擇 避免 還在
    還是 還有 還要 那些 那個 那是 那種 那麼 部分 都是 都會 都有 配合 醫生 醫院 重要 重點 針對 開始 閱讀 關係 關於 除了
    隨著 雖然 離開 電影 電腦 電話 需求 需要 非常 面對 音樂 顯示 風險 香港 馬上 體驗 麻煩
"""


class Row(NamedTuple):
    line: int
    reading: str
    word: str
    score: float
    tag: str

    @property
    def syllables(self) -> list[str]:  # worked out when asked for: a list for each of 900,000 rows takes half a gigabyte
        return self.reading.split("-")


class Finding(NamedTuple):
    severity: str
    kind: str
    path: str
    line: int  # 0: the file as a whole
    text: str

    def __str__(self) -> str:
        return f"{self.path}:{self.line}: {self.kind}: {self.text}" if self.line else f"{self.path}: {self.kind}: {self.text}"


def common_chars(text: str = COMMON_CHARS) -> dict[str, str]:
    """{character: main reading} of a table written as `reading=characters`."""
    return {c: reading for reading, chars in (item.split("=") for item in text.split()) for c in chars}


def is_han(c: str) -> bool:
    return "\u4e00" <= c <= "\u9fff" or "\u3400" <= c <= "\u4dbf" or "\U00020000" <= c <= "\U0003ffff" or "\uf900" <= c <= "\ufaff" or c == "〇"


class Lexicon:
    def __init__(self, root: pathlib.Path, chars: dict[str, str] | None = None, words: list[str] | None = None) -> None:
        self.findings: list[Finding] = []
        self.chars = common_chars() if chars is None else chars
        self.words = COMMON_WORDS.split() if words is None else words
        packs = sorted(p.relative_to(root).as_posix() for p in root.glob(PACKS))
        if not packs:
            self.add(ERROR, "format", PACKS, 0, "no such file")
        self.rows = {path: self.read(root, path) for path in (BASE, *LAYERS, *packs)}
        # {character: {reading: best score}} of the single-character entries of the core lexicon
        self.single: dict[str, dict[str, float]] = collections.defaultdict(dict)
        self.by_reading: dict[str, list[tuple[float, str]]] = collections.defaultdict(list)
        for path in (BASE, *LAYERS):
            for row in self.rows[path]:
                if row.tag != "colloq" and len(row.word) == 1 and "-" not in (reading := row.reading):
                    self.single[row.word][reading] = max(row.score, self.single[row.word].get(reading, -math.inf))
                    self.by_reading[reading].append((row.score, row.word))
        self.check_rows()
        self.check_duplicates()
        self.check_readings()
        self.check_common_chars()
        self.check_common_words()

    def add(self, severity: str, kind: str, path: str, line: int, text: str) -> None:
        self.findings.append(Finding(severity, kind, path, line, text))

    def read(self, root: pathlib.Path, path: str) -> list[Row]:
        """The rows of a file that can be read; the others are errors. The base has comments and symbol keys (`_…`), the layers have neither."""
        try:
            text = (root / path).read_bytes().decode("utf-8")  # as it is: read_text would hide a \r
        except (OSError, UnicodeDecodeError) as exc:
            self.add(ERROR, "format", path, 0, f"cannot be read ({type(exc).__name__})")
            return []
        base = path == BASE
        separator, fields = (" ", 3) if base else ("\t", 4)
        rows = []
        for number, line in enumerate(text.removesuffix("\n").split("\n"), 1):
            if base and line[:1] in ("#", "_"):
                continue
            parts = line.split(separator)
            if len(parts) != fields or "" in parts or line != line.strip():
                self.add(ERROR, "format", path, number, f"expected {fields} fields, none of them empty: {line!r}")
                continue
            try:
                raw = parts[2]
                plain = raw.isascii() and "_" not in raw and raw == raw.strip()
                score = float(raw) if plain else math.nan
            except ValueError:
                score = math.nan
            if not math.isfinite(score):
                self.add(ERROR, "score", path, number, f"{parts[2]!r} is not a finite number: {parts[0]} {parts[1]}")
                continue
            rows.append(Row(number, parts[0], parts[1], score, "base" if base else sys.intern(parts[3])))
        return rows

    def check_rows(self) -> None:
        good: set[str] = set()
        for path, rows in self.rows.items():
            for row in rows:
                syllables = row.syllables
                if not good.issuperset(syllables):
                    good.update(s for s in syllables if SYLLABLE.fullmatch(s))
                    bad = [s for s in syllables if s not in good]
                    # ㄅ and ˊ by themselves are the entries that type the symbol itself
                    if bad and not (row.reading == row.word and BOPOMOFO_SYMBOL.fullmatch(row.word)):
                        self.add(ERROR, "syllable", path, row.line, f"{' '.join(map(repr, bad))} is not a syllable: {describe(row)}")
                if len(row.word) != len(syllables):
                    severity, kind = (ERROR, "length") if any(map(is_han, row.word)) else (NOTE, "symbol")
                    self.add(severity, kind, path, row.line, f"{len(row.word)} characters, {len(syllables)} syllables: {describe(row)}")

    def check_duplicates(self) -> None:
        core: dict[str, dict[tuple[str, str], int]] = {}  # {file: {(reading, word): line}}
        pack_first: dict[tuple[str, str], tuple[str, int]] = {}  # {(reading, word): (first pack, line)}
        pack_manual: dict[tuple[str, str], tuple[str, int]] = {}  # {(reading, word): (first manual pack, line)}
        for path, rows in self.rows.items():
            is_core = path == BASE or path in LAYERS
            own: dict[tuple[str, str], int] = {}
            for row in rows:
                if row.tag == "colloq":
                    if not is_core:
                        self.add(ERROR, "format", path, row.line, f"colloq rows are not allowed in a pack: {describe(row)}")
                    continue
                key = (row.reading, row.word)
                first = next((f"{where}:{seen[key]}" for where, seen in core.items() if key in seen), None) if core else None
                if first or key in own:
                    self.add(ERROR, "duplicate", path, row.line, f"{describe(row)} is also {first or f'{path}:{own[key]}'}")
                else:
                    own[key] = row.line
                    if not is_core:
                        conflict = pack_first.get(key) if row.tag == "manual" else pack_manual.get(key)
                        if conflict is not None:
                            self.add(ERROR, "duplicate", path, row.line, f"{describe(row)} is also {conflict[0]}:{conflict[1]} (manual rows are not deduplicated across packs)")
                        pack_first.setdefault(key, (path, row.line))
                        if row.tag == "manual":
                            pack_manual.setdefault(key, (path, row.line))
            if is_core:
                core[path] = own

    def check_readings(self) -> None:
        typed = self.by_reading.keys()
        entries = {c + s for c, readings in self.single.items() for s in readings}
        found = []
        for path, rows in self.rows.items():
            for row in rows:
                syllables = row.syllables
                if entries.issuperset(map(str.__add__, row.word, syllables)) and len(row.word) == len(syllables):
                    continue  # nearly every row: each character has an entry with the syllable it has here
                if not typed >= set(syllables):
                    lost = [s for s in dict.fromkeys(syllables) if s not in typed and SYLLABLE.fullmatch(s)]
                    for severity, kind, some in ((ERROR, "orphan", [s for s in lost if not s.endswith(NEUTRAL)]),
                                                 (NOTE, "neutral", [s for s in lost if s.endswith(NEUTRAL)])):
                        if some:
                            found.append((severity, kind, path, row, f"no single character is read {' '.join(some)}"))
                if row.tag == "colloq" or len(row.word) != len(syllables) or len(row.word) == 1:
                    continue
                for c, s in dict.fromkeys(zip(row.word, syllables)):
                    have = self.single.get(c, ())
                    if s in have or s not in typed or s.endswith(NEUTRAL) or s in SANDHI.get(c, ()) or not is_han(c):
                        continue
                    if have:
                        found.append((WARNING, "reading", path, row, f"{c} is read {s} here, by itself {' '.join(sorted(have))}"))
                    else:
                        found.append((NOTE, "no-entry", path, row, f"{c} has no entry of its own"))
        # What else the word is listed under, for the two kinds that someone has to decide about
        others: dict[str, list[tuple[float, str, int, str]]] = {row.word: [] for _, kind, _, row, _ in found if kind in ("orphan", "reading")}
        for path, rows in self.rows.items():
            for row in rows:
                if row.word in others:
                    others[row.word].append((row.score, path, row.line, describe(row)))
        for severity, kind, path, row, text in found:
            rest = [o for o in others.get(row.word, ()) if (o[1], o[2]) != (path, row.line)] if kind in ("orphan", "reading") else []
            also = "".join(f"; also {o[1]}:{o[2]} {o[3]}" for o in rest)
            self.add(severity, kind, path, row.line, f"{text}: {describe(row)}{also}")

    def check_common_chars(self) -> None:
        for c, reading in self.chars.items():
            words = [w for _, w in sorted(self.by_reading.get(reading, ()), key=lambda e: -e[0])]  # stable: equal scores stay in file order
            if c not in words:
                self.add(ERROR, "common-char", BASE, 0, f"{c} has no entry under its main reading {reading}")
            elif (rank := words.index(c) + 1) > PAGE_SIZE:
                self.add(ERROR, "common-char", BASE, 0, f"{c} is number {rank} of {reading}, not on the first page ({''.join(words[:PAGE_SIZE])})")

    def check_common_words(self) -> None:
        wanted = set(self.words)
        listed: dict[str, list[Row]] = collections.defaultdict(list)
        alone: dict[tuple[str, str], float] = {}
        for row in self.rows[BASE]:
            if row.word in wanted:
                listed[row.word].append(row)
            elif len(row.word) == 1:
                alone[row.word, row.reading] = row.score
        for word in self.words:
            if word not in listed:
                self.add(ERROR, "common-word", BASE, 0, f"{word} is not in the base")
                continue
            # the best row whose characters can be typed one by one under the same reading (a neutral tone often cannot)
            best = max((r for r in listed[word] if all(k in alone for k in zip(word, r.syllables))), key=lambda r: r.score, default=None)
            if best and best.score < (apart := sum(alone[k] for k in zip(word, best.syllables))):
                self.add(ERROR, "common-word", BASE, best.line, f"{describe(best)} is below its characters one by one ({apart:.4f})")

    def density(self) -> dict[tuple[str, str], list[int]]:
        """{(file, tag): two-character entries in each band of BANDS, highest first}"""
        out: dict[tuple[str, str], list[int]] = {}
        for path, rows in self.rows.items():
            for row in rows:
                if len(row.word) == 2 and row.reading.count("-") == 1 and is_han(row.word[0]) and is_han(row.word[1]):
                    counts = out.setdefault((path, row.tag), [0] * (len(BANDS) + 1))
                    counts[next((i for i, low in enumerate(BANDS) if row.score >= low), len(BANDS))] += 1
        return out

    def count(self, severity: str) -> int:
        return sum(f.severity == severity for f in self.findings)


def describe(row: Row) -> str:
    return f"{row.reading} {row.word} {row.score}"


def report(lexicon: Lexicon, full: bool) -> None:
    kinds: dict[tuple[str, str], list[Finding]] = collections.defaultdict(list)
    for f in lexicon.findings:
        kinds[f.severity, f.kind].append(f)
    for severity in (ERROR, WARNING, NOTE):
        for (_, kind), found in ((k, v) for k, v in kinds.items() if k[0] == severity):
            print(f"{severity}: {kind}: {len(found)}")
            shown = found if full or severity == ERROR else found[:SHOWN] if severity == WARNING else []
            for f in shown:
                print(f"  {f}")
            if len(shown) < len(found):
                print(f"  ({len(found) - len(shown)} more: --full)")
    print("two-character entries by score:")
    head = [f">={BANDS[0]:g}", *(f">={low:g}" for low in BANDS[1:]), f"<{BANDS[-1]:g}"]
    print(f"  {'total':>7}" + "".join(f"{h:>8}" for h in head) + "  file, tag")
    for (path, tag), counts in lexicon.density().items():
        print(f"  {sum(counts):>7}" + "".join(f"{n:>8}" for n in counts) + f"  {path} {tag}")
    print(f"{sum(map(len, lexicon.rows.values()))} entries in {len(lexicon.rows)} files: "
          f"{lexicon.count(ERROR)} errors, {lexicon.count(WARNING)} warnings, {lexicon.count(NOTE)} notes")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Health check of the shipped lexicon and packs.")
    parser.add_argument("checkout", nargs="?", type=pathlib.Path, default=pathlib.Path(__file__).resolve().parent.parent)
    parser.add_argument("--check", action="store_true", help="exit 1 when there is an error")
    parser.add_argument("--strict", action="store_true", help="exit 1 when there is an error or a warning")
    parser.add_argument("--full", action="store_true", help="list every warning and note")
    args = parser.parse_args(argv)
    lexicon = Lexicon(args.checkout)
    report(lexicon, args.full)
    failed = lexicon.count(ERROR) if args.check or args.strict else 0
    return 1 if failed or args.strict and lexicon.count(WARNING) else 0


if __name__ == "__main__":
    gc.disable()  # a million rows and no cycles: the collector would only walk them again and again
    sys.exit(main(sys.argv[1:]))
