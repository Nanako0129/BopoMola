@testable import ShanjieInstall
import XCTest

final class KeyboardSettingsRefreshTests: XCTestCase {
    private let fs = FileManager.default
    private let directory = "com.apple.Keyboard-Settings.extension"

    func testRefreshStopsSettingsBeforeDeletingCachesAndThenRestartsSwitchers() {
        let root = URL(fileURLWithPath: "/cache root", isDirectory: true)
        var calls: [[String]] = []
        KeyboardSettingsRefresh.refresh(cacheRoot: root, userID: 501, signal: { calls.append($0) }, removeCaches: {
            XCTAssertEqual($0, root.appendingPathComponent(self.directory, isDirectory: true))
            calls.append(["delete caches"])
        })
        XCTAssertEqual(calls, [
            ["-U", "501", "-x", "System Settings"],
            ["-KILL", "-U", "501", "-f", KeyboardSettingsRefresh.settingsExtensionPattern],
            ["delete caches"],
            ["-KILL", "-U", "501", "-x", "TextInputSwitcher"],
            ["-KILL", "-U", "501", "-x", "CursorUIViewService"],
        ])
    }

    func testSettingsExtensionPatternMatchesTheRunningExtensionWithItsArgumentsOnly() throws {
        let executable = "/System/Library/ExtensionKit/Extensions/KeyboardSettings.appex/Contents/MacOS/KeyboardSettings"
        let intents = "/System/Library/ExtensionKit/Extensions/KeyboardSettingsIntents.appex/Contents/MacOS/KeyboardSettingsIntents"
        let cases: [(commandLine: String, matches: Bool)] = [
            (executable + #" -BSServiceDomains {"XPCService":{}} -LaunchArguments e30="#, true),
            (executable, true),
            (intents + #" -BSServiceDomains {"XPCService":{}}"#, false),
            ("/usr/bin/editor " + executable, false),
        ]
        let standIns = try cases.map { try startStandIn(commandLine: $0.commandLine) }
        defer { standIns.forEach { $0.terminate() } }

        let matched = try pgrep(["-U", String(getuid()), "-f", KeyboardSettingsRefresh.settingsExtensionPattern])
        for (standIn, expected) in zip(standIns, cases) {
            XCTAssertEqual(matched.contains(standIn.processIdentifier), expected.matches, expected.commandLine)
        }
    }

    private func startStandIn(commandLine: String) throws -> Process {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = ["-c", #"exec -a "$1" /bin/cat"#, "stand-in", commandLine]
        process.standardInput = Pipe()
        try process.run()
        for _ in 0..<50 {
            let shown = try output(of: "/bin/ps", ["-o", "command=", "-p", String(process.processIdentifier)])
            if shown.trimmingCharacters(in: .newlines) == commandLine { return process }
            Thread.sleep(forTimeInterval: 0.1)
        }
        process.terminate()
        throw StandInDidNotStart(commandLine: commandLine)
    }

    private struct StandInDidNotStart: Error { let commandLine: String }

    private func pgrep(_ arguments: [String]) throws -> Set<Int32> {
        let text = try output(of: "/usr/bin/pgrep", arguments)
        return Set(text.split(whereSeparator: \.isNewline).compactMap { Int32($0) })
    }

    private func output(of tool: String, _ arguments: [String]) throws -> String {
        let process = Process()
        let pipe = Pipe()
        process.executableURL = URL(fileURLWithPath: tool)
        process.arguments = arguments
        process.standardOutput = pipe
        process.environment = ["LC_ALL": "en_US.UTF-8"]
        try process.run()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return String(decoding: data, as: UTF8.self)
    }

    func testOnlyRegularFilesWithThePrefixInsideTheExtensionCacheAreRemoved() throws {
        let root = fs.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let cache = root.appendingPathComponent(directory, isDirectory: true)
        let nested = cache.appendingPathComponent("com.apple.IntlDataCache.directory", isDirectory: true)
        try fs.createDirectory(at: nested, withIntermediateDirectories: true)
        defer { try? fs.removeItem(at: root) }
        let prefix = "com.apple.IntlDataCache"
        let matching = [".le", ".le.kbdx", ".future"].map { cache.appendingPathComponent(prefix + $0) }
        let kept = [
            root.appendingPathComponent(prefix + ".outside"),
            nested.appendingPathComponent(prefix + ".nested"),
            cache.appendingPathComponent("other-" + prefix + ".le"),
            cache.appendingPathComponent("com.apple.intlDataCache.different-case"),
        ]
        for file in matching + kept {
            try Data([1]).write(to: file)
        }
        let link = cache.appendingPathComponent(prefix + ".link")
        let dangling = cache.appendingPathComponent(prefix + ".dangling")
        try fs.createSymbolicLink(at: link, withDestinationURL: kept[0])
        try fs.createSymbolicLink(at: dangling, withDestinationURL: root.appendingPathComponent("missing"))

        KeyboardSettingsRefresh.refresh(cacheRoot: root, userID: 501, signal: { _ in }, removeCaches: KeyboardSettingsRefresh.removeCaches)

        for file in matching { XCTAssertFalse(fs.fileExists(atPath: file.path)) }
        for file in kept { XCTAssertEqual(try Data(contentsOf: file), Data([1])) }
        XCTAssertEqual(try fs.destinationOfSymbolicLink(atPath: link.path), kept[0].path)
        XCTAssertEqual(try fs.destinationOfSymbolicLink(atPath: dangling.path), root.appendingPathComponent("missing").path)
    }

    func testMissingCacheAndSymlinkedCacheDirectoryAreHarmless() throws {
        let root = fs.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try fs.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? fs.removeItem(at: root) }

        var signals = 0
        let signal: ([String]) -> Void = { _ in signals += 1 }
        KeyboardSettingsRefresh.refresh(cacheRoot: nil, userID: 501, signal: signal, removeCaches: { _ in XCTFail("there is no cache root") })
        KeyboardSettingsRefresh.refresh(cacheRoot: root, userID: 501, signal: signal, removeCaches: KeyboardSettingsRefresh.removeCaches)
        XCTAssertEqual(signals, 8)

        let outside = root.appendingPathComponent("com.apple.IntlDataCache.le")
        try Data([1]).write(to: outside)
        try fs.createSymbolicLink(at: root.appendingPathComponent(directory), withDestinationURL: root)
        KeyboardSettingsRefresh.refresh(cacheRoot: root, userID: 501, signal: signal, removeCaches: KeyboardSettingsRefresh.removeCaches)
        XCTAssertEqual(try Data(contentsOf: outside), Data([1]))
        XCTAssertEqual(signals, 12)
    }
}
