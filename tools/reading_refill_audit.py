"""補讀音表（data/lexicon/reading-refill.tsv，docs/spec/lexicon-and-packs.md §2.15）的盤點與核對。只讀，不改詞庫。

用法：
  python3 tools/reading_refill_audit.py candidates OUT.tsv     從辭典與現行詞庫重算候選（字, 讀音）：類別、證據層、閘門旗標、乾淨與否
  python3 tools/reading_refill_audit.py check [--batches DIR]   核對 reading-refill.tsv：乾淨欄照規則、盲核批次有存檔且雜湊和檔頭相同
  python3 tools/reading_refill_audit.py --self-test            合成小輸入的自我檢查（make test-python 跑）
輸入：SHANJIE_MOEDICT（教育部重編本 json）、簡編本 zip（build_overlay.CONCISED，核對 SHA-256）。辭典只取字詞與讀音。

證據層（candidates 的 tier 欄）：T1 簡編本單字條目有這個讀音；T2 辭典有詞條這樣讀、詞庫多字詞也這樣用；T2b 只有辭典詞條；
T3a 只有重編本單字讀音＋詞庫用例；T3b 只有重編本單字讀音；TX 只有詞庫多字詞用例。
乾淨（Track B 可繼承）：依據裡有辭典（簡編本、重編本、辭典詞條）、Unihan 或乾淨盲核的證據，而且不是孿生列、不是 Track A 專用批次的判決；
基底與疊加層用例只能當佐證（疊加層讀音是從基底推出來的）。"""
import argparse
import collections
import hashlib
import io
import json
import math
import os
import re
import sys
import tempfile
import zipfile
import xml.etree.ElementTree as ET

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import build_overlay as bo  # noqa: E402
sys.path.insert(0, os.path.join(bo.ROOT, "tools", "lib"))
import build_counts as bc  # noqa: E402  異體類（build_lm.variant_classes）的 MERGE 摺疊

LEX = os.path.join(bo.ROOT, "data", "lexicon")
BOPO = re.compile(r"^[ㄅ-ㄩ]+[ˊˇˋ˙]?$")
TONES = "ˊˇˋ˙"
DIGIT_KEYS = set("ㄅㄉㄓㄚㄞㄢㄦˇˋˊ˙")      # 大千排列裡在數字鍵上的注音符號（1 ㄅ 2 ㄉ 3 ˇ 4 ˋ 5 ㄓ 6 ˊ 7 ˙ 8 ㄚ 9 ㄞ 0 ㄢ - ㄦ）
CLEAN_TOKENS = ("簡編本", "重編本", "辭典詞條", "Unihan")
EVIDENCE_TOKENS = CLEAN_TOKENS + ("疊加層用例", "基底用例", "盲核", "錯音", "閘門", "複核")   # 閘門:<代號>：held 列被哪一道解碼閘門擋下；複核：狀態由盲核後的辭典門檻複核改定
TRACK_A_BATCH = "E"                           # 批次代號以 E 開頭的是 Track A 專用的受污染詞批次（含只在基底與名單層的詞），判決一律不乾淨


def base_syl(s):
    return s.rstrip(TONES)


def norm(tok):
    tok = tok.strip()
    if tok.startswith("˙"):
        tok = tok[1:] + "˙"
    return tok if BOPO.match(tok) else None


def lexicon(lex=LEX):
    """常開詞庫（不含標籤 refill 的列）→ (單字 {字: {讀音: 最高分}}, 多字詞 [(詞, 音節 tuple, 來源 base／overlay)])。"""
    single, words = collections.defaultdict(dict), []
    with open(os.path.join(lex, "bopomola-data.txt"), encoding="utf-8") as f:
        for line in f:
            p = line.split()
            if len(p) != 3 or p[0].startswith(("#", "_")):
                continue
            syls, w = tuple(p[0].split("-")), p[1]
            if len(w) == len(syls) == 1:
                single[w][syls[0]] = max(float(p[2]), single[w].get(syls[0], -99.0))
            elif len(w) == len(syls) > 1:
                words.append((w, syls, "base"))
    for fn in ("overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv"):
        with open(os.path.join(lex, fn), encoding="utf-8") as f:
            for line in f:
                p = line.rstrip("\n").split("\t")
                if len(p) < 3 or line.startswith("#") or (len(p) > 3 and p[3] in bo.REFILL_TAGS):
                    continue                # 補讀音表自己產生的列不算現行詞庫：候選對「沒有這張表的詞庫」重算，表建進去前後結果相同
                syls, w = tuple(p[0].split("-")), p[1]
                if len(w) == len(syls) == 1:
                    single[w][syls[0]] = max(float(p[2]), single[w].get(syls[0], -99.0))
                elif len(w) == len(syls) > 1:
                    words.append((w, syls, "base" if fn == "sandhi-add.tsv" else "overlay"))
    return single, words


def moe(path):
    """重編本 json → (單字 {字: [讀音，照異音順序]}, 多字詞 {詞: [音節 tuple]})；讀音前的（語音）（讀音）（又音）標記剝掉。"""
    char, word = collections.defaultdict(list), collections.defaultdict(list)
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    for e in data:
        t = e.get("title") or ""
        for h in e.get("heteronyms") or []:
            syls = tuple(norm(x) for x in re.sub(r"（[^）]*）", " ", h.get("bopomofo") or "").replace("　", " ").split())
            if not syls or None in syls or len(syls) != len(t):
                continue
            if len(t) == 1:
                if syls[0] not in char[t]:
                    char[t].append(syls[0])
            else:
                word[t].append(syls)
    return char, word


def concised(path=None):
    """簡編本 zip（核對 SHA-256）→ (單字 {字: [讀音]}, 多字詞 {詞: [音節 tuple]})：每一列的注音一式與變體注音都收（build_overlay.load_concised 每個詞只留一列）。"""
    path = path or bo.CONCISED
    bo.check_sha(path, bo.CONCISED_SHA256, "the concised dictionary")
    ns = "{http://schemas.openxmlformats.org/spreadsheetml/2006/main}"
    with zipfile.ZipFile(path) as z:
        x = zipfile.ZipFile(io.BytesIO(z.read(next(n for n in z.namelist() if n.endswith(".xlsx")))))
    strings = ["".join(t.text or "" for t in [*si.findall(f"{ns}t"), *si.findall(f"{ns}r/{ns}t")]) for si in ET.fromstring(x.read("xl/sharedStrings.xml"))]
    char, word, col = collections.defaultdict(list), collections.defaultdict(list), None
    for _, el in ET.iterparse(io.BytesIO(x.read("xl/worksheets/sheet1.xml"))):
        if el.tag != ns + "row":
            continue
        cells = {}
        for c in el:
            v = c.find(ns + "v")
            if v is not None:
                cells[re.match(r"[A-Z]+", c.get("r")).group()] = strings[int(v.text)] if c.get("t") == "s" else v.text
        el.clear()
        if col is None:
            head = {name: c for c, name in cells.items()}
            col = {k: next((c for n, c in head.items() if n.startswith(k)), None) for k in ("字詞名", "注音一式", "變體注音")}
            continue
        w = cells.get(col["字詞名"], "").strip()
        for k in ("注音一式", "變體注音"):
            syls = tuple(norm(s) for s in bo.concised_syls(cells.get(col[k], "") if col[k] else ""))
            if not w or not syls or None in syls or len(syls) != len(w):
                continue
            if len(w) == 1:
                if syls[0] not in char[w]:
                    char[w].append(syls[0])
            elif syls not in word[w]:
                word[w].append(syls)
    return char, word


def candidates(single, words, moe_char, moe_word, conc_char, conc_word, syllables):
    """要考慮新增的（字, 讀音）：辭典有而詞庫單字沒有的讀音，加上詞庫多字詞用到而單字沒有那個基音節的讀音。每對一個 dict。"""
    dict_use = collections.defaultdict(lambda: collections.defaultdict(set))
    for src in (moe_word, conc_word):
        for w, lst in src.items():
            for syls in lst:
                for c, s in zip(w, syls):
                    dict_use[c][s].add(w)
    lex_use = collections.defaultdict(lambda: collections.defaultdict(set))
    for w, syls, origin in words:
        for c, s in zip(w, syls):
            lex_use[c][s].add((w, origin))
    by_syl = collections.defaultdict(dict)
    for c, rs in single.items():
        for r, sc in rs.items():
            by_syl[r][c] = sc
    out = {}

    def add(c, r, cls):
        cur = single.get(c, {})
        if r in cur:
            return
        if (c, r) in out:
            out[(c, r)]["class"].add(cls)
            return
        out[(c, r)] = {"char": c, "reading": r, "class": {cls}, "current": sorted(cur),
                       "best": max(cur.values()) if cur else None,
                       "in_concised": r in conc_char.get(c, ()), "in_moe": r in moe_char.get(c, ()),
                       "moe_first": bool(moe_char.get(c)) and moe_char[c][0] == r,
                       "dict_words": sorted(dict_use[c].get(r, ())), "lex_words": sorted(lex_use[c].get(r, ()))}

    for c in set(moe_char) | set(conc_char):
        rs = list(dict.fromkeys(moe_char.get(c, []) + conc_char.get(c, [])))
        cur = single.get(c)
        if not cur:
            for r in rs:
                add(c, r, "D")
        elif not set(rs) & set(cur):
            for r in rs:
                add(c, r, "A")
        else:
            bases = {base_syl(x) for x in cur}
            for r in rs:
                add(c, r, "C" if base_syl(r) in bases else "A2")
    for c, d in lex_use.items():
        if c in single:
            bases = {base_syl(x) for x in single[c]}
            for s in d:
                if base_syl(s) not in bases:
                    add(c, s, "B")
    for x in out.values():
        lex_words = x["lex_words"]
        x["tier"] = ("T1" if x["in_concised"] else "T2" if x["dict_words"] and lex_words else "T2b" if x["dict_words"]
                     else "T3a" if x["in_moe"] and lex_words else "T3b" if x["in_moe"] else "TX")
        policy = "primary" if "A" in x["class"] and x["moe_first"] else "secondary"   # 盤點時的暫定；primary 只在盲核判錯音後才寫進表（docs/spec/lexicon-and-packs.md §2.15「分數」）
        best = x["best"]
        score = bo.REFILL_NEW_CHAR if best is None else best if policy == "primary" else min(bo.REFILL_SECONDARY, best)
        comp = by_syl.get(x["reading"], {})
        x["rank"] = 1 + sum(1 for s in comp.values() if s > score)
        flags = []
        if x["reading"] not in syllables:
            flags.append("NEW_SYL")
        if not comp:
            flags.append("HAS_SINGLE_FLIP")
        if all(ch in DIGIT_KEYS for ch in x["reading"]):
            flags.append("DIGIT_KEYS")
        if x["reading"].endswith("˙"):
            flags.append("NEUTRAL")
        if comp and x["rank"] == 1:
            flags.append("TOP_SINGLE")
        if variant_class_change(x["char"], x["reading"], single):
            flags.append("VARIANT_CLASS")
        x["flags"] = flags
        ev = (["簡編本"] if x["in_concised"] else []) + (["重編本"] if x["in_moe"] else []) + [f"辭典詞條:{w}" for w in x["dict_words"][:1]]
        ev += (["基底用例"] if any(o == "base" for _, o in lex_words) else []) + (["疊加層用例"] if any(o == "overlay" for _, o in lex_words) else [])
        x["evidence"] = " ".join(ev)
        x["clean"] = "yes" if is_clean("char", x["evidence"]) else "no"
    return sorted(out.values(), key=lambda x: (x["tier"], x["char"], x["reading"]))


def variant_class_change(c, r, single):
    """G6：異體類（tools/build_lm.variant_classes：MERGE 摺疊後同字串、詞庫讀音集合完全相同的詞併成一類）是訓練模型時固定的（KN 的 ΣN′ 依類計算，
    reference/proto/lm.py 載入時重算核對）；替 c 補讀音 r 會讓 c 和某個同摺疊的字開始或不再同讀音集合，就是改了類，只改詞庫的片不收（留到下次重建模型）。"""
    fold = lambda w: "".join(bc.MERGE.get(ch, ch) for ch in w)
    mine, after = set(single.get(c, {})), set(single.get(c, {})) | {r}
    for o, rs in single.items():
        if o != c and fold(o) == fold(c) and (set(rs) == mine) != (set(rs) == after):
            return True
    return False


def epool(single, words, moe_char, conc_char):
    """受污染詞池：多字詞列裡某字的音節和辭典讀音的基音節都不同，而且這個字缺辭典讀音（初篩，S2 盲核再判）→ {字: [(詞, 讀音, 來源)]}。"""
    out = collections.defaultdict(list)
    for w, syls, origin in words:
        for c, s in zip(w, syls):
            d = set(moe_char.get(c, ())) | set(conc_char.get(c, ()))
            if not d or s in d or s.endswith("˙") or c in "一不" or base_syl(s) in {base_syl(x) for x in d}:
                continue
            if d - set(single.get(c, {})):
                out[c].append((w, "-".join(syls), origin))
    return out


S1_TIERS = ("T1", "T2")


def select_s1(rows, pool):
    """S1（docs/spec/lexicon-and-packs.md §2.15）：T1／T2、字不屬 A 類也不在受污染詞池、不是新音節或 has_single 翻轉、不會排第一（G4 留給 S2）、不改異體類（G6）的對，一律 secondary。"""
    keep = []
    for x in rows:
        if x["tier"] not in S1_TIERS or "A" in x["class"] or x["char"] in pool:
            continue
        if {"NEW_SYL", "HAS_SINGLE_FLIP", "TOP_SINGLE", "VARIANT_CLASS"} & set(x["flags"]):
            continue
        keep.append(x)
    return keep


def table_rows(rows, policy="secondary", caps=None):
    caps = caps or {}
    return [f"char\t{x['char']}\t{x['reading']}\t{policy}\t{x['clean']}\t{x['evidence']}\t{caps.get((x['char'], x['reading']), '')}\n" for x in rows]


BATCH_ROWS, BATCH_WORDS = 150, 12   # 盲核每份至多幾題、每題至多幾個例詞


def batch_items(chars, single, words, moe_char, moe_word, conc_char, conc_word, extra):
    """乾淨批次（判準(1)：是否現代台灣通用）的題目，一字一題：(字, 讀音清單（詞庫現有∪辭典∪extra 的讀音，依位元組排序，不標哪個是待審的）,
    例詞（辭典詞條與疊加層詞串、只給詞，依各讀音輪流取、讀音依位元組排序、詞先短後長再依字串，至多 BATCH_WORDS 個）)。"""
    by = collections.defaultdict(lambda: collections.defaultdict(set))
    for src in (moe_word, conc_word):
        for w, lst in src.items():
            for syls in lst:
                for c, s in zip(w, syls):
                    by[c][s].add(w)
    for w, syls, origin in words:
        if origin == "overlay":
            for c, s in zip(w, syls):
                by[c][s].add(w)
    out = []
    for c in chars:
        rs = sorted(set(single.get(c, {})) | set(moe_char.get(c, [])) | set(conc_char.get(c, [])) | set(extra.get(c, ())))
        pools = [sorted(by[c][r], key=lambda w: (len(w), w)) for r in rs]
        ex, seen = [], set()
        while len(ex) < BATCH_WORDS and any(pools):
            for p in pools:
                while p and p[0] in seen:
                    p.pop(0)
                if p and len(ex) < BATCH_WORDS:
                    seen.add(p[0])
                    ex.append(p.pop(0))
        out.append((c, rs, ex))
    return out


FLOOR = -7.90389321   # 基底「未計數單字」的分數（build_overlay.REFILL_NEW_CHAR 同值）
PER_KEY = 12          # 解碼器每個讀音只試前幾個（core/src/lib.rs PER_KEY）
PROTECT_FILES = ("overlay-manual.tsv", "slang-add.tsv", "rerank-protect.tsv", "word-boost.tsv")


def read_dump(path):
    """core/tests/reading_refill.rs 的傾印 → (W 清單, D 清單, 計數)：清單是 {讀音（以 - 連）: [(詞, 分數字串)]}，計數是 {詞: 通語次數}。"""
    lists, counts = {"W": {}, "D": {}}, {}
    for line in open(path, encoding="utf-8"):
        side, key, rest = line.rstrip("\n").split("\t")
        if side == "C":
            counts[key] = int(rest)
        else:
            lists[side][key] = [tuple(x.rsplit(":", 1)) for x in rest.split(" ")] if rest else []
    return lists["W"], lists["D"], counts


def pushcap(base, cand, protect):
    """§2.15 擠位保護（G5）。base、cand 是加表前、加表後（還沒有上限）的傾印（read_dump）。每個讀音：改前解碼器前 PER_KEY 名裡，
    「原始分數（候選窗的分數）是 FLOOR、通語沒見過、不在 protect」以外的都要保住；最後一個要保住的排第 k，新列最多 PER_KEY − k 個排在它前面，
    其餘排在它前面的新列（分數比它高，或同分而在加表後的清單裡排在它前面）上限壓到嚴格低於它的分數（往下取到小數 8 位，再減 1e-8）。回傳 {(字, 讀音（空白分隔）): 上限字串}。"""
    from decimal import Decimal, ROUND_FLOOR
    _, old_d, counts = base
    _, new_d, _ = cand
    old_w = base[0]
    caps = {}
    for key, old in old_d.items():
        raw = {w: float(s) for w, s in old_w.get(key, [])}
        olds = {w for w, _ in old}
        keep = [i for i, (w, s) in enumerate(old[:PER_KEY]) if not (abs(raw.get(w, float(s)) - FLOOR) < 1e-9 and counts.get(w, 0) == 0 and w not in protect)]
        if not keep:
            continue
        k = keep[-1] + 1
        bar = Decimal(old[k - 1][1])
        new = new_d.get(key, [])
        names = [w for w, _ in new]
        pos = names.index(old[k - 1][0]) if old[k - 1][0] in names else len(names)   # 被擠出前 12 時，清單裡的新列全都在它前面
        ahead = [w for i, (w, s) in enumerate(new) if w not in olds and (i < pos or Decimal(s) > bar)]
        cap = bar.quantize(Decimal("1e-8"), rounding=ROUND_FLOOR)
        if cap >= bar:
            cap -= Decimal("1e-8")      # 嚴格低於：同分時誰排前面看載入順序，不能靠它
        for w in ahead[PER_KEY - k:]:
            caps[(w, key.replace("-", " "))] = str(cap)
    return caps


def is_clean(kind, evidence):
    """docs/spec/lexicon-and-packs.md §2.15「乾淨」：孿生列與 Track A 專用批次的判決不乾淨；其餘要有至少一項乾淨證據（辭典、Unihan、乾淨批次的盲核）。"""
    toks = evidence.split()
    if kind != "char" or any(t.startswith(f"盲核:{TRACK_A_BATCH}") or t == "錯音" for t in toks):
        return False
    return any(t.split(":")[0] in CLEAN_TOKENS or t.startswith("盲核:") for t in toks)


def header_batches(text):
    """reading-refill.tsv 檔頭的 `# batch <代號> <sha256>` 列 → {代號: sha256}。"""
    return dict(m.groups() for m in re.finditer(r"^# batch (\S+) ([0-9a-f]{64})$", text, re.M))


def batch_sha(folder):
    """一個批次資料夾的雜湊：照檔名排序，每個檔的「檔名\\0內容」接起來算 SHA-256。"""
    h = hashlib.sha256()
    for n in sorted(os.listdir(folder)):
        with open(os.path.join(folder, n), "rb") as f:
            h.update(n.encode() + b"\0" + f.read())
    return h.hexdigest()


def check(path, batches=None):
    """reading-refill.tsv 的每一列：7 欄；分數上限欄空白，或 primary／secondary 列的負小數；依據只用規定的詞；乾淨欄等於 is_clean 算出來的；用到的盲核批次在檔頭有雜湊，給了 batches 就核對存檔。回傳錯誤清單。"""
    with open(path, encoding="utf-8-sig") as f:
        text = f.read()
    heads, errs, used, twins, prim = header_batches(text), [], set(), [], set()
    for n, line in enumerate(text.splitlines(), 1):
        if line.startswith("#") or not line.strip():
            continue
        p = line.split("\t")
        if len(p) != 7:
            errs.append(f"{path}:{n}: not seven fields")
            continue
        if p[6] and not (p[3] in ("primary", "secondary", "twin") and bo.REFILL_CAP.match(p[6]) and math.isfinite(float(p[6]))):
            errs.append(f"{path}:{n}: the score cap {p[6]!r} is not a negative decimal on a primary, secondary or twin row")
        toks = p[5].split()
        bad = [t for t in toks if t.split(":")[0] not in EVIDENCE_TOKENS or (t.split(":")[0] == "盲核" and not t[len("盲核:"):].strip())]   # 盲核 一定帶批次代號
        if bad:
            errs.append(f"{path}:{n}: unknown evidence {' '.join(bad)}")
        want = "yes" if is_clean(p[0], p[5]) else "no"
        if p[4] != want:
            errs.append(f"{path}:{n}: clean is {p[4]}, the evidence makes it {want}")
        used |= {t.split(":", 1)[1] for t in toks if t.startswith("盲核:")}
        if p[0] == "twin":
            twins.append((n, p[1], p[2], toks))
        elif p[3] == "primary":
            prim.add(p[1])
    if S2_MARK in text.splitlines():                     # S2：表頭記全部輸入；孿生列不是粵語詞；W2 列的詞含 primary 字
        have = {m.group(1) for m in re.finditer(r"^# input (\S+) [0-9a-f]{64}$", text, re.M)}
        errs += [f"{path}: the header has no input hash for {k}" for k in S2_INPUTS if k not in have]
        named = {w: (r, kind) for w, r, kind, _ in NAMED}
        for n, w, r, toks in twins:
            if w in named:
                want = named[w][1][:3] if named[w][1].endswith("單字") else "辭典詞條"
                if not any(t.split(":")[0] == want for t in toks):
                    errs.append(f"{path}:{n}: named word {w} does not carry {want}")
                continue
            if w in CANTO_WORDS or not bo.CANTO_CHARS.isdisjoint(w):
                errs.append(f"{path}:{n}: {w} is a Cantonese word; no twin is made for it")
            if f"辭典詞條:{w}" not in toks and not prim & set(w):
                errs.append(f"{path}:{n}: twin {w} is neither a dictionary-entry reading nor a word of a primary character")
    for b in sorted(used):
        if b not in heads:
            errs.append(f"{path}: batch {b} has no hash in the header")
        elif batches is not None:
            folder = os.path.join(batches, b)
            if not os.path.isdir(folder):
                errs.append(f"{path}: batch {b} is not archived under {batches}")
            elif batch_sha(folder) != heads[b]:
                errs.append(f"{path}: batch {b} archive hash differs from the header")
    return errs



# ---- S2（LEX-READING-REFILL-1 S2；docs/spec/lexicon-and-packs.md §2.15「S2：辭典門檻程式化」）----
S2_MARK = "# S2"          # 這一行之後是 s2 子命令產生的列；之前的資料列（S1）一列都不動
HIGH_FREQ = -5.5           # 高頻護欄與 tw-conv 鎖：字現有最高單字分數 ≥ 這個值
QUOTE = re.compile(r"[「『]([^」』]+)[」』]")
# 粵語詞（W2 不替它們產生孿生列；只判「是不是粵語詞」，不判讀音）。疊加層沒有語言標記，維基詞典標題同時收粵語與台語詞，所以逐詞列。
CANTO_WORDS = frozenset((
    "嗲地",     # 粵語：爸爸（基底）
    "搭嗲",     # 粵語：搭訕（疊加層 wikt）
    "收嗲",     # 粵語：別撒嬌（疊加層 wikt）
    "詐嗲",     # 粵語：撒嬌（疊加層 wikt）
    "咯嗲",     # 粵語（疊加層 wikt）
    "鯇仔",     # 粵語：小草魚（疊加層 wikt）
    "脆肉鯇",   # 粵語：脆肉草魚（疊加層 wikt）
    "黑鯇",     # 粵語：青魚（疊加層 wikt）
))
# 點名的詞級缺口：(詞, 新讀音, 依據種類, 依據)。依據種類：簡編本單字／重編本單字（依據＝那個字）、重編本詞條（依據＝辭典詞條）。
NAMED = (
    ("肉燥", "ㄖㄡˋ ㄙㄠˋ", "重編本詞條", "肉燥"),
    ("睚眥", "ㄧㄚˊ ㄗˋ", "重編本詞條", "睚眥"),
    ("酢漿草", "ㄘㄨˋ ㄐㄧㄤ ㄘㄠˇ", "重編本詞條", "酢漿草"),
    ("薴烯", "ㄋㄧㄥˊ ㄒㄧ", "重編本詞條", "薺薴"),
    ("京都念慈菴", "ㄐㄧㄥ ㄉㄨ ㄋㄧㄢˋ ㄘˊ ㄢ", "重編本單字", "菴"),
    ("秘魯", "ㄅㄧˋ ㄌㄨˇ", "簡編本單字", "秘"),
    ("祕魯", "ㄅㄧˋ ㄌㄨˇ", "重編本詞條", "祕魯"),   # 和 秘魯 一起補，兩種寫法讀音集合相同、異體類（G6）不變
    ("肉燥飯", "ㄖㄡˋ ㄙㄠˋ ㄈㄢˋ", "重編本詞條", "肉燥"),
)
# 詞級白名單（S2 保守收斂）：W1、W2 只出這些（詞, 讀音），都是詞庫現有讀音不在辭典裡、補的是辭典標準讀音的校音詞；
# 點名清單的詞也都要在這裡。其餘 W1、W2 候選（含已有正確主讀音、補的是另一讀音的詞）這一片不收，留給下一片逐詞判。
WORD_ALLOW = frozenset((w, r) for w, r in (
    ("港墘", "ㄍㄤˇ ㄑㄧㄢˊ"), ("港墘站", "ㄍㄤˇ ㄑㄧㄢˊ ㄓㄢˋ"), ("捷運港墘站", "ㄐㄧㄝˊ ㄩㄣˋ ㄍㄤˇ ㄑㄧㄢˊ ㄓㄢˋ"),
    ("道頓堀", "ㄉㄠˋ ㄉㄨㄣˋ ㄎㄨ"), ("新堀江", "ㄒㄧㄣ ㄎㄨ ㄐㄧㄤ"), ("鸕鶿", "ㄌㄨˊ ㄘˊ"), ("鸕鶿科", "ㄌㄨˊ ㄘˊ ㄎㄜ"),
    ("海鸕鶿", "ㄏㄞˇ ㄌㄨˊ ㄘˊ"), ("水鷚", "ㄕㄨㄟˇ ㄌㄧㄡˋ"), ("落魄", "ㄌㄨㄛˋ ㄊㄨㄛˋ"), ("痙攣", "ㄐㄧㄥˋ ㄌㄨㄢˊ"),
    ("邋遢", "ㄌㄚ ㄊㄚˋ"), ("邋遢", "ㄌㄚ ㄊㄚ˙"), ("肉燥", "ㄖㄡˋ ㄙㄠˋ"), ("肉燥飯", "ㄖㄡˋ ㄙㄠˋ ㄈㄢˋ"),
    ("酢漿草", "ㄘㄨˋ ㄐㄧㄤ ㄘㄠˇ"), ("秘魯", "ㄅㄧˋ ㄌㄨˇ"), ("祕魯", "ㄅㄧˋ ㄌㄨˇ"), ("京都念慈菴", "ㄐㄧㄥ ㄉㄨ ㄋㄧㄢˋ ㄘˊ ㄢ"),
    ("砝碼", "ㄈㄚˇ ㄇㄚˇ"), ("睚眥", "ㄧㄚˊ ㄗˋ"), ("薴烯", "ㄋㄧㄥˊ ㄒㄧ"),
    ("臃腫", "ㄩㄥ ㄓㄨㄥˇ"), ("與會", "ㄩˋ ㄏㄨㄟˋ"), ("疙瘩", "ㄍㄜ ㄉㄚˊ"), ("疙瘩", "ㄍㄜ ㄉㄚ˙"), ("湮滅", "ㄧㄣ ㄇㄧㄝˋ"),
    ("簽署", "ㄑㄧㄢ ㄕㄨˋ"), ("糾葛", "ㄐㄧㄡ ㄍㄜˊ"), ("鯰魚", "ㄋㄧㄢˊ ㄩˊ"), ("道行", "ㄉㄠˋ ㄒㄧㄥˋ"), ("混亂", "ㄏㄨㄣˋ ㄌㄨㄢˋ"),
    ("渾濁", "ㄏㄨㄣˊ ㄓㄨㄛˊ"), ("旱澇", "ㄏㄢˋ ㄌㄠˋ"), ("魚拓", "ㄩˊ ㄊㄚˋ"), ("款曲", "ㄎㄨㄢˇ ㄑㄩ"), ("葫蘆", "ㄏㄨˊ ㄌㄨ˙"),
    ("繡花枕頭", "ㄒㄧㄡˋ ㄏㄨㄚ ㄓㄣˇ ㄊㄡ˙"), ("累贅", "ㄌㄟˇ ㄓㄨㄟˋ"),
    ("雞皮疙瘩", "ㄐㄧ ㄆㄧˊ ㄍㄜ ㄉㄚˊ"), ("雞皮疙瘩", "ㄐㄧ ㄆㄧˊ ㄍㄜ ㄉㄚ˙"),
))
S2_GATES_OK = ("E1", "M1")


def moe_marks(path):
    """重編本 json → {字: [(讀音, 標記)]}，照異音順序；標記 None、又音、讀音、語音。"""
    out = collections.defaultdict(list)
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    for e in data:
        t = e.get("title") or ""
        if len(t) != 1:
            continue
        for h in e.get("heteronyms") or []:
            b = (h.get("bopomofo") or "").strip()
            m = re.match(r"（([^）]*)）", b)
            syl = norm(re.sub(r"（[^）]*）", "", b).strip())
            if syl and all(x[0] != syl for x in out[t]):
                out[t].append((syl, m.group(1) if m else None))
    return out


def tw_multi(path=os.path.join(LEX, "tw-conv.tsv")):
    """tw-conv.tsv 的 char 列裡，計數欄列出 ≥ 2 個不同字的鍵（一個字代表幾個正體字，例如 台＝臺檯颱台）。"""
    out = set()
    with open(path, encoding="utf-8") as f:
        for line in f:
            p = line.rstrip("\n").split("\t")
            if p[0] == "char" and len(p) > 5 and len({x.split(":")[0] for x in p[5].split() if ":" in x and len(x.split(":")[0]) == 1}) >= 2:
                out.add(p[1])
    return out


def dict_reads(w, c, r, moe_word, conc_word):
    """詞 w 在辭典（簡編本優先）裡，字 c 所在的位置有沒有讀 r：'yes'、'no'（有詞條但都不這樣讀）、None（不在辭典）。"""
    for src in (conc_word, moe_word):
        if w in src:
            pos = [i for i, ch in enumerate(w) if ch == c]
            return "yes" if any(rs[i] == r for rs in src[w] for i in pos) else "no"
    return None


def word_index(src):
    """{詞: [音節 tuple]} → {字: {讀音: {詞}}}：哪些詞條在這個字的位置讀這個音。"""
    idx = collections.defaultdict(lambda: collections.defaultdict(set))
    for w, rss in src.items():
        for rs in rss:
            for c, r in zip(w, rs):
                idx[c][r].add(w)
    return idx


def s2_gate(c, r, best, marks, twlock, moe_idx, conc_char, conc_word, conc_idx):
    """S2 的單字辭典門檻，依序判、第一條命中就定 → 規則代號（E1、M1 通過；WO 交詞級；其餘 reject）。"""
    if c in twlock and best is not None and best >= HIGH_FREQ:
        return "L"
    if r in conc_char.get(c, ()):
        return "E1"
    m = dict(marks.get(c, ()))
    if r not in m:
        return "WO" if moe_idx[c][r] or conc_idx[c][r] else "TX"
    if m[r] == "又音":
        return "R1"
    if m[r] == "讀音":
        return "R2"
    sup = moe_idx[c][r]
    if any(w in conc_word and w not in conc_idx[c][r] for w in sup) and not any(w in conc_idx[c][r] for w in sup):
        return "R3"
    if best is not None and best >= HIGH_FREQ:
        return "HF"
    if c in conc_char:
        return "J"
    first = next((x for x, mk in marks[c] if mk in (None, "語音")), None)
    return "M1" if r == first else "M2"


def s2_vote(c, r, verdict, why, moe_word, conc_word):
    """一票（判決、依據）→ 'yes'（一般的收）、'verified'（理由引的詞在辭典這個位置讀 r）、'void'（引的詞在辭典都不這樣讀：作廢）、'no'（不收或不確定）。"""
    if verdict != "收" or "待查" in why or "待覆核" in why:
        return "no"
    st = [dict_reads(w, c, r, moe_word, conc_word) for w in QUOTE.findall(why) if c in w and len(w) > 1]
    return "verified" if "yes" in st else "void" if "no" in st else "yes"


def read_votes(batches):
    """盲核存檔資料夾（每批一個子資料夾，out-sonnet.tsv、out-haiku.tsv：題號、字、讀音、判決、依據）→ {(字, 讀音): (批次, {核對者: (判決, 依據)})}。"""
    out = {}
    for b in sorted(os.listdir(batches)):
        for who in ("sonnet", "haiku"):
            p = os.path.join(batches, b, f"out-{who}.tsv")
            if not os.path.exists(p):
                continue
            for line in open(p, encoding="utf-8"):
                x = line.rstrip("\n").split("\t")
                if len(x) >= 5 and not line.startswith("#"):
                    got = out.setdefault((x[1], x[2]), (b, {}))
                    if got[0] == b:
                        got[1][who] = (x[3], x[4])
    return out


def standard_reading(c, conc_char, marks):
    """字的辭典標準音：簡編本第 1 個單字音；字沒收進簡編本時用重編本第 1 個未標記或標語音的讀音。"""
    if conc_char.get(c):
        return conc_char[c][0]
    return next((x for x, mk in marks.get(c, ()) if mk in (None, "語音")), None)


def variant_class_batch(single, adds):
    """整批異體類檢查（G6，PR #485 審查）：把整批要補的讀音 adds＝{字: {讀音}} 一次加進去，和原詞庫比每個 MERGE 摺疊群裡「哪兩個字讀音集合相同」的關係；
    有改變的群裡，被加了讀音、而且自己參與改變的關係的字 → 回傳那些字（它們這一批的讀音一起不收）。"""
    fold = lambda w: "".join(bc.MERGE.get(ch, ch) for ch in w)
    groups = collections.defaultdict(set)
    for ch in set(single) | set(adds):
        groups[fold(ch)].add(ch)
    bad = set()
    for g in groups.values():
        if len(g) < 2 or not g & set(adds):
            continue
        before = {ch: frozenset(single.get(ch, {})) for ch in g}
        after = {ch: before[ch] | frozenset(adds.get(ch, ())) for ch in g}
        for a in g:
            for b in g:
                if a < b and (before[a] == before[b]) != (after[a] == after[b]):
                    bad |= {a, b} & set(adds)
    return bad


def s2_single(rows, s1pairs, votes, marks, twlock, moe_word, conc_char, conc_word, single, held):
    """S2 單字：S0 候選減去 S1 表裡的對 → [(字, 讀音, 政策, 依據, 規則)]；新音節的對不寫（G3，S3 做）。held＝{(字, 讀音): 閘門}（G1、G2、G5–G8 量到的）。"""
    out, adds = [], collections.defaultdict(set)
    moe_idx, conc_idx = word_index(moe_word), word_index(conc_word)
    for x in rows:
        c, r = x["char"], x["reading"]
        if (c, r) in s1pairs or "NEW_SYL" in x["flags"] or not bo.REFILL_HAN.match(c):
            continue                                # 新音節走 S3；詞庫把注音符號也收成「單字」（ㄎ 讀 ㄎㄜ），不是漢字的不進表
        rule = s2_gate(c, r, x["best"], marks, twlock, moe_idx, conc_char, conc_word, conc_idx)
        b, vs = votes.get((c, r), (None, {}))
        vv = [s2_vote(c, r, *vs[w], moe_word, conc_word) if w in vs else "no" for w in ("sonnet", "haiku")]
        ok = sum(v in ("yes", "verified") for v in vv)
        ev = x["evidence"] + (f" 盲核:{b}" if b else "")
        if rule in S2_GATES_OK and (ok == 2 or (ok == 1 and rule == "E1" and "TOP_SINGLE" not in x["flags"])):
            pol = "primary" if "A" in x["class"] and r == standard_reading(c, conc_char, marks) else "secondary"
            if "HAS_SINGLE_FLIP" in x["flags"]:
                pol, ev = "reject", f"{x['evidence']} 閘門:G3" + (f" 盲核:{b}" if b else "")
            elif "TOP_SINGLE" in x["flags"] and ok < 2:
                pol = "reject"
            out.append([c, r, pol, ev, rule])
            if pol != "reject":
                adds[c].add(r)
        else:
            if rule in S2_GATES_OK and "TOP_SINGLE" in x["flags"] and ok == 1:
                ev = f"{x['evidence']} 閘門:G4" + (f" 盲核:{b}" if b else "")
            elif rule == "L":
                ev = f"{x['evidence']} 閘門:TW" + (f" 盲核:{b}" if b else "")
            out.append([c, r, "reject", ev, rule])
    for c, r in held:                               # --held 擋下的對不會寫進詞庫，G6 不能把它算成這一批補上的讀音
        if c in adds:
            adds[c].discard(r)
    while True:                                     # G6：整批異體類；被擋的字這一批的讀音全部 held，再重算到不變
        bad = variant_class_batch(single, adds)
        if not bad:
            break
        for row in out:
            if row[0] in bad and row[2] in ("primary", "secondary"):
                held.setdefault((row[0], row[1]), "G6")
                adds[row[0]].discard(row[1])
        adds = {k: v for k, v in adds.items() if k not in bad}
    for row in out:
        g = held.get((row[0], row[1]))
        if g and row[2] in ("primary", "secondary"):
            row[2], row[3] = "held", f"{row[3].split(' 盲核:')[0]} 閘門:{g}" + (f" 盲核:{row[3].split(' 盲核:')[1]}" if " 盲核:" in row[3] else "")
    for row in out:
        row[3] += " 複核"
    return out


def word_class_changes(words, single, twins):
    """整批異體類檢查的詞版（G6，tools/build_lm.variant_classes：基底＋疊加層，MERGE 摺疊後字串相同、讀音集合完全相同的詞併成一類）：
    words＝[(詞, 音節 tuple, 來源)]（不含補讀音列）、single＝{字: {讀音: 分數}}、twins＝[(詞, 讀音 tuple)]。把孿生列的讀音整批加進去，
    回傳讓摺疊群裡「哪兩個詞讀音集合相同」的關係改變的孿生列的詞。"""
    fold = lambda w: "".join(bc.MERGE.get(ch, ch) for ch in w)
    reads = collections.defaultdict(set)
    for w, syls, _ in words:
        reads[w].add(tuple(syls))
    for c, rs in single.items():
        reads[c] |= {(r,) for r in rs}
    adds = collections.defaultdict(set)
    for w, r in twins:
        adds[w].add(tuple(r))
    groups = collections.defaultdict(set)
    for w in set(reads) | set(adds):
        groups[fold(w)].add(w)
    bad = set()
    for g in groups.values():
        if len(g) < 2 or not g & set(adds):
            continue
        after = {w: reads[w] | adds.get(w, set()) for w in g}
        for a in g:
            for b in g:
                if a < b and (reads[a] == reads[b]) != (after[a] == after[b]):
                    bad |= {a, b} & set(adds)
    return bad


class Emitter:
    """W1、W2、點名清單共用的跳過規則：一列連同它的一不變調列，有任何一列和詞已有的讀音或同一批前面列產生的重複、或含基底沒有的音節，就不出。
    drop＝閘門擋下的 {(詞, 讀音 tuple)}：主列或它的變調列有任何一個在裡面，整個家族都不出（擋下 不好 ㄅㄨˋ ㄏㄠˋ 時，ㄅㄨˊ ㄏㄠˋ 不能再把它當變調列帶回來）。"""

    def __init__(self, have, syllables, skip_words, drop=frozenset()):
        self.have, self.syllables, self.skip, self.drop = have, syllables, skip_words, drop
        self.why = collections.Counter()

    def family(self, w, new):
        return [tuple(new)] + ([tuple(v)] if (v := bo.sandhi_variant(w, list(new))) else [])

    def held(self, w, new):
        return any((w, r) in self.drop for r in self.family(w, new))

    def emit(self, w, new):
        if w in self.skip:
            self.why["pack word"] += 1
            return False
        rows = self.family(w, new)
        if self.held(w, new):
            self.why["held"] += 1
            return False
        if any(s not in self.syllables for r in rows for s in r):
            self.why["new syllable"] += 1
            return False
        if any(r in self.have[w] for r in rows):
            self.why["duplicate"] += 1
            return False
        self.have[w].update(rows)
        return True


def s2_words(words, moe_word, conc_word, moe_char, conc_char, marks, prim, twlock, s1rows, syllables, skip_words, drop=frozenset(), named=NAMED, allow=WORD_ALLOW):
    """W1（簡編本詞條缺口）→ W2（primary 字的受污染詞）→ 點名清單 → [(詞, 讀音 tuple, 依據, 路)]。prim＝{字: (標準音, 批次)}（套完 G3、G4 與各閘門之後）。
    allow＝詞級白名單 {(詞, 讀音（空白分隔）)}：W1、W2 只出名單裡的，名單外的候選數在 why["deferred"]；名單裡的每一列都要產出或被 drop 擋下，否則中止。"""
    have = collections.defaultdict(set)
    for w, syls, _ in words:
        have[w].add(tuple(syls))
    drop = {(w, tuple(r.split(" "))) for w, r in drop}
    em, out = Emitter(have, syllables, skip_words, drop), []
    allow = {(w, tuple(r.split(" "))) for w, r in allow}
    lexw = {w: set(v) for w, v in have.items()}

    def take(w, rs):
        if (w, rs) in allow:
            return em.emit(w, rs)
        em.why["deferred"] += 1
        return False
    for w in sorted(conc_word):                                     # W1
        if w not in lexw:
            continue
        for rs in conc_word[w]:
            if rs in lexw[w]:
                continue
            near = min(lexw[w], key=lambda x: sum(a != b for a, b in zip(x, rs)))
            if all(w[i] in "一不" for i, (a, b) in enumerate(zip(near, rs)) if a != b):
                continue
            if take(w, rs):
                out.append((w, rs, f"簡編本 辭典詞條:{w}", "W1"))
    for w, syls, _ in sorted(words, key=lambda x: (x[0], x[1])):    # W2
        if w in conc_word or w in CANTO_WORDS or not bo.CANTO_CHARS.isdisjoint(w):
            continue
        new, hit = list(syls), None
        for i, ch in enumerate(w):
            if ch in prim and ch not in twlock and syls[i] not in set(moe_char.get(ch, ())) | set(conc_char.get(ch, ())):
                new[i], hit = prim[ch][0], ch
        if hit is None or (w in moe_word and tuple(new) not in moe_word[w]) or tuple(new) in lexw.get(w, ()):
            continue
        if take(w, tuple(new)):
            src = "簡編本" if conc_char.get(hit) else "重編本"
            out.append((w, tuple(new), f"{src} 盲核:{prim[hit][1]}" if prim[hit][1] else src, "W2"))
    for w, reading, kind, ref in named:                              # 點名清單：不套 W2 的 primary 限制、粵語與 tw-conv 排除
        new = tuple(reading.split(" "))
        if (w, new) not in allow:
            raise SystemExit(f"named word {w} {reading} is not in the word allow list")
        if em.held(w, new):                                          # --held 明確擋下的點名詞不出
            continue
        tok = named_check(w, new, kind, ref, lexw, moe_word, conc_word, moe_char, conc_char, s1rows)   # 先核對依據，W1、W2 已出同一列也一樣
        if any(x[0] == w and x[1] == new for x in out):              # W1、W2 已經出了同一列（白名單上的點名詞也可能走那兩條路）
            continue
        if em.emit(w, new):
            out.append((w, new, tok, "named"))
        else:
            raise SystemExit(f"named word {w} {reading} was skipped ({dict(em.why)}); stop and report")
    made = {(w, r) for w, rs, _, _ in out for r in em.family(w, rs)}     # 含跟著主列產生的一不變調列
    missing = sorted(f"{w} {' '.join(r)}" for w, r in allow - made if not em.held(w, r))
    if missing:
        raise SystemExit(f"allow-list rows not made by W1, W2 or the named list: {'; '.join(missing)}; stop and report")
    return out, em.why


def named_check(w, new, kind, ref, lexw, moe_word, conc_word, moe_char, conc_char, s1rows):
    """點名清單的核對：(a) 依據在指定辭典、指定種類裡真的有；(b) 新讀音只在指定位置和詞的某個現有讀音不同；(c) 單字依據的 token 出現在 S1 表同一個（字, 讀音）那一列。回傳依據欄字串。"""
    if w not in lexw:
        raise SystemExit(f"named word {w} is not in the lexicon")
    near = min(lexw[w], key=lambda x: sum(a != b for a, b in zip(x, new)))
    diff = [i for i, (a, b) in enumerate(zip(near, new)) if a != b]
    if not diff:
        raise SystemExit(f"named word {w} already reads {' '.join(new)}")
    if kind in ("簡編本單字", "重編本單字"):
        table = conc_char if kind == "簡編本單字" else moe_char
        tok = kind[:3]
        if any(w[i] != ref for i in diff) or new[diff[0]] not in table.get(ref, ()):
            raise SystemExit(f"named word {w}: {kind} {ref} {new[diff[0]]} is not in the dictionary, or other places differ")
        if tok not in s1rows.get((ref, new[diff[0]]), "").split():
            raise SystemExit(f"named word {w}: the S1 row of {ref} {new[diff[0]]} does not carry {tok}")
        return tok
    if kind != "重編本詞條" or ref not in moe_word:
        raise SystemExit(f"named word {w}: {kind} {ref} is not a dictionary entry")
    for i in diff:
        if dict_reads(ref, w[i], new[i], moe_word, {}) != "yes":
            raise SystemExit(f"named word {w}: the entry {ref} does not read {w[i]} {new[i]}")
    return f"重編本 辭典詞條:{ref}"


S2_INPUTS = ("moedict-revised-json", "concised-zip", "mcbpmf-data.txt", "overlay-add.tsv-without-refill", "sandhi-add.tsv",  # historical header key kept for reading-refill.tsv
             "names-add.tsv-without-refill", "tw-conv.tsv", "generator", "held", "cap")   # PR #485 審查：表頭記全部輸入


def sha_without_refill(path):
    """疊加層、名單層去掉兩種補讀音標籤的列後的 SHA-256（表本身會產生那些列，算進去就成了循環）。"""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for line in f:
            p = line.rstrip(b"\n").split(b"\t")
            if not (len(p) > 3 and p[3].decode() in bo.REFILL_TAGS):
                h.update(line)
    return h.hexdigest()


def leaked_held(held, lex):
    """反查建好的檔：overlay-add.tsv、names-add.tsv 裡標籤是補讀音的列，(字或詞, 讀音) 不能是 held 的對或它的一不變調列。回傳偷渡進來的列。"""
    bad = {(w, tuple(r.split(" "))) for w, r in held}
    bad |= {(w, tuple(v)) for w, r in bad if (v := bo.sandhi_variant(w, list(r)))}
    out = []
    for f in ("overlay-add.tsv", "names-add.tsv"):
        for line in open(os.path.join(lex, f), encoding="utf-8"):
            p = line.rstrip("\n").split("\t")
            if len(p) > 3 and p[3] in bo.REFILL_TAGS and (p[1], tuple(p[0].split("-"))) in bad:
                out.append(f"{f}: {p[1]} {p[0]}")
    return out


def read_pairs_file(path, what):
    """--held、--cap 的檔：每行 字或詞<TAB>讀音（空白分隔）<TAB>值；# 與空行略過。回傳 {(字或詞, 讀音): 值}；格式不對就中止。"""
    out = {}
    for n, line in enumerate(open(path, encoding="utf-8"), 1):
        p = line.rstrip("\n").split("\t")
        if not line.strip() or line.startswith("#"):
            continue
        good = len(p) == 3 and len(p[1].split(" ")) == len(p[0]) and (
            re.fullmatch(r"G\d+w?", p[2]) if what == "held" else (bo.REFILL_CAP.match(p[2]) and math.isfinite(float(p[2]))))
        if not good:
            sys.exit(f"{path}:{n}: a --{what} row is 字或詞<TAB>讀音<TAB>" + ("G<編號>" if what == "held" else "負小數"))
        out[(p[0], p[1])] = p[2]
    return out


def s2_table(text, single_rows, word_rows, caps, inputs):
    """S1 的資料列原樣保留，檔頭的 # input 換成 inputs，S2_MARK 之後接 S2 的列。回傳整份表的文字。"""
    lines = text.split("\n")
    if S2_MARK in lines:
        lines = lines[:lines.index(S2_MARK)]
    while lines and not lines[-1]:
        lines.pop()
    head = [l for l in lines if l.startswith("# ") and not l.startswith("# input ")]
    body = [l for l in lines if not l.startswith("#")]
    head_top = [l for l in head if not l.startswith("# batch ")]
    batches = [l for l in lines if l.startswith("# batch ")]
    out = head_top + [f"# input {k} {v}" for k, v in inputs] + batches + body + [S2_MARK]
    for c, r, pol, ev, _rule in single_rows:
        cap = caps.get((c, r), "") if pol in ("primary", "secondary") else ""
        out.append(f"char\t{c}\t{r}\t{pol}\t{'yes' if is_clean('char', ev) else 'no'}\t{ev}\t{cap}")
    for w, rs, ev, _path in word_rows:
        out.append(f"twin\t{w}\t{' '.join(rs)}\ttwin\tno\t{ev}\t{caps.get((w, ' '.join(rs)), '')}")
    return "\n".join(out) + "\n"


def write_candidates(rows, out):
    cols = ("tier", "class", "char", "reading", "clean", "flags", "rank", "best", "current", "evidence", "dict_words", "lex_words")
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        f.write("\t".join(cols) + "\n")
        for x in rows:
            f.write("\t".join((x["tier"], "+".join(sorted(x["class"])), x["char"], x["reading"], x["clean"], ",".join(x["flags"]), str(x["rank"]),
                               "NA" if x["best"] is None else f"{x['best']:.8f}", " ".join(x["current"]), x["evidence"],
                               "|".join(x["dict_words"][:6]), "|".join(sorted({w for w, _ in x["lex_words"]})[:6]))) + "\n")


def self_test():
    single = {"甲": {"ㄐㄧㄚˇ": -5.0}, "乙": {"ㄧˇ": -6.0}, "丙": {"ㄅㄧㄥˇ": -7.0}, "衣": {"ㄧˋ": -4.0}}   # 衣 holds ㄧˋ above the floor
    words = [("甲乙", ("ㄐㄧㄚˇ", "ㄧˋ"), "overlay"), ("丙丁", ("ㄅㄧㄥ", "ㄉㄧㄥ"), "base")]
    moe_char = {"甲": ["ㄐㄧㄚˇ", "ㄐㄧㄚ"], "乙": ["ㄧˇ", "ㄧˋ"], "丙": ["ㄅㄧㄥ"], "丁": ["ㄉㄧㄥ"]}
    moe_word = {"甲乙": [("ㄐㄧㄚˇ", "ㄧˋ")]}
    conc_char, conc_word = {"甲": ["ㄐㄧㄚˇ"]}, {}
    rows = {(x["char"], x["reading"]): x for x in candidates(single, words, moe_char, moe_word, conc_char, conc_word, {"ㄐㄧㄚˇ", "ㄐㄧㄚ", "ㄧˇ", "ㄧˋ", "ㄅㄧㄥ", "ㄉㄧㄥ"})}
    assert rows[("甲", "ㄐㄧㄚ")]["class"] == {"C"} and rows[("甲", "ㄐㄧㄚ")]["tier"] == "T3b", rows[("甲", "ㄐㄧㄚ")]
    assert rows[("乙", "ㄧˋ")]["tier"] == "T2" and rows[("乙", "ㄧˋ")]["clean"] == "yes", "a dictionary word reading is clean; the overlay use only corroborates"
    assert rows[("丙", "ㄅㄧㄥ")]["class"] == {"A"} and rows[("丙", "ㄅㄧㄥ")]["tier"] == "T3a" and "HAS_SINGLE_FLIP" in rows[("丙", "ㄅㄧㄥ")]["flags"], rows[("丙", "ㄅㄧㄥ")]
    assert rows[("丁", "ㄉㄧㄥ")]["class"] == {"D"}
    pool = epool(single, [("丙甲", ("ㄅㄧㄥˇ", "ㄐㄧㄚˇ"), "base"), ("甲丙", ("ㄐㄧㄚˇ", "ㄉㄧㄥ"), "base")], moe_char, conc_char)
    assert set(pool) == {"丙"} and pool["丙"] == [("甲丙", "ㄐㄧㄚˇ-ㄉㄧㄥ", "base")], pool
    s1 = select_s1(list(rows.values()), pool)
    assert ("乙", "ㄧˋ") in {(x["char"], x["reading"]) for x in s1} and all(x["char"] != "丙" for x in s1), s1
    assert ("甲", "ㄐㄧㄚˇ") not in rows, "a reading the lexicon has is no candidate"
    v = {"佔": {"ㄓㄢˋ": -4.3}, "占": {"ㄓㄢˋ": -4.6, "ㄓㄢ": -6.8}, "污": {"ㄨ": -4.4}, "汙": {"ㄨ": -5.2}}
    assert variant_class_change("佔", "ㄓㄢ", v) and variant_class_change("汙", "ㄨㄚ", v), "a new class and a broken class are both changes"
    assert not variant_class_change("佔", "ㄓㄚ", v) and not variant_class_change("甲", "ㄧˇ", single)
    assert not is_clean("char", "疊加層用例") and not is_clean("char", "基底用例 疊加層用例"), "overlay readings come from the base: no clean evidence"
    assert is_clean("char", "重編本 基底用例") and not is_clean("twin", "簡編本") and not is_clean("char", "盲核:E1 錯音") and is_clean("char", "盲核:C1")
    with tempfile.TemporaryDirectory() as d:
        bd = os.path.join(d, "batches", "C1")
        os.makedirs(bd)
        with open(os.path.join(bd, "input.tsv"), "w", encoding="utf-8") as f:
            f.write("x\n")
        good = batch_sha(bd)
        table = os.path.join(d, "t.tsv")
        for head, body, ok in ((f"# batch C1 {good}\n", "char\t乙\tㄧˋ\tsecondary\tyes\t盲核:C1\t\n", True),
                               ("", "char\t乙\tㄧˋ\tsecondary\tyes\t盲核:C1\t\n", False),             # the batch has no hash in the header
                               (f"# batch C1 {'0' * 64}\n", "char\t乙\tㄧˋ\tsecondary\tyes\t盲核:C1\t\n", False),   # the archive's hash differs
                               ("", "char\t乙\tㄧˋ\tsecondary\tyes\t疊加層用例\t\n", False),          # clean written, the evidence makes it no
                               ("", "char\t乙\tㄧˋ\tsecondary\tno\t論壇\t\n", False),               # unknown evidence
                               ("", "char\t乙\tㄧˋ\tsecondary\tyes\t簡編本 盲核\t\n", False),        # 盲核 without a batch id
                               (f"# batch C1 {good}\n", "char\t乙\tㄧˋ\tsecondary\tyes\t盲核:C1\t-7.30183322\n", True),
                               ("", "char\t乙\tㄧˋ\theld\tyes\t重編本 閘門:G7\t-7.3\n", False),   # a cap on a row that writes nothing
                               ("", "char\t乙\tㄧˋ\tsecondary\tyes\t重編本\t7.3\n", False),       # a cap that is no negative decimal
                               ("", "char\t乙\tㄧˋ\tsecondary\tyes\t重編本\n", False)):         # six fields
            with open(table, "w", encoding="utf-8") as f:
                f.write(head + body)
            assert (check(table, os.path.join(d, "batches")) == []) == ok, (head, body, check(table, os.path.join(d, "batches")))
        os.rename(bd, os.path.join(d, "batches", "gone"))
        with open(table, "w", encoding="utf-8") as f:
            f.write(f"# batch C1 {good}\nchar\t乙\tㄧˋ\tsecondary\tyes\t盲核:C1\t\n")
        assert any("not archived" in e for e in check(table, os.path.join(d, "batches")))
    # batch_items：讀音含詞庫、辭典與待審的讀音，依位元組排序；例詞各讀音輪流取、只給詞、至多 BATCH_WORDS 個
    items = batch_items(["甲"], {"甲": {"ㄐㄧㄚˇ": -5.0}}, [("乙甲", ("ㄧˇ", "ㄐㄧㄚ"), "overlay"), ("甲甲", ("ㄐㄧㄚˇ", "ㄐㄧㄚˇ"), "base")],
                        {"甲": ["ㄐㄧㄚˇ"]}, {"甲乙": [("ㄐㄧㄚˇ", "ㄧˇ")], "甲丙": [("ㄐㄧㄚˇ", "ㄅㄧㄥˇ")]}, {}, {}, {"甲": ["ㄍㄜˇ"]})
    assert items == [("甲", ["ㄍㄜˇ", "ㄐㄧㄚˇ"], ["甲丙", "甲乙"])], items   # 乙甲 uses a reading the item does not list; 甲甲 is a base-only word
    # pushcap：ㄊ 的前 12 名裡，第 12 名「銻」有計數（要保住），第 11 名是 FLOOR 且沒計數、不在保護表（可以擠）。
    old = [(f"字{i}", f"-{5 + i / 10:.8f}") for i in range(10)] + [("罕", f"{FLOOR:.8f}"), ("銻", "-7.12574196"), ("尾", f"{FLOOR:.8f}")]
    base = ({"ㄊ": old}, {"ㄊ": old}, {"銻": 490})
    new = sorted(old + [("北", "-6.80000000"), ("南", "-6.90000000")], key=lambda x: -float(x[1]))
    cand = ({}, {"ㄊ": new}, {})
    assert pushcap(base, cand, set()) == {("北", "ㄊ"): "-7.12574197", ("南", "ㄊ"): "-7.12574197"}, "銻 is 12th and counted: no new row may pass it"
    # 同分：新列「平」和銻同分、在加表後的清單裡排在銻前面，也要壓到嚴格低於銻
    tie = sorted(old + [("平", "-7.12574196")], key=lambda x: -float(x[1]))
    tie.insert(tie.index(("銻", "-7.12574196")), tie.pop(tie.index(("平", "-7.12574196"))))
    assert pushcap(base, ({}, {"ㄊ": tie}, {}), set()) == {("平", "ㄊ"): "-7.12574197"}, "a tied new row listed ahead of 銻 is capped strictly below it"
    tie.insert(tie.index(("銻", "-7.12574196")) + 1, tie.pop(tie.index(("平", "-7.12574196"))))
    assert pushcap(base, ({}, {"ㄊ": tie}, {}), set()) == {}, "a tied new row listed after 銻 passes nothing"
    old2 = old[:11] + [("銻", f"{FLOOR:.8f}"), old[12]]
    base = ({"ㄊ": old2}, {"ㄊ": old2}, {})
    cand = ({}, {"ㄊ": sorted(old2 + [("北", "-6.80000000"), ("南", "-6.90000000")], key=lambda x: -float(x[1]))}, {})
    assert pushcap(base, cand, set()) == {}, "the 11th and 12th are floor rows the model never saw: both new rows may pass them"
    assert pushcap(base, cand, {"罕"}) == {("南", "ㄊ"): "-7.90389322"}, "a protected 11th lets one new row ahead, the other is capped strictly below it"
    s2_self_test()
    print("reading_refill_audit self-test OK")


def s2_self_test():
    """S2 的合成案例。"""
    E = collections.defaultdict(lambda: collections.defaultdict(set))
    idx = lambda d: word_index(d)
    marks = {"甲": [("ㄐㄧㄚˇ", None), ("ㄍㄜ", "又音"), ("ㄍㄜˇ", "讀音"), ("ㄍㄜˋ", None), ("ㄍㄜˊ", None)],
             "丁": [("ㄉㄧㄥ", None), ("ㄓㄥ", None)], "丙": [("ㄅㄧㄥˇ", None)]}
    conc_char = {"甲": ["ㄐㄧㄚˇ"], "乙": ["ㄧˇ"]}
    moe_word, conc_word = {"甲子": [("ㄍㄜˋ", "ㄗˇ")], "甲午": [("ㄍㄜˊ", "ㄨˇ")]}, {"甲子": [("ㄐㄧㄚˇ", "ㄗˇ")], "甲午": [("ㄍㄜˊ", "ㄨˇ")]}
    g = lambda c, r, best=-7.0, tw=(): s2_gate(c, r, best, marks, set(tw), idx(moe_word), conc_char, conc_word, idx(conc_word))
    assert g("甲", "ㄐㄧㄚˇ", -3.0, ("甲",)) == "L", "a tw-conv multi-form character at high frequency is locked"
    assert g("甲", "ㄐㄧㄚˇ", -7.0, ("甲",)) == "E1", "the lock needs high frequency"
    assert g("甲", "ㄍㄜ") == "R1" and g("甲", "ㄍㄜˇ") == "R2"
    assert g("甲", "ㄍㄜˋ") == "R3", "甲子 reads 甲 ㄍㄜˋ in the revised dictionary but ㄐㄧㄚˇ in the concise one"
    assert g("甲", "ㄍㄜˊ", -5.0) == "HF" and g("甲", "ㄍㄜˊ") == "J", "甲午 supports ㄍㄜˊ in both dictionaries: not R3"
    assert g("丁", "ㄉㄧㄥ") == "M1" and g("丁", "ㄓㄥ") == "M2" and g("丙", "ㄅㄧㄥ") == "TX"
    assert g("乙", "ㄍㄜˊ") == "TX"
    v = lambda why, verdict="收": s2_vote("甲", "ㄍㄜˊ", verdict, why, moe_word, conc_word)
    assert v("「甲午」年") == "verified" and v("「甲子」年") == "void" and v("「甲某」人名") == "yes" and v("x", "不收") == "no" and v("待查：x") == "no"
    # G4：會排第一的對要兩票；E1 平常一票有效就收；G6 整批異體類
    def one(flags, votes, cls={"A"}, best=-7.0, c="乙", r="ㄧˇ", single=None, held=None):
        row = {"char": c, "reading": r, "flags": flags, "best": best, "class": cls, "evidence": "簡編本"}
        vs = {("乙", "ㄧˇ"): ("C9", {"sonnet": votes[0], "haiku": votes[1]})}
        return s2_single([row], set(), vs, {}, set(), {}, {"乙": ["ㄧˇ"]}, {}, single or {}, held if held is not None else {})
    yes, no = ("收", "x"), ("不收", "x")
    assert one([], (yes, no))[0][2] == "primary", "E1 with one valid yes is taken"
    assert one(["TOP_SINGLE"], (yes, no))[0][2:4] == ["reject", "簡編本 閘門:G4 盲核:C9 複核"], "G4: a pair that would rank first needs both"
    assert one(["TOP_SINGLE"], (yes, yes))[0][2] == "primary"
    assert one([], (yes, yes), held={("乙", "ㄧˇ"): "G7"})[0][2:4] == ["held", "簡編本 閘門:G7 盲核:C9 複核"]
    assert one([], (yes, yes), c="ㄎ") == [], "a bopomofo letter the lexicon keeps as a word is not a character"
    assert word_class_changes([("秘魯", ("ㄇㄧˋ", "ㄌㄨˇ"), "base"), ("祕魯", ("ㄇㄧˋ", "ㄌㄨˇ"), "base")], {}, [("秘魯", ("ㄅㄧˋ", "ㄌㄨˇ"))]) == ({"秘魯"} if bc.MERGE.get("祕") == "秘" or bc.MERGE.get("秘") == "祕" else set())
    assert word_class_changes([("秘魯", ("ㄇㄧˋ", "ㄌㄨˇ"), "base"), ("祕魯", ("ㄇㄧˋ", "ㄌㄨˇ"), "base")], {}, [("秘魯", ("ㄅㄧˋ", "ㄌㄨˇ")), ("祕魯", ("ㄅㄧˋ", "ㄌㄨˇ"))]) == set()
    assert variant_class_batch({"乙": {"ㄧˇ": 0}, "乚": {"ㄧˇ": 0}}, {}) == set()
    fold = dict(bc.MERGE)
    a, b = next(iter(fold.items())) if fold else ("乚", "乙")
    assert variant_class_batch({a: {"ㄅ": 0}, b: {"ㄅ": 0}}, {a: {"ㄆ"}}) == {a}, "a reading on one side of a fold pair splits the class"
    assert variant_class_batch({a: {"ㄅ": 0}, b: {"ㄅ": 0}}, {a: {"ㄆ"}, b: {"ㄆ"}}) == set(), "the same reading on both sides keeps it: judged as a batch"
    pair = [{"char": c, "reading": "ㄆ", "flags": [], "best": -7.0, "class": {"A"}, "evidence": "簡編本"} for c in (a, b)]
    vs2 = {(c, "ㄆ"): ("C9", {"sonnet": yes, "haiku": yes}) for c in (a, b)}
    got = {r[0]: r[2] for r in s2_single(pair, set(), vs2, {}, set(), {}, {a: ["ㄆ"], b: ["ㄆ"]}, {},
                                          {a: {"ㄅ": 0}, b: {"ㄅ": 0}}, {(a, "ㄆ"): "G7"})}
    assert got == {a: "held", b: "held"}, f"G6 must not count a --held pair as added: holding {a} ㄆ splits the class unless {b} ㄆ is held too ({got})"
    # 詞級：W1、W2、點名清單與跳過規則
    syl = {"ㄅㄨˋ", "ㄅㄨˊ", "ㄏㄠˋ", "ㄏㄠˇ", "ㄉㄧㄚ", "ㄉㄧㄝ", "ㄗ", "ㄗˇ", "ㄐㄧㄚˇ", "ㄍㄜˋ", "ㄏㄨㄛ", "ㄌㄨˇ", "ㄅㄧˋ", "ㄇㄧˋ", "ㄆㄥˊ", "ㄧㄡˇ"}
    words = [("不好", ("ㄅㄨˋ", "ㄏㄠˇ"), "base"), ("嗲嗲", ("ㄉㄧㄚ", "ㄉㄧㄚ"), "overlay"), ("收嗲", ("ㄉㄧㄚ", "ㄉㄧㄚ"), "overlay"),
             ("嗲子", ("ㄉㄧㄚ", "ㄗ"), "overlay"), ("鴨子", ("ㄐㄧㄚˇ", "ㄗ"), "overlay"), ("秘魯", ("ㄇㄧˋ", "ㄌㄨˇ"), "base"), ("朋友", ("ㄆㄥˊ", "ㄧㄡˇ"), "base")]
    conc_w = {"不好": [("ㄅㄨˋ", "ㄏㄠˋ"), ("ㄅㄨˊ", "ㄏㄠˋ")], "嗲子": [("ㄉㄧㄚ", "ㄗ")]}
    moe_c = {"嗲": ["ㄉㄧㄝ"], "鴨": ["ㄧㄚ"], "秘": ["ㄅㄧˋ", "ㄇㄧˋ"], "子": ["ㄗˇ", "ㄗ"]}
    prim = {"嗲": ("ㄉㄧㄝ", "C2")}
    canto = CANTO_WORDS | {"收嗲"}
    named = (("秘魯", "ㄅㄧˋ ㄌㄨˇ", "簡編本單字", "秘"),)
    run = lambda allow, drop=frozenset(), nm=named: s2_words(words, {}, conc_w, moe_c, {"秘": ["ㄅㄧˋ"]}, {}, prim, {"秘"}, {("秘", "ㄅㄧˋ"): "簡編本 重編本"},
                                                              syl, set(), drop=drop, named=nm, allow=allow)
    ok = {("不好", "ㄅㄨˋ ㄏㄠˋ"), ("嗲嗲", "ㄉㄧㄝ ㄉㄧㄝ"), ("秘魯", "ㄅㄧˋ ㄌㄨˇ")}
    out, why = run(ok)
    got = {(w, " ".join(r)): p for w, r, _, p in out}
    assert got == {("不好", "ㄅㄨˋ ㄏㄠˋ"): "W1", ("嗲嗲", "ㄉㄧㄝ ㄉㄧㄝ"): "W2", ("秘魯", "ㄅㄧˋ ㄌㄨˇ"): "named"}, got
    assert why["deferred"] == 1, "不好 ㄅㄨˊ ㄏㄠˋ is a candidate outside the allow list: counted, not made"
    if "收嗲" not in CANTO_WORDS:
        raise AssertionError("收嗲 is a Cantonese word")
    # 名單上但規則不產生的列：嗲子（有簡編本詞條，只走 W1）、鴨子（鴨 不是 primary 字）、收嗲（粵語詞）→ 中止並列出
    try:
        run(ok | {("嗲子", "ㄉㄧㄝ ㄗ"), ("鴨子", "ㄧㄚ ㄗ"), ("收嗲", "ㄉㄧㄝ ㄉㄧㄝ")})
    except SystemExit as e:
        assert all(x in str(e) for x in ("嗲子 ㄉㄧㄝ ㄗ", "鴨子 ㄧㄚ ㄗ", "收嗲 ㄉㄧㄝ ㄉㄧㄝ")) and "不好" not in str(e), str(e)
    else:
        raise AssertionError("allow-list rows the rules do not make should stop")
    # 變調家族：擋下 不好 ㄅㄨˋ ㄏㄠˋ 時，名單上的 ㄅㄨˊ ㄏㄠˋ 也不出（它的變調列就是被擋的那一列）
    both = ok | {("不好", "ㄅㄨˊ ㄏㄠˋ")}
    assert {(w, " ".join(r)) for w, r, _, _ in run(both)[0]} == ok, "without a hold the second reading is the first one's sandhi row"
    out, why = run(both, drop={("不好", "ㄅㄨˋ ㄏㄠˋ")})
    assert not any(w == "不好" for w, _, _, _ in out) and why["held"] == 2, (out, dict(why))   # 被擋的那一列與帶它回來的那一列
    assert not any(w == "秘魯" for w, _, _, _ in run(ok, drop={("秘魯", "ㄅㄧˋ ㄌㄨˇ")})[0]), "a held named word is not made"
    for bad, msg in ((("秘魯", "ㄅㄧˋ ㄌㄨˇ", "重編本單字", "秘"), "S1 row"), (("秘魯", "ㄅㄧˋ ㄌㄨˇ", "簡編本單字", "魯"), "not in the dictionary"),
                     (("朋友", "ㄆㄥˊ ㄧㄡˇ", "簡編本單字", "朋"), "already reads"), (("秘魯", "ㄅㄧˋ ㄌㄨˇ", "重編本詞條", "秘密"), "not a dictionary entry"),
                     (("秘魯", "ㄅㄧˋ ㄌㄨˇ", "簡編本單字", "秘"), "allow list")):
        try:
            s2_words(words, {}, conc_w, moe_c, {"秘": ["ㄅㄧˋ"]}, {}, {}, set(), {("秘", "ㄅㄧˋ"): "簡編本"}, syl, set(), named=(bad,),
                     allow=set() if msg == "allow list" else {(bad[0], bad[1])})
        except SystemExit as e:
            assert msg in str(e), (bad, str(e))
        else:
            raise AssertionError(f"named {bad} should stop")
    em = Emitter(collections.defaultdict(set, {"甲乙": {("ㄐㄧㄚˇ", "ㄍㄜˋ")}}), {"ㄐㄧㄚˇ", "ㄍㄜˋ"}, {"詞包詞"})
    assert not em.emit("甲乙", ("ㄐㄧㄚˇ", "ㄍㄜˋ")) and not em.emit("甲乙", ("ㄐㄧㄚˇ", "ㄇㄥ")) and not em.emit("詞包詞", ("ㄐㄧㄚˇ", "ㄍㄜˋ", "ㄍㄜˋ"))
    assert dict(em.why) == {"duplicate": 1, "new syllable": 1, "pack word": 1}
    assert {w for w, _ in WORD_ALLOW} >= {n[0] for n in NAMED}, "every named word is on the allow list"
    # check：S2 的表頭要記全部輸入；粵語詞與不是 primary 字也不是辭典詞條的孿生列不收
    with tempfile.TemporaryDirectory() as d:
        t = os.path.join(d, "t.tsv")
        head = "# x\n" + "".join(f"# input {k} {'0' * 64}\n" for k in S2_INPUTS)
        body = "char\t嗲\tㄉㄧㄝ\tprimary\tyes\t簡編本\t\ntwin\t嗲嗲\tㄉㄧㄝ ㄉㄧㄝ\ttwin\tno\t簡編本\t-7.00000000\n"
        with open(t, "w", encoding="utf-8") as f:
            f.write(head + S2_MARK + "\n" + body)
        assert check(t) == [], check(t)
        with open(t, "w", encoding="utf-8") as f:
            f.write(head.replace("# input cap", "# inputx cap") + S2_MARK + "\n" + body + "twin\t收嗲\tㄉㄧㄝ ㄉㄧㄝ\ttwin\tno\t簡編本\t\ntwin\t鴨子\tㄧㄚ ㄗ\ttwin\tno\t重編本\t\n")
        errs = check(t)
        assert any("no input hash for cap" in e for e in errs) and any("Cantonese" in e for e in errs) and any("鴨子" in e for e in errs), errs
        # 反查：held 的對或它的變調列出現在建好的檔就算偷渡；別的標籤的同一列不算
        for f, body in (("overlay-add.tsv", "ㄅㄨˊ-ㄏㄠˋ\t不好\t-7.1\trefill\nㄅㄨˋ-ㄏㄠˇ\t不好\t-7.0\tmanual\n"), ("names-add.tsv", "ㄆㄣˋ\t噴\t-7.2\tnames\n")):
            with open(os.path.join(d, f), "w", encoding="utf-8") as g:
                g.write(body)
        assert leaked_held({("不好", "ㄅㄨˋ ㄏㄠˋ"): "G7w", ("噴", "ㄆㄣˋ"): "G5"}, d) == ["overlay-add.tsv: 不好 ㄅㄨˊ-ㄏㄠˋ"]


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("candidates")
    c.add_argument("out")
    sl = sub.add_parser("s1", help="寫 S1 的 reading-refill.tsv（檔頭＋資料列）")
    sl.add_argument("out")
    sl.add_argument("--held", help="被解碼閘門擋下的對：每行 字<TAB>讀音<TAB>閘門代號（例如 G7）；寫成 held 列")
    sl.add_argument("--cap", help="pushcap 的輸出：每行 字<TAB>讀音<TAB>分數上限；寫進第 7 欄")
    bt = sub.add_parser("batch", help="乾淨批次的盲核題目（判準(1)）：表中 primary／secondary／held 列的字，一字一題")
    bt.add_argument("out", help="輸出資料夾（不存在）：<批次>/input.tsv 給核對者；key.tsv（題號→表中的對）只給 main，放在批次資料夾之外")
    bt.add_argument("--table", default=bo.REFILL)
    bt.add_argument("--prefix", default="C", help="批次代號的開頭（乾淨批次 C；E 開頭的保留給 Track A 專用批次）")
    bt.add_argument("--first", type=int, default=1, help="第一份的編號（接續之前的批次）")
    bt.add_argument("--candidates", action="store_true", help="另把詞庫對辭典的全部候選對（candidates 子命令那一份）也出題")
    bt.add_argument("--skip-items", nargs="*", help="之前批次的 input.tsv：字與讀音清單都相同的題跳過")
    s2 = sub.add_parser("s2", help="S2：辭典門檻程式化重篩，在表尾 # S2 之後重產 S2 的列；S1 的資料列不動")
    s2.add_argument("--table", default=bo.REFILL)
    s2.add_argument("--batches", required=True, help="盲核存檔的資料夾（每批 out-sonnet.tsv、out-haiku.tsv）")
    s2.add_argument("--held", help="閘門擋下的：每行 字或詞<TAB>讀音<TAB>G<編號>（單字寫成 held 列；多字詞不產生）")
    s2.add_argument("--cap", help="上限：每行 字或詞<TAB>讀音<TAB>負小數（pushcap 的輸出）")
    s2.add_argument("--out", help="寫到這裡（不給就寫回 --table）")
    s2.add_argument("--check", action="store_true", help="只核對：重產的表和 --table 逐位元組相同才回 0")
    s2.add_argument("--report", help="逐對的規則與票寫成 TSV（字或詞、讀音、路或規則、政策）")
    pc = sub.add_parser("pushcap", help="由加表前後的傾印算 G5 擠位保護的分數上限（§2.15）")
    pc.add_argument("base")
    pc.add_argument("cand")
    pc.add_argument("out")
    k = sub.add_parser("check")
    k.add_argument("--table", default=bo.REFILL)
    k.add_argument("--batches", help="盲核批次存檔的資料夾（研究 repo 的 eval/lexicon/reading-refill-1/batches）；不給就只核對檔頭有雜湊")
    a = ap.parse_args()
    if a.cmd == "pushcap":
        protect = {l.split("\t")[0] for f in PROTECT_FILES for l in open(os.path.join(LEX, f), encoding="utf-8") if l.strip() and not l.startswith("#")}
        caps = pushcap(read_dump(a.base), read_dump(a.cand), protect)
        with open(a.out, "w", encoding="utf-8", newline="\n") as f:
            f.write("".join(f"{c}\t{r}\t{v}\n" for (c, r), v in sorted(caps.items())))
        print(f"pushcap: {len(caps)} pairs capped on {len({r for _, r in caps})} readings; written to {a.out}")
        return
    if a.cmd == "check":
        errs = check(a.table, a.batches)
        print("\n".join(errs) or f"{os.path.relpath(a.table, bo.ROOT)}: OK")
        sys.exit(1 if errs else 0)
    import readings
    single, words = lexicon()
    mc, mw = moe(readings.need(readings.MOEDICT, "SHANJIE_MOEDICT"))
    cc, cw = concised()
    base = __import__("ime").Lexicon(bo.BASE)
    rows = candidates(single, words, mc, mw, cc, cw, bo.base_syllables(base))
    if a.cmd == "batch":
        if a.prefix.startswith(TRACK_A_BATCH):
            sys.exit(f"--prefix {a.prefix}: batches starting with {TRACK_A_BATCH} are Track A only")
        pairs = collections.defaultdict(list)
        for line in open(a.table, encoding="utf-8"):
            p = line.rstrip("\n").split("\t")
            if not line.startswith("#") and len(p) == 7 and p[0] == "char" and p[3] in ("primary", "secondary", "held"):
                pairs[p[1]].append(p[2])
        if a.candidates:                      # 還沒進表的候選對（candidates 子命令的輸出）也一起出題：同一個字一題，讀音一次判完
            for x in rows:
                if x["reading"] not in pairs[x["char"]]:
                    pairs[x["char"]].append(x["reading"])
        done = set()
        for path in a.skip_items or ():       # 已經判過的題（之前批次的 input.tsv）：字和讀音清單都相同才跳過，多了讀音就重出一題
            done |= {tuple(l.rstrip("\n").split("\t")[1:3]) for l in open(path, encoding="utf-8") if not l.startswith("#")}
        items = [x for x in batch_items(sorted(pairs), single, words, mc, mw, cc, cw, pairs) if (x[0], " ".join(x[1])) not in done]
        os.makedirs(a.out)
        key = []
        for i in range(0, len(items), BATCH_ROWS):
            name = f"{a.prefix}{i // BATCH_ROWS + a.first:02d}"
            os.makedirs(os.path.join(a.out, name))
            with open(os.path.join(a.out, name, "input.tsv"), "w", encoding="utf-8", newline="\n") as f:
                f.write("# 題號\t字\t讀音（空白分隔，依位元組排序）\t含這個字的詞（｜分隔，只給詞）\n")
                for j, (c, rs, ex) in enumerate(items[i:i + BATCH_ROWS], 1):
                    f.write(f"{name}-{j:03d}\t{c}\t{' '.join(rs)}\t{'｜'.join(ex)}\n")
                    key.append(f"{name}-{j:03d}\t{c}\t{' '.join(pairs[c])}\n")
        with open(os.path.join(a.out, "key.tsv"), "w", encoding="utf-8", newline="\n") as f:
            f.write("".join(key))
        print(f"batch: {len(items)} characters ({sum(len(v) for v in pairs.values())} table pairs) in {len(range(0, len(items), BATCH_ROWS))} batches; written to {a.out}")
        return
    if a.cmd == "s2":
        raw = open(a.table, "rb").read()
        text = raw.decode("utf-8")
        heads = header_batches(text)
        archived = sorted(b for b in os.listdir(a.batches) if os.path.isdir(os.path.join(a.batches, b)))   # 批次是子資料夾；根目錄的檔（batch 寫的 key.tsv）不算
        bad = [b for b in archived if b not in heads or batch_sha(os.path.join(a.batches, b)) != heads[b]] + [b for b in heads if b not in archived]
        if bad:                                     # 票從存檔讀，表頭的批次雜湊照抄：存檔裡的批次與表頭的 # batch 列要一一對上、雜湊相同，不寫出抄來的雜湊
            sys.exit(f"s2: the batch archive and the table header differ for {' '.join(sorted(set(bad)))}")
        real = os.path.realpath
        inputs_ro = {real(p) for p in (a.held, a.cap) if p}                # 只讀的輸入：held、cap、盲核存檔裡的每個檔
        inputs_ro |= {real(os.path.join(d, n)) for d, _, ns in os.walk(a.batches) for n in ns}
        if a.out and real(a.out) in inputs_ro:      # --out 等於 --table 是預設的寫回，照常
            sys.exit("s2: --out must not be one of the files s2 reads (--held, --cap or the batch archive)")
        if a.report and real(a.report) in inputs_ro | {real(a.table), real(a.out or a.table)}:
            sys.exit("s2: --report must not be the table or any file s2 reads or writes")
        s1lines = text.split("\n")
        s1lines = s1lines[:s1lines.index(S2_MARK)] if S2_MARK in s1lines else s1lines
        s1rows = {(p[1], p[2]): p[5] for p in (l.split("\t") for l in s1lines if not l.startswith("#")) if len(p) == 7 and p[0] == "char"}
        held = read_pairs_file(a.held, "held") if a.held else {}
        caps = read_pairs_file(a.cap, "cap") if a.cap else {}
        marks, twlock = moe_marks(readings.MOEDICT), tw_multi()
        hchar = {k: v for k, v in held.items() if len(k[0]) == 1}
        srows = s2_single(rows, set(s1rows), read_votes(a.batches), marks, twlock, mw, cc, cw, single, hchar)
        prim = {c: (r, next((t.split(":", 1)[1] for t in ev.split() if t.startswith("盲核:")), "")) for c, r, pol, ev, _ in srows if pol == "primary"}
        skip = bo.other_layers() - bo.names_words()
        wrows, why = s2_words(words, mw, cw, mc, cc, marks, prim, tw_multi(), s1rows, bo.base_syllables(base), skip,
                              drop={k for k in held if len(k[0]) > 1})
        vbad = word_class_changes(words, single, [(w, r) for w, r, _, _ in wrows])
        if vbad:                                    # 孿生列全在白名單上：名單上的列沒產生就中止，不靜靜拿掉
            sys.exit(f"G6: the twins {' '.join(sorted(vbad))} would change a variant class; stop and report, or hold them with --held")
        sha = lambda f: hashlib.sha256(open(f, "rb").read()).hexdigest()
        empty = hashlib.sha256(b"").hexdigest()
        inputs = [("moedict-revised-json", sha(readings.MOEDICT)), ("concised-zip", sha(bo.CONCISED)), ("mcbpmf-data.txt", sha(bo.BASE)),
                  ("overlay-add.tsv-without-refill", sha_without_refill(os.path.join(LEX, "overlay-add.tsv"))),
                  ("sandhi-add.tsv", sha(os.path.join(LEX, "sandhi-add.tsv"))),
                  ("names-add.tsv-without-refill", sha_without_refill(os.path.join(LEX, "names-add.tsv"))),
                  ("tw-conv.tsv", sha(os.path.join(LEX, "tw-conv.tsv"))), ("generator", sha(os.path.abspath(__file__))),
                  ("held", sha(a.held) if a.held else empty), ("cap", sha(a.cap) if a.cap else empty)]
        new = s2_table(text, srows, wrows, caps, inputs)
        unknown = set(caps) - {(c, r) for c, r, pol, _, _ in srows if pol in ("primary", "secondary")} - {(w, " ".join(r)) for w, r, _, _ in wrows}
        if unknown:
            sys.exit(f"--cap names rows S2 does not write: {sorted(unknown)[:5]}")
        if a.report:
            with open(a.report, "w", encoding="utf-8", newline="\n") as f:
                f.write("".join(f"{c}\t{r}\t{rule}\t{pol}\n" for c, r, pol, _, rule in srows) + "".join(f"{w}\t{' '.join(r)}\t{p}\ttwin\n" for w, r, _, p in wrows))
        pol = collections.Counter(x[2] for x in srows)
        rule = collections.Counter(x[4] for x in srows)
        paths = collections.Counter(x[3] for x in wrows)
        print(f"S2: {len(srows)} pairs: " + ", ".join(f"{k} {pol[k]}" for k in sorted(pol)) + "; rules " + ", ".join(f"{k} {rule[k]}" for k in sorted(rule))
              + f"; twins " + ", ".join(f"{k} {paths[k]}" for k in sorted(paths)) + f"; skipped {dict(why)}")
        if a.check:
            same = new.encode("utf-8") == raw
            print("s2 --check: " + ("the table matches" if same else "the table differs from what s2 makes"))
            leak = leaked_held(held, LEX)
            if leak:
                print("s2 --check: held rows found in the built files: " + "; ".join(leak))
            sys.exit(0 if same and not leak else 1)
        with open(a.out or a.table, "w", encoding="utf-8", newline="\n") as f:
            f.write(new)
        return
    if a.cmd == "s1":
        pool = epool(single, words, mc, cc)
        keep = select_s1(rows, pool)
        held = {}
        if a.held:
            for n, line in enumerate(open(a.held, encoding="utf-8"), 1):
                p = line.rstrip("\n").split("\t")
                if line.strip() and not line.startswith("#"):
                    if len(p) != 3 or not re.fullmatch(r"G\d+", p[2]):
                        sys.exit(f"{a.held}:{n}: a --held row is 字<TAB>讀音<TAB>G<編號>")
                    held[(p[0], p[1])] = p[2]
        gate6 = [x for x in rows if x["tier"] in S1_TIERS and "A" not in x["class"] and x["char"] not in pool and "VARIANT_CLASS" in x["flags"]
                 and not {"NEW_SYL", "HAS_SINGLE_FLIP", "TOP_SINGLE"} & set(x["flags"])]
        for x in gate6:
            held.setdefault((x["char"], x["reading"]), "G6")
        unknown = set(held) - {(x["char"], x["reading"]) for x in keep + gate6}
        if unknown:
            sys.exit(f"--held names pairs that are not S1 candidates: {sorted(unknown)[:5]}")
        by = {(x["char"], x["reading"]): x for x in keep + gate6}
        caps = {}
        if a.cap:
            for n, line in enumerate(open(a.cap, encoding="utf-8"), 1):
                p = line.rstrip("\n").split("\t")
                if line.strip() and not line.startswith("#"):
                    if len(p) != 3 or not bo.REFILL_CAP.match(p[2]) or not math.isfinite(float(p[2])):
                        sys.exit(f"{a.cap}:{n}: a --cap row is 字<TAB>讀音<TAB>負小數")
                    caps[(p[0], p[1])] = p[2]
        if set(caps) - set(by) or set(caps) & set(held):
            sys.exit(f"--cap names pairs that are not taken S1 pairs: {sorted((set(caps) - set(by)) | (set(caps) & set(held)))[:5]}")
        sha = lambda f: hashlib.sha256(open(f, "rb").read()).hexdigest()
        head = ["# 補讀音表（docs/spec/lexicon-and-packs.md §2.15），CC0。欄位：種類、字或詞、讀音（音節以空白分隔）、政策、乾淨、依據、分數上限（G5 擠位保護，空白＝沒有）。由 tools/reading_refill_audit.py 產生與核對。",
                f"# input moedict-revised-json {sha(readings.MOEDICT)}", f"# input concised-zip {sha(bo.CONCISED)}",
                f"# input mcbpmf-data.txt {sha(bo.BASE)}", f"# input generator tools/reading_refill_audit.py {sha(os.path.abspath(__file__))}"]
        with open(a.out, "w", encoding="utf-8", newline="\n") as f:
            f.write("\n".join(head) + "\n" + "".join(table_rows([x for x in keep if (x["char"], x["reading"]) not in held], caps=caps)))
            f.write("".join(f"char\t{c}\t{r}\theld\t{by[(c, r)]['clean']}\t{by[(c, r)]['evidence']} 閘門:{g}\t\n" for (c, r), g in sorted(held.items())))
        taken = [x for x in keep if (x["char"], x["reading"]) not in held]
        print(f"S1: {len(taken)} pairs of {len({x['char'] for x in taken})} characters taken, {len(held)} held by decoding gates (pool {len(pool)} characters left to S2); written to {a.out}")
        return
    write_candidates(rows, a.out)
    t = collections.Counter(x["tier"] for x in rows)
    print(f"{len(rows)} pairs of {len({x['char'] for x in rows})} characters; " + ", ".join(f"{k} {t[k]}" for k in sorted(t)) + f"; written to {a.out}")


if __name__ == "__main__":
    main()
