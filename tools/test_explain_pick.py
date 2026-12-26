"""tools/explain_pick.py 的測試：只用合成的學習檔。"""
import contextlib
import datetime
import io
import os
import pathlib
import re
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import explain_pick as ep  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parent.parent
TODAY = datetime.date(2026, 12, 26)
DAY = (TODAY - ep.EPOCH).days
RD = "ㄖˋ-ㄓˋ"


def text(*rows):
    return ep.HEADER + "\n" + "".join(f"{c}\t{r}\t{w}\t{x}\t{DAY - age}\n" for c, r, w, x, age in rows)


class Judge(unittest.TestCase):
    def check(self, want, rows, before=None):
        self.assertEqual(list(ep.explain("日誌", text(*rows), before, TODAY)[0].values()), [want])

    def test_nothing_recorded(self):
        self.check("NOT_RECORDED", [("昨天", RD, "日治", 1, 0)], "昨天")

    def test_one_pick_lasts_fourteen_days(self):
        self.check("CONTEXT_ONLY", [("關於", RD, "日誌", 1, 14)])
        self.check("EXPIRED", [("關於", RD, "日誌", 1, 15)])

    def test_the_global_record_adds_nothing(self):
        self.check("EXPIRED", [("", RD, "日誌", 1, 0)], "昨天")
        self.check("CONTEXT_MISMATCH", [("關於", RD, "日誌", 1, 0), ("", RD, "日誌", 1, 0)], "我昨天")

    def test_exact_then_last_character(self):
        self.check("APPLIES", [("昨天", RD, "日誌", 1, 0)], "我昨天")
        self.check("APPLIES", [("今天", RD, "日誌", 1, 0)], "我昨天")
        self.check("OTHER_WORD", [("昨天", RD, "日治", 1, 0), ("今天", RD, "日誌", 9, 0)], "我昨天")

    def test_sentence_start(self):
        self.check("DEPENDS_ON_NEXT", [("^>$", RD, "日誌", 1, 0)], "你好，")
        self.check("CONTEXT_MISMATCH", [("^>$", RD, "日誌", 1, 0)], "昨天")

    def test_a_new_word_ignores_the_context(self):
        self.check("APPLIES", [("#", RD, "日誌", 1, 0)], "昨天")

    def test_the_last_line_wins(self):
        self.check("EXPIRED", [("昨天", RD, "日誌", 1, 0), ("昨天", RD, "日誌", 0.1, 0)], "昨天")

    def test_bad_lines_are_skipped(self):
        bad = f"壞行\n昨天\t{RD}\t日誌\tnan\t1\n昨天\t{RD}\t日誌\t1\t99999999999\n"
        self.assertEqual(ep.explain("日誌", text(("昨天", RD, "日誌", 1, 0)) + bad, "昨天", TODAY)[0], {RD: "APPLIES"})

    def test_a_cut_last_line_does_not_replace_a_whole_one(self):
        cut = f"昨天\t{RD}\t日誌\t1\t20"
        self.assertEqual(ep.explain("日誌", text(("昨天", RD, "日誌", 1, 0)) + cut, "昨天", TODAY)[0], {RD: "APPLIES"})
        self.assertEqual(ep.explain("日誌", text() + cut, "昨天", TODAY)[0], {RD: "EXPIRED"})

    def test_illegal_keys_are_not_loaded(self):
        for context in ("^", "^>", "我昨天", "a"):
            self.check("NOT_RECORDED", [(context, RD, "日誌", 1, 0)])
        self.assertEqual(ep.explain("一二三四五", text(("#", "ㄧ-ㄦˋ-ㄙㄢ-ㄙˋ-ㄨˇ", "一二三四五", 1, 0)), None, TODAY)[0],
                         {"": "NOT_RECORDED"})

    def test_a_mixed_word_record_is_left_out(self):
        self.check("NOT_RECORDED", [("^en:k", RD, "日誌", 1, 0)])

    def test_same_context_the_heavier_word_wins(self):
        self.check("OTHER_WORD", [("昨天", RD, "日誌", 1, 0), ("昨天", RD, "日治", 2, 0)], "昨天")
        self.check("APPLIES", [("昨天", RD, "日誌", 2, 0), ("昨天", RD, "日治", 1, 0)], "昨天")

    def test_each_reading_is_judged_alone(self):
        t = text(("今天", "ㄧ-ㄏㄤˊ", "一行", 1, 0), ("關於", "ㄧ-ㄒㄧㄥˊ", "一行", 1, 1), ("昨天", "ㄧ-ㄒㄧㄥˊ", "一型", 5, 0))
        verdicts, report = ep.explain("一行", t, "我昨天", TODAY)
        self.assertEqual(verdicts, {"ㄧ-ㄏㄤˊ": "APPLIES", "ㄧ-ㄒㄧㄥˊ": "OTHER_WORD"})
        self.assertIn("判斷（ㄧ-ㄏㄤˊ）", report)


class Privacy(unittest.TestCase):
    def test_no_context_and_no_other_word_in_the_report(self):
        t = text(("暮色", RD, "日誌", 1, 0), ("石階", RD, "日至", 1, 0), ("燈塔", "ㄇㄧˋ-ㄩˇ", "秘語", 1, 0))
        report = ep.explain("日誌", t, "南岸石階", TODAY)[1]
        for secret in ("暮色", "石階", "日至", "燈塔", "秘語", "南岸"):
            self.assertNotIn(secret, report)

    def test_a_reading_that_is_not_bopomofo_is_dropped_whole(self):
        for reading in ("hunter2", "ㄖˋ-hunter2", "ㄖˋ ㄓˋ", "_punct_x", "ㄖˋ-"):
            verdicts, report = ep.explain("日誌", text(("昨天", reading, "日誌", 1, 0)), None, TODAY)
            self.assertEqual(verdicts, {"": "NOT_RECORDED"})
            self.assertNotIn(reading, report)

    def test_a_word_must_be_named(self):
        for word in ("", "義", "日誌a", "一二三四五六七八九"):
            with self.assertRaises(ep.Refused):
                ep.explain(word, text(), None, TODAY)

    def test_the_file_is_only_read_and_errors_name_no_path(self):
        with tempfile.TemporaryDirectory() as d:
            good = pathlib.Path(d) / "learning.tsv"
            good.write_text(text(("昨天", RD, "日誌", 1, 0)), encoding="utf-8")
            before = good.read_bytes()
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ep.main(["日誌", "--learning", str(good)]), 0)
            self.assertEqual(good.read_bytes(), before)
            other = pathlib.Path(d) / "secret.txt"
            other.write_text("x", encoding="utf-8")
            broken = pathlib.Path(d) / "b" / "learning.tsv"
            broken.parent.mkdir()
            broken.write_text("秘語\n", encoding="utf-8")
            for path in (other, broken, pathlib.Path(d) / "none" / "learning.tsv"):
                err = io.StringIO()
                with contextlib.redirect_stderr(err):
                    self.assertEqual(ep.main(["日誌", "--learning", str(path)]), 1)
                self.assertNotIn(d, err.getvalue())
                self.assertNotIn("秘語", err.getvalue())

    @unittest.skipUnless(hasattr(os, "O_NOFOLLOW"), "no O_NOFOLLOW")
    def test_a_link_is_refused(self):
        with tempfile.TemporaryDirectory() as d:
            real = pathlib.Path(d) / "real"
            real.write_text(text(), encoding="utf-8")
            link = pathlib.Path(d) / "learning.tsv"
            link.symlink_to(real)
            with self.assertRaises(ep.Refused):
                ep.read(link)


class SameAsTheCore(unittest.TestCase):
    """核心改了這些常數，這裡就要跟著改。"""

    def constant(self, name, *files):
        for f in files:
            m = re.search(rf"const {name}: [^=]+= ([^;]+);", (ROOT / f).read_text(encoding="utf-8"))
            if m:
                return m.group(1)
        self.fail(f"{name} not found")

    def test_constants(self):
        learn, store = "core/src/learn.rs", "core/src/learn_store.rs"
        self.assertEqual(float(self.constant("HALF_LIFE_DAYS", learn)), ep.HALF_LIFE_DAYS)
        self.assertEqual(float(self.constant("ACTIVE", learn)), ep.ACTIVE)
        self.assertEqual(int(self.constant("MAX_CONTEXT", learn)), ep.MAX_CONTEXT)
        self.assertEqual(self.constant("HEADER", store).strip('"'), ep.HEADER)
        self.assertEqual(float(self.constant("LEARN_EPS_GLOBAL", "core/src/lm.rs")), 0.0)


if __name__ == "__main__":
    unittest.main()
