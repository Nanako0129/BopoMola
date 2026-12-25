import XCTest
@testable import ShanjieSettingsKit

/// SETTINGS-PROC-1 §1.2: every command and event survives its own encoding; the input method's strict decoder refuses every
/// malformed or out-of-range line (and never traps); the line splitter keeps its cap.
final class SettingsProtocolTests: XCTestCase {
    /// One of every command, every setting key and every enum case.
    static var allCommands: [SettingsCommand] {
        var c: [SettingsCommand] = [
            .hello(protocolVersion: SettingsWire.protocolVersion, build: "b0123456789abcdef"),
            .clearLearning, .setBackupExcluded(true), .setBackupExcluded(false), .removeAppProfile("com.apple.TextEdit"),
            .setDiagLog(true), .diagPreview, .copyDiag(id: 7), .closeDiagPreview, .checkNow, .setAutoCheck(false), .setNotify(true),
            .install, .openNotificationSettings, .importShuangpin, .cancelShuangpinImport, .resetShuangpinScheme, .resetHalfPunctMask,
            .refreshExternal,
        ]
        for k in BoolSetting.allCases { c += [.set(.bool(k, true)), .set(.bool(k, false))] }
        c += InputMode.allCases.map { .set(.layout($0)) }
        c += RerankLevel.allCases.map { .set(.rerankLevel($0)) }
        c += ShiftSide.allCases.map { .set(.shiftSide($0)) }
        c += PunctLayout.allCases.map { .set(.punctLayout($0)) }
        c += ShuangpinScheme.allCases.map { .set(.shuangpinScheme($0)) }
        c += BacktickKey.allCases.map { .set(.backtickKey($0)) }
        c += SpaceBehavior.allCases.map { .set(.spaceBehavior($0)) }
        c += SelectionKeys.allCases.map { .set(.selectionKeys($0)) }
        c += ProfileMode.allCases.map { .set(.profileMode($0)) }
        c += SettingChange.fuzzyBits.flatMap { b in [SettingsCommand.set(.fuzzy(bit: b, on: true)), .set(.fuzzy(bit: b, on: false))] }
        c += SettingChange.halfPunctBits.map { .set(.halfPunctBit(bit: $0, on: $0 % 2 == 0)) }
        c += [0, 0.25, 1].map { .set(.glassTint($0)) }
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
        var st = SettingsStatus()
        st.pausedSecure = true
        var u = UpdatesState()
        u.lastCheck = Date(timeIntervalSince1970: 1_797_000_000)
        u.result = .available
        u.available = "1.3.0"
        let events: [SettingsEvent] = [
            .hello(protocolVersion: 1, build: "x"), .snapshot(s), .status(st), .updates(u), .updates(nil),
            .show(.candidates), .show(nil), .close, .diagPreview(id: 3, text: "一行\n兩行"),
        ] + SettingsPage.allCases.map { .show($0) }
        for e in events {
            let line = try XCTUnwrap(e.encoded())
            XCTAssertFalse(line.contains(0x0A), "a newline inside \(e)")
            XCTAssertEqual(try SettingsEvent.decode(line), e)
        }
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
        refuse(#"{"t":"copyDiag","id":"1"}"#)
        refuse(#"{"t":"setDiagLog","v":null}"#)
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
        m.setBrowserFirstSyllable(true); m.setEnglish(true); m.setEnglishRawPreedit(true); m.setEnglishLowerFirst(true); m.setFuzzy(bit: 1, true); m.setTone3(true)
        m.setEnglishOverwrite(true); m.setEnglishKeyOrder(true); m.setEnglishReversalGuard(true); m.setDemote(true); m.setRerank(true)
        m.setRerankLevel(.aggressive); m.setAcgPack(true); m.setQuotePack(true); m.setItPack(true); m.setBeautyPack(true)
        m.setMemePack(true); m.setMedicalPack(true); m.setLegalPack(true); m.setAstroPack(true); m.setAcgmemePack(true)
        m.setShiftEnterCommitOnly(true); m.setShiftToggle(true); m.setShiftSide(.left); m.setPunctLayout(.mcbopomofo)
        m.setHalfPunct(true); m.setHalfPunct(bit: 3, true); m.resetHalfPunctMask(); m.setCtrlPunct(true); m.setBacktickKey(.leader); m.setSpaceBehavior(.commit)
        m.selectShuangpinScheme(.gb); m.importShuangpin(); m.cancelShuangpinImport(); m.resetShuangpinScheme(); m.setBackupExcluded(true)
        m.setGlassTint(0.3); m.setCandidateVertical(true); m.setCandidateForward(true); m.setSelectionKeys(.asdf); m.setProfileMode(.chat)
        m.removeAppProfile("com.apple.TextEdit"); m.clear(); m.refreshExternal(); m.setDiagLog(false); m.openDiagPreview()
        m.apply(.diagPreview(id: 9, text: "x")); m.copyDiagPreview(); m.openDiagPreview(); m.apply(.diagPreview(id: 10, text: "y"))
        m.closeDiagPreview(); m.checkNow(); m.setAutoCheck(true); m.setNotify(true); m.installUpdate(); m.openNotificationSettings()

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
