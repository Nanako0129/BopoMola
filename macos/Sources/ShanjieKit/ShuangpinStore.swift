import Foundation

/// The Double Pinyin scheme of layout 2 (docs/spec/macos-shell.md §9.3, docs/spec/keys-and-composition.md §2.3): the two built-in schemes
/// (`SHANJIE_SHUANGPIN_MICROSOFT`, the default, and `SHANJIE_SHUANGPIN_GB`) and the imported one. Stored under its raw value.
public enum ShuangpinScheme: String, Sendable, CaseIterable {
    case microsoft
    case gb
    case custom
}

/// The bytes of one custom scheme file (1...65536 bytes, `SHANJIE_SHUANGPIN_MAX_BYTES`).
///
/// R2: user data. Deliberately not an `Error` and not `CustomStringConvertible` or `CustomDebugStringConvertible`, so it cannot
/// reach a crash report or a log by description.
public struct ShuangpinSchemeData: Sendable, Equatable {
    let bytes: [UInt8]
    init(_ bytes: [UInt8]) { self.bytes = bytes }
}

/// Where the scheme choice and the imported file's display name are kept (docs/spec/macos-shell.md §9.3): keys `shuangpinScheme`
/// (`microsoft`, `gb` or `custom`; absent or anything else is `microsoft`) and `shuangpinCustomName` (the sanitized basename, never a
/// path). Setting `nil` removes the key. The app keeps them in its own UserDefaults; ShanjieKit and the tests only have the in-memory store.
@MainActor
public protocol ShuangpinStore: AnyObject {
    var shuangpinScheme: String? { get set }
    var shuangpinCustomName: String? { get set }
}

/// The in-memory ShuangpinStore. It keeps raw values, as UserDefaults does, and reads them back as `String` only (`as? String`), so a test
/// can plant a value of another type (an `NSNumber`) the way a tampered preferences file would.
@MainActor
public final class MemoryShuangpinStore: ShuangpinStore {
    public var raw: [String: Any] = [:]
    public init(scheme: Any? = nil, customName: Any? = nil) {
        raw["shuangpinScheme"] = scheme
        raw["shuangpinCustomName"] = customName
    }
    public var shuangpinScheme: String? {
        get { raw["shuangpinScheme"] as? String }
        set { raw["shuangpinScheme"] = newValue }
    }
    public var shuangpinCustomName: String? {
        get { raw["shuangpinCustomName"] as? String }
        set { raw["shuangpinCustomName"] = newValue }
    }
}

/// Where the imported scheme file is kept (docs/spec/privacy.md §6.1). `load` gives nil for no file and for any file that is not exactly
/// what `save` writes (fail closed); `save` is atomic; `delete` removes the file and a stale temporary file.
@MainActor
public protocol ShuangpinFileStore: AnyObject {
    func load() -> ShuangpinSchemeData?
    func save(_ data: ShuangpinSchemeData) -> Bool
    func delete() -> Bool
}

/// The in-memory ShuangpinFileStore for the tests.
@MainActor
public final class MemoryShuangpinFileStore: ShuangpinFileStore {
    public var stored: ShuangpinSchemeData?
    public var failSave = false
    public init(_ stored: ShuangpinSchemeData? = nil) { self.stored = stored }
    public func load() -> ShuangpinSchemeData? { stored }
    public func save(_ data: ShuangpinSchemeData) -> Bool {
        guard !failSave else { return false }
        stored = data
        return true
    }
    public func delete() -> Bool {
        stored = nil
        return true
    }
}

/// The custom scheme file in the container, `<directory>/shuangpin-custom.scheme` (the app passes `Shell.shuangpinSchemesURL()`;
/// docs/spec/privacy.md §6.1): every access goes through a descriptor of the directory itself (`O_NOFOLLOW`, owned by this user), so the
/// directory cannot be swapped for a link between the check and the use. Nothing here logs.
@MainActor
public final class DiskShuangpinFileStore: ShuangpinFileStore {
    static let fileName = "shuangpin-custom.scheme"
    static let tempName = "shuangpin-custom.scheme.tmp"
    private let directory: URL

    public init(directory: URL) { self.directory = directory }

    /// The directory, opened without following a link and checked to be a directory this user owns; nil otherwise (and on ENOENT).
    /// `create` makes the leaf directory (0700) first when it is missing; its parent is never created or changed.
    private func openDirectory(create: Bool) -> Int32? {
        directory.withUnsafeFileSystemRepresentation { path -> Int32? in
            guard let path else { return nil }
            if create, mkdir(path, 0o700) != 0, errno != EEXIST { return nil }
            let fd = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
            guard fd >= 0 else { return nil }
            var st = stat()
            guard fstat(fd, &st) == 0, st.st_mode & S_IFMT == S_IFDIR, st.st_uid == geteuid() else {
                close(fd)
                return nil
            }
            return fd
        }
    }

    public func load() -> ShuangpinSchemeData? {
        guard let dir = openDirectory(create: false) else { return nil }
        defer { close(dir) }
        let fd = openat(dir, Self.fileName, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0, st.st_mode & S_IFMT == S_IFREG, st.st_uid == geteuid(),
              (1...Int64(CoreEngine.shuangpinMaxBytes)).contains(Int64(st.st_size)) else { return nil }
        guard case .ok(let data) = ShuangpinImporter.readBounded(fd) else { return nil }
        return data
    }

    public func save(_ data: ShuangpinSchemeData) -> Bool {
        guard (1...CoreEngine.shuangpinMaxBytes).contains(data.bytes.count), let dir = openDirectory(create: true) else { return false }
        defer { close(dir) }
        var st = stat()
        guard fstat(dir, &st) == 0 else { return false }
        if st.st_mode & 0o077 != 0, fchmod(dir, 0o700) != 0 { return false }
        if unlinkat(dir, Self.tempName, 0) != 0, errno != ENOENT { return false }
        let fd = openat(dir, Self.tempName, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { return false }
        var ok = fchmod(fd, 0o600) == 0 && Self.writeAll(fd, data.bytes)
            && (fcntl(fd, F_BARRIERFSYNC) == 0 || fcntl(fd, F_FULLFSYNC) == 0)
        ok = close(fd) == 0 && ok
        ok = ok && renameat(dir, Self.tempName, dir, Self.fileName) == 0
        if !ok { unlinkat(dir, Self.tempName, 0) }
        return ok
    }

    public func delete() -> Bool {
        guard let dir = openDirectory(create: false) else {
            // A missing directory holds nothing; anything else that is not a directory of ours fails.
            return directory.withUnsafeFileSystemRepresentation { p in p.map { var st = stat(); return lstat($0, &st) != 0 && errno == ENOENT } ?? false }
        }
        defer { close(dir) }
        var ok = true
        for name in [Self.fileName, Self.tempName] where unlinkat(dir, name, 0) != 0 && errno != ENOENT { ok = false }
        return ok
    }

    private static func writeAll(_ fd: Int32, _ bytes: [UInt8]) -> Bool {
        bytes.withUnsafeBytes { buf -> Bool in
            var off = 0
            while off < buf.count {
                let n = write(fd, buf.baseAddress! + off, buf.count - off)
                if n < 0 {
                    if errno == EINTR { continue }
                    return false
                }
                if n == 0 { return false }
                off += n
            }
            return true
        }
    }
}

/// Why an import was refused; each has one fixed message (`MenuEntry.Text`). No path, name, length or system error is kept (R2).
public enum ShuangpinImportFailure: Sendable, Equatable {
    case unreadable
    case size
    case invalid
    case save
}

/// The outcome of reading a user-selected file. Not an `Error` (R2).
public enum ShuangpinImportResult: Sendable {
    case ok(ShuangpinSchemeData)
    case failed(ShuangpinImportFailure)
}

/// Reads a file the user picked (docs/spec/macos-shell.md §9.3), off the main thread: a link to a regular file is followed (Finder aliases
/// and dotfile managers), anything that is not a regular file of 1...65536 bytes is refused without blocking (`O_NONBLOCK`: a FIFO opens
/// at once and is then refused by `fstat`), then the bytes are checked by the core's stateless `shanjie_shuangpin_validate`.
public enum ShuangpinImporter {
    public nonisolated static func read(_ url: URL) -> ShuangpinImportResult {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let result: ShuangpinImportResult = url.withUnsafeFileSystemRepresentation { path in
            guard let path else { return .failed(.unreadable) }
            let fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
            guard fd >= 0 else { return .failed(.unreadable) }
            defer { close(fd) }
            var st = stat()
            guard fstat(fd, &st) == 0, st.st_mode & S_IFMT == S_IFREG else { return .failed(.unreadable) }
            guard (1...Int64(CoreEngine.shuangpinMaxBytes)).contains(Int64(st.st_size)) else { return .failed(.size) }
            return readBounded(fd)
        }
        guard case .ok(let data) = result else { return result }
        return CoreEngine.validateShuangpin(data) == 0 ? .ok(data) : .failed(.invalid)
    }

    /// Reads at most one byte past the cap, retrying EINTR (and EAGAIN, which a regular file opened `O_NONBLOCK` does not return);
    /// `.unreadable` for a read error, `.size` for 0 bytes or more than the cap (the file grew).
    nonisolated static func readBounded(_ fd: Int32) -> ShuangpinImportResult {
        let cap = CoreEngine.shuangpinMaxBytes + 1
        var bytes = [UInt8](repeating: 0, count: cap)
        var got = 0
        let ok = bytes.withUnsafeMutableBytes { buf -> Bool in
            while got < cap {
                let n = Darwin.read(fd, buf.baseAddress! + got, cap - got)
                if n < 0 {
                    if errno == EINTR { continue }
                    return false
                }
                if n == 0 { break }
                got += n
            }
            return true
        }
        guard ok else { return .failed(.unreadable) }
        guard (1...CoreEngine.shuangpinMaxBytes).contains(got) else { return .failed(.size) }
        bytes.removeSubrange(got...)
        return .ok(ShuangpinSchemeData(bytes))
    }
}

/// The display name of an imported file (docs/spec/macos-shell.md §9.3): the last path segment only, without control, bidirectional,
/// line-separator or invisible characters, trimmed, at most 64 Unicode scalars cut on a character boundary; anything empty is `fallback`.
public enum ShuangpinNameSanitizer {
    public static let fallback = "自訂方案"
    static let maxScalars = 64
    static let scanScalars = 4096

    private static func dropped(_ s: Unicode.Scalar) -> Bool {
        switch s.value {
        case 0x00...0x1F, 0x7F...0x9F: return true               // C0, DEL, C1
        case 0x202A...0x202E, 0x2066...0x2069, 0x061C, 0x200E, 0x200F: return true  // BiDi controls
        case 0x2028, 0x2029: return true                         // line and paragraph separators
        case 0xFEFF, 0x200B, 0x200C, 0x2060, 0x00AD: return true // BOM, zero-width, word joiner, soft hyphen
        case 0x2F, 0x5C: return true                             // / and \
        default: return false
        }
    }

    public static func sanitize(_ raw: String?) -> String {
        guard let raw else { return fallback }
        var scalars = Array(raw.unicodeScalars.prefix(scanScalars))
        if let last = scalars.lastIndex(where: { $0 == "/" || $0 == "\\" }) { scalars.removeSubrange(...last) }
        var view = String.UnicodeScalarView()
        view.append(contentsOf: scalars.filter { !dropped($0) })
        let name = String(view).trimmingCharacters(in: .whitespacesAndNewlines).precomposedStringWithCanonicalMapping
        guard !name.isEmpty, name != ".", name != ".." else { return fallback }
        guard name.unicodeScalars.count > maxScalars else { return name }
        var out = "", n = 0
        for ch in name {
            let c = ch.unicodeScalars.count
            if n + c > maxScalars - 1 { break }  // room for the ellipsis
            out.append(ch)
            n += c
        }
        return out.isEmpty ? fallback : out + "…"
    }
}

extension Shell {
    /// `~/Library/Application Support/shanjie-schemes` for the app (in the container when sandboxed); `nil` if the system has no such folder.
    /// A sibling of `learningURL()`, so the learning folder's backup flag and the clear never touch it. Nothing is created here.
    public static func shuangpinSchemesURL() -> URL? {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first?
            .appendingPathComponent("shanjie-schemes", isDirectory: true)
    }
}
