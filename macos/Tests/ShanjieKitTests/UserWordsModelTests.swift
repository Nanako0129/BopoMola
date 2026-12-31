import AppKit
import XCTest
@testable import ShanjieSettingsKit

/// The sheet behind 自訂詞 (docs/spec/macos-shell.md §9.3, docs/spec/user-words.md): what each state shows, and what is asked of the input method in
/// which order. The input method here is the test, which answers by hand, late or not at all; `UserWordsSettingsTests` has the real one.
@MainActor
final class UserWordsModelTests: XCTestCase {
    /// The other end: it records the commands, and time passes when the test says so.
    private final class Far: SettingsBackend {
        var onEvent: ((SettingsEvent) -> Void)?
        private(set) var sent: [SettingsCommand] = []
        private var timers: [@MainActor () -> Void] = []
        private(set) var limits: [TimeInterval] = []
        lazy var model = SettingsModel(backend: self) { [unowned self] seconds, block in
            limits.append(seconds)
            timers.append(block)
        }
        var words: UserWordsModel { model.userWords }

        func send(_ command: SettingsCommand) { sent.append(command) }

        /// The commands since the last call.
        private var seen = 0
        func new() -> [SettingsCommand] {
            defer { seen = sent.count }
            return Array(sent[seen...])
        }

        /// Every timer so far runs out, those of answered requests too.
        func timePasses() {
            let due = timers
            timers = []
            for t in due { t() }
        }

        /// The number of the last `inspectReading`.
        var lookupID: Int { sent.reversed().lazy.compactMap { if case .inspectReading(let id, _, _) = $0 { id } else { nil } }.first ?? 0 }

        var lastID: Int {
            switch sent.last {
            case .listUserWords(let id, _), .removeUserWord(let id, _, _), .discardUnreadable(let id, _, _), .clearUserWords(let id),
                 .addUserWord(let id, _, _), .pickUserWordsImport(let id), .previewUserWordsImport(let id, _, _, _), .commitUserWordsImport(let id, _): id
            default: 0
            }
        }

        /// The page of `list` for the list request sent last.
        func page(_ list: UserWordsPage, file: StaticString = #filePath, line: UInt = #line) {
            guard case .listUserWords(let id, let offset) = sent.last else { return XCTFail("no list asked for", file: file, line: line) }
            page(list, id: id, offset: offset)
        }

        func page(_ list: UserWordsPage, id: Int, offset: UInt32) {
            var p = list
            p.words = Array(list.words.dropFirst(Int(offset)).prefix(SettingsWire.userWordsPage))
            model.apply(.userWords(id: id, offset: offset, page: p))
        }

        /// Every page of `list`, until no more is asked for.
        func answer(_ list: UserWordsPage, file: StaticString = #filePath, line: UInt = #line) {
            var asked: Int
            repeat {
                asked = sent.count
                page(list, file: file, line: line)
            } while sent.count > asked && isList
        }
        private var isList: Bool { if case .listUserWords = sent.last { true } else { false } }

        /// The answer to the last command that adds words.
        func answer(_ r: UserWordsImportResult) { model.apply(.userWordsImportResult(id: lastID, r)) }

        func done(_ code: UserWordsCode) { model.apply(.userWordsDone(id: lastID, code: code)) }

        func status(_ info: UserWordsInfo) {
            var s = SettingsStatus()
            s.userWords = info
            model.apply(.status(s))
        }
    }

    private nonisolated static func word(_ s: String) -> UserWord { UserWord(reading: "ㄩㄝˋ ㄒㄧㄣ", word: s) }

    private func list(_ words: [UserWord], version: UInt64 = 1, state: UserWordsState = .usable, reason: UserWordsReason = .none,
                      lines: UInt32 = 0, corrupt: Bool = false) -> UserWordsPage {
        var p = UserWordsPage()
        p.words = words
        p.info = info(UInt32(words.count), version: version, state: state, reason: reason, lines: lines, corrupt: corrupt)
        return p
    }

    private func info(_ total: UInt32 = 0, version: UInt64 = 1, state: UserWordsState = .usable, reason: UserWordsReason = .none,
                      lines: UInt32 = 0, corrupt: Bool = false) -> UserWordsInfo {
        var i = UserWordsInfo()
        i.version = UserWordsVersion(version)
        i.state = state
        i.reason = reason
        i.total = total
        i.unreadable = lines
        i.hasCorrupt = corrupt
        return i
    }

    private let abc = ["甲甲", "乙乙", "丙丙", "丁丁"].map(UserWordsModelTests.word)
    private func many(_ n: Int) -> [UserWord] { (0..<n).map { Self.word("詞" + String(UnicodeScalar(0x4E00 + $0)!)) } }

    /// A sheet that shows `list`.
    private func opened(_ list: UserWordsPage) -> Far {
        let far = Far()
        far.words.open()
        far.answer(list)
        XCTAssertEqual(far.words.list, list, "premise")
        _ = far.new()
        return far
    }

    /// The focus on the row of `word`.
    private func on(_ word: UserWord) -> UserWordsModel.Focus { .row(UserWordsModel.Row(index: 0, word: word).id) }

    private func texts(_ far: Far) -> [String] { far.words.rows.map(\.word.word) }

    // MARK: the texts

    func testTheFixedTexts() {
        typealias T = UserWordsText
        XCTAssertEqual([T.title, T.manage, T.loading, T.search, T.remove("閱心"), T.unfinished, T.empty, T.noMatch, T.clear, T.close],
                       ["自訂詞", "管理…", "讀取中…", "搜尋詞或注音", "移除 閱心", "還沒移除完，請再按一次移除", "清單是空的。", "找不到符合的詞。",
                        "清除自訂詞…", "完成"])
        XCTAssertEqual(T.removeInfo, "移除一個詞，也會忘掉選字記憶裡學到的這個詞。選字記憶還記著你改選的字前面一兩個字，那裡可能留著它；要全部清掉，請再清除選字記憶。")
        XCTAssertEqual([T.marking, T.markingNote, T.markingGreyed],
                       ["圈選加詞", "組字時按住 Shift 用 ← → 圈選 2 到 8 個字，再按 Return 加進自訂詞。適用標準與倚天排列。", "雙拼與漢語拼音不使用此設定。"])
        XCTAssertEqual(MenuText.userWords, "自訂詞…")
        // The menu and the settings window show this one constant.
        XCTAssertEqual(MenuText.excludeBackup, "不要備份選字記憶與自訂詞")
    }

    /// The table of docs/spec/user-words.md, row by row: state, reason, words, lines not used, old file; then what stands beside the name, the notices in
    /// order with their buttons, and whether 移除 and 清除自訂詞… can be pressed.
    func testWhatEachStateShows() {
        typealias Shown = (text: String, button: String?)
        func check(_ i: UserWordsInfo, _ summary: String, _ notices: [Shown], remove: Bool, clear: Bool, line: UInt = #line) {
            let d = UserWordsDisplay(i)
            XCTAssertEqual(d.summary, summary, "\(i)", line: line)
            XCTAssertEqual(d.notices.map(\.text), notices.map(\.text), "\(i)", line: line)
            XCTAssertEqual(d.notices.map { $0.button?.title }, notices.map(\.button), "\(i)", line: line)
            XCTAssertEqual(d.canRemove, remove, "\(i)", line: line)
            XCTAssertEqual(d.canClear, clear, "\(i)", line: line)
        }
        let lines = "有 2 行沒有使用。", old = "之前的檔案壞了，已改名成 userwords.tsv.corrupt 留著，裡面的詞沒有載入。"
        for n in [0, 3, 5_000] as [UInt32] {
            check(info(n), "\(n) 個", [], remove: true, clear: true)
            check(info(n, lines: 2), "\(n) 個", [(lines, "刪除這些行…")], remove: true, clear: true)
            check(info(n, corrupt: true), "\(n) 個，有檔案壞了", [(old, "刪除舊檔案…")], remove: true, clear: true)
            check(info(n, lines: 2, corrupt: true), "\(n) 個，有檔案壞了", [(lines, "刪除這些行…"), (old, "刪除舊檔案…")], remove: true, clear: true)
        }
        check(UserWordsInfo(), "無法使用", [("自訂詞現在無法使用。", nil)], remove: false, clear: false)

        let why: [(UserWordsReason, String)] = [
            (.notAFile, "自訂詞的檔案不是一般檔案，善解不讀也不寫。"),
            (.otherAccount, "自訂詞的檔案屬於另一個帳號，善解不讀也不寫，也刪不掉。要先把那個檔案移走。"),
            (.newer, "自訂詞是較新版本的善解存的，這個版本讀不了。更新善解後就能用。"),
            (.io, "讀寫自訂詞的檔案時失敗。請檢查磁碟空間與資料夾權限。"),
        ]
        for (reason, text) in why {
            for (n, summary) in [(0, "無法使用"), (3, "3 個，檔案有問題")] as [(UInt32, String)] {
                let clear = reason != .otherAccount
                func bad(_ l: UInt32, _ c: Bool) -> UserWordsInfo { info(n, state: .unavailable, reason: reason, lines: l, corrupt: c) }
                check(bad(0, false), summary, [(text, "重試")], remove: false, clear: clear)
                check(bad(2, false), summary, [(text, "重試"), (lines, nil)], remove: false, clear: clear)
                check(bad(0, true), summary, [(text, "重試"), (old, nil)], remove: false, clear: clear)
                check(bad(2, true), summary, [(text, "重試"), (lines, nil), (old, nil)], remove: false, clear: clear)
            }
        }
        check(info(state: .unavailable, reason: .brokenTwice, corrupt: true), "無法使用",
              [("自訂詞的檔案壞了，而且還留著一份更早壞掉的檔案。刪除更早的那份，就能重新開始。", "刪除更早的那份…")], remove: false, clear: true)

        let first = "自訂詞的檔案在使用中壞了。"
        let once = "自訂詞的檔案在使用中壞了。下面的詞現在還能用，但不能移除。善解重新啟動，或換鍵盤排列、詞包之後，壞掉的檔案會改名留著，清單會是空的；需要的詞請先記下來。"
        let twice = "自訂詞的檔案在使用中壞了。下面的詞現在還能用，但不能移除。善解重新啟動，或換鍵盤排列、詞包之後，自訂詞會無法使用，要刪除更早壞掉的那份才能重新開始；需要的詞請先記下來。"
        for corrupt in [false, true] {
            func broke(_ n: UInt32, _ l: UInt32) -> UserWordsInfo { info(n, state: .unavailable, reason: .brokeInUse, lines: l, corrupt: corrupt) }
            check(broke(0, 0), "無法使用", [(first, "重試")], remove: false, clear: true)
            check(broke(0, 2), "無法使用", [(first, "重試"), (lines, nil)], remove: false, clear: true)
            check(broke(3, 0), "3 個，檔案有問題", [(corrupt ? twice : once, "重試")], remove: false, clear: true)
            check(broke(3, 2), "3 個，檔案有問題", [(corrupt ? twice : once, "重試"), (lines, nil)], remove: false, clear: true)
        }
    }

    /// Asks each question from the notice it belongs to and gives its title, message and button.
    func testWhatIsAskedBeforeSomethingIsDeleted() throws {
        func asked(_ l: UserWordsPage, _ press: (UserWordsModel) -> Void) throws -> [String] {
            let far = opened(l)
            press(far.words)
            let c = try XCTUnwrap(far.words.confirmation)
            XCTAssertTrue(far.new().isEmpty, "nothing is sent before the answer")
            far.words.cancelConfirmation()
            XCTAssertNil(far.words.confirmation)
            XCTAssertTrue(far.new().isEmpty)
            return [c.title, c.message, c.button]
        }
        XCTAssertEqual(UserWordsText.cancel, "取消")
        let clear = "會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。已經進 Time Machine 備份或本機快照的副本不受影響。"
        for reason in UserWordsReason.allCases where reason != .otherAccount {
            let l = list([], state: reason == .none ? .usable : .unavailable, reason: reason, corrupt: reason == .brokenTwice)
            XCTAssertEqual(try asked(l) { $0.clear() }, ["要清除自訂詞嗎？", (reason == .newer ? "這份是較新版本的善解存的。" : "") + clear, "清除"], "\(reason)")
        }
        let both = list(abc, lines: 12, corrupt: true)
        XCTAssertEqual(try asked(both) { $0.press($0.display!.notices[0].button!) },
                       ["要刪除沒有使用的 12 行嗎？", "它們可能是較新版本的善解寫的，也可能是超過 5,000 個上限的詞。刪除後無法復原。", "刪除"])
        XCTAssertEqual(try asked(both) { $0.press($0.display!.notices[1].button!) },
                       ["要刪除壞掉的舊檔案嗎？", "裡面可能還有以前加的詞，刪除後無法復原。", "刪除"])
        XCTAssertEqual(try asked(list([], state: .unavailable, reason: .brokenTwice, corrupt: true)) { $0.press($0.display!.notices[0].button!) },
                       ["要刪除更早壞掉的那份嗎？", "裡面可能還有以前加的詞，刪除後無法復原。", "刪除"])
        for l in [list([], state: .closed), list([], state: .unavailable, reason: .otherAccount)] {
            let far = opened(l)
            XCTAssertFalse(far.words.canClear)
            far.words.clear()
            XCTAssertNil(far.words.confirmation, "\(l.info)")
        }
    }

    func testWhatStandsInPlaceOfRows() {
        let far = Far()
        far.words.open()
        XCTAssertEqual(far.words.placeholder, "讀取中…")
        far.answer(list([]))
        XCTAssertEqual(far.words.placeholder, Self.howToAdd[.off])
        XCTAssertEqual(opened(list([], corrupt: true)).words.placeholder, "清單是空的。")
        XCTAssertEqual(opened(list([], state: .closed)).words.placeholder, "清單是空的。")
        let some = opened(list(abc))
        XCTAssertNil(some.words.placeholder)
        some.words.search = "無"
        XCTAssertEqual(some.words.placeholder, "找不到符合的詞。")
        some.words.close()
        XCTAssertNil(some.words.placeholder, "not loading while the sheet goes away")
    }

    /// With marking on, as the table of the empty list in docs/spec/user-words.md §6.3 has it, with Return for Enter; the others are macOS's own
    /// (docs/spec/macos-shell.md §9.3), as words are added right above this list.
    private static let howToAdd: [UserWordsModel.Marking: String] = [
        .on: "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；組字時也能按住 Shift 用 ← → 圈選，再按 Return 加入。",
        .off: "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。\n打開「圈選加詞」後，組字時也能圈選加入。",
        .notInThisLayout: "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案。",
    ]

    /// An empty list says how to add a word, as the settings are now; one with something to do about it does not.
    func testAnEmptyListSaysHowToAddAWord() throws {
        func spec(_ name: String) throws -> String { try String(contentsOf: TestData.repo.appendingPathComponent("docs/spec/\(name)"), encoding: .utf8) }
        let (shared, own) = (try spec("user-words.md"), try spec("macos-shell.md"))
        for (marking, text) in Self.howToAdd {
            if marking == .on {
                XCTAssertTrue(shared.contains("| \(text.replacingOccurrences(of: "Return", with: "Enter")) |"), text)
            } else {
                for line in text.split(separator: "\n") { XCTAssertTrue(own.contains("「\(line)」"), String(line)) }
            }
        }
        let far = opened(list([])), broken = opened(list([], corrupt: true))
        for (layout, enabled) in [(InputMode.standard, true), (.flypy, false), (.eten, true), (.pinyin, false)] {
            for on in [false, true] {
                var s = SettingsSnapshot()
                s.layout = layout
                s.userWordMarkingEnabled = enabled
                s.setBool(.userWordMarking, on)
                far.model.apply(.snapshot(s))
                XCTAssertEqual(far.words.placeholder, Self.howToAdd[!enabled ? .notInThisLayout : on ? .on : .off], "\(layout) \(on)")
                broken.model.apply(.snapshot(s))
                XCTAssertEqual(broken.words.placeholder, "清單是空的。")
            }
        }
        XCTAssertEqual(far.new(), [], "nothing is asked for again")
    }

    /// 自訂詞… of the menu: the page with the list open, also in a window that is open with the list or without.
    func testTheMenuOpensTheList() {
        let far = Far()
        far.model.apply(.showUserWords)
        XCTAssertEqual(far.model.requestedPage, .memory)
        XCTAssertTrue(far.words.isOpen)
        XCTAssertEqual(far.new(), [.listUserWords(id: far.lastID, offset: 0)])
        far.answer(list(abc))
        far.words.search = "甲"
        far.model.requestedPage = .about
        far.model.apply(.showUserWords)
        XCTAssertEqual(far.model.requestedPage, .memory)
        XCTAssertEqual(texts(far), ["甲甲"], "an open list stays as it is")
        XCTAssertEqual(far.new(), [])
        far.model.apply(.show(.memory))
        far.words.close()
        far.model.apply(.show(.memory))
        XCTAssertFalse(far.words.isOpen, "善解設定… does not open it")
        far.model.apply(.showUserWords)
        XCTAssertTrue(far.words.isOpen)
    }

    /// 自訂詞… of the menu while 完成 waits for a removal: the list was asked for again, so it stays.
    func testTheMenuKeepsAListThatIsAboutToClose() {
        for asked in [false, true] {
            let far = opened(list(abc))
            far.words.remove(far.words.rows[0])
            far.words.done()
            XCTAssertTrue(far.words.isOpen, "premise: it waits for the answer")
            if asked { far.model.apply(.showUserWords) }
            far.done(.done)
            far.answer(list(Array(abc.dropFirst()), version: 2))
            XCTAssertEqual(far.words.isOpen, asked)
            guard asked else { continue }
            XCTAssertEqual(texts(far), ["乙乙", "丙丙", "丁丁"])
            far.words.done()
            XCTAssertFalse(far.words.isOpen, "and 完成 closes it as ever")
        }
    }

    /// The page asks for no words, and never says 0 before the input method said so.
    func testTheTextBesideTheName() {
        let far = Far()
        XCTAssertEqual(far.model.userWordsSummary, "讀取中…")
        far.status(UserWordsInfo())
        XCTAssertEqual(far.model.userWordsSummary, "無法使用")
        far.status(info(12))
        XCTAssertEqual(far.model.userWordsSummary, "12 個")
        XCTAssertTrue(far.sent.isEmpty)
        far.words.open()
        far.timePasses()
        XCTAssertEqual(far.model.userWordsSummary, "讀不到")
        far.words.close()
        XCTAssertEqual(far.model.userWordsSummary, "讀不到")
        far.status(info(12))
        XCTAssertEqual(far.model.userWordsSummary, "12 個")
    }

    // MARK: the list

    func testTheListIsFetchedPageByPage() {
        let far = Far(), words = many(600), l = list(words)
        far.words.open()
        XCTAssertEqual(far.new(), [.listUserWords(id: 1, offset: 0)])
        far.page(l)
        XCTAssertEqual(far.new(), [.listUserWords(id: 1, offset: 256)])
        XCTAssertNil(far.words.list, "no part of a list is shown")
        far.page(l)
        XCTAssertEqual(far.new(), [.listUserWords(id: 1, offset: 512)])
        far.page(l)
        XCTAssertEqual(far.new(), [])
        XCTAssertEqual(far.words.list, l)
        XCTAssertEqual(Set(far.limits), [5])
        far.timePasses()
        XCTAssertEqual(far.words.list, l, "the time of an answered request does nothing")
        XCTAssertFalse(far.words.unreachable)
    }

    /// The most a file can have is 20 pages; an input method that never comes to an end is not followed.
    func testTheListHasAnEnd() {
        XCTAssertEqual(opened(list(many(5_000))).words.rows.count, 5_000)
        let far = Far()
        far.words.open()
        far.answer(list(many(5_121)))
        XCTAssertEqual(far.new().count, 20)
        XCTAssertTrue(far.words.unreachable)
        // Fewer words than it says.
        let short = Far()
        short.words.open()
        var l = list(many(10))
        l.info.total = 11
        short.answer(l)
        XCTAssertEqual(short.new().count, 2)
        XCTAssertTrue(short.words.unreachable)
    }

    func testAListThatChangesBetweenPagesIsFetchedAgain() {
        let far = Far()
        far.words.open()
        far.page(list(many(300), version: 1))
        _ = far.new()
        let later = list(many(400), version: 2)
        far.page(later)
        XCTAssertEqual(far.new(), [.listUserWords(id: 2, offset: 0)], "from its beginning, under a new id")
        far.answer(later)
        XCTAssertEqual(far.words.list, later)

        let never = Far()
        never.words.open()
        for v in 0..<3 as Range<UInt64> {
            never.page(list(many(300), version: 2 * v))
            XCTAssertFalse(never.words.unreachable)
            never.page(list(many(300), version: 2 * v + 1))
        }
        XCTAssertTrue(never.words.unreachable, "three times in a row")
        XCTAssertEqual(never.words.display?.notices.map(\.text), ["讀不到自訂詞。"])
        XCTAssertEqual(never.words.display?.notices.map { $0.button?.title }, ["重試"])
        XCTAssertNil(never.words.placeholder)
        XCTAssertEqual(never.new().count, 6)
        never.words.press(.reload)
        XCTAssertEqual(never.words.placeholder, "讀取中…")
        never.answer(later)
        XCTAssertEqual(never.words.list, later)
    }

    /// Why a file is not available can change without the version (docs/spec/user-words.md): what the last page says holds.
    func testTheLastPageSaysHowTheFileIs() {
        let far = Far()
        far.words.open()
        far.page(list(many(300)))
        far.page(list(many(300), state: .unavailable, reason: .brokeInUse))
        XCTAssertEqual(far.words.list?.info.reason, .brokeInUse)
        XCTAssertEqual(far.words.rows.count, 300)
    }

    /// Two requests for a list of the same version, both for its beginning: the pages of one are never taken for the other's.
    func testOnlyThePageThatWasAskedForIsTaken() {
        let far = Far(), l = list(many(300))
        far.words.open()
        far.words.close()
        far.words.open()
        XCTAssertEqual(far.new(), [.listUserWords(id: 1, offset: 0), .listUserWords(id: 2, offset: 0)])
        far.page(l, id: 1, offset: 0)
        XCTAssertEqual(far.new(), [], "a page of the request before")
        far.page(l, id: 2, offset: 256)
        XCTAssertEqual(far.new(), [], "a page of another offset")
        far.page(l, id: 2, offset: 0)
        XCTAssertEqual(far.new(), [.listUserWords(id: 2, offset: 256)])
        far.page(l, id: 2, offset: 0)
        XCTAssertEqual(far.new(), [], "the first page once more")
        XCTAssertNil(far.words.list)
        far.model.apply(.userWordsDone(id: 2, code: .done))
        XCTAssertEqual(far.new(), [], "no change was asked for")
        far.page(l, id: 2, offset: 256)
        XCTAssertEqual(far.words.list, l)
        far.page(l, id: 2, offset: 256)
        XCTAssertEqual(far.words.list, l)
    }

    func testNothingIsKeptAfterTheSheet() {
        let far = opened(list(abc, lines: 1))
        far.words.search = "甲"
        far.words.press(.deleteLines)
        far.words.accept(far.words.confirmation!)
        far.done(.failed)
        far.answer(list(abc, lines: 1))
        XCTAssertNotNil(far.words.message)
        far.words.press(.deleteLines)
        far.words.close()
        XCTAssertNil(far.words.list)
        XCTAssertNil(far.words.message)
        XCTAssertNil(far.words.confirmation)
        XCTAssertEqual(far.words.search, "")
        XCTAssertTrue(far.words.rows.isEmpty)
        // What is still on its way is not taken either: a page, and the answer to a change.
        far.words.open()
        let id = far.lastID
        far.words.close()
        far.page(list(abc), id: id, offset: 0)
        XCTAssertNil(far.words.list)
        far.words.open()
        far.answer(list(abc))
        far.words.remove(far.words.rows[0])
        far.words.close()
        _ = far.new()
        far.done(.done)
        far.timePasses()
        XCTAssertEqual(far.new(), [])
        XCTAssertNil(far.words.list)
        XCTAssertFalse(far.words.isChanging)
    }

    func testAnInputMethodWithoutAnEngineSaysSo() {
        let far = Far()
        far.words.open()
        far.page(UserWordsPage())
        XCTAssertEqual(far.words.display?.notices.map(\.text), ["自訂詞現在無法使用。"])
        XCTAssertFalse(far.words.canClear)
    }

    /// No list within the limit: said, with a button; the clear can still be pressed, its answer decides.
    func testAListThatDoesNotComeIsGivenUp() {
        let far = Far()
        far.words.open()
        far.timePasses()
        XCTAssertTrue(far.words.unreachable)
        XCTAssertEqual(far.words.display?.notices, [.init("讀不到自訂詞。", .reload)])
        XCTAssertTrue(far.words.canClear)
        _ = far.new()
        far.page(list(abc), id: 1, offset: 0)
        XCTAssertNil(far.words.list, "too late")
        far.words.press(.reload)
        XCTAssertEqual(far.new(), [.listUserWords(id: 2, offset: 0)])
        far.answer(list(abc))
        XCTAssertEqual(texts(far), ["甲甲", "乙乙", "丙丙", "丁丁"])
        XCTAssertFalse(far.words.unreachable)
    }

    // MARK: the front

    /// The status, asked for when the window or the sheet comes to the front: the list is fetched again only when something is different, and not only
    /// its version.
    func testComingToTheFrontFetchesAChangedList() {
        let now = list(abc, version: 7, state: .unavailable, reason: .io, lines: 1)
        for other in [info(4, version: 8, state: .unavailable, reason: .io, lines: 1), info(4, version: 7, lines: 1),
                      info(4, version: 7, state: .unavailable, reason: .newer, lines: 1), info(4, version: 7, state: .unavailable, reason: .io, lines: 2),
                      info(4, version: 7, state: .unavailable, reason: .io, lines: 1, corrupt: true)] {
            let far = opened(now)
            far.words.search = "乙"
            far.model.refreshExternal()
            XCTAssertEqual(far.new(), [.refreshExternal])
            far.status(now.info)
            XCTAssertEqual(far.new(), [], "the same")
            far.status(other)
            XCTAssertEqual(far.new(), [.listUserWords(id: 2, offset: 0)], "\(other)")
            XCTAssertEqual(texts(far), ["乙乙"], "the list and the search stay meanwhile")
            // The first page of this list is as new as any status before it.
            far.status(now.info)
            XCTAssertEqual(far.new(), [])
            var l = now
            l.info = other
            far.answer(l)
            XCTAssertEqual(texts(far), ["乙乙"])
            XCTAssertEqual(far.words.list?.info, other)
        }
        let closed = Far()
        closed.status(info(3))
        XCTAssertEqual(closed.new(), [], "no sheet, no list")
    }

    func testAStatusBetweenTwoPagesStartsTheListAgain() {
        let far = Far(), l = list(many(300))
        far.words.open()
        far.page(l)
        far.status(l.info)
        _ = far.new()
        far.status(info(300, state: .unavailable, reason: .io))
        XCTAssertEqual(far.new(), [.listUserWords(id: 2, offset: 0)])
        far.page(l, id: 1, offset: 256)
        XCTAssertNil(far.words.list, "the rest of the list before")
    }

    /// While a change has no answer yet, a status changes nothing: the id that is waited for stays, and the list is fetched after the answer.
    func testAStatusWaitsForTheAnswerToAChange() {
        let far = opened(list(abc, version: 1))
        far.words.remove(far.words.rows[0])
        XCTAssertEqual(far.new(), [.removeUserWord(id: 2, version: UserWordsVersion(1), index: 0)])
        far.status(info(9, version: 5))
        XCTAssertEqual(far.new(), [])
        far.model.apply(.userWordsDone(id: 2, code: .failed))
        XCTAssertEqual(far.new(), [.listUserWords(id: 3, offset: 0)])
        far.answer(list(abc, version: 5))
        XCTAssertEqual(far.words.message, "沒有移除，請再試一次。", "the answer was taken")
    }

    func testTheAnswerToAnotherChangeIsNotTaken() {
        let far = opened(list(abc))
        far.words.remove(far.words.rows[0])
        _ = far.new()
        far.model.apply(.userWordsDone(id: 1, code: .done))
        far.model.apply(.userWordsDone(id: 3, code: .done))
        XCTAssertEqual(far.new(), [])
        XCTAssertFalse(far.words.canRemove(far.words.rows[0]))
    }

    // MARK: removals

    /// Pressed one after the other: sent one at a time, each with the list and the place of its moment.
    func testRemovalsPressedTogetherTakeTheRightWords() {
        let far = opened(list(abc, version: 1))
        let rows = far.words.rows
        var focus: [UserWordsModel.Focus] = []
        let sink = far.words.focus.sink { focus.append($0) }
        defer { sink.cancel() }
        far.words.remove(rows[0])
        far.words.remove(rows[0])
        far.words.remove(rows[2])
        far.words.remove(rows[2])
        XCTAssertEqual(rows.map(far.words.canRemove), [false, true, false, true])
        XCTAssertFalse(far.words.canClear, "clearing waits for them")
        XCTAssertEqual(far.new(), [.removeUserWord(id: 2, version: UserWordsVersion(1), index: 0)])
        far.done(.done)
        far.answer(list([abc[1], abc[2], abc[3]], version: 2))
        XCTAssertEqual(far.new(), [.listUserWords(id: 3, offset: 0), .removeUserWord(id: 4, version: UserWordsVersion(2), index: 1)])
        XCTAssertEqual(focus, [], "not while another one is on its way")
        far.done(.done)
        far.answer(list([abc[1], abc[3]], version: 3))
        XCTAssertEqual(far.new(), [.listUserWords(id: 5, offset: 0)])
        XCTAssertEqual(texts(far), ["乙乙", "丁丁"])
        XCTAssertNil(far.words.message, "a removal that worked says nothing")
        XCTAssertEqual(focus, [on(abc[3])])
        XCTAssertTrue(far.words.canClear)
    }

    /// `index` is the place in the whole list, not among the rows a search leaves.
    func testARemovalAfterASearchTakesTheWordShown() {
        let far = opened(list(abc))
        far.words.search = "丙"
        far.words.remove(far.words.rows[0])
        XCTAssertEqual(far.new(), [.removeUserWord(id: 2, version: UserWordsVersion(1), index: 2)])
    }

    /// Words and readings are looked for as they are written: two spellings of one character are two words, and each is removed by its own place.
    func testWordsAreToldApartByTheirBytes() {
        let two = [Self.word("\u{795E}明"), Self.word("\u{FA19}明"), UserWord(reading: "ㄕㄣˊ ㄇㄧㄥˊ", word: "丙丙")]
        XCTAssertEqual(two[0].word, two[1].word, "premise")
        let far = opened(list(two))
        far.words.search = "\u{FA19}"
        XCTAssertEqual(far.words.rows.map(\.index), [1])
        far.words.search = "ㄇㄧㄥ"
        XCTAssertEqual(far.words.rows.map(\.index), [2])
        far.words.search = ""
        far.words.remove(far.words.rows[1])
        XCTAssertEqual(far.new(), [.removeUserWord(id: 2, version: UserWordsVersion(1), index: 1)])
        XCTAssertTrue(far.words.canRemove(far.words.rows[0]))
    }

    /// The list changed under it (code 8): once more if the word is still there, then said.
    func testARemovalFromAnOlderListIsSentOnceMore() {
        let far = opened(list(abc, version: 1))
        far.words.remove(far.words.rows[1])
        far.done(.changed)
        _ = far.new()
        far.answer(list([Self.word("新新")] + abc, version: 2))
        XCTAssertEqual(far.new(), [.removeUserWord(id: 4, version: UserWordsVersion(2), index: 2)])
        far.done(.changed)
        far.answer(list(abc, version: 3))
        XCTAssertEqual(far.new(), [.listUserWords(id: 5, offset: 0)], "not a third time")
        XCTAssertEqual(far.words.message, "清單剛剛變了，已重新讀取，請再按一次。")
        XCTAssertTrue(far.words.canRemove(far.words.rows[1]))

        // Another word pressed meanwhile gets its own two tries.
        far.words.remove(far.words.rows[0])
        XCTAssertNil(far.words.message)
        far.done(.changed)
        _ = far.new()
        far.answer(list(abc, version: 4))
        XCTAssertEqual(far.new(), [.removeUserWord(id: 8, version: UserWordsVersion(4), index: 0)])

        let gone = opened(list(abc, version: 1))
        gone.words.remove(gone.words.rows[1])
        gone.done(.changed)
        gone.answer(list([abc[0]], version: 2))
        XCTAssertEqual(gone.new(), [.removeUserWord(id: 2, version: UserWordsVersion(1), index: 1), .listUserWords(id: 3, offset: 0)], "gone already")
        XCTAssertNil(gone.words.message)
    }

    /// A word that waited and is no longer there is passed over.
    func testAWordThatIsGoneIsNotSent() {
        let far = opened(list(abc, version: 1))
        for i in [0, 1, 2] { far.words.remove(far.words.rows[i]) }
        far.done(.done)
        _ = far.new()
        far.answer(list([abc[2]], version: 2))
        XCTAssertEqual(far.new(), [.removeUserWord(id: 4, version: UserWordsVersion(2), index: 0)])
    }

    func testARemovalThatDidNotWork() {
        let cases: [(UserWordsCode?, Bool, String?)] = [
            (.failed, true, "沒有移除，請再試一次。"), (.unavailable, true, "沒有移除，自訂詞的檔案現在不能用。"),
            // No answer: the list says.
            (nil, true, "沒有移除，請再試一次。"), (nil, false, nil),
        ]
        for (code, still, message) in cases {
            let far = opened(list(abc))
            var focus: [UserWordsModel.Focus] = []
            let sink = far.words.focus.sink { focus.append($0) }
            defer { sink.cancel() }
            far.words.remove(far.words.rows[1])
            XCTAssertNotNil(far.new().first)
            if let code { far.done(code) } else { far.timePasses() }
            XCTAssertEqual(far.new(), [.listUserWords(id: 3, offset: 0)], "never sent again without looking")
            far.answer(list(still ? abc : [abc[0], abc[2]], version: 2, state: code == .unavailable ? .unavailable : .usable,
                            reason: code == .unavailable ? .brokeInUse : .none))
            XCTAssertEqual(far.words.message, message)
            XCTAssertEqual(far.new(), [])
            XCTAssertEqual(focus, [on(abc[still ? 1 : 2])])
        }
    }

    /// The words before it can go or come elsewhere meanwhile: the focus goes to the word after it, or to itself, and not to a place.
    func testTheFocusFollowsTheWordsWhenTheListChangesElsewhere() {
        var marked = abc[1]
        marked.unfinished = true
        let new = Self.word("新新")
        let cases: [(UserWordsCode, [UserWord], UserWord)] = [
            (.done, [abc[2], abc[3]], abc[2]), (.done, [new, abc[0], abc[2], abc[3]], abc[2]), (.done, [abc[0], abc[3]], abc[3]), (.done, [abc[0]], abc[0]),
            (.failed, [marked, abc[2], abc[3]], marked), (.failed, [new, abc[0], marked, abc[2], abc[3]], marked),
        ]
        for (code, after, to) in cases {
            let far = opened(list(abc, version: 1))
            var focus: [UserWordsModel.Focus] = []
            let sink = far.words.focus.sink { focus.append($0) }
            defer { sink.cancel() }
            far.words.remove(far.words.rows[1])
            far.done(code)
            far.answer(list(after, version: 3))
            XCTAssertEqual(focus, [on(to)], "\(code), \(after.map(\.word))")
        }
    }

    /// Then no list either: the words that waited are not sent any more, and the next list tells which of them are still there. Nothing is said
    /// before that, because the first one may have been removed.
    func testRemovalsGivenUpWithoutAListAreSaid() {
        let again = "沒有移除，請再試一次。"
        // What is left, and what is said then.
        let cases: [([UserWord], String?)] = [
            ([abc[0], abc[2], abc[3]], again), (abc, again), ([abc[0], abc[1], abc[3]], again), ([abc[0], abc[3]], nil),
        ]
        for (left, message) in cases {
            for byHand in [false, true] {
                let far = opened(list(abc))
                far.words.remove(far.words.rows[1])
                far.words.remove(far.words.rows[2])
                far.timePasses()
                far.timePasses()
                XCTAssertTrue(far.words.unreachable)
                XCTAssertNil(far.words.message)
                XCTAssertTrue(far.words.canChange, "nothing waits")
                _ = far.new()
                if byHand { far.words.press(.reload) } else { far.status(info(UInt32(left.count), version: 2)) }
                far.answer(list(left, version: 2))
                XCTAssertEqual(far.new().count, 1, "only the list")
                XCTAssertEqual(far.words.message, message, "\(left.count)")
                // Said once.
                far.status(info(4, version: 3))
                far.words.remove(far.words.rows[0])
                far.answer(list(left, version: 3))
                XCTAssertNil(far.words.message)
            }
        }
        // Pressed while a list was on its way that never came.
        let far = opened(list(abc))
        far.status(info(4, version: 2))
        far.words.remove(far.words.rows[0])
        far.timePasses()
        XCTAssertTrue(far.words.unreachable)
        far.words.press(.reload)
        far.answer(list(abc, version: 2, state: .unavailable, reason: .io))
        XCTAssertEqual(far.words.message, "沒有移除，自訂詞的檔案現在不能用。")
    }

    /// A list that is not open, or cannot be read, has no words in it whatever the file has: that does not say that the word is gone.
    func testAnEmptyListThatCannotBeUsedIsNoProofOfARemoval() {
        for (state, reason) in [(UserWordsState.closed, UserWordsReason.none), (.unavailable, .io)] {
            for closing in [false, true] {
                for lateList in [false, true] {
                    let far = opened(list(abc))
                    far.words.remove(far.words.rows[0])
                    if closing { far.words.done() }
                    far.timePasses()
                    if lateList {
                        far.timePasses()
                        far.words.press(.reload)
                    }
                    far.answer(list([], version: 2, state: state, reason: reason))
                    XCTAssertEqual(far.words.message, "沒有移除，自訂詞的檔案現在不能用。", "\(state) \(closing) \(lateList)")
                    XCTAssertTrue(far.words.isOpen)
                }
            }
        }
    }

    func testTheFocusStaysWhereTheUserHasGone() {
        let far = opened(list(abc))
        far.words.remove(far.words.rows[0])
        XCTAssertFalse(far.words.holds(on(abc[0])), "its button is off")
        far.done(.done)
        far.answer(list([abc[1], abc[2]], version: 2))
        XCTAssertFalse(far.words.holds(on(abc[0])), "gone")
        XCTAssertFalse(far.words.holds(nil))
        XCTAssertTrue(far.words.holds(on(abc[1])) && far.words.holds(on(abc[2])) && far.words.holds(.search))
    }

    /// The file cannot be used any more: the words that waited are not sent, and that is said.
    func testRemovalsStopWhenTheFileCannotBeUsed() {
        let far = opened(list(abc))
        far.words.remove(far.words.rows[0])
        far.words.remove(far.words.rows[1])
        far.done(.done)
        _ = far.new()
        far.answer(list([abc[1], abc[2]], version: 2, state: .unavailable, reason: .brokeInUse))
        XCTAssertEqual(far.new(), [])
        XCTAssertEqual(far.words.message, "沒有移除，自訂詞的檔案現在不能用。")
        XCTAssertFalse(far.words.canRemove(far.words.rows[0]))
        far.words.remove(far.words.rows[0])
        XCTAssertEqual(far.new(), [])
    }

    func testTheKeyboardGoesToTheNextRow() {
        func after(_ i: Int, of words: [UserWord], search: String = "") -> UserWordsModel.Focus? {
            let far = opened(list(words))
            far.words.search = search
            var focus: UserWordsModel.Focus?
            let sink = far.words.focus.sink { focus = $0 }
            defer { sink.cancel() }
            let row = far.words.rows[i]
            far.words.remove(row)
            far.done(.done)
            far.answer(list(words.enumerated().filter { $0.offset != row.index }.map(\.element), version: 2))
            return focus
        }
        XCTAssertEqual(after(1, of: abc), on(abc[2]), "the next one")
        XCTAssertEqual(after(3, of: abc), on(abc[2]), "the one before")
        XCTAssertEqual(after(0, of: [abc[0]]), .search)
        let mixed = ["天甲", "地地", "天乙", "地地地", "天丙"].map(Self.word)
        XCTAssertEqual(after(1, of: mixed, search: "天"), on(mixed[4]), "among the rows shown")
        XCTAssertEqual(after(2, of: mixed, search: "天"), on(mixed[2]))
    }

    /// A row is its word, wherever it stands: a button held down while the list changes stays that word's, and removes it.
    func testARowIsItsWord() {
        let two = [Self.word("\u{795E}明"), Self.word("\u{FA19}明"), UserWord(reading: "ㄕㄣˊ ㄇㄧㄥˊ", word: "\u{795E}明")]
        let far = opened(list(two))
        let before = far.words.rows
        XCTAssertEqual(Set(before.map(\.id)).count, 3, "another spelling or another reading is another row")
        far.status(info(4, version: 2))
        far.answer(list([Self.word("新新")] + two, version: 2))
        XCTAssertEqual(far.words.rows.dropFirst().map(\.id), before.map(\.id))
        XCTAssertFalse(before.map(\.id).contains(far.words.rows[0].id))
        _ = far.new()
        far.words.remove(before[1])
        XCTAssertEqual(far.new(), [.removeUserWord(id: 3, version: UserWordsVersion(2), index: 2)], "its place now")
        // The word went away while the button was down.
        let gone = opened(list(abc))
        let row = gone.words.rows[1]
        gone.status(info(3, version: 2))
        gone.answer(list([abc[0], abc[2], abc[3]], version: 2))
        _ = gone.new()
        gone.words.remove(row)
        XCTAssertEqual(gone.new(), [])
        XCTAssertTrue(gone.words.canChange)
    }

    /// The second click of a double click, and a key held down, would take the word that came up to the place of the one before.
    func testOnlyAPressOfItsOwnRemoves() throws {
        func click(_ type: NSEvent.EventType, _ n: Int, at t: TimeInterval = 100) throws -> NSEvent {
            try XCTUnwrap(NSEvent.mouseEvent(with: type, location: .zero, modifierFlags: [], timestamp: t, windowNumber: 0, context: nil, eventNumber: 0, clickCount: n, pressure: 0))
        }
        func key(_ type: NSEvent.EventType, again: Bool, at t: TimeInterval = 100) throws -> NSEvent {
            try XCTUnwrap(NSEvent.keyEvent(with: type, location: .zero, modifierFlags: [], timestamp: t, windowNumber: 0, context: nil, characters: " ",
                                           charactersIgnoringModifiers: " ", isARepeat: again, keyCode: 49))
        }
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            XCTAssertFalse(isRepeatedPress(try click(type, 1), now: 100.01))
            for n in [2, 3] { XCTAssertTrue(isRepeatedPress(try click(type, n), now: 100.01)) }
        }
        XCTAssertFalse(isRepeatedPress(try key(.keyDown, again: false), now: 100.01))
        XCTAssertTrue(isRepeatedPress(try key(.keyDown, again: true), now: 100.01))
        XCTAssertFalse(isRepeatedPress(try key(.keyUp, again: false), now: 100.01))
        // VoiceOver: no event, one of another kind, or the last one there was, long ago.
        XCTAssertFalse(isRepeatedPress(nil))
        XCTAssertFalse(isRepeatedPress(try click(.mouseMoved, 0), now: 100.01))
        XCTAssertFalse(isRepeatedPress(try click(.leftMouseUp, 2), now: 103))
        XCTAssertFalse(isRepeatedPress(try key(.keyDown, again: true), now: 103))
        // A confirmation lay over the list: the second click lands on a row, and its count may start anew in the other window.
        let double = NSEvent.doubleClickInterval
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            XCTAssertTrue(isRepeatedPress(try click(type, 1), answered: 100 - double * 0.9, now: 100.01))
            XCTAssertFalse(isRepeatedPress(try click(type, 1), answered: 100 - double * 1.1, now: 100.01))
        }
        XCTAssertFalse(isRepeatedPress(try key(.keyDown, again: false), answered: 99.99, now: 100.01))
        for yes in [true, false] {
            let far = opened(list(abc, lines: 2))
            XCTAssertNil(far.words.answered)
            far.words.clear()
            let asked = try XCTUnwrap(far.words.confirmation)
            let before = ProcessInfo.processInfo.systemUptime
            if yes { far.words.accept(asked) }
            far.words.cancelConfirmation()
            let at = try XCTUnwrap(far.words.answered)
            XCTAssertTrue(at >= before && at <= ProcessInfo.processInfo.systemUptime)
            far.words.cancelConfirmation()
            XCTAssertEqual(far.words.answered, at, "answered once")
        }
        // The clock is the one of the events.
        XCTAssertTrue(isRepeatedPress(try click(.leftMouseUp, 2, at: ProcessInfo.processInfo.systemUptime)))
    }

    /// 完成 while removals wait: they are sent first, and a failure is still read.
    func testClosingWaitsForTheRemovals() {
        for fails in [false, true] {
            let far = opened(list(abc))
            far.words.remove(far.words.rows[0])
            far.words.remove(far.words.rows[1])
            far.words.done()
            XCTAssertTrue(far.words.isOpen)
            far.done(.done)
            far.answer(list([abc[1], abc[2]], version: 2))
            XCTAssertTrue(far.words.isOpen)
            far.done(fails ? .failed : .done)
            far.answer(list(fails ? [abc[1], abc[2]] : [abc[2]], version: 3))
            XCTAssertEqual(far.words.isOpen, fails)
            far.words.done()
            XCTAssertFalse(far.words.isOpen)
        }
    }

    /// A deletion that worked is no reason to stay, one that did not is.
    func testClosingAfterADeletionAndARemoval() {
        for code in [UserWordsCode.done, .failed] {
            let far = opened(list(abc, lines: 2))
            far.words.press(.deleteLines)
            far.words.accept(far.words.confirmation!)
            far.words.remove(far.words.rows[0])
            far.words.done()
            far.done(code)
            far.answer(list(abc, version: 2, lines: code == .done ? 0 : 2))
            XCTAssertTrue(far.words.isOpen, "the removal is on its way")
            XCTAssertEqual(far.words.message, code == .done ? "已刪除。" : "沒有刪掉，請再試一次。")
            far.done(.done)
            far.answer(list(Array(abc[1...]), version: 3))
            XCTAssertEqual(far.words.isOpen, code == .failed)
            far.words.done()
            XCTAssertFalse(far.words.isOpen)
        }
    }

    /// 完成 while a clear or a deletion has no answer: it closes once that worked, and stays for what did not.
    func testClosingWaitsForAChange() {
        let from = list(abc, lines: 1), clean = list([], version: 2)
        let cases: [(clear: Bool, UserWordsCode?, UserWordsPage?, stays: String?)] = [
            (true, .done, clean, nil), (true, .failed, from, "有檔案沒有刪掉，請再試一次。"), (true, nil, clean, nil), (true, nil, from, "不確定有沒有清掉，請再試一次。"),
            (false, .done, list(abc, version: 2), nil), (false, .changed, from, "清單剛剛變了，已重新讀取，請再確認一次。"), (false, nil, from, "不確定有沒有刪掉，已重新讀取清單。"),
        ]
        for (clear, code, then, stays) in cases {
            let far = opened(from)
            if clear { far.words.clear() } else { far.words.press(.deleteLines) }
            far.words.accept(far.words.confirmation!)
            far.words.done()
            XCTAssertTrue(far.words.isOpen)
            if let code { far.done(code) } else { far.timePasses() }
            XCTAssertTrue(far.words.isOpen)
            far.answer(then!)
            XCTAssertEqual(far.words.isOpen, stays != nil)
            XCTAssertEqual(far.words.message, stays)
            far.words.done()
            XCTAssertFalse(far.words.isOpen)
        }
        // No list after it: that is said, and the next press closes.
        let far = opened(from)
        far.words.press(.deleteLines)
        far.words.accept(far.words.confirmation!)
        far.words.done()
        far.timePasses()
        far.timePasses()
        XCTAssertTrue(far.words.isOpen)
        XCTAssertTrue(far.words.unreachable)
        far.words.done()
        XCTAssertFalse(far.words.isOpen)
    }

    /// The buttons are still on screen while the sheet goes away.
    func testTheButtonsOfAClosedSheetDoNothing() {
        let far = opened(list(abc, lines: 1))
        far.words.press(.deleteLines)
        let question = far.words.confirmation!, row = far.words.rows[0]
        far.words.close()
        for unreachable in [false, true] {
            if unreachable {
                far.words.open()
                far.timePasses()
                far.words.done()
                XCTAssertTrue(far.words.unreachable, "premise")
                _ = far.new()
            }
            XCTAssertFalse(far.words.isOpen)
            for b in [.reload, .retry, .deleteLines, .deleteOldFile, .deleteEarlierFile] as [UserWordsDisplay.Button] { far.words.press(b) }
            far.words.clear()
            far.words.accept(question)
            far.words.remove(row)
            XCTAssertFalse(far.words.canChange)
            XCTAssertNil(far.words.confirmation)
            XCTAssertNil(far.words.list)
            XCTAssertTrue(far.words.removing.isEmpty)
            XCTAssertEqual(far.new(), [])
        }
    }

    // MARK: clearing and deleting

    /// `then`: the list after the answer (`nil` in `code`: none came), `nil` when it does not come.
    private func message(_ from: UserWordsPage, _ kind: UserWordsDisplay.Button?, _ code: UserWordsCode?, then: UserWordsPage?) -> String? {
        let far = opened(from)
        if let kind { far.words.press(kind) } else { far.words.clear() }
        if let c = far.words.confirmation { far.words.accept(c) }
        XCTAssertEqual(far.new().count, 1)
        XCTAssertFalse(far.words.canChange)
        if let code { far.done(code) } else { far.timePasses() }
        XCTAssertEqual(far.new(), [.listUserWords(id: 3, offset: 0)], "the list is always fetched again, and nothing else sent")
        XCTAssertFalse(far.words.canChange)
        if let then { far.answer(then) } else { far.timePasses() }
        XCTAssertEqual(far.new(), [])
        XCTAssertTrue(far.words.canChange)
        return far.words.message
    }

    func testWhatIsSaidAfterAClear() {
        let from = list(abc), clean = list([], version: 2)
        XCTAssertEqual(message(from, nil, .done, then: clean), "已清除自訂詞。")
        XCTAssertEqual(message(from, nil, .failed, then: clean), "有檔案沒有刪掉，請再試一次。")
        XCTAssertEqual(message(from, nil, .unavailable, then: from), "有檔案沒有刪掉，請再試一次。")
        XCTAssertEqual(message(from, nil, nil, then: clean), "已清除自訂詞。")
        let unsure = "不確定有沒有清掉，請再試一次。"
        XCTAssertEqual(message(from, nil, nil, then: list([], version: 2, corrupt: true)), unsure)
        XCTAssertEqual(message(from, nil, nil, then: list([], version: 2, lines: 1)), unsure)
        XCTAssertEqual(message(from, nil, nil, then: list([], version: 2, state: .unavailable, reason: .io)), unsure)
        XCTAssertEqual(message(from, nil, nil, then: from), unsure)
        XCTAssertEqual(message(from, nil, nil, then: nil), unsure)
    }

    func testWhatIsSaidAfterADeletion() {
        let lines = list(abc, lines: 2), old = list(abc, corrupt: true), good = list(abc, version: 2)
        for (from, kind) in [(lines, .deleteLines), (old, .deleteOldFile)] as [(UserWordsPage, UserWordsDisplay.Button)] {
            XCTAssertEqual(message(from, kind, .done, then: good), "已刪除。")
            XCTAssertEqual(message(from, kind, .failed, then: from), "沒有刪掉，請再試一次。")
            XCTAssertEqual(message(from, kind, .unavailable, then: from), "沒有刪掉，自訂詞的檔案現在不能用。")
            XCTAssertEqual(message(from, kind, .changed, then: from), "清單剛剛變了，已重新讀取，請再確認一次。")
            XCTAssertEqual(message(from, kind, nil, then: good), "不確定有沒有刪掉，已重新讀取清單。")
            XCTAssertNil(message(from, kind, .changed, then: nil), "the list was not read again")
            XCTAssertNil(message(from, kind, nil, then: nil))
        }
        // Only when the file can be used now does the later one have its name (docs/spec/user-words.md).
        let twice = list([], state: .unavailable, reason: .brokenTwice, corrupt: true)
        XCTAssertEqual(message(twice, .deleteEarlierFile, .done, then: list([], version: 2, corrupt: true)), "已刪除更早的那份。後來壞掉的那份也改名留著，自訂詞可以用了。")
        XCTAssertEqual(message(twice, .deleteEarlierFile, .done, then: twice), "已刪除。")
    }

    func testWhatIsSentForEachButton() {
        let l = list([], version: 9, lines: 1, corrupt: true)
        for (kind, what) in [(.deleteLines, .lines), (.deleteOldFile, .oldFile), (.deleteEarlierFile, .oldFile)] as [(UserWordsDisplay.Button, UserWordsUnreadable)] {
            let far = opened(l)
            far.words.press(kind)
            far.words.accept(far.words.confirmation!)
            XCTAssertEqual(far.new(), [.discardUnreadable(id: 2, version: UserWordsVersion(9), what: what)])
        }
        let far = opened(l)
        far.words.clear()
        far.words.accept(far.words.confirmation!)
        XCTAssertEqual(far.new(), [.clearUserWords(id: 2)])
    }

    /// 重試 only has the file read again, and the list is fetched in both cases: the reason may be another one.
    func testTryingAgain() {
        let bad = list(abc, state: .unavailable, reason: .io)
        let far = opened(bad)
        far.words.press(.retry)
        XCTAssertNil(far.words.confirmation)
        XCTAssertEqual(far.new(), [.discardUnreadable(id: 2, version: UserWordsVersion(0), what: .lines)])
        XCTAssertNil(message(bad, .retry, .changed, then: list(abc, version: 2)))
        XCTAssertEqual(message(bad, .retry, .unavailable, then: list(abc, state: .unavailable, reason: .newer)), "還是不能用。")
        XCTAssertNil(message(bad, .retry, nil, then: bad))
        XCTAssertNil(message(bad, .retry, .unavailable, then: nil))
    }

    /// The user agreed to what the question said: a list fetched behind it changes neither the question nor what is sent.
    func testAQuestionIsAboutTheListItWasAskedFor() {
        let far = opened(list(abc, version: 1, lines: 2))
        far.words.press(.deleteLines)
        far.status(info(4, version: 2, lines: 5))
        far.answer(list(abc, version: 2, lines: 5))
        _ = far.new()
        XCTAssertEqual(far.words.confirmation?.title, "要刪除沒有使用的 2 行嗎？")
        far.words.accept(far.words.confirmation!)
        XCTAssertEqual(far.new(), [.discardUnreadable(id: 3, version: UserWordsVersion(1), what: .lines)])
        XCTAssertNil(far.words.confirmation)
        // Also while that list is still on its way, which is then given up.
        let late = opened(list(abc, version: 1, lines: 2))
        late.words.press(.deleteLines)
        late.status(info(4, version: 2, lines: 5))
        _ = late.new()
        late.words.accept(late.words.confirmation!)
        XCTAssertEqual(late.new(), [.discardUnreadable(id: 3, version: UserWordsVersion(1), what: .lines)])
        late.page(list(abc, version: 2), id: 2, offset: 0)
        XCTAssertEqual(late.new(), [])
        XCTAssertEqual(late.words.list?.info.unreadable, 2)
    }

    /// A question and 重試 wait for the removals.
    func testNothingElseIsAskedForWhileWordsAreRemoved() {
        let far = opened(list(abc, lines: 1, corrupt: true))
        far.words.remove(far.words.rows[0])
        _ = far.new()
        for b in [.deleteLines, .deleteOldFile, .retry] as [UserWordsDisplay.Button] { far.words.press(b) }
        far.words.clear()
        XCTAssertNil(far.words.confirmation)
        XCTAssertEqual(far.new(), [])
    }

    // MARK: adding one word

    private func result(new: UInt32 = 0, duplicate: UInt32 = 0, invalid: UInt32 = 0, overCap: UInt32 = 0, applied: Bool = false, token: UInt64? = nil,
                        errors: [UserWordsImportError] = []) -> UserWordsImportResult {
        var r = UserWordsImportResult(.done)
        r.validNew = new
        r.duplicate = duplicate
        r.invalid = invalid
        r.overCap = overCap
        r.applied = applied
        r.token = token.map { UserWordsImportToken($0) }
        r.errors = errors
        return r
    }

    /// A sheet where 加入 was pressed.
    private func adding(_ word: String = "閱心", _ reading: String = "ㄩㄝˋ ㄒㄧㄣ") -> Far {
        let far = opened(list(abc))
        far.words.newWord = word
        far.words.newReading = reading
        far.words.add()
        return far
    }

    func testAWordIsAddedAndTheListFetchedAgain() {
        let far = adding(" 閱心 ", "ㄩㄝˋ ㄒㄧㄣ ")
        XCTAssertEqual(far.new(), [.addUserWord(id: 2, reading: "ㄩㄝˋ ㄒㄧㄣ", word: "閱心")], "without the spaces around")
        XCTAssertFalse(far.words.canAdd || far.words.canImport || far.words.canClear, "one change at a time")
        far.words.add()
        XCTAssertEqual(far.new(), [])
        far.answer(result(new: 1, applied: true))
        XCTAssertEqual(far.new(), [.listUserWords(id: 3, offset: 0)])
        XCTAssertNil(far.words.message, "not before the list is here")
        let now = list([Self.word("閱心")] + abc, version: 2)
        far.answer(now)
        XCTAssertEqual(far.words.list, now)
        XCTAssertEqual(far.words.message, "已加入。")
        XCTAssertEqual([far.words.newWord, far.words.newReading], ["", ""])
        XCTAssertFalse(far.words.canAdd, "nothing typed")
        XCTAssertTrue(far.words.canImport)
    }

    /// Every answer: what is said, and whether what was typed stays to be corrected.
    func testWhatIsSaidAboutAWord() {
        func check(_ r: UserWordsImportResult?, _ text: String, kept: Bool = true, line: UInt = #line) {
            let far = adding()
            if let r { far.answer(r) } else { far.timePasses() }
            far.answer(list(abc))
            XCTAssertEqual(far.words.message, text, line: line)
            XCTAssertEqual(far.words.newWord, kept ? "閱心" : "", line: line)
            XCTAssertFalse(far.words.isChanging, line: line)
            // 完成 after it closes at once either way: nothing is out.
            far.words.done()
            XCTAssertFalse(far.words.isOpen, line: line)
        }
        let rules = "沒有加入。詞要是 2 到 8 個中文字，注音每個字一個音節，中間空一格。"
        check(result(new: 1, applied: true), "已加入。", kept: false)
        check(result(duplicate: 1), "這個詞已經在清單裡。", kept: false)
        check(result(), rules)  // a row like a comment or a heading: the core counts nothing
        for (reason, text) in [(.tooLong, "太長"), (.quotes, "引號不成對"), (.columns, "不是兩欄"), (.word, "詞不是 2 到 8 個中文字"),
                               (.reading, "注音不對，或和字數不同")] as [(UserWordsImportReason, String)] {
            check(result(invalid: 1, errors: [UserWordsImportError(line: 1, reason: reason)]), "沒有加入：\(text)。")
        }
        check(UserWordsImportResult(.invalid), rules)
        check(UserWordsImportResult(.failed), "沒有加入，寫檔失敗。請再試一次。")
        check(UserWordsImportResult(.internalError), "沒有加入，發生內部錯誤。")
        check(UserWordsImportResult(.notNow), "現在不能加入自訂詞。請先把正在打的字送出，再試一次。")
        check(UserWordsImportResult(.full), "沒有加入，放不下了。自訂詞最多 5,000 個，檔案最多 1 MiB。")
        check(UserWordsImportResult(.unavailable), "沒有加入，自訂詞的檔案現在不能用。")
        check(nil, "不確定有沒有加入，請看清單。")
    }

    /// The next word can be typed while the answer is on its way: only a field that is as it was sent is cleared.
    func testWhatIsTypedWhileAWordIsAddedStays() {
        let word = "戊己", reading = "ㄨˋ ㄐㄧˇ"
        for (type, left) in [({ _ in }, ["", ""]), ({ $0.newWord = word }, [word, ""]), ({ $0.newReading = reading }, ["", reading]),
                             ({ $0.newWord = word; $0.newReading = reading }, [word, reading]),
                             ({ $0.newWord = $0.newWord; $0.newReading = $0.newReading }, ["", ""]),  // a text field writes back what it has
                             ({ $0.newWord = ""; $0.newWord = "閱心" }, ["閱心", ""])] as [((UserWordsModel) -> Void, [String])] {
            // Before the answer, and between it and the list after it.
            for late in [false, true] {
                let far = adding()
                if !late { type(far.words) }
                far.answer(result(new: 1, applied: true))
                if late { type(far.words) }
                far.answer(list([Self.word("閱心")] + abc, version: 2))
                XCTAssertEqual([far.words.newWord, far.words.newReading], left, "late \(late)")
                XCTAssertEqual(far.words.message, "已加入。")
            }
        }
        // The next one counts from its own sending.
        let far = adding()
        far.words.newWord = word
        far.words.newReading = reading
        far.answer(result(new: 1, applied: true))
        far.answer(list(abc))
        far.words.add()
        far.answer(result(new: 1, applied: true))
        far.answer(list(abc))
        XCTAssertEqual([far.words.newWord, far.words.newReading], ["", ""])
    }

    /// A paste the connection does not carry: said here, and nothing is sent (the input method would close the connection, and the window with it).
    func testAPasteTheConnectionDoesNotCarryIsNotSent() {
        let ok = "ㄩㄝˋ ㄒㄧㄣ"
        for (word, reading) in [("閱\t心", ok), ("閱\n心", ok), ("閱\r心", ok), ("閱心\r\n", ok), ("閱\u{0}心", ok), (String(repeating: "心", count: 22), ok),
                                ("閱心", "ㄩㄝˋ\tㄒㄧㄣ"), ("閱心", "ㄩㄝˋ\nㄒㄧㄣ"), ("閱心", ok + "\r\n"), ("閱心", "\u{0}"), ("閱心", String(repeating: "ㄩ", count: 43)),
                                ("  ", ok), ("閱心", " ")] {
            let far = adding(word, reading)
            XCTAssertEqual(far.new(), [])
            XCTAssertEqual(far.words.message, "沒有加入。詞要是 2 到 8 個中文字，注音每個字一個音節，中間空一格。")
            XCTAssertEqual(far.words.newWord, word, "left to be corrected")
            XCTAssertTrue(far.words.canAdd)
        }
        // The longest that is carried.
        XCTAssertEqual(adding(String(repeating: "a", count: 64), String(repeating: "a", count: 128)).new().count, 1)
    }

    func testNothingIsAddedToAListThatCannotBeUsed() {
        for l in [list([], state: .closed), list(abc, state: .unavailable, reason: .io)] {
            let far = opened(l)
            far.words.newWord = "閱心"
            far.words.newReading = "ㄩㄝˋ ㄒㄧㄣ"
            XCTAssertFalse(far.words.canAdd || far.words.canImport)
            far.words.add()
            far.words.pickImport()
            XCTAssertEqual(far.new(), [])
        }
    }

    // MARK: adding those of a file

    /// A sheet that shows a preview with the token 7.
    private func previewing(_ r: UserWordsImportResult) -> Far {
        let far = opened(list(abc))
        far.words.pickImport()
        far.answer(r)
        XCTAssertEqual(far.words.preview, r, "premise")
        _ = far.new()
        return far
    }

    /// The user may take minutes in the file panel: no time runs out, and the list stays current behind it.
    func testChoosingAFileHasNoTimeLimit() {
        let far = opened(list(abc)), timers = far.limits.count
        far.words.pickImport()
        XCTAssertEqual(far.new(), [.pickUserWordsImport(id: 2)])
        XCTAssertEqual(far.limits.count, timers, "no timer")
        far.timePasses()
        XCTAssertTrue(far.words.isPicking)
        XCTAssertNil(far.words.message)
        XCTAssertFalse(far.words.canChange || far.words.canImport)
        far.words.pickImport()
        XCTAssertEqual(far.new(), [])
        far.status(info(3, version: 2))
        XCTAssertEqual(far.new(), [.listUserWords(id: 3, offset: 0)])
        far.answer(list(Array(abc.dropLast()), version: 2))
        XCTAssertTrue(far.words.isPicking)
        let r = result(new: 2, duplicate: 1, invalid: 1, token: 7, errors: [UserWordsImportError(line: 3, reason: .reading)])
        far.model.apply(.userWordsImportResult(id: 2, r))
        XCTAssertFalse(far.words.isPicking)
        XCTAssertEqual(far.words.preview, r)
        XCTAssertTrue(far.words.canConfirmImport)
    }

    /// Like every other change, a removal waits until the file is chosen and looked at.
    func testNoWordIsRemovedWhileAFileIsImported() {
        let far = opened(list(abc)), row = far.words.rows[0]
        XCTAssertTrue(far.words.canRemove(row), "premise")
        far.words.pickImport()
        _ = far.new()
        for preview in [false, true] {
            if preview { far.answer(result(new: 1, token: 7)) }
            XCTAssertFalse(far.words.canRemove(row), "preview \(preview)")
            far.words.remove(row)
            XCTAssertEqual(far.words.removing, [])
            XCTAssertEqual(far.new(), [])
        }
        far.words.cancelImport()
        XCTAssertEqual(far.new(), [.cancelUserWordsImport])
        XCTAssertTrue(far.words.canRemove(row))
        far.words.remove(row)
        XCTAssertEqual(far.new(), [.removeUserWord(id: 3, version: UserWordsVersion(1), index: 0)])
    }

    func testWhatIsSaidWhenThereIsNoPreview() {
        for (code, text) in [(.cancelled, nil), (.busy, "已經有一個檔案在選或在讀，請先完成那一個。"), (.tooLarge, "沒有匯入。檔案超過 1 MiB。"),
                             (.unreadableFile, "讀不了這個檔案。請選原本的檔案，不要選替身或連結，也不能是空的。"), (.invalid, "沒有匯入。檔案要是 UTF-8 的 CSV 或 TSV。"),
                             (.stale, "這個檔案已經放掉了，請重新選一次。"), (.failed, "沒有加入，寫檔失敗。請再試一次。"), (.internalError, "沒有加入，發生內部錯誤。"),
                             (.notNow, "現在不能加入自訂詞。請先把正在打的字送出，再試一次。"), (.full, "沒有加入，放不下了。自訂詞最多 5,000 個，檔案最多 1 MiB。"),
                             (.unavailable, "沒有加入，自訂詞的檔案現在不能用。")] as [(UserWordsImportCode, String?)] {
            let far = opened(list(abc))
            far.words.pickImport()
            far.answer(UserWordsImportResult(code))
            XCTAssertEqual(far.words.message, text)
            XCTAssertFalse(far.words.isPicking)
            XCTAssertNil(far.words.preview)
            XCTAssertTrue(far.words.canImport, "it can be tried again")
            XCTAssertEqual(far.new().count, 1, "the list is not fetched for it")
        }
    }

    func testAPreviewIsReadAnotherWayAndThenAdded() {
        let far = previewing(result(invalid: 3, token: 7))
        XCTAssertFalse(far.words.canConfirmImport, "nothing new")
        XCTAssertEqual(UserWordsText.importBlocked(far.words.preview!), "沒有可以新增的詞。")
        far.words.readImport(format: .auto, columns: .auto)
        XCTAssertEqual(far.new(), [], "the same way")
        far.words.readImport(format: .csv, columns: .wordFirst)
        XCTAssertEqual(far.new(), [.previewUserWordsImport(id: 3, token: UserWordsImportToken(7), format: .csv, columns: .wordFirst)])
        XCTAssertNotNil(far.words.preview, "the old one is still there")
        far.words.confirmImport()
        far.words.readImport(format: .tsv, columns: .auto)
        XCTAssertEqual(far.new(), [], "not before the answer")
        far.model.apply(.userWordsImportResult(id: 2, result(new: 9, token: 6)))
        XCTAssertEqual(far.words.preview?.token, UserWordsImportToken(7), "an answer to a request before")
        far.answer(result(new: 3, token: 8))
        far.timePasses()
        XCTAssertNil(far.words.message)
        far.words.confirmImport()
        XCTAssertEqual(far.new(), [.commitUserWordsImport(id: 4, token: UserWordsImportToken(8))])
        XCTAssertNil(far.words.preview)
        far.words.cancelImport()
        XCTAssertEqual(far.new(), [], "it is on its way")
        far.answer(result(new: 3, applied: true))
        far.answer(list(many(3) + abc, version: 2))
        XCTAssertEqual(far.words.message, "已匯入 3 個詞。")
        XCTAssertEqual(far.words.rows.count, 7)
        // The next file starts from the beginning.
        far.words.pickImport()
        XCTAssertEqual([far.words.format.rawValue, far.words.columns.rawValue], [0, 0])
    }

    func testAPreviewWithTooManyWordsCannotBeAdded() {
        let far = previewing(result(new: 10, overCap: 1, token: 7))
        XCTAssertFalse(far.words.canConfirmImport)
        far.words.confirmImport()
        XCTAssertEqual(far.new(), [])
        XCTAssertEqual(UserWordsText.importBlocked(far.words.preview!), "放不下全部的詞，最多 5,000 個。請先移除一些，或把檔案分小。")
        XCTAssertNil(UserWordsText.importBlocked(result(new: 1)))
    }

    func testWhatIsSaidAfterAnImport() {
        func check(_ r: UserWordsImportResult?, _ text: String, line: UInt = #line) {
            let far = previewing(result(new: 2, token: 7))
            far.words.confirmImport()
            if let r { far.answer(r) } else { far.timePasses() }
            XCTAssertEqual(far.new().count, 2, "the list is fetched whatever came of it", line: line)
            far.answer(list(abc))
            XCTAssertEqual(far.words.message, text, line: line)
            XCTAssertTrue(far.words.canImport, line: line)
        }
        check(result(new: 2, applied: true), "已匯入 2 個詞。")
        check(result(duplicate: 2), "沒有可以新增的詞。")
        check(UserWordsImportResult(.stale), "這個檔案已經放掉了，請重新選一次。")
        check(UserWordsImportResult(.full), "沒有加入，放不下了。自訂詞最多 5,000 個，檔案最多 1 MiB。")
        check(nil, "不確定有沒有匯入，請看清單。")
    }

    /// Cancelled by its button, with the sheet, or by a preview that does not come: the input method is told, once, and a late answer is not taken.
    func testAFileIsGivenUp() {
        let r = result(new: 1, token: 7)
        let picking = opened(list(abc))
        picking.words.cancelImport()
        XCTAssertEqual(picking.new(), [], "there is none")
        picking.words.pickImport()
        picking.words.cancelImport()
        picking.words.cancelImport()
        XCTAssertEqual(picking.new(), [.pickUserWordsImport(id: 2), .cancelUserWordsImport])
        picking.model.apply(.userWordsImportResult(id: 2, r))
        XCTAssertNil(picking.words.preview)
        XCTAssertTrue(picking.words.canImport)

        for close in [{ $0.close() }, { $0.done() }] as [(UserWordsModel) -> Void] {
            for far in [previewing(r), { let f = opened(list(abc)); f.words.pickImport(); _ = f.new(); return f }()] {
                close(far.words)
                XCTAssertFalse(far.words.isOpen)
                XCTAssertEqual(far.new(), [.cancelUserWordsImport])
                XCTAssertNil(far.words.preview)
                XCTAssertFalse(far.words.isPicking)
            }
        }

        let late = previewing(r)
        late.words.readImport(format: .tsv, columns: .auto)
        late.timePasses()
        XCTAssertEqual(late.new().last, .cancelUserWordsImport)
        XCTAssertNil(late.words.preview)
        XCTAssertEqual(late.words.message, "輸入法沒有回應，沒有匯入。請再試一次。")
        late.model.apply(.userWordsImportResult(id: 3, r))
        XCTAssertNil(late.words.preview)
    }

    func testWhatWasTypedGoesWithTheSheet() {
        let far = opened(list(abc))
        far.words.newWord = "閱心"
        far.words.newReading = "ㄩㄝˋ"
        far.words.close()
        XCTAssertEqual([far.words.newWord, far.words.newReading], ["", ""])
    }

    // MARK: the reading of a word

    /// The answer to the last command, which has to be about `query`; `nil`: nothing is known of it.
    private func read(_ far: Far, _ query: String, _ readings: [String]?, code: InspectCode = .done, file: StaticString = #filePath, line: UInt = #line) {
        guard case .inspectReading(let id, query, "") = far.sent.last else { return XCTFail("\(String(describing: far.sent.last))", file: file, line: line) }
        var r = InspectResult(code)
        r.groups = (readings ?? []).map { InspectGroup(reading: $0, candidates: [InspectCandidate(word: query, rank: 1, source: .base, base: -1, effective: -1)]) }
        far.model.apply(.inspectResult(id: id, r))
    }

    private func typed(_ word: String) -> Far {
        let far = opened(list(abc))
        far.words.newWord = word
        return far
    }

    func testTheReadingOfAWholeWordIsFilledIn() {
        let far = typed(" 銀行 ")
        XCTAssertEqual(far.limits.last, 0.18)
        XCTAssertEqual(far.new(), [], "a moment later")
        far.timePasses()
        // Of the readings of the word only one that has a syllable for each character.
        read(far, "銀行", ["ㄧㄣˊ", "ㄧㄣˊ ㄏㄤˊ", "ㄧㄣˊ ㄒㄧㄥˊ"])
        XCTAssertEqual(far.words.newReading, "ㄧㄣˊ ㄏㄤˊ")
        XCTAssertFalse(far.words.readingEditedByUser)
        XCTAssertTrue(far.words.canAdd)
        XCTAssertEqual(far.new().count, 1)
        far.words.add()
        XCTAssertEqual(far.new(), [.addUserWord(id: 3, reading: "ㄧㄣˊ ㄏㄤˊ", word: "銀行")])
        far.answer(result(new: 1, applied: true))
        far.answer(list(abc))
        XCTAssertEqual([far.words.newWord, far.words.newReading], ["", ""])
    }

    func testTheReadingOfAnUnknownWordIsThatOfItsCharacters() {
        let far = typed("閱心")
        far.timePasses()
        read(far, "閱心", nil)
        read(far, "閱", ["ㄩㄝˋ"])
        XCTAssertEqual(far.words.newReading, "", "not half of it")
        XCTAssertTrue(far.words.canImport, "nothing waits for it")
        read(far, "心", ["ㄒㄧㄣ", "ㄒㄧㄣˋ"])
        XCTAssertEqual(far.words.newReading, "ㄩㄝˋ ㄒㄧㄣ")
        // A character that comes twice is asked about once.
        let twice = typed("心閱心")
        twice.timePasses()
        read(twice, "心閱心", ["ㄒㄧㄣ"])
        read(twice, "心", ["ㄒㄧㄣ"])
        read(twice, "閱", ["ㄩㄝˋ"])
        XCTAssertEqual(twice.words.newReading, "ㄒㄧㄣ ㄩㄝˋ ㄒㄧㄣ")
        XCTAssertEqual(twice.new().count, 3)
    }

    /// Nothing is said, and the field stays for the user.
    func testAReadingThatIsNotFoundIsLeftToTheUser() {
        func check(_ answer: (Far) -> Void, asked: Int, line: UInt = #line) {
            let far = typed("閱心")
            far.timePasses()
            answer(far)
            XCTAssertEqual(far.words.newReading, "", line: line)
            XCTAssertNil(far.words.message, line: line)
            XCTAssertEqual(far.new().count, asked, line: line)
            far.timePasses()
            XCTAssertEqual(far.new(), [], line: line)
        }
        check({ [self] in read($0, "閱心", nil); read($0, "閱", nil) }, asked: 2)
        check({ [self] in read($0, "閱心", nil); read($0, "閱", ["ㄩㄝˋ ㄒㄧㄣ"]) }, asked: 2)
        for code in [InspectCode.invalid, .notLoaded, .internalError] {
            check({ [self] in read($0, "閱心", nil, code: code) }, asked: 1)
        }
        check({ _ in }, asked: 1)  // no answer at all
    }

    func testOnlyAWordIsAskedAbout() {
        for word in ["心", "  心  ", "word", "閱a", "閱心，", "ㄩㄝˋ", String(repeating: "心", count: 9), ""] {
            let far = typed(word)
            far.timePasses()
            XCTAssertEqual(far.new(), [], word)
        }
        for word in ["閱心", String(repeating: "心", count: 8), "𠮷野", "〇一"] {
            let far = typed(word)
            far.timePasses()
            XCTAssertEqual(far.new(), [.inspectReading(id: 2, query: word, left: "")], word)
        }
    }

    /// Quick typing asks once, about what is there in the end; an answer about a word that is no longer there is not taken.
    func testOnlyTheLastWordCounts() {
        let far = typed("閱心")
        far.words.newWord = "閱心人"
        far.words.newWord = "閱心人"  // a text field writes back what it has
        far.timePasses()
        XCTAssertEqual(far.new(), [.inspectReading(id: 2, query: "閱心人", left: "")])
        far.words.newWord = "銀行"
        read(far, "閱心人", ["ㄩㄝˋ ㄒㄧㄣ ㄖㄣˊ"])
        XCTAssertEqual(far.words.newReading, "")
        let old = far.lookupID
        far.timePasses()
        far.model.apply(.inspectResult(id: old, answer("ㄩㄝˋ ㄒㄧㄣ")))
        XCTAssertEqual(far.words.newReading, "", "of the word before, while this one is asked about")
        read(far, "銀行", ["ㄧㄣˊ ㄏㄤˊ"])
        XCTAssertEqual(far.words.newReading, "ㄧㄣˊ ㄏㄤˊ")
        // It goes with its word at once: with the next one it would be a wrong reading.
        far.words.newWord = "山水"
        XCTAssertEqual(far.words.newReading, "")
        far.timePasses()
        read(far, "山水", ["ㄕㄢ ㄕㄨㄟˇ"])
        far.words.newWord = ""
        XCTAssertEqual(far.words.newReading, "")
        // An answer that comes after the sheet closed, and after it opened again.
        far.words.newWord = "銀行"
        far.timePasses()
        far.words.close()
        far.words.open()
        far.model.apply(.inspectResult(id: far.lookupID, answer("ㄧㄣˊ ㄏㄤˊ")))
        XCTAssertEqual(far.words.newReading, "")
    }

    private func answer(_ reading: String) -> InspectResult {
        var r = InspectResult(.done)
        r.groups = [InspectGroup(reading: reading, candidates: [InspectCandidate(word: "銀行", rank: 1, source: .base, base: -1, effective: -1)])]
        return r
    }

    func testTheUsersOwnReadingIsNotTouched() {
        // Before the lookup, while it is out, and after it.
        for step in 0...2 {
            let far = typed("銀行")
            if step == 0 { far.words.newReading = "ㄒ" }
            far.timePasses()
            if step == 1 { far.words.newReading = "ㄒ" }
            if step > 0 { read(far, "銀行", ["ㄧㄣˊ ㄏㄤˊ"]) }
            if step == 2 { far.words.newReading = "ㄒ" }
            XCTAssertTrue(far.words.readingEditedByUser)
            XCTAssertEqual(far.words.newReading, "ㄒ", "\(step)")
            _ = far.new()
            far.words.newWord = "山水"
            far.timePasses()
            XCTAssertEqual(far.words.newReading, "ㄒ", "\(step)")
            XCTAssertEqual(far.new(), [], "\(step)")
            // Emptied, it is filled in again with the next word.
            far.words.newReading = ""
            XCTAssertFalse(far.words.readingEditedByUser)
            far.words.newWord = "銀行"
            far.timePasses()
            read(far, "銀行", ["ㄧㄣˊ ㄏㄤˊ"])
            XCTAssertEqual(far.words.newReading, "ㄧㄣˊ ㄏㄤˊ", "\(step)")
        }
        // The field writes back what was filled in: that is no edit.
        let far = typed("銀行")
        far.timePasses()
        read(far, "銀行", ["ㄧㄣˊ ㄏㄤˊ"])
        far.words.newReading = "ㄧㄣˊ ㄏㄤˊ"
        XCTAssertFalse(far.words.readingEditedByUser)
    }

    /// The word typed while the one before it is added gets its reading, and the user's reading of the one before is no longer in the way.
    func testTheNextWordGetsItsReading() {
        let far = adding()
        XCTAssertTrue(far.words.readingEditedByUser)
        far.words.newWord = "銀行"
        far.answer(result(new: 1, applied: true))
        far.answer(list(abc))
        XCTAssertFalse(far.words.readingEditedByUser)
        far.timePasses()
        read(far, "銀行", ["ㄧㄣˊ ㄏㄤˊ"])
        XCTAssertEqual([far.words.newWord, far.words.newReading], ["銀行", "ㄧㄣˊ ㄏㄤˊ"])
    }

    /// What the input method still composes may become other characters.
    func testAWordIsNotAskedAboutWhileItIsComposed() {
        let far = typed("越新")
        var composing = true
        far.words.isComposing = { composing }
        far.timePasses()
        far.timePasses()
        XCTAssertEqual(far.new(), [])
        composing = false
        far.timePasses()
        XCTAssertEqual(far.new(), [.inspectReading(id: 2, query: "越新", left: "")])
    }

    /// The keys are Zhuyin in the reading's field alone, and in the layouts that have them.
    func testWhereTheKeysAreZhuyin() {
        let far = opened(list(abc))
        for layout in InputMode.allCases {
            var s = SettingsSnapshot()
            s.layout = layout
            far.model.apply(.snapshot(s))
            let own = layout == .standard || layout == .eten
            XCTAssertEqual(far.words.bopomofoLayout(at: .reading), own ? layout : nil)
            for place in [.word, .search, .row([1]), nil] as [UserWordsModel.Focus?] { XCTAssertNil(far.words.bopomofoLayout(at: place)) }
        }
    }

    func testTheTextsOfTheImport() {
        typealias T = UserWordsText
        XCTAssertEqual([T.importFile, T.picking, T.importTitle, T.confirmImport, T.add], ["匯入…", "選擇檔案中…", "匯入自訂詞", "確認匯入", "加入"])
        XCTAssertEqual(UserWordsImportFormat.allCases.map(T.formatLabel), ["自動", "TSV", "CSV"])
        XCTAssertEqual(UserWordsImportColumns.allCases.map(T.columnsLabel), ["自動", "讀音在前", "詞在前"])
        XCTAssertEqual([T.countNew, T.countDuplicate, T.countInvalid, T.countOverCap], ["新增", "重複", "無效", "超出上限"])
        XCTAssertEqual(T.rowError(UserWordsImportError(line: 12, reason: .columns)), "第 12 行：不是兩欄")
        XCTAssertEqual(T.moreErrors(3), "還有 3 行沒有列出。")
    }
}
