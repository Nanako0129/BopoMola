"""說明一個詞「選過，下次卻沒有排上來」的原因，產生可以貼進回報的摘要。不改任何檔、不連網。
只讀 learning.tsv，以及已安裝的 App 的 Info.plist（取版本號）。

用法：
  python3 tools/explain_pick.py 日誌                    查這個詞的選字記憶
  python3 tools/explain_pick.py 日誌 --before 我昨天      連同出問題時前面的字一起判斷
  python3 tools/explain_pick.py 日誌 --learning PATH     指定 learning.tsv 的位置（預設找 macOS 版）

隱私：一次只查使用者指定的一個詞；輸出不含其他詞，也不含前文是哪些字（只說前文種類）。
`--before` 只用來比對，不會出現在輸出裡。錯誤訊息不含路徑與檔案內容。
規則照 docs/spec/learning.md §5、§6 推算，不執行解碼，所以不等於重現候選排序。"""
import argparse
import collections
import datetime
import math
import os
import pathlib
import platform
import plistlib
import re
import stat
import sys

HEADER = "#shanjie-learning v1"        # core/src/learn_store.rs HEADER
MAX_BYTES = 16 * 1024 * 1024           # core/src/learn_store.rs MAX_BYTES
HALF_LIFE_DAYS = 14.0                  # core/src/learn.rs HALF_LIFE_DAYS
ACTIVE = 0.5                           # core/src/learn.rs ACTIVE
MAX_CONTEXT = 2                        # core/src/learn.rs MAX_CONTEXT
MAX_WORD = 8
EPOCH = datetime.date(1970, 1, 1)
BUNDLE_ID = "com.nyanako.inputmethod.shanjie"

GLOBAL, NEW_WORD, START, AFTER_HAN = "全域", "新詞", "句首", "接在漢字後面"
VERDICTS = {
    "NOT_RECORDED": "學習檔裡沒有這個詞的紀錄",
    "EXPIRED": "有紀錄，但目前沒有一筆會加分",
    "APPLIES": "有紀錄，而且在這個前文下會加分",
    "OTHER_WORD": "有紀錄，但這個前文下由同音的其他詞優先",
    "CONTEXT_MISMATCH": "有紀錄，但只在選過的前文下加分，這個前文不適用",
    "DEPENDS_ON_NEXT": "句首的紀錄有效，但只有後面接的音節也相同時才加分",
    "CONTEXT_ONLY": "有紀錄，但只在選過的前文下加分",
}

# 會印出來的欄位只有讀音不是使用者自己指定的，所以只認注音；別的內容（英數、符號）整筆丟掉，不遮罩。
READING = re.compile(r"[ㄅ-ㄩ]+[ˊˇˋ˙]?(-[ㄅ-ㄩ]+[ˊˇˋ˙]?)*")

Record = collections.namedtuple("Record", "context reading word weight day")


class Refused(Exception):
    """可以直接顯示的錯誤；訊息不含路徑與內容。"""


def is_han(c):
    """core/src/learn.rs `is_han` 的同一張表。"""
    o = ord(c)
    return (0x3400 <= o <= 0x4DBF or 0x4E00 <= o <= 0x9FFF or 0xF900 <= o <= 0xFAFF or 0x20000 <= o <= 0x2A6DF
            or 0x2A700 <= o <= 0x2EBEF or 0x30000 <= o <= 0x3134F or 0x2F800 <= o <= 0x2FA1F or o == 0x3007)


def context_key(before):
    """尾端連續的漢字，最多 MAX_CONTEXT 個；沒有就是空字串（句首）。"""
    tail = ""
    for c in reversed(before):
        if len(tail) == MAX_CONTEXT or not is_han(c):
            break
        tail = c + tail
    return tail


def default_path():
    tail = pathlib.Path("Library/Application Support/shanjie/learning.tsv")
    sandboxed = pathlib.Path.home() / "Library/Containers" / BUNDLE_ID / "Data" / tail
    return sandboxed if sandboxed.exists() else pathlib.Path.home() / tail


def installed_version():
    for base in (pathlib.Path.home() / "Library/Input Methods", pathlib.Path("/Library/Input Methods")):
        try:
            with open(base / "善解輸入法.app/Contents/Info.plist", "rb") as f:
                return str(plistlib.load(f)["CFBundleShortVersionString"])
        except (OSError, ValueError, KeyError, plistlib.InvalidFileException):
            continue
    return None


def read(path):
    path = pathlib.Path(path).expanduser()
    if path.name != "learning.tsv":
        raise Refused("只讀檔名是 learning.tsv 的學習檔")
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
    except FileNotFoundError:
        raise Refused("找不到學習檔；不是 macOS 版請用 --learning 指定") from None
    except OSError:
        raise Refused("學習檔打不開") from None
    with os.fdopen(fd, "rb") as f:
        st = os.fstat(f.fileno())
        if not stat.S_ISREG(st.st_mode) or st.st_size > MAX_BYTES:
            raise Refused("學習檔不是一般檔案，或超過大小上限")
        text = f.read(MAX_BYTES).decode("utf-8", errors="replace")
    if text.split("\n", 1)[0] != HEADER:
        raise Refused("學習檔的檔頭不符，可能是這支工具不認得的版本")
    return text


def legal(context, reading, word):
    """前文鍵的種類（docs/spec/learning.md §5.2）；單獨的 `^` 與長度不對的新詞載入時會被丟掉。"""
    if not READING.fullmatch(reading):
        return False
    if context == "#":
        return 2 <= len(word) <= 4 and all(map(is_han, word)) and len(reading.split("-")) == len(word)
    if context == "" or context.startswith("^en:"):
        return True
    if context.startswith("^"):
        return context.startswith("^>") and len(context) > 2
    return context_key(context) == context


def parse(text):
    """同一組（前文鍵、讀音、詞）以最後一行為準；壞行略過（docs/spec/learning.md §10.2）。
    檔尾沒有換行的那一行可能被截斷，不蓋掉前面同一筆完整的行（§10.5）。"""
    latest = {}
    *lines, tail = text.split("\n")[1:] or [""]
    for i, line in enumerate(lines + [tail]):
        f = line.split("\t")
        if len(f) != 5 or not legal(f[0], f[1], f[2]) or (i == len(lines) and tuple(f[:3]) in latest):
            continue
        try:
            weight, day = float(f[3]), int(f[4])
            EPOCH + datetime.timedelta(days=day)
        except (ValueError, OverflowError):
            continue
        if math.isfinite(weight) and weight >= 0 and f[1] and f[2]:
            latest[tuple(f[:3])] = Record(f[0], f[1], f[2], weight, day)
    return list(latest.values())


def decayed(r, today):
    return r.weight * 0.5 ** (max(0, today - r.day) / HALF_LIFE_DAYS)


def kind(context):
    if context == "":
        return GLOBAL
    if context == "#":
        return NEW_WORD
    return START if context.startswith("^") else AFTER_HAN


def judge(own, records, before, today):
    """`own` 是這個詞在同一個讀音下的紀錄。docs/spec/learning.md §6.1：先完全相同，再比最後一個字；第一個有可用紀錄的層決定結果。全域層加分是 0（§6.2）。"""
    if not own:
        return "NOT_RECORDED"
    active = [r for r in own if decayed(r, today) >= ACTIVE and kind(r.context) != GLOBAL]
    if not active:
        return "EXPIRED"
    if any(kind(r.context) == NEW_WORD for r in active):
        return "APPLIES"
    if before is None:
        return "CONTEXT_ONLY"
    key = context_key(before)
    if not key:
        return "DEPENDS_ON_NEXT" if any(kind(r.context) == START for r in active) else "CONTEXT_MISMATCH"
    same_sound = [r for r in records
                  if r.reading == own[0].reading and kind(r.context) == AFTER_HAN and decayed(r, today) >= ACTIVE]
    for level in (lambda c: c == key, lambda c: c[-1] == key[-1]):
        hits = [r for r in same_sound if level(r.context)]
        if hits:
            mine = [decayed(r, today) for r in hits if r.word == own[0].word]
            return "APPLIES" if mine and max(mine) >= max(decayed(r, today) for r in hits) else "OTHER_WORD"
    return "CONTEXT_MISMATCH"


def explain(word, text, before=None, today=None):
    """回傳 ({讀音: 判斷代碼}, Markdown 摘要)；核心一次只查一個讀音，所以多音詞各自判斷。沒有紀錄時讀音是空字串。"""
    if not 2 <= len(word) <= MAX_WORD or not all(map(is_han, word)):
        raise Refused("請指定一個 2 到 8 個漢字的詞")
    today = ((today or datetime.date.today()) - EPOCH).days
    records = parse(text)
    own = sorted((r for r in records if r.word == word and not r.context.startswith("^en:")),
                 key=lambda r: (-r.day, kind(r.context), r.reading))
    readings = list(dict.fromkeys(r.reading for r in own)) or [""]
    verdicts = {rd: judge([r for r in own if r.reading == rd], records, before, today) for rd in readings}
    mac = platform.mac_ver()[0]
    out = [f"### 選字記憶：{word}", "",
           f"- 環境：{'macOS ' + mac if mac else platform.system()}，善解 {installed_version() or '版本請自行填寫'}"]
    out += [f"- 判斷{f'（{rd}）' if len(verdicts) > 1 else ''}：{VERDICTS[v]}" for rd, v in verdicts.items()]
    if before is not None:
        out.append(f"- 出問題時的位置：{AFTER_HAN if context_key(before) else START}")
    if own:
        contexts = {r.context for r in own if kind(r.context) in (START, AFTER_HAN)}
        out += [f"- 選過的前文：{len(contexts)} 種（內容不列出）", "",
                "| 位置 | 讀音 | 最後更新 | 目前權重 | 會不會加分 |", "|---|---|---|---|---|"]
        for r in own:
            w = decayed(r, today)
            effect = "不會（全域層是 0）" if kind(r.context) == GLOBAL else "會" if w >= ACTIVE else f"不會（低於 {ACTIVE}）"
            out.append(f"| {kind(r.context)} | {r.reading} | {EPOCH + datetime.timedelta(days=r.day)} | {w:.2f} | {effect} |")
    out += ["", "由 tools/explain_pick.py 依 learning.tsv 與 docs/spec/learning.md 推算，沒有重現候選排序。"]
    return verdicts, "\n".join(out)


def main(argv=None):
    ap = argparse.ArgumentParser(description="說明一個詞選過卻沒有排上來的原因")
    ap.add_argument("word", help="想要的詞（2 到 8 個漢字）")
    ap.add_argument("--before", help="出問題時前面的字；只用來比對，不會輸出")
    ap.add_argument("--learning", help="learning.tsv 的位置")
    a = ap.parse_args(argv)
    try:
        print(explain(a.word, read(a.learning or default_path()), a.before)[1])
    except Refused as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
