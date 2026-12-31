import Foundation
import XCTest
@testable import ShanjieKit

#if DEBUG || SHANJIE_TIMING
/// docs/spec/macos-shell.md §14.4, §14.5: what the timing log of the prediction row must not write, and how it opens its file. The tests are built with `DEBUG`,
/// which has the log. A release build of the tests, for the benchmarks, has none and leaves these out; that a shipped build has none is checked on the
/// executable by scripts/build-app.sh.
@MainActor
final class PredTimingLogTests: XCTestCase {
    private var dir: URL!
    private var secure = false

    override func setUp() async throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDown() async throws { try? FileManager.default.removeItem(at: dir) }

    private func log(file: String? = nil) -> PredTimingLog {
        let l = PredTimingLog(isSecureInput: { [unowned self] in self.secure })
        l.clock = { 7 }
        l.configure(enabled: true, file: file)
        return l
    }

    private func path(_ name: String) -> String { dir.appendingPathComponent(name).path }
    private func mode(_ path: String) throws -> Int {
        try XCTUnwrap(FileManager.default.attributesOfItem(atPath: path)[.posixPermissions] as? Int)
    }
    private func text(_ path: String) throws -> String { try String(contentsOfFile: path, encoding: .utf8) }

    // MARK: secure input

    /// No line of any kind while secure input is on, in memory or in the file, and afterwards nothing tells how many keys were typed: not the numbers, not a late
    /// line of one of those keys, not the catch-up count.
    func testSecureInputLeavesNoLineAndNoGap() throws {
        let file = path("secure")
        let l = log(file: file)
        let a = l.key()
        l.row(a, drawn: true)
        l.catchUps(a, 1)
        let before = l.lines
        XCTAssertEqual(before, ["key\t1\t7", "row\t1\t7\tdrawn", "catchups\t1\t1"])

        secure = true
        l.catchUps(a, 2)
        var hidden: [Int] = []
        for i in 0..<5 {
            let s = l.key()
            hidden.append(s)
            l.marked(s)
            l.row(s, drawn: true)
            l.row(a, drawn: false)
            l.timeoutHide(s)
            l.flicker(s)
            l.catchUps(s, UInt64(2 + i))
        }
        l.mode("background")
        XCTAssertEqual(l.lines, before)
        XCTAssertEqual(try text(file), before.map { $0 + "\n" }.joined())

        secure = false
        for s in hidden { l.marked(s); l.row(s, drawn: true); l.timeoutHide(s); l.flicker(s); l.catchUps(s, 6) }
        XCTAssertEqual(l.lines, before, "late lines of the hidden keys")
        let b = l.key()
        l.catchUps(b, 7)
        l.key()
        XCTAssertEqual(Array(l.lines.dropFirst(before.count)), ["key\t2\t7", "catchups\t2\t2", "delivered\t2\t0", "key\t3\t7"])
        XCTAssertEqual(l.seq, 8, "the shell's own count goes on")
        XCTAssertEqual(l.timeoutHides, 10, "so do the event counts, in memory only")
    }

    /// Secure input comes on while a key is being written down, at each of the moments the log asks: no number is skipped.
    func testSecureInputInTheMiddleOfAKeySkipsNoNumber() {
        for moment in 1...4 {
            var asked = 0, armed = false
            let l = PredTimingLog(isSecureInput: { asked += 1; return armed && asked >= moment })
            l.clock = { 7 }
            l.configure(enabled: true, file: nil)
            l.key()
            (asked, armed) = (0, true)
            l.key()
            let written = l.lines.filter { $0.hasPrefix("key") }.count
            XCTAssertEqual(written, moment == 4 ? 2 : 1, "premise: asked three times for a key")
            armed = false
            l.key()
            XCTAssertEqual(l.lines.last, "key\t\(written + 1)\t7", "moment \(moment)")
        }
    }

    /// The core's count starts again with a new engine.
    func testCatchUpsOfANewEngine() {
        let l = log()
        secure = true
        l.catchUps(l.key(), 5)
        secure = false
        l.catchUps(l.key(), 6)
        l.catchUps(l.key(), 2)
        XCTAssertEqual(l.lines.filter { $0.hasPrefix("catchups") }, ["catchups\t1\t1", "catchups\t2\t2"])
        // The next engine is at 3 already after its first key, more than the last one had: only `configure` tells them apart.
        secure = true
        l.catchUps(l.key(), 3)
        secure = false
        l.configure(enabled: true, file: nil)
        l.catchUps(l.key(), 3)
        XCTAssertEqual(l.lines.last, "catchups\t3\t3")
        // The same with its first key hidden: all 4 of that key are left out, not only what is above the last engine's 3.
        l.configure(enabled: true, file: nil)
        secure = true
        l.catchUps(l.key(), 4)
        secure = false
        l.catchUps(l.key(), 5)
        XCTAssertEqual(l.lines.last, "catchups\t4\t1")
    }

    func testOffWritesNothing() {
        let file = path("off")
        let l = log(file: file)
        l.configure(enabled: false, file: file)
        let s = l.key()
        l.mode("sync"); l.marked(s); l.row(s, drawn: true); l.timeoutHide(s); l.flicker(s); l.catchUps(s, 1)
        XCTAssertTrue(l.lines.isEmpty)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file))
    }

    // MARK: the file

    func testTheFileIsPrivateAndAppendedTo() throws {
        let new = path("new")
        log(file: new).mode("sync")
        XCTAssertEqual(try mode(new), 0o600)
        let l = log(file: new)
        l.mode("off")
        l.mode("off")
        XCTAssertEqual(try text(new), "mode\tsync\nmode\toff\nmode\toff\n")

        let old = path("old")
        try "x\n".write(toFile: old, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: old)
        log(file: old).mode("sync")
        XCTAssertEqual(try text(old), "x\nmode\tsync\n")
        XCTAssertEqual(try mode(old), 0o600, "a file that others could read is closed to them first")
    }

    /// Whatever sits at the path and is not this user's own plain file: not written, not changed; the lines stay in memory.
    func testLinksPipesAndDirectoriesAreRefused() throws {
        let target = path("target")
        try "x\n".write(toFile: target, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: target)
        let symlink = path("symlink"), dangling = path("dangling"), fifo = path("fifo"), folder = path("folder")
        try FileManager.default.createSymbolicLink(atPath: symlink, withDestinationPath: target)
        try FileManager.default.createSymbolicLink(atPath: dangling, withDestinationPath: path("made"))
        XCTAssertEqual(mkfifo(fifo, 0o600), 0)
        try FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: false)
        for p in [symlink, dangling, fifo, folder, path("none/x")] {
            let l = log(file: p)
            l.mode("sync")
            l.mode("off")
            XCTAssertEqual(l.lines, ["mode\tsync", "mode\toff"], p)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: path("made")), "no file made through a link")

        // Refused is for this engine only: the next one looks again.
        let l = log(file: symlink)
        l.mode("sync")
        try FileManager.default.removeItem(atPath: symlink)
        l.mode("off")
        XCTAssertFalse(FileManager.default.fileExists(atPath: symlink), "not tried again for every line")
        l.configure(enabled: true, file: symlink)
        l.mode("off")
        XCTAssertEqual(try text(symlink), "mode\toff\n")

        let hard = path("hard")
        try FileManager.default.linkItem(atPath: target, toPath: hard)
        log(file: hard).mode("sync")
        XCTAssertEqual(try text(target), "x\n")
        XCTAssertEqual(try mode(target), 0o644)
    }

    /// A reader on the pipe: without one the open fails by itself, so this is what shows that the kind of file is checked.
    func testAPipeWithAReaderIsRefused() throws {
        let fifo = path("fifo")
        XCTAssertEqual(mkfifo(fifo, 0o600), 0)
        let reader = open(fifo, O_RDONLY | O_NONBLOCK)
        XCTAssertGreaterThanOrEqual(reader, 0)
        defer { close(reader) }
        log(file: fifo).mode("sync")
        var byte: UInt8 = 0
        XCTAssertLessThanOrEqual(read(reader, &byte, 1), 0, "nothing arrives")
    }

    // MARK: the limits

    func testTheLinesInMemoryAreLimitedAndTrimmed() {
        let l = log()
        for i in 0..<(PredTimingLog.maxLines * 2 + 1) { l.mode("\(i)") }
        XCTAssertLessThanOrEqual(l.lines.count, PredTimingLog.maxLines)
        XCTAssertGreaterThanOrEqual(l.lines.count, PredTimingLog.maxLines / 2)
        XCTAssertEqual(l.lines.last, "mode\t\(PredTimingLog.maxLines * 2)", "the newest stay")
        l.trim()
        XCTAssertTrue(l.lines.isEmpty)
        l.mode("sync")
        XCTAssertEqual(l.lines, ["mode\tsync"])
    }

    func testTheFileIsLimited() throws {
        let file = path("full")
        XCTAssertTrue(FileManager.default.createFile(atPath: file, contents: nil))
        XCTAssertEqual(truncate(file, off_t(PredTimingLog.maxFileBytes - 20)), 0)
        let l = log(file: file)
        for _ in 0..<5 { l.mode("sync") }  // 10 bytes each: two fit
        XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: file)[.size] as? Int, PredTimingLog.maxFileBytes)
        XCTAssertEqual(l.lines.count, 5)
    }

    // MARK: the packaging check

    /// scripts/build-app.sh tells by this text whether an executable has the log. With another text there, a shipped build that has the log would pass.
    func testThePackagingLooksForTheTextThatIsCompiledIn() throws {
        let script = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../../scripts/build-app.sh").standardized
        XCTAssertTrue(try String(contentsOf: script, encoding: .utf8).contains("PRED_LOG_MARK='\(PredTimingLog.fileRefused)'\n"))
    }

    // MARK: the preferences

    /// A value in the global domain, which `UserDefaults` falls back to, does not count: any program can write one for every other.
    func testTheGlobalDomainDoesNotCount() throws {
        let global = try XCTUnwrap(UserDefaults.standard.persistentDomain(forName: UserDefaults.globalDomain))
        let own = UserDefaults.standard.persistentDomain(forName: Bundle.main.bundleIdentifier ?? ProcessInfo.processInfo.processName) ?? [:]
        guard let key = global.keys.sorted().first(where: { own[$0] == nil && UserDefaults.standard.object(forKey: $0) != nil }) else {
            throw XCTSkip("the global domain is empty here")
        }
        XCTAssertNil(PredTimingLog.ownPreference(key), key)
        XCTAssertNotNil(PredTimingLog.ownPreference(key, application: kCFPreferencesAnyApplication), "premise: \(key) is there")
    }
}
#endif
