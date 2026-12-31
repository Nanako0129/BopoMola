import CShanjie
import XCTest
@testable import ShanjieKit

/// docs/spec/macos-shell.md §2.1 (measurement): what a build costs when `load_lm` finds packs-default.sjpk changed in place and the engine is built once more. Real Resources and packs, memory
/// first, the release core. One unmeasured build, one with the file as it was, then one in which the file changes before the first `load_lm`. The first engine is
/// freed before the second is made, inside the time. It has no limit: a build pays for it only after a failed `load_lm`. It runs only with
///   `make rust && SHANJIE_BENCH=1 swift test -c release --package-path macos --filter testBenchmarkRebuildAfterLM`
/// and prints one line starting `rebuild-after-lm bench:`.
@MainActor
final class RebuildAfterLMBenchTests: XCTestCase {
    func testBenchmarkRebuildAfterLM() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["SHANJIE_BENCH"] == "1", "set SHANJIE_BENCH=1 to run")
        let mode = shanjie_asset_mode()
        defer { _ = shanjie_set_asset_mode(mode) }
        XCTAssertEqual(shanjie_set_asset_mode(0), 0)
        let dir = try PackSwitchBenchTests.resourcesWithRealPacks()
        let layer = try OwnFile.layer(in: dir)
        defer { try? FileManager.default.removeItem(at: layer) }
        func build(_ notes: [PackBuildNote], before: @escaping @Sendable () throws -> Void = {}) -> Double {
            let log = BuildLog(freesAtOnce: true)
            let start = ContinuousClock.now
            let result = log.build(dir, mask: UInt32(SHANJIE_PACK_DEFAULT), before: before)
            let took = ContinuousClock.now - start
            XCTAssertEqual(result.notes, notes)
            XCTAssertTrue(result.allLoaded)
            return Double(took.components.seconds) * 1000 + Double(took.components.attoseconds) / 1e15
        }
        _ = build([])
        let once = build([])
        let twice = build([.rebuiltAfterLM(code: 3)]) { try OwnFile.changeOneByte(layer) }
        print(String(format: "rebuild-after-lm bench: once_ms=%.3f twice_ms=%.3f more_ms=%.3f", once, twice, twice - once))
    }
}
