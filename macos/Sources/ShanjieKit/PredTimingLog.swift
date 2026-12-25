import Foundation

/// Where the prediction row's timing log is switched on and put (docs/spec/macos-shell.md §14.4). Diagnostic preferences, not in the settings window; the two of
/// the timing log do nothing in a build without it (`PredTimingLog.compiledIn`), which every shipped build is. `predictionAsync` (the row computed in the background, default on when the key is absent) is
/// here too because it is the other diagnostic switch of the row: it is read when an engine is built, so a change waits for the next engine. So is
/// `predictionModel` (the small model orders the background row, docs/spec/prediction.md §3.3 step 8; off when the key is absent).
@MainActor
public protocol PredictionAsyncStore: AnyObject {
    var predictionAsync: Bool? { get set }
    /// `true` lets the small model order the row computed in the background (nothing else does; absent means off). Read when an engine is built.
    var predictionModel: Bool? { get set }
    /// `true` switches the timing log on (nothing else does; absent means off).
    var predictionTimingLog: Bool? { get set }
    /// The file the log is appended to while it is on; `nil` keeps it in memory only (the tests read it there).
    var predictionTimingLogFile: String? { get set }
}

/// The in-memory store. The default is `predictionAsync` off (a test rig that does not name it keeps the synchronous behaviour of every other test); the shell
/// reads `nil` as on, the app's `defaults` store is the one that can hold `nil`.
@MainActor
public final class MemoryPredictionAsyncStore: PredictionAsyncStore {
    public var predictionAsync: Bool?
    public var predictionModel: Bool?
    public var predictionTimingLog: Bool?
    public var predictionTimingLogFile: String?
    public init(_ predictionAsync: Bool? = false, model: Bool? = nil, timingLog: Bool? = nil, file: String? = nil) {
        self.predictionAsync = predictionAsync
        predictionModel = model
        predictionTimingLog = timingLog
        predictionTimingLogFile = file
    }
}

/// docs/spec/macos-shell.md §14.4: the timing log of the prediction row, for the measurement of key to row (contract pred-latency-2 §2). Compiled in only with
/// `DEBUG` (the tests) or `SHANJIE_TIMING` (the measuring build, which scripts/build-app.sh refuses to combine with a release build); there it is off unless the
/// diagnostic preference switches it on. Every field is a number or one of a closed set of words (`mode`, `drawn`, `hidden`, `timeout`, `flicker`): no typed
/// text, no candidate, no bundle ID.
///
/// When a key was typed says something about a password, so nothing is written while secure input is on (`put`), and what is written afterwards does not tell how
/// many keys there were: a key's number counts the keys in the log, not the keys typed.
///
/// Lines (tab separated, the clock is monotonic microseconds):
///   `mode <background|sync|off>`            at the start of every engine
///   `key <n> <t>`                          a key reached the core
///   `marked <n> <t>`                       the composition was drawn for the key (or for the job's output)
///   `row <n> <t> <drawn|hidden>`           the prediction row of the key was drawn, or hidden
///   `delivered <n> <0|1>`                  written when the next key arrives: whether the key's own row was drawn before it
///   `timeout <n> <t>`                      the 100 ms wait ended and the row was hidden (a later apply that draws the row again is not a flicker)
///   `flicker <n> <t>`                      the row was hidden by an output that took no new job while the old job was still coming, and that job then drew it
///   `catchups <n> <c>`                     the core's count of owed rows it computed itself, after the key was handled, without those of the keys not logged
@MainActor
public final class PredTimingLog {
    #if DEBUG || SHANJIE_TIMING
    public static let compiledIn = true
    #else
    public static let compiledIn = false
    #endif
    /// The newest lines kept in memory: the older half goes when there are this many.
    static let maxLines = 20_000
    /// Nothing more is written to a file of this size.
    static let maxFileBytes = 16 << 20

    public private(set) var lines: [String] = []
    /// Read by the tests and by the VM acceptance (§14.5): the two events the contract's section 3 item 6 counts.
    public private(set) var timeoutHides = 0
    public private(set) var flickers = 0
    /// Counts every key the shell sent to the core (0: none yet). The shell's handle for a key; the log has its own numbers.
    public private(set) var seq = 0
    public private(set) var enabled = false
    var clock: () -> UInt64 = { clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1000 }
    private let isSecureInput: () -> Bool
    #if DEBUG || SHANJIE_TIMING
    private var file: String?
    /// The number in the log of each recent key that was logged, by `seq`. A key without one was typed with secure input on or the log off.
    private var numbers: [Int: Int] = [:]
    private var logged = 0
    private var drawn: Set<Int> = []
    private var lastCatchUps: UInt64 = 0
    private var hiddenCatchUps: UInt64 = 0
    private var handle: FileHandle?
    private var fileBytes = 0
    /// The file could not be opened safely, or is full: memory only until the preferences are read again.
    private var fileClosed = false
    #endif

    /// `isSecureInput`: asked before every line.
    public init(isSecureInput: @escaping () -> Bool) { self.isSecureInput = isSecureInput }

    /// Re-reads the two preferences (every engine start).
    func configure(enabled: Bool, file: String?) {
        #if DEBUG || SHANJIE_TIMING
        self.enabled = enabled
        if !enabled || self.file != file {
            try? handle?.close()
            handle = nil
        }
        self.file = file
        fileClosed = false
        (lastCatchUps, hiddenCatchUps) = (0, 0)  // a new engine counts from 0
        #endif
    }

    /// `Shell.trimMemory`: the lines in memory go; the file has them if there is one.
    func trim() { lines = [] }

    /// The only place a line is written. `false`: it was not, because the log is off or secure input is on.
    @discardableResult
    private func put(_ line: @autoclosure () -> String) -> Bool {
        #if DEBUG || SHANJIE_TIMING
        guard enabled, !isSecureInput() else { return false }
        let line = line()
        if lines.count >= Self.maxLines { lines.removeFirst(Self.maxLines / 2) }
        lines.append(line)
        guard let file, !fileClosed else { return true }
        if handle == nil {
            guard let (fd, size) = Self.open(file) else {
                Log.shell.error("\(String(describing: Self.fileRefused), privacy: .public)")
                fileClosed = true
                return true
            }
            handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
            fileBytes = size
        }
        let data = Data((line + "\n").utf8)
        guard fileBytes + data.count <= Self.maxFileBytes, (try? handle?.write(contentsOf: data)) != nil else {
            fileClosed = true
            return true
        }
        fileBytes += data.count
        return true
        #else
        return false
        #endif
    }

    #if DEBUG || SHANJIE_TIMING
    /// scripts/build-app.sh looks for this text in the executable, to know whether the log is in it.
    static let fileRefused: StaticString = "the prediction timing log file was refused"

    /// The log file, opened to append, and its size: a plain file of this user under this one name, with mode 0600 (an access list that its folder hands down
    /// can still give more). A symbolic link as the last
    /// component, a pipe or a device, another user's file and a hard link are refused.
    private static func open(_ path: String) -> (fd: Int32, size: Int)? {
        let fd = Darwin.open(path, O_WRONLY | O_APPEND | O_CREAT | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0o600)
        guard fd >= 0 else { return nil }
        var st = stat()
        guard fstat(fd, &st) == 0, st.st_mode & S_IFMT == S_IFREG, st.st_uid == geteuid(), st.st_nlink == 1,
              st.st_mode & 0o7777 == 0o600 || fchmod(fd, 0o600) == 0 else {
            Darwin.close(fd)
            return nil
        }
        return (fd, Int(st.st_size))
    }

    /// The line of the key `seq` with its number in the log; nothing for a key that is not in it.
    @discardableResult
    private func put(_ event: String, _ seq: Int, _ rest: String) -> Bool {
        guard let n = numbers[seq] else { return false }
        return put("\(event)\t\(n)\t\(rest)")
    }

    /// This program's own value of a diagnostic preference. `UserDefaults` also looks in the global domain, which any program can write for all of them.
    public static func ownPreference(_ key: String, application: CFString = kCFPreferencesCurrentApplication) -> Any? {
        CFPreferencesCopyValue(key as CFString, application, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
    }
    #endif

    func mode(_ m: String) { put("mode\t\(m)") }

    /// A key reaches the core: the number of the key, and the answer for the one before.
    @discardableResult
    func key() -> Int {
        seq += 1
        #if DEBUG || SHANJIE_TIMING
        guard enabled, !isSecureInput() else { return seq }
        put("delivered", seq - 1, drawn.contains(seq - 1) ? "1" : "0")
        drawn = drawn.filter { $0 >= seq - 1 }
        numbers = numbers.filter { $0.key >= seq - 64 }
        // The number is taken only once the line is written: secure input may come on in between.
        numbers[seq] = logged + 1
        if put("key", seq, "\(clock())") { logged += 1 } else { numbers[seq] = nil }
        #endif
        return seq
    }

    func marked(_ seq: Int) {
        #if DEBUG || SHANJIE_TIMING
        guard enabled else { return }
        put("marked", seq, "\(clock())")
        #endif
    }

    func row(_ seq: Int, drawn isDrawn: Bool) {
        #if DEBUG || SHANJIE_TIMING
        guard enabled else { return }
        if isDrawn { drawn.insert(seq) }
        put("row", seq, "\(clock())\t\(isDrawn ? "drawn" : "hidden")")
        #endif
    }

    /// The counts are kept even with the log off, so a test of the shell's rule needs no preference.
    func timeoutHide(_ seq: Int) {
        timeoutHides += 1
        #if DEBUG || SHANJIE_TIMING
        guard enabled else { return }
        put("timeout", seq, "\(clock())")
        #endif
    }

    func flicker(_ seq: Int) {
        flickers += 1
        #if DEBUG || SHANJIE_TIMING
        guard enabled else { return }
        put("flicker", seq, "\(clock())")
        #endif
    }

    /// `n`: the core's count, which starts again with a new engine. Told of every key while the log is on, so the part of a key that is not logged can be left out.
    func catchUps(_ seq: Int, _ n: UInt64) {
        #if DEBUG || SHANJIE_TIMING
        guard enabled else { return }
        if n < lastCatchUps { (lastCatchUps, hiddenCatchUps) = (0, 0) }
        if numbers[seq] == nil || isSecureInput() { hiddenCatchUps += n - lastCatchUps }
        lastCatchUps = n
        put("catchups", seq, "\(n - hiddenCatchUps)")
        #endif
    }
}
