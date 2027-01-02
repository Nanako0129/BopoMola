"""tools/check_lexicon.py: every check passes a good lexicon and finds the one row that was made wrong (docs/spec/lexicon-and-packs.md §1.6).

The cases run on a small lexicon written to a temporary folder, never on data/: a change of the shipped files cannot turn them red.

    python3 -m unittest tools/test_check_lexicon.py
"""
import contextlib
import io
import os
import pathlib
import sys
import tempfile
import unittest
import unittest.mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check_lexicon as C  # noqa: E402

OVERLAY, SANDHI, NAMES = C.LAYERS
PACK, PACK_B = "data/packs/a-add.tsv", "data/packs/b-add.tsv"
CHARS = {"好": "ㄏㄠˇ", "人": "ㄖㄣˊ"}
WORDS = ["好人"]
GOOD = {
    C.BASE: ["# format", "_punctuation_, ， 0.0", "ㄅ ㄅ -6.5", "ˊ ˊ -6.5", "ㄏㄠˇ 好 -3.0", "ㄏㄠˋ 好 -5.0", "ㄖㄣˊ 人 -3.0", "ㄧ 一 -3.0", "ㄅㄨˋ 不 -2.0",
             "ㄧˊ 移 -5.0", "ㄧˋ 意 -4.0", "ㄅㄨˊ 醭 -7.0", "ㄉㄨㄥ 東 -4.0", "ㄒㄧ 西 -4.0", "ㄏㄠˇ-ㄖㄣˊ 好人 -4.5", "ㄉㄨㄥ-ㄒㄧ˙ 東西 -4.0", "ㄧˋ-ㄖㄣˊ 一人 -5.0", "ㄅㄨˊ-ㄏㄠˋ 不好 -5.0", "ㄏㄠˇ-ㄖㄣˊ 🙂 -8"],
    OVERLAY: ["ㄉㄨㄥ-ㄖㄣˊ\t東人\t-7.5\twikt"],
    SANDHI: ["ㄧˊ-ㄏㄠˋ\t一好\t-7.5\tsandhi"],
    NAMES: ["ㄒㄧ-ㄖㄣˊ\t西人\t-6.5\tnames"],
    PACK: ["ㄖㄣˊ-ㄖㄣˊ-ㄏㄠˇ\t人人好\t-7.0\ta"],
}


def lexicon(extra=None, replace=None, chars=CHARS, words=WORDS):
    """The good lexicon with rows added to (`extra`) or files put in the place of (`replace`, None: no file) its own."""
    files = {**GOOD, **(replace or {})}
    for path, rows in (extra or {}).items():
        files[path] = [*files.get(path, []), *rows]
    with tempfile.TemporaryDirectory() as tmp:
        root = pathlib.Path(tmp)
        for path, rows in files.items():
            if rows is not None:
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text("".join(f"{row}\n" for row in rows), encoding="utf-8")
        return C.Lexicon(root, chars, words)


class CheckLexicon(unittest.TestCase):
    def found(self, *args, notes=False, **kwargs):
        """[(kind, path, line)] of the errors and warnings, or of the notes."""
        return [(f.kind, f.path, f.line) for f in lexicon(*args, **kwargs).findings if (f.severity == C.NOTE) == notes]

    def last(self, path, added=1):
        return len(GOOD.get(path, [])) + added

    def test_good(self):
        self.assertEqual(self.found(), [])
        self.assertEqual(self.found(notes=True), [("symbol", C.BASE, 19), ("neutral", C.BASE, 16)])

    def test_format(self):
        for path, row in ((C.BASE, "ㄏㄠˇ 好"), (C.BASE, "ㄏㄠˇ  -3.0"), (C.BASE, "ㄏㄠˇ 好 -3.0 x"), (C.BASE, ""), (C.BASE, " 好 -3.0"),
                          (OVERLAY, "ㄏㄠˇ-ㄏㄠˇ\t好好\t-7.0"), (OVERLAY, "ㄏㄠˇ-ㄏㄠˇ\t\t-7.0\twikt"), (PACK, "\t好好\t-7.0\ta"), (PACK, "ㄏㄠˇ-ㄏㄠˇ\t好好\t-7.0\t"),
                          (PACK, "# a comment"), (PACK, "ㄏㄠˇ-ㄏㄠˇ 好好 -7.0 a"), (PACK, "ㄏㄠˇ-ㄏㄠˇ\t好好\t-7.0\ta\r")):
            with self.subTest(path=path, row=row):
                self.assertEqual(self.found({path: [row]}), [("format", path, self.last(path))])

    def test_missing_files(self):
        self.assertEqual(self.found(replace={NAMES: None}), [("format", NAMES, 0)])
        self.assertEqual(self.found(replace={PACK: None}), [("format", C.PACKS, 0)])
        self.assertIn(("format", C.BASE, 0), self.found(replace={C.BASE: None}))

    def test_score(self):
        for score in ("nan", "inf", "-inf", "high", "-7_0", "-７.０"):
            for path, row in ((C.BASE, f"ㄏㄠˇ-ㄏㄠˇ 好好 {score}"), (PACK, f"ㄏㄠˇ-ㄏㄠˇ\t好好\t{score}\ta")):
                with self.subTest(path=path, score=score):
                    self.assertEqual(self.found({path: [row]}), [("score", path, self.last(path))])
        for score in (" -7.0", "-7.0 "):
            with self.subTest(path=PACK, score=score):
                self.assertEqual(self.found({PACK: [f"ㄏㄠˇ-ㄏㄠˇ\t好好\t{score}\ta"]}), [("score", PACK, self.last(PACK))])

    def test_syllable_pattern(self):
        for good in "ㄓ ㄙˋ ㄦˊ ㄝˋ ㄧ ㄨˇ ㄩˊ ㄅㄚ ㄋㄜ˙ ㄍㄨㄤˇ ㄐㄩㄥˇ ㄌㄩㄢˊ ㄅㄧㄤˊ ㄧㄜˋ ㄨㄥ ㄧㄞˊ ㄣ˙".split():
            self.assertTrue(C.SYLLABLE.fullmatch(good), good)
        for bad in ["", "ㄅ", "ㄑ˙", "ˊ", "ㄏㄧ", "ㄐㄚ", "ㄐㄨ", "ㄅㄩ", "ㄚㄅ", "ㄧㄨ", "ㄩㄚ", "ㄍㄝ", "ˊㄅㄚ", "˙ㄅㄚ", "ㄅㄚˊˇ", "ㄅㄚˉ", "ㄅㄚ1", "ba", "ㄅㄚ\n", "ㄅㄦ"]:
            self.assertFalse(C.SYLLABLE.fullmatch(bad), bad)

    def test_syllable(self):
        self.assertEqual(self.found({C.BASE: ["ㄑ˙ 啐 -7.0"]}), [("syllable", C.BASE, self.last(C.BASE))])
        self.assertEqual(self.found({C.BASE: ["好 好 -7.0"]}), [("syllable", C.BASE, self.last(C.BASE))])
        self.assertEqual(self.found({C.BASE: ["ㄏㄧ ㄏㄧ -7.0"]}), [("syllable", C.BASE, self.last(C.BASE))])
        for reading in ("ㄏㄠˇ-ㄏㄧ", "ㄏㄠˇ-", "-ㄏㄠˇ", "ㄏㄠˇ-hao"):
            with self.subTest(reading=reading):
                self.assertEqual(self.found({PACK: [f"{reading}\t好好\t-7.0\ta"]})[0], ("syllable", PACK, self.last(PACK)))

    def test_an_invalid_syllable_is_no_evidence_for_itself(self):
        got = self.found({C.BASE: ["ㄑ˙ 啐 -7.0", "ㄑ˙-ㄖㄣˊ 啐人 -7.0"]})
        self.assertEqual(got, [("syllable", C.BASE, self.last(C.BASE)), ("syllable", C.BASE, self.last(C.BASE, 2))])

    def test_length(self):
        for path, row in ((C.BASE, "ㄏㄠˇ 好人 -7.0"), (C.BASE, "ㄏㄠˇ-ㄖㄣˊ 好 -7.0"), (PACK, "ㄏㄠˇ-ㄖㄣˊ\t好人人\t-7.0\ta"), (PACK, "ㄏㄠˇ\t好🙂\t-7.0\ta")):
            with self.subTest(row=row):
                self.assertEqual(self.found({path: [row]}), [("length", path, self.last(path))])
        self.assertEqual(self.found({C.BASE: ["ㄏㄠˇ-ㄖㄣˊ 𠀀𠀁 -7.0"]}, notes=True)[-1], ("no-entry", C.BASE, self.last(C.BASE)))  # a character, not two units

    def test_symbols_may_have_any_length(self):
        rows = {C.BASE: ["ㄖㄣˊ-ㄏㄠˇ-ㄖㄣˊ 🇹🇼 -8"]}
        self.assertEqual(self.found(rows), [])
        self.assertIn(("symbol", C.BASE, self.last(C.BASE)), self.found(rows, notes=True))
        self.assertEqual(self.found({C.BASE: ["ㄖㄣˊ 🙂 -8", "ㄖㄣˊ-ㄏㄣ 🙂 -8"]}), [("orphan", C.BASE, self.last(C.BASE, 2))])  # all its syllables are looked at

    def test_duplicate_in_a_file(self):
        self.assertEqual(self.found({C.BASE: ["ㄏㄠˇ-ㄖㄣˊ 好人 -4.6"]}), [("duplicate", C.BASE, self.last(C.BASE))])
        self.assertEqual(self.found({PACK: [GOOD[PACK][0]]}), [("duplicate", PACK, 2)])
        self.assertEqual(self.found({C.BASE: ["ㄏㄠˋ-ㄖㄣˊ 好人 -7.0"]}), [])  # another reading of the word

    def test_duplicate_between_files(self):
        for path in (OVERLAY, SANDHI, NAMES, PACK):
            with self.subTest(path=path):
                self.assertEqual(self.found({path: ["ㄏㄠˇ-ㄖㄣˊ\t好人\t-7.0\tx"]}), [("duplicate", path, self.last(path))])
        self.assertEqual(self.found({NAMES: GOOD[OVERLAY]}), [("duplicate", NAMES, 2)])
        self.assertEqual(self.found({PACK_B: GOOD[PACK]}), [])  # two packs: the engine keeps the first
        self.assertEqual(self.found({SANDHI: ["ㄏㄠˇ-ㄖㄣˊ\t好人\t-9.0\tcolloq"]}), [])
        self.assertEqual(self.found({PACK: ["ㄏㄠˇ-ㄏㄠˇ\t好好\t-9.0\tcolloq"]}), [("format", PACK, self.last(PACK))])
        # Cross-pack duplicate with `manual` on either side fails (engine dedupe skips `manual`, causing OverlayDuplicate).
        self.assertEqual(self.found({PACK_B: ["ㄖㄣˊ-ㄖㄣˊ-ㄏㄠˇ\t人人好\t-7.0\tmanual"]}), [("duplicate", PACK_B, 1)])
        self.assertEqual(self.found(replace={PACK: ["ㄖㄣˊ-ㄖㄣˊ-ㄏㄠˇ\t人人好\t-7.0\tmanual"]}, extra={PACK_B: ["ㄖㄣˊ-ㄖㄣˊ-ㄏㄠˇ\t人人好\t-7.0\tb"]}), [("duplicate", PACK_B, 1)])
        self.assertEqual(self.found(replace={PACK: ["ㄖㄣˊ-ㄖㄣˊ-ㄏㄠˇ\t人人好\t-7.0\tmanual"]}, extra={PACK_B: ["ㄖㄣˊ-ㄖㄣˊ-ㄏㄠˇ\t人人好\t-7.0\tmanual"]}), [("duplicate", PACK_B, 1)])

    def test_the_duplicate_names_the_first_row(self):
        finding = next(f for f in lexicon({PACK: ["ㄏㄠˇ-ㄖㄣˊ\t好人\t-7.0\ta"]}).findings if f.kind == "duplicate")
        self.assertIn(f"{C.BASE}:15", str(finding))
        self.assertTrue(str(finding).startswith(f"{PACK}:2: duplicate: "))

    def test_orphan(self):
        for path, row in ((C.BASE, "ㄏㄣ-ㄖㄣˊ 好人 -7.0"), (OVERLAY, "ㄏㄣ-ㄖㄣˊ\t好人\t-7.0\twikt"), (PACK, "ㄏㄣ-ㄖㄣˊ\t好人\t-7.0\ta")):
            with self.subTest(path=path):
                found = lexicon({path: [row]}).findings
                self.assertEqual([(f.severity, f.path, f.line) for f in found if f.kind == "orphan"], [(C.ERROR, path, self.last(path))])
                self.assertNotIn("reading", [f.kind for f in found])  # said once
                text = next(f.text for f in found if f.kind == "orphan")
                self.assertIn(f"{C.BASE}:15 ㄏㄠˇ-ㄖㄣˊ 好人 -4.5", text)  # the other reading of the word

    def test_a_single_character_of_any_core_layer_ends_the_orphan(self):
        word = {C.BASE: ["ㄏㄣ-ㄖㄣˊ 很人 -7.0"]}
        self.assertEqual(self.found(word), [("orphan", C.BASE, self.last(C.BASE))])
        for path in C.LAYERS:
            self.assertEqual(self.found({**word, path: ["ㄏㄣ\t很\t-7.0\tx"]}), [], path)
        self.assertEqual(self.found({**word, PACK: ["ㄏㄣ\t很\t-7.0\tx"]}), [("orphan", C.BASE, self.last(C.BASE)), ("orphan", PACK, 2)])  # a pack can be off
        self.assertEqual(self.found({**word, SANDHI: ["ㄏㄣ\t很\t-7.0\tcolloq"]}), [("orphan", C.BASE, self.last(C.BASE)), ("orphan", SANDHI, 2)])  # colloq is kept apart from ordinary single-char entries

    def test_neutral_orphan_is_a_note(self):
        rows = {C.BASE: ["ㄖㄣˊ-ㄉㄤ˙ 人人 -7.0"]}
        self.assertEqual(self.found(rows), [])
        self.assertIn(("neutral", C.BASE, self.last(C.BASE)), self.found(rows, notes=True))
        rows = {C.BASE: ["ㄉㄤ˙ 噹 -7.0", *rows[C.BASE]]}  # another character has it: nothing to say about 人 either
        self.assertEqual(self.found(rows), [])
        self.assertNotIn(("neutral", C.BASE, self.last(C.BASE, 2)), self.found(rows, notes=True))

    def test_reading(self):
        found = lexicon({PACK: ["ㄉㄨㄥ-ㄖㄣˊ\t好人\t-7.0\ta"]}).findings
        self.assertEqual([(f.severity, f.path, f.line) for f in found if f.kind == "reading"], [(C.WARNING, PACK, 2)])
        self.assertIn("好 is read ㄉㄨㄥ here, by itself ㄏㄠˇ ㄏㄠˋ", next(f.text for f in found if f.kind == "reading"))
        self.assertEqual(self.found({PACK: ["ㄏㄠˋ-ㄖㄣˊ\t好人\t-7.0\ta"]}), [])
        self.assertEqual(self.found({SANDHI: ["ㄉㄨㄥ-ㄖㄣˊ\t好人\t-9.0\tcolloq"]}), [])  # a colloquial reading is there on purpose

    def test_sandhi_is_only_for_its_characters(self):
        self.assertEqual(self.found({PACK: ["ㄧˊ-ㄅㄨˊ\t一不\t-7.0\ta"]}), [])
        self.assertEqual(self.found({PACK: ["ㄧˊ-ㄖㄣˊ\t西人\t-7.0\ta"]}), [("reading", PACK, 2)])

    def test_a_character_without_an_entry(self):
        rows = {PACK: ["ㄒㄧ-ㄖㄣˊ\t沢人\t-7.0\ta"]}
        self.assertEqual(self.found(rows), [])
        self.assertIn(("no-entry", PACK, 2), self.found(rows, notes=True))

    def test_common_char(self):
        above = [f"ㄏㄠˇ {c} -2.0" for c in "甲乙丙丁戊己庚辛壬"]
        self.assertEqual(self.found({C.BASE: above[:8]}), [])  # ninth
        self.assertEqual(self.found({C.BASE: above}), [("common-char", C.BASE, 0)])  # tenth
        self.assertEqual(self.found({C.BASE: above[:8], NAMES: ["ㄏㄠˇ\t壬\t-2.0\tx"]}), [("common-char", C.BASE, 0)])  # the layers count too
        self.assertEqual(self.found({C.BASE: [row.replace("-2.0", "-3.0") for row in above]}), [])  # equal scores: the earlier row is first
        self.assertEqual(self.found(chars={"好": "ㄖㄣˊ"}), [("common-char", C.BASE, 0)])

    def test_common_word(self):
        rows = [row for row in GOOD[C.BASE] if "好人" not in row]
        for score, want in (("-5.9", []), ("-6.0", []), ("-6.1", [("common-word", C.BASE, len(rows) + 1)])):
            with self.subTest(score=score):
                self.assertEqual(self.found(replace={C.BASE: [*rows, f"ㄏㄠˇ-ㄖㄣˊ 好人 {score}"]}), want)
        self.assertEqual(self.found(replace={C.BASE: rows}), [("common-word", C.BASE, 0)])
        self.assertEqual(self.found(replace={C.BASE: rows}, extra={OVERLAY: ["ㄏㄠˇ-ㄖㄣˊ\t好人\t-4.5\twikt"]}), [("common-word", C.BASE, 0)])  # only the base counts
        self.assertEqual(self.found({C.BASE: ["ㄏㄠˋ-ㄖㄣˊ 好人 -9.0"]}), [])  # the best reading decides
        self.assertEqual(self.found(words=["東西"]), [])  # its neutral tone cannot be typed by itself

    def test_density(self):
        got = lexicon({PACK: ["ㄏㄠˇ-ㄏㄠˇ\t好好\t-9.5\ta", "ㄖㄣˊ-ㄖㄣˊ\t人人\t-9.0\ta"]}).density()
        self.assertEqual(got[C.BASE, "base"], [4, 0, 0, 0, 0, 0])
        self.assertEqual(got[OVERLAY, "wikt"], [0, 0, 0, 1, 0, 0])
        self.assertEqual(got[PACK, "a"], [0, 0, 0, 0, 1, 1])  # the word of three characters is not counted

    def test_tables(self):
        chars, words = C.common_chars(), C.COMMON_WORDS.split()
        self.assertEqual(len(chars), sum(len(item.split("=")[1]) for item in C.COMMON_CHARS.split()))  # each once
        self.assertEqual([len(chars), len(words), len(set(words))], [500, 500, 500])
        self.assertEqual([r for r in chars.values() if not C.SYLLABLE.fullmatch(r)], [])
        self.assertEqual([w for w in words if len(w) != 2 or not all(map(C.is_han, w))], [])

    def test_exit_codes(self):
        warning, error = ["ㄉㄨㄥ-ㄖㄣˊ\t好人\t-7.0\ta"], ["ㄏㄣ-ㄖㄣˊ\t好人\t-7.0\ta"]
        for rows, codes in (([], [0, 0, 0]), (warning, [0, 0, 1]), (error, [0, 1, 1])):
            result = lexicon({PACK: rows})
            for flags, code in zip(([], ["--check"], ["--strict"]), codes):
                with self.subTest(rows=rows, flags=flags), unittest.mock.patch.object(C, "Lexicon", lambda root: result):
                    with contextlib.redirect_stdout(io.StringIO()) as out:
                        self.assertEqual(C.main([*flags, "."]), code)
                    self.assertIn(f"{result.count(C.ERROR)} errors, {result.count(C.WARNING)} warnings", out.getvalue())

    def test_report(self):
        many = [f"ㄉㄨㄥ-ㄖㄣˊ-{'-'.join(['ㄖㄣˊ'] * n)}\t好人{'人' * n}\t-7.0\ta" for n in range(1, C.SHOWN + 3)]
        for full, lines in ((False, C.SHOWN), (True, C.SHOWN + 2)):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                C.report(lexicon({PACK: [*many, "ㄏㄣ-ㄖㄣˊ\t好人\t-7.0\ta"]}), full)
            text = out.getvalue()
            self.assertEqual(text.count(": reading: 好"), lines)
            self.assertEqual("(2 more: --full)" in text, not full)
            self.assertEqual("🙂" in text, full)
            self.assertIn(": orphan: no single character is read ㄏㄣ", text)

    def test_command_line(self):
        """The real entry point, with the real tables: the small lexicon has few of the common characters."""
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual([C.main([tmp]), C.main(["--check", tmp])], [0, 1])
        self.assertIn("cannot be read (FileNotFoundError)", out.getvalue())


if __name__ == "__main__":
    unittest.main()
