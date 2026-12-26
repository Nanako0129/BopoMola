import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// 從游標右側選字 (docs/spec/keys-and-composition.md §6.1, docs/spec/macos-shell.md §9.3): the preference, its default, the settings
/// window and every engine `build()` makes. The range itself is the core's (core/tests/engine_candidate_forward.rs).
@MainActor
final class CandidateForwardShellTests: XCTestCase {
    private var resources: URL!
    private let left: UInt16 = 123

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ store: MemoryCandidateOrientationStore) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
              quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: store,
              rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
              appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
    }

    /// 你好 typed, the cursor between the two characters, then Space: the window's first item.
    private func firstItemBetween(_ c: Controller) -> String? {
        c.type("su3cl3")
        XCTAssertEqual(c.client.marked, "你好")
        c.press(left)
        c.press(Keys.space)
        XCTAssertTrue(c.panel.visible)
        let first = c.panel.items.first
        c.press(Keys.esc)
        c.press(Keys.esc)
        return first
    }

    func testDefaultOffThenTheNextWindowFollowsTheSetting() {
        let store = MemoryCandidateOrientationStore()
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertFalse(model.candidateForward)
        XCTAssertNil(store.candidateForward, "an untouched setting writes nothing")
        XCTAssertEqual(firstItemBetween(c), "你", "off: the words ending at the cursor")
        model.setCandidateForward(true)
        XCTAssertEqual(store.candidateForward, true)
        XCTAssertTrue(model.candidateForward)
        XCTAssertEqual(firstItemBetween(c), "好", "on: the words starting at the cursor")
        model.setCandidateForward(false)
        XCTAssertEqual(store.candidateForward, false)
        XCTAssertEqual(firstItemBetween(c), "你")
    }

    func testAnOpenWindowKeepsItsRangeAndAPickMovesTheCursor() {
        let shell = makeShell(MemoryCandidateOrientationStore(candidateForward: true))
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        c.type("su3cl3")
        c.press(left)
        c.press(Keys.space)
        XCTAssertEqual(c.panel.items.first, "好")
        let items = c.panel.items
        model.setCandidateForward(false)
        XCTAssertEqual(c.panel.items, items, "the open window is not touched")
        XCTAssertTrue(c.panel.visible)
        c.press(Keys.enter)
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertFalse(c.panel.visible)
        guard case .mark(_, let cursor, _)? = c.client.calls.last else { return XCTFail("the composition is shown") }
        XCTAssertEqual(cursor, 2, "the pick moves the cursor to the end of its span")
    }

    func testEveryEngineBuildReceivesIt() {
        let store = MemoryCandidateOrientationStore(candidateForward: true)
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        XCTAssertTrue(model.candidateForward, "a saved value is read")
        let c = Controller(shell)
        c.session.activate()
        model.selectLayout(.eten)
        model.selectLayout(.standard)
        XCTAssertEqual(firstItemBetween(c), "好", "the engine keeps the setting through a layout change")
        let fresh = Controller(makeShell(store))
        fresh.session.activate()
        XCTAssertEqual(firstItemBetween(fresh), "好", "and so has a new shell")
    }
}
