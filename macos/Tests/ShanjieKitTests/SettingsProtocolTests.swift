import XCTest
@testable import ShanjieSettingsKit

/// SETTINGS-PROC-1 §1.2: every command and event survives its own encoding; the input method's strict decoder refuses every
/// malformed or out-of-range line (and never traps); the line splitter keeps its cap.
final class SettingsProtocolTests: XCTestCase {
    /// Every setting with every value it can have (of the tint three), one kind after the other.
    static var allChanges: [SettingChange] {
        var all: [SettingChange] = [], kind = values(after: nil)
        while let last = kind.last {
            all += kind
            kind = values(after: last)
        }
        return all
    }

    /// The values of the kind that follows the kind of `c`. A new case does not compile until it has a place in the chain, and then every test that
    /// goes through the settings has it.
    private static func values(after c: SettingChange?) -> [SettingChange] {
        switch c {
        case nil: BoolSetting.allCases.flatMap { [.bool($0, true), .bool($0, false)] }
        case .bool: InputMode.allCases.map { .layout($0) }
        case .layout: RerankLevel.allCases.map { .rerankLevel($0) }
        case .rerankLevel: ShiftSide.allCases.map { .shiftSide($0) }
        case .shiftSide: PunctLayout.allCases.map { .punctLayout($0) }
        case .punctLayout: ShuangpinScheme.allCases.map { .shuangpinScheme($0) }
        case .shuangpinScheme: BacktickKey.allCases.map { .backtickKey($0) }
        case .backtickKey: SpaceBehavior.allCases.map { .spaceBehavior($0) }
        case .spaceBehavior: SelectionKeys.allCases.map { .selectionKeys($0) }
        case .selectionKeys: ProfileMode.allCases.map { .profileMode($0) }
        case .profileMode: SettingChange.fuzzyBits.flatMap { [.fuzzy(bit: $0, on: true), .fuzzy(bit: $0, on: false)] }
        case .fuzzy: SettingChange.halfPunctBits.map { .halfPunctBit(bit: $0, on: $0 % 2 == 0) }
        case .halfPunctBit: [0, 0.25, 1].map { .glassTint($0) }
        case .glassTint: []
        }
    }

    /// One of every command, every setting key and every enum case.
    static var allCommands: [SettingsCommand] {
        var c: [SettingsCommand] = [
            .hello(protocolVersion: SettingsWire.protocolVersion, build: "b0123456789abcdef"),
            .clearLearning, .setBackupExcluded(true), .setBackupExcluded(false), .removeAppProfile("com.apple.TextEdit"),
            .setDiagLog(true), .diagPreview, .copyDiag(id: 7), .closeDiagPreview, .checkNow, .setAutoCheck(false), .setNotify(true),
            .install, .openNotificationSettings, .importShuangpin, .cancelShuangpinImport, .resetShuangpinScheme, .resetHalfPunctMask,
            .refreshExternal,
            .addEnglishKeepLower("a"), .addEnglishKeepLower("macOS"), .removeEnglishKeepLower(String(repeating: "z", count: 32)), .clearEnglishKeepLower,
            .listUserWords(id: 1, offset: 0), .listUserWords(id: 1 << 53, offset: .max),
            .removeUserWord(id: 2, version: UserWordsVersion(.max), index: 0), .removeUserWord(id: 3, version: UserWordsVersion(0xAB), index: .max),
            .discardUnreadable(id: 4, version: UserWordsVersion(0), what: .lines), .discardUnreadable(id: 5, version: UserWordsVersion(1 << 63), what: .oldFile),
            .clearUserWords(id: 6),
            .addUserWord(id: 7, reading: "ㄩㄝˋ ㄒㄧㄣ", word: "閱心"),
            .addUserWord(id: 1 << 53, reading: String(repeating: "\u{1}", count: 128), word: String(repeating: "\u{1}", count: 64)),  // JSON writes six bytes for each
            .pickUserWordsImport(id: 8), .commitUserWordsImport(id: 9, token: UserWordsImportToken(.max)), .cancelUserWordsImport,
            .inspectReading(id: 10, query: "ㄓㄨㄥˋ ㄧㄠˋ", left: ""),
            .inspectReading(id: 1 << 53, query: String(repeating: "\u{1}", count: 128), left: String(repeating: "\u{1}", count: 64)),
        ]
        for f in UserWordsImportFormat.allCases {
            c += UserWordsImportColumns.allCases.map { .previewUserWordsImport(id: 11, token: UserWordsImportToken(0xAB), format: f, columns: $0) }
        }
        c += UpdateCheckInterval.allCases.map { .setUpdateCheckInterval($0) }
        c += allChanges.map { .set($0) }
        return c
    }

    func testEveryCommandRoundTrips() throws {
        for c in Self.allCommands {
            let line = c.encoded()
            XCTAssertFalse(line.contains(0x0A), "a newline inside \(c)")
            XCTAssertLessThanOrEqual(line.count, SettingsWire.maxLineToInputMethod)
            XCTAssertEqual(try SettingsCommand.decode(line), c)
        }
    }

    func testEveryEventRoundTrips() throws {
        var s = SettingsSnapshot()
        s.layout = .flypy
        for (i, k) in BoolSetting.allCases.enumerated() { s.setBool(k, i % 2 == 0) }
        s.appProfiles = [AppProfileRow(bundle: "com.apple.TextEdit", chat: false), AppProfileRow(bundle: "com.tinyspeck.slackmacgap", chat: true)]
        s.models = [ModelRow(file: "bigram.sjlm", name: "通語", code: "SJ-LM-6-9.1M")]
        s.shuangpinError = .invalid
        s.shuangpinCustomName = "xiaohe.ini"
        s.location = .system
        s.selectionKeys = .asdf
        s.selectionKeysEnabled = false
        s.userWordMarkingEnabled = false
        s.englishOfficialCaseEnabled = true
        s.englishKeepLower = ["git", "macos"]
        s.englishKeepLowerEnabled = true
        var st = SettingsStatus()
        st.pausedSecure = true
        st.userWords = Self.fullPage.info
        var u = UpdatesState()
        u.lastCheck = Date(timeIntervalSince1970: 1_797_000_000)
        u.result = .available
        u.available = "1.3.0"
        u.checkInterval = .hourly
        let events: [SettingsEvent] = [
            .hello(protocolVersion: 1, build: "x"), .snapshot(s), .status(st), .updates(u), .updates(nil),
            .show(.candidates), .show(nil), .showUserWords, .close, .diagPreview(id: 3, text: "一行\n兩行"),
            .userWords(id: 1, offset: 0, page: UserWordsPage()), .userWords(id: 1 << 53, offset: .max, page: Self.fullPage),
            .userWordsImportResult(id: 8, Self.fullImport), .inspectResult(id: 9, Self.fullInspect()),
        ] + UserWordsCode.allCases.map { .userWordsDone(id: 7, code: $0) } + SettingsPage.allCases.map { .show($0) }
            + UserWordsImportCode.allCases.map { .userWordsImportResult(id: 7, UserWordsImportResult($0)) }
            + InspectCode.allCases.map { .inspectResult(id: 7, InspectResult($0)) }
        for e in events {
            let line = try XCTUnwrap(e.encoded())
            XCTAssertFalse(line.contains(0x0A), "a newline inside \(e)")
            XCTAssertEqual(try SettingsEvent.decode(line), e)
        }
    }

    /// The most one event of the user's words can hold: 256 words of eight characters outside the BMP, with the longest readings.
    static var fullPage: UserWordsPage {
        var p = UserWordsPage()
        p.info.version = UserWordsVersion(0x0123_4567_89AB_CDEF)
        p.info.state = .unavailable
        p.info.reason = .brokeInUse
        p.info.total = 5_000
        p.info.unreadable = .max
        p.info.hasCorrupt = true
        let word = String(repeating: "\u{20BB7}", count: 8), reading = Array(repeating: "ㄓㄨㄤˋ", count: 8).joined(separator: " ")
        p.words = Array(repeating: UserWord(reading: reading, word: word, unfinished: true), count: SettingsWire.userWordsPage)
        return p
    }

    func testAFullPageOfWordsFitsTheLine() throws {
        let line = try XCTUnwrap(SettingsEvent.userWords(id: 1 << 53, offset: .max, page: Self.fullPage).encoded())
        XCTAssertGreaterThan(line.count, 256 * (8 * 4 + 8 * 12 + 7), "premise: the text of the words is all there")
        XCTAssertLessThan(line.count, 45_000)
        XCTAssertLessThan(line.count, SettingsWire.maxLineToSettings)
    }

    /// A preview with every number at its largest and as many rows named as there can be.
    static var fullImport: UserWordsImportResult {
        var r = UserWordsImportResult(.done)
        r.token = UserWordsImportToken(.max)
        r.validNew = .max
        r.duplicate = .max
        r.invalid = .max
        r.overCap = .max
        r.errors = (0..<SettingsWire.maxImportErrors).map { UserWordsImportError(line: .max, reason: UserWordsImportReason.allCases[$0 % 5]) }
        return r
    }

    /// As many candidates as one answer can have, in as many readings: every number as long as JSON writes it, words and readings as long as the
    /// user's own can be, or of `word`.
    static func fullInspect(word: String = String(repeating: "\u{20BB7}", count: 8)) -> InspectResult {
        let each = SettingsWire.maxInspectTotalCandidates / SettingsWire.maxInspectGroups
        let reading = Array(repeating: "ㄓㄨㄤˋ", count: 8).joined(separator: " ")
        var r = InspectResult(.done)
        r.truncated = true
        r.groups = (0..<SettingsWire.maxInspectGroups).map { _ in
            InspectGroup(reading: reading, candidates: (0..<each).map { _ in
                InspectCandidate(word: word, rank: .max, source: .newWord, rules: .known, context: .newWord, base: -1.2345678901234567e-300,
                                 effective: -1.2345678901234567e-300, learned: -1.2345678901234567e-300, day: .min)
            })
        }
        return r
    }

    func testAFullInspectResultFitsTheLine() throws {
        XCTAssertEqual(SettingsWire.maxLineToSettings, 256 * 1024)
        let full = Self.fullInspect()
        XCTAssertEqual(full.groups.reduce(0) { $0 + $1.candidates.count }, 512)
        XCTAssertTrue(full.isValid, "premise")
        let line = try XCTUnwrap(SettingsEvent.inspectResult(id: 1 << 53, full).encoded())
        XCTAssertGreaterThan(line.count, 512 * (8 * 4 + 3 * 20) * 2, "premise: the numbers and the text are all there")
        XCTAssertLessThanOrEqual(line.count, SettingsWire.maxLineToSettings)
        XCTAssertEqual(try SettingsEvent.decode(line), .inspectResult(id: 1 << 53, full))
    }

    func testAFullImportPreviewFitsTheLine() throws {
        let line = try XCTUnwrap(SettingsEvent.userWordsImportResult(id: 1 << 53, Self.fullImport).encoded())
        XCTAssertLessThan(line.count, 4_000)
    }

    /// The settings program ends on these, so the input method never sends one (`SettingsHost.fitted`).
    func testAnswersOutOfRangeAreRefused() throws {
        func refuse(_ r: InspectResult, _ what: String, line: UInt = #line) throws {
            XCTAssertFalse(r.isValid, what, line: line)
            guard let bytes = SettingsEvent.inspectResult(id: 1, r).encoded() else { return }  // not finite
            XCTAssertThrowsError(try SettingsEvent.decode(bytes), what, line: line)
        }
        let one = InspectCandidate(word: "重要", rank: 1, source: .base, base: -2, effective: -3)
        func result(_ change: (inout InspectCandidate) -> Void) -> InspectResult {
            var c = one
            change(&c)
            var r = InspectResult(.done)
            r.groups = [InspectGroup(reading: "ㄓㄨㄥˋ ㄧㄠˋ", candidates: [c])]
            return r
        }
        XCTAssertTrue(result { _ in }.isValid, "premise")
        for x in [Double.nan, .infinity, -.infinity] {
            try refuse(result { $0.base = x }, "base \(x)")
            try refuse(result { $0.effective = x }, "effective \(x)")
            try refuse(result { $0.learned = x }, "learned \(x)")
        }
        try refuse(result { $0.rank = 0 }, "rank 0")
        try refuse(result { $0.rules = InspectRules(rawValue: 1 << 7) }, "a rule that is not known")
        for bad in ["", "重\u{0}要", "重\n要", "重\u{7F}", String(repeating: "重", count: 171)] { try refuse(result { $0.word = bad }, "word") }
        var many = Self.fullInspect(word: "重")
        many.groups[0].candidates.append(one)
        try refuse(many, "513 candidates")
        many = InspectResult(.done)
        many.groups = Array(repeating: InspectGroup(reading: "ㄓㄨㄥˋ", candidates: [one]), count: 17)
        try refuse(many, "17 readings")
        for code in InspectCode.allCases where code != .done {
            var r = result { _ in }
            r.code = code
            try refuse(r, "candidates with code \(code)")
        }

        func refuse(_ change: (inout UserWordsImportResult) -> Void, _ what: String, line: UInt = #line) throws {
            var r = Self.fullImport
            change(&r)
            XCTAssertThrowsError(try SettingsEvent.decode(XCTUnwrap(SettingsEvent.userWordsImportResult(id: 1, r).encoded())), what, line: line)
        }
        try refuse({ $0.errors.append($0.errors[0]) }, "65 rows")
        try refuse({ $0.errors[3].line = 0 }, "row 0")
        try refuse({ $0.invalid = 63 }, "fewer rows than are named")
        try refuse({ $0.validNew = 1 }, "more over the limit than there are")
        try refuse({ $0.applied = true }, "added, and still to be added")
        for code in UserWordsImportCode.allCases where code != .done { try refuse({ $0.code = code }, "numbers with code \(code)") }

        // Values no Swift type holds.
        let import1 = String(decoding: try XCTUnwrap(SettingsEvent.userWordsImportResult(id: 1, Self.fullImport).encoded()), as: UTF8.self)
        let inspect1 = String(decoding: try XCTUnwrap(SettingsEvent.inspectResult(id: 1, result { _ in }).encoded()), as: UTF8.self)
        for (json, a, b) in [
            (import1, #""code":0"#, #""code":1"#), (import1, #""code":0"#, #""code":8"#), (import1, #""reason":5"#, #""reason":6"#),
            (import1, #""ffffffffffffffff""#, #""FFFFFFFFFFFFFFFF""#), (import1, #""applied":false"#, #""applied":false,"path":"x""#),
            (inspect1, #""code":0"#, #""code":1"#), (inspect1, #""source":0"#, #""source":5"#), (inspect1, #""context":0"#, #""context":5"#),
            (inspect1, #""truncated":false"#, #""truncated":false,"x":1"#), (inspect1, #""day":0"#, #""day":0.5"#), (inspect1, #""rank":1"#, #""rank":-1"#),
        ] {
            let changed = json.replacingOccurrences(of: a, with: b)
            XCTAssertNotEqual(changed, json, "premise: \(a)")
            XCTAssertThrowsError(try SettingsEvent.decode(Data(changed.utf8)), b)
        }
    }

    func testTheDecoderRefusesOtherCommandsThatAddOrAsk() throws {
        func line(_ o: [String: Any]) -> Data { try! JSONSerialization.data(withJSONObject: o) }
        func refuse(_ o: [String: Any], at: UInt = #line) { XCTAssertThrowsError(try SettingsCommand.decode(line(o)), "\(o)", line: at) }
        let good: [[String: Any]] = [
            ["t": "addUserWord", "id": 1, "reading": "ㄩㄝˋ ㄒㄧㄣ", "word": "閱心"], ["t": "pickUserWordsImport", "id": 1],
            ["t": "previewUserWordsImport", "id": 1, "token": "00000000000000ab", "format": 0, "columns": 0],
            ["t": "commitUserWordsImport", "id": 1, "token": "00000000000000ab"], ["t": "cancelUserWordsImport"],
            ["t": "inspectReading", "id": 1, "query": "重要", "left": ""],
        ]
        for g in good {
            XCTAssertNoThrow(try SettingsCommand.decode(line(g)), "\(g)")
            refuse(g.merging(["path": "/tmp/x"]) { $1 })
            for k in g.keys where k != "t" {
                refuse(g.filter { $0.key != k })
                refuse(g.merging([k: NSNull()]) { $1 })
                refuse(g.merging([k: true]) { $1 })
            }
            if g["id"] != nil { for id in [0, -1, (1 << 53) + 1] { refuse(g.merging(["id": id]) { $1 }) } }
        }
        for bad in ["", "a\tb", "a\rb", "a\nb", "a\r\nb", "a\u{0}b"] {
            refuse(good[0].merging(["reading": bad]) { $1 })
            refuse(good[0].merging(["word": bad]) { $1 })
        }
        refuse(good[0].merging(["reading": String(repeating: "a", count: 129)]) { $1 })
        refuse(good[0].merging(["word": String(repeating: "a", count: 65)]) { $1 })
        for bad in [-1, 3, 255] {
            refuse(good[2].merging(["format": bad]) { $1 })
            refuse(good[2].merging(["columns": bad]) { $1 })
        }
        for bad in ["", "ab", "00000000000000AB"] { for g in good[2...3] { refuse(g.merging(["token": bad]) { $1 }) } }
        for bad in ["", "a\u{0}", String(repeating: "a", count: 129)] { refuse(good[5].merging(["query": bad]) { $1 }) }
        for bad in ["\u{0}", String(repeating: "a", count: 65)] { refuse(good[5].merging(["left": bad]) { $1 }) }
    }

    /// Two spellings of one character are equal as strings and are not the same word.
    func testWordsAreComparedByBytes() throws {
        let plain = UserWord(reading: "ㄕㄣˊ ㄇㄧㄥˊ", word: "\u{795E}明"), other = UserWord(reading: "ㄕㄣˊ ㄇㄧㄥˊ", word: "\u{FA19}明")
        XCTAssertEqual(plain.word, other.word, "premise")
        XCTAssertFalse(plain.isSame(as: other))
        XCTAssertNotEqual(plain, other)
        XCTAssertTrue(plain.isSame(as: UserWord(reading: plain.reading, word: plain.word, unfinished: true)))
        var p = UserWordsPage()
        p.words = [plain, other]
        let line = try XCTUnwrap(SettingsEvent.userWords(id: 1, offset: 0, page: p).encoded())
        guard case .userWords(_, _, let back) = try SettingsEvent.decode(line) else { return XCTFail() }
        XCTAssertEqual(back.words.map { Array($0.word.unicodeScalars) }, p.words.map { Array($0.word.unicodeScalars) })
    }

    /// docs/spec/macos-shell.md §9.4: 16 lower-case hexadecimal digits, as a string.
    func testTheVersionOfAListHasOneSpelling() {
        XCTAssertEqual(UserWordsVersion(0).text, "0000000000000000")
        XCTAssertEqual(UserWordsVersion(.max).text, "ffffffffffffffff")
        XCTAssertEqual(UserWordsVersion(text: "8000000000000001"), UserWordsVersion(1 << 63 | 1))
        for bad in ["", "0", "000000000000000", "00000000000000000", "000000000000000A", "+000000000000001", "-000000000000001", "0x00000000000001",
                    "000000000000000g", " 000000000000001", "０００００００００００００００１"] {
            XCTAssertNil(UserWordsVersion(text: bad), bad)
        }
    }

    func testTheDecoderRefusesOtherCommandsAboutTheWords() {
        let good = [
            #"{"t":"listUserWords","id":1,"offset":0}"#, #"{"t":"removeUserWord","id":1,"version":"00000000000000ab","index":0}"#,
            #"{"t":"discardUnreadable","id":1,"version":"0000000000000000","what":1}"#, #"{"t":"clearUserWords","id":1}"#,
        ]
        for g in good { XCTAssertNoThrow(try SettingsCommand.decode(Data(g.utf8)), g) }
        func refuse(_ json: String, line: UInt = #line) { XCTAssertThrowsError(try SettingsCommand.decode(Data(json.utf8)), json, line: line) }
        for g in good {
            refuse(g.replacingOccurrences(of: #""id":1"#, with: #""id":1,"x":1"#))
            for id in ["0", "-1", "1.5", "true", "\"1\"", "null", "9007199254740993", "18446744073709551617"] {
                refuse(g.replacingOccurrences(of: #""id":1"#, with: "\"id\":\(id)"))
            }
            // Each key left out, but the kind.
            let o = try! JSONSerialization.jsonObject(with: Data(g.utf8)) as! [String: Any]
            for k in o.keys where k != "t" {
                refuse(String(decoding: try! JSONSerialization.data(withJSONObject: o.filter { $0.key != k }), as: UTF8.self))
            }
        }
        for bad in ["-1", "4294967296", "18446744073709551616", "0.5", "false", "\"0\""] {
            refuse(good[0].replacingOccurrences(of: #""offset":0"#, with: "\"offset\":\(bad)"))
            refuse(good[1].replacingOccurrences(of: #""index":0"#, with: "\"index\":\(bad)"))
        }
        for bad in ["\"ab\"", "\"00000000000000AB\"", "\"00000000000000abc\"", "171", "null"] {
            refuse(good[1].replacingOccurrences(of: #""00000000000000ab""#, with: bad))
            refuse(good[2].replacingOccurrences(of: #""0000000000000000""#, with: bad))
        }
        for bad in ["0", "3", "255", "-1", "true", "\"1\""] { refuse(good[2].replacingOccurrences(of: #""what":1"#, with: "\"what\":\(bad)")) }
    }

    /// The settings program ends on these.
    func testTheEventsAboutTheWordsAreTakenOnlyAsThisBuildWritesThem() throws {
        var p = UserWordsPage()
        p.info.state = .usable
        p.info.total = 1
        p.words = [UserWord(reading: "ㄩㄝˋ ㄒㄧㄣ", word: "閱心")]
        let page = String(decoding: try XCTUnwrap(SettingsEvent.userWords(id: 1, offset: 0, page: p).encoded()), as: UTF8.self)
        let done = String(decoding: try XCTUnwrap(SettingsEvent.userWordsDone(id: 1, code: .done).encoded()), as: UTF8.self)
        func refuse(_ json: String, _ a: String, _ b: String, line: UInt = #line) {
            let changed = json.replacingOccurrences(of: a, with: b)
            XCTAssertNotEqual(changed, json, "premise: \(a)", line: line)
            XCTAssertThrowsError(try SettingsEvent.decode(Data(changed.utf8)), changed, line: line)
        }
        XCTAssertNoThrow(try SettingsEvent.decode(Data(page.utf8)))
        XCTAssertNoThrow(try SettingsEvent.decode(Data(done.utf8)))
        refuse(page, #""offset":0,"#, "")
        refuse(page, #""offset":0"#, #""offset":-1"#)
        refuse(page, #""state":1"#, #""state":3"#)
        refuse(page, #""reason":0"#, #""reason":7"#)
        refuse(page, #""total":1"#, #""total":4294967296"#)
        refuse(page, #""hasCorrupt":false,"#, "")
        refuse(page, #""version":"0000000000000000""#, #""version":0"#)
        refuse(page, #""unfinished":false"#, #""unfinished":false,"x":1"#)
        refuse(page, #""unfinished":false,"#, "")
        refuse(page, #""t":"#, #""a":1,"t":"#)
        refuse(done, #""code":0"#, #""code":5"#)
        refuse(done, #","id":1"#, "")
        refuse(done, #""id":1"#, #""id":1,"offset":0"#)
        var many = Self.fullPage
        many.words.append(many.words[0])
        XCTAssertThrowsError(try SettingsEvent.decode(XCTUnwrap(SettingsEvent.userWords(id: 1, offset: 0, page: many).encoded())), "257 words")
    }

    /// §1.2 P1-3: per key, out of range, wrong type, NaN, huge, unknown value; overlong line, not JSON, unknown key, unknown kind.
    func testTheDecoderRefusesEverythingElse() {
        func refuse(_ json: String, file: StaticString = #filePath, line: UInt = #line) {
            XCTAssertThrowsError(try SettingsCommand.decode(Data(json.utf8)), json, file: file, line: line)
        }
        refuse("")
        refuse("not json")
        refuse("[1,2]")
        refuse(#"{"k":"layout","v":"flypy"}"#)                         // no kind
        refuse(#"{"t":"sudo"}"#)                                       // unknown kind
        refuse(#"{"t":"checkNow","extra":1}"#)                         // unknown key on a bare command
        refuse(#"{"t":"set","k":"layout","v":"dvorak"}"#)              // unknown enum value
        refuse(#"{"t":"set","k":"layout","v":2}"#)                     // wrong type
        refuse(#"{"t":"set","k":"layout"}"#)                           // missing value
        refuse(#"{"t":"set","k":"layout","v":"flypy","x":1}"#)         // extra key
        refuse(#"{"t":"set","k":"nosuch","v":true}"#)                  // unknown setting
        refuse(#"{"t":"set","k":"selectionKeys","v":"qwer"}"#)
        refuse(#"{"t":"set","k":"selectionKeys","v":1}"#)              // the core's number is not the stored value
        refuse(#"{"t":"set","k":"prediction","v":1}"#)                 // a number is not a Bool
        refuse(#"{"t":"set","k":"prediction","v":"true"}"#)
        refuse(#"{"t":"set","k":"fuzzy","bit":6,"v":true}"#)           // out of 0..<6
        refuse(#"{"t":"set","k":"fuzzy","bit":-1,"v":true}"#)
        refuse(#"{"t":"set","k":"fuzzy","bit":1.5,"v":true}"#)         // not an integer
        refuse(#"{"t":"set","k":"fuzzy","bit":99999999999999999999,"v":true}"#)
        refuse(#"{"t":"set","k":"fuzzy","v":true}"#)                   // no bit
        refuse(#"{"t":"set","k":"halfPunctBit","bit":27,"v":true}"#)   // out of 0..<27
        refuse(#"{"t":"set","k":"glassTint","v":"0.5"}"#)
        refuse(#"{"t":"set","k":"glassTint","v":true}"#)
        refuse(#"{"t":"set","k":"glassTint","v":1e999}"#)              // infinite
        refuse(#"{"t":"removeAppProfile","bundle":""}"#)
        refuse("{\"t\":\"removeAppProfile\",\"bundle\":\"" + String(repeating: "a", count: 256) + "\"}")
        for t in ["addEnglishKeepLower", "removeEnglishKeepLower"] {
            let long = String(repeating: "a", count: 33)
            for word in ["", long, "mac os", " macos", "macos ", "mac,os", "mac1", "mac-os", "don't", "ｍａｃ", "é", "é", "\u{212A}", "麥", "macos\\n", "a\\u0000", "#a"] {
                refuse("{\"t\":\"\(t)\",\"word\":\"\(word)\"}")
            }
            refuse("{\"t\":\"\(t)\"}")
            refuse("{\"t\":\"\(t)\",\"word\":[\"macos\"]}")
            refuse("{\"t\":\"\(t)\",\"word\":1}")
            refuse("{\"t\":\"\(t)\",\"word\":null}")
            refuse("{\"t\":\"\(t)\",\"word\":\"macos\",\"x\":1}")
        }
        refuse(#"{"t":"clearEnglishKeepLower","word":"macos"}"#)
        refuse(#"{"t":"set","k":"englishKeepLower","v":["macos"]}"#)   // never the whole list
        refuse(#"{"t":"set","k":"englishOfficialCase","v":1}"#)
        refuse(#"{"t":"copyDiag","id":"1"}"#)
        refuse(#"{"t":"setDiagLog","v":null}"#)
        for bad in ["0", "-1", "999", "3599", "3601", "86401", "3600.0", "3600.5", "true", "false", "\"3600\"", "null", "18446744073709551615"] {
            refuse("{\"t\":\"setUpdateCheckInterval\",\"v\":\(bad)}")
        }
        refuse(#"{"t":"setUpdateCheckInterval"}"#)
        refuse(#"{"t":"setUpdateCheckInterval","v":3600,"extra":1}"#)
        refuse(#"{"t":"hello","proto":1}"#)
        refuse("{\"t\":\"hello\",\"proto\":1,\"build\":\"" + String(repeating: "b", count: 129) + "\"}")
        // Overlong: one byte over the cap, though otherwise valid.
        let pad = String(repeating: " ", count: SettingsWire.maxLineToInputMethod)
        refuse("{\"t\":\"checkNow\"}" + pad)
    }

    /// In range after clamping: a tint above 1 is 1, below 0 is 0 (the model clamps too, so this never arrives).
    func testTintIsClamped() throws {
        XCTAssertEqual(try SettingsCommand.decode(Data(#"{"t":"set","k":"glassTint","v":7}"#.utf8)), .set(.glassTint(1)))
        XCTAssertEqual(try SettingsCommand.decode(Data(#"{"t":"set","k":"glassTint","v":-3}"#.utf8)), .set(.glassTint(0)))
    }

    /// Every `SettingsModel` setter maps to one command kind, and every setting key and command kind is used by one (§1.2 列舉完整性).
    @MainActor
    func testEveryCommandKindHasASetter() {
        final class Recorder: SettingsBackend {
            var onEvent: ((SettingsEvent) -> Void)?
            var sent: [SettingsCommand] = []
            func send(_ command: SettingsCommand) { sent.append(command) }
        }
        let r = Recorder()
        let m = SettingsModel(backend: r)
        m.selectLayout(.eten); m.setPrediction(true); m.setSpeedFirst(true); m.setAbbreviation(true); m.setSpacing(true); m.setSimplifiedOutput(true)
        m.setBrowserFirstSyllable(true); m.setEnglish(true); m.setEnglishRawPreedit(true); m.setEnglishLowerFirst(true)
        m.setEnglishOfficialCase(false); XCTAssertNil(m.addEnglishKeepLower("macos")); m.removeEnglishKeepLower("macos"); m.clearEnglishKeepLower(); m.setFuzzy(bit: 1, true); m.setTone3(true)
        m.setEnglishOverwrite(true); m.setEnglishKeyOrder(true); m.setEnglishReversalGuard(true); m.setDemote(true); m.setRerank(true)
        m.setRerankLevel(.aggressive); m.setAcgPack(true); m.setQuotePack(true); m.setItPack(true); m.setBeautyPack(true)
        m.setMemePack(true); m.setMedicalPack(true); m.setLegalPack(true); m.setAstroPack(true); m.setAcgmemePack(true)
        m.setShiftEnterCommitOnly(true); m.setShiftToggle(true); m.setShiftSide(.left); m.setPunctLayout(.mcbopomofo)
        m.setHalfPunct(true); m.setHalfPunct(bit: 3, true); m.resetHalfPunctMask(); m.setCtrlPunct(true); m.setBacktickKey(.leader); m.setSpaceBehavior(.commit)
        m.selectShuangpinScheme(.gb); m.importShuangpin(); m.cancelShuangpinImport(); m.resetShuangpinScheme(); m.setBackupExcluded(true)
        m.setGlassTint(0.3); m.setCandidateVertical(true); m.setCandidateForward(true); m.setSelectionKeys(.asdf); m.setProfileMode(.chat)
        m.setUserWordMarking(true)
        m.removeAppProfile("com.apple.TextEdit"); m.clear(); m.refreshExternal(); m.setDiagLog(false); m.openDiagPreview()
        m.apply(.diagPreview(id: 9, text: "x")); m.copyDiagPreview(); m.openDiagPreview(); m.apply(.diagPreview(id: 10, text: "y"))
        m.closeDiagPreview(); m.checkNow(); m.setAutoCheck(true); m.setUpdateCheckInterval(.hourly); m.setNotify(true); m.installUpdate(); m.openNotificationSettings()
        var page = UserWordsPage()
        page.info.state = .unavailable
        m.userWords.open(); m.apply(.userWords(id: 1, offset: 0, page: page)); m.userWords.press(.retry)
        page.info.state = .usable
        page.info.total = 1
        page.words = [UserWord(reading: "ㄩㄝˋ ㄒㄧㄣ", word: "閱心")]
        m.apply(.userWordsDone(id: 2, code: .changed)); m.apply(.userWords(id: 3, offset: 0, page: page)); m.userWords.remove(m.userWords.rows[0])
        m.apply(.userWordsDone(id: 4, code: .done)); m.apply(.userWords(id: 5, offset: 0, page: page)); m.userWords.clear()
        m.userWords.accept(m.userWords.confirmation!)
        m.apply(.userWordsDone(id: 6, code: .done)); m.apply(.userWords(id: 7, offset: 0, page: page))
        m.userWords.newWord = "閱心"; m.userWords.newReading = "ㄩㄝˋ ㄒㄧㄣ"; m.userWords.add()
        m.apply(.userWordsImportResult(id: 8, UserWordsImportResult(.failed))); m.apply(.userWords(id: 9, offset: 0, page: page))
        var preview = UserWordsImportResult(.done)
        preview.validNew = 1
        preview.token = UserWordsImportToken(1)
        m.userWords.pickImport(); m.apply(.userWordsImportResult(id: 10, preview)); m.userWords.readImport(format: .csv, columns: .auto)
        m.apply(.userWordsImportResult(id: 11, preview)); m.userWords.confirmImport()
        m.inspect.open(); m.inspect.query = "重要"; m.inspect.ask()
        m.windowWillClose()

        func kind(_ c: SettingsCommand) -> String {
            if case .set(let s) = c {
                switch s {
                case .bool(let k, _): return "set." + k.rawValue
                case .layout: return "set.layout"
                case .rerankLevel: return "set.rerankLevel"
                case .shiftSide: return "set.shiftSide"
                case .punctLayout: return "set.punctLayout"
                case .shuangpinScheme: return "set.shuangpinScheme"
                case .backtickKey: return "set.backtickKey"
                case .spaceBehavior: return "set.spaceBehavior"
                case .selectionKeys: return "set.selectionKeys"
                case .profileMode: return "set.profileMode"
                case .fuzzy: return "set.fuzzy"
                case .halfPunctBit: return "set.halfPunctBit"
                case .glassTint: return "set.glassTint"
                }
            }
            return String(String(describing: c).prefix { $0 != "(" })
        }
        let sent = Set(r.sent.map(kind))
        let all = Set(Self.allCommands.map(kind)).subtracting(["hello"])
        XCTAssertEqual(sent, all, "missing: \(all.subtracting(sent)), extra: \(sent.subtracting(all))")
        XCTAssertTrue(r.sent.contains(.copyDiag(id: 9)), "複製 names the preview it showed")
        XCTAssertTrue(r.sent.contains(.closeDiagPreview))
    }

    /// S8-SEC-09: `setUpdateCheckInterval` strictly accepts only the 6 closed presets and throws `SettingsWireError.badField` on anything else.
    func testUpdateCheckIntervalWireValidation() throws {
        XCTAssertEqual(UpdateCheckInterval.allCases.map(\.rawValue), [3_600, 21_600, 86_400, 259_200, 604_800, 2_592_000])
        XCTAssertEqual(UpdateCheckInterval.default, .daily)
        for interval in UpdateCheckInterval.allCases {
            let line = SettingsCommand.setUpdateCheckInterval(interval).encoded()
            XCTAssertEqual(try SettingsCommand.decode(line), .setUpdateCheckInterval(interval))
            var u = UpdatesState()
            u.checkInterval = interval
            let eventLine = try XCTUnwrap(SettingsEvent.updates(u).encoded())
            XCTAssertEqual(try SettingsEvent.decode(eventLine), .updates(u))
        }
        for bad in ["0", "-1", "999", "3600.0", "3600.5", "true", "false", "\"3600\"", "null"] {
            XCTAssertThrowsError(try SettingsCommand.decode(Data("{\"t\":\"setUpdateCheckInterval\",\"v\":\(bad)}".utf8)), bad) {
                XCTAssertEqual($0 as? SettingsWireError, .badField, bad)
            }
        }
        // Events carrying invalid checkInterval, missing required fields, or extra keys throw `SettingsWireError.badField`.
        var u = UpdatesState()
        u.checkInterval = .daily
        u.lastCheck = Date(timeIntervalSince1970: 1_797_000_000.25)
        u.result = .available
        u.available = "1.4.2"
        let validEvent = String(decoding: try XCTUnwrap(SettingsEvent.updates(u).encoded()), as: UTF8.self)
        XCTAssertEqual(try SettingsEvent.decode(Data(validEvent.utf8)), .updates(u))
        XCTAssertEqual(try SettingsEvent.decode(XCTUnwrap(SettingsEvent.updates(nil).encoded())), .updates(nil))
        for bad in ["0", "-1", "999", "3600.0", "3600.5", "true", "false", "\"3600\"", "null"] {
            let tampered = validEvent.replacingOccurrences(of: #""checkInterval":86400"#, with: "\"checkInterval\":\(bad)")
            XCTAssertNotEqual(tampered, validEvent)
            XCTAssertThrowsError(try SettingsEvent.decode(Data(tampered.utf8)), bad) {
                XCTAssertEqual($0 as? SettingsWireError, .badField, bad)
            }
        }
        let badUpdatesEvents: [(String, String)] = [
            ("missing checkInterval", validEvent.replacingOccurrences(of: #""checkInterval":86400,"#, with: "")),
            ("missing autoCheck", validEvent.replacingOccurrences(of: #""autoCheck":true,"#, with: "")),
            ("extra top-level key with updates", validEvent.replacingOccurrences(of: #""t":"updates""#, with: #""t":"updates","extra":1"#)),
            ("extra top-level key with nil updates", #"{"t":"updates","extra":1}"#),
            ("explicit null updates", #"{"t":"updates","updates":null}"#),
            ("extra nested key", validEvent.replacingOccurrences(of: #""checkInterval":86400"#, with: #""checkInterval":86400,"extra":1"#)),
            ("boolean lastCheck", validEvent.replacingOccurrences(of: #""lastCheck":1797000000.25"#, with: #""lastCheck":true"#)),
            ("null lastCheck", validEvent.replacingOccurrences(of: #""lastCheck":1797000000.25"#, with: #""lastCheck":null"#)),
            ("numeric autoCheck", validEvent.replacingOccurrences(of: #""autoCheck":true"#, with: #""autoCheck":1"#)),
        ]
        for (label, json) in badUpdatesEvents {
            XCTAssertThrowsError(try SettingsEvent.decode(Data(json.utf8)), label) {
                XCTAssertEqual($0 as? SettingsWireError, .badField, label)
            }
        }
        // Invalid JSON syntax still throws `.notJSON`.
        XCTAssertThrowsError(try SettingsEvent.decode(Data(#"{"t":"updates""#.utf8))) {
            XCTAssertEqual($0 as? SettingsWireError, .notJSON)
        }
    }

    /// The shape of the messages changed with configurable update check intervals; the caps did not.
    func testTheVersionAndTheCaps() {
        XCTAssertEqual(SettingsWire.protocolVersion, 5)
        XCTAssertEqual(SettingsWire.maxLineToInputMethod, 4 * 1024)
        XCTAssertEqual(SettingsWire.maxLineToSettings, 256 * 1024)
        let longest = String(repeating: "W", count: EnglishKeepLower.maxWordLength)
        for c in [SettingsCommand.addEnglishKeepLower(longest), .removeEnglishKeepLower(longest), .clearEnglishKeepLower] {
            XCTAssertLessThan(c.encoded().count, 100)
        }
    }

    func testLineSplitterKeepsItsCap() throws {
        var s = LineSplitter(cap: 8)
        XCTAssertEqual(try s.feed(Data("ab".utf8)), [])
        XCTAssertEqual(try s.feed(Data("c\nde\n".utf8)), [Data("abc".utf8), Data("de".utf8)])
        XCTAssertEqual(try s.feed(Data("12345678".utf8)), [])
        XCTAssertThrowsError(try s.feed(Data("9".utf8)), "a ninth byte without a newline")
        var t = LineSplitter(cap: 4)
        XCTAssertEqual(try t.feed(Data("\n\n".utf8)), [Data(), Data()])
    }

    /// JSON has no NaN and no infinity: such an event is reported as not encodable, never as an empty line (which ends the settings program).
    func testAnEventJSONCannotCarryIsReported() {
        for x in [Double.nan, .infinity, -.infinity] {
            var u = UpdatesState()
            u.lastCheck = Date(timeIntervalSinceReferenceDate: x)
            var s = SettingsSnapshot()
            s.glassTint = x
            for e in [SettingsEvent.updates(u), .snapshot(s)] {
                XCTAssertNil(e.encoded(), "\(x)")
            }
        }
    }

    func testTheCommandCapIsExact() throws {
        let bare = Data(#"{"t":"checkNow"}"#.utf8)
        let full = bare + Data(repeating: 0x20, count: SettingsWire.maxLineToInputMethod - bare.count)
        XCTAssertEqual(try SettingsCommand.decode(full), .checkNow)
        XCTAssertThrowsError(try SettingsCommand.decode(full + Data([0x20]))) { XCTAssertEqual($0 as? SettingsWireError, .tooLong) }
    }

    func testDeepNestingIsRefused() {
        let nested = String(repeating: "[", count: 600) + String(repeating: "]", count: 600)
        for text in [String(repeating: "[", count: 4_000), "{\"t\":\"checkNow\",\"x\":\(nested)}"] {
            XCTAssertThrowsError(try SettingsCommand.decode(Data(text.utf8)))
        }
    }

    /// What the parser does with a repeated key is its own business; the range checks hold whichever it takes.
    func testRepeatedKeysNeverGetPastTheChecks() {
        for text in [#"{"t":"checkNow","t":"clearLearning"}"#, #"{"t":"clearLearning","t":"checkNow"}"#] {
            if let c = try? SettingsCommand.decode(Data(text.utf8)) { XCTAssertTrue(c == .checkNow || c == .clearLearning) }
        }
        for text in [#"{"t":"set","k":"fuzzy","bit":1,"bit":99,"v":true}"#, #"{"t":"set","k":"fuzzy","bit":99,"bit":1,"v":true}"#] {
            if let c = try? SettingsCommand.decode(Data(text.utf8)) { XCTAssertEqual(c, .set(.fuzzy(bit: 1, on: true))) }
        }
    }

    func testBitNumbersAtTheEdgesNeverGiveABitOutOfRange() {
        func decode(_ bit: String) -> SettingsCommand? { try? SettingsCommand.decode(Data("{\"t\":\"set\",\"k\":\"fuzzy\",\"bit\":\(bit),\"v\":true}".utf8)) }
        for bit in ["18446744073709551615", "18446744073709551616", "18446744073709551617", "-9223372036854775808", "-9223372036854775809", "9223372036854775808"] {
            XCTAssertNil(decode(bit), bit)
        }
        // Whole numbers in another spelling: refused, or the bit they name.
        for bit in ["1e0", "0.0000000000000000000000000001"] {
            guard let c = decode(bit) else { continue }
            guard case .set(.fuzzy(let b, true)) = c else { XCTFail(bit); continue }
            XCTAssertTrue(SettingChange.fuzzyBits.contains(b), bit)
        }
        XCTAssertEqual(decode("5"), .set(.fuzzy(bit: 5, on: true)))
    }

    func testBrokenTextAndWrongKindsAreRefused() {
        let broken: [(String, Data)] = [
            ("a lone 0xFF", Data([0xFF])),
            ("a broken UTF-8 pair", Data(#"{"t":"removeAppProfile","bundle":""#.utf8) + Data([0xC3, 0x28]) + Data(#""}"#.utf8)),
            ("half a surrogate pair", Data(#"{"t":"removeAppProfile","bundle":"\ud800"}"#.utf8)),
            ("a Bool protocol version", Data(#"{"t":"hello","proto":true,"build":"x"}"#.utf8)),
            ("a null id", Data(#"{"t":"copyDiag","id":null}"#.utf8)),
        ]
        for (name, line) in broken { XCTAssertThrowsError(try SettingsCommand.decode(line), name) }
    }

    /// The wire is UTF-8; the system's parser also recognizes UTF-16. Harmless: refused, or the same command.
    func testUTF16IsRefusedOrTheSameCommand() throws {
        let line = try XCTUnwrap(#"{"t":"checkNow"}"#.data(using: .utf16LittleEndian))
        if let c = try? SettingsCommand.decode(line) { XCTAssertEqual(c, .checkNow) }
    }

    /// Damaged commands: refused, or a command in range that survives its own encoding.
    func testDamagedCommandsAreRefusedOrInRange() throws {
        let seed: UInt64 = 0x5EED_CFC0_0001_0001
        var r = Xorshift64(seed: seed)
        let seeds = Self.allCommands.map { [UInt8]($0.encoded()) }
        let specials = [UInt8]("{}[]\":,\\u0000-1e9".utf8)
        var accepted = 0
        for round in 0..<20_000 {
            var buf = r.pick(seeds)
            for _ in 0...r.below(6) {
                let at = r.below(max(buf.count, 1))
                switch r.below(8) {
                case _ where buf.isEmpty: buf.append(0x7B)
                case 0, 1: buf[at] ^= 1 << UInt8(r.below(8))
                case 2: buf.insert(UInt8(r.below(256)), at: at)
                case 3, 4: buf.remove(at: at)
                case 5: if r.below(4) == 0 { buf.removeSubrange(at...) }
                default: buf.insert(r.pick(specials), at: at)
                }
            }
            guard let c = try? SettingsCommand.decode(Data(buf)) else { continue }
            accepted += 1
            let line = c.encoded(), at = "seed \(seed) round \(round)"
            XCTAssertEqual(try SettingsCommand.decode(line), c, at)
            XCTAssertLessThanOrEqual(line.count, SettingsWire.maxLineToInputMethod, at)
            XCTAssertFalse(line.contains(0x0A), at)
            switch c {
            case .set(.fuzzy(let bit, _)): XCTAssertTrue(SettingChange.fuzzyBits.contains(bit), at)
            case .set(.halfPunctBit(let bit, _)): XCTAssertTrue(SettingChange.halfPunctBits.contains(bit), at)
            case .set(.glassTint(let v)): XCTAssertTrue(v.isFinite && (0...1).contains(v), at)
            case .removeAppProfile(let b): XCTAssertTrue((1...SettingsCommand.maxBundleLength).contains(b.utf8.count), at)
            case .addUserWord(_, let reading, let word): XCTAssertTrue(SettingsCommand.acceptsWord(reading: reading, word: word), at)
            case .inspectReading(_, let query, let left): XCTAssertTrue(SettingsCommand.acceptsQuery(query, left: left), at)
            default: break
            }
        }
        XCTAssertGreaterThan(accepted, 200, "too few damaged lines still decoded")
    }

    /// However the bytes are cut, the lines are the same, and a line over the cap is always an error after only correct lines.
    func testLineSplitterGivesTheSameLinesHoweverTheBytesAreCut() {
        let seed: UInt64 = 0x5EED_CFC0_0002_0001
        var r = Xorshift64(seed: seed)
        let cap = 8
        var whole = 0, over = 0
        for round in 0..<5_000 {
            // One line in 40 over the cap: about half the streams have none.
            let lines = (0..<r.below(41)).map { _ in
                Data((0..<(r.below(40) == 0 ? cap + 1 : r.pick([0, 0, 1, 3, cap - 1, cap]))).map { _ in UInt8(r.pick([0x00, 0x0D, 0x61, 0xFF])) })
            }
            var rest = lines.reduce(into: Data()) { $0 += $1 + Data([0x0A]) }
            var splitter = LineSplitter(cap: cap)
            var got: [Data] = []
            var failure: SettingsWireError?
            while !rest.isEmpty, failure == nil {
                let n = min(rest.count, 1 + r.below(24))
                do { got += try splitter.feed(Data(rest.prefix(n))) } catch { failure = error as? SettingsWireError }
                rest = Data(rest.dropFirst(n))
            }
            let at = "seed \(seed) round \(round)"
            if lines.allSatisfy({ $0.count <= cap }) {
                whole += 1
                XCTAssertNil(failure, at)
                XCTAssertEqual(got, lines, at)
            } else {
                over += 1
                XCTAssertEqual(failure, .tooLong, at)
                XCTAssertEqual(got, Array(lines.prefix(got.count)), at)
                XCTAssertTrue(got.allSatisfy { $0.count <= cap }, at)
            }
        }
        XCTAssertGreaterThan(whole, 1_000)
        XCTAssertGreaterThan(over, 1_000)
    }
}
