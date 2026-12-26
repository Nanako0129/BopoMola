//! What the IBus and the fcitx5 entry keep while a word is marked and added (docs/spec/keys-and-composition.md §4.1.7, docs/spec/linux.md §3.1): the hint
//! beside the composition, and the Enter that is still down after it was to add a word. Everything else is the core's; one per input context. Shared by path
//! with the fcitx5 client. With marking off no answer of the core has anything to say here, and nothing is shown and no key is held back.
//! R2: a hint is one of the fixed texts of `shanjie_win_proto::user_words`, never the word.

use crate::keys;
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

/// With any of these held Enter adds nothing: the app has a use of its own for it, or the core leaves it to the app (Caps Lock).
const NOT_PLAIN: u32 = keys::IBUS_CONTROL_MASK
    | keys::IBUS_LOCK_MASK
    | keys::IBUS_MOD1_MASK
    | keys::IBUS_MOD4_MASK
    | keys::IBUS_MOD5_MASK
    | keys::IBUS_SUPER_MASK
    | keys::IBUS_HYPER_MASK
    | keys::IBUS_META_MASK;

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
    /// The key that went up last, and when, until a key is pressed. That press says whether it had.
    last_up: Option<(u32, When)>,
    /// The key that was pressed last, but for modifiers, since when, and whether it went up.
    key: u32,
    down: When,
    went_up: bool,
    /// `key` is an Enter that may add a word.
    enter: bool,
    /// It was pressed on a mark, as the screen shows it. It adds the word or does nothing, and nothing more while it is held: its repeats would send the text,
    /// and then start new lines in the app.
    dealt: bool,
}

impl Marks {
    /// A key went down, or is held and repeats. Whether it is eaten. `state`: with the modifier bits of IBus; `repeats`: the caller was told that it repeats.
    /// fcitx5 says that of every second press of a key in a window that takes presses alone (XIM), so by itself it counts for nothing.
    pub fn press(&mut self, sym: u32, state: u32, repeats: bool, at: When) -> bool {
        // X11 also says that a held key goes up, right before it goes down again, in a window that hears of no other key going up.
        let mut again = false;
        if let Some((key, up)) = self.last_up.take() {
            again = key == sym && (repeats || at.repeats(if key == self.key { self.down } else { up }, up));
            self.ups |= !again;
        }
        if is_modifier(sym) {
            return false;
        }
        let held = self.key == sym && (again || self.ups && !self.went_up);
        self.went_up = false;
        if !held {
            (self.key, self.down) = (sym, at);
        }
        if !(held && self.enter) {
            self.enter = is_enter(sym) && state & NOT_PLAIN == 0;
            self.dealt = false;
        }
        if self.dealt {
            return true;
        }
        self.look();
        if matches!(self.hint, Hint::Result(_)) {
            self.hint = Hint::None;
        }
        false
    }

    fn look(&mut self) {
        self.dealt |= self.enter && self.marking();
    }

    /// Whether `sym`, which was just pressed, is an Enter on a mark: whatever came of it, it is not the app's.
    pub fn dealt(&self, sym: u32) -> bool {
        self.dealt && self.key == sym
    }

    /// A key went up. X11 can say so of one that is held: the press that follows tells, and it follows at once.
    pub fn release(&mut self, sym: u32, at: When) {
        self.last_up = Some((sym, at));
        self.went_up |= self.key == sym;
    }

    /// The key that was pressed last goes to the core. A late answer, taken before that, may have brought a mark since it was pressed.
    pub fn sent(&mut self) {
        self.look();
    }

    /// What the core says, answer by answer in the order they were asked for. It starts nothing in the background after a result, so what comes by itself
    /// takes none away.
    pub fn answer(&mut self, o: &Out) {
        self.hint = match result_hint(o.user_word_result) {
            _ if o.user_word_marking => Hint::Marking,
            Some(text) => Hint::Result(text),
            None => Hint::None,
        };
    }

    /// The composition is gone, and its text sent: the engine is not there any more, say.
    pub fn ended(&mut self) {
        self.hint = Hint::None;
    }

    /// The focus went elsewhere, and a key may go up there.
    pub fn left(&mut self) {
        *self = Marks { ups: self.ups, ..Marks::default() };
    }

    /// Whether something is marked, as the screen shows it.
    pub fn marking(&self) -> bool {
        self.hint == Hint::Marking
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
            self.m.press(sym, 0, repeats, at)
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
        // X11 says that a key goes up while it is held, and only then: nothing is said when it is let go of. The frontend may say that it repeats, and always
        // does of the next press of the same key.
        for told in [false, true] {
            for first in [LEFT, 0xff08, XK_RETURN] {
                let (mut m, mut now) = (Marks::default(), 1_000);
                let mut hold = |m: &mut Marks, sym: u32, o: &Out, repeats: bool| {
                    now += 800;
                    let mut eaten = vec![m.press(sym, 0, repeats && told, at(0, now))];
                    for n in 0..20 {
                        if !eaten.last().unwrap() {
                            m.sent();
                            m.answer(o);
                        }
                        now += if n == 0 { 660 } else { 40 };
                        m.release(sym, at(0, now));
                        eaten.push(m.press(sym, 0, told, at(0, now + n % 2)));
                    }
                    eaten
                };
                assert!(hold(&mut m, first, &out(false, 0), false).iter().all(|e| !e), "nothing is marked");
                assert!(hold(&mut m, LEFT, &out(true, 0), first == LEFT).iter().all(|e| !e));
                let enter = hold(&mut m, XK_RETURN, &out(false, 1), false);
                assert!(!enter[0] && enter[1..].iter().all(|e| *e), "held on the mark: {enter:?}");
                assert!(!m.press(XK_RETURN, 0, told, at(0, 1_000_000)), "{first:#x}, told {told}: the next one sends the text");
            }
        }
        // Nor when the frontend takes every press after the first for a repeat, as it does where it sees none go up.
        let mut m = Keys::default();
        assert!(!key(&mut m, LEFT, &out(true, 0)) && !key(&mut m, XK_RETURN, &out(false, 1)));
        for _ in 0..3 {
            assert!(!m.press(XK_RETURN, true));
        }
    }

    /// An Enter that added a word, down for `held` ms, let go of at `up` and pressed at `down`. Whether that one is eaten.
    fn again_after(held: u64, up: When, down: When) -> bool {
        let mut m = marked();
        assert!(!m.m.press(XK_RETURN, 0, false, When { seen: up.seen - held, ..up }));
        m.sent();
        m.answer(&out(false, 1));
        m.m.release(XK_RETURN, up);
        m.m.press(XK_RETURN, 0, false, down)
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
            assert!(!m.m.press(XK_RETURN, 0, false, now(0)));
            m.sent();
            m.answer(&out(false, 1));
            // Half a second, and then 33 ms from one to the next, for 20 s.
            for n in 0..600 {
                m.m.release(XK_RETURN, now(500 + 33 * n));
                assert!(m.m.press(XK_RETURN, 0, false, now(500 + 33 * n + n % 3)), "{n}");
                assert_eq!(m.hint(), "已加入自訂詞");
            }
            // It goes up at last. The next one is another press, and so are its own repeats.
            m.m.release(XK_RETURN, now(20_400));
            assert!(!m.m.press(XK_RETURN, 0, false, now(25_000)) && m.hint().is_empty());
            for n in 0..3 {
                m.m.release(XK_RETURN, now(25_500 + 33 * n));
                assert!(!m.m.press(XK_RETURN, 0, false, now(25_500 + 33 * n)));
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
        assert!(!m.m.press(XK_RETURN, 0, false, at(0, 1_000)));
        m.sent();
        m.answer(&out(false, 1));
        for n in 0..50 {
            m.m.release(XK_RETURN, at(0, 1_500 + 90 * n));
            assert!(m.m.press(XK_RETURN, 0, false, at(0, 1_560 + 90 * n)), "{n}");
        }
        // That of the next one is its own.
        m.m.release(XK_RETURN, at(0, 6_000));
        assert!(!m.m.press(XK_RETURN, 0, false, at(0, 7_000)));
        m.sent();
        m.answer(&out(false, 1));
        m.m.release(XK_RETURN, at(0, 7_080));
        assert!(!m.m.press(XK_RETURN, 0, false, at(0, 7_110)));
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
            assert_eq!(m.m.press(XK_RETURN, 0, false, at(0, down)), eaten);
        }
    }

    /// An Enter that sent the text repeats in the app.
    #[test]
    fn with_nothing_marked_an_enter_that_goes_up_and_down_is_the_apps() {
        let mut m = marked();
        assert!(!key(&mut m, LEFT, &out(false, 0)));
        for _ in 0..5 {
            assert!(!m.m.press(XK_RETURN, 0, false, at(9, 1_000)) && !m.dealt(XK_RETURN));
            m.sent();
            m.answer(&out(false, 0));
            m.m.release(XK_RETURN, at(9, 1_000));
        }
    }

    /// The core had taken the mark back and nobody knew, or there is no core any more: the text is sent, and that is all this Enter does.
    #[test]
    fn whatever_comes_of_an_enter_on_a_mark_its_repeats_go_nowhere() {
        for gone in [true, false] {
            let mut m = marked();
            assert!(!m.press(XK_RETURN, false) && m.dealt(XK_RETURN));
            if gone {
                m.ended();
            } else {
                m.sent();
                m.answer(&out(false, 0));
            }
            assert!(m.hint().is_empty() && m.dealt(XK_RETURN) && m.press(XK_RETURN, false) && m.press(XK_RETURN, true));
            // The one key only: neither another one, nor a modifier that is pressed while it is held.
            const CONTROL: u32 = 0xffe3;
            assert!(!m.press(CONTROL, false) && !m.dealt(CONTROL) && m.press(XK_RETURN, false));
            m.release(XK_RETURN);
            assert!(!m.press(XK_RETURN, false) && !m.dealt(XK_RETURN));
        }
    }

    /// These the core leaves to the app, with the mark as it is.
    #[test]
    fn an_enter_with_other_modifiers_than_shift_adds_nothing() {
        for bit in 0..32 {
            let state = 1 << bit;
            let mut m = marked();
            let at = m.at();
            assert!(!m.m.press(XK_RETURN, state, false, at));
            let adds = state & NOT_PLAIN == 0;
            assert_eq!((m.dealt(XK_RETURN), m.press(XK_RETURN, false)), (adds, adds), "{state:#x}");
            // It is the core that says what a key does (`add_marked`): with nothing but Shift.
            let k = keys::map_key(XK_RETURN, 28, state, false);
            assert_eq!(k.is_some_and(|k| k.modifiers & !keys::MOD_SHIFT == 0), adds && state != keys::IBUS_RELEASE_MASK, "{state:#x}");
        }
        // Held since it added the word, and now with Control.
        let mut m = marked();
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)));
        let at = m.at();
        assert!(m.m.press(XK_RETURN, keys::IBUS_CONTROL_MASK, false, at));
        // Held with Control, which is let go of: from then on it adds the word, once.
        const CONTROL: u32 = 0xffe3;
        let mut m = marked();
        m.press(CONTROL, false);
        for _ in 0..2 {
            let at = m.at();
            assert!(!m.m.press(XK_RETURN, keys::IBUS_CONTROL_MASK, false, at) && !m.dealt(XK_RETURN));
        }
        m.release(CONTROL);
        assert!(!key(&mut m, XK_RETURN, &out(false, 1)) && key(&mut m, XK_RETURN, &out(false, 0)));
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

    /// The fcitx5 client gets the answers some keys later.
    #[test]
    fn an_enter_whose_answer_is_late_is_held_from_the_start() {
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        assert!(m.press(XK_RETURN, false) && m.hint() == MARKING_HINT);
        m.answer(&out(false, 1));
        assert!(m.press(XK_RETURN, false) && m.hint() == "已加入自訂詞");
        // Let go of and pressed again before the answer: that is another press, on what the screen still shows as marked.
        let mut m = marked();
        assert!(!m.press(XK_RETURN, false));
        m.sent();
        m.release(XK_RETURN);
        assert!(!m.press(XK_RETURN, false) && m.dealt(XK_RETURN));
        m.answer(&out(false, 1));
        assert!(m.press(XK_RETURN, false));
        m.release(XK_RETURN);
        assert!(!m.press(XK_RETURN, false) && !m.dealt(XK_RETURN));
        // The answer that brings the mark comes while an Enter is held that could not be sent before it: the repeat which finds it there adds the word.
        let mut m = marked();
        m.answer(&out(false, 0));
        assert!(!m.press(XK_RETURN, false) && !m.dealt(XK_RETURN) && !m.press(XK_RETURN, false));
        m.answer(&out(true, 0));
        m.sent();
        assert!(m.dealt(XK_RETURN) && m.press(XK_RETURN, false));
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
