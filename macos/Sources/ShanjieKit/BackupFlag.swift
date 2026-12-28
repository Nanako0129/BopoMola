import Foundation

/// Where the learning directory's "do not back up" flag is read and written (docs/spec/learning.md §10.6, §11.1). Both are answered by another process of the
/// system, started when it is not running, and that can take long on a Mac that is short of memory. The system asks for the input menu whenever an app
/// comes to the front, and a key waits for the main thread, so the main thread never waits for the answer.
/// The app passes `QueueBackupFlag`; the tests pass one they complete by hand, and the rigs that do not test it get `ImmediateBackupFlag`.
@MainActor
public protocol BackupFlag: AnyObject {
    /// `done` gets whether the directory is excluded; false when that cannot be read.
    func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void)
    /// `done` gets whether the flag was set.
    func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void)
}

enum BackupFlagFile {
    static func read(_ directory: URL) -> Bool {
        var dir = directory
        dir.removeAllCachedResourceValues()  // a URL keeps what it read until the main run loop turns
        return (try? dir.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup) == true
    }

    static func write(_ excluded: Bool, _ directory: URL) -> Bool {
        var dir = directory
        var values = URLResourceValues()
        values.isExcludedFromBackup = excluded
        do { try dir.setResourceValues(values) } catch { return false }
        return true
    }
}

/// The app's: one serial queue, so a read asked for before a write cannot answer after it. The results come back through `DispatchQueue.main.async`.
public final class QueueBackupFlag: BackupFlag {
    private let queue = DispatchQueue(label: "com.nyanako.inputmethod.shanjie.backupflag", qos: .utility)

    public init() {}

    public func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) {
        queue.async {
            let excluded = BackupFlagFile.read(directory)
            DispatchQueue.main.async { done(excluded) }
        }
    }

    public func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) {
        queue.async {
            let ok = BackupFlagFile.write(excluded, directory)
            DispatchQueue.main.async { done(ok) }
        }
    }
}

/// Does the work in the call: the default of `Shell.init`.
public final class ImmediateBackupFlag: BackupFlag {
    public init() {}
    public func read(_ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) { done(BackupFlagFile.read(directory)) }
    public func write(_ excluded: Bool, _ directory: URL, done: @escaping @MainActor @Sendable (Bool) -> Void) { done(BackupFlagFile.write(excluded, directory)) }
}
