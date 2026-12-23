"""tools/build_digit_rows.py: the committed rows are what it makes, and they are what its docstring says."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_digit_rows as tool


class DigitRows(unittest.TestCase):
    def test_the_file_is_what_the_tool_makes(self):
        self.assertEqual(tool.OUT.read_text(encoding="utf-8"), tool.build())

    def test_the_three_groups(self):
        rows = [line.split("|") for line in tool.build().splitlines()]
        source = [r for r in tool.read_rows(tool.ROOT) if len(r[1]) == len(r[2])]
        n = len(source)
        start, mid, twice = rows[:n], rows[n : -tool.TWICE], rows[-tool.TWICE :]
        self.assertGreaterEqual(len(start) + len(mid), 600)
        self.assertGreaterEqual(len(twice), 100)
        for (left, text, reading), (_, was, syls) in zip(start, source):
            first, *rest = reading.split()
            self.assertTrue(left == "" and first.isascii() and first.isdigit() and 1 <= len(first) <= 4)
            self.assertEqual((text, rest), (first + was, syls))
        for left, text, reading in mid:
            tokens = reading.split()
            at = [i for i, t in enumerate(tokens) if t.isdigit()]
            self.assertTrue(len(at) == 1 and 0 < at[0] < len(tokens) - 1, reading)
            self.assertIn(tokens[at[0]], text)
        for _, _, reading in twice:
            tokens = reading.split()
            i = next(i for i, t in enumerate(tokens) if t.isdigit())
            self.assertEqual(tokens[i - 1], tokens[i + 1])
            self.assertEqual(tool.DIGIT_KEY[tokens[i + 1][0]], tokens[i])

    def test_words_start_where_the_longest_match_says(self):
        self.assertEqual(tool.starts("甲乙丙丁", {"乙丙"}), [0, 1, 3])
        self.assertEqual(tool.starts("甲乙丙丁", {"甲乙", "甲乙丙"}), [0, 3])


if __name__ == "__main__":
    unittest.main()
