"""動畫迷因台詞詞包（acgmeme，位元 256）純離線建置工具（規格 docs/spec/lexicon-and-packs.md §13、§4.1）：
由人工獨立核對的清單 data/packs/acgmeme-manual.tsv，產生 data/packs/acgmeme-add.tsv 與 data/packs/acgmeme.json，
報告寫進 build/acgmeme-pack/report.txt（本詞包不產生 -boost.tsv 或 -protect.tsv）。

安全與合規不變量：
1. 嚴格純離線：不匯入任何網路模組，不讀取 repo 以外之快取目錄（只讀 data/packs/acgmeme-manual.tsv、
   data/lexicon/、全部 8 個既有出貨詞包 data/packs/*-add.tsv、data/lm/ 及 SHANJIE_MOEDICT / SHANJIE_HETERO）。
2. 全詞庫＋全 8 詞包去重：排除已出現在 data/lexicon/（bopomola-data.txt、overlay-add.tsv、sandhi-add.tsv、
   names-add.tsv）與全部 8 個既有出貨詞包（acg、quotes、it、meme、beauty、medical、legal、astro）的詞條，
   保證跨詞包無共用 (reading, word)（core/tests/pack_dup.rs）。
3. 輸入與輸出字元衛生：嚴格拒收任何 C0/C1 控制字元（含 NUL、CR、TAB 內嵌）、DEL（0x7F）、行／段分隔符
   （U+2028、U+2029）與 Unicode 雙向控制字元（U+202A–U+202E、U+2066–U+2069），對齊 windows/proto 的 cand_ok/text_ok。
4. 既有詞優先（(c) 規則）：開詞包後若任何既有詞的第一名被擠下，既有詞勝，該分句不收。
5. 確定性：同一份輸入連續跑兩次，acgmeme-add.tsv 與 acgmeme.json 輸出逐位元組相同。

用法：python3 tools/build_acgmeme_pack.py [--list FILE] [--packs-dir DIR] [--out DIR] [--report DIR]
"""
import argparse
import collections
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import build_acg_pack as bap  # noqa: E402
import build_quote_pack as bqp  # noqa: E402

bo = bap.bo
PACKS = bap.PACKS
LIST = os.path.join(PACKS, "acgmeme-manual.tsv")
TAG = "acgmeme"
PACK_FILE = "acgmeme-add.tsv"
MANIFEST_FILE = "acgmeme.json"
MIN_LEN, MAX_LEN = bqp.MIN_LEN, bqp.MAX_LEN
UNCHECKED = bqp.UNCHECKED
LEXICON_RULE_ROUNDS = bqp.LEXICON_RULE_ROUNDS
SHIPPED_LM_FILES = bqp.SHIPPED_LM_FILES
# 既有全部 8 個出貨詞包：建置去重必全數檢查，確保 PACK-DUP 0 重疊。
OTHER_PACK_FILES = (
    "acg-add.tsv",
    "quotes-add.tsv",
    "it-add.tsv",
    "meme-add.tsv",
    "beauty-add.tsv",
    "medical-add.tsv",
    "legal-add.tsv",
    "astro-add.tsv",
)
# 出貨預設開啟的 4 個詞包：解碼對照「不開」「開」皆帶這 4 包。
DECODE_PACKS = ("acg-add.tsv", "it-add.tsv", "meme-add.tsv", "beauty-add.tsv")
REBUILD = "python3 tools/build_acgmeme_pack.py"


def has_forbidden_char(text):
    """對齊 windows/proto/src/lib.rs cand_ok/text_ok：拒絕 C0/DEL/C1 控制字元、行段分隔符與雙向覆寫字元。"""
    for ch in text:
        cp = ord(ch)
        if cp <= 0x1F or (0x7F <= cp <= 0x9F) or cp in (0x2028, 0x2029):
            return ch
        if (0x202A <= cp <= 0x202E) or (0x2066 <= cp <= 0x2069):
            return ch
    return None


def check_clean_text(text, context):
    bad = has_forbidden_char(text)
    if bad is not None:
        raise SystemExit(f"{context}: forbidden control or bidi character U+{ord(bad):04X}")


def read_list(path):
    """讀取手動核對清單並逐欄驗證無控制／雙向字元與欄位結構。"""
    out = []
    with open(path, encoding="utf-8-sig", newline="") as f:
        raw = f.read()
    if "\r" in raw:
        raise SystemExit(f"{path}: CR (U+000D) is not allowed; use LF line endings")
    lines = raw.split("\n")
    for n, line in enumerate(lines, 1):
        check_clean_text(line.replace("\t", " "), f"{path}:{n}")
        if line.startswith("#") or not line.strip():
            continue
        fields = line.split("\t")
        if len(fields) < 5 or not fields[0].strip():
            raise SystemExit(f"{path}:{n}: bad row (need quote, work, year, source, contributor)")
        if len(fields) > 6:
            raise SystemExit(f"{path}:{n}: too many tab columns ({len(fields)} > 6)")
        flds = [x.strip() for x in fields] + [""] * (6 - len(fields))
        clauses = bqp.split_clauses(flds[0])
        reads = [r.strip() for r in flds[5].split("｜")] if flds[5] else []
        if len(reads) > len(clauses):
            raise SystemExit(f"{path}:{n}: {len(reads)} readings for {len(clauses)} clauses")
        for c, r in zip(clauses, reads):
            if r and bqp.HAN.match(c) and MIN_LEN <= len(c) <= MAX_LEN and len(r.split()) != len(c):
                raise SystemExit(f"{path}:{n}: reading of {c!r} has {len(r.split())} syllables")
        out.append((n, flds[0], flds[1], flds[2], flds[3], flds[4], [r.split() if r else None for r in reads] + [None] * (len(clauses) - len(reads))))
    return out


def cli_decode(packs_dir, lm=bap.LM):
    """評測 CLI 解碼器：packs=None 帶預設 4 詞包（acg,it,meme,beauty），給 packs 目錄時再加 acgmeme。"""
    def decode(pairs, profile, packs=None):
        with tempfile.TemporaryDirectory() as d:
            pdir, names = packs_dir, ",".join(f[:-len("-add.tsv")] for f in DECODE_PACKS)
            if packs:
                pdir, names = os.path.join(d, "packs"), names + "," + TAG
                os.mkdir(pdir)
                shutil.copy(os.path.join(packs, PACK_FILE), pdir)
                for fn in DECODE_PACKS:
                    os.symlink(os.path.abspath(os.path.join(packs_dir, fn)), os.path.join(pdir, fn))
            rows, dump = os.path.join(d, "rows.txt"), os.path.join(d, "dump.txt")
            with open(rows, "w", encoding="utf-8") as f:
                f.writelines(f"|{w}|{' '.join(syls)}\n" for w, syls in pairs)
            subprocess.run(
                [bap.eval_bin(), "--lm", lm, "--profile", profile, "--rows", rows, "--dump", dump, "--packs", names, "--packs-dir", pdir],
                check=True,
                stdout=subprocess.DEVNULL,
            )
            first = {}
            with open(dump, encoding="utf-8") as f:
                for l in f:
                    r, k, s, _ = l.rstrip("\n").split("\t")
                    if k == "1":
                        first[int(r)] = s
            assert len(first) == len(pairs), "the evaluation CLI skipped rows"
            return [first[i + 1] for i in range(len(pairs))]
    return decode


def first_places(words, reading, rows, decode):
    """{(分句, 讀音): {設定: (不開, 開)}}：比較出貨預設 4 包與加開 acgmeme 的聊天／書面第一名。"""
    pairs = bqp.read_pairs(words, reading)
    out = {(w, " ".join(s)): {} for w, s in pairs}
    if not pairs:
        return out
    with tempfile.TemporaryDirectory() as d:
        with open(os.path.join(d, PACK_FILE), "w", encoding="utf-8") as f:
            f.writelines(rows)
        for prof in ("chat", "formal"):
            for (w, s), off, on in zip(pairs, decode(pairs, prof), decode(pairs, prof, d)):
                out[(w, " ".join(s))][prof] = (off, on)
    return out


def validate_emitted_rows(rows):
    """發射前再次確認每列皆為 4 欄乾淨 TSV，無控制／雙向字元且不含空詞。"""
    for idx, row in enumerate(rows, 1):
        if not row.endswith("\n") or "\r" in row:
            raise SystemExit(f"{PACK_FILE}:{idx}: bad line ending")
        parts = row[:-1].split("\t")
        if len(parts) != 4 or not parts[0] or not parts[1]:
            raise SystemExit(f"{PACK_FILE}:{idx}: expected 4 non-empty TSV columns")
        for col_i, part in enumerate(parts, 1):
            check_clean_text(part, f"{PACK_FILE}:{idx}:col{col_i}")
        if not bqp.HAN.match(parts[1]):
            raise SystemExit(f"{PACK_FILE}:{idx}: non-Han word {parts[1]!r}")


def build(list_path=LIST, packs_dir=PACKS, decode=None, readings=bap.make_readings, have=None, other_pack_words=None, model_shas=None):
    """純離線建置 acgmeme 詞包，回傳 (files, manifest, report)。"""
    decode = decode or cli_decode(packs_dir)
    have = bap.lexicon_words() if have is None else have
    if other_pack_words is None:
        other_pack_words = {}
        for fn in OTHER_PACK_FILES:
            p = os.path.join(packs_dir, fn)
            if not os.path.isfile(p):
                raise SystemExit(f"missing shipped pack file required for 8-pack deduplication: {p}")
            other_pack_words[fn] = bqp.file_words(p)
    existing = frozenset(have).union(*other_pack_words.values())

    quotes = read_list(list_path)
    checked = [q for q in quotes if q[4] not in UNCHECKED]
    src, override = collections.defaultdict(set), {}
    skipped = {"too long": [], "too short": [], "not Han": [], "in lexicon or shipped packs": []}
    for n, text, work, _, _, _, reads in checked:
        for c, r in zip(bqp.split_clauses(text), reads):
            if not bqp.HAN.match(c):
                skipped["not Han"].append((n, c))
            elif len(c) < MIN_LEN:
                skipped["too short"].append((n, c))
            elif len(c) > MAX_LEN:
                skipped["too long"].append((n, c))
            elif c in existing:
                skipped["in lexicon or shipped packs"].append((n, c))
            else:
                src[c].add(f"{work}@{n}")
                if r and override.setdefault(c, r) != r:
                    raise SystemExit(f"{list_path}:{n}: reading of {c!r} differs from an earlier line's ({' '.join(override[c])})")

    cand = sorted(src)
    rd = readings([c for c in cand if c not in override])
    unread = [c for c in cand if c not in override and c not in rd]
    words = [c for c in cand if c in override or c in rd]
    reading = {c: override.get(c) or rd[c][0] for c in words}
    sc = bap.scores(bap.base_lexicon())

    dropped = []
    for _ in range(LEXICON_RULE_ROUNDS):
        order = sorted(words, key=lambda w: (-len(src[w]), w))
        rows = bap.pack_rows(order, reading, sc, tag=TAG)
        found = bap.detect_collisions(words, reading, rows, frozenset(), decode, existing=existing, pack_file=PACK_FILE) if words else {}
        hit = sorted({(r, e[0], e[3], e[2]) for r, v in found.items() for e in v if e[1] == "c"})
        if not hit:
            break
        dropped += hit
        gone = {w for _, w, _, _ in hit}
        words = [w for w in words if w not in gone]
    else:
        raise SystemExit(f"type (c) collisions not settled after {LEXICON_RULE_ROUNDS} rounds")

    validate_emitted_rows(rows)
    check = [c for c in words if c not in override and rd[c][1]]
    same = sorted((r, e[0], e[4]) for r, v in found.items() for e in v if e[1] == "a")
    firsts = first_places(words, reading, rows, decode)
    base_first = {prof: sum(1 for (w, _), v in firsts.items() if v[prof][0] == w) for prof in ("chat", "formal")}
    missed = sorted((w, r, prof, off, on) for (w, r), v in firsts.items() for prof, (off, on) in v.items() if on != w)

    text = "".join(rows)
    add_bytes = text.encode("utf-8")
    add_sha = hashlib.sha256(add_bytes).hexdigest()
    other_packs_sha = {}
    for fn in OTHER_PACK_FILES:
        p = os.path.join(packs_dir, fn)
        if os.path.isfile(p):
            other_packs_sha[fn] = bqp.sha256_file(p)
    manifest = {
        "version": add_sha[:8],
        "add_sha256": add_sha,
        "files": {
            PACK_FILE: {
                "bytes": len(add_bytes),
                "lines": len(rows),
                "sha256": add_sha,
            },
        },
        "quotes_listed": len(quotes),
        "quotes_checked": len(checked),
        "quotes_unchecked": len(quotes) - len(checked),
        "clauses": len(words),
        "rows": len(rows),
        "skipped": {k: len(v) for k, v in skipped.items()},
        "unreadable": len(unread),
        "dropped_by_lexicon_rule": len({w for _, w, _, _ in dropped}),
        "not_first_with_pack": len({w for w, *_ in missed}),
        "first_without_acgmeme_pack": base_first,
        "list_sha256": bqp.sha256_file(list_path),
        "decode_models_sha256": bqp.shipped_lm_sha() if model_shas is None else model_shas,
        "decode_packs_sha256": {f: other_packs_sha[f] for f in DECODE_PACKS if f in other_packs_sha},
        "dedup_packs_sha256": other_packs_sha,
    }
    manifest_text = json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"
    check_clean_text(manifest_text.replace("\n", " "), MANIFEST_FILE)
    files = {PACK_FILE: text}
    return files, manifest, report_text(manifest, quotes, checked, skipped, unread, check, dropped, same, missed, len(firsts))


def report_text(manifest, quotes, checked, skipped, unread, check, dropped, same, missed, npairs):
    out = [
        f"# 動畫迷因台詞詞包建置報告（規格 docs/spec/lexicon-and-packs.md §13）；清單 {manifest['list_sha256'][:8]}，詞包 {manifest['version']}\n",
        f"quotes listed {manifest['quotes_listed']}, checked {manifest['quotes_checked']}, unchecked (not collected) {manifest['quotes_unchecked']}\n",
        f"clauses in the pack {manifest['clauses']}, rows {manifest['rows']}\n",
    ]
    out.append("## 核對來源空白的台詞（不收）：行號、原文、出處\n")
    out += [f"{q[0]}\t{q[1]}\t{q[2]}\n" for q in quotes if q[4] in UNCHECKED]
    out.append("## 不收的分句：原因、行號、分句\n")
    out += [f"{why}\t{n}\t{c}\n" for why, v in skipped.items() for n, c in v]
    out.append("## 讀音拼不出的分句（不收）\n")
    out += [f"{c}\n" for c in unread]
    out.append("## 讀音工具標 CHECK 的分句（已收，待人工檢視）\n")
    out += [f"{c}\n" for c in check]
    out.append("## 依規則丟掉的分句（開詞包後把既有詞擠下第一名，既有詞勝）：讀音、分句、既有詞、設定\n")
    out += [f"{r}\t{w}\t{o}\t{prof}\n" for r, w, o, prof in sorted(dropped)]
    out.append("## 詞包內分句之間的同音（開詞包後第一名是另一句，只報告）：讀音、分句、第一名\n")
    out += [f"{r}\t{w}\t{n}\n" for r, w, n in same]
    out.append(f"## 開詞包後第一名不是分句自己的（{manifest['not_first_with_pack']} 句；含變調讀音共 {npairs} 組讀音）：分句、讀音、設定、不開第一名、開了第一名\n")
    out += [f"{w}\t{r}\t{prof}\t{off}\t{on}\n" for w, r, prof, off, on in missed]
    out.append(f"## 不開詞包就已經是第一名的讀音組數（共 {npairs} 組）：聊天 {manifest['first_without_acgmeme_pack']['chat']}，書面 {manifest['first_without_acgmeme_pack']['formal']}\n")
    return "".join(out)


def write_atomic(path, content):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8", newline="\n") as f:
        f.write(content)
    os.replace(tmp, path)


def main():
    ap = argparse.ArgumentParser(description="Build the offline acgmeme word pack (bit 256).")
    ap.add_argument("--list", default=LIST)
    ap.add_argument("--packs-dir", default=PACKS)
    ap.add_argument("--out", default=PACKS)
    ap.add_argument("--report", default=os.path.join(ROOT, "build", "acgmeme-pack"))
    a = ap.parse_args()
    bqp.check_shipped_lm()
    files, manifest, report = build(a.list, a.packs_dir)
    os.makedirs(a.out, exist_ok=True)
    os.makedirs(a.report, exist_ok=True)
    for name, body in files.items():
        write_atomic(os.path.join(a.out, name), body)
    write_atomic(os.path.join(a.out, MANIFEST_FILE), json.dumps(manifest, ensure_ascii=False, indent=2) + "\n")
    write_atomic(os.path.join(a.report, "report.txt"), report)
    print(f"acgmeme pack {manifest['version']}: {manifest['clauses']} clauses, {manifest['rows']} rows, dropped {manifest['dropped_by_lexicon_rule']}")


if __name__ == "__main__":
    main()
