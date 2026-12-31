"""fuzzy_ref.py against core/src/fuzzy.rs and core/src/engine.rs: the constants are read from the Rust source text and compared item by item,
the tables are checked with the examples of the Rust unit tests. Run: python3 -W ignore -m unittest reference/proto/test_fuzzy_ref.py"""
import hashlib
import os
import re
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
import fuzzy_ref as F  # noqa: E402


def rust(name):
    with open(os.path.join(ROOT, "core", "src", name), encoding="utf-8") as f:
        return f.read()


def const_str(src, name):
    m = re.search(r'const %s: &str = "([^"]*)"' % name, src)
    assert m, f"no `const {name}: &str` in the Rust source: update this test and fuzzy_ref.py"
    return m.group(1)


class Constants(unittest.TestCase):
    def test_keys_and_symbols(self):
        eng = rust("engine.rs")
        self.assertEqual(const_str(eng, "SYMBOLS"), F.SYMBOLS)
        self.assertEqual(const_str(eng, "KEYS_STANDARD"), F.KEYS_STANDARD)

    def test_pairs_rows_and_bits(self):
        src = rust("fuzzy.rs")
        m = re.search(r"pub const FUZZY_PAIRS: \[\(char, char\); 4\] = \[(.*?)\];", src)
        self.assertEqual(re.findall(r"\('(.)', '(.)'\)", m.group(1)), F.FUZZY_PAIRS)
        m = re.search(r"const ROWS: \[&str; 4\] = \[(.*?)\];", src)
        self.assertEqual(re.findall(r'"([^"]*)"', m.group(1)), F.ROWS)
        self.assertEqual(int(re.search(r"pub const FUZZY_SOUND: u32 = (0b[01]+)", src).group(1), 2), F.FUZZY_SOUND)
        self.assertEqual(int(re.search(r"pub const FUZZY_ADJACENT: u32 = 1 << (\d+);", src).group(1)), F.FUZZY_ADJACENT.bit_length() - 1)
        self.assertEqual(int(re.search(r"pub const FUZZY_ONE_SYM: u32 = 1 << (\d+);", src).group(1)), F.FUZZY_ONE_SYM.bit_length() - 1)
        self.assertIn("pub const FUZZY_ALL: u32 = FUZZY_SOUND | FUZZY_ADJACENT | FUZZY_ONE_SYM;", src)
        self.assertEqual(F.FUZZY_ALL, 0b11_1111)
        for name in ("DELTA_ADJACENT", "DELTA_ADJACENT_VERTICAL", "DELTA_ONE_SYM"):
            self.assertEqual(float(re.search(r"pub const %s: f64 = ([0-9.]+);" % name, src).group(1)), getattr(F, name), name)
        self.assertTrue(F.DELTA_ADJACENT <= F.DELTA_ADJACENT_VERTICAL <= F.DELTA_ONE_SYM, "the wider the net, the dearer")
        self.assertEqual(int(re.search(r"pub const ONE_SYM_SINGLE_TOTAL: usize = (\d+);", src).group(1)), 24)

    def test_neighbours_table(self):
        """Every symbol key's neighbours, computed again from the Rust ROWS and the Rust key-to-symbol map."""
        src = rust("fuzzy.rs")
        rows = re.findall(r'"([^"]*)"', re.search(r"const ROWS: \[&str; 4\] = \[(.*?)\];", src).group(1))
        sym = dict(zip(const_str(rust("engine.rs"), "KEYS_STANDARD"), const_str(rust("engine.rs"), "SYMBOLS")))
        want = {}
        for row in rows:
            for i, k in enumerate(row):
                if k in sym:
                    want[sym[k]] = [sym[row[j]] for j in (i - 1, i + 1) if 0 <= j < len(row) and row[j] in sym]
        self.assertEqual(F.NEIGHBOURS, want)
        self.assertEqual(len(want), 37)
        self.assertEqual(F.NEIGHBOURS["ㄉ"], ["ㄅ"], "the tone key 3 is dropped")
        self.assertEqual(F.NEIGHBOURS["ㄊ"], ["ㄆ", "ㄍ"])
        self.assertEqual(F.NEIGHBOURS["ㄦ"], ["ㄢ"])

    def test_neighbours_are_the_keys_an_ansi_keyboard_puts_next_to_each_other(self):
        """`the_neighbours_are_the_keys_an_ansi_keyboard_puts_next_to_each_other` in core/src/fuzzy.rs: centres at most 1.25 keys apart, in every row."""
        left = [1.0, 1.5, 1.75, 2.25]  # where the first key of each row of ROWS starts, in key widths
        at = {k: (left[r] + i, r) for r, row in enumerate(F.ROWS) for i, k in enumerate(row)}
        for k, (x, y) in at.items():
            row, vertical = F.key_neighbours(k)
            near = {n for n, (a, b) in at.items() if n != k and ((a - x) ** 2 + (b - y) ** 2) ** 0.5 <= 1.25 + 1e-9}
            self.assertEqual(set(row) | set(vertical), near, k)
            self.assertTrue(all(at[n][1] == y for n in row) and all(abs(at[n][1] - y) == 1 for n in vertical), k)
        for a, near in F.VERTICAL.items():
            self.assertTrue(all(a in F.VERTICAL[b] for b in near), a)
        self.assertEqual(set(F.VERTICAL["ㄧ"]), {"ㄚ", "ㄘ", "ㄨ"})
        self.assertEqual(len(F.VERTICAL), 37)

    def test_compose_columns(self):
        self.assertEqual(F.compose("ㄇㄥ"), "ㄇㄥ")
        self.assertEqual(F.compose("ㄇㄛㄥ"), "ㄇㄥ", "the final column takes ㄥ over ㄛ")
        self.assertEqual(F.compose("ㄗㄧㄥ"), "ㄗㄧㄥ")
        self.assertEqual(F.compose("ㄗㄇㄥ"), "ㄇㄥ", "a second initial replaces the first")


class Tables(unittest.TestCase):
    """The examples of the unit tests in core/src/fuzzy.rs."""

    def test_sound_pairs_by_bit(self):
        syls = ["ㄇㄣ", "ㄇㄥ", "ㄓ", "ㄗ", "ㄔ", "ㄘ", "ㄕ", "ㄙ", "ㄓㄣˊ", "ㄗㄥˊ", "ㄓㄥˊ", "ㄗㄣˊ", "ㄇㄚ"]
        t = F.Tolerance(syls, syls)
        for bit, (a, b) in enumerate([("ㄇㄣ", "ㄇㄥ"), ("ㄓ", "ㄗ"), ("ㄔ", "ㄘ"), ("ㄕ", "ㄙ")]):
            self.assertEqual(t.sound(a, 1 << bit), [b])
            self.assertEqual(t.sound(b, 1 << bit), [a])
            for other in (o for o in range(4) if o != bit):
                self.assertEqual(t.sound(a, 1 << other), [])
        self.assertEqual(t.sound("ㄇㄣ", 0), [])
        self.assertEqual(t.sound("ㄇㄚ", 0b1111), [])
        self.assertEqual(t.sound("ㄅㄩ", 0b1111), [])
        self.assertEqual(t.sound("ㄓㄣˊ", 0b01), ["ㄓㄥˊ"])
        self.assertEqual(t.sound("ㄓㄣˊ", 0b10), ["ㄗㄣˊ"])
        self.assertEqual(sorted(t.sound("ㄓㄣˊ", 0b11)), sorted(["ㄓㄥˊ", "ㄗㄣˊ", "ㄗㄥˊ"]))
        self.assertEqual(t.sound("ㄓㄣˊ", (1 << 4) | 0b01), ["ㄓㄥˊ"], "bits above the sound pairs are not part of the lookup")

    def test_adjacent_follows_the_composer_columns(self):
        syls = ["ㄇㄧㄥˊ", "ㄇㄥˊ", "ㄗㄥˊ", "ㄅㄚ", "ㄉㄚ", "ㄊㄚ", "ㄆㄚ", "ㄍㄚ"]
        t = F.Tolerance(syls, syls)
        self.assertEqual(t.adjacent("ㄇㄥˊ"), ["ㄇㄧㄥˊ"])
        self.assertEqual(t.adjacent("ㄗㄥˊ"), ["ㄇㄧㄥˊ"])
        self.assertEqual(t.adjacent("ㄇㄥ"), [])
        self.assertEqual(t.adjacent("ㄉㄚ"), ["ㄅㄚ"])
        self.assertEqual(t.adjacent("ㄅㄚ"), ["ㄉㄚ"])
        self.assertEqual(t.adjacent("ㄆㄚ"), ["ㄊㄚ"])
        self.assertEqual(t.adjacent("ㄍㄚ"), ["ㄊㄚ"])
        self.assertEqual(t.adjacent("ㄏㄚ"), [])

    def test_only_single_syllable_entries_are_adjacent_alternatives(self):
        t = F.Tolerance(["ㄅㄚ", "ㄉㄚ"], ["ㄅㄚ"])
        self.assertEqual(t.adjacent("ㄉㄚ"), ["ㄅㄚ"])
        self.assertEqual(t.adjacent("ㄅㄚ"), [])

    def test_vertical_holds_unknown_readings_the_row_table_does_not_explain(self):
        """The examples of `the_rows_above_and_below_have_a_table_of_their_own` in core/src/fuzzy.rs."""
        syls = ["ㄅㄧㄝ", "ㄅㄨ", "ㄋㄢ", "ㄈㄟ"]
        t = F.Tolerance(syls, syls)
        self.assertEqual((t.adjacent("ㄅㄩ"), t.vertical("ㄅㄩ")), (["ㄅㄧㄝ"], ["ㄅㄨ"]))
        self.assertEqual((t.adjacent("ㄋㄟ"), t.vertical("ㄋㄟ")), ([], ["ㄈㄟ", "ㄋㄢ"]))
        self.assertEqual(t.vertical("ㄅㄨ"), [], "a syllable the lexicon has gets no entry")
        self.assertEqual(F.Tolerance(syls, ["ㄋㄢ"]).vertical("ㄋㄟ"), ["ㄋㄢ"], "only syllables with a one-syllable entry are alternatives")

    def test_one_sym_replaces_a_symbol_within_its_column(self):
        """The examples of `one_symbol_replaces_within_the_column` in core/src/fuzzy.rs."""
        syls = ["ㄒㄧㄚˇ", "ㄒㄧㄤˇ", "ㄒㄧㄝˇ", "ㄒㄧㄠˇ", "ㄒㄧㄡˇ", "ㄒㄧㄢˇ", "ㄒㄧㄣˇ", "ㄒㄧㄥˇ", "ㄅㄧ", "ㄅㄨ", "ㄅㄚ", "ㄉㄚ"]
        t = F.Tolerance(syls, syls)
        self.assertEqual(t.one_sym("ㄒㄧㄟˇ"), sorted(["ㄒㄧㄚˇ", "ㄒㄧㄤˇ", "ㄒㄧㄝˇ", "ㄒㄧㄠˇ", "ㄒㄧㄡˇ", "ㄒㄧㄢˇ", "ㄒㄧㄣˇ", "ㄒㄧㄥˇ"]))
        self.assertEqual(t.one_sym("ㄅㄩ"), ["ㄅㄧ", "ㄅㄨ"], "the medial column only; no final is added")
        self.assertEqual(t.one_sym("ㄒㄧㄤˇ"), [], "a syllable the lexicon has gets no entry")
        self.assertEqual(t.one_sym("ㄅㄧㄚ"), [], "no column is added")
        self.assertEqual(t.one_sym("ㄆㄚ"), ["ㄅㄚ", "ㄉㄚ"], "any other initial, not just a neighbour")
        t = F.Tolerance(["ㄅㄚ", "ㄉㄚ"], ["ㄅㄚ"])
        self.assertEqual(t.one_sym("ㄆㄚ"), ["ㄅㄚ"], "only syllables with a one-syllable entry are alternatives")


def digest(table):
    """(entries, SHA-256) of `shown<TAB>alt1,alt2,...` lines sorted by UTF-8 bytes: the text `digest` in core/src/fuzzy.rs hashes."""
    lines = sorted(f"{k}\t{','.join(v)}\n".encode("utf-8") for k, v in table.items())
    return len(lines), hashlib.sha256(b"".join(lines)).hexdigest()


class ShippedLexicon(unittest.TestCase):
    def test_tables_of_the_shipped_lexicon_match_the_rust_digests(self):
        """`tables_of_the_shipped_lexicon_have_the_pinned_digests` in core/src/fuzzy.rs asserts the same constants (docs/spec/decoder.md §6.2)."""
        t = F.Tolerance(*F.shipped_lexicon_syllables())
        self.assertEqual(digest(t.adjacent_table), rust_digest("ROW_DIGEST"))
        self.assertEqual(digest(t.vertical_table), rust_digest("VERTICAL_DIGEST"))
        self.assertEqual(digest(t.one_sym_table), rust_digest("ONE_SYM_DIGEST"))


def rust_digest(name):
    """The constant the Rust test pins, read from core/src/fuzzy.rs, so updating only one side's constant fails one of the two tests."""
    m = re.search(r'const %s: \(usize, &str\) = \((\d+), "([0-9a-f]{64})"\)' % name, rust("fuzzy.rs"))
    assert m, f"no `const {name}: (usize, &str)` in core/src/fuzzy.rs: update this test"
    return int(m.group(1)), m.group(2)


if __name__ == "__main__":
    unittest.main()
