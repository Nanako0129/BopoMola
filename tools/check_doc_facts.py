#!/usr/bin/env python3
"""Check that the version, the memory figures and the platform lists are the same wherever they are written (docs/spec/release-and-ci.md §6).

    python3 tools/check_doc_facts.py [checkout]      (default: the repository this file is in)

Each fact has one source, and every other place is compared with it:

- the current version: `softwareVersion` in site/index.html;
- the memory of the real app and of the engine, and the breakdown by loading stage: the tables of site/how.html;
- the platforms: packaging/linux/distros.json, and LSMinimumSystemVersion in scripts/build-app.sh;
- the versions of site/updates.html: its entries, for both tables of contents (on the other pages the two are compared with each other).

It fails closed. A place that is listed here but no longer found is an error (reworded: change the pattern with it). So is a current
version or a figure in MiB or MB in a README, a page or a script of the website or docs/windows/install.md that no pattern covers
(new: add the pattern that will keep it right). History may stay ("since v1.3.2", "v1.3.1 → v1.3.2"), and so may the size of a
download or a log file, the version that the benchmark page measured (MEASURED) and the one of a recording (RECORDED). The update page, the roadmap, the paper and project-key are history as a whole; of docs/spec only the platforms of linux.md are
read. Whether the version is the one being released is not asked here.
"""

from __future__ import annotations

import json
import pathlib
import re
import sys

VERSION = r"v\d+\.\d+\.\d+"
NUMBER = r"(v?\d+(?:\.\d+)*)"
PLATFORM_FILES = {"README.md": 2, "README.en.md": 1, "site/index.html": 1, "site/install.html": 1, "site/try.html": 0}  # lines with all of Linux
HISTORY = ("updates.html", "roadmap.html", "paper.html", "project-key.html")  # say what was true of older versions
MEASURED = ("site/benchmark.html", "site/engine-data.js", "site/proof.js")  # `善解 v1.1.0` is the version that was measured there, and stays when a new one is out
FAMILIES = {"ubuntu": "Ubuntu", "debian": "Debian", "fedora": "Fedora", "archlinux": "Arch"}
MEMORY = "site/how.html"
INDEX = "site/index.html"
SCRIPT = "site/proof.js"
UPDATES = "site/updates.html"
INSTALL = "docs/windows/install.md"

# Where the current version is written: (file, the text around it, how many times).
VERSION_PLACES = (
    (INDEX, '"softwareVersion": "{}"', 1),
    (INDEX, "下載 {}<", 2),
    (INDEX, '<a class="recent-ver" href="/updates#{}">', 1),
    (INDEX, "{}</a> <time datetime=", 1),
    ("site/guide.html", '<p class="sub">善解（{}）', 1),
    ("site/start.html", '<p class="sub">剛裝好善解（{}）', 1),
    ("site/privacy.html", "這頁寫善解（{}）", 1),
    ("site/licenses.html", "這頁描述最新發佈的 {}。", 1),
    (MEMORY, "這頁寫最新發佈的 {} 怎麼做", 1),
    (MEMORY, '<p class="sub">{} 隨 App 內附', 1),
    ("site/try.html", "安裝善解輸入法 {}）", 1),
    ("site/try.html", "下載 {}<", 1),
    ("site/engine.js", "安裝善解 {}。", 1),
    ("site/home.js", "安裝善解輸入法 {}）", 1),
    ("site/home.js", "安裝善解輸入法 {}。", 2),
)
# The version that was recorded, or that the examples come from: any version is right, the current one too.
RECORDED = (
    ("README.md", "（錄製版本：善解 {}）"),
    ("README.en.md", "recorded unedited (BopoMola {}) "),
    ("site/try.html", '<span class="sim-mode-tag">善解 {} 組字區</span>'),
    ("site/try.html", " 組讀音，{} 直出）"),
    ("site/home.js", '"善解 {} 組字區"'),
    ("site/engine.js", "// 善解輸入法 {} 網頁試打可抽換引擎層"),
)
# The version whose accuracy the pages show; it has its own heading, because it is measured before the version is out.
ACCURACY_PLACES = (
    (INDEX, "<span>{} 在開發集 302 句</span>", 1),
)


def about(runs: list[str]) -> str:
    """The "about N" of the texts: the mean of the runs, rounded half up."""
    return str(int(sum(map(float, runs)) / len(runs) + 0.5))


def plain(text: str) -> str:
    return re.sub(r"<[^>]*>", "", text)


class Facts:
    def __init__(self, root: pathlib.Path):
        self.root = root
        self.errors: list[str] = []
        self.texts: dict[str, str] = {}
        self.covered: dict[str, list[tuple[int, int]]] = {}  # the parts of a file that a pattern has compared
        self.values: dict[str, list[tuple[int, int]]] = {}  # and in them, the values
        self.compared = False  # the memory of the app with the places that repeat it
        self.version = self.accuracy = self.memory = self.breakdown = ""

    def read(self, rel: str) -> str:
        if rel not in self.texts:
            path = self.root / rel
            self.texts[rel] = path.read_text(encoding="utf-8") if path.is_file() else ""
            if not self.texts[rel].strip():
                self.errors.append(f"{rel}: missing or empty")
        return self.texts[rel]

    def error(self, rel: str, start: int, what: str) -> None:
        self.errors.append(f"{rel}:{self.read(rel).count(chr(10), 0, start) + 1}: {what}")

    def first(self, rel: str, pattern: str, what: str) -> re.Match | None:
        m = re.search(pattern, self.read(rel), re.S)
        if not m:
            self.errors.append(f"{rel}: cannot find {what}; tools/check_doc_facts.py looks for {pattern!r}")
        return m

    def place(self, rel: str, template: str, *want: str, times: int = 1) -> None:
        """`template` is in the file `times` times, each with the values `want` where it has {}."""
        text = self.read(rel)
        found = list(re.finditer(NUMBER.join(map(re.escape, template.split("{}"))), text))
        if len(found) != times:
            self.errors.append(f"{rel}: {template!r} is there {len(found)} times, expected {times} (the sentences are listed in tools/check_doc_facts.py)")
        for m in found:
            self.covered.setdefault(rel, []).append(m.span())
            self.values.setdefault(rel, []).extend(m.span(i + 1) for i in range(len(want)))
            if m.groups() != want:
                self.error(rel, m.start(), f"{self.fill(template, m.groups())!r} should be {self.fill(template, want)!r}")

    @staticmethod
    def fill(template: str, values: tuple) -> str:
        return "".join(part + value for part, value in zip(template.split("{}"), (*values, "")))

    def uncovered(self, rel: str, pattern: str):
        """Matches of `pattern` that lie in no part a pattern has compared."""
        spans = self.covered.get(rel, [])
        for m in re.finditer(pattern, self.read(rel)):
            if not any(start <= m.start() and m.end() <= end for start, end in spans):
                yield m

    # ---- The version ----

    def check_version(self) -> None:
        m = self.first(INDEX, r'"softwareVersion"\s*:\s*"(\d+\.\d+\.\d+)"', "the current version")
        heading = self.first(MEMORY, rf"<h3>開發與回歸用的集合（({VERSION})，", "the version of the accuracy tables")
        if not m or not heading:
            return
        self.version, self.accuracy = f"v{m[1]}", heading[1]
        self.covered.setdefault(MEMORY, []).append(heading.span())
        self.values.setdefault(MEMORY, []).append(heading.span(1))
        for places, version in ((VERSION_PLACES, self.version), (ACCURACY_PLACES, self.accuracy)):
            for rel, template, times in places:
                self.place(rel, template, version[1:] if template[: template.index("{}")].endswith(('"', "BopoMola ")) else version, times=times)
        last = re.findall(rf"<thead><tr><th>半邊</th>.*?({VERSION})</th></tr></thead>", self.read(MEMORY))
        if last != [self.accuracy]:
            self.errors.append(f"{MEMORY}: the last column of the held-out table is {last or 'missing'}, expected {self.accuracy}")

    def read_all(self) -> list[str]:
        """The files that say what is true now."""
        site = self.root / "site"
        pages = [p for p in site.glob("*.html") if p.name not in HISTORY] + list(site.rglob("*.js"))
        return ["README.md", "README.en.md", INSTALL, *sorted(p.relative_to(self.root).as_posix() for p in pages)]

    def check_unlisted_versions(self) -> None:
        for rel, template in RECORDED:
            spans = [m.span() for m in re.finditer(NUMBER.join(map(re.escape, template.split("{}"))), self.read(rel))]
            self.covered.setdefault(rel, []).extend(spans)
        for rel in self.read_all():
            text = self.read(rel)
            for m in self.uncovered(rel, rf"(?<![\w.#])v?{re.escape(self.version[1:])}(?!\w|\.\d)"):
                before, after = text[max(0, m.start() - 80) : m.start()], text[m.end() : m.end() + 12]
                history = re.match(r"\s*(?:起|→|開始|以[前後]|之前|已|新增|加入|修正)", after) or re.search(
                    r"(?:→|[在從自於]|\b(?:from|since|in|until|before|as of))\s*$", before, re.I
                )
                if rel in MEASURED:
                    history = history or before.endswith("善解 ") or re.match(r" 評測程式|-cli-", after)
                if before.endswith("/releases/tag/"):  # a link to what changed, not one to download it
                    line = text[text.rfind("\n", 0, m.start()) + 1 : text.find("\n", m.end())]
                    history = not re.search(r"下載|最新|目前|安裝|download|latest|install", line, re.I)
                if re.search(r"(?:最新|目前|現在|安裝|下載|latest|current)[^。；，]{0,12}$", before, re.I) and not re.match(r"\s*(?:起|→)", after):
                    history = None
                if not history and not re.search(r'<th class="num">$|<a class="recent-ver"[^>]*>$', before):
                    self.error(
                        rel,
                        m.start(),
                        f"{m[0]} is written here, and nothing keeps it current: list the place in tools/check_doc_facts.py, "
                        f"or write it as history ({f'since {self.version}' if rel == 'README.en.md' else f'{self.version} 起'})",
                    )

    # ---- Memory ----

    def table(self, heading: re.Match) -> list[list[str]]:
        """The rows of the first table after a heading, each a list of the cells' texts."""
        body = self.read(MEMORY)[heading.end() :].partition("</table>")[0].partition("<tbody>")[2]
        return [[plain(cell) for cell in re.findall(r"<td[^>]*>(.*?)</td>", row, re.S)] for row in re.findall(r"<tr>(.*?)</tr>", body, re.S)]

    def measured(self, platform: str) -> tuple[str, dict[str, list[list[str]]]]:
        """The version a platform's table is about, and for every version in it the runs of each column (the default setting)."""
        heading = self.first(MEMORY, rf"<h3>記憶體（({VERSION})，\d{{4}}-\d\d-\d\d，{re.escape(platform)}）</h3>", f"the memory table of {platform}")
        rows = {}
        for name, *cells in self.table(heading) if heading else []:
            version = re.match(VERSION, name)
            if version and "速度優先" not in name:
                rows[version[0]] = [re.findall(r"\d+(?:\.\d+)?", cell) for cell in cells]
        if heading and (heading[1] not in rows or not all(all(cells) for cells in rows.values())):
            self.errors.append(f"{MEMORY}: the memory table of {platform} has no complete row for {heading[1]}")
            return "", {}
        return (heading[1], rows) if heading else ("", {})

    def check_app_memory(self) -> None:
        version, mac = self.measured("macOS 真 App")
        others = {name: self.measured(name) for name in ("Windows", "Linux")}
        if not version or not all(v for v, _ in others.values()):
            return
        self.memory = version
        peak, peak_fp, idle, idle_fp = mac[version]
        low, high = (about([run]) for run in (min(idle_fp, key=float), max(idle_fp, key=float)))
        (win_version, win), (lin_version, linux) = others.values()
        win_now, win_private, _, win_idle = map(about, win[win_version])
        lin_now, lin_idle = map(about, linux[lin_version])

        self.place("README.md", "{} 在 macOS 打字中，輸入法程序的整個 RSS 尖峰約 `{} MiB`（活動監視器 `phys_footprint` 約 `{} MiB`）", version, about(peak), about(peak_fp))
        self.place("README.md", "停手 100 秒後 RSS 約 `{} MiB`（`phys_footprint` 約 `{}`–`{} MiB`", about(idle), low, high)
        self.place("README.md", "Windows（{} 實測）的背景程式打完字當下工作集約 `{} MiB`（私有提交約 `{} MiB`），停手後私有提交約 `{} MiB`", win_version, win_now, win_private, win_idle)
        self.place("README.md", "Linux（{} 實測）的引擎程序打字中 RSS 中位數約 `{} MiB`、停手後約 `{} MiB`", lin_version, lin_now, lin_idle)

        self.place("README.en.md", "On {} the whole RSS of the real input-method process on macOS peaks at about **{} MiB** while typing (Activity Monitor `phys_footprint` about **{} MiB**)", version, about(peak), about(peak_fp))
        self.place("README.en.md", "and **{} MiB** RSS 100 seconds after typing stops (`phys_footprint` **{}–{} MiB**", about(idle), low, high)
        self.place("README.en.md", "On Windows ({}) the background process has a working set of about **{} MiB** right after typing (about **{} MiB** private commit) and about **{} MiB** of private commit", win_version, win_now, win_private, win_idle)
        self.place("README.en.md", "On Linux ({}) the engine process RSS has a median of about **{} MiB** while typing and **{} MiB** after it stops", lin_version, lin_now, lin_idle)
        self.place(MEMORY, "私有提交量仍約 {} MiB", win_idle)
        self.compared = True
        self.place(INSTALL, "打完字當下工作集約 {} MiB（私有提交約 {} MiB），停手後私有提交約 {} MiB（{} 實測）", win_now, win_private, win_idle, win_version)

        for name, runs, of in (("macOS", mac[version], version), ("Windows", win[win_version], win_version), ("Linux", linux[lin_version], lin_version)):
            self.place(INDEX, f"<span>{name} {{}} MiB（{{}}）</span>", runs[0][0], of)
        self.place(INDEX, "<b>平裝・記憶體優先</b><i>{}<br>MiB</i>", peak[0])
        self.place(INDEX, "macOS 記憶體為 {} 真 App 打字中的尖峰，Windows 是 {} MSI 背景程式打完第 5 句的快照，Linux 是 {} 引擎打字中的中位數", version, win_version, lin_version)
        self.check_homepage_script()

    def check_long_run(self) -> None:
        """The run of 5,700 sentences: the share of each count, and the peak that both READMEs repeat."""
        heading = self.first(MEMORY, rf'<h3 id="long-run">連續打 5,700 句題庫（({VERSION})，\d{{4}}-\d\d-\d\d，macOS 真 App）</h3>', "the table of the long run")
        rows = self.table(heading) if heading else []
        if not rows or rows[0][0] != heading[1] or any(len(r) != 6 for r in rows):
            self.errors.append(f"{MEMORY}: the table of the long run should begin with the version of its heading and have 6 cells a row")
            return
        for name, *results, footprint, rss in rows:
            for cell in results:
                m = re.fullmatch(r"(\d,\d{3})（(\d+\.\d)%）", cell)
                if not m or f"{int(m[1].replace(',', '')) / 57:.1f}" != m[2]:
                    self.errors.append(f"{MEMORY}: {name} has {cell!r} in the table of the long run, not a count of 5,700 with its share")
            if not all(re.fullmatch(r"\d+\.\d MiB", cell) for cell in (footprint, rss)):
                self.errors.append(f"{MEMORY}: {name} has {footprint!r} and {rss!r} in the table of the long run, not two peaks in MiB")
                return
        peak = rows[0][4].removesuffix(" MiB")
        self.place("README.md", "連續打約 5.3 小時時，`phys_footprint` 的峰值為 `{} MiB`（{}，", peak, heading[1])
        self.place("README.en.md", "of continuous typing, under other conditions, `phys_footprint` peaks at **{} MiB** ({})", peak, heading[1])
        self.place(SCRIPT, 'var PKV="{}";', heading[1])
        self.place(SCRIPT, "PKM=[{},{}]", rows[0][5].removesuffix(" MiB"), peak)
        counts = [rows[0][i].partition("（")[0].replace(",", "") for i in (1, 2)]
        self.place(SCRIPT, '["全部 19 類",{},5700]', counts[0])
        self.place(SCRIPT, '["帶前文",{},5700]', counts[1])
        script = self.read(SCRIPT)
        classes = [int(n) for n in re.findall(r'\["[^"]+","300 句，(?:書面|聊天)",(\d+)', script)]
        parts = [int(n) for n in re.findall(r'\["(?:真實 4 類|生成 15 類)",(\d+),(?:1200|4500)\]', script)]
        if len(classes) != 19 or parts != [sum(classes[:4]), sum(classes[4:])] or str(sum(classes)) != counts[0]:
            self.errors.append(f"{SCRIPT}: the 19 classes add up to {sum(classes[:4])} and {sum(classes[4:])}, PK has {parts}, {MEMORY} has {counts[0]}")
        pk5_m = re.search(r"var PK5=(\[\[.*?\]\]);", script)
        if pk5_m:
            try:
                pk5 = json.loads(pk5_m[1])
            except ValueError as exc:
                self.errors.append(f"{SCRIPT}: PK5 is not valid JSON ({exc})")
                return
            if len(pk5) != 4 or not pk5[0] or any(len(row) != len(pk5[0]) for row in pk5):
                self.errors.append(f"{SCRIPT}: PK5 must have 4 rows of equal width")
                return
            ncols = len(pk5[0])
            expected_col0 = [int(counts[0]), parts[0] if len(parts) == 2 else -1, parts[1] if len(parts) == 2 else -1, int(counts[1])]
            if [row[0] for row in pk5] != expected_col0:
                self.errors.append(f"{SCRIPT}: PK5 column 0 is {[row[0] for row in pk5]}, expected {expected_col0}")
            class_rows = [[int(x) for x in m.split(",")] for m in re.findall(r'\["[^"]+","300 句，(?:書面|聊天)",([\d,]+)\]', script)]
            if len(class_rows) != 19 or any(len(r) != ncols for r in class_rows):
                self.errors.append(f"{SCRIPT}: MX.pk has {len(class_rows)} class rows, expected 19 rows of {ncols} columns")
                return
            for col in range(ncols):
                real4 = sum(r[col] for r in class_rows[:4])
                gen15 = sum(r[col] for r in class_rows[4:])
                if (real4, gen15, real4 + gen15) != (pk5[1][col], pk5[2][col], pk5[0][col]):
                    self.errors.append(
                        f"{SCRIPT}: PK5 column {col} has total={pk5[0][col]} real4={pk5[1][col]} gen15={pk5[2][col]}, "
                        f"but 19 classes sum to {real4 + gen15} ({real4} + {gen15})"
                    )

    def check_speed(self) -> None:
        """The delay per key of both READMEs and the homepage: the p95 of the speed table of how.html; the replay and the rerank: the data of /benchmark."""
        heading = self.first(MEMORY, rf'<h3 id="speed">速度（({VERSION})，\d{{4}}-\d\d-\d\d）</h3>', "the speed table")
        rows = self.table(heading) if heading else []
        row = next(iter(rows), [])
        delays = lambda cell: cell.removesuffix(" ms").split("／") if re.fullmatch(r"\d+\.\d+(?:／\d+\.\d+)+ ms", cell) else []  # noqa: E731
        for name, *delayed in rows:
            if [len(delays(c)) for c in delayed] != [2, 3]:
                self.errors.append(f"{MEMORY}: {name} has {delayed} in the speed table, not p50／p95 and p50／p95／p99 in ms")
        cells = [delays(c) for c in row[1:]]
        if [len(c) for c in cells] != [2, 3] or not re.match(re.escape(heading[1]) + r"（預設：記憶體優先", row[0]):
            self.errors.append(f"{MEMORY}: the first row of the speed table should be the version of its heading, in its default mode, with p50／p95 and p50／p95／p99")
            return
        values = heading[1], cells[0][1], cells[1][1]
        self.place("README.md", "每鍵到組字更新的 p95 為 `{} ms`、到畫面不再變為 `{} ms`（{}，", values[1], values[2], values[0])
        self.place("README.en.md", "the p95 per key is **{} ms** until the composition updates and **{} ms** until the display stops changing ({},", values[1], values[2], values[0])
        fast = [delays(r[1]) for r in rows if r[0].startswith(f"{heading[1]}（開「速度優先」")]
        try:
            replay = {r["version"]: r for r in json.loads(self.read("site/data/bench.json"))["suite_v2"]}[self.accuracy]["speed"]  # the last of a version measured again, as the homepage takes it
            key, *rerank = f"{replay['p95_us'] / 1000:.2f}", f"{replay['rerank_p50_ms']:.1f}", f"{replay['rerank_p95_ms']:.1f}"
        except (ValueError, KeyError, TypeError) as exc:
            self.errors.append(f"site/data/bench.json: no speed of {self.accuracy} ({type(exc).__name__}: {exc})")
            return
        if len(fast) != 1 or len(fast[0]) != 2:
            self.errors.append(f"{MEMORY}: the speed table should have one row for {heading[1]} with 開「速度優先」")
            return
        win_h = self.first(MEMORY, rf"<h4>Windows（({VERSION})，\d{{4}}-\d\d-\d\d，Windows 11 虛擬機）</h4>", "the Windows speed table")
        win_rows = self.table(win_h) if win_h else []
        win_key = next((delays(r[1])[0] for r in win_rows if r and r[0] == "按下到組字出現" and len(delays(r[1])) == 2), None)
        if not win_key:
            self.errors.append(f"{MEMORY}: the Windows speed table should have 按下到組字出現 with two p50 runs in ms")
            return
        lnx_h = self.first(MEMORY, rf"<h4>Linux（({VERSION})，\d{{4}}-\d\d-\d\d，Ubuntu 虛擬機）</h4>", "the Linux speed table")
        lnx_rows = self.table(lnx_h) if lnx_h else []
        lnx_row = next((r for r in lnx_rows if r and lnx_h and r[0] == lnx_h[1] and len(r) == 4), None)
        lnx_cells = [delays(c) for c in lnx_row[1:]] if lnx_row else []
        if [len(c) for c in lnx_cells] != [2, 2, 2]:
            self.errors.append(f"{MEMORY}: the Linux speed table should have {heading[1]} with three p50 columns of two runs in ms")
            return
        self.place(
            SCRIPT,
            'var LATENCY={"macOSa":[{},{}],"macOSb":[{},null],"Windowsa":[{},null],"Windowsb":[null,null],"Linuxa":[{},{}]};',
            values[1],
            rerank[0],
            fast[0][1],
            win_key,
            lnx_cells[0][0],
            lnx_cells[2][0],
        )
        self.place(INDEX, "macOS 解碼器重播（{}，Apple M6，", self.accuracy)
        self.place(INDEX, "每鍵 p95 {} ms。語意重排另外量，每句 p50 {} ms、p95 {} ms。", key, *rerank)

    def check_homepage_script(self) -> None:
        """MEMORY of the homepage's script, from which it computes every other figure: the rows of how.html, both settings, every run."""
        order = re.findall(r'^ ?\[?\{"n":"(\w+)"', self.read(SCRIPT), re.M)
        if order != ["macOS", "Windows", "Linux"]:  # the script takes the platforms by place
            self.errors.append(f"{SCRIPT}: the platforms of MEMORY are {order}, not macOS, Windows and Linux")
        for platform, title, units in (("macOS", "macOS 真 App", ("RSS", "phys_footprint")), ("Windows", "Windows", ("工作集", "私有")), ("Linux", "Linux", ("RSS", None))):
            heading = re.search(rf"<h3>記憶體（({VERSION})，(\d{{4}}-\d\d-\d\d)，{title}）</h3>", self.read(MEMORY))
            rows = [r for r in self.table(heading) if re.match(re.escape(heading[1]) + r"\D", r[0])]
            modes: list[list | None] = []
            for fast in (False, True):
                cells = [[re.findall(r"\d+(?:\.\d+)?", c) for c in r[1:]] for r in rows if ("開「速度優先」" in r[0]) is fast]
                if len(cells) > 1:
                    self.errors.append(f"{MEMORY}: the memory table of {platform} has {len(cells)} rows for one setting of {heading[1]}")
                    return
                first = cells[0] if cells else None
                modes.append([first[0], None, first[1], None] if first and len(first) == 2 else first)
            if platform == "macOS" and modes[1]:
                self.place(INDEX, "<b>精裝・速度優先</b><i>{}<br>MiB</i>", modes[1][0][0])
            values = [heading[1], *(run for mode in modes if mode for cell in mode if cell for run in cell)]
            blank = [mode and [cell and ["{}"] * len(cell) for cell in mode] for mode in modes]
            entry = {"n": platform, "v": "{}", "d": heading[2], "u": units[0], "u2": units[1], "a": blank[0], "b": blank[1]}
            self.place(SCRIPT, json.dumps(entry, ensure_ascii=False, separators=(",", ":")), *values)

    def check_homepage_ranking(self) -> None:
        """What the homepage says of the other input methods: the labels of the charts of /benchmark, for every one of them in all five sets."""
        names = {"dev302": "開發集", "打字測驗": "打字測驗", "錯字回報": "錯字回報", "分類難題集 hard-1 聊天": "難題集・聊天", "分類難題集 hard-1 書面": "難題集・書面"}
        labels = [[names.get(name, name), int(size)] for name, size in re.findall(r'<text class="lab"[^>]*>([^<（]+)（(\d+) 列）', self.read("site/benchmark.html"))]
        charts: dict[str, list[list[int]]] = {}
        for name, right, size in re.findall(r"<title>([^<：]+)：(\d+)／(\d+)（", self.read("site/benchmark.html")):
            charts.setdefault(name, []).append([int(right), int(size)])
        try:
            sets, ranking = (json.loads(re.search(rf"var {name}=(\[\[.*\]\]);", self.read(SCRIPT))[1]) for name in ("SETS", "IME"))
            shown = {name: [[right, size] for right, (_, size) in zip(results, sets, strict=True)] for name, results, _ in ranking}
        except (ValueError, TypeError) as exc:
            self.errors.append(f"{SCRIPT}: SETS and IME are not the lists this check knows ({type(exc).__name__}: {exc})")
            return
        if sets != labels:
            self.errors.append(f"{SCRIPT}: SETS is {sets}, the charts of site/benchmark.html are {labels}")
        if ranking and self.accuracy and ranking[0][0] != f"善解 {self.accuracy}":
            self.errors.append(f"{SCRIPT}: IME[0] is {ranking[0][0]!r}, expected '善解 {self.accuracy}'")
        for name in sorted(charts.keys() | shown.keys()):
            if charts.get(name) != shown.get(name):
                self.errors.append(f"{SCRIPT}: {name} has {shown.get(name)}, the charts of site/benchmark.html have {charts.get(name)}")

    def check_homepage_results(self) -> None:
        """The results in the sentences of the homepage: from the data of /benchmark and /kpi, and from the held-out table."""
        try:
            suite = json.loads(self.read("site/data/bench.json"))["suite_v2"]
            newest = json.loads(self.read("site/data/kpi.json"))["versions"][0]
            reported = {r["version"]: r.get("accuracy", {}).get("user-reported/chat") for r in suite}
            order = sorted(reported, key=lambda v: [int(n) for n in v[1:].split(".")])  # the data follows the names of its files, the page the versions
            first, last = order[0], order[-1]
            before = next(v for v in reversed(order[:-1]) if "top1" in (reported[v] or {}))
            wrong = {v: str(reported[v]["n"] - reported[v]["top1"]) for v in (first, before, last)}  # the page names these three; a failed cell of another version is no matter
            picks = f"{newest['replay']['dev302']['off']['picks_per100']:.2f}"
            talk = newest["holdout_talk_chat"]
        except (ValueError, KeyError, IndexError, TypeError, StopIteration) as exc:
            self.errors.append(f"site/data: not the data this check knows ({type(exc).__name__}: {exc})")
            return
        for rel, version in (("site/data/bench.json", last), ("site/data/kpi.json", newest["version"])):
            if version != self.accuracy:
                self.errors.append(f"{rel}: the newest version is {version}, the accuracy tables of {MEMORY} are about {self.accuracy}")
        self.place(INDEX, "使用者回報過的 {} 句真實錯字，從 {} 會錯 {} 句，到 {} 剩 {} 句，{} 是 {} 句。", str(reported[last]["n"]), first, wrong[first], before, wrong[before], last, wrong[last])
        self.place(INDEX, "<b>{} 次</b>", picks)
        self.place(INDEX, "保留集口語 {}%（{}／{} 句）", f"{talk['top1'] / talk['n'] * 100:.1f}", str(talk["top1"]), str(talk["n"]))
        table = re.search(r"<thead><tr><th>半邊</th>.*?(?=</tbody>|<h3)", self.read(MEMORY), re.S)
        rows = [re.findall(r"<t[hd][^>]*>(.*?)</t[hd]>", r) for r in re.findall(r"<tr>.*?</tr>", table[0])] if table else []
        news = [r for r in rows if r[0].startswith("新聞（")]
        if not news or self.accuracy not in rows[0]:
            self.errors.append(f"{MEMORY}: cannot find the news half and {self.accuracy} in the held-out table")
            return
        results = [re.fullmatch(r"([\d.]+)%（(\d+)）", c) for c in news[-1]]
        column = rows[0].index(self.accuracy)
        result = results[column] if column < len(results) else None
        if result:
            self.place(INDEX, "保留集新聞 {}%（{}／{} 句）", result[1], result[2], news[-1][1])
        else:
            self.errors.append(f"{MEMORY}: the news half of the held-out table has no result of {self.accuracy}")

    def check_breakdown(self) -> None:
        heading = self.first(MEMORY, rf'<h3 id="memory">記憶體組成（({VERSION})）</h3>', "the memory breakdown")
        if not heading:
            return
        self.breakdown = version = heading[1]
        whole = self.check_split(heading, version)
        rows = self.table(re.compile(r'<h4>核心引擎的組成</h4>').search(self.read(MEMORY), heading.end()) or heading)
        if len(rows) != 6 or not rows[-1][0] == "合計" or not all(len(r) == 4 for r in rows):
            self.errors.append(f"{MEMORY}: the memory breakdown should be five stages and 合計, each with 4 cells")
            return
        total = rows[-1][2]
        if whole and whole != total:
            self.errors.append(f"{MEMORY}: 核心引擎 is {whole} MiB right after typing, its stages add up to {total}")
        if abs(sum(float(r[2]) for r in rows[:-1]) - float(total)) > 0.25:
            self.errors.append(f"{MEMORY}: the stages of the memory breakdown do not add up to {total}")
        for name, _, added, share in rows[:-1]:
            if abs(float(added) / float(total) * 100 - float(share.rstrip("%"))) > 0.2:
                self.errors.append(f"{MEMORY}: {name} is {added} of {total} MiB, which is not {share}")

        decimals = lambda cell: sorted(re.findall(r"\d+\.\d+(?:\.\d+)?|\d+(?=\s*Mi?B)", cell))  # noqa: E731  (versions too)
        for rel, title in (("README.md", f"### 記憶體組成（{version}）"), ("README.en.md", f"### Memory Breakdown ({version})")):
            text = self.read(rel)
            start = text.find(title + "\n")
            start = text.find("#### ", start) if start >= 0 else start
            if start < 0:
                self.errors.append(f"{rel}: no heading {title!r}")
                continue
            table = re.compile(r"(?:^\|.*\n)+", re.M).search(text, start)
            copied = [[c.strip(" `*") for c in line.strip("|").split("|")] for line in table[0].splitlines()[2:]] if table else []
            self.covered.setdefault(rel, []).append(table.span() if table else (start, start + len(title)))
            if table:
                self.values[rel] += [(table.start() + m.start(1), table.start() + m.end(1)) for m in re.finditer(r"(?<![\d.])(\d+\.\d+)(?![\d.])", table[0])]
            if len(copied) != len(rows):
                self.errors.append(f"{rel}: the memory breakdown has {len(copied)} rows, {MEMORY} has {len(rows)}")
            for ours, theirs in zip(copied, rows):
                if ours[2:] != theirs[2:] or decimals(ours[1]) != decimals(theirs[1]):
                    self.errors.append(f"{rel}: the memory breakdown has {' | '.join(ours)}, {MEMORY} has {' | '.join(theirs)}")

        # The chart above the table, and the widths of its bars.
        values = [v for row in rows[:-1] for v in (row[2], row[3].rstrip("%"))]
        self.place(MEMORY, 'aria-label="善解 {} 引擎記憶體組成比例圖"', version)
        self.place(MEMORY, "合計 {} MiB（聊天設定", total)
        self.place(MEMORY, "程序基線 {} MiB（{}%）、建引擎與詞包 {} MiB（{}%）、語言模型 {} MiB（{}%）、會意 {} MiB（{}%）、打字之後 {} MiB（{}%）", *values)
        for i, (bar, legend, css) in enumerate(
            (("程序基線", "程序基線", "base"), ("建引擎與詞包", "建引擎與預設 4 詞包", "lex"), ("語言模型", "語言模型、預測索引與讀音表", "bi"))
            + (("會意", "會意小模型（權重不常駐）", "tl"), ("打字之後", "打字之後多出來的記憶體", "priv"))
        ):
            added, share = values[2 * i : 2 * i + 2]
            self.place(MEMORY, f'title="{bar}：{{}} MiB（{{}}%）"', added, share)
            if not re.search(rf'title="{bar}：[^"]*"></div>', self.read(MEMORY)):  # a narrow bar has no label
                self.place(MEMORY, f'title="{bar}：{added} MiB（{share}%）">{{}}%</div>', about([share]))
            self.place(MEMORY, f"{legend}：<strong>{{}} MiB</strong>（{{}}%）", added, share)
            self.place("site/data.css", ".mem-w-" + css + " { flex: {} 0", added)

        # The figures in the text around the tables: how.html is the source.
        end = self.read(MEMORY).find("</p>", self.read(MEMORY).find('<p class="note">量測方法：', heading.end()))
        first = self.first(MEMORY, rf"<h3>記憶體（{VERSION}，", "the first memory table")
        before = self.first(MEMORY, rf"（合計 <strong>[\d.]+ MiB</strong>；同條件下 ({VERSION}) 為 ([\d.]+) MiB）", "the engine of the version before")
        if first and end > first.start():  # the tables and the notes that explain them are the source; what they repeat is compared below
            self.covered.setdefault(MEMORY, []).append((first.start(), end))
        if not before:
            return
        self.place(MEMORY, "{} 預設<strong>記憶體優先", version)
        self.place(MEMORY, "下圖與下表是 {} 引擎", version)
        self.place(MEMORY, "（合計 <strong>{} MiB</strong>；同條件下 {} 為 {} MiB）", total, *before.groups())
        self.place(MEMORY, "量測方法：{} 的", version)
        self.place("README.md", "{} 預設「記憶體優先」", version)
        self.place("README.md", "合計 `{} MiB`；同條件下 {} 為 `{} MiB`", total, *before.groups())
        self.place("README.en.md", "{} defaults to memory-first mode", version)
        self.place("README.en.md", "`{} MiB` in total; under the same setup {} is `{} MiB`", total, *before.groups())
        self.place("site/benchmark.html", "（{} 預設記憶體優先，模型與詞庫檔不映射，剛打完字合計 {} MiB；{} 同條件為 {} MiB）", version, total, *before.groups())

    def check_split(self, heading: re.Match, version: str) -> str:
        """The first table of the breakdown: the engine and the shell add up to the process, and both READMEs copy it. Returns the engine's figure right after typing."""
        rows = self.table(heading)
        if [r[0] for r in rows] != ["核心引擎", "介面與平台外殼", "整個輸入法程序"] or not all(len(r) == 4 and re.fullmatch(r"\d+\.\d", c) for r in rows for c in r[2:]):
            self.errors.append(f"{MEMORY}: the first table of the memory breakdown should be 核心引擎, 介面與平台外殼 and 整個輸入法程序, each with 4 cells")
            return ""
        for column, when in ((2, "right after typing"), (3, "after a rest")):
            engine, shell, whole = (float(r[column]) for r in rows)
            if abs(engine + shell - whole) > 0.101:  # each is rounded to one decimal; the note under the tables allows 0.1
                self.errors.append(f"{MEMORY}: {when} the engine and the shell are {engine} + {shell} MiB, the whole process {whole}")
        for rel, title in (("README.md", f"### 記憶體組成（{version}）"), ("README.en.md", f"### Memory Breakdown ({version})")):
            text = self.read(rel)
            start = text.find(title + "\n")
            table = re.compile(r"(?:^\|.*\n)+", re.M).search(text, start) if start >= 0 else None
            if not table:
                continue  # check_breakdown reports the heading
            self.covered.setdefault(rel, []).extend([(start, start + len(title)), table.span()])  # not the text between them: nothing compares it
            self.values.setdefault(rel, []).append((start + title.index("v"), start + title.index("v") + len(version)))
            self.values[rel] += [(table.start() + m.start(1), table.start() + m.end(1)) for m in re.finditer(r"(?<![\d.])(\d+\.\d+)(?![\d.])", table[0])]
            cells = [[cell.strip(" `*") for cell in line.strip("|").split("|")] for line in table[0].splitlines()[2:]]
            copied = [[c for c in r[:2] if re.search(r"\d", c)] + r[2:] for r in cells]  # no figure belongs in the first two columns
            if copied != [r[2:] for r in rows]:
                self.errors.append(f"{rel}: the first table of the memory breakdown has {copied}, {MEMORY} has {[r[2:] for r in rows]}")
        return rows[0][2]

    def check_wasm(self) -> None:
        """The try-out page is the source of what the engine in the browser takes; its scripts repeat the first figure."""
        m = self.first("site/try.html", r"約 ([\d.]+) MiB 先開打＋([\d.]+) MiB 語意校正，佔用約 (\d+) MiB 記憶體", "the memory of the engine in the browser")
        if m:
            self.covered.setdefault("site/try.html", []).append(m.span())
            self.place("site/home.js", "真引擎（WASM，約 {} MiB）", m[1])
            self.place("site/wasm/shanjie-wasm-adapter.js", "載入瀏覽器引擎中（Stage 1：約 {} MiB）", m[1])

    def check_unlisted_memory(self) -> None:
        for rel in self.read_all():
            text = self.read(rel)
            for m in self.uncovered(rel, r"(?<![\w.])\d+(?:\.\d+)?[`*]*(?:</\w+>|<br>)?\s?(?:MiB|MB)\b"):
                line, after = text[text.rfind("\n", 0, m.start()) + 1 : m.start()], text[m.end() : m.end() + 12]
                size = re.search(r"(?:(?:安裝檔|下載|檔案|download|installer)[^。；|<]{0,16}|紀錄檔[^。；，|<]{0,8})$", line, re.I) or re.match(r"\W*(?:磁碟|硬碟|空間|of disk)", after)
                if "recent-summary" in line or (size and not re.search(r"記憶體|打字|RSS|memory", line[-16:] + after)):
                    continue  # what an older version changed; the size of a file
                self.error(rel, m.start(), f"{m[0]!r} is written here, and nothing compares it with {MEMORY}: list the place in tools/check_doc_facts.py")

    # ---- Platforms ----

    def check_platforms(self) -> None:
        distros: dict[str, list[str]] = {}
        suites: dict[str, list[str]] = {}
        try:
            order = lambda e: (list(FAMILIES).index(e["distro"].partition("-")[0]), [int(n) for n in re.findall(r"\d+", e["distro"])])  # noqa: E731
            for entry in sorted(json.loads(self.read("packaging/linux/distros.json")), key=order):
                name, _, version = entry["distro"].partition("-")
                distros.setdefault(FAMILIES[name], []).extend(filter(None, [version]))
                if "suite" in entry:
                    suites.setdefault(FAMILIES[name], []).append(f"{version} `{entry['suite']}`")
        except (ValueError, KeyError, TypeError) as exc:
            self.errors.append(f"packaging/linux/distros.json: not a list of distros this check knows ({type(exc).__name__}: {exc}); see FAMILIES")
            return
        families = [name for name in FAMILIES.values() if name in distros]
        numbered = [name for name in families if distros[name]]
        self.linux = "、".join(f"{name} {'／'.join(distros[name])}" for name in numbered)
        for rel in ("README.md", "README.en.md"):
            badge = f"badge/Linux-{'%20%2F%20'.join(families)}-"
            if badge not in self.read(rel):
                self.errors.append(f"{rel}: no Linux badge with {badge!r}")
        spec = "docs/spec/linux.md"
        fedora = distros.get("Fedora", [])
        for text in (
            self.linux,
            "、".join(f"{name} {'／'.join(versions)}" for name, versions in suites.items()),
            f"共 {sum(max(1, len(versions)) for versions in distros.values())} 個發行版",
            f"DNF（Fedora {'／'.join(fedora)}，",
            f"/rpm/fedora/<{'|'.join(fedora)}>/",
        ):
            if text not in self.read(spec):
                self.errors.append(f"{spec}: does not have {text!r}")

        script = self.read("scripts/build-app.sh")
        macos = self.first("scripts/build-app.sh", r"<key>LSMinimumSystemVersion</key><string>(\d+)", "the oldest macOS")
        if macos and script.count("<key>LSMinimumSystemVersion</key>") != script.count(macos[0]):
            self.errors.append("scripts/build-app.sh: LSMinimumSystemVersion is not the same everywhere")
        windows: dict[str, list[str]] = {}
        for rel, lines in PLATFORM_FILES.items():
            whole = named_macos = 0
            for number, line in enumerate(self.read(rel).splitlines(), 1):
                if "recent-summary" in line or not re.search(r"Ubuntu|Debian|Fedora|macOS|Windows", line):
                    continue
                where = f"{rel}:{number}"
                left_out = [name for name in families if name not in line]
                if re.search(r"Ubuntu ?[／/、] ?Debian ?[／/、] ?Fedora", line):
                    if left_out:
                        self.errors.append(f"{where}: lists the Linux distributions without {', '.join(left_out)}")
                    for name in FAMILIES.values():
                        if name not in families and name in line:
                            self.errors.append(f"{where}: lists {name}, for which packaging/linux/distros.json has no packages")
                complete = set()
                for m in re.finditer(r"\b(Ubuntu|Debian|Fedora) (\d+(?:\.\d+)?(?:\s*[／/、]\s*\d+(?:\.\d+)?)*)", line):
                    listed = re.findall(r"\d+(?:\.\d+)?", m[2])
                    want = distros.get(m[1], [])
                    if listed == want:
                        complete.add(m[1])
                    # A single one may be about that version only, but not in the heading of the instructions.
                    elif len(listed) > 1 or listed[0] not in want or re.match(r"（(?:官方|DNF|APT)", line[m.end() :]):
                        self.errors.append(f"{where}: {m[0]}, but packages are built for {m[1]} {'／'.join(want) or '(none)'}")
                whole += complete == set(numbered) and not left_out
                # What is needed, not a remark about some version: it says so, or goes on with Apple silicon or Windows 11.
                for m in re.finditer(r"macOS[ -](\d+)(?:（\w+）| \(\w+\))?\s*(?:以上|or later|\+|%2B)(?=(.{0,20}))", line):
                    if "Apple" in m[2] or re.search(r"(?:支援|需要|requires)[^。；]{0,16}$", line[: m.start()], re.I):
                        named_macos += 1
                        if macos and m[1] != macos[1]:
                            self.errors.append(f"{where}: {m[0]}, but the app needs macOS {macos[1]}")
                windows.setdefault(rel, []).extend(re.findall(r"Windows[ -]10(?: |%20)(\d\dH\d)(?=\W{0,14}(?:20%2F%20|and |或 |與 )?\W{0,4}(?:Windows )?11\b)", line))
            if whole < lines:
                self.errors.append(f"{rel}: {whole} lines have every Linux distribution with all its versions ({self.linux}), expected {lines}")
            if not named_macos or not windows.get(rel):
                self.errors.append(f"{rel}: does not say which macOS and Windows 10 it needs")
        if len({build for builds in windows.values() for build in builds}) > 1:
            self.errors.append(f"The oldest Windows 10 differs: {', '.join(f'{rel} has {sorted(set(builds))}' for rel, builds in windows.items())}")

    # ---- The update page ----

    def contents(self, rel: str) -> list[list[tuple[str, str]]]:
        """The tables of contents of a page: (target, text without the date) of every link into the page, for each <nav> with some."""
        navs = re.findall(r"<nav\b[^>]*>.*?</nav>", self.read(rel), re.S)
        links = [re.findall(r'<a [^>]*?href="#([^"]+)"[^>]*>(.*?)</a>', nav, re.S) for nav in navs]
        return [[(target, re.sub(r"（.*?）", "", plain(text)).strip()) for target, text in nav] for nav in links if nav]

    def check_contents(self) -> None:
        """The table of contents for phones has the entries of the one beside the text, in the same order, and no version is left out."""
        for path in sorted((self.root / "site").glob("*.html")):  # on the other pages that have two, words and order may differ
            rel = f"site/{path.name}"
            contents = self.contents(rel)
            if rel != UPDATES and len(contents) == 2 and sorted(target for target, _ in contents[0]) != sorted(target for target, _ in contents[1]):
                self.errors.append(f"{rel}: the table of contents for phones and the one for wide windows do not have the same entries")
        page, contents = self.read(UPDATES), self.contents(UPDATES)
        if len(contents) != 2:
            self.errors.append(f"{UPDATES}: {len(contents)} tables of contents, expected 2 (for phones and beside the text)")
            return
        phone, side = contents
        for here, there, name in ((phone, side, "phones"), (side, phone, "wide windows")):
            missing = [text for target, text in there if (target, text) not in here]
            if missing:
                self.errors.append(f"{UPDATES}: the table of contents for {name} has no {', '.join(missing)}, which the other one has")
        if phone != side and sorted(phone) == sorted(side):
            self.errors.append(f"{UPDATES}: the two tables of contents have their entries in a different order")
        entries = re.findall(rf'<article[^>]*\bid="({VERSION})"', page)
        listed = [v for _, text in side for v in re.findall(VERSION, text)]
        if not entries or listed != entries:
            self.errors.append(f"{UPDATES}: the table of contents lists {', '.join(listed)}; the entries are {', '.join(entries) or 'missing'}")

    def check_site_assets(self) -> None:
        """All subpages share one site.css?v=N, all OG-bearing pages share one og.png?v=N and og:image:alt, and proof.js has no stale placeholders."""
        html_files = sorted(p.relative_to(self.root).as_posix() for p in (self.root / "site").rglob("*.html"))
        tpl = self.root / "scripts/paper-zh.template.html"
        if tpl.is_file():
            html_files.append("scripts/paper-zh.template.html")
        css_vers: dict[str, list[str]] = {}
        og_urls: dict[str, list[str]] = {}
        og_alts: dict[str, list[str]] = {}
        for rel in html_files:
            text = self.read(rel)
            for m in re.finditer(r'href="(/site\.css\?v=\d+)"', text):
                css_vers.setdefault(m[1], []).append(rel)
            og = re.search(r'<meta\s+property="og:image"\s+content="([^"]*og\.png\?v=\d+)"', text)
            tw = re.search(r'<meta\s+name="twitter:image"\s+content="([^"]*og\.png\?v=\d+)"', text)
            alt = re.search(r'<meta\s+property="og:image:alt"\s+content="([^"]+)"', text)
            if og:
                og_urls.setdefault(og[1], []).append(rel)
                if tw and tw[1] != og[1]:
                    self.errors.append(f"{rel}: twitter:image ({tw[1]}) differs from og:image ({og[1]})")
                if alt:
                    og_alts.setdefault(alt[1], []).append(rel)
        if len(css_vers) > 1:
            summary = ", ".join(f"{v} ({len(fs)} files)" for v, fs in sorted(css_vers.items()))
            self.errors.append(f"site/site.css cache-bust versions differ across subpages: {summary}")
        if len(og_urls) > 1:
            summary = ", ".join(f"{v} ({len(fs)} files)" for v, fs in sorted(og_urls.items()))
            self.errors.append(f"og:image versions differ across HTML files: {summary}")
        if len(og_alts) > 1:
            summary = ", ".join(f"{len(fs)} files" for _, fs in sorted(og_alts.items()))
            self.errors.append(f"og:image:alt text differs across HTML files ({summary})")
        script = self.read(SCRIPT)
        for m in re.finditer(r"(?:v\d+\.\d+\.\d+\s*(?:發版後)?填入|待填)", script):
            self.error(SCRIPT, m.start(), f"stale placeholder {m[0]!r} found in {SCRIPT} (checked by tools/check_doc_facts.py)")

    def check(self) -> list[str]:
        self.check_version()
        for tables, what in ((self.check_app_memory, "a memory table"), (self.check_breakdown, "the memory breakdown"), (self.check_long_run, "the table of the long run"), (self.check_speed, "the speed table")):
            try:
                tables()
            except (ValueError, IndexError) as exc:
                self.errors.append(f"{MEMORY}: {what} has other columns or cells than tools/check_doc_facts.py reads ({exc})")
        if self.version:
            self.check_homepage_results()
            self.check_homepage_ranking()
            self.check_unlisted_versions()
        self.check_wasm()
        if self.compared:  # else what is wrong with the tables comes first
            self.check_unlisted_memory()
        self.check_platforms()
        self.check_contents()
        self.check_site_assets()
        return self.errors


def main(argv: list[str]) -> int:
    facts = Facts(pathlib.Path(argv[0]) if argv else pathlib.Path(__file__).resolve().parent.parent)
    for error in facts.check():
        print(error, file=sys.stderr)
    if facts.errors:
        return 1
    print(f"version {facts.version}, accuracy {facts.accuracy}, memory {facts.memory} and {facts.breakdown}, platforms and contents agree")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
