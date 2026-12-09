import XCTest
@testable import ShanjieKit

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
}
