"""離線觸發詞輔助候選表建置工具（tools/build_trigger_tables.py）單元與安全回歸測試：
涵蓋 SEC-3／SEC-6（AST 純離線零網路檢查、Expat 真實 <!DOCTYPE ldml ...> 放行與內部實體／Billion Laughs／
XXE／二次 DOCTYPE 拒收、CLDR SHA-256 釘選、完整控制／不可見／BiDi／Unicode Tags／膚色／孤立 ZWJ／VS16／
CR／NUL／BOM／註解行衛生、重複鍵、單表上限、Unix FIFO 非阻斷拒收）、雙次建置逐位元組確定性，
以及出貨檔案（data/lexicon/trigger-*.tsv、trigger-manifest.json、LICENSES/Unicode-3.0.txt）一致性。
"""
import ast
import hashlib
import json
import os
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import build_trigger_tables as btt  # noqa: E402

FORBIDDEN_NET_MODULES = frozenset({
    "urllib", "urllib2", "urllib3", "http", "httplib", "socket",
    "requests", "aiohttp", "httpx", "ftplib", "ssl", "websockets",
    "xmlrpc", "smtplib", "imaplib", "poplib", "telnetlib",
})

PINNED_UNICODE_LICENSE_SHA256 = "65eb33419e22a297550a811b5b535f5e532f9a7e0114b516c0ea18afd53c3804"

SAMPLE_CLDR_XML = """<?xml version="1.0" encoding="UTF-8" ?>
<!DOCTYPE ldml SYSTEM "../../common/dtd/ldml.dtd">
<ldml>
  <annotations>
    <annotation cp=",">逗號 | 逗點</annotation>
    <annotation cp="," type="tts">逗點</annotation>
    <annotation cp="؟">問號 | 阿拉伯</annotation>
    <annotation cp="؟" type="tts">阿拉伯問號</annotation>
    <annotation cp="€">歐元</annotation>
    <annotation cp="€" type="tts">歐元符號</annotation>
    <annotation cp="﷼" type="tts">里亞爾</annotation>
    <annotation cp="🏻" type="tts">白皮膚</annotation>
    <annotation cp="🇹🇼" type="tts">台灣</annotation>
    <annotation cp="🏴\U000e0067\U000e0062\U000e007f" type="tts">旗幟</annotation>
    <annotation cp="☀" type="tts">太陽</annotation>
    <annotation cp="❤" type="tts">愛心</annotation>
    <annotation cp="☕" type="tts">咖啡</annotation>
    <annotation cp="😂" type="tts">感動</annotation>
    <annotation cp="🔥" type="tts">火焰</annotation>
    <annotation cp="🕐" type="tts">一點</annotation>
    <annotation cp="\U0001faeb" type="tts">裂開</annotation>
    <annotation cp="🐱" type="tts">貓臉</annotation>
    <annotation cp="🚀" type="tts">火箭</annotation>
    <annotation cp="👩\u200d💻" type="tts">工程師</annotation>
  </annotations>
</ldml>
""".encode("utf-8")


class BuildTriggerTablesTests(unittest.TestCase):
    def test_offline_only_no_network_imports_or_urls(self):
        src_path = os.path.join(ROOT, "tools", "build_trigger_tables.py")
        with open(src_path, encoding="utf-8") as f:
            source = f.read()
        tree = ast.parse(source, filename=src_path)
        imported = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    imported.add(alias.name.split(".")[0])
            elif isinstance(node, ast.ImportFrom) and node.module:
                imported.add(node.module.split(".")[0])
        self.assertEqual(
            imported & FORBIDDEN_NET_MODULES,
            set(),
            f"network imports forbidden: {imported & FORBIDDEN_NET_MODULES}",
        )
        self.assertNotIn("https://", source)
        self.assertNotIn("http://", source)
        self.assertNotIn(".cache", source)
        self.assertNotIn(".agent-local", source)

    def test_expat_allows_real_ldml_doctype_and_blocks_xml_attacks(self):
        # Real CLDR DOCTYPE passes
        ann = btt.parse_cldr_xml(SAMPLE_CLDR_XML)
        self.assertIn("🔥", ann)
        self.assertEqual(ann["🔥"]["tts"], "火焰")

        # 1. Internal entity declaration
        internal_entity = b"""<?xml version="1.0"?>
<!DOCTYPE ldml [ <!ENTITY a "hello"> ]>
<ldml><annotations><annotation cp="&#x1F525;" type="tts">&a;</annotation></annotations></ldml>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(internal_entity)

        # 2. Billion Laughs exponential expansion
        billion_laughs = b"""<?xml version="1.0"?>
<!DOCTYPE ldml [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
  <!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">
]>
<ldml><annotations><annotation cp="&#x1F525;" type="tts">&lol3;</annotation></annotations></ldml>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(billion_laughs)

        # 3. XXE external file entity
        xxe = b"""<?xml version="1.0"?>
<!DOCTYPE ldml [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<ldml><annotations><annotation cp="&#x1F525;" type="tts">&xxe;</annotation></annotations></ldml>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(xxe)

        # 4. Wrong DOCTYPE name
        wrong_doctype = b"""<?xml version="1.0"?>
<!DOCTYPE other SYSTEM "../../common/dtd/ldml.dtd">
<other/>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(wrong_doctype)

        # 5. PUBLIC identifier in DOCTYPE
        public_doctype = b"""<?xml version="1.0"?>
<!DOCTYPE ldml PUBLIC "-//Unicode//DTD LDML//EN" "../../common/dtd/ldml.dtd">
<ldml/>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(public_doctype)

        # 6. Second DOCTYPE declaration
        second_doctype = b"""<?xml version="1.0"?>
<!DOCTYPE ldml SYSTEM "../../common/dtd/ldml.dtd">
<!DOCTYPE ldml SYSTEM "../../common/dtd/ldml.dtd">
<ldml/>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(second_doctype)

        # 7. Notation declaration inside internal subset
        notation_xml = b"""<?xml version="1.0"?>
<!DOCTYPE ldml [ <!NOTATION foo SYSTEM "bar"> ]>
<ldml/>
"""
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(notation_xml)

        # 8. Oversized CLDR XML (> 8 MiB)
        with self.assertRaises(btt.TriggerBuildError):
            btt.parse_cldr_xml(b" " * (btt.CLDR_MAX_BYTES + 1))

    def test_sha256_pin_mismatch_rejected_before_xml_parse(self):
        with tempfile.TemporaryDirectory() as d:
            bad_cldr = os.path.join(d, "bad.xml")
            # Intentionally malicious/invalid XML; pin check must reject it first!
            with open(bad_cldr, "wb") as f:
                f.write(b'<!DOCTYPE evil [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]><evil/>')
            tw = os.path.join(d, "tw.tsv")
            punct = os.path.join(d, "punct.tsv")
            kaomoji = os.path.join(d, "kaomoji.tsv")
            for p, content in [
                (tw, "笑死\t🤣\n"),
                (punct, "逗號\t，\n"),
                (kaomoji, "開心\t(≧▽≦)\n"),
            ]:
                with open(p, "wb") as f:
                    f.write(content.encode("utf-8"))
            with self.assertRaises(btt.TriggerBuildError) as cm:
                btt.build_all(bad_cldr, tw, punct, kaomoji, allow_unpinned_cldr_for_test=False)
            self.assertIn("SHA-256 mismatch", str(cm.exception))

    def test_cldr_filtering_vs16_and_tw_priority(self):
        ann = btt.parse_cldr_xml(SAMPLE_CLDR_XML)
        cldr_entries = btt.extract_cldr_triggers(ann)
        # Non-emoji, currency, Arabic, skin tone, flags, Unicode tags, clock, unsupported draft, ZWJ excluded
        for excluded_key in ("逗點", "阿拉伯問號", "歐元符號", "里亞爾", "白皮膚", "台灣", "旗幟", "一點", "裂開", "工程師", "感動"):
            self.assertNotIn(excluded_key, cldr_entries, f"unexpected CLDR key {excluded_key!r}")
        # BMP text-default emoji gain U+FE0F
        self.assertEqual(cldr_entries["太陽"], ["☀️"])
        self.assertEqual(cldr_entries["愛心"], ["❤️"])
        # BMP emoji-default stays clean
        self.assertEqual(cldr_entries["咖啡"], ["☕"])
        # Normal non-BMP emoji kept
        self.assertEqual(cldr_entries["火焰"], ["🔥"])
        self.assertEqual(cldr_entries["火箭"], ["🚀"])

        # TW priority overrides CLDR completely for overlapping keys
        tw = {"太陽": ["🌞", "☀️"], "感動": ["🥹", "😭"]}
        merged = btt.merge_emoji_tables(cldr_entries, tw)
        self.assertEqual(merged["太陽"], ["🌞", "☀️"])
        self.assertEqual(merged["感動"], ["🥹", "😭"])
        self.assertEqual(merged["火焰"], ["🔥"])

    def test_sec6_hygiene_on_data_and_comment_lines(self):
        forbidden_chars = [
            "\x00", "\x01", "\x07", "\x0b", "\x1b", "\x1f",
            "\x7f", "\x80", "\x85", "\x9f",
            "\u061c",
            "\u200b", "\u200c",
            "\u200e", "\u200f",
            "\u2028", "\u2029",
            "\u202a", "\u202b", "\u202c", "\u202d", "\u202e",
            "\u2060", "\u2061", "\u2062", "\u2063", "\u2064",
            "\u2066", "\u2067", "\u2068", "\u2069",
            "\ufeff",
            "\U000e0000", "\U000e0041", "\U000e007f",
        ]
        # Data row rejection
        for ch in forbidden_chars:
            raw = f"測試\t🤣{ch}\n".encode("utf-8")
            with self.assertRaises(btt.TriggerBuildError, msg=f"data row did not reject U+{ord(ch):04X}"):
                btt.validate_table_bytes(
                    raw, "test.tsv",
                    max_per_key=3, max_val_utf16=16, is_emoji=True,
                )
        # Comment line rejection (Trojan Source defense-in-depth, including TAB)
        for ch in forbidden_chars + ["\t"]:
            raw = f"# 註解{ch}內容\n測試\t🤣\n".encode("utf-8")
            with self.assertRaises(btt.TriggerBuildError, msg=f"comment line did not reject U+{ord(ch):04X}"):
                btt.validate_table_bytes(
                    raw, "test.tsv",
                    max_per_key=3, max_val_utf16=16, is_emoji=True,
                )

        # CR line ending and UTF-8 BOM rejected
        for raw, label in [
            ("測試\t🤣\r\n".encode("utf-8"), "CRLF"),
            ("# 註解\r\n測試\t🤣\n".encode("utf-8"), "comment CRLF"),
            (b"\xef\xbb\xbf" + "測試\t🤣\n".encode("utf-8"), "UTF-8 BOM"),
            (b"\xff\xfe", "invalid UTF-8"),
        ]:
            with self.assertRaises(btt.TriggerBuildError, msg=f"failed to reject {label}"):
                btt.validate_table_bytes(
                    raw, "test.tsv",
                    max_per_key=3, max_val_utf16=16, is_emoji=True,
                )

        # Skin tones, regional indicators, whitespace-only, invalid ZWJ/VS16 rejected
        bad_emoji_values = [
            "👍🏻",          # U+1F3FB skin tone
            "👍🏿",          # U+1F3FF skin tone
            "🇹🇼",          # regional indicators
            "   ",          # whitespace-only
            "\u200d",       # lone ZWJ
            "\u200d🔥",     # leading ZWJ
            "🔥\u200d",     # trailing ZWJ
            "😮\u200d\u200d💨",  # consecutive ZWJ
            "\ufe0f",       # lone VS16
            "\ufe0f❤",      # leading VS16
            "❤\ufe0f\ufe0f",     # consecutive VS16
            "😮\u200d\ufe0f",    # post-ZWJ VS16
        ]
        for val in bad_emoji_values:
            raw = f"測試\t{val}\n".encode("utf-8")
            with self.assertRaises(btt.TriggerBuildError, msg=f"failed to reject emoji value {val!r}"):
                btt.validate_table_bytes(
                    raw, "test.tsv",
                    max_per_key=3, max_val_utf16=16, is_emoji=True,
                )

        # Valid ZWJ & VS16 emoji pass
        valid_raw = "無奈\t😮\u200d💨\n愛心\t❤️\n".encode("utf-8")
        entries, _ = btt.validate_table_bytes(
            valid_raw, "valid.tsv",
            max_per_key=3, max_val_utf16=16, is_emoji=True,
        )
        self.assertEqual(entries["無奈"], ["😮\u200d💨"])
        self.assertEqual(entries["愛心"], ["❤️"])

    def test_duplicate_keys_and_limits_and_fifo_rejected(self):
        # Duplicate key
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                "笑死\t🤣\n笑死\t😂\n".encode("utf-8"),
                "dup.tsv", max_per_key=3, max_val_utf16=16, is_emoji=True,
            )
        # Duplicate value in same key
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                "笑死\t🤣\t🤣\n".encode("utf-8"),
                "dupval.tsv", max_per_key=3, max_val_utf16=16, is_emoji=True,
            )
        # Too many candidates per key
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                "笑死\t🤣\t😂\t😄\t😁\n".encode("utf-8"),
                "many.tsv", max_per_key=3, max_val_utf16=16, is_emoji=True,
            )
        # Single ASCII mark forbidden in punct table
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                "逗號\t,\n".encode("utf-8"),
                "ascii_punct.tsv", max_per_key=2, max_val_utf16=8, is_punct=True,
            )
        # Kaomoji UTF-16 > 24 rejected
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                ("開心\t" + "(" * 25 + "\n").encode("utf-8"),
                "long_kao.tsv", max_per_key=2, max_val_utf16=24, is_kaomoji=True,
            )
        # > 4096 entries rejected
        many_rows = "".join(f"{chr(0x4E00 + i)}\t🔥\n" for i in range(btt.TABLE_MAX_ENTRIES + 1)).encode("utf-8")
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                many_rows, "too_many.tsv", max_per_key=3, max_val_utf16=16, is_emoji=True,
            )
        # > 512 KiB rejected
        with self.assertRaises(btt.TriggerBuildError):
            btt.validate_table_bytes(
                b"# " + b"a" * btt.TABLE_MAX_BYTES + b"\n",
                "too_big.tsv", max_per_key=3, max_val_utf16=16, is_emoji=True,
            )
        # Unix FIFO rejected without blocking
        if hasattr(os, "mkfifo"):
            with tempfile.TemporaryDirectory() as d:
                fifo = os.path.join(d, "pipe.tsv")
                os.mkfifo(fifo)
                with self.assertRaises(btt.TriggerBuildError):
                    btt.read_regular_file_bounded(fifo, btt.TABLE_MAX_BYTES, "fifo")

    def test_two_run_byte_determinism(self):
        with tempfile.TemporaryDirectory() as d:
            cldr = os.path.join(d, "zh_Hant.xml")
            tw = os.path.join(d, "trigger-emoji-tw.tsv")
            punct = os.path.join(d, "trigger-punct.tsv")
            kaomoji = os.path.join(d, "trigger-kaomoji.tsv")
            out1 = os.path.join(d, "out1")
            out2 = os.path.join(d, "out2")
            with open(cldr, "wb") as f:
                f.write(SAMPLE_CLDR_XML)
            with open(tw, "wb") as f:
                f.write("笑死\t🤣\t😂\n感動\t🥹\t😭\n".encode("utf-8"))
            with open(punct, "wb") as f:
                f.write("逗號\t，\n問號\t？\n".encode("utf-8"))
            with open(kaomoji, "wb") as f:
                f.write("哭哭\t(´;ω;`)\tQAQ\n".encode("utf-8"))

            for out_dir in (out1, out2):
                btt.main([
                    "--cldr", cldr,
                    "--tw", tw,
                    "--punct", punct,
                    "--kaomoji", kaomoji,
                    "--out", out_dir,
                    "--allow-unpinned-cldr-for-test",
                ])

            for fn in ("trigger-emoji.tsv", "trigger-manifest.json"):
                with open(os.path.join(out1, fn), "rb") as f1, open(os.path.join(out2, fn), "rb") as f2:
                    self.assertEqual(f1.read(), f2.read(), f"{fn} is not byte-deterministic across two runs")

    def test_shipped_files_integrity_and_schema(self):
        lex = os.path.join(ROOT, "data", "lexicon")
        man_path = os.path.join(lex, "trigger-manifest.json")
        self.assertTrue(os.path.isfile(man_path), "missing data/lexicon/trigger-manifest.json")
        with open(man_path, "rb") as f:
            man_raw = f.read()
        self.assertNotIn(b"\r", man_raw)
        self.assertFalse(man_raw.startswith(b"\xef\xbb\xbf"))
        man = json.loads(man_raw.decode("utf-8"))

        self.assertEqual(man["schema"], 1)
        self.assertEqual(man["cldr"]["tag"], btt.PINNED_CLDR_TAG)
        self.assertEqual(man["cldr"]["sha256"], btt.PINNED_CLDR_SHA256)

        specs = {
            "trigger-emoji.tsv": dict(max_per_key=btt.EMOJI_MAX_PER_KEY, max_val_utf16=btt.EMOJI_MAX_UTF16, is_emoji=True),
            "trigger-punct.tsv": dict(max_per_key=btt.PUNCT_MAX_PER_KEY, max_val_utf16=btt.PUNCT_MAX_UTF16, is_punct=True),
            "trigger-kaomoji.tsv": dict(max_per_key=btt.KAOMOJI_MAX_PER_KEY, max_val_utf16=btt.KAOMOJI_MAX_UTF16, is_kaomoji=True),
        }
        parsed = {}
        for fn, kwargs in specs.items():
            p = os.path.join(lex, fn)
            self.assertTrue(os.path.isfile(p), f"missing {p}")
            raw = btt.read_regular_file_bounded(p, btt.TABLE_MAX_BYTES, fn)
            entries, lines = btt.validate_table_bytes(raw, fn, **kwargs)
            expected = btt.file_digest_entry(raw, len(entries), lines)
            self.assertEqual(man["files"][fn], expected, f"manifest mismatch for {fn}")
            parsed[fn] = entries

        # Verify source trigger-emoji-tw.tsv integrity in manifest
        tw_path = os.path.join(lex, "trigger-emoji-tw.tsv")
        tw_raw = btt.read_regular_file_bounded(tw_path, btt.TABLE_MAX_BYTES, "trigger-emoji-tw.tsv")
        tw_entries, tw_lines = btt.validate_table_bytes(
            tw_raw,
            "trigger-emoji-tw.tsv",
            max_per_key=btt.EMOJI_MAX_PER_KEY,
            max_val_utf16=btt.EMOJI_MAX_UTF16,
            is_emoji=True,
        )
        self.assertEqual(
            man["sources"]["trigger-emoji-tw.tsv"],
            btt.file_digest_entry(tw_raw, len(tw_entries), tw_lines),
        )
        # Every TW overlay key must appear identically in shipped trigger-emoji.tsv
        for k, vals in tw_entries.items():
            self.assertEqual(parsed["trigger-emoji.tsv"].get(k), vals, f"TW overlay priority mismatch for {k!r}")

        # Required key spot-checks across all three shipped tables
        self.assertEqual(parsed["trigger-emoji.tsv"]["笑死"], ["🤣", "😂"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["哭笑"], ["😂", "🤣"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["加油"], ["💪"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["融化"], ["🫠"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["苦笑"], ["🥲"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["問號"], ["❓"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["愛心"], ["❤️"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["早安"], ["☀️"])
        self.assertEqual(parsed["trigger-emoji.tsv"]["咖啡"], ["☕"])

        self.assertEqual(parsed["trigger-punct.tsv"]["逗號"], ["，"])
        self.assertEqual(parsed["trigger-punct.tsv"]["頓號"], ["、"])
        self.assertEqual(parsed["trigger-punct.tsv"]["句號"], ["。"])
        self.assertEqual(parsed["trigger-punct.tsv"]["問號"], ["？"])
        self.assertEqual(parsed["trigger-punct.tsv"]["破折號"], ["——"])
        self.assertEqual(parsed["trigger-punct.tsv"]["刪節號"], ["……"])

        self.assertEqual(parsed["trigger-kaomoji.tsv"]["哭哭"], ["(´;ω;`)", "QAQ"])
        self.assertEqual(parsed["trigger-kaomoji.tsv"]["崩潰"], ["orz", "(╯°□°）╯︵ ┻━┻"])
        self.assertEqual(parsed["trigger-kaomoji.tsv"]["無奈"], ["¯\\_(ツ)_/¯", "(´-ι_-｀)"])

        # LICENSES/Unicode-3.0.txt exists and matches pinned Unicode CLDR release-49 LICENSE
        lic_path = os.path.join(ROOT, "LICENSES", "Unicode-3.0.txt")
        self.assertTrue(os.path.isfile(lic_path), "missing LICENSES/Unicode-3.0.txt")
        with open(lic_path, "rb") as f:
            lic_sha = hashlib.sha256(f.read()).hexdigest()
        self.assertEqual(lic_sha, PINNED_UNICODE_LICENSE_SHA256)


if __name__ == "__main__":
    unittest.main()
