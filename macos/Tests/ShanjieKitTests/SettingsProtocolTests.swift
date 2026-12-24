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
            let line = e.encoded()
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
}
