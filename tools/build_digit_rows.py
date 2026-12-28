#!/usr/bin/env python3
"""eval/bench/digits-v1/rows.txt: rows with digits typed between zhuyin, made from the public rows of suite-v1 (docs/spec/evaluation.md §5).

  python3 tools/build_digit_rows.py            write the file
  python3 tools/build_digit_rows.py --check    fail when the file is not what this makes

A row is `left|text|reading`, as in suite-v1; a reading token of digits is typed as it stands. Three groups, in this order:
  start  every row with one to four digits before its first syllable and no left context (the digits follow the sentence start);
  mid    every row of two words or more with the digits between two of its words (longest match on the always-on lexicon);
  twice  rows with a syllable that begins on a digit key: the syllable, that key alone, the syllable again (a key typed twice).
Lengths and digits are drawn by the counts of data/lexicon/digits.tsv (its `L` and `C` rows) with a fixed seed, so the file never changes by itself.
"""
import argparse
import random
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "eval/bench/digits-v1/rows.txt"
SOURCES = ("typing76.txt", "dev302.txt")
SEED = 20261223
TWICE = 150
# The symbols on the digit keys of the standard layout (the tone keys 3 4 6 7 begin no syllable).
DIGIT_KEY = {"ㄅ": "1", "ㄉ": "2", "ㄓ": "5", "ㄚ": "8", "ㄞ": "9", "ㄢ": "0"}


def read_rows(root):
    rows = []
    for name in SOURCES:
        for line in (root / "eval/bench/suite-v1" / name).read_text(encoding="utf-8").splitlines():
            left, text, reading = line.split("|")
            rows.append((left, text, reading.split()))
    return rows


def read_words(root):
    words = set()
    for name, sep in (("bopomola-data.txt", " "), ("overlay-add.tsv", "\t")):
        for line in (root / "data/lexicon" / name).read_text(encoding="utf-8").splitlines():
            cols = line.split(sep)
            if not line.startswith("#") and len(cols) > 1 and len(cols[1]) > 1:
                words.add(cols[1])
    return words


def read_counts(root):
    """(lengths 1 to 4, digits), each a list of (value, count)."""
    lengths, digits = [], []
    for line in (root / "data/lexicon/digits.tsv").read_text(encoding="utf-8").splitlines():
        cols = line.split("\t")
        if cols[0] == "L" and cols[1] in "1234":
            lengths.append((int(cols[1]), int(cols[2])))
        elif cols[0] == "C" and cols[1].isdigit():
            digits.append((cols[1], int(cols[2])))
    return sorted(lengths), sorted(digits)


def draw(rng, counts):
    # Only `random()`, whose sequence for a seed is the same in every version of Python.
    at = rng.random() * sum(n for _, n in counts)
    for value, n in counts:
        at -= n
        if at < 0:
            return value
    return counts[-1][0]


def number(rng, lengths, digits):
    return "".join(draw(rng, digits) for _ in range(draw(rng, lengths)))


def starts(text, words, most=8):
    """Where each word of `text` starts, by longest match."""
    out, i = [], 0
    while i < len(text):
        out.append(i)
        i += next((n for n in range(min(most, len(text) - i), 1, -1) if text[i : i + n] in words), 1)
    return out


def build(root=ROOT):
    rng = random.Random(SEED)
    rows, words, (lengths, digits) = read_rows(root), read_words(root), read_counts(root)
    # A text with something that is not read (a mark) has no syllable per character to put digits between.
    rows = [r for r in rows if len(r[1]) == len(r[2])]
    out = []
    for _, text, reading in rows:
        n = number(rng, lengths, digits)
        out.append(("", n + text, [n, *reading]))
    for left, text, reading in rows:
        inner = starts(text, words)[1:]
        if inner:
            i, n = inner[int(rng.random() * len(inner))], number(rng, lengths, digits)
            out.append((left, text[:i] + n + text[i:], [*reading[:i], n, *reading[i:]]))
    twice = [(left, text, reading, i) for left, text, reading in rows for i, s in enumerate(reading) if s[0] in DIGIT_KEY]
    for k in range(min(TWICE, len(twice))):
        left, text, reading, i = twice[k * len(twice) // TWICE]
        out.append((left, text[: i + 1] + text[i:], [*reading[: i + 1], DIGIT_KEY[reading[i][0]], *reading[i:]]))
    return "".join(f"{left}|{text}|{' '.join(reading)}\n" for left, text, reading in out)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true")
    text = build()
    if ap.parse_args().check:
        if not OUT.is_file() or OUT.read_text(encoding="utf-8") != text:
            sys.exit(f"{OUT.relative_to(ROOT)} is not what tools/build_digit_rows.py makes")
        return
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(text, encoding="utf-8")
    print(f"{OUT.relative_to(ROOT)}: {text.count(chr(10))} rows")


if __name__ == "__main__":
    main()
