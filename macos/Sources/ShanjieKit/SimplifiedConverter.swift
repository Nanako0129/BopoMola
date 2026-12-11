import Foundation

struct SimplifiedConverter {
    private struct InvalidTable: Error {}

    private let phrases: [[Unicode.Scalar]: String]
    private let phraseLengths: [Unicode.Scalar: [Int]]
    private let characters: [Unicode.Scalar: String]

    init(resources: URL) throws {
        let phrases = try String(contentsOf: resources.appendingPathComponent("TSPhrases.txt"), encoding: .utf8)
        let characters = try String(contentsOf: resources.appendingPathComponent("TSCharacters.txt"), encoding: .utf8)
        try self.init(phrases: phrases, characters: characters)
    }

    init(phrases: String, characters: String) throws {
        self.phrases = try Self.entries(phrases)
        let byFirst = Dictionary(grouping: self.phrases.keys, by: { $0[0] })
        phraseLengths = byFirst.mapValues { Set($0.map(\.count)).sorted(by: >) }
        self.characters = try Self.entries(characters).reduce(into: [:]) { result, entry in
            guard entry.key.count == 1 else { throw InvalidTable() }
            result[entry.key[0]] = entry.value
        }
    }

    private static func entries(_ table: String) throws -> [[Unicode.Scalar]: String] {
        var entries: [[Unicode.Scalar]: String] = [:]
        for line in table.split(whereSeparator: \.isNewline) where !line.hasPrefix("#") {
            let fields = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false)
            guard fields.count == 2, !fields[0].isEmpty,
                  let first = fields[1].split(separator: " ").first else { throw InvalidTable() }
            entries[Array(fields[0].unicodeScalars)] = String(first)
        }
        guard !entries.isEmpty else { throw InvalidTable() }
        return entries
    }

    func convert(_ text: String) -> String {
        let scalars = Array(text.unicodeScalars)
        var output = ""
        output.reserveCapacity(text.utf8.count)
        var position = 0
        while position < scalars.count {
            let scalar = scalars[position]
            let lengths = phraseLengths[scalar] ?? []
            if let phrase = match(in: scalars, at: position, lengths: lengths) {
                output += phrase.text
                position += phrase.length
                continue
            }
            if let converted = characters[scalar] {
                output += converted
            } else {
                output.unicodeScalars.append(scalar)
            }
            position += 1
        }
        return output
    }

    private func match(in scalars: [Unicode.Scalar], at position: Int, lengths: [Int]) -> (text: String, length: Int)? {
        for length in lengths where length <= scalars.count - position {
            if let text = phrases[Array(scalars[position..<(position + length)])] {
                return (text, length)
            }
        }
        return nil
    }
}
