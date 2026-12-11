import XCTest
@testable import ShanjieKit

final class SimplifiedConverterTests: XCTestCase {
    func testLongestPhraseWinsAndUsesFirstCandidate() throws {
        let converter = try SimplifiedConverter(
            phrases: "著作\t著作 着作\n著作權\t著作权 着作权",
            characters: "著\t着 著\n權\t权"
        )
        XCTAssertEqual(converter.convert("著作著作權著"), "著作著作权着")
    }

    func testBundledTablesPreferPhrasesAndConvertSingleCharacters() throws {
        let resources = try XCTUnwrap(TestData.resources(only: ["TSPhrases.txt", "TSCharacters.txt"]))
        let converter = try SimplifiedConverter(resources: resources)
        XCTAssertEqual(converter.convert("乾隆乾燥"), "乾隆干燥")
        XCTAssertEqual(converter.convert("這個"), "这个")
        XCTAssertEqual(converter.convert("Test 123，👩‍💻"), "Test 123，👩‍💻")
    }

    func testUnmappedScalarsAndEmptyStringPassThrough() throws {
        let converter = try SimplifiedConverter(phrases: "乾隆\t乾隆", characters: "乾\t干")
        let unmapped = "A123，e\u{301}！𩸽👩‍💻"
        XCTAssertEqual(Array(converter.convert(unmapped).utf8), Array(unmapped.utf8))
        XCTAssertEqual(converter.convert("乾\u{E0100}"), "干\u{E0100}")
        XCTAssertEqual(converter.convert(""), "")
    }
}
