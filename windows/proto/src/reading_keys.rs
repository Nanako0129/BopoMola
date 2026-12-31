//! Typing a reading into a text field of the settings window with the keys of the keyboard layout, without the input method (docs/spec/windows-tip.md §7).
//! Pure, and shared by the shells: which key it is, and what is in the field, the shell finds out.
//!
//! The tables are those of `core/src/engine.rs` (`SYMBOLS`, `KEYS_*`, `TONE_KEYS_*`). This crate does not link the core; the settings app does, and its tests
//! hold the two against each other key by key.

const SYMBOLS: &str = "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦ";
const TONE_MARKS: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];
const STANDARD: Keys = Keys { symbols: "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-", tones: ['6', '3', '4', '7'] };
const ETEN: Keys = Keys { symbols: "bpmfdtnlvkhg7c,./j;'sexuaorwiqzy890-=", tones: ['2', '3', '4', '1'] };

struct Keys {
    symbols: &'static str,
    tones: [char; 4],
}

/// The keys of `Settings::layout`. Double Pinyin (2) and Hanyu Pinyin (3) have none: their keys are not those of Zhuyin symbols.
const fn keys(layout: u8) -> Option<Keys> {
    match layout {
        0 => Some(STANDARD),
        1 => Some(ETEN),
        _ => None,
    }
}

/// Whether readings can be typed this way in `layout`.
pub const fn offered(layout: u8) -> bool {
    keys(layout).is_some()
}

/// What a key does to the field.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Press {
    /// It is not one of ours and goes its usual way.
    Pass,
    /// It is taken, and changes nothing.
    Nothing,
    /// `symbol` replaces the selection, after a space when there is one between the syllables to be put in; the caret goes behind it.
    Insert { space: bool, symbol: char },
}

/// `key`: the cap of the pressed key on a US keyboard, pressed without Shift, Ctrl, Alt or the Windows key. `before`: the character before the selection.
///
/// A symbol after a tone mark begins the next syllable, so the space between the two comes by itself; whoever types that space gets only the one. A tone
/// mark does not bring it: Backspace right after it takes back the mark alone. What no reading has in it is taken, so that it goes neither into the field
/// nor to an input method.
pub fn press(layout: u8, key: char, before: Option<char>) -> Press {
    let Some(keys) = keys(layout) else { return Press::Pass };
    if key == ' ' {
        return if matches!(before, None | Some(' ')) { Press::Nothing } else { Press::Insert { space: false, symbol: ' ' } };
    }
    if !key.is_ascii_graphic() {
        return Press::Pass;
    }
    if let Some(symbol) = keys.symbols.chars().position(|k| k == key).and_then(|i| SYMBOLS.chars().nth(i)) {
        return Press::Insert { space: before.is_some_and(|c| TONE_MARKS.contains(&c)), symbol };
    }
    match keys.tones.iter().position(|k| *k == key) {
        Some(i) => Press::Insert { space: false, symbol: TONE_MARKS[i] },
        None => Press::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A text field, as the shells drive it.
    #[derive(Default)]
    struct Field {
        text: Vec<char>,
        /// Where the selection begins, and how long it is.
        at: usize,
        selected: usize,
    }

    impl Field {
        fn with(text: &str, at: usize, selected: usize) -> Field {
            Field { text: text.chars().collect(), at, selected }
        }

        fn key(&mut self, layout: u8, key: char) -> Press {
            let p = press(layout, key, self.at.checked_sub(1).map(|i| self.text[i]));
            if let Press::Insert { space, symbol } = p {
                let new = space.then_some(' ').into_iter().chain([symbol]);
                self.text.splice(self.at..self.at + self.selected, new);
                (self.at, self.selected) = (self.at + 1 + usize::from(space), 0);
            }
            p
        }

        fn type_all(mut self, layout: u8, keys: &str) -> Field {
            for k in keys.chars() {
                self.key(layout, k);
            }
            self
        }

        fn backspace(&mut self) {
            self.at -= 1;
            self.text.remove(self.at);
        }

        fn text(&self) -> String {
            self.text.iter().collect()
        }
    }

    fn typed(layout: u8, keys: &str) -> String {
        Field::default().type_all(layout, keys).text()
    }

    #[test]
    fn each_layout_has_every_symbol_and_tone_once() {
        assert_eq!(SYMBOLS.chars().count(), 37);
        for layout in [0, 1] {
            let k = keys(layout).unwrap();
            let mut all: Vec<char> = k.symbols.chars().chain(k.tones).collect();
            assert_eq!(all.len(), 41);
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), 41, "no key does two things in layout {layout}");
        }
    }

    #[test]
    fn the_space_between_syllables_comes_by_itself() {
        for (keys, want) in [
            ("m,4vup", "ㄩㄝˋ ㄒㄧㄣ"),
            ("m,4 vup", "ㄩㄝˋ ㄒㄧㄣ"),
            ("m,4  vup", "ㄩㄝˋ ㄒㄧㄣ"),
            ("vup m,4", "ㄒㄧㄣ ㄩㄝˋ"),
            ("a87", "ㄇㄚ˙"),
            ("up6c;6", "ㄧㄣˊ ㄏㄤˊ"),
            (" m,4", "ㄩㄝˋ"),
            ("vup  ", "ㄒㄧㄣ "),
        ] {
            assert_eq!(typed(0, keys), want, "{keys}");
        }
        // The same two on the Eten layout.
        assert_eq!(typed(1, "uw4ce9"), "ㄩㄝˋ ㄒㄧㄣ");
        assert_eq!(typed(1, "uw4 ce9"), "ㄩㄝˋ ㄒㄧㄣ");
    }

    #[test]
    fn a_tone_mark_is_taken_back_alone() {
        let mut f = Field::default().type_all(0, "m,4");
        assert_eq!(f.text(), "ㄩㄝˋ", "and nothing after it");
        f.backspace();
        assert_eq!(f.type_all(0, "6vup").text(), "ㄩㄝˊ ㄒㄧㄣ");
    }

    #[test]
    fn it_types_at_the_caret_and_over_the_selection() {
        // ㄒㄧㄥˊ ㄓㄤˇ: the first syllable is typed anew.
        assert_eq!(Field::with("ㄒㄧㄥˊ ㄓㄤˇ", 0, 4).type_all(0, "c;6").text(), "ㄏㄤˊ ㄓㄤˇ");
        let f = Field::with("ㄩㄝˋ ㄒㄧㄣ", 3, 0).type_all(0, "u");
        assert_eq!((f.text().as_str(), f.at), ("ㄩㄝˋ ㄧ ㄒㄧㄣ", 5), "right after a tone mark in the middle");
        let f = Field::with("ㄩㄝˋ ㄒㄧㄣ", 4, 1).type_all(0, "r");
        assert_eq!((f.text().as_str(), f.at), ("ㄩㄝˋ ㄐㄧㄣ", 5));
        assert_eq!(Field::with("ㄩㄝˋ ㄒㄧㄣ", 0, 7).type_all(0, "a87").text(), "ㄇㄚ˙");
        assert_eq!(Field::with("ㄩㄝˋ", 2, 1).type_all(0, "6").text(), "ㄩㄝˊ");
    }

    #[test]
    fn a_space_only_ends_a_syllable() {
        assert_eq!(press(0, ' ', None), Press::Nothing);
        assert_eq!(press(0, ' ', Some(' ')), Press::Nothing);
        for before in ['ㄣ', 'ˋ', 'a'] {
            assert_eq!(press(1, ' ', Some(before)), Press::Insert { space: false, symbol: ' ' });
        }
    }

    #[test]
    fn what_no_reading_has_in_it_is_taken_and_nothing_else_is() {
        for (layout, idle) in [(0, "[]\\'=`"), (1, "[]\\56`")] {
            assert!(offered(layout));
            for key in (0..=0x17Fu32).chain([0x3105, 0xFF0C]).filter_map(char::from_u32) {
                let p = press(layout, key, None);
                match key {
                    ' ' => assert_eq!(p, Press::Nothing),
                    '!'..='~' if idle.contains(key) || !matches!(key, 'a'..='z' | '0'..='9' | ',' | '.' | '/' | ';' | '\'' | '-' | '=') => {
                        assert_eq!(p, Press::Nothing, "{key} in layout {layout}")
                    }
                    '!'..='~' => assert!(matches!(p, Press::Insert { space: false, .. }), "{key} in layout {layout}"),
                    _ => assert_eq!(p, Press::Pass, "U+{:04X} in layout {layout}", key as u32),
                }
            }
        }
    }

    #[test]
    fn the_pinyin_layouts_keep_their_keys() {
        for layout in 2..=u8::MAX {
            assert!(!offered(layout));
            for key in ' '..='~' {
                assert_eq!(press(layout, key, Some('ˋ')), Press::Pass);
            }
        }
    }
}
