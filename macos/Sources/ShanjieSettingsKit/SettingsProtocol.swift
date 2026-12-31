import Foundation

// SETTINGS-PROC-1 §1.2: the wire between the input method and the settings program. Two anonymous pipes, one JSON object per
// line (UTF-8, `\n`), a cap on each direction's line. The settings program sends commands; the input method is the only process
// that writes preferences, so every command is decoded here into a closed Swift type and checked before the input method acts
// on it: an unknown message kind, an unknown or missing key, a wrong type or a value out of range is a failure, and the
// connection is closed (no "half trusted" path). The handshake is not authentication: holding the two file descriptors is.

public enum SettingsWire {
    /// Bumped on any change of a message's shape; both programs compile it in, and `hello` carries it.
    public static let protocolVersion = 5
    /// The longest line the settings program may send (a command is a few dozen bytes; a word to add or a query a few hundred).
    public static let maxLineToInputMethod = 4 * 1024
    /// The longest line the input method may send: the diagnostics preview is at most 1000 log lines, a query's answer 512 candidates.
    public static let maxLineToSettings = 256 * 1024
    /// The most words of the user's list in one event, the most the core gives at once: at most about 44 KB as JSON.
    public static let userWordsPage = 256
    /// The most readings and, over all of them, candidates in one answer to `inspectReading`.
    public static let maxInspectGroups = 16
    public static let maxInspectTotalCandidates = 512
    /// The most rows named in one `userWordsImportResult`, the most the core names (`SHANJIE_IMPORT_MAX_ERRORS`).
    public static let maxImportErrors = 64
}

/// The closed set of automatic update check intervals in seconds (hourly to monthly; default daily).
/// Single source of truth shared across `ShanjieSettingsKit`, `ShanjieKit`, `Shanjie`, and `ShanjieSettings`.
public enum UpdateCheckInterval: Int, Codable, CaseIterable, Sendable, Equatable {
    case hourly = 3_600
    case sixHours = 21_600
    case daily = 86_400
    case threeDays = 259_200
    case weekly = 604_800
    case monthly = 2_592_000

    public static let `default`: Self = .daily

    /// Normalizes an optional stored preference; absent or non-preset values fall back to `.daily` (`86_400`).
    public init(stored: Int?) {
        self = stored.flatMap(Self.init(rawValue:)) ?? .default
    }

    /// Interval duration in seconds for `Date` comparisons.
    public var seconds: TimeInterval { TimeInterval(rawValue) }
}

/// The sidebar pages of the settings window (docs/spec/macos-shell.md §9.2), in sidebar order; `show(page)` names one.
public enum SettingsPage: String, Codable, CaseIterable, Hashable, Sendable {
    /// 關於 last (docs/spec/install-and-update.md §3.4–§3.6).
    case general, candidates, appearance, memory, diagnostics, about
}

/// The on/off settings (one `Shell` setter each).
public enum BoolSetting: String, CaseIterable, Sendable {
    case prediction, simplifiedOutput, browserFirstSyllable, abbreviation, english, englishRawPreedit, englishLowerFirst, tone3
    /// 自動套用英文正式寫法 (docs/spec/english-mixed.md §4.9).
    case englishOfficialCase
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

/// 保留小寫清單 (docs/spec/english-mixed.md §4.9): the English words that stay as typed although 自動套用英文正式寫法 is on. The rules both programs
/// check by, the same as the core's (`core/src/english_case.rs`). R2: the user's own words, never logged.
public enum EnglishKeepLower {
    public static let maxWords = 500
    public static let maxWordLength = 32
    /// What the core takes at once, the line ends between the words included: 500 words of 32 letters are more than that.
    public static let maxBytes = 16_384

    /// 1 to 32 ASCII letters.
    public static func isWord(_ s: String) -> Bool {
        (1...maxWordLength).contains(s.utf8.count) && s.utf8.allSatisfy { (0x41...0x5A).contains($0) || (0x61...0x7A).contains($0) }
    }

    /// Whether the core takes a list of `count` words with `letters` letters in all.
    static func fits(count: Int, letters: Int) -> Bool { count <= maxWords && letters + max(count - 1, 0) <= maxBytes }

    /// `words` (a list as `parse` gives it) with `word`, in order; `nil` when it is not a word, is there already or there is no room.
    public static func adding(_ word: String, to words: [String]) -> [String]? {
        guard isWord(word) else { return nil }
        let new = word.lowercased()
        guard !words.contains(new), fits(count: words.count + 1, letters: words.reduce(new.utf8.count) { $0 + $1.utf8.count }) else { return nil }
        return (words + [new]).sorted()
    }

    /// The stored value, read back raw: anything but an array is empty, and of an array only the first `maxWords` elements are looked at. An
    /// element is kept when it is a word (its length is checked before any of it is copied), in lower case, once, while the core still takes
    /// the list; any other is skipped without affecting the rest. In order.
    public static func parse(_ raw: Any?) -> [String] {
        guard let array = raw as? NSArray else { return [] }
        var words = Set<String>(), letters = 0
        for i in 0..<min(array.count, maxWords) {
            guard let s = array[i] as? NSString, (1...maxWordLength).contains(s.length) else { continue }
            let word = s as String
            guard isWord(word) else { continue }
            let lower = word.lowercased()
            guard !words.contains(lower), fits(count: words.count + 1, letters: letters + lower.utf8.count) else { continue }
            words.insert(lower)
            letters += lower.utf8.count
        }
        return words.sorted()
    }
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

/// Which file of words was read and how, as an opaque name: 64 random bits, spelled as a list's version is.
public typealias UserWordsImportToken = UserWordsVersion

/// How the columns of a file are separated, as `SHANJIE_IMPORT_FORMAT_*` in shanjie.h.
public enum UserWordsImportFormat: Int, Codable, CaseIterable, Sendable {
    case auto = 0, tsv = 1, csv = 2
}

/// Which column of a file is which, as `SHANJIE_IMPORT_COLS_*`.
public enum UserWordsImportColumns: Int, Codable, CaseIterable, Sendable {
    case auto = 0, readingFirst = 1, wordFirst = 2
}

/// Why a row was not taken, as `SHANJIE_IMPORT_ERR_*`.
public enum UserWordsImportReason: Int, Codable, CaseIterable, Sendable {
    case tooLong = 1, quotes = 2, columns = 3, word = 4, reading = 5
}

/// A row that was not taken: its number and why, none of its text.
public struct UserWordsImportError: Codable, Equatable, Sendable {
    /// From 1 up.
    public var line: UInt32
    public var reason: UserWordsImportReason

    public init(line: UInt32, reason: UserWordsImportReason) {
        self.line = line
        self.reason = reason
    }
}

/// What came of adding words: up to 7 the C ABI's codes of `shanjie_engine_user_words_import`, from 101 what the input method says itself.
public enum UserWordsImportCode: Int, Codable, CaseIterable, Sendable {
    case done = 0, invalid = 2, failed = 3, internalError = 4, notNow = 5, full = 6, unavailable = 7
    /// The file panel was closed without a file.
    case cancelled = 101
    /// A file panel is up, or a file is being read.
    case busy = 102
    case tooLarge = 103
    /// Not a plain file that can be read, or an empty one.
    case unreadableFile = 104
    /// The token names no file that is still held.
    case stale = 105

    /// A code the core does not give for this call is an internal error.
    public init(core code: Int32) { self = Self(rawValue: Int(code)).flatMap { $0.rawValue <= 7 ? $0 : nil } ?? .internalError }
}

/// The answer to the commands that add words. Numbers only: none of the text of the file or the word (R2).
public struct UserWordsImportResult: Codable, Equatable, Sendable {
    public var code: UserWordsImportCode
    /// What to commit: only with a preview.
    public var token: UserWordsImportToken?
    public var validNew: UInt32 = 0
    public var duplicate: UInt32 = 0
    /// All the rows not taken; `errors` names the first of them.
    public var invalid: UInt32 = 0
    public var overCap: UInt32 = 0
    /// The words are in the file now.
    public var applied = false
    public var errors: [UserWordsImportError] = []

    public init(_ code: UserWordsImportCode) { self.code = code }

    /// The numbers fit together, and only `done` has any.
    var isValid: Bool {
        guard code == .done else { return self == Self(code) }
        return errors.count <= SettingsWire.maxImportErrors && errors.count <= Int(invalid) && errors.allSatisfy { $0.line > 0 }
            && overCap <= validNew && !(applied && token != nil)
    }
}

/// Where a candidate comes from, as `SHANJIE_SRC_*`.
public enum InspectSource: Int, Codable, CaseIterable, Sendable {
    case base = 0, overlay = 1, pack = 2, userWord = 3, newWord = 4
}

/// Which learned choice counted, as `SHANJIE_CTX_*`; never the text before the word.
public enum InspectContext: Int, Codable, CaseIterable, Sendable {
    case none = 0, exact = 1, lastChar = 2, global = 3, newWord = 4
}

/// What moved a candidate, as `SHANJIE_RULE_*`.
public struct InspectRules: OptionSet, Codable, Equatable, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }

    public static let boost = Self(rawValue: 1 << 0), demote = Self(rawValue: 1 << 1), variantOrder = Self(rawValue: 1 << 2)
    public static let userWord = Self(rawValue: 1 << 3), contextLearn = Self(rawValue: 1 << 4), globalLearn = Self(rawValue: 1 << 5)
    public static let decayed = Self(rawValue: 1 << 6)
    /// In the order shown to the user (aligned with Windows and Linux).
    public static let each: [Self] = [userWord, contextLearn, globalLearn, decayed, boost, demote, variantOrder]
    static let known = Self(each)
}

/// One candidate of a reading, as `ShanjieInspectCandidate`. R2: text of the user, never logged.
public struct InspectCandidate: Codable, Equatable, Sendable {
    public var word: String
    /// From 1 up, in its reading.
    public var rank: UInt32
    public var source: InspectSource
    public var rules: InspectRules
    public var context: InspectContext
    public var base: Double
    public var effective: Double
    /// As it counts today; 0 when nothing was learned.
    public var learned: Double
    /// Days since 1970-01-01; 0 when nothing was learned.
    public var day: Int64

    public init(word: String, rank: UInt32, source: InspectSource, rules: InspectRules = [], context: InspectContext = .none,
                base: Double, effective: Double, learned: Double = 0, day: Int64 = 0) {
        self.word = word
        self.rank = rank
        self.source = source
        self.rules = rules
        self.context = context
        self.base = base
        self.effective = effective
        self.learned = learned
        self.day = day
    }
}

/// One reading and its candidates, the first one first.
public struct InspectGroup: Codable, Equatable, Sendable {
    public var reading: String
    public var candidates: [InspectCandidate]

    public init(reading: String, candidates: [InspectCandidate]) {
        self.reading = reading
        self.candidates = candidates
    }
}

/// The C ABI's codes of `shanjie_engine_inspect_reading`.
public enum InspectCode: Int, Codable, CaseIterable, Sendable {
    case done = 0, invalid = 2, notLoaded = 3, internalError = 4

    public init(core code: Int32) { self = Self(rawValue: Int(code)) ?? .internalError }
}

/// The answer to `inspectReading`.
public struct InspectResult: Codable, Equatable, Sendable {
    public var code: InspectCode
    /// There may be more than is here.
    public var truncated = false
    public var groups: [InspectGroup] = []

    public init(_ code: InspectCode) { self.code = code }

    /// The longest text of one reading or word: far more than the lexicon's longest (135 bytes).
    static let maxText = 512

    /// Small enough, every number finite and in range, no control characters.
    public var isValid: Bool {
        guard code == .done else { return self == Self(code) }
        func text(_ s: String) -> Bool { (1...Self.maxText).contains(s.utf8.count) && s.utf8.allSatisfy { $0 >= 0x20 && $0 != 0x7F } }
        return groups.count <= SettingsWire.maxInspectGroups
            && groups.reduce(0) { $0 + $1.candidates.count } <= SettingsWire.maxInspectTotalCandidates
            && groups.allSatisfy { g in
                text(g.reading) && g.candidates.allSatisfy {
                    text($0.word) && $0.rank > 0 && $0.rules.isSubset(of: .known) && $0.base.isFinite && $0.effective.isFinite && $0.learned.isFinite
                }
            }
    }
}

/// What the settings program asks the input method to do. None carries a URL or a path; `removeAppProfile` carries a bundle ID the input method
/// only accepts when it is one of its own app profiles, and only `addUserWord`, `inspectReading`, `addEnglishKeepLower` and `removeEnglishKeepLower`
/// carry text the user typed (R2: never logged).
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
    case setUpdateCheckInterval(UpdateCheckInterval)
    case setNotify(Bool)
    case install
    case openNotificationSettings
    case importShuangpin
    case cancelShuangpinImport
    case resetShuangpinScheme
    case resetHalfPunctMask
    // 保留小寫清單, one word at a time: the whole list can be longer than a line to the input method. A snapshot follows when the list changed.
    /// One word (`EnglishKeepLower.isWord`), in either case.
    case addEnglishKeepLower(String)
    case removeEnglishKeepLower(String)
    case clearEnglishKeepLower
    case refreshExternal
    // The words the user added (docs/spec/macos-shell.md §9.4). `id` is the settings program's, from 1 up; the answer repeats it.
    case listUserWords(id: Int, offset: UInt32)
    /// The word at `index` of the whole list of that version.
    case removeUserWord(id: Int, version: UserWordsVersion, index: UInt32)
    /// No list has version 0: with it the file is only read again.
    case discardUnreadable(id: Int, version: UserWordsVersion, what: UserWordsUnreadable)
    case clearUserWords(id: Int)
    /// One word (`acceptsWord`); the core says whether it is one.
    case addUserWord(id: Int, reading: String, word: String)
    /// The input method opens its file panel, reads the chosen file and answers with a preview. The answer comes when the user is done.
    case pickUserWordsImport(id: Int)
    /// The file once more, read another way; the answer has a new token.
    case previewUserWordsImport(id: Int, token: UserWordsImportToken, format: UserWordsImportFormat, columns: UserWordsImportColumns)
    /// Adds the words of the preview that `token` names, all or none.
    case commitUserWordsImport(id: Int, token: UserWordsImportToken)
    /// Closes the file panel and forgets the file. Not answered.
    case cancelUserWordsImport
    /// 詞彙排序查詢 (`acceptsQuery`): a reading or a word, and what stands before it (may be empty).
    case inspectReading(id: Int, query: String, left: String)

    /// Numbers up to here survive any JSON reader.
    public static let userWordsIDs = 1...(1 << 53)
    /// A bundle ID is at most this long on the wire (the system's are far shorter).
    public static let maxBundleLength = 255
    /// In UTF-8 bytes.
    public static let maxUserWordReading = 128, maxUserWord = 64, maxInspectQuery = 128, maxInspectLeft = 64

    /// Whether `addUserWord` can carry it: the window asks before it sends, because the input method closes the connection on one that does
    /// not decode. By bytes: a CR LF is one `Character`, equal to neither.
    public static func acceptsWord(reading: String, word: String) -> Bool {
        func field(_ s: String, _ most: Int) -> Bool { (1...most).contains(s.utf8.count) && !s.utf8.contains { [0x00, 0x09, 0x0A, 0x0D].contains($0) } }
        return field(reading, maxUserWordReading) && field(word, maxUserWord)
    }

    /// The same for `inspectReading`.
    public static func acceptsQuery(_ query: String, left: String) -> Bool {
        (1...maxInspectQuery).contains(query.utf8.count) && left.utf8.count <= maxInspectLeft && !query.utf8.contains(0) && !left.utf8.contains(0)
    }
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
        case .setUpdateCheckInterval(let v): o = ["t": "setUpdateCheckInterval", "v": v.rawValue]
        case .setNotify(let v): o = ["t": "setNotify", "v": v]
        case .install: o = ["t": "install"]
        case .openNotificationSettings: o = ["t": "openNotificationSettings"]
        case .importShuangpin: o = ["t": "importShuangpin"]
        case .cancelShuangpinImport: o = ["t": "cancelShuangpinImport"]
        case .resetShuangpinScheme: o = ["t": "resetShuangpinScheme"]
        case .resetHalfPunctMask: o = ["t": "resetHalfPunctMask"]
        case .addEnglishKeepLower(let w): o = ["t": "addEnglishKeepLower", "word": w]
        case .removeEnglishKeepLower(let w): o = ["t": "removeEnglishKeepLower", "word": w]
        case .clearEnglishKeepLower: o = ["t": "clearEnglishKeepLower"]
        case .refreshExternal: o = ["t": "refreshExternal"]
        case .listUserWords(let id, let offset): o = ["t": "listUserWords", "id": id, "offset": offset]
        case .removeUserWord(let id, let v, let i): o = ["t": "removeUserWord", "id": id, "version": v.text, "index": i]
        case .discardUnreadable(let id, let v, let w): o = ["t": "discardUnreadable", "id": id, "version": v.text, "what": w.rawValue]
        case .clearUserWords(let id): o = ["t": "clearUserWords", "id": id]
        case .addUserWord(let id, let reading, let word): o = ["t": "addUserWord", "id": id, "reading": reading, "word": word]
        case .pickUserWordsImport(let id): o = ["t": "pickUserWordsImport", "id": id]
        case .previewUserWordsImport(let id, let token, let format, let columns):
            o = ["t": "previewUserWordsImport", "id": id, "token": token.text, "format": format.rawValue, "columns": columns.rawValue]
        case .commitUserWordsImport(let id, let token): o = ["t": "commitUserWordsImport", "id": id, "token": token.text]
        case .cancelUserWordsImport: o = ["t": "cancelUserWordsImport"]
        case .inspectReading(let id, let query, let left): o = ["t": "inspectReading", "id": id, "query": query, "left": left]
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
            guard let n = o[k] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(), CFNumberIsFloatType(n) == false,
                  let v = Int(exactly: n) else { throw SettingsWireError.badField }
            return v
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
        func version(_ k: String = "version") throws -> UserWordsVersion {
            guard let v = UserWordsVersion(text: try string(k)) else { throw SettingsWireError.badField }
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
        case "setUpdateCheckInterval":
            try keys(["v"])
            guard let interval = UpdateCheckInterval(rawValue: try int("v")) else { throw SettingsWireError.badField }
            return .setUpdateCheckInterval(interval)
        case "setNotify": try keys(["v"]); return .setNotify(try bool("v"))
        case "removeAppProfile":
            try keys(["bundle"])
            let b = try string("bundle")
            guard !b.isEmpty, b.utf8.count <= SettingsCommand.maxBundleLength else { throw SettingsWireError.badField }
            return .removeAppProfile(b)
        case "addEnglishKeepLower", "removeEnglishKeepLower":
            try keys(["word"])
            let word = try string("word")
            guard EnglishKeepLower.isWord(word) else { throw SettingsWireError.badField }
            return t == "addEnglishKeepLower" ? .addEnglishKeepLower(word) : .removeEnglishKeepLower(word)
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
        case "addUserWord":
            try keys(["id", "reading", "word"])
            let reading = try string("reading"), word = try string("word")
            guard acceptsWord(reading: reading, word: word) else { throw SettingsWireError.badField }
            return .addUserWord(id: try requestID(), reading: reading, word: word)
        case "pickUserWordsImport": try keys(["id"]); return .pickUserWordsImport(id: try requestID())
        case "previewUserWordsImport":
            try keys(["id", "token", "format", "columns"])
            guard let format = UserWordsImportFormat(rawValue: try int("format")), let columns = UserWordsImportColumns(rawValue: try int("columns"))
            else { throw SettingsWireError.badField }
            return .previewUserWordsImport(id: try requestID(), token: try version("token"), format: format, columns: columns)
        case "commitUserWordsImport": try keys(["id", "token"]); return .commitUserWordsImport(id: try requestID(), token: try version("token"))
        case "inspectReading":
            try keys(["id", "query", "left"])
            let query = try string("query"), left = try string("left")
            guard acceptsQuery(query, left: left) else { throw SettingsWireError.badField }
            return .inspectReading(id: try requestID(), query: query, left: left)
        default:
            let bare: [String: SettingsCommand] = [
                "clearLearning": .clearLearning, "diagPreview": .diagPreview, "closeDiagPreview": .closeDiagPreview,
                "checkNow": .checkNow, "install": .install, "openNotificationSettings": .openNotificationSettings,
                "importShuangpin": .importShuangpin, "cancelShuangpinImport": .cancelShuangpinImport,
                "resetShuangpinScheme": .resetShuangpinScheme, "resetHalfPunctMask": .resetHalfPunctMask,
                "refreshExternal": .refreshExternal, "cancelUserWordsImport": .cancelUserWordsImport,
                "clearEnglishKeepLower": .clearEnglishKeepLower,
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
    public var englishOfficialCaseEnabled = false
    /// R2: the user's own words. Sorted, in lower case.
    public var englishKeepLower: [String] = []
    public var englishKeepLowerEnabled = false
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
    public var englishOfficialCase: Bool { bool(.englishOfficialCase) }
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
    public var checkInterval = UpdateCheckInterval.default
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
    /// The answer to the three commands that take words away.
    case userWordsDone(id: Int, code: UserWordsCode)
    /// The answer to the commands that add words.
    case userWordsImportResult(id: Int, UserWordsImportResult)
    /// The answer to `inspectReading`.
    case inspectResult(id: Int, InspectResult)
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
        var imported: UserWordsImportResult?
        var inspect: InspectResult?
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
        case .userWordsImportResult(let id, let r): w.t = "userWordsImportResult"; w.id = id; w.imported = r
        case .inspectResult(let id, let r): w.t = "inspectResult"; w.id = id; w.inspect = r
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
        guard let any = try? JSONSerialization.jsonObject(with: line),
              let obj = any as? [String: Any],
              let kind = obj["t"] as? String
        else { throw SettingsWireError.notJSON }
        if kind == "updates" {
            return try decodeUpdates(obj)
        }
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
        case "userWordsImportResult":
            guard let id = w.id, let r = w.imported, r.isValid else { throw SettingsWireError.badField }
            return try exactly(.userWordsImportResult(id: id, r), line)
        case "inspectResult":
            guard let id = w.id, let r = w.inspect, r.isValid else { throw SettingsWireError.badField }
            return try exactly(.inspectResult(id: id, r), line)
        default: throw SettingsWireError.unknownKind
        }
    }

    /// Strict decoding for `updates` events (`S8-SEC-09`): rejects extra top-level or nested keys, missing required fields,
    /// non-preset `checkInterval` values, booleans, floats (including `3600.0`), strings, or nulls with `SettingsWireError.badField`.
    private static func decodeUpdates(_ o: [String: Any]) throws -> SettingsEvent {
        let topKeys = Set(o.keys)
        if topKeys == ["t"] { return .updates(nil) }
        guard topKeys == ["t", "updates"], let u = o["updates"] as? [String: Any] else { throw SettingsWireError.badField }

        let requiredKeys: Set<String> = ["autoCheck", "checkInterval", "checking", "notifyEnabled", "showsPermissionLine"]
        let allowedKeys: Set<String> = requiredKeys.union(["available", "lastCheck", "result"])
        let actualKeys = Set(u.keys)
        guard actualKeys.isSubset(of: allowedKeys), requiredKeys.isSubset(of: actualKeys) else { throw SettingsWireError.badField }

        func strictBool(_ k: String) throws -> Bool {
            guard let n = u[k] as? NSNumber, CFGetTypeID(n) == CFBooleanGetTypeID() else { throw SettingsWireError.badField }
            return n.boolValue
        }

        var state = UpdatesState()
        state.checking = try strictBool("checking")
        state.autoCheck = try strictBool("autoCheck")
        state.notifyEnabled = try strictBool("notifyEnabled")
        state.showsPermissionLine = try strictBool("showsPermissionLine")

        guard let intervalNum = u["checkInterval"] as? NSNumber,
              CFGetTypeID(intervalNum) != CFBooleanGetTypeID(),
              CFNumberIsFloatType(intervalNum) == false,
              let rawInterval = Int(exactly: intervalNum),
              let interval = UpdateCheckInterval(rawValue: rawInterval)
        else { throw SettingsWireError.badField }
        state.checkInterval = interval

        if let rawLastCheck = u["lastCheck"] {
            guard let n = rawLastCheck as? NSNumber,
                  CFGetTypeID(n) != CFBooleanGetTypeID(),
                  n.doubleValue.isFinite
            else { throw SettingsWireError.badField }
            state.lastCheck = Date(timeIntervalSince1970: n.doubleValue)
        }
        if let rawResult = u["result"] {
            guard let s = rawResult as? String, let r = UpdateResult(rawValue: s) else { throw SettingsWireError.badField }
            state.result = r
        }
        if let rawAvailable = u["available"] {
            guard let s = rawAvailable as? String else { throw SettingsWireError.badField }
            state.available = s
        }
        return .updates(state)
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
