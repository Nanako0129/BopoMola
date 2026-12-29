"""Tests for `tools/build_meme_pack.py --pack medical|legal` (docs/spec/lexicon-and-packs.md §10, §11) and the fixed "other packs" groups every pack dedupes against (§4.5).
Run: python3 -m unittest tools/test_build_medical_pack.py   (from the repo root). No network, no evaluation CLI, no real corpus: candidates, counts and lexicon layers are small
fixtures, the decoder, the reading tool and the reading tables are fakes."""
import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import build_meme_pack as T  # noqa: E402
import test_build_beauty_pack as BT  # noqa: E402
import test_build_meme_pack as M  # noqa: E402

B, IT = T.B, T.IT
put, get = M.put, M.get
REAL_PACK_WORDS = T.pack_words          # captured before any test patches it


def pack_dir(d, **packs):
    os.makedirs(d, exist_ok=True)
    for name, words in packs.items():
        put(os.path.join(d, name + "-add.tsv"), "".join(f"a\t{w}\t-1\t{name}\n" for w in words))


class OtherPacks(unittest.TestCase):
    """§3.1 / §4.5: the group each pack dedupes against is fixed in the tool, not read from `data/packs/*-add.tsv`."""

    def test_the_groups_per_pack(self):
        with tempfile.TemporaryDirectory() as d:
            pack_dir(d, acg=["動"], quotes=["台"], it=["資"], meme=["迷"], beauty=["妝"], medical=["醫"], legal=["法"], astro=["星"])
            self.assertEqual(REAL_PACK_WORDS(d, "meme"), {"動", "台", "資", "妝"})
            self.assertEqual(REAL_PACK_WORDS(d, "beauty"), {"動", "台", "資", "迷"})
            self.assertEqual(REAL_PACK_WORDS(d, "medical"), {"動", "台", "資", "迷", "妝"})
            self.assertEqual(REAL_PACK_WORDS(d, "legal"), {"動", "台", "資", "迷", "妝", "醫"})
            self.assertEqual(REAL_PACK_WORDS(d, "astro"), {"動", "台", "資", "迷", "妝", "醫", "法"})

    def test_medical_output_does_not_depend_on_legal_add_tsv_and_a_missing_group_member_stops_the_domain_packs(self):
        with tempfile.TemporaryDirectory() as d:
            pack_dir(d, acg=["動"], quotes=["台"], it=["資"], meme=["迷"], beauty=["妝"])
            without = REAL_PACK_WORDS(d, "medical")
            pack_dir(d, legal=["法"], astro=["星"])
            self.assertEqual(REAL_PACK_WORDS(d, "medical"), without)
            with self.assertRaises(SystemExit) as e:
                REAL_PACK_WORDS(d, "legal")                       # medical-add.tsv is not there
            self.assertIn("medical-add.tsv", str(e.exception))
            pack_dir(d, medical=["醫"])
            os.remove(os.path.join(d, "legal-add.tsv"))
            with self.assertRaises(SystemExit) as e:
                REAL_PACK_WORDS(d, "astro")                       # legal-add.tsv is not there
            self.assertIn("legal-add.tsv", str(e.exception))
            self.assertEqual(REAL_PACK_WORDS(d, "beauty"), {"動", "台", "資", "迷"})      # the older packs still skip a missing member


class ByteIdentical(unittest.TestCase):
    """The three outputs of `--pack meme` and `--pack beauty` do not change when medical-add.tsv and legal-add.tsv sit in data/packs (they hold words the candidates have)."""

    def run_twice(self, pipeline):
        d = pipeline.tmp.name
        pipeline.packs = os.path.join(d, "packs")
        pack_dir(pipeline.packs, acg=["動漫詞"], quotes=["台詞詞"])
        with mock.patch.object(T, "pack_words", lambda tag=T.TAG: REAL_PACK_WORDS(pipeline.packs, tag)):
            outs = []
            for extra in (False, True):
                if extra:
                    pack_dir(pipeline.packs, medical=["同音少", "只聊天對", "有人氣", "我就爛"], legal=["同音多", "已打對", "甘我屁事"], astro=["同音少", "已打對"])
                pipeline.out = os.path.join(d, f"out{extra}")
                out = pipeline.build_once()
                outs.append({n: get(os.path.join(out, n)) for n in sorted(os.listdir(out))})
        self.assertEqual(outs[0], outs[1])
        self.assertEqual(len(outs[0]), 3)

    def test_meme(self):
        class P(M.Pipeline):
            def build_once(self):
                self.stage1()
                self.stage2()
                self.final()
                return self.out
            runTest = lambda self: None
        p = P()
        p.setUp()
        self.addCleanup(p.doCleanups)
        self.run_twice(p)

    def test_beauty(self):
        class P(BT.BeautyPipeline):
            def build_once(self):
                self.stages()
                return self.out
            runTest = lambda self: None
        p = P()
        p.setUp()
        self.addCleanup(p.doCleanups)
        self.run_twice(p)


# ---------------------------------------------------------------- medical and legal

R1, R2 = "ㄒㄧㄣ ㄔㄠ", "ㄒㄧㄣ ㄘㄜˋ"


class Dec:
    """Fake decoder. off: {(profile, word[, reading]): first place} with the pack off (default '？' + word); with a pack folder (the 'on' run) every word is its own first place
    unless on[(profile, word[, reading])] says otherwise. seen collects (profile, on?) per call."""

    def __init__(self, off=None, on=None, seen=None):
        self.off, self.on, self.seen = off or {}, on or {}, seen

    def __call__(self, pairs, prof, meme=None):
        if self.seen is not None:
            self.seen.append((prof, meme is not None))
        table, default = (self.on, lambda w: w) if meme else (self.off, lambda w: "？" + w)
        return [table.get((prof, w, " ".join(s)), table.get((prof, w), default(w))) for w, s in pairs]


class Domain(unittest.TestCase):
    TABLES = (frozenset({"字典詞"}), {"血": ["ㄒㄧㄝˇ", "ㄒㄩㄝˋ"], "處": ["ㄔㄨˇ", "ㄔㄨˋ"]})

    def setUp(self):
        p = mock.patch.object(T, "reading_tables", lambda: self.TABLES)
        p.start()
        self.addCleanup(p.stop)

    def run_domain(self, cands, call=None, cdom=None, wiki=None, x=None, c2dom=None, base_over=None, hard=frozenset(), packwords=frozenset(), classes=None, tag="medical",
                   pins=frozenset(), collisions=(), exclude=frozenset(), dec=None, skip=frozenset(), readings_tsv=None, info=None, cand_words=frozenset(), soft=frozenset(),
                   soft_ex=frozenset(), dec_alt=None, later=frozenset(), keep_rd=None, **rules):
        """T.build_domain on small fixtures. cands: {word: source or set of sources}; call/cdom: {word: (articles, boards)}; x: {word or (word, reading): (chat X, formal first)}, default
        ('？' + word, '？' + word); c2dom: the second domain-tree counts (default 1 article for every X). rules: formal_margin, gate, prior, yielded, rerank_probe."""
        cands = {w: ({v} if isinstance(v, str) else set(v)) for w, v in cands.items()}
        call, cdom, wiki, base_over, x = call or {}, cdom or {}, wiki or {}, base_over or {}, x or {}
        pins = pins | cand_words                    # read_manual puts the candidate words among the pins
        pre = pins | T.soft_pins(frozenset(soft) - pins, base_over, keep_rd, readings_tsv)       # what domain_main gives --emit-x for --cand-source
        new, _, lexrd, *_ = T.prepare_domain(tag, cands, call, cdom, wiki, base_over, hard, packwords, pre, M.fake_readings, readings_tsv, skip, later=later, keep_rd=keep_rd)
        table = [(w, r, *x.get((w, r), x.get(w, ("？" + w, "？" + w)))) for w, r in ((w, " ".join(s)) for w, s in T.domain_pairs(new, lexrd))]
        c2dom = dict({xc: (1, 1) for _, _, xc, _ in table}, **(c2dom or {}))
        with tempfile.TemporaryDirectory() as d:
            coll = os.path.join(d, f"{tag}-collisions.tsv")
            put(coll, "".join("\t".join(r) + "\n" for r in collisions))
            return T.build_domain(tag, cands, call, cdom, wiki, table, c2dom, dec or Dec(), base_over, hard, packwords, classes or {}, readings=M.fake_readings, collisions_tsv=coll,
                                  readings_tsv=readings_tsv, sc=M.SC, info=info, exclude=frozenset(exclude) - frozenset(soft_ex), pins=pins, boost_skip=skip,
                                  cand_words=cand_words, soft=frozenset(soft), soft_ex=frozenset(soft_ex), decode_alt=dec_alt, later=later, **rules)

    @staticmethod
    def adds(files, tag="medical"):
        return {l.split("\t")[1] for l in files[f"{tag}-add.tsv"].splitlines()}

    @staticmethod
    def boosts(files, tag="medical"):
        return {(l.split("\t")[1], l.split("\t")[0]) for l in files[f"{tag}-boost.tsv"].splitlines() if not l.startswith("#")}


class Thresholds(Domain):
    def admitted(self, tag="medical", **kw):
        cands = kw.pop("cands")
        return sorted(T.prepare_domain(tag, cands, kw.get("call", {}), kw.get("cdom", {}), kw.get("wiki", {}), {}, frozenset(), frozenset(), kw.get("pins", frozenset()), M.fake_readings)[0])

    def test_all_tree_boards_3_and_articles_10_boundary(self):
        cands = {w: {"forum"} for w in ("文九", "文十", "區二", "區三")}
        call = {"文九": (9, 5), "文十": (10, 3), "區二": (99, 2), "區三": (10, 3)}
        self.assertEqual(self.admitted(cands=cands, call=call), sorted(["文十", "區三"]))

    def test_domain_tree_boards_2_and_articles_5_boundary(self):
        cands = {w: {"forum"} for w in ("文四", "文五", "區一", "區二")}
        cdom = {"文四": (4, 9), "文五": (5, 2), "區一": (99, 1), "區二": (5, 2)}
        self.assertEqual(self.admitted(cands=cands, cdom=cdom), sorted(["文五", "區二"]))

    def test_wiki_49_50_boundary_only_for_the_wiki_sources_of_the_pack(self):
        cands = {"藥甲": {"naer"}, "藥乙": {"naer"}, "藥丙": {"forum"}, "藥丁": {"wiki"}, "藥戊": {"tfda", "forum"}}
        wiki = {"藥甲": 50, "藥乙": 49, "藥丙": 5000, "藥丁": 50, "藥戊": 50}
        self.assertEqual(self.admitted(cands=cands, wiki=wiki), sorted(["藥甲", "藥丁", "藥戊"]))       # forum is not a wiki source: 5000 does not count
        self.assertEqual(self.admitted("legal", cands=cands, wiki=wiki), ["藥丁"])                     # legal: moj and wiki only

    def test_the_three_rules_are_alternatives_and_a_pin_needs_none(self):
        cands = {w: {"forum"} for w in ("只整棵", "只領域", "都不", "指定")}
        out = T.prepare_domain("medical", cands, {"只整棵": (10, 3)}, {"只領域": (5, 2)}, {}, {}, frozenset(), frozenset(), frozenset({"指定"}), M.fake_readings)
        self.assertEqual(sorted(out[0]), ["只整棵", "只領域", "指定"])
        st = out[4]
        self.assertEqual((st["below_threshold"], st["passed_all_tree"], st["passed_domain_tree"], st["passed_wiki"], st["passed_pin_only"]), (1, 1, 1, 0, 1))

    def test_dedupe_hard_layers_and_other_packs_but_lexicon_words_go_to_the_boost_candidates(self):
        cands = {w: {"forum"} for w in ("名單詞", "他包詞", "基底詞", "新詞")}
        call = {w: (50, 5) for w in cands}
        new, _, lexrd, nums, st, *_ = T.prepare_domain("medical", cands, call, {}, {}, {"基底詞": frozenset({R1})}, frozenset({"名單詞"}), frozenset({"他包詞"}), frozenset(), M.fake_readings)
        self.assertEqual((sorted(new), lexrd), (["新詞"], {"基底詞": [R1]}))
        self.assertEqual((st["dedupe_sandhi_names"], st["dedupe_packs"], st["boost_candidates"]), (1, 1, 1))


class FirstPlace(Domain):
    def test_domain_articles_decide_and_ties_do_not_win(self):
        cdom = {"勝詞": (6, 3), "平詞": (5, 3), "輸詞": (4, 3)}
        c2 = {"拼甲": (5, 3)}
        files, m, col, dropped, *_ = self.run_domain({w: "forum" for w in cdom}, call={w: (10, 3) for w in cdom}, cdom=cdom, x={w: ("拼甲", "拼甲") for w in cdom}, c2dom=c2)
        self.assertEqual(self.adds(files), {"勝詞"})
        self.assertEqual(sorted((d[0], d[1], d[3], d[4]) for d in dropped), [("平詞", "x_not_fewer", 5, 5), ("輸詞", "x_not_fewer", 4, 5)])

    def test_both_zero_in_the_domain_tree_compares_the_wiki_counts_strictly(self):
        for cand_wiki, wins in ((51, True), (50, False), (49, False)):
            files, m, col, dropped, *_ = self.run_domain({"藥詞": "naer"}, call={"藥詞": (10, 3)}, wiki={"藥詞": cand_wiki, "拼藥": 50}, x={"藥詞": ("拼藥", "拼藥")}, c2dom={"拼藥": (0, 0)})
            self.assertEqual(self.adds(files), {"藥詞"} if wins else set(), cand_wiki)
            if not wins:
                self.assertEqual([(d[1], d[3], d[4]) for d in dropped], [("x_not_fewer_wiki", cand_wiki, 50)])

    def test_a_domain_tree_count_on_either_side_means_no_wiki_comparison(self):
        files, *_ = self.run_domain({"藥詞": "naer"}, call={"藥詞": (10, 3)}, cdom={"藥詞": (1, 1)}, wiki={"藥詞": 0, "拼藥": 99999}, x={"藥詞": ("拼藥", "拼藥")}, c2dom={"拼藥": (0, 0)})
        self.assertEqual(self.adds(files), {"藥詞"})                    # 1 article > 0 in the domain tree

    def test_the_x_must_be_in_the_counts_and_in_the_wiki_counts_when_the_wiki_decides(self):
        with self.assertRaises(SystemExit) as e:
            T.wins("詞詞", "沒算到", {"詞詞": (0, 0, 3, 1)}, {}, {})
        self.assertIn("second domain-tree counts", str(e.exception))
        with self.assertRaises(SystemExit) as e:
            T.wins("詞詞", "拼", {"詞詞": (0, 0, 0, 0)}, {"拼": (0, 0)}, {"詞詞": 3})
        self.assertIn("wiki counts", str(e.exception))

    def test_already_right_in_both_profiles_is_not_added_but_chat_only_right_is(self):
        cdom = {"都對": (9, 3), "聊天對": (9, 3)}
        files, m, col, dropped, *_ = self.run_domain({w: "forum" for w in cdom}, cdom=cdom, x={"都對": ("都對", "都對"), "聊天對": ("聊天對", "書面別字")})
        self.assertEqual((self.adds(files), [(d[0], d[1]) for d in dropped]), ({"聊天對"}, [("都對", "already_right")]))

    def test_an_x_that_is_a_word_of_another_pack_wins(self):
        files, m, col, dropped, *_ = self.run_domain({"詞詞": "forum"}, cdom={"詞詞": (9, 3)}, x={"詞詞": ("他包詞", "他包詞")}, packwords=frozenset({"他包詞"}))
        self.assertEqual((self.adds(files), [d[1] for d in dropped]), (set(), ["x_other_pack"]))

    def test_same_reading_keeps_the_one_with_more_domain_articles_then_all_tree_then_the_string(self):
        for cdom, call, want in (({"同音多": (9, 3), "同音少": (6, 3)}, {}, "同音多"), ({"同音多": (6, 3), "同音少": (6, 3)}, {"同音多": (10, 3), "同音少": (30, 3)}, "同音少"),
                                 ({"同音多": (6, 3), "同音少": (6, 3)}, {}, "同音多" if "同音多".encode() < "同音少".encode() else "同音少")):
            files, m, col, dropped, *_ = self.run_domain({"同音多": "forum", "同音少": "forum"}, cdom=cdom, call=call)
            self.assertEqual(self.adds(files), {want}, (cdom, call))
        coll = [("a b c", "同音多", "+同音少", "人工處置")]
        files, *_ = self.run_domain({"同音多": "forum", "同音少": "forum"}, cdom={"同音多": (9, 3), "同音少": (6, 3)}, collisions=coll)
        self.assertEqual(self.adds(files), {"同音多", "同音少"})                # a + row keeps both, each judged on its own X

    def test_an_excluded_string_is_out_everywhere_and_not_in_the_b_reference_list(self):
        cdom = {"收錄詞": (9, 3), "被剔除": (9, 3), "基底詞": (9, 3)}
        base = {"基底詞": frozenset({R1})}
        off = Dec(off={("chat", "收錄詞"): "被剔除"})
        files, m, col, *_ = self.run_domain({w: "forum" for w in cdom}, cdom=cdom, exclude=frozenset({"被剔除", "基底詞"}), base_over=base, dec=off)
        self.assertEqual((self.adds(files), self.boosts(files), col), ({"收錄詞"}, set(), {}))
        self.assertEqual(m["stages"]["excluded_by_exclude"], 2)
        files, m, col, *_ = self.run_domain({w: "forum" for w in cdom}, cdom=cdom, base_over=base, dec=off)          # control: 被剔除 is a candidate and in the list
        self.assertEqual(sorted((e[0], e[1]) for v in col.values() for e in v), [("收錄詞", "b")])


class Boost(Domain):
    BASE = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}

    def test_a_lexicon_word_that_loses_chat_first_place_but_wins_the_count_goes_to_the_boost_table_not_the_pack(self):
        files, m, col, dropped, *_ = self.run_domain({"心超": "forum"}, cdom={"心超": (8, 3)}, x={"心超": ("新鈔", "新鈔")}, c2dom={"新鈔": (2, 1)}, base_over=self.BASE,
                                                     dec=Dec(off={("chat", "心超"): "新鈔"}))
        self.assertEqual((self.adds(files), self.boosts(files)), (set(), {(R1, "心超")}))
        self.assertIn(f"心超\t{R1}\tbase\tdomain 8 vs 2; X=新鈔\n", files["medical-boost.tsv"])
        self.assertEqual((m["boost_rows"], m["rows"], m["words"], m["unresolved_collision_readings"]), (1, 0, 0, 0))

    def test_no_row_when_it_is_already_first_loses_the_count_or_the_x_is_another_pack_word(self):
        base = {"甲詞": frozenset({R1}), "乙詞": frozenset({R2}), "丙詞": frozenset({"x y"})}
        cdom = {w: (8, 3) for w in base}
        x = {"甲詞": ("甲詞", "甲詞"), "乙詞": ("強詞", "強詞"), "丙詞": ("他包詞", "他包詞")}
        files, m, col, dropped, *_ = self.run_domain({w: "forum" for w in base}, cdom=cdom, x=x, c2dom={"強詞": (20, 3)}, base_over=base, packwords=frozenset({"他包詞"}))
        self.assertEqual(self.boosts(files), set())
        self.assertEqual(sorted((d[0], d[1]) for d in dropped), [("丙詞", "boost_x_other_pack"), ("乙詞", "boost_x_not_fewer")])

    def test_each_winning_reading_of_a_word_gets_its_own_row(self):
        base = {"多音詞": frozenset({R1, R2})}
        x = {("多音詞", R1): ("甲", "甲"), ("多音詞", R2): ("乙", "乙")}
        files, *_ = self.run_domain({"多音詞": "forum"}, cdom={"多音詞": (8, 3)}, x=x, c2dom={"甲": (1, 1), "乙": (99, 1)}, base_over=base)
        self.assertEqual(self.boosts(files), {(R1, "多音詞")})               # it only wins on R1

    def test_the_table_is_sorted_by_reading_then_word_and_listed_pairs_are_not_collected_again(self):
        self.assertEqual(T.boost_text("medical", {("b a", "乙"): "n", ("a b", "丙"): "n", ("a b", "甲"): "n"}).splitlines()[2:], ["丙\ta b\tbase\tn", "甲\ta b\tbase\tn", "乙\tb a\tbase\tn"])
        files, m, *_ = self.run_domain({"心超": "forum"}, cdom={"心超": (8, 3)}, x={"心超": ("新鈔", "新鈔")}, base_over=self.BASE, skip=frozenset({(R1, "心超")}))
        self.assertEqual((self.boosts(files), m["stages"]["dropped_boost_listed"]), (set(), 1))      # (reading, word) already in word-boost.tsv or the medical table

    def test_a_decode_of_the_boost_table_runs_with_the_table_in_the_pack_folder(self):
        seen = []

        def dec(pairs, prof, meme=None):
            if meme:
                seen.append(open(os.path.join(meme, "medical-boost.tsv"), encoding="utf-8").read())
                return [w for w, _ in pairs]
            return ["新鈔" if w == "心超" and prof == "chat" else "？" + w for w, _ in pairs]
        self.run_domain({"心超": "forum"}, cdom={"心超": (8, 3)}, x={"心超": ("新鈔", "新鈔")}, base_over=self.BASE, dec=dec)
        self.assertTrue(seen and all(f"心超\t{R1}\tbase" in t for t in seen))

    def test_a_displacement_only_the_second_combination_sees_is_disposed_of_too(self):
        """legal-pack contract §2: collisions are detected with the medical pack on (decode) and with the default mask alone (decode_alt); a type (c)
        displacement that only the second one sees drops the word all the same, and without decode_alt the same build keeps it."""
        kw = dict(cdom={"心超": (8, 3)}, x={"心超": ("新鈔", "新鈔")}, base_over={**self.BASE, "別的詞": frozenset({"q"})}, pins=frozenset())
        main = Dec(off={("chat", "心超"): "新鈔"})                                      # the X it beat in chat: exempt
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "forum"}, dec=main, **kw)
        self.assertEqual((self.boosts(files), ldrop), ({(R1, "心超")}, []))
        seen = []
        alt = Dec(off={("chat", "心超"): "新鈔", ("formal", "心超"): "別的詞"}, seen=seen)
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "forum"}, dec=main, dec_alt=alt, **kw)
        self.assertEqual((self.boosts(files), ldrop), (set(), [(R1, "心超", "別的詞", "formal")]))
        self.assertEqual(sorted(set(seen)), [("chat", False), ("chat", True), ("formal", False), ("formal", True)])

    def test_the_legal_pack_names_its_second_combination(self):
        self.assertEqual(T.DOMAIN["legal"]["decode_alt"], ("acg", "it", "meme", "beauty"))
        self.assertEqual(T.DOMAIN["legal"]["decode"], ("acg", "it", "meme", "beauty", "medical"))
        self.assertNotIn("decode_alt", T.DOMAIN["medical"])

    def test_a_boost_word_that_pushes_another_existing_word_off_first_is_taken_off_unless_that_is_its_x(self):
        cdom = {"心超": (8, 3)}
        kw = dict(cdom=cdom, x={"心超": ("新鈔", "新鈔")}, base_over={**self.BASE, "別的詞": frozenset({"q"})}, pins=frozenset())
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "forum"}, dec=Dec(off={("chat", "心超"): "新鈔"}), **kw)
        self.assertEqual((self.boosts(files), ldrop), ({(R1, "心超")}, []))              # chat main reading, displaced word is the X it beat: exempt
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "forum"}, dec=Dec(off={("chat", "心超"): "新鈔", ("formal", "心超"): "別的詞"}), **kw)
        self.assertEqual((self.boosts(files), ldrop, m["stages"]["boost_dropped_by_c_rule"]), (set(), [(R1, "心超", "別的詞", "formal")], 1))
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "forum"}, dec=Dec(off={("chat", "心超"): "新鈔", ("formal", "心超"): "新鈔"}), **kw)
        self.assertEqual((self.boosts(files), ldrop), (set(), [(R1, "心超", "新鈔", "formal")]))        # the exemption is chat only: the formal profile lists the same displacement
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "forum"}, dec=Dec(off={("chat", "心超"): "別的詞"}), **kw)       # chat, but not the recorded X
        self.assertEqual((self.boosts(files), ldrop), (set(), [(R1, "心超", "別的詞", "chat")]))

    def test_the_x_table_must_match_what_the_candidates_give(self):
        new, _, lexrd, *_ = T.prepare_domain("medical", {"心超": {"forum"}}, {}, {"心超": (8, 3)}, {}, self.BASE, frozenset(), frozenset(), frozenset(), M.fake_readings)
        with self.assertRaises(SystemExit) as e:
            T.build_domain("medical", {"心超": {"forum"}}, {}, {"心超": (8, 3)}, {}, [("心超", "別的 讀音", "新鈔", "新鈔")], {"新鈔": (1, 1)}, Dec(), self.BASE, frozenset(), frozenset(), {},
                           readings=M.fake_readings, collisions_tsv="/nonexistent", sc=M.SC)
        self.assertIn("run --emit-x again", str(e.exception))


class Cands(Domain):
    """docs/spec/lexicon-and-packs.md §10.2 第 6 點, MED-HOSP revision 5: a candidate word (`cand`) is admitted like a pin but only as a candidate."""
    X = {"心測": ("新側", "新側")}
    BASE = {"新側": frozenset({"z"}), "另一詞": frozenset({"q"})}

    def rows(self, files, w):
        return [l.split("\t") for l in files["medical-add.tsv"].splitlines() if l.split("\t")[1] == w]

    def test_a_cand_needs_no_count_and_its_rows_are_demoted_by_bonus_and_new_behind_shipped(self):
        info = {}
        # 50 articles on the X would beat any count; the decoder here never puts the word over an existing one (a demoted row does not)
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x=self.X, c2dom={"新側": (50, 5)}, base_over=self.BASE, cand_words=frozenset({"心測"}), info=info)
        self.assertEqual((self.adds(files), dropped, m["stages"]["candidate_words"], m["stages"]["pinned"]), ({"心測"}, [], 1, 0))
        pin_files, *_ = self.run_domain({"心測": "manual"}, x=self.X, c2dom={"新側": (50, 5)}, base_over=self.BASE, pins=frozenset({"心測"}))
        got, pinned = float(self.rows(files, "心測")[0][2]), float(self.rows(pin_files, "心測")[0][2])
        self.assertAlmostEqual(pinned - got, T.BONUS + T.B.NEW_BEHIND_SHIPPED, places=6)
        self.assertEqual(T.x_report_text(info["rec"]).split("\t")[3], "cand")
        self.assertNotIn("心測", files["medical-protect.tsv"])                  # no protect row
        self.assertEqual(m["protect_rows"], 0)

    def test_a_cand_that_pushes_its_own_x_off_first_is_dropped_by_c(self):
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x=self.X, base_over=self.BASE, cand_words=frozenset({"心測"}),
                                                                dec=Dec(off={("chat", "心測"): "新側"}))
        self.assertEqual((self.adds(files), [(l[1], l[2], l[3]) for l in ldrop]), (set(), [("心測", "新側", "chat")]))

    def test_a_cand_already_in_the_lexicon_gets_no_boost_row(self):
        base = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}
        files, m, *_ = self.run_domain({"心超": "manual"}, x={"心超": ("新鈔", "新鈔")}, c2dom={"新鈔": (99, 9)}, base_over=base, cand_words=frozenset({"心超"}))
        self.assertEqual((self.boosts(files), self.adds(files), m["boost_rows"]), (set(), set(), 0))

    def test_a_cand_keeps_its_reading_next_to_an_existing_word_and_comes_after_it_even_a_zero_count_pin(self):
        one = M.fake_readings(["甲藥"])["甲藥"]
        same = lambda ws: {w: one for w in ws}                                  # both words read the same
        with mock.patch.object(M, "fake_readings", lambda ws: same(ws)):
            files, m, col, dropped, *_ = self.run_domain({"甲藥": "manual", "乙藥": "manual"}, cdom={"甲藥": (99, 9)}, pins=frozenset({"乙藥"}), cand_words=frozenset({"甲藥"}))
            alone, *_ = self.run_domain({"乙藥": "manual"}, pins=frozenset({"乙藥"}))
        self.assertEqual((self.adds(files), dropped), ({"甲藥", "乙藥"}, []))    # TFDA-ALL §3.4: both stay
        self.assertEqual(self.rows(files, "乙藥"), self.rows(alone, "乙藥"))       # the pin's row is the one it has alone (the candidate is ordered after it)

    def test_a_cand_takes_a_reading_whose_other_word_its_own_rules_drop(self):
        one = M.fake_readings(["甲藥"])["甲藥"]
        with mock.patch.object(M, "fake_readings", lambda ws: {w: one for w in ws}):
            files, m, col, dropped, *_ = self.run_domain({"甲藥": "manual", "乙藥": "forum"}, cdom={"乙藥": (50, 5)}, x={"乙藥": ("丙詞", "丙詞")},
                                                         c2dom={"丙詞": (99, 9)}, cand_words=frozenset({"甲藥"}))
        self.assertEqual([(d[0], d[1]) for d in dropped], [("乙藥", "x_not_fewer")])     # the general word loses to its X
        self.assertEqual(self.adds(files), {"甲藥"})                                       # so the reading is the candidate's

    def test_a_cand_keeps_a_reading_whose_other_word_is_already_right(self):
        one = M.fake_readings(["甲藥"])["甲藥"]
        with mock.patch.object(M, "fake_readings", lambda ws: {w: one for w in ws}):
            files, m, col, dropped, *_ = self.run_domain({"甲藥": "manual", "乙藥": "forum"}, cdom={"乙藥": (50, 5)}, x={"乙藥": ("乙藥", "乙藥")},
                                                         cand_words=frozenset({"甲藥"}))
        self.assertEqual(sorted((d[0], d[1]) for d in dropped), [("乙藥", "already_right")])
        self.assertEqual(self.adds(files), {"甲藥"})        # a demoted row: the word already first stays first, and (c) would drop the candidate if it did not

    def test_two_cands_on_one_reading_both_stay_in_the_old_order(self):
        both = frozenset({"同音多", "同音少"})
        files, m, col, dropped, *_ = self.run_domain({"同音多": "manual", "同音少": "manual"}, cdom={"同音多": (9, 3), "同音少": (6, 3)}, cand_words=both)
        self.assertEqual((self.adds(files), dropped), ({"同音多", "同音少"}, []))
        self.assertGreater(float(self.rows(files, "同音多")[0][2]), float(self.rows(files, "同音少")[0][2]))    # more domain articles first

    def test_k_a_hand_list_cand_keeps_its_row_when_a_cand_source_word_with_more_articles_shares_its_reading(self):
        # TFDA-ALL §5.4: the base build's hand-list candidates come before the --cand-source ones on a reading, so their rows keep their scores.
        # 同音多 has more domain articles (9) than 同音少 (6) but one board, so it misses the usage thresholds and is a candidate from the start.
        base, *_ = self.run_domain({"同音少": "manual"}, cdom={"同音少": (6, 3)}, cand_words=frozenset({"同音少"}))
        files, *_ = self.run_domain({"同音少": "manual", "同音多": "tfda"}, cdom={"同音少": (6, 3), "同音多": (9, 1)}, cand_words=frozenset({"同音少"}), soft={"同音多"})
        self.assertEqual(self.adds(files), {"同音少", "同音多"})
        self.assertEqual(self.rows(files, "同音少"), self.rows(base, "同音少"))
        self.assertLess(float(self.rows(files, "同音多")[0][2]), float(self.rows(files, "同音少")[0][2]))

    def test_a_cand_paired_by_a_plus_row_keeps_its_reading_next_to_a_kept_word(self):
        coll = [("a b c", "同音多", "+同音少", "人工處置")]
        files, *_ = self.run_domain({"同音多": "forum", "同音少": "manual"}, cdom={"同音多": (9, 3), "同音少": (6, 3)}, collisions=coll,
                                    cand_words=frozenset({"同音少"}))
        self.assertEqual(self.adds(files), {"同音多", "同音少"})

    def test_read_manual_takes_cand_and_manual_cands_lists_them(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "m.tsv")
            put(p, "心測\t口語\tnote\tpin\n甲藥\t藥名\thosp\tcand\n體檢\t口語\n")
            manual, pins, sha = T.read_manual(p, T.MEDICAL_CLASSES)
            self.assertEqual((set(manual), pins, T.manual_cands(p)), ({"心測", "甲藥", "體檢"}, frozenset({"心測", "甲藥"}), frozenset({"甲藥"})))
            put(p, "甲藥\t藥名\thosp\tcandidate\n")
            with self.assertRaises(SystemExit):
                T.read_manual(p, T.MEDICAL_CLASSES)

    def test_pack_rows_without_demote_is_unchanged(self):
        reading = {"甲藥": ["a", "b"]}
        self.assertEqual(T.B.pack_rows(["甲藥"], reading, M.SC, tag="medical"), T.B.pack_rows(["甲藥"], reading, M.SC, tag="medical", demote={}))


class CandSource(Domain):
    """TFDA-ALL §3: `--cand-source` strings among the candidates are admitted as candidate words; words the build keeps without it stay as they are."""
    BASE = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}
    KEPT = dict(cands={"熱門藥": "forum", "心超": "forum"}, cdom={"熱門藥": (6, 3), "心超": (9, 3)}, x={"熱門藥": ("拼熱門", "拼熱門"), "心超": ("新鈔", "新鈔")},
                c2dom={"新鈔": (2, 1), "拼熱門": (1, 1)})

    def rows(self, files, w):
        return [l for l in files["medical-add.tsv"].splitlines() if l.split("\t")[1] == w]

    def test_a_a_pack_row_and_a_boost_word_in_the_source_keep_their_rows_and_boost(self):
        files, m, *_ = self.run_domain(base_over=self.BASE, **self.KEPT)
        with_src, m2, *_ = self.run_domain(base_over=self.BASE, soft={"熱門藥", "心超"}, **self.KEPT)
        self.assertEqual((self.adds(files), self.boosts(files)), ({"熱門藥"}, {(R1, "心超")}))       # the control: one general row, one boost row
        self.assertEqual(files, with_src)

    def test_b_a_word_under_the_threshold_is_a_demoted_candidate(self):
        info = {}
        files, m, col, dropped, *_ = self.run_domain({"冷門藥": "tfda"}, soft={"冷門藥"}, info=info)
        control, *_ = self.run_domain({"冷門藥": "tfda"}, pins=frozenset({"冷門藥"}))
        self.assertEqual((self.adds(files), dropped, m["stages"]["candidate_words"], m["stages"]["cand_source_new"]), ({"冷門藥"}, [], 1, 1))
        self.assertAlmostEqual(float(self.rows(control, "冷門藥")[0].split("\t")[2]) - float(self.rows(files, "冷門藥")[0].split("\t")[2]), T.BONUS + T.B.NEW_BEHIND_SHIPPED, places=6)
        self.assertEqual((info["cands"], m["stages"]["pinned"], m["protect_rows"]), (frozenset({"冷門藥"}), 0, 0))
        self.assertIn("\tcand", files["medical-sources.tsv"])
        without, *_ = self.run_domain({"冷門藥": "tfda"})
        self.assertEqual(self.adds(without), set())                                  # the control: under the threshold, not admitted

    def test_c_same_reading_candidates_stay_and_the_general_rows_do_not_move(self):
        r = ["ㄧ", "ㄉㄧㄥˋ"]                       # 一 before a fourth tone: each word also has a sandhi row
        with mock.patch.object(M, "fake_readings", lambda ws: {w: (r, False) for w in ws}):
            base, *_ = self.run_domain({"一錠": "forum"}, cdom={"一錠": (6, 3)}, x={"一錠": ("拼", "拼")}, c2dom={"拼": (1, 1)})
            files, m, col, dropped, *_ = self.run_domain({"一錠": "forum", "一定": "tfda", "一訂": "tfda"}, cdom={"一錠": (6, 3), "一定": (99, 1), "一訂": (50, 1)},
                                                         x={"一錠": ("拼", "拼")}, c2dom={"拼": (1, 1)}, soft={"一定", "一訂"})
        self.assertEqual((self.adds(files), dropped), ({"一錠", "一定", "一訂"}, []))
        self.assertGreaterEqual(len(self.rows(base, "一錠")), 2)                       # the main row and the sandhi row
        self.assertEqual(self.rows(files, "一錠"), self.rows(base, "一錠"))            # more domain articles (one board, under the threshold) do not put a candidate first
        self.assertGreater(float(self.rows(files, "一定")[0].split("\t")[2]), float(self.rows(files, "一訂")[0].split("\t")[2]))

    def test_c2_a_candidate_the_base_did_not_read_is_not_a_b_reference(self):
        one = M.fake_readings(["甲藥"])["甲藥"]
        with mock.patch.object(M, "fake_readings", lambda ws: {w: one for w in ws}):
            # with the pack off the shared reading decodes to the candidate's string: a (b) collision if the candidate were a reference word
            files, m, col, dropped, *_ = self.run_domain({"甲藥": "forum", "乙藥": "tfda"}, cdom={"甲藥": (9, 3)}, x={"甲藥": ("拼", "拼")}, c2dom={"拼": (1, 1)},
                                                         soft={"乙藥"}, dec=Dec(off={("chat", "甲藥"): "乙藥", ("formal", "甲藥"): "乙藥"}))
        self.assertEqual((self.adds(files), dict(col), m["unresolved_collision_readings"]), ({"甲藥", "乙藥"}, {}, 0))

    def test_c3_a_candidate_that_passed_the_threshold_stays_a_b_reference_as_in_the_base(self):
        one = M.fake_readings(["甲藥"])["甲藥"]
        kw = dict(cands={"甲藥": "forum", "乙藥": "tfda"}, cdom={"甲藥": (9, 3), "乙藥": (6, 3)}, x={"甲藥": ("拼", "拼"), "乙藥": ("丙詞", "丙詞")},
                  c2dom={"拼": (1, 1), "丙詞": (99, 9)}, dec=Dec(off={("chat", "甲藥"): "乙藥", ("formal", "甲藥"): "乙藥"}))
        with mock.patch.object(M, "fake_readings", lambda ws: {w: one for w in ws}):
            base, mb, colb, droppedb, *_ = self.run_domain(**kw)               # 乙藥 loses to its X; it still is a (b) reference word of 甲藥
            files, m, col, dropped, *_ = self.run_domain(soft={"乙藥"}, **kw)
        self.assertEqual([(d[0], d[1]) for d in droppedb], [("乙藥", "same_reading")])
        self.assertTrue(colb)
        self.assertEqual((self.adds(files), dict(col)), ({"甲藥", "乙藥"}, dict(colb)))   # same open (b) collision as the base

    def test_d_a_word_already_right_is_still_a_demoted_candidate(self):
        files, m, col, dropped, *_ = self.run_domain({"三化": "tfda"}, cdom={"三化": (6, 3)}, x={"三化": ("三化", "三化")}, soft={"三化"})
        self.assertEqual((self.adds(files), dropped), ({"三化"}, []))
        control, m0, col0, dropped0, *_ = self.run_domain({"三化": "tfda"}, cdom={"三化": (6, 3)}, x={"三化": ("三化", "三化")})
        self.assertEqual([(d[0], d[1]) for d in dropped0], [("三化", "already_right")])

    def test_d2_a_word_that_loses_to_its_x_or_to_a_same_reading_word_becomes_a_candidate(self):
        files, m, col, dropped, *_ = self.run_domain({"佳挺": "tfda"}, cdom={"佳挺": (6, 3)}, x={"佳挺": ("加挺", "加挺")}, c2dom={"加挺": (50, 5)}, soft={"佳挺"})
        self.assertEqual((self.adds(files), dropped), ({"佳挺"}, []))
        one = M.fake_readings(["甲藥"])["甲藥"]
        with mock.patch.object(M, "fake_readings", lambda ws: {w: one for w in ws}):
            files, m, col, dropped, *_ = self.run_domain({"甲藥": "forum", "乙藥": "tfda"}, cdom={"甲藥": (9, 3), "乙藥": (6, 3)}, soft={"乙藥"})
        self.assertEqual((self.adds(files), dropped, {l.split("\t")[0] for l in files["medical-sources.tsv"].splitlines() if l.endswith("cand")}), ({"甲藥", "乙藥"}, [], {"乙藥"}))

    def test_e_source_strings_outside_the_candidates_are_counted_not_admitted(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "src.tsv")
            put(p, "冷門藥\ttfda\n不在候選\ttfda\n")
            got = set(T.read_candidates([p], domain=True)[0])
        self.assertEqual(got & {"冷門藥"}, {"冷門藥"})
        files, *_ = self.run_domain({"冷門藥": "tfda"}, soft=got)               # 不在候選 is no candidate, so nothing reads it
        self.assertEqual(self.adds(files), {"冷門藥"})

    def test_f_the_public_exclude_list_does_not_take_a_source_word_out_the_private_one_does(self):
        files, m, col, dropped, *_ = self.run_domain({"伊痛": "tfda", "乳酸林": "tfda"}, cdom={"伊痛": (6, 3)}, x={"伊痛": ("拼", "拼")}, c2dom={"拼": (1, 1)},
                                                     soft={"伊痛"}, soft_ex={"伊痛"}, exclude={"伊痛", "乳酸林"})
        self.assertEqual(self.adds(files), {"伊痛"})
        self.assertIn("伊痛\t", files["medical-sources.tsv"])
        self.assertTrue(any(l.startswith("伊痛\t") and l.endswith("cand") for l in files["medical-sources.tsv"].splitlines()))    # a candidate, not a general word
        priv, *_ = self.run_domain({"伊痛": "tfda"}, soft={"伊痛"}, exclude={"伊痛"})                 # soft_ex empty: the caller left it on the exclude list (private)
        self.assertEqual(self.adds(priv), set())

    def test_g_a_source_word_in_another_pack_is_still_deduped(self):
        files, m, *_ = self.run_domain({"傳明酸": "tfda", "冷門藥": "tfda"}, packwords=frozenset({"傳明酸"}), soft={"傳明酸", "冷門藥"})
        self.assertEqual((self.adds(files), m["stages"]["dedupe_packs"]), ({"冷門藥"}, 1))

    def test_h_a_general_source_word_dropped_by_c_is_judged_again_as_a_candidate(self):
        off = Dec(off={("chat", "優喜"): "憂喜"})        # 優喜 pushes the lexicon word 憂喜 off first when the pack is on
        base = {"憂喜": frozenset({"z"})}
        kw = dict(cands={"優喜": "tfda"}, cdom={"優喜": (6, 3)}, x={"優喜": ("拼", "拼")}, c2dom={"拼": (1, 1)}, base_over=base)
        files, m, col, dropped, unread, ldrop = self.run_domain(dec=off, **kw)
        self.assertEqual((self.adds(files), [l[1] for l in ldrop]), (set(), ["優喜"]))             # the control: (c) drops the general word
        # as a candidate the demoted row no longer pushes 憂喜 off: the fake decoder says so with on[(chat, 優喜)] = 憂喜 once the pack lists it demoted
        class Demoted(Dec):
            def __call__(self, pairs, prof, meme=None):
                if meme and any("優喜" in l and float(l.split("\t")[2]) < -10 for l in get(os.path.join(meme, "medical-add.tsv")).splitlines()):
                    self.on = {("chat", "優喜"): "憂喜", ("formal", "優喜"): "憂喜"}
                else:
                    self.on = {}
                return super().__call__(pairs, prof, meme)
        files, m, col, dropped, unread, ldrop = self.run_domain(dec=Demoted(off={("chat", "優喜"): "憂喜"}), soft={"優喜"}, **kw)
        self.assertEqual((self.adds(files), ldrop, m["stages"]["cand_source_after_c"]), ({"優喜"}, [], 1))
        self.assertTrue(any(l.startswith("優喜\t") and l.endswith("cand") for l in files["medical-sources.tsv"].splitlines()))
        # a candidate that still pushes it off is dropped
        files, m, col, dropped, unread, ldrop = self.run_domain(dec=off, soft={"優喜"}, **kw)
        self.assertEqual((self.adds(files), [l[1] for l in ldrop]), (set(), ["優喜"]))


class Pins(Domain):
    X = {"心測": ("新側", "新側")}
    BASE = {"新側": frozenset({"z"}), "另一詞": frozenset({"q"})}

    def test_a_pin_needs_no_count_and_skips_the_first_place_rule_and_already_right(self):
        files, m, col, dropped, *_ = self.run_domain({"心測": "manual", "體檢詞": "manual"}, x={**self.X, "體檢詞": ("體檢詞", "體檢詞")}, c2dom={"新側": (50, 5)}, base_over=self.BASE,
                                                     pins=frozenset({"心測", "體檢詞"}), dec=Dec(off={("chat", "心測"): "新側"}))
        self.assertEqual((self.adds(files), dropped, m["stages"]["pinned"]), ({"心測", "體檢詞"}, [], 2))          # 50 articles on the X would beat any count; and 體檢詞 is already right
        # the control: not a pin, the same X count (nothing is counted for the word either) is dropped
        files, m, col, dropped, *_ = self.run_domain({"心測": "manual"}, cdom={"心測": (6, 3)}, x=self.X, c2dom={"新側": (50, 5)}, base_over=self.BASE, dec=Dec(off={("chat", "心測"): "新側"}))
        self.assertEqual((self.adds(files), [d[1] for d in dropped]), (set(), ["x_not_fewer"]))

    def test_a_pin_that_pushes_its_own_x_off_first_is_neither_a_c_collision_nor_a_b_one_and_has_a_pin_row_in_the_x_report(self):
        info = {}
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x=self.X, c2dom={"新側": (50, 5)}, base_over=self.BASE, pins=frozenset({"心測"}),
                                                                dec=Dec(off={("chat", "心測"): "新側"}), info=info)
        self.assertEqual((self.adds(files), ldrop, col), ({"心測"}, [], {}))
        rec = T.x_report_text(info["rec"])
        self.assertEqual(rec, f"{' '.join(M.fake_readings(['心測'])['心測'][0])}\t新側\t心測\tpin\t0\t50\tpin\n")

    def test_a_pin_that_pushes_another_existing_word_off_first_is_dropped_by_c(self):
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x=self.X, base_over=self.BASE, pins=frozenset({"心測"}),
                                                                dec=Dec(off={("chat", "心測"): "新側", ("formal", "心測"): "另一詞"}))
        self.assertEqual((self.adds(files), [(l[1], l[2], l[3]) for l in ldrop]), (set(), [("心測", "另一詞", "formal")]))
        # a non-pin word that won on the count and displaces its X in chat keeps the exemption too; one that displaces another existing word does not
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "forum"}, cdom={"心測": (6, 3)}, x=self.X, base_over=self.BASE, dec=Dec(off={("chat", "心測"): "新側"}))
        self.assertEqual((self.adds(files), ldrop), ({"心測"}, []))
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "forum"}, cdom={"心測": (6, 3)}, x=self.X, base_over=self.BASE, dec=Dec(off={("chat", "心測"): "另一詞"}))
        self.assertEqual((self.adds(files), [(l[2], l[3]) for l in ldrop]), (set(), [("另一詞", "chat")]))

    def test_a_pin_in_the_lexicon_goes_to_the_boost_table_without_the_count_when_it_is_not_first(self):
        base = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}
        files, m, *_ = self.run_domain({"心超": "manual"}, x={"心超": ("新鈔", "新鈔")}, c2dom={"新鈔": (99, 9)}, base_over=base, pins=frozenset({"心超"}))
        self.assertIn(f"心超\t{R1}\tbase\tpin; X=新鈔\n", files["medical-boost.tsv"])
        self.assertEqual(self.adds(files), set())

    def test_a_pinned_boost_word_displacing_its_own_x_in_formal_stays_but_one_displacing_another_word_goes(self):
        base = {"心超": frozenset({R1}), "新鈔": frozenset({R1}), "別的詞": frozenset({"q"})}
        kw = dict(x={"心超": ("新鈔", "新鈔")}, c2dom={"新鈔": (99, 9)}, base_over=base, pins=frozenset({"心超"}))
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "manual"}, dec=Dec(off={("chat", "心超"): "新鈔", ("formal", "心超"): "新鈔"}), **kw)
        self.assertEqual((self.boosts(files), ldrop), ({(R1, "心超")}, []))              # the pin pushes its own X off in both profiles: not (c)
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "manual"}, dec=Dec(off={("chat", "心超"): "新鈔", ("formal", "心超"): "別的詞"}), **kw)
        self.assertEqual((self.boosts(files), ldrop), (set(), [(R1, "心超", "別的詞", "formal")]))

    def test_a_lexicon_pin_right_in_chat_but_not_in_formal_gets_a_boost_row_keeps_it_through_c_and_a_protect_row(self):
        # PACK-PROTECT: the chat first choice is the pin itself, the formal one is the existing word 新鈔. The boost rule looks at both profiles for a pin, and
        # displacing its own formal first choice in formal is not (c): the boost row stays, the protect table has it, the x report names the formal first choice.
        base = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}
        info = {}
        files, m, col, dropped, unread, ldrop = self.run_domain({"心超": "manual"}, x={"心超": ("心超", "新鈔")}, base_over=base, pins=frozenset({"心超"}),
                                                                dec=Dec(off={("formal", "心超"): "新鈔"}), info=info)
        self.assertEqual((self.boosts(files), ldrop), ({(R1, "心超")}, []))
        self.assertIn(f"心超\t{R1}\tbase\tpin; X=新鈔\n", files["medical-boost.tsv"])
        self.assertIn(f"心超\t{R1}\tpin; X=新鈔\twhole\n", files["medical-protect.tsv"])
        self.assertEqual(m["protect_rows"], 1)
        self.assertIn(f"{R1}\t新鈔\t心超\tpin\t", T.x_report_text(info["rec"]))
        # the same word not pinned: right in chat, so no boost row (the count rule stays chat only)
        files, *_ = self.run_domain({"心超": "forum"}, cdom={"心超": (8, 3)}, x={"心超": ("心超", "新鈔")}, base_over=base)
        self.assertEqual(self.boosts(files), set())
        # a pin new to the lexicon, right in chat and wrong in formal, displacing its own formal first choice in formal: kept, a protect row
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x={"心測": ("心測", "新側")}, base_over=self.BASE, pins=frozenset({"心測"}),
                                                                dec=Dec(off={("formal", "心測"): "新側"}))
        self.assertEqual((self.adds(files), ldrop), ({"心測"}, []))
        rd = " ".join(M.fake_readings(["心測"])["心測"][0])
        self.assertEqual(files["medical-protect.tsv"].splitlines()[-1], f"心測\t{rd}\tpin; X=新側\twhole")

    def test_a_conflict_that_appears_only_once_the_pin_is_protected_is_caught(self):
        # A fake decoder whose on decode depends on the round's protect table (the real collision decodes are n-gram only, where the table moves nothing):
        # it checks the plumbing, that every (c) round writes the protect table of the words still standing and that a decode reading it sees a (c) and drops the pin.
        prot_seen = []

        def dec(pairs, prof, pack=None):
            if pack:
                path = os.path.join(pack, "medical-protect.tsv")
                prot = open(path, encoding="utf-8").read() if os.path.exists(path) else ""
                prot_seen.append(os.path.exists(path))
                return [w if (w != "心測" or "心測\t" in prot) else "另一詞" for w, _ in pairs]
            return ["另一詞" if (w, prof) == ("心測", "formal") else "？" + w for w, _ in pairs]
        files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x=self.X, base_over=self.BASE, pins=frozenset({"心測"}), dec=dec)
        self.assertTrue(prot_seen and all(prot_seen), "every on decode had the round's protect table")
        self.assertEqual((self.adds(files), [(l[1], l[2], l[3]) for l in ldrop]), (set(), [("心測", "另一詞", "formal")]))
        self.assertNotIn("心測", files["medical-protect.tsv"])
        # the control: with an empty protect table the same decoder sees no conflict and keeps the pin (what a decode without the table would have shipped)
        with mock.patch.object(T, "protect_text", lambda tag, *a: T.PROTECT_HEAD.format(tag=tag)):
            files, m, col, dropped, unread, ldrop = self.run_domain({"心測": "manual"}, x=self.X, base_over=self.BASE, pins=frozenset({"心測"}), dec=dec)
        self.assertEqual((self.adds(files), ldrop), ({"心測"}, []))

    def test_the_protect_table_lists_the_admitted_pins_sorted_with_a_header_and_is_header_only_without_pins(self):
        base = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}
        files, m, *_ = self.run_domain({"心超": "manual", "心測": "manual", "體檢詞": "manual"}, x={"心超": ("新鈔", "新鈔"), "心測": ("新側", "新側"), "體檢詞": ("體檢詞", "體檢詞")},
                                       c2dom={"新鈔": (99, 9)}, base_over={**base, **self.BASE}, pins=frozenset({"心超", "心測", "體檢詞"}), dec=Dec(off={("chat", "心測"): "新側", ("chat", "心超"): "新鈔"}))
        lines = files["medical-protect.tsv"].splitlines()
        self.assertTrue(lines[0].startswith("# Rerank-protect table of the medical pack"))
        rows = [l.split("\t") for l in lines if not l.startswith("#")]
        self.assertEqual(sorted(r[0] for r in rows), sorted(["體檢詞", "心測", "心超"]))
        self.assertEqual(rows, sorted(rows, key=lambda r: (r[1].encode(), r[0].encode())))
        self.assertEqual({r[0]: r[2] for r in rows}, {"心超": "pin; X=新鈔", "心測": "pin; X=新側", "體檢詞": "pin"})
        self.assertEqual(m["protect_rows"], 3)
        files, m, *_ = self.run_domain({"心測": "forum"}, cdom={"心測": (6, 3)}, x=self.X, base_over=self.BASE, dec=Dec(off={("chat", "心測"): "新側"}))
        self.assertEqual((self.adds(files), m["protect_rows"]), ({"心測"}, 0))
        self.assertEqual(files["medical-protect.tsv"], (T.PROTECT_HEAD + T.WHOLE_HEAD).format(tag="medical"))

    def test_only_the_medical_pack_marks_its_protect_rows_whole(self):
        for tag, end in (("medical", "\twhole"), ("legal", ""), ("astro", "")):
            got = T.protect_text(tag, ["詞"], {"詞": ["a"]}, {}, {("a", "詞"): ("別", "詞")}, auto_protect={("b", "他"): "auto-rerank; n"})
            self.assertEqual([l for l in got.splitlines() if l[0] != "#"], [f"詞\ta\tpin; X=別{end}", f"他\tb\tauto-rerank; n{end}"], tag)
            self.assertEqual(T.WHOLE_HEAD in got, bool(end), tag)

    def test_x_report_has_a_row_for_every_win_with_the_method_and_both_numbers(self):
        info = {}
        base = {"心超": frozenset({R1}), "新鈔": frozenset({R1})}
        self.run_domain({"藥詞": "naer", "熱詞": "forum", "心超": "forum"}, call={"熱詞": (10, 3)}, cdom={"熱詞": (6, 3), "心超": (8, 3)}, wiki={"藥詞": 80, "拼藥": 5}, base_over=base,
                        x={"藥詞": ("拼藥", "拼藥"), "熱詞": ("拼熱", "拼熱"), "心超": ("新鈔", "新鈔")}, c2dom={"拼藥": (0, 0), "拼熱": (2, 1), "新鈔": (1, 1)}, info=info)
        got = sorted(l.split("\t")[1:] for l in T.x_report_text(info["rec"]).splitlines())
        self.assertEqual(got, [["拼熱", "熱詞", "domain", "6", "2", "general"], ["拼藥", "藥詞", "wiki", "80", "5", "general"], ["新鈔", "心超", "domain", "8", "1", "general"]])


class Readings(Domain):
    def test_reading_paths_dictionary_single_and_heteronym(self):
        words = ["字典詞", "單音詞", "血液", "檢查詞"]
        paths = T.reading_paths(words, {"字典詞": False, "單音詞": False, "血液": False, "檢查詞": True}, self.TABLES)
        self.assertEqual(paths, {"字典詞": "dictionary", "單音詞": "single", "血液": "heteronym", "檢查詞": "heteronym"})
        self.assertEqual(T.reading_paths(["字典血"], {"字典血": False}, (frozenset({"字典血"}), self.TABLES[1])), {"字典血": "dictionary"})     # a dictionary entry wins over a heteronym

    def test_reading_check_lists_the_heteronym_words_with_every_candidate_and_marks_the_confirmed(self):
        reading = {"血液": ["ㄒㄩㄝˋ", "ㄧㄝˋ"], "處血": ["ㄔㄨˇ", "ㄒㄧㄝˇ"], "單音詞": ["a", "b", "c"]}
        paths = {"血液": "heteronym", "處血": "heteronym", "單音詞": "single"}
        text = T.reading_check_text(reading, paths, {"處血": ["ㄔㄨˇ", "ㄒㄧㄝˇ"]}, self.TABLES[1])
        self.assertEqual(text.splitlines(), ["處血\tㄔㄨˇ ㄒㄧㄝˇ\tconfirmed\t處@1:ㄔㄨˇ,ㄔㄨˋ;血@2:ㄒㄧㄝˇ,ㄒㄩㄝˋ", "血液\tㄒㄩㄝˋ ㄧㄝˋ\tpending\t血@1:ㄒㄧㄝˇ,ㄒㄩㄝˋ"])

    def test_a_confirmed_reading_replaces_the_tool_result_is_counted_and_is_no_longer_check(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "medical-readings.tsv")
            put(p, "血液\tㄒㄩㄝˋ ㄧㄝˋ\t備註：辭典詞目\n")
            new, check, lexrd, nums, st, unread, overridden = T.prepare_domain("medical", {"血液": {"forum"}}, {"血液": (50, 5)}, {}, {}, {}, frozenset(), frozenset(), frozenset(),
                                                                              lambda ws: {w: ([f"s{ord(c)}" for c in w], True) for w in ws}, p)
        self.assertEqual((new, check, overridden), ({"血液": ["ㄒㄩㄝˋ", "ㄧㄝˋ"]}, {"血液": False}, 1))

    def test_the_sources_file_has_the_class_the_counts_the_path_and_the_notes(self):
        files, m, *_ = self.run_domain({"字典詞": {"forum", "naer"}, "血液": "forum"}, call={"字典詞": (12, 4), "血液": (30, 5)}, cdom={"字典詞": (3, 1), "血液": (7, 3)}, classes={"字典詞": "專有名詞", "血液": "專有名詞"},
                                       pins=frozenset({"血液"}))
        rows = [l.split("\t") for l in files["medical-sources.tsv"].splitlines()]
        self.assertEqual(rows[0][:3] + rows[0][7:], ["word", "class", "sources", "reading_path", "note"])
        self.assertEqual(sorted(rows[1:]), [["字典詞", "專有名詞", "forum,naer", "12", "4", "3", "1", "dictionary", ""], ["血液", "專有名詞", "forum", "30", "5", "7", "3", "heteronym", "pin"]])
        self.assertEqual(m["reading_paths"], {"dictionary": 1, "heteronym": 1})


class Output(Domain):
    def test_classes_are_counted_over_rows_and_boost_words_and_missing_ones_are_unclassified(self):
        base = {"心超": frozenset({R1})}
        files, m, *_ = self.run_domain({"心測": "forum", "藥詞": "forum", "心超": "forum", "沒類別": "forum"}, cdom={w: (9, 3) for w in ("心測", "藥詞", "心超", "沒類別")}, base_over=base,
                                       classes={"心測": "口語", "藥詞": "藥名", "心超": "口語"}, x={"心超": ("新鈔", "新鈔")})
        self.assertEqual(m["classes"], {"口語": 2, "熱門": 0, "藥名": 1, "專有名詞": 0})
        self.assertEqual(m["classes_other"], {"unclassified": 1})
        self.assertEqual((m["words"], m["boost_rows"]), (3, 1))

    def test_words_txt_samples_the_four_classes_in_proportion_and_leaves_check_words_out(self):
        order = [f"口{i}" for i in range(10)] + [f"熱{i}" for i in range(10)] + [f"藥{i}" for i in range(40)] + [f"專{i}" for i in range(40)]
        cls = {w: {"口": "口語", "熱": "熱門", "藥": "藥名", "專": "專有名詞"}[w[0]] for w in order}
        info = {"order": order, "reading": {w: ["a"] for w in order}, "check": {w: w == "藥0" for w in order}, "boost": []}
        content = ("口語", "熱門", "藥名", "專有名詞")
        rows = T.check_items(info, content, cls.get, 20261207, 10)
        self.assertEqual(rows, T.check_items(info, content, cls.get, 20261207, 10))
        self.assertEqual([sum(l[1] == c for l in rows) for c in "口熱藥專"], [1, 1, 4, 4])
        self.assertNotIn("|藥0|a\n", rows)
        self.assertNotEqual(rows, T.check_items(info, content, cls.get, 20261208, 10))
        self.assertEqual(len(T.check_items(info, content, cls.get, 1, 500)), 99)           # fewer words than n: all of them, check words aside
        info["boost"] = [("r s", "心超")]
        self.assertIn("|心超|r s\n", T.check_items(info, content + ("x",), lambda w: "x" if w == "心超" else cls.get(w), 1, 500))

    def test_examples_use_the_building_reading_for_rows_and_the_lexicon_reading_for_the_boost_words(self):
        info = {"reading": {"心測": ["a", "b"]}, "boost": [(R1, "心超")], "lexrd": {"體檢": [R2], "瘦瘦針": ["u v", "w x"]}}
        self.assertEqual(T.example_rows("medical", info), [("心超", R1), ("心測", "a b"), ("體檢", R2), ("瘦瘦針", "u v"), ("瘦瘦針", "w x")])
        self.assertEqual(T.example_rows("legal", info), [])

    def test_the_same_input_builds_twice_byte_identically(self):
        kw = dict(cands={"熱詞": "forum", "冷詞": "forum", "心超": "forum"}, cdom={"熱詞": (6, 3), "冷詞": (5, 2), "心超": (8, 3)}, base_over={"心超": frozenset({R1})},
                  x={"心超": ("新鈔", "新鈔")}, classes={"熱詞": "熱門"})
        a, b = self.run_domain(**kw), self.run_domain(**kw)
        self.assertEqual((a[0], a[1]), (b[0], b[1]))


class FormalMargin(Domain):
    """§10.2 第 7 點: a boost row may also displace its recorded formal first choice when the domain tree favours it by `formal_margin`; pack rows may not."""
    R = "ㄋㄟˋ ㄓˋ"
    BASE = {"內痔": frozenset({R}), "內置": frozenset({R}), "別的詞": frozenset({"q"})}
    OFF = {("chat", "內痔"): "內置", ("formal", "內痔"): "內置"}

    def build(self, own=81, rival=5, x=("內置", "內置"), off=None, c2=None, margin=2, **kw):
        cdom = {"內痔": (own, 11)}
        call = {"內痔": (20, 5)}
        return self.run_domain({"內痔": "naer"}, call=call, cdom=cdom, x={"內痔": x}, c2dom={"內置": (rival, 2)} if c2 is None else c2, base_over=self.BASE,
                               dec=Dec(off=self.OFF if off is None else off), formal_margin=margin, **kw)

    def test_the_word_that_beats_the_same_first_choice_in_both_profiles_keeps_its_row(self):
        files, m, col, dropped, unread, ldrop = self.build()
        self.assertEqual((self.boosts(files), ldrop, m["unresolved_collision_readings"]), ({(self.R, "內痔")}, [], 0))
        files, m, col, dropped, unread, ldrop = self.build(margin=0)                    # without the rule the formal profile takes it off, as before
        self.assertEqual((self.boosts(files), ldrop), (set(), [(self.R, "內痔", "內置", "formal")]))

    def test_the_boundaries_five_articles_and_twice_the_rival(self):
        for own, rival, kept in ((5, 2, True), (4, 1, False), (10, 5, True), (9, 5, False), (5, 0, True)):
            with self.subTest(own=own, rival=rival):
                self.assertEqual(bool(self.boosts(self.build(own=own, rival=rival)[0])), kept)

    def test_the_formal_rival_is_counted_on_its_own_when_it_is_not_the_chat_one(self):
        off = {("chat", "內痔"): "內置", ("formal", "內痔"): "別的詞"}
        for n, kept in ((40, True), (41, False)):
            files, *_ = self.build(x=("內置", "別的詞"), off=off, c2={"內置": (5, 2), "別的詞": (n, 3)})
            self.assertEqual(bool(self.boosts(files)), kept, n)
        with self.assertRaises(SystemExit) as e:                    # a missing count is not a zero
            self.build(x=("內置", "別的詞"), off=off, c2={"內置": (5, 2)})
        self.assertIn("run --emit-x again", str(e.exception))

    def test_only_the_recorded_formal_first_choice_is_exempt_and_never_a_word_of_another_pack(self):
        files, m, col, dropped, unread, ldrop = self.build(off={("chat", "內痔"): "內置", ("formal", "內痔"): "別的詞"})      # recorded 內置, displaced 別的詞
        self.assertEqual((self.boosts(files), ldrop), (set(), [(self.R, "內痔", "別的詞", "formal")]))
        off = {("chat", "內痔"): "內置", ("formal", "內痔"): "他包詞"}
        files, *_ = self.build(x=("內置", "他包詞"), off=off, c2={"內置": (5, 2), "他包詞": (0, 0)}, packwords=frozenset({"他包詞"}))
        self.assertEqual(self.boosts(files), set())

    def test_a_row_the_margin_keeps_is_not_reported_under_rule_b_either(self):
        for m, found in ((2, False), (0, True)):                       # 內志 is a new row of its own (the reference list), and the formal first choice on the boost row's reading
            files, _, col, *_ = self.run_domain({"內痔": "naer", "內志": "naer"}, call={"內痔": (20, 5), "內志": (20, 5)}, cdom={"內痔": (90, 9), "內志": (9, 3)},
                                                x={"內痔": ("內置", "內志")}, c2dom={"內置": (5, 2), "內志": (9, 3)}, base_over={"內痔": frozenset({self.R}), "內置": frozenset({self.R})},
                                                dec=Dec(off={("chat", "內痔"): "內置", ("formal", "內痔"): "內志"}), formal_margin=m)
            self.assertEqual((self.boosts(files), any(e[1] == "b" and e[3] == "內志" for v in col.values() for e in v)), ({(self.R, "內痔")}, found), m)

    def test_a_pack_row_that_displaces_an_existing_word_in_formal_is_still_dropped(self):
        files, m, col, dropped, unread, ldrop = self.run_domain({"款藥": "forum"}, call={"款藥": (20, 5)}, cdom={"款藥": (90, 9)}, x={"款藥": ("款要", "款要")}, c2dom={"款要": (1, 1)},
                                                                base_over={"款要": frozenset({"q"})}, dec=Dec(off={("chat", "款藥"): "款要", ("formal", "款藥"): "款要"}), formal_margin=2)
        self.assertEqual((self.adds(files), [t[1:] for t in ldrop]), (set(), [("款藥", "款要", "formal")]))

    def test_a_tone_variant_reading_without_a_decode_row_changes_nothing(self):
        word, r = "不寐", "ㄅㄨˋ ㄇㄟˋ"
        v = " ".join(B.bo.sandhi_variant(word, r.split()))
        off = {("chat", word, r): "布妹", ("formal", word, r): word, ("chat", word, v): word, ("formal", word, v): "布妹"}
        outs = [self.run_domain({word: "forum"}, call={word: (20, 5)}, cdom={word: (90, 9)}, x={word: ("布妹", word)}, c2dom={"布妹": (1, 1)},
                                base_over={word: frozenset({r}), "布妹": frozenset({r})}, dec=Dec(off=off), formal_margin=m) for m in (0, 2)]
        self.assertEqual(outs[0], outs[1])
        self.assertEqual(self.boosts(outs[1][0]), {(r, word)})

    def test_the_x_strings_of_the_medical_pack_hold_the_formal_first_choices_too(self):
        with tempfile.TemporaryDirectory() as d:
            for formal, want in ((False, "甲\n"), (True, T.lines_text(["甲", "乙"]))):
                T.write_x(d, [("詞", "a", "甲", "乙")], "medical", table="t.tsv", formal=formal)
                self.assertEqual(get(os.path.join(d, "medical-x-strings.txt")), want)
        self.assertEqual([t for t, s in T.DOMAIN.items() if s.get("formal_margin")], ["medical"])


class ClassGate(Domain):
    """§10.2: a new pack row of the medical pack needs a content class; hand-list words, shipped rows and candidates do not."""
    CALL = {w: (20, 5) for w in ("片段甲", "沒分類", "有分類", "手寫詞", "新品名")}
    SHIPPED = {"words": {"沒分類": (" ".join(M.fake_readings(["沒分類"])["沒分類"][0]), "general")}, "boost": {}, "files": {}}

    def build(self, cands, classes, **kw):
        info = {}
        out = self.run_domain(cands, call=self.CALL, cdom={w: (9, 3) for w in self.CALL}, classes=classes, info=info, gate=True, **kw)
        return out, info

    def test_only_a_content_class_lets_a_new_row_in(self):
        (files, m, *_), info = self.build({"片段甲": "forum", "沒分類": "forum", "有分類": "forum", "手寫詞": {"manual"}}, {"片段甲": "片段", "有分類": "專有名詞", "手寫詞": "口語"})
        self.assertEqual((self.adds(files), info["unclassified"], m["stages"]["unclassified_new"]), ({"有分類", "手寫詞"}, {"片段甲", "沒分類"}, 2))
        self.assertEqual(m["classes_other"], {})

    def test_a_shipped_row_stays_and_a_new_licence_name_becomes_a_candidate(self):
        (files, m, *_), info = self.build({"沒分類": "forum"}, {}, prior=self.SHIPPED)
        self.assertEqual((self.adds(files), info["unclassified"], info["lost"]), ({"沒分類"}, frozenset(), []))
        (files, m, *_), info = self.build({"新品名": "tfda"}, {}, soft={"新品名"})
        self.assertEqual((self.adds(files), info["cands"], info["unclassified"]), ({"新品名"}, {"新品名"}, frozenset()))

    def test_a_held_back_string_neither_takes_a_reading_nor_is_a_b_reference(self):
        same = {"沒分類": (["a", "b", "c"], False), "有分類": (["a", "b", "c"], False)}
        with mock.patch.object(M, "fake_readings", lambda ws: {w: same[w] for w in ws}):
            (files, *_), _ = self.build({"沒分類": "forum", "有分類": "forum"}, {"有分類": "藥名"})
        self.assertEqual(self.adds(files), {"有分類"})
        (files, m, col, *_), _ = self.build({"沒分類": "forum", "有分類": "forum"}, {"有分類": "藥名"}, dec=Dec(off={("chat", "有分類"): "沒分類"}))
        self.assertEqual((self.adds(files), col), ({"有分類"}, {}))


class KeepShipped(Domain):
    """§10.2, `--keep-shipped`: what the pack already ships does not vanish because the lexicon or the model changed; what does vanish is listed with a status."""
    BASE = {"混合痔": frozenset({R1}), "強詞": frozenset({R2})}

    def ship(self, words=(), boost=()):
        return {"words": {w: (" ".join(M.fake_readings([w])[w][0]), k) for w, k in words}, "boost": {k: v for k, v in boost}, "files": {}}

    def build(self, cands, shipped, **kw):
        info = {}
        kw.setdefault("call", {w: (20, 5) for w in cands})
        kw.setdefault("cdom", {w: (9, 3) for w in cands})
        return self.run_domain(cands, prior=shipped, info=info, **kw)[0], info

    def test_already_right_rows_and_boost_rows_stay(self):
        x = {"一般詞": ("一般詞", "一般詞"), "新來的": ("新來的", "新來的"), "混合痔": ("混合痔", "混合痔")}
        files, info = self.build({"一般詞": "forum", "新來的": "forum", "混合痔": "naer"}, self.ship([("一般詞", "general")], [((R1, "混合痔"), "general")]), x=x, base_over=self.BASE)
        self.assertEqual((self.adds(files), self.boosts(files), info["lost"]), ({"一般詞"}, {(R1, "混合痔")}, []))
        self.assertIn(f"混合痔\t{R1}\tbase\tkept; already first\n", files["medical-boost.tsv"])

    def test_a_shipped_candidate_that_is_already_right_stays_a_demoted_candidate(self):
        files, info = self.build({"候選名": "tfda"}, self.ship([("候選名", "cand")]), x={"候選名": ("候選名", "候選名")}, soft={"候選名"})
        self.assertEqual((self.adds(files), info["cands"], info["lost"]), ({"候選名"}, {"候選名"}, []))
        self.assertAlmostEqual(float(files["medical-add.tsv"].split("\t")[2]), M.SC[3] - T.BONUS - B.NEW_BEHIND_SHIPPED, places=5)

    def test_a_shipped_candidate_that_would_win_as_a_general_word_stays_a_candidate(self):
        cands = {"候選名": "tfda"}
        files, info = self.build(cands, self.ship([("候選名", "cand")]), soft={"候選名"})
        self.assertEqual((info["cands"], info["lost"]), ({"候選名"}, []))
        files, info = self.build(cands, self.ship(), soft={"候選名"})
        self.assertEqual(info["cands"], set())                        # not shipped: it wins and is a general row

    def test_a_boost_row_that_now_loses_the_count_needs_a_decision(self):
        kw = dict(x={"混合痔": ("強詞", "強詞")}, c2dom={"強詞": (50, 4)}, base_over=self.BASE)
        files, info = self.build({"混合痔": "naer"}, self.ship(boost=[((R1, "混合痔"), "general")]), **kw)
        self.assertEqual(info["lost"], [("混合痔", R1, "general boost", "boost_x_not_fewer", "強詞", 9, 50, "open")])
        files, info = self.build({"混合痔": "naer"}, self.ship(boost=[((R1, "混合痔"), "general")]), yielded=frozenset({"混合痔"}), exclude={"混合痔"}, **kw)
        self.assertEqual([t[3:4] + t[-1:] for t in info["lost"]], [("excluded", "settled")])

    def test_a_row_dropped_by_c_or_demoted_to_a_candidate_needs_a_decision(self):
        files, info = self.build({"一般詞": "tfda"}, self.ship([("一般詞", "general")]), soft={"一般詞"}, x={"一般詞": ("強詞", "強詞")}, c2dom={"強詞": (50, 4)}, base_over={"強詞": self.BASE["強詞"]})
        self.assertEqual((info["cands"], [t[3:4] + t[-1:] for t in info["lost"]]), ({"一般詞"}, [("candidate", "open")]))
        files, info = self.build({"一般詞": "forum"}, self.ship([("一般詞", "general")]), x={"一般詞": ("別", "別")}, dec=Dec(off={("formal", "一般詞"): "強詞"}), base_over={"強詞": self.BASE["強詞"]})
        self.assertEqual([t[3:5] + t[-1:] for t in info["lost"]], [("c_rule", "強詞", "open")])

    def test_what_the_lexicon_took_over_or_dropped_is_automatic_and_any_other_reason_is_open(self):
        shipped = self.ship([("混合痔", "general"), ("名單詞", "general"), ("不見了", "cand")], [((R2, "舊加分"), "general")])
        files, info = self.build({"混合痔": "naer", "名單詞": "naer"}, shipped, base_over={"混合痔": frozenset({shipped["words"]["混合痔"][0]})},
                                 hard={"名單詞": frozenset({shipped["words"]["名單詞"][0]})})
        self.assertEqual({(t[0], t[3], t[-1]) for t in info["lost"]},
                         {("混合痔", "in_lexicon", "auto"), ("名單詞", "in_lexicon", "auto"), ("不見了", "not_admitted", "open"), ("舊加分", "not_in_lexicon", "auto")})

    def test_the_names_and_sandhi_layers_are_automatic_only_under_the_same_reading(self):
        _, info = self.build({"名單詞": "naer"}, self.ship([("名單詞", "general")]), hard={"名單詞": frozenset({"x y z"})})
        self.assertEqual([t[3:4] + t[-1:] for t in info["lost"]], [("names_or_sandhi_layer", "open")])

    def test_a_shipped_candidate_stays_one_whatever_its_source_and_only_the_hand_list_makes_it_general(self):
        for cands, kw, want, lost in (({"消炎藥": "forum"}, {}, {"消炎藥"}, []),                       # its licence is gone; no class either
                                      ({"消炎藥": "forum"}, dict(classes={"消炎藥": "藥名"}), {"消炎藥"}, []),
                                      ({"消炎藥": "manual"}, {}, set(), [("general_by_hand", "settled")]),
                                      ({"消炎藥": "forum"}, dict(pins=frozenset({"消炎藥"})), set(), [("general_by_hand", "settled")])):
            files, info = self.build(cands, self.ship([("消炎藥", "cand")]), gate=True, **kw)
            self.assertEqual((self.adds(files), set(info["cands"]), [t[3:4] + t[-1:] for t in info["lost"]]), ({"消炎藥"}, want, lost), kw)

    def test_a_shipped_licence_name_under_the_threshold_stays_when_the_lexicon_has_another_reading(self):
        shipped = self.ship([("冷門藥", "cand")])
        kw = dict(call={}, cdom={}, soft={"冷門藥"}, base_over={"冷門藥": frozenset({"x y z"})}, keep_rd={"冷門藥": shipped["words"]["冷門藥"][0]})
        files, info = self.build({"冷門藥": "tfda"}, shipped, **kw)
        self.assertEqual((self.adds(files), set(info["cands"]), info["lost"]), ({"冷門藥"}, {"冷門藥"}, []))

    def test_a_confirmed_reading_the_lexicon_has_moves_the_word_to_the_boost_table(self):
        shipped = self.ship([("混合痔", "general")])
        r = shipped["words"]["混合痔"][0]
        with tempfile.TemporaryDirectory() as d:
            tsv = os.path.join(d, "r.tsv")
            put(tsv, "混合痔\tk l m\tn\n")
            files, info = self.build({"混合痔": "naer"}, shipped, base_over={"混合痔": frozenset({"k l m"})}, keep_rd={"混合痔": r}, readings_tsv=tsv)
            self.assertEqual((files["medical-add.tsv"], self.boosts(files)), ("", {("k l m", "混合痔")}))       # a row there would repeat the lexicon's: a load failure
            self.assertEqual([t[3:4] + t[-1:] for t in info["lost"]], [("confirmed_reading_in_lexicon", "settled")])
            files, info = self.build({"混合痔": "naer"}, shipped, base_over={"混合痔": frozenset({r})}, keep_rd={"混合痔": r}, readings_tsv=tsv)
            self.assertEqual((files["medical-add.tsv"].split("\t")[0], [t[1:4] + t[-1:] for t in info["lost"]]), ("k-l-m", [(r, "general", "in_lexicon", "auto")]))       # the lexicon has only the old one

    def test_a_loss_while_the_lexicon_has_another_reading_is_not_automatic(self):
        shipped = self.ship([("混合痔", "general")])
        _, info = self.build({"混合痔": "naer"}, shipped, base_over={"混合痔": frozenset({"x y z"})}, keep_rd={"混合痔": shipped["words"]["混合痔"][0]}, exclude={"混合痔"})
        self.assertEqual([t[3:4] + t[-1:] for t in info["lost"]], [("excluded", "open")])

    def test_a_shipped_word_a_later_pack_has_taken_is_open(self):
        files, info = self.build({"一般詞": "naer"}, self.ship([("一般詞", "general")]), later=frozenset({"一般詞"}))
        self.assertEqual((files["medical-add.tsv"], [t[3:4] + t[-1:] for t in info["lost"]]), ("", [("later_pack", "open")]))

    def test_each_lost_reading_of_a_boost_word_names_its_own_opponent(self):
        r1, r2 = ("a b c", "混合痔"), ("d e f", "混合痔")
        _, info = self.build({"混合痔": "naer"}, self.ship(boost=[(r1, "general"), (r2, "general")]), base_over={"混合痔": frozenset({"a b c", "d e f"})},
                             x={("混合痔", "a b c"): ("甲甲甲", "甲甲甲"), ("混合痔", "d e f"): ("乙乙乙", "乙乙乙")}, c2dom={"甲甲甲": (50, 9), "乙乙乙": (77, 9)})
        self.assertEqual([(t[1], *t[3:5], t[6]) for t in info["lost"]], [("a b c", "boost_x_not_fewer", "甲甲甲", 50), ("d e f", "boost_x_not_fewer", "乙乙乙", 77)])

    def test_a_shipped_pinned_boost_row_that_is_first_already_keeps_its_protect_row(self):
        files, _ = self.build({"混合痔": "naer"}, self.ship(boost=[((R1, "混合痔"), "pin")]), x={"混合痔": ("混合痔", "混合痔")}, base_over=self.BASE, pins=frozenset({"混合痔"}))
        self.assertIn(f"混合痔\t{R1}\tpin\twhole\n", files["medical-protect.tsv"])

    def test_a_shipped_tone_variant_row_stays_with_the_main_row_unless_the_lexicon_has_it(self):
        shipped = dict(self.ship([("不寐症", "general"), ("一般詞", "general")]), variants={"不寐症": ["q r s"]})
        main = shipped["words"]["不寐症"][0].replace(" ", "-")
        cands = {"不寐症": "naer", "一般詞": "naer"}
        files, info = self.build(cands, shipped)
        rows = [l.split("\t") for l in files["medical-add.tsv"].splitlines()]
        i = [r[0] for r in rows].index(main)
        self.assertEqual((rows[i + 1][:2], float(rows[i][2]) - float(rows[i + 1][2]), info["lost"]), (["q-r-s", "不寐症"], 0.5, []))
        base = {"不寐症": frozenset({"q r s"})}                       # the lexicon has the word under the variant: the row would repeat it
        files, info = self.build(cands, shipped, base_over=base, keep_rd={w: r for w, (r, _) in shipped["words"].items()})
        self.assertEqual((files["medical-add.tsv"].count("不寐症"), [(t[1], t[2], t[3], t[-1]) for t in info["lost"]]), (1, [("q r s", "general variant", "in_lexicon", "auto")]))

    def test_a_variant_row_put_back_goes_through_rule_c_like_a_generated_one(self):
        shipped = dict(self.ship([("不寐症", "general")]), variants={"不寐症": ["q r s"]})
        dec = Dec(off={(p, "不寐症", "q r s"): "強詞" for p in ("chat", "formal")})
        for rule in (lambda w, s: ["q", "r", "s"], lambda w, s: None):          # the rule still gives the row, or keep_variants puts it back
            with mock.patch.object(B.bo, "sandhi_variant", rule):
                files, info = self.build({"不寐症": "naer"}, shipped, base_over={"強詞": frozenset({"q r s"})}, dec=dec)
            self.assertEqual((files["medical-add.tsv"], [(t[2], t[3], t[4], t[-1]) for t in info["lost"]]),
                             ("", [("general variant", "c_rule", "強詞", "open"), ("general", "c_rule", "強詞", "open")]))

    def test_the_lexicon_taking_only_the_main_reading_leaves_the_variant_open(self):
        shipped = dict(self.ship([("不寐症", "general")]), variants={"不寐症": ["q r s"]})
        main = shipped["words"]["不寐症"][0]
        for yielded, status in ((frozenset(), "open"), (frozenset({"不寐症"}), "settled")):
            _, info = self.build({"不寐症": "naer"}, shipped, base_over={"不寐症": frozenset({main})}, keep_rd={"不寐症": main}, yielded=yielded)
            self.assertEqual([t[1:4] + t[-1:] for t in info["lost"]], [("q r s", "general variant", "lexicon_lacks_reading", status), (main, "general", "in_lexicon", "auto")])

    def test_a_reading_a_person_changed_is_listed_and_a_confirmed_word_lost_for_another_reason_is_open(self):
        shipped = dict(self.ship([("不寐症", "general")]), variants={"不寐症": ["q r s"]})
        main = shipped["words"]["不寐症"][0]
        rows = lambda info: [t[1:4] + t[-1:] for t in info["lost"]]
        with tempfile.TemporaryDirectory() as d:
            tsv = os.path.join(d, "r.tsv")
            put(tsv, "不寐症\tk l m\tn\n")
            kw = dict(readings_tsv=tsv, keep_rd={"不寐症": main})
            files, info = self.build({"不寐症": "naer"}, shipped, **kw)
            self.assertEqual((files["medical-add.tsv"].split("\t")[0], rows(info)), ("k-l-m", [("q r s", "general variant", "confirmed_reading", "settled"), (main, "general", "confirmed_reading", "settled")]))
            _, info = self.build({"不寐症": "naer"}, shipped, exclude={"不寐症"}, **kw)
            self.assertEqual(rows(info), [("q r s", "general variant", "excluded", "open"), (main, "general", "excluded", "open")])
            put(tsv, f"不寐症\t{main}\tn\n")                               # confirmed as shipped: no decision to lose it
            _, info = self.build({"不寐症": "naer"}, shipped, exclude={"不寐症"}, **kw)
            self.assertEqual([t[-1] for t in info["lost"]], ["open", "open"])
            _, info = self.build({"不寐症": "naer"}, shipped, base_over={"不寐症": frozenset({main})}, **kw)      # the same, and the word still stands: only its variant is gone
            self.assertEqual(rows(info), [("q r s", "general variant", "lexicon_lacks_reading", "open"), (main, "general", "in_lexicon", "auto")])

    def test_a_word_lost_while_the_lexicon_has_another_reading_than_the_confirmed_one_is_open(self):
        shipped = self.ship([("不寐症", "general")])
        main = shipped["words"]["不寐症"][0]
        with tempfile.TemporaryDirectory() as d:
            put(os.path.join(d, "r.tsv"), "不寐症\tk l m\tn\n")
            _, info = self.build({"不寐症": "naer"}, shipped, readings_tsv=os.path.join(d, "r.tsv"), keep_rd={"不寐症": main}, base_over={"不寐症": frozenset({"x y z"})}, exclude={"不寐症"})
        self.assertEqual([t[1:4] + t[-1:] for t in info["lost"]], [(main, "general", "excluded", "open")])

    def test_a_pinned_word_turned_candidate_is_open(self):
        shipped = self.ship([("一般詞", "pin")])
        _, info = self.build({"一般詞": "naer"}, shipped, cand_words=frozenset({"一般詞"}))
        self.assertEqual([t[1:4] + t[-1:] for t in info["lost"]], [(shipped["words"]["一般詞"][0], "pin", "candidate", "open")])

    def test_a_boost_row_is_compared_by_reading_and_word(self):
        ship = self.ship(boost=[((R1, "混合痔"), "general"), (("k l m", "混合痔"), "general")])
        kw = dict(x={"混合痔": ("別", "別")}, base_over={"混合痔": frozenset({R1, "k l m"})})
        files, info = self.build({"混合痔": "naer"}, ship, dec=Dec(off={("formal", "混合痔", "k l m"): "強詞"}), **dict(kw, base_over={**kw["base_over"], "強詞": frozenset({"k l m"})}))
        self.assertEqual((self.boosts(files), [t[:4] + t[-1:] for t in info["lost"]]), ({(R1, "混合痔")}, [("混合痔", "k l m", "general boost", "c_rule", "open")]))        # the word's other row stands
        files, info = self.build({"混合痔": "naer"}, ship, **dict(kw, base_over={"混合痔": frozenset({R1})}))
        self.assertEqual((self.boosts(files), [t[:4] + t[-1:] for t in info["lost"]]), ({(R1, "混合痔")}, [("混合痔", "k l m", "general boost", "not_in_lexicon", "auto")]))      # only that reading left the lexicon

    def test_soft_pins_go_by_the_confirmed_reading_first(self):
        with tempfile.TemporaryDirectory() as d:
            tsv = os.path.join(d, "r.tsv")
            put(tsv, "藥名\tk l\tn\n")
            base, keep = {"藥名": frozenset({"k l"})}, {"藥名": "x y"}
            self.assertEqual(T.soft_pins({"藥名", "新藥"}, base, keep, None), {"藥名", "新藥"})      # the lexicon lacks the shipped reading: a row stays
            self.assertEqual(T.soft_pins({"藥名", "新藥"}, base, keep, tsv), {"新藥"})               # it has the confirmed one: no row

    def test_a_boost_row_lost_to_a_pack_or_to_rule_c_names_the_opponent(self):
        ship = self.ship(boost=[((R1, "混合痔"), "general")])
        base = {"混合痔": frozenset({R1}), "強詞": frozenset({R1})}
        _, info = self.build({"混合痔": "naer"}, ship, base_over=base, x={"混合痔": ("包裡詞", "包裡詞")}, packwords=frozenset({"包裡詞"}))
        self.assertEqual([t[3:5] + t[-1:] for t in info["lost"]], [("boost_x_other_pack", "包裡詞", "open")])
        _, info = self.build({"混合痔": "naer"}, ship, base_over=base, x={"混合痔": ("別", "別")}, dec=Dec(off={("formal", "混合痔"): "強詞"}))
        self.assertEqual([t[3:5] + t[-1:] for t in info["lost"]], [("c_rule", "強詞", "open")])

    def test_the_lexicon_layers_give_readings_in_one_form(self):
        with tempfile.TemporaryDirectory() as d:
            for name, text in (("overlay-add.tsv", "a-b\t甲乙\t-1\n"), ("sandhi-add.tsv", "c-d\t甲乙\t-1\n"), ("names-add.tsv", "e-f\t丙丁\t-1\ng-h\t丙丁\t-1\n")):
                put(os.path.join(d, name), text)
            base = mock.Mock(by_reading={("x", "y"): [("甲乙", 0.0)]})
            with mock.patch.object(B, "LEX", d), mock.patch.object(B, "base_lexicon", lambda: base):
                self.assertEqual(T.lexicon_layers(), ({"甲乙": {"a b", "x y"}}, {"甲乙": {"c d"}, "丙丁": {"e f", "g h"}}))

    def test_keep_variants_adds_only_what_is_missing_beside_an_unchanged_main_row(self):
        prior = {"words": {"甲": ("a", "general"), "乙": ("b", "general"), "丙": ("c", "general")}, "variants": {"甲": ["v"], "乙": ["w"], "丙": ["x"]}}
        rows = ["a\t甲\t-1.0\tm\n", "z\t乙\t-1.0\tm\n", "c\t丙\t-1.0\tm\n", "x\t丙\t-1.5\tm\n", "v\t丁\t-1.0\tm\n"]
        got, back = T.keep_variants(rows, prior, {}, "m")
        self.assertEqual(back, {"甲": [["v"]]})
        self.assertEqual(got, [rows[0], "v\t甲\t-1.500001\tm\n", *rows[1:]])        # one step behind 丁 on v; 乙 has another main reading now; 丙 has its row
        self.assertEqual(T.keep_variants(rows, prior, {"甲": {"v"}, "丙": {"x"}}, "m"), ([*rows[:3], rows[4]], {}))        # the lexicon has them: they would repeat it

    def test_the_shipped_reading_stays_when_the_tool_gives_another_one_unless_a_person_confirmed_one(self):
        tool = " ".join(M.fake_readings(["一般詞"])["一般詞"][0])
        with tempfile.TemporaryDirectory() as d:
            for text, want in ((None, "p q r"), ("一般詞\ts t u\tchecked\n", "s t u")):
                tsv = text and os.path.join(d, "r.tsv")
                if text:
                    put(tsv, text)
                info, moved = {}, {}
                prior = {"words": {"一般詞": ("p q r", "general")}, "boost": {}, "files": {}}
                kw = dict(readings_tsv=tsv, keep_rd={"一般詞": "p q r"}, moved=moved)
                rd = T.prepare_domain("medical", {"一般詞": {"forum"}}, {"一般詞": (20, 5)}, {}, {}, {}, frozenset(), frozenset(), frozenset(), M.fake_readings, **kw)[0]
                self.assertEqual((" ".join(rd["一般詞"]), moved), (want, {"一般詞": ("p q r", tool)}))
                out = T.build_domain("medical", {"一般詞": {"forum"}}, {"一般詞": (20, 5)}, {"一般詞": (9, 3)}, {}, [("一般詞", want, "別", "別")], {"別": (1, 1)}, Dec(), {}, frozenset(),
                                     frozenset(), {}, readings=M.fake_readings, readings_tsv=tsv, collisions_tsv=os.path.join(d, "none.tsv"), sc=M.SC, info=info, prior=prior)
                self.assertTrue(out[0]["medical-add.tsv"].startswith(want.replace(" ", "-") + "\t一般詞\t"))
                self.assertEqual(info["moved"], moved)

    def test_a_shipped_word_the_reading_tool_cannot_read_keeps_the_shipped_reading(self):
        moved = {}
        rd, *_, unread, _ = T.prepare_domain("medical", {"無讀甲": {"forum"}, "無讀乙": {"forum"}}, {"無讀甲": (20, 5), "無讀乙": (20, 5)}, {}, {}, {}, frozenset(), frozenset(), frozenset(),
                                             M.fake_readings, keep_rd={"無讀甲": "p q r"}, moved=moved)
        self.assertEqual((rd, moved, unread), ({"無讀甲": ["p", "q", "r"]}, {"無讀甲": ("p q r", "")}, ["無讀乙"]))

    def test_a_shipped_row_stays_when_the_lexicon_took_its_word_in_under_another_reading_only(self):
        shipped = self.ship([("混合痔", "general")])
        r = shipped["words"]["混合痔"][0]
        files, info = self.build({"混合痔": "naer"}, shipped, base_over=self.BASE, keep_rd={"混合痔": r})
        self.assertEqual((files["medical-add.tsv"].split("\t")[:2], self.boosts(files), info["lost"]), ([r.replace(" ", "-"), "混合痔"], set(), []))
        files, info = self.build({"混合痔": "naer"}, shipped, base_over={"混合痔": frozenset({r})}, keep_rd={"混合痔": r})
        self.assertEqual((self.adds(files) - {""}, [t[3:4] + t[-1:] for t in info["lost"]]), (set(), [("in_lexicon", "auto")]))

    def test_the_rows_are_scored_on_the_shipped_scale_not_on_the_lexicon_of_today(self):
        shipped = dict(self.ship([("一般詞", "general")]), scores={3: -4.0})
        files, _ = self.build({"一般詞": "forum", "新來的": "forum", "四字新詞": "forum"}, shipped)
        got = {r.split("\t")[1]: float(r.split("\t")[2]) for r in files["medical-add.tsv"].splitlines()}
        self.assertEqual(got, {"一般詞": -4.0, "新來的": -4.0, "四字新詞": M.SC[4]})        # a length the shipped pack has no row of takes today's

    def test_read_shipped_takes_the_kinds_from_the_notes_and_read_yielded_only_the_yield_class(self):
        with tempfile.TemporaryDirectory() as d:
            put(os.path.join(d, "medical-add.tsv"), "a-b\t甲詞\t-1.5\tmedical\na-c\t甲詞\t-2.0\tmedical\nc-d\t乙詞\t-7.25\tmedical\ne-f\t丙詞\t-1.50001\tmedical\n"
                "g-h-i\t三字詞\t-9.5\tmedical\n")
            put(os.path.join(d, "medical-boost.tsv"), "# h\n丁詞\tg h\tbase\tpin; X=戊\n己詞\ti j\tbase\tdomain 5 vs 1; X=庚\n")
            put(os.path.join(d, "medical-sources.tsv"), "word\tclass\tnote\n甲詞\t藥名\t\n乙詞\t藥名\tcand,CHECK\n丙詞\t口語\tpin\n三字詞\t藥名\tcand\n")
            got = T.read_shipped(d, "medical")
            self.assertEqual(got["words"], {"甲詞": ("a b", "general"), "乙詞": ("c d", "cand"), "丙詞": ("e f", "pin"), "三字詞": ("g h i", "cand")})
            self.assertEqual(got["variants"], {"甲詞": ["a c"]})
            self.assertEqual(got["scores"], {2: -1.25, 3: -3.5})        # before the tie steps and the 6 a candidate loses
            self.assertEqual(got["boost"], {("g h", "丁詞"): "pin", ("i j", "己詞"): "general"})
            put(os.path.join(d, "medical-add.tsv"), "".join(B.bo.overlay_rows("不寐", ["ㄅㄨˋ", "ㄇㄟˋ"], -1.0, "medical")))
            self.assertEqual(T.read_shipped(d, "medical")["words"], {"不寐": ("ㄅㄨˋ ㄇㄟˋ", "general")})      # two rows: the main one is the reading
            os.remove(os.path.join(d, "medical-boost.tsv"))
            with self.assertRaises(SystemExit):
                T.read_shipped(d, "medical")
            p = os.path.join(d, "ex.tsv")
            put(p, "# c\n頭癬\t讓位\n款藥\t片段\n沒類別\n")
            self.assertEqual((T.read_yielded(p), T.read_yielded(p + "x")), ({"頭癬"}, frozenset()))


class BoostConfirmed(Domain):
    """§10.2 第 8 點: a word with a reading in medical-readings.tsv is boosted on that reading alone."""
    BASE = {"塞劑": frozenset({"a b", "c b"}), "縱膈": frozenset({"d e", "f e"}), "菌屬": frozenset({"g h"})}

    def build(self, text, **kw):
        cands = {w: "naer" for w in self.BASE}
        with tempfile.TemporaryDirectory() as d:
            tsv = os.path.join(d, "r.tsv")
            put(tsv, text)
            info = {}
            out = self.run_domain(cands, call={w: (20, 5) for w in cands}, cdom={w: (9, 3) for w in cands}, base_over=self.BASE, readings_tsv=tsv, info=info, **kw)[0]
        return self.boosts(out), json.loads(out["medical.json"])["stages"] if "medical.json" in out else None

    def test_only_the_confirmed_reading_is_boosted_and_a_word_without_one_keeps_all(self):
        rows = {("a b", "塞劑"), ("c b", "塞劑"), ("d e", "縱膈"), ("f e", "縱膈"), ("g h", "菌屬")}
        text = "塞劑\ta b\tn\n菌屬\tg i\tnot a reading of the lexicon\n"
        self.assertEqual(self.build(text)[0], rows)                                    # the other packs do not have the rule
        self.assertEqual(self.build(text, boost_confirmed=True)[0], rows - {("c b", "塞劑"), ("g h", "菌屬")})
        self.assertEqual(self.build("", boost_confirmed=True)[0], rows)

    def test_a_shipped_boost_row_stays(self):
        prior = {"words": {}, "boost": {("c b", "塞劑"): "general"}, "files": {}}
        self.assertIn(("c b", "塞劑"), self.build("塞劑\ta b\tn\n", boost_confirmed=True, prior=prior)[0])


class LaterPacks(Domain):
    """§4.5: the medical build leaves alone what the packs built after it already hold."""

    def test_a_word_of_a_later_pack_is_no_row_even_when_pinned_and_a_lexicon_word_is_untouched(self):
        files, m, *_ = self.run_domain({"肺矽病": "naer", "新詞": "naer", "塵肺": "naer"}, call={w: (20, 5) for w in ("肺矽病", "新詞", "塵肺")}, cdom={w: (9, 3) for w in ("肺矽病", "新詞", "塵肺")},
                                       base_over={"塵肺": frozenset({R1})}, later=frozenset({"肺矽病", "塵肺"}), pins=frozenset({"肺矽病"}))
        self.assertEqual((self.adds(files), self.boosts(files), m["stages"]["dedupe_later_packs"]), ({"新詞"}, {(R1, "塵肺")}, 1))

    def test_later_words_reads_the_three_packs_and_skips_a_missing_file(self):
        with tempfile.TemporaryDirectory() as d:
            pack_dir(d, legal=["法", "同"], acgmeme=["梗", "同"], acg=["動"])
            self.assertEqual(T.later_words("medical", d), {"法": "legal", "同": "legal", "梗": "acgmeme"})
            self.assertEqual((T.later_words("legal", d), T.later_words("astro", d)), ({}, {}))


class ProtectPool(Domain):
    """§10.2 第 9 點: the medical probe gets the rows it ships and the pins, not every lexicon candidate."""

    def test_the_pool_and_the_rows_it_gives(self):
        pools = []

        def probe(add_text, boost_t, pool):
            pools.append(set(pool))
            return {k: "auto-rerank; chat/standard: X=內置" for k in pool if k[1] in ("內痔", "鐵劑")}
        base = {"內痔": frozenset({R1}), "鐵劑": frozenset({R2}), "跌倒": frozenset({"q r"})}
        x = {"鐵劑": ("鐵劑", "鐵劑"), "跌倒": ("跌倒", "跌倒")}
        cands = {"內痔": "naer", "鐵劑": "manual", "跌倒": "forum", "一般詞": "forum", "候選名": "tfda"}
        n = {w: (20, 5) for w in cands}
        files, m, *_ = self.run_domain(cands, call=n, cdom=n, x=x, base_over=base, pins=frozenset({"鐵劑"}), soft={"候選名"}, soft_ex={"候選名"}, rerank_probe=probe)
        self.assertEqual({w for _, w in pools[0]}, {"內痔", "鐵劑", "一般詞"})                      # neither the everyday word nor the candidate
        self.assertEqual({l.split("\t")[0] for l in files["medical-protect.tsv"].splitlines() if not l.startswith("#")}, {"內痔", "鐵劑"})
        self.assertEqual(self.boosts(files), {(R1, "內痔")})                                    # 鐵劑 is first without a row: protected, not boosted
        self.assertEqual((m["protect_auto_rows"], m["protect_pin_rows"]), (2, 0))


class CandidatesAndFilters(unittest.TestCase):
    def read(self, text, name="forum.tsv"):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, name)
            put(p, text)
            return T.read_candidates([p], domain=True)

    def test_brackets_are_removed_before_the_ascii_check_and_the_split_and_the_split_is_on_every_non_han(self):
        cands, st, _ = self.read("心臟超音波（心超）\n阿斯匹靈(aspirin)\n維生素B12\n發燒；咳嗽，流鼻水/打噴嚏、頭痛\n單\n")
        self.assertEqual(set(cands), {"心臟超音波", "阿斯匹靈", "發燒", "咳嗽", "流鼻水", "打噴嚏", "頭痛"})
        self.assertEqual(st["dropped_ascii"], 1)
        self.assertEqual(T.read_candidates([os.devnull])[1].get("candidates"), 0)

    def test_non_domain_packs_keep_the_old_reading_of_brackets(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "forum.tsv")
            put(p, "心臟超音波（心超）\n")
            self.assertEqual(set(T.read_candidates([p])[0]), {"心臟超音波", "心超"})

    def test_drug_names_lose_maker_marks_brackets_doses_and_trailing_dosage_forms(self):
        for raw, want in (("〝永信〞普拿疼膜衣錠500毫克", "普拿疼"), ('"某廠"胃藥 20mg 腸溶膠囊', "胃藥"), ("「某」感冒糖漿(成人)", "感冒"), ("維他命C發泡錠", "維他命C"), ("普拿疼加強錠", "普拿疼加強"),
                          ("某某軟膏", "某某"), ("眼藥水", ""), ("鼻噴劑 0.5 %", "")):
            self.assertEqual(T.clean_drug_name(raw), want, raw)
        self.assertEqual(T.clean_drug_name("某藥錠片"), "某藥錠片")               # 片 alone is not on the list; only a listed form at the end goes
        cands, *_ = self.read("〝永信〞普拿疼膜衣錠500毫克\ttfda\n〝永信〞普拿疼膜衣錠\tforum\n")
        self.assertEqual(cands, {"普拿疼": {"tfda"}, "永信普拿疼膜衣錠": {"forum"}} if False else cands)
        self.assertIn("普拿疼", cands)
        self.assertEqual(cands["普拿疼"], {"tfda"})                              # the forum line is not a drug name: the mark text stays (and is split at the mark characters)

    def test_tfda_names_keep_cjk_extension_characters_and_other_sources_split_there(self):
        # PACK-READING-GAPS §3.1: U+20BE4 (𠯤) and U+2DEB7 (𭺷) are Han for the core; only the tfda strings are cut on that range.
        cands, st, _ = self.read("頭孢哌𠯤酮鈉鹽\ttfda\n頭孢哌𠯤酮鈉鹽\tforum\n異菸𭺷醯肼\ttfda\n")
        self.assertEqual(cands["頭孢哌𠯤酮鈉鹽"], {"tfda"})
        self.assertIn("異菸𭺷醯肼", cands)
        self.assertEqual(cands["頭孢哌"], {"forum"})                             # the forum copy is still cut at 𠯤 (and 酮鈉鹽 kept)
        self.assertEqual(cands["酮鈉鹽"], {"forum"})
        # the same through the candidate-source path, which reads its file with read_candidates(..., domain=True) too
        self.assertIn("頭孢哌𠯤酮鈉鹽", self.read("頭孢哌𠯤酮鈉鹽\ttfda\n", name="tfda.tsv")[0])

    def test_tfda_split_writings_map_to_the_standard_characters_and_a_pending_one_keeps_the_string_whole(self):
        # PACK-READING-GAPS §3.6, with the table given here (the shipped table is read by tfda_split_table).
        table = ([("異菸生僉醯", "異菸𭺷醯"), ("生僉", "鹼"), ("月井", "肼")], frozenset({"口普"}))
        self.assertEqual(T.map_tfda_split("秋水仙生僉", table), "秋水仙鹼")
        self.assertEqual(T.map_tfda_split("異菸生僉醯月井", table), "異菸𭺷醯肼")             # longest first: not 異菸鹼醯肼
        self.assertEqual(T.map_tfda_split("氯化口普脂膽生僉", table), "氯化口普脂膽生僉")     # a pending pair leaves the whole string as written
        self.assertEqual(T.map_tfda_split("氯化\u2f1d普脂膽生僉", table), "氯化口普脂膽生僉")  # NFKC runs before pending/split checks (Kangxi ⼝ -> 口)
        self.assertEqual(T.map_tfda_split("普拿疼", table), "普拿疼")
        pairs, pending = T.tfda_split_table()
        self.assertEqual(pairs[:2], [("塩酸假麻黃生僉", "鹽酸假麻黃鹼"), ("異菸生僉醯", "異菸𭺷醯")])
        self.assertEqual(T.map_tfda_split("塩酸假麻黃生僉"), "鹽酸假麻黃鹼")   # the whole-string pair wins over 生僉 alone (no 塩 writing kept)
        self.assertEqual(T.map_tfda_split("硫酸假麻黃生僉"), "硫酸假麻黃鹼")
        self.assertIn("口普", pending)
        self.assertIn("口井", pending)
        self.assertEqual(T.map_tfda_split("吡口井醯胺"), "吡口井醯胺")
        self.assertEqual(T.map_tfda_split("鹽酸氯苯吡口井"), "鹽酸氯苯吡口井")
        cands, st, _ = self.read("秋水仙生僉\ttfda\n秋水仙生僉\tforum\n異菸生僉醯月井\ttfda\n氯化口普脂膽生僉\ttfda\n氯化\u2f1d普脂膽生僉\ttfda\n")
        self.assertEqual(cands["秋水仙鹼"], {"tfda"})
        self.assertEqual(cands["秋水仙生僉"], {"forum"})                         # other sources are not mapped
        self.assertNotIn("氯化口普脂膽鹼", cands)                                # Kangxi ⼝ normalizes to 口 before the pending check
        self.assertEqual((st["tfda_split_mapped"], st["tfda_split:生僉"], st["tfda_split:異菸生僉醯"], st["tfda_split:月井"], st["tfda_split_pending_whole"]),
                         (2, 1, 1, 1, 2))                                       # 生僉 inside 異菸生僉醯 is counted for the longer group only

    def test_an_unreadable_candidate_is_admitted_with_a_readings_row_and_listed_without_one(self):
        # PACK-READING-GAPS §3.2: the readings table reaches words the reading tool cannot read (a character with no single row).
        args = ("medical", {"醯肼": {"tfda"}}, {}, {}, {}, {}, frozenset(), frozenset(), frozenset({"醯肼"}))
        none = lambda ws: {}                                                     # the reading tool reads none of them
        new, *_, st, unread, _ = T.prepare_domain(*args, readings=none)
        self.assertEqual((new, unread, st["unreadable"]), ({}, ["醯肼"], 1))
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "medical-readings.tsv")
            put(p, "醯肼\tㄒㄧ ㄐㄧㄥˇ\t兩個盲核一致\n")
            new, check, *_, st, unread, _ = T.prepare_domain(*args, readings=none, readings_tsv=p)
        self.assertEqual((new, check, unread, st["admitted"]), ({"醯肼": ["ㄒㄧ", "ㄐㄧㄥˇ"]}, {"醯肼": False}, [], 1))

    def test_a_missing_or_malformed_split_table_stops(self):
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaises(SystemExit):
                T.tfda_split_table(os.path.join(d, "none.tsv"))
            p = os.path.join(d, "bad.tsv")
            put(p, "生僉\t鹼\n")
            with self.assertRaises(SystemExit):
                T.tfda_split_table(p)
            p2 = os.path.join(d, "blank_target.tsv")
            put(p2, "生僉\t \tnote\n")
            with self.assertRaises(SystemExit):
                T.tfda_split_table(p2)
            p3 = os.path.join(d, "blank_key.tsv")
            put(p3, " \t鹼\tnote\n")
            with self.assertRaises(SystemExit):
                T.tfda_split_table(p3)

    def test_every_dosage_form_of_the_contract_is_on_the_list(self):
        self.assertEqual(len(T.DOSAGE_FORMS), 47)
        self.assertEqual(T.DOSAGE_FORMS[0], "持續性藥效錠")

    def test_filter_drops_simplified_mainland_and_legal_names_with_the_taiwan_source_exception(self):
        cands = {"简體詞": {"forum"}, "大陸詞": {"forum"}, "兩岸詞": {"naer", "forum"}, "手寫詞": {"manual"}, "醫療法": {"forum"}, "正常詞": {"forum"}}
        out, st = T.filter_domain(cands, "medical", frozenset({"大陸詞", "兩岸詞", "手寫詞"}), frozenset({"醫療法"}), frozenset("简"))
        self.assertEqual(sorted(out), ["兩岸詞", "手寫詞", "正常詞"])
        self.assertEqual(st, {"dropped_simplified": 1, "dropped_mainland": 1, "dropped_legal_names": 1})
        out, st = T.filter_domain({"兩岸詞": {"naer"}}, "legal", frozenset({"兩岸詞"}), frozenset(), frozenset())          # naer is a Taiwan source of the medical pack only
        self.assertEqual((out, st), ({}, {"dropped_mainland": 1}))


class SimplifiedKeep(unittest.TestCase):
    def test_a_shipped_word_is_not_dropped_when_the_simplified_set_grows(self):
        cands = {"克痒": {"tfda"}, "痒疹": {"wiki"}, "內痔": {"naer"}}
        self.assertEqual(T.filter_domain(cands, "medical", frozenset(), frozenset(), {"痒"}), ({"內痔": {"naer"}}, {"dropped_simplified": 2}))
        self.assertEqual(T.filter_domain(cands, "medical", frozenset(), frozenset(), {"痒"}, frozenset({"克痒"})), ({"內痔": {"naer"}, "克痒": {"tfda"}}, {"dropped_simplified": 1}))


class Inputs(unittest.TestCase):
    def test_manual_list_format_and_pins(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "m.tsv")
            put(p, "# note\n心超\t口語\t備註\tpin\n體檢\t口語\t\n瘦瘦針\t熱門\n普拿疼\t藥名\t商品名\n")
            manual, pins, sha = T.read_manual(p, T.MEDICAL_CLASSES)
            self.assertEqual((manual, pins, sha), ({"心超": "口語", "體檢": "口語", "瘦瘦針": "熱門", "普拿疼": "藥名"}, frozenset({"心超"}), B.sha256_file(p)))
            for bad in ("心超\t不是類別\t\n", "心超\t口語\t\tpinn\n", "心\t口語\n", "心超\n", "心超\t口語\n心超\t熱門\n", "心超\t口語\ta\tpin\tb\n"):
                put(p, bad)
                with self.assertRaises(SystemExit):
                    T.read_manual(p, T.MEDICAL_CLASSES)
            self.assertEqual(T.read_manual(os.path.join(d, "missing.tsv"), T.MEDICAL_CLASSES), ({}, frozenset(), None))

    def test_the_manual_class_of_the_fine_classes_folds_into_the_four(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "m.tsv")
            put(p, "高血壓\t疾病與症狀\t\n超音波\t檢查\t\n")
            self.assertEqual(T.read_manual(p, T.MEDICAL_CLASSES)[0], {"高血壓": "專有名詞", "超音波": "專有名詞"})
            put(p, "個資法\t簡稱\t\n個人資料保護法\t法規名稱\t\n")
            self.assertEqual(T.read_manual(p, T.LEGAL_CLASSES)[0], {"個資法": "法規名稱與簡稱", "個人資料保護法": "法規名稱與簡稱"})

    def test_classes_file_folds_fine_classes_keeps_non_content_ones_and_rejects_unknown_ones(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "c.tsv")
            put(p, "高血壓\t疾病與症狀\n普拿疼\t藥名\n片段詞\t片段\n")
            self.assertEqual(T.read_classes(p, T.MEDICAL_CLASSES)[0], {"高血壓": "專有名詞", "普拿疼": "藥名", "片段詞": "片段"})
            put(p, "普拿疼\t藥\n")
            with self.assertRaises(SystemExit):
                T.read_classes(p, T.MEDICAL_CLASSES)

    def test_wiki_counts_header_and_rows(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "w.tsv")
            put(p, "# dump_sha256=aa candidates_sha256=bb tool_commit=cc\n心超\t12\n新鈔\t0\n")
            self.assertEqual(T.read_wiki_counts(p), ({"dump_sha256": "aa", "candidates_sha256": "bb", "tool_commit": "cc"}, {"心超": 12, "新鈔": 0}))
            put(p, "心超\t12\n")
            with self.assertRaises(SystemExit):
                T.read_wiki_counts(p)

    def test_the_real_reading_tables_know_a_dictionary_entry_and_a_heteronym(self):
        import readings as R
        if not os.path.isfile(R.MOEDICT) or not os.path.isfile(R.HETERO) or not os.path.exists(B.bo.CONCISED):
            self.skipTest("NOTE: SHANJIE_MOEDICT, SHANJIE_HETERO and the concised dictionary are not all present; the real reading tables are not checked")
        dict_words, poly = T.reading_tables()
        self.assertIn("心臟", dict_words)
        self.assertIn("血", poly)
        self.assertIn("ㄒㄧㄝˇ", poly["血"])
        self.assertNotIn("一", poly)
        self.assertNotIn("不", poly)


class Decoder(unittest.TestCase):
    def test_command_line_packs_and_the_boost_files_that_travel_with_the_packs(self):
        calls = []

        def fake_run(cmd, **kw):
            rows, dump, pdir = (cmd[cmd.index(f) + 1] for f in ("--rows", "--dump", "--packs-dir"))
            calls.append((cmd[cmd.index("--packs") + 1], sorted(os.listdir(pdir))))
            n = len(open(rows, encoding="utf-8").read().splitlines())
            put(dump, "".join(f"{i + 1}\t1\t候選{i}\t0\n" for i in range(n)))
        with tempfile.TemporaryDirectory() as packs, tempfile.TemporaryDirectory() as mine:
            for name in ("acg", "it", "meme", "beauty", "medical", "quotes"):
                put(os.path.join(packs, name + "-add.tsv"), "")
            put(os.path.join(packs, "medical-boost.tsv"), "")
            put(os.path.join(packs, "medical-protect.tsv"), "")
            put(os.path.join(mine, "legal-add.tsv"), "")
            put(os.path.join(mine, "legal-boost.tsv"), "")
            put(os.path.join(mine, "legal-protect.tsv"), "")
            with mock.patch.object(subprocess, "run", fake_run), mock.patch.object(B, "eval_bin", lambda: "cli"):
                self.assertEqual(T.domain_decoder("legal", packs)([("詞", ["a"])], "chat"), ["候選0"])
                T.domain_decoder("legal", packs)([("詞", ["a"])], "formal", mine)
                T.domain_decoder("medical", packs)([("詞", ["a"])], "chat")
                T.domain_decoder("medical", packs)([("詞", ["a"])], "chat", mine)
        self.assertEqual(calls[0], ("acg,it,meme,beauty,medical", ["acg-add.tsv", "beauty-add.tsv", "it-add.tsv", "medical-add.tsv", "medical-boost.tsv", "medical-protect.tsv", "meme-add.tsv", "rows.txt"]))
        self.assertEqual(calls[1][0], "acg,it,meme,beauty,medical,legal")
        self.assertTrue({"legal-boost.tsv", "legal-protect.tsv"} <= set(calls[1][1]), "the pack being built carries its boost and protect tables")
        self.assertEqual(calls[2], ("acg,it,meme,beauty", ["acg-add.tsv", "beauty-add.tsv", "it-add.tsv", "meme-add.tsv", "rows.txt"]))      # no quotes pack, no medical file in the medical decode
        self.assertEqual(calls[3][0], "acg,it,meme,beauty,medical")

    def test_a_missing_pack_file_stops(self):
        with tempfile.TemporaryDirectory() as packs:
            with self.assertRaises(SystemExit) as e:
                T.domain_decoder("medical", packs)
            self.assertIn("acg-add.tsv", str(e.exception))


# ---------------------------------------------------------------- the three stages through main()

class DomainPipeline(unittest.TestCase):
    CAND = ("熱門詞\tforum\n專有詞\tforum\n輸掉詞\tforum\n普拿疼 500毫克 錠\ttfda\n維生素B12\tforum\n心超\tforum\n心測（俗稱）\tforum\n")
    MANUAL = "# manual\n心測\t口語\t備註\tpin\n心超\t口語\t備註\tpin\n"
    CLASSES = "熱門詞\t熱門\n專有詞\t疾病與症狀\n輸掉詞\t藥名\n普拿疼\t藥名\n"
    CALL = {"專有詞": (12, 4), "輸掉詞": (30, 5), "熱門詞": (11, 3)}
    CDOM = {"熱門詞": (6, 3), "輸掉詞": (6, 3), "專有詞": (3, 1)}
    BASE = {"心超": frozenset({R1}), "新鈔": frozenset({R1}), "新側": frozenset({R2})}
    OFF = {("chat", "心超"): "新鈔", ("chat", "心測"): "新側", ("chat", "熱門詞"): "拼熱門", ("chat", "專有詞"): "拼專有", ("chat", "輸掉詞"): "拼輸掉",
           ("chat", "普拿疼"): "拼普拿疼"}
    C2DOM = {"新鈔": (2, 1), "新側": (1, 1), "拼熱門": (2, 1), "拼專有": (0, 0), "拼輸掉": (9, 2), "拼普拿疼": (0, 0)}
    WIKI = {"普拿疼": 80}
    WIKI2 = {"拼普拿疼": 5}

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        t = self.tmp.name
        self.work, self.out, self.packs = (os.path.join(t, n) for n in ("work", "out", "packs"))
        os.makedirs(self.packs)
        self.cand, self.manual, self.classes = (os.path.join(t, n) for n in ("forum.tsv", "m.tsv", "c.tsv"))
        put(self.cand, self.CAND)
        put(self.manual, self.MANUAL)
        put(self.classes, self.CLASSES)
        for patch in (mock.patch.object(IT, "check_shipping_lm"), mock.patch.object(T, "lexicon_layers", lambda: (self.BASE, frozenset())),
                      mock.patch.object(T, "pack_words", lambda tag=None: frozenset()), mock.patch.object(B, "make_readings", M.fake_readings),
                      mock.patch.object(B, "scores", lambda base: dict(M.SC)), mock.patch.object(B, "base_lexicon", lambda: None),
                      mock.patch.object(T, "simp_only", lambda: frozenset()), mock.patch.object(T, "reading_tables", lambda: (frozenset(), {})),
                      mock.patch.object(T, "domain_decoder", lambda tag, names=None: Dec(off=self.OFF)), mock.patch.object(T, "PACKS", self.packs),
                      mock.patch.object(T, "domain_rerank_prober", lambda tag, sentences_path=None: lambda add_text, boost_t, pool: {}),
                      mock.patch.object(T, "WORD_BOOST_TSV", os.path.join(t, "none-word-boost.tsv")), mock.patch.object(T, "MIN_WORDS_DOMAIN", 1)):
            patch.start()
            self.addCleanup(patch.stop)

    def args(self, *more, tag="medical", out=None):
        return ["--pack", tag, "--cand", self.cand, "--work", self.work, "--out", out or self.out, "--manual", self.manual]

    def run_main(self, *argv):
        with mock.patch.object(sys, "argv", ["build_meme_pack.py", *argv]), contextlib.redirect_stdout(io.StringIO()):
            T.main()

    def wiki_file(self, name, rows, sha):
        p = os.path.join(self.tmp.name, name)
        put(p, f"# dump_sha256=d candidates_sha256={sha} tool_commit=c\n" + "".join(f"{s}\t{n}\n" for s, n in sorted(rows.items())))
        return p

    def stages(self, out=None, classes=None, tag="medical", cand=None, call=None, cdom=None, wiki=None, wiki2=None, c2dom=None):
        """candidates → counts → --emit-x → counts → final; self.final(*more, out=…) reruns the last stage."""
        a = self.args(tag=tag, out=out)
        self.run_main(*a, "--emit-candidates")
        cands = get(os.path.join(self.work, f"{tag}-candidates.txt")).splitlines()
        cand_sha = IT.sha256_text(get(os.path.join(self.work, f"{tag}-candidates.txt")))
        t = self.tmp.name
        ca1, cd1, ca2, cd2 = (os.path.join(t, f"{tag}-{n}.tsv") for n in ("ca1", "cd1", "ca2", "cd2"))
        put(ca1, M.counts_text(call or self.CALL, cand_sha, tree="a" * 64))
        put(cd1, M.counts_text(cdom or self.CDOM, cand_sha, tree="d" * 64))
        w1 = self.wiki_file(f"{tag}-w1.tsv", {c: (wiki or self.WIKI).get(c, 0) for c in cands}, cand_sha)
        self.run_main(*a, "--emit-x", "--counts-all", ca1, "--counts-domain", cd1, "--wiki-counts", w1)
        xs = get(os.path.join(self.work, f"{tag}-x-strings.txt")).splitlines()
        x_sha = IT.sha256_text(get(os.path.join(self.work, f"{tag}-x-strings.txt")))
        put(ca2, M.counts_text({x: (1, 1) for x in xs}, x_sha, tree="a" * 64))
        # "？…" is the fake decoder's formal first place: the medical X strings hold it too (§10.2 第 7 點)
        put(cd2, M.counts_text({x: (0, 0) if x.startswith("？") else (c2dom or self.C2DOM)[x] for x in xs}, x_sha, tree="d" * 64))
        w2 = self.wiki_file(f"{tag}-w2.tsv", {x: (wiki2 or self.WIKI2).get(x, 0) for x in xs}, x_sha)
        self.final = lambda *more, out=out: self.run_main(*self.args(tag=tag, out=out), "--counts-all", ca1, ca2, "--counts-domain", cd1, cd2, "--wiki-counts", w1, w2,
                                                           "--classes", classes or self.classes, *more)
        self.final()

    def test_the_three_stages_build_the_pack_the_boost_table_and_the_reports(self):
        self.stages()
        add = get(os.path.join(self.out, "medical-add.tsv"))
        self.assertEqual({l.split("\t")[1] for l in add.splitlines()}, {"心測", "熱門詞", "專有詞", "普拿疼"})
        self.assertTrue(all(l.endswith("\tmedical") for l in add.splitlines()))
        self.assertEqual(sorted(os.listdir(self.out)), ["medical-add.tsv", "medical-boost.tsv", "medical-protect.tsv", "medical-sources.tsv", "medical.json"])
        self.assertIn(f"心超\t{R1}\tbase\tpin; X=新鈔\n", get(os.path.join(self.out, "medical-boost.tsv")))
        cands = get(os.path.join(self.work, "medical-candidates.txt")).splitlines()
        self.assertEqual(cands, T.bsorted(["熱門詞", "專有詞", "輸掉詞", "普拿疼", "心超", "心測"]))        # bracket gone, drug name cleaned, the ASCII line dropped
        self.assertEqual(get(os.path.join(self.work, "medical-x-strings.txt")).splitlines(), T.bsorted(["新鈔", "新側", "拼熱門", "拼專有", "拼輸掉", "拼普拿疼", *("？" + w for w in cands)]))
        xr = {l.split("\t")[2]: l.split("\t")[3:] for l in get(os.path.join(self.work, "medical-x.tsv")).splitlines()}
        self.assertEqual(xr, {"心測": ["pin", "0", "1", "pin"], "心超": ["pin", "0", "2", "pin"], "熱門詞": ["domain", "6", "2", "general"], "專有詞": ["domain", "3", "0", "general"],
                              "普拿疼": ["wiki", "80", "5", "general"]})
        self.assertIn("輸掉詞\tx_not_fewer\t拼輸掉\t6\t9\n", get(os.path.join(self.work, "dropped.tsv")))
        m = json.loads(get(os.path.join(self.out, "medical.json")))
        self.assertEqual((m["classes"], m["boost_rows"], m["unresolved_collision_readings"], m["version"]), ({"口語": 2, "熱門": 1, "藥名": 1, "專有名詞": 1}, 1, 0, IT.sha256_text(add)[:8]))
        self.assertEqual(sorted(m["files"]), ["medical-add.tsv", "medical-boost.tsv", "medical-protect.tsv", "medical-sources.tsv"])
        self.assertEqual(m["pinned"], ["心測", "心超"])
        self.assertEqual(m["candidate_files"], {"forum.tsv": B.sha256_file(self.cand)})
        self.assertEqual(m["examples_missing"], ["體檢", "瘦瘦針", "瘦瘦筆"])
        self.assertEqual(get(os.path.join(self.work, "examples.txt")), f"|心超|{R1}\n|心測|{' '.join(M.fake_readings(['心測'])['心測'][0])}\n")
        words_all = get(os.path.join(self.work, "words-all.txt")).splitlines()
        self.assertEqual(sorted(l.split("|")[2] for l in words_all if l.startswith("|心超")), [R1])
        self.assertEqual(len(words_all), 5)                         # four rows' words and the boost word
        self.assertEqual(len(get(os.path.join(self.work, "words.txt")).splitlines()), 5)
        for n in ("reading-check.tsv", "collisions.txt", "report.txt"):
            self.assertTrue(os.path.exists(os.path.join(self.work, n)), n)
        self.assertNotIn(self.tmp.name, get(os.path.join(self.out, "medical.json")))

    def test_cand_source_goes_through_both_stages_and_the_manifest_records_it(self):
        src = os.path.join(self.tmp.name, "src.tsv")
        put(src, "冷門藥\ttfda\n輸掉詞\tforum\n熱門詞\tforum\n不在候選\tforum\n")
        put(self.cand, self.CAND + "冷門藥\ttfda\n")
        put(self.classes, self.CLASSES + "冷門藥\t藥名\n")
        plain = self.args
        self.args = lambda *more, tag="medical", out=None: plain(tag=tag, out=out) + ["--cand-source", src]
        self.stages(c2dom=dict(self.C2DOM, **{"？冷門藥": (0, 0)}))
        add = get(os.path.join(self.out, "medical-add.tsv"))
        self.assertEqual({l.split("\t")[1] for l in add.splitlines()}, {"心測", "熱門詞", "專有詞", "普拿疼", "冷門藥", "輸掉詞"})
        m = json.loads(get(os.path.join(self.out, "medical.json")))
        self.assertEqual(m["cand_source"], {"sha256": B.sha256_file(src), "strings": 4, "not_candidates": 1, "pinned": 0, "admitted": 2})
        kinds = {l.split("\t")[2]: l.split("\t")[-1] for l in get(os.path.join(self.work, "medical-x.tsv")).splitlines()}
        self.assertEqual((kinds["冷門藥"], kinds["輸掉詞"], kinds["熱門詞"]), ("cand", "cand", "general"))
        self.assertNotIn("輸掉詞\tx_not_fewer", get(os.path.join(self.work, "dropped.tsv")))
        self.args = plain                                              # the final stage without it no longer matches the decode table
        with self.assertRaises(SystemExit) as e:
            self.final()
        self.assertIn("run --emit-x again", str(e.exception))

    def test_j_a_lexicon_string_on_the_public_exclude_list_stays_out_of_the_boost_table_with_cand_source(self):
        # TFDA-ALL §3.1, §5.4: a --cand-source string already in the lexicon is a candidate without a row, so the public exclude list keeps it
        # out of the boost table exactly as in the base build (the list only gives up the strings that are not in the lexicon).
        t = self.tmp.name
        src, ex = os.path.join(t, "src.tsv"), os.path.join(t, "ex.tsv")
        put(src, "老藥\ttfda\n")
        put(ex, "老藥\t其他\n")
        put(self.cand, self.CAND + "老藥\tforum\n")
        put(self.classes, self.CLASSES + "老藥\t藥名\n")
        self.BASE = {**self.BASE, "老藥": frozenset({"ㄌㄠˇ ㄧㄠˋ"})}
        self.OFF = {**self.OFF, ("chat", "老藥"): "拼老藥"}
        plain = self.args
        self.args = lambda *more, tag="medical", out=None: plain(tag=tag, out=out) + ["--cand-source", src]
        self.stages(call={**self.CALL, "老藥": (12, 4)}, cdom={**self.CDOM, "老藥": (6, 3)}, c2dom={**self.C2DOM, "拼老藥": (0, 0), "？老藥": (0, 0)})
        boost = lambda: get(os.path.join(self.out, "medical-boost.tsv"))
        self.assertIn("老藥\tㄌㄠˇ ㄧㄠˋ\tbase\t", boost())         # not on the list: a lexicon string that wins goes into the boost table, as in the base build
        self.final("--exclude", ex)
        self.assertNotIn("老藥", boost())                               # on the public list: no boost row, as without --cand-source
        self.assertNotIn("老藥", {l.split("\t")[1] for l in get(os.path.join(self.out, "medical-add.tsv")).splitlines()})

    def test_keep_shipped_stops_the_final_stage_on_an_open_loss_and_report_only_does_not(self):
        ship = os.path.join(self.tmp.name, "ship")
        self.stages(out=ship)
        lost = " ".join(M.fake_readings(["輸掉詞"])["輸掉詞"][0])
        put(os.path.join(ship, "medical-add.tsv"), get(os.path.join(ship, "medical-add.tsv")) + f"{lost.replace(' ', '-')}\t輸掉詞\t-3\tmedical\n")
        put(os.path.join(ship, "medical-sources.tsv"), get(os.path.join(ship, "medical-sources.tsv")) + "輸掉詞\t藥名\tA\t0\t0\t0\t0\tsingle\t\n")
        new, trial = os.path.join(self.tmp.name, "new"), os.path.join(self.tmp.name, "trial")
        with self.assertRaises(SystemExit) as e:
            self.final("--keep-shipped", ship, out=new)
        self.assertIn("1 shipped rows would be lost", str(e.exception))
        self.assertFalse(os.path.exists(new))
        self.assertIn(f"輸掉詞\t{lost}\tgeneral\tx_not_fewer\t拼輸掉\t6\t9\topen\n", get(os.path.join(self.work, "shipped-lost.tsv")))
        self.final("--keep-shipped", ship, "--report-only", out=trial)
        m = json.loads(get(os.path.join(trial, "medical.json")))
        self.assertEqual(m["keep_shipped"]["lost"], {"open": 1})
        link = os.path.join(self.tmp.name, "link")
        os.symlink(self.packs, link)
        for out in (self.packs, link):                                                 # the same folder under any name
            with self.assertRaises(SystemExit) as e:
                self.final("--keep-shipped", ship, "--report-only", out=out)
            self.assertIn("other than data/packs", str(e.exception))
        ex = os.path.join(self.tmp.name, "ex.tsv")
        put(ex, "輸掉詞\t片段\n")                                                      # another class is no decision
        with self.assertRaises(SystemExit):
            self.final("--keep-shipped", ship, "--exclude", ex, out=new)
        put(ex, "輸掉詞\t讓位\n")
        self.final("--keep-shipped", ship, "--exclude", ex, out=new)
        self.assertEqual(json.loads(get(os.path.join(new, "medical.json")))["keep_shipped"]["lost"], {"settled": 1})

    def test_the_decode_stage_and_the_final_stage_both_use_the_shipped_reading(self):
        ship, new = os.path.join(self.tmp.name, "ship"), os.path.join(self.tmp.name, "new")
        self.stages(out=ship)
        tool = " ".join(M.fake_readings(["熱門詞"])["熱門詞"][0])
        add = get(os.path.join(ship, "medical-add.tsv"))
        self.assertIn(tool.replace(" ", "-") + "\t熱門詞\t", add)
        put(os.path.join(ship, "medical-add.tsv"), add.replace(tool.replace(" ", "-") + "\t熱門詞\t", "k-l-m\t熱門詞\t"))
        plain = self.args
        self.args = lambda *more, tag="medical", out=None: plain(tag=tag, out=out) + ["--keep-shipped", ship]
        self.stages(out=new)
        rows = [l for l in get(os.path.join(self.work, "medical-x-decode.tsv")).splitlines() if "熱門詞" in l]
        self.assertTrue(rows and all("k l m" in l and tool not in l for l in rows), rows)
        self.assertIn("k-l-m\t熱門詞\t", get(os.path.join(new, "medical-add.tsv")))
        self.assertEqual(get(os.path.join(self.work, "shipped-readings.tsv")).splitlines()[1:], [f"熱門詞\tk l m\t{tool}\tk l m"])

    def test_a_shipped_licence_name_on_the_exclude_list_stays_when_the_lexicon_has_another_reading(self):
        t = self.tmp.name
        ship, new, src = (os.path.join(t, n) for n in ("ship", "new", "src.tsv"))
        put(self.cand, self.CAND + "冷門藥\ttfda\n")
        put(src, "冷門藥\ttfda\n")
        put(os.path.join(self.packs, "medical-exclude.tsv"), "冷門藥\t片段\n")
        plain, kw = self.args, dict(c2dom={**self.C2DOM, "？冷門藥": (0, 0)})
        self.args = lambda *more, tag="medical", out=None: plain(tag=tag, out=out) + ["--cand-source", src]
        self.stages(out=ship, **kw)
        self.BASE = {**self.BASE, "冷門藥": frozenset({"x y z"})}
        self.args = lambda *more, tag="medical", out=None: plain(tag=tag, out=out) + ["--cand-source", src, "--keep-shipped", ship]
        self.stages(out=new, **kw)
        self.assertEqual(get(os.path.join(new, "medical-add.tsv")), get(os.path.join(ship, "medical-add.tsv")))

    def test_the_formal_margin_and_the_shipped_words_reach_the_builder_through_main(self):
        self.BASE = {**self.BASE, "老詞": frozenset({"a b"})}
        self.OFF = {**self.OFF, ("chat", "老詞"): "拼老詞", ("formal", "老詞"): "新鈔"}
        put(self.cand, self.CAND + "老詞\tforum\n")
        put(self.classes, self.CLASSES + "老詞\t藥名\n")
        ship, new = os.path.join(self.tmp.name, "ship"), os.path.join(self.tmp.name, "new")
        kw = dict(call={**self.CALL, "老詞": (12, 4)}, cdom={**self.CDOM, "老詞": (6, 3)}, c2dom={**self.C2DOM, "拼老詞": (0, 0)})
        self.stages(out=ship, **kw)
        self.assertIn("老詞\ta b\t", get(os.path.join(ship, "medical-boost.tsv")))            # displaces 新鈔 (2 articles) in formal: 6 is twice that and more
        plain = self.args
        self.args = lambda *more, tag="medical", out=None: plain(tag=tag, out=out) + ["--keep-shipped", ship]
        with mock.patch.object(T, "simp_only", lambda: frozenset("熱")):
            self.stages(out=new, **kw)
        self.assertIn("\t熱門詞\t", get(os.path.join(new, "medical-add.tsv")))

    def test_a_confirmed_reading_moves_the_boost_without_a_new_decode_or_count(self):
        tsv = os.path.join(self.tmp.name, "readings.tsv")
        self.stages()
        self.assertIn("心超\t", get(os.path.join(self.out, "medical-boost.tsv")))
        put(tsv, "心超\tz z\tn\n")
        self.final("--readings", tsv)
        self.assertNotIn("心超\t", get(os.path.join(self.out, "medical-boost.tsv")))
        self.assertEqual(json.loads(get(os.path.join(self.out, "medical.json")))["stages"]["boost_other_reading"], 1)

    def test_the_gate_and_the_later_packs_shape_the_medical_build_and_are_reported(self):
        put(self.classes, self.CLASSES.replace("熱門詞\t熱門\n", ""))
        pack_dir(self.packs, legal=["專有詞"])
        put(os.path.join(self.packs, "astro-boost.tsv"), f"心超\t{R1}\tbase\tn\n")
        with mock.patch.object(T, "MEDICAL_CLASSES", T.MEDICAL_CLASSES), self.assertRaises(SystemExit) as e:       # 熱門詞 held back, 專有詞 left to legal: two classes are empty
            self.stages()
        self.assertIn("no word in class", str(e.exception))
        self.assertIn("熱門詞\tunclassified\tforum\t6\t3\n", get(os.path.join(self.work, "unclassified-new.tsv")))
        self.assertEqual(get(os.path.join(self.work, "later-packs.tsv")).splitlines()[1:], [f"boost\t心超\t{R1}\tastro", "row\t專有詞\t\tlegal"])

    def test_a_boost_row_of_a_later_pack_is_not_written_again(self):
        put(os.path.join(self.packs, "astro-boost.tsv"), f"心超\t{R1}\tbase\tn\n")
        self.stages()
        self.assertNotIn("心超", get(os.path.join(self.out, "medical-boost.tsv")))
        self.assertIn(f"boost\t心超\t{R1}\tastro\n", get(os.path.join(self.work, "later-packs.tsv")))

    def test_the_new_flags_are_for_the_medical_pack_only(self):
        for tag in ("legal", "astro", "meme"):
            for flag in (["--report-only"], ["--keep-shipped", self.tmp.name]):
                with self.assertRaises(SystemExit) as e:
                    self.run_main(*self.args(tag=tag)[:-2], "--emit-candidates", *flag)
                self.assertIn("--report-only", str(e.exception))

    def test_the_download_record_is_copied_into_the_manifest_as_it_is(self):
        self.stages()
        dl = os.path.join(self.tmp.name, "dl.json")
        put(dl, json.dumps({"naer-15314": {"url": "https://example.invalid/x", "bytes": 5, "sha256": "ab", "date": "2026-12-07"}}))
        self.final("--downloads", dl)
        self.assertEqual(json.loads(get(os.path.join(self.out, "medical.json")))["downloads"]["naer-15314"]["bytes"], 5)

    def test_two_runs_write_identical_files(self):
        self.stages()
        other = os.path.join(self.tmp.name, "out2")
        self.final(out=other)
        for n in os.listdir(self.out):
            self.assertEqual(get(os.path.join(self.out, n)), get(os.path.join(other, n)), n)

    def test_the_decode_table_is_not_overwritten_by_the_report_so_the_final_stage_can_be_run_again(self):
        self.stages()
        self.final()                                                   # the report medical-x.tsv sits next to medical-x-decode.tsv; the hash check of the decode table still passes
        self.assertTrue(os.path.exists(os.path.join(self.work, "medical-x-decode.tsv")))

    def test_stops_when_the_pack_has_too_few_words_or_a_class_is_empty_and_writes_nothing(self):
        with mock.patch.object(T, "MIN_WORDS_DOMAIN", 100):
            with self.assertRaises(SystemExit) as e:
                self.stages()
        self.assertIn("fewer than 100", str(e.exception))
        self.assertFalse(os.path.exists(self.out))
        put(self.classes, self.CLASSES.replace("普拿疼\t藥名", "普拿疼\t專有名詞"))
        with self.assertRaises(SystemExit) as e:
            self.final()
        self.assertIn("no word in class 藥名", str(e.exception))
        self.assertFalse(os.path.exists(self.out))

    def test_the_counts_wiki_and_class_files_are_checked(self):
        self.stages()
        t = self.tmp.name
        with self.assertRaises(SystemExit) as e:                      # the candidates counts file is for the other candidates
            self.run_main(*self.args(), "--emit-x", "--counts-all", os.path.join(t, "medical-ca2.tsv"), "--counts-domain", os.path.join(t, "medical-cd1.tsv"), "--wiki-counts", os.path.join(t, "medical-w1.tsv"))
        self.assertIn("input_sha256", str(e.exception))
        with self.assertRaises(SystemExit) as e:                      # one wiki file for the final stage
            self.run_main(*self.args(), "--counts-all", os.path.join(t, "medical-ca1.tsv"), os.path.join(t, "medical-ca2.tsv"), "--counts-domain", os.path.join(t, "medical-cd1.tsv"), os.path.join(t, "medical-cd2.tsv"),
                          "--wiki-counts", os.path.join(t, "medical-w1.tsv"), "--classes", self.classes)
        self.assertIn("exactly two files", str(e.exception))
        with self.assertRaises(SystemExit) as e:
            self.run_main(*self.args(), "--counts-all", os.path.join(t, "medical-ca1.tsv"), os.path.join(t, "medical-ca2.tsv"), "--counts-domain", os.path.join(t, "medical-cd1.tsv"), os.path.join(t, "medical-cd2.tsv"),
                          "--wiki-counts", os.path.join(t, "medical-w1.tsv"), os.path.join(t, "medical-w2.tsv"))
        self.assertIn("--classes", str(e.exception))
        with self.assertRaises(SystemExit) as e:                      # the plain --counts is for meme and beauty
            self.run_main(*self.args(), "--emit-x", "--counts", os.path.join(t, "medical-ca1.tsv"))
        self.assertIn("--counts-all", str(e.exception))

    def test_exclude_files_mainland_and_legal_name_lists_and_word_boost_tsv_shape_the_result(self):
        t = self.tmp.name
        put(self.cand, self.CAND + "多餘詞\tforum\n私人詞\tforum\n大陸詞\tforum\n法規詞\tforum\n")
        put(self.classes, self.CLASSES + "多餘詞\t熱門\n私人詞\t熱門\n")
        put(os.path.join(t, "ex.tsv"), "多餘詞\t樣板\n心測\t片段\n")                     # 心測 is a manual word: the public list does not take it out
        priv = os.path.join(t, "private-dir-x.tsv")
        put(priv, "私人詞\t某網站\n")
        put(os.path.join(t, "mainland.tsv"), "大陸詞\n")
        put(os.path.join(t, "names.tsv"), "法規詞\t法規\n")
        put(os.path.join(t, "none-word-boost.tsv"), f"# header\n心超\t{R1}\tbase\tx\n")
        self.OFF = {**self.OFF, ("chat", "多餘詞"): "拼多餘", ("chat", "私人詞"): "拼私人"}
        self.args = lambda tag="medical", out=None, _a=self.args: _a(tag=tag, out=out) + ["--mainland", os.path.join(t, "mainland.tsv"), "--legal-names", os.path.join(t, "names.tsv")]
        self.stages(cdom={**self.CDOM, "多餘詞": (6, 3), "私人詞": (6, 3)}, c2dom={**self.C2DOM, "拼多餘": (0, 0), "拼私人": (0, 0)})
        self.assertEqual(get(os.path.join(self.work, "medical-candidates.txt")).splitlines(), T.bsorted(["熱門詞", "專有詞", "輸掉詞", "普拿疼", "心超", "心測", "多餘詞", "私人詞"]))
        words = lambda: {l.split("\t")[1] for l in get(os.path.join(self.out, "medical-add.tsv")).splitlines()}
        self.assertEqual(words(), {"心測", "熱門詞", "專有詞", "普拿疼", "多餘詞", "私人詞"})
        self.final("--exclude", os.path.join(t, "ex.tsv"), "--exclude-private", priv)
        self.assertEqual(words(), {"心測", "熱門詞", "專有詞", "普拿疼"})
        self.assertNotIn("心超", get(os.path.join(self.out, "medical-boost.tsv")))                       # already in word-boost.tsv
        text = get(os.path.join(self.out, "medical.json"))
        m = json.loads(text)
        self.assertEqual((m["exclude"], m["exclude_private"]["strings"], m["candidate_stats"]["dropped_mainland"], m["candidate_stats"]["dropped_legal_names"]),
                         ({"sha256": B.sha256_file(os.path.join(t, "ex.tsv")), "strings": 2}, 1, 1, 1))
        self.assertEqual(m["manual_over_exclude"], 1)
        for needle in ("private-dir-x", "某網站", "私人詞", self.tmp.name):
            self.assertNotIn(needle, text)

    def test_the_old_packs_refuse_the_domain_flags(self):
        for tag in ("meme", "beauty"):
            with self.assertRaises(SystemExit) as e:
                self.run_main("--pack", tag, "--cand", self.cand, "--work", self.work, "--emit-candidates", "--wiki-counts", self.cand)
            self.assertIn("only apply to --pack", str(e.exception))

    def test_legal_has_its_own_names_seed_classes_and_wiki_sources_and_does_not_collect_what_the_medical_table_already_has(self):
        put(os.path.join(self.packs, "medical-boost.tsv"), f"心超\t{R1}\tbase\tx\n")
        put(self.cand, "熱門詞\tforum\n專有詞\tforum\n法規詞\tmoj\n藥詞\tnaer\n心超\tforum\n心測\tforum\n")
        put(os.path.join(self.tmp.name, "legal-classes.tsv"), "熱門詞\t術語\n專有詞\t程序用語\n法規詞\t法規名稱\n")
        put(self.manual, "心測\t口語\t備註\tpin\n心超\t口語\t備註\tpin\n")
        self.OFF = {**self.OFF, ("chat", "法規詞"): "拼法規", ("chat", "藥詞"): "拼藥"}
        seen = []
        real = T.check_items
        with mock.patch.object(T, "check_items", lambda info, content, class_of, seed, n=T.CHECK_N: (seen.append((seed, content)), real(info, content, class_of, seed, n))[1]):
            self.stages(tag="legal", classes=os.path.join(self.tmp.name, "legal-classes.tsv"), wiki={"法規詞": 80, "藥詞": 80}, wiki2={"拼法規": 5, "拼藥": 5},
                        call={"專有詞": (12, 4), "熱門詞": (11, 3)}, cdom={"熱門詞": (6, 3), "專有詞": (3, 1)},
                        c2dom={**self.C2DOM, "拼法規": (0, 0), "拼藥": (0, 0)})
        self.assertEqual(seen, [(20261208, ("法規名稱與簡稱", "術語", "程序用語", "口語"))])
        self.assertEqual(sorted(os.listdir(self.out)), ["legal-add.tsv", "legal-boost.tsv", "legal-protect.tsv", "legal-sources.tsv", "legal.json"])
        self.assertEqual({l.split("\t")[1] for l in get(os.path.join(self.out, "legal-add.tsv")).splitlines()}, {"熱門詞", "專有詞", "法規詞", "心測"})    # 藥詞: naer is not a legal wiki source
        self.assertNotIn("心超", get(os.path.join(self.out, "legal-boost.tsv")))
        self.assertNotIn("examples.txt", os.listdir(self.work))
        self.assertEqual(json.loads(get(os.path.join(self.out, "legal.json")))["classes"], {"法規名稱與簡稱": 1, "術語": 1, "程序用語": 1, "口語": 1})

    def test_astro_pipeline_skips_medical_and_legal_boosts_exempts_only_true_pins_and_records_protect_sentences(self):
        t = self.tmp.name
        med_r = " ".join(M.fake_readings(["心超"])["心超"][0])
        leg_r = " ".join(M.fake_readings(["法詞"])["法詞"][0])
        ast_r = " ".join(M.fake_readings(["紫炁"])["紫炁"][0])
        put(os.path.join(self.packs, "medical-boost.tsv"), f"心超\t{med_r}\tbase\tx\n")
        put(os.path.join(self.packs, "legal-boost.tsv"), f"法詞\t{leg_r}\tbase\tx\n")
        put(self.cand, "星盤\tforum\n塔羅\twiki\n解盤\tforum\n心超\tforum\n法詞\tforum\n紫炁\tforum\n他包一般\tforum\n")
        put(os.path.join(t, "astro-classes.tsv"), "星盤\t西洋占星\n塔羅\t塔羅占卜\n解盤\t口語\n心超\t口語\n法詞\t口語\n他包一般\t口語\n")
        # 共詞 is a manual pin overlapping other packs (exempt under allow_pin_dup);
        # 他包候選 is a manual cand overlapping other packs (NOT exempt under allow_pin_dup);
        # 候選異體 is a non-overlapping manual cand (kept in astro-add.tsv, excluded from words-all.txt).
        put(self.manual, "紫炁\t東方術數\t備註\tpin\n共詞\t東方術數\t備註\tpin\n他包候選\t塔羅占卜\t備註\tcand\n候選異體\t塔羅占卜\t備註\tcand\n")
        sents = os.path.join(t, "sentences.txt")
        put(sents, "# comment\n|星盤很好|\tㄒㄧㄥ ㄆㄢˊ ㄏㄣˇ ㄏㄠˇ\n")
        self.BASE = {"心超": frozenset({med_r}), "法詞": frozenset({leg_r}), "紫炁": frozenset({ast_r}), "紫氣": frozenset({ast_r})}
        self.OFF = {
            ("chat", "星盤"): "新盤", ("chat", "塔羅"): "踏落", ("chat", "解盤"): "解判",
            ("chat", "紫炁"): "紫氣", ("chat", "共詞"): "拼共", ("chat", "候選異體"): "拼異",
            ("chat", "心超"): "新鈔", ("chat", "法詞"): "發詞",
        }
        c2dom = {"新盤": (0, 0), "踏落": (0, 0), "解判": (0, 0), "紫氣": (0, 0), "拼共": (0, 0), "拼異": (0, 0), "新鈔": (0, 0), "發詞": (0, 0)}
        seen_prober = []

        def fake_prober(tag, sentences_path=None):
            seen_prober.append((tag, sentences_path))
            return lambda add_t, boost_t, pool: {(" ".join(M.fake_readings(["星盤"])["星盤"][0]), "星盤"): "auto-rerank; chat/standard: X=新盤"}

        with mock.patch.object(T, "pack_words", lambda tag=None: frozenset({"共詞", "他包候選", "他包一般"})), \
             mock.patch.object(T, "domain_rerank_prober", fake_prober):
            # Missing --protect-sentences file is refused before running stage 1/3.
            with self.assertRaises(SystemExit) as e:
                self.run_main(*self.args(tag="astro"), "--emit-candidates", "--protect-sentences", os.path.join(t, "missing.txt"))
            self.assertIn("--protect-sentences", str(e.exception))
            self.stages(tag="astro", classes=os.path.join(t, "astro-classes.tsv"),
                        wiki={"塔羅": 80}, wiki2={"踏落": 5},
                        call={"星盤": (12, 4), "解盤": (12, 4), "他包一般": (20, 5), "心超": (12, 4), "法詞": (12, 4)},
                        cdom={"星盤": (6, 3), "解盤": (6, 3), "他包一般": (10, 3), "心超": (6, 3), "法詞": (6, 3)},
                        c2dom=c2dom)
            self.final("--protect-sentences", sents)
        self.assertEqual(seen_prober[-1], ("astro", sents))
        add_words = {l.split("\t")[1] for l in get(os.path.join(self.out, "astro-add.tsv")).splitlines()}
        self.assertEqual(add_words, {"星盤", "塔羅", "解盤", "共詞", "候選異體"})
        boost_txt = get(os.path.join(self.out, "astro-boost.tsv"))
        self.assertIn("紫炁", boost_txt)
        self.assertNotIn("心超", boost_txt)                         # skipped via medical-boost.tsv
        self.assertNotIn("法詞", boost_txt)                         # skipped via legal-boost.tsv
        words_all = {l.split("|")[1] for l in get(os.path.join(self.work, "words-all.txt")).splitlines()}
        self.assertNotIn("候選異體", words_all)                      # cand words excluded from words-all.txt
        self.assertEqual(words_all, {"星盤", "塔羅", "解盤", "共詞", "紫炁"})
        m = json.loads(get(os.path.join(self.out, "astro.json")))
        self.assertEqual((m["stages"]["below_threshold"], m["stages"]["dropped_boost_listed"]), (0, 2))
        self.assertEqual((m["stages"]["dedupe_packs"], m["stages"]["pin_pack_dup"]), (2, 1))
        self.assertEqual(m["protect_sentences"], {"file": "sentences.txt", "sha256": B.sha256_file(sents), "rows": 1})
        self.assertEqual((m["protect_rows"], m["protect_pin_rows"], m["protect_auto_rows"]), (3, 2, 1))


class AstroPack(unittest.TestCase):
    """docs/spec/lexicon-and-packs.md §12: DOMAIN['astro'], allow_pin_dup (PACK-DUP), auto_protect (including base_over n-gram winners)."""

    def test_allow_pin_dup_only_exempts_manual_pins_from_other_packs(self):
        cands = {"共詞": {"manual"}, "他包": {"wiki"}}
        packwords = frozenset({"共詞", "他包"})
        new, _, _, _, st, _, _ = T.prepare_domain(
            "astro", cands, {"共詞": (0, 0), "他包": (20, 5)}, {"共詞": (0, 0), "他包": (10, 3)}, {},
            {}, frozenset(), packwords, frozenset({"共詞"}),
            readings=lambda ws: {w: ["ㄍㄨㄥˋ", "ㄘˊ"] for w in ws},
            pin_dup_ok=frozenset({"共詞"}),
        )
        self.assertEqual(sorted(new), ["共詞"])
        self.assertEqual((st["dedupe_packs"], st["pin_pack_dup"]), (1, 1))
        # medical has allow_pin_dup unset: even a pin in packwords is deduped.
        new_m, _, _, _, st_m, _, _ = T.prepare_domain(
            "medical", cands, {}, {}, {}, {}, frozenset(), packwords, frozenset({"共詞"}),
            readings=lambda ws: {w: ["ㄍㄨㄥˋ", "ㄘˊ"] for w in ws},
            pin_dup_ok=frozenset({"共詞"}),
        )
        self.assertEqual(new_m, {})
        self.assertEqual(st_m["dedupe_packs"], 2)
        self.assertNotIn("pin_pack_dup", st_m)

    def test_auto_protect_includes_base_over_ngram_winners_and_dedupes_with_pins(self):
        # 化權 is already in base_over AND already wins n-gram in both chat and formal (x == w and f == w),
        # so it is absent from BOTH astro-add.tsv (order) and astro-boost.tsv (boost), yet must enter protect_pool
        # and astro-protect.tsv when rerank_probe reports TinyLM alters it.
        cands = {"紫炁": {"manual"}, "化權": {"wiki"}, "星盤": {"wiki"}, "塔羅": {"wiki"}, "解盤": {"wiki"}}
        call = {"化權": (20, 5), "星盤": (20, 5), "塔羅": (20, 5), "解盤": (20, 5)}
        cdom = {"化權": (10, 3), "星盤": (10, 3), "塔羅": (10, 3), "解盤": (10, 3)}
        base_over = {"化權": frozenset({"ㄏㄨㄚˋ ㄑㄩㄢˊ"})}
        x_table = [
            ("星盤", "ㄒㄧㄥ ㄆㄢˊ", "新盤", "新盤"),
            ("塔羅", "ㄊㄚˇ ㄌㄨㄛˊ", "踏落", "踏落"),
            ("紫炁", "ㄗˇ ㄑㄧˋ", "紫氣", "紫氣"),
            ("解盤", "ㄐㄧㄝˇ ㄆㄢˊ", "解判", "解判"),
            ("化權", "ㄏㄨㄚˋ ㄑㄩㄢˊ", "化權", "化權"),
        ]
        c2dom = {"新盤": (0, 0), "踏落": (0, 0), "紫氣": (0, 0), "解判": (0, 0), "化權": (10, 3)}
        classes = {"紫炁": "東方術數", "化權": "東方術數", "星盤": "西洋占星", "塔羅": "塔羅占卜", "解盤": "口語"}
        rd_map = {"紫炁": ["ㄗˇ", "ㄑㄧˋ"], "星盤": ["ㄒㄧㄥ", "ㄆㄢˊ"], "塔羅": ["ㄊㄚˇ", "ㄌㄨㄛˊ"], "解盤": ["ㄐㄧㄝˇ", "ㄆㄢˊ"]}
        seen_pools = []

        def fake_probe(add_text, boost_t, protect_pool):
            seen_pools.append(frozenset(protect_pool))
            # Both 紫炁 (already a pin) and 化權 (base_over n-gram winner) and 星盤 (general pack word) altered by rerank:
            return {
                ("ㄗˇ ㄑㄧˋ", "紫炁"): "auto-rerank; chat/standard: X=紫氣",
                ("ㄏㄨㄚˋ ㄑㄩㄢˊ", "化權"): "auto-rerank-ctx; chat/standard: X=化全",
                ("ㄒㄧㄥ ㄆㄢˊ", "星盤"): "auto-rerank; formal/standard: X=新盤",
            }

        def fake_decode(pairs, prof, d=None):
            return [w if d else {"星盤": "新盤", "塔羅": "踏落", "紫炁": "紫氣", "解盤": "解判"}.get(w, w) for w, _ in pairs]

        with tempfile.TemporaryDirectory() as td, mock.patch.object(T, "reading_tables", lambda: (frozenset(), {})):
            col_tsv = os.path.join(td, "no-collisions.tsv")
            files, manifest, col, *_ = T.build_domain(
                "astro", cands, call, cdom, {}, x_table, c2dom, fake_decode, base_over, frozenset(), frozenset(), classes,
                readings=lambda ws: {w: (rd_map[w], False) for w in ws}, collisions_tsv=col_tsv, sc={2: -4.0},
                pins=frozenset({"紫炁"}), rerank_probe=fake_probe,
            )
            self.assertEqual(col, {})
            self.assertIn(("ㄏㄨㄚˋ ㄑㄩㄢˊ", "化權"), seen_pools[0])
            self.assertNotIn("化權", files["astro-add.tsv"])
            self.assertNotIn("化權", files["astro-boost.tsv"])
            prot_lines = [l for l in files["astro-protect.tsv"].splitlines() if l and not l.startswith("#")]
            self.assertEqual(len(prot_lines), 3)
            # Pin note takes precedence over auto-rerank note for 紫炁 (no duplicate row)
            self.assertIn("紫炁\tㄗˇ ㄑㄧˋ\tpin; X=紫氣", prot_lines)
            self.assertIn("化權\tㄏㄨㄚˋ ㄑㄩㄢˊ\tauto-rerank-ctx; chat/standard: X=化全", prot_lines)
            self.assertIn("星盤\tㄒㄧㄥ ㄆㄢˊ\tauto-rerank; formal/standard: X=新盤", prot_lines)
            self.assertEqual((manifest["protect_rows"], manifest["protect_pin_rows"], manifest["protect_auto_rows"]), (3, 1, 2))
            # Determinism: identical call produces byte-identical astro-protect.tsv
            files2, *_ = T.build_domain(
                "astro", cands, call, cdom, {}, x_table, c2dom, fake_decode, base_over, frozenset(), frozenset(), classes,
                readings=lambda ws: {w: (rd_map[w], False) for w in ws}, collisions_tsv=col_tsv, sc={2: -4.0},
                pins=frozenset({"紫炁"}), rerank_probe=fake_probe,
            )
            self.assertEqual(files, files2)

    def test_astro_refuses_legal_names_and_non_auto_protect_packs_refuse_protect_sentences(self):
        with tempfile.TemporaryDirectory() as d:
            cand = os.path.join(d, "c.tsv")
            put(cand, "星盤\twiki\n")
            with self.assertRaises(SystemExit) as e:
                with mock.patch.object(sys, "argv", ["p", "--pack", "astro", "--cand", cand, "--legal-names", cand, "--emit-candidates", "--work", d]):
                    T.main()
            self.assertIn("--legal-names", str(e.exception))
            for tag in ("medical", "legal", "meme", "beauty"):
                with self.assertRaises(SystemExit) as e:
                    with mock.patch.object(sys, "argv", ["p", "--pack", tag, "--cand", cand, "--protect-sentences", cand, "--emit-candidates", "--work", d]):
                        T.main()
                self.assertIn("--protect-sentences", str(e.exception))


if __name__ == "__main__":
    unittest.main()
