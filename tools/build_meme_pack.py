"""迷因詞包建置工具：由候選檔、兩份論壇 A 用量計數檔與出貨的 data/lm，
產生 data/packs/meme-add.tsv（疊加層格式，標籤 meme）、meme-sources.tsv、meme.json，報告放 build/meme-pack/。
分數、讀音、排序、同音衝突偵測共用 tools/build_acg_pack.py；出貨 data/lm 的核對、讀音覆寫檔、寫檔共用 tools/build_it_pack.py（import）。
`--pack beauty`（docs/spec/lexicon-and-packs.md §8.2）：同一支工具建美妝詞包，標籤 beauty、所有檔名的 meme 換成 beauty、種子 20261108、
自己的 beauty-add.tsv 不算去重；--exclude／--exclude-private 剔除的字串在 collisions 處置檔同一處生效；(b) 的參考名單只收過了門檻的候選；
兩個詞包的 .json 的 candidate_files 都只記檔名（兩個候選檔同名就停）。以下說明以迷因的檔名為例。
解碼用的詞包明列：`--pack meme`（預設）用 acg,it,beauty（迷因以外預設開的詞包；經典台詞詞包即使 quotes-add.tsv 在也不帶），`--pack beauty` 用 acg,it。
輸出的列先放聊天沒有詞包時打不對的詞，再放本來就對的，最後放處置檔 `+` 列的詞（只有迷因；先後不影響分數）。
迷因詞包（docs/spec/lexicon-and-packs.md 的迷因詞包一節）只收審定清單裡的詞：
  --allow FILE（預設 data/packs/meme-allow.tsv；`--pack meme` 的 --emit-x 與最後一段都要它存在，--emit-x 只檢查並解析、輸出不看清單；`--pack beauty` 拒絕這個旗標）：
  UTF-8，`詞<TAB>類別`，類別是 meme 或 offensive；`#` 與空行略過；別的類別、缺類別欄、重複的詞（NFKC 之後比）都以訊息點名行號後停止。
  最後一段：解碼表核對之後、判規則之前，不在清單裡的候選拿掉（stages 的 not_allowed）；它們不擋同讀音的清單詞，也不在 (b) 的參考名單裡。
  清單詞聊天與書面第一名都已經是它也照收（`already_right` 只對 --pack beauty 丟）；讓不讓第一名、`x_other_pack`、(c) 不變。
  指定詞：清單第三欄寫 `pin` 的詞（`詞<TAB>類別<TAB>pin`）只在最後一段生效：不必是候選檔裡的詞（自動加進候選，來源 `pin`）、不看用量門檻（計數檔沒有就記 0 篇 0 板）、
  不套「讓不讓第一名」（`x_not_fewer`、`x_other_pack` 都不丟；也不進解碼表 meme-x.tsv，所以 --emit-x 的輸出照舊）；同讀音、(c)、讀音（--readings 的確認讀音，沒有就讀音工具的）照舊。
  沒有 `pin` 的詞的行為與輸出逐位元組不變。
  同讀音：處置檔有 `+` 列點名兩個詞，judge 兩個都留；沒有 `+` 列照舊只留文章數多的。
  --pack meme 拒絕 --exclude 與 --exclude-private（清單是唯一的剔除路徑）。
  報告 allow-missing.tsv：清單裡每個沒進 meme-add.tsv 的詞一列 `詞<TAB>類別<TAB>原因<TAB>細節`，原因：not_a_candidate、in_lexicon_or_pack、below_threshold、
  unreadable、excluded_by_collisions_file、same_reading、x_not_fewer、x_other_pack、rule_c；收進的詞數加這份表的列數不等於清單筆數就在寫完報告後以非 0 結束（不寫 data/packs）。
  meme-sources.tsv 在 sources 後多一欄 class；meme.json 的 allow 記清單檔名、SHA-256、筆數與各類別收進的詞數；
  words-all.txt（報告）：收進的詞（讀音是 CHECK 的除外），`|詞|讀音`，照 meme-add.tsv 的順序、每詞取第一列（變調列不另列）；之後接另外的讀音各一列（--extra-readings）。
`--pack medical|legal|astro`（醫學與藥品詞包、法律與法規詞包、命理與占星詞包，docs/spec/lexicon-and-packs.md §10、§11、§12）：預設關的詞包，另有自己的一套規則（`domain_main`，下面各段的差別）：
  兩棵樹的計數（--counts-all 整棵樹、--counts-domain 領域樹，各一個檔頭同美妝）加中文維基計數（--wiki-counts，tools/it_wiki_counts.py 的輸出）；用量門檻三條任一條過（整棵樹討論區 ≥ 3 且文章 ≥ 10、
  領域樹討論區 ≥ 2 且文章 ≥ 5、來源在 DOMAIN[tag]["wiki_src"] 的字串維基次數 ≥ 50）；讓不讓第一名比領域樹文章數、兩邊都 0 時比維基次數；基底與 overlay-add.tsv 已有的字串不收成列，
  聊天第一名不是它而且勝過 X 的（讀音, 詞）收進 <pack>-boost.tsv；指定詞（手寫清單 <pack>-manual.tsv 第四欄 pin）跳過門檻與讓不讓第一名，聊天或書面第一名不是它就收加分列；
  衝突偵測「開」帶詞包、加分表與保護表。
  其他詞包逐包寫死（OTHER_PACKS）：medical＝acg,quotes,it,meme,beauty；legal＝再加 medical；astro＝再加 legal；解碼用的詞包 DOMAIN[tag]["decode"]。
  輸出 <pack>-add.tsv、<pack>-boost.tsv、<pack>-protect.tsv（收進的指定詞，以及啟用 auto_protect 時由重排探測收進的保護列，詞包開著時重排不得換掉）、<pack>-sources.tsv、<pack>.json；報告（build/<pack>-pack/）<pack>-x.tsv（每個勝出的列的 X 與兩邊的數字，(c) 的例外讀它）、reading-check.tsv（走破音字路的詞與每個破音字的候選）、
  words.txt（依四類比例抽 60）、words-all.txt（非 `cand` 詞列加加分表）、examples.txt（medical 與 astro）。解碼表叫 <pack>-x-decode.tsv（<pack>-x.tsv 是報告）。
  1. python3 tools/build_meme_pack.py --pack medical --cand A.tsv B.tsv --mainland M.tsv --legal-names L.tsv --emit-candidates
  2. ... --emit-x --counts-all CA1 --counts-domain CD1 --wiki-counts W1
  3. ... --counts-all CA1 CA2 --counts-domain CD1 CD2 --wiki-counts W1 W2 --classes CLASSES.tsv [--exclude E.tsv] [--exclude-private P.tsv]
  `--manual`（預設 <pack>-manual.tsv）、`--collisions`、`--readings`（預設 <pack>-readings.tsv）、`--work`、`--out` 同其他詞包。分類檔 `字串<TAB>類別`；任一類是 0 或詞包少於 100 個詞就以非 0 結束、不寫 data/packs。
  `--packs medical|legal|astro` 的真解碼要評測 CLI 有這幾個位元；單元測試用假解碼器。
全程不連網。迷因詞包的輸出以 CC BY-SA 4.0 釋出；美妝詞包是 CC0（LICENSES/data.md）。同一份輸入建兩次，輸出逐位元組相同。

候選檔（--cand，可多個，一個檔一個來源）：UTF-8 文字，一行一個，`字串<TAB>來源`；來源欄可省（用檔名去掉副檔名），`#` 開頭與空行略過。
  字串含 ASCII 英數的整串不收（數量列在報告）；其餘照標點（任何非漢字）切開，每段各自當候選；只收 2–10 個漢字的段。
計數檔（--counts）：計數工具的輸出。前三行檔頭 `# tree_sha256 X`、`# input_sha256 Y`、`# tool_commit Z`，
  之後每列 `字串<TAB>文章數<TAB>看板數`。三個檔頭欄位都記進 meme.json。計數檔的 input_sha256 要等於它的輸入字串檔的 SHA-256：
  第一次計數的輸入是本工具 `--emit-candidates` 寫的 meme-candidates.txt，第二次是 `--emit-x` 寫的 meme-x-strings.txt；兩份計數檔的頁面目錄雜湊要相同。檔頭欄位名以 `_tree_sha256` 結尾的舊寫法也讀（當成 tree_sha256）。

另外的讀音（只有 --pack meme、最後一段）：--extra-readings 同詞包目錄的 meme-extra-readings.tsv（`詞<TAB>讀音`，沒有就沒有）。收進詞包的詞每個另外的讀音多一列
  （含變調列）、和主要讀音同分，同音衝突照樣偵測；words-all.txt 在原本的列之後接上這些讀音各一列（確認過的讀音，主要讀音是 CHECK 的詞也列）。解碼表只看主要讀音。

三個階段（每一階段都用 --cand；讀音覆寫檔 --readings 同詞包目錄的 meme-readings.tsv，格式同 it-readings.tsv，沒有就沒有）：
  1. --emit-candidates                 寫 WORK/meme-candidates.txt（一行一個，去重、照位元組排序）給 main 做第一次計數
  2. --emit-x --counts C1              收進門檻（看板 ≥ 3 且文章 ≥ 10）的候選，用出貨 CLI（上面那一組詞包開，沒有迷因本身）解碼，
                                       寫 WORK/meme-x.tsv（候選、讀音、聊天的第一名 X、書面的第一名；書面的只用在「已經打得對」）、
                                       meme-x-strings.txt（一行一個 X，去重、照位元組排序）、meme-x.json（兩者的 SHA-256）
  3. --counts C1 C2                    核對 meme-x.tsv 的雜湊，讀第二次計數（對 meme-x-strings.txt）後依「讓不讓第一名」的規則建置
     同音衝突偵測的「開」那次，預設把詞包的列接在 it-add.tsv 後面（近似）；`--native-pack`（只有 --pack meme）改成真的 `--packs acg,it,meme,beauty`。
"""
import argparse
import collections
import functools
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import unicodedata

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import build_it_pack as IT  # noqa: E402

B = IT.B
PACKS = B.PACKS
TAG = "meme"
MIN_BOARDS, MIN_ARTICLES = 3, 10    # 用量門檻：事先固定，量之前 commit
MIN_WORDS = 10                      # 迷因詞包的停止條件：收錄後不到 10 個詞就停。審定清單本來就不長；低於這個數多半是輸入出了問題
MIN_WORDS_BEAUTY = 30               # 美妝詞包的停止條件：不到 30 個詞就停
BONUS = 3.0                         # docs/spec/lexicon-and-packs.md §6.2「分數」：同資訊詞包，每列的 log10 分數加 3
SEEDS, CHECK_N = {"meme": 20261025, "beauty": 20261108}, 60        # 各詞包檢查集的固定種子與抽樣數
SEED = SEEDS[TAG]
DECODE_PACKS = {"meme": ("acg", "it", "beauty"), "beauty": ("acg", "it")}     # 解碼開著的詞包：該詞包以外預設開的詞包，經典台詞詞包不在內
ALLOW_CLASSES = ("meme", "offensive")
PIN = "pin"                         # 審定清單第三欄：指定詞（跳過用量門檻與讓不讓第一名），候選來源欄也記這個代號
CAND = "cand"                       # 醫學、法律手寫清單第四欄：候選詞（docs/spec/lexicon-and-packs.md §10.2 第 6 點）：一定收、只當候選，不搶常用詞的第一名
HEAD_FIELDS = ("tree_sha256", "input_sha256", "tool_commit")
ASCII_ALNUM = re.compile(r"[A-Za-z0-9]")
NON_HAN = re.compile(r"[^一-鿿]+")
# The drug agency's licence names (source tfda) are cut on the Han range the core accepts (`learn::is_han`), so names holding a CJK
# extension character (㗁, 𠯤, 𭺷) keep it instead of being split there (PACK-READING-GAPS §3.1). Other sources keep NON_HAN.
HAN_WIDE_CLASS = "〇㐀-䶿一-鿿豈-﫿\U00020000-\U0002a6df\U0002a700-\U0002ebef\U00030000-\U0003134f\U0002f800-\U0002fa1f"
NON_HAN_WIDE = re.compile(f"[^{HAN_WIDE_CLASS}]+")
HAN_WIDE = re.compile(f"^[{HAN_WIDE_CLASS}]{{2,10}}$")
TFDA_SPLIT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "data", "packs", "medical-tfda-split.tsv")
SPLIT_PENDING = "待核"


@functools.lru_cache(maxsize=None)
def tfda_split_table(path=TFDA_SPLIT):
    """The licence names' split writings (a character the data lacks written as two components) and their standard characters
    (PACK-READING-GAPS §3.6), longest first. Returns ([(拆寫, 正字)], {拆寫 marked 待核}). A missing or malformed file stops the build."""
    if not os.path.isfile(path):
        sys.exit(f"{path} is missing: the tfda names' split writings are mapped through it")
    pairs, pending = [], set()
    with open(path, encoding="utf-8") as f:
        for n, l in enumerate(f, 1):
            l = l.rstrip("\n")
            if not l.strip() or l.startswith("#"):
                continue
            cols = l.split("\t")
            if len(cols) != 3 or not cols[0].strip() or not cols[1].strip() or not cols[2].strip():
                sys.exit(f"{path}:{n}: want 拆寫<TAB>正字 or {SPLIT_PENDING}<TAB>依據")
            if cols[1] == SPLIT_PENDING:
                pending.add(cols[0])
            else:
                pairs.append((cols[0], cols[1]))
    return sorted(pairs, key=lambda p: -len(p[0])), frozenset(pending)


def map_tfda_split(s, table=None):
    """A tfda string with its split writings replaced by the standard characters, longest first; a string holding a pending split
    writing is returned whole (no half-replaced name)."""
    s = unicodedata.normalize("NFKC", s)
    pairs, pending = table or tfda_split_table()
    if any(k in s for k in pending):
        return s
    for k, v in pairs:
        s = s.replace(k, v)
    return s


def bsorted(items):
    return sorted(items, key=lambda s: s.encode("utf-8"))


def lines_text(items):
    return "".join(s + "\n" for s in bsorted(set(items)))


# ---------------------------------------------------------------- 輸入

def read_candidates(paths, domain=False):
    """候選檔 → ({候選: {來源}}, 統計, {給的路徑: 檔案雜湊})。整串含英數的不收（NFKC 之後比，全形英數也算）；其餘照標點切段，段落要 2–10 個漢字。
    來源欄省略時用檔名去掉副檔名；雜湊記在給的路徑下，不同資料夾的同名檔不會互相蓋掉。
    domain（醫學、法律詞包，§10）：來源 tfda 的字串先做藥名清理，所有字串先去掉括號裡的部分再判斷英數與切段。"""
    cands, files = collections.defaultdict(set), {}
    st = collections.Counter()
    for p in paths:
        files[p] = B.sha256_file(p)
        default = os.path.splitext(os.path.basename(p))[0]
        with open(p, encoding="utf-8") as f:
            for l in f:
                l = l.rstrip("\n")
                if not l.strip() or l.startswith("#"):
                    continue
                s, *rest = l.split("\t")
                src = rest[0].strip() if rest and rest[0].strip() else default
                st["lines"] += 1
                s = unicodedata.normalize("NFKC", s)            # 全形英數、康熙部首、相容表意字都先正規化，再做待核檢查、拆寫映射與切段
                tfda = domain and src == "tfda"
                if tfda:
                    t = map_tfda_split(s)
                    st["tfda_split_mapped"] += t != s
                    if t != s:                                   # per group, in the order map_tfda_split applies them (medical.json, §3.6)
                        u = s
                        for k, v in tfda_split_table()[0]:
                            if k in u:
                                st[f"tfda_split:{k}"] += 1
                                u = u.replace(k, v)
                    elif any(k in s for k in tfda_split_table()[1]):
                        st["tfda_split_pending_whole"] += 1
                    s = clean_drug_name(t)
                if domain:
                    s = strip_brackets(s)
                if ASCII_ALNUM.search(s):
                    st["dropped_ascii"] += 1
                    continue
                for piece in (x for x in (NON_HAN_WIDE if tfda else NON_HAN).split(s) if x):
                    if (HAN_WIDE if tfda else B.HAN).match(piece):
                        cands[piece].add(src)
                    else:
                        st["dropped_length"] += 1
    st["candidates"] = len(cands)
    return dict(cands), dict(st), files


def read_counts(path):
    """計數檔 → (檔頭三個欄位, {字串: (文章數, 看板數)})。缺檔頭欄位就中止。"""
    head, counts = {}, {}
    with open(path, encoding="utf-8") as f:
        for l in f:
            l = l.rstrip("\n")
            if l.startswith("#"):
                k, _, v = l.lstrip("# ").partition(" ")
                k = "tree_sha256" if k.endswith("_tree_sha256") else k      # older counts files carry a prefixed name
                head[k] = v.strip()
            elif l.strip():
                s, a, b = l.split("\t")
                counts[s] = (int(a), int(b))
    miss = [k for k in HEAD_FIELDS if not head.get(k)]
    if miss:
        raise SystemExit(f"{path}: counts header lacks {miss}")
    return {k: head[k] for k in HEAD_FIELDS}, counts


def have_words():
    """詞庫任何一層：基底、疊加層（網路用語的列也在 overlay-add.tsv 裡，標籤 slang）、sandhi、名單層含增補。"""
    return frozenset(B.lexicon_words())


# 「其他詞包」逐包寫死（docs/spec/lexicon-and-packs.md §4.5）：去重與 (c) 的既有詞用這個組合，不讀 data/packs 裡的萬用字元，所以預設關的詞包
# （醫學、法律）的檔存在與否，不改預設開的詞包的輸出。美妝與迷因維持原本在資料夾裡讀到的組合（動漫、經典台詞、資訊與彼此）。
OTHER_PACKS = {"meme": ("acg", "quotes", "it", "beauty"), "beauty": ("acg", "quotes", "it", "meme"),
               "medical": ("acg", "quotes", "it", "meme", "beauty"), "legal": ("acg", "quotes", "it", "meme", "beauty", "medical"),
               "astro": ("acg", "quotes", "it", "meme", "beauty", "medical", "legal")}
# 後建的詞包（docs/spec/lexicon-and-packs.md §4.5）：它們建置時把醫學詞當已佔用，醫學重建時反過來避開它們已有的詞與加分列：詞包列重複會讓出貨的檔合起來
# 掉列（core/tests/pack_dup.rs），加分列重複是載入失敗（load_word_boosts）。只有 --pack medical 用；缺檔就略過（第一次建置時它們還不存在）。
LATER_PACKS = {"medical": ("legal", "astro", "acgmeme")}


def pack_words(packs_dir=PACKS, tag=TAG):
    """OTHER_PACKS[tag] 裡每個詞包檔的詞（本詞包自己不算）。美妝與迷因缺檔就略過（照舊）；領域詞包缺檔就停（組合是寫死的，缺檔是目錄錯了）。"""
    out = set()
    for name in OTHER_PACKS[tag]:
        f = os.path.join(packs_dir, name + "-add.tsv")
        if not os.path.exists(f):
            if tag in DOMAIN:
                raise SystemExit(f"{f} is missing: --pack {tag} dedupes against {', '.join(OTHER_PACKS[tag])}")
            continue
        with open(f, encoding="utf-8") as fh:
            out |= {l.split("\t")[1] for l in fh if l.strip() and not l.startswith("#")}
    return frozenset(out)


def later_words(tag, packs_dir=None):
    """LATER_PACKS[tag] 的詞包檔裡的詞 → {詞: 詞包名}（同一個詞取先列的那一包）；缺檔略過。"""
    out = {}
    for name in LATER_PACKS.get(tag, ()):
        f = os.path.join(packs_dir or PACKS, name + "-add.tsv")
        if os.path.exists(f):
            with open(f, encoding="utf-8") as fh:
                for l in fh:
                    if l.strip() and not l.startswith("#"):
                        out.setdefault(l.split("\t")[1], name)
    return out


def read_extra(path):
    """另外的讀音（data/packs/meme-extra-readings.tsv）→ [(詞, [音節])]（檔案順序）。`詞<TAB>讀音（空白分隔）`，一列一個另外的讀音；`#` 開頭是註解；檔不在＝沒有。
    檔頭的 BOM 略過（編輯器存成 UTF-8 加 BOM 時，第一列的詞不會帶著它）。壞行、音節數不等於字數、同一個詞重複同一個讀音，以點名行號的訊息停止。"""
    if not os.path.exists(path):
        return []
    out = []
    with open(path, encoding="utf-8-sig") as f:
        for n, l in enumerate(f, 1):
            l = l.rstrip("\n")
            if not l.strip() or l.startswith("#"):
                continue
            cols = l.split("\t")
            if len(cols) != 2 or not cols[0].strip() or not cols[1].split():
                raise SystemExit(f"{path}:{n}: expected `word<TAB>reading`, got {l!r}")
            w, r = unicodedata.normalize("NFKC", cols[0].strip()), cols[1].split()
            if len(r) != len(w):
                raise SystemExit(f"{path}:{n}: {w} has {len(w)} characters, the reading has {len(r)} syllables")
            if (w, r) in out:
                raise SystemExit(f"{path}:{n}: {w} {' '.join(r)} is listed twice")
            out.append((w, r))
    return out


def read_allow(path):
    """審定清單 → ({詞: 類別}（檔案順序）, 檔案 SHA-256, 指定詞的集合)。詞照候選的方式 NFKC 正規化；類別只收 meme／offensive；第三欄可省，有的話只能是 `pin`（指定詞）；
    壞行與重複的詞以點名行號的訊息停止。"""
    if not os.path.exists(path):
        raise SystemExit(f"{path}: the allow list is missing (--pack meme needs --allow)")
    allow, pins = {}, set()
    with open(path, encoding="utf-8") as f:
        for n, l in enumerate(f, 1):
            l = l.rstrip("\n")
            if not l.strip() or l.startswith("#"):
                continue
            cols = l.split("\t")
            if len(cols) not in (2, 3) or cols[1].strip() not in ALLOW_CLASSES or (len(cols) == 3 and cols[2].strip() != PIN):
                raise SystemExit(f"{path}:{n}: expected `word<TAB>meme|offensive[<TAB>{PIN}]`, got {l!r}")
            w = unicodedata.normalize("NFKC", cols[0].strip())
            if not w:
                raise SystemExit(f"{path}:{n}: empty word")
            if w in allow:
                raise SystemExit(f"{path}:{n}: duplicate word {w!r}")
            allow[w] = cols[1].strip()
            if len(cols) == 3:
                pins.add(w)
    return allow, B.sha256_file(path), frozenset(pins)


def read_exclude(path, must_exist=True):
    """--exclude／--exclude-private 的檔：`字串<TAB>…`，只讀第一欄（NFKC 之後比，同候選）；`#` 與空行略過。回傳 (字串集合, 檔案 SHA-256)；
    沒給檔或預設檔不存在（must_exist=False）就是 (空集合, None)。"""
    if path is None or (not must_exist and not os.path.exists(path)):
        return frozenset(), None
    with open(path, encoding="utf-8") as f:
        strings = {unicodedata.normalize("NFKC", l.split("\t")[0].strip()) for l in f if l.strip() and not l.startswith("#")}
    return frozenset(strings - {""}), B.sha256_file(path)


# ---------------------------------------------------------------- 解碼（出貨的 data/lm；動漫、資訊詞包開）

def decoder(packs_dir=PACKS, tag=TAG, native=False):
    """decode(pairs, 設定, meme=None)：出貨 CLI 解碼每個 (詞, 讀音)，開 DECODE_PACKS[tag] 的詞包（meme：acg,it,beauty；beauty：acg,it），回傳第一名；旗標同資訊詞包的解碼器（THREADS、SHIP_ARGS）。
    meme 給了（detect_collisions 寫的臨時資料夾，裡面是要測的詞包列）就是「開」那次：native=False 時把那些列（acg-add.tsv）接在 it-add.tsv 後面一起載入
    （近似：把詞包的列走資訊詞包的路徑）；native=True 時那個資料夾裡是 {tag}-add.tsv，連同詞包本身 `--packs` 帶上 acg,it,{tag},beauty 的真位元（只有 tag=meme）。"""
    names = DECODE_PACKS[tag]
    for name in names:
        if not os.path.exists(os.path.join(packs_dir, name + "-add.tsv")):
            raise SystemExit(f"{packs_dir}/{name}-add.tsv is missing (the shipping decode needs the {', '.join(names)} packs)")

    def decode(pairs, profile, meme=None):
        with tempfile.TemporaryDirectory() as d:
            for name in names:
                if name != "it" or not meme or native:
                    shutil.copy(os.path.join(packs_dir, name + "-add.tsv"), os.path.join(d, name + "-add.tsv"))
            if meme and native:
                shutil.copy(os.path.join(meme, f"{tag}-add.tsv"), os.path.join(d, f"{tag}-add.tsv"))
            elif meme:
                with open(os.path.join(d, "it-add.tsv"), "wb") as out:
                    for src in (os.path.join(packs_dir, "it-add.tsv"), os.path.join(meme, "acg-add.tsv")):
                        with open(src, "rb") as f:
                            shutil.copyfileobj(f, out)
            on = [n for n in ("acg", "it", tag, "beauty") if n in names or (native and meme and n == tag)]
            rows, dump = os.path.join(d, "rows.txt"), os.path.join(d, "dump.txt")
            with open(rows, "w", encoding="utf-8") as f:
                f.writelines(f"|{w}|{' '.join(syls)}\n" for w, syls in pairs)
            subprocess.run([B.eval_bin(), "--lm", B.LM, "--profile", profile, "--rows", rows, "--dump", dump, "--packs", ",".join(on), "--packs-dir", d,
                            "--threads", str(B.THREADS), *IT.SHIP_ARGS], check=True, stdout=subprocess.DEVNULL)
            first = {}
            with open(dump, encoding="utf-8") as f:
                for l in f:
                    r, k, w, _ = l.rstrip("\n").split("\t")
                    if k == "1":
                        first[int(r)] = w
            assert len(first) == len(pairs), "the evaluation CLI skipped rows"
            return [first[i + 1] for i in range(len(pairs))]
    return decode


# ---------------------------------------------------------------- 第一段：收進門檻、讀音、X

def prepare(cands, counts, have, packwords, readings=None, readings_tsv=None, pins=frozenset()):
    """去重、用量門檻、讀音。pins：指定詞，不看用量（計數檔沒有就記 (0, 0)）。回傳 ({詞: (文章, 看板)}, {詞: 讀音}, {詞: 是否 CHECK}, 統計, 讀不出來的詞)。"""
    st = {"candidates": len(cands)}
    words = bsorted(cands)
    st["dedupe_lexicon"] = sum(w in have for w in words)
    words = [w for w in words if w not in have]
    st["dedupe_packs"] = sum(w in packwords for w in words)
    words = [w for w in words if w not in packwords]
    st["no_count"] = sum(w not in counts and w not in pins for w in words)         # 計數檔沒有這個字串＝沒有論壇 A 用量，不收（例如只出現在迷因網站 A 的候選）
    ok = [w for w in words if w in pins or (w in counts and counts[w][1] >= MIN_BOARDS and counts[w][0] >= MIN_ARTICLES)]
    st["below_threshold"] = len(words) - st["no_count"] - len(ok)
    words = ok
    rd = (readings or B.make_readings)(words)
    for w, r in (IT.read_fixed(readings_tsv) if readings_tsv else {}).items():     # 確認過的讀音取代讀音工具的結果，也不再是 CHECK
        if w in words:
            if len(r) != len(w):
                raise SystemExit(f"{readings_tsv}: {w} has {len(r)} syllables")
            rd[w] = (r, False)
    unread = [w for w in words if w not in rd]
    words = [w for w in words if w in rd]
    st["unreadable"] = len(unread)
    st["admitted"] = len(words)
    return {w: counts.get(w, (0, 0)) for w in words}, {w: rd[w][0] for w in words}, {w: rd[w][1] for w in words}, st, unread


def x_rows(reading, decode):
    """每個收進門檻的候選的 (候選, 讀音, X, 書面第一名)。X 是聊天設定的第一名，判斷用（書面靠書面集合的 0 改壞守門）；書面第一名只用在
    「已經打得對」（docs/spec/lexicon-and-packs.md §6.2：聊天與書面的第一名都已經是候選）。"""
    words = bsorted(reading)
    pairs = [(w, reading[w]) for w in words]
    return [(w, " ".join(reading[w]), x, f) for w, x, f in zip(words, decode(pairs, "chat"), decode(pairs, "formal"))]


def write_x(work, rows, tag=TAG, table=None, formal=False):
    """table：解碼表的檔名（預設 {tag}-x.tsv；醫學與法律的 {tag}-x.tsv 是最後一段的報告，解碼表叫 {tag}-x-decode.tsv）。
    formal：X 字串檔也列書面第一名（醫學的書面讓位要數得到它，§10.2 第 7 點）。"""
    table = table or f"{tag}-x.tsv"
    os.makedirs(work, exist_ok=True)
    tsv = "".join("\t".join(r) + "\n" for r in rows)
    strings = lines_text({x for r in rows for x in (r[2:4] if formal else r[2:3])})
    meta = {table: IT.sha256_text(tsv), f"{tag}-x-strings.txt": IT.sha256_text(strings)}
    for n, t in ((table, tsv), (f"{tag}-x-strings.txt", strings), (f"{tag}-x.json", json.dumps(meta, indent=1, sort_keys=True) + "\n")):
        with open(os.path.join(work, n), "w", encoding="utf-8", newline="\n") as f:
            f.write(t)
    return meta


def read_x(work, tag=TAG, table=None):
    """meme-x.tsv → ([(候選, 讀音, X, 書面第一名)], 雜湊)；它或 meme-x-strings.txt 的雜湊和第一段記的不同（有人改過）就中止。"""
    def text(n):
        with open(os.path.join(work, n), encoding="utf-8") as f:
            return f.read()
    if not os.path.exists(os.path.join(work, f"{tag}-x.json")):
        raise SystemExit(f"{work}/{tag}-x.json is missing: run --emit-x first (with the same --work)")
    meta = json.loads(text(f"{tag}-x.json"))
    for n, sha in meta.items():
        if IT.sha256_text(text(n)) != sha:
            raise SystemExit(f"{work}/{n} does not match the SHA-256 --emit-x recorded: it was changed after the first stage")
    return [tuple(l.split("\t")) for l in text(table or f"{tag}-x.tsv").splitlines()], meta


# ---------------------------------------------------------------- 第二段：讓不讓第一名

def judge(admitted, reading, xs, fs, counts2, packwords=frozenset(), tag=TAG, plus=(), pins=frozenset()):
    """讓不讓第一名的規則。xs：{候選: 聊天的 X}；fs：{候選: 書面的第一名}；counts2：第二次計數 {X 字串: (文章, 看板)}。
    回傳 (留下的詞, 丟掉的 [(候選, 原因, 對方, 候選文章, 對方文章)])。
    同讀音的兩個以上候選只讓文章數最多的（同數照字串）去判，其餘丟掉；plus：處置檔 `+` 列 [(讀音, 詞, 詞)]，兩個詞都在候選裡、讀音相同的那一對兩個都留、各自去判（只有迷因傳）；
    tag=beauty：已經打得對（聊天與書面的第一名都是候選）就不收；迷因照收；
    X 是別的詞包的詞：先出貨的詞包勝，不收（詞包之間的衝突）；其餘看聊天的 X：X 的文章 ≥ 候選的不收，少於才收。聊天已經對、書面沒對的候選：沒有 X 要讓位，詞包只幫書面，收。
    pins：指定詞，過了同讀音的判斷就收，不看 X（它們沒有解碼表的列，xs 是 None）。"""
    best = {}
    for w in sorted(reading, key=lambda w: (-admitted[w][0], w.encode())):
        best.setdefault(tuple(reading[w]), w)

    def paired(w):
        rs = " ".join(reading[w])
        return any(r == rs and w in (a, b) and (b if w == a else a) in reading and " ".join(reading[b if w == a else a]) == rs for r, a, b in plus)
    kept, dropped = [], []
    for w in bsorted(reading):
        a, win = admitted[w][0], best[tuple(reading[w])]
        x = xs[w]
        if w != win and not paired(w):
            dropped.append((w, "same_reading", win, a, admitted[win][0]))
        elif w in pins:
            kept.append(w)
        elif tag == "beauty" and x == w and fs[w] == w:
            dropped.append((w, "already_right", x, a, a))
        elif x == w:
            kept.append(w)
        elif x in packwords:
            dropped.append((w, "x_other_pack", x, a, counts2.get(x, (0, 0))[0]))
        elif x not in counts2:
            raise SystemExit(f"{x!r} (first place of {w!r}) is not in the second counts file: the counts file does not match meme-x-strings.txt")
        elif counts2[x][0] >= a:
            dropped.append((w, "x_not_fewer", x, a, counts2[x][0]))
        else:
            kept.append(w)
    return kept, dropped


def build(cands, counts1, x_table, counts2, decode, readings=None, have=frozenset(), packwords=frozenset(),
          collisions_tsv=None, readings_tsv=None, sc=None, info=None, tag=TAG, exclude=None, native=False, allow=None, extra=(), pins=frozenset()):
    """extra：read_extra 的列（只有迷因）：收進詞包的詞另外的讀音，各多一列（含變調列）、和主要讀音同分，同音衝突照樣偵測；詞沒收進來或和主要讀音相同就停。
    pins：審定清單的指定詞（只有迷因，要在 allow 裡、在 cands 裡）：不看用量、不進解碼表（x_table 沒有它們）、不套讓不讓第一名。
    最後一段。x_table：read_x 的列。tag：詞包（meme|beauty），決定檔名與 (b) 的參考名單。exclude：--exclude／--exclude-private 的字串（None＝這個詞包沒有剔除）。native：偵測衝突時把詞包的列寫成 {tag}-add.tsv 交給 decode（--native-pack）。allow：{詞: 類別}（只有迷因；None＝不篩）：不在清單的候選在解碼表核對之後、判規則之前拿掉；info 給了就多放 allow_missing（清單裡沒收進來的詞與原因）與 add_order。回傳 (檔案, manifest, 未處置的 (a)(b) 衝突, 丟掉的 [(候選, 原因, 對方, 候選文章, 對方文章)], 讀不出來的詞, 被 (c) 規則丟掉的 ldrop)。"""
    collisions_tsv = collisions_tsv or os.path.join(PACKS, f"{tag}-collisions.tsv")
    admitted, reading, check, st, unread = prepare(cands, counts1, have, packwords, readings, readings_tsv, pins)
    if sorted((w, " ".join(r)) for w, r in reading.items() if w not in pins) != sorted((w, r) for w, r, *_ in x_table if w not in pins):
        raise SystemExit("the candidates, counts or readings are not the ones meme-x.tsv was made from: run --emit-x again")
    xs, fs = {w: x for w, _, x, _ in x_table}, {w: f for w, _, _, f in x_table}
    for w in reading:
        if w in pins:
            xs[w] = fs[w] = None        # no first place to give way to; (c) and the row order read xs[w]
    if pins:
        st["pinned"] = sum(w in reading for w in pins)
    admitted0 = admitted
    if allow is not None:
        st["not_allowed"] = sum(w not in allow for w in reading)
        admitted, reading = ({w: v for w, v in d.items() if w in allow} for d in (admitted, reading))
    plus = [(r[0], r[1], r[2][1:]) for r in (B.read_tsv(collisions_tsv) if os.path.exists(collisions_tsv) else []) if r[2].startswith("+")] if tag == TAG else []
    sc = sc or {k: round(v + BONUS, 8) for k, v in B.scores(B.base_lexicon()).items()}
    excluded, decided = B.read_collisions(collisions_tsv)       # 處置檔排除的詞先拿掉，再選同讀音的贏家（被排除的不能擋住同音的詞）
    st[f"excluded_by_{tag}_collisions_tsv"] = sum(w in excluded for w in reading)
    # beauty 的 (b) 參考名單（docs/spec/lexicon-and-packs.md §8.2）：過了門檻、不在詞庫與其他詞包的候選（prepare 已篩），剔除的不算；剔除的詞和處置檔排除的詞同一處拿掉（judge 之前）。
    # 處置檔排除的詞照舊留在參考名單裡（它們只是不進詞包）。meme 的參考名單是全部候選。
    ref = set(admitted) - set(exclude or ()) if tag == "beauty" else (set(cands) & set(allow) if allow is not None else set(cands))
    if exclude is not None:
        st["excluded_by_exclude"] = sum(w in exclude for w in reading)
        excluded = {**excluded, **{w: None for w in exclude}}
    admitted, reading = ({w: v for w, v in d.items() if w not in excluded} for d in (admitted, reading))
    words, dropped = judge(admitted, reading, xs, fs, counts2, packwords, tag, plus, pins)
    ex = collections.defaultdict(list)
    keys = lambda w, syls: [list(syls)] + [v for v in [B.bo.sandhi_variant(w, list(syls))] if v]     # a reading and its 一/不 row, as pack_rows writes them
    for w, r in extra:
        if w in reading and list(reading[w]) == r:
            raise SystemExit(f"extra readings: {w} {' '.join(r)} is the word's main reading")
        if w in reading and any(k in keys(w, reading[w]) for k in keys(w, r)):
            # the extra row (or its 一/不 row) would repeat a key the main reading already writes: two rows of one (reading, word) with different scores
            raise SystemExit(f"extra readings: {w} {' '.join(r)} repeats a row of the word's main reading (its 一/不 variant)")
        if any(k in keys(w, q) for q in ex[w] for k in keys(w, r)):
            # the same between two extra readings of one word: one is the other's 一/不 row, or their 一/不 rows are the same
            raise SystemExit(f"extra readings: {w} {' '.join(r)} repeats a row of another extra reading of the word (its 一/不 variant)")
        ex[w].append(r)
    reasons = collections.Counter(d[1] for d in dropped)
    # (b)：詞包詞搶走參考名單裡別的字串的第一名
    rank = B.collision_rank(B.read_tsv(collisions_tsv) if os.path.exists(collisions_tsv) else [])
    existing = frozenset(have) | packwords
    ldrop = []
    for _ in range(B.LEXICON_RULE_ROUNDS):
        order = B.ordered(words, lambda w: admitted[w][0], rank, reading, extra=ex)
        rows = B.pack_rows(order, reading, sc, extra=ex, tag=tag)
        # (c)：迷因列把任何既有詞（詞庫任何一層或動漫、資訊詞包）擠下第一名就丟（變調列、書面也算；先出貨的勝）。例外：聊天、主要讀音上被擠下的正是 X，
        # 而且 X 不是別的詞包的詞——這一條讀音已經由 judge 的 X 規則判給迷因了。
        found = B.detect_collisions(words, reading, rows, ref, decode, existing=existing, extra=ex, pack_file=f"{tag}-add.tsv" if native else "acg-add.tsv")
        hit = {}
        for r, v in sorted(found.items()):
            for e in v:
                w, cond, prof, o, _ = e
                if cond == "c" and not (prof == "chat" and r == " ".join(reading[w]) and o == xs[w] and o not in packwords):
                    hit.setdefault(w, (r, e))
        if not hit:
            break
        ldrop += [(r, w, o, prof) for w, (r, (_, _, prof, o, _)) in sorted(hit.items())]
        words = [w for w in words if w not in hit]
    else:
        raise SystemExit(f"type (c) collisions not settled after {B.LEXICON_RULE_ROUNDS} rounds")
    missing = [w for w in ex if w not in words]
    if missing:        # 另外的讀音只給收進詞包的詞：詞沒收進來（不在清單、被規則丟掉，含另外的讀音上的 (c)）就停，不寫 data/packs
        why = {w: f"{w} (rule (c): it displaces {o} on {r}, {prof})" for r, w, o, prof in ldrop}
        raise SystemExit(f"extra readings: not shipped in the pack: {'; '.join(why.get(w, w) for w in missing)}")
    if tag == "beauty":
        found = exempt_judged_x(found, reading, xs)
    keep_now = B.first_named(rank, set(words))
    col = B.open_collisions(found, decided, keep_now, set(), frozenset(), {(r.split("\t")[0].replace("-", " "), r.split("\t")[1]) for r in rows})
    srcs = ["word\tsources\t" + ("class\t" if allow is not None else "") + "articles\tboards\tnote\n"]
    for w in order:
        srcs.append(f"{w}\t{','.join(sorted(cands[w]))}\t{allow[w] + chr(9) if allow is not None else ''}{admitted[w][0]}\t{admitted[w][1]}\t{'CHECK' if check[w] else ''}\n")
    manifest = {
        "words": len(words), "rows": len(rows), "bonus": BONUS, "thresholds": {"min_boards": MIN_BOARDS, "min_articles": MIN_ARTICLES},
        "sources": dict(sorted(collections.Counter(s for w in words for s in cands[w]).items())),
        "stages": dict(st, **{"dropped_" + k: reasons.get(k, 0) for k in ("same_reading", "already_right", "x_other_pack", "x_not_fewer")},
                       dropped_by_c_rule=len(ldrop)),
        "unresolved_collision_readings": len(col),
        **({"extra_readings": len(extra)} if extra else {}),
    }
    if info is not None:
        info.update(order=order, reading=reading, check={w: check[w] for w in reading}, extra=list(extra))
    if tag == TAG:      # 列的先後：聊天沒有詞包時打不對的詞，再來本來就對的，最後處置檔 `+` 列的詞；各組內維持原順序，分數不變
        plus_w = {w for _, a, b in plus for w in (a, b)}
        rows = sorted(rows, key=lambda r: 2 if r.split("\t")[1] in plus_w else int(xs[r.split("\t")[1]] == r.split("\t")[1]))
        if info is not None:
            info["add_order"] = list(dict.fromkeys(r.split("\t")[1] for r in rows))
    if info is not None and allow is not None:
        info["allow_missing"] = allow_missing(allow, set(words), cands, have, packwords, admitted0, unread, excluded, dropped, ldrop, counts1)
    return {f"{tag}-add.tsv": "".join(rows), f"{tag}-sources.tsv": "".join(srcs)}, manifest, col, dropped, unread, ldrop


def allow_missing(allow, shipped, cands, have, packwords, admitted0, unread, excluded, dropped, ldrop, counts1):
    """清單裡每個沒收進來的詞 → [(詞, 類別, 原因, 細節)]（清單的順序）。原因照規則的先後；找不到原因的詞不列，收進數加列數就對不上清單，main 會以非 0 結束。"""
    dmap, lmap = {d[0]: d for d in dropped}, {w: (r, o, prof) for r, w, o, prof in ldrop}
    out = []
    for w, cls in allow.items():
        if w in shipped:
            continue
        if w not in cands:
            why = ("not_a_candidate", "")
        elif w in have or w in packwords:
            why = ("in_lexicon_or_pack", "lexicon" if w in have else "pack")
        elif w not in admitted0:
            why = ("unreadable", "") if w in unread else ("below_threshold", "{} articles {} boards".format(*counts1[w]) if w in counts1 else "no count")
        elif w in excluded:
            why = ("excluded_by_collisions_file", excluded[w] or "")
        elif w in dmap:
            d = dmap[w]
            why = (d[1], f"{d[2]} ({d[4]} articles) vs {d[3]}")
        elif w in lmap:
            r, o, prof = lmap[w]
            why = ("rule_c", f"{o} on {r} ({prof})")
        else:
            continue
        out.append((w, cls, *why))
    return out


def exempt_judged_x(found, reading, xs):
    """beauty 的 (b) 豁免（docs/spec/lexicon-and-packs.md §8.2）：聊天、主要讀音上被擠下的第一名就是 judge 為這個讀音比過文章數的那個 X，不算 (b)（同 (c) 的豁免），
    同樣條件的 (c) 也不算未處置；其他讀音（含變調列）、書面、或被擠下的不是 X，照舊列出。"""
    # (c) rows with the same exemption are the ones the (c) loop in build() kept on purpose (the judge gave that reading to the pack word):
    # listing them as open collisions counted settled readings (2026-11-08: 28 of the 34 after the classification rounds)
    keep = lambda r, e: not (e[1] in ("b", "c") and e[2] == "chat" and r == " ".join(reading[e[0]]) and e[3] == xs[e[0]])
    out = {r: [e for e in v if keep(r, e)] for r, v in found.items()}
    return {r: v for r, v in out.items() if v}


def check_words(info, seed=SEED, n=CHECK_N):
    """檢查集：收進詞包的詞（讀音是 CHECK 的不抽，沒人確認過的讀音沒對不能算詞包的錯）用固定種子抽 n 個，不到 n 個就全收。列的格式：前文|句子|讀音。"""
    pool = [w for w in bsorted(info["order"]) if not info["check"][w]]
    return [f"|{w}|{' '.join(info['reading'][w])}\n" for w in random.Random(seed).sample(pool, min(n, len(pool)))]


# ---------------------------------------------------------------- 醫學與法律詞包（docs/spec/lexicon-and-packs.md §10、§11）

DOMAIN_MIN_BOARDS, DOMAIN_MIN_ARTICLES = 2, 5     # 用量門檻第 2 條（領域樹）；第 1 條是上面的 MIN_BOARDS／MIN_ARTICLES（整棵樹）
WIKI_MIN = 50                                     # 用量門檻第 3 條：中文維基 ns0 的不重疊出現次數，只對 DOMAIN[tag]["wiki_src"] 的來源
MIN_WORDS_DOMAIN = 100                            # 停止條件：詞包（列的詞加加分表的詞）少於 100 個詞就停
MEDICAL_CLASSES = {**{c: c for c in ("口語", "熱門", "藥名")}, **{c: "專有名詞" for c in ("專有名詞", "疾病與症狀", "檢查", "科別", "器官與構造", "術式與療法", "器材")}}
LEGAL_CLASSES = {"法規名稱": "法規名稱與簡稱", "簡稱": "法規名稱與簡稱", "法規名稱與簡稱": "法規名稱與簡稱", "術語": "術語", "程序用語": "程序用語", "口語": "口語"}
ASTRO_CLASSES = {
    "東方術數": "東方術數", "紫微斗數": "東方術數", "八字": "東方術數", "易經風水": "東方術數", "星宿七政": "東方術數",
    "西洋占星": "西洋占星", "星盤宮位": "西洋占星", "行星相位": "西洋占星",
    "塔羅占卜": "塔羅占卜", "塔羅牌": "塔羅占卜", "現代占卜": "塔羅占卜",
    "口語": "口語", "實務用語": "口語",
}
NOT_CONTENT = ("一般詞組", "片段", "人名", "機構或網站名", "大陸寫法", "其他")      # 分類檔裡不算詞包內容的類別，只計數
DOMAIN = {
    "medical": {"seed": 20261207, "decode": ("acg", "it", "meme", "beauty"), "wiki_src": ("naer", "tfda", "wiki"), "taiwan_src": ("naer", "tfda", "manual"), "classes": MEDICAL_CLASSES,
                "formal_margin": 2, "class_gate": True, "boost_confirmed": True, "auto_protect": True, "protect_pool": "shipped", "protect_whole": True},
    "legal": {"seed": 20261208, "decode": ("acg", "it", "meme", "beauty", "medical"), "decode_alt": ("acg", "it", "meme", "beauty"), "wiki_src": ("moj", "wiki"), "taiwan_src": ("moj", "manual"), "classes": LEGAL_CLASSES},
    "astro": {"seed": 20261213, "decode": ("acg", "it", "meme", "beauty", "medical", "legal"), "decode_alt": ("acg", "it", "meme", "beauty"), "wiki_src": ("wiki",), "taiwan_src": ("manual",), "classes": ASTRO_CLASSES, "auto_protect": True, "protect_sentences": True, "allow_pin_dup": True},
}
EXAMPLES = {"medical": ("心超", "心測", "體檢", "瘦瘦針", "瘦瘦筆"), "astro": ("紫炁", "羅喉", "計都", "軫宿", "斗宿")}       # examples.txt：第一批指定詞，讀音照建置用的
# docs/spec/lexicon-and-packs.md §10：藥名尾端的劑型詞，由長到短，重複去到不能再去為止
DOSAGE_FORMS = tuple(sorted(
    "錠 膜衣錠 糖衣錠 腸溶錠 持續性藥效錠 口溶錠 發泡錠 咀嚼錠 膠囊 軟膠囊 硬膠囊 腸溶膠囊 注射液 注射劑 乾粉注射劑 凍晶注射劑 輸注液 口服液 內服液 液 溶液 糖漿 懸液劑 懸浮液 乳劑 軟膏 乳膏 凝膠 "
    "外用液 點眼液 眼藥水 眼用懸液劑 點耳液 鼻噴劑 噴霧劑 吸入劑 吸入粉劑 貼片 貼布 栓劑 陰道錠 顆粒 細粒 散 粉 口含錠 喉片".split(), key=lambda f: (-len(f), f)))
MAKER_MARK = re.compile(r'〝[^〞]*〞|"[^"]*"|“[^”]*”|「[^」]*」')
DOSE = re.compile(r"\d+(?:\.\d+)?\s*(?:mg|mcg|μg|µg|ug|iu|ml|kg|g|l|%|毫克|微克|公克|毫升|公升|國際單位|萬單位|單位)?", re.I)
WORD_BOOST_TSV = os.path.join(B.LEX, "word-boost.tsv")      # 已在這張表的 (讀音, 詞) 不重收進詞包加分表
BOOST_HEAD = ("# Word-boost table of the {tag} pack (docs/spec/lexicon-and-packs.md §10, §11); loaded only while the pack is on, same columns as data/lexicon/word-boost.tsv.\n"
              "# Each row is a (reading, word) of bopomola-data.txt or overlay-add.tsv that the n-gram does not put first and the pack's forum counts favour. Layer `base`; the note gives the counts.\n")


def strip_brackets(s):
    """NFKC 之後的字串去掉括號（全形已變半形）裡的部分。"""
    return re.sub(r"\([^)]*\)", "", s)


def clean_drug_name(s):
    """§10 藥名清理（來源 tfda）：去掉品名前的廠商標記與其內容、括號內容、數字與劑量單位，再從尾端重複去掉劑型詞。"""
    s = strip_brackets(MAKER_MARK.sub("", unicodedata.normalize("NFKC", s)))
    s = DOSE.sub("", s).strip()
    while True:
        for f in DOSAGE_FORMS:
            if s.endswith(f):
                s = s[:-len(f)].rstrip()
                break
        else:
            return s


def simp_only():
    """簡體專用字（build_counts.TRAD_SIMP_ONLY）；要 OpenCC 檔在快取資料夾，沒有就由 load_conv 停下並說明。"""
    sys.path.insert(0, os.path.join(ROOT, "tools", "lib"))
    import clean  # noqa: E402
    return clean.load_simp_only()


@functools.lru_cache(maxsize=1)
def lexicon_layers():
    """({詞: 讀音集合（音節以空白分隔）}（基底與 overlay-add.tsv，詞包可以走加分表的詞）, sandhi-add.tsv 與 names-add.tsv 的 {詞: 讀音集合}（不收，也不走加分表）)。"""
    over = collections.defaultdict(set)
    for syls, entries in B.base_lexicon().by_reading.items():
        for w, _ in entries:
            over[w].add(" ".join(syls))
    with open(os.path.join(B.LEX, "overlay-add.tsv"), encoding="utf-8") as f:
        for l in f:
            r, w = l.split("\t")[:2]
            over[w].add(r.replace("-", " "))
    hard = collections.defaultdict(set)
    for name in ("sandhi-add.tsv", "names-add.tsv"):
        with open(os.path.join(B.LEX, name), encoding="utf-8") as f:
            for l in f:
                r, w = l.split("\t")[:2]
                hard[w].add(r.replace("-", " "))
    return {w: frozenset(r) for w, r in over.items()}, {w: frozenset(r) for w, r in hard.items()}


@functools.lru_cache(maxsize=1)
def reading_tables():
    """(辭典詞目（簡編本與萌典）, {破音字: 候選讀音（排序）})：破音字＝小麥破音字表的字加基底單字詞條有兩個以上讀音的字（「一」「不」不算）。要 SHANJIE_MOEDICT、SHANJIE_HETERO。"""
    import readings as R  # noqa: E402
    dict_words = frozenset(B.bo.load_concised()) | frozenset(R.moe_primary())
    hetero = dict(l.split() for l in open(R.need(R.HETERO, "SHANJIE_HETERO"), encoding="utf-8") if len(l.split()) == 2)
    cand = collections.defaultdict(set)
    for syls, entries in B.base_lexicon().by_reading.items():
        if len(syls) == 1:
            for w, _ in entries:
                if len(w) == 1:
                    cand[w].add(syls[0])
    poly = {c: sorted(r | ({hetero[c]} if c in hetero else set())) for c, r in cand.items() if len(r) >= 2 or c in hetero}
    poly.update({c: sorted({hetero[c]} | cand.get(c, set())) for c in hetero if c not in poly})
    return dict_words, {c: r for c, r in poly.items() if c not in "一不"}


def read_manual(path, classes):
    """`<pack>-manual.tsv`：`詞<TAB>類別<TAB>備註[<TAB>pin|cand]` → ({詞: 類別}, 指定詞與候選詞的集合, SHA-256)；檔不在＝空。類別要在 classes（細類別名）裡，第四欄只能是 pin 或 cand。
    候選詞另由 manual_cands 讀出（它們和指定詞一樣跳過用量門檻與讓不讓第一名，其餘見 judge_domain、build_domain）。"""
    if not os.path.exists(path):
        return {}, frozenset(), None
    out, pins = {}, set()
    with open(path, encoding="utf-8") as f:
        for n, l in enumerate(f, 1):
            l = l.rstrip("\n")
            if not l.strip() or l.startswith("#"):
                continue
            cols = l.split("\t")
            w = unicodedata.normalize("NFKC", cols[0].strip())
            if not 2 <= len(cols) <= 4 or cols[1].strip() not in classes or (len(cols) == 4 and cols[3].strip() not in (PIN, CAND)) or not B.HAN.match(w):
                raise SystemExit(f"{path}:{n}: expected `word<TAB>class[<TAB>note[<TAB>{PIN}|{CAND}]]` (2–10 Han characters, class one of {'/'.join(classes)}), got {l!r}")
            if w in out:
                raise SystemExit(f"{path}:{n}: duplicate word {w!r}")
            out[w] = classes[cols[1].strip()]
            if len(cols) == 4:
                pins.add(w)
    return out, frozenset(pins), B.sha256_file(path)


def manual_cands(path):
    """`<pack>-manual.tsv` 第四欄是 cand 的詞（NFKC，同 read_manual）；檔不在＝空。格式由 read_manual 檢查。"""
    if not os.path.exists(path):
        return frozenset()
    with open(path, encoding="utf-8") as f:
        rows = [l.rstrip("\n").split("\t") for l in f if l.strip() and not l.startswith("#")]
    return frozenset(unicodedata.normalize("NFKC", c[0].strip()) for c in rows if len(c) == 4 and c[3].strip() == CAND)


YIELD = "讓位"        # medical-exclude.tsv 第二欄：核准拿掉的已出貨詞（--keep-shipped 的處置，§10.2）；其他類別是分類審查剔除的，不算處置


def read_yielded(path):
    """公開剔除清單裡第二欄是 YIELD 的字串（NFKC）；檔不在＝空。"""
    if not path or not os.path.exists(path):
        return frozenset()
    with open(path, encoding="utf-8") as f:
        rows = [l.rstrip("\n").split("\t") for l in f if l.strip() and not l.startswith("#")]
    return frozenset(unicodedata.normalize("NFKC", c[0].strip()) for c in rows if len(c) >= 2 and c[1].strip() == YIELD)


def read_shipped(d, tag):
    """`--keep-shipped DIR`：DIR 裡已出貨的詞包 → {"words": {詞: (讀音, 身分)}, "boost": {(讀音, 詞): 身分}, "scores": {字數: 分數}, "variants": {詞: [變調列的讀音]}, "files": {檔名: SHA-256}}。
    scores 是那個字數的列還沒扣同讀音的先後與候選詞的扣分以前的分數，從最高的一列推回來。
    身分是 general、pin 或 cand：詞包列看 <tag>-sources.tsv 的備註欄，加分列看備註是不是以 pin 開頭。含「一」「不」的詞有兩列（主要列在前、變調列緊接其後），讀音記主要列。"""
    paths = {n: os.path.join(d, f"{tag}-{n}.tsv") for n in ("add", "boost", "sources")}
    miss = [p for p in paths.values() if not os.path.isfile(p)]
    if miss:
        raise SystemExit(f"--keep-shipped: missing {', '.join(miss)}")
    with open(paths["sources"], encoding="utf-8") as f:
        notes = {c[0]: set(c[-1].split(",")) for c in (l.rstrip("\n").split("\t") for l in f)}
    kind = lambda note: CAND if CAND in note else PIN if PIN in note else "general"
    words, scores, variants = {}, {}, {}
    with open(paths["add"], encoding="utf-8") as f:
        for l in f:
            if l.strip() and not l.startswith("#"):
                r, w, s = l.split("\t")[:3]
                if w in words:                                          # the main row comes first (build_overlay.overlay_rows)
                    variants.setdefault(w, []).append(r.replace("-", " "))
                words.setdefault(w, (r.replace("-", " "), kind(notes.get(w, ()))))
                s = round(float(s) + (BONUS + B.NEW_BEHIND_SHIPPED if words[w][1] == CAND else 0), 8)
                scores[len(w)] = max(scores.get(len(w), s), s)
    boost = {(c[1], c[0]): PIN if c[3].startswith(PIN) else "general" for c in B.read_tsv(paths["boost"])}
    return {"words": words, "boost": boost, "scores": scores, "variants": variants, "files": {os.path.basename(p): B.sha256_file(p) for p in paths.values()}}


def read_classes(path, classes):
    """`--classes` 分類檔 `字串<TAB>類別` → ({字串: 粗類別}, SHA-256)；分類檔給的細類別照 classes 併成四類，NOT_CONTENT 的類別原樣留著（只計數）。"""
    out = {}
    with open(path, encoding="utf-8") as f:
        for n, l in enumerate(f, 1):
            l = l.rstrip("\n")
            if not l.strip() or l.startswith("#"):
                continue
            cols = l.split("\t")
            c = cols[1].strip() if len(cols) >= 2 else ""
            if c not in classes and c not in NOT_CONTENT:
                raise SystemExit(f"{path}:{n}: unknown class {c!r}")
            out[unicodedata.normalize("NFKC", cols[0].strip())] = classes.get(c, c)
    return out, B.sha256_file(path)


def read_wiki_counts(path):
    """it_wiki_counts.py 的輸出：第一行 `# dump_sha256=… candidates_sha256=… tool_commit=…`，之後 `字串<TAB>次數` → (檔頭, {字串: 次數})。"""
    with open(path, encoding="utf-8") as f:
        first = f.readline().rstrip("\n")
        head = dict(kv.split("=", 1) for kv in first.lstrip("# ").split() if "=" in kv)
        if not first.startswith("#") or not head.get("candidates_sha256"):
            raise SystemExit(f"{path}: the first line must be `# dump_sha256=… candidates_sha256=… tool_commit=…` (tools/it_wiki_counts.py)")
        return head, {s: int(n) for s, n in (l.rstrip("\n").split("\t") for l in f if l.strip())}


def filter_domain(cands, tag, mainland, legal_names, simp, keep=frozenset()):
    """§10 候選字串：簡體專用字的不收；大陸寫法清單裡的不收，除非也出現在台灣來源；醫學詞包另外剔除法規名稱清單裡的字串（歸法律詞包）。
    keep：已出貨的詞（--keep-shipped），不查簡體專用字：那張表由詞庫推出來，換詞庫就會變，不該因此少掉已出貨的詞。回傳 (候選, 各規則擋下的數量)。"""
    st, out = collections.Counter(), {}
    for w, srcs in cands.items():
        if w not in keep and any(c in simp for c in w):
            st["dropped_simplified"] += 1
        elif w in mainland and not srcs & set(DOMAIN[tag]["taiwan_src"]):
            st["dropped_mainland"] += 1
        elif w in legal_names:
            st["dropped_legal_names"] += 1
        else:
            out[w] = srcs
    return out, dict(st)


def threshold_rules(w, nums, cands, wiki, spec):
    """用量門檻的三條（整棵樹、領域樹、中文維基），各自過了沒有；nums 是 prepare_domain 的 {詞: (整棵文章, 整棵討論區, 領域文章, 領域討論區)}。"""
    n = nums[w]
    return (n[1] >= MIN_BOARDS and n[0] >= MIN_ARTICLES, n[3] >= DOMAIN_MIN_BOARDS and n[2] >= DOMAIN_MIN_ARTICLES,
            bool(cands[w] & set(spec["wiki_src"])) and wiki.get(w, 0) >= WIKI_MIN)


def stays(w, base_over, keep_rd, fixed):
    """已出貨的詞進了主詞庫，但主詞庫沒有詞包列要用的讀音（人工確認的優先，沒有就是出貨的）：詞包列照留，不然那個讀音打不出這個詞。"""
    r = " ".join(fixed[w]) if w in fixed else (keep_rd or {}).get(w)
    return w in base_over and w in (keep_rd or {}) and r not in base_over[w]


def soft_pins(soft, base_over, keep_rd, readings_tsv):
    """`--cand-source` 裡跳過用量門檻的詞：會成為詞包列的，也就是不在主詞庫的，加上 stays 的。"""
    fixed = IT.read_fixed(readings_tsv) if readings_tsv else {}
    return frozenset(w for w in soft if w not in base_over or stays(w, base_over, keep_rd, fixed))


def prepare_domain(tag, cands, call, cdom, wiki, base_over, hard, packwords, pins, readings=None, readings_tsv=None, skip=frozenset(), pin_dup_ok=frozenset(), later=frozenset(), keep_rd=None, moved=None):
    """去重、用量門檻（三條，任一條過就算；指定詞不看）、基底與疊加層已有的詞改走加分表、讀音。call、cdom：{字串: (文章, 討論區)}（整棵樹、領域樹）；wiki：{字串: 中文維基次數}；
    skip：{(讀音, 詞)}，已在別的加分表的列；pin_dup_ok：允許依 PACK-DUP 與他包共存的指定詞集合（僅限 DOMAIN[tag]["allow_pin_dup"]）；later：後建的詞包已有的詞（LATER_PACKS），不收成列（指定詞也不收）；
    keep_rd：{已出貨的詞: 出貨的讀音}，取代讀音工具的結果（人工確認的 readings_tsv 仍優先），換詞庫不該默默改掉出貨的讀音；moved 給了就記 {詞: (出貨的, 工具現在的)}。
    回傳 (新詞 {詞: 讀音 list}, 檢查旗標, 加分表候選 {詞: [讀音]}, 數字 {詞: (整棵文章, 整棵討論區, 領域文章, 領域討論區)}, 統計, 讀不出的詞, 確認讀音取代的數量)。"""
    spec = DOMAIN[tag]
    st = {"candidates": len(cands)}
    words = bsorted(cands)
    st["dedupe_sandhi_names"] = sum(w in hard for w in words)
    words = [w for w in words if w not in hard]
    pin_dup = {w for w in words if w in packwords and spec.get("allow_pin_dup") and w in pin_dup_ok}
    st["dedupe_packs"] = sum(w in packwords and w not in pin_dup for w in words)
    if pin_dup:
        st["pin_pack_dup"] = len(pin_dup)
    words = [w for w in words if w not in packwords or w in pin_dup]
    nums = {w: (*call.get(w, (0, 0)), *cdom.get(w, (0, 0))) for w in words}
    rules = {w: threshold_rules(w, nums, cands, wiki, spec) for w in words}
    ok = [w for w in words if w in pins or any(rules[w])]
    st.update(below_threshold=len(words) - len(ok), passed_all_tree=sum(rules[w][0] for w in ok), passed_domain_tree=sum(rules[w][1] for w in ok),
              passed_wiki=sum(rules[w][2] for w in ok), passed_pin_only=sum(w in pins and not any(rules[w]) for w in ok))
    fixed = IT.read_fixed(readings_tsv) if readings_tsv else {}
    stay = {w for w in ok if stays(w, base_over, keep_rd, fixed)}
    if stay:
        st["shipped_other_reading"] = len(stay)
    lexrd = {w: sorted(r for r in base_over[w] if (r, w) not in skip) for w in ok if w in base_over and w not in stay}
    st["boost_candidates"] = sum(bool(v) for v in lexrd.values())
    st["dropped_boost_listed"] = sum(not v for v in lexrd.values())
    lexrd = {w: v for w, v in lexrd.items() if v}
    new = [w for w in ok if w not in base_over or w in stay]
    if later:
        st["dedupe_later_packs"] = sum(w in later for w in new)
        new = [w for w in new if w not in later]
    rd = (readings or B.make_readings)(new)
    for w in new:
        r = (keep_rd or {}).get(w)
        if r and (w not in rd or " ".join(rd[w][0]) != r):
            if moved is not None:
                moved[w] = (r, " ".join(rd[w][0]) if w in rd else "")
            rd[w] = (r.split(), rd[w][1] if w in rd else True)
    overridden = 0
    for w, r in fixed.items():
        if w in new:
            if len(r) != len(w):
                raise SystemExit(f"{readings_tsv}: {w} has {len(r)} syllables")
            overridden += w in rd and rd[w][0] != r
            rd[w] = (r, False)
    unread = [w for w in new if w not in rd]
    new = [w for w in new if w in rd]
    st["unreadable"], st["admitted"] = len(unread), len(new)
    return {w: rd[w][0] for w in new}, {w: rd[w][1] for w in new}, lexrd, nums, st, unread, overridden


def domain_pairs(reading, lexrd):
    """解碼的 (詞, 讀音) 清單：新詞的讀音，加上加分表候選在詞庫裡的每個讀音。"""
    return [(w, reading[w]) for w in bsorted(reading)] + [(w, r.split()) for w in bsorted(lexrd) for r in lexrd[w]]


def domain_x_rows(reading, lexrd, decode):
    """(詞, 讀音, 聊天第一名 X, 書面第一名)，照 domain_pairs 的順序；聊天與書面各解一次。"""
    pairs = domain_pairs(reading, lexrd)
    return [(w, " ".join(s), x, f) for (w, s), x, f in zip(pairs, decode(pairs, "chat"), decode(pairs, "formal"))]


def reading_paths(words, check, tables):
    """§10 讀音三條路：辭典詞目走辭典路；詞裡沒有破音字、工具沒標 CHECK（確認過的讀音不再是 CHECK）走單音字路；其餘走破音字路（要人工核對）。回傳 {詞: 路徑名}。"""
    dict_words, poly = tables
    return {w: "dictionary" if w in dict_words else "heteronym" if check[w] or any(c in poly for c in w) else "single" for w in words}


def reading_check_text(reading, paths, fixed, poly):
    """build/<pack>-pack/reading-check.tsv：走破音字路的詞，`詞<TAB>工具讀音<TAB>confirmed|pending<TAB>字@位置:候選讀音,…`（confirmed＝已在 <pack>-readings.tsv）；paths 有哪些詞就列哪些詞。"""
    out = []
    for w in bsorted(paths):
        if paths[w] == "heteronym":
            cands = ";".join(f"{c}@{i}:{','.join(poly[c])}" for i, c in enumerate(w, 1) if c in poly)
            out.append(f"{w}\t{' '.join(reading[w])}\t{'confirmed' if w in fixed else 'pending'}\t{cands}\n")
    return "".join(out)


def wins(w, x, nums, c2dom, wiki):
    """§10 讓不讓第一名：比領域樹文章數，候選 > X 才收；兩邊都 0 時比中文維基次數（候選嚴格較多才收）。回傳 (收不收, 比法, 候選的數, X 的數)。"""
    if x not in c2dom:
        raise SystemExit(f"{x!r} (first place of {w!r}) is not in the second domain-tree counts file: the counts file does not match the X strings file")
    cd, xd = nums[w][2], c2dom[x][0]
    if cd == 0 and xd == 0:
        if x not in wiki:
            raise SystemExit(f"{x!r} (first place of {w!r}) is not in the wiki counts: count the X strings file too (--wiki-counts takes one file per strings file)")
        return wiki.get(w, 0) > wiki[x], "wiki", wiki.get(w, 0), wiki[x]
    return cd > xd, "domain", cd, xd


CAND_SKIPS = ("same_reading", "already_right", "x_other_pack", "x_not_fewer", "x_not_fewer_wiki")     # the rules a candidate word skips (§10.2 第 6 點)


def judge_domain(tag, nums, reading, lexrd, xt, c2dom, wiki, packwords, plus=(), pins=frozenset(), cands=frozenset(), maybe=frozenset(), out=None, keep_words=frozenset(), keep_boost=frozenset()):
    """新詞的規則（和 judge 同一套次序，換了比法）與加分表。xt：{(詞, 讀音): (聊天第一名, 書面第一名)}。
    新詞：同讀音只留領域樹文章多的（同數比整棵樹，再依字串；處置檔 `+` 列的兩個都留）；指定詞過了同讀音就收；聊天與書面都已經對的不收；X 是別的詞包的詞不收；其餘比用量。
    加分表：詞庫讀音上聊天第一名不是它（指定詞：聊天或書面任一個第一名不是它），指定詞就收，其餘 X 是別的詞包的詞不收、比用量勝過 X 才收。
    指定詞的記錄：聊天或書面任一個第一名不是它就記，X 是聊天第一名（聊天第一名就是它時是書面第一名）；firsts 另記每個指定詞每個讀音的 (聊天第一名, 書面第一名)，(c) 的例外依它分設定判斷。
    候選詞（cands，§10.2 第 6 點）：一定收，不受同讀音限制（和非候選詞或別的候選詞同讀音都留，次序由 build_domain 排在非候選詞之後），不收加分列，不記 firsts（所以沒有保護列、(c) 沒有例外），記錄的類別是 cand。
    maybe（`--cand-source` 裡過了用量門檻的詞）：先照一般詞判，收了就是一般詞（和沒有 `--cand-source` 時相同）；被候選詞會跳過的規則（CAND_SKIPS）丟掉的改當候選詞。
    keep_words、keep_boost（`--keep-shipped`）：已出貨的非候選詞與加分列 (讀音, 詞)，「已經打得對」不是丟掉它們的理由，其他規則照舊。
    out 給了就寫 out["cands"]＝最後的候選詞集合（cands 加上改當候選詞的 maybe）。
    回傳 (留下的新詞, 加分表 {(讀音, 詞): 備註}, 記錄 {(讀音, 詞): (X, 比法, 候選的數, X 的數, 一般、pin 或 cand)}, 丟掉的 [(詞, 原因, 對方, 候選數, 對方數)], firsts {(讀音, 詞): (聊天, 書面)})。"""
    best = {}                       # the winner of each reading among the non-candidates (candidates take no part, TFDA-ALL §3.4)
    for w in sorted((w for w in reading if w not in cands), key=lambda w: (-nums[w][2], -nums[w][0], w.encode())):
        best.setdefault(tuple(reading[w]), w)

    def paired(w):
        rs = " ".join(reading[w])
        return any(r == rs and w in (a, b) and (b if w == a else a) in reading and " ".join(reading[b if w == a else a]) == rs for r, a, b in plus)
    kept, dropped, rec, boost, firsts = [], [], {}, {}, {}

    def pin_x(w, x, f):
        return x if x != w else f
    # The non-candidates first: their outcome does not depend on the candidates. A candidate then gives its reading only to a kept word.
    for w in bsorted(w for w in reading if w not in cands):
        rs = " ".join(reading[w])
        x, f = xt[(w, rs)]
        win = best[tuple(reading[w])]
        if w != win and not paired(w):
            dropped.append((w, "same_reading", win, nums[w][2], nums[win][2]))
        elif w in pins:
            kept.append(w)
            firsts[(rs, w)] = (x, f)
            if x != w or f != w:
                px = pin_x(w, x, f)
                rec[(rs, w)] = (px, "pin", nums[w][2], c2dom[px][0] if px in c2dom else 0, "pin")
        elif x == w and f == w:
            if w in keep_words:
                kept.append(w)
            else:
                dropped.append((w, "already_right", x, nums[w][2], nums[w][2]))
        elif x == w:
            kept.append(w)
        elif x in packwords:
            dropped.append((w, "x_other_pack", x, nums[w][2], c2dom.get(x, (0, 0))[0]))
        else:
            ok, how, cn, xn = wins(w, x, nums, c2dom, wiki)
            if ok:
                kept.append(w)
                rec[(rs, w)] = (x, how, cn, xn, "general")
            else:
                dropped.append((w, "x_not_fewer" if how == "domain" else "x_not_fewer_wiki", x, cn, xn))
    # A `--cand-source` word the general rules dropped for a reason a candidate skips becomes a candidate (TFDA-ALL §3.1); one they kept stays general.
    conv = {d[0] for d in dropped if d[0] in maybe and d[1] in CAND_SKIPS}
    dropped = [d for d in dropped if d[0] not in conv]
    allc = frozenset(cands) | conv
    # Candidates keep their reading whatever else reads the same (TFDA-ALL §3.4): their rows are demoted and ordered after every non-candidate,
    # so a word first without the pack stays first, and (c) still drops a candidate that pushes an existing word off first.
    for w in bsorted(allc & set(reading)):
        rs = " ".join(reading[w])
        x, f = xt[(w, rs)]
        kept.append(w)
        rec.pop((rs, w), None)
        if x != w or f != w:
            px = pin_x(w, x, f)
            rec[(rs, w)] = (px, "cand", nums[w][2], c2dom[px][0] if px in c2dom else 0, "cand")
    if out is not None:
        out["cands"] = allc
    kept = bsorted(kept)
    boost_why = {}
    if out is not None:
        out["boost_why"] = boost_why
    for w in bsorted(lexrd):
        if w in cands:          # already in the lexicon: a candidate as it is, no boost row
            continue
        for r in lexrd[w]:
            x, f = xt[(w, r)]
            if x == w and (w not in pins or f == w):
                if (r, w) in keep_boost:
                    boost[(r, w)] = "pin" if w in pins else "kept; already first"
                    if w in pins:
                        firsts[(r, w)] = (x, f)
                continue
            if w in pins:
                px = pin_x(w, x, f)
                firsts[(r, w)] = (x, f)
                boost[(r, w)] = f"pin; X={px}"
                rec[(r, w)] = (px, "pin", nums[w][2], c2dom[px][0] if px in c2dom else 0, "pin")
            elif x in packwords:
                dropped.append((w, "boost_x_other_pack", x, nums[w][2], c2dom.get(x, (0, 0))[0]))
                boost_why[(r, w)] = dropped[-1][1:]
            else:
                ok, how, cn, xn = wins(w, x, nums, c2dom, wiki)
                if ok:
                    boost[(r, w)] = f"{how} {cn} vs {xn}; X={x}"
                    rec[(r, w)] = (x, how, cn, xn, "general")
                else:
                    dropped.append((w, "boost_x_not_fewer" if how == "domain" else "boost_x_not_fewer_wiki", x, cn, xn))
                    boost_why[(r, w)] = dropped[-1][1:]
    return kept, boost, rec, dropped, firsts


def boost_text(tag, boost):
    """加分表：照 word-boost.tsv 的欄位（`詞<TAB>讀音<TAB>base<TAB>備註`），依讀音與詞的位元組排序。"""
    return BOOST_HEAD.format(tag=tag) + "".join(f"{w}\t{r}\tbase\t{boost[(r, w)]}\n" for r, w in sorted(boost, key=lambda k: (k[0].encode(), k[1].encode())))


PROTECT_HEAD = ("# Rerank-protect table of the {tag} pack (docs/spec/lexicon-and-packs.md §2.12, §10); loaded only while the pack is on, same columns as\n"
                "# data/lexicon/rerank-protect.tsv: the pack's pinned words, which the semantic rerank may not take out of the n-gram's first choice.\n")
WHOLE_HEAD = "# Fourth column `whole`: protected only when the word is typed alone; inside a sentence the rerank may change it.\n"


def protect_text(tag, words, reading, boost, firsts, auto_protect=None):
    """`<pack>-protect.tsv`：每個收進來的指定詞一列（詞包列的指定詞用它的讀音，加分表的指定詞每個加分讀音一列），
    若給了 auto_protect（{(讀音, 詞): 備註}，供會意重排自動保護詞包用），聯集納入；同鍵以 pin 備註為先，依讀音與詞的位元組排序；
    備註 `pin; X=<聊天第一名，聊天第一名就是它時書面第一名>`，兩個都是它自己時只寫 `pin`。
    `protect_whole` 的詞包（醫學）每列多第四欄 `whole`：只有單獨打這個詞時才保護，句子裡交給會意（docs/spec/decoder.md §7）。firsts：judge_domain 的 {(讀音, 詞): (聊天, 書面)}，只有指定詞。"""
    pin_keys = {(" ".join(reading[w]), w) for w in words if (" ".join(reading[w]), w) in firsts} | {k for k in boost if k in firsts}
    auto = auto_protect or {}
    keys = pin_keys | set(auto)

    def note(r, w):
        if (r, w) in pin_keys:
            x, f = firsts[(r, w)]
            px = x if x != w else f
            return "pin" if px == w else f"pin; X={px}"
        return auto[(r, w)]
    head, end = (PROTECT_HEAD + WHOLE_HEAD, "\twhole\n") if DOMAIN[tag].get("protect_whole") else (PROTECT_HEAD, "\n")
    return head.format(tag=tag) + "".join(f"{w}\t{r}\t{note(r, w)}{end}" for r, w in sorted(keys, key=lambda k: (k[0].encode(), k[1].encode())))


def domain_rerank_prober(tag, packs_dir=PACKS, sentences_path=None):
    """會意重排自動保護探測器（docs/spec/lexicon-and-packs.md §12）：以最終 settled 的 <tag>-add.tsv 與 <tag>-boost.tsv（空保護表）
    與出貨模型（bigram.sjlm、tinylm.sjtl、colloquial.sjlm）在預設詞包＋<tag> 下比對 n-gram 與 standard/aggressive 重排，
    回傳 {(讀音, 詞): 備註}：涵蓋 (a) protect_pool 單詞列與 (b) sentences_path 語境句中 n-gram 命中卻遭重排改壞的詞。"""
    names = DOMAIN[tag].get("decode_alt") or DOMAIN[tag]["decode"]
    suffixes = ("-add.tsv", "-boost.tsv", "-protect.tsv")
    lm_dir = os.path.dirname(B.LM)
    tinylm = os.path.join(lm_dir, "tinylm.sjtl")
    colloq = os.path.join(lm_dir, "colloquial.sjlm")
    if not os.path.exists(tinylm):
        raise SystemExit(f"{tinylm} is missing (auto_protect needs the shipping tinylm model)")

    def run_picks(rows_file, profile, d, level=None):
        out = os.path.join(d, f"picks-{profile}-{level or 'ng'}.tsv")
        cmd = [B.eval_bin(), "--lm", B.LM, "--profile", profile, "--rows", rows_file, "--picks", out,
               "--packs", ",".join([*names, tag]), "--packs-dir", d, "--threads", str(B.THREADS), *IT.SHIP_ARGS]
        if level is not None:
            cmd += ["--tinylm", tinylm, "--rerank-level", level]
            if profile == "chat" and os.path.exists(colloq):
                cmd += ["--colloquial-core", colloq]
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        picks = {}
        with open(out, encoding="utf-8") as f:
            for l in f:
                i, _, chosen = l.rstrip("\n").split("\t")
                picks[int(i)] = chosen
        return picks

    def probe(add_text, boost_t, protect_pool, sentences=None):
        sent_path = sentences if sentences is not None else sentences_path
        pool = sorted(protect_pool, key=lambda k: (k[0].encode(), k[1].encode()))
        if not pool:
            return {}
        auto = {}
        with tempfile.TemporaryDirectory() as d:
            for name in names:
                for suffix in suffixes:
                    src = os.path.join(packs_dir, name + suffix)
                    if os.path.exists(src):
                        shutil.copy(src, os.path.join(d, name + suffix))
            with open(os.path.join(d, f"{tag}-add.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write(add_text)
            with open(os.path.join(d, f"{tag}-boost.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write(boost_t)
            # Empty protect table so we measure every term TinyLM would alter without protection.
            with open(os.path.join(d, f"{tag}-protect.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write(PROTECT_HEAD.format(tag=tag))
            iso_rows = os.path.join(d, "iso-rows.txt")
            with open(iso_rows, "w", encoding="utf-8", newline="\n") as f:
                f.writelines(f"|{w}|{r}\n" for r, w in pool)
            for profile in ("chat", "formal"):
                ng = run_picks(iso_rows, profile, d, level=None)
                for level in ("standard", "aggressive"):
                    rr = run_picks(iso_rows, profile, d, level=level)
                    for idx, (r, w) in enumerate(pool, 1):
                        if ng.get(idx) == w and rr.get(idx) != w:
                            auto.setdefault((r, w), f"auto-rerank; {profile}/{level}: X={rr.get(idx, '')}")
            if sent_path:
                sents = []
                with open(sent_path, encoding="utf-8") as f:
                    for l in f:
                        l = l.rstrip("\n")
                        if not l.strip() or l.startswith("#"):
                            continue
                        parts = l.split("|")
                        if len(parts) >= 3:
                            sents.append((l, parts[2].strip().split()))
                if sents:
                    sent_rows = os.path.join(d, "sent-rows.txt")
                    with open(sent_rows, "w", encoding="utf-8", newline="\n") as f:
                        f.writelines(raw + "\n" for raw, _ in sents)
                    pool_by_syls = collections.defaultdict(list)
                    for r, w in pool:
                        pool_by_syls[tuple(r.split())].append((r, w))
                    max_l = max(len(k) for k in pool_by_syls)
                    for profile in ("chat", "formal"):
                        ng = run_picks(sent_rows, profile, d, level=None)
                        for level in ("standard", "aggressive"):
                            rr = run_picks(sent_rows, profile, d, level=level)
                            for idx, (_, syls) in enumerate(sents, 1):
                                g, p = ng.get(idx, ""), rr.get(idx, "")
                                if g == p or len(g) != len(syls) or len(p) != len(syls):
                                    continue
                                n = len(syls)
                                for i in range(n):
                                    for ln in range(2, min(max_l, n - i) + 1):
                                        key = tuple(syls[i:i + ln])
                                        for r, w in pool_by_syls.get(key, ()):
                                            if g[i:i + ln] == w and p[i:i + ln] != w:
                                                auto.setdefault((r, w), f"auto-rerank-ctx; {profile}/{level}: X={p[i:i + ln]}")
        return auto
    return probe


def boost_pairs(path):
    """加分表檔裡的 {(讀音, 詞)}；檔不在＝空。"""
    return {(r[1], r[0]) for r in B.read_tsv(path)} if os.path.exists(path) else set()


def domain_decoder(tag, packs_dir=PACKS, names=None):
    """decode(pairs, 設定, 詞包資料夾=None)：出貨 CLI 解碼，開 DOMAIN[tag]["decode"] 的詞包（這些詞包的加分表也跟著進資料夾，CLI 依 `--packs` 讀）；
    詞包資料夾（detect_collisions 寫的臨時資料夾，裡面是 {tag}-add.tsv 與 {tag}-boost.tsv）給了就是「開」那次，`--packs` 多帶 tag。回傳第一名。
    names：開哪些詞包，預設 DOMAIN[tag]["decode"]；法律詞包的第二組衝突偵測給 DOMAIN["legal"]["decode_alt"]（只開預設詞包）。
    ponytail: `--packs medical|legal` 要評測 CLI 有這兩個位元（PR-0）；沒有時真解碼會被 CLI 拒絕，單元測試用假解碼器。"""
    names = DOMAIN[tag]["decode"] if names is None else names
    # The protect table travels with the pack files (PACK-PROTECT). These decodes run the n-gram only (no --tinylm), so the table changes no first
    # place here: the n-gram's first choice holding a protected word is what the app keeps where the word is protected (a `whole` row: only typed alone).
    suffixes = ("-add.tsv", "-boost.tsv", "-protect.tsv")
    for name in names:
        if not os.path.exists(os.path.join(packs_dir, name + "-add.tsv")):
            raise SystemExit(f"{packs_dir}/{name}-add.tsv is missing (the shipping decode needs the {', '.join(names)} packs)")

    def decode(pairs, profile, pack=None):
        with tempfile.TemporaryDirectory() as d:
            for name in names:
                for suffix in suffixes:
                    if os.path.exists(os.path.join(packs_dir, name + suffix)):
                        shutil.copy(os.path.join(packs_dir, name + suffix), os.path.join(d, name + suffix))
            if pack:
                for suffix in suffixes:
                    if os.path.exists(os.path.join(pack, tag + suffix)):
                        shutil.copy(os.path.join(pack, tag + suffix), os.path.join(d, tag + suffix))
            rows, dump = os.path.join(d, "rows.txt"), os.path.join(d, "dump.txt")
            with open(rows, "w", encoding="utf-8") as f:
                f.writelines(f"|{w}|{' '.join(syls)}\n" for w, syls in pairs)
            subprocess.run([B.eval_bin(), "--lm", B.LM, "--profile", profile, "--rows", rows, "--dump", dump, "--packs", ",".join([*names, *([tag] if pack else [])]),
                            "--packs-dir", d, "--threads", str(B.THREADS), *IT.SHIP_ARGS], check=True, stdout=subprocess.DEVNULL)
            first = {}
            with open(dump, encoding="utf-8") as f:
                for l in f:
                    r, k, w, _ = l.rstrip("\n").split("\t")
                    if k == "1":
                        first[int(r)] = w
            assert len(first) == len(pairs), "the evaluation CLI skipped rows"
            return [first[i + 1] for i in range(len(pairs))]
    return decode


def build_domain(tag, cands, call, cdom, wiki, x_table, c2dom, decode, base_over, hard, packwords, classes, readings=None, collisions_tsv=None, readings_tsv=None,
                 sc=None, info=None, exclude=frozenset(), pins=frozenset(), boost_skip=frozenset(), cand_words=frozenset(), soft=frozenset(), soft_ex=frozenset(), decode_alt=None,
                 rerank_probe=None, later=frozenset(), formal_margin=0, gate=False, boost_confirmed=False, prior=None, yielded=frozenset()):
    """最後一段（醫學、法律、命理）。x_table：read_x 的列 (詞, 讀音, X, 書面第一名)；classes：{詞: 粗類別}（`<pack>-manual.tsv` 與分類檔）。
    回傳 (檔案, manifest, 未處置的 (a)(b) 衝突, 丟掉的 [(詞, 原因, 對方, 候選數, 對方數)], 讀不出的詞, 被 (c) 規則丟掉的 ldrop)。
    (c) 的例外讀 x 記錄（聊天、主要讀音上被擠下的正是這個讀音比過用量而輸的 X，指定詞擠下自己的 X 一律不算，加分也不拿掉）；加分詞擠下別的既有詞就從加分表拿掉，重跑到沒有為止。
    soft（`--cand-source` 的字串，TFDA-ALL）：不在詞庫的跳過用量門檻；過了門檻、不在公開剔除清單的先照一般詞判（收了就是一般詞，(c) 丟掉時改當候選詞再判一次），
    later、formal_margin、gate、boost_confirmed、prior、yielded 是醫學詞包的規則（§10.2），預設都關：後建詞包已有的詞、書面讓位的倍數、分類關卡、加分只給確認過的讀音、已出貨的詞包（read_shipped）、
    核准拿掉的已出貨詞。info["lost"] 是少掉的已出貨列（lost_rows），info["unclassified"] 是分類關卡擋下的新詞。
    其餘當候選詞（cand_words 的規則）。soft_ex：soft 裡在公開剔除清單的（呼叫端已從 exclude 拿掉；它們直接當候選詞，也不進 (b) 的參考名單）。"""
    collisions_tsv = collisions_tsv or os.path.join(PACKS, f"{tag}-collisions.tsv")
    soft = frozenset(soft) - pins
    true_pins = frozenset(pins) - frozenset(cand_words)
    moved = {}
    keep_rd = {w: r for w, (r, _) in prior["words"].items()} if prior else None
    new0, check0, lexrd, nums, st, unread, overridden = prepare_domain(tag, cands, call, cdom, wiki, base_over, hard, packwords, pins | soft_pins(soft, base_over, keep_rd, readings_tsv),
                                                                       readings, readings_tsv, boost_skip, pin_dup_ok=true_pins, later=later, keep_rd=keep_rd, moved=moved)
    if sorted((w, r) for w, r, *_ in x_table) != sorted(((w, " ".join(s)) for w, s in domain_pairs(new0, lexrd))):
        raise SystemExit(f"the candidates, counts or readings are not the ones {tag}-x-decode.tsv was made from: run --emit-x again")
    xt = {(w, r): (x, f) for w, r, x, f in x_table}
    pins = frozenset(w for w in pins if w in nums)
    cand_words = frozenset(w for w in cand_words if w in pins)
    st["pinned"] = len(pins - cand_words)
    soft_in = soft & set(new0)
    passed = frozenset(w for w in soft_in if any(threshold_rules(w, nums, cands, wiki, DOMAIN[tag])))
    soft_c = (soft_in - passed) | (soft_in & soft_ex)      # candidates from the start; `passed - soft_ex` is judged as general words first
    ship_words = prior["words"] if prior else {}
    # A shipped candidate stays one, whatever source it still comes from; only the hand list makes it a general word.
    soft_c |= {w for w in new0 if ship_words.get(w, ("", ""))[1] == CAND and w not in pins and "manual" not in cands[w]}
    unclassified = frozenset()
    if gate:
        # Class gate (§10.2): a new pack row needs a content class. The reviewed ones (hand list, shipped rows) and the candidates do not. A new
        # `--cand-source` word without a class is a candidate; any other is held back for the class review, before it can take a reading or be a (b) reference.
        content_classes = set(DOMAIN[tag]["classes"].values())
        bare = {w for w in new0 if w not in pins and w not in soft_c and w not in ship_words and "manual" not in cands[w] and classes.get(w) not in content_classes}
        soft_c |= bare & soft_in
        unclassified = frozenset(bare - soft_in - set(exclude))
        st["unclassified_new"] = len(unclassified)
    st["passed_pin_only"] -= len(soft_in - passed)
    if soft:
        st.update(cand_source_new=len(soft_in), cand_source_passed=len(passed), cand_source_over_exclude=len(soft_in & soft_ex))
    sc = sc or {k: round(v + BONUS, 8) for k, v in B.scores(B.base_lexicon()).items()}
    # The length scores are percentiles of the lexicon, so a larger lexicon lowers them all; a rebuild must not weaken every shipped row at once.
    sc = {**sc, **(prior or {}).get("scores", {})}
    excluded, decided = B.read_collisions(collisions_tsv)
    reading, check = {w: r for w, r in new0.items()}, dict(check0)
    st[f"excluded_by_{tag}_collisions_tsv"] = sum(w in excluded for w in reading)
    ref = set(reading) - set(exclude) - soft_c - unclassified      # (b) 的參考名單：過了用量門檻、不在詞庫與其他詞包的候選（prepare 已篩），剔除的不算
    st["excluded_by_exclude"] = sum(w in exclude for w in reading) + sum(w in exclude for w in lexrd)
    gone = {**excluded, **{w: None for w in exclude}}
    reading = {w: r for w, r in reading.items() if w not in gone and w not in unclassified}
    lexrd = {w: r for w, r in lexrd.items() if w not in exclude}
    if boost_confirmed and readings_tsv:
        # §10.2 第 8 點: the lexicon may hold a word under a reading nobody uses for it, and a boost there only takes another word's place (塞劑 ㄙㄞˋ ㄐㄧˋ, 賽季).
        # A word with a confirmed reading is boosted on that one alone. Here and not in prepare_domain, so the decode table and the counted strings do not depend on it.
        fixed, kept_rows = IT.read_fixed(readings_tsv), prior["boost"] if prior else {}
        one = {w: [r for r in rs if w not in fixed or r == " ".join(fixed[w]) or (r, w) in kept_rows] for w, rs in lexrd.items()}
        st["boost_other_reading"] = sum(map(len, lexrd.values())) - sum(map(len, one.values()))
        lexrd = {w: rs for w, rs in one.items() if rs}
    plus = [(r[0], r[1], r[2][1:]) for r in (B.read_tsv(collisions_tsv) if os.path.exists(collisions_tsv) else []) if r[2].startswith("+")]
    jout = {}
    words, boost, rec, dropped, firsts = judge_domain(tag, nums, reading, lexrd, xt, c2dom, wiki, packwords, plus, pins, cand_words | soft_c, passed - soft_c, jout,
                                                     keep_words=frozenset(w for w, (_, k) in ship_words.items() if k != CAND),
                                                     keep_boost=frozenset(prior["boost"]) if prior else frozenset())
    cset = set(jout["cands"])                       # the candidates; a general `--cand-source` word joins when (c) drops it
    st["candidate_words"] = len(cset)
    reasons = collections.Counter(d[1] for d in dropped)
    rank = B.collision_rank(B.read_tsv(collisions_tsv) if os.path.exists(collisions_tsv) else [])
    existing = frozenset(base_over) | frozenset(hard) | packwords
    ldrop, bdrop, conv_c = [], 0, set()

    def exempt(r, w, prof, o):
        # A word that won on the count is exempt only in chat (the profile it was compared in), displacing its recorded X. A pin is exempt per
        # profile (§10 指定詞, PACK-PROTECT): displacing its own chat first choice in chat, or its own formal first choice in formal, is never (c).
        if w in cset:           # §10.2 第 6 點：候選詞擠下任何既有詞都是 (c)
            return False
        if (r, w) in firsts:
            return o == firsts[(r, w)][0 if prof == "chat" else 1]
        if formal_margin and prof == "formal" and (r, w) in boost and o not in packwords:
            # §10.2 第 7 點: a boost row serves both profiles, so a word of the lexicon may also displace its recorded formal first choice, when the
            # domain tree favours it clearly. A tone-variant reading has no decode row and stays under (c).
            if xt.get((w, r), (None, None))[1] != o:
                return False
            if o not in c2dom:
                raise SystemExit(f"{o!r} (formal first place of {w!r}) is not in the second domain-tree counts file: run --emit-x again and count its strings")
            return nums[w][2] >= DOMAIN_MIN_ARTICLES and nums[w][2] >= formal_margin * c2dom[o][0]
        if (r, w) not in rec or rec[(r, w)][0] != o:
            return False
        return prof == "chat"

    def with_boost(pack_dir_):
        # The round's boost table and protect table (from the words and boost rows still standing). The decodes are n-gram only, so the protect
        # table does not move a first place there; it is written so the folder holds the round's pack as it would ship.
        if pack_dir_:
            with open(os.path.join(pack_dir_, f"{tag}-boost.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write(boost_text(tag, boost))
            with open(os.path.join(pack_dir_, f"{tag}-protect.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write(protect_text(tag, words, reading, boost, firsts))
        return pack_dir_
    for _ in range(B.LEXICON_RULE_ROUNDS):
        # Candidates come after every non-candidate (TFDA-ALL §3.4), so a non-candidate's place k on each reading, and the k × TIE it loses, is the
        # one it has without them. Likewise the hand-list candidates (`cand`, already in the base build) come before the --cand-source ones, so
        # their rows keep the base build's scores (§5.4).
        late = lambda w: w in cset and w not in cand_words
        pos = {w: i for i, w in enumerate(sorted(reading, key=lambda w: (w in cset, late(w), -nums[w][2], -nums[w][0], w.encode())))}
        nsrc = lambda w: len(pos) - pos[w]
        order = (B.ordered([w for w in words if w not in cset], nsrc, rank, reading) + B.ordered([w for w in words if w in cset and not late(w)], nsrc, rank, reading)
                 + B.ordered([w for w in words if late(w)], nsrc, rank, reading))
        rows = B.pack_rows(order, reading, sc, tag=tag, demote={w: BONUS + B.NEW_BEHIND_SHIPPED for w in words if w in cset})
        back = {}
        if prior:
            rows, back = keep_variants(rows, prior, base_over, tag)
        bw = bsorted({w for _, w in boost})
        dread = {**{w: reading[w] for w in words}, **{w: next(r.split() for r, v in sorted(boost) if v == w) for w in bw}}
        dextra = {**back, **{w: [r.split() for r, v in sorted(boost) if v == w][1:] for w in bw}}       # a variant row put back is decoded like the ones the rule gives
        found = B.detect_collisions(list(words) + bw, dread, rows, ref, lambda pairs, prof, d=None: decode(pairs, prof, with_boost(d)), existing=existing, extra=dextra, pack_file=f"{tag}-add.tsv")
        if decode_alt is not None:   # legal-pack contract §2: the default mask alone as well; both results are disposed of together
            alt = B.detect_collisions(list(words) + bw, dread, rows, ref, lambda pairs, prof, d=None: decode_alt(pairs, prof, with_boost(d)), existing=existing, extra=dextra,
                                      pack_file=f"{tag}-add.tsv")
            for r, v in alt.items():
                found.setdefault(r, []).extend(e for e in v if e not in found[r])
        hit, bhit = {}, {}
        for r, v in sorted(found.items()):
            for e in v:
                w, cond, prof, o, _ = e
                if cond != "c" or exempt(r, w, prof, o):
                    continue
                if w in reading:
                    hit.setdefault(w, (r, e))
                elif (r, w) in boost:
                    bhit.setdefault((r, w), e)
        if not hit and not bhit:
            break
        # A general `--cand-source` word that (c) drops becomes a candidate and is judged again (TFDA-ALL §2: the 16 dropped by (c)).
        conv = {w for w in hit if w in passed and w not in cset}
        for w in conv:
            rs = " ".join(reading[w])
            x, f = xt[(w, rs)]
            rec.pop((rs, w), None)
            if x != w or f != w:
                px = x if x != w else f
                rec[(rs, w)] = (px, "cand", nums[w][2], c2dom[px][0] if px in c2dom else 0, "cand")
        cset |= conv
        conv_c |= conv
        hit = {w: v for w, v in hit.items() if w not in conv}
        ldrop += [(r, w, o, prof) for w, (r, (_, _, prof, o, _)) in sorted(hit.items())] + [(r, w, e[3], e[2]) for (r, w), e in sorted(bhit.items())]
        words = [w for w in words if w not in hit]
        for k in bhit:
            del boost[k]
        bdrop += len(bhit)
    else:
        raise SystemExit(f"type (c) collisions not settled after {B.LEXICON_RULE_ROUNDS} rounds")
    rec = {k: v for k, v in rec.items() if k[1] in set(words) | {w for _, w in boost}}
    keep_now = B.first_named(rank, set(words) | {w for _, w in boost})
    found = {r: [e for e in v if not (e[1] in ("b", "c") and exempt(r, e[0], e[2], e[3]))] for r, v in found.items()}
    found = {r: v for r, v in found.items() if v}
    col = B.open_collisions(found, decided, keep_now, set(), frozenset(), {(r.split("\t")[0].replace("-", " "), r.split("\t")[1]) for r in rows} | set(boost))
    paths = reading_paths(order, check, reading_tables())
    shipped = list(order) + bsorted({w for _, w in boost})
    tally = collections.Counter(classes.get(w, "unclassified") for w in shipped)
    content = tuple(dict.fromkeys(DOMAIN[tag]["classes"].values()))
    boost_t = boost_text(tag, boost)
    auto_protect = {}
    if DOMAIN[tag].get("auto_protect") and rerank_probe is not None:
        # Protect pool = settled non-cand order rows ∪ settled boost rows ∪ domain-admitted base_over lexrd pairs
        # (non-cand_words, even when x == w kept them out of boost, e.g. overlay terms broken by TinyLM rerank).
        # "shipped" (medical): only what the pack ships or pins. Its other lexicon candidates are thousands of everyday words the rerank must stay free to change.
        shipped_pool = DOMAIN[tag].get("protect_pool") == "shipped"
        protect_pool = (
            {(" ".join(reading[w]), w) for w in order if w not in cset}
            | set(boost)
            | {(r, w) for w, rs in lexrd.items() if w not in cand_words and (w in pins or not shipped_pool) for r in rs}
        )
        auto_protect = rerank_probe("".join(rows), boost_t, protect_pool)
    protect_t = protect_text(tag, order, reading, boost, firsts, auto_protect=auto_protect) if auto_protect else protect_text(tag, order, reading, boost, firsts)
    pin_protect_keys = {(" ".join(reading[w]), w) for w in order if (" ".join(reading[w]), w) in firsts} | {k for k in boost if k in firsts}
    srcs = ["word\tclass\tsources\tall_articles\tall_boards\tdomain_articles\tdomain_boards\treading_path\tnote\n"]
    for w in order:
        n = nums[w]
        note = ",".join(x for x in (CAND if w in cset else PIN if w in pins else "", "CHECK" if check[w] else "") if x)
        srcs.append(f"{w}\t{classes.get(w, 'unclassified')}\t{','.join(sorted(cands[w]))}\t{n[0]}\t{n[1]}\t{n[2]}\t{n[3]}\t{paths[w]}\t{note}\n")
    manifest = {
        "words": len(order), "rows": len(rows), "boost_rows": len(boost), "bonus": BONUS,
        "thresholds": {"all_tree": [MIN_BOARDS, MIN_ARTICLES], "domain_tree": [DOMAIN_MIN_BOARDS, DOMAIN_MIN_ARTICLES], "wiki": WIKI_MIN},
        "sources": dict(sorted(collections.Counter(s for w in set(order) | {w for _, w in boost} for s in cands[w]).items())),
        "stages": dict(st, **{"dropped_" + k: reasons.get(k, 0) for k in ("same_reading", "same_reading_base", "already_right", "x_other_pack", "x_not_fewer", "x_not_fewer_wiki", "boost_x_other_pack", "boost_x_not_fewer", "boost_x_not_fewer_wiki")},
                       dropped_by_c_rule=len(ldrop), boost_dropped_by_c_rule=bdrop, **({"cand_source_after_c": len(conv_c)} if soft else {})),
        "classes": {c: tally.get(c, 0) for c in content}, "classes_other": {c: n for c, n in sorted(tally.items()) if c not in content},
        "reading_paths": dict(sorted(collections.Counter(paths[w] for w in order).items())), "readings_overridden": overridden,
        "unresolved_collision_readings": len(col),
        "boost": {"rows": len(boost), "sha256": IT.sha256_text(boost_t)},
        "protect_rows": sum(1 for l in protect_t.splitlines() if l and not l.startswith("#")),
        **({"protect_pin_rows": len(pin_protect_keys), "protect_auto_rows": len(set(auto_protect) - pin_protect_keys)} if DOMAIN[tag].get("auto_protect") else {}),
    }
    if info is not None:
        info.update(order=order, reading=reading, check={w: check[w] for w in reading}, boost=sorted(boost), rec=rec, tally=tally, paths=paths, nums=nums, pins=pins, cands=frozenset(cset),
                    lexrd=lexrd, unclassified=unclassified, moved=moved)
        if prior:
            by_c = {(r, w): ("c_rule", o, nums[w][2], c2dom.get(o, (0, 0))[0]) for r, w, o, _ in ldrop}
            info["lost"] = lost_rows(prior, rows, cset, boost, {**{d[0]: d[1:] for d in dropped}, **{w: v for (_, w), v in by_c.items()}}, {**jout["boost_why"], **by_c},
                                     base_over, hard, later, set(excluded), unread, yielded, exclude, IT.read_fixed(readings_tsv) if readings_tsv else {})
    return {f"{tag}-add.tsv": "".join(rows), f"{tag}-boost.tsv": boost_t, f"{tag}-protect.tsv": protect_t, f"{tag}-sources.tsv": "".join(srcs)}, manifest, col, dropped, unread, ldrop


def keep_variants(rows, prior, base_over, tag):
    """已出貨的變調列照留：變調規則讀詞庫（tools/build_sandhi.py），詞庫一變就可能不再產生那一列。只補主要讀音沒變的詞，接在主要列後，分數照 overlay_rows；
    主詞庫已有的（讀音, 詞）不留，重複會載入失敗。回傳 (列, {詞: [補回的讀音（音節）]})，補回的讀音也要做衝突偵測。"""
    split = [l.rstrip("\n").split("\t") for l in rows]
    have, on = {(r, w) for r, w, *_ in split}, collections.Counter(r for r, *_ in split)
    out, seen, back = [], set(), {}
    for r, w, s, _ in split:
        first = w not in seen
        seen.add(w)
        if r.replace("-", " ") not in base_over.get(w, ()):
            out.append(f"{r}\t{w}\t{s}\t{tag}\n")
        if first and prior["words"].get(w, ("",))[0] == r.replace("-", " "):
            for v in (v.replace(" ", "-") for v in prior.get("variants", {}).get(w, ())):
                if (v, w) not in have and v.replace("-", " ") not in base_over.get(w, ()):
                    out.append(f"{v}\t{w}\t{round(float(s) - B.bo.VARIANT_PENALTY - on[v] * B.TIE, 8)!r}\t{tag}\n")
                    on[v] += 1
                    back.setdefault(w, []).append(v.split("-"))
    return out, back


def lost_rows(prior, rows, cset, boost, why, boost_why, base_over, hard, later, collided, unread, yielded, exclude, fixed):
    """`--keep-shipped` 少掉的已出貨列（§10.2）→ [(詞, 讀音, 身分, 原因, 對方, 候選數, 對方數, 狀態)]，依讀音與詞的位元組排序。狀態：auto（詞以同一個讀音進了主詞庫，或加分列的詞已不在詞庫，
    留著會載入失敗）、settled（人決定過：公開剔除清單標「讓位」、確認的讀音主詞庫已有、手寫清單把候選詞改成一般詞）、open（要處置）。沒列名的原因一律是 open。
    比的是出貨的每一列（讀音, 詞, 身分）：主要列與變調列走同一個判斷，身分只在主要列比，只分候選詞與非候選詞（兩者互換都列；指定詞與一般詞互換是手寫清單的改動，不列）。why：{詞: 原因}，boost_why：{(讀音, 詞): 原因}。"""
    out = []
    have = {tuple(l.split("\t")[:2]) for l in rows}
    order = {w for _, w in have}
    layers = lambda w: base_over.get(w, frozenset()) | dict(hard).get(w, frozenset())

    def add(w, r, kind, auto=None, person=None, cause=None):
        reason, *rest = (auto or person, "", 0, 0) if auto or person else cause or (
            "later_pack" if w in later else "collisions_tsv" if w in collided else "unreadable" if w in unread else "excluded" if w in exclude else "candidate" if w in cset
            else "names_or_sandhi_layer" if w in hard else "lexicon_lacks_reading" if w in base_over else "not_admitted", "", 0, 0)
        out.append((w, r, kind, reason, *rest, "auto" if auto else "settled" if person or w in yielded else "open"))
    for w, (main, kind) in prior["words"].items():
        confirmed = " ".join(fixed.get(w, ()))
        in_lexicon = confirmed in base_over.get(w, ())
        person = ("confirmed_reading_in_lexicon" if in_lexicon else "confirmed_reading") if confirmed not in ("", main) and (in_lexicon or w in order) else None
        for r in (main, *prior.get("variants", {}).get(w, ())):
            if (r.replace(" ", "-"), w) not in have:
                add(w, r, kind if r == main else kind + " variant", "in_lexicon" if r in layers(w) else None, person, None if main in layers(w) else why.get(w))
        if w in order and (kind == CAND) != (w in cset):
            add(w, main, kind, person="general_by_hand" if kind == CAND else None)
    for (r, w), kind in prior["boost"].items():
        if (r, w) not in boost:
            add(w, r, kind + " boost", None if r in base_over.get(w, ()) else "not_in_lexicon", cause=boost_why.get((r, w)))
    return sorted(out, key=lambda t: (t[1].encode(), t[0].encode(), t[2]))


def x_report_text(rec):
    """build/<pack>-pack/<pack>-x.tsv：收進詞包的列與加分表的列各一列：`讀音<TAB>X<TAB>候選<TAB>比法<TAB>候選的數<TAB>X 的數<TAB>類別（general|pin）`；(c) 的例外讀這張表。"""
    return "".join(f"{r}\t{x}\t{w}\t{how}\t{cn}\t{xn}\t{kind}\n" for (r, w), (x, how, cn, xn, kind) in sorted(rec.items(), key=lambda kv: (kv[0][0].encode(), kv[0][1].encode())))


def check_items(info, content, class_of, seed, n=CHECK_N):
    """檢查集 words.txt：詞包列的詞與加分表的 (詞, 讀音)（讀音 CHECK 的、沒有類別的不抽）依四類比例（最大餘數法）用固定種子抽 n 個，不到 n 個就全收。列的格式 `|詞|讀音`。"""
    items = sorted([(w, " ".join(info["reading"][w])) for w in info["order"] if not info["check"][w]] + [(w, r) for r, w in info["boost"]], key=lambda it: (it[0].encode(), it[1]))
    by = {c: [it for it in items if class_of(it[0]) == c] for c in content}
    total = sum(map(len, by.values()))
    k = min(n, total)
    quota = {c: k * len(v) / max(total, 1) for c, v in by.items()}
    take = {c: int(q) for c, q in quota.items()}
    for c in sorted(quota, key=lambda c: (-(quota[c] - take[c]), content.index(c)))[:k - sum(take.values())]:
        take[c] += 1
    rng = random.Random(seed)
    return [f"|{w}|{r}\n" for c in content for w, r in rng.sample(by[c], take[c])]


def example_rows(tag, info):
    """examples.txt（medical 與 astro）：第一批指定詞，讀音照建置用的（新詞用它的讀音，加分表的詞用詞庫的讀音，兩者都沒有的詞庫詞用它每個讀音）。"""
    boost = collections.defaultdict(list)
    for r, w in info["boost"]:
        boost[w].append(r)
    return [(w, r) for w in EXAMPLES.get(tag, ()) for r in ([" ".join(info["reading"][w])] if w in info["reading"] else boost.get(w) or list(info["lexrd"].get(w, ())))]


def domain_main(a):
    tag, spec = a.pack, DOMAIN[a.pack]
    bad = [f for f, v in (("--allow", a.allow), ("--extra-readings", a.extra_readings), ("--native-pack", a.native_pack), ("--counts", a.counts)) if v]
    if bad or (tag != "medical" and a.legal_names) or (not spec.get("protect_sentences") and a.protect_sentences):
        sys.exit(f"--pack {tag} does not take {', '.join(bad or (['--legal-names'] if a.legal_names else ['--protect-sentences']))} (the counts come as --counts-all and --counts-domain; --legal-names is for --pack medical; --protect-sentences is for --pack astro)")
    if tag != "medical" and (a.keep_shipped or a.report_only):
        sys.exit("--keep-shipped and --report-only only apply to --pack medical")
    if a.report_only and os.path.isdir(a.out) and os.path.samefile(a.out, PACKS):
        sys.exit("--report-only writes a trial pack: give --out a folder other than data/packs")
    if a.protect_sentences and not os.path.isfile(a.protect_sentences):
        sys.exit(f"--protect-sentences: file not found: {a.protect_sentences}")
    a.work = a.work or os.path.join(ROOT, "build", f"{tag}-pack")
    a.collisions = a.collisions or os.path.join(PACKS, f"{tag}-collisions.tsv")
    a.readings = a.readings or os.path.join(PACKS, f"{tag}-readings.tsv")
    classes = spec["classes"]
    manual, pins, manual_sha = read_manual(a.manual or os.path.join(PACKS, f"{tag}-manual.tsv"), classes)
    mcands = manual_cands(a.manual or os.path.join(PACKS, f"{tag}-manual.tsv"))
    cands, cst, cfiles = read_candidates(a.cand, domain=True)
    names = [os.path.basename(p) for p in cfiles]
    if len(set(names)) != len(names):
        sys.exit(f"--pack {tag}: the --cand files must have different names ({tag}.json records them by name)")
    cfiles = {os.path.basename(p): h for p, h in cfiles.items()}
    for w in manual:
        cands.setdefault(w, set()).add("manual")
    mainland, mainland_sha = read_exclude(a.mainland, must_exist=True)
    legal_names, legal_sha = read_exclude(a.legal_names, must_exist=True)
    prior = read_shipped(a.keep_shipped, tag) if a.keep_shipped else None
    cands, fst = filter_domain(cands, tag, mainland, legal_names, simp_only(), frozenset(prior["words"]) if prior else frozenset())
    cst = dict(cst, **fst, candidates=len(cands))
    cand_text = lines_text(cands)
    soft, soft_meta = frozenset(), None
    if a.cand_source:
        # TFDA-ALL §3.1: the strings are read like a --cand file (same cleaning and splitting); only those among the candidates count.
        got = set(read_candidates([a.cand_source], domain=True)[0])
        soft = frozenset(got & set(cands)) - pins
        soft_meta = {"sha256": B.sha256_file(a.cand_source), "strings": len(got), "not_candidates": len(got - set(cands)), "pinned": len(got & pins)}
        print(f"--cand-source: {soft_meta}", file=sys.stderr)
    os.makedirs(a.work, exist_ok=True)
    if a.emit_candidates:
        with open(os.path.join(a.work, f"{tag}-candidates.txt"), "w", encoding="utf-8", newline="\n") as f:
            f.write(cand_text)
        print(f"candidates {len(cands)} ({cst}); wrote {a.work}/{tag}-candidates.txt sha256 {IT.sha256_text(cand_text)}")
        return
    need = 1 if a.emit_x else 2
    for flag, got in (("--counts-all", a.counts_all), ("--counts-domain", a.counts_domain)):
        if len(got) != need:
            sys.exit(f"{'--emit-x' if a.emit_x else 'the final stage'} takes {need} {flag} file(s) (candidates{'' if a.emit_x else ', then X'})")
    if not a.wiki_counts:
        sys.exit(f"--pack {tag} needs --wiki-counts (tools/it_wiki_counts.py output for the candidates file{'' if a.emit_x else ' and the X strings file'})")
    (ha1, call), (hd1, cdom) = read_counts(a.counts_all[0]), read_counts(a.counts_domain[0])
    for p, h in ((a.counts_all[0], ha1), (a.counts_domain[0], hd1)):
        if h["input_sha256"] != IT.sha256_text(cand_text):
            sys.exit(f"{p}: input_sha256 is not that of the candidates (--emit-candidates) these --cand files give")
    wikis = [read_wiki_counts(p) for p in a.wiki_counts]
    wiki = {s: n for _, c in wikis for s, n in c.items()}
    IT.check_shipping_lm()
    base_over, hard = lexicon_layers()
    packwords = pack_words(tag=tag)
    dec = domain_decoder(tag)
    dec_alt = domain_decoder(tag, names=DOMAIN[tag]["decode_alt"]) if "decode_alt" in DOMAIN[tag] else None
    skip = boost_pairs(WORD_BOOST_TSV)
    if tag in ("legal", "astro"):
        skip |= boost_pairs(os.path.join(PACKS, "medical-boost.tsv"))
    if tag == "astro":
        skip |= boost_pairs(os.path.join(PACKS, "legal-boost.tsv"))
    later = later_words(tag)
    later_boost = {k: n for n in reversed(LATER_PACKS.get(tag, ())) for k in boost_pairs(os.path.join(PACKS, f"{n}-boost.tsv"))}
    skip |= set(later_boost)
    margin = spec.get("formal_margin", 0)
    keep_rd = {w: r for w, (r, _) in prior["words"].items()} if prior else None
    if a.emit_x:
        if any(h["candidates_sha256"] != IT.sha256_text(cand_text) for h, _ in wikis):
            sys.exit("--wiki-counts: candidates_sha256 is not that of the candidates file (--emit-candidates)")
        reading, check, lexrd, _, st, unread, _ = prepare_domain(tag, cands, call, cdom, wiki, base_over, hard, packwords, pins | soft_pins(soft, base_over, keep_rd, a.readings),
                                                                 B.make_readings, a.readings, skip, pin_dup_ok=pins - mcands, later=later, keep_rd=keep_rd)
        meta = write_x(a.work, domain_x_rows(reading, lexrd, dec), tag, table=f"{tag}-x-decode.tsv", formal=bool(margin))
        fixed = IT.read_fixed(a.readings)
        with open(os.path.join(a.work, "reading-check.tsv"), "w", encoding="utf-8", newline="\n") as f:
            tables = reading_tables()
            f.write(reading_check_text(reading, reading_paths(reading, check, tables), fixed, tables[1]))
        print(f"{st}\nwrote {a.work}/{tag}-x-decode.tsv, {tag}-x-strings.txt, {tag}-x.json, reading-check.tsv: {meta}")
        return
    x_table, xmeta = read_x(a.work, tag, table=f"{tag}-x-decode.tsv")
    (ha2, c2all), (hd2, c2dom) = read_counts(a.counts_all[1]), read_counts(a.counts_domain[1])
    for p, h in ((a.counts_all[1], ha2), (a.counts_domain[1], hd2)):
        if h["input_sha256"] != xmeta[f"{tag}-x-strings.txt"]:
            sys.exit(f"{p}: input_sha256 is not that of {tag}-x-strings.txt")
    for h1, h2 in ((ha1, ha2), (hd1, hd2)):
        if h2["tree_sha256"] != h1["tree_sha256"]:
            sys.exit("the two counts files of one tree were made from different page directories (tree_sha256)")
    shas = {h["candidates_sha256"] for h, _ in wikis}
    if shas != {IT.sha256_text(cand_text), xmeta[f"{tag}-x-strings.txt"]}:
        sys.exit("--wiki-counts must be exactly two files: one for the candidates file, one for the X strings file (their candidates_sha256)")
    ex, ex_sha = read_exclude(a.exclude or os.path.join(PACKS, f"{tag}-exclude.tsv"), must_exist=bool(a.exclude))
    exp, exp_sha = read_exclude(a.exclude_private)
    # The manual list is checked by hand (hospital drug names from licences): the public exclude list, made by the class review, does not take
    # its words out; the private exclude list still does.
    over = ex & set(manual)
    # TFDA-ALL §3.3: the public exclude list does not take --cand-source strings out; the private one does. A string already in the lexicon
    # is a candidate without a row (§3.1), so it stays on the list as in the base build: taking it off would let it into the boost table.
    soft_ex = (ex & soft_pins(soft, base_over, keep_rd, a.readings)) - over
    cls_file, cls_sha = read_classes(a.classes, classes) if a.classes else sys.exit(f"--pack {tag} needs --classes (字串<TAB>類別) in the final stage")
    cls_all = {**cls_file, **manual}
    info = {}
    prober = domain_rerank_prober(tag, sentences_path=a.protect_sentences) if spec.get("auto_protect") else None
    files, manifest, col, dropped, unread, ldrop = build_domain(tag, cands, call, cdom, wiki, x_table, c2dom, dec, base_over, hard, packwords, cls_all, readings=B.make_readings, decode_alt=dec_alt,
                                                                collisions_tsv=a.collisions, readings_tsv=a.readings, info=info, exclude=(ex - over - soft_ex) | exp, pins=pins, boost_skip=skip, cand_words=mcands,
                                                                soft=soft, soft_ex=soft_ex, rerank_probe=prober, later=later, formal_margin=margin, gate=spec.get("class_gate", False), boost_confirmed=spec.get("boost_confirmed", False),
                                                                prior=prior, yielded=read_yielded(a.exclude or os.path.join(PACKS, f"{tag}-exclude.tsv")))
    if a.protect_sentences:
        with open(a.protect_sentences, encoding="utf-8") as f:
            ps_rows = sum(1 for l in f if l.strip() and not l.startswith("#"))
        manifest["protect_sentences"] = {"file": os.path.basename(a.protect_sentences), "sha256": B.sha256_file(a.protect_sentences), "rows": ps_rows}
    manifest.update(version=IT.sha256_text(files[f"{tag}-add.tsv"])[:8], candidate_files=cfiles, candidate_stats=cst,
                    counts_all={"candidates": dict(ha1, sha256=B.sha256_file(a.counts_all[0])), "x": dict(ha2, sha256=B.sha256_file(a.counts_all[1]))},
                    counts_domain={"candidates": dict(hd1, sha256=B.sha256_file(a.counts_domain[0])), "x": dict(hd2, sha256=B.sha256_file(a.counts_domain[1]))},
                    wiki_counts=[dict(h, sha256=B.sha256_file(p)) for p, (h, _) in zip(a.wiki_counts, wikis)], classes_file={"sha256": cls_sha, "strings": len(cls_file)},
                    dropped_unreadable=len(unread))
    manifest[f"{tag}_x"] = xmeta
    for key, sha, n in (("manual", manual_sha, len(manual)), ("exclude", ex_sha, len(ex)), ("exclude_private", exp_sha, len(exp)), ("mainland", mainland_sha, len(mainland)),
                        ("legal_names", legal_sha, len(legal_names))):
        if sha:
            manifest[key] = {"sha256": sha, "strings": n}
    if over:
        manifest["manual_over_exclude"] = len(over)
    if pins - mcands:
        manifest["pinned"] = sorted(pins - mcands)
    if mcands:
        manifest["candidate_words"] = len(mcands)
    if soft_meta:
        manifest["cand_source"] = dict(soft_meta, admitted=sum(w in soft for w in info["order"] if w in info["cands"]))
    lost = info.get("lost", [])
    still_open = [t for t in lost if t[-1] == "open"]
    if prior:
        manifest["keep_shipped"] = {"files": prior["files"], "scores": {str(k): v for k, v in sorted(prior["scores"].items())}, "lost": dict(sorted(collections.Counter(t[-1] for t in lost).items()))}
    if any(k.startswith("tfda_split") for k in cst):
        pairs, pending = tfda_split_table()
        manifest["tfda_split"] = {"sha256": B.sha256_file(TFDA_SPLIT), "pairs": len(pairs), "pending": len(pending)}
    if a.downloads:
        with open(a.downloads, encoding="utf-8") as f:
            manifest["downloads"] = json.load(f)
    content = tuple(dict.fromkeys(spec["classes"].values()))
    examples = example_rows(tag, info)
    if tag in EXAMPLES:
        manifest["examples_missing"] = [w for w in EXAMPLES[tag] if w not in {e[0] for e in examples}]
    checks = sorted((w, " ".join(info["reading"][w])) for w, c in info["check"].items() if c)
    fixed = IT.read_fixed(a.readings)
    report = {f"{tag}-x.tsv": x_report_text(info["rec"]), "dropped.tsv": "candidate\treason\tother\tcandidate_articles\tother_articles\n" + "".join("\t".join(map(str, d)) + "\n" for d in dropped),
              "collisions.txt": B.collisions_text(col, {"unclassified_groups": []}, ldrop), "unreadable.txt": "".join(w + "\n" for w in unread),
              "check-readings.txt": "".join(f"{w}\t{r}\n" for w, r in checks),
              "reading-check.tsv": reading_check_text(info["reading"], info["paths"], fixed, reading_tables()[1]),
              "words.txt": "".join(check_items(info, content, lambda w: cls_all.get(w, "unclassified"), spec["seed"])),
              "words-all.txt": "".join(f"|{w}|{' '.join(info['reading'][w])}\n" for w in info["order"] if not info["check"][w] and w not in info["cands"]) + "".join(f"|{w}|{r}\n" for r, w in info["boost"]),
              **({"examples.txt": "".join(f"|{w}|{r}\n" for w, r in examples)} if tag in EXAMPLES else {}),
              "report.txt": json.dumps(manifest, ensure_ascii=False, indent=1, sort_keys=True) + "\n"}
    if spec.get("class_gate"):
        nums = info["nums"]
        report["unclassified-new.tsv"] = "word\tclass\tsources\tdomain_articles\tdomain_boards\n" + "".join(
            f"{w}\t{cls_all.get(w, 'unclassified')}\t{','.join(sorted(cands[w]))}\t{nums[w][2]}\t{nums[w][3]}\n" for w in sorted(info["unclassified"], key=lambda w: (-nums[w][2], w.encode())))
    if tag in LATER_PACKS:
        # What this pack leaves to a pack built after it, and so lacks when only this one is on.
        rows = [("row", w, "", later[w]) for w in cands if w in later and w not in base_over] + [("boost", w, r, n) for (r, w), n in later_boost.items() if w in cands]
        report["later-packs.tsv"] = "kind\tword\treading\tpack\n" + "".join("\t".join(t) + "\n" for t in sorted(rows, key=lambda t: (t[0], t[1].encode(), t[2].encode())))
    if prior:
        report["shipped-readings.tsv"] = "word\tshipped\ttool\tused\n" + "".join(f"{w}\t{r}\t{t}\t{' '.join(info['reading'].get(w, ()))}\n" for w, (r, t) in sorted(info["moved"].items(), key=lambda t: t[0].encode()))
        report["shipped-lost.tsv"] = "word\treading\tkind\treason\tother\tcandidate_articles\tother_articles\tstatus\n" + "".join("\t".join(map(str, t)) + "\n" for t in lost)
    for n, t in report.items():
        with open(os.path.join(a.work, n), "w", encoding="utf-8", newline="\n") as f:
            f.write(t)
    print(report["report.txt"], end="")
    if still_open and not a.report_only:
        sys.exit(f"STOP: {len(still_open)} shipped rows would be lost without a decision (status open in {a.work}/shipped-lost.tsv); pin them, or list them in "
                 f"{tag}-exclude.tsv with the class {YIELD}; nothing written to {a.out}")
    total = len(info["order"]) + len({w for _, w in info["boost"]})
    if total < MIN_WORDS_DOMAIN:
        sys.exit(f"STOP: {total} words, fewer than {MIN_WORDS_DOMAIN}; nothing written to {a.out}; report the per-source counts before going on")
    empty = [c for c in content if not manifest["classes"][c]]
    if empty:
        sys.exit(f"STOP: no word in class {', '.join(empty)}; nothing written to {a.out}")
    IT.write_all(files, manifest, a.out, f"{tag}.json")


# ---------------------------------------------------------------- 主流程

def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--pack", choices=sorted(SEEDS) + sorted(DOMAIN), default="meme")
    ap.add_argument("--cand", nargs="+", required=True)
    ap.add_argument("--counts", nargs="+", default=[])
    ap.add_argument("--emit-candidates", action="store_true")
    ap.add_argument("--emit-x", action="store_true")
    ap.add_argument("--work")
    ap.add_argument("--out", default=PACKS)
    ap.add_argument("--collisions")
    ap.add_argument("--readings")
    ap.add_argument("--native-pack", action="store_true", help="只有 --pack meme、最後一段：衝突偵測「開」的那次用真的 --packs acg,it,meme,beauty，不把列接在 it 檔後面")
    ap.add_argument("--allow", help="只有 --pack meme：審定清單 `詞<TAB>類別`（meme|offensive），預設 data/packs/meme-allow.tsv；--emit-x 與最後一段都要它存在")
    ap.add_argument("--extra-readings", help="只有 --pack meme、最後一段：另外的讀音 `詞<TAB>讀音`，預設 data/packs/meme-extra-readings.tsv；檔不存在就沒有")
    ap.add_argument("--exclude", help="字串<TAB>…（只讀第一欄）；beauty 預設 data/packs/beauty-exclude.tsv（不存在就是空集合），meme 預設沒有")
    ap.add_argument("--exclude-private", help="同 --exclude；beauty.json 只記它的 SHA-256 與筆數，不記路徑與內容")
    # 只有 --pack medical|legal|astro（§10–§12）：兩棵樹的計數檔、中文維基計數檔、手寫清單、分類檔、大陸寫法清單、法規名稱清單
    ap.add_argument("--counts-all", nargs="+", default=[], help="只有 medical|legal|astro：整棵樹的計數檔（--emit-x 一個，最後一段兩個：候選、X）")
    ap.add_argument("--counts-domain", nargs="+", default=[], help="只有 medical|legal|astro：領域樹的計數檔，個數同 --counts-all")
    ap.add_argument("--wiki-counts", nargs="+", default=[], help="只有 medical|legal|astro：tools/it_wiki_counts.py 的輸出（--emit-x 一個：候選；最後一段兩個：候選、X）")
    ap.add_argument("--cand-source", help="只有 medical|legal|astro（--emit-x 與最後一段給同一份）：候選詞來源，一行一個字串（照 --cand 的清理與切分）；在候選裡的字串照候選詞收（TFDA-ALL）")
    ap.add_argument("--manual", help="只有 medical|legal|astro：手寫清單，預設 data/packs/<pack>-manual.tsv（不存在就沒有）")
    ap.add_argument("--classes", help="只有 medical|legal|astro、最後一段：分類檔 `字串<TAB>類別`")
    ap.add_argument("--mainland", help="只有 medical|legal|astro：大陸寫法清單（一行一個字串，只讀第一欄）")
    ap.add_argument("--legal-names", help="只有 --pack medical：法規名稱清單（歸法律詞包，從候選剔除）")
    ap.add_argument("--downloads", help="只有 medical|legal|astro、最後一段：JSON，下載的資料檔的網址、大小、SHA-256、抓取日期（抓取腳本寫的），原樣記進 <pack>.json 的 downloads")
    ap.add_argument("--keep-shipped", metavar="DIR", help="只有 --pack medical，三段都要給同一個：已出貨的詞包所在的資料夾；它的詞不因簡體專用字表變動或「已經打得對」而少，讀音與各字數的分數照出貨的，最後一段把少掉的列寫進 shipped-lost.tsv，沒處置就不寫輸出")
    ap.add_argument("--report-only", action="store_true", help="只有 --pack medical、最後一段：試建。有沒處置的列照樣寫出；--out 不能是 data/packs")
    ap.add_argument("--protect-sentences", help="只有啟用 auto_protect 的領域詞包（astro）、最後一段：語境測試句檔（|句子|讀音），供會意重排自動保護探測器使用")
    a = ap.parse_args()
    tag = a.pack
    if tag in DOMAIN:
        return domain_main(a)
    if a.counts_all or a.counts_domain or a.wiki_counts or a.manual or a.cand_source or a.classes or a.mainland or a.legal_names or a.downloads or a.protect_sentences or a.keep_shipped or a.report_only:
        sys.exit(f"--counts-all, --counts-domain, --wiki-counts, --manual, --cand-source, --classes, --mainland, --legal-names, --downloads, --protect-sentences, --keep-shipped and --report-only only apply to --pack {'|'.join(DOMAIN)}")
    if a.native_pack and tag != TAG:
        sys.exit("--native-pack only applies to --pack meme (the beauty decode has no pack bit of its own to turn on)")
    if tag != TAG and a.allow:
        sys.exit("--allow only applies to --pack meme")
    if tag != TAG and a.extra_readings:
        sys.exit("--extra-readings only applies to --pack meme")
    if tag == TAG and (a.exclude or a.exclude_private):
        sys.exit("--pack meme does not take --exclude or --exclude-private: the allow list (--allow) is the only way to leave a candidate out")
    a.work = a.work or os.path.join(ROOT, "build", f"{tag}-pack")
    a.collisions = a.collisions or os.path.join(PACKS, f"{tag}-collisions.tsv")
    a.readings = a.readings or os.path.join(PACKS, f"{tag}-readings.tsv")
    cands, cst, cfiles = read_candidates(a.cand)
    names = [os.path.basename(p) for p in cfiles]          # docs/spec/lexicon-and-packs.md §8.2：candidate_files 只記檔名，私人路徑不進公開檔
    if len(set(names)) != len(names):
        sys.exit(f"--pack {tag}: the --cand files must have different names ({tag}.json records them by name)")
    cfiles = {os.path.basename(p): h for p, h in cfiles.items()}
    cand_text = lines_text(cands)
    os.makedirs(a.work, exist_ok=True)
    if a.emit_candidates:
        with open(os.path.join(a.work, f"{tag}-candidates.txt"), "w", encoding="utf-8", newline="\n") as f:
            f.write(cand_text)
        print(f"candidates {len(cands)} ({cst}); wrote {a.work}/{tag}-candidates.txt sha256 {IT.sha256_text(cand_text)}")
        return
    need = 1 if a.emit_x else 2
    if len(a.counts) != need:
        sys.exit(f"{'--emit-x' if a.emit_x else 'the final stage'} takes {need} counts file(s) (candidates{'' if a.emit_x else ', then X'})")
    allow, allow_sha, pins = read_allow(a.allow or os.path.join(PACKS, "meme-allow.tsv")) if tag == TAG else (None, None, frozenset())     # --emit-x only checks it parses: its outputs do not depend on the list
    h1, counts1 = read_counts(a.counts[0])
    if h1["input_sha256"] != IT.sha256_text(cand_text):
        sys.exit(f"{a.counts[0]}: input_sha256 is not that of the candidates (--emit-candidates) these --cand files give")
    IT.check_shipping_lm()
    have, packwords = have_words(), (pack_words() if tag == TAG else pack_words(tag=tag))      # meme: the call the existing tests stub
    dec = decoder(tag=tag, native=a.native_pack)
    if a.emit_x:
        _, reading, _, st, unread = prepare(cands, counts1, have, packwords, B.make_readings, a.readings)
        meta = write_x(a.work, x_rows(reading, dec), tag)
        print(f"{st}\nwrote {a.work}/{tag}-x.tsv, {tag}-x-strings.txt, {tag}-x.json: {meta}")
        return
    for w in pins:      # only the final stage: the pinned words are not counted, decoded for meme-x.tsv or part of the candidate hash the counts file carries
        cands.setdefault(w, set()).add(PIN)
    x_table, xmeta = read_x(a.work, tag)
    h2, counts2 = read_counts(a.counts[1])
    if h2["input_sha256"] != xmeta[f"{tag}-x-strings.txt"]:
        sys.exit(f"{a.counts[1]}: input_sha256 is not that of {tag}-x-strings.txt")
    if h2["tree_sha256"] != h1["tree_sha256"]:
        sys.exit("the two counts files were made from different page directories (tree_sha256)")
    # --exclude：beauty 預設 data/packs/beauty-exclude.tsv（沒有就空集合）；明給的檔一定要存在。meme 沒給就沒有剔除，輸出不變。
    default_exclude = os.path.join(PACKS, "beauty-exclude.tsv") if tag == "beauty" else None
    ex, ex_sha = read_exclude(a.exclude or default_exclude, must_exist=bool(a.exclude))
    exp, exp_sha = read_exclude(a.exclude_private)
    exclude = (ex | exp) if (tag == "beauty" or a.exclude or a.exclude_private) else None
    info = {}
    files, manifest, col, dropped, unread, ldrop = build(cands, counts1, x_table, counts2, dec, have=have, packwords=packwords, collisions_tsv=a.collisions,
                                                           readings_tsv=a.readings, info=info, tag=tag, exclude=exclude, native=a.native_pack, allow=allow, pins=pins,
                                                           extra=read_extra(a.extra_readings or os.path.join(PACKS, "meme-extra-readings.tsv")) if tag == TAG else ())
    manifest.update(version=IT.sha256_text(files[f"{tag}-add.tsv"])[:8], candidate_files=cfiles, candidate_stats=cst,
                    counts_candidates=dict(h1, sha256=B.sha256_file(a.counts[0])), counts_x=dict(h2, sha256=B.sha256_file(a.counts[1])),
                    dropped_unreadable=len(unread))
    manifest[f"{tag}_x"] = xmeta
    if ex_sha:
        manifest["exclude"] = {"sha256": ex_sha, "strings": len(ex)}
    if exp_sha:
        manifest["exclude_private"] = {"sha256": exp_sha, "strings": len(exp)}
    if allow is not None:
        shipped = collections.Counter(allow[w] for w in info["order"])
        manifest["allow"] = {"file": os.path.basename(a.allow or "meme-allow.tsv"), "sha256": allow_sha, "rows": len(allow), "shipped": {c: shipped.get(c, 0) for c in ALLOW_CLASSES},
                            **({"pinned": sorted(pins)} if pins else {})}
    checks = sorted((w, " ".join(info["reading"][w])) for w, c in info["check"].items() if c)
    report = {"dropped.tsv": "candidate\treason\tother\tcandidate_articles\tother_articles\n" + "".join("\t".join(map(str, d)) + "\n" for d in dropped),
              "collisions.txt": B.collisions_text(col, {"unclassified_groups": []}, ldrop), "unreadable.txt": "".join(w + "\n" for w in unread),
              "check-readings.txt": "".join(f"{w}\t{r}\n" for w, r in checks), "words.txt": "".join(check_words(info, SEEDS[tag])),
              **({"allow-missing.tsv": "".join("\t".join(r) + "\n" for r in info["allow_missing"]),
                  "words-all.txt": "".join(f"|{w}|{' '.join(info['reading'][w])}\n" for w in info["add_order"] if not info["check"][w])
                                    + "".join(f"|{w}|{' '.join(r)}\n" for w, r in info["extra"])} if allow is not None else {}),
              "report.txt": json.dumps(manifest, ensure_ascii=False, indent=1, sort_keys=True) + "\n"}
    for n, t in report.items():
        with open(os.path.join(a.work, n), "w", encoding="utf-8", newline="\n") as f:
            f.write(t)
    print(report["report.txt"], end="")
    if allow is not None and len(info["order"]) + len(info["allow_missing"]) != len(allow):
        sys.exit(f"STOP: {len(info['order'])} shipped + {len(info['allow_missing'])} in allow-missing.tsv != {len(allow)} allow-list words; nothing written to {a.out}")
    min_words = MIN_WORDS if tag == TAG else MIN_WORDS_BEAUTY
    if manifest["words"] < min_words:      # 停止條件：先回報各來源的數量再問；data/packs 一個檔都不寫
        sys.exit(f"STOP: {manifest['words']} words, fewer than {min_words}; nothing written to {a.out}; report the per-source counts before going on")
    IT.write_all(files, manifest, a.out, f"{tag}.json")


if __name__ == "__main__":
    main()
