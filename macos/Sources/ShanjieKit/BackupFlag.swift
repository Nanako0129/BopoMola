import Foundation

/// Where the learning directory's "do not back up" flag is read and written (docs/spec/learning.md §10.6, §11.1). Both are answered by another process of the
/// system, started when it is not running, and that can take long on a Mac that is short of memory. The system asks for the input menu whenever an app
/// comes to the front, and a key waits for the main thread, so the main thread never waits for the answer.
/// `Shell.init` takes `QueueBackupFlag` unless told otherwise; the tests pass one they complete by hand, or one that answers in the call.
@MainActor
public protocol BackupFlag: AnyObject {
    /// `done` gets whether the directory is excluded; nil when that cannot be read.
    func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool?) -> Void)
    /// `done` gets whether the flag was set.
    func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void)
}

enum BackupFlagFile {
    static func read(_ directory: URL) -> Bool? {
        var dir = directory
        dir.removeAllCachedResourceValues()  // a URL keeps what it read until the main run loop turns
        return try? dir.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup
    }

    static func write(_ excluded: Bool, _ directory: URL) -> Bool {
        var dir = directory
        var values = URLResourceValues()
        values.isExcludedFromBackup = excluded
        do { try dir.setResourceValues(values) } catch { return false }
        return true
    }
}

/// The app's. A change does not wait behind a slow read: the user asked for it, and it is lost if the input method ends first. Changes keep their order. The
/// results come back through `DispatchQueue.main.async`; `Shell` decides which of them count.
public final class QueueBackupFlag: BackupFlag {
    private let reads = DispatchQueue(label: "com.nyanako.inputmethod.shanjie.backupflag.read", qos: .utility)
    private let writes = DispatchQueue(label: "com.nyanako.inputmethod.shanjie.backupflag.write", qos: .userInitiated)
    private let readFile: @Sendable (URL) -> Bool?
    private let writeFile: @Sendable (Bool, URL) -> Bool

    public convenience init() { self.init(read: { BackupFlagFile.read($0) }, write: { BackupFlagFile.write($0, $1) }) }

    /// For the test that holds the system's answer back.
    init(read: @escaping @Sendable (URL) -> Bool?, write: @escaping @Sendable (Bool, URL) -> Bool) {
        readFile = read
        writeFile = write
    }

    public func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool?) -> Void) {
        reads.async { [readFile] in
            let excluded = readFile(directory)
            DispatchQueue.main.async { done(excluded) }
        }
    }

    public func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) {
        writes.async { [writeFile] in
            let ok = writeFile(excluded, directory)
            DispatchQueue.main.async { done(ok) }
        }
    }
}
