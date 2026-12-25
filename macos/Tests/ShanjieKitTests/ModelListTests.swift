import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/models.md §1 acceptance 3.
final class ModelListTests: XCTestCase {
    private let sha = String(repeating: "0", count: 64)

    func testRowsInFileOrder() throws {
        let names = [("bigram.sjlm", "通語", "SJ-LM-7-9.7M"), ("classes.sjc", "辨類", "SJ-WC-6-512C"), ("kn.sjkn", "承接", "SJ-KN-2-397K"),
                     ("trigram.sjt3", "連文", "SJ-CX-3-7.7M"), ("trigram-chat.sjt3", "連文", "SJ-CX-3-950K"), ("tinylm.sjtl", "會意", "SJ-SR-10-31M"),
                     ("colloquial.sjlm", "常談", "SJ-CL-2-69K")]
        let text = names.map { "\($0.0)\t\(sha)\t\($0.1)\t\($0.2)\n" }.joined()
        let rows = ModelList.parse(text)
        XCTAssertEqual(rows.map(\.name), names.map { $0.1 })
        XCTAssertEqual(rows.map(\.code), names.map { $0.2 })
        XCTAssertEqual(rows.map(\.file), names.map { $0.0 })
        XCTAssertEqual(ModelList.parse(String(text.dropLast())), [], "no final newline: unreadable, as in the build check")
    }

    func testEmptyFileHasNoRows() {
        XCTAssertEqual(ModelList.parse(""), [])
    }

    func testRowWithTheWrongFieldCountMakesTheFileUnreadable() {
        XCTAssertEqual(ModelList.parse("a.sjlm\t\(sha)\t通語\tSJ-LM-6-9.1M\nb.sjc\t\(sha)\t辨類\n"), [])
        XCTAssertEqual(ModelList.parse("a.sjlm\t\(sha)\t通語\tSJ-LM-6-9.1M\textra\n"), [])
    }

    func testMissingFileHasNoRows() {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("models-\(UUID().uuidString).tsv")
        XCTAssertEqual(ModelList.load(from: url), [])
        XCTAssertEqual(ModelList.load(from: nil), [])
    }

    func testShapesTheBuildRefusesAreUnreadable() {
        let row = "a.sjlm\t\(sha)\t通語\tSJ-LM-6-9.1M\n"
        XCTAssertEqual(ModelList.parse(row).count, 1)
        XCTAssertEqual(ModelList.parse("a.sjlm\t\t\(sha)\t通語\tSJ-LM-6-9.1M\n"), [], "an extra tab")
        XCTAssertEqual(ModelList.parse("\t" + row), [], "a leading tab")
        XCTAssertEqual(ModelList.parse(row.replacingOccurrences(of: "\n", with: "\r\n")), [], "CRLF")
    }

    /// The repo's own data/models.tsv: seven rows (the two trigram tables, formal then chat, both 連文), in the spec's order.
    func testTheRepoListHasTheSevenModels() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let rows = ModelList.load(from: root.appendingPathComponent("data/models.tsv"))
        XCTAssertEqual(rows.map(\.name), ["通語", "辨類", "承接", "連文", "連文", "會意", "常談"])
        XCTAssertEqual(rows.map(\.code), ["SJ-LM-7-9.7M", "SJ-WC-6-512C", "SJ-KN-2-397K", "SJ-CX-3-7.7M", "SJ-CX-3-950K", "SJ-SR-10-31M", "SJ-CL-2-69K"])
        XCTAssertEqual(rows.map(\.file), ["bigram.sjlm", "classes.sjc", "kn.sjkn", "trigram.sjt3", "trigram-chat.sjt3", "tinylm.sjtl", "colloquial.sjlm"])
    }

    func testEmptyLinesNULAndManyRows() {
        XCTAssertEqual(ModelList.parse("\n"), [])
        XCTAssertEqual(ModelList.parse("\n\n"), [])
        XCTAssertEqual(ModelList.parse("a\u{0}.sjlm\t\(sha)\t通語\tX\n").map(\.file), ["a\u{0}.sjlm"])
        XCTAssertEqual(ModelList.parse(String(repeating: "a.sjlm\t\(sha)\t通語\tX\n", count: 10_000)).count, 10_000)
    }

    /// Damaged lists: unreadable as a whole, or one row of non-empty fields per line.
    func testDamagedListsAreWholeOrUnreadable() {
        let seed: UInt64 = 0x5EED_CFC0_0007_0001
        var r = Xorshift64(seed: seed)
        let pieces = ["\t", "\n", "\r", "\r\n", "\u{0}", "a", "善", "\u{301}", "\u{2028}", ""]
        var read = 0
        for round in 0..<5_000 {
            var text = (0..<r.below(6)).map { "f\($0).sjlm\t0\t名\tC\($0)\n" }.joined()
            for _ in 0..<r.below(4) {
                let i = text.index(text.startIndex, offsetBy: r.below(text.count + 1))
                if r.below(3) == 0, i < text.endIndex { text.remove(at: i) } else { text.insert(contentsOf: r.pick(pieces), at: i) }
            }
            let rows = ModelList.parse(text), at = "seed \(seed) round \(round)"
            guard !rows.isEmpty else { continue }
            read += 1
            XCTAssertEqual(rows.count, text.unicodeScalars.count { $0 == "\n" }, at)
            for f in rows.flatMap({ [$0.file, $0.name, $0.code] }) {
                XCTAssertFalse(f.isEmpty || f.unicodeScalars.contains { $0 == "\t" || $0 == "\n" }, at)
            }
        }
        XCTAssertGreaterThan(read, 1_000)
    }
}
