#!/usr/bin/env python3
"""Builds data/lexicon/english.tsv, the count table of "English or Zhuyin at the closing key" (docs/spec/english-mixed.md §16.5).
The reader of the table is reference/proto/english_score.py (`Table`) and core/src/english_auto.rs.

Inputs: the corpus the n-gram model is counted from, with its weights (docs/spec/models.md §4.1):
  --wiki DUMP         the first --articles (200,000) main-namespace articles, through bc.article_sentences        x1   source `wiki`
  --pool FILE ...     the colloquial pool, one sentence a line (native: never converted)                              x5   source `pool`
  --g0v FILE          g0v messages, `message id<TAB>sentence`                                                         x5   source `g0v`
  --forum-push FILE   forum push units, `board/article<TAB>sentence` (one line a sentence of the article's pushes)    x5   source `forum`
  --forum-body FILE   forum article bodies, the same shape                                                            x1   source `forum`
Only the documents of buckets 0-7 are read (tools/lib/english_tokens.py: the split and the token rule; the probes take buckets 8 and 9). The held-out
sentences (docs/spec/evaluation.md §5.4) are excluded with tools/holdout_guard's matcher as tools/build_digits.py does: a Han run that holds one is not
counted and gives no context, and no English token of a sentence with such a run is counted.

A sentence becomes units: segmented words and English tokens (english_tokens.tokens); everything else is a gap. The context v of a unit is the
scorer's: `lm.history(lm.context_key(the text before the unit))`, for an English token with the blanks before it skipped (`我用 ok` counts under 用,
as it is typed). A token must occur in three documents or more; one below that is not English for this table (not a unit either).

Rows (tab separated, sorted by bytes under the header lines):
  T  N                 the units: words and the tokens of the E rows, weighted
  N  N(E)              the tokens of the E rows, weighted (their sum)
  A  N                 the weighted count of the tokens the size cut removed (document frequency >= 3, count below k)
  D  v  N(v->E)  N(v)  v = the context of a token of the E rows; N(v) = units whose context is v
  E  e  N(e)           a token
  G  xyz  N            letter trigram TYPE counts over ^^word$ of every all-letter token with document frequency >= 3 (before the size cut), each once
  L  n  N              how many of those types have n letters, n in 5..32
Size: k = 1 first; while the file is over 6,000,000 bytes k goes up K_STEPS. E rows need N(e) >= k; D rows need N(v->E) >= k, except the `<s>` row and
rows with N(v) >= 1000, which stay. Past the last step the build stops (the table must fit).
The same inputs give the same bytes (integer counts, sorted rows).

  python3 tools/build_english.py --wiki DUMP --pool A.txt B.txt --g0v G.tsv --forum-push P.tsv --forum-body B.tsv --out data/lexicon/english.tsv
      [--procs N] [--holdout-rows FILE...] [--articles N] [--limit N] [--review FILE]
ENGLISH-LEX-200K: new words (count 1 each) bring the E rows to at least --target (200,000), on top of the corpus counts:
  --base FILE         for the measuring arms only: a built table whose T, N, D, E rows stand for the corpus counts, in place of the corpus inputs;
                      the output must be another file. The shipped table is built from the corpus.
  --brands FILE --programming FILE   the two CC0 lists (`word<TAB>category` rows), every word is an E row
  --wikidata FILE     optional: JSON {"Q1": {"label": str or null, "aliases": [str...]}}; label and aliases of the entries become E rows
  --esdb FILE --ngram DIR   ESDB word list (one word a line); its words are ranked by the all-years match_count of the Google Books English 1-gram
                      files in DIR (POS tails removed, lower-cased, summed); the most frequent are taken until the table has --target E rows.
                      The counts themselves never enter the table.
  --exclude FILE      a general exclusion list, one string a line: those strings are no E row and their counts are not in T and N
A new word is a token of the string rule [a-z][a-z0-9]{0,31} only; the others are listed in the report. G and L are computed over all-letter E rows.
Order of precedence when a word has several sources: corpus, brands list (nsi, wikidata, abbrev), programming list, Wikidata file, ESDB.

  python3 tools/build_english.py lists --nsi DIR [--nsi-world] --linguist FILE --homebrew FILE [--wikidata FILE...] [--exclude FILE] --brands-out FILE --programming-out FILE
      writes the two CC0 lists from the downloaded sources and tools/lib/english_seeds.py (the hand-written abbreviations and identifiers); the
      words the string rule refuses go to the `# excluded` section of the file. --exclude (the general exclusion list above): a source string with
      an excluded word as one of its [a-z0-9] tokens is in neither part of either list.
      --writings EXTRA --esdb FILE --names-english FILE: also rewrite the generated part of EXTRA (data/english-extra.txt, everything after the line
      WRITINGS_MARK; the hand-written part above it stays): for each brand-list word of the categories nsi, nsi-world, wikidata, the source spelling
      (an NSI name or tag, a Wikidata label or alias) whose lower case is the word, that is [A-Za-z]{3,32} with an upper-case letter, the most
      frequent one (ties: byte order); for the category abbrev, english_seeds.ABBREV_WRITINGS; none for a word the ESDB list has in lower case
      (an ordinary English word), of english_seeds.NO_WRITING (the chat abbreviations and a few ordinary words), of the hand-written part or of FILE.
  python3 tools/build_english.py wikidata-qids --nsi DIR --out FILE
      the Q numbers of the Taiwan brands (one a line), and the wbgetentities request URLs the query needs (wikidata_requests; this tool never sends them).

--limit N reads only the first N lines of every text input (a smoke run; the header says so). --review FILE writes the tokens to read before shipping:
the 200 most frequent E rows and 200 more drawn with random.Random(20261117), one token a line.
"""
import argparse
import bz2
import collections
import hashlib
import itertools
import multiprocessing as mp
import os
import json
import random
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
for _p in ("tools/lib", "tools", "reference/proto"):
    sys.path.insert(0, os.path.join(ROOT, *_p.split("/")))

import build_counts as bc  # noqa: E402
import english_seeds  # noqa: E402
import english_tokens as et  # noqa: E402
import lm as L  # noqa: E402

VERSION = "2"
TARGET = 200_000
NEW_COUNT = 1
WORD = re.compile(r"[a-z][a-z0-9]{0,31}")
ARTICLES = 200_000
MAX_BYTES = 6_000_000       # 10^6-based (as digits.tsv); 200,000 rows are about 3.7 MB
K_STEPS = (1, 2, 3, 5, 10, 20, 30, 50, 100, 200, 500, 1000)
COMMON = 1000               # N(v) at or above this keeps a D row whatever N(v->E) is
MIN_DOCS = 3
UNSEEN_MIN, MAX_LEN = 5, 32
WEIGHTS = {"wiki": 1, "pool": 5, "g0v": 5, "forum-push": 5, "forum-body": 1}
SOURCE_OF = {"wiki": "wiki", "pool": "pool", "g0v": "g0v", "forum-push": "forum", "forum-body": "forum"}
TABLE_BUCKETS = frozenset(range(8))
REVIEW_SEED = 20261117
SOS = "<s>"
PIECE = re.compile(r"([A-Za-z0-9]+)|(" + bc.HAN.pattern + ")")


def make_history(lm):
    cache = {}

    def hist(key):
        v = cache.get(key)
        if v is None:
            v = cache[key] = L.history(key, lm)
        return v
    return hist


def line_items(text, lex, hist, guard=None, push=False):
    """One sentence -> its units in order: ("w", word, v) and ("E", token, v). Everything else (marks, blanks, digits, a run that is no token,
    a Han run that cannot be segmented or is held out) is a gap: a context never reaches across one, because the context is read from the
    characters right before the unit."""
    held = [m.span() for m in bc.HAN.finditer(text) if guard is not None and guard.any(bc.fold(m.group()))]
    for a, b in held:   # a held-out run is a boundary for the contexts too: its characters never become a context
        text = text[:a] + "，" * (b - a) + text[b:]
    toks = {} if held else {a: (b, t) for a, b, t in et.tokens(text, push)}
    out = []

    def ctx(at):
        return hist(L.context_key(text[max(0, at - 2):at]))   # context_key looks at two characters at most

    for m in PIECE.finditer(text):
        if m.group(1):
            if m.start() in toks:
                out.append(("E", toks[m.start()][1], ctx(et.text_end_before(text, m.start()))))
            continue
        at = m.start()
        for w in bc.segment(lex, m.group(2)) or ():
            out.append(("w", w, ctx(at)))
            at += len(w)
    return out


class Counts:
    def __init__(self):
        self.words = 0                        # weighted word units
        self.ctx = collections.Counter()      # weighted word units whose context is v
        self.pair = collections.Counter()     # weighted (v, e)
        self.docs = {}                        # e -> up to MIN_DOCS document digests (8 bytes each): enough to know "three or more"

    def add_doc(self, digest, sentences, weight):
        """sentences: the item lists of one document."""
        key = digest[:8]
        for items in sentences:
            for it in items:
                if it[0] == "w":
                    self.words += weight
                    self.ctx[it[2]] += weight
                else:
                    self.pair[(it[2], it[1])] += weight
                    seen = self.docs.setdefault(it[1], set())
                    if len(seen) < MIN_DOCS:
                        seen.add(key)

    def merge(self, o):
        self.words += o.words
        self.ctx.update(o.ctx)
        self.pair.update(o.pair)
        for e, seen in o.docs.items():
            mine = self.docs.setdefault(e, set())
            for k in sorted(seen):   # a fixed order: which three are kept never matters, only how many
                if len(mine) < MIN_DOCS:
                    mine.add(k)


def totals(c):
    """-> ({e: weighted count}, the tokens with document frequency >= MIN_DOCS)."""
    n = collections.Counter()
    for (_, e), x in c.pair.items():
        n[e] += x
    return n, {e for e in n if len(c.docs.get(e, ())) >= MIN_DOCS}


class Base:
    """A built table read as the corpus counts: words = T - N, d = N(v->E), ctx = N(v) - N(v->E) (the word units alone), e = N(e). For the
    measuring arms (the current table plus one word list); the shipped table is built from the corpus."""

    def __init__(self, text):
        self.words, self.e, self.d, self.ctx, self.marks = 0, {}, {}, {}, set()
        t = n = 0
        for line in text.split("\n"):
            f = line.split("\t")
            if f[0] == "T":
                t = int(f[1])
            elif f[0] == "N":
                n = int(f[1])
            elif f[0] == "A" and int(f[1]):
                raise ValueError("a base table must have A = 0")
            elif f[0] == "D":
                self.d[f[1]], self.ctx[f[1]] = int(f[2]), int(f[3]) - int(f[2])
            elif f[0] == "E":
                self.e[f[1]] = int(f[2])
                if f[3:] == ["nopredict"]:
                    self.marks.add(f[1])
        self.words = t - n


def read_nopredict(path):
    """The nopredict list (one lower-case word a line, `#` comments) -> set of words. A word that breaks the string rule is an error."""
    out = set()
    for n, line in enumerate(open(path, encoding="utf-8"), 1):
        w = line.split("#", 1)[0].strip()
        if w:
            if not valid_word(w):
                raise ValueError(f"{path}:{n}: {w!r} is no table word")
            out.add(w)
    return out


def render(c, header, k=1, extra=(), exclude=frozenset(), nopredict=frozenset()):
    """The table text for min count k (see the module docstring). extra: new words (count NEW_COUNT each); exclude: strings that are no E row."""
    if isinstance(c, Base):
        if k != 1:
            raise ValueError("a base table is read at k = 1 only")
        if set(exclude) & set(c.e):
            raise ValueError("--exclude names E rows of the --base table: a base table has no per-word context counts to take them out of the D rows")
        n, english, words = collections.Counter(c.e), set(c.e), c.words
    else:
        n, english = totals(c)
        words = c.words
    exclude = set(exclude)
    english = english - exclude
    for e in extra:
        if e not in exclude:
            n[e] = NEW_COUNT
            english.add(e)
    kept = {e for e in english if n[e] >= k}
    if isinstance(c, Base):
        d, ctx = collections.Counter(c.d), collections.Counter(c.ctx)
        ctx.update(d)
    else:
        d, ctx = collections.Counter(), collections.Counter(c.ctx)
        for (v, e), x in c.pair.items():
            if e in kept:
                d[v] += x
                ctx[v] += x
    n_e = sum(n[e] for e in kept)
    rows = [f"T\t{words + n_e}", f"N\t{n_e}", f"A\t{sum(n[e] for e in english - kept)}", f"D\t{SOS}\t{d[SOS]}\t{ctx[SOS]}"]
    rows += [f"D\t{v}\t{x}\t{ctx[v]}" for v, x in d.items() if v != SOS and x >= k]
    rows += [f"D\t{v}\t{d[v]}\t{x}" for v, x in ctx.items() if v != SOS and x >= COMMON and d[v] < k]
    marked = set(nopredict) | (c.marks if isinstance(c, Base) else set())   # docs/spec/english-mixed.md §16.5: the optional fourth field
    rows += [f"E\t{e}\t{n[e]}" + ("\tnopredict" if e in marked else "") for e in kept]
    g, lens = collections.Counter(), collections.Counter()
    for e in english:
        if e.isalpha():
            x = "^^" + e + "$"
            for i in range(len(e) + 1):
                g[x[i:i + 3]] += 1
            if UNSEEN_MIN <= len(e) <= MAX_LEN:
                lens[len(e)] += 1
    rows += [f"G\t{t}\t{x}" for t, x in g.items()] + [f"L\t{m}\t{x}" for m, x in lens.items()]
    return header + "\n" + "".join(r + "\n" for r in sorted(set(rows), key=lambda r: r.encode("utf-8")))


def build_text(c, header_fn, extra=(), exclude=frozenset(), nopredict=frozenset()):
    """-> (text, k): the first k in K_STEPS whose table fits MAX_BYTES; (None, None) when even the last does not. With added words (extra) only
    k <= NEW_COUNT is tried: a higher k would drop every added word (their count is NEW_COUNT) while the build reported them, so the build stops."""
    for k in K_STEPS:
        if extra and k > NEW_COUNT:
            break
        text = render(c, header_fn(k), k, extra, exclude, nopredict)
        if len(text.encode("utf-8")) <= MAX_BYTES:
            return text, k
    return None, None


def review_list(text):
    """The tokens to read before shipping, from the E rows of the table as written (so after --exclude and with the added words): the 200
    most frequent (count, then the token) and 200 of the rest with random.Random(REVIEW_SEED)."""
    n = {f[1]: int(f[2]) for f in (line.split("\t") for line in text.split("\n")) if f[0] == "E"}
    kept = sorted(n, key=lambda e: (-n[e], e))
    rest = kept[200:]
    return kept[:200] + sorted(random.Random(REVIEW_SEED).sample(rest, min(200, len(rest))))


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def documents(kind, items, conv):
    """One batch -> [(digest, [sentence, ...])] grouped by document. kind `wiki`: items are (title, wikitext); else (document id, sentence)."""
    source, out = SOURCE_OF[kind], []
    if kind == "wiki":
        return [(et.doc_digest(source, title), list(bc.article_sentences(raw, conv))) for title, raw in items]
    for doc, group in itertools.groupby(items, key=lambda x: x[0]):
        out.append((et.doc_digest(source, doc), [s for _, s in group]))
    return out


def count_batch(kind, items, lex, conv, hist, guard, buckets=TABLE_BUCKETS):
    c = Counts()
    for digest, sents in documents(kind, items, conv):
        if digest[0] % 10 in buckets:
            c.add_doc(digest, [line_items(s, lex, hist, guard, push=kind == "forum-push") for s in sents], WEIGHTS[kind])
    return c


def _work(job):
    kind, items = job
    return count_batch(kind, items, bc._W["lex"], bc._W["conv"], bc._W["hist"], bc._W.get("guard"))


def history_words():
    """The words with a history record in the model: all `L.history` reads of it. The main process loads the model once (about 2 GiB in Python) and
    hands the workers this list, so a worker stays small."""
    import predict as P1
    lm, _ = P1.build_lm_lex()
    return sorted(w for w, i in lm.ids.items() if lm.ctx.get(i) is not None)


class HistoryOnly:
    """What `L.history` reads of a model, for the words of `history_words`."""

    def __init__(self, words):
        self.ids = dict.fromkeys(words, 0)
        self.ctx = {0: (1,)}


def _init(guard, words):
    """A worker process: bc's tables, and the contexts' history words."""
    bc._init(False, False, False, (), guard)
    bc._W["hist"] = make_history(HistoryOnly(words))


def text_items(kind, path, limit=None):
    """(document id, sentence) of a text input: the pool's id is the sentence, the others' the first column. Read raw: build_counts_text.lines
    keeps only the last column when the path contains ".tsv", which leaves every sentence of a g0v or forum file named that way empty."""
    with (bz2.open(path, "rt", encoding="utf-8") if path.endswith(".bz2") else open(path, encoding="utf-8")) as f:
        for line in itertools.islice(f, limit):
            line = line.rstrip("\n")
            if kind == "pool":
                yield line, line
            else:
                doc, _, s = line.partition("\t")
                yield doc, s


def jobs(a, size=2000):
    """(kind, batch) for every input in the fixed order wiki, pool, g0v, forum-push, forum-body. A batch never cuts a document's lines apart
    where they are adjacent in the file (the files are grouped by document)."""
    def cut(it):
        batch, last = [], None
        for doc, s in it:
            if len(batch) >= size and doc != last:
                yield batch
                batch = []
            batch.append((doc, s))
            last = doc
        if batch:
            yield batch

    if a.wiki:
        for b in bc.batches(((t, raw) for t, _, raw in bc.articles(a.articles, dump=a.wiki, meta=True))):
            yield "wiki", b
    for kind, paths in (("pool", a.pool or []), ("g0v", [a.g0v] if a.g0v else []), ("forum-push", [a.forum_push] if a.forum_push else []),
                        ("forum-body", [a.forum_body] if a.forum_body else [])):
        for p in paths:
            for b in cut(text_items(kind, p, a.limit)):
                yield kind, b


def in_order(pool, fn, tasks, inflight):
    """fn over tasks on the pool, results in task order, at most `inflight` tasks handed out and not yet taken: the inputs are never read far ahead of
    the workers (Pool.imap would queue a whole 1 GB file)."""
    pending = collections.deque()
    for t in tasks:
        pending.append(pool.apply_async(fn, (t,)))
        if len(pending) >= inflight:
            yield pending.popleft().get()
    while pending:
        yield pending.popleft().get()


def input_files(a):
    return [("wiki", a.wiki)] * bool(a.wiki) + [("pool", p) for p in a.pool or []] + [(k, p) for k, p in (("g0v", a.g0v), ("forum-push", a.forum_push), ("forum-body", a.forum_body)) if p]


def add_inputs(ap):
    ap.add_argument("--wiki", help="zhwiki-20261001-pages-articles.xml.bz2")
    ap.add_argument("--articles", type=int, default=ARTICLES)
    ap.add_argument("--pool", nargs="*", default=[], metavar="FILE", help="the colloquial pool's sentence files")
    ap.add_argument("--g0v", metavar="FILE")
    ap.add_argument("--forum-push", metavar="FILE")
    ap.add_argument("--forum-body", metavar="FILE")
    ap.add_argument("--limit", type=int, default=None, help="read only the first N lines of every text input (smoke runs)")
    ap.add_argument("--procs", type=int, default=max(1, (os.cpu_count() or 2) - 2))
    ap.add_argument("--holdout-rows", nargs="*", default=[], metavar="ROWS", help="held-out row files; none given = every .txt under eval/holdout/")


def valid_word(w):
    return WORD.fullmatch(w) is not None


# ---- ENGLISH-LEX-200K: the external sources -------------------------------------------------------------------------------------------------

def read_wordfile(path):
    """One word a line -> lower-cased unique words that pass the string rule, and the ASCII lines that do not (sorted)."""
    ok, blocked = set(), set()
    with open(path, encoding="utf-8") as f:
        for line in f:
            w = line.strip().lower()
            if valid_word(w):
                ok.add(w)
            elif w and w.isascii():
                blocked.add(w)
    return ok, blocked


def read_exclude(path):
    return {line.strip() for line in open(path, encoding="utf-8") if line.strip()}


def read_list(path):
    """A CC0 list -> ([(word, category)], [(word, category)] of the excluded section)."""
    rows, blocked = [], []
    section = rows
    for line in open(path, encoding="utf-8"):
        line = line.rstrip("\n")
        if line.startswith("# excluded"):
            section = blocked
        elif line and not line.startswith("#"):
            w, _, cat = line.partition("\t")
            section.append((w, cat))
    return rows, blocked


def write_list(path, title, sources, rows, blocked):
    """rows, blocked: {word: category}. Sorted by bytes; the header holds the source hashes."""
    src = " | ".join(f"{k} sha256={h} n={n}" for k, (h, n) in sources.items())
    out = [f"# {title} | CC0 | written by tools/build_english.py lists | {src}",
           "# a row is `word<TAB>category`: lower case, [a-z][a-z0-9]{0,31}, every word is an E row of data/lexicon/english.tsv"]
    out += [f"{w}\t{c}" for w, c in sorted(rows.items(), key=lambda x: x[0].encode())]
    out.append("# excluded: names the string rule does not take (word<TAB>category)")
    out += [f"{w}\t{c}" for w, c in sorted(blocked.items(), key=lambda x: x[0].encode())]
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out) + "\n")


def split_words(strings, cat, rows, blocked, exclude=frozenset()):
    """Lower-cased strings -> rows (valid, first category wins) or blocked (ASCII only: a Chinese name is no English word).
    A string with an excluded word as one of its [a-z0-9] tokens goes nowhere."""
    for t in strings:
        w = t.strip().lower()
        if exclude and not exclude.isdisjoint(re.findall(r"[a-z0-9]+", w)):
            continue
        if valid_word(w):
            rows.setdefault(w, cat)
        elif w and w.isascii():
            blocked.setdefault(w, cat)


NSI_NAME_TAGS = ("name", "brand", "brand:en", "name:en", "short_name", "official_name")


def nsi_taiwan(nsi_dir):
    """The items of name-suggestion-index/data/brands with "tw" in locationSet.include and not in .exclude, in file order."""
    return nsi_items(nsi_dir, "tw")


def nsi_items(nsi_dir, code):
    """The items with `code` ("tw", or "001" for worldwide) in locationSet.include and "tw" not in .exclude, in file order."""
    out = []
    for dirpath, dirs, files in sorted(os.walk(nsi_dir)):
        dirs.sort()
        for fn in sorted(files):
            if fn.endswith(".json"):
                with open(os.path.join(dirpath, fn), encoding="utf-8") as f:
                    for it in json.load(f).get("items", []):
                        ls = it.get("locationSet") or {}
                        low = lambda key: [x.lower() for x in ls.get(key, []) if isinstance(x, str)]   # an entry can also be a [lon, lat] circle
                        if code in low("include") and "tw" not in low("exclude"):
                            out.append(it)
    return out


def nsi_names(items):
    for it in items:
        yield it.get("displayName", "")
        for t in NSI_NAME_TAGS:
            yield it.get("tags", {}).get(t, "")


def nsi_qids(items):
    return sorted({it["tags"]["brand:wikidata"] for it in items if it.get("tags", {}).get("brand:wikidata")}, key=lambda q: int(q[1:]) if q[1:].isdigit() else 0)


def wikidata_requests(qids, size=50):
    """The wbgetentities URLs of the query (English labels and aliases, 50 entities a request). The caller sends them; this tool never does."""
    return ["https://www.wikidata.org/w/api.php?action=wbgetentities&format=json&props=labels%7Caliases&languages=en&ids=" + "%7C".join(qids[i:i + size])
            for i in range(0, len(qids), size)]


def wikidata_strings(path):
    """The wikidata JSON -> every English label and alias."""
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    out = []
    for q in sorted(data):
        v = data[q]
        out += ([v["label"]] if v.get("label") else []) + list(v.get("aliases") or [])
    return out


def linguist_names(path):
    """The language names: the unindented `Name:` keys of languages.yml (quotes removed)."""
    out = []
    for line in open(path, encoding="utf-8"):
        m = re.match(r"""^(?!\s|#|---)(?:"([^"]+)"|'([^']+)'|([^:]+)):\s*$""", line)
        if m:
            out.append(m.group(1) or m.group(2) or m.group(3))
    return out


def homebrew_names(path):
    with open(path, encoding="utf-8") as f:
        return [x["name"] for x in json.load(f) if x.get("name")]


WRITINGS_MARK = "# ---- 以下由 tools/build_english.py lists --writings 產生：品牌清單的字在來源裡的正式寫法（依來源分段），不要手改 ----"
WRITING = re.compile(r"[A-Za-z]{3,32}")
WRITING_HEADS = {"nsi": "# name-suggestion-index（台灣）", "nsi-world": "# name-suggestion-index（全球）", "wikidata": "# Wikidata",
                 "abbrev": "# 自擬縮寫（tools/lib/english_seeds.py 的 ABBREV_WRITINGS）"}


def table_lowers(text):
    """The lower cases of the writings of a writings-table text (lines that are not empty and not comments)."""
    return {l.strip().lower() for l in text.splitlines() if l.strip() and not l.startswith("#")}


def brand_writings(raw, brands, skip, abbrev=None):
    """raw: [(source string, category)] of the brand list's sources; brands: {word: category}; skip: lower cases that get no writing;
    abbrev: {word: writing} for the words of category abbrev (english_seeds.ABBREV_WRITINGS). -> {word: writing} (see the `lists --writings` usage)."""
    seen = collections.defaultdict(collections.Counter)
    for w, t in (abbrev or {}).items():
        if brands.get(w) == "abbrev" and w not in skip and WRITING.fullmatch(t) and t != w and t.lower() == w:
            seen[w][t] += 1
    for t, _cat in raw:
        t = t.strip()
        w = t.lower()
        if WRITING.fullmatch(t) and t != w and w in brands and brands[w] in WRITING_HEADS and brands[w] != "abbrev" and w not in skip:
            seen[w][t] += 1
    return {w: sorted(c.items(), key=lambda kv: (-kv[1], kv[0].encode()))[0][0] for w, c in seen.items()}


def write_writings(path, writings, brands):
    """Keep EXTRA's text up to and excluding WRITINGS_MARK, then the mark and the writings by category, byte order within each."""
    with open(path, encoding="utf-8") as f:
        text = f.read()
    hand = text.split("\n" + WRITINGS_MARK + "\n")[0].rstrip("\n") + "\n"
    out = [hand, "\n", WRITINGS_MARK, "\n"]
    for cat, head in WRITING_HEADS.items():
        ws = sorted((v for w, v in writings.items() if brands[w] == cat), key=lambda v: v.lower().encode())
        if ws:
            out += ["\n", head, "\n"] + [v + "\n" for v in ws]
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write("".join(out))


def make_lists(a):
    ex = frozenset(read_exclude(a.exclude)) if a.exclude else frozenset()
    items = nsi_taiwan(a.nsi)
    brands, b_blocked, prog, p_blocked = {}, {}, {}, {}
    raw = [(t, "nsi") for t in nsi_names(items)]
    split_words(nsi_names(items), "nsi", brands, b_blocked, ex)
    sources_b = {"name-suggestion-index": (hash_tree(a.nsi), len(items))}
    if a.nsi_world:
        world = nsi_items(a.nsi, "001")
        split_words(nsi_names(world), "nsi-world", brands, b_blocked, ex)
        raw += [(t, "nsi-world") for t in nsi_names(world)]
        sources_b["name-suggestion-index worldwide"] = (hash_tree(a.nsi), len(world))
    for i, path in enumerate(a.wikidata or []):
        strings = wikidata_strings(path)
        split_words(strings, "wikidata", brands, b_blocked, ex)
        raw += [(t, "wikidata") for t in strings]
        sources_b["wikidata" if i == 0 else f"wikidata{i + 1}"] = (sha256_file(path), len(strings))
    split_words(english_seeds.ABBREV, "abbrev", brands, b_blocked, ex)
    names = linguist_names(a.linguist)
    split_words(names, "linguist", prog, p_blocked, ex)
    brew = homebrew_names(a.homebrew)
    split_words(brew, "homebrew", prog, p_blocked, ex)
    split_words(english_seeds.PROGRAM_OWN, "own", prog, p_blocked, ex)
    sources_p = {"linguist": (sha256_file(a.linguist), len(names)), "homebrew": (sha256_file(a.homebrew), len(brew))}
    if a.exclude:
        sources_b["exclude"] = sources_p["exclude"] = (sha256_file(a.exclude), len(ex))
    for w in brands:
        b_blocked.pop(w, None)
    for w in prog:
        p_blocked.pop(w, None)
    write_list(a.brands_out, "english-brands.txt", sources_b, brands, b_blocked)
    write_list(a.programming_out, "english-programming.txt", sources_p, prog, p_blocked)
    if a.writings:
        if not (a.esdb and a.names_english):
            sys.exit("--writings needs --esdb and --names-english")
        with open(a.writings, encoding="utf-8") as f:
            hand = f.read().split("\n" + WRITINGS_MARK + "\n")[0]
        with open(a.names_english, encoding="utf-8") as f:
            skip = table_lowers(hand) | table_lowers(f.read())
        with open(a.esdb, encoding="utf-8") as f:     # the ESDB words written in lower case there (ordinary words); its proper nouns (IKEA, KFC) do not count
            skip |= {l.strip() for l in f if l.strip() and l.strip() == l.strip().lower()}
        writings = brand_writings(raw, brands, skip | english_seeds.NO_WRITING, english_seeds.ABBREV_WRITINGS)
        write_writings(a.writings, writings, brands)
        print(f"writings: {len(writings)} ({collections.Counter(brands[w] for w in writings)}) -> {a.writings}")
    print(f"brands: {len(brands)} rows ({collections.Counter(brands.values())}), {len(b_blocked)} excluded; "
          f"programming: {len(prog)} rows ({collections.Counter(prog.values())}), {len(p_blocked)} excluded")


def hash_tree(root):
    """SHA-256 over `relative path<TAB>file sha256` lines of every file under root, in byte order of the path."""
    h = hashlib.sha256()
    rels = sorted((os.path.relpath(os.path.join(d, f), root) for d, _, fs in os.walk(root) for f in fs), key=lambda r: r.encode())
    for r in rels:
        h.update(f"{r}\t{sha256_file(os.path.join(root, r))}\n".encode())
    return h.hexdigest()


# ---- Ngram ranking and the choice of new words -------------------------------------------------------------------------------------------

_WS = frozenset()


def _ngram_init(words):
    global _WS
    _WS = words


def _ngram_file(path):
    """-> (counts of the words in _WS summed over all years, sha256 of the file). gzip does the unpacking in a child process."""
    c = collections.Counter()
    p = subprocess.Popen(["gzip", "-dc", path], stdout=subprocess.PIPE)
    for line in p.stdout:
        t = line.split(b"\t", 3)
        w = t[0]
        i = w.rfind(b"_")
        if i > 0 and w[i + 1:].isupper():   # a part-of-speech tail (`word_NOUN`) is cut off and the counts are summed
            w = w[:i]
        w = w.lower()
        if w in _WS and len(t) > 2:
            c[w] += int(t[2])
    if p.wait():
        raise RuntimeError(f"gzip failed on {path}")
    return {k.decode(): v for k, v in c.items()}, sha256_file(path)


def ngram_counts(ngram_dir, words, procs):
    """-> ({word: total match_count}, sha256 over `name<TAB>sha256` lines, number of files)."""
    files = sorted(f for f in os.listdir(ngram_dir) if f.endswith(".gz"))
    total, h = collections.Counter(), hashlib.sha256()
    with mp.Pool(min(procs, 10), initializer=_ngram_init, initargs=(frozenset(w.encode() for w in words),)) as pool:
        for name, (c, sha) in zip(files, pool.imap(_ngram_file, [os.path.join(ngram_dir, f) for f in files])):
            total.update(c)
            h.update(f"{name}\t{sha}\n".encode())
            print(f"ngram {name}: {len(c)} words", flush=True)
    return dict(total), h.hexdigest(), len(files)


class Shortfall(Exception):
    pass


def pick_new(existing, groups, esdb, ngram, exclude, target=TARGET):
    """-> {new word: category}. existing: the E rows of the corpus counts; groups: [(category, words)] taken whole in this order; esdb: candidate words,
    taken by descending ngram count (then by the word) until existing + new has `target` rows. Excluded words are in no group and no row."""
    kept = set(existing) - set(exclude)
    new = {}
    for cat, words in groups:
        for w in sorted(set(words)):
            if w not in exclude and w not in kept and w not in new:
                new[w] = cat
    need = target - len(kept) - len(new)
    if need > 0:
        ranked = sorted((w for w in set(esdb) if w not in exclude and w not in kept and w not in new), key=lambda w: (-ngram.get(w, 0), w))
        if len(ranked) < need:
            raise Shortfall(f"{need - len(ranked)} short of {target}")
        new.update((w, "esdb") for w in ranked[:need])
    return new


def header(a, shas, k, ext=""):
    if a.base:
        first = open(a.base, encoding="utf-8").readline().strip()[2:]
        return (f"# english.tsv v{VERSION} | tools/build_english.py {VERSION} | k={k} | base sha256={shas[a.base]} ({first.split(' | ')[0]}){ext}")
    ins = " | ".join(f"{kind} sha256={shas[p]} x{WEIGHTS[kind]}" for kind, p in input_files(a))   # the kind and the hash, never a file name
    limit = f" | SMOKE limit={a.limit}" if a.limit else ""
    return (f"# english.tsv v{VERSION} | tools/build_english.py {VERSION} | k={k} min_docs={MIN_DOCS} buckets=0-7 articles={a.articles}{limit} | {ins} | holdout-guard=on\n"
            f"# segmentation lexicon bopomola-data.txt sha256={shas['lexicon']} overlay-add.tsv sha256={shas['overlay']} | context model bigram.sjlm sha256={shas['model']}{ext}")


def extension(a, existing, procs):
    """-> (new words {word: category}, header text, exclude set, report lines) of the ENGLISH-LEX-200K options."""
    exclude = read_exclude(a.exclude) if a.exclude else set()
    parts, groups, report = [], [], []
    if a.exclude:
        parts.append(f"exclude sha256={sha256_file(a.exclude)} n={len(exclude)}")
    for flag, path, order in (("brands", a.brands, ("nsi", "nsi-world", "wikidata", "abbrev")), ("programming", a.programming, ("linguist", "homebrew", "own"))):
        if path:
            rows, blocked = read_list(path)
            parts.append(f"{flag} sha256={sha256_file(path)} n={len(rows)}")
            by = collections.defaultdict(list)
            for w, cat in rows:
                if not valid_word(w):
                    raise ValueError(f"{flag} list: {w!r} is no word of the string rule")
                by[cat].append(w)
            unknown = set(by) - set(order)
            if unknown:
                raise ValueError(f"{flag} list: unknown categories {sorted(unknown)}")
            groups += [(cat, by[cat]) for cat in order]
            report.append(f"{flag} list: {len(rows)} rows, {len(blocked)} refused by the string rule")
    if a.wikidata:
        strings = wikidata_strings(a.wikidata)
        rows, blocked = {}, {}
        split_words(strings, "wikidata", rows, blocked)
        words = list(rows)
        parts.append(f"wikidata sha256={sha256_file(a.wikidata)} n={len(strings)}")
        groups.append(("wikidata", words))
        report.append(f"wikidata: {len(strings)} strings, {len(blocked)} refused by the string rule")
    esdb, ngram = set(), {}
    if a.esdb:
        esdb, blocked = read_wordfile(a.esdb)
        parts.append(f"esdb sha256={sha256_file(a.esdb)} n={len(esdb)}")
        report.append(f"esdb: {len(esdb)} words, {len(blocked)} refused by the string rule")
        if not a.ngram:
            raise ValueError("--esdb needs --ngram")
        ngram, sha, nfiles = ngram_counts(a.ngram, esdb, procs)
        parts.append(f"ngram sha256={sha} files={nfiles}")
    new = pick_new(existing, groups, esdb, ngram, exclude, a.target)
    return new, "".join(" | " + p for p in parts), exclude, report


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv and argv[0] == "lists":
        ap = argparse.ArgumentParser(prog="build_english.py lists")
        ap.add_argument("--nsi", required=True)
        ap.add_argument("--linguist", required=True)
        ap.add_argument("--homebrew", required=True)
        ap.add_argument("--wikidata", nargs="*", default=[], metavar="FILE")
        ap.add_argument("--nsi-world", action="store_true", help="also the brands whose locationSet includes 001 (worldwide)")
        ap.add_argument("--exclude", metavar="FILE", help="the general exclusion list: strings with an excluded token are in no list")
        ap.add_argument("--writings", metavar="EXTRA", help="data/english-extra.txt: rewrite its generated part (see the usage)")
        ap.add_argument("--esdb", metavar="FILE", help="with --writings: the ESDB word list (its words get no writing)")
        ap.add_argument("--names-english", metavar="FILE", help="with --writings: data/lexicon/names-english.txt (its words get no writing)")
        ap.add_argument("--brands-out", required=True)
        ap.add_argument("--programming-out", required=True)
        return make_lists(ap.parse_args(argv[1:]))
    if argv and argv[0] == "wikidata-qids":
        ap = argparse.ArgumentParser(prog="build_english.py wikidata-qids")
        ap.add_argument("--nsi", required=True)
        ap.add_argument("--out", required=True)
        a = ap.parse_args(argv[1:])
        qids = nsi_qids(nsi_taiwan(a.nsi))
        with open(a.out, "w", encoding="utf-8", newline="\n") as f:
            f.write("".join(q + "\n" for q in qids))
        return print(f"{len(qids)} Q numbers, {len(wikidata_requests(qids))} requests")
    ap = argparse.ArgumentParser()
    add_inputs(ap)
    ap.add_argument("--esdb", metavar="FILE")
    ap.add_argument("--ngram", metavar="DIR")
    ap.add_argument("--brands", metavar="FILE")
    ap.add_argument("--programming", metavar="FILE")
    ap.add_argument("--wikidata", metavar="FILE")
    ap.add_argument("--exclude", metavar="FILE")
    ap.add_argument("--nopredict", metavar="FILE", help="words whose E row gets the mark nopredict (left out of the English completions)")
    ap.add_argument("--target", type=int, default=TARGET)
    ap.add_argument("--base", metavar="FILE", help="a built table taken as the corpus counts: the measuring arms only (the shipped table is built from the corpus)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--review", metavar="FILE")
    a = ap.parse_args(argv)
    if bool(a.base) == bool(input_files(a)):
        ap.error("give --base or the corpus inputs, not both and not neither")
    if a.base and os.path.abspath(a.base) == os.path.abspath(a.out):
        ap.error("--out must not be the --base file")
    lexdir = os.path.join(ROOT, "data", "lexicon")
    if a.base:
        shas = {a.base: sha256_file(a.base)}
        with open(a.base, encoding="utf-8") as f:
            c = Base(f.read())
        existing = c.e
    else:
        guard = bc.guard_matcher(list(a.holdout_rows))   # before anything else is loaded; stops with path/line/field count only
        bc.load_conv()
        shas = {p: sha256_file(p) for _, p in input_files(a)}
        shas.update(lexicon=sha256_file(os.path.join(lexdir, "bopomola-data.txt")), overlay=sha256_file(os.path.join(lexdir, "overlay-add.tsv")),
                    model=sha256_file(os.path.join(ROOT, "data", "lm", "bigram.sjlm")))
        c = Counts()
        with mp.Pool(a.procs, initializer=_init, initargs=(guard, history_words())) as pool:
            for done, r in enumerate(in_order(pool, _work, jobs(a), 4 * a.procs), 1):
                c.merge(r)
                if done % 200 == 0:
                    print(f"~{done} batches, {c.words} word units, {len(c.docs)} token types", flush=True)
        existing = totals(c)[1]
    try:
        new, ext, exclude, report = extension(a, existing, a.procs)
    except Shortfall as e:
        sys.exit(f"STOP: {e}")
    nopred = read_nopredict(a.nopredict) if a.nopredict else set()
    if nopred:
        ext += f" | nopredict sha256={sha256_file(a.nopredict)} n={len(nopred)}"
    try:
        text, k = build_text(c, lambda k: header(a, shas, k, ext), new, exclude, nopred)
    except ValueError as e:
        sys.exit(f"STOP: {e}")
    if text is None:
        last = max(k for k in K_STEPS if k <= NEW_COUNT) if new else K_STEPS[-1]
        sys.exit(f"STOP: still over {MAX_BYTES} bytes at k = {last}" + (" (with added words only k <= NEW_COUNT is tried)" if new else ""))
    missing = sorted(w for w in nopred if f"\nE\t{w}\t" not in text)   # the header comes first, so every row follows a newline
    if missing:
        sys.exit(f"STOP: {len(missing)} nopredict words are no E row of the table: {missing[:10]}")
    with open(a.out, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    if a.review:
        if a.base:
            sys.exit("--review needs the corpus counts")
        with open(a.review, "w", encoding="utf-8", newline="\n") as f:
            f.write("".join(e + "\n" for e in review_list(text)))
    n, english = totals(c) if not a.base else (collections.Counter(c.e), set(c.e))
    kept = [e for e in english if e not in exclude and n[e] >= k]
    if not a.base:
        print(f"tw-clean: {bc.tw_clean_state()}")
    for line in report:
        print(line)
    cats = collections.Counter(new.values())
    print(f"E rows: corpus {len(kept)}, esdb {cats['esdb']}, nsi {cats['nsi']}, nsi-world {cats['nsi-world']}, wikidata {cats['wikidata']}, abbrev {cats['abbrev']}, "
          f"programming {cats['linguist'] + cats['homebrew'] + cats['own']} (linguist {cats['linguist']}, homebrew {cats['homebrew']}, own {cats['own']}), "
          f"total {len(kept) + len(new)}")
    print(f"k={k} bytes={len(text.encode('utf-8'))} sha256={sha256_file(a.out)}")


if __name__ == "__main__":
    main()
