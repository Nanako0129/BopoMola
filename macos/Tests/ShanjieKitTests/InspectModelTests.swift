import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// 詞彙排序查詢… (docs/spec/macos-shell.md §9.3): what the sheet asks and shows, with the test as the input method; how the input method fits the
/// core's answer into one line; and the answers of the real core.
@MainActor
final class InspectModelTests: XCTestCase {
    private final class Far: SettingsBackend {
        var onEvent: ((SettingsEvent) -> Void)?
        var sent: [SettingsCommand] = []
        var timers: [@MainActor () -> Void] = []
        private(set) var limits: [TimeInterval] = []
        lazy var model = SettingsModel(backend: self) { [unowned self] seconds, block in
            limits.append(seconds)
            timers.append(block)
        }
        var inspect: InspectModel { model.inspect }
        func send(_ command: SettingsCommand) { sent.append(command) }
        func timePasses() {
            let due = timers
            timers = []
            for t in due { t() }
        }
    }

    private func asked(_ query: String, left: String = "") -> Far {
        let far = Far()
        far.inspect.open()
        far.inspect.query = query
        far.inspect.left = left
        far.inspect.ask()
        return far
    }

    private func candidate(_ word: String, _ rank: UInt32 = 1) -> InspectCandidate {
        InspectCandidate(word: word, rank: rank, source: .base, base: -2, effective: -3)
    }

    private func result(_ groups: [InspectGroup], truncated: Bool = false) -> InspectResult {
        var r = InspectResult(.done)
        r.groups = groups
        r.truncated = truncated
        return r
    }

    private var some: InspectResult { result([InspectGroup(reading: "ㄓㄨㄥˋ ㄧㄠˋ", candidates: [candidate("重要")])]) }

    // MARK: the sheet

    func testAQuestionAndItsAnswer() {
        let far = asked("ㄓㄨㄥˋ ㄧㄠˋ", left: "很")
        XCTAssertEqual(far.sent, [.inspectReading(id: 1, query: "ㄓㄨㄥˋ ㄧㄠˋ", left: "很")])
        XCTAssertEqual(far.limits, [5])
        XCTAssertTrue(far.inspect.isAsking)
        far.inspect.ask()
        XCTAssertEqual(far.sent.count, 1, "one at a time")
        far.model.apply(.inspectResult(id: 2, some))
        XCTAssertNil(far.inspect.result, "an answer to nothing asked")
        far.model.apply(.inspectResult(id: 1, some))
        XCTAssertEqual(far.inspect.result, some)
        XCTAssertFalse(far.inspect.isAsking)
        far.timePasses()
        XCTAssertEqual(far.inspect.result, some, "the time of an answered request does nothing")
        XCTAssertNil(far.inspect.message)
        far.inspect.query = "重要"
        far.inspect.ask()
        XCTAssertNil(far.inspect.result, "not the answer to the question before")
        XCTAssertEqual(far.sent.last, .inspectReading(id: 2, query: "重要", left: "很"))
    }

    func testAnAnswerWithoutCandidates() {
        for (r, text) in [(InspectResult(.done), "找不到這個讀音或詞。"), (InspectResult(.invalid), "查不了。注音或詞要在 128 位元組以內，前文在 64 位元組以內。"),
                          (InspectResult(.notLoaded), "詞庫還沒載入，請稍後再試。"), (InspectResult(.internalError), "查詢時發生內部錯誤。")] {
            let far = asked("重要")
            far.model.apply(.inspectResult(id: 1, r))
            XCTAssertNil(far.inspect.result)
            XCTAssertEqual(far.inspect.message, text)
            XCTAssertTrue(far.inspect.canAsk)
        }
        let far = asked("重要")
        far.timePasses()
        XCTAssertEqual(far.inspect.message, "輸入法沒有回應，請再試一次。")
        far.model.apply(.inspectResult(id: 1, some))
        XCTAssertNil(far.inspect.result, "too late")
    }

    /// The input method closes the connection on a command that does not decode, and the window goes with it: a paste is refused here.
    func testAQueryTheConnectionDoesNotCarryIsNotSent() {
        for (query, left) in [(String(repeating: "a", count: 129), ""), ("重\u{0}要", ""), ("重要", String(repeating: "a", count: 65)), ("重要", "\u{0}")] {
            let far = asked(query, left: left)
            XCTAssertEqual(far.sent, [])
            XCTAssertEqual(far.inspect.message, InspectText.invalid)
            XCTAssertFalse(far.inspect.isAsking)
        }
        XCTAssertEqual(asked("").sent, [])
        XCTAssertEqual(asked(String(repeating: "a", count: 128), left: String(repeating: "a", count: 64)).sent.count, 1)
    }

    func testNothingIsKeptAfterTheSheet() {
        for close in [{ $0.inspect.close() }, { $0.windowWillClose() }, { $0.apply(.showUserWords) }] as [(SettingsModel) -> Void] {
            let far = asked("重要", left: "很")
            far.model.apply(.inspectResult(id: 1, some))
            close(far.model)
            XCTAssertFalse(far.inspect.isOpen)
            XCTAssertNil(far.inspect.result)
            XCTAssertEqual([far.inspect.query, far.inspect.left], ["", ""])
            let late = asked("重要")
            close(late.model)
            late.model.apply(.inspectResult(id: 1, some))
            XCTAssertNil(late.inspect.result)
        }
    }

    // MARK: 注音鍵

    private func layout(_ far: Far, _ layout: InputMode) {
        var s = SettingsSnapshot()
        s.layout = layout
        far.model.apply(.snapshot(s))
    }

    func testTheKeysAreZhuyinOnlyWhenAskedFor() {
        for mode in [InputMode.standard, .eten] {
            let far = Far()
            layout(far, mode)
            far.inspect.open()
            XCTAssertFalse(far.inspect.bopomofoKeys, "a word needs the input method")
            XCTAssertNil(far.inspect.bopomofoLayout(inQuery: true))
            far.inspect.bopomofoKeys = true
            XCTAssertEqual(far.inspect.bopomofoLayout(inQuery: true), mode)
            XCTAssertNil(far.inspect.bopomofoLayout(inQuery: false), "not in the text before it")
            for close in [{ $0.inspect.close() }, { $0.windowWillClose() }, { $0.apply(.showUserWords) }] as [(SettingsModel) -> Void] {
                far.inspect.bopomofoKeys = true
                close(far.model)
                XCTAssertFalse(far.inspect.bopomofoKeys)
                far.inspect.open()
                XCTAssertNil(far.inspect.bopomofoLayout(inQuery: true))
            }
        }
    }

    func testDoublePinyinAndPinyinHaveNoZhuyinKeys() {
        for mode in [InputMode.flypy, .pinyin] {
            let far = Far()
            layout(far, .standard)
            far.inspect.open()
            far.inspect.bopomofoKeys = true
            layout(far, mode)
            XCTAssertNil(far.inspect.bopomofoLayout, "no switch")
            XCTAssertNil(far.inspect.bopomofoLayout(inQuery: true))
            layout(far, .standard)
            XCTAssertNil(far.inspect.bopomofoLayout(inQuery: true), "off again")
        }
    }

    /// The space bar ends a syllable of the first tone.
    func testTheSpacesAroundAQueryAreNotSent() {
        XCTAssertEqual(asked(" ㄒㄧㄣ ").sent, [.inspectReading(id: 1, query: "ㄒㄧㄣ", left: "")])
        let far = asked("  ")
        XCTAssertEqual(far.sent, [])
        XCTAssertEqual(far.inspect.message, "找不到這個讀音或詞。")
    }

    /// Both sheets ask `inspectReading`; a late answer to one is not the other's.
    func testTheAnswerToALookupOfAReadingIsNotShown() {
        let far = Far()
        far.model.userWords.open()
        far.model.userWords.newWord = "重要"
        far.timePasses()
        guard case .inspectReading(let old, "重要", "") = far.sent.last else { return XCTFail() }
        far.model.userWords.close()
        far.inspect.open()
        far.inspect.query = "銀行"
        far.inspect.ask()
        far.model.apply(.inspectResult(id: old, some))
        XCTAssertNil(far.inspect.result)
        XCTAssertTrue(far.inspect.isAsking)
    }

    func testTheTexts() {
        typealias T = InspectText
        XCTAssertEqual(InspectSource.allCases.map(T.source), ["詞庫", "補充詞庫", "詞包", "自訂詞", "學到的新詞"])
        XCTAssertEqual(InspectContext.allCases.map(T.context), ["沒有", "前文相同", "前一個字相同", "不分前文", "新詞記錄"])
        XCTAssertEqual(InspectRules.each.map(T.rules), [["自訂詞"], ["照前文記得"], ["選過就記得"], ["記憶已變淡"], ["常用詞加分"], ["敏感詞排後面"], ["異體字排後面"]])
        XCTAssertEqual(T.rules([.decayed, .boost]), ["記憶已變淡", "常用詞加分"])
        XCTAssertEqual(T.rules([]), [])
        XCTAssertEqual(T.learned, "記憶強度")
        XCTAssertEqual(T.scoreHint, "同一讀音中，分數越高排越前（負數越接近 0 越高）。")
        XCTAssertEqual(T.truncated, "只列出排在前面的詞（最多 16 個讀音、共 512 個）。")
        XCTAssertEqual(T.score(-1.2345), "-1.23")
        // The scores are mostly below zero, so the ⓘ says which way they go, with two that the rows could show.
        XCTAssertTrue(T.info.contains("排序分數越大排越前面；分數通常是負的，越接近 0 越前面，例如 \(T.score(-2)) 排在 \(T.score(-5)) 前面。"))
        XCTAssertTrue(T.info.contains("記憶強度會隨時間變小"))
        // 2026-12-30, whatever the time zone here is.
        XCTAssertEqual(T.day(20_817), "2026/12/30")
        for none in [0, -1, 100_001, .max, .min] as [Int64] { XCTAssertNil(T.day(none)) }
    }

    // MARK: one line

    private func group(_ n: Int, _ word: String = "重") -> InspectGroup {
        InspectGroup(reading: "ㄓㄨㄥˋ", candidates: (0..<n).map { candidate(word, UInt32($0 + 1)) })
    }

    func testTheAnswerIsCutEvenlyAndSaysSo() throws {
        func counts(_ groups: [InspectGroup]) -> ([Int], Bool) {
            let r = SettingsHost.fitted(result(groups))
            XCTAssertTrue(r.isValid)
            for g in r.groups { XCTAssertEqual(g.candidates.map(\.rank), (0..<g.candidates.count).map { UInt32($0 + 1) }, "the first ones") }
            return (r.groups.map(\.candidates.count), r.truncated)
        }
        XCTAssertTrue(counts([group(3), group(2)]) == ([3, 2], false))
        XCTAssertTrue(counts([group(511)]) == ([511], false))
        XCTAssertTrue(counts([group(512)]) == ([512], true), "the core stops here too")
        XCTAssertTrue(counts([group(500), group(10), group(500)]) == ([251, 10, 251], true))
        XCTAssertTrue(counts([group(512), group(512), group(512)]) == ([171, 171, 170], true))
        XCTAssertTrue(counts(Array(repeating: group(512), count: 16)) == (Array(repeating: 32, count: 16), true))
        XCTAssertTrue(counts(Array(repeating: group(1), count: 15)) == (Array(repeating: 1, count: 15), false))
        XCTAssertTrue(counts(Array(repeating: group(1), count: 17)) == (Array(repeating: 1, count: 16), true))
        XCTAssertTrue(counts([group(0), group(1), group(0)]) == ([1], false), "a reading without candidates is none")
        XCTAssertTrue(counts([group(0)]) == ([], false))
        // The longest texts there can be: fewer, and still a line.
        let long = SettingsHost.fitted(result(Array(repeating: group(512, String(repeating: "\"", count: 512)), count: 16)))
        XCTAssertTrue(long.truncated)
        let line = try XCTUnwrap(SettingsEvent.inspectResult(id: 1 << 53, long).encoded())
        XCTAssertLessThanOrEqual(line.count, SettingsWire.maxLineToSettings)
        XCTAssertGreaterThan(line.count, SettingsWire.maxLineToSettings / 2, "far more was dropped than needed")
        XCTAssertEqual(try SettingsEvent.decode(line), .inspectResult(id: 1 << 53, long))
    }

    func testAnAnswerTheWindowWouldNotTakeIsAnInternalError() {
        for change in [{ $0.base = .nan }, { $0.effective = -.infinity }, { $0.learned = .infinity }, { $0.word = "重\n要" }, { $0.word = "" },
                       { $0.rules = InspectRules(rawValue: 1 << 31) }] as [(inout InspectCandidate) -> Void] {
            var c = candidate("重要")
            change(&c)
            XCTAssertEqual(SettingsHost.fitted(result([InspectGroup(reading: "ㄓㄨㄥˋ", candidates: [candidate("重"), c])])), InspectResult(.internalError))
        }
        for code in InspectCode.allCases where code != .done { XCTAssertEqual(SettingsHost.fitted(InspectResult(code)), InspectResult(code)) }
    }

    // MARK: the real core

    private func shell(_ dir: URL?, resources: URL) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: dir,
              dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
    }

    func testTheAnswersOfTheCore() throws {
        let resources = try XCTUnwrap(TestData.resources())
        let dir = TestLearning.directory()
        try Data("#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\n".utf8).write(to: dir.appendingPathComponent("userwords.tsv"))
        let s = shell(dir, resources: resources)
        let model = SettingsModel(shell: s)
        model.inspect.open()
        func ask(_ query: String, left: String = "") -> InspectResult? {
            model.inspect.query = query
            model.inspect.left = left
            model.inspect.ask()
            return model.inspect.result
        }
        // A reading.
        let important = try XCTUnwrap(ask("ㄓㄨㄥˋ ㄧㄠˋ"))
        XCTAssertEqual(important.groups.map(\.reading), ["ㄓㄨㄥˋ ㄧㄠˋ"])
        XCTAssertEqual(important.groups[0].candidates.first?.word, "重要")
        XCTAssertEqual(important.groups[0].candidates.first?.context, InspectContext.none)
        XCTAssertFalse(important.truncated)
        // A word.
        XCTAssertEqual(ask("重要")?.groups.first?.reading, "ㄓㄨㄥˋ ㄧㄠˋ")
        // One of the user's.
        let own = try XCTUnwrap(ask("閱心")?.groups.first?.candidates.first { $0.word == "閱心" })
        XCTAssertTrue(own.rules.contains(.userWord))
        // A reading with many: in order, every one finite.
        let many = try XCTUnwrap(ask("ㄧˋ")?.groups.first?.candidates)
        XCTAssertGreaterThan(many.count, 20)
        XCTAssertEqual(many.map(\.effective), many.map(\.effective).sorted(by: >))
        // Nothing.
        for none in ["ㄅㄅㄅ", "abc", "ㄓㄨㄥˋ\tㄧㄠˋ", " "] {
            XCTAssertNil(ask(none), none)
            XCTAssertEqual(model.inspect.message, "找不到這個讀音或詞。", none)
        }

        // Learned after "他們": seen with that text before it, with its weight and today's date.
        let c = Controller(s)
        c.session.activate()
        c.client.before = "他們"
        c.type("su3 ")
        c.type("2")
        c.press(Keys.enter)
        XCTAssertFalse(TestLearning.records(in: dir).isEmpty, "premise")
        let learned = try XCTUnwrap(ask("ㄋㄧˇ ㄇㄣ˙", left: "他們")?.groups.first?.candidates.first { $0.context == .exact })
        XCTAssertTrue(learned.rules.contains(.contextLearn))
        XCTAssertEqual(learned.word, "你們")
        XCTAssertGreaterThan(learned.learned, 0)
        XCTAssertNotNil(InspectText.day(learned.day))
        XCTAssertNotEqual(ask("ㄋㄧˇ ㄇㄣ˙", left: "山")?.groups.first?.candidates.first { $0.word == learned.word }?.context, .exact)

        // Looking changes nothing.
        XCTAssertEqual(try String(contentsOf: dir.appendingPathComponent("userwords.tsv"), encoding: .utf8), "#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\n")
        // Without an engine it is answered too.
        let none = SettingsModel(shell: shell(nil, resources: resources.appendingPathComponent("missing")))
        none.inspect.open()
        none.inspect.query = "重要"
        none.inspect.ask()
        XCTAssertEqual(none.inspect.message, "詞庫還沒載入，請稍後再試。")
    }
}
