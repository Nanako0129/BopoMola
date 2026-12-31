import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// 用 Ctrl 打全形標點 (docs/spec/keys-and-composition.md §4.1.1, docs/spec/macos-shell.md §9.3): the preference, its default, the settings
/// window and every engine `build()` makes. The keys themselves are the core's (core/tests/engine_ctrl_punct.rs).
@MainActor
final class CtrlPunctShellTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ store: MemoryHalfPunctStore, english: MemoryEnglishStore = MemoryEnglishStore()) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: english, acgPackStore: MemoryAcgPackStore(),
              quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
              candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(),
              profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
              halfPunctStore: store)
    }

    /// 你 typed, then Ctrl+, : whether the key was taken and what the composition shows; Esc twice clears it.
    private func ctrlComma(_ c: Controller) -> (handled: Bool, marked: String) {
        c.type("su3")
        let handled = c.press(Keys.code(for: ","), flags: .control)
        let marked = c.client.marked
        c.press(Keys.esc)
        c.press(Keys.esc)
        return (handled, marked)
    }

    func testDefaultOffThenTheNextKeyFollowsTheSetting() {
        let store = MemoryHalfPunctStore()
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertFalse(model.ctrlPunct)
        XCTAssertNil(store.ctrlPunct, "an untouched setting writes nothing")
        XCTAssertEqual(SettingsModel.ctrlPunctTitle, "用 Ctrl 打全形標點")
        let off = ctrlComma(c)
        XCTAssertFalse(off.handled, "off: the app gets Ctrl+,")
        XCTAssertEqual(off.marked, "你")
        model.setCtrlPunct(true)
        XCTAssertEqual(store.ctrlPunct, true)
        XCTAssertTrue(model.ctrlPunct)
        let on = ctrlComma(c)
        XCTAssertTrue(on.handled)
        XCTAssertEqual(on.marked, "你，", "on: the full-width mark goes into the composition")
        model.setCtrlPunct(false)
        XCTAssertEqual(store.ctrlPunct, false)
        XCTAssertFalse(ctrlComma(c).handled)
    }

    func testCtrlShiftKeysAndCtrlBackslash() {
        let shell = makeShell(MemoryHalfPunctStore(ctrlPunct: true))
        let c = Controller(shell)
        c.session.activate()
        XCTAssertTrue(c.press(Keys.code(for: "/"), flags: [.control, .shift]))
        XCTAssertEqual(c.client.marked, "？")
        XCTAssertTrue(c.press(Keys.code(for: "\\"), flags: .control), "Ctrl+\\ stays 、 as before")
        XCTAssertEqual(c.client.marked, "？、")
        XCTAssertFalse(c.press(Keys.code(for: "a"), flags: .control), "other Ctrl keys still reach the app")
        XCTAssertEqual(c.client.marked, "？、")
    }

    /// An open English run ends and the mark goes in behind it (issue 687): passed on, the key let the app write its own comma over the marked text, and the
    /// next key brought the run back.
    func testAnOpenEnglishRunEndsAndTheMarkGoesIn() {
        let c = Controller(makeShell(MemoryHalfPunctStore(ctrlPunct: true), english: MemoryEnglishStore(overwrite: true)))
        c.session.activate()
        c.type("hello")
        XCTAssertEqual(c.client.marked, "hello", "premise: the letters are an English run")
        XCTAssertTrue(c.press(Keys.code(for: ","), flags: .control), "the app does not get the key")
        XCTAssertEqual(c.client.marked, "hello，")
        c.type("w")
        XCTAssertTrue(c.client.marked.hasPrefix("hello，"), "the next key goes on behind the mark: \(c.client.marked)")
        XCTAssertFalse(c.client.marked.contains("hellow"))
        XCTAssertEqual(c.client.text, "", "nothing was sent")
    }

    func testEveryEngineBuildReceivesIt() {
        let store = MemoryHalfPunctStore(ctrlPunct: true)
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        XCTAssertTrue(model.ctrlPunct, "a saved value is read")
        let c = Controller(shell)
        c.session.activate()
        model.selectLayout(.eten)
        model.selectLayout(.standard)
        XCTAssertEqual(ctrlComma(c).marked, "你，", "the engine keeps the setting through a layout change")
        let fresh = Controller(makeShell(store))
        fresh.session.activate()
        XCTAssertEqual(ctrlComma(fresh).marked, "你，", "and so has a new shell")
    }
}
