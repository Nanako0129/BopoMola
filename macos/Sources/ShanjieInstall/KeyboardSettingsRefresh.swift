import Darwin
import Foundation

public enum KeyboardSettingsRefresh {
    static let settingsExtensionPattern = #"^/System/Library/ExtensionKit/Extensions/KeyboardSettings\.appex/Contents/MacOS/KeyboardSettings( |$)"#

    public static func refresh() {
        refresh(cacheRoot: userCacheRoot(), userID: getuid(), signal: signal, removeCaches: removeCaches)
    }

    static func refresh(cacheRoot: URL?, userID: uid_t, signal: ([String]) -> Void, removeCaches: (URL) -> Void) {
        let user = ["-U", String(userID)]
        signal(user + ["-x", "System Settings"])
        signal(["-KILL"] + user + ["-f", settingsExtensionPattern])
        if let cacheRoot {
            removeCaches(cacheRoot.appendingPathComponent("com.apple.Keyboard-Settings.extension", isDirectory: true))
        }
        signal(["-KILL"] + user + ["-x", "TextInputSwitcher"])
        signal(["-KILL"] + user + ["-x", "CursorUIViewService"])
    }

    static func removeCaches(in directory: URL) {
        let fd = Darwin.open(directory.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { return }
        defer { close(fd) }
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: directory.path) else { return }
        for name in names where name.hasPrefix("com.apple.IntlDataCache") {
            var info = stat()
            guard fstatat(fd, name, &info, AT_SYMLINK_NOFOLLOW) == 0,
                  info.st_mode & S_IFMT == S_IFREG else { continue }
            _ = unlinkat(fd, name, 0)
        }
    }

    private static func userCacheRoot() -> URL? {
        let key = _CS_DARWIN_USER_CACHE_DIR
        let size = confstr(key, nil, 0)
        guard size > 1 else { return nil }
        var bytes = [CChar](repeating: 0, count: size)
        guard confstr(key, &bytes, bytes.count) == size,
              let path = String(bytes: bytes.dropLast().map(UInt8.init(bitPattern:)), encoding: .utf8),
              path.hasPrefix("/") else { return nil }
        return URL(fileURLWithPath: path, isDirectory: true)
    }

    private static func signal(_ arguments: [String]) {
        guard run("pkill", arguments), arguments.last == "System Settings" else { return }
        for _ in 0..<10 {
            guard run("pgrep", arguments) else { return }
            Thread.sleep(forTimeInterval: 0.05)
        }
    }

    private static func run(_ tool: String, _ arguments: [String]) -> Bool {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/\(tool)")
        process.arguments = arguments
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return false }
        process.waitUntilExit()
        return process.terminationStatus == 0
    }
}
