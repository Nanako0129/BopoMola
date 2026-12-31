import Darwin
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// SETTINGS-PROC-1 §1.2 on the input method's end of the pipes: a reader that takes nothing is given up after the stall limit
/// (a timer decides, not the next message); a reader that keeps taking something is not; nothing but a matching `hello` comes
/// first; one read's settings keep only the newest value per key. No child process: both pipes end in this test.
@MainActor
final class SettingsPipeTests: XCTestCase {
    /// The test's ends: `childIn` reads what the pipe sends, `childOut` writes the "child's" lines.
    private struct Ends { let pipe: SettingsPipe; let childIn: Int32; let childOut: Int32 }
    private var opened: [Int32] = []

    override func tearDown() async throws {
        for fd in opened { Darwin.close(fd) }
        opened = []
    }

    private func make(stall: TimeInterval, hello: Bool = true, handshake: TimeInterval = SettingsPipe.handshakeLimit, now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) throws -> Ends {
        var a: [Int32] = [-1, -1], b: [Int32] = [-1, -1]
        XCTAssertEqual(Darwin.pipe(&a), 0)
        XCTAssertEqual(Darwin.pipe(&b), 0)
        opened += [a[0], b[1]]
        // getpid() is never signalled: reaped = true below.
        let p = SettingsPipe(pid: getpid(), toChild: a[1], fromChild: b[0], stallLimit: stall, handshakeLimit: handshake, now: now)
        p.reaped = true
        p.onHello = { v, build in v == SettingsWire.protocolVersion && build == "test" }
        let e = Ends(pipe: p, childIn: a[0], childOut: b[1])
        p.start()
        if hello {
            let shaken = expectation(description: "handshake")
            p.onHandshake = { shaken.fulfill() }
            write(e, .hello(protocolVersion: SettingsWire.protocolVersion, build: "test"))
            await_(shaken)
        }
        return e
    }

    private func write(_ e: Ends, _ c: SettingsCommand) {
        var line = c.encoded()
        line.append(0x0A)
        _ = line.withUnsafeBytes { Darwin.write(e.childOut, $0.baseAddress, $0.count) }
    }

    /// Long, because only a failure waits this long; a busy machine must not be one.
    private func await_(_ x: XCTestExpectation, _ timeout: TimeInterval = 30) {
        wait(for: [x], timeout: timeout)
    }

    /// Fills the pipe (64 KiB on macOS, step 0) with previews nobody reads.
    private func fill(_ p: SettingsPipe) {
        let text = String(repeating: "x", count: 30_000)
        for i in 0..<6 { p.send(.diagPreview(id: i, text: text)) }
    }

    /// The child's exit event can come before the read event: what it wrote before ending is still applied, then the pipe closes.
    func testDrainAndCloseAppliesWhatTheChildWroteBeforeEnding() throws {
        let e = try make(stall: 2)
        var got: [SettingsCommand] = []
        e.pipe.onCommands = { got += $0 }
        write(e, .checkNow)
        write(e, .refreshExternal)
        e.pipe.drainAndClose()  // synchronous: no run-loop turn, so the read source has not fired
        XCTAssertEqual(got.count, 2)
        XCTAssertFalse(e.pipe.isOpen)
    }

    func testAReaderThatTakesNothingIsGivenUpAfterTheLimit() throws {
        let e = try make(stall: 0.3)
        let closed = expectation(description: "closed")
        e.pipe.onClosed = { closed.fulfill() }
        let t0 = Date()
        fill(e.pipe)
        await_(closed)
        XCTAssertFalse(e.pipe.isOpen)
        XCTAssertGreaterThanOrEqual(Date().timeIntervalSince(t0), 0.3)
    }

    /// The pipe's clock is the test's: 1 KiB is taken every 0.2 s of it, twelve times, and only the clock counts, not how long a busy machine takes.
    func testAReaderThatKeepsTakingSomethingIsNotGivenUp() throws {
        var time: TimeInterval = 100
        let e = try make(stall: 0.3, now: { time })
        var closed = false
        let gone = expectation(description: "closed after the reader stops")
        e.pipe.onClosed = { closed = true; gone.fulfill() }
        fill(e.pipe)
        func waiting() -> Int64 { var st = stat(); _ = fstat(e.childIn, &st); return Int64(st.st_size) }  // the bytes in the pipe
        func turn(_ s: TimeInterval) { RunLoop.main.run(until: Date(timeIntervalSinceNow: s)) }
        _ = fcntl(e.childIn, F_SETFL, fcntl(e.childIn, F_GETFL) | O_NONBLOCK)  // an empty pipe is a failure here, not a wait
        var buf = [UInt8](repeating: 0, count: 1024)
        for step in 1...12 {
            time += 0.2
            guard read(e.childIn, &buf, buf.count) == 1024 else { return XCTFail("step \(step): premise: the pipe is full") }
            let left = waiting()
            let end = Date(timeIntervalSinceNow: 30)
            while waiting() <= left, !closed, Date() < end { turn(0.01) }  // the room is written to, which restarts the clock
            XCTAssertGreaterThan(waiting(), left, "step \(step): nothing was written")
            turn(0.1)  // two ticks of the stall timer
            XCTAssertFalse(closed, "step \(step): given up while the reader was still taking bytes")
        }
        XCTAssertTrue(e.pipe.isOpen)
        // Then it stops reading: open just below the limit, given up at it.
        time += 0.29
        turn(0.1)
        XCTAssertFalse(closed, "below the limit")
        time += 0.02
        await_(gone)
        XCTAssertFalse(e.pipe.isOpen)
    }

    func testNothingButAMatchingHelloComesFirst() throws {
        let e = try make(stall: 2, hello: false)
        let closed = expectation(description: "closed")
        e.pipe.onClosed = { closed.fulfill() }
        write(e, .checkNow)
        await_(closed)

        let m = try make(stall: 2, hello: false)
        let closed2 = expectation(description: "closed on a mismatch")
        m.pipe.onClosed = { closed2.fulfill() }
        write(m, .hello(protocolVersion: SettingsWire.protocolVersion, build: "other"))
        await_(closed2)
    }

    /// §9.4: a child that never sends its `hello` is given up after the handshake limit (here 0.3 s), even though the pipe stays open.
    func testAChildWithoutHelloIsGivenUpAfterTheHandshakeLimit() throws {
        let start = Date()
        let e = try make(stall: 2, hello: false, handshake: 0.3)
        let closed = expectation(description: "closed")
        e.pipe.onClosed = { closed.fulfill() }
        await_(closed)
        XCTAssertFalse(e.pipe.isOpen)
        XCTAssertGreaterThanOrEqual(Date().timeIntervalSince(start), 0.3)
    }

    func testNoEventGoesOutBeforeTheHandshake() throws {
        let e = try make(stall: 2, hello: false)
        e.pipe.send(.close)
        e.pipe.send(.hello(protocolVersion: SettingsWire.protocolVersion, build: "test"))
        usleep(100_000)
        var buf = [UInt8](repeating: 0, count: 4096)
        _ = fcntl(e.childIn, F_SETFL, O_NONBLOCK)
        let n = read(e.childIn, &buf, buf.count)
        XCTAssertGreaterThan(n, 0)
        let lines = String(decoding: buf[0..<max(n, 0)], as: UTF8.self).split(separator: "\n")
        XCTAssertEqual(lines.count, 1)
        guard case .hello = try SettingsEvent.decode(Data(lines[0].utf8)) else { return XCTFail("not hello: \(lines[0])") }
        e.pipe.close()
    }

    /// Contract §1.2 測試: the give-up path closes both ends and sends SIGTERM to the remembered PID, here a child this test starts.
    func testAGivenUpChildGetsSIGTERMAndBothEndsClose() throws {
        var a: [Int32] = [-1, -1], b: [Int32] = [-1, -1]
        XCTAssertEqual(Darwin.pipe(&a), 0)
        XCTAssertEqual(Darwin.pipe(&b), 0)
        opened += [a[0], b[1]]
        var pid: pid_t = 0
        var attr: posix_spawnattr_t?
        posix_spawnattr_init(&attr)
        posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_CLOEXEC_DEFAULT))
        defer { posix_spawnattr_destroy(&attr) }
        let argv: [UnsafeMutablePointer<CChar>?] = [strdup("/bin/sleep"), strdup("30"), nil]
        defer { argv.forEach { free($0) } }
        let rc = posix_spawn(&pid, "/bin/sleep", nil, &attr, argv, [nil])
        XCTAssertEqual(rc, 0)
        guard rc == 0, pid > 0 else { return }  // never signal a pid this test did not start (0 would be the process group)
        var reaped = false
        defer { if !reaped { kill(pid, SIGKILL); var st: Int32 = 0; waitpid(pid, &st, 0) } }
        let p = SettingsPipe(pid: pid, toChild: a[1], fromChild: b[0], stallLimit: 0.3)
        p.onHello = { _, build in build == "test" }
        let shaken = expectation(description: "handshake")
        p.onHandshake = { shaken.fulfill() }
        p.start()
        write(Ends(pipe: p, childIn: a[0], childOut: b[1]), .hello(protocolVersion: SettingsWire.protocolVersion, build: "test"))
        await_(shaken)
        let closed = expectation(description: "closed")
        p.onClosed = { closed.fulfill() }
        fill(p)
        await_(closed)
        var st: Int32 = 0
        let deadline = Date().addingTimeInterval(3)
        while waitpid(pid, &st, WNOHANG) == 0, Date() < deadline { usleep(10_000) }
        reaped = true
        XCTAssertEqual(st & 0x7f, SIGTERM, "the child did not end on SIGTERM")
        // Both ends are closed in the dispatch sources' cancel handlers: let them run.
        let spun = expectation(description: "cancel handlers")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { spun.fulfill() }
        await_(spun)
        XCTAssertEqual(fcntl(a[1], F_GETFD), -1, "the input method's write end is still open")
        XCTAssertEqual(fcntl(b[0], F_GETFD), -1, "the input method's read end is still open")
    }

    /// A child that writes far more than one read takes: every command arrives, over several read events (the main thread goes back
    /// to its run loop between them, security review F1).
    func testAFloodIsReadInBoundedSteps() throws {
        let e = try make(stall: 5)
        var calls = 0, total = 0
        let all = expectation(description: "all commands")
        let count = 4000
        e.pipe.onCommands = { cs in
            calls += 1
            total += cs.count
            if total == count { all.fulfill() }
        }
        var line = SettingsCommand.checkNow.encoded()
        line.append(0x0A)
        let burst = Data((0..<count).flatMap { _ in line })
        let fd = e.childOut
        DispatchQueue.global().async {
            _ = burst.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
        }
        await_(all, 10)
        XCTAssertGreaterThan(calls, burst.count / SettingsPipe.readChunk - 1, "one event took more than one read's worth")
        XCTAssertTrue(e.pipe.isOpen)
    }

    /// The diagnostics preview always fits the settings program's line cap (security review F5): the header and the newest
    /// entries stay.
    func testTheDiagnosticsPreviewFitsTheLineCap() throws {
        let header = "shanjie 1.3.0 macOS 26.0.0 exported 2026-12-17T00:00:00Z"
        let entries = (0..<1000).map { "-\($0).000 deactivate " + String(repeating: "a", count: 255) + " notowner en" }
        let text = ([header] + entries).joined(separator: "\n") + "\n"
        let fitted = SettingsHost.fitted(text, id: 1 << 53)
        XCTAssertLessThanOrEqual(try XCTUnwrap(SettingsEvent.diagPreview(id: 1 << 53, text: fitted).encoded()).count + 1, SettingsWire.maxLineToSettings)
        XCTAssertTrue(fitted.hasPrefix(header + "\n"))
        XCTAssertTrue(fitted.hasSuffix(entries.last! + "\n"))
        XCTAssertGreaterThan(fitted.utf8.count, SettingsWire.maxLineToSettings / 2, "far more was dropped than needed")
        let small = ([header] + entries.prefix(3)).joined(separator: "\n") + "\n"
        XCTAssertEqual(SettingsHost.fitted(small, id: 7), small)
    }

    func testOneReadKeepsTheNewestValuePerSettingAndTheOrderOfTheRest() {
        let tints: [SettingsCommand] = (0..<20).map { .set(.glassTint(Double($0) / 20)) }
        let input: [SettingsCommand] = [.set(.bool(.english, true))] + tints + [.checkNow, .set(.bool(.english, false)),
                                                                                 .set(.fuzzy(bit: 1, on: true)), .set(.fuzzy(bit: 2, on: true)), .checkNow,
                                                                                 .set(.selectionKeys(.asdf)), .set(.spaceBehavior(.commit)), .set(.selectionKeys(.digits))]
        let out = SettingsPipe.coalesced(input)
        XCTAssertEqual(out.map { $0.encoded() }, ([
            .set(.glassTint(19.0 / 20)), .checkNow, .set(.bool(.english, false)),
            .set(.fuzzy(bit: 1, on: true)), .set(.fuzzy(bit: 2, on: true)), .checkNow,
            .set(.spaceBehavior(.commit)), .set(.selectionKeys(.digits)),
        ] as [SettingsCommand]).map { $0.encoded() })
    }

    private func write(_ e: Ends, bytes: Data) {
        _ = bytes.withUnsafeBytes { Darwin.write(e.childOut, $0.baseAddress, $0.count) }
    }

    /// Closes one of the test's ends now (not again in `tearDown`).
    private func hangUp(_ fd: Int32) {
        opened.removeAll { $0 == fd }
        Darwin.close(fd)
    }

    /// The lines waiting on the child's end, read without blocking until `last` arrived.
    private func received(_ e: Ends, until last: SettingsEvent) throws -> [Data] {
        _ = fcntl(e.childIn, F_SETFL, O_NONBLOCK)
        let tail = try XCTUnwrap(last.encoded()) + Data([0x0A])
        var got = Data(), buf = [UInt8](repeating: 0, count: 64 * 1024)
        XCTAssertTrue(spin(timeout: 5) {
            while case let n = read(e.childIn, &buf, buf.count), n > 0 { got += buf[0..<n] }
            return got.suffix(tail.count) == tail
        }, "the last event never arrived")
        return got.split(separator: 0x0A, omittingEmptySubsequences: false).dropLast().map { Data($0) }
    }

    private func counters(_ p: SettingsPipe) -> () -> (commands: Int, closed: Int) {
        var commands = 0, closed = 0
        p.onCommands = { commands += $0.count }
        p.onClosed = { closed += 1 }
        return { (commands, closed) }
    }

    func testABadLineDropsTheGoodOnesOfTheSameRead() throws {
        let e = try make(stall: 5)
        let count = counters(e.pipe)
        write(e, bytes: Data("{\"t\":\"checkNow\"}\n{\"t\":\"sudo\"}\n{\"t\":\"refreshExternal\"}\n".utf8))
        XCTAssertTrue(spin(timeout: 3) { !e.pipe.isOpen })
        _ = spin(timeout: 0.05)
        XCTAssertEqual(count().commands, 0)
        XCTAssertEqual(count().closed, 1)
        XCTAssertTrue(e.pipe.rejected)
    }

    func testASecondHelloClosesTheConnection() throws {
        let e = try make(stall: 5)
        let count = counters(e.pipe)
        let lines: [SettingsCommand] = [.checkNow, .hello(protocolVersion: SettingsWire.protocolVersion, build: "test"), .checkNow]
        write(e, bytes: lines.reduce(into: Data()) { $0 += $1.encoded() + Data([0x0A]) })
        XCTAssertTrue(spin(timeout: 3) { !e.pipe.isOpen })
        XCTAssertEqual(count().commands, 0)
        XCTAssertFalse(e.pipe.rejected, "it decoded")
    }

    func testAnOverlongLineIsRefusedBeforeItsNewline() throws {
        let e = try make(stall: 5)
        write(e, bytes: Data(repeating: 0x61, count: SettingsWire.maxLineToInputMethod))
        _ = spin(timeout: 0.1)
        XCTAssertTrue(e.pipe.isOpen, "a line at the cap may still end")
        write(e, bytes: Data([0x61]))
        XCTAssertTrue(spin(timeout: 3) { !e.pipe.isOpen })
        XCTAssertTrue(e.pipe.rejected)
    }

    func testACommandInSingleBytesAppliesOnceAndHalfOfOneNever() throws {
        let line = SettingsCommand.checkNow.encoded() + Data([0x0A])
        let whole = try make(stall: 5)
        let wholeCount = counters(whole.pipe)
        for b in line {
            write(whole, bytes: Data([b]))
            _ = spin(timeout: 0.005)
        }
        XCTAssertTrue(spin(timeout: 3) { wholeCount().commands > 0 })
        XCTAssertEqual(wholeCount().commands, 1)
        XCTAssertTrue(whole.pipe.isOpen)

        let half = try make(stall: 5)
        let halfCount = counters(half.pipe)
        write(half, bytes: line.prefix(line.count - 1))  // everything but the newline
        hangUp(half.childOut)
        XCTAssertTrue(spin(timeout: 3) { !half.pipe.isOpen })
        XCTAssertEqual(halfCount().commands, 0)
        XCTAssertFalse(half.pipe.rejected)
    }

    /// A write to a child that is gone gives EPIPE, not a signal that would end the input method (here the test process).
    func testSendingToAGoneChildClosesOnce() throws {
        let e = try make(stall: 5)
        let count = counters(e.pipe)
        hangUp(e.childIn)
        e.pipe.send(.close)
        XCTAssertFalse(e.pipe.isOpen)
        e.pipe.send(.snapshot(SettingsSnapshot()))
        e.pipe.send(.close)
        _ = spin(timeout: 0.05)
        XCTAssertEqual(count().closed, 1)
    }

    /// Nobody reads and the pipe is full: the queue's length closes the connection at once, long before the stall limit; snapshots replace
    /// each other and never count.
    func testAFullQueueClosesAtOnceButSnapshotsNeverDo() throws {
        let e = try make(stall: 60)
        let text = String(repeating: "x", count: 100_000)
        e.pipe.send(.diagPreview(id: 1, text: text))  // more than the pipe holds: its rest waits outside the queue
        for _ in 0..<SettingsPipe.maxQueued { e.pipe.send(.status(SettingsStatus())) }
        XCTAssertTrue(e.pipe.isOpen, "a full queue is not over it")
        e.pipe.send(.status(SettingsStatus()))
        XCTAssertFalse(e.pipe.isOpen)

        let s = try make(stall: 60)
        s.pipe.send(.diagPreview(id: 1, text: text))
        for _ in 0..<1_000 { s.pipe.send(.snapshot(SettingsSnapshot())) }
        XCTAssertTrue(s.pipe.isOpen)
        s.pipe.close()
    }

    /// The settings program ends on a line that is empty or over the cap: such an event is left out and the connection stays.
    func testAnEventThatDoesNotFitTheLineIsLeftOut() throws {
        let e = try make(stall: 5)
        var long = SettingsSnapshot()
        long.appProfiles = (0..<SettingsWire.maxLineToSettings / 30).map { AppProfileRow(bundle: String(format: "com.example.app%05d", $0), chat: true) }
        var longUpdate = UpdatesState()
        longUpdate.available = String(repeating: "9", count: SettingsWire.maxLineToSettings + 1)
        var noNumber = UpdatesState()
        noNumber.lastCheck = Date(timeIntervalSinceReferenceDate: .nan)
        for tooLong in [SettingsEvent.snapshot(long), .updates(longUpdate)] {
            XCTAssertGreaterThan(try XCTUnwrap(tooLong.encoded()).count, SettingsWire.maxLineToSettings, "premise")
        }
        let good = SettingsEvent.status(SettingsStatus())
        for event in [.snapshot(long), .updates(longUpdate), .updates(noNumber), good, .close] as [SettingsEvent] {
            e.pipe.send(event)
        }
        let lines = try received(e, until: .close)
        XCTAssertTrue(lines.allSatisfy { !$0.isEmpty && $0.count <= SettingsWire.maxLineToSettings }, "line lengths \(lines.map(\.count))")
        XCTAssertEqual(lines.compactMap { try? SettingsEvent.decode($0) }, [good, .close])
        XCTAssertTrue(e.pipe.isOpen)
    }

    /// A line of exactly the cap still goes out.
    func testAnEventOfExactlyTheCapIsSent() throws {
        let e = try make(stall: 5)
        let room = SettingsWire.maxLineToSettings - (try XCTUnwrap(SettingsEvent.diagPreview(id: 1, text: "").encoded())).count
        for extra in [0, 1] { e.pipe.send(.diagPreview(id: 1, text: String(repeating: "x", count: room + extra))) }
        e.pipe.send(.close)
        XCTAssertEqual(try received(e, until: .close).map(\.count).first, SettingsWire.maxLineToSettings)
        XCTAssertTrue(e.pipe.isOpen)
    }
}
