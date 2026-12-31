import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

@MainActor
final class TrimMemoryTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(
        resources res: URL? = nil,
        packBuilder: PackBuilder = ImmediatePackBuilder(),
        predictionAsyncStore: PredictionAsyncStore = MemoryPredictionAsyncStore(),
        predRunner: PredRunner = QueuePredRunner(),
        rerankRunner: RerankRunner = HeldRerankRunner()
    ) -> Shell {
        Shell(resources: res ?? resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(),
              glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
              rerankStore: MemoryRerankStore(), rerankRunner: rerankRunner, profileModeStore: MemoryProfileModeStore(),
              appProfileStore: MemoryAppProfileStore(), packBuilder: packBuilder, spacingStore: MemorySpacingStore(),
              predictionAsyncStore: predictionAsyncStore, predRunner: predRunner)
    }

    func testTrimMemoryWhileIdleAllowsSubsequentTyping() throws {
        let shell = makeShell()
        let c = Controller(shell)
        c.session.activate()

        // Calling CoreEngine.trimMemory() directly returns 0 (SHANJIE_OK), and Shell.trimMemory() is safe while idle.
        let engine = try XCTUnwrap(shell.engine)
        XCTAssertEqual(engine.trimMemory(), 0)
        shell.trimMemory()

        c.type("su3cl3")
        XCTAssertEqual(c.client.marked, "你好")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
    }

    func testTrimMemoryMidCompositionPreservesPreeditAndCommits() {
        let shell = makeShell()
        let c = Controller(shell)
        c.session.activate()

        c.type("su3cl3")
        XCTAssertEqual(c.client.marked, "你好")

        // Low-memory trim mid-composition must not disturb the active preedit or composition.
        shell.trimMemory()
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertEqual(c.client.text, "")

        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")

        // Idle trim after commit leaves the engine ready for subsequent typing.
        shell.trimMemory()
        c.type("su3cl3")
        XCTAssertEqual(c.client.marked, "你好")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好你好")
    }

    /// LOWMEM-DEFER-1: a pressure event while composing, or within 5 s of the last typing key, owes one trim; the 1 s check runs it once the
    /// user is quiet and not composing, and further events while owed add nothing.
    func testPressureTrimWaitsForTypingToStop() {
        let shell = makeShell()
        let checks = HeldTimers()
        shell.pressureTrimSchedule = { ms, fire in checks.schedule(ms, fire) }
        shell.idleTrimSchedule = { _, _ in }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var trims = 0
        shell.onTrimMemory = { trims += 1 }

        let c = Controller(shell)
        c.session.activate()
        c.type("su3cl3")
        XCTAssertTrue(shell.composing)
        shell.memoryPressureTrim()
        shell.memoryPressureTrim()  // the same deferral: no second check, no second trim
        XCTAssertEqual(trims, 0)
        XCTAssertTrue(shell.pressureTrimOwed)
        XCTAssertEqual(checks.pending.count, 1)
        XCTAssertEqual(checks.pending[0].ms, 1_000)

        checks.fireLast()  // still composing: checks again
        XCTAssertEqual(trims, 0)
        XCTAssertEqual(checks.pending.count, 1)

        c.press(Keys.enter)
        XCTAssertFalse(shell.composing)
        shell.lastTypingAt = clock
        clock += 4.9
        checks.fireLast()  // not composing, but the last typing key is 4.9 s old
        XCTAssertEqual(trims, 0)
        XCTAssertEqual(checks.pending.count, 1)

        clock += 0.2
        checks.fireLast()  // 5.1 s quiet: the owed trim runs once
        XCTAssertEqual(trims, 1)
        XCTAssertFalse(shell.pressureTrimOwed)
        XCTAssertTrue(checks.pending.isEmpty)

        c.type("su3cl3")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好你好")
    }

    /// LOWMEM-DEFER-1: with no composition and no typing key in the last 5 s (or none since activation), pressure trims at once.
    func testPressureTrimRunsAtOnceWhenQuiet() {
        let shell = makeShell()
        let checks = HeldTimers()
        shell.pressureTrimSchedule = { ms, fire in checks.schedule(ms, fire) }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var trims = 0
        shell.onTrimMemory = { trims += 1 }
        Controller(shell).session.activate()

        shell.memoryPressureTrim()  // no typing key yet
        XCTAssertEqual(trims, 1)

        shell.lastTypingAt = clock
        clock += 5.1
        shell.memoryPressureTrim()
        XCTAssertEqual(trims, 2)
        XCTAssertFalse(shell.pressureTrimOwed)
        XCTAssertTrue(checks.pending.isEmpty)
    }

    /// LOWMEM-DEFER-1: any trim while a pressure trim is owed (the idle timer's, say) pays it; the pending check then does nothing.
    func testAnyTrimPaysAnOwedPressureTrim() {
        let shell = makeShell()
        let checks = HeldTimers()
        shell.pressureTrimSchedule = { ms, fire in checks.schedule(ms, fire) }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var trims = 0
        shell.onTrimMemory = { trims += 1 }
        Controller(shell).session.activate()

        shell.lastTypingAt = clock
        shell.memoryPressureTrim()
        XCTAssertTrue(shell.pressureTrimOwed)
        shell.trimMemory()
        XCTAssertEqual(trims, 1)
        XCTAssertFalse(shell.pressureTrimOwed)

        clock += 10
        checks.fireLast()
        XCTAssertEqual(trims, 1)
        XCTAssertTrue(checks.pending.isEmpty)
    }

    /// (a) Idle trim arms with 60_000 ms after composition ends or deactivate while `!composing`,
    /// clears idle caches, and invokes `onTrimMemory` at the end (`SEC-3B-08`).
    func testIdleTrimFiresAfter60sWhenIdle() {
        let rerankRunner = HeldRerankRunner()
        let shell = makeShell(rerankRunner: rerankRunner)
        let timers = HeldTimers()
        shell.idleTrimSchedule = { ms, fire in timers.schedule(ms, fire) }

        var onTrimCalls = 0
        var cachesClearedBeforeCallback = false
        shell.onTrimMemory = {
            onTrimCalls += 1
            cachesClearedBeforeCallback = (shell.lineCache == nil && shell.lineAsks == nil && shell.levelCache == nil && shell.hintAnchor == nil)
        }

        let c = Controller(shell)
        c.session.activate()
        c.type("su3cl3")
        XCTAssertTrue(shell.composing)
        XCTAssertTrue(timers.pending.isEmpty)

        c.press(Keys.enter)
        rerankRunner.drain()
        XCTAssertFalse(shell.composing)
        XCTAssertEqual(timers.pending.count, 1)
        XCTAssertEqual(timers.pending[0].ms, 60_000)

        // Seed idle caches to confirm `trimMemory()` clears them before invoking `onTrimMemory`.
        shell.lineCache = (preedit: "你好", cursor: 2, rect: .zero)
        shell.lineAsks = (preedit: "你好", index: 2, count: 1, rect: .zero)
        shell.levelCache = 10
        shell.hintAnchor = (start: 0, rect: .zero)

        timers.fireLast()
        XCTAssertEqual(onTrimCalls, 1)
        XCTAssertTrue(cachesClearedBeforeCallback)
        XCTAssertNil(shell.lineCache)
        XCTAssertNil(shell.levelCache)
        XCTAssertNil(shell.hintAnchor)

        // Session.deactivate() while `!composing` also ensures an idle trim timer is armed.
        c.session.deactivate()
        XCTAssertEqual(timers.pending.count, 1)
        XCTAssertEqual(timers.pending[0].ms, 60_000)
        timers.fireLast()
        XCTAssertEqual(onTrimCalls, 2)
    }

    /// (b) Typing again before `60_000 ms` cancels the stale idle trim timer (`SEC-3B-08`).
    func testTypingBefore60sCancelsStaleIdleTrimTimer() {
        let rerankRunner = HeldRerankRunner()
        let shell = makeShell(rerankRunner: rerankRunner)
        let timers = HeldTimers()
        shell.idleTrimSchedule = { ms, fire in timers.schedule(ms, fire) }

        var onTrimCalls = 0
        shell.onTrimMemory = { onTrimCalls += 1 }

        let c = Controller(shell)
        c.session.activate()
        c.type("su3cl3")
        c.press(Keys.enter)
        rerankRunner.drain()
        XCTAssertEqual(timers.pending.count, 1)
        let staleFire = timers.pending[0].fire

        // Start typing again before the 60 s timer fires -> bumps `idleTrimGen`.
        c.type("s")
        XCTAssertTrue(shell.composing)

        // Firing the stale timer does nothing, even after committing again (because a newer gen is active).
        staleFire()
        XCTAssertEqual(onTrimCalls, 0)

        c.press(Keys.enter)
        rerankRunner.drain()
        XCTAssertFalse(shell.composing)
        staleFire()
        XCTAssertEqual(onTrimCalls, 0)

        // Firing the newest timer runs `trimMemory()`.
        timers.fireLast()
        XCTAssertEqual(onTrimCalls, 1)
    }

    /// (c) Mid-composition or active background work (`rerankRunning`, `predWaiting`, `buildInFlight`,
    /// `ready != nil`) skips idle trim (`SEC-3B-08`).
    func testIdleTrimSkipsDuringCompositionOrBackgroundWork() {
        let rerankRunner = HeldRerankRunner()
        let packBuilder = HeldPackBuilder()
        let predRunner = HeldPredRunner()
        let predTimers = HeldTimers()
        let idleTimers = HeldTimers()
        let shell = makeShell(
            packBuilder: packBuilder,
            predictionAsyncStore: MemoryPredictionAsyncStore(true),
            predRunner: predRunner,
            rerankRunner: rerankRunner
        )
        shell.predSchedule = { ms, fire in predTimers.schedule(ms, fire) }
        shell.idleTrimSchedule = { ms, fire in idleTimers.schedule(ms, fire) }

        var onTrimCalls = 0
        shell.onTrimMemory = { onTrimCalls += 1 }

        let c = Controller(shell)
        c.session.activate()

        // 1. Mid-composition: firing a manually armed timer while `composing` skips trim.
        c.type("su3cl3")
        XCTAssertTrue(shell.composing)
        shell.armIdleTrim()
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 0)

        // 2. Active `rerankRunning` / `predWaiting` while `!composing`: finish composition while jobs are held.
        c.press(Keys.enter)
        XCTAssertFalse(shell.composing)
        XCTAssertFalse(rerankRunner.held.isEmpty)
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 0)
        rerankRunner.drain()
        predRunner.drain()
        predTimers.fireAll()

        // 3. `predWaiting` / `predJobComing` alone while `!composing` (no rerank job held):
        c.type("su3")
        c.press(Keys.enter)
        rerankRunner.drain()
        XCTAssertFalse(shell.composing)
        XCTAssertTrue(shell.predJobComing || shell.predWaiting)
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 0)
        predRunner.drain()
        predTimers.fireAll()

        // 4. `buildInFlight`: start a pack switch build while idle and verify idle trim skips.
        shell.setQuotePack(true)
        XCTAssertEqual(packBuilder.pending, 1)
        shell.armIdleTrim()
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 0)

        // 5. `ready != nil`: deliver the build while composing, then end composition and fire the
        //    armed idle timer synchronously BEFORE `scheduleInstall()` runs on the main queue.
        c.type("su3")
        XCTAssertTrue(shell.composing)
        packBuilder.deliver()
        XCTAssertTrue(shell.hasReady)
        c.press(Keys.enter)
        rerankRunner.drain()
        XCTAssertFalse(shell.composing)
        XCTAssertTrue(shell.hasReady)
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 0)

        // Drain the scheduled pack install and any held pred/rerank jobs, then confirm idle trim runs cleanly.
        XCTAssertTrue(spin { !shell.hasReady })
        packBuilder.flushDisposed()
        rerankRunner.drain()
        predRunner.drain()
        predTimers.fireAll()
        shell.armIdleTrim()
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 1)
    }

    /// docs/spec/privacy.md §5.2: an open composition's text goes from the core's caches a minute after its last key, with the core's trim alone:
    /// the marked text, the panel, the shell's caches and an owed pressure trim stay, whatever work is running or waiting.
    func testAnOpenCompositionIsClearedAMinuteAfterItsLastKey() {
        let rerankRunner = HeldRerankRunner()
        let packBuilder = HeldPackBuilder()
        let predRunner = HeldPredRunner()
        let shell = makeShell(packBuilder: packBuilder, predictionAsyncStore: MemoryPredictionAsyncStore(true), predRunner: predRunner,
                              rerankRunner: rerankRunner)
        let open = HeldTimers(), idle = HeldTimers(), pressure = HeldTimers()
        shell.openIdleSchedule = { ms, fire in open.schedule(ms, fire) }
        shell.idleTrimSchedule = { ms, fire in idle.schedule(ms, fire) }
        shell.pressureTrimSchedule = { ms, fire in pressure.schedule(ms, fire) }
        shell.predSchedule = { _, _ in }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var cleared = 0, trims = 0
        shell.openIdleTrim = { engine in
            cleared += 1
            return engine.trimMemory()
        }
        shell.onTrimMemory = { trims += 1 }

        let c = Controller(shell)
        c.session.activate()
        XCTAssertTrue(open.pending.isEmpty, "nothing is open")
        shell.setQuotePack(true)
        c.type("su3cl3")
        packBuilder.deliver()
        shell.memoryPressureTrim()
        XCTAssertTrue(shell.composing && shell.hasReady && shell.pressureTrimOwed && !rerankRunner.held.isEmpty, "premise: all of it in the way")
        XCTAssertEqual(open.pending.map(\.ms), [60_000], "one timer, from the first key")
        shell.lineCache = (preedit: "你好", cursor: 2, rect: .zero)

        clock += 59.5
        open.fireLast()
        XCTAssertEqual(cleared, 0)
        XCTAssertEqual(open.pending.map(\.ms), [500], "waits for the rest of the last key's minute")

        clock += 0.5
        open.fireLast()
        XCTAssertEqual(cleared, 1)
        XCTAssertEqual(trims, 0, "not the shell's trim")
        XCTAssertTrue(open.pending.isEmpty, "once for each key")
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertNotNil(shell.lineCache)
        XCTAssertTrue(shell.composing && shell.hasReady && shell.pressureTrimOwed && !rerankRunner.held.isEmpty)

        c.type("a")  // ㄇ: the next key starts the next minute
        XCTAssertEqual(open.pending.map(\.ms), [60_000])
        c.press(51)  // Backspace
        XCTAssertEqual(open.pending.count, 1, "still one timer")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好")
        clock += 60
        open.fireLast()
        XCTAssertEqual(cleared, 1, "the composition is closed: the idle trim's turn")
        XCTAssertTrue(open.pending.isEmpty)
        rerankRunner.drain()
        predRunner.drain()
        XCTAssertTrue(spin { !shell.hasReady })
        packBuilder.flushDisposed()
    }

    /// A background result or a setting does not start the minute again, and what one leaves after the minute goes too.
    func testABackgroundResultDoesNotPutOffTheClear() {
        let rerankRunner = HeldRerankRunner()
        let shell = makeShell(rerankRunner: rerankRunner)
        let open = HeldTimers()
        shell.openIdleSchedule = { ms, fire in open.schedule(ms, fire) }
        shell.idleTrimSchedule = { _, _ in }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var cleared = 0, applied = 0
        shell.openIdleTrim = { _ in
            cleared += 1
            return 0
        }
        let apply = shell.rerankApply
        // Shown whether the job changed the text or not: what counts here is that a session applies an output.
        shell.rerankApply = { job, engine in
            applied += 1
            if case .ok(let o) = apply(job, engine) { return .ok(o) }
            return engine.setCandidateVertical(false)
        }
        let c = Controller(shell)
        c.session.activate()
        c.type("su3cl3")
        XCTAssertFalse(rerankRunner.held.isEmpty, "premise: a job is out")
        XCTAssertEqual(open.pending.map(\.ms), [60_000])

        clock += 59
        rerankRunner.drain()
        XCTAssertTrue(applied > 0 && shell.composing, "premise: its result was shown")
        clock += 1
        open.fireLast()
        XCTAssertEqual(cleared, 1, "a minute after the key")
        XCTAssertTrue(open.pending.isEmpty)

        guard case .ok(let o)? = shell.engine?.setCandidateVertical(true) else { return XCTFail("premise: a setting") }
        c.session.applyEngineSwitch(o)
        XCTAssertEqual(open.pending.map(\.ms), [1_000], "what came later is cleared soon after")
        clock += 1
        open.fireLast()
        XCTAssertEqual(cleared, 2)
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好")
    }

    /// Clicking a candidate is input like a key.
    func testAPickStartsTheMinuteAgain() {
        let shell = makeShell()
        let open = HeldTimers()
        shell.openIdleSchedule = { ms, fire in open.schedule(ms, fire) }
        shell.idleTrimSchedule = { _, _ in }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var cleared = 0
        shell.openIdleTrim = { _ in
            cleared += 1
            return 0
        }
        let c = Controller(shell)
        c.session.activate()
        c.type("su3cl3")
        c.press(125)  // Down
        XCTAssertFalse(c.panel.items.isEmpty, "premise: a window")
        clock += 59
        XCTAssertTrue(c.session.candidateSelected(at: 0), "premise: a pick")
        XCTAssertTrue(shell.composing, "premise: still open")
        clock += 1
        open.fireLast()
        XCTAssertEqual(cleared, 0)
        XCTAssertEqual(open.pending.map(\.ms), [59_000], "waits for the rest of the pick's minute")
        c.press(Keys.enter)
    }

    /// The core's trim failed: tried again a minute later.
    func testAFailedClearOfAnOpenCompositionIsTriedAgain() {
        let shell = makeShell()
        let open = HeldTimers()
        shell.openIdleSchedule = { ms, fire in open.schedule(ms, fire) }
        shell.idleTrimSchedule = { _, _ in }
        var clock: TimeInterval = 1_000
        shell.idleClock = { clock }
        var codes: [Int32] = [4, 0]
        shell.openIdleTrim = { _ in codes.removeFirst() }
        let c = Controller(shell)
        c.session.activate()
        c.type("su3")
        clock += 60
        open.fireLast()
        XCTAssertEqual(open.pending.map(\.ms), [60_000])
        clock += 60
        open.fireLast()
        XCTAssertTrue(codes.isEmpty && open.pending.isEmpty)
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你")
    }

    /// The core's trim failed with nothing open: the idle trim tries again a minute later, and one for memory pressure leaves it to the idle trim.
    func testAFailedTrimWithNothingOpenIsTriedAgain() {
        let shell = makeShell()
        let idle = HeldTimers()
        shell.openIdleSchedule = { _, _ in }
        shell.idleTrimSchedule = { ms, fire in idle.schedule(ms, fire) }
        shell.idleClock = { 1_000 }
        var codes: [Int32] = [4, 4, 0]
        shell.openIdleTrim = { _ in codes.removeFirst() }
        shell.armIdleTrim()
        idle.fireLast()
        XCTAssertEqual(idle.pending.map(\.ms), [60_000], "after a failed idle trim")
        shell.memoryPressureTrim()
        XCTAssertEqual(codes, [0], "the pressure trim ran and failed")
        idle.fireLast()
        XCTAssertTrue(codes.isEmpty, "after a failed pressure trim")
    }

    /// (c2) A timer that background work blocked arms the next one, so the trim runs once the work is over, with no new
    /// composition end or deactivate (`SEC-3B-08`).
    func testIdleTrimRearmsWhileBackgroundWorkBlocks() {
        let packBuilder = HeldPackBuilder()
        let idleTimers = HeldTimers()
        let shell = makeShell(packBuilder: packBuilder)
        shell.idleTrimSchedule = { ms, fire in idleTimers.schedule(ms, fire) }
        var onTrimCalls = 0
        shell.onTrimMemory = { onTrimCalls += 1 }

        let c = Controller(shell)
        c.session.activate()
        shell.setQuotePack(true)
        XCTAssertEqual(packBuilder.pending, 1)
        c.session.deactivate()
        XCTAssertEqual(idleTimers.pending.count, 1)

        idleTimers.fireLast()  // the build is still in flight
        XCTAssertEqual(onTrimCalls, 0)
        XCTAssertEqual(idleTimers.pending.count, 1, "the blocked timer armed the next one")
        XCTAssertEqual(idleTimers.pending.last?.ms, 60_000)

        packBuilder.deliver()
        XCTAssertTrue(spin { !shell.hasReady })
        packBuilder.flushDisposed()
        idleTimers.fireLast()
        XCTAssertEqual(onTrimCalls, 1)
    }

    /// (c3) Turning Simplified output off after an idle trim kept the converter arms the next idle trim, which unloads it with no
    /// typing in between; turning it on arms nothing (`SEC-3B-08`).
    func testTurningSimplifiedOffArmsTheIdleTrimThatUnloadsIt() {
        let idleTimers = HeldTimers()
        let shell = makeShell()
        shell.idleTrimSchedule = { ms, fire in idleTimers.schedule(ms, fire) }

        shell.setSimplifiedOutput(true)
        XCTAssertTrue(idleTimers.pending.isEmpty, "turning it on arms nothing")
        shell.trimMemory()
        XCTAssertTrue(shell.isSimplifiedConverterLoaded, "kept while on")

        shell.setSimplifiedOutput(false)
        XCTAssertEqual(idleTimers.pending.count, 1)
        XCTAssertEqual(idleTimers.pending.last?.ms, 60_000)
        idleTimers.fireLast()
        XCTAssertFalse(shell.isSimplifiedConverterLoaded)
    }

    /// (d) `SimplifiedConverterState` releases on `trimMemory()` when `!simplifiedOutputOn`,
    /// reloads when re-enabled, and stays single-shot `.failed` on missing OpenCC resources (`SEC-3B-08`).
    func testSimplifiedConverterStateReleaseReloadAndSingleShotFailure() throws {
        // Part 1: valid resources -> lazy load, retained while ON, released on trim when OFF, reloaded when ON again.
        let shell = makeShell()
        XCTAssertFalse(shell.isSimplifiedConverterLoaded)
        XCTAssertFalse(shell.isSimplifiedConverterFailed)
        XCTAssertEqual(shell.simplifiedLoadAttempts, 0)

        shell.setSimplifiedOutput(true)
        XCTAssertTrue(shell.isSimplifiedConverterLoaded)
        XCTAssertEqual(shell.simplifiedLoadAttempts, 1)
        XCTAssertEqual(shell.convertCommit("這個"), "这个")

        // While ON, trimMemory() keeps the converter loaded.
        shell.trimMemory()
        XCTAssertTrue(shell.isSimplifiedConverterLoaded)
        XCTAssertEqual(shell.convertCommit("這個"), "这个")

        // Once OFF, trimMemory() releases the loaded converter back to `.unloaded`.
        shell.setSimplifiedOutput(false)
        shell.trimMemory()
        XCTAssertFalse(shell.isSimplifiedConverterLoaded)
        XCTAssertFalse(shell.isSimplifiedConverterFailed)

        // Re-enabling reloads cleanly from disk.
        shell.setSimplifiedOutput(true)
        XCTAssertTrue(shell.isSimplifiedConverterLoaded)
        XCTAssertEqual(shell.simplifiedLoadAttempts, 2)
        XCTAssertEqual(shell.convertCommit("這個"), "这个")

        // Part 2: missing OpenCC resources -> single-shot `.failed` (never retried after trim or re-enable).
        let noOpenCC = try XCTUnwrap(TestData.resources())
        try? FileManager.default.removeItem(at: noOpenCC.appendingPathComponent("TSPhrases.txt"))
        try? FileManager.default.removeItem(at: noOpenCC.appendingPathComponent("TSCharacters.txt"))
        defer { try? FileManager.default.removeItem(at: noOpenCC) }

        let brokenShell = makeShell(resources: noOpenCC)
        brokenShell.setSimplifiedOutput(true)
        XCTAssertEqual(brokenShell.simplifiedLoadAttempts, 1)
        XCTAssertTrue(brokenShell.isSimplifiedConverterFailed)
        XCTAssertFalse(brokenShell.isSimplifiedConverterLoaded)
        XCTAssertEqual(brokenShell.convertCommit("這個"), "這個")
        XCTAssertEqual(brokenShell.simplifiedLoadAttempts, 1)

        // Turning OFF and trimming must NOT reset `.failed` back to `.unloaded`.
        brokenShell.setSimplifiedOutput(false)
        brokenShell.trimMemory()
        XCTAssertTrue(brokenShell.isSimplifiedConverterFailed)

        brokenShell.setSimplifiedOutput(true)
        XCTAssertEqual(brokenShell.convertCommit("這個"), "這個")
        XCTAssertEqual(brokenShell.simplifiedLoadAttempts, 1)
    }

    func testBorderlessPanelTrimGuard() {
        // Never-shown `defer: true` window (0×0) must not be inflated to 1×1.
        XCTAssertFalse(BorderlessPanelTrimGuard.shouldCollapse(width: 0, height: 0, isVisible: false, animating: false))
        // Already-collapsed window (1×1 or smaller) is a no-op.
        XCTAssertFalse(BorderlessPanelTrimGuard.shouldCollapse(width: 1, height: 1, isVisible: false, animating: false))
        XCTAssertFalse(BorderlessPanelTrimGuard.shouldCollapse(width: 0.5, height: 1, isVisible: false, animating: false))
        // Visible or animating windows must never be collapsed.
        XCTAssertFalse(BorderlessPanelTrimGuard.shouldCollapse(width: 320, height: 44, isVisible: true, animating: false))
        XCTAssertFalse(BorderlessPanelTrimGuard.shouldCollapse(width: 320, height: 44, isVisible: false, animating: true))
        XCTAssertFalse(BorderlessPanelTrimGuard.shouldCollapse(width: 320, height: 44, isVisible: true, animating: true))
        // Hidden, non-animating panel larger than 1×1 collapses (including single-dimension overflow).
        XCTAssertTrue(BorderlessPanelTrimGuard.shouldCollapse(width: 320, height: 44, isVisible: false, animating: false))
        XCTAssertTrue(BorderlessPanelTrimGuard.shouldCollapse(width: 2, height: 1, isVisible: false, animating: false))
        XCTAssertTrue(BorderlessPanelTrimGuard.shouldCollapse(width: 1, height: 2, isVisible: false, animating: false))
    }

    func testTitledNoticeTrimStateLazyIdempotentAndNonReentrant() {
        var state = TitledNoticeTrimState()
        var visibleCalls = 0
        func probeVisible(_ value: Bool) -> () -> Bool {
            {
                visibleCalls += 1
                return value
            }
        }

        // Before first show: windowVisible closure is never invoked (lazy window stays uninstantiated).
        XCTAssertFalse(state.windowLoaded)
        XCTAssertFalse(state.hasNoticeContent)
        XCTAssertFalse(state.closing)
        XCTAssertFalse(state.isShown(windowVisible: probeVisible(true)))
        let initialHide = state.beginHide(windowVisible: probeVisible(true))
        XCTAssertFalse(initialHide.shouldOrderOut)
        XCTAssertFalse(initialHide.shouldCollapse)
        XCTAssertFalse(state.takeDeferredCollapse(windowVisible: probeVisible(false)))
        XCTAssertEqual(visibleCalls, 0)

        // Show once, then hide: orders out and collapses once.
        state.markShown()
        XCTAssertTrue(state.windowLoaded)
        XCTAssertTrue(state.hasNoticeContent)
        XCTAssertTrue(state.isShown(windowVisible: probeVisible(true)))
        XCTAssertEqual(visibleCalls, 1)

        let firstHide = state.beginHide(windowVisible: probeVisible(true))
        XCTAssertTrue(firstHide.shouldOrderOut)
        XCTAssertTrue(firstHide.shouldCollapse)
        XCTAssertFalse(state.hasNoticeContent)

        // Repeated hide() and trimIfHidden() after collapse are true no-ops.
        let secondHide = state.beginHide(windowVisible: probeVisible(false))
        XCTAssertFalse(secondHide.shouldOrderOut)
        XCTAssertFalse(secondHide.shouldCollapse)
        let checksBeforeTrim = visibleCalls
        XCTAssertFalse(state.takeDeferredCollapse(windowVisible: probeVisible(false)))
        XCTAssertEqual(visibleCalls, checksBeforeTrim, "already-collapsed notice must not probe window visibility")

        // Close button path: re-entrant hide() inside windowWillClose is ignored; deferred collapse runs once if still hidden.
        state.markShown()
        state.beginWillClose()
        XCTAssertTrue(state.closing)
        let checksDuringClose = visibleCalls
        let reentrantHide = state.beginHide(windowVisible: probeVisible(true))
        XCTAssertFalse(reentrantHide.shouldOrderOut)
        XCTAssertFalse(reentrantHide.shouldCollapse)
        XCTAssertFalse(state.takeDeferredCollapse(windowVisible: probeVisible(false)))
        XCTAssertEqual(visibleCalls, checksDuringClose)
        state.endWillClose()
        XCTAssertFalse(state.closing)

        XCTAssertTrue(state.takeDeferredCollapse(windowVisible: probeVisible(false)))
        XCTAssertFalse(state.hasNoticeContent)
        XCTAssertFalse(state.takeDeferredCollapse(windowVisible: probeVisible(false)))

        // Re-show before deferred async turn: takeDeferredCollapse leaves the visible window untouched.
        state.markShown()
        state.beginWillClose()
        state.endWillClose()
        XCTAssertFalse(state.takeDeferredCollapse(windowVisible: probeVisible(true)))
        XCTAssertTrue(state.hasNoticeContent)
        // Once hidden later, deferred collapse runs once.
        XCTAssertTrue(state.takeDeferredCollapse(windowVisible: probeVisible(false)))
        XCTAssertFalse(state.hasNoticeContent)

        // No-screen show (content loaded, never ordered front): hide skips orderOut but still collapses content once.
        state.markShown()
        let noScreenHide = state.beginHide(windowVisible: probeVisible(false))
        XCTAssertFalse(noScreenHide.shouldOrderOut)
        XCTAssertTrue(noScreenHide.shouldCollapse)
        XCTAssertFalse(state.hasNoticeContent)
    }
}
