import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

@MainActor
final class RawPreeditShellTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ store: MemoryEnglishStore) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: store, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(),
              glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
              rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
              appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
    }

    func testDefaultOffLiveToggleAndRestart() {
        let store = MemoryEnglishStore()
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertFalse(model.englishRawPreedit)
        XCTAssertNil(store.englishRawPreedit)
        c.type("su")
        XCTAssertEqual(c.client.marked, "ㄋㄧ")
        model.setEnglishRawPreedit(true)
        XCTAssertEqual(store.englishRawPreedit, true)
        XCTAssertEqual(c.client.marked, "su", "update the owning client's composition immediately")
        model.setEnglishRawPreedit(false)
        XCTAssertEqual(c.client.marked, "ㄋㄧ")
        model.setEnglishRawPreedit(true)
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "su")
        XCTAssertEqual(c.client.marked, "")
        let restarted = Controller(makeShell(store))
        restarted.session.activate()
        restarted.type("su")
        XCTAssertEqual(restarted.client.marked, "su")
        restarted.session.deactivate()
        XCTAssertEqual(restarted.client.text, "su", "focus loss sends what is shown")
    }

    func testUnsupportedModesKeepTheChoiceAndRebuiltEnginesReceiveIt() {
        let store = MemoryEnglishStore(rawPreedit: true)
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertTrue(model.englishRawPreeditEnabled)
        model.selectLayout(.eten)
        XCTAssertTrue(model.englishRawPreedit)
        XCTAssertFalse(model.englishRawPreeditEnabled)
        c.type("ne")
        XCTAssertEqual(c.client.marked, "ㄋㄧ")
        c.press(Keys.esc)
        model.selectLayout(.standard)
        c.type("su")
        XCTAssertEqual(c.client.marked, "su")
        c.press(Keys.esc)
        model.setAbbreviation(true)
        XCTAssertFalse(model.englishRawPreeditEnabled)
        c.type("su")
        XCTAssertEqual(c.client.marked, "ㄋㄧ")
        c.press(Keys.esc)
        model.setAbbreviation(false)
        model.setEnglish(false)
        XCTAssertFalse(model.englishRawPreeditEnabled)
        model.setEnglish(true)
        XCTAssertTrue(model.englishRawPreeditEnabled)
        c.session.perform(.toggleAcgPack)
        c.type("su")
        XCTAssertEqual(c.client.marked, "su", "a replacement pack engine receives the saved display setting")
        c.type("3cl3")
        XCTAssertEqual(c.client.marked, "你好", "the original decoder still handles completed syllables")
    }

    /// 首字母用小寫 (docs/spec/english-mixed.md §4.8): off by default and not written, stored when chosen, from the next English run on, and sent to every engine built.
    func testLowerFirstDefaultOffLiveToggleRestartAndConditions() {
        let store = MemoryEnglishStore()
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertFalse(model.englishLowerFirst)
        XCTAssertNil(store.englishLowerFirst)
        c.type("b", flags: .shift)
        XCTAssertEqual(c.client.marked, "B")
        model.setEnglishLowerFirst(true)
        XCTAssertEqual(store.englishLowerFirst, true)
        c.type("ug")
        XCTAssertEqual(c.client.marked, "Bug", "the open run keeps the setting it opened with")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "Bug")
        c.type("b", flags: .shift)
        c.type("ug")
        XCTAssertEqual(c.client.marked, "bug")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "Bugbug")
        c.session.perform(.toggleAcgPack)
        c.type("b", flags: .shift)
        XCTAssertEqual(c.client.marked, "b", "a replacement pack engine receives the saved setting")
        c.press(Keys.esc)

        // Enabled wherever Shift+letter opens an English run; the choice is kept where it is not.
        XCTAssertTrue(model.englishLowerFirstEnabled)
        model.setAbbreviation(true)
        XCTAssertFalse(model.englishLowerFirstEnabled)
        model.selectLayout(.flypy)
        XCTAssertTrue(model.englishLowerFirstEnabled)
        model.selectLayout(.eten)
        XCTAssertFalse(model.englishLowerFirstEnabled)
        model.selectLayout(.standard)
        model.setAbbreviation(false)
        model.setEnglish(false)
        XCTAssertFalse(model.englishLowerFirstEnabled)
        XCTAssertTrue(model.englishLowerFirst)

        model.setEnglish(true)
        let restarted = Controller(makeShell(store))
        restarted.session.activate()
        restarted.type("b", flags: .shift)
        restarted.session.deactivate()
        XCTAssertEqual(restarted.client.text, "b", "focus loss sends what is shown")
    }
}
