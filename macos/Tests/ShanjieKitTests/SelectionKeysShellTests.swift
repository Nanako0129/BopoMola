import AppKit
import Carbon.HIToolbox
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// 選字鍵 (docs/spec/keys-and-composition.md §4.1.6, docs/spec/macos-shell.md §9.3): the preference, its default, the settings window, every
/// engine the shell sets up, and the labels the panel is told to draw. Which key picks what is the core's (core/tests/engine_selection_keys.rs);
/// here a letter must do what the digit under the same label does.
@MainActor
final class SelectionKeysShellTests: XCTestCase {
    private var resources: URL!
    private let tab = UInt16(kVK_Tab)

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ store: MemoryCandidateOrientationStore, packBuilder: PackBuilder = ImmediatePackBuilder()) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
              quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: store,
              rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
              appProfileStore: MemoryAppProfileStore(), packBuilder: packBuilder, spacingStore: MemorySpacingStore())
    }

    private func controller(_ store: MemoryCandidateOrientationStore) -> Controller {
        let c = Controller(makeShell(store))
        c.session.activate()
        return c
    }

    /// ㄕˋ and Space open the window; then `key` is typed. Whether it picked cell `slot` (0 is the first).
    private func picks(_ c: Controller, opening keys: String = "g4 ", _ key: String, slot: Int) -> Bool {
        c.type(keys)
        XCTAssertTrue(c.panel.visible)
        XCTAssertEqual(c.panel.selected, 0)
        let want = c.panel.items[slot]
        c.type(key)
        let picked = c.client.marked == want && c.panel.selected == -1
        for _ in 0..<4 where !c.client.marked.isEmpty { c.press(Keys.esc) }
        XCTAssertEqual(c.client.marked, "")
        return picked
    }

    func testDefaultIsTheDigitsThenTheLettersPickBesideThem() {
        let store = MemoryCandidateOrientationStore()
        let c = controller(store)
        let model = SettingsModel(shell: c.session.shell)
        XCTAssertEqual(model.selectionKeys, .digits)
        XCTAssertNil(store.selectionKeys, "an untouched setting writes nothing")
        XCTAssertEqual(SelectionKeys(stored: "bogus"), .digits, "an unknown stored value is the digits")
        c.type("g4 ")
        XCTAssertEqual(c.panel.keys, 0)
        c.press(Keys.esc)
        c.press(Keys.esc)
        XCTAssertTrue(picks(c, "2", slot: 1))
        XCTAssertFalse(picks(c, "s", slot: 1), "a letter types Zhuyin")

        model.setSelectionKeys(.asdf)
        XCTAssertEqual(store.selectionKeys, "asdf")
        XCTAssertEqual(model.selectionKeys, .asdf)
        c.type("g4 ")
        XCTAssertEqual(c.panel.keys, 1, "the panel is told to draw the letters")
        c.press(Keys.esc)
        XCTAssertEqual(c.session.shell.shownKeys, 0, "nothing is labelled once the window closed")
        c.press(Keys.esc)
        for (slot, letter) in "asdfghjkl".enumerated() {
            XCTAssertTrue(picks(c, String(letter), slot: slot), "\(letter)")
            XCTAssertTrue(picks(c, String(slot + 1), slot: slot), "the digit \(slot + 1) still picks")
        }

        model.setSelectionKeys(.digits)
        XCTAssertEqual(store.selectionKeys, "digits")
        XCTAssertFalse(picks(c, "s", slot: 1))
    }

    /// Removing the call from `Shell.setUp` fails here: at the start and after a pack build in the background. A layout
    /// switch keeps the engine and the setting with it.
    func testEveryEngineBuildReceivesIt() {
        let store = MemoryCandidateOrientationStore(selectionKeys: "asdf")
        let builder = HeldPackBuilder()
        let shell = makeShell(store, packBuilder: builder)
        let model = SettingsModel(shell: shell)
        XCTAssertEqual(model.selectionKeys, .asdf, "a saved value is read")
        let c = Controller(shell)
        c.session.activate()
        XCTAssertTrue(picks(c, "s", slot: 1), "the first engine")

        weak var before = shell.engine
        model.selectLayout(.eten)
        XCTAssertTrue(shell.engine === before, "switched in place")
        XCTAssertTrue(picks(c, opening: "ne3 ", "s", slot: 1), "in the ETen layout")
        model.selectLayout(.pinyin)
        model.selectLayout(.standard)
        XCTAssertTrue(picks(c, "s", slot: 1), "back in the standard layout, through one that does not use it")

        before = shell.engine
        shell.setQuotePack(true)
        builder.complete()
        XCTAssertTrue(shell.engine !== before, "no swap")
        XCTAssertTrue(picks(c, "s", slot: 1), "the engine built in the background")

        XCTAssertTrue(picks(controller(store), "s", slot: 1), "and a new shell")
    }

    /// The row not entered is not labelled and its letters type; entered, each letter is the digit of the same cell.
    func testThePredictionRowIsLabelledOnceEntered() {
        for vertical in [false, true] {
            let letters = controller(MemoryCandidateOrientationStore(vertical, selectionKeys: "asdf"))
            let digits = controller(MemoryCandidateOrientationStore(vertical))
            for c in [letters, digits] {
                c.type("s")
                XCTAssertTrue(c.panel.visible)
                XCTAssertEqual([c.panel.selected, c.panel.keys], [-1, 0], "vertical \(vertical): the row as it appears")
                c.press(tab)
                XCTAssertEqual(c.panel.selected, 0)
            }
            XCTAssertEqual(letters.panel.keys, 1, "vertical \(vertical): entered")
            XCTAssertEqual(digits.panel.keys, 0)
            XCTAssertEqual(letters.panel.items, digits.panel.items)
            let third = letters.panel.items[2]
            letters.type("d")
            digits.type("3")
            XCTAssertEqual(letters.client.marked, third, "vertical \(vertical)")
            XCTAssertEqual(letters.client.marked, digits.client.marked)
            XCTAssertEqual(letters.panel.items, digits.panel.items)
        }
    }

    /// The letters pick from the moment the setting changes, so an open window must not go on showing the other labels.
    func testChangingItRelabelsAnOpenWindowAndTouchesNothingElse() {
        let c = controller(MemoryCandidateOrientationStore())
        let model = SettingsModel(shell: c.session.shell)
        func shows() -> Int { c.panel.glassTints.count }
        c.type("g4 ")
        let items = c.panel.items, marked = c.client.marked
        var before = shows()
        model.setSelectionKeys(.asdf)
        XCTAssertEqual(c.panel.keys, 1)
        XCTAssertEqual(shows(), before + 1)
        XCTAssertEqual(c.panel.items, items, "the window stays")
        XCTAssertEqual(c.panel.selected, 0)
        XCTAssertEqual(c.client.marked, marked)
        before = shows()
        model.setSelectionKeys(.asdf)
        XCTAssertEqual(shows(), before, "the same labels: nothing to draw")
        c.type("s")
        XCTAssertEqual(c.client.marked, items[1])

        // Nothing numbered on screen: the client and the panel are left alone.
        before = shows()
        let calls = c.client.calls.count
        model.setSelectionKeys(.digits)
        model.setSelectionKeys(.asdf)
        XCTAssertEqual(shows(), before)
        XCTAssertEqual(c.client.calls.count, calls)
    }

    /// Double Pinyin and Hanyu Pinyin: greyed, the value kept, the list labelled 1-9 and the letters typed.
    func testGreyedInDoublePinyinAndHanyuPinyinWithTheValueKept() {
        let store = MemoryCandidateOrientationStore(selectionKeys: "asdf")
        let c = controller(store)
        let model = SettingsModel(shell: c.session.shell)
        XCTAssertTrue(model.selectionKeysEnabled)
        for (layout, keys, first) in [(InputMode.flypy, "nihk", "你好"), (.pinyin, "nihao", "你好")] {
            model.selectLayout(layout)
            XCTAssertFalse(model.selectionKeysEnabled, "\(layout)")
            XCTAssertEqual(model.selectionKeys, .asdf, "\(layout): the value is kept")
            XCTAssertEqual(store.selectionKeys, "asdf")
            c.type(keys)
            XCTAssertEqual(c.panel.items.first, first, "\(layout): h and k are typed, they pick nothing")
            XCTAssertEqual(c.panel.selected, 0)
            XCTAssertEqual(c.panel.keys, 0, "\(layout)")
            c.press(Keys.esc)
            c.press(Keys.esc)
        }
        model.selectLayout(.eten)
        XCTAssertTrue(model.selectionKeysEnabled)
    }

    /// The reason it is greyed is in the text beside it, and so is what it costs.
    func testTheSettingsTextNamesTheKeysAndTheLayoutsThatDoNotUseThem() {
        XCTAssertEqual(SelectionKeys.allCases.map(SettingsModel.selectionKeysLabel), ["1 2 3 4 5 6 7 8 9", "A S D F G H J K L"])
        for part in ["A S D F G H J K L", "數字鍵照樣能選", "不能直接接著打注音", "雙拼與漢語拼音不使用此設定"] {
            XCTAssertTrue(SettingsModel.selectionKeysNote.contains(part), part)
        }
    }
}
