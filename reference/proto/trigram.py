"""Trigram level of the formal profile (docs/spec/decoder.md §3.4): reader, writer and scorer of SJT30001 and SJT30002 tables, and the decoder
with two history words. core/src/trigram.rs and core/src/lm.rs must agree with it score for score; the formulas are those the spec's numbers were measured with.

SJT30001 (little-endian), the table bound to one bigram model (tools/build_trigram.py writes it):
  magic        8 bytes  b"SJT30001"
  V            u32      vocabulary size of the bigram model it is bound to
  D            f64      absolute discount of the trigram level
  model_sha    32 bytes SHA-256 of the bigram .sjlm file (the table is meaningless for another model, like kn.sjkn)
  C            u32      number of (u, v) contexts that keep at least one entry
  E            u32      number of entries
  ctx_key      u64[C]   u * V + v for the two history word ids (u first), sorted ascending: one binary search finds a context
  ctx_total    u64[C]   the context's total count BEFORE pruning (the pruned mass goes to the back-off, like SJLM)
  ctx_off      u32[C+1] entry intervals
  next_id      u32[E]   ascending inside a context
  count        u32[E]   count (the table keeps counts >= the prune threshold)
Size = 64 + 20 * C + 8 * E bytes.

SJT30002 (little-endian): lossless two-level CSR + 3-byte u24 + u8/overflow + precomputed f64 back-off for deg >= 16.

Smoothing (interpolated absolute discounting, kept pre-prune totals):
  P3(w | u, v) = max(max(c(u,v,w) - D, 0) / t3(u,v) + back3(u,v) * P2(w | v), TRI_FLOOR * P2(w | v))   if the context (u, v) is stored
  P3(w | u, v) = P2(w | v)                                                       otherwise (also when u is unknown)
  back3(u,v)   = 1 - sum over KEPT entries (c - D) / t3(u,v),   t3 = the context's total BEFORE pruning
P2 is the bigram model's own probability (lm.py `prob`, class term included); with the Kneser-Ney side file loaded its pb is
substituted first, exactly as lm.py `word` does. The decoder: `decode3` is lm.decode with the state (u, v) = the last two words and
paths recombined on (surface, previous word, last word); the closing term is scored from (u, v) too, except that a one-word sentence that
starts from a left context (u unknown) closes with the bigram: u of the closing term is unknown as well (slice A2 (b'); two words or more: unchanged).
"""
import hashlib
import math
import mmap
import struct

import numpy as np

import lm as L

MAGIC = b"SJT30001"
MAGIC_V2 = b"SJT30002"
HEAD = struct.calcsize("<8sId32sII")    # 60
HEAD_V2 = struct.calcsize("<8sId32s9I")  # 88
BLOCK_SIZE = 64
HIGH_DEG_THR = 16
MAX_V_V2 = 1 << 24
D_TRI = 0.75   # the trigram discount, the same D as the bigram level
_D_TRI_BYTES = struct.pack("<d", D_TRI)
# The floor (docs/spec/decoder.md §3.4 slice A2):
# P3 never goes below TRI_FLOOR * P2, which caps the penalty a stored context gives a word it did not keep. core/src/trigram.rs has the same value.
TRI_FLOOR = 0.5


def _decode_u24(b, n, offset):
    if n == 0:
        return np.empty(0, dtype="<u4")
    buf = np.zeros((n, 4), dtype=np.uint8)
    buf[:, :3] = np.frombuffer(b, dtype=np.uint8, count=3 * n, offset=offset).reshape(n, 3)
    return buf.view("<u4").ravel()


def _encode_u24(arr):
    n = len(arr)
    if n == 0:
        return b""
    return np.asarray(arr, dtype="<u4").view(np.uint8).reshape(n, 4)[:, :3].tobytes()


def _check_strictly_ascending_in_groups(vals, off, group_deg, msg):
    n = len(vals)
    if n > 1:
        boundary = np.zeros(n, dtype=bool)
        boundary[off[:-1][group_deg > 0]] = True
        if ((vals[1:] <= vals[:-1]) & (~boundary[1:])).any():
            raise ValueError(msg)


def _compute_hi_back_bytes(off, tot, cnt, hi_idx):
    n_hi = len(hi_idx)
    if n_hi == 0:
        return b""
    off_hi_lo = off[:-1][hi_idx].tolist()
    off_hi_hi = off[1:][hi_idx].tolist()
    tot_hi = tot[hi_idx].tolist()
    vals = []
    for lo, hi, t_val in zip(off_hi_lo, off_hi_hi, tot_hi):
        kept = 0.0
        for c in cnt[lo:hi].tolist():
            kept += float(c) - D_TRI
        vals.append(1.0 - kept / float(t_val))
    return struct.pack(f"<{n_hi}d", *vals)


def _read_tri_v1(b):
    if len(b) < HEAD:
        raise ValueError("truncated SJT30001 header")
    magic, V, D, sha, C, E = struct.unpack_from("<8sId32sII", b, 0)
    if magic != MAGIC:
        raise ValueError("bad trigram magic")
    if D != D_TRI:   # the spec's constant (core/src/trigram.rs refuses any other value too)
        raise ValueError("trigram table has a discount other than 0.75")
    if len(b) != HEAD + 20 * C + 8 * E + 4:
        raise ValueError("trailing or missing bytes in trigram table")
    p = HEAD
    d = {"version": 1, "V": V, "D": D, "model_sha": sha, "C": C, "E": E}
    d["key"] = np.frombuffer(b, "<u8", C, p); p += 8 * C
    d["tot"] = np.frombuffer(b, "<u8", C, p); p += 8 * C
    d["off"] = np.frombuffer(b, "<u4", C + 1, p); p += 4 * (C + 1)
    d["nxt"] = np.frombuffer(b, "<u4", E, p); p += 4 * E
    d["cnt"] = np.frombuffer(b, "<u4", E, p); p += 4 * E
    return d


def _read_tri_v2(b):
    if len(b) < HEAD_V2:
        raise ValueError("truncated SJT30002 header")
    magic, V, D, sha, C, E, flags, U, n_ov_tot, n_ov_deg, n_ov_cnt, n_hi_back, reserved = struct.unpack_from("<8sId32s9I", b, 0)
    if magic != MAGIC_V2:
        raise ValueError("bad trigram magic")
    if not (1 <= V <= MAX_V_V2):
        raise ValueError("SJT30002 V out of range [1, 2^24]")
    if bytes(b[12:20]) != _D_TRI_BYTES:
        raise ValueError("trigram table has a discount other than 0.75")
    if C > V * V:
        raise ValueError("SJT30002 C exceeds V * V")
    if (flags & ~1) != 0:
        raise ValueError("SJT30002 has unknown flags bits")
    dense_u = flags & 1
    if dense_u:
        if U != V:
            raise ValueError("SJT30002 dense u index requires U == V")
    else:
        if U > V or U > C or (C == 0) != (U == 0):
            raise ValueError("SJT30002 invalid sparse U")
    if n_ov_tot > C or n_ov_deg > C or n_ov_cnt > E or n_hi_back > C:
        raise ValueError("SJT30002 overflow count out of bounds")
    if reserved != 0:
        raise ValueError("SJT30002 reserved header field must be 0")

    B = C // BLOCK_SIZE + 1
    u_idx_bytes = 4 * (V + 1) if dense_u else (4 * U + 4 * (U + 1))
    want_len = (
        HEAD_V2
        + u_idx_bytes
        + 3 * C
        + C + 4 * n_ov_tot + 8 * n_ov_tot
        + 4 * B + C + 4 * n_ov_deg + 4 * n_ov_deg
        + 3 * E + E + 4 * n_ov_cnt + 4 * n_ov_cnt
        + 4 * n_hi_back + 8 * n_hi_back
    )
    if len(b) != want_len:
        raise ValueError("SJT30002 length mismatch")

    p = HEAD_V2
    if dense_u:
        u_off = np.frombuffer(b, "<u4", V + 1, p); p += 4 * (V + 1)
        if int(u_off[0]) != 0 or int(u_off[V]) != C:
            raise ValueError("SJT30002 invalid dense u_off endpoints")
        u_deg = np.diff(u_off.astype(np.int64))
        if (u_deg < 0).any():
            raise ValueError("SJT30002 dense u_off not non-decreasing")
        u_col = np.repeat(np.arange(V, dtype=np.uint64), u_deg)
    else:
        u_id = np.frombuffer(b, "<u4", U, p); p += 4 * U
        u_off = np.frombuffer(b, "<u4", U + 1, p); p += 4 * (U + 1)
        if int(u_off[0]) != 0 or int(u_off[U]) != C:
            raise ValueError("SJT30002 invalid sparse u_off endpoints")
        if U > 0:
            if U > 1 and (u_id[1:] <= u_id[:-1]).any():
                raise ValueError("SJT30002 u_id not strictly ascending")
            if int(u_id[-1]) >= V:
                raise ValueError("SJT30002 u_id >= V")
        u_deg = np.diff(u_off.astype(np.int64))
        if (u_deg <= 0).any():
            raise ValueError("SJT30002 sparse u_off not strictly ascending")
        u_col = np.repeat(u_id.astype(np.uint64), u_deg) if U > 0 else np.empty(0, dtype="<u8")

    v = _decode_u24(b, C, p); p += 3 * C
    if C > 0:
        if int(v.max()) >= V:
            raise ValueError("SJT30002 v_u24 >= V")
        _check_strictly_ascending_in_groups(v, u_off, u_deg, "SJT30002 v_u24 not strictly ascending within u")
    key = (u_col * np.uint64(V) + v.astype(np.uint64)).astype("<u8")

    tot_low = np.frombuffer(b, np.uint8, C, p); p += C
    tot_ov_idx = np.frombuffer(b, "<u4", n_ov_tot, p); p += 4 * n_ov_tot
    tot_ov_val = np.frombuffer(b, "<u8", n_ov_tot, p); p += 8 * n_ov_tot
    if C > 0 and (tot_low == 0).any():
        raise ValueError("SJT30002 zero tot_low")
    if not np.array_equal(tot_ov_idx, np.flatnonzero(tot_low == 255)):
        raise ValueError("SJT30002 tot overflow index mismatch")
    if n_ov_tot > 0 and (tot_ov_val < 255).any():
        raise ValueError("SJT30002 tot overflow value < 255")
    tot = tot_low.astype("<u8")
    if n_ov_tot > 0:
        tot[tot_ov_idx] = tot_ov_val

    blk_starts = np.frombuffer(b, "<u4", B, p); p += 4 * B
    deg_low = np.frombuffer(b, np.uint8, C, p); p += C
    deg_ov_idx = np.frombuffer(b, "<u4", n_ov_deg, p); p += 4 * n_ov_deg
    deg_ov_val = np.frombuffer(b, "<u4", n_ov_deg, p); p += 4 * n_ov_deg
    if not np.array_equal(deg_ov_idx, np.flatnonzero(deg_low == 255)):
        raise ValueError("SJT30002 deg overflow index mismatch")
    if n_ov_deg > 0 and (deg_ov_val < 255).any():
        raise ValueError("SJT30002 deg overflow value < 255")
    deg = deg_low.astype(np.uint64)
    if n_ov_deg > 0:
        deg[deg_ov_idx] = deg_ov_val
    off64 = np.empty(C + 1, dtype=np.uint64)
    off64[0] = 0
    if C > 0:
        np.cumsum(deg, out=off64[1:])
    if int(off64[C]) != E:
        raise ValueError("SJT30002 sum of deg != E")
    off = off64.astype("<u4")
    if not np.array_equal(blk_starts, off[::BLOCK_SIZE]):
        raise ValueError("SJT30002 blk_starts mismatch")

    nxt = _decode_u24(b, E, p); p += 3 * E
    cnt_low = np.frombuffer(b, np.uint8, E, p); p += E
    cnt_ov_idx = np.frombuffer(b, "<u4", n_ov_cnt, p); p += 4 * n_ov_cnt
    cnt_ov_val = np.frombuffer(b, "<u4", n_ov_cnt, p); p += 4 * n_ov_cnt
    if E > 0:
        if int(nxt.max()) >= V:
            raise ValueError("SJT30002 next_u24 >= V")
        _check_strictly_ascending_in_groups(nxt, off, deg, "SJT30002 next_u24 not strictly ascending within context")
    if not np.array_equal(cnt_ov_idx, np.flatnonzero(cnt_low == 255)):
        raise ValueError("SJT30002 cnt overflow index mismatch")
    if n_ov_cnt > 0 and (cnt_ov_val < 255).any():
        raise ValueError("SJT30002 cnt overflow value < 255")
    cnt = cnt_low.astype("<u4")
    if n_ov_cnt > 0:
        cnt[cnt_ov_idx] = cnt_ov_val
    if C > 0 and E > 0:
        nz = deg > 0
        ctx_sum = np.zeros(C, dtype=np.uint64)
        ctx_sum[nz] = np.add.reduceat(cnt.astype(np.uint64), off[:-1][nz])
        if (ctx_sum > tot).any():
            raise ValueError("SJT30002 sum(count) > total")

    hi_idx = np.frombuffer(b, "<u4", n_hi_back, p); p += 4 * n_hi_back
    hi_back_off = p
    hi_back = np.frombuffer(b, "<f8", n_hi_back, p); p += 8 * n_hi_back
    if not np.array_equal(hi_idx, np.flatnonzero(deg >= HIGH_DEG_THR)):
        raise ValueError("SJT30002 hi_idx mismatch")
    want_bytes = _compute_hi_back_bytes(off, tot, cnt, hi_idx)
    if n_hi_back > 0 and bytes(b[hi_back_off:hi_back_off + 8 * n_hi_back]) != want_bytes:
        raise ValueError("SJT30002 hi_back bit-exact mismatch")

    return {
        "version": 2,
        "V": V,
        "D": D,
        "model_sha": sha,
        "C": C,
        "E": E,
        "key": key,
        "tot": tot,
        "off": off,
        "nxt": nxt,
        "cnt": cnt,
        "hi_idx": hi_idx,
        "hi_back": hi_back,
    }


def read_tri(b):
    if len(b) < 8:
        raise ValueError("bad trigram magic")
    magic = bytes(b[:8])
    if magic == MAGIC_V2:
        return _read_tri_v2(b)
    if magic == MAGIC:
        return _read_tri_v1(b)
    raise ValueError("bad trigram magic")


def write_tri_v2(d):
    V = int(d["V"])
    if not (1 <= V <= MAX_V_V2):
        raise ValueError("SJT30002 V out of range [1, 2^24]")
    D = float(d["D"])
    if struct.pack("<d", D) != _D_TRI_BYTES:
        raise ValueError("trigram table has a discount other than 0.75")
    sha = bytes(d["model_sha"])
    if len(sha) != 32:
        raise ValueError("model_sha must be 32 bytes")

    key_in = np.asarray(d["key"], dtype=np.uint64)
    tot_in = np.asarray(d["tot"], dtype=np.uint64)
    off_in = np.asarray(d["off"], dtype=np.int64)
    nxt_in = np.asarray(d["nxt"], dtype=np.int64)
    cnt_in = np.asarray(d["cnt"], dtype=np.int64)

    C = len(key_in)
    E = len(nxt_in)
    if C >= (1 << 32) or E >= (1 << 32):
        raise ValueError("C or E exceeds u32")
    if len(tot_in) != C or len(off_in) != C + 1 or len(cnt_in) != E:
        raise ValueError("inconsistent array lengths")
    if C > V * V:
        raise ValueError("C exceeds V * V")

    if C > 0:
        if C > 1 and (key_in[1:] <= key_in[:-1]).any():
            raise ValueError("key not strictly ascending")
        if int(key_in[-1]) >= V * V:
            raise ValueError("key >= V * V")
        if (tot_in == 0).any():
            raise ValueError("context total must be non-zero")
        V64 = np.uint64(V)
        u = (key_in // V64).astype(np.uint32)
        v = (key_in % V64).astype("<u4")
        is_new_u = np.empty(C, dtype=bool)
        is_new_u[0] = True
        is_new_u[1:] = u[1:] != u[:-1]
        u_starts = np.flatnonzero(is_new_u).astype("<u4")
        u_id = u[u_starts].astype("<u4")
        U = len(u_id)
        u_off_sparse = np.empty(U + 1, dtype="<u4")
        u_off_sparse[:U] = u_starts
        u_off_sparse[U] = C
    else:
        v = np.empty(0, dtype="<u4")
        u_id = np.empty(0, dtype="<u4")
        u_off_sparse = np.zeros(1, dtype="<u4")
        U = 0

    if 4 * (V + 1) <= 8 * U + 4:
        flags = 1
        U_hdr = V
        dense_counts = np.zeros(V, dtype=np.uint32)
        if U > 0:
            dense_counts[u_id] = np.diff(u_off_sparse.astype(np.int64))
        u_off_dense = np.empty(V + 1, dtype="<u4")
        u_off_dense[0] = 0
        np.cumsum(dense_counts, out=u_off_dense[1:])
        u_idx_bytes = u_off_dense.tobytes()
    else:
        flags = 0
        U_hdr = U
        u_idx_bytes = u_id.tobytes() + u_off_sparse.tobytes()

    tot_ov_mask = tot_in >= 255
    tot_ov_idx = np.flatnonzero(tot_ov_mask).astype("<u4")
    tot_ov_val = tot_in[tot_ov_idx].astype("<u8")
    tot_low = np.where(tot_ov_mask, 255, tot_in).astype(np.uint8)

    if int(off_in[0]) != 0 or int(off_in[C]) != E:
        raise ValueError("invalid off endpoints")
    deg_i64 = np.diff(off_in)
    if (deg_i64 < 0).any():
        raise ValueError("non-monotonic off")
    off = off_in.astype("<u4")
    deg = deg_i64.astype("<u4")
    blk_starts = off[::BLOCK_SIZE].astype("<u4")
    deg_ov_mask = deg >= 255
    deg_ov_idx = np.flatnonzero(deg_ov_mask).astype("<u4")
    deg_ov_val = deg[deg_ov_idx].astype("<u4")
    deg_low = np.where(deg_ov_mask, 255, deg).astype(np.uint8)

    if E > 0:
        if (nxt_in < 0).any() or (nxt_in >= V).any():
            raise ValueError("next id out of range [0, V)")
        if (cnt_in < 0).any() or (cnt_in >= (1 << 32)).any():
            raise ValueError("count out of u32 range")
        nxt = nxt_in.astype("<u4")
        cnt = cnt_in.astype("<u4")
        _check_strictly_ascending_in_groups(nxt, off, deg, "next ids not strictly ascending within context")
        if C > 0:
            nz = deg > 0
            ctx_sum = np.zeros(C, dtype=np.uint64)
            ctx_sum[nz] = np.add.reduceat(cnt.astype(np.uint64), off[:-1][nz])
            if (ctx_sum > tot_in).any():
                raise ValueError("context total below its kept counts")
    else:
        nxt = np.empty(0, dtype="<u4")
        cnt = np.empty(0, dtype="<u4")

    cnt_ov_mask = cnt >= 255
    cnt_ov_idx = np.flatnonzero(cnt_ov_mask).astype("<u4")
    cnt_ov_val = cnt[cnt_ov_idx].astype("<u4")
    cnt_low = np.where(cnt_ov_mask, 255, cnt).astype(np.uint8)

    hi_idx = np.flatnonzero(deg >= HIGH_DEG_THR).astype("<u4")
    n_hi_back = len(hi_idx)
    hi_back_bytes = _compute_hi_back_bytes(off, tot_in, cnt, hi_idx)

    header = struct.pack(
        "<8sId32s9I",
        MAGIC_V2, V, D_TRI, sha, C, E, flags, U_hdr,
        len(tot_ov_idx), len(deg_ov_idx), len(cnt_ov_idx), n_hi_back, 0,
    )
    return b"".join([
        header,
        u_idx_bytes,
        _encode_u24(v),
        tot_low.tobytes(), tot_ov_idx.tobytes(), tot_ov_val.tobytes(),
        blk_starts.tobytes(), deg_low.tobytes(), deg_ov_idx.tobytes(), deg_ov_val.tobytes(),
        _encode_u24(nxt),
        cnt_low.tobytes(), cnt_ov_idx.tobytes(), cnt_ov_val.tobytes(),
        hi_idx.tobytes(), hi_back_bytes,
    ])


def write_tri(d, version=1):
    if version == 2:
        return write_tri_v2(d)
    if version != 1:
        raise ValueError(f"unsupported trigram table version: {version}")
    C, E = len(d["key"]), len(d["nxt"])
    return b"".join([
        struct.pack("<8sId32sII", MAGIC, d["V"], d["D"], d["model_sha"], C, E),
        np.asarray(d["key"], "<u8").tobytes(), np.asarray(d["tot"], "<u8").tobytes(),
        np.asarray(d["off"], "<u4").tobytes(), np.asarray(d["nxt"], "<u4").tobytes(), np.asarray(d["cnt"], "<u4").tobytes()])


class TriTable:
    """A loaded SJT30001 or SJT30002 table (read-only views of the bytes); lookups are binary searches, a context's back-off weight is computed when first used."""

    def __init__(self, data, model_sha=None):
        d = read_tri(data)
        if model_sha is not None and d["model_sha"] != model_sha:
            raise ValueError("trigram table was built for another bigram model")
        self.V, self.D = d["V"], d["D"]
        self.key, self.tot, self.off, self.nxt, self.cnt = d["key"], d["tot"], d["off"], d["nxt"], d["cnt"]
        self._hi_idx = d.get("hi_idx")
        self._hi_back = d.get("hi_back")
        self._data = data        # keeps a memory map alive
        if len(self.key) > 0 and self.key.ctypes.data % 8:
            # The key array starts 60 bytes into SJT30001, so it is not 8-byte aligned; np.searchsorted would copy it on every call.
            self.key = np.array(self.key)
        self._back = {}

    @classmethod
    def from_path(cls, path, model_sha=None):
        with open(path, "rb") as f:
            return cls(mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ), model_sha)

    def find(self, ui, vi):
        """Index of context (ui, vi) or -1."""
        k = np.uint64(ui) * np.uint64(self.V) + np.uint64(vi)
        i = int(np.searchsorted(self.key, k))
        return i if i < len(self.key) and self.key[i] == k else -1

    def count(self, idx, wi):
        lo, hi = int(self.off[idx]), int(self.off[idx + 1])
        j = lo + int(np.searchsorted(self.nxt[lo:hi], wi))
        return int(self.cnt[j]) if j < hi and self.nxt[j] == wi else 0

    def back(self, idx):
        """1 - sum over the kept entries of (c - D) / t, t the pre-prune total of the context."""
        b = self._back.get(idx)
        if b is None:
            lo, hi = int(self.off[idx]), int(self.off[idx + 1])
            if self._hi_idx is not None and hi - lo >= HIGH_DEG_THR:
                k = int(np.searchsorted(self._hi_idx, idx))
                if k < len(self._hi_idx) and self._hi_idx[k] == idx:
                    b = float(self._hi_back[k])
                else:
                    b = 1.0 - float((self.cnt[lo:hi].astype(np.float64) - self.D).sum()) / float(self.tot[idx])
            else:
                b = 1.0 - float((self.cnt[lo:hi].astype(np.float64) - self.D).sum()) / float(self.tot[idx])
            self._back[idx] = b
        return b


class TriLM:
    """A lm.BigramLM plus an optional trigram table: lm.py's scoring functions with a second history word (u first; None is unknown)."""

    def __init__(self, lm, tri=None):
        self.lm, self.tri = lm, tri

    def _ctx(self, u, v):
        if self.tri is None or u is None:
            return -1
        ui, vi = self.lm.ids.get(u, -1), self.lm.ids.get(v, -1)
        return -1 if ui < 0 or vi < 0 else self.tri.find(ui, vi)

    def prob(self, u, v, w, pb):
        p = self.lm.prob(v, w, pb)
        idx = self._ctx(u, v)
        if idx < 0:
            return p
        tri = self.tri
        k = tri.count(idx, self.lm.ids.get(w, -1))
        t, back = float(tri.tot[idx]), tri.back(idx)
        p3 = (k - tri.D) / t + back * p if k else back * p
        return max(p3, TRI_FLOOR * p)

    def word(self, lam, u, v, w, lp):
        """lm.py BigramLM.word with the trigram level (same KN mix of the back-off distribution)."""
        lm = self.lm
        pb = 10 ** lp
        if lm.kn is not None:
            wi = lm.ids.get(w, -1)
            if wi >= 2:
                beta, np1, total = lm.kn
                pb = beta * np1[wi] / total + (1 - beta) * pb
        return lam * math.log10(self.prob(u, v, w, pb)) + (1 - lam) * lp

    def eos(self, lam, u, v):
        return lam * math.log10(self.prob(u, v, "</s>", self.lm.p_eos))


def start_state(start):
    """The history (u, v) of the first word: `<s>` is (<s>, <s>); any other word is (unknown, that word), so the first word is scored by the
    bigram alone (a left context supplies one word). `start` is what lm.decode takes as its `start`."""
    return ("<s>", "<s>") if start == "<s>" else (None, start)


def sha8(path):
    """The summary line's `+tri:<sha8>` is the SHA-256 of the table file (core/src/trigram.rs `tag`)."""
    return hashlib.sha256(open(path, "rb").read()).hexdigest()[:8]


def decode3(lex, syls, tri_lm, profile, beam=64, start="<s>", demote=True):
    """lm.decode with the history (u, v). Same state, arithmetic and order of operations; the recombination key adds the previous word."""
    table = getattr(lex, "demote", None) if demote else None
    lm, lam = tri_lm.lm, L.PROFILES[profile]
    su, sv = start_state(start)
    syls = tuple(syls); n = len(syls)
    hist = lambda ws: (su, sv) if not ws else ((ws[-2] if len(ws) >= 2 else sv), ws[-1])
    hyps = [[] for _ in range(n + 1)]; hyps[0] = [(0.0, ())]
    for i in range(1, n + 1):
        cand = {}
        for Ln in range(1, min(lex.max_len, i) + 1):
            key = syls[i - Ln:i]
            entries = lex.by_reading.get(key)
            if not entries or not hyps[i - Ln]:
                continue
            reading = "-".join(key) if table else None
            per_key = L.PER_KEY_SINGLE if Ln == 1 else L.ime.PER_KEY
            for word, lp in entries[:per_key]:
                d = L.demote_delta(table, reading, word)
                for s, ws in hyps[i - Ln]:
                    u, v = hist(ws)
                    sc = s + ((tri_lm.word(lam, u, v, word, lp) + L.WORD_PEN) - d)
                    ck = ("".join(ws) + word, v, word)   # the next score depends on the last two words
                    if ck not in cand or sc > cand[ck][0]:
                        cand[ck] = (sc, ws + (word,))
        hyps[i] = sorted(cand.values(), key=lambda x: -x[0])[:beam]
    out = []
    for s, ws in hyps[n]:
        u, v = hist(ws)
        if su is None and len(ws) == 1:   # (b') a one-word stretch from a left context: u of the closing term is unknown too
            u = None
        out.append((s + tri_lm.eos(lam * L.EOS_SCALE, u, v), ws))
    best, seen = [], set()
    for x in sorted(out, key=lambda x: -x[0]):
        surface = "".join(x[1])
        if surface not in seen:
            seen.add(surface)
            best.append(x)
    return best
