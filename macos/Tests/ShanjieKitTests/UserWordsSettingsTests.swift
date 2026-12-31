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
        XCTAssertEqual(words.placeholder, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。\n打開「圈選加詞」後，組字時也能圈選加入。")
        held.setUserWordMarking(true)
        XCTAssertEqual(words.placeholder, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；組字時也能按住 Shift 用 ← → 圈選，再按 Return 加入。")
        held.selectLayout(.pinyin)
        XCTAssertEqual(words.placeholder, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。")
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

    // MARK: adding words

    /// A host whose panel and read are in the test's hands.
    @MainActor private final class Importing {
        let host: SettingsHost
        private(set) var results: [(id: Int, r: UserWordsImportResult)] = []
        private(set) var statuses = 0
        var panel = false
        var opens = true
        private(set) var closed = 0
        /// Reads that were asked for and are not done, when `holds`.
        private(set) var held: [@MainActor @Sendable (UserWordsImporter.Outcome) -> Void] = []

        init(_ shell: Shell, holds: Bool = false) {
            host = SettingsHost(shell: shell)
            host.onEvent = { [unowned self] in
                if case .userWordsImportResult(let id, let r) = $0 { results.append((id, r)) }
                if case .status = $0 { statuses += 1 }
            }
            host.onUserWordsImportRequest = { [unowned self] in panel = opens; return opens }
            host.onUserWordsImportCancel = { [unowned self] in if panel { panel = false; closed += 1 } }
            if holds { host.readUserWordsFile = { [unowned self] _, done in held.append(done) } }
        }

        /// The user chooses `url`.
        func choose(_ url: URL) {
            panel = false
            host.readUserWordsImport(from: url)
        }
        func release(_ o: UserWordsImporter.Outcome) { held.removeFirst()(o) }
        var last: UserWordsImportResult? { results.last?.r }

        /// Picks `url` and waits for the preview.
        func preview(_ url: URL, id: Int = 1) -> UserWordsImportResult? {
            let n = results.count
            host.apply(.pickUserWordsImport(id: id))
            choose(url)
            _ = spin(timeout: 10) { results.count > n }
            return results.count > n ? results.last?.r : nil
        }
    }

    private func write(_ text: String, _ name: String = "words.csv", in f: Files) throws -> URL {
        let url = f.dir.appendingPathComponent(name)
        try Data(text.utf8).write(to: url)
        return url
    }

    /// One word through the same door as a file: added, there already, not a word, and what looks like a comment or a heading.
    func testAWordIsAdded() throws {
        let f = try files(Self.three)
        let words = sheet(f)
        func add(_ word: String, _ reading: String) -> String? {
            words.newWord = word
            words.newReading = reading
            words.add()
            return words.message
        }
        XCTAssertEqual(add("戊己", "ㄨˋ ㄐㄧˇ"), "已加入。")
        XCTAssertEqual(words.rows.map(\.word.word), ["戊己", "丙丁", "甲乙", "閱心"])
        XCTAssertEqual(held.userWordsSummary, "4 個")
        let now = Self.three + "ㄨˋ ㄐㄧˇ\t戊己\n"
        XCTAssertEqual(f.text(f.main), now)
        XCTAssertEqual(add("戊己", "ㄨˋ ㄐㄧˇ"), "這個詞已經在清單裡。")
        let rules = "沒有加入。詞要是 2 到 8 個中文字，注音每個字一個音節，中間空一格。"
        XCTAssertEqual(add("戊己", "#ㄨˋ ㄐㄧˇ"), rules)
        XCTAssertEqual(add("詞", "讀音"), rules)
        XCTAssertEqual(add("word", "reading"), rules)
        XCTAssertEqual(add("己", "ㄐㄧˇ"), "沒有加入：詞不是 2 到 8 個中文字。")
        XCTAssertEqual(add("戊己", "ㄨˋ"), "沒有加入：注音不對，或和字數不同。")
        XCTAssertEqual(add("戊己", "\"ㄨˋ ㄐㄧˇ"), "沒有加入：引號不成對。")
        XCTAssertEqual(add("己們", "ㄐㄧˇ ˙ㄇㄣ"), "沒有加入：注音不對，或和字數不同。", "the light tone comes last, as the ⓘ says")
        XCTAssertEqual(f.text(f.main), now)
        XCTAssertEqual(add("己們", "ㄐㄧˇ ㄇㄣ˙"), "已加入。")
        // Broken while in use: nothing is lost, and it says so.
        try Data("broken\n".utf8).write(to: f.main)
        XCTAssertEqual(add("庚辛", "ㄍㄥ ㄒㄧㄣ"), "沒有加入，自訂詞的檔案現在不能用。")
        XCTAssertEqual(f.text(f.main), "broken\n")
    }

    /// The readings the real core gives, in every layout: a compound's own (銀行), and one put together (閱心, 天天閱).
    func testTheReadingOfAWordIsFilledIn() throws {
        for layout in InputMode.allCases {
            let shell = makeShell(try files().dir)
            shell.selectLayout(layout)
            var timers: [@MainActor () -> Void] = []
            let model = SettingsModel(backend: LocalSettingsBackend(host: SettingsHost(shell: shell))) { _, block in timers.append(block) }
            model.userWords.open()
            for (word, reading) in [("銀行", "ㄧㄣˊ ㄏㄤˊ"), ("閱心", "ㄩㄝˋ ㄒㄧㄣ"), ("天天閱", "ㄊㄧㄢ ㄊㄧㄢ ㄩㄝˋ"), ("心\u{2A6D6}", "")] {
                model.userWords.newWord = word
                let due = timers
                timers = []
                for t in due { t() }
                XCTAssertEqual(model.userWords.newReading, reading, "\(layout) \(word)")
            }
            model.userWords.newWord = "閱心"
            for t in timers { t() }
            model.userWords.add()
            XCTAssertEqual(model.userWords.message, "已加入。", "\(layout)")
        }
    }

    /// The word is there for the decoder at once, also in Hanyu Pinyin.
    func testAnAddedWordIsTyped() throws {
        for (layout, keys) in [(InputMode.standard, "m,4vup "), (.pinyin, "yuexin")] {
            let shell = makeShell(try files().dir)
            shell.selectLayout(layout)
            let a = Answers(shell)
            guard case .userWordsImportResult(id: 6, let r)? = a.apply(.addUserWord(id: 6, reading: "ㄩㄝˋ ㄒㄧㄣ", word: "閱心")).first else { return XCTFail() }
            XCTAssertTrue(r.applied)
            let c = Controller(shell)
            c.session.activate()
            c.type(keys)
            if layout == .pinyin { c.type(" ") }
            c.press(Keys.enter)
            XCTAssertEqual(c.client.text, "閱心", "\(layout)")
        }
    }

    /// Without an engine or a folder every one of them is answered; nothing is held then.
    func testWithoutAListAddingIsAnswered() throws {
        let f = try files()
        let url = try write("ㄨˋ ㄐㄧˇ,戊己\n", in: f)
        for shell in [makeShell(TestLearning.directory(), resources: resources.appendingPathComponent("missing")), makeShell(nil)] {
            let a = Importing(shell)
            a.host.apply(.addUserWord(id: 1, reading: "ㄨˋ ㄐㄧˇ", word: "戊己"))
            XCTAssertEqual(a.last, UserWordsImportResult(.unavailable))
            XCTAssertEqual(a.preview(url), UserWordsImportResult(.unavailable))
            XCTAssertNil(a.host.userWordsStaged)
        }
    }

    func testAFileIsPreviewedAndAdded() throws {
        let f = try files(Self.three)
        let a = Importing(makeShell(f.dir))
        let url = try write("詞,讀音\n戊己,ㄨˋ ㄐㄧˇ\n甲乙,ㄐㄧㄚˇ ㄧˇ\n庚,ㄍㄥ\n# x\n庚辛,ㄍㄥ ㄒㄧㄣ\n", in: f)
        let first = try XCTUnwrap(a.preview(url))
        XCTAssertEqual([first.validNew, first.duplicate, first.invalid, first.overCap], [2, 1, 1, 0])
        XCTAssertEqual(first.errors, [UserWordsImportError(line: 4, reason: .word)])
        XCTAssertFalse(first.applied)
        XCTAssertEqual(f.text(f.main), Self.three, "a preview writes nothing")
        // Another way of reading it: a new token, and the old one names nothing any more.
        a.host.apply(.previewUserWordsImport(id: 2, token: try XCTUnwrap(first.token), format: .tsv, columns: .auto))
        XCTAssertEqual(a.last?.validNew, 0)
        a.host.apply(.previewUserWordsImport(id: 3, token: try XCTUnwrap(a.last?.token), format: .csv, columns: .wordFirst))
        let again = try XCTUnwrap(a.last)
        XCTAssertEqual(again.validNew, 2)
        XCTAssertNotEqual(again.token, first.token)
        for c in [.commitUserWordsImport(id: 4, token: first.token!), .previewUserWordsImport(id: 4, token: first.token!, format: .auto, columns: .auto)] as [SettingsCommand] {
            a.host.apply(c)
            XCTAssertEqual(a.last, UserWordsImportResult(.stale))
        }
        XCTAssertEqual(f.text(f.main), Self.three)
        let staged = try XCTUnwrap(a.host.userWordsStaged?.buffer)
        XCTAssertFalse(staged.isZero, "premise")
        let before = a.statuses
        a.host.apply(.commitUserWordsImport(id: 5, token: again.token!))
        XCTAssertEqual(a.last?.applied, true)
        XCTAssertNil(a.last?.token)
        XCTAssertEqual(a.statuses, before + 1, "the number of words on the page")
        XCTAssertEqual(f.text(f.main), Self.three + "ㄨˋ ㄐㄧˇ\t戊己\nㄍㄥ ㄒㄧㄣ\t庚辛\n")
        XCTAssertTrue(staged.isZero)
        XCTAssertNil(a.host.userWordsStaged)
        a.host.apply(.commitUserWordsImport(id: 6, token: again.token!))
        XCTAssertEqual(a.last, UserWordsImportResult(.stale), "once")
        XCTAssertEqual(a.results.map(\.id), [1, 2, 3, 4, 4, 5, 6])
    }

    func testAFileWithMoreWordsThanFitIsNotAdded() throws {
        let full = Self.header + (0..<4_999).map { "ㄘˊ ㄧ\t詞\(String(UnicodeScalar(0x4E00 + $0)!))\n" }.joined()
        let f = try files(full)
        let a = Importing(makeShell(f.dir))
        let r = try XCTUnwrap(a.preview(try write("ㄨˋ ㄐㄧˇ,戊己\nㄍㄥ ㄒㄧㄣ,庚辛\n", in: f)))
        XCTAssertEqual([r.validNew, r.overCap], [2, 1])
        // The window does not send this; the core refuses it all the same.
        a.host.apply(.commitUserWordsImport(id: 2, token: r.token!))
        XCTAssertEqual(a.last, UserWordsImportResult(.full))
        XCTAssertEqual(f.text(f.main), full)
    }

    func testAFileThatIsNotTextIsRefused() throws {
        let f = try files()
        let url = f.dir.appendingPathComponent("latin.csv")
        for bytes in [Data([0xFF, 0xFE, 0x41]), Data("ㄨˋ ㄐㄧˇ,戊\u{0}己".utf8)] {
            try bytes.write(to: url)
            let a = Importing(makeShell(f.dir))
            XCTAssertEqual(a.preview(url), UserWordsImportResult(.invalid))
            XCTAssertNil(a.host.userWordsStaged)
        }
    }

    /// One file at a time, and never beside the other import's panel or read.
    func testOnlyOnePanelIsUp() throws {
        let f = try files(Self.three)
        let url = try write("ㄨˋ ㄐㄧˇ,戊己\n", in: f)
        let a = Importing(makeShell(f.dir), holds: true)
        var schemes = 0
        a.host.onImportRequest = { schemes += 1 }
        a.host.apply(.pickUserWordsImport(id: 1))
        XCTAssertTrue(a.panel)
        for reading in [false, true] {
            if reading { a.choose(url) }
            a.host.apply(.pickUserWordsImport(id: 2))
            XCTAssertEqual(a.last, UserWordsImportResult(.busy), "reading \(reading)")
            a.host.apply(.importShuangpin)
            XCTAssertEqual(schemes, 0, "reading \(reading)")
        }
        a.release(UserWordsImporter.read(url))
        XCTAssertEqual(a.results.last?.id, 1, "the first one goes on")
        XCTAssertEqual(a.last?.validNew, 1)
        // The panel closed without a file.
        a.host.apply(.pickUserWordsImport(id: 3))
        XCTAssertNil(a.host.userWordsStaged, "another file is chosen")
        a.panel = false
        a.host.userWordsPanelCancelled()
        XCTAssertEqual(a.last, UserWordsImportResult(.cancelled))
        a.host.userWordsPanelCancelled()
        XCTAssertEqual(a.results.count, 4, "said once")
        // The other import's panel, its read, and an app that cannot open one now.
        a.host.setImportPanelOpen(true)
        a.host.apply(.pickUserWordsImport(id: 4))
        XCTAssertEqual(a.last, UserWordsImportResult(.busy))
        a.host.setImportPanelOpen(false)
        a.host.importShuangpinCustom(from: url)
        a.host.apply(.pickUserWordsImport(id: 5))
        XCTAssertEqual(a.last, UserWordsImportResult(.busy))
        a.host.cancelShuangpinImport()
        a.opens = false
        a.host.apply(.pickUserWordsImport(id: 6))
        XCTAssertEqual(a.last, UserWordsImportResult(.busy))
        a.opens = true
        a.host.apply(.pickUserWordsImport(id: 7))
        XCTAssertTrue(a.panel)
        XCTAssertEqual(a.results.count, 7, "and then it opens")
    }

    /// Cancelled, or the window gone: with the panel up, while the file is read, and with a preview held. Nothing is answered, and no byte stays.
    func testAFileThatIsGivenUpLeavesNothing() throws {
        let f = try files(Self.three)
        let url = try write("ㄨˋ ㄐㄧˇ,戊己\n", in: f)
        for giveUp in [{ $0.apply(.cancelUserWordsImport) }, { $0.disconnected() }] as [(SettingsHost) -> Void] {
            let a = Importing(makeShell(f.dir), holds: true)
            a.host.apply(.pickUserWordsImport(id: 1))
            giveUp(a.host)
            XCTAssertEqual(a.closed, 1, "the panel goes")
            a.host.readUserWordsImport(from: url)
            XCTAssertEqual(a.held.count, 0, "a late choice is not read")

            a.host.apply(.pickUserWordsImport(id: 2))
            a.choose(url)
            giveUp(a.host)
            guard case .ok(let inFlight) = UserWordsImporter.read(url) else { return XCTFail() }
            XCTAssertFalse(inFlight.isZero, "premise")
            a.release(.ok(inFlight))
            XCTAssertTrue(inFlight.isZero)
            XCTAssertNil(a.host.userWordsStaged)

            // The same with another file asked for meanwhile: the late one is not taken for it.
            a.host.apply(.pickUserWordsImport(id: 3))
            a.choose(url)
            giveUp(a.host)
            a.host.apply(.pickUserWordsImport(id: 4))
            guard case .ok(let late) = UserWordsImporter.read(url) else { return XCTFail() }
            a.release(.ok(late))
            XCTAssertTrue(late.isZero)
            XCTAssertEqual(a.results.count, 0, "nothing was answered")
            a.choose(url)
            a.release(UserWordsImporter.read(url))
            XCTAssertEqual(a.results.map(\.id), [4])

            let staged = try XCTUnwrap(a.host.userWordsStaged?.buffer), token = try XCTUnwrap(a.last?.token)
            XCTAssertFalse(staged.isZero, "premise")
            giveUp(a.host)
            XCTAssertTrue(staged.isZero)
            XCTAssertNil(a.host.userWordsStaged)
            a.host.apply(.commitUserWordsImport(id: 5, token: token))
            XCTAssertEqual(a.last, UserWordsImportResult(.stale))
            XCTAssertEqual(f.text(f.main), Self.three)
        }
        // Another file takes the place of the one held.
        let a = Importing(makeShell(f.dir))
        _ = a.preview(url)
        let staged = try XCTUnwrap(a.host.userWordsStaged?.buffer)
        a.host.apply(.pickUserWordsImport(id: 9))
        XCTAssertTrue(staged.isZero)
        // The host itself goes while a file is read.
        var gone: Importing? = Importing(makeShell(f.dir), holds: true)
        gone!.host.apply(.pickUserWordsImport(id: 1))
        gone!.choose(url)
        let done = gone!.held[0]
        gone = nil
        guard case .ok(let orphan) = UserWordsImporter.read(url) else { return XCTFail() }
        done(.ok(orphan))
        XCTAssertTrue(orphan.isZero)
    }

    /// The core refuses while something is composed where nothing may be learned; the file is then forgotten.
    func testNothingIsAddedDuringAPrivateComposition() throws {
        let f = try files(Self.three)
        let shell = makeShell(f.dir)
        let a = Importing(shell)
        let url = try write("ㄨˋ ㄐㄧˇ,戊己\n", in: f)
        let c = Controller(shell)
        c.session.activate()
        c.type("su3")
        XCTAssertNotNil(a.preview(url)?.token, "premise: an ordinary composition does not matter")
        c.press(Keys.esc)
        c.press(Keys.esc)
        // An app where nothing is learned.
        let hidden = Controller(shell, bundle: try XCTUnwrap(Shell.learningDenylist.first))
        hidden.session.activate()
        hidden.type("su3")
        XCTAssertEqual(a.preview(url), UserWordsImportResult(.notNow))
        XCTAssertNil(a.host.userWordsStaged)
        a.host.apply(.addUserWord(id: 2, reading: "ㄨˋ ㄐㄧˇ", word: "戊己"))
        XCTAssertEqual(a.last, UserWordsImportResult(.notNow))
        XCTAssertEqual(f.text(f.main), Self.three)
        XCTAssertFalse(hidden.client.marked.isEmpty, "the composition stays")
    }

    // MARK: reading the file

    func testOnlyAPlainFileOfTheRightSizeIsRead() throws {
        let f = try files()
        func code(_ url: URL) -> UserWordsImportCode? { if case .failed(let c) = UserWordsImporter.read(url) { c } else { nil } }
        func bytes(_ n: Int) throws -> URL {
            let url = f.dir.appendingPathComponent("\(n).txt")
            try Data(repeating: 0x61, count: n).write(to: url)
            return url
        }
        XCTAssertEqual(code(try bytes(0)), .unreadableFile)
        XCTAssertNil(code(try bytes(1)))
        let most = try bytes(1_048_576)
        guard case .ok(let all) = UserWordsImporter.read(most) else { return XCTFail() }
        XCTAssertEqual(all.withBytes { $0.count }, 1_048_576)
        XCTAssertTrue(all.withBytes { $0.allSatisfy { $0 == 0x61 } })
        all.wipe()
        XCTAssertTrue(all.isZero)
        XCTAssertEqual(all.count, 0)
        XCTAssertEqual(code(try bytes(1_048_577)), .tooLarge)
        XCTAssertEqual(code(f.dir), .unreadableFile, "a folder")
        XCTAssertEqual(code(f.dir.appendingPathComponent("none.csv")), .unreadableFile)
        let link = f.dir.appendingPathComponent("link.csv")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: most)
        XCTAssertEqual(code(link), .unreadableFile, "a link is not followed")
        let fifo = f.dir.appendingPathComponent("fifo.csv")
        XCTAssertEqual(mkfifo(fifo.path, 0o600), 0)
        let start = Date()
        XCTAssertEqual(code(fifo), .unreadableFile)
        XCTAssertLessThan(Date().timeIntervalSince(start), 5, "it did not wait for a writer")
    }

    /// The window over the real host: a file is chosen, looked at, read another way, given up, and chosen again.
    func testTheSheetImportsAFile() throws {
        let f = try files(Self.three)
        let words = sheet(f)
        let host = try XCTUnwrap(held.localHost)
        var url = try write("ㄨˋ ㄐㄧˇ,戊己\nㄍㄥ,庚辛\n", in: f)
        var choice: URL?
        host.onUserWordsImportRequest = { true }
        func choose() {
            words.pickImport()
            XCTAssertTrue(words.isPicking)
            if let choice { host.readUserWordsImport(from: choice) } else { host.userWordsPanelCancelled() }
            XCTAssertTrue(spin(timeout: 10) { !words.isPicking })
        }
        choose()
        XCTAssertNil(words.message)
        XCTAssertNil(words.preview)
        choice = url
        choose()
        XCTAssertEqual(words.preview?.errors.map(UserWordsText.rowError), ["第 2 行：注音不對，或和字數不同"])
        XCTAssertTrue(words.canConfirmImport)
        words.readImport(format: .csv, columns: .wordFirst)
        XCTAssertEqual(words.preview?.invalid, 2)
        XCTAssertFalse(words.canConfirmImport)
        words.cancelImport()
        XCTAssertNil(host.userWordsStaged)
        choose()
        words.confirmImport()
        XCTAssertEqual(words.message, "已匯入 1 個詞。")
        XCTAssertEqual(words.rows.map(\.word.word), ["戊己", "丙丁", "甲乙", "閱心"])
        XCTAssertEqual(held.userWordsSummary, "4 個")
        url = f.dir.appendingPathComponent("gone.csv")
        choice = url
        choose()
        XCTAssertEqual(words.message, "讀不了這個檔案。請選原本的檔案，不要選替身或連結，也不能是空的。")
    }
}
