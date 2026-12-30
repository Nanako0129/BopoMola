import Combine
import Foundation

/// What the window shows for a state of the user's words (the table in docs/spec/user-words.md): the text beside the name, what needs doing
/// in order, and what can be pressed. Windows and Linux have the same table in Rust; the tests of both compare it with the spec's.
public struct UserWordsDisplay: Equatable, Sendable {
    public enum Button: Equatable, Sendable {
        /// Reads the file again.
        case retry
        /// Asks for the list again.
        case reload
        case deleteLines, deleteOldFile, deleteEarlierFile

        public var title: String {
            switch self {
            case .retry, .reload: UserWordsText.retry
            case .deleteLines: UserWordsText.deleteLines
            case .deleteOldFile: UserWordsText.deleteOldFile
            case .deleteEarlierFile: UserWordsText.deleteEarlierFile
            }
        }
    }

    public struct Notice: Equatable, Sendable {
        public let text: String
        public let button: Button?
        init(_ text: String, _ button: Button? = nil) {
            self.text = text
            self.button = button
        }
    }

    public let summary: String
    public let notices: [Notice]
    /// The core removes a word only while the file can be used.
    public let canRemove: Bool
    /// And clears whenever it may touch the files: not before they were opened, never another account's.
    public let canClear: Bool

    /// Nothing came back.
    static let unreachable = UserWordsDisplay(summary: UserWordsText.unreachable, notices: [Notice(UserWordsText.unreachableNotice, .reload)],
                                              canRemove: false, canClear: true)

    private init(summary: String, notices: [Notice], canRemove: Bool, canClear: Bool) {
        self.summary = summary
        self.notices = notices
        self.canRemove = canRemove
        self.canClear = canClear
    }

    public init(_ info: UserWordsInfo) {
        typealias T = UserWordsText
        canRemove = info.state == .usable
        canClear = info.state != .closed && info.reason != .otherAccount
        let lines = info.unreadable > 0 ? T.unusedLines(info.unreadable) : nil
        switch info.state {
        case .closed:
            summary = T.unavailable
            notices = [Notice(T.closed)]
        case .usable:
            summary = info.hasCorrupt ? T.countWithCorrupt(info.total) : T.count(info.total)
            notices = (lines.map { [Notice($0, .deleteLines)] } ?? []) + (info.hasCorrupt ? [Notice(T.oldFile, .deleteOldFile)] : [])
        case .unavailable:
            summary = info.total > 0 ? T.countWithTrouble(info.total) : T.unavailable
            // The core refuses to delete the lines and, but for `brokenTwice`, the old file: those two are only told.
            var all: [Notice]
            var oldFile = info.hasCorrupt
            switch info.reason {
            case .notAFile: all = [Notice(T.notAFile, .retry)]
            case .otherAccount: all = [Notice(T.otherAccount, .retry)]
            case .newer: all = [Notice(T.newer, .retry)]
            case .none, .io: all = [Notice(T.io, .retry)]
            case .brokenTwice:
                all = [Notice(T.brokenTwice, .deleteEarlierFile)]
                oldFile = false  // said already
            case .brokeInUse:
                let more = info.total == 0 ? "" : info.hasCorrupt ? T.brokeInUseWordsTwice : T.brokeInUseWords
                all = [Notice(T.brokeInUse + more, .retry)]
                oldFile = false
            }
            if let lines { all.append(Notice(lines)) }
            if oldFile { all.append(Notice(T.oldFile)) }
            notices = all
        }
    }
}

/// A question before something is deleted for good. It holds what was on screen when it was asked: the list may be fetched again behind it,
/// and the core then refuses the older version (docs/spec/user-words.md).
public struct UserWordsConfirmation: Equatable, Sendable {
    public enum Kind: Equatable, Sendable { case clear, lines, oldFile, earlierFile }
    public let kind: Kind
    let info: UserWordsInfo

    public var title: String {
        switch kind {
        case .clear: UserWordsText.clearTitle
        case .lines: UserWordsText.linesTitle(info.unreadable)
        case .oldFile: UserWordsText.oldFileTitle
        case .earlierFile: UserWordsText.earlierFileTitle
        }
    }

    public var message: String {
        switch kind {
        case .clear: (info.reason == .newer ? UserWordsText.clearNewer : "") + UserWordsText.clearMessage
        case .lines: UserWordsText.linesMessage
        case .oldFile, .earlierFile: UserWordsText.oldFileMessage
        }
    }

    public var button: String { kind == .clear ? UserWordsText.clearButton : UserWordsText.deleteButton }
}

/// The sheet behind 自訂詞 (docs/spec/macos-shell.md §9.3): the list as the input method gave it, and the changes asked for.
///
/// Adding a word and adding those of a file are changes like the others. Choosing the file and looking at what would come of it change nothing, so
/// they have a request of their own beside the list's (`importing`); while one is out or a preview is up, no change can be asked for.
///
/// One request is out at a time, and only its answer is taken: a page of the list by its id and offset, the result of a change by its id. After
/// every change, answered or not, the whole list is fetched again; nothing is worked out here from the list before. The words are held only
/// while the sheet is open.
@MainActor
public final class UserWordsModel: ObservableObject {
    public typealias After = @MainActor (TimeInterval, @escaping @MainActor () -> Void) -> Void

    /// An answer that takes longer is given up. The input method answers from its main thread, which a new engine (another word pack) holds
    /// up; how long at most was not measured.
    public static let replyTimeout: TimeInterval = 5
    /// 20 pages of 256 words: more than the 5,000 a list can have.
    static let maxPages = 20
    /// The list is fetched from its beginning when it changed between two pages, this many times in a row.
    static let maxTries = 3

    public static let later: After = { seconds, block in
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { MainActor.assumeIsolated { block() } }
    }

    /// One line of the list. `index` is its place in the whole list, also while a search hides others.
    public struct Row: Equatable, Identifiable, Sendable {
        public let index: Int
        public let word: UserWord
        /// The word itself, and not its place: a button that is held down while another list comes in goes on belonging to the word it was
        /// pressed for. Bytes, because two spellings of one character are two words. No two words of a list have the same ones, and neither
        /// part has a tab in it.
        public var id: [UInt8] { Array(word.reading.utf8) + [0x09] + Array(word.word.utf8) }
    }

    /// `row`: the `id` of one.
    public enum Focus: Hashable, Sendable { case row([UInt8]), search, word, reading }

    /// Whether words can be added by marking them (docs/spec/keys-and-composition.md §4.1.7), as the last snapshot has it.
    public enum Marking: CaseIterable, Sendable { case on, off, notInThisLayout }

    @Published public internal(set) var marking = Marking.off
    @Published public private(set) var isOpen = false
    /// The whole list; `nil` while the first one is on its way, and when none came.
    @Published public private(set) var list: UserWordsPage?
    /// The last list asked for did not come.
    @Published public private(set) var unreachable = false
    /// What came of the last change.
    @Published public private(set) var message: String?
    @Published public private(set) var confirmation: UserWordsConfirmation?
    /// The words whose removal was asked for, in that order; the first one is being removed. They are the words themselves, not their places,
    /// which change with every removal.
    @Published public private(set) var removing: [UserWord] = []
    /// A change was asked for, and the list after it is not here yet.
    @Published public private(set) var isChanging = false
    @Published public var search = ""
    /// Where the keyboard goes after a removal took the button it was on.
    public let focus = PassthroughSubject<Focus, Never>()

    /// The word to add, as typed.
    @Published public var newWord = "" {
        didSet {
            guard !newWord.utf8.elementsEqual(oldValue.utf8) else { return }
            wordEdits += 1
            findReading()
        }
    }
    @Published public var newReading = "" {
        didSet {
            guard !newReading.utf8.elementsEqual(oldValue.utf8) else { return }
            readingEdits += 1
            if !isFilling { readingEditedByUser = !newReading.isEmpty }
        }
    }
    /// Count the changes of the two, so that an answer clears only what was not typed since the word was sent. A text field also writes back what
    /// it already has; that is no change.
    private var wordEdits = 0, readingEdits = 0

    /// How long the word stays as it is before its reading is looked up.
    static let fillDelay: TimeInterval = 0.18
    /// The reading is the user's own and no lookup touches it, until they empty the field or the word is added.
    public private(set) var readingEditedByUser = false
    private var isFilling = false
    /// Counts the lookups: only what the last one finds is taken.
    private var autoFillGeneration: UInt64 = 0
    /// Whether the word is still being composed in the input method; the window knows.
    public var isComposing: @MainActor () -> Bool = { false }
    private let lookup: ReadingLookup
    /// The layout whose keys type Zhuyin into the reading (`BopomofoInput`); `nil` in Double Pinyin and Hanyu Pinyin.
    @Published public internal(set) var bopomofoLayout: InputMode?
    /// The same while the keyboard is at `place`.
    public func bopomofoLayout(at place: Focus?) -> InputMode? { place == .reading ? bopomofoLayout : nil }

    /// The input method's file panel is up, or it reads the file. This has no time limit: the user takes as long as they like.
    @Published public private(set) var isPicking = false
    /// What would come of the file, while the user looks at it.
    @Published public private(set) var preview: UserWordsImportResult?
    /// How the file of the preview is read.
    @Published public private(set) var format = UserWordsImportFormat.auto
    @Published public private(set) var columns = UserWordsImportColumns.auto

    private enum Waiting: Equatable { case page(id: Int, offset: UInt32), done(id: Int), added(id: Int) }
    private let backend: SettingsBackend
    /// When the last confirmation was answered, in the time of `NSEvent`: `isRepeatedPress`.
    public private(set) var answered: TimeInterval?
    private let after: After
    private var waiting: Waiting?
    private let ids: RequestIDs
    /// Counts the requests, so the timeout of an answered one does nothing.
    private var requests = 0
    /// The pages of the list being fetched, so far.
    private var pages: UserWordsPage?
    private var tries = 0
    /// What the change under way does once the list after it is here: its code (`nil`: no answer came) and that list (`nil`: it did not come).
    private var finish: ((UserWordsCode?, UserWordsPage?) -> Void)?
    private var code: UserWordsCode?
    /// The same of a change that adds words.
    private var added: UserWordsImportResult?
    /// The request for a file or a preview that is out.
    private var importing: Int?
    /// 完成 was pressed with something still to be sent or answered.
    private var closesWhenDone = false
    /// `message` says that something did not work: 完成 does not close over it unread.
    public private(set) var mustBeRead = false
    /// Words whose removal was given up with no list to tell what became of them. The next list tells.
    private var givenUp: [UserWord] = []

    init(backend: SettingsBackend, ids: RequestIDs, after: @escaping After) {
        self.backend = backend
        self.ids = ids
        self.after = after
        lookup = ReadingLookup(backend: backend, ids: ids)
    }

    // MARK: what the sheet shows

    public var display: UserWordsDisplay? { list.map { UserWordsDisplay($0.info) } ?? (unreachable ? .unreachable : nil) }

    public var rows: [Row] {
        guard let words = list?.words else { return [] }
        let all = words.enumerated().map { Row(index: $0.offset, word: $0.element) }
        // By code unit: the usual comparison takes different characters for the same.
        func has(_ s: String) -> Bool { (s as NSString).range(of: search, options: .literal).location != NSNotFound }
        return search.isEmpty ? all : all.filter { has($0.word.word) || has($0.word.reading) }
    }

    /// In place of rows, when there are none.
    public var placeholder: String? {
        guard let list, let display else { return unreachable || !isOpen ? nil : UserWordsText.loading }
        if list.words.isEmpty { return display.notices.isEmpty ? UserWordsText.none(marking) : UserWordsText.empty }
        return rows.isEmpty ? UserWordsText.noMatch : nil
    }

    public func canRemove(_ row: Row) -> Bool {
        display?.canRemove == true && !isPicking && preview == nil && !removing.contains(where: row.word.isSame)
    }

    /// Clearing and deleting wait for the removals. Not for the buttons of a sheet that is going away.
    public var canChange: Bool { isOpen && removing.isEmpty && !isChanging && !isPicking && preview == nil }
    public var canClear: Bool { canChange && display?.canClear == true }
    /// The core adds words under the same condition as it removes them.
    public var canImport: Bool { canChange && display?.canRemove == true }
    public var canAdd: Bool { canImport && !newWord.isEmpty && !newReading.isEmpty }
    /// All of the file or nothing: not with more new words than there is room for.
    public var canConfirmImport: Bool {
        guard isOpen, removing.isEmpty, !isChanging, importing == nil, let preview else { return false }
        return preview.token != nil && preview.validNew > 0 && preview.overCap == 0
    }

    // MARK: what the user does

    /// Opens the list, or keeps it: 自訂詞… of the menu can come while 完成 waits for a removal.
    public func open() {
        closesWhenDone = false
        guard !isOpen else { return }
        isOpen = true
        fetch()
    }

    /// 完成. What was asked for is finished first: a removal that waits would never be sent, and nobody would read that a clear failed.
    public func done() {
        if removing.isEmpty, !isChanging { close() } else { closesWhenDone = true }
    }

    /// Everything about the list goes, and what is still on its way is not taken.
    public func close() {
        cancelImport()
        isOpen = false
        list = nil
        unsay()
        confirmation = nil
        removing = []
        isChanging = false
        search = ""
        newWord = ""
        newReading = ""
        autoFillGeneration += 1
        lookup.cancel()
        waiting = nil
        pages = nil
        finish = nil
        added = nil
        closesWhenDone = false
        givenUp = []
    }

    private func say(_ text: String, mustBeRead: Bool = true) {
        self.mustBeRead = mustBeRead
        message = text
    }

    private func unsay() {
        mustBeRead = false
        message = nil
    }

    public func remove(_ row: Row) {
        guard canRemove(row) else { return }
        unsay()
        removing.append(row.word)
        advance()
    }

    /// The button of a notice.
    public func press(_ button: UserWordsDisplay.Button) {
        guard canChange else { return }
        switch button {
        case .reload:
            unsay()
            fetch()
        case .retry: retry()
        case .deleteLines: confirm(.lines)
        case .deleteOldFile: confirm(.oldFile)
        case .deleteEarlierFile: confirm(.earlierFile)
        }
    }

    public func clear() {
        if canClear { confirm(.clear) }
    }

    private func confirm(_ kind: UserWordsConfirmation.Kind) {
        confirmation = UserWordsConfirmation(kind: kind, info: list?.info ?? UserWordsInfo())
    }

    public func cancelConfirmation() {
        if confirmation != nil { answered = ProcessInfo.processInfo.systemUptime }
        confirmation = nil
    }

    /// Yes to `c`: about the list that was on screen when it was asked, whatever is there now.
    public func accept(_ c: UserWordsConfirmation) {
        typealias T = UserWordsText
        cancelConfirmation()
        guard canChange else { return }
        unsay()
        guard c.kind != .clear else {
            return change { .clearUserWords(id: $0) } then: { [self] code, list in
                // Without an answer: an empty list alone does not say that the files are gone.
                if code == .done || code == nil && list?.info.isClean == true { return say(T.cleared, mustBeRead: false) }
                say(code == nil ? T.clearUnsure : T.clearFailed)
            }
        }
        change { .discardUnreadable(id: $0, version: c.info.version, what: c.kind == .lines ? .lines : .oldFile) } then: { [self] code, list in
            switch code {
            // The later broken file took the name of the earlier one: said, or it looks as if nothing was deleted. Only if it can be used now.
            case .done: say(c.kind == .earlierFile && list?.info.state == .usable ? T.deletedEarlier : T.deleted, mustBeRead: false)
            case .failed: say(T.deleteFailed)
            case .unavailable: say(T.deleteUnavailable)
            // Both say that the list was read again. Not sent again here: the user agreed to what was there before.
            case .changed: if list != nil { say(T.deleteChanged) }
            case nil: if list != nil { say(T.deleteUnsure) }
            }
        }
    }

    /// No list has version 0, so the core reads the file again and changes nothing: `.changed` says that it can be read.
    private func retry() {
        unsay()
        change { .discardUnreadable(id: $0, version: UserWordsVersion(0), what: .lines) } then: { [self] code, list in
            if let list, let code, code != .changed, list.info.state != .usable { say(UserWordsText.stillUnavailable, mustBeRead: false) }
        }
    }

    // MARK: adding words

    /// 加入. Whether it is a word is the core's to say; here only what the connection could not carry is refused (`acceptsWord`), or the input method
    /// would close it over a paste, and the window with it.
    public func add() {
        guard canAdd else { return }
        unsay()
        let spaces = CharacterSet(charactersIn: " ")
        let word = newWord.trimmingCharacters(in: spaces), reading = newReading.trimmingCharacters(in: spaces)
        guard SettingsCommand.acceptsWord(reading: reading, word: word) else { return say(UserWordsText.addInvalid) }
        let sent = (word: wordEdits, reading: readingEdits)
        change({ .addUserWord(id: $0, reading: reading, word: word) }, thenAdded: { [self] result, _ in
            let text = UserWordsText.added(result)
            // What was not taken stays to be corrected, and so does what was typed while the answer was on its way.
            if text.isDone {
                if wordEdits == sent.word { newWord = "" }
                if readingEdits == sent.reading {
                    newReading = ""
                    findReading()  // of the next word, if one was typed meanwhile
                }
            }
            say(text.text, mustBeRead: !text.isDone)
        })
    }

    /// Fills in the reading of the word as it is now, a moment after the last change, unless the user has put in their own. What was filled in for the
    /// word before goes at once: it could be added with this one. Nothing is said when there is none; the user types it then.
    private func findReading() {
        autoFillGeneration += 1
        lookup.cancel()
        guard !readingEditedByUser else { return }
        fill("")
        let word = newWord.trimmingCharacters(in: CharacterSet(charactersIn: " "))
        // Only whether asking makes sense; whether it is a word is the core's to say.
        guard isOpen, (2...8).contains(word.unicodeScalars.count), word.unicodeScalars.allSatisfy(\.properties.isIdeographic) else { return }
        findReading(of: word, generation: autoFillGeneration)
    }

    private func findReading(of word: String, generation: UInt64) {
        after(Self.fillDelay) { [weak self] in
            guard let self, self.autoFillGeneration == generation, !self.readingEditedByUser else { return }
            if self.isComposing() { return self.findReading(of: word, generation: generation) }
            self.lookup.find(word) { [weak self] reading in
                guard let self, let reading, self.autoFillGeneration == generation, !self.readingEditedByUser else { return }
                self.fill(reading)
            }
        }
    }

    private func fill(_ reading: String) {
        guard newReading != reading else { return }
        isFilling = true
        newReading = reading
        isFilling = false
    }

    /// 匯入….
    public func pickImport() {
        guard canImport else { return }
        unsay()
        format = .auto
        columns = .auto
        isPicking = true
        let id = nextID()
        importing = id
        backend.send(.pickUserWordsImport(id: id))
    }

    /// Reads the file of the preview another way.
    public func readImport(format: UserWordsImportFormat, columns: UserWordsImportColumns) {
        guard importing == nil, let token = preview?.token, (format, columns) != (self.format, self.columns) else { return }
        self.format = format
        self.columns = columns
        let id = nextID()
        importing = id
        after(Self.replyTimeout) { [weak self] in
            guard let self, self.importing == id else { return }
            self.cancelImport()
            self.say(UserWordsText.importNoAnswer)
        }
        backend.send(.previewUserWordsImport(id: id, token: token, format: format, columns: columns))
    }

    /// 確認匯入: the file as the preview has it.
    public func confirmImport() {
        guard canConfirmImport, let token = preview?.token else { return }
        preview = nil  // the input method forgets the file with this, whatever comes of it
        change({ .commitUserWordsImport(id: $0, token: token) }, thenAdded: { [self] result, _ in
            let text = UserWordsText.imported(result)
            say(text.text, mustBeRead: !text.isDone)
        })
    }

    /// The file panel goes, and the file is forgotten. Nothing without either.
    public func cancelImport() {
        guard isPicking || preview != nil else { return }
        isPicking = false
        preview = nil
        importing = nil
        backend.send(.cancelUserWordsImport)
    }

    /// Whether a focus that is at `place` stays there when a removal is over. The answer can take seconds: whoever has gone on to the button of another
    /// row, or types in the search, would press or type somewhere else. A row that is gone, or whose button is off, holds nothing.
    public func holds(_ place: Focus?) -> Bool {
        switch place {
        case .search, .word, .reading: true
        case .row(let id): rows.contains { $0.id == id && canRemove($0) }
        case nil: false
        }
    }

    // MARK: removals, one at a time

    /// Sends the next removal, once nothing else is out. With none left, 完成 closes if it was pressed.
    private func advance() {
        guard isOpen, waiting == nil else { return }
        while let word = removing.first, let list {
            guard display?.canRemove == true else {
                say(UserWordsText.removeUnavailable)
                break
            }
            if let i = list.words.firstIndex(where: word.isSame) { return remove(word, at: i, of: list, again: false) }
            removing.removeFirst()  // it is gone already
        }
        if list == nil { givenUp += removing }
        removing = []
        guard closesWhenDone else { return }
        closesWhenDone = false
        if list != nil, !mustBeRead { close() }
    }

    /// Only a list that can be used says that a word is gone: one that is not open, or could not be read, has none of them.
    private func mayBeIn(_ list: UserWordsPage, _ word: UserWord) -> Bool {
        list.info.state != .usable || list.words.contains(where: word.isSame)
    }

    private func remove(_ word: UserWord, at i: Int, of old: UserWordsPage, again: Bool) {
        typealias T = UserWordsText
        change { .removeUserWord(id: $0, version: old.info.version, index: UInt32(i)) } then: { [self] code, list in
            let still = list?.words.firstIndex(where: word.isSame)
            if code == .changed, !again, let list, let still, display?.canRemove == true { return remove(word, at: still, of: list, again: true) }
            removing.removeFirst()
            // Whether it is gone, the list says; without one, only what the core said.
            switch code {
            case .done: break
            case .failed: say(T.removeFailed)
            case .unavailable: say(T.removeUnavailable)
            case .changed, nil:
                guard let list else { givenUp.append(word); break }
                if mayBeIn(list, word) { say(display?.canRemove != true ? T.removeUnavailable : code == nil ? T.removeFailed : T.removeChanged) }
            }
            if removing.isEmpty, let list {
                // The word itself when it is still there, or else the first one after it that is, wherever the list has them now.
                let at = old.words[i...].lazy.compactMap { list.words.firstIndex(where: $0.isSame) }.first
                let next = rows.first { $0.index >= at ?? list.words.count } ?? rows.last
                focus.send(next.map { .row($0.id) } ?? .search)
            }
        }
    }

    // MARK: requests

    private func send(_ command: SettingsCommand, _ w: Waiting) {
        waiting = w
        requests += 1
        let n = requests
        after(Self.replyTimeout) { [weak self] in
            guard let self, self.requests == n else { return }
            self.noAnswer()
        }
        backend.send(command)  // last: in process, the answer comes before this returns
    }

    private func nextID() -> Int { ids.next() }

    /// An answer to `inspectReading`: here only the lookup of a reading asks that.
    func apply(id: Int, _ r: InspectResult) { lookup.apply(id: id, r) }

    /// Sends a change. A list on its way is given up; another one comes after the change.
    private func change(_ command: (Int) -> SettingsCommand, then: @escaping (UserWordsCode?, UserWordsPage?) -> Void) {
        isChanging = true
        finish = then
        pages = nil
        let id = nextID()
        send(command(id), .done(id: id))
    }

    /// The same for a change that adds words.
    private func change(_ command: (Int) -> SettingsCommand, thenAdded: @escaping (UserWordsImportResult?, UserWordsPage?) -> Void) {
        isChanging = true
        added = nil
        finish = { [self] _, list in thenAdded(added, list) }
        pages = nil
        let id = nextID()
        send(command(id), .added(id: id))
    }

    private func fetch(again: Bool = false) {
        tries = again ? tries + 1 : 1
        pages = nil
        unreachable = false
        let id = nextID()
        send(.listUserWords(id: id, offset: 0), .page(id: id, offset: 0))
    }

    private func noAnswer() {
        switch waiting {
        case .page: fetched(nil)
        case .done, .added: changed(nil)
        case nil: break
        }
    }

    private func changed(_ code: UserWordsCode?) {
        self.code = code
        fetch()
    }

    private func fetched(_ new: UserWordsPage?) {
        waiting = nil
        pages = nil
        list = new
        unreachable = new == nil
        if let new {
            if givenUp.contains(where: { mayBeIn(new, $0) }) {
                say(display?.canRemove == true ? UserWordsText.removeFailed : UserWordsText.removeUnavailable)
            }
            givenUp = []
        }
        if let finish {
            self.finish = nil
            isChanging = false
            finish(code, new)
        }
        advance()
    }

    // MARK: what comes back

    func apply(id: Int, offset: UInt32, _ page: UserWordsPage) {
        guard waiting == .page(id: id, offset: offset) else { return }
        var all = pages ?? page
        if pages != nil {
            guard page.info.version == all.info.version else { return tries < Self.maxTries ? fetch(again: true) : fetched(nil) }
            all.info = page.info  // why the file is not available can change without the version
            all.words += page.words
        }
        if all.words.count == Int(all.info.total) { return fetched(all) }
        guard !page.words.isEmpty, all.words.count < min(Int(all.info.total), Self.maxPages * SettingsWire.userWordsPage) else { return fetched(nil) }
        pages = all
        let next = UInt32(all.words.count)
        send(.listUserWords(id: id, offset: next), .page(id: id, offset: next))
    }

    func apply(id: Int, _ code: UserWordsCode) {
        if waiting == .done(id: id) { changed(code) }
    }

    func apply(id: Int, _ result: UserWordsImportResult) {
        if waiting == .added(id: id) {
            added = result
            return changed(nil)
        }
        guard importing == id else { return }
        importing = nil
        isPicking = false
        if result.code == .done, result.token != nil {
            preview = result
        } else {
            preview = nil
            if result.code != .cancelled { say(UserWordsText.notImported(result.code)) }
        }
    }

    /// The input method's status, after every change and when the window or the sheet comes to the front.
    func apply(_ info: UserWordsInfo) {
        guard isOpen else {
            unreachable = false
            return
        }
        switch waiting {
        case .done, .added: return  // the list is fetched after the answer in any case
        case .page: if pages == nil || pages?.info == info { return }  // the first page is as new as this, or newer
        case nil: if list?.info == info { return }
        }
        fetch()
    }
}

extension UserWordsInfo {
    /// None of the files is left, as far as the list tells.
    var isClean: Bool { state == .usable && total == 0 && unreadable == 0 && !hasCorrupt }
}
