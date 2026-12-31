import Foundation

/// The bytes of one file of words, or of the one word typed in the settings window (docs/spec/macos-shell.md §9.3). One owner at a time: the
/// importer's queue fills it and hands it to the main thread. Zeroed with `memset_s` by `wipe` and when it goes.
///
/// R2: user data. Not an `Error` and not `CustomStringConvertible`, so it cannot reach a crash report or a log by description.
final class UserWordsImportBuffer: @unchecked Sendable {
    private let base: UnsafeMutableRawPointer
    private let capacity: Int
    private(set) var count = 0

    init(capacity: Int) {
        self.capacity = max(capacity, 1)
        base = .allocate(byteCount: self.capacity, alignment: 1)
        memset(base, 0, self.capacity)
    }

    convenience init(_ text: String) {
        self.init(capacity: text.utf8.count)
        count = UnsafeMutableRawBufferPointer(start: base, count: capacity).initializeMemory(as: UInt8.self, from: text.utf8).initialized.count
    }

    deinit {
        wipe()
        base.deallocate()
    }

    func wipe() {
        memset_s(base, capacity, 0, capacity)
        count = 0
    }

    func withBytes<R>(_ body: (UnsafeRawBufferPointer) -> R) -> R { body(UnsafeRawBufferPointer(start: base, count: count)) }

    /// All of the memory, whatever `count` says (the tests: that nothing is left).
    var isZero: Bool { UnsafeRawBufferPointer(start: base, count: capacity).allSatisfy { $0 == 0 } }

    /// Reads until the end of the file or a full buffer, trying again on EINTR; false on a read error.
    fileprivate func fill(from fd: Int32) -> Bool {
        while count < capacity {
            let n = Darwin.read(fd, base + count, capacity - count)
            if n < 0 {
                if errno == EINTR { continue }
                return false
            }
            if n == 0 { break }
            count += n
        }
        return true
    }
}

/// Reads the file of words the user picked, on a queue of its own (docs/spec/macos-shell.md §9.3). Only a plain file of 1 byte to 1 MiB: a link is
/// not followed (`O_NOFOLLOW`, and the panel does not resolve aliases), and a FIFO opens at once (`O_NONBLOCK`) and is refused by `fstat`.
enum UserWordsImporter {
    /// The most the core takes (docs/spec/user-words.md §4.6).
    static let maxBytes = 1_048_576

    enum Outcome: Sendable {
        case ok(UserWordsImportBuffer)
        case failed(UserWordsImportCode)
    }

    /// `done` comes on the main thread.
    typealias Reader = @MainActor (URL, @escaping @MainActor @Sendable (Outcome) -> Void) -> Void

    private static let queue = DispatchQueue(label: "shanjie.userwords-import", qos: .userInitiated)

    static let inBackground: Reader = { url, done in
        queue.async {
            let outcome = read(url)
            DispatchQueue.main.async { MainActor.assumeIsolated { done(outcome) } }
        }
    }

    nonisolated static func read(_ url: URL) -> Outcome {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        return url.withUnsafeFileSystemRepresentation { path in
            guard let path else { return .failed(.unreadableFile) }
            let fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
            guard fd >= 0 else { return .failed(.unreadableFile) }
            defer { close(fd) }
            var st = stat()
            guard fstat(fd, &st) == 0, st.st_mode & S_IFMT == S_IFREG, st.st_size > 0 else { return .failed(.unreadableFile) }
            guard st.st_size <= off_t(maxBytes) else { return .failed(.tooLarge) }
            // One byte more than is allowed: the file may have grown since.
            let buffer = UserWordsImportBuffer(capacity: maxBytes + 1)
            guard buffer.fill(from: fd), buffer.count > 0 else { return .failed(.unreadableFile) }
            return buffer.count <= maxBytes ? .ok(buffer) : .failed(.tooLarge)
        }
    }
}

extension Shell {
    /// Adds the words of `buffer`, or with `dryRun` only says what would come of it. Without an engine the list is not open.
    func importUserWords(_ buffer: UserWordsImportBuffer, format: UserWordsImportFormat, columns: UserWordsImportColumns, dryRun: Bool) -> UserWordsImportResult {
        engine?.userWordsImport(buffer, format: format, columns: columns, dryRun: dryRun) ?? UserWordsImportResult(.unavailable)
    }

    /// One word as one row, so the same rules hold for it as for a file.
    func addUserWord(reading: String, word: String) -> UserWordsImportResult {
        importUserWords(UserWordsImportBuffer("\(reading)\t\(word)"), format: .tsv, columns: .readingFirst, dryRun: false)
    }

    func inspectReading(_ query: String, left: String) -> InspectResult {
        engine?.inspectReading(query, left: left) ?? InspectResult(.notLoaded)
    }
}
