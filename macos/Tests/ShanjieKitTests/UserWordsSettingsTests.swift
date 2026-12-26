import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// The settings window's commands about the user's words (docs/spec/macos-shell.md §9.4) on the real core, with files in a temporary folder; and the
/// sheet's model on top of it, in process.
@MainActor
final class UserWordsSettingsTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ dir: URL?, resources: URL? = nil) -> Shell {
        Shell(resources: resources ?? self.resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: dir,
              dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
    }

    private static let header = "#shanjie-userwords v1\n", newer = "#shanjie-userwords v99\n"
    private static let three = header + "ㄩㄝˋ ㄒㄧㄣ\t閱心\nㄐㄧㄚˇ ㄧˇ\t甲乙\nㄅㄧㄥˇ ㄉㄧㄥ\t丙丁\n"

    private struct Files {
        let dir: URL
        var main: URL { dir.appendingPathComponent("userwords.tsv") }
        var corrupt: URL { dir.appendingPathComponent("userwords.tsv.corrupt") }
        func text(_ u: URL) -> String? { try? String(contentsOf: u, encoding: .utf8) }
    }

    private func files(_ main: String? = nil, corrupt: String? = nil) throws -> Files {
        let f = Files(dir: TestLearning.directory())
        if let main { try Data(main.utf8).write(to: f.main) }
        if let corrupt { try Data(corrupt.utf8).write(to: f.corrupt) }
        return f
    }

    private struct NotAPage: Error {}

    /// The answers of a host to one command after the other.
    @MainActor private final class Answers {
        let host: SettingsHost
        private(set) var events: [SettingsEvent] = []
        init(_ shell: Shell) {
            host = SettingsHost(shell: shell)
            host.onEvent = { [unowned self] in events.append($0) }
        }
        func apply(_ c: SettingsCommand) -> [SettingsEvent] {
            events = []
            host.apply(c)
            return events
        }
        func page(_ offset: UInt32 = 0) throws -> UserWordsPage {
            guard case .userWords(id: 5, offset: offset, let page)? = apply(.listUserWords(id: 5, offset: offset)).first, events.count == 1
            else { throw NotAPage() }
            return page
        }
        /// The code of a change; its answer comes first, then the status.
        func code(_ c: SettingsCommand, file: StaticString = #filePath, line: UInt = #line) -> UserWordsCode? {
            let e = apply(c)
            guard e.count == 2, case .userWordsDone(id: 6, let code) = e[0], case .status(let s) = e[1] else {
                XCTFail("\(e.count) events", file: file, line: line)
                return nil
            }
            XCTAssertEqual(s.userWords, host.status().userWords, file: file, line: line)
            return code
        }
    }

    // MARK: the commands

    func testTheListComesInTheOrderOfTheCore() throws {
        let words = (0..<600).map { "詞" + String(UnicodeScalar(0x4E00 + $0)!) }
        let f = try files(Self.header + words.map { "ㄘˊ ㄧ\t\($0)\n" }.joined())
        let a = Answers(makeShell(f.dir))
        let first = try a.page()
        XCTAssertEqual(first.words.count, 256)
        XCTAssertEqual(first.info.total, 600)
        XCTAssertEqual(first.info.state, .usable)
        XCTAssertNotEqual(first.info.version, UserWordsVersion(0))
        var got: [UserWord] = []
        while got.count < 600 {
            let p = try a.page(UInt32(got.count))
            XCTAssertEqual(p.info, first.info)
            XCTAssertFalse(p.words.isEmpty)
            got += p.words
        }
        XCTAssertEqual(got.map(\.word), words.reversed(), "the one added last first")
        XCTAssertTrue(got.allSatisfy { $0.reading == "ㄘˊ ㄧ" && !$0.unfinished })
        for past in [600, .max] as [UInt32] {
            let p = try a.page(past)
            XCTAssertEqual(p.words, [])
            XCTAssertEqual(p.info, first.info)
        }
        XCTAssertEqual(a.host.status().userWords, first.info, "how many, for the page")
        XCTAssertEqual(f.text(f.main), Self.header + words.map { "ㄘˊ ㄧ\t\($0)\n" }.joined(), "looking changes nothing")
    }

    func testARemovalTakesTheWordThatWasShownOrNone() throws {
        let f = try files(Self.three)
        try Data("#shanjie-learning v1\n".utf8).write(to: f.dir.appendingPathComponent("learning.tsv"))
        let a = Answers(makeShell(f.dir))
        let page = try a.page()
        XCTAssertEqual(page.words.map(\.word), ["丙丁", "甲乙", "閱心"], "premise")
        func remove(_ v: UserWordsVersion, _ i: UInt32) -> UserWordsCode? { a.code(.removeUserWord(id: 6, version: v, index: i)) }
        for (v, i) in [(UserWordsVersion(page.info.version.value &+ 1), 1), (UserWordsVersion(0), 1), (page.info.version, 3), (page.info.version, .max)] as [(UserWordsVersion, UInt32)] {
            XCTAssertEqual(remove(v, i), .changed)
            XCTAssertEqual(f.text(f.main), Self.three)
        }
        XCTAssertEqual(remove(page.info.version, 1), .done)
        XCTAssertEqual(f.text(f.main), Self.header + "ㄩㄝˋ ㄒㄧㄣ\t閱心\nㄅㄧㄥˇ ㄉㄧㄥ\t丙丁\n")
        let after = f.text(f.main)
        XCTAssertEqual(remove(page.info.version, 0), .changed, "the version from before")
        XCTAssertEqual(f.text(f.main), after)
        XCTAssertEqual(try a.page().words.map(\.word), ["丙丁", "閱心"])
    }

    func testTheOtherChanges() throws {
        // A line of one character is not a word.
        let lines = Self.three + "ㄅ\t不\n"
        let f = try files(lines, corrupt: "broken\n")
        let a = Answers(makeShell(f.dir))
        let page = try a.page()
        XCTAssertEqual([page.info.total, page.info.unreadable], [3, 1])
        XCTAssertTrue(page.info.hasCorrupt)
        for what in UserWordsUnreadable.allCases {
            XCTAssertEqual(a.code(.discardUnreadable(id: 6, version: UserWordsVersion(page.info.version.value &+ 1), what: what)), .changed)
            XCTAssertEqual(a.code(.discardUnreadable(id: 6, version: UserWordsVersion(0), what: what)), .changed, "only read again")
        }
        XCTAssertEqual(f.text(f.main), lines)
        XCTAssertEqual(f.text(f.corrupt), "broken\n")
        XCTAssertEqual(a.code(.discardUnreadable(id: 6, version: page.info.version, what: .oldFile)), .done)
        XCTAssertEqual(f.text(f.main), lines, "one thing at a time")
        XCTAssertNil(f.text(f.corrupt))
        XCTAssertEqual(a.code(.discardUnreadable(id: 6, version: try a.page().info.version, what: .lines)), .done)
        XCTAssertEqual(f.text(f.main), Self.three)
        XCTAssertEqual(a.code(.clearUserWords(id: 6)), .done)
        XCTAssertNil(f.text(f.main))
        XCTAssertEqual(try a.page().words, [])
        XCTAssertEqual(try a.page().info.state, .usable)
    }

    /// Each command is answered also where there is no list: without an engine, and without a folder.
    func testWithoutAListEveryCommandIsAnswered() throws {
        let noEngine = makeShell(TestLearning.directory(), resources: resources.appendingPathComponent("missing"))
        XCTAssertNil(noEngine.engine)
        let noFolder = makeShell(nil)
        XCTAssertNotNil(noFolder.engine)
        for shell in [noEngine, noFolder] {
            let a = Answers(shell)
            XCTAssertEqual(try a.page(), UserWordsPage())
            XCTAssertEqual(a.code(.removeUserWord(id: 6, version: UserWordsVersion(0), index: 0)), .unavailable)
            XCTAssertEqual(a.code(.discardUnreadable(id: 6, version: UserWordsVersion(0), what: .lines)), .unavailable)
            XCTAssertEqual(a.code(.discardUnreadable(id: 6, version: UserWordsVersion(0), what: .oldFile)), .unavailable)
            XCTAssertEqual(a.code(.clearUserWords(id: 6)), .unavailable)
        }
    }

    /// Clearing the words leaves what was learned (`LearningTests.testUserWordsAreOpenedBesideLearning` has the other way round).
    func testClearingTheWordsLeavesLearning() throws {
        let f = try files(Self.three)
        let learning = f.dir.appendingPathComponent("learning.tsv")
        let shell = makeShell(f.dir), c = Controller(shell)
        c.session.activate()
        c.client.before = "他們"
        c.type("su3 ")
        c.type("2")
        c.press(Keys.enter)
        let learned = try XCTUnwrap(f.text(learning))
        XCTAssertFalse(TestLearning.records(in: f.dir).isEmpty, "premise")
        XCTAssertEqual(Answers(shell).code(.clearUserWords(id: 6)), .done)
        XCTAssertEqual(f.text(learning), learned)
        XCTAssertNil(f.text(f.main))
    }

    // MARK: the sheet

    private func sheet(_ f: Files) -> UserWordsModel {
        let m = SettingsModel(shell: makeShell(f.dir))
        m.userWords.open()
        held = m
        return m.userWords
    }
    private var held: SettingsModel!

    func testAWordIsRemovedFromTheSheet() throws {
        let f = try files(Self.three)
        let words = sheet(f)
        XCTAssertEqual(held.userWordsSummary, "3 個")
        words.search = "ㄐㄧㄚ"
        XCTAssertEqual(words.rows.map(\.word.word), ["甲乙"])
        words.remove(words.rows[0])
        XCTAssertNil(words.message)
        XCTAssertEqual(words.placeholder, "找不到符合的詞。")
        words.search = ""
        XCTAssertEqual(words.rows.map(\.word.word), ["丙丁", "閱心"])
        XCTAssertEqual(held.userWordsSummary, "2 個", "the page follows")
        // Something else wrote the file: the list in the core is from before, and so is the version.
        try Data((Self.three + "ㄨˋ ㄐㄧˇ\t戊己\n").utf8).write(to: f.main)
        words.remove(words.rows[0])
        XCTAssertEqual(words.rows.map(\.word.word), ["戊己", "甲乙", "閱心"], "the file's words, but for the one removed")
        words.clear()
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "已清除自訂詞。")
        XCTAssertEqual(words.placeholder, "還沒有自訂詞。要用圈選加入，請先打開「圈選加詞」。")
        held.setUserWordMarking(true)
        XCTAssertEqual(words.placeholder, "還沒有自訂詞。組字時按住 Shift 用 ← → 圈選，再按 Return 加入。")
        held.selectLayout(.pinyin)
        XCTAssertEqual(words.placeholder, "還沒有自訂詞。雙拼與漢語拼音不能圈選加詞。")
        XCTAssertEqual(held.userWordsSummary, "0 個")
    }

    /// States the core comes to, and that the buttons shown there work: 重試 once the file is good again, both deletions, and the clear.
    func testTheButtonsShownWork() throws {
        // A newer version's file.
        var f = try files(Self.newer)
        var words = sheet(f)
        XCTAssertEqual(held.userWordsSummary, "無法使用")
        XCTAssertEqual(words.list?.info.reason, .newer)
        words.press(words.display!.notices[0].button!)
        XCTAssertEqual(words.message, "還是不能用。")
        XCTAssertEqual(f.text(f.main), Self.newer)
        try Data(Self.three.utf8).write(to: f.main)
        words.press(words.display!.notices[0].button!)
        XCTAssertNil(words.message)
        XCTAssertEqual(words.rows.count, 3)
        XCTAssertEqual(held.userWordsSummary, "3 個")
        XCTAssertEqual(f.text(f.main), Self.three)

        // A link: 重試 changes nothing, the clear takes the link and not what it points to.
        f = try files()
        let target = f.dir.appendingPathComponent("elsewhere")
        try Data(Self.three.utf8).write(to: target)
        try FileManager.default.createSymbolicLink(at: f.main, withDestinationURL: target)
        words = sheet(f)
        XCTAssertEqual(words.list?.info.reason, .notAFile)
        words.press(words.display!.notices[0].button!)
        XCTAssertEqual(words.message, "還是不能用。")
        words.clear()
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "已清除自訂詞。")
        XCTAssertEqual(f.text(target), Self.three)

        // Broken twice: the later one takes the earlier one's name.
        f = try files("later\n", corrupt: "earlier\n")
        words = sheet(f)
        XCTAssertEqual(words.list?.info.reason, .brokenTwice)
        words.press(words.display!.notices[0].button!)
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "已刪除更早的那份。後來壞掉的那份也改名留著，自訂詞可以用了。")
        XCTAssertEqual(held.userWordsSummary, "0 個，有檔案壞了")
        XCTAssertEqual(words.placeholder, "清單是空的。")
        XCTAssertEqual(f.text(f.corrupt), "later\n")
        words.press(words.display!.notices[0].button!)
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "已刪除。")
        XCTAssertNil(f.text(f.corrupt))
        XCTAssertEqual(held.userWordsSummary, "0 個")

        // Broken while in use: seen when something is changed.
        f = try files(Self.three)
        words = sheet(f)
        try Data("broken\n".utf8).write(to: f.main)
        words.remove(words.rows[0])
        XCTAssertEqual(words.message, "沒有移除，自訂詞的檔案現在不能用。")
        XCTAssertEqual(words.list?.info.reason, .brokeInUse)
        XCTAssertEqual(words.rows.count, 3)
        XCTAssertFalse(words.canRemove(words.rows[0]))
        XCTAssertEqual(held.userWordsSummary, "3 個，檔案有問題")
        words.clear()
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "已清除自訂詞。")
        XCTAssertTrue(words.list!.info.isClean)
    }

    /// The file cannot be written: the word stays in the list, marked, and removing it again finishes.
    func testARemovalThatStopsPartWayCanBeFinished() throws {
        let f = try files(Self.three)
        let words = sheet(f)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: f.dir.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: f.dir.path) }
        words.remove(words.rows[1])
        XCTAssertEqual(words.message, "沒有移除，請再試一次。")
        XCTAssertEqual(words.rows.map(\.word.unfinished), [false, true, false])
        XCTAssertEqual(f.text(f.main), Self.three)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: f.dir.path)
        words.remove(words.rows[1])
        XCTAssertNil(words.message)
        XCTAssertEqual(words.rows.map(\.word.word), ["丙丁", "閱心"])
    }

    /// Lines that came in after the question was asked are not deleted.
    func testAnswersAboutAnOlderListChangeNothing() throws {
        let f = try files(Self.three + "ㄅ\t不\n")
        let words = sheet(f)
        words.press(words.display!.notices[0].button!)
        XCTAssertEqual(words.confirmation?.title, "要刪除沒有使用的 1 行嗎？")
        let now = Self.three + "ㄅ\t不\nㄆ\t普\n"
        try Data(now.utf8).write(to: f.main)
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "清單剛剛變了，已重新讀取，請再確認一次。")
        XCTAssertEqual(f.text(f.main), now)
        words.press(words.display!.notices[0].button!)
        XCTAssertEqual(words.confirmation?.title, "要刪除沒有使用的 2 行嗎？")
        words.accept(words.confirmation!)
        XCTAssertEqual(words.message, "已刪除。")
        XCTAssertEqual(f.text(f.main), Self.three)
    }
}
