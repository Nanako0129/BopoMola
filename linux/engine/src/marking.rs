//! What the IBus and the fcitx5 entry keep while a word is marked and added (docs/spec/keys-and-composition.md §4.1.7, docs/spec/linux.md §3.1): the hint
//! beside the composition, and the Enter that is still down after it has added a word. Everything else is the core's; one per input context. Shared by path
//! with the fcitx5 client. With marking off no answer of the core has anything to say here, and nothing is shown and no key is held back.
//! R2: a hint is one of the fixed texts of `shanjie_win_proto::user_words`, never the word.

use shanjie_win_proto::user_words::{result_hint, MARKING_HINT};
use shanjie_win_proto::Out;

const XK_RETURN: u32 = 0xff0d;
const XK_KP_ENTER: u32 = 0xff8d;

/// X11 can repeat a held key as going up and down again, and nothing says that it repeats. The two come at the same millisecond or the next one; a finger
/// needs some tens of them.
const SAME_HOLD_MS: u64 = 15;
/// By the time they come here alone, on a machine where every program waits for its turn, the two can be tens of milliseconds apart. An Enter that was down
/// for so long that it may repeat (the X server starts after 660 ms unless told otherwise) gets more time. Should someone really let go of such a one and
/// press it again this soon, it only has to be pressed once more.
const MAY_REPEAT_MS: u64 = 200;
const SAME_LONG_HOLD_MS: u64 = 100;

fn is_enter(sym: u32) -> bool {
    matches!(sym, XK_RETURN | XK_KP_ENTER)
}

/// Shift, Control, Caps Lock, Meta, Alt, Super, Hyper, and AltGr.
fn is_modifier(sym: u32) -> bool {
    matches!(sym, 0xffe1..=0xffee | 0xfe03)
}

/// When a key went up or down, in milliseconds.
#[derive(Clone, Copy, Default)]
pub struct When {
    /// What the frontend says, on a clock of its own which starts over after 49 days. 0: it says nothing.
    pub told: u32,
    /// When it came here.
    pub seen: u64,
}

impl When {
    /// Whether the key that was pressed at `down` and went up at `up` is held all the same, and goes down now because it repeats. One clock is enough: what a
    /// machine that stood still delivers all at once may be a hold too, and an Enter that has to be pressed again does less harm than one that sends the text.
    fn repeats(self, down: When, up: When) -> bool {
        let told = self.told != 0 && up.told != 0;
        let within = if !told && up.seen.saturating_sub(down.seen) >= MAY_REPEAT_MS { SAME_LONG_HOLD_MS } else { SAME_HOLD_MS };
        told && u64::from(self.told.wrapping_sub(up.told)) < SAME_HOLD_MS || self.seen.saturating_sub(up.seen) < within
    }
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
    /// The Enter that was pressed last, until another key is pressed; since when; and when it went up (`None`: it is still down).
    enter: Option<u32>,
    down: When,
    up: Option<When>,
    /// How many times Enter was pressed; one that is held and repeats counts once. This says nothing about an Enter that dealt with no mark.
    presses: u64,
    /// The press that went to the core last.
    sent: u64,
    /// The press that dealt with a mark. Its repeats would send the text, and then start new lines in the app.
    done: Option<u64>,
}

impl Marks {
    /// A key went down, or is held and repeats. Whether it is eaten. `repeats`: the caller was told that it repeats.
    pub fn press(&mut self, sym: u32, repeats: bool, at: When) -> bool {
        if is_modifier(sym) {
            return false;
        }
        let same = self.enter == Some(sym) && (repeats || self.up.is_none_or(|up| at.repeats(self.down, up)));
        self.enter = is_enter(sym).then_some(sym);
        self.up = None;
        if is_enter(sym) && !same {
            self.presses += 1;
            self.down = at;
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

    /// A key went up. X11 can say so of one that is held: the press that follows tells.
    pub fn release(&mut self, sym: u32, at: When) {
        self.ups = true;
        if self.enter == Some(sym) {
            self.up = Some(at);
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

    /// The keys as someone presses them, with 120 ms from one to the next.
    #[derive(Default)]
    struct Keys {
        m: Marks,
        now: u64,
    }

    impl std::ops::Deref for Keys {
        type Target = Marks;
        fn deref(&self) -> &Marks {
            &self.m
        }
    }

    impl std::ops::DerefMut for Keys {
        fn deref_mut(&mut self) -> &mut Marks {
            &mut self.m
        }
    }

    impl Keys {
        fn at(&mut self) -> When {
            self.now += 120;
            When { told: 0, seen: self.now }
        }
        fn press(&mut self, sym: u32, repeats: bool) -> bool {
            let at = self.at();
            self.m.press(sym, repeats, at)
        }
        fn release(&mut self, sym: u32) {
            let at = self.at();
            self.m.release(sym, at);
        }
    }

    /// A key pressed, answered with `o` when it was not eaten. Whether it was eaten.
    fn key(m: &mut Keys, sym: u32, o: &Out) -> bool {
        let eaten = m.press(sym, false);
        if !eaten {
            m.sent();
            m.answer(o);
        }
        eaten
    }

    /// Something marked with Shift and Left, as the entries see it.
    fn marked() -> Keys {
        let mut m = Keys::default();
        assert!(!m.press(SHIFT, false) && !key(&mut m, LEFT, &out(true, 0)));
        m.release(LEFT);
        m.release(SHIFT);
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
                m.release(enter);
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
        let mut m = Keys::default();
        assert!(!key(&mut m, LEFT, &out(true, 0)) && !key(&mut m, XK_RETURN, &out(false, 1)));
        assert_eq!(m.hint(), "已加入自訂詞");
        assert!(!key(&mut m, XK_RETURN, &out(false, 0)));
    }

    /// An Enter that added a word, down for `held` ms, let go of at `up` and pressed at `down`. Whether that one is eaten.
    fn again_after(held: u64, up: When, down: When) -> bool {
        let mut m = marked();
        assert!(!m.m.press(XK_RETURN, false, When { seen: up.seen - held, ..up }));
        m.sent();
        m.answer(&out(false, 1));
        m.m.release(XK_RETURN, up);
        m.m.press(XK_RETURN, false, down)
    }

    fn again(up: When, down: When) -> bool {
        again_after(80, up, down)
    }

    fn at(told: u32, seen: u64) -> When {
        When { told, seen }
    }

    /// X11 can repeat a held key as going up and down, at the same millisecond (docs/spec/linux.md §3.1).
    #[test]
    fn a_key_that_repeats_as_going_up_and_down_is_held() {
        // The frontend says when, or only the time here is known.
        for told in [5_000, 0] {
            let mut m = marked();
            let now = |ms: u64| at(if told == 0 { 0 } else { told + ms as u32 }, 1_000 + ms);
            assert!(!m.m.press(XK_RETURN, false, now(0)));
            m.sent();
            m.answer(&out(false, 1));
            // Half a second, and then 33 ms from one to the next, for 20 s.
            for n in 0..600 {
                m.m.release(XK_RETURN, now(500 + 33 * n));
                assert!(m.m.press(XK_RETURN, false, now(500 + 33 * n + n % 3)), "{n}");
                assert_eq!(m.hint(), "已加入自訂詞");
            }
            // It goes up at last. The next one is another press, and so are its own repeats.
            m.m.release(XK_RETURN, now(20_400));
            assert!(!m.m.press(XK_RETURN, false, now(25_000)) && m.hint().is_empty());
            for n in 0..3 {
                m.m.release(XK_RETURN, now(25_500 + 33 * n));
                assert!(!m.m.press(XK_RETURN, false, now(25_500 + 33 * n)));
            }
        }
    }

    #[test]
    fn an_enter_pressed_twice_is_no_repeat() {
        for ms in [15, 30, 80, 10_000] {
            assert!(!again(at(0, 1_000), at(0, 1_000 + ms)), "{ms}");
            assert!(!again(at(7, 1_000), at(7 + ms as u32, 1_000 + ms)), "{ms}");
        }
        assert!(again(at(0, 1_000), at(0, 1_014)));
        // The frontend's clock counts by itself: the answer of the first one, say, was slow to come.
        assert!(again(at(7, 1_000), at(7 + 14, 1_900)) && !again(at(7, 1_000), at(7 + 15, 1_900)));
        // It starts over.
        assert!(again(at(u32::MAX, 1_000), at(3, 1_900)) && !again(at(u32::MAX, 1_000), at(30, 1_900)) && !again(at(8, 1_000), at(7, 1_900)));
        // It is known of only one of the two.
        assert!(!again(at(0, 1_000), at(3, 1_030)) && !again(at(3, 1_000), at(0, 1_030)) && !again(at(u32::MAX, 1_000), at(0, 1_030)));
    }

    /// IBus gives no time, and every program waits for its turn.
    #[test]
    fn a_hold_whose_two_parts_come_far_apart_is_held() {
        for (held, gap, eaten) in [(200, 99, true), (660, 60, true), (200, 100, false), (199, 15, false), (199, 14, true)] {
            assert_eq!(again_after(held, at(0, 1_000), at(0, 1_000 + gap)), eaten, "{held} {gap}");
            // The frontend knows better.
            assert_eq!(again_after(held, at(7, 1_000), at(7 + gap as u32, 1_000 + gap)), gap < 15, "{held} {gap}");
        }
        // It counts from the press that added the word, however often it has repeated.
        let mut m = marked();
        assert!(!m.m.press(XK_RETURN, false, at(0, 1_000)));
        m.sent();
        m.answer(&out(false, 1));
        for n in 0..50 {
            m.m.release(XK_RETURN, at(0, 1_500 + 90 * n));
            assert!(m.m.press(XK_RETURN, false, at(0, 1_560 + 90 * n)), "{n}");
        }
        // That of the next one is its own.
        m.m.release(XK_RETURN, at(0, 6_000));
        assert!(!m.m.press(XK_RETURN, false, at(0, 7_000)));
        m.sent();
        m.answer(&out(false, 1));
        m.m.release(XK_RETURN, at(0, 7_080));
        assert!(!m.m.press(XK_RETURN, false, at(0, 7_110)));
    }

    /// Pressed twice while the machine stood still: rather once too few than a text sent by a hold.
    #[test]
    fn what_comes_all_at_once_after_a_stall_is_held() {
        assert!(again(at(0, 1_000), at(0, 1_000)) && again(at(7, 1_000), at(107, 1_001)));
        // The next one goes through.
        let mut m = marked();
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
        for (up, down, eaten) in [(1_000, 1_000, true), (1_000, 1_001, true), (1_080, 1_280, false)] {
            m.m.release(XK_RETURN, at(0, up));
            assert_eq!(m.m.press(XK_RETURN, false, at(0, down)), eaten);
        }
    }

    /// Only after a result: an Enter that sent the text repeats in the app.
    #[test]
    fn with_no_result_an_enter_that_goes_up_and_down_is_the_apps() {
        for o in [out(false, 0), out(true, 0)] {
            let mut m = marked();
            for _ in 0..5 {
                assert!(!m.m.press(XK_RETURN, false, at(9, 1_000)));
                m.sent();
                m.answer(&o);
                m.m.release(XK_RETURN, at(9, 1_000));
            }
        }
    }

    #[test]
    fn a_repeat_may_be_told() {
        let mut m = marked();
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
        for _ in 0..3 {
            m.release(XK_RETURN);
            assert!(m.press(XK_RETURN, true));
        }
        m.release(XK_RETURN);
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
        // It repeats as going up and down, before the answer and after it.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        for _ in 0..3 {
            m.m.release(XK_RETURN, at(0, 1_000));
            assert!(!m.m.press(XK_RETURN, false, at(0, 1_000)) && !m.is_held());
        }
        m.answer(&out(false, 1));
        m.m.release(XK_RETURN, at(0, 1_033));
        assert!(m.is_held() && m.m.press(XK_RETURN, false, at(0, 1_033)));
        // Let go of and pressed again before the answer: that one is another press.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        m.release(XK_RETURN);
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
        m.release(XK_RETURN);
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
        m.release(XK_RETURN);
        assert!(!m.press(0x61, false) && m.hint().is_empty());
    }

    #[test]
    fn with_marking_off_there_is_nothing_to_show_or_to_eat() {
        let mut m = Keys::default();
        for sym in [LEFT, XK_RETURN, XK_RETURN, XK_KP_ENTER, SHIFT, 0x61, XK_RETURN] {
            assert!(!m.press(sym, true));
            m.sent();
            m.answer(&out(false, 0));
            assert!(m.hint().is_empty() && !m.press(sym, true));
            m.release(sym);
        }
    }
}
