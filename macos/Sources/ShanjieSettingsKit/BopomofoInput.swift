import AppKit

/// The main block of the keyboard: virtual key code to the unshifted ASCII keycap, whatever layout the system has chosen. The input method reads its
/// keys with the same table (`KeyMap`).
public enum KeyCaps {
    public static let ansi: [UInt16: Character] = [
        0: "a", 11: "b", 8: "c", 2: "d", 14: "e", 3: "f", 5: "g", 4: "h", 34: "i", 38: "j",
        40: "k", 37: "l", 46: "m", 45: "n", 31: "o", 35: "p", 12: "q", 15: "r", 1: "s", 17: "t",
        32: "u", 9: "v", 13: "w", 7: "x", 16: "y", 6: "z",
        29: "0", 18: "1", 19: "2", 20: "3", 21: "4", 23: "5", 22: "6", 26: "7", 28: "8", 25: "9",
        50: "`", 27: "-", 24: "=", 33: "[", 30: "]", 42: "\\", 41: ";", 39: "'", 43: ",", 47: ".",
        44: "/",
    ]
    static let space: UInt16 = 49
}

/// Zhuyin symbols straight from the keys, for the fields that take a reading (docs/spec/macos-shell.md §9.3). Through the input method such a field
/// cannot be filled: a tone key makes a character of the syllable. The tables are the core's (core/src/engine.rs `SYMBOLS`, `KEYS_STANDARD`,
/// `KEYS_ETEN`, `TONE_KEYS_*`); `BopomofoInputTests` types every key into the core too.
public enum BopomofoInput {
    static let symbols = Array("ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦ")
    static let tones: [Character] = ["ˊ", "ˇ", "ˋ", "˙"]
    private static let standard = table("1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-", tones: "6347")
    private static let eten = table("bpmfdtnlvkhg7c,./j;'sexuaorwiqzy890-=", tones: "2341")

    private static func table(_ keys: String, tones toneKeys: String) -> [Character: Character] {
        Dictionary(uniqueKeysWithValues: Array(zip(keys, symbols)) + Array(zip(toneKeys, tones)))
    }

    /// Keycap to symbol or tone mark; `nil` for the layouts whose keys are letters of a romanization.
    static func table(for layout: InputMode) -> [Character: Character]? {
        switch layout {
        case .standard: standard
        case .eten: eten
        case .flypy, .pinyin: nil
        }
    }

    public static func isOffered(in layout: InputMode) -> Bool { table(for: layout) != nil }

    /// The keycap, when the key types something without a modifier; `nil`: not a key of these fields (editing keys, shortcuts, the keypad).
    static func keycap(_ keyCode: UInt16, _ flags: NSEvent.ModifierFlags) -> Character? {
        guard flags.isDisjoint(with: [.command, .control, .option, .shift]) else { return nil }
        return keyCode == KeyCaps.space ? " " : KeyCaps.ansi[keyCode]
    }

    /// What the key puts in after `before`; empty: nothing, and the key is used up. A symbol after a tone mark starts the next syllable, so the space
    /// between them comes by itself; a space typed there too is not doubled.
    static func insertion(for key: Character, after before: String, in table: [Character: Character]) -> String {
        if key == " " { return before.isEmpty || before.hasSuffix(" ") ? "" : " " }
        guard let symbol = table[key] else { return "" }
        let next = !tones.contains(symbol) && before.last.map(tones.contains) == true
        return (next ? " " : "") + String(symbol)
    }

    /// Types `event` into the field `editor` edits. False: the event is not for here, and goes on to the input method or the field.
    @MainActor
    public static func type(_ event: NSEvent, into editor: NSTextView, layout: InputMode) -> Bool {
        guard event.type == .keyDown, let table = table(for: layout), let key = keycap(event.keyCode, event.modifierFlags) else { return false }
        if editor.hasMarkedText() {  // begun with the input method before the keys were taken here: it stays as text
            editor.inputContext?.discardMarkedText()
            editor.unmarkText()
        }
        let range = editor.selectedRange()
        let text = insertion(for: key, after: (editor.string as NSString).substring(to: range.location), in: table)
        guard !text.isEmpty, editor.shouldChangeText(in: range, replacementString: text) else { return true }
        editor.textStorage?.replaceCharacters(in: range, with: NSAttributedString(string: text, attributes: editor.typingAttributes))
        editor.didChangeText()
        editor.setSelectedRange(NSRange(location: range.location + (text as NSString).length, length: 0))
        editor.scrollRangeToVisible(editor.selectedRange())
        return true
    }
}
