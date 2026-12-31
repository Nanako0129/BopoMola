import Combine
import Foundation

/// The sheet behind 詞彙排序查詢… (docs/spec/macos-shell.md §9.3): one question at a time, about a reading or a word, and what the core ranks for it.
/// Nothing here changes a setting or a word. What was asked and the answer are held only while the sheet is open.
@MainActor
public final class InspectModel: ObservableObject {
    /// An answer that takes longer is given up, as for the user's words.
    static let replyTimeout = UserWordsModel.replyTimeout

    @Published public private(set) var isOpen = false
    /// A Zhuyin reading, its syllables separated by one space, or a word.
    @Published public var query = ""
    /// What stands before it; may be empty.
    @Published public var left = ""
    /// The last answer that has candidates.
    @Published public private(set) var result: InspectResult?
    /// Why there are none.
    @Published public private(set) var message: String?
    @Published public private(set) var isAsking = false
    /// 注音鍵: the keys type Zhuyin into `query` (`BopomofoInput`). Off whenever the sheet opens, because a word needs the input method.
    @Published public var bopomofoKeys = false
    /// The layout they are of; `nil` in Double Pinyin and Hanyu Pinyin, which have no 注音鍵.
    @Published public internal(set) var bopomofoLayout: InputMode? { didSet { if bopomofoLayout == nil { bopomofoKeys = false } } }
    /// The same while the keyboard is in `query` and 注音鍵 is on.
    public func bopomofoLayout(inQuery: Bool) -> InputMode? { isOpen && inQuery && bopomofoKeys ? bopomofoLayout : nil }

    private let backend: SettingsBackend
    private let after: UserWordsModel.After
    private var waiting: Int?
    private let ids: RequestIDs

    init(backend: SettingsBackend, ids: RequestIDs, after: @escaping UserWordsModel.After) {
        self.backend = backend
        self.ids = ids
        self.after = after
    }

    public var canAsk: Bool { isOpen && !isAsking && !query.isEmpty }

    public func open() { isOpen = true }

    /// Everything goes, and an answer still on its way is not taken.
    public func close() {
        isOpen = false
        query = ""
        left = ""
        bopomofoKeys = false
        forget()
    }

    private func forget() {
        result = nil
        message = nil
        isAsking = false
        waiting = nil
    }

    /// 查詢. What the connection could not carry is refused here (`acceptsQuery`), or the input method would close it, and the window with it.
    public func ask() {
        guard canAsk else { return }
        forget()
        let spaces = CharacterSet(charactersIn: " ")
        let query = query.trimmingCharacters(in: spaces)  // 注音鍵 ends a syllable of the first tone with one
        guard !query.isEmpty else { return message = InspectText.nothing(.done) }
        guard SettingsCommand.acceptsQuery(query, left: left) else { return message = InspectText.invalid }
        let id = ids.next()
        waiting = id
        isAsking = true
        after(Self.replyTimeout) { [weak self] in
            guard let self, self.waiting == id else { return }
            self.forget()
            self.message = InspectText.noAnswer
        }
        backend.send(.inspectReading(id: id, query: query, left: left))
    }

    func apply(id: Int, _ r: InspectResult) {
        guard waiting == id else { return }
        forget()
        if r.code == .done, !r.groups.isEmpty { result = r } else { message = InspectText.nothing(r.code) }
    }
}
