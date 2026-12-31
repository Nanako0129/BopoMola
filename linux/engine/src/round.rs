//! What one D-Bus call (or one timer tick) of an IBus engine object sends, gathered before any of it goes out (docs/spec/linux.md §4). One call
//! may bring several answers of the core: the keys kept while the models load are replayed in it, and the key that found them comes right behind.
//! Under Wayland's text-input-v3 a later commit string replaces an earlier one that the compositor has not finished with `done` yet, so two
//! `CommitText` in a row can lose the first. So the texts are joined here and go out as one, and of the screens only the last is drawn.
//!
//! In the library because the binary has no tests of its own (Cargo.toml). R2: no `Debug`, and every copy of the text made here is zeroed.

use crate::cjk_spacing::{self, LastCharKind};
use shanjie_win_proto::wipe::{Wipe, Zeroed};
use shanjie_win_proto::Out;

#[cfg(test)]
#[path = "../../../windows/proto/src/freed.rs"]
mod freed;

pub struct Round {
    commit: Zeroed<String>,
    last: Option<Zeroed<Out>>,
}

impl Default for Round {
    fn default() -> Self {
        Round { commit: Zeroed::new(String::new()), last: None }
    }
}

impl Round {
    /// Takes one answer in: its text goes behind the text so far, its screen replaces the one before it. `spacing_on` and `blocked` are of this
    /// answer, sampled before the privacy gate hears that the composition ended; `kind` moves on exactly as if the text had been sent by itself.
    pub fn absorb(&mut self, o: Out, spacing_on: bool, blocked: bool, kind: &mut LastCharKind) {
        let mut o = Zeroed::new(o);
        // Three bytes hold what one unit stands for (four hold two), so it does not grow.
        let mut plain = Zeroed::new(String::with_capacity(o.commit.len() * 3));
        plain.extend(char::decode_utf16(o.commit.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
        o.commit.wipe();
        if o.core_error || !spacing_on || blocked {
            *kind = LastCharKind::Unknown;
            self.push(&plain);
        } else if !plain.is_empty() {
            self.push(&Zeroed::new(cjk_spacing::apply_commit_str(&plain, true, false, kind)));
        }
        // Else nothing was sent: `kind` stays, so the timer's snapshots and an empty switch do not wipe `Han`.
        self.last = Some(o);
    }

    /// Text of the entry's own, already spaced: the letter or digit that `CjkSpacing` puts in with a space before it.
    pub fn push(&mut self, text: &str) {
        let need = self.commit.len() + text.len();
        if need > self.commit.capacity() {
            // Not left to `String`, which would give the shorter copy back unzeroed.
            let mut grown = Zeroed::new(String::with_capacity(need.max(self.commit.capacity() * 2)));
            grown.push_str(&self.commit);
            self.commit = grown;
        }
        self.commit.push_str(text);
    }

    pub fn is_empty(&self) -> bool {
        self.commit.is_empty() && self.last.is_none()
    }

    /// The text to send (empty: none) and the screen to draw (`None`: no answer came, what is shown stays), leaving the round empty. The `commit`
    /// of that `Out` is empty: it is in the text.
    pub fn take(&mut self) -> (Zeroed<String>, Option<Zeroed<Out>>) {
        let Round { commit, last } = std::mem::take(self);
        (commit, last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(commit: &str, preedit: &str) -> Out {
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: commit.encode_utf16().collect(),
            preedit: preedit.encode_utf16().collect(),
            cursor_utf16: 0,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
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
            candidates: Vec::new(),
        }
    }

    fn preedit(o: &Out) -> String {
        String::from_utf16(&o.preedit).unwrap()
    }

    #[test]
    fn commits_join_in_order_and_only_the_last_screen_stays() {
        let (mut r, mut kind) = (Round::default(), LastCharKind::Unknown);
        r.absorb(out("測試", "一"), false, false, &mut kind);
        r.absorb(out("", "二"), false, false, &mut kind);
        r.absorb(out("你好", "三"), false, false, &mut kind);
        let (commit, last) = r.take();
        assert_eq!(&*commit, "測試你好");
        let last = last.unwrap();
        assert_eq!(preedit(&last), "三");
        assert!(last.commit.is_empty(), "the text is handed out once");
    }

    #[test]
    fn spacing_is_the_same_as_one_by_one() {
        let (mut r, mut kind) = (Round::default(), LastCharKind::Unknown);
        for text in ["我用", "GPT", "寫"] {
            r.absorb(out(text, ""), true, false, &mut kind);
        }
        assert_eq!(&*r.take().0, "我用 GPT 寫");
        assert_eq!(kind, LastCharKind::Han);

        // Against sending each answer by itself, whatever comes in whatever order (fixed seed).
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut roll = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        const TEXTS: [&str; 9] = ["", "", "測試", "GPT", "3點", "a中", "，", " ", "\u{845B}\u{E0100}"];
        let (mut kind, mut alone) = (LastCharKind::Unknown, LastCharKind::Unknown);
        let mut spaced = 0;
        for _ in 0..2_000 {
            let mut want = String::new();
            for _ in 0..=roll(6) {
                let text = TEXTS[roll(TEXTS.len() as u64) as usize];
                let (spacing_on, blocked, core_error) = (roll(8) != 0, roll(8) == 0, roll(8) == 0);
                r.absorb(Out { core_error, ..out(text, "") }, spacing_on, blocked, &mut kind);
                want += &cjk_spacing::apply_commit_str(text, spacing_on, blocked || core_error, &mut alone);
                assert_eq!(kind, alone);
            }
            spaced += usize::from(want.contains(" 測") || want.contains(" G"));
            assert_eq!(*r.take().0, want);
        }
        assert!(spaced > 100, "the sequences do reach the spacing: {spaced}");
    }

    #[test]
    fn a_blocked_answer_in_the_middle_breaks_the_spacing() {
        let (mut r, mut kind) = (Round::default(), LastCharKind::Unknown);
        r.absorb(out("測試", ""), true, false, &mut kind);
        r.absorb(out("GPT", ""), true, true, &mut kind);
        assert_eq!(kind, LastCharKind::Unknown);
        r.absorb(out("測試", ""), true, false, &mut kind);
        assert_eq!(&*r.take().0, "測試GPT測試");
        assert_eq!(kind, LastCharKind::Han);
    }

    #[test]
    fn a_core_error_forgets_the_last_character() {
        for text in ["", "GPT"] {
            let (mut r, mut kind) = (Round::default(), LastCharKind::Han);
            r.absorb(Out { core_error: true, ..out(text, "") }, true, false, &mut kind);
            assert_eq!(kind, LastCharKind::Unknown);
            assert_eq!(&*r.take().0, text, "as the core gave it");
        }
    }

    #[test]
    fn an_empty_commit_keeps_the_last_character() {
        let (mut r, mut kind) = (Round::default(), LastCharKind::Han);
        r.absorb(out("", "測"), true, false, &mut kind);
        assert_eq!(kind, LastCharKind::Han);
        let (commit, last) = r.take();
        assert!(commit.is_empty() && last.is_some(), "nothing to send, a screen to draw");
    }

    #[test]
    fn rule_21_goes_out_with_the_commit() {
        let (mut r, mut kind) = (Round::default(), LastCharKind::Unknown);
        r.absorb(Out { handled: false, ..out("中", "") }, true, false, &mut kind);
        r.push(&cjk_spacing::spaced_ascii_str('a', false, &mut kind));
        let (commit, last) = r.take();
        assert_eq!(&*commit, "中 a");
        assert_eq!(kind, LastCharKind::Ascii);
        assert!(last.is_some());
        // The letter alone (English, nothing composed): there is text to send and no screen to draw.
        r.push(" a");
        assert!(!r.is_empty());
        let (commit, last) = r.take();
        assert!(&*commit == " a" && last.is_none());
    }

    #[test]
    fn take_leaves_nothing_behind() {
        let (mut r, mut kind) = (Round::default(), LastCharKind::Unknown);
        assert!(r.is_empty());
        r.absorb(out("測試", "測"), true, false, &mut kind);
        assert!(!r.is_empty());
        drop(r.take());
        assert!(r.is_empty());
        let (commit, last) = r.take();
        assert!(commit.is_empty() && last.is_none());
    }

    #[test]
    fn no_text_is_left_in_freed_memory() {
        let texts = ["測試", "GPT", "測試測試測試測試"];
        let answers: Vec<Out> = texts.iter().map(|t| Out { candidates: vec!["測試".encode_utf16().collect()], ..out(t, "測試") }).collect();
        let (mut r, mut kind) = (Round::default(), LastCharKind::Unknown);
        let watch = freed::Watch::new(&["測試", "GPT"]);
        for o in answers {
            r.absorb(o, true, false, &mut kind);
        }
        drop(r.take());
        // A round that is never sent.
        let last = Zeroed::new(String::from("測試"));
        r.push(&last);
        drop((r, last));
        assert_eq!(freed::seen(), 0);
        // The watch does see text that was not zeroed.
        drop(String::from("測試"));
        assert_eq!(freed::seen(), 1);
        drop(watch);
    }
}
