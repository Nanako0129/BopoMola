import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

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
        for name in ["mcbpmf-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "rerank-protect.tsv", "english.tsv", "mixed-words.tsv"] {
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

        XCTAssertTrue(controller.session.menu.contains { $0.title == "雙拼" && $0.action == .layout(.flypy) && !$0.checked })

        controller.session.perform(.layout(.flypy))
        XCTAssertEqual(shell.layout, .flypy)
        XCTAssertEqual(layoutStore.layout, "flypy")
        XCTAssertTrue(controller.session.menu.contains { $0.action == .layout(.flypy) && $0.checked })

        XCTAssertTrue(model.englishEnabled, "中英混打 enabled in Flypy")
        XCTAssertTrue(shell.asciiOn, "in-composition ASCII toggle enabled in Flypy")
        let englishEntry = controller.session.menu.first { $0.action == .toggleEnglish }
        XCTAssertEqual(englishEntry?.enabled, true)
        XCTAssertFalse(model.englishRawPreeditEnabled, "未完成音節顯示原始按鍵 disabled in Flypy")
        XCTAssertFalse(model.englishOverwriteEnabled, "重打同一個位置算英文 disabled in Flypy")
        XCTAssertFalse(model.englishKeyOrderEnabled, "依按鍵順序判斷英文 disabled in Flypy")
        XCTAssertFalse(model.englishReversalGuardEnabled, "快打時鍵序顛倒不當英文 disabled in Flypy")
        XCTAssertFalse(model.digitReorderZhuyinFirstEnabled, "數字鍵順序顛倒時優先當注音 disabled in Flypy")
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

    func testFlypyEnglishMixedRunSetAsciiMixedWordsAndRawCandidatesInShell() throws {
        let dir = try XCTUnwrap(TestData.resources())
        extraDirs.append(dir)
        var uptimeNow: TimeInterval = 100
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
            rerankStore: MemoryRerankStore(false),
            rerankRunner: HeldRerankRunner(),
            profileModeStore: MemoryProfileModeStore(),
            appProfileStore: MemoryAppProfileStore(),
            spacingStore: MemorySpacingStore(),
            shiftToggleStore: MemoryShiftToggleStore(true)
        )
        shell.mouseAgo = { 1000 }
        shell.uptime = { uptimeNow }
        XCTAssertNotNil(shell.engine)

        let c = Controller(shell, bundle: "com.example.App")
        c.session.activate()

        // 1. Shift+letter opens an English run inside Flypy, applies official writing, and decodes mixed words (`CP值`).
        XCTAssertTrue(c.press(8, flags: .shift)) // 'c' keyCode 8 + Shift -> 'C'
        c.type("p")
        XCTAssertEqual(c.client.marked, "Cp")
        XCTAssertTrue(c.press(Keys.space))
        XCTAssertEqual(c.client.marked, "Cp")
        c.type("vi")
        XCTAssertEqual(c.client.marked, "CP值")
        XCTAssertTrue(c.press(Keys.space))
        XCTAssertEqual(c.client.text, "CP值")
        XCTAssertEqual(c.client.marked, "")

        // 2. Shift tap sets ASCII state in Flypy while keeping ongoing Chinese composition and verbatim casing.
        c.type("nihk")
        XCTAssertEqual(c.client.marked, "你好")
        uptimeNow += 5
        let leftShift: UInt16 = 56
        let downFlags = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x2)
        XCTAssertFalse(c.session.handle(Keys.event(leftShift, flags: downFlags, type: .flagsChanged, time: uptimeNow)))
        uptimeNow += 0.1
        XCTAssertFalse(c.session.handle(Keys.event(leftShift, flags: [], type: .flagsChanged, time: uptimeNow)))
        XCTAssertTrue(shell.engineAscii)
        XCTAssertEqual(c.client.marked, "你好")

        c.type("macos")
        XCTAssertEqual(c.client.marked, "你好macos")
        XCTAssertFalse(c.panel.visible)
        XCTAssertTrue(c.press(Keys.space))
        XCTAssertEqual(c.client.marked, "你好macos ")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "CP值你好macos ")

        // Tap Shift back to Chinese mode.
        uptimeNow += 5
        XCTAssertFalse(c.session.handle(Keys.event(leftShift, flags: downFlags, type: .flagsChanged, time: uptimeNow)))
        uptimeNow += 0.1
        XCTAssertFalse(c.session.handle(Keys.event(leftShift, flags: [], type: .flagsChanged, time: uptimeNow)))
        XCTAssertFalse(shell.engineAscii)

        // 3. Raw-key English candidates (`github` -> `GitHub`, `macos` -> `macOS`, `Enter` -> raw ASCII).
        c.type("github")
        XCTAssertEqual(c.client.marked, "github")
        XCTAssertEqual(c.panel.items.first, "GitHub")
        XCTAssertTrue(c.press(Keys.space))
        XCTAssertEqual(c.client.text, "CP值你好macos GitHub")

        c.type("macos")
        XCTAssertEqual(c.client.marked, "macos")
        XCTAssertEqual(c.panel.items.first, "macOS")
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "CP值你好macos GitHubmacos")

        c.type("code")
        XCTAssertEqual(c.panel.items.first, "錯的")
        XCTAssertTrue(c.panel.items.contains("code"))
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "CP值你好macos GitHubmacoscode")

        // 4. Tab / Shift+Tab + Space on Shift-run prediction row (`predAsync` default ON) and direct lowercase mixed words (`prvi`, `vegeprvi`).
        XCTAssertTrue(c.press(8, flags: .shift))  // 'C'
        XCTAssertTrue(c.press(35, flags: .shift)) // 'P'
        XCTAssertEqual(c.client.marked, "CP")
        XCTAssertEqual(c.panel.selected, -1)
        XCTAssertEqual(c.panel.items.first, "CP值")
        XCTAssertTrue(c.press(48))                // Tab enters row
        XCTAssertEqual(c.panel.selected, 0)
        XCTAssertTrue(c.press(Keys.space))        // Space picks CP值 (no commit yet)
        XCTAssertEqual(c.client.marked, "CP值")
        XCTAssertTrue(c.press(Keys.space))        // 2nd Space commits CP值
        XCTAssertEqual(c.client.text, "CP值你好macos GitHubmacoscodeCP值")

        XCTAssertTrue(c.press(8, flags: .shift))
        XCTAssertTrue(c.press(35, flags: .shift))
        XCTAssertTrue(c.press(48, flags: .shift)) // Shift+Tab enters passive row too
        XCTAssertEqual(c.panel.selected, 0)
        c.press(Keys.esc)
        XCTAssertTrue(c.press(Keys.esc))

        c.type("prvi")
        XCTAssertEqual(c.client.marked, "PR值")
        XCTAssertTrue(c.press(Keys.space))
        XCTAssertEqual(c.client.text, "CP值你好macos GitHubmacoscodeCP值PR值")

        c.type("vegeprvi")
        XCTAssertEqual(c.panel.items.first, "這個PR值")
        XCTAssertTrue(c.press(Keys.space))
        XCTAssertEqual(c.client.text, "CP值你好macos GitHubmacoscodeCP值PR值這個PR值")
    }
}
