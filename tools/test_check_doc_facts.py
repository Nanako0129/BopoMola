"""tools/check_doc_facts.py: a change in any one place is refused, and a complete one passes (docs/spec/release-and-ci.md §6).

The cases run on test_check_doc_facts.txt, the lines of the documentation that the tool looks at, as they once were. It is not kept
current. A pull request that only updates documentation does not run this file, so a case on the documentation itself could be broken
there and found by the next one. Whoever changes a pattern of the tool changes the sentence in the sample with it.
"""

import contextlib
import io
import json
import pathlib
import re
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import check_doc_facts  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parent.parent
SAMPLE = pathlib.Path(__file__).with_suffix(".txt")
INDEX, HOW, UPDATES, README, ENGLISH = "site/index.html", "site/how.html", "site/updates.html", "README.md", "README.en.md"
SCRIPT, BENCH, KPI = "site/proof.js", "site/data/bench.json", "site/data/kpi.json"
DISTROS = "packaging/linux/distros.json"
APP = "scripts/build-app.sh"


class DocFactsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        cls.root = pathlib.Path(folder.name)
        for part in re.split(r"^=== ", SAMPLE.read_text(encoding="utf-8"), flags=re.M)[1:]:
            name, _, text = part.partition("\n")
            (cls.root / name).parent.mkdir(parents=True, exist_ok=True)
            (cls.root / name).write_text(text, encoding="utf-8")
        cls.clean = check_doc_facts.Facts(cls.root)
        cls.errors = cls.clean.check()
        cls.texts = cls.clean.texts

    def check(self, changed: dict) -> list[str]:
        """The errors with the texts of some files replaced."""
        facts = check_doc_facts.Facts(self.root)
        facts.texts = {**self.texts, **changed}
        return facts.check()

    def replaced(self, rel: str, old: str, new: str, count: int = 1) -> list[str]:
        self.assertGreaterEqual(self.texts[rel].count(old), 1, f"{rel} has {old!r}")
        return self.check({rel: self.texts[rel].replace(old, new, count)})

    def refused(self, errors: list[str], fragment: str) -> None:
        self.assertTrue(any(fragment in e for e in errors), f"{fragment!r} is not in {errors}")

    def with_values(self, new: dict, files: tuple = ()) -> dict:
        """The texts with new[value] wherever the tool compares a value and it is one of `new`."""
        changed = {}
        for rel, spans in self.clean.values.items():
            text = self.texts[rel]
            for start, end in sorted(set(spans), reverse=True):
                if text[start:end] in new and (not files or rel in files):
                    text = text[:start] + new[text[start:end]] + text[end:]
            if text != self.texts[rel]:
                changed[rel] = text
        return changed

    def test_the_sample_and_the_repository(self) -> None:
        self.assertEqual(self.errors, [])
        self.assertEqual(check_doc_facts.Facts(ROOT).check(), [], "what ci.yml's `changes` job finds too")

    def test_exit_status(self) -> None:
        with contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(check_doc_facts.main([str(self.root)]), 0)
            self.assertEqual(check_doc_facts.main([str(self.root / "docs")]), 1)
        self.assertIn(self.clean.version, out.getvalue())
        self.assertIn("site/index.html: missing or empty", err.getvalue())

    # ---- One place forgotten ----

    def test_every_value_that_is_compared(self) -> None:
        checked = {}
        for rel, spans in self.clean.values.items():
            text = self.texts[rel]
            for start, end in sorted(set(spans)):
                other = text[: end - 1] + ("7" if text[end - 1] != "7" else "3") + text[end:]
                with self.subTest(f"{rel}: {text[max(0, start - 30) : end + 10]!r}"):
                    self.assertNotEqual(self.check({rel: other}), [])
                checked[rel] = checked.get(rel, 0) + 1
        self.assertGreaterEqual(len(checked), 14, checked)
        self.assertGreater(min(checked[README], checked[ENGLISH]), 30, "the sentences and the tables")
        self.assertEqual(checked[SCRIPT], 3 + 4 * 8 + 4 + 6 + 5, "a version for each platform; both settings of two platforms, and Linux with one; the 6 delays; the version, two counts and two peaks of the long run")

    def test_what_how_html_repeats_of_its_own_tables(self) -> None:
        for pattern in (r"私有提交量仍約 (\d+) MiB", r"（合計 <strong>([\d.]+)", r"下圖與下表是 (v[\d.]+)", r"(v[\d.]+) 預設<strong>記憶體優先", r"量測方法：(v[\d.]+)", r'">(\d+)%</div>'):
            m = re.search(pattern, self.texts[HOW])
            with self.subTest(pattern):
                self.assertNotEqual(self.check({HOW: self.texts[HOW][: m.start(1)] + "v99" + self.texts[HOW][m.end(1) :]}), [])
                self.assertIn(m.span(1), self.clean.values[HOW])

    def test_a_place_that_is_gone_or_reworded(self) -> None:
        for rel, old, new in (
            ("site/privacy.html", "這頁寫善解（", "這頁說明善解（"),
            (README, "停手 100 秒後 RSS 約", "停手後 RSS 約"),
            (ENGLISH, "### Memory Breakdown (", "### Memory ("),
            (HOW, '<h3 id="memory">記憶體組成（', '<h3 id="memory">引擎記憶體（'),
            (HOW, "macOS 真 App）</h3>", "macOS）</h3>"),
            (HOW, "同條件下", "這次"),
            ("site/data.css", ".mem-w-bi {", ".mem-w-bigram {"),
            ("site/try.html", "佔用約", "用掉約"),
            (check_doc_facts.INSTALL, "打完字當下工作集約", "工作集約"),
            (README, "badge/Linux-", "badge/linux-"),
        ):
            with self.subTest(f"{rel}: {old}"):
                self.assertNotEqual(self.replaced(rel, old, new), [])
        self.refused(self.check({"site/try.html": self.texts["site/try.html"] + f"<p>下載 {self.clean.version}</p>"}), "is there 2 times, expected 1")

    def test_a_missing_file(self) -> None:
        for rel in (HOW, ENGLISH, DISTROS, UPDATES, "site/data.css"):
            with self.subTest(rel):
                self.assertNotEqual(self.check({rel: ""}), [])

    def test_new_places_have_to_be_listed(self) -> None:
        version = self.clean.version
        for rel, line, wrong in (
            ("site/faq.html", f"<p>目前是 {version}。</p>", True),
            ("site/home.js", f'var x = "善解 {version[1:]}";', True),
            (README, f"最新版是 {version}。", True),
            (README, "平常約用 `123 MiB`。", True),
            (INDEX, "<p>約 <strong>93</strong> MB</p>", True),
            (INDEX, "<i>93.1<br>MiB</i>", True),
            (SCRIPT, f'var LATER = "{version} 發版後填入";', True),
            ("site/faq.html", "<p>平常約用 123 MiB。</p>", True),
            ("site/guide.html", "<p>大約 123 MB 記憶體</p>", True),
            (HOW, "<p>平常約用 123 MiB。</p>", True),
            ("site/faq.html", f"<p>{version} 起可以這樣做；v0.1.0 → {version} 沒有變；在 {version} 已修正，從 {version} 開始。</p>", False),
            (ENGLISH, f"Since {version} this works; fixed in {version}.", False),
            ("site/faq.html", f"<p>{version}1 和 {version}.1 是別的版本。</p>", False),
            ("site/install.html", "<p>安裝檔約 140 MB。</p>", False),
            ("site/faq.html", f"<p>新聞集在 {version} 用滿 8 次。</p>", False),
            ("site/faq.html", "<p>安裝後約占 380 MB 磁碟空間。</p>", False),
            ("site/faq.html", f"<p>目前最新版在 {version}</p>", True),
            ("site/faq.html", f"<p>最新發佈的 {version} 已通過公證</p>", True),
            ("site/faq.html", f"<p>安裝善解 {version} 之後就能試打</p>", True),
            (README, "下載後打字中約 `123 MiB` 記憶體", True),
            ("site/wasm/shanjie-wasm-adapter.js", "// 約 123 MiB", True),
            ("site/benchmark.html", f"<th>善解 {version}</th><title>善解 {version}（無語意校正）：1／2</title>", False),
            ("site/benchmark.html", f"<p>目前最新版是 {version}</p>", True),
            ("site/benchmark.html", f"<p>善解最新發佈的版本，{version}</p>", True),
            ("site/engine-data.js", f'"version": "{version[1:]}-cli-2ff55dcc",', False),
            (README, f"錄影在上面，善解輸入法 {version} 可以免費使用。", True),
            (ENGLISH, f"Before {version} it was off. As of {version} it is on.", False),
            (ENGLISH, f"The latest version is {version}.", True),
            (README, f"{version} 加入這個設定；{version} 之前沒有。", False),
            (README, f"[說明](https://github.com/x/y/releases/tag/{version})", False),
            (README, f"[下載最新版](https://github.com/x/y/releases/tag/{version})", True),
            (ENGLISH, f"[Download the latest](https://github.com/x/y/releases/tag/{version})", True),
            ("site/install.html", f'<a class="btn" href="https://github.com/x/y/releases/tag/{version}">下載最新版</a>', True),
            ("site/faq.html", f"<p>裝好 {version} 之後就能用；更新到 {version} 之後也是。</p>", True),
            (ENGLISH, f"After {version} is installed, open it.", True),
            ("site/privacy.html", "<p>紀錄檔最多 5 MB。</p>", False),
            ("site/privacy.html", "<p>紀錄檔很小，記憶體約 5 MB。</p>", True),
            ("site/privacy.html", "<p>紀錄檔很小，常駐程序約 40 MB</p>", True),
            *((rel, template.replace("{}", version), False) for rel, template in check_doc_facts.RECORDED),
        ):
            with self.subTest(f"{rel}: {line}"):
                errors = self.check({rel: self.texts[rel] + line + "\n"})
                self.assertEqual([bool(errors), all("tools/check_doc_facts.py" in e for e in errors)], [wrong, True], errors)

    # ---- A complete update ----

    def test_a_new_version(self) -> None:
        """The version everywhere, a new column in the table of accuracy, the memory not measured again; then without one file at a time."""
        old, new = self.clean.version, "v99.8.7"
        changed = self.with_values({old: new, old[1:]: new[1:]})
        changed[HOW] = re.sub(rf'(<th class="num">){re.escape(old)}(</th></tr></thead>)', rf"\g<1>{old}</th>\g<1>{new}\2", changed[HOW])
        without = changed[HOW]
        changed[HOW] = re.sub(r"(<tr><td>新聞（.*)(<td class=\"num\">[\d.]+%（\d+）</td>)(</tr>)", r"\1\2\2\3", without)
        changed |= {rel: self.texts[rel].replace(f'"{old}"', f'"{new}"') for rel in (BENCH, KPI)}  # the results of the new version
        changed["site/benchmark.html"] = self.texts["site/benchmark.html"].replace(f"善解 {old}", f"善解 {new}")
        changed[SCRIPT] = changed.get(SCRIPT, self.texts[SCRIPT]).replace(f"善解 {old}", f"善解 {new}")
        self.assertEqual(self.check(changed), [])
        self.assertGreater(len(changed), 8)
        self.refused(self.check({**changed, HOW: without}), "the news half of the held-out table has no result of v99.8.7")
        for rel in changed:
            self.assertNotEqual(self.check({k: v for k, v in changed.items() if k != rel}), [], rel)

    def test_memory_measured_on_the_current_version(self) -> None:
        """What every release that measures again looks like: the same tables, headed by the current version."""
        current = self.clean.version
        for measured in {self.clean.memory, self.clean.breakdown} - {current}:
            changed = self.with_values({measured: current}, (README, ENGLISH, INDEX, SCRIPT, "site/benchmark.html"))
            changed[HOW] = self.texts[HOW]
            for start, end in sorted(self.clean.covered[HOW], key=lambda s: s[0] - s[1])[:1]:  # the tables and their notes
                part = self.texts[HOW][start:end].replace(measured, current)
                changed[HOW] = self.texts[HOW][:start] + part + self.texts[HOW][end:]
            self.assertEqual(self.check(changed), [])

    def test_a_new_figure(self) -> None:
        """One stage of the breakdown measured a little higher, everywhere, and then forgotten in one file at a time."""
        body = self.texts[HOW][self.texts[HOW].index('<h3 id="memory">') :]
        table = re.findall(r'<td class="num">(\d+\.\d)</td><td class="num">(\d+\.\d)%</td>', body)
        total = float(re.search(r"<strong>(\d+\.\d)</strong></td>", body[body.index("<h4>") :])[1])
        self.assertEqual(len(table), 5)
        in_how = [self.texts[HOW][slice(*s)] for s in set(self.clean.values[HOW])]
        tried = 0
        for added, share in table:
            more = f"{float(added) + 0.1:.1f}"
            part = f"{float(more) / total * 100:.1f}"
            if (in_how.count(added), in_how.count(share)) != (3, 3) or check_doc_facts.about([part]) != check_doc_facts.about([share]):
                continue  # some other figure is the same and would change with it, or the label of the bar would
            tried += 1
            changed = self.with_values({added: more, share: part}, (HOW, README, ENGLISH, "site/data.css"))
            row = '<td class="num">{}</td><td class="num">{}%</td>'
            changed[HOW] = changed[HOW].replace(row.format(added, share), row.format(more, part))
            self.assertEqual(self.check(changed), [], f"{added} → {more}")
            self.assertEqual(len(changed), 4)
            for rel in changed:
                self.assertNotEqual(self.check({k: v for k, v in changed.items() if k != rel}), [], f"{added} → {more}, not in {rel}")
        self.assertGreater(tried, 1)

    def test_the_memory_tables_themselves(self) -> None:
        how = self.texts[HOW]
        body = how[how.index("<h4>核心引擎的組成</h4>") :]
        total = re.search(r"<strong>(\d+\.\d)</strong></td>", body)[1]
        largest = max(re.findall(r'<td class="num">(\d+\.\d)</td><td class="num">(\d+\.\d)%', body), key=lambda r: float(r[0]))
        everywhere = lambda old, new: {**self.with_values({old: new}), HOW: self.with_values({old: new}).get(HOW, how).replace(old, new)}  # noqa: E731
        self.refused(self.check(everywhere(total, f"{float(total) + 9:.1f}")), "do not add up")
        self.refused(self.check(everywhere(largest[1], f"{float(largest[1]) + 9:.1f}")), "which is not")
        self.refused(self.replaced(README, "\n| **合計** |", "\n| 又一列 | 無 | `0.0` | `0.0%` |\n| **合計** |"), "the memory breakdown has 7 rows")
        self.refused(self.replaced(HOW, "（合計 <strong>", "（合計 <strong>1"), "should be")
        engine, shell, whole = re.findall(r'<td class="num">(?:<strong>)?(\d+\.\d)(?:</strong>)?</td><td', how[how.index('<h3 id="memory">') :])[:3]
        for old in (shell, whole):
            self.refused(self.check(self.with_values({old: f"{float(old) + 9:.1f}"}, (README, ENGLISH)) | {HOW: how.replace(f"{old}<", f"{float(old) + 9:.1f}<")}), "right after typing the engine and the shell are")
        self.refused(self.replaced(README, f"| `{shell}` |", f"| `{float(shell) + 9:.1f}` |"), "README.md: the first table of the memory breakdown has")
        near = f"{float(shell) + 0.1:.1f}"  # what rounding may leave
        self.assertEqual(self.check(self.with_values({shell: near}, (README, ENGLISH)) | {HOW: how.replace(f'<td class="num">{shell}</td><td', f'<td class="num">{near}</td><td', 1)}), [])
        more = f"{float(shell) + 0.2:.1f}"
        self.refused(self.check(self.with_values({shell: more}, (README, ENGLISH)) | {HOW: how.replace(f'<td class="num">{shell}</td><td', f'<td class="num">{more}</td><td', 1)}), "right after typing the engine and the shell are")
        for rel, cell in ((README, "| **核心引擎** | "), (ENGLISH, "| **Core engine** | ")):
            title = re.search(r"^### .*\(?（?v[\d.]+[)）]\n", self.texts[rel][: self.texts[rel].index(cell)], re.M)
            self.refused(self.replaced(rel, title[0], title[0] + "\n整個程序約 99.9 MiB。\n"), "nothing compares it with")
            for more in ("187.8 MiB ", "187 MiB ", "v1.3.2 "):
                self.refused(self.replaced(rel, cell, cell + more), f"{rel}: the first table of the memory breakdown has")
            for wrong in (f"{shell}9", f"-{shell}"):
                self.refused(self.replaced(rel, f"| `{shell}` |", f"| `{wrong}` |"), f"{rel}: the first table of the memory breakdown has")
        self.refused(self.check(everywhere(engine, f"{float(engine) - 0.4:.1f}") | {HOW: how.replace(f'<td class="num">{engine}</td><td', f'<td class="num">{float(engine) - 0.4:.1f}</td><td', 1).replace(f'<td class="num">{shell}</td><td', f'<td class="num">{float(shell) + 0.4:.1f}</td><td', 1)}), "its stages add up to")
        last = re.search(rf"{check_doc_facts.VERSION}(?=</th></tr></thead>)", how)
        self.refused(self.check({HOW: how[: last.start()] + "v0.0.1" + how[last.end() :]}), "the last column of the held-out table")

    def test_the_long_run(self) -> None:
        self.refused(self.replaced(HOW, "4,800（84.2%）", "4,810（84.2%）"), "not a count of 5,700 with its share")
        errors = self.replaced(HOW, "72.5 MiB", "72.6 MiB")
        self.refused(errors, "README.md:")
        self.refused(errors, "README.en.md:")
        self.refused(self.replaced(HOW, "150.5 MiB</td>", "150.5</td>"), "not two peaks in MiB")
        self.refused(self.replaced(HOW, '<td class="num">150.5 MiB</td>', ""), "should begin with the version of its heading")
        self.refused(self.replaced(HOW, "題庫（v1.3.1", "題庫（v1.3.0"), "should begin with the version of its heading")
        for old, new, said in (
            ('PKV="v1.3.1"', 'PKV="v1.3.0"', "should be 'var PKV="),
            ("PKM=[150.5,72.5]", "PKM=[72.5,150.5]", "should be 'PKM="),
            ('["全部 19 類",4800,', '["全部 19 類",4801,', "should be"),
            ('["帶前文",4900,', '["帶前文",4800,', "should be"),
            ('["真實 4 類",1000,1200]', '["真實 4 類",1001,1200]', "the 19 classes add up to 1000 and 3800"),
            ('["新聞公告","300 句，書面",250]', '["新聞公告","300 句，書面",251]', "the 19 classes add up to 1001 and 3800"),
            (',["地理旅遊","300 句，書面",240]', "", "the 19 classes add up to 1000 and 3560"),
        ):
            with self.subTest(new):
                self.refused(self.replaced(SCRIPT, old, new), said)

    def test_pk5_all_columns_and_site_assets(self) -> None:
        # 5-column PK5 and 19-class matrix consistency (all columns, not just column 0).
        base = self.texts[SCRIPT]
        multi = base.replace(
            'var PK=[["全部 19 類",4800,5700],["真實 4 類",1000,1200],["生成 15 類",3800,4500],["帶前文",4900,5700]],PKM=[150.5,72.5];',
            'var PK=[["全部 19 類",4800,5700],["真實 4 類",1000,1200],["生成 15 類",3800,4500],["帶前文",4900,5700]],PKM=[150.5,72.5];\n'
            'var PK5=[[4800,3800],[1000,800],[3800,3000],[4900,3900]];',
        )
        multi = re.sub(r'(\["[^"]+","300 句，(?:書面|聊天)",)(\d+)(\])', lambda m: f"{m[1]}{m[2]},200{m[3]}", multi)
        self.assertEqual(self.check({SCRIPT: multi}), [])
        self.refused(self.check({SCRIPT: multi.replace("[4800,3800]", "[4800,3801]")}), "PK5 column 1")
        self.refused(self.check({SCRIPT: multi.replace('250,200]', '250,199]', 1)}), "PK5 column 1")
        # Stale placeholder guard on site/proof.js.
        self.refused(self.check({SCRIPT: base + '\n// 待填\n'}), "stale placeholder")
        # Subpage site.css?v=N and OG consistency.
        self.refused(
            self.check({
                "site/faq.html": self.texts["site/faq.html"] + '\n<link rel="stylesheet" href="/site.css?v=5">\n',
                "site/guide.html": self.texts["site/guide.html"] + '\n<link rel="stylesheet" href="/site.css?v=6">\n',
            }),
            "site/site.css cache-bust versions differ",
        )
        self.refused(
            self.check({
                "site/faq.html": self.texts["site/faq.html"] + '\n<meta property="og:image" content="https://bopomola.dev/og.png?v=6">\n',
                "site/guide.html": self.texts["site/guide.html"] + '\n<meta property="og:image" content="https://bopomola.dev/og.png?v=7">\n',
            }),
            "og:image versions differ",
        )
        self.refused(
            self.check({
                "site/faq.html": self.texts["site/faq.html"]
                + '\n<meta property="og:image" content="https://bopomola.dev/og.png?v=7">\n'
                + '<meta name="twitter:image" content="https://bopomola.dev/og.png?v=6">\n',
            }),
            "twitter:image",
        )
        self.refused(
            self.check({
                "site/faq.html": self.texts["site/faq.html"]
                + '\n<meta property="og:image" content="https://bopomola.dev/og.png?v=7">\n'
                + '<meta property="og:image:alt" content="alt A">\n',
                "site/guide.html": self.texts["site/guide.html"]
                + '\n<meta property="og:image" content="https://bopomola.dev/og.png?v=7">\n'
                + '<meta property="og:image:alt" content="alt B">\n',
            }),
            "og:image:alt text differs",
        )

    def test_the_speed_table(self) -> None:
        how = self.texts[HOW]
        for old, new in (("0.02／0.98 ms", "0.02／0.97 ms"), ("1.95／7.88／15.08 ms", "1.95／7.89／15.08 ms"), ('id="speed">速度（v1.3.1', 'id="speed">速度（v1.3.0')):
            with self.subTest(new):
                changed = how.replace(old, new) if "速度" not in old else how.replace(old, new).replace("<tr><td>v1.3.1（預設：記憶體優先）</td><td class=\"num\">0.02", "<tr><td>v1.3.0（預設：記憶體優先）</td><td class=\"num\">0.02")
                errors = self.check({HOW: changed})
                self.refused(errors, "README.md:")
                self.refused(errors, "README.en.md:")
        self.refused(self.replaced(HOW, "1.95／7.88／15.08 ms", "1.95／7.88 ms"), "the first row of the speed table should be")
        first = how.index("<tr>", how.index('<h3 id="speed">'))
        self.refused(self.check({HOW: how[:first] + how[first:].replace("（預設：記憶體優先）", "（開「速度優先」）", 1)}), "the first row of the speed table should be")
        self.refused(self.replaced(HOW, "0.02／0.43 ms", "0.02／0.44 ms"), "site/proof.js:")
        self.refused(self.replaced(HOW, "1.26／1.27 ms", "1.25／1.27 ms"), "site/proof.js:")
        self.refused(self.replaced(HOW, "1.55／1.54 ms", "1.56／1.54 ms"), "site/proof.js:")
        self.refused(self.replaced(HOW, "15.2／14.7 ms", "15.3／14.7 ms"), "site/proof.js:")
        for old, new in (('"p95_us": 1486.6', '"p95_us": 1586.6'), ('"rerank_p50_ms": 11.946', '"rerank_p50_ms": 12.946'), ('"rerank_p95_ms": 22.04', '"rerank_p95_ms": 23.04')):
            self.refused(self.replaced(BENCH, old, new), "site/index.html:")
        self.refused(self.replaced(BENCH, '"rerank_p50_ms"', '"rerank"'), "no speed of")
        for old, new in (("0.02／0.98 ms", "0.02／-0.98 ms"), ("0.02／0.98 ms", "0.02／0.98 s"), ("1.95／7.88／15.08 ms", "1.95／7.88／15.08")):
            self.refused(self.replaced(HOW, old, new), "the first row of the speed table should be")
        self.refused(self.replaced(HOW, "0.02／0.43 ms", "0.02／-0.43 ms"), "the speed table should have one row for")
        fast = re.search(r"（開「速度優先」）</td><td class=\"num\">[^<]*</td><td class=\"num\">([^<]*) ms</td>", how[first:])
        self.refused(self.check({HOW: how[: first + fast.end(1)] + how[first + fast.end(1) + 3 :]}), "in the speed table, not p50／p95 and p50／p95／p99 in ms")
        data = json.loads(self.texts[BENCH])
        failed = {"version": self.clean.accuracy, "failed": True}  # and then measured again
        self.assertEqual(self.check({BENCH: json.dumps({**data, "suite_v2": [failed, *data["suite_v2"]]}, ensure_ascii=False)}), [])
        self.refused(self.check({BENCH: json.dumps({**data, "suite_v2": [*data["suite_v2"], failed]}, ensure_ascii=False)}), "no speed of")

    def test_tables_of_another_shape(self) -> None:
        how = self.texts[HOW]
        start = how.index("，Windows）</h3>")
        row = how.index("</tr>", how.index("<tbody>", start))
        breakdown = how.index("<tbody>", how.index("<h4>核心引擎的組成</h4>"))
        cell = re.compile(r"<td[^>]*>(\d+\.\d)</td>").search(how, breakdown)
        for text in (how[:row] + "<td>1.0</td>" + how[row:], how[: cell.start(1)] + "約 " + how[cell.start(1) :]):
            self.refused(self.check({HOW: text}), "has other columns or cells than tools/check_doc_facts.py reads")
        self.refused(self.replaced(HOW, "<tr><td>介面與平台外殼</td>", "<tr><td>介面</td>"), "the first table of the memory breakdown should be")

    def test_platforms_measured_on_different_versions(self) -> None:
        """Every platform names its own version: a table of a newer one is right as soon as the places that repeat it name it too."""
        heading = re.search(r"<h3>記憶體（(v[\d.]+)，[\d-]+，Windows）</h3>.*?</table>", self.texts[HOW], re.S)
        old, new = heading[1], "v99.8.7"
        changed = {HOW: self.texts[HOW].replace(heading[0], heading[0].replace(old, new))}
        self.refused(self.check(changed), f"should be 'Windows（{new} 實測）")
        for rel, before, after in (
            (README, f"Windows（{old} 實測）", f"Windows（{new} 實測）"),
            (ENGLISH, f"On Windows ({old})", f"On Windows ({new})"),
            (check_doc_facts.INSTALL, f"（{old} 實測）", f"（{new} 實測）"),
            (INDEX, f"MiB（{old}）</span><span>Linux", f"MiB（{new}）</span><span>Linux"),
            (INDEX, f"Windows 是 {old} MSI", f"Windows 是 {new} MSI"),
            (SCRIPT, f'"n":"Windows","v":"{old}"', f'"n":"Windows","v":"{new}"'),
        ):
            text = changed.get(rel, self.texts[rel])
            self.assertEqual(text.count(before), 1, f"{rel}: {before}")
            changed[rel] = text.replace(before, after)
        self.assertEqual(self.check(changed), [])

    def test_an_older_version_in_the_macos_table(self) -> None:
        """A row for an older version is no error; a second row for one setting of the current version is."""
        rows = re.search(r"<h3>記憶體（v[\d.]+，[\d-]+，macOS 真 App）.*?</table>", self.texts[HOW], re.S)[0]
        first = re.search(r"<tr><td>v.*?</tr>", rows)[0]
        older = re.sub(r"<td>v[\d.]+[^<]*", "<td>v0.0.1（預設）", first)
        self.assertEqual(self.check({HOW: self.texts[HOW].replace(rows, rows.replace("</tbody>", older + "</tbody>"))}), [])
        self.refused(self.check({HOW: self.texts[HOW].replace(rows, rows.replace("</tbody>", first + "</tbody>"))}), "has 2 rows for one setting")

    def test_the_other_input_methods_on_the_homepage(self) -> None:
        for rel, old, new in (
            (SCRIPT, "[285,74,161,185,201]", "[295,74,161,185,201]"),
            (SCRIPT, '["打字測驗",76]', '["打字測驗",77]'),
            (SCRIPT, '["開發集",302],["打字測驗",76]', '["打字測驗",302],["開發集",76]'),
            ("site/benchmark.html", "分類難題集 hard-1 書面（345 列）", "分類難題集 hard-1 書面（346 列）"),
            (SCRIPT, '["蘋果注音",', '["蘋果的注音",'),
            ("site/benchmark.html", "<title>蘋果注音：256／302", "<title>蘋果注音：257／302"),
        ):
            with self.subTest(new):
                self.refused(self.replaced(rel, old, new), "site/proof.js: ")
        self.refused(self.replaced(SCRIPT, "var IME=", "var ALL="), "SETS and IME are not the lists")

    def test_the_order_of_the_platforms(self) -> None:
        lines = self.texts[SCRIPT].split("\n")
        i = next(n for n, line in enumerate(lines) if line.startswith('{"n":"macOS"'))
        lines[i], lines[i + 1] = lines[i + 1], lines[i]
        self.refused(self.check({SCRIPT: "\n".join(lines)}), "the platforms of MEMORY are ['Windows', 'macOS', 'Linux']")

    def test_a_failed_cell_of_a_version_the_homepage_does_not_name(self) -> None:
        data = json.loads(self.texts[BENCH])
        for row in ({"accuracy": {"user-reported/chat": {"failed": True}}}, {"failed": True}):
            with self.subTest(row):
                suite = [data["suite_v2"][0], {"version": "v0.4.5", **row}, *data["suite_v2"][1:]]
                self.assertEqual(self.check({BENCH: json.dumps({**data, "suite_v2": suite}, ensure_ascii=False)}), [])
        first, before, last = data["suite_v2"]
        skipped = {INDEX: self.texts[INDEX].replace(f"到 {before['version']} 剩 8 句", f"到 {first['version']} 剩 63 句")}
        for row in ({"accuracy": {"user-reported/chat": {"failed": True}}}, {"failed": True}):  # the one before the newest: the page names the one before that
            with self.subTest(before=row):
                suite = [first, {"version": before["version"], **row}, last]
                self.assertEqual(self.check({BENCH: json.dumps({**data, "suite_v2": suite}, ensure_ascii=False), **skipped}), [])
        self.refused(self.check({BENCH: json.dumps({**data, "suite_v2": [last]}, ensure_ascii=False)}), "not the data this check knows")
        suite = [*data["suite_v2"][:-1], {"version": data["suite_v2"][-1]["version"], "failed": True}]
        self.refused(self.check({BENCH: json.dumps({**data, "suite_v2": suite}, ensure_ascii=False)}), "site/data: ")

    def test_the_order_of_the_versions_in_the_data(self) -> None:
        """An old version measured again under a later file name, or v1.10.0 filed before v1.2.0, changes neither the first nor the newest."""
        data = json.loads(self.texts[BENCH])
        self.assertEqual(self.check({BENCH: json.dumps({**data, "suite_v2": data["suite_v2"][::-1]}, ensure_ascii=False)}), [])
        old = self.clean.accuracy
        ten = {rel: self.texts[rel].replace(f'"{old}"', '"v1.10.0"') for rel in (BENCH, KPI)}
        self.refused(self.check(ten), "site/data/bench.json: the newest version is v1.10.0")

    def test_the_results_on_the_homepage(self) -> None:
        for rel, old, new in (
            (BENCH, '"top1": 73', '"top1": 74'),
            (BENCH, '"top1": 72', '"top1": 71'),
            (BENCH, '"top1": 17', '"top1": 18'),
            (KPI, '"picks_per100": 0.7', '"picks_per100": 0.71'),
            (KPI, '"top1": 131', '"top1": 132'),
            (HOW, "92.0%（138）</td></tr>", "92.7%（139）</td></tr>"),
        ):
            with self.subTest(f"{rel}: {new}"):
                self.refused(self.replaced(rel, old, new), "site/index.html:")
        for rel in (BENCH, KPI):
            self.refused(self.replaced(rel, f'"{self.clean.accuracy}"', '"v99.8.7"'), "the newest version is v99.8.7")
            self.refused(self.check({rel: "{}"}), "not the data this check knows")

    # ---- Platforms ----

    def test_linux(self) -> None:
        distros = json.loads(self.texts[DISTROS])
        text = lambda change: json.dumps(change)  # noqa: E731
        fedora = max((d for d in distros if d["distro"].startswith("fedora-")), key=lambda d: d["distro"])
        listed = re.search(r"Fedora ([\d／]+)", self.clean.linux)[1]
        newer = text([*distros, dict(fedora, distro="fedora-99")])
        update = {DISTROS: newer}
        for rel in (README, ENGLISH, INDEX, "site/install.html", "docs/spec/linux.md"):
            for joint in ("／", " / "):
                old = listed.replace("／", joint)
                update[rel] = update.get(rel, self.texts[rel]).replace(f"Fedora {old}", f"Fedora {old}{joint}99")
        paths = f"/rpm/fedora/<{listed.replace('／', '|')}>/"
        spec = update["docs/spec/linux.md"].replace(paths, paths.replace(">", "|99>"))
        update["docs/spec/linux.md"] = spec.replace(f"共 {len(distros)} 個發行版", f"共 {len(distros) + 1} 個發行版")
        self.assertEqual(self.check(update), [], "added everywhere")
        for rel in update:
            with self.subTest(f"all but {rel}"):
                self.assertNotEqual(self.check({k: v for k, v in update.items() if k != rel}), [])
        first = next(d for d in distros if d["distro"].startswith("ubuntu-"))
        for changed in ([d for d in distros if d is not first], [*distros, dict(first, distro="opensuse-16")], [dict(first, suite="other"), *distros[1:]], {}):
            self.assertNotEqual(self.check({DISTROS: text(changed)}), [])
        self.assertNotEqual(self.check({DISTROS: "{"}), [])
        for old, new in ((paths, "/rpm/fedora/<1>/"), (f"DNF（Fedora {listed}", "DNF（Fedora 1"), (f"共 {len(distros)} 個", "共 1 個")):
            self.refused(self.replaced("docs/spec/linux.md", old, new), "docs/spec/linux.md: does not have")
        self.refused(self.check({DISTROS: text([d for d in distros if d["distro"] != "archlinux"])}), "site/try.html:")

    def test_one_line_about_linux(self) -> None:
        full = self.clean.linux
        for rel, count in check_doc_facts.PLATFORM_FILES.items():
            for start in [m.start() for m in re.finditer(re.escape(full), self.texts[rel])]:
                self.assertGreater(count, 0)
                with self.subTest(f"{rel}: {start}"):
                    short = re.sub(r"[\d.]+／", "", full, count=1)
                    self.assertNotEqual(self.check({rel: self.texts[rel][:start] + short + self.texts[rel][start + len(full) :]}), [])
                    none = re.sub(r" [\d.／]+", "", full)
                    self.assertNotEqual(self.check({rel: self.texts[rel][:start] + none + self.texts[rel][start + len(full) :]}), [])
        for line, wrong in (("<h3>Fedora 99（官方 DNF 套件庫）</h3>", True), ("<a>Fedora 99（DNF）</a>", True), ("<p>Fedora 99 的使用者</p>", False)):
            versions = [v for v in re.findall(r"Fedora ([\d／]+)", full)[0].split("／")]
            errors = self.check({"site/try.html": self.texts["site/try.html"] + line.replace("99", versions[0])})
            self.assertEqual(bool(errors), wrong and len(versions) > 1, (line, errors))
        for line in ("<p>Fedora 98／99</p>", "<p>Ubuntu 99.04</p>"):
            self.refused(self.check({"site/try.html": self.texts["site/try.html"] + line}), "but packages are built for")
        for line in ("<p>Ubuntu／Debian、Fedora</p>", "<p>Ubuntu / Debian / Fedora</p>"):
            self.refused(self.check({"site/try.html": self.texts["site/try.html"] + line}), "without Arch")

    def test_the_oldest_macos_and_windows(self) -> None:
        macos = re.search(r"<key>LSMinimumSystemVersion</key><string>(\d+)", self.texts[APP])[1]
        windows = re.search(r"Windows 10 (\d\dH\d)", self.texts["site/try.html"])[1]
        self.assertNotEqual(self.check({APP: self.texts[APP].replace(f"<string>{macos}.0", "<string>99.0")}), [])
        self.refused(self.replaced(APP, f"<string>{macos}.0", "<string>99.0"), "is not the same everywhere")
        for rel in check_doc_facts.PLATFORM_FILES:
            text = self.texts[rel]
            with self.subTest(rel):
                self.refused(self.check({rel: re.sub(rf"(macOS[ -]){macos}\b", r"\g<1>99", text)}), "the app needs macOS")
                self.refused(self.check({rel: text.replace(windows, "99H9")}), "The oldest Windows 10 differs")
                self.assertNotEqual(self.check({rel: re.sub(r"Windows([ -])10", r"Windows\g<1>", text)}), [])
        for line, fragment in (  # one more place, a badge for example
            ('<img src="badge/Windows-10%2099H9%20%2F%2011%20x64">', "The oldest Windows 10 differs"),
            ("需要 Windows 10 99H9 或 Windows 11", "The oldest Windows 10 differs"),
            ('<img src="badge/macOS-99%2B%20Apple%20Silicon">', "the app needs macOS"),
            ("Requires macOS 99 (Name) or later", "the app needs macOS"),
        ):
            with self.subTest(line):
                self.refused(self.check({README: self.texts[README] + line + "\n"}), fragment)

    def test_remarks_about_platforms(self) -> None:
        for line in ("<p>GNOME 桌面（Ubuntu、Fedora）用 IBus。</p>", "<p>macOS 99 以上使用新的外觀。</p>", "<p>Windows 10 99H9 沒有測過。</p>"):
            with self.subTest(line):
                self.assertEqual(self.check({"site/install.html": self.texts["site/install.html"] + line + "\n"}), [])

    # ---- The update page ----

    def test_both_tables_of_contents(self) -> None:
        page = self.texts[UPDATES]
        phone, side = (nav for nav in re.findall(r"<nav\b[^>]*>.*?</nav>", page, re.S) if 'href="#' in nav)
        items = re.findall(rf' *<li><a href="#{check_doc_facts.VERSION}">.*?</li>\n', phone)
        name = re.search(check_doc_facts.VERSION, items[1])[0]
        dated = re.search(rf' *<li><a href="#{name}">.*?</li>\n', side)[0]
        change = lambda *pairs: self.check({UPDATES: self.edited(page, *pairs)})  # noqa: E731
        self.refused(change((phone, phone.replace(items[1], ""))), f"for phones has no {name}")
        self.refused(change((side, side.replace(dated, ""))), f"for wide windows has no {name}")
        self.refused(change((phone, phone.replace(items[1] + items[2], items[2] + items[1]))), "different order")
        self.refused(change((phone, phone.replace(f'"#{name}"', '"#older"'))), f"for phones has no {name}")
        self.refused(change((phone, phone.replace(items[1], "")), (side, side.replace(dated, ""))), "the entries are")
        self.refused(change((phone, "")), "1 tables of contents")
        guide = self.texts["site/guide.html"]
        self.refused(self.check({"site/guide.html": re.sub(r'\s*<li><a href="#[^"]+">.*?</li>', "", guide, count=1)}), "site/guide.html: the table of contents")

    @staticmethod
    def edited(text: str, *pairs: tuple) -> str:
        for old, new in pairs:
            text = text.replace(old, new)
        return text

    def test_registration(self) -> None:
        """Every pull request runs the check, also one that only changes documentation: it is a step of ci.yml's `changes` job."""
        ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        changes = ci.partition("\n  changes:\n")[2]
        changes = changes[: re.search(r"^  [\w-]+:\n", changes, re.M).start()]
        self.assertIn("run: python3 tools/check_doc_facts.py\n", changes)
        for text in (ci, (ROOT / "Makefile").read_text(encoding="utf-8")):
            self.assertIn("python3 -m unittest tools/test_check_doc_facts.py", text)


if __name__ == "__main__":
    unittest.main()
