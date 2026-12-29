import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Acceptance 6 (docs/spec/macos-shell.md §6): the selftest passes only with the engine, the
/// LM and both expected sentences. The built binary's argument handling and side effects are
/// checked by scripts/check-app.sh.
@MainActor
final class SelftestTests: XCTestCase {
    func testPassesWithTheFullResources() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res)
        XCTAssertEqual(Selftest.run(resources: res), 0)
        XCTAssertNil(Selftest.lastFailure)
    }

    /// docs/spec/load-derived-binary.md §1: with load-derived.sjld no load reads the 32 MB of bopomola-data.txt. The text is replaced by bytes of the same length
    /// that are no text (its length is what lexicon-core.sjlx is held against): the engines load and type; without the file the first one cannot be made.
    func testTheEngineLoadsWithoutReadingTheBaseText() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res)
        let base = res.appendingPathComponent("bopomola-data.txt")
        let length = try Data(contentsOf: base, options: .mappedIfSafe).count
        try FileManager.default.removeItem(at: base)  // the link, not the repository's file
        try Data(repeating: 0xFF, count: length).write(to: base)
        XCTAssertEqual(Selftest.run(resources: res), 0)
        XCTAssertNil(Selftest.lastFailure)
        try FileManager.default.removeItem(at: res.appendingPathComponent(TestData.loadDerivedBinName))
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
        XCTAssertEqual(Selftest.lastFailure, "selftest: shanjie_engine_new failed, code 3")
    }

    /// The pack ships on by default, so a bundle without it (or with a broken one) must fail the selftest.
    func testFailsWithoutTheBundledPack() throws {
        XCTAssertNotEqual(Selftest.run(resources: try XCTUnwrap(TestData.resources())), 0)
    }

    /// docs/spec/lexicon-and-packs.md §4.2, §4.3: the IT+AI pack ships on by default too, so a bundle without it-add.tsv, or with a broken one, fails the selftest.
    func testFailsWithoutTheBundledItPack() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res, itPack: false)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithACorruptBundledItPack() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res)
        try "not a row\n".write(to: res.appendingPathComponent("packs/it-add.tsv"), atomically: true, encoding: .utf8)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    /// docs/spec/lexicon-and-packs.md §4.4, §8.3: the beauty pack ships on by default too, so a bundle without beauty-add.tsv, or with a broken one, fails the selftest.
    func testFailsWithoutTheBundledBeautyPack() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res, beautyPack: false)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithACorruptBundledBeautyPack() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res)
        try "not a row\n".write(to: res.appendingPathComponent("packs/beauty-add.tsv"), atomically: true, encoding: .utf8)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    /// docs/spec/lexicon-and-packs.md §4.4, §9.3: the meme pack ships on by default too, so a bundle without meme-add.tsv, or with a broken one, fails the selftest.
    func testFailsWithoutTheBundledMemePack() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res, memePack: false)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithACorruptBundledMemePack() throws {
        let res = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: res)
        try "not a row\n".write(to: res.appendingPathComponent("packs/meme-add.tsv"), atomically: true, encoding: .utf8)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithACorruptBundledPack() throws {
        let res = try XCTUnwrap(TestData.resources())
        let packs = res.appendingPathComponent("packs")
        try FileManager.default.createDirectory(at: packs, withIntermediateDirectories: true)
        try "not a row\n".write(to: packs.appendingPathComponent("acg-add.tsv"), atomically: true, encoding: .utf8)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    /// docs/spec/semantic-rerank.md §8.4: the switch can be turned on, and without the model it would silently do nothing, so a bundle without it
    /// must fail the selftest (the switch ships on by default since S7h, so such a bundle would silently do nothing for most users).
    func testFailsWithoutTheSmallModel() throws {
        let res = try XCTUnwrap(TestData.resources(only: ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "std-exempt.tsv", "rerank-protect.tsv", "bigram.sjlm", "classes.sjc"]))
        try TestData.addBundledPack(to: res)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithACorruptSmallModel() throws {
        let res = try XCTUnwrap(TestData.resources(only: ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "std-exempt.tsv", "rerank-protect.tsv", "bigram.sjlm", "classes.sjc"]))
        try TestData.addBundledPack(to: res)
        try Data("not a model".utf8).write(to: res.appendingPathComponent("tinylm.sjtl"))
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithoutTheModel() throws {
        let res = try XCTUnwrap(TestData.resources(only: ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "std-exempt.tsv", "rerank-protect.tsv"]))
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    /// S2k: the class file is part of the model; without it the model does not load (no silent fallback).
    func testFailsWithoutTheClasses() throws {
        let res = try XCTUnwrap(TestData.resources(only: ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "std-exempt.tsv", "rerank-protect.tsv", "bigram.sjlm"]))
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    /// trigram-core: the unified trigram table is read from beside the model for both chat and formal profiles. Without it the model still loads and gives
    /// `邊境的戰士越來越緊張` instead of `邊境的戰事越來越緊張`, so a bundle without trigram.sjt3 must fail the selftest at the sentence check (the load itself succeeds).
    func testFailsWithoutTheTrigramTable() throws {
        let res = try XCTUnwrap(TestData.resources(only: Set(TestData.files.map(\.name)).subtracting(["trigram.sjt3"])))
        try TestData.addBundledPack(to: res)
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
        XCTAssertEqual(Selftest.lastFailure, "selftest: unexpected sentence for profile 0")
    }

    /// A trigram table that is not the model's (corrupt, or a dangling symlink) is never ignored.
    /// `shanjie_engine_load_lm` maps and verifies the unified `trigram.sjt3` table and fails with code 3.
    func testALoadRefusesABadTrigramTable() throws {
        let name = "trigram.sjt3"
        let expectedFailure = "selftest: shanjie_engine_load_lm failed, code 3"
        for dangling in [false, true] {
            let res = try XCTUnwrap(TestData.resources(only: Set(TestData.files.map(\.name)).subtracting([name])))
            try TestData.addBundledPack(to: res)
            let file = res.appendingPathComponent(name)
            if dangling {
                try FileManager.default.createSymbolicLink(at: file, withDestinationURL: res.appendingPathComponent("missing.sjt3"))
            } else {
                try Data("not a table".utf8).write(to: file)
            }
            XCTAssertNotEqual(Selftest.run(resources: res), 0, "\(name) dangling \(dangling)")
            XCTAssertEqual(Selftest.lastFailure, expectedFailure, "\(name) dangling \(dangling)")
        }
    }

    func testFailsWithoutTheLexicon() throws {
        let res = try XCTUnwrap(TestData.resources(only: ["overlay-add.tsv", "bigram.sjlm", "classes.sjc"]))
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }

    func testFailsWithAModelThatIsNotOne() throws {
        let res = try XCTUnwrap(TestData.resources(only: ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "demote.tsv", "variant-order.tsv", "std-exempt.tsv", "rerank-protect.tsv"]))
        try Data("not a model".utf8).write(to: res.appendingPathComponent("bigram.sjlm"))
        XCTAssertNotEqual(Selftest.run(resources: res), 0)
    }
}
