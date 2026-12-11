import AppKit
import XCTest
@testable import ShanjieKit

/// Double Pinyin (雙拼, default Microsoft Double Pinyin) integration inside `ShanjieKit`: menu selection, SettingsModel toggles,
/// key dispatch / Space commit / Enter raw ASCII commit, and rerank wait rules.
@MainActor
final class FlypyShellTests: XCTestCase {
    private var resources: URL!
    private var extraDirs: [URL] = []

    override func setUp() async throws {
        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent("shanjie-flypy-res-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
        if fm.fileExists(atPath: dir.path) {
            try? fm.removeItem(at: dir)
        }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let repoLex = TestData.repo.appendingPathComponent("data/lexicon", isDirectory: true)
        for name in ["mcbpmf-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "rerank-protect.tsv"] {
            let src = repoLex.appendingPathComponent(name)
            if fm.fileExists(atPath: src.path) {
                try fm.createSymbolicLink(at: dir.appendingPathComponent(name), withDestinationURL: src)
            } else if name == "demote.tsv" {
                try Data().write(to: dir.appendingPathComponent(name))
            }
        }
        resources = dir
    }

    override func tearDown() async throws {
        if let dir = resources {
            try? FileManager.default.removeItem(at: dir)
        }
        for dir in extraDirs {
            try? FileManager.default.removeItem(at: dir)
        }
        extraDirs.removeAll()
    }

    private func makeShell(layout: String? = "flypy") -> (Shell, MemoryLayoutStore) {
        let layoutStore = MemoryLayoutStore(layout)
        let shell = Shell(
            resources: resources,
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
            rerankStore: MemoryRerankStore(),
            rerankRunner: HeldRerankRunner(),
            profileModeStore: MemoryProfileModeStore(),
            appProfileStore: MemoryAppProfileStore(),
            fuzzyStore: MemoryFuzzyStore(),
            spacingStore: MemorySpacingStore()
        )
        XCTAssertNotNil(shell.engine)
        return (shell, layoutStore)
    }

    func testMenuAndSettingsModelExposeFlypyAndDisableZhuyinOnlyToggles() {
        let (shell, layoutStore) = makeShell(layout: nil)
        let controller = Controller(shell)
        let model = SettingsModel(shell: shell)

        XCTAssertEqual(shell.layout, .standard)
        XCTAssertTrue(model.englishEnabled)
        XCTAssertTrue(model.candidateForwardEnabled)
        XCTAssertTrue(model.fuzzyAdjacentEnabled)
        XCTAssertTrue(model.fuzzyOneSymEnabled)
        XCTAssertTrue(model.abbreviationEnabled)
        XCTAssertTrue(model.browserFirstSyllableEnabled)

        XCTAssertTrue(controller.session.menu.contains { !$0.title.isEmpty && $0.action == .layout(.flypy) && !$0.checked })

        controller.session.perform(.layout(.flypy))
        XCTAssertEqual(shell.layout, .flypy)
        XCTAssertEqual(layoutStore.layout, "flypy")
        XCTAssertTrue(controller.session.menu.contains { $0.action == .layout(.flypy) && $0.checked })

        XCTAssertFalse(model.englishEnabled, "中英混打 disabled in Flypy")
        XCTAssertFalse(model.candidateForwardEnabled, "從游標右側選字 disabled in Flypy")
        XCTAssertFalse(model.fuzzyAdjacentEnabled, "鄰鍵打錯 disabled in Flypy")
        XCTAssertFalse(model.fuzzyOneSymEnabled, "單一注音打錯 disabled in Flypy")
        XCTAssertFalse(model.abbreviationEnabled, "可省略韻母 disabled in Flypy")
        XCTAssertFalse(model.browserFirstSyllableEnabled, "瀏覽器首字不顯示預測 disabled in Flypy")
        let abbrEntry = controller.session.menu.first { $0.action == .toggleAbbreviation }
        XCTAssertEqual(abbrEntry?.enabled, false)
        controller.session.perform(.layout(.standard))
        XCTAssertTrue(model.candidateForwardEnabled, "從游標右側選字 re-enabled in Standard")
        XCTAssertTrue(model.browserFirstSyllableEnabled)
        controller.session.perform(.togglePrediction)
        XCTAssertFalse(model.browserFirstSyllableEnabled, "瀏覽器首字不顯示預測 disabled when prediction off")
        controller.session.perform(.togglePrediction)
        XCTAssertTrue(model.browserFirstSyllableEnabled)
    }

    func testFlypyTypingSpaceCommitAndEnterRawAscii() {
        let (shell, _) = makeShell(layout: "flypy")
        let controller = Controller(shell)
        controller.session.activate()

        controller.type("nihk")
        XCTAssertEqual(controller.client.marked, "你好")
        XCTAssertTrue(controller.panel.visible)
        XCTAssertEqual(controller.panel.items.first, "你好")
        XCTAssertEqual(controller.panel.selected, 0)

        controller.press(Keys.space)
        XCTAssertEqual(controller.client.text, "你好")
        XCTAssertEqual(controller.client.marked, "")
        XCTAssertFalse(controller.panel.visible)

        controller.type("nihk")
        controller.press(Keys.enter)
        XCTAssertEqual(controller.client.text, "你好nihk")
        XCTAssertEqual(controller.client.marked, "")
    }

    private func makeRerankRig() throws -> (Shell, Controller, HeldRerankRunner) {
        let dir = try XCTUnwrap(TestData.resources())
        extraDirs.append(dir)
        let runner = HeldRerankRunner()
        runner.waitMode = .complete
        let shell = Shell(
            resources: dir,
            panel: FakePanel(),
            isSecureInput: { false },
            layoutStore: MemoryLayoutStore("flypy"),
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
            rerankStore: MemoryRerankStore(true),
            rerankRunner: runner,
            profileModeStore: MemoryProfileModeStore(),
            appProfileStore: MemoryAppProfileStore(),
            spacingStore: MemorySpacingStore()
        )
        XCTAssertNotNil(shell.engine)
        let controller = Controller(shell, bundle: "com.apple.MobileSMS")
        controller.session.activate()
        return (shell, controller, runner)
    }

    func testFlypyRerankWaitRules() throws {
        let flypyKeys = "wodgyixwzlgoqu"

        // 1. Unmodified Space on page 0 item 0 unexpanded waits for rerank and commits reranked text.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(flypyKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1, "premise: live Flypy rerank job is running")
            XCTAssertEqual(shell.candidateSelected, 0)
            XCTAssertEqual(shell.candidateFirst, 0)
            XCTAssertEqual(shell.candidateColumns, 0)
            XCTAssertEqual(c.client.marked, RerankRow.ngram)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 1)
            XCTAssertEqual(c.client.text, RerankRow.reranked)
            runner.drain()
        }

        // 2. Option+Space must not block waiting for rerank.
        do {
            let (_, c, runner) = try makeRerankRig()
            c.type(flypyKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            _ = c.press(Keys.space, flags: .option)
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }

        // 3. Enter commits raw ASCII without waiting for rerank.
        do {
            let (_, c, runner) = try makeRerankRig()
            c.type(flypyKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            XCTAssertTrue(c.press(Keys.enter))
            XCTAssertEqual(runner.waited, 0)
            XCTAssertEqual(c.client.text, flypyKeys)
            runner.drain()
        }

        // 4. Moving selection off item 0 skips rerank wait on Space.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(flypyKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            XCTAssertTrue(c.press(124)) // Right arrow
            XCTAssertEqual(shell.candidateSelected, 1)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }

        // 5. Expanding candidate grid skips rerank wait on Space.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(flypyKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            XCTAssertTrue(c.press(125)) // Down arrow
            XCTAssertGreaterThan(shell.candidateColumns, 0)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }

        // 6. Paging past page 0 skips rerank wait on Space.
        do {
            let (shell, c, runner) = try makeRerankRig()
            c.type(flypyKeys)
            runner.complete()
            XCTAssertEqual(runner.held.count, 1)
            c.type("=")
            XCTAssertGreaterThan(shell.candidateFirst, 0)
            XCTAssertTrue(c.press(Keys.space))
            XCTAssertEqual(runner.waited, 0)
            runner.drain()
        }
    }

    func testFlypyTrailingCompletionPhrasePrefixAndBrowserSwitchInShell() throws {
        let dir = try XCTUnwrap(TestData.resources())
        extraDirs.append(dir)
        let predStore = MemoryPredictionStore(true, browserFirstSyllable: true)
        let shell = Shell(
            resources: dir,
            panel: FakePanel(),
            isSecureInput: { false },
            layoutStore: MemoryLayoutStore("flypy"),
            learningDirectory: nil,
            dialogs: FakeDialogs(),
            demoteStore: MemoryDemoteStore(),
            predictionStore: predStore,
            abbreviationStore: MemoryAbbreviationStore(),
            englishStore: MemoryEnglishStore(overwrite: true),
            acgPackStore: MemoryAcgPackStore(),
            quotePackStore: MemoryQuotePackStore(),
            glassTintStore: MemoryGlassTintStore(),
            candidateOrientationStore: MemoryCandidateOrientationStore(),
            rerankStore: MemoryRerankStore(false),
            rerankRunner: HeldRerankRunner(),
            profileModeStore: MemoryProfileModeStore(),
            appProfileStore: MemoryAppProfileStore(),
            spacingStore: MemorySpacingStore()
        )
        XCTAssertNotNil(shell.engine)

        // BrowserFirstSyllable does not hide Flypy's open candidate bar in Chrome.
        let chromeController = Controller(shell, bundle: "com.google.Chrome")
        chromeController.session.activate()
        chromeController.type("n")
        XCTAssertTrue(chromeController.panel.visible)
        chromeController.press(Keys.esc)
        let passiveFirst = CoreOutput(
            handled: true,
            commit: "",
            preedit: "你",
            cursorUTF16: 1,
            candidates: ["你好"],
            selected: -1,
            columns: 0,
            first: 0,
            total: 1,
            vertical: 0
        )
        XCTAssertFalse(chromeController.session.hidesFirstSyllableRow(passiveFirst))
        chromeController.session.perform(.layout(.pinyin))
        XCTAssertFalse(chromeController.session.hidesFirstSyllableRow(passiveFirst))
        chromeController.session.perform(.layout(.standard))
        XCTAssertTrue(chromeController.session.hidesFirstSyllableRow(passiveFirst))
        chromeController.session.perform(.layout(.flypy))
        XCTAssertFalse(chromeController.session.hidesFirstSyllableRow(passiveFirst))

        // Trailing-key completion in Shell (Microsoft Double Pinyin): nih -> 你好, jnt -> 今天, Space commits 今天.
        chromeController.type("nih")
        XCTAssertEqual(chromeController.client.marked, "你h")
        XCTAssertTrue(chromeController.panel.items.contains("你好"))
        chromeController.press(Keys.esc)

        chromeController.type("jnt")
        XCTAssertTrue(chromeController.client.marked.hasSuffix("t"))
        XCTAssertEqual(chromeController.client.marked.count, 2)
        XCTAssertEqual(chromeController.panel.items.first, "今天")
        XCTAssertTrue(chromeController.press(Keys.space))
        XCTAssertEqual(chromeController.client.text, "今天")

        // Phrase prefix completion on jntm controlled by prediction toggle.
        let model = SettingsModel(shell: shell)
        chromeController.type("jntm")
        XCTAssertEqual(chromeController.panel.items.first, "今天")
        XCTAssertTrue(chromeController.panel.items.contains { $0.hasPrefix("今天") && $0.count > 2 })
        model.setPrediction(false)
        XCTAssertEqual(chromeController.panel.items.first, "今天")
        XCTAssertFalse(chromeController.panel.items.contains { $0.count > 2 })
        model.setPrediction(true)
        XCTAssertTrue(chromeController.panel.items.contains { $0.hasPrefix("今天") && $0.count > 2 })
        chromeController.press(Keys.esc)
    }
}
