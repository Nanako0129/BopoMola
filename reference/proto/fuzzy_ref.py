"""Reference for core/src/fuzzy.rs: the typo-tolerance tables of docs/spec/decoder.md §6.2 (`Tolerance`, `compose`, `NEIGHBOURS`).

Standalone and small: test_fuzzy_ref.py compares every constant and table here with what core/src/fuzzy.rs and core/src/engine.rs hard-code.
  fuzzy sound: four pairs, one bit each (FUZZY_PAIRS order); the alternatives of a syllable under a set of enabled pairs are the other syllables
               that read the same once every enabled pair is merged to the first symbol of the pair (tone marks are kept).
  adjacent key: replace one symbol key of a syllable by its left/right neighbour in the same keyboard row, re-compose the keys through the
               composer's columns (a key fills its own column, a second key of the same column replaces the first); the shown reading maps to
               the syllables it may have been typed from.
  above, below: the same with a key it touches in the row above or below, as an ANSI keyboard has them (`key_neighbours`); only shown readings that are
               no syllable of the lexicon, without the syllables the same-row table already gives.
  one symbol (bit 5): replace one symbol of a syllable by any other symbol of the same column (initial, medial or final; the tone kept, no column
               added or dropped); a result that is no syllable of the lexicon maps to the syllables it may have come from.
"""
import os

# Copied from core/src/engine.rs (SYMBOLS, KEYS_STANDARD) and core/src/fuzzy.rs (FUZZY_PAIRS, ROWS); the test reads those sources.
SYMBOLS = "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦ"
KEYS_STANDARD = "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-"
ROWS = ["1234567890-=", "qwertyuiop[]", "asdfghjkl;'", "zxcvbnm,./"]
FUZZY_PAIRS = [("ㄣ", "ㄥ"), ("ㄓ", "ㄗ"), ("ㄔ", "ㄘ"), ("ㄕ", "ㄙ")]
FUZZY_SOUND = 0b1111
FUZZY_ADJACENT = 1 << 4
FUZZY_ONE_SYM = 1 << 5
FUZZY_ALL = FUZZY_SOUND | FUZZY_ADJACENT | FUZZY_ONE_SYM
DELTA_ADJACENT = 2.0
DELTA_ADJACENT_VERTICAL = 2.25
DELTA_ONE_SYM = 2.5


def key_neighbours(key):
    """(left and right of `key` in its row, the keys it touches in the rows above and below). Each row starts between a quarter and half a key further
    right than the one above it, so key i of a row touches keys i and i + 1 of the row above and i - 1 and i of the row below."""
    r = next(n for n, row in enumerate(ROWS) if key in row)
    i = ROWS[r].index(key)

    def at(cells):
        return [ROWS[a][b] for a, b in cells if 0 <= a < len(ROWS) and 0 <= b < len(ROWS[a])]
    return at([(r, i - 1), (r, i + 1)]), at([(r - 1, i), (r - 1, i + 1), (r + 1, i - 1), (r + 1, i)])


def _neighbours(which):
    """symbol -> the symbols on the keys next to its key (tone keys and non-symbol keys dropped): 0 left and right, 1 above and below."""
    key_sym = dict(zip(KEYS_STANDARD, SYMBOLS))
    return {s: [key_sym[n] for n in key_neighbours(k)[which] if n in key_sym] for k, s in key_sym.items()}


NEIGHBOURS = _neighbours(0)
VERTICAL = _neighbours(1)


def _column(sym):
    """Composer column of a symbol: 0 initial, 1 medial, 2 final."""
    i = SYMBOLS.index(sym)
    return 0 if i < 21 else 1 if i < 24 else 2


def compose(keys):
    """The reading the composer shows after these symbol keys, typed in order."""
    cols = ["", "", ""]
    for c in keys:
        cols[_column(c)] = c
    return "".join(cols)


def _split(syl):
    return "".join(c for c in syl if c in SYMBOLS), "".join(c for c in syl if c not in SYMBOLS)


def _normal(syl, pairs):
    """syl with every enabled pair (bit b of `pairs`) merged to the first symbol of the pair."""
    second = {p[1]: p[0] for b, p in enumerate(FUZZY_PAIRS) if pairs >> b & 1}
    return "".join(second.get(c, c) for c in syl)


def _shown_by(single, near):
    """shown reading -> the syllables of `single` one symbol key of which, replaced by a neighbour in `near`, shows it."""
    shown = {}
    for s in sorted(single):
        keys, tone = _split(s)
        for i, c in enumerate(keys):
            for nb in near.get(c, []):
                r = compose(keys[:i] + nb + keys[i + 1:]) + tone
                if r != s:
                    shown.setdefault(r, set()).add(s)
    return shown


class Tolerance:
    """`syllables`: the lexicon's syllables; `single`: those that have a one-syllable entry (only they are adjacent-key alternatives)."""

    def __init__(self, syllables, single):
        self.syllables = sorted(set(syllables))
        self.sound_table = [{}]
        for pairs in range(1, FUZZY_SOUND + 1):
            groups = {}
            for s in self.syllables:
                groups.setdefault(_normal(s, pairs), set()).add(s)
            self.sound_table.append({s: sorted(g - {s}) for g in groups.values() if len(g) > 1 for s in g})
        have = set(self.syllables)
        alone = set(single) & have
        self.adjacent_table = {r: sorted(v) for r, v in _shown_by(alone, NEIGHBOURS).items()}
        above = {r: sorted(v - set(self.adjacent_table.get(r, []))) for r, v in _shown_by(alone, VERTICAL).items() if r not in have}
        self.vertical_table = {r: v for r, v in above.items() if v}
        one = {}
        for s in sorted(alone):
            keys, tone = _split(s)
            for i, c in enumerate(keys):
                for alt in SYMBOLS:
                    if alt != c and _column(alt) == _column(c):
                        r = compose(keys[:i] + alt + keys[i + 1:]) + tone
                        if r not in have:
                            one.setdefault(r, set()).add(s)
        self.one_sym_table = {r: sorted(v) for r, v in one.items()}

    def sound(self, syl, flags):
        """Alternatives of `syl` with the pairs in bits 0-3 of `flags` enabled."""
        return self.sound_table[flags & FUZZY_SOUND].get(syl, [])

    def adjacent(self, shown):
        """Syllables a shown reading may have been typed from."""
        return self.adjacent_table.get(shown, [])

    def vertical(self, shown):
        """Syllables an unknown reading may have been typed from with a key above or below, those `adjacent` gives left out."""
        return self.vertical_table.get(shown, [])

    def one_sym(self, shown):
        """Syllables an unknown reading may have come from by one symbol replaced within its column."""
        return self.one_sym_table.get(shown, [])


def shipped_lexicon_syllables():
    """(all syllables, syllables with a one-syllable entry) of the lexicon `load_lexicon` builds from data/lexicon (base, overlay, sandhi and names rows,
    no packs), read with the row filters of `Lexicon::parse_with` in core/src/lib.rs."""
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    allsyl, single = set(), set()

    def add(reading):
        syls = reading.split("-")
        allsyl.update(syls)
        if len(syls) == 1:
            single.add(syls[0])

    d = os.path.join(root, "data", "lexicon")
    with open(os.path.join(d, "bopomola-data.txt"), encoding="utf-8") as f:
        for line in f:
            if line[:1] in ("#", "_"):
                continue
            t = line.split()
            if len(t) == 3 and len(t[1]) == len(t[0].split("-")):
                add(t[0])
    for name in ("overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv"):
        with open(os.path.join(d, name), encoding="utf-8") as f:
            for line in f.read().splitlines():
                row = line.split("\t")
                if row[3] != "colloq":  # colloquial rows (tone3::COLLOQ_TAG) are kept apart and intern no syllable of the lexicon
                    add(row[0])
    return allsyl, single
