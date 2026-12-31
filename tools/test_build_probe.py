"""Unit tests for the third-tone sandhi flip and the colloquial flip of tools/build_probe.py (docs/spec/evaluation.md §1.1).
Run: python3 -W ignore -m unittest tools/test_build_probe.py"""
import os
import random
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import build_probe as bp  # noqa: E402

# 本調是上聲的輕聲字（測試用，不讀詞庫）：想、姐、虎
THIRD_NEUTRAL = {("想", "ㄒㄧㄤ˙"), ("姐", "ㄐㄧㄝ˙"), ("虎", "ㄏㄨ˙")}


def flip(sent, reading, variant):
    out = bp.tone3_flip(sent, reading.split(), variant, third_neutral=lambda ch, s: (ch, s) in THIRD_NEUTRAL)
    return None if out is None else " ".join(out)


class Tone3Flip(unittest.TestCase):
    def test_two_thirds_are_the_same_in_both_versions(self):
        for v in ("ds", "sd"):
            self.assertEqual(flip("眨眼", "ㄓㄚˇ ㄧㄢˇ", v), "ㄓㄚˊ ㄧㄢˇ")

    def test_three_thirds_double_single_and_single_double(self):
        self.assertEqual(flip("展覽館", "ㄓㄢˇ ㄌㄢˇ ㄍㄨㄢˇ", "ds"), "ㄓㄢˊ ㄌㄢˊ ㄍㄨㄢˇ")
        self.assertEqual(flip("小老虎", "ㄒㄧㄠˇ ㄌㄠˇ ㄏㄨˇ", "sd"), "ㄒㄧㄠˇ ㄌㄠˊ ㄏㄨˇ")

    def test_four_thirds(self):
        self.assertEqual(flip("好幾把傘", "ㄏㄠˇ ㄐㄧˇ ㄅㄚˇ ㄙㄢˇ", "ds"), "ㄏㄠˊ ㄐㄧˊ ㄅㄚˊ ㄙㄢˇ")
        self.assertEqual(flip("好幾把傘", "ㄏㄠˇ ㄐㄧˇ ㄅㄚˇ ㄙㄢˇ", "sd"), "ㄏㄠˇ ㄐㄧˊ ㄅㄚˊ ㄙㄢˇ")

    def test_a_third_before_a_third_tone_neutral(self):
        self.assertEqual(flip("小姐", "ㄒㄧㄠˇ ㄐㄧㄝ˙", "ds"), "ㄒㄧㄠˊ ㄐㄧㄝ˙")
        self.assertEqual(flip("想想", "ㄒㄧㄤˇ ㄒㄧㄤ˙", "ds"), "ㄒㄧㄤˊ ㄒㄧㄤ˙")
        self.assertEqual(flip("我想想", "ㄨㄛˇ ㄒㄧㄤˇ ㄒㄧㄤ˙", "ds"), "ㄨㄛˊ ㄒㄧㄤˊ ㄒㄧㄤ˙")
        self.assertEqual(flip("我想想", "ㄨㄛˇ ㄒㄧㄤˇ ㄒㄧㄤ˙", "sd"), "ㄨㄛˇ ㄒㄧㄤˊ ㄒㄧㄤ˙")
        self.assertIsNone(flip("我們", "ㄨㄛˇ ㄇㄣ˙", "ds"), "們 is no third-tone neutral")

    def test_punctuation_splits_clauses(self):
        self.assertEqual(flip("好，我想", "ㄏㄠˇ ， ㄨㄛˇ ㄒㄧㄤˇ", "ds"), "ㄏㄠˇ ， ㄨㄛˊ ㄒㄧㄤˇ")
        self.assertIsNone(flip("好，好", "ㄏㄠˇ ， ㄏㄠˇ", "ds"))

    def test_rows_without_a_change_are_none(self):
        self.assertIsNone(flip("大家", "ㄉㄚˋ ㄐㄧㄚ", "ds"))
        self.assertIsNone(flip("我", "ㄨㄛˇ", "sd"))
        self.assertIsNone(flip("我們", "ㄨㄛˇ", "ds"), "a sentence whose length is not the syllable count")

    def test_the_real_base_tone_of_a_neutral(self):
        self.assertTrue(bp.is_third_neutral("想", "ㄒㄧㄤ˙"))
        self.assertFalse(bp.is_third_neutral("們", "ㄇㄣ˙"))
        self.assertFalse(bp.is_third_neutral("想", "ㄒㄧㄤˇ"), "not a neutral")

    def test_cli_writes_only_changed_rows_and_refuses_to_overwrite(self):
        with tempfile.TemporaryDirectory() as d:
            rows, out = os.path.join(d, "rows.txt"), os.path.join(d, "probe.txt")
            open(rows, "w", encoding="utf-8").write("前|眨眼|ㄓㄚˇ ㄧㄢˇ\n|大家|ㄉㄚˋ ㄐㄧㄚ\n")
            cmd = [sys.executable, os.path.join(HERE, "build_probe.py"), "--tone3", "ds", "--rows", rows, "--out", out]
            subprocess.run(cmd, check=True, capture_output=True)
            self.assertEqual(open(out, encoding="utf-8").read(), "前|眨眼|ㄓㄚˊ ㄧㄢˇ\n")
            self.assertNotEqual(subprocess.run(cmd, capture_output=True).returncode, 0)


class ColloqFlip(unittest.TestCase):
    """docs/spec/evaluation.md §1.1: the words of the list (word -> [(position, change)]) take their colloquial reading wherever the sentence has them."""
    TABLE = {"厲害": [(1, "neutral")], "熱騰騰": [(1, "level"), (2, "level")], "騰騰": [(1, "neutral")], "不是": [(1, "neutral")]}

    def flip(self, sent, reading):
        out = bp.colloq_flip(sent, reading.split(), self.TABLE)
        return None if out is None else " ".join(out)

    def test_every_occurrence_left_to_right(self):
        self.assertEqual(self.flip("他好厲害", "ㄊㄚ ㄏㄠˇ ㄌㄧˋ ㄏㄞˋ"), "ㄊㄚ ㄏㄠˇ ㄌㄧˋ ㄏㄞ˙")
        self.assertEqual(self.flip("厲害不是厲害", "ㄌㄧˋ ㄏㄞˋ ㄅㄨˊ ㄕˋ ㄌㄧˋ ㄏㄞˋ"), "ㄌㄧˋ ㄏㄞ˙ ㄅㄨˊ ㄕ˙ ㄌㄧˋ ㄏㄞ˙")

    def test_the_longest_word_at_a_start_and_no_overlap(self):
        self.assertEqual(self.flip("熱騰騰", "ㄖㄜˋ ㄊㄥˊ ㄊㄥˊ"), "ㄖㄜˋ ㄊㄥ ㄊㄥ", "熱騰騰, not 騰騰 inside it")
        self.assertEqual(self.flip("好騰騰", "ㄏㄠˇ ㄊㄥˊ ㄊㄥˊ"), "ㄏㄠˇ ㄊㄥˊ ㄊㄥ˙")

    def test_rows_without_a_change_are_none(self):
        self.assertIsNone(self.flip("大家", "ㄉㄚˋ ㄐㄧㄚ"))
        self.assertIsNone(self.flip("厲害", "ㄌㄧˋ ㄏㄞ˙"), "already the colloquial reading")
        self.assertIsNone(self.flip("厲害", "ㄌㄧˋ"), "character and syllable counts differ")

    def test_cli_writes_only_changed_rows_and_refuses_to_overwrite(self):
        with tempfile.TemporaryDirectory() as d:
            rows, out, words = os.path.join(d, "rows.txt"), os.path.join(d, "probe.txt"), os.path.join(d, "words.tsv")
            open(rows, "w", encoding="utf-8").write("前|好厲害|ㄏㄠˇ ㄌㄧˋ ㄏㄞˋ\n|大家|ㄉㄚˋ ㄐㄧㄚ\n")
            open(words, "w", encoding="utf-8").write("# 詞\t位置\t改法\t來源\n厲害\t2\tneutral\t修訂本變\n")
            cmd = [sys.executable, os.path.join(HERE, "build_probe.py"), "--colloq", words, "--rows", rows, "--out", out]
            subprocess.run(cmd, check=True, capture_output=True)
            self.assertEqual(open(out, encoding="utf-8").read(), "前|好厲害|ㄏㄠˇ ㄌㄧˋ ㄏㄞ˙\n")
            self.assertNotEqual(subprocess.run(cmd, capture_output=True).returncode, 0)
            self.assertNotEqual(subprocess.run(cmd[:2] + ["--tone3", "ds"] + cmd[2:], capture_output=True).returncode, 0, "two probes at once")


class SlipFlip(unittest.TestCase):
    """docs/spec/evaluation.md §1.1: one symbol key of a row becomes a neighbour of the asked direction, only where the lexicon then lacks the syllable."""
    HAVE = {"ㄋㄢ", "ㄋㄠ", "ㄉㄠˋ"}

    def every(self, reading, near):
        return {" ".join(bp.slip_flip(reading.split(), near, self.HAVE, random.Random(n))) for n in range(200)}

    def test_only_unknown_results_of_the_asked_direction(self):
        near = {"ㄋ": ["ㄌ", "ㄇ"], "ㄢ": ["ㄠ", "ㄟ"]}
        self.assertEqual(self.every("ㄋㄢ ㄉㄠˋ", near), {"ㄌㄢ ㄉㄠˋ", "ㄇㄢ ㄉㄠˋ", "ㄋㄟ ㄉㄠˋ"}, "ㄋㄠ is a syllable; every other slip comes up")

    def test_rows_without_a_slip_are_none(self):
        self.assertIsNone(bp.slip_flip(["ㄋㄢ"], {"ㄢ": ["ㄠ"]}, self.HAVE, random.Random(0)))
        self.assertIsNone(bp.slip_flip(["，", "ㄅㄚ"], {"ㄚ": ["ㄛ"]}, self.HAVE, random.Random(0)), "punctuation, and a syllable the lexicon lacks already")

    def test_cli_is_repeatable_by_row_and_refuses_to_overwrite(self):
        row = "前|大家好|ㄉㄚˋ ㄐㄧㄚ ㄏㄠˇ\n"
        with tempfile.TemporaryDirectory() as d:
            def run(name, text, *more):
                rows, out = os.path.join(d, name + ".rows"), os.path.join(d, name)
                open(rows, "w", encoding="utf-8").write(text)
                cmd = [sys.executable, os.path.join(HERE, "build_probe.py"), *more, "--rows", rows, "--out", out]
                return subprocess.run(cmd, capture_output=True).returncode, open(out, encoding="utf-8").read() if os.path.exists(out) else None
            args = ("--slip", "vertical", "--seed", "1")
            code, a = run("a", row, *args)
            self.assertEqual(code, 0)
            self.assertTrue(a.startswith("前|大家好|") and a != row, a)
            self.assertEqual(run("b", "|無關|ㄨˊ ㄍㄨㄢ\n" + row, *args)[1].splitlines(True)[-1], a, "a row's slip does not depend on the rows before it")
            self.assertEqual(run("e", "|字數不合|ㄉㄚˋ ㄐㄧㄚ\n" + row.rstrip("\n"), *args)[1], a, "a row of another length is left out; no newline at the end changes nothing")
            typed = row.rstrip("\n").split("|")[2].split()
            have = bp.fuzzy_ref.shipped_lexicon_syllables()[0]
            may = {w: {" ".join(bp.slip_flip(typed, near, have, random.Random(n))) for n in range(500)} for w, near in (("row", bp.fuzzy_ref.NEIGHBOURS), ("vertical", bp.fuzzy_ref.VERTICAL))}
            many = "".join(f"{n}{row}" for n in range(30))  # the same readings after 30 different left texts
            for way, other in (("row", "vertical"), ("vertical", "row")):
                got = {l.split("|")[2] for l in run("w" + way, many, "--slip", way, "--seed", "1")[1].splitlines()}
                self.assertLessEqual(got, may[way], f"--slip {way} reads its own table")
                self.assertTrue(got - may[other], "some slip is one the other direction cannot make")
                self.assertGreater(len(got), 1, "the content of a row takes part in the draw")
            self.assertNotEqual(run("a", row, *args)[0], 0, "not overwritten")
            self.assertNotEqual(run("c", row, "--slip", "row")[0], 0, "--seed is needed")
            self.assertNotEqual(run("d", row, *args, "--tone3", "ds")[0], 0, "two probes at once")


if __name__ == "__main__":
    unittest.main()
