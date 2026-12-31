import AppKit
import Carbon.HIToolbox
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Acceptance 4 (docs/spec/macos-shell.md §11): fake clients driving the shell through the
/// real C core and the real LM. No engine is ever faked.
@MainActor
final class ShellTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(secure: Bool = false, store: LayoutStore = MemoryLayoutStore(), english: EnglishStore = MemoryEnglishStore(overwrite: true),
                           spacing: Bool? = nil, hint: ShiftHintPanel? = nil, simplified: SimplifiedOutputStore = MemorySimplifiedOutputStore()) -> Shell {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { secure }, layoutStore: store, learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: english, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(spacing), shiftHint: hint, simplifiedOutputStore: simplified)
        XCTAssertNotNil(shell.engine)
        return shell
    }

    // MARK: fake client

    func testTypeNihaoThenEnterCommits() {
        let c = Controller(makeShell())
        c.session.activate()
        XCTAssertEqual(c.type("su3cl3"), Array(repeating: true, count: 6))
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertEqual(c.client.calls.last, .mark("你好", cursor: 2, underlined: true))
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.calls.filter { if case .insert = $0 { true } else { false } }, [.insert("你好")])
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertFalse(c.panel.visible)
    }

    /// docs/spec/keys-and-composition.md §7.1: Shift+Enter commits what is shown and passes the key on, so the app gets its line
    /// break (rules 12b, 19a); Enter with an unfinished syllable commits it as shown (12a).
    func testShiftEnterCommitsThenPassesTheKeyOn() {
        let c = Controller(makeShell(english: MemoryEnglishStore(false)))  // saved off: with it on the 1 may show as a digit
        c.session.activate()
        c.type("su3cl3")
        XCTAssertFalse(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
        c.type("1")
        XCTAssertEqual(c.client.marked, "ㄅ")
        XCTAssertFalse(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, "你好ㄅ")
        c.type("su3a")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "你好ㄅ你ㄇ")
    }

    func testCompositionBoundaryNavigationRightAndPreference() {
        let store = MemoryLayoutStore()
        let shell = makeShell(store: store, english: MemoryEnglishStore(false))
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        let right = UInt16(kVK_RightArrow)
        c.session.activate()
        XCTAssertFalse(model.compositionBoundaryNavigation)
        XCTAssertNil(store.compositionBoundaryNavigation)
        XCTAssertFalse(c.press(right), "empty composition passes through")
        c.type("su3cl3")
        XCTAssertTrue(c.press(right), "off preserves the old boundary")
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(c.client.marked, "你好")
        model.setCompositionBoundaryNavigation(true)
        XCTAssertEqual(store.compositionBoundaryNavigation, true)
        XCTAssertTrue(SettingsModel(shell: makeShell(store: store)).compositionBoundaryNavigation)
        XCTAssertFalse(c.press(right), "outward arrow commits and passes on")
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertFalse(c.panel.visible)
        model.setCompositionBoundaryNavigation(false)
        XCTAssertEqual(store.compositionBoundaryNavigation, false)
        c.type("su3cl3")
        XCTAssertTrue(c.press(right), "off preserves the old boundary")
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertFalse(SettingsModel(shell: makeShell(store: store)).compositionBoundaryNavigation)
    }

    func testCompositionBoundaryNavigationLeftPreservesWholeText() {
        let shell = makeShell(english: MemoryEnglishStore(false))
        SettingsModel(shell: shell).setCompositionBoundaryNavigation(true)
        let c = Controller(shell)
        let left = UInt16(kVK_LeftArrow)
        c.client.before = "甲😀"
        c.session.activate()
        c.type("su3cl3")
        XCTAssertTrue(c.press(left))
        XCTAssertTrue(c.press(left))
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(c.client.marked, "你好")
        // The fake normally reports the end of the document, even when marked.
        c.client.selectedOverride = NSRange(location: 3, length: 0)
        c.client.onInsertText = { [weak client = c.client] _ in client?.selectedOverride = nil }
        XCTAssertFalse(c.press(left))
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertEqual(c.client.caretMoves, [3], "UTF-16 start, not the end of the commit")
        XCTAssertFalse(c.panel.visible)
    }

    func testCompositionBoundaryNavigationLeftUnsupportedClient() {
        for hasRange in [false, true] {
            let shell = makeShell(english: MemoryEnglishStore(false))
            SettingsModel(shell: shell).setCompositionBoundaryNavigation(true)
            let c = Controller(shell)
            c.session.activate()
            c.type("su3cl3")
            XCTAssertTrue(c.press(UInt16(kVK_Home)))
            c.client.selectedOverride = NSRange(location: 0, length: 0)
            c.client.acceptsCaretMove = false
            c.client.onInsertText = { [weak client = c.client] _ in client?.selectedOverride = nil }
            if !hasRange { c.client.markedOverride = NSRange(location: NSNotFound, length: 0) }
            XCTAssertTrue(c.press(UInt16(kVK_LeftArrow)))
            XCTAssertEqual(c.client.text, hasRange ? "你好" : "")
            XCTAssertEqual(c.client.marked, hasRange ? "" : "你好")
            XCTAssertEqual(c.client.caretMoves, hasRange ? [0] : [])
        }
    }

    func testCompositionBoundaryNavigationDoesNotStealOtherKeys() {
        let shell = makeShell(english: MemoryEnglishStore(false))
        SettingsModel(shell: shell).setCompositionBoundaryNavigation(true)
        let c = Controller(shell)
        let right = UInt16(kVK_RightArrow)
        c.session.activate()
        c.type("su3cl3")
        XCTAssertTrue(c.press(UInt16(kVK_Home)))
        XCTAssertTrue(c.press(right))
        XCTAssertTrue(c.press(right))
        XCTAssertTrue(c.press(right, flags: .shift))
        XCTAssertEqual(c.client.text, "")
        XCTAssertTrue(c.press(UInt16(kVK_DownArrow)))
        XCTAssertTrue(c.press(right), "candidate navigation still wins")
        XCTAssertEqual(c.client.text, "")
        XCTAssertTrue(c.press(Keys.esc))
        c.type("1")
        XCTAssertTrue(c.press(right), "unfinished syllable does not commit")
        XCTAssertEqual(c.client.text, "")
    }

    func testCompositionBoundaryNavigationIgnoresHeldArrowAndMarking() {
        let shell = makeShell(english: MemoryEnglishStore(false))
        let model = SettingsModel(shell: shell)
        model.setCompositionBoundaryNavigation(true)
        model.setUserWordMarking(true)
        let c = Controller(shell)
        let right = UInt16(kVK_RightArrow)
        c.session.activate()
        c.type("su3cl3")
        XCTAssertTrue(c.session.handle(Keys.event(right, repeated: true)))
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertTrue(c.press(UInt16(kVK_Home)))
        XCTAssertTrue(c.press(right, flags: .shift))
        XCTAssertTrue(c.press(right, flags: .shift))
        XCTAssertTrue(c.press(right, flags: .shift))
        XCTAssertTrue(shell.marking)
        XCTAssertTrue(c.press(right), "first bare arrow only leaves selection")
        XCTAssertFalse(shell.marking)
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertFalse(c.press(right), "next fresh outward arrow commits")
        XCTAssertEqual(c.client.text, "你好")
    }

    func testCompositionBoundaryNavigationKeepsFocusedPrediction() {
        let shell = makeShell(english: MemoryEnglishStore(false))
        SettingsModel(shell: shell).setCompositionBoundaryNavigation(true)
        let c = Controller(shell)
        c.session.activate()
        c.type("su3")
        XCTAssertTrue(c.panel.visible)
        XCTAssertEqual(c.panel.selected, -1)
        XCTAssertTrue(c.press(UInt16(kVK_Tab)))
        XCTAssertGreaterThanOrEqual(c.panel.selected, 0)
        XCTAssertTrue(c.press(UInt16(kVK_RightArrow)))
        XCTAssertEqual(c.client.text, "")
        XCTAssertFalse(c.client.marked.isEmpty)
    }

    func testShiftEnterCommitOnlyConsumesTheKeyWhenTextIsCommitted() throws {
        let store = MemoryLayoutStore()
        let shell = makeShell(store: store, english: MemoryEnglishStore(false))
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertFalse(model.shiftEnterCommitOnly)
        XCTAssertNil(store.shiftEnterCommitOnly)

        model.setShiftEnterCommitOnly(true)
        XCTAssertTrue(model.shiftEnterCommitOnly)
        XCTAssertEqual(store.shiftEnterCommitOnly, true)
        XCTAssertFalse(c.press(Keys.enter, flags: .shift), "an empty composition still passes the key on")

        c.type("su3 ")
        XCTAssertTrue(c.panel.visible)
        let candidate = try XCTUnwrap(c.panel.items.first)
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, "", "Shift+Enter still chooses a candidate")
        XCTAssertEqual(c.client.marked, candidate)

        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, candidate)
        c.type("1")
        XCTAssertTrue(c.press(UInt16(kVK_ANSI_KeypadEnter), flags: [.shift, .numericPad]), "keypad Enter follows the same rule")
        XCTAssertEqual(c.client.text, candidate + "ㄅ")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertFalse(c.press(Keys.enter, flags: .shift))

        model.setShiftEnterCommitOnly(false)
        c.type("su3")
        let marked = c.client.marked
        XCTAssertFalse(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, candidate + "ㄅ" + marked)
    }

    func testShiftEnterCommitOnlyRestoresPreferenceAndPreservesShortcuts() {
        let store = MemoryLayoutStore()
        store.shiftEnterCommitOnly = true
        let c = Controller(makeShell(store: store, english: MemoryEnglishStore(false)))
        c.session.activate()
        c.type("su3cl3")
        for modifier: NSEvent.ModifierFlags in [.command, .control, .option, .capsLock] {
            XCTAssertFalse(c.press(Keys.enter, flags: [.shift, modifier]))
            XCTAssertEqual(c.client.marked, "你好")
            XCTAssertEqual(c.client.text, "")
        }
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertFalse(c.press(Keys.enter, flags: .shift))
    }

    func testShiftEnterCommitOnlyPreservesRawPinyinInput() {
        for (layout, keys) in [("flypy", "nihk"), ("pinyin", "women")] {
            let store = MemoryLayoutStore(layout)
            store.shiftEnterCommitOnly = true
            let c = Controller(makeShell(store: store, english: MemoryEnglishStore(false)))
            c.session.activate()
            c.type(keys)
            XCTAssertTrue(c.press(Keys.enter, flags: .shift), layout)
            XCTAssertEqual(c.client.text, keys, layout)
            XCTAssertEqual(c.client.marked, "", layout)
            XCTAssertFalse(c.press(Keys.enter, flags: .shift), layout)
        }
    }

    func testPinyinShiftEnterLeavesCompositionIntactByDefault() {
        let c = Controller(makeShell(store: MemoryLayoutStore("pinyin")))
        c.session.activate()
        c.type("women")
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.marked, "women")
        XCTAssertEqual(c.client.text, "")
    }

    func testShiftEnterCommitOnlySelectsAnEnteredPredictionBeforeCommitting() throws {
        let store = MemoryLayoutStore()
        store.shiftEnterCommitOnly = true
        let c = Controller(makeShell(store: store))
        c.session.activate()
        c.type("s")
        XCTAssertTrue(c.press(UInt16(kVK_Tab)))
        let prediction = try XCTUnwrap(c.panel.items.first)
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(c.client.marked, prediction)
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, prediction)
    }

    func testOptionDeleteClearsMarkedTextAndTheNextSyllableStartsFresh() {
        let c = Controller(makeShell(english: MemoryEnglishStore(false)))
        c.session.activate()
        let delete = UInt16(kVK_Delete)
        XCTAssertFalse(c.press(delete, flags: .option))

        c.type("su3cl3")
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertTrue(c.press(delete, flags: .option))
        XCTAssertEqual(c.client.calls.last, .mark("", cursor: 0, underlined: false))
        XCTAssertEqual(c.client.marked, "")
        XCTAssertEqual(c.client.text, "")
        XCTAssertFalse(c.panel.visible)
        XCTAssertFalse(c.press(delete, flags: .option))

        c.type("1")
        XCTAssertEqual(c.client.marked, "ㄅ")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "ㄅ")
    }

    func testOptionDeleteAfterKeypadInputKeepsTheSurroundingText() {
        let c = Controller(makeShell(english: MemoryEnglishStore(false)))
        c.session.activate()
        c.type("su3cl3")
        XCTAssertTrue(c.press(UInt16(kVK_LeftArrow)))
        XCTAssertTrue(c.press(UInt16(kVK_ANSI_Keypad5)))
        XCTAssertEqual(c.client.marked, "你5好")
        XCTAssertTrue(c.press(UInt16(kVK_Delete), flags: .option))
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertEqual(c.client.text, "")
        XCTAssertTrue(c.press(UInt16(kVK_ANSI_Keypad2)))
        XCTAssertEqual(c.client.marked, "你2好")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "你2好")
    }

    func testOptionDeleteClearsMarkedTextInDoublePinyinAndHanyuPinyin() {
        let delete = UInt16(kVK_Delete)
        for (layout, word, marked, next) in [("flypy", "nihk", "你好", "h"), ("pinyin", "women", "women", "w")] {
            let c = Controller(makeShell(store: MemoryLayoutStore(layout), english: MemoryEnglishStore(false)))
            c.session.activate()
            c.type(word)
            XCTAssertEqual(c.client.marked, marked, layout)
            XCTAssertTrue(c.press(delete, flags: .option), layout)
            XCTAssertEqual(c.client.marked, "", layout)
            XCTAssertEqual(c.client.text, "", layout)
            XCTAssertFalse(c.panel.visible, layout)
            XCTAssertFalse(c.press(delete, flags: .option), layout)
            c.type(next)
            XCTAssertEqual(c.client.marked, next, layout)
        }
    }

    func testCandidatesShowThenNumberSelects() throws {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")  // ㄋㄧˇ, then space opens the candidates (rule 15)
        XCTAssertTrue(c.panel.visible)
        XCTAssertTrue((2...9).contains(c.panel.items.count), "the test presses 2, so it needs 2 to 9 candidates")
        XCTAssertEqual(c.panel.selected, 0)
        let second = try XCTUnwrap(c.panel.items.dropFirst().first, "fewer than two candidates")
        XCTAssertTrue(c.type("2")[0])
        XCTAssertEqual(c.client.marked, second, "the composition shows the chosen candidate")
        XCTAssertFalse(c.panel.visible)
        XCTAssertEqual(c.panel.items, [], "the panel's candidates are cleared")
        XCTAssertEqual(c.client.text, "")
    }

    /// V3 (docs/spec/prediction.md §8): the first key shows the prediction row with no selection and no
    /// numbers; Tab enters it, selects the first item and shows the numbers.
    func testPredictionRowShowsNoNumbersUntilTabEnters() throws {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("s")  // ㄋ
        XCTAssertTrue(c.panel.visible)
        XCTAssertEqual(c.panel.selected, -1)
        XCTAssertFalse(c.panel.items.isEmpty)
        let passive = CandidateCells()
        let before = passive.update(candidates: c.panel.items, notes: c.panel.items.map { _ in nil },
                                    selected: c.panel.selected, first: c.panel.first, columns: c.panel.columns)
        // docs/spec/prediction.md §8: the first cell shows the Tab glyph where its number goes; nothing else shows a number.
        XCTAssertEqual(before.cells[0].numberText, CellMetrics.tabGlyph)
        XCTAssertTrue(before.cells[0].showsNumber, "the Tab glyph shows on the not-entered row")
        XCTAssertTrue(before.cells.dropFirst().allSatisfy { !$0.showsNumber }, "no number on the not-entered row")
        XCTAssertTrue(c.press(48))  // Tab
        XCTAssertEqual(c.panel.selected, 0)
        let entered = CandidateCells()
        let after = entered.update(candidates: c.panel.items, notes: c.panel.items.map { _ in nil },
                                   selected: c.panel.selected, first: c.panel.first, columns: c.panel.columns)
        XCTAssertTrue(after.cells.allSatisfy(\.showsNumber), "numbers show once entered")
        XCTAssertEqual(after.cells[0].numberText, "1", "the glyph is the number 1 once entered")
    }

    func testLineRectReachesThePanel() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        XCTAssertEqual(c.panel.lineRect, c.client.line)
    }

    /// docs/spec/macos-shell.md §2.3, §8.1: the panel takes the client's light or dark appearance.
    func testAppearanceReachesThePanel() {
        let c = Controller(makeShell())
        c.client.appearance = NSAppearance(named: .aqua)
        c.session.activate()
        c.type("su3 ")
        XCTAssertEqual(c.panel.appearance?.name, .aqua)
    }

    /// docs/spec/macos-shell.md §8.1: a client window above the panel's own level (a launcher's search bar at `.screenSaver`) puts
    /// the panel one above it; a client below it, or one that cannot tell, leaves the panel at `popUpMenu + 1`.
    func testPanelLevelFollowsAHighClientWindow() {
        let screenSaver = Int(CGWindowLevelForKey(.screenSaverWindow))
        let c = Controller(makeShell())
        c.client.level = screenSaver
        c.session.activate()
        c.type("su3 ")
        XCTAssertEqual(c.panel.level, screenSaver + 1)

        let low = Controller(makeShell())
        low.client.level = 0
        low.session.activate()
        low.type("su3 ")
        XCTAssertEqual(low.panel.level, PanelLevel.base)

        let unknown = Controller(makeShell())
        unknown.session.activate()
        unknown.type("su3 ")
        XCTAssertEqual(unknown.panel.level, PanelLevel.base)
    }

    /// The level is a synchronous IPC like the line rectangle: asked once per composition, asked again after the panel hides.
    func testPanelLevelIsAskedOncePerComposition() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        XCTAssertTrue(c.press(125))
        XCTAssertEqual(c.client.levelReads, 1)
        _ = c.session.handle(Keys.event(53))  // Esc clears the composition
        c.type("su3 ")
        XCTAssertEqual(c.client.levelReads, 2)
    }

    /// A new owner asks for its own level: the cache from a low client does not keep the panel under a high one, even when the
    /// first client's panel (its prediction row) is still up.
    func testPanelLevelIsAskedAgainForANewOwner() {
        let shell = makeShell()
        let low = Controller(shell), high = Controller(shell)
        low.client.level = 0
        high.client.level = Int(CGWindowLevelForKey(.screenSaverWindow))
        low.session.activate()
        low.type("su3 ")
        XCTAssertEqual(low.panel.level, PanelLevel.base)
        _ = low.session.handle(Keys.event(36))  // Return commits; the prediction row may stay up
        high.session.activate()
        high.type("c")
        XCTAssertEqual(high.panel.level, high.client.level! + 1)
        low.session.activate()
        low.type("c")
        XCTAssertEqual(low.panel.level, PanelLevel.base)
    }

    /// A client at the top of the range does not push the panel past the highest level.
    func testPanelLevelIsCapped() {
        let maximum = Int(CGWindowLevelForKey(.maximumWindow))
        XCTAssertEqual(PanelLevel.above(client: maximum), maximum)
        XCTAssertEqual(PanelLevel.above(client: Int(Int32.max)), maximum)
        XCTAssertEqual(PanelLevel.above(client: Int.max), maximum)
    }

    /// docs/spec/macos-shell.md §8.3: the rectangle is asked for at the composition cursor, not at the end.
    func testLineRectIsAskedAtTheCursor() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3cl3")
        _ = c.session.handle(Keys.event(123))  // ←: the cursor moves between the two syllables
        c.type(" ")
        XCTAssertEqual(c.client.lineCursor, 1)
    }

    /// The client's lineRect is a synchronous IPC: a selection move in the grid reuses the last answer,
    /// a new syllable asks again.
    func testLineRectIsNotAskedAgainForSelectionMoves() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        // V3: every key of the composition shows or updates the prediction row, so each of them asked once
        // (s, su, su3); the space only opens the candidate window over the same preedit and cursor.
        let asked = c.client.lineAsks
        XCTAssertEqual(asked, 3)
        XCTAssertTrue(c.press(125))  // ↓ expands
        XCTAssertTrue(c.press(125))  // ↓ one row
        XCTAssertTrue(c.press(124))  // → one cell
        XCTAssertEqual(c.client.lineAsks, asked, "selection moves must not ask the client again")
        XCTAssertEqual(c.panel.lineRect, c.client.line)
        c.type("cl3 ")
        XCTAssertGreaterThan(c.client.lineAsks, asked, "a new composition asks again")
    }

    /// docs/spec/macos-shell.md §8.1: down expands (the panel is told the columns, first and total); a click on a
    /// lower row picks that cell, and after a scroll the position counts from `first`.
    func testExpandedGridReachesThePanelAndAClickPicksTheCell() throws {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("g4 ")  // ㄕˋ has more than four pages of candidates
        XCTAssertEqual(c.panel.columns, 0)
        XCTAssertEqual(c.panel.items.count, 9)
        let down: UInt16 = 125
        XCTAssertTrue(c.press(down))
        XCTAssertEqual(c.panel.columns, 9)
        XCTAssertEqual(c.panel.first, 0)
        XCTAssertGreaterThan(c.panel.total, 45)
        XCTAssertEqual(c.panel.items.count, 45)
        XCTAssertEqual(c.panel.selected, 0)
        let lower = c.panel.items[11]   // second row, third column
        c.panel.click(11)
        XCTAssertFalse(c.panel.visible)
        XCTAssertEqual(c.client.marked, lower)
        XCTAssertEqual(c.client.text, "")
    }

    func testClickAfterScrollingCountsFromFirst() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("g4 ")
        for _ in 0..<6 { c.press(125) }   // expand, then five rows down: the sixth row scrolls the grid
        XCTAssertEqual(c.panel.first, 9)
        let target = c.panel.items[3]
        c.panel.click(3)
        XCTAssertEqual(c.client.marked, target)
        XCTAssertFalse(c.panel.visible)
    }

    func testClickByNonOwnerOrOutOfPageDoesNothing() {
        let shell = makeShell()
        let a = Controller(shell), b = Controller(shell)
        a.session.activate()
        a.type("su3 ")
        let n = a.panel.items.count
        a.panel.click(n)                 // past this page
        a.panel.click(-1)
        XCTAssertTrue(a.panel.visible)
        let before = a.client.calls
        b.session.candidateSelected(at: 1)   // b does not own the composition
        XCTAssertEqual(a.client.calls, before)
        XCTAssertTrue(a.panel.visible)
    }

    func testMouseClickPicksThroughTheCoreAndNeverInsertsDirectly() throws {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        let second = try XCTUnwrap(c.panel.items.dropFirst().first, "fewer than two candidates")
        c.panel.click(1)
        XCTAssertEqual(c.client.marked, second)
        XCTAssertFalse(c.panel.visible)
        XCTAssertEqual(c.client.text, "", "never inserted directly")
    }

    /// docs/spec/keys-and-composition.md §4.1 rule 22a: on an empty composition a tone key types its mark (3 gives "ˇ", not "3") into
    /// the composition; Enter sends it.
    func testToneKeyOnEmptyCompositionTypesItsMark() {
        let c = Controller(makeShell(english: MemoryEnglishStore(false)))  // the switch saved off: rule 22a as before
        c.session.activate()
        XCTAssertEqual(c.type("3"), [true])
        XCTAssertEqual(c.client.marked, "ˇ")
        XCTAssertEqual(c.client.text, "")
        _ = c.session.handle(Keys.event(36))  // Return
        XCTAssertEqual(c.client.text, "ˇ")
    }

    /// docs/spec/english-mixed.md §7.4 / §1.1: with 中英混打 on (the default now: nothing saved) and digits.tsv in Resources, the same key on an empty
    /// composition is the digit "3"; a saved off keeps the mark (the test above).
    func testToneKeyOnEmptyCompositionTypesTheDigitWhenEnglishMixingIsOn() {
        let c = Controller(makeShell())
        c.session.activate()
        XCTAssertEqual(c.type("3"), [true])
        XCTAssertEqual(c.client.marked, "3")
        _ = c.session.handle(Keys.event(36))  // Return
        XCTAssertEqual(c.client.text, "3")
    }

    func testCapsLockKeyPassesWithoutChangingAnything() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3")
        let before = c.client.calls
        XCTAssertEqual(c.type("cl3", flags: .capsLock), [false, false, false])
        XCTAssertFalse(c.press(Keys.enter, flags: .capsLock))
        XCTAssertEqual(c.client.calls, before)
        c.type("cl3")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好", "the composition was untouched")
    }

    func testKeyOutsideTheTableCommitsThenPasses() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3")
        let f1 = UInt16(kVK_F1)
        XCTAssertFalse(c.press(f1))
        XCTAssertEqual(c.client.text, "你")
        XCTAssertEqual(c.client.marked, "")
        let calls = c.client.calls
        XCTAssertFalse(c.press(f1), "empty composition: pass through")
        XCTAssertEqual(c.client.calls, calls)
    }

    func testNumpadEmptyComposingCandidateAndUnfinished() {
        let c = Controller(makeShell())
        c.session.activate()
        let kp1 = UInt16(kVK_ANSI_Keypad1)
        let kp2 = UInt16(kVK_ANSI_Keypad2)
        let kp3 = UInt16(kVK_ANSI_Keypad3)
        // Empty composition passes through.
        XCTAssertFalse(c.press(kp1))
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(c.client.marked, "")
        // Composing: keypad digits stay inside the underline in exact order.
        c.type("hk4g4")
        XCTAssertEqual(c.client.marked, "測試")
        XCTAssertTrue(c.press(kp1))
        XCTAssertTrue(c.press(kp2))
        XCTAssertTrue(c.press(kp3))
        XCTAssertEqual(c.client.marked, "測試123")
        XCTAssertEqual(c.client.text, "")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "測試123")
        XCTAssertEqual(c.client.marked, "")
        // Candidate window open: keypad 2 picks candidate #2.
        c.type("g4")
        XCTAssertTrue(c.press(UInt16(kVK_DownArrow)))
        XCTAssertTrue(c.panel.visible && c.panel.items.count >= 2)
        let second = c.panel.items[1]
        XCTAssertTrue(c.press(kp2))
        XCTAssertFalse(c.panel.visible)
        XCTAssertEqual(c.client.marked, second)
        XCTAssertTrue(c.press(Keys.esc))
        // Unfinished Zhuyin alone: drops unfinished syllable and commits digit.
        c.type("hk")
        XCTAssertEqual(c.client.marked, "ㄘㄜ")
        XCTAssertTrue(c.press(kp1))
        XCTAssertEqual(c.client.marked, "")
        XCTAssertEqual(c.client.text, "測試1231")
    }

    func testNilEventAndFlagsChanged() {
        let c = Controller(makeShell())
        c.session.activate()
        XCTAssertFalse(c.session.handle(nil))
        XCTAssertEqual(c.client.calls, [])
        c.type("su3")
        let calls = c.client.calls
        XCTAssertFalse(c.session.handle(Keys.event(UInt16(kVK_Shift), flags: .shift, type: .flagsChanged)))
        XCTAssertEqual(c.client.calls, calls, "flagsChanged never reaches the core")
        XCTAssertFalse(c.session.handle(nil))
        XCTAssertEqual(c.client.text, "你", "nil with a composition commits first")
        XCTAssertEqual(c.client.marked, "")
    }

    func testCommitComposition() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3cl3 ")
        XCTAssertTrue(c.panel.visible)
        c.session.commitComposition()
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertFalse(c.panel.visible)
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好", "nothing left to commit")
    }

    /// docs/spec/macos-shell.md §4: a non-zero code (here 2, an out-of-range kind, from the real core) clears the
    /// composition and the panel and lets the key pass.
    func testNonZeroReturnCode() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        XCTAssertTrue(c.panel.visible)
        XCTAssertFalse(c.session.send(ShanjieKey(kind: 99, ch: 0, modifiers: 0)))
        XCTAssertEqual(c.client.marked, "")
        XCTAssertFalse(c.panel.visible)
        XCTAssertEqual(c.panel.items, [])
        XCTAssertFalse(c.press(Keys.enter), "the core holds no composition either")
        XCTAssertEqual(c.client.text, "")
        // The next keys start afresh: the old ㄋㄧˇ does not come back.
        c.type("cl3")
        XCTAssertEqual(c.client.marked, "好")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "好")
    }

    /// The same with a composition but no candidates open, and code 2 from the key path.
    func testNonZeroReturnCodeWithoutCandidates() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3cl")
        XCTAssertFalse(c.session.send(ShanjieKey(kind: 1, ch: 0xD800, modifiers: 0)))  // not a scalar
        XCTAssertEqual(c.client.marked, "")
        c.type("3")  // rule 22a: puts ˇ into the composition; the Enter below sends it
        c.press(Keys.enter)
        XCTAssertFalse(c.client.text.contains("你"))
        XCTAssertEqual(c.client.marked, "")
    }

    func testEngineThatCannotBeBuiltPassesEveryKey() {
        let shell = Shell(resources: resources.appendingPathComponent("missing"), panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        XCTAssertNil(shell.engine)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(c.type("su3"), [false, false, false])
        XCTAssertEqual(c.client.calls, [])
    }

    // MARK: profile (observable)

    func testProfileFollowsTheApp() {
        let shell = makeShell()
        let discord = Controller(shell, bundle: "com.hnc.Discord")
        discord.session.activate()
        discord.type(Row131.standardKeys)
        discord.press(Keys.enter)
        let textEdit = Controller(shell, bundle: "com.apple.TextEdit")
        textEdit.session.activate()
        textEdit.type(Row131.standardKeys)
        textEdit.press(Keys.enter)
        XCTAssertEqual(discord.client.text, Row131.chat)
        XCTAssertEqual(textEdit.client.text, Row131.formal)
        XCTAssertEqual(shell.profile, Shell.formal)
        XCTAssertEqual(Row131.standardKeys, Selftest.row31Standard)
    }

    func testEveryChatAppGetsTheChatProfile() {
        let shell = makeShell()
        for app in Shell.chatApps.sorted() + ["com.apple.TextEdit", "com.apple.Notes"] {
            let c = Controller(shell, bundle: app)
            c.session.activate()
            XCTAssertEqual(shell.profile, Shell.chatApps.contains(app) ? Shell.chat : Shell.formal)
            c.type(Row131.standardKeys)
            c.press(Keys.enter)
            XCTAssertEqual(c.client.text, Shell.chatApps.contains(app) ? Row131.chat : Row131.formal)
        }
    }

    // MARK: composition owner

    /// (a) A is composing when B gets a key: A's composition goes back to A, never into B.
    func testOwnerA_keyOnAnotherControllerCommitsToTheOwner() {
        let shell = makeShell()
        let a = Controller(shell), b = Controller(shell)
        a.session.activate()
        a.type("su3 ")
        XCTAssertTrue(a.panel.visible)
        let aCandidates = a.panel.items
        b.type("c")  // ㄏ
        XCTAssertEqual(a.client.text, "你")
        XCTAssertEqual(a.client.marked, "")
        // The panel is the shell's one panel: A's candidate window is gone (selection -1) and it now shows B's
        // prediction row for ㄏ (V3), not A's candidates.
        XCTAssertEqual(a.panel.selected, -1)
        XCTAssertTrue(b.panel.visible)
        XCTAssertFalse(b.panel.items.isEmpty)
        XCTAssertNotEqual(b.panel.items, aCandidates, "A's candidates must not leak into the shared panel")
        // B's row is what a fresh shell shows for ㄏ alone.
        let fresh = Controller(makeShell())
        fresh.session.activate()
        fresh.type("c")
        XCTAssertEqual(b.panel.items, fresh.panel.items)
        XCTAssertEqual(b.client.marked, "ㄏ")
        XCTAssertFalse(b.client.calls.contains { if case .insert = $0 { true } else { false } })
        b.type("l3")
        b.press(Keys.enter)
        XCTAssertEqual(b.client.text, "好")
        XCTAssertEqual(a.client.text, "你")
    }

    /// (b) A is released while composing: its composition is dropped, never shown in B.
    func testOwnerB_releasedOwnerIsDiscarded() {
        let shell = makeShell()
        var a: Controller? = Controller(shell)
        let aClient = a!.client
        a!.session.activate()
        a!.type("su3")
        a = nil
        let b = Controller(shell)
        b.session.activate()
        b.type("c")
        XCTAssertEqual(b.client.marked, "ㄏ")
        b.type("l3")
        b.press(Keys.enter)
        XCTAssertEqual(b.client.text, "好")
        XCTAssertEqual(aClient.text, "", "discarded, not committed")
    }

    /// (b) observed at the release itself: the owner's deinit discards and clears the shared
    /// panel and array, before any other controller does anything.
    func testOwnerB_deinitDiscardsAtOnce() {
        let shell = makeShell()
        var a: Controller? = Controller(shell)
        let panel = a!.panel
        a!.session.activate()
        a!.type("su3 ")
        XCTAssertTrue(panel.visible)
        a = nil
        XCTAssertFalse(panel.visible)
        XCTAssertEqual(panel.items, [])
        XCTAssertFalse(shell.composing)
    }

    /// (c) B is composing when A's deactivateServer arrives late: nothing reaches A.
    func testOwnerC_lateDeactivateOfANonOwner() {
        let shell = makeShell()
        let a = Controller(shell), b = Controller(shell)
        a.session.activate()
        b.session.activate()
        b.type("su3 ")
        let aCalls = a.client.calls
        a.session.deactivate()
        a.session.commitComposition()
        XCTAssertEqual(a.client.calls, aCalls)
        XCTAssertTrue(b.panel.visible, "B's candidates stay open")
        XCTAssertFalse(b.panel.items.isEmpty, "and its candidates are intact")
        // docs/spec/prediction.md §5 (expectation change): the window's first candidate is the prediction row's first item now
        // (it was the lexicon's first, 你), so the test names it from the panel instead of by its text.
        let first = b.panel.items[0]
        b.press(Keys.enter)
        b.press(Keys.enter)
        XCTAssertEqual(b.client.text, first)
    }

    /// Issue #652 (docs/spec/macos-shell.md §2.2, §4): Apple Numbers opens its Formula Editor synchronously inside
    /// `setMarkedText("=")` — calling `commitComposition()`, `deactivate()`, and the new editor's `activate()` before
    /// `setMarkedText` returns. `shell.composing` must already be true so `commitComposition()` commits and clears `a`,
    /// `b.activate()` receives no leaked marked text, and `a`'s unwinding `apply()` must not clobber `b`.
    func testReentrantFormulaEditorOnSetMarkedTextCommitsAndDoesNotLeakToNewController() {
        for halfPunct in [true, false] {
            let shell = makeShell()
            _ = shell.setHalfPunct(halfPunct)
            let a = Controller(shell, bundle: "com.apple.Numbers")
            let b = Controller(shell, bundle: "com.apple.Numbers")
            a.session.activate()

            var reentered = false
            a.client.onSetMarkedText = { marked in
                guard !reentered, !marked.isEmpty else { return }
                reentered = true
                a.session.commitComposition()
                a.session.deactivate()
                b.session.activate()
            }

            XCTAssertEqual(a.type("="), [true])
            XCTAssertTrue(reentered)
            let expected = halfPunct ? "=" : "＝"
            XCTAssertEqual(a.client.text, expected, "re-entrant commitComposition must commit the typed symbol to A")
            XCTAssertEqual(a.client.marked, "", "A must not retain orphaned marked text")
            XCTAssertTrue(b.client.calls.isEmpty, "B must not receive a leaked setMarkedText or insertText on activate")
            XCTAssertEqual(b.client.marked, "")
            XCTAssertEqual(b.client.text, "")
            XCTAssertTrue(shell.owner === b.session)
            XCTAssertFalse(shell.composing)
            XCTAssertFalse(b.panel.visible)

            // Returning focus to A after Formula Editor closes works cleanly with no leftover composition.
            b.session.deactivate()
            a.session.activate()
            a.client.onSetMarkedText = nil
            a.type("su3")
            a.press(Keys.enter)
            XCTAssertEqual(a.client.text, expected + "你")
            XCTAssertEqual(a.client.marked, "")
        }
    }

    /// Issue #652: if `setMarkedText` synchronously hands ownership to B and B opens its own composition and candidate
    /// window before A's `setMarkedText` returns, A's unwinding `apply()` must stop immediately and leave B intact.
    func testReentrantActivateWithoutPriorCommitPreservesNewOwnerAndPanel() {
        let shell = makeShell()
        _ = shell.setHalfPunct(true)
        let a = Controller(shell, bundle: "com.apple.Numbers")
        let b = Controller(shell, bundle: "com.apple.Numbers")
        a.session.activate()

        var reentered = false
        defer { a.client.onSetMarkedText = nil }
        a.client.onSetMarkedText = { marked in
            guard !reentered, !marked.isEmpty else { return }
            reentered = true
            b.session.activate()
            b.type("su3 ")
        }

        XCTAssertEqual(a.type("="), [true])
        XCTAssertTrue(reentered)
        XCTAssertEqual(a.client.text, "=", "B's claim() commits A's pending composition to A")
        XCTAssertEqual(a.client.marked, "", "A's marked text is cleared")
        XCTAssertTrue(shell.owner === b.session)
        XCTAssertTrue(shell.composing)
        XCTAssertEqual(b.client.marked, "你", "A's unwinding apply() must not overwrite B's marked text")
        XCTAssertEqual(b.client.text, "")
        XCTAssertTrue(b.panel.visible, "A's unwinding apply() must not hide B's candidate panel")
    }

    /// Issue #652: a synchronous `commitComposition()` / `deactivate()` / `activate()` triggered inside `insertText`
    /// while committing must not double-commit or clobber the newly activated controller.
    func testReentrantDeactivateDuringInsertTextDoesNotDoubleCommit() {
        let shell = makeShell()
        let a = Controller(shell), b = Controller(shell)
        a.session.activate()
        a.type("su3cl3")

        var reentered = false
        defer { a.client.onInsertText = nil }
        a.client.onInsertText = { _ in
            guard !reentered else { return }
            reentered = true
            a.session.commitComposition()
            a.session.deactivate()
            b.session.activate()
        }

        XCTAssertTrue(a.press(Keys.enter))
        XCTAssertTrue(reentered)
        XCTAssertEqual(a.client.text, "你好", "must commit once, not double-commit")
        XCTAssertEqual(a.client.marked, "")
        XCTAssertTrue(b.client.calls.isEmpty)
        XCTAssertTrue(shell.owner === b.session)
        XCTAssertFalse(shell.composing)
        XCTAssertFalse(b.panel.visible)
    }

    /// Issue #652: if `setMarkedText` synchronously deactivates A under secure input, the composition is discarded
    /// rather than committed and A's marked text is cleared.
    func testReentrantDeactivateUnderSecureInputDiscardsComposition() {
        var secure = false
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { secure }, layoutStore: MemoryLayoutStore(), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(nil), shiftHint: nil, simplifiedOutputStore: MemorySimplifiedOutputStore())
        XCTAssertNotNil(shell.engine)
        let a = Controller(shell)
        a.session.activate()

        var reentered = false
        defer { a.client.onSetMarkedText = nil }
        a.client.onSetMarkedText = { marked in
            guard !reentered, !marked.isEmpty else { return }
            reentered = true
            secure = true
            a.session.deactivate()
        }

        XCTAssertEqual(a.type("1"), [true])
        XCTAssertTrue(reentered)
        XCTAssertEqual(a.client.text, "", "secure input must discard rather than commit")
        XCTAssertEqual(a.client.marked, "")
        XCTAssertFalse(shell.composing)
        XCTAssertFalse(a.panel.visible)
        secure = false
        a.session.activate()
        XCTAssertFalse(a.press(Keys.enter), "core must already be reset")
        XCTAssertEqual(a.client.text, "")
    }

    /// Issue #652: a re-entrant solo `deactivate()` during `insertText` (without activating a second controller) must
    /// abort the outer `apply()` immediately so no trailing `setMarkedText("")` is sent to the deactivated client.
    func testReentrantSoloDeactivateDuringInsertTextSkipsTrailingClearMarkedText() {
        let shell = makeShell()
        let a = Controller(shell)
        a.session.activate()
        a.type("su3cl3")

        var callsAfterDeactivate: [FakeClient.Call] = []
        var reentered = false
        defer { a.client.onInsertText = nil }
        a.client.onInsertText = { _ in
            guard !reentered else { return }
            reentered = true
            a.session.deactivate()
            callsAfterDeactivate = a.client.calls
        }

        XCTAssertTrue(a.press(Keys.enter))
        XCTAssertTrue(reentered)
        XCTAssertEqual(a.client.text, "你好")
        XCTAssertEqual(a.client.marked, "")
        XCTAssertEqual(a.client.calls, callsAfterDeactivate, "no trailing setMarkedText(\"\") after re-entrant deactivate")
        XCTAssertFalse(shell.composing)
        XCTAssertFalse(a.panel.visible)
    }

    /// Issue #652: a re-entrant `deactivate()` inside `setMarkedText` (with no second controller activating) must
    /// suppress `handle()`'s deferred mode hint and English notice on the deactivated client.
    func testReentrantDeactivateSuppressesDeferredModeHintAndEnglishNotice() {
        let hint = FakeShiftHint()
        let notice = FakeEnglishNotice()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(),
                          predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(),
                          englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(),
                          rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
                          appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(nil),
                          shiftToggleStore: MemoryShiftToggleStore(true), shiftHint: hint,
                          englishNoticeStore: MemoryEnglishNoticeStore(true), englishNotice: notice)
        XCTAssertNotNil(shell.engine)
        let a = Controller(shell)
        a.session.activate()

        var reentered = false
        defer { a.client.onSetMarkedText = nil }
        a.client.onSetMarkedText = { marked in
            guard !reentered, !marked.isEmpty else { return }
            reentered = true
            a.session.deactivate()
        }

        XCTAssertEqual(a.type("1"), [true])
        XCTAssertTrue(reentered)
        XCTAssertTrue(hint.shown.isEmpty, "mode hint must not appear on a client deactivated during key handling")
        XCTAssertTrue(notice.shown.isEmpty, "English notice must not appear on a client deactivated during key handling")
    }

    /// Issue #652 (3-controller handoff): if B's `claim()` calls `A.finish()` and synchronous IPC inside `A.finish()`
    /// activates controller C (which starts composing), B's `claim()` must not overwrite C as owner or leak C's preedit into B.
    func testReentrantClaimSupersededByThirdControllerPreservesThirdOwner() {
        let shell = makeShell()
        _ = shell.setHalfPunct(true)
        let a = Controller(shell, bundle: "com.apple.Numbers")
        let b = Controller(shell, bundle: "com.apple.Numbers")
        let c = Controller(shell, bundle: "com.apple.Numbers")
        a.session.activate()

        var reenteredMark = false
        var reenteredInsert = false
        defer {
            a.client.onSetMarkedText = nil
            a.client.onInsertText = nil
        }
        a.client.onSetMarkedText = { marked in
            guard !reenteredMark, !marked.isEmpty else { return }
            reenteredMark = true
            b.session.activate()
        }
        a.client.onInsertText = { _ in
            guard !reenteredInsert else { return }
            reenteredInsert = true
            c.session.activate()
            c.type("su3")
        }

        XCTAssertEqual(a.type("="), [true])
        XCTAssertTrue(reenteredMark)
        XCTAssertTrue(reenteredInsert)
        XCTAssertEqual(a.client.text, "=")
        XCTAssertEqual(a.client.marked, "")
        XCTAssertTrue(shell.owner === c.session, "C must remain owner when it supersedes B during A.finish()")
        XCTAssertTrue(shell.composing)
        XCTAssertEqual(c.client.marked, "你")
        XCTAssertTrue(b.client.calls.isEmpty, "B must not steal ownership or receive C's composition")
    }

    /// Issue #652: cross-session Return repeat suppression (`shell.returnTaken`) must still take effect when
    /// synchronous re-entrancy preempts `apply()` after user-word marking completes, while the result hint stays suppressed.
    func testReentrantReturnTakenSurvivesPreemptedApply() {
        let hint = FakeShiftHint()
        let halfPunct = MemoryHalfPunctStore(userWordMarking: true)
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(),
                          predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(),
                          englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(),
                          rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
                          appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(nil),
                          shiftHint: hint, halfPunctStore: halfPunct)
        XCTAssertNotNil(shell.engine)
        let a = Controller(shell), b = Controller(shell)
        a.session.activate()
        a.type("su3cl3")
        XCTAssertTrue(a.press(UInt16(kVK_LeftArrow), flags: .shift))
        XCTAssertTrue(a.press(UInt16(kVK_LeftArrow), flags: .shift))

        var reentered = false
        defer { a.client.onSetMarkedText = nil }
        a.client.onSetMarkedText = { _ in
            guard !reentered else { return }
            reentered = true
            a.session.deactivate()
            b.session.activate()
        }

        XCTAssertTrue(a.press(Keys.enter))
        XCTAssertTrue(reentered)
        XCTAssertTrue(hint.shown.isEmpty, "word hint must not show on deactivated client A")
        XCTAssertTrue(b.session.handle(Keys.event(Keys.enter, repeated: true)), "held-down Return repeat must still be swallowed on B")
        XCTAssertEqual(b.client.text, "")
    }

    func testOwnerDeactivateCommitsUnlessSecure() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        c.session.deactivate()
        XCTAssertEqual(c.client.text, "你")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertFalse(c.panel.visible)

        let s = Controller(makeShell(secure: true))
        s.session.activate()
        s.type("su3")
        s.session.deactivate()
        XCTAssertEqual(s.client.text, "", "secure input: discarded")
        XCTAssertEqual(s.client.marked, "")
        s.session.activate()
        s.press(Keys.enter)
        XCTAssertEqual(s.client.text, "", "the core discarded it too (reset mode 1)")
    }

    /// A new owner gets its own app's profile, also when it never got activateServer.
    func testOwnerChangeReappliesTheProfile() {
        let shell = makeShell()
        let a = Controller(shell, bundle: "com.hnc.Discord"), b = Controller(shell, bundle: "com.apple.TextEdit")
        a.session.activate()
        a.type("su3")
        b.type(Row131.standardKeys)
        b.press(Keys.enter)
        XCTAssertEqual(shell.profile, Shell.formal)
        XCTAssertEqual(b.client.text, Row131.formal)
        XCTAssertEqual(a.client.text, "你")
        // docs/spec/decoder.md §4.3: without a left context, as before S2h; 你 as history would make chat pick 期中 like formal.
        a.client.selectedOverride = NSRange(location: NSNotFound, length: 0)
        a.type(Row131.standardKeys)  // and back: Discord's chat profile again
        a.press(Keys.enter)
        XCTAssertEqual(shell.profile, Shell.chat)
        XCTAssertEqual(a.client.text, "你" + Row131.chat)
    }

    // MARK: keyboard layout (docs/spec/macos-shell.md §7)

    /// `s` is ㄋ on the standard layout and ㄙ on ETen (docs/spec/keys-and-composition.md §2.1).
    private static let probe = "s", standardProbe = "ㄋ", etenProbe = "ㄙ"

    func testStoredEtenLayoutAppliesFromTheStart() {
        let store = MemoryLayoutStore("eten")
        let c = Controller(makeShell(store: store))
        c.session.activate()
        XCTAssertEqual(c.session.layout, .eten)
        c.type(Self.probe)
        XCTAssertEqual(c.client.marked, Self.etenProbe, "the stored layout was not used to build the engine")
        XCTAssertEqual(store.layout, "eten")
    }

    func testMissingOrInvalidLayoutIsStandard() {
        for value in [nil, "", "bogus", "zhuyin", "ETEN", "com.nyanako.inputmethod.shanjie.eten"] as [String?] {
            let c = Controller(makeShell(store: MemoryLayoutStore(value)))
            c.session.activate()
            XCTAssertEqual(c.session.layout, .standard, "\(value ?? "nil")")
            c.type(Self.probe)
            XCTAssertEqual(c.client.marked, Self.standardProbe, "\(value ?? "nil")")
        }
    }

    func testMenuSelectionCommitsSwitchesAndStores() {
        let store = MemoryLayoutStore()
        let c = Controller(makeShell(store: store))
        c.session.activate()
        c.type("su3")
        c.session.selectLayout(.eten)
        XCTAssertEqual(c.client.text, "你", "the composition is committed before the switch")
        XCTAssertEqual(c.client.marked, "")
        XCTAssertEqual(store.layout, "eten")
        XCTAssertEqual(c.session.layout, .eten)
        c.type(Self.probe)
        XCTAssertEqual(c.client.marked, Self.etenProbe)
        c.press(Keys.esc)
        c.session.selectLayout(.standard)
        XCTAssertEqual(store.layout, "standard")
        c.type(Self.probe)
        XCTAssertEqual(c.client.marked, Self.standardProbe)
    }

    /// sw (docs/spec/decoder.md §2.4): the menu item is checked by default, flips the
    /// core's setting (the frozen probe's row ㄍㄠˇ ㄨㄢˊ ㄌㄜ˙; the user report ㄍㄠˇ ㄨㄢˊ ㄓㄜˋ ㄅㄛ is right on the 通語 SJ-LM-7-9.7M files with or without the table), is stored, and a new shell reads the stored
    /// choice (a stored off survives a restart and a layout change).
    func testDemoteMenuItemTogglesStoresAndSurvivesRestart() {
        let report = Layouts.keys("ㄍㄠˇ ㄨㄢˊ ㄌㄜ˙", eten: false)
        let store = MemoryDemoteStore()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: store, predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        let c = Controller(shell)
        c.session.activate()
        let item = { c.session.menu.first { $0.action == .toggleDemote } }
        XCTAssertEqual(item()?.title, "避免把敏感字詞排在前面")
        XCTAssertEqual(item()?.checked, true, "default on")
        c.type(report)
        XCTAssertEqual(c.client.marked, "搞完了")
        c.session.perform(.toggleDemote)          // mid-composition: the snapshot is shown at once
        XCTAssertEqual(store.demote, false)
        XCTAssertEqual(item()?.checked, false)
        XCTAssertEqual(c.client.marked, "睪丸了")
        c.session.perform(.toggleDemote)
        XCTAssertEqual(c.client.marked, "搞完了")
        c.session.perform(.toggleDemote)
        XCTAssertEqual(c.client.marked, "睪丸了")
        c.press(Keys.esc)
        c.type(report)
        XCTAssertEqual(c.client.marked, "睪丸了")
        c.press(Keys.esc)
        c.session.selectLayout(.eten)      // the engine keeps the setting
        c.session.selectLayout(.standard)
        c.type(report)
        XCTAssertEqual(c.client.marked, "睪丸了")
        c.press(Keys.esc)
        let again = Controller(Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                                     learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: store, predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore()))
        again.session.activate()
        again.type(report)
        XCTAssertEqual(again.client.marked, "睪丸了", "a new shell reads the stored off")
        again.press(Keys.esc)
        again.session.perform(.toggleDemote)
        XCTAssertEqual(store.demote, true)
        again.type(report)
        XCTAssertEqual(again.client.marked, "搞完了")
    }

    func testSimplifiedOutputMenuItemTogglesStoresAndSurvivesRestart() {
        let store = MemorySimplifiedOutputStore()
        let shell = makeShell(simplified: store)
        let c = Controller(shell)
        let model = SettingsModel(shell: shell)
        let item = { c.session.menu.first { $0.action == .toggleSimplifiedOutput } }
        XCTAssertEqual(item()?.title, "簡體中文輸出")
        XCTAssertEqual(item()?.checked, false)
        XCTAssertFalse(model.simplifiedOutput)
        XCTAssertNil(store.simplifiedOutput)

        c.session.perform(.toggleSimplifiedOutput)
        XCTAssertEqual(item()?.checked, true)
        XCTAssertTrue(model.simplifiedOutput)
        XCTAssertEqual(store.simplifiedOutput, true)
        let restarted = Controller(makeShell(simplified: store))
        XCTAssertEqual(restarted.session.menu.first { $0.action == .toggleSimplifiedOutput }?.checked, true)

        model.setSimplifiedOutput(false)
        XCTAssertEqual(item()?.checked, false)
        XCTAssertEqual(store.simplifiedOutput, false)
    }

    func testSimplifiedOutputHotkeyIsConsumedWithoutChangingComposition() throws {
        let store = MemorySimplifiedOutputStore()
        let hint = FakeShiftHint()
        let c = Controller(makeShell(hint: hint, simplified: store))
        let modifiers: NSEvent.ModifierFlags = [.control, .command]
        for flags in [modifiers.union(.option), modifiers.union(.shift), .control, .command] {
            c.press(UInt16(kVK_ANSI_G), flags: flags)
            XCTAssertNil(store.simplifiedOutput)
        }
        XCTAssertFalse(c.session.handle(Keys.event(UInt16(kVK_ANSI_F), flags: modifiers, characters: "g")))
        XCTAssertNil(store.simplifiedOutput)
        c.session.activate()
        c.type("5k4")
        XCTAssertEqual(c.client.marked, "這")
        XCTAssertTrue(c.panel.visible)
        let predictions = c.panel.items
        let calls = c.client.calls
        let key = Keys.event(UInt16(kVK_ANSI_G), flags: modifiers, characters: "ж")
        XCTAssertTrue(c.session.handle(key))
        XCTAssertEqual(store.simplifiedOutput, true)
        XCTAssertEqual(c.client.calls, calls)
        XCTAssertEqual(c.panel.items, predictions)
        XCTAssertEqual(hint.shown.map(\.text), ["簡體中文輸出：開"])

        let repeatingKey = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
            timestamp: 0, windowNumber: 0, context: nil, characters: "g", charactersIgnoringModifiers: "g",
            isARepeat: true, keyCode: UInt16(kVK_ANSI_G)))
        XCTAssertTrue(c.session.handle(repeatingKey))
        XCTAssertEqual(store.simplifiedOutput, true)
        XCTAssertEqual(hint.shown.map(\.text), ["簡體中文輸出：開"])

        XCTAssertTrue(c.session.handle(key))
        XCTAssertEqual(store.simplifiedOutput, false)
        XCTAssertEqual(c.client.calls, calls)
        XCTAssertEqual(hint.shown.map(\.text), ["簡體中文輸出：開", "簡體中文輸出：關"])

        let capsLockKey = Keys.event(UInt16(kVK_ANSI_G), flags: modifiers.union(.capsLock), characters: "G")
        XCTAssertTrue(c.session.handle(capsLockKey))
        XCTAssertEqual(store.simplifiedOutput, true)
        XCTAssertEqual(hint.shown.map(\.text), ["簡體中文輸出：開", "簡體中文輸出：關", "簡體中文輸出：開"])
    }

    func testSimplifiedOutputFallsBackToOriginalWhenTablesMissing() throws {
        let minimal = try XCTUnwrap(TestData.resources())
        try FileManager.default.removeItem(at: minimal.appendingPathComponent("TSPhrases.txt"))
        try FileManager.default.removeItem(at: minimal.appendingPathComponent("TSCharacters.txt"))
        let shell = Shell(resources: minimal, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(),
                          predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(),
                          englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(),
                          rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
                          appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
                          simplifiedOutputStore: MemorySimplifiedOutputStore(true))
        XCTAssertNotNil(shell.engine)
        let c = Controller(shell)
        c.session.activate()
        c.type("5k4")
        XCTAssertEqual(c.client.marked, "這")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "這")
    }

    func testSimplifiedOutputConvertsCommitsAfterTraditionalCandidates() throws {
        for enabled in [false, true] {
            let c = Controller(makeShell(spacing: true, simplified: MemorySimplifiedOutputStore(enabled)))
            c.session.activate()
            c.client.before = "A"
            c.type("5k4")
            XCTAssertEqual(c.client.marked, "這")
            XCTAssertTrue(c.press(UInt16(kVK_DownArrow)))
            let index = try XCTUnwrap(c.panel.items.firstIndex(of: "這"))
            XCTAssertFalse(c.panel.items.contains("这"))
            c.panel.click(index)
            XCTAssertEqual(c.client.marked, "這")
            XCTAssertTrue(c.press(Keys.enter))
            XCTAssertEqual(c.client.text, enabled ? " 这" : " 這")
        }
    }

    /// V3 (docs/spec/prediction.md §7): the "即時預測" item is checked by default, switches the row off
    /// and on (shown at once mid-composition), is stored, and a new shell reads the stored off.
    func testPredictionMenuItemTogglesStoresAndSurvivesRestart() {
        let store = MemoryPredictionStore()
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: store, abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        let c = Controller(make())
        c.session.activate()
        let item = { c.session.menu.first { $0.action == .togglePrediction } }
        XCTAssertEqual(item()?.title, "即時預測")
        XCTAssertEqual(item()?.checked, true, "default on")
        c.type("s")  // ㄋ
        XCTAssertTrue(c.panel.visible)
        c.session.perform(.togglePrediction)  // mid-composition: the snapshot hides the row at once
        XCTAssertEqual(store.prediction, false)
        XCTAssertEqual(item()?.checked, false)
        XCTAssertFalse(c.panel.visible)
        c.press(Keys.esc)
        c.type("s")
        XCTAssertFalse(c.panel.visible, "off: no row on the first key")
        c.session.perform(.togglePrediction)  // back on: the row for the pending ㄋ shows at once
        XCTAssertEqual(store.prediction, true)
        XCTAssertTrue(c.panel.visible)
        c.session.perform(.togglePrediction)
        c.press(Keys.esc)
        let again = Controller(make())
        again.session.activate()
        again.type("s")
        XCTAssertFalse(again.panel.visible, "a new shell reads the stored off")
        XCTAssertEqual(again.session.menu.first { $0.action == .togglePrediction }?.checked, false)
    }

    /// docs/spec/prediction.md §6: "可省略韻母" sits right after "即時預測", is unchecked by default, is stored, makes ㄋ then ㄔ two units
    /// (preedit "ㄋㄔ"; off, ㄔ replaces ㄋ), is sent again to the engine a rebuild makes (the word pack switch), stays through a layout change,
    /// is greyed while the prediction row is off, and a new shell reads the stored on.
    func testAbbreviationMenuItemTogglesStoresRebuildsAndSurvivesRestart() {
        let store = MemoryAbbreviationStore()
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: store, englishStore: MemoryEnglishStore(false), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }  // English mixing off: with it on, a key over a symbol of its column is English (zhen-revert), not the replacement this tests
        let c = Controller(make())
        c.session.activate()
        let item = { c.session.menu.first { $0.action == .toggleAbbreviation } }
        let titles = c.session.menu.map(\.title)
        XCTAssertEqual(titles.firstIndex(of: "可省略韻母"), titles.firstIndex(of: "即時預測").map { $0 + 1 })
        XCTAssertEqual(item()?.checked, false, "default off")
        c.type("st")  // ㄋ, ㄔ
        XCTAssertEqual(c.client.marked, "ㄔ", "off: the second key replaces the first")
        c.press(Keys.esc)
        c.session.perform(.toggleAbbreviation)
        XCTAssertEqual(store.abbreviation, true)
        XCTAssertEqual(item()?.checked, true)
        c.type("st")
        XCTAssertEqual(c.client.marked, "ㄋㄔ", "on: two units")
        c.press(Keys.esc)
        c.session.perform(.toggleAcgPack)  // rebuilds the engine, whose default is off
        c.session.perform(.toggleAcgPack)
        c.type("st")
        XCTAssertEqual(c.client.marked, "ㄋㄔ", "the rebuilt engine got the setting")
        c.press(Keys.esc)
        c.session.perform(.layout(.eten))  // Eten: n = ㄋ, b = ㄅ
        c.type("nb")
        XCTAssertEqual(c.client.marked, "ㄋㄅ", "the engine keeps the setting through a layout change")
        c.press(Keys.esc)
        c.session.perform(.layout(.standard))
        c.session.perform(.togglePrediction)
        XCTAssertEqual(item()?.enabled, false, "greyed while the row is off")
        XCTAssertEqual(item()?.checked, true)
        c.session.perform(.togglePrediction)
        XCTAssertEqual(item()?.enabled, true)
        let again = Controller(make())
        again.session.activate()
        again.type("st")
        XCTAssertEqual(again.client.marked, "ㄋㄔ", "a new shell reads the stored on")
    }

    /// 標點排列 (docs/spec/keys-and-composition.md §8.1): a new shell reads the stored choice and sends it to its engine, a rebuilt engine (a word
    /// pack switch) gets it again, a layout change keeps it, and a change from the settings window reaches the engine of an owner session at the next key.
    func testPunctLayoutStoresRebuildsAndSurvivesRestart() {
        let store = MemoryLayoutStore(punctLayout: "mcbopomofo")
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: store,
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(false), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        /// What `key` then Enter sends.
        func sent(_ c: Controller, _ key: Character) -> String {
            let before = c.client.text
            c.type(String(key))
            c.press(Keys.enter)
            return String(c.client.text.dropFirst(before.count))
        }
        let shell = make()
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(sent(c, "'"), "、", "a new shell reads the stored choice")
        c.session.perform(.layout(.eten))  // in Eten ' is a Zhuyin key, \ is not
        XCTAssertEqual(sent(c, "\\"), "＼", "the engine keeps the setting through a layout change")
        c.session.perform(.layout(.standard))
        XCTAssertEqual(sent(c, "'"), "、", "and on the way back")
        c.session.perform(.toggleAcgPack)  // a word pack switch rebuilds the engine
        XCTAssertEqual(sent(c, "'"), "、", "the engine rebuilt by a word pack switch got the setting")
        // With an owner session and a composition open, from the settings window.
        let model = SettingsModel(shell: shell)
        c.type("su3")
        XCTAssertNotNil(shell.owner)
        model.setPunctLayout(.apple)
        XCTAssertEqual(store.punctLayout, "apple")
        XCTAssertEqual(sent(c, "'"), "你‘", "the next key follows the change")
        XCTAssertEqual(sent(c, "'"), "‘")
        model.setPunctLayout(.mcbopomofo)
        XCTAssertEqual(sent(c, "'"), "、")
        model.setPunctLayout(.apple)
        let again = Controller(make())
        again.session.activate()
        XCTAssertEqual(sent(again, "'"), "‘", "a new shell reads the stored macOS 注音")
    }

    func testPunctLayoutPinyinWorksInFlypyPinyinAndPreservesAcrossZhuyinSwitch() {
        let store = MemoryLayoutStore("flypy", punctLayout: "pinyin")
        let shell = makeShell(store: store)
        let c = Controller(shell)
        c.session.activate()

        func typed(_ key: Character, flags: NSEvent.ModifierFlags = []) -> String {
            let before = c.client.text
            c.type(String(key), flags: flags)
            if !c.client.marked.isEmpty {
                c.press(Keys.enter)
            }
            return String(c.client.text.dropFirst(before.count))
        }

        // Flypy with PunctLayout.pinyin
        XCTAssertEqual(typed(",", flags: .shift), "《")
        XCTAssertEqual(typed(".", flags: .shift), "》")
        XCTAssertEqual(typed("6", flags: .shift), "……")
        XCTAssertEqual(typed("-", flags: .shift), "——")
        XCTAssertEqual(typed("'", flags: .shift), "\u{FF02}")
        XCTAssertEqual(typed("'"), "、")

        // Switch to Standard: stored preference stays "pinyin", engine falls back to macOS Zhuyin (layout 0)
        c.session.perform(.layout(.standard))
        XCTAssertEqual(store.punctLayout, "pinyin")
        XCTAssertEqual(typed(",", flags: .shift), "，")
        XCTAssertEqual(typed("'"), "‘")

        // Switch to Pinyin: automatically restores PunctLayout.pinyin
        c.session.perform(.layout(.pinyin))
        XCTAssertEqual(store.punctLayout, "pinyin")
        XCTAssertEqual(typed(",", flags: .shift), "《")
        XCTAssertEqual(typed("6", flags: .shift), "……")
        XCTAssertEqual(typed("-", flags: .shift), "——")
        XCTAssertEqual(typed("'"), "、")

        // Switch back to Flypy: still active
        c.session.perform(.layout(.flypy))
        XCTAssertEqual(typed(".", flags: .shift), "》")
    }

    private func englishController(vertical: Bool = false) -> Controller {
        Controller(Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(true, overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(vertical), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore()))
    }

    /// docs/spec/english-mixed.md §4.6: while an English run is open the core's run range gets the thick underline (the rest of the marked
    /// text stays single) and the hint is on the panel; once the run ends both are gone.
    func testEnglishRunHasThickUnderlineAndTheHint() {
        let c = englishController()
        c.session.activate()
        c.session.perform(.togglePrediction)  // the row off: with it on, the run's own row takes the hint's place (testRunRowTakesTheHintsPlace)
        let single = NSUnderlineStyle.single.rawValue, thick = NSUnderlineStyle.thick.rawValue
        c.type("su3")  // ㄋㄧˇ, one Chinese character before the run
        XCTAssertEqual(c.client.underlineRuns, [.init(range: NSRange(location: 0, length: 1), style: single)])
        XCTAssertNil(c.panel.hint, "no run, no hint")
        c.type("w", flags: .shift)
        c.type("indows")
        XCTAssertEqual(c.client.marked, "你Windows")
        XCTAssertEqual(c.client.underlineRuns, [.init(range: NSRange(location: 0, length: 1), style: single),
                                                .init(range: NSRange(location: 1, length: 7), style: thick)],
                       "thick over the run, single before it")
        XCTAssertEqual(c.panel.hint, "空白：英文斷開")
        XCTAssertTrue(c.panel.visible)
        XCTAssertEqual(c.panel.vertical, 0, "horizontal orientation: the bar")
        c.type(" ")  // the run ends
        XCTAssertEqual(c.client.marked, "你Windows")
        XCTAssertEqual(c.client.underlineRuns, [.init(range: NSRange(location: 0, length: 8), style: single)], "all single again")
        XCTAssertNil(c.panel.hint, "the hint goes with the run")
        XCTAssertFalse(c.panel.visible)
    }

    /// docs/spec/english-mixed.md §4.6, docs/spec/prediction.md §3.5: when the core gives a prediction row for the open run (Shift+K: the mixed words of K,
    /// then English words of K), the panel shows the row in the hint's place, with the run still under the thick underline; a lower-case
    /// letter leaves the English completions; once nothing completes the run the core gives no row and the hint is back. Tab and Enter choose
    /// the first item; a click chooses too.
    func testRunRowTakesTheHintsPlace() {
        let c = englishController()
        c.session.activate()
        c.type("k", flags: .shift)
        XCTAssertEqual(c.client.marked, "K")
        XCTAssertNil(c.panel.hint, "the row, not the hint")
        XCTAssertTrue(c.panel.visible)
        let row = c.panel.items
        XCTAssertEqual(row.count, 9)
        XCTAssertTrue(row.contains("K書"), "the mixed words of K")
        XCTAssertFalse(row[0].allSatisfy(\.isASCII), "a mixed word first")
        XCTAssertTrue(row.suffix(3).allSatisfy { $0.hasPrefix("K") && $0.allSatisfy(\.isASCII) }, "at least three English words of K")
        XCTAssertEqual(c.panel.selected, -1, "a passive row")
        XCTAssertEqual(c.client.underlineRuns, [.init(range: NSRange(location: 0, length: 1), style: NSUnderlineStyle.thick.rawValue)])
        c.type("e")
        XCTAssertNil(c.panel.hint, "a lower-case letter: still a row")
        XCTAssertTrue(!c.panel.items.isEmpty && c.panel.items.allSatisfy { $0.hasPrefix("Ke") && $0.allSatisfy(\.isASCII) }, "English completions only")
        c.type("zqxj")
        XCTAssertEqual(c.client.marked, "Kezqxj")
        XCTAssertEqual(c.panel.hint, "空白：英文斷開", "nothing completes the run: the hint again")
        c.press(Keys.esc)
        c.type("k", flags: .shift)
        XCTAssertNil(c.panel.hint)
        XCTAssertEqual(c.panel.items, row)
        c.press(48)  // Tab enters the row
        XCTAssertEqual(c.panel.selected, 0)
        c.press(36)  // Return chooses the first item, a mixed word
        XCTAssertEqual(c.client.marked, row[0])
        XCTAssertNil(c.panel.hint)
        XCTAssertEqual(c.client.underlineRuns, [.init(range: NSRange(location: 0, length: 2), style: NSUnderlineStyle.single.rawValue)], "the run ended")
        c.press(36)
        XCTAssertEqual(c.client.text, row[0])
        // A click on the passive row chooses too (the hint takes no click, `testClickOnTheHintPicksNothing`): here the last item, an English word.
        c.type("k", flags: .shift)
        XCTAssertEqual(c.panel.items, row)
        XCTAssertTrue(c.session.candidateSelected(at: 8))
        XCTAssertEqual(c.client.marked, row[8])
    }

    /// The hint is not a candidate: a click on it never reaches the core (`Session.candidateSelected` returns false and the
    /// composition is as it was), where a click on a real candidate does (true control).
    func testClickOnTheHintPicksNothing() {
        let c = englishController()
        c.session.activate()
        c.session.perform(.togglePrediction)  // the row off: with it on, the run's own row takes the hint's place (testRunRowTakesTheHintsPlace)
        c.type("su3 ")  // a candidate window for ㄋㄧˇ
        XCTAssertTrue(c.panel.visible && c.panel.hint == nil)
        XCTAssertTrue(c.session.candidateSelected(at: 0), "control: a click on a candidate is a pick")
        c.type("w", flags: .shift)
        c.type("in")
        XCTAssertNotNil(c.panel.hint)
        let marked = c.client.marked, calls = c.client.calls
        c.panel.click(0)
        XCTAssertFalse(c.session.candidateSelected(at: 0), "the hint is on the panel: nothing is sent to the core")
        XCTAssertEqual(c.client.marked, marked)
        XCTAssertEqual(c.client.calls, calls, "the client was not touched")
        XCTAssertNotNil(c.panel.hint)
        c.type(" ")  // the run ends, the hint goes: a click is a pick again
        XCTAssertNil(c.panel.hint)
        c.type("su3 ")
        XCTAssertNil(c.panel.hint)
        XCTAssertTrue(c.session.candidateSelected(at: 0), "after the hint, candidates are clickable again")
    }

    /// The hint is anchored at the run's start and the client is asked for the line only once per run (a synchronous IPC on the
    /// key path), not at every letter; the next run asks again.
    func testHintAsksTheClientForTheLineOnlyOncePerRun() {
        let c = englishController()
        c.session.activate()
        c.session.perform(.togglePrediction)  // the row off: with it on, the run's own row takes the hint's place (testRunRowTakesTheHintsPlace)
        c.type("su3")
        c.type("w", flags: .shift)
        let asked = c.client.lineAsks
        XCTAssertEqual(c.client.lineCursor, 1, "anchored at the run's start (after the one Chinese character)")
        c.type("indows")
        XCTAssertEqual(c.client.lineAsks, asked, "six more letters, no new question")
        XCTAssertEqual(c.client.lineCursor, 1)
        XCTAssertEqual(c.panel.lineRect, c.client.line)
        c.type(" ")
        c.type("w", flags: .shift)
        XCTAssertEqual(c.client.lineAsks, asked + 1, "another run asks again")
        XCTAssertEqual(c.client.lineCursor, 8, "at the new run's start")
    }

    /// With the vertical orientation chosen the hint is drawn like the vertical prediction row (kind 2), not the horizontal bar,
    /// and it is not a vertical candidate window (Page Up / Down stay out of the core).
    func testHintFollowsTheVerticalOrientation() {
        let c = englishController(vertical: true)
        c.session.activate()
        c.session.perform(.togglePrediction)  // the row off: with it on, the run's own row takes the hint's place (testRunRowTakesTheHintsPlace)
        c.type("w", flags: .shift)
        XCTAssertEqual(c.panel.hint, "空白：英文斷開")
        XCTAssertEqual(c.panel.vertical, VerticalLayout.predictions)
        XCTAssertFalse(c.session.shell.verticalOpen)
    }

    /// docs/spec/english-mixed.md §1.1, §11 / 5.3: "中英混打（實驗）" sits after "即時預測" and before "語意校正", is unchecked by default, is stored,
    /// makes `rust` and Space one English token (zhen-revert), is sent again to every engine a
    /// rebuild makes (the word pack switch), stays through a layout change, and a new shell reads the stored on.
    func testEnglishMenuItemTogglesStoresRebuildsAndSurvivesRestart() {
        let store = MemoryEnglishStore(false)  // saved off; the default is on since docs/spec/english-mixed.md §1.1, §11
        // `rust` as one token needs 重複打同一個位置算英文, absent-means-off since docs/spec/english-mixed.md §10.1: stored on here.
        store.englishOverwrite = true
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: store, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        let c = Controller(make())
        c.session.activate()
        let item = { c.session.menu.first { $0.action == .toggleEnglish } }
        let titles = c.session.menu.map(\.title)
        // After 即時預測 and before 語意校正 (with 可省略韻母 shown, as in the app, it is between; a shell that hides it is HiddenAbbreviationTests).
        let at = try! XCTUnwrap(titles.firstIndex(of: "中英混打（實驗）"))
        XCTAssertGreaterThan(at, try! XCTUnwrap(titles.firstIndex(of: "即時預測")))
        XCTAssertEqual(titles.firstIndex(of: "語意校正"), at + 1)
        XCTAssertEqual(item()?.checked, false, "saved off")
        XCTAssertEqual(item()?.enabled, true, "standard layout: the item is enabled")
        // docs/spec/english-mixed.md §3.2: `rust` and Space is one English token in the composition (no window).
        let token = { (c: Controller) -> String in c.type("rust "); XCTAssertEqual(c.panel.items, []); return c.client.marked }
        XCTAssertEqual(token(c), "ㄔㄧ", "off: Space is rule 10, and ㄔㄧ is not a syllable")
        c.press(Keys.esc)
        c.session.perform(.toggleEnglish)
        XCTAssertEqual(store.english, true)
        XCTAssertEqual(item()?.checked, true)
        XCTAssertEqual(token(c), "rust", "on: the raw keys, one token")
        XCTAssertEqual(c.client.text, "", "nothing is sent")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "rust", "Enter sends it, no space")
        XCTAssertEqual(c.client.marked, "")
        c.session.perform(.toggleAcgPack)  // rebuilds the engine, whose default is off
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(token(c), "rust", "the rebuilt engine got the setting")
        c.press(Keys.esc)
        c.session.perform(.layout(.eten))
        c.session.perform(.layout(.standard))
        XCTAssertEqual(token(c), "rust", "the engine keeps the setting through a layout change")
        c.press(Keys.esc)
        c.session.perform(.toggleEnglish)  // off: nothing reverts
        XCTAssertEqual(token(c), "ㄔㄧ")
        c.press(Keys.esc)
        let again = Controller(make())
        again.session.activate()
        XCTAssertEqual(store.english, false)
        store.english = true
        XCTAssertEqual(token(Controller(make())), "rust", "a new shell reads the stored on")
        _ = again
    }

    /// docs/spec/english-mixed.md §11 / 5.2 with docs/spec/english-mixed.md §10.1: the overwrite choice defaults to false (a store with no value), is
    /// stored, takes effect (`o k` is the English `ok` with it and the syllable ㄜ without), is sent again to every engine a rebuild makes
    /// (the core's default is true, so a rebuilt engine would lose the shell's false if the shell did not send it), and a new shell reads
    /// the stored value.
    func testEnglishOverwriteDefaultStoredAndSentToEveryEngine() {
        let store = MemoryEnglishStore(true)
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: store, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        // Esc brings the Zhuyin back after a revert and the second one clears it (docs/spec/english-mixed.md §4.2, §4.3, §4.5).
        let ok = { (c: Controller) -> String in c.type("ok"); let m = c.client.marked; c.press(Keys.esc); c.press(Keys.esc); return m }
        XCTAssertNil(store.englishOverwrite, "never chosen")
        let shell = make()
        XCTAssertFalse(shell.englishOverwriteOn, "no value is false")
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(ok(c), "ㄜ", "off by default: the second key replaces the first")
        shell.applyEnglishOverwrite(true)
        XCTAssertEqual(store.englishOverwrite, true)
        XCTAssertEqual(ok(c), "ok", "on: the raw keys")
        c.session.perform(.toggleAcgPack)  // rebuilds the engine
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(ok(c), "ok", "the rebuilt engine got the choice")
        c.session.perform(.layout(.eten))
        c.session.perform(.layout(.standard))
        XCTAssertEqual(ok(c), "ok", "and the engine keeps it through a layout change")
        // A new shell reads the stored choice.
        let again = Controller(make())
        again.session.activate()
        XCTAssertEqual(ok(again), "ok", "a new shell reads the stored true")
        store.englishOverwrite = false
        let third = Controller(make())
        third.session.activate()
        XCTAssertEqual(ok(third), "ㄜ", "and the stored false")
    }

    /// docs/spec/english-mixed.md §11 / 5.3 with zhen-revert's default: the key-order choice defaults to true (a store with no value; a saved false
    /// stays false), is stored, takes effect (`l s` is the English `ls` with it and the syllable ㄋㄠ without), and is sent again to every
    /// engine a rebuild makes.
    func testEnglishKeyOrderDefaultStoredAndSentToEveryEngine() {
        let store = MemoryEnglishStore(true, overwrite: true, reversalGuard: false)  // trigger (b) is held back by the reversal guard (default on): turn it off
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: store, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        let ls = { (c: Controller) -> String in c.type("ls"); let m = c.client.marked; c.press(Keys.esc); c.press(Keys.esc); return m }
        XCTAssertNil(store.englishKeyOrder, "never chosen")
        let shell = make()
        XCTAssertTrue(shell.englishKeyOrderOn, "no value is true")
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(ls(c), "ls", "on: out of column order is English")
        shell.applyEnglishKeyOrder(false)
        XCTAssertEqual(store.englishKeyOrder, false)
        XCTAssertEqual(ls(c), "ㄋㄠ", "off: the symbol goes into its column")
        c.session.perform(.toggleAcgPack)  // rebuilds the engine
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(ls(c), "ㄋㄠ", "the rebuilt engine got the choice")
        c.session.perform(.layout(.eten))
        c.session.perform(.layout(.standard))
        XCTAssertEqual(ls(c), "ㄋㄠ", "and the engine keeps it through a layout change")
        // A new shell reads the stored choice: the stored false stays false, the stored true is true.
        let again = Controller(make())
        again.session.activate()
        XCTAssertEqual(ls(again), "ㄋㄠ", "a new shell reads the stored false")
        store.englishKeyOrder = true
        let third = Controller(make())
        third.session.activate()
        XCTAssertEqual(ls(third), "ls", "and the stored true")
    }

    /// docs/spec/english-mixed.md §1.1, §3.2: the reversal guard defaults to true (a store with no value; a saved false stays false), is stored, takes
    /// effect (`l s` stays Zhuyin with it although the key-order choice is on, and is the English `ls` without), and is sent again to
    /// every engine a rebuild makes.
    func testEnglishReversalGuardDefaultStoredAndSentToEveryEngine() {
        let store = MemoryEnglishStore(true, overwrite: true)
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: store, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        let ls = { (c: Controller) -> String in c.type("ls"); let m = c.client.marked; c.press(Keys.esc); c.press(Keys.esc); return m }
        XCTAssertNil(store.englishReversalGuard, "never chosen")
        let shell = make()
        XCTAssertTrue(shell.englishReversalGuardOn, "no value is true")
        XCTAssertTrue(shell.englishKeyOrderOn, "the key-order choice is on too")
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(ls(c), "ㄋㄠ", "on: a reversal stays Zhuyin")
        shell.applyEnglishReversalGuard(false)
        XCTAssertEqual(store.englishReversalGuard, false)
        XCTAssertEqual(ls(c), "ls", "off: out of column order is English")
        c.session.perform(.toggleAcgPack)  // rebuilds the engine
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(ls(c), "ls", "the rebuilt engine got the choice")
        c.session.perform(.layout(.eten))
        c.session.perform(.layout(.standard))
        XCTAssertEqual(ls(c), "ls", "and the engine keeps it through a layout change")
        let again = Controller(make())
        again.session.activate()
        XCTAssertEqual(ls(again), "ls", "a new shell reads the stored false")
        store.englishReversalGuard = true
        let third = Controller(make())
        third.session.activate()
        XCTAssertEqual(ls(third), "ㄋㄠ", "and the stored true")
    }

    /// docs/spec/english-mixed.md §11: the overwrite choice goes through the session that owns the composition, like the other apply*: a syllable
    /// half typed, the choice turned off, and the next key replaces instead of reverting.
    func testEnglishOverwriteChoiceGoesThroughTheOwningSession() {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(true, overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        let c = Controller(shell)
        c.session.activate()
        c.type("o")
        XCTAssertEqual(c.client.marked, "ㄟ")
        XCTAssertTrue(shell.owner === c.session, "premise: the session owns the composition")
        shell.applyEnglishOverwrite(false)
        XCTAssertEqual(c.client.marked, "ㄟ", "nothing on screen changes")
        c.type("k")
        XCTAssertEqual(c.client.marked, "ㄜ")
    }

    /// acg-pack (docs/spec/lexicon-and-packs.md §4.1, §4.2): the "動漫與遊戲詞" switch is on by default, a toggle rebuilds the engine
    /// without the pack (the fixture pack spells 混沌之治, which the base lexicon cannot: it gives 混沌之至), the choice is stored, and a new shell
    /// reads it. On again: back to the engine with the pack.
    func testAcgPackMenuItemTogglesStoresAndSurvivesRestart() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄏㄨㄣˋ-ㄉㄨㄣˋ-ㄓ-ㄓˋ\t混沌之治\t-6.60980192\tacg-oov\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        let store = MemoryAcgPackStore()
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: store, quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        }
        let name = "cjp42jp45 54"  // ㄏㄨㄣˋ ㄉㄨㄣˋ ㄓ ㄓˋ; both profiles spell it 混沌之至 without the pack
        let c = Controller(make(), bundle: "com.hnc.Discord")
        c.session.activate()
        let line = { c.session.menu.packLines }
        XCTAssertNil(c.session.menu.first { $0.action == .toggleAcgPack }, "docs/spec/lexicon-and-packs.md §4.2: no switch in the menu")
        XCTAssertEqual(line(), ["動漫與遊戲詞"], "default on; the IT switch is on too but this fixture has no it-add.tsv, so it is not loaded")
        c.type(name)
        XCTAssertEqual(c.client.marked, "混沌之治")
        c.press(Keys.esc)
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(store.acgPack, false)
        XCTAssertNil(line(), "no pack loaded, no line")
        c.type(name)
        XCTAssertNotEqual(c.client.marked, "混沌之治")
        c.press(Keys.esc)
        let again = Controller(make(), bundle: "com.hnc.Discord")
        again.session.activate()
        again.type(name)
        XCTAssertNotEqual(again.client.marked, "混沌之治", "a new shell reads the stored off")
        again.press(Keys.esc)
        again.session.perform(.toggleAcgPack)
        XCTAssertEqual(store.acgPack, true)
        again.type(name)
        XCTAssertEqual(again.client.marked, "混沌之治")
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §4.3: the "資訊與 AI 詞" switch is on when `itPack` was never set (the maskless default is on), a toggle rebuilds the engine without
    /// the pack, the choice is stored under `itPack`, and a new shell reads it. The ACG switch is independent. The fixture pack spells 螢幕保護器, which the
    /// base lexicon cannot (both profiles give 螢幕保護氣 without the pack, measured with the CLI 2026-10-27; `TestData.itPackRow`).
    func testItPackMenuItemTogglesStoresAndSurvivesRestart() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        let store = MemoryItPackStore()
        let make = {
            Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), itPackStore: store)
        }
        let name = "u/6aj41l3cj4fu4"  // ㄧㄥˊ ㄇㄨˋ ㄅㄠˇ ㄏㄨˋ ㄑㄧˋ (a space is the first tone)
        let c = Controller(make(), bundle: "com.hnc.Discord")
        c.session.activate()
        let line = { c.session.menu.packLines }
        XCTAssertNil(c.session.menu.first { $0.action == .toggleItPack }, "docs/spec/lexicon-and-packs.md §4.2: no switch in the menu")
        XCTAssertEqual(line(), ["資訊與 AI 詞"], "default on; this fixture has no acg-add.tsv")
        c.type(name)
        XCTAssertEqual(c.client.marked, "螢幕保護器")
        c.press(Keys.esc)
        c.session.perform(.toggleItPack)
        XCTAssertEqual(store.itPack, false)
        XCTAssertNil(line(), "no pack loaded, no line")
        c.type(name)
        XCTAssertNotEqual(c.client.marked, "螢幕保護器")
        c.press(Keys.esc)
        let again = Controller(make(), bundle: "com.hnc.Discord")
        again.session.activate()
        again.type(name)
        XCTAssertNotEqual(again.client.marked, "螢幕保護器", "a new shell reads the stored off")
        again.press(Keys.esc)
        again.session.perform(.toggleItPack)
        XCTAssertEqual(store.itPack, true)
        again.type(name)
        XCTAssertEqual(again.client.marked, "螢幕保護器")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the grey line under "動漫與遊戲詞" says how old the data is. The date is the manifest's `latest_source_revision` as a UTC date
    /// (23:59:59Z must not become the next day in the local zone), the entry has no action, it stays with the pack off, and a missing file or
    /// field means no line.
    func testAcgDataDateLineComesFromTheManifest() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        let manifest = packs.appendingPathComponent("acg.json")
        let make = { (store: MemoryAcgPackStore) in
            Controller(Shell(resources: self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                             learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: store, quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore()))
        }
        let titles = { (c: Controller) in c.session.menu.map(\.title) }
        XCTAssertNil(make(MemoryAcgPackStore()).session.shell.acgDataDate, "no manifest, no line")
        try #"{"latest_source_revision": "2026-10-06T23:59:59Z", "version": "x"}"#.write(to: manifest, atomically: true, encoding: .utf8)
        let on = make(MemoryAcgPackStore())
        let line = "資料更新至 2026-10-06（維基百科）"
        // docs/spec/lexicon-and-packs.md §4.2: the date line moved to Settings (SettingsTests); the menu has one non-clickable pack line instead.
        // No pack file in this fixture, so no 已開啟的詞包 section either (testPackLineNamesTheLoadedPacks covers it).
        XCTAssertEqual(titles(on), ["標準鍵盤", "倚天鍵盤", "雙拼", "漢語拼音", "簡體中文輸出", "避免把敏感字詞排在前面", "即時預測", "可省略韻母", "中英混打（實驗）", "語意校正", "這個 App 用聊天設定", "善解設定…", "自訂詞…", "清除選字記憶…", "不要備份選字記憶與自訂詞"])
        XCTAssertFalse(titles(on).contains(line), "the date is not in the menu")
        XCTAssertEqual(on.session.shell.acgDataDate.map(MenuEntry.Text.acgDataDate), line, "the date Settings shows")
        try #"{"version": "x"}"#.write(to: manifest, atomically: true, encoding: .utf8)
        XCTAssertNil(make(MemoryAcgPackStore()).session.shell.acgDataDate, "no field, no line")
        try "not json".write(to: manifest, atomically: true, encoding: .utf8)
        XCTAssertNil(make(MemoryAcgPackStore()).session.shell.acgDataDate, "unreadable, no line")
    }

    /// A pack that fails to load (default on) must not leave the user with no engine: the shell falls back to
    /// building without the pack, keeps the stored choice, and typing works.
    func testCorruptPackFallsBackToAnEngineWithoutIt() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "not a row\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        XCTAssertNotEqual(CoreEngine.make(dataDir: resources.path, layout: 0, packsDir: packs.path).1, 0, "the fixture is a pack that cannot load")
        let store = MemoryAcgPackStore()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: store, quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        XCTAssertNotNil(shell.engine)
        XCTAssertNil(store.acgPack, "the preference is left as it was")
        let c = Controller(shell)
        c.session.activate()
        XCTAssertNil(c.session.menu.packLines, "docs/spec/lexicon-and-packs.md §4.2: the fall-back engine has no pack, so the menu names none")
        XCTAssertEqual(c.type("su3cl3"), Array(repeating: true, count: 6))
        XCTAssertEqual(c.client.marked, "你好")
    }

    /// docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2: with both packs on, a broken file costs only its own pack. Each case breaks one file and gives the
    /// other a row (score 0) that wins 「ㄋㄧˇ ㄏㄠˇ」, so the pick shows which pack the fallback engine kept.
    func testWithBothPacksOnABrokenFileKeepsTheOtherPack() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        for (broken, kept, word) in [("acg-add.tsv", "quotes-add.tsv", "倪好"), ("quotes-add.tsv", "acg-add.tsv", "泥好")] {
            try "not a row\n".write(to: packs.appendingPathComponent(broken), atomically: true, encoding: .utf8)
            try "ㄋㄧˇ-ㄏㄠˇ\t\(word)\t0.0\tx\n".write(to: packs.appendingPathComponent(kept), atomically: true, encoding: .utf8)
            let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(true), quotePackStore: MemoryQuotePackStore(true), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
            XCTAssertNotNil(shell.engine, broken)
            let c = Controller(shell)
            c.session.activate()
            c.type("su3cl3")
            XCTAssertEqual(c.client.marked, word, "\(broken) broken: \(kept) is still loaded")
        }
    }

    private func packShell(acg: MemoryAcgPackStore, it: MemoryItPackStore, beauty: MemoryBeautyPackStore = MemoryBeautyPackStore(false), meme: MemoryMemePackStore = MemoryMemePackStore(false),
                           quote: MemoryQuotePackStore = MemoryQuotePackStore(), medical: MemoryMedicalPackStore = MemoryMedicalPackStore(), legal: MemoryLegalPackStore = MemoryLegalPackStore(), astro: MemoryAstroPackStore = MemoryAstroPackStore(),
                           acgmeme: MemoryAcgmemePackStore = MemoryAcgmemePackStore()) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: acg, quotePackStore: quote, glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), itPackStore: it, beautyPackStore: beauty, memePackStore: meme, medicalPackStore: medical, legalPackStore: legal, astroPackStore: astro, acgmemePackStore: acgmeme)
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the medical pack is off until chosen (unlike the beauty and meme packs): an app that never touched any switch builds with mask 29, the pack's file
    /// being there changes nothing, and the unset preference is left unset.
    func testMedicalPackIsOffUntilChosen() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.medicalPackRow.write(to: packs.appendingPathComponent("medical-add.tsv"), atomically: true, encoding: .utf8)
        let medical = MemoryMedicalPackStore()
        let shell = packShell(acg: MemoryAcgPackStore(), it: MemoryItPackStore(), beauty: MemoryBeautyPackStore(), meme: MemoryMemePackStore(), medical: medical)
        XCTAssertNotNil(shell.engine)
        XCTAssertFalse(shell.medicalPackOn)
        XCTAssertEqual(shell.packMask, 29, "ACG, IT, meme and beauty; no medical bit")
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packMedical, 0)
        XCTAssertNil(medical.medicalPack, "never written by reading it")
        let c = Controller(shell)
        c.session.activate()
        c.type(TestData.medicalPackKeys)
        XCTAssertNotEqual(c.client.marked, "普納藥針", "off: the base lexicon cannot spell the word")
    }

    /// docs/spec/decoder.md §4.8, lexicon-and-packs.md §4.4: the bundled medical-boost.tsv is read only with the pack on. Rerank held, so the marked text is the n-gram's first candidate:
    /// 百匯 with the pack off, 百會 with it on (the boost row), 百匯 again when it is switched off.
    func testMedicalPackLoadsItsBoostTableOnlyWhenOn() throws {
        try TestData.addBundledPack(to: resources, itPack: false, beautyPack: false, memePack: false, medicalPack: true)
        let medical = MemoryMedicalPackStore()
        let shell = packShell(acg: MemoryAcgPackStore(false), it: MemoryItPackStore(false), medical: medical)
        let typed = { () -> String in
            let c = Controller(shell)
            c.session.activate()
            c.type(TestData.medicalBoostKeys)
            return c.client.marked
        }
        XCTAssertEqual(typed(), "百匯", "off: the boost table is not read")
        shell.setMedicalPack(true)
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packMedical, CoreEngine.packMedical)
        XCTAssertEqual(typed(), "百會", "on: the bundled boost row puts 百會 first")
        shell.setMedicalPack(false)
        XCTAssertEqual(typed(), "百匯", "off again")
    }

    /// The legal pack's bundled legal-boost.tsv is read only with the pack on: 公正 with it off, 公證 with it on (the boost row), 公正 again when switched off.
    func testLegalPackLoadsItsBoostTableOnlyWhenOn() throws {
        try TestData.addBundledPack(to: resources, itPack: false, beautyPack: false, memePack: false, legalPack: true)
        let legal = MemoryLegalPackStore()
        let shell = packShell(acg: MemoryAcgPackStore(false), it: MemoryItPackStore(false), legal: legal)
        let typed = { () -> String in
            let c = Controller(shell)
            c.session.activate()
            c.type(TestData.legalBoostKeys)
            return c.client.marked
        }
        XCTAssertEqual(typed(), "公正", "off: the boost table is not read")
        shell.setLegalPack(true)
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packLegal, CoreEngine.packLegal)
        XCTAssertEqual(typed(), "公證", "on: the bundled boost row puts 公證 first")
        shell.setLegalPack(false)
        XCTAssertEqual(typed(), "公正", "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the astro pack is off until chosen, leaves the unset preference untouched, and reads astro-boost.tsv only while on.
    func testAstroPackIsOffUntilChosenAndLoadsItsBoostTableOnlyWhenOn() throws {
        try TestData.addBundledPack(to: resources, itPack: false, beautyPack: false, memePack: false, astroPack: true)
        let astro = MemoryAstroPackStore()
        let defaultShell = packShell(acg: MemoryAcgPackStore(), it: MemoryItPackStore(), beauty: MemoryBeautyPackStore(), meme: MemoryMemePackStore(), astro: astro)
        XCTAssertNotNil(defaultShell.engine)
        XCTAssertFalse(defaultShell.astroPackOn)
        XCTAssertEqual(defaultShell.packMask, 29, "ACG, IT, meme and beauty; no astro bit")
        XCTAssertEqual(defaultShell.loadedPackMask & CoreEngine.packAstro, 0)
        XCTAssertNil(astro.astroPack, "never written by reading it")

        let shell = packShell(acg: MemoryAcgPackStore(false), it: MemoryItPackStore(false), astro: astro)
        let typed = { () -> String in
            let c = Controller(shell)
            c.session.activate()
            c.type(TestData.astroBoostKeys)
            return c.client.marked
        }
        XCTAssertEqual(typed(), "天象", "off: the boost table is not read")
        shell.setAstroPack(true)
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packAstro, CoreEngine.packAstro)
        XCTAssertEqual(typed(), "天相", "on: the bundled boost row puts 天相 first")
        shell.setAstroPack(false)
        XCTAssertEqual(typed(), "天象", "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §13: the anime meme quote pack is off until chosen and leaves the unset preference untouched; with the
    /// shipped data/packs/acgmeme-add.tsv (linked, not a fixture) the switch types one of its quotes, and off again it does not.
    func testAcgmemePackIsOffUntilChosenAndTheShippedFileTypesItsQuote() throws {
        try TestData.addBundledPack(to: resources)
        try FileManager.default.createSymbolicLink(at: resources.appendingPathComponent("packs/acgmeme-add.tsv"),
                                                   withDestinationURL: TestData.repo.appendingPathComponent("data/packs/acgmeme-add.tsv"))
        let acgmeme = MemoryAcgmemePackStore()
        let shell = packShell(acg: MemoryAcgPackStore(), it: MemoryItPackStore(), beauty: MemoryBeautyPackStore(), meme: MemoryMemePackStore(), acgmeme: acgmeme)
        XCTAssertNotNil(shell.engine)
        XCTAssertFalse(shell.acgmemePackOn)
        XCTAssertEqual(shell.packMask, 29, "ACG, IT, meme and beauty; no acgmeme bit")
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packAcgmeme, 0)
        XCTAssertNil(acgmeme.acgmemePack, "never written by reading it")
        let typed = { () -> String in
            let c = Controller(shell)
            c.session.activate()
            c.type(TestData.acgmemeShippedKeys)
            return c.client.marked
        }
        XCTAssertNotEqual(typed(), TestData.acgmemeShippedQuote, "off: the default packs do not put the quote first")
        shell.setAcgmemePack(true)
        XCTAssertEqual(acgmeme.acgmemePack, true)
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packAcgmeme, CoreEngine.packAcgmeme)
        XCTAssertEqual(typed(), TestData.acgmemeShippedQuote, "on: the shipped pack row puts the quote first")
        shell.setAcgmemePack(false)
        XCTAssertEqual(shell.loadedPackMask & CoreEngine.packAcgmeme, 0)
        XCTAssertNotEqual(typed(), TestData.acgmemeShippedQuote, "off again")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the switch writes the preference, the mask and the typed result follow, and a new shell built on the same store (a restart) starts with it.
    func testMedicalPackSwitchIsStoredAndSurvivesARestart() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try TestData.medicalPackRow.write(to: packs.appendingPathComponent("medical-add.tsv"), atomically: true, encoding: .utf8)
        let medical = MemoryMedicalPackStore()
        let typed = { (shell: Shell) -> String in
            let c = Controller(shell)
            c.session.activate()
            c.type(TestData.medicalPackKeys)
            return c.client.marked
        }
        let first = packShell(acg: MemoryAcgPackStore(false), it: MemoryItPackStore(false), medical: medical)
        first.setMedicalPack(true)
        XCTAssertEqual(medical.medicalPack, true)
        XCTAssertEqual(first.packMask, CoreEngine.packMedical)
        XCTAssertEqual(typed(first), "普納藥針", "on: the rebuilt engine got the pack")
        let restarted = packShell(acg: MemoryAcgPackStore(false), it: MemoryItPackStore(false), medical: medical)
        XCTAssertTrue(restarted.medicalPackOn, "a stored true is read at startup")
        XCTAssertEqual(typed(restarted), "普納藥針")
        restarted.setMedicalPack(false)
        XCTAssertEqual(medical.medicalPack, false)
        XCTAssertEqual(restarted.packMask, 0)
        XCTAssertFalse(packShell(acg: MemoryAcgPackStore(false), it: MemoryItPackStore(false), medical: medical).medicalPackOn, "a stored false stays off")
    }

    /// docs/spec/lexicon-and-packs.md §4.2: the menu section names the medical pack after the meme pack (the settings order), one line each, and an off medical pack is not named although its file is there.
    func testPackLineNamesTheMedicalPackAfterMeme() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.beautyPackRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.memePackRow.write(to: packs.appendingPathComponent("meme-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.medicalPackRow.write(to: packs.appendingPathComponent("medical-add.tsv"), atomically: true, encoding: .utf8)
        let shell = { (meme: Bool, medical: Bool) -> Shell in
            self.packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true), beauty: MemoryBeautyPackStore(true), meme: MemoryMemePackStore(meme), medical: MemoryMedicalPackStore(medical))
        }
        XCTAssertEqual(Controller(shell(true, true)).session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞", "迷因與實況用語", "醫學與藥品詞"])
        XCTAssertEqual(Controller(shell(false, true)).session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞", "醫學與藥品詞"], "only the loaded packs, in the settings order")
        XCTAssertEqual(Controller(shell(true, false)).session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞", "迷因與實況用語"], "medical off, its file is there")
        let menu = Controller(shell(true, true)).session.menu
        let rerank = try XCTUnwrap(menu.firstIndex { $0.title == MenuEntry.Text.rerank })
        XCTAssertEqual(menu[(rerank + 1)...].prefix(8).map { "\($0.kind):\($0.title)" },
                       ["separator:", "header:已開啟的詞包", "item:動漫與遊戲詞", "item:資訊與 AI 詞", "item:美妝與保養詞", "item:迷因與實況用語", "item:醫學與藥品詞", "separator:"])
    }

    /// docs/spec/lexicon-and-packs.md §4.3, the fall-back: with all five on and only medical-add.tsv broken, dropping ACG, IT, beauty and then meme still fails and dropping medical works, so the menu names
    /// the other four and the stored medical choice stays on. Builds: combined, no packs, drop ACG, drop IT, drop beauty, drop meme, drop medical.
    func testBrokenMedicalFileKeepsTheOtherPacks() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.beautyPackRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.memePackRow.write(to: packs.appendingPathComponent("meme-add.tsv"), atomically: true, encoding: .utf8)
        try "not a row\n".write(to: packs.appendingPathComponent("medical-add.tsv"), atomically: true, encoding: .utf8)
        let medical = MemoryMedicalPackStore(true)
        let shell = packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true), beauty: MemoryBeautyPackStore(true), meme: MemoryMemePackStore(true), medical: medical)
        XCTAssertNotNil(shell.engine)
        XCTAssertEqual(shell.packMask, 29 | CoreEngine.packMedical)
        XCTAssertEqual(shell.loadedPackMask, 29, "only the broken pack is dropped")
        XCTAssertEqual(shell.engineBuilds, 7, "combined, no packs, drop ACG, IT, beauty, meme (each still broken), drop medical (works)")
        XCTAssertEqual(Controller(shell).session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞", "迷因與實況用語"])
        XCTAssertTrue(shell.medicalPackOn, "Settings keeps showing the stored choice")
        XCTAssertEqual(medical.medicalPack, true)
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §4.3: the menu has one non-clickable line naming the packs the engine loaded, in the settings order; none loaded, no line.
    func testPackLineNamesTheLoadedPacks() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        let line = { (acg: Bool, it: Bool) -> [String]? in
            let c = Controller(self.packShell(acg: MemoryAcgPackStore(acg), it: MemoryItPackStore(it)))
            return c.session.menu.packLines
        }
        XCTAssertEqual(line(true, true), ["動漫與遊戲詞", "資訊與 AI 詞"])
        XCTAssertEqual(line(true, false), ["動漫與遊戲詞"])
        XCTAssertEqual(line(false, true), ["資訊與 AI 詞"])
        XCTAssertNil(line(false, false), "no pack, no line")
    }

    /// docs/spec/lexicon-and-packs.md §4.2 (the menu test with the third pack): all on, each one alone, two of three and none, in the settings order (ACG, IT, beauty); the
    /// beauty pack follows its own switch and an off beauty pack is not named although its file is there.
    func testPackLineNamesTheBeautyPackInSettingsOrder() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.beautyPackRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        let line = { (acg: Bool, it: Bool, beauty: Bool) -> [String]? in
            let c = Controller(self.packShell(acg: MemoryAcgPackStore(acg), it: MemoryItPackStore(it), beauty: MemoryBeautyPackStore(beauty)))
            return c.session.menu.packLines
        }
        XCTAssertEqual(line(true, true, true), ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞"])
        XCTAssertEqual(line(false, false, true), ["美妝與保養詞"], "only beauty")
        XCTAssertEqual(line(true, false, false), ["動漫與遊戲詞"], "only ACG")
        XCTAssertEqual(line(false, true, false), ["資訊與 AI 詞"], "only IT")
        XCTAssertEqual(line(true, false, true), ["動漫與遊戲詞", "美妝與保養詞"])
        XCTAssertEqual(line(true, true, false), ["動漫與遊戲詞", "資訊與 AI 詞"], "beauty off, its file is there")
        XCTAssertNil(line(false, false, false), "no pack, no line")
        let menu = Controller(packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true), beauty: MemoryBeautyPackStore(true))).session.menu
        let rerank = try XCTUnwrap(menu.firstIndex { $0.title == MenuEntry.Text.rerank })
        XCTAssertEqual(menu[(rerank + 1)...].prefix(6).map { "\($0.kind):\($0.title)" },
                       ["separator:", "header:已開啟的詞包", "item:動漫與遊戲詞", "item:資訊與 AI 詞", "item:美妝與保養詞", "separator:"], "the section follows 語意校正")
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §7.2: the quote pack (off by default) is named when its switch is on, right after ACG (the settings order), and alone
    /// when it is the only pack on; an off quote pack is not named although its file is there.
    func testPackLineNamesTheQuotePackAfterAcg() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try "ㄋㄧˇ-ㄏㄠˇ\t倪好\t0.0\tquotes\n".write(to: packs.appendingPathComponent("quotes-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        let line = { (acg: Bool, quote: Bool, it: Bool) -> [String]? in
            let c = Controller(self.packShell(acg: MemoryAcgPackStore(acg), it: MemoryItPackStore(it), quote: MemoryQuotePackStore(quote)))
            return c.session.menu.packLines
        }
        XCTAssertEqual(line(true, true, true), ["動漫與遊戲詞", "經典台詞", "資訊與 AI 詞"])
        XCTAssertEqual(line(false, true, false), ["經典台詞"], "only quotes")
        XCTAssertEqual(line(true, false, true), ["動漫與遊戲詞", "資訊與 AI 詞"], "quotes off, its file is there")
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §9.3 (the menu test with four packs): all four on list in the settings order (ACG, IT, beauty, meme); the meme pack follows its own switch
    /// and an off meme pack is not named although its file is there.
    func testPackLineNamesTheMemePackLast() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.beautyPackRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.memePackRow.write(to: packs.appendingPathComponent("meme-add.tsv"), atomically: true, encoding: .utf8)
        let line = { (acg: Bool, it: Bool, beauty: Bool, meme: Bool) -> [String]? in
            let c = Controller(self.packShell(acg: MemoryAcgPackStore(acg), it: MemoryItPackStore(it), beauty: MemoryBeautyPackStore(beauty), meme: MemoryMemePackStore(meme)))
            return c.session.menu.packLines
        }
        XCTAssertEqual(line(true, true, true, true), ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞", "迷因與實況用語"])
        XCTAssertEqual(line(false, false, false, true), ["迷因與實況用語"], "only meme")
        XCTAssertEqual(line(true, true, true, false), ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞"], "meme off, its file is there")
        XCTAssertEqual(line(false, true, false, true), ["資訊與 AI 詞", "迷因與實況用語"])
        XCTAssertNil(line(false, false, false, false), "no pack, no line")
        let menu = Controller(packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true), beauty: MemoryBeautyPackStore(true), meme: MemoryMemePackStore(true))).session.menu
        let rerank = try XCTUnwrap(menu.firstIndex { $0.title == MenuEntry.Text.rerank })
        XCTAssertEqual(menu[(rerank + 1)...].prefix(7).map { "\($0.kind):\($0.title)" },
                       ["separator:", "header:已開啟的詞包", "item:動漫與遊戲詞", "item:資訊與 AI 詞", "item:美妝與保養詞", "item:迷因與實況用語", "separator:"], "the section follows 語意校正")
    }

    /// docs/spec/lexicon-and-packs.md §4.3, the fall-back: with all four on and only meme-add.tsv broken, dropping ACG, IT and then beauty still fails and dropping meme works, so the
    /// menu names ACG, IT and beauty, and the stored meme choice stays on and is not rewritten. Builds: combined, no packs, drop ACG, drop IT, drop beauty, drop meme.
    func testBrokenMemeFileKeepsTheOtherPacks() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.beautyPackRow.write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        try "not a row\n".write(to: packs.appendingPathComponent("meme-add.tsv"), atomically: true, encoding: .utf8)
        let meme = MemoryMemePackStore(true)
        let shell = packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true), beauty: MemoryBeautyPackStore(true), meme: meme)
        XCTAssertNotNil(shell.engine)
        XCTAssertEqual(shell.packMask, 29)
        XCTAssertEqual(shell.loadedPackMask, 21, "only the broken pack is dropped")
        XCTAssertEqual(shell.engineBuilds, 6, "combined, no packs, drop ACG (still broken), drop IT (still broken), drop beauty (still broken), drop meme (works)")
        XCTAssertEqual(Controller(shell).session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞", "美妝與保養詞"])
        XCTAssertTrue(shell.memePackOn, "Settings keeps showing the stored choice")
        XCTAssertEqual(meme.memePack, true)
    }

    /// docs/spec/lexicon-and-packs.md §4.3, the fall-back: with all three on and only beauty-add.tsv broken, dropping ACG and then IT still fails and dropping beauty works, so the
    /// menu names ACG and IT only, and the stored beauty choice stays on and is not rewritten. Builds: combined, no packs, drop ACG, drop IT, drop beauty.
    func testBrokenBeautyFileKeepsAcgAndIt() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try "not a row\n".write(to: packs.appendingPathComponent("beauty-add.tsv"), atomically: true, encoding: .utf8)
        let beauty = MemoryBeautyPackStore(true)
        let shell = packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true), beauty: beauty)
        XCTAssertNotNil(shell.engine)
        XCTAssertEqual(shell.packMask, 21)
        XCTAssertEqual(shell.loadedPackMask, 5, "only the broken pack is dropped")
        XCTAssertEqual(shell.engineBuilds, 5, "combined, no packs, drop ACG (still broken), drop IT (still broken), drop beauty (works)")
        XCTAssertEqual(Controller(shell).session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞"])
        XCTAssertTrue(shell.beautyPackOn, "Settings keeps showing the stored choice")
        XCTAssertEqual(beauty.beautyPack, true)
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §4.3: a broken it-add.tsv fails the pack build; the retry drops that pack, and this fixture has no acg-add.tsv either, so
    /// neither pack is loaded and the menu names none, while both stored choices (what Settings shows) stay on and are not rewritten. Fails if the line reads acgPackOn / itPackOn.
    func testBrokenItPackDropsBothPacksFromTheMenuLine() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "not a row\n".write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        let acg = MemoryAcgPackStore(true), it = MemoryItPackStore(true)
        let shell = packShell(acg: acg, it: it)
        XCTAssertNotNil(shell.engine, "the pack-less retry built an engine")
        XCTAssertEqual(shell.loadedPackMask, 0)
        let c = Controller(shell)
        XCTAssertNil(c.session.menu.packLines)
        XCTAssertTrue(shell.acgPackOn && shell.itPackOn, "Settings keeps showing the stored choices")
        XCTAssertEqual(acg.acgPack, true)
        XCTAssertEqual(it.itPack, true)
    }

    private func packShell3(quote: Bool) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(true), quotePackStore: MemoryQuotePackStore(quote), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), itPackStore: MemoryItPackStore(true))
    }

    /// Fall-back order when the combined build fails: with the quote switch on (mask 23) and only quotes-add.tsv broken, the no-pack build works
    /// (so a pack is at fault), then dropping one pack at a time keeps the healthy ones: ACG and IT stay loaded (mask 5), the menu names both.
    func testBrokenQuotesFileKeepsAcgAndIt() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "ㄉㄧㄥˋ-ㄩㄢˊ-ㄊㄤˊ\t訂源堂\t-7.04116568\tacg\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        try TestData.itPackRow.write(to: packs.appendingPathComponent("it-add.tsv"), atomically: true, encoding: .utf8)
        try "not a row\n".write(to: packs.appendingPathComponent("quotes-add.tsv"), atomically: true, encoding: .utf8)
        let shell = packShell3(quote: true)
        XCTAssertNotNil(shell.engine)
        XCTAssertEqual(shell.packMask, 31, "ACG, quotes, IT, meme and beauty (the meme and beauty files are not there, so they are never loaded)")
        XCTAssertEqual(shell.loadedPackMask, 5, "only the broken pack is dropped")
        XCTAssertEqual(shell.engineBuilds, 4, "combined, no packs, drop ACG (still broken), drop quotes (works)")
        let c = Controller(shell)
        XCTAssertEqual(c.session.menu.packLines, ["動漫與遊戲詞", "資訊與 AI 詞"])
        XCTAssertTrue(shell.quotePackOn, "the stored choice is untouched")
    }

    /// docs/spec/lexicon-and-packs.md §4.3: with only one pack on and its file broken there is no single drop to try, so the no-pack probe is kept as the
    /// engine: two builds (combined, no packs), not a third no-pack build; typing works and the menu names no pack.
    func testOnlyPackBrokenKeepsTheProbeEngine() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "not a row\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        let shell = packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(false))
        XCTAssertEqual(shell.packMask, CoreEngine.packACG, "only the ACG switch is on")
        XCTAssertNotNil(shell.engine)
        XCTAssertEqual(shell.engineBuilds, 2, "combined, then the no-pack probe kept as the engine")
        XCTAssertEqual(shell.loadedPackMask, 0)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertNil(c.session.menu.packLines)
        XCTAssertEqual(c.type("su3cl3"), Array(repeating: true, count: 6))
        XCTAssertEqual(c.client.marked, "你好")
    }

    /// docs/spec/lexicon-and-packs.md §4.3: two switches on but only one pack file there (ACG broken, no it-add.tsv): the missing file cannot be at fault, so
    /// this is the single-pack case: two builds, the probe kept, loaded mask 0. (Dropping IT first would have rebuilt the broken ACG once more for nothing.)
    func testOnePresentPackBrokenWithAnotherFileMissingKeepsTheProbeEngine() throws {
        let packs = resources.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "not a row\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        XCTAssertFalse(FileManager.default.fileExists(atPath: packs.appendingPathComponent("it-add.tsv").path))
        let shell = packShell(acg: MemoryAcgPackStore(true), it: MemoryItPackStore(true))
        XCTAssertEqual(shell.packMask, CoreEngine.packACG | CoreEngine.packIT)
        XCTAssertNotNil(shell.engine)
        XCTAssertEqual(shell.engineBuilds, 2, "combined, then the no-pack probe kept as the engine")
        XCTAssertEqual(shell.loadedPackMask, 0)
        XCTAssertTrue(shell.itPackOn, "the stored choice is untouched")
    }

    /// A build failure that is not a pack's (a broken overlay-add.tsv in the data directory): the combined build and the no-pack build both
    /// fail, and the shell gives up after exactly those two builds, with no engine.
    func testBrokenNonPackFileStopsAfterTwoBuilds() throws {
        let overlay = resources.appendingPathComponent("overlay-add.tsv")
        try FileManager.default.removeItem(at: overlay)
        try "not a row\n".write(to: overlay, atomically: true, encoding: .utf8)
        let shell = packShell3(quote: true)
        XCTAssertNil(shell.engine)
        XCTAssertEqual(shell.engineBuilds, 2)
    }

    func testSwitchingLayoutCommitsThenUsesTheNewLayout() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3")
        c.session.selectLayout(.eten)
        XCTAssertEqual(c.client.text, "你")
        XCTAssertEqual(c.client.marked, "")
        c.type("ne3hz3")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你你好")
        c.session.selectLayout(.standard)
        c.type("su3cl3")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你你好你好")
        // The engine keeps the profile (TextEdit: formal).
        c.type(Row131.standardKeys)
        c.press(Keys.enter)
        XCTAssertTrue(c.client.text.hasSuffix(Row131.formal))
    }
}

extension Array where Element == MenuEntry {
    /// docs/spec/lexicon-and-packs.md §4.2: the pack lines under the menu's 已開啟的詞包 section header, or nil when the menu has no such section.
    /// Fails the calling test when the section is malformed: not one header between two separators, a header or pack line that is clickable,
    /// checked or empty, or a separator or 已開啟的詞包 title left in a menu without the section.
    var packLines: [String]? {
        guard let h = firstIndex(where: { $0.kind == .header }) else {
            XCTAssertFalse(contains { $0.kind == .separator }, "no pack section, no separator")
            XCTAssertFalse(contains { $0.title.hasPrefix(MenuEntry.Text.packsHeader) }, "no pack section, no 已開啟的詞包 line")
            return nil
        }
        XCTAssertEqual(self[h].title, MenuEntry.Text.packsHeader)
        XCTAssertEqual(filter { $0.kind == .header }.count, 1, "one header")
        XCTAssertEqual(filter { $0.kind == .separator }.count, 2, "a separator before the header and one after the last pack, no other")
        XCTAssertTrue(h > 0 && self[h - 1].kind == .separator, "a separator right before the header")
        guard let end = self[(h + 1)...].firstIndex(where: { $0.kind != .item }), self[end].kind == .separator else {
            XCTFail("a separator after the last pack line")
            return nil
        }
        let lines = self[h ..< end]
        XCTAssertGreaterThan(lines.count, 1, "at least one pack line")
        for e in lines {
            XCTAssertNil(e.action, "\(e.title): not clickable")
            XCTAssertFalse(e.checked, "\(e.title): no checkmark")
            XCTAssertFalse(e.title.isEmpty)
        }
        return lines.dropFirst().map(\.title)
    }
}
