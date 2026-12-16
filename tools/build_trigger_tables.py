"""離線觸發詞輔助候選表建置與驗證工具（Issue #425 表情／顏文字、Issue #316 標點名稱）：
由本地釘選之 Unicode CLDR common/annotations/zh_Hant.xml（Unicode-3.0）與原創台灣口語覆寫表
data/lexicon/trigger-emoji-tw.tsv（CC0），合併產出 data/lexicon/trigger-emoji.tsv，同時對三份
出貨表（trigger-emoji.tsv、trigger-punct.tsv、trigger-kaomoji.tsv）執行完整字元與結構驗證，
並輸出確定性清單 data/lexicon/trigger-manifest.json。

安全不變量（SEC-3、SEC-6）：
1. 嚴格純離線：不匯入任何網路模組，不發起任何連線，僅讀取本機檔案。
2. 輸入大小與雜湊釘選：讀取 CLDR 原始位元組硬上限 8 MiB，解析 XML 前先校驗釘選 SHA-256
   （單元測試可顯式傳入 --allow-unpinned-cldr-for-test 覆寫）。
3. Expat 硬式 XML 防護：僅允許單次 <!DOCTYPE ldml ...> 且 has_internal_subset == 0、
   publicId is None；EntityDecl / UnparsedEntityDecl / NotationDecl / ExternalEntityRef
   一律無條件拋出例外，封殺 XXE、內部實體與 Billion Laughs。
4. 字元與檔案衛生：對資料列與 # 註解列皆拒絕 C0/DEL/C1（含 NUL/CR/LF/TAB 內嵌）、
   BiDi 與不可見欺騙字元（U+061C、U+200B..U+200C、U+200E..U+200F、U+2028..U+2029、
   U+202A..U+202E、U+2060..U+2064、U+2066..U+2069、U+FEFF、U+E0000..U+E007F）、純空白、
   孤立／首尾／連續 U+200D、孤立／前導／連續 U+FE0F、重複鍵、單表超過 4096 鍵或 512 KiB；
   表情表另過濾膚色修飾符（U+1F3FB..U+1F3FF）與國旗區域指示符（U+1F1E6..U+1F1FF）。
5. 確定性原子寫出：UTF-8 無 BOM、LF 換行，經 .tmp + os.replace() 原子置換。

用法：
  python3 tools/build_trigger_tables.py --cldr /path/to/zh_Hant.xml
  SHANJIE_CLDR_ZH_HANT=/path/to/zh_Hant.xml python3 tools/build_trigger_tables.py
"""
import argparse
import hashlib
import json
import os
import re
import stat
import sys
import xml.parsers.expat as expat

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LEXICON_DIR = os.path.join(ROOT, "data", "lexicon")

PINNED_CLDR_TAG = "release-49"
PINNED_CLDR_SHA256 = "af3512dfbb82e71d2d4dc2ca2fa42c62d689cc5457639fabca84b4f555e7cda7"

CLDR_MAX_BYTES = 8 * 1024 * 1024
TABLE_MAX_BYTES = 512 * 1024
TABLE_MAX_ENTRIES = 4096
KEY_MAX_UTF16 = 32

EMOJI_MAX_PER_KEY = 3
EMOJI_MAX_UTF16 = 16
PUNCT_MAX_PER_KEY = 2
PUNCT_MAX_UTF16 = 8
KAOMOJI_MAX_PER_KEY = 2
KAOMOJI_MAX_UTF16 = 24

HAN_2_TO_4 = re.compile(r"^[\u3400-\u4DBF\u4E00-\u9FFF\uF900-\uFAFF]{2,4}$")
HAN_1_TO_4 = re.compile(r"^[\u3400-\u4DBF\u4E00-\u9FFF\uF900-\uFAFF]{1,4}$")

# BMP pictorial emoji that already default to Emoji Presentation (Unicode Emoji_Presentation=Yes).
BMP_EMOJI_DEFAULT = frozenset({
    0x231A, 0x231B, 0x23F0, 0x23F3,
    0x2614, 0x2615, 0x267F, 0x2693, 0x26A1,
    0x26BD, 0x26BE, 0x26C4, 0x26C5, 0x26D4,
    0x26EA, 0x26F2, 0x26F3, 0x26F5, 0x26FA, 0x26FD,
    0x2705, 0x270A, 0x270B, 0x2728, 0x274C, 0x274E,
    0x2753, 0x2754, 0x2755, 0x2757,
    0x2B50, 0x2B55,
})

# BMP pictorial emoji whose default presentation is text and therefore require U+FE0F (VS16).
BMP_EMOJI_NEEDS_VS16 = frozenset({
    0x2328, 0x2600, 0x2601, 0x2602, 0x2603, 0x2604, 0x260E,
    0x2618, 0x2620, 0x2622, 0x2623, 0x262E, 0x262F,
    0x2639, 0x263A, 0x2668, 0x2692, 0x2694, 0x2696, 0x2699,
    0x26A0, 0x26B0, 0x26B1, 0x26C8, 0x26CF, 0x26D1, 0x26D3,
    0x26E9, 0x26F0, 0x26F1, 0x26F4, 0x26F7, 0x26F8, 0x26F9,
    0x2702, 0x2708, 0x2709, 0x270C, 0x270D, 0x270F, 0x2712,
    0x2714, 0x2744, 0x2763, 0x2764,
})

# Non-BMP emoji that have Emoji_Presentation=No in Unicode and should carry U+FE0F for cross-platform color rendering.
NON_BMP_NEEDS_VS16 = frozenset({
    0x1F321, 0x1F324, 0x1F325, 0x1F326, 0x1F327, 0x1F328, 0x1F329, 0x1F32A, 0x1F32B, 0x1F32C,
    0x1F336, 0x1F37D, 0x1F396, 0x1F397, 0x1F399, 0x1F39A, 0x1F39B, 0x1F39E, 0x1F39F,
    0x1F3CB, 0x1F3CC, 0x1F3CD, 0x1F3CE, 0x1F3D4, 0x1F3D5, 0x1F3D6, 0x1F3D7, 0x1F3D8, 0x1F3D9,
    0x1F3DA, 0x1F3DB, 0x1F3DC, 0x1F3DD, 0x1F3DE, 0x1F3DF, 0x1F3F3, 0x1F3F5, 0x1F3F7,
    0x1F43F, 0x1F441, 0x1F4FD, 0x1F549, 0x1F54A, 0x1F56F, 0x1F570, 0x1F573, 0x1F574, 0x1F575,
    0x1F576, 0x1F577, 0x1F578, 0x1F579, 0x1F587, 0x1F58A, 0x1F58B, 0x1F58C, 0x1F58D, 0x1F590,
    0x1F5A5, 0x1F5A8, 0x1F5B1, 0x1F5B2, 0x1F5BC, 0x1F5C2, 0x1F5C3, 0x1F5C4, 0x1F5D1, 0x1F5D2,
    0x1F5D3, 0x1F5DC, 0x1F5DD, 0x1F5DE, 0x1F5E1, 0x1F5E3, 0x1F5E8, 0x1F5EF, 0x1F5F3, 0x1F5FA,
    0x1F6CB, 0x1F6CD, 0x1F6CE, 0x1F6CF, 0x1F6E0, 0x1F6E1, 0x1F6E2, 0x1F6E3, 0x1F6E4, 0x1F6E5,
    0x1F6E9, 0x1F6F0, 0x1F6F3,
})

# Draft/upcoming CLDR release-49 codepoints not yet present in shipping OS emoji fonts (would render as tofu).
UNSUPPORTED_OS_EMOJI = frozenset({
    0x1F6D9, 0x1FA8B, 0x1FA8C, 0x1FA8D, 0x1FACC, 0x1FADD, 0x1FAEB, 0x1FAF9, 0x1FAFA,
})

# Descriptive or signage CLDR substrings that produce unnatural or noisy triggers.
CLDR_NOISY_SUBSTRINGS = (
    "的", "和", "方塊", "方形", "圓形", "菱形", "三角", "箭頭", "標誌", "符號",
    "按鈕", "按鍵", "圖示", "方框", "實心", "空心", "日文", "點鐘", "點半",
    "大型", "中型", "小型", "黑色", "白色", "紅色", "藍色", "綠色", "黃色",
    "橙色", "紫色", "棕色", "橘色", "褐色", "灰色", "粉紅", "淺藍",
    "高亮度", "低亮度", "男廁", "女廁", "貓臉", "手掌", "手勢", "向左", "向右",
    "粗體", "播放", "暫停", "停止", "快轉", "錄製", "震動", "關機", "訊號",
    "糥", "鐡", "郵局", "新月", "殘月", "盈凸", "虧凸", "上弦", "下弦",
)

# High-false-positive generic/function words or awkward CLDR zh_Hant translations blocked from auto-import.
CLDR_KEYWORD_BLOCKLIST = frozenset({
    "感動", "愛慕", "好的", "免費", "空的", "身分", "注意", "重要", "時間",
    "可以", "不要", "不行", "結束", "返回", "馬上", "向上", "向下", "置頂",
    "標點", "方向", "人物", "動物", "食物", "運動", "表情", "天氣", "身體",
    "交通", "建築", "自然", "對戰", "無線", "打球", "熱飲", "哦不", "慧星",
    "含溫度計", "包繃帶", "狂吐中", "呆呆笑", "眼冒星星", "微笑帶淚",
    "鬆了口氣", "睡著了", "笑翻了", "瞇眼親親", "笑臉親親", "親親飛吻",
    "挑眉驚訝", "熱臉", "冷臉", "面無表情", "不開心", "不高興", "不滿意",
    "輕鬆笑臉", "頭昏眼花", "天使笑臉", "交叉骷髏", "打勾", "圓圈", "叉叉",
    "倒出液體", "雙手心形", "肖像剪影", "單峰駱駝", "雙峰駱駝", "兩個女人",
    "兩個男人", "一男一女", "晴偶有雲", "晴時多雲", "晴時有雨",
    "關掉喇叭", "開閃光燈", "有新郵件", "收到郵件", "寄出郵件",
})


class TriggerBuildError(ValueError):
    """Raised when trigger-table inputs, XML safety checks, or output hygiene checks fail."""


def utf16_len(text):
    return len(text.encode("utf-16-le")) // 2


def is_forbidden_char(ch):
    """SEC-6 character blacklist aligned with Core and windows/proto cand_ok + Trojan Source guards."""
    cp = ord(ch)
    if cp <= 0x1F or (0x7F <= cp <= 0x9F):
        return True
    if cp == 0x061C:
        return True
    if (0x200B <= cp <= 0x200C) or (0x200E <= cp <= 0x200F):
        return True
    if 0x2028 <= cp <= 0x202E:
        return True
    if (0x2060 <= cp <= 0x2064) or (0x2066 <= cp <= 0x2069):
        return True
    if cp == 0xFEFF:
        return True
    if 0xE0000 <= cp <= 0xE007F:
        return True
    if 0xD800 <= cp <= 0xDFFF:
        return True
    return False


def find_forbidden_char(text):
    for ch in text:
        if is_forbidden_char(ch):
            return ch
    return None


def is_skin_tone(cp):
    return 0x1F3FB <= cp <= 0x1F3FF


def is_regional_indicator(cp):
    return 0x1F1E6 <= cp <= 0x1F1FF


def check_line_hygiene(text, context):
    bad = find_forbidden_char(text)
    if bad is not None:
        raise TriggerBuildError(f"{context}: forbidden control/invisible/bidi character U+{ord(bad):04X}")


def check_field_hygiene(value, context, *, is_emoji=False):
    if not value or not value.strip():
        raise TriggerBuildError(f"{context}: empty or whitespace-only field")
    check_line_hygiene(value, context)
    if "\u200d" in value:
        if value == "\u200d" or value.startswith("\u200d") or value.endswith("\u200d") or "\u200d\u200d" in value:
            raise TriggerBuildError(f"{context}: invalid lone, leading, trailing, or consecutive U+200D")
    if "\ufe0f" in value:
        if value == "\ufe0f" or value.startswith("\ufe0f") or "\ufe0f\ufe0f" in value or "\u200d\ufe0f" in value:
            raise TriggerBuildError(f"{context}: invalid lone, leading, consecutive, or post-ZWJ U+FE0F")
    if is_emoji:
        for ch in value:
            cp = ord(ch)
            if is_skin_tone(cp):
                raise TriggerBuildError(f"{context}: skin tone modifier U+{cp:04X} is forbidden")
            if is_regional_indicator(cp):
                raise TriggerBuildError(f"{context}: regional indicator U+{cp:04X} is forbidden")


def read_regular_file_bounded(path, max_bytes, label):
    """Read raw bytes from a regular file with O_NONBLOCK (Unix) and a strict byte cap."""
    flags = os.O_RDONLY | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        raise TriggerBuildError(f"{label}: cannot open {path}: {exc}") from exc
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise TriggerBuildError(f"{label}: not a regular file: {path}")
        chunks = []
        total = 0
        while True:
            chunk = os.read(fd, min(65536, max_bytes + 1 - total))
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
            if total > max_bytes:
                raise TriggerBuildError(f"{label}: file exceeds {max_bytes} bytes limit")
        return b"".join(chunks)
    finally:
        os.close(fd)


def parse_cldr_xml(raw_bytes):
    """Parse CLDR zh_Hant.xml with hardened Expat callbacks forbidding XXE, entities, and internal subsets."""
    if len(raw_bytes) > CLDR_MAX_BYTES:
        raise TriggerBuildError(f"CLDR XML exceeds {CLDR_MAX_BYTES} bytes limit")

    doctype_count = 0
    annotations = {}
    current = None
    buf = []

    def on_doctype(doctype_name, system_id, public_id, has_internal_subset):
        nonlocal doctype_count
        doctype_count += 1
        if doctype_count > 1:
            raise TriggerBuildError("CLDR XML: multiple DOCTYPE declarations are forbidden")
        if doctype_name != "ldml" or has_internal_subset != 0 or public_id is not None:
            raise TriggerBuildError(
                f"CLDR XML: forbidden DOCTYPE (name={doctype_name!r}, publicId={public_id!r}, internal={has_internal_subset})"
            )

    def forbid_entity(*_args):
        raise TriggerBuildError("CLDR XML: entity declarations are forbidden")

    def forbid_unparsed_entity(*_args):
        raise TriggerBuildError("CLDR XML: unparsed entity declarations are forbidden")

    def forbid_notation(*_args):
        raise TriggerBuildError("CLDR XML: notation declarations are forbidden")

    def forbid_external_ref(*_args):
        raise TriggerBuildError("CLDR XML: external entity references are forbidden")

    def on_start(name, attrs):
        nonlocal current, buf
        if name == "annotation":
            cp = attrs.get("cp", "")
            typ = attrs.get("type", "")
            current = (cp, typ)
            buf = []

    def on_end(name):
        nonlocal current
        if name == "annotation" and current is not None:
            cp, typ = current
            annotations.setdefault(cp, {})[typ] = "".join(buf)
            current = None

    def on_char_data(data):
        if current is not None:
            buf.append(data)

    parser = expat.ParserCreate()
    parser.StartDoctypeDeclHandler = on_doctype
    parser.EntityDeclHandler = forbid_entity
    parser.UnparsedEntityDeclHandler = forbid_unparsed_entity
    parser.NotationDeclHandler = forbid_notation
    parser.ExternalEntityRefHandler = forbid_external_ref
    parser.StartElementHandler = on_start
    parser.EndElementHandler = on_end
    parser.CharacterDataHandler = on_char_data

    try:
        parser.Parse(raw_bytes, True)
    except TriggerBuildError:
        raise
    except expat.ExpatError as exc:
        raise TriggerBuildError(f"CLDR XML parse error: {exc}") from exc

    return annotations


def normalize_cldr_emoji(cp):
    """Filter a CLDR `cp` attribute to real pictorial emoji only and add U+FE0F where needed."""
    if not cp or "\u200d" in cp or "\u20e3" in cp:
        return None
    if len(cp) != 1:
        return None
    code = ord(cp)
    if is_forbidden_char(cp) or is_skin_tone(code) or is_regional_indicator(code):
        return None
    if code in BMP_EMOJI_DEFAULT:
        return cp
    if code in BMP_EMOJI_NEEDS_VS16:
        return cp + "\ufe0f"
    if 0x1F300 <= code <= 0x1FAFF:
        if code in UNSUPPORTED_OS_EMOJI:
            return None
        # Exclude geometric/UI/signage/clock-face/hair-component ranges that cause noisy or non-standalone triggers.
        if (0x1F500 <= code <= 0x1F506) or (0x1F519 <= code <= 0x1F51D) or (0x1F532 <= code <= 0x1F53D):
            return None
        if (0x1F550 <= code <= 0x1F567) or (0x1F6B9 <= code <= 0x1F6C5) or (0x1F7E0 <= code <= 0x1F7FF):
            return None
        if 0x1F9B0 <= code <= 0x1F9B3:
            return None
        if code in NON_BMP_NEEDS_VS16:
            return cp + "\ufe0f"
        return cp
    return None


def extract_cldr_triggers(annotations):
    """Extract deterministic pure-Han 2-4 char emoji triggers from parsed CLDR annotations."""
    mapping = {}
    for cp in sorted(annotations.keys(), key=lambda s: [ord(c) for c in s]):
        emoji = normalize_cldr_emoji(cp)
        if emoji is None:
            continue
        if utf16_len(emoji) > EMOJI_MAX_UTF16:
            continue
        entry = annotations[cp]
        tts = entry.get("tts", "").strip()
        candidates_kw = []
        if tts:
            candidates_kw.append(tts)
        else:
            raw_kws = entry.get("", "")
            for kw in raw_kws.split("|"):
                kw = kw.strip()
                if kw:
                    candidates_kw.append(kw)
                    break
        for kw in candidates_kw:
            if not HAN_2_TO_4.match(kw):
                continue
            if kw in CLDR_KEYWORD_BLOCKLIST:
                continue
            if any(sub in kw for sub in CLDR_NOISY_SUBSTRINGS):
                continue
            check_field_hygiene(kw, f"CLDR keyword {kw!r}")
            check_field_hygiene(emoji, f"CLDR emoji for {kw!r}", is_emoji=True)
            vals = mapping.setdefault(kw, [])
            if emoji not in vals and len(vals) < EMOJI_MAX_PER_KEY:
                vals.append(emoji)
    return mapping


def validate_table_bytes(raw_bytes, name, *, max_per_key, max_val_utf16, is_emoji=False, is_punct=False, is_kaomoji=False):
    """Validate raw TSV bytes against all SEC-3 and SEC-6 rules; returns ordered dict of key -> values and line count."""
    if len(raw_bytes) > TABLE_MAX_BYTES:
        raise TriggerBuildError(f"{name}: size {len(raw_bytes)} exceeds {TABLE_MAX_BYTES} bytes limit")
    if raw_bytes.startswith(b"\xef\xbb\xbf"):
        raise TriggerBuildError(f"{name}: UTF-8 BOM is not allowed")
    if b"\r" in raw_bytes:
        raise TriggerBuildError(f"{name}: CR (U+000D) is not allowed; use LF line endings")
    if b"\x00" in raw_bytes:
        raise TriggerBuildError(f"{name}: NUL (U+0000) is not allowed")
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise TriggerBuildError(f"{name}: invalid UTF-8: {exc}") from exc
    if text and not text.endswith("\n"):
        raise TriggerBuildError(f"{name}: file must end with LF")

    lines = text.splitlines()
    entries = {}
    for lineno, line in enumerate(lines, 1):
        ctx = f"{name}:{lineno}"
        if not line:
            raise TriggerBuildError(f"{ctx}: empty line is not allowed")
        if line.startswith("#"):
            check_line_hygiene(line, ctx)
            continue
        fields = line.split("\t")
        if len(fields) < 2:
            raise TriggerBuildError(f"{ctx}: expected <trigger>\\t<cand1>[\\t...], got {len(fields)} column(s)")
        key = fields[0]
        vals = fields[1:]
        if len(vals) > max_per_key:
            raise TriggerBuildError(f"{ctx}: too many candidates ({len(vals)} > {max_per_key}) for {key!r}")
        if key != key.strip():
            raise TriggerBuildError(f"{ctx}: leading or trailing whitespace in key {key!r}")
        check_field_hygiene(key, f"{ctx}:key")
        if utf16_len(key) > KEY_MAX_UTF16:
            raise TriggerBuildError(f"{ctx}: key exceeds {KEY_MAX_UTF16} UTF-16 units")
        if is_kaomoji and not HAN_2_TO_4.match(key):
            raise TriggerBuildError(f"{ctx}: kaomoji trigger {key!r} must be 2-4 Han characters")
        if is_emoji and not HAN_1_TO_4.match(key):
            raise TriggerBuildError(f"{ctx}: emoji trigger {key!r} must be 1-4 Han characters")
        if is_punct and not HAN_2_TO_4.match(key):
            raise TriggerBuildError(f"{ctx}: punct trigger {key!r} must be 2-4 Han characters")
        if key in entries:
            raise TriggerBuildError(f"{ctx}: duplicate key {key!r}")

        seen_vals = set()
        for col_idx, val in enumerate(vals, 2):
            vctx = f"{ctx}:col{col_idx}"
            check_field_hygiene(val, vctx, is_emoji=is_emoji)
            if utf16_len(val) > max_val_utf16:
                raise TriggerBuildError(f"{vctx}: value {val!r} exceeds {max_val_utf16} UTF-16 units")
            if is_punct and len(val) == 1 and ord(val) < 0x80:
                raise TriggerBuildError(f"{vctx}: single ASCII punctuation {val!r} is forbidden in punct table")
            if val in seen_vals:
                raise TriggerBuildError(f"{vctx}: duplicate value {val!r} for key {key!r}")
            seen_vals.add(val)

        entries[key] = list(vals)
        if len(entries) > TABLE_MAX_ENTRIES:
            raise TriggerBuildError(f"{name}: entry count exceeds {TABLE_MAX_ENTRIES} limit")

    return entries, len(lines)


def merge_emoji_tables(cldr_entries, tw_entries):
    """Merge CLDR and TW overlay with strict TW priority (max 3 values per key, <= 16 UTF-16 units)."""
    merged = {}
    for key, vals in cldr_entries.items():
        merged[key] = list(vals[:EMOJI_MAX_PER_KEY])
    for key, vals in tw_entries.items():
        # Strict priority: TW curated entries override CLDR completely for the same key.
        merged[key] = list(vals[:EMOJI_MAX_PER_KEY])
    return dict(sorted(merged.items(), key=lambda kv: kv[0]))


def render_emoji_tsv(entries, cldr_tag, cldr_sha256):
    header = [
        "# 表情符號觸發詞輔助候選表（由 tools/build_trigger_tables.py 離線建置，請勿手動編輯）",
        f"# 來源：Unicode CLDR {cldr_tag} common/annotations/zh_Hant.xml（Unicode-3.0，SHA-256 {cldr_sha256[:16]}）",
        "#       ＋ data/lexicon/trigger-emoji-tw.tsv（CC0 1.0，台灣口語覆寫優先）",
        "# 格式：<觸發詞>\\t<表情1>[\\t<表情2>[\\t<表情3>]]（UTF-8 無 BOM、LF 換行）",
    ]
    rows = [f"{key}\t" + "\t".join(vals) for key, vals in entries.items()]
    content = "\n".join(header + rows) + "\n"
    raw = content.encode("utf-8")
    validate_table_bytes(
        raw,
        "trigger-emoji.tsv",
        max_per_key=EMOJI_MAX_PER_KEY,
        max_val_utf16=EMOJI_MAX_UTF16,
        is_emoji=True,
    )
    return raw


def file_digest_entry(raw_bytes, entries_count, line_count):
    return {
        "bytes": len(raw_bytes),
        "entries": entries_count,
        "lines": line_count,
        "sha256": hashlib.sha256(raw_bytes).hexdigest(),
    }


def build_all(
    cldr_path,
    tw_path,
    punct_path,
    kaomoji_path,
    *,
    allow_unpinned_cldr_for_test=False,
    cldr_tag=PINNED_CLDR_TAG,
):
    """Build trigger-emoji.tsv, validate all three tables, and construct deterministic trigger-manifest.json."""
    cldr_raw = read_regular_file_bounded(cldr_path, CLDR_MAX_BYTES, "CLDR XML")
    cldr_sha = hashlib.sha256(cldr_raw).hexdigest()
    if not allow_unpinned_cldr_for_test and cldr_sha != PINNED_CLDR_SHA256:
        raise TriggerBuildError(
            f"CLDR XML SHA-256 mismatch: expected {PINNED_CLDR_SHA256}, got {cldr_sha}"
        )

    annotations = parse_cldr_xml(cldr_raw)
    cldr_entries = extract_cldr_triggers(annotations)

    tw_raw = read_regular_file_bounded(tw_path, TABLE_MAX_BYTES, "trigger-emoji-tw.tsv")
    tw_entries, tw_lines = validate_table_bytes(
        tw_raw,
        "trigger-emoji-tw.tsv",
        max_per_key=EMOJI_MAX_PER_KEY,
        max_val_utf16=EMOJI_MAX_UTF16,
        is_emoji=True,
    )

    punct_raw = read_regular_file_bounded(punct_path, TABLE_MAX_BYTES, "trigger-punct.tsv")
    punct_entries, punct_lines = validate_table_bytes(
        punct_raw,
        "trigger-punct.tsv",
        max_per_key=PUNCT_MAX_PER_KEY,
        max_val_utf16=PUNCT_MAX_UTF16,
        is_punct=True,
    )

    kaomoji_raw = read_regular_file_bounded(kaomoji_path, TABLE_MAX_BYTES, "trigger-kaomoji.tsv")
    kaomoji_entries, kaomoji_lines = validate_table_bytes(
        kaomoji_raw,
        "trigger-kaomoji.tsv",
        max_per_key=KAOMOJI_MAX_PER_KEY,
        max_val_utf16=KAOMOJI_MAX_UTF16,
        is_kaomoji=True,
    )

    merged_emoji = merge_emoji_tables(cldr_entries, tw_entries)
    emoji_raw = render_emoji_tsv(merged_emoji, cldr_tag, cldr_sha)
    emoji_entries, emoji_lines = validate_table_bytes(
        emoji_raw,
        "trigger-emoji.tsv",
        max_per_key=EMOJI_MAX_PER_KEY,
        max_val_utf16=EMOJI_MAX_UTF16,
        is_emoji=True,
    )

    manifest = {
        "cldr": {
            "sha256": cldr_sha,
            "tag": cldr_tag,
        },
        "files": {
            "trigger-emoji.tsv": file_digest_entry(emoji_raw, len(emoji_entries), emoji_lines),
            "trigger-kaomoji.tsv": file_digest_entry(kaomoji_raw, len(kaomoji_entries), kaomoji_lines),
            "trigger-punct.tsv": file_digest_entry(punct_raw, len(punct_entries), punct_lines),
        },
        "schema": 1,
        "sources": {
            "trigger-emoji-tw.tsv": file_digest_entry(tw_raw, len(tw_entries), tw_lines),
        },
    }
    manifest_text = json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    check_line_hygiene(manifest_text.replace("\n", " "), "trigger-manifest.json")
    manifest_raw = manifest_text.encode("utf-8")
    return emoji_raw, manifest_raw, manifest


def write_atomic_bytes(path, data):
    tmp = f"{path}.{os.getpid()}.tmp"
    try:
        with open(tmp, "wb") as f:
            f.write(data)
        os.replace(tmp, path)
    except Exception:
        if os.path.exists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass
        raise


def main(argv=None):
    ap = argparse.ArgumentParser(description="Offline builder and validator for trigger-word auxiliary candidate tables.")
    ap.add_argument("--cldr", default=os.environ.get("SHANJIE_CLDR_ZH_HANT", ""), help="Local path to pinned CLDR zh_Hant.xml")
    ap.add_argument("--tw", default=os.path.join(LEXICON_DIR, "trigger-emoji-tw.tsv"), help="Path to trigger-emoji-tw.tsv")
    ap.add_argument("--punct", default=os.path.join(LEXICON_DIR, "trigger-punct.tsv"), help="Path to trigger-punct.tsv")
    ap.add_argument("--kaomoji", default=os.path.join(LEXICON_DIR, "trigger-kaomoji.tsv"), help="Path to trigger-kaomoji.tsv")
    ap.add_argument("--out", default=LEXICON_DIR, help="Output directory for trigger-emoji.tsv and trigger-manifest.json")
    ap.add_argument(
        "--allow-unpinned-cldr-for-test",
        action="store_true",
        help="Test-only flag bypassing the pinned CLDR SHA-256 check",
    )
    args = ap.parse_args(argv)

    if not args.cldr:
        raise SystemExit("error: pass --cldr /path/to/zh_Hant.xml or set SHANJIE_CLDR_ZH_HANT")

    try:
        emoji_raw, manifest_raw, manifest = build_all(
            args.cldr,
            args.tw,
            args.punct,
            args.kaomoji,
            allow_unpinned_cldr_for_test=args.allow_unpinned_cldr_for_test,
        )
    except TriggerBuildError as exc:
        raise SystemExit(f"error: {exc}") from exc

    os.makedirs(args.out, exist_ok=True)
    write_atomic_bytes(os.path.join(args.out, "trigger-emoji.tsv"), emoji_raw)
    write_atomic_bytes(os.path.join(args.out, "trigger-manifest.json"), manifest_raw)
    files = manifest["files"]
    print(
        f"trigger tables built (CLDR {manifest['cldr']['tag']}): "
        f"emoji={files['trigger-emoji.tsv']['entries']}, "
        f"punct={files['trigger-punct.tsv']['entries']}, "
        f"kaomoji={files['trigger-kaomoji.tsv']['entries']}"
    )


if __name__ == "__main__":
    main()
