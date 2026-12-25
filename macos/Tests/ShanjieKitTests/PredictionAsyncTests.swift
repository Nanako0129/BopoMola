import AppKit
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/macos-shell.md §14: the prediction row computed in the background, with the real core and the real n-gram model in a chat app. The runner and the wait timer
/// are held by the test. The definitions of the two events the timing log counts are those of contract pred-latency-2 §3 item 6: a timeout hide is the wait's 100 ms
/// ending with the row hidden (a later apply that draws it again is still one timeout hide, not a flicker); a flicker is a row hidden by an output that took no new job while
/// its job was still coming, which that job then draws again. The shell's rule makes the second impossible, and the tests assert it is zero.
@MainActor
final class PredictionAsyncTests: XCTestCase {
    static let chatApp = "com.apple.MobileSMS"
    private var resources: URL!
    /// The rerank free counters of the rigs, released once the test is over.
    private var counters: [FreeCounter] = []

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    override func tearDown() async throws {
        counters.forEach { $0.release() }
        counters = []
    }

    private struct Rig {
        var shell: Shell
        var c: Controller
        var runner: HeldPredRunner
        var timers: HeldTimers
    }

    /// `async`: the stored preference (`nil`: absent, which is on); `log`: the timing log's switch; `secure`: secure input.
    private func rig(async: Bool? = true, log: Bool = true, secure: @escaping () -> Bool = { false }) -> Rig {
        let runner = HeldPredRunner(), timers = HeldTimers()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: secure, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(false), rerankRunner: HeldRerankRunner(),
                          profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
                          predictionAsyncStore: MemoryPredictionAsyncStore(async, timingLog: log), predRunner: runner)
        XCTAssertNotNil(shell.engine)
        shell.predSchedule = { ms, fire in timers.schedule(ms, fire) }
        let c = Controller(shell, bundle: Self.chatApp)
        c.session.activate()
        return Rig(shell: shell, c: c, runner: runner, timers: timers)
    }

    /// ㄋㄧˇ typed and its job done: a passive row is on the panel.
    private func withRow(_ r: Rig, file: StaticString = #filePath, line: UInt = #line) {
        r.c.type("su3")
        r.runner.drain()
        XCTAssertTrue(r.shell.rowShown && r.c.panel.visible && !r.c.panel.items.isEmpty && r.c.panel.selected == -1, "premise: a passive row is shown", file: file, line: line)
        XCTAssertFalse(r.shell.predWaiting, "premise: nothing is awaited", file: file, line: line)
    }

    // MARK: the preference and the queue

    /// docs/spec/macos-shell.md §14.1: absent means on, a stored false is off, and it is read when an engine is built.
    func testThePreferenceIsReadWhenTheEngineIsBuiltAndAbsentMeansOn() {
        XCTAssertTrue(rig(async: nil).shell.predictionAsyncOn)
        XCTAssertTrue(rig(async: true).shell.predictionAsyncOn)
        let off = rig(async: false)
        XCTAssertFalse(off.shell.predictionAsyncOn)
        off.c.type("su3")
        XCTAssertEqual(off.runner.received, 0, "off: the row comes with the key, no job is taken")
        XCTAssertTrue(off.c.panel.visible && !off.c.panel.items.isEmpty, "off: the key's own output carries the row")
    }

    /// The key never waits for the row: its output has none, one job runs at a time and the latest waits, and the applied job draws the row.
    func testTheKeyDrawsTheCompositionAtOnceAndTheJobDrawsTheRow() {
        let r = rig()
        r.c.type("su3")
        XCTAssertFalse(r.c.client.marked.isEmpty, "the composition is drawn")
        XCTAssertFalse(r.c.panel.visible, "no row yet: nothing was on screen to keep")
        XCTAssertEqual(r.runner.received, 1, "one job at a time: the later ones wait")
        XCTAssertEqual(r.runner.held.count, 1)
        r.runner.complete()  // the first job, taken keys ago: stale (code 5), changes nothing
        XCTAssertFalse(r.c.panel.visible)
        XCTAssertEqual(r.runner.received, 2, "the waiting job starts once the first is done")
        r.runner.complete()
        XCTAssertTrue(r.c.panel.visible && !r.c.panel.items.isEmpty && r.c.panel.selected == -1, "the job's apply draws the row")
        XCTAssertGreaterThanOrEqual(r.shell.predTaken, 2, "a job per key that left one")
    }

    // MARK: the waiting state (contract §1.7, §3 item 6)

    /// A new job while a row is on screen: the row stays, drawn, and a click on it picks nothing.
    func testWhileWaitingThePreviousRowStaysDrawnAndTheClickIsInert() {
        let r = rig()
        withRow(r)
        let old = r.c.panel.items, hides = r.c.panel.hides
        r.c.type("s")
        XCTAssertTrue(r.shell.predWaiting)
        XCTAssertTrue(r.c.panel.visible && r.c.panel.items == old && r.c.panel.hides == hides, "the previous row stays on the panel, not hidden")
        let marked = r.c.client.marked, text = r.c.client.text
        r.c.panel.click(0)
        XCTAssertEqual(r.c.client.marked, marked, "a click on the waiting row sends no pick")
        XCTAssertEqual(r.c.client.text, text)
        r.runner.drain()
        XCTAssertFalse(r.shell.predWaiting, "the applied job ended the wait")
        XCTAssertTrue(r.c.panel.visible && !r.c.panel.items.isEmpty)
        r.c.panel.click(0)
        XCTAssertNotEqual(r.c.client.marked, marked, "once the new row is drawn the click picks")
    }

    /// (a) contract §3 item 6: the wait's 100 ms ends before the job: the row is hidden (one timeout hide); the job then applies and draws the row
    /// again: still one timeout hide, no flicker.
    func testTimeoutThenLateApplyIsOneTimeoutHide() {
        let r = rig()
        withRow(r)
        r.c.type("s")
        XCTAssertTrue(r.shell.predWaiting)
        XCTAssertEqual(r.timers.pending.last?.ms, 100, "the wait is 100 ms")
        r.timers.fireLast()
        XCTAssertFalse(r.c.panel.visible, "the timer hid the row")
        XCTAssertFalse(r.shell.predWaiting)
        XCTAssertEqual(r.shell.predLog.timeoutHides, 1)
        r.runner.drain()
        XCTAssertTrue(r.c.panel.visible && !r.c.panel.items.isEmpty, "the late job draws the row again")
        XCTAssertEqual(r.shell.predLog.timeoutHides, 1, "one timeout hide")
        XCTAssertEqual(r.shell.predLog.flickers, 0, "a late apply after a timeout hide is no flicker")
    }

    /// (b) contract §3 item 6: a key the core eats while the shell waits (rule 1o behind an unfinished syllable) gives an output with no new job; the core still owes the
    /// row (`pred_pending`), so the panel is neither redrawn nor hidden, and the job applies afterwards: no hide, no timeout hide, no flicker.
    func testAnEatenKeyWhileWaitingDoesNotHideTheRow() {
        let r = rig()
        withRow(r)
        r.c.type("s")
        XCTAssertTrue(r.shell.predWaiting)
        let old = r.c.panel.items, hides = r.c.panel.hides, taken = r.shell.predTaken
        r.c.type("a", flags: [.option])
        XCTAssertEqual(r.shell.predTaken, taken, "the eaten key left no new job")
        XCTAssertEqual(r.shell.engine?.predPending(), true, "the core still owes the row")
        XCTAssertTrue(r.shell.predWaiting)
        XCTAssertTrue(r.c.panel.visible && r.c.panel.items == old && r.c.panel.hides == hides, "the row stays, not redrawn and not hidden")
        r.runner.drain()
        XCTAssertTrue(r.c.panel.visible && !r.c.panel.items.isEmpty)
        XCTAssertEqual(r.c.panel.hides, hides, "the panel was never hidden")
        XCTAssertEqual(r.shell.predLog.timeoutHides, 0)
        XCTAssertEqual(r.shell.predLog.flickers, 0)
    }

    /// The three ways the wait ends, and a result of code 5 that is none of them: a new output with a row (a catch-up: Tab enters the row) ends it and draws that row;
    /// a job that applies ends it; a stale job's 5 does not end it and does not hide the row.
    func testTheWaitEndsByARowByTheJobAndNotByACodeFive() {
        let r = rig()
        withRow(r)
        r.c.type("s")  // job J1, waiting
        XCTAssertTrue(r.shell.predWaiting)
        r.c.type("u")  // job J2 (J1 now stale), still waiting
        XCTAssertTrue(r.shell.predWaiting)
        let old = r.c.panel.items
        r.runner.complete()  // J1: stale, code 5
        XCTAssertTrue(r.shell.predWaiting, "a 5 does not end the wait")
        XCTAssertTrue(r.c.panel.visible && r.c.panel.items == old, "and does not hide the row")
        // Tab reads the row: the core computes it first, the output carries it, and it is entered.
        r.c.press(48)
        XCTAssertFalse(r.shell.predWaiting, "an output with a row ends the wait")
        XCTAssertTrue(r.c.panel.visible && r.c.panel.selected == 0, "the row of that output is drawn, entered")
        r.runner.drain()  // J2: stale after the catch-up
        XCTAssertEqual(r.c.panel.selected, 0, "the stale job changes nothing")
        XCTAssertEqual(r.shell.predLog.timeoutHides, 0)
        XCTAssertEqual(r.shell.predLog.flickers, 0)
    }

    /// An output that took no job while nothing is owed any more (the key that cleared the row) ends the wait and the panel is decided by it: the row goes.
    func testAnOutputWithNothingOwedEndsTheWaitAndHidesTheRow() {
        let r = rig()
        withRow(r)
        r.c.type("s")
        XCTAssertTrue(r.shell.predWaiting)
        r.c.press(Keys.esc)  // drops the unfinished symbol: the core catches the row up, then clears it, and takes no new job
        XCTAssertFalse(r.shell.predWaiting, "nothing is owed any more: the wait is over")
        XCTAssertFalse(r.c.panel.visible, "and the panel follows the output: no row")
        r.runner.drain()
        XCTAssertFalse(r.c.panel.visible, "the job that was coming is stale and draws nothing")
        XCTAssertEqual(r.shell.predLog.flickers, 0)
    }

    // MARK: the timing log (docs/spec/macos-shell.md §14.5)

    /// The log has the mode, one `key` and `marked` per key, the row events, `delivered` for the key before, and the core's catch-up count; off by default, and
    /// it holds no typed text.
    func testTheTimingLogRecordsKeysRowsAndCatchUps() {
        let r = rig()
        XCTAssertEqual(r.shell.predLog.lines.first, "mode\tbackground")
        withRow(r)
        r.c.type("s")
        r.c.press(48)  // Tab before the job is applied: the core catches the row up itself
        let lines = r.shell.predLog.lines
        XCTAssertTrue(lines.contains { $0.hasPrefix("key\t1\t") } && lines.contains { $0.hasPrefix("marked\t1\t") })
        XCTAssertTrue(lines.contains { $0.hasPrefix("row\t") && $0.hasSuffix("\tdrawn") })
        XCTAssertTrue(lines.contains { $0.hasPrefix("delivered\t3\t1") }, "the row of key 3 was drawn before key 4: \(lines)")
        func count(_ key: Int) -> Int? { lines.first { $0.hasPrefix("catchups\t\(key)\t") }.flatMap { Int($0.split(separator: "\t").last ?? "") } }
        XCTAssertNotNil(count(4))
        XCTAssertEqual(count(5), count(4).map { $0 + 1 }, "the Tab caught the owed row up: one more than the key before: \(lines)")
        for l in lines {
            let f = l.split(separator: "\t", omittingEmptySubsequences: false)
            XCTAssertTrue(["mode", "key", "marked", "row", "delivered", "timeout", "flicker", "catchups"].contains(String(f[0])), "a closed set of lines: \(l)")
            XCTAssertTrue(f.dropFirst().allSatisfy { Int($0) != nil || ["background", "sync", "off", "drawn", "hidden"].contains(String($0)) }, "numbers and words only: \(l)")
        }
        XCTAssertTrue(rig(log: false).shell.predLog.lines.isEmpty, "off unless the preference says so")
        XCTAssertEqual(rig(async: false).shell.predLog.lines.first, "mode\tsync")
    }

    /// Keys still reach the core while some program holds secure input: they and their rows leave no line, and trimming memory drops the lines there are.
    func testTheTimingLogStopsForSecureInput() {
        var secure = false
        let r = rig(secure: { secure })
        withRow(r)
        let before = r.shell.predLog.lines
        let keys = r.shell.predLog.seq
        XCTAssertTrue(before.contains { $0.hasPrefix("key\t\(keys)\t") }, "premise: \(before)")
        secure = true
        r.c.type("cl3")
        r.runner.drain()
        XCTAssertEqual(r.c.client.marked, "你好", "premise: the keys reached the core")
        XCTAssertEqual(r.shell.predLog.seq, keys + 3, "premise")
        XCTAssertEqual(r.shell.predLog.lines, before)
        secure = false
        r.c.type("s")
        XCTAssertTrue(r.shell.predLog.lines.dropFirst(before.count).contains { $0.hasPrefix("key\t\(keys + 1)\t") }, "the next number: \(r.shell.predLog.lines)")
        r.shell.trimMemory()
        XCTAssertTrue(r.shell.predLog.lines.isEmpty)
    }

    // MARK: held back while a rerank job runs (docs/spec/macos-shell.md §14.2, PROP-3AB-RERANK-PRED)

    /// Counts the prediction jobs freed (and frees them for real).
    final class PredFrees: @unchecked Sendable {
        private let lock = NSLock()
        private var n = 0
        var free: @Sendable (OpaquePointer) -> Void { { [self] in lock.lock(); n += 1; lock.unlock(); shanjie_pred_free($0) } }
        var freed: Int { lock.lock(); defer { lock.unlock() }; return n }
    }

    private struct RerankRig {
        var shell: Shell
        var c: Controller?
        var preds: HeldPredRunner
        var reranks: HeldRerankRunner
        var timers: HeldTimers
        var rerankFrees: FreeCounter
        var predFrees: PredFrees
        var controller: Controller { c! }
    }

    /// The background row ordered by the small model (the diagnostic preference `predictionModel` on), and rerank on: both runners held by the test.
    private func rerankRig(async: Bool = true, model: Bool? = true) -> RerankRig {
        let preds = HeldPredRunner(), reranks = HeldRerankRunner(), timers = HeldTimers(), rerankFrees = FreeCounter(), predFrees = PredFrees()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(true), rerankRunner: reranks,
                          profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
                          predictionAsyncStore: MemoryPredictionAsyncStore(async, model: model, timingLog: true), predRunner: preds)
        XCTAssertNotNil(shell.engine)
        shell.rerankFree = rerankFrees.free
        shell.predFree = predFrees.free
        shell.predSchedule = { ms, fire in timers.schedule(ms, fire) }
        counters.append(rerankFrees)
        let c = Controller(shell, bundle: Self.chatApp)
        c.session.activate()
        return RerankRig(shell: shell, c: c, preds: preds, reranks: reranks, timers: timers, rerankFrees: rerankFrees, predFrees: predFrees)
    }

    /// Every job taken was freed once nothing is held: the rerank jobs (taken == freed, none twice) and the row's jobs.
    private func balanced(_ r: RerankRig, file: StaticString = #filePath, line: UInt = #line) {
        r.reranks.drain()
        r.preds.drain()
        XCTAssertEqual(r.rerankFrees.freed, r.shell.rerankTaken, "rerank: taken == freed", file: file, line: line)
        XCTAssertEqual(r.rerankFrees.doubleFrees, 0, file: file, line: line)
        XCTAssertFalse(r.shell.hasDeferredPred, "nothing held back", file: file, line: line)
    }

    /// 期中報告明天要交 keeps its n-gram first (code 5): the row's job taken with the last key is held back while the rerank runs, then goes to the runner once,
    /// and the row is drawn once, with no flicker.
    func testPredJobDeferredWhileRerankActiveAndFlushedWithModelOnNoChange() {
        let r = rerankRig()
        XCTAssertTrue(r.shell.predictionModelOn)
        r.controller.type(NoChangeRow.standardKeys)
        XCTAssertEqual(r.reranks.held.count, 1, "premise: a rerank job runs")
        XCTAssertTrue(r.shell.hasDeferredPred, "the row's job waits for the rerank")
        XCTAssertFalse(r.shell.hasQueuedPred, "nothing queued behind a running row job")
        r.preds.drain()  // jobs taken before any rerank, stale
        let received = r.preds.received
        r.reranks.drain()
        XCTAssertEqual(r.controller.client.marked, NoChangeRow.text)
        XCTAssertFalse(r.shell.hasDeferredPred)
        XCTAssertEqual(r.preds.received, received + 1, "flushed once, when no rerank is left")
        r.preds.drain()
        XCTAssertTrue(r.controller.panel.visible && !r.controller.panel.items.isEmpty && r.controller.panel.selected == -1, "the row is drawn")
        XCTAssertEqual(r.shell.predLog.flickers, 0)
        balanced(r)
        XCTAssertEqual(r.predFrees.freed, r.shell.predTaken, "row: taken == freed")
    }

    /// 我等一下在過去 → 再: the rerank changes the composition, so the job held back for the old text is freed without running and only the job of the rerank's
    /// output runs; the row is drawn once.
    func testDeferredPredJobReplacedWithoutRunningWhenRerankChangesDisplay() {
        let r = rerankRig()
        r.controller.type(RerankRow.standardKeys)
        XCTAssertTrue(r.shell.hasDeferredPred)
        r.preds.drain()
        let received = r.preds.received, taken = r.shell.predTaken
        r.reranks.drain()
        XCTAssertEqual(r.controller.client.marked, RerankRow.reranked)
        XCTAssertGreaterThan(r.shell.predTaken, taken, "the rerank's output left a new row job")
        XCTAssertEqual(r.preds.received, received + 1, "only that one runs: the old text's job never reaches the runner")
        r.preds.drain()
        XCTAssertTrue(r.controller.panel.visible && !r.controller.panel.items.isEmpty)
        XCTAssertEqual(r.shell.predLog.flickers, 0)
        balanced(r)
        XCTAssertEqual(r.predFrees.freed, r.shell.predTaken)
    }

    /// SEC-F1: the wait's timer fires while the job is held back, then a key the core eats (it still owes the row): the held-back job stays and is drawn once the
    /// rerank is done: one timeout hide, no flicker.
    func testDeferredPredJobSurvivesTimeoutPlusEatenKey() {
        let r = rerankRig()
        let head = Layouts.keys("ㄑㄧˊ ㄓㄨㄥ ㄅㄠˋ ㄍㄠˋ ㄇㄧㄥˊ ㄊㄧㄢ ㄧㄠˋ", eten: false), last = Layouts.keys("ㄐㄧㄠ", eten: false)
        XCTAssertEqual(head + last, NoChangeRow.standardKeys)
        r.controller.type(head)
        r.reranks.drain()
        r.preds.drain()
        XCTAssertTrue(r.shell.rowShown, "premise: a row is drawn")
        r.controller.type(last)
        XCTAssertEqual(r.reranks.held.count, 1, "premise: the last syllable's rerank runs")
        XCTAssertTrue(r.shell.hasDeferredPred)
        r.timers.fireLast()
        XCTAssertFalse(r.shell.predWaiting)
        XCTAssertEqual(r.shell.predLog.timeoutHides, 1)
        r.controller.type("s")  // an unfinished symbol: a newer row job, held back too
        let taken = r.shell.predTaken
        r.controller.type("a", flags: [.option])  // eaten behind the unfinished symbol
        XCTAssertEqual(r.shell.predTaken, taken, "the eaten key left no new job")
        XCTAssertEqual(r.shell.engine?.predPending(), true, "the core still owes the row")
        XCTAssertTrue(r.shell.hasDeferredPred, "so the held-back job stays")
        let received = r.preds.received
        r.reranks.drain()
        // The last syllable's unfinished symbols had no rerank coming, so their job went to the runner at once and may still run: the held-back job queues behind it.
        XCTAssertFalse(r.shell.hasDeferredPred)
        XCTAssertTrue(r.shell.hasQueuedPred || r.preds.received == received + 1, "handed on once the rerank is done")
        r.preds.drain()
        XCTAssertTrue(r.controller.panel.visible && !r.controller.panel.items.isEmpty, "the held-back job draws the row")
        XCTAssertEqual(r.shell.predLog.timeoutHides, 1)
        XCTAssertEqual(r.shell.predLog.flickers, 0)
        balanced(r)
    }

    /// SEC-F2, SEC-F3, SEC-F5: a rerank error flushes the held-back job; switching rerank off, Esc, a rebuilt engine and a session that is gone drop it unrun; a failed
    /// row take after a taken rerank job leaves every rerank job freed once; with the background mode off the model does not order the row and nothing is held back.
    func testDeferredPredJobLifecycleOnErrorToggleOrphanAndReset() {
        // (a) the rerank fails (code 4): the job goes to the runner all the same.
        var r = rerankRig()
        r.controller.type(NoChangeRow.standardKeys)
        r.preds.drain()
        var received = r.preds.received
        while !r.reranks.held.isEmpty { r.reranks.complete(code: 4) }
        XCTAssertFalse(r.shell.hasDeferredPred)
        XCTAssertEqual(r.preds.received, received + 1, "an error does not strand the row")
        balanced(r)

        // (b) rerank switched off while the job is held: dropped (freed), never run; the core computes the row again for the switch.
        r = rerankRig()
        r.controller.type(NoChangeRow.standardKeys)
        r.preds.drain()
        received = r.preds.received
        var freed = r.predFrees.freed
        r.controller.session.applyRerank(false)
        XCTAssertFalse(r.shell.hasDeferredPred)
        XCTAssertGreaterThan(r.predFrees.freed, freed, "the held-back job was freed")
        XCTAssertLessThanOrEqual(r.preds.received, received + 1, "at most the switch's own job runs, not the held-back one")
        balanced(r)

        // (c) Esc clears the composition: nothing owed, the held-back job goes.
        r = rerankRig()
        r.controller.type(NoChangeRow.standardKeys)
        r.controller.press(Keys.esc)
        XCTAssertFalse(r.shell.hasDeferredPred)
        balanced(r)

        // (d) a rebuilt engine drops it.
        r = rerankRig()
        r.controller.type(NoChangeRow.standardKeys)
        r.controller.session.selectLayout(.eten)
        XCTAssertFalse(r.shell.hasDeferredPred)
        balanced(r)

        // (e) the owning session is gone mid-composition: freed at once, before the rerank completes.
        r = rerankRig()
        r.controller.type(NoChangeRow.standardKeys)
        XCTAssertTrue(r.shell.hasDeferredPred)
        freed = r.predFrees.freed
        r.c = nil  // the session's deinit discards the orphan composition
        XCTAssertFalse(r.shell.hasDeferredPred, "the gone owner's job holds its text: freed at once")
        XCTAssertGreaterThan(r.predFrees.freed, freed)
        XCTAssertEqual(r.reranks.held.count, 1, "before the rerank completes")
        r.reranks.drain()
        r.preds.drain()
        XCTAssertEqual(r.rerankFrees.freed, r.shell.rerankTaken)

        // (f) the row's take fails after a rerank job was taken: that job is freed once and counted.
        r = rerankRig()
        r.controller.type(Layouts.keys("ㄑㄧˊ ㄓㄨㄥ ㄅㄠˋ ㄍㄠˋ", eten: false))
        r.reranks.drain()
        r.preds.drain()
        r.shell.predTake = { _, _ in (nil, 4) }
        r.controller.type(Layouts.keys("ㄇㄧㄥˊ ㄊㄧㄢ", eten: false))
        XCTAssertTrue(r.controller.client.marked.isEmpty, "a failed take is handled like a failed key")
        XCTAssertFalse(r.shell.hasDeferredPred)
        balanced(r)

        // (g) background mode off: the model does not order the row, nothing is ever held back.
        let off = rerankRig(async: false)
        XCTAssertFalse(off.shell.predictionModelOn)
        off.controller.type(NoChangeRow.standardKeys)
        XCTAssertFalse(off.shell.hasDeferredPred)
        balanced(off)

        // (h) the preference `predictionModel` absent (the default) or off: the background row is not ordered by the model, nothing is ever held back.
        for model in [nil, false] as [Bool?] {
            let plain = rerankRig(model: model)
            XCTAssertTrue(plain.shell.predictionAsyncOn)
            XCTAssertFalse(plain.shell.predictionModelOn, "model \(String(describing: model))")
            plain.controller.type(NoChangeRow.standardKeys)
            XCTAssertEqual(plain.reranks.held.count, 1, "premise: a rerank job runs")
            XCTAssertFalse(plain.shell.hasDeferredPred, "the row's job is not held back for the rerank")
            balanced(plain)
        }
    }

    /// A key with no rerank job coming (an unfinished symbol, or a confident syllable the core makes no job for) hands its row job to the runner at once.
    func testIntraSyllableAndConfidentSyllableDispatchPredImmediately() {
        let r = rerankRig()
        r.controller.type("su3")
        r.reranks.drain()
        r.preds.drain()
        let received = r.preds.received, taken = r.shell.predTaken
        r.controller.type("s")
        XCTAssertTrue(r.reranks.held.isEmpty, "premise: no rerank job")
        XCTAssertGreaterThan(r.shell.predTaken, taken, "premise: the key left a row job")
        XCTAssertFalse(r.shell.hasDeferredPred)
        XCTAssertEqual(r.preds.received, received + 1, "dispatched at once")
        balanced(r)
    }

    /// A stale job of an engine that was rebuilt is not applied (the shell compares engines), and the timer of a wait that ended does nothing.
    func testAStaleTimerDoesNothing() {
        let r = rig()
        withRow(r)
        r.c.type("s")
        r.runner.drain()  // the wait ended with the job
        r.timers.fireAll()
        XCTAssertTrue(r.c.panel.visible, "the timer of a wait that is over does not hide the row")
        XCTAssertEqual(r.shell.predLog.timeoutHides, 0)
    }
}
