import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Hanyu Pinyin (漢語拼音 / `Layout::Pinyin = 3`) integration inside `ShanjieKit`:
/// menu selection, SettingsModel toggles (including all 6 fuzzy bits, abbreviation, english,
/// and half-punct `=` bit 22), key dispatch / Space commit / Enter raw ASCII commit,
/// and async rerank wait rules.
@MainActor
final class PinyinShellTests: XCTestCase {
    private var extraDirs: [URL] = []

    override func tearDown() async throws {
        for dir in extraDirs {
            try? FileManager.default.removeItem(at: dir)
        }
        extraDirs.removeAll()
    }

    private func makeShell(layout: String? = "pinyin", rerank: Bool = false, runner: RerankRunner = HeldRerankRunner()) throws -> (Shell, MemoryLayoutStore) {
        let dir = try XCTUnwrap(TestData.resources())
        extraDirs.append(dir)
        let layoutStore = MemoryLayoutStore(layout)
        let shell = Shell(
            resources: dir,
            panel: FakePanel(),
            isSecureInput: { false },
            layoutStore: layoutStore,
            learningDirectory: nil,
            dialogs: FakeDialogs(),
            demoteStore: MemoryDemoteStore(),
            predictionStore: MemoryPredictionStore(),
            abbreviationStore: MemoryAbbreviationStore(),
            englishStore: MemoryEnglishStore(overwrite: true),
            acgPackStore: MemoryAcgPackStore(),
            quotePackStore: MemoryQuotePackStore(),
            glassTintStore: MemoryGlassTintStore(),
            candidateOrientationStore: MemoryCandidateOrientationStore(),
            rerankStore: MemoryRerankStore(rerank),
            rerankRunner: runner,
            profileModeStore: MemoryProfileModeStore(),
            appProfileStore: MemoryAppProfileStore(),
            fuzzyStore: MemoryFuzzyStore(0b11_1111),
            spacingStore: MemorySpacingStore()
        )
        XCTAssertNotNil(shell.engine)
        return (shell, layoutStore)
    }

    func testMenuAndSettingsModelExposePinyinAndDisableUnsupportedTogglesPreservingValues() throws {
        let (shell, layoutStore) = try makeShell(layout: nil)
        let controller = Controller(shell)
        let model = SettingsModel(shell: shell)

        XCTAssertEqual(shell.layout, .standard)
        XCTAssertTrue(model.englishEnabled)
        XCTAssertTrue(model.fuzzySoundEnabled)
        XCTAssertTrue(model.fuzzyAdjacentEnabled)
        XCTAssertTrue(model.fuzzyOneSymEnabled)
        XCTAssertTrue(model.abbreviationEnabled)
        XCTAssertTrue(model.browserFirstSyllableEnabled)
        XCTAssertFalse(model.isHalfPunctBitDisabled(22))
        XCTAssertNil(model.halfPunctLayoutNote)

        XCTAssertTrue(controller.session.menu.contains { $0.title == "漢語拼音" && $0.action == .layout(.pinyin) && !$0.checked })

        controller.session.perform(.layout(.pinyin))
        XCTAssertEqual(shell.layout, .pinyin)
        XCTAssertEqual(layoutStore.layout, "pinyin")
        XCTAssertTrue(controller.session.menu.contains { $0.action == .layout(.pinyin) && $0.checked })

        XCTAssertFalse(model.englishEnabled, "中英混打 disabled in Pinyin")
        XCTAssertFalse(model.fuzzySoundEnabled, "模糊輸入音對 disabled in Pinyin")
        XCTAssertFalse(model.candidateForwardEnabled, "從游標右側選字 disabled in Pinyin")
        XCTAssertFalse(model.fuzzyAdjacentEnabled, "鄰鍵打錯 disabled in Pinyin")
        XCTAssertFalse(model.fuzzyOneSymEnabled, "單一注音打錯 disabled in Pinyin")
        XCTAssertFalse(model.abbreviationEnabled, "可省略韻母 disabled in Pinyin")
        XCTAssertFalse(model.browserFirstSyllableEnabled, "瀏覽器首字不顯示預測 disabled in Pinyin")
        XCTAssertTrue(model.isHalfPunctBitDisabled(22), "= (bit 22) disabled in Pinyin")
        XCTAssertFalse(model.isHalfPunctBitDisabled(26), "' (bit 26) not disabled in Pinyin")
        XCTAssertEqual(model.halfPunctLayoutNote, MenuEntry.Text.halfPunctPinyinNote)
        let abbrEntry = controller.session.menu.first { $0.action == .toggleAbbreviation }
        XCTAssertEqual(abbrEntry?.enabled, false)
        let enEntry = controller.session.menu.first { $0.action == .toggleEnglish }
        XCTAssertEqual(enEntry?.enabled, false)

        // Switching back to Standard preserves stored fuzzy flags and re-enables all controls.
        XCTAssertEqual(model.fuzzyFlags, 0b11_1111)
        controller.session.perform(.layout(.standard))
        XCTAssertEqual(model.fuzzyFlags, 0b11_1111)
        XCTAssertTrue(model.candidateForwardEnabled)
        XCTAssertTrue(model.fuzzySoundEnabled)
        XCTAssertTrue(model.fuzzyAdjacentEnabled)
        XCTAssertTrue(model.fuzzyOneSymEnabled)
        XCTAssertTrue(model.englishEnabled)
        XCTAssertTrue(model.abbreviationEnabled)
        XCTAssertTrue(model.browserFirstSyllableEnabled)
        XCTAssertFalse(model.isHalfPunctBitDisabled(22))
    }

    func testPinyinTypingSpaceCommitAndEnterRawAscii() throws {
        let (shell, _) = try makeShell(layout: "pinyin")
        let controller = Controller(shell)
        controller.session.activate()

        controller.type("nihao")
        XCTAssertEqual(controller.client.marked, "nihao")
        XCTAssertTrue(controller.panel.visible)
        XCTAssertEqual(controller.panel.items.first, "你好")
        XCTAssertEqual(controller.panel.selected, 0)

        controller.press(Keys.space)
        XCTAssertEqual(controller.client.text, "你好")
        XCTAssertEqual(controller.client.marked, "")
        XCTAssertFalse(controller.panel.visible)

        controller.type("nihao")
        controller.press(Keys.enter)
        XCTAssertEqual(controller.client.text, "你好nihao")
        XCTAssertEqual(controller.client.marked, "")
    }

    private func makeRerankRig() throws -> (Shell, Controller, HeldRerankRunner) {
        let runner = HeldRerankRunner()
        runner.waitMode = .complete
        let (shell, _) = try makeShell(layout: "pinyin", rerank: true, runner: runner)
        let controller = Controller(shell, bundle: "com.apple.MobileSMS")
        controller.session.activate()
        return (shell, controller, runner)
    }

    func testPinyinRerankWaitRules() throws {
        let pinyinKeys = "zhengfujuedingfeizhizhexiangjiuguiding"

        // 1. Unmodified Space on page 0 item 0 waits for rerank and commits reranked text.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(pinyinKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1, "premise: live Pinyin rerank job is running")
            XCTAssertEqual(shell.candidateSelected, 0)
            XCTAssertEqual(shell.candidateFirst, 0)
            XCTAssertEqual(shell.candidateColumns, 0)
            XCTAssertEqual(c.client.marked, pinyinKeys)
            XCTAssertEqual(c.panel.items.first, RerankRow.ngram)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 1)
            XCTAssertEqual(c.client.text, RerankRow.reranked)
            runner.drain()
        }

        // 2. Option+Space must not block waiting for rerank.
        do {
            let (_, c, runner) = try makeRerankRig()
            c.type(pinyinKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            _ = c.press(Keys.space, flags: .option)
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }

        // 3. Enter commits raw ASCII without waiting for rerank.
        do {
            let (_, c, runner) = try makeRerankRig()
            c.type(pinyinKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            XCTAssertTrue(c.press(Keys.enter))
            XCTAssertEqual(runner.waited, 0)
            XCTAssertEqual(c.client.text, pinyinKeys)
            runner.drain()
        }

        // 4. Moving selection off item 0 skips rerank wait on Space.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(pinyinKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            XCTAssertTrue(c.press(124)) // Right arrow
            XCTAssertEqual(shell.candidateSelected, 1)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }

        // 5. Paging past page 0 skips rerank wait on Space.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(pinyinKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            c.type("=")
            XCTAssertGreaterThan(shell.candidateFirst, 0)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }
    }
}
