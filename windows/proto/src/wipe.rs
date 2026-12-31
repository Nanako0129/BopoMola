//! Buffers that hold what the user typed, zeroed when they go away (docs/spec/windows-tip.md §5.5 item 9).
//!
//! `Zeroed<T>` overwrites its value on every way out of a scope: the end of it, an early return, a panic that unwinds. The messages themselves
//! (`Out`, `ClientMsg`) have no `Drop`, because the clients move fields out of them; the host wraps them instead.

use crate::inspect::{InspectCandidate, InspectReadingResult};
use crate::user_words::UserWords;
use crate::{ClientMsg, Out, PollResult, Polled, ServerMsg};
use std::ops::{Deref, DerefMut};

/// Overwrites the text a value holds. The numbers beside it stay as they are.
pub trait Wipe {
    fn wipe(&mut self);
}

/// Zeroes the whole allocation, the part behind `len` included (a shortened buffer still has its old end there), and leaves the vector empty.
fn wipe_vec<T: Copy>(v: &mut Vec<T>, zero: T) {
    v.clear();
    v.resize(v.capacity(), zero);
    std::hint::black_box(v.as_mut_slice());
    v.clear();
}

impl Wipe for Vec<u8> {
    fn wipe(&mut self) {
        wipe_vec(self, 0);
    }
}

impl Wipe for Vec<u16> {
    fn wipe(&mut self) {
        wipe_vec(self, 0);
    }
}

impl Wipe for Vec<char> {
    fn wipe(&mut self) {
        wipe_vec(self, '\0');
    }
}

impl Wipe for String {
    fn wipe(&mut self) {
        std::mem::take(self).into_bytes().wipe();
    }
}

impl Wipe for Out {
    fn wipe(&mut self) {
        self.commit.wipe();
        self.preedit.wipe();
        self.candidates.iter_mut().for_each(Wipe::wipe);
    }
}

impl Wipe for Polled {
    fn wipe(&mut self) {
        match &mut self.what {
            PollResult::Snapshot { out, .. } => out.wipe(),
            PollResult::Idle | PollResult::Running => {}
        }
    }
}

impl Wipe for UserWords {
    fn wipe(&mut self) {
        for w in &mut self.items {
            w.reading.wipe();
            w.word.wipe();
        }
    }
}

impl Wipe for InspectReadingResult {
    fn wipe(&mut self) {
        for g in &mut self.groups {
            g.reading.wipe();
            g.candidates.wipe();
        }
    }
}

impl Wipe for Vec<InspectCandidate> {
    fn wipe(&mut self) {
        self.iter_mut().for_each(Wipe::wipe);
    }
}

/// The numbers too: they say how often and when the user picked the word.
impl Wipe for InspectCandidate {
    fn wipe(&mut self) {
        self.word.wipe();
        (self.rank, self.source, self.rule_flags, self.context_match) = (0, 0, 0, 0);
        (self.base_score, self.effective_score, self.learned_weight, self.last_used_day) = (0.0, 0.0, 0.0, 0);
        std::hint::black_box(self);
    }
}

impl Wipe for ServerMsg {
    fn wipe(&mut self) {
        match self {
            Self::Out(o) => o.wipe(),
            Self::Polled(p) => p.wipe(),
            Self::UserWords(u) => u.wipe(),
            Self::InspectReadingResult(r) => r.wipe(),
            // The diagnostic export holds no typed text (R2), and an import answers with numbers.
            Self::Welcome { .. }
            | Self::Refuse { .. }
            | Self::NotReady
            | Self::Busy
            | Self::Config(_)
            | Self::Diag { .. }
            | Self::Cleared { .. }
            | Self::UserWordsDone { .. }
            | Self::ImportUserWordsResult(_) => {}
        }
    }
}

impl Wipe for ClientMsg {
    fn wipe(&mut self) {
        match self {
            Self::Hello { app_id, .. } | Self::SetApp { app_id, .. } => app_id.wipe(),
            Self::Key { left_context, .. } => left_context.wipe(),
            Self::InsertSymbol { symbol_utf16, .. } => symbol_utf16.wipe(),
            Self::ImportUserWords { data, .. } => data.wipe(),
            Self::InspectReading { query, left_ctx } => {
                query.wipe();
                left_ctx.wipe();
            }
            Self::Release { .. }
            | Self::Reset { .. }
            | Self::Poll { .. }
            | Self::GetConfig
            | Self::Pick { .. }
            | Self::SetAscii { .. }
            | Self::GetDiag
            | Self::ClearLearning
            | Self::Page { .. }
            | Self::MenuAction { .. }
            | Self::SetFullWidth { .. }
            | Self::ListUserWords { .. }
            | Self::RemoveUserWord { .. }
            | Self::DiscardUnreadable { .. }
            | Self::ClearUserWords => {}
        }
    }
}

/// A value whose text is zeroed when it is dropped. No `Debug` (R2).
#[derive(Clone, PartialEq)]
pub struct Zeroed<T: Wipe>(T);

impl<T: Wipe> Zeroed<T> {
    pub fn new(v: T) -> Self {
        Self(v)
    }

    /// The value itself; zeroing it is then the caller's.
    pub fn into_inner(mut self) -> T
    where
        T: Default,
    {
        std::mem::take(&mut self.0)
    }
}

impl<T: Wipe> From<T> for Zeroed<T> {
    fn from(v: T) -> Self {
        Self(v)
    }
}

impl<T: Wipe> Deref for Zeroed<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Wipe> DerefMut for Zeroed<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Wipe> Drop for Zeroed<T> {
    fn drop(&mut self) {
        self.0.wipe();
    }
}

/// The UTF-16 units of `s`, in one allocation: a growing one would leave its shorter copies behind.
pub fn utf16_of(s: &str) -> Vec<u16> {
    let mut v = Vec::with_capacity(s.encode_utf16().count());
    v.extend(s.encode_utf16());
    v
}

/// `s` as UTF-8 in one allocation with room for one byte more (a NUL); `None` when it is not well-formed UTF-16.
pub fn utf8_of(s: &[u16]) -> Option<Zeroed<Vec<u8>>> {
    // Three bytes hold what one unit stands for (four hold two).
    let mut v = Zeroed::new(Vec::with_capacity(s.len() * 3 + 1));
    let mut b = [0u8; 4];
    let whole = char::decode_utf16(s.iter().copied()).all(|c| c.is_ok_and(|c| {
        v.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
        true
    }));
    b.fill(0);
    std::hint::black_box(&b);
    whole.then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::{decode_client_as, to_wire, WireVer, OLD_WIRES};
    use crate::freed::{self, Watch};
    use crate::{encode_client, read_frame, Accept, HostSession, Key, MAX_LEN};

    #[test]
    fn a_dropped_buffer_is_zeroed_to_its_capacity() {
        let _w = Watch::new(&["善解"]);
        let long = Zeroed::new(utf16_of("前善解"));
        let mut short = utf8_of(&long).unwrap();
        short.truncate(3);
        drop(short);
        drop(Zeroed::new(utf16_of("善解")));
        // Long enough for a vector that is not counted first to grow.
        drop(Zeroed::new(utf16_of(&Zeroed::new(["善解", &"a".repeat(200)].concat()))));
        drop(Zeroed::new(std::hint::black_box("善解".chars().collect::<Vec<char>>())));
        drop(Zeroed::new(std::hint::black_box(String::from("善解"))));
        assert_eq!(freed::seen(), 0);
        // What is not wrapped is seen: the watch works. Text that nobody reads before its block is freed may never be written (on Windows the string's
        // was not); `black_box` reads it.
        drop(std::hint::black_box(utf16_of("善解")));
        drop(std::hint::black_box("善解".chars().collect::<Vec<char>>()));
        drop(std::hint::black_box(String::from("善解")));
        assert_eq!(freed::seen(), 3);
    }

    #[test]
    fn a_panic_zeroes_what_it_unwinds() {
        let _w = Watch::new(&["善解"]);
        let r = std::panic::catch_unwind(|| {
            let _b = Zeroed::new(utf16_of("善解"));
            std::panic::resume_unwind(Box::new(()));
        });
        assert!(r.is_err());
        assert_eq!(freed::seen(), 0);
    }

    const MARK: &str = "善解";

    fn mark() -> Vec<u16> {
        utf16_of(MARK)
    }

    /// An answer with the mark in every text of it.
    fn out() -> Out {
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: Vec::new(),
            preedit: mark(),
            cursor_utf16: 2,
            candidate_selected: 0,
            candidate_first: 0,
            candidate_total: 9,
            candidate_vertical: 1,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            // Over 64 bytes on the wire: a buffer that grows would have left a copy behind.
            candidates: (0..9).map(|_| mark()).collect(),
        }
    }

    fn words() -> ServerMsg {
        let one = || crate::user_words::UserWord { unfinished: false, reading: mark(), word: mark() };
        ServerMsg::UserWords(UserWords { items: (0..9).map(|_| one()).collect(), ..UserWords::default() })
    }

    fn polled(out: Out) -> ServerMsg {
        ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out } })
    }

    #[test]
    fn a_message_zeroes_every_text_it_holds() {
        let _w = Watch::new(&[MARK]);
        drop(Zeroed::new(ServerMsg::Out(Out { commit: mark(), ..out() })));
        drop(Zeroed::new(polled(out())));
        drop(Zeroed::new(words()));
        drop(Zeroed::new(ClientMsg::Hello { build_hash: 0, pid: 0, tid: 0, app_id: mark() }));
        drop(Zeroed::new(ClientMsg::Key { ctx: 1, key: Key { kind: 1, ch: 0, modifiers: 0 }, allow_learning: true, left_context: mark() }));
        drop(Zeroed::new(ClientMsg::SetApp { ctx: 1, app_id: mark() }));
        drop(Zeroed::new(ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: mark(), allow_learning: true }));
        drop(Zeroed::new(ClientMsg::InspectReading { query: MARK.as_bytes().to_vec(), left_ctx: MARK.as_bytes().to_vec() }));
        assert_eq!(freed::seen(), 0);
    }

    #[test]
    fn encoding_leaves_no_text_behind() {
        let _w = Watch::new(&[MARK]);
        for ver in [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20, WireVer::V21] {
            for m in [ServerMsg::Out(out()), ServerMsg::Out(Out { commit: mark(), ..out() }), polled(out())] {
                let m = Zeroed::new(m);
                let f = Zeroed::new(to_wire(ver, 1, &m).unwrap());
                assert!(!f.is_empty());
                drop(m);
                drop(f);
                assert_eq!(freed::seen(), 0, "{ver:?}");
            }
            // Longer than a message may be: nothing comes out, and what was written is zeroed.
            let long = Zeroed::new(ServerMsg::Out(Out { commit: MARK.encode_utf16().cycle().take(MAX_LEN).collect(), ..out() }));
            let before = freed::seen();
            assert!(to_wire(ver, 1, &long).is_none());
            assert_eq!(freed::seen(), before, "{ver:?}: too long");
        }
        // No old version has it.
        let m = Zeroed::new(words());
        drop(Zeroed::new(to_wire(WireVer::V21, 1, &m).unwrap()));
        drop(m);
        assert_eq!(freed::seen(), 0, "the words of the user");
        let key = Zeroed::new(ClientMsg::Key { ctx: 1, key: Key { kind: 1, ch: 0, modifiers: 0 }, allow_learning: true, left_context: MARK.encode_utf16().cycle().take(200).collect() });
        let before = freed::seen();
        drop(Zeroed::new(encode_client(1, &key).unwrap()));
        assert_eq!(freed::seen(), before);
    }

    /// The frame of `m` on a connection of `ver`, changed by `f`; its announced length follows.
    fn frame(ver: WireVer, m: ClientMsg, f: impl FnOnce(&mut Vec<u8>)) -> Zeroed<Vec<u8>> {
        let m = Zeroed::new(m);
        let mut b = Zeroed::new(encode_client(1, &m).unwrap());
        b[4..6].copy_from_slice(&ver.proto().to_le_bytes());
        b.reserve(8);
        f(&mut b);
        let n = b.len() as u32;
        b[..4].copy_from_slice(&n.to_le_bytes());
        b
    }

    #[test]
    fn a_message_that_is_not_taken_leaves_no_text_behind() {
        let key = |text: Vec<u16>| ClientMsg::Key { ctx: 1, key: Key { kind: 1, ch: 0, modifiers: 0 }, allow_learning: true, left_context: text };
        let hello = |text: Vec<u16>| ClientMsg::Hello { build_hash: 0, pid: 0, tid: 0, app_id: text };
        let symbol = |text: Vec<u16>| ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: text, allow_learning: true };
        let app = |text: Vec<u16>| ClientMsg::SetApp { ctx: 1, app_id: text };
        let control = || utf16_of("善解\n善解");
        for ver in [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20, WireVer::V21] {
            let mut bad = vec![
                ("a context with a control character", frame(ver, key(control()), |_| {})),
                ("a context and a byte too many", frame(ver, key(mark()), |b| b.push(0))),
                ("an app with a control character", frame(ver, hello(control()), |_| {})),
                ("an app and a byte too many", frame(ver, hello(mark()), |b| b.push(0))),
            ];
            if matches!(ver, WireVer::V19 | WireVer::V20 | WireVer::V21) {
                bad.push(("a symbol with a control character", frame(ver, symbol(control()), |_| {})));
                bad.push(("a symbol with a flag of 2", frame(ver, symbol(mark()), |b| *b.last_mut().unwrap() = 2)));
                bad.push(("a symbol and a byte too many", frame(ver, symbol(mark()), |b| b.push(0))));
            }
            if !ver.is_old() {
                bad.push(("the app of a context with a control character", frame(ver, app(control()), |_| {})));
                bad.push(("the app of a context and a byte too many", frame(ver, app(mark()), |b| b.push(0))));
                let file = || ClientMsg::ImportUserWords { format: 0, col_order: 0, dry_run: true, data: MARK.repeat(30_000).into_bytes().into() };
                bad.push(("a file and a byte too many", frame(ver, file(), |b| b.push(0))));
                bad.push(("a file with a flag of 2", frame(ver, file(), |b| b[crate::HEADER_LEN + 2] = 2)));
                let ask = |left: &[u8]| ClientMsg::InspectReading { query: MARK.as_bytes().to_vec(), left_ctx: left.to_vec() };
                bad.push(("a question and a byte too many", frame(ver, ask(MARK.as_bytes()), |b| b.push(0))));
                bad.push(("a question after a NUL", frame(ver, ask(b"\0"), |_| {})));
            }
            let _w = Watch::new(&[MARK]);
            for (what, f) in &bad {
                assert!(decode_client_as(ver, f).is_none(), "{ver:?}: {what}");
                assert_eq!(freed::seen(), 0, "{ver:?}: {what}");
            }
            // A second `Hello`, whole and well-formed.
            let mut s = HostSession::accepting(&OLD_WIRES);
            let f = frame(ver, hello(mark()), |_| {});
            let Accept::Msg(_, first) = s.accept(&f) else { panic!("the first Hello") };
            drop(Zeroed::new(first));
            assert!(matches!(s.accept(&f), Accept::Drop));
            assert_eq!(freed::seen(), 0, "{ver:?}: a second Hello");
        }
    }

    #[test]
    fn a_message_cut_off_part_way_is_zeroed() {
        let whole = frame(WireVer::V21, ClientMsg::Hello { build_hash: 0, pid: 0, tid: 0, app_id: mark() }, |b| b.extend_from_slice(&[0; 4]));
        let _w = Watch::new(&[MARK]);
        for cut in [0, 3, 4, 20, whole.len() - 4, whole.len()] {
            // A pipe that gives `cut` bytes and then breaks.
            let mut at = 0;
            let r = read_frame(13, |buf| {
                let n = buf.len().min(cut - at);
                buf[..n].copy_from_slice(&whole[at..at + n]);
                at += n;
                if n == buf.len() {
                    Ok(())
                } else {
                    Err((109, n))
                }
            })
            .map(Zeroed::new);
            match r {
                Ok(f) => assert!(cut == whole.len() && *f == *whole),
                Err(e) => assert_eq!(e, (109, cut)),
            }
            assert_eq!(freed::seen(), 0, "cut after {cut}");
        }
        // A length no message has: the caller's code, after the four bytes of it.
        assert_eq!(read_frame(13, |buf| { buf.fill(0xFF); Ok(()) }), Err((13, 4)));
    }

    #[test]
    fn utf8_of_refuses_lone_surrogates_and_leaves_nothing_behind() {
        let _w = Watch::new(&[MARK]);
        assert!(utf8_of(&[0xD800]).is_none());
        let mut broken = Zeroed::new(Vec::with_capacity(3));
        broken.extend(MARK.encode_utf16());
        broken.push(0xD800);
        assert!(utf8_of(&broken).is_none());
        drop(broken);
        assert_eq!(freed::seen(), 0, "what was converted before the lone surrogate is zeroed");
        assert!(utf8_of(&[]).is_some_and(|v| v.is_empty()));
        let faces = utf16_of(&"\u{1F600}".repeat(128));
        let v = utf8_of(&faces).unwrap();
        assert!(v.len() == 512 && v.capacity() > v.len(), "room for a NUL");
    }

    /// The conversion says what the standard library says, in the one allocation it starts with.
    #[test]
    fn utf8_of_agrees_with_the_standard_conversion() {
        use crate::tests::{Rng, Round};
        const SEED: u64 = 0x2FFD_72DB_D01A_DFB7;
        const UNITS: [u16; 9] = [0x41, 0x7F, 0x80, 0x7FF, 0x800, 0x4E00, 0xFFFF, 0xD83D, 0xDE00];
        let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
        let (mut whole, mut refused) = (0, 0);
        for i in 0..100_000 {
            at.1 = i;
            let mut s: Vec<u16> = Vec::new();
            for _ in 0..r.below(12) {
                match r.below(16) {
                    0 => s.push(r.next() as u16),
                    1 => s.push(UNITS[r.below(UNITS.len())]),
                    2..=5 => s.extend([0xD83D, 0xDE00]),
                    _ => s.push(UNITS[r.below(7)]),
                }
            }
            let got = utf8_of(&s);
            assert!(got.as_ref().map(|v| v.to_vec()) == String::from_utf16(&s).ok().map(String::into_bytes));
            match got {
                Some(v) => {
                    assert!(v.len() < v.capacity() && v.capacity() == s.len() * 3 + 1, "one allocation, with room for a NUL");
                    whole += 1;
                }
                None => refused += 1,
            }
        }
        assert!(whole > 20_000 && refused > 5_000, "{whole} whole, {refused} refused");
    }
}
