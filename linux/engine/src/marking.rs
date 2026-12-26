//! What the IBus and the fcitx5 entry keep while a word is marked and added (docs/spec/keys-and-composition.md §4.1.7, docs/spec/linux.md §3.1): the hint
//! beside the composition, and the Enter that is still down after it has added a word. Everything else is the core's; one per input context. Shared by path
//! with the fcitx5 client. With marking off no answer of the core has anything to say here, and nothing is shown and no key is held back.
//! R2: a hint is one of the fixed texts of `shanjie_win_proto::user_words`, never the word.

use shanjie_win_proto::user_words::{result_hint, MARKING_HINT};
use shanjie_win_proto::Out;

const XK_RETURN: u32 = 0xff0d;
const XK_KP_ENTER: u32 = 0xff8d;

fn is_enter(sym: u32) -> bool {
    matches!(sym, XK_RETURN | XK_KP_ENTER)
}

/// Shift, Control, Caps Lock, Meta, Alt, Super, Hyper, and AltGr.
fn is_modifier(sym: u32) -> bool {
    matches!(sym, 0xffe1..=0xffee | 0xfe03)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Hint {
    #[default]
    None,
    Marking,
    /// What came of the last Enter on a mark.
    Result(&'static str),
}

#[derive(Default)]
pub struct Marks {
    hint: Hint,
    /// Whether this context tells of the keys that go up. Without that nobody could say when an Enter is not held any more, and all of them would be eaten.
    ups: bool,
    /// The Enter that was pressed last, until another key is pressed, and whether it is still down.
    enter: Option<u32>,
    down: bool,
    /// How many times Enter was pressed; one that is held and repeats counts once.
    presses: u64,
    /// The press that went to the core last.
    sent: u64,
    /// The press that dealt with a mark. Its repeats would send the text, and then start new lines in the app.
    done: Option<u64>,
}

impl Marks {
    /// A key went down, or is held and repeats. Whether it is eaten. `repeats`: the caller was told that it repeats.
    pub fn press(&mut self, sym: u32, repeats: bool) -> bool {
        if is_modifier(sym) {
            return false;
        }
        let same = self.enter == Some(sym) && (self.down || repeats);
        self.enter = is_enter(sym).then_some(sym);
        self.down = is_enter(sym);
        if is_enter(sym) && !same {
            self.presses += 1;
        }
        if self.is_held() {
            return true;
        }
        if matches!(self.hint, Hint::Result(_)) {
            self.hint = Hint::None;
        }
        false
    }

    /// The key that was pressed last is an Enter that has dealt with a mark, still held. A caller that takes a late answer before it sends the key asks again.
    pub fn is_held(&self) -> bool {
        self.enter.is_some() && self.done == Some(self.presses)
    }

    /// `repeats`: the caller was told that the key is still held (X11 can repeat it as going up and down).
    pub fn release(&mut self, sym: u32, repeats: bool) {
        self.ups = true;
        if self.enter == Some(sym) && !repeats {
            self.down = false;
        }
    }

    /// The key that was pressed last goes to the core.
    pub fn sent(&mut self) {
        if self.enter.is_some() {
            self.sent = self.presses;
        }
    }

    /// What the core says, answer by answer in the order they were asked for. It starts nothing in the background after a result, so what comes by itself
    /// takes none away.
    pub fn answer(&mut self, o: &Out) {
        self.hint = match result_hint(o.user_word_result) {
            _ if o.user_word_marking => Hint::Marking,
            Some(text) => Hint::Result(text),
            None => Hint::None,
        };
        if o.user_word_result != 0 && self.ups {
            self.done = Some(self.sent);
        }
    }

    /// The composition is gone.
    pub fn ended(&mut self) {
        self.hint = Hint::None;
    }

    /// The focus went elsewhere, and a key may go up there.
    pub fn left(&mut self) {
        *self = Marks { ups: self.ups, ..Marks::default() };
    }

    /// What to show beside the composition; empty: nothing.
    pub fn hint(&self) -> &'static str {
        match self.hint {
            Hint::None => "",
            Hint::Marking => MARKING_HINT,
            Hint::Result(text) => text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: u32 = 0xffe1;
    const LEFT: u32 = 0xff51;

    fn out(marking: bool, result: u8) -> Out {
        Out {
            config_gen: 1,
            ran: true,
            core_error: false,
            took_over: false,
            handled: true,
            pending: false,
            pred_pending: false,
            full_width: false,
            commit: vec![],
            preedit: vec![0x5B57; 2],
            cursor_utf16: 0,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 2,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: marking,
            user_word_result: result,
            candidates: vec![],
        }
    }

    /// A key pressed, answered with `o` when it was not eaten. Whether it was eaten.
    fn key(m: &mut Marks, sym: u32, o: &Out) -> bool {
        let eaten = m.press(sym, false);
        if !eaten {
            m.sent();
            m.answer(o);
        }
        eaten
    }

    /// Something marked with Shift and Left, as the entries see it.
    fn marked() -> Marks {
        let mut m = Marks::default();
        assert!(!m.press(SHIFT, false) && !key(&mut m, LEFT, &out(true, 0)));
        m.release(LEFT, false);
        m.release(SHIFT, false);
        assert_eq!(m.hint(), "Enter：加入自訂詞");
        m
    }

    #[test]
    fn an_enter_that_added_a_word_does_nothing_more_until_it_goes_up() {
        for enter in [XK_RETURN, XK_KP_ENTER] {
            for result in 1..=7 {
                let mut m = marked();
                assert!(!key(&mut m, enter, &out(false, result)));
                let said = m.hint();
                assert!(said == result_hint(result).unwrap() && !said.is_empty());
                for _ in 0..5 {
                    assert!(key(&mut m, enter, &out(false, 0)), "held");
                    assert!(!m.press(SHIFT, false) && m.hint() == said, "neither it nor Shift takes the hint away");
                }
                m.release(enter, false);
                assert_eq!(m.hint(), said, "nor does letting go");
                // This one sends the text, and goes on in the app while it is held.
                assert!(!key(&mut m, enter, &out(false, 0)) && m.hint().is_empty());
                assert!(!key(&mut m, enter, &out(false, 0)));
            }
        }
    }

    #[test]
    fn only_that_enter_is_held_back() {
        // Without a mark.
        let mut m = marked();
        assert!(!key(&mut m, LEFT, &out(false, 0)) && m.hint().is_empty());
        assert!(!key(&mut m, XK_RETURN, &out(false, 0)) && !key(&mut m, XK_RETURN, &out(false, 0)));
        // The other Enter, and any key pressed in between.
        for other in [XK_KP_ENTER, LEFT, 0x61] {
            let mut m = marked();
            assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
            assert!(!key(&mut m, other, &out(false, 0)), "{other:#x}");
            assert!(!key(&mut m, XK_RETURN, &out(false, 0)));
        }
        // The focus was elsewhere, where it went up.
        let mut m = marked();
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
        m.left();
        assert!(m.hint().is_empty() && !key(&mut m, XK_RETURN, &out(false, 0)));
        // It is known again that keys go up.
        assert!(!key(&mut m, LEFT, &out(true, 0)) && !key(&mut m, XK_RETURN, &out(false, 1)) && key(&mut m, XK_RETURN, &out(false, 0)));
    }

    /// Nobody would let the Enter through again.
    #[test]
    fn a_context_that_never_tells_of_a_key_going_up_has_no_enter_eaten() {
        let mut m = Marks::default();
        assert!(!key(&mut m, LEFT, &out(true, 0)) && !key(&mut m, XK_RETURN, &out(false, 1)));
        assert_eq!(m.hint(), "已加入自訂詞");
        assert!(!key(&mut m, XK_RETURN, &out(false, 0)));
    }

    /// X11 can repeat a key as going up and down. Told that it repeats, it is the same press; not told, it is a new one (docs/spec/linux.md §8).
    #[test]
    fn a_key_that_repeats_as_going_up_and_down_needs_to_be_told() {
        for (up, down) in [(true, true), (false, true)] {
            let mut m = marked();
            assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
            for _ in 0..3 {
                m.release(XK_RETURN, up);
                assert!(m.press(XK_RETURN, down));
            }
            m.release(XK_RETURN, false);
            assert!(!m.press(XK_RETURN, false));
        }
        let mut m = marked();
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
        m.release(XK_RETURN, false);
        assert!(!m.press(XK_RETURN, false));
        // Another key was pressed: what repeats now is not the Enter of the mark.
        let mut m = marked();
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)) && !key(&mut m, LEFT, &out(false, 0)));
        assert!(!m.press(XK_RETURN, true));
    }

    /// The fcitx5 client sends an Enter and gets the answer some keys later.
    #[test]
    fn a_late_result_belongs_to_the_press_that_was_sent() {
        // Still held: the answer comes while a repeat is looked at, which is not to be sent any more.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        assert!(!m.press(XK_RETURN, false) && !m.press(XK_RETURN, false) && !m.is_held());
        m.answer(&out(false, 1));
        assert!(m.is_held() && m.press(XK_RETURN, false) && m.hint() == "已加入自訂詞");
        // Let go of and pressed again before the answer: that one is another press.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        m.release(XK_RETURN, false);
        assert!(!m.press(XK_RETURN, false));
        m.answer(&out(false, 1));
        assert!(!m.is_held() && !m.press(XK_RETURN, false));
        // Another key at hand.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        assert!(!m.press(LEFT, false));
        m.answer(&out(false, 1));
        assert!(!m.is_held());
        // Let go of before the answer, and pressed after it.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        m.release(XK_RETURN, false);
        m.answer(&out(false, 1));
        assert!(!m.press(XK_RETURN, false));
    }

    #[test]
    fn the_hint_goes_with_the_mark_and_with_the_composition() {
        let mut m = marked();
        m.answer(&out(false, 0));
        assert_eq!(m.hint(), "", "the settings turned it off, say");
        let mut m = marked();
        m.ended();
        assert_eq!(m.hint(), "");
    }

    #[test]
    fn the_next_key_takes_a_result_away_and_leaves_a_mark() {
        // One that the core is never asked about, such as Alt with a letter.
        let mut m = marked();
        assert!(!m.press(0x61, false) && m.hint() == MARKING_HINT);
        assert!(!key(&mut m, XK_RETURN, &out(false, 3)));
        assert_eq!(m.hint(), "只能加入 2 到 8 個中文字");
        m.release(XK_RETURN, false);
        assert!(!m.press(0x61, false) && m.hint().is_empty());
    }

    #[test]
    fn with_marking_off_there_is_nothing_to_show_or_to_eat() {
        let mut m = Marks::default();
        for sym in [LEFT, XK_RETURN, XK_RETURN, XK_KP_ENTER, SHIFT, 0x61, XK_RETURN] {
            assert!(!m.press(sym, true));
            m.sent();
            m.answer(&out(false, 0));
            assert!(m.hint().is_empty() && !m.press(sym, true));
            m.release(sym, true);
        }
    }
}
