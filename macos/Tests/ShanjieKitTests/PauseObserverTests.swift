import AppKit
import XCTest
@testable import ShanjieKit

/// docs/spec/macos-shell.md §2.1: sleep, screens off and a user switch clear what the core keeps of the text, and nothing else. That nothing is kept after the
/// core's trim is the core's own test (core/src/engine/kept_clear_tests.rs).
@MainActor
final class PauseObserverTests: XCTestCase {
    private func makeShell(_ layout: InputMode = .standard, resources: URL? = nil, reranks: RerankRunner = HeldRerankRunner(), preds: PredRunner = HeldPredRunner(),
                           packs: PackBuilder = ImmediatePackBuilder(), center: NotificationCenter = NotificationCenter()) throws -> Shell {
        Shell(resources: try resources ?? XCTUnwrap(TestData.resources()), panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(layout.rawValue),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(),
              glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
              rerankStore: MemoryRerankStore(), rerankRunner: reranks, profileModeStore: MemoryProfileModeStore(),
              appProfileStore: MemoryAppProfileStore(), packBuilder: packs, spacingStore: MemorySpacingStore(),
              predictionAsyncStore: MemoryPredictionAsyncStore(true), predRunner: preds, pauseCenter: center)
    }

    /// Each notification, every time it comes, before `post` returns.
    func testEachNotificationActsInsideThePost() {
        let center = NotificationCenter()
        var n = 0
        var observer: PauseObserver? = PauseObserver(center: center) { n += 1 }
        for (i, name) in [NSWorkspace.willSleepNotification, NSWorkspace.screensDidSleepNotification, NSWorkspace.sessionDidResignActiveNotification].enumerated() {
            center.post(name: name, object: nil)
            XCTAssertEqual(n, 2 * i + 1, name.rawValue)
            center.post(name: name, object: nil)
            XCTAssertEqual(n, 2 * i + 2, name.rawValue)
        }
        center.post(name: NSWorkspace.didWakeNotification, object: nil)
        XCTAssertEqual(n, 6)
        withExtendedLifetime(observer) {}
        observer = nil
        center.post(name: NSWorkspace.willSleepNotification, object: nil)
        XCTAssertEqual(n, 6, "gone with the observer")
    }

    /// A post from another thread is taken on the main thread, not trapped on.
    func testAPostFromAnotherThread() {
        let center = NotificationCenter()
        var n = 0
        let observer = PauseObserver(center: center) { n += 1 }
        let posted = expectation(description: "posted")
        DispatchQueue.global().async {
            center.post(name: NSWorkspace.willSleepNotification, object: nil)
            posted.fulfill()
        }
        wait(for: [posted], timeout: 10)
        XCTAssertTrue(spin { n == 1 })
        withExtendedLifetime(observer) {}
    }

    /// In the middle of a composition, with a rerank and a row job running, a finished pack build waiting and a pressure trim owed: one call to the core and
    /// nothing else; then the rest of the sentence gives what it gives in a shell that was never paused. In all four layouts.
    func testTheCompositionGoesOnAfterAPause() throws {
        let dir = try XCTUnwrap(TestData.resources())
        for (layout, first, rest) in [(InputMode.standard, RerankRow.standardKeys, "su3cl3"), (.eten, RerankRow.etenKeys, "ne3hz3"), (.flypy, "nihk", "wo"),
                                      (.pinyin, "women", "hao")] {
            func run(paused: Bool) throws -> (text: String, seen: [String]) {
                let reranks = HeldRerankRunner(), preds = HeldPredRunner(), packs = HeldPackBuilder()
                let center = NotificationCenter()
                let shell = try makeShell(layout, resources: dir, reranks: reranks, preds: preds, packs: packs, center: center)
                var pressure = 0
                shell.pressureTrimSchedule = { _, _ in pressure += 1 }
                shell.openIdleSchedule = { _, _ in }
                shell.idleTrimSchedule = { _, _ in }
                shell.predSchedule = { _, _ in }
                var cleared = 0, trims = 0
                shell.openIdleTrim = { cleared += 1; return $0.trimMemory() }
                shell.onTrimMemory = { trims += 1 }
                let c = Controller(shell)
                c.session.activate()
                shell.setQuotePack(true)
                c.type(first)
                packs.deliver()
                shell.memoryPressureTrim()
                if paused {
                    XCTAssertTrue(shell.composing && shell.hasReady && shell.pressureTrimOwed, "premise, \(layout)")
                    if layout == .standard || layout == .eten { XCTAssertFalse(reranks.held.isEmpty, "premise, \(layout): a job is running") }
                    let calls = c.client.calls, items = c.panel.items, shows = c.panel.glassTints.count, hides = c.panel.hides
                    let held = (reranks.held.count, preds.held.count)
                    center.post(name: NSWorkspace.willSleepNotification, object: nil)
                    XCTAssertEqual(cleared, 1, "\(layout)")
                    XCTAssertEqual(trims, 0, "\(layout): not the shell's trim")
                    XCTAssertEqual(c.client.calls, calls, "\(layout)")
                    XCTAssertEqual(c.panel.items, items, "\(layout)")
                    XCTAssertTrue(c.panel.glassTints.count == shows && c.panel.hides == hides, "\(layout): the panel was not touched")
                    XCTAssertTrue(shell.composing && shell.hasReady && shell.pressureTrimOwed && pressure == 1, "\(layout)")
                    XCTAssertTrue(reranks.held.count == held.0 && preds.held.count == held.1, "\(layout): the jobs stay")
                }
                var seen: [String] = []
                func note() { reranks.drain(); preds.drain(); seen.append("\(c.client.marked)|\(c.panel.items.joined(separator: ","))") }
                note()
                for k in rest { c.type(String(k)); note() }
                c.press(layout == .standard || layout == .eten ? Keys.enter : Keys.space)
                note()
                packs.flushDisposed()
                return (c.client.text, seen)
            }
            let plain = try run(paused: false), paused = try run(paused: true)
            XCTAssertFalse(plain.text.isEmpty, "premise, \(layout)")
            XCTAssertEqual(paused.text, plain.text, "\(layout)")
            XCTAssertEqual(paused.seen, plain.seen, "\(layout)")
        }
    }

    /// A shell nobody gave a center, as the app makes it, hears the workspace's own; and it goes away with its observer.
    func testTheShellListensToTheWorkspaceByItself() throws {
        var shell: Shell? = Shell(resources: try XCTUnwrap(TestData.resources()), panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                                  learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                                  abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(), acgPackStore: MemoryAcgPackStore(),
                                  quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                                  candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(),
                                  profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        var cleared = 0
        shell?.openIdleTrim = { _ in cleared += 1; return 0 }
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.willSleepNotification, object: nil)
        XCTAssertEqual(cleared, 1)
        weak var gone = shell
        shell = nil
        XCTAssertNil(gone, "the observer does not keep the shell")
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.willSleepNotification, object: nil)
        XCTAssertEqual(cleared, 1)
    }

    func testWithNoCompositionNoEngineAndAFailedCall() throws {
        let shell = try makeShell()
        var codes: [Int32] = [0, 4]
        shell.openIdleTrim = { _ in codes.removeFirst() }
        shell.clearKept()
        XCTAssertEqual(codes, [4], "with nothing composed too")
        let c = Controller(shell)
        c.session.activate()
        c.type("su3")
        shell.clearKept()
        XCTAssertTrue(codes.isEmpty)
        c.type("cl3")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好", "a failed call resets nothing")

        let empty = FileManager.default.temporaryDirectory.appendingPathComponent("shanjie-empty-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: empty, withIntermediateDirectories: true)
        let none = try makeShell(resources: empty)
        XCTAssertNil(none.engine)
        none.openIdleTrim = { _ in XCTFail("no engine to clear"); return 0 }
        none.clearKept()
        XCTAssertNil(none.engine)
    }
}
