//! The read-only look at how the words of one reading are ranked (docs/spec/windows-tip.md §5.3 and §7): what `InspectReading` and its answer carry, their
//! limits, and what the settings page calls the numbers in it. The core works everything out (`shanjie_engine_inspect_reading`); nothing is ranked here.
//!
//! R2: what is asked, and the words and habits in the answer, are text of the user, so nothing here derives `Debug`.

use crate::user_words::plain_chars;

/// `InspectReading::query` in bytes of UTF-8: a Zhuyin reading, or a word.
pub const QUERY_MAX: usize = 128;
/// `InspectReading::left_ctx` in bytes of UTF-8. The core looks at its last two characters at most.
pub const LEFT_MAX: usize = 64;

/// The most readings in one answer.
pub const GROUPS_MAX: usize = 16;
/// The most words in one answer, all readings together. With the caps of the texts below, the longest answer is 60,533 bytes (`MAX_LEN` is 65,536).
pub const CANDS_MAX: usize = 512;
pub const READING_MAX_UTF16: usize = 128;
pub const WORD_MAX_UTF16: usize = 32;

/// The fixed part of the answer, of a group and of a word, in bytes. The two counts of UTF-16 units are in it.
pub(crate) const FIXED_ROOM: usize = 5;
pub(crate) const GROUP_ROOM: usize = 4 + 2;
pub(crate) const CAND_ROOM: usize = 4 + 4 + 1 + 4 + 1 + 3 * 8 + 8;

/// `InspectReadingResult::code`, the numbers of the core (docs/spec/c-abi.md §4.1).
pub const DONE: u8 = 0;
/// The core does not take the text.
pub const INVALID: u8 = 2;
/// There is no language model to rank with.
pub const NO_MODEL: u8 = 3;
/// Any other failure, also numbers that are not finite.
pub const FAILED: u8 = 4;

/// `InspectCandidate::source` (`SHANJIE_SRC_*` of core/include/shanjie.h).
pub const SRC_BASE: u8 = 0;
pub const SRC_OVERLAY: u8 = 1;
pub const SRC_PACK: u8 = 2;
pub const SRC_USER_WORD: u8 = 3;
pub const SRC_NEW_WORD: u8 = 4;
pub const SRC_MAX: u8 = SRC_NEW_WORD;

/// `InspectCandidate::context_match` (`SHANJIE_CTX_*`): how what was learned fits the text before. Never that text.
pub const CTX_NONE: u8 = 0;
pub const CTX_EXACT: u8 = 1;
pub const CTX_LAST_CHAR: u8 = 2;
pub const CTX_GLOBAL: u8 = 3;
pub const CTX_NEW_WORD: u8 = 4;
pub const CTX_MAX: u8 = CTX_NEW_WORD;

/// `InspectCandidate::rule_flags` (`SHANJIE_RULE_*`).
pub const RULE_BOOST: u32 = 1 << 0;
pub const RULE_DEMOTE: u32 = 1 << 1;
pub const RULE_VARIANT_ORDER: u32 = 1 << 2;
pub const RULE_USER_WORD: u32 = 1 << 3;
pub const RULE_CONTEXT_LEARN: u32 = 1 << 4;
pub const RULE_GLOBAL_LEARN: u32 = 1 << 5;
pub const RULE_DECAYED: u32 = 1 << 6;
pub const RULES_MASK: u32 = (1 << 7) - 1;

/// One word of a reading.
#[derive(Clone, PartialEq)]
pub struct InspectCandidate {
    pub word: Vec<u16>,
    /// From 1, in its reading.
    pub rank: u32,
    pub source: u8,
    pub rule_flags: u32,
    pub context_match: u8,
    /// Of the lexicon, before anything below touched it.
    pub base_score: f64,
    /// What it is ranked by.
    pub effective_score: f64,
    /// As it is today; 0 when nothing was learned about it.
    pub learned_weight: f64,
    /// Days since 1970-01-01, 0 when nothing was learned about it.
    pub last_used_day: i64,
}

/// One reading and its words, the first in rank first.
#[derive(Clone, PartialEq)]
pub struct InspectGroup {
    /// Syllables with their tones, separated by one space.
    pub reading: Vec<u16>,
    pub candidates: Vec<InspectCandidate>,
}

/// The answer to `InspectReading`. Without `DONE` it has no groups and is not `truncated`.
#[derive(Clone, PartialEq, Default)]
pub struct InspectReadingResult {
    pub code: u8,
    /// Whether what was learned, and the words the user added, were looked at.
    pub learning_read: bool,
    /// Without `learning_read`: that is so only because the file of what was learned cannot be used. The words the user added were looked at all the same, if their
    /// own file can be used. One byte says both on the wire (`learned_byte`).
    pub learning_unavailable: bool,
    /// Whether the core had more than fits.
    pub truncated: bool,
    pub groups: Vec<InspectGroup>,
}

impl InspectReadingResult {
    /// An answer that says only why there is none.
    pub fn failed(code: u8, learning_read: bool) -> Self {
        Self { code, learning_read, ..Self::default() }
    }

    /// 0: nothing of the user was looked at; 1: all of it; 2: all but the file of what was learned.
    pub(crate) fn learned_byte(&self) -> u8 {
        match (self.learning_read, self.learning_unavailable) {
            (true, _) => 1,
            (false, true) => 2,
            (false, false) => 0,
        }
    }

    /// `learning_read` and `learning_unavailable` of that byte.
    pub(crate) fn learned_of(b: u8) -> Option<(bool, bool)> {
        (b <= 2).then_some((b == 1, b == 2))
    }

    /// The bytes of its body on the wire.
    pub(crate) fn room(&self) -> usize {
        let cands = |g: &InspectGroup| g.candidates.iter().map(|c| CAND_ROOM + 2 * c.word.len()).sum::<usize>();
        FIXED_ROOM + self.groups.iter().map(|g| GROUP_ROOM + 2 * g.reading.len() + cands(g)).sum::<usize>()
    }
}

pub(crate) const fn code_ok(code: u8) -> bool {
    matches!(code, DONE | INVALID | NO_MODEL | FAILED)
}

/// Whether the settings app takes `s` as a reading. The host leaves out what it does not, so that one text never costs the whole answer.
pub fn reading_ok(s: &[u16]) -> bool {
    s.len() <= READING_MAX_UTF16 && plain_chars(s).is_some_and(|n| n > 0)
}

/// The same for a word.
pub fn word_ok(s: &[u16]) -> bool {
    s.len() <= WORD_MAX_UTF16 && plain_chars(s).is_some_and(|n| n > 0)
}

/// What the host may ask the core: UTF-8 without a NUL, and something to look for.
pub(crate) fn asked_ok(query: &[u8], left_ctx: &[u8]) -> bool {
    let text = |b: &[u8]| !b.contains(&0) && std::str::from_utf8(b).is_ok();
    !query.is_empty() && query.len() <= QUERY_MAX && left_ctx.len() <= LEFT_MAX && text(query) && text(left_ctx)
}

/// How many words each reading may keep, so that all of them together are no more than `CANDS_MAX`: the highest number that is the same for every reading.
/// A reading with many homophones then never pushes out the ones after it.
pub fn words_each(counts: &[usize]) -> usize {
    let total = |each: usize| counts.iter().map(|n| (*n).min(each)).sum::<usize>();
    (0..=CANDS_MAX).rev().find(|each| total(*each) <= CANDS_MAX).unwrap_or(0)
}

// ---- what the settings page calls them (docs/spec/windows-tip.md §7) ----

pub const fn source_label(source: u8) -> Option<&'static str> {
    Some(match source {
        SRC_BASE => "詞庫",
        SRC_OVERLAY => "補充詞庫",
        SRC_PACK => "詞包",
        SRC_USER_WORD => "自訂詞",
        SRC_NEW_WORD => "學到的新詞",
        _ => return None,
    })
}

/// `None` also for `CTX_NONE`: there is nothing to say then.
pub const fn context_label(context_match: u8) -> Option<&'static str> {
    Some(match context_match {
        CTX_EXACT => "前文相同",
        CTX_LAST_CHAR => "前一個字相同",
        CTX_GLOBAL => "不分前文",
        CTX_NEW_WORD => "新詞記錄",
        _ => return None,
    })
}

/// One label for each rule, in the order they are shown.
pub const RULE_LABELS: [(u32, &str); 7] = [
    (RULE_USER_WORD, "自訂詞"),
    (RULE_CONTEXT_LEARN, "照前文記得"),
    (RULE_GLOBAL_LEARN, "選過就記得"),
    (RULE_DECAYED, "記憶已變淡"),
    (RULE_BOOST, "常用詞加分"),
    (RULE_DEMOTE, "敏感詞排後面"),
    (RULE_VARIANT_ORDER, "異體字排後面"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use crate::wipe::Zeroed;
    use crate::{decode_client, decode_server, encode_client, encode_server, ClientMsg, ServerMsg, HEADER_LEN, MAX_LEN, T_INSPECT_READING, T_INSPECT_READING_RESULT};

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn cand(word: Vec<u16>) -> InspectCandidate {
        InspectCandidate {
            word,
            rank: 1,
            source: SRC_USER_WORD,
            rule_flags: RULES_MASK,
            context_match: CTX_EXACT,
            base_score: -7.25,
            effective_score: -1.5,
            learned_weight: 0.75,
            last_used_day: 20_817,
        }
    }

    fn answer(groups: Vec<InspectGroup>) -> InspectReadingResult {
        InspectReadingResult { code: DONE, learning_read: true, learning_unavailable: false, truncated: false, groups }
    }

    fn taken(r: InspectReadingResult) -> bool {
        let m = ServerMsg::InspectReadingResult(r);
        match decode_server(&encode_server(1, &m).expect("fits")) {
            Some((1, got)) => {
                assert!(got == m, "what is taken is what was sent");
                true
            }
            _ => false,
        }
    }

    /// Every cap reached at once: 16 readings of 128 units, 512 words of 32 units.
    #[test]
    fn the_longest_inspect_result_fits_in_a_message() {
        let group = |n: usize| InspectGroup { reading: vec![0x3105; READING_MAX_UTF16], candidates: vec![cand(vec![0x4E00; WORD_MAX_UTF16]); n] };
        let r = answer((0..GROUPS_MAX).map(|_| group(CANDS_MAX / GROUPS_MAX)).collect());
        assert_eq!(r.groups.iter().map(|g| g.candidates.len()).sum::<usize>(), CANDS_MAX);
        let room = r.room();
        let f = encode_server(1, &ServerMsg::InspectReadingResult(r.clone())).expect("the longest answer fits");
        assert_eq!((f.len(), HEADER_LEN + room), (60_533, 60_533), "the number of the contract, counted beforehand to the byte");
        assert!(f.len() <= MAX_LEN);
        assert!(taken(r));
        // The same words in one reading: the caps are on the total.
        assert!(taken(answer(vec![group(CANDS_MAX)])));
    }

    #[test]
    fn an_answer_past_a_cap_is_refused() {
        let group = |n: usize| InspectGroup { reading: w("ㄧˋ"), candidates: vec![cand(w("義")); n] };
        assert!(taken(answer(vec![])) && taken(answer(vec![group(0)])));
        assert!(taken(answer(vec![group(0); GROUPS_MAX])) && !taken(answer(vec![group(0); GROUPS_MAX + 1])), "the number of readings");
        assert!(taken(answer(vec![group(300), group(212)])) && !taken(answer(vec![group(300), group(213)])), "the words of all readings together");
        let reading = |s: Vec<u16>| taken(answer(vec![InspectGroup { reading: s, candidates: vec![] }]));
        let word = |s: Vec<u16>| taken(answer(vec![InspectGroup { reading: w("ㄧˋ"), candidates: vec![cand(s)] }]));
        assert!(reading(vec![0x3105; READING_MAX_UTF16]) && !reading(vec![0x3105; READING_MAX_UTF16 + 1]));
        assert!(word(vec![0x4E00; WORD_MAX_UTF16]) && !word(vec![0x4E00; WORD_MAX_UTF16 + 1]));
        for bad in [vec![], vec![0], vec![0x0A], vec![0x85], vec![0xD800], vec![0x202E], vec![0x200B], vec![0x2028]] {
            assert!(!reading(bad.clone()) && !word(bad.clone()));
            assert!(!reading_ok(&bad) && !word_ok(&bad), "the host leaves out what is not taken");
        }
    }

    #[test]
    fn values_out_of_range_are_refused() {
        let one = |set: &dyn Fn(&mut InspectCandidate)| {
            let mut c = cand(w("義"));
            set(&mut c);
            taken(answer(vec![InspectGroup { reading: w("ㄧˋ"), candidates: vec![c] }]))
        };
        assert!(one(&|_| {}));
        for v in 0..=u8::MAX {
            assert_eq!(one(&|c| c.source = v), v <= SRC_MAX);
            assert_eq!(one(&|c| c.context_match = v), v <= CTX_MAX);
        }
        for bit in 0..32 {
            assert_eq!(one(&|c| c.rule_flags = 1 << bit), 1 << bit <= RULE_DECAYED);
        }
        assert!(!one(&|c| c.rank = 0), "ranks start at 1");
        assert!(one(&|c| c.rank = u32::MAX) && one(&|c| c.last_used_day = i64::MIN));
        let numbers: [(f64, bool); 7] =
            [(f64::NAN, false), (f64::INFINITY, false), (f64::NEG_INFINITY, false), (f64::MAX, true), (f64::MIN, true), (-0.0, true), (f64::MIN_POSITIVE, true)];
        for (n, ok) in numbers {
            assert_eq!(one(&|c| c.base_score = n), ok);
            assert_eq!(one(&|c| c.effective_score = n), ok);
            assert_eq!(one(&|c| c.learned_weight = n), ok);
        }
        for code in 0..=u8::MAX {
            for learning_read in [false, true] {
                assert_eq!(taken(InspectReadingResult::failed(code, learning_read)), matches!(code, 0 | 2 | 3 | 4), "code {code}");
            }
        }
        let group = InspectGroup { reading: w("ㄧˋ"), candidates: vec![] };
        assert!(!taken(InspectReadingResult { code: FAILED, ..answer(vec![group]) }), "a failure has no words");
        assert!(!taken(InspectReadingResult { truncated: true, ..InspectReadingResult::failed(INVALID, true) }), "nor more of them");
    }

    /// A count of more than the message holds is refused before anything is allocated for it.
    #[test]
    fn counts_past_the_end_of_the_message_are_refused() {
        let r = answer(vec![InspectGroup { reading: w("ㄧˋ"), candidates: vec![cand(w("義"))] }]);
        let f = encode_server(1, &ServerMsg::InspectReadingResult(r)).unwrap();
        assert_eq!(f[6..8], T_INSPECT_READING_RESULT.to_le_bytes());
        let (groups, cands) = (HEADER_LEN + 3, HEADER_LEN + FIXED_ROOM + 4 + 4);
        assert_eq!((f[groups], f[cands]), (1, 1), "the counts are where this test looks for them");
        for at in [groups, cands] {
            for n in [0u16, 2, 16, 512, u16::MAX] {
                let mut g = f.clone();
                g[at..at + 2].copy_from_slice(&n.to_le_bytes());
                assert!(decode_server(&g).is_none(), "{n} at {at}");
            }
        }
    }

    #[test]
    fn what_is_asked_is_short_text_without_a_nul() {
        let taken = |query: &[u8], left_ctx: &[u8]| {
            let m = ClientMsg::InspectReading { query: query.to_vec(), left_ctx: left_ctx.to_vec() };
            let f = encode_client(1, &m).unwrap();
            assert_eq!(f[6..8], T_INSPECT_READING.to_le_bytes());
            decode_client(&f).is_some_and(|(_, got)| got == m)
        };
        assert!(taken("ㄧˋ".as_bytes(), b"") && taken("意義".as_bytes(), "有".as_bytes()));
        assert!(taken(&[b'a'; QUERY_MAX], &[b'a'; LEFT_MAX]));
        assert!(!taken(b"", b"") && !taken(b"", b"a"), "nothing to look for");
        assert!(!taken(&[b'a'; QUERY_MAX + 1], b"") && !taken(b"a", &[b'a'; LEFT_MAX + 1]));
        for bad in [&b"a\0"[..], b"\0", b"\xFF", b"\xE3\x84", b"\xED\xA0\x80"] {
            assert!(!taken(bad, b"") && !taken(b"a", bad));
        }
    }

    #[test]
    fn what_was_asked_and_found_is_zeroed() {
        let _w = Watch::new(&["善解輸入"]);
        let mark = || w("善解輸入");
        let found = || answer(vec![InspectGroup { reading: mark(), candidates: vec![cand(mark()), cand(mark())] }]);
        let m = Zeroed::new(ServerMsg::InspectReadingResult(found()));
        let f = Zeroed::new(encode_server(1, &m).unwrap());
        drop(m);
        let (_, back) = decode_server(&f).unwrap();
        drop(Zeroed::new(back));
        // Refused at the last field, with all the text read already.
        let mut bad = Zeroed::new(Vec::with_capacity(f.len() + 1));
        bad.extend_from_slice(&f);
        bad.push(0);
        let n = bad.len() as u32;
        bad[..4].copy_from_slice(&n.to_le_bytes());
        assert!(decode_server(&bad).is_none());
        let mut late = Zeroed::new(ServerMsg::InspectReadingResult(found()));
        if let ServerMsg::InspectReadingResult(r) = &mut *late {
            r.groups[0].candidates[1].learned_weight = f64::NAN;
        }
        assert!(decode_server(&Zeroed::new(encode_server(1, &late).unwrap())).is_none());
        let query = || "善解輸入".as_bytes().to_vec();
        let ask = Zeroed::new(ClientMsg::InspectReading { query: query(), left_ctx: query() });
        let f = Zeroed::new(encode_client(1, &ask).unwrap());
        drop(Zeroed::new(decode_client(&f).unwrap().1));
        drop((ask, f, late, bad));
        assert_eq!(freed::seen(), 0);
    }

    #[test]
    fn every_reading_keeps_the_same_number_of_words() {
        assert_eq!(words_each(&[]), CANDS_MAX);
        assert_eq!(words_each(&[512]), 512);
        assert_eq!(words_each(&[600]), 512);
        assert_eq!(words_each(&[600, 3]), 509, "a long one leaves the short one whole");
        assert_eq!(words_each(&[600; GROUPS_MAX]), 32);
        assert_eq!(words_each(&[1000, 1000, 10]), 251);
        for counts in [&[600, 3][..], &[600; 16], &[1000, 1000, 10], &[7; 16]] {
            let each = words_each(counts);
            let kept = |each: usize| counts.iter().map(|n| (*n).min(each)).sum::<usize>();
            assert!(kept(each) <= CANDS_MAX && (each == CANDS_MAX || kept(each + 1) > CANDS_MAX));
        }
    }

    #[test]
    fn every_number_has_a_label_of_its_own() {
        let mut seen: Vec<&str> = (0..=SRC_MAX).map(|s| source_label(s).unwrap()).collect();
        seen.extend((1..=CTX_MAX).map(|c| context_label(c).unwrap()));
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), usize::from(SRC_MAX) + 1 + usize::from(CTX_MAX));
        assert!(source_label(SRC_MAX + 1).is_none() && context_label(CTX_NONE).is_none() && context_label(CTX_MAX + 1).is_none());
        assert_eq!(RULE_LABELS.iter().fold(0, |m, (bit, _)| m | bit), RULES_MASK);
        assert_eq!(RULE_LABELS.iter().map(|(bit, _)| bit.count_ones()).sum::<u32>(), RULES_MASK.count_ones(), "once each");
    }

    /// One byte of the body for the two: the ones that were there before the third keep their meaning, and no other is taken.
    #[test]
    fn what_was_looked_at_is_one_byte() {
        for (b, want) in [(0, Some((false, false))), (1, Some((true, false))), (2, Some((false, true))), (3, None), (0xFF, None)] {
            let r = want.map(|(learning_read, learning_unavailable)| InspectReadingResult { learning_read, learning_unavailable, ..Default::default() });
            let mut f = encode_server(1, &ServerMsg::InspectReadingResult(r.clone().unwrap_or_default())).unwrap();
            assert!(r.is_none() || f[HEADER_LEN + 1] == b);
            f[HEADER_LEN + 1] = b;
            assert!(match (decode_server(&f), r) {
                (Some((_, ServerMsg::InspectReadingResult(got))), Some(r)) => got == r,
                (None, None) => true,
                _ => false,
            }, "{b}");
        }
    }
}
