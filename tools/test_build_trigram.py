"""tools/build_trigram.py and reference/proto/trigram.py (docs/spec/decoder.md §3.4). Run: python3 -B -m unittest tools/test_build_trigram.py

The remap tests use two tiny bigram models holding the same words under permuted ids; the scoring tests use the kn-tiny toy model and the committed
tri-tiny table with hand values (the numbers core/tests/tri_tiny.rs and the lm.rs unit tests check on the Rust side); the golden test checks that
eval/golden/tri-tiny/ is what tools/gen_tri_tiny.py writes now."""
import contextlib
import hashlib
import io
import json
import math
import os
import struct
import sys
import tempfile
import unittest
import unittest.mock

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
for sub in ("tools", "reference/proto"):
    sys.path.insert(0, os.path.join(ROOT, sub))
import build_trigram  # noqa: E402
import gen_kn_tiny  # noqa: E402
import gen_tri_tiny  # noqa: E402
import ime  # noqa: E402
import lm as L  # noqa: E402
import trigram  # noqa: E402
import vanguard_textmap  # noqa: E402

WORDS = ["<s>", "</s>", "我", "去", "學校", "吃", "飯", "他", "說"]
TRI = {("<s>", "<s>", "我"): 5, ("<s>", "我", "去"): 4, ("我", "去", "學校"): 3, ("我", "去", "吃"): 2, ("去", "吃", "飯"): 2,
       ("<s>", "<s>", "他"): 3, ("<s>", "他", "說"): 3, ("他", "說", "我"): 2, ("說", "我", "去"): 2}


def mk_sjlm(vocab):
    """A minimal SJLM holding no bigrams (only the vocabulary matters to the remap)."""
    raw = b"".join(struct.pack("<H", len(w.encode())) + w.encode() for w in vocab)
    return b"SJLM0001" + struct.pack("<IQQd", len(vocab), 1, 1, 0.75) + raw + struct.pack(f"<{len(vocab)}Q", *([0] * len(vocab))) \
        + struct.pack("<I", 0) + struct.pack("<I", 0) + struct.pack("<I", 0)


def totals_of(entries):
    t = {}
    for (u, v, _), c in entries.items():
        t[(u, v)] = t.get((u, v), 0) + c + 1   # one pruned count per context
    return t


def triples(tri, vocab):
    """{(u, v, w) strings: count} and {(u, v): pre-prune total}."""
    V, c3, t3 = len(vocab), {}, {}
    for i, k in enumerate(tri["key"]):
        u, v = divmod(int(k), V)
        t3[(vocab[u], vocab[v])] = int(tri["tot"][i])
        for j in range(tri["off"][i], tri["off"][i + 1]):
            c3[(vocab[u], vocab[v], vocab[int(tri["nxt"][j])])] = int(tri["cnt"][j])
    return c3, t3


class Remap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sv = WORDS
        cls.dv = WORDS[:2] + ["說", "他", "飯", "吃", "學校", "去", "我"]   # same words, other ids
        cls.src, cls.dst = mk_sjlm(cls.sv), mk_sjlm(cls.dv)
        cls.tri = build_trigram.from_counts(TRI, totals_of(TRI), cls.src)
        cls.out, _, _ = build_trigram.remap(cls.src, cls.tri, cls.dst)

    def test_counts_and_totals_preserved(self):
        a, b = trigram.read_tri(self.tri), trigram.read_tri(self.out)
        self.assertEqual(triples(a, self.sv), triples(b, self.dv))
        self.assertEqual(triples(b, self.dv), (TRI, totals_of(TRI)))
        self.assertEqual((len(a["key"]), len(a["nxt"])), (len(b["key"]), len(b["nxt"])))

    def test_sorted_and_bound_to_the_destination(self):
        b = trigram.read_tri(self.out)
        self.assertTrue((np.diff(b["key"].astype(np.int64)) > 0).all())
        for i in range(len(b["key"])):
            self.assertTrue((np.diff(b["nxt"][b["off"][i]:b["off"][i + 1]].astype(np.int64)) > 0).all())
        self.assertEqual((b["V"], b["model_sha"]), (len(self.dv), hashlib.sha256(self.dst).digest()))
        self.assertNotEqual(trigram.read_tri(self.tri)["model_sha"], b["model_sha"])

    def test_refusals(self):
        with self.assertRaises(ValueError):   # the table is bound to SRC, not to DST
            build_trigram.remap(self.dst, self.tri, self.src)
        with self.assertRaises(ValueError):   # a SRC word missing from DST
            build_trigram.remap(self.src, self.tri, mk_sjlm([w for w in self.dv if w != "吃"]))
        with self.assertRaises(ValueError):   # a total below the kept counts
            build_trigram.from_counts(TRI, {k: 1 for k in totals_of(TRI)}, self.src)
        with tempfile.TemporaryDirectory() as tmp:   # the command line stops with a message and writes nothing
            for name, b in (("src", self.src), ("tri", self.tri), ("dst", mk_sjlm([w for w in self.dv if w != "吃"]))):
                open(os.path.join(tmp, name), "wb").write(b)
            args = [f"--{k}-lm" if k != "tri" else "--tri" for k in ("src", "tri", "dst")]
            with self.assertRaises(SystemExit):
                build_trigram.main(sum(([a, os.path.join(tmp, n)] for a, n in zip(args, ("src", "tri", "dst"))), []) + ["--out", os.path.join(tmp, "out")])
            self.assertFalse(os.path.exists(os.path.join(tmp, "out")))


class DropMissing(unittest.TestCase):
    def test_words_missing_from_dst_are_dropped_with_their_contexts_and_entries(self):
        src = mk_sjlm(WORDS)
        tri = build_trigram.from_counts(TRI, totals_of(TRI), src)
        dv = [w for w in WORDS if w != "吃"]
        out, _, _ = build_trigram.remap(src, tri, mk_sjlm(dv), drop_missing=True)
        got = triples(trigram.read_tri(out), dv)
        want = {k: c for k, c in TRI.items() if "吃" not in k}        # 去吃飯 (context with 吃) and 我去→吃 (next word 吃) go
        tot = {k: t for k, t in totals_of(TRI).items() if k in {(u, v) for u, v, _ in want}}   # totals unchanged; 去吃 is gone
        self.assertEqual(got, (want, tot))
        self.assertEqual(tot[("我", "去")], totals_of(TRI)[("我", "去")])   # the total still counts the dropped 我去吃


class Scoring(unittest.TestCase):
    """Hand values on the kn-tiny model (no classes) and the committed table."""

    @classmethod
    def setUpClass(cls):
        path = os.path.join(gen_tri_tiny.KN_TINY, "bigram.sjlm")
        cls.lm = L.BigramLM(path, classes=False)
        cls.tri = trigram.TriLM(cls.lm, trigram.TriTable.from_path(os.path.join(gen_tri_tiny.OUT, "trigram.sjt3"),
                                                                   hashlib.sha256(open(path, "rb").read()).digest()))

    def test_four_situations(self):
        lm, tri, lp, D = self.lm, self.tri, -3.0, 0.75
        pb = 10 ** lp
        # kept entry: (<s>, 他) -> 占 3 of 8, kept 3 + 1 + 2
        back3 = 1.0 - ((3 - D) + (1 - D) + (2 - D)) / 8
        self.assertEqual(tri.word(0.7, "<s>", "他", "占", lp), 0.7 * math.log10((3 - D) / 8 + back3 * lm.prob("他", "占", pb)) + (1 - 0.7) * lp)
        # the context is stored, the entry is not: (<s>, 他) -> 起牀
        self.assertEqual(tri.word(0.7, "<s>", "他", "起牀", lp), 0.7 * math.log10(back3 * lm.prob("他", "起牀", pb)) + (1 - 0.7) * lp)
        # the context is not stored: (占, 起床) -> 占, and u unknown: (?, 他) -> 占; both are the bigram term
        self.assertEqual(tri.word(0.7, "占", "起床", "占", lp), lm.word(0.7, "起床", "占", lp))
        self.assertEqual(tri.word(0.7, None, "他", "占", lp), lm.word(0.7, "他", "占", lp))
        # the closing term: (他, 占) -> </s> 2 of 9
        back3 = 1.0 - (2 - D) / 9
        self.assertEqual(tri.eos(0.7, "他", "占"), 0.7 * math.log10((2 - D) / 9 + back3 * lm.prob("占", "</s>", lm.p_eos)))
        self.assertEqual(tri.eos(0.7, None, "占"), lm.eos(0.7, "占"))

    def test_start_state(self):
        self.assertEqual(trigram.start_state("<s>"), ("<s>", "<s>"))
        self.assertEqual(trigram.start_state("他"), (None, "他"))


class FloorAndClosing(unittest.TestCase):
    """Slice A2 (docs/spec/decoder.md §3.4): the floor of P3, and the closing term of a one-word sentence that starts from a left context."""

    @classmethod
    def setUpClass(cls):
        model = open(os.path.join(gen_tri_tiny.KN_TINY, "bigram.sjlm"), "rb").read()
        cls._tmp = tempfile.TemporaryDirectory()
        tmp = cls._tmp.name
        for name, b in (("bigram.sjlm", model), ("classes.sjc", open(os.path.join(gen_tri_tiny.KN_TINY, "classes.sjc"), "rb").read()),
                        ("lexicon.txt", open(os.path.join(gen_tri_tiny.OUT, "lexicon.txt"), "rb").read()),
                        # (<s>, <s>) keeps 他 6 of 6: back3 = 1 - 5.25 / 6 = 0.125, far below the floor for every other word
                        ("floor.sjt3", build_trigram.from_counts({("<s>", "<s>", "他"): 6}, {("<s>", "<s>"): 6}, model))):
            open(os.path.join(tmp, name), "wb").write(b)
        sha = hashlib.sha256(model).digest()
        cls.lm = L.BigramLM(os.path.join(tmp, "bigram.sjlm"))
        cls.floor_lm = trigram.TriLM(cls.lm, trigram.TriTable.from_path(os.path.join(tmp, "floor.sjt3"), sha))
        cls.tri_lm = trigram.TriLM(cls.lm, trigram.TriTable.from_path(os.path.join(gen_tri_tiny.OUT, "trigram.sjt3"), sha))
        cls.lex = L.cap_overlay(ime.Lexicon(os.path.join(tmp, "lexicon.txt")), set(), cls.lm, demote_path=None)

    @classmethod
    def tearDownClass(cls):
        cls._tmp.cleanup()

    def test_floor_active_inactive_and_context_not_stored(self):
        lm, tri, pb = self.lm, self.floor_lm, 10 ** -3.0
        # active: the context is stored and keeps only 他, so 占 would get 0.125 * P2; the floor lifts it to 0.5 * P2
        p2 = lm.prob("<s>", "占", pb)
        self.assertLess(0.125 * p2, 0.5 * p2)
        self.assertEqual(tri.prob("<s>", "<s>", "占", pb), 0.5 * p2)
        # inactive: the kept word is (6 - 0.75) / 6 + 0.125 * P2, above the floor, unchanged
        p2 = lm.prob("<s>", "他", pb)
        self.assertEqual(tri.prob("<s>", "<s>", "他", pb), (6 - 0.75) / 6 + (1.0 - (6 - 0.75) / 6) * p2)
        # the context is not stored (or u is unknown): P2, no floor
        self.assertEqual(tri.prob("占", "<s>", "占", pb), lm.prob("<s>", "占", pb))
        self.assertEqual(tri.prob(None, "<s>", "占", pb), lm.prob("<s>", "占", pb))
        # the closing term goes through the same function
        self.assertEqual(tri.eos(0.7, "<s>", "<s>"), 0.7 * math.log10(0.5 * lm.prob("<s>", "</s>", lm.p_eos)))

    def lp(self, syls, word):
        return dict(self.lex.by_reading[tuple(syls)])[word]

    def test_one_word_sentence_from_a_left_context_closes_with_the_bigram(self):
        t, lam = self.tri_lm, L.PROFILES["formal"]
        best = trigram.decode3(self.lex, ["ㄑㄧˇ", "ㄔㄨㄤˊ"], t, "formal", start="他")
        sc, ws = best[0]
        self.assertEqual(ws, ("起床",))
        lp = self.lp(["ㄑㄧˇ", "ㄔㄨㄤˊ"], "起床")
        want = t.word(lam, None, "他", "起床", lp) + L.WORD_PEN + t.eos(lam * L.EOS_SCALE, None, "起床")
        self.assertEqual(sc, want)
        # premise: the table has (他, 起床) -> </s>, so the old closing term was a different number
        self.assertNotEqual(t.eos(lam, "他", "起床"), t.eos(lam, None, "起床"))
        # from the sentence start (<s>, <s>) the one-word sentence is unchanged: the table's closing term
        sc, ws = trigram.decode3(self.lex, ["ㄑㄧˇ", "ㄔㄨㄤˊ"], t, "formal", start="<s>")[0]
        self.assertEqual(sc, t.word(lam, "<s>", "<s>", "起床", lp) + L.WORD_PEN + t.eos(lam * L.EOS_SCALE, "<s>", "起床"))

    def test_two_word_sentence_from_a_left_context_keeps_the_table_closing_term(self):
        t, lam = self.tri_lm, L.PROFILES["formal"]
        sc, ws = trigram.decode3(self.lex, ["ㄊㄚ", "ㄑㄧˇ", "ㄔㄨㄤˊ"], t, "formal", start="他")[0]
        self.assertEqual(ws, ("他", "起床"))
        lp_ta, lp_qc = self.lp(["ㄊㄚ"], "他"), self.lp(["ㄑㄧˇ", "ㄔㄨㄤˊ"], "起床")
        s1 = t.word(lam, None, "他", "他", lp_ta) + L.WORD_PEN
        want = (s1 + (t.word(lam, "他", "他", "起床", lp_qc) + L.WORD_PEN)) + t.eos(lam * L.EOS_SCALE, "他", "起床")
        self.assertEqual(sc, want)
        self.assertNotEqual(t.eos(lam, "他", "起床"), t.eos(lam, None, "起床"))


class ProfileLm(unittest.TestCase):
    """lm.profile_lm is core `Lm::scoring`'s beta rule: formal takes FORMAL_KN_BETA (1.0 in v1.4.0), chat the side file's, a model without a side file is untouched."""

    def test_formal_gets_formal_kn_beta_in_a_copy_and_chat_keeps_the_files(self):
        path = os.path.join(gen_tri_tiny.KN_TINY, "bigram.sjlm")
        lm = L.BigramLM(path, kn=os.path.join(gen_tri_tiny.KN_TINY, "kn-beta075.sjkn"))
        self.assertEqual(lm.kn[0], 0.75)
        formal = L.profile_lm(lm, "formal")
        self.assertEqual((formal.kn[0], L.FORMAL_KN_BETA, formal.kn[1:]), (1.0, 1.0, lm.kn[1:]))
        self.assertEqual(lm.kn[0], 0.75, "the loaded model is not changed: one model serves both profiles")
        self.assertIs(L.profile_lm(lm, "chat"), lm)
        plain = L.BigramLM(path)
        self.assertIs(L.profile_lm(plain, "formal"), plain)


class Table(unittest.TestCase):
    def test_python_reader_accepts_only_the_specs_discount(self):
        good = open(os.path.join(gen_tri_tiny.OUT, "trigram.sjt3"), "rb").read()
        trigram.read_tri(good)
        for d in (0.5, 0.76, 1.5, -0.1, float("nan")):
            with self.assertRaises(ValueError, msg=d):
                trigram.read_tri(good[:12] + struct.pack("<d", d) + good[20:])


class LmEvalCli(unittest.TestCase):
    """reference/proto/lm_eval.py mirrors the Rust CLI's loading rules (cli/src/main.rs `run_lm`, docs/spec/decoder.md §3.6): each profile reads only its own
    table (formal trigram.sjt3, chat trigram-chat.sjt3), kn.sjkn is read and checked either way, and both profiles score with Kneser-Ney and their table,
    formal at beta 0.75 (lm.FORMAL_KN_BETA) and chat at the file's."""

    def setUp(self):
        import lm_eval
        self.lm_eval = lm_eval
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = self.tmp.name
        for src, name in (("kn-tiny", "bigram.sjlm"), ("kn-tiny", "classes.sjc"), ("kn-tiny", "kn.sjkn"), ("tri-tiny", "trigram.sjt3"), ("tri-tiny", "trigram-chat.sjt3")):
            open(os.path.join(self.dir, name), "wb").write(open(os.path.join(ROOT, "eval", "golden", src, name), "rb").read())
        # The toy side file's ΣN' was counted with the toy lexicon's variant classes, not the real lexicon's that lm_eval derives.
        import build_lm
        classes = build_lm.variant_classes
        patch = unittest.mock.patch.object(build_lm, "variant_classes", lambda _: classes(gen_kn_tiny.BY_READING))
        patch.start()
        self.addCleanup(patch.stop)
        self.rows = os.path.join(self.dir, "rows.txt")
        open(self.rows, "w", encoding="utf-8").write("|他占|ㄊㄚ ㄓㄢˋ\n")

    def tearDown(self):
        self.tmp.cleanup()

    def run_main(self, *argv):
        """(exit code or exception, stdout)."""
        import contextlib
        import io
        out = io.StringIO()
        with unittest.mock.patch.object(sys, "argv", ["lm_eval", "--lm", os.path.join(self.dir, "bigram.sjlm"), "--rows", self.rows, *argv]), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            try:
                self.lm_eval.main()
                return 0, out.getvalue()
            except SystemExit as e:
                return e.code, out.getvalue()
            except Exception as e:  # noqa: BLE001
                return type(e), out.getvalue()

    def dump(self, name, *argv):
        path = os.path.join(self.dir, name)
        self.assertEqual(self.run_main("--dump", path, *argv)[0], 0)
        return open(path, encoding="utf-8").read()

    def sha8(self, name):
        return hashlib.sha256(open(os.path.join(self.dir, name), "rb").read()).hexdigest()[:8]

    def test_each_profile_reads_its_own_table_and_keeps_kn(self):
        kn = self.sha8("kn.sjkn")
        code, out = self.run_main("--profile", "formal")
        self.assertEqual(code, 0)
        self.assertIn(f"lm-formal+kn:{kn}:θ1:β1+tri:{self.sha8('trigram.sjt3')}  ", out)   # formal: FORMAL_KN_BETA = 1.0
        code, out = self.run_main("--profile", "chat")
        self.assertEqual(code, 0)
        self.assertIn(f"lm-chat+kn:{kn}:θ1:β1+tri:{self.sha8('trigram-chat.sjt3')}  ", out)
        # When trigram-chat.sjt3 is absent (v1.4.0 unified table), chat falls back to trigram.sjt3.
        os.remove(os.path.join(self.dir, "trigram-chat.sjt3"))
        code, out = self.run_main("--profile", "chat")
        self.assertEqual(code, 0)
        self.assertIn(f"lm-chat+kn:{kn}:θ1:β1+tri:{self.sha8('trigram.sjt3')}  ", out)
        open(os.path.join(self.dir, "trigram-chat.sjt3"), "wb").write(open(os.path.join(ROOT, "eval", "golden", "tri-tiny", "trigram-chat.sjt3"), "rb").read())
        for prof in ("chat", "formal"):
            code, out = self.run_main("--profile", prof, "--no-tri")
            self.assertTrue(code == 0 and "+tri:" not in out and "+kn:" in out, out)
            code, out = self.run_main("--profile", prof, "--no-kn")
            self.assertTrue(code == 0 and "+tri:" in out and "+kn:" not in out, out)

    def test_an_explicit_table_is_allowed_for_either_profile(self):
        for prof, name in (("chat", "trigram-chat.sjt3"), ("formal", "trigram.sjt3")):
            self.assertEqual(self.run_main("--profile", prof, "--tri", os.path.join(self.dir, name))[0], 0)
        # the chat profile given the formal table scores differently from its own (the toy tables differ)
        other = os.path.join(self.dir, "trigram.sjt3")
        self.assertNotEqual(self.dump("own.tsv", "--profile", "chat"), self.dump("other.tsv", "--profile", "chat", "--tri", other))

    def test_a_profile_does_not_read_the_other_profiles_table(self):
        open(os.path.join(self.dir, "trigram.sjt3"), "wb").write(b"junk")
        self.assertEqual(self.run_main("--profile", "chat")[0], 0)
        self.assertIsNot(self.run_main("--profile", "formal")[0], 0)           # a bad table is never ignored
        self.assertEqual(self.run_main("--profile", "formal", "--no-tri")[0], 0)
        open(os.path.join(self.dir, "trigram.sjt3"), "wb").write(open(os.path.join(ROOT, "eval", "golden", "tri-tiny", "trigram.sjt3"), "rb").read())
        open(os.path.join(self.dir, "trigram-chat.sjt3"), "wb").write(b"junk")
        self.assertEqual(self.run_main("--profile", "formal")[0], 0)
        self.assertIsNot(self.run_main("--profile", "chat")[0], 0)
        self.assertEqual(self.run_main("--profile", "chat", "--no-tri")[0], 0)

    def test_both_profiles_score_with_the_side_file_and_formal_at_beta_075(self):
        # the toy KN moves the scores of both profiles' table decodes
        for prof in ("chat", "formal"):
            self.assertNotEqual(self.dump(f"{prof}-kn.tsv", "--profile", prof), self.dump(f"{prof}-nokn.tsv", "--profile", prof, "--no-kn"), prof)
        # formal ignores the file's beta: the beta-1 file and the beta-0.75 file give the same formal scores, and different chat scores
        b075 = os.path.join(ROOT, "eval", "golden", "kn-tiny", "kn-beta075.sjkn")
        self.assertEqual(self.dump("f1.tsv", "--profile", "formal"), self.dump("f075.tsv", "--profile", "formal", "--kn", b075))
        self.assertNotEqual(self.dump("c1.tsv", "--profile", "chat"), self.dump("c075.tsv", "--profile", "chat", "--kn", b075))

    def test_a_bad_side_file_fails_either_profile(self):
        open(os.path.join(self.dir, "kn.sjkn"), "wb").write(b"junk")
        for prof in ("formal", "chat"):
            self.assertIsNot(self.run_main("--profile", prof)[0], 0)           # the CLI fails on a bad kn.sjkn here too
            self.assertEqual(self.run_main("--profile", prof, "--no-kn")[0], 0)


class Golden(unittest.TestCase):
    def _assert_decode_tsv_close(self, want_bytes, got_bytes):
        """Compare decode.tsv rows: exact prefix columns, finite same-sign <= 2-ULP f64 score."""
        wl, gl = want_bytes.decode("utf-8").splitlines(), got_bytes.decode("utf-8").splitlines()
        self.assertEqual(len(gl), len(wl), "decode.tsv row count differs")
        for idx, (w, g) in enumerate(zip(wl, gl), 1):
            wc, gc = w.split("\t"), g.split("\t")
            self.assertEqual(len(wc), 6, f"decode.tsv want row {idx}")
            self.assertEqual(len(gc), 6, f"decode.tsv got row {idx}")
            self.assertEqual(gc[:5], wc[:5], f"decode.tsv row {idx} candidate differs")
            wv, gv = float(wc[5]), float(gc[5])
            self.assertTrue(
                math.isfinite(wv) and math.isfinite(gv) and math.copysign(1.0, wv) == math.copysign(1.0, gv),
                f"decode.tsv row {idx} sign/finiteness differs: got {gv!r}, want {wv!r}",
            )
            wb = struct.unpack("<Q", struct.pack("<d", wv))[0]
            gb = struct.unpack("<Q", struct.pack("<d", gv))[0]
            self.assertLessEqual(abs(gb - wb), 2, f"decode.tsv row {idx} differs by >2 ULPs: got {gv!r}, want {wv!r}")

    def test_committed_files_are_what_the_generator_writes(self):
        for name, b in gen_tri_tiny.generate().items():
            want = open(os.path.join(gen_tri_tiny.OUT, name), "rb").read()
            if name == "decode.tsv" and sys.platform != "darwin":
                # Golden f64 bits are generated on macOS; non-Apple libm log10 can differ by 1-2 ULPs (mirrors core/tests/tri_tiny.rs).
                self._assert_decode_tsv_close(want, b)
            else:
                self.assertEqual(want, b, name)

    def test_decode_tsv_ulp_helper_bounds(self):
        """Exercise the non-macOS decode.tsv ULP comparator on 1-ULP pass, >2-ULP fail, and candidate-mismatch fail."""
        base = -2.430446846676658
        bits = struct.unpack("<Q", struct.pack("<d", base))[0]
        ulp1 = struct.unpack("<d", struct.pack("<Q", bits + 1))[0]
        ulp3 = struct.unpack("<d", struct.pack("<Q", bits + 3))[0]
        row = lambda surface, score: f"formal\t<s>\t1\t1\t{surface}\t{score!r}\n".encode("utf-8")
        self._assert_decode_tsv_close(row("他占", base), row("他占", ulp1))
        with self.assertRaises(AssertionError):
            self._assert_decode_tsv_close(row("他占", base), row("他占", ulp3))
        with self.assertRaises(AssertionError):
            self._assert_decode_tsv_close(row("他占", base), row("他佔", base))


def _v2_layout(b):
    _, V, _, _, C, E, flags, U, n_ov_tot, n_ov_deg, n_ov_cnt, n_hi_back, _ = struct.unpack_from("<8sId32s9I", b, 0)
    dense_u = flags & 1
    B = C // trigram.BLOCK_SIZE + 1
    p = trigram.HEAD_V2
    out = {"V": V, "C": C, "E": E, "flags": flags, "U": U, "B": B,
           "n_ov_tot": n_ov_tot, "n_ov_deg": n_ov_deg, "n_ov_cnt": n_ov_cnt, "n_hi_back": n_hi_back}
    if dense_u:
        out["u_off"] = p; p += 4 * (V + 1)
    else:
        out["u_id"] = p; p += 4 * U
        out["u_off"] = p; p += 4 * (U + 1)
    out["v_u24"] = p; p += 3 * C
    out["tot_low"] = p; p += C
    out["tot_ov_idx"] = p; p += 4 * n_ov_tot
    out["tot_ov_val"] = p; p += 8 * n_ov_tot
    out["blk_starts"] = p; p += 4 * B
    out["deg_low"] = p; p += C
    out["deg_ov_idx"] = p; p += 4 * n_ov_deg
    out["deg_ov_val"] = p; p += 4 * n_ov_deg
    out["next_u24"] = p; p += 3 * E
    out["cnt_low"] = p; p += E
    out["cnt_ov_idx"] = p; p += 4 * n_ov_cnt
    out["cnt_ov_val"] = p; p += 4 * n_ov_cnt
    out["hi_idx"] = p; p += 4 * n_hi_back
    out["hi_back"] = p; p += 8 * n_hi_back
    assert p == len(b)
    return out


def _patch(b, offset, raw):
    return b[:offset] + raw + b[offset + len(raw):]


def _make_rich_sparse_dict():
    V = 300
    sha = hashlib.sha256(b"rich-sparse").digest()
    keys = [1 * V + 0, 1 * V + 1, 2 * V + 0] + [3 * V + k for k in range(63)]
    tots = [(1 << 40) + 1000, 500, 10] + [5] * 63
    nxt, cnt, off = [], [], [0]
    # ctx 0: deg=260 (>=255, >=16), entry 0 cnt=300 (>=255), entry 1 cnt=0, rest cnt=2
    nxt.extend(range(260))
    cnt.extend([300, 0] + [2] * 258)
    off.append(len(nxt))
    # ctx 1: deg=20 (>=16)
    nxt.extend(range(20))
    cnt.extend([1] * 20)
    off.append(len(nxt))
    # ctx 2: deg=0
    off.append(len(nxt))
    # ctxs 3..65: deg=1
    for _ in range(63):
        nxt.append(0)
        cnt.append(2)
        off.append(len(nxt))
    return {"V": V, "D": trigram.D_TRI, "model_sha": sha, "key": keys, "tot": tots, "off": off, "nxt": nxt, "cnt": cnt}


class Sjt30002Format(unittest.TestCase):
    def test_empty_table_c0_e0(self):
        sha = hashlib.sha256(b"empty").digest()
        d = {"V": 8, "D": trigram.D_TRI, "model_sha": sha, "key": [], "tot": [], "off": [0], "nxt": [], "cnt": []}
        b2 = trigram.write_tri(d, version=2)
        self.assertEqual(b2[:8], trigram.MAGIC_V2)
        self.assertEqual(len(b2), 88 + 4 + 4)
        got = trigram.read_tri(b2)
        self.assertEqual((got["version"], got["V"], got["C"], got["E"]), (2, 8, 0, 0))
        self.assertEqual((len(got["key"]), len(got["off"]), len(got["nxt"])), (0, 1, 0))
        tbl = trigram.TriTable(b2, sha)
        self.assertEqual(tbl.find(0, 0), -1)
        with tempfile.TemporaryDirectory() as tmp:
            p = os.path.join(tmp, "empty.sjt3")
            open(p, "wb").write(b2)
            fast = vanguard_textmap.TriTableFast.load(p, 8, sha)
            self.assertEqual((len(fast.key), len(fast.back)), (0, 0))

    def test_sparse_dense_threshold_and_rich_edge_cases(self):
        sha = hashlib.sha256(b"thresh").digest()
        # V=10 -> 4*(10+1)=44. U=4 -> 8*4+4=36 (sparse); U=5 -> 8*5+4=44 (dense).
        for U, want_flags in ((4, 0), (5, 1)):
            keys = [u * 10 + 1 for u in range(0, 2 * U, 2)] if U == 5 else [u * 10 + 1 for u in range(U)]
            d = {"V": 10, "D": trigram.D_TRI, "model_sha": sha, "key": keys, "tot": [5] * U,
                 "off": list(range(U + 1)), "nxt": [2] * U, "cnt": [3] * U}
            b2 = trigram.write_tri(d, version=2)
            flags = struct.unpack_from("<I", b2, 60)[0]
            self.assertEqual(flags, want_flags)
            got = trigram.read_tri(b2)
            self.assertTrue(np.array_equal(got["key"], np.array(keys, dtype=np.uint64)))

        # Rich sparse: C=66 (B=2), deg=0, count=0, tot>2^32, deg>=255, cnt>=255, deg>=16 hi_back
        rich = _make_rich_sparse_dict()
        b1 = trigram.write_tri(rich, version=1)
        b2 = trigram.write_tri(rich, version=2)
        self.assertLess(len(b2), len(b1))
        r1, r2 = trigram.read_tri(b1), trigram.read_tri(b2)
        for k in ("V", "D", "model_sha", "C", "E"):
            self.assertEqual(r1[k], r2[k])
        for k in ("key", "tot", "off", "nxt", "cnt"):
            self.assertTrue(np.array_equal(r1[k], r2[k]), k)
        t1, t2 = trigram.TriTable(b1), trigram.TriTable(b2)
        for idx in range(r2["C"]):
            self.assertEqual(t1.back(idx), t2.back(idx))
        self.assertEqual(t2.count(0, 1), 0)
        self.assertEqual(t2.count(0, 0), 300)
        self.assertEqual(t2.back(2), 1.0)

    def test_v_2_pow_24_boundary(self):
        V = 1 << 24
        sha = hashlib.sha256(b"max-v").digest()
        keys = [0, (V - 1) * V + (V - 1)]
        d = {"V": V, "D": trigram.D_TRI, "model_sha": sha, "key": keys, "tot": [10, 20],
             "off": [0, 1, 2], "nxt": [V - 1, V - 2], "cnt": [4, 7]}
        b2 = trigram.write_tri(d, version=2)
        got = trigram.read_tri(b2)
        self.assertEqual(got["V"], V)
        self.assertTrue(np.array_equal(got["key"], np.array(keys, dtype=np.uint64)))
        self.assertTrue(np.array_equal(got["nxt"], np.array([V - 1, V - 2], dtype=np.uint32)))
        tbl = trigram.TriTable(b2, sha)
        self.assertEqual(tbl.find(V - 1, V - 1), 1)
        self.assertEqual(tbl.count(1, V - 2), 7)

        for bad_v in (0, V + 1):
            bad = {**d, "V": bad_v, "key": [0], "tot": [1], "off": [0, 1], "nxt": [0], "cnt": [1]}
            with self.assertRaises(ValueError):
                trigram.write_tri(bad, version=2)


class Sjt30002Corruption(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sparse = trigram.write_tri(_make_rich_sparse_dict(), version=2)
        cls.sp = _v2_layout(cls.sparse)
        # Dense fixture: V=6, U=4 (u in {0, 2, 3, 5}), 4*(6+1)=28 <= 8*4+4=36
        sha = hashlib.sha256(b"dense").digest()
        dense_d = {"V": 6, "D": trigram.D_TRI, "model_sha": sha,
                   "key": [0 * 6 + 1, 0 * 6 + 2, 2 * 6 + 4, 3 * 6 + 0, 5 * 6 + 5],
                   "tot": [5, 5, 5, 5, 5], "off": [0, 1, 2, 3, 4, 5], "nxt": [1, 2, 3, 4, 5], "cnt": [2] * 5}
        cls.dense = trigram.write_tri(dense_d, version=2)
        cls.dn = _v2_layout(cls.dense)
        assert (cls.sp["flags"], cls.dn["flags"]) == (0, 1)

    def _reject(self, b, msg):
        with self.assertRaises(ValueError, msg=msg):
            trigram.read_tri(b)

    def test_header_invariants(self):
        b = self.sparse
        self._reject(b[:87], "truncated header")
        self._reject(b"SJT30003" + b[8:], "bad magic")
        self._reject(_patch(b, 8, struct.pack("<I", 0)), "V == 0")
        self._reject(_patch(b, 8, struct.pack("<I", (1 << 24) + 1)), "V > 2^24")
        for d in (0.5, -0.0, float("nan"), math.nextafter(0.75, 1.0)):
            self._reject(_patch(b, 12, struct.pack("<d", d)), f"D={d}")
        self._reject(_patch(b, 52, struct.pack("<I", 300 * 300 + 1)), "C > V*V")
        self._reject(_patch(b, 60, struct.pack("<I", 2)), "unknown flag bit 1")
        self._reject(_patch(b, 60, struct.pack("<I", 0x80000000)), "unknown flag bit 31")
        self._reject(_patch(self.dense, 64, struct.pack("<I", self.dn["V"] - 1)), "dense U != V")
        self._reject(_patch(b, 64, struct.pack("<I", 301)), "sparse U > V")
        self._reject(_patch(b, 64, struct.pack("<I", 67)), "sparse U > C")
        self._reject(_patch(b, 64, struct.pack("<I", 0)), "sparse C>0 with U==0")
        empty = trigram.write_tri({"V": 4, "D": 0.75, "model_sha": b"\x00" * 32,
                                   "key": [], "tot": [], "off": [0], "nxt": [], "cnt": []}, version=2)
        self._reject(_patch(empty, 64, struct.pack("<I", 1)), "sparse C==0 with U!=0")
        self._reject(_patch(b, 68, struct.pack("<I", self.sp["C"] + 1)), "n_ov_tot > C")
        self._reject(_patch(b, 72, struct.pack("<I", self.sp["C"] + 1)), "n_ov_deg > C")
        self._reject(_patch(b, 76, struct.pack("<I", self.sp["E"] + 1)), "n_ov_cnt > E")
        self._reject(_patch(b, 80, struct.pack("<I", self.sp["C"] + 1)), "n_hi_back > C")
        self._reject(_patch(b, 84, struct.pack("<I", 1)), "reserved != 0")
        self._reject(b[:-1], "truncated body")
        self._reject(b + b"\x00", "trailing byte")

    def test_u_and_v_invariants(self):
        b, L = self.sparse, self.sp
        # sparse u_id: non-ascending and >= V
        self._reject(_patch(b, L["u_id"], struct.pack("<II", 2, 2)), "u_id not strictly ascending")
        self._reject(_patch(b, L["u_id"] + 4 * (L["U"] - 1), struct.pack("<I", L["V"])), "u_id >= V")
        # sparse u_off: bad endpoints and non-strictly ascending
        self._reject(_patch(b, L["u_off"], struct.pack("<I", 1)), "sparse u_off[0] != 0")
        self._reject(_patch(b, L["u_off"] + 4 * L["U"], struct.pack("<I", L["C"] - 1)), "sparse u_off[U] != C")
        self._reject(_patch(b, L["u_off"] + 4, struct.pack("<I", 0)), "sparse u_off not strictly ascending")

        # dense u_off: bad endpoints and decreasing
        bd, Ld = self.dense, self.dn
        self._reject(_patch(bd, Ld["u_off"], struct.pack("<I", 1)), "dense u_off[0] != 0")
        self._reject(_patch(bd, Ld["u_off"] + 4 * Ld["V"], struct.pack("<I", Ld["C"] - 1)), "dense u_off[V] != C")
        self._reject(_patch(bd, Ld["u_off"] + 4, struct.pack("<II", 3, 2)), "dense u_off decreasing")

        # v_u24: >= V and non-ascending within u
        self._reject(_patch(b, L["v_u24"], struct.pack("<I", L["V"])[:3]), "v_u24 >= V")
        # ctx 0 and ctx 1 both have u=1 (v=0, v=1); set v[1] = 0 so v[0] == v[1]
        self._reject(_patch(b, L["v_u24"] + 3, b"\x00\x00\x00"), "v_u24 non-ascending within u")

    def test_tot_deg_cnt_and_hi_back_invariants(self):
        b, L = self.sparse, self.sp
        # tot_low == 0
        self._reject(_patch(b, L["tot_low"] + 2, b"\x00"), "tot_low == 0")
        # tot_ov_idx mismatch (wrong idx, missing sentinel, extra sentinel), tot_ov_val < 255
        self._reject(_patch(b, L["tot_ov_idx"], struct.pack("<I", 2)), "tot_ov_idx wrong idx")
        self._reject(_patch(b, L["tot_low"], b"\x01"), "tot_ov_idx extra (missing sentinel)")
        self._reject(_patch(b, L["tot_low"] + 2, b"\xff"), "tot_ov_idx missing (extra sentinel)")
        self._reject(_patch(b, L["tot_ov_val"], struct.pack("<Q", 254)), "tot_ov_val < 255")

        # blk_starts wrong
        self._reject(_patch(b, L["blk_starts"], struct.pack("<I", 1)), "blk_starts[0] != 0")
        self._reject(_patch(b, L["blk_starts"] + 4, struct.pack("<I", 0)), "blk_starts[1] != off[64]")

        # deg_ov_idx mismatch (wrong idx, missing sentinel, extra sentinel), deg_ov_val < 255, sum(deg) != E
        self._reject(_patch(b, L["deg_ov_idx"], struct.pack("<I", 1)), "deg_ov_idx wrong idx")
        self._reject(_patch(b, L["deg_low"], b"\x01"), "deg_ov_idx extra (missing sentinel)")
        self._reject(_patch(b, L["deg_low"] + 1, b"\xff"), "deg_ov_idx missing (extra sentinel)")
        self._reject(_patch(b, L["deg_ov_val"], struct.pack("<I", 254)), "deg_ov_val < 255")
        self._reject(_patch(b, L["deg_ov_val"], struct.pack("<I", 261)), "sum(deg) != E")

        # next_u24 >= V and non-ascending within context
        self._reject(_patch(b, L["next_u24"], struct.pack("<I", L["V"])[:3]), "next_u24 >= V")
        self._reject(_patch(b, L["next_u24"] + 3, b"\x00\x00\x00"), "next_u24 non-ascending within context")

        # cnt_ov_idx mismatch (wrong idx, missing sentinel, extra sentinel), cnt_ov_val < 255, sum(count) > total
        self._reject(_patch(b, L["cnt_ov_idx"], struct.pack("<I", 1)), "cnt_ov_idx wrong idx")
        self._reject(_patch(b, L["cnt_low"], b"\x01"), "cnt_ov_idx extra (missing sentinel)")
        self._reject(_patch(b, L["cnt_low"] + 2, b"\xff"), "cnt_ov_idx missing (extra sentinel)")
        self._reject(_patch(b, L["cnt_ov_val"], struct.pack("<I", 254)), "cnt_ov_val < 255")
        # ctx 2 has deg=0, ctx 3 has deg=1, tot=5, cnt=2 -> set cnt of ctx 3 entry (at index 280) to 6 (> tot 5)
        self._reject(_patch(b, L["cnt_low"] + 280, bytes([6])), "sum(count) > total")

        # hi_idx mismatch (wrong idx, missing/extra relative to deg >= 16)
        self._reject(_patch(b, L["hi_idx"] + 4, struct.pack("<I", 2)), "hi_idx wrong idx")
        # Drop ctx 1 deg from 20 to 15 and raise ctx 2 deg from 0 to 5 (keeps sum(deg) == E and blk_starts[1] intact)
        self._reject(_patch(_patch(b, L["deg_low"] + 1, bytes([15])), L["deg_low"] + 2, bytes([5])), "hi_idx extra")
        # Raise ctx 3 deg from 1 to 16 and drop ctx 4 deg from 1 to 0? Keep sum=E by adjusting ctx 3 and ctx 1: not needed, drop/add in deg_low+3 (16) and deg_low+1 (5) -> wait, only 1 hi ctx instead of 2 or 3:
        self._reject(_patch(_patch(b, L["deg_low"] + 3, bytes([16])), L["deg_low"] + 4, bytes([0])), "hi_idx missing/mismatch")
        hi0_orig = struct.unpack_from("<d", b, L["hi_back"])[0]
        self._reject(_patch(b, L["hi_back"], struct.pack("<d", math.nextafter(hi0_orig, 0.0))), "hi_back 1 ULP off")
        self._reject(_patch(b, L["hi_back"], struct.pack("<d", float("nan"))), "hi_back NaN")


class Sjt30002ToolsAndParity(unittest.TestCase):
    def test_convert_v2_cli_and_remap_format_v2(self):
        sv = WORDS
        dv = WORDS[:2] + ["說", "他", "飯", "吃", "學校", "去", "我"]
        src_lm, dst_lm = mk_sjlm(sv), mk_sjlm(dv)
        b1 = build_trigram.from_counts(TRI, totals_of(TRI), src_lm, version=1)
        b2_direct = build_trigram.from_counts(TRI, totals_of(TRI), src_lm, version=2)
        self.assertEqual(b2_direct[:8], trigram.MAGIC_V2)
        self.assertEqual(build_trigram.convert_v2(b1), b2_direct)
        # Idempotent on SJT30002 input
        self.assertEqual(build_trigram.convert_v2(b2_direct), b2_direct)

        # remap accepts SJT30002 input and writes both v1 and v2
        remapped_v2, vs, vd = build_trigram.remap(src_lm, b2_direct, dst_lm, version=2)
        remapped_v1, _, _ = build_trigram.remap(src_lm, b2_direct, dst_lm, version=1)
        self.assertEqual((vs, vd), (len(sv), len(dv)))
        self.assertEqual(remapped_v2[:8], trigram.MAGIC_V2)
        self.assertEqual(remapped_v1[:8], trigram.MAGIC)
        self.assertEqual(triples(trigram.read_tri(remapped_v2), dv), (TRI, totals_of(TRI)))

        with tempfile.TemporaryDirectory() as tmp:
            p_src = os.path.join(tmp, "src.sjlm")
            p_dst = os.path.join(tmp, "dst.sjlm")
            p_in = os.path.join(tmp, "in.sjt3")
            p_out = os.path.join(tmp, "out.sjt3")
            p_remap = os.path.join(tmp, "remap.sjt3")
            open(p_src, "wb").write(src_lm)
            open(p_dst, "wb").write(dst_lm)
            open(p_in, "wb").write(b1)
            open(p_out, "wb").write(b"stale-content")

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                build_trigram.main(["--convert-v2", "--tri", p_in, "--out", p_out])
            summary = json.loads(stdout.getvalue())
            self.assertEqual(summary["format"], "SJT30002")
            self.assertEqual(open(p_out, "rb").read(), b2_direct)
            self.assertEqual([n for n in os.listdir(tmp) if ".tmp" in n], [])

            stdout2 = io.StringIO()
            with contextlib.redirect_stdout(stdout2):
                build_trigram.main(["--src-lm", p_src, "--tri", p_out, "--dst-lm", p_dst, "--out", p_remap, "--format", "v2"])
            summary2 = json.loads(stdout2.getvalue())
            self.assertEqual(summary2["format"], "SJT30002")
            self.assertEqual(open(p_remap, "rb").read(), remapped_v2)
            self.assertEqual([n for n in os.listdir(tmp) if ".tmp" in n], [])

    def test_tritable_fast_parity(self):
        rich = _make_rich_sparse_dict()
        b1 = trigram.write_tri(rich, version=1)
        b2 = trigram.write_tri(rich, version=2)
        with tempfile.TemporaryDirectory() as tmp:
            p1 = os.path.join(tmp, "t1.sjt3")
            p2 = os.path.join(tmp, "t2.sjt3")
            open(p1, "wb").write(b1)
            open(p2, "wb").write(b2)
            f1 = vanguard_textmap.TriTableFast.load(p1, rich["V"], rich["model_sha"])
            f2 = vanguard_textmap.TriTableFast.load(p2, rich["V"], rich["model_sha"])
            self.assertEqual((f1.V, f1.D), (f2.V, f2.D))
            for attr in ("key", "tot", "off", "nxt", "cnt", "back"):
                self.assertEqual(getattr(f1, attr).tobytes(), getattr(f2, attr).tobytes(), attr)
            with self.assertRaises(ValueError):
                vanguard_textmap.TriTableFast.load(p2, rich["V"] + 1, rich["model_sha"])
            with self.assertRaises(ValueError):
                vanguard_textmap.TriTableFast.load(p2, rich["V"], b"\x00" * 32)

    def test_golden_tri_tiny_bit_exact_parity_v1_vs_v2(self):
        model_path = os.path.join(gen_tri_tiny.KN_TINY, "bigram.sjlm")
        kn_path = os.path.join(gen_tri_tiny.KN_TINY, "kn.sjkn")
        sha = hashlib.sha256(open(model_path, "rb").read()).digest()
        lex_raw = ime.Lexicon(os.path.join(gen_tri_tiny.OUT, "lexicon.txt"))
        with tempfile.TemporaryDirectory() as tmp:
            for profile_name, filename in (("formal", "trigram.sjt3"), ("chat", "trigram-chat.sjt3")):
                p1 = os.path.join(gen_tri_tiny.OUT, filename)
                b1 = open(p1, "rb").read()
                b2 = build_trigram.convert_v2(b1)
                p2 = os.path.join(tmp, filename)
                open(p2, "wb").write(b2)

                t1 = trigram.TriTable.from_path(p1, sha)
                t2 = trigram.TriTable.from_path(p2, sha)
                for idx in range(len(t1.key)):
                    self.assertEqual(t1.back(idx), t2.back(idx))
                f1 = vanguard_textmap.TriTableFast.load(p1, t1.V, sha)
                f2 = vanguard_textmap.TriTableFast.load(p2, t2.V, sha)
                for attr in ("key", "tot", "off", "nxt", "cnt", "back"):
                    self.assertEqual(getattr(f1, attr).tobytes(), getattr(f2, attr).tobytes(), f"{filename}:{attr}")

                for _, prof, use_kn in gen_tri_tiny.CONFIGS:
                    if prof != profile_name:
                        continue
                    lm = L.BigramLM(model_path, kn=kn_path if use_kn else None)
                    lex = L.cap_overlay(lex_raw, set(), lm, demote_path=None)
                    lm_prof = L.profile_lm(lm, prof)
                    tri_lm1 = trigram.TriLM(lm_prof, t1)
                    tri_lm2 = trigram.TriLM(lm_prof, t2)
                    for start in gen_tri_tiny.STARTS:
                        for sent in gen_tri_tiny.SENTENCES:
                            syls = sent.split()
                            r1 = trigram.decode3(lex, syls, tri_lm1, prof, start=start)
                            r2 = trigram.decode3(lex, syls, tri_lm2, prof, start=start)
                            self.assertEqual(
                                [(ws, struct.pack("<d", sc)) for sc, ws in r1],
                                [(ws, struct.pack("<d", sc)) for sc, ws in r2],
                                f"{prof}/{use_kn}/{start}/{sent}",
                            )


if __name__ == "__main__":
    unittest.main()
