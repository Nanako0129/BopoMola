import Foundation

// SETTINGS-PROC-1 §1.2: the wire between the input method and the settings program. Two anonymous pipes, one JSON object per
// line (UTF-8, `\n`), a cap on each direction's line. The settings program sends commands; the input method is the only process
// that writes preferences, so every command is decoded here into a closed Swift type and checked before the input method acts
// on it: an unknown message kind, an unknown or missing key, a wrong type or a value out of range is a failure, and the
// connection is closed (no "half trusted" path). The handshake is not authentication: holding the two file descriptors is.

public enum SettingsWire {
    /// Bumped on any change of a message's shape; both programs compile it in, and `hello` carries it.
    public static let protocolVersion = 2
    /// The longest line the settings program may send (a command is a few dozen bytes).
    public static let maxLineToInputMethod = 4 * 1024
    /// The longest line the input method may send: the diagnostics preview is at most 1000 log lines.
    public static let maxLineToSettings = 128 * 1024
    /// The most words of the user's list in one event, the most the core gives at once: at most about 44 KB as JSON.
    public static let userWordsPage = 256
}

/// The sidebar pages of the settings window (docs/spec/macos-shell.md §9.2), in sidebar order; `show(page)` names one.
public enum SettingsPage: String, Codable, CaseIterable, Hashable, Sendable {
    /// 關於 last (docs/spec/install-and-update.md §3.4–§3.6).
    case general, candidates, appearance, memory, diagnostics, about
}

/// The on/off settings (one `Shell` setter each).
public enum BoolSetting: String, CaseIterable, Sendable {
    case prediction, simplifiedOutput, browserFirstSyllable, abbreviation, english, englishRawPreedit, englishLowerFirst, tone3
    /// 速度優先 (docs/spec/c-abi.md §5.6): the load mode of the engines built from now on.
    case speedFirst
    case englishOverwrite, englishKeyOrder, englishReversalGuard, demote, rerank
    case acgPack, quotePack, itPack, beautyPack, memePack, medicalPack, legalPack, astroPack, acgmemePack
    case shiftEnterCommitOnly, shiftToggle, halfPunct, ctrlPunct, spacing, candidateVertical, candidateForward, userWordMarking
}

/// One setting change, already in range.
public enum SettingChange: Equatable, Sendable {
    case bool(BoolSetting, Bool)
    case layout(InputMode)
    case rerankLevel(RerankLevel)
    case shiftSide(ShiftSide)
    case punctLayout(PunctLayout)
    case shuangpinScheme(ShuangpinScheme)
    case backtickKey(BacktickKey)
    case spaceBehavior(SpaceBehavior)
    case selectionKeys(SelectionKeys)
    case profileMode(ProfileMode)
    /// One 模糊輸入 checkbox: bit 0-3 the pairs, 4 the adjacent-key slips, 5 the one-symbol typos.
    case fuzzy(bit: Int, on: Bool)
    /// One 自訂半形符號 checkbox: a bit of the 27-bit mask.
    case halfPunctBit(bit: Int, on: Bool)
    /// 候選窗玻璃深淺, finite and in 0...1.
    case glassTint(Double)

    public static let fuzzyBits = 0..<6
    public static let halfPunctBits = 0..<27
}

/// Which list of the user's words a page belongs to (docs/spec/user-words.md): 64 random bits, more than a JSON number carries, so it goes
/// over the wire as 16 lower-case hexadecimal digits.
public struct UserWordsVersion: Equatable, Sendable, Codable {
    public let value: UInt64

    public init(_ value: UInt64) { self.value = value }

    /// Only what `text` gives: not shorter, no sign, no capitals.
    public init?(text: String) {
        guard let v = UInt64(text, radix: 16) else { return nil }
        value = v
        guard self.text == text else { return nil }
    }

    public var text: String { String(format: "%016llx", value) }

    public init(from decoder: Decoder) throws {
        guard let v = Self(text: try decoder.singleValueContainer().decode(String.self)) else { throw SettingsWireError.badField }
        self = v
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        try c.encode(text)
    }
}

/// The file of the user's words, as `ShanjieUserWords.state` in shanjie.h.
public enum UserWordsState: Int, Codable, CaseIterable, Sendable {
    case closed = 0, usable = 1, unavailable = 2
}

/// Why it is not available, as `ShanjieUserWords.reason`.
public enum UserWordsReason: Int, Codable, CaseIterable, Sendable {
    case none = 0, notAFile = 1, otherAccount = 2, newer = 3, brokenTwice = 4, io = 5, brokeInUse = 6
}

/// What holds for the whole list of the user's words; none of the words.
public struct UserWordsInfo: Codable, Equatable, Sendable {
    public var version = UserWordsVersion(0)
    public var state = UserWordsState.closed
    public var reason = UserWordsReason.none
    /// Words in the list.
    public var total: UInt32 = 0
    /// Lines of the file that are not used.
    public var unreadable: UInt32 = 0
    /// An earlier broken file is still kept.
    public var hasCorrupt = false
    public init() {}
}

/// One word of the list. R2: text of the user, never logged. Compared by bytes: `==` on `String` takes two spellings of one character for
/// the same, and they are two words here.
public struct UserWord: Codable, Equatable, Sendable {
    public var reading: String
    public var word: String
    /// Its removal failed part way.
    public var unfinished: Bool

    public init(reading: String, word: String, unfinished: Bool = false) {
        self.reading = reading
        self.word = word
        self.unfinished = unfinished
    }

    public static func == (a: Self, b: Self) -> Bool { a.unfinished == b.unfinished && a.isSame(as: b) }

    /// The same word with the same reading, whatever became of its removal.
    public func isSame(as other: Self) -> Bool {
        word.utf8.elementsEqual(other.word.utf8) && reading.utf8.elementsEqual(other.reading.utf8)
    }
}

/// Words of the list, in its order, and what holds for all of it.
public struct UserWordsPage: Codable, Equatable, Sendable {
    public var info = UserWordsInfo()
    public var words: [UserWord] = []
    public init() {}
}

/// What became of a change of the user's words (the C ABI's codes; docs/spec/c-abi.md §4.1).
public enum UserWordsCode: Int, Codable, CaseIterable, Sendable {
    case done = 0, failed = 3, unavailable = 7, changed = 8

    /// Every other code of the core is a failure.
    public init(core code: Int32) { self = Self(rawValue: Int(code)) ?? .failed }
}

/// What cannot be read and is deleted for good: the bits of `shanjie_engine_user_words_discard`, one at a time.
public enum UserWordsUnreadable: Int, CaseIterable, Sendable {
    case lines = 1, oldFile = 2
}

/// What the settings program asks the input method to do. None carries a URL, a path or free text; `removeAppProfile` carries a
/// bundle ID the input method only accepts when it is one of its own app profiles.
public enum SettingsCommand: Equatable, Sendable {
    case hello(protocolVersion: Int, build: String)
    case set(SettingChange)
    case clearLearning
    case setBackupExcluded(Bool)
    case removeAppProfile(String)
    case setDiagLog(Bool)
    case diagPreview
    case copyDiag(id: Int)
    case closeDiagPreview
    case checkNow
    case setAutoCheck(Bool)
    case setNotify(Bool)
    case install
    case openNotificationSettings
    case importShuangpin
    case cancelShuangpinImport
    case resetShuangpinScheme
    case resetHalfPunctMask
    case refreshExternal
    // The words the user added (docs/spec/macos-shell.md §9.4). `id` is the settings program's, from 1 up; the answer repeats it.
    case listUserWords(id: Int, offset: UInt32)
    /// The word at `index` of the whole list of that version.
    case removeUserWord(id: Int, version: UserWordsVersion, index: UInt32)
    /// No list has version 0: with it the file is only read again.
    case discardUnreadable(id: Int, version: UserWordsVersion, what: UserWordsUnreadable)
    case clearUserWords(id: Int)

    /// Numbers up to here survive any JSON reader.
    public static let userWordsIDs = 1...(1 << 53)
    /// A bundle ID is at most this long on the wire (the system's are far shorter).
    public static let maxBundleLength = 255
}

public enum SettingsWireError: Error, Equatable {
    case tooLong, notJSON, unknownKind, badField
}

extension SettingsCommand {
    /// The line the settings program sends, without the `\n`.
    public func encoded() -> Data {
        var o: [String: Any]
        switch self {
        case .hello(let v, let b): o = ["t": "hello", "proto": v, "build": b]
        case .set(let c):
            o = ["t": "set"]
            switch c {
            case .bool(let k, let v): o["k"] = k.rawValue; o["v"] = v
            case .layout(let m): o["k"] = "layout"; o["v"] = m.rawValue
            case .rerankLevel(let l): o["k"] = "rerankLevel"; o["v"] = l.rawValue
            case .shiftSide(let s): o["k"] = "shiftSide"; o["v"] = s.rawValue
            case .punctLayout(let p): o["k"] = "punctLayout"; o["v"] = p.rawValue
            case .shuangpinScheme(let s): o["k"] = "shuangpinScheme"; o["v"] = s.rawValue
            case .backtickKey(let b): o["k"] = "backtickKey"; o["v"] = b.rawValue
            case .spaceBehavior(let b): o["k"] = "spaceBehavior"; o["v"] = b.rawValue
            case .selectionKeys(let k): o["k"] = "selectionKeys"; o["v"] = k.rawValue
            case .profileMode(let m): o["k"] = "profileMode"; o["v"] = m.rawValue
            case .fuzzy(let bit, let on): o["k"] = "fuzzy"; o["bit"] = bit; o["v"] = on
            case .halfPunctBit(let bit, let on): o["k"] = "halfPunctBit"; o["bit"] = bit; o["v"] = on
            case .glassTint(let v): o["k"] = "glassTint"; o["v"] = v
            }
        case .clearLearning: o = ["t": "clearLearning"]
        case .setBackupExcluded(let v): o = ["t": "setBackupExcluded", "v": v]
        case .removeAppProfile(let b): o = ["t": "removeAppProfile", "bundle": b]
        case .setDiagLog(let v): o = ["t": "setDiagLog", "v": v]
        case .diagPreview: o = ["t": "diagPreview"]
        case .copyDiag(let id): o = ["t": "copyDiag", "id": id]
        case .closeDiagPreview: o = ["t": "closeDiagPreview"]
        case .checkNow: o = ["t": "checkNow"]
        case .setAutoCheck(let v): o = ["t": "setAutoCheck", "v": v]
        case .setNotify(let v): o = ["t": "setNotify", "v": v]
        case .install: o = ["t": "install"]
        case .openNotificationSettings: o = ["t": "openNotificationSettings"]
        case .importShuangpin: o = ["t": "importShuangpin"]
        case .cancelShuangpinImport: o = ["t": "cancelShuangpinImport"]
        case .resetShuangpinScheme: o = ["t": "resetShuangpinScheme"]
        case .resetHalfPunctMask: o = ["t": "resetHalfPunctMask"]
        case .refreshExternal: o = ["t": "refreshExternal"]
        case .listUserWords(let id, let offset): o = ["t": "listUserWords", "id": id, "offset": offset]
        case .removeUserWord(let id, let v, let i): o = ["t": "removeUserWord", "id": id, "version": v.text, "index": i]
        case .discardUnreadable(let id, let v, let w): o = ["t": "discardUnreadable", "id": id, "version": v.text, "what": w.rawValue]
        case .clearUserWords(let id): o = ["t": "clearUserWords", "id": id]
        }
        // Only strings, Bools, Ints and finite Doubles go in, so this never throws (a NaN tint is never encoded: the model clamps).
        return (try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys])) ?? Data()
    }

    /// Strict decoding of one line from the settings program (§1.2 P1-3): exactly the keys each kind has, each of its type and
    /// in range. Anything else throws, and the input method closes the connection.
    public static func decode(_ line: Data) throws -> SettingsCommand {
        guard line.count <= SettingsWire.maxLineToInputMethod else { throw SettingsWireError.tooLong }
        guard let any = try? JSONSerialization.jsonObject(with: line), let o = any as? [String: Any],
              let t = o["t"] as? String else { throw SettingsWireError.notJSON }
        func keys(_ k: Set<String>) throws { guard Set(o.keys) == k.union(["t"]) else { throw SettingsWireError.badField } }
        func bool(_ k: String) throws -> Bool {
            // JSONSerialization gives NSNumber for both; only a real boolean passes.
            guard let n = o[k] as? NSNumber, CFGetTypeID(n) == CFBooleanGetTypeID() else { throw SettingsWireError.badField }
            return n.boolValue
        }
        func int(_ k: String) throws -> Int {
            guard let n = o[k] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(), CFNumberIsFloatType(n) == false else { throw SettingsWireError.badField }
            return n.intValue
        }
        func string(_ k: String) throws -> String {
            guard let s = o[k] as? String else { throw SettingsWireError.badField }
            return s
        }
        func raw<E: RawRepresentable>(_ k: String, _: E.Type) throws -> E where E.RawValue == String {
            guard let e = E(rawValue: try string(k)) else { throw SettingsWireError.badField }
            return e
        }
        func requestID() throws -> Int {
            let id = try int("id")
            guard userWordsIDs.contains(id) else { throw SettingsWireError.badField }
            return id
        }
        func position(_ k: String) throws -> UInt32 {
            guard let p = UInt32(exactly: try int(k)) else { throw SettingsWireError.badField }
            return p
        }
        func version() throws -> UserWordsVersion {
            guard let v = UserWordsVersion(text: try string("version")) else { throw SettingsWireError.badField }
            return v
        }
        switch t {
        case "hello":
            try keys(["proto", "build"])
            let build = try string("build")
            guard build.utf8.count <= 128 else { throw SettingsWireError.badField }
            return .hello(protocolVersion: try int("proto"), build: build)
        case "set":
            let k = try string("k")
            if let b = BoolSetting(rawValue: k) { try keys(["k", "v"]); return .set(.bool(b, try bool("v"))) }
            switch k {
            case "layout": try keys(["k", "v"]); return .set(.layout(try raw("v", InputMode.self)))
            case "rerankLevel": try keys(["k", "v"]); return .set(.rerankLevel(try raw("v", RerankLevel.self)))
            case "shiftSide": try keys(["k", "v"]); return .set(.shiftSide(try raw("v", ShiftSide.self)))
            case "punctLayout": try keys(["k", "v"]); return .set(.punctLayout(try raw("v", PunctLayout.self)))
            case "shuangpinScheme": try keys(["k", "v"]); return .set(.shuangpinScheme(try raw("v", ShuangpinScheme.self)))
            case "backtickKey": try keys(["k", "v"]); return .set(.backtickKey(try raw("v", BacktickKey.self)))
            case "spaceBehavior": try keys(["k", "v"]); return .set(.spaceBehavior(try raw("v", SpaceBehavior.self)))
            case "selectionKeys": try keys(["k", "v"]); return .set(.selectionKeys(try raw("v", SelectionKeys.self)))
            case "profileMode": try keys(["k", "v"]); return .set(.profileMode(try raw("v", ProfileMode.self)))
            case "fuzzy", "halfPunctBit":
                try keys(["k", "v", "bit"])
                let bit = try int("bit")
                let range = k == "fuzzy" ? SettingChange.fuzzyBits : SettingChange.halfPunctBits
                guard range.contains(bit) else { throw SettingsWireError.badField }
                let on = try bool("v")
                return .set(k == "fuzzy" ? .fuzzy(bit: bit, on: on) : .halfPunctBit(bit: bit, on: on))
            case "glassTint":
                try keys(["k", "v"])
                guard let n = o["v"] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else { throw SettingsWireError.badField }
                let v = n.doubleValue
                guard v.isFinite else { throw SettingsWireError.badField }
                return .set(.glassTint(min(max(v, 0), 1)))
            default: throw SettingsWireError.badField
            }
        case "setBackupExcluded": try keys(["v"]); return .setBackupExcluded(try bool("v"))
        case "setDiagLog": try keys(["v"]); return .setDiagLog(try bool("v"))
        case "setAutoCheck": try keys(["v"]); return .setAutoCheck(try bool("v"))
        case "setNotify": try keys(["v"]); return .setNotify(try bool("v"))
        case "removeAppProfile":
            try keys(["bundle"])
            let b = try string("bundle")
            guard !b.isEmpty, b.utf8.count <= SettingsCommand.maxBundleLength else { throw SettingsWireError.badField }
            return .removeAppProfile(b)
        case "copyDiag": try keys(["id"]); return .copyDiag(id: try int("id"))
        case "listUserWords": try keys(["id", "offset"]); return .listUserWords(id: try requestID(), offset: try position("offset"))
        case "removeUserWord":
            try keys(["id", "version", "index"])
            return .removeUserWord(id: try requestID(), version: try version(), index: try position("index"))
        case "discardUnreadable":
            try keys(["id", "version", "what"])
            guard let what = UserWordsUnreadable(rawValue: try int("what")) else { throw SettingsWireError.badField }
            return .discardUnreadable(id: try requestID(), version: try version(), what: what)
        case "clearUserWords": try keys(["id"]); return .clearUserWords(id: try requestID())
        default:
            let bare: [String: SettingsCommand] = [
                "clearLearning": .clearLearning, "diagPreview": .diagPreview, "closeDiagPreview": .closeDiagPreview,
                "checkNow": .checkNow, "install": .install, "openNotificationSettings": .openNotificationSettings,
                "importShuangpin": .importShuangpin, "cancelShuangpinImport": .cancelShuangpinImport,
                "resetShuangpinScheme": .resetShuangpinScheme, "resetHalfPunctMask": .resetHalfPunctMask,
                "refreshExternal": .refreshExternal,
            ]
            guard let c = bare[t] else { throw SettingsWireError.unknownKind }
            try keys([])
            return c
        }
    }
}

/// Where this copy of the input method is installed (the 關於 page's note): sent as a case, never as a path (the bundle URL holds
/// the user's home folder).
public enum InstallLocation: String, Codable, Sendable {
    case system, user
}

/// Every value `SettingsModel` shows that the input method's `Shell` holds (docs/spec/macos-shell.md §9.3), plus what the settings
/// program used to read from the input method's own bundle (§1.2): the model list, the install location and the display name.
public struct SettingsSnapshot: Codable, Equatable, Sendable {
    public var layout = InputMode.standard
    public var bools: [String: Bool] = [:]
    public var browserFirstSyllableEnabled = true
    public var englishEnabled = true
    public var englishRawPreeditEnabled = false
    public var englishLowerFirstEnabled = false
    public var fuzzyFlags: UInt32 = 0
    public var fuzzySoundEnabled = true
    public var candidateForwardEnabled = true
    public var fuzzyAdjacentEnabled = true
    public var fuzzyOneSymEnabled = true
    public var abbreviationEnabled = true
    public var englishOverwriteEnabled = false
    public var englishKeyOrderEnabled = false
    public var englishReversalGuardEnabled = false
    public var rerankEnabled = true
    public var rerankLevel = RerankLevel.standard
    public var rerankLevelEnabled = false
    public var shiftSide = ShiftSide.both
    public var punctLayout = PunctLayout.apple
    public var halfPunctMask: UInt32 = 0
    public var shuangpinScheme = ShuangpinScheme.microsoft
    public var hasCustomShuangpin = false
    public var shuangpinCustomName: String?
    public var shuangpinImportBusy = false
    public var shuangpinError: ShuangpinImportFailure?
    public var backtickKey = BacktickKey.dot
    public var spaceBehavior = SpaceBehavior.original
    public var spaceBehaviorEnabled = true
    public var selectionKeys = SelectionKeys.digits
    public var selectionKeysEnabled = true
    public var userWordMarkingEnabled = true
    public var glassTint = 0.0
    public var profileMode = ProfileMode.auto
    public var appProfiles: [AppProfileRow] = []
    public var showsAbbreviation = true
    public var acgDataDate: String?
    public var models: [ModelRow] = []
    public var location = InstallLocation.user
    public var displayName = "善解"
    public var versionText = ""

    public init() {}

    public func bool(_ k: BoolSetting) -> Bool { bools[k.rawValue] ?? false }
    public mutating func setBool(_ k: BoolSetting, _ v: Bool) { bools[k.rawValue] = v }
}

/// What `refreshExternal` reads (§1.2 `status`): no notification announces these.
public struct SettingsStatus: Codable, Equatable, Sendable {
    public var backupExcluded = false
    public var pausedSecure = false
    public var unavailable = false
    public var diagLog = true
    public var diagLogEmpty = true
    /// None of the words, only how many.
    public var userWords = UserWordsInfo()
    public init() {}
}

/// The 關於 page's update state (§1.2 `updates`; docs/spec/install-and-update.md §3.4–§3.8).
public struct UpdatesState: Codable, Equatable, Sendable {
    public var checking = false
    public var lastCheck: Date?
    public var result: UpdateResult?
    public var available: String?
    public var autoCheck = true
    public var notifyEnabled = true
    public var showsPermissionLine = false
    public init() {}
}

/// What the input method sends the settings program.
public enum SettingsEvent: Equatable, Sendable {
    case hello(protocolVersion: Int, build: String)
    case snapshot(SettingsSnapshot)
    case status(SettingsStatus)
    /// `nil`: this build has no updater (tests, development runs).
    case updates(UpdatesState?)
    case show(SettingsPage?)
    /// Like `show`, with the list of the user's words open.
    case showUserWords
    case close
    case diagPreview(id: Int, text: String)
    /// The answer to `listUserWords`: the words from `offset` on.
    case userWords(id: Int, offset: UInt32, page: UserWordsPage)
    /// The answer to the other three commands about the user's words.
    case userWordsDone(id: Int, code: UserWordsCode)
}

extension SettingsEvent {
    private struct Wire: Codable {
        var t: String
        var proto: Int?
        var build: String?
        var snapshot: SettingsSnapshot?
        var status: SettingsStatus?
        var updates: UpdatesState?
        var page: SettingsPage?
        var id: Int?
        var text: String?
        var offset: UInt32?
        var userWords: UserWordsPage?
        var code: UserWordsCode?
    }

    /// The line the input method sends, without the `\n`; `nil` when JSON cannot carry a value of it (a number that is not finite).
    public func encoded() -> Data? {
        var w = Wire(t: "")
        switch self {
        case .hello(let v, let b): w.t = "hello"; w.proto = v; w.build = b
        case .snapshot(let s): w.t = "snapshot"; w.snapshot = s
        case .status(let s): w.t = "status"; w.status = s
        case .updates(let u): w.t = "updates"; w.updates = u
        case .show(let p): w.t = "show"; w.page = p
        case .showUserWords: w.t = "showUserWords"
        case .close: w.t = "close"
        case .diagPreview(let id, let text): w.t = "diagPreview"; w.id = id; w.text = text
        case .userWords(let id, let offset, let page): w.t = "userWords"; w.id = id; w.offset = offset; w.userWords = page
        case .userWordsDone(let id, let code): w.t = "userWordsDone"; w.id = id; w.code = code
        }
        let e = JSONEncoder()
        e.outputFormatting = [.sortedKeys]
        e.dateEncodingStrategy = .secondsSince1970
        return try? e.encode(w)
    }

    /// The settings program's side: the input method of the same build sent it (the handshake checked the build), so a line that
    /// does not decode ends the program rather than being guessed at.
    public static func decode(_ line: Data) throws -> SettingsEvent {
        guard line.count <= SettingsWire.maxLineToSettings else { throw SettingsWireError.tooLong }
        let d = JSONDecoder()
        d.dateDecodingStrategy = .secondsSince1970
        guard let w = try? d.decode(Wire.self, from: line) else { throw SettingsWireError.notJSON }
        switch w.t {
        case "hello":
            guard let v = w.proto, let b = w.build else { throw SettingsWireError.badField }
            return .hello(protocolVersion: v, build: b)
        case "snapshot":
            guard let s = w.snapshot else { throw SettingsWireError.badField }
            return .snapshot(s)
        case "status":
            guard let s = w.status else { throw SettingsWireError.badField }
            return .status(s)
        case "updates": return .updates(w.updates)
        case "show": return .show(w.page)
        case "showUserWords": return .showUserWords
        case "close": return .close
        case "diagPreview":
            guard let id = w.id, let text = w.text else { throw SettingsWireError.badField }
            return .diagPreview(id: id, text: text)
        case "userWords":
            guard let id = w.id, let offset = w.offset, let page = w.userWords, page.words.count <= SettingsWire.userWordsPage
            else { throw SettingsWireError.badField }
            return try exactly(.userWords(id: id, offset: offset, page: page), line)
        case "userWordsDone":
            guard let id = w.id, let code = w.code else { throw SettingsWireError.badField }
            return try exactly(.userWordsDone(id: id, code: code), line)
        default: throw SettingsWireError.unknownKind
        }
    }

    /// `e` when `line` is what this build writes for it; `JSONDecoder` alone passes over keys it does not know.
    private static func exactly(_ e: SettingsEvent, _ line: Data) throws -> SettingsEvent {
        guard e.encoded() == line else { throw SettingsWireError.badField }
        return e
    }
}

/// Splits a byte stream into lines with a cap (§1.2): a line longer than `cap` is a failure, never buffered without bound.
public struct LineSplitter: Sendable {
    public let cap: Int
    private var pending = Data()

    public init(cap: Int) { self.cap = cap }

    /// The complete lines in `bytes` (with what was pending), without their `\n`. Throws `tooLong` once a line passes the cap.
    public mutating func feed(_ bytes: Data) throws -> [Data] {
        var lines: [Data] = []
        for b in bytes {
            if b == 0x0A {
                lines.append(pending)
                pending = Data()
            } else {
                guard pending.count < cap else { throw SettingsWireError.tooLong }
                pending.append(b)
            }
        }
        return lines
    }
}
