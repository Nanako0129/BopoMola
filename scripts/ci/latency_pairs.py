#!/usr/bin/env python3
"""Per-key latency of a head tree against its base tree, key by key (.github/workflows/latency-report.yml; docs/spec/release-and-ci.md §9).

Both arms replay the same public rows with their own `shanjie-replay` over the precompiled files their own `shanjie-eval` builds, as a release
ships them. The arms alternate and swap order every round, one process at a time. A key's time in an arm is its least over the rounds, so the noise
of a shared runner mostly drops out while a key that is slow every time stays slow. Then the two arms are compared key by key.
The rerank is not timed by `--key-times`, so it runs once per row (`--rerank final`): after every key it would take most of the run.

A report, not a gate: exit 0 also when it says SLOWER. Exit 2 when anything could not be measured (a failed build or run, a time limit, a source that
is not `mmap`, a different number of rows, a cell without a paired key), so that a broken run never reads as "not slower".

  latency_pairs.py --base DIR --head DIR --rows NAME=FILE [--rows NAME=FILE ...] --out DIR [--rounds 5]
  latency_pairs.py --self-test
Each tree holds its data/lm and target/release/{shanjie-eval,shanjie-replay}. Writes OUT/result.md, OUT/result.json and every run's files.
"""
import argparse, json, os, subprocess, sys, tempfile

P99_RATIO = 1.15    # SLOWER when a cell's p99 ratio is above this: from 8 runs of one commit against itself, release-and-ci.md §9.2
SLOW_KEYS = 1       # SLOWER when a cell has more slow keys than this: same runs
SLOW_US, SLOW_TIMES = 1000, 2     # a slow key: head at least 1 ms and at least 2 times over base
SETTINGS = {"plain": [], "pred": ["--pred"]}
SOURCES = ["lexicon", "predidx", "capped", "lmidx", "digits"]
PACKIMG = "core/src/packimg.rs"     # a tree that has it builds and reads packs-default.sjpk (docs/spec/pack-layer-binary.md)
LOAD_DERIVED = "core/src/load_derived.rs"  # a tree that has it builds and reads load-derived.sjld (docs/spec/load-derived-binary.md)
T_BUILD, T_RUN = 600, 900     # seconds per command


class Broken(Exception):
    """Something could not be measured: no result."""


def parse_times(text):
    """`--key-times`: per row a `c` line, then its `k` lines. Returns one list of key times (µs) per row."""
    rows = []
    for n, line in enumerate(text.splitlines(), 1):
        kind, _, us = line.partition("\t")
        if kind not in ("c", "k") or not us.isdigit() or (kind == "k" and not rows):
            raise Broken("key times, line %d: %r" % (n, line))
        if kind == "c":
            rows.append([])
        else:
            rows[-1].append(int(us))
    return rows


def least(rounds):
    """Per key the least time over an arm's rounds. The replay is deterministic, so the rounds of one arm must have the same shape."""
    if len({tuple(len(r) for r in run) for run in rounds}) != 1:
        raise Broken("the rounds of one arm differ in rows or keys")
    return [[min(ts) for ts in zip(*row)] for row in zip(*rounds)]


def rank(values, pct):
    """Nearest-rank percentile."""
    v = sorted(values)
    return v[-(-len(v) * pct // 100) - 1]


def compare(base, head):
    """base, head: `least` of each arm. Rows whose key counts differ are left out and counted; keys never pair across rows."""
    if len(base) != len(head):
        raise Broken("base has %d rows, head %d" % (len(base), len(head)))
    pairs, left_out = [], []
    for i, (b, h) in enumerate(zip(base, head), 1):
        if len(b) != len(h):
            left_out.append((i, len(b), len(h)))
        else:
            pairs += [(i, k, x, y) for k, (x, y) in enumerate(zip(b, h), 1)]
    if not pairs:
        raise Broken("no key could be paired")
    bs, hs = [p[2] for p in pairs], [p[3] for p in pairs]
    slow = [p for p in pairs if p[3] - p[2] >= SLOW_US and p[3] >= SLOW_TIMES * p[2]]
    slow.sort(key=lambda p: p[2] - p[3])
    return {"keys": len(pairs), "left_out": left_out, "slow": len(slow), "slowest": slow[:10],
            "base": {n: rank(bs, p) for n, p in (("p50", 50), ("p95", 95), ("p99", 99), ("max", 100))},
            "head": {n: rank(hs, p) for n, p in (("p50", 50), ("p95", 95), ("p99", 99), ("max", 100))},
            "p99_ratio": rank(hs, 99) / max(rank(bs, 99), 1)}


def slower(cell, p99_ratio, slow_keys):
    return cell["p99_ratio"] > p99_ratio or cell["slow"] > slow_keys


def report(cells, p99_ratio, slow_keys, rounds):
    """The table in Markdown, and the names of the cells that are slower."""
    bad = [n for n, c in cells.items() if slower(c, p99_ratio, slow_keys)]
    left = sum(len(c["left_out"]) for c in cells.values())
    out = ["## Per-key latency, head against base: " + ("SLOWER" if bad else "not slower") + (", %d rows not compared" % left if left else ""), "",
           "Least of %d rounds per key, in µs, on this shared runner; the times are not those of a user's machine. Report only." % rounds, "",
           "| Rows, setting | Keys | p50 | p95 | p99 | Max | p99 ratio (limit %.2f) | Slow keys (limit %d) | |" % (p99_ratio, slow_keys),
           "|---|---|---|---|---|---|---|---|---|"]
    for name, c in cells.items():
        times = " | ".join("%d → %d" % (c["base"][n], c["head"][n]) for n in ("p50", "p95", "p99", "max"))
        out.append("| %s | %d | %s | %.2f | %d | %s |" % (name, c["keys"], times, c["p99_ratio"], c["slow"], "SLOWER" if name in bad else ""))
    for name, c in cells.items():
        if c["left_out"]:
            out += ["", "%s: %d rows left out, their key counts differ, which a replay without corrections should never show: %s"
                    % (name, len(c["left_out"]), ", ".join("row %d (%d, %d)" % r for r in c["left_out"][:10]))]
        if c["slowest"]:
            out += ["", "%s, slow keys (at least 1 ms and 2 times over base): %s"
                    % (name, ", ".join("row %d key %d (%d → %d)" % p for p in c["slowest"]))]
    return "\n".join(out) + "\n", bad


def check_sources(err, packimg=False, derived=False):
    """Every bundled file that has a precompiled form must have been read from it (including SJLM0002's embedded lmidx)."""
    lines = err.splitlines()
    for s in SOURCES + ["packimg"] * packimg:
        if "%s: source=mmap" % s not in lines:
            raise Broken("%s was not read from its precompiled file: %s" % (s, [l for l in lines if l.startswith(s + ":")]))
    for s in ["reading", "word-boost"] * derived:
        if "%s: source=file" % s not in lines:
            raise Broken("%s was not read from load-derived.sjld: %s" % (s, [l for l in lines if l.startswith(s + ":")]))


def run(name, cmd, cwd, out, secs):
    """Runs `cmd`, keeps its stdout and stderr in OUT and returns the stderr; Broken on a failure or at the time limit."""
    paths = [os.path.join(out, name + e) for e in (".out", ".err")]
    with open(paths[0], "w") as fo, open(paths[1], "w") as fe:
        try:
            rc = subprocess.run(cmd, cwd=cwd, stdout=fo, stderr=fe, timeout=secs).returncode
        except subprocess.TimeoutExpired:
            raise Broken("%s: over %d s" % (name, secs))
        except OSError as e:
            raise Broken("%s: %s" % (name, e))
    with open(paths[1], encoding="utf-8", errors="replace") as f:
        err = f.read()
    if rc != 0:
        raise Broken("%s: exit %d: %s" % (name, rc, err[-600:]))
    return err


def lm_needs_sjli(lm_path):
    with open(lm_path, "rb") as f:
        return f.read(8) == b"SJLM0001"


def precompiled(tree, arm, work, out):
    """The precompiled files a release adds to the text and model files, built by the tree's own CLI into WORK (scripts/test-predidx-mapped.sh does the same).
    The prediction index is built from a folder that already holds the lexicon image. Returns replay flags."""
    lex, tool, lm = os.path.join(work, arm), os.path.join(tree, "target/release/shanjie-eval"), os.path.join(tree, "data/lm/bigram.sjlm")
    os.makedirs(lex)
    src = os.path.join(tree, "data/lexicon")
    for f in os.listdir(src):
        if not f.endswith((".sjlx", ".sjpi", ".sjea", ".sjpk", ".sjld")):
            os.symlink(os.path.join(src, f), os.path.join(lex, f))
    sjlx, sjpi = (os.path.join(lex, f) for f in ("lexicon-core.sjlx", "predidx-core.sjpi"))
    run(arm + "-lexbin", [tool, "lexbin", "build", "--lexicon", lex, "--out", sjlx], tree, out, T_BUILD)
    run(arm + "-predidx", [tool, "predidx", "build", "--lexicon", lex, "--lm", lm, "--out", sjpi], tree, out, T_BUILD)
    flags = ["--lexicon-bin", sjlx, "--predidx-bin", sjpi]
    if lm_needs_sjli(lm):
        sjli = os.path.join(lex, "bigram.sjli")
        run(arm + "-lmidx", [tool, "lmidx", "build", "--lm", lm, "--out", sjli], tree, out, T_BUILD)
        flags += ["--lmidx-bin", sjli]
    if os.path.exists(os.path.join(tree, PACKIMG)):
        sjpk = os.path.join(lex, "packs-default.sjpk")
        run(arm + "-packimg", [tool, "packimg", "build", "--lexicon", lex, "--packs", os.path.join(tree, "data/packs"), "--lm", lm, "--out", sjpk], tree, out, T_BUILD)
        flags += ["--packimg-bin", sjpk]
    if os.path.exists(os.path.join(tree, LOAD_DERIVED)):
        sjld = os.path.join(lex, "load-derived.sjld")
        run(arm + "-loadderived", [tool, "loadderived", "build", "--lexicon", lex, "--packs", os.path.join(tree, "data/packs"), "--out", sjld], tree, out, T_BUILD)
        flags += ["--load-derived-bin", sjld]
    return flags


def measure(trees, sets, rounds, out):
    """trees: arm -> folder; sets: name -> rows file (one file for both arms). Returns cell name -> comparison."""
    cells = {}
    with tempfile.TemporaryDirectory() as work:
        pre = {arm: precompiled(tree, arm, work, out) for arm, tree in trees.items()}
        for s, rows in sets.items():
            for setting, extra in SETTINGS.items():
                got = {"base": [], "head": []}
                for r in range(rounds):
                    for arm in (("base", "head"), ("head", "base"))[r % 2]:
                        name = "%s-%s-r%d-%s" % (s, setting, r + 1, arm)
                        times = os.path.join(out, name + ".times")
                        err = run(name, [os.path.join(trees[arm], "target/release/shanjie-replay"), "--rows", rows, "--profile", "chat", "--rerank", "final",
                                         *extra, *pre[arm], "--key-times", times], trees[arm], out, T_RUN)
                        check_sources(err, "--packimg-bin" in pre[arm], "--load-derived-bin" in pre[arm])
                        with open(times) as f:
                            got[arm].append(parse_times(f.read()))
                cells["%s, %s" % (s, setting)] = compare(least(got["base"]), least(got["head"]))
                print("measured %s, %s" % (s, setting), flush=True)
    return cells


def self_test():
    def broken(f, *a):
        try:
            f(*a)
        except Broken:
            return True
        return False

    assert parse_times("c\t9\nk\t1\nk\t2\nc\t0\nk\t3\n") == [[1, 2], [3]]
    for bad in ("k\t1\n", "c\t1\nk\tx\n", "c\t1\nq\t2\n", "c\t1\n\n"):
        assert broken(parse_times, bad), bad
    # The least of the rounds, not the first or the last.
    assert least([[[5, 9], [7]], [[4, 8], [9]], [[6, 7], [8]]]) == [[4, 7], [7]]
    assert broken(least, [[[1, 2]], [[1]]])
    assert [rank(range(1, 201), p) for p in (50, 95, 99, 100)] == [100, 190, 198, 200] and rank([7], 99) == 7
    # Row 2 has other key counts: it is left out, and the keys of row 3 still pair with row 3.
    c = compare([[100, 100], [1, 1, 1], [500]], [[100, 1100], [1, 1], [1499]])
    assert c["keys"] == 3 and c["left_out"] == [(2, 3, 2)]
    # Slow: +1000 µs and 11 times. Not slow: +999 µs.
    assert c["slow"] == 1 and c["slowest"] == [(1, 2, 100, 1100)]
    # The other limit: +2999 µs but under 2 times; at exactly 2 times it is slow.
    assert compare([[3000]], [[5999]])["slow"] == 0 and compare([[3000]], [[6000]])["slow"] == 1
    assert broken(compare, [[1]], [[1], [1]]) and broken(compare, [[1]], [[1, 1]]) and broken(compare, [[]], [[]])
    same = compare([[10] * 100], [[10] * 100])
    tail = compare([[10] * 100], [[10] * 98 + [13, 13]])
    assert same["p99_ratio"] == 1 and tail["p99_ratio"] == 1.3 and tail["slow"] == 0
    assert not slower(same, 1.2, 0) and slower(tail, 1.2, 0) and not slower(tail, 1.3, 0) and slower(c, 1000, 0) and not slower(c, 1000, 1)
    text, bad = report({"a, plain": same, "a, pred": tail, "b, plain": c}, 1.2, 1, 5)
    assert bad == ["a, pred", "b, plain"] and text.startswith("## Per-key latency, head against base: SLOWER, 1 rows not compared\n") and "1 rows left out" in text
    assert "row 1 key 2 (100 → 1100)" in text and report({"a": same}, 1.2, 0, 5)[0].splitlines()[0].endswith(": not slower")
    ok = "".join("%s: source=mmap\n" % s for s in SOURCES)
    check_sources("asset_mode: memory\n" + ok)
    assert broken(check_sources, ok.replace("digits: source=mmap", "digits: source=text")) and broken(check_sources, "")
    check_sources(ok + "packimg: source=mmap\n", True)
    assert broken(check_sources, ok, True) and broken(check_sources, ok + "packimg: source=mixed\n", True)
    both = ok + "reading: source=file\nword-boost: source=file\n"
    check_sources(both, False, True)
    assert broken(check_sources, ok, False, True) and broken(check_sources, both.replace("reading: source=file", "reading: source=text"), False, True)
    assert broken(check_sources, both.replace("word-boost: source=file", "word-boost: source=mixed"), False, True)
    with tempfile.TemporaryDirectory() as d:
        assert run("ok", [sys.executable, "-c", "import sys; sys.stderr.write('e')"], d, d, 60) == "e"
        assert broken(run, "bad", [sys.executable, "-c", "raise SystemExit(1)"], d, d, 60)
        assert broken(run, "slow", [sys.executable, "-c", "import time; time.sleep(60)"], d, d, 0.2)
        assert broken(run, "none", [os.path.join(d, "missing")], d, d, 60)
        # A tree that cannot be measured ends with exit 2, not with a report.
        rc = subprocess.run([sys.executable, os.path.abspath(__file__), "--base", d, "--head", d, "--rows", "a=" + os.path.abspath(__file__),
                             "--out", os.path.join(d, "out")], capture_output=True).returncode
        assert rc == 2 and not os.path.exists(os.path.join(d, "out", "result.md"))
        twice = subprocess.run([sys.executable, os.path.abspath(__file__), "--base", d, "--head", d, "--rows", "a=x", "--rows", "a=y",
                                "--out", os.path.join(d, "out2")], capture_output=True, text=True)
        assert twice.returncode == 2 and "given twice" in twice.stderr
    print("latency_pairs self-test ok")


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--head", required=True)
    ap.add_argument("--rows", action="append", required=True, metavar="NAME=FILE")
    ap.add_argument("--out", required=True)
    ap.add_argument("--rounds", type=int, default=5)
    a = ap.parse_args()
    if a.rounds < 1:
        ap.error("--rounds must be at least 1")
    sets = {n: os.path.abspath(f) for n, _, f in (r.partition("=") for r in a.rows)}
    if len(sets) != len(a.rows):
        ap.error("--rows: a name is given twice")
    out = os.path.abspath(a.out)
    os.makedirs(out)
    try:
        for n, f in sets.items():
            if not n or not os.path.isfile(f):
                raise Broken("no rows file: %s=%s" % (n, f))
        cells = measure({"base": os.path.abspath(a.base), "head": os.path.abspath(a.head)}, sets, a.rounds, out)
    except (Broken, OSError) as e:     # a missing file or folder is "not measured" too
        print("::error title=Latency report::not measured: %s" % str(e).replace("\n", " "))
        sys.exit(2)
    text, bad = report(cells, P99_RATIO, SLOW_KEYS, a.rounds)
    with open(os.path.join(out, "result.md"), "w", encoding="utf-8") as f:
        f.write(text)
    with open(os.path.join(out, "result.json"), "w", encoding="utf-8") as f:
        json.dump(cells, f, indent=1)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            f.write(text)
    print(text)
    if bad:
        print("::warning title=Latency report::SLOWER in %s (report only, see the job summary)" % "; ".join(bad))


if __name__ == "__main__":
    main()
