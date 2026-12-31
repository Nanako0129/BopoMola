import Foundation

/// The numbers of the requests of both sheets: one row of them, so that an answer that comes after its sheet closed is nobody else's.
@MainActor
final class RequestIDs {
    private var last = 0
    func next() -> Int {
        last += 1
        return last
    }
}

/// The reading a word is likely to have, from `inspectReading`, which changes nothing: that of the whole word when the core knows it (銀行 is ㄧㄣˊ ㄏㄤˊ),
/// else the first reading of each character. One request is out at a time. It has no time limit: nobody waits for it, and `cancel` ends it.
@MainActor
final class ReadingLookup {
    private let backend: SettingsBackend
    private let ids: RequestIDs
    private var asked: (id: Int, then: (InspectResult) -> Void)?

    init(backend: SettingsBackend, ids: RequestIDs) {
        self.backend = backend
        self.ids = ids
    }

    func cancel() { asked = nil }

    /// `then` gets `nil` when a character has no reading or the core does not answer the question.
    func find(_ word: String, then: @escaping (String?) -> Void) {
        let characters = Array(word.unicodeScalars)
        ask(word) { [weak self] r in
            guard r.code == .done else { return then(nil) }
            if let whole = r.groups.first(where: { Self.syllables($0.reading) == characters.count }) { return then(whole.reading) }
            self?.each(characters, known: [:], then: then)
        }
    }

    private func each(_ characters: [Unicode.Scalar], known: [Unicode.Scalar: String], then: @escaping (String?) -> Void) {
        guard let next = characters.first(where: { known[$0] == nil }) else { return then(characters.compactMap { known[$0] }.joined(separator: " ")) }
        ask(String(next)) { [weak self] r in
            guard let reading = r.groups.first?.reading, Self.syllables(reading) == 1 else { return then(nil) }
            self?.each(characters, known: known.merging([next: reading]) { $1 }, then: then)
        }
    }

    private static func syllables(_ reading: String) -> Int { reading.split(separator: " ").count }

    private func ask(_ query: String, then: @escaping (InspectResult) -> Void) {
        let id = ids.next()
        asked = (id, then)
        backend.send(.inspectReading(id: id, query: query, left: ""))  // last: in process, the answer comes before this returns
    }

    func apply(id: Int, _ r: InspectResult) {
        guard let asked, asked.id == id else { return }
        self.asked = nil
        asked.then(r)
    }
}
