"""SLOWKEY-3 step 0 verdict (contract docs/contracts/digits-plain-reuse.md section 4, step 0), from the probe's rows files.

  python3 -I tools/slowkey3_judge0.py DIR          DIR holds arm1-chat-off.rows.tsv and arm1-formal-off.rows.tsv (pred_probe, feature pred-probe)
  python3 -I tools/slowkey3_judge0.py --self-test

Per profile, the last pass only: the mid keys whose last pending unit starts on a digit key and has length 2, key time >= the p90 of those keys;
for each, ratio = (sum of the key's Z lines' walk_ns) / (key time); the median ratio must be >= 0.5 in both profiles, and each profile needs at least
200 selected keys (fewer: STOP, the numbers are printed). "At least 200 keys" is read as the p90-and-above set. Prints PASS or STOP with the numbers.
Exit 0 PASS, 1 STOP, 2 malformed input.
"""
import math
import os
import statistics
import sys
import tempfile

# Standard (Dachen) layout: the symbols on digit keys (same set as judge-mba.py of SLOWKEY-1, pred_probe.rs `first_unit`).
DIGIT_SYMBOLS = set("ㄅㄉˇˋㄓˊ˙ㄚㄞㄢ")
PROFILES = ("chat", "formal")
THRESHOLD = 0.5
MIN_KEYS = 200
# Z columns (pred_probe.rs write_rows): Z m tail_syms closed lpd_ns lpz_run lpz_ns digit_branch bucket compat scan_ns score_ns walked chain walk_ns reused tail
Z_WALKED, Z_CHAIN, Z_WALK_NS = 12, 13, 14


def pct(v, q):
    s = sorted(v)
    return s[int(math.floor((len(s) - 1) * q + 0.5))]  # Rust's round (half away from zero), as pred_probe.rs `pct`


def load(path):
    """-> [(key ns, walk_ns sum, walked sum, chain sum)] for the digit-first, length-2, mid 'k' events of the last pass."""
    evs = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            c = line.rstrip("\n").split("\t")
            if c[0] == "E":
                if len(c) != 10:
                    raise ValueError(f"{path}: malformed E line: {line!r}")
                evs.append({"pass": int(c[2]), "ev": c[5], "cls": c[6], "ns": int(c[7]), "units": c[9], "walk": 0, "walked": 0, "chain": 0})
            elif c[0] == "Z":
                if len(c) <= Z_WALK_NS or not evs:
                    raise ValueError(f"{path}: malformed Z line (no walked/chain/walk_ns columns?): {line!r}")
                evs[-1]["walk"] += int(c[Z_WALK_NS])
                evs[-1]["walked"] += int(c[Z_WALKED])
                evs[-1]["chain"] += int(c[Z_CHAIN])
    if not evs:
        raise ValueError(f"{path}: no events")
    last = max(e["pass"] for e in evs)
    out = []
    for e in evs:
        if e["pass"] != last or e["ev"] != "k" or e["cls"] != "mid":
            continue
        u = e["units"].rsplit("+", 1)[-1]
        if u and u[0] in DIGIT_SYMBOLS and len(u) == 2:
            out.append((e["ns"], e["walk"], e["walked"], e["chain"]))
    return out


def judge_profile(keys):
    """-> (ok, line). keys from `load`."""
    if not keys:
        return False, "no digit-first length-2 mid keys"
    p90 = pct([k[0] for k in keys], 0.9)
    sel = [k for k in keys if k[0] >= p90]
    ratios = [k[1] / k[0] for k in sel if k[0] > 0]
    med = statistics.median(ratios) if ratios else float("nan")
    walked = statistics.median(k[2] for k in sel)
    chain = statistics.median(k[3] for k in sel)
    ok = len(sel) >= MIN_KEYS and med >= THRESHOLD
    why = "" if ok else (" (fewer than %d keys)" % MIN_KEYS if len(sel) < MIN_KEYS else " (median < %.1f)" % THRESHOLD)
    return ok, (
        f"keys {len(keys)} p90 {p90 / 1e6:.4f} ms selected {len(sel)}  walk/key median {med:.3f}  "
        f"walked median {walked:g} chain median {chain:g}  [>= {THRESHOLD} and >= {MIN_KEYS} keys]{why}"
    )


def judge(dirname, out):
    allok = True
    for p in PROFILES:
        ok, line = judge_profile(load(os.path.join(dirname, f"arm1-{p}-off.rows.tsv")))
        allok &= ok
        out.append(f"{p:<7} {line} {'ok' if ok else 'STOP'}")
    out.append("PASS" if allok else "STOP")
    return allok


def self_test():
    assert pct([3, 1, 2], 0.5) == 2 and pct(list(range(31)), 0.95) == 29
    d = tempfile.mkdtemp()
    try:
        def write(share, n=2200):
            for p in PROFILES:
                lines = []
                for i in range(n):
                    ns = 1_000_000 + i * 1000  # the top tenth is the selected set
                    lines.append(f"E\t{i}\t1\t1\t{i}\tk\tmid\t{ns}\t0\tㄅㄧ")
                    lines.append(f"D\trun\t{ns}")
                    lines.append(f"X\t{ns}\t0\t1")
                    lines.append(f"Z\t0\t2\t0\t0\t1\t{ns}\t0\t5\t3\t0\t0\t40\t7\t{int(ns * share)}\tㄅㄧ")
                    lines.append(f"E\t{n + i}\t1\t1\t{i}\tk\tmid\t{ns}\t0\tㄇㄧ")  # letter-first: ignored
                    lines.append(f"E\t{2 * n + i}\t1\t1\t{i}\tk\tdone\t{ns}\t0\tㄅㄧ")  # done: ignored
                lines.append("E\t9999\t0\t1\t1\tk\tmid\t5\t0\tㄅㄧ")  # an earlier pass: ignored
                with open(os.path.join(d, f"arm1-{p}-off.rows.tsv"), "w", encoding="utf-8") as f:
                    f.write("\n".join(lines) + "\n")

        write(0.6)
        out = []
        assert judge(d, out), out
        assert "walked median 40 chain median 7" in out[0], out
        write(0.4)
        out = []
        assert not judge(d, out) and out[-1] == "STOP", out
        write(0.6, n=1000)  # 1000 keys: p90 set of 100 < 200
        out = []
        assert not judge(d, out) and "fewer than 200" in out[0], out
        with open(os.path.join(d, "arm1-chat-off.rows.tsv"), "w", encoding="utf-8") as f:
            f.write("E\t0\t1\t1\t0\tk\tmid\t5\t0\tㄅㄧ\nZ\t0\t2\n")
        try:
            judge(d, [])
            raise AssertionError("an old-format Z line must be refused")
        except ValueError:
            pass
    finally:
        for name in os.listdir(d):
            os.remove(os.path.join(d, name))
        os.rmdir(d)
    print("self-test ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        sys.exit(0)
    if len(sys.argv) != 2:
        print(__doc__)
        sys.exit(2)
    try:
        res = []
        ok = judge(sys.argv[1], res)
    except (OSError, ValueError) as e:
        print(f"error: {e}")
        sys.exit(2)
    print("\n".join(res))
    sys.exit(0 if ok else 1)
