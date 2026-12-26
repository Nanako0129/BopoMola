import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// ` 鍵 (docs/spec/keys-and-composition.md §4.1.5, docs/spec/macos-shell.md §9.3): the three choices, the preference and how it reads the older on/off one,
/// a change with the leader or the symbol menu open, a layout change and a rebuilt engine. The leader's keys are the core's (core/tests/engine_key_habit.rs), the
/// symbol menu's shell behavior is in SymbolMenuShellTests.
@MainActor
final class BacktickKeyShellTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ store: MemoryHalfPunctStore, panel: FakePanel = FakePanel()) -> Shell {
        Shell(resources: resources, panel: panel, isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(), acgPackStore: MemoryAcgPackStore(),
              quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
              candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(),
              profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
              halfPunctStore: store)
    }

    private var backtick: UInt16 { Keys.code(for: "`") }

    func testStoredValueAndTheOlderPreference() {
        let rows: [(String?, Bool?, BacktickKey)] = [
            (nil, nil, .dot), (nil, false, .dot), (nil, true, .symbols),
            ("dot", true, .dot), ("leader", true, .leader), ("leader", nil, .leader), ("symbols", false, .symbols), ("symbols", nil, .symbols),
            ("bogus", true, .symbols), ("bogus", nil, .dot), ("", false, .dot),
        ]
        for (stored, menu, want) in rows {
            let store = MemoryHalfPunctStore(symbolMenu: menu, backtickKey: stored)
            let shell = makeShell(store)
            let model = SettingsModel(shell: shell)
            XCTAssertEqual(model.backtickKey, want, "\(stored ?? "nil") \(String(describing: menu))")
            XCTAssertEqual(store.backtickKey, stored, "reading writes nothing")
            XCTAssertEqual(store.symbolMenu, menu, "reading writes nothing")
        }
    }

    func testEachChoiceTypesItsOwnAndSurvivesALayoutChangeAndARebuild() {
        let store = MemoryHalfPunctStore()
        let panel = FakePanel()
        let shell = makeShell(store, panel: panel)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()

        for change in ["none", "layout", "rebuild"] {
            for k in [BacktickKey.leader, .symbols, .dot] {
                model.setBacktickKey(k)
                XCTAssertEqual(store.backtickKey, k.rawValue)
                XCTAssertEqual(store.symbolMenu, k == .symbols, "for an earlier version")
                let before = shell.engine
                switch change {
                case "layout":
                    model.selectLayout(.eten)
                    model.selectLayout(.standard)
                    XCTAssertTrue(shell.engine === before, "premise: a layout change keeps the engine")
                case "rebuild":
                    shell.setAcgPack(!shell.acgPackOn)
                    XCTAssertTrue(shell.engine !== before, "premise: a change of packs makes a new engine")
                default:
                    break
                }
                XCTAssertTrue(c.press(backtick))
                switch k {
                case .leader:
                    XCTAssertEqual(c.client.marked, "`")
                    XCTAssertFalse(panel.visible)
                    XCTAssertTrue(c.press(Keys.code(for: "1")))
                    XCTAssertEqual(c.client.marked, "１")
                    XCTAssertTrue(c.press(backtick))
                    XCTAssertTrue(c.press(Keys.code(for: "1"), flags: .shift))
                    XCTAssertEqual(c.client.marked, "１！")
                case .symbols:
                    XCTAssertTrue(panel.visible)
                    XCTAssertEqual(c.client.marked, "")
                case .dot:
                    XCTAssertEqual(c.client.marked, "·")
                    XCTAssertFalse(panel.visible)
                }
                while !c.client.marked.isEmpty || panel.visible { c.press(Keys.esc) }
            }
        }
        XCTAssertEqual(c.client.text, "", "nothing was sent")
    }

    func testAChangeClosesWhatItNoLongerHas() {
        let panel = FakePanel()
        let shell = makeShell(MemoryHalfPunctStore(backtickKey: "leader"), panel: panel)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()

        c.press(backtick)
        XCTAssertEqual(c.client.marked, "`")
        model.setBacktickKey(.dot)
        XCTAssertEqual(c.client.marked, "", "the open leader closes at once")
        XCTAssertEqual(c.client.text, "")

        model.setBacktickKey(.symbols)
        c.press(backtick)
        XCTAssertTrue(panel.visible)
        model.setBacktickKey(.leader)
        XCTAssertFalse(panel.visible, "the open symbol menu closes at once")
        c.press(backtick)
        XCTAssertEqual(c.client.marked, "`")
        model.setBacktickKey(.symbols)
        XCTAssertEqual(c.client.marked, "", "the open leader closes for the symbol menu too")
    }

    func testDoublePinyinAndHanyuPinyinKeepTheirOwn() {
        for layout in [InputMode.flypy, .pinyin] {
            for k in BacktickKey.allCases {
                let panel = FakePanel()
                let shell = makeShell(MemoryHalfPunctStore(backtickKey: k.rawValue), panel: panel)
                let model = SettingsModel(shell: shell)
                model.selectLayout(layout)
                XCTAssertFalse(model.backtickKeyEnabled)
                XCTAssertEqual(model.backtickKey, k, "the choice is kept")
                let c = Controller(shell)
                c.session.activate()
                XCTAssertTrue(c.press(backtick))
                XCTAssertEqual(c.client.marked, "`", "\(layout) \(k)")
                XCTAssertFalse(panel.visible)
            }
        }
    }
}
