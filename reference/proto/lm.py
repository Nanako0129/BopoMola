"""S2 參考實作：讀 tools/build_lm.py 產生的 bigram LM 檔，提供計分與帶 LM 的解碼。Rust 核心必須和它逐分數一致。

計分（profile 只差在 λ：chat 0.5、formal 0.7）：
  詞分數 = λ·log10 P(w | v) + (1 − λ)·lp，lp 是詞庫分數（疊加層詞先套上限，見 cap_overlay）
  P(w | v) = (c(v,w) − D) / t(v) + back(v) · 10^lp   若 v 有保留條目（c 為保留條目的次數，沒保留就是 0 項）
           = 10^lp                                  若 v 沒有保留條目
  back(v)  = 1 − Σ_保留條目 (c − D) / t(v)，Σ 依檔案中 next_id 遞增的順序逐項累加（浮點順序固定）
  句尾     = λ·log10 P(</s> | 最後一詞)，回退分布用 p_eos = eos_total / N
類別項（docs/spec/decoder.md §3.2，classes.sjc，格式見 tools/build_classes.py）：沒有保留條目的 (v, w)——包含 v 沒有前文條目——
  P(w | v) = back · ((1−μ)·pb + μ·Pc[c(v), c(w)]·emit(w))      v 或 w 沒有類別時維持 back · pb
  運算順序寫死：(1−μ)·pb + (μ·Pc)·emit，再乘 back；Rust 的 prob_c 必須逐位元相同。有保留條目的 bigram 不動。
解碼和 ime.decode 相同（每個位置保留 beam 個、依分數穩定排序、同一 surface 只在分數嚴格較高時取代），
v 是前一個詞（句首為 "<s>"）；走完後每條路徑加句尾項再穩定排序一次。
"""
import array
import bisect
import collections
import collections.abc
import copy
import hashlib
import math
import os
import re
import struct
import sys

import ime

PROFILES = {"chat": 0.75, "formal": 0.75}
FORMAL_KN_BETA = 1.0    # core/src/lm.rs FORMAL_KN_BETA: the formal profile's Kneser-Ney β (docs/spec/decoder.md §3.6); chat keeps the side file's
UNSEEN_OVERLAY_PENALTY = 1.0
WORD_PEN = -0.1         # core/src/lm.rs WORD_PEN: per-word decoder penalty (sentence decoding only, not prediction)
EOS_SCALE = 1.75        # core/src/lm.rs EOS_SCALE: end-of-sentence weight multiplier in sentence decoding
PER_KEY_SINGLE = 20     # core/src/lm.rs PER_KEY_SINGLE: 1-syllable per-reading candidate cap in LM decoding


CLASS_MAGIC = b"SJCL0001"
NO_CLASS = 0xFFFF
_SJLM_V2_MAGIC = b"SJLM0002"
_SJLM_V2_HEADER_FMT = "<8sIIIIQQdIIIII28s"
_SJLM_V2_HEADER_LEN = 96
_SJLM_V2_MAX_VOCAB = 1 << 24
_SJLM_V2_HI_BACK_MIN_DEG = 16


def _u32_arr(mv, off, n):
    a = array.array("I")
    a.frombytes(mv[off:off + 4 * n])
    if sys.byteorder != "little":
        a.byteswap()
    return a


def _u64_arr(mv, off, n):
    a = array.array("Q")
    a.frombytes(mv[off:off + 8 * n])
    if sys.byteorder != "little":
        a.byteswap()
    return a


def _f64_arr(mv, off, n):
    a = array.array("d")
    a.frombytes(mv[off:off + 8 * n])
    if sys.byteorder != "little":
        a.byteswap()
    return a


class _V2EdgeMap(collections.abc.Mapping):
    """Read-only dict-like view of one SJLM0002 context's edges `[lo, hi)` backed by flat `u32` arrays."""
    __slots__ = ("_edges", "_lo", "_hi", "_cnt_ov_idx", "_cnt_ov_val")

    def __init__(self, edges, lo, hi, cnt_ov_idx, cnt_ov_val):
        self._edges = edges
        self._lo = lo
        self._hi = hi
        self._cnt_ov_idx = cnt_ov_idx
        self._cnt_ov_val = cnt_ov_val

    def _count_at(self, j, packed):
        cl = packed >> 24
        if cl != 255:
            return cl
        k = bisect.bisect_left(self._cnt_ov_idx, j)
        return self._cnt_ov_val[k]

    def _find(self, w):
        lo, hi, edges = self._lo, self._hi, self._edges
        while lo < hi:
            mid = (lo + hi) >> 1
            mw = edges[mid] & 0x00FFFFFF
            if mw < w:
                lo = mid + 1
            elif mw > w:
                hi = mid
            else:
                return mid
        return -1

    def get(self, key, default=None):
        if not isinstance(key, int) or key < 0:
            return default
        j = self._find(key)
        if j < 0:
            return default
        return self._count_at(j, self._edges[j])

    def __getitem__(self, key):
        if not isinstance(key, int) or key < 0:
            raise KeyError(key)
        j = self._find(key)
        if j < 0:
            raise KeyError(key)
        return self._count_at(j, self._edges[j])

    def __contains__(self, key):
        return isinstance(key, int) and key >= 0 and self._find(key) >= 0

    def __len__(self):
        return self._hi - self._lo

    def __iter__(self):
        edges = self._edges
        for j in range(self._lo, self._hi):
            yield edges[j] & 0x00FFFFFF


class _V2CtxMap(collections.abc.Mapping):
    """Read-only dict-like view of SJLM0002 contexts (`v_id -> (t, back, entries)`) without materializing 18M dicts."""
    __slots__ = (
        "_V", "_C", "_D", "_dense_off", "_tot_low", "_tot_ov_idx", "_tot_ov_val",
        "_edges", "_cnt_ov_idx", "_cnt_ov_val", "_hi_idx", "_hi_back",
    )

    def __init__(self, V, C, D, dense_off, tot_low, tot_ov_idx, tot_ov_val, edges, cnt_ov_idx, cnt_ov_val, hi_idx, hi_back):
        self._V = V
        self._C = C
        self._D = D
        self._dense_off = dense_off
        self._tot_low = tot_low
        self._tot_ov_idx = tot_ov_idx
        self._tot_ov_val = tot_ov_val
        self._edges = edges
        self._cnt_ov_idx = cnt_ov_idx
        self._cnt_ov_val = cnt_ov_val
        self._hi_idx = hi_idx
        self._hi_back = hi_back

    def _row(self, v):
        lo, hi = self._dense_off[v], self._dense_off[v + 1]
        deg = hi - lo
        if deg == 0:
            return None
        tl = self._tot_low[v]
        if tl == 255:
            t = self._tot_ov_val[bisect.bisect_left(self._tot_ov_idx, v)]
        else:
            t = tl
        if deg >= _SJLM_V2_HI_BACK_MIN_DEG:
            back = self._hi_back[bisect.bisect_left(self._hi_idx, v)]
        else:
            D = self._D
            edges = self._edges
            kept_sum = 0.0
            for j in range(lo, hi):
                cl = edges[j] >> 24
                c = self._cnt_ov_val[bisect.bisect_left(self._cnt_ov_idx, j)] if cl == 255 else cl
                kept_sum += c - D
            back = 1.0 - kept_sum / t
        return (t, back, _V2EdgeMap(self._edges, lo, hi, self._cnt_ov_idx, self._cnt_ov_val))

    def get(self, key, default=None):
        if not isinstance(key, int) or key < 0 or key >= self._V:
            return default
        row = self._row(key)
        return default if row is None else row

    def __getitem__(self, key):
        if not isinstance(key, int) or key < 0 or key >= self._V:
            raise KeyError(key)
        row = self._row(key)
        if row is None:
            raise KeyError(key)
        return row

    def __contains__(self, key):
        return isinstance(key, int) and 0 <= key < self._V and self._dense_off[key] < self._dense_off[key + 1]

    def __len__(self):
        return self._C

    def __iter__(self):
        dense_off = self._dense_off
        for v in range(self._V):
            if dense_off[v] < dense_off[v + 1]:
                yield v


def kn_class_reps(vocab, cls):
    """每個異體類在詞彙表（id >= 2）裡的代表成員：類 tuple 裡第一個出現在 vocab[2:] 的成員（都沒有時為 None）。
    疊加層可能加入詞庫分數更高、但不在 bigram.sjlm 詞彙裡的異體，使 cls[w][0] 落在詞彙外；這裡改取第一個在詞彙裡的成員，避免整類漏數。"""
    known = set(vocab[2:])
    return {g: next((m for m in g if m in known), None) for g in set(cls.values())}


def kn_total(vocab, np1, cls):
    """ΣN′：id >= 2 的 N′ 相加，每個異體類只算類 tuple 裡第一個落在 vocab[2:] 的成員一次（docs/spec/models.md）。"""
    reps = kn_class_reps(vocab, cls)
    return sum(np1[i] for i in range(2, len(vocab)) if vocab[i] not in cls or reps[cls[vocab[i]]] == vocab[i])


def read_header(b):
    """The SJLM header and vocabulary of the file bytes `b` (`SJLM0001` or dense `SJLM0002`):
    (V, N, eos_total, D, vocab in id order, offset after the vocabulary).
    The one parser of this part (BigramLM and tools/build_trigram.py)."""
    magic = b[:8]
    if magic == b"SJLM0001":
        V, N, eos_total, D = struct.unpack_from("<IQQd", b, 8)
        p, vocab = 8 + struct.calcsize("<IQQd"), []
        for _ in range(V):
            (n,) = struct.unpack_from("<H", b, p); p += 2
            vocab.append(b[p:p + n].decode("utf-8")); p += n
        return V, N, eos_total, D, vocab, p
    if magic == _SJLM_V2_MAGIC:
        if len(b) < _SJLM_V2_HEADER_LEN:
            raise ValueError("truncated SJLM0002 header")
        (_, V, C, E, flags, N, eos_total, D, vocab_bytes, n_ov_uni, n_ov_tot, n_ov_cnt, n_hi_back, reserved) = struct.unpack_from(
            _SJLM_V2_HEADER_FMT, b, 0
        )
        if not (2 <= V <= _SJLM_V2_MAX_VOCAB) or C > V or flags != 0 or N == 0 or not (math.isfinite(D) and D > 0.0):
            raise ValueError("invalid SJLM0002 header")
        if n_ov_uni > V or n_ov_tot > C or n_ov_cnt > E or n_hi_back > C or reserved != b"\x00" * 28:
            raise ValueError("invalid SJLM0002 header counts/reserved")
        mv = memoryview(b)
        voff = _u32_arr(mv, _SJLM_V2_HEADER_LEN, V + 1)
        vstart = _SJLM_V2_HEADER_LEN + 4 * (V + 1)
        if voff[0] != 0 or voff[V] != vocab_bytes or vstart + vocab_bytes > len(b):
            raise ValueError("invalid SJLM0002 voff")
        vocab = [None] * V
        prev_wb = None
        for i in range(V):
            s, e = voff[i], voff[i + 1]
            if s > e or e > vocab_bytes:
                raise ValueError("invalid SJLM0002 voff range")
            wb = b[vstart + s:vstart + e]
            w = wb.decode("utf-8")
            if i == 0:
                if wb != b"<s>":
                    raise ValueError("SJLM0002 vocab[0] must be <s>")
            elif i == 1:
                if wb != b"</s>":
                    raise ValueError("SJLM0002 vocab[1] must be </s>")
            else:
                if wb == b"<s>" or wb == b"</s>" or (prev_wb is not None and wb <= prev_wb):
                    raise ValueError("SJLM0002 vocab order/sentinel error")
                prev_wb = wb
            vocab[i] = w
        return V, N, eos_total, D, vocab, vstart + vocab_bytes
    raise ValueError("bad magic")


class BigramLM:
    def __init__(self, path, classes=True, kn=None, kn_beta=None, kn_classes=None):
        """classes=True 讀同一個目錄的 classes.sjc（不存在、魔數、長度、模型雜湊不符都丟錯誤）；False 是明確不用類別項（--no-classes）。
        kn=側檔路徑（docs/spec/models.md、docs/spec/decoder.md §3.3）：Kneser-Ney 回退分布，id >= 2 的詞 pb = β·N′/ΣN′ + (1−β)·10^lp。
        SJKN0002：β 與 ΣN′ 取自檔頭；kn_beta 可不給，給了和檔頭不同就 ValueError；kn_classes 可不給，給了就用 kn_total 重算 ΣN′，和檔頭不同就 ValueError
        （lm_eval 每次都傳，這是 ΣN′ 這個預先彙總值在上游的檢查，Rust 只讀檔頭，只核對它夾在 max N′ 與 Σ N′ 之間）。
        SJKN0001（研究用舊檔，沒有 β 與 ΣN′）：一定要給 kn_beta（0 <= β <= 1）與 kn_classes（詞 -> 成員 tuple，第一個是代表，
        用 build_lm.variant_classes 算；沒有類就傳 {}），ΣN′ 每類只算一次（kn_total），否則 ValueError。
        沒給 kn 卻給了 kn_beta 或 kn_classes 也是 ValueError。"""
        b = open(path, "rb").read()
        V, self.N, self.eos_total, self.D, self.vocab, p = read_header(b)
        self.ids = {w: i for i, w in enumerate(self.vocab)}
        self.p_eos = self.eos_total / self.N
        if b[:8] == _SJLM_V2_MAGIC:
            self._parse_v2_body(b, V, p)
        else:
            self.uni = struct.unpack_from(f"<{V}Q", b, p); p += 8 * V
            (C,) = struct.unpack_from("<I", b, p); p += 4
            ctx = struct.unpack_from(f"<{C}I", b, p); p += 4 * C
            tot = struct.unpack_from(f"<{C}Q", b, p); p += 8 * C
            off = struct.unpack_from(f"<{C + 1}I", b, p); p += 4 * (C + 1)
            (E,) = struct.unpack_from("<I", b, p); p += 4
            nxt = struct.unpack_from(f"<{E}I", b, p); p += 4 * E
            cnt = struct.unpack_from(f"<{E}I", b, p); p += 4 * E
            assert p == len(b), "trailing bytes"
            self.ctx = {}   # v_id -> (t, back, {w_id: c})
            for i, v in enumerate(ctx):
                t, kept_sum, entries = tot[i], 0.0, {}
                for j in range(off[i], off[i + 1]):
                    entries[nxt[j]] = cnt[j]
                    kept_sum += cnt[j] - self.D
                self.ctx[v] = (t, 1.0 - kept_sum / t, entries)
        self.kn = None
        sha = hashlib.sha256(b).digest() if kn is not None or classes else None
        if kn is None and (kn_beta is not None or kn_classes is not None):
            raise ValueError("kn_beta / kn_classes given without kn")
        if kn is not None:
            self._load_kn(kn, sha, kn_beta, kn_classes)
        self.cls = None
        if classes:
            self._load_classes(os.path.join(os.path.dirname(os.path.abspath(path)), "classes.sjc"), sha)

    def _parse_v2_body(self, b, V, p):
        (_, _, C, E, _, _, _, D, vocab_bytes, n_ov_uni, n_ov_tot, n_ov_cnt, n_hi_back, _) = struct.unpack_from(
            _SJLM_V2_HEADER_FMT, b, 0
        )
        expected_len = (
            _SJLM_V2_HEADER_LEN + 4 * (V + 1) + vocab_bytes
            + V + 4 * n_ov_uni + 8 * n_ov_uni
            + 4 * (V + 1) + V + 4 * n_ov_tot + 8 * n_ov_tot
            + 4 * E + 4 * n_ov_cnt + 4 * n_ov_cnt
            + 4 * n_hi_back + 8 * n_hi_back
        )
        if len(b) != expected_len:
            raise ValueError(f"SJLM0002 length {len(b)} != expected {expected_len}")
        mv = memoryview(b)
        uni_low = mv[p:p + V]; p += V
        uni_ov_idx = _u32_arr(mv, p, n_ov_uni); p += 4 * n_ov_uni
        uni_ov_val = _u64_arr(mv, p, n_ov_uni); p += 8 * n_ov_uni
        if uni_low[0] != 0 or uni_low[1] != 0:
            raise ValueError("SJLM0002 sentinel unigram count must be 0")
        uni = list(uni_low)
        ov_k = 0
        for i in range(V):
            if uni_low[i] == 255:
                if ov_k >= n_ov_uni or uni_ov_idx[ov_k] != i or uni_ov_val[ov_k] < 255:
                    raise ValueError("SJLM0002 uni overflow mismatch")
                uni[i] = uni_ov_val[ov_k]
                ov_k += 1
        if ov_k != n_ov_uni:
            raise ValueError("SJLM0002 extra uni overflow entries")
        self.uni = tuple(uni)

        dense_off = _u32_arr(mv, p, V + 1); p += 4 * (V + 1)
        tot_low = bytes(mv[p:p + V]); p += V
        tot_ov_idx = _u32_arr(mv, p, n_ov_tot); p += 4 * n_ov_tot
        tot_ov_val = _u64_arr(mv, p, n_ov_tot); p += 8 * n_ov_tot
        edges = _u32_arr(mv, p, E); p += 4 * E
        cnt_ov_idx = _u32_arr(mv, p, n_ov_cnt); p += 4 * n_ov_cnt
        cnt_ov_val = _u32_arr(mv, p, n_ov_cnt); p += 4 * n_ov_cnt
        hi_idx = _u32_arr(mv, p, n_hi_back); p += 4 * n_hi_back
        hi_back_off = p
        hi_back = _f64_arr(mv, p, n_hi_back); p += 8 * n_hi_back
        assert p == len(b)
        if dense_off[0] != 0 or dense_off[1] != dense_off[2] or dense_off[V] != E:
            raise ValueError("SJLM0002 invalid dense_off")

        tot_ov_k = 0
        cnt_ov_k = 0
        hi_k = 0
        nonempty = 0
        for v in range(V):
            lo, hi = dense_off[v], dense_off[v + 1]
            if lo > hi:
                raise ValueError("SJLM0002 dense_off decreases")
            deg = hi - lo
            tl = tot_low[v]
            if deg == 0:
                if tl != 0:
                    raise ValueError("SJLM0002 non-zero tot for empty context")
                continue
            nonempty += 1
            if tl == 0:
                raise ValueError("SJLM0002 zero tot for non-empty context")
            if tl == 255:
                if tot_ov_k >= n_ov_tot or tot_ov_idx[tot_ov_k] != v or tot_ov_val[tot_ov_k] < 255:
                    raise ValueError("SJLM0002 tot overflow mismatch")
                t = tot_ov_val[tot_ov_k]
                tot_ov_k += 1
            else:
                t = tl
            kept_sum = 0.0
            edge_sum = 0
            prev_w = -1
            for j in range(lo, hi):
                packed = edges[j]
                w = packed & 0x00FFFFFF
                cl = packed >> 24
                if w >= V or cl == 0 or w <= prev_w:
                    raise ValueError("SJLM0002 bad edge")
                prev_w = w
                if cl == 255:
                    if cnt_ov_k >= n_ov_cnt or cnt_ov_idx[cnt_ov_k] != j or cnt_ov_val[cnt_ov_k] < 255:
                        raise ValueError("SJLM0002 cnt overflow mismatch")
                    c = cnt_ov_val[cnt_ov_k]
                    cnt_ov_k += 1
                else:
                    c = cl
                edge_sum += c
                kept_sum += c - D
            if edge_sum > t:
                raise ValueError("SJLM0002 edge sum exceeds total")
            if deg >= _SJLM_V2_HI_BACK_MIN_DEG:
                back = 1.0 - kept_sum / t
                if hi_k >= n_hi_back or hi_idx[hi_k] != v:
                    raise ValueError("SJLM0002 hi_idx mismatch")
                if struct.pack("<d", back) != bytes(mv[hi_back_off + 8 * hi_k:hi_back_off + 8 * (hi_k + 1)]):
                    raise ValueError("SJLM0002 hi_back bit mismatch")
                hi_k += 1
        if nonempty != C or tot_ov_k != n_ov_tot or cnt_ov_k != n_ov_cnt or hi_k != n_hi_back:
            raise ValueError("SJLM0002 context/overflow count mismatch")
        self.ctx = _V2CtxMap(
            V, C, D, dense_off, tot_low, tot_ov_idx, tot_ov_val,
            edges, cnt_ov_idx, cnt_ov_val, hi_idx, hi_back,
        )

    def _load_kn(self, path, model_sha, beta, cls):
        with open(path, "rb") as f:
            b = f.read()
        V = len(self.vocab)
        v2 = b[:8] == b"SJKN0002"
        head = 64 if v2 else 48
        if len(b) != head + 4 * V or not (v2 or b[:8] == b"SJKN0001"):
            raise ValueError(f"{path}: bad kn side file")
        if struct.unpack_from("<I", b, 8)[0] != V:
            raise ValueError(f"{path}: kn side file vocabulary size differs from the model")
        if b[12:44] != model_sha:
            raise ValueError(f"{path}: kn side file was built for another model")
        np1 = [n + 1 for n in struct.unpack_from(f"<{V}I", b, head)]
        if v2:
            file_beta, total = struct.unpack_from("<dQ", b, 48)
            if not 0.0 <= file_beta <= 1.0 or total == 0:
                raise ValueError(f"{path}: kn side file has beta outside [0, 1] or a zero total")
            if not max(np1[2:]) <= total <= sum(np1[2:]):   # 和 Rust add_kn 同一個檢查：每類只算一次的總和夾在最大值與全部相加之間
                raise ValueError(f"{path}: kn side file total is incompatible with its N array")
            if beta is not None and beta != file_beta:
                raise ValueError(f"{path}: kn_beta differs from the side file's beta")
            if cls is not None and kn_total(self.vocab, np1, cls) != total:
                raise ValueError(f"{path}: kn side file total differs from kn_total")
            self.kn = (file_beta, np1, total)
        else:
            if cls is None or beta is None or not 0.0 <= beta <= 1.0:
                raise ValueError("SJKN0001 needs kn_classes and 0 <= kn_beta <= 1")
            self.kn = (beta, np1, kn_total(self.vocab, np1, cls))

    def _load_classes(self, path, model_sha):
        with open(path, "rb") as f:
            b = f.read()
        # 檢查和 Rust 的 Lm::parse_with_classes 相同；用 ValueError 而不是 assert，python3 -O 也照樣擋。
        def bad(why):
            raise ValueError(f"{path}: {why}")
        if len(b) < 56 or b[:8] != CLASS_MAGIC:
            bad("bad classes magic")
        if b[8:40] != model_sha:
            bad("classes.sjc was built for another model")
        K, self.mu, V = struct.unpack_from("<IdI", b, 40)
        K3 = K + 3
        if V != len(self.vocab):
            bad("classes.sjc vocabulary size differs from the model")
        p = 40 + struct.calcsize("<IdI")
        if len(b) != p + V * 10 + K3 * K3 * 8:
            bad("bad classes length")
        self.cls = struct.unpack_from(f"<{V}H", b, p); p += 2 * V
        self.emit = struct.unpack_from(f"<{V}d", b, p); p += 8 * V
        self.Pc = struct.unpack_from(f"<{K3 * K3}d", b, p)
        self.K3 = K3
        if not 0.0 <= self.mu <= 1.0 or any(c != 0xFFFF and c >= K3 for c in self.cls) \
                or not all(0.0 <= x <= 1.0 for x in self.emit) or not all(0.0 <= x <= 1.0 for x in self.Pc):
            bad("classes.sjc has a value out of range")

    def prob(self, v, w, pb):
        vi, wi = self.ids.get(v, -1), self.ids.get(w, -1)
        c = self.ctx.get(vi)
        if c is None:
            back = 1.0
        else:
            t, back, entries = c
            k = entries.get(wi, 0)
            if k:
                return (k - self.D) / t + back * pb
        if self.cls is not None and vi >= 0 and wi >= 0:
            cv, cw = self.cls[vi], self.cls[wi]
            if cv != NO_CLASS and cw != NO_CLASS:
                return back * ((1 - self.mu) * pb + self.mu * self.Pc[cv * self.K3 + cw] * self.emit[wi])
        return back * pb

    def word(self, lam, v, w, lp):
        pb = unigram_back(self, w, lp)
        return lam * math.log10(self.prob(v, w, pb)) + (1 - lam) * lp

    def eos(self, lam, v):
        return lam * math.log10(self.prob(v, "</s>", self.p_eos))

    def count(self, w):
        i = self.ids.get(w)
        return self.uni[i] if i is not None else 0


def profile_lm(lm, profile):
    """lm as `profile` scores with it (core `Lm::scoring`): formal takes FORMAL_KN_BETA instead of the side file's β, chat keeps the file's.
    A shallow copy, so one loaded model serves both profiles; a model without a side file is returned as is."""
    if profile != "formal" or lm.kn is None:
        return lm
    out = copy.copy(lm)
    out.kn = (FORMAL_KN_BETA,) + lm.kn[1:]
    return out


def unigram_back(lm, w, lp):
    """The single-word back-off term of `word`: 10^lp, blended with the KN side file's continuation probability when the model has one.
    Takes any object with `kn` and `ids` (digits_score.py uses it with the same model)."""
    pb = 10 ** lp
    if lm.kn is not None:
        wi = lm.ids.get(w, -1)
        if wi >= 2:
            beta, np1, total = lm.kn
            pb = beta * np1[wi] / total + (1 - beta) * pb
    return pb


DEMOTE_TSV = os.path.join(ime._LEXDIR, "demote.tsv")


def cap_overlay(lex, overlay_words, lm, demote_path=DEMOTE_TSV, pack_words=frozenset(), unseen_pack_words=frozenset()):
    """疊加層詞的分數取 min(lp, log10(c/N))；語料沒見過的扣 UNSEEN_OVERLAY_PENALTY。回傳新的 Lexicon。
    回傳的詞庫帶著降權表 `demote`（預設從 data/lexicon/demote.tsv 載入並對照詞庫，decode 預設套用；
    demote_path=None 是沒有表，只給用自訂小詞庫的測試）。
    pack_words：選用詞包裡標 `acg-oov` 的強制詞（docs/spec/decoder.md §2.5）：不封頂、不扣罰分，分數就是詞包給的；
    decode 把它們當模型不認識的詞。集合只給 decode 查（`out.pack`），這裡不載入詞包檔。
    unseen_pack_words：其他詞包詞（第 1b 節：照 main 封頂）；其中語料沒見過的不扣 UNSEEN_OVERLAY_PENALTY（core 的 `with_packs` 同一條）。"""
    out = ime.Lexicon.__new__(ime.Lexicon)
    out.by_reading, out.by_word, out.max_len = collections.defaultdict(list), {}, lex.max_len
    out.pack = frozenset(pack_words)
    out.pred_excl = getattr(lex, "pred_excl", set())
    for key, entries in lex.by_reading.items():
        for w, lp in entries:
            if w in overlay_words and w not in out.pack:
                c = lm.count(w)
                lp = min(lp, math.log10(c / lm.N)) if c else lp if w in unseen_pack_words else lp - UNSEEN_OVERLAY_PENALTY
            out.by_reading[key].append((w, lp))
            if w not in out.by_word or lp > out.by_word[w][1]:
                out.by_word[w] = (key, lp)
    for k in out.by_reading:
        out.by_reading[k].sort(key=lambda x: -x[1])
    # 異體排序表再套一次，這次對封頂後的分數（docs/spec/decoder.md §2.3）：封頂可能又把疊加層的常用寫法壓到少用寫法下面。
    out.variants = getattr(lex, "variants", [])
    ime.apply_variants(out, out.variants)
    out.demote = load_demote(demote_path, out) if demote_path else {}
    return out


_HAN = ((0x3400, 0x4DBF), (0x4E00, 0x9FFF), (0xF900, 0xFAFF), (0x20000, 0x2A6DF), (0x2A700, 0x2EBEF),
        (0x30000, 0x3134F), (0x2F800, 0x2FA1F), (0x3007, 0x3007))


def context_key(prefix):
    """core/src/learn.rs context_key：尾端連續漢字、最多 2 字；沒有就是 ""（Rust 回傳哨兵，這裡用空字串）。"""
    tail = []
    for c in reversed(prefix):
        if not any(a <= ord(c) <= b for a, b in _HAN) or len(tail) == 2:
            break
        tail.append(c)
    return "".join(reversed(tail))


def history(left, lm):
    """docs/spec/decoder.md §4.3：前文 left（context_key 的結果）決定第一個詞的歷史詞。依序試整段、最後 1 字，
    第一個在模型裡有 bigram 歷史紀錄的就是；都沒有（或 left 為空）是 "<s>"。沒有歷史紀錄的詞仍有類別
    （S2k），本來可以經類別項影響下一個詞；不用它，因為 S2k 第一段是照這條規則量的，改了是新實驗。"""
    for x in (left, left[-1:]):
        if x and lm.ctx.get(lm.ids.get(x, -1)) is not None:
            return x
    return "<s>"


_EDGE = (" ", "\t", "\r", "\x0b", "\x0c", "\u00a0")  # 核心 DEMOTE_EDGE：欄位頭尾不可有這些
_DECIMAL = re.compile(r"[0-9]+(\.[0-9]+)?\Z", re.ASCII)  # 核心 plain_decimal：float() 會收的 "2_0"、"١" 之類都不收


def parse_demote(text):
    """降權表（docs/spec/decoder.md §2.4）的格式：回傳 [(讀音或 "*", 詞, δ)]。規則和核心的
    Demote::parse 一樣嚴格：5 個非空欄位、欄位頭尾沒有空白、δ 是 [0-9]+ 或 [0-9]+.[0-9]+ 且有限、為正，
    同一個（讀音, 詞）不可重複。行以 "\n" 結束（前面可有一個 "\r"，最後一行沒有 "\n" 時不剝）；
    空行與 # 行略過。違反就丟 ValueError。"""
    lines = text.split("\n")
    rows, seen = [], set()
    for i, line in enumerate(lines):
        if i < len(lines) - 1 and line.endswith("\r"):
            line = line[:-1]
        if not line or line[0] == "#":
            continue
        f = line.split("\t")
        if len(f) != 5 or any(not x or x.startswith(_EDGE) or x.endswith(_EDGE) for x in f):
            raise ValueError("bad demote row")
        reading, word, delta = f[0], f[1], f[2]
        if not _DECIMAL.match(delta):
            raise ValueError("bad demote row")
        d = float(delta)
        if not (math.isfinite(d) and d > 0) or (reading, word) in seen:
            raise ValueError("bad demote row")
        seen.add((reading, word))
        rows.append((reading, word, d))
    return rows


def load_demote(path, lex):
    """讀降權表並對照詞庫 lex（ime.Lexicon 或 cap_overlay 的結果）：{(讀音, 詞): δ}，讀音以 "-" 相接，
    "*" 是所有讀音。除了格式錯，某一列在詞庫裡找不到這個讀音下的這個詞（"*" 是找不到這個詞）也丟 ValueError
    （核心同樣讓引擎建立失敗）。"""
    with open(path, encoding="utf-8", newline="") as f:
        rows = parse_demote(f.read())
    for reading, word, _ in rows:
        if reading == "*":
            ok = word in lex.by_word
        else:
            ok = any(w == word for w, _ in lex.by_reading.get(tuple(reading.split("-")), ()))
        if not ok:
            raise ValueError("demote row matches no lexicon entry")
    return {(r, w): d for r, w, d in rows}


def demote_delta(demote, reading, word):
    """特定讀音優先於 "*"；沒有就 0.0。demote 為 None 或空表時永遠是 0.0。"""
    if not demote:
        return 0.0
    d = demote.get((reading, word))
    return d if d is not None else demote.get(("*", word), 0.0)


_NO_ID = "\x00"  # in no vocabulary: `Lm.prob` and `unigram_back` see id -1


def decode(lex, syls, lm, profile, beam=64, start="<s>", demote=True):
    """demote：是否套用 lex.demote（cap_overlay 從 data/lexicon/demote.tsv 載入，預設開，和核心的 decode 一樣）；
    False 就逐位元等於沒有這張表。詞項分數 = lm.word(...) − δ；要試哪些詞條仍依原本的分數。"""
    table = getattr(lex, "demote", None) if demote else None
    lam = PROFILES[profile]
    # pack-oov: an optional-pack word is unknown to the model (the Rust CappedLexicon::model_id); a string no vocabulary holds is unknown.
    pack = getattr(lex, "pack", ())
    m = lambda w: _NO_ID if w in pack else w
    start = m(start)
    syls = tuple(syls); n = len(syls)
    hyps = [[] for _ in range(n + 1)]; hyps[0] = [(0.0, ())]
    for i in range(1, n + 1):
        cand = {}
        for L in range(1, min(lex.max_len, i) + 1):
            key = syls[i - L:i]
            entries = lex.by_reading.get(key)
            if not entries or not hyps[i - L]:
                continue
            reading = "-".join(key) if table else None
            per_key = PER_KEY_SINGLE if L == 1 else ime.PER_KEY
            for word, lp in entries[:per_key]:
                d = demote_delta(table, reading, word)
                for s, ws in hyps[i - L]:
                    sc = s + ((lm.word(lam, m(ws[-1]) if ws else start, m(word), lp) + WORD_PEN) - d)
                    ck = ("".join(ws) + word, word)  # one path per (surface, last word): the next score depends on the last word
                    if ck not in cand or sc > cand[ck][0]:
                        cand[ck] = (sc, ws + (word,))
        hyps[i] = sorted(cand.values(), key=lambda x: -x[0])[:beam]
    out = [(s + lm.eos(lam * EOS_SCALE, m(ws[-1]) if ws else start), ws) for s, ws in hyps[n]]
    best, seen = [], set()  # the n-best the callers get has distinct surfaces: keep each surface's best path
    for x in sorted(out, key=lambda x: -x[0]):
        surface = "".join(x[1])
        if surface not in seen:
            seen.add(surface)
            best.append(x)
    return best
