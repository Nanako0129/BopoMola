import AppKit
import Carbon.HIToolbox
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Cross-platform two-level symbol menu (SYMBOL-MENU-1 §2.4, §4(3), SEC-SM-05):
/// preference default/persistence, S0 `caretRect()` anchoring, all S0 lifecycle teardowns,
/// live `applyBacktickKey(.dot)` close, zero left-context reads in S0 menu, `isSecureInput()` click block,
/// and no spurious mode hint while S0 menu is open.
@MainActor
final class SymbolMenuShellTests: XCTestCase {
    private var resources: URL!
    private let leftShift: UInt16 = 56
    private var time: TimeInterval = 100
    private var uptimeNow: TimeInterval = 0

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(
        _ store: MemoryHalfPunctStore,
        panel: FakePanel = FakePanel(),
        secure: @escaping @MainActor () -> Bool = { false },
        layout: LayoutStore = MemoryLayoutStore(),
        abbreviation: AbbreviationStore = MemoryAbbreviationStore(),
        spacing: SpacingStore = MemorySpacingStore(),
        shift: ShiftToggleStore = MemoryShiftToggleStore(true),
        hint: FakeShiftHint = FakeShiftHint(),
        idleClock: @escaping @MainActor () -> TimeInterval = { 0 }
    ) -> Shell {
        let shell = Shell(
            resources: resources, panel: panel, isSecureInput: secure, layoutStore: layout,
            learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(),
            predictionStore: MemoryPredictionStore(), abbreviationStore: abbreviation,
            englishStore: MemoryEnglishStore(), acgPackStore: MemoryAcgPackStore(),
            quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
            candidateOrientationStore: MemoryCandidateOrientationStore(),
            rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(),
            profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(),
            spacingStore: spacing, shiftToggleStore: shift, shiftHint: hint,
            halfPunctStore: store
        )
        shell.mouseAgo = { 1000 }
        shell.uptime = { [unowned self] in self.uptimeNow }
        shell.idleClock = idleClock
        return shell
    }

    private func tapShift(_ c: Controller) {
        time += 5
        uptimeNow = time
        _ = c.session.handle(Keys.event(leftShift, flags: NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x2), type: .flagsChanged, time: time))
        uptimeNow = time + 0.1
        _ = c.session.handle(Keys.event(leftShift, flags: [], type: .flagsChanged, time: time + 0.1))
    }

    func testDefaultOffReadWriteAndRebuildPreservesSetting() {
        let store = MemoryHalfPunctStore()
        let panel = FakePanel()
        let shell = makeShell(store, panel: panel)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()

        XCTAssertEqual(model.backtickKey, .dot)
        XCTAssertTrue(model.backtickKeyEnabled)
        XCTAssertNil(store.symbolMenu, "untouched setting writes nothing")
        XCTAssertNil(store.backtickKey, "untouched setting writes nothing")

        // Default off: plain backtick inserts · and does not open symbol menu.
        XCTAssertTrue(c.press(Keys.code(for: "`")))
        XCTAssertEqual(c.client.marked, "·")
        XCTAssertFalse(panel.visible)
        c.press(Keys.esc)

        // Enable: plain backtick opens S0 symbol menu; Ctrl+0 and Ctrl+1 pass through.
        model.setBacktickKey(.symbols)
        XCTAssertEqual(store.symbolMenu, true)
        XCTAssertEqual(model.backtickKey, .symbols)
        XCTAssertFalse(c.press(Keys.code(for: "0"), flags: .control), "macOS never claims Ctrl+0")
        XCTAssertFalse(c.press(Keys.code(for: "1"), flags: .control), "macOS never claims Ctrl+1")

        XCTAssertTrue(c.press(Keys.code(for: "`")))
        XCTAssertTrue(panel.visible)
        XCTAssertEqual(panel.selected, 0)
        XCTAssertEqual(c.client.marked, "")

        // Turning off while open closes the symbol menu immediately.
        model.setBacktickKey(.dot)
        XCTAssertEqual(store.symbolMenu, false)
        XCTAssertFalse(panel.visible, "disabling symbolMenu while open closes panel immediately")
        XCTAssertEqual(shell.candidateSelected, -1)

        // Saved true survives layout switch rebuild and fresh Shell creation.
        model.setBacktickKey(.symbols)
        model.selectLayout(.eten)
        model.selectLayout(.standard)
        XCTAssertTrue(c.press(Keys.code(for: "`")))
        XCTAssertTrue(panel.visible)
        c.press(Keys.esc)

        // Flypy/Pinyin disable the toggle in SettingsModel and keep PunctPopup::Leader.
        model.selectLayout(.flypy)
        XCTAssertFalse(model.backtickKeyEnabled)
        XCTAssertTrue(c.press(Keys.code(for: "`")))
        XCTAssertEqual(c.client.marked, "`")
        XCTAssertFalse(panel.visible)
    }

    func testS0UsesCaretRectNotLineRectAndIgnoresStaleLineCache() {
        let store = MemoryHalfPunctStore(symbolMenu: true)
        let panel = FakePanel()
        let shell = makeShell(store, panel: panel)
        let c = Controller(shell)
        c.session.activate()

        // First populate lineCache with a normal composition, then commit/clear it.
        c.type("su3")
        c.press(Keys.esc)
        let lineAsksBefore = c.client.lineAsks
        let caretAsksBefore = c.client.caretAsks
        let wantCaret = NSRect(x: 420, y: 510, width: 2, height: 18)
        c.client.caret = wantCaret

        XCTAssertTrue(c.press(Keys.code(for: "`")))
        XCTAssertTrue(panel.visible)
        XCTAssertEqual(c.client.lineAsks, lineAsksBefore, "S0 symbol menu must call caretRect(), not lineRect(cursor:)")
        XCTAssertEqual(c.client.caretAsks, caretAsksBefore + 1)
        XCTAssertEqual(panel.lineRect, wantCaret, "S0 symbol menu anchors to caretRect(), not stale lineCache")

        // Mouse click descends into category (index 2: 常用符號) and picks a symbol.
        XCTAssertTrue(c.session.candidateSelected(at: 2))
        XCTAssertTrue(panel.visible)
        XCTAssertEqual(c.client.marked, "")
        XCTAssertTrue(c.session.candidateSelected(at: 0))
        XCTAssertFalse(panel.visible)
        XCTAssertFalse(c.client.marked.isEmpty)
    }

    func testAllS0LifecycleResetsCloseMenuAndResetCore() {
        let store = MemoryHalfPunctStore(symbolMenu: true)

        func openS0(_ c: Controller, _ panel: FakePanel) {
            XCTAssertTrue(c.press(Keys.code(for: "`")))
            XCTAssertTrue(panel.visible)
            XCTAssertEqual(c.client.marked, "")
        }

        // 1. deactivate()
        do {
            let panel = FakePanel()
            let shell = makeShell(store, panel: panel)
            let c = Controller(shell)
            c.session.activate()
            openS0(c, panel)
            c.session.deactivate()
            XCTAssertFalse(panel.visible)
            XCTAssertEqual(shell.candidateSelected, -1)
            // Engine was reset: typing a Zhuyin key starts fresh composition instead of being eaten by menu.
            c.session.activate()
            c.type("su3")
            XCTAssertEqual(c.client.marked, "你")
        }

        // 2. commitComposition()
        do {
            let panel = FakePanel()
            let shell = makeShell(store, panel: panel)
            let c = Controller(shell)
            c.session.activate()
            openS0(c, panel)
            c.session.commitComposition()
            XCTAssertFalse(panel.visible)
            XCTAssertEqual(shell.candidateSelected, -1)
            c.type("su3")
            XCTAssertEqual(c.client.marked, "你")
        }

        // 3. claim() (another session becomes owner)
        do {
            let panel = FakePanel()
            let shell = makeShell(store, panel: panel)
            let c1 = Controller(shell)
            let c2 = Controller(shell)
            c1.session.activate()
            openS0(c1, panel)
            c2.session.activate()
            XCTAssertFalse(panel.visible, "claim() must close previous owner's S0 symbol menu")
            XCTAssertEqual(shell.candidateSelected, -1)
            c2.type("su3")
            XCTAssertEqual(c2.client.marked, "你")
        }

        // 4. switchMode (commitThenRebuild)
        do {
            let panel = FakePanel()
            let shell = makeShell(store, panel: panel)
            let c = Controller(shell)
            c.session.activate()
            openS0(c, panel)
            shell.selectLayout(.eten)
            XCTAssertFalse(panel.visible, "commitThenRebuild must close S0 symbol menu")
            XCTAssertEqual(shell.candidateSelected, -1)
        }

        // 5. Unmapped key (F1)
        do {
            let panel = FakePanel()
            let shell = makeShell(store, panel: panel)
            let c = Controller(shell)
            c.session.activate()
            openS0(c, panel)
            XCTAssertFalse(c.press(UInt16(kVK_F1)), "unmapped key passes through")
            XCTAssertFalse(panel.visible, "unmapped key closes S0 symbol menu")
            XCTAssertEqual(shell.candidateSelected, -1)
            c.type("su3")
            XCTAssertEqual(c.client.marked, "你")
        }

        // 6. deinit (owner session released while S0 menu is open)
        do {
            let panel = FakePanel()
            let shell = makeShell(store, panel: panel)
            do {
                let c = Controller(shell)
                c.session.activate()
                openS0(c, panel)
            }
            XCTAssertFalse(panel.visible, "Session.deinit must discard orphan S0 symbol menu")
            XCTAssertEqual(shell.candidateSelected, -1)
        }

        // 7. toggleAscii() across Standard, ETen (!asciiOn), and Standard+Abbreviation (!asciiOn)
        for (layoutMode, abbr) in [(InputMode.standard, false), (InputMode.eten, false), (InputMode.standard, true)] {
            let panel = FakePanel()
            let shell = makeShell(
                store, panel: panel,
                layout: MemoryLayoutStore(layoutMode.rawValue),
                abbreviation: MemoryAbbreviationStore(abbr)
            )
            let c = Controller(shell)
            c.session.activate()
            openS0(c, panel)
            tapShift(c)
            XCTAssertFalse(panel.visible, "toggleAscii() must close S0 symbol menu (layout=\(layoutMode), abbr=\(abbr))")
            XCTAssertEqual(shell.candidateSelected, -1)
            XCTAssertTrue(shell.engineAscii)
        }
    }

    func testSecSm05PrivacyLeftContextSecureInputClickAndModeHint() {
        final class Box<T>: @unchecked Sendable {
            var value: T
            init(_ value: T) { self.value = value }
        }
        let store = MemoryHalfPunctStore(symbolMenu: true)
        let panel = FakePanel()
        let hint = FakeShiftHint()
        let secure = Box(false)
        let now = Box<TimeInterval>(100)
        let shell = makeShell(
            store, panel: panel,
            secure: { secure.value },
            hint: hint,
            idleClock: { now.value }
        )
        let c = Controller(shell)
        c.client.before = "前文內容"
        c.session.activate()

        // Record privacy & mode-hint baselines BEFORE pressing backtick (SEC-SM-05):
        // opening the S0 symbol menu itself must neither read attributedSubstring nor pop 「中」.
        // Use Keys.event(..., characters:) so Session.isTypingKey returns true and exercises showModeHint.
        let requestedBeforeOpen = c.client.requested.count
        let hintsBeforeOpen = hint.shown.count

        // Open S0 symbol menu.
        XCTAssertTrue(c.session.handle(Keys.event(Keys.code(for: "`"), characters: "`")))
        XCTAssertTrue(panel.visible)
        XCTAssertEqual(c.client.requested.count, requestedBeforeOpen, "SEC-SM-05: opening S0 symbol menu must not read attributedSubstring")
        XCTAssertEqual(hint.shown.count, hintsBeforeOpen, "SEC-SM-05: opening S0 symbol menu must not pop 「中」 mode hint")

        // Advance clock past 30s idle threshold while S0 menu is open:
        // navigating/typing inside S0 menu must NOT read attributedSubstring or pop 「中」 mode hint (SEC-SM-05).
        now.value += 60
        XCTAssertTrue(c.session.handle(Keys.event(Keys.code(for: "3"), characters: "3"))) // descend to category 常用符號
        XCTAssertTrue(panel.visible)
        XCTAssertEqual(c.client.requested.count, requestedBeforeOpen, "SEC-SM-05: zero attributedSubstring reads while S0 menu is open")
        XCTAssertEqual(hint.shown.count, hintsBeforeOpen, "SEC-SM-05: no 「中」 mode hint while S0 menu is open")

        // Field turns secure while S0 menu is open -> mouse click is blocked, closes menu, inserts nothing (SEC-SM-05).
        secure.value = true
        XCTAssertFalse(c.session.candidateSelected(at: 0), "SEC-SM-05: isSecureInput() blocks S0 candidateSelected(at:)")
        XCTAssertFalse(panel.visible, "SEC-SM-05: blocked click closes S0 menu")
        XCTAssertEqual(shell.candidateSelected, -1)
        XCTAssertEqual(c.client.marked, "")
        XCTAssertEqual(c.client.text, "")
    }

    func testFlypyFirstComposingKeyWithCandidatesStillShowsModeHint() {
        let store = MemoryHalfPunctStore(symbolMenu: false)
        let panel = FakePanel()
        let hint = FakeShiftHint()
        let shell = makeShell(
            store, panel: panel,
            layout: MemoryLayoutStore(InputMode.flypy.rawValue),
            hint: hint
        )
        let c = Controller(shell)
        c.session.activate()

        let hintsBefore = hint.shown.count
        XCTAssertTrue(c.session.handle(Keys.event(Keys.code(for: "n"), characters: "n")))
        XCTAssertTrue(shell.composing, "Flypy 'n' starts a composition")
        XCTAssertGreaterThanOrEqual(shell.candidateSelected, 0, "Flypy 'n' shows candidate row with selected >= 0")
        XCTAssertEqual(hint.shown.count, hintsBefore + 1, "Normal composing key with candidates must still show 「中」 mode hint")
        XCTAssertEqual(hint.shown.last?.text, "中")
    }

    func testOpeningS0ClearsStaleSpacingPrevWithoutReadingLeftContext() {
        let store = MemoryHalfPunctStore(symbolMenu: true)
        let panel = FakePanel()
        let shell = makeShell(
            store, panel: panel,
            spacing: MemorySpacingStore(true)
        )
        let c = Controller(shell)
        c.session.activate()

        // Type 'a' in English mode -> caches spacingPrev = "a".
        tapShift(c)
        XCTAssertTrue(shell.engineAscii)
        c.client.before = ""
        _ = c.session.handle(Keys.event(Keys.code(for: "a"), characters: "a"))

        // Switch back to Chinese, move caret behind a Han character, then open S0 symbol menu.
        tapShift(c)
        XCTAssertFalse(shell.engineAscii)
        c.client.before = "測試"
        let readsBeforeS0 = c.client.requested.count
        XCTAssertTrue(c.session.handle(Keys.event(Keys.code(for: "`"), characters: "`")))
        XCTAssertTrue(panel.visible)
        XCTAssertEqual(c.client.requested.count, readsBeforeS0, "opening S0 must still perform zero attributedSubstring reads")

        // Switch back to English and type 'b': stale spacingPrev="a" was cleared on S0 open,
        // so English spacing re-reads the Han left context and inserts " b".
        tapShift(c)
        XCTAssertTrue(shell.engineAscii)
        XCTAssertFalse(panel.visible)
        let textBeforeB = c.client.text
        XCTAssertTrue(c.session.handle(Keys.event(Keys.code(for: "b"), characters: "b")))
        XCTAssertEqual(c.client.text, textBeforeB + " b")
    }
}
