import AppKit
import Carbon.HIToolbox
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Zhuyin straight from the keys in the fields that take a reading (docs/spec/macos-shell.md §9.3): every key of both layouts, held against the
/// spec's table and typed into the core; then a field that is really edited.
@MainActor
final class BopomofoInputTests: XCTestCase {
    /// The field editor of a text field, which says when it changed as one does to its field.
    @MainActor private final class Field: NSObject, NSTextViewDelegate {
        let editor = NSTextView(frame: NSRect(x: 0, y: 0, width: 300, height: 30))
        let undo = UndoManager()
        private(set) var changes = 0
        let layout: InputMode

        init(_ layout: InputMode = .standard, _ text: String = "", select: NSRange? = nil) {
            self.layout = layout
            super.init()
            editor.isFieldEditor = true
            editor.allowsUndo = true
            editor.delegate = self
            editor.string = text
            editor.setSelectedRange(select ?? NSRange(location: (text as NSString).length, length: 0))
        }
        func undoManager(for view: NSTextView) -> UndoManager? { undo }
        func textDidChange(_ notification: Notification) { changes += 1 }

        @discardableResult
        func press(_ code: Int, _ flags: NSEvent.ModifierFlags = []) -> Bool {
            BopomofoInput.type(Keys.event(UInt16(code), flags: flags), into: editor, layout: layout)
        }
        /// Each ASCII key of `keys`; the text after them.
        func type(_ keys: String, file: StaticString = #filePath, line: UInt = #line) -> String {
            for k in keys { XCTAssertTrue(press(Int(Keys.code(for: k))), "\(k)", file: file, line: line) }
            return editor.string
        }
        var caret: Int { editor.selectedRange().location }
    }

    private func shell(_ layout: InputMode) throws -> Shell {
        let shell = Shell(resources: try XCTUnwrap(TestData.resources()), panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(layout.rawValue), learningDirectory: nil,
                          dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        _ = shell.setEnglish(false)
        return shell
    }

    // MARK: the keys

    /// All 41 keys of both layouts, from the table of docs/spec/keys-and-composition.md §2.1.
    func testEveryKeyIsTheSymbolOfItsLayout() throws {
        XCTAssertEqual(Layouts.symbols.count, 37)
        XCTAssertEqual(Layouts.tones.count, 4)
        for layout in [InputMode.standard, .eten] {
            let table = try XCTUnwrap(BopomofoInput.table(for: layout))
            XCTAssertEqual(table.count, 41)
            for (symbol, standard, eten) in Layouts.symbols + Layouts.tones {
                let key = layout == .eten ? eten : standard
                XCTAssertEqual(table[key].map(String.init), symbol, "\(layout) \(key)")
                XCTAssertEqual(Field(layout).type(String(key)), symbol, "\(layout) \(key)")
            }
        }
    }

    /// The same keys typed into the core show the same symbols, and each tone key makes the core's first character of ㄇㄚ with that tone.
    func testTheCoreHasTheSameKeys() throws {
        let characters: [Character: String] = ["ˊ": "嘛", "ˇ": "馬", "ˋ": "罵", "˙": "嗎"]
        for layout in [InputMode.standard, .eten] {
            let c = Controller(try shell(layout))
            c.session.activate()
            let table = try XCTUnwrap(BopomofoInput.table(for: layout))
            for (key, symbol) in table {
                let character = characters[symbol]
                c.type((character == nil ? "" : layout == .eten ? "ma" : "a8") + String(key))
                XCTAssertEqual(c.client.marked, character ?? String(symbol), "\(layout) \(key)")
                c.press(Keys.esc)
                XCTAssertEqual(c.client.marked, "", "\(layout) \(key)")
            }
        }
    }

    func testDoublePinyinAndPinyinKeepTheirKeys() {
        XCTAssertEqual(InputMode.allCases.filter(BopomofoInput.isOffered), [.standard, .eten])
        for layout in [InputMode.flypy, .pinyin] {
            let f = Field(layout)
            for code in Array(KeyCaps.ansi.keys) + [49] { XCTAssertFalse(f.press(Int(code)), "\(layout) \(code)") }
            XCTAssertEqual(f.editor.string, "")
        }
    }

    // MARK: a field

    func testTheSpaceBetweenSyllablesComesByItself() {
        for (keys, text) in [("m,4vup", "ㄩㄝˋ ㄒㄧㄣ"), ("m,4 vup", "ㄩㄝˋ ㄒㄧㄣ"), ("vup m,4", "ㄒㄧㄣ ㄩㄝˋ"), ("vup  m,4", "ㄒㄧㄣ ㄩㄝˋ"), ("a87", "ㄇㄚ˙"),
                             ("su3a87", "ㄋㄧˇ ㄇㄚ˙"), ("c;65;3", "ㄏㄤˊ ㄓㄤˇ"), (" ", ""), ("  m,4  ", "ㄩㄝˋ "), ("m,44", "ㄩㄝˋˋ")] {
            XCTAssertEqual(Field().type(keys), text, keys)
        }
        XCTAssertEqual(Field(.eten).type("uw4ce9"), "ㄩㄝˋ ㄒㄧㄣ")
    }

    func testTheMiddleOfAFieldIsEdited() {
        // The caret is after ㄩㄝˋ.
        let f = Field(.standard, "ㄩㄝˋ ㄒㄧㄣ", select: NSRange(location: 3, length: 0))
        XCTAssertEqual(f.type("a"), "ㄩㄝˋ ㄇ ㄒㄧㄣ")
        XCTAssertEqual(f.caret, 5)
        XCTAssertEqual(f.type("8"), "ㄩㄝˋ ㄇㄚ ㄒㄧㄣ")
        // A selection is replaced: ㄒㄧㄥˊ of 行長.
        let g = Field(.standard, "ㄒㄧㄥˊ ㄓㄤˇ", select: NSRange(location: 0, length: 4))
        XCTAssertEqual(g.type("c;6"), "ㄏㄤˊ ㄓㄤˇ")
        XCTAssertEqual(g.caret, 3)
        // All of it, as Tab into a field selects it.
        let h = Field(.standard, "ㄩㄝˋ", select: NSRange(location: 0, length: 3))
        XCTAssertEqual(h.type("a87"), "ㄇㄚ˙")
        // A space over a selection at the beginning types nothing and takes nothing away.
        let i = Field(.standard, "ㄩㄝˋ", select: NSRange(location: 0, length: 3))
        XCTAssertEqual(i.type(" "), "ㄩㄝˋ")
    }

    /// Backspace is the field's own; what it takes away is the tone mark, for no space was put in after it.
    func testBackspaceAfterAToneTakesTheTone() {
        let f = Field()
        _ = f.type("m,4")
        XCTAssertFalse(f.press(kVK_Delete))
        f.editor.deleteBackward(nil)
        XCTAssertEqual(f.editor.string, "ㄩㄝ")
        XCTAssertEqual(f.type("3"), "ㄩㄝˇ")
    }

    func testTheFieldHearsOfEveryChangeAndCanUndoIt() {
        let f = Field()
        _ = f.type("m,[ ")
        XCTAssertEqual(f.changes, 3, "not of a key that types nothing")
        XCTAssertTrue(f.undo.canUndo)
        while f.undo.canUndo { f.undo.undo() }
        XCTAssertEqual(f.editor.string, "")
    }

    /// Keys that no reading has are used up, so the input method does not put 「 there.
    func testAnyOtherCharacterTypesNothing() {
        for (layout, others) in [(InputMode.standard, "[]\\'=`"), (.eten, "56[]\\`")] {
            let f = Field(layout, "ㄩ")
            XCTAssertEqual(f.type(others), "ㄩ", "\(layout)")
            XCTAssertEqual(f.changes, 0)
            // Between them every key of the main block: 41 of the layout and these.
            XCTAssertEqual(41 + others.count, KeyCaps.ansi.count)
        }
    }

    func testEditingKeysAndShortcutsAreTheFields() {
        let f = Field(.standard, "ㄩ")
        for code in [kVK_Return, kVK_ANSI_KeypadEnter, kVK_Escape, kVK_Tab, kVK_Delete, kVK_ForwardDelete, kVK_LeftArrow, kVK_RightArrow, kVK_UpArrow,
                     kVK_DownArrow, kVK_Home, kVK_End, kVK_ANSI_Keypad4, kVK_F5] {
            XCTAssertFalse(f.press(code), "\(code)")
        }
        for flags in [.command, .control, .option, .shift, [.command, .shift]] as [NSEvent.ModifierFlags] {
            for code in Array(KeyCaps.ansi.keys) + [49] { XCTAssertFalse(f.press(Int(code), flags), "\(code) \(flags)") }
        }
        XCTAssertFalse(BopomofoInput.type(Keys.event(UInt16(kVK_ANSI_M), type: .keyUp), into: f.editor, layout: .standard))
        XCTAssertEqual(f.editor.string, "ㄩ")
        XCTAssertTrue(f.press(kVK_ANSI_8, .capsLock), "Caps Lock is no modifier here")
        XCTAssertEqual(f.editor.string, "ㄩㄚ")
    }

    /// What was being composed when the keys were taken here stays as text, and the symbol comes after it.
    func testACompositionIsEnded() {
        let f = Field()
        f.editor.setMarkedText("月", selectedRange: NSRange(location: 1, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
        XCTAssertTrue(f.editor.hasMarkedText(), "premise")
        XCTAssertEqual(f.type("a"), "月ㄇ")
        XCTAssertFalse(f.editor.hasMarkedText())
    }
}
